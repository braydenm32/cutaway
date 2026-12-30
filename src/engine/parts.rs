//! A recording's files as they come. Each picture being recorded (the
//! program, a camera) usually has one file, from the first frame to the
//! last. It gets more when its encoder fails part way (its driver reports
//! an error, say): the file ends there, and it carries on in a new one,
//! "Program (from 00-12-03).mp4". A camera whose first picture comes well
//! into the recording has its file start there, named the same way.
//!
//! A file is only made once its encoder hands over something to put in it,
//! so an encoder that won't start never leaves an empty one. `TakeFiles`
//! keeps the timelines' list of files (and the journal's) up to date with
//! what was really made.

use super::clips::ClipBuffer;
use super::encode::{self, VideoEncoder, VideoSettings};
use super::export::ExportFile;
use super::journal::{Entry, Journal};
use super::recorder::{self, tc_frame, FileOpts, MuxMsg, ProxyJob, VideoStats, Written};
use super::take::{free_name, journal_file};
use super::{fmt_duration, LogLevel, Status};
use crate::media::mp4::Brand;
use crate::media::{AudioConfig, Ns, VideoFrame, VideoPacket, NS_PER_SEC};
use crate::util::LockExt;
use anyhow::{anyhow, Result};
use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A hole up to this long before a file's first picture is filled (the few an
/// encoder took with it, a camera a moment late); anything longer isn't: the
/// file starts later instead.
pub const FILL: Ns = NS_PER_SEC;

/// How long to wait before each new try at an encoder that failed.
const WAITS: [u64; 7] = [0, 1, 2, 5, 10, 30, 60];
/// An encoder that ran this long had recovered: the next failure starts the
/// waits from the beginning.
const RECOVERED: Duration = Duration::from_secs(60);
/// The most files one picture gets in a recording, and in a row that each
/// ended before `RECOVERED` (an encoder that starts and fails, over and over,
/// mustn't fill the folder).
const MOST_FILES: usize = 100;
const MOST_SHORT: u32 = 8;
/// Failed this many times in a row: said on screen.
const SAY_AFTER: u32 = 3;
/// On Automatic, the encoder that failed gets this many tries (over three
/// seconds: a graphics driver that was reset is back by then) before the
/// others on the list do.
const SAME_AGAIN: u32 = 3;

/// The pictures an encoder is still working on are kept so the next one can
/// have them if it fails, up to this many. (More than any was seen to hold.)
const KEPT: usize = 16;

/// An encoder that takes pictures and gives nothing back for this long has
/// failed: some drivers go silent without an error. (Three times as long to
/// start, and to finish: Windows' own limit for that is 10 seconds.)
const SILENT: Duration = Duration::from_secs(10);

/// How long to wait for a broken encoder to be let go of: its driver may
/// never answer.
const LET_GO: Duration = Duration::from_secs(2);

/// How long to wait before the `tries`-th try in a row (from 0).
pub fn wait_before(tries: u32) -> Duration {
    let secs = WAITS[(tries as usize).min(WAITS.len() - 1)];
    // (Tests don't wait that long.)
    if cfg!(test) { Duration::from_millis(secs * 10) } else { Duration::from_secs(secs) }
}

/// Sound is kept this long for a file that starts late in it.
const SOUND_KEPT: Ns = 10 * NS_PER_SEC;

/// Hands the encoded sound to every file that takes it, including those that
/// start part way through.
#[derive(Default)]
pub struct SoundFan {
    inner: Mutex<FanInner>,
    /// The program's clips take the mix too.
    clips: Option<Arc<ClipBuffer>>,
    /// The mix's encoder stopped and hasn't come back: said while it lasts.
    pub silent: AtomicBool,
}

#[derive(Default)]
struct FanInner {
    /// Each file, and whether it takes the inputs' own tracks as well.
    outs: Vec<(Sender<MuxMsg>, bool)>,
    recent: VecDeque<(Ns, MuxMsg)>,
    /// How long each track was, once it has ended.
    ends: Vec<MuxMsg>,
    closed: bool,
}

fn takes(m: &MuxMsg, tracks: bool) -> bool {
    tracks || matches!(m, MuxMsg::Audio(..) | MuxMsg::AudioEnd(_))
}

impl SoundFan {
    pub fn new(clips: Option<Arc<ClipBuffer>>) -> Arc<SoundFan> {
        Arc::new(SoundFan { clips, ..Default::default() })
    }

    /// Sound for the moment `t` of the recording.
    pub fn send(&self, t: Ns, m: MuxMsg) {
        if let (Some(c), MuxMsg::Audio(..)) = (&self.clips, &m) {
            c.push(&m);
        }
        let mut i = self.inner.lock_ok();
        // (A file that has closed is let go of here.)
        i.outs.retain(|(o, tracks)| !takes(&m, *tracks) || o.send(m.clone()).is_ok());
        i.recent.push_back((t, m));
        while i.recent.front().is_some_and(|(f, _)| *f < t - SOUND_KEPT) {
            i.recent.pop_front();
        }
    }

    pub fn end(&self, m: MuxMsg) {
        let mut i = self.inner.lock_ok();
        i.outs.retain(|(o, tracks)| !takes(&m, *tracks) || o.send(m.clone()).is_ok());
        i.ends.push(m);
    }

    /// `to` gets the sound from `from` on, what has already gone by first.
    fn join(&self, to: Sender<MuxMsg>, tracks: bool, from: Ns) {
        let mut i = self.inner.lock_ok();
        let past = i.recent.iter().filter(|(t, _)| *t >= from).map(|(_, m)| m).chain(&i.ends);
        for m in past.filter(|m| takes(m, tracks)) {
            let _ = to.send(m.clone());
        }
        if !i.closed {
            i.outs.push((to, tracks));
        }
    }

    /// No more sound is coming: the files can close.
    pub fn close(&self) {
        let mut i = self.inner.lock_ok();
        i.closed = true;
        i.outs.clear();
    }
}

/// One thing being recorded: what all of its files share.
pub struct Picture {
    pub label: String,
    /// What its later files are named after ("ISO_01_Cam").
    pub stem: String,
    /// The mix, for files with sound, and the inputs' own tracks.
    pub audio: Option<AudioConfig>,
    pub tracks: Vec<(String, AudioConfig)>,
    pub fps: u32,
    /// Where its time 0 is in the recording (0, unless it joined later).
    pub clock: Ns,
    /// The last stretch of it, kept for clips and replays.
    pub clips: Option<Arc<ClipBuffer>>,
    /// Which one it is, in the order they were set up (the program first).
    order: usize,
    /// Its first file's name.
    first: String,
    /// The newest file, and whether that has been made.
    newest: Mutex<(PathBuf, bool)>,
}

impl Picture {
    pub fn first_file(&self) -> &str {
        &self.first
    }
}

struct Inner {
    /// Every video file, for the editor timelines.
    export: Vec<ExportFile>,
    names: HashSet<String>,
    /// How many pictures there are.
    pictures: usize,
    /// Each file's writer, by its picture, when it starts and whether it's
    /// a proxy: the order they're listed in.
    writers: Vec<((usize, Ns, bool), String, JoinHandle<Result<Written>>)>,
    problems: Vec<String>,
    /// Said on screen that recording carried on by itself.
    said: bool,
    said_slower: bool,
    /// The files that have been made, by path.
    made: HashSet<PathBuf>,
    journal: Option<Arc<Journal>>,
    /// For the journal, until there is one (None: there won't be).
    unwritten: Option<Vec<Entry>>,
}

/// The files of a recording, made as its encoders need them.
pub struct TakeFiles {
    /// As for a file that starts with the recording.
    opts: FileOpts,
    brand: Brand,
    ext: String,
    status: Arc<Mutex<Status>>,
    pub sound: Arc<SoundFan>,
    inner: Mutex<Inner>,
}

impl TakeFiles {
    pub fn new(opts: FileOpts, brand: Brand, ext: &str, status: Arc<Mutex<Status>>, sound: Arc<SoundFan>) -> Arc<TakeFiles> {
        let inner = Inner { export: Vec::new(), names: HashSet::new(), pictures: 0, writers: Vec::new(), problems: Vec::new(), said: false, said_slower: false, made: HashSet::new(), journal: None, unwritten: Some(Vec::new()) };
        Arc::new(TakeFiles { opts, brand, ext: ext.to_string(), status, sound, inner: Mutex::new(inner) })
    }

    /// Something to record, from `clock` on (named for when that is, unless
    /// it's the start). Its first file is made when its first picture comes.
    #[allow(clippy::too_many_arguments)]
    pub fn picture(&self, label: String, stem: String, fps: u32, audio: Option<AudioConfig>, tracks: Vec<(String, AudioConfig)>, clock: Ns, clips: Option<Arc<ClipBuffer>>) -> Arc<Picture> {
        let first = self.name(&stem, clock);
        let newest = Mutex::new((self.opts.take_folder.join(&first), false));
        let order = {
            let mut i = self.inner.lock_ok();
            i.pictures += 1;
            i.pictures
        };
        Arc::new(Picture { label, stem, audio, tracks, fps, clock, clips, order, first, newest })
    }

    /// A name for a file that starts at `at`, not taken yet; it is now.
    fn name(&self, stem: &str, at: Ns) -> String {
        let mut i = self.inner.lock_ok();
        let stem = if at > 0 { format!("{stem} (from {})", when(at)) } else { stem.to_string() };
        // (Two in a second: `free_name` numbers the second one.)
        let name = free_name(&stem, &self.ext, |n| i.names.contains(n));
        i.names.insert(name.clone());
        name
    }

    /// A picture's file for the timelines.
    pub fn add(&self, f: ExportFile) {
        self.inner.lock_ok().export.push(f);
    }

    /// `add`, for one that starts during the recording.
    pub fn add_late(&self, f: ExportFile) {
        let mut i = self.inner.lock_ok();
        if !waits(&f, &i.export) {
            i.note(Entry::File(journal_file(&f)));
        }
        i.export.push(f);
    }

    pub fn export(&self) -> Vec<ExportFile> {
        self.inner.lock_ok().export.clone()
    }

    /// Whether source `source` has had a picture in this recording.
    pub fn has_pictures(&self, source: usize) -> bool {
        let i = self.inner.lock_ok();
        i.export.iter().any(|f| f.source == Some(source) && f.crop.is_none() && i.made.contains(&f.path))
    }

    /// Source `source` left the show `at` into the recording: its file ends.
    pub fn source_ended(&self, source: usize, at: Ns) {
        let mut i = self.inner.lock_ok();
        // (Its file that's still going: an earlier one may have ended already.)
        for f in i.export.iter_mut().filter(|f| f.source == Some(source) && f.length.is_none()) {
            f.length = Some(at);
        }
        i.note(Entry::Ends { source, length: at });
    }

    /// The journal, made from the files so far. (Files may be made, and end,
    /// meanwhile: it gets those after.)
    pub fn start_journal(&self, make: impl FnOnce(Vec<ExportFile>) -> Option<Arc<Journal>>) -> Option<Arc<Journal>> {
        let files = {
            let mut i = self.inner.lock_ok();
            i.unwritten = Some(Vec::new());
            i.export.iter().map(journal_file).collect()
        };
        let journal = make(files);
        let mut i = self.inner.lock_ok();
        i.journal = journal.clone();
        for e in i.unwritten.take().into_iter().flatten() {
            i.note(e);
        }
        journal
    }

    pub fn problem(&self, text: String) {
        self.inner.lock_ok().problems.push(text);
    }

    pub fn take_problems(&self) -> Vec<String> {
        std::mem::take(&mut self.inner.lock_ok().problems)
    }

    /// The files' writers, the program's first. (All of them, once the encoders have ended.)
    pub fn take_writers(&self) -> Vec<(String, JoinHandle<Result<Written>>)> {
        let mut writers = std::mem::take(&mut self.inner.lock_ok().writers);
        writers.sort_by_key(|w| w.0);
        writers.into_iter().map(|(_, label, w)| (label, w)).collect()
    }

