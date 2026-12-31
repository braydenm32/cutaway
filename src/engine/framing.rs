//! Auto-framing: a virtual camera cut from a wide (ideally 4K) shot that
//! follows the people in it, moving smoothly like a camera operator.
//!
//! [`Framer`] decides where the frame goes (pure logic, tested here);
//! [`start`] runs it on a source's pictures and delivers the cut-out as a
//! source of its own, so it can be switched, recorded and keyed like any
//! camera.

use crate::util::LockExt;
use super::sources::{Running, SourceSlot};
use crate::config::{FramingConfig, FramingFollow, FramingShot, SourceConfig};
use crate::media::{Ns, VideoFrame, NS_PER_SEC};
use crate::platform::vision::{self, Detection, Detector};
use anyhow::Result;
use crossbeam_channel::{bounded, RecvTimeoutError};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// How often people are looked for.
const DETECT_EVERY: Ns = NS_PER_SEC / 10;
/// Someone not seen for this long isn't there now (covers turning away,
/// blinks of the detector).
const FORGET_AFTER: Ns = 3 * NS_PER_SEC / 2;
/// How long a close-up of one person stays where they were before it widens.
const HOLD: Ns = 3 * NS_PER_SEC;
/// How long someone who left is remembered, to know them when they're back.
const REMEMBER: Ns = 15 * 60 * NS_PER_SEC;
/// Someone lost for no longer than this while sitting still, and found again
/// in the same place, never left it: two people can't change chairs that fast.
const SAME_CHAIR: Ns = 8 * NS_PER_SEC;
/// How long a new pick of who it's of can still change (the first picture
/// may have missed somebody).
const PICKING: Ns = 2 * NS_PER_SEC;
/// Looks further apart than this are two people's (see `Look::apart`).
const UNLIKE: f32 = 0.35;

/// What someone looks like, roughly: the brightness and colour of their
/// clothes (or of their head, when that's all that shows). Only to tell the
/// people in one picture apart, never who they are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    clothes: bool,
    /// How much of it is how bright (8 steps, adding up to 1).
    light: [f32; 8],
    /// Average colour (U and V, 0..255).
    colour: [f32; 2],
}

impl Look {
    /// Of the whole picture: when that changes, it's the lights.
    fn of_room(frame: &VideoFrame) -> Option<Look> {
        Look::measure(frame, [0.0, 0.0, frame.width as f32 - 1.0, frame.height as f32 - 1.0], true)
    }

    /// Of the person whose head is at `head` (pixels of `frame`).
    fn of(frame: &VideoFrame, head: [f32; 4]) -> Option<Look> {
        let [x, y, w, h] = head;
        let (fw, fh) = (frame.width as f32, frame.height as f32);
        let part = |x0: f32, y0: f32, x1: f32, y1: f32| [x0.max(0.0), y0.max(0.0), x1.min(fw - 1.0), y1.min(fh - 1.0)];
        let below = part(x - 0.3 * w, y + 1.3 * h, x + 1.3 * w, y + 2.5 * h);
        let clothes = below[3] - below[1] >= 0.4 * h;
        Look::measure(frame, if clothes { below } else { part(x, y - 0.2 * h, x + w, y + h) }, clothes)
    }

    /// Of a part of a picture (left, top, right, bottom).
    fn measure(frame: &VideoFrame, [x0, y0, x1, y1]: [f32; 4], clothes: bool) -> Option<Look> {
        if x1 - x0 < 4.0 || y1 - y0 < 4.0 {
            return None;
        }
        let (mut light, mut colour, mut n) = ([0.0f32; 8], [0.0f32; 2], 0.0f32);
        frame.pixels.with_planes(|p| {
            for j in 0..16 {
                for i in 0..16 {
                    let at = |a: f32, b: f32, k: usize| (a + (b - a) * (k as f32 + 0.5) / 16.0) as usize;
                    let (px, py) = (at(x0, x1, i), at(y0, y1, j));
                    let c = (py / 2) * p.uv_stride + (px & !1);
                    let (Some(&l), Some(&u), Some(&v)) = (p.y.get(py * p.y_stride + px), p.uv.get(c), p.uv.get(c + 1)) else { continue };
                    // (Shared between the two nearest steps, so a little more
                    // or less light moves it a little.)
                    let s = (l as f32 / 32.0 - 0.5).clamp(0.0, 7.0);
                    let k = (s as usize).min(6);
                    light[k] += 1.0 - (s - k as f32);
                    light[k + 1] += s - k as f32;
                    colour[0] += u as f32;
                    colour[1] += v as f32;
                    n += 1.0;
                }
            }
        });
        if n < 64.0 {
            return None;
        }
        Some(Look { clothes, light: light.map(|l| l / n), colour: colour.map(|c| c / n) })
    }

    /// How different two looks are: 0 the same, about 0.2 the same person a
    /// moment later, over 0.5 other clothes. None when they can't be compared.
    fn apart(a: Option<Look>, b: Option<Look>) -> Option<f32> {
        let (a, b) = (a?, b?);
        if a.clothes != b.clothes {
            return None;
        }
        let light = a.light.iter().zip(b.light).map(|(x, y)| (x - y).abs()).sum::<f32>() / 2.0;
        let colour = ((a.colour[0] - b.colour[0]).hypot(a.colour[1] - b.colour[1]) / 40.0).min(1.0);
        Some(light + colour)
    }

    /// A little nearer to `new` (0: not at all, 1: all the way).
    fn learn(&mut self, new: Look, by: f32) {
        if new.clothes != self.clothes {
            // (Now it can see their clothes, or no longer.)
            *self = new;
            return;
        }
        for (a, b) in self.light.iter_mut().zip(new.light).chain(self.colour.iter_mut().zip(new.colour)) {
            *a += (b - *a) * by;
        }
    }
}

/// A head found in a picture, in source pixels, and what its person looks like.
#[derive(Clone, Copy, Debug)]
pub struct Seen {
    head: [f32; 4],
    look: Option<Look>,
}

fn centre(head: [f32; 4]) -> [f32; 2] {
    [head[0] + head[2] / 2.0, head[1] + head[3] / 2.0]
}

/// How far apart two places are, in widths of a head.
fn heads_apart(a: [f32; 2], b: [f32; 2], width: f32) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1]) / width.max(1.0)
}

/// How fast two people come nearer to each other, in widths of a head a second.
fn closing(a: &Person, b: &Person) -> f32 {
    let (pa, pb) = (a.at(), b.at());
    let (dx, dy) = (pa[0] - pb[0], pa[1] - pb[1]);
    (dx * (b.speed[0] - a.speed[0]) + dy * (b.speed[1] - a.speed[1])) / dx.hypot(dy).max(1.0) / a.width().max(b.width()).max(1.0)
}

/// Someone who is, or was, in the picture. They stay the same person while
/// their head can be followed from picture to picture, and when they come
/// back: to where they were, or looking the same.
#[derive(Clone, Copy, Debug)]
struct Person {
    id: u32,
    head: [f32; 4],
    /// Pixels a second.
    speed: [f32; 2],
    /// Where they usually are.
    seat: [f32; 2],
    look: Option<Look>,
    /// What they've looked like in the last few pictures (one alone can
    /// catch an arm in front of them).
    newest: Option<Look>,
    /// What the whole picture looked like when they looked like that. In
    /// another light their look says nothing.
    light: Option<Look>,
    first_seen: Ns,
    last_seen: Ns,
    /// In how many pictures.
    times: u32,
    /// Hardly moving since, and in how many pictures so far.
    calm_since: Ns,
    calm: u32,
    /// In how many pictures in a row it hasn't looked like them, and where
    /// and when they were just before.
    odd: u32,
    before: ([f32; 4], Ns),
    /// In how many pictures in a row it has looked just like them.
    like: u32,
    /// Where they've been in the last second or two, and in the last half
    /// second: that far from it, they're moving about.
    lately: [f32; 2],
    just_now: [f32; 2],
    /// How long they were out of sight before they were last found again
    /// (see `away`).
    gone: Ns,
    /// It could be someone else: they've been out of sight, or behind
    /// someone, and nothing has shown since that it's them. Never named.
    guessed: bool,
}

impl Person {
    fn at(&self) -> [f32; 2] {
        centre(self.head)
    }
    fn width(&self) -> f32 {
        self.head[2]
    }
    fn area(&self) -> f32 {
        self.head[2] * self.head[3]
    }
    fn here(&self, t: Ns) -> bool {
        t - self.last_seen <= FORGET_AFTER
    }
    /// Where they'd be at `t` if they went on as they were.
    fn expected(&self, t: Ns) -> [f32; 2] {
        let dt = ((t - self.last_seen) as f32 / 1e9).clamp(0.0, 0.4);
        let c = self.at();
        [c[0] + self.speed[0] * dt, c[1] + self.speed[1] * dt]
    }
    /// This person, where `o` was taken to be.
    fn in_place_of(&self, o: &Person) -> Person {
        Person { id: self.id, seat: self.seat, look: self.look, light: self.light, first_seen: self.first_seen, times: self.times, calm: self.calm, guessed: self.guessed, ..*o }
    }
    /// They were sitting still when they were last seen.
    fn was_still(&self) -> bool {
        self.times >= 5 && self.last_seen - self.calm_since >= NS_PER_SEC / 2
    }
    /// Has sat in this picture, rather than walked through it.
    fn stayed(&self) -> bool {
        self.calm >= 20
    }
    /// How different `look` is from theirs, in the light `room` (None: can't
    /// be compared).
    fn unlike(&self, look: Option<Look>, room: Option<Look>) -> Option<f32> {
        if Look::apart(self.light, room).is_some_and(|l| l > UNLIKE) {
            return None;
        }
        Look::apart(self.look, look)
    }
    /// Has been there, hardly moving, for `long`.
    fn settled(&self, t: Ns, long: Ns) -> bool {
        self.here(t) && self.times >= 5 && t - self.calm_since >= long
    }
}

/// Two people whose heads came so close that either could now be the other.
#[derive(Clone, Copy, Debug)]
struct Mixup {
    who: [u32; 2],
    since: Ns,
    /// Both have been in view all the time, side by side: they are who they
    /// were.
    in_view: bool,
    /// One of them was missed in a picture, and one of them moved about.
    missed: bool,
    moved: bool,
    /// How often they've looked like themselves since, less how often like
    /// each other.
    votes: i32,
}

/// The person a close-up is of.
#[derive(Clone, Copy, Debug)]
struct Subject {
    id: u32,
    /// Who the close-up is for: someone else may stand in for them while
    /// they're gone.
    given: u32,
    /// Picked then, and can still change (None: that's who it is).
    picking: Option<Ns>,
    /// They were picked with nobody else there to choose from.
    alone: bool,
    /// They're the person the close-up is for: a name title may name them
    /// (if it's really them, see `Person::guessed`).
    sure: bool,
    /// Since when it can't tell where its person is.
    lost: Option<Ns>,
    /// Since when someone else has been the one the setting means.
    rival: Option<(u32, Ns)>,
    /// Since when they've been the one it means, with others there.
    right: Option<Ns>,
}

impl Subject {
    fn of(id: u32) -> Subject {
        Subject { id, given: id, picking: None, alone: false, sure: true, lost: None, rival: None, right: None }
    }
}

/// Where the frame is: centre and height in source pixels (the width
/// follows from the output's shape).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shot {
    cx: f32,
    cy: f32,
    h: f32,
}

/// Decides where the virtual camera points.
#[derive(Clone)]
pub struct Framer {
    cfg: FramingConfig,
    src: (f32, f32),
    /// Output width / height.
    aspect: f32,
    out_h: f32,
    people: Vec<Person>,
    next_id: u32,
    /// What the whole picture looks like now.
    room: Option<Look>,
    /// When people were last looked for, and the time before.
    looked: Option<Ns>,
    before: Ns,
    mixups: Vec<Mixup>,
    /// When it last got used to people looking different in another light.
    lit: Option<Ns>,
    /// Who it's of (when it follows one person).
    subject: Option<Subject>,
    /// It has been on air in this show: it stays with its person, whoever
    /// sits where. (Before that it goes by where people sit, as they may
    /// still be finding their seats.)
    keep: bool,
    /// It has just gone on air (then): who it stays with is settled by where
    /// people are now, as they may only just have sat down.
    settle: Option<Ns>,
    /// Whether its person is in it, as far as can be told.
    named: bool,
    goal: Option<Shot>,
    pos: Option<Shot>,
    vel: [f32; 3],
    last_t: Option<Ns>,
}

impl Framer {
    pub fn new(cfg: FramingConfig, src: (u32, u32), out: (u32, u32)) -> Self {
        Framer {
            named: false,
            cfg,
            src: (src.0.max(2) as f32, src.1.max(2) as f32),
            aspect: out.0.max(2) as f32 / out.1.max(2) as f32,
            out_h: out.1.max(2) as f32,
            people: Vec::new(),
            next_id: 1,
            room: None,
            looked: None,
            before: 0,
            mixups: Vec::new(),
            lit: None,
            subject: None,
            keep: false,
            settle: None,
            goal: None,
            pos: None,
            vel: [0.0; 3],
            last_t: None,
        }
    }

    /// Whether what it knows is recent enough at `t` to go on with.
    fn fresh(&self, t: Ns) -> bool {
        self.looked.is_some_and(|l| (0..REMEMBER).contains(&(t - l)))
    }

    /// Carry on for a close-up that was opened again.
    fn go_on(&mut self, cfg: FramingConfig, out: (u32, u32)) {
        let aspect = out.0.max(2) as f32 / out.1.max(2) as f32;
        if (aspect / self.aspect - 1.0).abs() > 0.01 {
            (self.goal, self.pos) = (None, None);
        }
        (self.aspect, self.out_h) = (aspect, out.1.max(2) as f32);
        self.set_config(cfg);
    }

