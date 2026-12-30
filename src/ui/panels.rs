//! Main-window panels for the show's extras: the rundown, sound pads,
//! Syrinscape and talkback, and the presenters' clocks on the second screen.

use crate::util::LockExt;
use super::theme::*;
use super::App;
use crate::config::{parse_color, ClockKind, GraphicKind, SyrinKind};
use crate::control::rundown::RundownCmd;
use crate::control::{Action, TimerCmd};
use crate::settings::Section;
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, RichText, Sense, Stroke, StrokeKind};
use std::time::{Duration, Instant};

/// "4:59", or "-0:12" when over.
/// What's carried while a panel's heading is dragged.
pub(super) struct PanelDrag(pub &'static str);

/// A note to a remote guest being written, under their row in the Guests panel.
#[derive(Default)]
pub(super) struct NoteBox {
    /// Their link's id.
    id: String,
    text: String,
    /// To every guest who's on, not only this one.
    all: bool,
    /// The cursor goes in it (when it's just opened).
    fresh: bool,
    /// When it was opened.
    since: Option<Instant>,
}

/// Notes to a guest that go with one click.
const READY_NOTES: &[&str] = &["On in 2 minutes", "You're muted", "Wrap up"];

pub(super) fn left_text(elapsed: f64, planned: f64) -> (String, bool) {
    use crate::engine::timers::fmt_span;
    if planned <= 0.0 {
        (fmt_span(Duration::from_secs_f64(elapsed), false), false)
    } else if elapsed <= planned {
        (fmt_span(Duration::from_secs_f64(planned - elapsed), true), false)
    } else {
        (format!("-{}", fmt_span(Duration::from_secs_f64(elapsed - planned), false)), true)
    }
}

/// (The show's own colour, not the look's.)
fn color_of(s: &str, fallback: u32) -> Color32 {
    let c = parse_color(s).unwrap_or(fallback);
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

impl App {
    /// A panel's heading in the column on the right: click its ▾ or its
    /// name to fold the panel away (or open it again), drag it by its ⠿
    /// dots onto another heading to move it there (not while recording or
    /// live, so a slip can't rearrange the column mid-show). It lights up
    /// under the pointer, and shows a quiet "Set up ›" link then (the
    /// column's ⋯ has them all, too). False while the panel is folded.
    pub(super) fn section_heading(&mut self, ui: &mut egui::Ui, panel: &'static str, text: &str, section: Section) -> bool {
        let folded = self.panel_folded(panel);
        let busy = self.engine.as_ref().is_some_and(|e| e.is_recording() || e.is_streaming());
        let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
        // The grip: the only place a drag starts.
        let grip = Rect::from_min_size(rect.min, vec2(16.0, rect.height()));
        let g = ui.interact(grip, r.id.with("grip"), if busy { Sense::hover() } else { Sense::drag() });
        let dragging = g.dragged();
        let lit = ui.rect_contains_pointer(rect) || dragging;
        let p = ui.painter();
        if lit {
            p.rect_filled(rect, 4.0, RAISED());
        }
        // Two rows of three dots, the usual "drag me" sign (faint mid-show,
        // when they don't move anything).
        let dot = if busy { LINE() } else if lit { TEXT_DIM() } else { LINE() };
        for row in -1..=1 {
            for col in 0..2 {
                p.circle_filled(pos2(grip.left() + 6.0 + col as f32 * 4.0, grip.center().y + row as f32 * 4.0), 1.2, dot);
            }
        }
        let cy = rect.center().y;
        p.text(pos2(rect.left() + 20.0, cy), Align2::LEFT_CENTER, if folded { "▸" } else { "▾" }, FontId::proportional(TEXT_SMALL), TEXT_DIM());
        let name = p.text(pos2(rect.left() + 32.0, cy), Align2::LEFT_CENTER, text, FontId::proportional(TEXT_SMALL), if lit { TEXT_STRONG() } else { TEXT_DIM() });
        // Folding: the arrow and the name only (not the whole row).
        let fold_zone = Rect::from_min_max(pos2(rect.left() + 16.0, rect.top()), pos2(name.right() + 6.0, rect.bottom()));
        let on_fold = |q: egui::Pos2| fold_zone.contains(q);
        let mut set_up = false;
        if lit && !dragging {
            let link = Rect::from_min_max(pos2(rect.right() - 64.0, rect.top()), rect.right_bottom());
            let l = ui.put(link, egui::Button::new(RichText::new("Set up ›").size(TEXT_SMALL).color(ACCENT())).frame(false));
            set_up = l.on_hover_text(format!("Open {text} in its page")).clicked();
        }
        let hover = ui.ctx().pointer_hover_pos();
        if dragging {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if g.hovered() && !busy {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        } else if r.hovered() && hover.is_some_and(on_fold) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if !busy {
            g.dnd_set_drag_payload(PanelDrag(panel));
        }
        let fold_tip = if folded { "Click ▸ or the name to open it" } else { "Click ▾ or the name to fold it away" };
        let move_tip = if busy { "Panels stay put while you're recording or live" } else { "Drag the ⠿ dots to move it (or ⋯ › Arrange panels)" };
        g.on_hover_text(move_tip);
        let r = r.on_hover_text(format!("{fold_tip}. {move_tip}."));
        if r.clicked() && r.interact_pointer_pos().is_some_and(on_fold) {
            self.cfg.ui.set_folded(panel, !folded);
            self.cfg_dirty = true;
        }
        if set_up && panel == "ptz" {
            self.go(super::column::PTZ_SETUP);
        } else if set_up {
            self.open_page(section, None);
        }
        // Dropping another panel's heading here puts that panel above this one.
        if let Some(d) = r.dnd_hover_payload::<PanelDrag>() {
            if d.0 != panel {
                ui.painter().hline(rect.x_range(), rect.top() - 2.0, Stroke::new(2.0, ACCENT()));
            }
        }
        if let Some(d) = r.dnd_release_payload::<PanelDrag>() {
            if d.0 != panel && !busy {
                self.cfg.ui.move_panel(d.0, Some(panel));
                self.cfg_dirty = true;
            }
        }
        !folded
    }

    pub(super) fn act(&mut self, a: Action) {
        if let Err(e) = self.run_action(a) {
            self.toast(e, true);
        }
    }

    /// Where the show is in its running order, and buttons to move on.
    pub(super) fn rundown_panel(&mut self, ui: &mut egui::Ui) {
        if self.cfg.rundown.segments.is_empty() {
            return;
        }
        ui.add_space(4.0);
        if !self.section_heading(ui, "rundown", "RUNDOWN", Section::Rundown) {
            return;
        }
        let segs = self.cfg.rundown.segments.clone();
        let st = self.rundown.status(&segs);
        let mut cmd = None;
        egui::Frame::new().fill(RAISED()).corner_radius(6.0).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            match st.index {
                Some(i) => {
                    let (left, over) = left_text(st.elapsed, st.planned);
                    // (The time first, from the right: the name gets what's left.)
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new(left).monospace().size(TEXT_TITLE).strong().color(if over { ERROR() } else { TEXT_STRONG() }));
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                // (Taken out of the list while it runs: it has no number.)
                                if !st.removed {
                                    ui.label(RichText::new(format!("{}/{}", i + 1, st.count)).color(TEXT_DIM()).monospace());
                                }
                                ui.add(egui::Label::new(RichText::new(&st.name).strong().size(TEXT_HEADING).color(TEXT_STRONG())).truncate());
                            });
                        });
                    });
                    if st.planned > 0.0 {
                        let f = (st.elapsed / st.planned).min(1.0) as f32;
                        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 4.0), Sense::hover());
                        ui.painter().rect_filled(r, 2.0, LINE());
                        ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(r.width() * f, r.height())), 2.0, if f >= 1.0 { ERROR() } else if f > 0.85 { AMBER() } else { GREEN() });
                    }
                    ui.horizontal(|ui| {
                        let next = st.next.clone().map(|n| format!("Next: {n}")).unwrap_or_else(|| "Last segment".into());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let d = st.drift.round() as i64;
                            let (text, color) = if d.abs() < 5 {
                                ("on time".to_string(), GREEN())
                            } else if d > 0 {
                                (format!("{} over", crate::engine::timers::fmt_span(Duration::from_secs(d as u64), false)), AMBER())
                            } else {
                                (format!("{} under", crate::engine::timers::fmt_span(Duration::from_secs((-d) as u64), false)), TEXT_DIM())
                            };
                            ui.label(RichText::new(text).color(color).size(TEXT_BODY)).on_hover_text(format!("Show running {}", crate::engine::timers::fmt_span(Duration::from_secs_f64(st.show), false)));
                            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                                ui.add(egui::Label::new(RichText::new(next).color(TEXT_DIM()).size(TEXT_BODY)).truncate());
                            });
                        });
                    });
                    if let Some(notes) = Some(st.notes.trim().to_string()).filter(|n| !n.is_empty()) {
                        ui.add(egui::Label::new(RichText::new(notes).color(TEXT_LABEL()).size(TEXT_BODY)).wrap());
                    }
                    ui.ctx().request_repaint_after(Duration::from_millis(250));
                }
                None => {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("{} segments, {}", st.count, crate::engine::timers::fmt_span(Duration::from_secs(crate::control::rundown::planned_total(&segs)), false))).color(TEXT_DIM()));
                    });
                    ui.label(RichText::new(format!("First: {}", segs[0].name)).color(TEXT_STRONG()));
                }
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let running = st.index.is_some();
                if ui.add_enabled(running && st.index != Some(0), egui::Button::new("◀")).on_hover_text(format!("Previous segment{}", self.key_hint(crate::control::shortcuts::Builtin::PreviousSegment))).clicked() {
                    cmd = Some(RundownCmd::Previous);
                }
                let next_text = if running { "Next ▶" } else { "Start ▶" };
                let can_next = !running || st.next.is_some();
                if ui.add_enabled(can_next, egui::Button::new(RichText::new(next_text).strong().color(if can_next { Color32::WHITE } else { TEXT_STRONG() })).fill(if can_next { ACCENT_FILL() } else { RAISED() }).min_size(vec2(84.0, 0.0))).on_hover_text(format!("Next segment{}", self.key_hint(crate::control::shortcuts::Builtin::NextSegment))).clicked() {
                    cmd = Some(RundownCmd::Next);
                }
                if ui.add_enabled(running, egui::Button::new("■")).on_hover_text("Stop the rundown").clicked() {
                    cmd = Some(RundownCmd::Stop);
                }
                ui.menu_button("Go to ▾", |ui| {
                    for (i, s) in segs.iter().enumerate() {
                        let text = format!("{}. {}", i + 1, s.name);
                        if ui.selectable_label(st.index == Some(i) && !st.removed, text).clicked() {
                            cmd = Some(RundownCmd::Go(crate::control::Target::Index(i)));
                            ui.close();
                        }
                    }
                });
            });
        });
        if let Some(c) = cmd {
            self.act(Action::Rundown(c));
        }
    }

    /// Remote guests: who's on, and their links.
    pub(super) fn guests_panel(&mut self, ui: &mut egui::Ui) {
        let hub = crate::engine::guests::hub();
        let guests = hub.guests();
        if guests.is_empty() || !self.cfg.guests.enabled {
            return;
        }
        ui.add_space(4.0);
        let phones = guests.iter().filter(|g| g.camera).count();
        let heading = if phones == 0 { "GUESTS" } else if phones == guests.len() { "PHONE CAMERAS" } else { "GUESTS & PHONES" };
        if !self.section_heading(ui, "guests", heading, Section::Guests) {
            return;
        }
        let reach = hub.reach();
        match &reach {
            crate::net::tunnel::TunnelState::Up(_) => {}
            crate::net::tunnel::TunnelState::Starting(s) => {
                ui.label(RichText::new(s).color(TEXT_DIM()).size(TEXT_BODY));
                ui.ctx().request_repaint_after(Duration::from_millis(500));
            }
            crate::net::tunnel::TunnelState::Failed(e) => {
                ui.label(RichText::new(format!("⚠ {e}")).color(AMBER()).size(TEXT_BODY));
            }
            crate::net::tunnel::TunnelState::Off => {}
            crate::net::tunnel::TunnelState::NeedsYou(what, url) => {
                ui.label(RichText::new(format!("⚠ {what}")).color(AMBER()).size(TEXT_BODY));
                ui.hyperlink_to(RichText::new("Allow it on Tailscale's site").size(TEXT_BODY), url);
                ui.ctx().request_repaint_after(Duration::from_millis(500));
            }
        }
        let mut kick = None;
        let mut kick_hint = None;
        let mut copied = None;
        let mut qr = None;
        // Notes go to people: not to a phone camera or a shared screen.
        let people: Vec<(String, String)> = guests
            .iter()
            .filter(|g| g.since.is_some() && !g.camera && !g.screen)
            .map(|g| (g.id.clone(), if g.guest_name.is_empty() { g.source.clone() } else { g.guest_name.clone() }))
            .collect();
        for g in &guests {
            let person = people.iter().find(|p| p.0 == g.id);
            ui.horizontal(|ui| {
                let (dot, color) = if g.connected { ("●", GREEN()) } else if g.connecting { ("●", AMBER()) } else { ("○", TEXT_DIM()) };
                ui.label(RichText::new(dot).color(color));
                let mut detail = if g.dropped {
                    if g.screen || g.guest_name.is_empty() { "reconnecting…".to_string() } else { format!("{} reconnecting…", g.guest_name) }
                } else if g.screen {
                    if g.connected { "sharing" } else if g.connecting { "starting…" } else { "not sharing" }.to_string()
                } else if g.connected && g.camera {
                    "phone on".to_string()
                } else if g.connected {
                    let t = g.since.map(|s| crate::engine::timers::fmt_span(s.elapsed(), false)).unwrap_or_default();
                    format!("{} {t}{}", if g.guest_name.is_empty() { "on".to_string() } else { g.guest_name.clone() }, if g.voice { " · voice" } else { "" })
                } else if g.connecting {
                    if g.camera { "connecting…" } else { "joining…" }.into()
                } else if g.camera {
                    "no phone yet".into()
                } else {
                    "waiting".into()
                };
                if let Some(b) = &g.backup {
                    let mb = format!("{:.0} MB", b.bytes as f64 / 1e6);
                    detail.push_str(&if b.done { format!(" · backup ✓ {mb}") } else if b.recording { format!(" · backup {mb}") } else { format!(" · backup coming {mb}") });
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if g.connected || g.connecting {
                        let tip = if g.screen { "Stop their screen share" } else if g.camera { "Disconnect the phone" } else { "Disconnect them" };
                        // A one-second hold: a slip beside Copy link mustn't
                        // drop a guest's call mid-show (they'd have to rejoin).
                        let (r, step) = super::hold::hold_button(ui, egui::Button::new("✕").small(), super::REC_HOLD_SECS, HOLD_FILL());
                        r.on_hover_text(format!("{tip}: hold for a second"));
                        match step {
                            super::hold::HoldStep::Done => kick = Some(g.id.clone()),
                            super::hold::HoldStep::LetGo => {
                                let who = if g.guest_name.is_empty() { g.source.clone() } else { g.guest_name.clone() };
                                kick_hint = Some(if g.screen { format!("Hold ✕ for a second to stop {who}'s screen share") } else { format!("Hold ✕ for a second to disconnect {who}") });
                            }
                            _ => {}
                        }
                    }
                    // (A screen is shared from the guest's own link.)
                    if let Some(link) = hub.link(&g.id).filter(|_| !g.screen) {
                        if g.camera {
                            if ui.small_button("QR").on_hover_text("Show the code to scan with the phone").clicked() {
                                qr = Some(g.id.clone());
                            }
                        } else if ui.small_button("Copy link").on_hover_text(&link).clicked() {
                            ui.ctx().copy_text(link);
                            copied = Some(g.source.clone());
                        }
                    }
                    if let Some((id, who)) = person {
                        let open = self.guest_note.as_ref().is_some_and(|n| n.id == *id);
                        if ui.add(egui::Button::new("✉").small().selected(open)).on_hover_text(format!("Write {who} a note: it pops up on their page")).clicked() {
                            self.guest_note = (!open).then(|| NoteBox { id: id.clone(), fresh: true, since: Some(Instant::now()), ..Default::default() });
                        }
                    }
                    // Who it is gets what's left beside the buttons.
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        // (The bars keep their place after a long name, and
                        // how they're doing keeps up to half the row.)
                        let gap = ui.spacing().item_spacing.x;
                        let bars = if g.link.is_some() { 16.0 + gap } else { 0.0 };
                        let state = ui.painter().layout_no_wrap(detail.clone(), FontId::proportional(TEXT_BODY), TEXT_DIM()).size().x + gap;
                        ui.scope(|ui| {
                            ui.set_max_width((ui.available_width() - bars - state.min(ui.available_width() * 0.5)).max(24.0));
                            ui.add(egui::Label::new(RichText::new(&g.source).strong()).truncate());
                        });
                        if let Some((q, note)) = &g.link {
                            let (rect, r) = ui.allocate_exact_size(vec2(16.0, 12.0), Sense::hover());
                            super::waiting::link_bars(ui.painter(), rect, *q);
                            let word = match q {
                                crate::engine::guests::LinkQuality::Good => "Connection good".to_string(),
                                crate::engine::guests::LinkQuality::Weak => format!("Weak connection: {note}"),
                                crate::engine::guests::LinkQuality::Poor => format!("Poor connection: {note}. Their picture may freeze on air."),
                            };
                            r.on_hover_text(word);
                        }
                        let r = ui.add(egui::Label::new(RichText::new(detail).color(TEXT_DIM()).size(TEXT_BODY)).truncate());
                        if let Some(b) = &g.backup {
                            r.on_hover_text(format!("Their backup recording: {}", b.file.display()));
                        }
                    });
                });
            });
            if self.guest_note.as_ref().is_some_and(|n| n.id == g.id) {
                self.note_box(ui, g, &people);
            }
        }
        if let Some(id) = qr {
            self.qr_for = if self.qr_for.as_deref() == Some(id.as_str()) { None } else { Some(id) };
        }
        if let Some(id) = self.qr_for.clone() {
            let name = guests.iter().find(|g| g.id == id).map(|g| g.source.clone()).unwrap_or_default();
            let mut open = true;
            match hub.link(&id) {
                Some(link) => {
                    egui::Window::new(format!("{name}: scan with the phone")).id(egui::Id::unique("phone_qr")).open(&mut open).collapsible(false).resizable(false).show(ui.ctx(), |ui| {
                        crate::settings::qr_code(ui, &link, 260.0);
                        ui.label(RichText::new(&link).monospace().size(TEXT_SMALL).color(TEXT_DIM()));
                        ui.label(RichText::new("Open it in the phone's camera app, allow the camera and hold the phone sideways.").size(TEXT_BODY).color(TEXT_DIM()));
                    });
                }
                None => open = false,
            }
            if !open || guests.iter().any(|g| g.id == id && g.connected) {
                self.qr_for = None;
            }
        }
        if guests.iter().any(|g| g.connected) {
            ui.ctx().request_repaint_after(Duration::from_secs(1));
        }
        if let Some(id) = kick {
            hub.kick(&id);
        }
        if let Some(h) = kick_hint {
            self.toast(h, false);
        }
        if let Some(name) = copied {
            self.toast(format!("Copied {name}'s link: send it to them"), false);
        }
    }

    /// The line under a guest to write them a note in: Enter sends it, Esc
    /// closes it, and a ready-made one goes with a click. (`people`: every
    /// guest who's on, as (link id, name).)
    fn note_box(&mut self, ui: &mut egui::Ui, guest: &crate::engine::guests::GuestInfo, people: &[(String, String)]) {
        let Some(mut note) = self.guest_note.take() else { return };
        // They've left: there's nobody to write to. (Kept through a moment's
        // trouble with their connection.)
        if !guest.connected && !guest.connecting {
            return;
        }
        let who = if guest.guest_name.is_empty() { guest.source.clone() } else { guest.guest_name.clone() };
        let mut send = None;
        let mut close = false;
        let opened = note.fresh;
        let shown = ui.push_id("guest_note", |ui| {
            // (The others may have left since it was ticked.)
            note.all &= people.len() > 1;
            let to = if note.all { "all guests".to_string() } else { who.clone() };
            let hint = format!("Note to {to}: Enter sends");
            let field = ui.add(egui::TextEdit::singleline(&mut note.text).char_limit(crate::engine::guests::NOTE_MAX).hint_text(hint).desired_width(f32::INFINITY));
            if std::mem::take(&mut note.fresh) {
                field.request_focus();
            }
            let (enter, esc) = ui.input(|i| (i.key_pressed(egui::Key::Enter), i.key_pressed(egui::Key::Escape)));
            let here = field.has_focus() || field.lost_focus();
            if here && esc {
                close = true;
            } else if field.lost_focus() && enter {
                if note.text.trim().is_empty() {
                    field.request_focus();
                } else {
                    send = Some(note.text.clone());
                }
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(4.0, 4.0);
                // (Not the second click of a double-click on ✉, which can
                // land here once the panel has scrolled.)
                let settled = note.since.is_none_or(|t| t.elapsed() > Duration::from_millis(600));
                for ready in READY_NOTES {
                    if ui.small_button(*ready).on_hover_text(format!("Send this to {to} now")).clicked() && settled {
                        send = Some(ready.to_string());
                    }
                }
                if people.len() > 1 {
                    let all = ui.checkbox(&mut note.all, "All guests").on_hover_text("Send it to every guest who's on");
                    // (Back to typing, so Enter still sends.)
                    note.fresh |= all.changed();
                }
            });
        });
        if opened {
            // (In a short window it can open below what's in view, or under
            // the line that says what's below.)
            let mut rect = shown.response.rect;
            rect.max.y += 30.0;
            ui.scroll_to_rect(rect, None);
        }
        if let Some(text) = send {
            let hub = crate::engine::guests::hub();
            let sent: Vec<&str> = people.iter().filter(|(id, _)| note.all || *id == note.id).filter(|(id, _)| hub.send_note(id, &text)).map(|p| p.1.as_str()).collect();
            close = !sent.is_empty();
            match sent.as_slice() {
                // (Still there to send once they're back.)
                [] => self.toast(format!("The note didn't go: {who} isn't connected"), true),
                [one] => self.toast(format!("Note sent to {one}"), false),
                all => self.toast(format!("Note sent to {} guests", all.len()), false),
            }
        }
        if !close {
            self.guest_note = Some(note);
        }
    }

    /// Sound pads, Syrinscape buttons and the talkback button.
    pub(super) fn sound_panel(&mut self, ui: &mut egui::Ui) {
        let Some(engine) = &self.engine else { return };
        let pads = engine.pads.state();
        let talk_ok = engine.mix.talkback_input().is_some();
        let talking = engine.talkback();
        let syrin_on = self.cfg.syrinscape.enabled && !self.cfg.syrinscape.buttons.is_empty();
        if pads.is_empty() && !syrin_on && !talk_ok {
            return;
        }
        ui.add_space(4.0);
        if !self.section_heading(ui, "sound", "SOUND PADS", Section::Pads) {
            return;
        }
        let mut press: Option<usize> = None;
        let mut release: Option<usize> = None;
        let mut stop_all = false;
        if !pads.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for (i, p) in pads.iter().enumerate() {
                    let size = vec2(92.0, 42.0);
                    let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
                    let painter = ui.painter_at(rect);
                    let base = color_of(&p.color, 0x3b6fd8);
                    let dim = base.gamma_multiply(0.35);
                    painter.rect_filled(rect, 6.0, if p.playing { dim } else { RAISED() });
                    if p.playing {
                        let w = rect.width() * p.progress.clamp(0.0, 1.0);
                        painter.rect_filled(Rect::from_min_size(rect.min, vec2(w, rect.height())), 6.0, base);
                    }
                    painter.rect_stroke(rect, 6.0, Stroke::new(if p.playing { 2.0 } else { 1.0 }, base), StrokeKind::Inside);
                    let name = crate::settings::shorten(ui, &p.name, FontId::proportional(TEXT_BODY), rect.width() - 14.0);
                    let text_color = if p.problem.is_some() { AMBER() } else { TEXT_STRONG() };
                    painter.text(rect.left_top() + vec2(7.0, 6.0), Align2::LEFT_TOP, name, FontId::proportional(TEXT_BODY), text_color);
                    let corner = if p.playing {
                        format!("{:.0}s", p.remaining.ceil())
                    } else if p.loading {
                        "…".into()
                    } else if i < 12 {
                        format!("F{}", i + 1)
                    } else {
                        String::new()
                    };
                    painter.text(rect.right_bottom() + vec2(-7.0, -5.0), Align2::RIGHT_BOTTOM, corner, FontId::monospace(TEXT_SMALL), TEXT_STRONG().gamma_multiply(180.0 / 255.0));
                    // Sound starts the moment the button goes down.
                    let down = resp.is_pointer_button_down_on();
                    if down && self.pad_held != Some(i) {
                        self.pad_held = Some(i);
                        press = Some(i);
                    } else if !down && self.pad_held == Some(i) {
                        self.pad_held = None;
                        release = Some(i);
                    }
                    let tip = match &p.problem {
                        Some(problem) => format!("⚠ {problem}"),
                        None => format!("{}{}", p.name, if i < 12 { format!(" (F{})", i + 1) } else { String::new() }),
                    };
                    resp.on_hover_text(tip);
                }
                if pads.iter().any(|p| p.playing) && ui.add(egui::Button::new("■ Stop").min_size(vec2(0.0, 42.0))).on_hover_text("Stop every pad (with their fades)").clicked() {
                    stop_all = true;
                }
            });
            if pads.iter().any(|p| p.playing) {
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
        }
        if let Some(i) = press {
            self.act(Action::Pad(crate::control::Target::Index(i), crate::control::PadCmd::Press));
        }
        if let Some(i) = release {
            self.act(Action::Pad(crate::control::Target::Index(i), crate::control::PadCmd::Release));
        }
        if stop_all {
            self.act(Action::PadsStop);
        }

        // Syrinscape.
        if syrin_on {
            ui.add_space(4.0);
            let st = self.syrinscape.state.lock_ok().clone();
            ui.horizontal(|ui| {
                ui.label(RichText::new("Syrinscape").color(TEXT_DIM()).size(TEXT_SMALL));
                if st.busy {
                    ui.spinner();
                }
                if let Some(p) = &st.problem {
                    ui.label(RichText::new("⚠").color(AMBER())).on_hover_text(p);
                }
            });
            let buttons = self.cfg.syrinscape.buttons.clone();
            let mut pressed = None;
            ui.horizontal_wrapped(|ui| {
                for (i, b) in buttons.iter().enumerate() {
                    let playing = self.syrinscape.is_playing(b);
                    let text = RichText::new(&b.name).size(TEXT_BODY).color(if playing { Color32::BLACK } else if matches!(b.kind, SyrinKind::StopAll) { Color32::WHITE } else { TEXT_STRONG() });
                    let fill = match (b.kind, playing) {
                        (SyrinKind::StopAll, _) => ERROR_DIM(),
                        (_, true) => SOUND_ON(),
                        _ => RAISED(),
                    };
                    let what = match b.kind {
                        SyrinKind::Mood => "mood",
                        SyrinKind::Element if b.oneshot => "sound (plays once at every press)",
                        SyrinKind::Element => "sound (press again to stop)",
                        SyrinKind::StopAll => "stops everything",
                    };
                    if ui.add(egui::Button::new(text).fill(fill).min_size(vec2(0.0, 28.0))).on_hover_text(format!("{} — {what}", b.name)).clicked() {
                        pressed = Some(i);
                    }
                }
            });
            if let Some(i) = pressed {
                self.act(Action::Syrinscape(crate::control::syrinscape::SyrinCmd::Button(crate::control::Target::Index(i))));
            }
        }

        // Talkback: hold to talk.
        if talk_ok {
            ui.add_space(6.0);
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width().min(220.0), 34.0), Sense::click_and_drag());
            let painter = ui.painter_at(rect);
            painter.rect_filled(rect, 17.0, if talking { AMBER_BRIGHT() } else { RAISED() });
            painter.rect_stroke(rect, 17.0, Stroke::new(1.0, if talking { AMBER() } else { LINE() }), StrokeKind::Inside);
            // The key as it's set now (numbers audit #22).
            let idle = match self.key_label_or(crate::control::shortcuts::Builtin::Talkback, "") {
                k if k.is_empty() => "TALK  (hold)".to_string(),
                k => format!("TALK  (hold, or {k})"),
            };
            painter.text(rect.center(), Align2::CENTER_CENTER, if talking { "TALKING" } else { idle.as_str() }, FontId::proportional(TEXT_BODY), if talking { Color32::BLACK } else { TEXT_STRONG() });
            let down = resp.is_pointer_button_down_on();
            if down != self.talk_held {
                self.talk_held = down;
                self.act(Action::Talkback(if down { crate::control::Toggle::On } else { crate::control::Toggle::Off }));
            }
            resp.on_hover_text("Your mic in the presenters' (and guests') ears while held: never in the recording's or the stream's mix (its own WAV file still records it)");
        }
    }

    /// Keys for the extras: F1–F12 pads, B talkback, N rundown, K clip.
    /// Right-click menu on a clock graphic's button: its timer.
    pub(super) fn clock_menu(&mut self, resp: &egui::Response, i: usize) {
        let Some(g) = self.cfg.graphics.get(i).cloned() else { return };
        if g.kind != GraphicKind::Clock || !g.clock.is_timer() {
            return;
        }
        let running = self.engine.as_ref().is_some_and(|e| e.graphics.timers.running(&g.name));
        let mut cmd = None;
        resp.context_menu(|ui| {
            ui.label(RichText::new(format!("{} ({})", g.name, g.clock.label().to_lowercase())).strong());
            if ui.button(if running { "Pause" } else { "Start" }).clicked() {
                cmd = Some(if running { TimerCmd::Pause } else { TimerCmd::Start });
                ui.close();
            }
            if ui.button(if g.clock == ClockKind::Countdown { "Back to the start" } else { "Back to zero" }).clicked() {
                cmd = Some(TimerCmd::Reset);
                ui.close();
            }
            if ui.button("Stop and reset").clicked() {
                cmd = Some(TimerCmd::Stop);
                ui.close();
            }
        });
        if let Some(c) = cmd {
            self.act(Action::Timer(crate::control::Target::Index(i), c));
        }
    }

    /// The presenters' clocks over the second screen's picture.
    /// The second screen's clocks: the time of day in the show's 12/24-hour
    /// format and REC as the top bar shows it (numbers audit #8).
    pub(super) fn draw_display_clocks(painter: &egui::Painter, area: Rect, segment: Option<(String, f64, f64)>, recording: Option<Duration>, twelve: bool) {
        let now = chrono::Local::now();
        let scale = (area.height() / 1080.0).clamp(0.7, 2.0);
        let big = FontId::monospace(54.0 * scale);
        let small = FontId::proportional(22.0 * scale);
        let pad = 18.0 * scale;
        let boxed = |anchor: egui::Pos2, align: Align2, lines: Vec<(String, FontId, Color32)>| {
            let galleys: Vec<_> = lines.into_iter().map(|(t, f, c)| painter.layout_no_wrap(t, f, c)).collect();
            let w = galleys.iter().map(|g| g.size().x).fold(0.0, f32::max);
            let h: f32 = galleys.iter().map(|g| g.size().y).sum();
            let rect = align.anchor_size(anchor, vec2(w + pad * 2.0, h + pad * 1.4));
            painter.rect_filled(rect, 10.0 * scale, Color32::from_black_alpha(235));
            let mut y = rect.top() + pad * 0.7;
            for g in galleys {
                let x = match align.x() {
                    egui::Align::Min => rect.left() + pad,
                    egui::Align::Max => rect.right() - pad - g.size().x,
                    egui::Align::Center => rect.center().x - g.size().x / 2.0,
                };
                let gh = g.size().y;
                painter.galley(pos2(x, y), g, Color32::WHITE);
                y += gh;
            }
        };
        let mut left = vec![(now.format(crate::engine::timers::time_format(twelve, true)).to_string(), big.clone(), Color32::WHITE)];
        if let Some(r) = recording {
            left.push((format!("● REC {}", super::fmt_clock(r)), small.clone(), DARK.rec_dot));
        }
        boxed(area.left_top() + vec2(pad, pad), Align2::LEFT_TOP, left);
        if let Some((name, elapsed, planned)) = segment {
            let (t, over) = left_text(elapsed, planned);
            // Left of the full-screen button's corner.
            boxed(area.right_top() + vec2(-76.0, pad), Align2::RIGHT_TOP, vec![(name, small, DARK.text_label), (t, big, if over { DARK.error } else { Color32::WHITE })]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_left_text() {
        assert_eq!(left_text(10.0, 70.0), ("1:00".into(), false));
        assert_eq!(left_text(75.5, 60.0), ("-0:15".into(), true));
        assert_eq!(left_text(75.5, 0.0), ("1:15".into(), false));
    }
}
