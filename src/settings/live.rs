//! "Saves as you go": how an area page applies its changes as they're
//! made, with Undo. (The old Settings window's OK / Apply / Cancel /
//! Revert bar is gone: every page works this way.)
//!
//! The mechanism, for every page (`copy_section` must name every field a
//! page edits):
//!
//! * The page still edits `SettingsUi::draft`, so its drawing code doesn't
//!   change. After each frame `live_step` sends what changed as
//!   `SettingsAction::Live`, and the app applies it the way Apply always
//!   has (`Config::with_edits`, a three-way merge, so a fader moved or a
//!   preset saved on the desk meanwhile is kept), records an Undo step (⌘Z,
//!   or the page's ↶ Undo; edits close together are one step) and saves.
//! * Text commits when you leave the box or press Enter, not at every
//!   letter; a slider being dragged applies at most every 250 ms; nothing
//!   is sent while the page has a problem to fix, and a change that failed
//!   isn't sent again until it changes. One change is applied at a time,
//!   on the UI thread, so saves never race.
//! * Changes that would reopen a source (its device, size or rate, a new
//!   name), add, remove or reorder sources or inputs, or rebuild the
//!   engine are held back: the page's bar lists them with "Apply (restarts
//!   cameras)" and "Undo these" (`held`). The bar's Apply is the old Apply,
//!   with its questions while recording or live.
//! * While a live page shows, `rebase` keeps the draft on top of the
//!   settings in effect, so the page shows what the desk changed too.
//! * Leaving the page (another area, Show, Esc, quitting) sends whatever
//!   is waiting for its box to lose focus (`take_live`); held changes ask
//!   first, as unapplied changes always have.
//!
//! Inputs work the same way: a level, ON, processing, ducking or auto-mix
//! applies straight away; a new, removed or moved input, or a change to
//! its device, channels, name or delay (which reopens it) waits on the bar
//! as "Apply (restarts inputs)".
//!
//! The Scenes area works the same way: a scene renamed, moved, copied or
//! deleted on Scenes › Scenes, a transition or an auto-switching rule on
//! Switching, applies as made (the bank's CUT / MIX / ⋯ and the length
//! are the same settings as Scenes › Switching, so each shows the other's
//! change at once); the program's size or frame rate restarts the cameras,
//! so it waits on the bar.
//!
//! The More area works the same way: the rundown, macros, teleprompter,
//! viewer comments, the remote, OSC, MIDI, shortcuts and the app's own
//! settings apply as made. A port or the interface size being dragged
//! applies when it's let go (each change restarts the remote, or zooms
//! the window under the pointer). Loading a show, importing settings or
//! resetting them replaces everything at once, after a question, as one
//! Undo step (`SettingsAction::Replace`, `SwitchShow`).
//!
//! "Undo changes on this page" puts the page back as it was when it was
//! opened (changes made elsewhere meanwhile, on the desk say, stay).
//!
//! Pages drawn by the app itself (People & names) use the same rules
//! directly: they change `App::cfg`, call `remember` for Undo and save.

use super::*;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// The pages that save as you go: all of them.
pub const LIVE: &[Section] = &Section::ALL;

/// Settings applied only once the pointer is let go: each step of a drag
/// would restart the remote, the guest page or OSC on another port, or zoom
/// the window under the slider being dragged.
fn settles(applied: &Config, now: &Config) -> bool {
    applied.ui.scale != now.ui.scale || applied.remote.port != now.remote.port || applied.guests.port != now.guests.port || applied.osc.port != now.osc.port || applied.osc.feedback_port != now.osc.feedback_port
}

/// While a slider is dragged, it's applied at most this often.
const DRAG_EVERY: Duration = Duration::from_millis(250);

/// Copy the settings a page edits from `from` into `into` (the same fields
/// `SettingsUi::section_dirty` compares).
pub fn copy_section(s: Section, from: &Config, into: &mut Config) {
    let (a, b) = (into, from);
    match s {
        Section::General => {
            a.ui = b.ui.clone();
            // (How sharp the app's own monitors are is set here too; it's
            // saved with the program's settings.)
            a.program.preview_width = b.program.preview_width;
            a.program.multiview_width = b.program.multiview_width;
        }
        Section::Sources => {
            a.sources = b.sources.clone();
            // (A phone camera turns guests on.)
            a.guests = b.guests.clone();
        }
        Section::Audio => a.audio = b.audio.clone(),
        Section::Mixing => {
            a.mix = b.mix.clone();
            // (Which inputs duck and auto-mix are ticked here too.)
            a.audio = b.audio.clone();
        }
        Section::Pads => {
            a.pads = b.pads.clone();
            // (Adds the Sound pads input when there's none.)
            a.audio = b.audio.clone();
        }
        Section::Syrinscape => a.syrinscape = b.syrinscape.clone(),
        Section::Rundown => a.rundown = b.rundown.clone(),
        Section::Scenes => {
            // A scene renamed, moved or deleted takes what picks it along
            // (macros, MIDI, keys, the rundown, auto-switching...), as the
            // page did to the draft; only that, so changes waiting on
            // another page's Apply stay there.
            let names = |l: &[crate::scene::Scene]| l.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
            let (was, now) = (names(&a.scenes), names(&b.scenes));
            crate::control::follow_scenes(a, &was, &now);
            a.scenes = b.scenes.clone();
        }
        Section::Macros => a.macros = b.macros.clone(),
        Section::Prompter => a.prompter = b.prompter.clone(),
        Section::Comments => a.comments = b.comments.clone(),
        Section::Guests => {
            a.guests = b.guests.clone();
            a.sources = b.sources.clone();
        }
        Section::Program => {
            a.program = b.program.clone();
            a.style = b.style.clone();
        }
        Section::Switching => {
            a.transition = b.transition.clone();
            a.auto_switch = b.auto_switch.clone();
            a.replay = b.replay.clone();
        }
        Section::Graphics => {
            a.graphics = b.graphics.clone();
            a.show_colors = b.show_colors.clone();
            a.rotations = b.rotations.clone();
        }
        Section::Captions => a.captions = b.captions.clone(),
        Section::Recording => {
            a.output = b.output.clone();
            a.podcast = b.podcast.clone();
        }
        Section::Streaming => {
            a.streaming = b.streaming.clone();
            a.schedule = b.schedule.clone();
            // ("Ask before ending a live stream" is ticked here.)
            a.ui.confirm_end_stream = b.ui.confirm_end_stream;
        }
        Section::Vertical => a.vertical = b.vertical.clone(),
        Section::Upload => {
            a.upload = b.upload.clone();
            // (Viewer comments' key for YouTube is in the sign-in card here.)
            a.comments.youtube_api_key = b.comments.youtube_api_key.clone();
        }
        Section::Outputs => {
            a.display = b.display.clone();
            a.ndi_out = b.ndi_out.clone();
        }
        Section::Control => {
            a.remote = b.remote.clone();
            a.midi = b.midi.clone();
            a.osc = b.osc.clone();
        }
        Section::Shortcuts => a.keys = b.keys.clone(),
        Section::Diagnostics => {}
    }
}

/// `edited` without what would reopen, add, remove or move a source or an
/// input, or rebuild the engine (compared with `applied`): what can be
/// applied straight away without interrupting anything.
pub fn without_reopening(applied: &Config, edited: &Config) -> Config {
    use crate::config::{audio_key, source_key};
    let mut out = edited.clone();
    out.program = applied.program.clone();
    out.sources = applied
        .sources
        .iter()
        .map(|o| match edited.sources.iter().find(|d| d.uid != 0 && d.uid == o.uid) {
            Some(d) if source_key(d) == source_key(o) => d.clone(),
            // Reopens: only what changes while it runs.
            Some(d) => SourceConfig {
                look: d.look.clone(),
                media: d.media.clone(),
                framing: d.framing.clone(),
                ptz: d.ptz.clone(),
                record: d.record,
                person: d.person.clone(),
                role: d.role.clone(),
                on_drop_scene: d.on_drop_scene.clone(),
                ..o.clone()
            },
            None => o.clone(),
        })
        .collect();
    out.audio = applied
        .audio
        .iter()
        .map(|o| match edited.audio.iter().find(|d| d.uid != 0 && d.uid == o.uid) {
            Some(d) if audio_key(d) == audio_key(o) => d.clone(),
            _ => o.clone(),
        })
        .collect();
    out
}