    pub fn set_config(&mut self, cfg: FramingConfig) {
        if cfg.follow != self.cfg.follow {
            self.subject = None;
        }
        if cfg.follow != self.cfg.follow || cfg.shot != self.cfg.shot {
            self.goal = None; // re-decide without the dead zone
        }
        self.cfg = cfg;
    }

    /// Whether it has been on air in this show (see `keep`).
    pub fn set_keep(&mut self, on: bool) {
        if on == self.keep {
            return;
        }
        // (The show's over: whoever stood in for someone may be meant now.)
        if !on && self.subject.is_some_and(|s| !s.sure) {
            self.subject = None;
        }
        self.keep = on;
        self.settle = self.looked.filter(|_| on);
    }

    /// Choose afresh who it follows, from who's there now.
    pub fn pick_again(&mut self) {
        self.subject = None;
    }

    /// The name of the person it's of was changed: whoever it's of now is
    /// meant. (If they've gone, it goes on waiting for them.)
    pub fn named_again(&mut self, t: Ns) {
        let mixed = self.subject.is_some_and(|s| self.mixed(s.id));
        let Some(s) = self.subject.as_mut().filter(|_| !mixed) else { return };
        if self.people.iter().any(|p| p.id == s.id && p.here(t)) {
            (s.sure, s.given, s.alone, s.right) = (true, s.id, false, None);
            let id = s.id;
            self.is_them(id);
        }
    }

    /// Person `id` is who they're taken for: the setting or the operator says so.
    fn is_them(&mut self, id: u32) {
        let room = self.room;
        if let Some(p) = self.people.iter_mut().find(|p| p.id == id) {
            if p.guessed || p.odd > 0 {
                (p.look, p.light) = (p.newest.or(p.look), room);
            }
            (p.guessed, p.odd, p.seat) = (false, 0, p.at());
        }
    }

    /// People in the picture now.
    pub fn people(&self, t: Ns) -> usize {
        self.people.iter().filter(|p| p.here(t)).count()
    }

    /// Whether a name title may name its person at `t`: they're in it, as far
    /// as can be told. (A close-up of everyone always may.) Not when people
    /// haven't been looked for lately, as the detector failed or hangs.
    pub fn named(&self, t: Ns) -> bool {
        self.cfg.follow == FramingFollow::Everyone || (self.named && self.looked.is_some_and(|l| t - l <= FORGET_AFTER) && self.shows_them(t))
    }

    /// Whether the shot, on its way to its person, has them in it already
    /// (and not somebody else in the middle of it).
    fn shows_them(&self, t: Ns) -> bool {
        let (Some(pos), Some(p)) = (self.pos, self.subject.and_then(|s| self.person(s.id))) else { return false };
        let w = pos.h * self.aspect;
        let off = |p: &Person| (p.at()[0] - pos.cx).abs();
        let moving = self.goal.is_some_and(|g| (g.cx - pos.cx).abs() > 0.08 * w);
        off(p) < 0.38 * w && !(moving && self.people.iter().any(|o| o.id != p.id && o.here(t) && off(o) < off(p)))
    }

    /// Its person may be there, but which one they are can't be told any
    /// more: it takes someone to choose who it follows again.
    pub fn ask_who(&self, t: Ns) -> bool {
        let Some(s) = self.subject.filter(|s| s.picking.is_none()) else { return false };
        self.cfg.follow != FramingFollow::Everyone && self.person(s.id).is_some_and(|p| p.settled(t, 2 * NS_PER_SEC) && (!s.sure || p.guessed))
    }

    /// The source picture changed size: start over.
    pub fn set_source_size(&mut self, src: (u32, u32)) {
        let s = (src.0.max(2) as f32, src.1.max(2) as f32);
        if s == self.src {
            return;
        }
        let (x, y) = (s.0 / self.src.0, s.1 / self.src.1);
        self.src = s;
        self.goal = None;
        self.pos = None;
        if (x / y - 1.0).abs() > 0.05 {
            self.people.clear();
            self.mixups.clear();
            self.subject = None;
            self.named = false;
            return;
        }
        // The same picture, larger or smaller: the same people.
        for p in &mut self.people {
            for head in [&mut p.head, &mut p.before.0] {
                *head = [head[0] * x, head[1] * y, head[2] * x, head[3] * y];
            }
            p.seat = [p.seat[0] * x, p.seat[1] * y];
            p.speed = [p.speed[0] * x, p.speed[1] * y];
        }
    }

    /// People found in a picture taken at `t`.
    #[cfg(test)]
    pub fn observe(&mut self, t: Ns, found: &[Detection]) {
        let seen: Vec<Seen> = heads(found, self.src).into_iter().map(|head| Seen { head, look: None }).collect();
        self.see(t, &seen, None);
    }

    /// Heads found in a picture taken at `t` that looks like `room` as a whole.
    pub fn see(&mut self, t: Ns, seen: &[Seen], room: Option<Look>) {
        self.before = self.looked.unwrap_or(t);
        self.looked = Some(t);
        self.room = room;
        self.match_up(t, seen);
        self.update_goal(t);
    }

    /// Whose head is whose.
    fn match_up(&mut self, t: Ns, seen: &[Seen]) {
        let room = self.room;
        // Those in the picture a moment ago, near where they'd be by now.
        let cost = |p: &Person, s: &Seen| {
            let d = heads_apart(p.expected(t), centre(s.head), p.width().max(s.head[2]));
            // (Standing still again, or turning back, is as likely as going on.)
            let d = d.min(heads_apart(p.at(), centre(s.head), p.width().max(s.head[2])) + 0.2);
            let apart = p.unlike(s.look, room).unwrap_or(0.0);
            // (Someone else can come up where they were a moment ago.)
            let someone_else = apart > 0.5 && t - p.last_seen > 2 * DETECT_EVERY + DETECT_EVERY / 2;
            (d < 1.5 && !someone_else).then_some(d + apart)
        };
        let mut pairs: Vec<(f32, usize, usize)> = Vec::new();
        for (i, p) in self.people.iter().enumerate().filter(|(_, p)| p.here(t)) {
            pairs.extend(seen.iter().enumerate().filter_map(|(k, s)| Some((cost(p, s)?, i, k))));
        }
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut whose: Vec<Option<usize>> = vec![None; seen.len()];
        for &(_, i, k) in &pairs {
            if whose[k].is_none() && !whose.contains(&Some(i)) {
                whose[k] = Some(i);
            }
        }
        // Two who'd fit better the other way round.
        for a in 0..seen.len() {
            for b in a + 1..seen.len() {
                let (Some(i), Some(j)) = (whose[a], whose[b]) else { continue };
                let sum = |x: Option<f32>, y: Option<f32>| Some(x? + y?);
                let (now, other) = (sum(cost(&self.people[i], &seen[a]), cost(&self.people[j], &seen[b])), sum(cost(&self.people[i], &seen[b]), cost(&self.people[j], &seen[a])));
                if other.is_some_and(|o| now.is_some_and(|n| o < n)) {
                    whose.swap(a, b);
                }
            }
        }
        for (k, s) in seen.iter().enumerate() {
            let i = match whose[k] {
                Some(i) => {
                    // (Lost for more than a blink: was it them all the time?)
                    if t - self.people[i].last_seen > 3 * DETECT_EVERY && self.people[i].last_seen < self.before && !self.never_left(i, s, t) {
                        self.people[i].guessed = true;
                    }
                    i
                }
                None => {
                    let back = self.back_again(t, s, None, |i| whose.contains(&Some(i)));
                    match back {
                        Some(i) => {
                            whose[k] = Some(i);
                            let left = !self.never_left(i, s, t);
                            let p = &mut self.people[i];
                            (p.head, p.speed) = (s.head, [0.0; 2]);
                            if left {
                                (p.guessed, p.calm_since) = (true, t);
                            }
                            i
                        }
                        None => {
                            let c = centre(s.head);
                            self.people.push(Person { id: self.next_id, head: s.head, speed: [0.0; 2], seat: c, look: s.look, newest: s.look, light: room, first_seen: t, last_seen: t, times: 0, calm_since: t, calm: 0, odd: 0, before: (s.head, t), like: 0, lately: c, just_now: c, gone: 0, guessed: false });
                            self.next_id += 1;
                            whose[k] = Some(self.people.len() - 1);
                            self.people.len() - 1
                        }
                    }
                }
            };
            self.moved(i, t, s, seen);
        }
        self.handed_over(t);
        self.mixed_up(t);
        self.think_again(t);
        self.know_again(t);
        let ours: Vec<u32> = self.subject.iter().flat_map(|s| [s.id, s.given]).chain(self.mixups.iter().flat_map(|m| m.who)).collect();
        // Taken for somebody new for a moment, where someone sits who's been
        // found again since: it was them.
        let double = |p: &Person| p.times < 10 && p.last_seen < t && self.people.iter().any(|o| o.last_seen == t && o.first_seen < p.first_seen && heads_apart(o.at(), p.at(), o.width()) < 0.8);
        let doubles: Vec<u32> = self.people.iter().filter(|p| double(p) && !ours.contains(&p.id)).map(|p| p.id).collect();
        self.people.retain(|p| !doubles.contains(&p.id));
        // (Something seen for a blink wasn't a person.)
        self.people.retain(|p| p.here(t) || ours.contains(&p.id) || (p.times >= 5 && t - p.last_seen <= REMEMBER));
        while self.people.len() > 24 {
            let oldest = (0..self.people.len()).filter(|&i| !ours.contains(&self.people[i].id)).min_by_key(|&i| self.people[i].last_seen).unwrap_or(0);
            self.people.remove(oldest);
        }
    }

    /// Person `i` is at `s` now.
    fn moved(&mut self, i: usize, t: Ns, s: &Seen, seen: &[Seen]) {
        let mixed = self.mixed(self.people[i].id);
        let (room, me) = (self.room, self.people[i]);
        let away = self.away(&me, centre(s.head), t);
        // (The lights change for everybody at once. Not two who each look
        // like the other did.)
        let like = |a: Option<Look>, b: Option<Look>| Look::apart(a, b).is_some_and(|a| a < UNLIKE);
        let lights = self.lit.is_some_and(|l| t - l < NS_PER_SEC) || self.people.iter().any(|o| o.id != me.id && o.here(t) && o.odd > 0 && o.odd.abs_diff(me.odd) <= 10 && !(like(o.look, me.newest) && like(me.look, o.newest)));
        let p = &mut self.people[i];
        let missed = p.times > 0 && p.last_seen < self.before;
        if missed {
            p.gone = if p.guessed { p.gone.max(away) } else { away };
        } else if !p.guessed && !mixed && s.look.is_some() && Look::apart(p.light, room).is_some_and(|l| l > UNLIKE) {
            // In view all the time while the light changed.
            (p.look, p.light, p.odd) = (s.look, room, 0);
        }
        match (&mut p.newest, s.look) {
            (Some(l), Some(new)) if p.times > 0 && t - p.last_seen <= 3 * DETECT_EVERY => l.learn(new, 0.4),
            (l, new) => *l = new,
        }
        let look = p.newest;
        let unlike = p.unlike(look, room);
        if unlike.is_some_and(|a| a > 0.5) {
            if p.odd == 0 {
                p.before = (p.head, p.last_seen);
            }
            p.odd += 1;
        } else {
            p.odd = 0;
        }
        // (No look at all, then as now: nothing speaks against it.)
        p.like = if unlike.is_some_and(|a| a < UNLIKE) || (p.look.is_none() && look.is_none()) { p.like + 1 } else { 0 };
        let was = p.at();
        let dt = ((t - p.last_seen) as f32 / 1e9).max(0.0);
        // Light smoothing of the detector's jitter.
        for k in 0..4 {
            p.head[k] += (s.head[k] - p.head[k]) * 0.6;
        }
        let c = p.at();
        if dt > 0.0 && dt < 1.0 {
            for k in 0..2 {
                p.speed[k] += ((c[k] - was[k]) / dt - p.speed[k]) * 0.5;
            }
        }
        for k in 0..2 {
            p.just_now[k] += (c[k] - p.just_now[k]) * if missed || p.times < 5 { 1.0 } else { (dt * 2.0).min(1.0) };
        }
        if heads_apart(c, p.just_now, p.width()) > 0.35 || (missed && heads_apart(c, was, p.width()) > 1.0) {
            p.calm_since = t;
        } else {
            p.calm += 1;
        }
        // Where they've been lately, and their seat: where they are when
        // they aren't moving about.
        for k in 0..2 {
            p.lately[k] += (c[k] - p.lately[k]) * if missed || p.times < 5 { 1.0 } else { (dt / 1.5).min(1.0) };
        }
        if p.times < 10 {
            p.seat = c;
        } else if t - p.calm_since > NS_PER_SEC && !mixed && !p.guessed {
            for k in 0..2 {
                p.seat[k] += (c[k] - p.seat[k]) * (dt / 8.0).min(1.0);
            }
        }
        // Their look, while nobody's in front of them.
        let clear = seen.iter().filter(|o| heads_apart(centre(o.head), centre(s.head), s.head[2]) < 2.0).count() < 2;
        if clear && !mixed && !p.guessed {
            match (&mut p.look, look) {
                // Suddenly quite different, and still: other lights, or
                // someone else in their place.
                (Some(_), Some(_)) if p.odd > 0 && (p.odd < 5 || t - p.before.1 < 5 * NS_PER_SEC / 2) => {}
                (Some(_), Some(_)) if p.odd > 0 && !lights => p.guessed = true,
                (l, Some(new)) if p.odd > 0 || l.is_none() => {
                    if p.odd > 0 {
                        self.lit = Some(t);
                    }
                    *l = Some(new);
                    (p.light, p.odd) = (room, 0);
                }
                (Some(l), Some(new)) => {
                    l.learn(new, 0.05);
                    match (&mut p.light, room) {
                        (Some(l), Some(new)) => l.learn(new, 0.05),
                        (l, new) => *l = new,
                    }
                }
                _ => {}
            }
        }
        p.last_seen = t;
        p.times += 1;
    }

