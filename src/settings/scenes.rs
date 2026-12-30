//! Scenes › Scenes: the scene bank as a list, to put in order, rename,
//! duplicate, delete and start new ones (blank or from a layout), and to set
//! a scene's sound and cues. Saves as you go (live.rs). Frames are moved in
//! Show › Edit layout. The menus here are shared with Edit layout's SCENE
//! group, so both doors offer the same things in the same words.

use super::*;
use crate::scene::{Preset, Scene};

/// The button that adds a scene for every layout the show has none for
/// (each source full screen, and each layout there are enough cameras
/// for), at the end. The scenes to add when it's clicked. Both doors have
/// it: under the list in Scenes › Scenes, and in ＋ New scene in Edit layout.
pub(crate) fn missing_layouts_button(ui: &mut egui::Ui, sources: &[crate::config::SourceConfig], existing: &[Scene]) -> Option<Vec<Scene>> {
    let missing = crate::scene::missing_defaults(sources, existing);
    let tip = if missing.is_empty() {
        "Every layout has its scene already: each source full screen, and each layout there are enough cameras for".to_string()
    } else {
        format!("Adds {} at the end. Your other scenes stay as they are.", missing.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", "))
    };
    let label = if missing.is_empty() { "Add missing layouts".to_string() } else { format!("Add missing layouts ({})", missing.len()) };
    ui.add_enabled(!missing.is_empty(), egui::Button::new(label)).on_hover_text(&tip).on_disabled_hover_text(&tip).clicked().then_some(missing)
}

/// ＋ New scene: blank, or from one of the layouts for these sources. The
/// new scene, named so it's the only one with its name; with `all_missing`
/// the menu ends with "Add missing layouts", which can give several.
pub(crate) fn new_scene_menu(ui: &mut egui::Ui, sources: &[crate::config::SourceConfig], existing: &[Scene], all_missing: bool) -> Vec<Scene> {
    let mut out = Vec::new();
    ui.menu_button("＋ New scene", |ui| {
        if ui.button("Blank").on_hover_text("No frames yet: add sources with Edit layout").clicked() {
            out.push(crate::scene::new_scene(None, existing));
            ui.close();
        }
        ui.separator();
        ui.label(RichText::new("From a layout").size(TEXT_SMALL).color(TEXT_DIM()));
        let defaults = crate::scene::defaults(sources);
        for l in defaults.iter().filter(|l| l.preset == Some(Preset::Full)) {
            if ui.button(format!("{} full screen", l.name)).clicked() {
                out.push(crate::scene::new_scene(Some(l), existing));
                ui.close();
            }
        }
        // Every layout, greyed out until there are enough cameras.
        for p in Preset::LAYOUTS {
            let made = defaults.iter().find(|l| l.preset == Some(p));
            let r = ui.add_enabled(made.is_some(), egui::Button::new(p.name())).on_disabled_hover_text(format!("Needs {}", p.needs()));
            if let Some(l) = made.filter(|_| r.clicked()) {
                out.push(crate::scene::new_scene(Some(l), existing));
                ui.close();
            }
        }
        if all_missing {
            ui.separator();
            if let Some(missing) = missing_layouts_button(ui, sources, existing) {
                out = missing;
                ui.close();
            }
        }
    })
    .response
    .on_hover_text("A new scene at the end of the bank: blank, or from a layout");
    out
}

