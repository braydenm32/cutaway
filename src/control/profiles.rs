//! Show profiles: complete setups (sources, scenes, audio, graphics,
//! streaming...) saved under a name, to switch between shows in one click.

use crate::config::Config;
use crate::util::{safe_file_name, LockExt};
use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};

/// What a setup that isn't a show yet is saved as before another takes its place.
pub const UNNAMED: &str = "My setup";

/// What is known of a file: its time and size when it was read, and the
/// show's name in it.
type Known = std::collections::HashMap<PathBuf, ((Option<std::time::SystemTime>, u64), String)>;
static KNOWN: std::sync::LazyLock<std::sync::Mutex<Known>> = std::sync::LazyLock::new(Default::default);

/// The saved shows: (name, file). The real name is inside each file (file
/// names are made safe, so two names can share a safe form).
/// A file is only read again when it changes (menus list the shows on
/// every frame they're open).
fn entries(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(d) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<(PathBuf, (Option<std::time::SystemTime>, u64))> = d
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "toml"))
        .map(|e| {
            let m = e.metadata().ok();
            (e.path(), (m.as_ref().and_then(|m| m.modified().ok()), m.map_or(0, |m| m.len())))
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut known = KNOWN.lock_ok();
    known.retain(|p, _| p.parent() != Some(dir) || files.iter().any(|(f, _)| f == p));
    files
        .into_iter()
        .filter_map(|(p, stamp)| {
            if let Some((_, name)) = known.get(&p).filter(|(s, _)| *s == stamp) {
                return Some((name.clone(), p));
            }
            let named = Config::load(&p).ok().map(|c| c.ui.profile).filter(|n| !n.trim().is_empty());
            let name = named.or_else(|| p.file_stem().map(|s| s.to_string_lossy().to_string()))?;
            known.insert(p.clone(), (stamp, name.clone()));
            Some((name, p))
        })
        .collect()
}


/// The saved shows' files.
pub fn files(dir: &Path) -> Vec<PathBuf> {
    entries(dir).into_iter().map(|(_, p)| p).collect()
}

/// The file the show `name` is saved in.
fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    entries(dir).into_iter().find(|(n, _)| n.trim().eq_ignore_ascii_case(name.trim())).map(|(_, p)| p)
}

/// A file for a new show, not one another show uses.
fn new_file(dir: &Path, name: &str) -> PathBuf {
    let base = safe_file_name(name.trim());
    (1..)
        .map(|n| dir.join(if n == 1 { format!("{base}.toml") } else { format!("{base}_{n}.toml") }))
        .find(|p| !p.exists())
        .expect("a free file name")
}

/// Saved profiles, by name, sorted.
pub fn list(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = entries(dir).into_iter().map(|(n, _)| n).collect();
    v.sort_by_key(|s| s.to_lowercase());
    v.dedup();
    v
}

/// `base` as a name for a new show, or "base 2" and so on when it's taken.
pub fn free_name(dir: &Path, base: &str) -> String {
    free_among(&list(dir), base)
}

fn free_among(taken: &[String], base: &str) -> String {
    (1..).map(|i| if i == 1 { base.to_string() } else { format!("{base} {i}") }).find(|n| !taken.iter().any(|t| t.trim().eq_ignore_ascii_case(n))).expect("a free name")
}

/// The names for an import called `base`: the one the open setup is saved
/// under first, when it isn't a show yet (None: `open` is one), and the
/// import's own, which is never that one.
pub fn import_names(dir: &Path, base: &str, open: &str) -> (Option<String>, String) {
    let mut taken = list(dir);
    let unnamed = open.trim().is_empty().then(|| free_among(&taken, UNNAMED));
    taken.extend(unnamed.clone());
    let show = free_among(&taken, base);
    (unnamed, show)
}