/// What the bar's Apply restarts, if anything.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Restarts {
    Nothing,
    /// An input reopens (its sound drops for a moment).
    Inputs,
    /// A camera or the program picture restarts.
    Cameras,
}

/// What a held change does, for the bar: "restarts Couch", "adds Couch
/// left", "adds Sound pads".
pub fn held_list(applied: &Config, edited: &Config) -> (Vec<String>, Restarts) {
    use crate::config::{audio_key, source_key};
    let mut out = Vec::new();
    let names = |v: Vec<String>| v.join(", ");
    let restarting: Vec<String> = edited
        .sources
        .iter()
        .filter(|d| d.uid != 0 && applied.sources.iter().any(|o| o.uid == d.uid && source_key(o) != source_key(d)))
        .map(|d| d.name.clone())
        .collect();
    let added: Vec<String> = edited.sources.iter().filter(|d| d.uid == 0 || !applied.sources.iter().any(|o| o.uid == d.uid)).map(|d| d.name.clone()).collect();
    let removed: Vec<String> = applied.sources.iter().filter(|o| !edited.sources.iter().any(|d| d.uid == o.uid)).map(|o| o.name.clone()).collect();
    if !restarting.is_empty() {
        out.push(format!("restarts {}", names(restarting.clone())));
    }
    if !added.is_empty() {
        out.push(format!("adds {}", names(added)));
    }
    if !removed.is_empty() {
        out.push(format!("removes {}", names(removed)));
    }
    let order = |c: &Config| c.sources.iter().map(|s| s.uid).filter(|u| *u != 0).collect::<Vec<_>>();
    let kept = |c: &Config, other: &Config| order(c).into_iter().filter(|u| other.sources.iter().any(|s| s.uid == *u)).collect::<Vec<_>>();
    if kept(applied, edited) != kept(edited, applied) {
        out.push("changes the order of the sources".into());
    }
    // The same for sound inputs.
    let reopening: Vec<String> = edited
        .audio
        .iter()
        .filter(|d| d.uid != 0 && applied.audio.iter().any(|o| o.uid == d.uid && audio_key(o) != audio_key(d)))
        .map(|d| d.name.clone())
        .collect();
    let added: Vec<String> = edited.audio.iter().filter(|d| d.uid == 0 || !applied.audio.iter().any(|o| o.uid == d.uid)).map(|d| d.name.clone()).collect();
    let removed: Vec<String> = applied.audio.iter().filter(|o| !edited.audio.iter().any(|d| d.uid == o.uid)).map(|o| o.name.clone()).collect();
    if !reopening.is_empty() {
        out.push(format!("restarts {}", names(reopening.clone())));
    }
    if !added.is_empty() {
        out.push(format!("adds {}", names(added)));
    }
    if !removed.is_empty() {
        out.push(format!("removes {}", names(removed)));
    }
    let order = |c: &Config| c.audio.iter().map(|a| a.uid).filter(|u| *u != 0).collect::<Vec<_>>();
    let kept = |c: &Config, other: &Config| order(c).into_iter().filter(|u| other.audio.iter().any(|a| a.uid == *u)).collect::<Vec<_>>();
    if kept(applied, edited) != kept(edited, applied) {
        out.push("changes the order of the inputs".into());
    }
    if applied.program != edited.program {
        out.push("restarts the program picture".into());
    }
    let restarts = if !restarting.is_empty() || applied.program != edited.program {
        Restarts::Cameras
    } else if !reopening.is_empty() {
        Restarts::Inputs
    } else {
        Restarts::Nothing
    };
    (out, restarts)
}

/// An Undo step's name for a change to the scenes: "Rename scene Wide",
/// "Remove scene Grid", "New scene Scene 10", "Move scene Maya".
fn scenes_label(before: &[crate::scene::Scene], after: &[crate::scene::Scene]) -> String {
    let names = |l: &[crate::scene::Scene]| l.iter().map(|s| s.name.clone()).collect::<Vec<_>>();
    let (b, a) = (names(before), names(after));
    if a.len() > b.len() {
        let new = a.iter().find(|n| !b.contains(n)).cloned().unwrap_or_default();
        return format!("New scene {new}");
    }
    if a.len() < b.len() {
        let gone = b.iter().find(|n| !a.contains(n)).cloned().unwrap_or_default();
        return format!("Remove scene {gone}");
    }
    if let Some((old, _)) = crate::control::scene_renames(&b, &a).first() {
        return format!("Rename scene {old}");
    }
    if b != a {
        // Moved: the one that moved furthest (↑ and ↓ swap two: the first).
        let dist = |n: &String, i: usize| a.iter().position(|x| x == n).map_or(0, |j| j.abs_diff(i));
        let moved = b.iter().enumerate().fold((0, None), |best, (i, n)| if dist(n, i) > best.0 { (dist(n, i), Some(n)) } else { best }).1.cloned().unwrap_or_default();
        return format!("Move scene {moved}");
    }
    "Scenes".into()
}

/// A default `Config`, built once (compared against by `held`).
fn default_config() -> &'static Config {
    static D: std::sync::OnceLock<Config> = std::sync::OnceLock::new();
    D.get_or_init(Config::default)
}

/// What one frame has worked out about the draft (see `begin_pass`).
#[derive(Default)]
pub(super) struct Memo {
    pass: Option<u64>,
    live: Option<Rc<Config>>,
    live_framed: Option<Rc<Config>>,
    draft_framed: Option<Rc<Config>>,
    unapplied: Option<bool>,
    problem: Option<Option<String>>,
    audio_differs: Option<bool>,
    held: HashMap<Section, bool>,
}

/// The audio inputs as far as reopening goes (not their levels, which an
/// old page may have changed and which apply live).
fn audio_keys(c: &Config) -> Vec<(u64, crate::config::AudioConfig)> {
    c.audio.iter().map(|a| (a.uid, crate::config::audio_key(a))).collect()
}

impl SettingsUi {
    /// What's waiting for Apply, in words ("restarts Couch, adds Sound
    /// pads"), for the question quitting asks; None if nothing is.
    pub fn waiting_for_apply(&self) -> Option<String> {
        if !self.dirty() {
            return None;
        }
        let (list, _) = held_list(&self.original, &self.draft);
        Some(if list.is_empty() { "changes".to_string() } else { list.join(", ") })
    }

    /// A new frame starts (egui's pass number): what was worked out for the
    /// last one is dropped. Without this call nothing is remembered.
    pub fn begin_pass(&self, pass: u64) {
        let mut m = self.memo.borrow_mut();
        if m.pass != Some(pass) {
            *m = Memo { pass: Some(pass), ..Default::default() };
        }
    }

    /// The draft or the settings in effect changed: forget what was worked out.
    pub(super) fn forget_derived(&self) {
        let mut m = self.memo.borrow_mut();
        let pass = m.pass;
        *m = Memo { pass, ..Default::default() };
    }

    /// The settings in effect plus every change on a live page that can be
    /// applied without interrupting anything.
    pub(super) fn live_part(&self) -> Config {
        (*self.live_rc()).clone()
    }