/// Audio: the inputs a scene turns on or off when it's taken. True when
/// changed. (One menu for both doors: Edit layout and Scenes › Scenes.)
pub(crate) fn scene_audio_menu(ui: &mut egui::Ui, scene: &mut Scene, inputs: &[String]) -> bool {
    let mut changed = false;
    let n_audio = scene.audio_on.len() + scene.audio_off.len();
    ui.menu_button(if n_audio > 0 { format!("Audio ({n_audio})") } else { "Audio".into() }, |ui| {
        ui.label(RichText::new("When this scene is taken:").strong());
        for input in inputs {
            let state = if scene.audio_on.iter().any(|a| a.eq_ignore_ascii_case(input)) {
                1
            } else if scene.audio_off.iter().any(|a| a.eq_ignore_ascii_case(input)) {
                2
            } else {
                0
            };
            let mut new_state = state;
            ui.horizontal(|ui| {
                ui.label(RichText::new(input).strong());
                ui.selectable_value(&mut new_state, 0, "leave");
                ui.selectable_value(&mut new_state, 1, "turn on");
                ui.selectable_value(&mut new_state, 2, "turn off");
            });
            if new_state != state {
                scene.audio_on.retain(|a| !a.eq_ignore_ascii_case(input));
                scene.audio_off.retain(|a| !a.eq_ignore_ascii_case(input));
                match new_state {
                    1 => scene.audio_on.push(input.clone()),
                    2 => scene.audio_off.push(input.clone()),
                    _ => {}
                }
                changed = true;
            }
        }
        ui.label(RichText::new("e.g. a break scene that mutes the mics and brings up the music. Changes land with the picture and fade with mixes.").size(TEXT_SMALL).color(TEXT_DIM()));
    })
    .response
    .on_hover_text("Scene audio: inputs this scene turns on or off");
    changed
}

/// Also run: the commands a scene runs when it's taken (its cues), picked
/// from `suggestions` (command, what it's called). True when changed.
pub(crate) fn scene_cues_menu(ui: &mut egui::Ui, scene: &mut Scene, suggestions: &[(String, String)]) -> bool {
    let mut changed = false;
    // (What's set in this menu: its cues, and no graphics.)
    let n_cues = scene.cues.len() + scene.no_graphics as usize;
    ui.menu_button(if n_cues > 0 { format!("Also run ({n_cues})") } else { "Also run…".into() }, |ui| {
        ui.set_min_width(300.0);
        ui.label(RichText::new("While this scene is on air:").strong());
        if ui
            .tick_box(&mut scene.no_graphics, "Hide graphics")
            .on_hover_text("For a full-screen video or a shared screen: titles, logos, tickers, clocks, web pages and comments fade out as this scene comes in, and come back by themselves when you leave it. They stay switched on all along, and captions stay.")
            .changed()
        {
            changed = true;
        }
        ui.separator();
        ui.label(RichText::new("When this scene is taken, also:").strong());
        let label_of = |c: &str| suggestions.iter().find(|(cmd, _)| cmd.eq_ignore_ascii_case(c)).map(|(_, l)| l.clone()).or_else(|| crate::control::Action::parse(c).ok().map(|a| a.describe())).unwrap_or_else(|| c.to_string());
        let mut remove = None;
        for (i, c) in scene.cues.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(label_of(c));
                if ui.small_button("✕").clicked() {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            scene.cues.remove(i);
            changed = true;
        }
        ui.menu_button("＋ Add", |ui| {
            egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                let skip = |c: &str| ["scene:", "cut:", "preview:", "source:", "rundown:"].iter().any(|p| c.starts_with(p)) || c == "take" || c == "cut";
                for (cmd, l) in suggestions.iter().filter(|(c, _)| !skip(c)) {
                    if ui.button(l).clicked() {
                        scene.cues.push(cmd.clone());
                        changed = true;
                        ui.close();
                    }
                }
            });
        });
        ui.label(RichText::new("e.g. start a Syrinscape mood, play a pad, show a title. Pick from ＋ Add; ✕ takes one off. Several run in order.").size(TEXT_SMALL).color(TEXT_DIM()));
    })
    .response
    .on_hover_text("Also run when this scene is taken: show a title, play a pad, start a mood… And whether graphics show over this scene");
    changed
}

/// The button that puts a scene's frames back as its layout has them.
pub(crate) const RESET_TO_LAYOUT: &str = "Reset scene to layout";

