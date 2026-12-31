//! Disk space and recording health: how much recording time is left, and
//! whether every source, file and input is keeping up.

use crate::util::LockExt;
use super::inputs::{AudioInputDev, VideoInput};
use super::recorder::VideoStats;
use super::{LogLevel, Status};
use crate::config::Config;
use crate::engine::encode;
use crate::media::mirror::Drives;
use crate::platform::audio_play::{OutputWatch, Trouble, TroubleKind};
use crate::util::human_size;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Below this, a take won't start.
pub const MIN_START_BYTES: u64 = 2_000_000_000;
pub const MIN_START_SECONDS: f64 = 10.0 * 60.0;
/// Below this, a running take is stopped so its files stay intact.
const STOP_BYTES: u64 = 1_000_000_000;
const STOP_SECONDS: f64 = 120.0;

#[derive(Clone, Debug)]
pub struct DiskStatus {
    pub path: PathBuf,
    pub free: u64,
    pub total: u64,
    /// Bytes per second being (or that would be) written there.
    pub rate: f64,
    /// Measured from the take in progress rather than estimated.
    pub measured: bool,
}

/// Less recording time than this left on the drive: it shows amber
/// everywhere (the top bar, the status light, the pre-show check) and the
/// first warning comes up. The one limit for "low on space".
pub const LOW_SECONDS: f64 = 30.0 * 60.0;

impl DiskStatus {
    pub fn seconds_left(&self) -> Option<f64> {
        (self.rate > 1.0).then(|| self.free as f64 / self.rate)
    }

    /// Less than LOW_SECONDS of recording left.
    pub fn low(&self) -> bool {
        self.seconds_left().is_some_and(|s| s < LOW_SECONDS)
    }

    /// "9 h 20 min left" (None when the write rate isn't known).
    pub fn left_text(&self) -> Option<String> {
        self.seconds_left().map(|s| format!("{} left", fmt_left(s)))
    }

    /// "412 GB free"
    pub fn free_text(&self) -> String {
        format!("{} free", human_size(self.free))
    }

    /// "412 GB free · 9 h 20 min left": the one wording, wherever the
    /// drive is described (top bar, status light, pre-check, the phone).
    pub fn describe(&self) -> String {
        match self.left_text() {
            Some(left) => format!("{} · {left}", self.free_text()),
            None => self.free_text(),
        }
    }
}

/// How long a take must run before its measured write rate is trusted over the settings' estimate.
pub const RATE_SETTLE_SECONDS: f64 = 30.0;

/// The one write-rate figure used for "time left": the measured rate once
/// the take has run long enough to settle, otherwise the estimate from the
/// settings. Returns the rate and whether it was measured.
pub fn pick_rate(measured: Option<f64>, running_for: f64, estimate: f64) -> (f64, bool) {
    match measured {
        Some(r) if running_for >= RATE_SETTLE_SECONDS => (r.max(estimate * 0.25), true),
        _ => (estimate, false),
    }
}

/// Recording time left: "9 h 20 min", "45 min", "under 1 min" (never
/// "0 min" while there's still some).
pub fn fmt_left(secs: f64) -> String {
    let m = (secs / 60.0) as u64;
    if m == 0 {
        "under 1 min".to_string()
    } else if m >= 600 {
        format!("{} h", m / 60)
    } else if m >= 60 {
        format!("{} h {} min", m / 60, m % 60)
    } else {
        format!("{m} min")
    }
}

/// The drive's space available for important use (as Finder counts it:
/// purgeable space included), if macOS says.
#[cfg(target_os = "macos")]
fn mac_free_for_important_use(path: &Path) -> Option<u64> {
    use objc2_foundation::{NSNumber, NSString, NSURLVolumeAvailableCapacityForImportantUsageKey, NSURL};
    let path = path.to_str()?;
    objc2::rc::autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));
        let mut value = None;
        // SAFETY: the key is a Foundation constant; its value is an
        // NSNumber, which is checked below.
        unsafe { url.getResourceValue_forKey_error(&mut value, NSURLVolumeAvailableCapacityForImportantUsageKey) }.ok()?;
        let n = value?.downcast::<NSNumber>().ok()?;
        let v = n.longLongValue();
        (v > 0).then_some(v as u64)
    })
}

/// Free and total bytes on the drive holding `path` (or its nearest
/// existing parent).
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    #[cfg(not(any(target_os = "macos", windows)))]
    if let Some(made_up) = crate::platform::pretend::disk_space() {
        return Some(made_up);
    }
    let mut p = path.to_path_buf();
    while !p.exists() {
        p = p.parent()?.to_path_buf();
    }
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c = CString::new(p.as_os_str().as_bytes()).ok()?;
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            return None;
        }
        let unit = st.f_frsize as u64;
        let (free, total) = (st.f_bavail as u64 * unit, st.f_blocks as u64 * unit);
        // On a Mac, the space Finder shows: what macOS would free up
        // (snapshots, caches) counts as free, as it's let go of when needed.
        #[cfg(target_os = "macos")]
        let free = mac_free_for_important_use(&p).map_or(free, |f| f.max(free).min(total));
        Some((free, total))
    }
    #[cfg(windows)]
    {
        use windows::core::HSTRING;
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let (mut free, mut total) = (0u64, 0u64);
        // SAFETY: plain call with valid out-pointers.
        unsafe { GetDiskFreeSpaceExW(&HSTRING::from(p.as_os_str()), Some(&raw mut free), Some(&raw mut total), None) }.ok()?;
        Some((free, total))
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// How long `disk_space_lately` goes on giving the same answer.
const SPACE_KEPT: Duration = Duration::from_secs(5);

type SpaceKept = Vec<(PathBuf, Instant, Option<(u64, u64)>)>;

/// `disk_space`, asked again only every few seconds: for pages, which are
/// drawn many times a second (a network drive, or one that's gone to sleep,
/// is slow to answer, and the whole window waits for it).
pub fn disk_space_lately(path: &Path) -> Option<(u64, u64)> {
    static KEPT: std::sync::Mutex<SpaceKept> = std::sync::Mutex::new(Vec::new());
    kept_space(&mut KEPT.lock_ok(), path, Instant::now, || disk_space(path))
}

/// How long the once-a-second check waits for a drive's answer.
const SPACE_WAIT: Duration = Duration::from_millis(500);

/// What a recording's drive says: when it was asked, how big the recording is
/// so far (while there is one), and the free and total bytes.
#[derive(Clone, Copy)]
pub struct DriveNow {
    at: Instant,
    size: Option<u64>,
    space: Option<(u64, u64)>,
}

/// `disk_space` for a drive that may have stopped answering: it's asked on
/// a thread of its own, one at a time, and while it doesn't answer the last
/// answer stands. (Asking waits for ever on a network drive that went away,
/// and saving a recording waited for whoever was asking.) `Answer`: free and
/// total bytes, or more.
pub struct PatientSpace<Answer = (u64, u64)> {
    asking: Option<(PathBuf, std::sync::mpsc::Receiver<Option<Answer>>)>,
    last: Option<(PathBuf, Option<Answer>)>,
}

impl<A> Default for PatientSpace<A> {
    fn default() -> Self {
        PatientSpace { asking: None, last: None }
    }
}

impl PatientSpace {
    pub fn ask(&mut self, path: &Path) -> Option<(u64, u64)> {
        let p = path.to_path_buf();
        self.ask_with(path, SPACE_WAIT, move || disk_space(&p))
    }
}

impl<A: Copy + Send + 'static> PatientSpace<A> {
    fn ask_with(&mut self, path: &Path, wait: Duration, ask: impl FnOnce() -> Option<A> + Send + 'static) -> Option<A> {
        if self.asking.as_ref().is_none_or(|(p, _)| p != path) {
            let (tx, rx) = std::sync::mpsc::channel();
            let _ = std::thread::Builder::new().name("drive space".into()).spawn(move || {
                let _ = tx.send(ask());
            });
            self.asking = Some((path.to_path_buf(), rx));
        }
        let answer = self.asking.as_ref().map(|(_, rx)| rx.recv_timeout(wait));
        match answer {
            Some(Err(std::sync::mpsc::RecvTimeoutError::Timeout)) | None => {}
            Some(got) => {
                self.asking = None;
                self.last = Some((path.to_path_buf(), got.ok().flatten()));
            }
        }
        self.last.as_ref().filter(|(p, _)| p == path).and_then(|l| l.1)
    }
}

