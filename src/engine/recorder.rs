//! Recording a take: one file per source, the program, and WAVs.
//!
//! Every file shares one start time T0, aligned to the program's frame grid:
//! program frames start exactly at 0, each source is re-timed onto a
//! constant frame rate from T0, and audio is cut at the exact sample.
//!
//! ```text
//! source slot ─► retimer ─► encoder ─┐
//! program tap ─────────────► encoder ─┼─► MP4 writer (one per file)
//! program mix ─► AAC ─────────────────┘   (audio shared by every file)
//! input raw ───► WAV writer
//! ```

use crate::util::LockExt;
use super::encode::{AudioEncoder, Purpose, VideoSettings};
use super::parts::{Encoding, Picture, SoundFan, TakeFiles};
use super::{LogLevel, Status};
use crate::media::mirror::Drives;
use crate::media::mp4::{Brand, Mp4Writer};
use crate::media::wav::{Bext, SampleFormat, WavWriter};
use crate::media::{AudioBlock, AudioConfig, Ns, VideoFrame, VideoPacket, AAC_FRAME, NS_PER_SEC};
use anyhow::{anyhow, Result};
use crossbeam_channel::{Receiver, RecvTimeoutError};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

#[derive(Debug, Default, Clone)]
pub struct TakeReport {
    pub folder: PathBuf,
    pub files: Vec<(PathBuf, u64)>,
    pub problems: Vec<String>,
    pub duration: Duration,
    /// Markers (seconds into the take, name), for chapters.
    pub markers: Vec<(f64, String)>,
    /// Wall-clock time of the take's first frame (dates in titles and notes).
    pub recorded_at: Option<chrono::DateTime<chrono::Local>>,
    /// The podcast copy is still being made (uploads wait for it).
    pub podcast_pending: bool,
    /// The podcast copy, once made.
    pub podcast: Option<PathBuf>,
}

/// A marker dropped during a take (time from the start of the files).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Marker {
    pub at: Ns,
    pub name: String,
    /// The scene on air at the time.
    pub scene: String,
    /// Left by a saved clip: on the editing timelines, not a chapter.
    pub clip: bool,
}

pub type Markers = Arc<Mutex<Vec<Marker>>>;

/// What every file of a take shares.
#[derive(Clone)]
pub struct FileOpts {
    /// The take's folder (files may sit in subfolders of it).
    pub take_folder: PathBuf,
    /// Folder for a second copy of every file (a backup drive).
    pub backup_folder: Option<PathBuf>,
    /// Time of day at the first frame, in seconds since midnight.
    pub tc_seconds: Option<f64>,
    /// Date and time of the first frame, for broadcast WAV ("YYYY-MM-DD", "HH:MM:SS").
    pub tc_date: (String, String),
    pub markers: Markers,
    /// Where this file starts in the take (0, or later for a camera that
    /// joined or came back mid-take): its chapters count from there.
    pub starts_at: Ns,
    /// How the take's two drives are doing (which copies stopped).
    pub drives: Arc<Drives>,
}

/// A file's chapters from the take's markers (clips aren't chapters): the
/// ones from `starts_at` on, timed from the file's own start.
pub fn file_chapters(markers: &[Marker], starts_at: Ns) -> Vec<(Ns, String)> {
    markers.iter().filter(|m| !m.clip && m.at >= starts_at).map(|m| (m.at - starts_at, m.name.clone())).collect()
}

impl FileOpts {
    /// Where the backup copy of `path` goes (same place inside the take).
    pub fn backup_for(&self, path: &std::path::Path) -> Option<PathBuf> {
        let rel = path.strip_prefix(&self.take_folder).ok().map(|r| r.to_path_buf()).or_else(|| path.file_name().map(PathBuf::from))?;
        Some(self.backup_folder.as_ref()?.join(rel))
    }
}

/// A small H.264 copy made alongside a video file.
pub struct ProxyJob {
    pub settings: VideoSettings,
    /// Shrink by this whole factor.
    pub factor: u32,
}

/// Whole factor that brings `width` down to at most `target`.
pub fn proxy_factor(width: u32, target: u32) -> u32 {
    width.div_ceil(target.max(160)).max(1)
}

/// Timecode start frame for a file at `fps`.
pub fn tc_frame(seconds: f64, fps: u32) -> u32 {
    (seconds * fps as f64).round() as u32
}

/// (Pictures and their end are timed from the file's own start, sound from
/// the start of the take: every file gets the same.)
#[derive(Clone)]
pub enum MuxMsg {
    Video(VideoPacket),
    /// The video ended before the take did (its source left the show): the
    /// file ends there, audio included.
    VideoEnd(Ns),
    /// The same, and the file is finished as soon as it has its sound (its
    /// encoder failed, and another file carries on from here).
    Done(Ns),
    Audio(Ns, Arc<Vec<u8>>),
    /// The audio's real length (its last frame is padded).
    AudioEnd(Ns),
    /// An extra audio track (one input on its own), by number.
    Track(usize, Ns, Arc<Vec<u8>>),
    TrackEnd(usize, Ns),
}

/// How much sound from before a file's first picture is kept in memory;
/// older sound waits in a temporary file beside it.
const EARLY_KEPT: Ns = 2 * NS_PER_SEC;

/// What a temporary file of early sound is called after (".early.tmp").
pub const EARLY_SUFFIX: &str = ".early.tmp";

/// Sound (the mix, `None`, or input track `k`) that comes before a file's
/// first picture: a camera or phone that joins late still gets all of it,
/// without holding the take's sound in memory meanwhile (one that never
/// arrives would hold all of it, for no file). The last few seconds stay in
/// memory, older packets go to a temporary file. The file is removed once
/// it's been played back, and whenever this is dropped (no picture came, an
/// error).
struct EarlySound {
    path: PathBuf,
    spill: Option<std::io::BufWriter<std::fs::File>>,
    /// Writing to the file failed: the rest stays in memory, as it used to.
    spill_failed: bool,
    mem: VecDeque<(Option<usize>, Ns, Arc<Vec<u8>>)>,
}

impl EarlySound {
    fn new(file: &std::path::Path) -> Self {
        let name = format!("{}{EARLY_SUFFIX}", file.file_name().unwrap_or_default().to_string_lossy());
        EarlySound { path: file.with_file_name(name), spill: None, spill_failed: false, mem: VecDeque::new() }
    }

    fn push(&mut self, track: Option<usize>, t: Ns, d: Arc<Vec<u8>>) {
        self.mem.push_back((track, t, d));
        while !self.spill_failed && self.mem.front().is_some_and(|(_, f, _)| *f < t - EARLY_KEPT) {
            let (k, f, d) = self.mem.pop_front().unwrap();
            if let Err(e) = self.spill_one(k, f, &d) {
                eprintln!("{}: couldn't keep early sound on disk ({e}); keeping it in memory", self.path.display());
                self.spill_failed = true;
                self.mem.push_front((k, f, d));
            }
        }
    }

    fn spill_one(&mut self, k: Option<usize>, t: Ns, d: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        if self.spill.is_none() {
            self.spill = Some(std::io::BufWriter::new(std::fs::File::create(&self.path)?));
        }
        let w = self.spill.as_mut().unwrap();
        // (track + 1, 0 for the mix), time, length, bytes.
        let k = k.map_or(0, |k| k as u32 + 1);
        w.write_all(&k.to_le_bytes())?;
        w.write_all(&t.to_le_bytes())?;
        w.write_all(&(d.len() as u32).to_le_bytes())?;
        w.write_all(d)
    }

    /// Everything kept, oldest first (the file, then memory); the file goes.
    /// False when the file couldn't be read back (its drive failed): the rest
    /// is there all the same.
    fn replay(&mut self, mut out: impl FnMut(Option<usize>, Ns, &[u8]) -> Result<()>) -> Result<bool> {
        let mut all = true;
        if let Some(mut w) = self.spill.take() {
            use std::io::{Read, Write};
            all = w.flush().is_ok();
            drop(w);
            let spilled = std::fs::File::open(&self.path);
            all &= spilled.is_ok();
            let mut r = std::io::BufReader::new(spilled.map_or(Box::new(std::io::empty()) as Box<dyn Read>, |f| Box::new(f)));
            let mut head = [0u8; 16];
            // (A record cut short by a failed write ends it.)
            while r.read_exact(&mut head).is_ok() {
                let k = u32::from_le_bytes(head[..4].try_into().unwrap());
                let t = Ns::from_le_bytes(head[4..12].try_into().unwrap());
                let mut d = vec![0u8; u32::from_le_bytes(head[12..].try_into().unwrap()) as usize];
                if r.read_exact(&mut d).is_err() {
                    break;
                }
                out(k.checked_sub(1).map(|k| k as usize), t, &d)?;
            }
            drop(r);
            let _ = std::fs::remove_file(&self.path);
        }
        for (k, t, d) in self.mem.drain(..) {
            out(k, t, &d)?;
        }
        Ok(all)
    }
}

