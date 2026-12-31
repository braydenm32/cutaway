//! The media engine: captures every source, composites the program on the
//! GPU, mixes audio, and feeds the recorder and the live stream.
//!
//! ```text
//!  camera ─► SourceSlot ─┬─► compositor (GPU) ─┬─► program monitor + multiview
//!                        │        ▲            ├─► [program file]
//!                        │   switcher layout   └─► [stream encoder] ─► RTMP / SRT
//!                        └─► [ISO file]
//!  audio in ─► mixer (drift-corrected) ─┬─► meters
//!         │                             ├─► [AAC for every file]
//!         │                             └─► [stream AAC]
//!         └─► [WAV file]
//! ```
//! Everything is timestamped on one host clock. The compositor renders a
//! little behind real time (`VIDEO_LATENCY`) so every source's frame for an
//! instant has arrived; the mixer does the same for audio. Recordings and
//! streams start and end on the program's frame grid, so all files line up.
//! Branches in [brackets] are taps that exist only while recording or live.

pub mod audio;
pub mod autoswitch;
pub mod camcheck;
pub mod captions;
pub mod compositor;
pub mod clips;
pub mod cutout;
pub mod decode;
pub mod dsp;
pub mod encode;
pub mod export;
pub mod feed;
pub mod framing;
pub mod ptz;
pub mod vertical;
pub mod web;
pub mod youtube_event;
pub mod replay;
pub mod rotation;
pub mod graphics;
pub mod guests;
pub mod health;
pub mod inputs;
pub mod journal;
pub mod lipsync;
pub mod ndi;
pub mod netsrc;
pub mod opus;
pub mod pads;
pub mod parts;
pub mod player;
pub mod podcast;
pub mod precheck;
pub mod recorder;
pub mod sessions;
pub mod shaping;
pub mod sources;
pub mod stinger;
pub mod streamer;
pub mod switcher;
pub mod take;
pub mod text;
pub mod timers;
pub mod title_looks;
pub mod watchdog;

use crate::util::LockExt;
use crate::config::{parse_color, Config, TransitionMode};
use crate::media::{clock, AudioBlock, Ns, VideoFrame, NS_PER_SEC};
use anyhow::{bail, Context, Result};
use audio::{InputShared, MixInput, MixShared, MixTaps};
use compositor::{Compositor, CompositorSettings, Wants};
use crossbeam_channel::{bounded, Sender};
use sources::SourceSlot;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use streamer::{StreamSession, StreamStatus};
use youtube_event::YoutubeEvent;
use switcher::Switcher;

pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// How far behind real time the program is rendered, so that every
/// source's frame for that instant has been delivered.
pub const VIDEO_LATENCY: Ns = 50_000_000;

// ---------------------------------------------------------------------------
// Shared state the UI reads

pub struct Frame {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// Latest preview picture (program monitor or a multiview tile).
pub struct FrameSlot {
    frame: Mutex<Option<Arc<Frame>>>,
    generation: AtomicU64,
    last: Mutex<Option<Instant>>,
    born: Instant,
    /// When someone last asked for the picture (ms after `born`, +1; 0:
    /// never). The compositor only keeps a slot fresh while it's looked at.
    read: AtomicU64,
}

/// A picture asked for within this long counts as being looked at. (The
/// phone asks every 0.7 s.)
const READ_WINDOW: Duration = Duration::from_millis(1500);
/// Pictures nobody looks at still come this often: "no signal" and the
/// pre-show check go by how old the picture is.
const UNREAD_EVERY: Duration = Duration::from_secs(1);

impl FrameSlot {
    pub fn new() -> Arc<Self> {
        Arc::new(FrameSlot { frame: Mutex::new(None), generation: AtomicU64::new(0), last: Mutex::new(None), born: Instant::now(), read: AtomicU64::new(0) })
    }
    pub(crate) fn put(&self, f: Frame) {
        *self.frame.lock_ok() = Some(Arc::new(f));
        *self.last.lock_ok() = Some(Instant::now());
        self.generation.fetch_add(1, Ordering::Release);
    }
    /// The picture hasn't changed but is still current (its source still
    /// sends the same still picture).
    pub(crate) fn touch(&self) {
        let mut last = self.last.lock_ok();
        if last.is_some() {
            *last = Some(Instant::now());
        }
    }
    /// (generation, frame); generation changes whenever a new frame arrives.
    /// Asking counts as looking at it (see `wanted`).
    pub fn latest(&self) -> Option<(u64, Arc<Frame>)> {
        self.read.store(self.born.elapsed().as_millis() as u64 + 1, Ordering::Relaxed);
        let f = self.frame.lock_ok().clone()?;
        Some((self.generation.load(Ordering::Acquire), f))
    }
    /// Someone asked for the picture lately.
    pub(crate) fn read_recently(&self) -> bool {
        self.read_at(Instant::now())
    }
    fn read_at(&self, now: Instant) -> bool {
        match self.read.load(Ordering::Relaxed) {
            0 => false,
            r => now.saturating_duration_since(self.born + Duration::from_millis(r - 1)) <= READ_WINDOW,
        }
    }
    /// Worth making a new picture for: looked at lately, or due its
    /// once-a-second picture.
    pub(crate) fn wanted(&self) -> bool {
        self.wanted_at(Instant::now())
    }
    fn wanted_at(&self, now: Instant) -> bool {
        self.read_at(now) || self.last.lock_ok().is_none_or(|t| now.saturating_duration_since(t) >= UNREAD_EVERY)
    }
    /// Forget the picture.
    pub fn clear(&self) {
        *self.frame.lock_ok() = None;
        self.generation.fetch_add(1, Ordering::Release);
    }
    /// How long since the last frame (None if there's never been one).
    pub fn since_last(&self) -> Option<Duration> {
        self.last.lock_ok().map(|t| t.elapsed())
    }
    /// How long it's been waiting for pictures.
    pub fn age(&self) -> Duration {
        self.born.elapsed()
    }
    /// True when frames have stopped arriving.
    pub fn stale(&self, after: Duration) -> bool {
        self.last.lock_ok().map(|t| t.elapsed() > after).unwrap_or(true)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub struct LogLine {
    /// Its place among every line written (the log keeps the last 200).
    pub seq: u64,
    pub time: String,
    pub level: LogLevel,
    pub text: String,
}

/// A remote guest joined or left a guest spot.
#[derive(Debug, Clone, PartialEq)]
pub struct GuestNote {
    /// "Maya joined as Guest 1".
    pub text: String,
    /// The guest spot (a source's name).
    pub source: String,
    pub left: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Meter {
    pub peak_db: Vec<f32>,
    pub rms_db: Vec<f32>,
}

#[derive(Debug, Clone, Default)]
pub enum RecState {
    #[default]
    Idle,
    Recording {
        since: Instant,
        folder: PathBuf,
    },
    Finalizing {
        folder: PathBuf,
        /// What it's doing now, and how far along it is (0 to 1).
        step: String,
        done: f32,
        /// Megabytes a slow drive still has to take, while that's what it's
        /// waiting for (0: it isn't).
        left_mb: u64,
    },
}

impl RecState {
    /// What saving is doing now, for the top bar and the remotes (None: it
    /// isn't saving). `next`: Record is waiting for it to finish.
    pub fn saving_line(&self, next: Option<&str>) -> Option<String> {
        let RecState::Finalizing { step, left_mb, .. } = self else { return None };
        let what = next.unwrap_or(step);
        Some(if *left_mb > 0 { format!("{what}: {left_mb} MB still to go to a slow drive") } else { what.to_string() })
    }
}

/// Inputs' levels from the meters (see `Engine::input_levels`).
pub fn input_levels(meters: &HashMap<String, Meter>, n: usize) -> Vec<Option<f32>> {
    (0..n).map(|i| meters.get(&format!("a{i}")).map(|m| m.peak_db.iter().copied().fold(-120.0f32, f32::max))).collect()
}

#[derive(Default)]
pub struct Status {
    /// Keys: "a0", "a1", ... for inputs, "mix" for the program mix.
    pub meters: HashMap<String, Meter>,
    pub log: VecDeque<LogLine>,
    /// How many lines have ever been written.
    pub logged: u64,
    /// Warnings to put on screen, not just in the log (taken by the desk).
    pub alerts: Vec<String>,
    /// Remote guests joining and leaving, for a passing message (taken by
    /// the desk, which knows what's on air).
    pub guest_notes: Vec<GuestNote>,
    /// The cues of scenes automatic switching took (taken by the desk,
    /// which runs cues, as for a take by hand).
    pub auto_cues: Vec<Vec<String>>,
    pub rec: RecState,
    pub last_take: Option<recorder::TakeReport>,
    /// Recordings that are saved, their podcast included, for the automatic
    /// upload (taken by the desk). Each one, also when the next recording
    /// was quicker than the podcast.
    pub saved_takes: Vec<recorder::TakeReport>,
    /// Record was pressed while the last recording is still being saved: the
    /// next one starts as soon as it is.
    pub rec_next: bool,
    /// Names of sources/inputs that aren't delivering.
    pub offline: HashSet<String>,
    /// Why a source couldn't open, when it's something to do (the camera
    /// isn't allowed), for its tile: by name (review B3).
    pub why_offline: HashMap<String, String>,
    /// Set when writing a file fails (e.g. disk full); the take should be stopped.
    pub rec_failed: Option<String>,
    /// Unrecoverable engine error.
    pub fatal: Option<String>,
    pub stream: StreamStatus,
    /// Sources, files and inputs keeping up (updated every second).
    pub health: health::Health,
    /// Recording drive and backup drive.
    pub disk: Option<health::DiskStatus>,
    pub backup_disk: Option<health::DiskStatus>,
    /// Markers in the take being recorded.
    pub markers: usize,
    /// When the recording mix was last above `health::SILENT_DB` (set by
    /// the mixer; the health monitor turns it into "no sound").
    pub mix_heard: Option<Instant>,
    pub loudness: audio::MixLoudness,
    pub auto_switch: autoswitch::AutoStatus,
    /// Work after a take (making the podcast copy): what, and how far (0..1).
    pub background: Option<(String, f32)>,
}

impl Status {
    pub fn push(&mut self, level: LogLevel, text: impl Into<String>) {
        let text = text.into();
        if self.log.back().is_some_and(|l| l.text == text) {
            return;
        }
        match level {
            LogLevel::Error => eprintln!("error: {text}"),
            LogLevel::Warning => eprintln!("warning: {text}"),
            LogLevel::Info => eprintln!("{text}"),
        }
        self.logged += 1;
        self.log.push_back(LogLine { seq: self.logged, time: chrono::Local::now().format("%H:%M:%S").to_string(), level, text });
        while self.log.len() > 200 {
            self.log.pop_front();
        }
    }

    /// What was reported as fatal (`said`) works again. Something else
    /// that's fatal stays.
    fn recovered(&mut self, said: &str) {
        if self.fatal.as_deref() == Some(said) {
            self.fatal = None;
        }
    }
}

/// A source's recent pictures for replays (see `Engine::angles`).
pub(crate) type Angle = (String, Arc<clips::ClipBuffer>, Option<Arc<ptz::VirtualPtz>>);

pub struct SourceHandle {
    /// Identity (`SourceConfig::uid`).
    pub uid: u64,
    pub name: String,
    /// Multiview tile.
    pub preview: Arc<FrameSlot>,
    pub size: (u32, u32),
    pub fps: u32,
    /// Recorded to a file of its own.
    pub record: bool,
    /// A close-up saved as a crop of this wide camera's file instead
    /// (its identity).
    pub crop_of: Option<u64>,
    pub slot: Arc<SourceSlot>,
    pub input: Arc<inputs::VideoInput>,
}

impl SourceHandle {
    pub fn description(&self) -> String {
        self.input.description()
    }
}

pub struct AudioHandle {
    /// Identity (`AudioConfig::uid`).
    pub uid: u64,
    pub name: String,
    pub record: bool,
    pub split: bool,
    pub shared: Arc<InputShared>,
    pub input: Arc<inputs::AudioInputDev>,
}

impl AudioHandle {
    pub fn description(&self) -> String {
        self.input.description()
    }
}

#[derive(Debug, Clone)]
pub struct EngineInfo {
    pub compositor: String,
    pub canvas: (u32, u32),
    pub fps: u32,
}

/// Watcher ids for NDI outputs count from here (clear of everything else that
/// watches a camera: see `cutout::WATCHER_IDS`).
const NDI_WATCHERS: u64 = 1 << 50;

/// Running NDI outputs.
pub struct NdiOutputs {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    video_tap: Option<u64>,
    mix_tap: Option<u64>,
    watchers: Vec<(Arc<SourceSlot>, u64)>,
    connections: Arc<AtomicU32>,
}

/// Consumers of composited video.
#[derive(Default)]
pub struct VideoTaps {
    pub program: Option<ProgramTap>,
    pub stream: Option<StreamTap>,
    /// The vertical version: recorded, and streamed.
    pub tall: Option<ProgramTap>,
    pub tall_stream: Option<StreamTap>,
    /// The program without graphics, recorded.
    pub clean: Option<ProgramTap>,
    /// Other consumers of every program frame (the virtual camera).
    pub listeners: Vec<(u64, Sender<VideoFrame>)>,
}

pub struct ProgramTap {
    pub tx: Sender<VideoFrame>,
    /// First frame time wanted.
    pub from: Ns,
}

pub struct StreamTap {
    pub tx: Sender<VideoFrame>,
    pub from: Ns,
    pub size: (u32, u32),
    pub fps: u32,
}

/// Time of frame `k` on a frame grid.
pub fn grid_time(k: i64, fps: u32) -> Ns {
    (k as i128 * NS_PER_SEC as i128 / fps.max(1) as i128) as Ns
}

/// Index of the first grid point at or after `t`.
pub fn grid_index(t: Ns, fps: u32) -> i64 {
    let mut k = (t as i128 * fps.max(1) as i128 / NS_PER_SEC as i128) as i64;
    while grid_time(k, fps) < t {
        k += 1;
    }
    k
}

/// Next program frame time comfortably in the future (start/end of a take
/// or stream).
pub fn next_boundary(fps: u32) -> Ns {
    grid_time(grid_index(clock::now() + 20_000_000, fps), fps)
}

/// The longest side of the program's background picture (a bigger one is
/// made smaller as it's loaded).
const MAX_BACKGROUND: u32 = 8192;

/// Crop/colour/key per source and the frame style, as the compositor uses them.
pub struct LookState {
    pub generation: u64,
    pub looks: Vec<crate::config::SourceLook>,
    pub style: crate::config::FrameStyle,
}

/// The vertical version's settings, for the compositor.
pub struct TallState {
    pub generation: u64,
    pub cfg: crate::config::VerticalConfig,
    /// The sources' names (to find layouts and framing by name).
    pub names: Vec<String>,
}

type CaptionsSlot = Arc<Mutex<Option<(u64, Arc<captions::Captions>)>>>;

/// The sources and inputs as they are now, for the background work that
/// watches them (the watchdog, the health figures). It changes when they're
/// added, removed or moved.
#[derive(Default)]
pub struct Lineup {
    pub generation: u64,
    pub video: Vec<Arc<inputs::VideoInput>>,
    pub audio: Vec<Arc<inputs::AudioInputDev>>,
}

pub type SharedLineup = Arc<Mutex<Lineup>>;

/// Media players set to start from the top when they go on air, going on
/// air with `scene`: back to the start.
fn restart_players(switcher: &Switcher, cfg: &Config, scene: &crate::scene::Scene, player: impl Fn(usize) -> Option<Arc<player::PlayerControl>>) {
    let live = switcher.live().sources();
    for i in scene.sources() {
        if !live.contains(&i) && cfg.sources.get(i).is_some_and(|s| s.media.restart_on_air) {
            if let Some(p) = player(i) {
                p.send(player::PlayerCmd::Restart);
            }
        }
    }
}

/// A new line-up of sources for the compositor thread, which takes it up
/// between frames (with the switcher, so what's on air follows).
struct CompLineup {
    generation: u64,
    /// For each source now: the number it had (None: new, or restarted).
    from: Vec<Option<usize>>,
    /// The same, for the scenes: a source that restarts keeps its place in them.
    same: Vec<Option<usize>>,
    /// Those that restart and were showing a picture: it stays up meanwhile.
    restarting: Vec<Option<usize>>,
    sizes: Vec<(u32, u32)>,
    slots: Vec<Arc<SourceSlot>>,
    thumbs: Vec<Arc<FrameSlot>>,
    masks: Vec<Arc<cutout::MaskSlot>>,
    looks: Vec<crate::config::SourceLook>,
    style: crate::config::FrameStyle,
    aspects: Vec<f32>,
    uids: Vec<u64>,
}

pub struct Engine {
    cfg: Arc<Mutex<Config>>,
    pub info: EngineInfo,
    pub sources: Vec<SourceHandle>,
    pub audio: Vec<AudioHandle>,
    pub program_preview: Arc<FrameSlot>,
    /// The vertical version's monitor picture (while it's on).
    pub tall_preview: Arc<FrameSlot>,
    tall: Arc<Mutex<TallState>>,
    /// The preview bus (next scene), when preview/program switching is on.
    pub preview_bus: Arc<FrameSlot>,
    pub graphics: Arc<graphics::Graphics>,
    /// Graphics taking turns.
    pub rotations: Arc<rotation::Rotations>,
    looks: Arc<Mutex<LookState>>,
    /// Width of the program monitor picture.
    pub preview_width: Arc<AtomicU32>,
    pub switcher: Arc<Switcher>,
    pub status: Arc<Mutex<Status>>,
    video_taps: Arc<Mutex<VideoTaps>>,
    mix_taps: MixTaps,
    tap_ids: AtomicU64,
    stream: Mutex<Option<StreamSession>>,
    stream_started: Mutex<Option<Ns>>,
    take: Mutex<Option<recorder::Take>>,
    /// Background jobs finishing files/streams; joined on shutdown.
    finalizers: Mutex<Vec<JoinHandle<()>>>,
    /// The scheduled YouTube event: see `youtube_event`. (The window puts
    /// its own here, which goes from one engine to the next.)
    pub youtube_event: Arc<YoutubeEvent>,
    /// Set when Cutaway quits: a podcast copy being made stops (quitting
    /// doesn't wait for it).
    pub podcast_stop: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    waker: Waker,
    pub mix: Arc<MixShared>,
    take_monitor: Arc<Mutex<Option<health::TakeMonitor>>>,
    pub auto: Arc<autoswitch::AutoShared>,
    /// Headphone output: (device, source, tap id, running output).
    monitor: Mutex<Option<(String, String, u64, crate::platform::audio_play::Playing)>>,
    /// Extra outputs (presenters' headphones, mix-minus returns).
    outputs: Mutex<Vec<RunningOutput>>,
    /// The headphones and outputs by name, for the health monitor.
    playing: health::Outputs,
    /// Sound pads (played through the "pads" input strip).
    pub pads: Arc<pads::PadBank>,
    /// The last stretch of the recording, for instant clips.
    clips: Arc<clips::ClipBuffer>,
    /// The last stretch of each source's own file, for replays from any
    /// camera: (source name, its buffer). Empty when not recording. A
    /// close-up saved as a crop has its wide camera's buffer and its own
    /// shot, cut from it when replayed.
    angles: Mutex<Vec<Angle>>,
    /// The stinger transition's video.
    pub stinger: Arc<stinger::StingerPlayer>,
    /// Instant replays.
    pub replay: Arc<replay::ReplayPlayer>,
    replay_label: Arc<AtomicBool>,
    /// NDI outputs, and what they were started for.
    ndi_out: Mutex<Option<(crate::config::NdiOutConfig, NdiOutputs)>>,
    monitor_volume: Arc<AtomicU32>,
    /// The virtual camera, while on: (tap id, sender).
    vcam: Mutex<Option<(u64, Box<dyn sources::Running>)>>,
    /// Live captions (with the mix tap feeding them) and their settings.
    captions: CaptionsSlot,
    captions_cfg: Mutex<Option<crate::config::CaptionsConfig>>,
    /// They're on, but their speech model isn't downloaded yet.
    captions_waiting: AtomicBool,
    /// Background removal: each source's masks, and what makes them.
    masks: Vec<Arc<cutout::MaskSlot>>,
    cutouts: Mutex<Vec<CutoutState>>,
    /// Sound from sources and players, by name (for inputs added later).
    hub: Arc<feed::AudioHub>,
    /// Every source's saved camera ID, shared with the sources.
    camera_ids: sources::CameraIds,
    /// The line-up, for the watchdog and health figures.
    lineup: SharedLineup,
    /// The inputs by name, for automatic switching.
    auto_inputs: Arc<Mutex<Vec<(String, Arc<InputShared>)>>>,
    /// A line-up waiting for the compositor, the last it took up, and a count.
    comp_lineup: Arc<Mutex<Option<CompLineup>>>,
    comp_done: Arc<AtomicU64>,
    comp_lineups: AtomicU64,
}

/// An extra audio output while it runs.
struct RunningOutput {
    cfg: crate::config::AudioOutput,
    tap: u64,
    volume: Arc<AtomicU32>,
    running: crate::platform::audio_play::Playing,
}

/// An output's feed: the mix it takes, without the inputs it leaves out
/// (by name), with talkback if it has it.
fn output_kind_for(o: &crate::config::AudioOutput, inputs: &[String]) -> audio::MixKind {
    let mut minus = 0u64;
    for name in &o.minus {
        if let Some(i) = inputs.iter().position(|a| a.trim().eq_ignore_ascii_case(name.trim())) {
            if i < 64 {
                minus |= 1 << i;
            }
        }
    }
    audio::MixKind::Feed { stream: o.mix.trim().eq_ignore_ascii_case("stream"), minus, talkback: o.talkback }
}

fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db.clamp(-60.0, 12.0) / 20.0)
}

/// The talkback mic's input number, if one is set and exists.
fn talkback_index(cfg: &Config) -> Option<usize> {
    let name = cfg.mix.talkback_input.trim();
    (!name.is_empty()).then(|| cfg.audio.iter().position(|a| a.name.trim().eq_ignore_ascii_case(name))).flatten()
}

/// Background removal for one source.
#[derive(Default)]
enum CutoutState {
    #[default]
    Off,
    On(u8, #[allow(dead_code)] cutout::Cutout), // runs while held
    /// Couldn't start with this quality (not retried until it changes).
    Failed(u8),
}

/// The one meaning of "offline", everywhere it's shown or acted on (the
/// dropped-source banner and cut-away, the phone and OSC, the pre-show
/// check): the watchdog has found it silent and marked it (`marked`), and
/// it still isn't delivering. (A camera that just came back is online at
/// once, before the watchdog's next look.)
pub fn is_offline(alive: bool, marked: bool) -> bool {
    marked && !alive
}

impl Engine {
    /// Video source `i` is offline (see `is_offline`).
    pub fn source_offline(&self, i: usize) -> bool {
        let Some(s) = self.sources.get(i) else { return false };
        let marked = self.status.lock_ok().offline.contains(&s.name);
        is_offline(s.input.alive(), marked)
    }

