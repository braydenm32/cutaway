//! Undo and redo for what you build: scene layouts (moving, resizing,
//! filling and zooming frames; adding, removing, renaming, duplicating and
//! deleting scenes) and changes applied in Settings. Not the show itself:
//! taking scenes, recording or going live are never undone.

use crate::config::Config;
use crate::scene::Scene;
use std::time::{Duration, Instant};

/// What a step changed, so undoing it puts back only that (a scene edit
/// never undoes, say, the transition picked since).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Scene layouts and the list of scenes.
    Scenes,
    /// Titles' and tickers' text.
    Titles,
    /// Everything in Settings (and switching shows).
    Settings,
}

/// What an undo puts back.
#[derive(Clone)]
pub struct Snapshot {
    /// What the change was, for "Undone: …".
    pub label: String,
    pub kind: Kind,
    pub cfg: Config,
    pub scenes: Vec<Scene>,
    /// The scene on air (by name) when it was taken.
    pub live: String,
    /// The settings just after the change (filled in on the next frame), so
    /// undoing it takes back only what it changed: faders, mic ON/OFF and
    /// the like moved on the desk since stay as they are.
    pub after: Option<Config>,
    at: Instant,
}

impl Snapshot {
    pub fn new(kind: Kind, label: impl Into<String>, cfg: &Config, scenes: &[Scene], live: &str) -> Self {
        Snapshot { label: label.into(), kind, cfg: cfg.clone(), scenes: scenes.to_vec(), live: live.to_string(), after: None, at: Instant::now() }
    }

    /// The settings to put back onto `now`: with `after` known, only what
    /// this step changed (a three-way merge); otherwise the whole lot.
    pub fn settings_onto(&self, now: &Config) -> Config {
        let Some(after) = &self.after else { return self.cfg.clone() };
        let same_scenes = |c: &Config| Config { scenes: now.scenes.clone(), ..c.clone() };
        let mut out = now.with_edits(&same_scenes(after), &same_scenes(&self.cfg));
        out.scenes = now.scenes.clone();
        crate::control::follow_since(&mut out, now, after);
        out
    }

    /// Whether putting this back changes the settings (not just scenes).
    pub fn settings_differ(&self, cfg: &Config) -> bool {
        let strip = |c: &Config| Config { scenes: Vec::new(), ..c.clone() };
        strip(&self.cfg) != strip(cfg)
    }
}

#[derive(Default)]
pub struct History {
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
}

/// How many steps back are kept.
const DEPTH: usize = 50;
/// Changes of the same kind this close together are one step (a slider
/// dragged, the wheel scrolled).
const COALESCE: Duration = Duration::from_millis(1200);

