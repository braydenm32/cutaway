//! The graphics layer: logos, watermarks, name titles, clocks, tickers and
//! web pages drawn above every scene, each with its own on/off button and
//! a way of coming on.

use crate::util::LockExt;
use super::timers::{clock_text, Timers};
use super::VIDEO_LATENCY;
use crate::config::{parse_color, Graphic, GraphicKind};
use crate::media::{clock, Ns};
use super::text::{draw_text, ellipsize, fonts, text_width};
use super::{shaping, title_looks};
use ab_glyph::{Font, PxScale, ScaleFont};
use image::RgbaImage;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

/// One graphic as the compositor draws it.
#[derive(Clone)]
pub struct GraphicLayer {
    /// Changes whenever the picture changes (so the GPU copy is refreshed).
    pub key: (usize, u64),
    /// Its colours multiplied by its alpha (see `multiply`).
    pub image: Arc<RgbaImage>,
    /// x, y, w, h as fractions of the program picture.
    pub rect: [f32; 4],
    pub alpha: f32,
    /// Only on the stream, not the recording or monitors (captions).
    pub stream_only: bool,
    /// The part of the picture shown (u0, v0, u1, v1).
    pub uv: [f32; 4],
}

pub const FULL_UV: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// A picture's colours multiplied by its alpha, as the compositor takes
/// them: made smaller there, what's see-through (stored as black in most
/// logos) doesn't darken its edges. (Done where a picture is made, not as
/// it's drawn: a big one takes longer than a frame has.)
pub fn multiply(mut img: RgbaImage) -> RgbaImage {
    for p in img.pixels_mut().filter(|p| p[3] < 255) {
        let a = p[3] as u32;
        for c in &mut p.0[..3] {
            *c = ((*c as u32 * a + 127) / 255) as u8;
        }
    }
    img
}

/// Show only this much of every graphic (1 all, 0 none), for a scene that
/// shows no graphics: they fade with the scene change.
pub fn fade_all(layers: &mut Vec<GraphicLayer>, shown: f32) {
    if shown >= 0.999 {
        return;
    }
    layers.retain_mut(|l| {
        l.alpha *= shown.max(0.0);
        l.alpha > 0.001
    });
}

/// A viewer comment to show.
#[derive(Clone, Debug, PartialEq)]
pub struct Comment {
    pub author: String,
    pub text: String,
    /// "#RRGGBB" for the name (the chat's colour, or the platform's).
    pub color: String,
}

/// The comment on screen (or fading out).
#[derive(Default)]
struct CommentItem {
    style: crate::config::CommentsConfig,
    image: Option<Arc<RgbaImage>>,
    /// Where it is, worked out as it's shown.
    rect: [f32; 4],
    version: u64,
    visible: bool,
    changed_at: Ns,
    from_alpha: f32,
}

impl CommentItem {
    fn alpha_at(&self, t: Ns) -> f32 {
        let fade = self.style.fade_ms as i64 * 1_000_000;
        let target = if self.visible { 1.0 } else { 0.0 };
        if fade <= 0 || t >= self.changed_at + fade {
            return target;
        }
        if t <= self.changed_at {
            return self.from_alpha;
        }
        self.from_alpha + (target - self.from_alpha) * (t - self.changed_at) as f32 / fade as f32
    }
}

/// A ticker's moving text, slid along. A long one is far wider than a
/// picture the graphics card can take, so it's in pieces side by side,
/// each drawn when it's about to be seen.
struct TickerStrip {
    text: super::text::Line,
    rgb: [u8; 3],
    baseline: f32,
    height: u32,
    /// How wide the label left of it is, in pixels.
    label: f32,
    /// It starts at the right (Arabic, Hebrew), so it moves to the right:
    /// its first word comes on first.
    rtl: bool,
    /// One pass of the text (it repeats), in strip pixels.
    cycle: f32,
    /// How wide each piece is (the last can be narrower), and all of them:
    /// a pass, then as much again as the band shows.
    piece: u32,
    total: u32,
    pieces: Vec<Option<Arc<RgbaImage>>>,
    version: u64,
}

/// The widest strip drawn in one piece, and the width of each when it's in
/// several.
const ONE_PIECE: u32 = 8192;
const PIECE: u32 = 2048;
/// Extra columns drawn at each side of a piece, so it's as sharp at its
/// edges as in the middle and pieces meet without a seam.
const SPILL: u32 = 2;

impl TickerStrip {
    fn new(cfg: &Graphic, canvas: (u32, u32), version: u64) -> TickerStrip {
        let (_, regular) = fonts(&cfg.font);
        let (text_px, band_h) = ticker_sizes(canvas);
        let items: Vec<&str> = cfg.title.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        let joined = if items.is_empty() { " ".to_string() } else { format!("{}     •     ", items.join("     •     ")) };
        let text = super::text::line(&regular, text_px, &joined);
        let cycle = text.width.max(1.0).ceil();
        let band_w = (cfg.width.clamp(0.05, 1.0) * canvas.0 as f32).ceil();
        let total = (cycle + band_w) as u32;
        let piece = if total <= ONE_PIECE { total } else { PIECE };
        let ascent = regular.as_scaled(PxScale::from(text_px)).ascent();
        TickerStrip { text, rgb: rgb_of(&cfg.text_color, 0xffffff), baseline: (band_h + ascent * 0.72) / 2.0, height: band_h as u32, label: ticker_label_width(cfg, canvas), rtl: super::text::reads_right(&joined), cycle, piece, total, pieces: vec![None; total.div_ceil(piece) as usize], version }
    }

    /// The strip from `from` (which can be before its start), `w` wide.
    fn draw(&self, from: f32, w: u32) -> RgbaImage {
        let mut img = RgbaImage::new(w.max(1), self.height);
        let mut at = (from / self.cycle).floor() * self.cycle - from;
        while at < w as f32 {
            self.text.draw(&mut img, at, self.baseline, self.rgb);
            at += self.cycle;
        }
        img
    }

    /// Where along the strip the band starts after `t`, moving `speed`
    /// pixels a second.
    fn phase(&self, t: Ns, speed: f32) -> f32 {
        let gone = ((t as f64 / 1e9 * speed as f64) % self.cycle as f64) as f32;
        if self.rtl { (self.cycle - gone) % self.cycle } else { gone }
    }

    /// What shows between `from` and `to` along the strip, for a band whose
    /// text starts at `x` on the picture and is drawn `scale` times as
    /// big: each piece's number, picture, the part of it (left and right,
    /// as shares) and where that goes (left and right, in pixels).
    fn showing(&mut self, from: f32, to: f32, x: f32, scale: f32) -> Vec<(usize, Arc<RgbaImage>, [f32; 2], [f32; 2])> {
        let mut out = Vec::new();
        let first = (from.max(0.0) as u32 / self.piece) as usize;
        let mut left = from;
        for i in first..self.pieces.len() {
            if left >= to {
                break;
            }
            let start = i as u32 * self.piece;
            let width = self.piece.min(self.total - start);
            let end = (start + width) as f32;
            // Pieces meet on a whole pixel of the picture.
            let right = if end >= to { to } else { from + ((x + (end - from) * scale).round() - x) / scale };
            if right > left {
                if self.pieces[i].is_none() {
                    self.pieces[i] = Some(Arc::new(multiply(self.draw(start as f32 - SPILL as f32, width + SPILL * 2))));
                }
                let img = self.pieces[i].clone().unwrap();
                let along = |v: f32| (v - start as f32 + SPILL as f32) / img.width() as f32;
                let uv = [along(left), along(right)];
                out.push((i, img, uv, [x + (left - from) * scale, x + (right - from) * scale]));
            }
            left = right;
        }
        // A long one only keeps what's showing: at 4K it would add up.
        if self.pieces.len() > 4 {
            for (i, p) in self.pieces.iter_mut().enumerate() {
                if !out.iter().any(|o| o.0 == i) {
                    *p = None;
                }
            }
        }
        out
    }
}

struct Item {
    cfg: Graphic,
    image: Option<Arc<RgbaImage>>,
    error: Option<String>,
    version: u64,
    visible: bool,
    /// Program time of the last on/off change and the opacity before it.
    changed_at: Ns,
    from_alpha: f32,
    /// Clocks: what's drawn now.
    text: (String, bool),
    /// Tickers: the moving text.
    strip: Option<TickerStrip>,
    /// Web pages: the page, and which of its pictures is showing.
    web: Option<super::web::WebPage>,
    web_seen: u64,
    /// Titles that follow the program: on by its button (it shows while
    /// someone with a name is on air), and on by itself until then.
    wanted: bool,
    auto_until: Option<Ns>,
    /// Being drawn in the background (which drawing, to know it by).
    drawing: Option<u64>,
}

/// A graphic drawn as `cfg` has it.
struct Drawn {
    cfg: Graphic,
    image: Option<Arc<RgbaImage>>,
    error: Option<String>,
    text: (String, bool),
    strip: Option<TickerStrip>,
}

impl Item {
    fn follows(&self) -> bool {
        self.cfg.kind == GraphicKind::Title && self.cfg.follow
    }

    fn target(&self) -> f32 {
        if self.visible {
            self.cfg.opacity.clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    fn alpha_at(&self, t: Ns) -> f32 {
        let fade = self.cfg.fade_ms as i64 * 1_000_000;
        let target = self.target();
        if fade <= 0 || t >= self.changed_at + fade {
            return target;
        }
        if t <= self.changed_at {
            return self.from_alpha;
        }
        let k = (t - self.changed_at) as f32 / fade as f32;
        self.from_alpha + (target - self.from_alpha) * k
    }
}

pub struct Graphics {
    me: Weak<Graphics>,
    canvas: (u32, u32),
    items: Mutex<Vec<Item>>,
    versions: std::sync::atomic::AtomicU64,
    pub timers: Arc<Timers>,
    comment: Mutex<CommentItem>,
    /// Every time a graphic came on or went off: (when, name, on).
    log: Mutex<Vec<(Ns, String, bool)>>,
    /// Who's on air, for titles that follow the program.
    follow: Mutex<Follow>,
}

/// Who's in a source, for titles that follow the program.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Person {
    pub name: String,
    pub role: String,
    /// A guest spot's link id: with no name set, the name the guest typed.
    pub guest: Option<String>,
}

impl Person {
    pub fn of(s: &crate::config::SourceConfig) -> Person {
        Person { name: s.person.trim().to_string(), role: s.role.trim().to_string(), guest: s.guest_id().map(str::to_string) }
    }
}

#[derive(Default)]
struct Follow {
    people: Vec<Person>,
    /// The sources filling the program when last looked (None: not yet).
    lead: Option<Vec<usize>>,
    /// Those of them whose person can't be told just now.
    unsure: Vec<usize>,
    /// Nobody's name has come on by itself for these sources yet: it does
    /// once each time they come on air, not each time it's sure of them again.
    fresh: bool,
    /// Who's being named: (name, role), None for nobody.
    on_air: Option<(String, String)>,
    /// When `on_air` was last worked out (guests' names arrive as they join).
    checked: Ns,
    /// When each person last came on by themselves.
    last_auto: std::collections::HashMap<String, Ns>,
}

/// How long a graphic was on screen in a stretch of the show.
#[derive(Clone, Debug, PartialEq)]
pub struct OnAir {
    pub name: String,
    /// Each time it was on: from and until (host time).
    pub showings: Vec<(Ns, Ns)>,
}

impl OnAir {
    pub fn seconds(&self) -> f64 {
        self.showings.iter().map(|(a, b)| (b - a) as f64 / 1e9).sum()
    }
}

/// The most on/off changes kept (a show switching graphics every few
/// seconds for a day stays well under it).
pub(crate) const LOG_MAX: usize = 100_000;

/// Layer keys for things that aren't in the graphics list.
const COMMENT_KEY: usize = 1 << 20;
/// (A ticker's pieces count on from here, a million to each graphic.)
const STRIP_KEY: usize = 1 << 40;

impl Graphics {
    pub fn new(cfgs: &[Graphic], canvas: (u32, u32), timers: Arc<Timers>) -> Arc<Self> {
        let g = Arc::new_cyclic(|me| Graphics { me: me.clone(), canvas, items: Mutex::new(Vec::new()), versions: Default::default(), timers, comment: Mutex::new(CommentItem::default()), log: Mutex::new(Vec::new()), follow: Mutex::new(Follow::default()) });
        super::shaping::get_ready(Vec::new());
        g.update(cfgs);
        let now = clock::now();
        for it in g.items.lock_ok().iter_mut() {
            if it.follows() {
                // On once someone's on air.
                it.wanted = it.cfg.visible;
                continue;
            }
            it.visible = it.cfg.visible;
            it.from_alpha = it.target();
            if it.visible {
                g.log_change(now, &it.cfg.name, true);
            }
        }
        g
    }

    fn log_change(&self, t: Ns, name: &str, on: bool) {
        let mut log = self.log.lock_ok();
        if log.len() >= LOG_MAX {
            // Forget the oldest changes, but not that a graphic still on
            // came on (it's still on air).
            let mut still_on: Vec<(Ns, String)> = Vec::new();
            for (t, n, on) in log.drain(..LOG_MAX / 10) {
                still_on.retain(|(_, m)| *m != n);
                if on {
                    still_on.push((t, n));
                }
            }
            log.splice(0..0, still_on.into_iter().map(|(t, n)| (t, n, true)));
        }
        log.push((t, name.to_string(), on));
    }

