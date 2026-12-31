//! A file written to two places at once: the main recording and an optional
//! backup copy on another drive. If the backup fails (drive full or
//! unplugged), it's dropped and the main file carries on; the reason is
//! kept for the log. If the main drive fails, the backup carries on alone
//! (see [`Drives`]): the main file stays as it was, to be mended.
//!
//! The backup is written by a thread of its own, a limited amount behind:
//! a slow backup drive (a USB stick, an SD card, a sleeping disk) never
//! holds up the main file. If it falls too far behind it's dropped with a
//! warning rather than piling the recording up in memory. Once it's the
//! only copy it is waited for instead, as the main file was.

use anyhow::{Context, Result};
use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, Sender, TrySendError};
use std::fs::File;
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use crate::util::LockExt;

/// How far (bytes) a backup may fall behind its main file before it's
/// dropped: several seconds of even a busy file, so a drive that pauses
/// for a moment (waking up) keeps its backup.
const BACKUP_BEHIND: u64 = 64 << 20;
/// Changes waiting for the backup (each write is up to about 1 MB).
const BACKUP_QUEUE: usize = 4096;
/// The longest a drive that has stopped answering is waited for: at the end
/// of a file, and when the backup is the only copy.
pub const PATIENCE: Duration = Duration::from_secs(60);
/// The longest a new file waits to hear that its backup couldn't be made (a
/// sleeping drive takes a while; it's then said later).
const BACKUP_OPENS: Duration = Duration::from_secs(5);
/// A file that has had nothing to write for this long (an input that went
/// away) isn't one the recording can go on with. (The others write every
/// second.)
const IDLE: super::Ns = 10 * super::NS_PER_SEC;

/// How a recording's two drives are doing, shared by all its files.
pub struct Drives {
    /// The main drive failed (or filled) and recording carried on to the
    /// backup: when (host time), and why. Each file that could no longer be
    /// written there goes on in its backup copy alone; none goes back.
    main_stopped: Mutex<Option<MainStopped>>,
    /// Every file with a backup leaves the main drive (it's all but full).
    leave_main: AtomicBool,
    /// It failed in a way that may have lost what was written there before
    /// (anything but being full).
    main_lost: AtomicBool,
    /// The backup stopped as well, once it was the only copy of a file.
    both_stopped: AtomicBool,
    /// The files being written.
    going: Mutex<Vec<Arc<Going>>>,
    /// Files (as they're called on screen) that stopped before the recording
    /// did, with nowhere left to be written, and whether the same picture is
    /// recorded again since, in another file.
    stopped: Mutex<Vec<(String, bool)>>,
    /// Stop was pressed: nothing more is coming, so waiting for the only copy
    /// costs nothing.
    ending: AtomicBool,
    /// Called once, when the main drive stops.
    on_main_stopped: Mutex<Option<Box<dyn Fn(&MainStopped) + Send>>>,
    /// A drive didn't answer for PATIENCE: nothing waits for it again.
    backup_silent: AtomicBool,
    main_silent: AtomicBool,
    /// Every file that ended, and how far each of its copies goes.
    ended: Mutex<Vec<Ended>>,
    /// Files whose backup copy stopped or didn't finish: said as such at the
    /// end, whatever size the copy is.
    short_backups: Mutex<Vec<PathBuf>>,
    /// Files (either copy) still in their "while recording" form because
    /// mending them failed, most likely for lack of space.
    unmended: Mutex<Vec<PathBuf>>,
    pub patience: Duration,
}

/// A file being written, as the recording's others see it.
struct Going {
    /// It can still be written, on either drive.
    open: AtomicBool,
    /// Its backup copy keeps up, as far as is known.
    backed: AtomicBool,
    /// When something was last written to it (host time); MAX meanwhile.
    at: AtomicI64,
    /// How its backup copy is getting on.
    copy: Mutex<Option<Progress>>,
}

/// How a backup copy is getting on: bytes it still has to write, bytes it
/// has written, and changes done so far (still going up: the drive answers).
struct Progress {
    behind: Arc<AtomicU64>,
    written: Arc<Written>,
    done: Arc<AtomicU64>,
}

/// Bytes written to a file, and how many of them are surely on its drive (the
/// computer keeps the others until then).
#[derive(Default)]
struct Written {
    all: AtomicU64,
    safe: AtomicU64,
}

impl Written {
    fn not_safe_yet(&self) -> u64 {
        self.all.load(Ordering::Relaxed).saturating_sub(self.safe.load(Ordering::Relaxed))
    }

    /// `sync` puts what's written so far on the drive.
    fn sync(&self, sync: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        let n = self.all.load(Ordering::Relaxed);
        sync()?;
        self.safe.fetch_max(n, Ordering::Relaxed);
        Ok(())
    }
}

impl Going {
    fn goes_on(&self, now: super::Ns) -> bool {
        self.open.load(Ordering::Relaxed) && now.saturating_sub(self.at.load(Ordering::Relaxed)) < IDLE
    }
}

/// A file that ended: its place on the main drive, and how long each copy
/// plays (seconds; None: it doesn't).
#[derive(Clone, Debug)]
pub struct Ended {
    pub path: PathBuf,
    pub main: Option<f64>,
    pub copy: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct MainStopped {
    pub when: super::Ns,
    pub why: String,
}

impl Default for Drives {
    fn default() -> Self {
        Drives {
            main_stopped: Default::default(),
            leave_main: Default::default(),
            main_lost: Default::default(),
            both_stopped: Default::default(),
            going: Default::default(),
            stopped: Default::default(),
            ending: Default::default(),
            on_main_stopped: Default::default(),
            backup_silent: Default::default(),
            main_silent: Default::default(),
            ended: Default::default(),
            short_backups: Default::default(),
            unmended: Default::default(),
            patience: PATIENCE,
        }
    }
}

impl Drives {
    /// Say `f` when the main drive stops (at once if it has already).
    pub fn on_main_stopped(&self, f: impl Fn(&MainStopped) + Send + 'static) {
        *self.on_main_stopped.lock_ok() = Some(Box::new(f));
        self.tell();
    }

    /// The main drive failed for a file, which carries on in its backup.
    fn main_failed(&self, e: &io::Error) {
        // (Full: the files still being written there leave what room is left
        // for mending them.)
        if out_of_space(e) {
            self.leave_main.store(true, Ordering::Relaxed);
        } else {
            self.main_lost.store(true, Ordering::Relaxed);
        }
        self.stop_main(e.to_string());
    }

    fn stop_main(&self, why: String) {
        self.main_stopped.lock_ok().get_or_insert_with(|| MainStopped { when: super::clock::now(), why });
        self.tell();
    }

    /// Tells whoever asked, once.
    fn tell(&self) {
        let Some(stopped) = self.main_stopped() else { return };
        let f = self.on_main_stopped.lock_ok().take();
        if let Some(f) = f {
            f(&stopped);
        }
    }

    /// The main drive is about to fill: every file leaves it, whole up to
    /// here, and carries on in its backup copy.
    pub fn leave_main(&self, why: String) {
        self.leave_main.store(true, Ordering::Relaxed);
        self.stop_main(why);
    }

    pub fn main_stopped(&self) -> Option<MainStopped> {
        self.main_stopped.lock_ok().clone()
    }