/// Another setup is about to take the place of `open`: its show's file gets
/// its latest changes. A setup that isn't a show yet is saved as one
/// (`name_it`), so nothing is lost. Then the name `show` may have, free now
/// that `open` has its own ("" for none).
pub fn make_way(dir: &Path, open: &mut Config, name_it: bool, show: Option<&str>) -> Result<String> {
    let unnamed = open.ui.profile.trim().is_empty();
    if unnamed && name_it {
        open.ui.profile = free_name(dir, UNNAMED);
    }
    if !open.ui.profile.trim().is_empty() {
        if let Err(e) = save(dir, &open.ui.profile, open) {
            if unnamed {
                open.ui.profile.clear();
            }
            return Err(e);
        }
    }
    Ok(show.map(|n| free_name(dir, n)).unwrap_or_default())
}

/// Delete the saved show `name`, and forget the keys only it used
/// (`config_path`: the settings file). When it's the one that's `open`, that
/// carries on without a name: with it, the next change would write it again.
/// True if it was.
pub fn delete_show(config_path: &Path, name: &str, open: &mut Config) -> Result<bool> {
    delete(&crate::config::profiles_dir(config_path), name)?;
    crate::secrets::tidy(config_path);
    let was_open = open.ui.profile.trim().eq_ignore_ascii_case(name.trim());
    if was_open {
        open.ui.profile.clear();
    }
    Ok(was_open)
}

/// Save `cfg` as profile `name` (replacing one with that name). The remote's
/// PIN and the devices are the computer's: they don't go in a show's file.
pub fn save(dir: &Path, name: &str, cfg: &Config) -> Result<()> {
    let mut c = cfg.clone();
    crate::computer::leave_out(&mut c);
    write(dir, name, c)
}

fn write(dir: &Path, name: &str, mut c: Config) -> Result<()> {
    if name.trim().is_empty() {
        bail!("give the show a name");
    }
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    c.ui.profile = name.trim().to_string();
    let file = find(dir, name).unwrap_or_else(|| new_file(dir, name));
    let saved = c.save(&file);
    // (Read again next time, even if its time and size are what they were.)
    KNOWN.lock_ok().remove(&file);
    saved
}

pub fn load(dir: &Path, name: &str) -> Result<Config> {
    let p = find(dir, name).ok_or_else(|| anyhow!("there's no show called \"{name}\""))?;
    let mut c = Config::load(&p).with_context(|| format!("loading the show \"{name}\""))?;
    c.ui.profile = name.trim().to_string();
    Ok(c)
}

fn delete(dir: &Path, name: &str) -> Result<()> {
    let p = find(dir, name).ok_or_else(|| anyhow!("there's no show called \"{name}\""))?;
    std::fs::remove_file(p).with_context(|| format!("deleting the show \"{name}\""))
}