impl Drop for EarlySound {
    fn drop(&mut self) {
        if self.spill.take().is_some() || self.path.exists() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// A file's writer this far behind the recording (seconds): the drive
/// can't keep up, and what's waiting piles up in memory. Said at once,
/// and again each time it doubles.
const LAG_WARN: f64 = 10.0;

/// How far a file's writer is behind what's being recorded: the time since
/// its first picture against how far into the file it has got. The
/// smallest difference seen is the encoder's own delay, so only what grows
/// on top of that counts.
#[derive(Default)]
pub struct WriteLag {
    first: Option<(std::time::Instant, Ns)>,
    base: Option<f64>,
    /// The furthest behind it has been (seconds).
    pub worst: f64,
    warned: f64,
}

impl WriteLag {
    /// A picture at `dts` is being written at `now`. Returns how far
    /// behind it is (seconds) when that's newly worth a warning.
    pub fn update(&mut self, now: std::time::Instant, dts: Ns) -> Option<f64> {
        let (t0, d0) = *self.first.get_or_insert((now, dts));
        let lag = now.saturating_duration_since(t0).as_secs_f64() - (dts - d0) as f64 / NS_PER_SEC as f64;
        let base = self.base.map_or(lag, |b| b.min(lag));
        self.base = Some(base);
        let behind = lag - base;
        self.worst = self.worst.max(behind);
        let next = if self.warned == 0.0 { LAG_WARN } else { self.warned * 2.0 };
        (behind >= next).then(|| {
            self.warned = behind;
            behind
        })
    }
}

/// The longest a file that's done waits for the last of its sound.
const SOUND_WAIT: Duration = Duration::from_secs(10);

/// Writes one MP4/MOV; created when the first video packet arrives (its
/// decoder configuration is needed for the header).
#[allow(clippy::too_many_arguments)]
pub fn spawn_mp4(
    path: PathBuf,
    brand: Brand,
    fps: u32,
    audio: Option<AudioConfig>,
    tracks: Vec<(String, AudioConfig)>,
    rx: Receiver<MuxMsg>,
    status: Arc<Mutex<Status>>,
    label: String,
    opts: FileOpts,
) -> JoinHandle<Result<Written>> {
    std::thread::Builder::new()
        .name(format!("write {label}"))
        .spawn(move || {
            let backup = opts.backup_for(&path);
            let report_backup = |w: &mut Mp4Writer| {
                if let Some(e) = w.take_backup_error() {
                    status.lock_ok().push(LogLevel::Warning, format!("{label}: {e}. The main recording continues."));
                }
            };
            let mut writer: Option<(Mp4Writer, usize, Option<usize>)> = None;
            let mut early = EarlySound::new(&path);
            let mut track_ids: Vec<usize> = Vec::new();
            let mut track_ends: Vec<(usize, Ns)> = Vec::new();
            let mut failed: Option<anyhow::Error> = None;
            let mut audio_end = None;
            let mut video_end: Option<Ns> = None;
            let mut lag = WriteLag::default();
            let folder = path.parent().map(|p| p.display().to_string()).unwrap_or_default();
            // Sound from before the file's start isn't in it. At its end, the
            // sound comes later than its time by what its encoder adds in
            // front, so that much more is taken (and trimmed again below).
            let base = opts.starts_at;
            let late = |a: &Option<AudioConfig>| a.as_ref().map_or(0, |a| a.priming as i64 * NS_PER_SEC / a.rate.max(1) as i64);
            let past = |video_end: Option<Ns>, t: Ns| video_end.is_some_and(|end| t >= end + late(&audio));
            // Once it's done: until when it waits for its sound, and which of
            // it (the mix, each track) has all come.
            let mut done: Option<std::time::Instant> = None;
            let mut heard = vec![false; if audio.is_some() { 1 + tracks.len() } else { 0 }];
            while done.is_none() || heard.contains(&false) {
                let msg = match done {
                    None => rx.recv().ok(),
                    Some(until) => rx.recv_deadline(until).ok(),
                };
                let Some(msg) = msg else { break };
                if failed.is_some() {
                    if matches!(msg, MuxMsg::Done(_)) {
                        break;
                    }
                    continue; // keep draining so producers never block
                }
                // (A bug here fails the file, as a write error does, rather
                // than leaving the encoder sending into nowhere.)
                let r = crate::util::guard("writing the file", || -> Result<()> {
                    match msg {
                        MuxMsg::Video(p) => {
                            if writer.is_none() {
                                let mut w = Mp4Writer::create_on(&path, backup.as_deref(), Some(opts.drives.clone()), brand)?;
                                report_backup(&mut w);
                                let v = w.add_video(&p.config, fps);
                                let a = audio.as_ref().map(|a| w.add_audio(a));
                                if let (Some(a), false) = (a, tracks.is_empty()) {
                                    // The mix plays; each input is an alternative track editors see.
                                    w.set_track_info(a, "Mix", true, 1);
                                    for (name, cfg) in &tracks {
                                        let t = w.add_audio(cfg);
                                        w.set_track_info(t, name, false, 1);
                                        track_ids.push(t);
                                    }
                                }
                                if let Some(secs) = opts.tc_seconds {
                                    w.set_timecode(fps, tc_frame(secs, fps));
                                }
                                writer = Some((w, v, a));
                            }
                            let (w, v, a) = writer.as_mut().unwrap();
                            let kept = early.replay(|k, t, d| {
                                let id = match k {
                                    None => *a,
                                    Some(k) => track_ids.get(k).copied(),
                                };
                                match id {
                                    Some(id) => w.write(id, t, d, true),
                                    None => Ok(()),
                                }
                            })?;
                            if !kept {
                                status.lock_ok().push(LogLevel::Warning, format!("{label}: the sound from before its first picture couldn't be read back, so this file starts without it"));
                            }
                            w.write(*v, p.dts, &p.data, p.keyframe)?;
                            if p.keyframe {
                                report_backup(w);
                            }
                            // Nothing is dropped from the file: what's waiting
                            // stays in memory, so it's said long before that
                            // matters.
                            if let Some(behind) = lag.update(std::time::Instant::now(), p.dts) {
                                status.lock_ok().push(
                                    LogLevel::Warning,
                                    format!("{label}: the drive ({folder}) can't keep up. The file is {behind:.0} s behind and the rest is waiting in memory. Record to a faster drive, or turn off proxies or some files."),
                                );
                            }
                        }
                        MuxMsg::Audio(t, _) | MuxMsg::Track(_, t, _) if t < base => {}
                        MuxMsg::Audio(t, _) if past(video_end, t - base) => heard.iter_mut().take(1).for_each(|h| *h = true),
                        MuxMsg::Track(k, t, _) if past(video_end, t - base) => heard.iter_mut().skip(1 + k).take(1).for_each(|h| *h = true),
                        MuxMsg::Audio(t, d) => match writer.as_mut() {
                            Some((w, _, Some(a))) => w.write(*a, t - base, &d, true)?,
                            Some(_) => {}
                            None if audio.is_some() => early.push(None, t - base, d),
                            None => {}
                        },
                        MuxMsg::AudioEnd(ns) => {
                            audio_end = Some(ns - base);
                            heard.iter_mut().take(1).for_each(|h| *h = true);
                        }
                        MuxMsg::VideoEnd(ns) => video_end = Some(ns),
                        MuxMsg::Done(ns) => {
                            video_end = Some(ns);
                            done = Some(std::time::Instant::now() + SOUND_WAIT);
                        }
                        MuxMsg::Track(k, t, d) => match writer.as_mut() {
                            Some((w, ..)) => {
                                if let Some(&id) = track_ids.get(k) {
                                    w.write(id, t - base, &d, true)?;
                                }
                            }
                            None if audio.is_some() && k < tracks.len() => early.push(Some(k), t - base, d),
                            None => {}
                        },
                        MuxMsg::TrackEnd(k, ns) => {
                            track_ends.push((k, ns - base));
                            heard.iter_mut().skip(1 + k).take(1).for_each(|h| *h = true);
                        }
                    }
                    Ok(())
                });
                if let Err(e) = r {
                    if let Some((w, ..)) = &writer {
                        w.stopped_for_good();
                    }
                    writing_failed(&status, &opts, &label, &e);
                    failed = Some(e);
                }
            }
            drop(rx);
            let Some((mut w, _, a)) = writer else {
                return Err(failed.unwrap_or_else(|| anyhow!("{label}: no video arrived, so no file was written")));
            };
            let chapters = file_chapters(&opts.markers.lock_ok(), opts.starts_at);
            // The backup copy, once its writing has ended: one that isn't
            // finished like the main file is mended as far as it goes, and
            // noted if it stopped. `whole`: how long it plays when it is.
            let end_backup = |mut w: Mp4Writer, whole: Option<f64>| -> Copy {
                let (ended, alone) = (w.end_backup(), w.main_stopped());
                if let Some(e) = w.take_backup_error() {
                    status.lock_ok().push(LogLevel::Warning, format!("{label}: {e}. The backup copy of this file is incomplete."));
                }
                drop(w);
                let Some(b) = &backup else { return Copy { plays: None, short: false } };
                let short = opts.drives.short_backups().contains(&path);
                let plays = match whole.filter(|_| !short) {
                    Some(secs) => Some(secs),
                    None if ended => mend_copy(&opts, b, &chapters, true),
                    // (Still being written, by a drive that hangs: left alone.)
                    None => None,
                };
                // (One that carried on alone and waits to be mended isn't short:
                // it goes further than the main file.)
                if plays.is_none() && !(alone && opts.drives.unmended().contains(b)) {
                    opts.drives.backup_short(&path);
                }
                Copy { plays, short }
            };
            if let Some(e) = failed {
                // A write failed, so what's on the drive isn't what the writer
                // has in its index: never finish it with that. It's mended from
                // what did arrive, the way the rescue would.
                let alone = w.main_stopped();
                let copy = end_backup(w, None);
                let main = mend_copy(&opts, &path, &chapters, false);
                opts.drives.file_ended(&path, main, copy.plays);
                let size = std::fs::metadata(if main.is_none() && alone { backup.as_deref().unwrap_or(&path) } else { &path }).map(|m| m.len()).unwrap_or(0);
                return match (main, copy.plays) {
                    // (The main drive had stopped: which copy to use, and how
                    // far it goes, is said once for the whole take.)
                    (Some(_), _) | (_, Some(_)) if alone => Ok(Written { path, size, problem: Some(format!("{label}: {e:#}")) }),
                    (Some(_), _) => Ok(Written { path, size, problem: Some(format!("{label}: {e:#}. The file was repaired and plays up to there")) }),
                    (None, _) => Err(anyhow!("{label}: {e:#}. The file couldn't be repaired, so it may not open{}", copy.note())),
                };
            }
            let audio_end = match (audio_end, video_end) {
                (Some(a), Some(v)) => Some(a.min(v)),
                (a, v) => a.or(v),
            };
            if let (Some(a), Some(ns)) = (a, audio_end) {
                w.set_duration(a, ns);
            }
            for (k, &id) in track_ids.iter().enumerate() {
                let end = track_ends.iter().find(|e| e.0 == k).map(|e| e.1);
                if let Some(ns) = end.into_iter().chain(video_end).min() {
                    w.set_duration(id, ns);
                }
            }
            w.set_chapters(chapters.clone());
            report_backup(&mut w);
            let slow = (lag.worst >= LAG_WARN).then(|| format!("{label}: the drive couldn't keep up and the file fell up to {:.0} s behind while recording (nothing was lost)", lag.worst));
            let closed = w.close();
            let whole = closed.is_ok().then(|| w.seconds());
            let alone = w.main_stopped();
            let copy = end_backup(w, whole);
            // (The main file as it was when its drive stopped, or when its end
            // couldn't be written: mended.)
            let main = whole.filter(|_| !alone).or_else(|| mend_copy(&opts, &path, &chapters, false));
            opts.drives.file_ended(&path, main, copy.plays);
            match (closed, main) {
                (Ok(size), _) => Ok(Written { path, size, problem: slow }),
                (Err(e), Some(_)) => {
                    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                    Ok(Written { path, size, problem: Some(format!("{label}: couldn't finish the file ({e:#}); it was repaired instead")) })
                }
                (Err(e), None) => Err(anyhow!("{label}: couldn't finish the file ({e:#}), and it couldn't be repaired, so it may not open{}", copy.note())),
            }
        })
        .expect("thread")
}

/// A file can't be written any more, on either drive. That stops the
/// recording, unless other files are safe on the backup drive (this one's
/// backup had stopped before): then it's said, and they carry on.
fn writing_failed(status: &Mutex<Status>, opts: &FileOpts, label: &str, e: &anyhow::Error) {
    let msg = format!("{label}: {e:#}");
    let mut st = status.lock_ok();
    st.push(LogLevel::Error, format!("Recording {msg}"));
    opts.drives.file_stopped(label);
    if opts.drives.others_go_on() {
        st.alerts.push(format!("{label} has stopped recording ({e:#}). The other files carry on."));
    } else {
        st.rec_failed = Some(msg);
    }
}

/// A video file once its writer is done: where, how big, and what went
/// wrong on the way (it still plays).
#[derive(Debug)]
pub struct Written {
    pub path: PathBuf,
    pub size: u64,
    pub problem: Option<String>,
}

/// Turns a file left in its "while recording" form into an ordinary one
/// (as the rescue does), with its chapters. How long it plays, once there's
/// something in it and its index is found again from the drive; None when
/// there's nothing to play. An error: it couldn't be written (no room?), so
/// it may still be mended later.
fn mend(path: &std::path::Path, chapters: &[(Ns, String)], beat: &AtomicU64) -> Result<Option<f64>> {
    use crate::media::mp4::{duration_secs, recover_counting, Recovery};
    Ok(match crate::util::guard("mending the file", || recover_counting(path, chapters, beat))? {
        Recovery::Recovered { seconds } => duration_secs(path).filter(|_| seconds > 0.0),
        Recovery::AlreadyComplete => duration_secs(path),
        Recovery::NotRecoverable => None,
    })
}

/// The longest a drive may go without getting on with mending a file.
const MEND_STALLED: Duration = Duration::from_secs(300);

/// `mend` for one copy of a take's file, on the main drive or the backup's
/// (which may have stopped answering). One that couldn't be mended yet is
/// noted, for the next start to try again.
fn mend_copy(opts: &FileOpts, path: &std::path::Path, chapters: &[(Ns, String)], backup: bool) -> Option<f64> {
    let (p, chapters) = (path.to_path_buf(), chapters.to_vec());
    let limit = MEND_STALLED.min(opts.drives.patience * 5);
    match opts.drives.ask_long(backup, limit, move |beat| p.exists().then(|| mend(&p, &chapters, beat)))?? {
        Ok(plays) => plays,
        Err(_) => {
            opts.drives.couldnt_mend(path);
            None
        }
    }
}

/// How a file's backup copy ended up: how long it plays, and whether it
/// stopped before the file did.
struct Copy {
    plays: Option<f64>,
    short: bool,
}

impl Copy {
    /// For a file that couldn't be repaired: whether this can stand in.
    fn note(&self) -> &'static str {
        match self {
            Copy { plays: Some(_), short: false } => ". Its backup copy plays: use that one",
            Copy { plays: Some(_), short: true } => ". Its backup copy plays as far as it goes: use that one",
            Copy { plays: None, .. } => " in every editor",
        }
    }
}

/// How long a WAV of a take plays, once its sizes are put right (its writer
/// may have stopped part way).
fn mend_wav(opts: &FileOpts, path: &std::path::Path, backup: bool) -> Option<f64> {
    let p = path.to_path_buf();
    opts.drives.ask(backup, move || {
        let _ = crate::util::guard("mending the file", || crate::media::wav::repair(&p));
        crate::media::wav::WavReader::open(&p).ok().map(|r| r.frames as f64 / r.rate.max(1) as f64)
    })?
}

/// The longest an encoder or WAV writer sleeps with nothing due.
const IDLE_WAKE: Ns = 250_000_000;

/// How long a source must have sent nothing before its file is filled,
/// and how far behind the source's own pace the filling stays, so its
/// next frame never lands in a slot already filled.
const GAP_MARGIN: Ns = NS_PER_SEC;

/// Puts a source's frames onto a constant frame rate starting at T0:
/// repeats a frame when the source skips, drops extras when it's fast.
pub struct Retimer {
    t0: Ns,
    fps: u32,
    delay: Ns,
    next: i64,
    last: Option<VideoFrame>,
    /// When the last frame was taken in, and where the frames ended then.
    heard: Option<(Ns, Ns)>,
    /// Slots filled by repeating a picture (the source skipped).
    pub repeated: u64,
    /// Pictures that arrived for an already-filled slot.
    pub dropped: u64,
    /// The first picture may start the file later than T0.
    late: bool,
}

impl Retimer {
    pub fn new(t0: Ns, fps: u32, delay: Ns) -> Self {
        Retimer { t0, fps: fps.max(1), delay, next: 0, last: None, heard: None, repeated: 0, dropped: 0, late: false }
    }

    /// For a source: when its first picture comes well after T0 (it was
    /// unplugged, or still off), its frames start there. Filling all that
    /// time with one picture would keep the encoder busy for minutes, with
    /// live pictures thrown away meanwhile.
    pub fn from_first_picture(mut self) -> Self {
        self.late = true;
        self
    }

    /// For a source that restarted during the recording: until its first
    /// picture comes, its new file shows the last one it had (`now` on the
    /// clock `heard` uses), as the time passes.
    pub fn holding(mut self, picture: VideoFrame, now: Ns) -> Self {
        self.last = Some(picture);
        self.heard(now);
        self
    }

    pub fn slot_time(&self, k: i64) -> Ns {
        k * NS_PER_SEC / self.fps as i64
    }