    /// Whether what's on the main drive from before it stopped can't be
    /// relied on.
    pub fn main_lost(&self) -> bool {
        self.main_lost.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub fn set_both_stopped(&self) {
        self.both_stopped.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn set_backup_silent(&self) {
        self.backup_silent.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn set_main_silent(&self) {
        self.main_silent.store(true, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub fn set_main_lost(&self) {
        self.main_lost.store(true, Ordering::Relaxed);
    }

    pub fn both_stopped(&self) -> bool {
        self.both_stopped.load(Ordering::Relaxed)
    }

    /// A file has no copy left to write. Whether others are safe on the
    /// backup drive, so the recording is worth carrying on with.
    pub fn others_go_on(&self) -> bool {
        let now = super::clock::now();
        self.going.lock_ok().iter().any(|g| g.backed.load(Ordering::Relaxed) && g.goes_on(now))
    }

    /// Files stopped, and none of the rest has anything to write any more
    /// (both drives went, and only an input that went with them is left).
    /// With no file open at all, a video encoder is being started again (they
    /// all fail when the graphics driver is reset): new files are coming.
    pub fn nothing_goes_on(&self) -> bool {
        let now = super::clock::now();
        let going = self.going.lock_ok();
        !self.stopped.lock_ok().is_empty() && going.iter().any(|g| g.open.load(Ordering::Relaxed)) && !going.iter().any(|g| g.goes_on(now))
    }

    /// The file called `label` on screen stopped for good, before the
    /// recording did.
    pub fn file_stopped(&self, label: &str) {
        let mut l = self.stopped.lock_ok();
        match l.iter_mut().find(|s| s.0 == label) {
            Some(s) => s.1 = false,
            None => l.push((label.to_string(), false)),
        }
    }

    /// The file called `label` is being made: a picture whose file stopped
    /// (its camera was restarted since, say) is recorded again.
    pub fn file_starts(&self, label: &str) {
        self.stopped.lock_ok().iter_mut().filter(|s| picture_of(&s.0) == picture_of(label)).for_each(|s| s.1 = true);
    }

    pub fn stopped_files(&self) -> Vec<String> {
        self.stopped.lock_ok().iter().map(|s| s.0.clone()).collect()
    }

    /// Those that aren't being recorded now.
    pub fn still_stopped(&self) -> Vec<String> {
        self.stopped.lock_ok().iter().filter(|s| !s.1).map(|s| s.0.clone()).collect()
    }

    /// Stop was pressed.
    pub fn recording_ends(&self) {
        self.ending.store(true, Ordering::Relaxed);
    }

    fn add_file(&self) -> Arc<Going> {
        let g = Arc::new(Going { open: AtomicBool::new(true), backed: AtomicBool::new(false), at: AtomicI64::new(super::clock::now()), copy: Default::default() });
        let mut l = self.going.lock_ok();
        l.retain(|g| g.open.load(Ordering::Relaxed));
        l.push(g.clone());
        g
    }

    /// Bytes handed over for the backup drive that it hasn't taken yet: what
    /// saving waits for when it's slow. (Nothing, once it isn't waited for.)
    /// When it has the only copy, what the computer still keeps for it counts
    /// too: that's waited for as each file closes.
    pub fn left_to_write(&self) -> u64 {
        if self.backup_silent() {
            return 0;
        }
        let only = self.main_stopped().is_some();
        let left = |p: &Progress| p.behind.load(Ordering::Relaxed) + if only { p.written.not_safe_yet() } else { 0 };
        self.going.lock_ok().iter().filter_map(|g| g.copy.lock_ok().as_ref().map(left)).sum()
    }

    /// Everything the backup drive has done so far, for any of the files.
    /// (They all end at once: a slow drive gets to them one after another.)
    fn backup_did(&self) -> u64 {
        self.going.lock_ok().iter().filter_map(|g| g.copy.lock_ok().as_ref().map(|p| p.done.load(Ordering::Relaxed))).sum()
    }

    /// How long a drive may go without getting on with anything as the
    /// recording's only copy is finished, or a file is mended (5 minutes).
    pub fn last_patience(&self) -> Duration {
        self.patience * 5
    }

    /// As if nothing had been written for a while (an input that went away).
    #[cfg(test)]
    pub fn all_idle(&self) {
        let then = super::clock::now() - IDLE - 1;
        self.going.lock_ok().iter().for_each(|g| g.at.store(then, Ordering::Relaxed));
    }

    /// A backup copy of `path` stopped, or never started.
    pub fn backup_short(&self, path: &Path) {
        add_once(&self.short_backups, path);
    }

    pub fn short_backups(&self) -> Vec<PathBuf> {
        self.short_backups.lock_ok().clone()
    }

    /// `path` (either copy) couldn't be mended yet.
    pub fn couldnt_mend(&self, path: &Path) {
        add_once(&self.unmended, path);
    }

    pub fn unmended(&self) -> Vec<PathBuf> {
        self.unmended.lock_ok().clone()
    }

    pub fn file_ended(&self, path: &Path, main: Option<f64>, copy: Option<f64>) {
        self.ended.lock_ok().push(Ended { path: path.to_path_buf(), main, copy });
    }

    pub fn ended(&self) -> Vec<Ended> {
        self.ended.lock_ok().clone()
    }

    pub fn backup_silent(&self) -> bool {
        self.backup_silent.load(Ordering::Relaxed)
    }

    pub fn main_silent(&self) -> bool {
        self.main_silent.load(Ordering::Relaxed)
    }

    fn silent(&self, backup: bool) -> &AtomicBool {
        if backup { &self.backup_silent } else { &self.main_silent }
    }

    /// Work on one of the drives, which may never answer: None once it
    /// hasn't for `patience`, and at once from then on. (Longer for a backup
    /// drive with the only copy, which may still be busy taking it all.)
    pub fn ask<T: Send + 'static>(&self, backup: bool, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let limit = if backup && self.main_stopped().is_some() { self.last_patience() } else { self.patience };
        self.ask_long(backup, limit, move |_| f())
    }

    /// The same for long work, which adds to its counter as it goes: given
    /// up only once that hasn't moved for `limit`.
    pub fn ask_long<T: Send + 'static>(&self, backup: bool, limit: Duration, f: impl FnOnce(&AtomicU64) -> T + Send + 'static) -> Option<T> {
        if self.silent(backup).load(Ordering::Relaxed) {
            return None;
        }
        let (tx, rx) = bounded(1);
        let beat = Arc::new(AtomicU64::new(0));
        let b2 = beat.clone();
        std::thread::Builder::new()
            .name(if backup { "ask backup" } else { "ask main drive" }.into())
            .spawn(move || {
                let _ = tx.send(f(&b2));
            })
            .ok()?;
        let mut seen = 0;
        loop {
            match rx.recv_timeout(limit) {
                Ok(t) => return Some(t),
                Err(RecvTimeoutError::Timeout) => {
                    let now = beat.load(Ordering::Relaxed);
                    if now == seen {
                        self.silent(backup).store(true, Ordering::Relaxed);
                        return None;
                    }
                    seen = now;
                }
                Err(RecvTimeoutError::Disconnected) => return None, // (it crashed)
            }
        }
    }
}

/// Whose file `label` is ("ISO 2 (Cam)", or "ISO 2 (Cam, from 00-12-03)" for
/// a later one), and whether it's the proxy.
fn picture_of(label: &str) -> (&str, bool) {
    let (l, proxy) = label.strip_suffix(" proxy").map_or((label, false), |l| (l, true));
    (l.split(", from ").next().unwrap_or(l).trim_end_matches(')'), proxy)
}

fn add_once(list: &Mutex<Vec<PathBuf>>, path: &Path) {
    let mut l = list.lock_ok();
    if !l.iter().any(|p| p == path) {
        l.push(path.to_path_buf());
    }
}

/// The drive (or what may be used of it) is full.
pub fn out_of_space(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded)
}

/// What was written is lost: the drive is full, failing or gone. (Other
/// errors from putting a file on its drive say only that it can't be asked.)
fn data_lost(e: &io::Error) -> bool {
    #[cfg(unix)]
    let gone = matches!(e.raw_os_error(), Some(libc::EIO | libc::ENXIO | libc::ENODEV | libc::EROFS));
    // (Not ready, a network name that went, an I/O error, no such device, not connected.)
    #[cfg(windows)]
    let gone = matches!(e.raw_os_error(), Some(21 | 64 | 433 | 1117 | 1167));
    gone || out_of_space(e)
}

/// Puts `file` on its drive. A drive that can't be asked to (some network
/// ones) has lost nothing. A Mac asks for "right onto the disk", which more
/// drives refuse: those get the ordinary request.
pub fn put_on_drive(file: &File, all: bool) -> io::Result<()> {
    let r = if all { file.sync_all() } else { file.sync_data() };
    #[cfg(target_os = "macos")]
    let r = r.or_else(|e| {
        use std::os::fd::AsRawFd;
        // (A loss is reported once: asking again would hide it.)
        if data_lost(&e) {
            return Err(e);
        }
        if unsafe { libc::fsync(file.as_raw_fd()) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    });
    can_skip(r)
}

/// "This drive doesn't do that" isn't a failure to save anything.
fn can_skip(r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if matches!(e.kind(), io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput) => Ok(()),
        r => r,
    }
}

pub struct MirrorFile {
    path: PathBuf,
    /// The main file; None once its drive failed and the backup is the only
    /// copy.
    main: Option<File>,
    /// Where the next write goes, and how long the file is.
    pos: u64,
    len: u64,
    backup: Option<Backup>,
    backup_error: Option<String>,
    /// Ends when the backup's thread does, its file closed (even one that
    /// was let go of part way), and when it was let go of.
    backup_over: Option<Receiver<()>>,
    let_go: Option<Instant>,
    /// A second handle to the main file, which a thread of its own puts on
    /// the disk every few seconds (see `syncer`).
    twin: Option<Arc<syncer::Twin>>,
    /// The recording's drives, shared with its other files. None: a file on
    /// its own, whose main copy must be written.
    drives: Option<Arc<Drives>>,
    /// This file among theirs.
    going: Option<Arc<Going>>,
    #[cfg(test)]
    bad: Option<bad_drive::Bad>,
}

/// What happens to the backup copy, in order.
enum Op {
    Write(Vec<u8>),
    Seek(u64),
    SetLen(u64),
    /// Rename the box at each of these places to `free`: one change however
    /// long the recording, so the end of a file never fills the queue.
    FreeBoxes(Vec<u64>),
    Flush,
    SyncData,
    /// Everything before it is on the disk (or why it isn't): say so.
    SyncAll(Sender<Result<(), String>>),
}

/// Where a backup copy goes (a file; something slower in tests).
trait Sink: Write + Seek + Send {
    fn set_len(&mut self, len: u64) -> io::Result<()>;
    fn sync_data(&mut self) -> io::Result<()>;
    fn sync_all(&mut self) -> io::Result<()>;
}

impl Sink for File {
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        File::set_len(self, len)
    }
    fn sync_data(&mut self) -> io::Result<()> {
        put_on_drive(self, false)
    }
    fn sync_all(&mut self) -> io::Result<()> {
        put_on_drive(self, true)
    }
}

/// The backup copy, written by its own thread.
struct Backup {
    path: PathBuf,
    tx: Sender<Op>,
    /// Bytes waiting to be written, and the most there may be.
    behind: Arc<AtomicU64>,
    max_behind: u64,
    written: Arc<Written>,
    /// Changes done so far (still going up: the drive answers).
    done: Arc<AtomicU64>,
    /// Why it stopped (a write failed).
    failed: Arc<Mutex<Option<String>>>,
}

impl Backup {
    /// The backup, what says how opening it went, and what ends once its
    /// thread has (see `backup_over`). It's opened there too: a drive that
    /// doesn't answer holds up nothing else.
    fn start<S: Sink + 'static>(open: impl FnOnce() -> io::Result<(S, Option<Arc<syncer::Twin>>)> + Send + 'static, path: PathBuf, max_behind: u64) -> (Backup, Receiver<Result<(), String>>, Receiver<()>) {
        let (tx, rx) = bounded::<Op>(BACKUP_QUEUE);
        let behind = Arc::new(AtomicU64::new(0));
        let written = Arc::new(Written::default());
        let done = Arc::new(AtomicU64::new(0));
        let failed = Arc::new(Mutex::new(None));
        let (b2, w2, d2, f2) = (behind.clone(), written.clone(), done.clone(), failed.clone());
        let (opened, open_said) = bounded(1);
        let (running, over) = bounded::<()>(1);
        let _ = std::thread::Builder::new().name("write backup".into()).spawn(move || {
            // (Dropped in this order: the file is closed, then it's over.)
            let _running = running;
            let (mut file, twin) = match open() {
                Ok(f) => f,
                Err(e) => {
                    *f2.lock_ok() = Some(e.to_string());
                    b2.store(0, Ordering::Relaxed);
                    let _ = opened.send(Err(e.to_string()));
                    return;
                }
            };
            if let Some(t) = &twin {
                let _ = t.written.set(w2.clone());
            }
            let _ = opened.send(Ok(()));
            for op in rx {
                let r = match op {
                    Op::Write(d) => {
                        let r = file.write_all(&d);
                        w2.all.fetch_add(d.len() as u64, Ordering::Relaxed);
                        b2.fetch_sub(d.len() as u64, Ordering::Relaxed);
                        r
                    }
                    Op::Seek(at) => file.seek(SeekFrom::Start(at)).map(|_| ()),
                    Op::SetLen(n) => file.set_len(n),
                    Op::FreeBoxes(at) => free_boxes(&mut file, &at),
                    Op::Flush => file.flush(),
                    Op::SyncData => w2.sync(|| can_skip(file.sync_data())),
                    Op::SyncAll(done) => {
                        let mut r = w2.sync(|| can_skip(file.sync_all()));
                        // (A drive says that it lost something only once.)
                        if let (Ok(()), Some(e)) = (&r, lost(&twin)) {
                            r = Err(io::Error::other(e));
                        }
                        let _ = done.send(r.as_ref().map(|_| ()).map_err(|e| e.to_string()));
                        r
                    }
                };
                d2.fetch_add(1, Ordering::Relaxed);
                let why = r.err().map(|e| e.to_string()).or_else(|| lost(&twin));
                if let Some(e) = why {
                    *f2.lock_ok() = Some(e);
                    b2.store(0, Ordering::Relaxed);
                    w2.safe.store(u64::MAX, Ordering::Relaxed);
                    // (The rest is dropped; whoever waits is let go.)
                    return;
                }
            }
            w2.safe.store(u64::MAX, Ordering::Relaxed); // (nobody waits for it any more)
        });
        (Backup { path, tx, behind, max_behind, written, done, failed }, open_said, over)
    }