/// What Reset scene to layout would do (`can`: there are enough cameras for
/// the layout; `differs`: the frames aren't as it has them; `undo`: said
/// where Undo is at hand).
pub(crate) fn reset_to_layout_tip(p: Preset, can: bool, differs: bool, undo: bool) -> String {
    if !can {
        format!("The {} layout needs {}", p.name(), p.needs())
    } else if !differs {
        format!("Its frames are as the {} layout has them", p.name())
    } else {
        format!("Put the frames back as the {} layout has them (its name, sound and cues stay{})", p.name(), if undo { "; Undo brings your edit back" } else { "" })
    }
}

/// Rename the scene at `i` to `text` (trimmed), and what picks it by name
/// with it. Ok(false) if that's its name already; Err if it's empty or
/// another scene has it.
pub(super) fn rename_scene(cfg: &mut Config, i: usize, text: &str) -> Result<bool, String> {
    let text = text.trim();
    let Some(now) = cfg.scenes.get(i).map(|s| s.name.clone()) else { return Ok(false) };
    if text.is_empty() {
        return Err("A scene needs a name".into());
    }
    if cfg.scenes.iter().enumerate().any(|(j, s)| j != i && s.name.eq_ignore_ascii_case(text)) {
        return Err("Another scene has that name".into());
    }
    if text == now {
        return Ok(false);
    }
    let names = |list: &[Scene]| list.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
    let before = names(&cfg.scenes);
    cfg.scenes[i].name = text.to_string();
    let after = names(&cfg.scenes);
    crate::control::follow_scenes(cfg, &before, &after);
    Ok(true)
}

/// A scene's frames as boxes with their sources' names.
fn sketch(ui: &mut egui::Ui, scene: &Scene, sources: &[String], size: egui::Vec2) {
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, CORNER_SMALL, PICTURE_BACK());
    for l in &scene.layers {
        let r = egui::Rect::from_min_size(rect.min + vec2(l.x * rect.width(), l.y * rect.height()), vec2(l.w * rect.width(), l.h * rect.height())).intersect(rect);
        // (Stands for the picture in it.)
        p.rect_filled(r, CORNER_SMALL, Color32::from_rgb(44, 52, 66));
        p.rect_stroke(r, CORNER_SMALL, egui::Stroke::new(1.0, DARK.accent), egui::StrokeKind::Inside);
        let name = sources.get(l.source).cloned().unwrap_or_else(|| format!("Source {}", l.source + 1));
        p.text(r.min + vec2(5.0, 4.0), egui::Align2::LEFT_TOP, name, egui::FontId::proportional(TEXT_SMALL), Color32::WHITE);
    }
    if scene.layers.is_empty() {
        p.text(rect.center(), egui::Align2::CENTER_CENTER, "Blank: add sources with Edit layout", egui::FontId::proportional(TEXT_BODY), DARK.text_dim);
    }
}

impl SettingsUi {
    /// A new name typed for a scene that would rename it (the box not left yet).
    pub(super) fn scene_rename_pending(&self) -> bool {
        self.scene_rename.as_ref().is_some_and(|(i, t)| {
            let mut c = self.draft.clone();
            rename_scene(&mut c, *i, t) == Ok(true)
        })
    }

    /// Rename the scene whose new name is being typed, if it can be.
    pub(super) fn commit_scene_rename(&mut self) {
        self.forget_derived();
        if let Some((i, t)) = self.scene_rename.take() {
            let _ = rename_scene(&mut self.draft, i, &t);
        }
    }

    /// Take scene `i` out, and what picked it along (follow_scenes).
    fn remove_scene(&mut self, i: usize) {
        let names = |list: &[Scene]| list.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
        let before = names(&self.draft.scenes);
        if i >= before.len() || before.len() <= 1 {
            return;
        }
        self.draft.scenes.remove(i);
        self.sel_scene = i.min(self.draft.scenes.len().saturating_sub(1));
        let after = names(&self.draft.scenes);
        crate::control::follow_scenes(&mut self.draft, &before, &after);
        self.confirm_scene_delete = None;
    }