    /// Audio input `i` is offline (see `is_offline`). Sound that comes
    /// from a media player or a network source comes and goes, and never is.
    pub fn input_offline(&self, i: usize) -> bool {
        let Some(a) = self.audio.get(i) else { return false };
        if a.input.from_source() {
            return false;
        }
        let marked = self.status.lock_ok().offline.contains(&a.name);
        is_offline(a.input.alive(), marked)
    }
}

impl Engine {
    /// Open every source, start the compositor and mixer. An unexpected
    /// failure anywhere becomes an error message rather than a crash.
    pub fn start(cfg: &Config, waker: Waker) -> Result<Engine> {
        crate::util::guard("Starting the show", || Self::start_inner(cfg, waker))
    }

    fn start_inner(cfg: &Config, waker: Waker) -> Result<Engine> {
        cfg.validate()?;
        let mut cfg = cfg.with_framed_rates();
        // (The app gives them identities; started on its own, it has none yet.)
        cfg.assign_uids();
        let cfg = &cfg;
        let mut device_cache = inputs::DeviceCache::default();
        let status = Arc::new(Mutex::new(Status::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (cw, ch, fps) = (cfg.program.width, cfg.program.height, cfg.program.fps);

        // ---- compositor ------------------------------------------------------
        let bg = parse_color(&cfg.program.background_color).unwrap_or(0xff10131a);
        let background_image = match &cfg.program.background_image {
            Some(p) if !p.as_os_str().is_empty() => match image::open(p) {
                // (Graphics cards refuse a picture past a size: 16384 across on most.)
                Ok(img) if img.width().max(img.height()) > MAX_BACKGROUND => Some(img.resize(MAX_BACKGROUND, MAX_BACKGROUND, image::imageops::FilterType::Triangle).to_rgba8()),
                Ok(img) => Some(img.to_rgba8()),
                Err(e) => {
                    status.lock_ok().push(LogLevel::Warning, format!("Background image {}: {e}", p.display()));
                    None
                }
            },
            _ => None,
        };
        let comp_settings = CompositorSettings {
            canvas: (cw, ch),
            background_rgb: [(bg >> 16) as u8, (bg >> 8) as u8, bg as u8],
            background_image,
            preview_width: cfg.program.preview_width.clamp(160, cw),
            thumb_width: cfg.program.multiview_width.clamp(64, 1920),
        };
        let mut comp = crate::util::guard("Starting the graphics card", || Compositor::new(&comp_settings)).context("getting the graphics card ready")?;
        let compositor_name = comp.adapter_name.clone();

        // ---- video sources -----------------------------------------------------
        // A device that can't be opened now is retried in the background
        // (see watchdog), so plugging it in later just works.
        let hub = feed::AudioHub::new();
        let pads = pads::PadBank::new(&cfg.pads);
        *hub.pads.lock_ok() = Some(pads.clone());
        let mut sources = Vec::new();
        let mut aspects = Vec::new();
        // Every source's frames first: an auto-framed or virtual PTZ source
        // is cut from another (and keeps that camera's delay).
        let delay_of = |sc: &crate::config::SourceConfig| {
            let parent = sc.cut_from().and_then(|from| cfg.sources.iter().find(|p| p.name.trim().eq_ignore_ascii_case(from)));
            parent.unwrap_or(sc).delay_ms
        };
        let slots: Vec<Arc<SourceSlot>> = cfg.sources.iter().enumerate().map(|(i, sc)| SourceSlot::new(i, delay_of(sc), VIDEO_LATENCY)).collect();
        let peers: Arc<Vec<(String, Arc<SourceSlot>)>> = Arc::new(cfg.sources.iter().zip(&slots).map(|(sc, s)| (sc.name.clone(), s.clone())).collect());
        let camera_ids: sources::CameraIds = Arc::new(Mutex::new(sources::camera_ids_of(&cfg.sources)));
        let inputs: Vec<Arc<inputs::VideoInput>> = cfg.sources.iter().enumerate().map(|(i, sc)| inputs::VideoInput::new(i, sc.clone(), slots[i].clone(), hub.clone(), peers.clone(), camera_ids.clone(), None)).collect();
        let devs: Vec<Vec<crate::devices::DeviceInfo>> = cfg.sources.iter().map(|sc| device_cache.video(&sc.device).to_vec()).collect();
        // Opened side by side: cameras can take a second or more each to
        // start, and the window waits for this.
        let opened: Vec<Result<String>> = std::thread::scope(|scope| {
            let jobs: Vec<_> = inputs.iter().zip(&devs).map(|(input, devs)| scope.spawn(move || input.open(devs))).collect();
            jobs.into_iter().map(|j| j.join().unwrap_or_else(|_| Err(anyhow::anyhow!("opening it failed unexpectedly")))).collect()
        });
        for (((i, sc), input), opened) in cfg.sources.iter().enumerate().zip(inputs).zip(opened) {
            let slot = slots[i].clone();
            match opened {
                Err(e) => {
                    let mut st = status.lock_ok();
                    // (Screen Recording not allowed won't fix itself: no
                    // "connects when available" after "restart".)
                    let msg = format!("{e:#}");
                    if msg.contains(crate::platform::capture::SCREEN_NOT_ALLOWED) {
                        st.push(LogLevel::Error, format!("{}: {msg}.", sc.name));
                    } else {
                        st.push(LogLevel::Error, format!("{}: {msg}. It will connect automatically when available.", sc.name));
                    }
                    st.offline.insert(sc.name.clone());
                    if let Some(why) = tile_reason(&format!("{e:#}")) {
                        st.why_offline.insert(sc.name.clone(), why);
                    }
                }
                Ok(_) => {
                    if let Some(p) = input.framing().and_then(|f| f.problem.lock_ok().clone()) {
                        status.lock_ok().push(LogLevel::Warning, format!("{}: showing the whole picture ({p})", sc.name));
                    }
                }
            }
            comp.add_source(sc.width, sc.height);
            aspects.push(sc.look.cropped_aspect(sc.width as f32 / sc.height as f32));
            sources.push(SourceHandle {
                uid: sc.uid,
                name: sc.name.clone(),
                preview: FrameSlot::new(),
                size: (sc.width, sc.height),
                fps: sc.fps,
                record: sc.records_own_file(&cfg.sources),
                crop_of: sc.recorded_as_crop_of(&cfg.sources).map(|w| w.uid),
                slot,
                input,
            });
        }

        // ---- audio -------------------------------------------------------------
        let mut audio = Vec::new();
        let mut mix_inputs = Vec::new();
        for (i, ac) in cfg.audio.iter().enumerate() {
            let (tx, rx) = bounded(1000);
            let shared = InputShared::new(ac);
            let input = inputs::AudioInputDev::new(i, ac.clone(), tx, shared.clone(), hub.clone());
            input.set_claimed(inputs::claimed_by_others(&cfg.audio, i));
            let devs = device_cache.audio(&ac.device).to_vec();
            match input.open(&devs) {
                Ok((_, Some(note))) => status.lock_ok().push(LogLevel::Warning, format!("{}: {note}", ac.name)),
                Ok(_) => {}
                Err(e) => {
                    let mut st = status.lock_ok();
                    st.push(LogLevel::Error, format!("{}: {e:#}. It will connect automatically when available.", ac.name));
                    st.offline.insert(ac.name.clone());
                }
            }
            mix_inputs.push(MixInput {
                rx,
                left: ac.program_left,
                right: ac.program_right,
                delay: ac.delay_ms as i64 * 1_000_000,
                shared: shared.clone(),
                gaps_expected: input.gaps_expected(),
            });
            audio.push(AudioHandle { uid: ac.uid, name: ac.name.clone(), record: ac.record, split: ac.split_channels, shared, input });
        }
        let mix_taps: MixTaps = Arc::new(Mutex::new(Vec::new()));
        let mix = MixShared::new(&cfg.mix);
        mix.set_stream_shown(stream_meter_shown(&cfg));
        mix.set_talkback_input(talkback_index(cfg));

        let mut threads = Vec::new();
        {
            let (taps, status, stop, mix) = (mix_taps.clone(), status.clone(), stop.clone(), mix.clone());
            let names: Vec<String> = audio.iter().map(|a| a.name.clone()).collect();
            threads.push(
                std::thread::Builder::new()
                    .name("mixer".into())
                    .spawn(move || audio::run_mixer(mix_inputs, names, taps, mix, status, stop, audio::MIX_LATENCY))?,
            );
        }

        // ---- switcher + compositor thread --------------------------------------
        let scenes = cfg.effective_scenes();
        let mut initial = scenes.first().cloned().unwrap_or_else(|| crate::scene::grid(sources.len()));
        initial.retain_sources(sources.len());
        let switcher = Arc::new(Switcher::new((cw, ch), aspects, initial));
        switcher.set_uids(sources.iter().map(|s| s.uid).collect());
        switcher.set_style(cfg.transition.direction, &cfg.transition.dip_color);
        let program_preview = FrameSlot::new();
        let tall_preview = FrameSlot::new();
        let tall = Arc::new(Mutex::new(TallState { generation: 1, cfg: cfg.vertical.clone(), names: cfg.sources.iter().map(|s| s.name.clone()).collect() }));
        let preview_bus = FrameSlot::new();
        let graphics = graphics::Graphics::new(&cfg.colored_graphics(), (cw, ch), timers::Timers::new());
        graphics.set_people(cfg.sources.iter().map(graphics::Person::of).collect());
        let looks = Arc::new(Mutex::new(LookState { generation: 1, looks: cfg.sources.iter().map(|s| s.look.clone()).collect(), style: cfg.style.clone() }));
        let preview_width = Arc::new(AtomicU32::new(cfg.program.preview_width));
        let video_taps = Arc::new(Mutex::new(VideoTaps::default()));
        let compositor_skips = Arc::new(AtomicU64::new(0));
        let captions_slot: CaptionsSlot = Arc::new(Mutex::new(None));
        let masks: Vec<Arc<cutout::MaskSlot>> = sources.iter().map(|_| cutout::MaskSlot::new()).collect();
        let stinger = Arc::new(stinger::StingerPlayer::new((cw, ch)));
        stinger.configure(&cfg.transition.stinger);
        let replay = Arc::new(replay::ReplayPlayer::new((cw, ch)));
        let replay_label = Arc::new(AtomicBool::new(cfg.replay.label));
        let comp_lineup: Arc<Mutex<Option<CompLineup>>> = Arc::new(Mutex::new(None));
        let comp_done = Arc::new(AtomicU64::new(0));
        {
            let ctx = CompositorLoop {
                lineup: comp_lineup.clone(),
                lineup_done: comp_done.clone(),
                stinger: stinger.clone(),
                replay: replay.clone(),
                replay_label: replay_label.clone(),
                comp,
                slots: sources.iter().map(|s| s.slot.clone()).collect(),
                thumbs: sources.iter().map(|s| s.preview.clone()).collect(),
                preview: program_preview.clone(),
                preview_bus: preview_bus.clone(),
                tall: tall.clone(),
                tall_generation: 0,
                tall_on: None,
                tall_preview: tall_preview.clone(),
                graphics: graphics.clone(),
                looks: looks.clone(),
                looks_generation: 0,
                preview_width: preview_width.clone(),
                switcher: switcher.clone(),
                taps: video_taps.clone(),
                status: status.clone(),
                stop: stop.clone(),
                waker: waker.clone(),
                fps,
                skips: compositor_skips.clone(),
                captions: captions_slot.clone(),
                masks: masks.clone(),
            };
            threads.push(std::thread::Builder::new().name("compositor".into()).spawn(move || ctx.run())?);
        }

        // ---- remote guests hear the mix and see the program --------------------------
        let shared_cfg = Arc::new(Mutex::new(cfg.clone()));
        let guest_cfg = shared_cfg.clone();
        guests::hub().attach_engine(guests::EngineLink {
            mix_taps: mix_taps.clone(),
            video_taps: video_taps.clone(),
            inputs: cfg.audio.iter().enumerate().map(|(i, a)| (a.device.clone(), i)).collect(),
            status: status.clone(),
            waker: waker.clone(),
            on_air: {
                let (sw, c) = (switcher.clone(), guest_cfg);
                Arc::new(move || {
                    let on = sw.on_air_now();
                    guests::spots_on_air(&on, &c.lock_ok().sources)
                })
            },
        });

        // ---- watchdog: reconnects devices, keeps health figures current -----------
        let rotations = Arc::new(rotation::Rotations::new());
        let take_monitor = Arc::new(Mutex::new(None));
        let lineup: SharedLineup = Arc::new(Mutex::new(Lineup { generation: 1, video: sources.iter().map(|s| s.input.clone()).collect(), audio: audio.iter().map(|a| a.input.clone()).collect() }));
        let playing: health::Outputs = Default::default();
        {
            let mut monitor = health::HealthMonitor {
                cfg: shared_cfg.clone(),
                status: status.clone(),
                take: take_monitor.clone(),
                lineup: lineup.clone(),
                compositor_skips: compositor_skips.clone(),
                last_frames: Vec::new(),
                seen: 0,
                silence: Default::default(),
                space: Default::default(),
                backup_space: Default::default(),
                outputs: playing.clone(),
                outputs_down: Default::default(),
                outputs_on: Default::default(),
            };
            let w = watchdog::Watchdog {
                lineup: lineup.clone(),
                status: status.clone(),
                stop: stop.clone(),
                waker: waker.clone(),
                every_second: vec![Box::new(move || monitor.tick()), {
                    let (c, g, r, st) = (shared_cfg.clone(), graphics.clone(), rotations.clone(), status.clone());
                    Box::new(move || {
                        let rots = c.lock_ok().rotations.clone();
                        let (live, recording) = {
                            let s = st.lock_ok();
                            (s.stream.since.is_some(), matches!(s.rec, RecState::Recording { .. }))
                        };
                        r.tick(&rots, &g, live, recording, Instant::now());
                    })
                }, {
                    // A close-up that follows someone stays with them once
                    // it has been on air in this show.
                    let (lineup, st, sw) = (lineup.clone(), status.clone(), switcher.clone());
                    Box::new(move || {
                        let rolling = {
                            let s = st.lock_ok();
                            s.stream.since.is_some() || matches!(s.rec, RecState::Recording { .. })
                        };
                        let on_air = sw.on_air_now();
                        let video = lineup.lock_ok().video.clone();
                        for (f, uid) in video.iter().filter_map(|v| Some((v.framing()?, v.uid()))) {
                            if !rolling {
                                f.keep.store(false, Ordering::Relaxed);
                            } else if on_air.contains(&uid) {
                                f.keep.store(true, Ordering::Relaxed);
                            }
                        }
                    })
                }, {
                    let (lineup, st, hub) = (lineup.clone(), status.clone(), hub.clone());
                    Box::new(move || {
                        for said in hub.take_notes() {
                            st.lock_ok().push(LogLevel::Warning, said);
                        }
                        // Media files a player skipped.
                        let video = lineup.lock_ok().video.clone();
                        for v in video {
                            let Some(p) = v.player.lock_ok().clone() else { continue };
                            let skipped = std::mem::take(&mut p.state.lock_ok().unplayable);
                            for why in skipped {
                                st.lock_ok().push(LogLevel::Warning, format!("{}: skipped a file it couldn't play ({why})", v.name()));
                            }
                        }
                    })
                }],
            };
            threads.push(std::thread::Builder::new().name("watchdog".into()).spawn(move || w.run())?);
        }

        // ---- automatic switching ----------------------------------------------------
        let auto = autoswitch::AutoShared::new(cfg.auto_switch.enabled);
        let auto_inputs: Arc<Mutex<Vec<(String, Arc<InputShared>)>>> = Arc::new(Mutex::new(audio.iter().map(|a| (a.name.clone(), a.shared.clone())).collect()));
        {
            let (sw, c2, inputs2, lineup2) = (switcher.clone(), shared_cfg.clone(), auto_inputs.clone(), lineup.clone());
            let take = Box::new(move |scene: &crate::scene::Scene| {
                let cfg = c2.lock_ok().clone();
                let t = cfg.transition.clone();
                let mut s = scene.clone();
                s.retain_sources(sw.source_count());
                // (As a take by hand does: players set to restart on air do.)
                restart_players(&sw, &cfg, &s, |i| lineup2.lock_ok().video.get(i).and_then(|v| v.player.lock_ok().clone()));
                // A stinger every time someone speaks would be a lot: mix.
                let mode = if t.mode == TransitionMode::Stinger { TransitionMode::Mix } else { t.mode };
                apply_scene_audio(&inputs2.lock_ok(), &s, scene_audio_timing(mode, t.duration_ms));
                sw.take(s, mode, t.duration_ms);
            });
            let a = autoswitch::AutoSwitcher {
                shared: auto.clone(),
                cfg: shared_cfg.clone(),
                inputs: auto_inputs.clone(),
                switcher: switcher.clone(),
                take,
                status: status.clone(),
                stop: stop.clone(),
                waker: waker.clone(),
            };
            threads.push(std::thread::Builder::new().name("auto switch".into()).spawn(move || a.run())?);
        }

        let codec = cfg.output.codec.video_codec();
        let encoder = describe_encoder(codec, &cfg.output.encoder);
        {
            let mut st = status.lock_ok();
            st.push(LogLevel::Info, format!("Program {cw}×{ch} @ {fps} fps on {compositor_name}"));
            st.push(LogLevel::Info, format!("Recording with {encoder}"));
        }
        Ok(Engine {
            cfg: shared_cfg,
            info: EngineInfo { compositor: compositor_name, canvas: (cw, ch), fps },
            sources,
            audio,
            program_preview,
            tall_preview,
            tall,
            preview_bus,
            graphics,
            rotations,
            looks,
            preview_width,
            switcher,
            status,
            video_taps,
            mix_taps,
            tap_ids: AtomicU64::new(1),
            stream: Mutex::new(None),
            stream_started: Mutex::new(None),
            take: Mutex::new(None),
            finalizers: Mutex::new(Vec::new()),
            youtube_event: Default::default(),
            podcast_stop: Arc::new(AtomicBool::new(false)),
            stop,
            threads,
            waker,
            mix,
            take_monitor,
            auto,
            monitor: Mutex::new(None),
            outputs: Mutex::new(Vec::new()),
            playing,
            pads,
            clips: clips::ClipBuffer::new(),
            angles: Mutex::new(Vec::new()),
            stinger,
            replay,
            replay_label,
            ndi_out: Mutex::new(None),
            monitor_volume: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            vcam: Mutex::new(None),
            captions: captions_slot,
            captions_cfg: Mutex::new(None),
            captions_waiting: AtomicBool::new(false),
            cutouts: Mutex::new(masks.iter().map(|_| CutoutState::Off).collect()),
            masks,
            hub,
            camera_ids,
            lineup,
            auto_inputs,
            comp_lineup,
            comp_done,
            comp_lineups: AtomicU64::new(0),
        })
        .map(|e| {
            e.apply_monitor(&cfg.mix);
            e.apply_outputs(&cfg.mix);
            e.apply_captions(&cfg.captions);
            e.apply_ndi_out(&cfg.ndi_out);
            e.apply_cutouts(&cfg.sources);
            e
        })
    }

    // ---- background removal ----------------------------------------------------------------

    /// Start or stop background removal to match each source's settings.
    fn apply_cutouts(&self, sources: &[crate::config::SourceConfig]) {
        let mut states = self.cutouts.lock_ok();
        for (i, sc) in sources.iter().enumerate() {
            let (Some(state), Some(handle)) = (states.get_mut(i), self.sources.get(i)) else { continue };
            let want = sc.look.remove_background.then(|| sc.look.cutout_quality.level());
            let have = match state {
                CutoutState::Off => None,
                CutoutState::On(q, _) | CutoutState::Failed(q) => Some(*q),
            };
            if want == have {
                continue;
            }
            *state = CutoutState::Off; // stops the old one first
            let Some(q) = want else { continue };
            let (status, waker, name) = (self.status.clone(), self.waker.clone(), sc.name.clone());
            let failed = move |e: String| {
                status.lock_ok().push(LogLevel::Warning, format!("{name}: background removal stopped working ({e})"));
                waker();
            };
            *state = match cutout::start(&sc.name, handle.slot.clone(), self.masks[i].clone(), q, failed) {
                Ok(c) => CutoutState::On(q, c),
                Err(e) => {
                    self.status.lock_ok().push(LogLevel::Warning, format!("{}: background removal isn't available ({e:#})", sc.name));
                    CutoutState::Failed(q)
                }
            };
        }
    }

    /// Background removal state of source `i`: masks per second while on.
    pub fn cutout_rate(&self, i: usize) -> Option<f32> {
        let m = self.masks.get(i)?;
        m.on.load(Ordering::Relaxed).then(|| m.rate_x10.load(Ordering::Relaxed) as f32 / 10.0)
    }

    // ---- live captions -------------------------------------------------------------------

    /// Start, stop or restyle live captions to match the settings.
    pub fn apply_captions(&self, cfg: &crate::config::CaptionsConfig) {
        let mut current = self.captions_cfg.lock_ok();
        let same_listening = current.as_ref().is_some_and(|c| c.enabled == cfg.enabled && c.source == cfg.source && c.language == cfg.language && c.model == cfg.model);
        if same_listening {
            if let Some((_, c)) = &*self.captions.lock_ok() {
                c.set_style(cfg);
            }
            *current = Some(cfg.clone());
            return;
        }
        *current = Some(cfg.clone());
        self.captions_waiting.store(false, Ordering::Relaxed);
        drop(current);
        // Stop what's running.
        if let Some((id, c)) = self.captions.lock_ok().take() {
            self.mix_taps.lock_ok().retain(|t| t.0 != id);
            drop(c);
        }
        if !cfg.enabled {
            return;
        }
        if let Some(p) = crate::platform::speech::problem(&cfg.language, cfg.model) {
            self.status.lock_ok().push(LogLevel::Warning, format!("Live captions: {p}"));
            // (On Windows the only thing missing is the model.)
            self.captions_waiting.store(cfg!(all(not(target_os = "macos"), feature = "whisper")), Ordering::Relaxed);
            return;
        }
        let kind = match cfg.source.trim() {
            "" | "recording" => audio::MixKind::Recording,
            "stream" => audio::MixKind::Stream,
            name => match self.audio.iter().position(|a| a.name.eq_ignore_ascii_case(name)) {
                Some(i) => audio::MixKind::Track { input: i, post_fader: false },
                None => {
                    self.status.lock_ok().push(LogLevel::Info, format!("Live captions: there's no audio input called \"{name}\"; listening to the recording mix"));
                    audio::MixKind::Recording
                }
            },
        };
        let (tx, rx) = bounded(500);
        let id = self.tap_ids.fetch_add(1, Ordering::Relaxed);
        self.mix_taps.lock_ok().push((id, kind, tx));
        let (language, model) = (cfg.language.clone(), cfg.model);
        let c = captions::Captions::start(cfg, self.info.canvas, rx, Box::new(move || crate::platform::speech::start(&language, model)), self.status.clone(), self.waker.clone());
        *self.captions.lock_ok() = Some((id, Arc::new(c)));
    }

    /// Start captions that were waiting for their speech model, once it's
    /// downloaded. Called every frame.
    pub fn captions_when_ready(&self) {
        if !self.captions_waiting.load(Ordering::Relaxed) {
            return;
        }
        let Some(cfg) = self.captions_cfg.lock_ok().clone() else { return };
        if crate::platform::speech::problem(&cfg.language, cfg.model).is_none() {
            *self.captions_cfg.lock_ok() = None;
            self.apply_captions(&cfg);
        }
    }

    /// Why live captions that are switched on aren't working, if they aren't.
    pub fn captions_problem(&self) -> Option<String> {
        let cfg = self.config().captions.clone();
        if !cfg.enabled {
            return None;
        }
        match self.captions() {
            Some(c) => c.problem(),
            None => Some(crate::platform::speech::problem(&cfg.language, cfg.model).unwrap_or_else(|| "not running".into())),
        }
    }

    pub fn captions(&self) -> Option<Arc<captions::Captions>> {
        self.captions.lock_ok().as_ref().map(|c| c.1.clone())
    }

    // ---- NDI output -----------------------------------------------------------------------

    /// NDI was installed while Cutaway was running: start the NDI sources
    /// that couldn't open without it, and the NDI output.
    pub fn ndi_arrived(&self) {
        let mut started = Vec::new();
        for s in &self.sources {
            if s.input.cfg.device.trim().to_lowercase().starts_with("ndi:") && !s.input.is_open() {
                match s.input.open(&[]) {
                    Ok(_) => started.push(s.name.clone()),
                    Err(e) => self.status.lock_ok().push(LogLevel::Warning, format!("{}: {e:#}", s.name)),
                }
            }
        }
        let mut st = self.status.lock_ok();
        st.push(LogLevel::Info, if started.is_empty() { "NDI is installed".to_string() } else { format!("NDI is installed: connecting {}", started.join(", ")) });
        drop(st);
        let cfg = self.config();
        self.apply_ndi_out(&cfg.ndi_out);
    }

    /// Start, change or stop the NDI outputs to match the settings.
    pub fn apply_ndi_out(&self, cfg: &crate::config::NdiOutConfig) {
        let mut cur = self.ndi_out.lock_ok();
        if cur.as_ref().map(|c| &c.0) == Some(cfg) {
            return;
        }
        if let Some((_, old)) = cur.take() {
            self.stop_ndi_outputs(old);
        }
        if !cfg.program && !cfg.sources {
            return;
        }
        if let Err(e) = ndi::api_ready() {
            self.status.lock_ok().push(LogLevel::Warning, format!("NDI output: {e:#}"));
            return;
        }
        let mut outs = NdiOutputs { stop: Arc::new(AtomicBool::new(false)), threads: Vec::new(), video_tap: None, mix_tap: None, watchers: Vec::new(), connections: Arc::new(AtomicU32::new(0)) };
        let name = if cfg.name.trim().is_empty() { "Cutaway".to_string() } else { cfg.name.trim().to_string() };
        let fps = self.info.fps;
        if cfg.program {
            match ndi::NdiSender::new(&name) {
                Ok(mut sender) => {
                    let full = Some(sender.source().0).filter(|n| !n.is_empty()).unwrap_or_else(|| name.clone());
                    let (vtx, vrx) = bounded::<VideoFrame>(4);
                    let (atx, arx) = bounded::<AudioBlock>(200);
                    let vid = self.tap_ids.fetch_add(1, Ordering::Relaxed);
                    let aid = self.tap_ids.fetch_add(1, Ordering::Relaxed);
                    self.video_taps.lock_ok().listeners.push((vid, vtx));
                    self.mix_taps.lock_ok().push((aid, audio::MixKind::Recording, atx));
                    outs.video_tap = Some(vid);
                    outs.mix_tap = Some(aid);
                    let (stop, conns) = (outs.stop.clone(), outs.connections.clone());
                    if let Ok(t) = std::thread::Builder::new().name("ndi out".into()).spawn(move || {
                        let mut last_check = Instant::now();
                        while !stop.load(Ordering::Relaxed) {
                            crossbeam_channel::select! {
                                recv(vrx) -> f => match f { Ok(f) => sender.video(&f, fps), Err(_) => break },
                                recv(arx) -> b => match b { Ok(b) => sender.audio(&b), Err(_) => break },
                                default(Duration::from_millis(200)) => {}
                            }
                            if last_check.elapsed() > Duration::from_secs(1) {
                                last_check = Instant::now();
                                conns.store(sender.connections().max(0) as u32, Ordering::Relaxed);
                            }
                        }
                    }) {
                        outs.threads.push(t);
                    }
                    self.status.lock_ok().push(LogLevel::Info, format!("NDI output: the program is on the network as \"{full}\""));
                }
                Err(e) => self.status.lock_ok().push(LogLevel::Warning, format!("NDI output: {e:#}")),
            }
        }
        if cfg.sources {
            for s in &self.sources {
                let Ok(mut sender) = ndi::NdiSender::new(&format!("{name} - {}", s.name)) else { continue };
                let (tx, rx) = bounded::<VideoFrame>(3);
                let wid = NDI_WATCHERS + self.tap_ids.fetch_add(1, Ordering::Relaxed);
                s.slot.add_watcher(wid, tx);
                outs.watchers.push((s.slot.clone(), wid));
                let (stop, sfps) = (outs.stop.clone(), s.fps);
                if let Ok(t) = std::thread::Builder::new().name(format!("ndi out {}", s.name)).spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        match rx.recv_timeout(Duration::from_millis(200)) {
                            Ok(f) => sender.video(&f, sfps),
                            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                            Err(_) => break,
                        }
                    }
                }) {
                    outs.threads.push(t);
                }
            }
        }
        *cur = Some((cfg.clone(), outs));
        (self.waker)();
    }