    /// Someone who left (or was lost for a moment) and is `s` now: where
    /// they were or usually are, or looking just like them. None if nobody
    /// is, or it could be more than one of them. (`new`: who they've been
    /// taken for since they came.)
    fn back_again(&self, t: Ns, s: &Seen, new: Option<&Person>, taken: impl Fn(usize) -> bool) -> Option<usize> {
        let mut fits: Vec<(f32, usize)> = Vec::new();
        let came = new.map_or(t, |n| n.first_seen);
        let at = |p: &Person, place: [f32; 2]| heads_apart(place, centre(s.head), p.width().max(s.head[2]));
        // Whoever was lost right here a moment ago has only changed in looks:
        // it isn't someone from elsewhere who looks like that.
        let just_here = self.people.iter().enumerate().any(|(i, p)| !taken(i) && p.last_seen < came && came - p.last_seen <= HOLD && at(p, p.at()) < 2.0 && p.unlike(s.look, self.room).is_none_or(|a| a > 0.5));
        for (i, p) in self.people.iter().enumerate().filter(|(i, p)| !taken(*i) && p.last_seen < t) {
            let near = at(p, p.at()).min(at(p, p.seat));
            let apart = p.unlike(s.look, self.room);
            // Two heads that ran together: the look decides (see `mixed_up`).
            let limit = if self.mixed(p.id) { 3.0 } else { 2.0 };
            let same = match apart {
                // (Far from there it takes a look nobody else has.)
                Some(a) => (near < limit && a < 0.5) || (a < 0.25 && !p.here(t) && !just_here && self.people.iter().all(|o| o.id == p.id || new.is_some_and(|n| n.id == o.id) || o.unlike(s.look, self.room).is_none_or(|b| b > a + 0.25))),
                None => near < limit,
            };
            if same {
                fits.push((near.min(4.0) * 0.25 + apart.unwrap_or(0.2) * 2.0, i));
            }
        }
        fits.sort_by(|a, b| a.0.total_cmp(&b.0));
        match fits[..] {
            [(_, i)] => Some(i),
            [(a, i), (b, _), ..] if b - a > 0.2 => Some(i),
            _ => None,
        }
    }

    /// How long `p` was out of sight, found again at `place` at `t`: for ever
    /// if they had left the picture, or if it's too far from where they were
    /// lost to say that it must be them.
    fn away(&self, p: &Person, place: [f32; 2], t: Ns) -> Ns {
        let gone = t - p.last_seen;
        let far = heads_apart(p.at(), place, p.width());
        let near = far < if gone <= FORGET_AFTER { 1.5 + 6.0 * gone as f32 / 1e9 } else { 2.5 };
        if gone <= 3 * DETECT_EVERY || (near && !self.at_side(p)) { gone } else { Ns::MAX }
    }

    /// Whether person `i`, lost for a while and at `s` now, never left their
    /// place: they looked away.
    fn never_left(&self, i: usize, s: &Seen, t: Ns) -> bool {
        let p = &self.people[i];
        let gone = t - p.last_seen;
        // (Anyone it could be instead: on the move when last seen, and could
        // have got here by now.)
        let other = self.people.iter().any(|o| {
            let reach = 1.5 + 6.0 * (t - o.last_seen) as f32 / 1e9;
            o.id != p.id && o.last_seen < t && !o.was_still() && self.alike(o, p) && heads_apart(o.at(), centre(s.head), p.width()) < reach && !(self.at_side(o) && gone < HOLD)
        });
        // (Dressed like somebody who's been out of sight as well for long
        // enough to change seats: the very same place.)
        let swapped = self.could_be_another(p, t) && self.people.iter().any(|o| o.id != p.id && o.stayed() && self.alike(o, p) && (o.guessed || t - o.last_seen > HOLD));
        let near = if swapped && gone > HOLD / 2 { 0.6 } else { 1.2 };
        !p.guessed && gone <= SAME_CHAIR && p.was_still() && heads_apart(p.at(), centre(s.head), p.width()) < near && p.unlike(s.look, self.room).is_none_or(|a| a < 0.5) && !other
    }

    /// Someone who walked out just as someone else came in there, or went
    /// behind them: the head went on, but it's no longer theirs. (Everyone
    /// looks different when the lights change, so it takes somebody known
    /// who looks like that, has been gone, and could be there; or the side of
    /// the picture, where people come in.)
    fn handed_over(&mut self, t: Ns) {
        for i in 0..self.people.len() {
            let p = self.people[i];
            if p.last_seen != t || p.odd < 3 || p.odd > 20 || self.mixed(p.id) {
                continue;
            }
            // The light, not the people: others look different too, or
            // they've been sitting there all the time.
            let lights = self.people.iter().any(|o| o.id != p.id && o.here(t) && o.odd > 0);
            let sitting = p.before.1 - p.calm_since > NS_PER_SEC && heads_apart(centre(p.before.0), p.at(), p.width()) < 0.5;
            if lights || sitting {
                continue;
            }
            let look = p.newest;
            let mine = p.unlike(look, self.room).unwrap_or(0.0);
            let side = self.at_side(&Person { head: p.before.0, ..p });
            let could = |o: &Person| side || heads_apart(p.at(), o.at(), p.width()).min(heads_apart(p.at(), o.seat, p.width())) < 2.0;
            let like = |o: &Person| o.unlike(look, self.room).filter(|a| o.id != p.id && !o.here(t) && could(o) && *a < 0.3 && *a < mine - 0.25);
            let known = (0..self.people.len()).filter_map(|k| Some((like(&self.people[k])?, k))).min_by(|a, b| a.0.total_cmp(&b.0));
            match known {
                Some((_, k)) => {
                    let o = self.people[k];
                    self.people[k] = Person { times: o.times + p.odd, odd: 0, like: 0, gone: Ns::MAX, guessed: true, ..o.in_place_of(&p) };
                }
                None if side => {
                    self.people.push(Person { id: self.next_id, seat: p.at(), look, light: self.room, first_seen: p.before.1 + 1, times: p.odd, calm: 0, odd: 0, like: 0, guessed: false, ..p });
                    self.next_id += 1;
                }
                None => continue,
            }
            let gone = &mut self.people[i];
            (gone.head, gone.last_seen, gone.odd, gone.speed, gone.newest) = (p.before.0, p.before.1, 0, [0.0; 2], p.look);
        }
    }

    /// Someone who came in since another left may turn out to be them, once
    /// they're back in their seat or seen better.
    fn know_again(&mut self, t: Ns) {
        let mut i = 0;
        while i < self.people.len() {
            let new = self.people[i];
            if new.here(t) && new.times > 1 {
                let s = Seen { head: new.head, look: new.look };
                // (Not anyone who was there at the same time.)
                let was = self.back_again(t, &s, Some(&new), |k| k == i || self.people[k].last_seen >= new.first_seen);
                if let Some(k) = was {
                    let old = self.people[k];
                    // (Chosen since, by the setting or the operator: it's
                    // them, whoever they were before.)
                    let chosen = self.subject.is_some_and(|s| s.given == new.id);
                    self.people[k] = Person { times: old.times + new.times, calm: old.calm + new.calm, gone: self.away(&old, new.seat, new.first_seen), guessed: !chosen || new.guessed, look: old.look.or(new.look), ..old.in_place_of(&new) };
                    if let Some(s) = &mut self.subject {
                        if chosen {
                            s.given = old.id;
                        }
                        if s.id == new.id {
                            // (Someone who stood in for its person, and turns
                            // out to be somebody else it knows: not them.)
                            (s.id, s.sure) = (s.given, s.sure || s.given == old.id);
                        }
                    }
                    for w in self.mixups.iter_mut().flat_map(|m| &mut m.who).filter(|w| **w == new.id) {
                        *w = old.id;
                    }
                    self.mixups.retain(|m| m.who[0] != m.who[1]);
                    self.people.remove(i);
                    continue;
                }
            }
            i += 1;
        }
    }

    /// Whether two people can't be told apart by their looks.
    fn alike(&self, a: &Person, b: &Person) -> bool {
        Look::apart(a.light, b.light).is_some_and(|l| l > UNLIKE) || Look::apart(a.look, b.look).is_none_or(|d| d < UNLIKE)
    }

    /// Whether someone else who has been there could be the one taken for `p`.
    fn could_be_another(&self, p: &Person, t: Ns) -> bool {
        self.people.iter().any(|o| o.id != p.id && o.stayed() && self.alike(o, p) && (!o.here(t) || o.guessed || self.mixed(o.id)))
    }

    /// Right at the side of the picture, where people come in and go out.
    fn at_side(&self, p: &Person) -> bool {
        p.at()[0].min(self.src.0 - p.at()[0]) < 1.5 * p.width()
    }

    /// Whether it's them, for those who may be someone else.
    fn think_again(&mut self, t: Ns) {
        for i in 0..self.people.len() {
            let p = self.people[i];
            if p.last_seen != t || self.mixed(p.id) {
                continue;
            }
            let from = |seat: [f32; 2]| heads_apart(p.at(), seat, p.width());
            let own = from(p.seat);
            if !p.guessed {
                // (Someone else can come in just as they go out.)
                if p.times >= 10 && self.at_side(&p) && own > 2.0 && self.could_be_another(&p, t) {
                    self.people[i].guessed = true;
                }
                continue;
            }
            // Dressed alike, and sat down where the other one sits.
            let other = (0..self.people.len()).find(|&k| {
                let o = &self.people[k];
                k != i && own > 1.5 && o.stayed() && from(o.seat) < 0.8 && self.alike(o, &p) && (!o.here(t) || o.guessed)
            });
            if let Some(k) = other.filter(|_| p.settled(t, NS_PER_SEC)) {
                let o = self.people[k];
                (self.people[i], self.people[k]) = (Person { guessed: true, ..p.in_place_of(&o) }, Person { guessed: true, ..o.in_place_of(&p) });
                continue;
            }
            // It's them: they look it, nobody else it could be is missing,
            // and they're in a seat (their own, or they changed seats) or were
            // gone only a moment.
            // (Their own chair may not be quite where it was.)
            let seated = self.people.iter().any(|o| (o.id == p.id || o.stayed()) && from(o.seat) < if o.id == p.id { 2.5 } else { 1.2 });
            let there = if seated { p.settled(t, NS_PER_SEC) } else { p.gone < 5 * NS_PER_SEC };
            if p.like >= 3 && there && !self.could_be_another(&p, t) {
                self.people[i].guessed = false;
            }
        }
    }

    fn person(&self, id: u32) -> Option<&Person> {
        self.people.iter().find(|p| p.id == id)
    }