    /// Why it stopped, if a write failed.
    fn failure(&self) -> Option<String> {
        self.failed.lock_ok().as_ref().map(|e| stopped(&self.path, e))
    }
}

/// What putting a file on its drive every few seconds found lost.
fn lost(twin: &Option<Arc<syncer::Twin>>) -> Option<String> {
    twin.as_ref()?.lost.get().cloned()
}

/// While a take records, every file is put on the disk (`sync_data`) every
/// few seconds by a thread of its own, so a power cut loses only the last
/// few seconds, and the writers never wait for it. The backups have another
/// thread: a backup drive that hangs doesn't hold up the main files.
mod syncer {
    use super::*;
    use std::sync::{Mutex, OnceLock, Weak};

    pub const EVERY: std::time::Duration = std::time::Duration::from_secs(4);

    /// A second handle to an open file, and whether the drive has said that
    /// something written to it was lost (it says so here and nowhere else).
    pub struct Twin {
        file: File,
        pub lost: OnceLock<String>,
        /// The backup's count of what's written, and what's on its drive.
        pub(super) written: OnceLock<Arc<Written>>,
        #[cfg(test)]
        path: PathBuf,
        #[cfg(test)]
        bad: Option<bad_drive::Bad>,
    }

    /// Files put on the disk one after another by a thread of their own.
    pub struct Files {
        list: OnceLock<Mutex<Vec<Weak<Twin>>>>,
        thread: &'static str,
    }

    pub static MAIN: Files = Files { list: OnceLock::new(), thread: "sync to disk" };
    pub static BACKUPS: Files = Files { list: OnceLock::new(), thread: "sync backups" };

