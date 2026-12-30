//! Choosing a file without freezing the window. The dialog runs on its own
//! thread; the page notices the answer on a later frame (`take`). While one
//! is open, the phone, Stream Deck and the rest keep working.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum What {
    File,
    Files,
    Folder,
    /// Where to save a file.
    Save,
}

/// What a key starts with when its answer is for the desk, not for a
/// Settings page: opening Settings doesn't drop it.
pub const DESK: &str = "desk-";

#[derive(Default)]
struct State {
    /// Bumped when Settings is opened anew, goes to another page or shows
    /// another show: an answer that arrives for an older one is dropped.
    generation: u64,
    open: HashSet<String>,
    done: HashMap<String, Vec<PathBuf>>,
}

fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// Settings was opened afresh, or shows another page or another show: forget
/// any answers still waiting.
pub fn reset() {
    if let Ok(mut s) = state().lock() {
        s.generation += 1;
        s.open.retain(|k| k.starts_with(DESK));
        s.done.retain(|k, _| k.starts_with(DESK));
    }
}

/// Open the dialog for `key` (ignored while that one is already open).
/// `filter`: its name and file extensions.
pub fn start(ctx: &eframe::egui::Context, key: &str, what: What, filter: Option<(&str, &[&str])>) {
    open(ctx, key, what, filter, None, None);
}

/// `start` for a folder, opening at the one there is now.
pub fn start_folder(ctx: &eframe::egui::Context, key: &str, now: &Path) {
    open(ctx, key, What::Folder, None, Some(now.to_path_buf()), None);
}

/// `start` for a file to save, called `name` unless another's typed.
pub fn start_save(ctx: &eframe::egui::Context, key: &str, filter: (&str, &[&str]), name: String) {
    open(ctx, key, What::Save, Some(filter), None, Some(name));
}

fn open(ctx: &eframe::egui::Context, key: &str, what: What, filter: Option<(&str, &[&str])>, folder: Option<PathBuf>, name: Option<String>) {
    let generation = {
        let Ok(mut s) = state().lock() else { return };
        if !s.open.insert(key.to_string()) {
            return;
        }
        s.generation
    };
    let (key, ctx) = (key.to_string(), ctx.clone());
    let filter = filter.map(|(n, e)| (n.to_string(), e.iter().map(|x| x.to_string()).collect::<Vec<_>>()));
    let spawned = std::thread::Builder::new().name("file-dialog".into()).spawn({
        let key = key.clone();
        let ctx = ctx.clone();
        move || {
            let mut d = rfd::AsyncFileDialog::new();
            if let Some((name, ext)) = &filter {
                d = d.add_filter(name, ext);
            }
            if let Some(folder) = &folder {
                d = d.set_directory(folder);
            }
            if let Some(name) = &name {
                d = d.set_file_name(name);
            }
            let picked: Vec<PathBuf> = pollster::block_on(async {
                match what {
                    What::File => d.pick_file().await.map(|f| vec![f.path().to_path_buf()]),
                    What::Files => d.pick_files().await.map(|v| v.into_iter().map(|f| f.path().to_path_buf()).collect()),
                    What::Folder => d.pick_folder().await.map(|f| vec![f.path().to_path_buf()]),
                    What::Save => d.save_file().await.map(|f| vec![f.path().to_path_buf()]),
                }
                .unwrap_or_default()
            });
            answered(generation, key, picked);
            ctx.request_repaint();
        }
    });
    if spawned.is_err() {
        if let Ok(mut s) = state().lock() {
            s.open.remove(&key);
        }
    }
}

/// The window opened at `generation` for `key` closed with `picked` (nothing
/// if it was cancelled).
fn answered(generation: u64, key: String, picked: Vec<PathBuf>) {
    let Ok(mut s) = state().lock() else { return };
    if s.generation == generation || key.starts_with(DESK) {
        s.open.remove(&key);
        if !picked.is_empty() {
            s.done.insert(key, picked);
        }
    }
}

/// The files chosen for `key` since the last look, once.
pub fn take(key: &str) -> Option<Vec<PathBuf>> {
    state().lock().ok()?.done.remove(key)
}

/// `take`, for a dialog that picks one file or folder.
pub fn take_one(key: &str) -> Option<PathBuf> {
    take(key).and_then(|v| v.into_iter().next())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No button opens a file window that stops the desk while it's up
    /// (settings audit I16): they all go through here.
    #[test]
    fn no_file_window_freezes_the_desk() {
        fn look(dir: &Path, found: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    look(&p, found);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let blocking = concat!("rfd::", "FileDialog");
                    if std::fs::read_to_string(&p).unwrap().contains(blocking) {
                        found.push(p.display().to_string());
                    }
                }
            }
        }
        let mut found = Vec::new();
        look(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut found);
        assert!(found.is_empty(), "{found:?}");
    }

    /// A file chosen in a window that was opened for another show, or on
    /// another page, goes nowhere (review keys 6). The desk's own still count.
    #[test]
    fn a_file_chosen_for_another_show_or_page_is_dropped() {
        use crate::config::Config;
        use crate::settings::{Section, SettingsUi};
        let file = || vec![PathBuf::from("/a")];
        let opened = || state().lock().unwrap().generation;
        let mut win = SettingsUi::new(Config::default()).open_at(Section::Recording);
        let at = opened();
        win.replaced(&Config::default());
        answered(at, "page-of-another-show".into(), file());
        assert_eq!(take_one("page-of-another-show"), None);
        let at = opened();
        win.go_to(Section::Streaming);
        answered(at, "page-elsewhere".into(), file());
        answered(at, "desk-report-test".into(), file());
        assert_eq!((take_one("page-elsewhere"), take_one("desk-report-test")), (None, Some(PathBuf::from("/a"))));
    }

    /// Settings opened afresh drops its own answers, not the desk's.
    #[test]
    fn opening_settings_keeps_the_desks_answers() {
        for k in ["page-test", "desk-test"] {
            state().lock().unwrap().done.insert(k.into(), vec![PathBuf::from("/a")]);
        }
        reset();
        assert_eq!((take_one("page-test"), take_one("desk-test")), (None, Some(PathBuf::from("/a"))));
    }
}
