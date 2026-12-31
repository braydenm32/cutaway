//! Waiting, shown nicely: a take being rescued after a crash, a camera
//! coming up (or back), and the little moving marks the rest share.

use super::theme::*;
use super::App;
use crate::engine::FrameSlot;
use crate::recovery::RescueState;
use crate::util::LockExt;
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, RichText, Stroke};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Three dots taking turns, like a tally light thinking about it.
pub(super) fn dots(painter: &egui::Painter, center: egui::Pos2, size: f32, color: Color32, t: f32) {
    for k in 0..3 {
        let phase = (t * 3.0 - k as f32 * 0.45).rem_euclid(std::f32::consts::TAU);
        let lift = (phase.sin().max(0.0)).powf(2.0);
        let c = center + vec2((k as f32 - 1.0) * size * 2.6, -lift * size * 0.9);
        painter.circle_filled(c, size * (0.75 + 0.25 * lift), color.gamma_multiply(0.45 + 0.55 * lift));
    }
}

/// Signal bars for a guest's connection: three green, two amber, one red.
pub(super) fn link_bars(painter: &egui::Painter, rect: Rect, q: crate::engine::guests::LinkQuality) {
    use crate::engine::guests::LinkQuality;
    let (lit, color) = match q {
        LinkQuality::Good => (3, GREEN_BRIGHT()),
        LinkQuality::Weak => (2, AMBER_BRIGHT()),
        LinkQuality::Poor => (1, DARK.error),
    };
    let w = rect.width() / 4.0;
    for k in 0..3 {
        let h = rect.height() * (0.4 + 0.3 * k as f32);
        let bar = Rect::from_min_size(pos2(rect.left() + k as f32 * w * 1.4, rect.bottom() - h), vec2(w, h));
        painter.rect_filled(bar, 1.0, if k < lit { color } else { Color32::from_white_alpha(60) });
    }
}

/// A guest's struggling connection, on their tile: bars and a word.
pub(super) fn draw_link_warning(painter: &egui::Painter, pic: Rect, q: crate::engine::guests::LinkQuality) {
    let word = if q == crate::engine::guests::LinkQuality::Poor { "Poor connection" } else { "Weak connection" };
    let font = FontId::proportional(TEXT_SMALL);
    let galley = painter.layout_no_wrap(word.to_string(), font, Color32::WHITE);
    let wide = pic.width() > galley.size().x + 60.0;
    let size = if wide { vec2(galley.size().x + 32.0, 20.0) } else { vec2(24.0, 20.0) };
    let chip = Rect::from_min_size(pos2(pic.right() - size.x - 5.0, pic.top() + 5.0), size);
    painter.rect_filled(chip, CORNER_SMALL, Color32::from_black_alpha(190));
    link_bars(painter, Rect::from_min_size(chip.min + vec2(6.0, 4.0), vec2(14.0, 12.0)), q);
    if wide {
        painter.galley(pos2(chip.left() + 25.0, chip.center().y - galley.size().y / 2.0), galley, Color32::WHITE);
    }
}

/// "…" that grows, for a line of text.
pub(super) fn ellipsis(t: f32) -> &'static str {
    ["", ".", "..", "..."][(t * 2.5) as usize % 4]
}

/// What a source's tile shows when there's no fresh picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum TileWait {
    /// Pictures are arriving.
    Fine,
    /// Opening, and no picture yet.
    Connecting,
    /// A network source waiting for whoever sends it (it says who).
    Waiting,
    /// It was working a moment ago; Cutaway is getting it back.
    Reconnecting,
    /// Nothing, for a while now.
    NoSignal,
}

/// How long a camera gets to show its first picture, and to come back,
/// before the tile says NO SIGNAL.
const CONNECT_FOR: Duration = Duration::from_secs(15);
const RECONNECT_FOR: Duration = Duration::from_secs(20);

pub(super) fn tile_wait(offline: bool, stale: bool, since_last: Option<Duration>, age: Duration, net_detail: bool) -> TileWait {
    if !offline && !stale {
        return TileWait::Fine;
    }
    match since_last {
        None if net_detail => TileWait::Waiting,
        None if !offline && age < CONNECT_FOR => TileWait::Connecting,
        Some(d) if d < RECONNECT_FOR => TileWait::Reconnecting,
        _ if net_detail => TileWait::Waiting,
        _ => TileWait::NoSignal,
    }
}

