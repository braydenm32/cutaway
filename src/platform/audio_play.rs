//! What plays on an output device: headphones, presenters' feeds, mix-minus
//! returns. The part that's the same on every system (`audio_out` opens the
//! devices themselves):
//!
//! - Several feeds can share one device, each on its own pair of channels.
//! - No two devices' clocks run at quite the same speed, so each feed is
//!   resampled very slightly to keep the same small amount waiting for its
//!   device all show long (`Line`, `Feeder`).
//! - A device that goes (unplugged, switched off, the system's default
//!   changed) is opened again by itself, and every feed on it carries on.

use crate::engine::audio::{BLOCK, MIX_RATE};
use crate::media::AudioBlock;
use crate::util::LockExt;
use anyhow::Result;
use crossbeam_channel::{Receiver, RecvTimeoutError};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Adjustable, Async, FixedAsync, Resampler, SincInterpolationParameters, SincInterpolationType, WindowFunction};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

// ---- one feed's sound, waiting for the device -------------------------------------

/// The least left waiting after the device has taken its share: enough for
/// the mixer to be a little late.
const RESERVE_SECS: f64 = 0.015;
/// More is kept on a computer that's late again and again, up to this.
const RESERVE_MAX_SECS: f64 = 0.050;
const RESERVE_STEP_SECS: f64 = 0.005;
/// Running out twice within this long counts as again and again.
const AGAIN_SECS: f64 = 60.0;
/// After this long with sound to spare the whole time, a step less is kept.
const CALM_SECS: f64 = 600.0;
/// Further over than this (the computer paused, then caught up): cut back at
/// once, crossfaded, rather than slowly.
const TRIM_SECS: f64 = 0.040;
/// The most the speed is changed by (a fifth of a percent: too little to
/// hear), how firmly, and how much of the way to it each second: one late
/// moment on a busy computer mustn't be heard as a wobble.
const STEER_MAX: f64 = 0.002;
const STEER: f64 = 0.1;
const STEER_SMOOTH: f64 = 0.25;
/// Never more than this waiting (a device that has stopped taking it).
const MOST_SECS: f64 = 0.5;
/// Fades where the sound stops short or starts again, so neither clicks.
const FADE_SECS: f64 = 0.005;

/// One feed's sound waiting for its device, at the device's rate.
pub(crate) struct Line {
    rate: f64,
    ring: VecDeque<[f32; 2]>,
    /// Silent until there's enough waiting.
    filling: bool,
    /// The last sample played, for fading out from.
    last: [f32; 2],
    /// Samples since the sound stopped, and since it started.
    quiet: usize,
    going: usize,
    /// The fewest left waiting after the device took some, since last asked.
    low: Option<usize>,
    /// It ran out since last asked.
    ran_out: bool,
    /// How many should be left waiting.
    reserve: usize,
    /// How long ago it last ran out, in samples.
    since_out: Option<usize>,
    /// How much faster or slower the sound is made now.
    speed: f64,
    /// The fewest left waiting for this many samples (see `CALM_SECS`).
    least: usize,
    calm: usize,
}

impl Line {
    pub(crate) fn new(rate: u32) -> Line {
        let rate = rate.max(1) as f64;
        let mut l = Line { rate, ring: VecDeque::new(), filling: true, last: [0.0; 2], quiet: 0, going: 0, low: None, ran_out: false, reserve: 0, since_out: None, speed: 1.0, least: usize::MAX, calm: 0 };
        l.reserve = l.frames(RESERVE_SECS);
        l
    }

    fn frames(&self, secs: f64) -> usize {
        (secs * self.rate) as usize
    }

    /// The device takes `n` samples: `put` gets each one.
    pub(crate) fn take(&mut self, n: usize, mut put: impl FnMut(usize, [f32; 2])) {
        let fade = self.frames(FADE_SECS).max(1);
        if self.filling && self.ring.len() >= n + self.reserve {
            self.filling = false;
            self.going = 0;
        }
        let playing = if self.filling { 0 } else { n.min(self.ring.len()) };
        for k in 0..playing {
            let f = self.ring.pop_front().unwrap_or_default();
            let g = if self.going < fade { self.going as f32 / fade as f32 } else { 1.0 };
            self.going = (self.going + 1).min(fade);
            self.last = [f[0] * g, f[1] * g];
            put(k, self.last);
        }
        if playing < n {
            if !self.filling {
                // It ran out: fade from the last sample, then wait for enough.
                self.filling = true;
                self.quiet = 0;
                self.ran_out = true;
            }
            for k in playing..n {
                if self.quiet >= fade {
                    break;
                }
                self.quiet += 1;
                let g = 1.0 - self.quiet as f32 / fade as f32;
                put(k, [self.last[0] * g, self.last[1] * g]);
            }
        }
        if !self.filling {
            self.low = Some(self.low.map_or(self.ring.len(), |l| l.min(self.ring.len())));
        }
    }

