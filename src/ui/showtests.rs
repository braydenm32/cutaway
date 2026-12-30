//! Saved shows, tried through the whole app with a folder of their own:
//! switching, importing, resetting, saving as, renaming, deleting, Undo and
//! Redo never write one show's settings into another's file, bring back one
//! that was deleted, or lose the open one's.

use super::*;
use crate::engine::guests;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::path::Path;

thread_local! {
    /// Apps made on this thread open no cameras (`App::start_engine`).
    pub static NO_CAMERAS: Cell<bool> = const { Cell::new(false) };
}

/// What a setup is marked with: numbers no other setup ever had, in a
/// setting, the scenes' names, a title and the length of the mix.
type Marks = BTreeSet<u64>;

fn marks(cfg: &Config) -> Marks {
    let words = cfg.scenes.iter().map(|s| &s.name).chain(cfg.graphics.iter().map(|g| &g.title)).chain([&cfg.output.take_prefix]);
    words.filter_map(|w| w.strip_prefix('v')?.parse().ok()).chain((cfg.transition.duration_ms >= 100_000).then_some(cfg.transition.duration_ms as u64)).collect()
}

/// One with no sources, so no scenes either.
fn bare(next: &mut u64) -> Config {
    Config { sources: Vec::new(), scenes: Vec::new(), ..marked(next) }
}

/// A setup marked with four numbers from `next` on.
fn marked(next: &mut u64) -> Config {
    let mut n = || {
        *next += 1;
        *next
    };
    let mut cfg = Config::default();
    cfg.sources = vec![crate::config::SourceConfig { name: "Cam".into(), device: "test:smpte".into(), ..Default::default() }];
    cfg.ui.check_updates = false;
    cfg.output.take_prefix = format!("v{}", n());
    cfg.scenes = vec![Scene { name: format!("v{}", n()), ..Default::default() }, Scene { name: "Same in all".into(), ..Default::default() }];
    cfg.graphics = vec![crate::config::Graphic { name: "Title".into(), title: format!("v{}", n()), ..Default::default() }];
    cfg.transition.duration_ms = n() as _;
    cfg
}

/// The app without its window or cameras, on a settings folder of its own.
struct Desk {
    app: App,
    ctx: egui::Context,
    dir: PathBuf,
}

