//! A file written to two places at once: the main recording and an optional
//! backup copy on another drive. If the backup fails (drive full or
//! unplugged), it's dropped and the main file carries on; the reason is
//! kept for the log.
//!
//! The backup is written by a thread of its own, a limited amount behind:
//! a slow backup drive (a USB stick, an SD card, a sleeping disk) never
//! holds up the main file. If it falls too far behind it's dropped with a
//! warning rather than piling the recording up in memory.

use anyhow::{Context, Result};
use crossbeam_channel::{bounded, Sender, TrySendError};
use std::fs::{File, Metadata};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How far (bytes) a backup may fall behind its main file before it's
/// dropped: several seconds of even a busy file, so a drive that pauses
/// for a moment (waking up) keeps its backup.
const BACKUP_BEHIND: u64 = 64 << 20;
/// Changes waiting for the backup (each write is up to about 1 MB).
const BACKUP_QUEUE: usize = 4096;
/// The longest the end of a file waits for its backup to catch up.
const BACKUP_FINISH: Duration = Duration::from_secs(60);

pub struct MirrorFile {
    main: File,
    backup: Option<Backup>,
    backup_error: Option<String>,
    /// Second handles to the same files, which a thread of their own puts
    /// on the disk every few seconds (see `syncer`).
    _synced: Vec<Arc<File>>,
}

/// What happens to the backup copy, in order.
enum Op {
    Write(Vec<u8>),
    Seek(u64),
    SetLen(u64),
    Flush,
    SyncData,
    /// Everything before it is on the disk: say so.
    SyncAll(Sender<()>),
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
        File::sync_data(self)
    }
    fn sync_all(&mut self) -> io::Result<()> {
        File::sync_all(self)
    }
}

/// The backup copy, written by its own thread.
struct Backup {
    path: PathBuf,
    tx: Sender<Op>,
    /// Bytes waiting to be written, and the most there may be.
    behind: Arc<AtomicU64>,
    max_behind: u64,
    /// Why it stopped (a write failed).
    failed: Arc<Mutex<Option<String>>>,
}

impl Backup {
    fn start(mut file: impl Sink + 'static, path: PathBuf, max_behind: u64) -> Backup {
        let (tx, rx) = bounded::<Op>(BACKUP_QUEUE);
        let behind = Arc::new(AtomicU64::new(0));
        let failed = Arc::new(Mutex::new(None));
        let (b2, f2) = (behind.clone(), failed.clone());
        let _ = std::thread::Builder::new().name("write backup".into()).spawn(move || {
            for op in rx {
                let r = match op {
                    Op::Write(d) => {
                        let r = file.write_all(&d);
                        b2.fetch_sub(d.len() as u64, Ordering::Relaxed);
                        r
                    }
                    Op::Seek(at) => file.seek(SeekFrom::Start(at)).map(|_| ()),
                    Op::SetLen(n) => file.set_len(n),
                    Op::Flush => file.flush(),
                    Op::SyncData => file.sync_data(),
                    Op::SyncAll(done) => {
                        let r = file.sync_all();
                        let _ = done.send(());
                        r
                    }
                };
                if let Err(e) = r {
                    *f2.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string());
                    // (The rest is dropped; whoever waits is let go.)
                    return;
                }
            }
        });
        Backup { path, tx, behind, max_behind, failed }
    }

    /// Why it stopped, if a write failed (said once).
    fn failure(&self) -> Option<String> {
        let e = self.failed.lock().unwrap_or_else(|e| e.into_inner()).take();
        e.map(|e| format!("backup {} stopped: {e}", self.path.display()))
    }
}

/// While a take records, every file is put on the disk (`sync_data`) every
/// few seconds by a thread of its own, so a power cut loses only the last
/// few seconds, and the writers never wait for it. The backups have another
/// thread: a backup drive that hangs doesn't hold up the main files.
mod syncer {
    use super::*;
    use std::sync::{Mutex, OnceLock, Weak};

    pub const EVERY: std::time::Duration = std::time::Duration::from_secs(4);

    /// Files put on the disk one after another by a thread of their own.
    pub struct Files {
        list: OnceLock<Mutex<Vec<Weak<File>>>>,
        thread: &'static str,
    }

    pub static MAIN: Files = Files { list: OnceLock::new(), thread: "sync to disk" };
    pub static BACKUPS: Files = Files { list: OnceLock::new(), thread: "sync backups" };

    impl Files {
        fn list(&'static self) -> &'static Mutex<Vec<Weak<File>>> {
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
            let live: Vec<Arc<File>> = {
                let mut f = self.list().lock().unwrap_or_else(|e| e.into_inner());
                f.retain(|w| w.strong_count() > 0);
                f.iter().filter_map(|w| w.upgrade()).collect()
            };
            for f in live {
                let _ = f.sync_data();
            }
        }

        /// Keep `file` synced while the returned handle lives.
        pub fn watch(&'static self, file: &File) -> Option<Arc<File>> {
            let twin = Arc::new(file.try_clone().ok()?);
            self.list().lock().unwrap_or_else(|e| e.into_inner()).push(Arc::downgrade(&twin));
            Some(twin)
        }

        #[cfg(test)]
        pub fn watches(&'static self, twin: &Arc<File>) -> bool {
            self.list().lock().unwrap().iter().any(|w| w.as_ptr() == Arc::as_ptr(twin))
        }
    }
}

impl MirrorFile {
    /// Create `path`, plus `backup` if given. A backup that can't be created
    /// is noted (see [`MirrorFile::take_backup_error`]) but isn't an error.
    pub fn create(path: &Path, backup: Option<&Path>) -> Result<MirrorFile> {
        let main = File::create(path).with_context(|| format!("creating {}", path.display()))?;
        let mut m = MirrorFile { _synced: syncer::MAIN.watch(&main).into_iter().collect(), main, backup: None, backup_error: None };
        if let Some(b) = backup {
            match File::create(b) {
                Ok(f) => {
                    m._synced.extend(syncer::BACKUPS.watch(&f));
                    m.backup = Some(Backup::start(f, b.to_path_buf(), BACKUP_BEHIND));
                }
                Err(e) => m.backup_error = Some(format!("couldn't create the backup {}: {e}", b.display())),
            }
        }
        Ok(m)
    }

