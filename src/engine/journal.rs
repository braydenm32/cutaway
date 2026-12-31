//! The take's journal: a few lines in the take folder, written as the
//! take goes (`.take-journal.jsonl`), so a take rescued after a crash or a
//! power cut gets back what otherwise lives only in memory until Stop:
//! the switches (the live edit), the markers and the files' details.
//!
//! One JSON object a line: the take's start first, then each switch,
//! marker (and marker rename or delete) and file change as it happens.
//! Each line goes to disk straight away, on a thread of its own so a
//! switch never waits for the drive. At a normal Stop the side files are
//! written as usual and the journal is removed; the rescue reads it back
//! and writes the same side files (`take::rebuild_from_journal`).

use super::export::ExportFile;
use super::recorder::Marker;
use super::switcher::SwitchEvent;
use crate::config::OutputConfig;
use crate::media::Ns;
use crate::util::LockExt;
use crossbeam_channel::{bounded, unbounded, Receiver, RecvTimeoutError, Sender};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// The journal's file name in the take folder.
pub const FILE: &str = ".take-journal.jsonl";

/// What the take started with: everything the side files need besides the
/// switches and markers.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Start {
    /// The take's name (its folder's).
    pub take: String,
    /// Host time of the files' first frame (switch times are host times).
    pub t0: Ns,
    pub fps: u32,
    pub canvas: (u32, u32),
    /// Wall clock at the first frame (RFC 3339).
    pub wall: String,
    /// Time of day at the first frame, in seconds since midnight.
    pub tc_seconds: f64,
    pub first_scene: String,
    pub first_angle: Option<usize>,
    /// Every video file (paths are file names in the take folder).
    pub files: Vec<ExportFile>,
    /// The setup summary for Take.txt.
    pub setup: String,
    /// The recording settings the take was made with.
    pub output: OutputConfig,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Entry {
    Start(Box<Start>),
    Switch(SwitchEvent),
    Marker(Marker),
    /// The marker at `at` renamed.
    Rename { at: Ns, name: String },
    /// The marker at `at` taken out.
    Delete { at: Ns },
    /// A source's file ended `length` into the take (it left the show).
    Ends { source: usize, length: Ns },
    /// This file (a file name) ended `length` into the take: its encoder
    /// failed, and another carries on.
    FileEnds { path: PathBuf, length: Ns },
    /// A file started during the take (path is a file name).
    File(ExportFile),
    /// A close-up saved as a crop moved: its shot from `at` (from the
    /// start of the take), as fractions of the wide picture.
    Shot { source: usize, at: Ns, rect: [f32; 4] },
    /// The main drive stopped, `at` from the start of the take: from there on
    /// the backup folder has the whole take.
    MainStopped(MainStopped),
}

/// See `Entry::MainStopped`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MainStopped {
    pub at: Ns,
    #[serde(default)]
    pub why: String,
    /// The take's folder on each drive.
    pub main: PathBuf,
    pub backup: PathBuf,
}

/// The longest the end of a take waits for a journal's drive.
const PATIENCE: Duration = Duration::from_secs(60);

/// Writes the journal to the take folder (and its backup copy), each on a
/// thread of its own: a drive that hangs doesn't stop the other's.
pub struct Journal {
    copies: Mutex<Vec<Copy>>,
}

struct Copy {
    path: PathBuf,
    /// None once nothing more is coming.
    tx: Option<Sender<String>>,
    /// Ends when its thread does.
    over: Receiver<()>,
    /// Its drive has stopped answering: not waited for.
    silent: bool,
}

fn line(e: &Entry) -> Option<String> {
    serde_json::to_string(e).ok().map(|mut s| {
        s.push('\n');
        s
    })
}