    /// `live_part`, worked out once per frame (the full copies are costly on a big show).
    fn live_rc(&self) -> Rc<Config> {
        if let Some(c) = &self.memo.borrow().live {
            return c.clone();
        }
        let mut c = self.original.clone();
        for s in LIVE {
            copy_section(*s, &self.draft, &mut c);
        }
        let c = Rc::new(without_reopening(&self.original, &c));
        self.remember(|m| m.live = Some(c.clone()));
        c
    }

    fn live_framed(&self) -> Rc<Config> {
        if let Some(c) = &self.memo.borrow().live_framed {
            return c.clone();
        }
        let c = Rc::new(self.live_rc().with_framed_rates());
        self.remember(|m| m.live_framed = Some(c.clone()));
        c
    }

    /// The draft without its live pages' changes held back for Apply.
    fn draft_compared(&self) -> Rc<Config> {
        if let Some(c) = &self.memo.borrow().draft_framed {
            return c.clone();
        }
        let c = Rc::new(self.draft.with_framed_rates());
        self.remember(|m| m.draft_framed = Some(c.clone()));
        c
    }

    /// Keep a worked-out value for the rest of this frame (only once a frame has begun).
    fn remember(&self, set: impl FnOnce(&mut Memo)) {
        let mut m = self.memo.borrow_mut();
        if m.pass.is_some() {
            set(&mut m);
        }
    }

    /// Whether the live pages' changes differ from the settings in effect.
    pub(super) fn live_differs(&self) -> bool {
        *self.live_rc() != self.original
    }

    /// Changes not applied yet that the page doesn't save by itself: held
    /// back on a live page, or anything on an old one.
    pub(super) fn unapplied(&self) -> bool {
        if let Some(v) = self.memo.borrow().unapplied {
            return v;
        }
        let v = *self.draft_compared() != *self.live_framed() || self.scene_rename_pending() || self.live_problem().is_some();
        self.remember(|m| m.unapplied = Some(v));
        v
    }

    /// A change that saves as you go but can't be saved (a value that
    /// isn't allowed): it holds back every later change too, so leaving
    /// asks rather than dropping them without a word (review D6).
    pub(super) fn live_problem(&self) -> Option<String> {
        if let Some(v) = &self.memo.borrow().problem {
            return v.clone();
        }
        let lp = self.live_rc();
        let v = if *lp == self.original { None } else { lp.check().err().map(|e| format!("{e:#}")) };
        self.remember(|m| m.problem = Some(v.clone()));
        v
    }

    /// Changes on a live page held back for "Apply (restarts cameras)".
    pub(super) fn held(&self, s: Section) -> bool {
        if let Some(v) = self.memo.borrow().held.get(&s) {
            return *v;
        }
        let (lp, d) = (self.live_framed(), self.draft_compared());
        let audio_differs = match self.memo.borrow().audio_differs {
            Some(v) => v,
            None => audio_keys(&lp) != audio_keys(&d),
        };
        let mut a = default_config().clone();
        let mut b = default_config().clone();
        copy_section(s, &lp, &mut a);
        copy_section(s, &d, &mut b);
        let v = a != b || audio_differs;
        self.remember(|m| {
            m.audio_differs = Some(audio_differs);
            m.held.insert(s, v);
        });
        v
    }

    /// Keep the draft on top of the settings in effect (`now`): what was
    /// changed elsewhere shows here, and what's being edited here stays.
    pub fn rebase(&mut self, now: &Config) {
        if self.original == *now {
            return;
        }
        self.forget_derived();
        // (Changed elsewhere: "Undo changes on this page" keeps that too.)
        if let Some((_, start)) = self.page_start.as_mut() {
            *start = now.with_edits(&self.original, start);
        }
        self.draft = now.with_edits(&self.original, &self.draft);
        self.original = now.clone();
    }

    /// Something typed on the page, and still in its box.
    #[cfg(test)]
    pub fn type_in(&mut self, change: impl FnOnce(&mut Config)) {
        self.forget_derived();
        change(&mut self.draft);
    }

    /// "press a key…" pressed on Shortcuts.
    #[cfg(test)]
    pub fn wait_for_a_key(&mut self) {
        self.key_capture = Some(shortcuts::KeyCapture::Builtin(crate::control::shortcuts::Builtin::Marker));
    }

    /// This frame's change to apply, if it's time (see the module's notes).
    pub(super) fn live_step(&mut self, ctx: &egui::Context) -> Option<SettingsAction> {
        // (A clock just added takes the show's 12/24-hour format, as the app
        // would make it: otherwise it would be sent again and again.)
        self.draft.sync_clock_format();
        if !self.live_differs() {
            // (Nothing to save: an "Undo changes on this page" that only
            // dropped held changes doesn't name a later change.)
            self.next_label = None;
            return None;
        }
        let lp = self.live_part();
        if self.failed.as_deref() == Some(&lp) || self.live_problem().is_some() {
            return None;
        }
        // Still typing: wait for Enter or a click elsewhere.
        if ctx.egui_wants_keyboard_input() {
            return None;
        }
        let down = ctx.input(|i| i.pointer.any_down());
        if down && (settles(&self.original, &lp) || self.last_live.is_some_and(|t| t.elapsed() < DRAG_EVERY)) {
            ctx.request_repaint_after(DRAG_EVERY);
            return None;
        }
        self.last_live = Some(Instant::now());
        let label = self.next_label.take().unwrap_or_else(|| self.live_label(&lp));
        Some(SettingsAction::Live { cfg: lp, base: Box::new(self.original.clone()), label })
    }

    /// Leaving: what's waiting to be applied, whatever has the keyboard.
    pub fn take_live(&mut self) -> Option<SettingsAction> {
        // (Leaving stops waiting for a key.)
        self.key_capture = None;
        // (A scene's new name still in its box counts.)
        self.commit_scene_rename();
        self.draft.sync_clock_format();
        self.forget_derived();
        let lp = self.live_part();
        if lp == self.original || lp.check().is_err() {
            return None;
        }
        let label = self.next_label.take().unwrap_or_else(|| self.live_label(&lp));
        let base = Box::new(self.original.clone());
        // Counted as applied from here (the app applies it next).
        self.original = lp.clone();
        self.forget_derived();
        Some(SettingsAction::Live { cfg: lp, base, label })
    }

    /// Called by the app after it applied a live change (`sent`), with the
    /// settings now in effect.
    pub fn applied_live(&mut self, result: Result<(), String>, sent: &Config, now: &Config) {
        self.forget_derived();
        match result {
            Ok(()) => {
                // Why the last change didn't save goes; what a button did
                // ("Scheduled …", "Signed in as …") stays.
                if self.failed.take().is_some() || self.message.as_ref().is_some_and(|(_, err)| *err) {
                    self.message = None;
                }
                // Compared with what was sent, not with the settings before it:
                // that's in effect now, and the page has only what it holds
                // back to put on top. (Compared with before, whatever the app
                // finished off as it went in, like a new thing's identity,
                // counts as changed in both places: the page would send its
                // own again each frame, or add the same thing again.)
                self.draft = now.with_edits(sent, &self.draft);
                self.original = now.clone();
            }
            Err(e) => {
                self.message = Some((e, true));
                self.failed = Some(Box::new(sent.clone()));
                // (The draft keeps the change, so it shows as not saved.)
                self.original = now.clone();
                // (What's refused goes back, or it would hold up every later change.)
                self.draft.output.codec = now.output.codec;
                self.draft.output.encoder = now.output.encoder.clone();
                self.draft.streaming.encoder = now.streaming.encoder.clone();
            }
        }
    }

    /// An Undo or Redo put settings back (`now`): the page keeps what's
    /// held back on it.
    pub fn restored(&mut self, now: &Config) {
        self.rebase_any(now);
    }

