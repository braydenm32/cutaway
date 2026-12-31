//! Sound › Mixer and Sound › Other › Headphones & talkback (the old
//! Mixing & headphones page, in two), and the voice processing strip.

use super::*;
use crate::config::VoiceProcessing;

/// Which part of the mixing settings the page shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MixView {
    /// Sound › Mixer: limiter, stream loudness, automatic mixing, ducking.
    Mixer,
    /// Sound › Other › Headphones & talkback: what you and the presenters
    /// hear.
    Phones,
}

/// What the channel strip is doing, in a few words.
pub(super) fn processing_summary(p: &VoiceProcessing) -> String {
    if !p.enabled {
        return "off".into();
    }
    let on: Vec<&str> = [
        (p.high_pass_hz >= 20.0, "low cut"),
        (p.noise_reduction, "noise reduction"),
        (p.gate, "gate"),
        (p.eq, "EQ"),
        (p.compressor, "compressor"),
        (p.de_esser, "de-esser"),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .map(|(_, n)| n)
    .collect();
    if on.is_empty() { "on, nothing set".into() } else { on.join(", ") }
}

/// The channel strip for one input.
pub(super) fn processing_editor(ui: &mut egui::Ui, p: &mut VoiceProcessing) {
    row(ui, |ui| {
        check(ui, &mut p.enabled, RichText::new("Process this input").strong());
        ui.separator();
        ui.label("Start from:");
        if ui.button("Spoken voice").on_hover_text("High-pass, gentle compression, de-esser").clicked() {
            *p = VoiceProcessing { enabled: true, high_pass_hz: 80.0, compressor: true, comp_threshold_db: -20.0, comp_ratio: 3.0, comp_makeup_db: 4.0, de_esser: true, ..Default::default() };
        }
        if ui.button("Noisy room").on_hover_text("Adds noise reduction").clicked() {
            *p = VoiceProcessing {
                enabled: true,
                high_pass_hz: 100.0,
                noise_reduction: true,
                noise_amount: 1.0,
                compressor: true,
                comp_threshold_db: -20.0,
                comp_ratio: 3.0,
                comp_makeup_db: 4.0,
                de_esser: true,
                ..Default::default()
            };
        }
        if ui.button("Off").clicked() {
            p.enabled = false;
        }
    });
    ui.add_enabled_ui(p.enabled, |ui| {
        egui::Grid::new("fx").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
            label(ui, "Low cut (rumble)");
            row(ui, |ui| {
                let mut on = p.high_pass_hz >= 20.0;
                if tick(ui, &mut on).changed() {
                    p.high_pass_hz = if on { 80.0 } else { 0.0 };
                }
                ui.add_enabled(on, egui::Slider::new(&mut p.high_pass_hz, 20.0..=300.0).suffix(" Hz").logarithmic(true));
            });
            ui.end_row();
            label(ui, "Noise reduction");
            row(ui, |ui| {
                tick(ui, &mut p.noise_reduction);
                let mut pct = p.noise_amount * 100.0;
                if ui.add_enabled(p.noise_reduction, egui::Slider::new(&mut pct, 10.0..=100.0).suffix(" %").text("fans, hum, traffic")).changed() {
                    p.noise_amount = pct / 100.0;
                }
            });
            ui.end_row();
            label(ui, "Noise gate");
            row(ui, |ui| {
                tick(ui, &mut p.gate);
                ui.add_enabled(p.gate, egui::Slider::new(&mut p.gate_threshold_db, -80.0..=-20.0).suffix(" dB").text("opens above"));
            });
            ui.end_row();
            label(ui, "EQ");
            ui.vertical(|ui| {
                tick(ui, &mut p.eq);
                ui.add_enabled_ui(p.eq, |ui| {
                    ui.add(egui::Slider::new(&mut p.eq_low_db, -12.0..=12.0).suffix(" dB").text("low (120 Hz)"));
                    row(ui, |ui| {
                        ui.add(egui::Slider::new(&mut p.eq_mid_db, -12.0..=12.0).suffix(" dB").text("mid at"));
                        ui.add(egui::DragValue::new(&mut p.eq_mid_hz).range(200.0..=8000.0).speed(10.0).suffix(" Hz"));
                    });
                    ui.add(egui::Slider::new(&mut p.eq_high_db, -12.0..=12.0).suffix(" dB").text("high (8 kHz)"));
                });
            });
            ui.end_row();
            label(ui, "Compressor");
            ui.vertical(|ui| {
                ui.tick_box(&mut p.compressor, "even out loud and quiet speech");
                ui.add_enabled_ui(p.compressor, |ui| {
                    ui.add(egui::Slider::new(&mut p.comp_threshold_db, -40.0..=0.0).suffix(" dB").text("threshold"));
                    ui.add(egui::Slider::new(&mut p.comp_ratio, 1.0..=10.0).suffix(":1").text("ratio"));
                    ui.add(egui::Slider::new(&mut p.comp_makeup_db, 0.0..=18.0).suffix(" dB").text("make-up gain"));
                });
            });
            ui.end_row();
            label(ui, "De-esser");
            row(ui, |ui| {
                tick(ui, &mut p.de_esser);
                ui.add_enabled(p.de_esser, egui::Slider::new(&mut p.de_esser_threshold_db, -50.0..=-10.0).suffix(" dB").text("threshold"));
            });
            ui.end_row();
        });
    });
}