    /// Each graphic that was on screen between `t0` and `t1`, and when, in
    /// the order they first came on.
    pub fn on_air(&self, t0: Ns, t1: Ns) -> Vec<OnAir> {
        let log = self.log.lock_ok();
        let mut out: Vec<OnAir> = Vec::new();
        let mut since: Vec<(String, Ns)> = Vec::new();
        let close = |out: &mut Vec<OnAir>, name: &str, from: Ns, until: Ns| {
            let (a, b) = (from.max(t0), until.min(t1));
            if b <= a {
                return;
            }
            match out.iter_mut().find(|o| o.name == name) {
                Some(o) => o.showings.push((a, b)),
                None => out.push(OnAir { name: name.to_string(), showings: vec![(a, b)] }),
            }
        };
        for (t, name, on) in log.iter() {
            if *t > t1 {
                break;
            }
            let open = since.iter().position(|(n, _)| n == name);
            match (on, open) {
                (true, None) => since.push((name.clone(), *t)),
                (false, Some(i)) => {
                    let (n, from) = since.remove(i);
                    close(&mut out, &n, from, *t);
                }
                _ => {}
            }
        }
        // Still on at the end.
        since.sort_by_key(|s| s.1);
        for (n, from) in since {
            close(&mut out, &n, from, t1);
        }
        out
    }

    /// Where a graphic is in the list, by name.
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.items.lock_ok().iter().position(|i| i.cfg.name.eq_ignore_ascii_case(name))
    }

    fn next_version(&self) -> u64 {
        self.versions.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }

    /// Settings changed: redraw graphics whose look changed; on/off states
    /// carry over by name (or to its new name). Titles that follow the program go on naming
    /// whoever is on air, without a showing by themselves for them (they
    /// aren't new on air because a graphic was edited). Returns the ones
    /// that were renamed: (old name, new name).
    pub fn update(&self, cfgs: &[Graphic]) -> Vec<(String, String)> {
        // Everything that changed is drawn before taking the locks every
        // program frame needs: what's on air stays as it is until then.
        let mut drawn: Vec<Option<Drawn>> = cfgs.iter().map(|_| None).collect();
        let (mut f, mut items, cfgs, renamed, was) = loop {
            let person = self.follow.lock_ok().on_air.clone();
            let cfgs: Vec<Graphic> = cfgs
                .iter()
                .map(|cfg| match &person {
                    Some((name, role)) if cfg.kind == GraphicKind::Title && cfg.follow => Graphic { title: name.clone(), subtitle: role.clone(), ..cfg.clone() },
                    _ => cfg.clone(),
                })
                .collect();
            let had = |items: &[Item]| {
                let had: Vec<Graphic> = items.iter().map(|i| i.cfg.clone()).collect();
                let renamed = renames(&had, &cfgs);
                let was = line_up(&had, &cfgs, &renamed);
                (had, renamed, was)
            };
            let new = |i: usize, had: &[Graphic], was: &[Option<usize>], drawn: &[Option<Drawn>]| was[i].is_none_or(|w| had[w] != cfgs[i]) && drawn[i].as_ref().is_none_or(|d| d.cfg != cfgs[i]);
            let (before, _, was) = had(&self.items.lock_ok());
            for i in 0..cfgs.len() {
                if new(i, &before, &was, &drawn) {
                    drawn[i] = Some(self.draw(&cfgs[i]));
                }
            }
            let f = self.follow.lock_ok();
            let items = self.items.lock_ok();
            let (before, renamed, was) = had(&items);
            // (Someone else came on air, or a title was changed, meanwhile.)
            if f.on_air != person || (0..cfgs.len()).any(|i| new(i, &before, &was, &drawn)) {
                continue;
            }
            break (f, items, cfgs, renamed, was);
        };
        let mut old: Vec<Option<Item>> = std::mem::take(&mut *items).into_iter().map(Some).collect();
        for (i, cfg) in cfgs.iter().enumerate() {
            let prev = was[i].and_then(|w| old[w].take());
            if let (Some((was, _)), Some(p)) = (renamed.iter().find(|r| r.1 == i), &prev) {
                // Its countdown and its time on screen go on under the new name.
                if cfg.kind == GraphicKind::Clock {
                    self.timers.rename(was, &cfg.name);
                }
                if p.visible {
                    let t = clock::now() - VIDEO_LATENCY;
                    self.log_change(t, was, false);
                    self.log_change(t, &cfg.name, true);
                }
            }
            let mut item = match prev {
                Some(p) if p.cfg == *cfg => p,
                prev => {
                    let d = drawn[i].take().unwrap_or_else(|| self.draw(cfg));
                    match prev {
                        Some(mut p) => {
                            // (The same logo, moved or faded: nothing new for the graphics card.)
                            let same_picture = cfg.kind == GraphicKind::Image && matches!((&d.image, &p.image), (Some(a), Some(b)) if Arc::ptr_eq(a, b));
                            let version = if same_picture { p.version } else { self.next_version() };
                            // A page carries on unless what it shows changed.
                            let same_page = p.cfg.kind == GraphicKind::Web && p.cfg.url == cfg.url && p.cfg.page_size == cfg.page_size;
                            let (web, web_seen) = if same_page { (p.web.take(), p.web_seen) } else { (open_page(cfg), 0) };
                            let image = if same_page { p.image.take() } else { d.image };
                            Item { cfg: d.cfg, image, error: d.error, version, visible: p.visible, changed_at: p.changed_at, from_alpha: p.from_alpha, text: d.text, strip: d.strip, web, web_seen, wanted: p.wanted, auto_until: p.auto_until, drawing: None }
                        }
                        None => Item { web: open_page(cfg), cfg: d.cfg, image: d.image, error: d.error, version: self.next_version(), visible: false, changed_at: 0, from_alpha: 0.0, text: d.text, strip: d.strip, web_seen: 0, wanted: false, auto_until: None, drawing: None },
                    }
                }
            };
            if !item.follows() {
                item.wanted = false;
                item.auto_until = None;
            }
            items.push(item);
        }
        // Gone while on screen: off as far as the log goes.
        let t = clock::now() - VIDEO_LATENCY;
        for o in old.iter().flatten().filter(|o| o.visible) {
            self.log_change(t, &o.cfg.name, false);
        }
        drop(items);
        // (Who's on air is looked at again on the next frame.)
        f.checked = 0;
        drop(f);
        renamed.into_iter().map(|(was, i)| (was, cfgs[i].name.clone())).collect()
    }

    /// Who's in each source (by position), for titles that follow the
    /// program.
    pub fn set_people(&self, people: Vec<Person>) {
        let mut f = self.follow.lock_ok();
        if f.people != people {
            // (Fonts for their names are found now, not as each comes on air.)
            super::shaping::get_ready(people.iter().flat_map(|p| [p.name.clone(), p.role.clone()]).collect());
            f.people = people;
            f.checked = 0;
        }
    }

    /// `follow_sure`, sure of everybody.
    #[cfg(test)]
    pub fn follow(&self, leads: &[usize], t: Ns, guest_name: &dyn Fn(&str) -> Option<String>) {
        self.follow_sure(leads, &[], t, guest_name);
    }

    /// The program's main sources at `t` (see `Scene::main_sources`):
    /// titles that follow the program change to whoever is in them (both,
    /// when two frames are as big), come on by themselves for someone new,
    /// and go off for nobody. Called every program frame; `guest_name`
    /// finds the name a guest typed. `unsure`: the ones whose person may not
    /// be the one in the picture. With any of those nobody is named: the
    /// others' names alone would say that that's everybody.
    pub fn follow_sure(&self, leads: &[usize], unsure: &[usize], t: Ns, guest_name: &dyn Fn(&str) -> Option<String>) {
        let mut f = self.follow.lock_ok();
        let moved = f.lead.as_deref() != Some(leads);
        if moved || f.unsure != unsure || f.checked == 0 || t - f.checked > 1_000_000_000 {
            f.fresh |= moved;
            f.lead = Some(leads.to_vec());
            f.unsure = unsure.to_vec();
            f.checked = t;
            let has_name = |i: &usize| f.people.get(*i).is_some_and(|p| !p.name.is_empty() || p.guest.is_some());
            let leads = if unsure.iter().any(has_name) { &[] } else { leads };
            let named: Vec<(String, String)> = leads
                .iter()
                .filter_map(|i| f.people.get(*i))
                .filter_map(|p| {
                    let name = if p.name.is_empty() { p.guest.as_deref().and_then(guest_name).unwrap_or_default() } else { p.name.clone() };
                    (!name.trim().is_empty()).then(|| (name.trim().to_string(), p.role.trim().to_string()))
                })
                .collect();
            let person = together(&named);
            let fresh = f.fresh && person.is_some();
            f.fresh &= !fresh;
            if person != f.on_air {
                f.on_air = person.clone();
                let mut items = self.items.lock_ok();
                for it in items.iter_mut().filter(|i| i.follows()) {
                    let Some((name, role)) = &person else { continue };
                    let drawn = it.image.is_some() && it.cfg.title == *name && it.cfg.subtitle == *role;
                    it.cfg.title = name.clone();
                    it.cfg.subtitle = role.clone();
                    // (The same name again: it's drawn already.)
                    if !drawn {
                        match shaping::if_known(|| render_title(&it.cfg, self.canvas)) {
                            Some(img) => {
                                it.image = Some(Arc::new(multiply(img)));
                                it.version = self.next_version();
                                it.drawing = None;
                            }
                            // (Never the last person's name meanwhile.)
                            None => {
                                it.image = None;
                                self.draw_in_background(it);
                            }
                        }
                    }
                    // (Up by itself for the last person: the new one gets
                    // their full time too, not what's left of it.)
                    if fresh && it.cfg.auto_secs > 0 && (!it.visible || it.auto_until.is_some()) {
                        let again = it.cfg.again_after_min as i64 * 60_000_000_000;
                        let key = format!("{}\u{1f}{}", it.cfg.name, name.to_lowercase());
                        if f.last_auto.get(&key).is_none_or(|last| t - last >= again) {
                            f.last_auto.insert(key, t);
                            it.auto_until = Some(t + it.cfg.auto_secs as i64 * 1_000_000_000);
                        }
                    }
                }
            }
        }
        let someone = f.on_air.is_some();
        drop(f);
        let mut changes = Vec::new();
        let mut items = self.items.lock_ok();
        for it in items.iter_mut().filter(|i| i.follows()) {
            // (Not while it's still being drawn: that wait is added when it's done.)
            if it.drawing.is_none() && it.auto_until.is_some_and(|u| t >= u) {
                it.auto_until = None;
            }
            let on = someone && (it.wanted || it.auto_until.is_some());
            if on != it.visible {
                it.from_alpha = it.alpha_at(t);
                it.changed_at = t;
                it.visible = on;
                changes.push((it.cfg.name.clone(), on));
            }
        }
        drop(items);
        for (name, on) in changes {
            self.log_change(t, &name, on);
        }
    }

    /// Draw a graphic. This can take a while (a logo is read from the disk,
    /// and fonts for its words may have to be found), so never while holding
    /// the locks every program frame needs.
    fn draw(&self, cfg: &Graphic) -> Drawn {
        let mut text = (String::new(), false);
        let made = |img: RgbaImage| Some(Arc::new(multiply(img)));
        let mut error = None;
        let image = match cfg.kind {
            GraphicKind::Image => picture(&cfg.image).map_err(|e| error = Some(e)).ok(),
            GraphicKind::Title => made(render_title(cfg, self.canvas)),
            GraphicKind::Clock => {
                text = clock_text(cfg, &self.timers, chrono::Local::now());
                made(render_clock(cfg, &text.0, text.1, self.canvas))
            }
            GraphicKind::Ticker => made(render_ticker_band(cfg, self.canvas)),
            // (Drawn by the browser as it goes.)
            GraphicKind::Web => None,
        };
        let strip = (cfg.kind == GraphicKind::Ticker).then(|| TickerStrip::new(cfg, self.canvas, self.next_version()));
        Drawn { cfg: cfg.clone(), image, error, text, strip }
    }

    /// Draw a title or a clock on another thread: a font has to be found or
    /// read for it, and the frame being drawn can't wait. It's swapped in
    /// when it's ready, and a title that names someone comes on then.
    fn draw_in_background(&self, it: &mut Item) {
        let n = self.next_version();
        let (me, cfg, asked) = (self.me.clone(), it.cfg.clone(), clock::now());
        let started = std::thread::Builder::new().name("titles".into()).spawn(move || {
            let Some(me) = me.upgrade() else { return };
            let d = me.draw(&cfg);
            let mut items = me.items.lock_ok();
            // (Not if it was changed again meanwhile, or is gone.)
            let Some(it) = items.iter_mut().find(|i| i.drawing == Some(n)) else { return };
            it.drawing = None;
            (it.image, it.text) = (d.image, d.text);
            it.version = me.next_version();
            if it.follows() && it.visible {
                it.from_alpha = 0.0;
                it.changed_at = clock::now() - VIDEO_LATENCY;
                // (Up for as long as anyone's.)
                it.auto_until = it.auto_until.map(|u| u + clock::now() - asked);
            }
        });
        it.drawing = started.is_ok().then_some(n);
    }

    /// Show a viewer comment (None: hide it).
    pub fn set_comment(&self, comment: Option<&Comment>, style: &crate::config::CommentsConfig) {
        // (Drawn before taking the lock every program frame needs: a new
        // emoji's font may have to be found first.)
        let image = comment.map(|cm| Arc::new(multiply(render_comment(cm, style, self.canvas))));
        let rect = image.as_ref().map(|img| {
            let w = style.width.clamp(0.05, 1.0);
            let h = w * self.canvas.0 as f32 / self.canvas.1 as f32 * img.height() as f32 / img.width() as f32;
            if !style.y_is_bottom {
                return [style.x, style.y, w, h];
            }
            // It grows upwards, and starts above anything it would cover.
            clear_of([style.x, style.y - h, w, h], &self.standing(None), true)
        });
        let mut c = self.comment.lock_ok();
        let t = clock::now() - VIDEO_LATENCY;
        c.from_alpha = c.alpha_at(t);
        c.changed_at = t;
        c.style = style.clone();
        match image {
            Some(image) => {
                c.image = Some(image);
                c.rect = rect.unwrap_or_default();
                c.version = self.next_version();
                c.visible = true;
            }
            None => c.visible = false,
        }
    }

