//! The media player source: plays a playlist of video files and images
//! (intros, outros, stings, holding slides, music beds) as a source, with
//! its sound going to the mixer.

use crate::util::LockExt;
use super::decode::{create_aac_decoder, create_video_decoder, DecoderSetup, Reorder, ToMix};
use super::feed::AudioHub;
use super::sources::{Running, SourceSlot};
use crate::config::MediaConfig;
use crate::media::demux::{Mp4Reader, TrackKind};
use crate::media::{clock, AudioBlock, Ns, VideoFrame, NS_PER_SEC};
use anyhow::{bail, Context, Result};
use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

#[derive(Debug, Clone)]
pub enum PlayerCmd {
    Play,
    Pause,
    TogglePause,
    /// From the start of the current item.
    Restart,
    Next,
    Previous,
    Select(usize),
    Playlist(MediaConfig),
}

/// What the UI shows about a player.
#[derive(Debug, Clone, Default)]
pub struct PlayerState {
    pub playing: bool,
    pub index: usize,
    pub items: Vec<String>,
    pub position: Ns,
    pub duration: Ns,
    pub ended: bool,
    pub error: Option<String>,
    /// Files that couldn't be played, for the Log (taken by the engine).
    pub unplayable: Vec<String>,
}

pub struct PlayerControl {
    tx: Sender<PlayerCmd>,
    pub state: Mutex<PlayerState>,
}

impl PlayerControl {
    pub fn send(&self, c: PlayerCmd) {
        let _ = self.tx.send(c);
    }
}

struct PlayerRunning {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for PlayerRunning {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn is_image(p: &Path) -> bool {
    p.extension().is_some_and(|e| ["png", "jpg", "jpeg"].iter().any(|x| e.eq_ignore_ascii_case(x)))
}

/// An RGBA picture as an NV12 frame of `size` (letterboxed in black).
pub fn image_frame(img: &image::RgbaImage, size: (u32, u32), pts: Ns) -> VideoFrame {
    let (w, h) = (size.0.max(2) & !1, size.1.max(2) & !1);
    let fitted = {
        let (iw, ih) = (img.width().max(1) as f32, img.height().max(1) as f32);
        let k = (w as f32 / iw).min(h as f32 / ih);
        let (fw, fh) = (((iw * k) as u32).max(1), ((ih * k) as u32).max(1));
        image::imageops::resize(img, fw, fh, image::imageops::FilterType::Triangle)
    };
    let (ox, oy) = ((w - fitted.width().min(w)) / 2, (h - fitted.height().min(h)) / 2);
    let mut y = vec![16u8; (w * h) as usize];
    let mut uv = vec![128u8; (w * h / 2) as usize];
    let rgb_at = |x: u32, yy: u32| -> (f32, f32, f32) {
        if x < ox || yy < oy || x >= ox + fitted.width() || yy >= oy + fitted.height() {
            return (0.0, 0.0, 0.0);
        }
        let p = fitted.get_pixel(x - ox, yy - oy);
        let a = p[3] as f32 / 255.0;
        (p[0] as f32 / 255.0 * a, p[1] as f32 / 255.0 * a, p[2] as f32 / 255.0 * a)
    };
    for yy in 0..h {
        for x in 0..w {
            let (r, g, b) = rgb_at(x, yy);
            y[(yy * w + x) as usize] = (16.0 + 219.0 * (0.2126 * r + 0.7152 * g + 0.0722 * b)).round() as u8;
        }
    }
    for yy in 0..h / 2 {
        for x in 0..w / 2 {
            let (r, g, b) = rgb_at(x * 2, yy * 2);
            uv[(yy * w + x * 2) as usize] = (128.0 + 224.0 * (-0.1146 * r - 0.3854 * g + 0.5 * b)).round() as u8;
            uv[(yy * w + x * 2 + 1) as usize] = (128.0 + 224.0 * (0.5 * r - 0.4542 * g - 0.0458 * b)).round() as u8;
        }
    }
    VideoFrame::new_nv12(w, h, pts, y, uv, 0)
}

/// The mixer gets a player's sound this far ahead of its time (it reads 60 ms
/// behind now, so that's plenty). What's decoded further ahead waits in
/// `Sound`, where Next and Pause can still take it back.
const SOUND_LEAD: Ns = 40_000_000;
/// ...in pieces of 10 ms.
const SOUND_PIECE: usize = 480;
/// A silence between two sounds shorter than this is sent as silence, so the
/// mixer's timing runs on through it. (After a longer one it has run dry and
/// lines the sound up afresh.)
const SOUND_BRIDGE: Ns = NS_PER_SEC / 2;
/// A new item starts this long after it's opened...
const START_IN: Ns = 100_000_000;
/// ...and is opened this long before the sound of the one before it ends, so
/// music that loops carries straight on.
const OPEN_BEFORE_END: Ns = 250_000_000;

fn frames_ns(frames: usize) -> Ns {
    (frames as i128 * NS_PER_SEC as i128 / 48_000) as Ns
}

/// Sound with no gaps in it: stereo at 48 kHz from host time `at`.
struct Run {
    at: Ns,
    /// Frames of it already sent.
    sent: usize,
    samples: VecDeque<f32>,
}

impl Run {
    fn next_at(&self) -> Ns {
        self.at + frames_ns(self.sent)
    }
    fn end(&self) -> Ns {
        self.at + frames_ns(self.sent + self.samples.len() / 2)
    }
}

/// A player's decoded sound that isn't due yet, and how far the mixer has it.
#[derive(Default)]
struct SoundState {
    waiting: VecDeque<Run>,
    /// The mixer has sound up to here (host time).
    sent_to: Ns,
    held: bool,
    fade_in: bool,
    stop: bool,
}

impl SoundState {
    fn push(&mut self, at: Ns, samples: Vec<f32>) {
        match self.waiting.back_mut() {
            Some(r) if (r.end() - at).abs() < 100_000 => r.samples.extend(samples),
            _ => self.waiting.push_back(Run { at, sent: 0, samples: samples.into() }),
        }
    }