    pub(crate) fn push(&mut self, frames: &[f32]) {
        self.ring.extend(frames.chunks_exact(2).map(|f| [f[0], f[1]]));
        let most = self.frames(MOST_SECS);
        if self.ring.len() > most {
            // The device isn't taking it: keep only the newest, and fade in
            // from it if it ever does.
            let extra = self.ring.len() - self.reserve.min(most);
            self.ring.drain(..extra);
            self.filling = true;
            self.quiet = 0;
            self.low = None;
        }
    }

    /// Asked about once a second: how much faster (over 1) or slower the
    /// sound should be made, to keep the right amount waiting. `gone` is how
    /// many samples have been sent since last asked.
    pub(crate) fn steer(&mut self, gone: usize) -> f64 {
        self.since_out = self.since_out.map(|s| s.saturating_add(gone));
        if std::mem::take(&mut self.ran_out) {
            if self.since_out.is_some_and(|s| s < self.frames(AGAIN_SECS)) {
                self.reserve = (self.reserve + self.frames(RESERVE_STEP_SECS)).min(self.frames(RESERVE_MAX_SECS));
            }
            self.since_out = Some(0);
            (self.least, self.calm) = (usize::MAX, 0);
        }
        let Some(low) = self.low.take() else { return self.speed };
        let over = (low as f64 - self.reserve as f64) / self.rate;
        if over > TRIM_SECS {
            self.trim(low - self.reserve);
            return self.speed;
        }
        self.ease(low, gone);
        let to = 1.0 - (over * STEER).clamp(-STEER_MAX, STEER_MAX);
        self.speed += (to - self.speed) * STEER_SMOOTH;
        self.speed
    }

    /// The computer has kept up for a good while: less needs to be waiting
    /// (what was kept after some bad moments isn't kept for the whole show).
    fn ease(&mut self, low: usize, gone: usize) {
        self.least = self.least.min(low);
        self.calm += gone;
        if self.calm < self.frames(CALM_SECS) {
            return;
        }
        let (step, floor) = (self.frames(RESERVE_STEP_SECS), self.frames(RESERVE_SECS));
        // (Only if it wouldn't have run close to empty with a step less.)
        if self.reserve > floor && self.least >= 2 * step {
            self.reserve = self.reserve.saturating_sub(step).max(floor);
        }
        (self.least, self.calm) = (usize::MAX, 0);
    }

    /// Skip `n` samples, crossfading over the join.
    fn trim(&mut self, n: usize) {
        let fade = self.frames(2.0 * FADE_SECS).max(1);
        if self.ring.len() < n + fade {
            return;
        }
        for k in 0..fade {
            let t = (k + 1) as f32 / (fade + 1) as f32;
            let (a, b) = (self.ring[k], self.ring[k + n]);
            self.ring[k + n] = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
        }
        self.ring.drain(..n);
    }
}

/// Turns the mix (48 kHz, a block at a time) into what a feed's device
/// needs: its rate, very slightly faster or slower as `Line::steer` asks,
/// at the feed's volume.
pub(crate) struct Feeder {
    rate: u32,
    resampler: Async<f32>,
    /// Not yet a whole block.
    pending: Vec<f32>,
    out: Vec<f32>,
    gain: Option<f32>,
    /// Samples sent since the speed was last looked at.
    gone: usize,
}

impl Feeder {
    pub(crate) fn new(rate: u32) -> Feeder {
        let params = SincInterpolationParameters::new(64, WindowFunction::BlackmanHarris2).oversampling_factor(128).interpolation(SincInterpolationType::Cubic);
        let rate = rate.max(1);
        let resampler = Async::<f32>::new_sinc(rate as f64 / MIX_RATE as f64, 1.1, &params, BLOCK, 2, FixedAsync::Input).expect("resampler");
        let out = vec![0.0; resampler.output_frames_max() * 2];
        Feeder { rate, resampler, pending: Vec::new(), out, gain: None, gone: 0 }
    }

    /// One block of the mix: into the line (locked only to put it there).
    pub(crate) fn feed(&mut self, samples: &[f32], gain: f32, mut line: impl FnMut(&mut dyn FnMut(&mut Line))) {
        // (A volume being moved slides across the block, or it would click.)
        let from = self.gain.replace(gain).unwrap_or(gain);
        let n = (samples.len() / 2).max(1) as f32;
        for (k, f) in samples.chunks_exact(2).enumerate() {
            let g = from + (gain - from) * (k as f32 / n);
            self.pending.extend([f[0] * g, f[1] * g]);
        }
        while self.pending.len() >= BLOCK * 2 {
            let cap = self.out.len() / 2;
            let done = {
                let input = InterleavedSlice::new(&self.pending[..BLOCK * 2], 2, BLOCK).expect("input");
                let mut output = InterleavedSlice::new_mut(&mut self.out, 2, cap).expect("output");
                self.resampler.process_into_buffer(&input, &mut output, None).map(|(_, made)| made).unwrap_or(0)
            };
            self.pending.drain(..BLOCK * 2);
            self.gone += done;
            let look = (self.gone >= self.rate as usize).then(|| std::mem::take(&mut self.gone));
            let mut speed = None;
            line(&mut |l| {
                l.push(&self.out[..done * 2]);
                speed = look.map(|gone| l.steer(gone));
            });
            if let Some(s) = speed {
                let _ = self.resampler.set_resample_ratio_relative(s, true);
            }
        }
    }
}