    #[cfg(test)]
    pub fn comment_showing(&self) -> bool {
        self.comment.lock_ok().visible
    }

    /// Change a ticker's text live.
    pub fn set_ticker_text(&self, index: usize, text: &str) {
        self.retitle(index, |c| {
            if c.kind == GraphicKind::Ticker {
                c.title = text.to_string();
            }
        });
    }

    /// Change a graphic's words: what's on air stays as it is until the new
    /// ones are drawn.
    fn retitle(&self, index: usize, change: impl Fn(&mut Graphic)) {
        let changed = |was: &Graphic| {
            let mut cfg = was.clone();
            change(&mut cfg);
            (cfg != *was).then_some(cfg)
        };
        let now = || self.items.lock_ok().get(index).and_then(|i| changed(&i.cfg));
        while let Some(cfg) = now() {
            let d = self.draw(&cfg);
            let mut items = self.items.lock_ok();
            // (Something else about it changed meanwhile: once more.)
            let Some(it) = items.get_mut(index).filter(|i| changed(&i.cfg).as_ref() == Some(&d.cfg)) else { continue };
            it.cfg = d.cfg;
            if it.cfg.kind != GraphicKind::Web {
                (it.image, it.error, it.text) = (d.image, d.error, d.text);
                it.version = self.next_version();
            }
            it.strip = d.strip;
            it.drawing = None;
            return;
        }
    }

    /// What a clock graphic shows now.
    pub fn clock_text(&self, index: usize) -> Option<(String, bool)> {
        let items = self.items.lock_ok();
        let it = items.get(index).filter(|i| i.cfg.kind == GraphicKind::Clock)?;
        Some(clock_text(&it.cfg, &self.timers, chrono::Local::now()))
    }

    /// (name, on, problem) for each graphic.
    pub fn list(&self) -> Vec<(String, bool, Option<String>)> {
        self.items.lock_ok().iter().map(|i| (i.cfg.name.clone(), i.visible || i.wanted, i.error.clone().or_else(|| i.web.as_ref().and_then(|w| w.problem())))).collect()
    }

    /// Load a web page again (to restart its animation or pick up changes).
    pub fn reload(&self, index: usize) {
        if let Some(w) = self.items.lock_ok().get(index).and_then(|i| i.web.as_ref()) {
            w.reload();
        }
    }

    /// For a title that follows whoever is on air: (on screen now, switched
    /// on, the name it shows now). None for any other graphic.
    pub fn follow_state(&self, index: usize) -> Option<(bool, bool, Option<String>)> {
        let who = self.follow.lock_ok().on_air.as_ref().map(|(name, _)| name.clone());
        let items = self.items.lock_ok();
        let it = items.get(index).filter(|i| i.follows())?;
        Some((it.visible, it.wanted, who))
    }

    pub fn is_visible(&self, index: usize) -> bool {
        self.items.lock_ok().get(index).is_some_and(|i| i.visible || i.wanted)
    }

    /// Show or hide a graphic (fading as set). Timed like a scene change,
    /// so it lands on the program frame the operator saw.
    pub fn set_visible(&self, index: usize, on: bool) {
        let someone = self.follow.lock_ok().on_air.is_some();
        let mut items = self.items.lock_ok();
        let Some(it) = items.get_mut(index) else { return };
        if it.follows() {
            // On while someone's on air; off also ends a showing by itself.
            it.wanted = on;
            it.auto_until = None;
        }
        let on = on && (someone || !it.follows());
        if it.visible == on {
            return;
        }
        let t = clock::now() - VIDEO_LATENCY;
        it.from_alpha = it.alpha_at(t);
        it.changed_at = t;
        it.visible = on;
        let name = it.cfg.name.clone();
        drop(items);
        self.log_change(t, &name, on);
    }

    pub fn toggle(&self, index: usize) {
        let on = !self.is_visible(index);
        self.set_visible(index, on);
    }

    /// Change a title's text live.
    pub fn set_text(&self, index: usize, title: &str, subtitle: &str) {
        self.retitle(index, |c| (c.title, c.subtitle) = (title.to_string(), subtitle.to_string()));
    }

    /// Where the graphics that are up are once they've come on: at `t`, or
    /// (None) those that are on or come on by themselves. Not the big ones
    /// everything is drawn over, like a web page across the picture.
    fn standing(&self, t: Option<Ns>) -> Vec<[f32; 4]> {
        let items = self.items.lock_ok();
        let up = |i: &Item| match t {
            Some(t) => i.alpha_at(t) > 0.001,
            None => i.visible || i.wanted || (i.follows() && i.cfg.auto_secs > 0),
        };
        let places = items.iter().filter(|i| up(i)).filter_map(|i| Some(place(&i.cfg, i.image.as_ref()?.dimensions(), self.canvas)));
        places.filter(|r| r[2] * r[3] < 0.4).collect()
    }

    /// Where the logos, clocks and web pages in the top half are that show
    /// at `t`, each with how far on it is (0 to 1, less while it comes on or
    /// goes off). Not ones too big to keep clear of.
    pub fn corner_places(&self, t: Ns) -> Vec<([f32; 4], f32)> {
        let items = self.items.lock_ok();
        let corner = |i: &&Item| matches!(i.cfg.kind, GraphicKind::Image | GraphicKind::Clock | GraphicKind::Web);
        // (A web page takes up its place before it has loaded.)
        let size = |i: &Item| i.image.as_ref().map(|p| p.dimensions()).or((i.cfg.kind == GraphicKind::Web).then_some((i.cfg.page_size[0].max(1), i.cfg.page_size[1].max(1))));
        let on = |i: &Item| (i.alpha_at(t) / i.cfg.opacity.clamp(0.001, 1.0)).clamp(0.0, 1.0);
        let places = items.iter().filter(corner).filter(|i| on(i) > 0.001).filter_map(|i| Some((place(&i.cfg, size(i)?, self.canvas), on(i))));
        places.filter(|(r, _)| r[1] + r[3] / 2.0 < 0.5 && r[2] * r[3] < 0.25).collect()
    }

    /// What captions keep clear of at `t`: the graphics that are up, and a
    /// viewer comment.
    pub fn in_the_way(&self, t: Ns) -> Vec<[f32; 4]> {
        let mut all = self.standing(Some(t));
        let c = self.comment.lock_ok();
        if c.alpha_at(t) > 0.001 && c.image.is_some() {
            all.push(c.rect);
        }
        all
    }

    /// What to draw for the program frame at time `t`.
    pub fn layers(&self, t: Ns) -> Vec<GraphicLayer> {
        let cw = self.canvas.0 as f32;
        let mut items = self.items.lock_ok();
        let mut out = Vec::new();
        let wall = chrono::Local::now() + chrono::Duration::nanoseconds(t - clock::now());
        for (i, it) in items.iter_mut().enumerate() {
            let alpha = it.alpha_at(t);
            // A web page's newest picture.
            if let Some((v, img)) = it.web.as_ref().and_then(|w| w.picture()).filter(|(v, _)| *v != it.web_seen) {
                it.web_seen = v;
                it.image = Some(img);
                it.version = self.versions.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            }
            // Clocks redraw when their text changes.
            if it.cfg.kind == GraphicKind::Clock && alpha > 0.001 {
                let text = clock_text(&it.cfg, &self.timers, wall);
                if text != it.text && it.drawing.is_none() {
                    match shaping::if_known(|| render_clock(&it.cfg, &text.0, text.1, self.canvas)) {
                        Some(img) => {
                            it.image = Some(Arc::new(multiply(img)));
                            it.text = text;
                            it.version = self.next_version();
                        }
                        // (The time it shows stays until then.)
                        None => self.draw_in_background(it),
                    }
                }
            }
            let Some(img) = &it.image else { continue };
            if alpha <= 0.001 || img.width() == 0 {
                continue;
            }
            let at = place(&it.cfg, img.dimensions(), self.canvas);
            let w = at[2];
            // How far on it is (0 off, 1 on), for the motion.
            let k = if it.cfg.opacity > 0.001 { (alpha / it.cfg.opacity.clamp(0.0, 1.0)).clamp(0.0, 1.0) } else { 1.0 };
            let m = motion(it.cfg.motion, k, at, it.cfg.opacity.clamp(0.0, 1.0));
            out.push(GraphicLayer { key: (i, it.version), image: img.clone(), rect: m.rect, alpha: m.alpha, stream_only: false, uv: m.uv });
            // A ticker's text slides along inside its band, right of the label.
            if let Some(strip) = &mut it.strip {
                let band_px = w * cw;
                let label_px = strip.label;
                let shown = (band_px - label_px).max(1.0);
                let speed = it.cfg.speed.clamp(0.5, 60.0) / 60.0 * cw; // pixels a second
                let phase = strip.phase(t, speed);
                // It moves (and grows) with its band; a wipe shows as much
                // of it as of the band.
                let wipe = it.cfg.motion == crate::config::Motion::Wipe;
                let scale = if wipe { 1.0 } else { m.rect[2] / w };
                let x = m.rect[0] * cw + label_px * scale;
                let to = if wipe { ((m.rect[0] + m.rect[2]) * cw - x).clamp(0.0, shown) } else { shown };
                let version = strip.version;
                for (k, image, uv, across) in strip.showing(phase, phase + to, x, scale) {
                    out.push(GraphicLayer { key: (STRIP_KEY + (i << 20) + k, version), image, rect: [across[0] / cw, m.rect[1], (across[1] - across[0]) / cw, m.rect[3]], alpha: m.alpha, stream_only: false, uv: [uv[0], 0.0, uv[1], 1.0] });
                }
            }
        }
        drop(items);
        let c = self.comment.lock_ok();
        let alpha = c.alpha_at(t);
        if let (Some(img), true) = (&c.image, alpha > 0.001) {
            out.push(GraphicLayer { key: (COMMENT_KEY, c.version), image: img.clone(), rect: c.rect, alpha, stream_only: false, uv: FULL_UV });
        }
        out
    }
}

/// The graphics that only have a new name: (old name, which one it is now).
/// Everything else about it is as it was, and no other graphic that came or
/// went is just like it: otherwise (another show's graphics) it's a new one,
/// which mustn't come on air by itself.
fn renames(old: &[Graphic], cfgs: &[Graphic]) -> Vec<(String, usize)> {
    let gone: Vec<&Graphic> = old.iter().filter(|o| !cfgs.iter().any(|c| c.name == o.name)).collect();
    let new: Vec<(usize, &Graphic)> = cfgs.iter().enumerate().filter(|(_, c)| !old.iter().any(|o| o.name == c.name)).collect();
    // (A title that follows the program holds the name of whoever was on
    // air last, which isn't in the settings.)
    let same = |o: &Graphic, c: &Graphic| {
        let mut o = Graphic { name: c.name.clone(), ..o.clone() };
        if o.kind == GraphicKind::Title && o.follow {
            (o.title, o.subtitle) = (c.title.clone(), c.subtitle.clone());
        }
        o == *c
    };
    gone.iter()
        .filter_map(|o| {
            let mut like = new.iter().filter(|(_, c)| same(o, c));
            let (i, c) = like.next()?;
            let only = like.next().is_none() && gone.iter().filter(|o| same(o, c)).count() == 1;
            only.then(|| (o.name.clone(), *i))
        })
        .collect()
}

/// Which of the `old` graphics each of these was, by name (or its new one).
fn line_up(old: &[Graphic], cfgs: &[Graphic], renamed: &[(String, usize)]) -> Vec<Option<usize>> {
    let mut left: Vec<usize> = (0..old.len()).collect();
    cfgs.iter()
        .enumerate()
        .map(|(i, cfg)| {
            let name = renamed.iter().find(|r| r.1 == i).map_or(&cfg.name, |r| &r.0);
            left.iter().position(|&o| old[o].name == *name).map(|p| left.remove(p))
        })
        .collect()
}

/// `rect` moved up (or down) until it covers none of these, with a little
/// air between; where it was if there's no room for that.
pub fn clear_of(rect: [f32; 4], others: &[[f32; 4]], up: bool) -> [f32; 4] {
    const AIR: f32 = 0.015;
    const EDGE: f32 = 0.04;
    let [x, mut y, w, h] = rect;
    let over = |y: f32| others.iter().find(|o| overlap([x, y - AIR / 2.0, w, h + AIR], **o));
    // (Each step clears at least one for good.)
    for _ in 0..=others.len() {
        let Some(o) = over(y) else { return [x, y, w, h] };
        y = if up { o[1] - AIR - h } else { o[1] + o[3] + AIR };
        if y < EDGE || y + h > 1.0 - EDGE {
            break;
        }
    }
    rect
}

/// Whether two graphics' places overlap.
fn overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

/// A new clock's place: top right, or the next corner (then below) that no
/// graphic in the show has, whether it's on now or not.
pub fn place_new_clock(mut clock: Graphic, others: &[Graphic], canvas: (u32, u32)) -> Graphic {
    let size = |g: &Graphic| match g.kind {
        GraphicKind::Image => picture(&g.image).map_or((1, 1), |p| p.dimensions()),
        GraphicKind::Title => render_title(g, canvas).dimensions(),
        GraphicKind::Clock => render_clock(g, "00:00", false, canvas).dimensions(),
        GraphicKind::Ticker => (canvas.0, ticker_sizes(canvas).1 as u32),
        GraphicKind::Web => (g.page_size[0].max(1), g.page_size[1].max(1)),
    };
    // (A web page across the whole picture has everything over it.)
    let taken: Vec<[f32; 4]> = others.iter().map(|g| place(g, size(g), canvas)).filter(|r| r[2] * r[3] < 0.4).collect();
    let mine = size(&clock);
    let (left, right, top) = (0.05, clock.x, clock.y);
    let spots = [(right, top), (left, top), (0.5 - clock.width / 2.0, top), (right, 0.25), (left, 0.25), (right, 0.45), (left, 0.45)];
    for (x, y) in spots {
        (clock.x, clock.y) = (x, y);
        let at = place(&clock, mine, canvas);
        if !taken.iter().any(|t| overlap(at, *t)) {
            return clock;
        }
    }
    (clock.x, clock.y) = (right, top);
    clock
}