    impl Files {
        fn list(&'static self) -> &'static Mutex<Vec<Weak<Twin>>> {
            self.list.get_or_init(|| {
                let _ = std::thread::Builder::new().name(self.thread.into()).spawn(|| loop {
                    std::thread::sleep(EVERY);
                    self.sync_now();
                });
                Mutex::new(Vec::new())
            })
        }

        /// Puts every open file on the disk now (and forgets closed ones).
        pub fn sync_now(&'static self) {
            let live: Vec<Arc<Twin>> = {
                let mut f = self.list().lock().unwrap_or_else(|e| e.into_inner());
                f.retain(|w| w.strong_count() > 0);
                f.iter().filter_map(|w| w.upgrade()).collect()
            };
            for f in live {
                let r = match f.written.get() {
                    Some(w) => w.sync(|| put_on_drive(&f.file, false)),
                    None => put_on_drive(&f.file, false),
                };
                #[cfg(test)]
                let r = if matches!(f.bad, Some(bad_drive::Bad::LosesIt)) { Err(io::Error::from(io::ErrorKind::StorageFull)) } else { r };
                if let Err(e) = r {
                    if data_lost(&e) {
                        let _ = f.lost.set(e.to_string());
                    }
                }
            }
        }

        /// Keep `file` (at `path`) synced while the returned handle lives.
        pub fn watch(&'static self, file: &File, #[allow(unused)] path: &Path) -> Option<Arc<Twin>> {
            let twin = Arc::new(Twin { file: file.try_clone().ok()?, lost: OnceLock::new(), written: OnceLock::new(), #[cfg(test)] path: path.to_path_buf(), #[cfg(test)] bad: bad_drive::at(path) });
            self.list().lock().unwrap_or_else(|e| e.into_inner()).push(Arc::downgrade(&twin));
            Some(twin)
        }

        #[cfg(test)]
        pub fn watches(&'static self, path: &Path) -> bool {
            self.list().lock().unwrap().iter().filter_map(|w| w.upgrade()).any(|t| t.path == path)
        }
    }
}

impl MirrorFile {
    /// Create `path`, plus `backup` if given. A backup that can't be created
    /// is noted (see [`MirrorFile::take_backup_error`]) but isn't an error.
    #[cfg(test)]
    pub fn create(path: &Path, backup: Option<&Path>) -> Result<MirrorFile> {
        Self::create_on(path, backup, None)
    }

    /// The same, for a file of a recording on these `drives`: one that can't
    /// be made (or written, later) on the main drive carries on in its
    /// backup copy alone.
    pub fn create_on(path: &Path, backup: Option<&Path>, drives: Option<Arc<Drives>>) -> Result<MirrorFile> {
        let going = drives.as_ref().map(|d| d.add_file());
        let mut m = MirrorFile { going, path: path.to_path_buf(), main: None, pos: 0, len: 0, backup: None, backup_error: None, backup_over: None, let_go: None, twin: None, drives, #[cfg(test)] bad: bad_drive::at(path) };
        // (The main file first: the backup may take a while to answer.)
        let main = if m.leaving() && backup.is_some() { None } else { Some(File::create(path)) };
        if let Some(Ok(f)) = &main {
            m.twin = syncer::MAIN.watch(f, path);
        }
        if let Some(b) = backup {
            if m.drives.as_ref().is_some_and(|d| d.backup_silent()) {
                m.backup_error = Some(format!("no backup of this file: the backup drive ({}) has stopped answering", b.parent().unwrap_or(b).display()));
            } else {
                m.start_backup(b);
            }
            if m.backup.is_none() {
                m.note_short();
            }
        }
        let main = match main {
            // (Every file has left the main drive. One with no backup has
            // nowhere else to go.)
            None if m.backup.is_none() => Some(File::create(path)),
            main => main,
        };
        match main {
            None => {}
            Some(Ok(f)) => m.main = Some(f),
            Some(Err(e)) => m.carry_on_alone(e).with_context(|| format!("creating {}", path.display()))?,
        }
        Ok(m)
    }

    fn start_backup(&mut self, b: &Path) {
        let at = b.to_path_buf();
        let open = move || {
            let f = File::create(&at)?;
            let twin = syncer::BACKUPS.watch(&f, &at);
            #[cfg(test)]
            let f = bad_drive::Drive { file: f, bad: bad_drive::at(&at) };
            Ok((f, twin))
        };
        let (backup, opened, over) = Backup::start(open, b.to_path_buf(), BACKUP_BEHIND);
        match opened.recv_timeout(BACKUP_OPENS) {
            Ok(Err(e)) => self.backup_error = Some(format!("couldn't create the backup {}: {e}", b.display())),
            _ => {
                self.backup = Some(backup);
                self.is_backed(true);
                self.backup_over = Some(over);
            }
        }
    }

    /// Whether every file is to leave the main drive.
    fn leaving(&self) -> bool {
        self.drives.as_ref().is_some_and(|d| d.leave_main.load(Ordering::Relaxed))
    }

    /// Whether the backup is all there and can carry on alone.
    fn backup_fine(&self) -> bool {
        self.drives.as_ref().is_some_and(|d| !d.backup_silent()) && self.backup.as_ref().is_some_and(|b| b.failure().is_none())
    }

    /// Whether the main drive failed, and the backup is the only copy.
    pub fn main_stopped(&self) -> bool {
        self.main.is_none()
    }

    /// The main file can't be written any more: with a backup that has all
    /// of it so far, the file carries on there. Nothing more goes to the main
    /// one, even if its drive comes back: it would have a hole.
    fn carry_on_alone(&mut self, e: io::Error) -> io::Result<()> {
        match self.drives.clone().filter(|_| self.backup_fine()) {
            Some(d) => {
                (self.main, self.twin) = (None, None);
                d.main_failed(&e);
                Ok(())
            }
            None => {
                // (A backup that has failed without being asked since: said,
                // and no longer among the ones that go on.)
                if let Some(why) = self.backup.as_ref().and_then(Backup::failure) {
                    let _ = self.drop_backup(why);
                }
                Err(e)
            }
        }
    }

    /// Nothing more will be written to it, though the recording may go on.
    /// (What its backup was given already still gets there.)
    pub fn stopped_for_good(&self) {
        if let Some(g) = &self.going {
            g.open.store(false, Ordering::Relaxed);
        }
        self.is_backed(false);
    }

    fn is_backed(&self, on: bool) {
        if let Some(g) = &self.going {
            g.backed.store(on, Ordering::Relaxed);
            // (Off, what it was given already is still to be written.)
            if let (true, Some(b)) = (on, &self.backup) {
                *g.copy.lock_ok() = Some(Progress { behind: b.behind.clone(), written: b.written.clone(), done: b.done.clone() });
            }
        }
    }

    /// A change to the main file, if it's still being written.
    fn on_main(&mut self, change: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
        if self.main.is_some() && self.leaving() && self.backup_fine() {
            (self.main, self.twin) = (None, None);
        }
        let Some(f) = self.main.as_mut() else { return Ok(()) };
        let r = change(f);
        // (Only with a backup to carry on in: else it's as good as it gets.)
        match (r, lost(&self.twin)) {
            (Err(e), _) => self.carry_on_alone(e),
            (Ok(()), Some(e)) if self.backup_fine() => self.carry_on_alone(io::Error::other(e)),
            (Ok(()), _) => Ok(()),
        }
    }

    /// Hand `op` to the backup's thread (`bytes` of it to write). A backup
    /// that failed, or has fallen too far behind, is dropped (with the
    /// reason kept for the log); the main file never waits for it. One that's
    /// the only copy is waited for, and its failure is the file's.
    fn on_backup(&mut self, mut op: Op, bytes: u64) -> io::Result<()> {
        let alone = self.main.is_none();
        let Some(b) = &self.backup else {
            return if alone { Err(io::Error::other("the backup drive stopped too")) } else { Ok(()) };
        };
        // (Once Stop was pressed: as in `sync_all`. While recording, what
        // comes meanwhile piles up in memory.)
        let ending = self.drives.as_ref().is_some_and(|d| d.ending.load(Ordering::Relaxed));
        let patience = if ending { self.last_patience() } else { self.patience() };
        let did = || if ending { self.did() } else { b.done.load(Ordering::Relaxed) };
        let mut answered = (Instant::now(), did());
        let problem = loop {
            if let Some(e) = b.failure() {
                break e;
            }
            let behind = b.behind.load(Ordering::Relaxed);
            // (One big write on an idle drive is always taken.)
            if behind + bytes <= b.max_behind || (alone && behind == 0) {
                b.behind.fetch_add(bytes, Ordering::Relaxed);
                op = match b.tx.try_send(op) {
                    Ok(()) => return Ok(()),
                    Err(TrySendError::Full(op)) => op,
                    // (Its thread stopped: a write failed, said just before.)
                    Err(TrySendError::Disconnected(_)) => {
                        b.behind.store(0, Ordering::Relaxed);
                        break b.failure().unwrap_or_else(|| format!("backup {} stopped", b.path.display()));
                    }
                };
                b.behind.fetch_sub(bytes, Ordering::Relaxed);
            }
            if !alone {
                break too_slow(&b.path);
            }
            let done = did();
            if done != answered.1 {
                answered = (Instant::now(), done);
            } else if answered.0.elapsed() >= patience {
                self.let_go = Some(answered.0);
                self.backup_is_silent();
                break unfinished(&b.path);
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        self.drop_backup(problem)
    }

    fn take_backup(&mut self) -> Option<Backup> {
        self.is_backed(false);
        self.backup.take()
    }

    /// The main file carries on without its backup, for this reason. When
    /// the backup was the only copy, that's the end of the file.
    fn drop_backup(&mut self, why: String) -> io::Result<()> {
        self.take_backup();
        self.let_go.get_or_insert_with(Instant::now);
        if self.main.is_none() {
            if let Some(d) = &self.drives {
                d.both_stopped.store(true, Ordering::Relaxed);
            }
            return Err(io::Error::other(why));
        }
        self.backup_error = Some(why);
        self.note_short();
        Ok(())
    }

    fn note_short(&self) {
        if let Some(d) = &self.drives {
            d.backup_short(&self.path);
        }
    }

    /// How long to wait for the backup's drive now.
    fn patience(&self) -> Duration {
        match &self.drives {
            Some(d) if d.backup_silent() => Duration::ZERO,
            Some(d) => d.patience,
            None => PATIENCE,
        }
    }

    /// The same once nothing more is coming: the only copy gets longer, as its
    /// drive may have a lot to take yet, and can't say how it's getting on.
    fn last_patience(&self) -> Duration {
        match &self.drives {
            Some(d) if self.main.is_none() && !d.backup_silent() => d.last_patience(),
            _ => self.patience(),
        }
    }

    /// What the backup's drive has done so far: still going up, it answers.
    fn did(&self) -> u64 {
        self.drives.as_ref().map_or(0, |d| d.backup_did())
    }

    fn backup_is_silent(&self) {
        if let Some(d) = &self.drives {
            d.backup_silent.store(true, Ordering::Relaxed);
        }
    }

    /// Nothing more is coming: wait for the backup's thread to write what it
    /// was given and close its file (up to a limit, counted from when it was
    /// let go of if that was earlier). True once nothing writes there any
    /// more, so the file can be mended; a problem on the way is kept for
    /// `take_backup_error`.
    pub fn end_backup(&mut self) -> bool {
        let live = self.take_backup().map(|b| (b.path, b.failed)); // (its queue closes)
        let since = *self.let_go.get_or_insert_with(Instant::now);
        let Some(over) = &self.backup_over else { return true };
        // (The only copy: for as long as it gets on, as in `sync_all`.)
        let done = || if live.is_some() && self.main.is_none() { self.did() } else { 0 };
        let (mut wait, mut seen) = (self.last_patience().saturating_sub(since.elapsed()), done());
        let ended = loop {
            if over.recv_timeout(wait) == Err(RecvTimeoutError::Disconnected) {
                break true;
            }
            let now = done();
            if now == seen {
                break false;
            }
            (wait, seen) = (self.last_patience(), now);
        };
        if !ended {
            self.backup_is_silent();
        }
        if let Some((path, failed)) = live {
            let failed = failed.lock_ok().take();
            let why = failed.map(|e| stopped(&path, &e)).or_else(|| (!ended).then(|| unfinished(&path)));
            if why.is_some() && self.main.is_some() {
                self.note_short();
            }
            self.backup_error = why.or(self.backup_error.take());
        }
        ended
    }

    /// A problem with the backup copy since last asked (while there's a main
    /// file: after that it's the file's own).
    pub fn take_backup_error(&mut self) -> Option<String> {
        if self.backup_error.is_none() && self.main.is_some() {
            if let Some(e) = self.backup.as_ref().and_then(Backup::failure) {
                let _ = self.drop_backup(e);
            }
        }
        self.backup_error.take()
    }

    #[cfg(test)]
    pub fn has_backup(&self) -> bool {
        self.backup.is_some()
    }

    pub fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.on_main(|f| f.set_len(len))?;
        self.on_backup(Op::SetLen(len), 0)?;
        self.len = len;
        Ok(())
    }

    pub fn sync_data(&mut self) -> io::Result<()> {
        self.on_main(|f| put_on_drive(f, false).map_err(io::Error::other))?;
        self.on_backup(Op::SyncData, 0)
    }

    /// Everything on the disk: the main file now, and the backup once it
    /// has caught up (waited for, up to a limit, as the file ends).
    pub fn sync_all(&mut self) -> io::Result<()> {
        // (As another kind of error: what was written may be lost, so a full
        // drive isn't just full.)
        self.on_main(|f| put_on_drive(f, true).map_err(io::Error::other))?;
        let (tx, rx) = bounded(1);
        let mut asked = Instant::now();
        self.on_backup(Op::SyncAll(tx), 0)?;
        let Some(b) = &self.backup else { return Ok(()) };
        // (A thread that stops leaves the question unanswered in its
        // queue, so its end is waited for too.)
        let over = self.backup_over.clone().unwrap_or_else(crossbeam_channel::never);
        let mut done = self.did();
        let answer = loop {
            crossbeam_channel::select! {
                recv(rx) -> r => break r.ok(),
                recv(over) -> _ => break None,
                default(self.last_patience()) => {
                    // (The only copy is waited for as long as its drive gets
                    // on, here too.)
                    let now = self.did();
                    if self.main.is_some() || now == done {
                        break None;
                    }
                    (done, asked) = (now, Instant::now());
                }
            }
        };
        let why = match answer {
            Some(Ok(())) => return Ok(()),
            Some(Err(e)) => stopped(&b.path, &e),
            // (Either it failed, which it says, or it's still writing.)
            None => b.failure().unwrap_or_else(|| {
                self.backup_is_silent();
                unfinished(&b.path)
            }),
        };
        self.let_go = Some(asked);
        self.drop_backup(why)
    }

    /// Rename the box at each of `at` to `free`, in both files.
    pub fn free_boxes(&mut self, at: &[u64]) -> io::Result<()> {
        self.on_main(|f| free_boxes(f, at))?;
        self.on_backup(Op::FreeBoxes(at.to_vec()), 0)?;
        self.pos = at.last().map_or(self.pos, |a| a + 8);
        Ok(())
    }

    pub fn len(&self) -> u64 {
        self.len
    }
}

/// Rename the MP4 box at each of `at` to `free` (readers skip those).
pub fn free_boxes(f: &mut (impl Write + Seek), at: &[u64]) -> io::Result<()> {
    for a in at {
        f.seek(SeekFrom::Start(a + 4))?;
        f.write_all(b"free")?;
    }
    Ok(())
}

fn stopped(path: &Path, why: &str) -> String {
    format!("backup {} stopped: {why}", path.display())
}

fn unfinished(path: &Path) -> String {
    format!("backup {} didn't finish: its drive is too slow", path.display())
}

fn too_slow(path: &Path) -> String {
    format!("backup {} stopped: its drive can't keep up with the recording", path.display())
}

impl Drop for MirrorFile {
    fn drop(&mut self) {
        self.stopped_for_good();
    }
}

impl Write for MirrorFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let going = self.going.clone();
        let at = |t: super::Ns| going.iter().for_each(|g| g.at.store(t, Ordering::Relaxed));
        at(super::Ns::MAX);
        let r = self.write_both(buf);
        at(super::clock::now());
        r
    }

    fn flush(&mut self) -> io::Result<()> {
        self.on_main(|f| f.flush())?;
        self.on_backup(Op::Flush, 0)
    }
}

impl MirrorFile {
    fn write_both(&mut self, buf: &[u8]) -> io::Result<usize> {
        #[cfg(test)]
        let (mut bad, gone) = (self.bad.take(), bad_drive::pulled_out(&self.path));
        let r = self.on_main(|f| {
            #[cfg(test)]
            gone?;
            #[cfg(test)]
            bad_drive::write(&mut bad, f, buf)?;
            f.write_all(buf)
        });
        #[cfg(test)]
        {
            self.bad = bad;
        }
        r?;
        if self.backup.is_some() || self.main.is_none() {
            self.on_backup(Op::Write(buf.to_vec()), buf.len() as u64)?;
        }
        self.pos += buf.len() as u64;
        self.len = self.len.max(self.pos);
        Ok(buf.len())
    }
}

impl Seek for MirrorFile {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        // (Worked out here: the main file may be gone.)
        let at = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
        };
        let at = at.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        self.on_main(|f| f.seek(SeekFrom::Start(at)).map(|_| ()))?;
        self.on_backup(Op::Seek(at), 0)?;
        self.pos = at;
        Ok(at)
    }
}

/// Drives that misbehave, for the tests here and in the recorder's: said by
/// path before the file is made.
#[cfg(test)]
pub mod bad_drive {
    use super::*;

