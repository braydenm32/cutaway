//! Which scene is live, what's in preview, and the transition between
//! scenes. The compositor asks for the frame layout every time it renders.

use crate::util::LockExt;
use crate::config::{parse_color, Direction, TransitionMode};
use crate::media::{clock, Ns};
use crate::scene::{compose, PadState, Scene};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SwitchEvent {
    /// Host time of the switch.
    pub at: Ns,
    pub scene: String,
    pub mode: TransitionMode,
    pub duration_ms: u32,
    /// The single source shown full frame, if the scene is one: its
    /// identity (`SourceConfig::uid`), which stays put when sources are
    /// added, removed or moved during a take.
    pub angle: Option<usize>,
}

/// What the compositor draws for the program.
pub enum Layout {
    /// One arrangement of sources (including mid-mix glides).
    One(Vec<PadState>),
    /// Two whole scenes combined by a mix, wipe, push or dip.
    Two { from: Vec<PadState>, to: Vec<PadState>, mode: TransitionMode, t: f32, direction: [f32; 2], dip: [f32; 3] },
    /// A stinger playing over what's under it: `elapsed` since it started.
    Stinger { under: Box<Layout>, elapsed: Ns },
    /// A scene taken before the last transition had finished: from the
    /// picture that was on screen then, which the compositor keeps. `was` is
    /// that picture, the first time only (`Compositor::keep_picture`).
    Kept { was: Option<Box<Layout>>, to: Vec<PadState>, mode: TransitionMode, t: f32, direction: [f32; 2], dip: [f32; 3] },
}

impl Layout {
    /// The picture to keep before this is drawn, if there's one.
    pub fn to_keep(&self) -> Option<&Layout> {
        match self {
            Layout::Kept { was, .. } => was.as_deref(),
            Layout::Stinger { under, .. } => under.to_keep(),
            _ => None,
        }
    }
}

struct Active {
    from: Scene,
    to: Scene,
    mode: TransitionMode,
    start: Instant,
    dur: Duration,
    /// Stingers: when the scenes change under it.
    cut: Duration,
    /// The transition that hadn't finished when this one was taken.
    before: Option<Before>,
}

struct Before {
    was: Box<Active>,
    /// How far along it was, and there it stays: this one starts from that
    /// picture. None: it finishes under this one (a stinger, whose pictures
    /// go over anything).
    at: Option<Duration>,
    /// The compositor has that picture now.
    kept: bool,
}

/// Transitions cut short one after another that are remembered (for what's
/// in the picture: the picture itself is kept whole).
const MOST_BEFORE: usize = 6;

impl Before {
    fn elapsed(&self) -> Duration {
        self.at.unwrap_or_else(|| self.was.start.elapsed())
    }
}

/// What's needed to work out a layout, besides the scenes.
struct Canvas<'a> {
    size: (u32, u32),
    aspects: &'a [f32],
    direction: [f32; 2],
    dip: [f32; 3],
}

impl Active {
    fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    /// How far along it is `elapsed` after its start (0..1).
    fn t(&self, elapsed: Duration) -> f32 {
        (elapsed.as_secs_f32() / self.dur.as_secs_f32().max(1e-3)).min(1.0)
    }

    /// What it draws `elapsed` after its start.
    fn layout(&mut self, elapsed: Duration, c: &Canvas) -> Layout {
        let still = |s: &Scene| compose(None, s, 1.0, c.size, c.aspects);
        let t = self.t(elapsed);
        if t >= 1.0 {
            return Layout::One(still(&self.to));
        }
        let (direction, dip) = (c.direction, c.dip);
        match self.mode {
            TransitionMode::Stinger => {
                let under = match &mut self.before {
                    _ if elapsed >= self.cut => Layout::One(still(&self.to)),
                    Some(b) if b.at.is_some() => Layout::Kept { was: b.keep(c), to: still(&self.from), mode: TransitionMode::Mix, t: 0.0, direction, dip },
                    Some(b) => {
                        let e = b.elapsed();
                        b.was.layout(e, c)
                    }
                    None => Layout::One(still(&self.from)),
                };
                Layout::Stinger { under: Box::new(under), elapsed: elapsed.as_nanos() as Ns }
            }
            mode => match &mut self.before {
                Some(b) => Layout::Kept { was: b.keep(c), to: still(&self.to), mode, t: ease(t), direction, dip },
                // A source in both scenes glides. (With none, the two finished
                // scenes are blended below: fading each camera on its own would
                // let the background through halfway.)
                None if matches!(mode, TransitionMode::Cut | TransitionMode::Mix) && self.from.layers.iter().any(|l| self.to.layer_for(l.source).is_some()) => {
                    Layout::One(compose(Some(&self.from), &self.to, t, c.size, c.aspects))
                }
                None => Layout::Two { from: still(&self.from), to: still(&self.to), mode, t: ease(t), direction, dip },
            },
        }
    }

    /// The scenes in the picture `elapsed` after its start.
    fn scenes(&self, elapsed: Duration) -> SceneMix {
        let t = self.t(elapsed);
        let from = || match &self.before {
            Some(b) => b.was.scenes(b.elapsed()),
            None => SceneMix::of(&self.from),
        };
        match self.mode {
            _ if t >= 1.0 => SceneMix::of(&self.to),
            TransitionMode::Stinger if elapsed < self.cut => from(),
            TransitionMode::Stinger => SceneMix::of(&self.to),
            _ => SceneMix { from: Some(Box::new(from())), to: self.to.clone(), t },
        }
    }

