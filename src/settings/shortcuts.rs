//! More › Remote control › Shortcuts: move a built-in shortcut, turn one off, or add
//! your own key for any command.

use super::*;
use crate::config::CustomKey;
use crate::control::shortcuts::{builtin_keys, capture_problem, cheat_sheet, command_problem, is_modifier, Builtin, KeyCombo, Keymap, MAC_FN_KEYS};

/// The shortcut waiting for a key press.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum KeyCapture {
    Builtin(Builtin),
    Custom(usize),
}

/// What a key or a MIDI pad does: picked from the list of what this show has,
/// or "Type a command…", which opens the box below it (`command_box`).
/// `row` is its table and place there; `typing` is the one being typed.
pub(super) fn command_picker(ui: &mut egui::Ui, row: (&'static str, usize), command: &mut String, list: &[(String, String)], faders: &[(String, String)], typing: &mut Option<(&'static str, usize)>, width: f32, most: f32) {
    let shown = if command_typed(row, command, list, faders, typing) {
        "Type a command".to_string()
    } else {
        list.iter().chain(faders).find(|c| c.0 == *command).map(|c| c.1.clone()).unwrap_or_else(|| "choose…".into())
    };
    dropdown(ui, row, &shown, width, most, |ui| {
        // (First, so it isn't at the end of a long list.)
        if ui.selectable_label(shown == "Type a command", "Type a command…").clicked() {
            *typing = Some(row);
            // (Asked for until it has it: the list gives its button the keyboard
            // back as it closes, and letters typed then would press shortcuts.)
            ui.data_mut(|d| d.insert_temp(command_box_id(row), true));
        }
        ui.separator();
        for (n, part) in [list, faders].into_iter().enumerate() {
            if n > 0 && !part.is_empty() {
                ui.separator();
            }
            for (code, text) in part {
                if ui.selectable_value(command, code.clone(), text).clicked() {
                    *typing = None;
                }
            }
        }
    });
}

/// Whether this row's command is in its box: it's being typed, or it isn't one
/// the list has.
fn command_typed(row: (&'static str, usize), command: &str, list: &[(String, String)], faders: &[(String, String)], typing: &Option<(&'static str, usize)>) -> bool {
    *typing == Some(row) || !(command.is_empty() || list.iter().chain(faders).any(|c| c.0 == command))
}