    /// Makes a file and starts writing it: where its pictures and sound go.
    fn open(&self, p: &Part) -> Sender<MuxMsg> {
        let pic = &p.picture;
        let at = pic.clock + p.start;
        let folder = &self.opts.take_folder;
        let path = if p.proxy { folder.join("Proxies").join(&p.file) } else { folder.join(&p.file) };
        let mut label = pic.label.clone();
        if p.start > 0 {
            label += &format!(", from {}", when(at));
        }
        if p.proxy {
            label += " proxy";
        } else {
            self.made(pic, &path, at, p.size);
        }
        self.opts.drives.file_starts(&label);
        let opts = FileOpts { starts_at: at, tc_seconds: self.opts.tc_seconds.map(|t| t + secs(at)), ..self.opts.clone() };
        let (tx, rx) = unbounded();
        let writer = recorder::spawn_mp4(path, self.brand, pic.fps, pic.audio.clone(), pic.tracks.clone(), rx, self.status.clone(), label.clone(), opts);
        self.inner.lock_ok().writers.push(((pic.order, at, p.proxy), label, writer));
        if pic.audio.is_some() {
            self.sound.join(tx.clone(), !pic.tracks.is_empty(), at);
        }
        tx
    }

    /// `path` is being made for `pic`, `at` into the recording. When that
    /// isn't the file it was going to have, the timelines are told: its first
    /// file starts later than planned, or it carries on in another one. The
    /// close-ups saved as crops of it follow.
    fn made(&self, pic: &Picture, path: &Path, at: Ns, size: (u32, u32)) {
        let mut newest = pic.newest.lock_ok();
        let (was, carries_on) = std::mem::replace(&mut *newest, (path.to_path_buf(), true));
        self.inner.lock_ok().made.insert(path.to_path_buf());
        if was == path {
            return;
        }
        let mut i = self.inner.lock_ok();
        let tc = self.opts.tc_seconds.map(|t| tc_frame(t + secs(at), pic.fps));
        let moved = |f: &ExportFile| {
            let start = if f.crop.is_some() { f.start.max(at) } else { at };
            ExportFile { path: path.to_path_buf(), start, tc_frame: f.tc_frame.and(tc), width: size.0, height: size.1, ..f.clone() }
        };
        let (mut new, mut later) = (Vec::new(), Vec::new());
        let waiting: Vec<bool> = i.export.iter().map(|f| waits(f, &i.export)).collect();
        for (f, waiting) in i.export.iter_mut().zip(waiting).filter(|(f, _)| f.path == was) {
            if waiting {
                *f = moved(f);
                later.push(f.clone());
            } else if !carries_on {
                *f = moved(f);
                new.push(f.clone());
            } else if f.crop.is_none() || f.length.is_none() {
                // (A close-up that has left the show stays with the old file.)
                new.push(ExportFile { length: None, ..moved(f) });
            }
        }
        for f in later {
            i.note(Entry::File(journal_file(&f)));
        }
        for f in new {
            i.note(Entry::File(journal_file(&f)));
            if carries_on {
                i.export.push(f);
            }
        }
        drop(i);
        if !carries_on {
            self.log(LogLevel::Info, format!("{}: its file starts {} into the recording, with its first picture ({})", pic.label, clock_time(at), name_of(path)));
        }
    }

    /// The pictures in `path` end `at` into the recording, before it does.
    fn ended(&self, path: &Path, at: Ns) {
        let mut i = self.inner.lock_ok();
        let mut any = false;
        for f in i.export.iter_mut().filter(|f| f.path == path && f.crop.is_none() && f.length.is_none()) {
            f.length = Some(at);
            any = true;
        }
        if any {
            i.note(Entry::FileEnds { path: PathBuf::from(name_of(path)), length: at });
        }
    }

    fn log(&self, level: LogLevel, text: String) {
        self.status.lock_ok().push(level, text);
    }

    fn alert(&self, text: String) {
        let mut st = self.status.lock_ok();
        st.push(LogLevel::Error, text.clone());
        st.alerts.push(text);
    }

    /// `alert`, for encoders that carried on by themselves: once in a
    /// recording is enough (a driver that was reset stops them all).
    fn alert_once(&self, text: String) {
        if std::mem::replace(&mut self.inner.lock_ok().said, true) {
            self.log(LogLevel::Warning, text);
        } else {
            self.alert(text);
        }
    }

    /// The same, for those that carried on with a slower encoder.
    fn alert_slower(&self, text: String) {
        if std::mem::replace(&mut self.inner.lock_ok().said_slower, true) {
            self.log(LogLevel::Warning, text);
        } else {
            self.alert(text);
        }
    }
}

/// A close-up saved as a crop that joined while its wide camera's encoder
/// was stopped: it's in the timelines from that camera's next file on (and
/// not at all if there never is one).
pub fn waits(f: &ExportFile, files: &[ExportFile]) -> bool {
    f.crop.is_some() && files.iter().any(|w| w.crop.is_none() && w.path == f.path && w.length.is_some_and(|l| l <= f.start))
}

impl Inner {
    fn note(&mut self, e: Entry) {
        match (&self.journal, &mut self.unwritten) {
            (Some(j), _) => j.add(&e),
            (None, Some(waiting)) => waiting.push(e),
            (None, None) => {}
        }
    }
}

/// Which picture of its frame rate is at `t`, and when that one is.
fn slot_at(t: Ns, fps: u32) -> i64 {
    ((t as i128 * fps.max(1) as i128 + NS_PER_SEC as i128 / 2).div_euclid(NS_PER_SEC as i128)) as i64
}

fn slot_time(k: i64, fps: u32) -> Ns {
    k * NS_PER_SEC / fps.max(1) as i64
}

fn secs(t: Ns) -> f64 {
    t as f64 / NS_PER_SEC as f64
}

/// "00:12:03".
fn clock_time(t: Ns) -> String {
    fmt_duration(Duration::from_nanos(t.max(0) as u64))
}

/// The same for a file's name: "00-12-03".
pub fn when(t: Ns) -> String {
    clock_time(t).replace(':', "-")
}

fn name_of(p: &Path) -> String {
    p.file_name().unwrap_or_default().to_string_lossy().to_string()
}

/// One file of a picture (or its proxy), filled by one encoder. Times are
/// the picture's own.
struct Part {
    files: Arc<TakeFiles>,
    picture: Arc<Picture>,
    file: String,
    proxy: bool,
    start: Ns,
    size: (u32, u32),
    st: Mutex<PartState>,
}

#[derive(Default)]
struct PartState {
    /// Where its pictures go, once there is one (that makes the file).
    to: Option<Sender<MuxMsg>>,
    end: Option<Ns>,
    over: bool,
    /// The pictures its encoder has and hasn't handed over yet, by number.
    inside: BTreeMap<i64, VideoFrame>,
    /// How many pictures came out of the encoder, how many it has taken since
    /// the last one, over how long, and when it took the last.
    came: u64,
    waiting: usize,
    quiet: Duration,
    taken: Option<Instant>,
}

/// How a file stops getting pictures.
enum Ends {
    /// Its encoder failed: the file is finished now.
    Failed,
    /// Its source left the show, this far in.
    Left(Ns),
    /// The recording ended.
    Recording,
}

impl Part {
    /// From the encoder (on any thread).
    fn packet(&self, mut p: VideoPacket) {
        let mut st = self.st.lock_ok();
        if st.over {
            return;
        }
        (st.came, st.waiting, st.quiet) = (st.came + 1, 0, Duration::ZERO);
        if let Some(c) = self.picture.clips.as_ref().filter(|_| !self.proxy) {
            c.push(&MuxMsg::Video(p.clone()));
        }
        // (By its number: some encoders round the times.)
        let k = slot_at(p.pts, self.picture.fps);
        st.end = Some(st.end.unwrap_or(0).max(slot_time(k + 1, self.picture.fps)));
        st.inside.retain(|n, _| *n > k);
        // (Never before its start.)
        p.pts = (p.pts - self.start).max(0);
        p.dts = (p.dts - self.start).max(0);
        let _ = st.to.get_or_insert_with(|| self.files.open(self)).send(MuxMsg::Video(p));
    }

    fn made(&self) -> bool {
        self.st.lock_ok().end.is_some()
    }

    /// The encoder is being given `f`. (Not kept any longer than the encoder
    /// has it: these can be a camera's own buffers.)
    fn given(&self, f: &VideoFrame, pts: Ns) {
        let mut st = self.st.lock_ok();
        st.inside.insert(slot_at(pts, self.picture.fps), f.clone());
        while st.inside.len() > KEPT {
            st.inside.pop_first();
        }
    }

    /// The encoder has taken a picture: an error once nothing has come out for
    /// `limit`, though it has more than any keeps inside. (No picture counts
    /// for more than a second: there may have been none to give it for a
    /// while, or the computer slept.)
    fn taken(&self, limit: Duration) -> Result<()> {
        let mut st = self.st.lock_ok();
        let now = Instant::now();
        let since = st.taken.replace(now).map_or(Duration::ZERO, |t| now - t);
        st.waiting += 1;
        st.quiet += since.min(Duration::from_secs(1));
        if st.waiting > KEPT && st.quiet >= limit { Err(silent(limit)) } else { Ok(()) }
    }

    fn came(&self) -> u64 {
        self.st.lock_ok().came
    }

    /// No more pictures: where they ended, if there were any.
    fn finish(&self, how: Ends) -> Option<Ns> {
        let mut st = self.st.lock_ok();
        st.over = true;
        let (to, end) = (st.to.take()?, st.end?);
        let end = match how {
            Ends::Failed => {
                let _ = to.send(MuxMsg::Done(end - self.start));
                end
            }
            Ends::Left(at) => {
                let _ = to.send(MuxMsg::VideoEnd(at - self.start));
                at
            }
            Ends::Recording => return Some(end),
        };
        if !self.proxy {
            self.files.ended(&self.files.opts.take_folder.join(&self.file), self.picture.clock + end);
        }
        Some(end)
    }
}

fn silent(limit: Duration) -> anyhow::Error {
    anyhow!("no video came back for {} seconds", limit.as_secs())
}

/// An encoder on a thread of its own, where it's started, used and let go of:
/// a driver that never answers keeps that thread, not the recording's.
struct Apart {
    ask: Option<Sender<Job>>,
    answers: Receiver<Result<()>>,
    thread: Option<JoinHandle<()>>,
    part: Arc<Part>,
    limit: Duration,
}

enum Job {
    Encode(VideoFrame, Ns, bool),
    Finish,
}

impl Apart {
    /// Starts one for `part`, which fails once it's `SILENT` for `limit`.
    fn start(part: Arc<Part>, limit: Duration, start: impl FnOnce() -> Result<encode::Started> + Send + 'static) -> Result<encode::Started> {
        let (ask, jobs) = unbounded();
        let (answer, answers) = unbounded();
        let (started, start_said) = unbounded();
        let thread = std::thread::Builder::new().name("encoder".into()).spawn(move || {
            let mut enc = match crate::util::guard("the encoder", start) {
                Ok((enc, on, note)) => {
                    let _ = started.send(Ok((on, note)));
                    enc
                }
                Err(e) => return drop(started.send(Err(e))),
            };
            for job in jobs {
                // (The picture is let go of before the answer.)
                let _ = answer.send(crate::util::guard("the encoder", || match job {
                    Job::Encode(f, pts, whole) => enc.encode(&f, pts, whole),
                    Job::Finish => enc.finish(),
                }));
            }
            let _ = crate::util::guard("the encoder", || {
                drop(enc);
                Ok(())
            });
        })?;
        let (on, note) = Self::wait(&start_said, limit * 3, &part)??;
        Ok((Box::new(Apart { ask: Some(ask), answers, thread: Some(thread), part, limit }), on, note))
    }