impl TileWait {
    pub(super) fn of(slot: &FrameSlot, offline: bool, net_detail: bool) -> Self {
        tile_wait(offline, slot.stale(Duration::from_secs(2)), slot.since_last(), slot.age(), net_detail)
    }
}

/// The line under a tile's waiting state: why there's no picture (`given`:
/// what's known about it), as a sentence.
pub(super) fn wait_reason(wait: TileWait, given: Option<&str>) -> Option<String> {
    let d = given.or(match wait {
        TileWait::Connecting => Some("Waiting for the first picture"),
        TileWait::Reconnecting => Some("The picture stopped. Getting it back"),
        _ => None,
    })?;
    // (Network sources say "waiting for the sender".)
    let mut c = d.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect())
}

/// Draws the tile's waiting state over its picture, and `reason` as far as
/// it fits (the tile's tip has all of it).
pub(super) fn draw_tile_wait(painter: &egui::Painter, pic: Rect, wait: TileWait, reason: Option<&str>, t: f32) {
    if wait == TileWait::Fine {
        return;
    }
    painter.rect_filled(pic, CORNER_SMALL, Color32::from_black_alpha(170));
    let small = pic.height() < 90.0;
    let (title, color) = match wait {
        TileWait::Connecting => ("Connecting", DARK.text_label),
        TileWait::Waiting => ("Standing by", DARK.text_label),
        TileWait::Reconnecting => ("Reconnecting", AMBER_BRIGHT()),
        _ => ("NO SIGNAL", AMBER_BRIGHT()),
    };
    let mid = pic.center();
    // (A tile too narrow even for small words has only the shade: its tip says it.)
    if painter.layout_no_wrap(title.to_string(), FontId::proportional(9.0), color).size().x > pic.width() - 2.0 {
        painter.text(mid, Align2::CENTER_CENTER, if wait == TileWait::NoSignal { "⚠" } else { "…" }, FontId::proportional(TEXT_STATE), color);
        return;
    }
    // (Smaller on a tile that's narrower than the words.)
    let fitted = |size: f32, sides: f32| {
        let w = painter.layout_no_wrap(title.to_string(), FontId::proportional(size), color).size().x;
        (size * (pic.width() - sides) / w.max(1.0)).clamp(9.0, size)
    };
    if wait == TileWait::NoSignal {
        painter.text(mid - vec2(0.0, 8.0), Align2::CENTER_CENTER, title, FontId::proportional(fitted(TEXT_HEADING, 14.0)), AMBER_BRIGHT());
    } else {
        if !small {
            dots(painter, mid - vec2(0.0, 26.0), 4.5, color, t);
        }
        // The dots after it grow without the word moving.
        let font = FontId::proportional(fitted(TEXT_STATE, 28.0));
        let g = painter.layout_no_wrap(title.to_string(), font.clone(), color);
        let left = mid.x - g.size().x / 2.0;
        painter.galley(pos2(left, mid.y - 8.0 - g.size().y / 2.0), g.clone(), color);
        painter.text(pos2(left + g.size().x, mid.y - 8.0), Align2::LEFT_CENTER, ellipsis(t), font, color);
    }
    // Two lines at most, one on a small tile, and none where even that
    // would run into the title or off the picture.
    let lines = if pic.height() < 76.0 { 1 } else { 2 };
    if let Some(d) = reason.filter(|_| pic.height() >= 52.0) {
        // (The tile is black in every look, so the dark look's grey.)
        let dim = super::theme::DARK.text_dim;
        let mut job = egui::text::LayoutJob::simple(d.to_string(), FontId::proportional(TEXT_SMALL), dim, pic.width() - 12.0);
        job.wrap.max_rows = lines;
        job.halign = egui::Align::Center;
        painter.galley(mid + vec2(0.0, 5.0), painter.layout_job(job), dim);
    }
}

