//! Who gets the keys while something else is open, tried through the whole
//! app, drawn frame by frame without cameras: a panel left open, a menu left
//! open at the desk while the second screen has the keyboard, Undo straight
//! after typing, and held keys nobody sees let go.

use super::*;
use crate::settings::Section;
use egui::{Event, Modifiers, RawInput};

struct Desk {
    app: App,
    ctx: egui::Context,
    frame: eframe::Frame,
    /// A menu held open at the desk.
    menu: bool,
    width: f32,
}

impl Desk {
    fn new() -> Desk {
        showtests::NO_CAMERAS.set(true);
        Self::open()
    }

    /// With its camera (a small test picture) running. None where nothing
    /// can start (no graphics at all).
    fn with_a_camera() -> Option<Desk> {
        showtests::NO_CAMERAS.set(false);
        let mut d = Self::open();
        let t0 = Instant::now();
        while d.app.engine.is_none() && d.app.engine_error.is_none() {
            assert!(t0.elapsed() < Duration::from_secs(90), "the camera never opened");
            d.keys(&[]);
            std::thread::sleep(Duration::from_millis(10));
        }
        if let Some(e) = &d.app.engine_error {
            eprintln!("skipping: the engine can't start here ({e})");
            return None;
        }
        Some(d)
    }

    fn open() -> Desk {
        let mut cfg = Config::default();
        cfg.sources = vec![crate::config::SourceConfig { name: "Cam".into(), device: "test:smpte".into(), width: 320, height: 180, fps: 15, ..Default::default() }];
        (cfg.program.width, cfg.program.height, cfg.program.fps) = (320, 180, 15);
        cfg.scenes = vec![Scene { name: "Wide".into(), ..Default::default() }];
        cfg.rundown.segments = vec![crate::config::Segment { name: "Welcome".into(), uid: crate::config::next_uid(), ..Default::default() }];
        cfg.keys.custom = vec![crate::config::CustomKey { key: "G".into(), command: "ptz:Cam:left".into(), ..Default::default() }];
        cfg.ui.check_updates = false;
        let ctx = egui::Context::default();
        let app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), cfg, None, None);
        let mut d = Desk { app, ctx, frame: eframe::Frame::_new_kittest(), menu: false, width: 1480.0 };
        d.keys(&[]);
        d
    }

    /// One frame with these events, and whether the desk's window was told
    /// to take the keyboard.
    fn events(&mut self, events: Vec<Event>) -> bool {
        let input = RawInput { events, screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(self.width, 920.0))), ..Default::default() };
        let (app, frame, menu) = (&mut self.app, &mut self.frame, self.menu);
        let out = self.ctx.clone().run_ui(input, |ui| {
            if menu {
                egui::Popup::open_id(ui.ctx(), egui::Id::unique("a menu"));
            }
            eframe::App::logic(app, ui.ctx(), frame);
            eframe::App::ui(app, ui, frame);
        });
        out.viewport_output[&egui::ViewportId::ROOT].commands.contains(&egui::ViewportCommand::Focus)
    }

    /// The keys pressed, then let go a frame later. (Pressed again without
    /// that, egui takes it for the same press held down.)
    fn keys(&mut self, keys: &[Key]) -> bool {
        let told = self.events(keys.iter().map(|k| key(*k, true)).collect());
        self.events(keys.iter().map(|k| key(*k, false)).collect()) || told
    }

    /// The same typed on the second screen.
    fn on_output(&mut self, k: Key, modifiers: Modifiers) -> bool {
        self.app.output_keys.push(Event::Key { key: k, physical_key: Some(k), pressed: true, repeat: false, modifiers });
        self.keys(&[])
    }

    /// Whether T (Cut or the last transition) works, pressed as `press` does.
    fn t_works(&mut self, press: impl Fn(&mut Desk)) -> bool {
        let was = self.app.cfg.transition.mode;
        press(self);
        self.app.cfg.transition.mode != was
    }
}

fn key(key: Key, pressed: bool) -> Event {
    Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: Modifiers::NONE }
}

