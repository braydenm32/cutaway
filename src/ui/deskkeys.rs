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
}

/// Where the keyboard is now. `seen`: what had it when this was last asked.
/// (A number's box can't be told from a button in the first moment after a
/// click or Tab opens it, so that moment counts as typing.)
pub(super) fn focus(ctx: &egui::Context, seen: &mut Option<egui::Id>) -> Focus {
    let now = ctx.memory(|m| m.focused());
    let was = std::mem::replace(seen, now);
    match now {
        None => Focus::Desk,
        Some(_) if ctx.text_edit_focused() || now != was => Focus::Typing,
        Some(_) => Focus::Control,
    }
}

/// With the keyboard on a control: whether this key is for it, rather than
/// for the show. The arrows move a slider. Space and Enter press a button,
/// except on Show (`on_show`), where they do what they do for the show: a
/// Tab pressed by mistake mustn't turn Space into "press Record". There,
/// Enter still presses it while Preview is off (it cuts nothing then), and
/// Shift+Enter always does. `binding`: what the key does for the show, and
/// whether that was set for just this key (not for it without Shift).
pub(super) fn is_the_controls(combo: KeyCombo, (binding, own): (Option<&Binding>, bool), on_show: bool, preview: bool) -> bool {
    match combo.key {
        Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight => binding.is_none(),
        Key::Space | Key::Enter if !on_show => true,
        Key::Enter if combo.shift && !combo.command && !combo.alt && !own => true,
        Key::Enter => matches!(binding, None | Some(Binding::Builtin(Builtin::Take | Builtin::CutPreview))) && !preview,
        Key::Space => binding.is_none(),
        _ => false,
    }
}

/// Edit layout: the keys that take a frame out of the scene (a Mac's delete
/// key is Backspace).
pub(super) fn removes_a_frame(e: &egui::Event) -> bool {
    matches!(e, egui::Event::Key { key: Key::Backspace | Key::Delete, pressed: true, modifiers, .. } if modifiers.is_none())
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
            for on_show in [true, false] {
                for k in [Key::Num2, Key::M, Key::F1, Key::Backspace] {
                    assert!(!is_the_controls(plain(k), (None, false), on_show, preview), "{k:?}");
                }
                assert!(is_the_controls(plain(Key::ArrowLeft), (None, false), on_show, preview), "a slider's");
            }
            // On Show, Space never presses the button it's on.
            assert!(!is_the_controls(plain(Key::Space), (Some(&take), true), true, preview));
            assert!(is_the_controls(shift_enter, (Some(&cut), false), true, preview));
            assert!(!is_the_controls(shift_enter, (Some(&mine), true), true, true));
            assert!(!is_the_controls(plain(Key::Enter), (Some(&mine), true), true, preview), "given a job of your own");
            // On a page, they tick boxes and press buttons.
            assert!(is_the_controls(plain(Key::Space), (Some(&take), true), false, preview));
            assert!(is_the_controls(plain(Key::Enter), (Some(&cut), true), false, preview));
        }
        // Enter cuts with Preview on; with it off it has nothing to cut.
        assert!(!is_the_controls(plain(Key::Enter), (Some(&cut), true), true, true));
        assert!(is_the_controls(plain(Key::Enter), (Some(&cut), true), true, false));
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
        assert!(removes_a_frame(&press(Key::Backspace, Modifiers::NONE)));
        assert!(removes_a_frame(&press(Key::Delete, Modifiers::NONE)));
        assert!(!removes_a_frame(&press(Key::Backspace, Modifiers::COMMAND)));
        assert!(!removes_a_frame(&press(Key::X, Modifiers::NONE)));
    }
}
