//! The YouTube events that may still be open: this computer's own list, kept
//! beside the settings. An event goes on it when its show goes live, and
//! comes off once it's known to be over, so closing Cutaway offline, a
//! crash or opening another show never loses one that's still on air.

use crate::util::LockExt;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OpenEvent {
    /// YouTube's.
    pub id: String,
    pub title: String,
    /// The show was stopped: it's only still to be ended. (Not set: Cutaway
    /// closed unexpectedly while live, and the show may go on.)
    pub stopped: bool,
    /// Said that it's still open (the page goes on saying it).
    pub trouble: bool,
    /// Said so again at a start of Cutaway: once is enough.
    pub said_at_start: bool,
}

impl OpenEvent {
    /// For a sentence: `the YouTube event "Show 12"`.
    pub fn name(&self) -> String {
        match self.title.trim() {
            "" => "your last YouTube event".into(),
            t => format!("the YouTube event \"{}\"", crate::util::truncate_str(t, 60)),
        }
    }
}

/// The list. Copies share it, and it's written at every change, from
/// whichever thread that is: a job ending an event at quit has no window left
/// to tell.
#[derive(Clone, Default)]
pub struct OpenEvents {
    list: Arc<Mutex<Vec<OpenEvent>>>,
    /// None: only for this session (the demo, the command line).
    file: Option<Arc<PathBuf>>,
}

/// Its file, beside the settings file `config`.
pub fn file(config: &Path) -> PathBuf {
    config.with_file_name("youtube-events.json")
}

impl OpenEvents {
    pub fn load(file: PathBuf) -> OpenEvents {
        let list = match std::fs::read_to_string(&file) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                eprintln!("{}: couldn't be read ({e})", file.display());
                Vec::new()
            }),
            Err(_) => Vec::new(),
        };
        OpenEvents { list: Arc::new(Mutex::new(list)), file: Some(Arc::new(file)) }
    }

    pub fn all(&self) -> Vec<OpenEvent> {
        self.list.lock_ok().clone()
    }

    fn change(&self, f: impl FnOnce(&mut Vec<OpenEvent>)) {
        let mut list = self.list.lock_ok();
        let before = list.clone();
        f(&mut list);
        if *list == before {
            return;
        }
        // (Written under the lock, so the newest is what stays.)
        let Some(file) = &self.file else { return };
        let r = if list.is_empty() {
            std::fs::remove_file(file.as_path())
        } else {
            let tmp = file.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_string_pretty(&*list).unwrap_or_default()).and_then(|_| std::fs::rename(&tmp, file.as_path()))
        };
        if let Err(e) = r {
            eprintln!("{}: couldn't be saved ({e})", file.display());
        }
    }

    /// Live now (again, maybe).
    pub fn live(&self, id: &str, title: &str) {
        self.change(|l| {
            l.retain(|e| e.id != id);
            l.push(OpenEvent { id: id.into(), title: title.into(), ..Default::default() });
        });
    }

    /// Its show has stopped: it's to be ended.
    pub fn stopped(&self, id: &str, title: &str) {
        self.change(|l| match l.iter_mut().find(|e| e.id == id) {
            Some(e) => e.stopped = true,
            None => l.push(OpenEvent { id: id.into(), title: title.into(), stopped: true, ..Default::default() }),
        });
    }

    /// The person has been told it's still open.
    pub fn told(&self, id: &str, at_start: bool) {
        self.change(|l| {
            if let Some(e) = l.iter_mut().find(|e| e.id == id) {
                e.trouble = true;
                e.said_at_start |= at_start;
            }
        });
    }

    /// It's known to be over (or never started, or is gone).
    pub fn over(&self, id: &str) {
        self.change(|l| l.retain(|e| e.id != id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What's still open is there at the next start, and the file goes with
    /// the last one.
    #[test]
    fn events_still_open_are_kept_for_the_next_start() {
        let dir = std::env::temp_dir().join(format!("cutaway-open-events-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = file(&dir.join("config.toml"));
        let l = OpenEvents::load(file.clone());
        l.live("ev1", "Show 12");
        l.live("ev2", "Show 13");
        l.stopped("ev1", "");
        l.told("ev1", false);
        l.over("ev2");
        let again = OpenEvents::load(file.clone());
        assert_eq!(again.all(), [OpenEvent { id: "ev1".into(), title: "Show 12".into(), stopped: true, trouble: true, said_at_start: false }]);
        // Live again: as new.
        again.live("ev1", "Show 12");
        assert_eq!(OpenEvents::load(file.clone()).all(), [OpenEvent { id: "ev1".into(), title: "Show 12".into(), ..Default::default() }]);
        again.over("ev1");
        assert!(!file.exists());
        // A damaged file loses the list, never the start.
        std::fs::write(&file, "{").unwrap();
        assert!(OpenEvents::load(file).all().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