/// A web graphic's page, opened in the background.
fn open_page(cfg: &Graphic) -> Option<super::web::WebPage> {
    (cfg.kind == GraphicKind::Web).then(|| super::web::WebPage::open(&cfg.url, (cfg.page_size[0], cfg.page_size[1]), Arc::new(|| {})))
}

/// Where a graphic is, how solid, and how much of it shows, `k` of the way
/// on (0 to 1), for its motion.
struct Placed {
    rect: [f32; 4],
    alpha: f32,
    uv: [f32; 4],
}

fn motion(kind: crate::config::Motion, k: f32, rect: [f32; 4], opacity: f32) -> Placed {
    use crate::config::Motion;
    let [x, y, w, h] = rect;
    // Quick to start, gentle to land (and the reverse going off).
    let e = 1.0 - (1.0 - k).powi(3);
    match kind {
        Motion::Fade => Placed { rect, alpha: opacity * k, uv: FULL_UV },
        Motion::Slide => {
            // From whichever side is nearer, all the way off the picture.
            let from_left = x + w / 2.0 <= 0.5;
            let off = if from_left { -(x + w) } else { 1.0 - x };
            // (Fully solid soon after it starts, so it doesn't look like a fade.)
            Placed { rect: [x + off * (1.0 - e), y, w, h], alpha: opacity * (k * 4.0).min(1.0), uv: FULL_UV }
        }
        Motion::Wipe => Placed { rect: [x, y, w * e, h], alpha: if e > 0.0 { opacity } else { 0.0 }, uv: [0.0, 0.0, e, 1.0] },
        Motion::Rise => Placed { rect: [x, y + h * 0.5 * (1.0 - e), w, h], alpha: opacity * k, uv: FULL_UV },
        Motion::Pop => {
            // A touch past full size, then settling.
            let s = 0.82 + 0.18 * e + 0.06 * (std::f32::consts::PI * k).sin() * (1.0 - k);
            Placed { rect: [x + w * (1.0 - s) / 2.0, y + h * (1.0 - s) / 2.0, w * s, h * s], alpha: opacity * (k * 2.0).min(1.0), uv: FULL_UV }
        }
    }
}

/// Where a graphic goes once it's on (x, y, w, h as fractions of the
/// picture), for the size of the picture drawn for it.
pub fn place(cfg: &Graphic, image: (u32, u32), canvas: (u32, u32)) -> [f32; 4] {
    if cfg.kind == GraphicKind::Title && !cfg.look.is_box() {
        return title_looks::place(cfg, image, canvas);
    }
    let w = cfg.width.clamp(0.01, 1.0);
    // A title or clock whose box grew for its words is shown at the size
    // it's drawn, moved up if it would run off the bottom.
    let grows = cfg.kind == GraphicKind::Title || (cfg.kind == GraphicKind::Clock && cfg.grows);
    if grows && image.0 as f32 > (w * canvas.0 as f32).ceil() + 0.5 {
        let grown = image.0 as f32 / canvas.0 as f32;
        let h = image.1 as f32 / canvas.1 as f32;
        return [title_looks::grown_x(cfg.x, w, grown), cfg.y.min((1.0 - h).max(0.0)), grown, h];
    }
    [cfg.x, cfg.y, w, w * canvas.0 as f32 / canvas.1 as f32 * image.1 as f32 / image.0 as f32]
}

/// A logo's picture (its colours multiplied, see `multiply`). It's read
/// once: again only when the file changed.
pub fn picture(path: &Path) -> Result<Arc<RgbaImage>, String> {
    // (Kept only while something shows it.)
    type Known = std::collections::HashMap<PathBuf, ((Option<std::time::SystemTime>, u64), Weak<RgbaImage>)>;
    static KNOWN: OnceLock<Mutex<Known>> = OnceLock::new();
    let known = KNOWN.get_or_init(Default::default);
    let stamp = std::fs::metadata(path).map(|m| (m.modified().ok(), m.len())).unwrap_or_default();
    if let Some(img) = known.lock_ok().get(path).filter(|k| k.0 == stamp).and_then(|k| k.1.upgrade()) {
        return Ok(img);
    }
    let img = Arc::new(load_image(path)?);
    let mut known = known.lock_ok();
    known.retain(|_, k| k.1.strong_count() > 0);
    known.insert(path.to_path_buf(), (stamp, Arc::downgrade(&img)));
    Ok(img)
}

/// A picture from a file, multiplied (see `multiply`).
fn load_image(path: &Path) -> Result<RgbaImage, String> {
    if path.as_os_str().is_empty() {
        return Err("choose an image file".into());
    }
    let img = image::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    // Keep GPU textures reasonable. (Multiplied first, or what's under the
    // see-through part darkens the edges as it's made smaller.)
    Ok(shrunk(multiply(img.to_rgba8()), 4096))
}

/// A picture made smaller, all round, if a side is over `max`.
pub(super) fn shrunk(img: RgbaImage, max: u32) -> RgbaImage {
    let (w, h) = fit_within(img.dimensions(), max);
    if (w, h) == img.dimensions() {
        return img;
    }
    image::imageops::resize(&img, w, h, image::imageops::FilterType::Triangle)
}

/// A picture's size with its longer side at most `max`, the same shape.
pub fn fit_within((w, h): (u32, u32), max: u32) -> (u32, u32) {
    let k = max as f64 / w.max(h).max(1) as f64;
    if k >= 1.0 {
        return (w, h);
    }
    let side = |v: u32| ((v as f64 * k).round() as u32).clamp(1, max);
    (side(w), side(h))
}

pub(super) fn rgb_of(s: &str, fallback: u32) -> [u8; 3] {
    let c = parse_color(s).unwrap_or(fallback);
    [(c >> 16) as u8, (c >> 8) as u8, c as u8]
}

/// The widest a title, clock or caption is drawn. They're within the picture, and a
/// graphics card can't take one much wider: the whole program would stop.
pub(super) const WIDEST: u32 = 8192;

/// A lower-third name title, in its look: a box with the name and a smaller
/// line under it, or one of the ready-made ones (`title_looks`).
pub fn render_title(cfg: &Graphic, canvas: (u32, u32)) -> RgbaImage {
    if !cfg.look.is_box() {
        return title_looks::render(cfg, canvas);
    }
    let (bold, regular) = fonts(&cfg.font);
    let ch = canvas.1 as f32;
    let has_sub = !cfg.subtitle.trim().is_empty();
    let sizes = |k: f32| ((ch * 0.048 * k).max(10.0), (ch * 0.032 * k).max(8.0), ch * 0.022 * k, (ch * 0.008 * k).max(2.0));
    let (title_px, sub_px, pad, bar) = sizes(1.0);
    let sides = pad * 2.0 + bar;
    let tw = text_width(&bold, title_px, &cfg.title);
    let sw = if has_sub { text_width(&regular, sub_px, &cfg.subtitle) } else { 0.0 };
    let set = cfg.width.clamp(0.05, 1.0) * canvas.0 as f32;
    let natural = tw.max(sw) + sides;
    let (k, w) = title_looks::sized(natural, natural, title_looks::short_name(title_px) + sides, set, canvas.0 as f32, title_looks::readable(canvas, title_px));
    let (title_px, sub_px, pad, bar) = sizes(k);
    let room = w - pad * 2.0 - bar + 1.0;
    let (title, subtitle) = (ellipsize(&bold, title_px, &cfg.title, room), ellipsize(&regular, sub_px, &cfg.subtitle, room));
    let w = w.ceil() as u32;
    let h = (pad * 2.0 + title_px * 1.05 + if has_sub { sub_px * 1.35 } else { 0.0 }).ceil() as u32;
    let box_rgb = rgb_of(&cfg.box_color, 0x101820);
    let text_rgb = rgb_of(&cfg.text_color, 0xffffff);
    let box_a = (cfg.box_opacity.clamp(0.0, 1.0) * 255.0) as u8;
    let mut img = RgbaImage::from_pixel(w.max(2), h.max(2), image::Rgba([box_rgb[0], box_rgb[1], box_rgb[2], box_a]));
    // Accent bar in the text colour.
    for y in 0..img.height() {
        for x in 0..(bar as u32).min(img.width()) {
            img.put_pixel(x, y, image::Rgba([text_rgb[0], text_rgb[1], text_rgb[2], 255]));
        }
    }
    let x = bar + pad;
    let ascent = bold.as_scaled(PxScale::from(title_px)).ascent();
    draw_text(&mut img, &bold, title_px, x, pad + ascent, &title, text_rgb);
    if has_sub {
        let sub_ascent = regular.as_scaled(PxScale::from(sub_px)).ascent();
        let dim = [((text_rgb[0] as u16 * 3 + box_rgb[0] as u16) / 4) as u8, ((text_rgb[1] as u16 * 3 + box_rgb[1] as u16) / 4) as u8, ((text_rgb[2] as u16 * 3 + box_rgb[2] as u16) / 4) as u8];
        draw_text(&mut img, &regular, sub_px, x, pad + title_px * 1.05 + sub_px * 0.25 + sub_ascent, &subtitle, dim);
    }
    shrunk(img, WIDEST)
}

/// A clock: an optional label over the time, in a box like a title's.
/// The box is sized for the widest digits so it doesn't twitch each second,
/// and grows for a longer time (see `title_looks::sized`): one from before
/// clocks did is drawn whole, and shown smaller to fit the width set for it.
pub fn render_clock(cfg: &Graphic, text: &str, over: bool, canvas: (u32, u32)) -> RgbaImage {
    let (bold, regular) = fonts(&cfg.font);
    let ch = canvas.1 as f32;
    let sizes = |k: f32| ((ch * 0.06 * k).max(12.0), (ch * 0.026 * k).max(8.0), ch * 0.018 * k);
    let (time_px, label_px, pad) = sizes(1.0);
    let widest: String = text.chars().map(|c| if c.is_ascii_digit() { '0' } else { c }).collect();
    let tw = |px: f32| text_width(&bold, px, &widest).max(text_width(&bold, px, text));
    let label = cfg.title.trim();
    let lw = if label.is_empty() { 0.0 } else { text_width(&regular, label_px, label) };
    let set = cfg.width.clamp(0.03, 1.0) * canvas.0 as f32;
    let natural = tw(time_px).max(lw) + pad * 2.0;
    let (k, w) = if cfg.grows {
        title_looks::sized(natural, natural, text_width(&bold, time_px, "00:00") + pad * 2.0, set, canvas.0 as f32, title_looks::readable(canvas, time_px))
    } else {
        (1.0, natural.max(set))
    };
    let (time_px, label_px, pad) = sizes(k);
    let label = ellipsize(&regular, label_px, label, w - pad * 2.0 + 1.0);
    let lw = text_width(&regular, label_px, &label);
    let w = w.ceil() as u32;
    let label_h = if label.is_empty() { 0.0 } else { label_px * 1.3 };
    let h = (pad * 2.0 + label_h + time_px * 1.0).ceil() as u32;
    let box_rgb = rgb_of(&cfg.box_color, 0x101820);
    let text_rgb = if over { [255, 92, 92] } else { rgb_of(&cfg.text_color, 0xffffff) };
    let box_a = (cfg.box_opacity.clamp(0.0, 1.0) * 255.0) as u8;
    let mut img = RgbaImage::from_pixel(w.max(2), h.max(2), image::Rgba([box_rgb[0], box_rgb[1], box_rgb[2], box_a]));
    // In the middle of the box, by the height of the digits and capitals.
    let digits = title_looks::cap_height(&bold) * time_px;
    let mut lines = digits;
    if !label.is_empty() {
        let capitals = title_looks::cap_height(&regular) * label_px;
        let gap = label_px * 0.75;
        lines += capitals + gap;
        let dim = [((text_rgb[0] as u16 * 3 + box_rgb[0] as u16) / 4) as u8, ((text_rgb[1] as u16 * 3 + box_rgb[1] as u16) / 4) as u8, ((text_rgb[2] as u16 * 3 + box_rgb[2] as u16) / 4) as u8];
        draw_text(&mut img, &regular, label_px, (w as f32 - lw) / 2.0, (h as f32 - lines) / 2.0 + capitals, &label, dim);
    }
    let x = (w as f32 - text_width(&bold, time_px, text)) / 2.0;
    draw_text(&mut img, &bold, time_px, x, (h as f32 + lines) / 2.0, text, text_rgb);
    shrunk(img, WIDEST)
}

/// Text sizes of a ticker band.
fn ticker_sizes(canvas: (u32, u32)) -> (f32, f32) {
    let ch = canvas.1 as f32;
    let text_px = (ch * 0.036).max(9.0);
    (text_px, (text_px * 1.9).ceil())
}

/// A ticker's label as it's drawn (in capitals, so it's measured in them).
fn ticker_label(cfg: &Graphic) -> String {
    cfg.subtitle.trim().to_uppercase()
}

pub fn ticker_label_width(cfg: &Graphic, canvas: (u32, u32)) -> f32 {
    let label = ticker_label(cfg);
    if label.is_empty() {
        return 0.0;
    }
    let (bold, _) = fonts(&cfg.font);
    let (text_px, _) = ticker_sizes(canvas);
    (text_width(&bold, text_px * 0.9, &label) + text_px * 1.6).ceil()
}