    /// The answer, unless there's none for `limit`, and no picture either.
    /// (In short steps: a computer that sleeps meanwhile adds only one.)
    fn wait<T>(from: &Receiver<T>, limit: Duration, part: &Part) -> Result<T> {
        let (mut waited, mut came) = (Duration::ZERO, part.came());
        while waited < limit {
            let step = (limit - waited).min(Duration::from_millis(250));
            match from.recv_timeout(step) {
                Ok(t) => return Ok(t),
                Err(RecvTimeoutError::Timeout) => waited += step,
                Err(RecvTimeoutError::Disconnected) => anyhow::bail!("it stopped unexpectedly"),
            }
            let now = part.came();
            if now != came {
                (waited, came) = (Duration::ZERO, now);
            }
        }
        Err(silent(limit))
    }

    fn ask(&self, job: Job, limit: Duration) -> Result<()> {
        let _ = self.ask.as_ref().map(|a| a.send(job));
        Self::wait(&self.answers, limit, &self.part)?
    }
}

impl VideoEncoder for Apart {
    fn encode(&mut self, frame: &VideoFrame, pts: Ns, force_keyframe: bool) -> Result<()> {
        self.ask(Job::Encode(frame.clone(), pts, force_keyframe), self.limit)?;
        self.part.taken(self.limit)
    }

    fn finish(&mut self) -> Result<()> {
        self.ask(Job::Finish, self.limit * 3)
    }
}