    /// When the last of it has been heard.
    fn ends(&self) -> Ns {
        self.waiting.back().map_or(self.sent_to, Run::end)
    }

    /// When the next piece should go to the mixer (None: nothing to send).
    fn next_due(&self) -> Option<Ns> {
        self.waiting.front().filter(|_| !self.held).map(|r| r.next_at() - SOUND_LEAD)
    }

    /// The piece due by `now`, if there is one.
    fn due(&mut self, now: Ns) -> Option<Vec<AudioBlock>> {
        self.next_due().filter(|t| *t <= now)?;
        let r = self.waiting.front_mut()?;
        let at = r.next_at();
        let n = r.samples.len().min(SOUND_PIECE * 2);
        let mut piece: Vec<f32> = r.samples.drain(..n).collect();
        r.sent += n / 2;
        if r.samples.is_empty() {
            self.waiting.pop_front();
        }
        if std::mem::take(&mut self.fade_in) {
            fade(&mut piece, false);
        }
        Some(self.after_last(at, piece))
    }

    /// `piece` for the mixer, straight after what it had last: a short gap
    /// filled with silence, and nothing it had already.
    fn after_last(&mut self, mut at: Ns, mut piece: Vec<f32>) -> Vec<AudioBlock> {
        let mut out = Vec::new();
        let block = |pts: Ns, samples: Vec<f32>| AudioBlock { pts, rate: 48_000, channels: 2, samples };
        let gap = ((at - self.sent_to) as i128 * 48_000 / NS_PER_SEC as i128) as i64;
        if gap > 0 && at - self.sent_to < SOUND_BRIDGE {
            out.push(block(self.sent_to, vec![0.0; gap as usize * 2]));
        } else if gap < 0 {
            let had = (-gap) as usize;
            piece.drain(..(had * 2).min(piece.len()));
            at += frames_ns(had);
        }
        if !piece.is_empty() {
            self.sent_to = at + frames_ns(piece.len() / 2);
            out.push(block(at, piece));
        }
        out
    }

    /// The sound stops here: what comes next, faded out so it doesn't click.
    fn tail(&mut self) -> Vec<AudioBlock> {
        let Some(r) = self.waiting.front().filter(|r| !self.held && r.next_at() <= self.sent_to + 1_000_000) else { return Vec::new() };
        let at = r.next_at();
        let mut piece: Vec<f32> = r.samples.iter().take(SOUND_PIECE * 2).copied().collect();
        fade(&mut piece, true);
        self.after_last(at, piece)
    }

    /// Forget everything the mixer hasn't had.
    fn cut(&mut self) -> Vec<AudioBlock> {
        let tail = self.tail();
        self.waiting.clear();
        self.held = false;
        self.fade_in = false;
        tail
    }

    /// Paused: the rest waits.
    fn hold(&mut self) -> Vec<AudioBlock> {
        let tail = self.tail();
        self.held = true;
        tail
    }