impl SettingsUi {
    pub(super) fn mixing(&mut self, ui: &mut egui::Ui, info: &SettingsContext) {
        match self.mix_view {
            MixView::Mixer => self.mixer(ui, info),
            MixView::Phones => self.phones(ui, info),
        }
    }

    /// Sound › Mixer.
    fn mixer(&mut self, ui: &mut egui::Ui, info: &SettingsContext) {
        title(ui, "Mixer", "Each input's meter and fader, protecting the mixes, stream loudness, and mics that share or step aside.");
        self.levels(ui, info);
        ui.add_space(12.0);
        let m = &mut self.draft.mix;
        egui::Grid::new("master").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
            label(ui, "Limiter");
            row(ui, |ui| {
                ui.tick_box(&mut m.limiter, "stop the mixes clipping, at");
                ui.add_enabled(m.limiter, egui::DragValue::new(&mut m.limiter_ceiling_db).range(-12.0..=0.0).speed(0.1).suffix(" dB")).on_hover_text("The ceiling in dBFS (decibels full scale): 0 is the loudest digital audio can go");
            });
            ui.end_row();
            label(ui, "Stream loudness");
            row(ui, |ui| {
                ui.tick_box(&mut m.stream_levelling, "keep the stream steady at");
                ui.add_enabled(m.stream_levelling, egui::DragValue::new(&mut m.stream_target_lufs).range(-30.0..=-8.0).speed(0.1).suffix(" LUFS"));
            });
            ui.end_row();
        });
        ui.add_space(10.0);

        let mixed: Vec<String> = self.draft.audio.iter().filter(|a| a.automix).map(|a| a.name.clone()).collect();
        let state = if !self.draft.mix.automix { "off".to_string() } else if mixed.len() < 2 { "on, tick at least two mics".to_string() } else { mixed.join(", ") };
        let open = self.draft.mix.automix;
        part(ui, "mix_automix", "Automatic mic mixing", &state, open, |ui| {
            hint(ui, "For panels and round tables: whoever is talking is up and the other mics go down, so their room noise, echo and breathing don't pile up. Two people talking at once share it. Nothing is cut off: a quiet mic is only ever turned down, never off.");
            egui::Grid::new("automix").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                label(ui, "Automatic mixing");
                ui.tick_box(&mut self.draft.mix.automix, "share the level between the mics below");
                ui.end_row();
                label(ui, "Mics");
                tick_names(ui, |ui, room| {
                    for a in self.draft.audio.iter_mut().filter(|a| !a.is_pads()) {
                        tick_name(ui, &mut a.automix, &a.name, room);
                    }
                    if self.draft.audio.is_empty() {
                        hint(ui, "No audio inputs yet.");
                    }
                });
                ui.end_row();
            });
            if self.draft.mix.automix && mixed.len() == 1 {
                hint(ui, "Tick at least two mics: with one there's nothing to share.");
            }
            hint(ui, "Only the mixes change: each mic's own WAV file is recorded as it was, so you can still mix it yourself afterwards.");
        });

        let ducked: Vec<String> = self.draft.audio.iter().filter(|a| a.duck).map(|a| a.name.clone()).collect();
        let state = if !self.draft.mix.ducking { "off".to_string() } else if ducked.is_empty() { "on, nothing ticked".to_string() } else { format!("{} under voices", ducked.join(", ")) };
        let open = self.draft.mix.ducking;
        part(ui, "mix_duck", "Ducking", &state, open, |ui| {
            let ducking = self.draft.mix.ducking;
            egui::Grid::new("ducking").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                label(ui, "Ducking");
                ui.tick_box(&mut self.draft.mix.ducking, "turn music, pads and ambience down while people talk");
                ui.end_row();
                if ducking {
                    let m = &mut self.draft.mix;
                    label(ui, "Turn down by");
                    ui.add(egui::Slider::new(&mut m.duck_db, -40.0..=-3.0).suffix(" dB"));
                    ui.end_row();
                    label(ui, "When a voice is above");
                    ui.add(egui::Slider::new(&mut m.duck_threshold_db, -60.0..=-10.0).suffix(" dB")).on_hover_text("The level in dBFS (decibels full scale) a voice has to be above to count");
                    ui.end_row();
                    label(ui, "Back up after");
                    ui.add(egui::DragValue::new(&mut m.duck_release_ms).range(100..=5000).speed(10).suffix(" ms of quiet"));
                    ui.end_row();
                    label(ui, "These go down");
                    tick_names(ui, |ui, room| {
                        for a in self.draft.audio.iter_mut() {
                            tick_name(ui, &mut a.duck, &a.name, room);
                        }
                        if self.draft.audio.is_empty() {
                            hint(ui, "No audio inputs yet.");
                        }
                    });
                    ui.end_row();
                }
            });
        });
    }

    /// The inputs as a mixer: each one's meter, level and ON, as the AUDIO
    /// strip on the desk has them (the same meter and the same −60 to +12
    /// dB range), with the rest of its settings a click away.
    fn levels(&mut self, ui: &mut egui::Ui, info: &SettingsContext) {
        if self.draft.audio.is_empty() {
            row(ui, |ui| {
                ui.label(RichText::new("No microphones or other inputs yet.").color(TEXT_DIM()));
                if ui.link("Add one in Sound › Inputs").clicked() {
                    self.pending = Some(SettingsAction::Go("sound/inputs/inputs"));
                }
            });
            return;
        }
        let talk_mic = self.draft.mix.talkback_input.trim().to_string();
        let guests_hear = self.draft.mix.talkback_to_guests;
        let mut edit = None;
        let meter_w = if stacked_page() { 80.0 } else { 180.0 };
        wide_table(ui, "levels", |ui| egui::Grid::new("levels").num_columns(5).spacing(TABLE_GAP).show(ui, |ui| {
            for h in ["Input", "Level", "Fader", "On", ""] {
                column_head(ui, h);
            }
            ui.end_row();
            for (i, a) in self.draft.audio.iter_mut().enumerate() {
                ui.allocate_ui_with_layout(box_size(ui, 150.0), Layout::left_to_right(Align::Center), |ui| {
                    ui.set_min_width(150.0);
                    ui.add(egui::Label::new(RichText::new(&a.name).strong()).truncate());
                });
                let (rect, _) = ui.allocate_exact_size(vec2(meter_w, 10.0), egui::Sense::hover());
                match input_level(&self.original, &info.input_meters, a.uid) {
                    Some(db) => paint_level(ui, rect, db),
                    None => {
                        ui.painter().text(rect.left_center(), egui::Align2::LEFT_CENTER, if running_input(&self.original, a.uid).is_some() { "not open" } else { "Apply (below) to hear it" }, egui::FontId::proportional(TEXT_SMALL), TEXT_DIM());
                    }
                }
                gain_slider(ui, &mut a.gain_db);
                let on = a.in_program;
                // (The talkback mic isn't in the mixes, ON or OFF.)
                let talk = !talk_mic.is_empty() && a.name.trim().eq_ignore_ascii_case(&talk_mic);
                let lit = on && !talk;
                let b = egui::Button::new(RichText::new(if on { "ON" } else { "OFF" }).strong().size(TEXT_BODY).color(if lit { Color32::BLACK } else if talk { TEXT_DIM() } else { TEXT_STRONG() }))
                    .fill(if lit { GREEN_BRIGHT() } else if talk { RAISED() } else { OFF() })
                    .min_size(vec2(48.0, BUTTON_SMALL));
                let tip = if talk { crate::ui::talkback_mic(guests_hear) } else if on { "Heard in the mixes: click to turn it off" } else { "Off: not heard in the mixes. Click to turn it on" };
                ui.horizontal(|ui| {
                    if ui.add(b).on_hover_text(tip).clicked() {
                        a.in_program = !on;
                    }
                    if talk {
                        ui.label(RichText::new("TB").strong().size(TEXT_BODY).color(AMBER())).on_hover_text(tip);
                    }
                });
                if ui.button("Set up ›").on_hover_text("Its device, channels, lip sync and voice processing, in Sound › Inputs").clicked() {
                    edit = Some(i);
                }
                ui.end_row();
            }
        }));
        if let Some(i) = edit {
            self.sel_audio = i;
            self.sel_audio_picked = true;
            self.pending = Some(SettingsAction::Go("sound/inputs/inputs"));
        }
    }

    /// Sound › Other › Headphones & talkback.
    fn phones(&mut self, ui: &mut egui::Ui, info: &SettingsContext) {
        title(ui, "Headphones & talkback", "What you and the presenters hear, and talking to them.");
        let outputs = self.outputs.clone();
        let inputs: Vec<String> = self.draft.audio.iter().map(|a| a.name.clone()).collect();
        let m = &mut self.draft.mix;
        let state = if m.monitor_device.is_empty() { "off".to_string() } else { format!("{} · {}", if m.monitor_device == "default" { "system output" } else { &m.monitor_device }, match m.monitor_source.as_str() {
            "stream" => "the stream mix".to_string(),
            "program" | "" => "the recording mix".to_string(),
            other => format!("{other} solo"),
        }) };
        part(ui, "mix_phones", "Headphones", &state, true, |ui| {
            egui::Grid::new("monitor").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                label(ui, "Output");
                let shown = match m.monitor_device.as_str() { "" => "Off", "default" => "System output", d => d }.to_string();
                egui::ComboBox::from_id_salt("monitor_device").selected_text(shown).width(fit(ui, 300.0)).show_ui(ui, |ui| {
                    ui.selectable_value(&mut m.monitor_device, String::new(), "Off");
                    ui.selectable_value(&mut m.monitor_device, "default".to_string(), "System output");
                    for d in &outputs {
                        ui.selectable_value(&mut m.monitor_device, d.name.clone(), &d.name).on_hover_text(&d.summary);
                    }
                });
                ui.end_row();
                if m.monitor_device == "default" {
                    ui.label("");
                    hint(ui, SYSTEM_OUTPUT_NOTE);
                    ui.end_row();
                }
                label(ui, "Listen to");
                let label_of = |s: &str| match s {
                    "stream" => "The stream mix".to_string(),
                    "program" | "" => "The recording mix".to_string(),
                    other => format!("{other} (solo)"),
                };
                egui::ComboBox::from_id_salt("monitor_source").selected_text(label_of(&m.monitor_source)).width(fit(ui, 300.0)).show_ui(ui, |ui| {
                    ui.selectable_value(&mut m.monitor_source, "program".to_string(), "The recording mix");
                    ui.selectable_value(&mut m.monitor_source, "stream".to_string(), "The stream mix");
                    for a in &inputs {
                        ui.selectable_value(&mut m.monitor_source, a.clone(), format!("{a} (solo)"));
                    }
                });
                ui.end_row();
                label(ui, "Volume");
                ui.add(egui::Slider::new(&mut m.monitor_volume_db, -40.0..=12.0).suffix(" dB"));
                ui.end_row();
            });
            if !cfg!(any(target_os = "macos", windows)) {
                hint(ui, "Headphone output needs macOS or Windows.");
            }
        });

        let m = &mut self.draft.mix;
        let state = if m.talkback_input.is_empty() { "no mic chosen".to_string() } else { format!("on {}", m.talkback_input) };
        part(ui, "mix_talk", "Talkback", &state, true, |ui| {
            egui::Grid::new("talkback").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                label(ui, "Your mic");
                let shown = if m.talkback_input.is_empty() { "none".to_string() } else { m.talkback_input.clone() };
                dropdown(ui, "tb_input", &shown, 240.0, 400.0, |ui| {
                    ui.selectable_value(&mut m.talkback_input, String::new(), "none");
                    for n in &inputs {
                        ui.selectable_value(&mut m.talkback_input, n.clone(), n);
                    }
                });
                ui.end_row();
                // A mic that's on in the show goes quiet there the moment
                // it's picked: said here, where it's picked.
                if let Some(a) = talkback_warning(&m.talkback_input, &self.draft.audio) {
                    ui.label("");
                    ui.add(egui::Label::new(RichText::new(a).size(TEXT_BODY).color(AMBER())).wrap());
                    ui.end_row();
                }
                label(ui, "While talking back");
                ui.add(egui::Slider::new(&mut m.talkback_dim_db, -40.0..=0.0).suffix(" dB").text("dim the rest"));
                ui.end_row();
                label(ui, "Guests hear it");
                ui.tick_box(&mut m.talkback_to_guests, "remote guests too");
                ui.end_row();
            });
            let hears = if m.talkback_to_guests { "Remote guests hear you, and so do outputs with Talkback ticked" } else { "Only outputs with Talkback ticked hear you" };
            // The key as it's set now (numbers audit #22).
            hint(ui, &match info.talkback_key.as_str() {
                "" => format!("To talk, hold TALK in the Sound pads panel on the Show screen, a Stream Deck Talkback key or TALK on the phone. {hears}: it's never in the recording's or the stream's mix. If this mic records its own WAV (or its own track, before the fader), what you say is saved there."),
                k => format!("To talk, hold TALK in the Sound pads panel on the Show screen, or hold {k}, a Stream Deck Talkback key or TALK on the phone. {hears}: it's never in the recording's or the stream's mix. If this mic records its own WAV (or its own track, before the fader), what you say is saved there."),
            });
        });

        let n_out = self.draft.mix.outputs.len();
        let state = match n_out {
            0 => "none".to_string(),
            _ => self.draft.mix.outputs.iter().map(|o| o.name.clone()).collect::<Vec<_>>().join(", "),
        };
        part(ui, "mix_outs", "More outputs", &state, n_out > 0, |ui| {
            hint(ui, "Presenters' headphones, or a return feed for a caller, with their own voice left out, so they don't hear themselves.");
            ui.add_space(4.0);
            let mut remove = None;
            for i in 0..n_out {
                let o = &mut self.draft.mix.outputs[i];
                egui::Frame::new().fill(RAISED()).corner_radius(CORNER).inner_margin(CARD).show(ui, |ui| {
                    on_card(ui);
                    egui::Grid::new(("out", i)).num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                        label(ui, "Name");
                        row(ui, |ui| {
                            ui.add(egui::TextEdit::singleline(&mut o.name).desired_width(200.0));
                            if ui.button("Remove").clicked() {
                                remove = Some(i);
                            }
                        });
                        ui.end_row();
                        label(ui, "Device");
                        let shown = if o.device.is_empty() || o.device == "default" { "System output".to_string() } else { o.device.clone() };
                        let devs = &outputs;
                        egui::ComboBox::from_id_salt(("out_dev", i)).selected_text(shown).width(fit(ui, 300.0)).show_ui(ui, |ui| {
                            ui.selectable_value(&mut o.device, "default".to_string(), "System output");
                            for d in devs {
                                ui.selectable_value(&mut o.device, d.name.clone(), &d.name).on_hover_text(&d.summary);
                            }
                        });
                        ui.end_row();
                        if o.device.is_empty() || o.device == "default" {
                            ui.label("");
                            hint(ui, SYSTEM_OUTPUT_NOTE);
                            ui.end_row();
                        }
                        label(ui, "Channels");
                        row(ui, |ui| {
                            let max = devs.iter().find(|d| d.name == o.device).map(|d| d.max_channels.max(2)).unwrap_or(2).max(o.right).max(2);
                            let mut pair = (o.left.max(1) - 1) / 2;
                            egui::ComboBox::from_id_salt(("out_ch", i)).selected_text(format!("{} and {}", o.left, o.right)).show_ui(ui, |ui| {
                                for p in 0..max.div_ceil(2) {
                                    ui.selectable_value(&mut pair, p, format!("{} and {}", p * 2 + 1, p * 2 + 2));
                                }
                            });
                            o.left = pair * 2 + 1;
                            o.right = pair * 2 + 2;
                            or_below(ui);
                            ui.add(egui::Slider::new(&mut o.volume_db, -40.0..=12.0).suffix(" dB").text("volume"));
                        });
                        ui.end_row();
                        label(ui, "Mix");
                        row(ui, |ui| {
                            ui.selectable_value(&mut o.mix, "recording".to_string(), "the recording mix");
                            ui.selectable_value(&mut o.mix, "stream".to_string(), "the stream mix");
                        });
                        ui.end_row();
                        label(ui, "Leave out");
                        tick_names(ui, |ui, room| {
                            for n in &inputs {
                                let mut out = o.minus.iter().any(|m| m.eq_ignore_ascii_case(n));
                                if tick_name(ui, &mut out, n, room).changed() {
                                    o.minus.retain(|m| !m.eq_ignore_ascii_case(n));
                                    if out {
                                        o.minus.push(n.clone());
                                    }
                                }
                            }
                        });
                        ui.end_row();
                        label(ui, "Talkback");
                        ui.tick_box(&mut o.talkback, "heard here");
                        ui.end_row();
                    });
                });
                ui.add_space(6.0);
            }
            if let Some(i) = remove {
                self.draft.mix.outputs.remove(i);
            }
            row(ui, |ui| {
                if ui.button("＋ Headphones").clicked() {
                    let name = unique(self.draft.mix.outputs.iter().map(|o| o.name.clone()).collect(), "Presenter headphones");
                    self.draft.mix.outputs.push(crate::config::AudioOutput { name, ..Default::default() });
                }
                if ui.button("＋ Caller's own mix").on_hover_text("A mix with the caller's own voice left out (a mix-minus), so they don't hear themselves").clicked() {
                    let name = unique(self.draft.mix.outputs.iter().map(|o| o.name.clone()).collect(), "Caller return");
                    self.draft.mix.outputs.push(crate::config::AudioOutput { name, talkback: false, ..Default::default() });
                }
            });
            if !cfg!(any(target_os = "macos", windows)) {
                hint(ui, "Outputs need macOS or Windows.");
            }
        });
    }
}

