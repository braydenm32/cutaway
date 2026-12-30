//! Who gets a key pressed at the desk: the show, a box that's being typed
//! in, or the button that Tab went to. And which second presses are a
//! nervous finger's. Tested here; ui.rs reads the keys.

use crate::control::shortcuts::{Binding, Builtin, KeyCombo};
use eframe::egui::{self, Key};
use std::time::{Duration, Instant};

/// Where the keyboard is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Focus {
    /// Nowhere: every key is the show's.
    Desk,
    /// On a button, a slider or another control (Tab goes from one to the next).
    Control,
    /// In a box that takes text or a number.
    Typing,
    /// In an open menu or dropdown, or a dialog: the arrows, Enter, Space, Esc
    /// and letters are for that, never for the show.
    Menu,
}

const PANEL: &str = "desk_panel_open";

/// A panel to look at (the status light's, the marker list), not a menu:
/// the show's keys carry on while it's open.
pub(super) fn is_a_panel(ctx: &egui::Context, popup: egui::Id) {
    if egui::Popup::is_id_open(ctx, popup) {
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique(PANEL), popup));
    }
}

/// Where the keyboard is now. `seen`: what had it when this was last asked.
/// (A number's box can't be told from a button in the first moment after a
/// click or Tab opens it, so that moment counts as typing.)
pub(super) fn focus(ctx: &egui::Context, seen: &mut Option<egui::Id>) -> Focus {
    let now = ctx.memory(|m| m.focused());
    let was = std::mem::replace(seen, now);
    // (Only one of them can be open at a time: with the panel open, no menu is.)
    let panel = ctx.data(|d| d.get_temp::<egui::Id>(egui::Id::unique(PANEL))).is_some_and(|id| egui::Popup::is_id_open(ctx, id));
    if (egui::Popup::is_any_open(ctx) && !panel) || ctx.memory(|m| m.top_modal_layer()).is_some() {
        return Focus::Menu;
    }
    match now {
        None => Focus::Desk,
        Some(_) if ctx.text_edit_focused() || now != was => Focus::Typing,
        Some(_) => Focus::Control,
    }
}

/// Who a key is for, with the keyboard on a control.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Whose {
    Show,
    Control,
    /// It does nothing.
    Nobodys,
}

/// Who a key is for, with the keyboard on a control.
///
/// On Show (`on_show`, Edit layout too) nearly all are the show's: a Tab
/// pressed by mistake mustn't turn the number keys off, or Space into "press
/// Record". The arrows move a slider, and Enter presses the control while
/// Preview is off (it cuts nothing then). With Preview on, Shift+Enter does
/// nothing: it's too near Enter to press something else.
///
/// On a page of settings they're the control's: going from box to box with
/// Tab, digits typed a box too far mustn't switch the show. Only what gets
/// about the app still works: ⌘K, ⌘Z, ⌘1 and the like, and Esc.
///
/// `binding`: what the key does for the show, and whether that was set for
/// just this key (not for it without Shift).
pub(super) fn whose(combo: KeyCombo, (binding, own): (Option<&Binding>, bool), on_show: bool, preview: bool) -> Whose {
    let the_controls = |yes| if yes { Whose::Control } else { Whose::Show };
    if !on_show {
        return the_controls(!match binding {
            None => combo.command || combo.key == Key::Escape,
            Some(Binding::Builtin(Builtin::Settings | Builtin::Search | Builtin::Undo | Builtin::Redo)) => combo.command,
            Some(_) => false,
        });
    }
    match combo.key {
        Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight | Key::Space => the_controls(binding.is_none()),
        Key::Enter if combo.shift && !combo.command && !combo.alt && !own => if preview { Whose::Nobodys } else { Whose::Control },
        Key::Enter => the_controls(!preview && matches!(binding, None | Some(Binding::Builtin(Builtin::Take | Builtin::CutPreview)))),
        _ => Whose::Show,
    }
}

/// Backspace or Delete going down, whatever's held with it: in Edit layout
/// it's never the show's (a Mac's delete key is Backspace).
pub(super) fn is_a_delete_key(e: &egui::Event) -> bool {
    matches!(e, egui::Event::Key { key: Key::Backspace | Key::Delete, pressed: true, .. })
}