// ---- the device, and getting it back ----------------------------------------------

struct Feed {
    id: u64,
    /// Output channels (0-based).
    left: usize,
    right: usize,
    line: Line,
}

type Feeds = Arc<Mutex<Vec<Feed>>>;

/// How an open device is doing, told by the system's own threads.
#[derive(Default)]
pub(crate) struct Pulse {
    /// Times the device has taken sound.
    beats: AtomicU64,
    lost: Mutex<Option<String>>,
}

impl Pulse {
    /// The device is gone (or has to be opened again): why.
    pub(crate) fn lose(&self, why: impl Into<String>) {
        self.lost.lock_ok().get_or_insert(why.into());
    }
}

/// Fills one of the device's buffers (interleaved, this many channels).
pub(crate) type Fill = Box<dyn FnMut(&mut [f32], usize) + Send>;

/// A device that's been opened. `stream` plays until it's dropped (always
/// on the thread that opened it: CoreAudio needs that).
pub(crate) struct Opened {
    pub stream: Box<dyn std::any::Any>,
    pub name: String,
    pub rate: u32,
    pub channels: usize,
}

/// Whether the device called `name` will do for the one asked for: `Some(true)`
/// is the one, `Some(false)` will do if the one isn't there. The first time,
/// a name with `wanted` in it will do; after that (`had`) only the one that
/// was open, or someone else's headphones could be picked up mid-show.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub(crate) fn will_do(name: &str, wanted: &str, had: Option<&str>) -> Option<bool> {
    if name == wanted {
        return Some(true);
    }
    match had {
        Some(had) => name == had,
        None => name.to_lowercase().contains(&wanted.to_lowercase()),
    }
    .then_some(false)
}

/// Opens the device asked for as `wanted`. `open` is told which one was open
/// for that name before (see `will_do`), if one was since Cutaway started: a
/// 🎧 solo, or another choice of what to listen to, opens the output afresh.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
pub(crate) fn open_again(wanted: &str, open: impl FnOnce(Option<&str>) -> Result<Opened>) -> Result<Opened> {
    static HAD: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
    let key = wanted.trim().to_lowercase();
    let had = HAD.lock_ok().get(&key).cloned();
    let opened = open(had.as_deref())?;
    HAD.lock_ok().insert(key, opened.name.clone());
    Ok(opened)
}

/// Opens the device, if it's there now.
pub(crate) type Opener = Box<dyn FnMut(Fill, Arc<Pulse>) -> Result<Opened> + Send>;

/// Where a device has got to.
struct State {
    /// The open device's rate and channels (rate 0: it isn't open).
    rate: AtomicU32,
    channels: AtomicU32,
    text: Mutex<StateText>,
}

struct StateText {
    name: String,
    /// Why it isn't playing, and since when.
    why: String,
    since: Instant,
    /// It has played (so it was lost, rather than never there).
    played: bool,
}

/// How often an open device is looked at.
const LOOK: Duration = Duration::from_millis(250);
/// Looks without it taking any sound before it counts as gone (more when
/// it's only just been opened: Bluetooth takes a while to wake).
const STILL_LOOKS: u32 = 12;
const STILL_LOOKS_NEW: u32 = 40;
/// A device away for less than this isn't mentioned (the system's default
/// changing takes a moment).
const MENTION_AFTER: Duration = Duration::from_secs(2);

/// How long to wait before trying to open it again.
fn wait_before(attempt: u32) -> Duration {
    Duration::from_millis(match attempt {
        0 => 300,
        1 => 1_000,
        2 => 2_000,
        _ => 4_000,
    })
}