    #[derive(Clone)]
    pub enum Bad {
        /// Writes past `at` bytes fail, `times` times. `part`: what fits is
        /// written all the same (Linux does); else none of it is.
        Fails { at: u64, part: bool, times: u32 },
        /// Every write fails, after this long.
        FailsSlowly(Duration),
        /// Putting the file on the drive takes this long.
        SlowSync(Duration),
        /// The drive can't be asked to put a file on it (some network ones).
        NoSync,
        /// Writes seem to work, but the drive loses them, and says so only
        /// when asked to put the file on it (a dying disk).
        LosesIt,
        /// Writes past `at` bytes never come back.
        Hangs { at: u64 },
    }

    static BAD: Mutex<Vec<(PathBuf, Bad)>> = Mutex::new(Vec::new());
    static NO_ROOM: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// No room (`true`) to mend this file, or to write this note; or there
    /// is again.
    pub fn no_room(path: &Path, on: bool) {
        let mut l = NO_ROOM.lock().unwrap();
        l.retain(|p| p != path);
        if on {
            l.push(path.to_path_buf());
        }
    }

    /// Before `path` is mended or written: the failure due there, if any.
    pub fn room(path: &Path) -> io::Result<()> {
        let full = NO_ROOM.lock().unwrap().iter().any(|p| p == path);
        if full { Err(io::Error::new(io::ErrorKind::StorageFull, "the drive is full")) } else { Ok(()) }
    }

    static PULLED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// The main drive with this folder is pulled out, now.
    pub fn pull(dir: &Path) {
        PULLED.lock().unwrap().push(dir.to_path_buf());
    }

    pub(super) fn pulled_out(path: &Path) -> io::Result<()> {
        let gone = PULLED.lock().unwrap().iter().any(|d| path.starts_with(d));
        if gone { Err(io::Error::other("the drive isn't there any more")) } else { Ok(()) }
    }

    pub fn set(path: &Path, bad: Bad) {
        BAD.lock().unwrap().push((path.to_path_buf(), bad));
    }

    pub(super) fn at(path: &Path) -> Option<Bad> {
        BAD.lock().unwrap().iter().find(|b| b.0 == path).map(|b| b.1.clone())
    }

    /// Before `buf` is written to `f`: the failure due there, if any.
    pub(super) fn write(bad: &mut Option<Bad>, f: &mut File, buf: &[u8]) -> io::Result<()> {
        let pos = f.stream_position()?;
        match bad {
            Some(Bad::Fails { at, part, times }) if *times > 0 && pos + buf.len() as u64 > *at => {
                *times -= 1;
                if *part {
                    f.write_all(&buf[..at.saturating_sub(pos) as usize])?;
                }
                Err(io::Error::new(io::ErrorKind::StorageFull, "the drive is full"))
            }
            Some(Bad::Hangs { at }) if pos + buf.len() as u64 > *at => loop {
                std::thread::park();
            },
            Some(Bad::FailsSlowly(d)) => {
                std::thread::sleep(*d);
                Err(io::Error::other("the drive is full"))
            }
            _ => Ok(()),
        }
    }

    /// A backup's file on such a drive.
    pub(super) struct Drive {
        pub file: File,
        pub bad: Option<Bad>,
    }

    impl Write for Drive {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            write(&mut self.bad, &mut self.file, buf)?;
            self.file.write(buf)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.file.flush()
        }
    }

    impl Seek for Drive {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.file.seek(to)
        }
    }

