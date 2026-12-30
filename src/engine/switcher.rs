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
    /// A stinger playing over a scene: `elapsed` since it started.
    Stinger { states: Vec<PadState>, elapsed: Ns },
}

struct Active {
    from: Scene,
    to: Scene,
    mode: TransitionMode,
    start: Instant,
    dur: Duration,
    /// Stingers: when the scenes change under it.
    cut: Duration,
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

/// Of the scenes in a transition `t` of the way along (`from` None: none
/// under way), the one that fills more of the picture.
fn filling(from: Option<Scene>, to: Scene, t: f32) -> Scene {
    match from {
        Some(f) if t < 0.5 => f,
        _ => to,
    }
}

/// See `Switcher::graphics_shown`.
fn graphics_shown(from: Option<&Scene>, to: &Scene, t: f32) -> f32 {
    let shown = |s: &Scene| if s.no_graphics { 0.0 } else { 1.0 };
    match from {
        Some(f) => shown(f) + (shown(to) - shown(f)) * ease(t),
        None => shown(to),
    }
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
            a.from.remap_sources(&new_of);
            a.to.remap_sources(&new_of);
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

    /// Go live with `scene`.
    pub fn take(&self, scene: Scene, mode: TransitionMode, duration_ms: u32) {
        // A stinger needs its video (`take_stinger`).
        let mode = if mode == TransitionMode::Stinger { TransitionMode::Mix } else { mode };
        let mut st = self.state.lock_ok();
        if let Some(a) = st.active.take() {
            st.current = a.to;
        }
        st.remember(&scene);
        let angle = self.angle_of(&scene);
        self.log(SwitchEvent { at: clock::now(), scene: scene.name.clone(), mode, duration_ms, angle });
        if mode == TransitionMode::Cut || duration_ms == 0 || scene == st.current {
            st.current = scene;
        } else {
            let from = st.current.clone();
            st.active = Some(Active { from, to: scene, mode, start: Instant::now(), dur: Duration::from_millis(duration_ms as u64), cut: Duration::ZERO });
        }
    }

    /// Go live with `scene` under a stinger `duration` long that starts
    /// `delay` from now, changing scenes `cut` into it.
    pub fn take_stinger(&self, scene: Scene, duration: Ns, cut: Ns, delay: Ns) {
        let mut st = self.state.lock_ok();
        if let Some(a) = st.active.take() {
            st.current = a.to;
        }
        st.remember(&scene);
        let duration_ms = (duration / 1_000_000).max(1) as u32;
        let angle = self.angle_of(&scene);
        self.log(SwitchEvent { at: clock::now() + delay + cut, scene: scene.name.clone(), mode: TransitionMode::Stinger, duration_ms, angle });
        let from = st.current.clone();
        let ns = |n: Ns| Duration::from_nanos(n.max(0) as u64);
        st.active = Some(Active { from, to: scene, mode: TransitionMode::Stinger, start: Instant::now() + ns(delay), dur: ns(duration.max(1)), cut: ns(cut) });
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
        let mut st = self.state.lock_ok();
        let st = &mut *st;
        let a = st.active.as_mut().map(|a| [&mut a.from, &mut a.to]);
        for s in [Some(&mut st.current), st.preview.as_mut(), st.previous.as_mut()].into_iter().flatten().chain(a.into_iter().flatten()) {
            if let Some(n) = new_name(&s.name) {
                s.name = n;
            }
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

    /// What to draw now.
    pub fn layout(&self) -> Layout {
        let mut st = self.state.lock_ok();
        let Some(a) = &st.active else {
            return Layout::One(compose(None, &st.current, 1.0, self.canvas, &st.aspects));
        };
        let elapsed = Instant::now().saturating_duration_since(a.start);
        let t = (elapsed.as_secs_f32() / a.dur.as_secs_f32().max(1e-3)).min(1.0);
        let out = match a.mode {
            TransitionMode::Stinger => {
                let scene = if elapsed < a.cut { &a.from } else { &a.to };
                Layout::Stinger { states: compose(None, scene, 1.0, self.canvas, &st.aspects), elapsed: elapsed.as_nanos() as Ns }
            }
            // A source in both scenes glides. (With none, the two finished
            // scenes are blended below: fading each camera on its own would
            // let the background through halfway.)
            TransitionMode::Cut | TransitionMode::Mix if a.from.layers.iter().any(|l| a.to.layer_for(l.source).is_some()) => Layout::One(compose(Some(&a.from), &a.to, t, self.canvas, &st.aspects)),
            mode => Layout::Two {
                from: compose(None, &a.from, 1.0, self.canvas, &st.aspects),
                to: compose(None, &a.to, 1.0, self.canvas, &st.aspects),
                mode,
                t: ease(t),
                direction: st.direction.vector(),
                dip: st.dip,
            },
        };
        if t >= 1.0 {
            let a = st.active.take().unwrap();
            st.current = a.to;
            return Layout::One(compose(None, &st.current, 1.0, self.canvas, &st.aspects));
        }
        out
    }

    /// What's on now, for the vertical version: the scene being left (mid
    /// transition), the scene, and how far (0..1). Wipes, pushes and dips
    /// become a mix there; a stinger changes scenes at its cut point.
    pub fn scenes_now(&self) -> (Option<Scene>, Scene, f32) {
        let st = self.state.lock_ok();
        let Some(a) = &st.active else { return (None, st.current.clone(), 1.0) };
        let elapsed = Instant::now().saturating_duration_since(a.start);
        let t = (elapsed.as_secs_f32() / a.dur.as_secs_f32().max(1e-3)).min(1.0);
        match a.mode {
            TransitionMode::Stinger => (None, if elapsed < a.cut { a.from.clone() } else { a.to.clone() }, 1.0),
            _ if t >= 1.0 => (None, a.to.clone(), 1.0),
            _ => (Some(a.from.clone()), a.to.clone(), t),
        }
    }

    /// The scene that fills the picture now: mid-transition, the one being
    /// left until halfway, then the one coming in (a stinger's at its cut
    /// point). Name titles that follow the program change name there.
    pub fn filling_now(&self) -> Scene {
        let (from, to, t) = self.scenes_now();
        filling(from, to, t)
    }

    /// How much of the graphics show now (1 all of them, 0 none): a scene
    /// set to show no graphics takes them away as it comes in, and they
    /// come back as it's left, in step with the transition (at once on a
    /// cut, at a stinger's cut point).
    pub fn graphics_shown(&self) -> f32 {
        let (from, to, t) = self.scenes_now();
        graphics_shown(from.as_ref(), &to, t)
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
        {
            let st = self.state.lock_ok();
            if let Some(a) = &st.active {
                let gone = if a.mode == TransitionMode::Stinger { a.cut } else { a.dur };
                if Instant::now().saturating_duration_since(a.start) < gone {
                    v.extend(a.from.sources());
                }
            }
        }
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
        assert_eq!(graphics_shown(None, &plain, 1.0), 1.0);
        assert_eq!(graphics_shown(None, &hidden, 1.0), 0.0, "at once on a cut");
        // Through a mix: all there, half, gone.
        assert_eq!(graphics_shown(Some(&plain), &hidden, 0.0), 1.0);
        assert!((graphics_shown(Some(&plain), &hidden, 0.5) - 0.5).abs() < 1e-6);
        assert!(graphics_shown(Some(&plain), &hidden, 0.9) < 0.05);
        // ...and back when it's left.
        assert!(graphics_shown(Some(&hidden), &plain, 0.9) > 0.95);
        // Between two that hide them, or two that don't, nothing moves.
        assert_eq!(graphics_shown(Some(&hidden), &hidden, 0.5), 0.0);
        assert_eq!(graphics_shown(Some(&plain), &plain, 0.5), 1.0);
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
        let shows = |l: &Layout| match l {
            Layout::One(s) | Layout::Stinger { states: s, .. } => {
                if s[0].alpha > 0.5 && s[1].alpha < 0.5 {
                    "A"
                } else if s[1].alpha > 0.5 && s[0].alpha < 0.5 {
                    "B"
                } else {
                    "?"
                }
            }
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
        sw.take(pip.clone(), TransitionMode::Mix, 60_000);
        assert!(matches!(sw.layout(), Layout::One(_)), "B glides to its corner");
        // From nothing at all, the scene fades in.
        let sw = Switcher::new((1280, 720), vec![16.0 / 9.0; 2], Scene::default());
        sw.take(scenes[1].clone(), TransitionMode::Mix, 60_000);
        assert!(matches!(sw.layout(), Layout::Two { .. }));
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