fn kept_space(kept: &mut SpaceKept, path: &Path, now: impl Fn() -> Instant, ask: impl FnOnce() -> Option<(u64, u64)>) -> Option<(u64, u64)> {
    kept.retain(|(_, at, _)| now().duration_since(*at) < SPACE_KEPT);
    if let Some((_, _, space)) = kept.iter().find(|(p, _, _)| p == path) {
        return *space;
    }
    let space = ask();
    // (Counted from the answer: a slow drive isn't asked again at once.)
    kept.push((path.to_path_buf(), now(), space));
    space
}

/// Whether the drive holding `path` is FAT (FAT32 and older), where no
/// file can be bigger than 4 GB: one file reaching that stops the take.
pub fn fat_drive(path: &Path) -> bool {
    let mut p = path.to_path_buf();
    while !p.exists() {
        let Some(up) = p.parent() else { return false };
        p = up.to_path_buf();
    }
    #[cfg(target_os = "macos")]
    {
        use std::ffi::{CStr, CString};
        use std::os::unix::ffi::OsStrExt;
        let Ok(c) = CString::new(p.as_os_str().as_bytes()) else { return false };
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
            return false;
        }
        // "msdos" is FAT12/16/32 ("exfat" has no 4 GB limit).
        let kind = unsafe { CStr::from_ptr(st.f_fstypename.as_ptr()) };
        kind.to_bytes() == b"msdos"
    }
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let Ok(c) = CString::new(p.as_os_str().as_bytes()) else { return false };
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
            return false;
        }
        st.f_type as i64 == 0x4d44 // MSDOS_SUPER_MAGIC
    }
    #[cfg(windows)]
    {
        use windows::core::HSTRING;
        use windows::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};
        let mut root = [0u16; 261];
        // SAFETY: plain calls with valid buffers.
        if unsafe { GetVolumePathNameW(&HSTRING::from(p.as_os_str()), &mut root) }.is_err() {
            return false;
        }
        let mut fs = [0u16; 32];
        if unsafe { GetVolumeInformationW(windows::core::PCWSTR(root.as_ptr()), None, None, None, None, Some(&mut fs)) }.is_err() {
            return false;
        }
        let name = String::from_utf16_lossy(&fs[..fs.iter().position(|&c| c == 0).unwrap_or(fs.len())]);
        name.eq_ignore_ascii_case("FAT32") || name.eq_ignore_ascii_case("FAT")
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        false
    }
}

/// What to tell someone recording to a FAT drive.
pub fn fat_warning(path: &Path) -> String {
    format!(
        "The recording drive ({}) is formatted as FAT32, where no file can be bigger than 4 GB: a recording stops when its first file gets there (often 20 to 40 minutes). Record to another drive, or reformat this one as exFAT (or APFS / NTFS)",
        path.display()
    )
}

/// The same for the backup drive: the main recording is fine, but every
/// backup file stops at 4 GB.
pub fn fat_backup_warning(path: &Path) -> String {
    format!(
        "The backup drive ({}) is formatted as FAT32, where no file can be bigger than 4 GB: each backup file stops when it gets there (the program often in under half an hour). Back up to another drive, or reformat this one as exFAT (or APFS / NTFS)",
        path.display()
    )
}

/// The FAT32 warnings for a recording to `folder` with backup `backup`
/// (`is_fat` tells whether a folder's drive is FAT32).
pub fn fat_warnings(folder: &Path, backup: Option<&Path>, is_fat: impl Fn(&Path) -> bool) -> Vec<String> {
    let mut out = Vec::new();
    if is_fat(folder) {
        out.push(fat_warning(folder));
    }
    if let Some(b) = backup.filter(|b| !b.as_os_str().is_empty()) {
        if is_fat(b) {
            out.push(fat_backup_warning(b));
        }
    }
    out
}

/// Bytes per second a take writes with these settings (main drive).
/// `estimate_rate` for a config's own audio inputs.
pub fn estimate_for(cfg: &Config) -> f64 {
    estimate_rate(cfg, &cfg.audio.iter().map(|a| (a.channels, a.record)).collect::<Vec<_>>())
}

pub fn estimate_rate(cfg: &Config, wav_channels: &[(u32, bool)]) -> f64 {
    let out = &cfg.output;
    let codec = out.codec.video_codec();
    let p = &cfg.program;
    let mut kbps = encode::record_bitrate_kbps(codec, out.program_bitrate_kbps, p.width, p.height, p.fps) as f64;
    let mut files_with_audio = 1.0;
    let proxy_kbps = 3000.0;
    if out.proxies {
        kbps += proxy_kbps;
        files_with_audio += 1.0;
    }
    // (A close-up saved as a crop has no file.)
    for s in cfg.sources.iter().filter(|s| s.records_own_file(&cfg.sources)) {
        kbps += encode::record_bitrate_kbps(codec, out.iso_bitrate_kbps, s.width, s.height, s.fps) as f64;
        if out.iso_audio {
            files_with_audio += if out.proxies { 2.0 } else { 1.0 };
        }
        if out.proxies {
            kbps += proxy_kbps;
        }
    }
    // The program without graphics: a second program file, with the mix (and its proxy).
    if out.clean_program {
        kbps += encode::record_bitrate_kbps(codec, out.program_bitrate_kbps, p.width, p.height, p.fps) as f64;
        files_with_audio += 1.0;
        if out.proxies {
            kbps += proxy_kbps;
            files_with_audio += 1.0;
        }
    }
    if cfg.vertical.enabled && cfg.vertical.record {
        let v = &cfg.vertical;
        kbps += encode::record_bitrate_kbps(codec, out.program_bitrate_kbps, v.width, v.height, p.fps) as f64;
        files_with_audio += 1.0;
    }
    if !cfg.audio.is_empty() {
        kbps += out.audio_bitrate_kbps as f64 * files_with_audio;
        if out.input_tracks {
            // Each input's track, in the Program file (and its proxy).
            kbps += out.audio_bitrate_kbps as f64 * cfg.audio.len() as f64 * if out.proxies { 2.0 } else { 1.0 };
        }
    }
    let mut wav: f64 = wav_channels.iter().filter(|(_, rec)| *rec).map(|(ch, _)| 48_000.0 * *ch as f64 * out.wav_bit_depth as f64 / 8.0).sum();
    if (out.mix_wav || cfg.podcast.enabled) && !cfg.audio.is_empty() {
        wav += 48_000.0 * 2.0 * out.wav_bit_depth as f64 / 8.0;
    }
    kbps * 1000.0 / 8.0 + wav
}