impl Desk {
    /// With the saved shows `names`, each marked, and the first one open.
    fn new(name: &str, names: &[&str], next: &mut u64) -> Desk {
        NO_CAMERAS.set(true);
        let dir = std::env::temp_dir().join(format!("cutaway-shows-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (i, name) in names.iter().enumerate() {
            let mut cfg = marked(next);
            cfg.ui.profile = name.to_string();
            profiles::save(&dir.join("profiles"), name, &cfg).unwrap();
            if i == 0 {
                cfg.save(&dir.join("config.toml")).unwrap();
            }
        }
        let ctx = egui::Context::default();
        Desk { app: Self::open(&dir, &ctx), ctx, dir }
    }

    /// As `main` opens it.
    fn open(dir: &Path, ctx: &egui::Context) -> App {
        let config = dir.join("config.toml");
        let mut cfg = Config::load(&config).unwrap();
        crate::computer::Computer::start(&mut cfg, &config);
        App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), cfg, Some(config), None)
    }

    /// Between two frames: what a page saves as you go is applied, and the
    /// last step knows what it did.
    fn frame(&mut self) {
        for a in std::mem::take(&mut self.app.deferred_settings) {
            self.app.settings_action(a, &self.ctx);
        }
        if let Some(a) = self.app.settings.as_mut().and_then(|w| w.take_live()) {
            self.app.settings_action(a, &self.ctx);
        }
        self.app.history.settle(&self.app.cfg);
    }

    fn undo(&mut self) {
        self.app.undo(&self.ctx);
        self.app.history.settle(&self.app.cfg);
    }

    fn redo(&mut self) {
        self.app.redo(&self.ctx);
        self.app.history.settle(&self.app.cfg);
    }

    fn switch(&mut self, name: &str) {
        self.app.switch_show(name, &self.ctx);
        self.frame();
    }

    fn shows(&mut self, what: ShowsEdit) {
        self.app.edit_shows(what, &self.ctx);
        self.frame();
    }

    fn rename(&mut self, from: &str, to: &str) {
        self.shows(ShowsEdit::Rename(from.into(), to.into()));
    }

    fn delete(&mut self, name: &str) {
        self.shows(ShowsEdit::Delete(name.into()));
    }

    fn save_as(&mut self, name: &str) {
        self.shows(ShowsEdit::Save(name.into()));
    }

    /// Import settings from a file called `name`, as the page does.
    fn import(&mut self, name: &str, cfg: &Config) {
        let file = self.dir.join("from elsewhere.toml");
        cfg.save_without_secrets(&file).unwrap();
        let cfg = Config::load_import(&file).unwrap().0;
        std::fs::remove_file(file).unwrap();
        self.app.replace_settings(cfg, Some(name.into()), &self.ctx);
        self.frame();
    }

    fn reset(&mut self) {
        let mut fresh = Config::new_show();
        fresh.output.folder = self.app.cfg.output.folder.clone();
        self.app.replace_settings(fresh, None, &self.ctx);
        self.frame();
    }

    /// The Recording name changed on its page (an Undo step `label`).
    fn edit(&mut self, mark: u64, label: &str) {
        let base = self.app.live_settings();
        let mut cfg = base.clone();
        cfg.output.take_prefix = format!("v{mark}");
        self.app.settings_action(SettingsAction::Live { cfg, base: Box::new(base), label: label.into() }, &self.ctx);
    }

    /// The transition's length, on the desk (no step).
    fn fade(&mut self, mark: u64) {
        self.app.cfg.transition.duration_ms = mark as _;
        self.app.cfg_dirty = true;
    }

    /// As if three seconds went by since the last change.
    fn autosave(&mut self) {
        self.app.dirty_since = Some(Instant::now() - AUTOSAVE_AFTER);
        self.app.autosave();
    }

    fn open_name(&self) -> &str {
        &self.app.cfg.ui.profile
    }

    /// What's in use now.
    fn here(&self) -> Marks {
        marks(&self.app.live_settings())
    }

    /// The saved shows' files: the name in each, and its marks.
    fn disk(&self) -> Vec<(String, Marks)> {
        let files = std::fs::read_dir(self.dir.join("profiles")).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "toml"));
        let mut v: Vec<_> = files.map(|p| Config::load(&p).unwrap()).map(|c| (c.ui.profile.clone(), marks(&c))).collect();
        v.sort();
        v
    }

    /// The same once everything's written.
    fn saved(&mut self) -> Vec<(String, Marks)> {
        self.autosave();
        self.app.saver.wait();
        assert_eq!(self.app.saver.take_failure(), None);
        self.disk()
    }

    fn names(&mut self) -> Vec<String> {
        self.saved().into_iter().map(|(n, _)| n).collect()
    }

    /// The marks in the show `name`'s file.
    fn file(&mut self, name: &str) -> Marks {
        self.saved().into_iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("there's no {name}")).1
    }

    /// The name the settings file says is open.
    fn config_name(&self) -> String {
        Config::load(&self.dir.join("config.toml")).unwrap().ui.profile
    }

    fn said(&self, text: &str) -> bool {
        self.app.toasts.iter().any(|t| t.text.contains(text))
    }

    fn end(self) {
        let dir = self.dir.clone();
        self.app.saver.wait();
        drop(self);
        std::fs::remove_dir_all(dir).ok();
    }
}

/// The new version of a show is imported, the old one deleted, and the new
/// one given its name. ⌘Z (meant for the rename, which isn't a step) goes
/// back to the old one, but never into the new one's file.
#[test]
fn undo_never_writes_a_deleted_show_over_the_one_with_its_name_now() {
    let _turn = guests::test_turn();
    let mut next = 100_000;
    let mut d = Desk::new("renamed-over", &["Friday"], &mut next);
    let old = d.here();
    d.import("Friday new", &marked(&mut next));
    let new = d.here();
    assert!(old.is_disjoint(&new));
    d.delete("Friday");
    d.rename("Friday new", "Friday");
    d.undo();
    assert_eq!((d.here(), d.open_name()), (old.clone(), ""), "the old one's settings, not as a show");
    assert!(d.said("These settings are \"No show\""));
    assert_eq!(d.saved(), [("Friday".to_string(), new.clone())]);
    // Changed since, and forward again: still each its own.
    d.fade(1_000_000);
    assert_eq!(d.saved(), [("Friday".to_string(), new.clone())]);
    d.redo();
    assert_eq!((d.here(), d.open_name()), (new.clone(), "Friday"));
    assert_eq!(d.file("Friday"), new);
    d.end();
}

