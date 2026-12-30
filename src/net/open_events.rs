//! The YouTube events that may still be open: this computer's own list, kept
//! beside the settings. An event goes on it when it's made (another show on
//! the same stream key can start it) or its show goes live, and comes off
//! once it's known to be over, so closing Cutaway offline, a crash or opening
//! another show never loses one that's still on air.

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
    /// Only looked at and said, never ended: its show hasn't been live from
    /// here, or it's on air from another computer.
    pub watched: bool,
    /// The Google account it's on (its name, nothing secret): with another
    /// signed in it's kept, and left alone.
    pub account: String,
    /// Said at a start that it's on another account.
    pub said_away: bool,
    /// When it was made or last live (seconds since 1970).
    pub since: i64,
}

impl OpenEvent {
    /// For a sentence: `the YouTube event "Show 12"`.
    pub fn name(&self) -> String {
        match self.title.trim() {
            "" => "your last YouTube event".into(),
            t => format!("the YouTube event \"{}\"", crate::util::truncate_str(t, 60)),
        }
    }

    /// It's on another Google account than the one signed in to now.
    pub fn away(&self, u: &crate::config::UploadConfig) -> bool {
        let (its, now) = (self.account.trim(), u.account.trim());
        u.signed_in() && !its.is_empty() && !now.is_empty() && !its.eq_ignore_ascii_case(now)
    }

    /// YouTube doesn't know it (for this sign-in: one Google account can have
    /// several channels). Whether it's been long enough to let it go.
    pub fn given_up(&self) -> bool {
        let days = if self.watched { 90 } else { 7 };
        chrono::Utc::now().timestamp() - self.since > days * 24 * 3600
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

    pub fn get(&self, id: &str) -> Option<OpenEvent> {
        self.list.lock_ok().iter().find(|e| e.id == id).cloned()
    }

    /// Made on YouTube (or changed there): it isn't live yet, but a show on
    /// the same stream key would start it.
    pub fn made(&self, id: &str, title: &str, account: &str) {
        self.change(|l| match l.iter_mut().find(|e| e.id == id) {
            Some(e) => e.title = title.into(),
            None => l.push(OpenEvent { id: id.into(), title: title.into(), watched: true, account: account.into(), since: chrono::Utc::now().timestamp(), ..Default::default() }),
        });
    }

    /// Live now (again, maybe). It stays on the account it was made on.
    pub fn live(&self, id: &str, title: &str, account: &str) {
        self.change(|l| {
            let was = l.iter().position(|e| e.id == id).map(|i| l.remove(i).account).filter(|a| !a.is_empty());
            l.push(OpenEvent { id: id.into(), title: title.into(), account: was.unwrap_or(account.into()), since: chrono::Utc::now().timestamp(), ..Default::default() });
        });
    }

    /// Its show has stopped: it's to be ended.
    pub fn stopped(&self, id: &str, title: &str, account: &str) {
        self.change(|l| match l.iter_mut().find(|e| e.id == id) {
            Some(e) => (e.stopped, e.watched) = (true, false),
            None => l.push(OpenEvent { id: id.into(), title: title.into(), stopped: true, account: account.into(), since: chrono::Utc::now().timestamp(), ..Default::default() }),
        });
    }

    /// Only to be looked at from now on, never ended.
    pub fn watch(&self, id: &str) {
        self.change(|l| {
            if let Some(e) = l.iter_mut().find(|e| e.id == id) {
                (e.watched, e.stopped) = (true, false);
            }
        });
    }

    /// As it was before (going live again came to nothing).
    pub fn put_back(&self, was: OpenEvent) {
        self.change(|l| {
            l.retain(|e| e.id != was.id);
            l.push(was);
        });
    }

    /// Said at a start that it's on another account.
    pub fn told_away(&self, id: &str) {
        self.change(|l| {
            if let Some(e) = l.iter_mut().find(|e| e.id == id) {
                (e.trouble, e.said_away) = (true, true);
            }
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

    /// It's known to be over (or deleted).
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
        l.made("ev1", "Show 12", "club@example.com");
        assert!(OpenEvents::load(file.clone()).get("ev1").is_some_and(|e| e.watched && !e.stopped && e.since > 0));
        // (Signed in to another account by now: it stays on its own.)
        l.live("ev1", "Show 12", "me@example.com");
        l.live("ev2", "Show 13", "me@example.com");
        l.stopped("ev1", "", "");
        l.told("ev1", false);
        l.over("ev2");
        let again = OpenEvents::load(file.clone());
        let expected = OpenEvent { id: "ev1".into(), title: "Show 12".into(), stopped: true, trouble: true, account: "club@example.com".into(), since: again.all()[0].since, ..Default::default() };
        assert_eq!(again.all(), [expected.clone()]);
        // Live again: as new.
        again.live("ev1", "Show 12", "");
        let e = OpenEvents::load(file.clone()).get("ev1").unwrap();
        assert!(!e.stopped && !e.trouble && !e.watched);
        // And that came to nothing: as before.
        again.put_back(expected.clone());
        assert_eq!(OpenEvents::load(file.clone()).all(), [expected]);
        again.over("ev1");
        assert!(!file.exists());
        // A damaged file loses the list, never the start.
        std::fs::write(&file, "{").unwrap();
        assert!(OpenEvents::load(file).all().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Another account is another account, however it's written; signed out,
    /// or not knowing, isn't.
    #[test]
    fn an_event_belongs_to_its_account() {
        let e = OpenEvent { account: "Club@example.com".into(), ..Default::default() };
        let u = |account: &str, token: &str| crate::config::UploadConfig { client_id: "c".into(), client_secret: "s".into(), refresh_token: token.into(), account: account.into(), ..Default::default() };
        assert!(e.away(&u("me@example.com", "t")));
        assert!(!e.away(&u("club@example.com ", "t")) && !e.away(&u("me@example.com", "")) && !e.away(&u("", "t")));
        assert!(!OpenEvent::default().away(&u("me@example.com", "t")));
        // Not found: kept for a while, not for ever.
        let days = |n: i64| chrono::Utc::now().timestamp() - n * 24 * 3600;
        assert!(!OpenEvent { since: days(6), ..Default::default() }.given_up() && OpenEvent { since: days(8), ..Default::default() }.given_up());
        assert!(!OpenEvent { since: days(60), watched: true, ..Default::default() }.given_up());
    }
}