/// A device wanted by some feeds: its thread opens it, notices when it goes,
/// and opens it again when it can.
struct DeviceOut {
    feeds: Feeds,
    state: Arc<State>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl DeviceOut {
    fn start(mut open: Opener) -> Result<DeviceOut> {
        let feeds: Feeds = Default::default();
        let state = Arc::new(State { rate: AtomicU32::new(0), channels: AtomicU32::new(0), text: Mutex::new(StateText { name: String::new(), why: "it's still opening".into(), since: Instant::now(), played: false }) });
        let stop = Arc::new(AtomicBool::new(false));
        let (feeds2, state2, stop2) = (feeds.clone(), state.clone(), stop.clone());
        let thread = std::thread::Builder::new().name("audio output".into()).spawn(move || {
            let mut attempt = 0;
            while !stop2.load(Ordering::Relaxed) {
                let pulse = Arc::new(Pulse::default());
                match open(fill(feeds2.clone(), pulse.clone()), pulse.clone()) {
                    Ok(o) => {
                        state2.channels.store(o.channels as u32, Ordering::Relaxed);
                        {
                            let mut t = state2.text.lock_ok();
                            t.name = o.name.clone();
                            t.played = true;
                        }
                        state2.rate.store(o.rate, Ordering::Release);
                        let opened = Instant::now();
                        let why = watch(&pulse, &stop2);
                        state2.rate.store(0, Ordering::Release);
                        {
                            let mut t = state2.text.lock_ok();
                            t.since = Instant::now();
                            t.why = why.unwrap_or_default();
                        }
                        drop(o.stream);
                        // (What was waiting for it isn't played late.)
                        for f in feeds2.lock_ok().iter_mut() {
                            f.line = Line::new(1);
                        }
                        // (One that opens and goes straight away again is
                        // tried less and less often.)
                        if opened.elapsed() > Duration::from_secs(10) {
                            attempt = 0;
                        }
                    }
                    Err(e) => state2.text.lock_ok().why = format!("{e:#}"),
                }
                let until = Instant::now() + wait_before(attempt);
                attempt += 1;
                while Instant::now() < until && !stop2.load(Ordering::Relaxed) {
                    std::thread::park_timeout(until.saturating_duration_since(Instant::now()));
                }
            }
        })?;
        Ok(DeviceOut { feeds, state, stop, thread: Some(thread) })
    }
}

impl Drop for DeviceOut {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            // (A device that hangs as it opens or closes isn't waited for:
            // its thread stops when it can.)
            let until = Instant::now() + Duration::from_secs(3);
            while !t.is_finished() {
                if Instant::now() > until {
                    return;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            let _ = t.join();
        }
    }
}

/// Mixes every feed into its channels of the device's buffer.
fn fill(feeds: Feeds, pulse: Arc<Pulse>) -> Fill {
    Box::new(move |data: &mut [f32], ch: usize| {
        pulse.beats.fetch_add(1, Ordering::Relaxed);
        data.fill(0.0);
        let ch = ch.max(1);
        let n = data.len() / ch;
        for f in feeds.lock_ok().iter_mut() {
            let (left, right) = (f.left, f.right);
            f.line.take(n, |k, [l, r]| {
                let frame = &mut data[k * ch..(k + 1) * ch];
                if ch == 1 {
                    frame[0] += (l + r) * 0.5;
                } else {
                    if left < ch {
                        frame[left] += l;
                    }
                    if right < ch {
                        frame[right] += r;
                    }
                }
            });
        }
    })
}

/// Waits while the device plays. Returns why it went, or None when it's to
/// stop.
fn watch(pulse: &Pulse, stop: &AtomicBool) -> Option<String> {
    let (mut beats, mut still) = (0, 0);
    loop {
        std::thread::park_timeout(LOOK);
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        if let Some(why) = pulse.lost.lock_ok().take() {
            return Some(why);
        }
        let now = pulse.beats.load(Ordering::Relaxed);
        still = if now == beats { still + 1 } else { 0 };
        if still >= if now == 0 { STILL_LOOKS_NEW } else { STILL_LOOKS } {
            return Some("it stopped taking sound".into());
        }
        beats = now;
    }
}

fn registry() -> &'static Mutex<HashMap<String, DeviceOut>> {
    static R: OnceLock<Mutex<HashMap<String, DeviceOut>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

/// Something wrong with an output, in words.
#[derive(Clone, Debug, PartialEq)]
pub struct Trouble {
    pub why: String,
    pub kind: TroubleKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TroubleKind {
    /// It was playing, and its device went.
    Lost,
    /// Its device hasn't been there yet.
    Waiting,
    /// The device is there, without the channels it's set to.
    Channels,
}

/// How an output is doing (see `Playing::watch`).
#[derive(Clone)]
pub struct OutputWatch {
    id: u64,
    state: Arc<State>,
    left: usize,
    right: usize,
    /// It plays on whatever the system's output is.
    follows: bool,
}

impl OutputWatch {
    /// For one that follows the system's output: the device it's on now, and
    /// a number that's another once it's another output.
    pub fn followed(&self) -> Option<(u64, String)> {
        let open = self.follows && self.state.rate.load(Ordering::Acquire) != 0;
        open.then(|| (self.id, self.state.text.lock_ok().name.clone()))
    }