    /// Carrying on, `later` than it would have been.
    fn resume(&mut self, later: Ns) {
        for r in &mut self.waiting {
            r.at += later;
        }
        self.held = false;
        self.fade_in = true;
    }
}

/// A straight fade over all of `samples` (stereo).
fn fade(samples: &mut [f32], out: bool) {
    let n = (samples.len() / 2).max(1) as f32;
    for (i, f) in samples.chunks_mut(2).enumerate() {
        let g = i as f32 / n;
        let g = if out { 1.0 - g } else { g };
        f.iter_mut().for_each(|s| *s *= g);
    }
}

/// Hands a player's sound to the mixer as it's due.
struct Sound {
    name: String,
    hub: Arc<AudioHub>,
    shared: Arc<(Mutex<SoundState>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl Sound {
    fn new(name: &str, hub: Arc<AudioHub>) -> std::io::Result<Sound> {
        let shared = Arc::new((Mutex::new(SoundState::default()), Condvar::new()));
        let (s2, h2, n2) = (shared.clone(), hub.clone(), name.to_string());
        let thread = std::thread::Builder::new().name(format!("player sound {name}")).spawn(move || {
            let mut st = s2.0.lock_ok();
            while !st.stop {
                while let Some(blocks) = st.due(clock::now()) {
                    blocks.into_iter().for_each(|b| h2.send(&n2, b));
                }
                st = match st.next_due() {
                    Some(t) => s2.1.wait_timeout(st, Duration::from_nanos((t - clock::now()).max(0) as u64)).unwrap_or_else(|e| e.into_inner()).0,
                    None => s2.1.wait(st).unwrap_or_else(|e| e.into_inner()),
                };
            }
        })?;
        Ok(Sound { name: name.to_string(), hub, shared, thread: Some(thread) })
    }

    fn with<R>(&self, f: impl FnOnce(&mut SoundState) -> R) -> R {
        let r = f(&mut self.shared.0.lock_ok());
        self.shared.1.notify_all();
        r
    }

    /// The same, for what sends something itself.
    fn send(&self, f: impl FnOnce(&mut SoundState) -> Vec<AudioBlock>) {
        self.with(|s| f(s).into_iter().for_each(|b| self.hub.send(&self.name, b)));
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.send(SoundState::cut);
        self.with(|s| s.stop = true);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What playing one item ended with.
enum Outcome {
    Finished,
    Goto(usize),
    NewPlaylist(MediaConfig),
    Stop,
}

struct Player {
    slot: Arc<SourceSlot>,
    sound: Sound,
    size: (u32, u32),
    cfg: MediaConfig,
    rx: Receiver<PlayerCmd>,
    control: Arc<PlayerControl>,
    stop: Arc<AtomicBool>,
    playing: bool,
    last: Option<VideoFrame>,
    /// `last` is what the source showed last (holding it is a repeat).
    held: bool,
    /// Files the Log has been told can't be played.
    told: HashSet<PathBuf>,
}

impl Player {
    fn set_state(&self, f: impl FnOnce(&mut PlayerState)) {
        f(&mut self.control.state.lock_ok());
    }

    /// Keep showing the last picture (so the source stays "live").
    fn hold(&mut self) {
        let f = match &self.last {
            Some(f) => f.clone(),
            None => image_frame(&image::RgbaImage::new(2, 2), self.size, 0),
        };
        let mut f = f.detached();
        f.pts = clock::now();
        self.last = Some(f.clone());
        if std::mem::replace(&mut self.held, true) {
            self.slot.push_repeat(f);
        } else {
            self.slot.push(f);
        }
    }

    /// Wait up to `d` for a command; handles play/pause itself.
    fn wait(&mut self, d: Duration) -> Option<Outcome> {
        match self.rx.recv_timeout(d) {
            Ok(c) => self.command(c),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Outcome::Stop),
        }
    }

    /// The files' names, for the window.
    fn items(&self) -> Vec<String> {
        self.cfg.files.iter().map(|p| p.file_name().unwrap_or_default().to_string_lossy().to_string()).collect()
    }

    fn command(&mut self, c: PlayerCmd) -> Option<Outcome> {
        let idx = self.control.state.lock_ok().index;
        let n = self.cfg.files.len().max(1);
        match c {
            PlayerCmd::Play => self.playing = true,
            PlayerCmd::Pause => self.playing = false,
            PlayerCmd::TogglePause => self.playing = !self.playing,
            PlayerCmd::Restart => {
                self.playing = true;
                return Some(Outcome::Goto(idx));
            }
            PlayerCmd::Next => return Some(Outcome::Goto((idx + 1) % n)),
            PlayerCmd::Previous => return Some(Outcome::Goto((idx + n - 1) % n)),
            PlayerCmd::Select(i) => {
                self.playing = true;
                return Some(Outcome::Goto(i.min(n - 1)));
            }
            PlayerCmd::Playlist(cfg) => {
                // The item playing is still in it: it carries on, from its
                // new place (the nearest, if it's in more than once).
                let at = self.cfg.files.get(idx).and_then(|now| {
                    let places = cfg.files.iter().enumerate().filter(|(_, f)| *f == now).map(|(i, _)| i);
                    places.min_by_key(|i| i.abs_diff(idx))
                });
                let Some(at) = at else { return Some(Outcome::NewPlaylist(cfg)) };
                self.cfg = cfg;
                let items = self.items();
                self.set_state(|s| {
                    s.items = items;
                    s.index = at;
                });
                return None;
            }
        }
        let playing = self.playing;
        self.set_state(|s| s.playing = playing);
        None
    }

    fn run(mut self) {
        let mut index = 0usize;
        self.playing = self.cfg.autoplay;
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return;
            }
            let items = self.items();
            let playing = self.playing;
            self.set_state(|s| {
                s.items = items;
                s.index = index;
                s.playing = playing;
                s.ended = false;
            });
            let outcome = if self.cfg.files.is_empty() {
                self.set_state(|s| s.error = Some("the playlist is empty".into()));
                self.idle()
            } else {
                let path = self.cfg.files[index.min(self.cfg.files.len() - 1)].clone();
                let r = if is_image(&path) { self.play_image(&path) } else { self.play_file(&path) };
                match r {
                    Ok(o) => {
                        self.set_state(|s| s.error = None);
                        o
                    }
                    Err(e) => {
                        let msg = format!("{e:#}");
                        // (By name: what a decoder says doesn't mention the file.)
                        let file = path.file_name().unwrap_or_default().to_string_lossy().to_string();
                        // (Said once for each file, not every time round.)
                        let new = self.told.insert(path);
                        self.set_state(|s| {
                            if new {
                                s.unplayable.push(if msg.contains(&file) { msg.clone() } else { format!("{file}: {msg}") });
                            }
                            s.error = Some(msg);
                        });
                        // Move on after a moment rather than stopping the show.
                        match self.wait(Duration::from_secs(2)) {
                            Some(o) => o,
                            None => Outcome::Finished,
                        }
                    }
                }
            };
            // Off to something else: the sound of the one it leaves goes with it.
            if matches!(outcome, Outcome::Goto(_) | Outcome::NewPlaylist(_)) {
                self.sound.send(SoundState::cut);
            }
            // (Its place may have changed with the playlist, meanwhile.)
            index = self.control.state.lock_ok().index;
            match outcome {
                Outcome::Stop => return,
                Outcome::Goto(i) => index = i,
                Outcome::NewPlaylist(cfg) => {
                    self.cfg = cfg;
                    index = 0;
                }
                Outcome::Finished => {
                    if index + 1 < self.cfg.files.len() {
                        index += 1;
                    } else if self.cfg.loop_playlist {
                        index = 0;
                    } else {
                        // End of the playlist: hold the last picture.
                        self.playing = false;
                        self.set_state(|s| {
                            s.ended = true;
                            s.playing = false;
                        });
                        let next = self.idle();
                        if matches!(next, Outcome::Goto(_) | Outcome::NewPlaylist(_)) {
                            self.sound.send(SoundState::cut);
                        }
                        match next {
                            Outcome::Stop => return,
                            Outcome::Goto(i) => index = i,
                            Outcome::NewPlaylist(cfg) => {
                                self.cfg = cfg;
                                index = 0;
                            }
                            Outcome::Finished => index = 0,
                        }
                    }
                }
            }
        }
    }

    /// Hold the picture until a command says otherwise.
    fn idle(&mut self) -> Outcome {
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Outcome::Stop;
            }
            self.hold();
            if let Some(o) = self.wait(Duration::from_millis(100)) {
                return o;
            }
            if self.playing && !self.cfg.files.is_empty() {
                return Outcome::Finished;
            }
        }
    }