/// A ticker's band: the box, and its label at the left in the text
/// colour's box.
pub fn render_ticker_band(cfg: &Graphic, canvas: (u32, u32)) -> RgbaImage {
    let (bold, _) = fonts(&cfg.font);
    let (text_px, band_h) = ticker_sizes(canvas);
    let w = (cfg.width.clamp(0.05, 1.0) * canvas.0 as f32).ceil() as u32;
    let box_rgb = rgb_of(&cfg.box_color, 0x101820);
    let text_rgb = rgb_of(&cfg.text_color, 0xffffff);
    let box_a = (cfg.box_opacity.clamp(0.0, 1.0) * 255.0) as u8;
    let mut img = RgbaImage::from_pixel(w.max(2), band_h as u32, image::Rgba([box_rgb[0], box_rgb[1], box_rgb[2], box_a]));
    let label = ticker_label(cfg);
    if !label.is_empty() {
        let lw = ticker_label_width(cfg, canvas) as i32;
        super::text::fill_rect(&mut img, 0, 0, lw, band_h as i32, [text_rgb[0], text_rgb[1], text_rgb[2], 255]);
        let size = text_px * 0.9;
        let tw = text_width(&bold, size, &label);
        let ascent = bold.as_scaled(PxScale::from(size)).ascent();
        draw_text(&mut img, &bold, size, (lw as f32 - tw) / 2.0, (band_h + ascent * 0.72) / 2.0, &label, box_rgb);
    }
    img
}

/// The start of the moving text, as wide as the band, and how long one
/// pass of it is.
pub fn render_ticker_strip(cfg: &Graphic, canvas: (u32, u32)) -> (RgbaImage, f32) {
    let strip = TickerStrip::new(cfg, canvas, 0);
    (strip.draw(0.0, (cfg.width.clamp(0.05, 1.0) * canvas.0 as f32).ceil() as u32), strip.cycle)
}

/// A comment's words as up to four lines no wider than `max_w` pixels: what
/// doesn't fit in four ends with "…".
fn comment_lines(font: &super::text::Face, size: f32, text: &str, max_w: f32) -> Vec<String> {
    let mut lines = super::text::wrap(font, size, text, max_w);
    if lines.len() > 4 {
        let last = format!("{} {}", lines[3], lines[4]);
        lines.truncate(3);
        lines.push(ellipsize(font, size, &last, max_w));
    }
    lines
}

/// A viewer comment: the name in its colour over the message, in a box.
pub fn render_comment(c: &Comment, style: &crate::config::CommentsConfig, canvas: (u32, u32)) -> RgbaImage {
    let (bold, regular) = fonts(Path::new(""));
    let ch = canvas.1 as f32;
    let name_px = (ch * 0.03).max(8.0);
    let text_px = (ch * 0.036).max(9.0);
    let pad = ch * 0.02;
    let w = (style.width.clamp(0.05, 1.0) * canvas.0 as f32).ceil();
    // (More than ever shows. Someone could send a book.)
    let (text, author): (String, String) = (c.text.chars().take(600).collect(), c.author.chars().take(100).collect());
    let lines = comment_lines(&regular, text_px, &text, w - pad * 2.0);
    let h = (pad * 2.0 + name_px * 1.35 + lines.len().max(1) as f32 * text_px * 1.25).ceil() as u32;
    let box_rgb = rgb_of(&style.box_color, 0x1b1f2a);
    let text_rgb = rgb_of(&style.text_color, 0xffffff);
    let box_a = (style.box_opacity.clamp(0.0, 1.0) * 255.0) as u8;
    let mut img = RgbaImage::from_pixel(w as u32, h.max(2), image::Rgba([box_rgb[0], box_rgb[1], box_rgb[2], box_a]));
    let name_rgb = rgb_of(&c.color, 0x9b6bff);
    let bar = (ch * 0.006).max(2.0) as i32;
    super::text::fill_rect(&mut img, 0, 0, bar, h as i32, [name_rgb[0], name_rgb[1], name_rgb[2], 255]);
    let name = ellipsize(&bold, name_px, &author, w - pad * 2.0);
    let a = bold.as_scaled(PxScale::from(name_px)).ascent();
    draw_text(&mut img, &bold, name_px, pad, pad + a, &name, name_rgb);
    let right = super::text::reads_right(&text);
    let a2 = regular.as_scaled(PxScale::from(text_px)).ascent();
    for (k, l) in lines.iter().enumerate() {
        // (Arabic and Hebrew start each line at the right.)
        let x = if right { w - pad - text_width(&regular, text_px, l) } else { pad };
        draw_text(&mut img, &regular, text_px, x, pad + name_px * 1.35 + k as f32 * text_px * 1.25 + a2, l, text_rgb);
    }
    img
}