impl History {
    /// Remember how things were before a change. A new change ends what
    /// could be redone.
    pub fn record(&mut self, before: Snapshot) {
        if let Some(top) = self.undo.last_mut() {
            if top.label == before.label && before.at.duration_since(top.at) < COALESCE {
                // Same gesture going on: keep the state from its start, but
                // count from now.
                top.at = before.at;
                top.after = None;
                self.redo.clear();
                return;
            }
        }
        self.undo.push(before);
        if self.undo.len() > DEPTH {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Note the settings as they are now as the result of the latest step,
    /// once (called every frame, so it lands just after the change).
    pub fn settle(&mut self, cfg: &Config) {
        if let Some(top) = self.undo.last_mut() {
            if top.kind == Kind::Settings && top.after.is_none() {
                top.after = Some(cfg.clone());
            }
        }
    }

    /// The opposite step: what was changed, the other way round.
    fn reverse(of: &Snapshot, now: Snapshot) -> Snapshot {
        match &of.after {
            Some(after) => Snapshot { label: of.label.clone(), kind: of.kind, cfg: after.clone(), after: Some(of.cfg.clone()), ..now },
            None => Snapshot { label: of.label.clone(), kind: of.kind, ..now },
        }
    }

    /// The state to go back to; `now` is kept to redo it.
    pub fn undo(&mut self, now: Snapshot) -> Option<Snapshot> {
        let back = self.undo.pop()?;
        self.redo.push(Self::reverse(&back, now));
        Some(back)
    }

    /// The state to go forward to; `now` is kept to undo it again.
    pub fn redo(&mut self, now: Snapshot) -> Option<Snapshot> {
        let fwd = self.redo.pop()?;
        let mut back = Self::reverse(&fwd, now);
        back.at = Instant::now() - COALESCE;
        self.undo.push(back);
        Some(fwd)
    }

    /// An undo or redo that couldn't be applied goes back on its stack.
    pub fn put_back_undo(&mut self, s: Snapshot) {
        self.redo.pop();
        self.undo.push(s);
    }

    pub fn put_back_redo(&mut self, s: Snapshot) {
        self.undo.pop();
        self.redo.push(s);
    }

    pub fn can_undo(&self) -> Option<&str> {
        self.undo.last().map(|s| s.label.as_str())
    }

    pub fn can_redo(&self) -> Option<&str> {
        self.redo.last().map(|s| s.label.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(label: &str, n: usize) -> Snapshot {
        let scenes = (0..n).map(|i| Scene { name: format!("S{i}"), ..Default::default() }).collect::<Vec<_>>();
        Snapshot::new(Kind::Scenes, label, &Config::default(), &scenes, "S0")
    }

    #[test]
    fn undo_then_redo() {
        let mut h = History::default();
        h.record(snap("Add scene", 1));
        assert_eq!(h.can_undo(), Some("Add scene"));
        let back = h.undo(snap("now", 2)).unwrap();
        assert_eq!(back.scenes.len(), 1);
        assert_eq!(h.can_redo(), Some("Add scene"));
        let fwd = h.redo(snap("now", 1)).unwrap();
        assert_eq!(fwd.scenes.len(), 2);
        assert_eq!(h.can_undo(), Some("Add scene"));
        assert!(h.can_redo().is_none());
    }

    #[test]
    fn one_gesture_is_one_step() {
        let mut h = History::default();
        h.record(snap("Zoom Cam 1", 1));
        h.record(snap("Zoom Cam 1", 2));
        h.record(snap("Zoom Cam 1", 3));
        // Back to before the gesture, in one step.
        assert_eq!(h.undo(snap("now", 4)).unwrap().scenes.len(), 1);
        assert!(h.can_undo().is_none());
        // Different changes are different steps.
        h.record(snap("Move Cam 1", 1));
        h.record(snap("Zoom Cam 1", 2));
        assert_eq!(h.undo(snap("now", 3)).unwrap().scenes.len(), 2);
        assert_eq!(h.undo(snap("now", 2)).unwrap().scenes.len(), 1);
    }

    #[test]
    fn a_new_change_ends_redo() {
        let mut h = History::default();
        h.record(snap("A", 1));
        h.undo(snap("now", 2));
        assert!(h.can_redo().is_some());
        h.record(snap("B", 1));
        assert!(h.can_redo().is_none());
    }

    #[test]
    fn keeps_a_limit() {
        let mut h = History::default();
        for i in 0..(DEPTH + 10) {
            h.record(snap(&format!("step {i}"), 1));
        }
        let mut n = 0;
        while h.undo(snap("now", 1)).is_some() {
            n += 1;
        }
        assert_eq!(n, DEPTH);
    }

    #[test]
    fn undo_takes_back_only_that_step() {
        // A step changed the frame rate; then the desk turned Preview on.
        let before = Config::default();
        let mut after = before.clone();
        after.program.fps = 50;
        let mut h = History::default();
        h.record(Snapshot::new(Kind::Settings, "Frame rate", &before, &[], ""));
        h.settle(&after);
        let mut now = after.clone();
        now.transition.preview_mode = !before.transition.preview_mode;
        let back = h.undo(Snapshot::new(Kind::Scenes, "", &now, &[], "")).unwrap();
        let undone = back.settings_onto(&now);
        assert_eq!(undone.program.fps, before.program.fps);
        assert_eq!(undone.transition.preview_mode, now.transition.preview_mode, "the desk's change stays");
        // Redo puts the frame rate back, still leaving the desk alone.
        let fwd = h.redo(Snapshot::new(Kind::Scenes, "", &undone, &[], "")).unwrap();
        let redone = fwd.settings_onto(&undone);
        assert_eq!(redone.program.fps, 50);
        assert_eq!(redone.transition.preview_mode, now.transition.preview_mode);
        // And undo again.
        let again = h.undo(Snapshot::new(Kind::Scenes, "", &redone, &[], "")).unwrap();
        assert_eq!(again.settings_onto(&redone).program.fps, before.program.fps);
    }

    /// Settings with these inputs (name, identity).
    fn with_inputs(inputs: &[(&str, u64)]) -> Config {
        let mut c = Config::default();
        c.audio = inputs.iter().map(|(name, uid)| crate::config::AudioConfig { name: name.to_string(), uid: *uid, ..Default::default() }).collect();
        c
    }

    /// Settings as Apply would put them in, with an Undo step for it.
    fn apply(h: &mut History, now: &mut Config, mut new: Config) {
        new.follow_inputs(now);
        crate::control::follow_sources(&mut new, now);
        h.record(Snapshot::new(Kind::Settings, format!("step {}", h.undo.len()), now, &[], ""));
        h.settle(&new);
        *now = new;
    }

    fn undo(h: &mut History, now: &mut Config) {
        *now = h.undo(Snapshot::new(Kind::Scenes, "", now, &[], "")).unwrap().settings_onto(now);
    }

    fn redo(h: &mut History, now: &mut Config) {
        *now = h.redo(Snapshot::new(Kind::Scenes, "", now, &[], "")).unwrap().settings_onto(now);
    }

    /// Guest 1 becomes Maya and Guest 2 becomes Guest 1, in one Apply. A
    /// presenter's output leaves both out, before, after, undone and redone:
    /// one that was missed would hear themselves.
    #[test]
    fn undoing_names_that_moved_along_leaves_out_the_same_guests() {
        let mut now = with_inputs(&[("Guest 1", 1), ("Guest 2", 2)]);
        now.mix.outputs = vec![crate::config::AudioOutput { minus: vec!["Guest 1".into(), "Guest 2".into()], ..Default::default() }];
        let mut h = History::default();
        let mut new = now.clone();
        (new.audio[0].name, new.audio[1].name) = ("Maya".into(), "Guest 1".into());
        apply(&mut h, &mut now, new);
        for _ in 0..2 {
            assert_eq!(now.mix.outputs[0].minus, ["Maya", "Guest 1"]);
            undo(&mut h, &mut now);
            assert_eq!(now.mix.outputs[0].minus, ["Guest 1", "Guest 2"]);
            redo(&mut h, &mut now);
        }
    }

    /// The talkback mic is removed and another gets its name, in one Apply or
    /// two. Undone, talkback is the mic it was, never the other: that one
    /// would drop out of the recording.
    #[test]
    fn undoing_a_reused_name_never_makes_the_host_the_talkback_mic() {
        let talkback = |c: &Config| c.audio.iter().find(|a| a.name == c.mix.talkback_input).map(|a| a.uid);
        for steps in [1, 2] {
            let mut now = with_inputs(&[("Mic 5", 5), ("Host", 1)]);
            now.mix.talkback_input = "Mic 5".into();
            let start = now.clone();
            let mut h = History::default();
            let mut new = now.clone();
            new.audio.remove(0);
            if steps == 2 {
                apply(&mut h, &mut now, new.clone());
            }
            new.audio[0].name = "Mic 5".into();
            apply(&mut h, &mut now, new);
            let end = now.clone();
            for _ in 0..2 {
                (0..steps).for_each(|_| undo(&mut h, &mut now));
                assert_eq!(talkback(&now), Some(5));
                assert!(now == start, "back exactly as it was");
                (0..steps).for_each(|_| redo(&mut h, &mut now));
                assert!(now == end);
            }
        }
    }

    /// Picked on the desk after the change (no step of its own): it goes on
    /// picking the same input when the names go back, or forward again.
    #[test]
    fn what_was_picked_on_the_desk_since_follows_an_undone_name() {
        let mut now = with_inputs(&[("Mic 5", 5), ("Host", 1)]);
        let mut h = History::default();
        let mut new = now.clone();
        new.audio[0].name = "Producer".into();
        apply(&mut h, &mut now, new);
        now.mix.monitor_source = "Producer".into();
        undo(&mut h, &mut now);
        assert_eq!(now.mix.monitor_source, "Mic 5");
        redo(&mut h, &mut now);
        assert_eq!(now.mix.monitor_source, "Producer");
        // The same when the two swapped names, whichever of them it is.
        let mut new = now.clone();
        (new.audio[0].name, new.audio[1].name) = ("Host".into(), "Producer".into());
        apply(&mut h, &mut now, new);
        assert_eq!(now.mix.monitor_source, "Host");
        now.mix.monitor_source = "Producer".into();
        undo(&mut h, &mut now);
        assert_eq!(now.mix.monitor_source, "Host");
    }

    /// The same for media players' and cameras' names in saved commands: a
    /// player renamed while another takes its name.
    #[test]
    fn undoing_a_reused_player_name_keeps_commands_on_their_player() {
        use crate::config::{Macro, SourceConfig};
        let player = |name: &str, uid| SourceConfig { name: name.into(), uid, device: "media".into(), ..Default::default() };
        let mut now = Config { sources: vec![player("Clips", 1), player("Music", 2)], ..Default::default() };
        now.macros = vec![Macro { name: "Break".into(), commands: vec!["media:Clips:play".into(), "media:Music:pause".into()], ..Default::default() }];
        now.replay.angle = "Clips".into();
        let mut h = History::default();
        let mut new = now.clone();
        (new.sources[0].name, new.sources[1].name) = ("Films".into(), "Clips".into());
        apply(&mut h, &mut now, new);
        for _ in 0..2 {
            assert_eq!((&now.macros[0].commands[..], now.replay.angle.as_str()), (&["media:Films:play".to_string(), "media:Clips:pause".into()][..], "Films"));
            undo(&mut h, &mut now);
            assert_eq!((&now.macros[0].commands[..], now.replay.angle.as_str()), (&["media:Clips:play".to_string(), "media:Music:pause".into()][..], "Clips"));
            redo(&mut h, &mut now);
        }
        // Picked since: it follows.
        now.replay.angle = "Clips".into();
        undo(&mut h, &mut now);
        assert_eq!(now.replay.angle, "Music");
    }

    #[test]
    fn scenes_alone_dont_count_as_settings() {
        let a = snap("x", 1);
        let mut cfg = Config::default();
        cfg.scenes = vec![Scene::default(); 3];
        assert!(!a.settings_differ(&cfg));
        cfg.program.fps = 50;
        assert!(a.settings_differ(&cfg));
    }
}