    /// Every scene in it, for renaming and sources that move.
    fn each_scene(&mut self, f: &mut dyn FnMut(&mut Scene)) {
        f(&mut self.from);
        f(&mut self.to);
        if let Some(b) = &mut self.before {
            b.was.each_scene(f);
        }
    }

    /// Forget what's more than `n` transitions back.
    fn trim(&mut self, n: usize) {
        match &mut self.before {
            Some(b) if n > 0 => b.was.trim(n - 1),
            // (Its picture is still to be kept: next time.)
            Some(b) if b.at.is_some() && !b.kept => {}
            _ => self.before = None,
        }
    }
}

impl Before {
    /// The picture it was cut short at, the first time it's asked for.
    fn keep(&mut self, c: &Canvas) -> Option<Box<Layout>> {
        if std::mem::replace(&mut self.kept, true) {
            return None;
        }
        let at = self.elapsed();
        Some(Box::new(self.was.layout(at, c)))
    }
}

/// The scenes in the picture: `to`, and mid-transition what's being left
/// (more than one scene, when that was a transition cut short) and how far
/// along it is (0..1). Wipes, pushes and dips count as a mix; a stinger
/// changes scenes at its cut point.
pub struct SceneMix {
    pub from: Option<Box<SceneMix>>,
    pub to: Scene,
    pub t: f32,
}

impl SceneMix {
    fn of(s: &Scene) -> SceneMix {
        SceneMix { from: None, to: s.clone(), t: 1.0 }
    }

    /// The one that fills more of the picture.
    fn filling(self) -> Scene {
        match self.from {
            Some(f) if self.t < 0.5 => f.filling(),
            _ => self.to,
        }
    }

    /// See `Switcher::graphics_shown`.
    fn graphics_shown(&self) -> f32 {
        let to = if self.to.no_graphics { 0.0 } else { 1.0 };
        match &self.from {
            Some(f) => {
                let from = f.graphics_shown();
                from + (to - from) * ease(self.t)
            }
            None => to,
        }
    }

    fn sources(&self, out: &mut Vec<usize>) {
        out.extend(self.to.sources());
        if let Some(f) = &self.from {
            f.sources(out);
        }
    }
}

struct State {
    current: Scene,
    active: Option<Active>,
    preview: Option<Scene>,
    /// The scene on air before the one now ("back to the last scene").
    previous: Option<Scene>,
    aspects: Vec<f32>,
    direction: Direction,
    dip: [f32; 3],
}

impl State {
    /// About to take `next`: what's on now becomes the last scene (taking
    /// the same scene again doesn't).
    fn remember(&mut self, next: &Scene) {
        if self.current.name != next.name {
            self.previous = Some(self.current.clone());
        }
    }

    /// About to take another scene: the one on its way in counts as on air
    /// now. If it wasn't all there yet, how far it had got.
    fn cut_short(&mut self) -> Option<(Active, Duration)> {
        let a = self.active.take()?;
        self.current = a.to.clone();
        let elapsed = a.elapsed();
        (elapsed < a.dur).then_some((a, elapsed))
    }

    /// `scene` is on its way in already (with a stinger, or without).
    fn coming_in(&self, scene: &Scene, stinger: bool) -> bool {
        self.active.as_ref().is_some_and(|a| a.to == *scene && (a.mode == TransitionMode::Stinger) == stinger && a.elapsed() < a.dur)
    }
}

/// Fade to black: from one level to another over a time.
#[derive(Clone, Copy)]
struct Fade {
    from: f32,
    to: f32,
    start: Instant,
    dur: Duration,
}

impl Fade {
    fn level(&self) -> f32 {
        if self.dur.is_zero() {
            return self.to;
        }
        let t = Instant::now().saturating_duration_since(self.start).as_secs_f32() / self.dur.as_secs_f32().max(1e-3);
        self.from + (self.to - self.from) * ease(t)
    }
}

pub struct Switcher {
    canvas: (u32, u32),
    state: Mutex<State>,
    /// Each source's identity, by number (for the switch log's angles).
    uids: Mutex<Vec<u64>>,
    events: Mutex<Vec<SwitchEvent>>,
    /// The take's journal while recording: each switch goes there too.
    journal: Mutex<Option<std::sync::Arc<super::journal::Journal>>>,
    black: Mutex<Fade>,
}

fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Switcher {
    pub fn new(canvas: (u32, u32), aspects: Vec<f32>, initial: Scene) -> Self {
        Switcher {
            canvas,
            state: Mutex::new(State { current: initial, active: None, preview: None, previous: None, aspects, direction: Direction::Right, dip: [0.0; 3] }),
            uids: Mutex::new(Vec::new()),
            events: Mutex::new(Vec::new()),
            journal: Mutex::new(None),
            black: Mutex::new(Fade { from: 0.0, to: 0.0, start: Instant::now(), dur: Duration::ZERO }),
        }
    }

    /// Log switches to this take journal too (None: the take ended).
    pub fn set_journal(&self, j: Option<std::sync::Arc<super::journal::Journal>>) {
        *self.journal.lock_ok() = j;
    }

    fn log(&self, e: SwitchEvent) {
        if let Some(j) = self.journal.lock_ok().as_ref() {
            j.add(&super::journal::Entry::Switch(e.clone()));
        }
        self.events.lock_ok().push(e);
    }

    /// Fade the program to black (or back up) over `ms`.
    pub fn fade_to_black(&self, on: bool, ms: u32) {
        let mut f = self.black.lock_ok();
        let from = f.level();
        *f = Fade { from, to: if on { 1.0 } else { 0.0 }, start: Instant::now(), dur: Duration::from_millis(ms as u64) };
    }

    /// How black the program is now (0..1).
    pub fn black_level(&self) -> f32 {
        self.black.lock_ok().level()
    }

    /// Faded (or fading) to black.
    pub fn is_black(&self) -> bool {
        self.black.lock_ok().to > 0.5
    }

    /// Direction for wipes/pushes and the colour for dips.
    pub fn set_style(&self, direction: Direction, dip_color: &str) {
        let c = parse_color(dip_color).unwrap_or(0xff000000);
        let mut st = self.state.lock_ok();
        st.direction = direction;
        st.dip = [((c >> 16) & 255) as f32 / 255.0, ((c >> 8) & 255) as f32 / 255.0, (c & 255) as f32 / 255.0];
    }

    /// Source shapes changed (cropping).
    pub fn set_aspects(&self, aspects: Vec<f32>) {
        self.state.lock_ok().aspects = aspects;
    }

    /// Each source's identity, by number.
    pub fn set_uids(&self, uids: Vec<u64>) {
        *self.uids.lock_ok() = uids;
    }

    /// How many sources there are.
    pub fn source_count(&self) -> usize {
        self.state.lock_ok().aspects.len()
    }

    /// The identity of the source a scene shows full frame, if it does.
    fn angle_of(&self, scene: &Scene) -> Option<usize> {
        let i = scene.full_frame_source()?;
        Some(self.uids.lock_ok().get(i).map(|u| *u as usize).unwrap_or(i))
    }

    /// The identity of the source on air full frame now, if one is.
    pub fn angle_now(&self) -> Option<usize> {
        self.angle_of(&self.live())
    }

    /// Sources were added, removed or moved: `from[new] = Some(old)` for
    /// those kept. What's live, mid-transition, in preview and last on air
    /// follows them; frames of sources that went are dropped.
    pub fn remap_sources(&self, from: &[Option<usize>], aspects: Vec<f32>, uids: Vec<u64>) {
        let new_of = |old: usize| from.iter().position(|f| *f == Some(old));
        let mut st = self.state.lock_ok();
        st.current.remap_sources(&new_of);
        if let Some(a) = &mut st.active {
            a.each_scene(&mut |s| s.remap_sources(&new_of));
        }
        if let Some(p) = &mut st.preview {
            p.remap_sources(&new_of);
        }
        // (Back to the last scene puts it on air as it was when it isn't in the bank.)
        if let Some(p) = &mut st.previous {
            p.remap_sources(&new_of);
        }
        st.aspects = aspects;
        drop(st);
        *self.uids.lock_ok() = uids;
    }

    /// Whether `scene` is already coming in under a stinger (taking it with
    /// another changes nothing).
    pub fn stinger_bringing(&self, scene: &Scene) -> bool {
        self.state.lock_ok().coming_in(scene, true)
    }

    /// Go live with `scene`. If the last transition hasn't finished, this one
    /// starts from the picture on screen now; a scene that's already coming
    /// in just carries on.
    pub fn take(&self, scene: Scene, mode: TransitionMode, duration_ms: u32) {
        // A stinger needs its video (`take_stinger`).
        let mode = if mode == TransitionMode::Stinger { TransitionMode::Mix } else { mode };
        let mut st = self.state.lock_ok();
        let cut = mode == TransitionMode::Cut || duration_ms == 0;
        if !cut && st.coming_in(&scene, false) {
            return;
        }
        let before = st.cut_short();
        st.remember(&scene);
        let angle = self.angle_of(&scene);
        self.log(SwitchEvent { at: clock::now(), scene: scene.name.clone(), mode, duration_ms, angle });
        if cut || (before.is_none() && scene == st.current) {
            st.current = scene;
        } else {
            let from = st.current.clone();
            let before = before.map(|(was, at)| Before { was: Box::new(was), at: Some(at), kept: false });
            let mut a = Active { from, to: scene, mode, start: Instant::now(), dur: Duration::from_millis(duration_ms as u64), cut: Duration::ZERO, before };
            a.trim(MOST_BEFORE);
            st.active = Some(a);
        }
    }

    /// The transition under way is `by` further along (so tests needn't wait).
    #[cfg(test)]
    pub fn skip(&self, by: Duration) {
        if let Some(a) = self.state.lock_ok().active.as_mut() {
            a.start -= by;
        }
    }

    /// Go live with `scene` under a stinger `duration` long that starts
    /// `delay` from now, changing scenes `cut` into it.
    pub fn take_stinger(&self, scene: Scene, duration: Ns, cut: Ns, delay: Ns) {
        let mut st = self.state.lock_ok();
        if st.coming_in(&scene, true) {
            return;
        }
        let before = st.cut_short();
        st.remember(&scene);
        let duration_ms = (duration / 1_000_000).max(1) as u32;
        let angle = self.angle_of(&scene);
        self.log(SwitchEvent { at: clock::now() + delay + cut, scene: scene.name.clone(), mode: TransitionMode::Stinger, duration_ms, angle });
        let from = st.current.clone();
        let ns = |n: Ns| Duration::from_nanos(n.max(0) as u64);
        // (A mix under way finishes under it. Two stingers can't play at once.)
        let before = before.map(|(was, at)| Before { at: (was.mode == TransitionMode::Stinger).then_some(at), was: Box::new(was), kept: false });
        let mut a = Active { from, to: scene, mode: TransitionMode::Stinger, start: Instant::now() + ns(delay), dur: ns(duration.max(1)), cut: ns(cut), before };
        a.trim(MOST_BEFORE);
        st.active = Some(a);
    }

    /// Change the live layout immediately (dragging frames around).
    pub fn set_live(&self, scene: Scene) {
        let mut st = self.state.lock_ok();
        st.active = None;
        st.current = scene;
    }

    /// Scenes were renamed in the bank (`new_name(old)`): what's live, mid
    /// transition, in preview and the last scene take the new names. Only
    /// the names change, never the picture.
    pub fn rename_scenes(&self, new_name: &dyn Fn(&str) -> Option<String>) {
        self.each_scene(&mut |s| {
            if let Some(n) = new_name(&s.name) {
                s.name = n;
            }
        });
    }

    /// Inputs were renamed (old name, new name): the scenes here go on
    /// turning the same ones on and off. (Or the next Take would miss that
    /// mic, and a change in Edit layout save its old name again.)
    pub fn rename_inputs(&self, renamed: &[(String, String)]) {
        self.each_scene(&mut |s| {
            for n in s.audio_on.iter_mut().chain(&mut s.audio_off) {
                if let Some((_, new)) = renamed.iter().find(|(old, _)| old.trim().eq_ignore_ascii_case(n.trim())) {
                    *n = new.clone();
                }
            }
        });
    }

    /// The scenes kept here run what the bank's scene of the same name runs,
    /// and turn on and off the same inputs: a cue whose player was renamed,
    /// or that was changed, is the new one at the next Take, and a change in
    /// Edit layout doesn't save the old one again. The picture stays.
    pub fn follow_bank(&self, bank: &[Scene]) {
        self.each_scene(&mut |s| {
            if let Some(b) = bank.iter().find(|b| b.name == s.name) {
                (s.cues, s.audio_on, s.audio_off) = (b.cues.clone(), b.audio_on.clone(), b.audio_off.clone());
            }
        });
    }

    /// Every scene kept here: what's live, mid transition, in preview and
    /// the last scene.
    fn each_scene(&self, f: &mut dyn FnMut(&mut Scene)) {
        let mut st = self.state.lock_ok();
        let st = &mut *st;
        for s in [Some(&mut st.current), st.preview.as_mut(), st.previous.as_mut()].into_iter().flatten() {
            f(s);
        }
        if let Some(a) = &mut st.active {
            a.each_scene(f);
        }
    }

    /// Put a scene in preview (None clears it).
    pub fn set_preview(&self, scene: Option<Scene>) {
        self.state.lock_ok().preview = scene;
    }

    /// The scene on air before this one, if there's been a switch.
    pub fn previous(&self) -> Option<Scene> {
        self.state.lock_ok().previous.clone()
    }

    pub fn preview(&self) -> Option<Scene> {
        self.state.lock_ok().preview.clone()
    }

    /// Layout of the preview scene, if there is one.
    pub fn preview_states(&self) -> Option<Vec<PadState>> {
        let st = self.state.lock_ok();
        st.preview.as_ref().map(|p| compose(None, p, 1.0, self.canvas, &st.aspects))
    }

    /// What to draw now. (Only the compositor asks: a picture to keep is in
    /// it once.)
    pub fn layout(&self) -> Layout {
        let mut st = self.state.lock_ok();
        let State { current, active, aspects, direction, dip, .. } = &mut *st;
        if let Some(a) = active {
            let elapsed = a.elapsed();
            if elapsed < a.dur {
                return a.layout(elapsed, &Canvas { size: self.canvas, aspects, direction: direction.vector(), dip: *dip });
            }
            *current = active.take().unwrap().to;
        }
        Layout::One(compose(None, current, 1.0, self.canvas, aspects))
    }

    /// The scenes in the picture now, for the vertical version.
    pub fn scenes_now(&self) -> SceneMix {
        let st = self.state.lock_ok();
        match &st.active {
            Some(a) => a.scenes(a.elapsed()),
            None => SceneMix::of(&st.current),
        }
    }

    /// The scene that fills the picture now: mid-transition, the one being
    /// left until halfway, then the one coming in (a stinger's at its cut
    /// point). Name titles that follow the program change name there.
    pub fn filling_now(&self) -> Scene {
        self.scenes_now().filling()
    }

    /// How much of the graphics show now (1 all of them, 0 none): a scene
    /// set to show no graphics takes them away as it comes in, and they
    /// come back as it's left, in step with the transition (at once on a
    /// cut, at a stinger's cut point).
    pub fn graphics_shown(&self) -> f32 {
        self.scenes_now().graphics_shown()
    }

    /// The scene that is live (or about to be, mid-transition).
    pub fn live(&self) -> Scene {
        let st = self.state.lock_ok();
        st.active.as_ref().map(|a| a.to.clone()).unwrap_or_else(|| st.current.clone())
    }

    /// The identities of the sources the audience can see now (a guest's ON
    /// AIR light): the live scene's, from the moment it's taken, and those
    /// of the scene being left until it has gone. None while faded to black.
    pub fn on_air_now(&self) -> Vec<u64> {
        if self.black_level() >= 0.999 {
            return Vec::new();
        }
        let mut v = self.live().sources();
        self.scenes_now().sources(&mut v);
        v.sort_unstable();
        v.dedup();
        let uids = self.uids.lock_ok();
        v.iter().filter_map(|i| uids.get(*i).copied()).collect()
    }

    pub fn in_transition(&self) -> bool {
        let st = self.state.lock_ok();
        st.active.as_ref().is_some_and(|a| Instant::now().saturating_duration_since(a.start) < a.dur)
    }

    /// Switches made between two host times.
    pub fn events_between(&self, from: Ns, to: Ns) -> Vec<SwitchEvent> {
        let mut events = self.events.lock_ok();
        let out = events.iter().filter(|e| e.at >= from && e.at <= to).cloned().collect();
        events.retain(|e| e.at >= from);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::presets;

    /// A scene that shows no graphics takes them away as it comes in and
    /// gives them back as it's left, in step with the change.
    #[test]
    fn graphics_follow_a_scene_that_hides_them() {
        let (plain, hidden) = (Scene { name: "Cam".into(), ..Default::default() }, Scene { name: "Film".into(), no_graphics: true, ..Default::default() });
        let shown = |from: Option<&Scene>, to: &Scene, t: f32| SceneMix { from: from.map(|f| Box::new(SceneMix::of(f))), to: to.clone(), t }.graphics_shown();
        assert_eq!(shown(None, &plain, 1.0), 1.0);
        assert_eq!(shown(None, &hidden, 1.0), 0.0, "at once on a cut");
        // Through a mix: all there, half, gone.
        assert_eq!(shown(Some(&plain), &hidden, 0.0), 1.0);
        assert!((shown(Some(&plain), &hidden, 0.5) - 0.5).abs() < 1e-6);
        assert!(shown(Some(&plain), &hidden, 0.9) < 0.05);
        // ...and back when it's left.
        assert!(shown(Some(&hidden), &plain, 0.9) > 0.95);
        // Between two that hide them, or two that don't, nothing moves.
        assert_eq!(shown(Some(&hidden), &hidden, 0.5), 0.0);
        assert_eq!(shown(Some(&plain), &plain, 0.5), 1.0);
    }

    /// An input renamed: the scenes on air, on their way, in preview and last
    /// on air turn it on by its new name, two that swap names included.
    #[test]
    fn a_renamed_input_is_followed_on_air_and_in_preview() {
        let scene = |name: &str| Scene { name: name.into(), audio_on: vec![" mic 5".into()], audio_off: vec!["Host".into(), "Room".into()], ..Default::default() };
        let s = Switcher::new((1920, 1080), vec![1.78; 2], scene("First"));
        s.take(scene("Second"), TransitionMode::Cut, 0);
        s.take(scene("Third"), TransitionMode::Mix, 60_000);
        s.set_preview(Some(scene("Next")));
        s.rename_inputs(&[("Mic 5".into(), "Host".into()), ("Host".into(), "Mic 5".into())]);
        let mut st = s.state.lock_ok();
        let mut all = vec![st.current.clone(), st.preview.clone().unwrap(), st.previous.clone().unwrap()];
        st.active.as_mut().unwrap().each_scene(&mut |s| all.push(s.clone()));
        assert!(all.len() >= 5 && all.iter().any(|s| s.name == "Third"));
        for s in all {
            assert_eq!((s.audio_on, s.audio_off), (vec!["Host".to_string()], vec!["Mic 5".to_string(), "Room".into()]), "{}", s.name);
        }
    }

    /// A media player renamed (Clips to Films): the scene already waiting in
    /// preview starts it at the next Take, by its new name. So with the ones
    /// on air, on their way and last on air.
    #[test]
    fn a_scene_in_preview_runs_its_cues_as_the_bank_has_them_now() {
        let scene = |name: &str| Scene { name: name.into(), cues: vec!["media:Clips:restart".into()], layers: presets(&["A".to_string()])[0].layers.clone(), ..Default::default() };
        let s = Switcher::new((1920, 1080), vec![1.78; 2], scene("First"));
        s.take(scene("Second"), TransitionMode::Cut, 0);
        s.take(scene("Third"), TransitionMode::Mix, 60_000);
        s.set_preview(Some(scene("Break")));
        let bank: Vec<Scene> = ["First", "Second", "Break"].iter().map(|n| Scene { cues: vec!["media:Films:restart".into()], audio_on: vec!["Films".into()], layers: Vec::new(), ..scene(n) }).collect();
        s.follow_bank(&bank);
        let mut st = s.state.lock_ok();
        let mut all = vec![st.current.clone(), st.preview.clone().unwrap(), st.previous.clone().unwrap()];
        st.active.as_mut().unwrap().each_scene(&mut |s| all.push(s.clone()));
        for name in ["First", "Second", "Third", "Break"] {
            assert!(name == "First" || all.iter().any(|s| s.name == name), "{name}");
        }
        for s in all {
            // (One the bank doesn't have stays as it is.)
            let films = if s.name == "Third" { "media:Clips:restart" } else { "media:Films:restart" };
            assert_eq!((s.cues, s.layers.len()), (vec![films.to_string()], 1), "{}", s.name);
        }
    }

    #[test]
    fn remembers_the_last_scene() {
        let scenes = presets(&["A".to_string(), "B".to_string()]);
        let (a, b) = (scenes[0].clone(), scenes[1].clone());
        let sw = Switcher::new((1280, 720), vec![16.0 / 9.0; 2], a.clone());
        assert!(sw.previous().is_none());
        sw.take(b.clone(), TransitionMode::Mix, 500);
        assert_eq!(sw.previous().map(|s| s.name), Some(a.name.clone()));
        // Taking it again (or mid-transition) keeps the one before.
        sw.take(b.clone(), TransitionMode::Cut, 0);
        assert_eq!(sw.previous().map(|s| s.name), Some(a.name.clone()));
        // Back and forth.
        sw.take(a.clone(), TransitionMode::Cut, 0);
        assert_eq!(sw.previous().map(|s| s.name), Some(b.name.clone()));
        sw.take_stinger(b.clone(), 1_000_000_000, 500_000_000, 0);
        assert_eq!(sw.previous().map(|s| s.name), Some(a.name));
    }

    #[test]
    fn on_air_from_the_take_until_it_has_gone() {
        let scenes = presets(&["A".to_string(), "B".to_string()]);
        let (a, b) = (scenes[0].clone(), scenes[1].clone());
        let sw = Switcher::new((1280, 720), vec![16.0 / 9.0; 2], a.clone());
        sw.set_uids(vec![70, 80]);
        let on = || {
            let mut v = sw.on_air_now();
            v.sort_unstable();
            v
        };
        assert_eq!(on(), vec![70]);
        // In preview isn't on air.
        sw.set_preview(Some(b.clone()));
        assert_eq!(on(), vec![70]);
        sw.take(b.clone(), TransitionMode::Mix, 1000);
        assert_eq!(on(), vec![70, 80], "the one coming in at once, the one leaving while it's still seen");
        std::thread::sleep(Duration::from_millis(1100));
        assert_eq!(on(), vec![80]);
        sw.fade_to_black(true, 0);
        assert!(on().is_empty(), "nobody's seen while the program is black");
        sw.fade_to_black(false, 0);
        assert_eq!(on(), vec![80]);
    }

    #[test]
    fn stinger_changes_scenes_at_its_cut_point() {
        let scenes = presets(&["A".to_string(), "B".to_string()]);
        let (a, b) = (scenes[0].clone(), scenes[1].clone());
        let sw = Switcher::new((1280, 720), vec![16.0 / 9.0; 2], a.clone());
        let who = |s: &[PadState]| {
            if s[0].alpha > 0.5 && s[1].alpha < 0.5 {
                "A"
            } else if s[1].alpha > 0.5 && s[0].alpha < 0.5 {
                "B"
            } else {
                "?"
            }
        };
        let shows = |l: &Layout| match l {
            Layout::One(s) => who(s),
            Layout::Stinger { under, .. } => match &**under {
                Layout::One(s) => who(s),
                _ => "two",
            },
            _ => "two",
        };
        // Generous times: busy test machines oversleep.
        sw.take_stinger(b.clone(), 3_000_000_000, 1_000_000_000, 0);
        let l = sw.layout();
        assert!(matches!(l, Layout::Stinger { elapsed, .. } if elapsed < 1_000_000_000));
        assert_eq!(shows(&l), "A", "before the cut point");
        assert_eq!(sw.live().name, "B");
        assert!(sw.in_transition());
        std::thread::sleep(Duration::from_millis(1300));
        let l = sw.layout();
        assert!(matches!(l, Layout::Stinger { elapsed, .. } if elapsed >= 1_000_000_000));
        assert_eq!(shows(&l), "B", "after the cut point");
        std::thread::sleep(Duration::from_millis(1800));
        let l = sw.layout();
        assert!(matches!(l, Layout::One(_)), "over");
        assert_eq!(shows(&l), "B");
        // The switch is logged at the cut point.
        let ev = sw.events_between(0, i64::MAX);
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].mode, TransitionMode::Stinger);
        // A plain take asking for a stinger mixes instead.
        sw.take(a, TransitionMode::Stinger, 60_000);
        assert!(matches!(sw.layout(), Layout::Two { mode: TransitionMode::Mix, .. }));
    }

    /// A Mix blends two whole scenes, unless a source is in both: then its
    /// frame glides, in one arrangement.
    #[test]
    fn a_mix_blends_the_scenes_unless_a_source_is_in_both() {
        let scenes = presets(&["A".to_string(), "B".to_string()]);
        let pip = scenes.iter().find(|s| s.name == "Picture in picture").unwrap();
        let sw = Switcher::new((1280, 720), vec![16.0 / 9.0; 2], scenes[0].clone());
        sw.take(scenes[1].clone(), TransitionMode::Mix, 60_000);
        match sw.layout() {
            Layout::Two { from, to, mode: TransitionMode::Mix, .. } => {
                assert!(from[0].alpha == 1.0 && from[1].alpha == 0.0 && to[0].alpha == 0.0 && to[1].alpha == 1.0, "each whole and solid");
            }
            _ => panic!("two scenes"),
        }
        sw.take(scenes[1].clone(), TransitionMode::Cut, 0);
        sw.take(pip.clone(), TransitionMode::Mix, 60_000);
        assert!(matches!(sw.layout(), Layout::One(_)), "B glides to its corner");
        // From nothing at all, the scene fades in.
        let sw = Switcher::new((1280, 720), vec![16.0 / 9.0; 2], Scene::default());
        sw.take(scenes[1].clone(), TransitionMode::Mix, 60_000);
        assert!(matches!(sw.layout(), Layout::Two { .. }));
    }

    /// A scene taken before the last transition has finished starts from the
    /// picture on screen; everything that follows the picture knows what's
    /// in it; and one that's already coming in carries on.
    #[test]
    fn a_take_before_the_last_has_finished() {
        let names: Vec<String> = ["A", "B", "C"].iter().map(|s| s.to_string()).collect();
        let p = presets(&names);
        let sw = Switcher::new((1280, 720), vec![16.0 / 9.0; 3], p[0].clone());
        sw.set_uids(vec![10, 20, 30]);
        sw.take(p[1].clone(), TransitionMode::Mix, 600_000);
        assert!(matches!(sw.layout(), Layout::Two { .. }));
        // The same scene again: nothing starts over, and it's logged once.
        sw.take(p[1].clone(), TransitionMode::Mix, 600_000);
        assert!(matches!(sw.layout(), Layout::Two { .. }));
        assert_eq!(sw.events_between(0, i64::MAX).len(), 1);
        // Another: from the picture between the two.
        sw.take(p[2].clone(), TransitionMode::Wipe, 600_000);
        match sw.layout() {
            Layout::Kept { was: Some(was), to, mode: TransitionMode::Wipe, t, .. } => {
                assert!(matches!(*was, Layout::Two { mode: TransitionMode::Mix, .. }));
                assert!(t < 0.01 && to[2].alpha == 1.0);
            }
            _ => panic!("from the kept picture"),
        }
        assert!(matches!(sw.layout(), Layout::Kept { was: None, .. }), "kept only once");
        assert_eq!(sw.live().name, "C");
        assert_eq!(sw.previous().unwrap().name, "B", "Back goes to the one that was coming in");
        assert_eq!(sw.filling_now().name, "A", "A still fills most of it");
        let on_air = |sw: &Switcher| {
            let mut uids = sw.on_air_now();
            uids.sort();
            uids
        };
        assert_eq!(on_air(&sw), vec![10, 20, 30], "all three are in the picture");
        // Sources move meanwhile: they're followed all the way down.
        sw.remap_sources(&[Some(2), Some(0), Some(1)], vec![16.0 / 9.0; 3], vec![30, 10, 20]);
        assert_eq!(on_air(&sw), vec![10, 20, 30]);
        assert_eq!(sw.filling_now().layers[0].source, 1);
        // A cut is a cut.
        sw.take(p[2].clone(), TransitionMode::Cut, 0);
        assert!(matches!(sw.layout(), Layout::One(_)) && !sw.in_transition());
        // Again and again: what's remembered of them stays small.
        for k in 0..40 {
            sw.take(p[k % 3].clone(), TransitionMode::Mix, 600_000);
            if k % 2 == 0 {
                sw.layout();
            }
        }
        let mut deep = 0;
        let mut m = Some(Box::new(sw.scenes_now()));
        while let Some(s) = m {
            deep += 1;
            m = s.from;
        }
        assert!(deep <= MOST_BEFORE + 3, "{deep}");
        assert!(sw.layout().to_keep().is_some());
    }

    /// Graphics taken away by a scene come and go evenly when the transition
    /// is cut short, too.
    #[test]
    fn graphics_fade_on_from_where_they_were() {
        let film = Scene { name: "Film".into(), no_graphics: true, ..Default::default() };
        let cam = Scene { name: "Cam".into(), ..Default::default() };
        let half = SceneMix { from: Some(Box::new(SceneMix::of(&cam))), to: film.clone(), t: 0.5 };
        let was = half.graphics_shown();
        assert!((was - 0.5).abs() < 1e-6);
        let next = |t: f32| SceneMix { from: Some(Box::new(SceneMix { from: Some(Box::new(SceneMix::of(&cam))), to: film.clone(), t: 0.5 })), to: cam.clone(), t }.graphics_shown();
        assert!((next(0.0) - was).abs() < 1e-6 && next(0.5) > was && next(1.0) == 1.0);
    }

    #[test]
    fn follows_sources_that_move_or_go() {
        let names: Vec<String> = ["A", "B", "C"].iter().map(|s| s.to_string()).collect();
        let scenes = presets(&names);
        // Live: C full frame. Preview: B.
        let sw = Switcher::new((1280, 720), vec![16.0 / 9.0; 3], scenes[2].clone());
        sw.set_uids(vec![10, 20, 30]);
        sw.set_preview(Some(scenes[1].clone()));
        assert_eq!(sw.angle_now(), Some(30));
        // A is removed, a new D is added at the end: C is now number 1.
        sw.remap_sources(&[Some(1), Some(2), None], vec![16.0 / 9.0; 3], vec![20, 30, 40]);
        assert_eq!(sw.live().layers.iter().map(|l| l.source).collect::<Vec<_>>(), vec![1]);
        assert_eq!(sw.preview().unwrap().layers[0].source, 0, "B moved up too");
        assert_eq!(sw.angle_now(), Some(30), "the same camera");
        match sw.layout() {
            Layout::One(s) => assert!(s[1].alpha > 0.5 && s[0].alpha < 0.5 && s[2].alpha < 0.5),
            _ => panic!(),
        }
        // The camera on air goes: nothing of it is left.
        sw.remap_sources(&[Some(0), Some(2)], vec![16.0 / 9.0; 2], vec![20, 40]);
        assert!(sw.live().layers.is_empty());
        assert_eq!(sw.source_count(), 2);
    }

    #[test]
    fn the_scene_filling_the_picture_changes_halfway() {
        let scenes = presets(&["A".to_string(), "B".to_string()]);
        let (a, b) = (scenes[0].clone(), scenes[1].clone());
        let filling = |from: Option<Scene>, to: Scene, t: f32| SceneMix { from: from.map(|f| Box::new(SceneMix::of(&f))), to, t }.filling();
        assert_eq!(filling(Some(a.clone()), b.clone(), 0.1).name, a.name);
        assert_eq!(filling(Some(a.clone()), b.clone(), 0.49).name, a.name);
        assert_eq!(filling(Some(a.clone()), b.clone(), 0.5).name, b.name);
        assert_eq!(filling(None, b.clone(), 1.0).name, b.name);
        // A long mix just started: still A. A cut: B at once.
        let sw = Switcher::new((1280, 720), vec![16.0 / 9.0; 2], a.clone());
        sw.take(b.clone(), TransitionMode::Mix, 60_000);
        assert_eq!(sw.filling_now().name, a.name);
        assert_eq!(sw.live().name, b.name, "though B is the scene going on air");
        sw.take(a.clone(), TransitionMode::Cut, 0);
        sw.take(b.clone(), TransitionMode::Cut, 0);
        assert_eq!(sw.filling_now().name, b.name);
    }

    #[test]
    fn the_last_scene_follows_sources_too() {
        let names: Vec<String> = ["A", "B", "C"].iter().map(|s| s.to_string()).collect();
        let scenes = presets(&names);
        // C on air, then A: C is the last scene.
        let sw = Switcher::new((1280, 720), vec![16.0 / 9.0; 3], scenes[2].clone());
        sw.take(scenes[0].clone(), TransitionMode::Cut, 0);
        // A new source goes first: C is now the fourth.
        sw.remap_sources(&[None, Some(0), Some(1), Some(2)], vec![16.0 / 9.0; 4], vec![5, 10, 20, 30]);
        assert_eq!(sw.previous().unwrap().layers.iter().map(|l| l.source).collect::<Vec<_>>(), vec![3], "still C, not B");
        // C goes: nothing of it is left to go back to.
        sw.remap_sources(&[Some(0), Some(1), Some(2)], vec![16.0 / 9.0; 3], vec![5, 10, 20]);
        assert!(sw.previous().unwrap().layers.is_empty());
    }

    #[test]
    fn renaming_keeps_the_picture() {
        let scenes = presets(&["A".to_string(), "B".to_string()]);
        let (a, b) = (scenes[0].clone(), scenes[1].clone());
        let sw = Switcher::new((1280, 720), vec![16.0 / 9.0; 2], a.clone());
        sw.take(b.clone(), TransitionMode::Cut, 0);
        sw.set_preview(Some(b.clone()));
        let layers = sw.live().layers;
        // A and B swap names in one go.
        sw.rename_scenes(&|n| match n {
            "A" => Some("B".into()),
            "B" => Some("A".into()),
            _ => None,
        });
        assert_eq!(sw.live().name, "A");
        assert_eq!(sw.live().layers, layers);
        assert_eq!(sw.preview().unwrap().name, "A");
        assert_eq!(sw.previous().unwrap().name, "B");
        assert!(!sw.in_transition());
    }

    #[test]
    fn fades_to_black_and_back() {
        let scenes = presets(&["A".to_string()]);
        let sw = Switcher::new((1280, 720), vec![16.0 / 9.0], scenes[0].clone());
        assert_eq!(sw.black_level(), 0.0);
        assert!(!sw.is_black());
        sw.fade_to_black(true, 200);
        assert!(sw.is_black());
        let mid = sw.black_level();
        assert!(mid < 0.5, "starts from the program: {mid}");
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(sw.black_level(), 1.0);
        sw.fade_to_black(false, 0);
        assert_eq!(sw.black_level(), 0.0);
    }
}