#[derive(Clone, Debug, Default)]
pub struct SourceHealth {
    pub name: String,
    pub fps: f32,
    pub expected_fps: u32,
    pub alive: bool,
    /// `fps` is a real reading. Just after the engine starts or the
    /// sources change there's nothing to measure from yet, and a 0 there
    /// isn't a stalled camera.
    pub measured: bool,
}

#[derive(Clone, Debug, Default)]
pub struct FileHealth {
    pub label: String,
    pub encoded: u64,
    pub repeated: u64,
    pub dropped: u64,
    /// Repeated and dropped in the last RECENT_SECONDS: what turns them
    /// amber (one bad moment early on doesn't keep them amber all show).
    pub recent_repeated: u64,
    pub recent_dropped: u64,
    pub resized: u64,
    pub backlog: u64,
    pub failed: bool,
}

#[derive(Clone, Debug, Default)]
pub struct AudioHealth {
    pub name: String,
    pub alive: bool,
    pub resyncs: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Health {
    pub sources: Vec<SourceHealth>,
    pub files: Vec<FileHealth>,
    pub audio: Vec<AudioHealth>,
    /// Program frames the compositor had to skip (overload).
    pub compositor_skips: u64,
    /// While recording (with something to hear): how long the recording
    /// mix has been silent, in seconds (0 while there's sound).
    pub silent_secs: Option<f64>,
    /// The main recording drive stopped: this recording is only being saved
    /// to the backup drive.
    pub on_backup: bool,
    /// Files of this recording that aren't being written any more, on
    /// either drive, though the others are.
    pub stopped: Vec<String>,
    /// The sound's encoder stopped: the video files are getting none.
    pub no_sound: bool,
    /// Headphones, presenters' feeds and returns that aren't being heard,
    /// and why.
    pub outputs: Vec<(String, String)>,
}

/// The headphones and outputs by name, with how each is doing.
pub type Outputs = Arc<Mutex<Vec<(String, OutputWatch)>>>;

/// Quieter than this (peak, dBFS) counts as no sound at all: well under
/// any room or mic noise, so it means muted, unplugged or the wrong input.
pub const SILENT_DB: f32 = -60.0;
/// Silent this long while recording: a problem, and an alert (once).
pub const SILENT_ALERT_SECS: f64 = 45.0;
/// Silent this long: the small "no sound" badge beside REC (a pause
/// between words doesn't light it).
pub const SILENT_BADGE_SECS: f64 = 5.0;

/// "45 s", "2 min".
pub fn silent_text(secs: f64) -> String {
    if secs < 120.0 {
        format!("{:.0} s", secs.floor())
    } else {
        format!("{:.0} min", (secs / 60.0).floor())
    }
}

/// Raises "no sound" once when the recording has been silent for
/// SILENT_ALERT_SECS, and again only after the sound came back and then
/// went again (or in a new take).
#[derive(Clone, Debug, Default)]
pub struct SilenceWatch {
    warned: bool,
}

impl SilenceWatch {
    /// One tick, with `Health::silent_secs`. True when it's time to alert.
    pub fn step(&mut self, silent_secs: Option<f64>) -> bool {
        match silent_secs {
            Some(s) if s >= SILENT_ALERT_SECS => !std::mem::replace(&mut self.warned, true),
            _ => {
                self.warned = false;
                false
            }
        }
    }
}

/// How long the recording mix has been silent: from the later of the
/// take's start and the last sound. None when not recording, or when
/// there's nothing in the mix to hear.
pub fn silent_for(recording_since: Option<Instant>, heard: Option<Instant>, has_inputs: bool, now: Instant) -> Option<f64> {
    let since = recording_since.filter(|_| has_inputs)?;
    let from = heard.map_or(since, |h| h.max(since));
    Some(now.saturating_duration_since(from).as_secs_f64())
}

/// How far back "recent" frame trouble counts.
pub const RECENT_SECONDS: f64 = 60.0;
/// More repeated or dropped frames than this in RECENT_SECONDS is a problem.
pub const RECENT_FRAMES_LIMIT: u64 = 30;

impl SourceHealth {
    /// Measured well under its set frame rate.
    pub fn slow(&self) -> bool {
        self.measured && self.expected_fps > 0 && self.fps < self.expected_fps as f32 * 0.8
    }
}

impl FileHealth {
    pub fn repeating(&self) -> bool {
        self.recent_repeated >= RECENT_FRAMES_LIMIT
    }

    pub fn dropping(&self) -> bool {
        self.recent_dropped >= RECENT_FRAMES_LIMIT
    }
}

/// Counts that only ever go up (a file's repeated frames, say), sampled
/// once a second: how many were added in the last `window` seconds.
#[derive(Clone, Debug, Default)]
pub struct RecentCounts {
    samples: VecDeque<(f64, u64)>,
}

impl RecentCounts {
    /// `at`: seconds on any steady clock; `total`: the count now. Returns
    /// how much it went up in the last `window` seconds.
    pub fn push(&mut self, at: f64, total: u64, window: f64) -> u64 {
        self.samples.push_back((at, total));
        // Keep one sample at or before the window's start, to count from.
        while self.samples.len() > 1 && at - self.samples[1].0 >= window {
            self.samples.pop_front();
        }
        let from = self.samples.front().map(|(_, n)| *n).unwrap_or(total);
        total.saturating_sub(from)
    }
}

impl Health {
    /// Anything that needs attention, in words.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.on_backup {
            out.push("Recording to the backup drive only: the main drive stopped".into());
        }
        for label in &self.stopped {
            out.push(format!("{label} isn't being recorded any more: it couldn't be saved on either drive"));
        }
        if self.no_sound {
            out.push("The video files are getting no sound".into());
        }
        for s in &self.sources {
            if !s.alive {
                out.push(format!("{}: no signal", s.name));
            } else if s.slow() {
                out.push(format!("{}: {:.0} fps (set to {})", s.name, s.fps, s.expected_fps));
            }
        }
        for f in &self.files {
            if f.failed {
                out.push(format!("{}: not being recorded right now", f.label));
            } else if f.backlog > 30 {
                out.push(format!("{}: the computer can't keep up", f.label));
            }
        }
        for a in &self.audio {
            if !a.alive {
                out.push(format!("{}: no signal", a.name));
            }
        }
        if let Some(s) = self.silent_secs.filter(|s| *s >= SILENT_ALERT_SECS) {
            out.push(format!("Recording: no sound for {}", silent_text(s)));
        }
        for (name, why) in &self.outputs {
            out.push(format!("{name}: no sound ({why})"));
        }
        out
    }
}