    /// Frames to encode, with their output times.
    pub fn push(&mut self, frame: VideoFrame) -> Vec<(Ns, VideoFrame)> {
        let rel = frame.pts + self.delay - self.t0;
        let k = (rel as i128 * self.fps as i128 + NS_PER_SEC as i128 / 2).div_euclid(NS_PER_SEC as i128) as i64;
        let mut out = Vec::new();
        if k < self.next {
            // Belongs to a slot that's already filled (or is from before
            // the start): it's just the current picture now.
            if k >= 0 {
                self.dropped += 1;
            }
            self.last = Some(frame);
            return out;
        }
        if self.late && self.next == 0 && self.last.is_none() && self.slot_time(k) > super::parts::FILL {
            self.next = k;
        }
        // Slots the source skipped repeat the previous picture (or this one,
        // at the very start).
        while self.next < k {
            let f = self.last.clone().unwrap_or_else(|| frame.clone());
            out.push((self.slot_time(self.next), f));
            self.next += 1;
            self.repeated += 1;
        }
        out.push((self.slot_time(self.next), frame.clone()));
        self.next += 1;
        self.last = Some(frame);
        out
    }

    /// Where the frames so far end (relative to T0).
    pub fn end(&self) -> Ns {
        self.slot_time(self.next)
    }

    /// A frame was just taken in (`now` is the clock, any base).
    pub fn heard(&mut self, now: Ns) {
        self.heard = Some((now, self.end()));
    }

    /// Nothing has come for a while (`now` on the clock `heard` used): the
    /// file carries on from where the source was, at the clock's pace, a
    /// second behind, repeating the last picture (counted as repeated). A
    /// source that runs behind the clock (a jitter buffer, a delay) keeps
    /// that lag, so its frames still land in their own slots when it's back.
    pub fn fill_gap(&mut self, now: Ns) -> Vec<(Ns, VideoFrame)> {
        let Some((at, end)) = self.heard else { return Vec::new() };
        let quiet = now - at;
        let to = end + quiet - GAP_MARGIN;
        if self.last.is_none() || quiet <= GAP_MARGIN || to <= self.end() {
            return Vec::new();
        }
        let out = self.finish(to);
        self.repeated += out.len() as u64;
        out
    }

