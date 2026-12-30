//! More › Show tools › Viewer comments.

use super::*;

impl SettingsUi {
    pub(super) fn comments(&mut self, ui: &mut egui::Ui) {
        title(ui, "Viewer comments", "Read your stream's chat on the Show screen, and put a comment on screen with a click (or comment:next). Comments are only read, never posted.");
        let c = &mut self.draft.comments;
        egui::Grid::new("comments").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
            label(ui, "Twitch channel");
            ui.add(egui::TextEdit::singleline(&mut c.twitch_channel).desired_width(200.0).hint_text("yourchannel"));
            ui.end_row();
            label(ui, "YouTube stream");
            ui.add(egui::TextEdit::singleline(&mut c.youtube).desired_width(360.0).hint_text("https://www.youtube.com/watch?v=… or /live/…"));
            ui.end_row();
        });
        // (The key itself is in the card on Record & stream › Upload.)
        let mut to_card = false;
        ui.horizontal_wrapped(|ui| {
            let (has_key, wanted) = (!c.youtube_api_key.trim().is_empty(), !c.youtube.trim().is_empty());
            let (color, text) = match (has_key, wanted) {
                (true, _) => (GREEN(), "✓ YouTube API key added"),
                (false, true) => (AMBER(), "⚠ Reading YouTube chat needs a YouTube API key (free)."),
                (false, false) => (TEXT_DIM(), "Reading YouTube chat also needs a YouTube API key (free)."),
            };
            ui.label(RichText::new(text).color(color));
            to_card = ui.link(if has_key { "Change in Record & stream › Upload ›" } else { "Set up in Record & stream › Upload ›" }).clicked();
        });
        if !c.youtube.trim().is_empty() && crate::net::chat::youtube_video_id(&c.youtube).is_none() {
            ui.label(RichText::new("⚠ That doesn't look like a YouTube video or stream address.").color(AMBER()));
        }
        ui.add_space(12.0);
        subtitle(ui, "On screen");
        egui::Grid::new("comment_style").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
            label(ui, "Position");
            row(ui, |ui| {
                ui.add(fine_percent(&mut c.x, 0.0..=1.0).text("across"));
                or_below(ui);
                ui.add(fine_percent(&mut c.y, 0.0..=1.0).text(if c.y_is_bottom { "down, to its lower edge" } else { "down" }));
            });
            ui.end_row();
            label(ui, "Width");
            ui.add(percent(&mut c.width, 0.15..=0.9, " of the picture"));
            ui.end_row();
            label(ui, "Colours");
            row(ui, |ui| {
                for (txt, value, fallback) in [("text", &mut c.text_color, [255u8, 255, 255]), ("box", &mut c.box_color, [27, 31, 42])] {
                    let mut rgb = crate::config::parse_color(value).map(|v| [(v >> 16) as u8, (v >> 8) as u8, v as u8]).unwrap_or(fallback);
                    if ui.color_edit_button_srgb(&mut rgb).changed() {
                        *value = format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
                    }
                    ui.label(txt);
                }
                or_below(ui);
                ui.add(fine_percent(&mut c.box_opacity, 0.0..=1.0).text("box opacity"));
            });
            ui.end_row();
            label(ui, "Fade");
            ui.add(egui::DragValue::new(&mut c.fade_ms).range(0..=3000).speed(10).suffix(" ms"));
            ui.end_row();
            label(ui, "Hide after");
            row(ui, |ui| {
                ui.add(egui::DragValue::new(&mut c.hide_after_s).range(0..=600).suffix(" s"));
                hint(ui, if c.hide_after_s == 0 { "0 = stays until hidden" } else { "then it hides by itself" });
            });
            ui.end_row();
        });
        if to_card {
            self.show_google_card("YouTube API key");
        }
    }
}