    impl Sink for Drive {
        fn set_len(&mut self, len: u64) -> io::Result<()> {
            self.file.set_len(len)
        }
        fn sync_data(&mut self) -> io::Result<()> {
            match &self.bad {
                Some(Bad::SlowSync(d)) => std::thread::sleep(*d),
                Some(Bad::NoSync) => return Err(io::ErrorKind::Unsupported.into()),
                _ => {}
            }
            self.file.sync_data()
        }
        fn sync_all(&mut self) -> io::Result<()> {
            Sink::sync_data(self)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_both_and_survives_a_failed_backup() {
        let dir = std::env::temp_dir().join(format!("cutaway-mirror-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.bin"), dir.join("b.bin"));
        let mut m = MirrorFile::create(&a, Some(&b)).unwrap();
        m.write_all(b"hello world").unwrap();
        m.seek(SeekFrom::Start(0)).unwrap();
        m.write_all(b"H").unwrap();
        m.sync_all().unwrap();
        drop(m);
        assert_eq!(std::fs::read(&a).unwrap(), b"Hello world");
        assert_eq!(std::fs::read(&b).unwrap(), b"Hello world");

        // A backup folder that doesn't exist: the main file still works.
        let mut m = MirrorFile::create(&dir.join("c.bin"), Some(&dir.join("missing/c.bin"))).unwrap();
        assert!(m.take_backup_error().is_some());
        m.write_all(b"x").unwrap();
        assert!(!m.has_backup());
        drop(m);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A backup drive that stalls: the main file is written at once all
    /// the same, and once the backup is too far behind it's dropped with a
    /// warning (rather than the recording piling up in memory).
    #[test]
    fn a_slow_backup_never_holds_up_the_main_file() {
        struct Stalled(Arc<Mutex<Vec<u8>>>, crossbeam_channel::Receiver<()>);
        impl Write for Stalled {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                let _ = self.1.recv(); // (stuck until the test ends)
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        impl Seek for Stalled {
            fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
                Ok(0)
            }
        }
        impl Sink for Stalled {
            fn set_len(&mut self, _: u64) -> io::Result<()> {
                Ok(())
            }
            fn sync_data(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn sync_all(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let dir = std::env::temp_dir().join(format!("cutaway-mirror-slow-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut m = MirrorFile::create(&dir.join("a.bin"), None).unwrap();
        let (gate, stuck) = bounded::<()>(0);
        let stuck2 = stuck.clone();
        let got = Arc::new(Mutex::new(Vec::new()));
        let sink = Stalled(got.clone(), stuck);
        m.backup = Some(Backup::start(move || Ok((sink, None)), dir.join("b.bin"), 1 << 20).0);
        let started = std::time::Instant::now();
        let chunk = vec![7u8; 64 << 10];
        for _ in 0..160 {
            m.write_all(&chunk).unwrap();
        }
        assert!(started.elapsed() < Duration::from_secs(5), "the main file waited for the backup");
        assert_eq!(std::fs::metadata(dir.join("a.bin")).unwrap().len(), 160 * (64 << 10), "all of it in the main file");
        assert!(!m.has_backup(), "dropped once too far behind");
        let e = m.take_backup_error().unwrap();
        assert!(e.contains("can't keep up"), "{e}");
        // The end of the file doesn't wait for a backup that's gone.
        m.sync_all().unwrap();
        // Nor is one still stuck after a minute taken for finished: its file
        // isn't ours to mend, and one that was still going is said.
        let sink = Stalled(got.clone(), stuck2);
        let (b, _, over) = Backup::start(move || Ok((sink, None)), dir.join("b.bin"), 1 << 20);
        (m.backup, m.backup_over) = (Some(b), Some(over));
        m.write_all(&chunk).unwrap();
        m.let_go = Some(Instant::now() - PATIENCE);
        assert!(!m.end_backup() && !m.has_backup());
        let e = m.take_backup_error().unwrap();
        assert!(e.contains("didn't finish"), "{e}");
        drop(gate);
        drop(m);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The backup catches up as the file ends: all of it is there once
    /// the file is finished.
    #[test]
    fn the_backup_is_complete_when_the_file_ends() {
        let dir = std::env::temp_dir().join(format!("cutaway-mirror-end-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.bin"), dir.join("b.bin"));
        let mut m = MirrorFile::create(&a, Some(&b)).unwrap();
        let chunk: Vec<u8> = (0..(256u32 << 10)).map(|i| i as u8).collect();
        for _ in 0..40 {
            m.write_all(&chunk).unwrap();
        }
        m.seek(SeekFrom::Start(3)).unwrap();
        m.write_all(b"XYZ").unwrap();
        m.set_len(10 << 20).unwrap();
        m.sync_all().unwrap();
        assert!(m.has_backup() && m.take_backup_error().is_none());
        assert!(m.end_backup() && m.take_backup_error().is_none(), "written and closed");
        assert_eq!(std::fs::read(&b).unwrap(), std::fs::read(&a).unwrap());
        drop(m);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A backup that fails while the end of the file waits for it is said at
    /// once, not after the longest wait: its thread never gets to the question.
    #[test]
    fn a_backup_that_fails_as_the_file_ends_isnt_waited_for() {
        let dir = std::env::temp_dir().join(format!("cutaway-mirror-fails-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let b = dir.join("b.bin");
        bad_drive::set(&b, bad_drive::Bad::FailsSlowly(Duration::from_millis(500)));
        let mut m = MirrorFile::create(&dir.join("a.bin"), Some(&b)).unwrap();
        m.write_all(b"hello").unwrap();
        let started = Instant::now();
        m.sync_all().unwrap();
        assert!(m.end_backup());
        assert!(started.elapsed() < Duration::from_secs(20), "waited {:?}", started.elapsed());
        let e = m.take_backup_error().unwrap();
        assert!(e.contains("the drive is full"), "{e}");
        drop(m);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Open files are put on the disk in the background, and let go of once closed.
    #[test]
    fn files_are_synced_while_open() {
        let dir = std::env::temp_dir().join(format!("cutaway-mirror-sync-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut m = MirrorFile::create(&dir.join("a.bin"), Some(&dir.join("b.bin"))).unwrap();
        // Each by its own thread: a backup drive that hangs must not stop
        // the main files being made safe.
        let (main, backup) = (dir.join("a.bin"), dir.join("b.bin"));
        assert!(syncer::MAIN.watches(&main) && !syncer::MAIN.watches(&backup));
        assert!(syncer::BACKUPS.watches(&backup) && !syncer::BACKUPS.watches(&main));
        m.write_all(b"hello").unwrap();
        syncer::MAIN.sync_now();
        syncer::BACKUPS.sync_now();
        assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), b"hello");
        let twin = Arc::downgrade(m.twin.as_ref().unwrap());
        assert!(m.end_backup());
        drop(m);
        assert!(twin.upgrade().is_none(), "closed: no longer synced");
        assert!(!syncer::BACKUPS.watches(&backup));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Files of a recording on two drives, the main one failing as told.
    fn on_drives(name: &str, main: Option<bad_drive::Bad>, copy: Option<bad_drive::Bad>, patience: Duration) -> (PathBuf, PathBuf, MirrorFile, Arc<Drives>) {
        let dir = std::env::temp_dir().join(format!("cutaway-mirror-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.bin"), dir.join("b.bin"));
        for (p, bad) in [(&a, main), (&b, copy)] {
            if let Some(bad) = bad {
                bad_drive::set(p, bad);
            }
        }
        let drives = Arc::new(Drives { patience, ..Default::default() });
        let m = MirrorFile::create_on(&a, Some(&b), Some(drives.clone())).unwrap();
        (a, b, m, drives)
    }

    /// The main drive fails: the backup has every byte, before and after, and
    /// nothing more goes to the main file though its drive works again.
    #[test]
    fn a_failed_main_drive_leaves_the_backup_carrying_on() {
        let (a, b, mut m, drives) = on_drives("fail", Some(bad_drive::Bad::Fails { at: 250, part: true, times: 1 }), None, PATIENCE);
        let told = Arc::new(Mutex::new(Vec::new()));
        let t2 = told.clone();
        drives.on_main_stopped(move |s| t2.lock().unwrap().push(s.why.clone()));
        let mut want = Vec::new();
        for i in 0..10u8 {
            m.write_all(&[i; 100]).unwrap();
            want.extend([i; 100]);
        }
        // Going back, as a WAV's header does, and carrying on at the end.
        let end = m.stream_position().unwrap();
        assert_eq!(end, 1000);
        m.seek(SeekFrom::Start(3)).unwrap();
        m.write_all(b"XYZ").unwrap();
        want[3..6].copy_from_slice(b"XYZ");
        m.seek(SeekFrom::Start(end)).unwrap();
        m.write_all(b"last").unwrap();
        want.extend(b"last");
        m.sync_all().unwrap();
        assert!(m.main_stopped() && m.take_backup_error().is_none() && m.len() == 1004);
        assert!(m.end_backup() && m.take_backup_error().is_none());
        assert_eq!(std::fs::read(&b).unwrap(), want);
        assert_eq!(std::fs::metadata(&a).unwrap().len(), 250, "as far as it got");
        assert_eq!(*told.lock().unwrap(), vec!["the drive is full"], "said once");
        assert!(drives.short_backups().is_empty() && !drives.main_lost());
        // Another file of the recording doesn't start there any more.
        let mut n = MirrorFile::create_on(&a.with_file_name("c.bin"), Some(&b.with_file_name("d.bin")), Some(drives.clone())).unwrap();
        n.write_all(b"more").unwrap();
        n.sync_all().unwrap();
        assert!(!a.with_file_name("c.bin").exists());
        assert_eq!(std::fs::read(b.with_file_name("d.bin")).unwrap(), b"more");
        assert_eq!(told.lock().unwrap().len(), 1);
        // Asked late, it's still told.
        let late = Arc::new(AtomicBool::new(false));
        let l2 = late.clone();
        drives.on_main_stopped(move |_| l2.store(true, Ordering::Relaxed));
        assert!(late.load(Ordering::Relaxed));
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    /// Without a whole backup there's nowhere to carry on: the file's error
    /// is said, as ever. The same when the backup fails after the main drive.
    #[test]
    fn a_file_with_no_copy_left_fails() {
        let full = |at| Some(bad_drive::Bad::Fails { at, part: false, times: 9 });
        // The backup first, then the main drive.
        let (a, _, mut m, drives) = on_drives("both", full(500), full(100), PATIENCE);
        for _ in 0..4 {
            m.write_all(&[1; 90]).unwrap();
            while m.take_backup_error().is_none() && m.has_backup() && drives.short_backups().is_empty() && m.pos > 90 {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(m.write_all(&[1; 200]).unwrap_err().to_string().contains("the drive is full"));
        assert_eq!(drives.short_backups(), vec![a.clone()]);
        assert!(drives.main_stopped().is_none(), "the file failed, nothing carried on");
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
        // The main drive first, then the backup.
        let (a, b, mut m, drives) = on_drives("both2", full(100), full(500), PATIENCE);
        let e = loop {
            if let Err(e) = m.write_all(&[1; 90]).and_then(|_| m.sync_all()) {
                break e;
            }
        };
        assert!(e.to_string().contains("b.bin stopped: the drive is full"), "{e}");
        assert!(drives.main_stopped().is_some() && m.end_backup());
        assert_eq!((std::fs::metadata(&a).unwrap().len(), std::fs::metadata(&b).unwrap().len()), (90, 450));
        assert!(m.write_all(b"x").is_err(), "and stays failed");
        // No backup at all.
        let p = a.with_file_name("alone.bin");
        bad_drive::set(&p, bad_drive::Bad::Fails { at: 10, part: false, times: 9 });
        let mut m = MirrorFile::create_on(&p, None, Some(drives)).unwrap();
        assert!(m.write_all(&[1; 90]).is_err());
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    /// A main drive where the file can't even be made.
    #[test]
    fn a_file_that_cant_start_on_the_main_drive_starts_in_the_backup() {
        let dir = std::env::temp_dir().join(format!("cutaway-mirror-start-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let drives = Arc::new(Drives::default());
        let mut m = MirrorFile::create_on(&dir.join("gone/a.bin"), Some(&dir.join("b.bin")), Some(drives.clone())).unwrap();
        m.write_all(b"hello").unwrap();
        m.sync_all().unwrap();
        assert_eq!(std::fs::read(dir.join("b.bin")).unwrap(), b"hello");
        assert!(drives.main_stopped().is_some() && drives.main_lost());
        assert!(MirrorFile::create_on(&dir.join("gone/a.bin"), Some(&dir.join("gone/b.bin")), Some(Arc::new(Drives::default()))).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The main drive is almost full: files leave it at their next change,
    /// except one whose backup had stopped.
    #[test]
    fn files_leave_a_drive_about_to_fill() {
        let (a, b, mut m, drives) = on_drives("leave", None, None, PATIENCE);
        let c = a.with_file_name("c.bin");
        let mut only = MirrorFile::create_on(&c, Some(&a.with_file_name("gone/c.bin")), Some(drives.clone())).unwrap();
        assert!(only.take_backup_error().is_some());
        m.write_all(b"one").unwrap();
        only.write_all(b"one").unwrap();
        drives.leave_main("almost full".into());
        m.write_all(b"two").unwrap();
        only.write_all(b"two").unwrap();
        m.sync_all().unwrap();
        only.sync_all().unwrap();
        assert_eq!((std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap()), (b"one".to_vec(), b"onetwo".to_vec()));
        assert_eq!(std::fs::read(&c).unwrap(), b"onetwo");
        assert!(!drives.main_lost());
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    /// A dying drive takes what it's given and says it lost it only when
    /// asked to put it on the disk, which happens in the background.
    #[test]
    fn a_drive_that_loses_what_it_took_has_failed() {
        let (a, b, mut m, drives) = on_drives("loses", Some(bad_drive::Bad::LosesIt), None, PATIENCE);
        m.write_all(b"one").unwrap();
        syncer::MAIN.sync_now();
        m.write_all(b"two").unwrap();
        m.write_all(b"three").unwrap();
        m.sync_all().unwrap();
        assert!(m.main_stopped() && drives.main_lost());
        assert_eq!(std::fs::read(&b).unwrap(), b"onetwothree");
        drop(m);
        // The backup that loses it has stopped (and the main file is fine).
        let c = a.with_file_name("c.bin");
        let d = a.with_file_name("d.bin");
        bad_drive::set(&d, bad_drive::Bad::LosesIt);
        let mut m = MirrorFile::create_on(&c, Some(&d), Some(Arc::new(Drives::default()))).unwrap();
        m.write_all(b"one").unwrap();
        syncer::BACKUPS.sync_now();
        m.sync_all().unwrap();
        assert!(!m.main_stopped() && m.take_backup_error().is_some());
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    /// Some network drives can't be asked to put a file on the disk: the
    /// copy is whole, so it isn't called short.
    #[test]
    fn a_drive_that_cant_be_asked_to_sync_is_fine() {
        let (a, b, mut m, drives) = on_drives("nosync", None, Some(bad_drive::Bad::NoSync), PATIENCE);
        m.write_all(b"hello").unwrap();
        m.sync_data().unwrap();
        m.sync_all().unwrap();
        assert!(m.end_backup() && m.take_backup_error().is_none());
        assert!(drives.short_backups().is_empty());
        assert_eq!(std::fs::read(&b).unwrap(), b"hello");
        assert!(can_skip(Err(io::Error::from(io::ErrorKind::StorageFull))).is_err());
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    /// A backup drive that never answers: one file waits its time, and the
    /// ones after it (and anything else asked of that drive) don't.
    #[test]
    fn a_backup_that_never_answers_is_waited_for_once() {
        let patience = Duration::from_millis(400);
        let (a, b, mut m, drives) = on_drives("hangs", None, Some(bad_drive::Bad::Hangs { at: 0 }), patience);
        m.write_all(b"hello").unwrap();
        m.sync_all().unwrap();
        assert!(drives.backup_silent());
        assert_eq!(drives.short_backups(), vec![a.clone()]);
        assert!(!m.end_backup(), "still being written: not ours to mend");
        // From here on, with the usual patience: a wait would show.
        let slow = Arc::new(Drives::default());
        slow.backup_silent.store(true, Ordering::Relaxed);
        let started = Instant::now();
        let mut n = MirrorFile::create_on(&a.with_file_name("c.bin"), Some(&b), Some(slow.clone())).unwrap();
        assert!(n.take_backup_error().unwrap().contains("stopped answering"));
        n.write_all(b"more").unwrap();
        n.sync_all().unwrap();
        assert!(n.end_backup());
        assert_eq!(slow.ask(true, || 1), None);
        assert_eq!(slow.ask(false, || 1), Some(1), "the main drive still answers");
        assert_eq!(slow.short_backups(), vec![a.with_file_name("c.bin")]);
        assert!(started.elapsed() < Duration::from_secs(20), "waited {:?}", started.elapsed());
        assert_eq!(drives.ask(false, || loop { std::thread::park() }), None::<()>);
        assert!(drives.main_silent());
        // When it's the only copy, its silence ends the file.
        let (c, _, mut m, _) = on_drives("hangs2", Some(bad_drive::Bad::Fails { at: 0, part: false, times: 1 }), Some(bad_drive::Bad::Hangs { at: 0 }), patience);
        m.write_all(b"hello").unwrap();
        assert!(m.sync_all().unwrap_err().to_string().contains("didn't finish"));
        for p in [a, c] {
            let _ = std::fs::remove_dir_all(p.parent().unwrap());
        }
    }

    /// Both drives go together: a file whose backup failed first, without
    /// anyone having asked, isn't counted as one that goes on.
    #[test]
    fn a_backup_that_failed_unasked_doesnt_count() {
        let full = || Some(bad_drive::Bad::Fails { at: 100, part: false, times: 9 });
        let (a, _, mut m, drives) = on_drives("unasked", full(), full(), PATIENCE);
        let (c, d) = (a.with_file_name("c.bin"), a.with_file_name("d.bin"));
        bad_drive::set(&c, full().unwrap());
        bad_drive::set(&d, full().unwrap());
        let mut n = MirrorFile::create_on(&c, Some(&d), Some(drives.clone())).unwrap();
        assert!(drives.others_go_on() && !drives.nothing_goes_on());
        for (k, f) in [&mut m, &mut n].into_iter().enumerate() {
            f.on_backup(Op::Write(vec![1; 200]), 200).unwrap();
            let t0 = Instant::now();
            while f.backup.as_ref().unwrap().failure().is_none() {
                assert!(t0.elapsed() < Duration::from_secs(20));
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(f.has_backup(), "nobody asked yet");
            assert!(f.write_all(&[1; 200]).unwrap_err().to_string().contains("the drive is full"));
            assert!(!f.has_backup() && f.take_backup_error().is_some_and(|e| e.contains("the drive is full")), "said too");
            assert_eq!(drives.others_go_on(), k == 0, "file {k}");
        }
        assert_eq!(drives.short_backups(), vec![a.clone(), c]);
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    /// One that has stopped for another reason isn't counted either, though
    /// its backup was fine; nor is one with nothing to write any more, which
    /// is all that's left when the input's plug went with the drives.
    #[test]
    fn a_file_that_stopped_or_has_nothing_to_write_doesnt_count() {
        let (a, _, m, drives) = on_drives("stopped", None, None, PATIENCE);
        let mut idle = MirrorFile::create_on(&a.with_file_name("c.bin"), Some(&a.with_file_name("d.bin")), Some(drives.clone())).unwrap();
        m.stopped_for_good();
        assert!(m.has_backup() && drives.others_go_on());
        m.stopped_for_good();
        assert!(drives.others_go_on(), "once");
        drives.all_idle();
        assert!(!drives.others_go_on());
        assert!(!drives.nothing_goes_on(), "no file has failed: only quiet");
        drives.file_stopped("ISO 2");
        assert!(drives.nothing_goes_on());
        idle.write_all(b"back").unwrap();
        assert!(drives.others_go_on() && !drives.nothing_goes_on());
        // No file is open at all: the encoders are being started again, and
        // new files follow.
        drop(idle);
        assert!(!drives.others_go_on() && !drives.nothing_goes_on());
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    /// A slow drive: how long each write takes it, and putting a file on it
    /// (one file at a time).
    struct Slow {
        file: File,
        write: Duration,
        sync: Duration,
        turn: Arc<Mutex<()>>,
    }

    impl Write for Slow {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            std::thread::sleep(self.write);
            self.file.write(b)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Seek for Slow {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.file.seek(to)
        }
    }

    impl Sink for Slow {
        fn set_len(&mut self, n: u64) -> io::Result<()> {
            self.file.set_len(n)
        }
        fn sync_data(&mut self) -> io::Result<()> {
            Ok(())
        }
        fn sync_all(&mut self) -> io::Result<()> {
            let _turn = self.turn.lock().unwrap();
            std::thread::sleep(self.sync);
            Ok(())
        }
    }

    /// `m`'s backup copy, at `b`, goes to a slow drive, and is the only one.
    fn only_on(m: &mut MirrorFile, b: &Path, write: Duration, sync: Duration, turn: &Arc<Mutex<()>>) {
        let slow = Slow { file: File::create(b).unwrap(), write, sync, turn: turn.clone() };
        let (slow, _, over) = Backup::start(move || Ok((slow, None)), b.to_path_buf(), BACKUP_BEHIND);
        (m.backup, m.backup_over) = (Some(slow), Some(over));
        m.is_backed(true);
        m.carry_on_alone(io::Error::other("gone")).unwrap();
    }

    /// Everything a slow drive still has to take can be waiting in one
    /// request, which can't say how it's getting on: the only copy gets the
    /// time for that, and the window says how much is left.
    #[test]
    fn the_last_flush_of_the_only_copy_gets_its_time() {
        let patience = Duration::from_millis(500);
        let (a, b, mut m, drives) = on_drives("last-flush", None, None, patience);
        only_on(&mut m, &b, Duration::ZERO, patience * 3, &Default::default());
        m.write_all(&[1; 5000]).unwrap();
        let ended = std::thread::spawn(move || {
            let r = m.sync_all().map_err(|e| e.to_string());
            (r, m.end_backup(), m.take_backup_error())
        });
        let started = Instant::now();
        while !ended.is_finished() {
            // (All of it is written: only the drive has to catch up.)
            if started.elapsed() > patience && started.elapsed() < patience * 2 {
                assert_eq!(drives.left_to_write(), 5000);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(ended.join().unwrap(), (Ok(()), true, None));
        assert!(started.elapsed() > patience * 2, "it was still busy");
        assert!(!drives.backup_silent() && !drives.both_stopped());
        assert_eq!(drives.left_to_write(), 0);
        // Other work there gets as long, and no longer.
        assert_eq!(drives.ask(true, move || std::thread::sleep(patience * 2)), Some(()));
        assert_eq!(drives.ask(true, || loop { std::thread::park() }), None::<()>);
        assert!(drives.backup_silent());
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    /// All files end at once, and a slow drive gets to one after another:
    /// the last isn't given up on while the others are finished.
    #[test]
    fn a_drive_busy_with_the_other_files_still_answers() {
        let patience = Duration::from_millis(400);
        let (a, _, _, drives) = on_drives("in-turn", None, None, patience);
        let turn: Arc<Mutex<()>> = Default::default();
        let started = Instant::now();
        let files: Vec<_> = (0..5)
            .map(|i| {
                let (p, b) = (a.with_file_name(format!("{i}.bin")), a.with_file_name(format!("{i}-copy.bin")));
                let mut m = MirrorFile::create_on(&p, Some(&b), Some(drives.clone())).unwrap();
                only_on(&mut m, &b, Duration::ZERO, patience * 2, &turn);
                m.write_all(b"hello").unwrap();
                std::thread::spawn(move || m.sync_all().map_err(|e| e.to_string()))
            })
            .collect();
        for f in files {
            assert_eq!(f.join().unwrap(), Ok(()));
        }
        assert!(started.elapsed() > drives.last_patience(), "longer than any one is waited for");
        assert!(!drives.backup_silent());
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    /// Once Stop was pressed nothing more is coming, so the only copy gets
    /// that time for what was still waiting to be written, too.
    #[test]
    fn the_only_copy_gets_longer_once_stop_was_pressed() {
        let patience = Duration::from_millis(400);
        for ending in [true, false] {
            let (a, b, mut m, drives) = on_drives(&format!("ending-{ending}"), None, None, patience);
            only_on(&mut m, &b, patience * 3, Duration::ZERO, &Default::default());
            m.backup.as_mut().unwrap().max_behind = 10;
            if ending {
                drives.recording_ends();
            }
            m.write_all(b"one").unwrap();
            assert_eq!(m.write_all(b"two, longer").is_ok(), ending);
            assert_eq!(drives.backup_silent(), !ending);
            let _ = std::fs::remove_dir_all(a.parent().unwrap());
        }
    }

    /// A picture's later file, by what it's called, ends the trouble of the
    /// one before it, and nobody else's.
    #[test]
    fn a_file_that_starts_again_isnt_stopped() {
        let drives = Drives::default();
        for l in ["ISO 2 (Cam (left))", "ISO 2 (Cam (left)) proxy", "ISO 3 (Cam)", "Program"] {
            drives.file_stopped(l);
        }
        drives.file_starts("ISO 2 (Cam (left), from 00-12-03)");
        assert_eq!(drives.still_stopped(), ["ISO 2 (Cam (left)) proxy", "ISO 3 (Cam)", "Program"]);
        drives.file_starts("ISO 2 (Cam (left), from 00-12-03), from 00-13-00 proxy");
        drives.file_starts("Program, from 00-14-00");
        assert_eq!(drives.still_stopped(), ["ISO 3 (Cam)"]);
        drives.file_stopped("Program");
        assert_eq!(drives.still_stopped(), ["ISO 3 (Cam)", "Program"], "and stopped again");
        assert_eq!(drives.stopped_files().len(), 4, "for the notes, all of them");
    }

    /// The end of a file whose only copy is on a slow drive waits for as
    /// long as that gets on, not once.
    #[test]
    fn the_end_of_the_only_copy_waits_while_it_gets_on() {
        for asked in [true, false] {
            // (Thirty writes take three seconds: well over one patience, and
            // over the longer one at the end.)
            let (a, b, mut m, drives) = on_drives(&format!("gets-on-{asked}"), None, None, Duration::from_millis(400));
            only_on(&mut m, &b, Duration::from_millis(100), Duration::ZERO, &Default::default());
            for i in 0..30u8 {
                m.write_all(&[i; 1000]).unwrap();
            }
            // (What the window says it's waiting for.)
            assert!((20_000..=30_000).contains(&drives.left_to_write()), "{}", drives.left_to_write());
            let started = Instant::now();
            if asked {
                m.sync_all().unwrap();
            }
            assert!(m.end_backup() && m.take_backup_error().is_none());
            assert!(started.elapsed() > Duration::from_millis(2200), "it was still being written");
            assert!(!drives.backup_silent() && !drives.both_stopped() && drives.short_backups().is_empty());
            assert_eq!(drives.left_to_write(), 0);
            assert_eq!(std::fs::metadata(&b).unwrap().len(), 30_000);
            let _ = std::fs::remove_dir_all(a.parent().unwrap());
        }
    }

    /// Once it's the only copy, a backup that falls behind is waited for,
    /// never dropped: everything gets there.
    #[test]
    fn the_only_copy_is_waited_for() {
        let (a, b, mut m, drives) = on_drives("behind", Some(bad_drive::Bad::Fails { at: 10, part: false, times: 1 }), None, PATIENCE);
        m.backup.as_mut().unwrap().max_behind = 1000;
        for i in 0..200u8 {
            m.write_all(&[i; 900]).unwrap();
        }
        // (One write bigger than all it may be behind, too.)
        m.write_all(&[7; 5000]).unwrap();
        m.sync_all().unwrap();
        assert!(m.end_backup() && drives.main_stopped().is_some());
        let got = std::fs::read(&b).unwrap();
        assert_eq!(got.len(), 200 * 900 + 5000);
        assert!((0..200usize).all(|i| got[i * 900..(i + 1) * 900].iter().all(|x| *x == i as u8)));
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }
}