    /// Who the setting means, of these.
    fn meant<'a>(&self, of: impl Iterator<Item = &'a Person>) -> Option<&'a Person> {
        let x = |p: &Person| p.at()[0];
        let middle = self.src.0 / 2.0;
        match self.cfg.follow {
            FramingFollow::Left => of.min_by(|a, b| x(a).total_cmp(&x(b))),
            FramingFollow::Right => of.max_by(|a, b| x(a).total_cmp(&x(b))),
            FramingFollow::Middle => of.min_by(|a, b| (x(a) - middle).abs().total_cmp(&(x(b) - middle).abs())),
            FramingFollow::Largest | FramingFollow::Everyone => of.max_by(|a, b| a.area().total_cmp(&b.area())),
        }
    }

    /// Where the frame should go for the people there now.
    fn update_goal(&mut self, t: Ns) {
        let target = if self.cfg.follow == FramingFollow::Everyone {
            let all: Vec<[f32; 4]> = self.people.iter().filter(|p| p.here(t)).map(|p| p.head).collect();
            Some(if all.is_empty() { self.widest() } else { self.shot_for(&all) })
        } else {
            self.follow_one(t)
        };
        // (None: it stays where it is.)
        let Some(target) = target else { return };
        let target = self.clamp(target);
        let keep = self.goal.is_some_and(|g| {
            let w = g.h * self.aspect;
            // Small moves are ignored so the shot doesn't drift with every nod.
            (target.cx - g.cx).abs() < 0.1 * w && (target.cy - g.cy).abs() < 0.08 * g.h && (target.h / g.h - 1.0).abs() < 0.15
        });
        if !keep {
            self.goal = Some(target);
        }
    }

    /// The shot of the one person it follows; None to hold still.
    fn follow_one(&mut self, t: Ns) -> Option<Shot> {
        self.named = false;
        let mut s = match self.subject {
            Some(s) if s.picking.is_none() && self.person(s.id).is_some() => s,
            was => {
                let Some(p) = self.meant(self.people.iter().filter(|p| p.here(t))) else {
                    self.subject = None;
                    return Some(self.widest());
                };
                let (id, seen) = (p.id, p.last_seen == t);
                let since = was.and_then(|s| s.picking).unwrap_or(t);
                // (Not in the middle of changing seats.)
                let here: Vec<&Person> = self.people.iter().filter(|p| p.here(t)).collect();
                let moving = self.clearly_meant(&here, Person::at).map(|p| p.id) != self.clearly_meant(&here, |p| p.lately).map(|p| p.id);
                let done = t - since >= PICKING && seen && !self.mixed(id) && (!moving || t - since > 5 * NS_PER_SEC);
                if done {
                    self.is_them(id);
                }
                Subject { picking: (!done).then_some(since), alone: self.people(t) < 2, ..Subject::of(id) }
            }
        };
        if s.picking.is_none() && !self.mixed(s.id) {
            self.choose_again(t, &mut s);
        }
        self.subject = Some(s);
        let p = *self.person(s.id)?;
        let mixed = self.mixed(s.id);
        let gone = t - p.last_seen;
        // Can't tell where its person is: hold still, then show them all.
        // (While two pass each other, both are in it.)
        // (Whoever sits in their seat has the picture, without the name:
        // it's likely them, with their jacket off or behind their notes. The
        // seat of the one it stands in for, too: see `choose_again`.)
        let seats = [Some(&p), self.person(s.given)];
        let sitting = seats.iter().flatten().any(|o| heads_apart(p.at(), o.seat, p.width()) < 2.5) && p.settled(t, NS_PER_SEC / 2);
        if mixed || (p.here(t) && (p.odd >= 3 || p.guessed) && !sitting) {
            let since = s.lost.unwrap_or(t);
            self.subject = Some(Subject { lost: Some(since), ..s });
            return (t - since > HOLD).then(|| self.widest());
        }
        self.subject = Some(Subject { lost: None, ..s });
        // Picked with nobody to compare them with: the person on the left
        // is on the left.
        let sure = s.sure && s.picking.is_none() && !p.guessed && p.odd == 0 && (!s.alone || self.on_side(&p)) && self.settle.is_none();
        // Walked out at the side, rather than looking away in their seat.
        let out = self.at_side(&p) && heads_apart(p.at(), p.seat, p.width()) > 1.5;
        // (Someone else where they were isn't them.)
        let theirs = gone > 2 * DETECT_EVERY && self.people.iter().any(|o| o.id != p.id && o.here(t) && heads_apart(o.at(), p.at(), p.width()) < 3.0);
        self.named = sure && !theirs && !(out && gone > 3 * DETECT_EVERY);
        if p.here(t) {
            Some(self.shot_for(&[p.head]))
        } else if gone <= HOLD && !out {
            None
        } else {
            self.named = false;
            Some(self.widest())
        }
    }

    /// Whether someone may have changed places with another just now.
    fn mixed(&self, id: u32) -> bool {
        self.mixups.iter().any(|m| m.who.contains(&id))
    }

    /// Two heads that come together and part again may have changed places.
    /// Settled by what they looked like before; dressed alike, by who's back
    /// in which seat, but then nobody's sure any more who they are.
    fn mixed_up(&mut self, t: Ns) {
        self.mixups.retain(|m| m.who.iter().all(|w| self.people.iter().any(|p| p.id == *w)));
        for i in 0..self.people.len() {
            for j in i + 1..self.people.len() {
                let (a, b) = (self.people[i], self.people[j]);
                let now = [a.last_seen == t, b.last_seen == t];
                if a.times < 5 || b.times < 5 || !(now[0] || now[1]) || self.mixups.iter().any(|m| m.who == [a.id, b.id]) {
                    continue;
                }
                let w = a.width().max(b.width());
                let d = heads_apart(a.at(), b.at(), w);
                // (One of them hidden just as they met counts too.)
                let hidden = a.last_seen.abs_diff(b.last_seen) as Ns > 2 * DETECT_EVERY;
                // (Fast enough, they've passed between two pictures.)
                let step = (closing(&a, &b) * 0.15).clamp(0.0, 1.5);
                if a.here(t) && b.here(t) {
                    if d < 1.0 + step || (hidden && d < 1.6) {
                        self.mixups.push(Mixup { who: [a.id, b.id], since: t, in_view: true, missed: !(now[0] && now[1]), moved: false, votes: 0 });
                    }
                } else if d < 1.0 && self.alike(&a, &b) {
                    // One was lost there earlier, and may be there still.
                    let lost = if now[0] { &b } else { &a };
                    if !self.at_side(lost) {
                        (self.people[i].guessed, self.people[j].guessed) = (true, true);
                    }
                }
            }
        }
        let mut k = 0;
        while k < self.mixups.len() {
            let mut m = self.mixups[k];
            if self.settle_mixup(t, &mut m) {
                self.mixups.remove(k);
            } else {
                self.mixups[k] = m;
                k += 1;
            }
        }
    }

    /// Whether it's clear now which of two is which (or it never will be).
    fn settle_mixup(&mut self, t: Ns, m: &mut Mixup) -> bool {
        let place = |id: u32| self.people.iter().position(|p| p.id == id);
        let (Some(i), Some(j)) = (place(m.who[0]), place(m.who[1])) else { return true };
        let (a, b) = (self.people[i], self.people[j]);
        let now = [a.last_seen == t, b.last_seen == t];
        let d = heads_apart(a.at(), b.at(), a.width().max(b.width()));
        // (Once in front of each other, or out of sight, who's who can't be
        // followed by eye.)
        let nearest = d.min(heads_apart(a.expected(t), b.expected(t), a.width().max(b.width())));
        m.missed |= !(now[0] && now[1]);
        m.moved |= [&a, &b].iter().any(|p| t - p.calm_since < NS_PER_SEC / 5);
        m.in_view &= nearest > 0.8 && !(m.missed && m.moved) && t - a.last_seen.min(b.last_seen) <= 3 * DETECT_EVERY + DETECT_EVERY / 2;
        let far = |p: &Person, seat: [f32; 2]| heads_apart(p.at(), seat, p.width()).min(6.0);
        let alike = self.alike(&a, &b) || a.unlike(b.look, self.room).is_none() || t - m.since > 20 * NS_PER_SEC;
        // How well each of those in view fits as they are, and the other way round.
        let fits = |p: &Person, o: &Person| {
            let look = p.newest;
            Some(o.unlike(look, self.room)? - p.unlike(look, self.room)?)
        };
        let (score, swap) = if now[0] && now[1] {
            if d < if alike { 1.3 } else { 1.8 } || (d < 3.0 && closing(&a, &b) > 1.0) {
                return false;
            }
            let (as_is, swapped) = (far(&a, a.seat) + far(&b, b.seat), far(&b, a.seat) + far(&a, b.seat));
            let back = if swapped < as_is { far(&b, a.seat) } else { far(&a, a.seat) };
            (fits(&a, &b).zip(fits(&b, &a)).map(|(x, y)| x + y), ((as_is - swapped).abs() > 1.5 && back < 0.8).then_some(swapped < as_is))
        } else if now[0] != now[1] && !(a.here(t) && b.here(t)) {
            // Only one of them is left.
            let (left, gone) = if now[0] { (&a, &b) } else { (&b, &a) };
            let (own, other) = (far(left, left.seat), far(left, gone.seat));
            (fits(left, gone), ((own - other).abs() > 1.5 && own.min(other) < 0.8).then_some(other < own))
        } else if !a.here(t) && !b.here(t) {
            // (Both gone: known again, or not, when they're back.)
            (self.people[i].guessed, self.people[j].guessed) = (true, true);
            return true;
        } else {
            return false;
        };
        let swap = if !alike {
            m.votes += score.filter(|s| s.abs() > 0.2).map_or(0, |s| s.signum() as i32);
            if m.votes.abs() < 3 {
                return false;
            }
            m.votes < 0
        } else if m.in_view {
            false
        } else {
            (self.people[i].guessed, self.people[j].guessed) = (true, true);
            match swap {
                Some(swap) => swap,
                None => return false,
            }
        };
        if swap {
            let (a, b) = (self.people[i], self.people[j]);
            (self.people[i], self.people[j]) = (a.in_place_of(&b), b.in_place_of(&a));
        }
        true
    }

    /// Whether it's of someone else from now on.
    fn choose_again(&mut self, t: Ns, s: &mut Subject) {
        let Some(me) = self.person(s.id).copied() else { return };
        let largest = self.cfg.follow == FramingFollow::Largest;
        if let Some(back) = self.person(s.given).filter(|p| !s.sure && p.id != s.id && !p.guessed && p.settled(t, NS_PER_SEC)) {
            *s = Subject::of(back.id);
            return;
        }
        if let Some(since) = self.settle {
            // Of those there by then: whoever is where the setting means now,
            // and was a moment ago too (nobody's crossing).
            let here: Vec<&Person> = self.people.iter().filter(|p| p.here(t) && p.first_seen + NS_PER_SEC <= since).collect();
            let picked = |place: fn(&Person) -> [f32; 2]| self.clearly_meant(&here, place).map(|p| p.id);
            let (now, lately) = (picked(Person::at), picked(|p| p.lately));
            if self.mixups.is_empty() && now == lately {
                let other = now.filter(|id| here.len() > 1 && *id != s.id);
                self.settle = None;
                if let Some(id) = other {
                    *s = Subject::of(id);
                    self.is_them(id);
                    return;
                }
            } else if t - since > 5 * NS_PER_SEC {
                self.settle = None;
            }
        }
        if me.here(t) {
            // Somebody else is the one the setting means, and has been for a
            // while: people have found their seats. Once it has been on air
            // it stays with its person.
            let calm: Vec<&Person> = self.people.iter().filter(|p| p.id == s.id || p.settled(t, NS_PER_SEC)).collect();
            let several = calm.len() > 1;
            let wrong_side = s.alone && !self.on_side(&me);
            let better = self.meant(calm.iter().copied()).filter(|b| b.id != s.id && (!largest || b.area() > me.area() * 1.3)).map(|b| b.id);
            let Some(b) = better else {
                if several {
                    s.alone = false;
                }
                s.rival = None;
                // Until then, whoever sits there is who it means.
                s.right = s.right.or(Some(t)).filter(|_| several && !self.keep);
                if s.right.is_some_and(|r| t - r > 5 * NS_PER_SEC) && (me.guessed || !s.sure) {
                    *s = Subject::of(s.id);
                    self.is_them(s.id);
                }
                return;
            };
            s.right = None;
            let since = match s.rival {
                Some((id, since)) if id == b => since,
                _ => {
                    s.rival = Some((b, t));
                    t
                }
            };
            if self.keep && !wrong_side {
                // Picked while nobody else was there, and now there's someone
                // it would rather have picked: stay, but don't say who it is.
                if s.alone && t - since >= NS_PER_SEC {
                    (s.alone, s.sure) = (false, false);
                }
                return;
            }
            let wait = if s.alone { 0 } else if largest { 2 * NS_PER_SEC } else { 5 * NS_PER_SEC };
            if t - since >= wait {
                *s = Subject::of(b);
                self.is_them(b);
            }
            return;
        }
        (s.rival, s.right) = (None, None);
        // Gone. Someone who came in since and sat down in their seat stands in
        // for them. (On air only there: anywhere else it's somebody else.) So
        // does someone it isn't sure of, as it may have taken them for
        // another, once they've sat there for longer than it takes to lean over.
        let gone = t - me.last_seen;
        let came = |b: &Person| {
            let new = b.first_seen > me.last_seen;
            (new || b.guessed) && b.settled(t, if new { 2 } else { 8 } * NS_PER_SEC)
        };
        let several = self.people(t) > 1;
        if gone <= HOLD {
            return;
        }
        if self.keep {
            if let Some(b) = self.people.iter().find(|b| came(b) && heads_apart(b.at(), me.seat, b.width()) < 2.0) {
                *s = Subject { sure: false, given: s.given, ..Subject::of(b.id) };
            }
            return;
        }
        let Some(b) = self.meant(self.people.iter().filter(|p| p.here(t))).filter(|b| b.settled(t, 2 * NS_PER_SEC)) else { return };
        if came(b) || (largest && gone > 2 * HOLD) || (several && gone > 10 * NS_PER_SEC) {
            let sure = b.id == s.given || (several && self.on_side(b));
            let given = if sure { b.id } else { s.given };
            *s = Subject { sure, given, alone: !several, ..Subject::of(b.id) };
        }
    }

    /// Who the setting means by where they are (`place`), if that's clear.
    fn clearly_meant<'a>(&self, of: &[&'a Person], place: fn(&Person) -> [f32; 2]) -> Option<&'a Person> {
        let at = |p: &Person| place(p)[0] / p.width().max(1.0);
        let score = |p: &Person| match self.cfg.follow {
            FramingFollow::Left => at(p),
            FramingFollow::Right => -at(p),
            FramingFollow::Middle => (at(p) - self.src.0 / 2.0 / p.width().max(1.0)).abs(),
            // (A third larger.)
            FramingFollow::Largest | FramingFollow::Everyone => -p.area().max(1.0).ln() / 1.3f32.ln(),
        };
        let mut all: Vec<(f32, &Person)> = of.iter().map(|p| (score(p), *p)).collect();
        all.sort_by(|a, b| a.0.total_cmp(&b.0));
        match all[..] {
            [(_, p)] => Some(p),
            [(a, p), (b, _), ..] if b - a > 1.0 => Some(p),
            _ => None,
        }
    }

    /// Whether someone is on the side of the picture the setting means.
    fn on_side(&self, p: &Person) -> bool {
        match self.cfg.follow {
            FramingFollow::Left => p.at()[0] < self.src.0 / 2.0,
            FramingFollow::Right => p.at()[0] > self.src.0 / 2.0,
            _ => true,
        }
    }

    /// A shot of these heads at the configured size.
    fn shot_for(&self, heads: &[[f32; 4]]) -> Shot {
        let fh = heads.iter().map(|t| t[3]).sum::<f32>() / heads.len() as f32;
        let (size, headroom) = match self.cfg.shot {
            FramingShot::CloseUp => (3.2, 0.55),
            FramingShot::Medium => (5.0, 0.7),
            FramingShot::Wide => (8.0, 1.0),
        };
        let x0 = heads.iter().map(|t| t[0]).fold(f32::MAX, f32::min);
        let x1 = heads.iter().map(|t| t[0] + t[2]).fold(f32::MIN, f32::max);
        let y0 = heads.iter().map(|t| t[1]).fold(f32::MAX, f32::min);
        let y1 = heads.iter().map(|t| t[1] + t[3]).fold(f32::MIN, f32::max);
        let mut h = size * fh;
        // Everyone in, with a head's width of room at each side…
        let need_w = (x1 - x0) + 2.0 * fh;
        if h * self.aspect < need_w {
            h = need_w / self.aspect;
        }
        // …and below the lowest chin.
        h = h.max((y1 - y0) + headroom * fh + 1.5 * fh);
        let top = y0 - headroom * fh;
        Shot { cx: (x0 + x1) / 2.0, cy: top + h / 2.0, h }
    }

    /// The whole picture (as much of it as fits the output's shape).
    fn widest(&self) -> Shot {
        Shot { cx: self.src.0 / 2.0, cy: self.src.1 / 2.0, h: self.max_h() }
    }

    fn max_h(&self) -> f32 {
        self.src.1.min(self.src.0 / self.aspect)
    }

    /// Keep a shot inside the picture and no tighter than the zoom limit.
    fn clamp(&self, s: Shot) -> Shot {
        let max_h = self.max_h();
        let min_h = (self.out_h / self.cfg.max_zoom.clamp(1.0, 4.0)).max(64.0).min(max_h);
        let h = s.h.clamp(min_h, max_h);
        let w = h * self.aspect;
        Shot { cx: s.cx.clamp(w / 2.0, self.src.0 - w / 2.0), cy: s.cy.clamp(h / 2.0, self.src.1 - h / 2.0), h }
    }

    /// Move towards the goal for a picture at `t`; returns the part of the
    /// source to show (x, y, width, height in pixels).
    pub fn advance(&mut self, t: Ns) -> [f32; 4] {
        let goal = self.goal.unwrap_or_else(|| self.clamp(self.widest()));
        let dt = self.last_t.map(|l| ((t - l) as f32 / 1e9).clamp(0.0, 0.25)).unwrap_or(0.0);
        self.last_t = Some(t);
        let mut pos = match self.pos {
            Some(p) => p,
            None => {
                self.vel = [0.0; 3];
                goal
            }
        };
        // A critically damped spring: eases in and out, never overshoots
        // much, settles in about `reframe_seconds`.
        let omega = 4.75 / self.cfg.reframe_seconds.clamp(0.1, 10.0);
        let steps = ((omega * dt) / 0.25).ceil().max(1.0) as usize;
        let h = dt / steps as f32;
        let target = [goal.cx, goal.cy, goal.h];
        for _ in 0..steps {
            let mut cur = [pos.cx, pos.cy, pos.h];
            for k in 0..3 {
                let acc = omega * omega * (target[k] - cur[k]) - 2.0 * omega * self.vel[k];
                self.vel[k] += acc * h;
                cur[k] += self.vel[k] * h;
            }
            pos = Shot { cx: cur[0], cy: cur[1], h: cur[2] };
        }
        let pos = self.clamp(pos);
        self.pos = Some(pos);
        let w = pos.h * self.aspect;
        [pos.cx - w / 2.0, pos.cy - pos.h / 2.0, w, pos.h]
    }
}

