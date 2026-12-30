//! Video and audio inputs: test generators here, real devices through the
//! platform layer. Every source hands its frames to a [`SourceSlot`].

use crate::util::LockExt;
use crate::config::{AudioConfig, SourceConfig};
use crate::devices::DeviceInfo;
use crate::media::testsrc::{TestPattern, TestTone, PATTERNS};
use crate::media::{clock, AudioBlock, Ns, VideoFrame, NS_PER_SEC};
use crate::platform;
use anyhow::{anyhow, Result};
use crossbeam_channel::Sender;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Instant;

/// Keeps a source running; dropping it stops the source.
pub trait Running: Send {}
impl<T: Send> Running for T {}

/// Camera buffers held at most per undelayed source (the capture pool is
/// small; holding more makes the camera drop frames).
const MAX_HELD: usize = 5;

struct SlotInner {
    /// Recent frames, oldest first.
    frames: VecDeque<VideoFrame>,
    /// Raw frames for the ISO recorder while recording.
    iso_tap: Option<Sender<VideoFrame>>,
    /// Frames for the tap that didn't fit in it yet (a delayed source's
    /// history, sent when its recording starts), oldest first: sent
    /// before any newer frame, as the tap has room.
    iso_backlog: VecDeque<VideoFrame>,
    dropped: u64,
    /// Others that want every frame (lip-sync measurement, auto-framing);
    /// frames are skipped for them when they fall behind.
    watchers: Vec<(u64, Sender<VideoFrame>)>,
}

impl SlotInner {
    /// Frames for the tap that can go now, oldest first.
    fn flush_backlog(&mut self) {
        let Some(tap) = self.iso_tap.as_ref() else { return };
        while let Some(f) = self.iso_backlog.pop_front() {
            if let Err(e) = tap.try_send(f) {
                self.iso_backlog.push_front(e.into_inner());
                break;
            }
        }
    }

    /// A new frame for the tap: after any still waiting. Waiting ones are
    /// kept up to a limit (a delayed source's history and some more);
    /// beyond it the encoder can't keep up and frames are dropped.
    fn send_to_tap(&mut self, frame: VideoFrame) {
        self.flush_backlog();
        if self.iso_backlog.is_empty() {
            if self.iso_tap.as_ref().is_some_and(|t| t.try_send(frame).is_err()) {
                self.dropped += 1;
            }
        } else if self.iso_backlog.len() < self.frames.len() + 8 {
            self.iso_backlog.push_back(frame);
        } else {
            self.dropped += 1;
        }
    }
}

/// Recent frames of one video source, plus the recording tap.
pub struct SourceSlot {
    pub index: usize,
    /// Hold the picture back by this much (lines it up with slower sources).
    pub delay: Ns,
    /// How much history to keep.
    keep: Ns,
    inner: Mutex<SlotInner>,
    serial: AtomicU64,
    /// Frames delivered, repeats included (the health check's frame rate).
    arrivals: AtomicU64,
    last_arrival: Mutex<Option<Instant>>,
    /// Whoever it's named after is in its picture, as far as can be told
    /// (always, except for a close-up that follows one person and has lost
    /// them): name titles leave its name out otherwise.
    pub named: AtomicBool,
}

impl SourceSlot {
    /// `lookback`: how far behind real time the compositor renders.
    pub fn new(index: usize, delay_ms: u32, lookback: Ns) -> Arc<Self> {
        let delay = delay_ms as i64 * 1_000_000;
        Arc::new(SourceSlot {
            index,
            delay,
            keep: delay + lookback + NS_PER_SEC / 10,
            inner: Mutex::new(SlotInner { frames: VecDeque::new(), iso_tap: None, iso_backlog: VecDeque::new(), dropped: 0, watchers: Vec::new() }),
            serial: AtomicU64::new(0),
            arrivals: AtomicU64::new(0),
            last_arrival: Mutex::new(None),
            named: AtomicBool::new(true),
        })
    }

    /// Called by the source for every captured frame.
    pub fn push(&self, frame: VideoFrame) {
        self.deliver(frame, false);
    }

    /// The same picture as the last one, sent again (a still screen, a
    /// paused player): it keeps the last one's serial, so the compositor
    /// doesn't upload it or make its thumbnail again. (Only when it really
    /// is the last frame's picture; anything else counts as new.)
    pub fn push_repeat(&self, frame: VideoFrame) {
        self.deliver(frame, true);
    }