    /// What's wrong, if it isn't being heard.
    pub fn trouble(&self) -> Option<Trouble> {
        let t = self.state.text.lock_ok();
        if self.state.rate.load(Ordering::Acquire) == 0 {
            return (t.since.elapsed() >= MENTION_AFTER).then(|| Trouble { why: t.why.clone(), kind: if t.played { TroubleKind::Lost } else { TroubleKind::Waiting } });
        }
        let channels = self.state.channels.load(Ordering::Relaxed) as usize;
        if channels > 1 && (self.left >= channels || self.right >= channels) {
            return Some(Trouble { why: format!("{} has {channels} outputs, so there's no {} and {}", t.name, self.left + 1, self.right + 1), kind: TroubleKind::Channels });
        }
        None
    }
}

/// A feed playing on a device; dropping it closes the device once nothing
/// else plays there.
pub struct Playing {
    key: String,
    id: u64,
    watch: OutputWatch,
    stop: Arc<AtomicBool>,
    feeder: Option<JoinHandle<()>>,
}

impl Playing {
    pub fn watch(&self) -> OutputWatch {
        self.watch.clone()
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.feeder.take() {
            let _ = t.join();
        }
        let unused = {
            let mut reg = registry().lock_ok();
            let empty = reg.get(&self.key).is_some_and(|d| {
                let mut feeds = d.feeds.lock_ok();
                feeds.retain(|f| f.id != self.id);
                feeds.is_empty()
            });
            if empty { reg.remove(&self.key) } else { None }
        };
        drop(unused);
    }
}

/// Plays 48 kHz stereo blocks from `rx` on output channels `left` and
/// `right` (1-based) of the device called `name`, which `opener` opens (used
/// only if no other feed has it already). `volume` is a linear gain (f32
/// bits). The device doesn't have to be there yet: it plays when it is.
pub(crate) fn play(name: &str, channels: (u32, u32), rx: Receiver<AudioBlock>, volume: Arc<AtomicU32>, opener: impl FnOnce() -> Opener) -> Result<Playing> {
    static IDS: AtomicU64 = AtomicU64::new(1);
    let key = name.trim().to_lowercase();
    let id = IDS.fetch_add(1, Ordering::Relaxed);
    let (left, right) = (channels.0.max(1) as usize - 1, channels.1.max(1) as usize - 1);
    // All under the registry lock, so another output closing can't take the
    // device away before this feed is on it.
    let (state, feeds) = {
        let mut reg = registry().lock_ok();
        if !reg.contains_key(&key) {
            reg.insert(key.clone(), DeviceOut::start(opener())?);
        }
        let d = &reg[&key];
        let rate = d.state.rate.load(Ordering::Acquire).max(1);
        d.feeds.lock_ok().push(Feed { id, left, right, line: Line::new(rate) });
        (d.state.clone(), d.feeds.clone())
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (stop2, state2) = (stop.clone(), state.clone());
    let follows = key.is_empty() || key == "default";
    let watch = OutputWatch { id, state, left, right, follows };
    let feeder = std::thread::Builder::new().name("audio output feed".into()).spawn(move || {
        let mut feeder: Option<Feeder> = None;
        while !stop2.load(Ordering::Relaxed) {
            let b = match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(b) => b,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            let rate = state2.rate.load(Ordering::Acquire);
            if rate == 0 {
                // (Nowhere to play it: it isn't kept for later.)
                feeder = None;
                continue;
            }
            if feeder.as_ref().is_none_or(|f| f.rate != rate) {
                feeder = Some(Feeder::new(rate));
            }
            let Some(f) = feeder.as_mut() else { continue };
            f.feed(&b.samples, f32::from_bits(volume.load(Ordering::Relaxed)), |put| {
                if let Some(feed) = feeds.lock_ok().iter_mut().find(|x| x.id == id) {
                    if feed.line.rate != rate as f64 {
                        feed.line = Line::new(rate);
                    }
                    put(&mut feed.line);
                }
            });
        }
    });
    let mut playing = Playing { key, id, watch, stop, feeder: None };
    playing.feeder = Some(feeder?);
    Ok(playing)
}

/// Made-up headphones that are plugged in while `plug` exists. What's in it,
/// if anything, is what they're called (write another name there, and the
/// system's output has changed).
#[cfg(not(any(target_os = "macos", windows)))]
pub(crate) fn pretend(name: &str, plug: std::path::PathBuf, mut fill: Fill, pulse: Arc<Pulse>) -> Result<Opened> {
    struct Stop(Arc<AtomicBool>);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    if !plug.exists() {
        anyhow::bail!("{name} isn't connected");
    }
    let read = |p: &std::path::Path| std::fs::read_to_string(p).ok();
    let called = read(&plug);
    let name = called.as_deref().map(str::trim).filter(|n| !n.is_empty()).unwrap_or(name).to_string();
    let stop = Arc::new(AtomicBool::new(false));
    let stop2 = stop.clone();
    std::thread::spawn(move || {
        let mut buf = vec![0.0f32; 960];
        while !stop2.load(Ordering::Relaxed) && read(&plug) == called {
            fill(&mut buf, 2);
            std::thread::sleep(Duration::from_millis(10));
        }
        pulse.lose("it was unplugged");
    });
    Ok(Opened { stream: Box::new(Stop(stop)), name, rate: MIX_RATE, channels: 2 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    /// A show heard on a device: the mix comes 10 ms at a time (a little
    /// unevenly), the device takes `ask` samples at a time on its own clock,
    /// `ppm` fast. The left side is a steady tone, the right a slow wave that
    /// tells how late it's heard. The computer stops for `pause` at the
    /// halfway point, then catches up.
    struct Heard {
        /// How late it was heard, for each second (seconds).
        late: Vec<f64>,
        /// The biggest step between two samples of the tone.
        step: f32,
        /// The most the speed changed by from one second to the next.
        wobble: f64,
    }

    fn show(rate: u32, ppm: f64, ask: usize, secs: f64, pause: f64) -> Heard {
        show_on(rate, ppm, ask, secs, pause, false)
    }

    /// `busy`: now and then a block of the mix is up to 30 ms late.
    fn show_on(rate: u32, ppm: f64, ask: usize, secs: f64, pause: f64, busy: bool) -> Heard {
        let mut line = Line::new(rate);
        let mut feeder = Feeder::new(rate);
        let true_rate = rate as f64 * (1.0 + ppm * 1e-6);
        let (mut blocks, mut taken) = (0u64, 0u64);
        let mut jitter = 12345u64;
        let mut arrives = 0.012;
        let (mut heard, mut last) = (Heard { late: Vec::new(), step: 0.0, wobble: 0.0 }, 0.0f32);
        let (mut i, mut q, mut window) = (0.0, 0.0, 0u32);
        let mut block = vec![0.0f32; BLOCK * 2];
        loop {
            let now = taken as f64 / true_rate;
            if now > secs {
                break;
            }
            while arrives <= now {
                for (k, f) in block.chunks_exact_mut(2).enumerate() {
                    let n = blocks * BLOCK as u64 + k as u64;
                    let t = (n % (MIX_RATE as u64)) as f64 / MIX_RATE as f64;
                    f[0] = ((t * 440.0 * TAU).sin() * 0.5) as f32;
                    f[1] = ((t * TAU).sin() * 0.5) as f32;
                }
                let speed = line.speed;
                feeder.feed(&block, 1.0, |put| put(&mut line));
                heard.wobble = heard.wobble.max((line.speed - speed).abs());
                blocks += 1;
                jitter = jitter.wrapping_mul(6364136223846793005).wrapping_add(1);
                arrives = (blocks + 1) as f64 * 0.01 + ((jitter >> 33) % 3000) as f64 * 1e-6;
                if busy && (jitter >> 20).is_multiple_of(70) {
                    arrives += ((jitter >> 40) % 30_000) as f64 * 1e-6;
                }
                if pause > 0.0 && arrives > secs / 2.0 && arrives < secs / 2.0 + pause {
                    arrives = secs / 2.0 + pause;
                }
            }
            let mut out = vec![[0.0f32; 2]; ask];
            line.take(ask, |k, f| out[k] = f);
            for f in out {
                heard.step = heard.step.max((f[0] - last).abs());
                last = f[0];
                let t = taken as f64 / true_rate;
                let (s, c) = (t * TAU).sin_cos();
                i += f[1] as f64 * s;
                q += f[1] as f64 * c;
                taken += 1;
                window += 1;
                if window == rate {
                    heard.late.push((-q).atan2(i).rem_euclid(TAU) / TAU);
                    (i, q, window) = (0.0, 0.0, 0);
                }
            }
        }
        heard
    }

    fn long_show(rate: u32, ppm: f64, ask: usize, secs: f64) {
        let h = show(rate, ppm, ask, secs, 0.0);
        let (first, last) = (h.late[60], h.late[h.late.len() - 1]);
        let (min, max) = h.late[60..].iter().fold((1.0f64, 0.0f64), |(a, b), l| (a.min(*l), b.max(*l)));
        eprintln!("{rate} Hz {ppm:+} ppm, {ask} at a time, {} min: {:.1} ms late after a minute, {:.1} at the end ({:.1} to {:.1}), biggest step {:.4}", secs / 60.0, first * 1e3, last * 1e3, min * 1e3, max * 1e3, h.step);
        assert!(max < 0.060, "never far behind: {max}");
        assert!(max - min < 0.015, "and steady: {min} to {max}");
        assert!(h.step < 0.033, "a click: {}", h.step);
    }

    /// Devices whose clocks aren't quite right, for as long as it takes them
    /// to be 180 ms out (an hour, for one 50 parts in a million out): what's
    /// heard stays as close behind the mix at the end as at the start, and
    /// the tone never clicks. (On its own it moves by up to 0.029 a sample.)
    #[test]
    fn headphones_dont_fall_behind_in_a_long_show() {
        long_show(48_000, -400.0, 512, 450.0);
        long_show(48_000, 400.0, 480, 450.0);
        long_show(44_100, -400.0, 1024, 450.0);
    }

    /// The same at a real clock's pace, for three hours (a few minutes to run).
    #[test]
    #[ignore]
    fn headphones_dont_fall_behind_in_three_hours() {
        long_show(48_000, -50.0, 512, 3.0 * 3600.0);
        long_show(48_000, 50.0, 512, 3.0 * 3600.0);
    }

    /// The computer stops for a tenth of a second: a short gap (faded, not
    /// clicked), and a moment later no later than before.
    #[test]
    fn a_hiccup_doesnt_leave_the_headphones_late() {
        let h = show(48_000, 30.0, 512, 60.0, 0.1);
        let (before, after) = (h.late[25], h.late[40]);
        eprintln!("{:.1} ms late before, {:.1} after, biggest step {:.4}", before * 1e3, after * 1e3, h.step);
        assert!((after - before).abs() < 0.010, "{before} {after}");
        assert!(h.step < 0.035, "a click: {}", h.step);
    }

    /// A busy computer, where the mix is up to 30 ms late now and then: the
    /// speed hardly moves from one second to the next (a held note would
    /// waver), and the headphones still keep up.
    #[test]
    fn a_busy_computer_doesnt_make_the_headphones_waver() {
        let h = show_on(48_000, 50.0, 512, 600.0, 0.0, true);
        let late = h.late[60..].iter().fold(0.0f64, |a, l| a.max(*l));
        eprintln!("the speed moves by up to {:.3} % in a second, {:.1} ms late at most", h.wobble * 100.0, late * 1e3);
        assert!(h.wobble < 0.001, "{}", h.wobble);
        assert!(late < 0.090, "{late}");
    }

    /// Bad moments make it keep more waiting. Once there's been plenty to
    /// spare for long enough it keeps less again, a step at a time, down to
    /// the usual; with little to spare it doesn't.
    #[test]
    fn what_was_kept_for_bad_moments_is_let_go_again() {
        let ms = |l: &Line, n: usize| n as f64 / l.rate * 1e3;
        let minutes = |l: &mut Line, m: usize| {
            for _ in 0..m * 60 {
                for _ in 0..100 {
                    l.push(&[0.1; 160]);
                    l.take(80, |_, _| {});
                }
                l.steer(8000);
            }
        };
        let grown = |waiting: usize| {
            let mut l = Line::new(8000);
            for _ in 0..5 {
                l.push(&[0.1; 1600]);
                l.take(80, |_, _| {});
                l.take(2000, |_, _| {});
                l.steer(8000);
            }
            assert!(ms(&l, l.reserve) > 30.0, "grown to {}", ms(&l, l.reserve));
            l.push(&vec![0.1; (l.reserve + 80) * 2]);
            l.take(80, |_, _| {});
            l.take(l.reserve - waiting, |_, _| {});
            l
        };
        let mut l = grown(280);
        let most = l.reserve;
        minutes(&mut l, 9);
        assert_eq!(l.reserve, most, "not yet");
        minutes(&mut l, 5);
        assert!(l.reserve < most, "a step back");
        minutes(&mut l, 120);
        assert_eq!(ms(&l, l.reserve), RESERVE_SECS * 1e3, "the usual, and no less");
        let mut l = grown(60);
        minutes(&mut l, 60);
        assert_eq!(l.reserve, most, "7.5 ms to spare: it needs what it has");
    }

    /// A device that's away is only taken over by itself. The first time, a
    /// name that has the asked-for one in it will do.
    #[test]
    fn someone_elses_headphones_arent_picked_up_mid_show() {
        assert_eq!(will_do("AirPods Pro", "AirPods Pro", None), Some(true));
        assert_eq!(will_do("Maya's AirPods Pro", "airpods pro", None), Some(false));
        assert_eq!(will_do("Speakers", "AirPods Pro", None), None);
        let had = Some("AirPods Pro");
        assert_eq!(will_do("AirPods Pro", "AirPods Pro", had), Some(true));
        assert_eq!(will_do("Maya's AirPods Pro", "AirPods Pro", had), None);
        // (Picked by part of its name to begin with: that one again.)
        assert_eq!(will_do("Maya's AirPods Pro", "AirPods", Some("Maya's AirPods Pro")), Some(false));
        assert_eq!(will_do("Sam's AirPods Pro", "AirPods", Some("Maya's AirPods Pro")), None);
    }

    /// Nor when a 🎧 solo opens the output afresh while yours are away: the
    /// ones that were open are remembered for as long as Cutaway runs.
    #[test]
    fn a_solo_doesnt_move_to_someone_elses_headphones() {
        let there = Arc::new(Mutex::new(Vec::new()));
        // What an output opened afresh plays on.
        let listen = |wanted: &str, now: &[&'static str]| {
            *there.lock_ok() = now.to_vec();
            let (there, wanted2) = (there.clone(), wanted.to_string());
            let (_tx, rx) = crossbeam_channel::bounded(1);
            let (said, opened) = crossbeam_channel::unbounded();
            let opener = move || -> Opener {
                Box::new(move |_, _| {
                    let o = open_again(&wanted2, |had| {
                        let there = there.lock_ok();
                        let pick = |exact| there.iter().find(|n| will_do(n, &wanted2, had) == Some(exact));
                        let name = pick(true).or_else(|| pick(false)).ok_or_else(|| anyhow::anyhow!("not connected"))?;
                        Ok(Opened { stream: Box::new(()), name: name.to_string(), rate: 48_000, channels: 2 })
                    });
                    let _ = said.send(o.as_ref().ok().map(|o| o.name.clone()));
                    o
                })
            };
            let _playing = play(wanted, (1, 2), rx, Arc::new(AtomicU32::new(1f32.to_bits())), opener).unwrap();
            opened.recv_timeout(Duration::from_secs(60)).expect("it was never opened")
        };
        let (yours, hers) = ("Solo test AirPods", "Maya's Solo test AirPods");
        // Asked for by the whole name, and by part of it.
        for wanted in [yours, "solo test air"] {
            assert_eq!(listen(wanted, &[yours]).as_deref(), Some(yours), "{wanted}");
            assert_eq!(listen(wanted, &[hers]), None, "{wanted}: hers were picked up");
            assert_eq!(listen(wanted, &[hers, yours]).as_deref(), Some(yours), "{wanted}: yours again when they're back");
        }
    }

    /// A made-up device: whether it's plugged in, what it last played on each
    /// of its four channels, and what's holding it open.
    #[derive(Default)]
    struct Desk {
        there: AtomicBool,
        stalled: AtomicBool,
        opened: AtomicU32,
        heard: Mutex<[f32; 4]>,
        pulse: Mutex<Option<Arc<Pulse>>>,
    }

    fn open_desk(d: &Arc<Desk>, mut fill: Fill, pulse: Arc<Pulse>) -> Result<Opened> {
        struct Stop(Arc<AtomicBool>);
        impl Drop for Stop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        if !d.there.load(Ordering::Relaxed) {
            anyhow::bail!("Desk phones isn't connected");
        }
        d.opened.fetch_add(1, Ordering::Relaxed);
        d.stalled.store(false, Ordering::Relaxed);
        *d.pulse.lock_ok() = Some(pulse);
        let stop = Arc::new(AtomicBool::new(false));
        let (stop2, d) = (stop.clone(), d.clone());
        std::thread::spawn(move || {
            let mut buf = vec![0.0f32; 480 * 4];
            while !stop2.load(Ordering::Relaxed) {
                if d.there.load(Ordering::Relaxed) && !d.stalled.load(Ordering::Relaxed) {
                    fill(&mut buf, 4);
                    d.heard.lock_ok().copy_from_slice(&buf[400..404]);
                } else {
                    *d.heard.lock_ok() = [0.0; 4];
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        Ok(Opened { stream: Box::new(Stop(stop)), name: "Desk phones".into(), rate: 48_000, channels: 4 })
    }

    /// Headphones that aren't there yet, are unplugged, stop working or have
    /// to be opened again all play again by themselves, with every feed that
    /// was on them, and what's wrong is said meanwhile.
    #[test]
    fn a_device_that_goes_plays_again_when_its_back() {
        let desk = Arc::new(Desk::default());
        let stop = Arc::new(AtomicBool::new(false));
        let feed = |channels: (u32, u32), level: f32| {
            let (tx, rx) = crossbeam_channel::bounded(64);
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let _ = tx.try_send(AudioBlock { pts: 0, rate: MIX_RATE, channels: 2, samples: vec![level; BLOCK * 2] });
                    std::thread::sleep(Duration::from_millis(4));
                }
            });
            let d = desk.clone();
            play("Desk phones (test)", channels, rx, Arc::new(AtomicU32::new(1.0f32.to_bits())), move || Box::new(move |f, p| open_desk(&d, f, p))).unwrap()
        };
        let wait = |what: &str, ok: &dyn Fn() -> bool| {
            let until = Instant::now() + Duration::from_secs(60);
            while !ok() {
                assert!(Instant::now() < until, "{what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let near = |a: f32, b: f32| (a - b).abs() < 0.02;
        let both = || {
            let h = *desk.heard.lock_ok();
            near(h[0], 0.2) && near(h[1], 0.2) && near(h[2], 0.4) && near(h[3], 0.4)
        };
        let (a, b) = (feed((1, 2), 0.2), feed((3, 4), 0.4));
        // Not plugged in yet.
        wait("says it isn't there", &|| a.watch().trouble().is_some_and(|t| t.kind == TroubleKind::Waiting && t.why.contains("isn't connected")));
        desk.there.store(true, Ordering::Relaxed);
        wait("plays once it's plugged in", &both);
        assert_eq!((a.watch().trouble(), b.watch().trouble()), (None, None));
        assert_eq!(desk.opened.load(Ordering::Relaxed), 1, "one device for both");
        // Unplugged, and plugged in again.
        desk.there.store(false, Ordering::Relaxed);
        desk.pulse.lock_ok().as_ref().unwrap().lose("Device disconnected");
        wait("says it's lost", &|| [&a, &b].iter().all(|p| p.watch().trouble().is_some_and(|t| t.kind == TroubleKind::Lost)));
        desk.there.store(true, Ordering::Relaxed);
        wait("plays again", &both);
        assert_eq!(a.watch().trouble(), None);
        // The system's default changed: opened again, and nothing to say.
        let n = desk.opened.load(Ordering::Relaxed);
        desk.pulse.lock_ok().as_ref().unwrap().lose("The stream configuration is no longer valid");
        wait("opened again", &|| desk.opened.load(Ordering::Relaxed) > n && both());
        // It stops taking sound without a word.
        let n = desk.opened.load(Ordering::Relaxed);
        desk.stalled.store(true, Ordering::Relaxed);
        wait("opened again after it stalled", &|| desk.opened.load(Ordering::Relaxed) > n && both());
        // Channels it doesn't have.
        let c = feed((5, 6), 0.1);
        assert!(c.watch().trouble().is_some_and(|t| t.why.contains("has 4 outputs")), "{:?}", c.watch().trouble());
        drop((a, b, c));
        assert!(registry().lock_ok().get("desk phones (test)").is_none(), "closed once nothing plays there");
        stop.store(true, Ordering::Relaxed);
    }
}
