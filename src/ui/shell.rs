//! The window's frame in the calm redesign: the rail of areas down the
//! left, the top bar with the open area's tabs, and the status cluster at
//! the top right that never moves (one status light, the time left on the
//! drive, the clock, REC and LIVE).
//!
//! Everything about where things are is read from nav.rs. Show is the live
//! desk; the other areas' sections show the settings pages that hold their
//! settings (each saving as you go, settings/live.rs), or pages the app
//! draws itself (Takes, People & names, About, Help). There's no Settings
//! window any more.

use super::nav::{self, Icon, AREAS};
use super::theme::*;
use super::hold::HoldStep;
use super::{deskkeys, fmt_clock, App, REC_HOLD_SECS};
use crate::control::shortcuts::{Builtin, KeyCombo, DIGITS};
use crate::control::{self, Action};
use crate::engine::streamer::DestState;
use crate::engine::{LogLevel, RecState};
use crate::settings::{Section, SettingsAction};
use crate::util::LockExt;
use eframe::egui::{self, pos2, vec2, Align2, Color32, FontId, Rect, RichText, Sense, Stroke, StrokeKind};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// The rail's width with labels under the icons, and icons only (below
/// RAIL_LABELS_FROM wide).
pub(super) const RAIL_WIDE: f32 = 72.0;
pub(super) const RAIL_NARROW: f32 = 52.0;
const RAIL_LABELS_FROM: f32 = 1200.0;
/// The top bar's height.
pub(super) const TOP_BAR: f32 = 54.0;

/// Which part of the status light's panel shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum StatusTab {
    Now,
    Log,
}

/// What the top bar leaves out when it's short, in this order (each step
/// keeps the ones before it). REC, the status light and the open tab's name
/// are never left out.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum BarFit {
    All,
    /// The clock goes,
    NoClock,
    /// then the time and the GB left on the drive,
    NoDrive,
    /// then the words beside ✂ and ◆,
    NoWords,
    /// then the light is a dot and a number (and Show's tabs share a menu),
    ShortLight,
    /// then ✂, ◆ and their lists share one ⋯,
    OneMenu,
    /// then search goes in there too,
    NoSearch,
    /// and last REC and LIVE are only their times.
    SlimPills,
}

/// The REC and LIVE pills' width.
fn pill_width(roomy: bool, slim: bool) -> f32 {
    if slim { 102.0 } else if roomy { 150.0 } else { 122.0 }
}

/// The ⋯ that holds ✂, ◆ and search in a short bar.
const BAR_MENU: f32 = 34.0;

/// How wide each part of the top bar is, with the gap after it.
#[derive(Debug, Clone, Copy)]
struct BarWidths {
    /// REC, and LIVE when there is one: as they are, and slim.
    pills: f32,
    slim_pills: f32,
    /// ✂ and ◆ with their ▾: with words, without, and as one ⋯.
    marks: f32,
    marks_short: f32,
    one_menu: f32,
    clock: f32,
    drive: f32,
    light: f32,
    light_short: f32,
    search: f32,
    /// Show's two tabs, and as one menu.
    tabs: f32,
    tabs_short: f32,
}

impl BarWidths {
    /// Measured with the counts at their widest, so the bar doesn't change as
    /// markers are added or problems come and go.
    fn measure(ui: &egui::Ui, live: bool, roomy: bool, clock: &str, drive: Option<(&str, Option<&str>)>) -> BarWidths {
        let gap = ui.spacing().item_spacing.x;
        let text = |t: &str, size: f32| ui.painter().layout_no_wrap(t.to_string(), FontId::proportional(size), Color32::WHITE).size().x;
        let body = egui::TextStyle::Button.resolve(ui.style()).size;
        let button = |t: &str, size: f32| text(t, size) + ui.spacing().button_padding.x * 2.0;
        let pills = |slim: bool| (pill_width(roomy, slim) + gap) * if live { 2.0 } else { 1.0 };
        let list = button("▾", body).max(22.0) + 2.0 + gap;
        BarWidths {
            pills: pills(false),
            slim_pills: pills(true),
            marks: list * 2.0 + button("✂ Clip", body) + button(if roomy { "◆ Marker (99)" } else { "◆ Marker 99" }, body),
            marks_short: list * 2.0 + button("✂", body) + button("◆ 99", body),
            one_menu: button("⋯", body).max(BAR_MENU) + gap,
            clock: 4.0 + text(clock, TEXT_STATE) + gap,
            drive: drive.map_or(0.0, |(a, b)| text(a, TEXT_BODY).max(b.map_or(0.0, |b| text(b, TEXT_SMALL))) + gap),
            light: text(&light_text(99), TEXT_BODY) + 34.0 + gap,
            light_short: text("99", TEXT_BODY) + 34.0 + gap,
            search: 30.0 + gap,
            tabs: AREAS[0].tabs.iter().map(|t| button(t.label, TEXT_STATE) + gap).sum::<f32>(),
            tabs_short: button(&format!("{} ▾", AREAS[0].tabs[0].label), TEXT_STATE) + gap,
        }
    }
}

impl BarFit {
    /// What the bar's parts take with this much left out.
    fn takes(self, w: &BarWidths) -> f32 {
        let marks = if self >= BarFit::OneMenu { w.one_menu } else if self >= BarFit::NoWords { w.marks_short } else { w.marks };
        let or = |gone_from: BarFit, full: f32, short: f32| if self >= gone_from { short } else { full };
        or(BarFit::SlimPills, w.pills, w.slim_pills)
            + marks
            + or(BarFit::NoClock, w.clock, 0.0)
            + or(BarFit::NoDrive, w.drive, 0.0)
            + or(BarFit::ShortLight, w.light, w.light_short)
            + or(BarFit::NoSearch, w.search, 0.0)
            + or(BarFit::ShortLight, w.tabs, w.tabs_short)
    }

    /// The least left out that fits in a bar this wide.
    fn of(bar: f32, w: &BarWidths) -> BarFit {
        use BarFit::*;
        [All, NoClock, NoDrive, NoWords, ShortLight, OneMenu, NoSearch].into_iter().find(|f| f.takes(w) <= bar).unwrap_or(SlimPills)
    }
}

/// Where the rail and tabs are.
pub(super) struct Shell {
    /// The area open (in nav::AREAS). Cutaway always opens on Show.
    area: usize,
    /// Each area's tab and section last open, by id (remembered on this
    /// computer, not with the show).
    last: HashMap<String, (String, String)>,
    /// The last area open other than Show (⌘, goes back to it).
    last_page_area: Option<usize>,
    /// The Settings page the open area page last showed, to notice when
    /// something else (a link, ⌘K search, a problem) goes to another.
    shown_section: Option<Section>,
    /// The status light's panel: open it on this tab next frame.
    pub open_status: Option<StatusTab>,
    pub status_tab: StatusTab,
    /// When Record & stream › Recordings last looked for takes.
    takes_looked: Option<Instant>,
    /// What's picked on an area's page, by name ("sources" → the source),
    /// so coming back lands on it (remembered on this computer).
    pub picked: HashMap<String, String>,
}

/// What's remembered between runs (in "Main window.ron", beside the
/// window's size): each area's last tab and section.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Saved {
    tabs: Vec<(String, String, String)>,
    #[serde(default)]
    picked: Vec<(String, String)>,
}

const SAVE_KEY: &str = "nav";

impl Shell {
    pub fn load(storage: Option<&dyn eframe::Storage>) -> Shell {
        let saved: Saved = storage.and_then(|s| eframe::get_value(s, SAVE_KEY)).unwrap_or_default();
        let last = saved.tabs.into_iter().filter(|(a, t, s)| nav::place_exists(&format!("{a}/{t}/{s}"))).map(|(a, t, s)| (a, (t, s))).collect();
        let picked = saved.picked.into_iter().collect();
        Shell { area: 0, last, last_page_area: None, shown_section: None, open_status: None, status_tab: StatusTab::Now, takes_looked: None, picked }
    }

    pub fn save(&self, storage: &mut dyn eframe::Storage) {
        let mut tabs: Vec<(String, String, String)> = self.last.iter().map(|(a, (t, s))| (a.clone(), t.clone(), s.clone())).collect();
        tabs.sort();
        let mut picked: Vec<(String, String)> = self.picked.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        picked.sort();
        eframe::set_value(storage, SAVE_KEY, &Saved { tabs, picked });
    }

    pub fn on_show(&self) -> bool {
        self.area == 0
    }

    /// The open area, tab and section (indexes into nav::AREAS).
    fn place(&self) -> (usize, usize, usize) {
        place_in(self.area, &self.last)
    }
}

/// An area's remembered tab and section, or its first.
fn place_in(area: usize, last: &HashMap<String, (String, String)>) -> (usize, usize, usize) {
    let a = &AREAS[area];
    let (t, s) = last
        .get(a.id)
        .and_then(|(t, s)| {
            let ti = a.tabs.iter().position(|x| x.id == t)?;
            let si = a.tabs[ti].sections.iter().position(|x| x.id == s).unwrap_or(0);
            Some((ti, si))
        })
        .unwrap_or((0, 0));
    (area, t, s)
}

/// The status light's Checks: what each looks at, in a line, and the
/// pre-show check's tick.
pub(super) const CHECK_CAMERAS_HINT: &str = "Each camera's colour, brightness, focus and flicker, so they match.";
pub(super) const PRE_SHOW_CHECK_HINT: &str = "Every source, the sound, the drive, the recording and the stream servers.";
pub(super) const PRE_SHOW_CHECK_TICK: &str = "Run it by itself before recording or going live";

/// What an area page shows for one of its sections.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Target {
    /// A Settings page, with one of its folded parts opened.
    Page(Section, Option<&'static str>),
    /// Record & stream › Recordings: the takes so far.
    Takes,
    /// More › App › Updates & about.
    About,
    /// More › App › Help: the first-show guide and the keys.
    Help,
    /// Sources › People & names: who's in each picture (drawn by the app,
    /// people.rs).
    People,
}

/// The section at "area/tab/section", and what it shows.
pub(super) fn target(area: &str, tab: &str, sect: &str) -> Option<Target> {
    use Section as P;
    let custom = match (area, tab, sect) {
        ("record", "takes", _) => Some(Target::Takes),
        ("more", "app", "about") => Some(Target::About),
        ("more", "app", "help") => Some(Target::Help),
        ("sources", "people", _) => Some(Target::People),
        _ => None,
    };
    if custom.is_some() {
        return custom;
    }
    // The part of the old page each section is (its folded part's id).
    let part = match (area, tab, sect) {
        ("scenes", "auto", _) => Some("auto"),
        ("sound", "phones", _) => Some("mix_phones"),
        ("graphics", "turns", _) => Some("rotations"),
        ("record", "screens", _) => Some("screen2"),
        ("more", "control", "remote") => Some("remote"),
        ("more", "control", "streamdeck") => Some("streamdeck"),
        ("more", "control", "oscmidi") => Some("osc"),
        ("more", "shows", "shows") => Some("shows"),
        _ => None,
    };
    let s = nav::area(area)?.tabs.iter().find(|t| t.id == tab)?.sections.iter().find(|s| s.id == sect)?;
    let page: P = *s.help.first()?;
    Some(Target::Page(page, part))
}

/// Where each old Settings page lives now ("area/tab/section"): where a
/// link, ⌘K search or a problem that names the page goes.
pub(super) fn home_of(page: Section) -> &'static str {
    use Section as P;
    match page {
        P::General => "more/app/general",
        P::Sources => "sources/cameras/list",
        P::Audio => "sound/inputs/inputs",
        P::Mixing => "sound/mixer/mix",
        P::Pads => "sound/pads/pads",
        P::Syrinscape => "sound/syrinscape/syrinscape",
        P::Program => "scenes/program/picture",
        P::Switching => "scenes/switching/transition",
        P::Scenes => "scenes/scenes/list",
        P::Graphics => "graphics/titles/list",
        P::Rundown => "more/tools/rundown",
        P::Macros => "more/tools/macros",
        P::Prompter => "more/tools/prompter",
        P::Comments => "more/tools/comments",
        P::Guests => "sources/guests/guests",
        P::Captions => "graphics/captions/captions",
        P::Recording => "record/recording/quality",
        P::Streaming => "record/streaming/where",
        P::Vertical => "record/vertical/vertical",
        P::Upload => "record/upload/upload",
        P::Outputs => "record/screens/screens",
        P::Control => "more/control/remote",
        P::Shortcuts => "more/control/shortcuts",
        P::Diagnostics => "more/app/diagnostics",
    }
}

