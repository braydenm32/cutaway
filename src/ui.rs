//! Director's desk: program (and preview) monitors, multiview, scene bank,
//! graphics, audio strips with loudness, and everything around them:
//! markers, health, the pre-show check, a second-screen output, show
//! profiles, and commands from the phone remote and MIDI controllers.

use crate::util::LockExt;
use crate::config::{Config, DisplayOutput, TransitionMode};
use crate::control::state::{self as show, ShowState};
use crate::control::shortcuts::{self, Binding, Builtin, KeyCombo, Keymap};
use crate::control::{self, midi, osc, profiles, remote, Action, MediaCmd, Request, Toggle};
use crate::engine::player::PlayerCmd;
use crate::engine::precheck::{self, CheckItem, Level};
use crate::engine::streamer::{self, DestState};
use crate::engine::{Engine, FrameSlot, LogLevel, RecState, Waker};
use crate::scene::{Layer, Scene};
use crate::settings::{Section, SettingsAction, SettingsContext, SettingsUi, ShowsEdit};
use crossbeam_channel::{unbounded, Receiver, Sender};
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Key, Rect, RichText, Sense, Stroke, StrokeKind};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod panels;
mod column;
mod deskkeys;
mod frames;
mod guide;
mod people;
mod production;
mod leaving;
mod starting;
#[cfg(test)]
mod showtests;
#[cfg(test)]
mod keytests;
mod undo;
mod takes;
mod uploads;
mod waiting;
/// The redesign's map of every route and where it lives (data only for now).
mod nav;
mod routes;
mod shell;
mod hold;
mod search;
pub(crate) mod fonts;

pub mod theme;
use theme::*;

/// The right-hand column's usual width.
const COLUMN_WIDTH: f32 = 400.0;
/// Why something can't be done while the cameras and sound are stopped:
/// true while they start, and when they couldn't (the Show screen has the reason).
pub(crate) const NOT_RUNNING: &str = "the cameras and sound aren't running (the Show screen says why)";
/// How long the REC button is held to stop the take.
const REC_HOLD_SECS: f32 = 1.0;
/// A scene button's size (at most, and with its picture).
const BANK_BUTTON: egui::Vec2 = vec2(132.0, 84.0);
/// Scene buttons with a picture get no narrower than this.
const BANK_THUMB_MIN: f32 = 100.0;
/// Up to this many scenes always fit in the bank; past it, it may scroll
/// sideways (with "+n ›") rather than shrink the buttons further.
const BANK_FIT: usize = 12;

/// How the scene bank lays its buttons out.
#[derive(Debug, Clone, Copy, PartialEq)]
struct BankLayout {
    rows: usize,
    button: egui::Vec2,
    /// A live picture on each (else just the key and the name).
    thumbs: bool,
}

/// `n` scene buttons in `width` by `height`: one row with pictures while
/// they fit; a tall window's second row (`tall`); else two rows of
/// key-and-name buttons, so up to BANK_FIT scenes are all in view.
fn bank_layout(n: usize, width: f32, height: f32, gap: f32, gap_y: f32, tall: bool) -> BankLayout {
    let across = |per_row: usize| (width + gap) / per_row.max(1) as f32 - gap;
    let one = across(n).min(BANK_BUTTON.x);
    if one >= BANK_THUMB_MIN && n <= BANK_FIT {
        return BankLayout { rows: 1, button: vec2(one.floor(), BANK_BUTTON.y), thumbs: true };
    }
    let half = n.div_ceil(2);
    if tall {
        // (The bank has grown to fit two rows of them: see `fn ui`.)
        let w = if n <= BANK_FIT { across(half).clamp(BANK_THUMB_MIN, BANK_BUTTON.x) } else { BANK_BUTTON.x };
        return BankLayout { rows: 2, button: vec2(w.floor(), BANK_BUTTON.y), thumbs: true };
    }
    let h = ((height - gap_y) / 2.0).floor().clamp(28.0, 44.0);
    // (A long bank keeps its names readable, and scrolls.)
    let w = across(half).clamp(if n <= BANK_FIT { 64.0 } else { 120.0 }, 220.0);
    BankLayout { rows: 2, button: vec2(w.floor(), h), thumbs: false }
}

/// What a tile's ⋯ offers for close-ups: splitting the camera, or (when it
/// has close-ups already, which a new split replaces) saying so, in the
/// words Sources › Close-ups & PTZ uses.
fn split_label(has: usize, k: usize) -> String {
    if has > 0 { format!("Replace the close-ups with {k}…") } else { format!("Split into {k} close-ups…") }
}

/// The chip on a tile whose close-up follows people, as long as fits in
/// `room`: the full line, else its first words, else nothing (a small tile
/// keeps its picture clear rather than a chip that runs off it).
fn following_chip(problem: bool, people: u64, lost: bool, ask: bool, shot: &str, follow: &str, room: f32, width: impl Fn(&str) -> f32) -> Option<String> {
    let (full, short) = if problem {
        ("NOT FOLLOWING · whole picture".to_string(), "NOT FOLLOWING")
    } else if people == 0 {
        ("FOLLOWING · looking for people".to_string(), "FOLLOWING")
    } else if lost && ask {
        // (Somebody's there, and only the operator knows who.)
        ("FOLLOWING · not sure who: choose again".to_string(), "NOT SURE WHO")
    } else if lost {
        // (Others are there, but not who it's of.)
        ("FOLLOWING · looking for them".to_string(), "FOLLOWING")
    } else {
        (format!("FOLLOWING · {shot} · {follow}"), "FOLLOWING")
    };
    if width(&full) <= room {
        Some(full)
    } else if width(short) <= room {
        Some(short.to_string())
    } else {
        None
    }
}

/// A tile's close-up words: "AUTO" is left to auto switching, a split of a
/// camera that has close-ups says it replaces them, and the chip gets
/// shorter, then goes, rather than run off a small tile.
#[cfg(test)]
#[test]
fn tile_close_up_words() {
    assert_eq!(split_label(0, 2), "Split into 2 close-ups…");
    assert_eq!(split_label(2, 3), "Replace the close-ups with 3…");
    // (A width of 6 px a letter.)
    let w = |t: &str| t.chars().count() as f32 * 6.0;
    assert_eq!(following_chip(false, 1, false, false, "Close-up", "Person on the left", 400.0, w).as_deref(), Some("FOLLOWING · Close-up · Person on the left"));
    assert_eq!(following_chip(false, 1, true, false, "Close-up", "Person on the left", 400.0, w).as_deref(), Some("FOLLOWING · looking for them"));
    assert_eq!(following_chip(false, 2, true, true, "Close-up", "Person on the left", 400.0, w).as_deref(), Some("FOLLOWING · not sure who: choose again"));
    assert_eq!(following_chip(false, 2, true, true, "Close-up", "Person on the left", 160.0, w).as_deref(), Some("NOT SURE WHO"));
    assert_eq!(following_chip(false, 0, false, false, "Close-up", "Everyone", 400.0, w).as_deref(), Some("FOLLOWING · looking for people"));
    assert_eq!(following_chip(true, 0, false, false, "Close-up", "Everyone", 400.0, w).as_deref(), Some("NOT FOLLOWING · whole picture"));
    assert_eq!(following_chip(false, 1, false, false, "Close-up", "Person on the left", 120.0, w).as_deref(), Some("FOLLOWING"));
    assert_eq!(following_chip(true, 0, false, false, "Close-up", "Everyone", 60.0, w).as_deref(), Some("FOLLOWING").filter(|_| false));
    for (problem, people) in [(false, 0), (false, 2), (true, 0)] {
        assert!(!following_chip(problem, people, false, false, "Wide", "Everyone", 400.0, w).unwrap().contains("AUTO"));
    }
}

/// What a multiview tile's ⋯ (or right-click) menu picked.
enum TilePick {
    Framing(crate::config::FramingConfig),
    /// Who it follows already, chosen again: look afresh for who that is.
    FollowAgain,
    Player(PlayerCmd),
    /// Split into this many close-ups.
    Split(usize),
}

/// A multiview tile's ⋯ menu, the same as its right-click one: who a
/// close-up that follows people follows and how tight, a media player's
/// playlist, or splitting a camera into close-ups (`split`: how many it
/// has already, which new ones replace, as Sources says too).
fn tile_menu(ui: &mut egui::Ui, framing: Option<&crate::config::FramingConfig>, player: Option<&crate::engine::player::PlayerState>, split: Option<usize>) -> Option<TilePick> {
    let mut pick = None;
    if let Some(cfg) = framing {
        ui.label(RichText::new("Follow").strong());
        for v in crate::config::FramingFollow::ALL {
            if ui.selectable_label(cfg.follow == v, v.label()).clicked() {
                pick = Some(if cfg.follow == v { TilePick::FollowAgain } else { TilePick::Framing(crate::config::FramingConfig { follow: v, ..cfg.clone() }) });
                ui.close();
            }
        }
        ui.separator();
        ui.label(RichText::new("Shot").strong());
        for v in crate::config::FramingShot::ALL {
            if ui.selectable_label(cfg.shot == v, v.label()).clicked() {
                pick = Some(TilePick::Framing(crate::config::FramingConfig { shot: v, ..cfg.clone() }));
                ui.close();
            }
        }
    }
    if let Some(st) = player {
        ui.label(RichText::new("Playlist").strong());
        for (k, item) in st.items.iter().enumerate() {
            if ui.selectable_label(k == st.index, item).clicked() {
                pick = Some(TilePick::Player(PlayerCmd::Select(k)));
                ui.close();
            }
        }
        ui.separator();
        if ui.button("Previous").clicked() {
            pick = Some(TilePick::Player(PlayerCmd::Previous));
            ui.close();
        }
    }
    if let Some(has) = split {
        ui.label(RichText::new("Close-ups of the people in it").strong());
        if has > 0 {
            ui.label(RichText::new(format!("It has {has} close-ups already: these replace them.")).color(TEXT_DIM()).size(TEXT_BODY));
        }
        for k in [2, 3] {
            if ui.button(split_label(has, k)).clicked() {
                pick = Some(TilePick::Split(k));
                ui.close();
            }
        }
    }
    pick
}

/// Cutaway's icon for its windows and, while it runs, the Dock or taskbar
/// (drawn by assets/logo/make_logo.py). Without it they'd show egui's.
fn app_icon() -> Arc<egui::IconData> {
    #[cfg(target_os = "macos")]
    let png: &[u8] = include_bytes!("../assets/logo/window-mac.png");
    #[cfg(not(target_os = "macos"))]
    let png: &[u8] = include_bytes!("../assets/logo/window-square.png");
    Arc::new(eframe::icon_data::from_png_bytes(png).unwrap_or_default())
}

/// The logo's letters (assets/logo/mark.png), for the top bar and the
/// About and update windows.
fn logo_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let image = match image::load_from_memory(include_bytes!("../assets/logo/mark.png")) {
        Ok(i) => {
            let mut i = i.into_rgba8();
            if !theme::palette().dark {
                // The white letters go dark on a light look; the red stroke stays.
                for px in i.pixels_mut() {
                    let [r, g, b, a] = px.0;
                    if r.abs_diff(g) < 40 && r.abs_diff(b) < 40 {
                        px.0 = [255 - r.max(200), 255 - g.max(200), 255 - b.max(190), a];
                    }
                }
            }
            egui::ColorImage::from_rgba_unmultiplied([i.width() as usize, i.height() as usize], i.as_raw())
        }
        Err(_) => egui::ColorImage::filled([1, 1], Color32::TRANSPARENT),
    };
    ctx.load_texture("cutaway-logo", image, egui::TextureOptions::LINEAR)
}

const MIN_WINDOW: [f32; 2] = [1000.0, 640.0];

/// The least room the Show screen has to have, in points: Edit layout with its
/// tools and both monitors is what needs the most.
const LEAST_ROOM: [f32; 2] = [640.0, 400.0];

/// The biggest interface size a window has room for (`window` is its size at
/// 100%). Bigger than that and the desk would draw over itself, so it's drawn
/// at this until the window is bigger. Never under 100%.
pub(crate) fn most_zoom(window: egui::Vec2) -> f32 {
    (window.x / LEAST_ROOM[0]).min(window.y / LEAST_ROOM[1]).max(1.0)
}

/// The interface size that's drawn: the one asked for, or less while the
/// window is too small for it.
#[derive(Default)]
struct Zoom {
    /// Asked for: the setting, or Ctrl+Plus and Ctrl+Minus.
    wanted: f32,
    given: f32,
    seen: f32,
}

impl Zoom {
    /// What to change the size to, if anything: `now` is what's drawn and
    /// `window` the window's size in points at that.
    fn fit(&mut self, now: f32, window: egui::Vec2) -> Option<f32> {
        // Changed by neither the setting nor this: the keyboard.
        if self.seen > 0.0 && now != self.seen && now != self.given {
            self.wanted = now;
        }
        self.seen = now;
        if window.x < 1.0 || window.y < 1.0 {
            return None;
        }
        self.given = self.wanted.min(most_zoom(window * now));
        ((self.given - now).abs() > 0.001).then_some(self.given)
    }
}

#[cfg(test)]
#[test]
fn a_big_interface_size_waits_for_a_window_with_room_for_it() {
    let (small, usual) = (egui::vec2(1000.0, 640.0), egui::vec2(1480.0, 920.0));
    assert!((most_zoom(small) - 1.5625).abs() < 0.001);
    assert_eq!(most_zoom(egui::vec2(1280.0, 800.0)), 2.0);
    assert!(most_zoom(usual) > 2.0, "the whole range at the usual size");
    assert_eq!(most_zoom(egui::vec2(300.0, 200.0)), 1.0, "never smaller than 100% for it");
    // 200% in the smallest window: less, and 200% again once there's room.
    let mut z = Zoom { wanted: 2.0, ..Default::default() };
    let given = z.fit(2.0, small / 2.0).unwrap();
    assert!((given - 1.5625).abs() < 0.001);
    assert_eq!(z.fit(2.0, small / 2.0), Some(given), "asked again before it's drawn");
    assert_eq!(z.fit(given, small / given), None);
    assert_eq!(z.fit(given, usual / given), Some(2.0));
    assert_eq!(z.fit(2.0, usual / 2.0), None);
    // Ctrl+Plus is a size asked for too, and a minimised window changes nothing.
    assert_eq!(z.fit(2.1, usual / 2.1), None);
    assert_eq!(z.fit(2.1, egui::Vec2::ZERO), None);
    assert_eq!(z.wanted, 2.1);
    // Sizes with room are what was asked for, 75% among them.
    let mut z = Zoom { wanted: 0.75, ..Default::default() };
    assert_eq!(z.fit(1.0, small), Some(0.75));
}

/// The first window's size on a screen of `screen` points: the usual size,
/// smaller to leave room for the menu bar, title bar and dock or taskbar.
fn first_window_size(inner: egui::Vec2, screen: egui::Vec2) -> egui::Vec2 {
    let room = egui::vec2(screen.x - 40.0, screen.y - 140.0);
    inner.min(room).max(egui::Vec2::from(MIN_WINDOW))
}

pub fn run(cfg: Config, save_path: Option<PathBuf>, self_test: bool, made_pin: bool, first_run: bool, rescue: Option<crate::recovery::Care>, crashed: bool) -> anyhow::Result<()> {
    // The window's size and place, remembered per computer beside the
    // settings (eframe puts it back on a screen that's still there).
    let window_file = crate::config::default_config_path().parent().map(|d| d.join("Main window.ron"));
    let remembered = window_file.as_ref().is_some_and(|f| f.exists());
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("Cutaway").with_icon(app_icon()).with_inner_size([1480.0, 920.0]).with_min_inner_size(MIN_WINDOW),
        persist_window: true,
        persistence_path: window_file,
        ..Default::default()
    };
    // The window draws with the system's own GPU interface when it has one
    // (as the compositor does), rather than starting them all.
    // (Otherwise eframe's own choice, as before.)
    let backends = crate::engine::compositor::gpu_backends();
    if cfg!(any(target_os = "macos", windows)) && eframe::wgpu::Backends::from_env().is_none() && backends != eframe::wgpu::Backends::all() {
        if let eframe::egui_wgpu::WgpuSetup::CreateNew(new) = &mut options.wgpu_options.wgpu_setup {
            new.instance_descriptor.backends = backends;
        }
    }
    eframe::run_native(
        "Cutaway",
        options,
        Box::new(move |cc| {
            // Uploads left unfinished last time are kept beside the settings.
            let queue = save_path.as_ref().and_then(|p| p.parent()).map(|d| d.join("uploads.json")).or_else(|| std::env::var_os("CUTAWAY_UI_TEST_UPLOADS").map(PathBuf::from));
            let mut app = App::new(cc, cfg, save_path, rescue);
            if let Some(q) = queue {
                app.uploads.load(q);
            }
            // YouTube events still open since last time.
            app.youtube.left_open(&app.cfg, &app.waker);
            // Its progress (and whether it was open) from last time.
            let was_open = app.load_guide(cc.storage);
            app.guide_open = first_run || was_open || std::env::var_os("CUTAWAY_UI_TEST_GUIDE").is_some();
            // (GUIDE=folded: folded down, as after one of its buttons.)
            app.guide_folded = std::env::var("CUTAWAY_UI_TEST_GUIDE").is_ok_and(|v| v == "folded");
            app.fit_window = !remembered;
            app.crash_card = crashed.then(waiting::CrashCard::default);
            if made_pin {
                // Said after any update news, so neither hides the other.
                let pin = format!("The remote now needs a PIN: {} (More › Remote control › Phone remote)", app.cfg.remote.pin);
                // Up for half a minute rather than the usual few seconds:
                // phones and the Stream Deck stop working until it's typed in.
                app.toasts.push(Toast { text: pin, until: Some(Instant::now() + Duration::from_secs(30)), error: false, kept: true, offer: None });
            }
            if self_test {
                app.self_test = Some((Instant::now(), 0));
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))
}

/// What Email it does, beside a problem report that was saved.
pub(crate) const EMAIL_IT: &str = "Opens a new message to {to} in your mail app and shows the file for you to attach. Nothing is sent until you send it.";

struct Drag {
    layer: usize,
    resize: bool,
    /// Moving the picture inside its frame (Alt/Option held) rather than
    /// the frame.
    pan: bool,
    /// The scene and the frame as they were when it began: where the frame
    /// goes is worked out from there, so it never sticks to a line it snaps
    /// to, however slowly it's dragged.
    scene: String,
    start: Layer,
    /// How far it's been dragged, in points on the monitor.
    by: egui::Vec2,
}

#[derive(PartialEq, Clone)]
enum Confirm {
    StopRecording,
    EndStream,
    SwitchShow(String),
    /// Closing the window while recording or live.
    Quit,
    /// Edit layout's Delete (forensics edit #1: it asks, like Scenes ›
    /// Remove).
    DeleteScene(String),
    /// The first camera joined the two test pictures: put it in their place?
    ReplaceTests(String),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Then {
    Record,
    Live,
}

/// Whether a controller's Record or Go live (`want`) starts its own pre-show
/// check: not when the one on screen (`open`: what it starts, if anything)
/// is for the same thing. One with nothing to start makes way; one that's
/// for the other thing is left to finish.
fn check_afresh(open: Option<Option<Then>>, want: Then) -> Result<bool, String> {
    match open.flatten() {
        None => Ok(true),
        Some(then) if then == want => Ok(false),
        Some(Then::Record) => Err("the check before recording is open on the computer: start or cancel that first".into()),
        Some(Then::Live) => Err("the check before going live is open on the computer: start or cancel that first".into()),
    }
}

struct Precheck {
    items: Vec<CheckItem>,
    rx: Option<Receiver<CheckItem>>,
    waiting: usize,
    then: Option<Then>,
    started: Instant,
}

/// The lip-sync measurement dialog.
#[derive(Default)]
struct SyncWizard {
    job: Option<Arc<crate::engine::lipsync::SyncJob>>,
    /// Which suggestions to apply (video then audio).
    apply: Vec<bool>,
}

struct PeakHold {
    db: Vec<f32>,
    at: Instant,
}

pub struct App {
    cfg: Config,
    save_path: Option<PathBuf>,
    engine: Option<Engine>,
    engine_error: Option<String>,
    /// The engine being started in the background (the window carries on).
    starting: Option<starting::Starting>,
    /// Settings changed again while it was starting: start once more.
    restart_again: bool,
    /// Record waits for the last one to be saved, and for the cameras that
    /// are being opened meanwhile (see `starting`).
    rec_waits: bool,
    /// Turn the virtual camera on once the engine is up.
    vcam_wanted: bool,
    /// Takes started this session, and whether one was recording last
    /// frame (the starting slate's "TAKE n" is the next recording).
    takes_made: u32,
    was_recording: bool,
    scenes: Vec<Scene>,
    scenes_dirty: bool,
    cfg_dirty: bool,
    /// When the desk first changed something not yet written to disk.
    dirty_since: Option<Instant>,
    /// Writes the settings file in the background (autosave).
    saver: crate::config::Saver,
    /// The remote and devices that stay with this computer (computer.rs).
    computer: crate::computer::Computer,
    /// "Settings saved" is to be said once they're on disk, unless
    /// something else has been said since.
    say_saved: bool,
    /// The live scene as of this frame (copied once, not for every reader).
    live_memo: std::cell::RefCell<Option<(u64, std::rc::Rc<Scene>)>>,
    /// egui's pass number of the frame being drawn.
    pass: std::cell::Cell<u64>,
    /// The answer of a FAT32 check made when a take started.
    fat_warning: Option<crossbeam_channel::Receiver<String>>,
    textures: HashMap<String, (u64, egui::TextureHandle)>,
    /// The right-hand column's edge is being dragged.
    column_dragged: bool,
    /// The right-hand column: Arrange panels, the audio strip's height.
    column: column::ColumnState,
    zoom: Zoom,
    waker: Waker,
    edit_mode: bool,
    selected_layer: Option<usize>,
    /// The scene the picked frame is in: with another one to edit, nothing
    /// in it is picked yet.
    edited_scene: Option<String>,
    /// A scene button dropped in a new place in the bank: (from, before).
    bank_move: Option<(usize, usize)>,
    /// A scene's new name being typed (scene, text): it's renamed when
    /// the box is left, so a half-typed name never clashes with another.
    scene_name_edit: Option<(String, String)>,
    /// Undo and redo for scene layouts and settings.
    history: undo::History,
    /// Changes from a page that saves as you go, left waiting for its box
    /// when you went elsewhere: applied at the start of the next frame.
    deferred_settings: Vec<SettingsAction>,
    /// Saving a change made as you go: no "Saved settings" message.
    quiet_save: bool,
    drag: Option<Drag>,
    /// A box was being typed in at the end of the last frame. (Esc has
    /// taken the keyboard from it by the time the keys are looked at.)
    was_typing: bool,
    /// What had the keyboard at the last look (see `deskkeys::focus`).
    focus_seen: Option<egui::Id>,
    /// Takes by mouse and keys: a double press counts once.
    double_press: deskkeys::DoublePress,
    /// Edit layout's Move picture tool: a drag moves the picture inside
    /// its frame (as Alt/Option-drag does).
    pan_tool: bool,
    /// What letting go of the source being dragged onto a frame would do
    /// ("Show Cam 4 here"), while it's over one.
    drop_says: Option<String>,
    settings: Option<SettingsUi>,
    confirm: Option<Confirm>,
    /// The REC button: when the hold to stop began, whether this press
    /// already stopped the recording, and until when "Hold to stop" shows.
    rec_hold: hold::Hold,
    rec_hint_until: Option<Instant>,
    /// The self-test holds the REC button (for a screenshot).
    test_hold: bool,
    /// The self-test opens this take's marker list.
    test_marker_list: bool,
    /// The self-test takes this source's signal away (by number).
    test_drop: Option<usize>,
    /// Closing was confirmed (or nothing was running): let the window go.
    quit_ok: bool,
    /// The first-show guide is showing.
    guide_open: bool,
    /// It's folded down to a small button on the rail, out of the
    /// way of the page one of its steps went to.
    guide_folded: bool,
    /// Every counted step of the guide is done (it won't reopen by itself).
    guide_complete: bool,
    /// ⌘K search (ui/search.rs).
    search: search::Search,
    /// No remembered window yet: fit the first one to the screen.
    fit_window: bool,
    /// A recording was started (the guide's last step).
    guide_recorded: bool,
    /// The scene on air when the guide first looked, to tick "Your scenes"
    /// once another is taken.
    guide_first_scene: Option<String>,
    /// The Settings page last open, so the window comes back to it (this run only).
    settings_page: Option<Section>,
    /// The input the guide heard sound on once while it was open (its
    /// identity; latched so the mic step doesn't flicker). 0: none yet.
    guide_heard: u64,
    /// The pre-show check was run from the guide.
    guide_checked: bool,
    /// Edit layout was turned on from the guide (its scenes step).
    guide_scenes: bool,
    /// The rail, the top bar's tabs and the status light.
    shell: shell::Shell,
    peak_hold: HashMap<String, PeakHold>,
    /// Messages at the bottom, newest last. Errors stay until clicked;
    /// the rest go after a few seconds.
    toasts: Vec<Toast>,
    /// How many log lines had been written when the log was last looked at.
    log_seen: u64,
    log_warnings_only: bool,
    /// Commands from the phone remote and MIDI.
    requests_tx: Sender<Request>,
    requests_rx: Receiver<Request>,
    remote_shared: Arc<remote::RemoteShared>,
    /// Syrinscape Online control.
    syrinscape: control::syrinscape::Syrinscape,
    /// Where the show is in its running order.
    rundown: control::rundown::Rundown,
    /// Commands waiting after a "wait" in a macro or cues.
    queued: Vec<production::Queued>,
    /// The PTZ panel's camera (source index), and what it's doing.
    ptz_cam: usize,
    ptz_drive: Option<[f32; 2]>,
    ptz_zoom: Option<f32>,
    /// ⌂ Home held while the camera's on air: since when, and whether it
    /// went home already (so a long hold sends it once).
    ptz_home_hold: Option<(Instant, bool)>,
    /// A virtual camera's shot before Home, for Undo: (camera, shot, when).
    ptz_home_undo: Option<(usize, crate::engine::ptz::Shot, Instant)>,
    /// The last replay problem shown.
    replay_problem: Option<String>,
    /// The scene bank: scenes that don't fit in one row (last frame), how
    /// many rows it has, and a scroll asked for by its edge arrows.
    bank_overflows: bool,
    bank_rows: usize,
    bank_scroll_to: Option<f32>,
    /// The multiview tile picked with Preview off (it shows "Put on air").
    mv_selected: Option<usize>,
    /// When it was picked: its Put on air ignores clicks for a moment, so
    /// the second click of a double-click can't put it on air.
    mv_selected_at: Option<Instant>,
    /// Sources known to have no signal (None: not looked yet with this
    /// engine, so the ones missing from the start don't count as drops).
    dropped: Option<HashSet<String>>,
    /// Each source (by number): no signal now.
    offline_sources: Vec<bool>,
    /// Inputs the log already says are heard on one side only (by uid).
    one_side_logged: HashSet<u64>,
    /// What Google and YouTube have been asked (Record & stream), answered
    /// or not, whatever page is open.
    google_jobs: std::rc::Rc<std::cell::RefCell<crate::settings::GoogleJobs>>,
    /// The scheduled YouTube event, from Go live until it's ended.
    youtube: Arc<crate::engine::youtube_event::YoutubeEvent>,
    /// Closing, once YouTube knows (see `leaving`).
    leaving: Option<leaving::Leaving>,
    /// The show that's on (or was, a pass ago) has a YouTube event.
    event_on: bool,
    /// The scheduled start this session already went live for.
    scheduled_done: Option<String>,
    /// Slow motion ticked in the Replay button's menu.
    replay_slow: bool,
    /// A phone camera's QR code on show: its link id.
    qr_for: Option<String>,
    /// The box open to write a guest a note, if one is.
    guest_note: Option<panels::NoteBox>,
    /// A newer Cutaway, once GitHub has said so (More › App › Updates & about).
    update: Arc<std::sync::Mutex<Option<crate::net::update::Release>>>,
    /// How asking GitHub went.
    update_checked: Arc<std::sync::Mutex<crate::net::update::Checked>>,
    /// The logo at the top of the rail; clicking it opens About.
    logo: egui::TextureHandle,
    /// When this (just updated) version counts as started properly.
    settle_at: Option<Instant>,
    /// Uploads to YouTube and Google Drive.
    uploads: uploads::Uploads,
    /// The "Recording saved" card.
    takes: takes::Takes,
    /// The live chat, the comment on screen, and the newest one shown.
    chat: Option<crate::net::chat::Chat>,
    comment_on: Option<u64>,
    comment_at: Option<Instant>,
    comment_cursor: u64,
    /// The teleprompter.
    prompter: production::Prompter,
    /// The pad held down with the mouse, and the talkback button.
    pad_held: Option<usize>,
    talk_held: bool,
    remote: Option<remote::RemoteServer>,
    midi: Option<midi::Midi>,
    osc: Option<osc::Osc>,
    last_publish: Instant,
    /// The last recording failure and when, so controllers still hear of it
    /// after `poll_status` has taken it (cleared by the next take).
    rec_problem: Option<(String, Instant)>,
    precheck: Option<Precheck>,
    /// Title being edited live: (graphic, title, subtitle).
    title_edit: Option<(usize, String, String)>,
    /// A marker being named (Shift+M): its time (which identifies it), its
    /// own name until then, and what's typed.
    marker_name: Option<(crate::media::Ns, String, String)>,
    /// Where REC was last drawn (the named-marker box goes under ◆ Marker,
    /// beside it).
    rec_rect: Option<Rect>,
    /// Edit layout was open last frame (to see it open).
    edit_seen: bool,
    /// The user's own Preview setting, while Edit its layout has turned
    /// Preview on just for the edit (put back when Edit layout closes).
    edit_restore_preview: Option<bool>,
    /// A marker's name being changed in the list under ◆ Marker ▾.
    marker_edit: Option<(crate::media::Ns, String)>,
    display_fullscreen: bool,
    /// Full screen on or off asked for from Record & stream › Screens & virtual camera.
    display_toggle_full: bool,
    /// The write rate expected for the settings the take in progress started with.
    take_rate_estimate: Option<f64>,
    /// The output window's corner button shows until then (after the
    /// mouse moves over the window), like a video player's controls.
    display_controls_until: Option<Instant>,
    /// Frames left in which to give the output window the keyboard (so Esc
    /// and F reach it once it opens or goes full screen).
    display_focus_frames: u8,
    /// Keys typed while the output window has the keyboard, other than its
    /// own (F, Esc, Cmd/Ctrl+W): the desk's shortcuts, run next frame.
    output_keys: Vec<egui::Event>,
    display_was_open: bool,
    /// Where the output window was put when it opened: the display (by
    /// index, for full screen) and whether it opened full screen. Fixed
    /// while it's open; choosing another screen opens a new window
    /// (`display_generation`).
    display_monitor: Option<usize>,
    display_open_full: bool,
    display_screen_applied: String,
    display_generation: u32,
    sync: Option<SyncWizard>,
    /// The transition T toggles back to from Cut.
    last_transition: TransitionMode,
    /// The keyboard shortcuts, made from the settings they came from.
    keymap: Option<(crate::config::KeysConfig, Keymap)>,
    /// Time on screen for the graphics panel's hover: worked out once a
    /// second, not every frame. (When, from when, what.)
    on_air_cache: Option<(Instant, i64, Vec<crate::engine::graphics::OnAir>)>,
    /// Keys held down for something that stops when they're let go.
    held_keys: Vec<(Key, Action)>,
    /// Takes left unfinished by a crash, being rescued.
    rescue: Option<waiting::Rescue>,
    /// Cutaway closed unexpectedly last time: the card asking about a
    /// report, until it's answered.
    crash_card: Option<waiting::CrashCard>,
    /// Where the program monitor is drawn on Show (that card sits over it).
    desk: egui::Rect,
    /// A problem report saved from the engine's error screen.
    report_saved: Option<PathBuf>,
    /// Scripted actions for automated screenshots (hidden --ui-test flag).
    self_test: Option<(Instant, u8)>,
    /// The guest link as last seen, to say when it changes or fails
    /// (review G14): when it was checked, the address, failure told.
    guest_link: (Option<Instant>, Option<String>, bool),
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, mut cfg: Config, save_path: Option<PathBuf>, rescue: Option<crate::recovery::Care>) -> Self {
        // Every source and input gets its identity for this session.
        cfg.assign_uids();
        let (computer, computer_bad) = save_path.as_deref().map(|p| crate::computer::Computer::open(p, &cfg)).unwrap_or_default();
        // The displays' names (macOS only gives them on this thread; screen
        // captures opened later find their display by name).
        crate::platform::displays::list();
        fonts::install(&cc.egui_ctx);
        theme::choose(theme::palette_for(cfg.ui.look, system_dark(&cc.egui_ctx)));
        style(&cc.egui_ctx);
        let scale = cfg.ui.scale.clamp(0.5, 3.0);
        cc.egui_ctx.set_zoom_factor(scale);
        let ctx = cc.egui_ctx.clone();
        let waker: Waker = Arc::new(move || ctx.request_repaint());
        // Cmd+Q, Quit in the Dock and logging out come through the same
        // "Quit while recording?" question as closing the window.
        crate::platform::quit::install(waker.clone());
        let (requests_tx, requests_rx) = unbounded();
        let remote_shared = remote::RemoteShared::new(requests_tx.clone(), waker.clone());
        let syrinscape = control::syrinscape::Syrinscape::new(&cfg.syrinscape, waker.clone());
        // A crash mid-take: put the files back together while the window opens.
        let rescue = rescue.map(|care| waiting::Rescue::new(crate::recovery::start_rescue(&crate::recovery::folders(&cfg), care, waker.clone())));
        let open_events = save_path.as_deref().map(|p| crate::net::open_events::OpenEvents::load(crate::net::open_events::file(p))).unwrap_or_default();
        let mut app = App {
            rescue,
            crash_card: None,
            desk: egui::Rect::NOTHING,
            report_saved: None,
            syrinscape,
            rundown: Default::default(),
            queued: Vec::new(),
            ptz_cam: 0,
            ptz_drive: None,
            ptz_zoom: None,
            ptz_home_hold: None,
            ptz_home_undo: None,
            replay_problem: None,
            bank_overflows: false,
            bank_rows: 1,
            bank_scroll_to: None,
            mv_selected: None,
            mv_selected_at: None,
            dropped: None,
            offline_sources: Vec::new(),
            one_side_logged: HashSet::new(),
            google_jobs: std::rc::Rc::new(std::cell::RefCell::new(crate::settings::GoogleJobs::new(open_events.clone()))),
            youtube: Arc::new(crate::engine::youtube_event::YoutubeEvent::new(open_events)),
            leaving: None,
            event_on: false,
            scheduled_done: None,
            replay_slow: false,
            qr_for: None,
            guest_note: None,
            update: Arc::new(std::sync::Mutex::new(None)),
            update_checked: Default::default(),
            logo: logo_texture(&cc.egui_ctx),
            settle_at: None,
            uploads: Default::default(),
            takes: Default::default(),
            chat: None,
            comment_on: None,
            comment_at: None,
            comment_cursor: 0,
            prompter: production::Prompter { wpm: cfg.prompter.words_per_minute, ..Default::default() },
            pad_held: None,
            talk_held: false,
            scenes: cfg.effective_scenes(),
            display_fullscreen: cfg.display.fullscreen,
            display_toggle_full: false,
            take_rate_estimate: None,
            display_controls_until: None,
            display_focus_frames: 0,
            output_keys: Vec::new(),
            display_was_open: false,
            display_monitor: None,
            display_open_full: false,
            display_screen_applied: String::new(),
            display_generation: 0,
            sync: None,
            keymap: None,
            on_air_cache: None,
            held_keys: Vec::new(),
            last_transition: if cfg.transition.mode == TransitionMode::Cut { TransitionMode::Mix } else { cfg.transition.mode },
            cfg,
            save_path,
            engine: None,
            engine_error: None,
            starting: None,
            restart_again: false,
            rec_waits: false,
            vcam_wanted: false,
            takes_made: 0,
            was_recording: false,
            scenes_dirty: false,
            cfg_dirty: false,
            dirty_since: None,
            saver: crate::config::Saver::new(),
            computer,
            say_saved: false,
            live_memo: Default::default(),
            pass: Default::default(),
            fat_warning: None,
            textures: HashMap::new(),
            column_dragged: false,
            column: Default::default(),
            zoom: Zoom { wanted: scale, ..Default::default() },
            waker,
            edit_mode: false,
            bank_move: None,
            selected_layer: None,
            edited_scene: None,
            scene_name_edit: None,
            history: undo::History::default(),
            deferred_settings: Vec::new(),
            quiet_save: false,
            drag: None,
            was_typing: false,
            focus_seen: None,
            double_press: Default::default(),
            pan_tool: false,
            drop_says: None,
            settings: None,
            confirm: None,
            rec_hold: hold::Hold::default(),
            rec_hint_until: None,
            test_hold: false,
            test_drop: None,
            test_marker_list: false,
            quit_ok: false,
            guide_open: false,
            guide_folded: false,
            guide_complete: false,
            search: search::Search::default(),
            fit_window: false,
            guide_recorded: false,
            guide_first_scene: None,
            settings_page: None,
            guide_heard: 0,
            guide_checked: false,
            guide_scenes: false,
            shell: shell::Shell::load(cc.storage),
            peak_hold: HashMap::new(),
            toasts: Vec::new(),
            log_seen: 0,
            log_warnings_only: false,
            requests_tx,
            requests_rx,
            remote_shared,
            remote: None,
            midi: None,
            osc: None,
            last_publish: Instant::now(),
            rec_problem: None,
            precheck: None,
            title_edit: None,
            marker_name: None,
            rec_rect: None,
            edit_seen: false,
            edit_restore_preview: None,
            marker_edit: None,
            self_test: None,
            guest_link: (None, None, false),
        };
        app.vcam_wanted = app.cfg.display.virtual_camera;
        app.start_engine();
        app.apply_control_settings();
        if let Some(text) = computer_bad {
            app.toast(text, true);
        }
        let missing = app.cfg.missing_secrets().len();
        if missing > 0 {
            app.toast(
                format!(
                    "{} saved key(s) or password(s) couldn't be read from the {}. Allow Cutaway to use them and restart, or type them in again on their pages.",
                    missing,
                    crate::secrets::place()
                ),
                true,
            );
        }
        // How the last update went (and the old version let go of, once
        // this one has run a while).
        if let Ok(me) = crate::net::self_update::Install::here() {
            use crate::net::self_update::Outcome;
            match crate::net::self_update::after_start(&me, env!("CARGO_PKG_VERSION")) {
                Some(Outcome::Updated { from }) => {
                    let mut text = format!("Updated to {} (from {from})", env!("CARGO_PKG_VERSION"));
                    if crate::platform::vcam::needs_reinstall() {
                        text.push_str(". The virtual camera changed too: reinstall it in Record & stream › Screens & virtual camera");
                    }
                    app.toast(text, false);
                    app.settle_at = Some(Instant::now() + crate::net::self_update::SETTLE);
                }
                Some(Outcome::RolledBack { to }) => {
                    app.toast(format!("{to} didn't start properly, so Cutaway went back to {}. Its download page has it if you'd like to try again.", env!("CARGO_PKG_VERSION")), true);
                    app.cfg.ui.skip_version = to;
                    app.cfg_dirty = true;
                }
                Some(Outcome::NotInstalled { to, why }) => {
                    app.toast(format!("{to} wasn't put in: {}", crate::net::self_update::plain_reason(&why)), true);
                }
                None => {}
            }
        }
        if let Some((to, why)) = crate::net::self_update::missed_at_exit() {
            app.toast(format!("{to} wasn't put in when Cutaway closed: {why}. More › App › Updates & about can try again"), true);
        }
        // For scripted screenshots: a pretend newer version, its window open.
        if let Ok(v) = std::env::var("CUTAWAY_UI_TEST_UPDATE") {
            use crate::net::self_update::{self as su, Finish, Stage, Staged};
            *app.update.lock_ok() = Some(crate::net::update::Release { version: v.clone(), url: "https://github.com".into(), notes: "• Something new\n• A fix".into(), assets: Vec::new() });
            app.go("more/app/about");
            match std::env::var("CUTAWAY_UI_TEST_UPDATE_STAGE").as_deref() {
                Ok("downloading") => su::show_stage(Stage::Downloading { got: 12_400_000, total: Some(36_700_000) }, Finish::Ask),
                Ok("ready") => su::show_stage(Stage::Ready(Staged { version: v, new_item: PathBuf::new() }), Finish::Ask),
                Ok("quit") => su::show_stage(Stage::Ready(Staged { version: v, new_item: PathBuf::new() }), Finish::OnQuit),
                Ok("failed") => su::show_stage(Stage::Failed("the download was cut off".into()), Finish::Ask),
                _ => {}
            }
        }
        if app.cfg.ui.check_updates {
            use crate::net::update::Checked;
            let (slot, checked, waker) = (app.update.clone(), app.update_checked.clone(), app.waker.clone());
            *checked.lock_ok() = Checked::Checking;
            let (auto, skip) = (app.cfg.ui.auto_update, app.cfg.ui.skip_version.clone());
            let _ = std::thread::Builder::new().name("update check".into()).spawn(move || {
                // Not in the way of starting up.
                std::thread::sleep(Duration::from_secs(5));
                match crate::net::update::check(env!("CARGO_PKG_VERSION")) {
                    Ok(Some(r)) => {
                        // Fetched by itself, to go in when Cutaway closes.
                        if auto && r.version != skip && crate::net::self_update::Install::this().is_ok() {
                            crate::net::self_update::start(r.clone(), crate::net::self_update::Finish::OnQuit, waker.clone());
                        }
                        *slot.lock_ok() = Some(r);
                        *checked.lock_ok() = Checked::Yes;
                    }
                    Ok(None) => *checked.lock_ok() = Checked::Yes,
                    Err(e) => {
                        *checked.lock_ok() = Checked::Failed;
                        eprintln!("update check: {e:#}");
                    }
                }
                waker();
            });
        }
        app
    }

    /// The update window: what's new, then getting it, then putting it in.
    /// About Cutaway: the logo, this version, and where to read more.
    /// Cutaway, its version and where to read more (More › App › Updates & about).
    fn about_body(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add(egui::Image::new(&self.logo).max_height(64.0));
            ui.vertical(|ui| {
                ui.label(RichText::new("Cutaway").size(TEXT_TITLE).strong().color(TEXT_STRONG()));
                ui.label(RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION"))).color(TEXT_DIM()));
                ui.label(RichText::new("Record, switch and stream your show.").color(TEXT_DIM()));
            });
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let repo = format!("https://github.com/{}", crate::net::update::REPO);
            if ui.button("What's new").on_hover_text("Every version's release notes").clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(format!("{repo}/releases")));
            }
            if ui.button("Manual").on_hover_text("How to use Cutaway, one page per part of the show").clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(crate::net::update::manual_url("")));
            }
            if ui.button("Your first hour").on_hover_text("What your computer needs, the first launch, permissions, privacy and the common first-show problems").clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(crate::net::update::manual_url("first-hour.md")));
            }
            if ui.button("Privacy").on_hover_text("What Cutaway keeps and sends, and removing it").clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(crate::net::update::manual_url("privacy.md")));
            }
        });
    }

    fn update_window(&mut self, ui: &mut egui::Ui, r: &crate::net::update::Release, live: bool, skip: &mut bool, restart: &mut bool) {
        use crate::net::self_update::{self as su, Finish, Stage};
        ui.horizontal(|ui| {
            ui.add(egui::Image::new(&self.logo).max_height(32.0));
            ui.label(format!("Cutaway {} is out. You have {}.", r.version, env!("CARGO_PKG_VERSION")));
        });
        if !r.notes.is_empty() {
            ui.add_space(6.0);
            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                ui.label(RichText::new(&r.notes).size(TEXT_BODY).color(TEXT_DIM()));
            });
        }
        ui.add_space(8.0);
        let page = |ui: &mut egui::Ui, text: &str| {
            if ui.button(text).on_hover_text(&r.url).clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(&r.url));
            }
        };
        let can = su::Install::this();
        match su::stage() {
            Stage::Idle => {
                ui.horizontal(|ui| match &can {
                    Ok(_) => {
                        if ui.button(RichText::new("Update now").strong()).on_hover_text("Download it here; Cutaway restarts to put it in when you say").clicked() {
                            su::start(r.clone(), Finish::Ask, self.waker.clone());
                        }
                        page(ui, "Download page");
                        if ui.button("Skip this version").clicked() {
                            *skip = true;
                        }
                    }
                    Err(_) => {
                        page(ui, "Download");
                        if ui.button("Skip this version").clicked() {
                            *skip = true;
                        }
                    }
                });
                if let Err(why) = &can {
                    ui.label(RichText::new(format!("Get it from the download page: {why}.")).size(TEXT_SMALL).color(TEXT_DIM()));
                }
            }
            Stage::Downloading { got, total } => {
                let k = total.filter(|t| *t > 0).map(|t| got as f32 / t as f32).unwrap_or(0.0);
                ui.add(egui::ProgressBar::new(k).desired_width(300.0).text(format!("Downloading… {}", crate::net::ndi_install::progress_text(got, total))));
                ui.horizontal(|ui| {
                    if ui.button("Stop").clicked() {
                        su::cancel();
                    }
                    ui.label(RichText::new("Carry on with the show meanwhile.").size(TEXT_SMALL).color(TEXT_DIM()));
                });
            }
            Stage::Preparing => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Checking the download and getting it ready…");
                });
            }
            Stage::Ready(s) => {
                ui.label(RichText::new(format!("✓ {} is downloaded and checked.", s.version)).color(GREEN()));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let b = ui.add_enabled(!live, egui::Button::new(RichText::new("Restart to update").strong()));
                    let b = if live { b.on_disabled_hover_text("Wait until recording, streaming, saving and uploads have finished (or choose When I quit)") } else { b.on_hover_text("Cutaway closes, updates and opens again") };
                    if b.clicked() {
                        *restart = true;
                    }
                    let on_quit = su::finish() == Finish::OnQuit;
                    if ui.add(egui::Button::selectable(on_quit, "When I quit")).on_hover_text("Update the next time Cutaway is closed").clicked() {
                        su::choose(if on_quit { Finish::Ask } else { Finish::OnQuit });
                    }
                });
                if su::finish() == Finish::OnQuit {
                    ui.label(RichText::new("It goes in when you close Cutaway.").size(TEXT_SMALL).color(TEXT_DIM()));
                } else if live {
                    ui.label(RichText::new("Restarting waits until recording and streaming have stopped.").size(TEXT_SMALL).color(TEXT_DIM()));
                }
            }
            Stage::Failed(e) => {
                ui.label(RichText::new(format!("⚠ Couldn't update: {e}")).color(AMBER()));
                ui.horizontal(|ui| {
                    if ui.button("Try again").clicked() {
                        su::reset();
                        su::start(r.clone(), Finish::Ask, self.waker.clone());
                    }
                    page(ui, "Download page");
                });
            }
        }
        ui.label(RichText::new("Your settings and shows stay as they are when you update.").size(TEXT_SMALL).color(TEXT_DIM()));
    }

    /// Syrinscape, guests and chat to match the settings (each only
    /// restarts what changed).
    fn apply_services(&mut self) {
        self.syrinscape.set_token(&self.cfg.syrinscape.token);
        self.syrinscape.set_buttons(&self.cfg.syrinscape.buttons);
        crate::engine::guests::hub().apply(&self.cfg, self.waker.clone());
        self.apply_chat();
    }

    /// Start or stop the remote server, MIDI and OSC (and the services
    /// above) to match the settings.
    fn apply_control_settings(&mut self) {
        self.apply_services();
        let r = self.cfg.remote.clone();
        self.remote_shared.set_pin(r.pin.trim());
        let running_port = self.remote.as_ref().map(|s| s.port);
        if !r.enabled {
            self.remote = None;
        } else if running_port != Some(r.port) {
            self.remote = None;
            match remote::RemoteServer::start(r.port, self.remote_shared.clone()) {
                Ok(s) => self.remote = Some(s),
                Err(e) => self.log(LogLevel::Error, format!("Remote control: {e:#}")),
            }
        }
        self.restart_midi();
        self.osc = None;
        if self.cfg.osc.enabled {
            match osc::Osc::start(&self.cfg.osc, self.requests_tx.clone(), self.waker.clone()) {
                Ok(o) => self.osc = Some(o),
                Err(e) => self.log(LogLevel::Warning, format!("OSC: {e:#}")),
            }
        }
    }

    /// MIDI as set (its mappings are read when it starts).
    fn restart_midi(&mut self) {
        self.midi = None;
        if self.cfg.midi.enabled && midi::available() {
            match midi::Midi::start(&self.cfg.midi, self.requests_tx.clone(), self.waker.clone()) {
                Ok(m) => self.midi = Some(m),
                Err(e) => self.log(LogLevel::Warning, format!("MIDI: {e:#}")),
            }
        }
    }

    /// Rename the scene whose new name is being typed in the edit bar,
    /// before its box was left (Done pressed straight away).
    fn commit_scene_name(&mut self) {
        let Some((of, text)) = self.scene_name_edit.take() else { return };
        let text = text.trim().to_string();
        let Some(i) = self.scenes.iter().position(|s| s.name == of) else { return };
        if text.is_empty() || text == of {
            return;
        }
        if self.scenes.iter().any(|s| s.name != of && s.name.eq_ignore_ascii_case(&text)) {
            self.toast(format!("There's already a scene called {text}"), true);
            return;
        }
        self.remember(undo::Kind::Scenes, format!("Rename scene {of}"));
        let before = self.scene_names();
        self.scenes[i].name = text;
        self.scenes_dirty = true;
        // (The scene on air, in preview or last on air takes the name too.)
        self.scenes_moved(&before);
    }

    fn scene_names(&self) -> Vec<String> {
        self.scenes.iter().map(|s| s.name.clone()).collect()
    }

    /// Automatic switching takes scenes from the engine's copy of the
    /// settings: keep it the bank as it is now (edits and renames are saved
    /// a while later, and every `update_config` puts the saved ones back).
    /// Called every frame; it only copies when something changed.
    fn sync_engine_scenes(&self) {
        if let Some(e) = &self.engine {
            e.set_scenes(&self.scenes);
        }
    }

    /// The scene bank was reordered, or a scene renamed or deleted (it was
    /// `before`, by name): the scenes on air, in preview and last on air take
    /// their new names, and what the show keeps that picks a scene (macros,
    /// MIDI, keys, cues, the rundown…) goes on picking the same one.
    fn scenes_moved(&mut self, before: &[String]) {
        self.scenes_follow(before, None);
    }

    /// `undone`: the scenes just came back from an Undo or Redo step (the
    /// settings before that, and the step's own). What followed them when
    /// the change was made goes back to exactly what it was.
    fn scenes_follow(&mut self, before: &[String], undone: Option<(&Config, &Config)>) {
        let after = self.scene_names();
        if before == after.as_slice() {
            return;
        }
        let renamed = control::scene_renames(before, &after);
        if let (Some(e), false) = (&self.engine, renamed.is_empty()) {
            e.switcher.rename_scenes(&|n| renamed.iter().find(|(a, _)| a == n).map(|(_, b)| b.clone()));
        }
        follow_rename(&mut self.edited_scene, &renamed);
        let midi = self.cfg.midi.clone();
        // (The bank's own cues too: it stands in for the saved scenes.)
        let cues: Vec<Vec<String>> = self.scenes.iter().map(|s| s.cues.clone()).collect();
        let saved = std::mem::replace(&mut self.cfg.scenes, std::mem::take(&mut self.scenes));
        let mut changed = control::follow_scenes(&mut self.cfg, before, &after);
        self.scenes = std::mem::replace(&mut self.cfg.scenes, saved);
        if let Some((was, step)) = undone {
            changed |= control::unfollow_scenes(&mut self.cfg, was, step, before, &after);
            // (Cues came back with their scenes, right as they are.)
            for (s, c) in self.scenes.iter_mut().zip(cues) {
                s.cues = c;
            }
        }
        if changed {
            // (Written with the scenes, so the file never has one without the other.)
            self.scenes_dirty = true;
            if let Some(e) = &self.engine {
                // (With the scenes as they are now, not as last saved.)
                let _ = e.update_config(&self.live_settings());
            }
            if self.cfg.midi != midi {
                self.restart_midi();
            }
        }
        // Automatic switching finds the scenes by their new names now (when
        // its rules changed, they went with the scenes, just above).
        self.sync_engine_scenes();
    }

    fn log(&mut self, level: LogLevel, text: String) {
        match &self.engine {
            Some(e) => e.status.lock_ok().push(level, text),
            None => self.toast(text, level == LogLevel::Error),
        }
    }

    /// Edit its layout ends, and the Preview it turned on just for the edit
    /// goes back to the user's own. Called when Edit layout closes, when the
    /// Show area is left, and before settings are saved, swapped or exported.
    fn end_temp_preview(&mut self) {
        if let Some(was) = self.edit_restore_preview.take() {
            self.edit_mode = false;
            self.edit_seen = false;
            self.set_preview_mode(was);
        }
    }

    /// The settings as they go to disk: Preview as the user set it, not as
    /// Edit its layout has it just for the edit.
    fn cfg_for_disk(&self) -> Config {
        let mut c = self.cfg.clone();
        if let Some(was) = self.edit_restore_preview {
            c.transition.preview_mode = was;
        }
        c
    }

    fn save_config(&mut self) {
        if self.scenes_dirty {
            self.cfg.scenes = self.scenes.clone();
            self.scenes_dirty = false;
            if let Some(e) = &self.engine {
                e.set_scenes(&self.cfg.scenes);
            }
        }
        self.cfg_dirty = false;
        self.write_settings(true);
        self.say_saved = !self.quiet_save && self.save_path.is_some();
    }

    /// Have the settings as they are now written, on the saver's thread (a
    /// slow drive never holds up the window, or a phone's commands). What's
    /// about to touch the files itself calls `self.saver.wait()` first, and
    /// so does quitting. `tell`: say on screen if it fails.
    fn write_settings(&mut self, tell: bool) {
        self.computer.follow(&self.cfg);
        if let Some(p) = &self.save_path {
            self.saver.queue(p, self.cfg_for_disk(), &self.computer, tell);
        }
    }

    /// Save without a message (small changes made from the desk, like a
    /// PTZ preset), and tell the engine.
    fn save_config_quietly(&mut self) {
        if let Some(e) = &self.engine {
            let _ = e.update_config(&self.cfg);
        }
        self.write_settings(false);
    }

    /// Changes made at the desk (levels, inputs on or off, the transition,
    /// layout) and to scenes (in Edit layout too, as each is made) are
    /// written a few seconds after the first one waiting, so a crash doesn't
    /// lose them. Undo and Redo are changes like any other: what they put
    /// back is written the same way.
    fn autosave(&mut self) {
        // A scene name typed in the edit bar when Edit layout was left (Done, E).
        if !self.edit_mode && self.scene_name_edit.is_some() {
            self.commit_scene_name();
        }
        if !self.cfg_dirty && !self.scenes_dirty {
            self.dirty_since = None;
            return;
        }
        let since = *self.dirty_since.get_or_insert_with(Instant::now);
        if !autosave_due(self.cfg_dirty, self.scenes_dirty, since.elapsed()) {
            return;
        }
        self.dirty_since = None;
        if self.scenes_dirty {
            self.cfg.scenes = self.scenes.clone();
            self.scenes_dirty = false;
            if let Some(e) = &self.engine {
                e.set_scenes(&self.cfg.scenes);
            }
        }
        self.cfg_dirty = false;
        self.write_settings(false);
    }

    fn toast(&mut self, text: String, error: bool) {
        self.say_saved = false;
        // One passing message at a time; errors pile up (for a while).
        self.toasts.retain(|t| t.stays_for(&text));
        if error {
            // Errors go in the log too, to look back at (and for problem reports).
            if let Some(e) = &self.engine {
                let mut st = e.status.lock_ok();
                if !st.log.iter().rev().take(5).any(|l| l.text == text) {
                    st.push(LogLevel::Error, text.clone());
                }
            }
            while self.toasts.iter().filter(|t| t.error).count() >= 4 {
                if let Some(i) = self.toasts.iter().position(|t| t.error) {
                    self.toasts.remove(i);
                }
            }
        }
        // Errors stay longer, then go too, so they never sit over the
        // pictures for the rest of the show (they're in the Log, and the
        // status light keeps them).
        let until = Some(Instant::now() + Duration::from_secs(if error { 30 } else { 6 }));
        self.toasts.push(Toast { text, until, error, kept: false, offer: None });
    }

    fn toasts(&mut self, ctx: &egui::Context) {
        self.toasts.retain(|t| t.until.is_none_or(|u| Instant::now() < u));
        if self.toasts.is_empty() {
            return;
        }
        let mut gone = None;
        let mut go = None;
        let mut centre = None;
        egui::Area::new(egui::Id::unique("toasts")).anchor(Align2::CENTER_BOTTOM, vec2(0.0, -120.0)).show(ctx, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            for (i, t) in self.toasts.iter().enumerate() {
                // A message that names where to fix it ("… (Sound ›
                // Syrinscape)") gets a button that goes there.
                let place = shell::place_named(&t.text);
                let r = egui::Frame::new()
                    .fill(if t.error { ERROR_DIM() } else { RAISED() })
                    .corner_radius(CORNER)
                    .inner_margin(CARD)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            // A long one goes on in more lines: its button
                            // and ✕ stay in the window.
                            let room = (ctx.content_rect().width() - 260.0).clamp(200.0, 640.0);
                            let text = RichText::new(&t.text).color(if t.error { Color32::WHITE } else { TEXT_STRONG() });
                            let text = egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Wrap), room, egui::TextStyle::Body);
                            ui.add(egui::Label::new(text));
                            if let Some((uid, left)) = t.offer {
                                if ui.button("Put it in the middle").on_hover_text(middle_help(left)).clicked() {
                                    centre = Some((uid, Some(left)));
                                    gone = Some(i);
                                }
                                if ui.button("Leave it").on_hover_text("It's meant to be on one side: don't ask about this input again").clicked() {
                                    centre = Some((uid, None));
                                    gone = Some(i);
                                }
                            }
                            if let Some((label, at)) = place {
                                if ui.button(format!("{label} ›")).on_hover_text("Go there").clicked() {
                                    go = Some(at);
                                    gone = Some(i);
                                }
                            }
                            if t.error {
                                if place.is_some() {
                                    if ui.add(egui::Button::new(RichText::new("✕").color(Color32::WHITE)).frame(false)).on_hover_text("Close (it's kept in the Log)").clicked() {
                                        gone = Some(i);
                                    }
                                } else {
                                    ui.label(RichText::new("✕").color(Color32::WHITE));
                                }
                            }
                        });
                    })
                    .response;
                // (With a button in it, only ✕ closes it, so the button gets its click.)
                if t.error && place.is_none() && r.interact(Sense::click()).on_hover_text("Click to close (it's kept in the Log)").clicked() {
                    gone = Some(i);
                }
            }
        });
        if let Some(i) = gone {
            self.toasts.remove(i);
        }
        if let Some((a, t, s)) = go {
            self.go_to(a, t, s);
        }
        if let Some((uid, left)) = centre {
            self.answer_one_side(uid, left);
        }
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    /// Inputs heard on one side only for a while (one mic in a two-input
    /// interface): say so, and offer to put each in the middle. Asked once for
    /// each input, and only while nothing's being recorded or streamed: on air
    /// it's a line in the log (which the status light counts), and the question
    /// waits for the end.
    fn offer_centre(&mut self) {
        let mut found: Vec<(String, u64, bool)> = Vec::new();
        let mut on_air = false;
        if let Some(e) = &self.engine {
            on_air = e.is_recording() || e.is_streaming();
            let talk_mic = e.mix.talkback_input();
            for (i, (h, a)) in e.audio.iter().zip(&self.cfg.audio).enumerate() {
                if one_side_matters(a, h.shared.is_on(), talk_mic == Some(i)) {
                    found.extend(h.shared.one_sided().map(|left| (a.name.clone(), h.uid, left)));
                }
            }
            for (name, uid, left) in &found {
                if on_air && self.one_side_logged.insert(*uid) {
                    e.status.lock_ok().push(LogLevel::Warning, format!("{name} is heard in the {} ear only. When you're not recording or live, Cutaway offers to put it in the middle", side(*left)));
                }
            }
        }
        // (A question that no longer holds goes: the mic was turned off, or
        // someone's talking on the other side after all.)
        self.toasts.retain(|t| t.offer.is_none_or(|o| !on_air && found.iter().any(|(_, uid, left)| (*uid, *left) == o)));
        for (name, uid, left) in found {
            if !on_air && !self.toasts.iter().any(|t| t.offer.is_some_and(|o| o.0 == uid)) {
                self.toasts.push(Toast { text: one_side_question(&name, left), until: None, error: false, kept: true, offer: Some((uid, left)) });
            }
        }
    }

    /// The answer: the side it's on (true: the left) in both ears, or (None)
    /// leave it as it is. Either way it isn't asked again, even if it's undone.
    fn answer_one_side(&mut self, uid: u64, left: Option<bool>) {
        let Some(i) = self.cfg.audio.iter().position(|a| a.uid == uid) else { return };
        self.cfg.audio[i].one_side_ok = true;
        self.cfg_dirty = true;
        let Some(left) = left else { return };
        let name = self.cfg.audio[i].name.clone();
        self.remember(undo::Kind::Settings, format!("{name} in the middle"));
        let a = &mut self.cfg.audio[i];
        let c = if left { a.program_left } else { a.program_right };
        (a.program_left, a.program_right) = (c, c);
        if let Some(e) = &self.engine {
            e.set_sides(i, c, c);
        }
        self.toast(format!("{name} is heard on both sides now"), false);
    }

    // ---- undo ---------------------------------------------------------------------------

    /// The scene on air, copied once for the whole frame. For what is drawn
    /// (a tally, a name); code that acts on it asks the switcher itself.
    fn live_scene(&self) -> Option<std::rc::Rc<Scene>> {
        let e = self.engine.as_ref()?;
        let pass = self.pass.get();
        if let Some((p, s)) = &*self.live_memo.borrow() {
            if *p == pass {
                return Some(s.clone());
            }
        }
        let s = std::rc::Rc::new(e.switcher.live());
        *self.live_memo.borrow_mut() = Some((pass, s.clone()));
        Some(s)
    }

    fn snapshot(&self, kind: undo::Kind, label: impl Into<String>) -> undo::Snapshot {
        let live = self.engine.as_ref().map(|e| e.switcher.live().name).unwrap_or_default();
        undo::Snapshot::new(kind, label, &self.cfg, &self.scenes, &live)
    }

    /// Remember how things are, before a change.
    fn remember(&mut self, kind: undo::Kind, label: impl Into<String>) {
        let s = self.snapshot(kind, label);
        self.history.record(s);
    }

    /// Undo or Redo is about to put another show in this one's place (if
    /// that's what its next step does): the same care as switching shows, and
    /// this one kept. Then the name this setup was saved under, when it
    /// wasn't a show yet: a step only keeps it till the next change.
    fn leave_by_step(&mut self, redo: bool, ctx: &egui::Context) -> Result<Option<String>, String> {
        let another = |a: &App| a.history.next(redo).filter(|s| s.kind == undo::Kind::Show).cloned();
        if another(self).is_none() {
            return Ok(None);
        }
        // What's still in a box on a page, or left for the next frame, is a
        // change to this show: the latest step, so the one that's undone.
        for a in std::mem::take(&mut self.deferred_settings) {
            self.settings_action(a, ctx);
        }
        if let Some(a) = self.settings.as_mut().and_then(|w| w.take_live()) {
            self.settings_action(a, ctx);
        }
        self.commit_scene_name();
        let Some(to) = another(self) else { return Ok(None) };
        if self.engine.as_ref().is_some_and(|e| e.is_recording() || e.is_streaming()) {
            return Err("stop recording and streaming before switching shows".into());
        }
        // (YouTube's answer about this show's event would go in the other.)
        if self.google_jobs.borrow().scheduling() {
            return Err("Cutaway is still talking to YouTube about this show's scheduled stream. Try again in a moment".into());
        }
        if let Some(w) = self.settings.as_ref().and_then(|w| w.waiting_for_apply()) {
            return Err(format!("some changes are still waiting for Apply ({w}). Press Apply or Undo these on the bar at the bottom first"));
        }
        self.end_temp_preview();
        // The one it leaves keeps its latest changes in its own file. What
        // isn't a show becomes one, unless there's nothing in it to lose.
        let here = self.live_settings();
        let mut fresh = Config::new_show();
        fresh.output.folder = here.output.folder.clone();
        let unnamed = here.ui.profile.trim().is_empty();
        let name_it = unnamed && !undo::same_setup(&here, &fresh) && !undo::same_setup(&here, &to.show_onto(&here));
        if self.keep_open_show(name_it, None).is_none() {
            return Err("this show has to be saved first".into());
        }
        Ok(Some(self.cfg.ui.profile.clone()).filter(|n| unnamed && !n.is_empty()))
    }

    /// What's said once a step is undone or redone: also what became of a
    /// setup that wasn't a show (`saved_as`), and that one that was deleted
    /// is back without being a show.
    fn step_said(&self, done: String, kind: undo::Kind, saved_as: Option<String>) -> String {
        let mut said = done;
        if kind == undo::Kind::Show {
            if let Some(n) = saved_as {
                said.push_str(&format!(". The setup you had is saved as the show \"{n}\""));
            }
            if self.cfg.ui.profile.trim().is_empty() {
                said.push_str(". These settings are \"No show\"");
            }
        }
        said
    }

    fn undo(&mut self, ctx: &egui::Context) {
        // What's still in a box (or was changed with the keyboard still on
        // it) isn't saved yet: it's the step to undo.
        for a in std::mem::take(&mut self.deferred_settings) {
            self.settings_action(a, ctx);
        }
        if let Some(a) = self.settings.as_mut().and_then(|w| w.take_live()) {
            self.settings_action(a, ctx);
        }
        self.history.settle(&self.cfg);
        let saved_as = match self.leave_by_step(false, ctx) {
            Ok(n) => n,
            Err(e) => {
                let what = self.history.can_undo().unwrap_or_default().to_lowercase();
                self.toast(format!("Can't undo {what} now: {e}"), true);
                return;
            }
        };
        let mut now = self.snapshot(undo::Kind::Scenes, "");
        // (To redo a show with its own Preview, not Edit layout's.)
        now.cfg = self.cfg_for_disk();
        let Some(back) = self.history.undo(now) else {
            self.toast("Nothing to undo".into(), false);
            return;
        };
        match self.restore(&back, ctx) {
            Ok(()) => self.toast(self.step_said(format!("Undone: {}", back.label), back.kind, saved_as), false),
            Err(e) => {
                self.toast(format!("Can't undo {} now: {e}", back.label.to_lowercase()), true);
                self.history.put_back_undo(back);
            }
        }
    }

    fn redo(&mut self, ctx: &egui::Context) {
        let saved_as = match self.leave_by_step(true, ctx) {
            Ok(n) => n,
            Err(e) => {
                let what = self.history.can_redo().unwrap_or_default().to_lowercase();
                self.toast(format!("Can't redo {what} now: {e}"), true);
                return;
            }
        };
        let mut now = self.snapshot(undo::Kind::Scenes, "");
        now.cfg = self.cfg_for_disk();
        let Some(fwd) = self.history.redo(now) else {
            self.toast("Nothing to redo".into(), false);
            return;
        };
        match self.restore(&fwd, ctx) {
            Ok(()) => self.toast(self.step_said(format!("Redone: {}", fwd.label), fwd.kind, saved_as), false),
            Err(e) => {
                self.toast(format!("Can't redo {} now: {e}", fwd.label.to_lowercase()), true);
                self.history.put_back_redo(fwd);
            }
        }
    }

    /// Put back settings and scenes as they were (another show's: only once
    /// `leave_by_step` has kept this one). The scene on air keeps
    /// going; only its layout changes (or, if it was renamed, the old one
    /// takes its place).
    fn restore(&mut self, s: &undo::Snapshot, ctx: &egui::Context) -> Result<(), String> {
        let was = self.cfg.clone();
        let mut before = self.scene_names();
        match s.kind {
            undo::Kind::Show => {
                let target = s.show_onto(&self.cfg);
                // The scenes change with everything else, so what's saved
                // under a show's name never has the other's.
                let theirs = std::mem::replace(&mut self.scenes, s.scenes.clone());
                if let Err(e) = self.apply_settings_as(target, ctx, true) {
                    self.scenes = theirs;
                    return Err(e);
                }
                let now = self.live_settings();
                if let Some(win) = self.settings.as_mut() {
                    win.replaced(&now);
                }
            }
            undo::Kind::Settings if s.settings_differ(&self.cfg) => {
                // Only what that step changed: faders, mic ON/OFF, the
                // transition and the like moved on the desk since stay put.
                let target = s.settings_onto(&self.live_settings());
                // Inputs only heard on other sides (put in the middle) change
                // as they run, on air too.
                let sides = self.cfg.sides_changed(&target);
                let mut now = self.cfg.clone();
                for &(i, left, right) in &sides {
                    (now.audio[i].program_left, now.audio[i].program_right) = (left, right);
                }
                // While recording or live, the same care as Settings: no
                // sources taken out or restarted.
                if self.engine.as_ref().is_some_and(|e| e.is_recording() || e.is_streaming()) {
                    if target.lineup_changed(&now) {
                        return Err("it changes the sources or inputs: stop recording and streaming first, then Undo again".into());
                    }
                }
                if let (Some(e), false) = (&self.engine, sides.is_empty()) {
                    self.cfg.audio = now.audio;
                    sides.iter().for_each(|&(i, left, right)| e.set_sides(i, left, right));
                }
                if let Err(e) = self.apply_settings_as(target, ctx, true) {
                    // Not undone after all: they're heard as before.
                    if let (Some(engine), false) = (&self.engine, sides.is_empty()) {
                        self.cfg.audio = was.audio.clone();
                        sides.iter().for_each(|&(i, ..)| engine.set_sides(i, was.audio[i].program_left, was.audio[i].program_right));
                    }
                    return Err(e);
                }
                let now = self.live_settings();
                if let Some(win) = self.settings.as_mut() {
                    win.restored(&now);
                }
            }
            undo::Kind::Titles => {
                for (i, g) in s.cfg.graphics.iter().enumerate() {
                    let Some(now) = self.cfg.graphics.get_mut(i) else { continue };
                    if (now.title != g.title || now.subtitle != g.subtitle) && now.name == g.name {
                        (now.title, now.subtitle) = (g.title.clone(), g.subtitle.clone());
                        if let Some(e) = &self.engine {
                            if now.kind == crate::config::GraphicKind::Ticker {
                                e.graphics.set_ticker_text(i, &g.title);
                            } else {
                                e.graphics.set_text(i, &g.title, &g.subtitle);
                            }
                        }
                    }
                }
                if let Some(e) = &self.engine {
                    let _ = e.update_config(&self.cfg);
                }
                self.cfg_dirty = true;
                return Ok(());
            }
            _ => {}
        }
        if s.kind != undo::Kind::Show {
            before = self.scene_names();
        }
        self.scenes = s.scenes.clone();
        // (Sources taken away since can't come back with a scene.)
        let n = self.cfg.sources.len();
        for sc in &mut self.scenes {
            sc.retain_sources(n);
        }
        self.scenes_dirty = true;
        // A move or rename undone or redone: what's on air, in preview and
        // last on air, and what picks a scene, follow. (Another show's
        // scenes are others, and what picks them came with them.)
        if s.kind != undo::Kind::Show {
            self.scenes_follow(&before, Some((&was, &s.cfg)));
        }
        if let Some(e) = &self.engine {
            if self.preview_mode() {
                // With Preview on, the program never changes but by Take:
                // the scene in preview shows the change.
                if let Some(sc) = e.switcher.preview().and_then(|p| self.scenes.iter().find(|x| x.name == p.name)).cloned() {
                    e.switcher.set_preview(Some(sc));
                }
            } else {
                let live = e.switcher.live().name;
                let on_air = on_air_after_restore(&self.scenes, &before, &live, &s.live).cloned();
                if let Some(sc) = on_air {
                    e.switcher.set_live(sc);
                }
            }
        }
        if self.preview_mode() {
            // The scene in preview went with the step (a new one, undone):
            // the first goes there, or edits to it would be saved nowhere.
            self.follow_deleted_scenes(&before);
        }
        if let Some(e) = &self.engine {
            e.switcher.follow_bank(&self.scenes);
            e.set_scenes(&self.scenes);
        }
        self.selected_layer = None;
        self.drag = None;
        Ok(())
    }

    fn mode(&self) -> TransitionMode {
        self.cfg.transition.mode
    }

    fn preview_mode(&self) -> bool {
        self.cfg.transition.preview_mode
    }

    /// A remote guest joined or left: a passing message ("Maya joined as
    /// Guest 1"). Leaving while their spot is on air is a warning too (the
    /// status light), as their tile goes to "waiting" on air.
    fn guest_notes(&mut self) {
        let Some(e) = &self.engine else { return };
        let notes = std::mem::take(&mut e.status.lock_ok().guest_notes);
        if notes.is_empty() {
            return;
        }
        let live = e.switcher.live().sources();
        let on_air: Vec<String> = live.iter().filter_map(|i| e.sources.get(*i)).map(|s| s.name.clone()).collect();
        let mut say = Vec::new();
        for n in notes {
            if n.left && on_air.iter().any(|s| s.eq_ignore_ascii_case(&n.source)) {
                let text = format!("{}, while on air", n.text);
                e.status.lock_ok().push(LogLevel::Warning, text.clone());
                say.push(text);
            } else {
                say.push(n.text);
            }
        }
        for text in say {
            self.toast(text, false);
        }
    }

    /// Edit layout opened. While recording or live with Preview off, it
    /// turns Preview on (as Edit in preview does), so you edit the next
    /// shot: a stray E and a scroll can't change the picture on air.
    fn edit_opened(&mut self) {
        let busy = self.engine.as_ref().is_some_and(|e| e.is_recording() || e.is_streaming());
        if edit_turns_preview_on(busy, self.preview_mode()) {
            self.cfg.transition.preview_mode = true;
            self.cfg_dirty = true;
            self.mv_selected = None;
            self.toast("Editing in preview, so the picture on air stays as it is: Take puts your changes on air".into(), false);
        }
    }

    /// Preview on or off, from the bank's Preview button or a controller.
    /// Turned off, nothing is left waiting in preview.
    fn set_preview_mode(&mut self, on: bool) {
        if self.cfg.transition.preview_mode == on {
            return;
        }
        // Changed by hand: no longer just for the edit.
        self.edit_restore_preview = None;
        self.cfg.transition.preview_mode = on;
        self.cfg_dirty = true;
        if !on {
            if let Some(e) = &self.engine {
                e.switcher.set_preview(None);
            }
        }
        self.mv_selected = None;
    }

    /// A scene button or number key: to preview (in preview mode) or air.
    fn press_scene(&mut self, idx: usize, force_cut: bool) {
        let Some(scene) = self.scenes.get(idx).cloned() else { return };
        if self.preview_mode() && !force_cut {
            if let Some(e) = &self.engine {
                let mut s = scene;
                s.retain_sources(e.sources.len());
                e.switcher.set_preview(Some(s));
                (self.waker)();
            }
            if self.edit_mode {
                // Another scene to edit: nothing in it is picked yet.
                self.selected_layer = None;
            }
        } else {
            self.take_scene(&scene, force_cut);
        }
    }

    fn take_scene(&mut self, scene: &Scene, force_cut: bool) {
        if let Some(e) = &self.engine {
            let mode = if force_cut { TransitionMode::Cut } else { self.mode() };
            e.take_scene(scene, mode, self.cfg.transition.duration_ms);
            self.selected_layer = None;
        }
        self.run_cues(&scene.cues);
    }

    /// A scene's (or rundown segment's) cues: Syrinscape moods, pads,
    /// graphics… Switching commands are skipped, so one can't set off another.
    fn run_cues(&mut self, cues: &[String]) {
        self.run_sequence("Cue", cues, true);
    }

    /// The scene on air before this one, back on air as if its button were
    /// pressed to take it (with the transition and its cues). A scene since
    /// changed in the bank goes back as it is now.
    fn back_to_last_scene(&mut self) -> Result<String, String> {
        let e = self.engine.as_ref().ok_or(NOT_RUNNING)?;
        let last = e.switcher.previous().ok_or("nothing else has been on air yet")?;
        let name = last.name.clone();
        let scene = crate::scene::to_go_back_to(last, &self.scenes).ok_or(format!("{name} has nothing left to show"))?;
        self.take_scene(&scene, false);
        Ok(scene.name)
    }

    /// TAKE or CUT by mouse or key: the second press of a double one doesn't
    /// put the old scene back.
    fn press_take(&mut self, cut: bool) {
        if self.double_press.counts("take", Instant::now()) {
            self.take_preview(cut);
        }
    }

    /// A scene's button or number key, by hand: a double-click takes it once.
    fn hand_press_scene(&mut self, idx: usize, cut: bool) {
        if self.double_press.counts(&format!("scene {idx} {cut}"), Instant::now()) {
            self.press_scene(idx, cut);
        }
    }

    /// Preview to program; the old program goes to preview, as the bank
    /// has it now.
    fn take_preview(&mut self, cut: bool) {
        let Some(e) = &self.engine else { return };
        let Some(next) = e.switcher.preview() else { return };
        let old = e.switcher.live();
        self.take_scene(&next, cut);
        if let Some(e) = &self.engine {
            let mut back = back_to_preview(&self.scenes, old);
            back.retain_sources(e.sources.len());
            e.switcher.set_preview(Some(back));
        }
    }

    fn toggle_record(&mut self) {
        if self.change_waiting_record(&Toggle::Toggle).is_some() {
            return;
        }
        let Some(e) = &self.engine else { return };
        if e.is_recording() {
            // Keys always ask (the REC button is held instead), so a stray
            // Cmd+R can't split the take.
            if self.confirm.is_none() {
                self.confirm = Some(Confirm::StopRecording);
            }
        } else if self.cfg.ui.check_before_start && self.precheck.is_none() {
            self.start_precheck(Some(Then::Record));
        } else {
            self.start_recording_now();
        }
    }

    /// While a recording waits for the last one to be saved: Record again,
    /// or Stop, calls it off. None when nothing is waiting; else whether it
    /// still is.
    fn change_waiting_record(&mut self, t: &Toggle) -> Option<bool> {
        if !self.record_waits() {
            return None;
        }
        let waiting = matches!(t, Toggle::On);
        if !waiting {
            self.call_off_record();
        }
        Some(waiting)
    }

    /// Whether a recording starts as soon as the last one is saved (and the
    /// cameras are open).
    fn record_waits(&self) -> bool {
        self.rec_waits || self.engine.as_ref().is_some_and(|e| e.status.lock_ok().rec_next)
    }

    /// Calls that off, if it was to, and says so.
    fn call_off_record(&mut self) {
        if !self.record_waits() {
            return;
        }
        self.rec_waits = false;
        if let Some(e) = &self.engine {
            e.status.lock_ok().rec_next = false;
        }
        // (Kept: "Switched to…" would take its place at once.)
        let text = "The next recording won't start by itself now".to_string();
        self.say_saved = false;
        self.toasts.retain(|t| t.stays_for(&text));
        self.toasts.push(Toast { text, until: Some(Instant::now() + Duration::from_secs(6)), error: false, kept: true, offer: None });
    }

    /// Work that quitting would cut short, after recording and streaming
    /// have stopped: saving the last take, the podcast copy, uploads.
    fn busy(&self) -> Option<String> {
        let mut what = Vec::new();
        if let Some(st) = self.show_status() {
            let st = st.lock_ok();
            if let RecState::Finalizing { done, .. } = &st.rec {
                what.push(format!("saving the last recording ({:.0}%)", done * 100.0));
            }
            if let Some((step, _)) = &st.background {
                what.push(step.to_lowercase());
            }
        }
        let uploading = self.uploads.jobs.lock_ok().iter().filter(|j| matches!(j.state, uploads::JobState::Waiting | uploads::JobState::Uploading)).count();
        if uploading > 0 {
            what.push(format!("uploading {uploading} file{}", if uploading == 1 { "" } else { "s" }));
        }
        (!what.is_empty()).then(|| what.join(" and "))
    }

    /// What must stay awake now (see `platform::awake`).
    fn awake_level(&self) -> crate::platform::awake::Awake {
        let on_air = self.engine.as_ref().is_some_and(|e| e.is_recording() || e.is_streaming());
        let saving = self.saving();
        let uploading = self.uploads.jobs.lock_ok().iter().any(|j| matches!(j.state, uploads::JobState::Waiting | uploads::JobState::Uploading));
        // (The prompter too: whoever reads it touches nothing for minutes.)
        let screen = self.cfg.display.output != DisplayOutput::Off;
        let showing = self.engine.as_ref().is_some_and(|e| screen || e.virtual_camera_on());
        crate::platform::awake::awake_for(on_air, showing, saving, uploading)
    }

    /// The last recording is still being saved (or its podcast made).
    fn saving(&self) -> bool {
        self.show_status().is_some_and(|st| {
            let st = st.lock_ok();
            matches!(st.rec, RecState::Finalizing { .. }) || st.background.is_some()
        })
    }

    fn start_recording_now(&mut self) {
        let Some(e) = &self.engine else { return };
        match e.record_when_saved() {
            Err(err) => {
                let msg = format!("Couldn't start recording: {err:#}");
                self.toast(msg, true);
            }
            // (The REC button says it's waiting.)
            Ok(true) => {}
            Ok(false) => {
                self.guide_recorded = true;
                self.warn_fat_drive();
            }
        }
    }

    /// A take just started on a FAT32 drive: say so while it's early.
    fn warn_fat_drive(&mut self) {
        // (Looked at on a thread: the drive may be slow to answer; the warning comes a moment later.)
        // (The backup drive too: its files would stop at 4 GB.)
        let folder = self.cfg.output.folder.clone();
        let backup = self.cfg.output.backup_folder.clone();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let waker = self.waker.clone();
        let spawned = std::thread::Builder::new().name("fat-check".into()).spawn(move || {
            let warnings = crate::engine::health::fat_warnings(&folder, backup.as_deref(), crate::engine::health::fat_drive);
            if !warnings.is_empty() {
                let _ = tx.send(warnings.join(". "));
                waker();
            }
        });
        if spawned.is_ok() {
            self.fat_warning = Some(rx);
        }
    }

    fn toggle_stream(&mut self) {
        let Some(e) = &self.engine else { return };
        if e.is_streaming() {
            if self.cfg.ui.confirm_end_stream && self.confirm.is_none() {
                self.confirm = Some(Confirm::EndStream);
            } else {
                e.stop_stream();
            }
            return;
        }
        if !self.cfg.streaming.destinations.iter().any(|d| d.enabled) {
            self.open_page(Section::Streaming, None);
            self.toast("Add a streaming destination first".into(), false);
            return;
        }
        if self.cfg.ui.check_before_start && self.precheck.is_none() {
            self.start_precheck(Some(Then::Live));
        } else {
            self.start_stream_now();
        }
    }

    fn start_stream_now(&mut self) {
        let Some(e) = &self.engine else { return };
        if let Err(err) = e.start_stream() {
            let msg = format!("Couldn't go live: {err:#}");
            self.toast(msg, true);
        }
    }

    fn add_marker(&mut self, name: Option<String>) -> Result<String, String> {
        let Some(e) = &self.engine else { return Err(NOT_RUNNING.into()) };
        e.add_marker(name).map_err(|e| format!("{e:#}"))
    }

    fn set_auto(&mut self, on: bool) {
        if let Some(e) = &self.engine {
            e.set_auto_switch(on);
        }
    }

    fn auto_on(&self) -> bool {
        self.engine.as_ref().is_some_and(|e| e.auto_switch_enabled())
    }

    fn toggle_graphic(&mut self, i: usize, to: Option<bool>) {
        if let Some(e) = &self.engine {
            match to {
                Some(on) => e.graphics.set_visible(i, on),
                None => e.graphics.toggle(i),
            }
        }
    }

    fn set_input_on(&mut self, i: usize, on: bool) {
        if let Some(e) = &self.engine {
            e.set_in_program(i, on);
        }
        if let Some(a) = self.cfg.audio.get_mut(i) {
            a.in_program = on;
            self.cfg_dirty = true;
        }
    }

    /// Remove my settings and keys: close (without saving again), and have
    /// everything removed once the window is gone. Recordings stay.
    fn remove_my_data(&mut self, ctx: &egui::Context) {
        if self.engine.as_ref().is_some_and(|e| e.is_recording() || e.is_streaming()) {
            self.toast("Stop recording and streaming first.".into(), true);
            return;
        }
        let mut keep = crate::recovery::folders(&self.cfg);
        if let Some(dir) = crate::config::default_config_path().parent() {
            keep.extend(crate::recovery::remembered_folders(dir));
        }
        keep.retain(|p| !p.as_os_str().is_empty());
        crate::forget::on_exit(self.save_path.clone(), keep);
        self.settings = None;
        self.cfg_dirty = false;
        self.scenes_dirty = false;
        self.quit_ok = true;
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
    }

    fn set_virtual_camera(&mut self, on: bool) {
        let r = self.engine.as_ref().map(|e| e.set_virtual_camera(on));
        if let Some(Err(e)) = r {
            self.toast(format!("Virtual camera: {e:#}"), true);
        }
    }

    /// The virtual camera on or off, as a click does it (the bank's ⋯, its
    /// chip on the program, a key): turning it on before it's installed
    /// opens the page with the Install button instead.
    pub(crate) fn toggle_virtual_camera(&mut self) {
        if !crate::platform::vcam::available() {
            self.toast(crate::platform::vcam::missing_note().to_string(), true);
            return;
        }
        let on = self.engine.as_ref().is_some_and(|e| e.virtual_camera_on());
        if !on && !crate::platform::vcam::installed() {
            self.open_page(Section::Outputs, Some("vcam"));
        } else {
            self.set_virtual_camera(!on);
        }
    }

    /// The bank's ⋯: "Second screen" and "Virtual camera", ticked while on.
    fn output_toggles(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Also send the show to").color(TEXT_DIM()).size(TEXT_SMALL));
        let mut screen = self.cfg.display.output != DisplayOutput::Off;
        let tip = format!("Program, multiview or prompter on another screen (Record & stream › Screens & virtual camera). Esc closes it.{}", self.key_hint(Builtin::SecondScreen));
        if ui.tick_box(&mut screen, "Second screen").on_hover_text(tip).changed() {
            self.set_second_screen(screen);
            ui.close();
        }
        if crate::platform::vcam::available() {
            let mut on = self.engine.as_ref().is_some_and(|e| e.virtual_camera_on());
            let tip = format!("Send the program to the \"Cutaway\" camera for Zoom, Teams, Meet…{}", self.key_hint(Builtin::VirtualCamera));
            if ui.tick_box(&mut on, "Virtual camera").on_hover_text(tip).changed() {
                self.toggle_virtual_camera();
                ui.close();
            }
        }
    }

    /// The second screen on (showing the program, unless it's already
    /// showing something) or off.
    pub(crate) fn set_second_screen(&mut self, on: bool) {
        if on != (self.cfg.display.output != DisplayOutput::Off) {
            self.cfg.display.output = if on { DisplayOutput::Program } else { DisplayOutput::Off };
            self.cfg_dirty = true;
        }
    }

    // ---- remote / MIDI commands ----------------------------------------------------

    fn run_action(&mut self, a: Action) -> Result<String, String> {
        let scene_names: Vec<String> = self.scenes.iter().map(|s| s.name.clone()).collect();
        let find_scene = |t: &control::Target| t.find(&scene_names).ok_or_else(|| "there's no such scene".to_string());
        let toggle = |t: &Toggle, now: bool| match t {
            Toggle::On => true,
            Toggle::Off => false,
            Toggle::Toggle => !now,
        };
        match a {
            Action::Scene(t) => {
                let i = find_scene(&t)?;
                let s = self.scenes[i].clone();
                self.take_scene(&s, false);
                Ok(format!("Took {}", s.name))
            }
            Action::CutTo(t) => {
                let i = find_scene(&t)?;
                let s = self.scenes[i].clone();
                self.take_scene(&s, true);
                Ok(format!("Cut to {}", s.name))
            }
            Action::Preview(t) => {
                let i = find_scene(&t)?;
                let s = self.scenes[i].clone();
                if let Some(e) = &self.engine {
                    // As from a scene button: only sources that exist.
                    let mut p = s.clone();
                    p.retain_sources(e.sources.len());
                    e.switcher.set_preview(Some(p));
                    (self.waker)();
                }
                Ok(format!("{} in preview", s.name))
            }
            Action::Press(t) => {
                let i = find_scene(&t)?;
                let name = self.scenes[i].name.clone();
                let to_preview = self.preview_mode();
                self.press_scene(i, false);
                Ok(if to_preview { format!("{name} in preview") } else { format!("Took {name}") })
            }
            Action::PreviewMode(t) => {
                let on = toggle(&t, self.preview_mode());
                self.set_preview_mode(on);
                Ok(format!("Preview {}", if on { "on" } else { "off" }))
            }
            Action::Precheck(start) => {
                let pc = self.precheck.as_ref().ok_or("there's no pre-show check open")?;
                if !start {
                    self.precheck = None;
                    return Ok("Pre-show check closed".into());
                }
                let then = pc.then.ok_or("this pre-show check has nothing to start: close it instead")?;
                if pc.waiting > 0 {
                    return Err("the pre-show check is still checking: wait a moment".into());
                }
                self.precheck = None;
                match then {
                    Then::Record => self.start_recording_now(),
                    Then::Live => self.start_stream_now(),
                }
                Ok(match then {
                    Then::Record => "Recording".into(),
                    Then::Live => "Going live".into(),
                })
            }
            Action::Back => {
                let name = self.back_to_last_scene()?;
                Ok(format!("Back to {name}"))
            }
            Action::Take | Action::Cut => {
                if self.engine.as_ref().is_none_or(|e| e.switcher.preview().is_none()) {
                    return Err("nothing in preview".into());
                }
                self.take_preview(a == Action::Cut);
                Ok("Taken".into())
            }
            Action::Transition(m) => {
                self.cfg.transition.mode = m;
                self.cfg_dirty = true;
                Ok(format!("Transition: {}", m.label()))
            }
            Action::Record(t) => {
                if let Some(waiting) = self.change_waiting_record(&t) {
                    return Ok(if waiting { "Recording starts when the last one is saved".into() } else { "Recording won't start".into() });
                }
                let now = self.engine.as_ref().is_some_and(|e| e.is_recording());
                let want = toggle(&t, now);
                if want && !now && self.cfg.ui.check_before_start {
                    // Controllers get the same pre-show check as the button.
                    if check_afresh(self.precheck.as_ref().map(|p| p.then), Then::Record)? {
                        self.start_precheck(Some(Then::Record));
                    }
                    return Ok("Running the pre-show check on the computer".into());
                }
                if want != now {
                    let e = self.engine.as_ref().ok_or(NOT_RUNNING)?;
                    if want {
                        if e.record_when_saved().map_err(|e| format!("{e:#}"))? {
                            return Ok("Recording starts when the last one is saved".into());
                        }
                        self.warn_fat_drive();
                    } else {
                        e.stop_recording();
                    }
                }
                Ok(if want { "Recording".into() } else { "Stopped recording".into() })
            }
            Action::Live(t) => {
                let now = self.engine.as_ref().is_some_and(|e| e.is_streaming());
                let want = toggle(&t, now);
                if want && !now && self.cfg.ui.check_before_start && self.cfg.streaming.destinations.iter().any(|d| d.enabled) {
                    if check_afresh(self.precheck.as_ref().map(|p| p.then), Then::Live)? {
                        self.start_precheck(Some(Then::Live));
                    }
                    return Ok("Running the pre-show check on the computer".into());
                }
                if want != now {
                    let e = self.engine.as_ref().ok_or(NOT_RUNNING)?;
                    if want {
                        e.start_stream().map_err(|e| format!("{e:#}"))?;
                    } else {
                        e.stop_stream();
                    }
                }
                Ok(if want { "Live".into() } else { "Stream ended".into() })
            }
            Action::Marker(name) => self.add_marker(name),
            Action::Auto(t) => {
                let on = toggle(&t, self.auto_on());
                self.set_auto(on);
                Ok(format!("Auto-switching {}", if on { "on" } else { "off" }))
            }
            Action::Graphic(t, tg) => {
                let names: Vec<String> = self.cfg.graphics.iter().map(|g| g.name.clone()).collect();
                let i = t.find(&names).ok_or("there's no such graphic")?;
                let now = self.engine.as_ref().is_some_and(|e| e.graphics.is_visible(i));
                let on = toggle(&tg, now);
                self.toggle_graphic(i, Some(on));
                Ok(format!("{} {}", names[i], if on { "on" } else { "off" }))
            }
            Action::Rotation(t, tg) => {
                let e = self.engine.as_ref().ok_or(NOT_RUNNING)?;
                let (name, on) = e.rotations.set(&self.cfg.rotations, &t, tg, &e.graphics)?;
                Ok(format!("{name} {}", if on { "started" } else { "stopped" }))
            }
            Action::Audio(t, tg) => {
                let names: Vec<String> = self.cfg.audio.iter().map(|a| a.name.clone()).collect();
                let i = t.find(&names).ok_or("there's no such audio input")?;
                let now = self.engine.as_ref().is_some_and(|e| e.is_on(i));
                let on = toggle(&tg, now);
                self.set_input_on(i, on);
                Ok(format!("{} {}", names[i], if on { "on" } else { "off" }))
            }
            Action::Gain(t, db) => {
                let names: Vec<String> = self.cfg.audio.iter().map(|a| a.name.clone()).collect();
                let i = t.find(&names).ok_or("there's no such audio input")?;
                if let Some(e) = &self.engine {
                    e.set_gain(i, db);
                }
                self.cfg.audio[i].gain_db = db;
                self.cfg_dirty = true;
                Ok(format!("{} {db:+.1} dB", names[i]))
            }
            Action::Captions(t) => {
                let c = self.engine.as_ref().and_then(|e| e.captions()).ok_or("live captions are off (Graphics › Captions)")?;
                let on = toggle(&t, c.showing());
                c.set_showing(on);
                Ok(format!("Captions {}", if on { "on" } else { "off" }))
            }
            Action::Source(t) => {
                let names: Vec<String> = self.cfg.sources.iter().map(|s| s.name.clone()).collect();
                let i = t.find(&names).ok_or("there's no such source")?;
                self.show_source(i, false);
                Ok(format!("{} full screen", names[i]))
            }
            Action::PreviewSource(t) => {
                let names: Vec<String> = self.cfg.sources.iter().map(|s| s.name.clone()).collect();
                let i = t.find(&names).ok_or("there's no such source")?;
                let scene = self.full_screen_scene(i).map(|k| self.scenes[k].clone()).unwrap_or_else(|| self.source_scene(i));
                if let Some(e) = &self.engine {
                    // As from a scene button: only sources that exist.
                    let mut p = scene.clone();
                    p.retain_sources(e.sources.len());
                    e.switcher.set_preview(Some(p));
                    (self.waker)();
                }
                Ok(format!("{} in preview", scene.name))
            }
            Action::Pad(t, cmd) => {
                let e = self.engine.as_ref().ok_or(NOT_RUNNING)?;
                let names = e.pads.names();
                let i = t.find(&names).ok_or("there's no such pad")?;
                match cmd {
                    control::PadCmd::Press => e.pads.press(i).map(|on| format!("{} {}", names[i], if on { "playing" } else { "stopped" })),
                    control::PadCmd::Play => e.pads.play(i).map(|_| format!("{} playing", names[i])),
                    control::PadCmd::Stop => {
                        e.pads.stop(i);
                        Ok(format!("{} stopped", names[i]))
                    }
                    control::PadCmd::Release => {
                        e.pads.release(i);
                        Ok("OK".into())
                    }
                }
            }
            Action::PadsStop => {
                let e = self.engine.as_ref().ok_or(NOT_RUNNING)?;
                e.pads.stop_all();
                Ok("Pads stopped".into())
            }
            Action::Talkback(t) => {
                let e = self.engine.as_ref().ok_or(NOT_RUNNING)?;
                if e.mix.talkback_input().is_none() {
                    return Err("there's no talkback mic (Sound › Other › Headphones & talkback)".into());
                }
                let on = toggle(&t, e.talkback());
                e.set_talkback(on);
                Ok(format!("Talkback {}", if on { "on" } else { "off" }))
            }
            Action::Syrinscape(cmd) => {
                use control::syrinscape::SyrinCmd;
                if !self.cfg.syrinscape.enabled {
                    return Err("Syrinscape control is off (Sound › Syrinscape)".into());
                }
                let buttons = self.cfg.syrinscape.buttons.clone();
                let names: Vec<String> = buttons.iter().map(|b| b.name.clone()).collect();
                let s = &self.syrinscape;
                match cmd {
                    SyrinCmd::Button(t) => s.press(&buttons[t.find(&names).ok_or("there's no such Syrinscape button")?]),
                    SyrinCmd::StopButton(t) => {
                        let b = &buttons[t.find(&names).ok_or("there's no such Syrinscape button")?];
                        s.stop(b.kind, b.id).map(|_| format!("Syrinscape: stopped {}", b.name))
                    }
                    SyrinCmd::Play(k, id) => s.play(k, id).map(|_| "Syrinscape: playing".into()),
                    SyrinCmd::Stop(k, id) => s.stop(k, id).map(|_| "Syrinscape: stopped".into()),
                    SyrinCmd::StopAll => s.stop_all().map(|_| "Syrinscape: stopped everything".into()),
                    SyrinCmd::Volume(v) => s.set_volume(v).map(|_| format!("Syrinscape volume {:.0}%", v * 100.0)),
                }
            }
            Action::Clip(secs) => {
                let e = self.engine.as_ref().ok_or(NOT_RUNNING)?;
                e.save_clip(secs).map(|n| format!("Saving {n}")).map_err(|e| format!("{e:#}"))
            }
            Action::Timer(t, cmd) => {
                use crate::config::GraphicKind;
                let names: Vec<String> = self.cfg.graphics.iter().map(|g| g.name.clone()).collect();
                let i = t.find(&names).ok_or("there's no such clock")?;
                let g = &self.cfg.graphics[i];
                if g.kind != GraphicKind::Clock || !g.clock.is_timer() {
                    return Err(format!("{} isn't a countdown or stopwatch", g.name));
                }
                let name = g.name.clone();
                let e = self.engine.as_ref().ok_or(NOT_RUNNING)?;
                let timers = &e.graphics.timers;
                let what = match cmd {
                    control::TimerCmd::Start => {
                        timers.start(&name);
                        "running"
                    }
                    control::TimerCmd::Pause => {
                        timers.pause(&name);
                        "paused"
                    }
                    control::TimerCmd::Toggle => {
                        if timers.toggle(&name) {
                            "running"
                        } else {
                            "paused"
                        }
                    }
                    control::TimerCmd::Reset => {
                        timers.reset(&name);
                        "reset"
                    }
                    control::TimerCmd::Stop => {
                        timers.stop(&name);
                        "stopped"
                    }
                };
                Ok(format!("{name} {what}"))
            }
            Action::Rundown(cmd) => {
                let segs = &self.cfg.rundown.segments;
                if segs.is_empty() {
                    return Err("the rundown is empty (More › Show tools › Rundown)".into());
                }
                let to = self.rundown.target(&cmd, segs).ok_or_else(|| match cmd {
                    control::rundown::RundownCmd::Next => "that was the last segment".to_string(),
                    control::rundown::RundownCmd::Previous => "that's the first segment".to_string(),
                    control::rundown::RundownCmd::Stop => "the rundown isn't running".to_string(),
                    _ => "there's no such segment".to_string(),
                })?;
                self.go_segment(to);
                Ok(match to {
                    Some(i) => format!("Segment {}: {}", i + 1, self.cfg.rundown.segments.get(i).map(|s| s.name.as_str()).unwrap_or("")),
                    None => "Rundown stopped".into(),
                })
            }
            Action::Media(t, cmd) => {
                let names: Vec<String> = self.cfg.sources.iter().map(|s| s.name.clone()).collect();
                let i = t.find(&names).ok_or("there's no such source")?;
                let p = self.engine.as_ref().and_then(|e| e.player(i)).ok_or("that source isn't a media player")?;
                p.send(match cmd {
                    MediaCmd::Play => PlayerCmd::Play,
                    MediaCmd::Pause => PlayerCmd::Pause,
                    MediaCmd::Toggle => PlayerCmd::TogglePause,
                    MediaCmd::Restart => PlayerCmd::Restart,
                    MediaCmd::Next => PlayerCmd::Next,
                    MediaCmd::Previous => PlayerCmd::Previous,
                });
                Ok("OK".into())
            }
            Action::Ftb(t) => {
                let e = self.engine.as_ref().ok_or(NOT_RUNNING)?;
                let on = toggle(&t, e.is_black());
                e.fade_to_black(Some(on));
                Ok(if on { "Fading to black" } else { "Fading up" }.into())
            }
            Action::Ptz(cam, cmd) => self.run_ptz(cam, cmd),
            Action::Replay(cmd) => self.run_replay(cmd),
            Action::Macro(m) => self.run_macro(m),
            Action::Wait(s) => Ok(format!("Waited {s} s")),
            Action::VirtualCamera(t) => {
                if !crate::platform::vcam::available() {
                    return Err(crate::platform::vcam::missing_note().into());
                }
                let e = self.engine.as_ref().ok_or(NOT_RUNNING)?;
                let on = toggle(&t, e.virtual_camera_on());
                if on && !e.virtual_camera_on() && !crate::platform::vcam::installed() {
                    return Err("the virtual camera isn't installed yet (Record & stream › Screens & virtual camera)".into());
                }
                e.set_virtual_camera(on).map_err(|e| format!("virtual camera: {e:#}"))?;
                Ok(format!("Virtual camera {}", if on { "on" } else { "off" }))
            }
            Action::SecondScreen(t) => {
                let on = toggle(&t, self.cfg.display.output != DisplayOutput::Off);
                self.set_second_screen(on);
                Ok(format!("Second screen {}", if on { "on" } else { "off" }))
            }
            Action::Prompter(cmd) => self.run_prompter(cmd),
            Action::Comment(cmd) => self.run_comment(cmd),
        }
    }

    /// Move the rundown to segment `to` (None: stop): its scene, cues,
    /// clock and marker.
    fn go_segment(&mut self, to: Option<usize>) {
        self.rundown.go(to);
        let seg = to.and_then(|i| self.cfg.rundown.segments.get(i).cloned());
        if let Some(e) = &self.engine {
            e.graphics.timers.set_segment(seg.as_ref().map(|s| (s.name.clone(), s.seconds)));
        }
        let Some(seg) = seg else { return };
        if !seg.scene.trim().is_empty() {
            match self.scenes.iter().position(|s| s.name.eq_ignore_ascii_case(seg.scene.trim())) {
                Some(i) => {
                    let s = self.scenes[i].clone();
                    self.take_scene(&s, false);
                }
                None => self.toast(format!("{}: there's no scene called \"{}\"", seg.name, seg.scene), true),
            }
        }
        self.run_cues(&seg.cues);
        if let Some(i) = to {
            self.prompter_to_segment(i);
        }
        if self.cfg.rundown.markers && self.engine.as_ref().is_some_and(|e| e.is_recording()) {
            let _ = self.add_marker(Some(seg.name.clone()));
        }
    }

    fn handle_requests(&mut self) {
        while let Ok(r) = self.requests_rx.try_recv() {
            if r.too_late(Instant::now()) {
                // (Its sender has given up, or is about to: it was told
                // Cutaway didn't answer, so it's left undone.)
                self.log(LogLevel::Info, format!("\"{}\" from a controller came while Cutaway was busy, so it wasn't done", r.action.describe()));
                if let Some(reply) = r.reply {
                    let _ = reply.send(Err("Cutaway was busy, so this wasn't done: try again".into()));
                }
                continue;
            }
            let result = self.run_action(r.action);
            // What couldn't be done shows here too, whoever asked (the phone,
            // a Stream Deck key, MIDI): the person at the laptop needs to
            // know REC didn't start, not only the key that was pressed.
            if let Err(e) = &result {
                self.toast(format!("Couldn't do what a controller asked: {e}"), true);
            }
            if let Some(reply) = r.reply {
                let _ = reply.send(result);
            }
        }
    }

    /// What's on air and in preview, for the desk's own tiles.
    fn tally(&self) -> control::state::Tally {
        let live = self.live_scene().map(|s| s.sources()).unwrap_or_default();
        let preview = self.engine.as_ref().and_then(|e| e.switcher.preview()).map(|p| p.sources()).unwrap_or_default();
        control::state::Tally::new(&live, &preview, &self.cfg.sources)
    }

    /// The show as controllers see it.
    fn show_state(&self) -> Option<ShowState> {
        let e = self.engine.as_ref()?;
        // One level per input, as the desk's meters show it (numbers audit #4).
        let levels = e.input_levels();
        let live = e.switcher.live();
        let preview = e.switcher.preview();
        let tally = control::state::Tally::new(&live.sources(), &preview.as_ref().map(|p| p.sources()).unwrap_or_default(), &self.cfg.sources);
        let st = e.status.lock_ok();
        let rec_seconds = match &st.rec {
            RecState::Recording { since, .. } => control::state::whole_seconds(since.elapsed().as_secs_f64()),
            _ => 0.0,
        };
        let saving = match &st.rec {
            RecState::Finalizing { done, .. } => Some(crate::control::state::SavingState { step: st.rec.saving_line(st.rec_next.then_some(NEXT_RECORDS)).unwrap_or_default(), percent: (done * 100.0).round().clamp(0.0, 100.0) as u32 }),
            _ => None,
        };
        // The same LIVE time as the desk's: from the first destination really live.
        let live_seconds = control::state::whole_seconds(st.stream.live_seconds());
        let mut problems = st.health.problems();
        // Still there until a new take starts (poll_status takes the flag itself).
        let rec_since = match &st.rec {
            RecState::Recording { since, .. } => Some(*since),
            _ => None,
        };
        let rec_problem = self.rec_problem.as_ref().filter(|(_, at)| rec_since.is_none_or(|s| s < *at));
        if st.rec_failed.is_some() || rec_problem.is_some() {
            problems.push(match rec_problem {
                Some((f, _)) => format!("recording problem: {f}"),
                None => "recording problem".into(),
            });
        }
        let disk = st.disk.as_ref().map(|d| d.describe()).unwrap_or_default();
        let disk_left = st.disk.as_ref().and_then(|d| d.seconds_left()).map(crate::engine::health::fmt_left).unwrap_or_default();
        let stream = show::StreamState::from_status(&st.stream, e.is_streaming());
        let markers = st.markers;
        drop(st);
        Some(ShowState {
            saving,
            version: env!("CARGO_PKG_VERSION").into(),
            show_name: self.cfg.ui.profile.clone(),
            stream,
            disk_left,
            precheck: self.precheck.as_ref().map(|pc| {
                let worst = precheck::worst(&pc.items);
                let word = |l: Level| match l {
                    Level::Note | Level::Ok => "ok",
                    Level::Warn => "warn",
                    Level::Fail => "fail",
                };
                show::PrecheckState {
                    then: match pc.then {
                        Some(Then::Record) => "record",
                        Some(Then::Live) => "live",
                        None => "",
                    }
                    .into(),
                    verdict: precheck_verdict(&pc.items, pc.waiting == 0, pc.then.is_some()).0,
                    level: word(worst).into(),
                    waiting: pc.waiting,
                    items: pc.items.iter().filter(|i| i.level > Level::Ok).map(|i| show::CheckLine { level: word(i.level).into(), what: i.what.clone(), detail: i.detail.clone() }).collect(),
                }
            }),
            recording: e.is_recording(),
            rec_seconds,
            live: e.is_streaming(),
            live_seconds,
            program: live.name.clone(),
            preview: preview.as_ref().map(|p| p.name.clone()),
            preview_mode: self.cfg.transition.preview_mode,
            marker_labels: self.cfg.remote.marker_labels(),
            transition: self.cfg.transition.mode.name().into(),
            auto: e.auto_switch_enabled(),
            captions: e.captions().is_some_and(|c| c.showing()),
            captions_available: e.captions().is_some(),
            vcam: e.virtual_camera_on(),
            vcam_available: crate::platform::vcam::available(),
            screen: self.cfg.display.output != DisplayOutput::Off,
            caption_text: e.captions().map(|c| c.text()).unwrap_or_default(),
            markers,
            scenes: self
                .scenes
                .iter()
                .map(|s| show::SceneState { name: s.name.clone(), program: s.name == live.name, preview: preview.as_ref().is_some_and(|p| p.name == s.name) })
                .collect(),
            sources: e.sources.iter().enumerate().map(|(i, s)| show::SourceState { name: s.name.clone(), tally: tally.of(i).into(), offline: e.source_offline(i) }).collect(),
            graphics: e.graphics.list().into_iter().enumerate().map(|(i, (name, on, _))| show::GraphicState { name, on, names: self.cfg.graphics.get(i).is_some_and(|g| g.follow) }).collect(),
            rotations: e.rotations.list().into_iter().map(|r| show::RotationState { name: r.name, running: r.running, showing: r.showing }).collect(),
            inputs: e
                .audio
                .iter()
                .enumerate()
                .map(|(i, a)| show::InputState {
                    name: a.name.clone(),
                    on: e.is_on(i),
                    level: (levels.get(i).copied().flatten().unwrap_or(-120.0) * 2.0).round() / 2.0,
                    gain_db: self.cfg.audio.get(i).map(|c| c.gain_db).unwrap_or(0.0),
                })
                .collect(),
            players: (0..e.sources.len())
                .filter_map(|i| {
                    let p = e.player(i)?;
                    let s = p.state.lock_ok().clone();
                    Some(show::PlayerState {
                        name: e.sources[i].name.clone(),
                        source: i + 1,
                        playing: s.playing,
                        item: s.items.get(s.index).cloned().unwrap_or_default(),
                        position: control::state::whole_seconds(s.position as f64 / 1e9),
                        duration: s.duration as f64 / 1e9,
                    })
                })
                .collect(),
            disk,
            problems,
            pads: e.pads.state().into_iter().map(|p| show::PadInfo { name: p.name, color: p.color, playing: p.playing, progress: control::state::percent_step(p.progress), remaining: control::state::tenths_up(p.remaining) }).collect(),
            syrinscape: if self.cfg.syrinscape.enabled {
                self.cfg
                    .syrinscape
                    .buttons
                    .iter()
                    .map(|b| show::SyrinInfo { name: b.name.clone(), kind: format!("{:?}", b.kind).to_lowercase(), playing: self.syrinscape.is_playing(b) })
                    .collect()
            } else {
                Vec::new()
            },
            talkback: e.talkback(),
            talkback_available: e.mix.talkback_input().is_some(),
            clip_seconds: self.cfg.output.clip_seconds,
            black: e.is_black(),
            prompter: (!self.prompter.script.trim().is_empty()).then(|| show::PrompterState {
                version: self.prompter.version,
                playing: self.prompter.playing,
                // Rounded so a rolling prompter doesn't publish every frame.
                position: (self.prompter.pos * 2.0).round() / 2.0,
                speed: production::chars_per_second(self.prompter.wpm),
                words_per_minute: self.prompter.wpm,
                mirror: self.cfg.prompter.mirror,
                text_size: self.cfg.prompter.text_size,
                text_color: self.cfg.prompter.text_color.clone(),
                background: self.cfg.prompter.background.clone(),
            }),
            macros: self.cfg.macros.iter().map(|m| show::MacroInfo { name: m.name.clone(), color: m.color.clone() }).collect(),
            replaying: e.replay.playing(),
            ptz: self
                .cfg
                .sources
                .iter()
                .enumerate()
                .filter(|(_, s)| s.has_ptz())
                .map(|(i, s)| show::PtzState {
                    name: s.name.clone(),
                    source: i + 1,
                    presets: s.ptz.preset_names(),
                })
                .collect(),
            comments: self.chat.as_ref().map(|c| {
                let messages = c.messages();
                show::CommentsState {
                    showing: self.comment_on.is_some(),
                    waiting: messages.iter().filter(|m| m.id > self.comment_cursor).count(),
                    recent: messages
                        .iter()
                        .rev()
                        .take(15)
                        .rev()
                        .map(|m| show::CommentInfo { id: m.id, author: m.author.clone(), text: m.text.clone(), platform: m.platform.name().into(), showing: self.comment_on == Some(m.id), new: m.id > self.comment_cursor })
                        .collect(),
                }
            }),
            guests: if self.cfg.guests.enabled {
                crate::engine::guests::hub()
                    .guests()
                    .into_iter()
                    .map(|g| show::GuestState {
                        source: e.sources.iter().position(|s| s.name == g.source).map(|i| i + 1).unwrap_or(0),
                        name: g.source,
                        kind: if g.screen { "screen" } else if g.camera { "phone" } else { "guest" }.into(),
                        id: show::spot_mark(&g.id),
                        guest_name: g.guest_name,
                        connected: g.connected,
                        connecting: g.connecting,
                    })
                    .collect()
            } else {
                Vec::new()
            },
            clocks: e
                .graphics
                .list()
                .into_iter()
                .enumerate()
                .filter_map(|(i, (name, on, _))| {
                    let (text, over) = e.graphics.clock_text(i)?;
                    let timer = self.cfg.graphics.get(i).is_some_and(|g| g.clock.is_timer());
                    let running = timer && e.graphics.timers.running(&name);
                    Some(show::ClockState { name, text, on, timer, running, over })
                })
                .collect(),
            rundown: (!self.cfg.rundown.segments.is_empty()).then(|| {
                let st = self.rundown.status(&self.cfg.rundown.segments);
                let (left, over) = if st.index.is_some() { panels::left_text(st.elapsed, st.planned) } else { (String::new(), false) };
                show::RundownState {
                    number: st.index.map(|i| (i + 1).min(st.count)).unwrap_or(0),
                    count: st.count,
                    name: st.name.clone(),
                    next: st.next.clone(),
                    elapsed: control::state::whole_seconds(st.elapsed),
                    planned: st.planned,
                    left,
                    over,
                    drift: st.drift.round(),
                    drift_text: show::RundownState::drift_words(st.drift),
                }
            }),
        })
    }

    /// State for the phone remote, Stream Deck, tally lights, OSC and MIDI.
    fn publish_state(&mut self) {
        if self.last_publish.elapsed() < Duration::from_millis(150) {
            return;
        }
        // Nobody to tell: the remote has no phone, deck or page asking (it
        // is built on the spot when one does), and OSC and MIDI are off.
        let remote_wanted = self.remote.is_some() && self.remote_shared.wanted();
        if !remote_wanted && self.osc.is_none() && self.midi.is_none() {
            return;
        }
        self.last_publish = Instant::now();
        let Some(state) = self.show_state() else { return };
        if remote_wanted {
            if let Some(e) = &self.engine {
                let bg = crate::config::parse_color(&self.cfg.program.background_color).unwrap_or(0x10131a);
                *self.remote_shared.keys.lock_ok() = control::keys::KeySources {
                    canvas: e.info.canvas,
                    background: [(bg >> 16) as u8, (bg >> 8) as u8, bg as u8],
                    scenes: self.scenes.clone(),
                    previews: e.sources.iter().map(|s| s.preview.clone()).collect(),
                };
            }
            self.remote_shared.publish(&state);
        }
        if let Some(o) = &mut self.osc {
            o.feedback(&state);
        }
        // MIDI pad lights.
        if let Some(m) = &mut self.midi {
            let scene_names: Vec<String> = state.scenes.iter().map(|s| s.name.clone()).collect();
            let gnames: Vec<String> = state.graphics.iter().map(|g| g.name.clone()).collect();
            let anames: Vec<String> = state.inputs.iter().map(|a| a.name.clone()).collect();
            let snames: Vec<String> = state.sources.iter().map(|a| a.name.clone()).collect();
            let lit = |b: bool| if b { 127 } else { 0 };
            let mut lights = Vec::new();
            for map in &self.cfg.midi.mappings {
                let Some(msg) = midi::Msg::parse(&map.message) else { continue };
                let Ok(action) = Action::parse(&map.action) else { continue };
                let value = match &action {
                    Action::Scene(t) | Action::CutTo(t) | Action::Preview(t) | Action::Press(t) => match t.find(&scene_names).map(|i| &state.scenes[i]) {
                        Some(sc) if sc.program => 127,
                        Some(sc) if sc.preview => 32,
                        _ => 0,
                    },
                    Action::Source(t) | Action::PreviewSource(t) => match t.find(&snames).map(|i| state.tally(i)) {
                        Some("program") => 127,
                        Some("preview") => 32,
                        _ => 0,
                    },
                    Action::Record(_) => lit(state.recording),
                    Action::Live(_) => lit(state.live),
                    Action::PreviewMode(_) => lit(state.preview_mode),
                    Action::Auto(_) => lit(state.auto),
                    Action::Graphic(t, _) => lit(t.find(&gnames).is_some_and(|i| state.graphics[i].on)),
                    Action::Rotation(t, _) => {
                        let names: Vec<String> = state.rotations.iter().map(|r| r.name.clone()).collect();
                        lit(t.find(&names).is_some_and(|i| state.rotations[i].running))
                    }
                    Action::Audio(t, _) => lit(t.find(&anames).is_some_and(|i| state.inputs[i].on)),
                    Action::Transition(mode) => lit(state.transition == mode.name()),
                    Action::Captions(_) => lit(state.captions),
                    Action::VirtualCamera(_) => lit(state.vcam),
                    Action::SecondScreen(_) => lit(state.screen),
                    Action::Pad(t, _) => {
                        let names: Vec<String> = state.pads.iter().map(|p| p.name.clone()).collect();
                        lit(t.find(&names).is_some_and(|i| state.pads[i].playing))
                    }
                    Action::Talkback(_) => lit(state.talkback),
                    Action::Syrinscape(control::syrinscape::SyrinCmd::Button(t)) => {
                        let names: Vec<String> = state.syrinscape.iter().map(|b| b.name.clone()).collect();
                        lit(t.find(&names).is_some_and(|i| state.syrinscape[i].playing))
                    }
                    Action::Timer(t, _) => {
                        // Timers are named by graphic (number or name).
                        let name = t.find(&gnames).map(|i| gnames[i].clone());
                        lit(state.clocks.iter().any(|c| Some(&c.name) == name.as_ref() && c.running))
                    }
                    _ => continue,
                };
                lights.push((msg, value));
            }
            m.feedback(&lights);
        }
    }

    // ---- keys ------------------------------------------------------------------------

    /// Held keys and buttons nobody would see let go: every window minimised
    /// or hidden (`ui`, and so `handle_keys`, doesn't run then), or the page
    /// with the button on it gone.
    fn let_go_unseen(&mut self, ctx: &egui::Context) {
        if !self.held_keys.is_empty() && ctx.input(|i| i.raw.viewports.values().all(|v| v.visible() == Some(false))) {
            for (_, a) in std::mem::take(&mut self.held_keys) {
                self.act(a);
            }
        }
        if !self.on_show() {
            if std::mem::take(&mut self.talk_held) {
                self.act(Action::Talkback(Toggle::Off));
            }
            if self.ptz_drive.take().is_some() | self.ptz_zoom.take().is_some() {
                self.act(Action::Ptz(control::Target::Index(self.ptz_cam), control::PtzCmd::Stop));
            }
            if let Some(i) = self.pad_held.take() {
                self.act(Action::Pad(control::Target::Index(i), control::PadCmd::Release));
            }
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        // Let go of held shortcuts (talkback, sound pads), even if a window
        // opened while the key was down.
        // (Keys typed on the second screen count as typed here: it opens
        // with the keyboard, and keeps only F, Esc and Cmd/Ctrl+W.)
        let from_output = std::mem::take(&mut self.output_keys);
        let mut ups: Vec<Key> = ctx.input(|i| i.events.iter().chain(&from_output).filter_map(|e| if let egui::Event::Key { key, physical_key, pressed: false, .. } = e { Some(shortcuts::held_place(*key, *physical_key)) } else { None }).collect());
        // The window losing focus (another app, ⌘Tab) never sends the key's
        // release: let go of everything held then.
        if ctx.input(|i| i.events.iter().chain(&from_output).any(|e| matches!(e, egui::Event::WindowFocused(false)))) {
            ups.extend(self.held_keys.iter().map(|(k, _)| *k));
        }
        // (One pressed and let go, or the focus lost, since the last frame: see below.)
        let since: Vec<egui::Event> = ctx.input(|i| i.events.iter().chain(&from_output).filter(|e| matches!(e, egui::Event::Key { .. } | egui::Event::WindowFocused(false))).cloned().collect());
        for k in ups {
            let (go, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.held_keys).into_iter().partition(|(h, _)| *h == k);
            self.held_keys = keep;
            for (_, a) in go {
                self.act(a);
            }
        }
        // (Settings lets them through after a click outside it, while the
        // pointer's away from it.)
        // (An area page's settings let them through, except while one of
        // its questions is up or it's waiting for a key.)
        if self.keymap.as_ref().is_none_or(|(c, _)| *c != self.cfg.keys) {
            self.keymap = Some((self.cfg.keys.clone(), Keymap::new(&self.cfg.keys)));
        }
        // ⌘K works even while typing; the search box keeps the rest.
        self.search_key(ctx);
        // (Tab onto a button isn't typing: the show keys carry on. A menu
        // that's open has them all.)
        let focus = deskkeys::focus(ctx, &mut self.focus_seen);
        let desk_busy = matches!(focus, deskkeys::Focus::Typing | deskkeys::Focus::Menu) || self.asking();
        if self.leaving.is_some() || (desk_busy && from_output.is_empty()) {
            return;
        }
        // Keys typed on the second screen are for the show, whatever's open
        // at the desk, where the operator may not even see it: only the
        // desk's own keys are left for that.
        let desks_own = desk_busy.then(|| ctx.input_mut(|i| std::mem::take(&mut i.events)));
        let (asking, on_output) = (self.asking(), !from_output.is_empty());
        self.show_keys(ctx, focus, from_output);
        if let Some(events) = desks_own {
            ctx.input_mut(|i| i.events = events);
        }
        // One of them opened a question or a box at the desk (Record's "Stop
        // recording?", a marker's name): what's typed next is for that.
        if on_output && !asking && self.asking() {
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
        }
        // A key that went down and up again before this frame, or went down
        // just before the window lost the keyboard, isn't held any more.
        let gone = |k: Key| {
            let is = |e: &egui::Event, down: bool| matches!(e, egui::Event::Key { key, physical_key, pressed, .. } if *pressed == down && shortcuts::held_place(*key, *physical_key) == k);
            since.iter().rposition(|e| is(e, true)).is_some_and(|at| since[at..].iter().any(|e| is(e, false) || matches!(e, egui::Event::WindowFocused(false))))
        };
        let (go, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut self.held_keys).into_iter().partition(|(k, _)| gone(*k));
        self.held_keys = keep;
        for (_, a) in go {
            self.act(a);
        }
    }

    /// Whether a question, a box or the search is open at the desk.
    fn asking(&self) -> bool {
        self.search_open() || self.settings.as_ref().is_some_and(|s| s.busy()) || self.title_edit.is_some() || self.marker_name.is_some() || self.confirm.is_some() || self.precheck.is_some() || self.sync.is_some()
    }

    /// The keys that are the show's: those pressed at the desk, and
    /// `from_output`, those typed on the second screen.
    fn show_keys(&mut self, ctx: &egui::Context, focus: deskkeys::Focus, mut from_output: Vec<egui::Event>) {
        // Edit layout: Tab picks the next frame, the arrow keys move and size
        // the one that's picked, and Backspace or Delete takes it out.
        let on_control = focus == deskkeys::Focus::Control;
        self.edit_remove(ctx, &mut from_output);
        if !on_control {
            self.edit_tab(ctx, &mut from_output);
            self.edit_nudge(ctx, &mut from_output);
        }
        // (Esc out of a box only stops the typing: it isn't a show key too.)
        let was_typing = self.was_typing;
        let ends_typing = |e: &egui::Event| was_typing && matches!(e, egui::Event::Key { key: Key::Escape, pressed: true, modifiers, .. } if modifiers.is_none());
        let downs: Vec<(KeyCombo, Option<Key>, bool, bool)> = ctx.input(|i| {
            i.events
                .iter()
                .filter(|e| !ends_typing(e))
                .map(|e| (e, true))
                .chain(from_output.iter().map(|e| (e, false)))
                .filter_map(|(e, here)| match e {
                    // (Control on a Mac isn't ⌘, so it's left to the system.)
                    egui::Event::Key { key, physical_key, pressed: true, repeat, modifiers } if !(modifiers.ctrl && !modifiers.command) => Some((KeyCombo::new(*key, *modifiers), *physical_key, *repeat, here)),
                    _ => None,
                })
                .collect()
        });
        for (combo, physical, repeat, here) in downs {
            // Shift held with a plain key that has nothing of its own on
            // Shift does what the key does (as it always has: Shift+Space
            // still takes).
            let binding = self.keymap.as_ref().and_then(|(_, m)| {
                m.find(combo).or_else(|| (combo.shift && !combo.command && !combo.alt && !combo.is_numbered()).then(|| m.find(KeyCombo { shift: false, ..combo })).flatten()).cloned()
            });
            if on_control && here {
                let own = self.keymap.as_ref().is_some_and(|(_, m)| m.find(combo).is_some());
                let whose = deskkeys::whose(combo, (binding.as_ref(), own), self.on_show(), self.preview_mode());
                if whose == deskkeys::Whose::Control {
                    continue;
                }
                // (Taken here, or the button would be pressed as well.)
                ctx.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Key { key, pressed: true, .. } if *key == combo.key)));
                if whose == deskkeys::Whose::Nobodys {
                    continue;
                }
            }
            // (From the second screen, with a question already up at the desk:
            // pressing Record or Live again isn't the answer to it.)
            let question = self.confirm.is_some() || self.precheck.is_some();
            let waits = match &binding {
                Some(Binding::Builtin(Builtin::Record)) => question,
                Some(Binding::Builtin(Builtin::Search)) => self.asking() && !self.search_open(),
                Some(Binding::Command(c)) => question && matches!(Action::parse(c), Ok(Action::Record(_) | Action::Live(_))),
                _ => false,
            };
            if waits {
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
                continue;
            }
            match binding {
                // Only undo and redo repeat while the key is held.
                Some(Binding::Builtin(b)) if !repeat || matches!(b, Builtin::Undo | Builtin::Redo) => self.run_builtin(ctx, b, shortcuts::held_place(combo.key, physical)),
                Some(Binding::Command(c)) if !repeat => {
                    match Action::parse(&c) {
                        Ok(a) => {
                            self.run_key_command(a);
                            if let Some(up) = shortcuts::release_of(&c) {
                                self.held_keys.push((shortcuts::held_place(combo.key, physical), up));
                            }
                        }
                        Err(e) => self.toast(e, true),
                    }
                }
                Some(_) => {}
                // ⌘1–⌘7 to the areas, Esc back to Show (unless given to something else).
                // (Esc in one of a frame's boxes only gives up what was typed.)
                None if !repeat && self.shell_key(combo, egui::Popup::is_any_open(ctx) || typing_a_measure(ctx)) => {}
                // (By the key's place: Shift+1 types "!".)
                None if !repeat => self.numbered_key(shortcuts::numbered_combo(combo, physical), physical),
                None => {}
            }
        }
    }

    /// Edit layout: Tab picks the next frame of the scene, Shift+Tab the one
    /// before, without the mouse. (Not while typing in a box or with a menu
    /// open: there Tab does what it always does.)
    fn edit_tab(&mut self, ctx: &egui::Context, from_output: &mut Vec<egui::Event>) {
        if !self.edit_mode || !self.on_show() || (egui::Popup::is_any_open(ctx) && from_output.is_empty()) {
            return;
        }
        let Some(scene) = self.edit_target().filter(|s| !s.layers.is_empty()) else { return };
        let mut presses = Vec::new();
        let mut take = |e: &egui::Event| match e {
            egui::Event::Key { key: Key::Tab, pressed: true, modifiers, .. } if modifiers.is_none() || modifiers.shift_only() => {
                presses.push(modifiers.shift);
                false
            }
            _ => true,
        };
        ctx.input_mut(|inp| inp.events.retain(&mut take));
        from_output.retain(&mut take);
        if presses.is_empty() {
            return;
        }
        for back in presses {
            self.selected_layer = frames::next_frame(&scene.layers, self.selected_layer, back);
        }
        // (egui saw the key first, and would go to the next button with it.)
        ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
        ctx.request_repaint();
    }

    /// Edit layout: Backspace or Delete takes the picked frame out of the
    /// scene, as the Remove button does. With none picked, or with other keys
    /// held, it does nothing: it never switches the show here.
    fn edit_remove(&mut self, ctx: &egui::Context, from_output: &mut Vec<egui::Event>) {
        if !self.edit_mode || !self.on_show() {
            return;
        }
        let picked = self.edit_target().and_then(|s| Some((self.selected_layer.filter(|&i| i < s.layers.len())?, s)));
        let mut pressed = false;
        let mut take = |e: &egui::Event| {
            pressed |= deskkeys::removes_a_frame(e);
            !deskkeys::is_a_delete_key(e)
        };
        ctx.input_mut(|inp| inp.events.retain(&mut take));
        from_output.retain(&mut take);
        let Some((i, mut scene)) = picked.filter(|_| pressed) else { return };
        let gone = scene.layers.remove(i);
        let name = self.engine.as_ref().and_then(|e| e.sources.get(gone.source)).map(|s| s.name.clone()).unwrap_or_else(|| format!("Source {}", gone.source + 1));
        self.remember_edit(format!("Remove {name} from {}", scene.name));
        self.selected_layer = None;
        self.drag = None;
        self.apply_edit(scene);
        ctx.request_repaint();
    }

    /// Edit layout with a frame picked: the arrow keys move it a pixel of
    /// the program at a time (Shift: ten), with ⌘/Ctrl they make it bigger or
    /// smaller by as much, and with ✥ Move picture on or Alt/Option held
    /// they move its picture inside it instead. The keys are taken here, so
    /// whatever else they do waits until the editing's done.
    /// (`from_output`: keys typed on the second screen; its arrows are taken too.)
    fn edit_nudge(&mut self, ctx: &egui::Context, from_output: &mut Vec<egui::Event>) {
        if !self.edit_mode || !self.on_show() {
            return;
        }
        let Some(mut scene) = self.edit_target() else { return };
        let Some(i) = self.selected_layer.filter(|&i| i < scene.layers.len()) else { return };
        let is_arrow = |k: &Key| matches!(k, Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown);
        let mut v = Vec::new();
        let mut take = |e: &egui::Event| match e {
            egui::Event::Key { key, pressed: true, modifiers, .. } if is_arrow(key) && if modifiers.command { !modifiers.alt } else { !modifiers.ctrl } => {
                v.push((*key, *modifiers));
                false
            }
            _ => true,
        };
        ctx.input_mut(|inp| inp.events.retain(&mut take));
        from_output.retain(&mut take);
        let presses: Vec<(Key, egui::Modifiers)> = v;
        if presses.is_empty() {
            return;
        }
        let Some(engine) = &self.engine else { return };
        let canvas = engine.info.canvas;
        let source = scene.layers[i].source;
        let name = engine.sources.get(source).map(|s| s.name.clone()).unwrap_or_else(|| format!("Source {}", source + 1));
        let aspect = engine.sources.get(source).map(|s| s.size.0 as f32 / s.size.1.max(1) as f32).map(|a| self.cfg.sources.get(source).map(|c| c.look.cropped_aspect(a)).unwrap_or(a)).unwrap_or(16.0 / 9.0);
        let mut what = "Move";
        let before = scene.layers[i];
        for (key, m) in presses {
            let step = if m.shift { 10.0 } else { 1.0 };
            let (dx, dy) = match key {
                Key::ArrowLeft => (-step, 0.0),
                Key::ArrowRight => (step, 0.0),
                Key::ArrowUp => (0.0, -step),
                _ => (0.0, step),
            };
            let l = &mut scene.layers[i];
            let (part_x, part_y) = (dx / canvas.0.max(1) as f32, dy / canvas.1.max(1) as f32);
            if m.command {
                what = "Resize";
                l.resize(part_x, part_y);
            } else if self.pan_tool || m.alt {
                what = "Move the picture of";
                l.pan(dx, dy, canvas, aspect);
            } else {
                what = "Move";
                l.nudge(part_x, part_y);
            }
        }
        if scene.layers[i] == before {
            // As far as it goes, or a picture with no room to move: nothing to undo.
            return;
        }
        // (Presses close together are one step to undo.)
        self.remember_edit(format!("{what} {name}"));
        self.apply_edit(scene);
        ctx.request_repaint();
    }

    /// A command on one of your keys. Recording and going live take the same
    /// path as their buttons, so the checks and "are you sure?" still come up.
    fn run_key_command(&mut self, a: Action) {
        let flip = |t: &Toggle, now: bool| match t {
            Toggle::On => !now,
            Toggle::Off => now,
            Toggle::Toggle => true,
        };
        match &a {
            Action::Record(t) => {
                // (On while one is already waiting leaves it waiting.)
                if self.change_waiting_record(t).is_none() && flip(t, self.engine.as_ref().is_some_and(|e| e.is_recording())) {
                    self.toggle_record();
                }
            }
            Action::Live(t) => {
                if flip(t, self.engine.as_ref().is_some_and(|e| e.is_streaming())) {
                    self.toggle_stream();
                }
            }
            // (A double press takes once, as on Space.)
            Action::Take | Action::Cut if !self.double_press.counts("take", Instant::now()) => {}
            Action::Scene(_) | Action::CutTo(_) | Action::Press(_) if !self.double_press.counts(&format!("{a:?}"), Instant::now()) => {}
            _ => self.act(a),
        }
    }

    /// The key for a built-in shortcut ("Shift+M"), or `none` when it has none.
    fn key_label_or(&self, b: Builtin, none: &str) -> String {
        let label = match &self.keymap {
            Some((_, m)) => m.label_of(b),
            None => Keymap::new(&self.cfg.keys).label_of(b),
        };
        if label.is_empty() { none.to_string() } else { label }
    }

    /// " (M)": the key for a built-in shortcut, for a button's hover text
    /// ("" when it has none).
    fn key_hint(&self, b: Builtin) -> String {
        let label = match &self.keymap {
            Some((_, m)) => m.label_of(b),
            None => Keymap::new(&self.cfg.keys).label_of(b),
        };
        if label.is_empty() { label } else { format!(" ({label})") }
    }

    /// 1–9 and 0 (the tenth) take a scene (Shift cuts straight to it),
    /// Alt/Option + 1–9 and 0 show a graphic, F1–F12 play sound pads.
    fn numbered_key(&mut self, combo: KeyCombo, physical: Option<Key>) {
        if combo.command {
            return;
        }
        // 1–9, and 0 for the tenth.
        let digit = shortcuts::DIGITS.iter().position(|k| *k == combo.key).or((combo.key == shortcuts::TENTH).then_some(9));
        if let Some(i) = digit {
            match (combo.shift, combo.alt) {
                (_, false) => self.hand_press_scene(i, combo.shift),
                (false, true) => self.toggle_graphic(i, None),
                (true, true) => {}
            }
        } else if let Some(i) = shortcuts::PAD_KEYS.iter().position(|k| *k == combo.key) {
            if !combo.alt && !combo.shift && i < self.cfg.pads.len() {
                self.act(Action::Pad(control::Target::Index(i), control::PadCmd::Press));
                self.held_keys.push((shortcuts::held_place(combo.key, physical), Action::Pad(control::Target::Index(i), control::PadCmd::Release)));
            }
        }
    }

    fn run_builtin(&mut self, ctx: &egui::Context, b: Builtin, key: Key) {
        match b {
            Builtin::Settings => self.open_settings(),
            Builtin::Search => self.toggle_search(),
            Builtin::Undo => self.undo(ctx),
            Builtin::Redo => self.redo(ctx),
            Builtin::Record => self.toggle_record(),
            Builtin::Transition => {
                // Cut <-> the last transition used.
                self.cfg.transition.mode = match self.mode() {
                    TransitionMode::Cut => self.last_transition,
                    _ => TransitionMode::Cut,
                };
                self.cfg_dirty = true;
            }
            // On an area page: Show › Edit layout (it was switched on out of sight).
            Builtin::Edit if !self.on_show() => self.go("show/edit/canvas"),
            Builtin::Edit => self.edit_mode = !self.edit_mode,
            // (A key pressed between takes is a hint, not an error.)
            Builtin::Marker | Builtin::NamedMarker if !self.engine.as_ref().is_some_and(|e| e.is_recording()) => {
                self.toast("Markers work while recording: start recording first".into(), false);
            }
            Builtin::Marker => match self.add_marker(None) {
                Ok(n) => self.toast(format!("{n} added"), false),
                Err(err) => self.toast(err, true),
            },
            // The time is taken now, so typing the name doesn't move it.
            Builtin::NamedMarker => match self.engine.as_ref().map(|e| e.add_marker_now(None)) {
                Some(Ok(m)) => self.marker_name = Some((m.at, m.name, String::new())),
                Some(Err(err)) => self.toast(format!("{err:#}"), true),
                None => {}
            },
            Builtin::Auto => {
                let on = !self.auto_on();
                self.set_auto(on);
            }
            Builtin::Back => {
                if let Err(e) = self.back_to_last_scene() {
                    self.toast(format!("Can't go back: {e}"), false);
                }
            }
            Builtin::Take | Builtin::CutPreview => {
                if self.preview_mode() {
                    self.press_take(b == Builtin::CutPreview);
                }
            }
            Builtin::Captions => {
                if let Some(c) = self.engine.as_ref().and_then(|e| e.captions()) {
                    c.set_showing(!c.showing());
                }
            }
            Builtin::NextSegment | Builtin::PreviousSegment => {
                if !self.cfg.rundown.segments.is_empty() {
                    self.act(Action::Rundown(if b == Builtin::PreviousSegment { crate::control::rundown::RundownCmd::Previous } else { crate::control::rundown::RundownCmd::Next }));
                }
            }
            Builtin::Clip => match self.run_action(Action::Clip(None)) {
                Ok(m) => self.toast(m, false),
                Err(e) => self.toast(e, true),
            },
            Builtin::VirtualCamera => self.toggle_virtual_camera(),
            Builtin::SecondScreen => {
                let on = self.cfg.display.output == DisplayOutput::Off;
                self.set_second_screen(on);
            }
            Builtin::Talkback => {
                if self.engine.as_ref().is_some_and(|e| e.mix.talkback_input().is_some()) {
                    self.act(Action::Talkback(Toggle::On));
                    self.held_keys.push((key, Action::Talkback(Toggle::Off)));
                }
            }
        }
    }

    /// Closing the window (or Cmd+Q / Alt+F4, Quit in the Dock) mid-show
    /// asks first, and so do changes still waiting for Apply (they'd be
    /// lost). Minimised, the window comes back up so it can be answered.
    fn close_guard(&mut self, ctx: &egui::Context) {
        use crate::platform::quit;
        // Windows shutting down or signing out waits for this (see
        // `platform::quit`): save and close now, with nothing to answer.
        let (rec, live) = self.engine.as_ref().map_or((false, false), |e| (e.is_recording(), e.is_streaming()));
        quit::SESSION.set_reason(quit::hold_reason(rec, live, self.saving()));
        if quit::SESSION.is_ending() && !self.quit_ok {
            self.quit_ok = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let ask = !self.quit_ok && (self.engine.as_ref().is_some_and(|e| e.is_recording() || e.is_streaming()) || self.busy().is_some() || self.settings.as_ref().is_some_and(|w| w.waiting_for_apply().is_some()));
        // (A quit from the Dock comes here as well while YouTube has to be told something.)
        crate::platform::quit::set_ask_first(ask || self.wants_the_window());
        let window = ctx.input(|i| i.viewport().close_requested());
        let outside = crate::platform::quit::take_request();
        if !(window || outside) {
            return;
        }
        // Stopped and saved, and the scheduled YouTube event ended, with the
        // window still there to say so.
        if !ask && self.stays_for_youtube() {
            if window {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            return;
        }
        if self.quit_ok {
            return;
        }
        if !ask {
            // Quit from outside the window, with nothing running (any more):
            // close as the window's button does.
            if outside {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            return;
        }
        if window {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        self.confirm = Some(Confirm::Quit);
        if ctx.input(|i| i.viewport().minimized == Some(true)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }

    /// Going live by itself at the scheduled start time (if Cutaway is open
    /// then; up to ten minutes late, never later, and only once).
    fn scheduled_go_live(&mut self, ctx: &egui::Context) {
        if self.leaving.is_some() {
            return;
        }
        let s = &self.cfg.schedule;
        let Some(at) = s.start_time() else { return };
        let left = at - chrono::Local::now();
        // The countdown in the header ticks.
        if (s.go_live || !s.youtube_id.is_empty()) && left.num_seconds() > 0 && left.num_minutes() < 60 {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        // (Used already: in this session, or just before Cutaway was closed.)
        let done = self.scheduled_done.as_deref() == Some(s.start.as_str()) || self.cfg.ui.went_live_for == s.start;
        // (Woken in time for it, even minimised: nothing else may ask.)
        if s.go_live && left.num_seconds() > 0 && !done {
            ctx.request_repaint_after(Duration::from_secs(left.num_seconds().clamp(1, 30) as u64));
        }
        if !s.go_live || left.num_seconds() > 0 || done {
            return;
        }
        if left.num_minutes() < -10 {
            self.scheduled_done = Some(s.start.clone());
            return;
        }
        let Some(e) = &self.engine else {
            // Still starting up: try again in a moment (for up to 10 minutes).
            ctx.request_repaint_after(Duration::from_secs(1));
            return;
        };
        let start = s.start.clone();
        self.scheduled_done = Some(start.clone());
        if e.is_streaming() {
            self.cfg.ui.went_live_for = start;
            self.cfg_dirty = true;
            return;
        }
        if !self.cfg.streaming.destinations.iter().any(|d| d.enabled) {
            self.toast("It's the scheduled start time, but there's nowhere to stream to: add one in Record & stream › Streaming".into(), true);
            return;
        }
        self.toast("Going live: it's the scheduled start time".into(), false);
        self.start_stream_now();
        // Kept in the settings too, so closing Cutaway and opening it again
        // soon after doesn't go live a second time.
        if self.engine.as_ref().is_some_and(|e| e.is_streaming()) {
            self.cfg.ui.went_live_for = start;
            self.cfg_dirty = true;
        }
    }

    /// What Google and YouTube have answered: put in the settings, whatever
    /// page is open now (or none).
    fn google_answers(&mut self, ctx: &egui::Context) {
        if let Some(win) = self.settings.as_mut() {
            win.google_answered();
            return;
        }
        let answers = self.google_jobs.borrow_mut().answers();
        for a in answers {
            let base = self.live_settings();
            let mut cfg = base.clone();
            let (text, problem) = a.put_in(&mut cfg);
            if cfg != base {
                self.settings_action(SettingsAction::Live { cfg, base: Box::new(base), label: "Scheduled stream".into() }, ctx);
            }
            self.toast(text, problem);
        }
    }

    /// YouTube is still being asked about this show's event: its answer
    /// belongs in this show.
    fn youtube_unanswered(&mut self) -> bool {
        let waiting = self.google_jobs.borrow().scheduling();
        if waiting {
            self.toast("Cutaway is still talking to YouTube about this show's scheduled stream. Try again in a moment.".into(), true);
        }
        waiting
    }

    /// The header line before a scheduled stream (within a day).
    fn scheduled_line(&self) -> Option<(String, Color32)> {
        let s = &self.cfg.schedule;
        if !s.go_live && s.youtube_id.is_empty() {
            return None;
        }
        let at = s.start_time()?;
        let left = at - chrono::Local::now();
        if left.num_seconds() <= 0 || left.num_hours() >= 24 {
            return None;
        }
        let name = if s.title.trim().is_empty() { "Scheduled stream".to_string() } else { s.title.trim().to_string() };
        let how = if s.go_live { "goes live by itself" } else { "go live yourself" };
        if left.num_minutes() < 60 {
            let secs = left.num_seconds();
            Some((format!("{name}: live in {}:{:02} ({how})", secs / 60, secs % 60), AMBER()))
        } else {
            Some((format!("{name}: live at {} ({how})", at_time(at, self.cfg.ui.clock_12h)), TEXT_DIM()))
        }
    }

    fn run_self_test(&mut self, ctx: &egui::Context) {
        let Some((start, step)) = self.self_test else { return };
        if self.engine.is_none() && step == 0 {
            // The script runs from when the engine is up.
            self.self_test = Some((Instant::now(), 0));
            return;
        }
        let t = start.elapsed().as_secs_f32();
        ctx.request_repaint_after(Duration::from_millis(100));
        if step == 3 && t > 7.0 && self.marker_name.is_none() {
            // CUTAWAY_UI_TEST_MARKERS=list opens the take's markers, =name the Shift+M box.
            match std::env::var("CUTAWAY_UI_TEST_MARKERS").as_deref() {
                Ok("list") => {
                    for name in ["Guest arrives", "Big laugh"] {
                        let _ = self.add_marker(Some(name.into()));
                    }
                    self.test_marker_list = true;
                    self.self_test = Some((start, 5));
                }
                Ok("name") => {
                    self.run_builtin(ctx, Builtin::NamedMarker, Key::M);
                    if let Some(m) = &mut self.marker_name {
                        m.2 = "Cold open ends".into();
                    }
                    self.self_test = Some((start, 5));
                }
                _ => {}
            }
            if self.self_test.is_some_and(|(_, s)| s == 5) {
                return;
            }
        }
        if step == 0 {
            // A window this size (CUTAWAY_UI_TEST_WINDOW=1500x1200).
            if let Some((w, h)) = std::env::var("CUTAWAY_UI_TEST_WINDOW").ok().and_then(|v| v.split_once('x').and_then(|(w, h)| Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?)))) {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(w, h)));
            }
        }
        if step == 0 && std::env::var_os("CUTAWAY_UI_TEST_CRASH").is_some_and(|v| v != "record") {
            // The "closed unexpectedly" card: nothing recorded, so it shows (=record: it waits).
            self.self_test = None;
            if let Ok(place) = std::env::var("CUTAWAY_UI_TEST_AREA") {
                self.go(&place);
            }
            return;
        }
        if step == 0 && self.scenes.len() < 12 {
            // More scenes than fit, some with long names (CUTAWAY_UI_TEST_SCENES=16).
            if let Some(n) = std::env::var("CUTAWAY_UI_TEST_SCENES").ok().and_then(|v| v.parse::<usize>().ok()) {
                let base = self.scenes.clone();
                for k in 0..n.saturating_sub(self.scenes.len()) {
                    let mut sc = base[k % base.len()].clone();
                    sc.name = if k % 3 == 0 { format!("{} with the whole panel, take {}", sc.name, k + 2) } else { format!("{} {}", sc.name, k + 2) };
                    self.scenes.push(sc);
                }
            }
        }
        if step == 3 && self.test_drop.is_none() {
            // A source on air losing its signal (CUTAWAY_UI_TEST_DROP=2), and where to cut (…_DROP_TO=scene).
            if let Some(i) = std::env::var("CUTAWAY_UI_TEST_DROP").ok().and_then(|v| v.parse::<usize>().ok()).filter(|i| *i >= 1) {
                if let (Ok(to), Some(src)) = (std::env::var("CUTAWAY_UI_TEST_DROP_TO"), self.cfg.sources.get_mut(i - 1)) {
                    src.on_drop_scene = to;
                }
                self.test_drop = Some(i - 1);
            }
        }
        if step >= 3 && std::env::var_os("CUTAWAY_UI_TEST_HOLD").is_some() {
            // Held part way: the fill shows, but it never gets to stop the take.
            self.test_hold = true;
            self.rec_hold.hold_back(ctx.input(|i| i.time), 0.6);
        }
        // The scene taken first: picture in picture, or CUTAWAY_UI_TEST_TAKE=<scene name>.
        let first = std::env::var("CUTAWAY_UI_TEST_TAKE").unwrap_or_else(|_| "Picture in picture".into());
        let pip = self.scenes.iter().position(|s| s.name.eq_ignore_ascii_case(&first)).unwrap_or(0);
        let next = match step {
            0 if t > 2.0 => {
                // A show chosen (takes are named after it).
                if let Ok(show) = std::env::var("CUTAWAY_UI_TEST_SHOW") {
                    self.cfg.ui.profile = show;
                    if let Some(e) = &self.engine {
                        let _ = e.update_config(&self.cfg);
                    }
                }
                self.press_scene(pip, false);
                if std::env::var_os("CUTAWAY_UI_TEST_PREVIEW").is_some() {
                    // Picture in picture on air, the third scene waiting in preview.
                    self.cfg.transition.preview_mode = true;
                    self.press_scene(pip, false);
                    self.take_preview(true);
                    self.press_scene(2, false);
                }
                // A multiview tile picked with Preview off (CUTAWAY_UI_TEST_PICK=4).
                if let Some(i) = std::env::var("CUTAWAY_UI_TEST_PICK").ok().and_then(|v| v.parse::<usize>().ok()) {
                    self.mv_selected = i.checked_sub(1);
                }
                1
            }
            1 if t > 3.0 => {
                self.toggle_record();
                if std::env::var_os("CUTAWAY_UI_TEST_LIVE").is_some() {
                    self.toggle_stream();
                }
                if std::env::var_os("CUTAWAY_UI_TEST_GRAPHICS").is_some() {
                    for i in 0..self.cfg.graphics.len() {
                        self.toggle_graphic(i, Some(true));
                    }
                }
                2
            }
            2 if t > 4.0 => {
                if let Ok(i) = std::env::var("CUTAWAY_UI_TEST_SPLIT_PAGE").map(|v| v.parse::<usize>().unwrap_or(0)) {
                    // SPLIT_PAGE=n: source n split in two on Sources › Close-ups & PTZ, waiting for Apply.
                    self.go("sources/closeups/split");
                    if let Some(win) = self.settings.as_mut() {
                        win.split_source(i, 2);
                    }
                }
                if std::env::var_os("CUTAWAY_UI_TEST_LIVE_EDIT").is_some() {
                    // LIVE_EDIT=1: Sources › All sources with the first source mirrored, as a click there does (saved as you go).
                    self.go("sources/cameras/list");
                    if let Some(win) = self.settings.as_mut() {
                        win.edit_draft(|c| {
                            if let Some(s) = c.sources.first_mut() {
                                s.look.mirror = true;
                            }
                        });
                    }
                }
                if std::env::var_os("CUTAWAY_UI_TEST_TOOLS_EDIT").is_some() {
                    // TOOLS_EDIT=1: More › Show tools › Rundown with the first segment made 1:30 (saved as you go).
                    self.go("more/tools/rundown");
                    if let Some(win) = self.settings.as_mut() {
                        win.edit_draft(|c| {
                            if let Some(s) = c.rundown.segments.first_mut() {
                                s.seconds = 90;
                            }
                        });
                    }
                }
                if std::env::var_os("CUTAWAY_UI_TEST_SOUND_EDIT").is_some() {
                    // SOUND_EDIT=1: Sound › Inputs with the first input's level at −52.5 dB (saved as you go)
                    // and a USB mic added (waiting for Apply on the bar).
                    self.go("sound/inputs/inputs");
                    if let Some(win) = self.settings.as_mut() {
                        win.edit_draft(|c| {
                            if let Some(a) = c.audio.first_mut() {
                                a.gain_db = -52.5;
                            }
                            c.audio.push(crate::config::AudioConfig { name: "USB mic".into(), device: "test".into(), ..Default::default() });
                        });
                    }
                }
                if std::env::var_os("CUTAWAY_UI_TEST_SPLIT").is_some() {
                    // Split the first camera in two and apply, as the Split… button does.
                    let cfg = self.new_settings().with_split(0, 2).draft_config();
                    let _ = self.apply_settings(cfg, ctx);
                }
                if std::env::var_os("CUTAWAY_UI_TEST_EDIT").is_some() {
                    self.edit_mode = true;
                    self.selected_layer = Some(1);
                    // EDIT=reorder: picture in picture dragged to the front of the bank.
                    if std::env::var("CUTAWAY_UI_TEST_EDIT").is_ok_and(|v| v == "reorder") {
                        self.move_scene(pip, 0);
                    }
                    // EDIT=pan: the Move picture tool on. EDIT=delete: Remove pressed (asking first).
                    if std::env::var("CUTAWAY_UI_TEST_EDIT").is_ok_and(|v| v == "pan") {
                        self.pan_tool = true;
                    }
                    if std::env::var("CUTAWAY_UI_TEST_EDIT").is_ok_and(|v| v == "delete") {
                        if let Some(sc) = self.edit_target() {
                            self.confirm = Some(Confirm::DeleteScene(sc.name));
                        }
                    }
                    // EDIT=move: picture in picture's inset moved, not saved yet (in preview, with Preview on).
                    if std::env::var("CUTAWAY_UI_TEST_EDIT").is_ok_and(|v| v == "move") {
                        if self.preview_mode() {
                            self.press_scene(pip, false);
                        }
                        if let Some(mut sc) = self.edit_target().filter(|s| s.layers.len() > 1) {
                            (sc.layers[1].x, sc.layers[1].y) = (0.04, 0.06);
                            self.remember(undo::Kind::Scenes, "Move Cam 2");
                            self.apply_edit(sc);
                        }
                    }
                }
                if std::env::var_os("CUTAWAY_UI_TEST_CHECK").is_some() {
                    self.start_precheck(None);
                }
                // CAMCHECK=1: Check cameras, opened as the status light's Checks and the guide open it.
                if std::env::var_os("CUTAWAY_UI_TEST_CAMCHECK").is_some() {
                    self.open_camera_check();
                }
                // The status light's panel, on Now (HEALTH) or the Log (LOG).
                if std::env::var_os("CUTAWAY_UI_TEST_HEALTH").is_some() {
                    self.shell.open_status = Some(shell::StatusTab::Now);
                }
                if std::env::var_os("CUTAWAY_UI_TEST_LOG").is_some() {
                    self.shell.open_status = Some(shell::StatusTab::Log);
                }
                // An area (CUTAWAY_UI_TEST_AREA=record/streaming/where).
                if let Ok(place) = std::env::var("CUTAWAY_UI_TEST_AREA") {
                    match nav::AREAS.iter().position(|a| a.id == place) {
                        Some(i) => self.go_area(i),
                        None => self.go(&place),
                    }
                }
                if let (Ok(file), Some(win)) = (std::env::var("CUTAWAY_UI_TEST_IMPORT"), self.settings.as_mut()) {
                    // IMPORT=file.toml (with AREA=more/shows/shows): what Import settings… does once a file is picked.
                    let shows = self.save_path.as_deref().map(crate::config::profiles_dir);
                    win.ask_import(std::path::Path::new(&file), shows.as_deref());
                }
                if std::env::var_os("CUTAWAY_UI_TEST_MAKE_TITLE").is_some() {
                    // MAKE_TITLE=1: what ＋ Make a name title on Graphics › All graphics does.
                    self.settings_action(SettingsAction::MakeNameTitle, ctx);
                }
                if std::env::var_os("CUTAWAY_UI_TEST_COMMENTS").is_some() {
                    // A few viewer comments, as if from a live chat.
                    let chat = crate::net::chat::Chat::start(&Default::default(), self.waker.clone());
                    for (who, text) in [("maya_k", "Love the new set!"), ("streamfan22", "What mic are you using? It sounds great"), ("Sam O", "Hi from Lisbon 👋")] {
                        chat.inject(crate::net::chat::Platform::Twitch, who, text);
                    }
                    self.chat = Some(chat);
                }
                if std::env::var_os("CUTAWAY_UI_TEST_ARRANGE").is_some() {
                    self.column.arrange = true;
                }
                if std::env::var_os("CUTAWAY_UI_TEST_SYNC").is_some() {
                    let job = self.engine.as_ref().map(|e| e.measure_sync(3.0));
                    self.sync = Some(SyncWizard { job, apply: Vec::new() });
                }
                let _ = self.add_marker(None);
                if let Ok(text) = std::env::var("CUTAWAY_UI_TEST_TOAST") {
                    // A message, as an error (one naming a place gets a button to it).
                    self.toast(text, true);
                }
                // Commands to set the scene for a screenshot, ";"-separated.
                if let Ok(cmds) = std::env::var("CUTAWAY_UI_TEST_COMMANDS") {
                    for c in cmds.split(';').filter(|c| !c.trim().is_empty()) {
                        if let Ok(a) = Action::parse(c) {
                            if let Err(e) = self.run_action(a) {
                                eprintln!("ui test: {c}: {e}");
                            }
                        }
                    }
                }
                3
            }
            3 if t > 6.0 && std::env::var_os("CUTAWAY_UI_TEST_SETTINGS").is_some() => {
                let name = std::env::var("CUTAWAY_UI_TEST_SETTINGS").unwrap_or_default();
                let section = Section::from_name(&name).unwrap_or(Section::Sources);
                if std::env::var_os("CUTAWAY_UI_TEST_NAMES").is_some() {
                    // A who's-on-air title, with no names set on the sources.
                    self.cfg.graphics.push(crate::config::Graphic::names("Names"));
                }
                if std::env::var_os("CUTAWAY_UI_TEST_REMOTE").is_some() {
                    // Remote control on with a PIN, for a screenshot of its page.
                    self.cfg.remote.enabled = true;
                    self.cfg.remote.pin = "4821".into();
                }
                let source = std::env::var("CUTAWAY_UI_TEST_SOURCE").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
                let mut win = self.new_settings().open_at(section).select_source(source);
                // SCENE=n picks a scene in Scenes › Scenes; SCENE_DELETE=1 asks to delete it.
                if let Some(n) = std::env::var("CUTAWAY_UI_TEST_SCENE").ok().and_then(|v| v.parse::<usize>().ok()) {
                    win = win.select_scene(n, std::env::var_os("CUTAWAY_UI_TEST_SCENE_DELETE").is_some());
                }
                self.settings = Some(win);
                // FIND=query: ⌘K search open with it typed (FINDGO: gone to its first result).
                if let Ok(q) = std::env::var("CUTAWAY_UI_TEST_FIND") {
                    self.sync_shell();
                    self.search_for(&q, std::env::var_os("CUTAWAY_UI_TEST_FINDGO").is_some());
                }
                4
            }
            // Stop, to show the "Recording saved" card.
            3 if t > 7.0 && std::env::var_os("CUTAWAY_UI_TEST_STOP").is_some() => {
                // Two named markers, then stopped straight away (the key would ask first).
                for name in ["Guest arrives", "Big laugh"] {
                    let _ = self.add_marker(Some(name.into()));
                }
                if let Some(e) = &self.engine {
                    e.stop_recording();
                }
                5
            }
            // STOP=takes: then Record & stream › Recordings.
            5 if t > 11.0 && std::env::var("CUTAWAY_UI_TEST_STOP").is_ok_and(|v| v == "takes") => {
                self.go("record/takes/takes");
                6
            }
            // STOP=resolve: then its Open in Resolve.
            5 if t > 11.0 && std::env::var("CUTAWAY_UI_TEST_STOP").is_ok_and(|v| v == "resolve") => {
                // (Once the take is saved.)
                let folder = self.engine.as_ref().and_then(|e| e.status.lock_ok().last_take.as_ref().map(|r| r.folder.clone()));
                match folder {
                    Some(f) => {
                        self.take_action(takes::TakeAction::Resolve(f), ctx);
                        6
                    }
                    None => 5,
                }
            }
            s => s,
        };
        self.self_test = Some((start, next));
    }

    fn poll_status(&mut self) {
        if self.cfg.transition.mode != TransitionMode::Cut {
            self.last_transition = self.cfg.transition.mode;
        }
        let Some(e) = &self.engine else { return };
        // Takes, counted as they start (from any button, key or remote).
        let recording = e.is_recording();
        if recording && !self.was_recording {
            self.takes_made += 1;
            // What these settings were expected to write, for the
            // Recording page's "writes about X/hour".
            self.take_rate_estimate = Some(crate::engine::health::estimate_for(&self.cfg));
        }
        self.was_recording = recording;
        // Record was pressed while the last one was still being saved.
        if e.record_now_saved() {
            self.start_recording_now();
        }
        let Some(e) = &self.engine else { return };
        let failed = e.status.lock_ok().rec_failed.take();
        if let Some(f) = failed {
            if e.is_recording() {
                e.stop_recording();
            }
            self.rec_problem = Some((f.to_string(), Instant::now()));
            self.toast(format!("Recording stopped: {f}"), true);
        }
        let Some(e) = &self.engine else { return };
        // Scene audio and remotes can turn inputs on/off: keep the settings in step.
        for (i, a) in e.audio.iter().enumerate() {
            let on = a.shared.is_on();
            if let Some(c) = self.cfg.audio.get_mut(i) {
                if c.in_program != on {
                    c.in_program = on;
                    self.cfg_dirty = true;
                }
            }
        }
        // Scenes automatic switching took: their cues, as for a take by hand.
        let cues = std::mem::take(&mut e.status.lock_ok().auto_cues);
        for c in cues {
            self.run_cues(&c);
        }
        self.watch_dropped_sources();
        let Some(e) = &self.engine else { return };
        // A sharper monitor picture while a second screen shows it big (the
        // multiview shows it half size; the prompter not at all).
        let normal = self.cfg.program.preview_width;
        let want = match self.cfg.display.output {
            DisplayOutput::Program => e.info.canvas.0.min(1920).max(normal),
            DisplayOutput::Multiview => e.info.canvas.0.min(1280).max(normal),
            DisplayOutput::Off | DisplayOutput::Prompter => normal,
        };
        e.preview_width.store(want, std::sync::atomic::Ordering::Relaxed);
    }

    /// A source on air that loses its signal: one error message, and (if
    /// its settings say so) a cut to a scene that doesn't need it, once.
    fn watch_dropped_sources(&mut self) {
        let Some(e) = &self.engine else { return };
        let names: Vec<String> = e.sources.iter().map(|s| s.name.clone()).collect();
        // Offline as it's meant everywhere (numbers audit #29).
        self.offline_sources = (0..e.sources.len()).map(|i| e.source_offline(i)).collect();
        if let Some(o) = self.test_drop.and_then(|i| self.offline_sources.get_mut(i)) {
            *o = true;
        }
        let now: HashSet<String> = names.iter().zip(&self.offline_sources).filter(|(_, off)| **off).map(|(n, _)| n.clone()).collect();
        let Some(before) = self.dropped.replace(now.clone()) else { return };
        let live = e.switcher.live();
        let on_air = live.sources();
        let mut dropped = Vec::new();
        for (i, name) in names.iter().enumerate() {
            if now.contains(name) && !before.contains(name) && on_air.contains(&i) {
                self.toast(format!("{name} dropped while on air: no signal"), true);
                dropped.push(name.clone());
            }
        }
        if let Some(scene) = cut_after_drop(&dropped, &self.cfg.sources, &self.scenes, &self.offline_sources, &live.name) {
            self.take_scene(&scene, true);
            self.toast(format!("Cut to {}", scene.name), false);
        }
    }

    /// Each source a scene shows that has no signal now.
    fn scene_offline(&self, scene: &Scene) -> Vec<usize> {
        scene.sources().into_iter().filter(|i| self.offline_sources.get(*i).copied().unwrap_or(false)).collect()
    }

    /// The right-hand column's edge: a grip to show it can be dragged, and
    /// its width kept (with the show) once it's let go.
    fn column_edge(&mut self, ctx: &egui::Context, rect: Rect) {
        let edge = Rect::from_center_size(pos2(rect.left(), rect.center().y), vec2(6.0, 36.0));
        let near = ctx.input(|i| i.pointer.hover_pos().is_some_and(|p| (p.x - rect.left()).abs() < 6.0 && rect.y_range().contains(p.y)));
        let painter = ctx.layer_painter(egui::LayerId::background());
        for k in -1..=1 {
            painter.circle_filled(edge.center() + vec2(0.0, k as f32 * 7.0), 1.6, if near { ACCENT() } else { LINE() });
        }
        // Only a drag of the edge changes it (not the window getting smaller).
        if near && ctx.input(|i| i.pointer.primary_pressed()) {
            self.column_dragged = true;
        }
        if !self.column_dragged || ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        self.column_dragged = false;
        let w = rect.width().round();
        if (w - self.cfg.ui.column_width).abs() >= 1.0 {
            self.cfg.ui.column_width = w;
            self.cfg_dirty = true;
        }
    }

    fn texture(&mut self, ctx: &egui::Context, key: &str, slot: &FrameSlot) -> Option<egui::TextureId> {
        let (generation, frame) = slot.latest()?;
        let entry = self.textures.get_mut(key);
        match entry {
            Some((g, tex)) if *g == generation => Some(tex.id()),
            Some((g, tex)) => {
                tex.set(egui::ColorImage::from_rgba_unmultiplied([frame.width, frame.height], &frame.rgba), egui::TextureOptions::LINEAR);
                *g = generation;
                Some(tex.id())
            }
            None => {
                let tex = ctx.load_texture(key, egui::ColorImage::from_rgba_unmultiplied([frame.width, frame.height], &frame.rgba), egui::TextureOptions::LINEAR);
                let id = tex.id();
                self.textures.insert(key.to_string(), (generation, tex));
                Some(id)
            }
        }
    }

    // ---- header ----------------------------------------------------------------

    /// The show (profile) picker, under the logo at the top of the rail
    /// (`width`: what it has).
    fn show_menu(&mut self, ui: &mut egui::Ui, width: f32) {
        let Some(path) = self.save_path.clone() else { return };
        let dir = crate::config::profiles_dir(&path);
        let current = self.cfg.ui.profile.clone();
        let name = if current.is_empty() { "No show".to_string() } else { current.clone() };
        // The name on up to three rows (two in a low window), then ▾. A
        // long word makes it smaller, then goes over two rows; only what still
        // doesn't fit is cut, and all of it is in the hover.
        let pad = vec2(3.0, 5.0);
        let most = if ui.ctx().content_rect().height() >= 560.0 { 3 } else { 2 };
        let size = |t: &str, font: &FontId| ui.painter().layout_no_wrap(t.to_string(), font.clone(), Color32::WHITE).size();
        let at = |scale: f32, split: bool| {
            let font = FontId::proportional(TEXT_SMALL * scale);
            let (rows, cut) = name_rows(&name, most, split, |t| size(t, &font).x <= width - pad.x * 2.0);
            (font, rows, cut)
        };
        let (font, rows, _) = [(1.0, false), (0.92, false), (0.84, false)].into_iter().map(|(k, split)| at(k, split)).find(|f| !f.2).unwrap_or_else(|| at(0.84, true));
        let wide = |t: &str| size(t, &font);
        let row_h = wide("▾").y;
        let size = vec2(rows.iter().map(|t| wide(t).x).fold(0.0, f32::max) + pad.x * 2.0, rows.len() as f32 * row_h + pad.y * 2.0);
        ui.spacing_mut().button_padding = vec2(0.0, 0.0);
        let (r, _) = egui::containers::menu::MenuButton::from_button(egui::Button::new("").min_size(size)).ui(ui, |ui| {
            ui.label(RichText::new(format!("Show: {name}")).strong());
            ui.separator();
            let list = profiles::list(&dir);
            if list.is_empty() {
                ui.label(RichText::new("No saved shows yet").color(TEXT_DIM()));
            }
            for name in list {
                if ui.selectable_label(name == current, &name).clicked() && name != current {
                    self.confirm = Some(Confirm::SwitchShow(name));
                    ui.close();
                }
            }
            ui.separator();
            if ui.button("Save as a show…").on_hover_text("More › Shows").clicked() {
                self.go("more/shows/shows");
                ui.close();
            }
        });
        for (k, row) in rows.iter().enumerate() {
            ui.painter().text(pos2(r.rect.center().x, r.rect.center().y + (k as f32 - (rows.len() as f32 - 1.0) / 2.0) * row_h), Align2::CENTER_CENTER, row, font.clone(), TEXT_DIM());
        }
        r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Show: {name}")));
        r.on_hover_text(format!("{name}: switch shows, or save this one as a show"));
    }

    /// The name this setup is saved under before switching shows, when it
    /// isn't a show yet: "My setup", or "My setup 2" and so on if taken.
    fn unnamed_setup_name(&self) -> Option<String> {
        if !self.cfg.ui.profile.trim().is_empty() {
            return None;
        }
        let dir = crate::config::profiles_dir(self.save_path.as_ref()?);
        Some(profiles::free_name(&dir, profiles::UNNAMED))
    }

    /// Before another setup takes its place: the open show's file gets its
    /// latest changes. A setup that isn't a show yet is saved as one
    /// (`name_it`), so nothing is lost. Then the name the new one may have:
    /// `show`, or "show 2" and so on if that's taken by then ("" for none, or
    /// with nowhere to save, as in the demo). None (said on screen): it
    /// couldn't be saved, so it must stay.
    fn keep_open_show(&mut self, name_it: bool, show: Option<&str>) -> Option<String> {
        let Some(path) = &self.save_path else { return Some(String::new()) };
        let dir = crate::config::profiles_dir(path);
        self.cfg.scenes = self.scenes.clone();
        // (An autosave still being written goes to the same file.)
        self.saver.wait();
        let unnamed = self.cfg.ui.profile.trim().is_empty();
        match profiles::make_way(&dir, &mut self.cfg, name_it, show) {
            Ok(name) => {
                if unnamed && !self.cfg.ui.profile.is_empty() {
                    // (If it stays open after all, the settings file says its name.)
                    self.cfg_dirty = true;
                    self.history.show_renamed(&self.cfg.ui.profile, "");
                }
                Some(name)
            }
            Err(e) => {
                self.toast(format!("Couldn't save this setup before switching: {e:#}"), true);
                None
            }
        }
    }

    /// Rename or delete a saved show, or save this setup as one (More ›
    /// Shows). Done here rather than on the page, so a save of the open show
    /// can't land in between and bring the old one back.
    fn edit_shows(&mut self, what: ShowsEdit, ctx: &egui::Context) {
        let Some(path) = self.save_path.clone() else { return };
        let dir = crate::config::profiles_dir(&path);
        // What's still in a box on the page belongs to the show too.
        if let Some(a) = self.settings.as_mut().and_then(|w| w.take_live()) {
            self.settings_action(a, ctx);
        }
        self.saver.wait();
        let open = self.cfg.ui.profile.trim().to_string();
        let result = match &what {
            ShowsEdit::Rename(from, to) => profiles::rename(&dir, from, to).map(|()| {
                if from.trim().eq_ignore_ascii_case(&open) {
                    self.cfg.ui.profile = to.clone();
                }
                self.history.show_renamed(from, to);
                format!("Renamed to \"{to}\"")
            }),
            ShowsEdit::Delete(name) => profiles::delete_show(&path, name, &mut self.cfg).map(|was_open| {
                self.history.show_renamed(name, "");
                if !was_open {
                    return format!("Deleted \"{name}\"");
                }
                format!("Deleted \"{name}\". You carry on with the same settings as \"No show\"")
            }),
            // Another show from here on: this one keeps its latest changes in
            // its own file, and Undo goes back to it as to any other show.
            ShowsEdit::Save(name) if !name.trim().eq_ignore_ascii_case(&open) => {
                if self.google_jobs.borrow().scheduling() {
                    Err(anyhow::anyhow!("Cutaway is still talking to YouTube about this show's scheduled stream. Try again in a moment"))
                } else if self.keep_open_show(false, None).is_none() {
                    Err(anyhow::anyhow!("The show you have open has to be saved first"))
                } else {
                    let mut before = self.snapshot(undo::Kind::Show, format!("Save as \"{name}\""));
                    before.cfg = self.cfg_for_disk();
                    before.cfg.scenes = self.scenes.clone();
                    profiles::save(&dir, name, &before.cfg).map(|()| {
                        // (One of that name was replaced: gone, as if deleted.)
                        self.history.show_renamed(name, "");
                        self.history.record(before);
                        self.cfg.ui.profile = name.clone();
                        format!("Saved \"{name}\"")
                    })
                }
            }
            // (Its own name, perhaps in other capitals.)
            ShowsEdit::Save(name) => {
                let mut cfg = self.cfg_for_disk();
                cfg.scenes = self.scenes.clone();
                profiles::save(&dir, name, &cfg).map(|()| {
                    self.history.show_renamed(&open, name);
                    self.cfg.ui.profile = name.clone();
                    format!("Saved \"{name}\"")
                })
            }
        };
        if self.cfg.ui.profile.trim() != open {
            // (Recordings are named after the show that's open: the engine names them.)
            if let Some(e) = &self.engine {
                let _ = e.update_config(&self.live_settings());
            }
            // The settings file says which show is open. (Now: after a crash
            // it would open the one that was deleted, or had another name.)
            self.write_settings(true);
            self.saver.wait();
        }
        let now = self.live_settings();
        if let Some(win) = self.settings.as_mut() {
            win.shows_edited(result.map_err(|e| format!("{e:#}")), &now);
        }
    }

    fn switch_show(&mut self, name: &str, ctx: &egui::Context) {
        let Some(path) = &self.save_path else { return };
        let dir = crate::config::profiles_dir(path);
        if self.engine.as_ref().is_some_and(|e| e.is_recording() || e.is_streaming()) {
            self.toast("Stop recording and streaming before switching shows".into(), true);
            return;
        }
        if self.youtube_unanswered() {
            return;
        }
        self.end_temp_preview();
        // Keep the current show's latest changes first; a setup that isn't
        // a show yet is saved as one, so switching never loses it.
        if self.keep_open_show(true, None).is_none() {
            return;
        }
        match profiles::load(&dir, name) {
            Ok(mut cfg) => {
                cfg.ui.keep_this_computers(&self.cfg.ui);
                self.computer.open_show(&mut cfg, &self.cfg);
                let before = self.snapshot(undo::Kind::Show, format!("Switch to \"{name}\""));
                // Its own scenes (settings without any would keep this show's).
                if cfg.scenes.is_empty() {
                    cfg.scenes = cfg.effective_scenes();
                }
                match self.apply_settings_as(cfg, ctx, true) {
                    Ok(()) => {
                        self.history.record(before);
                        self.toast(format!("Switched to \"{name}\""), false);
                        // A settings page open (More › Shows) shows the new show.
                        let now = self.live_settings();
                        if let Some(win) = self.settings.as_mut() {
                            win.replaced(&now);
                        }
                    }
                    Err(e) => self.toast(e, true),
                }
            }
            Err(e) => self.toast(format!("{e:#}"), true),
        }
    }

    /// The same report as More › App › Diagnostics, for when the engine won't start.
    fn save_problem_report(&mut self, path: PathBuf) {
        let facts = self.settings_context(true).engine_facts;
        let devices: Vec<String> = crate::devices::list(crate::devices::Kind::Video)
            .iter()
            .map(|d| format!("Video: {} {}", d.name, d.summary))
            .chain(crate::devices::list(crate::devices::Kind::Audio).iter().map(|d| format!("Audio: {} {}", d.name, d.summary)))
            .collect();
        match self.write_report(&path, &facts, &devices) {
            Ok(()) => {
                crate::logging::reveal_file(&path);
                self.report_saved = Some(path.clone());
                self.toast(format!("Saved {}. Send it by email or attach it to your message.", path.display()), false)
            }
            Err(e) => self.toast(format!("Couldn't save the report: {e:#}"), true),
        }
    }

    fn write_report(&self, path: &std::path::Path, facts: &[(String, String)], devices: &[String]) -> anyhow::Result<()> {
        let mut cfg = self.cfg.clone();
        cfg.scenes = self.scenes.clone();
        crate::report::Report { cfg: &cfg, facts, devices, log: crate::logging::path() }.write(path)
    }

    /// Opens a new message to the support address in the person's own mail
    /// app, showing `report` to attach. Says so if that didn't work.
    fn write_email(&mut self, what: crate::crash::Mail, report: Option<&std::path::Path>) {
        if let Err(e) = crate::crash::write_email(what, report) {
            self.toast(e, true);
        }
    }

    // ---- monitors --------------------------------------------------------------

    fn monitors(&mut self, ui: &mut egui::Ui) {
        if self.is_starting() {
            self.starting_screen(ui);
            return;
        }
        if let Some(err) = self.engine_error.clone() {
            ui.vertical_centered(|ui| {
                ui.add_space(80.0);
                ui.label(RichText::new("The show couldn't start").size(TEXT_TITLE).color(TEXT_STRONG()));
                ui.add_space(8.0);
                ui.label(RichText::new(&err).color(AMBER()));
                ui.add_space(16.0);
                // To the area most likely at fault: the program picture when
                // it's about the size, rate or GPU, else the sources.
                let low = err.to_lowercase();
                let (label, place) = if ["program", "frame rate", "resolution", "gpu", "graphics", "adapter", "wgpu"].iter().any(|w| low.contains(w)) {
                    ("Check the program picture ›", "scenes/program/picture")
                } else {
                    ("Check the sources ›", "sources/cameras/list")
                };
                if ui.button(label).clicked() {
                    self.go(place);
                }
                if ui.button("Try again").clicked() {
                    self.start_engine();
                }
                if ui.button("Save a problem report…").on_hover_text("One .zip with the log, your settings and devices, to send when asking for help").clicked() {
                    crate::settings::picks::start_save(ui.ctx(), DESK_REPORT, ("Zip", &["zip"]), crate::report::file_name());
                }
                if let Some(path) = crate::settings::picks::take_one(DESK_REPORT) {
                    self.save_problem_report(path);
                }
                if let (Some(saved), Some(to)) = (self.report_saved.clone(), crate::crash::support_address()) {
                    ui.add_space(6.0);
                    ui.label("Report saved");
                    if ui.button("Email it").on_hover_text(EMAIL_IT.replace("{to}", to)).clicked() {
                        self.write_email(crate::crash::Mail::Problem, Some(&saved));
                    }
                }
            });
            return;
        }
        let Some(engine) = &self.engine else { return };
        let (cw, ch) = engine.info.canvas;
        let canvas_aspect = cw as f32 / ch as f32;
        let n = engine.sources.len();
        let tile_aspect = tallest_shape(&engine.sources);
        if self.edit_mode {
            // With Preview on, Edit layout works on the scene in preview:
            // the one on air (as saved) goes there if nothing is.
            if self.preview_mode() && engine.switcher.preview().is_none() {
                let live = engine.switcher.live();
                let mut s = self.scenes.iter().find(|s| s.name == live.name).cloned().unwrap_or(live);
                s.retain_sources(n);
                engine.switcher.set_preview(Some(s));
            }
            self.edit_toolbar(ui);
            ui.add_space(6.0);
        }
        let avail = ui.available_rect_before_wrap();
        ui.allocate_rect(avail, Sense::hover());
        let preview_mode = self.preview_mode();
        // The vertical version's monitor sits to the right of the program.
        let tall_aspect = self.cfg.vertical.enabled.then(|| {
            let (w, h) = self.cfg.vertical.size();
            w as f32 / h as f32
        });
        let gap = 14.0;
        let tall_gap = if tall_aspect.is_some() { gap } else { 0.0 };
        let mv_top;
        let tall_rect;
        if preview_mode {
            // Preview (left) and program (right).
            let ta = tall_aspect.unwrap_or(0.0);
            let h = program_height(avail.size(), canvas_aspect * 2.0 + ta, gap + tall_gap, 0.5, n, tile_aspect);
            let width = |h: f32| h * canvas_aspect * 2.0 + gap + h * ta + tall_gap;
            let w = h * canvas_aspect;
            let left = avail.center().x - width(h) / 2.0;
            let pv = Rect::from_min_size(pos2(left, avail.top()), vec2(w, h));
            let pg = Rect::from_min_size(pos2(left + w + gap, avail.top()), vec2(w, h));
            self.preview_monitor(ui, pv);
            self.program_monitor(ui, pg);
            tall_rect = Rect::from_min_size(pos2(pg.right() + tall_gap, avail.top()), vec2(h * ta, h));
            mv_top = pg.bottom() + MONITOR_GAP;
        } else {
            let ta = tall_aspect.unwrap_or(0.0);
            let prog_h = program_height(avail.size(), canvas_aspect + ta, tall_gap, 0.62, n, tile_aspect);
            let prog_w = prog_h * canvas_aspect;
            let total = prog_w + tall_gap + prog_h * ta;
            let prog_rect = Rect::from_min_size(pos2(avail.center().x - total / 2.0, avail.top()), vec2(prog_w, prog_h));
            self.program_monitor(ui, prog_rect);
            tall_rect = Rect::from_min_size(pos2(prog_rect.right() + tall_gap, avail.top()), vec2(prog_h * ta, prog_h));
            mv_top = prog_rect.bottom() + MONITOR_GAP;
        }
        if tall_aspect.is_some() && !(self.edit_mode && !preview_mode) {
            self.tall_monitor(ui, tall_rect);
        }
        let mv = Rect::from_min_max(pos2(avail.left(), mv_top), pos2(avail.right(), avail.bottom()));
        if n > 0 && mv.height() > 40.0 {
            self.multiview(ui, mv);
        }
    }

    fn preview_monitor(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let ctx = ui.ctx().clone();
        let painter = ui.painter_at(rect.expand(4.0));
        painter.rect_filled(rect, CORNER_SMALL, Color32::BLACK);
        let engine = self.engine.as_ref().unwrap();
        let slot = engine.preview_bus.clone();
        let pv = engine.switcher.preview();
        if pv.is_some() {
            if let Some(tex) = self.texture(&ctx, "previewbus", &slot) {
                painter.image(tex, rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
        } else {
            painter.text(rect.center(), Align2::CENTER_CENTER, "Click a scene to preview it", FontId::proportional(TEXT_STATE), DARK.text_dim);
        }
        painter.rect_stroke(rect, CORNER_SMALL, Stroke::new(2.0, GREEN()), StrokeKind::Outside);
        // (At the bottom while editing, out of the way of the frames' names.)
        let (mut badge, badge_text) = monitor_badge(rect);
        if self.edit_mode {
            badge = badge.translate(vec2(0.0, rect.bottom() - 8.0 - badge.bottom()));
        }
        if let Some(p) = pv.clone().filter(|_| self.edit_mode) {
            self.edit_overlay(ui, rect, p, Some(badge));
        }
        // (Over the frames' lines, so none goes through the word.)
        painter.rect_filled(badge, CORNER_SMALL, GREEN_DIM());
        bold_text(&painter, badge.center(), Align2::CENTER_CENTER, "PREVIEW", badge_text, Color32::WHITE);
        if let Some(p) = pv {
            if !self.edit_mode {
                let at = badge.right_center() + vec2(12.0, 0.0);
                let room = rect.right() - 16.0 - at.x;
                // (No room for a letter or two: the scene button has it.)
                if room >= 30.0 {
                    label_chip(&painter, at, &crate::settings::shorten(ui, &p.name, FontId::proportional(TEXT_STATE), room));
                }
            }
        }
        // Take / cut at the bottom right of the preview. While editing they
        // sit in the bar above instead, so nothing covers the frames (a
        // frame's resize corner is at its bottom right, where they'd be).
        if self.edit_mode {
            return;
        }
        // (Smaller on a small picture, so both are always whole.)
        let k = ((rect.width() - 24.0) / 156.0).clamp(0.3, 1.0);
        let bh = 36.0f32.min(rect.height() * 0.45);
        let up = if rect.height() < SMALL_MONITOR { 4.0 } else { 10.0 };
        let cut = Rect::from_min_size(pos2(rect.right() - 10.0 - 76.0 * k, rect.bottom() - up - bh), vec2(76.0 * k, bh));
        let take = Rect::from_min_size(pos2(cut.left() - 4.0 - 80.0 * k, cut.top()), vec2(80.0 * k, bh));
        let font = FontId::proportional(TEXT_STATE.min(26.0 * k));
        let rt = ui.interact(take, ui.scope_id().with("take_btn"), Sense::click());
        let rc = ui.interact(cut, ui.scope_id().with("cut_btn"), Sense::click());
        painter.rect_filled(take, CORNER, if rt.hovered() { TAKE_HOVER() } else { TAKE() });
        painter.text(take.center(), Align2::CENTER_CENTER, "TAKE", font.clone(), Color32::WHITE);
        painter.rect_filled(cut, CORNER, if rc.hovered() { NEUTRAL_HOVER() } else { RAISED() });
        painter.text(cut.center(), Align2::CENTER_CENTER, "CUT", font, TEXT_STRONG());
        if rt.on_hover_text(format!("{} to program{}", self.cfg.transition.mode.label(), self.key_hint(Builtin::Take))).clicked() {
            self.press_take(false);
        }
        if rc.on_hover_text(format!("Straight to program{}", self.key_hint(Builtin::CutPreview))).clicked() {
            self.press_take(true);
        }
    }

    /// The vertical version, as it's recorded and streamed.
    fn tall_monitor(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let ctx = ui.ctx().clone();
        let painter = ui.painter_at(rect.expand(4.0));
        painter.rect_filled(rect, CORNER_SMALL, Color32::BLACK);
        let engine = self.engine.as_ref().unwrap();
        let slot = engine.tall_preview.clone();
        let recording = engine.is_recording() && self.cfg.vertical.record;
        if let Some(tex) = self.texture(&ctx, "tall", &slot) {
            painter.image(tex, rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        painter.rect_stroke(rect, CORNER_SMALL, Stroke::new(if recording { 2.0 } else { 1.0 }, if recording { ON_AIR() } else { ON_AIR_DIM() }), StrokeKind::Outside);
        let badge = Rect::from_min_size(rect.min + vec2(8.0, 8.0), vec2(26.0, 18.0));
        painter.rect_filled(badge, CORNER_SMALL, Color32::from_black_alpha(170));
        painter.text(badge.center(), Align2::CENTER_CENTER, "9:16", FontId::proportional(TEXT_SMALL), Color32::WHITE);
        let r = ui.interact(rect, ui.scope_id().with("tall_monitor"), Sense::click());
        if r.on_hover_text("The vertical version (click to set its layouts and framing in Record & stream › Vertical version)").clicked() {
            self.go("record/vertical/vertical");
        }
    }

    fn program_monitor(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let ctx = ui.ctx().clone();
        let painter = ui.painter_at(rect.expand(4.0));
        painter.rect_filled(rect, CORNER_SMALL, Color32::BLACK);
        let slot = self.engine.as_ref().unwrap().program_preview.clone();
        if let Some(tex) = self.texture(&ctx, "program", &slot) {
            painter.image(tex, rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        }
        let engine = self.engine.as_ref().unwrap();
        let recording = engine.is_recording();
        painter.rect_stroke(rect, CORNER_SMALL, Stroke::new(if recording { 3.0 } else { 1.5 }, if recording { ON_AIR() } else { ON_AIR_DIM() }), StrokeKind::Outside);
        let live = engine.switcher.live();
        if self.edit_mode && !self.preview_mode() {
            return self.edit_overlay(ui, rect, live, None);
        }
        let (badge, badge_text) = monitor_badge(rect);
        painter.rect_filled(badge, CORNER_SMALL, ON_AIR_FILL());
        bold_text(&painter, badge.center(), Align2::CENTER_CENTER, "PROGRAM", badge_text, Color32::WHITE);
        // Then the scene's name, and status chips after it (the top right is where logos usually sit).
        let auto = engine.auto_switch_enabled();
        let (auto_st, rec_since) = {
            let st = engine.status.lock_ok();
            (st.auto_switch.clone(), if let RecState::Recording { since, .. } = &st.rec { Some(*since) } else { None })
        };
        let mut chip_clicked = None;
        // A source on air with no signal, first.
        let lost: Vec<(&str, &str)> = self.scene_offline(&live).into_iter().filter_map(|i| engine.sources.get(i)).map(|s| (s.name.as_str(), if s.input.self_managed() { "" } else { ", reconnecting…" })).collect();
        let mut rest: Vec<(String, Chip)> = Vec::new();
        // Recording, where your eyes are (REC itself is at the far right).
        if let Some(since) = rec_since {
            rest.push((format!("● REC {}", fmt_clock(since.elapsed())), Chip::Rec));
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        if auto {
            let talking = auto_st.talking.iter().filter(|t| **t).count();
            let text = if auto_st.paused_for > 0.0 { format!("AUTO (paused {:.0}s)", auto_st.paused_for.ceil()) } else if talking > 0 { format!("AUTO · {talking} talking") } else { "AUTO".into() };
            rest.push((text, Chip::Auto));
        }
        if engine.virtual_camera_on() {
            rest.push(("VIRTUAL CAMERA".into(), Chip::VirtualCamera));
        }
        if self.cfg.display.output != DisplayOutput::Off {
            rest.push(("SCREEN".into(), Chip::SecondScreen));
        }
        let font = FontId::proportional(TEXT_BODY);
        let wide = |text: &str| painter.layout_no_wrap(text.to_string(), font.clone(), Color32::WHITE).size().x + 14.0;
        let at = badge.right_center() + vec2(12.0, 0.0);
        let name_w = painter.layout_no_wrap(live.name.clone(), FontId::proportional(TEXT_STATE), Color32::WHITE).size().x;
        // (The name's plate is 8 wider than its text; the rows end 10 before the edge.)
        let (first, second) = (rect.right() - 18.0 - at.x, rect.width() - 20.0);
        let (name_room, chips) = program_chips(&lost, rest, (first, second, name_w), wide, |name, room| crate::settings::shorten(ui, name, font.clone(), room));
        // (No room for a letter or two: the scene button has it.)
        let name_chip = if name_room >= name_w.min(24.0) { label_chip(&painter, at, &crate::settings::shorten(ui, &live.name, FontId::proportional(TEXT_STATE), name_room)) } else { badge };
        // Where the next chip goes, in each row.
        let mut next = [pos2(name_chip.right() + 8.0, badge.top()), pos2(badge.left(), badge.bottom() + 6.0)];
        for (text, chip, row) in chips {
            let Some(row) = row else { continue };
            let color = match chip {
                Chip::Lost => ERROR_FILL(),
                Chip::Rec => REC_LIVE(),
                Chip::Auto => ACCENT_SOLID(),
                Chip::VirtualCamera => CHIP_CAMERA(),
                Chip::SecondScreen => CHIP_SCREEN(),
            };
            let galley = painter.layout_no_wrap(text, font.clone(), Color32::WHITE);
            let r = Rect::from_min_size(next[row], vec2(galley.size().x + 14.0, 24.0));
            painter.rect_filled(r, CORNER_SMALL, color);
            painter.galley(r.min + vec2(7.0, 4.0), galley, Color32::WHITE);
            if chip == Chip::Lost {
                // (An outline too: REC beside it is a red label as well.)
                painter.rect_stroke(r, CORNER_SMALL, Stroke::new(1.0, Color32::WHITE), StrokeKind::Inside);
            }
            // (These two can be clicked: they turn off what they name.)
            if matches!(chip, Chip::VirtualCamera | Chip::SecondScreen) {
                let (id, tip) = match chip {
                    Chip::VirtualCamera => ("chip_vcam", "The virtual camera is on: other apps can pick \"Cutaway\" as their camera. Click to turn it off (⋯ beside the transitions turns it on again)."),
                    _ => ("chip_screen", "The second screen is on. Click to turn it off (⋯ beside the transitions turns it on again)."),
                };
                let hit = ui.interact(r, ui.scope_id().with(id), Sense::click()).on_hover_text(tip).on_hover_cursor(egui::CursorIcon::PointingHand);
                if hit.hovered() {
                    painter.rect_stroke(r, CORNER_SMALL, Stroke::new(1.0, Color32::WHITE), StrokeKind::Inside);
                }
                if hit.clicked() {
                    chip_clicked = Some(chip);
                }
            }
            next[row].x = r.right() + 6.0;
        }
        // Captions that only go to the stream aren't in this picture:
        // show what's being sent, so the operator can follow along.
        if let Some(c) = engine.captions().filter(|c| c.showing() && !self.cfg.captions.on_recording) {
            let text = c.text();
            if !text.is_empty() {
                let font = FontId::proportional((rect.height() * 0.045).clamp(11.0, 18.0));
                let galley = painter.layout(text, font, Color32::WHITE, rect.width() * 0.8);
                let size = galley.size();
                let at = pos2(rect.center().x - size.x / 2.0, rect.bottom() - size.y - rect.height() * 0.07);
                painter.rect_filled(Rect::from_min_size(at, size).expand(6.0), CORNER_SMALL, Color32::from_black_alpha(190));
                painter.galley(at, galley, Color32::WHITE);
                let tag = Rect::from_min_size(pos2(at.x - 6.0, at.y - 26.0), vec2(88.0, 16.0));
                painter.text(tag.left_center(), Align2::LEFT_CENTER, "CC · stream only", FontId::proportional(TEXT_SMALL), Color32::from_white_alpha(170));
            }
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        }
        if engine.switcher.in_transition() || auto {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        }
        match chip_clicked {
            Some(Chip::VirtualCamera) => self.toggle_virtual_camera(),
            Some(Chip::SecondScreen) => self.set_second_screen(false),
            _ => {}
        }
    }

    /// Frames over the program monitor that can be dragged and resized.
    /// `badge` is the PREVIEW label, drawn over them: names stop at it.
    fn edit_overlay(&mut self, ui: &mut egui::Ui, rect: Rect, live: Scene, badge: Option<Rect>) {
        let ctx = ui.ctx().clone();
        let painter = ui.painter_at(rect.expand(4.0));
        let engine = self.engine.as_ref().unwrap();
        let names: Vec<String> = engine.sources.iter().map(|s| s.name.clone()).collect();
        let mut scene = live;
        // Each source's shape (after its own crop), for moving its picture.
        let aspects: Vec<f32> = engine.sources.iter().enumerate().map(|(i, s)| self.cfg.sources.get(i).map(|c| c.look.cropped_aspect(s.size.0 as f32 / s.size.1.max(1) as f32)).unwrap_or(16.0 / 9.0)).collect();
        let canvas = engine.info.canvas;
        let to_screen = |l: &Layer| Rect::from_min_size(rect.min + vec2(l.x * rect.width(), l.y * rect.height()), vec2(l.w * rect.width(), l.h * rect.height()));
        let handle = 12.0;
        let id = ui.scope_id().with("program_edit");
        let resp = ui.interact(rect, id, Sense::click_and_drag());
        let pointer = resp.interact_pointer_pos().or(resp.hover_pos());
        let hit_at = |layers: &[Layer], p: egui::Pos2| layers.iter().enumerate().rev().find(|(_, l)| to_screen(l).contains(p)).map(|(i, _)| i);

        // Scrolling over a frame zooms its picture; double-clicking it
        // switches between fitting and filling the frame.
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if resp.hovered() && scroll.abs() > 0.1 {
            if let Some(i) = pointer.and_then(|p| hit_at(&scene.layers, p)) {
                self.selected_layer = Some(i);
                let zoom = (scene.layers[i].zoom * (scroll * 0.004).exp()).clamp(1.0, crate::scene::MAX_ZOOM);
                // (As far out or in as it goes already: nothing to undo.)
                if zoom != scene.layers[i].zoom {
                    self.remember_edit(format!("Zoom {}", names.get(scene.layers[i].source).map(String::as_str).unwrap_or("frame")));
                    scene.layers[i].zoom = zoom;
                    self.apply_edit(scene.clone());
                }
            }
        }
        if resp.double_clicked() {
            if let Some(i) = pointer.and_then(|p| hit_at(&scene.layers, p)) {
                let name = names.get(scene.layers[i].source).cloned().unwrap_or_default();
                self.remember_edit(if scene.layers[i].fill { format!("Fit {name}") } else { format!("Fill with {name}") });
                scene.layers[i].fill = !scene.layers[i].fill;
                self.selected_layer = Some(i);
                self.apply_edit(scene.clone());
            }
        }

        // Right-click a frame: show another source in it.
        if resp.secondary_clicked() {
            self.selected_layer = pointer.and_then(|p| hit_at(&scene.layers, p));
        }
        if let Some(i) = self.selected_layer.filter(|&i| i < scene.layers.len()) {
            let current = scene.layers[i].source;
            let mut to = None;
            let mut share = false;
            resp.context_menu(|ui| {
                ui.label(RichText::new("Swap for").strong());
                swap_list(ui, &scene, current, &names, &mut to);
                ui.separator();
                share = framing_button(ui, frames::others_showing(&self.scenes, &scene.name, current));
            });
            if share {
                self.share_framing(&scene.name, scene.layers[i]);
            }
            if let Some(to) = to {
                let from = names.get(current).cloned().unwrap_or_default();
                self.remember_edit(format!("Swap {from} for {}", names.get(to).cloned().unwrap_or_default()));
                if scene.set_source(i, to) {
                    self.apply_edit(scene.clone());
                }
            }
        }
        // A source dragged here from the multiview goes in the frame it's
        // dropped on, as Swap for does it.
        let over = ctx.pointer_interact_pos().and_then(|p| hit_at(&scene.layers, p));
        let drop_on = resp.dnd_hover_payload::<SourceDrag>().and_then(|d| Some((over?, d.0))).filter(|(at, s)| *s < names.len() && scene.layers[*at].source != *s);
        if resp.dnd_release_payload::<SourceDrag>().is_some() {
            if let Some((at, to)) = drop_on {
                self.remember_edit(format!("Swap {} for {}", names.get(scene.layers[at].source).cloned().unwrap_or_default(), names[to]));
                scene.set_source(at, to);
                self.selected_layer = Some(at);
                self.apply_edit(scene.clone());
            }
        }
        if resp.drag_started() || resp.clicked() {
            if let Some(p) = pointer {
                let hit = scene.layers.iter().enumerate().rev().find_map(|(i, l)| {
                    let r = to_screen(l);
                    let corner = Rect::from_center_size(r.right_bottom(), vec2(handle * 2.0, handle * 2.0));
                    if corner.contains(p) {
                        Some((i, true))
                    } else if r.contains(p) {
                        Some((i, false))
                    } else {
                        None
                    }
                });
                self.selected_layer = hit.map(|h| h.0);
                if resp.drag_started() {
                    let pan = self.pan_tool || ui.input(|i| i.modifiers.alt);
                    self.drag = hit.map(|(layer, resize)| Drag { layer, resize: resize && !pan, pan, scene: scene.name.clone(), start: scene.layers[layer], by: egui::Vec2::ZERO });
                    if let Some(d) = &self.drag {
                        let name = scene.layers.get(d.layer).and_then(|l| names.get(l.source)).cloned().unwrap_or_default();
                        let label = if d.pan { format!("Move the picture of {name}") } else if d.resize { format!("Resize {name}") } else { format!("Move {name}") };
                        self.remember_edit(label);
                    }
                }
            }
        }
        // The lines the frame being dragged has snapped to.
        let mut guides = frames::Lines::default();
        // (Another scene to edit, or another source in the frame, ends it.)
        self.drag.take_if(|d| d.scene != scene.name || scene.layers.get(d.layer).is_none_or(|l| l.source != d.start.source));
        if let Some(d) = &mut self.drag {
            if resp.dragged() {
                let delta = resp.drag_delta();
                d.by += delta;
                let by = [d.by.x / rect.width().max(1.0), d.by.y / rect.height().max(1.0)];
                let (keep_shape, free) = ui.input(|i| (i.modifiers.shift, i.modifiers.command));
                // (⌘/Ctrl held: exactly where it's put.)
                let lines = if free || d.pan { frames::Lines::default() } else { frames::snap_lines(&scene.layers, d.layer) };
                let l = &mut scene.layers[d.layer];
                if d.pan {
                    // The picture follows the pointer.
                    let aspect = aspects.get(l.source).copied().unwrap_or(16.0 / 9.0);
                    let k = canvas.0 as f32 / rect.width().max(1.0);
                    l.pan(delta.x * k, delta.y * k, canvas, aspect);
                } else {
                    let (to, on) = if d.resize { frames::resized(&d.start, by, keep_shape, &lines) } else { frames::moved(&d.start, by, &lines) };
                    (l.x, l.y, l.w, l.h) = (to.x, to.y, to.w, to.h);
                    guides = on;
                }
                self.apply_edit(scene.clone());
            }
            if resp.drag_stopped() {
                self.drag = None;
            }
        }
        for (i, l) in scene.layers.iter().enumerate() {
            let r = to_screen(l);
            let selected = self.selected_layer == Some(i);
            // (On the picture: the same in every look.)
            let color = if selected { AMBER_BRIGHT() } else { DARK.accent };
            painter.rect_stroke(r, 0.0, Stroke::new(if selected { 2.5 } else { 1.5 }, color), StrokeKind::Inside);
            // What's written on a frame stays on it, and off the frames in
            // front of it: the name is cut with …, and a small frame leaves
            // out FILL (the bar above says it too).
            let name = names.get(l.source).cloned().unwrap_or_else(|| format!("Source {}", l.source + 1));
            let front: Vec<Rect> = scene.layers[i + 1..].iter().map(to_screen).chain(badge.map(|b| b.expand(2.0))).collect();
            // (A frame partly off the picture: on the part that's in it.)
            let seen = r.intersect(rect);
            let line = Rect::from_min_max(seen.min + vec2(3.0, 2.0), pos2(seen.right() - 3.0, seen.top() + 24.0));
            let mut name_to = seen.right() - 6.0;
            for f in front.iter().filter(|f| f.intersects(line)) {
                name_to = name_to.min(f.left() - 6.0);
            }
            let tag_font = FontId::proportional(TEXT_SMALL);
            let tag = l.crops().then(|| {
                let text = match (l.fill, l.zoom > 1.0001) {
                    (true, true) => format!("FILL · {:.1}×", l.zoom),
                    (true, false) => "FILL".to_string(),
                    _ => format!("{:.1}×", l.zoom),
                };
                painter.layout_no_wrap(text, tag_font.clone(), Color32::WHITE)
            });
            let tag = tag.map(|g| (Rect::from_min_size(pos2(seen.right() - 6.0 - g.size().x, seen.top() + 5.0), g.size()), g)).filter(|(at, _)| name_to >= at.right() && at.left() - 12.0 - (seen.left() + 6.0) >= 110.0);
            if let Some((at, _)) = &tag {
                name_to = at.left() - 12.0;
            }
            if name_to - (seen.left() + 6.0) >= 14.0 && seen.height() >= 24.0 {
                let shown = crate::settings::shorten(ui, &name, FontId::proportional(TEXT_BODY), name_to - (seen.left() + 6.0));
                let g = painter.layout_no_wrap(shown, FontId::proportional(TEXT_BODY), Color32::WHITE);
                let at = Rect::from_min_size(seen.min + vec2(6.0, 5.0), g.size());
                painter.rect_filled(at.expand(3.0), CORNER_SMALL, Color32::from_black_alpha(150));
                painter.galley(at.min, g, Color32::WHITE);
            }
            if let Some((at, g)) = tag {
                painter.rect_filled(at.expand(3.0), CORNER_SMALL, Color32::from_black_alpha(150));
                painter.galley(at.min, g, Color32::WHITE);
            }
            let corner = Rect::from_min_max(r.right_bottom() - vec2(handle, handle), r.right_bottom());
            painter.rect_filled(corner, CORNER_SMALL, color);
        }
        // Where it snapped, right across the monitor. (Drawn on the desk's
        // monitor only: the program itself never has them.)
        for (width, color) in [(4.0, Color32::from_black_alpha(140)), (2.0, GUIDE())] {
            for x in &guides.x {
                let x = rect.left() + x * rect.width();
                painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(width, color));
            }
            for y in &guides.y {
                let y = rect.top() + y * rect.height();
                painter.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], Stroke::new(width, color));
            }
        }
        // A source held over a frame: the frame lights up, and the name by
        // the pointer says what letting go does.
        self.drop_says = None;
        if let Some((at, to)) = drop_on.filter(|_| egui::DragAndDrop::has_payload_of_type::<SourceDrag>(&ctx)) {
            let r = to_screen(&scene.layers[at]).intersect(rect);
            painter.rect_filled(r, 0.0, ACCENT().gamma_multiply(0.45));
            painter.rect_stroke(r, 0.0, Stroke::new(4.0, Color32::WHITE), StrokeKind::Inside);
            let there = names.get(scene.layers[at].source).map(String::as_str).unwrap_or("this one");
            self.drop_says = Some(if scene.layer_for(to).is_some() { format!("{} ⇄ {there}", names[to]) } else { format!("Show {} here", names[to]) });
        }
        if resp.hovered() {
            let panning = self.drag.as_ref().is_some_and(|d| d.pan) || (self.drag.is_none() && (self.pan_tool || ui.input(|i| i.modifiers.alt)));
            ctx.set_cursor_icon(if panning {
                egui::CursorIcon::Move
            } else if self.drag.as_ref().is_some_and(|d| d.resize) {
                egui::CursorIcon::ResizeNwSe
            } else {
                egui::CursorIcon::Grab
            });
        }
    }

    /// "Use this framing in every scene": the picture in `frame` (of the
    /// scene called `edited`) is fitted or filled, zoomed and centred the
    /// same way wherever else its source shows. One step to undo. What's on
    /// air stays as it is until it's taken again.
    fn share_framing(&mut self, edited: &str, frame: Layer) {
        let name = self.cfg.sources.get(frame.source).map(|s| s.name.clone()).unwrap_or_else(|| format!("Source {}", frame.source + 1));
        let mut scenes = self.scenes.clone();
        let n = frames::share_framing(&mut scenes, edited, &frame);
        if n == 0 {
            let none = frames::others_showing(&self.scenes, edited, frame.source) == 0;
            self.toast(if none { format!("No other scene shows {name}") } else { format!("{name} is framed like this in every scene already") }, false);
            return;
        }
        self.remember(undo::Kind::Scenes, format!("Use the framing of {name} in every scene"));
        self.scenes = scenes;
        self.scenes_dirty = true;
        self.toast(format!("{name} is framed like this in {n} other scene{} now", if n == 1 { "" } else { "s" }), false);
    }

    /// The scene Edit layout works on: the one in preview with Preview on
    /// (the program stays as it is until Take), else the one on air.
    fn edit_target(&self) -> Option<Scene> {
        let e = self.engine.as_ref()?;
        if self.preview_mode() {
            e.switcher.preview()
        } else {
            Some(e.switcher.live())
        }
    }

    /// Show an edit where it's being made: in preview, or on air.
    fn show_edit(&self, scene: Scene) {
        if let Some(e) = &self.engine {
            if self.preview_mode() {
                e.switcher.set_preview(Some(scene));
            } else {
                e.switcher.set_live(scene);
            }
        }
    }

    /// Remember how things are before a change in Edit layout. A source put
    /// full screen by itself isn't a scene, so there'd be nowhere to keep
    /// the change: it becomes one first, at the end of the scenes (a step
    /// of its own to undo).
    fn remember_edit(&mut self, label: impl Into<String>) {
        if let Some(shot) = self.edit_target().filter(|t| !self.scenes.iter().any(|s| s.name == t.name)) {
            self.remember(undo::Kind::Scenes, format!("New scene {}", shot.name));
            self.toast(format!("{} is a scene of its own now, at the end of the scenes", shot.name), false);
            self.scenes.push(shot);
            self.scenes_dirty = true;
        }
        self.remember(undo::Kind::Scenes, label);
    }

    fn apply_edit(&mut self, scene: Scene) {
        self.show_edit(scene.clone());
        if let Some(s) = self.scenes.iter_mut().find(|s| s.name == scene.name) {
            *s = scene;
            self.scenes_dirty = true;
        }
    }

    fn edit_toolbar(&mut self, ui: &mut egui::Ui) {
        let Some(engine) = &self.engine else { return };
        let Some(mut scene) = self.edit_target() else { return };
        let in_preview = self.preview_mode();
        let names: Vec<String> = engine.sources.iter().map(|s| s.name.clone()).collect();
        let inputs: Vec<String> = engine.audio.iter().map(|a| a.name.clone()).collect();
        let cue_suggestions = control::suggestions(&self.cfg);
        let mut changed = false;
        let mut new_scene: Option<Scene> = None;
        // A frame given another source (its own undo step).
        let mut swapped = false;
        // A frame placed or sized by typing (what the undo step is called),
        // and one whose framing goes to the other scenes.
        let mut measured_as: Option<String> = None;
        let mut share: Option<Layer> = None;
        let canvas = engine.info.canvas;
        // ＋ New scene: blank or from a layout (or every layout the show
        // has no scene for, at once).
        let mut fresh: Vec<Scene> = Vec::new();
        let mut delete = false;
        let (mut undo_clicked, mut redo_clicked) = (false, false);
        let old_name = scene.name.clone();
        let mut rename_clash = None;
        // The keys as they're set now (numbers audit #22).
        let (undo_key, redo_key) = (self.key_hint(Builtin::Undo), self.key_hint(Builtin::Redo));
        let mut preview_on = false;
        let (take_key, cut_key) = (self.key_hint(Builtin::Take), self.key_hint(Builtin::CutPreview));
        let mut take_clicked: Option<bool> = None;
        // What's being edited (red ON AIR with Preview off: forensics edit
        // #1), then Undo / Redo / Done. (No Save: scene edits save as you go,
        // like every other page.)
        // (Narrow: Undo and Redo are only their arrows, then PREVIEW is left to
        // the label on the picture; TAKE and CUT always show.)
        let row = ui.available_width();
        let (arrows, tiny) = (row < 480.0, row < 330.0);
        // (Narrower than all that still needs: Redo goes under SCENE's ⋯,
        // then ON AIR loses its dot. Nothing is ever drawn over Undo.)
        let (redo_away, dotless) = edit_bar_fit(ui, row, in_preview);
        let (redo_tip, can_redo) = (
            match self.history.can_redo() {
                Some(l) => format!("Redo: {l}{redo_key}"),
                None => format!("Nothing to redo{redo_key}"),
            },
            self.history.can_redo().is_some(),
        );
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Done").on_hover_text("Back to Switch (Esc). Your changes are saved as you make them.").clicked() {
                    self.edit_mode = false;
                }
                if !redo_away && ui.add_enabled(can_redo, egui::Button::new(if arrows { "↷" } else { "↷ Redo" })).on_hover_text(&redo_tip).clicked() {
                    redo_clicked = true;
                }
                if ui.add_enabled(self.history.can_undo().is_some(), egui::Button::new(if arrows { "↶" } else { "↶ Undo" })).on_hover_text(match self.history.can_undo() {
                    Some(l) => format!("Undo: {l}{undo_key}"),
                    None => format!("Nothing to undo{undo_key}"),
                }).clicked() {
                    undo_clicked = true;
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    if in_preview {
                        let chip = egui::Button::new(RichText::new("PREVIEW").strong().size(TEXT_BODY).color(Color32::WHITE)).fill(GREEN_DIM()).sense(Sense::hover());
                        if !tiny {
                            ui.add(chip);
                        }
                        // (Here while editing, rather than over the frames.)
                        if ui.add(egui::Button::new(RichText::new("TAKE").strong().size(TEXT_BODY).color(Color32::WHITE)).fill(TAKE())).on_hover_text(format!("{} to program{}", self.cfg.transition.mode.label(), take_key)).clicked() {
                            take_clicked = Some(false);
                        }
                        if ui.add(egui::Button::new(RichText::new("CUT").strong().size(TEXT_BODY).color(TEXT_STRONG()))).on_hover_text(format!("Straight to program{cut_key}")).clicked() {
                            take_clicked = Some(true);
                        }
                        let what = format!("{}: the program stays as it is until you Take", scene.name);
                        if ui.available_width() > 60.0 {
                            ui.add(egui::Label::new(RichText::new(what).color(GREEN()).size(TEXT_BODY)).truncate()).on_hover_text("With Preview on you edit the next shot. Take (or Cut) puts it on air.");
                        }
                    } else {
                        let chip = egui::Button::new(RichText::new(if dotless { "ON AIR" } else { "● ON AIR" }).strong().size(TEXT_BODY).color(Color32::WHITE)).fill(ON_AIR_FILL()).sense(Sense::hover());
                        ui.add(chip).on_hover_text("You're editing the scene on air: the recording and the stream show each change");
                        if ui.button(if tiny { "Preview" } else { "Edit in preview" }).on_hover_text("Turn on Preview: edit the next shot without it showing, then Take it").clicked() {
                            preview_on = true;
                        }
                        let what = format!("{}: changes show at once", scene.name);
                        if ui.available_width() > 60.0 {
                            ui.add(egui::Label::new(RichText::new(what.clone()).color(TEXT_STRONG()).size(TEXT_BODY)).truncate()).on_hover_text(format!("{what}, in the recording and the stream"));
                        }
                    }
                });
            });
        });
        // PICTURE and SCENE side by side where both fit whole, else each on
        // a line of its own. A line that's too narrow for a group says less,
        // rather than going on to another line: shorter words and a shorter
        // slider, then no slider, then no heading; SCENE puts what it's
        // short of room for under ⋯. The scene's name gets what's left.
        let (avail, gap) = (ui.available_width(), ui.spacing().item_spacing.x);
        let (pad, body) = (ui.spacing().button_padding.x * 2.0, egui::TextStyle::Button.resolve(ui.style()));
        let wide = |ui: &egui::Ui, words: &[&str]| words.iter().map(|w| ui.painter().layout_no_wrap(w.to_string(), body.clone(), Color32::WHITE).size().x + pad + gap).sum::<f32>();
        let heading = |ui: &egui::Ui, t: &str| ui.painter().layout_no_wrap(t.to_string(), FontId::proportional(TEXT_SMALL), Color32::WHITE).size().x + gap;
        let picture_words = [["Fit in frame", "Fill frame", "✥ Move picture", "Reset picture"], ["Fit", "Fill", "✥ Move", "Reset"], ["Fit", "Fill", "✥ Move", "Reset"], ["Fit", "Fill", "✥", "Reset"]];
        let sliders = [90.0, 50.0, 0.0, 0.0];
        let picture_wide = |ui: &egui::Ui, step: usize| {
            let slider = if sliders[step] > 0.0 { sliders[step] + gap } else { 0.0 };
            wide(ui, &picture_words[step]) + slider + ZOOM_BOX + if step < 3 { heading(ui, "PICTURE") } else { 0.0 } + TOOL_GROUP_SIDES
        };
        // (Without the name, whose box is NAME_LEAST wide or more.)
        let has_layout = scene.preset.is_some();
        let scene_wide = |ui: &egui::Ui, step: usize| {
            let words: &[&str] = match step {
                0 if has_layout => &["Audio (9)", "Also run…", "＋ New scene", crate::settings::RESET_TO_LAYOUT, "Duplicate", "Remove"],
                0 => &["Audio (9)", "Also run…", "＋ New scene", "Duplicate", "Remove"],
                1 => &["Audio (9)", "Also run…", "＋ New scene", "⋯"],
                _ => &["Audio (9)", "⋯"],
            };
            wide(ui, words) + if step < 2 { heading(ui, "SCENE") } else { 0.0 } + TOOL_GROUP_SIDES
        };
        let beside = picture_wide(ui, 0) + gap + scene_wide(ui, 0) + 120.0 <= avail;
        let picture_step = (0..3).find(|s| beside || picture_wide(ui, *s) <= avail).unwrap_or(3);
        let scene_step = (0..2).find(|s| beside || scene_wide(ui, *s) + NAME_LEAST <= avail).unwrap_or(2);
        let name_room = avail - scene_wide(ui, scene_step) - if beside { picture_wide(ui, 0) + gap } else { 0.0 };
        // The selected frame (its own row, FRAME, shows only then: below).
        let sel = self.selected_layer.filter(|&i| i < scene.layers.len());
        ui.horizontal_wrapped(|ui| {
            // Picture: the picture in the selected frame, fitted or filling,
            // its zoom, and moving it (always there, so the bar doesn't
            // change size on a click).
            tool_group(ui, (picture_step < 3).then_some("PICTURE"), |ui| {
                let words = picture_words[picture_step];
                ui.spacing_mut().slider_width = sliders[picture_step];
                let on = sel.is_some();
                let mut none = Layer::at(0, 0.0, 0.0, 1.0, 1.0);
                let l = match sel {
                    Some(i) => &mut scene.layers[i],
                    None => &mut none,
                };
                if ui.add_enabled(on, egui::Button::selectable(!l.fill && on, words[0])).on_hover_text("Show the whole picture inside its frame (bars where the frame is another shape)").on_disabled_hover_text("Click a frame first").clicked() {
                    l.fill = false;
                    changed = true;
                }
                if ui.add_enabled(on, egui::Button::selectable(l.fill, words[1])).on_hover_text("The picture fills its frame, cropped to the frame's shape (or double-click the frame). The frame stays the size it is: Whole screen, under FRAME, makes the frame itself bigger.").on_disabled_hover_text("Click a frame first").clicked() {
                    l.fill = true;
                    changed = true;
                }
                let tip = "Zoom (or scroll over the frame)";
                if sliders[picture_step] > 0.0 && ui.add_enabled(on, egui::Slider::new(&mut l.zoom, 1.0..=crate::scene::MAX_ZOOM).step_by(0.05).show_value(false)).on_hover_text(tip).changed() {
                    changed = true;
                }
                // (Its box as tall as the buttons beside it.)
                ui.spacing_mut().interact_size = vec2(ZOOM_BOX - gap, TOOL_HEIGHT);
                if ui.add_enabled(on, egui::DragValue::new(&mut l.zoom).range(1.0..=crate::scene::MAX_ZOOM).speed(0.02).fixed_decimals(1).suffix("×")).on_hover_text(tip).changed() {
                    changed = true;
                }
                // Moving the picture inside its frame, without holding Alt
                // (route map #5): on until clicked again.
                let pan_tip = format!("Drag inside a frame to move the picture in it, once it's zoomed or set to Fill frame (or hold {} while dragging). Click again to move frames.", if cfg!(target_os = "macos") { "Option" } else { "Alt" });
                if ui.selectable_label(self.pan_tool, words[2]).on_hover_text(pan_tip).clicked() {
                    self.pan_tool = !self.pan_tool;
                }
                if ui.add_enabled(on && (l.crops() || l.focus != [0.5, 0.5]), egui::Button::new(words[3])).on_hover_text("This frame's picture back to Fit in frame, no zoom, centred. The frame and the rest of the scene stay as they are.").clicked() {
                    (l.fill, l.zoom, l.focus) = (false, 1.0, [0.5, 0.5]);
                    changed = true;
                }
            });
            if !beside {
                ui.end_row();
            }
            // Scene: its name, sound and what else it runs, and the scene
            // itself. (Its sources are frames: FRAME, below.)
            tool_group(ui, (scene_step < 2).then_some("SCENE"), |ui| {
                let mut name = match &self.scene_name_edit {
                    Some((of, text)) if *of == old_name => text.clone(),
                    _ => scene.name.clone(),
                };
                // (As wide as the name, as far as there's room.)
                let font = egui::TextStyle::Body.resolve(ui.style());
                let whole = ui.painter().layout_no_wrap(name.clone(), font, Color32::WHITE).size().x + 24.0;
                let name_w = whole.max(120.0).min(name_room - gap).max(44.0);
                let r = ui.add(egui::TextEdit::singleline(&mut name).desired_width(name_w - 8.0)).on_hover_text("The scene's name");
                if r.changed() {
                    self.scene_name_edit = Some((old_name.clone(), name.clone()));
                }
                if r.lost_focus() {
                    if let Some((_, text)) = self.scene_name_edit.take().filter(|(of, _)| *of == old_name) {
                        let text = text.trim();
                        if text.is_empty() || text == old_name {
                            // Nothing to do: the old name stays.
                        } else if self.scenes.iter().any(|s| s.name != old_name && s.name.eq_ignore_ascii_case(text)) {
                            rename_clash = Some(text.to_string());
                        } else {
                            scene.name = text.to_string();
                            changed = true;
                        }
                    }
                }
                // Scene audio (inputs it turns on or off) and Also run (its
                // cues): the same menus as Scenes › Scenes.
                changed |= crate::settings::scene_audio_menu(ui, &mut scene, &inputs);
                if scene_step < 2 {
                    changed |= crate::settings::scene_cues_menu(ui, &mut scene, &cue_suggestions);
                    fresh = crate::settings::new_scene_menu(ui, &self.cfg.sources, &self.scenes, true);
                }
                let mut rest = |ui: &mut egui::Ui| {
                    if redo_away {
                        if ui.add_enabled(can_redo, egui::Button::new("↷ Redo")).on_hover_text(&redo_tip).clicked() {
                            redo_clicked = true;
                        }
                        ui.separator();
                    }
                    if scene_step == 2 {
                        changed |= crate::settings::scene_cues_menu(ui, &mut scene, &cue_suggestions);
                        fresh = crate::settings::new_scene_menu(ui, &self.cfg.sources, &self.scenes, true);
                        ui.separator();
                    }
                    // From a layout: put its frames back (Undo brings the edit
                    // back).
                    if let Some(p) = scene.preset {
                        let back = crate::scene::reset_layers(&scene, &self.cfg.sources);
                        let differs = back.as_ref().is_some_and(|l| *l != scene.layers);
                        let tip = crate::settings::reset_to_layout_tip(p, back.is_some(), differs, true);
                        if ui.add_enabled(differs, egui::Button::new(crate::settings::RESET_TO_LAYOUT)).on_hover_text(&tip).on_disabled_hover_text(&tip).clicked() {
                            if let Some(layers) = back {
                                scene.layers = layers;
                                self.selected_layer = None;
                                changed = true;
                            }
                        }
                    }
                    if ui.button("Duplicate").on_hover_text("A copy of this scene, to change").clicked() {
                        let mut s = scene.clone();
                        s.name = unique_name(&self.scenes, &format!("{} copy", scene.name));
                        new_scene = Some(s);
                    }
                    let kept = self.scenes.iter().any(|s| s.name == old_name);
                    if ui.add_enabled(kept && self.scenes.len() > 1, egui::Button::new("Remove")).on_hover_text("Remove this scene: Undo brings it back (it asks first if something uses it or it's on air)").on_disabled_hover_text(if kept { "The last scene can't go" } else { "This isn't one of your scenes: it's a source by itself. Change something and it becomes a scene, at the end." }).clicked() {
                        delete = true;
                    }
                };
                if scene_step == 0 {
                    rest(ui);
                } else {
                    let r = ui.menu_button("⋯", rest).response;
                    r.on_hover_text(if redo_away { "Redo, and more for this scene: duplicate it, remove it, put its layout back" } else { "More for this scene: duplicate it, remove it, put its layout back" });
                }
            });
        });
        // What the mouse does on the picture (scroll and double-click have
        // no button of their own).
        let alt = if cfg!(target_os = "macos") { "Option" } else { "Alt" };
        let cmd = if cfg!(target_os = "macos") { "⌘ " } else { "Ctrl+" };
        let hint = if self.pan_tool {
            "✥ Move picture is on: drag inside a frame or use the arrow keys to move its picture · scroll to zoom · click ✥ again to move frames".to_string()
        } else {
            format!("Drag a frame to move it, or arrow keys for a pixel (Shift: 10) · corner to resize (Shift keeps shape), or {cmd}arrows · Tab for the next frame · Backspace or Delete to remove it · {cmd}drag doesn't snap · scroll to zoom · double-click to fit or fill · right-click, or drag a source onto it, to swap the source · ✥ or {alt}-drag moves the picture · Esc when done")
        };
        // (With no room for all of it: as much of the everyday part as fits,
        // whole words, and all of it on hover.)
        let short_hints: &[&str] = if self.pan_tool { &["Drag inside a frame to move its picture · scroll to zoom"] } else { &["Drag to move · corner to resize · scroll to zoom · double-click to fit or fill · right-click to swap the source", "Drag to move · corner to resize · scroll to zoom", "Drag to move · scroll to zoom"] };
        // One line, always as tall: FRAME with Add source, and beside it
        // Remove and the rest when a frame is selected, then what the mouse
        // does. (Its height never changes, so the picture doesn't move under
        // the mouse as you pick a frame.)
        ui.horizontal(|ui| {
            ui.set_min_height(26.0);
            // (Narrow: To front and Whole screen are under ⋯, then Remove too.)
            let (few, fewer) = (ui.available_width() < 545.0, ui.available_width() < 370.0);
            if !fewer {
                ui.label(RichText::new("FRAME").color(TEXT_DIM()).size(TEXT_SMALL).strong());
            }
            // A source's frame (each source once per scene: the program
            // has one picture of each).
            egui::ComboBox::from_id_salt("add_layer").selected_text("Add source").show_ui(ui, |ui| {
                for (i, n) in names.iter().enumerate() {
                    let there = scene.layers.iter().any(|l| l.source == i);
                    if ui.add_enabled(!there, egui::Button::selectable(false, n)).on_disabled_hover_text("Already in this scene").clicked() {
                        scene.layers.push(Layer::at(i, 0.3, 0.3, 0.4, 0.4));
                        changed = true;
                    }
                }
            })
            .response
            .on_hover_text("A new frame in this scene, showing the source you pick");
            if let Some(i) = sel {
                // What the three buttons do, here or under ⋯ (1: Remove, 2: To
                // front, 3: Whole screen).
                let mut act = 0;
                let buttons = |ui: &mut egui::Ui, which: std::ops::RangeInclusive<usize>, act: &mut i32| {
                    for (k, label, tip) in [(1, "Remove", "Take this frame (and its source) out of the scene (Backspace or Delete)"), (2, "To front", "In front of the other frames"), (3, "Whole screen", "Make this frame cover the whole program picture")] {
                        if which.contains(&k) && ui.button(label).on_hover_text(tip).clicked() {
                            *act = k as i32;
                        }
                    }
                };
                buttons(ui, if fewer { 0..=0 } else if few { 1..=1 } else { 1..=3 }, &mut act);
                {
                    // Another source in this frame (trading places with
                    // it if it's in the scene already).
                    let at = self.selected_layer.unwrap_or(i);
                    if let Some(to) = swap_menu(ui, &scene, at, &names) {
                        let from = names.get(scene.layers[at].source).cloned().unwrap_or_default();
                        if scene.set_source(at, to) {
                            self.remember_edit(format!("Swap {from} for {}", names.get(to).cloned().unwrap_or_default()));
                            swapped = true;
                        }
                    }
                    // Its exact place and size: beside the buttons where
                    // they fit, else under ⋯.
                    let source = scene.layers[at].source;
                    let name = names.get(source).cloned().unwrap_or_else(|| format!("Source {}", source + 1));
                    let inline = ui.available_width() >= MEASURES_FROM;
                    if inline {
                        measured_as = measure_boxes(ui, (&old_name, at), &mut scene.layers[at], &name, canvas);
                    }
                    let more = ui.button("⋯");
                    let mut pressed = false;
                    egui::Popup::menu(&more).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                        if few {
                            buttons(ui, if fewer { 1..=3 } else { 2..=3 }, &mut act);
                            if act != 0 {
                                ui.close();
                            }
                            ui.separator();
                        }
                        if !inline {
                            ui.label(RichText::new("Place and size, in pixels").strong());
                            ui.horizontal(|ui| measured_as = measure_boxes(ui, (&old_name, at), &mut scene.layers[at], &name, canvas));
                            ui.separator();
                        }
                        pressed = framing_button(ui, frames::others_showing(&self.scenes, &old_name, source));
                    });
                    more.on_hover_text(if inline { "Use this frame's framing in the other scenes" } else { "This frame's exact place and size, and its framing in the other scenes" });
                    share = pressed.then(|| scene.layers[at]);
                    changed |= measured_as.is_some();
                }
                match act {
                    1 => {
                        scene.layers.remove(i);
                        self.selected_layer = None;
                        changed = true;
                    }
                    2 => {
                        let l = scene.layers.remove(i);
                        scene.layers.push(l);
                        self.selected_layer = Some(scene.layers.len() - 1);
                        changed = true;
                    }
                    3 => {
                        let l = &mut scene.layers[i];
                        (l.x, l.y, l.w, l.h) = (0.0, 0.0, 1.0, 1.0);
                        changed = true;
                    }
                    _ => {}
                }
                ui.add_space(6.0);
            } else {
                ui.add_space(6.0);
            }
            let room = ui.available_width();
            let fits = |t: &&str| ui.painter().layout_no_wrap(t.to_string(), FontId::proportional(TEXT_SMALL), Color32::WHITE).size().x <= room;
            let short = std::iter::once(hint.as_str()).chain(short_hints.iter().copied()).chain(["? Mouse and keys", "?"]).find(fits);
            if let Some(short) = short {
                ui.add(egui::Label::new(RichText::new(short).color(TEXT_DIM()).size(TEXT_SMALL)).truncate()).on_hover_text(&hint);
            }
        });
        if let Some(n) = rename_clash {
            self.toast(format!("There's already a scene called {n}"), true);
        }
        if fresh.len() > 1 {
            // Add missing layouts: all at the end, one step to undo. What's
            // being edited stays as it is.
            self.remember(undo::Kind::Scenes, "Add missing layouts");
            let n = fresh.len();
            self.scenes.extend(fresh);
            self.scenes_dirty = true;
            self.toast(format!("{n} scenes added at the end of the scenes"), false);
        } else if let Some(s) = fresh.pop() {
            // Added at the end, so no scene's number changes. With Preview on
            // it goes in preview to edit; never on air.
            self.remember(undo::Kind::Scenes, format!("New scene {}", s.name));
            self.scenes.push(s.clone());
            self.scenes_dirty = true;
            if in_preview {
                self.show_edit(s);
                self.selected_layer = None;
            } else {
                self.toast(format!("{} is at the end of the scenes: take it to edit it", s.name), false);
            }
        }
        if delete && self.scenes.len() > 1 {
            // Asked first (confirm_dialog) only when something uses it or
            // it's on air; otherwise it goes, and Undo brings it back.
            if self.scene_remove_asks(&old_name) {
                self.confirm = Some(Confirm::DeleteScene(old_name.clone()));
            } else {
                self.delete_scene(&old_name);
            }
        }
        if preview_on {
            // As the bank's Preview: what's on air goes in preview to edit.
            self.cfg.transition.preview_mode = true;
            self.cfg_dirty = true;
            self.mv_selected = None;
        }
        if changed || new_scene.is_some() {
            let label = if new_scene.is_some() {
                format!("Duplicate scene {old_name}")
            } else if scene.name != old_name {
                format!("Rename scene {old_name}")
            } else if let Some(label) = measured_as {
                label
            } else {
                format!("Edit scene {old_name}")
            };
            if changed {
                self.remember_edit(label);
            } else {
                self.remember(undo::Kind::Scenes, label);
            }
        }
        let before = self.scene_names();
        if changed || swapped {
            self.show_edit(scene.clone());
            if let Some(s) = self.scenes.iter_mut().find(|s| s.name == old_name) {
                *s = scene;
            }
            self.scenes_dirty = true;
        }
        if let Some(s) = new_scene {
            self.scenes.push(s.clone());
            self.scenes_dirty = true;
            self.show_edit(s);
        }
        self.scenes_moved(&before);
        if let Some(frame) = share {
            self.share_framing(&old_name, frame);
        }
        let ctx = ui.ctx().clone();
        if let Some(cut) = take_clicked {
            self.press_take(cut);
        }
        if undo_clicked {
            self.undo(&ctx);
        }
        if redo_clicked {
            self.redo(&ctx);
        }
    }

    fn multiview(&mut self, ui: &mut egui::Ui, area: Rect) {
        let ctx = ui.ctx().clone();
        let engine = self.engine.as_ref().unwrap();
        let n = engine.sources.len();
        let tally = self.tally();
        let (gap, label_h) = (TILE_GAP, TILE_LABEL);
        let min_aspect = tallest_shape(&engine.sources);
        let (cols, tile_w) = tile_grid(area.size(), n, min_aspect);
        let total_w = cols as f32 * tile_w + gap * (cols as f32 - 1.0);
        let left = area.center().x - total_w / 2.0;
        // Offline as everywhere else says it (numbers audit #29): marked by
        // the watchdog and still not delivering.
        let why_offline = engine.status.lock_ok().why_offline.clone();
        let infos: Vec<(String, Arc<FrameSlot>, f32, bool, Option<String>)> = engine
            .sources
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let offline = engine.source_offline(i);
                let net = s.input.net.lock_ok();
                let detail = (!net.connected && !net.detail.is_empty()).then(|| net.detail.clone());
                (s.name.clone(), s.preview.clone(), s.size.1 as f32 / s.size.0 as f32, offline, detail)
            })
            .collect();
        // Guests whose connection is struggling, by source.
        let links: std::collections::HashMap<String, (crate::engine::guests::LinkQuality, String)> = if self.cfg.guests.enabled {
            crate::engine::guests::hub().guests().into_iter().filter_map(|g| Some((g.source, g.link.filter(|l| l.0 != crate::engine::guests::LinkQuality::Good)?))).collect()
        } else {
            Default::default()
        };
        let players: Vec<Option<Arc<crate::engine::player::PlayerControl>>> = (0..n).map(|i| engine.player(i)).collect();
        let framers: Vec<Option<Arc<crate::engine::framing::FramingShared>>> = engine.sources.iter().map(|s| s.input.framing().cloned()).collect();
        let lost: Vec<bool> = engine.sources.iter().map(|s| !s.slot.named.load(std::sync::atomic::Ordering::Relaxed)).collect();
        let mut clicked: Option<(usize, bool)> = None;
        let mut picked: Option<(usize, TilePick)> = None;
        let mut menu_hit = false;
        let mut put_on_air: Option<usize> = None;
        let preview_mode = self.preview_mode();
        if self.mv_selected.is_some_and(|i| i >= n || preview_mode) {
            self.mv_selected = None;
        }
        // Sources that can be split into close-ups (not ones cut from
        // another), with how many close-ups you aim each has already.
        let splittable: Vec<Option<usize>> = (0..n)
            .map(|i| {
                let s = self.cfg.sources.get(i).filter(|s| s.framed_from().is_none() && s.virtual_ptz_of().is_none())?;
                Some(self.cfg.sources.iter().filter(|c| c.virtual_ptz_of().is_some_and(|f| f.trim().eq_ignore_ascii_case(s.name.trim()))).count())
            })
            .collect();
        for (i, (name, slot, inv_aspect, offline, detail)) in infos.iter().enumerate() {
            let (r, c) = (i / cols, i % cols);
            let tile_h = tile_w * inv_aspect;
            let x = left + c as f32 * (tile_w + gap);
            // (Rows as tall as the tallest shape, so none runs into the next.)
            let y = area.top() + r as f32 * (tile_w / min_aspect + label_h + gap);
            let pic = Rect::from_min_size(pos2(x, y), vec2(tile_w, tile_h));
            let full = Rect::from_min_size(pic.min, vec2(tile_w, tile_h + label_h));
            // In Edit layout a tile can be dragged onto a frame, to show it
            // there (clicks do what they always do).
            let resp = ui.interact(full, ui.scope_id().with(("tile", i)), if self.edit_mode { Sense::click_and_drag() } else { Sense::click() });
            if self.edit_mode {
                resp.dnd_set_drag_payload(SourceDrag(i));
                if resp.dragged() {
                    drag_chip(ui, "source_drag", self.drop_says.as_deref().unwrap_or(name));
                }
            }
            let painter = ui.painter_at(full.expand(4.0));
            painter.rect_filled(pic, CORNER_SMALL, Color32::BLACK);
            if let Some(tex) = self.texture(&ctx, &format!("src{i}"), slot) {
                painter.image(tex, pic, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            }
            let wait = waiting::TileWait::of(slot, *offline, detail.is_some());
            let selected = !preview_mode && self.mv_selected == Some(i);
            let mut wait_reason = None;
            if wait != waiting::TileWait::Fine {
                // A camera that isn't allowed says so on its tile, not just NO SIGNAL.
                let why = if wait == waiting::TileWait::NoSignal { why_offline.get(name.as_str()).cloned() } else { None };
                wait_reason = waiting::wait_reason(wait, detail.as_deref().or(why.as_deref()));
                // (Not under Put on air, on the tile that's picked: its tip has it.)
                waiting::draw_tile_wait(&painter, pic, wait, wait_reason.as_deref().filter(|_| !selected), ctx.input(|i| i.time) as f32);
                if wait != waiting::TileWait::NoSignal {
                    ctx.request_repaint_after(Duration::from_millis(50));
                }
            }
            if let (waiting::TileWait::Fine, Some((q, note))) = (wait, links.get(name)) {
                waiting::draw_link_warning(&painter, pic, *q);
                if resp.hovered() {
                    resp.clone().on_hover_text(format!("{name}'s connection: {note}"));
                }
            }
            let on_air = tally.on_air(i);
            let in_preview = tally.in_preview(i);
            let bar_text = if on_air || in_preview { Color32::WHITE } else { TEXT_STRONG() };
            let bar = Rect::from_min_size(pic.left_bottom(), vec2(tile_w, label_h));
            painter.rect_filled(bar, 0.0, if on_air { ON_AIR_FILL() } else if in_preview { GREEN_DIM() } else { RAISED() });
            // ⋯ at the right of the bar: what right-click offers, where it
            // can be seen (forensics multiview #2).
            let mut right = bar.right() - 2.0;
            let player_state = players[i].as_ref().map(|p| p.state.lock_ok().clone());
            let framing_cfg = framers[i].as_ref().map(|f| f.cfg.lock_ok().clone());
            let can_split = splittable.get(i).copied().flatten().filter(|_| player_state.is_none() && framing_cfg.is_none());
            let has_menu = player_state.is_some() || framing_cfg.is_some() || can_split.is_some();
            if has_menu {
                let br = Rect::from_min_size(pos2(right - 24.0, bar.top() + 1.0), vec2(24.0, label_h - 2.0));
                let dots = ui.interact(br, ui.scope_id().with(("tile_menu", i)), Sense::click());
                painter.rect_filled(br, CORNER_SMALL, if dots.hovered() { LINE() } else { Color32::TRANSPARENT });
                painter.text(br.center(), Align2::CENTER_CENTER, "⋯", FontId::proportional(TEXT_STATE), bar_text);
                if dots.clicked() {
                    menu_hit = true;
                }
                egui::Popup::menu(&dots).show(|ui| {
                    if let Some(p) = tile_menu(ui, framing_cfg.as_ref(), player_state.as_ref(), can_split) {
                        picked = Some((i, p));
                    }
                });
                dots.on_hover_text(if player_state.is_some() { "Playlist" } else if framing_cfg.is_some() { "Who to follow, and how tight" } else if can_split.is_some_and(|has| has > 0) { "Replace its close-ups" } else { "Split into close-ups" });
                right -= 26.0;
            }
            // Whether the bar has hardly room for a name (a small tile, a
            // player's buttons): the dot is on the picture then, top right,
            // and what's written there stops short of it.
            let bar_room = right - bar.left() - if player_state.is_some() { 3.0 * 24.0 } else { 0.0 };
            // (A bar too short even for the dot beside its "…" has it there always.)
            let dot_on_picture = (on_air || in_preview) && bar_room < if wait == waiting::TileWait::Fine { 80.0 } else { 20.0 };
            let label_room = tile_w - if dot_on_picture && !links.contains_key(name) { 42.0 } else { 20.0 };
            // Media player transport.
            if let Some(st) = &player_state {
                if st.duration > 0 {
                    let k = (st.position as f32 / st.duration as f32).clamp(0.0, 1.0);
                    let track = Rect::from_min_size(pic.left_bottom() - vec2(0.0, 4.0), vec2(tile_w, 4.0));
                    painter.rect_filled(track, 0.0, Color32::from_black_alpha(160));
                    painter.rect_filled(Rect::from_min_size(track.min, vec2(tile_w * k, 4.0)), 0.0, ACCENT());
                }
                // (As many as a small tile has room for, play and pause first;
                // right-click has the rest.)
                let fit = ((right - bar.left()) / 24.0).max(0.0) as usize;
                for (glyph, cmd, tip) in [("⏭", PlayerCmd::Next, "Next"), (if st.playing { "⏸" } else { "▶" }, PlayerCmd::TogglePause, "Play / pause"), ("⇤", PlayerCmd::Restart, "From the start")].into_iter().filter(|(_, c, _)| match c { PlayerCmd::TogglePause => fit > 0, PlayerCmd::Next => fit > 1, _ => fit > 2 }) {
                    let br = Rect::from_min_size(pos2(right - 22.0, bar.top() + 1.0), vec2(22.0, label_h - 2.0));
                    let rr = ui.interact(br, ui.scope_id().with(("media", i, tip)), Sense::click());
                    painter.rect_filled(br, CORNER_SMALL, if rr.hovered() { LINE() } else { Color32::TRANSPARENT });
                    painter.text(br.center(), Align2::CENTER_CENTER, glyph, FontId::proportional(TEXT_BODY), bar_text);
                    if rr.on_hover_text(tip).clicked() {
                        picked = Some((i, TilePick::Player(cmd)));
                    }
                    right -= 24.0;
                }
                // (Not over NO SIGNAL and the like.)
                if let Some(item) = st.items.get(st.index).filter(|_| wait == waiting::TileWait::Fine) {
                    let font = FontId::proportional(TEXT_SMALL);
                    let item = crate::settings::shorten(ui, item, font.clone(), label_room);
                    let galley = painter.layout_no_wrap(item, font, Color32::WHITE);
                    let chip = Rect::from_min_size(pic.left_top() + vec2(5.0, 5.0), galley.size() + vec2(10.0, 4.0));
                    painter.rect_filled(chip, CORNER_SMALL, Color32::from_black_alpha(150));
                    painter.galley(chip.min + vec2(5.0, 2.0), galley, Color32::WHITE);
                }
            }
            // The source's name and who's in it: no number, so it can't be
            // taken for a scene key (forensics bank #2).
            let person = self.cfg.sources.get(i).map(|c| c.person.trim().to_string()).unwrap_or_default();
            let mut job = egui::text::LayoutJob::default();
            let body = FontId::proportional(TEXT_BODY);
            // On air or next: a filled or a hollow dot before the name, as the
            // bar's red or green can't be told apart by everyone. (On the
            // picture where the bar has hardly room for the name, but never
            // over NO SIGNAL and the like.)
            let mut name_left = bar.left() + 8.0;
            if on_air || in_preview {
                if !dot_on_picture {
                    // (Closer in on a small tile, so "Cam 1" stays whole.)
                    let (dot, words) = if right - bar.left() >= 80.0 { (12.0, 22.0) } else { (8.0, 15.0) };
                    tally_dot(&painter, pos2(bar.left() + dot, bar.center().y), on_air, Color32::WHITE);
                    name_left = bar.left() + words;
                } else {
                    // (Under a guest's connection warning.)
                    let at = pic.right_top() + vec2(-11.0, if links.contains_key(name) { 34.0 } else { 11.0 });
                    tally_dot_on_picture(&painter, at, on_air);
                }
            }
            // (No room beside a player's buttons on a small tile: its tip says it.)
            let room = right - name_left - 4.0;
            // "Maya" showing Maya Chen: the full name says both.
            let main = if person.to_lowercase().starts_with(&name.to_lowercase()) { &person } else { name };
            let short = crate::settings::shorten(ui, main, body.clone(), room);
            if person.is_empty() || main == &person || short != *main {
                job.append(&short, 0.0, egui::TextFormat::simple(body, bar_text));
            } else {
                job.append(name, 0.0, egui::TextFormat::simple(body.clone(), bar_text));
                job.append(&format!("  ·  {person}"), 0.0, egui::TextFormat::simple(body, if on_air { Color32::WHITE } else if in_preview { DIM_ON_PREVIEW() } else { TEXT_DIM() }));
            }
            if room >= 14.0 {
                job.wrap = egui::text::TextWrapping::truncate_at_width(room);
                let galley = ui.fonts_mut(|f| f.layout_job(job));
                painter.galley(pos2(name_left, bar.center().y - galley.size().y / 2.0), galley, bar_text);
            }
            // A close-up that follows people: who it's following ("AUTO"
            // is the scene bank's auto switching, so not that word here).
            // (Not over Reconnecting and the like.)
            if let Some(f) = framers[i].as_ref().filter(|_| wait == waiting::TileWait::Fine) {
                let cfg = framing_cfg.clone().unwrap_or_default();
                let people = f.people.load(std::sync::atomic::Ordering::Relaxed);
                let font = FontId::proportional(TEXT_SMALL);
                let width = |t: &str| painter.layout_no_wrap(t.to_string(), font.clone(), Color32::WHITE).size().x;
                // (5 px from each edge of the picture, 5 px inside the chip.)
                let problem = f.problem.lock_ok().is_some();
                if let Some(text) = following_chip(problem, people, lost[i], f.ask_who.load(std::sync::atomic::Ordering::Relaxed), cfg.shot.label(), cfg.follow.label(), label_room, width) {
                    let galley = painter.layout_no_wrap(text, font.clone(), Color32::WHITE);
                    let chip = Rect::from_min_size(pic.left_top() + vec2(5.0, 5.0), galley.size() + vec2(10.0, 4.0));
                    painter.rect_filled(chip, CORNER_SMALL, Color32::from_black_alpha(150));
                    painter.galley(chip.min + vec2(5.0, 2.0), galley, Color32::WHITE);
                }
            }
            let stroke = if selected {
                Stroke::new(3.0, ACCENT())
            } else if on_air {
                Stroke::new(3.0, ON_AIR())
            } else if in_preview {
                Stroke::new(3.0, GREEN())
            } else if resp.hovered() {
                Stroke::new(1.5, ACCENT())
            } else {
                Stroke::new(1.0, LINE())
            };
            painter.rect_stroke(full, CORNER_SMALL, stroke, StrokeKind::Outside);
            // Picked (Preview off): one button puts it on air with the transition.
            if selected {
                // (Shorter on a small tile, clear of what's written on it.)
                let (h, up) = if pic.height() < 64.0 { (20.0, 3.0) } else if pic.height() < 90.0 { (24.0, 4.0) } else { (30.0, 8.0) };
                let size = vec2((tile_w - 16.0).min(120.0), h);
                let br = Rect::from_min_size(pos2(pic.center().x - size.x / 2.0, pic.bottom() - size.y - up), size);
                let rb = ui.interact(br, ui.scope_id().with(("put_on_air", i)), Sense::click());
                painter.rect_filled(br, CORNER, if rb.hovered() { TAKE_HOVER() } else { TAKE() });
                painter.text(br.center(), Align2::CENTER_CENTER, "Put on air", FontId::proportional(TEXT_STATE), Color32::WHITE);
                let ready = self.mv_selected_at.is_none_or(|at| put_on_air_ready(at.elapsed()));
                if rb.on_hover_text(format!("{} to {name} full screen", self.cfg.transition.mode.label())).clicked() && ready {
                    put_on_air = Some(i);
                }
            }
            if resp.clicked() {
                clicked = Some((i, ui.input(|inp| inp.modifiers.shift)));
            }
            if has_menu {
                resp.context_menu(|ui| {
                    if let Some(p) = tile_menu(ui, framing_cfg.as_ref(), player_state.as_ref(), can_split) {
                        picked = Some((i, p));
                    }
                });
            }
            let base = if preview_mode {
                "Click: preview this source full screen. Shift+click: cut to it."
            } else {
                "Click: pick this source, then Put on air. Shift+click: cut to it now."
            };
            let tip = if player_state.is_some() {
                format!("{base}\n⋯ or right-click: playlist.")
            } else if framing_cfg.is_some() {
                format!("{base}\n⋯ or right-click: who to follow, and how tight.")
            } else if can_split.is_some_and(|has| has > 0) {
                format!("{base}\n⋯ or right-click: replace its close-ups.")
            } else if can_split.is_some() {
                format!("{base}\n⋯ or right-click: split into close-ups.")
            } else {
                base.to_string()
            };
            let tip = if self.edit_mode { format!("{tip}\nDrag it onto a frame to show it there.") } else { tip };
            // Its whole name first (the bar may have cut it), and the whole
            // of why there's no picture.
            let who = if person.is_empty() { name.clone() } else { format!("{name}  ·  {person}") };
            let tip = match &wait_reason {
                Some(why) => format!("{who}\n{why}\n{tip}"),
                None => format!("{who}\n{tip}"),
            };
            resp.on_hover_text(tip);
        }
        if menu_hit || put_on_air.is_some() {
            clicked = None;
        }
        match picked {
            Some((i, TilePick::Framing(f))) => {
                if let Some(s) = self.cfg.sources.get_mut(i) {
                    s.framing = f;
                    self.cfg_dirty = true;
                }
                if let Some(e) = &self.engine {
                    let _ = e.update_config(&self.cfg);
                }
                clicked = None;
            }
            Some((i, TilePick::FollowAgain)) => {
                if let Some(f) = &framers[i] {
                    f.picks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                clicked = None;
            }
            Some((i, TilePick::Player(cmd))) => {
                if let Some(p) = &players[i] {
                    p.send(cmd);
                }
                clicked = None;
            }
            Some((i, TilePick::Split(k))) => {
                // Sources › Close-ups & PTZ, with the close-ups made and waiting to be framed.
                self.go("sources/closeups/split");
                if let Some(win) = self.settings.as_mut() {
                    win.split_source(i, k);
                }
                clicked = None;
            }
            None => {}
        }
        if let Some(i) = put_on_air {
            self.mv_selected = None;
            self.show_source(i, false);
        }
        // With Preview off a click picks the tile (to look closer without
        // switching: forensics multiview #1); Shift+click still cuts.
        if let Some((i, cut)) = clicked {
            if cut || preview_mode {
                self.mv_selected = None;
                self.show_source(i, cut);
            } else {
                self.mv_selected = if self.mv_selected == Some(i) { None } else { Some(i) };
                self.mv_selected_at = Some(Instant::now());
            }
        }
    }

    /// A source full screen: its own scene if there is one. To preview in
    /// preview mode (unless cutting).
    fn show_source(&mut self, i: usize, cut: bool) {
        match self.full_screen_scene(i) {
            Some(idx) => self.press_scene(idx, cut),
            None => {
                let scene = self.source_scene(i);
                if self.preview_mode() && !cut {
                    if let Some(e) = &self.engine {
                        e.switcher.set_preview(Some(scene));
                    }
                } else {
                    self.take_scene(&scene, cut);
                }
            }
        }
    }

    /// The scene that is just source `i`, full screen, if the show has one.
    fn full_screen_scene(&self, i: usize) -> Option<usize> {
        self.scenes.iter().position(|s| s.layers.len() == 1 && s.layers[0].source == i && s.layers[0].w >= 0.999 && s.layers[0].h >= 0.999)
    }

    /// One made up for it (not kept in the bank).
    fn source_scene(&self, i: usize) -> Scene {
        let source = self.cfg.sources.get(i).map(|s| s.name.clone()).unwrap_or_else(|| format!("Source {}", i + 1));
        Scene { name: shot_name(&self.scenes, &source), layers: vec![Layer::at(i, 0.0, 0.0, 1.0, 1.0)], ..Default::default() }
    }

    // ---- scene bank -------------------------------------------------------------

    fn scene_bank(&mut self, ui: &mut egui::Ui) {
        let live_name = self.live_scene().map(|s| s.name.clone());
        let preview_name = self.engine.as_ref().and_then(|e| e.switcher.preview()).map(|p| p.name);
        let mut press: Option<(usize, bool)> = None;
        // Scenes that show a source with no signal: its names.
        let source_names: Vec<String> = self.engine.as_ref().map(|e| e.sources.iter().map(|s| s.name.clone()).collect()).unwrap_or_default();
        let no_signal: Vec<Vec<String>> = self.scenes.iter().map(|s| self.scene_offline(s).into_iter().filter_map(|i| source_names.get(i).cloned()).collect()).collect();
        let height = ui.available_height();
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new("TRANSITION").color(TEXT_DIM()).size(TEXT_SMALL));
                ui.horizontal(|ui| self.transition_row(ui));
                ui.horizontal(|ui| self.bank_toggles(ui));
            });
            ui.separator();
            // Every scene in view (forensics bank #1): one row of buttons
            // with pictures when they fit, else two rows of smaller ones
            // (name and key), or in a tall window two rows with pictures.
            // Only a long bank (more than BANK_FIT) scrolls, with "+n ›".
            let gap = ui.spacing().item_spacing.x;
            let gap_y = ui.spacing().item_spacing.y;
            let n = self.scenes.len();
            let width = ui.available_width();
            let layout = bank_layout(n, width, height, gap, gap_y, self.bank_rows > 1);
            self.bank_overflows = !bank_layout(n, width, height, gap, gap_y, false).thumbs;
            let rows = layout.rows;
            let per_row = n.div_ceil(rows).max(1);
            let mut area = egui::ScrollArea::horizontal().id_salt("bank");
            if let Some(x) = self.bank_scroll_to.take() {
                area = area.horizontal_scroll_offset(x);
            }
            let scenes = self.scenes.clone();
            let out = area.show(ui, |ui| {
                ui.vertical(|ui| {
                    for row in scenes.chunks(per_row).enumerate() {
                        ui.horizontal(|ui| {
                            for (j, s) in row.1.iter().enumerate() {
                                let i = row.0 * per_row + j;
                                let tags = (live_name.as_deref() == Some(s.name.as_str()), preview_name.as_deref() == Some(s.name.as_str()));
                                if let Some(p) = self.scene_button(ui, i, s, tags, no_signal.get(i), layout) {
                                    press = Some(p);
                                }
                            }
                        });
                    }
                });
            });
            // Scenes out of sight: a fade and an arrow at that edge (with how many), to scroll a page.
            let view = out.inner_rect;
            let (x, content) = (out.state.clamped_offset().x, out.content_size.x);
            let step = layout.button.x + gap;
            let hidden_left = ((x / step).floor().max(0.0) as usize * rows).min(n);
            let hidden_right = (((content - x - view.width()) / step).ceil().max(0.0) as usize * rows).min(n);
            let mut edge = |ui: &mut egui::Ui, left: bool, count: usize| {
                let w = 70.0;
                let r = if left { Rect::from_min_size(view.min, vec2(w, view.height())) } else { Rect::from_min_size(pos2(view.right() - w, view.top()), vec2(w, view.height())) };
                let resp = ui.interact(r, ui.scope_id().with(("bank_edge", left)), Sense::click());
                let p = ui.painter_at(r);
                let (solid, clear) = (PANEL(), PANEL().gamma_multiply(0.0));
                let mut mesh = egui::Mesh::default();
                let (a, b) = if left { (solid, clear) } else { (clear, solid) };
                mesh.colored_vertex(r.left_top(), a);
                mesh.colored_vertex(r.right_top(), b);
                mesh.colored_vertex(r.right_bottom(), b);
                mesh.colored_vertex(r.left_bottom(), a);
                mesh.add_triangle(0, 1, 2);
                mesh.add_triangle(0, 2, 3);
                p.add(mesh);
                let label = if left { format!("‹ {count}") } else { format!("+{count} ›") };
                let galley = p.layout_no_wrap(label, FontId::proportional(TEXT_STATE), TEXT_STRONG());
                let size = galley.size() + vec2(14.0, 8.0);
                let chip = if left { Rect::from_min_size(r.left_center() + vec2(2.0, -size.y / 2.0), size) } else { Rect::from_min_size(r.right_center() - vec2(size.x + 2.0, size.y / 2.0), size) };
                column::count_chip(&p, chip, galley, resp.hovered());
                let more = if count == 1 { "1 more scene".to_string() } else { format!("{count} more scenes") };
                if resp.on_hover_text(more).clicked() {
                    self.bank_scroll_to = Some(if left { (x - view.width() + step).max(0.0) } else { x + view.width() - step });
                }
            };
            if x > 1.0 {
                edge(ui, true, hidden_left.max(1));
            }
            if x + view.width() < content - 1.0 {
                edge(ui, false, hidden_right.max(1));
            }
        });
        if let Some((i, cut)) = press {
            self.hand_press_scene(i, cut);
        }
        if let Some((from, to)) = self.bank_move.take() {
            self.move_scene(from, to);
        }
    }

    /// The transitions: CUT and MIX with the length, the other four under
    /// ⋯ (the button reads WIPE ▾ and so on while one of them is picked),
    /// and Fade to black set apart at the end.
    fn transition_row(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.x = 4.0;
        let mut mode = self.cfg.transition.mode;
        let mut open_switching = false;
        for m in [TransitionMode::Cut, TransitionMode::Mix] {
            let b = ui.add(egui::Button::selectable(mode == m, RichText::new(m.label().to_uppercase()).color(if mode == m { ON_SELECTION() } else { TEXT_STRONG() }).size(TEXT_BODY)).min_size(vec2(46.0, 26.0)));
            let tip = format!("{}{}", m.describe(), self.key_hint(Builtin::Transition));
            if b.on_hover_text(tip).clicked() {
                mode = m;
            }
        }
        // The length does nothing for a cut, or for a stinger (its video sets it: numbers audit #14).
        let fixed = mode.fixed_length();
        let mut ms = self.cfg.transition.duration_ms;
        let len = ui.add_enabled(fixed.is_none(), egui::DragValue::new(&mut ms).range(0..=3000).speed(10).suffix(" ms"));
        let len = if let Some(why) = fixed { len.on_disabled_hover_text(why) } else { len.on_hover_text("Transition length: drag, or click to type") };
        if len.changed() {
            self.cfg.transition.duration_ms = ms;
            self.cfg_dirty = true;
        }
        let other = !matches!(mode, TransitionMode::Cut | TransitionMode::Mix);
        let label = if other { format!("{} ▾", mode.label().to_uppercase()) } else { "⋯".to_string() };
        let more = ui.add(egui::Button::selectable(other, RichText::new(label).color(if other { ON_SELECTION() } else { TEXT_STRONG() }).size(TEXT_BODY)).min_size(vec2(30.0, 26.0)));
        egui::Popup::menu(&more).show(|ui| {
            ui.label(RichText::new("More transitions").color(TEXT_DIM()).size(TEXT_SMALL));
            for m in [TransitionMode::Wipe, TransitionMode::Push, TransitionMode::Dip, TransitionMode::Stinger] {
                if ui.selectable_label(mode == m, m.label()).on_hover_text(m.describe()).clicked() {
                    mode = m;
                    ui.close();
                }
            }
            ui.separator();
            // The two extra outputs, each a tick that shows whether it's on.
            self.output_toggles(ui);
            ui.separator();
            if ui.button("Transition settings ›").on_hover_text("Scenes › Switching: the same transition and length, with directions, the dip colour and the stinger").clicked() {
                open_switching = true;
                ui.close();
            }
        });
        more.on_hover_text("More transitions: Wipe, Push, Dip (through a colour), Stinger (a video over the change). Also the second screen and the virtual camera");
        if mode != self.cfg.transition.mode {
            self.cfg.transition.mode = mode;
            self.cfg_dirty = true;
        }
        // Fade to black: apart from the rest, drawn as the live control it is
        // (forensics bank #3); flashes while the program is black.
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);
        let black = self.engine.as_ref().is_some_and(|e| e.is_black());
        let lit = black && (ui.input(|i| i.time) * 2.0).fract() < 0.5;
        let ftb = egui::Button::new(RichText::new(if black { "Fade up" } else { "Fade to black" }).strong().size(TEXT_BODY).color(if lit { Color32::BLACK } else { TEXT_STRONG() }))
            .fill(if lit { AMBER_BRIGHT() } else if black { AMBER_DIM() } else { RAISED() })
            .stroke(Stroke::new(1.0, if black { AMBER() } else { LINE() }))
            .min_size(vec2(104.0, 26.0));
        if black {
            // Coming back is a click.
            if ui.add(ftb).on_hover_text("The program is black: click to fade back up").clicked() {
                self.act(Action::Ftb(Toggle::Toggle));
            }
        } else {
            // Going to black takes a one-second hold, as on the phone and
            // the Stream Deck: a slip off the transitions beside it can't
            // black out the show.
            let (r, step) = hold::hold_button(ui, ftb, REC_HOLD_SECS, HOLD_FILL());
            r.on_hover_text("Hold for a second to fade the program, graphics and sound to black; click again to come back (the fade's length is in Scenes › Switching)");
            match step {
                hold::HoldStep::Done => self.act(Action::Ftb(Toggle::On)),
                hold::HoldStep::LetGo => self.toast("Hold Fade to black for a second to fade (a click alone does nothing)".into(), false),
                _ => {}
            }
        }
        if black {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        if open_switching {
            self.open_page(Section::Switching, Some("transition"));
        }
    }

    /// Under the transitions: Preview, AUTO, CC, ⟲ Back and, while
    /// recording, Replay. (Edit layout is Show's second tab, and E.)
    fn bank_toggles(&mut self, ui: &mut egui::Ui) {
        let pv = self.cfg.transition.preview_mode;
        if ui.add(egui::Button::selectable(pv, "Preview")).on_hover_text(format!("Pick the next scene in preview, then Take{} or Cut{}", self.key_hint(Builtin::Take), self.key_hint(Builtin::CutPreview))).clicked() {
            self.set_preview_mode(!pv);
        }
        // AUTO: greyed until it has rules (forensics bank #5); a click then
        // says why and links to them. The A key still turns it on and off.
        let auto = self.auto_on();
        let no_rules = self.cfg.auto_switch.rules.is_empty();
        let color = if auto { ON_SELECTION() } else if no_rules { TEXT_DIM().gamma_multiply(0.55) } else { TEXT_DIM() };
        let auto_btn = ui.add(egui::Button::selectable(auto, RichText::new("AUTO").strong().color(color)));
        if no_rules && !auto {
            let mut set_up = false;
            egui::Popup::menu(&auto_btn).show(|ui| {
                ui.set_max_width(260.0);
                ui.label("Auto-switching cuts to whoever is talking. It needs rules first: which mic goes with which scene.");
                if ui.button("Set up rules ›").clicked() {
                    set_up = true;
                    ui.close();
                }
            });
            auto_btn.on_hover_text("Auto-switching: no rules yet. Click to set them up.");
            if set_up {
                self.go("scenes/auto/rules");
            }
        } else if auto_btn.on_hover_text(format!("Switch automatically to whoever is talking{}. Rules are in Scenes › Other › Auto-switching.", self.key_hint(Builtin::Auto))).clicked() {
            self.set_auto(!auto);
        }
        if let Some(c) = self.engine.as_ref().and_then(|e| e.captions()) {
            let on = c.showing();
            let status = c.status();
            let ok = status == "listening";
            // (On but not working: black on lit amber, as amber can't be read on the blue.)
            let color = if !ok { if on { Color32::BLACK } else { AMBER() } } else if on { ON_SELECTION() } else { TEXT_DIM() };
            let mut b = egui::Button::selectable(on, RichText::new("CC").strong().color(color));
            if on && !ok {
                b = b.fill(AMBER_BRIGHT());
            }
            let tip = if ok { format!("Live captions on screen{}", self.key_hint(Builtin::Captions)) } else { format!("Live captions: {status}") };
            if ui.add(b).on_hover_text(tip).clicked() {
                c.set_showing(!on);
            }
        }
        // Back to the scene on air before this one (was Backspace only).
        let last = self.engine.as_ref().and_then(|e| e.switcher.previous()).and_then(|s| crate::scene::to_go_back_to(s, &self.scenes)).map(|s| s.name);
        let back = ui.add_enabled(last.is_some(), egui::Button::new("⟲ Back"));
        let back = match &last {
            Some(name) => back.on_hover_text(format!("Back to {name}, with the transition{}", self.key_hint(Builtin::Back))),
            None => back.on_disabled_hover_text("Back to the last scene, once there's been another on air"),
        };
        if back.clicked() {
            if let Err(e) = self.back_to_last_scene() {
                self.toast(format!("Can't go back: {e}"), false);
            }
        }
        self.bank_replay(ui);
    }

    /// Instant replay, while recording (it plays the recording back, so
    /// there's nothing to replay before then): a click plays the last
    /// seconds again as the settings say, or stops the replay that's
    /// playing; a right-click picks slow motion, an angle or a length.
    fn bank_replay(&mut self, ui: &mut egui::Ui) {
        let recording = self.engine.as_ref().is_some_and(|e| e.is_recording());
        let replaying = self.engine.as_ref().is_some_and(|e| e.replay.playing());
        if !recording && !replaying {
            return;
        }
        let b = if replaying {
            ui.add(egui::Button::new(RichText::new("Stop replay").strong().color(Color32::WHITE)).fill(ON_AIR_DIM())).on_hover_text("A replay is playing on air: click to go back to live")
        } else {
            ui.add(egui::Button::new("Replay")).on_hover_text(format!(
                "Instant replay: play the last {:.0} seconds again, on air{}. Right-click for slow motion, another camera or another length.",
                self.cfg.replay.seconds,
                if self.replay_slow { ", in slow motion" } else { "" }
            ))
        };
        if b.clicked() {
            let cmd = if replaying { crate::control::ReplayCmd::Stop } else { crate::control::ReplayCmd::Play { seconds: None, slow: self.replay_slow, angle: None } };
            if let Err(e) = self.run_action(Action::Replay(cmd)) {
                self.toast(e, true);
            }
        }
        b.context_menu(|ui| self.replay_menu(ui));
    }

    /// Move the scene at `from` to before the one at `to` (the end: the
    /// number of scenes). What picks scenes by number follows (see `scenes_moved`).
    fn move_scene(&mut self, from: usize, to: usize) {
        let Some(to) = moved_to(from, to, self.scenes.len()) else { return };
        let before = self.scene_names();
        self.remember(undo::Kind::Scenes, format!("Move scene {}", before[from]));
        let s = self.scenes.remove(from);
        self.scenes.insert(to, s);
        self.scenes_dirty = true;
        self.scenes_moved(&before);
    }

    /// One scene button: its key number (large), its name, an ON AIR or
    /// NEXT tag, ♪ for scene sound and ⚠ when a source in it has no signal;
    /// on big buttons also a live picture of the scene (its sources'
    /// multiview pictures where its frames are). Some((i, cut)) when pressed.
    fn scene_button(&mut self, ui: &mut egui::Ui, i: usize, s: &Scene, (is_live, is_preview): (bool, bool), missing: Option<&Vec<String>>, layout: BankLayout) -> Option<(usize, bool)> {
        let key = shortcuts::number_label(i).unwrap_or_default();
        // In Edit layout the buttons can be dragged into another order (never
        // during the show otherwise, so a slip can't upset it).
        let (rect, resp) = ui.allocate_exact_size(layout.button, if self.edit_mode { Sense::click_and_drag() } else { Sense::click() });
        if self.edit_mode {
            resp.dnd_set_drag_payload(BankDrag(i));
            if resp.dragged() {
                drag_chip(ui, "bank_drag", &s.name);
            }
            let after = ui.ctx().pointer_interact_pos().is_some_and(|p| p.x > rect.center().x);
            if resp.dnd_hover_payload::<BankDrag>().is_some_and(|d| d.0 != i) {
                // Where it would go: a bar on this side of the button.
                let x = if after { rect.right() + 3.0 } else { rect.left() - 3.0 };
                ui.painter().line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(3.0, ACCENT()));
            }
            if let Some(d) = resp.dnd_release_payload::<BankDrag>() {
                self.bank_move = Some((d.0, if after { i + 1 } else { i }));
            }
        }
        let painter = ui.painter_at(rect);
        let fill = if is_live {
            ON_AIR_FILL()
        } else if is_preview {
            GREEN_DIM()
        } else if resp.hovered() {
            HOVER()
        } else {
            RAISED()
        };
        painter.rect_filled(rect, CORNER, fill);
        if is_preview {
            painter.rect_stroke(rect, CORNER, Stroke::new(2.0, GREEN_BRIGHT()), StrokeKind::Inside);
        }
        let on_fill = is_live || is_preview;
        let name_color = if on_fill { Color32::WHITE } else { TEXT_STRONG() };
        let key_color = if is_live { Color32::WHITE } else if is_preview { Color32::from_white_alpha(170) } else { SCENE_KEY() };
        let key_w = if key.is_empty() { 0.0 } else { 22.0 };
        let tag = if is_live { Some(("ON AIR", Color32::WHITE, ON_AIR_FILL())) } else if is_preview { Some(("NEXT", GREEN_BRIGHT(), Color32::BLACK)) } else { None };
        let tag_chip = |painter: &egui::Painter, at: egui::Pos2, align: Align2| -> f32 {
            let Some((text, fill, color)) = tag else { return 0.0 };
            let galley = painter.layout_no_wrap(text.to_string(), FontId::proportional(TEXT_SMALL), color);
            let r = align.anchor_size(at, galley.size() + vec2(8.0 + TAG_DOT, 2.0));
            painter.rect_filled(r, CORNER_SMALL, fill);
            tally_dot(painter, pos2(r.left() + 8.0, r.center().y), is_live, color);
            painter.galley(r.min + vec2(4.0 + TAG_DOT, 1.0), galley, color);
            r.width()
        };
        let missing = missing.filter(|m| !m.is_empty());
        let warn_color = if is_live { Color32::WHITE } else if is_preview { AMBER_BRIGHT() } else { AMBER() };
        let sound = !s.audio_on.is_empty() || !s.audio_off.is_empty();
        let name_left;
        let name_right;
        let name_y;
        if layout.thumbs {
            // Picture top left, key top right, the name along the bottom;
            // the tag and ♪ sit on the picture.
            let canvas = self.engine.as_ref().map(|e| e.info.canvas).unwrap_or((1920, 1080));
            let tw = (rect.width() - 16.0 - key_w - 4.0).clamp(40.0, 80.0);
            let th = (tw * canvas.1 as f32 / canvas.0.max(1) as f32).clamp(20.0, 44.0);
            let thumb = Rect::from_min_size(rect.min + vec2(8.0, 8.0), vec2(tw, th));
            self.scene_thumb(&painter, thumb, s, canvas);
            let tag_w = tag_chip(&painter, thumb.left_bottom() + vec2(2.0, -2.0), Align2::LEFT_BOTTOM);
            if sound {
                // (Above the tag where the picture's too narrow for both.)
                let up = if tag_w + 4.0 + 16.0 > thumb.width() { thumb.height() } else { 16.0 };
                let r = Rect::from_min_size(thumb.right_bottom() - vec2(16.0, up), vec2(16.0, 16.0));
                painter.rect_filled(r, CORNER_SMALL, Color32::from_black_alpha(150));
                painter.text(r.center(), Align2::CENTER_CENTER, "♪", FontId::proportional(TEXT_SMALL), Color32::WHITE);
            }
            painter.text(rect.right_top() + vec2(-8.0, 4.0), Align2::RIGHT_TOP, &key, FontId::proportional(TEXT_TITLE), key_color);
            if missing.is_some() {
                painter.text(rect.right_top() + vec2(-9.0, 34.0), Align2::RIGHT_TOP, "⚠", FontId::proportional(TEXT_STATE), warn_color);
            }
            name_left = rect.left() + 9.0;
            name_right = rect.right() - 9.0;
            name_y = rect.bottom() - 9.0;
        } else {
            // One line: key, name, then ♪ ⚠ and the tag at the right.
            painter.text(rect.left_center() + vec2(9.0, 0.0), Align2::LEFT_CENTER, &key, FontId::proportional(TEXT_TITLE), key_color);
            let mut right = rect.right() - 6.0;
            name_left = rect.left() + 9.0 + if key_w > 0.0 { key_w + 4.0 } else { 0.0 };
            // The tag only where it leaves the name room; else its dot alone,
            // filled for on air and hollow for next, so it's never only red
            // or green that says it.
            let marks = if missing.is_some() { 18.0 } else { 0.0 } + if sound { 14.0 } else { 0.0 };
            let tag_fits = right - 56.0 - TAG_DOT - marks - name_left >= 64.0;
            let corner_dot = on_fill && !tag_fits;
            if !tag_fits {
                if corner_dot {
                    // (In the corner, over the end of the name.)
                    tally_dot(&painter, rect.right_top() + vec2(-9.0, 9.0), is_live, Color32::WHITE);
                }
            } else {
                let w = tag_chip(&painter, pos2(right, rect.center().y), Align2::RIGHT_CENTER);
                if w > 0.0 {
                    right -= w + 4.0;
                }
            }
            if missing.is_some() {
                // (A little lower under a dot in the corner.)
                painter.text(pos2(right, rect.center().y + if corner_dot { 5.0 } else { 0.0 }), Align2::RIGHT_CENTER, "⚠", FontId::proportional(TEXT_STATE), warn_color);
                right -= 18.0;
            }
            if sound {
                let y = rect.center().y + if corner_dot && missing.is_none() { 5.0 } else { 0.0 };
                painter.text(pos2(right, y), Align2::RIGHT_CENTER, "♪", FontId::proportional(TEXT_BODY), name_color.gamma_multiply(180.0 / 255.0));
                right -= 14.0;
            }
            name_right = right - 2.0;
            name_y = f32::NAN;
        }
        // The name, its middle cut with "…" when it's long (the whole of it is in the hover text).
        let shown = crate::settings::shorten(ui, &s.name, FontId::proportional(TEXT_BODY), (name_right - name_left).max(10.0));
        let elided = shown != s.name;
        let galley = painter.layout_no_wrap(shown, FontId::proportional(TEXT_BODY), name_color);
        let top = if name_y.is_nan() { rect.center().y - galley.size().y / 2.0 } else { name_y - galley.size().y };
        painter.galley(pos2(name_left, top), galley, name_color);
        let press = resp.clicked().then(|| (i, ui.input(|inp| inp.modifiers.shift)));
        let tip = match (shortcuts::number_label(i), self.cfg.transition.preview_mode) {
            (Some(k), true) => format!("Press {k} to preview (Shift+{k} cuts to program)"),
            (Some(k), false) => format!("Press {k} (Shift+{k} to cut)"),
            _ => "Click to take".into(),
        };
        let tip = if elided { format!("{}\n{tip}", s.name) } else { tip };
        let tip = if self.edit_mode { format!("{tip}\nDrag to change the order") } else { tip };
        let tip = match missing {
            Some(m) => format!("{tip}\n⚠ No signal from {}", m.join(", ")),
            None => tip,
        };
        resp.on_hover_text(tip);
        press
    }

    /// A small live picture of a scene: each frame's source as the
    /// multiview last showed it (no extra GPU work), placed, cropped and
    /// filled as on air; a grey box for a source with no picture yet.
    fn scene_thumb(&self, painter: &egui::Painter, thumb: Rect, scene: &Scene, canvas: (u32, u32)) {
        painter.rect_filled(thumb, CORNER_SMALL, Color32::from_black_alpha(140));
        let p = painter.with_clip_rect(thumb.intersect(painter.clip_rect()));
        let k = thumb.width() / canvas.0.max(1) as f32;
        for l in &scene.layers {
            let Some((_, tex)) = self.textures.get(&format!("src{}", l.source)) else {
                let r = Rect::from_min_size(thumb.min + vec2(l.x * thumb.width(), l.y * thumb.height()), vec2(l.w * thumb.width(), l.h * thumb.height())).intersect(thumb);
                p.rect_filled(r, 1.0, Color32::from_white_alpha(70));
                p.rect_stroke(r, 1.0, Stroke::new(1.0, Color32::from_white_alpha(160)), StrokeKind::Inside);
                continue;
            };
            let [w, h] = tex.size();
            let look = self.cfg.sources.get(l.source).map(|c| c.look.clone()).unwrap_or_default();
            let (uv, (x, y, fw, fh)) = thumb_view(look.crop_rect(), look.cropped_aspect(w as f32 / h.max(1) as f32), l, canvas);
            let r = Rect::from_min_size(thumb.min + vec2(x * k, y * k), vec2(fw * k, fh * k));
            p.image(tex.id(), r, uv, Color32::WHITE);
        }
    }

    // ---- right panel -------------------------------------------------------------

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(which) = self.confirm.clone() else { return };
        let (title, body, button) = match &which {
            Confirm::EndStream => ("End the live stream?".to_string(), "Viewers on every destination will see the broadcast end.".to_string(), "End stream"),
            Confirm::StopRecording => ("Stop recording?".to_string(), "The files for this recording will be finished and saved.".to_string(), "Stop recording"),
            Confirm::SwitchShow(n) => {
                let waiting = self.settings.as_ref().and_then(|w| w.waiting_for_apply());
                let keep = switch_keeps(self.unnamed_setup_name().as_deref(), waiting.as_deref());
                (format!("Switch to \"{n}\"?"), format!("Sources, scenes, audio and everything else change to that show's setup. {keep}"), "Switch")
            }
            Confirm::Quit => {
                let (rec, live) = self.engine.as_ref().map_or((false, false), |e| (e.is_recording(), e.is_streaming()));
                let (title, mut body, button) = quit_text(rec, live, self.busy());
                if let Some(w) = self.settings.as_ref().and_then(|w| w.waiting_for_apply()) {
                    let line = format!("Some changes are still waiting for Apply ({w}): quitting leaves them out. Cancel, then press Apply on the bar at the bottom, to keep them.");
                    body = if body.is_empty() { line } else { format!("{body} {line}") };
                }
                (if title == "Quit?" { "Quit without applying?".to_string() } else { title }, body, button)
            }
            Confirm::DeleteScene(n) => {
                let names = self.scene_names();
                let i = names.iter().position(|x| x == n).unwrap_or(usize::MAX);
                let uses = control::scene_uses(&self.live_settings(), &names, i);
                let used = if uses.is_empty() { String::new() } else { format!("Used by: {}. Those that pick it by name won't find it any more; those that pick it by number get the scene that moves up into its place. ", uses.join(", ")) };
                // With Preview off the scene being edited is on air: say what replaces it.
                let on_air = !self.preview_mode() && self.engine.as_ref().is_some_and(|e| e.switcher.live().name == *n);
                let next = names.iter().find(|x| *x != n).cloned().unwrap_or_default();
                let air = if on_air { format!("It's on air: {next} goes on air in its place. ") } else { String::new() };
                (format!("Remove {n}?"), format!("{air}{used}Undo ({}) brings it back.", self.key_label_or(Builtin::Undo, "⌘Z")), "Remove")
            }
            Confirm::ReplaceTests(camera) => (
                "Replace the two test pictures?".to_string(),
                format!("Test 1 and Test 2 stood in until you had a camera. {camera} can take their place in your sources and scenes. Layouts for two cameras go until you add another: they're under ＋ New scene. Undo ({}) brings it all back.", self.key_label_or(Builtin::Undo, "⌘Z")),
                "Replace them",
            ),
        };
        // (The one question here with nothing to lose: its button isn't red.)
        let friendly = matches!(which, Confirm::ReplaceTests(_));
        let fill = if friendly { ACCENT_FILL() } else { ERROR_FILL() };
        let mut replace_tests = false;
        let mut delete_scene = None;
        let mut close = false;
        let mut switch_to = None;
        let r = egui::Modal::new(egui::Id::unique("confirm")).show(ctx, |ui| {
            ui.set_width(360.0);
            ui.heading(title);
            ui.label(body);
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.add(egui::Button::new(RichText::new(button).color(Color32::WHITE)).fill(fill)).clicked() {
                    match (&which, &self.engine) {
                        (Confirm::EndStream, Some(e)) => e.stop_stream(),
                        (Confirm::StopRecording, Some(e)) => e.stop_recording(),
                        // (Another show is the way out when the engine can't start with this one.)
                        (Confirm::SwitchShow(n), _) => switch_to = Some(n.clone()),
                        (Confirm::DeleteScene(n), _) => delete_scene = Some(n.clone()),
                        (Confirm::ReplaceTests(_), _) => replace_tests = true,
                        (Confirm::EndStream | Confirm::StopRecording | Confirm::Quit, _) => {}
                    }
                    if which == Confirm::Quit {
                        self.quit_ok = true;
                        ui.ctx().send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Close);
                    }
                    close = true;
                }
                if ui.button(if friendly { "Keep them" } else { "Cancel" }).clicked() {
                    close = true;
                }
            });
        });
        if close || r.should_close() {
            self.confirm = None;
        }
        if replace_tests {
            self.replace_tests(ctx);
        }
        if let Some(n) = switch_to {
            self.switch_show(&n, ctx);
        }
        if let Some(n) = delete_scene {
            self.delete_scene(&n);
        }
    }

    /// Scenes › Scenes › Edit its layout: Show › Edit layout on that scene.
    /// With Preview on it goes in preview (the program stays as it is);
    /// with it off, only the scene on air can be edited, so nothing else
    /// is ever taken to air from here.
    fn edit_scene_layout(&mut self, name: &str) {
        let Some(mut s) = self.scenes.iter().find(|s| s.name == name).cloned() else { return };
        let Some(e) = &self.engine else { return };
        if self.preview_mode() {
            s.retain_sources(e.sources.len());
            e.switcher.set_preview(Some(s));
        } else if e.switcher.live().name != name {
            // Preview just for this edit; Edit layout closing puts it back.
            s.retain_sources(e.sources.len());
            e.switcher.set_preview(Some(s));
            self.edit_restore_preview = Some(false);
            self.cfg.transition.preview_mode = true;
            self.mv_selected = None;
        }
        self.selected_layer = None;
        self.go("show/edit/canvas");
    }

    /// Delete a scene (Edit layout's Delete, once confirmed), as one Undo
    /// step. With Preview on the first scene goes in preview to edit next;
    /// with it off, the first scene is taken if this one was on air.
    /// A quick tunnel that restarts (after a Wi-Fi blip or sleep) gets a new
    /// address, so links already sent stop working: say so, and say when
    /// guests can't get in. Checked once a second.
    fn watch_guest_link(&mut self) {
        use crate::net::tunnel::TunnelState;
        if !self.cfg.guests.enabled || self.guest_link.0.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            return;
        }
        self.guest_link.0 = Some(Instant::now());
        match crate::engine::guests::hub().reach() {
            TunnelState::Up(a) => {
                if self.guest_link.1.as_ref().is_some_and(|old| *old != a) {
                    self.toast("The guest link changed (the connection restarted): copy the new one from Sources › Guests and send it again".into(), true);
                }
                self.guest_link.1 = Some(a);
                self.guest_link.2 = false;
            }
            TunnelState::Failed(why) if !self.guest_link.2 => {
                self.guest_link.2 = true;
                self.toast(format!("Guests can't reach Cutaway: {why}. See Sources › Guests"), true);
            }
            _ => {}
        }
    }

    /// After scenes were deleted elsewhere (`before`: the names then): the
    /// one in preview moves on to the first scene, and with Preview off the
    /// one on air is replaced by the first scene, instead of staying on air
    /// with no button.
    fn follow_deleted_scenes(&mut self, before: &[String]) {
        let now = self.scene_names();
        let gone = |n: &str| before.iter().any(|b| b == n) && !now.iter().any(|x| x == n);
        let Some(e) = &self.engine else { return };
        let Some(first) = self.scenes.first().cloned() else { return };
        if self.preview_mode() {
            if e.switcher.preview().is_some_and(|p| gone(&p.name)) {
                let mut s = first;
                s.retain_sources(e.sources.len());
                e.switcher.set_preview(Some(s));
            }
        } else if gone(&e.switcher.live().name) {
            self.take_scene(&first, true);
        }
    }

    /// Whether removing this scene in Edit layout asks first: something
    /// picks it (a macro, a key, the rundown, auto-switching…), or it's on
    /// air (with Preview off the scene being edited is).
    fn scene_remove_asks(&self, name: &str) -> bool {
        let names = self.scene_names();
        let i = names.iter().position(|x| x == name).unwrap_or(usize::MAX);
        let on_air = !self.preview_mode() && self.engine.as_ref().is_some_and(|e| e.switcher.live().name == *name);
        on_air || !control::scene_uses(&self.live_settings(), &names, i).is_empty()
    }

    fn delete_scene(&mut self, name: &str) {
        if self.scenes.len() <= 1 || !self.scenes.iter().any(|s| s.name == name) {
            return;
        }
        self.remember(undo::Kind::Scenes, format!("Remove scene {name}"));
        let before = self.scene_names();
        self.scenes.retain(|s| s.name != name);
        self.scenes_dirty = true;
        self.selected_layer = None;
        if self.preview_mode() {
            // The next scene to edit goes in preview; the program carries on.
            if let (Some(e), Some(mut s)) = (&self.engine, self.scenes.first().cloned()) {
                if e.switcher.preview().is_none_or(|p| p.name == name) {
                    s.retain_sources(e.sources.len());
                    e.switcher.set_preview(Some(s));
                }
            }
        } else if self.engine.as_ref().is_some_and(|e| e.switcher.live().name == name) {
            if let Some(s) = self.scenes.first().cloned() {
                self.take_scene(&s, true);
            }
        }
        self.scenes_moved(&before);
    }

    /// Only once there's somewhere to stream to (Record & stream › Streaming sets
    /// that up; the column's ⋯ links there too).
    fn stream_panel(&mut self, ui: &mut egui::Ui) {
        if !self.panel_present("stream") {
            return;
        }
        ui.add_space(6.0);
        if !self.section_heading(ui, "stream", "STREAM", Section::Streaming) {
            return;
        }
        let Some(engine) = &self.engine else { return };
        let stream = engine.status.lock_ok().stream.clone();
        // A stream scheduled within the day (set in Record & stream › Streaming, Scheduled stream).
        if !engine.is_streaming() {
            if let Some((text, color)) = self.scheduled_line() {
                ui.add(egui::Label::new(RichText::new(text).size(TEXT_BODY).color(color)).wrap());
            }
        }
        let dot = |ui: &mut egui::Ui, color: Color32| {
            let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 4.5, color);
        };
        if stream.destinations.is_empty() {
            let dests: Vec<_> = self.cfg.streaming.destinations.iter().filter(|d| d.enabled).cloned().collect();
            if dests.is_empty() {
                ui.label(RichText::new("No destinations yet.").color(TEXT_DIM()).size(TEXT_BODY));
            }
            for d in dests {
                ui.horizontal(|ui| {
                    let problem = d.problem();
                    dot(ui, if problem.is_some() { AMBER() } else { TEXT_DIM() });
                    let state = if problem.is_some() { "needs setup" } else { "ready" };
                    let font = FontId::proportional(TEXT_BODY);
                    let room = ui.available_width() - ui.spacing().item_spacing.x - ui.painter().layout_no_wrap(state.into(), font.clone(), TEXT_DIM()).size().x;
                    let name = crate::settings::shorten(ui, &d.name, font, room);
                    let r = ui.label(RichText::new(&name).size(TEXT_BODY));
                    ui.label(RichText::new(state).size(TEXT_BODY).color(TEXT_DIM()));
                    // (All of a name that's cut, then what's missing.)
                    let tip: Vec<String> = (name != d.name).then(|| d.name.clone()).into_iter().chain(problem).collect();
                    if !tip.is_empty() {
                        r.on_hover_text(tip.join("\n"));
                    }
                });
            }
            return;
        }
        if let Some(e) = &stream.error {
            ui.add(egui::Label::new(RichText::new(e).size(TEXT_BODY).color(ERROR())).wrap());
        }
        if let Some(kbps) = stream.lowered_kbps {
            ui.label(RichText::new(format!("⚠ bitrate lowered to {:.1} Mbps while the connection catches up", kbps as f64 / 1000.0)).size(TEXT_BODY).color(AMBER()))
                .on_hover_text(format!("Set: {:.1} Mbps. It comes back by itself once every destination keeps up.", self.cfg.streaming.video_bitrate_kbps as f64 / 1000.0));
        }
        let mut open_settings = false;
        for d in &stream.destinations {
            if d.state == DestState::Off {
                continue;
            }
            let color = match d.state {
                DestState::Live => GREEN(),
                DestState::Connecting | DestState::Retrying { .. } => AMBER(),
                DestState::Failed => ERROR(),
                DestState::Off => TEXT_DIM(),
            };
            // (All of a name that's cut goes first in the row's tip.)
            let mut whole = String::new();
            let resp = ui
                .horizontal(|ui| {
                    dot(ui, color);
                    // How it's doing first, from the right: the name gets
                    // what's left.
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if d.state == DestState::Live {
                            ui.label(RichText::new(format!("{:.1} Mbps", d.kbps / 1000.0)).size(TEXT_BODY).monospace());
                        } else {
                            let text = streamer::describe_dest(d);
                            ui.label(RichText::new(text).size(TEXT_BODY).color(color));
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let name = crate::settings::shorten(ui, &d.name, FontId::proportional(TEXT_BODY), ui.available_width());
                            if name != d.name {
                                whole = format!("{}\n", d.name);
                            }
                            ui.label(RichText::new(name).size(TEXT_BODY).strong());
                        });
                    });
                })
                .response;
            if d.congested {
                ui.label(RichText::new("   ⚠ connection too slow: dropping frames").size(TEXT_BODY).color(AMBER()));
            }
            if let Some(m) = &d.message {
                // The encoder's own failure is already said once above.
                if d.state != DestState::Live && stream.error.as_deref() != Some(m.as_str()) {
                    let tone = if d.state == DestState::Failed { ERROR() } else { TEXT_DIM() };
                    ui.add(egui::Label::new(RichText::new(m).size(TEXT_BODY).color(tone)).wrap());
                }
                if d.state == DestState::Failed && m.contains("Record & stream › Streaming") && ui.small_button("Open streaming settings").clicked() {
                    open_settings = true;
                }
                resp.on_hover_text(format!("{whole}{}: {m}", d.service.label()));
            } else {
                resp.on_hover_text(format!("{whole}{}", d.service.label()));
            }
        }
        if open_settings {
            self.open_page(Section::Streaming, None);
        }
    }

    /// Always there (titles are why most people open Cutaway): with no
    /// graphics yet it offers to make a name title in one click.
    fn graphics_panel(&mut self, ui: &mut egui::Ui) {
        let list = self.engine.as_ref().map(|e| e.graphics.list()).unwrap_or_default();
        ui.add_space(4.0);
        if !self.section_heading(ui, "graphics", "GRAPHICS", Section::Graphics) {
            return;
        }
        if list.is_empty() {
            self.graphics_empty(ui);
            return;
        }
        let Some(engine) = &self.engine else { return };
        // The scene on air shows none of them: say so, or a title that's
        // "on" and nowhere to be seen looks broken.
        let live = engine.switcher.live();
        if live.no_graphics {
            ui.label(RichText::new(format!("Hidden while \"{}\" is on air", live.name)).size(TEXT_SMALL).color(AMBER()))
                .on_hover_text("This scene is set to hide graphics (its Also run… menu, in Edit layout or Scenes › Scenes). They come back when you leave it.");
        }
        let mut toggle = None;
        let mut edit = None;
        let mut clock_menus = Vec::new();
        let mut timer = None;
        let mut ticking = false;
        // Time on screen since going live (or since the recording started).
        let since = engine.stream_started_at().map(|t| (t, "since you went live")).or_else(|| match &engine.status.lock_ok().rec {
            crate::engine::RecState::Recording { since, .. } => Some((crate::media::clock::now() - since.elapsed().as_nanos() as i64, "in this recording")),
            _ => None,
        });
        let on_air = match since {
            None => Vec::new(),
            Some((t, _)) => match &self.on_air_cache {
                Some((at, from, v)) if (*from - t).abs() < 1_000_000_000 && at.elapsed() < Duration::from_secs(1) => v.clone(),
                _ => {
                    let v = engine.graphics.on_air(t, crate::media::clock::now());
                    self.on_air_cache = Some((Instant::now(), t, v.clone()));
                    v
                }
            },
        };
        let rotations = engine.rotations.list();
        let mut rotate = None;
        ui.horizontal_wrapped(|ui| {
            for (i, (name, on, problem)) in list.iter().enumerate() {
                let clock = self.engine.as_ref().and_then(|e| e.graphics.clock_text(i));
                let shown = match &clock {
                    Some((t, _)) => {
                        ticking = true;
                        format!("{name}  {t}")
                    }
                    None => name.clone(),
                };
                let over = clock.as_ref().is_some_and(|c| c.1);
                // A title that follows whoever is on air: amber only while
                // it's really on screen, an amber edge while it's switched on
                // but waiting for a named person, and whose name it shows.
                let follow = self.engine.as_ref().and_then(|e| e.graphics.follow_state(i));
                let (lit, armed, shown) = match &follow {
                    Some((visible, wanted, who)) => (*visible, *wanted && !*visible, match who {
                        Some(w) => format!("{name}: {w}"),
                        None => shown,
                    }),
                    None => (*on, false, shown),
                };
                let label = shown.clone();
                let text = RichText::new(shown).strong().size(TEXT_BODY).color(if lit { Color32::BLACK } else if over { ERROR() } else { TEXT_STRONG() });
                let mut b = egui::Button::new(text).fill(if lit { AMBER_BRIGHT() } else { RAISED() }).min_size(vec2(64.0, BUTTON));
                if armed {
                    b = b.stroke(egui::Stroke::new(1.5, AMBER()));
                }
                // A title and its ✎ (a timer and its ▶ ⇤, a page and its ⟳) go
                // to the next line together.
                let kind = self.cfg.graphics.get(i).map(|g| g.kind);
                let is_timer = self.cfg.graphics.get(i).is_some_and(|g| g.kind == crate::config::GraphicKind::Clock && g.clock.is_timer());
                let is_title = matches!(kind, Some(crate::config::GraphicKind::Title | crate::config::GraphicKind::Ticker)) && self.cfg.graphics.get(i).is_some_and(|g| !g.follow);
                let is_web = kind == Some(crate::config::GraphicKind::Web);
                let beside: &[&str] = if is_timer { &["⏸", "⇤"] } else if is_title { &["✎"] } else if is_web { &["⟳"] } else { &[] };
                if !beside.is_empty() {
                    let (pad, gap) = (ui.spacing().button_padding.x * 2.0, ui.spacing().item_spacing.x);
                    let wide = |ui: &egui::Ui, t: &str| ui.painter().layout_no_wrap(t.to_string(), FontId::proportional(TEXT_BODY), Color32::WHITE).size().x + pad;
                    let all = wide(ui, &label).max(64.0) + beside.iter().map(|t| wide(ui, t) + gap).sum::<f32>();
                    if ui.cursor().left() > ui.max_rect().left() + 1.0 && all > ui.available_size_before_wrap().x {
                        ui.end_row();
                    }
                }
                let mut r = ui.add(b);
                if let Some((visible, wanted, who)) = &follow {
                    let state = match (visible, wanted, who) {
                        (true, _, Some(w)) => format!("On screen now: {w}."),
                        (true, _, None) => "On screen now.".to_string(),
                        (false, true, Some(_)) => "Switched on: coming on now.".to_string(),
                        (false, true, None) => "Switched on: it comes on when someone with a name is on air (Sources › People & names).".to_string(),
                        (false, false, Some(w)) => format!("Off. Click to show {w}'s name."),
                        (false, false, None) => "Off. Nobody with a name is on air right now.".to_string(),
                    };
                    r = r.on_hover_text(state);
                }
                let shown = on_air.iter().find(|o| o.name == *name).zip(since).map(|(o, (_, when))| {
                    let n = o.showings.len();
                    format!("\nOn screen {n} time{} ({}) {when}", if n == 1 { "" } else { "s" }, crate::engine::fmt_duration(Duration::from_secs_f64(o.seconds())))
                });
                r = r.on_hover_text(match problem {
                    Some(p) => format!("⚠ {p}"),
                    None if is_timer => "Show / hide. ▶ starts it and ⇤ puts it back to the start (right-click for more).".into(),
                    None if shortcuts::number_key(i).is_some() => format!("Show / hide ({})", shortcuts::KeyCombo { alt: true, ..shortcuts::KeyCombo::plain(shortcuts::number_key(i).unwrap_or(shortcuts::TENTH)) }.label()),
                    None => "Show / hide".into(),
                } + &shown.unwrap_or_default());
                if r.clicked() {
                    toggle = Some(i);
                }
                if is_timer {
                    clock_menus.push((r.clone(), i));
                    // Start / pause and back to the start, on show (right-click still works).
                    let running = self.engine.as_ref().is_some_and(|e| e.graphics.timers.running(name));
                    let gap = ui.spacing().item_spacing.x;
                    ui.spacing_mut().item_spacing.x = 2.0;
                    if ui.small_button(if running { "⏸" } else { "▶" }).on_hover_text(if running { "Pause the timer" } else { "Start the timer" }).clicked() {
                        timer = Some((i, if running { control::TimerCmd::Pause } else { control::TimerCmd::Start }));
                    }
                    if ui.small_button("⇤").on_hover_text("Back to the start (right-click the timer for more)").clicked() {
                        timer = Some((i, control::TimerCmd::Reset));
                    }
                    ui.spacing_mut().item_spacing.x = gap;
                }
                if is_title && ui.small_button("✎").on_hover_text("Change the text now").clicked() {
                    edit = Some(i);
                }
                if is_web && ui.small_button("⟳").on_hover_text("Load the page again (restarts its animations)").clicked() {
                    if let Some(e) = &self.engine {
                        e.graphics.reload(i);
                    }
                }
            }
            for (i, r) in rotations.iter().enumerate() {
                let Some(cfg) = self.cfg.rotations.iter().find(|c| c.name == r.name) else { continue };
                let text = RichText::new(format!("⟳ {}", r.name)).strong().size(TEXT_BODY).color(if r.running { Color32::BLACK } else { TEXT_STRONG() });
                let b = egui::Button::new(text).fill(if r.running { AMBER_BRIGHT() } else { RAISED() }).min_size(vec2(64.0, BUTTON));
                let state = match (&r.showing, r.next_in) {
                    _ if !r.running => format!("Stopped. {}", match cfg.start {
                        crate::config::RotationStart::Manual => "Click to start it.".to_string(),
                        s => format!("Starts by itself {}, or click to start it now.", s.label().replace("I'm", "you're")),
                    }),
                    (Some(g), _) => format!("{g} is on now."),
                    (None, Some(d)) => format!("Next one in {}.", crate::engine::timers::fmt_span(d, true)),
                    (None, None) => "Running.".into(),
                };
                let tip = format!("Takes turns: {}.\nOne every {} for {} s.\n{state}", cfg.graphics.join(", "), minutes(cfg.every_minutes), cfg.show_seconds);
                if ui.add(b).on_hover_text(tip).clicked() {
                    rotate = Some(i);
                }
                if r.running {
                    ticking = true;
                }
            }
        });
        if let Some(i) = rotate {
            self.act(Action::Rotation(control::Target::Index(i), Toggle::Toggle));
        }
        for (r, i) in clock_menus {
            self.clock_menu(&r, i);
        }
        if let Some((i, c)) = timer {
            self.act(Action::Timer(control::Target::Index(i), c));
        }
        if ticking {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        if let Some(i) = toggle {
            self.toggle_graphic(i, None);
        }
        if let Some(i) = edit {
            let g = &self.cfg.graphics[i];
            self.title_edit = Some((i, g.title.clone(), g.subtitle.clone()));
        }
    }

    fn title_dialog(&mut self, ctx: &egui::Context) {
        let Some((i, mut title, mut subtitle)) = self.title_edit.clone() else { return };
        let ticker = self.cfg.graphics.get(i).is_some_and(|g| g.kind == crate::config::GraphicKind::Ticker);
        let mut done = false;
        let mut apply = false;
        let r = egui::Modal::new(egui::Id::unique("title_edit")).show(ctx, |ui| {
            ui.set_width(360.0);
            if ticker {
                ui.heading("Ticker text");
                ui.add(egui::TextEdit::multiline(&mut title).hint_text("One item per line").desired_width(340.0).desired_rows(4));
            } else {
                ui.heading("Title text");
                ui.add(egui::TextEdit::singleline(&mut title).hint_text("Name").desired_width(340.0));
                ui.add(egui::TextEdit::singleline(&mut subtitle).hint_text("Second line").desired_width(340.0));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let enter = !ticker && ui.input(|i| i.key_pressed(Key::Enter));
                if ui.add(egui::Button::new(RichText::new("Update").color(Color32::WHITE)).fill(ACCENT_FILL())).clicked() || enter {
                    apply = true;
                    done = true;
                }
                if ui.button("Cancel").clicked() {
                    done = true;
                }
            });
        });
        if apply {
            let what = if ticker { "ticker" } else { "title" };
            self.remember(undo::Kind::Titles, format!("Change the {what} text"));
            if let Some(e) = &self.engine {
                if ticker {
                    e.graphics.set_ticker_text(i, &title);
                } else {
                    e.graphics.set_text(i, &title, &subtitle);
                }
            }
            if let Some(g) = self.cfg.graphics.get_mut(i) {
                g.title = title.clone();
                g.subtitle = subtitle.clone();
                self.cfg_dirty = true;
            }
            // Keep the engine's settings copy in step so it isn't redrawn back.
            if let Some(e) = &self.engine {
                let _ = e.update_config(&self.cfg);
            }
        }
        if done || r.should_close() {
            self.title_edit = None;
        } else {
            self.title_edit = Some((i, title, subtitle));
        }
    }

    /// Shift+M: the marker's already in, at the moment the key was pressed;
    /// this names it, in a small box under ◆ Marker (like the ▾ list, not a
    /// dialog: scenes, tiles and TAKE still work while it's open). Enter
    /// names it; Esc keeps the name it has ("Marker 3"); a click elsewhere
    /// keeps what's typed (or "Marker 3" if nothing is).
    fn marker_name_dialog(&mut self, ctx: &egui::Context) {
        let Some((at, own, mut text)) = self.marker_name.clone() else { return };
        let mut done = false;
        let mut apply = false;
        let anchor = self.rec_rect.map(|r| r.right_bottom() + vec2(6.0, 8.0)).unwrap_or_else(|| ctx.content_rect().right_top() + vec2(-400.0, 60.0));
        let shown = egui::Area::new(egui::Id::unique("marker_name")).order(egui::Order::Foreground).fixed_pos(anchor).show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_width(300.0);
                ui.label(RichText::new(format!("Name {own} ({})", fmt_clock(Duration::from_nanos(at.max(0) as u64)))).strong());
                ui.horizontal(|ui| {
                    let field = ui.add(egui::TextEdit::singleline(&mut text).hint_text(own.as_str()).desired_width(220.0));
                    if ui.memory(|m| m.focused().is_none()) {
                        field.request_focus();
                    }
                    let enter = ui.input(|i| i.key_pressed(Key::Enter));
                    if ui.add(egui::Button::new(RichText::new("OK").color(Color32::WHITE)).fill(ACCENT_FILL())).clicked() || enter {
                        apply = true;
                        done = true;
                    }
                });
                ui.label(RichText::new("The time was kept when you pressed the key. Enter names it; Esc keeps it as it is.").size(TEXT_SMALL).color(TEXT_DIM()));
            });
        });
        let (esc, clicked_away) = ctx.input(|i| {
            let away = i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !shown.response.rect.contains(p));
            (i.key_pressed(Key::Escape), away)
        });
        if esc {
            done = true;
            apply = false;
        } else if clicked_away {
            // (The click still does what it was for: a scene, a tile, TAKE.)
            done = true;
            apply = true;
        }
        if apply && !text.trim().is_empty() {
            if let Some(e) = &self.engine {
                match e.rename_marker(at, &text) {
                    Ok(()) => self.toast(format!("Marker \"{}\" added", text.trim()), false),
                    Err(err) => self.toast(format!("Couldn't name the marker: {err:#}"), true),
                }
            }
        }
        self.marker_name = if done { None } else { Some((at, own, text)) };
    }

    /// The list under ◆ Marker ▾: this take's markers, to rename or take out
    /// until it stops.
    fn marker_list(&mut self, ui: &mut egui::Ui, markers: &[crate::engine::recorder::Marker]) {
        ui.set_min_width(380.0);
        if markers.is_empty() {
            ui.label(RichText::new("No markers in this recording yet.").color(TEXT_DIM()));
            return;
        }
        ui.label(RichText::new("Names can be changed until the recording stops.").size(TEXT_SMALL).color(TEXT_DIM()));
        let mut rename: Option<(crate::media::Ns, String)> = None;
        let mut delete: Option<crate::media::Ns> = None;
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            egui::Grid::new("marker_list").num_columns(4).spacing([10.0, 6.0]).show(ui, |ui| {
                for m in markers {
                    ui.label(RichText::new(fmt_clock(Duration::from_nanos(m.at.max(0) as u64))).monospace());
                    if m.clip {
                        ui.label(format!("✂ {}", m.name)).on_hover_text("Left by a saved clip (in the recording's Clips folder): on the editing timelines, not a chapter");
                    } else {
                        let mut text = match &self.marker_edit {
                            Some((at, t)) if *at == m.at => t.clone(),
                            _ => m.name.clone(),
                        };
                        let r = ui.add_sized([180.0, 20.0], egui::TextEdit::singleline(&mut text));
                        if r.changed() {
                            self.marker_edit = Some((m.at, text.clone()));
                        }
                        if r.lost_focus() {
                            if self.marker_edit.as_ref().is_some_and(|(at, _)| *at == m.at) {
                                if !text.trim().is_empty() && text.trim() != m.name {
                                    rename = Some((m.at, text.clone()));
                                }
                                self.marker_edit = None;
                            }
                        }
                    }
                    ui.label(RichText::new(&m.scene).color(TEXT_DIM())).on_hover_text("On air at the time");
                    if !m.clip && ui.small_button("✕").on_hover_text("Take this marker out").clicked() {
                        delete = Some(m.at);
                    }
                    ui.end_row();
                }
            });
        });
        let Some(e) = &self.engine else { return };
        let result = match (rename, delete) {
            (Some((at, name)), _) => e.rename_marker(at, &name),
            (None, Some(at)) => e.delete_marker(at),
            _ => Ok(()),
        };
        if let Err(err) = result {
            self.toast(format!("{err:#}"), true);
        }
    }

    /// The audio strip under the panels: each input's meter with its fader
    /// beside it, its level, ON and tags, then the two mixes. Returns the
    /// meters' height (so the column knows what the rest takes).
    fn audio_panel(&mut self, ui: &mut egui::Ui) -> Option<f32> {
        let heading = self.audio_heading(ui);
        let engine = self.engine.as_ref()?;
        let (meters, loud) = {
            let st = engine.status.lock_ok();
            (st.meters.clone(), st.loudness.clone())
        };
        // Each input's offline as everywhere else says it (numbers audit #29).
        let offline: Vec<bool> = (0..engine.audio.len()).map(|i| engine.input_offline(i)).collect();
        let strips: Vec<(String, String, bool, f32)> = engine.audio.iter().map(|a| (a.name.clone(), a.description(), a.shared.is_on(), a.shared.reduction_db())).collect();
        let automix: Vec<Option<f32>> = engine.audio.iter().map(|a| a.shared.automix_db()).collect();
        let talk_mic = engine.mix.talkback_input();
        let monitoring = !self.cfg.mix.monitor_device.is_empty();
        let ducking = engine.mix.ducking_db();
        let recording = engine.is_recording();
        let live = engine.is_streaming();
        let take_since = match &engine.status.lock_ok().rec {
            RecState::Recording { since, .. } => Some(since.elapsed()),
            _ => None,
        };
        if strips.is_empty() {
            ui.add_space(6.0);
            ui.label(RichText::new("No microphones or other inputs yet.").color(TEXT_DIM()));
            if ui.add(egui::Button::new(RichText::new("Add one in Sound › Inputs ›").size(TEXT_BODY).color(ACCENT())).frame(false)).clicked() {
                self.open_page(Section::Audio, None);
            }
            return None;
        }
        let mut gain_changes = Vec::new();
        let mut on_changes = Vec::new();
        let mut hint: Option<String> = None;
        let mut solo: Option<String> = None;
        let mut set_up_phones = false;
        ui.add_space(2.0);
        // The meters (and the faders beside them) take the height the column
        // has left under the names, levels, ON buttons, tags and the
        // headphone line, which always fit.
        let rest = self.column.audio_rest.unwrap_or(130.0);
        let meter_h = if self.column.short { column::METER_MIN } else { (ui.available_height() - rest).clamp(column::METER_LEAST, 560.0) };
        // STREAM only once there's somewhere to stream to (as the
        // LIVE pill and the STREAM panel): otherwise it means nothing.
        let streams = live || self.cfg.streaming.destinations.iter().any(|d| d.enabled);
        // The mixes stay put on the right, always in view: the inputs get
        // the width that's left, slimmer when there are many, and scroll
        // sideways only when they can't get any slimmer.
        let gap = ui.spacing().item_spacing.x;
        let mixes_w = STRIP_LINE + if streams { 2.0 } else { 1.0 } * (MIX_STRIP + gap);
        let (strip_w, strip_gap, strips_shown) = strip_fit(ui.available_width() - mixes_w - gap, strips.len(), gap);
        // (As wide as the strips that fit, so none is ever cut.)
        let strips_w = strips_shown as f32 * (strip_w + strip_gap) - strip_gap;
        let mut strips_area = egui::ScrollArea::horizontal().id_salt("strips").max_width(strips_w).auto_shrink([true, true]);
        if let Some(x) = self.column.strips_to.take() {
            strips_area = strips_area.horizontal_scroll_offset(x);
        }
        let strips_at = ui.horizontal_top(|ui| {
          // (None is cut at the edge, so none fades there: "+2 ›" says there are more.)
          ui.spacing_mut().scroll.fade.strength = 0.0;
          let shown = strips_area.show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = strip_gap;
                for (i, (name, desc, on, reduction)) in strips.iter().enumerate() {
                    let key = format!("a{i}");
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        ui.set_width(strip_w);
                        ui.add(egui::Label::new(RichText::new(name).strong().size(TEXT_BODY)).truncate()).on_hover_text(desc);
                        let m = meters.get(&key).cloned().unwrap_or_default();
                        let hold = self.peak_hold_for(&key, &m.peak_db);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            draw_meter(ui, vec2((32.0 - (STRIP - strip_w)).max(16.0), meter_h), &m.peak_db, &m.rms_db, &hold, offline.get(i).copied().unwrap_or(false), !*on);
                            // Compressor gain reduction.
                            if let Some(ac) = self.cfg.audio.get(i) {
                                if ac.processing.enabled && ac.processing.compressor {
                                    draw_reduction(ui, vec2(5.0, meter_h), *reduction);
                                }
                            }
                            // The fader beside it, as tall as the meter.
                            if let Some(ac) = self.cfg.audio.get_mut(i) {
                                ui.spacing_mut().slider_width = meter_h;
                                let mut g = ac.gain_db as f32;
                                if ui.add(egui::Slider::new(&mut g, -60.0..=12.0).vertical().show_value(false)).on_hover_text(format!("Level {g:+.1} dB (double-click resets)")).double_clicked() {
                                    g = 0.0;
                                }
                                if (g as f64 - ac.gain_db).abs() > 1e-3 {
                                    ac.gain_db = g as f64;
                                    gain_changes.push((i, ac.gain_db));
                                }
                            }
                        });
                        if let Some(ac) = self.cfg.audio.get_mut(i) {
                            ui.add(egui::Label::new(RichText::new(format!("{:+.1} dB", ac.gain_db)).size(TEXT_BODY).color(TEXT_DIM())).truncate());
                            // The talkback mic isn't in the mixes, ON or OFF:
                            // its button doesn't look as if it were.
                            let talk = talk_mic == Some(i);
                            let lit = *on && !talk;
                            let btn = egui::Button::new(RichText::new(if *on { "ON" } else { "OFF" }).strong().size(TEXT_BODY).color(if lit { Color32::BLACK } else if talk { TEXT_DIM() } else { TEXT_STRONG() }))
                                .fill(if lit { GREEN_BRIGHT() } else if talk { RAISED() } else { OFF() })
                                .min_size(vec2(strip_w.min(56.0), BUTTON_SMALL));
                            match on_button(ui, btn, *on, recording || live, talk.then(|| talkback_mic(self.cfg.mix.talkback_to_guests))) {
                                OnPress::Turn(on) => on_changes.push((i, on)),
                                OnPress::LetGo => hint = Some(format!("Hold {name}'s ON for a second to turn it off while you're recording or live")),
                                OnPress::Nothing => {}
                            }
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(3.0, 2.0);
                                let soloed = monitoring && self.cfg.mix.monitor_source.eq_ignore_ascii_case(name);
                                let h = ui.add(egui::Button::selectable(soloed, RichText::new("🎧").size(TEXT_SMALL)).min_size(vec2(24.0, 18.0)));
                                if h.on_hover_text(if monitoring { "Solo in the headphones" } else { "No headphone output yet. Click to choose one in Sound › Other › Headphones & talkback" }).clicked() {
                                    if monitoring {
                                        solo = Some(name.clone());
                                    } else {
                                        set_up_phones = true;
                                    }
                                }
                                if talk {
                                    ui.label(RichText::new("TB").strong().size(TEXT_BODY).color(AMBER())).on_hover_text(talkback_mic(self.cfg.mix.talkback_to_guests));
                                }
                                let mut tags = String::new();
                                if ac.processing.enabled {
                                    tags.push_str("FX ");
                                }
                                if !ac.to_recording {
                                    tags.push_str("S");
                                } else if !ac.to_stream {
                                    tags.push_str("R");
                                }
                                if ac.duck && self.cfg.mix.ducking {
                                    tags.push_str(" D");
                                }
                                if ac.automix && self.cfg.mix.automix {
                                    tags.push_str(" A");
                                }
                                if !tags.is_empty() {
                                    ui.label(RichText::new(tags.trim()).size(TEXT_BODY).color(ACCENT())).on_hover_text("FX: voice processing on · R: recording only · S: stream only · D: ducks under voices · A: in the automatic mic mix");
                                }
                                if let Some(db) = automix.get(i).copied().flatten().filter(|d| *d < -0.5 && self.cfg.mix.automix && *on) {
                                    ui.label(RichText::new(format!("↓{:.0}", -db)).size(TEXT_BODY).color(ACCENT())).on_hover_text("The automatic mic mixer has this mic down right now (dB), because someone else is talking");
                                }
                                if ac.duck && ducking < -0.5 {
                                    ui.label(RichText::new(format!("↓{:.0}", -ducking)).size(TEXT_BODY).color(AMBER())).on_hover_text("Turned down under the voices right now (dB)");
                                }
                            });
                        }
                    });
                }
            });
          });
                // A line between the inputs and the mixes, as tall as the meters
                // (a plain separator would take the whole column's height).
                let (line, _) = ui.allocate_exact_size(vec2(STRIP_LINE, meter_h + 20.0), Sense::hover());
                ui.painter().vline(line.center().x, line.y_range(), Stroke::new(1.0, LINE()));
                let mixes: Vec<(&str, &str, &crate::engine::audio::Loudness)> = if streams {
                    vec![("mix", "REC MIX", &loud.recording), ("stream", "STREAM", &loud.stream)]
                } else {
                    vec![("mix", "REC MIX", &loud.recording)]
                };
                for (key, label_text, l) in mixes {
                    ui.vertical(|ui| {
                        ui.set_width(MIX_STRIP);
                        ui.label(RichText::new(label_text).strong().size(TEXT_BODY));
                        let m = meters.get(key).cloned().unwrap_or_default();
                        let hold = self.peak_hold_for(key, &m.peak_db);
                        draw_meter(ui, vec2(36.0, meter_h), &m.peak_db, &m.rms_db, &hold, false, false);
                        let fmt = |v: f32| if v < -99.0 { "—".to_string() } else { format!("{v:.0}") };
                        ui.label(RichText::new(format!("{} LUFS", fmt(l.short_term))).monospace().size(TEXT_BODY))
                            .on_hover_text(format!("Loudness, in LUFS (a standard unit). Short-term (3 s): {}. Momentary (0.4 s): {} LUFS", fmt(l.short_term), fmt(l.momentary)));
                        // Integrated loudness counts from the start of each take (or
                        // going live): shown only while there's one to count.
                        let counting = if key == "mix" { recording } else { live };
                        let since = if key == "mix" {
                            take_since.map(|d| format!("this recording, since REC started {} ago", crate::engine::timers::fmt_span(d, false))).unwrap_or_else(|| "this recording".into())
                        } else {
                            "since you went live".into()
                        };
                        let integrated = if counting { fmt(l.integrated) } else { "—".into() };
                        ui.label(RichText::new(format!("I {integrated}")).monospace().size(TEXT_BODY).color(TEXT_DIM())).on_hover_text(if counting {
                            format!("Integrated loudness of {since}")
                        } else if key == "mix" {
                            "Integrated loudness: starts counting when you record".to_string()
                        } else {
                            "Integrated loudness: starts counting when you go live".to_string()
                        });
                        if l.limiting > 0.5 {
                            ui.label(RichText::new(format!("lim −{:.0}", l.limiting)).size(TEXT_BODY).color(AMBER()));
                        }
                        if key == "stream" {
                            if let Some(g) = loud.stream_gain_db {
                                ui.label(RichText::new(format!("lev {g:+.1}")).size(TEXT_BODY).color(ACCENT())).on_hover_text("What stream levelling is adding");
                            }
                        }
                    });
                }
                (shown.inner_rect, shown.state.clamped_offset().x)
        }).inner;
        let inputs: Vec<(&str, bool)> = strips.iter().map(|s| (s.0.as_str(), s.2)).collect();
        self.strips_out_of_sight(ui, heading, strips_at.0, strips_at.1, strip_w + strip_gap, &inputs);
        // Scrolled by hand to part way through a strip: on to the nearest
        // whole one, once the hand is off.
        let still = ui.input(|i| !i.is_scrolling() && !i.pointer.any_down() && i.time_since_last_scroll() > 0.15);
        let whole = (strips_at.1 / (strip_w + strip_gap)).round() * (strip_w + strip_gap);
        if self.column.strips_to.is_none() && (strips_at.1 - whole).abs() > 0.5 {
            if still {
                self.column.strips_to = Some(whole);
            }
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
        if set_up_phones {
            self.go("sound/phones/phones");
        }
        if monitoring {
            ui.horizontal(|ui| {
                ui.label(RichText::new("🎧").size(TEXT_BODY));
                let src = if self.cfg.mix.monitor_source == "stream" {
                    "stream mix".to_string()
                } else if self.cfg.mix.monitor_source == "program" || self.cfg.mix.monitor_source.is_empty() {
                    "recording mix".to_string()
                } else {
                    format!("{} solo", self.cfg.mix.monitor_source)
                };
                ui.label(RichText::new(src).size(TEXT_SMALL).color(TEXT_DIM()));
                let mut v = self.cfg.mix.monitor_volume_db;
                if ui.add(egui::Slider::new(&mut v, -40.0..=12.0).show_value(false)).on_hover_text("Headphone volume").changed() {
                    self.cfg.mix.monitor_volume_db = v;
                    self.cfg_dirty = true;
                    if let Some(e) = &self.engine {
                        e.apply_monitor(&self.cfg.mix);
                    }
                }
            });
        }
        let engine = self.engine.as_ref().unwrap();
        for (i, db) in &gain_changes {
            engine.set_gain(*i, *db);
        }
        if !gain_changes.is_empty() {
            self.cfg_dirty = true;
        }
        for (i, on) in on_changes {
            self.set_input_on(i, on);
        }
        if let Some(h) = hint {
            self.toast(h, false);
        }
        if let Some(name) = solo {
            let src = &mut self.cfg.mix.monitor_source;
            *src = if src.eq_ignore_ascii_case(&name) { "program".into() } else { name };
            self.cfg_dirty = true;
            if let Some(e) = &self.engine {
                e.apply_monitor(&self.cfg.mix);
            }
        }
        Some(meter_h)
    }

    fn peak_hold_for(&mut self, key: &str, peaks: &[f32]) -> Vec<f32> {
        let now = Instant::now();
        let entry = self.peak_hold.entry(key.to_string()).or_insert(PeakHold { db: vec![-100.0; peaks.len()], at: now });
        let dt = now.duration_since(entry.at).as_secs_f32();
        entry.at = now;
        entry.db.resize(peaks.len(), -100.0);
        for (h, &p) in entry.db.iter_mut().zip(peaks) {
            *h = (*h - 12.0 * dt).max(p);
        }
        entry.db.clone()
    }

    /// `room`: how tall its list can be, with the checks under it still in the window.
    fn log_panel(&mut self, ui: &mut egui::Ui, room: f32) {
        let Some(engine) = &self.engine else { return };
        let (log, logged): (Vec<_>, u64) = {
            let st = engine.status.lock_ok();
            (st.log.iter().cloned().collect(), st.logged)
        };
        self.log_seen = logged;
        ui.horizontal(|ui| {
            ui.tick_box(&mut self.log_warnings_only, "Warnings only");
            if ui.small_button("Copy").on_hover_text("Copy what's shown, to paste into a message").clicked() {
                let text: Vec<String> = log.iter().filter(|l| !self.log_warnings_only || l.level != LogLevel::Info).map(|l| format!("{}  {}", l.time, l.text)).collect();
                ui.ctx().copy_text(text.join("\n"));
            }
        });
        egui::ScrollArea::vertical().id_salt("status_log").stick_to_bottom(true).max_height(room.min(360.0)).auto_shrink([false, true]).show(ui, |ui| {
            for l in log.iter().filter(|l| !self.log_warnings_only || l.level != LogLevel::Info) {
                let color = match l.level {
                    LogLevel::Info => TEXT_DIM(),
                    LogLevel::Warning => AMBER(),
                    LogLevel::Error => ERROR(),
                };
                ui.label(RichText::new(format!("{}  {}", l.time, l.text)).color(color).monospace().size(TEXT_SMALL));
            }
        });
    }

    // ---- health ----------------------------------------------------------------------

    /// Everything at a glance, under the status light's Now: drives,
    /// sources, the files being recorded and the sound.
    fn health_body(&mut self, ui: &mut egui::Ui) {
        let Some(engine) = &self.engine else {
            ui.label(RichText::new("The cameras and sound aren't running. The Show screen says why.").color(TEXT_DIM()));
            return;
        };
        let (h, disk, backup) = {
            let st = engine.status.lock_ok();
            (st.health.clone(), st.disk.clone(), st.backup_disk.clone())
        };
        // Auto-framing and background removal, per source.
        let extras: Vec<String> = engine
            .sources
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let mut parts = Vec::new();
                if let Some(f) = s.input.framing() {
                    match f.problem.lock_ok().clone() {
                        Some(_) => parts.push("not following people".to_string()),
                        None => parts.push(format!("following {}", match f.people.load(std::sync::atomic::Ordering::Relaxed) {
                            0 => "no one".to_string(),
                            1 => "1 person".to_string(),
                            n => format!("{n} people"),
                        })),
                    }
                }
                if let Some(rate) = engine.cutout_rate(i) {
                    parts.push(format!("background removal {rate:.0}/s"));
                }
                parts.join(" · ")
            })
            .collect();
        let ok = |ui: &mut egui::Ui, good: bool, text: String| {
            ui.label(RichText::new(text).color(if good { TEXT_STRONG() } else { AMBER() }));
        };
        ui.label(RichText::new("DRIVES").color(TEXT_DIM()).size(TEXT_SMALL));
        match &disk {
            // The same words and limit as the top bar (numbers audit #15, #16).
            Some(d) => ok(ui, !d.low(), format!("Recording: {} (of {}, {})", d.describe(), crate::util::human_size(d.total), if d.measured { "rate measured" } else { "rate estimated" })),
            None => ok(ui, false, "Recording drive: unknown".into()),
        }
        if let Some(b) = &backup {
            ok(ui, b.free > crate::engine::health::MIN_START_BYTES, format!("Backup: {}", b.describe()));
        }
        ui.add_space(8.0);
        ui.label(RichText::new("SOURCES").color(TEXT_DIM()).size(TEXT_SMALL));
        egui::Grid::new("h_src").num_columns(4).striped(true).show(ui, |ui| {
            for (i, s) in h.sources.iter().enumerate() {
                ui.label(&s.name);
                // Nothing to measure from yet just after a start: no false 0 fps (numbers audit #3).
                let text = match (s.alive, s.measured) {
                    (false, _) => "no signal".to_string(),
                    (true, false) => "measuring…".to_string(),
                    (true, true) => format!("{:.1} fps", s.fps),
                };
                ok(ui, s.alive && !s.slow(), text);
                ui.label(RichText::new(format!("set to {}", s.expected_fps)).color(TEXT_DIM()));
                ui.label(RichText::new(extras.get(i).cloned().unwrap_or_default()).color(TEXT_DIM()));
                ui.end_row();
            }
        });
        if !h.files.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new("FILES BEING RECORDED").color(TEXT_DIM()).size(TEXT_SMALL));
            egui::Grid::new("h_files").num_columns(5).striped(true).show(ui, |ui| {
                for t in ["File", "Frames", "Repeated", "Dropped", "Waiting"] {
                    ui.label(RichText::new(t).color(TEXT_DIM()).size(TEXT_SMALL));
                }
                ui.end_row();
                for f in &h.files {
                    ui.label(&f.label);
                    let r = ui.label(RichText::new(if f.failed { "failed".into() } else { f.encoded.to_string() }).color(if f.failed { AMBER() } else { TEXT_STRONG() }));
                    if f.resized > 0 {
                        r.on_hover_text(format!("{} frames were rescaled because the source changed size", f.resized));
                    }
                    // Totals for the take; amber only for trouble in the last minute (numbers audit #17).
                    let recent = |ui: &mut egui::Ui, bad: bool, total: u64, recent: u64| {
                        ui.label(RichText::new(total.to_string()).color(if bad { AMBER() } else { TEXT_STRONG() })).on_hover_text(format!("{recent} in the last minute"));
                    };
                    recent(ui, f.repeating(), f.repeated, f.recent_repeated);
                    recent(ui, f.dropping(), f.dropped, f.recent_dropped);
                    ok(ui, f.backlog <= 30, f.backlog.to_string());
                    ui.end_row();
                }
            });
            ui.label(RichText::new(format!("Repeated: the source skipped a frame (filled in). Dropped: extra frames from a fast source. Amber when there were {} or more in the last minute. Waiting: frames still to be saved (should stay small).", crate::engine::health::RECENT_FRAMES_LIMIT)).size(TEXT_SMALL).color(TEXT_DIM()));
        }
        ui.add_space(8.0);
        ui.label(RichText::new("AUDIO").color(TEXT_DIM()).size(TEXT_SMALL));
        egui::Grid::new("h_audio").num_columns(3).striped(true).show(ui, |ui| {
            for a in &h.audio {
                ui.label(&a.name);
                ok(ui, a.alive, if a.alive { "OK".into() } else { "no signal".into() });
                ok(ui, a.resyncs == 0, format!("{} re-syncs", a.resyncs));
                ui.end_row();
            }
        });
        ui.add_space(6.0);
        ok(ui, h.compositor_skips == 0, format!("Program frames skipped (computer too busy): {}", h.compositor_skips));
    }

    // ---- pre-show check -----------------------------------------------------------------

    fn start_precheck(&mut self, then: Option<Then>) {
        let Some(e) = &self.engine else {
            self.toast(NOT_RUNNING.into(), true);
            return;
        };
        let mut items = e.local_checks();
        let dests: Vec<_> = self.cfg.streaming.destinations.iter().filter(|d| d.enabled).cloned().collect();
        let check_streams = then != Some(Then::Record) && !dests.is_empty() && !e.is_streaming();
        let dests = if check_streams { dests } else { Vec::new() };
        // Opening every encoder at once takes a moment: off the UI thread.
        let plan = e.encoder_plan();
        if plan.is_none() {
            items.push(CheckItem { level: Level::Ok, what: precheck::ENCODERS.into(), detail: format!("{} · in use now", e.encoder_description()) });
        }
        let waiting = dests.len() + plan.is_some() as usize;
        let rx = (waiting > 0).then(|| precheck::check_in_background(plan, dests));
        self.precheck = Some(Precheck { items, rx, waiting, then, started: Instant::now() });
    }

    fn precheck_dialog(&mut self, ctx: &egui::Context) {
        /// What the check has round its list: its heading, verdict, buttons and margins.
        const PRECHECK_REST: f32 = 170.0;
        let Some(pc) = self.precheck.as_mut() else { return };
        if let Some(rx) = &pc.rx {
            loop {
                match rx.try_recv() {
                    Ok(item) => {
                        pc.items.push(item);
                        pc.waiting = pc.waiting.saturating_sub(1);
                    }
                    Err(crossbeam_channel::TryRecvError::Empty) => break,
                    // The checks are over, whether or not each one answered.
                    Err(crossbeam_channel::TryRecvError::Disconnected) => {
                        pc.waiting = 0;
                        break;
                    }
                }
            }
            if pc.waiting > 0 && pc.started.elapsed() > Duration::from_secs(20) {
                // Don't wait for ever on a server that never answers.
                pc.items.push(CheckItem { level: Level::Warn, what: "Pre-show check".into(), detail: format!("{} check(s) didn't answer in time", pc.waiting) });
                pc.waiting = 0;
            }
            if pc.waiting == 0 {
                pc.rx = None;
            }
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let worst = precheck::worst(&pc.items);
        let done = pc.waiting == 0;
        let then = pc.then;
        // Nothing to worry about: carry on straight away.
        if done && worst == Level::Ok && then.is_some() {
            self.precheck = None;
            match then {
                Some(Then::Record) => self.start_recording_now(),
                Some(Then::Live) => self.start_stream_now(),
                None => {}
            }
            return;
        }
        let mut close = false;
        let mut proceed = false;
        let mut again = false;
        let mut open_sync = false;
        let items = pc.items.clone();
        let waiting = pc.waiting;
        let r = egui::Modal::new(egui::Id::unique("precheck")).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.heading(match then {
                Some(Then::Record) => "Pre-show check: before recording",
                Some(Then::Live) => "Pre-show check: before going live",
                None => "Pre-show check",
            });
            let (verdict, vcolor) = precheck_verdict(&items, done, then.is_some());
            ui.label(RichText::new(verdict).strong().color(vcolor));
            ui.add_space(4.0);
            // (Shorter in a low window, so the buttons under it stay in reach.)
            let most = (ui.ctx().content_rect().height() - PRECHECK_REST).clamp(80.0, 420.0);
            // (Its bar is there whenever there's more: the last lines matter as much.)
            ui.spacing_mut().scroll = crate::settings::always_shown_bar();
            // A long name goes on to another line, and leaves what was found
            // room to be read.
            let name = |ui: &egui::Ui, text: RichText| egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Wrap), 230.0, egui::TextStyle::Body);
            egui::ScrollArea::vertical().max_height(most).show(ui, |ui| {
                egui::Grid::new("checks").num_columns(3).spacing([10.0, 6.0]).show(ui, |ui| {
                    for it in &items {
                        let (sym, color) = match it.level {
                            Level::Note => ("–", TEXT_DIM()),
                            Level::Ok => ("✔", GREEN()),
                            Level::Warn => ("⚠", AMBER()),
                            Level::Fail => ("✖", ERROR()),
                        };
                        ui.label(RichText::new(sym).color(color).strong());
                        let what = name(ui, RichText::new(&it.what).strong());
                        ui.label(what);
                        ui.add(egui::Label::new(RichText::new(&it.detail).color(if it.level <= Level::Ok { TEXT_DIM() } else { color })).wrap());
                        ui.end_row();
                    }
                    for (what, how) in still_checking(&items, waiting) {
                        ui.spinner();
                        let what = name(ui, RichText::new(what));
                        ui.label(what);
                        ui.label(RichText::new(how).color(TEXT_DIM()));
                        ui.end_row();
                    }
                });
                if items.iter().any(|i| i.what == precheck::NDI && i.level != Level::Ok) {
                    ui.add_space(6.0);
                    crate::settings::ndi_offer(ui);
                }
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if then.is_some() {
                    let label = if worst == Level::Fail { "Start anyway" } else { "Start" };
                    if ui.add_enabled(done, egui::Button::new(RichText::new(label).color(if worst == Level::Fail { TEXT_STRONG() } else { Color32::WHITE })).fill(if worst == Level::Fail { AMBER_DIM() } else { ACCENT_FILL() })).clicked() {
                        proceed = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                } else if ui.button("Close").clicked() {
                    close = true;
                }
                if ui.button("Check again").clicked() {
                    again = true;
                }
                if then.is_none() && ui.button("Measure lip sync…").on_hover_text("Clap once: Cutaway works out the audio and video delays").clicked() {
                    close = true;
                    open_sync = true;
                }
            });
        });
        close |= esc_closes(&r);
        if again {
            self.precheck = None;
            self.start_precheck(then);
        } else if proceed {
            self.precheck = None;
            match then {
                Some(Then::Record) => self.start_recording_now(),
                Some(Then::Live) => self.start_stream_now(),
                None => {}
            }
        } else if close {
            self.precheck = None;
        }
        if open_sync {
            self.sync = Some(SyncWizard::default());
        }
    }

    // ---- lip sync ---------------------------------------------------------------------

    fn sync_dialog(&mut self, ctx: &egui::Context) {
        let Some(w) = self.sync.as_mut() else { return };
        let Some(engine) = &self.engine else {
            self.sync = None;
            return;
        };
        let result = w.job.as_ref().and_then(|j| j.result.lock_ok().clone());
        if let Some(r) = &result {
            let n = r.video.len() + r.audio.len();
            if w.apply.len() != n {
                w.apply = r.video.iter().chain(&r.audio).map(|i| i.event.is_some() && i.suggested_ms != i.current_ms).collect();
            }
        }
        let mut start = false;
        let mut close = false;
        let mut apply: Option<(Vec<(String, u32)>, Vec<(String, u32)>)> = None;
        let busy = engine.is_recording() || engine.is_streaming();
        let r = egui::Modal::new(egui::Id::unique("lipsync")).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.heading("Lip sync");
            match (&w.job, &result) {
                (None, _) => {
                    ui.label("Cutaway finds one clap in every camera and every input, and sets the delays that line them up.");
                    ui.add_space(6.0);
                    ui.label("1. Stand where every camera can see your hands (a clapperboard works too).");
                    ui.label("2. Press Start, then clap once, sharply, near a microphone.");
                    ui.label(RichText::new("Cutaway listens for 6 seconds. Keep other sounds and movement down.").color(TEXT_DIM()));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.add(egui::Button::new(RichText::new("Start").color(Color32::WHITE)).fill(ACCENT_FILL())).clicked() {
                            start = true;
                        }
                        if ui.button("Cancel").clicked() {
                            close = true;
                        }
                    });
                }
                (Some(job), None) => {
                    let p = job.progress();
                    ui.add_space(8.0);
                    ui.label(RichText::new(if p < 0.12 { "Get ready…" } else { "Clap now!" }).size(TEXT_TITLE).strong().color(if p < 0.12 { TEXT_DIM() } else { AMBER() }));
                    ui.add_space(6.0);
                    ui.add(egui::ProgressBar::new(p).desired_width(520.0));
                    ui.ctx().request_repaint_after(Duration::from_millis(50));
                }
                (Some(_), Some(r)) => {
                    if let Some(p) = &r.problem {
                        ui.label(RichText::new(format!("⚠ {p}")).color(AMBER()));
                        ui.add_space(4.0);
                    }
                    // (Many cameras and mics scroll, so the buttons stay in the window.)
                    let rows = (ctx.content_rect().height() - 220.0).max(120.0);
                    egui::ScrollArea::vertical().max_height(rows).auto_shrink([false, true]).show(ui, |ui| egui::Grid::new("sync_results").num_columns(5).striped(true).spacing([14.0, 6.0]).show(ui, |ui| {
                        for t in ["", "", "Clap", "Delay now", "Suggested"] {
                            ui.label(RichText::new(t).color(TEXT_DIM()).size(TEXT_SMALL));
                        }
                        ui.end_row();
                        for (k, (kind, item)) in r.video.iter().map(|i| ("Video", i)).chain(r.audio.iter().map(|i| ("Audio", i))).enumerate() {
                            let can = item.event.is_some() && item.suggested_ms != item.current_ms;
                            outlined(ui, |ui| ui.add_enabled(can, egui::Checkbox::without_text(&mut w.apply[k])));
                            ui.label(format!("{kind}: {}", item.name));
                            if item.event.is_some() {
                                ui.label(RichText::new("✔ found").color(GREEN()));
                            } else {
                                ui.label(RichText::new("not found").color(TEXT_DIM()));
                            }
                            ui.label(format!("{} ms", item.current_ms));
                            let color = if item.suggested_ms != item.current_ms && item.event.is_some() { TEXT_STRONG() } else { TEXT_DIM() };
                            ui.label(RichText::new(format!("{} ms", item.suggested_ms)).color(color));
                            ui.end_row();
                        }
                    }));
                    ui.add_space(6.0);
                    ui.label(RichText::new("The latest camera or input sets the time; everything else is held back to match it. Sources and inputs restart for a moment when delays change.").size(TEXT_SMALL).color(TEXT_DIM()));
                    if busy {
                        ui.label(RichText::new("Stop recording and streaming to apply.").color(AMBER()));
                    }
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let any = w.apply.iter().any(|a| *a);
                        if ui.add_enabled(any && !busy, egui::Button::new(RichText::new("Apply").color(Color32::WHITE)).fill(ACCENT_FILL())).clicked() {
                            let pick = |items: &[crate::engine::lipsync::SyncItem], offset: usize| -> Vec<(String, u32)> {
                                items.iter().enumerate().filter(|(k, _)| w.apply[offset + k]).map(|(_, i)| (i.name.clone(), i.suggested_ms)).collect()
                            };
                            apply = Some((pick(&r.video, 0), pick(&r.audio, r.video.len())));
                        }
                        if ui.button("Try again").clicked() {
                            start = true;
                        }
                        if ui.button("Close").clicked() {
                            close = true;
                        }
                    });
                }
            }
        });
        close |= esc_closes(&r);
        if start {
            if let Some(w) = self.sync.as_mut() {
                w.job = Some(engine.measure_sync(6.0));
                w.apply.clear();
            }
        }
        if let Some((video, audio)) = apply {
            let mut cfg = self.cfg.clone();
            cfg.scenes = self.scenes.clone();
            for (name, ms) in &video {
                if let Some(s) = cfg.sources.iter_mut().find(|s| &s.name == name) {
                    s.delay_ms = *ms;
                }
            }
            for (name, ms) in &audio {
                if let Some(a) = cfg.audio.iter_mut().find(|a| &a.name == name) {
                    a.delay_ms = *ms;
                }
            }
            let before = self.snapshot(undo::Kind::Settings, "Lip sync delays");
            match self.apply_settings(cfg, ctx) {
                Ok(()) => {
                    self.history.record(before);
                    self.toast(format!("Lip sync: {} delays set", video.len() + audio.len()), false);
                }
                Err(e) => self.toast(e, true),
            }
            close = true;
        }
        if close {
            self.sync = None;
        }
    }

    // ---- second screen ------------------------------------------------------------------

    fn display_window(&mut self, ctx: &egui::Context) {
        if self.cfg.display.output == DisplayOutput::Off || self.engine.is_none() {
            self.display_was_open = false;
            self.display_toggle_full = false;
            return;
        }
        if self.display_was_open && self.display_screen_applied != self.cfg.display.screen {
            // Another screen chosen: a new window there.
            self.display_was_open = false;
            self.display_generation = self.display_generation.wrapping_add(1);
        }
        let mut position = None;
        if !self.display_was_open {
            // Just opened: on its screen, with the keyboard, showing its
            // buttons a moment.
            self.display_was_open = true;
            self.display_screen_applied = self.cfg.display.screen.clone();
            let place = output_placement(ctx, &self.cfg.display);
            self.display_monitor = place.monitor;
            self.display_open_full = place.fullscreen;
            self.display_fullscreen = place.fullscreen;
            position = place.position;
            self.display_focus_frames = 3;
            self.display_controls_until = Some(Instant::now() + Duration::from_secs(3));
        }
        let viewport = egui::ViewportId::from_hash_of(("cutaway_output", self.display_generation));
        let full_now = self.display_fullscreen;
        let controls_until = self.display_controls_until;
        let mut moved = false;
        let mut actual_full = None;
        let multiview = self.cfg.display.output == DisplayOutput::Multiview;
        let prompter = (self.cfg.display.output == DisplayOutput::Prompter).then(|| (self.cfg.prompter.clone(), self.prompter.script.clone(), self.prompter.pos));
        let mut builder = egui::ViewportBuilder::default().with_title("Cutaway: Output").with_icon(app_icon()).with_inner_size([960.0, 540.0]).with_fullscreen(self.display_open_full);
        // (How it opens stays the same while it's open: after that, full
        // screen goes on and off by command, following the window's real
        // state.)
        if let (true, Some(m)) = (self.display_open_full, self.display_monitor) {
            builder = builder.with_monitor(m);
        } else if let Some(p) = position {
            builder = builder.with_position(p);
        }
        if self.self_test.is_some() {
            // Screenshots: beside the main window rather than under it.
            builder = builder.with_position([1500.0, 60.0]);
        }
        // The pictures are normally brought in by Show's monitors and
        // multiview; on any other area the output would freeze, so bring them
        // in here too (a second call in the same frame costs nothing).
        {
            let engine = self.engine.as_ref().unwrap();
            let program_slot = engine.program_preview.clone();
            let preview_slot = engine.preview_bus.clone();
            let sources: Vec<Arc<FrameSlot>> = if multiview { engine.sources.iter().map(|s| s.preview.clone()).collect() } else { Vec::new() };
            self.texture(ctx, "program", &program_slot);
            self.texture(ctx, "previewbus", &preview_slot);
            for (i, slot) in sources.iter().enumerate() {
                self.texture(ctx, &format!("src{i}"), slot);
            }
        }
        let program = self.textures.get("program").map(|t| t.1.id());
        let preview = self.textures.get("previewbus").map(|t| t.1.id());
        let engine = self.engine.as_ref().unwrap();
        let tiles: Vec<(String, Option<egui::TextureId>, f32, bool, bool)> = {
            let tally = self.tally();
            engine
                .sources
                .iter()
                .enumerate()
                .map(|(i, s)| (s.name.clone(), self.textures.get(&format!("src{i}")).map(|t| t.1.id()), s.size.0 as f32 / s.size.1 as f32, tally.on_air(i), tally.in_preview(i)))
                .collect()
        };
        let canvas_aspect = engine.info.canvas.0 as f32 / engine.info.canvas.1 as f32;
        let live_name = self.live_scene().map(|s| s.name.clone()).unwrap_or_default();
        let preview_name = engine.switcher.preview().map(|p| p.name);
        let recording = engine.is_recording();
        let clocks = self.cfg.display.clocks.then(|| {
            let st = self.rundown.status(&self.cfg.rundown.segments);
            let segment = st.index.map(|_| (st.name.clone(), st.elapsed, st.planned));
            let rec = match &engine.status.lock_ok().rec {
                RecState::Recording { since, .. } => Some(since.elapsed()),
                _ => None,
            };
            (segment, rec, self.cfg.ui.clock_12h)
        });
        let mut close = false;
        let mut toggle_full = std::mem::take(&mut self.display_toggle_full);
        let mut for_desk = Vec::new();
        ctx.show_viewport_immediate(viewport, builder, |ui, _class| {
            let ctx = ui.ctx().clone();
            // It takes the keyboard when it opens or goes full screen (so
            // Esc gets you out): the rest of what's typed there is for the
            // desk's shortcuts (2, Space, ⌘Z…), as if typed on the desk.
            for_desk = ctx.input(|i| i.events.iter().filter(|e| output_passes_on(e)).cloned().collect());
            // Full screen as the window really is (macOS can also leave it
            // with its own controls).
            actual_full = ctx.input(|i| i.viewport().fullscreen);
            let full_now = actual_full.unwrap_or(full_now);
            moved = ctx.input(|i| i.pointer.is_moving() || i.pointer.any_pressed());
            egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::BLACK)).show(ui, |ui| {
                let area = ui.max_rect();
                let resp = ui.interact(area, ui.scope_id().with("out"), Sense::click());
                let painter = ui.painter_at(area);
                let fit = |r: Rect, aspect: f32| {
                    let (w, h) = if r.width() / r.height() > aspect { (r.height() * aspect, r.height()) } else { (r.width(), r.width() / aspect) };
                    Rect::from_center_size(r.center(), vec2(w, h))
                };
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                if let Some((pcfg, script, pos)) = &prompter {
                    production::draw_prompter(ui, area, pcfg, script, *pos);
                } else if !multiview {
                    if let Some(t) = program {
                        painter.image(t, fit(area, canvas_aspect), uv, Color32::WHITE);
                    }
                } else {
                    // Preview and program on top, sources below, with tally.
                    let top = Rect::from_min_size(area.min, vec2(area.width(), area.height() * 0.55));
                    let halves = [Rect::from_min_max(top.min, pos2(top.center().x - 4.0, top.bottom())), Rect::from_min_max(pos2(top.center().x + 4.0, top.top()), top.max)];
                    for (i, (r, tex, name, color)) in
                        [(halves[0], preview, preview_name.clone().unwrap_or_else(|| "PREVIEW".into()), GREEN_BRIGHT()), (halves[1], program, live_name.clone(), ON_AIR())].into_iter().enumerate()
                    {
                        let rr = fit(r.shrink(6.0), canvas_aspect);
                        painter.rect_filled(rr, 0.0, PICTURE_BACK());
                        if let Some(t) = tex {
                            if i == 1 || preview_name.is_some() {
                                painter.image(t, rr, uv, Color32::WHITE);
                            }
                        }
                        painter.rect_stroke(rr, 0.0, Stroke::new(3.0, color), StrokeKind::Outside);
                        // (A hollow dot for next and a filled one for on air, as on the desk.)
                        let label = if i == 1 && recording { format!("{name}  ·  REC") } else { name };
                        name_on_picture(ui, &painter, rr, &label, TEXT_HEADING, (i == 1 || preview_name.is_some()).then_some(i == 1));
                    }
                    let n = tiles.len().max(1);
                    let cols = (n as f32).sqrt().ceil().max(n.min(4) as f32) as usize;
                    let rows = n.div_ceil(cols);
                    let bottom = Rect::from_min_max(pos2(area.left(), top.bottom() + 8.0), area.max);
                    let cw = bottom.width() / cols as f32;
                    let chh = bottom.height() / rows as f32;
                    for (i, (name, tex, aspect, on_air, pv)) in tiles.iter().enumerate() {
                        let cell = Rect::from_min_size(bottom.min + vec2((i % cols) as f32 * cw, (i / cols) as f32 * chh), vec2(cw, chh)).shrink(5.0);
                        let rr = fit(cell, *aspect);
                        painter.rect_filled(rr, 0.0, PICTURE_BACK());
                        if let Some(t) = tex {
                            painter.image(*t, rr, uv, Color32::WHITE);
                        }
                        // (Black with grey lines in every look, like any multiview.)
                        let color = if *on_air { ON_AIR() } else if *pv { GREEN_BRIGHT() } else { Color32::from_gray(70) };
                        painter.rect_stroke(rr, 0.0, Stroke::new(if *on_air || *pv { 3.0 } else { 1.0 }, color), StrokeKind::Outside);
                        name_on_picture(ui, &painter, rr, &format!("{} {}", i + 1, name), TEXT_STATE, (*on_air || *pv).then_some(*on_air));
                    }
                }
                if let Some((segment, rec, twelve)) = &clocks {
                    App::draw_display_clocks(&painter, area, segment.clone(), *rec, *twelve);
                    ui.ctx().request_repaint_after(Duration::from_millis(250));
                }
                if resp.double_clicked() {
                    toggle_full = true;
                }
                // The corner buttons, while the mouse is moving over the
                // window (or over them), like a video player's.
                let button = Rect::from_min_size(area.right_top() + vec2(-60.0, 16.0), vec2(44.0, 44.0));
                let close_button = button.translate(vec2(-54.0, 0.0));
                let b = ui.interact(button, ui.scope_id().with("full screen button"), Sense::click());
                let c = ui.interact(close_button, ui.scope_id().with("close button"), Sense::click());
                let showing = b.hovered() || c.hovered() || controls_until.is_some_and(|t| Instant::now() < t);
                if showing {
                    for (r, hovered) in [(button, b.hovered()), (close_button, c.hovered())] {
                        painter.rect_filled(r, CORNER, if hovered { Color32::from_black_alpha(220) } else { Color32::from_black_alpha(150) });
                    }
                    full_screen_icon(&painter, button.shrink(12.0), !full_now, Color32::WHITE);
                    let x = close_button.shrink(14.0);
                    let s = Stroke::new(2.5, Color32::WHITE);
                    painter.line_segment([x.left_top(), x.right_bottom()], s);
                    painter.line_segment([x.right_top(), x.left_bottom()], s);
                    if b.clicked() {
                        toggle_full = true;
                    }
                    if c.clicked() {
                        close = true;
                    }
                    b.on_hover_text(if full_now { "Leave full screen (Esc)" } else { "Full screen (F, or double-click)" });
                    c.on_hover_text(if full_now { "Close this screen (Esc twice)" } else { "Close this screen (Esc)" });
                } else {
                    resp.on_hover_text(if full_now { "Esc: leave full screen (twice: close). F or double-click: full screen." } else { "Double-click (or F): full screen. Esc: close." });
                }
            });
            if ctx.input(|i| i.key_pressed(Key::F)) {
                toggle_full = true;
            }
            // Esc always gets you out: first out of full screen, then
            // closing the window. Cmd/Ctrl+W closes it straight away.
            if ctx.input(|i| i.key_pressed(Key::Escape)) {
                if full_now {
                    toggle_full = true;
                } else {
                    close = true;
                }
            }
            if ctx.input(|i| i.modifiers.command && i.key_pressed(Key::W)) {
                close = true;
            }
            if ctx.input(|i| i.viewport().close_requested()) {
                close = true;
            }
        });
        if !for_desk.is_empty() {
            self.output_keys.extend(for_desk);
            ctx.request_repaint();
        }
        if let Some(f) = actual_full {
            self.display_fullscreen = f;
        }
        if moved {
            self.display_controls_until = Some(Instant::now() + Duration::from_secs(2));
        }
        if let Some(t) = self.display_controls_until {
            if Instant::now() < t {
                // Hide the button on time even if nothing else moves.
                ctx.request_repaint_after_for(t - Instant::now(), viewport);
            } else {
                self.display_controls_until = None;
                ctx.request_repaint_of(viewport);
            }
        }
        if toggle_full {
            self.display_fullscreen = !self.display_fullscreen;
            ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Fullscreen(self.display_fullscreen));
            if self.display_fullscreen {
                self.display_focus_frames = 3;
            }
        }
        if self.display_focus_frames > 0 {
            // Keys go to the focused window: without this, Esc pressed on a
            // freshly opened full-screen output went to the main window.
            self.display_focus_frames -= 1;
            ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Focus);
            ctx.request_repaint_of(viewport);
        }
        if close {
            self.cfg.display.output = DisplayOutput::Off;
            self.cfg_dirty = true;
            // The main window takes the keyboard back.
            ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, egui::ViewportCommand::Focus);
        }
    }

    // ---- settings ---------------------------------------------------------------

    /// The settings as they are now, scenes included (they can have
    /// changes not saved yet).
    fn live_settings(&self) -> Config {
        let mut cfg = self.cfg.clone();
        cfg.scenes = self.scenes.clone();
        cfg
    }

    /// A settings window on the settings as they are now.
    fn new_settings(&self) -> SettingsUi {
        let win = SettingsUi::new(self.live_settings()).with_jobs(self.google_jobs.clone());
        match self.settings_page {
            Some(section) => win.open_at(section),
            None => win,
        }
    }

    /// `diagnostics`: also the engine's log and facts (only that page and the problem report read them).
    fn settings_context(&self, diagnostics: bool) -> SettingsContext {
        let mut facts = Vec::new();
        let (mut recording, mut streaming, mut log, mut levels, mut vcam_on) = (false, false, Vec::new(), Vec::new(), false);
        let (mut meters, mut on) = (Vec::new(), Vec::new());
        if let Some(e) = &self.engine {
            recording = e.is_recording();
            streaming = e.is_streaming();
            vcam_on = e.virtual_camera_on();
            levels = e.audio.iter().map(|a| a.shared.levels_db()).collect();
            meters = e.input_levels();
            on = (0..e.audio.len()).map(|i| e.is_on(i)).collect();
            let st = e.status.lock_ok();
            if diagnostics {
                log = st.log.iter().cloned().collect();
            }
            if diagnostics {
                facts.push(("Recording encoder".into(), e.encoder_description()));
                if !st.stream.encoder.is_empty() {
                    facts.push(("Stream encoder".into(), st.stream.encoder.clone()));
                }
                facts.push(("Graphics card".into(), e.info.compositor.clone()));
                facts.push(("Program".into(), format!("{}×{} @ {} fps", e.info.canvas.0, e.info.canvas.1, e.info.fps)));
                for s in &e.sources {
                    facts.push((format!("Source: {}", s.name), s.description()));
                }
                for a in &e.audio {
                    facts.push((format!("Audio: {}", a.name), a.description()));
                }
                facts.push(("NDI".into(), if crate::engine::ndi::available() { "installed".into() } else { "not installed".into() }));
            }
        } else if let (true, Some(err)) = (diagnostics, &self.engine_error) {
            facts.push(("Engine".into(), format!("not running: {err}")));
        }
        let (midi_last, midi_connected) = match &self.midi {
            Some(m) => {
                let last = m.shared.last.lock_ok().filter(|(_, t)| t.elapsed() < Duration::from_secs(2)).map(|(msg, _)| msg.describe());
                (last, m.shared.connected.lock_ok().clone())
            }
            None => (None, Vec::new()),
        };
        let disk_rate = self.engine.as_ref().and_then(|e| e.status.lock_ok().disk.clone()).filter(|d| d.measured).zip(self.take_rate_estimate).map(|(d, e)| (d.rate, e));
        SettingsContext {
            recording,
            streaming,
            disk_rate,
            engine_facts: facts,
            log,
            config_path: self.save_path.clone(),
            profiles_dir: self.save_path.as_ref().map(|p| crate::config::profiles_dir(p)),
            midi_last,
            midi_connected,
            remote_port: self.remote.as_ref().map(|r| r.port),
            osc_port: self.osc.as_ref().map(|o| o.port),
            captions_status: self.engine.as_ref().and_then(|e| e.captions()).map(|c| c.status()),
            vcam_on,
            input_levels: levels,
            input_meters: meters,
            input_on: on,
            talkback_key: self.key_label_or(crate::control::shortcuts::Builtin::Talkback, ""),
            undo_key: self.key_label_or(crate::control::shortcuts::Builtin::Undo, ""),
            syrin: {
                // (Only what the page shows: not the soundsets browsed here.)
                let st = self.syrinscape.state.lock_ok();
                crate::control::syrinscape::SyrinState { mood: st.mood, elements: st.elements.clone(), volume: st.volume, problem: st.problem.clone(), busy: st.busy, ..Default::default() }
            },
            cut_pads: self.engine.as_ref().map(|e| e.pads.cut_files()).unwrap_or_default(),
            stinger: self.engine.as_ref().map(|e| e.stinger.info()),
            guest_reach: crate::engine::guests::hub().reach(),
            guest_base: crate::engine::guests::hub().base_url(),
            guest_status: crate::engine::guests::hub().guests(),
            ndi_watchers: self.engine.as_ref().and_then(|e| e.ndi_watchers()),
            on_air: self.live_scene().map(|live| live.layers.iter().filter_map(|l| self.cfg.sources.get(l.source).map(|s| s.uid)).collect()).unwrap_or_default(),
            on_air_scene: self.live_scene().map(|live| live.name.clone()),
            undo: self.history.can_undo().map(String::from),
            redo: self.history.can_redo().map(String::from),
            pictures: Vec::new(),
            slots: Vec::new(),
            show_fps: self.engine.as_ref().map(|e| e.info.fps).unwrap_or(30),
            virtual_ptz: Vec::new(),
            graphics_now: self.graphics_now(),
            rotations_now: self.engine.as_ref().map(|e| e.rotations.list().into_iter().map(|r| (r.name, r.running)).collect()).unwrap_or_default(),
        }
    }

    /// The graphics as they are on the program now (the Graphics pages'
    /// Show / Take off, clocks and timers).
    fn graphics_now(&self) -> Vec<crate::settings::GraphicNow> {
        let Some(e) = &self.engine else { return Vec::new() };
        e.graphics
            .list()
            .into_iter()
            .enumerate()
            .map(|(i, (name, on, problem))| crate::settings::GraphicNow { running: e.graphics.timers.running(&name), clock: e.graphics.clock_text(i).map(|c| c.0), name, on, problem })
            .collect()
    }

    /// What a Settings page shows from the running show, the sources'
    /// pictures (as the multiview shows them) included.
    fn settings_info(&mut self, ctx: &egui::Context) -> SettingsContext {
        let section = self.settings.as_ref().map(|w| w.section());
        let mut info = self.settings_context(section == Some(crate::settings::Section::Diagnostics));
        // (Only the Sources page shows the pictures.)
        if let (Some(e), Some(crate::settings::Section::Sources)) = (&self.engine, section) {
            let slots: Vec<(usize, u64, Arc<FrameSlot>)> = e.sources.iter().enumerate().map(|(i, s)| (i, s.uid, s.preview.clone())).collect();
            info.virtual_ptz = e.sources.iter().enumerate().filter_map(|(i, s)| Some((s.uid, e.ptz(i)?.virt.clone()?))).collect();
            info.slots = slots.iter().map(|(_, uid, slot)| (*uid, slot.clone())).collect();
            for (i, uid, slot) in slots {
                let size = slot.latest().map(|(_, f)| [f.width, f.height]);
                if let (Some(tex), Some(size)) = (self.texture(ctx, &format!("src{i}"), &slot), size) {
                    info.pictures.push(crate::settings::Picture { uid, tex, size });
                }
            }
        }
        info
    }

    /// Do what a Settings page asked for.
    fn settings_action(&mut self, action: SettingsAction, ctx: &egui::Context) {
        match action {
            SettingsAction::None => {}
            SettingsAction::Close => {
                // (A page that saves as you go: what's still in a box is kept.)
                if let Some(a) = self.settings.as_mut().and_then(|w| w.take_live()) {
                    self.settings_action(a, ctx);
                }
                self.settings = None;
            }
            SettingsAction::Live { cfg, base, label } => {
                let before = self.snapshot(undo::Kind::Settings, label);
                // Only what was changed on the page: the desk's changes stay.
                let merged = self.live_settings().with_edits(&base, &cfg);
                self.quiet_save = true;
                let result = self.apply_settings(merged, ctx);
                self.quiet_save = false;
                // (Scenes renamed, moved, added or deleted on Scenes › Scenes
                // are a step too.)
                if result.is_ok() && (before.settings_differ(&self.cfg) || before.scenes != self.scenes) {
                    self.history.record(before);
                }
                let now = self.live_settings();
                match self.settings.as_mut() {
                    Some(win) => win.applied_live(result, &cfg, &now),
                    None => {
                        if let Err(e) = result {
                            self.toast(format!("Couldn't save a change: {e}"), true);
                        }
                    }
                }
            }
            SettingsAction::Undo => self.undo(ctx),
            SettingsAction::Redo => self.redo(ctx),
            SettingsAction::Go(place) => self.go(place),
            SettingsAction::CloseupHelp(show) => {
                self.cfg.ui.hide_closeup_help = !show;
                self.cfg_dirty = true;
            }
            SettingsAction::EditLayout(name) => self.edit_scene_layout(&name),
            SettingsAction::Run(a) => {
                if let Err(e) = self.run_action(a) {
                    self.toast(e, true);
                }
            }
            SettingsAction::MakeNameTitle => {
                if let Some(name) = self.make_name_title(ctx) {
                    let now = self.live_settings();
                    if let Some(win) = self.settings.as_mut() {
                        win.restored(&now);
                        win.pick_graphic(&name);
                    }
                }
            }
            SettingsAction::ReloadGraphic(name) => {
                if let Some(e) = &self.engine {
                    if let Some(i) = e.graphics.index_of(&name) {
                        e.graphics.reload(i);
                    }
                }
            }
            SettingsAction::RemoveMyData => self.remove_my_data(ctx),
            SettingsAction::VirtualCamera(on) => self.set_virtual_camera(on),
            SettingsAction::MeasureSync => {
                self.settings = None;
                self.sync = Some(SyncWizard::default());
            }
            SettingsAction::Replace { cfg, show } => self.replace_settings(*cfg, show, ctx),
            SettingsAction::Shows(what) => self.edit_shows(what, ctx),
            SettingsAction::SwitchShow(name) => self.confirm = Some(Confirm::SwitchShow(name)),
            SettingsAction::Apply { cfg, base } => {
                let before = self.snapshot(undo::Kind::Settings, "Settings change");
                // Only what was changed in Settings: a fader moved or a
                // transition picked on the desk meanwhile stays as it is.
                let cfg = self.live_settings().with_edits(&base, &cfg);
                let result = self.apply_settings(cfg, ctx);
                let ok = result.is_ok();
                if ok && before.settings_differ(&self.cfg) {
                    self.history.record(before);
                }
                if let Some(win) = self.settings.as_mut() {
                    win.applied(result, &self.cfg);
                }
            }
        }
    }

    /// Every setting at once, as one Undo step: a settings file imported as
    /// the new show `show`, or (None) reset to defaults, which leaves the
    /// open show and carries on without one (More › Shows). Not while
    /// recording or live, as switching shows.
    fn replace_settings(&mut self, mut cfg: Config, show: Option<String>, ctx: &egui::Context) {
        if self.engine.as_ref().is_some_and(|e| e.is_recording() || e.is_streaming()) {
            self.toast("Stop recording and streaming first: this changes every setting".into(), true);
            return;
        }
        if self.youtube_unanswered() {
            return;
        }
        self.end_temp_preview();
        // The show that's open is kept as it is now, never written over.
        // (The import's name is picked after: this setup may just have had it.)
        let Some(name) = self.keep_open_show(show.is_some(), show.as_deref()) else { return };
        let label = if show.is_some() { "Import settings" } else { "Reset to defaults" };
        // (A name that's free may still be in the steps of one long gone.)
        self.history.show_renamed(&name, "");
        let before = self.snapshot(undo::Kind::Show, label);
        // Its own scenes (settings without any make them from its sources).
        if cfg.scenes.is_empty() {
            cfg.scenes = cfg.effective_scenes();
        }
        cfg.ui.profile = name.clone();
        // This computer's own settings (interface size, updates, the remote
        // and its PIN, MIDI device and headphones) stay as they are.
        cfg.ui.keep_this_computers(&self.cfg.ui);
        crate::computer::carry(&self.cfg, &mut cfg);
        match self.apply_settings_as(cfg, ctx, true) {
            Ok(()) => {
                self.history.record(before);
                self.toast(if name.is_empty() { format!("{label}: done. ↶ Undo puts the old settings back") } else { format!("Imported as a new show, \"{name}\". ↶ Undo goes back to how it was") }, false);
            }
            Err(e) => self.toast(e, true),
        }
        let now = self.live_settings();
        if let Some(win) = self.settings.as_mut() {
            win.replaced(&now);
        }
    }

    /// Apply new settings: live where possible, otherwise rebuild the engine.
    fn apply_settings(&mut self, mut new: Config, ctx: &egui::Context) -> Result<(), String> {
        // Panels folded or moved while Settings was open stay that way.
        new.ui.panel_order = self.cfg.ui.panel_order.clone();
        new.ui.folded = self.cfg.ui.folded.clone();
        new.ui.opened = self.cfg.ui.opened.clone();
        let waiting = crate::standins::waiting(&self.cfg);
        self.apply_settings_as(new, ctx, false)?;
        // The first camera, with the test pictures still there: ask, once.
        let on_air = self.engine.as_ref().is_some_and(|e| e.is_recording() || e.is_streaming());
        if waiting && !on_air && self.confirm.is_none() {
            self.confirm = crate::standins::first_camera(&self.cfg).map(Confirm::ReplaceTests);
        }
        Ok(())
    }

    /// The camera (or two) in the test pictures' places, as one Undo step.
    fn replace_tests(&mut self, ctx: &egui::Context) {
        if self.engine.as_ref().is_some_and(|e| e.is_recording() || e.is_streaming()) {
            self.toast("Stop recording and streaming first: this takes the test pictures out of the show".into(), true);
            return;
        }
        let before = self.snapshot(undo::Kind::Settings, "Replace the test pictures");
        let new = crate::standins::replace(&self.live_settings());
        match self.apply_settings_as(new, ctx, true) {
            Ok(()) => {
                self.history.record(before);
                self.toast("The test pictures are gone: your camera has their place".into(), false);
            }
            Err(e) => self.toast(format!("Couldn't replace the test pictures: {e}"), true),
        }
        let now = self.live_settings();
        if let Some(win) = self.settings.as_mut() {
            win.restored(&now);
        }
    }

    /// `own_scenes`: the scenes in `new` already go with its sources (a
    /// show's saved settings, an undo), rather than with the ones running
    /// now (an edit in Settings), so they're not moved with the sources.
    fn apply_settings_as(&mut self, mut new: Config, ctx: &egui::Context, own_scenes: bool) -> Result<(), String> {
        new.validate().map_err(|e| e.to_string())?;
        // Clock graphics show the show's 12/24-hour format.
        new.sync_clock_format();
        if new.remote.ensure_pin() {
            self.toast(format!("The remote's PIN is {}", new.remote.pin), false);
        }
        new.assign_uids();
        // Only the program's size and rate rebuild everything; sources and
        // inputs change live, one by one.
        let restart = self.cfg.needs_restart(&new) || self.engine.is_none();
        let lineup = !restart && self.cfg.lineup_changed(&new);
        let sources_changed = new.sources.len() != self.cfg.sources.len() || new.sources.iter().zip(&self.cfg.sources).any(|(a, b)| a.name != b.name || a.uid != b.uid);
        let control_changed = new.remote != self.cfg.remote || new.midi != self.cfg.midi || new.osc != self.cfg.osc;
        if restart && self.engine.as_ref().is_some_and(|e| e.is_recording() || e.is_streaming()) {
            return Err("Stop recording and streaming first: the program's settings changed (its size, frame rate or background, or how sharp the monitors are)".into());
        }
        // Scenes (the user's own, kept if the settings had none) follow the
        // sources that moved or went. (Another show without any, or a reset,
        // has none: they'd be this one's.)
        if new.scenes.is_empty() && !own_scenes {
            new.scenes = self.cfg.scenes.clone();
        }
        // (A show's or an undone step's settings already say the names that go
        // with them: following again could give a pick to another input.)
        if !own_scenes {
            new.follow_inputs(&self.cfg);
            control::follow_sources(&mut new, &self.cfg);
        }
        let inputs_renamed = new.renamed_inputs(&self.cfg);
        // (The blank ones stay blank, rather than going with those that lose
        // their last picture. A show's own scenes all stay.)
        let blank: Vec<String> = new.scenes.iter().filter(|s| own_scenes || s.layers.is_empty()).map(|s| s.name.clone()).collect();
        let old_uids: Vec<u64> = self.cfg.sources.iter().map(|s| s.uid).collect();
        let new_uids: Vec<u64> = new.sources.iter().map(|s| s.uid).collect();
        if old_uids != new_uids && !own_scenes {
            let new_of = |old: usize| old_uids.get(old).and_then(|u| new_uids.iter().position(|n| n == u));
            for sc in &mut new.scenes {
                sc.remap_sources(&new_of);
            }
        }
        // Close-ups just cut from a camera also get a scene with them side by side.
        if !own_scenes {
            let both = crate::scene::split_scenes(&new.sources, &|i| !old_uids.contains(&new.sources[i].uid), &new.effective_scenes());
            if !both.is_empty() {
                new.scenes = new.effective_scenes();
                new.scenes.extend(both);
            }
        }
        let mut notes = Vec::new();
        let shown = self.engine.as_ref().map(|e| (e.switcher.live(), e.switcher.preview()));
        if !restart {
            if let Some(e) = self.engine.as_mut() {
                e.check_config(&new).map_err(|e| format!("{e:#}"))?;
                if lineup {
                    notes = e.apply_lineup(&new);
                }
                e.update_config(&new).map_err(|e| format!("{e:#}"))?;
            }
        }
        if lineup {
            // Pictures and meters are by number.
            self.textures.clear();
            self.peak_hold.clear();
        }
        // Another show (switched to, imported, undone): a Record waiting for
        // the last one to be saved was for this one.
        if own_scenes && new.ui.profile != self.cfg.ui.profile {
            self.call_off_record();
        }
        let vcam_was = self.engine.as_ref().is_some_and(|e| e.virtual_camera_on()) || self.starting.as_ref().is_some_and(|s| s.vcam);
        let old_names = self.scene_names();
        // Preview turned off (Scenes › Switching): as the bank's Preview
        // button, nothing's left waiting in preview.
        if self.cfg.transition.preview_mode && !new.transition.preview_mode {
            if let Some(e) = &self.engine {
                e.switcher.set_preview(None);
            }
            self.mv_selected = None;
        }
        if own_scenes && new.ui.column_width != self.cfg.ui.column_width {
            // Another show's right-hand column: at the width it's kept with.
            self.column.resets += 1;
        }
        // The segment running stays "now" wherever it is in the list; another
        // show's list isn't this one's.
        let (segs_were, segs) = (&self.cfg.rundown.segments, &new.rundown.segments);
        if own_scenes && self.rundown.is_another(segs_were, segs) {
            if self.rundown.running() {
                self.rundown.go(None);
                if let Some(e) = &self.engine {
                    e.graphics.timers.set_segment(None);
                }
            }
        } else {
            self.rundown.follow(segs_were, segs);
        }
        self.cfg = new;
        self.scenes = if self.cfg.scenes.is_empty() { self.cfg.effective_scenes() } else { self.cfg.scenes.clone() };
        // Scenes renamed in Scenes › Scenes: the one on air keeps its picture under its new name.
        let renamed = control::scene_renames(&old_names, &self.scene_names());
        if let (Some(e), false) = (&self.engine, renamed.is_empty()) {
            e.switcher.rename_scenes(&|n| renamed.iter().find(|(a, _)| a == n).map(|(_, b)| b.clone()));
        }
        if let (Some(e), false) = (&self.engine, inputs_renamed.is_empty()) {
            e.switcher.rename_inputs(&inputs_renamed);
        }
        follow_rename(&mut self.edited_scene, &renamed);
        // A scene deleted in Scenes › Scenes that's in preview or on air
        // goes the way Edit layout's Delete does it (review D9).
        self.follow_deleted_scenes(&old_names);
        if sources_changed {
            // (A show's own scenes already go with its sources: nothing is new.)
            let new_uids: Vec<u64> = self.cfg.sources.iter().map(|s| s.uid).filter(|u| !own_scenes && !old_uids.contains(u)).collect();
            self.reconcile_scenes(&new_uids, &blank);
            if let Some(e) = &self.engine {
                e.set_scenes(&self.cfg.scenes);
            }
            if let (Some((live, preview)), false) = (shown, restart) {
                self.leave_emptied_scenes(&live, preview.as_ref());
            }
        }
        // The scenes on air and in preview have the names their cues and sound
        // go by now, too.
        if let Some(e) = &self.engine {
            e.switcher.follow_bank(&self.scenes);
        }
        // (Drawn from the next frame, or as much of it as the window has room for.)
        self.zoom.wanted = self.cfg.ui.scale.clamp(0.5, 3.0);
        ctx.request_repaint();
        if restart {
            // Starts in the background; the monitors show how it's going.
            self.vcam_wanted = vcam_was;
            self.start_engine();
        }
        if control_changed {
            self.apply_control_settings();
        } else {
            self.apply_services();
        }
        self.save_config();
        if let Some(e) = &self.engine {
            let mut st = e.status.lock_ok();
            for n in &notes {
                st.push(LogLevel::Info, n.clone());
            }
        }
        if let Some(first) = notes.first() {
            let more = if notes.len() > 1 { format!(" (and {} more in the log)", notes.len() - 1) } else { String::new() };
            self.toast(format!("{first}{more}"), false);
        }
        Ok(())
    }

    /// Keep user scenes valid after sources were added/removed/renamed:
    /// the sources new in this change (by identity) get a scene at the end
    /// of the bank, and commands that take a scene by number follow any
    /// that moved (a scene left empty goes, but not one in `blank`, which
    /// was before).
    fn reconcile_scenes(&mut self, new_uids: &[u64], blank: &[String]) {
        if self.cfg.scenes.is_empty() {
            self.scenes = self.cfg.effective_scenes();
            return;
        }
        let before = self.scene_names();
        let is_new = |i: usize| self.cfg.sources.get(i).is_some_and(|s| new_uids.contains(&s.uid));
        let scenes = crate::scene::reconcile(&self.cfg.sources, &self.cfg.scenes, blank, &is_new);
        self.scenes = scenes;
        self.cfg.scenes = self.scenes.clone();
        self.scenes_moved(&before);
    }

    /// Sources went (`live` and `preview`: what was showing before): a scene
    /// on air that lost everything in it is replaced by the first that shows
    /// something, Preview on or off, rather than leaving the program blank.
    /// The one in preview the same.
    fn leave_emptied_scenes(&mut self, live: &Scene, preview: Option<&Scene>) {
        let Some(e) = &self.engine else { return };
        if let (Some(was), Some(now)) = (preview, e.switcher.preview()) {
            if let Some(s) = crate::scene::after_emptied(was, &now, &self.scenes) {
                e.switcher.set_preview(Some(s.clone()));
            }
        }
        if let Some(s) = crate::scene::after_emptied(live, &e.switcher.live(), &self.scenes).cloned() {
            self.take_scene(&s, true);
        }
    }
}

impl App {
    /// While NDI's installer is going, look for NDI now and then; when it
    /// turns up, start what was waiting for it.
    fn tick_ndi(&mut self, ctx: &egui::Context) {
        if crate::net::ndi_install::waiting() {
            let _ = crate::engine::ndi::available();
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if crate::engine::ndi::take_arrived() {
            crate::net::ndi_install::reset();
            if let Some(e) = &self.engine {
                e.ndi_arrived();
            }
            self.toast("NDI is installed and ready".into(), false);
        }
    }
}

impl App {
    /// The first time, make the window fit the screen it opened on.
    fn fit_first_window(&mut self, ctx: &egui::Context) {
        if !self.fit_window {
            return;
        }
        let (screen, inner) = ctx.input(|i| (i.viewport().monitor_size, i.viewport().inner_rect));
        let (Some(screen), Some(inner)) = (screen, inner) else { return };
        self.fit_window = false;
        if screen.x <= 0.0 || screen.y <= 0.0 {
            return;
        }
        let size = first_window_size(inner.size(), screen);
        if size != inner.size() {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(((screen.x - size.x) / 2.0).max(0.0), 30.0)));
        }
    }
}

impl App {
    /// The windows, dialogs and messages over everything (whichever area is open).
    fn over_the_window(&mut self, ctx: &egui::Context) {
        self.display_window(ctx);
        self.guide_window(ctx);
        self.search_window(ctx);
        self.confirm_dialog(ctx);
        self.leaving_card(ctx);
        self.title_dialog(ctx);
        self.marker_name_dialog(ctx);
        self.precheck_dialog(ctx);
        self.sync_dialog(ctx);
        self.rescue_card(ctx);
        self.crash_card(ctx);
        self.toasts(ctx);
        // Warnings the engine wants seen (disk filling up, backup drive full).
        let alerts = self.engine.as_ref().map(|e| std::mem::take(&mut e.status.lock_ok().alerts)).unwrap_or_default();
        for a in alerts {
            self.toast(a, true);
        }
        self.offer_centre();
        self.guest_notes();
        self.was_typing = ctx.text_edit_focused();
        // (Soon looked at again: see `deskkeys::focus`.)
        if ctx.memory(|m| m.focused()) != self.focus_seen {
            ctx.request_repaint();
        }
        // (Last in the frame: whatever it changed in the bank.)
        self.sync_engine_scenes();
    }
}

impl eframe::App for App {
    /// Only the window's size and place are remembered (eframe's
    /// persistence), not egui's own state.
    fn persist_egui_memory(&self) -> bool {
        false
    }

    /// Runs before every frame, and also while the window is minimised or
    /// hidden (eframe then skips drawing but still calls this when a repaint
    /// is asked for). So commands from the phone, Stream Deck, OSC and MIDI
    /// still run, a failed recording is still stopped, a comment on screen
    /// still hides by itself, the prompter still rolls, and the state they
    /// read keeps moving when nobody is looking at the desk.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // The look that's chosen (or the computer's, for Match my computer),
        // before anything draws in the old one.
        if theme::choose(theme::palette_for(self.cfg.ui.look, system_dark(ctx))) {
            style(ctx);
            self.logo = logo_texture(ctx);
        }
        if let Some(z) = self.zoom.fit(ctx.zoom_factor(), ctx.content_rect().size()) {
            // (This frame is laid out again at the new size, before it's seen.)
            ctx.set_zoom_factor(z);
            ctx.request_discard("interface size");
            ctx.request_repaint();
        }
        // Before anything is drawn or a controller's command is read, so no
        // page or button sees the Preview that was on just for the edit.
        if temp_preview_ends(self.edit_restore_preview.is_some(), self.edit_mode, !self.on_show()) {
            self.end_temp_preview();
        }
        self.sync_engine_scenes();
        if let Some(e) = &self.engine {
            e.captions_when_ready();
        }
        self.let_go_unseen(ctx);
        self.handle_requests();
        self.poll_status();
        self.google_answers(ctx);
        self.youtube_news();
        // A comment's time on screen and the prompter's scrolling keep
        // going while the window is minimised (the phone and the second
        // screen still show them).
        self.tick_comments(ctx);
        self.tick_prompter(ctx);
        self.publish_state();
        if (self.remote.is_some() && self.remote_shared.wanted()) || self.midi.is_some() || self.osc.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        // What has to happen on time, minimised or not: the question before
        // quitting, keeping the computer awake, the engine finishing its
        // start, saving settings, a macro's next step after a wait, and the
        // scheduled start.
        self.close_guard(ctx);
        self.tick_leaving(ctx);
        // No sleeping (computer or screens) while recording or live, or while
        // the program shows on a second screen or the virtual camera; nor
        // the computer while the take is still saved or uploads go.
        crate::platform::awake::keep_awake(self.awake_level());
        self.tick_starting(ctx);
        if !self.is_starting() {
            // (The first look at the devices waits for the engine to finish opening its cameras.)
            crate::devices::release_catalog();
        }
        self.autosave();
        // (A slider being dragged is written once it's let go.)
        self.saver.hold(ctx.input(|i| i.pointer.any_down()));
        self.run_queued();
        if let Some(d) = self.next_queued() {
            ctx.request_repaint_after(d);
        }
        self.scheduled_go_live(ctx);
        // (After everything that can go live: uploads wait from that moment.)
        self.tick_uploads();
        // Minimised, this only runs when something asks: so it's asked
        // while any of that is still to come.
        if self.engine.as_ref().is_some_and(|e| e.is_recording() || e.is_streaming()) || self.busy().is_some() {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
        if let Some(since) = self.dirty_since {
            ctx.request_repaint_after(AUTOSAVE_AFTER.saturating_sub(since.elapsed()) + Duration::from_millis(50));
        }
    }

    /// Each area's last tab and the first-show guide's progress, beside
    /// the window's size (this computer, not the show).
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        self.shell.save(storage);
        self.save_guide(storage);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.pass.set(ctx.cumulative_pass_nr());
        if let Some(w) = &self.settings {
            w.begin_pass(ctx.cumulative_pass_nr());
            w.menu_open.set(egui::Popup::is_any_open(&ctx));
        }
        // (The question before quitting, keeping awake, the engine's start,
        // autosave, macro waits and the scheduled start run in `logic`, so
        // they keep going while the window is minimised.)
        // The latest settings step's result, for an Undo of only that step.
        self.history.settle(&self.cfg);
        self.fit_first_window(&ctx);
        self.watch_guest_link();
        if crate::secrets::take_write_failure() {
            let place = if cfg!(windows) { "Credential Manager" } else { "Keychain" };
            self.toast(format!("Cutaway couldn't use the {place}, so your stream keys and passwords are saved in the settings file on this computer. Allow Cutaway to use the {place} to keep them there instead."), true);
        }
        if let Some(w) = self.fat_warning.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.fat_warning = None;
            self.toast(w, true);
        }
        if let Some((e, tell)) = self.saver.take_failure() {
            let text = format!("Couldn't save settings: {e}");
            if tell {
                self.toast(text, true);
            } else {
                self.log(LogLevel::Warning, text);
            }
        }
        if self.saver.busy() {
            ctx.request_repaint_after(Duration::from_millis(100));
        } else if self.say_saved {
            self.toast("Settings saved".into(), false);
        }
        // Controllers' commands, the engine's status, the published state,
        // uploads and queued commands are handled in `logic`, which runs just
        // before this.
        self.tick_ndi(&ctx);
        // Edit layout just opened (E, the tab, a link): mid-show it edits
        // in preview, never the scene on air.
        if self.edit_mode && !self.edit_seen {
            self.edit_opened();
        }
        self.edit_seen = self.edit_mode;
        if self.edit_mode {
            // Another scene came in under the edit (automatic switching, a
            // controller): the keys mustn't carry on with one of its frames.
            if let Some(scene) = self.edit_target() {
                if another_scene(&mut self.edited_scene, &scene.name) {
                    self.selected_layer = None;
                }
            }
        }
        if self.settle_at.is_some_and(|t| Instant::now() >= t) {
            self.settle_at = None;
            if let Ok(me) = crate::net::self_update::Install::here() {
                crate::net::self_update::settled(&me, env!("CARGO_PKG_VERSION"));
            }
        }
        self.handle_keys(&ctx);
        self.run_self_test(&ctx);
        let busy = self.engine.as_ref().is_some_and(|e| e.is_recording() || e.is_streaming());
        if !busy && crate::platform::permissions_changed() {
            self.start_engine();
        }

        // What a page that saves as you go left waiting when you went elsewhere.
        for a in std::mem::take(&mut self.deferred_settings) {
            self.settings_action(a, &ctx);
        }
        self.sync_segment_clock();
        // The rail of areas down the left, the top bar with the area's tabs
        // and the status cluster, then Show's desk or the area's page.
        self.sync_shell();
        let rail = Self::rail_width(&ctx);
        egui::Panel::left("rail").exact_size(rail).resizable(false).frame(egui::Frame::new().fill(PANEL()).inner_margin(egui::Margin::symmetric(0, 6))).show(ui, |ui| self.rail(ui));
        egui::Panel::top("header").exact_size(shell::TOP_BAR).frame(egui::Frame::new().fill(PANEL()).inner_margin(egui::Margin::symmetric(14, 6))).show(ui, |ui| self.top_bar(ui));
        if !self.on_show() {
            egui::CentralPanel::default().frame(egui::Frame::new().fill(BG()).inner_margin(egui::Margin::symmetric(20, 12))).show(ui, |ui| self.area_page(ui));
            self.over_the_window(&ctx);
            return;
        }
        // A second row of scenes when they don't fit in one and the window is tall.
        self.bank_rows = if self.bank_overflows && ctx.content_rect().height() >= 1000.0 { 2 } else { 1 };
        let bank_height = 104.0 + (self.bank_rows - 1) as f32 * (BANK_BUTTON.y + 6.0);
        egui::Panel::bottom("bank").exact_size(bank_height).frame(egui::Frame::new().fill(PANEL()).inner_margin(egui::Margin::symmetric(14, 6))).show(ui, |ui| self.scene_bank(ui));
        // The column on the right: drag its edge to make it wider (kept with the show).
        // (Never so wide that Edit layout's tools don't fit beside it.)
        let widest = (ui.available_width() * 0.6).min(ui.available_width() - DESK_LEAST - 28.0).max(300.0);
        // Its usual width leaves the program room on a small screen.
        let usual = COLUMN_WIDTH.min((ui.available_width() * 0.38).max(300.0));
        let width = if self.cfg.ui.column_width > 0.0 { self.cfg.ui.column_width } else { usual };
        let width = width.clamp(280.0, widest).round();
        let salt = ("column", self.column.resets);
        if self.column.width != width {
            // Another window or interface size: at the width that goes with
            // it, not the one egui remembers from before.
            self.column.width = width;
            let id = ui.scope_id().with(salt);
            ctx.data_mut(|d| d.remove::<egui::PanelState>(id));
        }
        let column = egui::Panel::right(salt)
            .resizable(true)
            .default_size(width)
            .size_range(280.0..=widest)
            .frame(egui::Frame::new().fill(PANEL()).inner_margin(egui::Margin::symmetric(12, 6)))
            .show(ui, |ui| self.right_column(ui));
        self.column_edge(&ctx, column.response.rect);
        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG()).inner_margin(egui::Margin::same(14))).show(ui, |ui| {
            self.desk = ui.max_rect();
            self.monitors(ui)
        });

        self.over_the_window(&ctx);
    }

    /// In this order: the recording is stopped and saved, the settings are on
    /// disk, and only then whatever could take its time or hang (the internet,
    /// then cameras, phones and controllers), each for only so long. Windows
    /// shutting down, or someone tired of waiting, may end Cutaway at any point.
    fn on_exit(&mut self) {
        // Windows, if it starts to shut down from here on, waits for this.
        crate::platform::quit::SESSION.closing();
        // Quitting cleanly soon after an update shows the new version
        // started: say so now, or the update helper takes the quit for a
        // crash and goes back to the old version.
        if self.settle_at.take().is_some() {
            if let Ok(me) = crate::net::self_update::Install::here() {
                crate::net::self_update::settled(&me, env!("CARGO_PKG_VERSION"));
            }
        }
        // A change still in a box on a page that saves as you go is kept.
        if let Some(SettingsAction::Live { cfg, base, .. }) = self.settings.as_mut().and_then(|w| w.take_live()) {
            self.cfg = self.cfg.with_edits(&base, &cfg);
            self.cfg_dirty = true;
        }
        // Written on the saver's own thread while the recording stops, so
        // neither waits for the other: a long shutdown that gets force-quit
        // loses no settings. (Not when everything's about to be removed.)
        if (self.cfg_dirty || self.scenes_dirty) && !crate::forget::wanted() {
            self.save_config();
        }
        self.finish_starting();
        let engine = self.engine.take();
        if let Some(e) = &engine {
            // As the quit question says: a podcast copy already under way
            // (or about to start) stops. A take stopped by quitting itself
            // still gets its copy, as before (but Windows shutting down
            // waits only for the recording).
            if !e.is_recording() || crate::platform::quit::SESSION.is_ending() {
                e.stop_podcast();
            }
            e.stop_and_save();
        }
        // What was still to go up is kept for the next start.
        if !crate::forget::wanted() {
            self.uploads.keep_saved(&self.cfg, engine.as_ref());
        }
        // (Nothing asked for is lost: this returns once it's on disk. What
        // couldn't be saved before is tried again.)
        if crate::forget::wanted() {
            self.saver.wait();
        } else {
            self.saver.finish();
        }
        if let Some((e, _)) = self.saver.take_failure() {
            eprintln!("Couldn't save settings: {e}");
        }
        // Everything's safe now: only then what YouTube still has to be told.
        self.leave_youtube();
        if let Some(h) = crate::engine::guests::started_hub() {
            h.shutdown();
        }
        // Closed as it should: nothing to ask about at the next start.
        crate::crash::closed_cleanly();
        // Windows shutting down can carry on. (An update isn't started then:
        // it would be cut off halfway. It's offered again next time.)
        crate::platform::quit::SESSION.saved();
        // Last: a camera's or a controller's driver may never let go. Cutaway
        // ends all the same, and an update still goes in.
        if !leaving::let_go((engine, self.remote.take(), self.osc.take(), self.midi.take()), leaving::LET_GO) {
            eprintln!("A camera, sound device or controller didn't close in time: Cutaway closes without it");
        }
        if crate::platform::quit::SESSION.is_ending() {
            return;
        }
        // An update that's ready and told to go in: the helper takes over
        // once Cutaway has closed.
        if crate::forget::wanted() {
            return;
        }
        if let Some(e) = crate::net::self_update::on_exit() {
            eprintln!("update: {e}");
        }
    }
}

/// What pressing a strip's ON button did.
#[derive(Debug, PartialEq)]
enum OnPress {
    Nothing,
    /// Turn it on or off.
    Turn(bool),
    /// Let go too soon to turn it off (say how).
    LetGo,
}

/// A strip's ON button. While recording or live (`busy`), turning a mic off
/// takes a one-second hold (as on the phone and the Stream Deck); turning one
/// on stays a click. The talkback mic's is the same, with words of its own (`talk`).
fn on_button(ui: &mut egui::Ui, button: egui::Button, on: bool, busy: bool, talk: Option<&str>) -> OnPress {
    if on && busy {
        let (r, step) = hold::hold_button(ui, button, REC_HOLD_SECS, HOLD_FILL());
        if let Some(talk) = talk {
            r.on_hover_text(format!("{talk}. Hold for a second to turn it off"));
        } else {
            r.on_hover_text("Heard in the mixes: hold for a second to turn it off");
        }
        return match step {
            hold::HoldStep::Done => OnPress::Turn(false),
            hold::HoldStep::LetGo => OnPress::LetGo,
            _ => OnPress::Nothing,
        };
    }
    let tip = if let Some(talk) = talk { talk } else if on { "Heard in the mixes: click to turn it off" } else { "Off: not heard in the mixes. Click to turn it on" };
    if ui.add(button).on_hover_text(tip).clicked() { OnPress::Turn(!on) } else { OnPress::Nothing }
}

/// What the talkback mic's strip says about it. `guests`: "Guests hear it" is ticked.
pub(crate) fn talkback_mic(guests: bool) -> &'static str {
    if guests {
        "TB: your talkback mic. It's left out of the recording and the stream, whether it says ON or OFF. While you hold TALK, remote guests hear it, and so do outputs with Talkback ticked. If you present with this mic, pick another in Sound › Other › Headphones & talkback"
    } else {
        "TB: your talkback mic. It's left out of the recording, the stream and what guests hear, whether it says ON or OFF: only outputs with Talkback ticked hear it, while you hold TALK. If you present with this mic, pick another in Sound › Other › Headphones & talkback"
    }
}

/// Whether an input heard on one side only is worth asking about: a mic in
/// the show, not asked about yet. Sound that's stereo by nature (pads, apps,
/// media, guests) never is.
fn one_side_matters(a: &crate::config::AudioConfig, on: bool, talkback: bool) -> bool {
    let device = a.device.trim();
    on && (a.to_recording || a.to_stream) && !talkback && !a.one_side_ok && !a.is_pads() && !device.starts_with("app:") && !device.starts_with("source:")
}

fn side(left: bool) -> &'static str {
    if left { "left" } else { "right" }
}

/// What's asked about a mic heard on one side only (true: the left).
fn one_side_question(name: &str, left: bool) -> String {
    format!("{name} is heard in the {} ear only, as one mic in a two-input interface is. Put it in the middle? The {} side, silent so far, is then left out.", side(left), side(!left))
}

fn middle_help(left: bool) -> String {
    format!("The {} side is heard in both ears from now on, and the {} side is left out. If a second mic or person is coming on that side, leave it. Its own WAV file, if it records one, keeps both", side(left), side(!left))
}

struct Toast {
    text: String,
    /// When it goes; None stays until clicked.
    until: Option<Instant>,
    error: bool,
    /// Stays its whole time, as an error does, whatever's said meanwhile.
    kept: bool,
    /// An input (its uid) heard on one side only (true: the left): offers to
    /// put it in the middle.
    offer: Option<(u64, bool)>,
}

impl Toast {
    /// Whether it stays up when `text` is said: one passing message at a
    /// time, and never the same words twice.
    fn stays_for(&self, text: &str) -> bool {
        (self.error || self.kept) && self.text != text
    }
}

/// What the top bar and the remotes say while Record waits for the last
/// recording to be saved.
const NEXT_RECORDS: &str = "Recording starts when the last one is saved";

/// What the switch-show question says becomes of this show: one that isn't
/// saved yet is first saved as `unnamed`; what's `waiting` for Apply is lost.
fn switch_keeps(unnamed: Option<&str>, waiting: Option<&str>) -> String {
    let saved = unnamed.map(|m| format!("This setup isn't a show yet, so Cutaway first saves it as \"{m}\" (rename it in More › Shows)."));
    let lost = waiting.map(|w| format!("Some changes are still waiting for Apply ({w}): switching leaves them out. Cancel, then press Apply on the bar at the bottom, to keep them."));
    match (saved, lost) {
        (Some(s), Some(l)) => format!("{s} {l}"),
        (Some(s), None) => s,
        (None, Some(l)) => l,
        (None, None) => "The current show keeps its changes.".into(),
    }
}

/// What the quit confirmation says, for what's running.
fn quit_text(recording: bool, live: bool, busy: Option<String>) -> (String, String, &'static str) {
    let (title, body) = match (recording, live, busy) {
        (true, true, _) => ("Quit while recording and live?".into(), "Cutaway will finish and save this recording, and the broadcast ends on every destination.".into()),
        (false, true, _) => ("Quit while live?".into(), "The broadcast ends on every destination.".into()),
        (true, false, _) => ("Quit while recording?".into(), "Cutaway will finish and save this recording.".into()),
        (false, false, Some(b)) => (
            "Quit before Cutaway has finished?".to_string(),
            format!("Cutaway is still {b}. Saving finishes before Cutaway closes. Uploads stop part way and carry on when you next open Cutaway. The podcast copy stops and isn't saved (Mix.wav is kept)."),
        ),
        (false, false, None) => ("Quit?".into(), String::new()),
    };
    (title, body, "Quit")
}

// ---- drawing helpers -------------------------------------------------------------

/// A monitor shorter than this gets a smaller PREVIEW or PROGRAM label, so
/// TAKE and CUT (or REC) fit under it.
const SMALL_MONITOR: f32 = 90.0;

/// Where a monitor's PREVIEW or PROGRAM label goes, and its text's size.
fn monitor_badge(rect: Rect) -> (Rect, f32) {
    if rect.height() < SMALL_MONITOR {
        (Rect::from_min_size(rect.min + vec2(5.0, 4.0), vec2(66.0, 17.0)), TEXT_SMALL)
    } else {
        (Rect::from_min_size(rect.min + vec2(10.0, 10.0), vec2(86.0, 24.0)), TEXT_BODY)
    }
}

/// How wide buttons with these words are, side by side.
fn buttons_wide(ui: &egui::Ui, words: &[&str]) -> f32 {
    let (between, sides) = (ui.spacing().item_spacing.x, ui.spacing().button_padding.x * 2.0);
    words.iter().map(|w| ui.painter().layout_no_wrap(w.to_string(), egui::TextStyle::Button.resolve(ui.style()), Color32::WHITE).size().x + sides + between).sum::<f32>() - between
}

/// What the top line of Edit layout's bar gives up in a very narrow desk
/// (`row` wide): whether Redo goes under SCENE's ⋯, and ON AIR loses its dot.
fn edit_bar_fit(ui: &egui::Ui, row: f32, in_preview: bool) -> (bool, bool) {
    let redo_away = buttons_wide(ui, if in_preview { &["TAKE", "CUT", "↶", "↷", "Done"] } else { &["● ON AIR", "Preview", "↶", "↷", "Done"] }) > row;
    (redo_away, redo_away && !in_preview && buttons_wide(ui, &["● ON AIR", "Preview", "↶", "Done"]) > row)
}

/// In the narrowest desk there is, Undo and Done have their own place beside
/// TAKE and CUT, or beside ON AIR and Preview: nothing is drawn over them.
#[cfg(test)]
#[test]
fn undo_is_never_under_cut() {
    with_fonts(|ui| {
        // (The app's own margins and text sizes.)
        style(ui.ctx());
        ui.set_style(ui.ctx().global_style());
        for (in_preview, left) in [(true, ["TAKE", "CUT"]), (false, ["● ON AIR", "Preview"])] {
            let (redo_away, dotless) = edit_bar_fit(ui, DESK_LEAST, in_preview);
            assert!(redo_away || in_preview, "it doesn't all fit, so Redo goes first");
            let mut words = left.to_vec();
            if dotless {
                words[0] = "ON AIR";
            }
            words.extend(["↶", "Done"]);
            words.extend((!redo_away).then_some("↷"));
            let wide = buttons_wide(ui, &words);
            assert!(wide <= DESK_LEAST, "{words:?} are {wide} wide");
        }
        assert_eq!(edit_bar_fit(ui, 330.0, false), (false, false), "with room, nothing goes");
    });
}

/// The narrowest the monitors and Edit layout's tools can be.
const DESK_LEAST: f32 = 260.0;

/// Between the program picture and the sources under it, between two
/// sources, and the height of a source's name bar.
const MONITOR_GAP: f32 = 12.0;
const TILE_GAP: f32 = 10.0;
const TILE_LABEL: f32 = 22.0;

/// The shape of the tallest source (its width over its height).
fn tallest_shape(sources: &[crate::engine::SourceHandle]) -> f32 {
    sources.iter().map(|s| s.size.0 as f32 / s.size.1 as f32).fold(f32::MAX, f32::min)
}

/// How `n` sources go in `area`, as big as they can be: how many across and
/// how wide each is. `aspect` is the tallest one's shape.
fn tile_grid(area: egui::Vec2, n: usize, aspect: f32) -> (usize, f32) {
    let mut best = (1, 0.0f32);
    for cols in 1..=n {
        let rows = n.div_ceil(cols);
        let by_width = (area.x - TILE_GAP * (cols as f32 - 1.0)) / cols as f32;
        let h_each = (area.y - TILE_GAP * (rows as f32 - 1.0)) / rows as f32 - TILE_LABEL;
        let w = by_width.min(h_each * aspect);
        if w > best.1 {
            best = (cols, w);
        }
    }
    best
}

/// How tall the program picture is (with the preview or the vertical version
/// beside it: together `aspect` times as wide as tall, and `gaps` more) over
/// `n` sources in `area`. At least `share` of the height, and then as much
/// more as the sources can spare, up to the whole width. Up to four of them
/// give up at most a fifth of the size they'd have, and never go under 120
/// wide for it. More than four are small as it is: they keep their size, and
/// the program gets only what would be left empty under them.
fn program_height(area: egui::Vec2, aspect: f32, gaps: f32, share: f32, n: usize, tile_aspect: f32) -> f32 {
    let widest = (area.x - gaps) / aspect;
    let least = (area.y * share).max(120.0).min(widest).min(area.y);
    if n == 0 {
        return (area.y - MONITOR_GAP).clamp(least, widest.max(least));
    }
    let (_, tile) = tile_grid(vec2(area.x, area.y - least - MONITOR_GAP), n, tile_aspect);
    if tile <= 0.0 {
        return least;
    }
    let tile = if n > 4 { tile } else { (tile * 0.8).max(tile.min(120.0)) };
    let cols = (((area.x + TILE_GAP) / (tile + TILE_GAP) + 0.001) as usize).clamp(1, n);
    let rows = n.div_ceil(cols) as f32;
    let sources = rows * (tile / tile_aspect + TILE_LABEL) + (rows - 1.0) * TILE_GAP;
    (area.y - MONITOR_GAP - sources).clamp(least, widest.max(least))
}

/// The program picture takes the room the cameras under it leave, without
/// making them much smaller, and never less than it always had.
#[cfg(test)]
#[test]
fn the_program_picture_fills_the_desk() {
    let hd = 16.0 / 9.0;
    // The desk inside the window at each size (less the rail, the column,
    // the bars and the margins), with four cameras: about a quarter wider
    // than the 62% of the height it used to stop at.
    for (window, desk, grows) in [("1480x920", vec2(1008.0, 734.0), 1.24), ("1280x800", vec2(780.0, 614.0), 1.14), ("1920x1080", vec2(1420.0, 894.0), 1.25), ("1000x640", vec2(560.0, 454.0), 1.1)] {
        let h = program_height(desk, hd, 0.0, 0.62, 4, hd);
        let was = desk.y * 0.62;
        assert!(h >= was * grows, "{window}: {h} was {was}");
        // Five or more: the sources are as big as they were, and any more
        // room for the program is what was empty under them.
        for (aspect, gaps, share) in [(hd, 0.0, 0.62), (hd * 2.0, 14.0, 0.5)] {
            for n in 5..=12 {
                let was = (desk.y * share).min((desk.x - gaps) / aspect);
                let h = program_height(desk, aspect, gaps, share, n, hd);
                let empty = |h: f32| {
                    let room = desk.y - h - MONITOR_GAP;
                    let (cols, w) = tile_grid(vec2(desk.x, room), n, hd);
                    let rows = n.div_ceil(cols) as f32;
                    (w, room - rows * (w / hd + TILE_LABEL) - (rows - 1.0) * TILE_GAP)
                };
                let (before, now) = (empty(was), empty(h));
                assert!(now.0 >= before.0 - 0.1 && now.1 <= before.1 + 0.1, "{window}, {n} sources, preview {}: {now:?}, was {before:?} (tile width, empty height)", gaps > 0.0);
            }
        }
    }
    // The least desk there is (LEAST_ROOM), with Preview on: the sources
    // still have a row under the two monitors.
    let least = vec2(DESK_LEAST, 210.0);
    let h = program_height(least, hd * 2.0, 14.0, 0.5, 6, hd);
    assert!(least.y - h - MONITOR_GAP > 60.0, "the sources have {} left", least.y - h - MONITOR_GAP);
    // Under Edit layout's tools there: all of the picture shows, however low it is.
    assert!(program_height(vec2(DESK_LEAST, 95.0), hd, 0.0, 0.62, 4, hd) <= 95.0);
    assert!(program_height(vec2(DESK_LEAST, 95.0), hd, 0.0, 0.62, 0, hd) <= 95.0);
    assert!((program_height(vec2(1008.0, 734.0), hd, 0.0, 0.62, 4, hd) * hd - 1008.0).abs() < 1.0, "the whole width at the usual size");
    for desk in [vec2(1008.0, 734.0), vec2(780.0, 614.0), vec2(1420.0, 894.0), vec2(560.0, 454.0), vec2(260.0, 214.0), vec2(1800.0, 500.0)] {
        for (aspect, gaps, share) in [(hd, 0.0, 0.62), (hd * 2.0, 14.0, 0.5), (hd + 0.5625, 14.0, 0.62)] {
            for n in 0..=16 {
                for shape in [hd, 4.0 / 3.0, 0.5625] {
                    let h = program_height(desk, aspect, gaps, share, n, shape);
                    let was = (desk.y * share).max(120.0).min((desk.x - gaps) / aspect);
                    let what = format!("{desk:?} x{aspect} {n} of {shape}: {h}, was {was}");
                    assert!(h >= was - 0.01, "smaller than it was: {what}");
                    assert!(h * aspect + gaps <= desk.x + 0.01, "too wide: {what}");
                    if n > 0 && desk.y - was - MONITOR_GAP > 60.0 {
                        let before = tile_grid(vec2(desk.x, desk.y - was - MONITOR_GAP), n, shape).1;
                        let after = tile_grid(vec2(desk.x, desk.y - h - MONITOR_GAP), n, shape).1;
                        assert!(after >= before * 0.8 - 0.1 && (after >= before - 0.1 || after >= 119.9), "the sources went from {before} to {after}: {what}");
                    }
                }
            }
        }
    }
}

/// How much wider the ON AIR and NEXT tags are for their dot.
const TAG_DOT: f32 = 11.0;

/// On air or next, said by more than red or green (which not everyone can
/// tell apart): a filled dot for on air, a hollow one for next.
fn tally_dot(painter: &egui::Painter, center: egui::Pos2, on_air: bool, color: Color32) {
    if on_air {
        painter.circle_filled(center, 4.0, color);
    } else {
        painter.circle_stroke(center, 3.25, Stroke::new(1.5, color));
    }
}

/// The same over a picture: on a dark disc, so it shows on a white one.
fn tally_dot_on_picture(painter: &egui::Painter, center: egui::Pos2, on_air: bool) {
    painter.circle_filled(center, 8.0, Color32::from_black_alpha(170));
    tally_dot(painter, center, on_air, Color32::WHITE);
}

/// A name in the bottom left corner of a picture on the second screen, white
/// on a dark chip so it reads over a white picture too, with the tally dot
/// (true: on air, false: next) in front of it.
fn name_on_picture(ui: &egui::Ui, painter: &egui::Painter, pic: Rect, name: &str, size: f32, tally: Option<bool>) {
    let font = FontId::proportional(size);
    let dot = if tally.is_some() { 14.0 } else { 0.0 };
    let name = crate::settings::shorten(ui, name, font.clone(), (pic.width() - 20.0 - dot).max(20.0));
    let galley = painter.layout_no_wrap(name, font, Color32::WHITE);
    let size = galley.size() + vec2(10.0 + dot, 4.0);
    let chip = Rect::from_min_size(pic.left_bottom() + vec2(5.0, -5.0 - size.y), size);
    painter.rect_filled(chip, CORNER_SMALL, Color32::from_black_alpha(150));
    if let Some(on_air) = tally {
        tally_dot(painter, pos2(chip.left() + 10.0, chip.center().y), on_air, Color32::WHITE);
    }
    painter.galley(chip.min + vec2(5.0 + dot, 2.0), galley, Color32::WHITE);
}

/// Text drawn a second time half a pixel over, for a bold look (the
/// interface font has no bold of its own).
fn bold_text(painter: &egui::Painter, at: egui::Pos2, align: Align2, text: &str, size: f32, color: Color32) {
    painter.text(at, align, text, FontId::proportional(size), color);
    painter.text(at + vec2(0.6, 0.0), align, text, FontId::proportional(size), color);
}

/// The labels after the scene's name on the program picture.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Chip {
    /// A source on air with no signal.
    Lost,
    Rec,
    Auto,
    VirtualCamera,
    SecondScreen,
}

/// What the program picture's labels say and the row each is in (None: no
/// room for it), so they all stay on the picture: `lost` is each source on
/// air with no signal and what's being done about it, `rest` the others (REC
/// first, while recording), and `room` as in `chip_places`. When they don't
/// all fit, the warnings are said shorter, and AUTO stops saying who's
/// talking. REC always has a place, and a warning too on any picture that
/// has room for both: several sources lost at once, or one on a very small
/// picture, share one warning.
fn program_chips(lost: &[(&str, &str)], rest: Vec<(String, Chip)>, room: (f32, f32, f32), wide: impl Fn(&str) -> f32, cut: impl Fn(&str, f32) -> String) -> (f32, Vec<(String, Chip, Option<usize>)>) {
    let (first, second, name) = room;
    let recording = rest.first().is_some_and(|c| c.1 == Chip::Rec);
    let mut chips: Vec<(String, Chip)> = lost.iter().map(|(name, more)| (format!("⚠ {name}: no signal{more}"), Chip::Lost)).chain(rest).collect();
    // (AUTO grows as people talk: that mustn't move the others about, so
    // it's given its widest from the start.)
    let place = |chips: &[(String, Chip)], auto_grows: bool| {
        let widths: Vec<f32> = chips.iter().map(|(t, c)| if auto_grows && *c == Chip::Auto { wide(t).max(wide("AUTO (paused 10s)")) } else { wide(t) }).collect();
        chip_places(first, second, name, &widths)
    };
    let mut places = place(&chips, true);
    if places.1.contains(&None) {
        for (chip, (name, _)) in chips.iter_mut().zip(lost) {
            chip.0 = format!("⚠ {name}: no signal");
        }
        places = place(&chips, true);
    }
    if places.1.contains(&None) {
        // Even so: the source's name is cut, so REC fits beside it.
        for chip in chips.iter_mut().filter(|c| c.1 == Chip::Auto) {
            chip.0 = "AUTO".into();
        }
        let rec = if recording { wide(&chips[lost.len()].0) + 6.0 } else { 0.0 };
        let room = (second - rec - wide("⚠ : no signal") - 2.0).max(30.0);
        for (chip, (name, _)) in chips.iter_mut().zip(lost) {
            chip.0 = format!("⚠ {}: no signal", cut(name, room));
        }
        places = place(&chips, false);
    }
    // What has to show: every warning, and REC.
    let shown = |p: &(f32, Vec<Option<usize>>), n: usize| p.1[..n].iter().all(|r| r.is_some());
    if !shown(&places, lost.len() + recording as usize) {
        let mut rest = chips.split_off(lost.len());
        let several = (lost.len() > 1).then(|| format!("⚠ {} sources: no signal", lost.len()));
        let words = several.into_iter().chain(["⚠ no signal".to_string(), "⚠".to_string()]).filter(|_| !lost.is_empty());
        let mut fits = false;
        for text in words {
            chips = std::iter::once((text, Chip::Lost)).chain(rest.iter().cloned()).collect();
            places = place(&chips, false);
            fits = shown(&places, 1 + recording as usize);
            if fits {
                break;
            }
        }
        if !fits {
            // Smaller than even that: the time alone, and no warning (its
            // tile and the status light have it).
            if recording && wide(&rest[0].0) > second {
                rest[0].0 = rest[0].0.replace("REC ", "");
            }
            chips = rest;
            places = place(&chips, false);
        }
    }
    (places.0, chips.into_iter().zip(places.1).map(|((text, chip), row)| (text, chip, row)).collect())
}

/// Draws nothing: gives `look` a `Ui` with Cutaway's own fonts, to measure with.
#[cfg(test)]
fn with_fonts(look: impl FnMut(&mut egui::Ui)) {
    let ctx = egui::Context::default();
    fonts::install(&ctx);
    ctx.run_ui(Default::default(), look).textures_delta.clear();
}

/// While recording, REC and a warning always have a place on the program
/// picture, however many cameras drop out and however small it is.
#[cfg(test)]
#[test]
fn rec_and_a_warning_always_have_a_place() {
    with_fonts(|ui| {
        let font = FontId::proportional(TEXT_BODY);
        let wide = |t: &str| ui.painter().layout_no_wrap(t.to_string(), font.clone(), Color32::WHITE).size().x + 14.0;
        let cut = |t: &str, room: f32| crate::settings::shorten(ui, t, font.clone(), room);
        let long = ["CamStream 4K", "CamStream 4K 2", "CamStream 4K 3", "Panasonic G85 left (Alexandra & Sam)", "MacBook Pro FaceTime HD camera"];
        for names in [long, ["Sam", "Priya", "Cam 1", "Cam 2", "Wide"]] {
            // From Edit layout in the smallest window (216) up.
            for width in [216.0, 224.0, 268.0, 385.0, 487.0, 677.0, 1008.0] {
                for n in [0, 1, 2, 3, 5] {
                    for (name, all) in [("Host", false), ("Everyone", true), ("Interview with the whole panel on the couch", true)] {
                        let lost: Vec<(&str, &str)> = names[..n].iter().map(|n| (*n, ", reconnecting…")).collect();
                        let mut rest = vec![("● REC 01:12:41".to_string(), Chip::Rec)];
                        if all {
                            rest.extend([("AUTO · 2 talking".to_string(), Chip::Auto), ("VIRTUAL CAMERA".to_string(), Chip::VirtualCamera), ("SCREEN".to_string(), Chip::SecondScreen)]);
                        }
                        let name_w = ui.painter().layout_no_wrap(name.to_string(), FontId::proportional(TEXT_STATE), Color32::WHITE).size().x;
                        let (first, second) = (width - 18.0 - 108.0, width - 20.0);
                        let (_, chips) = program_chips(&lost, rest, (first, second, name_w), wide, cut);
                        let what = format!("{n} lost of {names:?}, {name}, {width} wide: {chips:?}");
                        assert!(chips.iter().any(|c| c.1 == Chip::Rec && c.0.contains("REC") && c.2.is_some()), "no REC: {what}");
                        assert_eq!(chips.iter().any(|c| c.1 == Chip::Lost && c.0.contains("no signal") && c.2.is_some()), n > 0, "the warning: {what}");
                        // None missing without the one that's there saying how many.
                        assert!(chips.iter().filter(|c| c.1 == Chip::Lost).all(|c| c.2.is_some()), "a warning left out: {what}");
                        let row = |r: usize| chips.iter().filter(|c| c.2 == Some(r)).map(|c| wide(&c.0) + 6.0).sum::<f32>();
                        assert!(row(0) <= first && row(1) - 6.0 <= second, "off the picture: {what}");
                    }
                }
            }
        }
        // Tiny (a big interface size in a small window): the time at least.
        let (_, chips) = program_chips(&[("Cam 1", "")], vec![("● REC 01:12:41".to_string(), Chip::Rec)], (-6.0, 100.0, 40.0), wide, cut);
        assert_eq!(chips, [("● 01:12:41".to_string(), Chip::Rec, Some(1))]);
    });
}

/// SCREEN and VIRTUAL CAMERA (which are clicked) keep their row as people
/// start and stop talking.
#[cfg(test)]
#[test]
fn a_label_keeps_its_row_as_people_talk() {
    with_fonts(|ui| {
        let font = FontId::proportional(TEXT_BODY);
        let wide = |t: &str| ui.painter().layout_no_wrap(t.to_string(), font.clone(), Color32::WHITE).size().x + 14.0;
        for width in (216..1100).step_by(7).map(|w| w as f32) {
            let rows = ["AUTO", "AUTO · 1 talking", "AUTO (paused 8s)"].map(|auto| {
                let rest = vec![("● REC 00:12:41".to_string(), Chip::Rec), (auto.to_string(), Chip::Auto), ("VIRTUAL CAMERA".to_string(), Chip::VirtualCamera), ("SCREEN".to_string(), Chip::SecondScreen)];
                let (_, chips) = program_chips(&[], rest, (width - 126.0, width - 20.0, 60.0), wide, |t, _| t.to_string());
                chips.into_iter().map(|c| c.2).collect::<Vec<_>>()
            });
            assert!(rows[0] == rows[1] && rows[1] == rows[2], "{width}: {rows:?}");
        }
    });
}

/// Where the program picture's chips go: how wide the scene's name may be,
/// and the row (0 or 1) of each chip of these widths, or None for one that
/// doesn't fit. `first` is the room after the PROGRAM badge and `second` a
/// whole row. One row when that leaves enough of the name to read; else a
/// second row of chips, with what doesn't fit there beside a shorter name.
fn chip_places(first: f32, second: f32, name: f32, chips: &[f32]) -> (f32, Vec<Option<usize>>) {
    // (6 between chips, and the name's plate is 10 wider than its text.)
    let all: f32 = chips.iter().map(|w| w + 6.0).sum();
    let left = first - all - if chips.is_empty() { 0.0 } else { 10.0 };
    if left >= name.min(120.0) {
        return (name.min(left), vec![Some(0); chips.len()]);
    }
    let (mut left, mut x) = (first, 0.0);
    let rows = chips
        .iter()
        .map(|w| {
            if x + w <= second {
                x += w + 6.0;
                return Some(1);
            }
            let after = left - w - if left == first { 16.0 } else { 6.0 };
            (after >= name.min(50.0)).then(|| {
                left = after;
                0
            })
        })
        .collect();
    (name.min(left).max(0.0), rows)
}

/// The labels on the program picture stay on it (forty letters of scene
/// name used to push REC off its edge).
#[cfg(test)]
#[test]
fn the_program_pictures_labels_stay_on_it() {
    // A big picture: one row, the name whole.
    assert_eq!(chip_places(700.0, 780.0, 60.0, &[110.0, 260.0]), (60.0, vec![Some(0), Some(0)]));
    // A long name gives way a little before a second row is needed.
    assert_eq!(chip_places(400.0, 480.0, 300.0, &[110.0]), (274.0, vec![Some(0)]));
    // The smallest window with Preview on: REC and a warning under the name.
    assert_eq!(chip_places(150.0, 250.0, 60.0, &[130.0, 110.0]), (60.0, vec![Some(1), Some(1)]));
    // One more goes beside the name, cut to make room; one too many is left out.
    assert_eq!(chip_places(150.0, 250.0, 300.0, &[130.0, 110.0, 50.0, 118.0]), (84.0, vec![Some(1), Some(1), Some(0), None]));
    // Whatever there is to show, no row is wider than its room.
    for name in [20.0, 90.0, 400.0] {
        for first in [120.0, 300.0, 700.0] {
            let chips = [180.0, 116.0, 130.0, 118.0, 60.0];
            let (w, rows) = chip_places(first, first + 80.0, name, &chips);
            let row = |n: usize| chips.iter().zip(&rows).filter(|(_, r)| **r == Some(n)).map(|(w, _)| w + 6.0).sum::<f32>();
            assert!(w <= name && w + if row(0) > 0.0 { 10.0 } else { 0.0 } + row(0) <= first && row(1) - 6.0 <= first + 80.0, "{name} {first}: {w} {rows:?}");
        }
    }
}

/// A name over a picture: white on see-through black in every look.
fn label_chip(painter: &egui::Painter, left_center: egui::Pos2, text: &str) -> Rect {
    let galley = painter.layout_no_wrap(text.to_string(), FontId::proportional(TEXT_STATE), Color32::WHITE);
    let r = Rect::from_min_size(left_center - vec2(0.0, galley.size().y / 2.0), galley.size());
    let bg = r.expand2(vec2(8.0, 4.0));
    painter.rect_filled(bg, CORNER_SMALL, Color32::from_black_alpha(170));
    painter.galley(r.min, galley, Color32::WHITE);
    bg
}

/// An input's strip in the audio strip at its usual width, the slimmest it
/// gets before the inputs scroll sideways instead (its ON button and fader
/// still easy to hit), a mix's strip, and the line between the two.
const STRIP: f32 = 68.0;
const STRIP_MIN: f32 = 48.0;
const MIX_STRIP: f32 = 70.0;
const STRIP_LINE: f32 = 9.0;

/// The open show's name on at most `most` rows, broken between words, with
/// the menu's ▾ after it: `fits` says if a row does. With `split`, a word
/// too long for a row goes over two. What doesn't fit then is cut with "…",
/// and true comes back with it.
fn name_rows(name: &str, most: usize, split: bool, fits: impl Fn(&str) -> bool) -> (Vec<String>, bool) {
    const MENU: &str = "\u{a0}▾";
    let mut words: Vec<String> = name.split_whitespace().map(str::to_string).collect();
    let mut rows = Vec::new();
    let mut from = 0;
    loop {
        let (mut row, mut to) = (String::new(), from);
        while to < words.len() {
            let next = if row.is_empty() { words[to].to_string() } else { format!("{row} {}", words[to]) };
            if !fits(&format!("{next}{}", if to + 1 == words.len() { MENU } else { "" })) {
                break;
            }
            (row, to) = (next, to + 1);
        }
        if to == words.len() {
            rows.push(format!("{row}{MENU}"));
            return (rows, false);
        }
        if split && to == from && rows.len() + 1 < most {
            let long: Vec<char> = words[from].chars().collect();
            let part = |keep: usize| format!("{}-", long[..keep].iter().collect::<String>());
            if let Some(keep) = (2..long.len().saturating_sub(1)).rev().find(|k| fits(&part(*k))) {
                rows.push(part(keep));
                words[from] = long[keep..].iter().collect();
                continue;
            }
        }
        if to == from || rows.len() + 1 >= most {
            let rest: Vec<char> = words[from..].join(" ").chars().collect();
            let cut = |keep: usize| format!("{}…{MENU}", rest[..keep].iter().collect::<String>().trim_end());
            let keep = (1..rest.len()).rev().find(|k| fits(&cut(*k))).unwrap_or(1);
            rows.push(cut(keep));
            return (rows, true);
        }
        rows.push(row);
        from = to;
    }
}

/// A show's name goes on more rows before any of it is cut.
#[cfg(test)]
#[test]
fn a_shows_name_takes_another_row_before_its_cut() {
    let rows = |name: &str, most: usize, room: usize| name_rows(name, most, false, |t| t.chars().count() <= room).0;
    assert_eq!(rows("Morning", 3, 11), ["Morning\u{a0}▾"]);
    assert_eq!(rows("The Morning Table", 3, 11), ["The Morning", "Table\u{a0}▾"]);
    assert_eq!(rows("The Morning Table", 3, 9), ["The", "Morning", "Table\u{a0}▾"], "the narrow rail");
    assert_eq!(rows("The Morning Table", 2, 9), ["The", "Mornin…\u{a0}▾"]);
    assert_eq!(rows("Gardens and Pots of the Whole Wide World", 3, 11), ["Gardens and", "Pots of the", "Whole Wi…\u{a0}▾"]);
    assert_eq!(rows("Internationalisation", 3, 11), ["Internat…\u{a0}▾"]);
    assert_eq!(rows("", 3, 11), ["\u{a0}▾"]);
    let split = |name: &str, room: usize| name_rows(name, 3, true, |t| t.chars().count() <= room);
    assert_eq!(split("Wednesday show", 7), (vec!["Wednes-".to_string(), "day".into(), "show\u{a0}▾".into()], false), "a word too long for the rail");
    assert!(name_rows("Wednesday show", 3, false, |t| t.chars().count() <= 7).1, "it's cut without");
}

/// How wide each of `n` input strips is, the gap between them, and how many
/// show at once, to fit in `room`: their usual size when that fits, slimmer
/// and closer when it doesn't, and never slimmer than `STRIP_MIN`. Then only
/// as many as fit show, each of them whole, and the rest scroll into view.
fn strip_fit(room: f32, n: usize, gap: f32) -> (f32, f32, usize) {
    let n = n.max(1);
    let width = |k: usize, gap: f32| (room - (k as f32 - 1.0) * gap) / k as f32;
    if width(n, gap) >= STRIP {
        return (STRIP, gap, n);
    }
    let tight = gap.min(4.0);
    let shown = (((room + tight) / (STRIP_MIN + tight) + 0.001) as usize).clamp(1, n);
    (width(shown, tight).floor().clamp(STRIP_MIN, STRIP), tight, shown)
}

/// Five mics and REC MIX fit the column at its usual width; six scroll. At
/// any width of the column, with one mix or two, no strip is cut.
#[cfg(test)]
#[test]
fn mic_strips_slim_to_fit() {
    // The column's usual 400 px, less its margins, the line and REC MIX.
    let room = COLUMN_WIDTH - 24.0 - (STRIP_LINE + MIX_STRIP + 8.0) - 8.0;
    assert_eq!(strip_fit(room, 3, 8.0), (STRIP, 8.0, 3));
    let (w, gap, shown) = strip_fit(room, 5, 8.0);
    assert!(shown == 5 && w < STRIP && 5.0 * w + 4.0 * gap <= room, "{w} {gap}");
    assert_eq!(strip_fit(room, 6, 8.0).2, 5);
    // (A column of 470 with STREAM beside REC MIX: the fifth's ON was cut.)
    assert_eq!(strip_fit(470.0 - 24.0 - (STRIP_LINE + 2.0 * (MIX_STRIP + 8.0)) - 8.0, 5, 8.0).2, 5);
    for column in 280..=900 {
        for mixes in [1.0, 2.0] {
            let room = column as f32 - 24.0 - (STRIP_LINE + mixes * (MIX_STRIP + 8.0)) - 8.0;
            for n in 1..=16 {
                let (w, gap, shown) = strip_fit(room, n, 8.0);
                assert!((STRIP_MIN..=STRIP).contains(&w) && (1..=n).contains(&shown), "{column} {n}: {w} {shown}");
                assert!(shown as f32 * (w + gap) - gap <= room, "cut: {column} wide, {n} inputs, {mixes} mixes: {shown} of {w}");
                // Another would fit: only if they're all there.
                assert!(shown == n || (shown + 1) as f32 * (STRIP_MIN + gap) - gap > room, "{column} {n}: room for more than {shown}");
            }
        }
    }
}

fn draw_meter(ui: &mut egui::Ui, size: egui::Vec2, peak: &[f32], rms: &[f32], hold: &[f32], offline: bool, muted: bool) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CORNER_SMALL, METER_BACK());
    let floor = -60.0f32;
    let to_y = |db: f32| {
        let t = ((db.max(floor) - floor) / -floor).clamp(0.0, 1.0);
        rect.bottom() - t * rect.height()
    };
    let ch = peak.len().max(2);
    let bar_w = (rect.width() - 6.0 - (ch as f32 - 1.0) * 2.0) / ch as f32;
    let dim = |c: Color32| if muted { c.gamma_multiply(0.35) } else { c };
    for c in 0..ch {
        let x = rect.left() + 3.0 + c as f32 * (bar_w + 2.0);
        let p = peak.get(c).copied().unwrap_or(-100.0);
        let r = rms.get(c).copied().unwrap_or(-100.0);
        let zones = [(-60.0, -18.0, GREEN_BRIGHT()), (-18.0, -6.0, AMBER_BRIGHT()), (-6.0, 0.0, METER_RED())];
        for (lo, hi, color) in zones {
            if r > lo {
                let top = to_y(r.min(hi));
                let bottom = to_y(lo);
                painter.rect_filled(Rect::from_min_max(pos2(x, top), pos2(x + bar_w, bottom)), 0.0, dim(color));
            }
        }
        if p > floor {
            let y = to_y(p);
            painter.line_segment([pos2(x, y), pos2(x + bar_w, y)], Stroke::new(2.0, dim(Color32::from_white_alpha(200))));
        }
        if let Some(&h) = hold.get(c) {
            if h > floor {
                let y = to_y(h);
                let color = if h > -1.0 { METER_RED() } else { Color32::from_white_alpha(120) };
                painter.line_segment([pos2(x, y), pos2(x + bar_w, y)], Stroke::new(1.0, color));
            }
        }
    }
    for db in [-6.0, -18.0, -40.0] {
        let y = to_y(db);
        painter.line_segment([pos2(rect.left(), y), pos2(rect.left() + 3.0, y)], Stroke::new(1.0, LINE()));
    }
    if offline {
        // (Smaller on a narrow strip's meter, so it's never cut.)
        let size = (rect.width() * 0.44).clamp(7.0, TEXT_BODY);
        painter.text(rect.center(), Align2::CENTER_CENTER, "OFF", FontId::proportional(size), AMBER_BRIGHT());
    }
}

/// Compressor gain reduction, growing down from the top.
fn draw_reduction(ui: &mut egui::Ui, size: egui::Vec2, db: f32) {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 1.0, METER_BACK());
    let h = (db / 20.0).clamp(0.0, 1.0) * rect.height();
    painter.rect_filled(Rect::from_min_size(rect.min, vec2(rect.width(), h)), 0.0, ACCENT());
    resp.on_hover_text(format!("Compressor: −{db:.1} dB"));
}

/// "Swap for ▾": the sources to show in frame `at` of `scene` instead of
/// the one there. One that's in another frame already trades places with
/// it. Returns the source picked.
fn swap_menu(ui: &mut egui::Ui, scene: &Scene, at: usize, names: &[String]) -> Option<usize> {
    let current = scene.layers.get(at)?.source;
    let mut picked = None;
    ui.menu_button("Swap for ▾", |ui| {
        swap_list(ui, scene, current, names, &mut picked);
    })
    .response
    .on_hover_text("Show another source in this frame, in the same place and size (one already in the scene trades places with it). Or right-click the frame.");
    picked
}

/// The sources in a Swap for list: `current` ticked, the ones in the scene
/// already marked as trading places.
fn swap_list(ui: &mut egui::Ui, scene: &Scene, current: usize, names: &[String], picked: &mut Option<usize>) {
    ui.set_min_width(220.0);
    for (s, n) in names.iter().enumerate() {
        let elsewhere = s != current && scene.layer_for(s).is_some();
        let label = if elsewhere { format!("{n}  ⇄") } else { n.clone() };
        let r = ui.add(egui::Button::selectable(s == current, label));
        let r = if elsewhere { r.on_hover_text(format!("{n} is in this scene already: the two trade places")) } else { r };
        if r.clicked() && s != current {
            *picked = Some(s);
            ui.close();
        }
    }
}

/// The room to the right of FRAME's buttons from which the boxes for a
/// frame's place and size go beside them (and what the mouse does still has
/// some); with less they're under ⋯.
const MEASURES_FROM: f32 = 380.0;

/// Where measure_boxes notes when one of them was last being typed in.
const MEASURE_TYPED: &str = "frame_measure_typed";

/// Whether one of a frame's place and size boxes was being typed in just
/// before this frame. (Esc has taken the keyboard from it by the time the
/// keys are looked at.)
fn typing_a_measure(ctx: &egui::Context) -> bool {
    let last: Option<u64> = ctx.data(|d| d.get_temp(egui::Id::unique(MEASURE_TYPED)));
    last.is_some_and(|p| p + 1 >= ctx.cumulative_pass_nr())
}

/// X, Y, W and H: a frame's place and size in pixels of the program, to type
/// (or drag across). A box takes what's typed on Enter or when you leave it,
/// so each is one step to undo: what that step is called, when one changed.
fn measure_boxes(ui: &mut egui::Ui, id: (&str, usize), l: &mut Layer, name: &str, canvas: (u32, u32)) -> Option<String> {
    let mut step = None;
    // Esc gives up what's typed (egui would take it a moment later).
    let (pass, esc) = (ui.ctx().cumulative_pass_nr(), egui::Id::unique("frame_measure_esc"));
    if ui.input(|i| i.key_pressed(Key::Escape)) && typing_a_measure(ui.ctx()) {
        ui.data_mut(|d| d.insert_temp(esc, pass));
    }
    let given_up = ui.data(|d| d.get_temp::<u64>(esc)).is_some_and(|p| pass <= p + 2);
    ui.push_id(id, |ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.spacing_mut().interact_size.x = 62.0;
        for m in frames::Measure::ALL {
            let was = m.of(l, canvas);
            let mut v = was;
            let r = ui.add(egui::DragValue::new(&mut v).prefix(format!("{} ", m.label())).update_while_editing(false)).on_hover_text(format!("{}, in pixels of the {} × {} program. Click to type it, or drag.", m.describe(), canvas.0, canvas.1));
            if r.has_focus() {
                ui.data_mut(|d| d.insert_temp(egui::Id::unique(MEASURE_TYPED), pass));
            }
            if v != was && !given_up {
                m.set(l, v, canvas);
                // (Dragged, it's one step for the lot; typed, one each.)
                step = Some(if r.dragged() { format!("Change {} of {name}", m.label()) } else { format!("Set {} of {name} to {}", m.label(), m.of(l, canvas)) });
            }
        }
    });
    step
}

/// "Use this framing in every scene", in a frame's menus: `others` is how
/// many other scenes show its source. True when pressed.
fn framing_button(ui: &mut egui::Ui, others: usize) -> bool {
    let pressed = ui
        .add_enabled(others > 0, egui::Button::new("Use this framing in every scene"))
        .on_hover_text(format!("Fit or fill, zoom and move this source's picture the same way in the {others} other scene{} showing it. The frames there stay the size they are, where they are.", if others == 1 { "" } else { "s" }))
        .on_disabled_hover_text("No other scene shows this source")
        .clicked();
    if pressed {
        ui.close();
    }
    pressed
}

/// What's being dragged (or what letting go does), beside the pointer.
fn drag_chip(ui: &egui::Ui, id: &str, name: &str) {
    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    if let Some(p) = ui.ctx().pointer_interact_pos() {
        let layer = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, ui.scope_id().with(id)));
        let galley = layer.layout_no_wrap(name.to_string(), FontId::proportional(TEXT_BODY), Color32::WHITE);
        let r = Rect::from_min_size(p + vec2(10.0, -30.0), galley.size() + vec2(16.0, 10.0));
        layer.rect_filled(r, CORNER, ACCENT_SOLID());
        layer.galley(r.min + vec2(8.0, 5.0), galley, Color32::WHITE);
    }
}

/// The full-screen icon of video players: four corners pointing out (go
/// full screen) or in (leave it).
/// Where the second-screen window opens.
struct OutputPlacement {
    /// The display (by index) to fill, when it opens full screen.
    monitor: Option<usize>,
    fullscreen: bool,
    /// Its top-left corner when it opens in a window.
    position: Option<egui::Pos2>,
}

/// The output goes on the chosen screen, or another one than Cutaway's.
/// It only opens full screen where that doesn't cover Cutaway's own window:
/// with one screen it opens in a window (F still fills the screen, and Esc
/// gets back out).
fn output_placement(ctx: &egui::Context, d: &crate::config::DisplayConfig) -> OutputPlacement {
    use crate::platform::displays;
    let list = displays::list();
    let (outer, native) = ctx.input(|i| (i.viewport().outer_rect, i.viewport().native_pixels_per_point.unwrap_or(1.0)));
    let zoom = ctx.zoom_factor();
    let ours = outer.and_then(|r| displays::containing(&list, displays::window_units([r.center().x * zoom, r.center().y * zoom], native)));
    let target = displays::pick_output(&list, &d.screen, ours);
    let fullscreen = d.fullscreen && displays::output_can_fill(&list, target, ours);
    let position = target.map(|t| {
        let scale = if cfg!(windows) { native } else { 1.0 } * zoom;
        let c = list[t].center();
        pos2(c[0] / scale - 480.0, c[1] / scale - 270.0)
    });
    OutputPlacement { monitor: target, fullscreen, position }
}

fn full_screen_icon(p: &egui::Painter, r: Rect, enter: bool, color: Color32) {
    let s = Stroke::new(2.5, color);
    let arm = r.width() * 0.36;
    for (right, bottom) in [(false, false), (true, false), (false, true), (true, true)] {
        let corner = pos2(if right { r.right() } else { r.left() }, if bottom { r.bottom() } else { r.top() });
        // Towards the middle from this corner.
        let (dx, dy) = (if right { -1.0 } else { 1.0 }, if bottom { -1.0 } else { 1.0 });
        let elbow = if enter { corner } else { corner + vec2(dx * arm, dy * arm) };
        let (ax, ay) = if enter { (dx * arm, dy * arm) } else { (-dx * arm, -dy * arm) };
        p.line_segment([elbow, elbow + vec2(ax, 0.0)], s);
        p.line_segment([elbow, elbow + vec2(0.0, ay)], s);
    }
}

/// A scene button being dragged in the bank (its place).
struct BankDrag(usize);

/// A source being dragged from the multiview onto a frame in Edit layout
/// (its place in the list of sources).
struct SourceDrag(usize);

/// Where a scene dragged from `from` and dropped before place `to` (0..=n)
/// ends up in a list of `n`: None if it doesn't move.
fn moved_to(from: usize, to: usize, n: usize) -> Option<usize> {
    if from >= n {
        return None;
    }
    let to = if to > from { to - 1 } else { to }.min(n - 1);
    (to != from).then_some(to)
}

/// The edit bar's groups: as tall as a button, the zoom's box (with the gap
/// after it), what a group's outline and margins add, and the least the
/// scene's name gets.
const TOOL_HEIGHT: f32 = 26.0;
const ZOOM_BOX: f32 = 54.0;
const TOOL_GROUP_SIDES: f32 = 8.0;
const NAME_LEAST: f32 = 92.0;

/// A group of tools on the edit bar ("PICTURE", "SCENE"), on one line.
fn tool_group(ui: &mut egui::Ui, title: Option<&str>, add: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new().stroke(Stroke::new(1.0, LINE())).corner_radius(CORNER).inner_margin(egui::Margin::symmetric(6, 3)).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.set_min_height(TOOL_HEIGHT);
            if let Some(title) = title {
                ui.label(RichText::new(title).color(TEXT_DIM()).size(TEXT_SMALL).strong());
            }
            add(ui);
        });
    });
}

fn unique_name(scenes: &[Scene], base: &str) -> String {
    if !scenes.iter().any(|s| s.name == base) {
        return base.to_string();
    }
    (2..).map(|i| format!("{base} {i}")).find(|n| !scenes.iter().any(|s| &s.name == n)).unwrap()
}

/// The name of a source put on air full screen by itself (no scene in the
/// bank shows it that way): the source's, unless a scene is called that
/// (a "Screen" scene with a camera in the corner). Everything finds scenes
/// by name (the bank's lights, Undo, Edit layout, the phone), so the shot
/// can't share one with a scene it isn't.
fn shot_name(scenes: &[Scene], source: &str) -> String {
    if !scenes.iter().any(|s| s.name == source) {
        return source.to_string();
    }
    unique_name(scenes, &format!("{source} (full screen)"))
}

/// With Preview off, what goes on air after an Undo or Redo: the bank's
/// copy of the scene on air (`live`); if the step took that scene out of
/// the bank (`before`: the bank's names before it), the scene that was on
/// air when the step was taken. A shot that was never in the bank (a
/// source put on air by itself) stays on air as it is: None.
fn on_air_after_restore<'a>(scenes: &'a [Scene], before: &[String], live: &str, then_live: &str) -> Option<&'a Scene> {
    scenes.iter().find(|x| x.name == live).or_else(|| if before.iter().any(|n| n == live) { scenes.iter().find(|x| x.name == then_live) } else { None })
}

/// Where a layer's picture goes on a scene thumbnail (x, y, w, h in canvas
/// pixels) and the part of the source texture shown there: the frame's
/// placement (fit, fill, zoom) of the picture after the source's own crop.
fn thumb_view(crop: [f32; 4], cropped_aspect: f32, layer: &Layer, canvas: (u32, u32)) -> (Rect, (f32, f32, f32, f32)) {
    let (rect, part) = crate::scene::place(layer, canvas, cropped_aspect);
    let u = |f: f32| crop[0] + f * (crop[2] - crop[0]);
    let v = |f: f32| crop[1] + f * (crop[3] - crop[1]);
    (Rect::from_min_max(pos2(u(part[0]), v(part[1])), pos2(u(part[2]), v(part[3]))), rect)
}

/// Where to cut when sources on air have just dropped: the first one's
/// chosen scene, unless it's on already or needs a source with no signal too.
fn cut_after_drop(dropped: &[String], sources: &[crate::config::SourceConfig], scenes: &[Scene], offline: &[bool], live: &str) -> Option<Scene> {
    // A close-up is part of its camera: without a setting of its own, it
    // follows the camera's.
    let setting = |s: &crate::config::SourceConfig| -> Option<String> {
        let own = s.on_drop_scene.trim();
        if !own.is_empty() {
            return Some(own.to_string());
        }
        let from = s.cut_from()?;
        sources.iter().find(|w| w.name.trim().eq_ignore_ascii_case(from)).map(|w| w.on_drop_scene.trim().to_string()).filter(|t| !t.is_empty())
    };
    let target = dropped.iter().filter_map(|n| sources.iter().find(|s| &s.name == n)).find_map(setting)?;
    let scene = scenes.iter().find(|s| s.name == target)?;
    let blind = scene.sources().iter().any(|i| offline.get(*i).copied().unwrap_or(false));
    (scene.name != live && !blind).then(|| scene.clone())
}

/// Where to save a problem report, asked on the desk (see `settings::picks`).
const DESK_REPORT: &str = "desk-problem-report";

/// How long after a tile is picked its Put on air starts taking clicks
/// (a double-click's second click lands well inside this).
const PUT_ON_AIR_AFTER: Duration = Duration::from_millis(300);

fn put_on_air_ready(picked_for: Duration) -> bool {
    picked_for >= PUT_ON_AIR_AFTER
}

/// Whether something that happened in the second screen's window goes on
/// to the desk's shortcuts: every key but the window's own (F and
/// double-click for full screen, Esc out of it, Cmd/Ctrl+W to close), and
/// the window losing the keyboard (keys held there are let go).
fn output_passes_on(e: &egui::Event) -> bool {
    match e {
        egui::Event::Key { key, modifiers, .. } => !matches!(key, Key::F | Key::Escape) && !(*key == Key::W && modifiers.command),
        egui::Event::WindowFocused(false) => true,
        _ => false,
    }
}

/// What goes to preview after a Take: the scene that was on air, as the
/// bank has it now. (Taking an edit made in preview leaves the copy from
/// before the edit on air until the Take; Edit layout then edits what's in
/// preview and writes it over the bank's scene, so the old copy there would
/// undo the changes just taken.) A shot that isn't in the bank goes back
/// as it was.
fn back_to_preview(scenes: &[Scene], old: Scene) -> Scene {
    scenes.iter().find(|s| s.name == old.name).cloned().unwrap_or(old)
}

/// Whether opening Edit layout turns Preview on: only mid-show (recording
/// or live) with Preview off, where it would otherwise edit the scene on air.
fn edit_turns_preview_on(recording_or_live: bool, preview_on: bool) -> bool {
    recording_or_live && !preview_on
}

/// Esc closes a box like its Close or Cancel. (Not a click outside it: a
/// stray one mustn't call off the check before going live.)
fn esc_closes<T>(r: &egui::ModalResponse<T>) -> bool {
    r.is_top_modal && !r.any_popup_open && r.response.ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape))
}

/// Whether the Preview turned on just for an edit goes back now: Edit
/// layout has closed, or the Show area has been left .
/// How long a change waits before it's written (more made meanwhile go
/// with it).
const AUTOSAVE_AFTER: Duration = Duration::from_secs(3);

/// Whether the autosave writes now: something changed at the desk or in the
/// scenes, `waited` ago. Scene edits count while Edit layout is still open
/// (they used to wait for Done, so a crash mid-edit lost them).
fn autosave_due(cfg_dirty: bool, scenes_dirty: bool, waited: Duration) -> bool {
    (cfg_dirty || scenes_dirty) && waited >= AUTOSAVE_AFTER
}

/// Whether `now` is another scene than the one being edited until now
/// (`edited`, which becomes it).
fn another_scene(edited: &mut Option<String>, now: &str) -> bool {
    if edited.as_deref() == Some(now) {
        return false;
    }
    edited.replace(now.to_string()).is_some()
}

/// The scene being edited keeps its picked frame when it's renamed.
fn follow_rename(edited: &mut Option<String>, renamed: &[(String, String)]) {
    if let Some((_, to)) = renamed.iter().find(|(from, _)| Some(from) == edited.as_ref()) {
        *edited = Some(to.clone());
    }
}

fn temp_preview_ends(temporary: bool, edit_mode: bool, away_from_show: bool) -> bool {
    temporary && (!edit_mode || away_from_show)
}

/// The time of day for the header: "15:05", or "3:05 PM".
fn clock_text(t: chrono::NaiveTime, twelve: bool) -> String {
    t.format(crate::engine::timers::time_format(twelve, false)).to_string()
}

/// A time later on, in the show's clock format, saying so when it's after
/// midnight: "21:30", "00:30 tomorrow" (numbers audit #11).
pub(crate) fn at_time(at: chrono::DateTime<chrono::Local>, twelve: bool) -> String {
    let t = at.format(crate::engine::timers::time_format(twelve, false)).to_string();
    let days = (at.date_naive() - chrono::Local::now().date_naive()).num_days();
    match days {
        0 => t,
        1 => format!("{t} tomorrow"),
        _ => format!("{t} {}", at.format("%a %-d %b")),
    }
}

fn fmt_clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

/// Whether the computer itself is set to dark (None when it doesn't say).
fn system_dark(ctx: &egui::Context) -> Option<bool> {
    ctx.system_theme().map(|t| t == egui::Theme::Dark)
}

/// Dresses the window in the chosen look (`theme::palette`). Called at the
/// start and again whenever the look changes.
fn style(ctx: &egui::Context) {
    let pal = theme::palette();
    let base = if pal.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
    let mut style = egui::Style { visuals: base, ..(*ctx.global_style()).clone() };
    let v = &mut style.visuals;
    v.panel_fill = PANEL();
    v.window_fill = PANEL();
    v.extreme_bg_color = BG();
    // Boxes you type in get their own fill (extreme_bg_color is the page's
    // own colour, so they vanished on it), and readable placeholders.
    v.text_edit_bg_color = Some(FIELD());
    v.weak_text_color = Some(PLACEHOLDER());
    v.widgets.inactive.weak_bg_fill = RAISED();
    // (Tick boxes and sliders; a button's fill is the weak one.)
    v.widgets.inactive.bg_fill = CONTROL();
    v.widgets.inactive.fg_stroke.color = BUTTON_TEXT();
    v.widgets.noninteractive.fg_stroke.color = TEXT();
    v.widgets.noninteractive.bg_stroke.color = LINE();
    v.hyperlink_color = ACCENT();
    v.warn_fg_color = AMBER();
    v.error_fg_color = ERROR();
    v.widgets.hovered.weak_bg_fill = HOVER();
    v.widgets.hovered.bg_fill = CONTROL().lerp_to_gamma(TEXT_STRONG(), 0.15);
    v.selection.bg_fill = SELECTION();
    v.window_stroke = Stroke::new(1.0, LINE());
    if !pal.dark {
        // egui's light widgets are greys made for a white page: on
        // Cutaway's pale grey they take its own text, lines and fills.
        // White buttons get an outline, as nothing else sets them off.
        let strong = TEXT_STRONG();
        v.widgets.noninteractive.bg_fill = PANEL();
        v.widgets.noninteractive.weak_bg_fill = PANEL();
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, LINE());
        v.widgets.hovered.fg_stroke.color = strong;
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, TEXT_DIM());
        v.widgets.active.fg_stroke.color = strong;
        v.widgets.active.weak_bg_fill = NEUTRAL_HOVER();
        v.widgets.active.bg_fill = NEUTRAL_HOVER();
        v.widgets.active.bg_stroke = Stroke::new(1.0, strong);
        v.widgets.open.fg_stroke.color = strong;
        v.widgets.open.weak_bg_fill = RAISED();
        v.widgets.open.bg_fill = RAISED();
        v.widgets.open.bg_stroke = Stroke::new(1.0, TEXT_DIM());
        // The chosen tab or row: white on the blue.
        v.selection.stroke.color = Color32::WHITE;
        v.faint_bg_color = Color32::from_black_alpha(8);
        v.code_bg_color = RAISED();
    }
    style.spacing.item_spacing = vec2(8.0, 6.0);
    style.spacing.button_padding = vec2(10.0, 5.0);
    // (Settings' own lists go by the window's height: settings/mod.rs, page_style.)
    style.spacing.combo_height = 320.0;
    // A slider's track is thinner than its knob is round: they're the same
    // grey, so it's the shape that shows where the knob is.
    style.spacing.slider_rail_height = 4.0;
    // Cutaway wears the look that's chosen whatever the computer's own
    // appearance (Match my computer picks between two of them): left to
    // egui, windows and pop-ups would turn white under light text.
    ctx.set_style_of(egui::Theme::Dark, style.clone());
    ctx.set_style_of(egui::Theme::Light, style);
    ctx.set_theme(if pal.dark { egui::ThemePreference::Dark } else { egui::ThemePreference::Light });
}

#[cfg(test)]
mod small_tests {
    /// Every scene in view on a laptop screen (forensics bank #1): the
    /// widths are what's left beside the transitions at 1280 and 1024.
    #[test]
    fn every_scene_fits_the_bank() {
        use super::{bank_layout, BANK_FIT};
        let (gap, gap_y, h) = (8.0, 4.0, 92.0);
        for (n, width) in [(7, 900.0), (9, 900.0), (7, 640.0), (9, 640.0), (BANK_FIT, 640.0)] {
            let l = bank_layout(n, width, h, gap, gap_y, false);
            let per_row = n.div_ceil(l.rows);
            assert!(per_row as f32 * (l.button.x + gap) - gap <= width + 0.5, "{n} scenes in {width}: {l:?}");
            assert!(l.rows as f32 * (l.button.y + gap_y) - gap_y <= h + 0.5, "{n} scenes in {width}: {l:?}");
        }
        // Pictures while there's room; a long bank scrolls rather than shrink to nothing.
        assert!(bank_layout(7, 900.0, h, gap, gap_y, false).thumbs);
        assert!(!bank_layout(7, 640.0, h, gap, gap_y, false).thumbs);
        assert!(bank_layout(20, 640.0, h, gap, gap_y, false).button.x >= 120.0);
    }

    #[test]
    fn quit_says_what_stops() {
        assert_eq!(super::quit_text(true, false, None).0, "Quit while recording?");
        assert_eq!(super::quit_text(false, true, None).0, "Quit while live?");
        assert!(super::quit_text(true, true, None).1.contains("broadcast ends"));
        let busy = super::quit_text(false, false, Some("uploading 2 files".into()));
        assert_eq!(busy.0, "Quit before Cutaway has finished?");
        assert!(busy.1.contains("still uploading 2 files"));
        assert!(busy.1.contains("podcast copy stops"), "says what happens to it: {}", busy.1);
    }

    #[test]
    fn first_window_fits_the_screen() {
        use eframe::egui::vec2;
        // A 13" MacBook Air: 1470 × 956 points.
        let s = super::first_window_size(vec2(1480.0, 920.0), vec2(1470.0, 956.0));
        assert!(s.x <= 1430.0 && s.y <= 816.0 && s.x >= 1000.0 && s.y >= 640.0, "{s:?}");
        // A big screen: the usual size.
        assert_eq!(super::first_window_size(vec2(1480.0, 920.0), vec2(2560.0, 1440.0)), vec2(1480.0, 920.0));
        // Never below the smallest.
        assert_eq!(super::first_window_size(vec2(1480.0, 920.0), vec2(800.0, 600.0)), vec2(1000.0, 640.0));
    }

    #[test]
    fn precheck_verdict_reads_worst_level() {
        use crate::engine::precheck::{CheckItem, Level};
        let it = |level| CheckItem { level, what: "x".into(), detail: String::new() };
        assert_eq!(super::precheck_verdict(&[it(Level::Ok)], true, true).0, "Ready to record");
        assert_eq!(super::precheck_verdict(&[it(Level::Ok), it(Level::Warn)], true, true).0, "1 warning: you can still start");
        assert_eq!(super::precheck_verdict(&[it(Level::Warn), it(Level::Warn), it(Level::Ok)], true, true).0, "2 warnings: you can still start");
        assert_eq!(super::precheck_verdict(&[it(Level::Warn), it(Level::Fail)], true, true).0, "Fix before going live");
        // Something not checked yet doesn't hold a show up, nor pass for an OK.
        assert_eq!(super::precheck_verdict(&[it(Level::Note)], true, true).0, "Ready to record");
        assert_eq!(super::precheck_verdict(&[it(Level::Note), it(Level::Warn)], true, true).0, "1 warning: you can still start");
        // Run by hand there's no Start button, so it doesn't say you can.
        assert_eq!(super::precheck_verdict(&[it(Level::Ok), it(Level::Warn)], true, false).0, "1 warning: worth a look");
    }

    /// What people read says what happened in their words, not the code's
    /// (audit L18): no "engine" or "compositor" in a message, and an
    /// encoder that fails is told as what it was making.
    #[test]
    fn messages_dont_use_names_from_inside_the_code() {
        let files = [
            ("ui.rs", include_str!("ui.rs")),
            ("ui/shell.rs", include_str!("ui/shell.rs")),
            ("ui/production.rs", include_str!("ui/production.rs")),
            ("settings/mod.rs", include_str!("settings/mod.rs")),
            ("settings/help.rs", include_str!("settings/help.rs")),
            ("engine/mod.rs", include_str!("engine/mod.rs")),
            ("engine/health.rs", include_str!("engine/health.rs")),
            ("engine/precheck.rs", include_str!("engine/precheck.rs")),
            ("engine/parts.rs", include_str!("engine/parts.rs")),
            ("engine/recorder.rs", include_str!("engine/recorder.rs")),
            ("engine/streamer.rs", include_str!("engine/streamer.rs")),
            ("engine/take.rs", include_str!("engine/take.rs")),
        ];
        let mut found = Vec::new();
        for (file, text) in files {
            let text = text.split("#[cfg(test)]\nmod ").next().unwrap();
            for (n, line) in text.lines().enumerate().filter(|(_, l)| !l.trim_start().starts_with("//")) {
                // (The odd pieces are inside quotes; a single word there is a name, not a message.)
                for said in line.split('"').skip(1).step_by(2).filter(|s| s.trim().contains(' ')) {
                    let low = said.to_lowercase().replace("{compositor_name}", ""); // (the graphics card's name)
                    if ["engine", "composit", "encoder can't", "encoder crashed", "encoder stopped", "encoder keeps", "its encoder"].iter().any(|w| low.contains(w)) {
                        found.push(format!("{file}:{}: {said}", n + 1));
                    }
                }
            }
        }
        assert!(found.is_empty(), "say it in plain words: {found:#?}");
    }

    /// The check only says it's contacting stream servers when it is
    /// (audit B23: trying the encoders counted as one).
    #[test]
    fn the_check_says_what_its_waiting_for() {
        use crate::engine::precheck::{CheckItem, Level};
        let it = |what: &str| CheckItem { level: Level::Ok, what: what.into(), detail: String::new() };
        assert_eq!(super::still_checking(&[it("Disk")], 1), [("Encoders", "trying them…".to_string())]);
        assert_eq!(super::still_checking(&[it("Disk")], 3), [("Encoders", "trying them…".to_string()), ("Stream servers", "contacting 2…".to_string())]);
        assert_eq!(super::still_checking(&[it("Encoders"), it("Stream: YouTube")], 1), [("Stream servers", "contacting 1…".to_string())]);
        assert_eq!(super::still_checking(&[it("Stream: YouTube")], 1), [("Encoders", "trying them…".to_string())]);
        assert!(super::still_checking(&[it("Encoders")], 0).is_empty());
    }

    #[test]
    fn dropped_scenes_land_where_the_bar_was() {
        use super::moved_to;
        // Four scenes: the first dropped before the third ends up second.
        assert_eq!(moved_to(0, 2, 4), Some(1));
        assert_eq!(moved_to(0, 4, 4), Some(3), "after the last");
        assert_eq!(moved_to(3, 0, 4), Some(0));
        assert_eq!(moved_to(1, 1, 4), None, "before itself");
        assert_eq!(moved_to(1, 2, 4), None, "after itself");
        assert_eq!(moved_to(5, 0, 4), None);
    }

    #[test]
    fn app_icon_loads() {
        let icon = super::app_icon();
        assert!(icon.width >= 256 && icon.width == icon.height, "{}x{}", icon.width, icon.height);
    }
}

/// "10 minutes", "1 minute", "90 seconds".
fn minutes(m: f32) -> String {
    if m < 1.0 {
        format!("{:.0} seconds", m * 60.0)
    } else if (m - 1.0).abs() < 0.01 {
        "minute".into()
    } else if m.fract().abs() < 0.01 {
        format!("{m:.0} minutes")
    } else {
        format!("{m:.1} minutes")
    }
}

/// What the pre-show check is still waiting for, of the `waiting` answers
/// to come: (what, how it's going).
fn still_checking(items: &[CheckItem], waiting: usize) -> Vec<(&'static str, String)> {
    // (The encoders are one of the answers, until they have their line.)
    let encoders = waiting > 0 && !items.iter().any(|i| i.what == precheck::ENCODERS);
    let servers = waiting - encoders as usize;
    let mut v = Vec::new();
    if encoders {
        v.push((precheck::ENCODERS, "trying them…".to_string()));
    }
    if servers > 0 {
        v.push(("Stream servers", format!("contacting {servers}…")));
    }
    v
}

/// The one-line verdict under the pre-show check's heading, from its worst result so far.
/// `starts`: it opened on the way to recording or going live, so it has a Start button.
fn precheck_verdict(items: &[CheckItem], done: bool, starts: bool) -> (String, Color32) {
    let worst = precheck::worst(items);
    let warnings = items.iter().filter(|i| i.level == Level::Warn).count();
    match worst {
        Level::Fail => ("Fix before going live".into(), ERROR()),
        Level::Warn => (format!("{warnings} {}: {}", if warnings == 1 { "warning" } else { "warnings" }, if starts { "you can still start" } else { "worth a look" }), AMBER()),
        _ if done => ("Ready to record".into(), GREEN()),
        _ => ("Checking…".into(), TEXT_DIM()),
    }
}

#[cfg(test)]
mod desk_tests {
    use super::{clock_text, edit_turns_preview_on, put_on_air_ready};
    use std::time::Duration;
    use chrono::NaiveTime;

    #[test]
    fn cuts_away_from_a_dropped_source_once_and_safely() {
        use super::{cut_after_drop, Scene};
        use crate::config::SourceConfig;
        let names: Vec<String> = ["Cam 1", "Cam 2", "Cam 3"].iter().map(|s| s.to_string()).collect();
        let scenes: Vec<Scene> = crate::scene::presets(&names);
        let wide = scenes[0].name.clone();
        let mut sources: Vec<SourceConfig> = names.iter().map(|n| SourceConfig { name: n.clone(), ..Default::default() }).collect();
        let none = [false, true, false];
        // Not set: stays.
        assert!(cut_after_drop(&["Cam 2".into()], &sources, &scenes, &none, &scenes[1].name).is_none());
        sources[1].on_drop_scene = wide.clone();
        assert_eq!(cut_after_drop(&["Cam 2".into()], &sources, &scenes, &none, &scenes[1].name).map(|s| s.name), Some(wide.clone()));
        // Already on: nothing to do.
        assert!(cut_after_drop(&["Cam 2".into()], &sources, &scenes, &none, &wide).is_none());
        // The chosen scene has no signal either.
        assert!(cut_after_drop(&["Cam 2".into()], &sources, &scenes, &[true, true, false], &scenes[1].name).is_none());
        // A scene that's gone.
        sources[1].on_drop_scene = "Nowhere".into();
        assert!(cut_after_drop(&["Cam 2".into()], &sources, &scenes, &none, &scenes[1].name).is_none());
        // A close-up of Cam 2 on air when Cam 2 is unplugged: Cam 2's setting
        // covers it (unless it has its own).
        sources[1].on_drop_scene = wide.clone();
        sources.push(SourceConfig { name: "Cam 2 left".into(), device: "vptz:Cam 2".into(), ..Default::default() });
        sources.push(SourceConfig { name: "Cam 2 follow".into(), device: "frame:cam 2".into(), ..Default::default() });
        let off = [false, true, false, true, true];
        for close_up in ["Cam 2 left", "Cam 2 follow"] {
            assert_eq!(cut_after_drop(&[close_up.into()], &sources, &scenes, &off, &scenes[1].name).map(|s| s.name), Some(wide.clone()), "{close_up}");
        }
        sources[3].on_drop_scene = scenes[2].name.clone();
        assert_eq!(cut_after_drop(&["Cam 2 left".into()], &sources, &scenes, &off, &scenes[1].name).map(|s| s.name), Some(scenes[2].name.clone()));
        sources[1].on_drop_scene.clear();
        assert!(cut_after_drop(&["Cam 2 follow".into()], &sources, &scenes, &off, &scenes[1].name).is_none());
    }

    #[test]
    fn scene_thumbnails_crop_and_fill_as_on_air() {
        use super::{thumb_view, Layer};
        // Full frame, no crop: the whole texture over the whole canvas.
        let full = Layer::at(0, 0.0, 0.0, 1.0, 1.0);
        let (uv, r) = thumb_view([0.0, 0.0, 1.0, 1.0], 16.0 / 9.0, &full, (1920, 1080));
        assert_eq!((uv.min.x, uv.min.y, uv.max.x, uv.max.y), (0.0, 0.0, 1.0, 1.0));
        assert_eq!(r, (0.0, 0.0, 1920.0, 1080.0));
        // Cropped to its left half (taller than square), filling a square frame: all of that half's width, its middle rows.
        let mut sq = Layer::at(0, 0.0, 0.0, 0.5, 1.0);
        sq.w = 1080.0 / 1920.0;
        sq.fill = true;
        let (uv, r) = thumb_view([0.0, 0.0, 0.5, 1.0], 8.0 / 9.0, &sq, (1920, 1080));
        assert!((r.2 - 1080.0).abs() < 0.5 && (r.3 - 1080.0).abs() < 0.5);
        assert_eq!((uv.min.x, uv.max.x), (0.0, 0.5));
        assert!((uv.min.y - 1.0 / 18.0).abs() < 1e-4 && (uv.max.y - 17.0 / 18.0).abs() < 1e-4, "{uv:?}");
    }

    #[test]
    fn put_on_air_waits_out_a_double_click() {
        assert!(!put_on_air_ready(Duration::from_millis(0)));
        assert!(!put_on_air_ready(Duration::from_millis(250)));
        assert!(put_on_air_ready(Duration::from_millis(300)));
        assert!(put_on_air_ready(Duration::from_secs(5)));
    }

    /// Scene edits save as you go: with Edit layout still open they're
    /// written a few seconds after they're made, the same as a fader moved
    /// on the desk (no Save button, nothing held back until Done).
    #[test]
    fn scene_edits_save_as_you_go() {
        use super::{autosave_due, AUTOSAVE_AFTER};
        let soon = AUTOSAVE_AFTER - Duration::from_millis(1);
        assert!(!autosave_due(false, false, AUTOSAVE_AFTER * 10), "nothing changed");
        assert!(!autosave_due(false, true, soon), "more edits may follow: one write for the lot");
        assert!(autosave_due(false, true, AUTOSAVE_AFTER), "a scene edit alone is written, whether or not Edit layout is open");
        assert!(autosave_due(true, false, AUTOSAVE_AFTER));
        assert!(autosave_due(true, true, AUTOSAVE_AFTER));
        // (The Save scenes button it replaced is gone from the route map too.)
        assert!(crate::ui::routes::route("edit.save_scenes").is_none());
    }

    #[test]
    fn temporary_preview_goes_back_when_the_edit_ends_or_show_is_left() {
        use super::temp_preview_ends;
        assert!(!temp_preview_ends(true, true, false), "still editing");
        assert!(temp_preview_ends(true, false, false), "Edit layout closed");
        assert!(temp_preview_ends(true, true, true), "went to another area");
        assert!(!temp_preview_ends(false, false, true), "the user's own Preview is left alone");
    }

    #[test]
    fn take_puts_the_bank_copy_back_in_preview() {
        use super::{back_to_preview, Layer, Scene};
        // Wide edited in preview: the bank has the edit, the program the copy from before it.
        let wide = |x: f32| Scene { name: "Wide".into(), layers: vec![Layer::at(0, x, 0.0, 0.5, 0.5)], ..Default::default() };
        let bank = vec![wide(0.25), Scene { name: "Host".into(), ..Default::default() }];
        let back = back_to_preview(&bank, wide(0.0));
        assert_eq!(back, bank[0], "the edits just taken, not the copy from before them");
        // A shot that isn't in the bank comes back as it was.
        let alone = Scene { name: "Laptop".into(), layers: vec![Layer::at(2, 0.0, 0.0, 1.0, 1.0)], ..Default::default() };
        assert_eq!(back_to_preview(&bank, alone.clone()), alone);
    }

    #[test]
    fn the_second_screen_passes_the_desks_keys_on() {
        use super::output_passes_on;
        use eframe::egui::{Event, Key, Modifiers};
        let key = |key, modifiers| Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers };
        let cmd = Modifiers { command: true, ..Default::default() };
        for k in [Key::Num2, Key::Space, Key::Enter, Key::T, Key::Backspace, Key::ArrowLeft, Key::W] {
            assert!(output_passes_on(&key(k, Modifiers::default())), "{k:?} is the desk's");
        }
        assert!(output_passes_on(&key(Key::Z, cmd)), "undo");
        assert!(output_passes_on(&Event::Key { key: Key::B, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::default() }), "letting go of talkback");
        assert!(output_passes_on(&Event::WindowFocused(false)), "held keys are let go");
        // Its own: full screen, out of it, close.
        assert!(!output_passes_on(&key(Key::F, Modifiers::default())));
        assert!(!output_passes_on(&key(Key::Escape, Modifiers::default())));
        assert!(!output_passes_on(&key(Key::W, cmd)));
        assert!(!output_passes_on(&Event::WindowFocused(true)));
        assert!(!output_passes_on(&Event::Text("2".into())));
    }

    #[test]
    fn a_source_on_air_by_itself_never_takes_a_scenes_name() {
        use super::{on_air_after_restore, shot_name, Layer, Scene};
        let named = |n: &str| Scene { name: n.into(), ..Default::default() };
        // "Screen" with a camera in the corner.
        let mut bank = vec![named("Wide"), Scene { name: "Screen".into(), layers: vec![Layer::at(2, 0.0, 0.0, 1.0, 1.0), Layer::at(0, 0.7, 0.7, 0.3, 0.3)], ..Default::default() }];
        assert_eq!(shot_name(&bank, "Laptop"), "Laptop", "a name no scene has stays");
        assert_eq!(shot_name(&bank, "Screen"), "Screen (full screen)");
        bank.push(named("Screen (full screen)"));
        assert_eq!(shot_name(&bank, "Screen"), "Screen (full screen) 2");

        // Undo with Preview off: the bank's copy of what's on air.
        let names: Vec<String> = bank.iter().map(|s| s.name.clone()).collect();
        assert_eq!(on_air_after_restore(&bank, &names, "Wide", "Screen").map(|s| s.name.as_str()), Some("Wide"));
        // A scene the step took away (a duplicate shown on air): back to what was on air then.
        let with_copy: Vec<String> = names.iter().cloned().chain(["Wide 2".to_string()]).collect();
        assert_eq!(on_air_after_restore(&bank, &with_copy, "Wide 2", "Wide").map(|s| s.name.as_str()), Some("Wide"));
        // A source on air by itself is left on air.
        assert!(on_air_after_restore(&bank, &names, "Screen (full screen) 2", "Wide").is_none());
    }

    #[test]
    fn another_scene_to_edit_has_no_frame_picked() {
        use super::{another_scene, follow_rename};
        let mut edited = None;
        assert!(!another_scene(&mut edited, "Wide"), "the first one: what's picked stays");
        assert!(!another_scene(&mut edited, "Wide"));
        assert!(another_scene(&mut edited, "Desk"));
        assert!(!another_scene(&mut edited, "Desk"));
        // Renamed, it's still the same scene.
        follow_rename(&mut edited, &[("Wide".into(), "Room".into()), ("Desk".into(), "Table".into())]);
        assert!(!another_scene(&mut edited, "Table"));
        assert!(another_scene(&mut edited, "Room"));
    }

    #[test]
    fn a_controllers_record_makes_way_for_its_own_check() {
        use super::{check_afresh, Then};
        assert_eq!(check_afresh(None, Then::Record), Ok(true));
        assert_eq!(check_afresh(Some(None), Then::Record), Ok(true), "a check with nothing to start is replaced");
        assert_eq!(check_afresh(Some(Some(Then::Record)), Then::Record), Ok(false), "already on its way");
        assert!(check_afresh(Some(Some(Then::Live)), Then::Record).unwrap_err().contains("going live"));
        assert!(check_afresh(Some(Some(Then::Record)), Then::Live).unwrap_err().contains("recording"));
    }

    #[test]
    fn switching_shows_says_what_it_leaves_out() {
        use super::switch_keeps;
        assert_eq!(switch_keeps(None, None), "The current show keeps its changes.");
        let waiting = switch_keeps(None, Some("adds Cam 5"));
        assert!(waiting.contains("(adds Cam 5): switching leaves them out") && !waiting.contains("keeps its changes"), "{waiting}");
        let both = switch_keeps(Some("My setup"), Some("adds Cam 5"));
        assert!(both.contains("saves it as \"My setup\"") && both.contains("leaves them out"), "{both}");
    }

    #[test]
    fn a_message_meant_to_stay_outlasts_passing_ones() {
        use super::Toast;
        let toast = |text: &str, error, kept| Toast { text: text.into(), until: None, error, kept, offer: None };
        assert!(toast("The remote now needs a PIN: 1234", false, true).stays_for("Undone: Move Cam 1"));
        assert!(toast("Cam 1 dropped", true, false).stays_for("Undone: Move Cam 1"));
        assert!(!toast("Maya joined", false, false).stays_for("Undone: Move Cam 1"));
        assert!(!toast("Cam 1 dropped", true, false).stays_for("Cam 1 dropped"), "never the same words twice");
    }

    /// A strip's ON button in a headless window, pressed for this long:
    /// everything it did.
    fn press_on_button(secs: f64, on: bool, busy: bool, talk: bool) -> Vec<super::OnPress> {
        use eframe::egui::{self, pos2, vec2, Event, PointerButton, RawInput, Rect};
        let ctx = egui::Context::default();
        let (at, frames) = (pos2(20.0, 20.0), (secs * 60.0) as usize);
        let mut did = Vec::new();
        for i in 0..frames + 5 {
            let mut input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 100.0))), time: Some(i as f64 / 60.0), predicted_dt: 1.0 / 60.0, ..Default::default() };
            let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Default::default() };
            input.events.push(if i == 2 { button(true) } else if i == frames + 2 { button(false) } else { Event::PointerMoved(at) });
            let mut out = ctx.run_ui(input, |ui| {
                let b = egui::Button::new("ON").min_size(vec2(56.0, 24.0));
                ui.put(Rect::from_min_size(pos2(5.0, 8.0), vec2(60.0, 26.0)), |ui: &mut egui::Ui| {
                    did.push(super::on_button(ui, b, on, busy, talk.then_some("TB")));
                    ui.label("")
                });
            });
            out.textures_delta.clear();
        }
        did.retain(|d| *d != super::OnPress::Nothing);
        did
    }

    /// While recording or live, a slip on ON turns no mic off, the talkback
    /// mic included: it takes a one-second hold. Off to on, and everything
    /// between shows, is a click.
    #[test]
    fn the_talkback_mic_takes_a_hold_to_turn_off_too() {
        use super::OnPress::{LetGo, Turn};
        for talk in [false, true] {
            assert_eq!(press_on_button(0.1, true, true, talk), [LetGo], "a click on air, talkback: {talk}");
            assert_eq!(press_on_button(1.3, true, true, talk), [Turn(false)], "a hold on air, talkback: {talk}");
            assert_eq!(press_on_button(0.1, false, true, talk), [Turn(true)]);
            assert_eq!(press_on_button(0.1, true, false, talk), [Turn(false)]);
        }
    }

    /// Only a mic that's in the show, on, and not answered about is asked
    /// about being in one ear; sound that's stereo by nature never is. The
    /// question says what putting it in the middle leaves out.
    #[test]
    fn only_a_mic_in_the_show_is_asked_about_one_ear() {
        use super::{one_side_matters as asks, one_side_question};
        use crate::config::AudioConfig;
        let mic = AudioConfig { device: "Scarlett 2i2".into(), ..Default::default() };
        assert!(asks(&mic, true, false));
        assert!(!asks(&mic, false, false), "it's OFF");
        assert!(!asks(&mic, true, true), "the talkback mic is in neither mix");
        assert!(!asks(&AudioConfig { to_recording: false, to_stream: false, ..mic.clone() }, true, false));
        assert!(asks(&AudioConfig { to_recording: false, ..mic.clone() }, true, false));
        assert!(!asks(&AudioConfig { one_side_ok: true, ..mic.clone() }, true, false), "answered");
        for device in ["pads", "app:Spotify", "source:Guest 1", " source:Clip"] {
            assert!(!asks(&AudioConfig { device: device.into(), ..mic.clone() }, true, false), "{device}");
        }
        let q = one_side_question("Host mic", false);
        assert!(q.contains("in the right ear only") && q.contains("The left side, silent so far, is then left out"), "{q}");
    }

    #[test]
    fn edit_layout_mid_show_edits_in_preview() {
        assert!(edit_turns_preview_on(true, false));
        assert!(!edit_turns_preview_on(true, true));
        assert!(!edit_turns_preview_on(false, false), "between shows it edits the scene on air, as before");
    }

    #[test]
    fn header_clock_in_12_and_24_hours() {
        let t = |h, m| NaiveTime::from_hms_opt(h, m, 0).unwrap();
        assert_eq!(clock_text(t(15, 5), false), "15:05");
        assert_eq!(clock_text(t(15, 5), true), "3:05 PM");
        assert_eq!(clock_text(t(0, 30), true), "12:30 AM");
        assert_eq!(clock_text(t(9, 0), false), "09:00");
    }
}