    /// A stand-in picture (a guest's "waiting for the picture" slate): shown
    /// like any other, but it doesn't count as the source delivering, so a
    /// source showing only its slate is offline (its "If it drops" cut and
    /// the pre-show check see that).
    pub fn push_standin(&self, frame: VideoFrame) {
        self.store(frame, false);
    }

    fn deliver(&self, frame: VideoFrame, repeat: bool) {
        self.arrivals.fetch_add(1, Ordering::Relaxed);
        *self.last_arrival.lock_ok() = Some(Instant::now());
        self.store(frame, repeat);
    }

    fn store(&self, frame: VideoFrame, repeat: bool) {
        // A delay means many frames held (here and in the recorder, which
        // waits for their time to come); holding that many camera buffers
        // would starve the capture pool, so they're copied.
        let mut frame = if self.delay > 0 { frame.detached() } else { frame };
        let mut g = self.inner.lock_ok();
        let same = repeat && g.frames.back().is_some_and(|b| Arc::ptr_eq(&b.pixels, &frame.pixels) && (b.width, b.height) == (frame.width, frame.height));
        frame.serial = if same { self.serial.load(Ordering::Relaxed) } else { self.serial.fetch_add(1, Ordering::Relaxed) + 1 };
        let newest = frame.pts;
        if g.iso_tap.is_some() {
            g.send_to_tap(frame.clone());
        }
        for (_, w) in &g.watchers {
            let _ = w.try_send(frame.clone());
        }
        g.frames.push_back(frame);
        if self.delay == 0 {
            while g.frames.len() > MAX_HELD {
                g.frames.pop_front();
            }
        }
        while g.frames.len() > 1 && g.frames[1].pts + self.keep < newest {
            g.frames.pop_front();
        }
    }

    /// The frame to show at host time `t`: the newest one captured (plus
    /// delay) at or before `t`.
    pub fn pick(&self, t: Ns) -> Option<VideoFrame> {
        let g = self.inner.lock_ok();
        g.frames.iter().rev().find(|f| f.pts + self.delay <= t).or(g.frames.front()).cloned()
    }

    /// Start sending frames to the recorder, beginning with the frame that
    /// is on screen at `from` (so delayed sources start on time too).
    pub fn start_iso_tap(&self, tx: Sender<VideoFrame>, from: Ns) {
        let mut g = self.inner.lock_ok();
        let start = g.frames.iter().rposition(|f| f.pts + self.delay <= from).unwrap_or(0);
        // A delayed source holds seconds of pictures: more than the tap
        // takes at once, so the rest wait their turn (none are dropped).
        let history: VecDeque<VideoFrame> = g.frames.iter().skip(start).cloned().collect();
        g.iso_backlog = history;
        g.iso_tap = Some(tx);
        g.dropped = 0;
        g.flush_backlog();
    }

    /// Stop the recorder tap; returns how many frames were dropped because
    /// the encoder couldn't keep up.
    pub fn stop_iso_tap(&self) -> u64 {
        let mut g = self.inner.lock_ok();
        g.flush_backlog();
        g.dropped += g.iso_backlog.len() as u64;
        g.iso_backlog.clear();
        g.iso_tap = None;
        std::mem::take(&mut g.dropped)
    }

    /// Also send every new frame to `tx` (until removed).
    pub fn add_watcher(&self, id: u64, tx: Sender<VideoFrame>) {
        self.inner.lock_ok().watchers.push((id, tx));
    }

    pub fn remove_watcher(&self, id: u64) {
        self.inner.lock_ok().watchers.retain(|w| w.0 != id);
    }

    /// Frames delivered so far (repeats included).
    pub fn frames(&self) -> u64 {
        self.arrivals.load(Ordering::Relaxed)
    }

    /// No frames for a while.
    pub fn stale(&self, secs: f32) -> bool {
        self.last_arrival.lock_ok().map(|t| t.elapsed().as_secs_f32() > secs).unwrap_or(true)
    }

    /// As it restarts, its last picture is kept up on air: not one that was
    /// lost already, but one that's still opening after the restart before
    /// (a capture card takes seconds) is.
    pub fn worth_holding(&self) -> bool {
        self.frames() == 0 || !self.stale(2.0)
    }
}