/// "Delete for good" is for good: neither Undo nor Redo writes it again.
#[test]
fn undo_and_redo_never_bring_a_deleted_show_back() {
    let _turn = guests::test_turn();
    let mut next = 100_000;
    let mut d = Desk::new("deleted", &["Friday", "Quiz"], &mut next);
    let friday = d.here();
    d.switch("Quiz");
    let quiz = d.here();
    d.delete("Friday");
    d.undo();
    assert_eq!((d.here(), d.open_name()), (friday.clone(), ""));
    assert_eq!(d.names(), ["Quiz"]);
    d.fade(1_000_000);
    assert_eq!(d.names(), ["Quiz"], "nor when something changes");
    // The other way round: gone after an Undo. (What was open meanwhile, not
    // a show and changed, is kept as one.)
    d.delete("Quiz");
    d.redo();
    assert_eq!((d.here(), d.open_name()), (quiz, ""));
    assert_eq!(d.names(), ["My setup"]);
    assert!(d.said("The setup you had is saved as the show \"My setup\""));
    d.end();
}

/// Renamed after a switch, Undo opens the show under the name it has now,
/// and the settings file says that name at once.
#[test]
fn undo_follows_a_show_that_was_renamed() {
    let _turn = guests::test_turn();
    let mut next = 100_000;
    let mut d = Desk::new("follows", &["Friday", "Quiz"], &mut next);
    let friday = d.here();
    d.switch("Quiz");
    d.rename("Friday", "Friday old");
    d.rename("Quiz", "Big quiz");
    assert_eq!(d.config_name(), "Big quiz", "a crash now wouldn't open \"Quiz\" again");
    d.undo();
    assert_eq!((d.here(), d.open_name()), (friday, "Friday old"));
    assert_eq!(d.names(), ["Big quiz", "Friday old"]);
    d.fade(1_000_000);
    assert!(d.file("Friday old").contains(&1_000_000), "it still gets the changes");
    d.redo();
    assert_eq!(d.open_name(), "Big quiz");
    d.delete("Big quiz");
    assert_eq!(d.config_name(), "", "nor the one that was deleted");
    assert_eq!(d.names(), ["Friday old"]);
    d.end();
}

/// Saved again in other capitals, it's the same show, and so it is to Undo.
#[test]
fn undo_follows_a_show_saved_in_other_capitals() {
    let _turn = guests::test_turn();
    let mut next = 100_000;
    let mut d = Desk::new("capitals", &["Friday", "Quiz"], &mut next);
    let friday = d.here();
    d.switch("Quiz");
    d.switch("Friday");
    d.save_as("FRIDAY");
    assert_eq!(d.names(), ["FRIDAY", "Quiz"]);
    d.undo();
    assert_eq!(d.open_name(), "Quiz", "that wasn't a step");
    d.undo();
    assert_eq!((d.here(), d.open_name()), (friday, "FRIDAY"));
    assert_eq!(d.names(), ["FRIDAY", "Quiz"]);
    d.end();
}

/// "Save as" opens another show: undone, each keeps its own levels.
#[test]
fn undoing_save_as_leaves_each_show_its_own() {
    let _turn = guests::test_turn();
    let mut next = 100_000;
    let mut d = Desk::new("save-as", &["Friday"], &mut next);
    // (Just before, on the desk: Friday has it too.)
    d.fade(1_000_000);
    let friday = d.here();
    d.save_as("Saturday");
    assert_eq!(d.file("Friday"), friday);
    // On the desk since, with no step of its own.
    d.fade(2_000_000);
    let saturday = d.here();
    d.undo();
    assert_eq!((d.here(), d.open_name()), (friday.clone(), "Friday"));
    assert_eq!(d.saved(), [("Friday".to_string(), friday.clone()), ("Saturday".to_string(), saturday.clone())]);
    d.redo();
    assert_eq!((d.here(), d.open_name()), (saturday.clone(), "Saturday"));
    // Not while YouTube is being asked: its answer belongs in this one.
    d.app.settings = Some(d.app.new_settings());
    d.app.google_jobs.borrow_mut().ask_nothing();
    d.save_as("Sunday");
    assert_eq!(d.open_name(), "Saturday");
    assert_eq!(d.saved(), [("Friday".to_string(), friday), ("Saturday".to_string(), saturday)]);
    d.end();
}