/// The status light's panel and the marker list, and the narrow bar's ⋯ the
/// list is in, are left open while working: the show's keys carry on. Esc
/// closes one, and only that.
#[test]
fn show_keys_work_with_the_status_panel_or_the_marker_list_open() {
    let _turn = crate::engine::guests::test_turn();
    let _gpu = crate::engine::compositor::test_gpu_turn();
    // (The marker list is only in the bar with the cameras running.)
    let Some(mut d) = Desk::with_a_camera() else { return };
    for (what, width) in [("status", 1480.0), ("markers", 1480.0), ("narrow", 540.0)] {
        for page in [false, true] {
            d.width = width;
            if what == "narrow" {
                // (With Go live there too, there's no room for the two.)
                d.app.cfg.streaming.destinations = vec![crate::config::StreamDestination { enabled: true, ..Default::default() }];
            }
            d.app.go(if page { "sound/inputs/inputs" } else { "show/switch/column" });
            d.keys(&[]);
            match what {
                "status" => d.app.shell.open_status = Some(shell::StatusTab::Now),
                _ => d.app.test_marker_list = true,
            }
            d.keys(&[]);
            d.keys(&[]);
            assert!(egui::Popup::is_any_open(&d.ctx), "{what}, page {page}: open");
            assert!(d.t_works(|d| _ = d.keys(&[Key::T])), "{what}, page {page}");
            assert!(egui::Popup::is_any_open(&d.ctx), "{what}, page {page}: still open");
            d.keys(&[Key::Escape]);
            d.keys(&[]);
            assert!(!egui::Popup::is_any_open(&d.ctx), "{what}, page {page}: Esc closes it");
            assert_eq!(d.app.on_show(), !page, "{what}: and does nothing else");
            if page {
                d.keys(&[Key::Escape]);
                assert!(d.app.on_show(), "{what}: Esc with nothing open goes to Show");
            }
        }
    }
    // A real menu still has the keys.
    d.menu = true;
    d.keys(&[]);
    assert!(!d.t_works(|d| _ = d.keys(&[Key::T])));
    d.app.engine.take().unwrap().shutdown();
}

/// Keys typed on the second screen are the show's whatever's open at the
/// desk, and don't disturb what is.
#[test]
fn keys_on_the_second_screen_are_the_shows_whatever_the_desk_has_open() {
    let _turn = crate::engine::guests::test_turn();
    let mut d = Desk::new();
    let on_output = |d: &mut Desk| assert!(!d.on_output(Key::T, Modifiers::NONE), "the second screen keeps the keyboard");
    d.menu = true;
    d.keys(&[]);
    assert!(d.t_works(on_output), "a menu");
    d.menu = false;
    d.app.title_edit = Some((0, "Name".into(), String::new()));
    d.keys(&[]);
    assert!(d.t_works(on_output), "a box");
    d.app.title_edit = None;
    d.keys(&[]);
    // The desk's own key in the same frame is still for what's open there.
    d.menu = true;
    d.keys(&[]);
    assert!(d.t_works(|d| {
        d.app.output_keys.push(key(Key::T, true));
        d.keys(&[Key::T]);
    }), "once, not twice");
    d.menu = false;
    d.keys(&[]);
    // What a key there opens at the desk gets what's typed next.
    assert!(d.on_output(Key::K, Modifiers::COMMAND) && d.app.search_open());
    d.app.toggle_search();
    // A question that's up already isn't answered, or covered, by another.
    d.app.confirm = Some(Confirm::EndStream);
    assert!(d.on_output(Key::K, Modifiers::COMMAND) && !d.app.search_open());
    assert!(d.app.confirm == Some(Confirm::EndStream));
}

/// ⌘Z or ↶ Undo with something just typed on a page takes that back, not the
/// step before it, and Redo brings it back.
#[test]
fn undo_takes_back_what_was_just_typed() {
    let _turn = crate::engine::guests::test_turn();
    for from_the_bar in [false, true] {
        let mut d = Desk::new();
        let ctx = d.ctx.clone();
        let name = |d: &Desk| d.app.cfg.rundown.segments[0].name.clone();
        // An earlier step: a scene's name.
        d.app.remember(undo::Kind::Scenes, "Rename scene Wide");
        d.app.scenes[0].name = "Close".into();
        d.app.open_page(Section::Rundown, None);
        d.keys(&[]);
        d.app.settings.as_mut().unwrap().type_in(|c| c.rundown.segments[0].name = "Wrong".into());
        if from_the_bar {
            d.app.settings_action(SettingsAction::Undo, &ctx);
        } else {
            d.app.undo(&ctx);
        }
        for _ in 0..3 {
            d.keys(&[]);
        }
        assert_eq!((name(&d).as_str(), d.app.scenes[0].name.as_str()), ("Welcome", "Close"));
        // A fader moved since isn't touched by Redo.
        d.app.cfg.transition.duration_ms = 1234;
        d.app.redo(&ctx);
        d.keys(&[]);
        assert_eq!((name(&d).as_str(), d.app.scenes[0].name.as_str()), ("Wrong", "Close"));
        assert_eq!(d.app.cfg.transition.duration_ms, 1234);
        d.app.undo(&ctx);
        d.app.undo(&ctx);
        assert_eq!((name(&d).as_str(), d.app.scenes[0].name.as_str()), ("Welcome", "Wide"));
    }
}