/// What a floor manager might say while a take is put back together.
const RESCUE_LINES: &[&str] = &[
    "Picking up the pieces",
    "Splicing the film back together",
    "Sending it to the edit suite",
    "Sweeping the cutting-room floor",
    "Finding every last frame",
];

/// A take being rescued after Cutaway stopped mid-recording.
pub(super) struct Rescue {
    pub state: Arc<Mutex<RescueState>>,
    since: Instant,
    line: usize,
}

impl Rescue {
    pub(super) fn new(state: Arc<Mutex<RescueState>>) -> Self {
        let line = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos() as usize).unwrap_or(0) % RESCUE_LINES.len();
        Rescue { state, since: Instant::now(), line }
    }
}

impl App {
    /// The rescue card: how it's going, then what was saved.
    pub(super) fn rescue_card(&mut self, ctx: &egui::Context) {
        let Some(r) = &self.rescue else { return };
        let st = r.state.lock_ok().clone();
        if st.scanning {
            return;
        }
        if st.takes.is_empty() {
            // Nothing was left unfinished.
            self.rescue = None;
            return;
        }
        let t = r.since.elapsed().as_secs_f32();
        let line = RESCUE_LINES[r.line];
        // (Nobody should think the show is still going out.)
        let stopped = self.engine.as_ref().map(|e| (e.is_recording(), e.is_streaming())).or(Some((false, false))).and_then(|(rec, live)| stopped_line(rec, live, self.cfg.streaming.destinations.iter().any(|d| d.enabled)));
        let mut close = false;
        let mut to_takes = false;
        egui::Area::new(egui::Id::unique("rescue")).order(egui::Order::Foreground).anchor(Align2::CENTER_TOP, vec2(0.0, 90.0)).show(ctx, |ui| {
            egui::Frame::new()
                .fill(RAISED())
                .stroke(Stroke::new(1.0, LINE()))
                .corner_radius(CORNER)
                .inner_margin(CARD_BIG)
                .shadow(egui::epaint::Shadow { offset: [0, 6], blur: 24, spread: 0, color: SHADOW() })
                .show(ui, |ui| {
                    ui.set_width(440.0);
                    let takes = st.takes.len();
                    // A strip of film, the frame under the splicer lit up.
                    let (strip, _) = ui.allocate_exact_size(vec2(440.0, 58.0), egui::Sense::hover());
                    film_strip(ui.painter(), strip, if st.finished { 0.0 } else { t }, st.finished);
                    ui.add_space(12.0);
                    if let Some(l) = stopped {
                        ui.add(egui::Label::new(RichText::new(l).strong().color(AMBER())).wrap());
                        ui.add_space(8.0);
                    }
                    if !st.finished {
                        ui.label(RichText::new(format!("{line}{}", ellipsis(t))).size(TEXT_TITLE).color(TEXT_STRONG()));
                        ui.add_space(2.0);
                        let what = if takes == 1 { "Your last recording" } else { "Some recordings" };
                        ui.label(RichText::new(format!("{what} didn't finish properly (Cutaway stopped while recording). Everything up to about the last second is on disk, and Cutaway is turning it back into files that play.")).color(TEXT_DIM()));
                        ui.add_space(10.0);
                        ui.add(egui::ProgressBar::new(st.fraction()).desired_height(8.0).fill(ACCENT()));
                        ui.add_space(4.0);
                        let mut now = if st.file.is_empty() { "Looking at the files".to_string() } else { format!("{}: file {} of {}", st.file, st.file_index + 1, st.files) };
                        if takes > 1 {
                            now = format!("Recording {} of {takes} · {now}", st.take + 1);
                        }
                        ui.label(RichText::new(now).monospace().size(TEXT_SMALL).color(TEXT_DIM()));
                        ui.add_space(6.0);
                        ui.label(RichText::new("You can carry on setting up while this finishes.").size(TEXT_SMALL).color(TEXT_DIM()));
                    } else {
                        let saved = st.rescued.len();
                        let title = match (saved, takes) {
                            (0, _) => "Your last recording couldn't be rescued".to_string(),
                            (1, 1) => "Your last recording is safe".to_string(),
                            (2, 2) => "Both recordings are safe".to_string(),
                            (n, m) if n == m => format!("All {n} recordings are safe"),
                            (n, m) => format!("{n} of {m} recordings are safe"),
                        };
                        ui.label(RichText::new(title).size(TEXT_TITLE).color(TEXT_STRONG()));
                        ui.add_space(2.0);
                        let body = if saved == 0 {
                            "Cutaway couldn't write to its folder. The files are still there as they were left. If the drive is full, free up some space and open Cutaway again: it tries once more."
                        } else if saved == 1 {
                            "It plays up to about the last second before Cutaway stopped, with its switches, markers and timelines. A note in the folder (Take.txt) says what was saved from each file."
                        } else {
                            "They play up to about the last second before Cutaway stopped, with their switches, markers and timelines. A note in each folder (Take.txt) says what was saved from each file."
                        };
                        ui.label(RichText::new(body).color(TEXT_DIM()));
                        if let Some(dir) = st.rescued.first().or(st.takes.first()) {
                            ui.add_space(4.0);
                            ui.add(egui::Label::new(RichText::new(dir.display().to_string()).monospace().size(TEXT_SMALL).color(TEXT_DIM())).truncate());
                        }
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui.add(egui::Button::new(RichText::new("OK").color(Color32::WHITE)).fill(ACCENT_FILL()).min_size(vec2(80.0, BUTTON))).clicked() {
                                close = true;
                            }
                            if let Some(dir) = st.rescued.first().or(st.takes.first()) {
                                if ui.add(egui::Button::new("Show the folder").min_size(vec2(0.0, BUTTON))).clicked() {
                                    let _ = crate::util::open_with_system(dir);
                                    close = true;
                                }
                            }
                            // It's in Record & stream › Recordings too, marked Recovered.
                            if saved > 0 && ui.add(egui::Button::new("See it in Recordings").min_size(vec2(0.0, BUTTON))).clicked() {
                                to_takes = true;
                                close = true;
                            }
                        });
                    }
                });
        });
        if to_takes {
            self.go("record/takes/takes");
        }
        if close {
            self.rescue = None;
        } else if !st.finished {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }
}

