//! Show profiles: complete setups (sources, scenes, audio, graphics,
//! streaming...) saved under a name, to switch between shows in one click.

use crate::config::Config;
use crate::util::{safe_file_name, LockExt};
use anyhow::{anyhow, bail, Context, Result};
use std::path::{Path, PathBuf};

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
    let taken = list(dir);
    (1..).map(|i| if i == 1 { base.to_string() } else { format!("{base} {i}") }).find(|n| !taken.iter().any(|t| t.trim().eq_ignore_ascii_case(n))).expect("a free name")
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

pub fn delete(dir: &Path, name: &str) -> Result<()> {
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