/// The take being recorded, as the monitor sees it.
pub struct TakeMonitor {
    pub folder: PathBuf,
    pub backup: Option<PathBuf>,
    pub stats: Vec<(String, Arc<VideoStats>)>,
    /// How the take's two drives are doing.
    drives: Arc<Drives>,
    /// The sound in its video files.
    sound: Option<Arc<super::parts::SoundFan>>,
    /// Recording to the backup alone (`folder` is there now).
    on_backup: bool,
    sizes: VecDeque<(Instant, u64)>,
    warned: u8,
    backup_warned: bool,
    started: Instant,
    /// Each file's repeated and dropped frames, for the recent counts.
    recent: Vec<(RecentCounts, RecentCounts)>,
}

impl TakeMonitor {
    /// A file started during the take.
    pub fn add_file(&mut self, name: String, stats: Arc<VideoStats>) {
        self.stats.push((name, stats));
        self.recent.push(Default::default());
    }

    pub fn new(folder: PathBuf, backup: Option<PathBuf>, stats: Vec<(String, Arc<VideoStats>)>, drives: Arc<Drives>) -> Self {
        let recent = vec![Default::default(); stats.len()];
        TakeMonitor { folder, backup, stats, drives, sound: None, on_backup: false, sizes: VecDeque::new(), warned: 0, backup_warned: false, started: Instant::now(), recent }
    }

    /// Its video files get this sound.
    pub fn hearing(self, sound: Arc<super::parts::SoundFan>) -> Self {
        TakeMonitor { sound: Some(sound), ..self }
    }

    /// The main drive stopped: the backup's folder is the one to watch now.
    fn follow_the_drive(&mut self) {
        if self.on_backup || self.drives.main_stopped().is_none() {
            return;
        }
        if let Some(b) = self.backup.clone() {
            self.folder = b;
            self.on_backup = true;
            self.sizes.clear();
            self.warned = 0;
        }
    }

    /// Whether the backup can carry the take alone: it has all of it so
    /// far, and room for more.
    fn backup_can_carry_on(&self, space: Option<&DiskStatus>) -> bool {
        self.backup.is_some() && !self.on_backup && !self.drives.backup_silent() && self.drives.short_backups().is_empty() && space.is_some_and(|b| !almost_full(b))
    }

    /// Bytes per second written, once there's enough history. `size`: how big
    /// the recording was, and when. (The same as last time while its drive
    /// doesn't answer: the rate stays as it was.)
    fn measured_rate(&mut self, size: Option<(Instant, u64)>) -> Option<f64> {
        if let Some((now, size)) = size.filter(|(at, _)| self.sizes.back().is_none_or(|(last, _)| at > last)) {
            self.sizes.push_back((now, size));
            while self.sizes.len() > 1 && now.duration_since(self.sizes[0].0).as_secs_f64() > 10.0 {
                self.sizes.pop_front();
            }
        }
        let ((t, s), (now, size)) = (*self.sizes.front()?, *self.sizes.back()?);
        let dt = now.duration_since(t).as_secs_f64();
        (dt >= 4.0).then(|| (size.saturating_sub(s)) as f64 / dt)
    }
}

/// Everything in a take's folder, its Proxies, Clips and Guests folders
/// included. Each file's size is asked of the file itself: on Windows the
/// directory listing's size (`DirEntry::metadata`) is often not updated
/// for a file still being written, which made the write rate (and "time
/// left") come out far too low.
pub fn folder_size(dir: &Path) -> u64 {
    fn walk(dir: &Path, depth: u32) -> u64 {
        let Ok(d) = std::fs::read_dir(dir) else { return 0 };
        d.flatten()
            .filter_map(|e| {
                let p = e.path();
                let m = std::fs::symlink_metadata(&p).ok()?;
                Some((p, m))
            })
            .map(|(p, m)| if m.is_dir() { if depth < 3 { walk(&p, depth + 1) } else { 0 } } else { m.len() })
            .sum()
    }
    walk(dir, 0)
}

fn almost_full(d: &DiskStatus) -> bool {
    d.free < STOP_BYTES || d.seconds_left().unwrap_or(f64::MAX) < STOP_SECONDS
}

/// Runs every second on the watchdog thread.
pub struct HealthMonitor {
    pub cfg: Arc<Mutex<Config>>,
    pub status: Arc<Mutex<Status>>,
    pub take: Arc<Mutex<Option<TakeMonitor>>>,
    /// The sources and inputs (they change when they're added or removed).
    pub lineup: super::SharedLineup,
    pub compositor_skips: Arc<AtomicU64>,
    pub last_frames: Vec<(Instant, u64)>,
    pub seen: u64,
    pub silence: SilenceWatch,
    /// The drive being recorded to, and the backup's.
    pub space: PatientSpace<DriveNow>,
    pub backup_space: PatientSpace,
    pub outputs: Outputs,
    /// Those that aren't being heard, as already said in the log.
    pub outputs_down: HashSet<String>,
    /// Those that follow the system's output, and what they've been on.
    pub outputs_on: HashMap<String, Followed>,
}

/// An output that follows the system's: which one it is, the device it was on
/// first, and the one it's on now.
pub struct Followed {
    id: u64,
    first: String,
    now: String,
}

/// What to say when the system's output changed under an output that follows
/// it. Headphones pulled out can move the sound to the computer's speakers,
/// near live mics.
fn moved_news(name: &str, on: (u64, String), was: &mut HashMap<String, Followed>) -> Option<(LogLevel, String)> {
    let (id, now) = on;
    let f = was.entry(name.to_string()).or_insert_with(|| Followed { id, first: now.clone(), now: now.clone() });
    if f.id != id {
        // (Another device was picked in Settings.)
        *f = Followed { id, first: now.clone(), now: now.clone() };
    }
    if f.now == now {
        return None;
    }
    f.now = now;
    Some(if f.now == f.first {
        (LogLevel::Info, format!("{name}: back on {}", f.now))
    } else {
        (LogLevel::Warning, format!("{name}: now playing on {}, as the computer's sound output changed. If those are speakers, the mics can hear them. To stay on your headphones, choose them by name in Sound › Other › Headphones & talkback", f.now))
    })
}

/// What to say as an output goes or comes back, given what's wrong with it
/// now (`down`: those already said). True: it goes on screen, not just in
/// the log.
fn output_news(name: &str, trouble: Option<&Trouble>, down: &mut HashSet<String>) -> Option<(LogLevel, String, bool)> {
    let Some(t) = trouble else {
        return down.remove(name).then(|| (LogLevel::Info, format!("{name}: the sound is back"), false));
    };
    if !down.insert(name.to_string()) {
        return None;
    }
    Some(match t.kind {
        TroubleKind::Lost => (LogLevel::Warning, format!("{name}: the sound stopped ({}). It comes back by itself when the device does", t.why), true),
        TroubleKind::Waiting => (LogLevel::Warning, format!("{name}: no sound yet ({}). It starts by itself when the device is there", t.why), false),
        TroubleKind::Channels => (LogLevel::Warning, format!("{name}: no sound ({}). Pick other channels in Sound › Other › Headphones & talkback", t.why), false),
    })
}