    /// Everything was replaced (a show loaded, settings imported or reset):
    /// the page starts again from `now`, with nothing held.
    pub fn replaced(&mut self, now: &Config) {
        // (A file window still open was for the show before.)
        picks::reset();
        self.forget_derived();
        self.draft = now.clone();
        self.original = now.clone();
        self.failed = None;
        self.page_start = None;
        self.scene_rename = None;
    }

    /// The app changed the saved shows as More › Shows asked (`now`: the
    /// settings in effect; the open show's name may be another).
    pub fn shows_edited(&mut self, result: Result<String, String>, now: &Config) {
        self.rebase_any(now);
        // ("Undo changes on this page" doesn't bring back a deleted show.)
        if let Some((_, start)) = self.page_start.as_mut() {
            start.ui.profile = now.ui.profile.clone();
        }
        self.message = Some(match result {
            Ok(done) => (done, false),
            Err(e) => (e, true),
        });
    }

    fn rebase_any(&mut self, now: &Config) {
        self.forget_derived();
        if self.original != *now {
            self.draft = now.with_edits(&self.original, &self.draft);
            self.original = now.clone();
        }
    }

    /// What an Undo step of this change is called ("Undone: …").
    fn live_label(&self, lp: &Config) -> String {
        let o = &self.original;
        let changed: Vec<&SourceConfig> = lp.sources.iter().filter(|s| !o.sources.iter().any(|x| x == *s)).collect();
        let inputs: Vec<&AudioConfig> = lp.audio.iter().filter(|a| !o.audio.iter().any(|x| x == *a)).collect();
        let graphics: Vec<&crate::config::Graphic> = lp.graphics.iter().filter(|g| !o.graphics.contains(g)).collect();
        match (changed.as_slice(), inputs.as_slice()) {
            ([one], []) => format!("{} settings", one.name),
            ([], [one]) if lp.mix == o.mix && lp.pads == o.pads => format!("{} settings", one.name),
            ([], _) if lp.guests != o.guests => "Remote guests settings".into(),
            ([], _) if lp.pads != o.pads => "Sound pads".into(),
            ([], _) if lp.syrinscape != o.syrinscape => "Syrinscape settings".into(),
            ([], _) if lp.mix.monitor_device != o.mix.monitor_device || lp.mix.monitor_source != o.mix.monitor_source || lp.mix.monitor_volume_db != o.mix.monitor_volume_db => "Headphones".into(),
            ([], _) if lp.mix != o.mix => "Mixer settings".into(),
            ([], _) if lp.scenes != o.scenes => scenes_label(&o.scenes, &lp.scenes),
            ([], _) if lp.transition.preview_mode != o.transition.preview_mode => "Preview".into(),
            ([], _) if lp.transition != o.transition => "Transition".into(),
            ([], _) if lp.auto_switch != o.auto_switch => "Auto-switching".into(),
            ([], _) if lp.replay != o.replay => "Replay settings".into(),
            ([], _) if lp.style != o.style => "Program picture".into(),
            ([], []) if lp.graphics.len() > o.graphics.len() => "Add a graphic".into(),
            ([], []) if lp.graphics.len() < o.graphics.len() => "Remove a graphic".into(),
            ([], []) if graphics.len() == 1 => format!("{} graphic", graphics[0].name),
            ([], []) if lp.graphics != o.graphics => "Graphics".into(),
            ([], []) if lp.show_colors != o.show_colors => "Show colours".into(),
            ([], []) if lp.rotations != o.rotations => "Graphics taking turns".into(),
            ([], []) if lp.captions != o.captions => "Captions settings".into(),
            ([], []) if lp.rundown != o.rundown => "Rundown".into(),
            ([], []) if lp.macros != o.macros => "Macros".into(),
            ([], []) if lp.prompter != o.prompter => "Teleprompter".into(),
            ([], []) if lp.comments.youtube_api_key != o.comments.youtube_api_key => "YouTube API key".into(),
            ([], []) if lp.comments != o.comments => "Viewer comments settings".into(),
            ([], []) if lp.remote != o.remote => "Phone remote settings".into(),
            ([], []) if lp.osc != o.osc || lp.midi != o.midi => "OSC and MIDI settings".into(),
            ([], []) if lp.keys != o.keys => "Shortcuts".into(),
            ([], []) if lp.output != o.output || lp.podcast != o.podcast => "Recording settings".into(),
            ([], []) if lp.streaming != o.streaming || lp.schedule != o.schedule || lp.ui.confirm_end_stream != o.ui.confirm_end_stream => "Streaming settings".into(),
            ([], []) if lp.vertical != o.vertical => "Vertical version".into(),
            ([], []) if lp.upload != o.upload => "Upload settings".into(),
            ([], []) if lp.display != o.display || lp.ndi_out != o.ndi_out => "Screens & virtual camera".into(),
            ([], []) if lp.ui != o.ui => "General settings".into(),
            ([], []) => "Settings change".into(),
            ([], _) => "Sound inputs".into(),
            _ => "Sources settings".into(),
        }
    }

    /// "Undo these": the held changes go; what's applied stays.
    fn drop_held(&mut self) {
        let lp = self.live_part();
        for s in LIVE {
            copy_section(*s, &lp, &mut self.draft);
        }
        // (Inputs added, removed or reopened go; a level changed on Sound stays.)
        self.draft.audio = without_reopening(&self.original, &self.draft).audio;
        self.draft.program = self.original.program.clone();
    }

    /// The page as it was when it was opened (for "Undo changes on this
    /// page"), noted the first time it's drawn.
    fn page_start(&mut self) -> &Config {
        if self.page_start.as_ref().is_none_or(|(s, _)| *s != self.section) {
            self.page_start = Some((self.section, self.original.clone()));
        }
        &self.page_start.as_ref().expect("just set").1
    }

    /// Whether this page has changed since it was opened.
    fn page_changed(&mut self) -> bool {
        let section = self.section;
        let start = self.page_start().clone();
        let (mut a, mut b) = (Config::default(), Config::default());
        copy_section(section, &start, &mut a);
        copy_section(section, &self.draft, &mut b);
        a != b
    }

    /// "Undo changes on this page": back to how it was when it was opened,
    /// as one Undo step (what restarts a source waits on the bar as usual).
    pub(super) fn undo_page(&mut self) {
        self.forget_derived();
        let section = self.section;
        let start = self.page_start().clone();
        self.scene_rename = None;
        copy_section(section, &start, &mut self.draft);
        self.next_label = Some("Undo changes on this page".into());
    }