/// What the rescue card says has stopped, until it's going again.
/// (`streams`: this show has somewhere to stream to.)
fn stopped_line(recording: bool, live: bool, streams: bool) -> Option<&'static str> {
    match (recording, live) {
        (false, false) if streams => Some("Cutaway isn't recording or live now. Press Record to carry on, and Go live if you were streaming."),
        (false, _) => Some("Cutaway isn't recording now. Press Record to carry on."),
        (true, false) if streams => Some("Cutaway isn't live now. Press Go live if you were streaming."),
        (true, _) => None,
    }
}

/// The card after Cutaway closed unexpectedly: what's been done about it.
#[derive(Default)]
pub(super) struct CrashCard {
    /// A report made for the email (or to look at), beside the log.
    made: Option<PathBuf>,
    step: CrashStep,
}

#[derive(Default, PartialEq)]
enum CrashStep {
    #[default]
    Ask,
    /// The mail app was opened, to attach this.
    Emailed(PathBuf),
    /// Saved where they chose.
    Saved(PathBuf),
}

/// Where to save the crash's report, asked on the card (see `settings::picks`).
const DESK_CRASH_REPORT: &str = "desk-crash-report";

/// Whether the crash card may show: on Show, over the program monitor, and
/// never while recording or live, editing a layout, or with the rescue card
/// or the first-show guide up. It waits rather than goes away.
fn crash_card_fits(on_show: bool, engine_up: bool, on_air: bool, editing: bool, rescuing: bool, guide: bool) -> bool {
    on_show && engine_up && !on_air && !editing && !rescuing && !guide
}