impl HealthMonitor {
    /// How much room the drive with `folder` has, and how big the recording
    /// there is: what it said last, while it doesn't answer.
    fn ask_drive(&mut self, folder: &Path, recording: bool) -> Option<DriveNow> {
        let p = folder.to_path_buf();
        self.space.ask_with(folder, SPACE_WAIT, move || {
            #[cfg(test)]
            tests::may_hang(&p);
            let size = recording.then(|| folder_size(&p));
            Some(DriveNow { at: Instant::now(), size, space: disk_space(&p) })
        })
    }

    pub fn tick(&mut self) {
        let (generation, sources, audio): (u64, Vec<Arc<VideoInput>>, Vec<Arc<AudioInputDev>>) = {
            let l = self.lineup.lock_ok();
            (l.generation, l.video.clone(), l.audio.clone())
        };
        let channels: Vec<(u32, bool)> = audio.iter().map(|a| (a.channels(), a.cfg.record)).collect();
        // Only what's needed from the settings (not a copy of all of them,
        // every second).
        let (estimate, out_folder, backup_folder) = {
            let cfg = self.cfg.lock_ok();
            (estimate_rate(&cfg, &channels), cfg.output.folder.clone(), cfg.output.backup_folder.clone())
        };

        // Sources: frame rate actually arriving. A fresh count (the engine
        // just started, or the sources changed) has nothing to measure
        // from until the next tick.
        let fresh = self.last_frames.len() != sources.len() || self.seen != generation;
        if fresh {
            self.seen = generation;
            self.last_frames = sources.iter().map(|s| (Instant::now(), s.slot.frames())).collect();
        }
        let mut health = Health { compositor_skips: self.compositor_skips.load(Ordering::Relaxed), ..Default::default() };
        for (s, last) in sources.iter().zip(self.last_frames.iter_mut()) {
            let frames = s.slot.frames();
            let dt = last.0.elapsed().as_secs_f32().max(0.1);
            let fps = (frames.saturating_sub(last.1)) as f32 / dt;
            *last = (Instant::now(), frames);
            health.sources.push(SourceHealth { name: s.name(), fps, expected_fps: s.cfg.fps, alive: s.alive(), measured: !fresh });
        }
        for a in &audio {
            // Sound from a media player or network input comes and goes.
            health.audio.push(AudioHealth { name: a.cfg.name.clone(), alive: a.alive() || a.from_source(), resyncs: a.shared.resyncs() });
        }

        // Headphones and the other outputs (each opens again by itself).
        // Two with the same name are taken as one.
        let mut outputs: Vec<(String, Option<Trouble>)> = Vec::new();
        let mut news = Vec::new();
        for (name, w) in self.outputs.lock_ok().iter() {
            if let Some((level, text)) = w.followed().and_then(|on| moved_news(name, on, &mut self.outputs_on)) {
                news.push((level, text, false));
            }
            match outputs.iter_mut().find(|(n, _)| n == name) {
                Some((_, t)) => *t = t.take().or_else(|| w.trouble()),
                None => outputs.push((name.clone(), w.trouble())),
            }
        }
        self.outputs_down.retain(|d| outputs.iter().any(|(n, _)| n == d));
        for (name, trouble) in outputs {
            news.extend(output_news(&name, trouble.as_ref(), &mut self.outputs_down));
            if let Some(t) = trouble {
                health.outputs.push((name, t.why));
            }
        }

        // The drives are asked with nothing locked: one that went away may
        // never answer, and saving the recording (so quitting too) waits for
        // whoever has the take.
        let (folder, backup_folder, recording) = match self.take.lock_ok().as_mut() {
            // The drive the take is filling (the folder setting may have been
            // changed since it started), and its own backup. Once that's the
            // only drive left, it's the one that's filling.
            Some(t) => {
                t.follow_the_drive();
                // (One that stopped answering isn't asked again.)
                (t.folder.clone(), t.backup.clone().filter(|_| !t.on_backup && !t.drives.backup_silent()), true)
            }
            None => (out_folder, backup_folder, false),
        };
        let now = self.ask_drive(&folder, recording);
        let backup_space = backup_folder.filter(|p| !p.as_os_str().is_empty()).and_then(|p| self.backup_space.ask(&p).map(|space| (p, space)));

        // The take: files and disk. (Not one that began or ended meanwhile:
        // it's looked at next time.)
        let mut guard = self.take.lock_ok();
        let mut take = guard.as_mut().filter(|t| recording && t.folder == folder);
        let mut stop_reason = None;
        let mut leave_main = None;
        let mut nothing_saved = false;
        let mut warnings = Vec::new();
        if let Some(t) = take.as_mut() {
            health.on_backup = t.on_backup;
            health.stopped = t.drives.still_stopped();
            health.no_sound = t.sound.as_ref().is_some_and(|s| s.silent.load(Ordering::Relaxed));
            // (The files that stop say so themselves, and the last one
            // stops the recording: unless what's left has nothing to write.)
            nothing_saved = t.drives.nothing_goes_on();
        }
        let (main_rate, measured) = match take.as_mut() {
            Some(t) => {
                let at = t.started.elapsed().as_secs_f64();
                t.recent.resize(t.stats.len(), Default::default());
                for ((label, s), (rep, drop)) in t.stats.iter().zip(t.recent.iter_mut()) {
                    let (repeated, dropped) = (s.repeated.load(Ordering::Relaxed), s.dropped.load(Ordering::Relaxed));
                    health.files.push(FileHealth {
                        label: label.clone(),
                        encoded: s.encoded.load(Ordering::Relaxed),
                        repeated,
                        dropped,
                        recent_repeated: rep.push(at, repeated, RECENT_SECONDS),
                        recent_dropped: drop.push(at, dropped, RECENT_SECONDS),
                        resized: s.resized.load(Ordering::Relaxed),
                        backlog: s.backlog.load(Ordering::Relaxed),
                        failed: s.failed.load(Ordering::Relaxed),
                    });
                }
                let measured = t.measured_rate(now.and_then(|n| Some((n.at, n.size?))));
                pick_rate(measured, t.started.elapsed().as_secs_f64(), estimate)
            }
            None => (estimate, false),
        };
        let disk = now.and_then(|n| n.space).map(|(free, total)| DiskStatus { path: folder.clone(), free, total, rate: main_rate, measured });
        let backup = backup_space.map(|(path, (free, total))| DiskStatus { path, free, total, rate: main_rate, measured });
        if let (Some(t), Some(d)) = (take.as_mut(), &disk) {
            let left = d.seconds_left().unwrap_or(f64::MAX);
            if almost_full(d) && t.backup_can_carry_on(backup.as_ref()) {
                // The files leave it while there's still room to close them.
                leave_main = Some(t.drives.clone());
            } else if almost_full(d) {
                stop_reason = Some(format!("the drive for {} is almost full", d.path.display()));
            } else if left < 10.0 * 60.0 && t.warned < 2 {
                t.warned = 2;
                warnings.push(format!("Only about {} of recording space left on {}", fmt_left(left), d.path.display()));
            } else if left < LOW_SECONDS && t.warned < 1 {
                t.warned = 1;
                warnings.push(format!("About {} of recording space left on {}", fmt_left(left), d.path.display()));
            }
            if let Some(b) = &backup {
                if t.backup.is_some() && !t.backup_warned && (b.free < STOP_BYTES || b.seconds_left().is_some_and(|s| s < 10.0 * 60.0)) {
                    t.backup_warned = true;
                    warnings.push(format!("The backup drive ({}) is almost full; backup copies stop when it fills. The main recording continues.", b.path.display()));
                }
            }
        }
        drop(guard);
        // (With nothing locked: it tells the window.)
        if let Some(drives) = leave_main {
            drives.leave_main("it's almost full".into());
        }
        let mut st = self.status.lock_ok();
        // No sound in the recording (muted, unplugged, the wrong input).
        let since = match &st.rec {
            super::RecState::Recording { since, .. } => Some(*since),
            _ => None,
        };
        health.silent_secs = silent_for(since, st.mix_heard, !audio.is_empty(), Instant::now());
        if self.silence.step(health.silent_secs) {
            let w = format!(
                "No sound in the recording for {}: check the mics are on, turned up and plugged in, and the right inputs are picked (Sound › Inputs)",
                silent_text(health.silent_secs.unwrap_or(SILENT_ALERT_SECS))
            );
            st.push(LogLevel::Warning, w.clone());
            st.alerts.push(w);
        }
        st.health = health;
        for (level, text, on_screen) in news {
            st.push(level, text.clone());
            if on_screen {
                st.alerts.push(text);
            }
        }
        st.disk = disk;
        st.backup_disk = backup;
        for w in warnings {
            st.push(LogLevel::Warning, w.clone());
            st.alerts.push(w);
        }
        if nothing_saved && matches!(st.rec, super::RecState::Recording { .. }) {
            stop_reason.get_or_insert_with(|| "nothing more was reaching either drive".to_string());
        }
        if let Some(r) = stop_reason {
            if st.rec_failed.is_none() {
                st.push(LogLevel::Error, format!("Recording stopped: {r}. The files are kept intact."));
                st.rec_failed = Some(format!("{r}; recording was stopped so the files stay intact"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder called this is on a drive that never answers.
    const NEVER: &str = "never-answers";

    pub(super) fn may_hang(p: &Path) {
        while p.ends_with(NEVER) {
            std::thread::park();
        }
    }

    fn monitor(cfg: Config, status: &Arc<Mutex<Status>>, take: &Arc<Mutex<Option<TakeMonitor>>>) -> HealthMonitor {
        HealthMonitor {
            cfg: Arc::new(Mutex::new(cfg)),
            status: status.clone(),
            take: take.clone(),
            lineup: Default::default(),
            compositor_skips: Default::default(),
            last_frames: Vec::new(),
            seen: 0,
            silence: Default::default(),
            space: Default::default(),
            backup_space: Default::default(),
            outputs: Default::default(),
            outputs_down: Default::default(),
            outputs_on: Default::default(),
        }
    }

    /// The only drive left goes without an error, and never answers again.
    /// The check goes on, and doesn't keep the recording: saving it waits for
    /// that, and quitting for the saving.
    #[test]
    fn a_drive_that_never_answers_doesnt_keep_the_recording() {
        use super::super::RecState;
        let dir = std::env::temp_dir().join(format!("cutaway-health-hangs-{}", std::process::id()));
        let backup = dir.join(NEVER);
        std::fs::create_dir_all(&backup).unwrap();
        let mut cfg = Config::default();
        cfg.output.folder = dir.clone();
        let status = Arc::new(Mutex::new(Status::default()));
        let drives = Arc::new(Drives::default());
        let take = Arc::new(Mutex::new(Some(TakeMonitor::new(dir.clone(), Some(backup.clone()), Vec::new(), drives.clone()))));
        status.lock_ok().rec = RecState::Recording { since: Instant::now(), folder: dir.clone() };
        drives.leave_main("gone".into());
        let mut monitor = monitor(cfg, &status, &take);
        let (tx, ticked) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            while tx.send(()).is_ok() {
                monitor.tick();
            }
        });
        for _ in 0..4 {
            ticked.recv_timeout(Duration::from_secs(30)).expect("the check goes on");
        }
        // (As saving does.)
        let (t2, (tx, taken)) = (take.clone(), std::sync::mpsc::channel());
        std::thread::spawn(move || {
            *t2.lock_ok() = None;
            let _ = tx.send(());
        });
        taken.recv_timeout(Duration::from_secs(30)).expect("the recording can be taken");
        let st = status.lock_ok();
        assert!(st.health.on_backup || st.disk.is_some(), "and says how things are");
        drop((st, ticked));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The write rate comes from what the drive said, whenever that was, and
    /// stays as it is while it says nothing new.
    #[test]
    fn a_drive_that_doesnt_answer_keeps_its_rate() {
        let mut t = TakeMonitor::new(PathBuf::new(), None, Vec::new(), Default::default());
        let t0 = Instant::now();
        let at = |s: u64| Some((t0 + Duration::from_secs(s), s * 1000));
        assert_eq!(t.measured_rate(None), None);
        assert_eq!((t.measured_rate(at(0)), t.measured_rate(at(3))), (None, None), "too early to say");
        assert_eq!(t.measured_rate(at(5)), Some(1000.0));
        for _ in 0..20 {
            assert_eq!((t.measured_rate(at(5)), t.measured_rate(None)), (Some(1000.0), Some(1000.0)));
        }
        assert_eq!(t.measured_rate(Some((t0 + Duration::from_secs(10), 15_000))), Some(1500.0));
    }

    /// The backup drive is checked for FAT32 too.
    #[test]
    fn fat_backup_is_warned_about() {
        let (main, usb) = (Path::new("/rec"), Path::new("/Volumes/USB"));
        let fat = |p: &Path| p == usb;
        assert!(fat_warnings(main, None, fat).is_empty());
        let w = fat_warnings(main, Some(usb), fat);
        assert_eq!(w.len(), 1);
        assert!(w[0].starts_with("The backup drive (/Volumes/USB) is formatted as FAT32"), "{w:?}");
        assert_eq!(fat_warnings(usb, Some(main), fat).len(), 1);
        assert!(fat_warnings(main, Some(Path::new("")), |_| true).len() == 1, "no backup set");
    }

    /// A backup drive that never answers holds nothing up.
    #[test]
    fn a_drive_that_doesnt_say_how_full_it_is_is_asked_once() {
        let mut space = PatientSpace::default();
        let (wait, p) = (Duration::from_secs(20), Path::new("/backup"));
        assert_eq!(space.ask_with(p, wait, || Some((5, 10))), Some((5, 10)));
        let (go, gone) = std::sync::mpsc::channel::<()>();
        // The last answer stands, and nobody asks again meanwhile.
        assert_eq!(space.ask_with(p, Duration::ZERO, move || gone.recv().ok().map(|_| (4, 10))), Some((5, 10)));
        assert_eq!(space.ask_with(p, Duration::ZERO, || panic!("asked twice")), Some((5, 10)));
        go.send(()).unwrap();
        assert_eq!(space.ask_with(p, wait, || panic!("asked twice")), Some((4, 10)));
        // Another drive's answer isn't this one's.
        assert_eq!(space.ask_with(Path::new("/other"), wait, || None), None);
    }

    /// A main drive that's about to fill hands over to the backup drive,
    /// as long as that has everything so far and room for more.
    #[test]
    fn a_full_main_drive_hands_over_only_to_a_good_backup() {
        let (main, backup) = (PathBuf::from("/main/Take"), PathBuf::from("/backup/Take"));
        let roomy = DiskStatus { path: backup.clone(), free: 500_000_000_000, total: 1_000_000_000_000, rate: 1e6, measured: false };
        let full = DiskStatus { free: STOP_BYTES - 1, ..roomy.clone() };
        let slow = DiskStatus { free: 2_000_000_000, rate: 1e8, ..roomy.clone() };
        let take = |b: Option<PathBuf>, d: &Arc<Drives>| TakeMonitor::new(main.clone(), b, Vec::new(), d.clone());
        let drives = Arc::new(Drives::default());
        let mut t = take(Some(backup.clone()), &drives);
        assert!(t.backup_can_carry_on(Some(&roomy)));
        assert!(!t.backup_can_carry_on(Some(&full)) && !t.backup_can_carry_on(Some(&slow)), "it would only fill as well");
        assert!(!t.backup_can_carry_on(None), "it isn't there");
        assert!(!take(None, &drives).backup_can_carry_on(Some(&roomy)), "no backup at all");
        // Nothing moved yet.
        t.follow_the_drive();
        assert_eq!(t.folder, main);
        t.warned = 2;
        drives.leave_main("it's almost full".into());
        t.follow_the_drive();
        assert!(t.folder == backup && t.on_backup && t.warned == 0, "the backup's room is watched now, with its own warnings");
        assert!(!t.backup_can_carry_on(Some(&roomy)), "there's nowhere to go from there");
        let h = Health { on_backup: true, ..Default::default() };
        assert_eq!(h.problems(), vec!["Recording to the backup drive only: the main drive stopped".to_string()]);

        let drives = Arc::new(Drives::default());
        drives.backup_short(Path::new("/main/Take/Cam.mp4"));
        assert!(!take(Some(backup), &drives).backup_can_carry_on(Some(&roomy)), "a file there is cut short");
    }

    /// A file that stopped for good, while the others carry on, keeps the
    /// status light from saying all is well until the recording stops. When
    /// none of the others has anything to write either, the recording stops.
    #[test]
    fn a_file_that_stopped_stays_a_problem() {
        use super::super::RecState;
        use crate::media::mirror::MirrorFile;
        let dir = std::env::temp_dir().join(format!("cutaway-health-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut cfg = Config::default();
        cfg.output.folder = dir.clone();
        let status = Arc::new(Mutex::new(Status::default()));
        let drives = Arc::new(Drives::default());
        let take = Arc::new(Mutex::new(Some(TakeMonitor::new(dir.clone(), None, Vec::new(), drives.clone()))));
        let mut monitor = monitor(cfg, &status, &take);
        let mut tick = || {
            monitor.tick();
            let mut st = status.lock_ok();
            // (This machine's own drive may be filling up: not what's tested.)
            let failed = st.rec_failed.take().filter(|f| f.contains("either drive"));
            (st.health.problems(), failed)
        };
        status.lock_ok().rec = RecState::Recording { since: Instant::now(), folder: dir.clone() };
        let other = MirrorFile::create_on(&dir.join("a"), Some(&dir.join("b")), Some(drives.clone())).unwrap();
        assert_eq!(tick(), (vec![], None));
        drives.file_stopped("Program");
        let said = vec!["Program isn't being recorded any more: it couldn't be saved on either drive".to_string()];
        assert_eq!(tick(), (said.clone(), None));
        assert_eq!(tick(), (said.clone(), None), "still there");
        // Until it's recorded again, in another file.
        drives.file_starts("Program, from 00-01-00");
        assert_eq!(tick(), (vec![], None));
        drives.file_stopped("Program");
        assert_eq!(tick(), (said.clone(), None));
        drives.all_idle();
        assert!(tick().1.is_some_and(|f| f.contains("nothing more was reaching either drive")));
        // Not once Stop was pressed: the files close one after another.
        status.lock_ok().rec = RecState::Finalizing { folder: dir.clone(), step: String::new(), done: 0.0, left_mb: 0 };
        assert_eq!(tick().1, None);
        // The sound's encoder stopped, until it's started again.
        let sound = Arc::new(super::super::parts::SoundFan::default());
        *take.lock_ok() = Some(TakeMonitor::new(dir.clone(), None, Vec::new(), Default::default()).hearing(sound.clone()));
        assert_eq!(tick().0, Vec::<String>::new());
        sound.silent.store(true, Ordering::Relaxed);
        assert_eq!(tick().0, vec!["The video files are getting no sound".to_string()]);
        sound.silent.store(false, Ordering::Relaxed);
        assert_eq!(tick().0, Vec::<String>::new());
        *take.lock_ok() = None;
        assert_eq!(tick(), (vec![], None));
        drop(other);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Files still open for writing count at their size so far, in
    /// subfolders too.
    #[test]
    fn folder_size_counts_files_being_written() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("cutaway-folder-size-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Proxies")).unwrap();
        let mut open = std::fs::File::create(dir.join("Cam 1.mp4")).unwrap();
        open.write_all(&[0; 1000]).unwrap();
        std::fs::write(dir.join("Proxies").join("Cam 1.mp4"), [0; 200]).unwrap();
        assert_eq!(folder_size(&dir), 1200);
        open.write_all(&[0; 500]).unwrap();
        assert_eq!(folder_size(&dir), 1700);
        drop(open);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// No sound: counted from the take's start or the last sound, alerted
    /// once, and again only after the sound came back and went again.
    #[test]
    fn no_sound_alerts_once_and_rearms() {
        let t0 = Instant::now();
        let at = |s: u64| t0 + std::time::Duration::from_secs(s);
        assert_eq!(silent_for(None, None, true, at(100)), None);
        assert_eq!(silent_for(Some(t0), None, false, at(100)), None, "nothing to hear");
        assert_eq!(silent_for(Some(t0), None, true, at(50)), Some(50.0));
        // Sound before the take started doesn't count.
        assert_eq!(silent_for(Some(at(10)), Some(t0), true, at(20)), Some(10.0));
        assert_eq!(silent_for(Some(t0), Some(at(30)), true, at(40)), Some(10.0));

        let mut w = SilenceWatch::default();
        assert!(!w.step(Some(10.0)));
        assert!(w.step(Some(45.0)));
        assert!(!w.step(Some(46.0)));
        assert!(!w.step(Some(600.0)));
        // Sound comes back, then goes again.
        assert!(!w.step(Some(0.0)));
        assert!(!w.step(Some(30.0)));
        assert!(w.step(Some(45.5)));
        // A new take.
        assert!(!w.step(None));
        assert!(w.step(Some(50.0)));

        let h = Health { silent_secs: Some(44.0), ..Default::default() };
        assert!(h.problems().is_empty());
        let h = Health { silent_secs: Some(130.0), ..Default::default() };
        assert_eq!(h.problems(), vec!["Recording: no sound for 2 min".to_string()]);
        // A file whose encoder stopped, for now or for good.
        let h = Health { files: vec![FileHealth { label: "Program".into(), failed: true, ..Default::default() }], ..Default::default() };
        assert_eq!(h.problems(), vec!["Program: not being recorded right now".to_string()]);
        assert_eq!(silent_text(45.9), "45 s");
    }

    /// Headphones that go are said once in the log and on screen, stay in
    /// the status light while they're gone, and are said again when back.
    #[test]
    fn an_output_that_goes_is_said_once() {
        let mut down = HashSet::new();
        let t = |kind| Trouble { why: "Desk phones isn't connected".into(), kind };
        assert_eq!(output_news("Headphones", None, &mut down), None);
        let (level, text, on_screen) = output_news("Headphones", Some(&t(TroubleKind::Lost)), &mut down).unwrap();
        assert_eq!((level, on_screen), (LogLevel::Warning, true));
        assert_eq!(text, "Headphones: the sound stopped (Desk phones isn't connected). It comes back by itself when the device does");
        assert_eq!(output_news("Headphones", Some(&t(TroubleKind::Lost)), &mut down), None);
        assert_eq!(output_news("Headphones", None, &mut down).unwrap().1, "Headphones: the sound is back");
        assert_eq!(output_news("Headphones", None, &mut down), None);
        assert!(!output_news("Caller", Some(&t(TroubleKind::Waiting)), &mut down).unwrap().2, "never there: the log only");
        let h = Health { outputs: vec![("Headphones".into(), "Desk phones isn't connected".into())], ..Default::default() };
        assert_eq!(h.problems(), vec!["Headphones: no sound (Desk phones isn't connected)".to_string()]);
    }

    /// Headphones on "System output" are pulled out and the computer moves the
    /// sound to its speakers: said once, for the status light. Back again is
    /// only noted, and picking another device in Settings says nothing.
    #[test]
    fn sound_that_moves_to_the_speakers_is_said() {
        let mut was = HashMap::new();
        let mut on = |id: u64, device: &str| moved_news("Headphones", (id, device.to_string()), &mut was);
        assert_eq!(on(1, "USB headset"), None);
        assert_eq!(on(1, "USB headset"), None);
        let (level, text) = on(1, "Laptop speakers").unwrap();
        assert_eq!(level, LogLevel::Warning);
        assert!(text.starts_with("Headphones: now playing on Laptop speakers, as the computer's sound output changed"), "{text}");
        assert_eq!(on(1, "Laptop speakers"), None, "once");
        assert_eq!(on(1, "USB headset"), Some((LogLevel::Info, "Headphones: back on USB headset".into())));
        assert_eq!(on(2, "Desk phones"), None, "another output, picked in Settings");
        assert!(on(2, "Laptop speakers").is_some());
    }

    /// Health: no false "0 fps" before there's anything to measure, and
    /// frame trouble counts from the last minute only (numbers audit #3, #17).
    #[test]
    fn health_counts_only_what_it_can_see() {
        let s = SourceHealth { name: "Cam".into(), fps: 0.0, expected_fps: 30, alive: true, measured: false };
        assert!(!s.slow());
        assert!(Health { sources: vec![s.clone()], ..Default::default() }.problems().is_empty());
        assert!(SourceHealth { measured: true, ..s }.slow());

        let mut r = RecentCounts::default();
        assert_eq!(r.push(0.0, 0, 60.0), 0);
        // A bad moment early on...
        assert_eq!(r.push(1.0, 50, 60.0), 50);
        // ...counts while it's recent...
        assert_eq!(r.push(30.0, 50, 60.0), 50);
        // ...and not a minute later.
        for t in 31..=62 {
            r.push(t as f64, 50, 60.0);
        }
        assert_eq!(r.push(63.0, 52, 60.0), 2);
        let f = FileHealth { repeated: 500, recent_repeated: 2, ..Default::default() };
        assert!(!f.repeating());
    }

    #[test]
    fn rate_is_estimated_until_settled() {
        assert_eq!(pick_rate(Some(8e6), 10.0, 2e6), (2e6, false));
        assert_eq!(pick_rate(None, 100.0, 2e6), (2e6, false));
        assert_eq!(pick_rate(Some(8e6), 40.0, 2e6), (8e6, true));
        // A stalled write rate doesn't promise endless time.
        assert_eq!(pick_rate(Some(0.0), 40.0, 2e6), (5e5, true));
    }

    #[test]
    fn estimates_and_formats() {
        let mut cfg = Config::default();
        cfg.sources.push(crate::config::SourceConfig::default());
        cfg.audio.push(crate::config::AudioConfig { channels: 2, ..Default::default() });
        let r = estimate_rate(&cfg, &[(2, true)]);
        // Program + one ISO at ~12 Mbps each, AAC, 24-bit stereo WAV: ~3.3 MB/s.
        assert!(r > 3.0e6 && r < 3.8e6, "{r}");
        // The program without graphics is a second program file.
        cfg.output.clean_program = true;
        let program = encode::record_bitrate_kbps(cfg.output.codec.video_codec(), cfg.output.program_bitrate_kbps, cfg.program.width, cfg.program.height, cfg.program.fps) as f64;
        let with_clean = estimate_rate(&cfg, &[(2, true)]);
        assert_eq!(with_clean - r, (program + cfg.output.audio_bitrate_kbps as f64) * 1000.0 / 8.0);
        assert_eq!(fmt_left(45.0 * 60.0), "45 min");
        assert_eq!(fmt_left(125.0 * 60.0), "2 h 5 min");
        assert_eq!(fmt_left(40.0), "under 1 min");
        let d = DiskStatus { path: PathBuf::new(), free: 412_000_000_000, total: 1_000_000_000_000, rate: 412_000_000_000.0 / (9.0 * 3600.0 + 20.0 * 60.0), measured: false };
        assert_eq!(d.describe(), "412 GB free · 9 h 20 min left");
        assert!(!d.low());
        assert!(DiskStatus { rate: 412_000_000_000.0 / (20.0 * 60.0), ..d.clone() }.low());
        assert_eq!(DiskStatus { rate: 0.0, ..d }.describe(), "412 GB free");
        assert!(disk_space(Path::new("/tmp/does/not/exist/yet")).is_some_and(|(f, t)| f <= t && t > 0));
    }

    #[test]
    fn a_page_asks_a_drive_for_its_space_only_now_and_then() {
        let start = Instant::now();
        let asked = std::cell::Cell::new(0);
        let mut kept = SpaceKept::new();
        let mut at = |folder: &str, after: f32| {
            kept_space(&mut kept, Path::new(folder), || start + Duration::from_secs_f32(after), || {
                asked.set(asked.get() + 1);
                Some((asked.get(), 100))
            })
        };
        // Frame after frame, one question.
        assert_eq!((at("/a", 0.0), at("/a", 0.1), at("/a", 4.9)), (Some((1, 100)), Some((1, 100)), Some((1, 100))));
        // Another folder may be on another drive.
        assert_eq!((at("/b", 4.9), at("/a", 4.95)), (Some((2, 100)), Some((1, 100))));
        assert_eq!(at("/a", 5.1), Some((3, 100)), "asked again after a while");
        // A drive that isn't there is only asked now and then too.
        let mut gone = SpaceKept::new();
        assert_eq!(kept_space(&mut gone, Path::new("/x"), || start, || None), None);
        assert_eq!(kept_space(&mut gone, Path::new("/x"), || start, || panic!("asked again")), None);
    }
}