/// One title for the people on air: one person as they are; two or three
/// as "Maya Chen & Sam Lee" (roles the same way, when each has one, or the
/// one role they share); nobody for none, or more than three (too many
/// names to read, so it never guesses). Someone in two frames counts once.
fn together(everyone: &[(String, String)]) -> Option<(String, String)> {
    let mut people: Vec<(String, String)> = Vec::new();
    for (name, role) in everyone {
        match people.iter_mut().find(|p| p.0.to_lowercase() == name.to_lowercase()) {
            Some(p) if p.1.is_empty() => p.1 = role.clone(),
            Some(_) => {}
            None => people.push((name.clone(), role.clone())),
        }
    }
    fn join(v: &[&str]) -> String {
        match v {
            [] => String::new(),
            [one] => one.to_string(),
            [rest @ .., last] => format!("{} & {last}", rest.join(", ")),
        }
    }
    match people.len() {
        0 => None,
        1 => Some(people[0].clone()),
        2 | 3 => {
            let names: Vec<&str> = people.iter().map(|p| p.0.as_str()).collect();
            let roles: Vec<&str> = people.iter().map(|p| p.1.as_str()).collect();
            let role = if roles.iter().all(|r| *r == roles[0]) {
                roles[0].to_string()
            } else if roles.iter().all(|r| !r.is_empty()) {
                join(&roles)
            } else {
                String::new()
            };
            Some((join(&names), role))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scene that shows no graphics fades every one of them, and drops
    /// them once there's nothing left to draw.
    #[test]
    fn fading_all_graphics() {
        let img = Arc::new(RgbaImage::new(2, 2));
        let layer = |alpha: f32| GraphicLayer { key: (0, 0), image: img.clone(), rect: [0.0, 0.0, 1.0, 1.0], alpha, stream_only: false, uv: FULL_UV };
        let mut all = vec![layer(1.0), layer(0.5)];
        fade_all(&mut all, 1.0);
        assert_eq!(all.iter().map(|l| l.alpha).collect::<Vec<_>>(), vec![1.0, 0.5], "untouched when they all show");
        fade_all(&mut all, 0.5);
        assert_eq!(all.iter().map(|l| l.alpha).collect::<Vec<_>>(), vec![0.5, 0.25]);
        fade_all(&mut all, 0.0);
        assert!(all.is_empty());
    }

    #[test]
    fn two_people_share_one_title() {
        let p = |n: &str, r: &str| (n.to_string(), r.to_string());
        assert_eq!(together(&[]), None);
        assert_eq!(together(&[p("Maya Chen", "Host")]), Some(p("Maya Chen", "Host")));
        assert_eq!(together(&[p("Maya Chen", "Host"), p("Sam Lee", "Guest")]), Some(p("Maya Chen & Sam Lee", "Host & Guest")));
        assert_eq!(together(&[p("Maya Chen", "Guest"), p("Sam Lee", "Guest")]), Some(p("Maya Chen & Sam Lee", "Guest")));
        assert_eq!(together(&[p("Maya Chen", "Host"), p("Sam Lee", "")]), Some(p("Maya Chen & Sam Lee", "")));
        assert_eq!(together(&[p("A", ""), p("B", ""), p("C", "")]), Some(p("A, B & C", "")));
        assert_eq!(together(&[p("A", ""), p("B", ""), p("C", ""), p("D", "")]), None);
    }

    /// Two cameras on one person name them once (audit B10).
    #[test]
    fn the_same_person_in_two_frames_is_named_once() {
        let p = |n: &str, r: &str| (n.to_string(), r.to_string());
        assert_eq!(together(&[p("Maya", "Host"), p("Maya", "Host")]), Some(p("Maya", "Host")));
        assert_eq!(together(&[p("Maya Chen", ""), p("maya chen", "Host")]), Some(p("Maya Chen", "Host")), "whichever has the role");
        assert_eq!(together(&[p("Maya", "Host"), p("Sam", "Guest"), p("Maya", "Host")]), Some(p("Maya & Sam", "Host & Guest")));
        assert_eq!(together(&[p("A", ""), p("B", ""), p("A", ""), p("C", "")]), Some(p("A, B & C", "")), "three people in four frames");
    }

    /// Cut to while the last person's title is still up: they get their own
    /// full time, not what's left of it (audit B4).
    #[test]
    fn someone_new_is_named_for_their_full_time() {
        let g = Graphics::new(&[Graphic { auto_secs: 6, ..Graphic::names("Names") }], (1280, 720), Timers::new());
        g.set_people(vec![Person { name: "Ana Diaz".into(), ..Default::default() }, Person { name: "Ben Ito".into(), ..Default::default() }]);
        let nobody = |_: &str| None;
        let on = |g: &Graphics| g.items.lock_ok().first().filter(|i| i.visible).map(|i| i.cfg.title.clone());
        let ms = 1_000_000;
        let t = clock::now();
        g.follow(&[0], t, &nobody);
        assert_eq!(on(&g).as_deref(), Some("Ana Diaz"));
        g.follow(&[1], t + 5_500 * ms, &nobody);
        assert_eq!(on(&g).as_deref(), Some("Ben Ito"));
        g.follow(&[1], t + 6_500 * ms, &nobody);
        assert_eq!(on(&g).as_deref(), Some("Ben Ito"), "past Ana's six seconds, within Ben's");
        g.follow(&[1], t + 11_400 * ms, &nobody);
        assert_eq!(on(&g).as_deref(), Some("Ben Ito"));
        g.follow(&[1], t + 11_600 * ms, &nobody);
        assert_eq!(on(&g), None, "off after his own six");
        // Switched on by its button it stays on through cuts, as before.
        g.set_visible(0, true);
        g.follow(&[0], t + 13_000 * ms, &nobody);
        g.follow(&[0], t + 30_000 * ms, &nobody);
        assert_eq!(on(&g).as_deref(), Some("Ana Diaz"));
    }

    /// A new name for a graphic doesn't take it off the picture, and its
    /// countdown carries on (audit I2); any other graphic starts off.
    #[test]
    fn renaming_a_graphic_keeps_it_on_air() {
        let title = |name: &str, text: &str| Graphic { fade_ms: 0, ..Graphic::title(name, text, "Host") };
        let break_in = |name: &str| Graphic { seconds: 120, fade_ms: 0, ..Graphic::clock(name, crate::config::ClockKind::Countdown, "Back in") };
        let g = Graphics::new(&[title("Titel", "Maya"), break_in("Brake")], (1280, 720), Timers::new());
        g.set_visible(0, true);
        g.set_visible(1, true);
        g.timers.start("Brake");
        g.timers.inner_for_tests_shift("Brake", std::time::Duration::from_secs(30));
        let on = |g: &Graphics| g.list().into_iter().filter(|x| x.1).map(|x| x.0).collect::<Vec<_>>();
        g.update(&[title("Title", "Maya"), break_in("Brake")]);
        assert_eq!(on(&g), ["Title", "Brake"]);
        g.update(&[title("Title", "Maya"), break_in("Break")]);
        assert_eq!(on(&g), ["Title", "Break"]);
        assert_eq!(g.clock_text(1).unwrap().0, "1:30", "counting on");
        assert!(g.timers.running("Break") && !g.timers.running("Brake"));
        // How long it was on is counted under both names.
        let t = clock::now();
        let log = g.on_air(0, t + 1_000_000_000);
        assert_eq!(log.iter().map(|o| (o.name.as_str(), o.showings.len())).collect::<Vec<_>>(), [("Titel", 1), ("Brake", 1), ("Title", 1), ("Break", 1)]);
        // Another show's graphics, as many of them: none comes on by itself.
        g.update(&[title("Guest", "Sam"), Graphic { seconds: 600, ..break_in("Starting") }]);
        assert!(on(&g).is_empty(), "{:?}", on(&g));
        assert_eq!(g.clock_text(1).unwrap().0, "10:00");
        // Two alike: which one it was can't be told, so neither.
        g.update(&[title("A", "Sam"), title("B", "Sam")]);
        g.set_visible(0, true);
        g.update(&[title("C", "Sam"), title("D", "Sam")]);
        assert!(on(&g).is_empty(), "{:?}", on(&g));
    }

    /// A logo given a running clock's name (but for capitals) leaves the
    /// clock's time alone.
    #[test]
    fn only_a_clock_takes_its_timer_along() {
        let clock = Graphic { seconds: 120, ..Graphic::clock("Break", crate::config::ClockKind::Countdown, "Back in") };
        let logo = |name: &str| Graphic::title(name, "Acme", "");
        let g = Graphics::new(&[clock.clone(), logo("Logo")], (1280, 720), Timers::new());
        g.timers.start("Break");
        assert_eq!(g.update(&[clock, logo("break")]), [("Logo".to_string(), "break".to_string())]);
        assert!(g.timers.running("Break"));
    }

    /// A title that names whoever is on air is switched on, and renamed
    /// while nobody is: still switched on (audit I2).
    #[test]
    fn renaming_a_name_title_keeps_it_switched_on() {
        let g = Graphics::new(&[Graphic::names("Names")], (1280, 720), Timers::new());
        g.set_people(vec![Person { name: "Ana".into(), ..Default::default() }, Person::default()]);
        let t = clock::now();
        g.follow(&[0], t, &|_| None);
        g.set_visible(0, true);
        g.follow(&[1], t + 20_000_000_000, &|_| None);
        g.update(&[Graphic::names("Name title")]);
        assert_eq!(g.follow_state(0).map(|s| (s.0, s.1)), Some((false, true)));
        g.follow(&[0], t + 21_000_000_000, &|_| None);
        assert_eq!(g.follow_state(0).map(|s| (s.0, s.1)), Some((true, true)));
    }

    /// A picture too big for the graphics card is made smaller all round
    /// (audit B12).
    #[test]
    fn big_logos_keep_their_shape() {
        let dir = std::env::temp_dir().join(format!("cutaway-logo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (w, h, want) in [(6000, 1500, (4096, 1024)), (300, 6000, (205, 4096)), (9000, 1, (4096, 1)), (4096, 200, (4096, 200))] {
            let p = dir.join(format!("{w}x{h}.png"));
            RgbaImage::new(w, h).save(&p).unwrap();
            assert_eq!(load_image(&p).unwrap().dimensions(), want, "{w}x{h}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// White, with black where it's see-through, made smaller: its edge is as
    /// white as it is solid, not grey.
    #[test]
    fn a_big_logo_has_no_dark_edge() {
        let p = std::env::temp_dir().join(format!("cutaway-logo-edge-{}.png", std::process::id()));
        RgbaImage::from_fn(6001, 40, |x, _| if x < 3000 { image::Rgba([255, 255, 255, 255]) } else { image::Rgba([0, 0, 0, 0]) }).save(&p).unwrap();
        let img = load_image(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert_eq!(img.width(), 4096);
        assert!(img.pixels().any(|p| p[3] > 20 && p[3] < 235), "a soft edge");
        assert!(img.pixels().all(|p| p[0].abs_diff(p[3]) <= 1), "a grey edge: {:?}", img.pixels().find(|p| p[0].abs_diff(p[3]) > 1));
    }

    /// A page of text pasted into a title at 4K is still something the
    /// graphics card can take (audit B1).
    #[test]
    fn a_very_long_title_isnt_too_wide_to_draw() {
        let words = "Author, speaker and professor of modern history ".repeat(9);
        let canvas = (3840, 2160);
        let img = render_title(&Graphic::title("T", &words, "Guest"), canvas);
        assert_eq!(img.width(), 3456, "in the picture's safe area");
        let img = render_clock(&Graphic::clock("C", crate::config::ClockKind::Time, &words), "19:30", false, canvas);
        assert!(img.width() <= 3456, "{}", img.width());
    }

    /// A ticker's label sits inside its box, in the middle, at every size
    /// (audit B7: it's drawn in capitals, so measured in them).
    #[test]
    fn a_tickers_label_fits_its_box() {
        for canvas in [(1280, 720), (1920, 1080), (3840, 2160)] {
            for label in ["Now", "Breaking news", "Tonight on the show", "Follow us on social", "COMING UP"] {
                let cfg = Graphic { box_opacity: 1.0, ..Graphic::ticker("Ticker", "News", label) };
                let img = render_ticker_band(&cfg, canvas);
                let lw = ticker_label_width(&cfg, canvas) as u32;
                let paper = *img.get_pixel(0, 0);
                let inked = |x: u32| (0..img.height()).any(|y| *img.get_pixel(x, y) != paper);
                let left = (0..lw).take_while(|x| !inked(*x)).count() as i32;
                let right = (0..lw).rev().take_while(|x| !inked(*x)).count() as i32;
                let gap = (ticker_sizes(canvas).0 * 0.8) as i32;
                assert!(left > gap / 2 && right > gap / 2 && (left - right).abs() <= gap / 3, "{label:?} at {canvas:?}: {left} left, {right} right");
            }
        }
    }

    /// A comment too long for its box says so, and a long address stays
    /// inside it (audit M15).
    #[test]
    fn long_comments_are_shortened_in_their_box() {
        let (_, font) = fonts(Path::new(""));
        let (px, w) = (38.0, 700.0);
        let lines = |t: &str| comment_lines(&font, px, t, w);
        let fits = |l: &[String]| l.iter().all(|l| text_width(&font, px, l) <= w);
        assert_eq!(lines("Hello from Perth"), ["Hello from Perth"]);
        let long = lines(&"loving the show tonight, everyone here says hi ".repeat(8));
        assert!(long.len() == 4 && long[3].ends_with('…') && fits(&long), "{long:?}");
        assert!(!long[..3].iter().any(|l| l.contains('…')));
        let link = format!("look: https://example.com/{} nice", "abc123".repeat(12));
        let l = lines(&link);
        assert!(fits(&l), "{l:?}");
        assert_eq!(l.concat().replace(' ', ""), link.replace(' ', ""), "all of it there");
        let four = lines(&"W".repeat(60));
        assert!(four.len() <= 4 && fits(&four), "{four:?}");
    }

    #[test]
    fn names_follow_whoever_is_on_air() {
        let g = Graphics::new(&[Graphic { auto_secs: 5, ..Graphic::names("Names") }], (1280, 720), Timers::new());
        g.set_people(vec![
            Person { name: "Ana Diaz".into(), role: "Host".into(), guest: None },
            Person::default(),
            Person { guest: Some("k3x9".into()), role: "Guest".into(), ..Default::default() },
        ]);
        let guest = |id: &str| (id == "k3x9").then(|| "Sam Lee".to_string());
        let title = |g: &Graphics| g.items.lock_ok()[0].cfg.title.clone();
        let on = |g: &Graphics| g.items.lock_ok()[0].visible;
        let s = 1_000_000_000;
        let t = clock::now();
        g.follow(&[0], t, &guest);
        assert!(on(&g), "comes on by itself for someone new");
        assert_eq!(title(&g), "Ana Diaz");
        g.follow(&[0], t + 4 * s, &guest);
        assert!(on(&g));
        g.follow(&[0], t + 6 * s, &guest);
        assert!(!on(&g), "off after its seconds");
        // Nobody named on air, then Ana again soon after: not named again.
        g.follow(&[1], t + 7 * s, &guest);
        g.follow(&[0], t + 8 * s, &guest);
        assert!(!on(&g));
        // A guest, by the name they typed.
        g.follow(&[2], t + 9 * s, &guest);
        assert!(on(&g));
        assert_eq!(title(&g), "Sam Lee");
        // Its button: off ends the showing; on stays on through cuts, but
        // only while someone named is on air.
        g.set_visible(0, false);
        assert!(!on(&g) && !g.is_visible(0));
        g.set_visible(0, true);
        assert!(on(&g));
        g.follow(&[1], t + 20 * s, &guest);
        assert!(!on(&g) && g.is_visible(0), "nobody on air: hidden, still wanted");
        g.follow(&[0], t + 21 * s, &guest);
        assert!(on(&g));
        assert_eq!(title(&g), "Ana Diaz");
        let log = g.on_air(t, t + 30 * s);
        assert_eq!(log[0].showings.len(), 3);
    }

    /// Maya's and Ben's close-ups side by side. Maya bends down for a while
    /// and can't be told: nobody's named, and no title comes up unasked, then
    /// or when she's back.
    #[test]
    fn someone_unsure_brings_no_title_up() {
        let g = Graphics::new(&[Graphic { auto_secs: 6, again_after_min: 0, fade_ms: 0, ..Graphic::names("Names") }], (1280, 720), Timers::new());
        let one = |n: &str| Person { name: n.into(), ..Default::default() };
        g.set_people(vec![one("Maya"), one("Ben"), Person::default()]);
        let nobody = |_: &str| None;
        let shows = |g: &Graphics| {
            let items = g.items.lock_ok();
            items[0].visible.then(|| items[0].cfg.title.clone())
        };
        let (s, t) = (1_000_000_000, clock::now());
        g.follow_sure(&[0, 1], &[0], t, &nobody);
        assert_eq!(shows(&g), None, "not found yet");
        g.follow_sure(&[0, 1], &[], t + s, &nobody);
        assert_eq!(shows(&g).as_deref(), Some("Maya & Ben"), "once it's sure");
        // While it's up: it goes, rather than say only Ben is there.
        g.follow_sure(&[0, 1], &[0], t + 2 * s, &nobody);
        assert_eq!(shows(&g), None);
        g.follow_sure(&[0, 1], &[], t + 3 * s, &nobody);
        assert_eq!(shows(&g).as_deref(), Some("Maya & Ben"), "the rest of its time");
        g.follow_sure(&[0, 1], &[], t + 8 * s, &nobody);
        assert_eq!(shows(&g), None, "its time is up");
        for k in 0..5 {
            g.follow_sure(&[0, 1], &[0], t + (600 + k * 10) * s, &nobody);
            assert_eq!(shows(&g), None, "no Ben unasked");
            g.follow_sure(&[0, 1], &[], t + (604 + k * 10) * s, &nobody);
            assert_eq!(shows(&g), None, "nor both again");
        }
        // Taken again: named again. Somebody without a name is no reason not to.
        g.follow_sure(&[1, 2], &[2], t + 700 * s, &nobody);
        assert_eq!(shows(&g).as_deref(), Some("Ben"));
        // Switched on by its button, it's off while it's unsure.
        g.set_visible(0, true);
        g.follow_sure(&[0], &[0], t + 720 * s, &nobody);
        assert_eq!(shows(&g), None);
        g.follow_sure(&[0], &[], t + 721 * s, &nobody);
        assert_eq!(shows(&g).as_deref(), Some("Maya"));
    }

    /// Small pictures of the vertical version keep clear of what shows, not
    /// of a logo that's never switched on.
    #[test]
    fn only_what_shows_takes_up_a_corner() {
        let clock = Graphic { visible: false, fade_ms: 1000, ..Graphic::clock("Clock", crate::config::ClockKind::Time, "") };
        let page = Graphic { kind: GraphicKind::Web, visible: true, x: 0.05, y: 0.05, width: 0.2, ..clock.clone() };
        let g = Graphics::new(&[clock], (1280, 720), Timers::new());
        assert!(g.corner_places(clock::now()).is_empty(), "off");
        g.set_visible(0, true);
        let t = g.items.lock_ok()[0].changed_at;
        let half = g.corner_places(t + 500_000_000);
        assert!(half.len() == 1 && (half[0].1 - 0.5).abs() < 0.01, "{half:?}");
        assert_eq!(g.corner_places(t + 2_000_000_000)[0].1, 1.0);
        // A page that hasn't loaded yet has its place already.
        g.items.lock_ok()[0].cfg = page;
        g.items.lock_ok()[0].image = None;
        assert_eq!(g.corner_places(t + 2_000_000_000).len(), 1);
    }

    #[test]
    fn editing_graphics_doesnt_name_someone_again() {
        let names = Graphic { auto_secs: 5, again_after_min: 0, ..Graphic::names("Names") };
        let lower = Graphic::title("Lower third", "Episode 12", "");
        let g = Graphics::new(&[names.clone(), lower.clone()], (1280, 720), Timers::new());
        g.set_people(vec![Person { name: "Alex Kim".into(), role: "Host".into(), guest: None }, Person { name: "Sam Lee".into(), ..Default::default() }]);
        let nobody = |_: &str| None;
        let title = |g: &Graphics| g.items.lock_ok()[0].cfg.title.clone();
        let on = |g: &Graphics| g.items.lock_ok()[0].visible;
        let s = 1_000_000_000;
        let t = clock::now();
        g.follow(&[0], t, &nobody);
        assert!(on(&g) && title(&g) == "Alex Kim");
        g.follow(&[0], t + 6 * s, &nobody);
        assert!(!on(&g), "off after its seconds");
        // A typo fixed in the lower third, then the name title's look changed.
        g.update(&[names.clone(), Graphic::title("Lower third", "Episode 13", "")]);
        g.follow(&[0], t + 7 * s, &nobody);
        g.update(&[Graphic { fade_ms: 250, ..names.clone() }, lower.clone()]);
        assert_eq!(title(&g), "Alex Kim", "still names who's on air");
        g.follow(&[0], t + 8 * s, &nobody);
        assert!(!on(&g), "Alex isn't new on air: not named again");
        assert_eq!(title(&g), "Alex Kim");
        // Someone new still is.
        g.follow(&[1], t + 9 * s, &nobody);
        assert!(on(&g) && title(&g) == "Sam Lee");
    }

    #[test]
    fn titles_render_and_fade() {
        let cfg = Graphic { fade_ms: 1000, ..Graphic::title("Host", "Alex Morgan", "Presenter") };
        let img = render_title(&cfg, (1920, 1080));
        assert!(img.width() >= (0.36 * 1920.0) as u32 && img.height() > 60, "{}x{}", img.width(), img.height());
        // Text was drawn: some pixels are near white.
        assert!(img.pixels().filter(|p| p[0] > 200 && p[1] > 200).count() > 500);

        let g = Graphics::new(&[cfg.clone(), Graphic { name: "Bug".into(), ..Default::default() }], (1920, 1080), Timers::new());
        assert_eq!(g.list()[1].2.as_deref(), Some("choose an image file"));
        assert!(g.layers(clock::now()).is_empty());
        g.set_visible(0, true);
        let t = clock::now() - VIDEO_LATENCY;
        let a_half = g.layers(t + 500_000_000)[0].alpha;
        assert!((a_half - 0.5).abs() < 0.05, "{a_half}");
        assert!((g.layers(t + 2_000_000_000)[0].alpha - 1.0).abs() < 1e-6);
        // Editing the text redraws it.
        let before = g.layers(t + 2_000_000_000)[0].key;
        g.set_text(0, "Sam Lee", "Guest");
        assert_ne!(g.layers(t + 2_000_000_000)[0].key, before);
    }

    /// Changing the show's colours redraws the graphics that follow them,
    /// on air, and only those.
    #[test]
    fn show_colours_reach_only_the_graphics_that_follow_them() {
        use crate::config::{ClockKind, Config, ShowColors, TitleLook};
        let mut cfg = Config::default();
        cfg.graphics = vec![
            Graphic { look: TitleLook::TwoTone, ..Graphic::title("Follows", "Maya", "Host") },
            Graphic { use_show_colors: false, look: TitleLook::TwoTone, ..Graphic::title("Own", "Maya", "Host") },
            Graphic::clock("Clock", ClockKind::Stopwatch, ""),
            Graphic::ticker("Ticker", "News", "Now"),
        ];
        for g in &mut cfg.graphics {
            g.fade_ms = 0;
            g.visible = true;
        }
        let g = Graphics::new(&cfg.colored_graphics(), (1280, 720), Timers::new());
        let keys = |g: &Graphics| g.layers(clock::now()).into_iter().map(|l| l.key).collect::<Vec<_>>();
        let before = keys(&g);
        assert_eq!(before.len(), 5, "the ticker is its band and its text");
        cfg.show_colors = ShowColors { text: "#00ff00".into(), background: "#400040".into(), accent: "#0000ff".into() };
        g.update(&cfg.colored_graphics());
        let after = keys(&g);
        let changed: Vec<bool> = before.iter().zip(&after).map(|(a, b)| a != b).collect();
        assert_eq!(changed, [true, false, true, true, true]);
        let has = |i: usize, c: [u8; 3]| g.layers(clock::now())[i].image.pixels().filter(|p| multiply(RgbaImage::from_pixel(1, 1, image::Rgba([c[0], c[1], c[2], p[3]]))).get_pixel(0, 0) == *p).filter(|p| p[3] > 0).count() > 20;
        assert!(has(0, [0, 255, 0]) && has(0, [0x40, 0, 0x40]) && has(0, [0, 0, 255]), "text, background and accent");
        assert!(!has(1, [0, 255, 0]) && !has(1, [0, 0, 255]));
        assert!(has(2, [0, 255, 0]) && has(2, [0x40, 0, 0x40]));
        assert!(has(3, [0, 255, 0]) && has(3, [0x40, 0, 0x40]));
        // Its text changed live keeps the show's colours.
        g.set_text(0, "Sam", "Guest");
        assert!(has(0, [0, 255, 0]) && has(0, [0, 0, 255]));
    }

    #[test]
    fn names_follow_people_in_every_look_and_motion() {
        use crate::config::{Motion, TitleLook};
        for look in TitleLook::ALL {
            for motion in Motion::ALL {
                let g = Graphics::new(&[Graphic { look, motion, fade_ms: 1000, ..Graphic::names("Names") }], (1280, 720), Timers::new());
                g.set_people(vec![Person { name: "Ana Diaz".into(), role: "Host".into(), guest: None }, Person { name: "Sam Lee".into(), ..Default::default() }]);
                let t = clock::now();
                g.follow(&[0], t, &|_| None);
                let half = g.layers(t + 500_000_000);
                assert!(half[0].alpha > 0.4, "{look:?} {motion:?} coming on");
                let ana = g.layers(t + 1_000_000_000)[0].clone();
                let img = (ana.image.width(), ana.image.height());
                assert_eq!(ana.rect, place(&g.items.lock_ok()[0].cfg, img, (1280, 720)), "{look:?} {motion:?} lands in place");
                g.follow(&[1], t + 1_100_000_000, &|_| None);
                let sam = g.layers(t + 1_200_000_000)[0].clone();
                assert!(sam.key != ana.key && sam.image.height() < ana.image.height(), "{look:?}: one line now");
                assert_eq!(g.layers(t + 1_300_000_000)[0].key, sam.key, "no redraw while nothing changes");
            }
        }
    }

    #[test]
    fn motions_land_in_place() {
        use crate::config::Motion;
        let rect = [0.05, 0.75, 0.3, 0.1];
        for m in Motion::ALL {
            let on = motion(m, 1.0, rect, 0.9);
            assert_eq!((on.rect, on.uv), (rect, FULL_UV), "{m:?} ends where it's set");
            assert!((on.alpha - 0.9).abs() < 1e-6, "{m:?} at its opacity");
            assert!(motion(m, 0.0, rect, 0.9).alpha == 0.0 || m == Motion::Slide, "{m:?} starts unseen");
        }
        // A slide starts off the picture, from the nearer side.
        let s = motion(Motion::Slide, 0.0, rect, 1.0);
        assert!(s.rect[0] + s.rect[2] <= 0.0, "{:?}", s.rect);
        let s = motion(Motion::Slide, 0.0, [0.7, 0.05, 0.25, 0.1], 1.0);
        assert!(s.rect[0] >= 1.0, "{:?}", s.rect);
        // A wipe shows the left part, unstretched.
        let w = motion(Motion::Wipe, 0.5, rect, 1.0);
        assert!((w.rect[2] / rect[2] - w.uv[2]).abs() < 1e-6 && w.uv[2] > 0.5 && w.uv[2] < 1.0);
        // Halfway, a slide is mostly there (it lands gently).
        let s = motion(Motion::Slide, 0.5, rect, 1.0);
        assert!(s.rect[0] > -0.05 && s.rect[0] < rect[0]);
    }

    #[test]
    fn clocks_redraw_as_they_change() {
        let mut clock = Graphic::clock("Countdown", crate::config::ClockKind::Countdown, "Back in");
        clock.seconds = 120;
        clock.fade_ms = 0;
        let timers = Timers::new();
        let g = Graphics::new(&[clock.clone()], (1280, 720), timers.clone());
        assert_eq!(g.clock_text(0).unwrap().0, "2:00");
        g.set_visible(0, true);
        let t = clock::now();
        let first = g.layers(t)[0].clone();
        assert_eq!(g.layers(t)[0].key, first.key, "no change, no redraw");
        // Started: the text (and picture) change; the box stays the same size.
        timers.start("Countdown");
        timers.inner_for_tests_shift("Countdown", std::time::Duration::from_secs(3));
        let next = g.layers(t)[0].clone();
        assert_ne!(next.key, first.key);
        assert_eq!(g.clock_text(0).unwrap().0, "1:57");
        assert_eq!((next.image.width(), next.image.height()), (first.image.width(), first.image.height()));
        assert!(first.image.pixels().filter(|p| p[0] > 200 && p[1] > 200).count() > 200, "digits drawn");
    }

    #[test]
    fn tickers_scroll_and_comments_show() {
        let mut t = Graphic::ticker("Ticker", "Next week: live from the studio\nFollow us @show", "Coming up");
        t.fade_ms = 0;
        t.speed = 6.0;
        let g = Graphics::new(&[t], (1280, 720), Timers::new());
        g.set_visible(0, true);
        let now = clock::now();
        let a = g.layers(now);
        assert_eq!(a.len(), 2, "the band and its moving text");
        let (band, text) = (&a[0], &a[1]);
        assert_eq!(band.uv, FULL_UV);
        assert!(text.rect[0] > 0.05, "text starts right of the label: {}", text.rect[0]);
        assert!((text.rect[0] + text.rect[2] - 1.0).abs() < 1e-3, "and runs to the band's end");
        // Half a second later it has moved (and the picture is the same).
        let b = g.layers(now + 500_000_000);
        assert_eq!(b[1].key, text.key, "no redraw to move");
        let moved_px = (b[1].uv[0] - text.uv[0]).rem_euclid(1.0) * text.image.width() as f32;
        assert!((moved_px - 64.0).abs() < 2.0 || moved_px > text.image.width() as f32 / 2.0, "6 widths a minute is 64 px in half a second: {moved_px}");
        assert!(text.uv[2] <= 1.0 + 1e-4, "never past the strip's end");
        // New text redraws the strip.
        g.set_ticker_text(0, "Breaking");
        assert_ne!(g.layers(now)[1].key, text.key);

        // A comment fades in, then out.
        let style = crate::config::CommentsConfig { fade_ms: 0, ..Default::default() };
        g.set_comment(Some(&Comment { author: "viewer42".into(), text: "Loving the show! Where did you get that microphone?".into(), color: "#ff5500".into() }), &style);
        assert!(g.comment_showing());
        let l = g.layers(clock::now());
        let c = l.iter().find(|l| l.key.0 == COMMENT_KEY).expect("the comment");
        assert!(c.image.pixels().filter(|p| p[0] > 200 && p[1] < 120).count() > 50, "the name in its colour");
        g.set_comment(None, &style);
        assert!(!g.comment_showing());
        assert!(g.layers(clock::now()).iter().all(|l| l.key.0 != COMMENT_KEY));
    }

    /// A clock with more digits keeps its size and widens (audit M6), and
    /// what's in the box is in the middle of it (audit M17).
    #[test]
    fn clocks_keep_their_size_and_sit_in_the_middle() {
        use crate::config::ClockKind;
        let canvas = (1920, 1080);
        for label in ["", "Back in"] {
            let cfg = Graphic { box_opacity: 1.0, ..Graphic::clock("C", ClockKind::Time, label) };
            let img = |text: &str| render_clock(&cfg, text, false, canvas);
            let (short, long) = (img("9:59"), img("10:59:59 PM"));
            assert_eq!(short.height(), long.height(), "{label}");
            assert!(long.width() > short.width() && short.width() == 288);
            let at = place(&cfg, long.dimensions(), canvas);
            assert!((at[0] + at[2] - 0.95).abs() < 0.002, "its right edge stays: {at:?}");
            for i in [&short, &long] {
                let paper = *i.get_pixel(0, 0);
                let inked = |y: u32| (0..i.width()).any(|x| *i.get_pixel(x, y) != paper);
                let above = (0..i.height()).take_while(|y| !inked(*y)).count() as i32;
                let below = (0..i.height()).rev().take_while(|y| !inked(*y)).count() as i32;
                assert!((above - below).abs() <= 3, "{label:?}: {above} above, {below} below");
            }
        }
    }

    /// Two thousand letters at 4K, all the way round: every part of the band
    /// has the right part of the text, from pictures the graphics card can
    /// take (audit B14).
    #[test]
    fn long_tickers_are_whole_all_the_way_round() {
        let text: Vec<String> = (1..).map(|n| format!("{n}. The council meets tonight about the new harbour bridge")).take(36).collect();
        for canvas in [(3840, 2160), (1920, 1080)] {
            let cfg = Graphic { fade_ms: 0, ..Graphic::ticker("Ticker", &text.join("\n"), "Now") };
            assert!(cfg.title.chars().count() > 2000);
            let g = Graphics::new(&[Graphic { visible: true, ..cfg.clone() }], canvas, Timers::new());
            let whole = TickerStrip::new(&cfg, canvas, 0);
            let label = ticker_label_width(&cfg, canvas);
            let shown = canvas.0 as f32 - label;
            let speed = cfg.speed / 60.0 * canvas.0 as f32;
            for k in 0..60 {
                let t = (whole.cycle as f64 * k as f64 / 60.0 / speed as f64 * 1e9) as Ns;
                let phase = ((t as f64 / 1e9 * speed as f64) % whole.cycle as f64) as f32;
                let layers = g.layers(t);
                let mut x = label;
                for l in &layers[1..] {
                    assert!(l.image.width() <= 8192);
                    let (from, w) = (l.rect[0] * canvas.0 as f32, l.rect[2] * canvas.0 as f32);
                    assert!((from - x).abs() < 0.02, "no gap: {from} after {x}");
                    let (u0, u1) = (l.uv[0] * l.image.width() as f32, l.uv[2] * l.image.width() as f32);
                    assert!((u1 - u0 - w).abs() < 0.05 && u0 >= 0.0 && u1 <= l.image.width() as f32, "not stretched: {w} from {u0} to {u1}");
                    // The same letters as the text has there.
                    let at = phase + from - label;
                    let (a, cut) = (at.ceil(), (u0 + at.ceil() - at).round() as u32);
                    let n = 40.min(w as u32 - 1);
                    let want = whole.draw(a, n);
                    let got = image::imageops::crop_imm(&*l.image, cut, 0, n, want.height()).to_image();
                    let off = want.pixels().zip(got.pixels()).filter(|(a, b)| a[3].abs_diff(b[3]) > 24).count();
                    assert!(off < 20, "at {k} of 60: {off} pixels differ");
                    x = from + w;
                }
                assert!((x - label - shown).abs() < 0.05, "to the band's end: {x}");
            }
            // Only what's showing is kept.
            let kept = g.items.lock_ok()[0].strip.as_ref().unwrap().pieces.iter().flatten().count();
            assert!(kept <= 3, "{kept}");
        }
    }

    /// Moving or fading a logo doesn't read its file again or send it to the
    /// graphics card again (audit B13); a file that changed is picked up.
    #[test]
    fn a_logo_is_read_once() {
        let p = std::env::temp_dir().join(format!("cutaway-once-{}.png", std::process::id()));
        RgbaImage::new(40, 20).save(&p).unwrap();
        let logo = Graphic { image: p.clone(), visible: true, fade_ms: 0, ..Default::default() };
        let g = Graphics::new(&[logo.clone()], (1280, 720), Timers::new());
        let first = g.layers(clock::now())[0].clone();
        let moved = Graphic { x: 0.3, opacity: 0.5, ..logo.clone() };
        g.update(&[moved.clone()]);
        let now = g.layers(clock::now())[0].clone();
        assert!(Arc::ptr_eq(&first.image, &now.image) && now.key == first.key && now.rect[0] == 0.3);
        // Another picture under the same name: seen at the next change.
        RgbaImage::new(30, 30).save(&p).unwrap();
        g.update(&[Graphic { x: 0.4, ..moved }]);
        let now = g.layers(clock::now())[0].clone();
        assert_eq!(now.image.dimensions(), (30, 30));
        assert_ne!(now.key, first.key);
        std::fs::remove_file(&p).unwrap();
        g.update(&[logo]);
        assert!(g.list()[0].2.is_some(), "gone: says so");
    }

    /// New clocks go where nothing is (audit M12).
    #[test]
    fn new_clocks_land_clear_of_other_graphics() {
        use crate::config::ClockKind;
        let canvas = (1920, 1080);
        let p = std::env::temp_dir().join(format!("cutaway-corner-{}.png", std::process::id()));
        RgbaImage::new(200, 100).save(&p).unwrap();
        let clock = |name: &str| Graphic::clock(name, ClockKind::Time, "");
        let mut all: Vec<Graphic> = Vec::new();
        assert_eq!(place_new_clock(clock("A"), &all, canvas), clock("A"), "top right when it's free");
        all.push(Graphic { image: p.clone(), ..Default::default() });
        all.push(Graphic::web("Alerts", "https://example.com"));
        for name in ["A", "B", "C", "D"] {
            let new = place_new_clock(clock(name), &all, canvas);
            let at = |g: &Graphic| place(g, if g.kind == GraphicKind::Image { (200, 100) } else { render_clock(g, "00:00", false, canvas).dimensions() }, canvas);
            assert!(all.iter().filter(|g| g.kind != GraphicKind::Web).all(|g| !overlap(at(g), at(&new))), "{name}: {:?}", at(&new));
            all.push(new);
        }
        assert_eq!((all[2].x, all[2].y), (0.05, 0.05), "then top left");
        std::fs::remove_file(&p).unwrap();
    }

    /// A new show's comments sit above a name title however long they are;
    /// a saved show's stay where they were (audit M12).
    #[test]
    fn comments_land_clear_of_titles() {
        use crate::config::CommentsConfig;
        let title = Graphic { fade_ms: 0, visible: true, ..Graphic::title("T", "Maya Chen", "Host") };
        let words = "loving the show tonight, everyone here says hi ";
        let shown = |style: CommentsConfig, title: &Graphic, n: usize| {
            let g = Graphics::new(&[title.clone()], (1920, 1080), Timers::new());
            let style = CommentsConfig { fade_ms: 0, ..style };
            g.set_comment(Some(&Comment { author: "ana".into(), text: words.repeat(n), color: "#ff5500".into() }), &style);
            let l = g.layers(clock::now());
            (l[0].rect, l.last().unwrap().rect)
        };
        for n in [1, 3, 8] {
            let (t, c) = shown(CommentsConfig::default(), &title, n);
            assert!(!overlap(t, c) && (c[1] + c[3] - 0.74).abs() < 0.001, "{n}: {c:?}");
            // A title someone keeps higher up: above that.
            let (t, c) = shown(CommentsConfig::default(), &Graphic { y: 0.6, ..title.clone() }, n);
            assert!(!overlap(t, c) && c[1] > 0.0, "{n}: {c:?} {t:?}");
            let old = CommentsConfig { y: 0.62, y_is_bottom: false, ..Default::default() };
            assert_eq!(shown(old, &title, n).1[1], 0.62);
        }
    }

    // (Other languages' letters are written as codes here: a test in
    // `ui::fonts` checks that the app's own fonts have every letter in the
    // app's own words.)

    /// Finding the font for a name takes longer than the title's few seconds
    /// on screen: they start when it can be seen.
    #[test]
    fn a_name_that_waits_for_its_font_still_gets_its_time() {
        const SEC: Ns = 1_000_000_000;
        let g = Graphics::new(&[Graphic { fade_ms: 0, auto_secs: 6, ..Graphic::names("Names") }], (1280, 720), Timers::new());
        g.set_people(vec![Person { guest: Some("k3x9".into()), ..Default::default() }]);
        let t = clock::now();
        let at = |secs: i64| {
            g.follow(&[0], t + secs * SEC, &|_| Some("\u{9f96}\u{9f97}".into()));
            g.items.lock_ok()[0].visible
        };
        let slow = shaping::hold_searches();
        assert!(at(0) && g.items.lock_ok()[0].drawing.is_some(), "waiting for its font");
        assert!(at(10), "its time was up before it was seen");
        drop(slow);
        let since = std::time::Instant::now();
        while g.items.lock_ok()[0].drawing.is_some() {
            assert!(since.elapsed() < std::time::Duration::from_secs(60), "the title was never drawn");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(g.items.lock_ok()[0].image.is_some() && at(5), "then its six seconds");
        assert!(!at(6 + 1 + since.elapsed().as_secs() as i64 + (clock::now() - t) / SEC), "and no more");
    }

    /// A guest cut to with a name in letters nobody has used yet, and a
    /// title typed on air in some: however long their fonts take to find,
    /// every frame is drawn, with what was there. The guest's title comes on
    /// when it's ready, and never with the last person's name.
    #[test]
    fn looking_for_a_font_never_holds_a_frame_up() {
        let names = Graphic { fade_ms: 0, auto_secs: 0, visible: true, ..Graphic::names("Names") };
        let typed = Graphic { fade_ms: 0, visible: true, ..Graphic::title("Typed", "Tonight", "") };
        let news = Graphic { fade_ms: 0, visible: true, ..Graphic::ticker("News", "Hello", "Now") };
        let g = Graphics::new(&[names, typed, news], (1280, 720), Timers::new());
        g.set_people(vec![Person { name: "Ana Diaz".into(), ..Default::default() }, Person { guest: Some("k3x9".into()), ..Default::default() }]);
        g.follow(&[0], clock::now(), &|_| None);
        let first: Vec<_> = g.layers(clock::now()).iter().map(|l| l.key).collect();
        assert_eq!(first.len(), 4, "two titles, and the ticker's band and text");

        let frame = |g: &Arc<Graphics>| {
            let (tx, rx) = crossbeam_channel::bounded(1);
            let g = g.clone();
            std::thread::spawn(move || {
                let t = clock::now();
                g.follow(&[1], t, &|_| Some("Zoë \u{9f98}\u{9750}".into()));
                let _ = tx.send(g.layers(t).iter().map(|l| l.key).collect::<Vec<_>>());
            });
            rx.recv_timeout(std::time::Duration::from_secs(20)).expect("a frame waited for a font to be found")
        };
        let slow = shaping::hold_searches();
        assert_eq!(frame(&g), first[1..], "the rest as it was, and not Ana's name");
        let typing = |change: fn(&Graphics)| {
            let g = g.clone();
            std::thread::spawn(move || change(&g))
        };
        let all = [
            typing(|g| g.set_text(1, "\u{9f49}\u{9f7e}", "")),
            typing(|g| g.set_ticker_text(2, "\u{7229}\u{9c7b}")),
            typing(|g| {
                g.update(&[Graphic::names("Names"), Graphic::title("Typed", "\u{9ea4}", ""), Graphic::ticker("News", "Hello", "Now")]);
            }),
        ];
        for _ in 0..20 {
            assert_eq!(frame(&g), first[1..]);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        drop(slow);
        all.into_iter().for_each(|t| t.join().unwrap());
        let since = std::time::Instant::now();
        while !g.layers(clock::now()).iter().any(|l| l.key.0 == 0) {
            assert!(since.elapsed() < std::time::Duration::from_secs(60), "the guest's title never came on");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(g.items.lock_ok()[0].cfg.title, "Zoë \u{9f98}\u{9750}");
    }

    /// Arabic and Hebrew start at the right, so they move to the right: the
    /// first word comes on first. A line in both goes by its first letter.
    #[test]
    fn right_to_left_tickers_move_to_the_right() {
        let canvas = (1920, 1080);
        for (text, rtl) in [("\u{5e9}\u{5dc}\u{5d5}\u{5dd} \u{5dc}\u{5db}\u{5d5}\u{5dc}\u{5dd}\n\u{5e2}\u{5d5}\u{5d3} \u{5d7}\u{5d3}\u{5e9}\u{5d5}\u{5ea}", true), ("\u{645}\u{631}\u{62d}\u{628}\u{627} \u{628}\u{627}\u{644}\u{62c}\u{645}\u{64a}\u{639}", true), ("12: \u{5e9}\u{5dc}\u{5d5}\u{5dd} Maya", true), ("Maya \u{5e9}\u{5dc}\u{5d5}\u{5dd}", false), ("Hello", false)] {
            let cfg = Graphic { fade_ms: 0, visible: true, ..Graphic::ticker("Ticker", text, "") };
            let strip = TickerStrip::new(&cfg, canvas, 0);
            assert_eq!(strip.rtl, rtl, "{text}");
            let speed = cfg.speed / 60.0 * canvas.0 as f32;
            for k in 0..50 {
                let t = 1_000_000_000_000 + k * 370_000_000;
                let moved = (strip.phase(t + 100_000_000, speed) - strip.phase(t, speed)).rem_euclid(strip.cycle);
                let want = if rtl { strip.cycle - speed / 10.0 } else { speed / 10.0 };
                assert!((moved - want).abs() < 0.5 && (0.0..strip.cycle).contains(&strip.phase(t, speed)), "{text}: {moved}, not {want}");
            }
            // As it's drawn: what's at the left edge now is further right later.
            let g = Graphics::new(&[cfg.clone()], canvas, Timers::new());
            let at = |t: Ns| {
                let l = g.layers(t)[1].clone();
                l.uv[0] * l.image.width() as f32
            };
            let start = (0..).map(|k| k * 100_000_000).find(|t| (strip.cycle * 0.4..strip.cycle * 0.6).contains(&strip.phase(*t, speed))).unwrap();
            let later = at(start + 50_000_000) - at(start);
            assert!((later - if rtl { -speed / 20.0 } else { speed / 20.0 }).abs() < 0.6, "{text}: {later}");
        }
    }

    /// A clock in a show saved before clocks grew is as big as it was, long
    /// times too; a new one grows.
    #[test]
    fn saved_clocks_keep_their_size() {
        let canvas = (1920, 1080);
        let old: Graphic = toml::from_str("name = \"Clock\"\nkind = \"clock\"\nx = 0.8\ny = 0.05\nwidth = 0.15").unwrap();
        for text in ["9:59", "10:59:59 PM"] {
            let img = render_clock(&old, text, false, canvas);
            let at = place(&old, img.dimensions(), canvas);
            assert_eq!((at[0], at[1], at[2]), (0.8, 0.05, 0.15), "{text}");
            // (As it always was: drawn whole, and that made to fit its width.)
            let (bold, _) = fonts(Path::new(""));
            let ch = canvas.1 as f32;
            let whole = (text_width(&bold, ch * 0.06, &text.replace(|c: char| c.is_ascii_digit(), "0")) + ch * 0.036).max(0.15 * canvas.0 as f32).ceil();
            assert!((img.width() as f32 - whole).abs() <= 1.0 && (at[3] - 0.15 * canvas.0 as f32 * (ch * 0.096).ceil() / whole / ch).abs() < 0.002, "{text}: {at:?}");
        }
        assert!(!toml::to_string(&old).unwrap().contains("grows"));
        let new = Graphic::clock("Clock", crate::config::ClockKind::Time, "");
        let again: Graphic = toml::from_str(&toml::to_string(&new).unwrap()).unwrap();
        assert_eq!(again, new);
        assert!(place(&again, render_clock(&again, "10:59:59 PM", false, canvas).dimensions(), canvas)[2] > 0.16);
    }

    /// Every graphic reaches the compositor with its colours multiplied by
    /// its alpha: nothing is left to do to a big one as a frame is drawn.
    #[test]
    fn graphics_are_multiplied_before_a_frame_needs_them() {
        let p = std::env::temp_dir().join(format!("cutaway-half-{}.png", std::process::id()));
        RgbaImage::from_pixel(40, 20, image::Rgba([200, 100, 40, 128])).save(&p).unwrap();
        let on = |g: Graphic| Graphic { visible: true, fade_ms: 0, box_color: "#c86428".into(), box_opacity: 0.5, use_show_colors: false, ..g };
        let g = Graphics::new(&[on(Graphic { image: p.clone(), ..Default::default() }), on(Graphic::title("T", "Maya", "")), on(Graphic::clock("C", crate::config::ClockKind::Time, "")), on(Graphic::ticker("N", "News", ""))], (1280, 720), Timers::new());
        g.set_comment(Some(&Comment { author: "ana".into(), text: "hi".into(), color: "#ffffff".into() }), &crate::config::CommentsConfig { fade_ms: 0, ..Default::default() });
        let layers = g.layers(clock::now());
        assert_eq!(layers.len(), 6);
        for l in &layers {
            assert!(l.image.pixels().all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]) && l.image.pixels().any(|p| p[3] < 255), "{:?}", l.key);
        }
        assert_eq!(layers[0].image.get_pixel(0, 0).0, [100, 50, 20, 128]);
        std::fs::remove_file(&p).unwrap();
    }

    /// Someone's whole book sent as a comment is as quick to draw as a page.
    #[test]
    fn a_huge_comment_is_cut_before_its_laid_out() {
        let style = crate::config::CommentsConfig::default();
        for bit in ["loving the show ", "\u{202e}\u{200b}", "\u{8282}\u{76ee}\u{592a}\u{68d2}\u{4e86}"] {
            let c = |n: usize| Comment { author: bit.repeat(n), text: bit.repeat(n), color: "#ff5500".into() };
            assert!(render_comment(&c(400_000), &style, (1280, 720)) == render_comment(&c(700), &style, (1280, 720)));
        }
        // (Nothing to see in what's kept: what comes after isn't looked at.)
        let hidden = |after: &str| render_comment(&Comment { author: "ana".into(), text: "\u{200b}".repeat(1000) + after, color: "#ff5500".into() }, &style, (1280, 720));
        assert!(hidden("hello") == hidden(""));
    }
}