/// A setup saved as a show, undone and redone: no copies of it turn up.
#[test]
fn a_setup_thats_kept_already_isnt_saved_again() {
    let _turn = guests::test_turn();
    let mut next = 100_000;
    let mut d = Desk::new("no-strays", &["Friday"], &mut next);
    // Reset, and changed one's mind: nothing in that worth a show.
    d.reset();
    assert_eq!((d.here(), d.open_name()), (Marks::new(), ""));
    d.undo();
    assert_eq!(d.names(), ["Friday"]);
    d.delete("Friday");
    let setup = d.here();
    d.save_as("Saturday");
    d.undo();
    assert_eq!((d.here(), d.open_name()), (setup.clone(), ""));
    d.redo();
    assert_eq!((d.here(), d.open_name()), (setup, "Saturday"));
    assert_eq!(d.names(), ["Saturday"]);
    // Changed after a reset, though: that's kept.
    d.reset();
    d.fade(1_000_000);
    d.undo();
    assert_eq!(d.names(), ["My setup", "Saturday"]);
    assert_eq!(d.file("My setup"), [1_000_000].into());
    d.end();
}

/// A show without scenes of its own never gets the ones that were open, nor
/// does a reset.
#[test]
fn a_show_without_scenes_doesnt_get_anothers() {
    let _turn = guests::test_turn();
    let mut next = 100_000;
    let mut d = Desk::new("no-scenes", &["Friday"], &mut next);
    let empty = bare(&mut next);
    d.import("Empty", &empty);
    assert_eq!((d.here(), d.file("Empty")), (marks(&empty), marks(&empty)));
    d.switch("Friday");
    d.switch("Empty");
    assert_eq!((d.here(), d.app.scenes.len()), (marks(&empty), 0));
    d.end();
}

/// The same with the cameras running, reset and undone: the program goes
/// blank, then shows what it did, and the desk carries on.
#[test]
fn a_reset_with_cameras_running_can_be_undone() {
    let _turn = guests::test_turn();
    let _gpu = crate::engine::compositor::test_gpu_turn();
    let mut next = 100_000;
    let mut d = Desk::new("reset-running", &["Friday"], &mut next);
    // (The size and rate a reset has: nothing restarts.)
    d.app.cfg.program = Config::new_show().program;
    d.app.scenes[1].layers = vec![toml::from_str("source = 0\nx = 0.0\ny = 0.0\nw = 1.0\nh = 1.0").unwrap()];
    d.fade(1_000_000);
    d.saved();
    let friday = d.here();
    NO_CAMERAS.set(false);
    d.app.start_engine();
    let mut frame = eframe::Frame::_new_kittest();
    let t0 = Instant::now();
    while d.app.engine.is_none() && d.app.engine_error.is_none() {
        assert!(t0.elapsed() < Duration::from_secs(90), "the cameras never opened");
        eframe::App::logic(&mut d.app, &d.ctx, &mut frame);
        std::thread::sleep(Duration::from_millis(10));
    }
    if d.app.engine.is_none() {
        eprintln!("skipping: the engine can't start here");
        return d.end();
    }
    let same = d.app.scenes[1].clone();
    d.app.take_scene(&same, true);
    d.reset();
    assert!(d.app.engine.is_some() && d.app.scenes.is_empty() && d.here().is_empty());
    eframe::App::logic(&mut d.app, &d.ctx, &mut frame);
    assert!(d.app.engine.as_ref().unwrap().switcher.live().layers.is_empty(), "nothing of Friday's on air");
    d.undo();
    eframe::App::logic(&mut d.app, &d.ctx, &mut frame);
    assert_eq!((d.here(), d.open_name()), (friday, "Friday"));
    assert_eq!(d.app.engine.as_ref().unwrap().switcher.live().name, "Same in all");
    assert_eq!(d.names(), ["Friday"]);
    d.app.engine.take().unwrap().shutdown();
    d.end();
}

/// Saved over another show: the one that was there is gone, and going back
/// past that doesn't write it over what has its name now.
#[test]
fn undo_never_writes_a_replaced_show_over_the_one_that_replaced_it() {
    let _turn = guests::test_turn();
    let mut next = 100_000;
    let mut d = Desk::new("replaced", &["Friday", "Quiz"], &mut next);
    let friday = d.here();
    d.switch("Quiz");
    d.save_as("Friday");
    d.fade(1_000_000);
    let new = d.here();
    d.undo();
    assert_eq!(d.open_name(), "Quiz");
    d.undo();
    assert_eq!((d.here(), d.open_name()), (friday, ""));
    assert_eq!(d.file("Friday"), new);
    d.end();
}