/// "area/tab/section" as indexes into nav::AREAS.
pub(super) fn indexes(path: &str) -> Option<(usize, usize, usize)> {
    let mut p = path.split('/');
    let (a, t, s) = (p.next()?, p.next()?, p.next()?);
    let ai = AREAS.iter().position(|x| x.id == a)?;
    let ti = AREAS[ai].tabs.iter().position(|x| x.id == t)?;
    let si = AREAS[ai].tabs[ti].sections.iter().position(|x| x.id == s)?;
    Some((ai, ti, si))
}

/// "Sound › Other › Syrinscape" (or "Other ▾") as "Sound › Syrinscape".
pub(super) fn without_more(text: &str) -> String {
    text.replace(" › Other ▾ › ", " › ").replace(" › Other › ", " › ")
}

/// The place a message names ("… (Sound › Syrinscape)", "in More › Show
/// tools › Rundown"), as its tab's label and indexes, for a link to it.
/// The longest name found wins, so a section beats its tab.
pub(super) fn place_named(text: &str) -> Option<(&'static str, (usize, usize, usize))> {
    let text = &without_more(text);
    let mut best: Option<(usize, &'static str, (usize, usize, usize))> = None;
    for (a, area) in AREAS.iter().enumerate().skip(1) {
        for (t, tab) in area.tabs.iter().enumerate() {
            let tab_name = format!("{} › {}", area.label, tab.label);
            let mut found = text.contains(&tab_name).then_some((tab_name.len(), 0));
            for (s, sect) in tab.sections.iter().enumerate() {
                let name = format!("{tab_name} › {}", sect.label);
                if text.contains(&name) && found.is_none_or(|(l, _)| name.len() > l) {
                    found = Some((name.len(), s));
                }
            }
            if let Some((len, s)) = found {
                if best.is_none_or(|(l, ..)| len > l) {
                    best = Some((len, tab.label, (a, t, s)));
                }
            }
        }
    }
    best.map(|(_, label, at)| (label, at))
}

pub(super) fn target_at(a: usize, t: usize, s: usize) -> Option<Target> {
    let (area, tab) = (&AREAS[a], &AREAS[a].tabs[t]);
    target(area.id, tab.id, tab.sections[s].id)
}

/// The status light's words: "All good", or how many things to look at.
pub(super) fn light_text(to_check: usize) -> String {
    match to_check {
        0 => "All good".into(),
        n => format!("{n} to check"),
    }
}

/// ⌘1…⌘7 ("Ctrl+1" on Windows): the key for an area.
fn area_key(n: u8) -> Option<KeyCombo> {
    let key = *DIGITS.get((n as usize).checked_sub(1)?)?;
    Some(KeyCombo { command: true, ..KeyCombo::plain(key) })
}

impl App {
    pub(super) fn on_show(&self) -> bool {
        self.shell.on_show()
    }

    // ---- going places ---------------------------------------------------------------

    /// Open a Settings page where it lives now (an area page), keeping any
    /// changes not applied yet; `part`: one of its folded parts, opened.
    pub(super) fn open_page(&mut self, page: Section, part: Option<&str>) {
        self.flush_live();
        match self.settings.as_mut() {
            Some(win) => win.go_to(page),
            None => self.settings = Some(self.new_settings().open_at(page)),
        }
        if let Some(p) = part {
            if let Some(win) = &self.settings {
                win.unfold(p);
            }
        }
        // The section that's this part of the page, if one is; else the page's home.
        let at = part.and_then(|p| sections().find(|&(a, t, s)| matches!(target_at(a, t, s), Some(Target::Page(pg, Some(q))) if pg == page && q == p)));
        if let Some((a, t, s)) = at.or_else(|| indexes(home_of(page))) {
            self.set_place(a, t, s);
        }
        self.shell.shown_section = Some(page);
    }

    /// Go to "area/tab/section".
    pub(super) fn go(&mut self, path: &str) {
        if let Some((a, t, s)) = indexes(path) {
            self.go_to(a, t, s);
        }
    }

    fn set_place(&mut self, a: usize, t: usize, s: usize) {
        let area = &AREAS[a];
        self.shell.area = a;
        if a != 0 {
            self.shell.last_page_area = Some(a);
            self.shell.last.insert(area.id.to_string(), (area.tabs[t].id.to_string(), area.tabs[t].sections[s].id.to_string()));
        }
    }

    /// Go to an area's tab and section (Show: its Switch or Edit layout tab).
    pub(super) fn go_to(&mut self, a: usize, t: usize, s: usize) {
        if a == 0 {
            if self.leave_page() {
                self.edit_mode = AREAS[0].tabs[t].id == "edit";
            }
            return;
        }
        self.flush_live();
        self.set_place(a, t, s);
        match target_at(a, t, s) {
            Some(Target::Page(page, part)) => {
                match self.settings.as_mut() {
                    Some(win) => win.go_to(page),
                    None => self.settings = Some(self.new_settings().open_at(page)),
                }
                if let (Some(p), Some(win)) = (part, &self.settings) {
                    win.unfold(p);
                }
                self.shell.shown_section = Some(page);
            }
            Some(Target::Takes) => self.shell.takes_looked = None,
            _ => {}
        }
    }

    /// Open an area where it was left.
    pub(super) fn go_area(&mut self, a: usize) {
        if a >= AREAS.len() {
            return;
        }
        if a == 0 {
            self.leave_page();
            return;
        }
        let (_, t, s) = place_in(a, &self.shell.last);
        self.go_to(a, t, s);
    }

    /// Back to Show. With Settings changes not applied yet, asks first
    /// (on their page); true once on Show.
    pub(super) fn leave_page(&mut self) -> bool {
        if self.shell.area == 0 {
            return true;
        }
        self.flush_live();
        if let Some(win) = self.settings.as_mut() {
            if !win.leave() {
                // The question shows on the page with the changes (where its
                // Apply is), not on whatever page is open now (review D5).
                let here = win.section();
                let page = if win.section_dirty(here) { here } else { crate::settings::Section::ALL.into_iter().find(|&s| win.section_dirty(s)).unwrap_or(here) };
                if let Some((a, t, s)) = indexes(home_of(page)) {
                    if !matches!(target_at(self.shell.area, self.place().1, self.place().2), Some(Target::Page(p, _)) if p == page) {
                        self.set_place(a, t, s);
                    }
                }
                return false;
            }
        }
        self.settings = None;
        self.shell.shown_section = None;
        self.shell.area = 0;
        true
    }

    fn place(&self) -> (usize, usize, usize) {
        self.shell.place()
    }

    /// Going somewhere else: what a page that saves as you go still has
    /// waiting (a box being typed in) is applied, at the start of the next
    /// frame (settings/live.rs).
    pub(super) fn flush_live(&mut self) {
        if let Some(a) = self.settings.as_mut().and_then(|w| w.take_live()) {
            self.deferred_settings.push(a);
        }
    }

    /// ⌘, : the area last open other than Show (Sources the first time).
    pub(super) fn open_settings(&mut self) {
        let a = self.shell.last_page_area.unwrap_or(1);
        self.go_area(a);
    }

    /// Each frame, before drawing: a page opened from elsewhere (a "Set
    /// up" link, the guide, ⌘K search, a problem's link) takes the
    /// rail and tabs to where that page lives now.
    pub(super) fn sync_shell(&mut self) {
        let now = self.settings.as_ref().map(|w| w.section());
        if now == self.shell.shown_section {
            return;
        }
        match now {
            Some(page) => {
                let here = self.place();
                let showing = self.shell.area != 0 && matches!(target_at(here.0, here.1, here.2), Some(Target::Page(p, _)) if p == page);
                if !showing {
                    if let Some((a, t, s)) = indexes(home_of(page)) {
                        self.set_place(a, t, s);
                    }
                }
                self.shell.shown_section = Some(page);
            }
            None => self.shell.shown_section = None,
        }
        // A page with no Settings left open (closed by OK, Cancel or
        // Discard): back to Show.
        if self.settings.is_none() && self.shell.area != 0 && matches!(self.page_target(), Some(Target::Page(..))) {
            self.shell.area = 0;
        }
    }

    fn page_target(&self) -> Option<Target> {
        let (a, t, s) = self.place();
        target_at(a, t, s)
    }

    /// ⌘1–⌘7 (when not given to anything else) and Esc (not while typing:
    /// that's handled in handle_keys' early return). `menu_open`: a menu is
    /// up, which Esc closes by itself.
    pub(super) fn shell_key(&mut self, combo: KeyCombo, menu_open: bool) -> bool {
        // Esc in Edit layout: done, back to Switch.
        if combo == KeyCombo::plain(egui::Key::Escape) && self.on_show() && self.edit_mode {
            if !menu_open {
                self.edit_mode = false;
            }
            return true;
        }
        if combo.command && !combo.shift && !combo.alt {
            if let Some(i) = DIGITS.iter().position(|k| *k == combo.key) {
                if let Some(a) = AREAS.iter().position(|a| a.key == Some(i as u8 + 1)) {
                    self.go_area(a);
                    return true;
                }
            }
        }
        // Esc on a page that isn't a Settings page (those ask about
        // changes themselves): back to Show.
        if combo == KeyCombo::plain(egui::Key::Escape) && !self.on_show() && !matches!(self.page_target(), Some(Target::Page(..))) {
            self.leave_page();
            return true;
        }
        false
    }

    // ---- the rail -------------------------------------------------------------------

    pub(super) fn rail_width(ctx: &egui::Context) -> f32 {
        if ctx.content_rect().width() >= RAIL_LABELS_FROM { RAIL_WIDE } else { RAIL_NARROW }
    }

    pub(super) fn rail(&mut self, ui: &mut egui::Ui) {
        let wide = ui.available_width() >= RAIL_WIDE - 1.0;
        let w = ui.available_width();
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.vertical_centered(|ui| {
            ui.add_space(6.0);
            // The logo: About and updates.
            let logo = egui::Button::image(egui::Image::new(&self.logo).max_height(26.0)).frame(false);
            if ui.add(logo).on_hover_text("About Cutaway (More › App › Updates & about)").clicked() {
                self.go("more/app/about");
            }
            self.show_menu(ui, w - 6.0);
            ui.add_space(6.0);
        });
        let (here, _, _) = self.place();
        // The areas with changes not applied yet.
        let dirty: Vec<usize> = match &self.settings {
            Some(w) if w.dirty() => Section::ALL.into_iter().filter(|p| w.section_dirty(*p)).filter_map(|p| indexes(home_of(p))).map(|(a, _, _)| a).collect(),
            _ => Vec::new(),
        };
        let update = self.update.lock_ok().as_ref().is_some_and(|r| r.version != self.cfg.ui.skip_version);
        let recording = self.engine.as_ref().is_some_and(|e| e.is_recording());
        let bottom = ui.max_rect().bottom();
        // (Closer together in a very short window, so More stays clear of them.)
        let each = (bottom - 8.0 - ui.cursor().top()) / AREAS.len() as f32 - ui.spacing().item_spacing.y;
        let item_h = (if wide { 54.0f32 } else { 44.0 }).min(each).max(24.0);
        let mut go = None;
        for (i, area) in AREAS.iter().enumerate() {
            // More sits at the bottom.
            let top = if area.id == "more" { bottom - item_h - 8.0 } else { ui.cursor().top() };
            let rect = Rect::from_min_size(pos2(ui.max_rect().left(), top), vec2(w, item_h));
            let r = ui.interact(rect, ui.make_persistent_id(("rail", area.id)), Sense::click());
            if area.id != "more" {
                ui.advance_cursor_after_rect(rect);
            }
            let on = here == i;
            let p = ui.painter();
            if on {
                p.rect_filled(rect.shrink2(vec2(6.0, 2.0)), CORNER, RAISED());
                p.rect_filled(Rect::from_min_size(rect.left_top() + vec2(0.0, 10.0), vec2(3.0, rect.height() - 20.0)), 1.5, ACCENT());
            } else if r.hovered() {
                p.rect_filled(rect.shrink2(vec2(6.0, 2.0)), CORNER, NEUTRAL_HOVER().gamma_multiply(0.5));
            }
            let color = if on { TEXT_STRONG() } else { TEXT_DIM() };
            let icon_c = if wide { rect.center_top() + vec2(0.0, 18.0) } else { rect.center() };
            draw_icon(p, area.icon, icon_c, color, recording);
            if wide {
                p.text(rect.center_bottom() - vec2(0.0, 8.0), Align2::CENTER_BOTTOM, rail_label(area.label), FontId::proportional(TEXT_SMALL), color);
            }
            // A dot: changes not applied yet in this area, or a new version (More).
            let mark = dirty.contains(&i) || (area.id == "more" && update);
            if mark {
                p.circle_filled(icon_c + vec2(12.0, -10.0), 4.0, if area.id == "more" && update { ACCENT() } else { AMBER() });
            }
            let key = area.key.and_then(area_key).map(|k| format!(" ({})", k.label())).unwrap_or_default();
            let tip = match (area.id, mark) {
                ("more", true) if update => format!("{}{key}\nA new version of Cutaway is out: More › App › Updates & about", area.label),
                (_, true) => format!("{}{key}\nChanges here aren't applied yet", area.label),
                _ => format!("{}{key}", area.label),
            };
            if r.on_hover_text(tip).clicked() {
                go = Some(i);
            }
        }
        if let Some(i) = go {
            if i == 0 && self.on_show() && self.edit_mode {
                // Show again from Edit layout: back to switching.
                self.edit_mode = false;
            }
            self.go_area(i);
        }
    }

    // ---- the top bar ----------------------------------------------------------------

    pub(super) fn top_bar(&mut self, ui: &mut egui::Ui) {
        let width = ui.available_width();
        ui.horizontal_centered(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let fit = self.status_cluster(ui, width);
                // ⌘K search, between the tabs and the status cluster.
                if fit < BarFit::NoSearch {
                    self.search_button(ui);
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| self.tab_row(ui));
            });
        });
        // The clock turns over on the minute.
        let secs_left = 60 - chrono::Timelike::second(&chrono::Local::now()) as u64;
        ui.ctx().request_repaint_after(Duration::from_secs(secs_left.clamp(1, 60)));
    }

    /// The open area's tabs, as many as fit; the rest (and the rarely used
    /// ones) under Other ▾. Then a quiet line about what's under way.
    fn tab_row(&mut self, ui: &mut egui::Ui) {
        let (a, t, _) = self.place();
        let area = &AREAS[a];
        // Show's tabs follow Edit layout (E turns it on and off too).
        let active = if a == 0 { if self.edit_mode { 1 } else { 0 } } else { t };
        let font = FontId::proportional(TEXT_STATE);
        let pad = ui.spacing().button_padding.x * 2.0 + ui.spacing().item_spacing.x;
        let width_of = |ui: &egui::Ui, text: &str| ui.painter().layout_no_wrap(text.to_string(), font.clone(), Color32::WHITE).size().x + pad;
        let more_w = width_of(ui, "Other ▾") + 12.0;
        let bar = ui.available_width();
        let widths: Vec<f32> = area.tabs.iter().map(|tab| width_of(ui, tab.label)).collect();
        // (Only a bar that needs Other ▾ keeps room for it. The last tab
        // needs no gap after it.)
        let gap = ui.spacing().item_spacing.x;
        let all_fit = area.tabs.iter().all(|tab| !tab.more) && widths.iter().sum::<f32>() - gap <= bar;
        let split = |more_w: f32| {
            let mut room = if all_fit { f32::INFINITY } else { bar - more_w };
            let (mut shown, mut under_more) = (Vec::new(), Vec::new());
            for (i, tab) in area.tabs.iter().enumerate() {
                if !tab.more && widths[i] <= room && under_more.is_empty() {
                    room -= widths[i];
                    shown.push(i);
                } else {
                    under_more.push(i);
                }
            }
            (shown, under_more)
        };
        let (mut shown, mut under_more) = split(more_w);
        if under_more.contains(&active) {
            // The menu's button has the open tab's name on it: leave room for that.
            (shown, under_more) = split(more_w.max(width_of(ui, &format!("{} ▾", area.tabs[active].label)) + 12.0));
        }
        let mut go = None;
        for &i in &shown {
            let b = egui::Button::selectable(i == active, RichText::new(area.tabs[i].label).size(TEXT_STATE)).min_size(vec2(0.0, BUTTON));
            let mut r = ui.add(b);
            if a == 0 && area.tabs[i].id == "edit" {
                let what = if self.preview_mode() { "Move and resize the frames of the scene in preview" } else { "Move and resize the frames of the scene on air" };
                r = r.on_hover_text(format!("{what}{}. Esc or Done comes back to Switch", self.key_hint(Builtin::Edit)));
            }
            if r.clicked() {
                go = Some(i);
            }
        }
        if !under_more.is_empty() {
            let current = under_more.contains(&active).then(|| area.tabs[active].label);
            let text = match current {
                // (Cut with … when even the whole row is too short for it.)
                Some(l) => format!("{} ▾", crate::settings::shorten(ui, l, font.clone(), ui.available_width() - width_of(ui, " ▾"))),
                None => "Other ▾".to_string(),
            };
            let text = RichText::new(text).size(TEXT_STATE).color(if current.is_some() { TEXT_STRONG() } else { TEXT_DIM() });
            ui.menu_button(text, |ui| {
                for &i in &under_more {
                    if ui.selectable_label(i == active, area.tabs[i].label).clicked() {
                        go = Some(i);
                        ui.close();
                    }
                }
            });
        }
        if let Some(i) = go {
            if a == 0 {
                self.edit_mode = area.tabs[i].id == "edit";
            } else {
                let s = if i == t { self.place().2 } else { 0 };
                self.go_to(a, i, s);
            }
        }
        // What's under way, in what's left (never over the status cluster).
        if let Some((text, color)) = self.note() {
            if ui.available_width() > 90.0 {
                ui.add_space(8.0);
                ui.add(egui::Label::new(RichText::new(&text).color(color).size(TEXT_BODY)).truncate()).on_hover_text(text);
            }
        }
    }

    /// A line about something under way: saving, a podcast being made,
    /// connecting, a destination down, a scheduled stream coming up.
    fn note(&self) -> Option<(String, Color32)> {
        // (While the cameras open: the Record button calls it off.)
        if self.engine.is_none() && self.record_waits() {
            return Some((super::NEXT_RECORDS.into(), ACCENT()));
        }
        let e = self.engine.as_ref()?;
        let (rec, stream, background) = {
            let st = e.status.lock_ok();
            (st.rec.clone(), st.stream.clone(), st.background.clone())
        };
        if matches!(rec, RecState::Finalizing { .. }) {
            let next = e.status.lock_ok().rec_next.then_some(super::NEXT_RECORDS);
            return rec.saving_line(next).map(|l| (l, ACCENT()));
        }
        if let Some((what, f)) = &background {
            return Some((format!("{what}… {:.0}%", f * 100.0), ACCENT()));
        }
        if e.is_streaming() && !stream.stopping {
            let live = stream.destinations.iter().filter(|d| d.state == DestState::Live).count();
            let total = stream.destinations.iter().filter(|d| d.state != DestState::Off).count();
            let connecting: Vec<&str> = stream.destinations.iter().filter(|d| matches!(d.state, DestState::Connecting | DestState::Retrying { .. })).map(|d| d.name.as_str()).collect();
            if let Some(e) = &stream.error {
                return Some((e.clone(), ERROR()));
            }
            if live == 0 && connecting.is_empty() && total > 0 {
                return Some(("The stream isn't reaching anyone: see the Stream panel".into(), ERROR()));
            }
            if live == 0 && !connecting.is_empty() {
                return Some((format!("Connecting to {}", connecting.join(", ")), LIVE_SOFT()));
            }
            if live < total {
                return Some((format!("{live} of {total} destinations live: see the Stream panel"), AMBER()));
            }
            return None;
        }
        self.scheduled_line()
    }

    // ---- the status cluster ---------------------------------------------------------

    /// Right to left: LIVE, ✂ Clip, ◆ Marker, REC, the clock, the time left,
    /// the status light, and "Typing" when a box has the keyboard. Drawn
    /// first, so the tabs only get what it leaves: it never moves or
    /// overlaps anything. In a short bar (a small window, or a big interface
    /// size) things go one by one, in a set order: see [`BarFit`], which it
    /// returns.
    fn status_cluster(&mut self, ui: &mut egui::Ui, bar_width: f32) -> BarFit {
        let roomy = bar_width >= 1100.0;
        let card = self.engine.as_ref().map(|e| {
            let st = e.status.lock_ok();
            (matches!(st.rec, RecState::Recording { .. }), st.last_take.clone())
        });
        if let Some((recording, last)) = &card {
            self.tick_take_card(*recording, last.as_ref());
        }
        let Some(engine) = &self.engine else {
            self.status_light(ui, true, None);
            return BarFit::All;
        };
        let (rec, stream, markers, disk, backup, silent) = {
            let st = engine.status.lock_ok();
            (st.rec.clone(), st.stream.clone(), st.markers, st.disk.clone(), st.backup_disk.clone(), st.health.silent_secs)
        };
        let streaming = engine.is_streaming();
        let take_markers = engine.take_markers();
        let clock = super::clock_text(chrono::Local::now().naive_local().time(), self.cfg.ui.clock_12h);
        let left = disk.as_ref().map(|d| match d.left_text() {
            Some(left) => (left, Some(d.free_text())),
            None => (d.free_text(), None),
        });
        let has_live = streaming || stream.stopping || self.cfg.streaming.destinations.iter().any(|d| d.enabled);
        let fit = BarFit::of(bar_width, &BarWidths::measure(ui, has_live, roomy, &clock, left.as_ref().map(|(a, b)| (a.as_str(), b.as_deref()))));
        let slim = fit >= BarFit::SlimPills;

        // ---- LIVE (once there's somewhere to stream to)
        self.live_pill(ui, &stream, streaming, roomy, slim);

        // ---- ✂ and ◆ (always there, so REC never moves when a take
        // starts or stops; they only work while recording), then REC
        let mut marker_clicked = false;
        let mut clip_clicked = false;
        let mut clip_secs: Option<u32> = None;
        let mut clip_settings = false;
        let mut named = false;
        let recording = matches!(rec, RecState::Recording { .. });
        let clip_seconds = self.cfg.output.clip_seconds;
        let mut find = false;
        // ▾ beside ✂: a clip of another length (as `clip:N` does).
        let mut clip_menu = |ui: &mut egui::Ui| {
            ui.label(RichText::new("✂ Clip the last").color(TEXT_DIM()).size(TEXT_SMALL));
            for secs in [10, 30, 60] {
                if ui.button(format!("{secs} seconds")).on_hover_text(format!("Save the last {secs} seconds as a clip")).clicked() {
                    clip_secs = Some(secs);
                    ui.close();
                }
            }
            ui.separator();
            if ui.button("Clip settings ›").on_hover_text("Record & stream › Quality and files: how long ✂ Clip itself saves").clicked() {
                clip_settings = true;
                ui.close();
            }
        };
        // ▾ beside ◆: this recording's markers.
        let named_hint = self.key_hint(Builtin::NamedMarker);
        let named_key = self.key_label_or(Builtin::NamedMarker, "");
        let mark_tip = format!(
            "Mark this moment{}: becomes a chapter and a timeline marker.{}",
            self.key_hint(Builtin::Marker),
            if named_key.is_empty() { " ▾ adds one and asks for its name".to_string() } else { format!(" {named_key} (or ▾) adds one and asks for its name") }
        );
        let clip_tip = format!("Save the last {clip_seconds} seconds as a clip in the recording's Clips folder{}", self.key_hint(Builtin::Clip));
        let find_hint = self.key_hint(Builtin::Search);
        let open_list = std::mem::take(&mut self.test_marker_list);
        let idle = "Works while recording";
        if fit >= BarFit::OneMenu {
            // No room for the two: both, and search, under one ⋯.
            let more = ui.add(egui::Button::new("⋯").min_size(vec2(BAR_MENU, BUTTON)));
            if open_list {
                egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&more));
            }
            egui::Popup::from_toggle_button_response(&more).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
              // (It scrolls: a window short of room for the bar is short of height too.)
              let tall = (ui.ctx().content_rect().height() - TOP_BAR - 24.0).max(120.0);
              egui::ScrollArea::vertical().max_height(tall).show(ui, |ui| {
                ui.add_enabled_ui(recording, |ui| {
                    if ui.button(if markers == 0 { "◆ Marker".to_string() } else { format!("◆ Marker ({markers})") }).on_hover_text(&mark_tip).on_disabled_hover_text(idle).clicked() {
                        marker_clicked = true;
                        ui.close();
                    }
                    if ui.button("✂ Clip").on_hover_text(&clip_tip).on_disabled_hover_text(idle).clicked() {
                        clip_clicked = true;
                        ui.close();
                    }
                    ui.separator();
                    clip_menu(ui);
                    ui.separator();
                    if ui.button(format!("◆ Named marker…{named_hint}")).on_hover_text("Add a marker now, then type its name").on_disabled_hover_text(idle).clicked() {
                        named = true;
                        ui.close();
                    }
                });
                if recording {
                    self.marker_list(ui, &take_markers);
                }
                if fit >= BarFit::NoSearch {
                    ui.separator();
                    if ui.button(format!("Search…{find_hint}")).on_hover_text("Search settings, pages and the Show screen").clicked() {
                        find = true;
                        ui.close();
                    }
                }
              });
            });
            deskkeys::is_a_panel(ui.ctx(), egui::Popup::default_response_id(&more));
            more.on_hover_text("Markers and clips of this recording");
        } else {
            let words = fit < BarFit::NoWords;
            ui.scope(|ui| {
                if !recording {
                    ui.disable();
                }
                let gap = ui.spacing().item_spacing.x;
                ui.spacing_mut().item_spacing.x = 2.0;
                let lengths = ui.add(egui::Button::new("▾").min_size(vec2(22.0, BUTTON))).on_hover_text("A clip of another length: the last 10, 30 or 60 seconds").on_disabled_hover_text(format!("{idle}: a clip of the last 10, 30 or 60 seconds"));
                egui::Popup::menu(&lengths).show(|ui| clip_menu(ui));
                ui.spacing_mut().item_spacing.x = gap;
                if ui
                    .add(egui::Button::new(if words { "✂ Clip" } else { "✂" }).min_size(vec2(0.0, BUTTON)))
                    .on_hover_text(clip_tip)
                    .on_disabled_hover_text(format!("{idle}: saves the last {clip_seconds} seconds as a clip"))
                    .clicked()
                {
                    clip_clicked = true;
                }
                ui.spacing_mut().item_spacing.x = 2.0;
                let list = ui.add(egui::Button::new("▾").min_size(vec2(22.0, BUTTON))).on_hover_text("This recording's markers: name one, rename or take them out").on_disabled_hover_text(format!("{idle}: this recording's markers"));
                let mtext = match (words, roomy, markers) {
                    (true, _, 0) => "◆ Marker".to_string(),
                    (true, true, n) => format!("◆ Marker ({n})"),
                    (true, false, n) => format!("◆ Marker {n}"),
                    (false, _, 0) => "◆".to_string(),
                    (false, _, n) => format!("◆ {n}"),
                };
                if ui
                    .add(egui::Button::new(mtext).min_size(vec2(0.0, BUTTON)))
                    .on_hover_text(mark_tip)
                    .on_disabled_hover_text(format!("{idle}: marks the moment as a chapter and a timeline marker"))
                    .clicked()
                {
                    marker_clicked = true;
                }
                ui.spacing_mut().item_spacing.x = gap;
                if open_list {
                    egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&list));
                }
                egui::Popup::from_toggle_button_response(&list).close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside).show(|ui| {
                    if ui.button(format!("◆ Named marker…{named_hint}")).on_hover_text("Add a marker now, then type its name").clicked() {
                        named = true;
                        ui.close();
                    }
                    ui.separator();
                    self.marker_list(ui, &take_markers);
                });
                deskkeys::is_a_panel(ui.ctx(), egui::Popup::default_response_id(&list));
            });
        }
        let rec_rect = self.rec_pill(ui, &rec, roomy, slim);
        if self.on_show() {
            if let Some((_, last)) = &card {
                self.take_card(ui.ctx(), rec_rect, last.as_ref());
            }
        }
        // A small "no sound" beside REC while the recording mix is silent
        // (after a while it's a problem and an alert too: see health.rs).
        if let Some(s) = silent.filter(|s| *s >= crate::engine::health::SILENT_BADGE_SECS) {
            let r = egui::Frame::new()
                .fill(AMBER_DIM())
                .stroke(Stroke::new(1.0, AMBER()))
                .corner_radius(10.0)
                .inner_margin(egui::Margin::symmetric(8, 2))
                .show(ui, |ui| match fit < BarFit::NoWords {
                    true => ui.label(RichText::new("no sound").strong().size(TEXT_BODY).color(TEXT_STRONG())),
                    // (On two lines in a short bar.)
                    false => ui.label(RichText::new("no\nsound").strong().size(TEXT_SMALL).color(TEXT_STRONG())),
                })
                .response;
            r.on_hover_text(format!(
                "The recording has had no sound for {}. Check the mics are on (ON in the audio column), turned up and plugged in",
                crate::engine::health::silent_text(s)
            ));
        }

        // ---- the clock
        if fit < BarFit::NoClock {
            ui.add_space(4.0);
            // A plain label: 12- or 24-hour time is in More › App › General
            // (a stray click here mustn't change it).
            ui.add(egui::Label::new(RichText::new(&clock).size(TEXT_STATE).color(TEXT_DIM())).selectable(false))
                .on_hover_text("The time here. 12- or 24-hour time: More › App › General");
        }

        // ---- the time left on the drive
        if let Some((d, (first, second))) = disk.as_ref().zip(left.clone()).filter(|_| fit < BarFit::NoDrive) {
            let color = if d.low() { AMBER() } else { TEXT_STRONG() };
            let mut tip = format!(
                "Recording to {}\n{} of {} ({})",
                d.path.display(),
                d.describe(),
                crate::util::human_size(d.total),
                if d.measured { "time left from this recording's real write rate" } else { "time left estimated from your recording settings" }
            );
            if let Some(b) = &backup {
                tip.push_str(&format!("\nBackup drive: {}", b.describe()));
            }
            // Two lines, measured first so it gets its whole width (never cut short).
            let font = |size| FontId::proportional(size);
            let g1 = ui.painter().layout_no_wrap(first.clone(), font(TEXT_BODY), color);
            let g2 = second.as_ref().map(|t| ui.painter().layout_no_wrap(t.clone(), font(TEXT_SMALL), TEXT_DIM()));
            let w = g1.size().x.max(g2.as_ref().map(|g| g.size().x).unwrap_or(0.0));
            let (rect, r) = ui.allocate_exact_size(vec2(w, 40.0), Sense::hover());
            match g2 {
                Some(g2) => {
                    let top = rect.center().y - (g1.size().y + g2.size().y) / 2.0;
                    ui.painter().galley(pos2(rect.right() - g1.size().x, top), g1.clone(), color);
                    ui.painter().galley(pos2(rect.right() - g2.size().x, top + g1.size().y), g2, TEXT_DIM());
                }
                None => {
                    ui.painter().galley(pos2(rect.right() - g1.size().x, rect.center().y - g1.size().y / 2.0), g1, color);
                }
            }
            r.on_hover_text(tip);
        }

        // ---- the light (its tip has what the bar had no room for), and
        // "Typing"
        let mut unseen = Vec::new();
        if fit >= BarFit::NoClock {
            unseen.push(clock);
        }
        if let Some((first, second)) = left.filter(|_| fit >= BarFit::NoDrive) {
            unseen.push(second.map_or(first.clone(), |s| format!("{first}, {s}")));
        }
        self.status_light(ui, fit < BarFit::ShortLight, (!unseen.is_empty()).then(|| unseen.join("  ·  ")));
        if ui.ctx().text_edit_focused() {
            ui.label(RichText::new(if fit < BarFit::ShortLight { "⌨ Typing" } else { "⌨" }).color(AMBER()).size(TEXT_BODY))
                .on_hover_text("A box has the keyboard, so number keys, Space and the rest type into it. Press Esc or click elsewhere to use your show keys again.");
        }

        if marker_clicked {
            match self.add_marker(None) {
                Ok(n) => self.toast(format!("{n} added"), false),
                Err(e) => self.toast(e, true),
            }
        }
        if named {
            self.named_marker();
        }
        if clip_clicked || clip_secs.is_some() {
            match self.run_action(Action::Clip(clip_secs)) {
                Ok(m) => self.toast(m, false),
                Err(e) => self.toast(e, true),
            }
        }
        if clip_settings {
            self.go("record/recording/quality");
        }
        if let Some(p) = self.engine.as_ref().and_then(|e| e.replay.problem()) {
            if self.replay_problem.as_deref() != Some(p.as_str()) {
                self.replay_problem = Some(p.clone());
                self.toast(p, true);
            }
        }
        if find {
            self.toggle_search();
        }
        fit
    }

    /// A marker now, and a box to type its name (as Shift+M).
    pub(super) fn named_marker(&mut self) {
        match self.engine.as_ref().map(|e| e.add_marker_now(None)) {
            Some(Ok(m)) => self.marker_name = Some((m.at, m.name, String::new())),
            Some(Err(err)) => self.toast(format!("{err:#}"), true),
            None => {}
        }
    }

    /// REC: "● Record" until a recording starts; then the time, with "hold to
    /// stop" written under it all the time (a click never stops a recording);
    /// "Saving 40%" while it finishes. Returns where it is (for the recording card).
    fn rec_pill(&mut self, ui: &mut egui::Ui, rec: &RecState, roomy: bool, slim: bool) -> Rect {
        let w = pill_width(roomy, slim);
        // Click and drag, so egui still reports a press past 0.8 s or a few
        // points of movement (see hold.rs); a click still records.
        let recording = matches!(rec, RecState::Recording { .. });
        let mut held = self.rec_hold;
        let (rect, r, step) = super::hold::hold_area(ui, vec2(w, 40.0), &mut held, REC_HOLD_SECS, recording && self.test_hold);
        if recording {
            self.rec_hold = held;
        }
        let p = ui.painter().clone();
        let radius = 20.0;
        match rec {
            RecState::Recording { since, folder } => {
                let t = since.elapsed();
                // Solid red while recording, so it's obvious at a glance.
                p.rect_filled(rect, radius, REC_LIVE());
                p.rect_stroke(rect, radius, Stroke::new(1.5, REC_EDGE()), StrokeKind::Inside);
                let pulse = 0.55 + 0.45 * ((t.as_secs_f32() * std::f32::consts::PI).cos() * 0.5 + 0.5);
                p.circle_filled(rect.left_center() + vec2(18.0, 0.0), 6.0, Color32::WHITE.gamma_multiply(pulse));
                let fill_to = |f: f32| {
                    // A red fill grows across the pill while it's held (see-through, so the text reads).
                    let fill = Rect::from_min_size(rect.min, vec2(rect.width() * f, rect.height()));
                    p.with_clip_rect(fill).rect_filled(rect, radius, REC_HOLD());
                };
                match step {
                    HoldStep::Holding(f) => {
                        fill_to(f);
                        ui.ctx().request_repaint();
                    }
                    HoldStep::Done => {
                        fill_to(1.0);
                        if let Some(e) = &self.engine {
                            e.stop_recording();
                        }
                    }
                    // Let go too soon: nothing happens, but the hint lights up.
                    HoldStep::LetGo => self.rec_hint_until = Some(Instant::now() + Duration::from_millis(1500)),
                    HoldStep::Up | HoldStep::Spent => {}
                }
                let text_x = rect.left() + 32.0;
                super::bold_text(&p, pos2(text_x, rect.center().y - 7.0), Align2::LEFT_CENTER, &if slim { fmt_clock(t) } else { format!("REC {}", fmt_clock(t)) }, TEXT_STATE, Color32::WHITE);
                let hint_lit = self.rec_hold.active() || self.rec_hint_until.is_some_and(|u| Instant::now() < u);
                p.text(pos2(text_x, rect.center().y + 9.0), Align2::LEFT_CENTER, "hold to stop", FontId::proportional(TEXT_SMALL), if hint_lit { Color32::WHITE } else { Color32::from_white_alpha(228) });
                ui.ctx().request_repaint_after(Duration::from_millis(50));
                r.on_hover_text(format!("Hold for a second to stop recording (the key{} asks first)\nRecording to {}", self.key_hint(Builtin::Record), folder.display()));
            }
            RecState::Finalizing { folder, done, .. } => {
                p.rect_filled(rect, radius, RAISED());
                // A bar along the bottom fills as it goes.
                let bar = Rect::from_min_size(rect.left_bottom() - vec2(-14.0, 5.0), vec2(rect.width() - 28.0, 3.0));
                p.rect_filled(Rect::from_min_size(bar.min, vec2(bar.width() * done.clamp(0.02, 1.0), bar.height())), 1.5, ACCENT());
                // A glint runs along it, so a long wait doesn't look stuck.
                let at = bar.left() + (ui.input(|i| i.time) * 0.5).fract() as f32 * (bar.width() - 12.0);
                p.rect_filled(Rect::from_min_size(pos2(at, bar.top()), vec2(12.0, bar.height())), 1.5, TEXT_DIM());
                let next = self.engine.as_ref().is_some_and(|e| e.status.lock_ok().rec_next);
                let up = if next { 8.0 } else { 2.0 };
                p.text(rect.center() - vec2(0.0, up), Align2::CENTER_CENTER, format!("Saving {:.0}%", done * 100.0), FontId::proportional(TEXT_STATE), TEXT_STRONG());
                if next {
                    p.text(rect.center() + vec2(0.0, 7.0), Align2::CENTER_CENTER, "then records", FontId::proportional(TEXT_SMALL), TEXT_DIM());
                }
                let press = if next { "The next recording starts as soon as this one is saved. Click to call it off." } else { "Click to start the next recording as soon as this one is saved." };
                let step = rec.saving_line(None).unwrap_or_default();
                if r.on_hover_text(format!("{step}\nFinishing the recording in {}\n{press}", folder.display())).clicked() {
                    self.toggle_record();
                }
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
            RecState::Idle => {
                self.rec_hold.reset();
                let fill = if r.hovered() { NEUTRAL_HOVER() } else { RAISED() };
                // Grey when idle: red means recording (and on air) only.
                p.rect_filled(rect, radius, fill);
                p.rect_stroke(rect, radius, Stroke::new(1.5, LINE()), StrokeKind::Inside);
                p.circle_filled(rect.left_center() + vec2(18.0, 0.0), 6.0, TEXT_DIM());
                super::bold_text(&p, pos2(rect.left() + 32.0, rect.center().y), Align2::LEFT_CENTER, "Record", TEXT_STATE, TEXT_STRONG());
                if r.on_hover_text(format!("Record every source, the program and the audio{}", self.key_hint(Builtin::Record))).clicked() {
                    self.toggle_record();
                }
            }
        }
        // (The named-marker box opens under ◆ Marker, just right of here.)
        self.rec_rect = Some(rect);
        rect
    }

    /// LIVE: "◉ Go live" once there's somewhere to stream to; "Going live…"
    /// until a destination is really on air; then the time on air.
    fn live_pill(&mut self, ui: &mut egui::Ui, stream: &crate::engine::streamer::StreamStatus, streaming: bool, roomy: bool, slim: bool) {
        let w = pill_width(roomy, slim);
        let pill = |text: RichText, fill: Color32| egui::Button::new(text).fill(fill).min_size(vec2(w, 40.0)).corner_radius(20.0);
        if stream.stopping {
            ui.add_enabled(false, pill(RichText::new("Ending…").size(TEXT_STATE).color(TEXT_STRONG()), RAISED()));
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        } else if streaming {
            let live = stream.destinations.iter().filter(|d| d.state == DestState::Live).count();
            let total = stream.destinations.iter().filter(|d| d.state != DestState::Off).count();
            match stream.live_clock_from() {
                // Nothing's on air yet: say so, not "LIVE".
                None => {
                    let time = ui.input(|i| i.time) as f32;
                    let pulse = ((time * 3.0).sin() + 1.0) * 0.5;
                    let fill = LIVE_DIM().lerp_to_gamma(LIVE_GLOW(), pulse);
                    let text = if slim { "◉ Starting".to_string() } else { format!("◉ Going live{}", super::waiting::ellipsis(time)) };
                    if ui.add(pill(RichText::new(text).size(TEXT_STATE).strong().color(Color32::WHITE), fill)).on_hover_text("Connecting. Click to stop.").clicked() {
                        self.toggle_stream();
                    }
                    ui.ctx().request_repaint_after(Duration::from_millis(50));
                }
                Some(on_air) => {
                    let fill = if live == total && total > 0 { LIVE() } else { LIVE_TROUBLE() };
                    let text = if slim { format!("◉ {}", fmt_clock(on_air.elapsed())) } else { format!("◉ LIVE {}", fmt_clock(on_air.elapsed())) };
                    if ui.add(pill(RichText::new(text).size(TEXT_STATE).strong().color(Color32::WHITE), fill)).on_hover_text(format!("{live} of {total} destinations live. Click to end the stream.")).clicked() {
                        self.toggle_stream();
                    }
                    ui.ctx().request_repaint_after(Duration::from_millis(250));
                }
            }
        } else if self.cfg.streaming.destinations.iter().any(|d| d.enabled) {
            let btn = pill(RichText::new("◉ Go live").size(TEXT_STATE).strong().color(LIVE_SOFT()), RAISED()).stroke(Stroke::new(1.5, LIVE_EDGE()));
            let names: Vec<String> = self.cfg.streaming.destinations.iter().filter(|d| d.enabled).map(|d| d.name.clone()).collect();
            if ui.add(btn).on_hover_text(format!("Stream to {}", names.join(", "))).clicked() {
                self.toggle_stream();
            }
        }
        // (Nowhere to stream to: nothing here. Record & stream › Streaming sets it up.)
    }

    // ---- the status light -----------------------------------------------------------

    /// What the light counts: problems now, and warnings in the log not
    /// looked at yet.
    fn to_check(&self) -> (Vec<String>, usize) {
        let mut problems = Vec::new();
        if let Some(err) = &self.engine_error {
            problems.push(format!("The show couldn't start: {err}"));
        }
        let Some(e) = &self.engine else { return (problems, 0) };
        let st = e.status.lock_ok();
        if let Some(f) = &st.fatal {
            problems.push(format!("Save what you can and restart Cutaway: {f}"));
        }
        problems.extend(st.health.problems());
        if let Some(r) = &st.rec_failed {
            problems.push(format!("Recording: {r}"));
        }
        if let Some(d) = st.disk.as_ref().filter(|d| d.low()) {
            problems.push(format!("Recording drive: {}", d.describe()));
        }
        if let Some(b) = st.backup_disk.as_ref().filter(|b| b.free < crate::engine::health::MIN_START_BYTES) {
            problems.push(format!("Backup drive: {}", b.describe()));
        }
        let warnings = st.log.iter().filter(|l| l.level != LogLevel::Info && l.seq > self.log_seen).count();
        (problems, warnings)
    }

    /// One light for Health and the Log: "All good" or "N to check". Click
    /// for what's going on now, the log, and the two checks (Check cameras
    /// and the pre-show check, with its tick). Without `words` (a short bar)
    /// it's the dot and the number; `unseen` is what else the bar left out.
    fn status_light(&mut self, ui: &mut egui::Ui, words: bool, unseen: Option<String>) {
        let (problems, warnings) = self.to_check();
        let n = problems.len() + warnings;
        let color = if n == 0 { GREEN() } else { AMBER() };
        let text = if words { light_text(n) } else if n == 0 { "OK".to_string() } else { n.to_string() };
        let galley_w = ui.painter().layout_no_wrap(text.clone(), FontId::proportional(TEXT_BODY), Color32::WHITE).size().x;
        let (rect, r) = ui.allocate_exact_size(vec2(galley_w + 34.0, 30.0), Sense::click());
        let open = egui::Popup::is_id_open(ui.ctx(), egui::Popup::default_response_id(&r));
        let p = ui.painter();
        if r.hovered() || open {
            p.rect_filled(rect, 15.0, RAISED());
        }
        p.circle_filled(rect.left_center() + vec2(14.0, 0.0), 5.0, color);
        p.text(rect.left_center() + vec2(26.0, 0.0), Align2::LEFT_CENTER, &text, FontId::proportional(TEXT_BODY), if n == 0 { TEXT_DIM() } else { AMBER() });
        let tip = match (problems.len(), warnings) {
            (0, 0) => "Sources, drives, files and sound are fine. Click for details, the log and the checks".to_string(),
            (p, 0) => format!("{p} problem{} now. Click to see", if p == 1 { "" } else { "s" }),
            (0, w) => format!("{w} new warning{} in the log. Click to see", if w == 1 { "" } else { "s" }),
            (p, w) => format!("{p} problem{} now and {w} new warning{} in the log. Click to see", if p == 1 { "" } else { "s" }, if w == 1 { "" } else { "s" }),
        };
        let tip = match unseen {
            Some(more) => format!("{tip}\n{more}"),
            None => tip,
        };
        let r = r.on_hover_text(tip);
        if r.clicked() && !open {
            // Open where there's something to see.
            self.shell.status_tab = if problems.is_empty() && warnings > 0 { StatusTab::Log } else { StatusTab::Now };
        }
        if let Some(tab) = self.shell.open_status.take() {
            self.shell.status_tab = tab;
            egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&r));
        }
        let (mut check, mut cameras) = (false, false);
        egui::Popup::from_toggle_button_response(&r)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .width(500.0)
            .show(|ui| {
                ui.set_width(500.0);
                // Looking at the popup counts as having seen what's new in the log.
                if let Some(e) = &self.engine {
                    self.log_seen = e.status.lock_ok().logged;
                }
                ui.horizontal(|ui| {
                    let now = if problems.is_empty() { "Now".to_string() } else { format!("Now ({})", problems.len()) };
                    if ui.add(egui::Button::selectable(self.shell.status_tab == StatusTab::Now, now)).clicked() {
                        self.shell.status_tab = StatusTab::Now;
                    }
                    let log = if warnings == 0 { "Log".to_string() } else { format!("Log ({warnings})") };
                    if ui.add(egui::Button::selectable(self.shell.status_tab == StatusTab::Log, log)).clicked() {
                        self.shell.status_tab = StatusTab::Log;
                    }
                });
                ui.separator();
                // Each tab scrolls when the window is too short for it, so the
                // checks stay in it (190: the tabs above and the checks below).
                let room = (ui.ctx().content_rect().bottom() - rect.bottom() - 190.0).max(120.0);
                match self.shell.status_tab {
                    StatusTab::Now => {
                        let font = egui::TextStyle::Body.resolve(ui.style());
                        let listed: f32 = problems.iter().map(|p| ui.painter().layout(format!("⚠ {p}"), font.clone(), AMBER(), ui.available_width()).size().y + ui.spacing().item_spacing.y).sum();
                        egui::ScrollArea::vertical().id_salt("status_now").max_height((300.0 + listed).min(room)).show(ui, |ui| {
                            for p in &problems {
                                ui.label(RichText::new(format!("⚠ {p}")).color(AMBER()));
                            }
                            if !problems.is_empty() {
                                ui.add_space(4.0);
                                ui.separator();
                            }
                            self.health_body(ui);
                        });
                    }
                    StatusTab::Log => self.log_panel(ui, room - 30.0),
                }
                // Checks: the two things to run before a show, each one click away.
                ui.separator();
                ui.label(RichText::new("Checks").size(TEXT_SMALL).color(TEXT_DIM()));
                egui::Grid::new("status_checks").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
                    if ui.button("Check cameras…").on_hover_text("Opens on Sources › All sources. Advice only: it changes nothing itself").clicked() {
                        cameras = true;
                        ui.close();
                    }
                    ui.label(RichText::new(CHECK_CAMERAS_HINT).size(TEXT_SMALL).color(TEXT_DIM()));
                    ui.end_row();
                    if ui.button("Pre-show check").on_hover_text("Runs it now").clicked() {
                        check = true;
                        ui.close();
                    }
                    ui.label(RichText::new(PRE_SHOW_CHECK_HINT).size(TEXT_SMALL).color(TEXT_DIM()));
                    ui.end_row();
                    ui.label("");
                    let mut always = self.cfg.ui.check_before_start;
                    if ui.tick_box(&mut always, PRE_SHOW_CHECK_TICK).on_hover_text(crate::settings::pre_show_check_help()).changed() {
                        self.remember(super::undo::Kind::Settings, "Pre-show check before starting");
                        self.cfg.ui.check_before_start = always;
                        self.cfg_dirty = true;
                    }
                    ui.end_row();
                });
                ui.ctx().request_repaint_after(Duration::from_millis(500));
            });
        deskkeys::is_a_panel(ui.ctx(), egui::Popup::default_response_id(&r));
        if check {
            self.start_precheck(None);
        }
        if cameras {
            self.open_camera_check();
        }
    }

    /// Check cameras, opened on Sources › All sources as its button there
    /// does (from the status light's Checks and the first-show guide).
    pub(super) fn open_camera_check(&mut self) {
        self.go("sources/cameras/list");
        if let Some(win) = self.settings.as_mut() {
            win.want_camcheck();
        }
    }

    /// The right-click menu of the bank's Replay button: play the last
    /// seconds again, on air, slowed down or from one camera, with how many
    /// seconds (as `replay:N` does) and a link to its settings.
    pub(super) fn replay_menu(&mut self, ui: &mut egui::Ui) {
        let recording = self.engine.as_ref().is_some_and(|e| e.is_recording());
        let replaying = self.engine.as_ref().is_some_and(|e| e.replay.playing());
        let mut cmd = None;
        if recording || replaying {
            cmd = self.replay_picks(ui, true);
        } else {
            ui.label(RichText::new("Replay plays the last seconds again, on air, while you're recording.").size(TEXT_SMALL).color(TEXT_DIM()));
        }
        ui.separator();
        if ui.button("Replay settings ›").on_hover_text("Scenes › Switching: how long, which angle, slow motion").clicked() {
            self.open_page(Section::Switching, Some("replay"));
            ui.close();
        }
        if cmd.is_some() {
            ui.close();
        }
        self.run_replay_pick(cmd);
    }

    /// Replay's buttons: Replay (or Stop), Slow, which angle, and with
    /// `lengths` the last 5 / 10 / 20 / 30 seconds.
    fn replay_picks(&mut self, ui: &mut egui::Ui, lengths: bool) -> Option<control::ReplayCmd> {
        let replaying = self.engine.as_ref().is_some_and(|e| e.replay.playing());
        if replaying {
            let stop = ui.add(egui::Button::new(RichText::new("Stop replay").color(Color32::WHITE)).fill(ON_AIR_DIM())).clicked();
            return stop.then_some(control::ReplayCmd::Stop);
        }
        let angles: Vec<String> = self.engine.as_ref().map(|e| e.sources.iter().filter(|s| s.record || s.crop_of.is_some()).map(|s| s.name.clone()).collect()).unwrap_or_default();
        let mut play: Option<(Option<u32>, Option<control::ReplayAngle>)> = None;
        if ui.button("Replay").on_hover_text(format!("Play the last {:.0} seconds again, on air", self.cfg.replay.seconds)).clicked() {
            play = Some((None, None));
        }
        ui.tick_box(&mut self.replay_slow, "Slow");
        ui.label(RichText::new("from").color(TEXT_DIM()));
        if ui.small_button("Program").clicked() {
            play = Some((None, Some(control::ReplayAngle::Program)));
        }
        for a in &angles {
            if ui.small_button(a).clicked() {
                play = Some((None, Some(control::ReplayAngle::Source(control::Target::Name(a.clone())))));
            }
        }
        if angles.len() >= 2 && ui.small_button(format!("Every angle ({})", angles.len().min(4))).clicked() {
            play = Some((None, Some(control::ReplayAngle::Quad)));
        }
        if lengths {
            ui.label(RichText::new("the last").color(TEXT_DIM()));
            for secs in [5, 10, 20, 30] {
                if ui.small_button(format!("{secs} s")).clicked() {
                    play = Some((Some(secs), None));
                }
            }
        }
        play.map(|(seconds, angle)| control::ReplayCmd::Play { seconds: seconds.map(|s: u32| s as f32), slow: self.replay_slow, angle })
    }

    fn run_replay_pick(&mut self, cmd: Option<control::ReplayCmd>) {
        if let Some(cmd) = cmd {
            if let Err(e) = self.run_action(Action::Replay(cmd)) {
                self.toast(e, true);
            }
        }
    }

    // ---- area pages -----------------------------------------------------------------

    /// The open area's page (any area but Show): its section's Settings page,
    /// or the takes, About or Help.
    pub(super) fn area_page(&mut self, ui: &mut egui::Ui) {
        // (Rows as tall as a button from the start, as in Settings: words
        // before a button sat higher than it.)
        ui.spacing_mut().interact_size.y = crate::settings::button_height(ui.ctx(), ui.style());
        crate::settings::note_page_width(ui);
        let (a, t, s) = self.place();
        let tab = &AREAS[a].tabs[t];
        let here = target_at(a, t, s);
        // The tab's sections, when they show different things.
        let targets: Vec<Option<Target>> = (0..tab.sections.len()).map(|i| target_at(a, t, i)).collect();
        let mut distinct = targets.clone();
        distinct.dedup();
        if distinct.len() > 1 {
            let mut go = None;
            crate::settings::row(ui, |ui| {
                for (i, sect) in tab.sections.iter().enumerate() {
                    if ui.add(egui::Button::selectable(i == s, RichText::new(sect.label).size(TEXT_BODY)).min_size(vec2(0.0, 26.0))).clicked() && i != s {
                        go = Some(i);
                    }
                }
            });
            if let Some(i) = go {
                self.go_to(a, t, i);
                return;
            }
            ui.separator();
        }
        match here {
            Some(Target::Page(page, part)) => {
                if self.settings.is_none() {
                    self.settings = Some(self.new_settings().open_at(page));
                    self.shell.shown_section = Some(page);
                }
                if AREAS[a].tabs[t].sections[s].id == "general" || (page == Section::Graphics && AREAS[a].tabs[t].id == "timers") {
                    self.clock_choice(ui);
                }
                if AREAS[a].tabs[t].id == "screens" {
                    self.second_screen_now(ui);
                }
                if matches!(page, Section::General | Section::Control) {
                    if let Some(win) = self.settings.as_mut() {
                        win.set_part_only(part);
                    }
                }
                if page == Section::Sources {
                    let view = match AREAS[a].tabs[t].id {
                        "closeups" => crate::settings::SourcesView::CloseUps,
                        "network" => crate::settings::SourcesView::Network,
                        "media" => crate::settings::SourcesView::Media,
                        _ => crate::settings::SourcesView::Cameras,
                    };
                    let remembered = self.shell.picked.get("sources").cloned();
                    if let Some(win) = self.settings.as_mut() {
                        win.set_sources_view(view);
                        if let Some(name) = remembered {
                            win.restore_source(&name);
                        }
                    }
                }
                if page == Section::Graphics {
                    let view = match AREAS[a].tabs[t].id {
                        "timers" => crate::settings::GraphicsView::Timers,
                        "turns" => crate::settings::GraphicsView::Turns,
                        "web" => crate::settings::GraphicsView::Web,
                        _ => crate::settings::GraphicsView::Titles,
                    };
                    let remembered = self.shell.picked.get("graphics").cloned();
                    if let Some(win) = self.settings.as_mut() {
                        win.set_graphics_view(view);
                        if let Some(name) = remembered {
                            win.restore_graphic(&name);
                        }
                    }
                }
                if page == Section::Mixing {
                    let view = if AREAS[a].tabs[t].id == "phones" { crate::settings::MixView::Phones } else { crate::settings::MixView::Mixer };
                    if let Some(win) = self.settings.as_mut() {
                        win.set_mix_view(view);
                    }
                }
                if page == Section::Switching {
                    use crate::settings::SwitchView;
                    let view = if AREAS[a].tabs[t].id == "auto" { SwitchView::Auto } else { SwitchView::Switching };
                    if let Some(win) = self.settings.as_mut() {
                        win.set_switch_view(view);
                    }
                }
                if matches!(page, Section::Rundown | Section::Macros) {
                    let (seg, mac) = (self.shell.picked.get("segment").cloned(), self.shell.picked.get("macro").cloned());
                    if let Some(win) = self.settings.as_mut() {
                        win.restore_tool_picks(seg.as_deref(), mac.as_deref());
                    }
                }
                if page == Section::Audio {
                    let remembered = self.shell.picked.get("inputs").cloned();
                    if let (Some(win), Some(name)) = (self.settings.as_mut(), remembered) {
                        win.restore_input(&name);
                    }
                }
                self.settings_page(ui);
            }
            Some(Target::People) => self.people_page(ui),
            Some(Target::Takes) => self.takes_page(ui),
            Some(Target::About) => self.about_page(ui),
            Some(Target::Help) => self.help_page(ui),
            None => {}
        }
    }

    /// The show's one clock format, 12 or 24 hours (as the checkbox under
    /// the status light).
    fn clock_choice(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Times of day").color(TEXT_DIM()));
            for (twelve, label) in [(false, "24-hour"), (true, "12-hour")] {
                if ui.add(egui::Button::selectable(self.cfg.ui.clock_12h == twelve, label)).clicked() && self.cfg.ui.clock_12h != twelve {
                    self.remember(super::undo::Kind::Settings, "Clock format");
                    self.set_clock_12h(twelve);
                }
            }
            ui.label(RichText::new("the top bar, clock graphics, the second screen and scheduled times").size(TEXT_SMALL).color(TEXT_DIM()));
        });
        ui.separator();
    }

    /// The show's clock format, everywhere at once (numbers audit #8):
    /// the top bar, the clock graphics on air, the second screen.
    pub(super) fn set_clock_12h(&mut self, twelve: bool) {
        self.cfg.ui.clock_12h = twelve;
        self.cfg.sync_clock_format();
        if let Some(e) = &self.engine {
            e.graphics.update(&self.cfg.colored_graphics());
        }
        self.cfg_dirty = true;
    }

    /// The second screen as it is now, with what its window's own corner
    /// buttons do (open, full screen, close), above its settings.
    fn second_screen_now(&mut self, ui: &mut egui::Ui) {
        use crate::config::DisplayOutput;
        let shown = match self.cfg.display.output {
            DisplayOutput::Off => None,
            DisplayOutput::Program => Some("the program"),
            DisplayOutput::Multiview => Some("the multiview"),
            DisplayOutput::Prompter => Some("the teleprompter"),
        };
        crate::settings::row(ui, |ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            ui.painter().circle_filled(rect.center(), 4.5, if shown.is_some() { GREEN() } else { TEXT_DIM() });
            match shown {
                Some(what) => {
                    let how = if self.display_fullscreen { "full screen" } else { "in a window" };
                    ui.label(RichText::new(format!("Second screen: showing {what}, {how}")).size(TEXT_BODY));
                    let full = if self.display_fullscreen { "Leave full screen" } else { "Full screen" };
                    if ui.button(full).on_hover_text("F, or double-click the picture, does this on the screen itself").clicked() {
                        self.display_toggle_full = true;
                    }
                    if ui.button("Close").on_hover_text("Esc on the screen itself (twice from full screen)").clicked() {
                        self.cfg.display.output = DisplayOutput::Off;
                        self.cfg_dirty = true;
                    }
                }
                None => {
                    ui.label(RichText::new("Second screen: off").size(TEXT_BODY).color(TEXT_DIM()));
                    if ui.button("Show the program there").on_hover_text("Or pick what it shows below").clicked() {
                        self.cfg.display.output = DisplayOutput::Program;
                        self.cfg_dirty = true;
                    }
                }
            }
        });
        ui.separator();
    }

    /// The Settings page in the area page, and what it asked for.
    fn settings_page(&mut self, ui: &mut egui::Ui) {
        let info = self.settings_info(ui.ctx());
        let now = self.live_settings();
        let Some(win) = self.settings.as_mut() else { return };
        // The page shows the settings in effect, with what's being edited
        // on top.
        win.rebase(&now);
        let action = win.show_page(ui, &info);
        self.settings_page = Some(win.section());
        if win.section() == Section::Sources {
            if let Some(name) = win.source_name() {
                self.shell.picked.insert("sources".into(), name);
            }
        }
        if win.section() == Section::Graphics {
            if let Some(name) = win.graphic_name() {
                self.shell.picked.insert("graphics".into(), name);
            }
        }
        if matches!(win.section(), Section::Rundown | Section::Macros) {
            let (seg, mac) = win.tool_picks();
            for (key, name) in [("segment", seg), ("macro", mac)] {
                if let Some(n) = name {
                    self.shell.picked.insert(key.into(), n);
                }
            }
        }
        if win.section() == Section::Audio {
            if let Some(name) = win.input_name() {
                self.shell.picked.insert("inputs".into(), name);
            }
        }
        let closing = matches!(action, SettingsAction::Close);
        self.settings_action(action, ui.ctx());
        if closing && self.settings.is_none() {
            // Discard (leaving with changes waiting for Apply): back to Show.
            self.shell.area = 0;
            self.shell.shown_section = None;
        }
        // Live levels on the pages that show them.
        ui.ctx().request_repaint_after(Duration::from_millis(200));
    }

    /// Record & stream › Recordings: the takes so far, newest first.
    fn takes_page(&mut self, ui: &mut egui::Ui) {
        // Looked for again every few seconds, so a take just saved shows.
        if self.shell.takes_looked.is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
            self.look_for_takes_again();
            self.shell.takes_looked = Some(Instant::now());
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.set_max_width(ui.available_width().min(900.0));
            self.takes_list(ui);
        });
        ui.ctx().request_repaint_after(Duration::from_secs(1));
    }

    /// More › App › Updates & about.
    fn about_page(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        self.about_body(ui);
        ui.add_space(12.0);
        ui.separator();
        let update = self.update.lock_ok().clone();
        match update {
            Some(r) => {
                let live = self.engine.as_ref().is_some_and(|e| e.is_recording() || e.is_streaming()) || self.busy().is_some();
                let (mut skip, mut restart) = (false, false);
                ui.set_max_width(560.0);
                self.update_window(ui, &r, live, &mut skip, &mut restart);
                if skip {
                    self.cfg.ui.skip_version = r.version.clone();
                    self.cfg_dirty = true;
                }
                if r.version == self.cfg.ui.skip_version {
                    ui.label(RichText::new("You chose to skip this version.").size(TEXT_SMALL).color(TEXT_DIM()));
                }
                if restart {
                    crate::net::self_update::choose(crate::net::self_update::Finish::Restart);
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
            None => {
                let checked = *self.update_checked.lock_ok();
                ui.label(RichText::new(crate::net::update::nothing_newer(checked, self.cfg.ui.check_updates)).color(TEXT_DIM()));
            }
        }
    }

    /// More › App › Help: the first-show guide, and every key as it's set now.
    fn help_page(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        crate::settings::row(ui, |ui| {
            if ui.button("Open the first-show guide").clicked() {
                self.open_guide();
            }
            ui.label(RichText::new("A few steps from your cameras to a first recording.").color(TEXT_DIM()));
        });
        crate::settings::row(ui, |ui| {
            if ui.button("Open the manual").clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(crate::net::update::manual_url("")));
            }
            if ui.button("Your first hour").clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(crate::net::update::manual_url("first-hour.md")));
            }
            if ui.button("Privacy").clicked() {
                ui.ctx().open_url(egui::OpenUrl::new_tab(crate::net::update::manual_url("privacy.md")));
            }
            ui.label(RichText::new("Everything Cutaway does, and fixes for the common first-show problems (opens in your browser).").color(TEXT_DIM()));
        });
        if let Some(to) = crate::crash::support_address() {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Get help by email").clicked() {
                    self.write_email(crate::crash::Mail::Help, None);
                }
                ui.label(RichText::new(format!("Opens a new message to {to} in your mail app. Nothing is sent until you send it.")).color(TEXT_DIM()));
            });
        }
        ui.add_space(10.0);
        ui.label(RichText::new("KEYS").size(TEXT_SMALL).color(TEXT_DIM()));
        let map = match &self.keymap {
            Some((_, m)) => m.clone(),
            None => crate::control::shortcuts::Keymap::new(&self.cfg.keys),
        };
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            egui::Grid::new("help_keys").num_columns(2).spacing([16.0, 6.0]).min_row_height(20.0).striped(true).show(ui, |ui| {
                let row = |ui: &mut egui::Ui, key: String, what: &str| {
                    ui.label(RichText::new(if key.is_empty() { "—".into() } else { key }).monospace().color(TEXT_STRONG()));
                    crate::settings::cell_words(ui, what);
                    ui.end_row();
                };
                for b in Builtin::ALL {
                    row(ui, map.label_of(b), b.describe());
                }
                let shift = |k| KeyCombo { shift: true, ..KeyCombo::plain(k) }.label();
                let alt = |k| KeyCombo { alt: true, ..KeyCombo::plain(k) }.label();
                let tenth = crate::control::shortcuts::TENTH;
                row(ui, format!("{}–{}, {}", KeyCombo::plain(DIGITS[0]).label(), KeyCombo::plain(DIGITS[8]).label(), KeyCombo::plain(tenth).label()), "Take scene 1–9, and 0 for scene 10; with Preview on, into preview");
                row(ui, format!("{}–{}, {}", shift(DIGITS[0]), shift(DIGITS[8]), shift(tenth)), "Cut straight to it, even with Preview on");
                row(ui, format!("{}–{}, {}", alt(DIGITS[0]), alt(DIGITS[8]), alt(tenth)), "Show or hide graphic 1–10");
                row(ui, "F1–F12".into(), "Play sound pad 1–12 (held pads play while the key is down)");
                if cfg!(target_os = "macos") {
                    row(ui, "Fn".into(), crate::control::shortcuts::MAC_FN_KEYS);
                }
                if let (Some(first), Some(last)) = (area_key(1), area_key(7)) {
                    row(ui, format!("{}–{}", first.label(), last.label()), "Show, Sources, Scenes, Sound, Graphics, Record, More");
                }
                row(ui, "Esc".into(), "Back to the Show screen (when you're not typing)");
                for (key, what) in crate::control::shortcuts::editor_keys() {
                    row(ui, key, what);
                }
            });
            ui.add_space(6.0);
            ui.label(RichText::new("Change these, or add your own, in More › Remote control › Shortcuts.").size(TEXT_SMALL).color(TEXT_DIM()));
        });
    }
}