    pub(super) fn scenes(&mut self, ui: &mut egui::Ui, info: &SettingsContext) {
        title(ui, "Scenes", "The scene buttons on the Show screen, in order: keys 1–9 and 0 take the first ten. Put them in order, rename, duplicate or remove them, start a new one (blank or from a layout), and set what each does to the sound. Changes save as you make them.");
        if self.draft.scenes.is_empty() {
            self.draft.scenes = self.draft.effective_scenes();
        }
        let n = self.draft.scenes.len();
        if self.sel_scene >= n {
            self.sel_scene = n.saturating_sub(1);
        }
        let sources: Vec<String> = self.draft.sources.iter().map(|s| s.name.clone()).collect();
        let names = |list: &[Scene]| list.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(LIST_W);
                for i in 0..n {
                    let s = &self.draft.scenes[i];
                    let key = crate::control::shortcuts::number_label(i).unwrap_or_else(|| "  ".into());
                    let b = egui::Button::selectable(self.sel_scene == i, RichText::new(format!("{key}   {}", s.name)).size(TEXT_STATE)).min_size(vec2(LIST_W, 30.0));
                    let r = ui.add(b);
                    // The one on air: a red dot (red only means on air).
                    let on_air = info.on_air_scene.as_deref() == Some(s.name.as_str());
                    if on_air {
                        ui.painter().circle_filled(r.rect.right_center() - vec2(14.0, 0.0), 4.5, ON_AIR());
                    }
                    let key = crate::control::shortcuts::number_label(i).map(|k| format!("Key {k}")).unwrap_or_else(|| "No number key (keys 1–9 and 0 take the first ten)".into());
                    if r.on_hover_text(if on_air { format!("{key} · on air now") } else { key }).clicked() {
                        self.commit_scene_rename();
                        self.sel_scene = i;
                        self.confirm_scene_delete = None;
                    }
                }
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if let Some(s) = new_scene_menu(ui, &self.draft.sources, &self.draft.scenes, false).pop() {
                        self.draft.scenes.push(s);
                        self.sel_scene = self.draft.scenes.len() - 1;
                        self.confirm_scene_delete = None;
                    }
                    // A scene for each layout this show has none for, at the
                    // end (none of the others change).
                    if let Some(missing) = missing_layouts_button(ui, &self.draft.sources, &self.draft.scenes) {
                        self.commit_scene_rename();
                        self.draft.scenes.extend(missing);
                        self.sel_scene = self.draft.scenes.len() - 1;
                        self.confirm_scene_delete = None;
                    }
                    if let Some(edit) = list_buttons(ui, n, self.sel_scene, None) {
                        if edit == ListEdit::Remove {
                            // Asked first (below) only when something uses
                            // it; otherwise it goes, and Undo puts it back.
                            if n > 1 {
                                let all = names(&self.draft.scenes);
                                if crate::control::scene_uses(&self.draft, &all, self.sel_scene).is_empty() {
                                    self.remove_scene(self.sel_scene);
                                } else {
                                    self.confirm_scene_delete = Some(self.sel_scene);
                                }
                            }
                        } else {
                            let before = names(&self.draft.scenes);
                            apply_list_edit(&mut self.draft.scenes, &mut self.sel_scene, edit, true, |_| None, |s, list| Scene { name: unique(names(list), &format!("{} copy", s.name)), ..s.clone() });
                            let after = names(&self.draft.scenes);
                            crate::control::follow_scenes(&mut self.draft, &before, &after);
                            self.confirm_scene_delete = None;
                        }
                    }
                });
                if let Some(i) = self.confirm_scene_delete.filter(|i| *i < n) {
                    ui.add_space(6.0);
                    let all = names(&self.draft.scenes);
                    let uses = crate::control::scene_uses(&self.draft, &all, i);
                    let note = if uses.is_empty() {
                        "Nothing uses it.".to_string()
                    } else {
                        format!("Used by: {}. Those that pick it by name won't find it any more; those that pick it by number get the scene that moves up into its place.", uses.join(", "))
                    };
                    match remove_question(ui, &all[i], &note) {
                        Some(true) => self.remove_scene(i),
                        Some(false) => self.confirm_scene_delete = None,
                        None => {}
                    }
                }
            });
            ui.add_space(14.0);
            ui.vertical(|ui| {
                let sel = self.sel_scene;
                let Some(scene) = self.draft.scenes.get(sel).cloned() else {
                    hint(ui, "No scenes yet: start one with ＋ New scene.");
                    return;
                };
                egui::Grid::new("scene").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                    label(ui, "Name");
                    ui.vertical(|ui| {
                        let mut text = match &self.scene_rename {
                            Some((i, t)) if *i == sel => t.clone(),
                            _ => scene.name.clone(),
                        };
                        let r = ui.add_sized(box_size(ui, 240.0), egui::TextEdit::singleline(&mut text));
                        if r.changed() {
                            self.scene_rename = Some((sel, text.clone()));
                        }
                        if let Some((_, t)) = self.scene_rename.as_ref().filter(|(i, _)| *i == sel) {
                            if let Err(e) = rename_scene(&mut self.draft.clone(), sel, t) {
                                ui.label(RichText::new(e).color(AMBER()).size(TEXT_BODY));
                            }
                        }
                        // Renamed when the box is left (or on Apply / OK), so a half-typed name never clashes.
                        if r.lost_focus() {
                            self.commit_scene_rename();
                        }
                    });
                    ui.end_row();
                    label(ui, "Number key");
                    ui.label(crate::control::shortcuts::number_label(sel).unwrap_or_else(|| "None: only the first ten have one (move it up with ↑)".into()));
                    ui.end_row();
                    label(ui, "Layout");
                    ui.vertical(|ui| {
                        sketch(ui, &scene, &sources, vec2(240.0, 135.0));
                        // From a layout: put its frames back.
                        if let Some(p) = scene.preset {
                            let back = crate::scene::reset_layers(&scene, &self.draft.sources);
                            let differs = back.as_ref().is_some_and(|l| *l != scene.layers);
                            let tip = reset_to_layout_tip(p, back.is_some(), differs, false);
                            if ui.add_enabled(differs, egui::Button::new(RESET_TO_LAYOUT)).on_hover_text(&tip).on_disabled_hover_text(&tip).clicked() {
                                if let (Some(layers), Some(s)) = (back, self.draft.scenes.get_mut(sel)) {
                                    s.layers = layers;
                                }
                            }
                        }
                        // Its frames are moved on Show › Edit layout: in
                        // preview with Preview on; on air only if it's on air.
                        let on_air = info.on_air_scene.as_deref() == Some(scene.name.as_str());
                        let preview = self.original.transition.preview_mode;
                        let saved = self.original.scenes.iter().any(|s| s.name == scene.name);
                        if !saved {
                            hint(ui, "Edit its layout once its name is saved (leave the name box).");
                        } else {
                            let tip = if preview {
                                "Puts it in preview and opens Show › Edit layout: the program stays as it is until you Take"
                            } else if on_air {
                                "It's on air, so changes show in the recording and stream at once"
                            } else {
                                "It isn't on air, so it goes in preview just for the edit; Preview turns off again when you're done"
                            };
                            if ui.button("Edit its layout ›").on_hover_text(tip).clicked() {
                                self.pending = Some(SettingsAction::EditLayout(scene.name.clone()));
                            }
                            if on_air && !preview {
                                ui.label(RichText::new("● On air: changes show at once").color(ON_AIR_TEXT()).size(TEXT_SMALL));
                            }
                        }
                    });
                    ui.end_row();
                    label(ui, "Sound and cues");
                    // The same two menus as Edit layout's SCENE group.
                    let inputs: Vec<String> = self.draft.audio.iter().map(|a| a.name.clone()).collect();
                    let suggestions = crate::control::suggestions(&self.draft);
                    ui.horizontal(|ui| {
                        if let Some(s) = self.draft.scenes.get_mut(sel) {
                            scene_audio_menu(ui, s, &inputs);
                            scene_cues_menu(ui, s, &suggestions);
                        }
                    });
                    ui.end_row();
                });
                ui.add_space(8.0);
                hint(ui, "Moving a scene keeps what's set up for it: macros, MIDI, your own keys and cues that take it by number get its new number, and the rundown and \"if it drops, cut to\" go by its name. Number keys, Stream Deck keys and the remote's buttons go by place: key 3 takes whatever is third.");
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renaming_checks_the_name_and_takes_references_along() {
        let mut cfg = Config::default();
        cfg.scenes = ["Wide", "Host"].iter().map(|n| Scene { name: n.to_string(), ..Default::default() }).collect();
        cfg.rundown.segments.push(crate::config::Segment { scene: "Host".into(), ..Default::default() });
        assert_eq!(rename_scene(&mut cfg, 1, "  "), Err("A scene needs a name".into()));
        assert!(rename_scene(&mut cfg, 1, "wide").is_err(), "another scene's name");
        assert_eq!(rename_scene(&mut cfg, 1, "Host"), Ok(false));
        assert_eq!(rename_scene(&mut cfg, 1, " Presenter "), Ok(true));
        assert_eq!(cfg.scenes[1].name, "Presenter");
        assert_eq!(cfg.rundown.segments[0].scene, "Presenter");
    }

    /// Remove takes the scene out with what picked it following along
    /// (asked first only when something uses it: the page checks
    /// `scene_uses`); the last scene stays.
    #[test]
    fn removing_a_scene_takes_references_along() {
        let mut cfg = Config::default();
        cfg.scenes = ["Wide", "Host", "Guest"].iter().map(|n| Scene { name: n.to_string(), ..Default::default() }).collect();
        cfg.rundown.segments.push(crate::config::Segment { scene: "Guest".into(), ..Default::default() });
        let names: Vec<String> = cfg.scenes.iter().map(|s| s.name.clone()).collect();
        // Nothing picks Host: no question. The rundown picks Guest: asked, and told where.
        assert!(crate::control::scene_uses(&cfg, &names, 1).is_empty());
        assert_eq!(crate::control::scene_uses(&cfg, &names, 2).len(), 1);
        let mut win = SettingsUi::new(cfg).open_at(Section::Scenes);
        win.sel_scene = 1;
        win.confirm_scene_delete = Some(1);
        win.remove_scene(1);
        assert_eq!(win.draft.scenes.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Wide", "Guest"]);
        assert_eq!(win.draft.rundown.segments[0].scene, "Guest");
        assert!(win.confirm_scene_delete.is_none());
        win.remove_scene(0);
        win.remove_scene(0);
        assert_eq!(win.draft.scenes.len(), 1, "the last scene stays");
    }

    #[test]
    fn a_name_still_being_typed_is_applied() {
        let mut cfg = Config::default();
        cfg.scenes = vec![Scene { name: "Wide".into(), ..Default::default() }];
        let mut win = SettingsUi::new(cfg).open_at(Section::Scenes);
        assert!(!win.dirty());
        win.scene_rename = Some((0, "Wide shot".into()));
        assert!(win.dirty(), "leaving now hands it over (take_live)");
        win.commit_scene_rename();
        assert_eq!(win.draft.scenes[0].name, "Wide shot");
        assert!(win.scene_rename.is_none());
        // Saved as you go: nothing waits for an Apply.
        assert!(!win.dirty());
        assert!(matches!(win.live_step(&egui::Context::default()), Some(SettingsAction::Live { .. })));
        // A name that can't be used isn't a change.
        win.scene_rename = Some((0, "".into()));
        assert!(!win.dirty());
    }
}