/// Heads (in source pixels) from what the detector found: faces, plus the
/// heads of upper bodies whose face it couldn't see.
fn heads(found: &[Detection], src: (f32, f32)) -> Vec<[f32; 4]> {
    let px = |r: [f32; 4]| [r[0] * src.0, r[1] * src.1, r[2] * src.0, r[3] * src.1];
    let faces: Vec<[f32; 4]> = found.iter().filter(|d| d.face && d.confidence >= 0.4).map(|d| px(d.rect)).collect();
    let mut out = faces.clone();
    for body in found.iter().filter(|d| !d.face && d.confidence >= 0.4).map(|d| px(d.rect)) {
        let has_face = faces.iter().any(|f| {
            let (cx, cy) = (f[0] + f[2] / 2.0, f[1] + f[3] / 2.0);
            cx >= body[0] && cx <= body[0] + body[2] && cy >= body[1] && cy <= body[1] + body[3]
        });
        if !has_face {
            // The head sits at the top middle of an upper body.
            out.push([body[0] + body[2] * 0.3, body[1] + body[3] * 0.04, body[2] * 0.4, body[3] * 0.38]);
        }
    }
    out
}

/// Live settings and state of a running auto-framed source.
#[derive(Default)]
pub struct FramingShared {
    pub cfg: Mutex<FramingConfig>,
    /// People being followed right now.
    pub people: AtomicU64,
    /// Why people aren't being looked for, if they aren't.
    pub problem: Mutex<Option<String>>,
    /// It has been on air in this show: it stays with its person.
    pub keep: AtomicBool,
    /// Its person is there, but it can't tell any more which one they are:
    /// it takes someone to choose who it follows again.
    pub ask_who: AtomicBool,
    /// Who's who, as of the last look for people: a close-up that's reopened
    /// goes on with the people it knew.
    memory: Mutex<Option<Framer>>,
    /// Asked to choose afresh who it follows, and told that its person's
    /// name changed: how many times.
    pub picks: AtomicU64,
    pub renames: AtomicU64,
}

impl FramingShared {
    pub fn new(cfg: &FramingConfig) -> Arc<Self> {
        Arc::new(FramingShared { cfg: Mutex::new(cfg.clone()), ..Default::default() })
    }

    /// For a close-up made again from the same camera (its size changed,
    /// say): it goes on with who `old` knew.
    pub fn carry_on(cfg: &FramingConfig, old: &FramingShared) -> Arc<Self> {
        Arc::new(FramingShared {
            cfg: Mutex::new(cfg.clone()),
            keep: AtomicBool::new(old.keep.load(Ordering::Relaxed)),
            memory: Mutex::new(old.memory.lock_ok().clone()),
            ..Default::default()
        })
    }
}

/// Watcher ids for parents' slots (kept clear of the engine's tap ids).
pub(super) static WATCHER_IDS: AtomicU64 = AtomicU64::new(1 << 48);