impl App {
    /// "Cutaway closed unexpectedly last time": offers to write an email
    /// about it, or save a report. Nothing is sent from here.
    pub(super) fn crash_card(&mut self, ctx: &egui::Context) {
        if let Some(path) = crate::settings::picks::take_one(DESK_CRASH_REPORT) {
            if self.make_report(&path) {
                crate::logging::reveal_file(&path);
                if let Some(c) = &mut self.crash_card {
                    c.step = CrashStep::Saved(path);
                }
            }
        }
        let Some(card) = &self.crash_card else { return };
        let Some(to) = crate::crash::support_address() else { return };
        let on_air = self.engine.as_ref().is_some_and(|e| e.is_recording() || e.is_streaming());
        if !crash_card_fits(self.on_show(), self.engine.is_some(), on_air, self.edit_mode, self.rescue.is_some(), self.guide_open && !self.guide_folded) {
            return;
        }
        #[derive(PartialEq)]
        enum Do {
            Email,
            Save,
            Look,
            Show(PathBuf),
            EmailThis(PathBuf),
            Close,
        }
        let mut act: Option<Do> = None;
        let files = crate::crash::file_manager();
        let width = (self.desk.width() - 60.0).clamp(300.0, 520.0);
        let big = |text: &str| egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(ACCENT_FILL()).min_size(vec2(0.0, BUTTON));
        let plain = |text: &str| egui::Button::new(text.to_string()).min_size(vec2(0.0, BUTTON));
        egui::Area::new(egui::Id::unique("crash_card")).order(egui::Order::Foreground).pivot(Align2::CENTER_TOP).fixed_pos(pos2(self.desk.center().x, self.desk.top() + 10.0)).show(ctx, |ui| {
            egui::Frame::new()
                .fill(PANEL())
                .stroke(Stroke::new(1.0, LINE()))
                .corner_radius(CORNER)
                .inner_margin(CARD_BIG)
                .shadow(egui::epaint::Shadow { offset: [0, 6], blur: 24, spread: 0, color: SHADOW() })
                .show(ui, |ui| {
                    ui.set_width(width);
                    let title = |ui: &mut egui::Ui, text: &str| {
                        ui.add(egui::Label::new(RichText::new(text).size(TEXT_HEADING).color(TEXT_STRONG())).wrap());
                        ui.add_space(4.0);
                    };
                    let dim = |ui: &mut egui::Ui, text: &str| {
                        ui.add(egui::Label::new(RichText::new(text).color(TEXT_DIM())).wrap());
                    };
                    match &card.step {
                        CrashStep::Ask => {
                            title(ui, "Cutaway closed unexpectedly last time");
                            dim(ui, "A report helps get it fixed. Cutaway doesn't send anything itself. The report is one .zip with:");
                            ui.add_space(4.0);
                            for line in crate::report::CONTENTS {
                                dim(ui, &format!("• {line}"));
                            }
                            ui.add_space(4.0);
                            dim(ui, crate::report::LEFT_OUT);
                            if ui.link("See what's in it").on_hover_text(format!("Makes the report and shows it in {files}, to open and look through")).clicked() {
                                act = Some(Do::Look);
                            }
                            ui.add_space(8.0);
                            dim(ui, &format!("Email a report opens a new message to {to} in your mail app and shows the .zip in {files}, for you to attach."));
                            ui.add_space(8.0);
                            ui.horizontal_wrapped(|ui| {
                                if ui.add(big("Email a report")).clicked() {
                                    act = Some(Do::Email);
                                }
                                if ui.add(plain("Save a report")).on_hover_text("Choose where to keep the .zip, to send later or another way").clicked() {
                                    act = Some(Do::Save);
                                }
                                if ui.add(plain("Not now")).clicked() {
                                    act = Some(Do::Close);
                                }
                            });
                        }
                        CrashStep::Emailed(path) => {
                            title(ui, "Attach the report, then send");
                            let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
                            dim(ui, &format!("Your mail app has a new message to {to}. It can't pick the file up by itself: drag \"{name}\" into it from {files}, then send it. Nothing has been sent yet."));
                            ui.add_space(4.0);
                            dim(ui, "No message opened? Write to that address and attach the file.");
                            ui.add_space(10.0);
                            ui.horizontal_wrapped(|ui| {
                                if ui.add(big("Done")).clicked() {
                                    act = Some(Do::Close);
                                }
                                if ui.add(plain(super::takes::reveal_label())).clicked() {
                                    act = Some(Do::Show(path.clone()));
                                }
                                if ui.add(plain("Copy the address")).clicked() {
                                    ui.ctx().copy_text(to.to_string());
                                }
                            });
                        }
                        CrashStep::Saved(path) => {
                            title(ui, "Report saved");
                            ui.add(egui::Label::new(RichText::new(path.display().to_string()).monospace().size(TEXT_SMALL).color(TEXT_DIM())).truncate());
                            ui.add_space(10.0);
                            ui.horizontal_wrapped(|ui| {
                                if ui.add(big("Email it")).on_hover_text(super::EMAIL_IT.replace("{to}", to)).clicked() {
                                    act = Some(Do::EmailThis(path.clone()));
                                }
                                if ui.add(plain(super::takes::reveal_label())).clicked() {
                                    act = Some(Do::Show(path.clone()));
                                }
                                if ui.add(plain("Done")).clicked() {
                                    act = Some(Do::Close);
                                }
                            });
                        }
                    }
                });
        });
        match act {
            None => {}
            Some(Do::Close) => self.crash_card = None,
            Some(Do::Show(path)) => crate::logging::reveal_file(&path),
            Some(Do::Look) => {
                if let Some(path) = self.crash_report() {
                    crate::logging::reveal_file(&path);
                }
            }
            Some(Do::Email) => {
                if let Some(path) = self.crash_report() {
                    self.email_crash(path);
                }
            }
            Some(Do::EmailThis(path)) => self.email_crash(path),
            Some(Do::Save) => {
                crate::settings::picks::start_save(ctx, DESK_CRASH_REPORT, ("Zip", &["zip"]), crate::report::file_name());
            }
        }
    }