    fn stop_ndi_outputs(&self, mut outs: NdiOutputs) {
        outs.stop.store(true, Ordering::Relaxed);
        if let Some(id) = outs.video_tap {
            self.video_taps.lock_ok().listeners.retain(|l| l.0 != id);
        }
        if let Some(id) = outs.mix_tap {
            self.mix_taps.lock_ok().retain(|(i, ..)| *i != id);
        }
        for (slot, id) in &outs.watchers {
            slot.remove_watcher(*id);
        }
        for t in outs.threads.drain(..) {
            let _ = t.join();
        }
    }

    /// NDI receivers watching the program (None when it isn't being sent).
    pub fn ndi_watchers(&self) -> Option<u32> {
        let cur = self.ndi_out.lock_ok();
        let (cfg, outs) = cur.as_ref()?;
        cfg.program.then(|| outs.connections.load(Ordering::Relaxed))
    }

    // ---- virtual camera ----------------------------------------------------------------

    pub fn virtual_camera_on(&self) -> bool {
        self.vcam.lock_ok().is_some()
    }

    /// Send the program to the "Cutaway" camera in video apps.
    pub fn set_virtual_camera(&self, on: bool) -> Result<()> {
        let mut v = self.vcam.lock_ok();
        if let Some((id, running)) = v.take() {
            self.video_taps.lock_ok().listeners.retain(|l| l.0 != id);
            drop(running);
        }
        if on {
            let (tx, rx) = bounded(3);
            let running = crate::platform::vcam::start(rx)?;
            let id = self.tap_ids.fetch_add(1, Ordering::Relaxed);
            self.video_taps.lock_ok().listeners.push((id, tx));
            *v = Some((id, running));
            self.status.lock_ok().push(LogLevel::Info, "Virtual camera on: choose \"Cutaway\" as the camera in your video app");
        }
        (self.waker)();
        Ok(())
    }

    // ---- headphone monitoring ---------------------------------------------------------

    /// Start, change or stop the monitor output to match the settings.
    pub fn apply_monitor(&self, mix: &crate::config::MixConfig) {
        self.change_monitor(mix);
        self.watch_outputs();
    }

    /// Tell the health monitor what's playing where, to say so if one goes.
    fn watch_outputs(&self) {
        let mut v = Vec::new();
        if let Some((.., running)) = self.monitor.lock_ok().as_ref() {
            v.push(("Headphones".to_string(), running.watch()));
        }
        v.extend(self.outputs.lock_ok().iter().map(|o| (o.cfg.name.clone(), o.running.watch())));
        *self.playing.lock_ok() = v;
    }

    fn change_monitor(&self, mix: &crate::config::MixConfig) {
        self.monitor_volume.store((10f32.powf(mix.monitor_volume_db.clamp(-60.0, 12.0) / 20.0)).to_bits(), Ordering::Relaxed);
        let mut m = self.monitor.lock_ok();
        let device = mix.monitor_device.trim().to_string();
        let source = mix.monitor_source.trim().to_string();
        if m.as_ref().is_some_and(|(d, s, ..)| *d == device && *s == source) {
            return;
        }
        if let Some((_, _, id, running)) = m.take() {
            self.mix_taps.lock_ok().retain(|(i, ..)| *i != id);
            drop(running);
        }
        if device.is_empty() {
            return;
        }
        let kind = if source.eq_ignore_ascii_case("stream") {
            audio::MixKind::Stream
        } else if let Some(i) = self.audio.iter().position(|a| a.name.eq_ignore_ascii_case(&source)) {
            audio::MixKind::Input(i)
        } else {
            audio::MixKind::Recording
        };
        let (tx, rx) = bounded(64);
        match crate::platform::open_audio_output(&device, (1, 2), rx, self.monitor_volume.clone()) {
            Ok(running) => {
                let id = self.tap_ids.fetch_add(1, Ordering::Relaxed);
                self.mix_taps.lock_ok().push((id, kind, tx));
                *m = Some((device, source, id, running));
            }
            Err(e) => self.status.lock_ok().push(LogLevel::Warning, format!("Headphones: {e:#}")),
        }
    }

    // ---- outputs: presenters' headphones, mix-minus returns ------------------------------

    /// The mix kind an output needs.
    fn output_kind(&self, o: &crate::config::AudioOutput) -> audio::MixKind {
        let names: Vec<String> = self.audio.iter().map(|a| a.name.clone()).collect();
        output_kind_for(o, &names)
    }

    /// The same, for inputs listed in settings.
    fn output_kind_in(&self, o: &crate::config::AudioOutput, inputs: &[crate::config::AudioConfig]) -> audio::MixKind {
        let names: Vec<String> = inputs.iter().map(|a| a.name.clone()).collect();
        output_kind_for(o, &names)
    }

    /// Start, change or stop the extra outputs to match the settings.
    pub fn apply_outputs(&self, mix: &crate::config::MixConfig) {
        let mut outs = self.outputs.lock_ok();
        // Volume changes apply in place; anything else reopens that output.
        let mut keep: Vec<RunningOutput> = Vec::new();
        for o in outs.drain(..) {
            match mix.outputs.iter().find(|c| c.device == o.cfg.device && c.left == o.cfg.left && c.right == o.cfg.right && c.mix == o.cfg.mix && c.minus == o.cfg.minus && c.talkback == o.cfg.talkback) {
                Some(c) if !keep.iter().any(|k| k.cfg == *c) => {
                    o.volume.store(db_to_gain(c.volume_db).to_bits(), Ordering::Relaxed);
                    keep.push(RunningOutput { cfg: c.clone(), ..o });
                }
                _ => {
                    self.mix_taps.lock_ok().retain(|t| t.0 != o.tap);
                    drop(o.running);
                }
            }
        }
        for c in &mix.outputs {
            if keep.iter().any(|k| k.cfg == *c) {
                continue;
            }
            let volume = Arc::new(AtomicU32::new(db_to_gain(c.volume_db).to_bits()));
            let (tx, rx) = bounded(64);
            match crate::platform::open_audio_output(&c.device, (c.left, c.right), rx, volume.clone()) {
                Ok(running) => {
                    let tap = self.tap_ids.fetch_add(1, Ordering::Relaxed);
                    self.mix_taps.lock_ok().push((tap, self.output_kind(c), tx));
                    keep.push(RunningOutput { cfg: c.clone(), tap, volume, running });
                }
                Err(e) => self.status.lock_ok().push(LogLevel::Warning, format!("Output \"{}\": {e:#}", c.name)),
            }
        }
        *outs = keep;
        drop(outs);
        self.watch_outputs();
    }

    /// Talkback pressed or let go.
    pub fn set_talkback(&self, on: bool) {
        self.mix.set_talkback(on);
    }

    pub fn talkback(&self) -> bool {
        self.mix.talkback()
    }

    // ---- settings ------------------------------------------------------------------

    /// Current settings (as last applied).
    pub fn config(&self) -> Config {
        self.cfg.lock_ok().clone()
    }

    /// Whether `update_config` would take these settings now.
    pub fn check_config(&self, new: &Config) -> Result<()> {
        let old = self.config();
        if old.output.codec != new.output.codec || old.output.encoder != new.output.encoder {
            if self.is_recording() {
                bail!("stop recording before changing the codec or encoder");
            }
            encode::resolve_backend(new.output.codec.video_codec(), &new.output.encoder)?;
        }
        if old.streaming.encoder != new.streaming.encoder {
            encode::resolve_backend(crate::media::VideoCodec::H264, &new.streaming.encoder)?;
        }
        Ok(())
    }

    /// The scene bank as it is now (automatic switching finds them by name).
    pub fn set_scenes(&self, scenes: &[crate::scene::Scene]) {
        let mut c = self.cfg.lock_ok();
        // (The desk calls this every frame: only a change is copied.)
        if c.scenes != scenes {
            c.scenes = scenes.to_vec();
        }
    }