struct Framed {
    stop: Arc<AtomicBool>,
    parent: Arc<SourceSlot>,
    watcher: u64,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Framed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.parent.remove_watcher(self.watcher);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Start cutting `cfg`'s picture out of `parent`'s.
pub fn start(cfg: &SourceConfig, parent_name: &str, parent: Arc<SourceSlot>, slot: Arc<SourceSlot>, shared: Arc<FramingShared>) -> Result<(Box<dyn Running>, String)> {
    let (w, h) = (cfg.width, cfg.height);
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = bounded::<VideoFrame>(3);
    let watcher = WATCHER_IDS.fetch_add(1, Ordering::Relaxed);
    parent.add_watcher(watcher, tx);

    // People are looked for on a thread of their own, so a slow detector
    // never holds pictures up.
    let detector: Option<Box<dyn Detector>> = match vision::people_detector() {
        Ok(d) => {
            *shared.problem.lock_ok() = None;
            Some(d)
        }
        Err(e) => {
            *shared.problem.lock_ok() = Some(format!("{e:#}"));
            None
        }
    };
    let (det_tx, det_rx) = bounded::<VideoFrame>(1);
    let (found_tx, found_rx) = bounded::<(Ns, Vec<Seen>, Option<Look>)>(4);
    if let Some(mut detector) = detector {
        let sh = shared.clone();
        std::thread::Builder::new().name(format!("find people {}", slot.index)).spawn(move || {
            let mut failed = false;
            for frame in det_rx.iter() {
                match detector.detect(&frame) {
                    Ok(found) => {
                        if failed {
                            failed = false;
                            *sh.problem.lock_ok() = None;
                        }
                        let seen = heads(&found, (frame.width as f32, frame.height as f32)).into_iter().map(|head| Seen { head, look: Look::of(&frame, head) }).collect();
                        let _ = found_tx.try_send((frame.pts, seen, Look::of_room(&frame)));
                    }
                    Err(e) => {
                        failed = true;
                        *sh.problem.lock_ok() = Some(format!("{e:#}"));
                    }
                }
            }
        })?;
    }

    let s2 = stop.clone();
    let initial = shared.cfg.lock_ok().clone();
    let count = |a: &AtomicU64| a.load(Ordering::Relaxed);
    let mut asked = (count(&shared.picks), count(&shared.renames));
    slot.named.store(initial.follow == FramingFollow::Everyone, Ordering::Relaxed);
    let problem = shared.problem.lock_ok().clone();
    let thread = std::thread::Builder::new().name(format!("auto-frame {}", slot.index)).spawn(move || {
        let mut framer: Option<Framer> = None;
        let mut applied = initial;
        let mut last_detect: Option<Ns> = None;
        while !s2.load(Ordering::Relaxed) {
            let mut frame = match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(f) => f,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            // Behind: skip to the newest picture.
            while let Ok(f) = rx.try_recv() {
                frame = f;
            }
            let fr = framer.get_or_insert_with(|| {
                let known = shared.memory.lock_ok().take().filter(|f| f.fresh(frame.pts));
                match known {
                    Some(mut f) => {
                        f.go_on(applied.clone(), (w, h));
                        f
                    }
                    None => Framer::new(applied.clone(), (frame.width, frame.height), (w, h)),
                }
            });
            fr.set_source_size((frame.width, frame.height));
            {
                let now = shared.cfg.lock_ok();
                if *now != applied {
                    applied = now.clone();
                    fr.set_config(applied.clone());
                }
            }
            if last_detect.is_none_or(|l| frame.pts - l >= DETECT_EVERY) && det_tx.try_send(frame.clone()).is_ok() {
                last_detect = Some(frame.pts);
            }
            fr.set_keep(shared.keep.load(Ordering::Relaxed));
            let now = (count(&shared.picks), count(&shared.renames));
            if now.0 != asked.0 {
                fr.pick_again();
            } else if now.1 != asked.1 {
                fr.named_again(frame.pts);
            }
            asked = now;
            while let Ok((t, seen, room)) = found_rx.try_recv() {
                fr.see(t, &seen, room);
                shared.people.store(fr.people(t) as u64, Ordering::Relaxed);
                *shared.memory.lock_ok() = Some(fr.clone());
            }
            let rect = fr.advance(frame.pts);
            // (Every picture: it may be a while since people were found.)
            slot.named.store(fr.named(frame.pts), Ordering::Relaxed);
            shared.ask_who.store(fr.ask_who(frame.pts), Ordering::Relaxed);
            slot.push(frame.crop_scaled(rect, w, h));
        }
    })?;
    let what = match problem {
        Some(p) => format!("whole picture of {parent_name} ({p})"),
        None => format!("close-up following people in {parent_name}"),
    };
    Ok((Box::new(Framed { stop, parent, watcher, thread: Some(thread) }), what))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn face(x: f32, y: f32, w: f32, h: f32) -> Detection {
        Detection { rect: [x, y, w, h], face: true, confidence: 0.9 }
    }

    const S: Ns = NS_PER_SEC;

    /// Run the framer at 30 fps for `secs`, observing `found` every 100 ms.
    fn run(f: &mut Framer, from: Ns, secs: f32, found: &[Detection]) -> [f32; 4] {
        let mut rect = [0.0; 4];
        let frames = (secs * 30.0) as i64;
        for k in 0..frames {
            let t = from + k * S / 30;
            if k % 3 == 0 {
                f.observe(t, found);
            }
            rect = f.advance(t);
        }
        rect
    }

    fn cfg(follow: FramingFollow, shot: FramingShot) -> FramingConfig {
        FramingConfig { follow, shot, ..Default::default() }
    }

    #[test]
    fn frames_a_close_up_with_headroom() {
        let mut f = Framer::new(cfg(FramingFollow::Everyone, FramingShot::CloseUp), (3840, 2160), (1920, 1080));
        // One face, 240 px tall, centred at (1500, 800).
        let r = run(&mut f, 0, 3.0, &[face(1380.0 / 3840.0, 680.0 / 2160.0, 240.0 / 3840.0, 240.0 / 2160.0)]);
        let (cx, h) = (r[0] + r[2] / 2.0, r[3]);
        assert!((cx - 1500.0).abs() < 10.0, "centred on the face: {r:?}");
        assert!((h - 3.2 * 240.0).abs() < 15.0, "head-and-shoulders height: {r:?}");
        assert!((r[2] / r[3] - 16.0 / 9.0).abs() < 0.01, "output shape: {r:?}");
        // Face in the upper part of the frame, with some room above.
        let face_cy = 800.0 - r[1];
        assert!(face_cy > 0.25 * h && face_cy < 0.42 * h, "eye line: {face_cy} of {h}");
    }

    #[test]
    fn respects_the_zoom_limit_and_the_picture_edges() {
        let mut f = Framer::new(cfg(FramingFollow::Everyone, FramingShot::CloseUp), (1920, 1080), (1920, 1080));
        // A small face near the top left corner.
        let r = run(&mut f, 0, 3.0, &[face(0.01, 0.01, 0.03, 0.05)]);
        assert!(r[3] >= 1080.0 / 1.5 - 1.0, "no more than 1.5x: {r:?}");
        assert!(r[0] >= 0.0 && r[1] >= 0.0 && r[0] + r[2] <= 1920.5 && r[1] + r[3] <= 1080.5, "inside: {r:?}");
    }

    #[test]
    fn follows_one_person_or_everyone() {
        let found = [face(0.25, 0.3, 0.05, 0.09), face(0.7, 0.32, 0.05, 0.09)];
        let mut left = Framer::new(cfg(FramingFollow::Left, FramingShot::CloseUp), (3840, 2160), (1920, 1080));
        let r = run(&mut left, 0, 3.0, &found);
        let cx = r[0] + r[2] / 2.0;
        assert!((cx - 0.275 * 3840.0).abs() < 20.0, "left person: {r:?}");
        let mut right = Framer::new(cfg(FramingFollow::Right, FramingShot::CloseUp), (3840, 2160), (1920, 1080));
        let r = run(&mut right, 0, 3.0, &found);
        assert!((r[0] + r[2] / 2.0 - 0.725 * 3840.0).abs() < 20.0, "right person: {r:?}");
        let mut all = Framer::new(cfg(FramingFollow::Everyone, FramingShot::CloseUp), (3840, 2160), (1920, 1080));
        let r = run(&mut all, 0, 3.0, &found);
        assert!(r[0] < 0.25 * 3840.0 && r[0] + r[2] > 0.75 * 3840.0, "both in: {r:?}");
    }

    #[test]
    fn moves_smoothly_and_goes_wide_when_everyone_leaves() {
        let mut f = Framer::new(cfg(FramingFollow::Everyone, FramingShot::CloseUp), (3840, 2160), (1920, 1080));
        let a = [face(0.2, 0.3, 0.05, 0.09)];
        run(&mut f, 0, 3.0, &a);
        // The person walks to the other side: the frame glides, no jumps.
        let b = [face(0.7, 0.3, 0.05, 0.09)];
        let mut last = f.advance(3 * S);
        let mut biggest_step = 0.0f32;
        // (The first person is remembered for a moment, in case they were
        // only hidden.)
        for k in 1..120 {
            let t = 3 * S + k * S / 30;
            if k % 3 == 0 {
                f.observe(t, &b);
            }
            let r = f.advance(t);
            biggest_step = biggest_step.max((r[0] - last[0]).abs());
            last = r;
        }
        let travel = (0.7 - 0.2) * 3840.0;
        assert!(biggest_step < travel / 8.0, "glides ({biggest_step} px in one frame)");
        assert!((last[0] + last[2] / 2.0 - 0.725 * 3840.0).abs() < 40.0, "arrives: {last:?}");
        // Nobody there for a while: back to the whole picture.
        let r = run(&mut f, 7 * S, 4.0, &[]);
        assert!((r[3] - 2160.0).abs() < 2.0 && r[0].abs() < 2.0, "wide: {r:?}");
    }

    /// A made-up scene for the tests of who's who: people walk about by a
    /// script, and are found 10 times a second (or not, when hidden).
    struct Stage {
        f: Framer,
        t: Ns,
        /// The widest jump of the shot from one picture to the next, in
        /// parts of the picture's width.
        jump: f32,
        last: Option<[f32; 4]>,
        /// What the whole picture looks like.
        room: Option<Look>,
    }

    const RED: [f32; 2] = [100.0, 190.0];
    const BLUE: [f32; 2] = [180.0, 100.0];

    /// Someone's clothes: a colour and how bright (0..8).
    fn clothes(colour: [f32; 2], bright: usize) -> Look {
        let mut light = [0.02; 8];
        light[bright] = 0.86;
        Look { clothes: true, light, colour }
    }

    impl Stage {
        fn named(&self) -> bool {
            self.f.named(self.t)
        }

        fn new(follow: FramingFollow) -> Stage {
            Stage { f: Framer::new(cfg(follow, FramingShot::CloseUp), (3840, 2160), (1920, 1080)), t: 0, jump: 0.0, last: None, room: None }
        }

        /// Run for `secs`; `at(s)` gives everyone's head centre across the
        /// picture (0..1) and look, after `s` seconds of it. Returns where
        /// the shot is (centre across, 0..1) and how much of the height it shows.
        fn run(&mut self, secs: f32, at: impl Fn(f32) -> Vec<(f32, Option<Look>)>) -> (f32, f32) {
            self.check(secs, at, |_, _, _| ())
        }

        /// The same, looking at every picture: `ok(where, how much, named)`.
        fn check(&mut self, secs: f32, at: impl Fn(f32) -> Vec<(f32, Option<Look>)>, ok: impl Fn(f32, f32, bool)) -> (f32, f32) {
            let from = self.t;
            let mut r = [0.0; 4];
            for k in 0..(secs * 30.0) as i64 {
                self.t = from + k * S / 30;
                let s = k as f32 / 30.0;
                if k % 3 == 0 {
                    // (A detector's jitter: a few pixels.)
                    let j = |i: usize| (((k * 7 + i as i64 * 13) % 9) - 4) as f32;
                    let seen: Vec<Seen> = at(s).into_iter().enumerate().map(|(i, (x, look))| Seen { head: [x * 3840.0 - 100.0 + j(i), 700.0 + j(i + 3), 200.0, 260.0], look }).collect();
                    self.f.see(self.t, &seen, self.room);
                }
                r = self.f.advance(self.t);
                if let Some(l) = self.last {
                    self.jump = self.jump.max((r[0] + r[2] / 2.0 - l[0] - l[2] / 2.0).abs() / 3840.0);
                }
                self.last = Some(r);
                ok((r[0] + r[2] / 2.0) / 3840.0, r[3] / 2160.0, self.named());
            }
            self.t = from + (secs * 30.0) as i64 * S / 30;
            ((r[0] + r[2] / 2.0) / 3840.0, r[3] / 2160.0)
        }

        /// Opened again, `secs` later.
        fn reopen(&mut self, secs: f32) {
            self.t += (secs * 1e9) as Ns;
            let mut f = self.f.clone();
            assert!(f.fresh(self.t));
            f.go_on(f.cfg.clone(), (1920, 1080));
            self.f = f;
        }
    }

    fn walk(from: f32, to: f32, secs: f32, s: f32) -> f32 {
        from + (to - from) * (s / secs).clamp(0.0, 1.0)
    }

    /// The owner's set-up: one camera on two people, a close-up of each. The
    /// one on the left leaves: their close-up holds, then widens, and never
    /// goes to the other one (audit B6). Both when dressed alike and not.
    #[test]
    fn a_close_up_never_moves_to_the_other_person() {
        let (red, blue) = (clothes(RED, 2), clothes(BLUE, 5));
        for (maya, ben) in [(Some(red), Some(blue)), (Some(red), Some(red)), (None, None)] {
            for on_air in [false, true] {
                let (mut left, mut right) = (Stage::new(FramingFollow::Left), Stage::new(FramingFollow::Right));
                let both = |_: f32| vec![(0.3, maya), (0.7, ben)];
                assert!((left.run(3.0, both).0 - 0.3).abs() < 0.02);
                assert!((right.run(3.0, both).0 - 0.7).abs() < 0.02);
                assert!(left.named() && right.named());
                left.f.set_keep(on_air);
                right.f.set_keep(on_air);
                // Maya turns away for two seconds: the shot stays on her.
                let ben_only = |_: f32| vec![(0.7, ben)];
                left.jump = 0.0;
                let (x, _) = left.run(2.0, ben_only);
                assert!((x - 0.3).abs() < 0.02 && left.jump < 0.001 && left.named(), "holds still: {x}");
                // She's really gone: the whole picture, with no name on it.
                let (x, h) = left.run(20.0, ben_only);
                assert!((x - 0.5).abs() < 0.02 && h > 0.98, "widens: {x} {h}");
                assert!(!left.named(), "nobody's named");
                let (x, _) = right.run(22.0, ben_only);
                assert!((x - 0.7).abs() < 0.02 && right.named(), "his is as it was");
                // Back in her seat: her close-up again.
                let (x, h) = left.run(4.0, both);
                assert!((x - 0.3).abs() < 0.02 && h < 0.6 && left.named(), "{x} {h}");
            }
        }
    }

    /// Two people walk past each other and swap seats: each close-up goes
    /// with its own person once it's been on air.
    #[test]
    fn a_close_up_goes_with_its_person_when_two_cross() {
        let (maya, ben) = (Some(clothes(RED, 2)), Some(clothes(BLUE, 5)));
        for hidden in [0.0, 0.4] {
            let mut s = Stage::new(FramingFollow::Left);
            s.run(3.0, |_| vec![(0.3, maya), (0.7, ben)]);
            s.f.set_keep(true);
            let (x, _) = s.run(8.0, |t| {
                let (m, b) = (walk(0.3, 0.7, 3.0, t), walk(0.7, 0.3, 3.0, t));
                // Maya passes behind Ben: for a while only he is found.
                if (t - 1.5).abs() < hidden { vec![(b, ben)] } else { vec![(b, ben), (m, maya)] }
            });
            assert!((x - 0.7).abs() < 0.04, "with Maya, on the right now: {x} (hidden {hidden})");
            assert!(s.named());
            assert!(s.jump < 0.05, "glides: {}", s.jump);
        }
    }

    /// Dressed alike, they can't be told apart after they've been behind
    /// each other: the shot doesn't guess, and nobody is named, until someone
    /// says who it is.
    #[test]
    fn two_who_look_alike_arent_guessed_at() {
        let same = Some(clothes(RED, 2));
        let mut s = Stage::new(FramingFollow::Left);
        s.run(3.0, |_| vec![(0.3, same), (0.7, same)]);
        s.f.set_keep(true);
        // They meet in the middle, one behind the other, and part a little.
        s.run(4.0, |t| {
            let (m, b) = (walk(0.3, 0.5, 1.5, t), walk(0.7, 0.51, 1.5, t));
            if t > 1.6 && t < 3.0 { vec![(b, same)] } else { vec![(m, same), (b, same)] }
        });
        s.run(4.0, |_| vec![(0.45, same), (0.56, same)]);
        assert!(!s.named(), "nobody's named while it can't tell");
        // Back to their seats: of whoever sits in hers, but who that is only
        // someone who knows them can say.
        let (x, _) = s.run(6.0, |t| vec![(walk(0.45, 0.3, 1.5, t), same), (walk(0.56, 0.7, 1.5, t), same)]);
        assert!((x - 0.3).abs() < 0.04 && !s.named() && s.f.ask_who(s.t), "{x}");
        s.f.named_again(s.t);
        s.run(1.0, |_| vec![(0.3, same), (0.7, same)]);
        assert!(s.named() && !s.f.ask_who(s.t), "now it knows");
    }

    /// Maya walks out just as Ben comes in at the same side of the picture.
    #[test]
    fn someone_coming_in_as_another_goes_out_isnt_them() {
        for (maya, ben) in [(clothes(RED, 2), clothes(BLUE, 5)), (clothes(RED, 2), clothes(RED, 2))] {
            let (maya, ben) = (Some(maya), Some(ben));
            let mut s = Stage::new(FramingFollow::Left);
            s.run(3.0, |_| vec![(0.3, maya), (0.7, ben)]);
            s.f.set_keep(true);
            s.run(3.0, |t| vec![(0.3, maya), (walk(0.7, 1.1, 1.5, t), ben)].into_iter().filter(|p| p.0 < 1.0).collect());
            s.run(2.0, |t| vec![(walk(0.3, 1.0, 2.0, t), maya)]);
            s.run(0.6, |_| vec![]);
            assert!(!s.named(), "she's gone: no name on an empty shot");
            s.run(1.5, |t| vec![(walk(1.0, 0.7, 1.5, t), ben)]);
            s.run(3.0, |_| vec![(0.7, ben)]);
            assert!(!s.named(), "Ben isn't given Maya's name");
            let (x, _) = s.run(6.0, |t| vec![(walk(1.0, 0.3, 2.0, t), maya), (0.7, ben)]);
            // (Dressed alike, they may have changed seats out there.)
            assert!((x - 0.3).abs() < 0.04 && s.named() == (maya != ben), "Maya's back: {x}");
        }
    }

    /// Someone leans across, or walks past behind: the shot stays.
    #[test]
    fn someone_passing_by_doesnt_take_the_shot() {
        let (maya, ben, zoe) = (Some(clothes(RED, 2)), Some(clothes(BLUE, 5)), Some(clothes([128.0, 128.0], 6)));
        for follow in [FramingFollow::Left, FramingFollow::Largest] {
            for on_air in [false, true] {
                let mut s = Stage::new(follow);
                s.run(3.0, |_| vec![(0.3, maya)]);
                s.f.set_keep(on_air);
                s.jump = 0.0;
                let (x, _) = s.run(6.0, |t| {
                    let z = walk(-0.02, 1.1, 5.0, t);
                    // In front of Maya for a moment.
                    if (z - 0.3).abs() < 0.03 { vec![(z, zoe)] } else if z < 1.0 { vec![(0.3, maya), (z, zoe)] } else { vec![(0.3, maya)] }
                });
                assert!((x - 0.3).abs() < 0.02 && s.jump < 0.01, "{follow:?}: {x}, {}", s.jump);
                assert!(s.named());
                let (x, _) = s.run(4.0, |t| vec![(0.3, maya), (walk(0.7, 0.42, 1.0, t), ben)]);
                assert!((x - 0.3).abs() < 0.02, "Ben leans in: {x}");
            }
        }
    }

    /// Before the show people are still finding their seats: the person on
    /// the left is whoever ends up there. On air it stays with its person.
    #[test]
    fn seats_count_until_its_been_on_air() {
        let (maya, ben) = (Some(clothes(RED, 2)), Some(clothes(BLUE, 5)));
        for on_air in [false, true] {
            let mut s = Stage::new(FramingFollow::Left);
            // Ben's there first, on the right: followed (nobody else is), not named.
            let (x, _) = s.run(3.0, |_| vec![(0.7, ben)]);
            assert!((x - 0.7).abs() < 0.02 && !s.named(), "{x}");
            let (x, _) = s.run(5.0, |_| vec![(0.7, ben), (0.3, maya)]);
            assert!((x - 0.3).abs() < 0.02 && s.named(), "Maya's on the left: {x}");
            // They swap, well apart (in view all the time).
            s.f.set_keep(on_air);
            s.run(3.0, |t| vec![(walk(0.7, 0.45, 1.0, t).min(0.7), ben), (0.3, maya)]);
            s.run(4.0, |t| vec![(walk(0.45, 0.1, 3.0, t), ben), (walk(0.3, 0.8, 3.0, t), maya)]);
            let (x, _) = s.run(9.0, |_| vec![(0.1, ben), (0.8, maya)]);
            let at = if on_air { 0.8 } else { 0.17 };
            assert!((x - at).abs() < 0.03, "on air {on_air}: {x}");
        }
    }

    /// Someone new sits down where the person was: followed, but not under
    /// the old name unless they look like the same person. A new name says
    /// who it is.
    #[test]
    fn a_new_person_in_the_seat_isnt_given_the_old_name() {
        let (maya, ben, zoe) = (Some(clothes(RED, 2)), Some(clothes(BLUE, 5)), Some(clothes([128.0, 128.0], 7)));
        let mut s = Stage::new(FramingFollow::Left);
        s.run(3.0, |_| vec![(0.3, maya), (0.7, ben)]);
        s.f.set_keep(true);
        s.run(10.0, |_| vec![(0.7, ben)]);
        let (x, _) = s.run(8.0, |t| vec![(walk(0.0, 0.3, 1.5, t), zoe), (0.7, ben)]);
        assert!((x - 0.3).abs() < 0.02, "Zoe's followed: {x}");
        assert!(!s.named(), "but she isn't Maya");
        s.f.named_again(s.t);
        s.run(1.0, |_| vec![(0.3, zoe), (0.7, ben)]);
        assert!(s.named(), "once she's been named");
        // Maya comes back, on the far side: the close-up is Zoe's now.
        let (x, _) = s.run(6.0, |_| vec![(0.3, zoe), (0.7, ben), (0.9, maya)]);
        assert!((x - 0.3).abs() < 0.02 && s.named());
    }

    /// Both take a break, dressed alike. Ben comes back first, through the
    /// door behind, and stands about before he sits down: Maya's close-up isn't his, nor her name.
    #[test]
    fn someone_who_isnt_in_the_seat_doesnt_take_the_close_up() {
        for alike in [true, false] {
            let maya = Some(clothes(RED, 2));
            let ben = if alike { maya } else { Some(clothes(BLUE, 5)) };
            let (mut left, mut right) = (Stage::new(FramingFollow::Left), Stage::new(FramingFollow::Right));
            for s in [&mut left, &mut right] {
                s.run(3.0, |_| vec![(0.3, maya), (0.7, ben)]);
                s.f.set_keep(true);
                s.run(3.0, |t| vec![(walk(0.3, -0.1, 2.0, t), maya), (0.7, ben)].into_iter().filter(|p| p.0 > 0.0).collect());
                s.run(3.0, |t| vec![(walk(0.7, 1.1, 2.0, t), ben)].into_iter().filter(|p| p.0 < 1.0).collect());
                s.run(20.0, |_| vec![]);
            }
            let ben_back = |t: f32| vec![(if t < 6.0 { walk(0.48, 0.52, 2.0, t) } else { walk(0.52, 0.7, 1.0, t - 6.0) }, ben)];
            left.check(12.0, ben_back, |x, h, named| assert!(!named && h > 0.9, "alike {alike}: Ben stays Ben: {x} {h} {named}"));
            let (x, _) = right.run(12.0, ben_back);
            assert!((x - 0.7).abs() < 0.04 && right.named() != alike, "his own close-up: {x}");
            let (x, h) = left.run(6.0, |t| vec![(walk(0.0, 0.3, 1.5, t), maya), (0.7, ben)]);
            assert!((x - 0.3).abs() < 0.04 && h < 0.6, "alike {alike}: Maya's back: {x}");
            // Dressed alike, only someone who knows them can say who it is.
            assert_eq!(left.named(), !alike);
            assert_eq!(left.f.ask_who(left.t), alike);
            left.f.pick_again();
            let (x, _) = left.run(3.0, |_| vec![(0.3, maya), (0.7, ben)]);
            assert!((x - 0.3).abs() < 0.04 && left.named() && !left.f.ask_who(left.t), "chosen again: {x}");
        }
    }

    /// Maya holds her notes up in front of her, or takes her jacket off: she's
    /// still in her seat, so the picture stays on her. Only the name goes.
    #[test]
    fn someone_whose_clothes_change_in_their_seat_keeps_the_picture() {
        let (maya, ben, notes) = (Some(clothes(RED, 2)), Some(clothes(BLUE, 5)), Some(clothes([128.0, 128.0], 7)));
        let mut s = Stage::new(FramingFollow::Left);
        s.run(3.0, |_| vec![(0.3, maya), (0.7, ben)]);
        s.f.set_keep(true);
        s.run(5.0, |_| vec![(0.3, maya), (0.7, ben)]);
        s.check(20.0, |_| vec![(0.3, notes), (0.7, ben)], |x, h, _| assert!((x - 0.3).abs() < 0.03 && h < 0.6, "stays on her: {x} {h}"));
        assert!(!s.named() && s.f.ask_who(s.t), "but it may be someone else");
        let (x, _) = s.run(3.0, |_| vec![(0.3, maya), (0.7, ben)]);
        assert!((x - 0.3).abs() < 0.03 && s.named(), "the notes are down: {x}");
    }

    /// Maya's back in her seat, but her chair isn't quite where it was.
    #[test]
    fn someone_back_a_little_beside_their_place_is_known_again() {
        let (maya, ben) = (Some(clothes(RED, 2)), Some(clothes(BLUE, 5)));
        for off in [-2.2, 1.3, 1.7, 2.2f32] {
            let at = 0.3 + off * 200.0 / 3840.0;
            let mut s = Stage::new(FramingFollow::Left);
            s.run(3.0, |_| vec![(0.3, maya), (0.7, ben)]);
            s.f.set_keep(true);
            s.run(20.0, |_| vec![(0.7, ben)]);
            let (x, h) = s.run(6.0, |_| vec![(at, maya), (0.7, ben)]);
            assert!((x - at).abs() < 0.03 && h < 0.6 && s.named(), "{off} head widths: {x} {h} {}", s.named());
        }
        // Dressed alike, with Ben still out: the picture, not the name.
        let mut s = Stage::new(FramingFollow::Left);
        s.run(3.0, |_| vec![(0.3, maya), (0.7, maya)]);
        s.f.set_keep(true);
        s.run(1.0, |_| vec![(0.3, maya), (0.7, maya)]);
        s.run(20.0, |_| vec![]);
        let at = 0.3 + 1.7 * 200.0 / 3840.0;
        let (x, h) = s.run(6.0, |_| vec![(at, maya)]);
        assert!((x - at).abs() < 0.03 && h < 0.6 && !s.named() && s.f.ask_who(s.t), "alike: {x} {h}");
    }

    /// Someone walked past earlier. Later Maya looks down for a while, and
    /// comes up with her notes in front of her: she's taken for them. With the
    /// notes down she still gets the picture, and the tile asks who it is.
    #[test]
    fn someone_taken_for_a_passer_by_is_still_followed() {
        let (maya, ben, runner) = (Some(clothes(RED, 2)), Some(clothes(BLUE, 5)), Some(clothes([128.0, 128.0], 7)));
        let mut s = Stage::new(FramingFollow::Left);
        s.run(3.0, |_| vec![(0.3, maya), (0.7, ben)]);
        s.f.set_keep(true);
        s.run(4.0, |t| vec![(0.3, maya), (0.7, ben), (if t < 2.0 { walk(0.0, 0.12, 2.0, t) } else { walk(0.12, 0.0, 2.0, t - 2.0) }, runner)]);
        s.run(5.0, |_| vec![(0.3, maya), (0.7, ben)]);
        s.run(4.0, |_| vec![(0.7, ben)]);
        let known = s.f.people.len();
        s.check(2.0, |_| vec![(0.3, runner), (0.7, ben)], |_, _, named| assert!(!named));
        assert_eq!(s.f.people.len(), known, "taken for the one who walked past");
        let (x, h) = s.check(10.0, |_| vec![(0.3, maya), (0.7, ben)], |_, _, named| assert!(!named));
        assert!((x - 0.3).abs() < 0.03 && h < 0.6, "followed: {x} {h}");
        assert!(s.f.ask_who(s.t), "and the tile asks");
    }

    /// Dressed alike, and Maya's out. Ben looks down for a while, so it isn't
    /// sure of him any more, then leans over to where she sits: her close-up
    /// still isn't his.
    #[test]
    fn someone_leaning_over_doesnt_take_the_close_up() {
        let same = Some(clothes(RED, 2));
        let mut s = Stage::new(FramingFollow::Left);
        s.run(3.0, |_| vec![(0.3, same), (0.7, same)]);
        s.f.set_keep(true);
        s.run(3.0, |_| vec![(0.3, same), (0.7, same)]);
        s.run(10.0, |t| vec![(walk(0.3, -0.1, 2.0, t), same), (0.7, same)].into_iter().filter(|p| p.0 > 0.0).collect());
        s.run(4.0, |_| vec![]);
        s.run(2.0, |_| vec![(0.7, same)]);
        assert!(s.f.people.iter().any(|p| p.here(s.t) && p.guessed), "not sure of him");
        s.check(14.0, |t| vec![(if t < 7.0 { walk(0.7, 0.36, 1.5, t) } else { walk(0.36, 0.7, 1.5, t - 7.0) }, same)], |x, h, _| assert!((x - 0.5).abs() < 0.03 && h > 0.95, "{x} {h}"));
    }

    /// The lights go down: Maya's grey top is now as dark as Ben's was, and
    /// he's missed in one picture.
    #[test]
    fn the_lights_changing_doesnt_make_one_the_other() {
        let grey = [128.0, 128.0];
        let (maya, ben) = (clothes(grey, 5), clothes(grey, 2));
        let (maya_dark, ben_dark) = (clothes(grey, 2), clothes(grey, 0));
        for whole_picture in [true, false] {
            for (follow, own) in [(FramingFollow::Left, 0.3), (FramingFollow::Right, 0.7)] {
                let mut s = Stage::new(follow);
                s.room = whole_picture.then_some(clothes(grey, 4));
                s.run(4.0, |_| vec![(0.3, Some(maya)), (0.7, Some(ben))]);
                s.f.set_keep(true);
                s.run(1.0, |_| vec![(0.3, Some(maya)), (0.7, Some(ben))]);
                s.room = whole_picture.then_some(clothes(grey, 1));
                s.check(20.0, |t| if (0.75..0.85).contains(&t) { vec![(0.3, Some(maya_dark))] } else { vec![(0.3, Some(maya_dark)), (0.7, Some(ben_dark))] }, |x, h, _| assert!((x - own).abs() < 0.03 && h < 0.6, "{follow:?}: {x} {h}"));
                assert!(s.named(), "{follow:?}: used to the dark");
            }
        }
    }

    /// Two meet, and one is hidden behind the other: nobody's named until
    /// it's clear who is who.
    #[test]
    fn the_name_goes_as_soon_as_two_meet() {
        let (maya, ben) = (Some(clothes(RED, 2)), Some(clothes(BLUE, 5)));
        let mut s = Stage::new(FramingFollow::Left);
        s.run(3.0, |_| vec![(0.3, maya), (0.7, ben)]);
        s.f.set_keep(true);
        s.run(1.0, |t| vec![(0.3, maya), (walk(0.7, 0.36, 1.0, t), ben)]);
        // Ben in front of Maya.
        s.check(1.4, |_| vec![(0.31, ben)], |_, _, named| assert!(!named, "that's Ben"));
        let (x, _) = s.run(4.0, |t| vec![(0.3, maya), (walk(0.31, 0.7, 1.0, t), ben)]);
        assert!((x - 0.3).abs() < 0.03 && s.named(), "parted: {x}");
    }

    /// They've changed places on air, then the close-up is opened again (its
    /// size was changed, say) and only Ben is found at first.
    #[test]
    fn a_close_up_opened_again_goes_on_with_its_person() {
        let (maya, ben) = (Some(clothes(RED, 2)), Some(clothes(BLUE, 5)));
        let mut s = Stage::new(FramingFollow::Left);
        s.run(3.0, |_| vec![(0.3, maya), (0.7, ben)]);
        s.f.set_keep(true);
        s.run(5.0, |t| vec![(walk(0.3, 0.7, 3.0, t), maya), (walk(0.7, 0.3, 3.0, t), ben)]);
        s.reopen(5.0);
        s.check(0.3, |_| vec![(0.3, ben)], |x, _, named| assert!(!named && x > 0.5, "not Ben: {x}"));
        let (x, _) = s.run(4.0, |_| vec![(0.3, ben), (0.7, maya)]);
        assert!((x - 0.7).abs() < 0.04 && s.named(), "Maya, where she sits now: {x}");
    }

    /// Made again from the same camera, it knows who it knew, and that it's on air.
    #[test]
    fn a_close_up_made_again_is_told_who_is_who() {
        let mut s = Stage::new(FramingFollow::Left);
        s.run(3.0, |_| vec![(0.3, Some(clothes(RED, 2)))]);
        let old = FramingShared::new(&s.f.cfg);
        old.keep.store(true, Ordering::Relaxed);
        *old.memory.lock_ok() = Some(s.f.clone());
        let new = FramingShared::carry_on(&cfg(FramingFollow::Left, FramingShot::Wide), &old);
        assert!(new.keep.load(Ordering::Relaxed) && new.cfg.lock_ok().shot == FramingShot::Wide);
        let known = new.memory.lock_ok().clone().unwrap();
        assert!(known.people.len() == 1 && known.subject.is_some());
        assert!(known.fresh(s.t + 60 * S) && !known.fresh(s.t + 20 * 60 * S), "for fifteen minutes");
    }

    /// The first picture misses one of the two on the left: the close-up
    /// isn't stuck with the other.
    #[test]
    fn the_first_picture_doesnt_decide() {
        let (maya, ben) = (Some(clothes(RED, 2)), Some(clothes(BLUE, 5)));
        let mut s = Stage::new(FramingFollow::Left);
        s.f.set_keep(true);
        s.check(0.3, |_| vec![(0.4, ben)], |_, _, named| assert!(!named));
        let (x, _) = s.run(4.0, |_| vec![(0.4, ben), (0.15, maya)]);
        assert!((x - 0.19).abs() < 0.04 && s.named(), "{x}");
    }

    /// Ben's alone when "the person on the left" goes on air. Maya sits down
    /// to his left: it stays on him, but he isn't named after her.
    #[test]
    fn picked_with_nobody_else_there_isnt_sure_for_long() {
        let (maya, ben) = (Some(clothes(RED, 2)), Some(clothes(BLUE, 5)));
        let mut s = Stage::new(FramingFollow::Left);
        s.run(4.0, |_| vec![(0.45, ben)]);
        s.f.set_keep(true);
        s.run(1.0, |_| vec![(0.45, ben)]);
        s.run(5.0, |t| vec![(0.45, ben), (walk(0.0, 0.2, 1.0, t), maya)]);
        let (x, _) = s.run(10.0, |_| vec![(0.45, ben), (0.2, maya)]);
        assert!((x - 0.45).abs() < 0.03 && !s.named() && s.f.ask_who(s.t), "{x}");
        s.f.pick_again();
        let (x, _) = s.run(5.0, |_| vec![(0.45, ben), (0.2, maya)]);
        assert!((x - 0.2).abs() < 0.03 && s.named(), "chosen again: {x}");
    }

    /// Dressed alike, both gone for a while, and one sits down next to where
    /// Maya sat: sitting still for long doesn't make it her.
    #[test]
    fn a_guess_stays_a_guess() {
        let same = Some(clothes(RED, 2));
        let mut s = Stage::new(FramingFollow::Left);
        s.run(3.0, |_| vec![(0.3, same), (0.7, same)]);
        s.f.set_keep(true);
        s.run(1.0, |_| vec![(0.3, same), (0.7, same)]);
        s.run(20.0, |_| vec![]);
        s.check(60.0, |_| vec![(0.385, same)], |_, _, named| assert!(!named));
    }

    /// Finding people stops working: the name goes.
    #[test]
    fn no_name_when_nobody_has_been_looked_for() {
        let maya = Some(clothes(RED, 2));
        let mut s = Stage::new(FramingFollow::Left);
        s.run(3.0, |_| vec![(0.3, maya)]);
        assert!(s.named());
        s.t += S;
        assert!(s.named(), "a slow moment");
        s.t += S;
        assert!(!s.named());
    }

    /// They changed chairs just before the show, and never sit quite still:
    /// it's of whoever is on the left as it goes on air.
    #[test]
    fn changed_seats_just_before_going_on_air() {
        let (maya, ben) = (Some(clothes(RED, 2)), Some(clothes(BLUE, 5)));
        let mut s = Stage::new(FramingFollow::Left);
        s.run(10.0, |_| vec![(0.3, ben), (0.7, maya)]);
        s.run(3.0, |t| vec![(walk(0.3, 0.7, 2.0, t), ben), (walk(0.7, 0.3, 2.0, t), maya)]);
        let fidget = |t: f32| (t * 6.0).sin() * 0.012;
        s.run(3.0, |t| vec![(0.7 + fidget(t), ben), (0.3 + fidget(t), maya)]);
        s.f.set_keep(true);
        let (x, _) = s.run(6.0, |t| vec![(0.7 + fidget(t), ben), (0.3 + fidget(t), maya)]);
        assert!((x - 0.3).abs() < 0.04 && s.named(), "{x}");
    }

    /// The camera comes back at another size: the same people, larger.
    #[test]
    fn a_camera_back_at_another_size_shows_the_same_people() {
        let (maya, ben) = (Some(clothes(RED, 2)), Some(clothes(BLUE, 5)));
        let mut s = Stage::new(FramingFollow::Left);
        s.f.set_source_size((1920, 1080));
        let half = |all: Vec<(f32, Option<Look>)>| all.into_iter().map(|(x, look)| Seen { head: [x * 1920.0 - 50.0, 350.0, 100.0, 130.0], look }).collect::<Vec<_>>();
        for k in 0..90 {
            s.t = k * S / 10;
            let x = |a: f32, b: f32| walk(a, b, 3.0, k as f32 / 10.0 - 4.0);
            s.f.set_keep(k > 35);
            s.f.see(s.t, &half(vec![(x(0.3, 0.7), maya), (x(0.7, 0.3), ben)]), None);
            s.f.advance(s.t);
        }
        assert!(s.named());
        s.f.set_source_size((3840, 2160));
        s.last = None;
        s.t += 2 * S;
        let (x, _) = s.run(3.0, |_| vec![(0.3, ben), (0.7, maya)]);
        assert!((x - 0.7).abs() < 0.03 && s.named(), "Maya, on the right now: {x}");
    }

    /// Sixty made-up shows of three minutes in which two people keep looking
    /// away, leaving, coming back, leaning over and walking past each other,
    /// far more than in a real one: hardly ever the wrong person under a name.
    #[test]
    fn hours_of_two_people_who_wont_sit_still() {
        fn random(s: &mut u64) -> f32 {
            *s ^= *s << 13;
            *s ^= *s >> 7;
            *s ^= *s << 17;
            (*s % 100_000) as f32 / 100_000.0
        }
        for alike in [false, true] {
            let (mut wrong, mut right, mut total) = (0, 0, 0);
            for show in 1..=60u64 {
                let mut r = show * 7919 + 13;
                let mut s = Stage::new(FramingFollow::Left);
                let looks = [clothes(RED, 2), if alike { clothes(RED, 2) } else { clothes(BLUE, 5) }];
                let homes = [0.3f32, 0.7];
                let (mut at, mut to) = (homes, homes);
                // Seconds left of looking away, and of being somewhere else.
                let (mut hidden, mut away) = ([0.0f32; 2], [0.0f32; 2]);
                for k in 0..1800 {
                    for p in (0..2).filter(|_| k > 30) {
                        if away[p] <= 0.0 && random(&mut r) < 0.004 {
                            hidden[p] = 0.3 + random(&mut r) * 6.0;
                        }
                        let near_side = [-0.1, 1.1];
                        for (chance, there, least, more) in [(0.002, near_side[p], 8.0, 20.0), (0.002, near_side[1 - p], 8.0, 20.0), (0.004, homes[1 - p] + (homes[p] - homes[1 - p]) * 0.15, 3.0, 3.0)] {
                            if away[p] <= 0.0 && random(&mut r) < chance {
                                (to[p], away[p]) = (there, least + random(&mut r) * more);
                            }
                        }
                        hidden[p] -= 0.1;
                        if away[p] > 0.0 {
                            away[p] -= 0.1;
                            if away[p] <= 0.0 {
                                to[p] = homes[p];
                            }
                        }
                        at[p] += (to[p] - at[p]).clamp(-0.025, 0.025);
                    }
                    let mut seen: Vec<(usize, Seen)> = Vec::new();
                    for p in 0..2 {
                        let behind = p == 0 && (at[0] - at[1]).abs() < 0.035 && hidden[1] <= 0.0;
                        if hidden[p] > 0.0 || !(0.0..=1.0).contains(&at[p]) || behind || random(&mut r) < 0.03 {
                            continue;
                        }
                        let mut j = |by: f32| (random(&mut r) - 0.5) * by;
                        let mut look = looks[p];
                        look.colour = look.colour.map(|c| c + j(16.0));
                        seen.push((p, Seen { head: [at[p] * 3840.0 - 100.0 + j(16.0), 700.0 + j(16.0), 200.0 + j(16.0), 260.0 + j(16.0)], look: Some(look) }));
                    }
                    if random(&mut r) < 0.5 {
                        seen.reverse();
                    }
                    s.t = k as i64 * S / 10;
                    s.f.set_keep(k > 40);
                    s.f.see(s.t, &seen.iter().map(|s| s.1).collect::<Vec<_>>(), None);
                    let mut shot = [0.0; 4];
                    for q in 0..3 {
                        shot = s.f.advance(s.t + q * S / 30);
                    }
                    let x = (shot[0] + shot[2] / 2.0) / 3840.0;
                    let of = |p: usize| (at[p] - x).abs() < 0.08 && shot[3] < 2000.0 && seen.iter().any(|s| s.0 == p);
                    total += 1;
                    wrong += (s.named() && of(1) && !of(0)) as u32;
                    right += (s.named() && of(0)) as u32;
                }
            }
            let part = |n: u32| n as f32 / total as f32;
            assert!(part(wrong) < 0.0005, "alike {alike}: the wrong one named {:.3}% of the time", part(wrong) * 100.0);
            assert!(alike || part(right) > 0.3, "she's named {:.0}% of the time", part(right) * 100.0);
        }
    }

    /// Looks are measured from the picture: the same person a moment later
    /// is alike, the two test people aren't.
    #[test]
    fn people_look_like_themselves() {
        use crate::media::testsrc::{people_at, TestPattern};
        let look = |secs: f64, who: usize| {
            let mut tp = TestPattern::new("people", 1280, 720);
            let img = tp.render((secs * 1e9) as Ns, 30);
            let frame = VideoFrame::new_nv12(1280, 720, 0, img.y, img.uv, 0);
            let (cx, cy, r) = people_at(secs, 1280, 720)[who];
            Look::of(&frame, [(cx - r) as f32, (cy - r * 1.2) as f32, r as f32 * 2.0, r as f32 * 2.4])
        };
        let (a, b, c) = (look(1.0, 0), look(3.5, 0), look(1.0, 1));
        assert!(Look::apart(a, b).unwrap() < 0.2, "{a:?} {b:?}");
        assert!(Look::apart(a, c).unwrap() > 0.5, "{a:?} {c:?}");
        assert!(Look::apart(a, None).is_none());
    }

    #[test]
    fn ignores_small_moves() {
        let mut f = Framer::new(cfg(FramingFollow::Everyone, FramingShot::CloseUp), (3840, 2160), (1920, 1080));
        let r1 = run(&mut f, 0, 3.0, &[face(0.4, 0.3, 0.05, 0.09)]);
        let r2 = run(&mut f, 3 * S, 2.0, &[face(0.402, 0.302, 0.05, 0.09)]);
        assert!((r1[0] - r2[0]).abs() < 0.5 && (r1[1] - r2[1]).abs() < 0.5, "steady: {r1:?} {r2:?}");
    }

    #[test]
    fn upper_bodies_stand_in_for_hidden_faces() {
        let body = Detection { rect: [0.5, 0.2, 0.2, 0.5], face: false, confidence: 0.8 };
        let h = heads(&[body], (1000.0, 1000.0));
        assert_eq!(h.len(), 1);
        assert!((h[0][0] + h[0][2] / 2.0 - 600.0).abs() < 1.0);
        // A body with its face found is the same person.
        let h = heads(&[body, face(0.57, 0.22, 0.06, 0.08)], (1000.0, 1000.0));
        assert_eq!(h.len(), 1);
    }

    #[test]
    fn crop_scaled_cuts_the_right_part() {
        // Left half dark, right half bright.
        let (w, h) = (64usize, 32usize);
        let y: Vec<u8> = (0..w * h).map(|i| if i % w < w / 2 { 30 } else { 200 }).collect();
        let frame = VideoFrame::new_nv12(w as u32, h as u32, 0, y, vec![128; w * h / 2], 0);
        let right = frame.crop_scaled([32.0, 0.0, 32.0, 32.0], 16, 16);
        let left = frame.crop_scaled([0.0, 0.0, 32.0, 32.0], 16, 16);
        right.pixels.with_planes(|p| assert!(p.y.iter().all(|&v| v == 200)));
        left.pixels.with_planes(|p| assert!(p.y.iter().all(|&v| v == 30)));
        // Large pictures (several threads) match small ones.
        let big = VideoFrame::new_nv12(1280, 720, 0, (0..1280 * 720).map(|i| (i % 1280 / 5) as u8).collect(), vec![128; 1280 * 360], 0);
        let out = big.crop_scaled([640.0, 0.0, 640.0, 360.0], 1280, 720);
        out.pixels.with_planes(|p| {
            assert_eq!(p.y[0], 128);
            assert_eq!(p.y[719 * 1280 + 1279], 255);
        });
    }
}

#[cfg(test)]
mod people_tests {
    use crate::media::testsrc::TestPattern;
    use crate::media::VideoFrame;
    use crate::platform::vision::{Detector, TestDetector};

    #[test]
    fn test_detector_finds_the_test_people() {
        let mut tp = TestPattern::new("people", 1280, 720);
        let img = tp.render(1_000_000_000, 30);
        let frame = VideoFrame::new_nv12(1280, 720, 0, img.y, img.uv, 0);
        let found = TestDetector.detect(&frame).unwrap();
        assert_eq!(found.len(), 2, "{found:?}");
    }
}