    /// Repeat the last frame up to `end` (relative to T0).
    pub fn finish(&mut self, end: Ns) -> Vec<(Ns, VideoFrame)> {
        let mut out = Vec::new();
        if let Some(f) = &self.last {
            while self.slot_time(self.next) < end {
                out.push((self.slot_time(self.next), f.clone()));
                self.next += 1;
            }
        }
        out
    }
}

/// Live figures for one recorded video file (shown in the health panel).
#[derive(Default)]
pub struct VideoStats {
    pub encoded: AtomicU64,
    pub repeated: AtomicU64,
    pub dropped: AtomicU64,
    /// Pictures of the wrong size (the device changed mode) replaced by the
    /// previous one.
    pub resized: AtomicU64,
    /// Frames waiting to be encoded.
    pub backlog: AtomicU64,
    pub failed: AtomicBool,
}

/// Encodes one picture's frames for its files (see `parts`). With a retimer,
/// each slot of its frame grid gets exactly one frame (raw captured frames
/// for a source; the program's frames, which are on the grid already but can
/// have gaps); without, frames are written at their own times.
#[allow(clippy::too_many_arguments)]
pub fn spawn_video(
    picture: Arc<Picture>,
    files: Arc<TakeFiles>,
    rx: Receiver<VideoFrame>,
    settings: VideoSettings,
    mut retimer: Option<Retimer>,
    t0: Ns,
    t1: Arc<AtomicI64>,
    stats: Arc<VideoStats>,
    proxy: Option<ProxyJob>,
) -> JoinHandle<Result<()>> {
    std::thread::Builder::new()
        .name(format!("encode {}", picture.label))
        .spawn(move || {
            let mut enc = Encoding::new(files, picture, settings, proxy, stats.clone());
            // Frames are encoded once their time has come: a delayed source
            // delivers frames ahead of the program, and a frame past the
            // end of the take (decided when Stop is pressed) must not get in.
            let mut held: VecDeque<(Ns, VideoFrame)> = VecDeque::new();
            let mut open = true;
            while open || !held.is_empty() {
                // Asleep until the next frame comes or the held one is due
                // (no polling: there can be ten of these threads in a take).
                let wait = held.front().map_or(IDLE_WAKE, |(pts, _)| (t0 + pts - crate::media::clock::now()).clamp(0, IDLE_WAKE));
                match rx.recv_timeout(Duration::from_nanos(wait as u64)) {
                    Ok(frame) => match retimer.as_mut() {
                        Some(r) => {
                            held.extend(r.push(frame));
                            r.heard(crate::media::clock::now());
                        }
                        None => held.push_back((frame.pts - t0, frame)),
                    },
                    // Nothing waiting: a source that went quiet (unplugged,
                    // no signal) has its file repeat the last picture as the
                    // time passes, not all at once when it comes back.
                    Err(RecvTimeoutError::Timeout) => {
                        if let Some(r) = retimer.as_mut() {
                            held.extend(r.fill_gap(crate::media::clock::now()));
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => open = false,
                }
                let now = crate::media::clock::now();
                let end = t1.load(Ordering::Relaxed);
                while let Some((pts, _)) = held.front() {
                    if open && t0 + pts > now {
                        break;
                    }
                    let (pts, f) = held.pop_front().unwrap();
                    if t0 + pts < end {
                        // (Not started again once Stop was pressed.)
                        enc.frame(&f, pts, open && end == i64::MAX);
                    }
                }
                if let Some(r) = &retimer {
                    stats.repeated.store(r.repeated, Ordering::Relaxed);
                    stats.dropped.store(r.dropped, Ordering::Relaxed);
                }
                stats.backlog.store((held.len() + rx.len()) as u64, Ordering::Relaxed);
            }
            // Frames stopped coming before the take's end was decided: the
            // source left the show, and its file ends here.
            let left = t1.load(Ordering::Relaxed) > crate::media::clock::now();
            let mut left_at = None;
            if let Some(r) = retimer.as_mut() {
                let end = if left { crate::media::clock::now() } else { t1.load(Ordering::Relaxed) } - t0;
                for (pts, f) in r.finish(end) {
                    enc.frame(&f, pts, false);
                }
                left_at = left.then(|| r.end());
            }
            enc.finish(left_at)
        })
        .expect("thread")
}

/// Sample range of `block` that falls in [t0, t1).
pub fn trim(block: &AudioBlock, t0: Ns, t1: Ns) -> std::ops::Range<usize> {
    let frames = block.frames();
    let to_frames = |ns: Ns| ((ns as i128 * block.rate as i128 + NS_PER_SEC as i128 / 2) / NS_PER_SEC as i128) as i64;
    let start = to_frames(t0 - block.pts).clamp(0, frames as i64) as usize;
    let end = to_frames(t1 - block.pts).clamp(0, frames as i64) as usize;
    start..end.max(start)
}

/// Encodes a mix once and hands the frames to every file: the program
/// mix (`track` None), or one input for its own track (stereo blocks in;
/// `mono`: both sides are the same, so one channel is kept). `make` gives another encoder like `aac`,
/// for when it fails.
#[allow(clippy::too_many_arguments)]
pub fn spawn_audio(
    name: String,
    rx: Receiver<AudioBlock>,
    t0: Ns,
    t1: Arc<AtomicI64>,
    aac: Box<dyn AudioEncoder>,
    make: MakeSound,
    files: Arc<TakeFiles>,
    track: Option<usize>,
    mono: bool,
    status: Arc<Mutex<Status>>,
) -> JoinHandle<Result<()>> {
    std::thread::Builder::new()
        .name("encode audio".into())
        .spawn(move || {
            let cfg = aac.config();
            let rate = cfg.rate as i64;
            let fan: Arc<SoundFan> = files.sound.clone();
            let mut cursor = AudioCursor::new(t0, cfg.rate, if mono { 2 } else { cfg.channels as usize });
            let mut enc = SoundEncoding::new(name, aac, make, status, track.is_none(), fan.clone());
            let mut one = OneChannel::default();
            let mut n = 0i64;
            let mut send = |frames: Vec<Vec<u8>>| {
                for f in frames {
                    let t = n * AAC_FRAME as i64 * NS_PER_SEC / rate;
                    let d = Arc::new(f);
                    fan.send(t, match track {
                        None => MuxMsg::Audio(t, d),
                        Some(k) => MuxMsg::Track(k, t, d),
                    });
                    n += 1;
                }
            };
            for b in rx.iter() {
                let samples = cursor.take(&b, t1.load(Ordering::Relaxed));
                if !samples.is_empty() {
                    let samples = if mono { one.take(&samples) } else { samples };
                    send(enc.push(samples));
                }
            }
            let (last, result) = enc.finish();
            send(last);
            let end = cursor.position_ns();
            fan.end(match track {
                None => MuxMsg::AudioEnd(end),
                Some(k) => MuxMsg::TrackEnd(k, end),
            });
            if let (Some(p), Ok(())) = (enc.note(), &result) {
                files.problem(p);
            }
            result
        })
        .expect("thread")
}

/// Stereo that was the same on both sides when the recording started, as one
/// channel. A mic put in the middle can be put back during it (Undo): its
/// voice is then on one side only, either one. That's the side that's taken,
/// so the track goes on just as loud.
#[derive(Default)]
struct OneChannel {
    side: usize,
    /// How much sound each side has had since they differed.
    heard: [f64; 2],
}

impl OneChannel {
    fn take(&mut self, stereo: &[f32]) -> Vec<f32> {
        let first = self.heard == [0.0; 2];
        for f in stereo.chunks_exact(2).filter(|f| f[0] != f[1]) {
            self.heard[0] += (f[0] * f[0]) as f64;
            self.heard[1] += (f[1] * f[1]) as f64;
        }
        // (After that only for one that's clearly louder, so it doesn't go
        // back and forth.)
        let other = 1 - self.side;
        if self.heard[other] > self.heard[self.side] * if first { 1.0 } else { 4.0 } {
            self.side = other;
        }
        stereo.chunks_exact(2).map(|f| f[self.side]).collect()
    }
}

/// Makes a sound encoder like the one before.
pub type MakeSound = Box<dyn Fn() -> Result<Box<dyn AudioEncoder>> + Send>;

/// The most sound kept while its encoder is stopped (seconds). Any longer,
/// and the oldest is silent in the files once it's back.
const SOUND_HELD: usize = 30;

/// One sound encoder, started again when it fails. The sound goes on in the
/// same files, frame after frame, so nothing moves: what the old encoder
/// hadn't handed over yet is given to the new one.
struct SoundEncoding {
    name: String,
    aac: Option<Box<dyn AudioEncoder>>,
    cfg: AudioConfig,
    make: MakeSound,
    status: Arc<Mutex<Status>>,
    /// The mix (said on screen when it stops), not one input's track.
    mix: bool,
    /// The sound from the next frame's start on, and `back` frames before
    /// it: an encoder's first few frames are quiet while it gets going, so a
    /// new one starts that much earlier.
    held: VecDeque<f32>,
    back: usize,
    /// How many of a new encoder's frames the files have already.
    skip: usize,
    /// Frames of silence to put in first (more sound came than is held).
    silent: usize,
    /// Set while stopped: since when (samples), why, the tries so far, and
    /// when the next one is.
    stopped: Option<(u64, String, u32, std::time::Instant)>,
    /// All the samples so far.
    given: u64,
    said: bool,
    /// The first time it stopped (when, and why), how many times it has
    /// started again since, and how much is silent for it (seconds).
    problem: Option<(String, String)>,
    again: u32,
    lost: f64,
    /// Whoever says that the files are getting no sound.
    fan: Arc<SoundFan>,
}

impl SoundEncoding {
    fn new(name: String, aac: Box<dyn AudioEncoder>, make: MakeSound, status: Arc<Mutex<Status>>, mix: bool, fan: Arc<SoundFan>) -> Self {
        SoundEncoding { name, cfg: aac.config(), aac: Some(aac), make, status, mix, held: VecDeque::new(), back: 0, skip: 0, silent: 0, stopped: None, given: 0, said: false, problem: None, again: 0, lost: 0.0, fan }
    }

    /// One frame, in samples of every channel.
    fn frame(&self) -> usize {
        AAC_FRAME as usize * self.cfg.channels.max(1) as usize
    }

    fn push(&mut self, samples: Vec<f32>) -> Vec<Vec<u8>> {
        self.given += samples.len() as u64 / self.cfg.channels.max(1) as u64;
        self.held.extend(&samples);
        let Some(aac) = self.aac.as_mut() else { return self.try_again() };
        match crate::util::guard("the sound encoder", || aac.push(&samples)) {
            Ok(frames) => self.handed_over(frames),
            Err(e) => {
                self.failed(e);
                self.try_again()
            }
        }
    }

    /// The encoder's next frames: gives those the files haven't got. (Their
    /// sound needn't be held any longer, but for the last few.)
    fn handed_over(&mut self, mut frames: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
        let had = self.skip.min(frames.len());
        self.skip -= had;
        frames.drain(..had);
        self.back += frames.len();
        let keep = self.cfg.priming.div_ceil(AAC_FRAME) as usize + 1;
        let done = self.back.saturating_sub(keep);
        self.back -= done;
        self.held.drain(..(done * self.frame()).min(self.held.len()));
        frames
    }

    fn failed(&mut self, e: anyhow::Error) {
        if let Some(aac) = self.aac.take() {
            let _ = crate::util::guard("the sound encoder", || {
                drop(aac);
                Ok(())
            });
        }
        let why = format!("{e:#}");
        if self.stopped.is_none() {
            self.status.lock_ok().push(LogLevel::Error, format!("{}: {why}", self.name));
            let at = super::fmt_duration(Duration::from_secs(self.given / self.cfg.rate.max(1) as u64));
            self.problem.get_or_insert_with(|| (at, why.clone()));
        }
        let (since, tries) = self.stopped.as_ref().map_or((self.given, 0), |s| (s.0, s.2));
        self.stopped = Some((since, why.clone(), tries + 1, std::time::Instant::now() + super::parts::wait_before(tries)));
        // (Tried twice, the second time after a second: it isn't just a moment.)
        if tries == 2 && !std::mem::replace(&mut self.said, true) {
            let text = if self.mix {
                self.fan.silent.store(true, Ordering::Relaxed);
                format!("The video files are getting no sound: making it stopped ({why}) and won't start again yet. Cutaway keeps trying.")
            } else {
                format!("{} is getting no sound: making it stopped ({why}) and won't start again yet. Cutaway keeps trying.", self.name)
            };
            let mut st = self.status.lock_ok();
            st.push(LogLevel::Error, text.clone());
            st.alerts.push(text);
        }
    }

    /// Stopped: starts another encoder, when it's time to.
    fn try_again(&mut self) -> Vec<Vec<u8>> {
        let frame = self.frame();
        while self.held.len() > SOUND_HELD * self.cfg.rate as usize * self.cfg.channels.max(1) as usize {
            self.held.drain(..frame);
            match self.back {
                0 => self.silent += 1,
                _ => self.back -= 1,
            }
        }
        while self.stopped.as_ref().is_some_and(|s| std::time::Instant::now() >= s.3) {
            let (silent, held) = (self.silent, self.held.make_contiguous());
            let started = crate::util::guard("the sound encoder", || {
                let mut aac = (self.make)()?;
                // (The files say how the sound in them was encoded, once.)
                anyhow::ensure!(aac.config().asc == self.cfg.asc && aac.config().priming == self.cfg.priming, "another kind of sound encoder started");
                let mut frames = aac.push(&vec![0.0; silent * frame])?;
                frames.extend(aac.push(held)?);
                Ok((aac, frames))
            });
            match started {
                Ok((aac, frames)) => {
                    self.aac = Some(aac);
                    let (since, ..) = self.stopped.take().unwrap();
                    // (The silence is held like any other sound until the
                    // encoder hands it over.)
                    for _ in 0..silent * frame {
                        self.held.push_front(0.0);
                    }
                    self.silent = 0;
                    self.skip = self.back;
                    let secs = (self.given - since) as f64 / self.cfg.rate.max(1) as f64;
                    let lost = (silent * AAC_FRAME as usize) as f64 / self.cfg.rate.max(1) as f64;
                    let how = if lost > 0.0 { format!("started again after {secs:.0} s; the first {:.0} s of that are silent", lost.max(1.0)) } else { "started again, and nothing was lost".to_string() };
                    self.status.lock_ok().push(LogLevel::Warning, format!("{}: making the sound {how}", self.name));
                    (self.again, self.lost) = (self.again + 1, self.lost + lost);
                    if self.mix {
                        self.fan.silent.store(false, Ordering::Relaxed);
                    }
                    return self.handed_over(frames);
                }
                Err(e) => self.failed(e),
            }
        }
        Vec::new()
    }

    /// For the notes, once: when it stopped and started again.
    fn note(&self) -> Option<String> {
        let (at, why) = self.problem.as_ref()?;
        let (times, each) = if self.again > 1 { (format!("{} times, first ", self.again), " each time") } else { (String::new(), "") };
        let lost = if self.lost > 0.0 { format!("but {:.0} s of the sound is silent", self.lost.max(1.0)) } else { "and nothing was lost".to_string() };
        Some(format!("{}: making the sound stopped {times}{at} into the recording ({why}). It started again{each}, {lost}", self.name))
    }

    /// The last frames, and what went wrong if it was still stopped.
    fn finish(&mut self) -> (Vec<Vec<u8>>, Result<()>) {
        let mut out = Vec::new();
        for _ in 0..2 {
            if let Some(s) = self.stopped.as_mut() {
                s.3 = std::time::Instant::now();
                out.extend(self.try_again());
            }
            let Some(aac) = self.aac.as_mut() else { break };
            match crate::util::guard("the sound encoder", || aac.finish()) {
                Ok(frames) => {
                    out.extend(self.handed_over(frames));
                    return (out, Ok(()));
                }
                Err(e) => self.failed(e),
            }
        }
        let why = self.stopped.take().map(|s| s.1).unwrap_or_default();
        let at = super::fmt_duration(Duration::from_secs((self.given + (self.back * AAC_FRAME as usize) as u64).saturating_sub(self.held.len() as u64 / self.cfg.channels.max(1) as u64) / self.cfg.rate.max(1) as u64));
        (out, Err(anyhow!("the sound stops {at} into the recording, as making it stopped ({why})")))
    }
}

/// Turns program-mix blocks into one gapless run of samples from `t0`:
/// trims to [t0, t1), fills gaps with silence and drops overlaps, so the
/// audio's position always matches its timestamps.
pub struct AudioCursor {
    t0: Ns,
    rate: u32,
    channels: usize,
    pushed: u64,
}

impl AudioCursor {
    pub fn new(t0: Ns, rate: u32, channels: usize) -> Self {
        AudioCursor { t0, rate, channels: channels.max(1), pushed: 0 }
    }

    /// Length of the audio handed out so far.
    pub fn position_ns(&self) -> Ns {
        (self.pushed as i128 * NS_PER_SEC as i128 / self.rate.max(1) as i128) as Ns
    }

    pub fn take(&mut self, b: &AudioBlock, t1: Ns) -> Vec<f32> {
        let r = trim(b, self.t0, t1);
        if r.is_empty() || b.channels as usize != self.channels {
            return Vec::new();
        }
        let ch = self.channels;
        let block_start = ((b.pts - self.t0) as i128 * self.rate as i128 + NS_PER_SEC as i128 / 2).div_euclid(NS_PER_SEC as i128) as i64;
        let at = block_start + r.start as i64;
        let tolerance = (self.rate / 50) as i64; // 20 ms
        let mut out = Vec::with_capacity((r.len() + 16) * ch);
        let mut skip = 0usize;
        let pushed = self.pushed as i64;
        if at > pushed + tolerance {
            out.resize((at - pushed) as usize * ch, 0.0);
        } else if at + tolerance < pushed {
            skip = ((pushed - at) as usize).min(r.len());
        }
        out.extend_from_slice(&b.samples[(r.start + skip) * ch..r.end * ch]);
        self.pushed += (out.len() / ch) as u64;
        out
    }
}

/// Writes one input's raw audio (one multichannel file, or one per channel).
#[allow(clippy::too_many_arguments)]
pub fn spawn_wav(
    rx: Receiver<AudioBlock>,
    base: PathBuf,
    bits: u32,
    split: bool,
    t0: Ns,
    t1: Arc<AtomicI64>,
    status: Arc<Mutex<Status>>,
    opts: FileOpts,
) -> JoinHandle<Result<Vec<(PathBuf, u64)>>> {
    std::thread::Builder::new()
        .name("write wav".into())
        .spawn(move || {
            let label = base.file_name().unwrap_or_default().to_string_lossy().to_string();
            let opts2 = opts.clone();
            let mut w = WavJob { base, format: SampleFormat::from_bits(bits), split, t0, writers: Vec::new(), scratch: Vec::new(), written: 0, fmt: None, opts, easing: false };
            // Blocks are written once their time has come (a delayed input
            // runs ahead of the clock), so nothing past the end gets in.
            let mut held: VecDeque<AudioBlock> = VecDeque::new();
            let mut open = true;
            let mut result = Ok(());
            let due = |b: &AudioBlock| b.pts + b.frames() as i64 * NS_PER_SEC / b.rate.max(1) as i64;
            while open || !held.is_empty() {
                // Asleep until a block comes or the held one is due.
                let wait = held.front().map_or(IDLE_WAKE, |b| (due(b) - crate::media::clock::now()).clamp(0, IDLE_WAKE));
                match rx.recv_timeout(Duration::from_nanos(wait as u64)) {
                    Ok(b) => held.push_back(b),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => open = false,
                }
                let now = crate::media::clock::now();
                while let Some(b) = held.front() {
                    if open && due(b) > now {
                        break;
                    }
                    let b = held.pop_front().unwrap();
                    if result.is_ok() {
                        result = crate::util::guard("writing the file", || w.write(&b, t1.load(Ordering::Relaxed)));
                        // (With the main file stopped too, that's said at the end.)
                        for (_, wr) in w.writers.iter_mut().filter(|_| result.is_ok()) {
                            if let Some(e) = wr.take_backup_error() {
                                status.lock_ok().push(LogLevel::Warning, format!("{label}: {e}. The main recording continues."));
                            }
                        }
                        if let Err(e) = &result {
                            // (Every channel's file, not just the one that failed.)
                            w.writers.iter().for_each(|(_, wr)| wr.stopped_for_good());
                            writing_failed(&status, &opts2, &label, e);
                        }
                    }
                }
            }
            // Every file gets its proper header, even if one can't.
            let mut out = Vec::new();
            let mut failed = None;
            for (p, w) in w.writers {
                let secs = w.seconds();
                let (size, backup_error, alone) = w.finish_with_backup();
                if let Some(e) = backup_error {
                    status.lock_ok().push(LogLevel::Warning, format!("{label}: {e}. The backup copy of this file is incomplete."));
                }
                // How far each copy goes (a stopped one plays to its last
                // header, or further once its sizes are put right).
                let short = opts2.drives.short_backups().contains(&p);
                let whole = size.is_ok().then_some(secs);
                let main = whole.filter(|_| !alone).or_else(|| mend_wav(&opts2, &p, false));
                let copy = opts2.backup_for(&p).and_then(|b| whole.filter(|_| !short).or_else(|| mend_wav(&opts2, &b, true)));
                opts2.drives.file_ended(&p, main, copy);
                match size {
                    Ok(size) => out.push((p, size)),
                    Err(e) => failed = failed.or(Some(e)),
                }
            }
            result?;
            match failed {
                Some(e) => Err(e),
                None => Ok(out),
            }
        })
        .expect("thread")
}

struct WavJob {
    base: PathBuf,
    format: SampleFormat,
    split: bool,
    t0: Ns,
    writers: Vec<(PathBuf, WavWriter)>,
    scratch: Vec<f32>,
    /// Samples (per channel) in the file so far, silence included: where
    /// the next one lands is `t0` plus this many.
    written: u64,
    /// The file's rate and channels (from its first block).
    fmt: Option<(u32, u16)>,
    opts: FileOpts,
    /// Easing the file back to the clock (it drifted more than the jitter
    /// allows), until it's close again.
    easing: bool,
}

/// `samples` (`ch` channels) stretched or squeezed to `frames` frames,
/// by straight-line interpolation: a small, smooth change of speed
/// instead of a jump (which clicks).
fn stretch(samples: &[f32], ch: usize, frames: usize) -> Vec<f32> {
    let n = samples.len() / ch.max(1);
    if n == 0 || frames == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(frames * ch);
    let step = n as f64 / frames as f64;
    for k in 0..frames {
        let pos = k as f64 * step;
        let i = (pos as usize).min(n - 1);
        let j = (i + 1).min(n - 1);
        let f = (pos - i as f64) as f32;
        for c in 0..ch {
            let (a, b) = (samples[i * ch + c], samples[j * ch + c]);
            out.push(a + (b - a) * f);
        }
    }
    out
}

/// How many frames to add (or, below 0, take away) to a block of `frames`
/// to ease a file `err` frames behind the clock back to it: the error
/// spread over about two seconds, at most 2% of the block.
fn ease_by(err: i64, frames: usize, rate: u32) -> i64 {
    let most = (frames as i64 / 50).max(1);
    let d = (err as f64 * frames as f64 / (2.0 * rate as f64)).round() as i64;
    let d = if d == 0 { err.signum() } else { d };
    d.clamp(-most, most)
}

impl WavJob {
    fn write(&mut self, b: &AudioBlock, t1: Ns) -> Result<()> {
        // A device that comes back in another format (a USB mic plugged
        // in again at 44.1 kHz mono): made to fit the file as it started.
        let conformed;
        let b = match self.fmt {
            Some((rate, ch)) if (b.rate, b.channels) != (rate, ch) => {
                conformed = conform(b, rate, ch);
                &conformed
            }
            _ => b,
        };
        self.fmt.get_or_insert((b.rate, b.channels));
        let r = trim(b, self.t0, t1);
        if r.is_empty() {
            return Ok(());
        }
        let ch = b.channels as usize;
        // Where this block belongs, and where the file has got to, in
        // samples from t0. Kept to the clock the way the mix is (AudioCursor):
        // audio that never arrived (an input that started late, a dropout,
        // a device running slow) becomes silence, and a device running fast
        // loses a little, so the file never drifts from the pictures. Small
        // differences are just clock jitter.
        let block_start = ((b.pts - self.t0) as i128 * b.rate as i128 + NS_PER_SEC as i128 / 2).div_euclid(NS_PER_SEC as i128) as i64;
        let at = block_start + r.start as i64;
        // A clock drifting by a little (a USB mic's) is eased back by
        // stretching or squeezing the sound very slightly, which can't be
        // heard; a jump of silence or skipped samples would click. Only a
        // real gap (or a burst) is filled or skipped at once.
        let tolerance = (b.rate / 50) as i64; // 20 ms
        let close = (b.rate / 200) as i64; // 5 ms
        let gap = (b.rate * 3 / 50) as i64; // 60 ms
        let pushed = self.written as i64;
        let err = at - pushed;
        let mut silence = 0usize;
        let mut skip = 0usize;
        if err.abs() > gap {
            self.easing = false;
            if err > 0 {
                silence = err as usize;
            } else {
                skip = ((-err) as usize).min(r.len());
            }
        } else if err.abs() > tolerance {
            self.easing = true;
        } else if err.abs() < close {
            self.easing = false;
        }
        let r = (r.start + skip)..r.end;
        if r.is_empty() {
            return Ok(());
        }
        let eased;
        let (b, r) = if self.easing && silence == 0 {
            let frames = r.len();
            let to = (frames as i64 + ease_by(err, frames, b.rate)).max(1) as usize;
            eased = AudioBlock { pts: b.pts, rate: b.rate, channels: b.channels, samples: stretch(&b.samples[r.start * ch..r.end * ch], ch, to) };
            (&eased, 0..to)
        } else {
            (b, r)
        };
        if self.writers.is_empty() {
            let bext = self.opts.tc_seconds.map(|secs| Bext {
                description: format!("Cutaway {}", self.base.file_name().unwrap_or_default().to_string_lossy()),
                date: self.opts.tc_date.0.clone(),
                time: self.opts.tc_date.1.clone(),
                time_reference: (secs * b.rate as f64).round() as u64,
            });
            let mut paths = Vec::new();
            if self.split && ch > 1 {
                for c in 0..ch {
                    paths.push((self.base.with_file_name(format!("{}_ch{}.wav", self.base.file_name().unwrap().to_string_lossy(), c + 1)), 1));
                }
            } else {
                paths.push((self.base.with_extension("wav"), b.channels));
            }
            for (p, channels) in paths {
                let backup = self.opts.backup_for(&p);
                let w = WavWriter::create_with(&p, backup.as_deref(), Some(self.opts.drives.clone()), self.format, channels, b.rate, bext.as_ref())?;
                self.writers.push((p, w));
            }
        }
        if silence > 0 {
            // (Written a piece at a time: a long dropout must not need
            // gigabytes of memory in one go.)
            let n = silence.min(b.rate as usize * 3600);
            for (_, w) in self.writers.iter_mut() {
                w.write_silence(n as u64)?;
            }
            self.written += n as u64;
        }
        self.written += r.len() as u64;
        let samples = &b.samples[r.start * ch..r.end * ch];
        if self.writers.len() == 1 {
            self.writers[0].1.write(samples)?;
        } else {
            for (c, (_, w)) in self.writers.iter_mut().enumerate() {
                self.scratch.clear();
                self.scratch.extend(samples.iter().skip(c).step_by(ch));
                w.write(&self.scratch)?;
            }
        }
        Ok(())
    }
}

/// `b` at another sample rate and channel count (linear in-between
/// samples: only for the rare device that changes mid-take).
fn conform(b: &AudioBlock, rate: u32, channels: u16) -> AudioBlock {
    let (ic, oc) = (b.channels.max(1) as usize, channels.max(1) as usize);
    let frames = b.frames();
    let out_frames = if b.rate == rate || b.rate == 0 { frames } else { (frames as u64 * rate as u64 / b.rate as u64) as usize };
    let mut samples = Vec::with_capacity(out_frames * oc);
    let at = |f: usize, c: usize| -> f32 {
        let f = f.min(frames.saturating_sub(1));
        match (ic, c) {
            (1, _) => b.samples.get(f).copied().unwrap_or(0.0),
            (_, c) if c < ic => b.samples.get(f * ic + c).copied().unwrap_or(0.0),
            _ => 0.0,
        }
    };
    for o in 0..out_frames {
        let pos = if out_frames == frames { o as f64 } else { o as f64 * b.rate as f64 / rate as f64 };
        let (i, frac) = (pos.floor() as usize, (pos - pos.floor()) as f32);
        for c in 0..oc {
            samples.push(at(i, c) * (1.0 - frac) + at(i + 1, c) * frac);
        }
    }
    AudioBlock { pts: b.pts, rate, channels, samples }
}

/// Everything running for one take.
pub struct Take {
    pub folder: PathBuf,
    pub t0: Ns,
    pub t1: Arc<AtomicI64>,
    pub started: std::time::Instant,
    /// Wall-clock time of the first frame.
    pub wall: chrono::DateTime<chrono::Local>,
    pub first_scene: String,
    pub first_angle: Option<usize>,
    pub video_jobs: Vec<(String, JoinHandle<Result<()>>)>,
    pub audio_job: Option<JoinHandle<Result<()>>>,
    /// One encoder per input track.
    pub track_jobs: Vec<(String, JoinHandle<Result<()>>)>,
    /// The video files: their writers, and what the timelines say of them.
    pub files: Arc<TakeFiles>,
    pub wavs: Vec<(String, JoinHandle<Result<Vec<(PathBuf, u64)>>>)>,
    pub mix_tap_ids: Vec<u64>,
    /// The tap Mix.wav is written from, if it is.
    pub mix_wav_tap: Option<u64>,
    pub markers: Markers,
    pub opts: FileOpts,
    /// Time of day at the first frame (seconds since midnight).
    pub tc_seconds: f64,
    /// The sources and inputs being recorded, as they were when the take
    /// started (they may be removed from the show before it ends).
    pub iso_slots: Vec<(String, Arc<super::sources::SourceSlot>)>,
    pub raw_inputs: Vec<(String, Arc<super::audio::InputShared>)>,
    /// The take's journal (for a rescue after a crash), if it could be written.
    pub journal: Option<Arc<super::journal::Journal>>,
    /// How to make a source's file during the take (one that joins or restarts).
    pub late: LateFiles,
    /// Each recorded source's file number (by identity), so a source that
    /// restarts keeps its number; new ones take the next.
    pub iso_numbers: Vec<(u64, usize)>,
    /// The last picture of each source that restarted during the take.
    pub last_pictures: std::collections::HashMap<u64, VideoFrame>,
    /// Close-ups saved as crops: each one's identity, its controls (whose
    /// shot is noted as it moves) and the shots so far (from the start of
    /// the take).
    pub crops: Vec<CropLog>,
    /// The program's files (Program, clean, vertical) and their figures:
    /// frames repeated there are frames the computer couldn't make in time.
    pub program_stats: Vec<(String, Arc<VideoStats>)>,
}

/// For the take's problems: a program file that had to repeat frames
/// (the compositor skipped them, or the encoder had no room) once that's
/// more than a moment's worth (a second of frames in all). The file stays
/// in time; those moments just look jerky.
pub fn frames_repeated_problem(label: &str, repeated: u64, fps: u32) -> Option<String> {
    (repeated >= fps.max(1) as u64).then(|| format!("{label}: {repeated} frames{REPEAT_NOTE}"))
}

const REPEAT_NOTE: &str = " couldn't be made in time (the computer was too busy), so the frame before was repeated in their place. The file stays in time with the others.";

/// Whether a take problem is only `frames_repeated_problem`'s note.
pub fn is_repeat_note(problem: &str) -> bool {
    problem.ends_with(REPEAT_NOTE)
}

/// See `Take::crops`.
pub type CropLog = (u64, Arc<super::ptz::VirtualPtz>, Arc<std::sync::Mutex<Vec<(Ns, [f32; 4])>>>);

/// What a file started during the take needs: the take's settings.
#[derive(Clone)]
pub struct LateFiles {
    pub codec: crate::media::VideoCodec,
    pub backend: String,
    /// Proxies too (the H.264 backend for them).
    pub proxy_backend: Option<String>,
    pub proxy_width: u32,
    pub iso_bitrate_kbps: u32,
    /// Time of day at the take's first frame, when files are stamped.
    pub tc_seconds: Option<f64>,
}

impl Take {
    /// Wait for every job and collect the files (taps must be removed
    /// first), saying what it's waiting for and how far along it is (0 to 1)
    /// as it goes.
    pub fn collect_with(self, mut step: impl FnMut(String, f32)) -> TakeReport {
        let mut report = TakeReport { folder: self.folder.clone(), duration: self.started.elapsed(), recorded_at: Some(self.wall), ..Default::default() };
        let total = (self.video_jobs.len() * 2 + self.audio_job.is_some() as usize + self.track_jobs.len() + self.wavs.len()).max(1);
        let mut k = 0;
        let mut next = |what: String| {
            // (A guess: a picture can have more files than one.)
            step(what, (k as f32 / total as f32).min(1.0));
            k += 1;
        };
        for (label, h) in self.video_jobs {
            next(format!("Finishing the {label} video"));
            match h.join() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => report.problems.push(format!("{label}: {e:#}")),
                Err(_) => report.problems.push(format!("{label}: Cutaway stopped making this file unexpectedly, so it may end early")),
            }
        }
        if let Some(h) = self.audio_job {
            next("Finishing the sound".into());
            match h.join() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => report.problems.push(format!("audio: {e:#}")),
                Err(_) => report.problems.push("The sound in the video files stopped unexpectedly, so it may end early".into()),
            }
        }
        for (label, h) in self.track_jobs {
            next(format!("Finishing {label}'s track"));
            match h.join() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => report.problems.push(format!("{label} track: {e:#}")),
                Err(_) => report.problems.push(format!("{label}'s own track stopped unexpectedly, so it may end early")),
            }
        }
        // (Every file has been started by now, and has all of its sound.)
        self.files.sound.close();
        report.problems.extend(self.files.take_problems());
        for (label, h) in self.files.take_writers() {
            next(format!("Saving {label}"));
            match h.join() {
                Ok(Ok(f)) => {
                    report.files.push((f.path, f.size));
                    report.problems.extend(f.problem);
                }
                Ok(Err(e)) => report.problems.push(format!("{e:#}")),
                Err(_) => report.problems.push(format!("{label}: Cutaway stopped saving this file unexpectedly, so it may end early")),
            }
        }
        for (label, h) in self.wavs {
            next(format!("Saving {label}'s audio"));
            match h.join() {
                Ok(Ok(files)) => report.files.extend(files),
                Ok(Err(e)) => report.problems.push(format!("{label}: {e:#}")),
                Err(_) => report.problems.push(format!("{label}: Cutaway stopped saving this file unexpectedly, so it may end early")),
            }
        }
        report
    }
}