impl Drop for Apart {
    /// Waits until the encoder is gone (see `let_go`).
    fn drop(&mut self) {
        self.ask = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// An encoder at work, and its proxy's.
struct Running {
    enc: Box<dyn VideoEncoder>,
    part: Arc<Part>,
    since: Instant,
    proxy: Option<(Box<dyn VideoEncoder>, Arc<Part>)>,
    /// The proxy failed: none for the rest of this file.
    no_proxy: bool,
}

/// An encoder that failed and isn't back yet.
struct Outage {
    /// Where the pictures stopped.
    at: Ns,
    why: String,
}

/// Encodes one picture, starting again (in a new file) when its encoder
/// fails.
pub struct Encoding {
    files: Arc<TakeFiles>,
    picture: Arc<Picture>,
    settings: VideoSettings,
    proxy: Option<ProxyJob>,
    stats: Arc<VideoStats>,
    last_good: Option<VideoFrame>,
    warned_size: bool,
    now: Option<Running>,
    /// What its last encoder ran on, and whether it stopped after starting
    /// (rather than not starting).
    ran_on: Option<&'static str>,
    broke: bool,
    /// Another one took over, and it's the processor's: to be said.
    slower: bool,
    /// Pictures its last encoder took with it, by number: the next one gets
    /// them first.
    again: BTreeMap<i64, VideoFrame>,
    /// Where the pictures in its files end so far.
    end: Ns,
    /// Its files so far.
    made: Vec<String>,
    /// Since an encoder last ran for `RECOVERED`: how many failed, the files
    /// they left, and whether that has been said on screen.
    tries: u32,
    short: u32,
    said: bool,
    next_try: Option<Instant>,
    outage: Option<Outage>,
    /// What stopped it for good.
    over: Option<anyhow::Error>,
    /// `SILENT` (less in tests).
    silent: Duration,
    /// For the notes: the first failure, how many, and what's missing.
    first_stop: Option<(Ns, String)>,
    stops: u32,
    missing: Ns,
}

impl Encoding {
    pub fn new(files: Arc<TakeFiles>, picture: Arc<Picture>, settings: VideoSettings, proxy: Option<ProxyJob>, stats: Arc<VideoStats>) -> Encoding {
        Encoding {
            files,
            picture,
            settings,
            proxy,
            stats,
            last_good: None,
            warned_size: false,
            now: None,
            ran_on: None,
            broke: false,
            slower: false,
            again: BTreeMap::new(),
            end: 0,
            made: Vec::new(),
            tries: 0,
            short: 0,
            said: false,
            next_try: None,
            outage: None,
            over: None,
            silent: SILENT,
            first_stop: None,
            stops: 0,
            missing: 0,
        }
    }

    /// The picture for the slot at `pts`. `carry_on`: an encoder that fails
    /// is started again (not once Stop was pressed: there'd be nothing left
    /// to put in its file).
    pub fn frame(&mut self, f: &VideoFrame, pts: Ns, carry_on: bool) {
        while self.over.is_none() {
            if self.now.is_none() && (!carry_on && self.outage.is_some() || self.next_try.is_some_and(|t| Instant::now() < t)) {
                // (Too old for the next file: given back, as they can be a
                // camera's own buffers.)
                let fps = self.picture.fps;
                self.again.retain(|k, _| pts - slot_time(*k, fps) <= FILL);
                return; // (missing from its files)
            }
            // A crash in the encoder counts as a failure too.
            match crate::util::guard("the encoder", || self.encode(f, pts)) {
                Ok(()) => return self.working(),
                Err(e) => {
                    self.failed(e, pts, carry_on);
                    // (It's in its file after all: it came out as its encoder
                    // was let go of, so the next file doesn't start with it again.)
                    if self.end > pts {
                        return;
                    }
                }
            }
        }
        // (It has given up: nobody will want them.)
        self.again.clear();
    }

    fn encode(&mut self, f: &VideoFrame, pts: Ns) -> Result<()> {
        if self.now.is_none() {
            // First the pictures the last encoder took with it, so its files
            // follow each other with none missing. (One that nobody has any
            // more shows the one before it, or else the next.)
            let fps = self.picture.fps;
            let near = |t: &Ns| (0..=FILL).contains(&(pts - t));
            let from = if pts - self.end <= FILL { self.end.min(pts) } else { self.again.keys().next().map(|k| slot_time(*k, fps)).filter(near).unwrap_or(pts) };
            self.start(f, from)?;
            // (The device came back in another mode meanwhile: not those.)
            self.again.retain(|_, a| (a.width, a.height) == (f.width, f.height));
            for k in slot_at(from, fps)..slot_at(pts, fps) {
                let a = self.again.range(..=k).next_back().or(self.again.first_key_value()).map(|(_, a)| a.clone());
                self.encode_one(&a.unwrap_or_else(|| f.clone()), slot_time(k, fps))?;
            }
        }
        self.encode_one(f, pts)?;
        self.again.clear();
        Ok(())
    }

    /// Starts an encoder for a part. After one failed, "auto" gives the same
    /// one a few tries by itself: the next on the list may be the
    /// processor's, too slow for the rest of the show. Only then the others
    /// (first, if it keeps starting and failing).
    fn start_encoder(&self, part: &Arc<Part>) -> Result<encode::Started> {
        let p = part.clone();
        let sink = Arc::new(move |k| p.packet(k));
        let s = self.settings.clone();
        let (Some(was), true) = (self.ran_on, encode::is_auto(&s.backend)) else { return Apart::start(part.clone(), self.silent, move || encode::start_video(&s, sink)) };
        let mut list = encode::auto_backends(&self.settings);
        if self.tries <= SAME_AGAIN && self.tries > 0 {
            list = vec![was];
        } else if self.broke {
            list.retain(|b| *b != was);
            list.push(was);
        }
        Apart::start(part.clone(), self.silent, move || encode::start_video_on(&s, &list, sink))
    }

    fn start(&mut self, f: &VideoFrame, from: Ns) -> Result<()> {
        (self.settings.width, self.settings.height) = (f.width, f.height);
        self.warned_size = false;
        let pic = &self.picture;
        let file = if from == 0 && self.made.is_empty() { pic.first.clone() } else { self.files.name(&pic.stem, pic.clock + from) };
        let part = self.part(file.clone(), from, false, (f.width, f.height));
        match self.start_encoder(&part) {
            Ok((enc, on, note)) => {
                if let Some(note) = note {
                    self.files.log(LogLevel::Warning, format!("{}: {note}", pic.label));
                }
                if let Some(was) = self.ran_on.replace(on).filter(|was| *was != on) {
                    self.files.log(LogLevel::Warning, format!("{}: made with {} from now on, not {}", pic.label, encode::describe_backend(on), encode::describe_backend(was)));
                    self.slower |= encode::is_hardware(was);
                }
                self.slower &= !encode::is_hardware(on);
                self.now = Some(Running { enc, part, since: Instant::now(), proxy: None, no_proxy: false });
                Ok(())
            }
            Err(e) => {
                self.unused(&file);
                Err(e)
            }
        }
    }

    fn part(&self, file: String, start: Ns, proxy: bool, size: (u32, u32)) -> Arc<Part> {
        Arc::new(Part { files: self.files.clone(), picture: self.picture.clone(), file, proxy, start, size, st: Default::default() })
    }

    /// Nothing was made under this name after all.
    fn unused(&self, file: &str) {
        if file != self.picture.first {
            self.files.inner.lock_ok().names.remove(file);
        }
    }

    fn encode_one(&mut self, f: &VideoFrame, pts: Ns) -> Result<()> {
        // A device that came back in a different mode: keep the file
        // going with the last good picture rather than failing it.
        let f = if (f.width, f.height) != (self.settings.width, self.settings.height) {
            self.stats.resized.fetch_add(1, Ordering::Relaxed);
            if !std::mem::replace(&mut self.warned_size, true) {
                self.files.log(
                    LogLevel::Warning,
                    format!("{}: the source changed to {}×{}; its file repeats the last picture until the next recording", self.picture.label, f.width, f.height),
                );
            }
            match &self.last_good {
                Some(g) => g.clone(),
                None => return Ok(()),
            }
        } else {
            self.last_good = Some(f.clone());
            f.clone()
        };
        let Some(now) = self.now.as_mut() else { return Ok(()) };
        now.part.given(&f, pts);
        now.enc.encode(&f, pts, false)?;
        self.stats.encoded.fetch_add(1, Ordering::Relaxed);
        // The proxy never stops the real file: a problem just ends it.
        if let Err(e) = self.encode_proxy(&f, pts) {
            self.files.log(LogLevel::Warning, format!("{} proxy stopped: {e:#}", self.picture.label));
            if let Some(now) = self.now.as_mut() {
                now.no_proxy = true;
                if let Some((enc, part)) = now.proxy.take() {
                    let_go([enc]);
                    part.finish(Ends::Failed);
                }
            }
        }
        Ok(())
    }

    fn encode_proxy(&mut self, f: &VideoFrame, pts: Ns) -> Result<()> {
        let Some(factor) = self.proxy.as_ref().map(|p| p.factor) else { return Ok(()) };
        if self.now.as_ref().is_none_or(|n| n.no_proxy) {
            return Ok(());
        }
        let small = f.downscaled(factor);
        if self.now.as_ref().is_some_and(|n| n.proxy.is_none()) {
            let main = self.now.as_ref().unwrap().part.clone();
            let part = self.part(main.file.clone(), main.start, true, (small.width, small.height));
            let p = part.clone();
            let s = &mut self.proxy.as_mut().unwrap().settings;
            (s.width, s.height) = (small.width, small.height);
            let s = s.clone();
            let enc = Apart::start(part.clone(), self.silent, move || encode::start_video(&s, Arc::new(move |k| p.packet(k))))?.0;
            self.now.as_mut().unwrap().proxy = Some((enc, part));
        }
        self.now.as_mut().unwrap().proxy.as_mut().unwrap().0.encode(&small, pts, false)
    }

    /// Its encoder failed on the picture at `pts`: the file ends, and when to
    /// try again.
    fn failed(&mut self, e: anyhow::Error, pts: Ns, carry_on: bool) {
        // Said before anything that may take a while.
        let label = &self.picture.label;
        let why = format!("{e:#}");
        self.stats.failed.store(true, Ordering::Relaxed);
        if self.outage.is_none() {
            self.files.log(LogLevel::Error, format!("{label}: {why}"));
        }
        let mut made = false;
        self.broke = self.now.is_some();
        if let Some(now) = self.now.take() {
            if now.since.elapsed() >= RECOVERED {
                (self.tries, self.short, self.said) = (0, 0, false);
            }
            // (Let go of first: it may still hand over what it had. It isn't
            // asked to finish: a broken one can keep us waiting for that,
            // with live pictures coming in.)
            let (small, small_part) = now.proxy.unzip();
            let_go(std::iter::once(now.enc).chain(small));
            let proxy = small_part.is_some_and(|p| p.finish(Ends::Failed).is_some());
            // (What it had, over what the one before it left: those with a
            // number in both were given to it.)
            let ended = now.part.finish(Ends::Failed);
            self.again.append(&mut std::mem::take(&mut now.part.st.lock_ok().inside));
            if let Some(end) = ended {
                made = true;
                self.made.push(now.part.file.clone());
                self.short += 1;
                self.end = end;
            } else if !proxy {
                self.unused(&now.part.file);
            }
            // (Those in its file, and this one, aren't needed again.)
            let fps = self.picture.fps;
            let (from, to) = (slot_at(self.end, fps), slot_at(pts, fps));
            self.again.retain(|k, _| (from..to).contains(k));
        }
        if self.outage.is_none() || made {
            self.stops += 1;
        }
        if self.outage.is_none() {
            // (Where its file ends; with none yet, here.)
            let at = if self.made.is_empty() { pts } else { self.end };
            self.first_stop.get_or_insert((self.picture.clock + at, why.clone()));
            self.outage = Some(Outage { at, why: why.clone() });
        }
        if !carry_on {
            self.over = Some(e);
            return;
        }
        if self.made.len() >= MOST_FILES || self.short >= MOST_SHORT {
            self.files.alert(format!("{label} has stopped recording: making its video keeps failing ({why}). To try again, stop the recording and start a new one."));
            self.over = Some(e);
            return;
        }
        // (The others are waiting: it's their turn now, before anything is said.)
        let others = self.tries == SAME_AGAIN && self.ran_on.is_some() && encode::is_auto(&self.settings.backend) && encode::auto_backends(&self.settings).len() > 1;
        self.next_try = Some(Instant::now() + if others { Duration::ZERO } else { wait_before(self.tries) });
        self.tries += 1;
        if self.tries > SAY_AFTER && !others && !std::mem::replace(&mut self.said, true) {
            self.files.alert(format!("{label} isn't being recorded: making its video stopped ({why}) and won't start again yet. Cutaway keeps trying."));
        }
    }

    /// A picture went in: if it had stopped, it's recording again once the
    /// encoder has handed one over.
    fn working(&mut self) {
        let Some(part) = self.now.as_ref().map(|n| n.part.clone()).filter(|p| self.outage.is_some() && p.made()) else { return };
        let out = self.outage.take().unwrap();
        self.stats.failed.store(false, Ordering::Relaxed);
        self.missing += (part.start - out.at).max(0);
        let (label, file) = (&self.picture.label, &part.file);
        let slower = std::mem::take(&mut self.slower);
        if self.said {
            self.files.log(LogLevel::Info, format!("{label}: recording again, in {file}"));
        } else if !slower {
            self.files.alert_once(format!("{label}: making its video stopped for a moment, and recording carried on by itself in a new file: {file}"));
        }
        if slower {
            self.files.alert_slower(format!("{label}: the graphics card stopped making this video and wouldn't start again, so the processor makes it now, in a new file: {file}. It may not keep up with several files or 4K. To use the graphics card again, stop the recording and start a new one."));
        }
    }

    /// No more pictures. `left`: its source left the show, this far in.
    pub fn finish(mut self, left: Option<Ns>) -> Result<()> {
        let mut result = Ok(());
        if let Some(mut now) = self.now.take() {
            result = crate::util::guard("the encoder", || now.enc.finish());
            // (The proxy is finished even if the main encoder couldn't be.)
            if let Some((enc, _)) = now.proxy.as_mut() {
                let _ = crate::util::guard("the proxy encoder", || enc.finish());
            }
            let how = || left.map_or(Ends::Recording, Ends::Left);
            let (small, small_part) = now.proxy.take().unzip();
            let_go(std::iter::once(now.enc).chain(small));
            if let Some(part) = small_part {
                part.finish(how());
            }
            if now.part.finish(how()).is_some() {
                self.made.push(now.part.file.clone());
            }
        }
        let label = &self.picture.label;
        let gap = self.missing >= NS_PER_SEC / 2;
        if let (Some((at, why)), true) = (&self.first_stop, self.made.len() > 1 || gap) {
            let times = if self.stops > 1 { format!("{} times, first ", self.stops) } else { String::new() };
            let missing = secs(self.missing).max(1.0);
            let stopped = format!("{label}: making its video stopped {times}{} into the recording ({why})", clock_time(*at));
            self.files.problem(match &self.made[..] {
                // (It never got going until then.)
                [one] => format!("{stopped}. The first {missing:.0} s weren't recorded, so its file starts after them: {one}"),
                made => format!("{stopped}, so it's in {} files: {}{}", made.len(), made.join(", "), if gap { format!(". {missing:.0} s in between weren't recorded") } else { String::new() }),
            });
        }
        // Still stopped at the end.
        let stopped = self.over.take().or_else(|| self.outage.take().map(|o| anyhow!("{}", o.why)));
        match (stopped, self.made.is_empty()) {
            (Some(e), true) => Err(anyhow!("{e:#}. No file was written")),
            (Some(e), false) => Err(anyhow!("making its video stopped before the end ({e:#}). The last file plays up to there")),
            (None, true) if result.is_ok() => {
                self.files.problem(format!("{label}: no video arrived, so no file was written"));
                Ok(())
            }
            (None, _) => result,
        }
    }
}

/// Lets go of encoders (one that failed may do so again), each on a thread
/// of its own and for `LET_GO` at most: a driver that hangs would keep this
/// one, and with it the recording, waiting for ever.
fn let_go(encoders: impl IntoIterator<Item = Box<dyn VideoEncoder>>) {
    let (done, all_done) = unbounded::<()>();
    for enc in encoders {
        let done = done.clone();
        let _ = std::thread::Builder::new().name("let go of an encoder".into()).spawn(move || {
            let _ = crate::util::guard("the encoder", || {
                drop(enc);
                Ok(())
            });
            drop(done);
        });
    }
    drop(done);
    // (It ends when they've all let go of their end.)
    let _ = all_done.recv_timeout(LET_GO);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::encode::bad_encoder::{self, Bad, Silent};
    use crate::engine::encode::create_aac;
    use crate::engine::decode::{create_video_decoder, DecoderSetup};
    use crate::engine::recorder::{spawn_audio, spawn_video, video_settings, Marker, Retimer};
    use crate::media::demux::{Mp4Reader, TrackKind};
    use crate::media::{clock, AudioBlock, VideoCodec};
    use std::sync::atomic::AtomicI64;

    const FPS: u32 = 25;

    fn slot(k: i64) -> Ns {
        k * NS_PER_SEC / FPS as i64
    }

    /// Picture number `k`, which it shows as ten bars, light or dark (its
    /// binary digits), so what's in a file can be told from its pictures.
    fn picture(k: i64, pts: Ns) -> VideoFrame {
        let (w, h) = (320, 180);
        let row: Vec<u8> = (0..w).map(|x| if k >> (x / 32) & 1 == 1 { 200 } else { 40 }).collect();
        VideoFrame::new_nv12(w, h, pts, row.repeat(h as usize), vec![128; (w * h / 2) as usize], k as u64)
    }

    /// The numbers of the pictures in a file, in the order they play.
    fn numbers(p: &Path) -> Vec<i64> {
        let mut r = Mp4Reader::open(p).unwrap_or_else(|e| panic!("{} won't open: {e:#}", p.display()));
        let v = r.video().unwrap();
        let TrackKind::Video(vc) = r.tracks[v].kind.clone() else { panic!() };
        let mut dec = create_video_decoder(&DecoderSetup { codec: vc.codec, parameter_sets: vc.parameter_sets, width: vc.width, height: vc.height, output: (vc.width, vc.height) }).unwrap();
        let mut out = Vec::new();
        for i in 0..r.tracks[v].samples.len() {
            let (pts, data) = (r.tracks[v].pts(i), r.read(v, i).unwrap());
            dec.decode(&data, pts, &mut out).unwrap();
        }
        dec.flush(&mut out).unwrap();
        out.sort_by_key(|f| f.pts);
        let number = |f: &VideoFrame| {
            let mut n = 0;
            f.pixels.with_planes(|p| {
                let row = &p.y[f.height as usize / 2 * p.y_stride..];
                n = (0..10).filter(|b| row[((b * 2 + 1) * f.width / 20) as usize] > 120).map(|b| 1i64 << b).sum();
            });
            n
        };
        out.iter().map(number).collect()
    }

    /// How many pictures this computer's encoder keeps inside it before the
    /// first comes out (none for the one on Linux, several for Windows' own).
    fn keeps_back() -> i64 {
        static KEEPS: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
        *KEEPS.get_or_init(|| {
            let out = Arc::new(Mutex::new(0));
            let o = out.clone();
            let s = VideoSettings { width: 320, height: 180, ..video_settings(VideoCodec::H264, FPS, 900, "auto") };
            let mut enc = encode::create_video(&s, Arc::new(move |_| *o.lock_ok() += 1)).unwrap();
            for k in 0..60 {
                enc.encode(&picture(k, slot(k)), slot(k), false).unwrap();
            }
            // (One that hands them over from another thread gets a moment.)
            std::thread::sleep(Duration::from_millis(200));
            let n = 60 - *out.lock_ok();
            n
        })
    }

    /// The Program's file that starts with picture `n`.
    fn from(n: usize) -> String {
        format!("Program (from {}).mp4", when(slot(n as i64)))
    }

    /// A take folder with a backup, on a time of day of 01:00:00.
    struct Rig {
        dir: PathBuf,
        files: Arc<TakeFiles>,
        status: Arc<Mutex<Status>>,
    }

    impl Rig {
        fn new(name: &str) -> Rig {
            let dir = std::env::temp_dir().join(format!("cutaway-parts-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for d in ["take/Proxies", "backup/Proxies"] {
                std::fs::create_dir_all(dir.join(d)).unwrap();
            }
            let opts = FileOpts {
                take_folder: dir.join("take"),
                backup_folder: Some(dir.join("backup")),
                tc_seconds: Some(3600.0),
                tc_date: Default::default(),
                markers: Default::default(),
                starts_at: 0,
                drives: Default::default(),
            };
            let status = Arc::new(Mutex::new(Status::default()));
            let files = TakeFiles::new(opts, Brand::Mp4, "mp4", status.clone(), SoundFan::new(None));
            Rig { dir, files, status }
        }

        /// The Program, as a recording sets it up.
        fn program(&self, audio: Option<AudioConfig>) -> Arc<Picture> {
            self.record("Program", None, audio)
        }

        fn record(&self, stem: &str, source: Option<usize>, audio: Option<AudioConfig>) -> Arc<Picture> {
            let p = self.files.picture(stem.into(), stem.into(), FPS, audio.clone(), Vec::new(), 0, None);
            self.files.add(ExportFile {
                path: self.dir.join("take").join(p.first_file()),
                name: stem.into(),
                width: 320,
                height: 180,
                fps: FPS,
                has_audio: audio.is_some(),
                source,
                tc_frame: Some(tc_frame(3600.0, FPS)),
                length: None,
                clean: false,
                start: 0,
                crop: None,
            });
            p
        }

        fn encoding(&self, p: Arc<Picture>, kbps: u32) -> (Encoding, Arc<VideoStats>) {
            let stats = Arc::new(VideoStats::default());
            (Encoding::new(self.files.clone(), p, video_settings(VideoCodec::H264, FPS, kbps, "auto"), None, stats.clone()), stats)
        }

        /// Closes the files: what's in each, by name, in order.
        fn close(&self) -> Vec<(String, usize)> {
            self.files.sound.close();
            let mut out = Vec::new();
            for (label, w) in self.files.take_writers() {
                let w = w.join().unwrap().unwrap_or_else(|e| panic!("{label}: {e:#}"));
                assert!(w.problem.is_none(), "{label}: {:?}", w.problem);
                let copy = self.dir.join("backup").join(w.path.strip_prefix(self.dir.join("take")).unwrap());
                let n = pictures(&w.path);
                assert_eq!(pictures(&copy), n, "the backup's {} is the same", copy.display());
                out.push((w.path.strip_prefix(self.dir.join("take")).unwrap().to_string_lossy().replace('\\', "/"), n));
            }
            out
        }

        /// The rule for every file of a picture, whatever its encoders kept
        /// inside them: each picture from `first` on is there once, in
        /// order, and each file starts, on the timelines and in its
        /// timecode, right where the one before ends. How many there are.
        fn once_each(&self, first: i64) -> i64 {
            let mut next = first;
            for f in self.files.export() {
                assert_eq!((f.start, f.tc_frame), (slot(next), Some(3600 * FPS + next as u32)), "{}", f.path.display());
                let got = numbers(&f.path);
                assert_eq!(got, (next..next + got.len() as i64).collect::<Vec<_>>(), "{}", f.path.display());
                next += got.len() as i64;
                assert!(f.length.is_none_or(|l| l == slot(next)), "{} ends at {:?}, not {}", f.path.display(), f.length, slot(next));
            }
            next - first
        }

        /// What's in the take folder (not the proxies).
        fn on_disk(&self) -> usize {
            std::fs::read_dir(self.dir.join("take")).unwrap().filter(|e| e.as_ref().unwrap().path().is_file()).count()
        }

        fn alerts(&self) -> Vec<String> {
            self.status.lock_ok().alerts.clone()
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// How many pictures a finished file has: it opens, starts with a
    /// keyframe, and ffmpeg (if it's here) decodes every one of them.
    fn pictures(p: &Path) -> usize {
        let r = Mp4Reader::open(p).unwrap_or_else(|e| panic!("{} won't open: {e:#}", p.display()));
        let v = r.video().unwrap();
        let n = r.tracks[v].samples.len();
        assert!(r.tracks[v].samples[0].sync, "{} starts with a whole picture", p.display());
        let args = ["-map", "0:v", "-f", "null", "-"];
        if let Ok(o) = std::process::Command::new("ffmpeg").args(["-v", "error", "-stats", "-i"]).arg(p).args(args).output() {
            let said = String::from_utf8_lossy(&o.stderr).replace('\r', "\n");
            let last = said.lines().rfind(|l| l.contains("frame=")).unwrap_or_default().to_string();
            let got = last.split("frame=").nth(1).and_then(|s| s.split_whitespace().next()).unwrap_or_default().to_string();
            assert_eq!(got, n.to_string(), "{}: {said}", p.display());
            assert!(!said.lines().any(|l| !l.trim().is_empty() && !l.contains("frame=")), "{}: {said}", p.display());
        }
        n
    }

    /// A file's sound (left), as an editor hears it, if ffmpeg is here.
    fn sound_of(p: &Path) -> Option<Vec<f32>> {
        let o = std::process::Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(p).args(["-map", "0:a:0", "-af", "aresample=async=1000:first_pts=0", "-f", "f32le", "-ac", "2", "-ar", "48000", "-"]).output().ok()?;
        assert!(o.stderr.is_empty(), "{}", String::from_utf8_lossy(&o.stderr));
        Some(o.stdout.chunks_exact(8).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect())
    }

    /// `secs` of sound from `t0`: quiet, with a click at each of `clicks`.
    fn clicks(t0: Ns, secs: f64, clicks: &[f64]) -> Vec<AudioBlock> {
        let mut all = vec![0f32; (secs * 48_000.0) as usize * 2];
        for c in clicks {
            let at = (c * 48_000.0) as usize;
            for k in 0..96 {
                let v = if k / 12 % 2 == 0 { 0.8 } else { -0.8 };
                (all[(at + k) * 2], all[(at + k) * 2 + 1]) = (v, v);
            }
        }
        all.chunks(960).enumerate().map(|(i, b)| AudioBlock { pts: t0 + i as i64 * 10_000_000, rate: 48_000, channels: 2, samples: b.to_vec() }).collect()
    }

    fn mix(rig: &Rig, t0: Ns, t1: &Arc<AtomicI64>, kbps: u32, blocks: Vec<AudioBlock>) -> (AudioConfig, JoinHandle<Result<()>>) {
        let aac = create_aac(48_000, 2, kbps).unwrap();
        let cfg = aac.config();
        let (tx, rx) = unbounded();
        let make = Box::new(move || create_aac(48_000, 2, kbps));
        let h = spawn_audio("The mix".into(), rx, t0, t1.clone(), aac, make, rig.files.clone(), None, false, rig.status.clone());
        for b in blocks {
            tx.send(b).unwrap();
        }
        (cfg, h)
    }

    /// The encoder fails on the 41st picture, with a few still inside it
    /// (none, three, or four and handing over on its own thread as a graphics
    /// card's does; and as many as this computer's keeps). The file ends
    /// cleanly at the last one that came out, and the rest is in a second one
    /// that starts right there: every picture is in one of them, once, each
    /// has the sound for its own stretch, and the timelines, the backup and
    /// the notes know of both.
    #[test]
    fn a_failed_encoder_carries_on_in_a_new_file() {
        for (kbps, inside, on_a_thread) in [(911, 3, false), (931, 0, false), (932, 4, false), (933, 4, true)] {
            let rig = Rig::new(&format!("carries-on-{kbps}"));
            rig.files.opts.markers.lock_ok().push(Marker { at: slot(75), name: "News".into(), scene: "Wide".into(), clip: false });
            bad_encoder::set(kbps, Bad { fails_after: vec![40], takes_with_it: inside, on_a_thread, ..Default::default() });
            let t0 = clock::now() - 20 * NS_PER_SEC;
            let t1 = Arc::new(AtomicI64::new(t0 + slot(100)));
            let (cfg, sound) = mix(&rig, t0, &t1, 128, clicks(t0, 4.5, &[0.6, 3.0]));
            // (Recording until all the pictures are in.)
            let video_t1 = Arc::new(AtomicI64::new(i64::MAX));
            let (tx, rx) = unbounded();
            let stats = Arc::new(VideoStats::default());
            let job = spawn_video(rig.program(Some(cfg)), rig.files.clone(), rx, video_settings(VideoCodec::H264, FPS, kbps, "auto"), Some(Retimer::new(t0, FPS, 0)), t0, video_t1.clone(), stats.clone(), None);
            for k in 0..100 {
                tx.send(picture(k, t0 + slot(k))).unwrap();
            }
            let begun = Instant::now();
            while stats.encoded.load(Ordering::Relaxed) < 100 + inside as u64 || !tx.is_empty() || stats.backlog.load(Ordering::Relaxed) > 0 {
                assert!(begun.elapsed() < Duration::from_secs(60), "{} encoded", stats.encoded.load(Ordering::Relaxed));
                std::thread::sleep(Duration::from_millis(5));
            }
            video_t1.store(t0 + slot(100), Ordering::Relaxed);
            drop(tx);
            job.join().unwrap().unwrap();
            sound.join().unwrap().unwrap();
            assert!(!stats.failed.load(Ordering::Relaxed), "it's recording again");
            assert_eq!(bad_encoder::started(kbps), 2);

            let got = rig.close();
            let n = got[0].1;
            assert!((20..=40 - inside).contains(&n), "{got:?}");
            if cfg!(not(any(target_os = "macos", windows))) {
                assert_eq!(n, 40 - inside, "up to the last one that came out");
            }
            let second = from(n);
            assert_eq!(got, [("Program.mp4".to_string(), n), (second.clone(), 100 - n)]);
            assert_eq!(rig.once_each(0), 100);
            let x = rig.files.export();
            assert_eq!(x.iter().map(|f| (name_of(&f.path), f.start, f.length)).collect::<Vec<_>>(), [("Program.mp4".to_string(), 0, Some(slot(n as i64))), (second.clone(), slot(n as i64), None)]);
            // Said once on screen; the notes say what's where.
            let said = rig.alerts();
            assert_eq!(said.len(), 1, "{said:?}");
            assert!(said[0].contains(&format!("recording carried on by itself in a new file: {second}")), "{said:?}");
            let notes = rig.files.take_problems();
            assert_eq!(notes.len(), 1, "{notes:?}");
            assert!(notes[0].starts_with(&format!("Program: making its video stopped {} into the recording", clock_time(slot(n as i64)))) && notes[0].ends_with(&format!("so it's in 2 files: Program.mp4, {second}")), "{notes:?}");
            // Each click is in the file for its moment, where the picture is.
            for (file, frames, click) in [("Program.mp4", n, 0.6), (&second, 100 - n, 3.0 - n as f64 / 25.0)] {
                let p = rig.dir.join("take").join(file);
                let long = crate::media::mp4::duration_secs(&p).unwrap();
                assert!((long - secs(slot(frames as i64))).abs() < 0.002, "{file}: {long} s for {frames} pictures");
                let Some(heard) = sound_of(&p) else { continue };
                assert!((heard.len() as f64 / 48_000.0 - long).abs() < 0.03, "{file}: {} of sound for {long} s of picture", heard.len());
                let peak = heard.iter().fold(0.0f32, |m, v| m.max(v.abs()));
                assert!(peak > 0.2, "{file}: no click ({peak})");
                let loud: Vec<usize> = (0..heard.len()).filter(|&i| heard[i].abs() > peak / 2.0).collect();
                let at = |i: usize| i as f64 / 48_000.0;
                assert!((at(loud[0]) - click).abs() < 0.002 && at(*loud.last().unwrap()) - click < 0.005, "{file}: the click at {} to {}, not {click}", at(loud[0]), at(*loud.last().unwrap()));
            }
            // The time of day in the second file itself.
            if let Ok(o) = std::process::Command::new("ffprobe").args(["-v", "error", "-show_entries", "stream_tags=timecode", "-of", "csv=p=0"]).arg(rig.dir.join("take").join(&second)).output() {
                let want = format!("01:00:0{}:{:02}", n / 25, n % 25);
                assert!(String::from_utf8_lossy(&o.stdout).contains(&want), "{want} in {}", String::from_utf8_lossy(&o.stdout));
            }
            // Chapters count from each file's own start.
            let part = |m: &str, start: Ns| recorder::file_chapters(&rig.files.opts.markers.lock_ok(), start).iter().any(|c| c.0 == slot(75 - n as i64) && c.1 == m);
            assert!(part("News", slot(n as i64)));
        }
    }

    /// An encoder that crashes (rather than say what's wrong) is no
    /// different, and neither is one that fails before its first picture.
    #[test]
    fn a_crash_in_the_encoder_carries_on_too() {
        for (kbps, after, inside) in [(912, 10 + keeps_back(), 0), (934, 14 + keeps_back(), 4), (913, 0, 0)] {
            let rig = Rig::new(&format!("crash-{kbps}"));
            bad_encoder::set(kbps, Bad { fails_after: vec![after as u32], takes_with_it: inside, panics: true, ..Default::default() });
            let (mut e, stats) = rig.encoding(rig.program(None), kbps);
            for k in 0..50 {
                e.frame(&picture(k, slot(k)), slot(k), true);
            }
            e.finish(None).unwrap();
            let got = rig.close();
            if after == 0 {
                assert_eq!(got, [("Program.mp4".to_string(), 50)], "nothing was in it, so its name is used again");
                assert_eq!(rig.files.export().len(), 1);
            } else {
                let n = got[0].1;
                assert!((1..=after as usize).contains(&n), "{got:?}");
                assert_eq!(got, [("Program.mp4".to_string(), n), (from(n), 50 - n)]);
            }
            assert_eq!(rig.once_each(0), 50);
            assert!(!stats.failed.load(Ordering::Relaxed));
        }
    }

    /// An encoder that starts and fails, over and over, stops after a few
    /// short files, says so once, and each of them plays.
    #[test]
    fn a_broken_encoder_doesnt_fill_the_folder() {
        for (kbps, inside) in [(914, 0), (935, 4)] {
            let rig = Rig::new(&format!("broken-{inside}"));
            // (Three pictures come out of each. One that fails before its
            // first leaves no file, so it's tried again for as long as it takes.)
            bad_encoder::set(kbps, Bad { always: Some((3 + inside + keeps_back()) as u32), takes_with_it: inside as usize, ..Default::default() });
            let (mut e, stats) = rig.encoding(rig.program(None), kbps);
            let begun = Instant::now();
            let mut k = 0;
            while e.over.is_none() {
                assert!(begun.elapsed() < Duration::from_secs(60));
                e.frame(&picture(k, slot(k)), slot(k), true);
                k += 1;
                std::thread::sleep(Duration::from_millis(1));
            }
            // (And no more once it has given up.)
            for k in k..k + 200 {
                e.frame(&picture(k, slot(k)), slot(k), true);
            }
            assert!(stats.failed.load(Ordering::Relaxed), "the health panel says so");
            let err = format!("{:#}", e.finish(None).unwrap_err());
            assert!(err.contains("making its video stopped before the end (the driver was reset)"), "{err}");
            let got = rig.close();
            assert_eq!(got.len(), MOST_SHORT as usize, "{got:?}");
            assert!(got.iter().all(|f| f.1 >= 3), "{got:?}");
            assert_eq!(rig.on_disk(), MOST_SHORT as usize, "nothing else was left there");
            assert_eq!(got.iter().map(|f| &f.0).collect::<HashSet<_>>().len(), got.len(), "a name each");
            let said = rig.alerts();
            assert_eq!(said.iter().filter(|a| a.contains("Program has stopped recording")).count(), 1, "{said:?}");
            assert!(said.len() <= 3, "{said:?}");
            // The timelines have each where it was.
            let x = rig.files.export();
            assert_eq!(x.len(), got.len());
            for w in x.windows(2) {
                assert!(w[0].start < w[1].start && w[0].length.unwrap() <= w[1].start, "{x:?}");
            }
        }
    }

    /// Failures far apart aren't a broken encoder: each time it carries on,
    /// up to the most files a picture gets.
    #[test]
    fn failures_far_apart_each_carry_on() {
        let rig = Rig::new("far-apart");
        bad_encoder::set(915, Bad { always: Some((7 + keeps_back()) as u32), takes_with_it: 2, ..Default::default() });
        let (mut e, _) = rig.encoding(rig.program(None), 915);
        let Some(long_ago) = Instant::now().checked_sub(RECOVERED) else { return };
        let mut k = 0;
        while e.over.is_none() {
            assert!(k < 1000);
            e.frame(&picture(k, slot(k)), slot(k), true);
            if let Some(n) = e.now.as_mut() {
                n.since = long_ago;
            }
            k += 1;
        }
        assert!(e.finish(None).is_err());
        rig.files.sound.close();
        let got: Vec<String> = rig.files.take_writers().into_iter().map(|(_, w)| name_of(&w.join().unwrap().unwrap().path)).collect();
        assert_eq!(got.len(), MOST_FILES);
        // Not one picture missing up to the end of the last file.
        assert!(rig.once_each(0) >= k - 1 - 2 - keeps_back());
        assert!(got.iter().any(|f| f == "Program (from 00-00-01)_2.mp4"), "two in one second: {got:?}");
    }

    /// No encoder will start for a while: no empty files, it's said once
    /// that nothing is being recorded, and it carries on when one does.
    #[test]
    fn an_encoder_that_wont_start_is_tried_again() {
        let rig = Rig::new("refused");
        let first = 10 + keeps_back();
        bad_encoder::set(916, Bad { fails_after: vec![first as u32], refuses: 5, ..Default::default() });
        let (mut e, stats) = rig.encoding(rig.program(None), 916);
        let begun = Instant::now();
        let mut k = 0;
        let mut after = 0;
        while after < 20 {
            assert!(begun.elapsed() < Duration::from_secs(60));
            e.frame(&picture(k, slot(k)), slot(k), true);
            if k > first && e.outage.is_none() {
                after += 1;
            } else if k > first {
                assert!(stats.failed.load(Ordering::Relaxed));
            }
            k += 1;
            // (A second of pictures for each of these.)
            if k % 25 == 0 {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        e.finish(None).unwrap();
        let got = rig.close();
        assert_eq!((got.len(), rig.on_disk()), (2, 2), "{got:?}");
        let n = got[0].1 as i64;
        assert!((1..=first).contains(&n), "{got:?}");
        let x = rig.files.export();
        assert_eq!((x[0].length, x[1].start), (Some(slot(n)), slot(k - got[1].1 as i64)), "the gap is a gap");
        assert_eq!(numbers(&x[0].path), (0..n).collect::<Vec<_>>());
        // (A picture's number starts again after 1023.)
        assert_eq!(numbers(&x[1].path), (k - got[1].1 as i64..k).map(|k| k % 1024).collect::<Vec<_>>());
        let said = rig.alerts();
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].starts_with("Program isn't being recorded: making its video stopped") && said[0].ends_with("Cutaway keeps trying."), "{said:?}");
        let notes = rig.files.take_problems();
        assert!(notes[0].contains("s in between weren't recorded"), "{notes:?}");
    }

    /// The pictures a failed encoder had can be a camera's own buffers: they
    /// aren't kept for longer than the next file could use them, nor once
    /// it has given up.
    #[test]
    fn pictures_arent_kept_while_an_encoder_stays_stopped() {
        let rig = Rig::new("gives-back");
        let first = 10 + 4 + keeps_back();
        bad_encoder::set(956, Bad { fails_after: vec![first as u32], takes_with_it: 4, refuses: u32::MAX, ..Default::default() });
        let (mut e, _) = rig.encoding(rig.program(None), 956);
        let mut had = Vec::new();
        for k in 0..first {
            let f = picture(k, slot(k));
            had.push(Arc::downgrade(&f.pixels));
            e.frame(&f, slot(k), true);
        }
        let held = |e: &Encoding| (e.again.len(), had.iter().filter(|p| p.strong_count() > 0).count());
        for k in first..first + 3 {
            e.frame(&picture(k, slot(k)), slot(k), true);
        }
        assert!(e.now.is_none() && e.again.len() >= 4, "the next file could still have them: {:?}", held(&e));
        for k in first + 3..first + 2 * FPS as i64 {
            e.frame(&picture(k, slot(k)), slot(k), true);
        }
        assert!(e.now.is_none() && e.over.is_none());
        assert_eq!(held(&e), (0, 0), "it's still stopped");

        // Given up on, with pictures inside.
        bad_encoder::set(957, Bad { always: Some((7 + keeps_back()) as u32), takes_with_it: 4, ..Default::default() });
        let (mut e, _) = rig.encoding(rig.record("Cam", Some(1), None), 957);
        e.short = MOST_SHORT - 1;
        let mut k = 0;
        while e.over.is_none() {
            assert!(k < 1000);
            e.frame(&picture(k, slot(k)), slot(k), true);
            k += 1;
        }
        assert!(k > 5 && e.again.is_empty(), "it has given up: {k}");
    }

    /// On Automatic, the encoder that failed is given a few seconds (a
    /// graphics driver that was reset is soon back) before another takes
    /// over: the processor's might not keep up for the rest of the show.
    #[test]
    fn the_encoder_that_failed_is_tried_again_before_another() {
        let rig = Rig::new("same-again");
        bad_encoder::set(936, Bad { kinds: vec!["nvenc", "mf-sw"], fails_after: vec![(10 + keeps_back()) as u32], refuses: 2, ..Default::default() });
        let (mut e, _) = rig.encoding(rig.program(None), 936);
        let begun = Instant::now();
        let mut k = 0;
        while bad_encoder::ran(936).len() < 2 || e.outage.is_some() {
            assert!(begun.elapsed() < Duration::from_secs(60));
            e.frame(&picture(k % 1000, slot(k)), slot(k), true);
            k += 1;
            std::thread::sleep(Duration::from_millis(1));
        }
        e.finish(None).unwrap();
        assert_eq!(bad_encoder::ran(936), ["nvenc", "nvenc"]);
        assert_eq!(rig.close().len(), 2);
        let said = rig.alerts();
        assert!(said.len() == 1 && !said[0].contains("processor"), "{said:?}");
    }

    /// When it stays broken, whether it won't start or starts and fails each
    /// time, the next one takes over, and it's said on screen when that's
    /// the processor's.
    #[test]
    fn another_encoder_takes_over_when_it_stays_broken() {
        let keeps = keeps_back() as u32;
        let wont_start = Bad { fails_after: vec![10 + keeps], refuses: 1_000_000, ..Default::default() };
        let wont_last = Bad { always: Some(3 + keeps), ..Default::default() };
        for (kbps, bad, ran) in [(937, wont_start, vec!["nvenc", "mf-sw"]), (938, wont_last, vec!["nvenc", "nvenc", "nvenc", "nvenc", "mf-sw"])] {
            let rig = Rig::new(&format!("takes-over-{kbps}"));
            bad_encoder::set(kbps, Bad { kinds: vec!["nvenc", "mf-sw"], ..bad });
            let (mut e, stats) = rig.encoding(rig.program(None), kbps);
            let begun = Instant::now();
            let mut k = 0;
            while bad_encoder::ran(kbps).last() != Some(&"mf-sw") || e.outage.is_some() {
                assert!(begun.elapsed() < Duration::from_secs(60), "{:?}", bad_encoder::ran(kbps));
                e.frame(&picture(k % 1000, slot(k)), slot(k), true);
                k += 1;
                std::thread::sleep(Duration::from_millis(1));
            }
            for k in k..k + 30 {
                e.frame(&picture(k % 1000, slot(k)), slot(k), true);
            }
            assert!(!stats.failed.load(Ordering::Relaxed));
            e.finish(None).unwrap();
            assert_eq!(bad_encoder::ran(kbps), ran);
            assert_eq!(rig.close().len(), ran.len());
            let said = rig.alerts();
            assert_eq!(said.iter().filter(|a| a.contains("the processor") && a.contains("Program")).count(), 1, "{said:?}");
            assert!(!said.iter().any(|a| a.contains("isn't being recorded")), "it is: {said:?}");
        }
    }

    /// A broken encoder that never comes back from being let go of (its
    /// driver hangs) is said first, and the picture carries on without it.
    #[test]
    fn an_encoder_that_hangs_as_its_let_go_of_doesnt_stop_the_picture() {
        let rig = Rig::new("hangs");
        let (mut e, stats) = rig.encoding(rig.program(None), 939);
        let (free, held) = unbounded::<()>();
        let (status, seen) = (rig.status.clone(), Arc::new(Mutex::new(None)));
        let (st, sn) = (stats.clone(), seen.clone());
        let hang = Arc::new(move || {
            // (Only the first: what's known by the time it hangs.)
            if sn.lock_ok().is_some() {
                return;
            }
            let logged = status.lock_ok().log.iter().any(|l| format!("{l:?}").contains("Program: the driver was reset"));
            *sn.lock_ok() = Some((st.failed.load(Ordering::Relaxed), logged));
            let _ = held.recv_timeout(Duration::from_secs(120));
        });
        let after = 10 + keeps_back();
        bad_encoder::set(939, Bad { fails_after: vec![after as u32], takes_with_it: 2, dropped: Some(hang), ..Default::default() });
        let begun = Instant::now();
        for k in 0..after + 20 {
            e.frame(&picture(k, slot(k)), slot(k), true);
        }
        e.finish(None).unwrap();
        assert!(begun.elapsed() < Duration::from_secs(60), "it didn't wait for it: {:?}", begun.elapsed());
        assert_eq!(*seen.lock_ok(), Some((true, true)), "said, and in the health panel, before it was let go of");
        assert_eq!(rig.close().len(), 2);
        assert_eq!(rig.once_each(0), after + 20);
        drop(free);
    }

    /// An encoder whose driver goes silent, without an error: it takes
    /// pictures and gives nothing back, or never comes back at all. The
    /// recording carries on in a new file, as after any other failure.
    #[test]
    fn an_encoder_that_goes_silent_has_failed() {
        for (kbps, silent) in [(951, vec![Silent::Swallows(20)]), (952, vec![Silent::Hangs(20)]), (953, vec![Silent::Hangs(20), Silent::AtTheStart])] {
            let rig = Rig::new(&format!("silent-{kbps}"));
            let (mut e, stats) = rig.encoding(rig.program(None), kbps);
            e.silent = Duration::from_millis(600);
            bad_encoder::set(kbps, Bad { goes_silent: silent.clone(), ..Default::default() });
            let begun = Instant::now();
            let mut k = 0;
            while e.now.is_none() || k < 20 || e.outage.is_some() || e.made.is_empty() {
                assert!(begun.elapsed() < Duration::from_secs(60), "{silent:?}: {k} pictures in, {:?}", rig.alerts());
                e.frame(&picture(k, slot(k)), slot(k), true);
                if k == 10 {
                    // (It was said to have stopped, on another drive.)
                    rig.files.opts.drives.file_stopped("Program");
                }
                k += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            for _ in 0..10 {
                e.frame(&picture(k, slot(k)), slot(k), true);
                k += 1;
            }
            assert!(!stats.failed.load(Ordering::Relaxed), "it's recording again");
            e.finish(None).unwrap();
            assert_eq!(bad_encoder::started(kbps) as usize, silent.len() + 1);
            assert_eq!(rig.alerts().iter().filter(|a| a.contains("carried on by itself in a new file")).count(), 1, "{:?}", rig.alerts());
            assert!(rig.files.take_problems()[0].contains("(no video came back for"));
            assert!(rig.files.opts.drives.still_stopped().is_empty(), "its new file is being recorded");
            let got = rig.close();
            // (What the encoder still had inside is in the second one: Windows' own keeps a few.)
            let n = got[0].1 as i64;
            assert!(got.len() == 2 && got[0].0 == "Program.mp4" && (20 - keeps_back()..=20).contains(&n), "{got:?}");
            let second = &rig.files.export()[1];
            assert_eq!(numbers(&second.path).last(), Some(&(k - 1)), "{silent:?}");
            // It goes on with the picture that was waited for, or the first
            // that's still there. (A short hole before it is filled.)
            match silent[..] {
                [Silent::Hangs(_)] => assert_eq!(rig.once_each(0), k, "nothing is missing"),
                [Silent::Swallows(_)] => assert!((slot(n)..=slot(numbers(&second.path)[0])).contains(&second.start)),
                _ => assert_eq!(second.start, slot(n)),
            }
        }
    }

    /// Nor does one that never finishes keep the recording from being saved.
    #[test]
    fn an_encoder_that_never_finishes_isnt_waited_for() {
        let rig = Rig::new("never-finishes");
        let (mut e, _) = rig.encoding(rig.program(None), 954);
        // (Each picture has only this long: a busy machine needs more than a moment.)
        e.silent = Duration::from_secs(1);
        bad_encoder::set(954, Bad { goes_silent: vec![Silent::AtTheEnd], ..Default::default() });
        for k in 0..30 {
            e.frame(&picture(k, slot(k)), slot(k), true);
        }
        let begun = Instant::now();
        assert!(e.finish(None).unwrap_err().to_string().contains("no video came back"));
        assert!(begun.elapsed() < Duration::from_secs(60), "{:?}", begun.elapsed());
        let got = rig.close();
        assert!(got.len() == 1 && got[0].0 == "Program.mp4" && (30 - keeps_back()..=30).contains(&(got[0].1 as i64)), "{got:?}");
    }

    /// An encoder that keeps as many pictures inside as any may isn't taken
    /// for a silent one: not while it fills up slowly, nor when there's
    /// nothing to give it for a while (or the computer slept) and it goes on.
    #[test]
    fn a_slow_start_or_a_pause_isnt_silence() {
        let rig = Rig::new("pauses");
        let (mut e, _) = rig.encoding(rig.program(None), 955);
        e.silent = Duration::from_millis(300);
        // (A Mac's hands them over a moment later, from another thread.)
        let inside = KEPT - keeps_back() as usize - if cfg!(target_os = "macos") { 4 } else { 0 };
        bad_encoder::set(955, Bad { takes_with_it: inside, ..Default::default() });
        for k in 0..60 {
            std::thread::sleep(Duration::from_millis(if k >= 20 && k % 20 == 0 { 300 } else { 20 }));
            e.frame(&picture(k, slot(k)), slot(k), true);
        }
        e.finish(None).unwrap();
        assert_eq!(bad_encoder::started(955), 1);
        assert_eq!(rig.close(), [("Program.mp4".to_string(), 60)]);
        // Each picture counts for a second at most, however long it was.
        let part = rig.files.picture("Cam".into(), "Cam".into(), FPS, None, Vec::new(), 0, None);
        let part = Part { files: rig.files.clone(), picture: part, file: String::new(), proxy: false, start: 0, size: (320, 180), st: Default::default() };
        for _ in 0..KEPT + 4 {
            part.taken(SILENT).unwrap();
        }
        part.st.lock_ok().taken = Instant::now().checked_sub(Duration::from_secs(3600));
        part.taken(SILENT).unwrap();
        part.st.lock_ok().quiet = SILENT;
        assert!(part.taken(SILENT).is_err(), "and then it has failed");
    }

    /// The Program's encoder only starts a few seconds in, so its one file
    /// starts late: the notes say what's missing.
    #[test]
    fn one_file_that_starts_late_is_in_the_notes() {
        let rig = Rig::new("starts-late");
        bad_encoder::set(940, Bad { refuses_first: 3, ..Default::default() });
        let (mut e, _) = rig.encoding(rig.program(None), 940);
        let begun = Instant::now();
        let mut k = 0;
        while e.now.is_none() {
            assert!(begun.elapsed() < Duration::from_secs(60));
            e.frame(&picture(k % 1000, slot(k)), slot(k), true);
            k += 1;
            if k % 50 == 0 {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let start = k - 1;
        for k in k..k + 20 {
            e.frame(&picture(k % 1000, slot(k)), slot(k), true);
        }
        e.finish(None).unwrap();
        let file = from(start as usize);
        assert_eq!(rig.close(), [(file.clone(), 21)]);
        let notes = rig.files.take_problems();
        assert_eq!(notes.len(), 1, "{notes:?}");
        let gap = secs(slot(start)).round();
        assert!(notes[0].starts_with("Program: making its video stopped 00:00:00 into the recording (no encoder is free)") && notes[0].contains(&format!("{gap:.0} s")) && notes[0].contains(&file), "{notes:?}");
    }

    /// Stop has been pressed: the last pictures don't start another file.
    #[test]
    fn no_new_file_starts_once_stop_is_pressed() {
        let rig = Rig::new("stopping");
        let after = 10 + keeps_back();
        bad_encoder::set(917, Bad { fails_after: vec![after as u32], ..Default::default() });
        let (mut e, _) = rig.encoding(rig.program(None), 917);
        for k in 0..after + 10 {
            e.frame(&picture(k, slot(k)), slot(k), k < after - 2);
        }
        let err = format!("{:#}", e.finish(None).unwrap_err());
        assert!(err.ends_with("The last file plays up to there"), "{err}");
        let got = rig.close();
        assert!(got.len() == 1 && got[0].0 == "Program.mp4" && (1..=after).contains(&(got[0].1 as i64)), "{got:?}");
        assert_eq!(rig.once_each(0), got[0].1 as i64);
        assert!(rig.alerts().is_empty());
    }

    /// The main drive goes, and later the encoder fails too: the new file is
    /// made on the backup drive, and nothing is missing between the two
    /// there. Whether the main drive's folder is still there to make a file
    /// in, as when the drive is back, or gone with it.
    #[test]
    fn an_encoder_that_fails_after_the_main_drive_has_carries_on_in_the_backup() {
        for (kbps, folder_stays) in [(925, true), (926, false)] {
            // (Windows won't let a folder be renamed while files in it are open.)
            if cfg!(windows) && !folder_stays {
                continue;
            }
            let rig = Rig::new(&format!("both-fail-{folder_stays}"));
            let (take, backup) = (rig.dir.join("take"), rig.dir.join("backup"));
            bad_encoder::set(kbps, Bad { fails_after: vec![60], takes_with_it: 3, ..Default::default() });
            let t0 = clock::now() - 20 * NS_PER_SEC;
            let t1 = Arc::new(AtomicI64::new(t0 + slot(120)));
            let (cfg, sound) = mix(&rig, t0, &t1, 128, clicks(t0, 5.3, &[1.0, 3.5]));
            let (mut e, stats) = rig.encoding(rig.program(Some(cfg)), kbps);
            for k in 0..40 {
                e.frame(&picture(k, slot(k)), slot(k), true);
            }
            // (Something of it is on the main drive before that goes.)
            let begun = Instant::now();
            let size = |d: &Path, f: &str| std::fs::metadata(d.join(f)).map_or(0, |m| m.len());
            while size(&take, "Program.mp4") < 2000 {
                assert!(begun.elapsed() < Duration::from_secs(60));
                std::thread::sleep(Duration::from_millis(5));
            }
            crate::media::mirror::bad_drive::pull(&take);
            if !folder_stays {
                std::fs::rename(&take, rig.dir.join("gone")).unwrap();
            }
            for k in 40..120 {
                e.frame(&picture(k, slot(k)), slot(k), true);
            }
            assert!(!stats.failed.load(Ordering::Relaxed), "recording again");
            e.finish(None).unwrap();
            sound.join().unwrap().unwrap();
            rig.files.sound.close();
            for (label, w) in rig.files.take_writers() {
                let w = w.join().unwrap().unwrap_or_else(|e| panic!("{label}: {e:#}"));
                assert!(w.problem.is_none(), "{label}: {:?}", w.problem);
            }
            assert_eq!(bad_encoder::started(kbps), 2);
            let n = pictures(&backup.join("Program.mp4"));
            assert!((40..=57).contains(&n), "{n}");
            let second = &from(n);
            assert_eq!((pictures(&backup.join("Program.mp4")), pictures(&backup.join(second))), (n, 120 - n));
            assert_eq!([numbers(&backup.join("Program.mp4")), numbers(&backup.join(second))].concat(), (0..120).collect::<Vec<_>>());
            for (file, from, click) in [("Program.mp4", 0, 1.0), (second, n as i64, 3.5)] {
                let Some(heard) = sound_of(&backup.join(file)) else { continue };
                let loud = heard.iter().position(|v| v.abs() > 0.2).unwrap_or_else(|| panic!("{file}: no click"));
                assert!((loud as f64 / 48_000.0 - (click - secs(slot(from)))).abs() < 0.003, "{file}: its click is at {loud}");
            }
            // Both are all there: nothing says otherwise.
            let drives = &rig.files.opts.drives;
            assert!(drives.main_stopped().is_some() && !drives.both_stopped() && drives.stopped_files().is_empty());
            assert!(drives.short_backups().is_empty() && drives.unmended().is_empty());
            let ended = drives.ended();
            assert!(ended.len() == 2 && ended.iter().all(|f| f.copy.is_some()), "{ended:?}");
            assert_eq!(rig.files.export().iter().map(|f| (name_of(&f.path), f.start)).collect::<Vec<_>>(), [("Program.mp4".to_string(), 0), (second.to_string(), slot(n as i64))]);
            assert!(rig.status.lock_ok().rec_failed.is_none());
        }
    }

    /// The proxy goes with its picture: a file for each of its files. One
    /// that fails alone stops nothing.
    #[test]
    fn proxies_follow_into_the_new_file() {
        let rig = Rig::new("proxies");
        let keeps = keeps_back();
        bad_encoder::set(918, Bad { fails_after: vec![(10 + keeps) as u32], ..Default::default() });
        bad_encoder::set(919, Bad { fails_after: vec![200, (5 + keeps) as u32], ..Default::default() });
        let proxy = ProxyJob { settings: video_settings(VideoCodec::H264, FPS, 919, "auto"), factor: 2 };
        let mut e = Encoding::new(rig.files.clone(), rig.program(None), video_settings(VideoCodec::H264, FPS, 918, "auto"), Some(proxy), Default::default());
        for k in 0..30 + keeps {
            e.frame(&picture(k, slot(k)), slot(k), true);
        }
        e.finish(None).unwrap();
        let mut got = rig.close();
        got.sort_by_key(|f| (f.0.starts_with("Proxies/"), f.0.contains("(from")));
        let n = got[0].1;
        assert!((1..=10 + keeps as usize).contains(&n), "{got:?}");
        assert_eq!(got.iter().map(|f| f.0.clone()).collect::<Vec<_>>(), ["Program.mp4".to_string(), from(n), format!("Proxies/Program.mp4"), format!("Proxies/{}", from(n))]);
        assert_eq!(rig.once_each(0), 30 + keeps);
        // Each is as far along as the file it stands in for: the first to its
        // end, the second until its own encoder failed.
        let small = |f: &str| numbers(&rig.dir.join("take/Proxies").join(f));
        assert_eq!(small("Program.mp4"), (0..n as i64).collect::<Vec<_>>());
        let second = small(&from(n));
        assert!((1..=5 + keeps as usize).contains(&second.len()), "{got:?}");
        assert_eq!(second, (n as i64..n as i64 + second.len() as i64).collect::<Vec<_>>());
        assert_eq!(rig.files.export().len(), 2, "the timelines use the full-size ones");
    }

    /// A camera that comes on 9 minutes 58 s in: its file starts there, with
    /// its own pictures only. (Filled from the start, that was 14,950 copies
    /// of the first one to encode at once, with the live ones thrown away
    /// meanwhile.) A close-up cut from it follows, and so does the time of day.
    #[test]
    fn a_camera_that_comes_late_starts_its_file_then() {
        let rig = Rig::new("late");
        let t0 = clock::now() - 600 * NS_PER_SEC;
        let first = 598 * FPS as i64;
        let cam = rig.record("ISO_01_Cam", Some(7), None);
        let wide = rig.files.export()[0].clone();
        rig.files.add(ExportFile { name: "Close".into(), source: Some(8), crop: Some(Default::default()), ..wide });
        let t1 = Arc::new(AtomicI64::new(i64::MAX));
        // (As many as a camera's queue holds.)
        let (tx, rx) = crossbeam_channel::bounded(8);
        let stats = Arc::new(VideoStats::default());
        let job = spawn_video(cam, rig.files.clone(), rx, video_settings(VideoCodec::H264, FPS, 700, "auto"), Some(Retimer::new(t0, FPS, 0).from_first_picture()), t0, t1.clone(), stats.clone(), None);
        for k in 0..50 {
            tx.send(picture(k, t0 + slot(first + k))).unwrap();
        }
        t1.store(t0 + slot(first + 50), Ordering::Relaxed);
        drop(tx);
        job.join().unwrap().unwrap();
        assert_eq!((stats.encoded.load(Ordering::Relaxed), stats.repeated.load(Ordering::Relaxed)), (50, 0));
        let name = "ISO_01_Cam (from 00-09-58).mp4";
        assert_eq!(rig.close(), [(name.to_string(), 50)]);
        for f in rig.files.export() {
            assert_eq!((name_of(&f.path).as_str(), f.start, f.tc_frame), (name, slot(first), Some((3600 + 598) * FPS)), "{}", f.name);
        }
        assert!(rig.alerts().is_empty() && rig.files.take_problems().is_empty());
        assert!(rig.status.lock_ok().log.iter().any(|l| format!("{l:?}").contains("its file starts 00:09:58 into the recording")));
    }

    /// A moment late (they often are) is filled as before. Any later, and
    /// the file starts with the first picture. One that never comes makes no
    /// file and says so.
    #[test]
    fn a_camera_a_moment_late_keeps_the_whole_length() {
        let rig = Rig::new("moment");
        let t0 = clock::now() - 10 * NS_PER_SEC;
        let mut jobs = Vec::new();
        for (stem, from, frames) in [("ISO_01_Cam", 20, 30), ("ISO_02_Off", 0, 0), ("ISO_03_Slow", 26, 24)] {
            let t1 = Arc::new(AtomicI64::new(t0 + slot(50)));
            let (tx, rx) = unbounded();
            for k in 0..frames {
                tx.send(picture(k, t0 + slot(from + k))).unwrap();
            }
            drop(tx);
            jobs.push(spawn_video(rig.record(stem, Some(1), None), rig.files.clone(), rx, video_settings(VideoCodec::H264, FPS, 700, "auto"), Some(Retimer::new(t0, FPS, 0).from_first_picture()), t0, t1, Default::default(), None));
        }
        for j in jobs {
            j.join().unwrap().unwrap();
        }
        let mut got = rig.close();
        got.sort();
        assert_eq!(got, [("ISO_01_Cam.mp4".to_string(), 50), ("ISO_03_Slow (from 00-00-01).mp4".to_string(), 24)]);
        assert_eq!(rig.files.take_problems(), ["ISO_02_Off: no video arrived, so no file was written"]);
        assert_eq!(rig.on_disk(), 2);
    }

    /// The sound's encoder fails twice, or once with a wait before it's back.
    /// Nothing is lost and nothing moves: the files have the same sound as
    /// when it never failed.
    #[test]
    fn a_failed_sound_encoder_carries_on_in_the_same_file() {
        let made = |kbps: u32, bad: Option<Bad>| {
            let rig = Rig::new(&format!("sound-{kbps}"));
            if let Some(b) = bad {
                bad_encoder::set(kbps, b);
            }
            let t0 = clock::now() - 20 * NS_PER_SEC;
            let t1 = Arc::new(AtomicI64::new(t0 + slot(100)));
            let tone = crate::media::testsrc::TestTone::new(48_000, 2, 440.0);
            let blocks = (0..400).map(|i| AudioBlock { pts: t0 + i * 10_000_000, rate: 48_000, channels: 2, samples: tone.render(i * 10_000_000, 480).to_vec() });
            let (cfg, sound) = mix(&rig, t0, &t1, kbps, blocks.collect());
            let (mut e, _) = rig.encoding(rig.program(Some(cfg)), 700);
            for k in 0..100 {
                e.frame(&picture(k, slot(k)), slot(k), true);
            }
            e.finish(None).unwrap();
            sound.join().unwrap().unwrap();
            assert_eq!(rig.close(), [("Program.mp4".to_string(), 100)]);
            let p = rig.dir.join("take").join("Program.mp4");
            let r = Mp4Reader::open(&p).unwrap();
            assert!(!rig.files.sound.silent.load(Ordering::Relaxed));
            (r.tracks[r.audio().unwrap()].samples.len(), sound_of(&p), rig.files.take_problems(), rig.alerts())
        };
        let (n, good, notes, _) = made(191, None);
        assert!(notes.is_empty());
        let twice = "2 times, first 00:00:01 into the recording (the driver was reset). It started again each time";
        let once = "00:00:01 into the recording (the driver was reset). It started again";
        for (kbps, bad, stopped) in [
            (193, Bad { fails_after: vec![100, 50], ..Default::default() }, twice),
            (189, Bad { fails_after: vec![100], refuses: 1, ..Default::default() }, once),
        ] {
            let (m, got, notes, said) = made(kbps, Some(bad));
            assert_eq!(m, n, "the same number of sound frames");
            assert_eq!(notes, [format!("The mix: making the sound stopped {stopped}, and nothing was lost")]);
            assert!(said.is_empty(), "nothing to do about it: {said:?}");
            let (Some(good), Some(got)) = (&good, got) else { continue };
            assert_eq!(got.len(), good.len());
            // (Both are close to the tone; the same to within an encoder's own error.)
            let worst = good.iter().zip(&got).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
            let loudest = good.iter().fold(0.0f32, |m, v| m.max(v.abs()));
            assert!(worst < loudest * 0.1, "{worst} apart, of {loudest}");
        }
    }

    /// A sound encoder that never comes back is said once on screen, and the
    /// notes say where the sound stops. The picture isn't touched.
    #[test]
    fn sound_that_doesnt_come_back_is_said() {
        let rig = Rig::new("no-sound");
        bad_encoder::set(195, Bad { fails_after: vec![100], refuses: 1_000_000, ..Default::default() });
        let t0 = clock::now() - 20 * NS_PER_SEC;
        let t1 = Arc::new(AtomicI64::new(i64::MAX));
        let aac = create_aac(48_000, 2, 195).unwrap();
        let (tx, rx) = unbounded();
        let pic = rig.program(Some(aac.config()));
        let h = spawn_audio("The mix".into(), rx, t0, t1.clone(), aac, Box::new(|| create_aac(48_000, 2, 195)), rig.files.clone(), None, false, rig.status.clone());
        let begun = Instant::now();
        let mut i = 0;
        while rig.alerts().is_empty() || i < 300 {
            assert!(begun.elapsed() < Duration::from_secs(60));
            tx.send(AudioBlock { pts: t0 + i * 10_000_000, rate: 48_000, channels: 2, samples: vec![0.1; 960] }).unwrap();
            i += 1;
            std::thread::sleep(Duration::from_millis(1));
        }
        let frames = (i * 25 / 100).min(200);
        let (mut e, _) = rig.encoding(pic, 700);
        for k in 0..frames {
            e.frame(&picture(k, slot(k)), slot(k), true);
        }
        drop(tx);
        e.finish(None).unwrap();
        let err = format!("{:#}", h.join().unwrap().unwrap_err());
        assert!(err.starts_with("the sound stops 00:00:00 into the recording") || err.starts_with("the sound stops 00:00:01 into the recording"), "{err}");
        assert_eq!(rig.alerts().len(), 1, "{:?}", rig.alerts());
        assert!(rig.files.sound.silent.load(Ordering::Relaxed), "the status light says so for as long as it lasts");
        assert!(rig.alerts()[0].starts_with("The video files are getting no sound"), "{:?}", rig.alerts());
        assert_eq!(rig.close(), [("Program.mp4".to_string(), frames as usize)]);
    }

    /// A file that starts late gets the sound from its own start on: what
    /// has gone by already, then the rest, once each and in order.
    #[test]
    fn late_files_get_the_sound_from_their_start() {
        let fan = SoundFan::new(None);
        let audio = |i: i64| (i * NS_PER_SEC / 10, MuxMsg::Audio(i * NS_PER_SEC / 10, Arc::new(vec![i as u8])));
        let track = |i: i64| (i * NS_PER_SEC / 10, MuxMsg::Track(0, i * NS_PER_SEC / 10, Arc::new(vec![i as u8])));
        for i in 0..200 {
            for (t, m) in [audio(i), track(i)] {
                fan.send(t, m);
            }
        }
        let (tx, rx) = unbounded();
        fan.join(tx, false, 15 * NS_PER_SEC);
        let (tx, both) = unbounded();
        fan.join(tx, true, 0);
        for i in 200..210 {
            for (t, m) in [audio(i), track(i)] {
                fan.send(t, m);
            }
        }
        fan.end(MuxMsg::AudioEnd(21 * NS_PER_SEC));
        // (After the end: it still hears where that was.)
        let (tx, after) = unbounded();
        fan.join(tx, false, 20 * NS_PER_SEC);
        fan.close();
        let got = |rx: crossbeam_channel::Receiver<MuxMsg>| -> Vec<(char, u8)> {
            rx.iter()
                .map(|m| match m {
                    MuxMsg::Audio(_, d) => ('a', d[0]),
                    MuxMsg::Track(_, _, d) => ('t', d[0]),
                    MuxMsg::AudioEnd(_) => ('e', 0),
                    _ => panic!(),
                })
                .collect()
        };
        let end = [('e', 0)];
        assert_eq!(got(rx), (150..210).map(|i| ('a', i)).chain(end).collect::<Vec<_>>());
        assert_eq!(got(after), (200..210).map(|i| ('a', i)).chain(end).collect::<Vec<_>>());
        // Only so much is kept (10 s).
        assert_eq!(got(both), (99..210).flat_map(|i| [('a', i), ('t', i)]).chain(end).collect::<Vec<_>>());
    }
}