    fn play_image(&mut self, path: &Path) -> Result<Outcome> {
        let img = image::open(path).with_context(|| format!("{}", path.display()))?.to_rgba8();
        self.last = Some(image_frame(&img, self.size, clock::now()));
        self.held = false;
        let mut shown: Ns = 0;
        let mut alone = false;
        self.set_state(|s| s.position = 0);
        loop {
            // (Worked out each time: the settings can change while it's up.)
            let len = (self.cfg.image_seconds.max(0.5) * 1e9) as Ns;
            // A single image with nothing else to show stays up. With another
            // added, it has its time from then.
            let forever = self.cfg.files.len() == 1;
            if std::mem::replace(&mut alone, forever) && !forever {
                shown = 0;
            }
            self.set_state(|s| s.duration = if forever { 0 } else { len });
            if self.stop.load(Ordering::Relaxed) {
                return Ok(Outcome::Stop);
            }
            self.hold();
            if let Some(o) = self.wait(Duration::from_millis(100)) {
                return Ok(o);
            }
            if self.playing {
                shown += 100_000_000;
                self.set_state(|s| s.position = shown);
                if !forever && shown >= len {
                    return Ok(Outcome::Finished);
                }
            }
        }
    }

    fn play_file(&mut self, path: &Path) -> Result<Outcome> {
        let mut r = Mp4Reader::open(path)?;
        let vi = r.video();
        let ai = r.audio();
        if vi.is_none() && ai.is_none() {
            bail!("{}: nothing playable", path.display());
        }
        let mut vdec = match vi.map(|i| r.tracks[i].kind.clone()) {
            Some(TrackKind::Video(c)) => Some(create_video_decoder(&DecoderSetup { codec: c.codec, parameter_sets: c.parameter_sets.clone(), width: c.width, height: c.height, output: self.size })?),
            _ => None,
        };
        let mut adec = match ai.map(|i| r.tracks[i].kind.clone()) {
            Some(TrackKind::Audio(c)) => create_aac_decoder(&c.asc).ok().map(|d| {
                let m = ToMix::new(d.rate(), d.channels());
                (d, m)
            }),
            _ => None,
        };
        let duration = r.duration();
        self.set_state(|s| {
            s.duration = duration;
            s.position = 0;
        });
        let has_b = vi.is_some_and(|i| r.tracks[i].samples.iter().take(30).any(|s| s.cts != 0));
        let mut reorder = Reorder::new(if has_b { 4 } else { 0 });
        let (mut v_next, mut a_next) = (0usize, 0usize);
        let v_count = vi.map(|i| r.tracks[i].samples.len()).unwrap_or(0);
        let a_count = ai.map(|i| r.tracks[i].samples.len()).unwrap_or(0);
        // Host time of media time 0: after any sound still to be heard of the
        // item before (when that ended by itself).
        let mut start = (clock::now() + START_IN).max(self.sound.with(|s| s.ends()));
        let mut audio_out: i64 = 0; // samples sent at 48 kHz
        let mut decoded = Vec::new();
        let mut video_done = vi.is_none();
        let mut audio_done = adec.is_none();
        let mut paused_at: Option<Ns> = None;
        let mut bad_frames = 0u32;
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Ok(Outcome::Stop);
            }
            while let Ok(c) = self.rx.try_recv() {
                if let Some(o) = self.command(c) {
                    return Ok(o);
                }
            }
            if !self.playing {
                // Paused: hold the picture; the clock stops.
                if paused_at.is_none() {
                    paused_at = Some(clock::now());
                    self.sound.send(SoundState::hold);
                }
                self.hold();
                if let Some(o) = self.wait(Duration::from_millis(100)) {
                    return Ok(o);
                }
                continue;
            }
            if let Some(p) = paused_at.take() {
                let later = clock::now() - p;
                start += later;
                self.sound.with(|s| s.resume(later));
            }
            let now = clock::now();
            // Audio is decoded ahead (`Sound` hands it over when it's due).
            while !audio_done && (start + audio_out * NS_PER_SEC / 48_000) < now + 400_000_000 {
                if a_next >= a_count {
                    audio_done = true;
                    break;
                }
                let ai = ai.unwrap();
                let data = r.read(ai, a_next)?;
                let pts = r.tracks[ai].pts(a_next);
                a_next += 1;
                let (d, m) = adec.as_mut().unwrap();
                if let Ok(pcm) = d.decode(&data) {
                    // Time of this output's first sample: the packet's time
                    // minus the decoder's own delay. Anything before the
                    // start (encoder priming) is dropped.
                    let ch = d.channels().max(1) as usize;
                    let rate = d.rate().max(1) as i64;
                    let first = pts - d.delay() as i64 * NS_PER_SEC / rate;
                    let skip = if first < 0 { ((-first) as i128 * rate as i128 / NS_PER_SEC as i128) as usize } else { 0 };
                    if skip * ch >= pcm.len() {
                        continue;
                    }
                    if !m.matches(d.rate(), d.channels()) {
                        *m = ToMix::new(d.rate(), d.channels());
                    }
                    let out = m.push(&pcm[skip * ch..]);
                    if !out.is_empty() {
                        let at = start + audio_out * NS_PER_SEC / 48_000;
                        audio_out += (out.len() / 2) as i64;
                        self.sound.with(|s| s.push(at, out));
                    }
                }
            }
            // Video: decode until a picture is ready, then show it on time.
            if !video_done {
                let vi = vi.unwrap();
                let mut next_frame = reorder.pop_ready();
                while next_frame.is_none() && v_next < v_count {
                    let data = r.read(vi, v_next)?;
                    let pts = r.tracks[vi].pts(v_next);
                    v_next += 1;
                    decoded.clear();
                    // A damaged frame is skipped, not the whole file.
                    if let Err(e) = vdec.as_mut().unwrap().decode(&data, pts, &mut decoded) {
                        bad_frames += 1;
                        if bad_frames > 30 {
                            return Err(e.context(format!("{}: can't decode the video", path.display())));
                        }
                        continue;
                    }
                    bad_frames = 0;
                    for f in decoded.drain(..) {
                        if let Some(out) = reorder.push(f) {
                            next_frame = Some(out);
                        }
                    }
                }
                if next_frame.is_none() && v_next >= v_count {
                    vdec.as_mut().unwrap().flush(&mut decoded)?;
                    for f in decoded.drain(..) {
                        reorder.push_hold(f);
                    }
                    next_frame = reorder.pop();
                    if next_frame.is_none() {
                        video_done = true;
                    }
                }
                if let Some(mut f) = next_frame {
                    let media_t = f.pts;
                    f.pts = start + media_t;
                    if (f.width, f.height) != self.size {
                        f = f.scaled(self.size.0, self.size.1);
                    }
                    // Wait for its time, still answering commands.
                    loop {
                        let wait = f.pts - clock::now();
                        if wait <= 0 {
                            break;
                        }
                        if let Some(o) = self.wait(Duration::from_nanos(wait.min(20_000_000) as u64)) {
                            return Ok(o);
                        }
                        if !self.playing {
                            break;
                        }
                    }
                    if !self.playing {
                        // Paused while waiting: show this one when resumed.
                        reorder.push_hold(VideoFrame { pts: media_t, ..f });
                        continue;
                    }
                    self.set_state(|s| s.position = media_t);
                    self.last = Some(f.clone());
                    self.held = true;
                    self.slot.push(f);
                }
            } else {
                // Audio-only file (or video ended first): keep the picture up
                // until its sound has been heard, not just decoded.
                let left = if audio_done { self.sound.with(|s| s.ends()) - OPEN_BEFORE_END - clock::now() } else { 40_000_000 };
                if left <= 0 {
                    return Ok(Outcome::Finished);
                }
                self.hold();
                let pos = (clock::now() - start).max(0);
                self.set_state(|s| s.position = pos);
                if let Some(o) = self.wait(Duration::from_nanos(left.min(40_000_000) as u64)) {
                    return Ok(o);
                }
            }
        }
    }
}