impl Journal {
    /// Starts the journal in each of `dirs` with the take's start. A
    /// folder where it can't be written is skipped (the take goes on; only
    /// a rescue would miss it). None when it couldn't be written anywhere.
    pub fn create(dirs: &[&Path], start: Start) -> Option<Journal> {
        let first = line(&Entry::Start(Box::new(start)))?;
        let mut copies = Vec::new();
        for d in dirs {
            let path = d.join(FILE);
            let Ok(mut f) = File::create(&path) else { continue };
            if f.write_all(first.as_bytes()).is_err() {
                continue;
            }
            let _ = f.sync_data();
            let (tx, rx) = unbounded::<String>();
            let (running, over) = bounded::<()>(1);
            let write = move || {
                let _running = running;
                while let Ok(l) = rx.recv() {
                    let mut batch = l;
                    while let Ok(more) = rx.try_recv() {
                        batch.push_str(&more);
                    }
                    if f.write_all(batch.as_bytes()).is_ok() {
                        let _ = f.sync_data();
                    }
                }
                drop(f); // (closed before it's said to be over)
            };
            if std::thread::Builder::new().name("take journal".into()).spawn(write).is_ok() {
                copies.push(Copy { path, tx: Some(tx), over, silent: false });
            }
        }
        (!copies.is_empty()).then(|| Journal { copies: Mutex::new(copies) })
    }

    /// Adds a line (never waits for a drive).
    pub fn add(&self, e: &Entry) {
        let Some(l) = line(e) else { return };
        for tx in self.copies.lock_ok().iter().filter_map(|c| c.tx.as_ref()) {
            let _ = tx.send(l.clone());
        }
    }

    /// The drive with the journal in `dir` has stopped answering: don't wait
    /// for it.
    pub fn give_up(&self, dir: &Path) {
        for c in self.copies.lock_ok().iter_mut().filter(|c| c.path.parent() == Some(dir)) {
            c.silent = true;
        }
    }

    /// Writes what's waiting and stops.
    pub fn close(&self) {
        let mut copies = self.copies.lock_ok();
        for c in copies.iter_mut() {
            c.tx = None;
        }
        for c in copies.iter_mut().filter(|c| !c.silent) {
            c.silent = c.over.recv_timeout(PATIENCE) != Err(RecvTimeoutError::Disconnected);
        }
    }

    /// The take ended normally and its side files are written: the journal
    /// isn't needed any more.
    #[cfg(test)]
    pub fn remove(&self) {
        self.remove_but(None);
    }

    /// The same, but for the one in `keep`, where a file is still to be mended.
    pub fn remove_but(&self, keep: Option<&Path>) {
        self.close();
        for c in self.copies.lock_ok().iter().filter(|c| !c.silent && (keep.is_none() || c.path.parent() != keep)) {
            let _ = std::fs::remove_file(&c.path);
        }
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        self.close();
    }
}

/// A journal read back.
#[derive(Clone, Debug)]
pub struct Replay {
    pub start: Start,
    /// Switches in the order made.
    pub events: Vec<SwitchEvent>,
    /// Markers as they stood at the end, in time order.
    pub markers: Vec<Marker>,
    /// Every video file, with where each ended, and files started later.
    pub files: Vec<ExportFile>,
    /// The main drive stopped part way.
    pub main_stopped: Option<MainStopped>,
}

/// Reads a take's journal. A last line cut short by the crash is left out.
/// None when there's no journal (or its start is unreadable).
pub fn read(dir: &Path) -> Option<Replay> {
    let text = std::fs::read_to_string(dir.join(FILE)).ok()?;
    parse(&text)
}