pub fn video_settings(codec: crate::media::VideoCodec, fps: u32, bitrate_kbps: u32, backend: &str) -> VideoSettings {
    VideoSettings { codec, width: 0, height: 0, fps, bitrate_kbps, purpose: Purpose::Record, backend: backend.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::mirror::bad_drive::{self, Bad};

    /// A file that started mid-take gets chapters from its own start; the
    /// markers before it aren't in it, and clips never are.
    #[test]
    fn a_late_file_counts_its_chapters_from_its_start() {
        let m = |s: i64, n: &str, clip: bool| Marker { at: s * NS_PER_SEC, name: n.into(), scene: "Wide".into(), clip };
        let markers = vec![m(60, "Intro", false), m(600, "News", false), m(700, "Clip 1", true), m(1500, "Guest", false)];
        assert_eq!(file_chapters(&markers, 0).len(), 3);
        assert_eq!(file_chapters(&markers, 500 * NS_PER_SEC), vec![(100 * NS_PER_SEC, "News".to_string()), (1000 * NS_PER_SEC, "Guest".to_string())]);
    }

    #[test]
    fn conforms_a_block_to_the_file() {
        let b = AudioBlock { pts: 0, rate: 24_000, channels: 1, samples: vec![0.0, 1.0, 0.0, 1.0] };
        let c = conform(&b, 48_000, 2);
        assert_eq!((c.rate, c.channels, c.frames()), (48_000, 2, 8));
        assert_eq!(&c.samples[..6], &[0.0, 0.0, 0.5, 0.5, 1.0, 1.0]);
        let s = AudioBlock { pts: 0, rate: 48_000, channels: 2, samples: vec![0.1, 0.2, 0.3, 0.4] };
        assert_eq!(conform(&s, 48_000, 1).samples, vec![0.1, 0.3]);
    }

    fn frame(pts: Ns) -> VideoFrame {
        VideoFrame::new_nv12(2, 2, pts, vec![0; 4], vec![0; 2], 0)
    }

    /// A file left in its "while recording" form (the writer failed) is
    /// mended so it plays.
    #[test]
    fn a_half_written_file_is_mended() {
        use crate::media::mp4::{tests::fake_video_config, Brand, Mp4Writer};
        let p = std::env::temp_dir().join(format!("cutaway-mend-{}.mp4", std::process::id()));
        let mut w = Mp4Writer::create(&p, Brand::Mp4).unwrap();
        let v = w.add_video(&fake_video_config(), 30);
        for i in 0..90i64 {
            w.write(v, i * NS_PER_SEC / 30, &[0, 0, 0, 1, 0x65], i % 30 == 0).unwrap();
        }
        drop(w);
        let beat = AtomicU64::new(0);
        assert!(mend(&p, &[], &beat).unwrap().is_some_and(|d| d > 1.9));
        assert!(crate::media::mp4::duration_secs(&p).is_some_and(|d| d > 1.9));
        assert!(mend(&p, &[], &beat).unwrap().is_some(), "mending a mended file is harmless");
        let _ = std::fs::remove_file(&p);
    }

    /// The real writer, on drives that misbehave: `secs` pictures a second
    /// apart (so a block is written for each), all of byte 9.
    fn write_through(name: &str, secs: i64, bytes: usize, main: Option<Bad>, copy: Option<Bad>) -> (PathBuf, PathBuf, Result<Written>, FileOpts, String) {
        write_through_on(name, secs, bytes, main, copy, true, Drives::default())
    }

    /// `write_through`, with or without a backup copy.
    fn write_through_on(name: &str, secs: i64, bytes: usize, main: Option<Bad>, copy: Option<Bad>, with_backup: bool, drives: Drives) -> (PathBuf, PathBuf, Result<Written>, FileOpts, String) {
        use crate::media::mp4::tests::fake_video_config;
        let dir = std::env::temp_dir().join(format!("cutaway-drives-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (take, backup) = (dir.join("take"), dir.join("backup"));
        for d in [&take, &backup] {
            std::fs::create_dir_all(d).unwrap();
        }
        let (p, b) = (take.join("Program.mp4"), backup.join("Program.mp4"));
        for (f, bad) in [(&p, main), (&b, copy)] {
            if let Some(bad) = bad {
                bad_drive::set(f, bad);
            }
        }
        let opts = FileOpts { take_folder: take, backup_folder: with_backup.then_some(backup), tc_seconds: Some(3600.0), tc_date: Default::default(), markers: Default::default(), starts_at: 0, drives: Arc::new(drives) };
        opts.markers.lock_ok().push(Marker { at: 2 * NS_PER_SEC, name: "News".into(), scene: "Wide".into(), clip: false });
        let status = Arc::new(Mutex::new(Status::default()));
        let (tx, rx) = crossbeam_channel::bounded(200);
        let h = spawn_mp4(p.clone(), Brand::Mp4, 25, None, Vec::new(), rx, status.clone(), "Program".into(), opts.clone());
        let config = Arc::new(fake_video_config());
        for i in 0..secs {
            let dts = i * NS_PER_SEC;
            tx.send(MuxMsg::Video(VideoPacket { pts: dts, dts, keyframe: true, data: Arc::new(vec![9; bytes]), config: config.clone() })).unwrap();
        }
        drop(tx);
        let w = h.join().unwrap();
        let log = status.lock_ok().log.iter().map(|l| format!("{l:?}")).collect::<Vec<_>>().join("\n");
        (p, b, w, opts, log)
    }

    /// How many pictures `p` has, once Cutaway's own reader opens it, every
    /// one has the bytes it was given, and ffprobe (if installed) counts the same.
    fn plays(p: &std::path::Path) -> usize {
        let r = crate::media::demux::Mp4Reader::open(p).unwrap_or_else(|e| panic!("{} won't open: {e:#}", p.display()));
        let bytes = std::fs::read(p).unwrap();
        let s = &r.tracks[0].samples;
        for (i, s) in s.iter().enumerate() {
            let at = s.offset as usize;
            assert!(bytes.get(at..at + s.size as usize).is_some_and(|b| b.iter().all(|x| *x == 9)), "{}: picture {i} has the wrong bytes", p.display());
        }
        if let Ok(o) = std::process::Command::new("ffprobe").args(["-v", "error", "-select_streams", "v:0", "-count_packets", "-show_entries", "stream=nb_read_packets", "-of", "csv=p=0"]).arg(p).output() {
            let n = String::from_utf8_lossy(&o.stdout).trim().trim_end_matches(',').to_string();
            assert_eq!(n, s.len().to_string(), "{}: {}", p.display(), String::from_utf8_lossy(&o.stderr));
        }
        s.len()
    }

    fn tidy(p: &std::path::Path) {
        let _ = std::fs::remove_dir_all(p.parent().unwrap().parent().unwrap());
    }

    /// How long each copy of the one file is, to the nearest second or so.
    fn lengths(opts: &FileOpts) -> (Option<i64>, Option<i64>) {
        let ended = opts.drives.ended();
        assert_eq!(ended.len(), 1, "{ended:?}");
        let secs = |s: Option<f64>| s.map(|s| s.ceil() as i64);
        (secs(ended[0].main), secs(ended[0].copy))
    }

    /// The drive fails part way (full, or a hiccup that then clears), with
    /// no backup copy: the file keeps everything before that second and
    /// opens everywhere. Whether the failed write left part of its block
    /// behind (Linux) or none of it (it can, on a Mac or a PC).
    #[test]
    fn a_full_drive_never_reports_a_broken_file_as_repaired() {
        for part in [true, false] {
            let bad = Bad::Fails { at: 1_005_000, part, times: 1 };
            let (p, _, w, opts, _) = write_through_on(&format!("full-{part}"), 20, 100_000, Some(bad), None, false, Drives::default());
            let w = w.unwrap();
            assert!(w.problem.as_ref().is_some_and(|p| p.contains("the drive is full") && p.contains("repaired and plays up to there")), "{:?}", w.problem);
            assert_eq!(plays(&p), 10, "part {part}");
            assert_eq!(w.size, std::fs::metadata(&p).unwrap().len());
            assert!(opts.drives.main_stopped().is_none() && opts.drives.unmended().is_empty());
            tidy(&p);
        }
    }

    /// The same with a backup copy: the file carries on there and has every
    /// second, while the main one keeps what it had and still plays.
    #[test]
    fn a_file_whose_main_drive_fails_is_whole_in_the_backup() {
        for part in [true, false] {
            let bad = Bad::Fails { at: 1_005_000, part, times: 1 };
            let (p, b, w, opts, log) = write_through(&format!("over-{part}"), 20, 100_000, Some(bad), None);
            assert_eq!(w.unwrap().problem, None, "said once, for the whole recording");
            assert_eq!((plays(&p), plays(&b)), (10, 20), "part {part}");
            assert_eq!(lengths(&opts), (Some(10), Some(20)));
            assert!(opts.drives.main_stopped().is_some_and(|m| m.why.contains("the drive is full")));
            assert!(opts.drives.short_backups().is_empty() && !log.contains("incomplete"), "{log}");
            tidy(&p);
        }
    }

    /// The main drive never takes a byte: the backup has all of it.
    #[test]
    fn a_main_drive_that_fails_at_once_leaves_a_whole_backup() {
        let (p, b, w, opts, _) = write_through("at-once", 20, 100_000, Some(Bad::Fails { at: 0, part: false, times: 99 }), None);
        assert_eq!(w.unwrap().problem, None);
        assert_eq!(plays(&b), 20);
        assert_eq!(lengths(&opts), (None, Some(20)));
        tidy(&p);
    }

    /// The backup fills too, later: each copy plays as far as it got, and
    /// it's said, as the recording can't carry on.
    #[test]
    fn when_both_drives_fail_each_copy_plays_as_far_as_it_got() {
        let bad = |at| Some(Bad::Fails { at, part: true, times: 1 });
        let (p, b, w, opts, _) = write_through("both", 20, 100_000, bad(1_005_000), bad(1_505_000));
        let w = w.unwrap();
        assert!(w.problem.as_ref().is_some_and(|p| p.contains("the drive is full")), "{:?}", w.problem);
        assert_eq!((plays(&p), plays(&b)), (10, 15));
        assert_eq!(lengths(&opts), (Some(10), Some(15)));
        assert!(opts.drives.both_stopped() && opts.drives.unmended().is_empty());
        tidy(&p);
    }

    /// The backup carried on alone and then filled to the last byte, so it
    /// can't be mended yet: it isn't called short, as it has the most.
    #[test]
    fn a_backup_that_carried_on_and_waits_to_be_mended_isnt_short() {
        let full = |name: &str| bad_drive::no_room(&std::env::temp_dir().join(format!("cutaway-drives-{}-{name}", std::process::id())).join("backup").join("Program.mp4"), true);
        let bad = |at| Some(Bad::Fails { at, part: true, times: 99 });
        full("ahead");
        let (p, b, _, opts, _) = write_through("ahead", 20, 100_000, bad(1_005_000), bad(1_505_000));
        assert_eq!((opts.drives.unmended(), opts.drives.short_backups()), (vec![b.clone()], vec![]));
        assert_eq!(lengths(&opts), (Some(10), None));
        bad_drive::no_room(&b, false);
        assert!(mend(&b, &[], &AtomicU64::new(0)).unwrap().is_some_and(|s| s > 13.0));
        tidy(&p);
        // One that stopped first is.
        full("behind");
        let (p, b, _, opts, _) = write_through("behind", 20, 100_000, None, bad(1_005_000));
        assert_eq!((opts.drives.unmended(), opts.drives.short_backups()), (vec![b.clone()], vec![p.clone()]));
        bad_drive::no_room(&b, false);
        tidy(&p);
    }

    /// One file with no copy left doesn't stop the others, which have a
    /// backup to carry on in; with nothing left for any, it all stops.
    #[test]
    fn a_file_with_no_copy_left_stops_the_recording_only_when_nothing_else_is_safe() {
        use crate::media::mirror::MirrorFile;
        let dir = std::env::temp_dir().join(format!("cutaway-others-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let opts = FileOpts { take_folder: dir.clone(), backup_folder: None, tc_seconds: None, tc_date: Default::default(), markers: Default::default(), starts_at: 0, drives: Default::default() };
        let status = Mutex::new(Status::default());
        let other = MirrorFile::create_on(&dir.join("a"), Some(&dir.join("b")), Some(opts.drives.clone())).unwrap();
        writing_failed(&status, &opts, "ISO 2", &anyhow!("full"));
        assert!(status.lock_ok().rec_failed.is_none() && status.lock_ok().alerts[0].starts_with("ISO 2 has stopped recording"));
        drop(other);
        writing_failed(&status, &opts, "ISO 1", &anyhow!("full"));
        assert_eq!(status.lock_ok().rec_failed.as_deref(), Some("ISO 1: full"));
        assert_eq!(opts.drives.stopped_files(), ["ISO 2", "ISO 1"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The drives of a dock that was unplugged: every file stops, its backup
    /// first (just before, so nobody asked yet) or its main one, and with the
    /// last of them the recording.
    /// Never "the others carry on" for good.
    #[test]
    fn a_recording_stops_once_every_file_has() {
        use crate::media::mp4::tests::fake_video_config;
        let dir = std::env::temp_dir().join(format!("cutaway-dock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (take, backup) = (dir.join("take"), dir.join("backup"));
        for d in [&take, &backup] {
            std::fs::create_dir_all(d).unwrap();
        }
        let opts = FileOpts { take_folder: take.clone(), backup_folder: Some(backup.clone()), tc_seconds: None, tc_date: Default::default(), markers: Default::default(), starts_at: 0, drives: Default::default() };
        let status = Arc::new(Mutex::new(Status::default()));
        let config = Arc::new(fake_video_config());
        let mut writers = Vec::new();
        for (k, (main, copy)) in [(1_105_000, 1_005_000), (1_305_000, 1_505_000), (2_105_000, 2_005_000)].into_iter().enumerate() {
            let name = format!("ISO {k}.mp4");
            bad_drive::set(&take.join(&name), Bad::Fails { at: main, part: true, times: 99 });
            bad_drive::set(&backup.join(&name), Bad::Fails { at: copy, part: true, times: 99 });
            let (tx, rx) = crossbeam_channel::bounded(200);
            let h = spawn_mp4(take.join(&name), Brand::Mp4, 25, None, Vec::new(), rx, status.clone(), format!("ISO {k}"), opts.clone());
            // (Kept open, as while recording: the writers stay until Stop.)
            writers.push((tx, h));
        }
        let t0 = std::time::Instant::now();
        // (The pictures keep coming: a drive says it failed only afterwards.)
        for i in 0.. {
            if opts.drives.stopped_files().len() == writers.len() {
                break;
            }
            assert!(t0.elapsed() < Duration::from_secs(60), "{:?}", opts.drives.stopped_files());
            let dts = i * NS_PER_SEC;
            for (tx, _) in &writers {
                tx.send(MuxMsg::Video(VideoPacket { pts: dts, dts, keyframe: true, data: Arc::new(vec![9; 100_000]), config: config.clone() })).unwrap();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        while status.lock_ok().rec_failed.is_none() {
            assert!(t0.elapsed() < Duration::from_secs(60), "still recording, with nothing being saved: {:?}", status.lock_ok().alerts);
            std::thread::sleep(Duration::from_millis(5));
        }
        for (tx, h) in writers {
            drop(tx);
            assert!(h.join().unwrap().unwrap().problem.is_some());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One channel's file can't be written: none of that input's are any
    /// more, so they don't count as others that carry on.
    #[test]
    fn an_input_split_into_files_stops_as_one() {
        let dir = std::env::temp_dir().join(format!("cutaway-split-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (take, backup) = (dir.join("take"), dir.join("backup"));
        for d in [&take, &backup] {
            std::fs::create_dir_all(d).unwrap();
            bad_drive::set(&d.join("Desk_ch2.wav"), Bad::Fails { at: 200_000, part: true, times: 99 });
        }
        let opts = FileOpts { take_folder: take.clone(), backup_folder: Some(backup), tc_seconds: None, tc_date: Default::default(), markers: Default::default(), starts_at: 0, drives: Default::default() };
        let status = Arc::new(Mutex::new(Status::default()));
        let (tx, rx) = crossbeam_channel::bounded(400);
        let t0 = crate::media::clock::now() - 20 * NS_PER_SEC;
        let h = spawn_wav(rx, take.join("Desk"), 24, true, t0, Arc::new(AtomicI64::new(i64::MAX)), status.clone(), opts.clone());
        for k in 0..100i64 {
            tx.send(AudioBlock { pts: t0 + k * NS_PER_SEC / 10, rate: 48_000, channels: 2, samples: vec![0.25; 9600] }).unwrap();
        }
        let begun = std::time::Instant::now();
        while opts.drives.stopped_files().is_empty() {
            assert!(begun.elapsed() < Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(tx);
        assert!(h.join().unwrap().is_err());
        assert!(status.lock_ok().rec_failed.is_some(), "{:?}", status.lock_ok().alerts);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The drive is still full when the file is put right: it's kept for
    /// the next start to mend, not given up on.
    #[test]
    fn a_file_with_no_room_to_mend_it_is_left_for_the_next_start() {
        let name = "no-room";
        let p = std::env::temp_dir().join(format!("cutaway-drives-{}-{name}", std::process::id())).join("take").join("Program.mp4");
        bad_drive::no_room(&p, true);
        let (p, _, w, opts, _) = write_through_on(name, 20, 100_000, Some(Bad::Fails { at: 1_005_000, part: true, times: 99 }), None, false, Drives::default());
        assert!(format!("{:#}", w.unwrap_err()).contains("couldn't be repaired"));
        assert_eq!(opts.drives.unmended(), vec![p.clone()]);
        // There's room now.
        bad_drive::no_room(&p, false);
        assert!(mend(&p, &[], &AtomicU64::new(0)).unwrap().is_some());
        assert_eq!(plays(&p), 10);
        tidy(&p);
    }

    /// A backup drive that stops answering for good: the main file is whole
    /// and saving it ends.
    #[test]
    fn a_backup_that_never_answers_doesnt_hold_the_file_up() {
        let mut drives = Drives::default();
        drives.patience = Duration::from_millis(500);
        let (p, _, w, opts, _) = write_through_on("hangs", 20, 100_000, None, Some(Bad::Hangs { at: 1_005_000 }), true, drives);
        assert_eq!(w.unwrap().problem, None);
        assert_eq!(plays(&p), 20);
        assert!(opts.drives.backup_silent() && opts.drives.main_stopped().is_none());
        assert_eq!(lengths(&opts), (Some(20), None));
        assert_eq!(opts.drives.short_backups(), vec![p.clone()]);
        tidy(&p);
    }

    /// The drive fills at the very end, as the index is written: nothing is
    /// lost, in the file or its backup.
    #[test]
    fn a_drive_that_fills_as_the_file_ends_loses_nothing() {
        let (p, _, w, ..) = write_through("whole", 20, 100_000, None, None);
        let whole = std::fs::read(&p).unwrap();
        assert_eq!(w.unwrap().problem, None);
        tidy(&p);
        let bad = || Some(Bad::Fails { at: whole.len() as u64 - 100, part: true, times: 1 });
        let (p, b, w, opts, _) = write_through("end", 20, 100_000, bad(), None);
        assert_eq!(w.unwrap().problem, None);
        assert_eq!((plays(&p), plays(&b)), (20, 20));
        assert_eq!(lengths(&opts), (Some(20), Some(20)));
        tidy(&p);
        let (p, _, w, ..) = write_through_on("end-alone", 20, 100_000, bad(), None, false, Drives::default());
        let w = w.unwrap();
        assert!(w.problem.as_ref().is_some_and(|p| p.contains("repaired instead")), "{:?}", w.problem);
        assert_eq!(plays(&p), 20);
        tidy(&p);
    }

    /// A long recording's backup is finished like the main file, though its
    /// drive is slow to answer just then (an hour was once left damaged at
    /// the right size, with nothing said).
    #[test]
    fn a_long_recordings_backup_is_finished_too() {
        let (p, b, w, opts, log) = write_through("long", 3000, 50, None, Some(Bad::SlowSync(Duration::from_millis(1500))));
        assert_eq!(w.unwrap().problem, None);
        assert_eq!(plays(&p), 3000);
        assert_eq!(plays(&b), 3000);
        assert!(std::fs::read(&p).unwrap() == std::fs::read(&b).unwrap(), "the same, byte for byte");
        assert!(!log.contains("backup") && opts.drives.short_backups().is_empty(), "{log}");
        let _ = std::fs::remove_dir_all(p.parent().unwrap().parent().unwrap());
    }

    /// A file with nothing on the drive to mend isn't called repaired. Its
    /// backup is what's left, when that plays.
    #[test]
    fn a_file_that_cant_be_repaired_says_so() {
        // (The header, a few hundred bytes, never arrives.)
        let (p, _, w, ..) = write_through_on("lost", 5, 1000, Some(Bad::Fails { at: 100, part: true, times: 9 }), None, false, Drives::default());
        let e = format!("{:#}", w.unwrap_err());
        assert!(e.contains("couldn't be repaired") && !e.contains("backup copy"), "{e}");
        let _ = std::fs::remove_dir_all(p.parent().unwrap().parent().unwrap());
        // (The header arrives, no picture does.)
        let (p, _, w, ..) = write_through_on("empty", 5, 100_000, Some(Bad::Fails { at: 50_000, part: true, times: 9 }), None, false, Drives::default());
        assert!(w.is_err(), "nothing to play: {w:?}");
        let _ = std::fs::remove_dir_all(p.parent().unwrap().parent().unwrap());
        let note = |plays, short| Copy { plays, short }.note();
        assert!(note(Some(5.0), false).contains("backup copy plays: use") && note(Some(3.0), true).contains("as far as it goes"));
        assert!(!note(None, true).contains("backup"));
    }

    /// A backup drive that fills part way: the main file is whole, and the
    /// copy is an ordinary file as far as it got, but is never called done.
    #[test]
    fn a_backup_that_stops_part_way_still_plays_and_is_said() {
        for part in [true, false] {
            let bad = Bad::Fails { at: 1_005_000, part, times: 1 };
            let (p, b, w, opts, log) = write_through(&format!("short-{part}"), 20, 100_000, None, Some(bad));
            assert_eq!(w.unwrap().problem, None);
            assert_eq!(plays(&p), 20);
            assert_eq!(plays(&b), 10, "part {part}");
            assert!(log.contains("backup") && log.contains("the drive is full"), "{log}");
            assert_eq!(opts.drives.short_backups(), vec![p.clone()]);
            let _ = std::fs::remove_dir_all(p.parent().unwrap().parent().unwrap());
        }
    }

    /// A camera that comes 3.5 s into the take still gets all the sound
    /// from the start (kept on disk meanwhile, not in memory); one that
    /// never comes leaves no temporary file behind.
    #[test]
    fn early_sound_waits_on_disk_for_a_late_picture() {
        use crate::media::mp4::tests::{audio_config, fake_video_config};
        for picture in [true, false] {
            let dir = std::env::temp_dir().join(format!("cutaway-early-{}-{picture}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("ISO_01_Cam.mp4");
            let tmp = dir.join(format!("ISO_01_Cam.mp4{EARLY_SUFFIX}"));
            let opts = FileOpts { take_folder: dir.clone(), backup_folder: None, tc_seconds: None, tc_date: Default::default(), markers: Default::default(), starts_at: 0, drives: Default::default() };
            let (tx, rx) = crossbeam_channel::unbounded();
            let h = spawn_mp4(path.clone(), Brand::Mp4, 30, Some(audio_config()), Vec::new(), rx, Arc::new(Mutex::new(Status::default())), "ISO 1".into(), opts);
            let frame = AAC_FRAME as i64 * NS_PER_SEC / 48_000;
            let n = (3_500_000_000 / frame) as usize;
            for i in 0..n {
                tx.send(MuxMsg::Audio(i as i64 * frame, Arc::new(vec![0xAA; 300]))).unwrap();
            }
            let t = std::time::Instant::now();
            while !tmp.exists() && t.elapsed() < Duration::from_secs(10) {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(tmp.exists(), "sound older than 2 s waits on disk");
            if picture {
                let config = Arc::new(fake_video_config());
                for i in 0..30i64 {
                    let dts = 3_500_000_000 + i * NS_PER_SEC / 30;
                    tx.send(MuxMsg::Video(VideoPacket { pts: dts, dts, keyframe: i == 0, data: Arc::new(vec![0, 0, 0, 1, 0x65]), config: config.clone() })).unwrap();
                }
                drop(tx);
                let w = h.join().unwrap().unwrap();
                assert!(w.size > (n * 300) as u64, "all {n} packets of sound are in the file ({} bytes)", w.size);
            } else {
                drop(tx);
                assert!(h.join().unwrap().is_err(), "no picture, no file");
            }
            assert!(!tmp.exists(), "the temporary file is gone");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn retimer_starts_with_the_earlier_picture_if_slot_0_is_missed() {
        let t0 = 1_000_000_000;
        let mut r = Retimer::new(t0, 30, 0);
        assert!(r.push(frame(t0 - 30_000_000)).is_empty());
        // The source skipped slot 0: the earlier picture fills it.
        let out = r.push(frame(t0 + 34_000_000));
        assert_eq!(out.iter().map(|o| (o.0, o.1.pts)).collect::<Vec<_>>(), vec![(0, t0 - 30_000_000), (33_333_333, t0 + 34_000_000)]);
    }

    /// A file's writer that falls behind (a drive that can't keep up) is
    /// noticed: steady encoder delay doesn't count, a growing lag does,
    /// once at 10 s and again each time it doubles.
    #[test]
    fn a_writer_falling_behind_is_noticed() {
        let t0 = std::time::Instant::now();
        let at = |s: f64| t0 + Duration::from_secs_f64(s);
        let mut lag = WriteLag::default();
        // Keeping up, with half a second of encoder delay after the first.
        assert_eq!(lag.update(at(0.0), 0), None);
        for i in 1..300 {
            assert_eq!(lag.update(at(0.5 + i as f64 / 30.0), i * NS_PER_SEC / 30), None);
        }
        assert!(lag.worst < 1.0, "{}", lag.worst);
        // Then it writes at half speed: 10 s behind after 20 s more.
        let mut warned = Vec::new();
        for i in 300..3000 {
            let written = i as f64 / 30.0;
            if let Some(b) = lag.update(at(0.5 + 10.0 + (written - 10.0) * 2.0), i * NS_PER_SEC / 30) {
                warned.push(b.round());
            }
        }
        assert_eq!(warned, [10.0, 20.0, 40.0, 80.0], "{}", lag.worst);
    }

    #[test]
    fn retimer_fills_and_drops() {
        let t0 = 1_000_000_000;
        let mut r = Retimer::new(t0, 30, 0);
        // A frame from before the start only waits in the wings ...
        assert!(r.push(frame(t0 - 30_000_000)).is_empty());
        // ... and the one for slot 0 takes it.
        let out = r.push(frame(t0 - 10_000_000));
        assert_eq!(out.iter().map(|o| o.0).collect::<Vec<_>>(), vec![0]);
        // Next frame skipped two slots: slots 1 and 2 repeat, then slot 3.
        let out = r.push(frame(t0 + 100_000_000));
        assert_eq!(out.len(), 3);
        assert_eq!(out[2].0, 100_000_000);
        // A frame for an already-filled slot is dropped.
        assert!(r.push(frame(t0 + 101_000_000)).is_empty());
        // Finish up to 200 ms: slots 4, 5 repeat (133, 166 ms).
        let out = r.finish(200_000_000);
        assert_eq!(out.iter().map(|o| o.0).collect::<Vec<_>>(), vec![133_333_333, 166_666_666]);
    }

    /// A camera that restarted: its new file shows the last picture it had
    /// from the start, as the time passes (not all at once when it's back).
    #[test]
    fn a_restarted_camera_holds_its_last_picture() {
        let mut r = Retimer::new(0, 10, 0).holding(frame(-5 * NS_PER_SEC), 0);
        let old = |f: &VideoFrame| f.pts == -5 * NS_PER_SEC;
        assert!(r.fill_gap(NS_PER_SEC / 2).is_empty(), "it may be back at once");
        let a = r.fill_gap(4 * NS_PER_SEC);
        assert!(a.len() == 30 && a.iter().all(|(_, f)| old(f)), "{}", a.len());
        assert_eq!((a[0].0, r.end()), (0, 3 * NS_PER_SEC));
        // Back, 4.2 s in.
        let b = r.push(frame(42 * NS_PER_SEC / 10));
        assert_eq!(b.len(), 13);
        assert!(b[..12].iter().all(|(_, f)| old(f)) && !old(&b[12].1) && b[12].0 == 42 * NS_PER_SEC / 10);
        // (Straight back: nothing to fill but the very start.)
        let mut r = Retimer::new(0, 10, 0).holding(frame(-1), 0);
        assert_eq!(r.push(frame(NS_PER_SEC / 10)).len(), 2);
    }

    #[test]
    fn retimer_fills_a_long_gap_as_it_happens() {
        let t0 = 1_000_000_000;
        for delay in [0, 400_000_000] {
            let mut r = Retimer::new(t0, 30, delay);
            let slot = |pts: Ns| ((pts + delay - t0) as i128 * 30 / NS_PER_SEC as i128) as Ns * NS_PER_SEC / 30;
            assert!(r.fill_gap(t0 + 5 * NS_PER_SEC).is_empty(), "no picture yet: nothing to repeat");
            assert_eq!(r.push(frame(t0 + 10_000_000)).len(), 1 + (delay * 30 / NS_PER_SEC) as usize);
            r.heard(t0 + 20_000_000);
            // Just quiet for a moment: nothing is filled.
            assert!(r.fill_gap(t0 + 500_000_000).is_empty());
            // The camera goes quiet for five minutes: checked every 250 ms,
            // each check fills only the time that passed.
            let mut filled = 0;
            let mut most = 0;
            let mut now = t0 + 250_000_000;
            while now < t0 + 300 * NS_PER_SEC {
                let out = r.fill_gap(now);
                most = most.max(out.len());
                filled += out.len();
                assert!(out.iter().all(|o| t0 + o.0 < now + delay), "nothing filled ahead of its time");
                now += 250_000_000;
            }
            assert!(most <= 9, "at the pace of the clock: {most} at once");
            assert!(filled > 298 * 30 - 15, "{filled}");
            assert_eq!(r.repeated as usize, filled + (delay * 30 / NS_PER_SEC) as usize);
            // It comes back: about a second of repeats, not five minutes',
            // and the frame lands in its own slot (in step with the others).
            let back = t0 + 300 * NS_PER_SEC + 5_000_000;
            let out = r.push(frame(back));
            assert!(out.len() <= 40, "{}", out.len());
            assert_eq!(out.last().map(|o| (o.0, o.1.pts)), Some((slot(back), back)));
            assert_eq!(r.dropped, 0);
        }
    }

    /// The program's frames come on the grid, but with gaps when the
    /// computer is too busy (the compositor skips ahead, or the encoder's
    /// queue is full). Its file still gets one frame for every slot, the
    /// frame before repeated in each gap and counted, so it stays constant
    /// frame rate and in time with the camera files and the WAVs.
    #[test]
    fn program_files_keep_a_constant_frame_rate() {
        let fps = 30;
        let t0 = crate::media::clock::now() - 10 * NS_PER_SEC;
        let slot = |k: i64| k * NS_PER_SEC / fps as i64;
        let (tx, rx) = crossbeam_channel::bounded(100);
        let dir = std::env::temp_dir().join(format!("cutaway-steady-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let opts = FileOpts { take_folder: dir.clone(), backup_folder: None, tc_seconds: None, tc_date: Default::default(), markers: Default::default(), starts_at: 0, drives: Default::default() };
        let files = TakeFiles::new(opts, Brand::Mp4, "mp4", Default::default(), SoundFan::new(None));
        let t1 = Arc::new(AtomicI64::new(i64::MAX));
        let stats = Arc::new(VideoStats::default());
        let job = spawn_video(
            files.picture("Program".into(), "Program".into(), fps, None, Vec::new(), 0, None),
            files.clone(),
            rx,
            video_settings(crate::media::VideoCodec::H264, fps, 1_000, "auto"),
            Some(Retimer::new(t0, fps, 0)),
            t0,
            t1.clone(),
            stats.clone(),
            None,
        );
        // 30 slots; the compositor missed 5, 6, 7 and 20.
        let missing = [5, 6, 7, 20];
        for k in (0..30).filter(|k| !missing.contains(k)) {
            let (w, h) = (320, 180);
            tx.send(VideoFrame::new_nv12(w, h, t0 + slot(k), vec![k as u8; (w * h) as usize], vec![128; (w * h / 2) as usize], k as u64)).unwrap();
        }
        t1.store(t0 + slot(30), Ordering::Relaxed);
        drop(tx);
        if let Err(e) = job.join().unwrap() {
            eprintln!("skipping: no video encoder here ({e:#})");
            return;
        }
        let file = files.take_writers().remove(0).1.join().unwrap().unwrap().path;
        let r = crate::media::demux::Mp4Reader::open(&file).unwrap();
        let mut pts: Vec<Ns> = (0..r.tracks[0].samples.len()).map(|i| r.tracks[0].pts(i)).collect();
        pts.sort();
        let _ = std::fs::remove_dir_all(&dir);
        // (Files, and Windows encoders, keep time in small units, so allow that much.)
        assert_eq!(pts.len(), 30, "a frame for every slot: {pts:?}");
        for (k, p) in pts.iter().enumerate() {
            assert!((p - slot(k as i64)).abs() < 100_000, "evenly spaced: slot {k} at {p}, not {}", slot(k as i64));
        }
        assert_eq!(stats.repeated.load(Ordering::Relaxed), 4);
        assert_eq!(stats.encoded.load(Ordering::Relaxed), 30);
        // Enough to mention after the take (a second's worth or more).
        assert_eq!(frames_repeated_problem("Program", 4, fps), None);
        let p = frames_repeated_problem("Program", 42, 25).unwrap();
        assert!(p.starts_with("Program: 42 frames") && p.contains("repeated"), "{p}");
        assert!(is_repeat_note(&p) && !is_repeat_note("Program: the drive is full"));
    }

    /// Frames that queued up while the encoder stalled, and a source that
    /// runs well behind the clock, keep every frame in its own slot.
    #[test]
    fn retimer_fills_nothing_for_late_or_queued_frames() {
        let t0 = 1_000_000_000;
        let step = NS_PER_SEC / 30;
        // Lag: frames reach us 0 or 1.5 s after their time. The encoder
        // thread hears each one as it comes, and in between finds nothing
        // waiting (a timeout) and asks about a gap.
        for lag in [0, 1_500_000_000] {
            let mut r = Retimer::new(t0, 30, 0);
            for i in 0..300 {
                let pts = t0 + i * step + 1_000_000;
                let now = pts + lag;
                r.push(frame(pts));
                r.heard(now);
                assert!(r.fill_gap(now + step / 2).is_empty(), "lag {lag}: frame {i}");
            }
            assert_eq!((r.dropped, r.repeated), (0, 0), "lag {lag}");
        }
        // A 2 s stall: 60 frames waited in the queue. They're taken in one
        // after another (no timeout between them), each in its own slot.
        let mut r = Retimer::new(t0, 30, 0);
        let mut slots = Vec::new();
        for i in 0..90 {
            let pts = t0 + i * step + 1_000_000;
            let now = if i < 30 { pts } else { t0 + 3 * NS_PER_SEC + i * 1_000_000 };
            slots.extend(r.push(frame(pts)).into_iter().map(|o| o.0));
            r.heard(now);
        }
        assert!(r.fill_gap(t0 + 3 * NS_PER_SEC + 100_000_000).is_empty(), "just heard: no gap");
        assert_eq!(slots, (0..90).map(|i| i * NS_PER_SEC / 30).collect::<Vec<_>>());
        assert_eq!((r.dropped, r.repeated), (0, 0));
    }

    #[test]
    fn cursor_fills_gaps() {
        let blk = |pts: Ns| AudioBlock { pts, rate: 48000, channels: 2, samples: vec![1.0; 960] };
        let mut c = AudioCursor::new(1_000_000_000, 48000, 2);
        assert_eq!(c.take(&blk(995_000_000), i64::MAX).len(), 240 * 2); // trimmed to t0
        assert_eq!(c.take(&blk(1_005_000_000), i64::MAX).len(), 480 * 2); // contiguous
        let gap = c.take(&blk(1_045_000_000), i64::MAX); // 30 ms gap
        assert_eq!(gap.len(), (1440 + 480) * 2);
        assert!(gap[..2880].iter().all(|s| *s == 0.0));
        assert_eq!(c.take(&blk(1_020_000_000), i64::MAX).len(), 0); // already covered: dropped
    }

    /// A mic in the middle has a track of one channel, exactly as it sounds.
    /// Put back to one side during the recording, it goes on just as loud,
    /// whichever side it's on, and with some hiss on the other.
    #[test]
    fn a_mono_track_keeps_a_mic_thats_put_back_to_one_side() {
        let voice = |i: usize| (i as f32 * 0.05).sin() * 0.3;
        let hiss = |i: usize| if i % 2 == 0 { 0.002 } else { -0.002 };
        const BLOCK: usize = 480;
        for (side, empty) in [(0, false), (1, false), (0, true), (1, true)] {
            let mut one = OneChannel::default();
            for b in 0..200 {
                // Ten blocks in the middle, one that slides (as the mixer
                // does it), then one side.
                let stereo: Vec<f32> = (b * BLOCK..(b + 1) * BLOCK)
                    .flat_map(|i| {
                        let gone = match b {
                            0..10 => 0.0,
                            10 => (i % BLOCK + 1) as f32 / BLOCK as f32,
                            _ => 1.0,
                        };
                        let other = if empty { 0.0 } else { hiss(i) };
                        let mut f = [voice(i); 2];
                        f[1 - side] += (other - f[1 - side]) * gone;
                        f
                    })
                    .collect();
                let want: Vec<f32> = (b * BLOCK..(b + 1) * BLOCK).map(voice).collect();
                assert_eq!(one.take(&stereo), want, "side {side}, block {b}");
            }
        }
    }

    #[test]
    fn input_wavs_keep_to_the_clock() {
        // A device whose clock runs 1% fast (or slow): 10 ms of samples
        // every 9.9 ms (or 10.1 ms). The file still ends where the time does.
        for step in [9_900_000i64, 10_100_000] {
            let dir = std::env::temp_dir().join(format!("cutaway-wav-clock-{}-{step}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let opts = FileOpts { take_folder: dir.clone(), backup_folder: None, tc_seconds: None, tc_date: Default::default(), markers: Default::default(), starts_at: 0, drives: Default::default() };
            let t0 = 1_000_000_000;
            let mut job = WavJob { base: dir.join("Audio_01_Mic"), format: SampleFormat::from_bits(16), split: false, t0, writers: Vec::new(), scratch: Vec::new(), written: 0, fmt: None, opts, easing: false };
            let blocks = 6000; // about a minute
            for i in 0..blocks {
                let b = AudioBlock { pts: t0 + i * step, rate: 48000, channels: 1, samples: vec![0.1; 480] };
                job.write(&b, i64::MAX).unwrap();
            }
            let want = (blocks * step) as f64 / 1e9 * 48000.0;
            let off = (job.written as f64 - want).abs() / 48000.0;
            assert!(off < 0.025, "{step}: {} samples written for {want}: {off} s off", job.written);
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// A slightly fast or slow clock is eased back smoothly: no silence
    /// or skipped samples (clicks), and the file stays with the clock.
    #[test]
    fn input_wavs_ease_back_without_jumps() {
        for step in [9_999_000i64, 10_001_000, 9_990_000, 10_010_000] {
            let dir = std::env::temp_dir().join(format!("cutaway-wav-ease-{}-{step}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let opts = FileOpts { take_folder: dir.clone(), backup_folder: None, tc_seconds: None, tc_date: Default::default(), markers: Default::default(), starts_at: 0, drives: Default::default() };
            let t0 = 1_000_000_000;
            let mut job = WavJob { base: dir.join("Audio_01_Mic"), format: SampleFormat::from_bits(16), split: false, t0, writers: Vec::new(), scratch: Vec::new(), written: 0, fmt: None, opts, easing: false };
            let mut worst = 0i64;
            for i in 0..30_000 {
                let before = job.written as i64;
                let b = AudioBlock { pts: t0 + i * step, rate: 48000, channels: 1, samples: vec![0.1; 480] };
                job.write(&b, i64::MAX).unwrap();
                // Each block is 480 samples give or take 2%: never a jump.
                let n = job.written as i64 - before;
                assert!((470..=490).contains(&n), "{step}: block {i} wrote {n}");
                let want = ((i + 1) * step) as f64 / 1e9 * 48000.0;
                worst = worst.max((job.written as f64 - want).abs() as i64);
            }
            assert!(worst < 48 * 25, "{step}: up to {worst} samples off the clock");
            let _ = std::fs::remove_dir_all(&dir);
        }
        // The stretch itself is smooth.
        let ease = stretch(&[0.0, 1.0, 2.0, 3.0], 1, 8);
        assert_eq!(ease.len(), 8);
        assert!(ease.windows(2).all(|w| w[1] >= w[0] && w[1] - w[0] <= 0.5), "{ease:?}");
        assert_eq!(ease_by(960, 480, 48000), 5);
        assert_eq!(ease_by(-960, 480, 48000), -5);
        assert_eq!(ease_by(2880, 480, 48000), 9, "at most 2%");
    }

    #[test]
    fn trimming() {
        let b = AudioBlock { pts: 1_000_000_000, rate: 48000, channels: 2, samples: vec![0.0; 960] };
        assert_eq!(trim(&b, 1_005_000_000, i64::MAX), 240..480);
        assert_eq!(trim(&b, 0, 1_002_500_000), 0..120);
        assert!(trim(&b, 2_000_000_000, i64::MAX).is_empty());
    }
}