    fn email_crash(&mut self, path: PathBuf) {
        self.write_email(crate::crash::Mail::Crash, Some(&path));
        if let Some(c) = &mut self.crash_card {
            c.step = CrashStep::Emailed(path);
        }
    }

    /// The report for the card, made the first time it's needed.
    fn crash_report(&mut self) -> Option<PathBuf> {
        if let Some(path) = self.crash_card.as_ref().and_then(|c| c.made.clone()).filter(|p| p.exists()) {
            return Some(path);
        }
        let path = match crate::report::kept_path() {
            Ok(p) => p,
            Err(e) => {
                self.toast(format!("Couldn't save the report: {e:#}"), true);
                return None;
            }
        };
        if !self.make_report(&path) {
            return None;
        }
        if let Some(c) = &mut self.crash_card {
            c.made = Some(path.clone());
        }
        Some(path)
    }

    /// Writes the same report as More › App › Diagnostics (true: it did).
    fn make_report(&mut self, path: &std::path::Path) -> bool {
        let facts = self.settings_context(true).engine_facts;
        let found = crate::devices::catalog_now();
        let devices: Vec<String> = found.video.iter().map(|d| format!("Video: {} {}", d.name, d.summary)).chain(found.audio.iter().map(|d| format!("Audio: {} {}", d.name, d.summary))).collect();
        match self.write_report(path, &facts, &devices) {
            Ok(()) => true,
            Err(e) => {
                self.toast(format!("Couldn't save the report: {e:#}"), true);
                false
            }
        }
    }
}