pub fn parse(text: &str) -> Option<Replay> {
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let Entry::Start(start) = serde_json::from_str::<Entry>(lines.next()?).ok()? else { return None };
    let mut r = Replay { files: start.files.clone(), start: *start, events: Vec::new(), markers: Vec::new(), main_stopped: None };
    for l in lines {
        let Ok(e) = serde_json::from_str::<Entry>(l) else { continue };
        match e {
            Entry::Start(_) => {}
            Entry::Switch(s) => r.events.push(s),
            Entry::Marker(m) => {
                r.markers.push(m);
                r.markers.sort_by_key(|m| m.at);
            }
            Entry::Rename { at, name } => {
                if let Some(m) = r.markers.iter_mut().find(|m| m.at == at) {
                    m.name = name;
                }
            }
            Entry::Delete { at } => r.markers.retain(|m| m.at != at),
            Entry::Ends { source, length } => {
                // The latest file of that source (an earlier one may have
                // ended already).
                if let Some(f) = r.files.iter_mut().rev().find(|f| f.source == Some(source) && f.length.is_none()) {
                    f.length = Some(length);
                }
            }
            Entry::FileEnds { path, length } => {
                for f in r.files.iter_mut().filter(|f| f.path == path && f.crop.is_none() && f.length.is_none()) {
                    f.length = Some(length);
                }
            }
            Entry::File(mut f) => {
                // A close-up following its wide camera into another file:
                // its shots so far too, as some may be from before it.
                if let Some(c) = f.crop.as_mut() {
                    let earlier = r.files.iter().rev().find(|e| e.source == f.source).and_then(|e| e.crop.as_ref());
                    let mut keys = earlier.map(|e| e.keys.clone()).unwrap_or_default();
                    let last = keys.last().map_or(Ns::MIN, |k| k.0);
                    keys.extend(c.keys.iter().filter(|k| k.0 > last).copied());
                    c.keys = keys;
                }
                r.files.push(f);
            }
            Entry::MainStopped(m) => r.main_stopped = Some(m),
            Entry::Shot { source, at, rect } => {
                for c in r.files.iter_mut().filter(|f| f.source == Some(source)).filter_map(|f| f.crop.as_mut()) {
                    c.keys.push((at, rect));
                }
            }
        }
    }
    Some(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TransitionMode;

    fn start() -> Start {
        Start {
            take: "Show_2026-11-01_20-00-00".into(),
            t0: 5_000_000_000,
            fps: 30,
            canvas: (1920, 1080),
            wall: "2026-11-01T20:00:00+00:00".into(),
            tc_seconds: 72_000.0,
            first_scene: "Wide".into(),
            first_angle: Some(1),
            files: Vec::new(),
            setup: String::new(),
            output: OutputConfig::default(),
        }
    }

    #[test]
    fn written_and_read_back() {
        let dir = std::env::temp_dir().join(format!("cutaway-journal-{}", std::process::id()));
        let backup = dir.join("backup");
        std::fs::create_dir_all(&backup).unwrap();
        let j = Journal::create(&[&dir, &backup], start()).unwrap();
        j.add(&Entry::Switch(SwitchEvent { at: 6_000_000_000, scene: "Host".into(), mode: TransitionMode::Cut, duration_ms: 0, angle: Some(2) }));
        let m = |at, name: &str| Marker { at, name: name.into(), scene: "Host".into(), clip: false };
        j.add(&Entry::Marker(m(3_000_000_000, "Marker 2")));
        j.add(&Entry::Marker(m(1_000_000_000, "Marker 1")));
        j.add(&Entry::Rename { at: 3_000_000_000, name: "News".into() });
        j.add(&Entry::Delete { at: 1_000_000_000 });
        j.close();
        // A crash halfway through a line.
        let mut text = std::fs::read_to_string(dir.join(FILE)).unwrap();
        text.push_str("{\"kind\":\"marker\",\"at\":9");
        std::fs::write(dir.join(FILE), &text).unwrap();
        for d in [&dir, &backup] {
            let r = read(d).unwrap();
            assert_eq!(r.start.first_scene, "Wide");
            assert_eq!(r.events.len(), 1);
            assert_eq!(r.markers.iter().map(|m| (m.at, m.name.as_str())).collect::<Vec<_>>(), vec![(3_000_000_000, "News")]);
        }
        j.remove();
        assert!(!dir.join(FILE).exists() && !backup.join(FILE).exists());
        assert!(read(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A drive that never answers holds up neither the other's journal nor
    /// the end of the take.
    #[test]
    fn a_silent_drive_holds_up_only_its_own_journal() {
        let dir = std::env::temp_dir().join(format!("cutaway-journal-silent-{}", std::process::id()));
        let backup = dir.join("backup");
        std::fs::create_dir_all(&backup).unwrap();
        let j = Journal::create(&[&dir, &backup], start()).unwrap();
        // (Its thread stuck for good, as in a write that never comes back.)
        let (_stuck, over) = bounded::<()>(1);
        j.copies.lock_ok()[1].over = over;
        j.give_up(&backup);
        let gone = MainStopped { at: 9, why: String::new(), main: dir.clone(), backup: backup.clone() };
        j.add(&Entry::MainStopped(gone.clone()));
        let started = std::time::Instant::now();
        j.close();
        assert!(started.elapsed() < Duration::from_secs(20));
        assert_eq!(read(&dir).unwrap().main_stopped, Some(gone));
        j.remove();
        assert!(!dir.join(FILE).exists() && backup.join(FILE).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The Program's encoder failed 60 s in: its file ends there and another
    /// carries on. A close-up follows its wide camera into the new file, with
    /// the shots it had before that.
    #[test]
    fn files_that_carry_on_read_back() {
        use crate::engine::export::Crop;
        let file = |path: &str, source, start| ExportFile { path: path.into(), name: "P".into(), width: 1920, height: 1080, fps: 30, has_audio: false, source, tc_frame: None, length: None, clean: false, start, crop: None };
        let crop = |path: &str, start, keys| ExportFile { crop: Some(Crop { of: 3, size: (1920, 1080), keys }), ..file(path, Some(7), start) };
        const S: Ns = 1_000_000_000;
        let (left, right, top) = ([0.0, 0.0, 0.5, 0.5], [0.5, 0.0, 0.5, 0.5], [0.2, 0.0, 0.5, 0.5]);
        let mut st = start();
        st.files = vec![file("Program.mp4", None, 0), file("Cam.mp4", Some(3), 0), crop("Cam.mp4", 0, vec![(0, left)])];
        let mut text = line(&Entry::Start(Box::new(st))).unwrap();
        for e in [
            Entry::Shot { source: 7, at: 20 * S, rect: right },
            Entry::FileEnds { path: "Program.mp4".into(), length: 60 * S },
            Entry::File(file("Program (from 00-01-00).mp4", None, 60 * S)),
            Entry::FileEnds { path: "Cam.mp4".into(), length: 60 * S },
            Entry::File(file("Cam (from 00-01-00).mp4", Some(3), 60 * S)),
            Entry::File(crop("Cam (from 00-01-00).mp4", 60 * S, vec![(0, left)])),
            Entry::Shot { source: 7, at: 80 * S, rect: top },
        ] {
            text += &line(&e).unwrap();
        }
        let r = parse(&text).unwrap();
        let got: Vec<_> = r.files.iter().map(|f| (f.path.to_str().unwrap(), f.start / S, f.length.map(|l| l / S), f.crop.is_some())).collect();
        assert_eq!(
            got,
            [
                ("Program.mp4", 0, Some(60), false),
                ("Cam.mp4", 0, Some(60), false),
                ("Cam.mp4", 0, None, true),
                ("Program (from 00-01-00).mp4", 60, None, false),
                ("Cam (from 00-01-00).mp4", 60, None, false),
                ("Cam (from 00-01-00).mp4", 60, None, true),
            ]
        );
        assert_eq!(r.files[5].crop.as_ref().unwrap().keys, [(0, left), (20 * S, right), (80 * S, top)]);
    }

    /// A close-up saved as a crop: its shots come back with its entry
    /// (and one that joined later gets those from then on too).
    #[test]
    fn crop_shots_read_back() {
        use crate::engine::export::Crop;
        let crop = |start| ExportFile {
            path: "ISO_01_Cam_1.mp4".into(),
            name: "Cam 1 left".into(),
            width: 3840,
            height: 2160,
            fps: 30,
            has_audio: false,
            source: Some(7),
            tc_frame: None,
            length: None,
            clean: false,
            start,
            crop: Some(Crop { of: 3, size: (1920, 1080), keys: vec![(start, [0.0, 0.25, 0.5, 0.5])] }),
        };
        let mut s = start();
        s.files = vec![crop(0)];
        let mut text = line(&Entry::Start(Box::new(s))).unwrap();
        text += &line(&Entry::Shot { source: 7, at: 2_000_000_000, rect: [0.5, 0.25, 0.5, 0.5] }).unwrap();
        text += &line(&Entry::Shot { source: 9, at: 2_000_000_000, rect: [0.0, 0.0, 1.0, 1.0] }).unwrap();
        let r = parse(&text).unwrap();
        assert_eq!(r.files[0].crop.as_ref().unwrap().keys, vec![(0, [0.0, 0.25, 0.5, 0.5]), (2_000_000_000, [0.5, 0.25, 0.5, 0.5])]);
        // An older Cutaway's journal (no crops) reads as before.
        let mut plain = start();
        plain.files = vec![ExportFile { crop: None, ..crop(0) }];
        let j = line(&Entry::Start(Box::new(plain))).unwrap();
        assert!(!j.contains("crop"));
        assert!(parse(&j).unwrap().files[0].crop.is_none());
    }
}