/// Generated test picture at the configured size and rate.
struct TestVideo {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for TestVideo {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn start_test_video(pattern: &str, cfg: &SourceConfig, slot: Arc<SourceSlot>) -> Result<Box<dyn Running>> {
    let stop = Arc::new(AtomicBool::new(false));
    let (w, h, fps) = (cfg.width, cfg.height, cfg.fps.max(1));
    // "clap+120": a camera 120 ms slow (its pictures show the past).
    let (pattern, lag) = match pattern.split_once('+') {
        Some((p, ms)) => (p, ms.trim().parse::<i64>().unwrap_or(0) * 1_000_000),
        None => (pattern, 0),
    };
    let mut tp = TestPattern::new(pattern, w, h);
    let s2 = stop.clone();
    let thread = std::thread::Builder::new().name(format!("test video {}", slot.index)).spawn(move || {
        use crate::engine::{grid_index, grid_time};
        let mut k = grid_index(clock::now(), fps);
        while !s2.load(Ordering::Relaxed) {
            let t = grid_time(k, fps);
            clock::sleep_until(t);
            let img = tp.render(t - lag, fps);
            slot.push(VideoFrame::new_nv12(w, h, t, img.y, img.uv, 0));
            k += 1;
            let now = clock::now();
            if now > grid_time(k + 5, fps) {
                k = grid_index(now, fps); // fell behind: skip ahead
            }
        }
    })?;
    Ok(Box::new(TestVideo { stop, thread: Some(thread) }))
}

/// What a running video source offers besides pictures.
#[derive(Default)]
pub struct Extras {
    pub player: Option<Arc<super::player::PlayerControl>>,
    /// The camera it opened (its system ID).
    pub camera_id: Option<String>,
}

/// Every source's saved camera ID, by source (`SourceConfig::uid`): a
/// source never takes another's camera by name.
pub type CameraIds = Arc<Mutex<Vec<(u64, String)>>>;

/// The saved camera IDs of the sources.
pub fn camera_ids_of(sources: &[SourceConfig]) -> Vec<(u64, String)> {
    sources.iter().filter(|s| !s.device_id.trim().is_empty()).map(|s| (s.uid, s.device_id.trim().to_string())).collect()
}

/// What a source may need from the rest of the engine.
#[derive(Default)]
pub struct Links {
    /// Every source's frames, by name (an auto-framed source is cut from
    /// another).
    pub peers: Arc<Vec<(String, Arc<SourceSlot>)>>,
    /// Live framing settings, for auto-framed sources.
    pub framing: Option<Arc<super::framing::FramingShared>>,
    /// PTZ controls: a virtual camera's state, or the moves an NDI
    /// receiver passes on.
    pub ptz: Mutex<Option<Arc<super::ptz::PtzCamera>>>,
    /// Every source's saved camera ID (kept up to date by the engine).
    pub camera_ids: CameraIds,
}

/// Whether a source carries on untouched when only its name changes: a
/// camera, a screen, a test picture, or a close-up cut from another source.
/// (A player, a network or NDI source, a guest or a phone gives its sound
/// to the mixer under its name, so those start again under the new one.)
pub fn keeps_running_when_renamed(cfg: &SourceConfig) -> bool {
    if cfg.cut_from().is_some() {
        return true;
    }
    let spec = cfg.device.trim();
    let lower = spec.to_lowercase();
    if lower == "test" || lower.starts_with("test:") {
        return true;
    }
    !(lower == "media" || super::netsrc::is_network(spec) || lower.starts_with("ndi:") || cfg.link_id().is_some() || cfg.guest_screen_id().is_some())
}

/// Whether `new` is `old` with nothing changed that it has to be reopened
/// for: the same, or (for the kinds that carry on through it) only renamed,
/// a close-up's wide source too. `olds` and `news` are every source before
/// and after.
pub fn carries_on(old: &SourceConfig, new: &SourceConfig, olds: &[SourceConfig], news: &[SourceConfig]) -> bool {
    use crate::config::source_key;
    let (a, b) = (source_key(old), source_key(new));
    if a == b {
        return true;
    }
    if !keeps_running_when_renamed(old) || !keeps_running_when_renamed(new) {
        return false;
    }
    let mut a = a;
    a.name = b.name.clone();
    // A close-up whose wide source was renamed is still cut from the same one.
    if let (Some(was), Some(now)) = (old.cut_from(), new.cut_from()) {
        let by_name = |all: &[SourceConfig], n: &str| all.iter().find(|s| s.name.trim().eq_ignore_ascii_case(n.trim())).map(|s| s.uid);
        let same_kind = old.framed_from().is_some() == new.framed_from().is_some();
        if same_kind && by_name(olds, was).is_some_and(|u| u != 0 && by_name(news, now) == Some(u)) {
            a.device = b.device.clone();
        }
    }
    a == b
}

/// Start a video source. Returns the running source and a description.
pub fn start_video(
    index: usize,
    cfg: &SourceConfig,
    devices: &[DeviceInfo],
    slot: Arc<SourceSlot>,
    hub: &Arc<super::feed::AudioHub>,
    net: &super::netsrc::NetStatus,
    links: &Links,
    extras: &mut Extras,
) -> Result<(Box<dyn Running>, String)> {
    let spec = cfg.device.trim();
    let lower = spec.to_lowercase();
    if let Some(from) = cfg.framed_from() {
        let parent = links
            .peers
            .iter()
            .find(|(n, _)| n.trim().eq_ignore_ascii_case(from))
            .map(|p| p.1.clone())
            .ok_or_else(|| anyhow::anyhow!("there's no source called \"{from}\" to cut it from"))?;
        let shared = links.framing.clone().unwrap_or_else(|| super::framing::FramingShared::new(&cfg.framing));
        return super::framing::start(cfg, from, parent, slot, shared);
    }
    if let Some(from) = cfg.virtual_ptz_of() {
        let parent = links
            .peers
            .iter()
            .find(|(n, _)| n.trim().eq_ignore_ascii_case(from))
            .map(|p| p.1.clone())
            .ok_or_else(|| anyhow::anyhow!("there's no source called \"{from}\" to cut it from"))?;
        let virt = links.ptz.lock_ok().as_ref().and_then(|p| p.virt.clone()).unwrap_or_else(|| super::ptz::VirtualPtz::new(&cfg.ptz));
        return super::ptz::start_virtual(cfg, from, parent, slot, virt);
    }
    if lower == "test" || lower.starts_with("test:") {
        let pattern = lower.strip_prefix("test:").map(str::to_string).unwrap_or_else(|| PATTERNS[index % PATTERNS.len()].to_string());
        let r = start_test_video(&pattern, cfg, slot)?;
        return Ok((r, format!("test pattern ({pattern})")));
    }
    if lower == "media" {
        let (r, control, desc) = super::player::start(&cfg.name, &cfg.media, (cfg.width, cfg.height), slot, hub.clone())?;
        extras.player = Some(control);
        return Ok((r, desc));
    }
    if super::netsrc::is_network(spec) {
        return super::netsrc::start(cfg, slot, hub.clone(), net.clone());
    }
    if let Some(name) = crate::util::strip_prefix_ci(spec, "ndi:") {
        let ptz_rx = links.ptz.lock_ok().as_ref().and_then(|p| p.ndi_rx.clone());
        return super::ndi::start(name.trim(), cfg, slot, hub.clone(), net.clone(), ptz_rx);
    }
    if let Some((_, phone)) = cfg.link_id() {
        let r = super::guests::start_source(cfg, slot, hub.clone())?;
        return Ok((r, if phone { "phone camera" } else { "remote guest" }.into()));
    }
    if cfg.guest_screen_id().is_some() {
        let r = super::guests::start_source(cfg, slot, hub.clone())?;
        return Ok((r, "guest's screen".into()));
    }
    let sink: platform::FrameSink = Arc::new(move |f: VideoFrame| if f.serial == VideoFrame::REPEAT { slot.push_repeat(f) } else { slot.push(f) });
    if let Some(target) = platform::capture::ScreenTarget::parse(spec) {
        let r = platform::open_screen(&target, cfg.width, cfg.height, cfg.fps, sink)?;
        return Ok((r, target.describe()));
    }
    let own = cfg.device_id.trim();
    let claimed: Vec<String> = links.camera_ids.lock_ok().iter().filter(|(uid, id)| *uid != cfg.uid && id != own).map(|(_, id)| id.clone()).collect();
    let dev = crate::devices::find_camera(spec, own, &claimed, devices)?;
    let r = platform::open_camera(dev, cfg.width, cfg.height, cfg.fps, sink)?;
    extras.camera_id = Some(dev.id.clone());
    Ok((r, dev.name.clone()))
}

/// Generated test tone (a sine with a beep on every second).
struct TestAudio {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for TestAudio {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub struct AudioStarted {
    pub running: Box<dyn Running>,
    pub description: String,
    pub rate: u32,
    pub channels: u16,
}

pub fn start_audio(index: usize, cfg: &AudioConfig, claimed: &[String], devices: &[DeviceInfo], tx: Sender<AudioBlock>, hub: &Arc<super::feed::AudioHub>) -> Result<AudioStarted> {
    let lower = cfg.device.trim().to_lowercase();
    if let Some(source) = cfg.device.trim().strip_prefix("source:") {
        // Sound from a media player or network source.
        let source = source.trim().to_string();
        hub.register(&source, tx);
        return Ok(AudioStarted {
            running: Box::new(super::feed::HubInput { hub: hub.clone(), name: source.clone() }),
            description: format!("sound from {source}"),
            rate: 48_000,
            channels: 2,
        });
    }
    if let Some(app) = cfg.device.trim().strip_prefix("app:") {
        let sink: platform::AudioSink = Arc::new(move |b| {
            let _ = tx.send(b);
        });
        return platform::app_audio::open(app.trim(), sink);
    }
    if lower == "pads" {
        let bank = hub.pads.lock_ok().clone().ok_or_else(|| anyhow!("the sound pads aren't running"))?;
        return Ok(AudioStarted { running: super::pads::start_strip(bank, tx)?, description: "sound pads".into(), rate: 48_000, channels: 2 });
    }
    if lower == "test" || lower.starts_with("test:") {
        let channels = cfg.channels.clamp(1, 64) as u16;
        let tone = TestTone::new(48_000, channels, 220.0 * (index as f64 + 1.0));
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        // ("test:left": one mic in a two-input interface.)
        let left_only = lower == "test:left";
        let thread = std::thread::Builder::new().name(format!("test audio {index}")).spawn(move || {
            let block = 10_000_000i64;
            let mut t = (clock::now() / block + 1) * block;
            while !s2.load(Ordering::Relaxed) {
                clock::sleep_until(t + block); // a block is "captured" once it's complete
                let mut samples = tone.render(t, 480);
                if left_only {
                    samples.iter_mut().enumerate().filter(|(k, _)| k % channels as usize != 0).for_each(|(_, s)| *s = 0.0);
                }
                let _ = tx.send(AudioBlock { pts: t, rate: 48_000, channels, samples });
                t += block;
            }
        })?;
        return Ok(AudioStarted {
            running: Box::new(TestAudio { stop, thread: Some(thread) }),
            description: "test tone".into(),
            rate: 48_000,
            channels,
        });
    }
    let dev = if lower == "default" || lower.is_empty() { None } else { Some(crate::devices::find_input(&cfg.device, &cfg.device_id, claimed, devices)?) };
    let sink: platform::AudioSink = Arc::new(move |b| {
        let _ = tx.send(b);
    });
    platform::open_audio_input(dev, cfg.channels, sink)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(pts: Ns, v: u8) -> VideoFrame {
        VideoFrame::new_nv12(4, 2, pts, vec![v; 8], vec![128; 4], 0)
    }

    /// A camera changed again while it's still opening after the change
    /// before keeps its picture on air; one that was lost doesn't.
    #[test]
    fn whose_last_picture_is_kept_up() {
        let s = SourceSlot::new(0, 0, 50_000_000);
        assert!(s.worth_holding(), "still opening");
        s.push(frame(0, 1));
        assert!(s.worth_holding());
        *s.last_arrival.lock_ok() = Instant::now().checked_sub(std::time::Duration::from_secs(3));
        assert_eq!(s.worth_holding(), Instant::now().checked_sub(std::time::Duration::from_secs(3)).is_none());
    }

    /// A repeated still picture keeps its serial (nothing to upload again)
    /// but still counts as a frame for the health check.
    /// Which sources carry on through a rename, and what counts as only a
    /// rename.
    #[test]
    fn only_renamed_sources_carry_on() {
        let src = |uid: u64, name: &str, device: &str| SourceConfig { uid, name: name.into(), device: device.into(), ..Default::default() };
        for (device, yes) in [("FaceTime HD Camera", true), ("screen:1", true), ("test:smpte", true), ("vptz:Wide", true), ("frame:Wide", true), ("media", false), ("ndi:STUDIO (Cam)", false), ("srt://:9000", false), ("guest:abc", false), ("guest-screen:abc", false)] {
            assert_eq!(keeps_running_when_renamed(&src(1, "A", device)), yes, "{device}");
        }
        let olds = vec![src(1, "Wide", "Camera"), src(2, "Left", "vptz:Wide"), src(3, "Clip", "media"), src(4, "Far", "Camera 2")];
        let mut news = olds.clone();
        news[0].name = "Stage".into();
        news[1].device = "vptz:Stage".into();
        news[2].name = "Film".into();
        assert!(carries_on(&olds[0], &news[0], &olds, &news), "a renamed camera");
        assert!(carries_on(&olds[1], &news[1], &olds, &news), "its close-up");
        assert!(!carries_on(&olds[2], &news[2], &olds, &news), "a player's sound goes by its name");
        assert!(carries_on(&olds[3], &news[3], &olds, &news), "untouched");
        // More than the name: reopened.
        let mut sized = news[0].clone();
        sized.width += 2;
        assert!(!carries_on(&olds[0], &sized, &olds, &news));
        // A close-up moved to another wide source is a real change.
        let mut moved = news.clone();
        moved[1].device = "vptz:Far".into();
        assert!(!carries_on(&olds[1], &moved[1], &olds, &moved));
        // ...and so is one turned from aimed to auto-framed.
        let mut auto = news.clone();
        auto[1].device = "frame:Stage".into();
        assert!(!carries_on(&olds[1], &auto[1], &olds, &auto));
    }

    #[test]
    fn repeats_keep_the_serial() {
        let slot = SourceSlot::new(0, 0, 0);
        // Nothing before it: a repeat is a new picture.
        slot.push_repeat(frame(1, 10));
        let first = slot.pick(i64::MAX).unwrap();
        assert_eq!(first.serial, 1);
        let mut again = first.clone();
        again.pts = 2;
        slot.push_repeat(again);
        let f = slot.pick(i64::MAX).unwrap();
        assert_eq!((f.serial, f.pts), (1, 2));
        assert_eq!(slot.frames(), 2);
        // A different picture sent as a "repeat" is still new.
        slot.push_repeat(frame(3, 20));
        assert_eq!(slot.pick(i64::MAX).unwrap().serial, 2);
        slot.push(frame(4, 20));
        assert_eq!(slot.pick(i64::MAX).unwrap().serial, 3);
        assert_eq!(slot.frames(), 4);
        // The marker a capture sets goes through the same way.
        assert_eq!(VideoFrame::REPEAT, u64::MAX);
    }

    /// A delayed source's history goes to its recording in full, in order,
    /// as the recorder takes it (the tap holds only a few at a time).
    #[test]
    fn a_delayed_sources_history_reaches_the_recording() {
        let slot = SourceSlot::new(0, 1000, 0);
        for i in 0..30 {
            slot.push(frame(i * 40_000_000, i as u8));
        }
        let (tx, rx) = crossbeam_channel::bounded(8);
        // From the picture on screen at 1.5 s (captured at 0.5 s) on.
        slot.start_iso_tap(tx, 1_500_000_000);
        let mut got: Vec<Ns> = rx.try_iter().map(|f| f.pts).collect();
        assert_eq!(got.len(), 8);
        // The recorder takes what's there as each new picture comes.
        let mut i = 30;
        while got.len() < 40 && i < 200 {
            slot.push(frame(i * 40_000_000, i as u8));
            got.extend(rx.try_iter().map(|f| f.pts));
            i += 1;
        }
        let want: Vec<Ns> = (12..52).map(|i| i * 40_000_000).collect();
        assert_eq!(got, want, "every picture, in order");
    }

    /// A slate is shown, but a source showing only its slate isn't
    /// delivering (so it counts as offline).
    #[test]
    fn a_standin_picture_is_shown_but_not_counted() {
        let slot = SourceSlot::new(0, 0, 0);
        slot.push_standin(frame(1, 10));
        assert_eq!(slot.pick(i64::MAX).unwrap().pts, 1);
        assert!(slot.stale(3.0));
        assert_eq!(slot.frames(), 0);
        slot.push(frame(2, 20));
        assert!(!slot.stale(3.0));
        slot.push_standin(frame(3, 30));
        assert_eq!(slot.pick(i64::MAX).unwrap().pts, 3);
        assert_eq!(slot.frames(), 1);
    }
}