/// A strip of film running under a splicer; once done, it stops with a tick.
/// (Artwork: film is dark in every look.)
fn film_strip(painter: &egui::Painter, area: Rect, t: f32, done: bool) {
    let painter = painter.with_clip_rect(area);
    let band = Rect::from_center_size(area.center(), vec2(area.width(), 44.0));
    painter.rect_filled(band, CORNER_SMALL, Color32::from_rgb(20, 22, 27));
    let fw = 52.0;
    let shift = (t * 40.0) % fw;
    let mut x = band.left() - fw + shift;
    let holes = |y: f32, x: f32| {
        for k in 0..4 {
            let hx = x + 6.0 + k as f32 * 12.0;
            // (The holes, and the frames below: the same in every look.)
            painter.rect_filled(Rect::from_min_size(pos2(hx, y), vec2(6.0, 4.0)), 1.0, Color32::from_gray(70));
        }
    };
    let mid = area.center().x;
    while x < band.right() + fw {
        let frame = Rect::from_min_size(pos2(x + 3.0, band.top() + 8.0), vec2(fw - 6.0, band.height() - 16.0));
        // Frames past the splicer are mended (lit); the ones still to come are dim. (In every look.)
        let mended = done || frame.center().x > mid;
        painter.rect_filled(frame, CORNER_SMALL, if mended { Color32::from_rgb(52, 74, 104) } else { Color32::from_rgb(36, 39, 46) });
        holes(band.top() + 2.0, x);
        holes(band.bottom() - 6.0, x);
        x += fw;
    }
    if done {
        let c = area.center();
        painter.circle_filled(c, 15.0, GREEN_BRIGHT());
        painter.line_segment([c + vec2(-6.0, 0.0), c + vec2(-1.5, 5.0)], Stroke::new(2.5, Color32::BLACK));
        painter.line_segment([c + vec2(-1.5, 5.0), c + vec2(7.0, -5.0)], Stroke::new(2.5, Color32::BLACK));
    } else {
        // The splicer: a bright bar the film runs through, with a little spark.
        let bar = Rect::from_center_size(pos2(mid, area.center().y), vec2(6.0, area.height()));
        painter.rect_filled(bar, 2.0, ACCENT());
        let spark = (t * 7.0).sin().abs();
        painter.circle_filled(pos2(mid, area.center().y), 3.0 + spark * 3.0, Color32::WHITE.gamma_multiply(0.4 + 0.6 * spark));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rescue card says what has stopped, until it's going again.
    #[test]
    fn the_rescue_card_says_nothing_is_recording() {
        assert!(stopped_line(false, false, false).unwrap().starts_with("Cutaway isn't recording now"));
        assert!(stopped_line(false, false, true).unwrap().contains("isn't recording or live"));
        assert!(!stopped_line(false, true, true).unwrap().contains("live"), "it's live again");
        assert!(stopped_line(true, false, true).unwrap().starts_with("Cutaway isn't live"));
        assert_eq!(stopped_line(true, false, false), None);
        assert_eq!(stopped_line(true, true, true), None);
    }

    #[test]
    fn the_crash_card_never_covers_a_show() {
        assert!(crash_card_fits(true, true, false, false, false, false));
        assert!(!crash_card_fits(true, true, true, false, false, false), "recording or live");
        assert!(!crash_card_fits(false, true, false, false, false, false), "another page");
        assert!(!crash_card_fits(true, false, false, false, false, false), "the engine is starting or failed");
        assert!(!crash_card_fits(true, true, false, true, false, false), "Edit layout");
        assert!(!crash_card_fits(true, true, false, false, true, false), "a recording is being rescued");
        assert!(!crash_card_fits(true, true, false, false, false, true), "the first-show guide");
    }

    #[test]
    fn a_tile_says_why_theres_no_picture() {
        assert_eq!(wait_reason(TileWait::Reconnecting, None).as_deref(), Some("The picture stopped. Getting it back"));
        assert_eq!(wait_reason(TileWait::Waiting, Some("waiting for the sender")).as_deref(), Some("Waiting for the sender"), "what's known comes first, as a sentence");
        assert_eq!(wait_reason(TileWait::NoSignal, None), None);
    }

    #[test]
    fn tiles_wait_before_they_give_up() {
        let s = Duration::from_secs;
        assert_eq!(tile_wait(false, false, Some(s(0)), s(60), false), TileWait::Fine);
        // Never had a picture.
        assert_eq!(tile_wait(false, true, None, s(3), false), TileWait::Connecting);
        assert_eq!(tile_wait(false, true, None, s(30), false), TileWait::NoSignal);
        assert_eq!(tile_wait(true, true, None, s(3), false), TileWait::NoSignal, "couldn't open: no point waiting");
        assert_eq!(tile_wait(true, true, None, s(300), true), TileWait::Waiting, "a guest who hasn't joined yet");
        // Had one, lost it.
        assert_eq!(tile_wait(true, true, Some(s(5)), s(300), false), TileWait::Reconnecting);
        assert_eq!(tile_wait(true, true, Some(s(60)), s(300), false), TileWait::NoSignal);
        assert_eq!(tile_wait(true, true, Some(s(60)), s(300), true), TileWait::Waiting, "a guest who left");
    }
}