/// A show's file was thrown away in the Finder, and an import has its name
/// now: the steps from before don't.
#[test]
fn undo_never_writes_over_a_new_show_with_an_old_ones_name() {
    let _turn = guests::test_turn();
    let mut next = 100_000;
    let mut d = Desk::new("thrown-away", &["Friday", "Quiz"], &mut next);
    let friday = d.here();
    d.switch("Quiz");
    std::fs::remove_file(d.dir.join("profiles/Friday.toml")).unwrap();
    d.import("Friday", &marked(&mut next));
    let new = d.here();
    assert_eq!(d.open_name(), "Friday");
    d.undo();
    assert_eq!(d.open_name(), "Quiz");
    d.undo();
    assert_eq!((d.here(), d.open_name()), (friday, ""));
    assert_eq!(d.file("Friday"), new);
    d.end();
}

/// The same for the name Cutaway gives a setup that isn't a show yet.
#[test]
fn undo_never_writes_over_a_new_my_setup_with_an_old_one() {
    let _turn = guests::test_turn();
    let mut next = 100_000;
    let mut d = Desk::new("my-setups", &["Friday", "Quiz"], &mut next);
    let friday = d.here();
    d.delete("Friday");
    d.switch("Quiz");
    let file = profiles::files(&d.dir.join("profiles")).into_iter().find(|p| Config::load(p).unwrap().ui.profile == "My setup");
    std::fs::remove_file(file.unwrap()).unwrap();
    d.reset();
    d.fade(1_000_000);
    d.switch("Quiz");
    assert_eq!(d.names(), ["My setup", "Quiz"]);
    (0..3).for_each(|_| d.undo());
    assert_eq!((d.here(), d.open_name()), (friday, ""));
    assert_eq!(d.file("My setup"), [1_000_000].into());
    d.end();
}

/// The open show is deleted, then ⌘Z: its settings would only be in Redo,
/// which the next change empties. They're kept as "My setup", as switching
/// keeps them.
#[test]
fn undo_keeps_a_setup_that_isnt_a_show() {
    let _turn = guests::test_turn();
    let mut next = 100_000;
    let mut d = Desk::new("kept", &["Friday", "Quiz"], &mut next);
    d.switch("Quiz");
    let quiz = d.here();
    d.delete("Quiz");
    d.undo();
    assert_eq!(d.open_name(), "Friday");
    assert_eq!(d.names(), ["Friday", "My setup"]);
    assert_eq!(d.file("My setup"), quiz);
    // Redone, it's that show, not another copy.
    d.redo();
    assert_eq!((d.here(), d.open_name()), (quiz, "My setup"));
    d.undo();
    assert_eq!(d.names(), ["Friday", "My setup"]);
    d.end();
}

/// Changes waiting for Apply are never dropped by an Undo that opens another
/// show; one in a box that saves as you go is itself the latest step.
#[test]
fn undoing_a_switch_never_drops_whats_waiting_on_a_page() {
    let _turn = guests::test_turn();
    let mut next = 100_000;
    let mut d = Desk::new("waiting", &["Friday", "Quiz"], &mut next);
    d.switch("Quiz");
    let quiz = d.here();
    let mut win = d.app.new_settings();
    let camera = crate::config::SourceConfig { name: "Couch".into(), device: "test:smpte".into(), ..Default::default() };
    win.edit_draft(|c| c.sources.push(camera.clone()));
    assert!(win.waiting_for_apply().is_some());
    d.app.settings = Some(win);
    d.app.undo(&d.ctx);
    assert_eq!((d.here(), d.open_name()), (quiz.clone(), "Quiz"));
    assert!(d.said("still waiting for Apply"));
    assert!(d.app.settings.as_ref().unwrap().draft_config().sources.iter().any(|s| s.name == "Couch"), "they're still there");
    // In a box: undone by itself, and Redo has it.
    let mut win = d.app.new_settings();
    win.edit_draft(|c| c.output.take_prefix = "v1000000".into());
    assert!(win.waiting_for_apply().is_none());
    d.app.settings = Some(win);
    d.undo();
    assert_eq!((d.here(), d.open_name()), (quiz.clone(), "Quiz"));
    d.redo();
    assert!(d.here().contains(&1_000_000));
    // The same when you had just left the page: it's for this show.
    d.undo();
    let mut win = d.app.new_settings();
    win.edit_draft(|c| c.output.take_prefix = "v2000000".into());
    d.app.settings = Some(win);
    d.app.flush_live();
    d.app.settings = None;
    d.undo();
    assert_eq!((d.here(), d.open_name()), (quiz, "Quiz"));
    // Then the switch.
    d.undo();
    assert_eq!(d.open_name(), "Friday");
    assert!(!d.file("Friday").contains(&2_000_000));
    d.end();
}

// ---- any order at all ------------------------------------------------------------

/// Numbers that look random, the same ones for the same seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n
    }

    fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.roll(of.len())]
    }
}