/// A camera move, talkback or a pad is let go when nobody would see the key
/// come up: every window hidden, or it came up in the frame it went down.
#[test]
fn a_held_key_never_stays_held_out_of_sight() {
    let _turn = crate::engine::guests::test_turn();
    let mut d = Desk::new();
    // Held, and seen: it stays held.
    d.events(vec![key(Key::G, true)]);
    d.keys(&[]);
    assert_eq!(d.app.held_keys.len(), 1);
    let hidden = |d: &mut Desk, output: Option<bool>| {
        let mut input = RawInput::default();
        input.viewports.entry(egui::ViewportId::ROOT).or_default().minimized = Some(true);
        if let Some(o) = output {
            let v = input.viewports.entry(egui::ViewportId::from_hash_of("output")).or_default();
            (v.minimized, v.occluded) = (Some(o), Some(o));
        }
        let (app, frame) = (&mut d.app, &mut d.frame);
        let _ = d.ctx.clone().run_logic(&input, |ctx| eframe::App::logic(app, ctx, frame));
        d.app.held_keys.len()
    };
    // With the second screen in sight, the keys are still seen.
    assert_eq!(hidden(&mut d, Some(false)), 1);
    assert_eq!(hidden(&mut d, Some(true)), 0);
    d.events(vec![key(Key::G, false)]);
    d.events(vec![key(Key::G, true)]);
    assert_eq!(d.app.held_keys.len(), 1);
    assert_eq!(hidden(&mut d, None), 0);
    d.events(vec![key(Key::G, false)]);
    // Down and up in one frame, or gone to another app in it.
    d.events(vec![key(Key::G, true), key(Key::G, false)]);
    assert_eq!(d.app.held_keys.len(), 0);
    d.events(vec![key(Key::G, true), Event::WindowFocused(false)]);
    assert_eq!(d.app.held_keys.len(), 0);
    // Let go and pressed again in one: held.
    d.events(vec![key(Key::G, false)]);
    d.events(vec![key(Key::G, true)]);
    d.events(vec![key(Key::G, false), key(Key::G, true)]);
    assert_eq!(d.app.held_keys.len(), 1);
    d.events(vec![Event::WindowFocused(false)]);
    assert_eq!(d.app.held_keys.len(), 0);
}

/// Held with the mouse on Show, and ⌘2 pressed: the button's gone, so it's
/// let go.
#[test]
fn a_button_held_when_the_page_changes_is_let_go() {
    let _turn = crate::engine::guests::test_turn();
    let mut d = Desk::new();
    d.app.go("sound/inputs/inputs");
    (d.app.talk_held, d.app.ptz_drive, d.app.ptz_zoom, d.app.pad_held) = (true, Some([1.0, 0.0]), Some(1.0), Some(0));
    d.keys(&[]);
    assert!(!d.app.talk_held && d.app.ptz_drive.is_none() && d.app.ptz_zoom.is_none() && d.app.pad_held.is_none());
}

/// "press a key…" left waiting on Shortcuts doesn't keep the show's keys off
/// on another page.
#[test]
fn leaving_shortcuts_stops_waiting_for_a_key() {
    let _turn = crate::engine::guests::test_turn();
    let mut d = Desk::new();
    d.app.open_page(Section::Shortcuts, None);
    d.keys(&[]);
    d.app.settings.as_mut().unwrap().wait_for_a_key();
    d.keys(&[]);
    assert!(!d.t_works(|d| _ = d.keys(&[Key::F13])), "taken as the shortcut");
    d.app.settings.as_mut().unwrap().wait_for_a_key();
    d.app.go("sound/inputs/inputs");
    d.keys(&[]);
    assert!(d.t_works(|d| _ = d.keys(&[Key::T])));
}

/// Esc with a list or a menu open on a page closes that, and stays there.
#[test]
fn esc_in_an_open_list_stays_on_the_page() {
    let _turn = crate::engine::guests::test_turn();
    let mut d = Desk::new();
    d.app.go("sound/inputs/inputs");
    d.menu = true;
    d.keys(&[]);
    d.keys(&[Key::Escape]);
    d.menu = false;
    d.keys(&[]);
    assert!(!d.app.on_show());
    d.keys(&[Key::Escape]);
    d.keys(&[]);
    assert!(d.app.on_show());
}