    /// The bar under every page: Undo and Redo, how saving is going, and
    /// the held changes with their Apply.
    pub(super) fn live_bar(&mut self, ui: &mut egui::Ui, info: &SettingsContext) -> Option<SettingsAction> {
        let mut action = None;
        let valid = self.draft.check();
        let (held, restarts) = held_list(&self.original, &self.draft);
        let held = if self.held(self.section) { held } else { Vec::new() };
        let live = info.recording || info.streaming;
        let typing = ui.ctx().egui_wants_keyboard_input() && self.live_differs();
        let changed = self.page_changed();
        let key = &info.undo_key;
        let narrow = ui.available_width() < 760.0;
        // (With changes waiting there's no room beside the buttons there.)
        let below = narrow && !held.is_empty();
        ui.horizontal(|ui| {
            let undo = ui.add_enabled(info.undo.is_some(), egui::Button::new("↶ Undo")).on_hover_text(match &info.undo {
                Some(l) if key.is_empty() => format!("Undo: {l}"),
                Some(l) => format!("Undo: {l} ({key} when you're not typing)"),
                None => "Nothing to undo".into(),
            });
            if undo.clicked() {
                action = Some(SettingsAction::Undo);
            }
            let redo = ui.add_enabled(info.redo.is_some(), egui::Button::new("↷ Redo")).on_hover_text(match &info.redo {
                Some(l) => format!("Redo: {l}"),
                None => "Nothing to redo".into(),
            });
            if redo.clicked() {
                action = Some(SettingsAction::Redo);
            }
            // (Shorter where the page is narrow: a small window at a big interface size.)
            let back = ui.add_enabled(changed, egui::Button::new(if narrow { "Undo page" } else { "Undo changes on this page" }));
            let tip = if key.is_empty() { "Put this page back as it was when you opened it (↶ Undo brings the changes back)".to_string() } else { format!("Put this page back as it was when you opened it ({key} or ↶ Undo brings the changes back)") };
            if back.on_hover_text(tip).on_disabled_hover_text("Nothing changed on this page since you opened it").clicked() {
                self.undo_page();
            }
            ui.add_space(8.0);
            let apply = match restarts {
                Restarts::Cameras => "Apply (restarts cameras)",
                Restarts::Inputs => "Apply (restarts inputs)",
                Restarts::Nothing => "Apply",
            };
            // The words here stop short of Undo these and Apply, which are the
            // way out of a problem: a long message is cut, with all of it on hover.
            let buttons = if held.is_empty() {
                0.0
            } else {
                let width = |t: &str| ui.painter().layout_no_wrap(t.to_string(), egui::TextStyle::Button.resolve(ui.style()), Color32::WHITE).size().x + ui.spacing().button_padding.x * 2.0 + ui.spacing().item_spacing.x;
                width(apply) + width("Undo these") + 8.0
            };
            let room = ui.available_width() - buttons;
            if !below {
                action = self.bar_words(ui, &valid, typing, held.is_empty(), room).or(action.take());
            }
            if !held.is_empty() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let blocked = live && self.original.needs_restart(&self.draft);
                    let can = valid.is_ok() && !blocked;
                    let b = egui::Button::new(RichText::new(apply).color(Color32::WHITE)).fill(ACCENT_FILL()).min_size(vec2(0.0, BUTTON));
                    let why = if blocked { "Stop recording and streaming to change the program's settings (its size, frame rate or background, or how sharp the monitors are)" } else { "Fix what's marked first" };
                    if ui.add_enabled(can, b).on_hover_text("These changes open, close or restart sources or sound inputs, so they wait for you").on_disabled_hover_text(why).clicked() {
                        action = Some(self.apply(info));
                    }
                    if ui.button("Undo these").on_hover_text("Forget the changes waiting here (what's already saved stays)").clicked() {
                        self.drop_held();
                    }
                    let what = format!("Waiting: {}", held.join(" · "));
                    // (Beside a long message there may be no room left for it.)
                    if !below && ui.available_width() > 60.0 {
                        ui.add(egui::Label::new(RichText::new(what.clone()).color(AMBER())).truncate()).on_hover_text(what);
                    }
                });
            }
        });
        if below {
            let room = ui.available_width();
            if valid.is_err() || self.message.is_some() || typing {
                action = self.bar_words(ui, &valid, typing, false, room).or(action.take());
            } else {
                short_label(ui, RichText::new(format!("Waiting: {}", held.join(" · "))).color(AMBER()), room);
            }
        }
        action
    }

    /// What the bar says: a problem, what the last button did, or how saving
    /// is going (nothing, with changes waiting).
    fn bar_words(&mut self, ui: &mut egui::Ui, valid: &Result<(), crate::config::Problem>, typing: bool, none_held: bool, room: f32) -> Option<SettingsAction> {
        let mut action = None;
        if let Err(e) = valid {
            let what = format!("⚠ {}", e.message);
            let text = egui::WidgetText::from(RichText::new(&what).color(AMBER())).into_galley(ui, Some(egui::TextWrapMode::Truncate), room.max(24.0), egui::TextStyle::Body);
            let tip = if text.elided { format!("{what}\nClick to go there") } else { "Click to go there".into() };
            let r = ui.add(egui::Label::new(text).sense(egui::Sense::click()));
            if r.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip).clicked() {
                use crate::config::ProblemAt;
                action = Some(SettingsAction::Go(match e.at {
                    ProblemAt::Source(i) => {
                        self.sel_source = i;
                        "sources/cameras/list"
                    }
                    ProblemAt::Audio(i) => {
                        self.sel_audio = i;
                        "sound/inputs/inputs"
                    }
                    ProblemAt::Program => "scenes/program/picture",
                    ProblemAt::Recording => "record/recording/quality",
                    ProblemAt::Streaming => "record/streaming/where",
                    ProblemAt::Control => "more/control/remote",
                }));
            }
        } else if let Some((m, err)) = &self.message {
            // Why the last change didn't save, or what a button did ("Exported to…").
            short_label(ui, RichText::new(m).color(if *err { ERROR() } else { TEXT_DIM() }), room);
        } else if typing {
            short_label(ui, RichText::new("Saves when you press Enter or click elsewhere").color(TEXT_DIM()), room);
        } else if none_held {
            short_label(ui, RichText::new("✓ Changes save as you make them").color(TEXT_DIM()), room);
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Within one frame the held-change answers are worked out once, and
    /// are worked out again after the draft or the settings change.
    #[test]
    fn one_frame_remembers_and_then_forgets() {
        let applied = two();
        let mut win = SettingsUi::new(applied.clone());
        win.begin_pass(1);
        assert!(!win.unapplied());
        win.draft.sources[1].device = "test:bars".into();
        // (Remembered: the edit isn't seen until something says the draft changed.)
        assert!(!win.unapplied());
        win.forget_derived();
        assert!(win.unapplied());
        assert!(win.held(Section::Sources));
        assert!(!win.held(Section::Audio));
        // A new frame starts from scratch.
        win.draft.sources[1].device = "test".into();
        win.begin_pass(2);
        assert!(!win.unapplied());
    }

    /// Without a frame begun, nothing is remembered (as in every other test).
    #[test]
    fn no_frame_no_memory() {
        let mut win = SettingsUi::new(two());
        assert!(!win.unapplied());
        win.draft.sources[1].device = "test:bars".into();
        assert!(win.unapplied());
    }

    /// Whatever the bar has to say, Undo these and Apply stay in the
    /// window and nothing is drawn over them.
    #[test]
    fn the_bottom_bar_keeps_its_buttons_clear() {
        let long = "Phone camera added. Phones join through the guest link, so Guests is now switched on (Sources › Guests).";
        for case in ["a problem", "a message", "nothing"] {
            for width in [575.0, 751.0, 908.0, 1188.0, 1388.0] {
                let ctx = egui::Context::default();
                let mut win = SettingsUi::new(two()).open_at(Section::Sources);
                win.draft.sources[1].device = if case == "a problem" { "vptz:".into() } else { "test:bars".into() };
                win.message = (case == "a message").then(|| (long.to_string(), false));
                assert_eq!(win.draft.check().is_err(), case == "a problem");
                let info = crate::settings::tests::ctx(false);
                let mut bar = egui::Rect::NOTHING;
                let found = crate::settings::tests::words(&ctx, egui::vec2(width, 200.0), |ui| {
                    ui.set_max_width(width);
                    bar = ui.scope(|ui| win.live_bar(ui, &info)).response.rect;
                });
                assert!(bar.width() <= width + 0.5, "{case} at {width}: the bar is {} wide", bar.width());
                let at = |w: &str| found.iter().find(|(t, _)| t.starts_with(w)).unwrap_or_else(|| panic!("{case} at {width}: no {w:?} in {found:?}")).1;
                let undo = at("Undo these");
                assert!(at("Apply").right() <= width, "{case} at {width}");
                for (t, r) in &found {
                    assert!(t.starts_with("Undo these") || t.starts_with("Apply") || r.top() > undo.bottom() || r.right() < undo.left(), "{case} at {width}: {t:?} runs into the buttons");
                }
            }
        }
    }

    fn two() -> Config {
        let mut c = Config::default();
        c.sources = vec![
            SourceConfig { name: "Couch".into(), device: "test".into(), ..Default::default() },
            SourceConfig { name: "Host".into(), device: "test".into(), ..Default::default() },
        ];
        c.assign_uids();
        c
    }

    /// Who's in a picture and its look go straight on; a new device waits.
    #[test]
    fn reopening_changes_are_held_back() {
        let applied = two();
        let mut edited = applied.clone();
        edited.sources[0].person = "Maya".into();
        edited.sources[0].look.mirror = true;
        edited.sources[1].device = "test:bars".into();
        edited.sources.push(SourceConfig { name: "New".into(), device: "test".into(), ..Default::default() });
        let now = without_reopening(&applied, &edited);
        assert_eq!(now.sources.len(), 2);
        assert_eq!(now.sources[0].person, "Maya");
        assert!(now.sources[0].look.mirror);
        assert_eq!(now.sources[1].device, "test");
        assert!(!applied.lineup_changed(&now), "nothing reopens");
        let (list, restarts) = held_list(&applied, &edited);
        assert_eq!(restarts, Restarts::Cameras);
        assert_eq!(list, vec!["restarts Host".to_string(), "adds New".to_string()]);
    }

    /// The page applies its live changes, keeps the held ones, and a desk
    /// change made meanwhile shows on the page and isn't undone.
    #[test]
    fn saves_as_you_go_and_keeps_desk_changes() {
        let applied = two();
        let mut win = SettingsUi::new(applied.clone()).open_at(Section::Sources);
        win.draft.sources[0].person = "Maya".into();
        win.draft.sources[1].device = "test:bars".into();
        assert!(win.held(Section::Sources));
        let ctx = egui::Context::default();
        let Some(SettingsAction::Live { cfg, base, .. }) = win.live_step(&ctx) else { panic!("nothing to save") };
        // Meanwhile on the desk: a PTZ preset saved on the Host camera.
        let mut live = applied.clone();
        live.sources[1].ptz.presets.push(crate::config::PtzPreset { name: "Close".into(), ..Default::default() });
        let now = live.with_edits(&base, &cfg);
        assert_eq!(now.sources[0].person, "Maya");
        assert_eq!(now.sources[1].ptz.presets.len(), 1, "the desk's preset stays");
        win.applied_live(Ok(()), &cfg, &now);
        // Applied: nothing more to send, the held change still waits, the preset shows.
        assert!(win.live_step(&ctx).is_none());
        assert_eq!(win.draft.sources[1].device, "test:bars");
        assert_eq!(win.draft.sources[1].ptz.presets.len(), 1);
        assert!(win.held(Section::Sources));
        win.drop_held();
        assert!(!win.held(Section::Sources));
        assert!(!win.unapplied());
    }

    /// What the app finishes off as it saves a change (the identity of a new
    /// thing in a list, here) comes back to the page and isn't sent again
    /// (review keys 1), and what's held for Apply is still held.
    #[test]
    fn whats_finished_off_as_its_saved_isnt_sent_again() {
        use crate::config::Segment;
        let mut applied = two();
        applied.rundown.segments = vec![Segment { name: "Intro".into(), ..Default::default() }];
        applied.assign_uids();
        let ctx = egui::Context::default();
        let mut win = SettingsUi::new(applied.clone()).open_at(Section::Rundown);
        win.draft.sources[1].device = "test:bars".into();
        win.draft.rundown.segments.push(Segment { name: "Interview".into(), ..Default::default() });
        let Some(SettingsAction::Live { cfg, base, .. }) = win.live_step(&ctx) else { panic!("nothing to save") };
        let mut now = applied.with_edits(&base, &cfg);
        now.assign_uids();
        win.applied_live(Ok(()), &cfg, &now);
        assert!(win.live_step(&ctx).is_none(), "sent once");
        assert_eq!(win.draft.rundown.segments, now.rundown.segments);
        assert_eq!(now.rundown.segments.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Intro", "Interview"]);
        assert_eq!(win.draft.sources[1].device, "test:bars");
        assert!(win.held(Section::Sources));
    }

    /// A change that failed isn't sent again until it changes; leaving
    /// sends what's waiting even while typing.
    #[test]
    fn failed_changes_wait_and_leaving_sends_the_rest() {
        let applied = two();
        let mut win = SettingsUi::new(applied.clone()).open_at(Section::Sources);
        win.draft.sources[0].role = "Host".into();
        let ctx = egui::Context::default();
        let Some(SettingsAction::Live { cfg, .. }) = win.live_step(&ctx) else { panic!() };
        win.applied_live(Err("no".into()), &cfg, &applied);
        assert!(win.live_step(&ctx).is_none(), "not sent again");
        win.draft.sources[0].role = "Hostess".into();
        assert!(win.take_live().is_some());
        assert!(!win.unapplied(), "counted as applied once handed over");
    }

    /// A codec or encoder that's refused (while recording, or one that isn't
    /// on this computer) goes back, and later changes save.
    #[test]
    fn a_refused_codec_doesnt_hold_up_later_changes() {
        let applied = two();
        let mut win = SettingsUi::new(applied.clone()).open_at(Section::Recording);
        let ctx = egui::Context::default();
        win.draft.output.codec = crate::config::Codec::H265;
        win.draft.output.encoder = "nvenc".into();
        win.draft.streaming.encoder = "nvenc".into();
        let Some(SettingsAction::Live { cfg, .. }) = win.live_step(&ctx) else { panic!("not sent") };
        win.applied_live(Err("stop recording first".into()), &cfg, &applied);
        assert!(win.draft == applied, "back as it was");
        assert!(win.live_step(&ctx).is_none() && !win.unapplied(), "nothing left waiting");
        assert!(win.message.as_ref().is_some_and(|(_, err)| *err), "it says why");
        win.draft.sources[0].role = "Host".into();
        let Some(SettingsAction::Live { cfg, .. }) = win.live_step(&ctx) else { panic!("the next one isn't sent") };
        assert_eq!((cfg.sources[0].role.as_str(), cfg.output.codec), ("Host", applied.output.codec));
    }

    /// The source picked last time comes back by name (forensics settings
    /// #2), unless one was asked for; a gone one leaves the first.
    #[test]
    fn remembers_the_picked_source_by_name() {
        let mut c = two();
        let mut win = SettingsUi::new(c.clone());
        win.restore_source("Host");
        assert_eq!(win.source_name().as_deref(), Some("Host"));
        let mut win = SettingsUi::new(c.clone()).select_source(0);
        win.restore_source("Host");
        assert_eq!(win.source_name().as_deref(), Some("Couch"), "an asked-for source stays");
        c.sources.swap(0, 1);
        let mut win = SettingsUi::new(c.clone());
        win.restore_source("Gone");
        assert_eq!(win.sel_source, 0);
    }

    /// A level changed on an old page isn't dropped by "Undo these".
    #[test]
    fn undo_these_keeps_other_pages_levels() {
        let mut applied = two();
        applied.audio = vec![crate::config::AudioConfig { name: "Mic".into(), device: "test".into(), ..Default::default() }];
        applied.assign_uids();
        let mut win = SettingsUi::new(applied.clone()).open_at(Section::Sources);
        win.draft.audio[0].gain_db = 6.0;
        win.draft.sources[1].device = "test:bars".into();
        assert!(win.held(Section::Sources));
        win.drop_held();
        assert_eq!(win.draft.audio[0].gain_db, 6.0);
        assert!(!win.held(Section::Sources));
    }

    /// Graphics save as you go: a clock just added takes the show's 12/24-
    /// hour format and is sent once, not again every frame; the picked
    /// graphic comes back by name.
    #[test]
    fn graphics_save_as_you_go() {
        use crate::config::{ClockKind, Graphic};
        let applied = two();
        assert!(!applied.ui.clock_12h);
        let mut win = SettingsUi::new(applied.clone()).open_at(Section::Graphics);
        win.draft.graphics.push(Graphic::clock("Clock", ClockKind::Time, ""));
        let ctx = egui::Context::default();
        let Some(SettingsAction::Live { cfg, base, label }) = win.live_step(&ctx) else { panic!("nothing to save") };
        assert_eq!(label, "Add a graphic");
        assert!(cfg.graphics[0].clock_24h, "the show's format");
        let mut now = applied.with_edits(&base, &cfg);
        now.sync_clock_format();
        win.applied_live(Ok(()), &cfg, &now);
        assert!(win.live_step(&ctx).is_none(), "sent once");
        assert!(!win.unapplied());
        win.draft.graphics.push(Graphic::names("Names"));
        let mut win2 = SettingsUi::new(win.draft.clone()).open_at(Section::Graphics);
        win2.restore_graphic("names");
        assert_eq!(win2.graphic_name().as_deref(), Some("Names"));
    }

    /// A show colour changed: saved straight away, as one Undo step with
    /// its own name.
    #[test]
    fn show_colours_save_as_you_go() {
        use crate::config::Graphic;
        let mut applied = two();
        applied.graphics = vec![Graphic::title("Title", "Maya", "Host"), Graphic::names("Names")];
        applied.sync_clock_format();
        let ctx = egui::Context::default();
        let mut win = SettingsUi::new(applied.clone()).open_at(Section::Graphics);
        assert!(!win.page_changed());
        win.draft.show_colors.accent = "#d01020".into();
        let Some(SettingsAction::Live { cfg, base, label }) = win.live_step(&ctx) else { panic!("nothing to save") };
        assert_eq!(label, "Show colours");
        assert_eq!(cfg.graphics, applied.graphics, "the graphics themselves don't change");
        assert!(cfg.colored_graphics().iter().all(|g| g.accent_color == "#d01020"), "but every one follows");
        win.applied_live(Ok(()), &cfg, &applied.with_edits(&base, &cfg));
        assert!(win.live_step(&ctx).is_none() && !win.unapplied());
        win.undo_page();
        assert_eq!(win.draft.show_colors, applied.show_colors);
    }

    /// The More area's pages save as you go too: the rundown, a macro, the
    /// teleprompter, the remote, shortcuts and the app's own settings.
    #[test]
    fn more_pages_save_as_you_go() {
        let applied = with_scenes();
        let ctx = egui::Context::default();
        type Edit = (Section, fn(&mut Config), &'static str);
        let edits: [Edit; 6] = [
            (Section::Rundown, |c| c.rundown.segments[0].seconds = 90, "Rundown"),
            (Section::Macros, |c| c.macros[0].name = "Break".into(), "Macros"),
            (Section::Prompter, |c| c.prompter.mirror = !c.prompter.mirror, "Teleprompter"),
            (Section::Control, |c| c.remote.enabled = !c.remote.enabled, "Phone remote settings"),
            (Section::Shortcuts, |c| c.keys.builtin.insert("record".into(), String::new()).map_or((), |_| ()), "Shortcuts"),
            (Section::General, |c| c.ui.check_updates = !c.ui.check_updates, "General settings"),
        ];
        for (page, edit, want) in edits {
            let mut win = SettingsUi::new(applied.clone()).open_at(page);
            edit(&mut win.draft);
            let Some(SettingsAction::Live { cfg, label, .. }) = win.live_step(&ctx) else { panic!("{page:?}: nothing to save") };
            assert_eq!(label, want);
            win.applied_live(Ok(()), &cfg, &cfg);
            assert!(!win.unapplied(), "{page:?}: nothing waits");
            assert!(!win.held(page));
        }
    }

    /// A port or the interface size being dragged applies when it's let go.
    #[test]
    fn ports_and_size_apply_when_let_go() {
        let applied = two();
        let mut moved = applied.clone();
        moved.remote.port += 1;
        assert!(settles(&applied, &moved));
        let mut moved = applied.clone();
        moved.guests.port += 1;
        assert!(settles(&applied, &moved), "each step would restart the guest page, and its public link with it");
        let mut moved = applied.clone();
        moved.ui.scale = 1.25;
        assert!(settles(&applied, &moved));
        let mut other = applied.clone();
        other.remote.enabled = !other.remote.enabled;
        assert!(!settles(&applied, &other));
    }

    /// "Undo changes on this page": back to how it was when it was opened,
    /// keeping what was changed on the desk meanwhile.
    #[test]
    fn undo_changes_on_this_page() {
        let applied = with_scenes();
        let ctx = egui::Context::default();
        let mut win = SettingsUi::new(applied.clone()).open_at(Section::Rundown);
        assert!(!win.page_changed());
        win.draft.rundown.segments[0].seconds = 90;
        let Some(SettingsAction::Live { cfg, .. }) = win.live_step(&ctx) else { panic!() };
        win.applied_live(Ok(()), &cfg, &cfg);
        assert!(win.page_changed());
        // Meanwhile on the desk: a macro renamed.
        let mut desk = cfg.clone();
        desk.macros[0].name = "Desk".into();
        win.rebase(&desk);
        win.undo_page();
        let Some(SettingsAction::Live { cfg, label, .. }) = win.live_step(&ctx) else { panic!() };
        assert_eq!(label, "Undo changes on this page");
        assert_eq!(cfg.rundown.segments[0].seconds, applied.rundown.segments[0].seconds);
        assert_eq!(cfg.macros[0].name, "Desk", "the desk's change stays");
    }

    fn with_mics() -> Config {
        let mut c = two();
        c.audio = vec![
            crate::config::AudioConfig { name: "Host mic".into(), device: "test".into(), ..Default::default() },
            crate::config::AudioConfig { name: "Guest mic".into(), device: "test".into(), ..Default::default() },
        ];
        c.assign_uids();
        c
    }

    /// Sound › Inputs: a level, ON or processing goes straight on; a new
    /// input or a new device waits on the bar, which says what it does.
    #[test]
    fn inputs_save_as_you_go_and_new_ones_wait() {
        let applied = with_mics();
        let mut win = SettingsUi::new(applied.clone()).open_at(Section::Audio);
        win.draft.audio[0].gain_db = -52.5;
        win.draft.audio[0].processing.enabled = true;
        win.draft.audio[1].device = "test:other".into();
        win.draft.audio.push(crate::config::AudioConfig { name: "USB mic".into(), device: "test".into(), ..Default::default() });
        assert!(win.held(Section::Audio));
        let (list, restarts) = held_list(&win.original, &win.draft);
        assert_eq!(list, vec!["restarts Guest mic".to_string(), "adds USB mic".to_string()]);
        assert_eq!(restarts, Restarts::Inputs);
        let Some(SettingsAction::Live { cfg, label, .. }) = win.live_step(&egui::Context::default()) else { panic!("nothing to save") };
        assert_eq!(label, "Host mic settings");
        assert_eq!(cfg.audio.len(), 2, "the new input waits");
        assert_eq!(cfg.audio[0].gain_db, -52.5, "not rounded or pulled up to −40 (numbers audit #2)");
        assert_eq!(cfg.audio[1].device, "test", "the new device waits");
        assert!(!applied.lineup_changed(&cfg), "nothing reopens");
        win.applied_live(Ok(()), &cfg, &cfg);
        assert!(win.held(Section::Audio));
        win.drop_held();
        assert!(!win.held(Section::Audio));
        assert_eq!(win.draft.audio[0].gain_db, -52.5, "what's saved stays");
    }

    /// Sound › Mixer and Headphones & talkback apply as made; Sound › Pads
    /// saves its pads, and the Sound pads input it adds waits for Apply.
    #[test]
    fn mixer_and_pads_save_as_you_go() {
        let applied = with_mics();
        let mut win = SettingsUi::new(applied.clone()).open_at(Section::Mixing);
        win.draft.mix.limiter = !win.draft.mix.limiter;
        win.draft.audio[1].duck = true;
        let ctx = egui::Context::default();
        let Some(SettingsAction::Live { cfg, label, .. }) = win.live_step(&ctx) else { panic!() };
        assert_eq!(cfg.mix.limiter, !applied.mix.limiter);
        assert!(cfg.audio[1].duck, "the ticks on the inputs go with it");
        assert_eq!(label, "Mixer settings");
        win.applied_live(Ok(()), &cfg, &cfg);
        assert!(!win.unapplied());

        let applied = cfg;
        let mut win = SettingsUi::new(applied.clone()).open_at(Section::Pads);
        win.draft.pads.push(crate::config::Pad { name: "Applause".into(), ..Default::default() });
        win.draft.audio.push(crate::config::AudioConfig { name: "Sound pads".into(), device: "pads".into(), ..Default::default() });
        let Some(SettingsAction::Live { cfg, label, .. }) = win.live_step(&ctx) else { panic!() };
        assert_eq!(label, "Sound pads");
        assert_eq!(cfg.pads.len(), 1);
        assert_eq!(cfg.audio.len(), 2, "the input waits");
        win.applied_live(Ok(()), &cfg, &cfg);
        assert!(win.held(Section::Pads));
        assert_eq!(held_list(&win.original, &win.draft), (vec!["adds Sound pads".to_string()], Restarts::Nothing));
    }
    fn with_scenes() -> Config {
        let mut c = two();
        c.scenes = ["Wide", "Host", "Grid"].iter().map(|n| crate::scene::Scene { name: n.to_string(), ..Default::default() }).collect();
        c.rundown.segments.push(crate::config::Segment { name: "Intro".into(), scene: "Host".into(), ..Default::default() });
        c.macros.push(crate::config::Macro { name: "Go".into(), commands: vec!["scene:3".into()], ..Default::default() });
        c
    }

    /// Scenes › Scenes: a rename applies when the box is left, with what
    /// picks the scene by name; a move takes "scene:3" along.
    #[test]
    fn scenes_save_as_you_go_with_what_picks_them() {
        let applied = with_scenes();
        let mut win = SettingsUi::new(applied.clone()).open_at(Section::Scenes);
        win.scene_rename = Some((1, "Presenter".into()));
        win.commit_scene_rename();
        let ctx = egui::Context::default();
        let Some(SettingsAction::Live { cfg, label, .. }) = win.live_step(&ctx) else { panic!("nothing to save") };
        assert_eq!(label, "Rename scene Host");
        assert_eq!(cfg.scenes[1].name, "Presenter");
        assert_eq!(cfg.rundown.segments[0].scene, "Presenter", "the rundown follows the name");
        win.applied_live(Ok(()), &cfg, &cfg);
        assert!(!win.held(Section::Scenes));
        // Grid moved to the top: the macro that took the third scene follows it.
        let before: Vec<String> = win.draft.scenes.iter().map(|s| s.name.clone()).collect();
        let grid = win.draft.scenes.remove(2);
        win.draft.scenes.insert(0, grid);
        let after: Vec<String> = win.draft.scenes.iter().map(|s| s.name.clone()).collect();
        crate::control::follow_scenes(&mut win.draft, &before, &after);
        let Some(SettingsAction::Live { cfg, label, .. }) = win.live_step(&ctx) else { panic!("nothing to save") };
        assert_eq!(label, "Move scene Grid");
        assert_eq!(cfg.macros[0].commands, vec!["scene:1".to_string()]);
        win.applied_live(Ok(()), &cfg, &cfg);
        assert!(!win.held(Section::Scenes));
        assert!(!win.unapplied(), "nothing waits");
    }

    /// A name still being typed is applied when you leave the page.
    #[test]
    fn leaving_scenes_keeps_a_name_being_typed() {
        let applied = with_scenes();
        let mut win = SettingsUi::new(applied).open_at(Section::Scenes);
        win.scene_rename = Some((0, "Wide shot".into()));
        let Some(SettingsAction::Live { cfg, .. }) = win.take_live() else { panic!("nothing handed over") };
        assert_eq!(cfg.scenes[0].name, "Wide shot");
        assert!(!win.unapplied());
    }

    /// Forensics settings #6: the transition is one setting. CUT / MIX and
    /// the length on the desk show on Scenes › Switching at once, and a
    /// change there applies at once (so the bank shows it).
    #[test]
    fn switching_and_the_bank_are_one_setting() {
        use crate::config::TransitionMode;
        let applied = two();
        let mut win = SettingsUi::new(applied.clone()).open_at(Section::Switching);
        // On the desk: MIX, 700 ms.
        let mut desk = applied.clone();
        desk.transition.mode = TransitionMode::Mix;
        desk.transition.duration_ms = 700;
        win.rebase(&desk);
        assert_eq!(win.draft.transition.mode, TransitionMode::Mix);
        assert_eq!(win.draft.transition.duration_ms, 700);
        assert!(!win.unapplied(), "nothing to apply: the page shows what's in effect");
        // On the page: Wipe.
        win.draft.transition.mode = TransitionMode::Wipe;
        let ctx = egui::Context::default();
        let Some(SettingsAction::Live { cfg, base, label }) = win.live_step(&ctx) else { panic!("nothing to save") };
        assert_eq!(label, "Transition");
        // Meanwhile on the desk the length went to 900: kept.
        let mut desk2 = desk.clone();
        desk2.transition.duration_ms = 900;
        let now = desk2.with_edits(&base, &cfg);
        assert_eq!(now.transition.mode, TransitionMode::Wipe);
        assert_eq!(now.transition.duration_ms, 900);
        win.applied_live(Ok(()), &cfg, &now);
        assert_eq!(win.draft.transition.duration_ms, 900);
        assert!(!win.unapplied());
        // The bank and the page grey the length for the same reasons.
        assert!(TransitionMode::Cut.fixed_length().is_some() && TransitionMode::Stinger.fixed_length().is_some());
        assert!(TransitionMode::Mix.fixed_length().is_none());
    }

    /// Scenes › Other › Program picture: the frame style applies at once;
    /// a new size restarts the cameras, so it waits on the bar.
    #[test]
    fn program_size_waits_and_frame_style_goes_on() {
        let applied = two();
        let mut win = SettingsUi::new(applied.clone()).open_at(Section::Program);
        win.draft.style.corner_radius = 12.0;
        win.draft.program.width = 1280;
        win.draft.program.height = 720;
        let Some(SettingsAction::Live { cfg, label, .. }) = win.live_step(&egui::Context::default()) else { panic!() };
        assert_eq!(label, "Program picture");
        assert_eq!(cfg.style.corner_radius, 12.0);
        assert!(!applied.needs_restart(&cfg), "nothing restarts");
        win.applied_live(Ok(()), &cfg, &cfg);
        assert!(win.held(Section::Program));
        let (list, restarts) = held_list(&win.original, &win.draft);
        assert_eq!((list, restarts), (vec!["restarts the program picture".to_string()], Restarts::Cameras));
    }

    #[test]
    fn scene_changes_are_named_for_undo() {
        let sc = |names: &[&str]| names.iter().map(|n| crate::scene::Scene { name: n.to_string(), ..Default::default() }).collect::<Vec<_>>();
        assert_eq!(scenes_label(&sc(&["A", "B"]), &sc(&["A", "B", "C"])), "New scene C");
        assert_eq!(scenes_label(&sc(&["A", "B"]), &sc(&["B"])), "Remove scene A");
        assert_eq!(scenes_label(&sc(&["A", "B"]), &sc(&["A", "Bee"])), "Rename scene B");
        assert_eq!(scenes_label(&sc(&["A", "B"]), &sc(&["B", "A"])), "Move scene A");
    }
}