/// One show (or setup that isn't one), whatever its name is by now.
#[derive(Debug)]
struct Known {
    /// "" while it isn't a show, or isn't any more.
    name: String,
    /// Every mark it ever had.
    had: Marks,
    /// What it had when another took its place: its file stays at that.
    left: Marks,
    /// Its file has been there.
    written: bool,
}

/// What was done so far, said if something's wrong after all.
struct Told(u64, Vec<String>);

impl Drop for Told {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("seed {}, after step {}:\n{}", self.0, self.1.len(), self.1[self.1.len().saturating_sub(25)..].join("\n"));
        }
    }
}

/// What should be on disk, kept beside the app while it's used in any order.
struct Truth {
    all: Vec<Known>,
    open: usize,
}

impl Truth {
    fn called(&self, name: &str) -> Option<usize> {
        self.all.iter().position(|k| !k.name.is_empty() && k.name.eq_ignore_ascii_case(name.trim()))
    }

    fn add(&mut self, name: &str, had: Marks) -> usize {
        self.all.push(Known { name: name.into(), left: had.clone(), had, written: false });
        self.all.len() - 1
    }

    /// Another setup is open now: a show, or (`name` "") one that isn't,
    /// which must be what one setup had, never a mix of two.
    fn opened(&mut self, name: &str, here: &Marks) {
        self.open = if name.is_empty() {
            let whose: Vec<usize> = (0..self.all.len()).filter(|&i| here.is_subset(&self.all[i].had)).collect();
            assert!(!whose.is_empty() || here.is_empty(), "a mix of shows is open: {here:?}");
            let had = whose.iter().flat_map(|&i| self.all[i].had.iter().copied()).collect();
            self.add("", if here.is_empty() { Marks::new() } else { had })
        } else {
            self.called(name).unwrap_or_else(|| panic!("\"{name}\" is open, and there's no such show"))
        };
    }
}