    /// Hand `op` to the backup's thread (`bytes` of it to write). A backup
    /// that failed, or has fallen too far behind, is dropped (with the
    /// reason kept for the log); the main file never waits for it.
    fn on_backup(&mut self, op: Op, bytes: u64) {
        let Some(b) = &self.backup else { return };
        let mut problem = b.failure();
        if problem.is_none() {
            let behind = b.behind.load(Ordering::Relaxed);
            if behind + bytes > b.max_behind {
                problem = Some(too_slow(&b.path));
            } else {
                b.behind.fetch_add(bytes, Ordering::Relaxed);
                match b.tx.try_send(op) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => problem = Some(too_slow(&b.path)),
                    // (Its thread stopped: a write failed, said next time.)
                    Err(TrySendError::Disconnected(_)) => problem = Some(b.failure().unwrap_or_else(|| format!("backup {} stopped", b.path.display()))),
                }
            }
        }
        if let Some(p) = problem {
            self.backup_error = Some(p);
            self.backup = None;
        }
    }

    /// A problem with the backup copy since last asked.
    pub fn take_backup_error(&mut self) -> Option<String> {
        if self.backup_error.is_none() {
            if let Some(e) = self.backup.as_ref().and_then(Backup::failure) {
                self.backup_error = Some(e);
                self.backup = None;
            }
        }
        self.backup_error.take()
    }

    #[cfg(test)]
    pub fn has_backup(&self) -> bool {
        self.backup.is_some()
    }

    pub fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.main.set_len(len)?;
        self.on_backup(Op::SetLen(len), 0);
        Ok(())
    }

    pub fn sync_data(&mut self) -> io::Result<()> {
        self.main.sync_data()?;
        self.on_backup(Op::SyncData, 0);
        Ok(())
    }

    /// Everything on the disk: the main file now, and the backup once it
    /// has caught up (waited for, up to a limit, as the file ends).
    pub fn sync_all(&mut self) -> io::Result<()> {
        self.main.sync_all()?;
        let (tx, rx) = bounded(1);
        self.on_backup(Op::SyncAll(tx), 0);
        if let Some(b) = &self.backup {
            if rx.recv_timeout(BACKUP_FINISH).is_err() {
                // (Either it failed, which it says, or it's still writing.)
                let why = b.failure().unwrap_or_else(|| format!("backup {} didn't finish: its drive is too slow", b.path.display()));
                self.backup_error = Some(why);
                self.backup = None;
            }
        }
        Ok(())
    }

    pub fn metadata(&self) -> io::Result<Metadata> {
        self.main.metadata()
    }
}

fn too_slow(path: &Path) -> String {
    format!("backup {} stopped: its drive can't keep up with the recording", path.display())
}

impl Write for MirrorFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.main.write_all(buf)?;
        if self.backup.is_some() {
            self.on_backup(Op::Write(buf.to_vec()), buf.len() as u64);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.main.flush()?;
        self.on_backup(Op::Flush, 0);
        Ok(())
    }
}

impl Seek for MirrorFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let at = self.main.seek(pos)?;
        self.on_backup(Op::Seek(at), 0);
        Ok(at)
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
        let got = Arc::new(Mutex::new(Vec::new()));
        m.backup = Some(Backup::start(Stalled(got.clone(), stuck), dir.join("b.bin"), 1 << 20));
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
        assert_eq!(std::fs::read(&b).unwrap(), std::fs::read(&a).unwrap());
        drop(m);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Open files are put on the disk in the background, and let go of once closed.
    #[test]
    fn files_are_synced_while_open() {
        let dir = std::env::temp_dir().join(format!("cutaway-mirror-sync-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut m = MirrorFile::create(&dir.join("a.bin"), Some(&dir.join("b.bin"))).unwrap();
        assert_eq!(m._synced.len(), 2);
        // Each by its own thread: a backup drive that hangs must not stop
        // the main files being made safe.
        let (main, backup) = (&m._synced[0], &m._synced[1]);
        assert!(syncer::MAIN.watches(main) && !syncer::MAIN.watches(backup));
        assert!(syncer::BACKUPS.watches(backup) && !syncer::BACKUPS.watches(main));
        m.write_all(b"hello").unwrap();
        syncer::MAIN.sync_now();
        syncer::BACKUPS.sync_now();
        assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), b"hello");
        let twin = Arc::downgrade(&m._synced[0]);
        drop(m);
        assert!(twin.upgrade().is_none(), "closed: no longer synced");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