fn command_box_id(row: (&'static str, usize)) -> egui::Id {
    egui::Id::unique(("command_box", row))
}

/// The box a command is typed in, with what it does (or why it isn't a
/// command) said below as it's typed, and where the whole list is. A row of its
/// own under the picker's; `before` is how many cells of the table come first.
/// Says whether it was shown.
pub(super) fn command_box(ui: &mut egui::Ui, row: (&'static str, usize), before: usize, command: &mut String, list: &[(String, String)], faders: &[(String, String)], typing: &mut Option<(&'static str, usize)>, width: f32) -> bool {
    if !command_typed(row, command, list, faders, typing) {
        return false;
    }
    for _ in 0..before {
        ui.label("");
    }
    ui.vertical(|ui| {
        let r = ui.add(egui::TextEdit::singleline(command).id(command_box_id(row)).desired_width(width).font(egui::TextStyle::Monospace).hint_text("scene:2"));
        if ui.data(|d| d.get_temp(command_box_id(row)) == Some(true)) {
            if r.has_focus() {
                ui.data_mut(|d| d.remove_temp::<bool>(command_box_id(row)));
            } else {
                r.request_focus();
            }
        }
        // (So the box stays while the words in it match the list for a moment.)
        if r.has_focus() {
            *typing = Some(row);
        }
        let says = match crate::control::check_typed(command, list, !faders.is_empty()) {
            Ok(what) => RichText::new(what).color(TEXT_DIM()),
            Err(_) if command.trim().is_empty() => RichText::new("Type a command, such as scene:2 or clip:45.").color(TEXT_DIM()),
            Err(e) => RichText::new(format!("⚠ {e}")).color(AMBER()),
        };
        ui.add(egui::Label::new(says.size(TEXT_BODY)).wrap());
        ui.hyperlink_to(RichText::new("See every command in the manual").size(TEXT_BODY), crate::net::update::manual_url("control.md#every-command"));
    });
    ui.end_row();
    true
}

impl SettingsUi {
    pub(super) fn shortcuts(&mut self, ui: &mut egui::Ui) {
        title(ui, "Shortcuts", "Keyboard control while you direct. Move any shortcut to another key, turn one off, or add keys of your own for any command.");
        // Recording a key: the next key pressed (with its modifiers) is it.
        // Esc gives up. The key is used up here so it doesn't also press a
        // button or close Settings.
        if let Some(target) = self.key_capture {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            let got = ui.input_mut(|i| {
                let mut got = None;
                i.events.retain(|e| match e {
                    egui::Event::Key { key, pressed, modifiers, .. } => {
                        if *pressed && got.is_none() && !is_modifier(*key) {
                            got = Some(if *key == egui::Key::Escape {
                                None
                            } else if let Some(why) = capture_problem(*modifiers) {
                                // (Saved without Control it would fire on its own.)
                                Some(Err(why))
                            } else {
                                Some(Ok(KeyCombo::new(*key, *modifiers)))
                            });
                        }
                        false
                    }
                    egui::Event::Text(_) => false,
                    _ => true,
                });
                got
            });
            if let Some(Some(Err(why))) = got {
                // Still waiting for a key: say why that one wasn't taken.
                self.message = Some((why.to_string(), true));
            } else if let Some(combo) = got {
                self.key_capture = None;
                if let Some(Ok(c)) = combo {
                    match target {
                        KeyCapture::Builtin(b) => {
                            if b.defaults() == vec![c] {
                                self.draft.keys.builtin.remove(b.id());
                            } else {
                                self.draft.keys.builtin.insert(b.id().to_string(), c.code());
                            }
                        }
                        KeyCapture::Custom(i) => {
                            if let Some(k) = self.draft.keys.custom.get_mut(i) {
                                k.key = c.code();
                            }
                        }
                    }
                }
            }
        }
        let map = Keymap::new(&self.draft.keys);
        // Problems with a key show on its row too (below); all of them here.
        // (Not the one being typed: a line coming and going up here would move
        // the box under your hands.)
        let typed = self.typing_command.and_then(|(_, i)| self.draft.keys.custom.get(i)).and_then(|k| command_problem(&k.key, &k.command));
        for p in map.problems.iter().filter(|p| typed.as_ref() != Some(p)) {
            ui.label(RichText::new(format!("⚠ {p}")).color(AMBER()));
        }

        subtitle(ui, "Built in");
        let mut capture = None;
        egui::Grid::new("builtin_keys").num_columns(3).spacing(TABLE_GAP).striped(true).show(ui, |ui| {
            for b in Builtin::ALL {
                // A key one of yours has taken: shown struck through, with why.
                let taken: Vec<KeyCombo> = map.taken.iter().filter(|(x, _)| *x == b).map(|(_, c)| *c).collect();
                ui.vertical(|ui| {
                    // (A width of its own: without one the words wrap to a sliver.)
                    ui.set_width(if narrow_page() { (page_width() - 270.0).clamp(160.0, 380.0) } else { 380.0 });
                    ui.add_space(4.0); // level with the key's button
                    ui.label(b.describe());
                    for c in &taken {
                        ui.label(RichText::new(format!("⚠ {} is taken by your own shortcut below, so it doesn't do this", c.label())).color(AMBER()).size(TEXT_BODY));
                    }
                    for p in map.problems.iter().filter(|p| p.contains(b.describe()) || p.contains(&b.describe().to_lowercase())) {
                        ui.label(RichText::new(format!("⚠ {p}")).color(AMBER()).size(TEXT_BODY));
                    }
                });
                let keys = builtin_keys(&self.draft.keys, b);
                let shown = if keys.is_empty() {
                    "off".to_string()
                } else {
                    keys.iter().map(|k| if taken.contains(k) { k.label().chars().flat_map(|ch| [ch, '\u{0336}']).collect() } else { k.label() }).collect::<Vec<String>>().join(" / ")
                };
                let waiting = self.key_capture == Some(KeyCapture::Builtin(b));
                let text = if waiting { "press a key…".to_string() } else { shown };
                let rich = if keys.is_empty() && !waiting { RichText::new(text).monospace().color(TEXT_DIM()) } else { RichText::new(text).monospace().color(if waiting { ON_SELECTION() } else { TEXT_STRONG() }) };
                ui.horizontal(|ui| {
                    let r = ui.add(egui::Button::new(rich).selected(waiting).min_size(vec2(110.0, 0.0))).on_hover_text("Click, then press the key (with ⌘/Ctrl, Shift or Alt if you like). Esc to give up.");
                    if r.clicked() {
                        capture = Some(if waiting { None } else { Some(KeyCapture::Builtin(b)) });
                        r.surrender_focus();
                    }
                    let changed = self.draft.keys.builtin.contains_key(b.id());
                    if changed && ui.small_button("Reset").on_hover_text(if b.defaults().is_empty() { "Back to no key".to_string() } else { format!("Back to {}", b.defaults().iter().map(|k| k.label()).collect::<Vec<_>>().join(" / ")) }).clicked() {
                        self.draft.keys.builtin.remove(b.id());
                    }
                    if !keys.is_empty() && ui.small_button("Off").on_hover_text("No key for this").clicked() {
                        self.draft.keys.builtin.insert(b.id().to_string(), String::new());
                    }
                });
                ui.end_row();
            }
        });
        hint(ui, "Going live has no key unless you give it one, so a stray key can't start or end a broadcast.");

        subtitle(ui, "Your own");
        let commands = crate::control::held_suggestions(&self.draft);
        let mut remove = None;
        let mut add = false;
        if self.draft.keys.custom.is_empty() {
            hint(ui, "None yet. Add one to put any command on a key: a scene, a graphic, a sound pad, a macro, a camera move… Choose it from the list, or type it.");
        }
        wide_table(ui, "custom_keys", |ui| egui::Grid::new("custom_keys").num_columns(3).spacing(TABLE_GAP).show(ui, |ui| {
            for (i, k) in self.draft.keys.custom.iter_mut().enumerate() {
                let waiting = self.key_capture == Some(KeyCapture::Custom(i));
                let shown = if waiting {
                    "press a key…".to_string()
                } else {
                    KeyCombo::parse(&k.key).map(|c| c.label()).unwrap_or_else(|| if k.key.trim().is_empty() { "choose a key".into() } else { k.key.clone() })
                };
                let r = ui.add(egui::Button::new(RichText::new(shown).monospace().color(if waiting { ON_SELECTION() } else { TEXT_STRONG() })).selected(waiting).min_size(vec2(110.0, 0.0))).on_hover_text("Click, then press the key. Esc to give up.");
                if r.clicked() {
                    capture = Some(if waiting { None } else { Some(KeyCapture::Custom(i)) });
                    r.surrender_focus();
                }
                let combo = KeyCombo::parse(&k.key);
                // (As it was when the problems were listed, before it's typed in.)
                let said = command_problem(&k.key, &k.command);
                let row = ("key_action", i);
                command_picker(ui, row, &mut k.command, &commands, &[], &mut self.typing_command, 280.0, 480.0);
                if row_buttons(ui, i, 0, false) == Some(RowEdit::Remove) {
                    remove = Some(i);
                }
                ui.end_row();
                let boxed = command_box(ui, row, 1, &mut k.command, &commands, &[], &mut self.typing_command, 280.0);
                // (What's wrong with a typed command is said under its box.)
                let said = said.filter(|_| boxed);
                // Its problem (two jobs on one key, a key the numbered
                // shortcuts use, a command Cutaway doesn't know) on its row.
                let mine: Vec<&String> = match combo {
                    Some(c) => map.problems.iter().filter(|p| p.starts_with(&c.label()) && said.as_ref() != Some(p)).collect(),
                    None => map.problems.iter().filter(|p| p.starts_with(&format!("Shortcut {}:", i + 1))).collect(),
                };
                let taking: Vec<&str> = combo.map(|c| map.taken.iter().filter(|(_, t)| *t == c).map(|(b, _)| b.describe()).collect()).unwrap_or_default();
                if !mine.is_empty() || !taking.is_empty() {
                    ui.label("");
                    ui.vertical(|ui| {
                        for p in mine {
                            ui.label(RichText::new(format!("⚠ {p}")).color(AMBER()).size(TEXT_BODY));
                        }
                        for b in taking {
                            ui.label(RichText::new(format!("Replaces the built-in \"{}\" on this key", b.to_lowercase())).color(TEXT_DIM()).size(TEXT_BODY));
                        }
                    });
                    ui.end_row();
                }
            }
        }));
        if let Some(c) = capture {
            self.key_capture = c;
        }
        if let Some(i) = remove {
            self.draft.keys.custom.remove(i);
            self.key_capture = None;
            self.typing_command = None;
        }
        row(ui, |ui| {
            if ui.button("＋ Add a shortcut").clicked() {
                add = true;
            }
            if ui.button("🖨 Print a cheat sheet").on_hover_text("Opens a page with every shortcut, ready to print and keep by the keyboard").clicked() {
                let path = std::env::temp_dir().join("Cutaway shortcuts.html");
                let opened = std::fs::write(&path, cheat_sheet(&self.draft)).and_then(|_| crate::util::open_with_system(&path));
                if let Err(e) = opened {
                    self.message = Some((format!("Couldn't open the cheat sheet: {e}"), true));
                }
            }
        });
        if add {
            self.draft.keys.custom.push(CustomKey::default());
            self.key_capture = Some(KeyCapture::Custom(self.draft.keys.custom.len() - 1));
        }
        hint(ui, "A key you pick here wins over a built-in one on the same key. Sound pads, \"Talkback (while held)\" and camera moves (ptz:Cam 2:left) set here work while the key is held.");

        subtitle(ui, "Always");
        let rows: Vec<(&str, &str)> = vec![
            ("1 – 9, 0", "Take scene 1–9 (0 is scene 10) with the current transition; with Preview on, put it in preview"),
            ("Shift + 1 – 9, 0", "Cut straight to scene 1–10, even with Preview on"),
            (if cfg!(target_os = "macos") { "Option + 1 – 9, 0" } else { "Alt + 1 – 9, 0" }, "Show / hide graphic 1–10"),
            ("F1 – F12", if cfg!(target_os = "macos") { "Sound pads 1–12 (hold for \"while held\" pads). On a MacBook, hold Fn too (see below)" } else { "Sound pads 1–12 (hold for \"while held\" pads)" }),
            ("Click a source", "Pick it, then Put on air (with Preview on: to preview). Shift+click cuts to it"),
            ("⋯ on a tile, or right-click", "Playlist, who to follow, split into close-ups"),
            ("Esc", "Leave a page, back to the Show screen"),
            ("F / Esc", "On the second-screen window: full screen / leave full screen"),
        ];
        egui::Grid::new("fixed_keys").num_columns(2).spacing(FORM_GAP).min_row_height(20.0).striped(true).show(ui, |ui| {
            for (k, what) in rows {
                ui.label(RichText::new(k).monospace().strong());
                cell_words(ui, what);
                ui.end_row();
            }
            for (k, what) in crate::control::shortcuts::editor_keys() {
                ui.label(RichText::new(k).monospace().strong());
                cell_words(ui, what);
                ui.end_row();
            }
        });
        if cfg!(target_os = "macos") {
            hint(ui, MAC_FN_KEYS);
        }
    }
}