/// Whether it takes the picked frame out of the scene: pressed by itself, or
/// with Shift (held for ten-pixel moves, or to keep a frame's shape).
pub(super) fn removes_a_frame(e: &egui::Event) -> bool {
    is_a_delete_key(e) && matches!(e, egui::Event::Key { repeat: false, modifiers, .. } if modifiers.is_none() || modifiers.shift_only())
}

/// A second press this soon after the last is the same one again: a
/// double-click, or a finger that wasn't sure.
const TWICE_WITHIN: Duration = Duration::from_millis(333);

/// Takes by mouse and keys at the desk: the second press of a double one is
/// dropped, or it would put the old scene straight back. (Commands from the
/// phone, a Stream Deck, OSC, MIDI and macros don't come through here: two
/// of those are meant.)
#[derive(Default)]
pub(super) struct DoublePress {
    last: Option<(String, Instant)>,
}

impl DoublePress {
    /// Whether this press of `what` counts.
    pub fn counts(&mut self, what: &str, now: Instant) -> bool {
        let again = self.last.as_ref().is_some_and(|(w, at)| w == what && now.saturating_duration_since(*at) < TWICE_WITHIN);
        // (From the latest press: a third one in the same flurry is dropped too.)
        self.last = Some((what.to_string(), now));
        !again
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Event, Modifiers, RawInput};