pub fn start(name: &str, cfg: &MediaConfig, size: (u32, u32), slot: Arc<SourceSlot>, hub: Arc<AudioHub>) -> Result<(Box<dyn Running>, Arc<PlayerControl>, String)> {
    let (tx, rx) = unbounded();
    let control = Arc::new(PlayerControl { tx, state: Mutex::new(PlayerState::default()) });
    let stop = Arc::new(AtomicBool::new(false));
    let p = Player { slot, sound: Sound::new(name, hub)?, size, cfg: cfg.clone(), rx, control: control.clone(), stop: stop.clone(), playing: cfg.autoplay, last: None, held: false, told: HashSet::new() };
    let thread = std::thread::Builder::new().name(format!("player {name}")).spawn(move || p.run())?;
    let n = cfg.files.len();
    Ok((Box::new(PlayerRunning { stop, thread: Some(thread) }), control, format!("media player ({n} item{})", if n == 1 { "" } else { "s" })))
}

/// Files in a folder, sorted, for "add a folder" in the UI.
pub fn playable_in(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| ["mp4", "mov", "m4v", "png", "jpg", "jpeg"].iter().any(|x| e.eq_ignore_ascii_case(x))))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::*;

    /// Settings changed while it plays (a file added, Loop, the picture
    /// time) don't send the item on air back to the first.
    #[test]
    fn changing_its_settings_keeps_the_item_playing() {
        let dir = std::env::temp_dir().join(format!("cutaway-player-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let [a, b, c] = [("a.png", 0), ("b.png", 120), ("c.png", 240)].map(|(n, grey)| {
            let p = dir.join(n);
            image::RgbaImage::from_pixel(8, 8, image::Rgba([grey, grey, grey, 255])).save(&p).unwrap();
            p
        });
        let slot = SourceSlot::new(0, 0, 50_000_000);
        // (Minutes for a picture, so none has its time while a busy machine
        // gets round to this.)
        let of = |files: &[&PathBuf], secs: f32| MediaConfig { files: files.iter().map(|p| p.to_path_buf()).collect(), image_seconds: secs, ..Default::default() };
        let (running, control, _) = start("Media", &of(&[&a, &b], 600.0), (160, 120), slot.clone(), AudioHub::new()).unwrap();
        // Its state once `done`, with `always` true of it all the while.
        let once = |what: &str, always: &dyn Fn(&PlayerState) -> bool, done: &dyn Fn(&PlayerState) -> bool| {
            let until = std::time::Instant::now() + Duration::from_secs(60);
            loop {
                let s = control.state.lock_ok().clone();
                assert!(always(&s) && std::time::Instant::now() < until, "{what}: {s:?}");
                if done(&s) {
                    return s;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        control.send(PlayerCmd::Select(1));
        let was = once("the second item plays", &|_| true, &|s| s.index == 1 && s.position >= NS_PER_SEC / 2);
        // One added at the end, Loop off: the same item carries on.
        control.send(PlayerCmd::Playlist(MediaConfig { loop_playlist: false, ..of(&[&a, &b, &c], 300.0) }));
        let on = |s: &PlayerState| s.index == 1 && s.position >= was.position;
        let now = once("the same item carries on", &on, &|s| s.items.len() == 3 && s.position > was.position && s.duration != was.duration);
        assert!((now.duration - 300 * NS_PER_SEC).abs() < NS_PER_SEC, "the new picture time: {now:?}");
        // The one before it goes: it's the first now, and still carries on.
        control.send(PlayerCmd::Playlist(of(&[&b, &c], 300.0)));
        let on = |s: &PlayerState| s.index == usize::from(s.items.len() == 3) && s.position >= now.position;
        once("it carries on as the first", &on, &|s| s.items == ["b.png", "c.png"] && s.position > now.position);
        // It goes itself: from the first, as ever.
        let shade = || slot.pick(clock::now() + NS_PER_SEC).map_or(0, |f| f.pixels.with_planes(|p| p.y[p.y_stride * 60 + 80]));
        assert!((90..150).contains(&shade()), "the second one's picture: {}", shade());
        let sent = std::time::Instant::now();
        control.send(PlayerCmd::Playlist(of(&[&a, &c], 300.0)));
        once("the first item plays", &|s| s.index == 0, &|s| s.items == ["a.png", "c.png"] && s.position < sent.elapsed().as_nanos() as Ns && shade() < 40);
        // A picture on its own stays up; with another added it has its time, then moves on.
        control.send(PlayerCmd::Playlist(of(&[&c], 0.5)));
        control.send(PlayerCmd::Play);
        let only = |s: &PlayerState| s.items == ["c.png"];
        once("it's on its own", &|_| true, &|s| only(s) && shade() > 200);
        once("it stays up", &only, &|s| s.position >= NS_PER_SEC);
        let added = std::time::Instant::now();
        control.send(PlayerCmd::Playlist(of(&[&c, &a], 2.0)));
        once("it moves on", &|_| true, &|s| s.index == 1);
        assert!(added.elapsed() > Duration::from_millis(1900), "but not at once: after {:?}", added.elapsed());
        drop(running);
        std::fs::remove_dir_all(&dir).ok();
    }

    fn made(args: &str, to: &Path) -> bool {
        std::process::Command::new("ffmpeg").args(["-v", "error", "-y"]).args(args.split_whitespace()).arg(to).status().is_ok_and(|s| s.success())
    }

    /// A file that opens but can't be decoded is named, not just the reason.
    #[test]
    fn a_file_it_cant_decode_is_named() {
        let dir = std::env::temp_dir().join(format!("cutaway-player-hevc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let files = ["phone 1.mp4", "phone 2.mp4"].map(|n| dir.join(n));
        if !files.iter().all(|f| made("-f lavfi -i testsrc=size=320x240:rate=25:duration=0.4 -c:v libx265 -x265-params log-level=none -tag:v hvc1", f)) {
            eprintln!("skipping: no ffmpeg with HEVC here");
            return;
        }
        // (Other systems play HEVC.)
        if cfg!(windows) {
            return;
        }
        let slot = SourceSlot::new(0, 0, 50_000_000);
        let cfg = MediaConfig { files: files.to_vec(), loop_playlist: true, ..Default::default() };
        let (running, control, _) = start("Media", &cfg, (160, 120), slot, AudioHub::new()).unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(20);
        let said = loop {
            let said = control.state.lock_ok().unplayable.clone();
            if said.len() == 2 {
                break said;
            }
            assert!(std::time::Instant::now() < until, "{said:?}");
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(said[0].starts_with("phone 1.mp4: ") && said[1].starts_with("phone 2.mp4: "), "{said:?}");
        drop(running);
        std::fs::remove_dir_all(&dir).ok();
    }

    fn tone(frames: usize, v: f32) -> Vec<f32> {
        vec![v; frames * 2]
    }
    const MS: Ns = 1_000_000;

    /// Next takes back what the mixer hasn't had: the old sound stops within
    /// a moment (faded, not clicked), and the new one is there from its first
    /// sample, with nothing the mixer could take for a jump.
    #[test]
    fn next_stops_the_old_sound_and_keeps_all_of_the_new() {
        let mut s = SoundState::default();
        let t0 = NS_PER_SEC;
        s.push(t0, tone(48_000 * 4 / 10, 0.5));
        s.push(t0 + 400 * MS, tone(4_800, 0.5));
        assert_eq!(s.waiting.len(), 1, "one run");
        let now = t0 + 100 * MS;
        let mut sent: Vec<AudioBlock> = std::iter::from_fn(|| s.due(now)).flatten().collect();
        assert!(s.sent_to >= now && s.sent_to <= now + SOUND_LEAD + 10 * MS, "only what's due soon");
        sent.extend(s.cut());
        assert!(s.waiting.is_empty() && s.sent_to <= now + SOUND_LEAD + 20 * MS, "the old one has stopped");
        assert!(sent.last().unwrap().samples.last().unwrap().abs() < 0.01, "gently");
        // The next clip, 100 ms later.
        s.push(now + START_IN, tone(9_600, 0.9));
        sent.extend(std::iter::from_fn(|| s.due(now + 300 * MS)).flatten());
        for w in sent.windows(2) {
            let end = w[0].pts + frames_ns(w[0].frames());
            assert!((w[1].pts - end).abs() < 50_000, "no gap and no overlap: {end} then {}", w[1].pts);
        }
        let new: usize = sent.iter().map(|b| b.samples.iter().filter(|v| **v == 0.9).count() / 2).sum();
        assert_eq!(new, 9_600, "every sample of the new one");
        let first = sent.iter().find(|b| b.samples.contains(&0.9)).unwrap();
        assert!((first.pts - (now + START_IN)).abs() < 50_000, "at its time");
    }

    /// Paused, the sound stops as soon, and carries on from the same place.
    #[test]
    fn pause_holds_the_sound_and_play_carries_on() {
        let mut s = SoundState::default();
        let t0 = NS_PER_SEC;
        let count_up: Vec<f32> = (0..19_200).flat_map(|i| [1.0 + i as f32; 2]).collect();
        s.push(t0, count_up);
        let now = t0 + 100 * MS;
        let before: Vec<AudioBlock> = std::iter::from_fn(|| s.due(now)).flatten().collect();
        let last = *before.last().unwrap().samples.last().unwrap();
        s.hold();
        assert!(s.due(now + NS_PER_SEC).is_none() && s.next_due().is_none(), "quiet while paused");
        for later in [3 * MS, 200 * MS, 7 * NS_PER_SEC] {
            s.resume(later);
            let next = s.due(now + 20 * NS_PER_SEC).unwrap();
            let next = next.last().unwrap();
            // (Past the short fades and what the pause's own fade covered.)
            let v = next.samples[next.samples.len() - 1] - last;
            assert!(v > 0.0 && v <= 480.0 * 3.0, "from where it was: {v}");
            s.hold();
        }
    }

    /// An item that's only sound is heard to its end before the next starts,
    /// and the next one's start isn't lost: in the playlist, looping or not.
    #[test]
    fn sound_only_items_follow_on_whole() {
        let dir = std::env::temp_dir().join(format!("cutaway-player-music-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let music = dir.join("music.mp4");
        if !made("-f lavfi -i sine=frequency=440:duration=0.8:sample_rate=48000 -c:a aac", &music) {
            return;
        }
        let hub = AudioHub::new();
        let (atx, arx) = crossbeam_channel::unbounded();
        hub.register("Media", atx);
        let cfg = MediaConfig { files: vec![music], loop_playlist: true, ..Default::default() };
        let (running, _, _) = start("Media", &cfg, (160, 120), SourceSlot::new(0, 0, 50_000_000), hub).unwrap();
        // Three times round.
        let mut blocks: Vec<AudioBlock> = Vec::new();
        while blocks.first().is_none_or(|b| blocks.last().unwrap().pts < b.pts + 2_600 * MS) {
            blocks.push(arx.recv_timeout(Duration::from_secs(20)).expect("sound"));
        }
        drop(running);
        for w in blocks.windows(2) {
            let end = w[0].pts + frames_ns(w[0].frames());
            assert!(w[1].pts >= end - 50_000, "nothing over the end of the last: {end} then {}", w[1].pts);
        }
        // (The gaps are silence: how much of it is there in the first two rounds?)
        let start = blocks[0].pts;
        let loud = blocks.iter().filter(|b| b.pts < start + 1_550 * MS).flat_map(|b| b.samples.chunks(2)).filter(|f| f[0].abs() > 0.0).count();
        println!("sound in the first 1.55 s: {} ms", loud / 48);
        assert!(loud / 48 > 1_100, "{} ms of sound", loud / 48);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn plays_a_file_in_time() {
        let dir = std::env::temp_dir().join(format!("cutaway-player-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("clip.mp4");
        let ok = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=320x240:rate=25:duration=1", "-f", "lavfi", "-i", "sine=duration=1:sample_rate=48000"])
            .args(["-c:v", "libx264", "-profile:v", "baseline", "-c:a", "aac"])
            .arg(&p)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            return;
        }
        let slot = SourceSlot::new(0, 0, 50_000_000);
        let hub = AudioHub::new();
        let (atx, arx) = crossbeam_channel::unbounded();
        hub.register("Media", atx);
        let cfg = MediaConfig { files: vec![p.clone()], loop_playlist: false, ..Default::default() };
        let started = clock::now();
        let (running, control, _) = start("Media", &cfg, (160, 120), slot.clone(), hub.clone()).unwrap();
        std::thread::sleep(Duration::from_millis(1600));
        let st = control.state.lock_ok().clone();
        assert!(st.ended, "{st:?}");
        // ~25 frames arrived, at roughly real-time spacing.
        let frames = slot.frames();
        assert!((24..=40).contains(&frames), "{frames}");
        let blocks: Vec<AudioBlock> = arx.try_iter().collect();
        let samples: usize = blocks.iter().map(|b| b.frames()).sum();
        assert!(samples > 40_000 && samples < 52_000, "{samples}");
        assert!(blocks[0].pts >= started && blocks[0].pts < started + 300_000_000);
        drop(running);
        std::fs::remove_dir_all(&dir).ok();
    }
}