/// Every section, as indexes into nav::AREAS.
fn sections() -> impl Iterator<Item = (usize, usize, usize)> {
    AREAS.iter().enumerate().flat_map(|(a, area)| area.tabs.iter().enumerate().flat_map(move |(t, tab)| (0..tab.sections.len()).map(move |s| (a, t, s))))
}

/// An area's icon on the rail, drawn (not a font glyph, so it looks the
/// same on every computer).
/// `recording`: Record's dot is red while a recording runs, whatever page is
/// open, and never otherwise.
fn draw_icon(p: &egui::Painter, icon: Icon, c: egui::Pos2, color: Color32, recording: bool) {
    let s = Stroke::new(1.6, color);
    match icon {
        Icon::Monitor => {
            let r = Rect::from_center_size(c - vec2(0.0, 2.0), vec2(20.0, 13.0));
            p.rect_stroke(r, 2.0, s, StrokeKind::Middle);
            p.line_segment([pos2(c.x - 5.0, r.bottom() + 4.0), pos2(c.x + 5.0, r.bottom() + 4.0)], s);
        }
        Icon::Camera => {
            let r = Rect::from_center_size(c - vec2(3.0, 0.0), vec2(14.0, 11.0));
            p.rect_stroke(r, 2.0, s, StrokeKind::Middle);
            p.add(egui::Shape::convex_polygon(vec![pos2(r.right() + 1.0, c.y), pos2(r.right() + 7.0, c.y - 5.0), pos2(r.right() + 7.0, c.y + 5.0)], Color32::TRANSPARENT, s));
        }
        Icon::Layers => {
            for d in [-4.0, 0.0, 4.0] {
                let pts = vec![pos2(c.x - 9.0, c.y + d), pos2(c.x, c.y + d - 4.0), pos2(c.x + 9.0, c.y + d), pos2(c.x, c.y + d + 4.0)];
                p.add(egui::Shape::closed_line(pts, s));
            }
        }
        Icon::Wave => {
            for (i, h) in [4.0, 10.0, 16.0, 8.0, 12.0, 5.0].iter().enumerate() {
                let x = c.x - 9.0 + i as f32 * 3.6;
                p.line_segment([pos2(x, c.y - h / 2.0), pos2(x, c.y + h / 2.0)], s);
            }
        }
        Icon::Text => {
            p.text(c, Align2::CENTER_CENTER, "T", FontId::proportional(18.0), color);
        }
        Icon::RecordDot => {
            p.circle_stroke(c, 8.0, s);
            p.circle_filled(c, if recording { 5.0 } else { 4.0 }, record_dot(color, recording));
        }
        Icon::Dots => {
            for dx in [-6.0, 0.0, 6.0] {
                p.circle_filled(c + vec2(dx, 0.0), 1.8, color);
            }
        }
    }
}