/// Said under an output that's on System output, where it's chosen.
const SYSTEM_OUTPUT_NOTE: &str = "This follows the computer: if headphones are unplugged, the sound can move to its speakers, and any mics in the room hear it. With mics on, choose the headphones by name. (In a laptop's own socket they can share one name with its speakers: then Cutaway can't tell when they're unplugged.)";

/// The warning for picking `name` as the talkback mic, when it's an input
/// that's on in the show.
fn talkback_warning(name: &str, inputs: &[AudioConfig]) -> Option<String> {
    let name = name.trim();
    let a = inputs.iter().find(|a| !name.is_empty() && a.name.trim().eq_ignore_ascii_case(name))?;
    (a.in_program && (a.to_recording || a.to_stream)).then(|| format!("⚠ {} is now left out of the recording, the stream and what guests hear, all the time, even though it's ON: it's only heard while you hold TALK. If you present with this mic, pick a separate one for talkback.", a.name.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Who hears the talkback mic is said as it is: guests too, once "Guests
    /// hear it" is ticked.
    #[test]
    fn talkback_says_who_hears_it() {
        let ctx = egui::Context::default();
        let hint = |guests: bool, key: &str| {
            let mut cfg = crate::config::Config::default();
            cfg.mix.talkback_to_guests = guests;
            let mut win = SettingsUi::new(cfg);
            let mut info = crate::settings::tests::ctx(false);
            info.talkback_key = key.into();
            // (Wide enough for it to be one line.)
            let page = crate::settings::tests::words(&ctx, vec2(9000.0, 3000.0), |ui| win.phones(ui, &info));
            page.into_iter().map(|(t, _)| t).find(|t| t.starts_with("To talk, hold TALK")).expect("the hint")
        };
        for key in ["", "B"] {
            let (off, on) = (hint(false, key), hint(true, key));
            assert!(off.contains("Only outputs with Talkback ticked hear you") && !off.contains("guests"), "{off}");
            assert!(on.contains("Remote guests hear you") && !on.contains("Only outputs"), "{on}");
        }
        assert!(crate::ui::talkback_mic(false).contains("what guests hear") && crate::ui::talkback_mic(true).contains("remote guests hear it"));
    }

    /// Choosing System output says, right there, what unplugging can do. A
    /// device chosen by name doesn't get the note.
    #[test]
    fn system_output_says_the_sound_can_move_to_the_speakers() {
        let ctx = egui::Context::default();
        let notes = |phones: &str, output: &str| {
            let mut cfg = crate::config::Config::default();
            cfg.mix.monitor_device = phones.into();
            cfg.mix.outputs = vec![crate::config::AudioOutput { device: output.into(), ..Default::default() }];
            let mut win = SettingsUi::new(cfg);
            let info = crate::settings::tests::ctx(false);
            let page = crate::settings::tests::words(&ctx, vec2(900.0, 3000.0), |ui| win.phones(ui, &info));
            page.iter().filter(|(t, _)| t.starts_with("This follows the computer")).count()
        };
        assert_eq!(notes("default", "Desk phones"), 1);
        assert_eq!(notes("Desk phones", "default"), 1);
        assert_eq!(notes("Desk phones", "Desk phones"), 0);
        assert_eq!(notes("", "Desk phones"), 0, "off");
    }

    /// Picking a mic that's on in the show for talkback warns that it leaves
    /// the show; one that's off, or none, doesn't.
    #[test]
    fn picking_a_show_mic_for_talkback_warns() {
        let mic = |name: &str, on| AudioConfig { name: name.into(), in_program: on, ..Default::default() };
        let mics = [mic("Host mic", true), mic("Desk mic", false)];
        let w = talkback_warning(" host MIC ", &mics).unwrap();
        assert!(w.contains("Host mic is now left out of the recording, the stream"), "{w}");
        assert_eq!(talkback_warning("Desk mic", &mics), None);
        assert_eq!(talkback_warning("", &mics), None);
        assert_eq!(talkback_warning("Gone", &mics), None);
    }
}