    fn press(key: Key, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers }
    }

    /// One frame of a page with a button, a number and a text box, given
    /// `events`: where the keyboard was, and whether the button was pressed.
    fn frame(ctx: &egui::Context, seen: &mut Option<egui::Id>, events: Vec<Event>) -> (Focus, bool) {
        let mut at = Focus::Desk;
        let mut pressed = false;
        let _ = ctx.run_ui(RawInput { events, ..Default::default() }, |ui| {
            at = focus(ui.ctx(), seen);
            pressed = ui.button("Record").clicked();
            ui.add(egui::DragValue::new(&mut 3.0));
            ui.text_edit_singleline(&mut String::new());
        });
        (at, pressed)
    }

    /// Tab onto a button isn't typing (audit H8); a number's box and a text
    /// box are, from the first key.
    #[test]
    fn only_a_box_counts_as_typing() {
        let ctx = egui::Context::default();
        let mut seen = None;
        let tab = || vec![press(Key::Tab, Modifiers::NONE)];
        assert_eq!(frame(&ctx, &mut seen, vec![]).0, Focus::Desk);
        frame(&ctx, &mut seen, tab());
        frame(&ctx, &mut seen, vec![]);
        assert_eq!(frame(&ctx, &mut seen, vec![]).0, Focus::Control, "on the button");
        frame(&ctx, &mut seen, tab());
        assert_eq!(frame(&ctx, &mut seen, vec![]).0, Focus::Typing, "the number, as it opens");
        assert_eq!(frame(&ctx, &mut seen, vec![]).0, Focus::Typing, "the number");
        frame(&ctx, &mut seen, tab());
        assert_eq!(frame(&ctx, &mut seen, vec![]).0, Focus::Typing, "the text, as it opens");
        assert_eq!(frame(&ctx, &mut seen, vec![]).0, Focus::Typing, "the text");
        frame(&ctx, &mut seen, vec![press(Key::Escape, Modifiers::NONE)]);
        assert_eq!(frame(&ctx, &mut seen, vec![]).0, Focus::Desk);
    }

    /// A key taken for the show before the page is drawn doesn't press the
    /// button Tab is on as well.
    #[test]
    fn a_key_taken_for_the_show_doesnt_press_the_button() {
        let ctx = egui::Context::default();
        let mut seen = None;
        frame(&ctx, &mut seen, vec![]);
        frame(&ctx, &mut seen, vec![press(Key::Tab, Modifiers::NONE)]);
        frame(&ctx, &mut seen, vec![]);
        assert!(frame(&ctx, &mut seen, vec![press(Key::Space, Modifiers::NONE)]).1, "left alone, Space presses it");
        let mut pressed = true;
        let _ = ctx.run_ui(RawInput { events: vec![press(Key::Space, Modifiers::NONE)], ..Default::default() }, |ui| {
            ui.ctx().input_mut(|i| i.events.retain(|e| !matches!(e, Event::Key { key: Key::Space, .. })));
            pressed = ui.button("Record").clicked();
        });
        assert!(!pressed);
    }

    #[test]
    fn show_keys_work_with_the_keyboard_on_a_button() {
        let plain = KeyCombo::plain;
        let shift_enter = KeyCombo { shift: true, ..plain(Key::Enter) };
        let take = Binding::Builtin(Builtin::Take);
        let cut = Binding::Builtin(Builtin::CutPreview);
        let mine = Binding::Command("graphic:1".into());
        for preview in [true, false] {
            // On Show and on every page.
            for k in [Key::Num2, Key::M, Key::F1, Key::Backspace] {
                assert_eq!(whose(plain(k), (None, false), true, preview), Whose::Show, "{k:?}");
            }
            for on_show in [true, false] {
                assert_eq!(whose(plain(Key::ArrowLeft), (None, false), on_show, preview), Whose::Control, "a slider's");
            }
            // On Show, Space never presses the button it's on.
            assert_eq!(whose(plain(Key::Space), (Some(&take), true), true, preview), Whose::Show);
            assert_eq!(whose(shift_enter, (Some(&mine), true), true, preview), Whose::Show, "given a job of your own");
            assert_eq!(whose(plain(Key::Enter), (Some(&mine), true), true, preview), Whose::Show, "given a job of your own");
        }
        // Enter cuts with Preview on; with it off it has nothing to cut.
        // Shift+Enter never presses the button when Enter would have cut.
        assert_eq!(whose(plain(Key::Enter), (Some(&cut), true), true, true), Whose::Show);
        assert_eq!(whose(shift_enter, (Some(&cut), false), true, true), Whose::Nobodys);
        for enter in [(plain(Key::Enter), (Some(&cut), true)), (shift_enter, (Some(&cut), false))] {
            assert_eq!(whose(enter.0, enter.1, true, false), Whose::Control);
        }
    }

    /// On a settings page, digits and letters typed with the keyboard on a
    /// button or a tick box (Tab, one box too far) don't switch the show, and
    /// nor does a key given to a scene or a macro. Getting about still works.
    #[test]
    fn on_a_settings_page_the_show_keys_wait_while_tab_is_on_a_control() {
        let (plain, command) = (KeyCombo::plain, |k| KeyCombo { command: true, ..KeyCombo::plain(k) });
        let b = Binding::Builtin;
        let mine = Binding::Command("scene:2".into());
        for preview in [true, false] {
            for k in [Key::Num3, Key::Num0, Key::F1] {
                assert_eq!(whose(plain(k), (None, false), false, preview), Whose::Control, "{k:?}");
            }
            for (k, does) in [(Key::M, Builtin::Marker), (Key::A, Builtin::Auto), (Key::C, Builtin::Captions), (Key::T, Builtin::Transition), (Key::N, Builtin::NextSegment), (Key::Backspace, Builtin::Back), (Key::Space, Builtin::Take), (Key::Enter, Builtin::CutPreview), (Key::R, Builtin::Record)] {
                assert_eq!(whose(plain(k), (Some(&b(does)), true), false, preview), Whose::Control, "{k:?}");
            }
            for combo in [plain(Key::G), command(Key::G)] {
                assert_eq!(whose(combo, (Some(&mine), true), false, preview), Whose::Control);
            }
            for (k, does) in [(Key::K, Builtin::Search), (Key::Z, Builtin::Undo), (Key::Comma, Builtin::Settings)] {
                assert_eq!(whose(command(k), (Some(&b(does)), true), false, preview), Whose::Show, "{k:?}");
            }
            assert_eq!(whose(command(Key::Num2), (None, false), false, preview), Whose::Show, "to an area");
            assert_eq!(whose(plain(Key::Escape), (None, false), false, preview), Whose::Show);
        }
    }

    /// While a menu, a dropdown, a right-click menu or a dialog is up every
    /// key is for it (review keys 2): the arrows and Enter choose in it, and
    /// nothing goes on air. Closed, they're the show's again.
    #[test]
    fn keys_in_an_open_menu_are_the_menus() {
        #[derive(Clone, Copy, PartialEq, Debug)]
        enum Kind {
            Menu,
            Dropdown,
            RightClick,
            Dialog,
        }
        for kind in [Kind::Menu, Kind::Dropdown, Kind::RightClick, Kind::Dialog] {
            let ctx = egui::Context::default();
            let (mut seen, mut at, mut chosen, mut asked) = (None, Focus::Desk, false, false);
            let mut button = egui::Rect::NOTHING;
            let mut frame = |events: Vec<Event>, chosen: &mut bool| {
                let input = RawInput { events, screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 400.0))), ..Default::default() };
                let _ = ctx.run_ui(input, |ui| {
                    at = focus(ui.ctx(), &mut seen);
                    let items = |ui: &mut egui::Ui| {
                        if ui.button("Push").clicked() {
                            *chosen = true;
                            ui.close();
                        }
                    };
                    let r = match kind {
                        Kind::Menu => ui.menu_button("More", items).response,
                        Kind::Dropdown => egui::ComboBox::from_id_salt("list").selected_text("Add").show_ui(ui, items).response,
                        Kind::RightClick => {
                            let r = ui.button("Scene");
                            r.context_menu(items);
                            r
                        }
                        Kind::Dialog => {
                            let r = ui.button("Ask");
                            asked |= r.clicked();
                            if asked {
                                egui::Modal::new(egui::Id::unique("question")).show(ui.ctx(), items);
                                asked = !*chosen;
                            }
                            r
                        }
                    };
                    button = r.rect;
                });
                (at, button)
            };
            assert_eq!(frame(vec![], &mut chosen).0, Focus::Desk);
            let pos = frame(vec![], &mut chosen).1.center();
            let which = if kind == Kind::RightClick { egui::PointerButton::Secondary } else { egui::PointerButton::Primary };
            for pressed in [true, false] {
                frame(vec![Event::PointerMoved(pos), Event::PointerButton { pos, button: which, pressed, modifiers: Modifiers::NONE }], &mut chosen);
            }
            assert_eq!(frame(vec![], &mut chosen).0, Focus::Menu, "{kind:?}: opened with the mouse");
            for _ in 0..4 {
                if !chosen {
                    // (In a dialog Tab goes to its buttons.)
                    let on = if kind == Kind::Dialog { Key::Tab } else { Key::ArrowDown };
                    assert_eq!(frame(vec![press(on, Modifiers::NONE)], &mut chosen).0, Focus::Menu, "{kind:?}");
                    assert_eq!(frame(vec![], &mut chosen).0, Focus::Menu, "{kind:?}");
                    assert_eq!(frame(vec![press(Key::Enter, Modifiers::NONE)], &mut chosen).0, Focus::Menu, "{kind:?}: Enter");
                }
            }
            assert!(chosen, "{kind:?}: Enter chose it");
            frame(vec![], &mut chosen);
            frame(vec![], &mut chosen);
            assert_ne!(frame(vec![], &mut chosen).0, Focus::Menu, "{kind:?}: closed");
        }
    }

    /// A double-click on TAKE takes once (audit H6); another scene, or
    /// TAKE again a moment later, isn't held up.
    #[test]
    fn a_double_press_of_take_counts_once() {
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let mut d = DoublePress::default();
        assert!(d.counts("take", ms(0)));
        assert!(!d.counts("take", ms(120)));
        assert!(!d.counts("take", ms(400)), "a third in the same flurry");
        assert!(d.counts("take", ms(740)));
        assert!(d.counts("scene 2", ms(800)));
        assert!(d.counts("scene 3", ms(850)), "a quick change of mind");
        assert!(d.counts("scene 2", ms(900)));
        assert!(!d.counts("scene 2", ms(1000)));
    }

    #[test]
    fn backspace_and_delete_take_a_frame_out() {
        for k in [Key::Backspace, Key::Delete] {
            // (Shift is held for ten-pixel moves: review keys 3.)
            for m in [Modifiers::NONE, Modifiers::SHIFT] {
                assert!(removes_a_frame(&press(k, m)));
            }
            // Held down, it takes out one.
            assert!(!removes_a_frame(&Event::Key { key: k, physical_key: Some(k), pressed: true, repeat: true, modifiers: Modifiers::NONE }));
            // However it's pressed, it isn't left for the show.
            for m in [Modifiers::NONE, Modifiers::SHIFT, Modifiers::ALT, Modifiers::CTRL, Modifiers::COMMAND, Modifiers::COMMAND | Modifiers::SHIFT] {
                assert!(is_a_delete_key(&press(k, m)), "{m:?}");
            }
            assert!(!removes_a_frame(&press(k, Modifiers::COMMAND)));
        }
        assert!(!is_a_delete_key(&press(Key::X, Modifiers::NONE)) && !removes_a_frame(&press(Key::X, Modifiers::NONE)));
    }
}