/// The dot in Record's icon: red only while recording.
fn record_dot(color: Color32, recording: bool) -> Color32 {
    if recording { REC_DOT() } else { color }
}

/// The name under an area's icon on the rail, which has room for one short
/// word: "Record & stream" shows as "Record" there (its hover and every
/// place text names it say the whole name).
fn rail_label(label: &str) -> &str {
    label.split(" & ").next().unwrap_or(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every section of every area but Show opens something, and each old
    /// Settings page's new home is a section that holds that page.
    #[test]
    fn every_section_opens_something() {
        for a in AREAS.iter().filter(|a| a.id != "show") {
            for t in a.tabs {
                for s in t.sections {
                    assert!(target(a.id, t.id, s.id).is_some(), "{}/{}/{} opens nothing", a.id, t.id, s.id);
                }
            }
        }
        for page in Section::ALL {
            let home = home_of(page);
            let (a, t, s) = indexes(home).unwrap_or_else(|| panic!("{page:?}: {home} isn't a place"));
            assert!(matches!(target_at(a, t, s), Some(Target::Page(p, _)) if p == page), "{page:?}: {home} shows something else");
        }
    }

    /// Every file with words people read: the app's code (strings only),
    /// the phone and prompter pages, and the Stream Deck plugin.
    fn user_text() -> Vec<(String, Vec<String>)> {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| ["rs", "html", "js", "json", "md"].contains(&x.to_str().unwrap_or(""))) {
                    out.push(p);
                }
            }
        }
        let mut files = Vec::new();
        walk(&root.join("src"), &mut files);
        walk(&root.join("streamdeck/app.cutaway.streamdeck.sdPlugin"), &mut files);
        // The manual, and the front page that points to it.
        walk(&root.join("docs/guide"), &mut files);
        files.push(root.join("README.md"));
        files.into_iter().map(|p| {
            let text = std::fs::read_to_string(&p).unwrap();
            let rust = p.extension().is_some_and(|x| x == "rs");
            if p.extension().is_some_and(|x| x == "md") {
                // Markdown wraps, so a place's name can run onto the next
                // line: each paragraph or list item is read as one line (on
                // the line it starts on), without the bold marks.
                let mut lines: Vec<String> = Vec::new();
                let mut start = None;
                for l in text.lines() {
                    let t = l.trim();
                    let new_item = t.starts_with("- ") || t.starts_with("* ") || t.starts_with('|') || t.starts_with('#') || t.starts_with('>')
                        || t.split_once(". ").is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
                    lines.push(String::new());
                    match start {
                        Some(i) if !t.is_empty() && !new_item => {
                            let joined: &mut String = &mut lines[i];
                            joined.push(' ');
                            joined.push_str(&t.replace("**", ""));
                        }
                        _ => {
                            *lines.last_mut().unwrap() = t.replace("**", "");
                            start = if t.is_empty() { None } else { Some(lines.len() - 1) };
                        }
                    }
                }
                return (p.strip_prefix(root).unwrap().display().to_string(), lines);
            }
            let lines = text.lines().filter(|l| !rust || !l.trim_start().starts_with("//")).map(|l| {
                if !rust {
                    return l.to_string();
                }
                // Only what's inside "…" (an odd number of quotes before it).
                let mut inside = false;
                let mut prev = ' ';
                l.chars().filter(|&c| {
                    if c == '"' && prev != '\\' {
                        inside = !inside;
                        prev = c;
                        return true;
                    }
                    prev = c;
                    inside
                }).collect()
            }).collect();
            (p.strip_prefix(root).unwrap().display().to_string(), lines)
        }).collect()
    }

    /// No message still sends people to the old Settings window: they name
    /// the place ("Sound › Inputs"). The computer's own settings app is fine.
    #[test]
    fn no_text_says_old_settings() {
        let mut bad = Vec::new();
        for (file, lines) in user_text() {
            for (n, l) in lines.iter().enumerate() {
                for arrow in ["→", "›"] {
                    let needle = format!("{} {arrow}", ["Sett", "ings"].concat());
                    for (at, _) in l.match_indices(&needle) {
                        let before = &l[..at];
                        if !(before.ends_with("System ") || before.ends_with("Windows ") || before.ends_with("Dashboard → ")) {
                            bad.push(format!("{file}:{}: {}", n + 1, l.trim()));
                        }
                    }
                }
            }
        }
        assert!(bad.is_empty(), "text still names the old Settings window:\n{}", bad.join("\n"));
    }

    /// Nothing people read joins its parts with a dash: a colon, brackets or
    /// a new sentence does it. (A "—" alone, where there's nothing to say, is
    /// fine, and so is a manual line that shows one.)
    #[test]
    fn no_dashes_as_punctuation() {
        // (Written as a number, or this test would find itself.)
        let dash = "\u{2014}";
        let (joins, ends, cell, shown) = (format!(" {dash} "), format!(" {dash}"), format!("| {dash} |"), format!("shows {dash} until"));
        // (Other programs' windows, in tests and stand-ins.)
        let titles = [format!("Run of show {dash} Google Docs"), format!("Budget 2026.xlsx {dash} Edited")];
        let mut bad = Vec::new();
        for (file, lines) in user_text() {
            for (n, l) in lines.iter().enumerate() {
                let text = titles.iter().fold(l.trim().replace(&cell, "").replace(&shown, ""), |t, w| t.replace(w, ""));
                if text.contains(&joins) || text.ends_with(&ends) {
                    bad.push(format!("{file}:{}: {}", n + 1, l.trim()));
                }
            }
        }
        assert!(bad.is_empty(), "dashes as punctuation:\n{}", bad.join("\n"));
    }

    /// The top bar at every interface size: what goes, in its order, and
    /// that what's left fits.
    #[test]
    fn a_short_bar_drops_things_in_order() {
        super::super::with_fonts(|ui| {
            super::super::style(ui.ctx());
            let fit = |bar: f32, live: bool| {
                let w = BarWidths::measure(ui, live, bar >= 1100.0, "10:42 pm", Some(("12 h 40 min left", Some("1.8 TB free"))));
                let f = BarFit::of(bar, &w);
                assert!(f.takes(&w) <= bar, "{bar} wide, live {live}: {f:?} takes {}", f.takes(&w));
                f
            };
            // The bar in a window this wide at this interface size (less the rail and the margins).
            let bar = |window: f32, size: f32| window / size - if window / size >= RAIL_LABELS_FROM { RAIL_WIDE } else { RAIL_NARROW } - 28.0;
            for live in [false, true] {
                assert_eq!(fit(bar(1480.0, 1.0), live), BarFit::All);
                assert_eq!(fit(bar(1920.0, 1.5), live), BarFit::All);
                let mut last = BarFit::All;
                for w in (412..1500).rev() {
                    let f = fit(w as f32, live);
                    assert!(f >= last || w == 1099, "at {w} something came back");
                    last = f;
                }
            }
            // The smallest window at 100% keeps both of Show's tabs and all its words.
            assert!(fit(bar(1000.0, 1.0), true) < BarFit::NoWords);
            // At 200% in a laptop's window REC is still the whole pill.
            assert!(fit(bar(1480.0, 2.0), true) < BarFit::SlimPills);
        });
    }

    #[test]
    fn the_record_icon_is_red_only_while_recording() {
        for open_or_not in [TEXT_STRONG(), TEXT_DIM()] {
            assert_eq!(record_dot(open_or_not, false), open_or_not);
            assert_eq!(record_dot(open_or_not, true), REC_DOT());
        }
    }

    #[test]
    fn rail_names_fit() {
        assert_eq!(rail_label("Record & stream"), "Record");
        assert_eq!(rail_label("Sound"), "Sound");
        for a in AREAS {
            assert!(rail_label(a.label).chars().count() <= 8, "{} is too long for the rail", a.label);
        }
    }

    /// Every link in the manual, the front page and DEVELOPING.md goes to a
    /// file that's there, and to a heading that's in it. So does every picture.
    #[test]
    fn manual_links_work() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        // GitHub's name for a heading's anchor.
        fn slug(h: &str) -> String {
            h.trim().to_lowercase().chars().filter(|c| c.is_alphanumeric() || *c == '-' || *c == ' ' || *c == '_').map(|c| if c == ' ' { '-' } else { c }).collect::<String>().replace('_', "")
        }
        fn anchors(text: &str) -> Vec<String> {
            text.lines().filter(|l| l.starts_with('#')).map(|l| slug(l.trim_start_matches('#').replace(['`', '*'], "").as_str())).collect()
        }
        let mut pages: Vec<std::path::PathBuf> = std::fs::read_dir(root.join("docs/guide")).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "md")).collect();
        pages.push(root.join("README.md"));
        pages.push(root.join("docs/DEVELOPING.md"));
        assert!(pages.iter().any(|p| p.ends_with("first-hour.md")) && pages.len() > 10);
        let mut bad = Vec::new();
        for page in &pages {
            let text = std::fs::read_to_string(page).unwrap();
            let mut rest = text.as_str();
            while let Some(i) = rest.find("](") {
                rest = &rest[i + 2..];
                let Some(end) = rest.find(')') else { break };
                let link = &rest[..end];
                if link.contains("://") || link.starts_with("mailto:") || link.contains(' ') {
                    continue;
                }
                let (file, anchor) = link.split_once('#').unwrap_or((link, ""));
                let target = if file.is_empty() { page.clone() } else { page.parent().unwrap().join(file) };
                let name = page.strip_prefix(root).unwrap().display().to_string();
                if !target.exists() {
                    bad.push(format!("{name}: {link} (no such file)"));
                } else if !anchor.is_empty() && !anchors(&std::fs::read_to_string(&target).unwrap_or_default()).iter().any(|a| a == anchor) {
                    bad.push(format!("{name}: {link} (no such heading)"));
                }
            }
            for piece in text.split("<img ").skip(1) {
                let Some(src) = piece.split_once("src=\"").and_then(|(_, r)| r.split('"').next()) else { continue };
                if !src.contains("://") && !page.parent().unwrap().join(src).exists() {
                    bad.push(format!("{}: {src} (no such picture)", page.strip_prefix(root).unwrap().display()));
                }
            }
        }
        assert!(bad.is_empty(), "links in the manual that go nowhere:\n{}", bad.join("\n"));
        // Help and About open this version's manual.
        assert_eq!(crate::net::update::manual_url("first-hour.md"), format!("https://github.com/braydenm32/cutaway/blob/v{}/docs/guide/first-hour.md", env!("CARGO_PKG_VERSION")));
        assert!(crate::net::update::manual_url("").ends_with("/docs/guide/README.md"));
    }

    /// The manual and the front page say "Other ▾" on the way to a tab that's
    /// under it, so nobody looks for it in the row. (Messages in the app
    /// don't have to: most are links there.)
    #[test]
    fn the_manual_says_when_a_tab_is_under_other() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut pages: Vec<std::path::PathBuf> = std::fs::read_dir(root.join("docs/guide")).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "md")).collect();
        pages.push(root.join("README.md"));
        assert!(pages.len() > 10);
        let mut bad = Vec::new();
        for page in &pages {
            // One long line: an address can run over the end of one.
            let text = std::fs::read_to_string(page).unwrap().split_whitespace().collect::<Vec<_>>().join(" ");
            for area in AREAS {
                for tab in area.tabs.iter().filter(|t| t.more) {
                    let short = format!("{} › {}", area.label, tab.label);
                    if text.contains(&short) {
                        bad.push(format!("{}: {short}", page.strip_prefix(root).unwrap().display()));
                    }
                }
            }
        }
        assert!(bad.is_empty(), "these are under Other ▾:\n{}", bad.join("\n"));
    }

    /// Every "Area › Tab" that text names is a real tab of that area.
    #[test]
    fn text_names_real_places() {
        let mut bad = Vec::new();
        for (file, lines) in user_text() {
            for (n, l) in lines.iter().enumerate() {
                let l = without_more(&l.replace("&amp;", "&"));
                for area in AREAS {
                    let needle = format!("{} › ", area.label);
                    for (at, _) in l.match_indices(&needle) {
                        let rest = &l[at + needle.len()..];
                        if !area.tabs.iter().any(|t| rest.starts_with(t.label)) && !l[..at].ends_with(" › ") {
                            bad.push(format!("{file}:{}: {}", n + 1, l.trim()));
                        }
                    }
                }
            }
        }
        assert!(bad.is_empty(), "text names a tab that isn't there:\n{}", bad.join("\n"));
        // And a message that names a place can go there.
        let (label, at) = place_named("Syrinscape isn't set up (Sound › Syrinscape)").unwrap();
        assert_eq!((label, at), ("Syrinscape", indexes("sound/syrinscape/syrinscape").unwrap()));
        assert_eq!(place_named("the rundown is empty (More › Show tools › Rundown)").unwrap().1, indexes("more/tools/rundown").unwrap());
        assert_eq!(place_named("in More › Show tools › Macros").unwrap().1, indexes("more/tools/macros").unwrap());
        assert_eq!(place_named("(Scenes › Other › Auto-switching)").unwrap().1, indexes("scenes/auto/rules").unwrap());
        assert!(place_named("nothing to see here").is_none());
    }

    /// Every place the code goes to by name ("area/tab/section") is there.
    #[test]
    fn code_goes_only_to_real_places() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut seen = 0;
        for f in ["ui.rs", "ui/shell.rs", "ui/guide.rs", "ui/panels.rs", "ui/takes.rs", "ui/waiting.rs"] {
            let text = std::fs::read_to_string(src.join(f)).unwrap();
            // (Split so this test's own text doesn't match.)
            for piece in text.split(concat!(".go", "(\"")).skip(1) {
                let path = piece.split('"').next().unwrap_or_default();
                assert!(indexes(path).is_some(), "{f}: go(\"{path}\") isn't a place");
                seen += 1;
            }
        }
        assert!(seen >= 3, "the go(…) calls weren't found");
    }

    #[test]
    fn the_light_says_all_good_or_how_many() {
        assert_eq!(light_text(0), "All good");
        assert_eq!(light_text(2), "2 to check");
    }

    /// ⌘1–⌘7 go to the seven areas, in the rail's order.
    #[test]
    fn area_keys() {
        for (i, a) in AREAS.iter().enumerate() {
            assert_eq!(a.key, Some(i as u8 + 1), "{}", a.id);
            let k = area_key(i as u8 + 1).unwrap();
            assert!(k.command && !k.shift && !k.alt && k.key == DIGITS[i]);
            // Not one the numbered keys (scenes, graphics, pads) use.
            assert!(!k.is_numbered());
        }
    }

    /// The rail and tabs remembered: an area's tab, kept by id, and an
    /// unknown one (from an older or newer Cutaway) falls back to the first.
    #[test]
    fn remembered_tabs() {
        let mut last = HashMap::new();
        last.insert("record".to_string(), ("streaming".to_string(), "where".to_string()));
        last.insert("sound".to_string(), ("gone".to_string(), "x".to_string()));
        let rec = AREAS.iter().position(|a| a.id == "record").unwrap();
        let sound = AREAS.iter().position(|a| a.id == "sound").unwrap();
        let (_, t, _) = place_in(rec, &last);
        assert_eq!(AREAS[rec].tabs[t].id, "streaming");
        assert_eq!(place_in(sound, &last), (sound, 0, 0));
    }
}