    /// Apply settings that don't need the engine rebuilt (recording format,
    /// streaming, naming, ...). Callers check `Config::needs_restart` first.
    /// Takes effect from the next take / next time you go live.
    pub fn update_config(&self, new: &Config) -> Result<()> {
        self.check_config(new)?;
        let old = self.config();
        for (i, a) in new.audio.iter().enumerate() {
            self.set_gain(i, a.gain_db);
            if old.audio.get(i).is_none_or(|o| o.in_program != a.in_program) {
                self.set_in_program(i, a.in_program);
            }
            if let Some(h) = self.audio.get(i) {
                h.shared.set_routing(a.to_recording, a.to_stream);
                h.shared.set_processing(&a.processing);
                h.shared.set_duck(a.duck);
                h.shared.set_automix(a.automix);
            }
        }
        self.mix.apply(&new.mix);
        self.mix.set_stream_shown(stream_meter_shown(new));
        self.mix.set_talkback_input(talkback_index(new));
        self.apply_monitor(&new.mix);
        self.apply_outputs(&new.mix);
        if old.pads != new.pads {
            self.pads.set_pads(&new.pads);
        }
        self.replay_label.store(new.replay.label, Ordering::Relaxed);
        if old.vertical != new.vertical {
            let mut t = self.tall.lock_ok();
            t.cfg = new.vertical.clone();
            t.generation += 1;
        }
        if old.transition != new.transition {
            self.switcher.set_style(new.transition.direction, &new.transition.dip_color);
            self.stinger.configure(&new.transition.stinger);
        }
        let new_looks: Vec<crate::config::SourceLook> = new.sources.iter().map(|s| s.look.clone()).collect();
        let old_looks: Vec<crate::config::SourceLook> = old.sources.iter().map(|s| s.look.clone()).collect();
        if new_looks != old_looks || old.style != new.style {
            let aspects = new.sources.iter().map(|s| s.look.cropped_aspect(s.width as f32 / s.height as f32)).collect();
            self.switcher.set_aspects(aspects);
            let mut l = self.looks.lock_ok();
            l.generation += 1;
            l.looks = new_looks;
            l.style = new.style.clone();
        }
        if old.graphics != new.graphics || old.show_colors != new.show_colors {
            self.rotations.while_renaming(|| self.graphics.update(&new.colored_graphics()));
        }
        self.graphics.set_people(new.sources.iter().map(graphics::Person::of).collect());
        self.apply_captions(&new.captions);
        self.apply_cutouts(&new.sources);
        self.apply_ndi_out(&new.ndi_out);
        // Who auto-framed sources follow, and how.
        for (i, s) in new.sources.iter().enumerate() {
            if let (Some(h), Some(o)) = (self.sources.get(i), old.sources.get(i)) {
                if o.framing != s.framing && o.device == s.device {
                    if let Some(f) = h.input.framing() {
                        *f.cfg.lock_ok() = s.framing.clone();
                    }
                }
                // (A new name for who's in it: whoever it follows now is meant.)
                if o.person != s.person && o.device == s.device {
                    if let Some(f) = h.input.framing() {
                        f.renames.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
        // PTZ controls follow their settings.
        for (i, s) in new.sources.iter().enumerate() {
            if let (Some(h), Some(o)) = (self.sources.get(i), old.sources.get(i)) {
                if o.ptz != s.ptz && o.device == s.device {
                    h.input.update_ptz(s, &[]);
                }
            }
        }
        // New playlists go straight to the players.
        for (i, s) in new.sources.iter().enumerate() {
            if old.sources.get(i).is_some_and(|o| o.media != s.media) {
                if let Some(p) = self.player(i) {
                    p.send(player::PlayerCmd::Playlist(s.media.clone()));
                }
            }
        }
        // (Close-ups at their camera's rate, as `apply_lineup` compares them:
        // or one saved with another rate restarts at the next change.)
        *self.cfg.lock_ok() = new.with_framed_rates();
        Ok(())
    }

    // ---- sources and inputs while running ------------------------------------------

    /// Sources and audio inputs added, removed, moved or changed (whatever
    /// `Config::lineup_changed` sees), while everything else carries on:
    /// the program, the recording and the stream included. Sources that
    /// stay keep running untouched; changed ones reopen on their own; new
    /// ones open in the background. Returns notes for the operator.
    pub fn apply_lineup(&mut self, new: &Config) -> Vec<String> {
        use crate::config::{audio_key, source_key};
        let new = new.with_framed_rates();
        let old = self.config();
        let recording = self.is_recording();
        let mut notes = Vec::new();

        // ---- video sources -----------------------------------------------------
        // Each source now: the one it was (by identity, if nothing that
        // needs reopening changed), or made afresh.
        let mut keep: Vec<Option<usize>> = new
            .sources
            .iter()
            .map(|sc| {
                let j = self.sources.iter().position(|h| h.uid == sc.uid)?;
                // (A camera, screen or close-up that's only been renamed
                // carries on too, between recordings: during one, its file
                // is under the old name, so it starts again as before.)
                old.sources.get(j).filter(|o| source_key(o) == source_key(sc) || (!recording && sources::carries_on(o, sc, &old.sources, &new.sources))).map(|_| j)
            })
            .collect();
        let same: Vec<Option<usize>> = new.sources.iter().map(|sc| self.sources.iter().position(|h| h.uid == sc.uid)).collect();
        // (One that was lost already has no picture worth keeping up.)
        let restarting: Vec<Option<usize>> = same.iter().map(|j| j.filter(|&j| self.sources[j].slot.worth_holding())).collect();
        // A close-up or virtual camera follows its wide source when that's remade.
        loop {
            let mut again = false;
            for (i, sc) in new.sources.iter().enumerate() {
                let Some(parent) = sc.cut_from() else { continue };
                if keep[i].is_some() {
                    let p = new.sources.iter().position(|p| p.name.trim().eq_ignore_ascii_case(parent.trim()));
                    if p.is_none_or(|p| keep[p].is_none()) {
                        keep[i] = None;
                        again = true;
                    }
                }
            }
            if !again {
                break;
            }
        }
        let delay_of = |sc: &crate::config::SourceConfig| {
            let parent = sc.cut_from().and_then(|from| new.sources.iter().find(|p| p.name.trim().eq_ignore_ascii_case(from)));
            parent.unwrap_or(sc).delay_ms
        };
        let slots: Vec<Arc<SourceSlot>> = new.sources.iter().enumerate().map(|(i, sc)| match keep[i] {
            Some(j) => self.sources[j].slot.clone(),
            None => SourceSlot::new(i, delay_of(sc), VIDEO_LATENCY),
        }).collect();
        let peers: Arc<Vec<(String, Arc<SourceSlot>)>> = Arc::new(new.sources.iter().zip(&slots).map(|(sc, s)| (sc.name.clone(), s.clone())).collect());
        *self.camera_ids.lock_ok() = sources::camera_ids_of(&new.sources);
        let mut old_handles: Vec<Option<SourceHandle>> = std::mem::take(&mut self.sources).into_iter().map(Some).collect();
        let mut old_masks: Vec<Option<Arc<cutout::MaskSlot>>> = std::mem::take(&mut self.masks).into_iter().map(Some).collect();
        let mut old_cutouts: Vec<Option<CutoutState>> = std::mem::take(&mut *self.cutouts.lock_ok()).into_iter().map(Some).collect();
        let mut sources = Vec::new();
        let mut masks = Vec::new();
        let mut cutouts = Vec::new();
        let mut to_open = Vec::new();
        for (i, sc) in new.sources.iter().enumerate() {
            match keep[i].and_then(|j| old_handles[j].take().map(|h| (j, h))) {
                Some((j, mut h)) => {
                    h.record = sc.records_own_file(&new.sources);
                    h.crop_of = sc.recorded_as_crop_of(&new.sources).map(|w| w.uid);
                    if h.name != sc.name {
                        // Renamed as it runs: what's known about it by name follows.
                        let mut st = self.status.lock_ok();
                        if st.offline.remove(&h.name) {
                            st.offline.insert(sc.name.clone());
                        }
                        if let Some(why) = st.why_offline.remove(&h.name) {
                            st.why_offline.insert(sc.name.clone(), why);
                        }
                        drop(st);
                        h.input.set_name(&sc.name);
                        h.name = sc.name.clone();
                    }
                    sources.push(h);
                    masks.push(old_masks[j].take().unwrap_or_else(cutout::MaskSlot::new));
                    cutouts.push(old_cutouts[j].take().unwrap_or_default());
                }
                None => {
                    keep[i] = None;
                    // A close-up made again from the same camera goes on with
                    // the people it knew.
                    let wide = |all: &[crate::config::SourceConfig], s: &crate::config::SourceConfig| {
                        let from = s.framed_from()?.trim().to_string();
                        all.iter().find(|p| p.name.trim().eq_ignore_ascii_case(&from)).map(|p| (p.uid, p.device.trim().to_lowercase(), p.device_id.trim().to_string()))
                    };
                    let known = same[i].filter(|&j| old.sources.get(j).is_some_and(|o| wide(&old.sources, o).is_some_and(|w| Some(w) == wide(&new.sources, sc))));
                    let known = known.and_then(|j| old_handles[j].as_ref()?.input.framing().cloned());
                    let input = inputs::VideoInput::new(i, sc.clone(), slots[i].clone(), self.hub.clone(), peers.clone(), self.camera_ids.clone(), known.as_deref());
                    to_open.push(input.clone());
                    sources.push(SourceHandle {
                        uid: sc.uid,
                        name: sc.name.clone(),
                        preview: FrameSlot::new(),
                        size: (sc.width, sc.height),
                        fps: sc.fps,
                        record: sc.records_own_file(&new.sources),
                        crop_of: sc.recorded_as_crop_of(&new.sources).map(|w| w.uid),
                        slot: slots[i].clone(),
                        input,
                    });
                    masks.push(cutout::MaskSlot::new());
                    cutouts.push(CutoutState::Off);
                }
            }
        }
        let gone: Vec<SourceHandle> = old_handles.into_iter().flatten().collect();
        let old_cutouts: Vec<CutoutState> = old_cutouts.into_iter().flatten().collect();
        for h in &gone {
            let still = new.sources.iter().any(|s| s.uid == h.uid);
            if recording {
                // Its file ends now rather than holding its last picture to
                // the end of the take.
                h.slot.stop_iso_tap();
                if let Some(take) = self.take.lock_ok().as_mut() {
                    // (What its next file shows until it's back.)
                    if let Some(f) = h.slot.pick(clock::now()) {
                        take.last_pictures.insert(h.uid, f.detached());
                    }
                    take.files.source_ended(h.uid as usize, clock::now() - take.t0);
                }
            }
            if recording && h.record {
                notes.push(if still {
                    format!("{}: changed, so its own file in this recording ends here and a new one starts", h.name)
                } else {
                    format!("{}: removed; its own file in this recording ends here", h.name)
                });
            }
            self.status.lock_ok().offline.remove(&h.name);
        }
        self.sources = sources;
        // Sources that joined or restarted get a file of their own at once.
        if recording {
            for (i, sc) in new.sources.iter().enumerate() {
                if keep[i].is_none() && sc.record {
                    if let Some(starts) = self.start_late_iso(i) {
                        notes.push(format!("{}: {starts}", sc.name));
                    }
                }
            }
        }
        self.masks = masks;
        *self.cutouts.lock_ok() = cutouts;

        // The compositor and switcher follow between two frames.
        let generation = self.comp_lineups.fetch_add(1, Ordering::Relaxed) + 1;
        let aspects: Vec<f32> = new.sources.iter().map(|s| s.look.cropped_aspect(s.width as f32 / s.height as f32)).collect();
        *self.comp_lineup.lock_ok() = Some(CompLineup {
            generation,
            from: keep.clone(),
            same,
            restarting,
            sizes: new.sources.iter().map(|s| (s.width, s.height)).collect(),
            slots: self.sources.iter().map(|s| s.slot.clone()).collect(),
            thumbs: self.sources.iter().map(|s| s.preview.clone()).collect(),
            masks: self.masks.clone(),
            looks: new.sources.iter().map(|s| s.look.clone()).collect(),
            style: new.style.clone(),
            aspects,
            uids: new.sources.iter().map(|s| s.uid).collect(),
        });
        let until = Instant::now() + Duration::from_secs(2);
        while self.comp_done.load(Ordering::Acquire) < generation && Instant::now() < until && !self.stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(2));
        }
        {
            // Looks by the new numbers (the compositor already has them).
            let mut l = self.looks.lock_ok();
            l.looks = new.sources.iter().map(|s| s.look.clone()).collect();
            l.style = new.style.clone();
            l.generation += 1;
        }
        {
            let mut t = self.tall.lock_ok();
            t.names = new.sources.iter().map(|s| s.name.clone()).collect();
            t.generation += 1;
        }

        // ---- audio inputs ------------------------------------------------------
        let mut akeep: Vec<Option<usize>> = new
            .audio
            .iter()
            .map(|ac| {
                let j = self.audio.iter().position(|h| h.uid == ac.uid)?;
                old.audio.get(j).filter(|o| audio_key(o) == audio_key(ac)).map(|_| j)
            })
            .collect();
        let mut old_audio: Vec<Option<AudioHandle>> = std::mem::take(&mut self.audio).into_iter().map(Some).collect();
        let mut audio = Vec::new();
        let mut mix_slots = Vec::new();
        let mut audio_to_open = Vec::new();
        for (i, ac) in new.audio.iter().enumerate() {
            match akeep[i].and_then(|j| old_audio[j].take().map(|h| (j, h))) {
                Some((j, mut h)) => {
                    h.record = ac.record;
                    h.split = ac.split_channels;
                    mix_slots.push(audio::MixSlot::Keep(j, h.shared.clone()));
                    audio.push(h);
                }
                None => {
                    akeep[i] = None;
                    let (tx, rx) = bounded(1000);
                    let shared = InputShared::new(ac);
                    let input = inputs::AudioInputDev::new(i, ac.clone(), tx, shared.clone(), self.hub.clone());
                    mix_slots.push(audio::MixSlot::New(MixInput {
                        rx,
                        left: ac.program_left,
                        right: ac.program_right,
                        delay: ac.delay_ms as i64 * 1_000_000,
                        shared: shared.clone(),
                        gaps_expected: input.gaps_expected(),
                    }));
                    audio_to_open.push(input.clone());
                    audio.push(AudioHandle { uid: ac.uid, name: ac.name.clone(), record: ac.record, split: ac.split_channels, shared, input });
                }
            }
        }
        for (i, h) in audio.iter().enumerate() {
            h.input.set_claimed(inputs::claimed_by_others(&new.audio, i));
        }
        let audio_gone: Vec<AudioHandle> = old_audio.into_iter().flatten().collect();
        for h in &audio_gone {
            let still = new.audio.iter().any(|a| a.uid == h.uid);
            if recording {
                notes.extend(take::lost_sound(&h.name, h.shared.stop_raw_tap()));
            }
            if recording && h.record {
                notes.push(if still {
                    format!("{}: changed, so its WAV in this recording ends here (it's recorded again from the next recording)", h.name)
                } else {
                    format!("{}: removed; its WAV in this recording ends here", h.name)
                });
            }
            self.status.lock_ok().offline.remove(&h.name);
        }
        if recording {
            for (i, ac) in new.audio.iter().enumerate() {
                if akeep[i].is_none() && ac.record && !old.audio.iter().any(|o| o.uid == ac.uid) {
                    notes.push(format!("{}: in the mix now; its own WAV starts with the next recording", ac.name));
                }
            }
        }
        self.audio = audio;
        self.mix.set_lineup(mix_slots, new.audio.iter().map(|a| a.name.clone()).collect());
        self.mix.set_talkback_input(talkback_index(&new));
        *self.auto_inputs.lock_ok() = self.audio.iter().map(|a| (a.name.clone(), a.shared.clone())).collect();
        guests::hub().set_engine_inputs(new.audio.iter().enumerate().map(|(i, a)| (a.device.clone(), i)).collect());
        // Outputs that leave out an input by name (one that's new, too).
        {
            let outs = self.outputs.lock_ok();
            let kinds: Vec<(u64, audio::MixKind)> = outs.iter().map(|o| (o.tap, self.output_kind_in(&o.cfg, &new.audio))).collect();
            drop(outs);
            for t in self.mix_taps.lock_ok().iter_mut() {
                if let Some((_, k)) = kinds.iter().find(|(id, _)| *id == t.0) {
                    t.1 = *k;
                }
            }
        }

        // ---- the rest follows ---------------------------------------------------
        {
            let mut l = self.lineup.lock_ok();
            l.generation += 1;
            l.video = self.sources.iter().map(|s| s.input.clone()).collect();
            l.audio = self.audio.iter().map(|a| a.input.clone()).collect();
        }
        // Open what's new, and close what went, without the window waiting.
        for input in to_open {
            let (status, waker) = (self.status.clone(), self.waker.clone());
            let _ = std::thread::Builder::new().name("opening".into()).spawn(move || {
                let devs = inputs::DeviceCache::default().video(&input.cfg.device).to_vec();
                match input.open(&devs) {
                    Ok(desc) => status.lock_ok().push(LogLevel::Info, format!("{}: {desc}", input.cfg.name)),
                    Err(e) => {
                        let mut st = status.lock_ok();
                        st.push(LogLevel::Error, format!("{}: {e:#}. It will connect automatically when available.", input.cfg.name));
                        st.offline.insert(input.cfg.name.clone());
                        if let Some(why) = tile_reason(&format!("{e:#}")) {
                            st.why_offline.insert(input.cfg.name.clone(), why);
                        }
                    }
                }
                waker();
            });
        }
        for input in audio_to_open {
            let (status, waker) = (self.status.clone(), self.waker.clone());
            let _ = std::thread::Builder::new().name("opening".into()).spawn(move || {
                let devs = inputs::DeviceCache::default().audio(&input.cfg.device).to_vec();
                match input.open(&devs) {
                    Ok((_, Some(note))) => status.lock_ok().push(LogLevel::Warning, format!("{}: {note}", input.cfg.name)),
                    Ok(_) => {}
                    Err(e) => {
                        let mut st = status.lock_ok();
                        st.push(LogLevel::Error, format!("{}: {e:#}. It will connect automatically when available.", input.cfg.name));
                        st.offline.insert(input.cfg.name.clone());
                    }
                }
                waker();
            });
        }
        if !gone.is_empty() || !audio_gone.is_empty() || !old_cutouts.is_empty() {
            let _ = std::thread::Builder::new().name("closing".into()).spawn(move || {
                drop(old_cutouts);
                for h in gone {
                    h.input.close();
                }
                for a in audio_gone {
                    a.input.close();
                }
            });
        }
        {
            // The engine's own copy in the new order, each kept one as it was
            // (so `update_config` then applies what changed live: looks,
            // framing, levels, processing...), the new ones as they are.
            let mut c = self.cfg.lock_ok();
            // (One that was renamed as it runs has its new name, and a
            // close-up its wide source's new name, already.)
            let kept = |j: usize, sc: &crate::config::SourceConfig| old.sources.get(j).cloned().map(|o| crate::config::SourceConfig { name: sc.name.clone(), device: sc.device.clone(), ..o });
            c.sources = new.sources.iter().enumerate().map(|(i, sc)| keep[i].and_then(|j| kept(j, sc)).unwrap_or_else(|| sc.clone())).collect();
            c.audio = new.audio.iter().enumerate().map(|(i, ac)| akeep[i].and_then(|j| old.audio.get(j).cloned()).unwrap_or_else(|| ac.clone())).collect();
            c.scenes = new.scenes.clone();
        }
        // Background removal for new sources; NDI's per-source outputs, the
        // headphones and captions where they named an input.
        self.apply_cutouts(&new.sources);
        if new.ndi_out.sources {
            if let Some((_, outs)) = self.ndi_out.lock_ok().take() {
                self.stop_ndi_outputs(outs);
            }
            self.apply_ndi_out(&new.ndi_out);
        }
        let solo = new.mix.monitor_source.trim();
        if !solo.is_empty() && !solo.eq_ignore_ascii_case("stream") {
            if let Some((_, _, id, running)) = self.monitor.lock_ok().take() {
                self.mix_taps.lock_ok().retain(|(i, ..)| *i != id);
                drop(running);
            }
            self.apply_monitor(&new.mix);
        }
        let heard = new.captions.source.trim().to_lowercase();
        if new.captions.enabled && !heard.is_empty() && heard != "recording" && heard != "stream" {
            *self.captions_cfg.lock_ok() = None;
            self.apply_captions(&new.captions);
        }
        (self.waker)();
        notes
    }

    pub fn encoder_description(&self) -> String {
        let cfg = self.cfg.lock_ok();
        describe_encoder(cfg.output.codec.video_codec(), &cfg.output.encoder)
    }

    // ---- streaming ------------------------------------------------------------------

    pub fn is_streaming(&self) -> bool {
        self.stream.lock_ok().is_some()
    }

    /// Go live to every enabled destination.
    pub fn start_stream(&self) -> Result<()> {
        if self.is_streaming() {
            bail!("already live");
        }
        if self.status.lock_ok().stream.stopping {
            bail!("the previous stream is still ending");
        }
        let cfg = self.config();
        let id = self.tap_ids.fetch_add(1, Ordering::Relaxed);
        let session = StreamSession::start(
            &cfg.streaming,
            streamer::Context {
                video_taps: self.video_taps.clone(),
                mix_taps: self.mix_taps.clone(),
                tap_id: id,
                program_fps: self.info.fps,
                vertical: {
                    let v = &self.tall.lock_ok().cfg;
                    v.enabled.then(|| v.size())
                },
                status: self.status.clone(),
                waker: self.waker.clone(),
            },
        )?;
        self.mix.reset_stream_loudness();
        *self.stream_started.lock_ok() = Some(clock::now());
        let names: Vec<String> = cfg.streaming.destinations.iter().filter(|d| d.enabled).map(|d| d.name.clone()).collect();
        self.status.lock_ok().push(LogLevel::Info, format!("Going live to {} ({})", names.join(", "), session.encoder));
        *self.stream.lock_ok() = Some(session);
        self.youtube_event.going_live(&cfg, &self.waker);
        if cfg.streaming.record_when_live && !self.is_recording() {
            if let Err(e) = self.record_when_saved() {
                self.status.lock_ok().push(LogLevel::Error, format!("Couldn't start recording: {e:#}"));
            }
        }
        (self.waker)();
        Ok(())
    }

    /// End the stream cleanly (in the background; takes a moment).
    pub fn stop_stream(&self) {
        let Some(session) = self.stream.lock_ok().take() else { return };
        self.status.lock_ok().stream.stopping = true;
        (self.waker)();
        let (status, waker) = (self.status.clone(), self.waker.clone());
        let (event, cfg) = (self.youtube_event.clone(), self.config());
        // (The computer shutting down isn't someone stopping the show.)
        let asked = !(crate::platform::quit::SESSION.is_ending() || crate::platform::quit::LOGGING_OUT.load(Ordering::SeqCst));
        let handle = std::thread::spawn(move || {
            let since = status.lock_ok().stream.live_clock_from();
            session.stop();
            // (While it still says it's stopping, so nothing goes live between.)
            let been_on_youtube = status.lock_ok().stream.been_on_youtube;
            if !asked {
                event.cut_short(been_on_youtube);
            } else if been_on_youtube {
                event.stopped(&cfg, &waker);
            } else {
                event.never_arrived(&cfg, &waker);
            }
            let mut st = status.lock_ok();
            let length = since.map(|s| fmt_duration(s.elapsed())).unwrap_or_else(|| "it never connected".into());
            st.stream = StreamStatus::default();
            st.push(LogLevel::Info, format!("Stream ended ({length})"));
            drop(st);
            waker();
        });
        self.finalizers.lock_ok().push(handle);
    }

    // ---- live controls -------------------------------------------------------------

    /// Switch by hand (pauses automatic switching for a moment).
    pub fn take_scene(&self, scene: &crate::scene::Scene, mode: TransitionMode, duration_ms: u32) {
        let mut s = scene.clone();
        s.retain_sources(self.sources.len());
        self.auto.manual_switch();
        self.restart_players_going_on_air(&s);
        let inputs: Vec<(String, Arc<InputShared>)> = self.audio.iter().map(|a| (a.name.clone(), a.shared.clone())).collect();
        let mut mode = mode;
        if mode == TransitionMode::Stinger {
            // (Taken again while its stinger is still bringing it in: it carries on.)
            if self.switcher.stinger_bringing(&s) {
                return;
            }
            match self.stinger.trigger() {
                Some(st) => {
                    if let Some(sound) = st.sound {
                        self.pads.play_extra(sound, st.volume_db);
                    }
                    // Scene sound changes at the cut, as the picture does.
                    apply_scene_audio(&inputs, &s, (clock::now() + st.cut, 150_000_000));
                    self.switcher.take_stinger(s, st.duration, st.cut, VIDEO_LATENCY);
                    (self.waker)();
                    return;
                }
                None => {
                    let info = self.stinger.info();
                    let why = info.problem.unwrap_or_else(|| if info.loading { "the stinger is still loading".into() } else { "no stinger video is set (Scenes › Switching)".into() });
                    self.status.lock_ok().push(LogLevel::Warning, format!("Mixed instead of the stinger: {why}"));
                    mode = TransitionMode::Mix;
                }
            }
        }
        apply_scene_audio(&inputs, &s, scene_audio_timing(mode, duration_ms));
        self.switcher.take(s, mode, duration_ms);
        (self.waker)();
    }

    /// Fade the program to black (Some(true)), back up (Some(false)), or
    /// the other way (None). Returns whether it's going to black.
    pub fn fade_to_black(&self, on: Option<bool>) -> bool {
        let on = on.unwrap_or(!self.switcher.is_black());
        let cfg = self.config();
        let ms = cfg.transition.ftb_ms.min(10_000);
        self.switcher.fade_to_black(on, ms);
        // The sound fades with the picture (same timing as scene audio).
        let at = clock::now() - VIDEO_LATENCY;
        if cfg.transition.ftb_audio || !on {
            self.mix.fade_program(if on { 0.0 } else { 1.0 }, at, ms.max(20) as i64 * 1_000_000);
        }
        (self.waker)();
        on
    }

    pub fn is_black(&self) -> bool {
        self.switcher.is_black()
    }

    /// Play the last `seconds` (None: as set) of the program again, on air.
    /// Returns how long it'll be on.
    pub fn start_replay(&self, seconds: Option<f32>, slow: bool, angle: &crate::control::ReplayAngle) -> Result<Duration> {
        use crate::control::ReplayAngle;
        let cfg = self.config();
        let secs = seconds.unwrap_or(cfg.replay.seconds).clamp(1.0, 60.0);
        // The newest pictures are still on their way to the recording.
        let lanes = match angle {
            ReplayAngle::Program => vec![(self.clips.recent(secs)?, None)],
            ReplayAngle::Source(t) => {
                let angles = self.angles.lock_ok();
                let names: Vec<String> = angles.iter().map(|a| a.0.clone()).collect();
                // (By number: the source's place in the show, not among those recorded.)
                let i = match t {
                    crate::control::Target::Index(i) | crate::control::Target::Place(i) => self.sources.get(*i).and_then(|s| names.iter().position(|n| *n == s.name)),
                    t => t.find(&names),
                };
                let Some(i) = i else {
                    self.clips.recent(secs)?; // (says "start recording first" when it isn't)
                    bail!("{t} isn't being recorded on its own, so it can't be replayed (its \"Record to its own file\" is off, or the files are ProRes)");
                };
                vec![(angles[i].1.recent(secs)?, angles[i].2.as_ref().map(|v| v.position()))]
            }
            ReplayAngle::Quad => {
                self.clips.recent(secs)?;
                let angles = self.angles.lock_ok();
                let lanes: Vec<_> = angles.iter().take(4).filter_map(|a| Some((a.1.recent(secs).ok()?, a.2.as_ref().map(|v| v.position())))).collect();
                if lanes.len() < 2 {
                    bail!("a replay from every angle needs at least two sources recording their own files");
                }
                lanes
            }
        };
        let speed = if slow { cfg.replay.slow_speed.clamp(0.1, 1.0) } else { 1.0 };
        let d = self.replay.start_framed(lanes, speed)?;
        (self.waker)();
        Ok(d)
    }

    /// Pan, tilt and zoom controls of a source (a PTZ or virtual camera).
    pub fn ptz(&self, source: usize) -> Option<Arc<ptz::PtzCamera>> {
        self.sources.get(source)?.input.ptz()
    }

    /// Media players set to "restart when on air" start from the top when
    /// a scene brings them on.
    fn restart_players_going_on_air(&self, scene: &crate::scene::Scene) {
        restart_players(&self.switcher, &self.config(), scene, |i| self.player(i));
    }

    /// Controls of a media player source.
    pub fn player(&self, source: usize) -> Option<Arc<player::PlayerControl>> {
        self.sources.get(source)?.input.player.lock_ok().clone()
    }

    pub fn set_auto_switch(&self, on: bool) {
        self.auto.enabled.store(on, Ordering::Relaxed);
        self.auto.wake();
        if on && self.config().auto_switch.rules.is_empty() {
            self.status.lock_ok().push(LogLevel::Info, "Auto-switching has no rules yet: add them in Scenes › Other › Auto-switching.");
        }
        (self.waker)();
    }

    pub fn auto_switch_enabled(&self) -> bool {
        self.auto.enabled.load(Ordering::Relaxed)
    }

    /// Whether an input is on air (the scene or the operator may change it).
    pub fn is_on(&self, input: usize) -> bool {
        self.audio.get(input).is_some_and(|a| a.shared.is_on())
    }

    /// Each input's level as its meter on the desk shows it: the loudest
    /// channel's peak (dBFS) of what goes to the mixes, after voice
    /// processing and before the fader and ON. The one level the desk,
    /// Sound › Inputs, the phone, OSC, the pre-show check and the guide
    /// all show (numbers audit #4). None while an input isn't open yet.
    pub fn input_levels(&self) -> Vec<Option<f32>> {
        input_levels(&self.status.lock_ok().meters, self.audio.len())
    }

    /// Host time the current stream started.
    pub fn stream_started_at(&self) -> Option<Ns> {
        if self.is_streaming() {
            *self.stream_started.lock_ok()
        } else {
            None
        }
    }

    /// Hear these of an input's channels left and right, without reopening it
    /// (its WAV carries on, with every channel as before).
    pub fn set_sides(&self, input: usize, left: u32, right: u32) {
        if let Some(a) = self.audio.get(input) {
            a.shared.set_sides(left, right);
        }
        if let Some(a) = self.cfg.lock_ok().audio.get_mut(input) {
            (a.program_left, a.program_right) = (left, right);
        }
    }

    pub fn set_gain(&self, input: usize, db: f64) {
        if let Some(a) = self.audio.get(input) {
            a.shared.set_gain_db(db);
        }
    }

    pub fn set_in_program(&self, input: usize, on: bool) {
        if let Some(a) = self.audio.get(input) {
            a.shared.set_in_program(on);
        }
    }

    // ---- recording (see take.rs) ---------------------------------------------------

    /// Cutaway is quitting: a podcast copy being made stops rather than
    /// keeping the window open (an engine restart still waits for it).
    pub fn stop_podcast(&self) {
        self.podcast_stop.store(true, Ordering::Relaxed);
    }

    pub fn wait_finalized(&self) {
        let jobs: Vec<JoinHandle<()>> = std::mem::take(&mut *self.finalizers.lock_ok());
        for h in jobs {
            let _ = h.join();
        }
    }

    /// As if a recording were being saved, until `done` hears something.
    #[cfg(test)]
    pub fn save_until(&self, done: crossbeam_channel::Receiver<()>, take: recorder::TakeReport) {
        let status = self.status.clone();
        status.lock_ok().rec = RecState::Finalizing { folder: take.folder.clone(), step: "Saving".into(), done: 0.5, left_mb: 0 };
        self.finalizers.lock_ok().push(std::thread::spawn(move || {
            let _ = done.recv();
            let mut st = status.lock_ok();
            st.rec = RecState::Idle;
            st.saved_takes.push(take);
        }));
    }

    pub(crate) fn describe_setup(&self) -> String {
        let mut s = String::new();
        s += &format!("Program: {}x{} @ {} fps, drawn by {}\n", self.info.canvas.0, self.info.canvas.1, self.info.fps, self.info.compositor);
        s += &format!("Video encoding: {}\n", self.encoder_description());
        if !self.audio.is_empty() {
            // (Windows' encoder tops out at 192.)
            let most = if cfg!(windows) { 192 } else { u32::MAX };
            s += &format!("Audio encoding: AAC {} kbps, 48 kHz stereo\n", self.config().output.audio_bitrate_kbps.min(most));
        }
        s += "\nSources:\n";
        for (i, src) in self.sources.iter().enumerate() {
            let wide = src.crop_of.and_then(|w| self.sources.iter().find(|s| s.uid == w));
            let recorded = match wide {
                Some(w) => format!(" [saved as a crop of {}]", w.name),
                None if src.record => String::new(),
                None => " [not recorded]".into(),
            };
            s += &format!("  {}. {} - {} ({}x{} @ {}){recorded}\n", i + 1, src.name, src.description(), src.size.0, src.size.1, src.fps);
        }
        if !self.audio.is_empty() {
            s += "\nAudio inputs:\n";
            for (i, a) in self.audio.iter().enumerate() {
                s += &format!("  {}. {} - {}\n", i + 1, a.name, a.description());
            }
        }
        s
    }

    /// The recording and the stream stopped, and the recording saved. The
    /// cameras stay open: closing one can hang, and nothing's lost by then.
    pub fn stop_and_save(&self) {
        self.stop_stream();
        if self.is_recording() {
            self.stop_recording();
        }
        self.wait_finalized();
    }

    /// Stop everything. Finishes an active recording and stream first. (Not
    /// the scheduled YouTube event: whoever holds it waits for that.)
    pub fn shutdown(&mut self) {
        if self.stop.load(Ordering::Relaxed) {
            return;
        }
        self.stop_and_save();
        guests::hub().detach_engine();
        if let Some((_, outs)) = self.ndi_out.lock_ok().take() {
            self.stop_ndi_outputs(outs);
        }
        self.monitor.lock_ok().take();
        self.outputs.lock_ok().clear();
        if let Some((_, r)) = self.vcam.lock_ok().take() {
            drop(r);
        }
        self.stop.store(true, Ordering::Relaxed);
        self.auto.wake();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
        // The compositor's spare frame buffers (up to ~150 MB at 4K).
        crate::media::free_readback_buffers();
        for s in &self.sources {
            s.input.close();
        }
        for a in &self.audio {
            a.input.close();
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The Sound column shows the stream mix's meter once there's somewhere to
/// stream to (going live needs one).
fn stream_meter_shown(cfg: &Config) -> bool {
    cfg.streaming.destinations.iter().any(|d| d.enabled)
}

/// When a switch's sound change lands, and how long it fades.
fn scene_audio_timing(mode: TransitionMode, duration_ms: u32) -> (Ns, Ns) {
    let fade = if mode != TransitionMode::Cut { duration_ms.max(20) as i64 * 1_000_000 } else { 20_000_000 };
    (clock::now() - VIDEO_LATENCY, fade)
}

/// Scenes can turn audio inputs on or off; the change is timed to land
/// with the picture change and fades along with a transition.
fn apply_scene_audio(inputs: &[(String, Arc<InputShared>)], scene: &crate::scene::Scene, (at, fade): (Ns, Ns)) {
    if scene.audio_on.is_empty() && scene.audio_off.is_empty() {
        return;
    }
    for (names, on) in [(&scene.audio_on, true), (&scene.audio_off, false)] {
        for n in names {
            if let Some((_, a)) = inputs.iter().find(|(name, _)| name.eq_ignore_ascii_case(n.trim())) {
                if a.is_on() != on {
                    a.set_on_at(on, at, fade);
                }
            }
        }
    }
}

/// A source's open error as a line for its tile, when it's something the
/// person can fix (the camera isn't allowed); None for the rest, which
/// stay in the status light and the Log.
pub fn tile_reason(err: &str) -> Option<String> {
    let l = err.to_lowercase();
    if l.contains("isn't allowed to use cameras") {
        Some("Cutaway may not use cameras: System Settings › Privacy & Security › Camera".into())
    } else if l.contains("windows blocked access") {
        Some("Windows blocked the camera: Windows Settings › Privacy & security › Camera".into())
    } else {
        None
    }
}

fn describe_encoder(codec: crate::media::VideoCodec, wanted: &str) -> String {
    match encode::resolve_backend(codec, wanted) {
        Ok(b) => format!("{} · {}", encode::codec_name(codec), encode::describe_backend(b)),
        Err(e) => format!("{e}"),
    }
}

// ---------------------------------------------------------------------------
// The compositor thread

struct CompositorLoop {
    /// A new line-up of sources to take up, and the last one taken up.
    lineup: Arc<Mutex<Option<CompLineup>>>,
    lineup_done: Arc<AtomicU64>,
    comp: Compositor,
    slots: Vec<Arc<SourceSlot>>,
    thumbs: Vec<Arc<FrameSlot>>,
    preview: Arc<FrameSlot>,
    preview_bus: Arc<FrameSlot>,
    tall: Arc<Mutex<TallState>>,
    tall_generation: u64,
    /// While the vertical version is on: its settings and framing.
    tall_on: Option<(crate::config::VerticalConfig, vertical::Framing)>,
    tall_preview: Arc<FrameSlot>,
    graphics: Arc<graphics::Graphics>,
    looks: Arc<Mutex<LookState>>,
    looks_generation: u64,
    preview_width: Arc<AtomicU32>,
    switcher: Arc<Switcher>,
    taps: Arc<Mutex<VideoTaps>>,
    status: Arc<Mutex<Status>>,
    stop: Arc<AtomicBool>,
    waker: Waker,
    fps: u32,
    skips: Arc<AtomicU64>,
    captions: CaptionsSlot,
    masks: Vec<Arc<cutout::MaskSlot>>,
    stinger: Arc<stinger::StingerPlayer>,
    replay: Arc<replay::ReplayPlayer>,
    replay_label: Arc<AtomicBool>,
}

impl CompositorLoop {
    fn run(mut self) {
        let fps = self.fps;
        let frame_ns = NS_PER_SEC / fps as i64;
        let preview_every = fps.div_ceil(30).max(1) as i64;
        let thumb_every = fps.div_ceil(15).max(1) as i64;
        let mut k = grid_index(clock::now() - VIDEO_LATENCY, fps);
        let mut stream_grid: Option<(Ns, i64)> = None; // (from, next stream frame index)
        let mut tall_grid: Option<(Ns, i64)> = None;
        let mut warned_tall = false;
        let mut warned_clean = false;
        let mut warned_program = false;
        let mut warned_stream = false;
        let mut last_behind: Option<Instant> = None;
        let mut serial = 0u64;
        // (A bug in one frame drops that frame, not the picture for the rest of the show.)
        let mut steady = Steady::new("The program picture");
        // Pictures that couldn't be drawn, in a row, and what was said about it.
        let mut undrawn = 0u32;
        let mut undrawn_said: Option<String> = None;
        let status = self.status.clone();
        while !self.stop.load(Ordering::Relaxed) {
            let ok = steady.step_if(&status, || {
                let mut drew = false;
                let t = grid_time(k, fps);
                clock::sleep_until(t + VIDEO_LATENCY);
                // Sources added, removed or moved: everything follows at once,
                // between frames.
                let lineup = self.lineup.lock_ok().take();
                if let Some(l) = lineup {
                    self.comp.set_lineup(&l.from, &l.restarting, &l.sizes);
                    self.comp.set_looks(&l.looks, &l.style);
                    self.switcher.remap_sources(&l.same, l.aspects, l.uids);
                    self.slots = l.slots;
                    self.thumbs = l.thumbs;
                    // (New tiles get their thumbnails even if the picture
                    // hasn't changed.)
                    self.comp.forget_thumbs();
                    self.masks = l.masks;
                    self.lineup_done.store(l.generation, Ordering::Release);
                }
                let looks = {
                    let l = self.looks.lock_ok();
                    (l.generation != self.looks_generation).then(|| (l.generation, l.looks.clone(), l.style.clone()))
                };
                let mut unused = Vec::new();
                if let Some((generation, looks, style)) = looks {
                    self.comp.set_looks(&looks, &style);
                    // (The first picture has its colours already.)
                    if std::mem::replace(&mut self.looks_generation, generation) == 0 {
                        unused = self.comp.wait_for_looks(Duration::from_secs(5));
                    }
                }
                unused.extend(self.comp.take_loaded());
                for (i, why) in unused {
                    self.status.lock_ok().push(LogLevel::Warning, format!("Source {}: {why}", i + 1));
                }
                let pw = self.preview_width.load(Ordering::Relaxed);
                if pw != self.comp.preview_width() {
                    self.comp.set_preview_width(pw);
                }
                {
                    let t = self.tall.lock_ok();
                    if t.generation != self.tall_generation {
                        self.tall_generation = t.generation;
                        self.tall_on = t.cfg.enabled.then(|| (t.cfg.clone(), vertical::framing(&t.cfg, &t.names)));
                        self.comp.set_tall(t.cfg.enabled.then(|| t.cfg.size()), t.cfg.graphics);
                        if !t.cfg.enabled {
                            self.tall_preview.clear();
                        }
                    }
                }
                // Who wants this frame?
                let (program_tx, stream, listeners, tall_tx, tall_stream, clean_tx) = {
                    let taps = self.taps.lock_ok();
                    (
                        taps.program.as_ref().filter(|p| t >= p.from).map(|p| p.tx.clone()),
                        taps.stream.as_ref().map(|s| (s.tx.clone(), s.from, s.size, s.fps.min(fps).max(1))),
                        taps.listeners.iter().map(|l| l.1.clone()).collect::<Vec<_>>(),
                        taps.tall.as_ref().filter(|p| t >= p.from).map(|p| p.tx.clone()),
                        taps.tall_stream.as_ref().map(|s| (s.tx.clone(), s.from, s.fps.min(fps).max(1))),
                        taps.clean.as_ref().filter(|p| t >= p.from).map(|p| p.tx.clone()),
                    )
                };
                // The vertical stream, on its own frame grid.
                let mut tall_stream_now = None;
                match tall_stream.filter(|_| self.tall_on.is_some()) {
                    Some((tx, from, sfps)) => {
                        if tall_grid.is_none_or(|g| g.0 != from) {
                            tall_grid = Some((from, 0));
                        }
                        let (from, next) = tall_grid.unwrap();
                        if t >= from + grid_time(next, sfps) {
                            tall_stream_now = Some(tx);
                            tall_grid = Some((from, grid_index(t - from + 1, sfps)));
                        }
                    }
                    None => tall_grid = None,
                }
                let tall_tx = tall_tx.filter(|_| self.tall_on.is_some());
                let mut stream_now = None;
                match stream {
                    Some((tx, from, size, sfps)) => {
                        if stream_grid.is_none_or(|g| g.0 != from) {
                            stream_grid = Some((from, 0));
                        }
                        let (from, next) = stream_grid.unwrap();
                        if t >= from + grid_time(next, sfps) {
                            stream_now = Some((tx, size));
                            stream_grid = Some((from, grid_index(t - from + 1, sfps)));
                        }
                    }
                    None => {
                        stream_grid = None;
                        // The next stream warns again if it can't keep up.
                        warned_stream = false;
                    }
                }
                let canvas = self.comp.canvas_size();
                // (Not when there's something only the stream shows, like
                // captions kept off the recording: then it gets its own picture.)
                let stream_extra = self.captions.lock_ok().as_ref().is_some_and(|(_, c)| c.layer().is_some_and(|l| l.stream_only));
                let stream_is_program = !stream_extra && stream_now.as_ref().is_some_and(|(_, s)| *s == canvas);
                // Monitor pictures only at full rate while something looks at
                // them (the window, the second screen, the phone, key pictures);
                // otherwise once a second.
                let thumbs: Vec<usize> = if k % thumb_every == 0 {
                    (0..self.slots.len()).filter(|&i| !self.slots[i].stale(1.0) && self.thumbs.get(i).is_some_and(|t| t.wanted())).collect()
                } else {
                    Vec::new()
                };
                let preview_now = k % preview_every == 0;
                let bus = if preview_now && self.preview_bus.wanted() { self.switcher.preview_states() } else { None };
                let wants = Wants {
                    program: program_tx.is_some() || stream_is_program || !listeners.is_empty(),
                    stream: stream_now.as_ref().filter(|_| !stream_is_program).map(|(_, s)| *s),
                    preview: preview_now && self.preview.wanted(),
                    preview_bus: bus.is_some(),
                    thumbs,
                    tall: tall_tx.is_some() || tall_stream_now.is_some(),
                    tall_preview: preview_now && self.tall_on.is_some() && self.tall_preview.wanted(),
                    clean: clean_tx.is_some(),
                };
                if wants.program || wants.stream.is_some() || wants.preview || wants.preview_bus || !wants.thumbs.is_empty() || wants.tall || wants.tall_preview || wants.clean {
                    self.comp.set_black(self.switcher.black_level());
                    let layout = self.switcher.layout();
                    // A transition cut short by another: that one starts from
                    // the picture on screen, kept before anything new goes in.
                    if let Some(was) = layout.to_keep() {
                        self.comp.keep_picture(was);
                    }
                    // The vertical version follows the same scenes.
                    let mut tall_sources = Vec::new();
                    if let Some((cfg, framing)) = &self.tall_on {
                        let (w, h) = cfg.size();
                        let aspect = w as f32 / h as f32;
                        let names = self.tall.lock_ok().names.clone();
                        let canvas_aspect = canvas.0 as f32 / canvas.1.max(1) as f32;
                        let taken: Vec<([f32; 4], f32)> = if cfg.graphics { self.graphics.corner_places(t).into_iter().map(|(r, on)| (vertical::graphic_rect(r, canvas_aspect, aspect), on)).collect() } else { Vec::new() };
                        let frames_of = |scene: &crate::scene::Scene| {
                            let l = cfg.layout_of(&scene.name);
                            let one = names.iter().position(|n| n.eq_ignore_ascii_case(&l.source));
                            vertical::frames_clear_of(scene, l.mode, one, aspect, framing, &taken)
                        };
                        fn mixed(m: &switcher::SceneMix, frames_of: &dyn Fn(&crate::scene::Scene) -> Vec<vertical::TallFrame>) -> Vec<vertical::TallFrame> {
                            let from = m.from.as_ref().map(|f| mixed(f, frames_of));
                            vertical::compose(from.as_deref(), &frames_of(&m.to), m.t)
                        }
                        let frames = mixed(&self.switcher.scenes_now(), &frames_of);
                        if wants.tall || wants.tall_preview {
                            tall_sources = frames.iter().filter(|f| f.alpha > 0.001).map(|f| f.source).collect();
                        }
                        self.comp.set_tall_frames(frames);
                    }
                    // New pictures, for the sources this frame draws: on air (both
                    // scenes mid-transition), the preview bus, the multiview tiles
                    // and the vertical version. The rest keep their last picture on
                    // the GPU, rather than every camera being copied every frame.
                    let drawn = sources_drawn(self.slots.len(), &layout, bus.as_deref(), &wants.thumbs, &tall_sources);
                    for (i, slot) in self.slots.iter().enumerate() {
                        if !drawn[i] {
                            continue;
                        }
                        if let Some(f) = slot.pick(t) {
                            self.comp.upload(i, &f);
                            // Background removal: the mask made from this picture.
                            match self.masks.get(i).filter(|m| m.on.load(Ordering::Relaxed)).and_then(|m| m.pick(f.pts)) {
                                Some((pts, mask)) => self.comp.upload_mask(i, pts, &mask),
                                None => self.comp.clear_mask(i),
                            }
                        }
                    }
                    if let switcher::Layout::Stinger { elapsed, .. } = &layout {
                        let f = self.stinger.frame_at(*elapsed);
                        self.comp.set_stinger(f.as_ref(), self.stinger.matte());
                    }
                    match self.replay.frame() {
                        Some(r) => self.comp.set_replay(Some(&r.frame), r.alpha, self.replay_label.load(Ordering::Relaxed)),
                        None => self.comp.set_replay(None, 0.0, false),
                    }
                    // Name titles that follow the program name whoever fills it
                    // (mid-mix, the new scene's people from halfway).
                    // Not while a close-up's person may not be in it.
                    let leads = self.switcher.filling_now().main_sources();
                    let unsure: Vec<usize> = leads.iter().copied().filter(|i| self.slots.get(*i).is_some_and(|s| !s.named.load(Ordering::Relaxed))).collect();
                    self.graphics.follow_sure(&leads, &unsure, t, &|id| guests::hub().guest_name(id));
                    let mut graphics = self.graphics.layers(t);
                    // A scene that shows no graphics (captions stay).
                    graphics::fade_all(&mut graphics, self.switcher.graphics_shown());
                    if let Some((_, c)) = &*self.captions.lock_ok() {
                        let hidden = graphics.is_empty();
                        graphics.extend(c.layer_clear_of(|| if hidden { Vec::new() } else { self.graphics.in_the_way(t) }));
                    }
                    serial += 1;
                    match self.comp.render(&layout, bus.as_deref(), &graphics, t, serial, &wants) {
                        Ok(r) => {
                            drew = true;
                            undrawn = 0;
                            if let Some(said) = undrawn_said.take() {
                                self.status.lock_ok().recovered(&said);
                            }
                            let mut stream_frame = r.stream;
                            if let Some(p) = r.program {
                                if stream_is_program {
                                    stream_frame = Some(p.clone());
                                }
                                for l in &listeners {
                                    let _ = l.try_send(p.clone());
                                }
                                if let Some(tx) = program_tx {
                                    if tx.try_send(p).is_err() && !warned_program {
                                        warned_program = true;
                                        self.status.lock_ok().push(
                                            LogLevel::Warning,
                                            "Program: the computer can't keep up, so some frames are being skipped (the file repeats the frame before in their place, so it stays in time). Record fewer sources, or lower the program's size or bitrate.",
                                        );
                                    }
                                }
                            }
                            if let (Some(f), Some((tx, _))) = (stream_frame, stream_now) {
                                if tx.try_send(f).is_err() && !warned_stream {
                                    warned_stream = true;
                                    self.status.lock_ok().push(LogLevel::Warning, "Stream: the computer can't keep up, so the stream may stutter. Lower the stream's size, frame rate or bitrate in Record & stream › Streaming.");
                                }
                            }
                            // The window is woken only for a new picture
                            // someone is looking at.
                            let mut fresh = false;
                            if let Some((w, h, rgba)) = r.preview {
                                fresh |= self.preview.read_recently();
                                self.preview.put(Frame { width: w as usize, height: h as usize, rgba });
                            }
                            if let Some((w, h, rgba)) = r.preview_bus {
                                fresh |= self.preview_bus.read_recently();
                                self.preview_bus.put(Frame { width: w as usize, height: h as usize, rgba });
                            }
                            for (i, w, h, rgba) in r.thumbs {
                                fresh |= self.thumbs[i].read_recently();
                                self.thumbs[i].put(Frame { width: w as usize, height: h as usize, rgba });
                            }
                            // Same picture as last time: still current.
                            for i in r.thumbs_same {
                                self.thumbs[i].touch();
                            }
                            if let Some((w, h, rgba)) = r.tall_preview {
                                fresh |= self.tall_preview.read_recently();
                                self.tall_preview.put(Frame { width: w as usize, height: h as usize, rgba });
                            }
                            if let (Some(f), Some(tx)) = (r.clean, &clean_tx) {
                                if tx.try_send(f).is_err() && !warned_clean {
                                    warned_clean = true;
                                    self.status.lock_ok().push(LogLevel::Warning, "Program without graphics: the computer can't keep up, so some frames are being skipped (the file repeats the frame before in their place, so it stays in time).");
                                }
                            }
                            if let Some(f) = r.tall {
                                if let Some(tx) = &tall_stream_now {
                                    let _ = tx.try_send(f.clone());
                                }
                                if let Some(tx) = &tall_tx {
                                    if tx.try_send(f).is_err() && !warned_tall {
                                        warned_tall = true;
                                        self.status.lock_ok().push(LogLevel::Warning, "Vertical version: the computer can't keep up, so some frames are being skipped (the file repeats the frame before in their place, so it stays in time).");
                                    }
                                }
                            }
                            if fresh {
                                (self.waker)();
                            }
                        }
                        Err(e) => {
                            let mut st = self.status.lock_ok();
                            st.push(LogLevel::Error, format!("The program picture couldn't be drawn: {e:#}"));
                            undrawn += 1;
                            if undrawn >= DRAW_GIVE_UP {
                                if undrawn == DRAW_GIVE_UP {
                                    st.alerts.push(stopped_working("The program picture"));
                                }
                                let said = format!("the program picture stopped: {e:#}");
                                st.fatal = Some(said.clone());
                                undrawn_said = Some(said);
                            }
                            drop(st);
                            (self.waker)();
                            std::thread::sleep(Duration::from_secs(1));
                        }
                    }
                }
                k += 1;
                let now = clock::now();
                if now > grid_time(k, fps) + VIDEO_LATENCY + 4 * frame_ns {
                    let jump = grid_index(now - VIDEO_LATENCY, fps);
                    self.skips.fetch_add((jump - k).max(0) as u64, Ordering::Relaxed);
                    k = jump;
                    if last_behind.is_none_or(|l| l.elapsed() > Duration::from_secs(30)) {
                        last_behind = Some(Instant::now());
                        self.status.lock_ok().push(LogLevel::Warning, "The computer couldn't keep up for a moment, so the program picture skipped some frames. Closing other apps may help.");
                    }
                }
                drew
            });
            if !ok {
                k += 1;
            }
        }
    }
}

/// Which sources a frame draws (by index): any shown in the layout (both
/// scenes of a transition), the preview bus, the multiview tiles being
/// redrawn, and the vertical version's frames.
fn sources_drawn(n: usize, layout: &switcher::Layout, bus: Option<&[crate::scene::PadState]>, thumbs: &[usize], tall: &[usize]) -> Vec<bool> {
    let mut drawn = vec![false; n];
    let mut mark = |states: &[crate::scene::PadState]| {
        for (i, s) in states.iter().enumerate().take(n) {
            if s.alpha > 0.001 {
                drawn[i] = true;
            }
        }
    };
    let mut shown = layout;
    while let switcher::Layout::Stinger { under, .. } = shown {
        shown = under;
    }
    match shown {
        switcher::Layout::One(states) | switcher::Layout::Kept { to: states, .. } => mark(states),
        switcher::Layout::Two { from, to, .. } => {
            mark(from);
            mark(to);
        }
        switcher::Layout::Stinger { .. } => {}
    }
    if let Some(b) = bus {
        mark(b);
    }
    for &i in thumbs.iter().chain(tall) {
        if let Some(d) = drawn.get_mut(i) {
            *d = true;
        }
    }
    drawn
}

/// Keeps one of the engine's own threads (the mixer, the compositor, the
/// watchdog, automatic switching) going through a bug in one of its steps:
/// that step is dropped, the Log says so, and the next one runs as usual,
/// so one bad moment doesn't silently stop the sound or the picture for
/// the rest of the show. A step that fails every time is reported as a
/// fatal problem (restart Cutaway).
pub struct Steady {
    what: &'static str,
    in_a_row: u32,
    /// What it reported as fatal (taken back when it works again).
    said: Option<String>,
    logged: Option<Instant>,
    /// The pause after a failure, per failure in a row.
    backoff: Duration,
}

/// Steps failing one after another before it's reported as fatal.
const STEADY_GIVE_UP: u32 = 50;

/// Program pictures that couldn't be drawn, one after another (a second
/// apart), before it's reported as fatal.
const DRAW_GIVE_UP: u32 = 3;

/// What's put on screen when one of the engine's threads fails for good.
fn stopped_working(what: &str) -> String {
    format!("{what} has stopped working. Save what you can and restart Cutaway.")
}

impl Steady {
    pub fn new(what: &'static str) -> Self {
        Steady { what, in_a_row: 0, said: None, logged: None, backoff: Duration::from_millis(5) }
    }

    /// Run one step of the loop. False if it failed (it was dropped).
    pub fn step(&mut self, status: &Mutex<Status>, f: impl FnOnce()) -> bool {
        self.step_if(status, || {
            f();
            true
        })
    }

    /// The same, where not every step does the work that can fail (the
    /// compositor draws only when a picture is wanted): `f` says whether
    /// this one did, and only those count as working again.
    pub fn step_if(&mut self, status: &Mutex<Status>, f: impl FnOnce() -> bool) -> bool {
        let e = match crate::util::guard(self.what, || Ok(f())) {
            Ok(false) => return true,
            Ok(true) => {
                self.in_a_row = 0;
                if let Some(said) = self.said.take() {
                    status.lock_ok().recovered(&said);
                }
                return true;
            }
            Err(e) => e,
        };
        self.in_a_row += 1;
        let mut st = status.lock_ok();
        if self.in_a_row >= STEADY_GIVE_UP {
            let said = format!("{} keeps failing: {e:#}", self.what.to_lowercase());
            if self.in_a_row == STEADY_GIVE_UP {
                st.push(LogLevel::Error, format!("{e:#}, again and again. Save what you can and restart Cutaway."));
                st.alerts.push(stopped_working(self.what));
            }
            st.fatal = Some(said.clone());
            self.said = Some(said);
        } else if self.logged.is_none_or(|t| t.elapsed() > Duration::from_secs(10)) {
            self.logged = Some(Instant::now());
            st.push(LogLevel::Error, format!("{e:#}. It carried on."));
        }
        drop(st);
        // (A step that fails every time mustn't spin.)
        std::thread::sleep(self.backoff * self.in_a_row.min(40));
        false
    }
}

pub fn fmt_duration(d: Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bug in one step of an engine thread drops that step and the loop
    /// carries on (said once in a while); one that fails every time is
    /// reported as fatal.
    #[test]
    fn a_failing_step_doesnt_stop_the_thread() {
        let status = Mutex::new(Status::default());
        let mut steady = Steady::new("The sound mixer");
        steady.backoff = Duration::ZERO;
        let mut ran = 0;
        assert!(steady.step(&status, || ran += 1));
        assert!(!steady.step(&status, || panic!("index out of bounds")));
        assert!(steady.step(&status, || ran += 1), "the next step runs as usual");
        assert_eq!(ran, 2);
        {
            let st = status.lock_ok();
            assert!(st.fatal.is_none());
            let said: Vec<&String> = st.log.iter().map(|l| &l.text).filter(|t| t.contains("The sound mixer failed unexpectedly: index out of bounds")).collect();
            assert_eq!(said.len(), 1, "{:?}", st.log);
        }
        for _ in 0..STEADY_GIVE_UP {
            assert!(!steady.step(&status, || panic!("always")));
        }
        let st = status.lock_ok();
        assert!(st.fatal.as_deref().is_some_and(|f| f.starts_with("the sound mixer keeps failing")), "{:?}", st.fatal);
        assert!(st.log.len() <= 4, "not a line per failure: {}", st.log.len());
        assert_eq!(st.alerts.len(), 1, "said on screen, once: {:?}", st.alerts);
        drop(st);
        // Still failing much later: never "It carried on".
        steady.logged = None;
        assert!(!steady.step(&status, || panic!("always")));
        assert!(!status.lock_ok().log.back().unwrap().text.contains("carried on"), "{:?}", status.lock_ok().log.back());
        // Working again: the problem goes, but not one something else reported.
        assert!(steady.step(&status, || ()));
        assert!(status.lock_ok().fatal.is_none());
        for _ in 0..STEADY_GIVE_UP {
            steady.step(&status, || panic!("always"));
        }
        status.lock_ok().fatal = Some("something else".into());
        assert!(steady.step(&status, || ()));
        assert_eq!(status.lock_ok().fatal.as_deref(), Some("something else"));
    }

    /// Captions switched on before their speech model is there start by
    /// themselves once it's downloaded, and the log says they can't yet just
    /// once (audit B5).
    #[cfg(all(not(target_os = "macos"), feature = "whisper"))]
    #[test]
    fn captions_start_when_their_speech_model_arrives() {
        use crate::platform::whisper;
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let dir = std::env::temp_dir().join(format!("cutaway-models-{}", std::process::id()));
        // (Put back at the end, also when it fails: other things look there.)
        struct PutBack([(&'static str, Option<std::ffi::OsString>); 2]);
        impl Drop for PutBack {
            fn drop(&mut self) {
                for (k, was) in &self.0 {
                    match was {
                        Some(v) => std::env::set_var(k, v),
                        None => std::env::remove_var(k),
                    }
                }
            }
        }
        let _env = PutBack(["XDG_DATA_HOME", "LOCALAPPDATA"].map(|k| (k, std::env::var_os(k))));
        std::env::set_var("XDG_DATA_HOME", &dir);
        std::env::set_var("LOCALAPPDATA", &dir);
        let Some((cfg, e, _rx)) = small_engine(vec![small("Bars", "test:smpte")]) else { return };
        let mut on = cfg.clone();
        on.captions.enabled = true;
        let (language, model) = (on.captions.language.clone(), on.captions.model);
        let said = || e.status.lock_ok().log.iter().filter(|l| l.text.contains("isn't downloaded yet")).count();
        e.update_config(&on).unwrap();
        for g in [-1.0, -2.0] {
            on.mix.monitor_volume_db = g;
            e.update_config(&on).unwrap();
            e.captions_when_ready();
        }
        assert!(e.captions().is_none());
        assert_eq!(said(), 1, "not again for every other change");
        // The file is there but still being checked.
        let file = whisper::models_dir().join(whisper::model_file(&language, model).file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        whisper::pretend_downloading(&language, model, true);
        std::fs::write(&file, vec![0u8; 1_200_000]).unwrap();
        e.captions_when_ready();
        assert!(e.captions().is_none(), "not before the download is over");
        whisper::pretend_downloading(&language, model, false);
        e.captions_when_ready();
        // (Not a real model, so it won't listen: it did start.)
        assert!(e.captions().is_some());
        // Switched off, it stays off.
        on.captions.enabled = false;
        e.update_config(&on).unwrap();
        e.captions_when_ready();
        assert!(e.captions().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An engine with small test sources, and its program pictures as they
    /// come out (None where it can't start).
    fn small_engine(sources: Vec<crate::config::SourceConfig>) -> Option<(Config, Engine, crossbeam_channel::Receiver<VideoFrame>)> {
        let mut cfg = Config::default();
        (cfg.program.width, cfg.program.height, cfg.program.fps) = (320, 180, 15);
        cfg.output.folder = std::env::temp_dir().join(format!("cutaway-small-{}", std::process::id()));
        cfg.sources = sources;
        cfg.assign_uids();
        let e = match Engine::start(&cfg, Arc::new(|| {})) {
            Ok(e) => e,
            Err(err) => {
                eprintln!("skipping: the engine can't start here ({err:#})");
                return None;
            }
        };
        let (tx, rx) = bounded::<VideoFrame>(64);
        e.video_taps.lock_ok().listeners.push((999, tx));
        Some((cfg, e, rx))
    }

    fn small(name: &str, device: &str) -> crate::config::SourceConfig {
        crate::config::SourceConfig { name: name.into(), device: device.into(), width: 320, height: 180, fps: 15, ..Default::default() }
    }

    fn mean_luma(f: &VideoFrame) -> f64 {
        f.pixels.with_planes(|p| (0..p.y.len()).step_by(97).map(|i| p.y[i] as f64).sum::<f64>() / (p.y.len() / 97) as f64)
    }

    /// How bright the program is `ms` from now.
    fn program_luma(rx: &crossbeam_channel::Receiver<VideoFrame>, ms: u64) -> f64 {
        std::thread::sleep(Duration::from_millis(ms));
        mean_luma(&rx.try_iter().last().expect("program frames"))
    }

    /// A camera changed while it's on air (its delay, size, rate, device or,
    /// during a recording, its name) restarts, and is still in the scene
    /// when it's back.
    #[test]
    fn changing_a_camera_on_air_keeps_it_in_the_program() {
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let Some((cfg, mut e, rx)) = small_engine(vec![small("Bars", "test:smpte"), small("Dark", "test:ball")]) else { return };
        let scenes = cfg.effective_scenes();
        e.take_scene(&scenes[1], TransitionMode::Cut, 0);
        e.take_scene(&scenes[0], TransitionMode::Cut, 0);
        e.switcher.set_preview(Some(scenes[0].clone()));
        let on_air = program_luma(&rx, 800);
        assert!(on_air > 40.0, "the bars: {on_air}");
        let mut now = cfg.clone();
        type Edit = fn(&mut crate::config::SourceConfig);
        let edits: [(&str, Edit); 4] = [
            ("delay", |s| s.delay_ms = 40),
            ("size", |s| (s.width, s.height) = (640, 360)),
            ("frame rate", |s| s.fps = 30),
            ("device", |s| s.device = "test:gradient".into()),
        ];
        for (what, edit) in edits {
            let before = e.sources[0].input.clone();
            edit(&mut now.sources[0]);
            e.apply_lineup(&now);
            e.update_config(&now).unwrap();
            assert!(!Arc::ptr_eq(&before, &e.sources[0].input), "{what}: it restarts");
            // (From the last picture on air to the first new one, with nothing
            // of the background in between.)
            let _ = rx.try_iter().count();
            let shows = |s: &crate::scene::Scene| s.layers.iter().map(|l| l.source).collect::<Vec<_>>();
            assert_eq!(shows(&e.switcher.live()), vec![0], "{what}: still on air");
            assert_eq!(shows(&e.switcher.preview().unwrap()), vec![0], "{what}: still in preview");
            std::thread::sleep(Duration::from_millis(1200));
            let seen: Vec<f64> = rx.try_iter().map(|f| mean_luma(&f)).collect();
            assert!(!seen.is_empty() && seen.iter().all(|l| *l > 40.0), "{what}: its last picture stays up until it's back: {on_air} then {seen:?}");
            // (The kept picture alone would pass that: the camera itself
            // sends again, and that's what is on air.)
            let until = Instant::now() + Duration::from_secs(9);
            while e.sources[0].slot.frames() == 0 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(e.sources[0].slot.frames() > 0, "{what}: the camera never came back");
            let _ = rx.try_iter().count();
            let next = rx.recv_timeout(Duration::from_secs(9)).expect("program frames");
            assert!(mean_luma(&next) > 40.0, "{what}: its own picture again: {}", mean_luma(&next));
        }
        if e.start_recording().is_ok() {
            let before = e.sources[0].input.clone();
            now.rename_source(0, "Stage").unwrap();
            e.apply_lineup(&now);
            e.update_config(&now).unwrap();
            assert!(!Arc::ptr_eq(&before, &e.sources[0].input), "renamed while recording: it restarts");
            let back = program_luma(&rx, 1200);
            assert!(back > 40.0, "renamed while recording: {back}");
            e.stop_recording();
            e.wait_finalized();
        }
        e.shutdown();
        let _ = std::fs::remove_dir_all(&cfg.output.folder);
    }

    /// Opening another show can start the engine again: the YouTube event
    /// still to be ended isn't given up along with the old one.
    #[test]
    fn a_new_engine_carries_on_ending_the_youtube_event() {
        use super::youtube_event::tests::{event, nobody, show};
        use crate::net::{open_events::OpenEvents, youtube_live::Patience};
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let mut cfg = Config::default();
        (cfg.program.width, cfg.program.height, cfg.program.fps) = (320, 180, 15);
        cfg.sources = vec![small("Bars", "test:smpte")];
        let mut e = match Engine::start(&cfg, Arc::new(|| {})) {
            Ok(e) => e,
            Err(e) => {
                eprintln!("skipped: {e:#}");
                return;
            }
        };
        let yt = event(nobody(), OpenEvents::default(), Patience { first: Duration::ZERO, again: vec![Duration::from_secs(600)], ..Default::default() });
        e.youtube_event = yt.clone();
        let live = show(crate::config::Service::Youtube);
        yt.going_live(&live, &e.waker);
        yt.stopped(&live, &e.waker);
        e.shutdown();
        assert!(yt.busy(), "it goes on trying");
        yt.closing();
        yt.wait_ended(Duration::from_secs(60));
    }

    /// A close-up saved with another frame rate than its camera's runs at
    /// the camera's, and isn't restarted when something unrelated changes.
    #[test]
    fn a_close_up_carries_on_when_something_else_changes() {
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let Some((cfg, mut e, rx)) = small_engine(vec![small("Wide", "test:smpte"), small("Close", "vptz:Wide"), small("Other", "test:snow")]) else { return };
        // The camera's rate changes; the close-up's settings still say 15.
        let mut now = cfg.clone();
        now.sources[0].fps = 30;
        e.apply_lineup(&now);
        e.update_config(&now).unwrap();
        let close = cfg.effective_scenes()[1].clone();
        e.take_scene(&close, TransitionMode::Cut, 0);
        let on_air = program_luma(&rx, 1000);
        assert!(on_air > 40.0, "the close-up of the bars: {on_air}");
        let running = e.sources[1].input.clone();
        now.sources[2].delay_ms = 40;
        e.apply_lineup(&now);
        e.update_config(&now).unwrap();
        assert!(Arc::ptr_eq(&running, &e.sources[1].input), "the close-up is untouched");
        assert!(program_luma(&rx, 400) > 40.0);
        e.shutdown();
    }

    /// Every step of a Mix between two full-screen cameras of the same grey
    /// is that grey: nothing of the background shows through.
    #[test]
    fn a_mix_between_two_cameras_never_dips() {
        use crate::scene::PadState;
        let _gpu = compositor::test_gpu_turn();
        let settings = compositor::CompositorSettings { canvas: (320, 180), background_rgb: [0, 0, 0], background_image: None, preview_width: 160, thumb_width: 64 };
        let Ok(mut c) = Compositor::new(&settings) else {
            eprintln!("skipping: no GPU here");
            return;
        };
        let grey = |w: u32, y: u8| VideoFrame::new_nv12(w, 36, 0, vec![y; (w * 36) as usize], vec![128; (w * 18) as usize], 1);
        let aspects = vec![16.0 / 9.0, 16.0 / 9.0, 4.0 / 3.0];
        for (i, w) in [64u32, 64, 48].into_iter().enumerate() {
            c.add_source(w, 36);
            c.upload(i, &grey(w, 180));
        }
        let p = crate::scene::presets(&["Cam 1".to_string(), "Cam 2".to_string(), "Old camera".to_string()]);
        let mut draw = |l: &switcher::Layout, x: usize, y: usize| {
            let r = c.render(l, None, &[], 0, 0, &Wants { program: true, ..Default::default() }).unwrap();
            r.program.unwrap().pixels.with_planes(|pl| pl.y[y * pl.y_stride + x] as i32)
        };
        let sw = Switcher::new((320, 180), aspects.clone(), p[0].clone());
        sw.take(p[1].clone(), TransitionMode::Mix, 1000);
        let started = Instant::now();
        let mut seen = Vec::new();
        while started.elapsed() < Duration::from_millis(1100) {
            let l = sw.layout();
            seen.push((started.elapsed().as_millis(), draw(&l, 160, 90)));
            std::thread::sleep(Duration::from_millis(50));
        }
        println!("a Mix between two greys, (ms, brightness): {seen:?}");
        assert!(seen.iter().all(|(_, y)| (y - 180).abs() <= 2), "{seen:?}");
        // To a picture with bars at its sides: the old one has gone from the
        // bars by the end, rather than staying solid and vanishing.
        let shown = |s: &crate::scene::Scene| -> Vec<PadState> { crate::scene::compose(None, s, 1.0, (320, 180), &aspects) };
        let at = |t: f32| switcher::Layout::Two { from: shown(&p[0]), to: shown(&p[2]), mode: TransitionMode::Mix, t, direction: [1.0, 0.0], dip: [1.0; 3] };
        let (half, end) = (draw(&at(0.5), 4, 90), draw(&at(0.99), 4, 90));
        assert!((half - 98).abs() <= 3 && end <= 20, "in the bars: {half} halfway, {end} at the end");
        // An inset, on air already or leaving, is there from the first frame to the last.
        let mut pip = p[1].clone();
        pip.layers.push(crate::scene::Layer::at(0, 0.70, 0.68, 0.27, 0.27));
        for (from, to, what) in [(&p[0], &pip, "becoming the inset"), (&pip, &p[1], "the inset leaving")] {
            for (i, y) in [(0, 180), (1, 60)] {
                c.upload(i, &VideoFrame::new_nv12(64, 36, 0, vec![y; 64 * 36], vec![128; 64 * 18], 2));
            }
            let mut inset = |t: f32| {
                let l = switcher::Layout::One(crate::scene::compose(Some(from), to, t, (320, 180), &aspects));
                let r = c.render(&l, None, &[], 0, 0, &Wants { program: true, ..Default::default() }).unwrap();
                r.program.unwrap().pixels.with_planes(|pl| pl.y[146 * pl.y_stride + 267] as i32)
            };
            let v: Vec<i32> = [0.02, 0.25, 0.5, 0.75, 0.98].map(&mut inset).to_vec();
            println!("{what}, brightness where it is: {v:?}");
            if what == "becoming the inset" {
                assert!(v.iter().all(|y| (y - 180).abs() <= 3), "{what}: {v:?}");
            } else {
                assert!((v[0] - 180).abs() <= 3 && v[2] > 100 && v[2] < 140 && v[4] < 65, "{what}: {v:?}");
            }
        }
    }

    /// The source on air is removed: the scene that lost everything gives
    /// way to one that shows something, whatever the bank calls it now.
    #[test]
    fn removing_the_source_on_air_moves_to_another_scene() {
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let Some((cfg, mut e, rx)) = small_engine(vec![small("Bars", "test:smpte"), small("Snow", "test:snow")]) else { return };
        let mut bank = cfg.effective_scenes();
        bank.insert(0, crate::scene::new_scene(None, &bank));
        e.take_scene(&bank[2], TransitionMode::Cut, 0);
        assert!(program_luma(&rx, 800) > 20.0);
        // Snow goes, and another comes in its place.
        let mut now = cfg.clone();
        now.sources[1] = small("Camera 1", "test:gradient");
        now.assign_uids();
        let was = e.switcher.live();
        e.apply_lineup(&now);
        e.update_config(&now).unwrap();
        for s in &mut bank {
            s.remap_sources(&|old| (old == 0).then_some(0));
        }
        let bank = crate::scene::reconcile(&now.sources, &bank, &["New scene".to_string()], &|i| i == 1);
        let next = crate::scene::after_emptied(&was, &e.switcher.live(), &bank).cloned();
        let next = next.expect("the scene on air lost everything");
        assert_eq!(next.name, "Bars", "the first that shows something");
        e.take_scene(&next, TransitionMode::Cut, 0);
        assert!(program_luma(&rx, 600) > 40.0);
        // A scene that lost one of its pictures, or was blank all along, stays.
        let two = bank.iter().find(|s| s.name == "Bars").map(|s| crate::scene::Scene { layers: vec![s.layers[0], crate::scene::Layer::at(1, 0.5, 0.5, 0.5, 0.5)], ..s.clone() }).unwrap();
        assert!(crate::scene::after_emptied(&two, &bank[1], &bank).is_none());
        assert!(crate::scene::after_emptied(&bank[0], &bank[0], &bank).is_none());
        e.shutdown();
    }

    /// A media file that can't be played is named in the Log, once, however
    /// often the playlist comes round to it.
    #[test]
    fn a_media_file_that_cant_be_played_is_in_the_log_once() {
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let mut media = small("Player", "media");
        media.media.files = vec![std::path::PathBuf::from("/nowhere/intro.mp4")];
        let Some((_, mut e, _rx)) = small_engine(vec![media]) else { return };
        std::thread::sleep(Duration::from_millis(5500));
        let said: Vec<String> = e.status.lock_ok().log.iter().filter(|l| l.text.contains("intro.mp4")).map(|l| l.text.clone()).collect();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].starts_with("Player: "), "{said:?}");
        e.shutdown();
    }

    /// A background picture bigger than the graphics card takes is made
    /// smaller, rather than stopping the show from starting.
    #[test]
    fn a_huge_background_picture_doesnt_stop_the_show() {
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let mut cfg = Config::default();
        (cfg.program.width, cfg.program.height, cfg.program.fps) = (320, 180, 15);
        cfg.sources = vec![small("Bars", "test:smpte")];
        // (Where the engine can't start at all, there's nothing to see.)
        match Engine::start(&cfg, Arc::new(|| {})) {
            Ok(mut e) => e.shutdown(),
            Err(err) => return eprintln!("skipping: the engine can't start here ({err:#})"),
        }
        let p = std::env::temp_dir().join(format!("cutaway-huge-{}.png", std::process::id()));
        image::RgbaImage::from_pixel(40_000, 40, image::Rgba([90, 90, 90, 255])).save(&p).unwrap();
        cfg.program.background_image = Some(p.clone());
        let e = Engine::start(&cfg, Arc::new(|| {}));
        let _ = std::fs::remove_file(&p);
        e.map(|mut e| e.shutdown()).expect("the show starts");
    }

    fn tiny() -> Frame {
        Frame { width: 1, height: 1, rgba: vec![0; 4] }
    }

    /// A monitor picture nobody looks at comes once a second; asking for it
    /// (the window, the second screen, the phone, key pictures, the
    /// pre-show check) brings it back to full rate.
    #[test]
    fn frame_slot_follows_readers() {
        let slot = FrameSlot::new();
        let t0 = Instant::now();
        // Never had a picture: make one.
        assert!(slot.wanted_at(t0));
        assert!(!slot.read_at(t0));
        slot.put(tiny());
        let put = Instant::now();
        assert!(!slot.wanted_at(put + Duration::from_millis(500)), "unread: not again within the second");
        assert!(slot.wanted_at(put + Duration::from_millis(1000)), "unread: once a second");
        // Read: every frame, for a while.
        assert!(slot.latest().is_some());
        let read = Instant::now();
        assert!(slot.read_at(read) && slot.wanted_at(read + Duration::from_millis(10)));
        assert!(slot.read_at(read + Duration::from_millis(1400)));
        assert!(!slot.read_at(read + Duration::from_millis(1600)));
        // Asking before any picture exists counts too.
        let empty = FrameSlot::new();
        assert!(empty.latest().is_none());
        assert!(empty.read_recently());
    }

    /// The same picture kept: its age stays fresh (no "no signal"), its
    /// generation doesn't change (nothing to upload).
    #[test]
    fn frame_slot_touch_keeps_it_current() {
        let slot = FrameSlot::new();
        slot.touch();
        assert!(slot.since_last().is_none(), "nothing to keep current yet");
        slot.put(tiny());
        let g = slot.latest().unwrap().0;
        std::thread::sleep(Duration::from_millis(30));
        slot.touch();
        assert!(slot.since_last().unwrap() < Duration::from_millis(25));
        assert_eq!(slot.latest().unwrap().0, g);
    }

    /// One "offline" (numbers audit #29).
    #[test]
    fn one_meaning_of_offline() {
        assert!(is_offline(false, true));
        // Back: online straight away.
        assert!(!is_offline(true, true));
        // Not marked (a paused media player, a camera still starting).
        assert!(!is_offline(false, false));
    }

    /// Sources and inputs added, removed and moved while recording: what's
    /// on air stays on air, the recording carries on, and the files say
    /// what happened.
    #[test]
    fn sources_change_while_recording() {
        use crate::config::{AudioConfig, SourceConfig};
        // (The engine attaches to the guest hub, which the guest tests use.)
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let dir = std::env::temp_dir().join(format!("cutaway-lineup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut cfg = Config::default();
        cfg.program.width = 320;
        cfg.program.height = 180;
        cfg.program.fps = 15;
        cfg.output.folder = dir.clone();
        let src = |name: &str, device: &str| SourceConfig { name: name.into(), device: device.into(), width: 320, height: 180, fps: 15, ..Default::default() };
        cfg.sources = vec![src("Dark", "test:ball"), src("Bars", "test:smpte"), src("Snow", "test:snow")];
        cfg.audio = vec![AudioConfig { name: "Tone".into(), device: "test".into(), ..Default::default() }];
        cfg.assign_uids();
        let mut e = match Engine::start(&cfg, Arc::new(|| {})) {
            Ok(e) => e,
            Err(err) => {
                eprintln!("skipping: the engine can't start here ({err:#})");
                return;
            }
        };
        // The bars on air, watched as the program comes out.
        let (tx, rx) = bounded::<VideoFrame>(64);
        e.video_taps.lock_ok().listeners.push((999, tx));
        let bars = cfg.effective_scenes()[1].clone();
        e.take_scene(&bars, TransitionMode::Cut, 0);
        std::thread::sleep(Duration::from_millis(800));
        let luma = |rx: &crossbeam_channel::Receiver<VideoFrame>| {
            let f = rx.try_iter().last().expect("program frames");
            f.pixels.with_planes(|p| (0..p.y.len()).step_by(97).map(|i| p.y[i] as f64).sum::<f64>() / (p.y.len() / 97) as f64)
        };
        let on_air = luma(&rx);
        assert!(on_air > 40.0, "the bars (not the dark one): {on_air}");
        if let Err(err) = e.start_recording() {
            eprintln!("skipping the recording part: {err:#}");
            return;
        }
        std::thread::sleep(Duration::from_millis(1000));

        // Dark goes, Bars and Snow move up, Flat (and a second tone) join.
        let mut new = cfg.clone();
        new.sources.remove(0);
        new.sources.push(src("Flat", "test:gradient"));
        new.audio.push(AudioConfig { name: "Tone 2".into(), device: "test".into(), ..Default::default() });
        new.assign_uids();
        let notes = e.apply_lineup(&new);
        e.update_config(&new).unwrap();
        assert_eq!(e.sources.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["Bars", "Snow", "Flat"]);
        assert_eq!(e.audio.len(), 2);
        assert!(notes.iter().any(|n| n.starts_with("Dark: removed")), "{notes:?}");
        assert!(notes.iter().any(|n| n == "Flat: its own file starts with its first picture"), "{notes:?}");
        assert!(notes.iter().any(|n| n.starts_with("Tone 2")), "{notes:?}");
        // Still the bars on air, now number 1.
        assert_eq!(e.switcher.live().layers.iter().map(|l| l.source).collect::<Vec<_>>(), vec![0]);
        let _ = rx.try_iter().count();
        std::thread::sleep(Duration::from_millis(600));
        let still = luma(&rx);
        assert!((still - on_air).abs() < 12.0, "the bars, still: {on_air} then {still}");
        // The new source and input come up.
        std::thread::sleep(Duration::from_millis(1200));
        assert!(e.sources[2].input.alive(), "Flat is running");
        assert!(e.status.lock_ok().meters.contains_key("a1"), "Tone 2 is in the mix");

        // The take: every file there was at the start, finished cleanly.
        e.stop_recording();
        e.wait_finalized();
        let report = e.status.lock_ok().last_take.clone().expect("a recording");
        let names: Vec<String> = report.files.iter().map(|f| f.0.file_name().unwrap().to_string_lossy().to_string()).collect();
        for want in ["ISO_01_Dark", "ISO_02_Bars", "ISO_03_Snow", "Program", "Audio_01_Tone"] {
            assert!(names.iter().any(|n| n.starts_with(want)), "{want} in {names:?}");
        }
        assert!(!names.iter().any(|n| n.contains("Tone_2")), "a new input waits for the next recording: {names:?}");
        // Flat, which joined, has its own file from when it joined (numbered after the others).
        let flat_file = names.iter().find(|n| n.starts_with("ISO_04_Flat (from 00-00-0")).unwrap_or_else(|| panic!("Flat's file in {names:?}")).clone();
        assert!(report.problems.iter().all(|p| !p.contains("crashed")), "{:?}", report.problems);
        // Dark's file ends where it left; the others run to the end.
        let seconds = |want: &str| {
            let path = &report.files.iter().find(|f| f.0.file_name().unwrap().to_string_lossy().starts_with(want)).unwrap().0;
            // (Every track: the sound stops with the picture.)
            crate::media::demux::Mp4Reader::open(path).unwrap().duration() as f64 / 1e9
        };
        let (dark, bars) = (seconds("ISO_01_Dark"), seconds("ISO_02_Bars"));
        assert!(dark > 0.6 && dark < bars - 1.5, "Dark {dark:.2} s, Bars {bars:.2} s");
        let flat = seconds(&flat_file);
        assert!(flat > 1.0 && flat < bars - 0.5, "Flat {flat:.2} s, Bars {bars:.2} s");
        e.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The main drive goes during a recording: it carries on, on the backup
    /// drive, with every second in its files, and that copy is the recording
    /// from then on. Then Record, pressed while that's being saved, waits.
    #[test]
    fn a_recording_carries_on_when_its_main_drive_goes() {
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        use crate::config::AudioConfig;
        let root = std::env::temp_dir().join(format!("cutaway-failover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut cfg = Config::default();
        (cfg.output.folder, cfg.output.backup_folder) = (root.join("main"), Some(root.join("backup")));
        cfg.podcast.enabled = false;
        cfg.sources = vec![crate::config::SourceConfig { name: "Bars".into(), device: "test:smpte".into(), width: 320, height: 180, fps: 15, ..Default::default() }];
        cfg.audio = vec![AudioConfig { name: "Tone".into(), device: "test".into(), ..Default::default() }];
        cfg.assign_uids();
        let mut e = match Engine::start(&cfg, Arc::new(|| {})) {
            Ok(e) => e,
            Err(err) => {
                eprintln!("skipping: the engine can't start here ({err:#})");
                return;
            }
        };
        let main = match e.start_recording() {
            Ok(f) => f,
            Err(err) => {
                eprintln!("skipping: {err:#}");
                return;
            }
        };
        let backup = root.join("backup").join(main.file_name().unwrap());
        std::thread::sleep(Duration::from_millis(3000));
        crate::media::mirror::bad_drive::pull(&main);
        let t0 = Instant::now();
        let folder = |e: &Engine| match &e.status.lock_ok().rec {
            RecState::Recording { folder, .. } => folder.clone(),
            other => panic!("still recording: {other:?}"),
        };
        while folder(&e) != backup {
            assert!(t0.elapsed() < Duration::from_secs(30), "it never moved");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(3000));
        {
            let st = e.status.lock_ok();
            assert!(st.rec_failed.is_none(), "{:?}", st.rec_failed);
            let said: Vec<_> = st.alerts.iter().filter(|a| a.contains("carries on to the backup drive")).collect();
            assert_eq!(said.len(), 1, "said once: {:?}", st.alerts);
        }
        e.stop_recording();
        // Pressed at once: it waits for the saving, once.
        let waits = e.record_when_saved().unwrap();
        assert!(waits && e.status.lock_ok().rec_next && !e.is_recording());
        e.wait_finalized();
        assert!(e.record_now_saved() && !e.record_now_saved(), "time to start, said once");

        let report = e.status.lock_ok().last_take.clone().expect("a recording");
        assert_eq!(report.folder, backup, "{:?}", report.problems);
        assert_eq!(e.status.lock_ok().saved_takes.iter().map(|t| t.folder.clone()).collect::<Vec<_>>(), vec![backup.clone()], "the upload gets this copy, once");
        assert!(report.problems[0].contains("Everything that was recorded is on the backup drive"), "{:?}", report.problems);
        let seconds = |p: &std::path::Path| match p.extension().and_then(|e| e.to_str()) {
            Some("wav") => crate::media::wav::WavReader::open(p).map(|r| r.frames as f64 / r.rate as f64).unwrap_or(0.0),
            _ => crate::media::mp4::duration_secs(p).unwrap_or(0.0),
        };
        let length = report.duration.as_secs_f64();
        assert!(length > 5.5 && report.files.len() >= 3, "{length} {:?}", report.files);
        for (p, size) in &report.files {
            assert!(p.starts_with(&backup) && *size > 0, "{}", p.display());
            assert!((seconds(p) - length).abs() < 0.5, "{} is {:.2} s of {length:.2}", p.display(), seconds(p));
            // The main drive's copy plays too, up to when it went.
            let left = main.join(p.strip_prefix(&backup).unwrap());
            assert!((1.0..length - 2.0).contains(&seconds(&left)), "{} is {:.2} s", left.display(), seconds(&left));
        }
        assert!(crate::recovery::folders(&cfg).iter().all(|f| crate::recovery::find_unfinished(f, crate::recovery::Care::Holding).is_empty()));
        e.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A mic put in the middle is put back (Undo) during a recording: the
    /// input isn't opened again, its own WAV has every second and is as it was
    /// captured, and only what's heard changes.
    #[test]
    fn a_mic_put_in_the_middle_can_be_put_back_while_recording() {
        use crate::config::AudioConfig;
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let root = std::env::temp_dir().join(format!("cutaway-sides-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut cfg = Config::default();
        (cfg.program.width, cfg.program.height, cfg.program.fps) = (320, 180, 15);
        cfg.output.folder = root.clone();
        cfg.output.mix_wav = true;
        cfg.podcast.enabled = false;
        cfg.sources = vec![crate::config::SourceConfig { name: "Bars".into(), device: "test:smpte".into(), width: 320, height: 180, fps: 15, ..Default::default() }];
        // (One mic in a two-input interface.)
        cfg.audio = vec![AudioConfig { name: "Host".into(), device: "test:left".into(), ..Default::default() }];
        cfg.assign_uids();
        let mut e = match Engine::start(&cfg, Arc::new(|| {})) {
            Ok(e) => e,
            Err(err) => {
                eprintln!("skipping: the engine can't start here ({err:#})");
                return;
            }
        };
        let before = cfg.clone();
        e.set_sides(0, 1, 1);
        (cfg.audio[0].program_left, cfg.audio[0].program_right) = (1, 1);
        if let Err(err) = e.start_recording() {
            eprintln!("skipping: {err:#}");
            return;
        }
        let input = e.audio[0].shared.clone();
        std::thread::sleep(Duration::from_millis(2500));
        // What Undo does with it.
        for (i, left, right) in cfg.sides_changed(&before) {
            e.set_sides(i, left, right);
            (cfg.audio[i].program_left, cfg.audio[i].program_right) = (left, right);
        }
        assert!(!cfg.lineup_changed(&before), "nothing left that would open an input again");
        e.update_config(&before).unwrap();
        std::thread::sleep(Duration::from_millis(2500));
        assert!(Arc::ptr_eq(&input, &e.audio[0].shared) && e.audio[0].uid == before.audio[0].uid, "the same input, still open");
        e.stop_recording();
        e.wait_finalized();
        let report = e.status.lock_ok().last_take.clone().expect("a recording");
        let length = report.duration.as_secs_f64();
        let read = |name: &str| {
            let path = &report.files.iter().find(|f| f.0.file_name().unwrap().to_string_lossy().starts_with(name)).unwrap_or_else(|| panic!("{name} in {:?}", report.files)).0;
            let mut r = crate::media::wav::WavReader::open(path).unwrap();
            let n = r.frames as usize;
            (r.read(n).unwrap(), n as f64 / r.rate as f64)
        };
        // The loudest on each side in half a second near the start or the end.
        let loudest = |samples: &[f32], end: bool| {
            let half = 48_000;
            let at = if end { samples.len() - 2 * half } else { half };
            let side = |c: usize| samples[at..at + half].iter().skip(c).step_by(2).fold(0f32, |a, s| a.max(s.abs()));
            (side(0), side(1))
        };
        let (own, secs) = read("Audio_01_Host");
        assert!((secs - length).abs() < 0.3, "its WAV is {secs:.2} s of {length:.2}");
        for end in [false, true] {
            let (l, r) = loudest(&own, end);
            assert!(l > 0.01 && r == 0.0, "its WAV is as captured: {l} {r}");
        }
        let (mix, _) = read("Mix");
        let (l, r) = loudest(&mix, false);
        assert!(l > 0.01 && (l - r).abs() < 1e-3, "in the middle to begin with: {l} {r}");
        let (l, r) = loudest(&mix, true);
        assert!(l > 0.01 && r < 1e-4, "and put back: {l} {r}");
        e.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A real recording whose Program encoder fails part way, with a camera
    /// that has nothing to show until 2.5 s in: the Program is in two files
    /// that together have every second (so does the backup), the camera's
    /// file starts with its first picture, and the notes and timelines have
    /// all of them.
    #[test]
    fn a_recording_carries_on_when_an_encoder_fails() {
        use crate::config::{AudioConfig, SourceConfig};
        use encode::bad_encoder::{self, Bad};
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let root = std::env::temp_dir().join(format!("cutaway-encoder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut cfg = Config::default();
        (cfg.program.width, cfg.program.height, cfg.program.fps) = (320, 180, 15);
        (cfg.output.folder, cfg.output.backup_folder) = (root.join("main"), Some(root.join("backup")));
        cfg.output.program_bitrate_kbps = 921;
        cfg.output.export_timelines = true;
        cfg.podcast.enabled = false;
        let src = |name: &str, device: &str| SourceConfig { name: name.into(), device: device.into(), width: 320, height: 180, fps: 15, ..Default::default() };
        // (Late's device isn't there: the test shows its pictures.)
        cfg.sources = vec![src("Bars", "test:smpte"), src("Late", "no such camera")];
        cfg.audio = vec![AudioConfig { name: "Tone".into(), device: "test".into(), ..Default::default() }];
        cfg.assign_uids();
        let mut e = match Engine::start(&cfg, Arc::new(|| {})) {
            Ok(e) => e,
            Err(err) => {
                eprintln!("skipping: the engine can't start here ({err:#})");
                return;
            }
        };
        bad_encoder::set(921, Bad { fails_after: vec![40], takes_with_it: 2, ..Default::default() });
        let main = match e.start_recording() {
            Ok(f) => f,
            Err(err) => {
                eprintln!("skipping: {err:#}");
                return;
            }
        };
        std::thread::sleep(Duration::from_millis(2500));
        for k in 0..30u8 {
            e.sources[1].slot.push(VideoFrame::new_nv12(320, 180, clock::now(), vec![16 + k; 320 * 180], vec![128; 320 * 90], k as u64));
            std::thread::sleep(Duration::from_millis(66));
        }
        let t0 = Instant::now();
        while bad_encoder::started(921) < 2 {
            assert!(t0.elapsed() < Duration::from_secs(30), "it never started again");
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(1500));
        e.stop_recording();
        e.wait_finalized();
        let (report, alerts) = {
            let st = e.status.lock_ok();
            (st.last_take.clone().expect("a recording"), st.alerts.clone())
        };
        assert_eq!(alerts.iter().filter(|a| a.contains("carried on by itself in a new file")).count(), 1, "{alerts:?}");
        let name = |p: &std::path::Path| p.file_name().unwrap().to_string_lossy().to_string();
        let find = |stem: &str| report.files.iter().map(|f| f.0.clone()).filter(|p| name(p).starts_with(stem)).collect::<Vec<_>>();
        let secs = |p: &std::path::Path| crate::media::mp4::duration_secs(p).unwrap();
        let program = find("Program");
        assert_eq!(program.len(), 2, "{:?}", report.files);
        let length = report.duration.as_secs_f64();
        let both: f64 = program.iter().map(|p| secs(p)).sum();
        assert!((both - length).abs() < 0.4, "{both:.2} s of {length:.2}");
        // Up to the last picture that came out before it failed (how many
        // were still inside depends on this computer's encoder), and the next
        // file is right there on the timeline.
        let first = secs(&main.join("Program.mp4"));
        assert!((1.0..38.0 / 15.0 + 0.1).contains(&first), "{first:.2} s");
        let premiere = std::fs::read_to_string(main.join(format!("{} (Premiere).xml", name(&main)))).unwrap();
        let laid: Vec<(String, i64)> = sessions::premiere_take(&premiere).unwrap().edit.angles.into_iter().filter(|a| a.name == "Program").map(|a| (a.file, a.at)).collect();
        assert!(laid.len() == 2 && laid[0] == ("Program.mp4".to_string(), 0) && laid[1].1 == (first * 15.0).round() as i64, "{laid:?} for {first:.2} s");
        // The camera's file starts when it did, and so does its sound.
        let late = find("ISO_02_Late");
        assert!(late.len() == 1 && name(&late[0]).starts_with("ISO_02_Late (from 00-00-0"), "{late:?}");
        assert!((1.5..length - 2.0).contains(&secs(&late[0])), "{:.2} s of {length:.2}", secs(&late[0]));
        for (p, _) in &report.files {
            let copy = root.join("backup").join(p.strip_prefix(root.join("main")).unwrap());
            assert_eq!(std::fs::metadata(p).unwrap().len(), std::fs::metadata(&copy).unwrap().len(), "{}", copy.display());
        }
        // What goes with it: the notes, and each file in the timelines.
        assert!(report.problems.iter().any(|p| p.starts_with(&format!("Program: making its video stopped 00:00:0{} into the recording", first as u32))), "{:?}", report.problems);
        let note = std::fs::read_to_string(main.join("Take.txt")).unwrap();
        let x = std::fs::read_to_string(main.join(format!("{}.fcpxml", name(&main)))).unwrap();
        for p in program.iter().chain(&late) {
            assert!(note.contains(&format!("  {}  (", name(p))), "{note}");
            assert!(x.contains(&name(p).replace(' ', "%20").replace('(', "%28").replace(')', "%29")), "{} in {x}", name(p));
        }
        let place = |n: &str| note.find(&format!("  {n}  (")).unwrap();
        assert!(place(&name(&program[1])) < place("ISO_01_Bars.mp4"), "the program's files first: {note}");
        e.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A camera restarted during a recording takes a few seconds to come
    /// back: its next file starts at once and holds its last picture until
    /// then, as the program does, so the edit has no hole. One that never had
    /// a picture still starts its file with its first.
    #[test]
    fn a_camera_restarted_during_a_recording_leaves_no_hole() {
        use crate::config::SourceConfig;
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let root = std::env::temp_dir().join(format!("cutaway-restarted-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut cfg = Config::default();
        (cfg.program.width, cfg.program.height, cfg.program.fps) = (320, 180, 15);
        cfg.output.folder = root.clone();
        cfg.output.export_timelines = true;
        cfg.podcast.enabled = false;
        // (The last two have no device here: the test shows their pictures.)
        let src = |name: &str, device: &str| SourceConfig { name: name.into(), device: device.into(), width: 320, height: 180, fps: 15, ..Default::default() };
        cfg.sources = vec![src("Bars", "test:smpte"), src("Cam", "no such camera"), src("Late", "no such camera either")];
        cfg.assign_uids();
        let mut e = match Engine::start(&cfg, Arc::new(|| {})) {
            Ok(e) => e,
            Err(err) => {
                eprintln!("skipping: the engine can't start here ({err:#})");
                return;
            }
        };
        let show = |e: &Engine, i: usize, size: (u32, u32), n: usize| {
            for k in 0..n {
                let (w, h) = size;
                e.sources[i].slot.push(VideoFrame::new_nv12(w, h, clock::now(), vec![60; (w * h) as usize], vec![128; (w * h / 2) as usize], k as u64));
                std::thread::sleep(Duration::from_millis(66));
            }
        };
        show(&e, 1, (320, 180), 2);
        let main = match e.start_recording() {
            Ok(f) => f,
            Err(err) => {
                eprintln!("skipping: {err:#}");
                return;
            }
        };
        show(&e, 1, (320, 180), 20);
        // Both start again, at another size.
        let mut new = cfg.clone();
        for s in &mut new.sources[1..] {
            (s.width, s.height) = (640, 360);
        }
        let notes = e.apply_lineup(&new);
        e.update_config(&new).unwrap();
        std::thread::sleep(Duration::from_millis(2500));
        show(&e, 1, (640, 360), 10);
        show(&e, 2, (640, 360), 20);
        e.stop_recording();
        e.wait_finalized();
        let report = e.status.lock_ok().last_take.clone().expect("a recording");
        let name = |p: &std::path::Path| p.file_name().unwrap().to_string_lossy().to_string();
        let premiere = std::fs::read_to_string(main.join(format!("{} (Premiere).xml", name(&main)))).unwrap();
        let x = sessions::premiere_take(&premiere).unwrap().edit;
        let files = |n: &str| -> Vec<(String, i64, i64)> { x.angles.iter().filter(|a| a.name == n).map(|a| (a.file.clone(), a.at, a.at + a.frames)).collect() };
        let cam = files("Cam");
        assert_eq!(cam.len(), 2, "{cam:?}");
        assert!((0..=3).contains(&(cam[1].1 - cam[0].2)), "the second starts where the first ends: {cam:?}");
        assert!((x.frames - cam[1].2).abs() <= 1, "and goes to the end: {cam:?} of {}", x.frames);
        let late = files("Late");
        assert!(late.len() == 1 && late[0].1 > cam[1].1 + 30, "with its first picture: {late:?}, {cam:?}");
        for (f, from, to) in cam.iter().chain(&late) {
            let long = crate::media::mp4::duration_secs(&main.join(f)).unwrap() * 15.0;
            assert!((long - (to - from) as f64).abs() < 1.5, "{f} has {long:.1} of {from} to {to}");
        }
        // What's said as it happens names the file only when that's known.
        assert!(notes.iter().any(|n| n.starts_with("Cam: ") && n.contains(&cam[1].0)), "{notes:?}");
        assert!(notes.iter().any(|n| n.starts_with("Late: ") && n.contains("first picture")) && !notes.iter().any(|n| n.contains("ISO_03")), "{notes:?}");
        assert!(report.problems.iter().all(|p| !p.contains("no video arrived, so no file was written: ISO_02")), "{:?}", report.problems);
        e.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A real recording that loses its main drive and then its Program
    /// encoder: both of the Program's files are whole on the backup drive,
    /// and so is everything made from them.
    #[test]
    fn a_recording_carries_on_when_its_main_drive_and_then_an_encoder_fail() {
        use crate::config::{AudioConfig, SourceConfig};
        use encode::bad_encoder::{self, Bad};
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let root = std::env::temp_dir().join(format!("cutaway-drive-encoder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut cfg = Config::default();
        (cfg.program.width, cfg.program.height, cfg.program.fps) = (320, 180, 15);
        (cfg.output.folder, cfg.output.backup_folder) = (root.join("main"), Some(root.join("backup")));
        cfg.output.program_bitrate_kbps = 927;
        cfg.output.export_timelines = true;
        cfg.podcast.enabled = false;
        cfg.sources = vec![SourceConfig { name: "Bars".into(), device: "test:smpte".into(), width: 320, height: 180, fps: 15, ..Default::default() }];
        cfg.audio = vec![AudioConfig { name: "Tone".into(), device: "test".into(), ..Default::default() }];
        cfg.assign_uids();
        let mut e = match Engine::start(&cfg, Arc::new(|| {})) {
            Ok(e) => e,
            Err(err) => {
                eprintln!("skipping: the engine can't start here ({err:#})");
                return;
            }
        };
        bad_encoder::set(927, Bad { takes_with_it: 2, ..Default::default() });
        let main = match e.start_recording() {
            Ok(f) => f,
            Err(err) => {
                eprintln!("skipping: {err:#}");
                return;
            }
        };
        let backup = root.join("backup").join(main.file_name().unwrap());
        let t0 = Instant::now();
        let until = |what: &str, f: &dyn Fn() -> bool| {
            while !f() {
                assert!(t0.elapsed() < Duration::from_secs(90), "{what}: never");
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        until("something is on the main drive", &|| std::fs::metadata(main.join("Program.mp4")).is_ok_and(|m| m.len() > 5000));
        crate::media::mirror::bad_drive::pull(&main);
        until("it moved", &|| matches!(&e.status.lock_ok().rec, RecState::Recording { folder, .. } if *folder == backup));
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(bad_encoder::started(927), 1);
        bad_encoder::fail_now(927);
        until("the encoder started again", &|| bad_encoder::started(927) == 2);
        std::thread::sleep(Duration::from_millis(1500));
        e.stop_recording();
        e.wait_finalized();
        let report = e.status.lock_ok().last_take.clone().expect("a recording");
        assert_eq!(report.folder, backup, "{:?}", report.problems);
        assert!(report.problems[0].contains("Everything that was recorded is on the backup drive"), "{:?}", report.problems);
        let name = |p: &std::path::Path| p.file_name().unwrap().to_string_lossy().to_string();
        let program: Vec<PathBuf> = report.files.iter().map(|f| f.0.clone()).filter(|p| name(p).starts_with("Program")).collect();
        assert!(program.len() == 2 && report.files.iter().all(|f| f.0.starts_with(&backup) && f.1 > 0), "{:?}", report.files);
        let both: f64 = program.iter().map(|p| crate::media::mp4::duration_secs(p).unwrap()).sum();
        assert!((both - report.duration.as_secs_f64()).abs() < 0.4, "{both:.2} s of {:?}", report.duration);
        let note = std::fs::read_to_string(backup.join("Take.txt")).unwrap();
        let x = std::fs::read_to_string(backup.join(format!("{}.fcpxml", name(&backup)))).unwrap();
        for p in &program {
            assert!(note.contains(&format!("  {}  (", name(p))), "{note}");
            assert!(x.contains(&name(p).replace(' ', "%20").replace('(', "%28").replace(')', "%29")), "{} in {x}", name(p));
        }
        assert!(crate::recovery::folders(&cfg).iter().all(|f| crate::recovery::find_unfinished(f, crate::recovery::Care::Holding).is_empty()));
        e.shutdown();
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A camera that's only renamed (between recordings) keeps running, and
    /// so does a close-up cut from it: the same pictures carry on, under the
    /// new name everywhere. During a recording it starts again, as before.
    #[test]
    fn a_renamed_camera_keeps_running() {
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let dir = std::env::temp_dir().join(format!("cutaway-rename-{}", std::process::id()));
        let mut cfg = Config::default();
        cfg.output.folder = dir.clone();
        let src = |name: &str, device: &str| crate::config::SourceConfig { name: name.into(), device: device.into(), width: 320, height: 180, fps: 15, ..Default::default() };
        cfg.sources = vec![src("Wide", "test:smpte"), src("Wide left", "vptz:Wide"), src("Other", "test:snow")];
        cfg.assign_uids();
        let mut e = match Engine::start(&cfg, Arc::new(|| {})) {
            Ok(e) => e,
            Err(err) => {
                eprintln!("skipping: the engine can't start here ({err:#})");
                return;
            }
        };
        std::thread::sleep(Duration::from_millis(800));
        assert!(e.sources[0].input.alive() && e.sources[1].input.alive(), "both running");
        let before: Vec<(Arc<SourceSlot>, Arc<inputs::VideoInput>)> = e.sources.iter().map(|s| (s.slot.clone(), s.input.clone())).collect();
        // Known by name: offline, say.
        e.status.lock_ok().offline.insert("Wide".into());

        let mut new = cfg.clone();
        new.rename_source(0, "Stage").unwrap();
        assert!(cfg.lineup_changed(&new), "a rename still goes through the line-up");
        let notes = e.apply_lineup(&new);
        e.update_config(&new).unwrap();
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(e.sources.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["Stage", "Wide left", "Other"]);
        for (i, (slot, input)) in before.iter().enumerate() {
            assert!(Arc::ptr_eq(slot, &e.sources[i].slot) && Arc::ptr_eq(input, &e.sources[i].input), "source {i} carries on");
        }
        assert_eq!(e.sources[0].input.name(), "Stage");
        assert_eq!(e.config().sources[1].device, "vptz:Stage");
        {
            let st = e.status.lock_ok();
            assert!(st.offline.contains("Stage") && !st.offline.contains("Wide"), "{:?}", st.offline);
        }
        e.status.lock_ok().offline.clear();
        // Both still deliver pictures, and the close-up can still reopen
        // (it finds its wide source as it knew it).
        let frames = (e.sources[0].slot.frames(), e.sources[1].slot.frames());
        std::thread::sleep(Duration::from_millis(600));
        assert!(e.sources[0].slot.frames() > frames.0 && e.sources[1].slot.frames() > frames.1, "pictures keep coming");
        e.sources[1].input.open(&[]).expect("the close-up reopens");

        // A change that does reopen it (another picture) still does, with
        // the close-up following.
        let mut other = new.clone();
        other.sources[0].device = "test:ball".into();
        e.apply_lineup(&other);
        e.update_config(&other).unwrap();
        assert!(!Arc::ptr_eq(&before[0].1, &e.sources[0].input) && !Arc::ptr_eq(&before[1].1, &e.sources[1].input), "reopened");
        assert!(Arc::ptr_eq(&before[2].1, &e.sources[2].input), "the third is untouched");

        // During a recording a rename starts the camera again, as it always has.
        if let Err(err) = e.start_recording() {
            eprintln!("skipping the recording part: {err:#}");
            e.shutdown();
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
        let third = e.sources[2].input.clone();
        let mut again = other.clone();
        again.rename_source(2, "Else").unwrap();
        let notes = e.apply_lineup(&again);
        e.update_config(&again).unwrap();
        assert!(!Arc::ptr_eq(&third, &e.sources[2].input), "restarted while recording");
        assert!(notes.iter().any(|n| n.starts_with("Other: changed")), "{notes:?}");
        e.stop_recording();
        e.wait_finalized();
        e.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A close-up saved as a crop gets no encoder or file of its own: the
    /// take's timelines frame it from the wide camera's file, and replays
    /// from it still work. One saved as its own file still gets one.
    #[test]
    fn close_ups_saved_as_crops() {
        use crate::config::{PtzConfig, PtzPreset, SourceConfig};
        use crate::control::{ReplayAngle, Target};
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let dir = std::env::temp_dir().join(format!("cutaway-crops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut cfg = Config::default();
        (cfg.program.width, cfg.program.height, cfg.program.fps) = (320, 180, 15);
        cfg.output.folder = dir.clone();
        cfg.output.resolve_project = true;
        let at = |x: f32| PtzConfig { presets: vec![PtzPreset { name: "p".into(), x, y: 0.5, zoom: 2.0, number: 0 }], ..Default::default() };
        let wide = SourceConfig { name: "Wide".into(), device: "test:smpte".into(), width: 640, height: 360, fps: 15, ..Default::default() };
        let close = |name: &str, x: f32, crop: bool| SourceConfig { name: name.into(), device: "vptz:Wide".into(), width: 320, height: 180, fps: 15, ptz: at(x), save_as_crop: crop, ..Default::default() };
        cfg.sources = vec![wide, close("Wide left", 0.25, true), close("Wide right", 0.75, false)];
        cfg.assign_uids();
        let mut e = match Engine::start(&cfg, Arc::new(|| {})) {
            Ok(e) => e,
            Err(err) => {
                eprintln!("skipping: the engine can't start here ({err:#})");
                return;
            }
        };
        assert_eq!((e.sources[1].record, e.sources[1].crop_of), (false, Some(e.sources[0].uid)));
        assert_eq!((e.sources[2].record, e.sources[2].crop_of), (true, None));
        assert!(e.describe_setup().contains("Wide left - ") && e.describe_setup().contains("[saved as a crop of Wide]"));
        let left = cfg.effective_scenes().into_iter().find(|s| s.name == "Wide left").expect("a scene of the close-up");
        if let Err(err) = e.start_recording() {
            eprintln!("skipping: {err:#}");
            return;
        }
        std::thread::sleep(Duration::from_millis(1200));
        e.take_scene(&left, TransitionMode::Cut, 0);
        std::thread::sleep(Duration::from_millis(2000));
        // Two encoders for the cameras: the wide one and the right close-up.
        {
            let take = e.take.lock_ok();
            let take = take.as_ref().unwrap();
            assert_eq!(take.iso_slots.iter().map(|s| s.0.as_str()).collect::<Vec<_>>(), vec!["Wide", "Wide right"]);
            assert_eq!(take.crops.len(), 1);
        }
        // Its replay: its shot, cut from the wide camera's recording.
        e.start_replay(Some(1.0), false, &ReplayAngle::Source(Target::Name("Wide left".into()))).expect("a replay of the crop");
        e.replay.stop();
        e.stop_recording();
        e.wait_finalized();
        let report = e.status.lock_ok().last_take.clone().expect("a recording");
        let names: Vec<String> = report.files.iter().map(|f| f.0.file_name().unwrap().to_string_lossy().to_string()).collect();
        assert!(names.iter().any(|n| n.starts_with("ISO_01_Wide.")) && names.iter().any(|n| n.starts_with("ISO_02_Wide_right")), "{names:?}");
        assert!(!names.iter().any(|n| n.contains("left")), "no file of its own: {names:?}");
        let take = report.folder.file_name().unwrap().to_string_lossy().to_string();
        let x = std::fs::read_to_string(report.folder.join(format!("{take}.fcpxml"))).expect("the timeline");
        // 320x180 from a 640x360 wide, on a 320x180 timeline: twice the fit, moved right.
        let angle = &x[x.find("<mc-angle name=\"Wide left\"").expect("its angle")..];
        assert!(angle[..angle.find("</mc-angle>").unwrap()].contains("<adjust-transform position=\"88.8889 0\" scale=\"2 2\""), "{x}");
        let lua = std::fs::read_to_string(report.folder.join(format!("{take} (Resolve).lua"))).expect("the Resolve take file");
        assert!(lua.contains("zoom = 2, pan = 160, tilt = 0"), "{lua}");
        assert!(!lua.split("cameras = {").nth(1).unwrap().split('}').next().unwrap().contains("left"));
        e.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A close-up saved as a crop, renamed during the recording: it's in the
    /// edit from then on, under its new name, and its moves are still noted.
    #[test]
    fn a_crop_changed_while_recording_stays_in_the_edit() {
        use crate::config::SourceConfig;
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let dir = std::env::temp_dir().join(format!("cutaway-crop-renamed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut cfg = Config::default();
        (cfg.program.width, cfg.program.height, cfg.program.fps) = (320, 180, 15);
        cfg.output.folder = dir.clone();
        let src = |name: &str, device: &str, size: (u32, u32)| SourceConfig { name: name.into(), device: device.into(), width: size.0, height: size.1, fps: 15, save_as_crop: true, ..Default::default() };
        cfg.sources = vec![src("Wide", "test:smpte", (640, 360)), src("Close", "vptz:Wide", (320, 180))];
        cfg.assign_uids();
        let mut e = match Engine::start(&cfg, Arc::new(|| {})) {
            Ok(e) => e,
            Err(err) => {
                eprintln!("skipping: the engine can't start here ({err:#})");
                return;
            }
        };
        if let Err(err) = e.start_recording() {
            eprintln!("skipping: {err:#}");
            return;
        }
        let uid = e.sources[1].uid as usize;
        let crops = |e: &Engine| e.take.lock_ok().as_ref().unwrap().files.export().into_iter().filter(|f| f.source == Some(uid)).collect::<Vec<_>>();
        assert_eq!(crops(&e).len(), 1);
        std::thread::sleep(Duration::from_millis(1200));
        let mut new = cfg.clone();
        new.rename_source(1, "Anna").unwrap();
        e.apply_lineup(&new);
        e.update_config(&new).unwrap();
        let x = crops(&e);
        assert_eq!(x.iter().map(|f| (f.name.as_str(), f.length.is_some())).collect::<Vec<_>>(), [("Close", true), ("Anna", false)], "{x:?}");
        assert!(x[1].path == x[0].path && x[1].start >= x[0].length.unwrap(), "{x:?}");
        std::thread::sleep(Duration::from_millis(1200));
        e.stop_recording();
        e.wait_finalized();
        let report = e.status.lock_ok().last_take.clone().expect("a recording");
        let take = report.folder.file_name().unwrap().to_string_lossy().to_string();
        let x = std::fs::read_to_string(report.folder.join(format!("{take}.fcpxml"))).expect("the timeline");
        assert!(x.contains("name=\"Anna\""), "{x}");
        e.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A replay from one camera shows that camera (not the program), and
    /// every angle at once shows them side by side.
    #[test]
    fn replays_from_any_camera() {
        use crate::config::SourceConfig;
        use crate::control::{ReplayAngle, Target};
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let dir = std::env::temp_dir().join(format!("cutaway-angles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut cfg = Config::default();
        (cfg.program.width, cfg.program.height, cfg.program.fps) = (320, 180, 15);
        cfg.output.folder = dir.clone();
        let src = |name: &str, device: &str| SourceConfig { name: name.into(), device: device.into(), width: 320, height: 180, fps: 15, ..Default::default() };
        cfg.sources = vec![src("Dark", "test:ball"), src("Bars", "test:smpte")];
        cfg.assign_uids();
        let mut e = match Engine::start(&cfg, Arc::new(|| {})) {
            Ok(e) => e,
            Err(err) => {
                eprintln!("skipping: the engine can't start here ({err:#})");
                return;
            }
        };
        let dark = cfg.effective_scenes()[0].clone();
        e.take_scene(&dark, TransitionMode::Cut, 0);
        assert!(e.start_replay(None, false, &ReplayAngle::Program).is_err(), "nothing recorded yet");
        if let Err(err) = e.start_recording() {
            eprintln!("skipping: {err:#}");
            return;
        }
        std::thread::sleep(Duration::from_millis(3500));
        let mean = |f: &VideoFrame| f.pixels.with_planes(|p| (0..p.y.len()).step_by(37).map(|i| p.y[i] as f64).sum::<f64>() / (p.y.len() / 37) as f64);
        let watch = |e: &Engine| {
            let mut seen = Vec::new();
            for _ in 0..60 {
                std::thread::sleep(Duration::from_millis(20));
                if let Some(f) = e.replay.frame() {
                    seen.push(f.frame);
                }
            }
            seen.last().cloned().expect("replay pictures")
        };
        // The program (the dark one) and the bars, from the bars' own file.
        e.start_replay(Some(2.0), false, &ReplayAngle::Program).unwrap();
        let program = mean(&watch(&e));
        e.replay.stop();
        std::thread::sleep(Duration::from_millis(500));
        e.start_replay(Some(2.0), false, &ReplayAngle::Source(Target::Name("bars".into()))).unwrap();
        let bars = watch(&e);
        assert!(mean(&bars) > program + 20.0, "the bars, not the program: {} vs {program}", mean(&bars));
        e.replay.stop();
        std::thread::sleep(Duration::from_millis(500));
        // By number too, and every angle at once.
        assert!(e.start_replay(Some(2.0), false, &ReplayAngle::Source(Target::Index(1))).is_ok());
        e.replay.stop();
        std::thread::sleep(Duration::from_millis(500));
        e.start_replay(Some(2.0), false, &ReplayAngle::Quad).unwrap();
        let quad = watch(&e);
        assert_eq!((quad.width, quad.height), (320, 180));
        let at = |x: usize, y: usize| quad.pixels.with_planes(|p| p.y[p.y_stride * y + x]);
        assert!(at(80, 135) <= 17, "two angles: the bottom row is empty");
        assert!(e.start_replay(None, false, &ReplayAngle::Source(Target::Name("Nobody".into()))).is_err());
        e.stop_recording();
        e.wait_finalized();
        e.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn draws_only_what_it_needs() {
        use crate::scene::PadState;
        let on = PadState { alpha: 1.0, ..PadState::HIDDEN };
        let off = PadState::HIDDEN;
        let which = |d: Vec<bool>| d.iter().enumerate().filter(|(_, &x)| x).map(|(i, _)| i).collect::<Vec<_>>();
        // Source 1 on air; nothing else this frame.
        let one = switcher::Layout::One(vec![off, on, off, off]);
        assert_eq!(which(sources_drawn(4, &one, None, &[], &[])), vec![1]);
        // Mid-transition from 0 to 2, 3 in preview, tiles for all, 1 in the vertical version.
        let two = switcher::Layout::Two { from: vec![on, off, off, off], to: vec![off, off, on, off], mode: crate::config::TransitionMode::Wipe, t: 0.5, direction: [1.0, 0.0], dip: [0.0; 3] };
        assert_eq!(which(sources_drawn(4, &two, Some(&[off, off, off, on]), &[], &[])), vec![0, 2, 3]);
        assert_eq!(which(sources_drawn(4, &two, None, &[0, 1, 2, 3], &[])), vec![0, 1, 2, 3]);
        assert_eq!(which(sources_drawn(4, &one, None, &[], &[3])), vec![1, 3]);
        // Indices past the end are ignored.
        assert_eq!(which(sources_drawn(2, &one, None, &[7], &[9])), vec![1]);
    }

    #[test]
    fn grid() {
        assert_eq!(grid_time(3, 30), 100_000_000);
        assert_eq!(grid_index(100_000_000, 30), 3);
        assert_eq!(grid_index(100_000_001, 30), 4);
        let k = grid_index(1_234_567_890_123, 60);
        assert!(grid_time(k, 60) >= 1_234_567_890_123 && grid_time(k - 1, 60) < 1_234_567_890_123);
    }

    /// An input's lip sync delay doesn't hold up the rest: headphones and
    /// guests hear the mix as soon as without one.
    #[test]
    fn an_audio_delay_doesnt_make_the_mix_late() {
        let _turn = guests::test_turn();
        let _gpu = compositor::test_gpu_turn();
        let mut cfg = Config::default();
        (cfg.program.width, cfg.program.height, cfg.program.fps) = (320, 180, 15);
        cfg.output.folder = std::env::temp_dir().join(format!("cutaway-late-{}", std::process::id()));
        cfg.sources = vec![crate::config::SourceConfig { name: "Bars".into(), device: "test:smpte".into(), width: 320, height: 180, fps: 15, ..Default::default() }];
        let tone = |name: &str, delay_ms| crate::config::AudioConfig { name: name.into(), device: "test".into(), delay_ms, ..Default::default() };
        cfg.audio = vec![tone("Room", 0), tone("Camera sound", 150)];
        let e = match Engine::start(&cfg, Arc::new(|| {})) {
            Ok(e) => e,
            Err(err) => {
                eprintln!("skipping: the engine can't start here ({err:#})");
                return;
            }
        };
        let (tx, rx) = bounded(500);
        e.mix_taps.lock_ok().push((0x1a7e, audio::MixKind::Feed { stream: false, minus: 0, talkback: true }, tx));
        // (The quickest of many: this computer may be busy.)
        let late = (0..100).map(|_| rx.recv_timeout(Duration::from_secs(10)).map(|b| clock::now() - b.pts).unwrap()).min().unwrap() / 1_000_000;
        assert!((60..120).contains(&late), "sound leaves the mix {late} ms after its time");
    }
}