pub fn rename(dir: &Path, from: &str, to: &str) -> Result<()> {
    if to.trim().is_empty() {
        bail!("give the show a name");
    }
    // (Its own name in other capitals is fine: "friday" to "Friday".)
    if list(dir).iter().any(|n| n.trim() != from.trim() && n.trim().eq_ignore_ascii_case(to.trim())) {
        bail!("there's already a show called \"{to}\"");
    }
    let old = find(dir, from).ok_or_else(|| anyhow!("there's no show called \"{from}\""))?;
    let c = load(dir, from)?;
    // Only the capitals changed: `save` writes into the file it's in, which
    // must then stay (removing it as "the old one" would delete the show).
    let same_file = find(dir, to).as_ref() == Some(&old);
    // A new file first (even when both names have the same safe form), then
    // the old one goes. (All that was in it stays, also what an older
    // Cutaway kept there.)
    write(dir, to, c)?;
    if same_file {
        return Ok(());
    }
    std::fs::remove_file(old).with_context(|| format!("removing the old show \"{from}\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_list_load_rename_delete() {
        let dir = std::env::temp_dir().join(format!("cutaway-profiles-{}", std::process::id()));
        let mut cfg = Config::default();
        cfg.program.fps = 25;
        save(&dir, "Sunday Service", &cfg).unwrap();
        save(&dir, "Podcast: ep/1", &Config::default()).unwrap();
        assert_eq!(list(&dir), vec!["Podcast: ep/1".to_string(), "Sunday Service".to_string()]);
        let back = load(&dir, "Sunday Service").unwrap();
        assert_eq!(back.program.fps, 25);
        assert_eq!(back.ui.profile, "Sunday Service");
        rename(&dir, "Sunday Service", "Church").unwrap();
        assert_eq!(list(&dir), vec!["Church".to_string(), "Podcast: ep/1".to_string()]);
        delete(&dir, "Church").unwrap();
        assert_eq!(list(&dir).len(), 1);
        // Names with the same safe file name stay apart, and renaming to one
        // keeps the show.
        save(&dir, "Podcast_ ep_1", &Config::default()).unwrap();
        assert_eq!(list(&dir).len(), 2);
        rename(&dir, "Podcast_ ep_1", "Podcast  ep 1").unwrap();
        assert_eq!(list(&dir), vec!["Podcast  ep 1".to_string(), "Podcast: ep/1".to_string()]);
        assert!(load(&dir, "Podcast  ep 1").is_ok());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_new_show_never_takes_a_name_in_use() {
        let dir = std::env::temp_dir().join(format!("cutaway-profiles-free-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(free_name(&dir, "Friday"), "Friday", "no shows yet");
        save(&dir, "friday", &Config::default()).unwrap();
        assert_eq!(free_name(&dir, "Friday"), "Friday 2");
        save(&dir, "Friday 2", &Config::default()).unwrap();
        assert_eq!(free_name(&dir, "Friday"), "Friday 3");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// "My setup.toml", brought from another computer to one whose own setup
    /// isn't a show yet: that's saved as "My setup" first, and stays.
    #[test]
    fn an_import_never_takes_the_name_the_open_setup_was_just_saved_under() {
        let d = std::env::temp_dir().join(format!("cutaway-profiles-way-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let shows = d.join("profiles");
        for round in 1..=2 {
            // What the question says, before anything is saved.
            let (first, name) = import_names(&shows, "My setup", "");
            let first = first.unwrap();
            assert_ne!(first, name);
            // (The second time "My setup" and "My setup 2" are taken.)
            let mut open = Config::default();
            open.program.fps = 50;
            // (Even asked for by the very name.)
            let got = make_way(&shows, &mut open, true, Some("My setup")).unwrap();
            assert_eq!((&open.ui.profile, &got), (&first, &name), "round {round}");
            let mut import = Config::default();
            import.program.fps = 24;
            save(&shows, &got, &import).unwrap();
            assert_eq!(load(&shows, &first).unwrap().program.fps, 50, "the setup is still there");
            assert_eq!(load(&shows, &got).unwrap().program.fps, 24);
        }
        assert_eq!(list(&shows).len(), 4);
        // A show that's open keeps its name, with its latest changes; a reset
        // (no name to be had) saves nothing that isn't a show.
        assert_eq!(import_names(&shows, "Friday", "My setup"), (None, "Friday".into()));
        let mut open = load(&shows, "My setup").unwrap();
        open.program.fps = 60;
        assert_eq!(make_way(&shows, &mut open, true, Some("my setup")).unwrap(), "my setup 5");
        assert_eq!(load(&shows, "My setup").unwrap().program.fps, 60);
        assert_eq!(make_way(&shows, &mut Config::default(), false, None).unwrap(), "");
        assert_eq!(list(&shows).len(), 4);
        // It can't be saved: it stays without a name, and nothing takes its place.
        std::fs::remove_dir_all(&shows).unwrap();
        std::fs::write(&shows, "").unwrap();
        let mut open = Config::default();
        assert!(make_way(&shows, &mut open, true, Some("Friday")).is_err());
        assert_eq!(open.ui.profile, "");
        std::fs::remove_dir_all(&d).ok();
    }

    /// Deleting the open show, then changing something: it isn't written
    /// again. Deleting another leaves the open one's name alone.
    #[test]
    fn the_open_show_stays_deleted_when_something_changes() {
        let d = std::env::temp_dir().join(format!("cutaway-profiles-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (config, shows) = (d.join("config.toml"), d.join("profiles"));
        let saver = crate::config::Saver::new();
        let here = Default::default();
        let mut open = Config::default();
        open.ui.profile = "Friday".into();
        saver.queue(&config, open.clone(), &here, true);
        saver.wait();
        save(&shows, "Sunday", &Config::default()).unwrap();
        assert_eq!(list(&shows), ["Friday", "Sunday"]);
        assert!(!delete_show(&config, "Sunday", &mut open).unwrap());
        assert_eq!(open.ui.profile, "Friday");
        assert!(delete_show(&config, "Friday", &mut open).unwrap());
        for level in [-3.0, -6.0] {
            open.mix.monitor_volume_db = level;
            saver.queue(&config, open.clone(), &here, true);
            saver.wait();
            assert!(saver.take_failure().is_none());
            assert!(list(&shows).is_empty(), "it stays deleted");
        }
        let back = Config::load(&config).unwrap();
        assert_eq!((back.ui.profile.as_str(), back.mix.monitor_volume_db), ("", -6.0), "the settings carry on");
        std::fs::remove_dir_all(&d).ok();
    }

    /// The stream key only a deleted show had goes from the Keychain with
    /// it; the open show's stays.
    #[test]
    fn deleting_a_show_forgets_the_keys_only_it_used() {
        use crate::secrets::tests::{pretend, Mem};
        let d = std::env::temp_dir().join(format!("cutaway-profiles-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let (config, shows) = (d.join("config.toml"), d.join("profiles"));
        let mem = Mem::default();
        pretend(Some(mem.clone()));
        let with_key = |name: &str, key: &str| {
            let mut c = Config::default();
            c.ui.profile = name.into();
            c.streaming.destinations = vec![crate::config::StreamDestination { key: key.into(), ..Default::default() }];
            c
        };
        let mut open = with_key("Friday", "friday-key-1");
        open.save(&config).unwrap();
        save(&shows, "Friday", &open).unwrap();
        save(&shows, "Quiz", &with_key("Quiz", "quiz-key-1")).unwrap();
        let kept = || mem.text.lock().unwrap().clone().unwrap();
        assert!(kept().contains("friday-key-1") && kept().contains("quiz-key-1"));
        delete_show(&config, "Quiz", &mut open).unwrap();
        assert!(kept().contains("friday-key-1") && !kept().contains("quiz-key-1"), "{}", kept());
        pretend(None);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn correcting_only_the_capitals_of_a_name_keeps_the_show() {
        let dir = std::env::temp_dir().join(format!("cutaway-profiles-capitals-{}", std::process::id()));
        let mut cfg = Config::default();
        cfg.program.fps = 25;
        save(&dir, "friday", &cfg).unwrap();
        save(&dir, "Sunday", &Config::default()).unwrap();
        rename(&dir, "friday", "Friday night").unwrap();
        rename(&dir, "Friday night", "FRIDAY NIGHT").unwrap();
        assert_eq!(list(&dir), vec!["FRIDAY NIGHT".to_string(), "Sunday".to_string()]);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "still one file each");
        assert_eq!(load(&dir, "FRIDAY NIGHT").unwrap().program.fps, 25, "with everything in it");
        // Even when the disk stamps both with the same time (some keep time coarsely).
        let file = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).find(|p| !p.ends_with("Sunday.toml")).unwrap();
        let time = std::fs::metadata(&file).unwrap().modified().unwrap();
        rename(&dir, "FRIDAY NIGHT", "Friday Night").unwrap();
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();
        assert_eq!(list(&dir), vec!["Friday Night".to_string(), "Sunday".to_string()]);
        rename(&dir, "Friday Night", "FRIDAY NIGHT").unwrap();
        // Another show's name is refused in any capitals, and nothing's lost.
        assert!(rename(&dir, "FRIDAY NIGHT", "sunday").is_err());
        assert_eq!(list(&dir).len(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }
}