/// `steps` things done in any order to three shows. After each: every file
/// has only its own show's marks (and, unless it's the open one, exactly
/// those it was left with), no deleted show has a file, the open show's name
/// and settings go together, and nothing waits to be written for another.
fn anything_in_any_order(seed: u64, steps: usize) {
    const NAMES: &[&str] = &["Friday", "friday", "Quiz", "Sunday", "My setup", "Friday 2", "Late/Show", "Late_Show"];
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut next = 100_000;
    let mut d = Desk::new(&format!("any-{seed}"), &["Friday", "Quiz", "Sunday"], &mut next);
    let mut truth = Truth { all: Vec::new(), open: 0 };
    for (name, had) in d.disk() {
        let i = truth.add(&name, had);
        truth.all[i].written = true;
    }
    let mut told = Told(seed, Vec::new());
    let shows_dir = d.dir.join("profiles");
    for _ in 0..steps {
        let shows: Vec<String> = truth.all.iter().filter(|k| !k.name.is_empty()).map(|k| k.name.clone()).collect();
        let any_name = dice.pick(NAMES).to_string();
        let (before, was) = (d.here(), truth.open);
        let was_name = truth.all[was].name.clone();
        // The name a setup that isn't a show is kept under, when it is.
        // (What's waiting to be written stays so, for a crash to lose.)
        let kept_as = profiles::free_name(&shows_dir, profiles::UNNAMED);
        next += 1;
        let mark = next;
        let (mut may_go, mut crashed) = (false, false);
        let what = dice.roll(100);
        told.1.push(format!("(next: {what}, {any_name}, {mark}, \"{was_name}\" open)"));
        let done = match what {
            0..8 => {
                let to = dice.pick(&NAMES[..]).to_string();
                let to = shows.iter().find(|s| **s == to && **s != was_name).or_else(|| shows.iter().find(|s| **s != was_name)).cloned();
                if let Some(to) = &to {
                    d.switch(to);
                    assert_eq!(d.open_name(), to);
                    assert_eq!(d.here(), truth.all[truth.called(to).unwrap()].left, "as it was left");
                }
                format!("switch to {to:?}")
            }
            8..14 if shows.len() < 9 => {
                let cfg = if dice.roll(4) == 0 { bare(&mut next) } else { marked(&mut next) };
                let had = marks(&cfg);
                d.import(&any_name, &cfg);
                let got = d.open_name().to_string();
                assert!(!shows.iter().any(|s| s.eq_ignore_ascii_case(&got)), "a new name");
                assert_eq!(d.here(), had);
                truth.add(&got, had);
                format!("import {any_name} as {got}")
            }
            14..17 => {
                // (It says that a setup that isn't a show isn't kept.)
                may_go = true;
                d.reset();
                assert_eq!((d.open_name(), d.here()), ("", Marks::new()));
                "reset".into()
            }
            17..23 => {
                d.save_as(&any_name);
                assert_eq!(d.open_name(), any_name);
                if any_name.eq_ignore_ascii_case(&was_name) {
                    truth.all[was].name = any_name.clone();
                } else {
                    if let Some(i) = truth.called(&any_name) {
                        truth.all[i].name.clear();
                    }
                    truth.add(&any_name, before.clone());
                }
                format!("save as {any_name}")
            }
            23..30 if !shows.is_empty() => {
                let from = dice.pick(&shows).clone();
                let i = truth.called(&from).unwrap();
                let taken = truth.called(&any_name).is_some_and(|j| j != i);
                d.rename(&from, &any_name);
                if !taken {
                    truth.all[i].name = any_name.clone();
                }
                assert_eq!(d.open_name(), truth.all[was].name);
                format!("rename {from} to {any_name}")
            }
            30..37 if !shows.is_empty() => {
                let gone = dice.pick(&shows).clone();
                let i = truth.called(&gone).unwrap();
                d.delete(&gone);
                truth.all[i].name.clear();
                assert_eq!(d.open_name(), truth.all[was].name);
                format!("delete {gone}")
            }
            37..65 => {
                let redo = what >= 53;
                let to = d.app.history.next(redo).cloned();
                // Sometimes with something still in a box on a page.
                let typed = dice.roll(4) == 0;
                if typed {
                    let mut win = d.app.new_settings();
                    win.edit_draft(|c| c.output.take_prefix = format!("v{mark}"));
                    truth.all[was].had.insert(mark);
                    d.app.settings = Some(win);
                }
                if redo { d.redo() } else { d.undo() }
                if let Some(to) = to.as_ref().filter(|t| t.kind == undo::Kind::Show) {
                    let s = to.show_onto(&d.app.cfg);
                    if typed {
                        assert_eq!(d.open_name(), was_name, "only what was typed is undone, or ends Redo");
                    } else {
                        assert_eq!((d.open_name(), d.here()), (s.ui.profile.as_str(), marks(&s)), "as it was");
                    }
                }
                let to = to.map(|t| (t.label, t.kind, t.cfg.ui.profile));
                format!("{} {to:?}{}", if redo { "redo" } else { "undo" }, if typed { format!(" with {mark} in a box") } else { String::new() })
            }
            65..73 => {
                truth.all[was].had.insert(mark);
                let label = *dice.pick(&["Name", "Recording name"]);
                d.edit(mark, label);
                // (Sometimes the next thing comes in the same frame.)
                if dice.roll(5) > 0 {
                    d.frame();
                }
                format!("{label}: {mark}")
            }
            73..79 => {
                truth.all[was].had.insert(mark);
                d.app.remember(undo::Kind::Scenes, "Rename scene");
                if d.app.scenes.is_empty() {
                    d.app.scenes.push(Scene::default());
                }
                d.app.scenes[0].name = format!("v{mark}");
                d.app.scenes_dirty = true;
                format!("scene {mark}")
            }
            79..82 => {
                if let Some(g) = d.app.cfg.graphics.first_mut() {
                    let was_cfg = g.title.clone();
                    truth.all[was].had.insert(mark);
                    d.app.remember(undo::Kind::Titles, "Title");
                    d.app.cfg.graphics[0].title = format!("v{mark}");
                    d.app.cfg_dirty = true;
                    format!("title {was_cfg} to v{mark}")
                } else {
                    "no title".into()
                }
            }
            82..89 => {
                truth.all[was].had.insert(mark);
                d.fade(mark);
                format!("fade {mark}")
            }
            89..95 => {
                d.autosave();
                "autosave".into()
            }
            95..98 => {
                // Quit, and opened again.
                d.frame();
                if d.app.cfg_dirty || d.app.scenes_dirty {
                    d.app.save_config();
                }
                d.app.saver.finish();
                let here = d.here();
                d.app = Desk::open(&d.dir, &d.ctx);
                assert_eq!((d.open_name(), d.here()), (truth.all[was].name.as_str(), here));
                "quit and reopen".into()
            }
            _ => {
                // A crash: the settings file has what was written last.
                (may_go, crashed) = (true, true);
                if dice.roll(2) == 0 {
                    d.autosave();
                }
                d.app.saver.lose();
                d.app = Desk::open(&d.dir, &d.ctx);
                // (Imported a moment before, never on disk.)
                let there = profiles::list(&shows_dir);
                for k in truth.all.iter_mut().filter(|k| !k.name.is_empty() && !k.written && !there.contains(&k.name)) {
                    k.name.clear();
                }
                "crash and reopen".into()
            }
        };
        *told.1.last_mut().unwrap() = done;
        let (open, here) = (d.open_name().to_string(), d.here());
        // A setup that wasn't a show may be one now, under the name that was free.
        let there = d.disk();
        if was_name.is_empty() && truth.all[was].name.is_empty() && truth.called(&kept_as).is_none() && there.iter().any(|(n, _)| *n == kept_as) {
            truth.all[was].name = kept_as.clone();
        }
        if truth.all[was].name != open || truth.called(&open).is_some_and(|i| i != was) || (open.is_empty() && !here.is_subset(&truth.all[was].had)) || (14..17).contains(&what) || crashed {
            truth.all[was].left = before.clone();
            truth.opened(&open, &here);
            if crashed {
                // (What was on its way to a file never got there.)
                for (name, has) in &there {
                    if let Some(i) = truth.called(name) {
                        truth.all[i].left = has.clone();
                    }
                }
            }
            // Whatever was open is in its file, or there's nothing lost.
            let kept = !truth.all[was].name.is_empty() || before.is_empty() || before == here || may_go;
            assert!(kept, "what was open is only in Undo or Redo: {before:?}");
        }
        assert!(here.is_subset(&truth.all[truth.open].had), "\"{open}\" has another's settings: {here:?}");
        // The files.
        for (i, (name, has)) in there.iter().enumerate() {
            assert!(!there[..i].iter().any(|(n, _)| n.eq_ignore_ascii_case(name)), "two files for \"{name}\"");
            let whose = truth.called(name).unwrap_or_else(|| panic!("\"{name}\" was deleted, and has a file"));
            truth.all[whose].written = true;
            let k = &truth.all[whose];
            assert!(has.is_subset(&k.had), "\"{name}\"'s file has another's settings: {has:?}");
            assert!(whose == truth.open || *has == k.left, "\"{name}\"'s file changed while another was open: {has:?}, left with {:?}", k.left);
        }
        for k in truth.all.iter().filter(|k| k.written && !k.name.is_empty()) {
            assert!(there.iter().any(|(n, _)| *n == k.name), "\"{}\" has no file", k.name);
        }
        // What's still to be written is the open show's.
        let mine = &truth.all[truth.open];
        for job in d.app.saver.queued() {
            assert!(job.ui.profile == open && marks(&job).is_subset(&mine.had), "waiting to be written: \"{}\" with {:?}", job.ui.profile, marks(&job));
        }
        // Every step that opens a show goes by the name that show has now.
        for s in d.app.history.steps().filter(|s| s.kind == undo::Kind::Show && !s.cfg.ui.profile.is_empty()) {
            let whose = truth.called(&s.cfg.ui.profile).unwrap_or_else(|| panic!("a step goes by \"{}\", which isn't there", s.cfg.ui.profile));
            let has = marks(&Config { scenes: s.scenes.clone(), ..s.cfg.clone() });
            assert!(has.is_subset(&truth.all[whose].had), "the step \"{}\" has another show's settings for \"{}\"", s.label, s.cfg.ui.profile);
        }
        // The settings file: the open show, once it's written.
        if !d.app.saver.busy() {
            let config = Config::load(&d.dir.join("config.toml")).unwrap();
            assert_eq!(config.ui.profile, open);
            assert!(marks(&config).is_subset(&mine.had));
        }
        assert_eq!(d.app.saver.take_failure(), None);
        d.app.settings = None;
    }
    d.end();
}

#[test]
fn shows_stay_apart_whatever_the_order() {
    let _turn = guests::test_turn();
    for seed in 1..=3 {
        anything_in_any_order(seed, 150);
    }
}

/// The long one: `cargo test --release -- --ignored shows_stay_apart_for_long`
/// (SEEDS=20 STEPS=4000 to say how long).
#[test]
#[ignore = "takes minutes"]
fn shows_stay_apart_for_long() {
    let _turn = guests::test_turn();
    let number = |name: &str, usual| std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(usual);
    for seed in 101..101 + number("SEEDS", 8) as u64 {
        let t = Instant::now();
        anything_in_any_order(seed, number("STEPS", 4000));
        eprintln!("seed {seed}: fine ({:.0} s)", t.elapsed().as_secs_f32());
    }
}
