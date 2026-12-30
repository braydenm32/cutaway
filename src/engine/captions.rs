//! Live captions: speech recognition on a mix (or one input), shown as a
//! caption box on the stream (and, if wanted, the recording), and kept as
//! timed cues for each take's transcript and subtitle files.
//!
//! Recognition runs in requests of up to a minute, restarted at pauses; a
//! request's final result gives each word's time, which becomes cues on the
//! program clock (the same clock as every file).

use crate::util::LockExt;
use super::graphics::{multiply, shrunk, GraphicLayer, FULL_UV, WIDEST};
use super::text::{ascent, draw_text, system_fonts, text_width, wrap};
use super::{LogLevel, Status, Waker};
use crate::config::{CaptionPlace, CaptionsConfig};
use crate::media::{AudioBlock, Ns, NS_PER_SEC};
use crate::platform::speech::{Event, Recognizer, Word};
use anyhow::Result;
use crossbeam_channel::{Receiver, RecvTimeoutError};
use image::RgbaImage;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// One caption: host (program clock) times.
#[derive(Clone, Debug, PartialEq)]
pub struct Cue {
    pub start: Ns,
    pub end: Ns,
    pub text: String,
}

const MAX_CUE_CHARS: usize = 84;
/// Graphics key for the caption box (well clear of the graphics' own).
const CAPTION_KEY: usize = 1_000_000;

/// Words of a finished request (timed from `base`) as readable cues: at
/// most two lines, split at pauses and sentence ends.
pub fn cues_from_words(base: Ns, words: &[Word]) -> Vec<Cue> {
    let ns = |s: f64| base + (s * NS_PER_SEC as f64) as Ns;
    let mut cues: Vec<Cue> = Vec::new();
    let mut cur: Option<Cue> = None;
    let mut prev_end = f64::MIN;
    for w in words.iter().filter(|w| !w.text.trim().is_empty()) {
        let text = w.text.trim();
        let start_new = match &cur {
            None => true,
            Some(c) => {
                let gap = w.start - prev_end;
                let sentence_done = c.text.ends_with(['.', '?', '!']) && c.text.len() >= 25;
                c.text.len() + 1 + text.len() > MAX_CUE_CHARS || gap > 0.8 || sentence_done
            }
        };
        if start_new {
            if let Some(c) = cur.take() {
                cues.push(c);
            }
            cur = Some(Cue { start: ns(w.start), end: ns(w.start + w.duration), text: text.to_string() });
        } else if let Some(c) = cur.as_mut() {
            c.text.push(' ');
            c.text.push_str(text);
            c.end = ns(w.start + w.duration);
        }
        prev_end = w.start + w.duration;
    }
    cues.extend(cur);
    // Keep each up for at least a second (without running into the next).
    for i in 0..cues.len() {
        let next = cues.get(i + 1).map(|c| c.start).unwrap_or(Ns::MAX);
        let c = &mut cues[i];
        c.end = c.end.max((c.start + NS_PER_SEC).min(next));
    }
    cues
}

fn stamp(ns: Ns, sep: char) -> String {
    let ms = (ns.max(0) / 1_000_000) as u64;
    format!("{:02}:{:02}:{:02}{sep}{:03}", ms / 3_600_000, (ms / 60_000) % 60, (ms / 1000) % 60, ms % 1000)
}

/// Two lines of at most ~42 characters.
fn lines_for_file(text: &str) -> String {
    if text.len() <= 42 {
        return text.to_string();
    }
    let mid = text.len() / 2;
    let split = text.char_indices().filter(|(_, c)| *c == ' ').map(|(i, _)| i).min_by_key(|i| i.abs_diff(mid));
    match split {
        Some(i) => format!("{}\n{}", &text[..i], &text[i + 1..]),
        None => text.to_string(),
    }
}

/// Transcript, SRT and WebVTT for cues of a take starting at `t0`.
pub fn transcript_files(cues: &[Cue], t0: Ns, take_name: &str) -> (String, String, String) {
    let rel: Vec<Cue> = cues.iter().filter(|c| c.end > t0).map(|c| Cue { start: (c.start - t0).max(0), end: c.end - t0, text: c.text.clone() }).collect();
    let mut srt = String::new();
    let mut vtt = String::from("WEBVTT\n\n");
    for (i, c) in rel.iter().enumerate() {
        srt += &format!("{}\n{} --> {}\n{}\n\n", i + 1, stamp(c.start, ','), stamp(c.end, ','), lines_for_file(&c.text));
        vtt += &format!("{} --> {}\n{}\n\n", stamp(c.start, '.'), stamp(c.end, '.'), lines_for_file(&c.text));
    }
    let mut txt = format!("Transcript: {take_name}\n(Times are from the start of the recording's files.)\n");
    let mut last_end: Option<Ns> = None;
    for c in &rel {
        if last_end.is_none_or(|e| c.start - e > 2 * NS_PER_SEC) {
            let s = (c.start / NS_PER_SEC) as u64;
            txt += &format!("\n[{:02}:{:02}:{:02}] ", s / 3600, (s / 60) % 60, s % 60);
        } else {
            txt.push(' ');
        }
        txt += &c.text;
        last_end = Some(c.end);
    }
    txt.push('\n');
    (txt, srt, vtt)
}

/// Draw caption lines: white on a dark box.
fn render(lines: &[String], canvas: (u32, u32), size: f32) -> RgbaImage {
    let (_, font) = system_fonts();
    let px = (canvas.1 as f32 * size.clamp(0.02, 0.1)).max(10.0);
    let pad = px * 0.35;
    let line_h = px * 1.25;
    let w = lines.iter().map(|l| text_width(font, px, l)).fold(0.0, f32::max) + pad * 2.0;
    let h = line_h * lines.len() as f32 + pad * 2.0 - (line_h - px);
    let mut img = RgbaImage::from_pixel(w.ceil().max(2.0) as u32, h.ceil().max(2.0) as u32, image::Rgba([0, 0, 0, 190]));
    let a = ascent(font, px);
    for (i, l) in lines.iter().enumerate() {
        let lw = text_width(font, px, l);
        draw_text(&mut img, font, px, (w - lw) / 2.0, pad + line_h * i as f32 + a * 0.95, l, [255, 255, 255]);
    }
    shrunk(img, WIDEST)
}

/// How much of the picture captions keep to, from the edge they're at, when
/// they move out of the way: never into the middle, where faces are.
const REACH: f32 = 0.4;

/// Where captions drawn at `rect` go, clear of `others`: where they were if
/// that would be too far. It's worked out for the biggest they get, so they
/// don't jump about as words come in.
fn clear_place(rect: [f32; 4], style: &CaptionsConfig, others: &[[f32; 4]]) -> [f32; 4] {
    let [x, y, w, h] = rect;
    let up = style.place == CaptionPlace::Bottom;
    // (As `render` makes them: lines of 1.25 times the size, and a pad.)
    let most = (style.size.clamp(0.02, 0.1) * (1.25 * style.lines.clamp(1, 3) as f32 + 0.45)).max(h);
    let full = [0.1, if up { y + h - most } else { y }, 0.8, most];
    let clear = super::graphics::clear_of(full, others, up);
    let too_far = if up { clear[1] < 1.0 - REACH } else { clear[1] + most > REACH };
    if too_far {
        return rect;
    }
    [x, y + clear[1] - full[1], w, h]
}

/// Shared between the captions thread, the compositor and the app.
struct Shared {
    show: AtomicBool,
    style: Mutex<CaptionsConfig>,
    canvas: (u32, u32),
    /// The caption box: (version, picture, rect).
    image: Mutex<Option<(u64, Arc<RgbaImage>, [f32; 4])>>,
    text: Mutex<String>,
    cues: Mutex<VecDeque<Cue>>,
    status: Mutex<String>,
    /// Everything before this program time has its final cues.
    settled_until: AtomicI64,
    /// End the current request once the audio reaches this time.
    restart_at: AtomicI64,
    version: AtomicU64,
    restyle: AtomicBool,
}

impl Shared {
    fn new(cfg: &CaptionsConfig, canvas: (u32, u32)) -> Arc<Shared> {
        Arc::new(Shared {
            show: AtomicBool::new(cfg.show),
            style: Mutex::new(cfg.clone()),
            canvas,
            image: Mutex::new(None),
            text: Mutex::new(String::new()),
            cues: Mutex::new(VecDeque::new()),
            status: Mutex::new("starting…".into()),
            settled_until: AtomicI64::new(Ns::MIN),
            restart_at: AtomicI64::new(Ns::MAX),
            version: AtomicU64::new(0),
            restyle: AtomicBool::new(false),
        })
    }
}

pub struct Captions {
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    /// The recogniser has started.
    started: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Captions {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Still starting (macOS may be asking whether it can listen, which
        // can take minutes to be answered): don't hold the window up. The
        // thread ends by itself then, without listening.
        if !self.started.load(Ordering::SeqCst) {
            return;
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

type MakeRecognizer = Box<dyn FnOnce() -> Result<Box<dyn Recognizer>> + Send>;

impl Captions {
    /// Start listening to `audio` (48 kHz stereo blocks on the program clock).
    pub fn start(cfg: &CaptionsConfig, canvas: (u32, u32), audio: Receiver<AudioBlock>, make: MakeRecognizer, status: Arc<Mutex<Status>>, waker: Waker) -> Captions {
        let shared = Shared::new(cfg, canvas);
        let stop = Arc::new(AtomicBool::new(false));
        let started = Arc::new(AtomicBool::new(false));
        let (s2, stop2, started2) = (shared.clone(), stop.clone(), started.clone());
        let thread = std::thread::Builder::new()
            .name("captions".into())
            .spawn(move || {
                let rec = match make() {
                    Ok(r) => r,
                    // (Switched off meanwhile: nobody's asking any more.)
                    Err(_) if stop2.load(Ordering::SeqCst) => return,
                    Err(e) => {
                        let msg = format!("{e:#}");
                        *s2.status.lock_ok() = format!("not running: {msg}");
                        status.lock_ok().push(LogLevel::Warning, format!("Live captions: {msg}"));
                        waker();
                        return;
                    }
                };
                // (In this order: `drop` sets `stop`, then looks at `started`.)
                started2.store(true, Ordering::SeqCst);
                if stop2.load(Ordering::SeqCst) {
                    return;
                }
                *s2.status.lock_ok() = "listening".into();
                waker();
                Runner::new(s2, rec, waker).run(audio, &stop2);
            })
            .expect("thread");
        Captions { shared, stop, started, thread: Some(thread) }
    }

    pub fn showing(&self) -> bool {
        self.shared.show.load(Ordering::Relaxed)
    }

    pub fn set_showing(&self, on: bool) {
        self.shared.show.store(on, Ordering::Relaxed);
    }

    /// Size, lines and placement changed.
    pub fn set_style(&self, cfg: &CaptionsConfig) {
        *self.shared.style.lock_ok() = cfg.clone();
        self.shared.restyle.store(true, Ordering::Relaxed);
    }

    /// "listening", or why not.
    /// Why they aren't working, if they aren't (starting isn't a problem).
    pub fn problem(&self) -> Option<String> {
        let status = self.status();
        ["not running: ", "problem: "].iter().find_map(|p| status.strip_prefix(p)).map(str::to_string)
    }

    pub fn status(&self) -> String {
        self.shared.status.lock_ok().clone()
    }

    /// What's on screen now.
    pub fn text(&self) -> String {
        self.shared.text.lock_ok().clone()
    }

    /// The caption box for the compositor, when shown.
    pub fn layer(&self) -> Option<GraphicLayer> {
        if !self.showing() {
            return None;
        }
        let on_recording = self.shared.style.lock_ok().on_recording;
        let image = self.shared.image.lock_ok();
        let (version, img, rect) = image.as_ref()?;
        Some(GraphicLayer { key: (CAPTION_KEY, *version), image: img.clone(), rect: *rect, alpha: 1.0, stream_only: !on_recording, uv: FULL_UV })
    }

    /// The captions to draw, clear of the graphics that are up
    /// (`in_the_way`), if the show has them move.
    pub fn layer_clear_of(&self, in_the_way: impl FnOnce() -> Vec<[f32; 4]>) -> Option<GraphicLayer> {
        let mut l = self.layer()?;
        let style = self.shared.style.lock_ok().clone();
        if style.keep_clear {
            l.rect = clear_place(l.rect, &style, &in_the_way());
        }
        Some(l)
    }

    /// Final cues overlapping [from, to].
    pub fn cues_between(&self, from: Ns, to: Ns) -> Vec<Cue> {
        self.shared.cues.lock_ok().iter().filter(|c| c.end > from && c.start < to).cloned().collect()
    }

    /// Finish recognising everything up to `until` (ends the current
    /// request), waiting up to `timeout`.
    pub fn settle(&self, until: Ns, timeout: Duration) {
        if self.shared.status.lock_ok().starts_with("not running") {
            return;
        }
        self.shared.restart_at.store(until, Ordering::Relaxed);
        let start = Instant::now();
        while self.shared.settled_until.load(Ordering::Relaxed) < until && start.elapsed() < timeout {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// The captions thread's state.
struct Runner {
    shared: Arc<Shared>,
    rec: Box<dyn Recognizer>,
    events: Receiver<Event>,
    waker: Waker,
    request: u64,
    /// Program time of each request's first sample.
    bases: BTreeMap<u64, Ns>,
    /// Requests ended but not yet final.
    pending: Vec<u64>,
    /// Samples given to the current request.
    pushed: u64,
    /// Where the audio pushed so far ends (program time).
    audio_end: Ns,
    quiet_ms: u32,
    committed: String,
    partial: String,
    last_change: Instant,
    shown: String,
    /// Errors one soon after another, and when the last one was.
    errors: u32,
    last_error: Option<Instant>,
    /// After an error: when to listen again (nothing is heard until then).
    retry_at: Option<Instant>,
}

impl Runner {
    fn new(shared: Arc<Shared>, rec: Box<dyn Recognizer>, waker: Waker) -> Self {
        let events = rec.events();
        Runner {
            shared,
            rec,
            events,
            waker,
            request: 1,
            bases: BTreeMap::new(),
            pending: Vec::new(),
            pushed: 0,
            audio_end: Ns::MIN,
            quiet_ms: 0,
            committed: String::new(),
            partial: String::new(),
            last_change: Instant::now(),
            shown: String::new(),
            errors: 0,
            last_error: None,
            retry_at: None,
        }
    }

    fn run(mut self, audio: Receiver<AudioBlock>, stop: &AtomicBool) {
        while !stop.load(Ordering::Relaxed) {
            match audio.recv_timeout(Duration::from_millis(50)) {
                Ok(b) => self.push(&b),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            let age = self.pushed as f64 / 48_000.0;
            let restart_at = self.shared.restart_at.load(Ordering::Relaxed);
            let asked = restart_at != Ns::MAX && self.audio_end >= restart_at;
            if asked {
                self.shared.restart_at.store(Ns::MAX, Ordering::Relaxed);
            }
            if self.retry_at.is_none() && (asked || (age > 45.0 && self.quiet_ms >= 300) || age > 58.0) {
                self.restart();
            }
            self.retry();
            while let Ok(e) = self.events.try_recv() {
                self.handle(e);
            }
            self.update_settled();
            // A pause: clear the screen and start afresh.
            if !self.shown.is_empty() && self.last_change.elapsed() > Duration::from_secs(4) {
                self.committed.clear();
                self.partial.clear();
                if self.pushed > 0 {
                    self.restart();
                }
                self.redraw();
            }
            if self.shared.restyle.swap(false, Ordering::Relaxed) {
                self.shown.clear();
                self.redraw();
            }
        }
    }

    fn push(&mut self, b: &AudioBlock) {
        let ch = b.channels.max(1) as usize;
        let mono: Vec<f32> = b.samples.chunks_exact(ch).map(|f| f.iter().sum::<f32>() / ch as f32).collect();
        if mono.is_empty() {
            return;
        }
        let end = b.pts + mono.len() as i64 * NS_PER_SEC / 48_000;
        if self.retry_at.is_some() {
            self.audio_end = end;
            return;
        }
        self.bases.entry(self.request).or_insert(b.pts);
        let rms = (mono.iter().map(|s| s * s).sum::<f32>() / mono.len() as f32).sqrt();
        let ms = (mono.len() * 1000 / 48_000) as u32;
        self.quiet_ms = if rms < 0.003 { self.quiet_ms.saturating_add(ms) } else { 0 };
        self.rec.push(&mono);
        self.pushed += mono.len() as u64;
        self.audio_end = end;
    }

    fn restart(&mut self) {
        if !self.partial.is_empty() {
            self.committed = format!("{} {}", self.committed, self.partial).trim().to_string();
            self.partial.clear();
        }
        if self.pushed > 0 {
            self.pending.push(self.request);
        } else {
            self.bases.remove(&self.request);
        }
        self.request = self.rec.restart();
        self.pushed = 0;
        self.update_settled();
    }

    /// Listen again after an error, once its pause is over.
    fn retry(&mut self) {
        if self.retry_at.is_some_and(|t| Instant::now() >= t) {
            self.retry_at = None;
            self.request = self.rec.restart();
            self.pushed = 0;
        }
    }

    /// Words arrived: whatever went wrong before, it's working now.
    fn heard(&mut self) {
        self.errors = 0;
        let mut status = self.shared.status.lock_ok();
        if status.starts_with("problem") {
            *status = "listening".into();
            drop(status);
            (self.waker)();
        }
    }

    fn handle(&mut self, e: Event) {
        match e {
            Event::Partial { request, text } if request == self.request => {
                if !text.is_empty() {
                    self.heard();
                }
                if text != self.partial {
                    self.partial = text;
                    self.last_change = Instant::now();
                    self.redraw();
                }
            }
            Event::Partial { .. } => {}
            Event::Final { request, text, words } => {
                if !text.is_empty() {
                    self.heard();
                }
                if let Some(&base) = self.bases.get(&request) {
                    let cues = cues_from_words(base, &words);
                    let mut all = self.shared.cues.lock_ok();
                    all.extend(cues);
                    // Keep about a day of captions.
                    while all.len() > 50_000 {
                        all.pop_front();
                    }
                }
                self.pending.retain(|r| *r != request);
                if request == self.request {
                    // The recogniser finished on its own: carry on with a new one.
                    self.partial.clear();
                    if !text.is_empty() {
                        self.committed = format!("{} {text}", self.committed).trim().to_string();
                        self.last_change = Instant::now();
                    }
                    self.retry_at = None;
                    self.request = self.rec.restart();
                    self.pushed = 0;
                    self.redraw();
                }
                // Times are only needed until a request's final result.
                let (pending, current) = (self.pending.clone(), self.request);
                self.bases.retain(|r, _| *r == current || pending.contains(r));
            }
            Event::Error { request, message } => {
                *self.shared.status.lock_ok() = format!("problem: {message}");
                self.pending.retain(|r| *r != request);
                if request == self.request {
                    // Straight back the first time. One that comes again
                    // soon after gets a pause, longer each time (up to 5 s),
                    // rather than being asked for over and over.
                    let again = self.last_error.is_some_and(|t| t.elapsed() < Duration::from_secs(10));
                    self.errors = if again { self.errors + 1 } else { 1 };
                    let pause = Duration::from_secs(self.errors.saturating_sub(1).min(5) as u64);
                    self.last_error = Some(Instant::now());
                    self.retry_at = Some(Instant::now() + pause);
                    // (Its start time stays: what it had settled may still come.)
                    self.pushed = 0;
                    self.retry();
                }
                (self.waker)();
            }
        }
    }

    fn update_settled(&self) {
        let settled = match self.pending.iter().filter_map(|r| self.bases.get(r)).min() {
            Some(&b) => b,
            // Waiting after an error: nothing is being recognised.
            None if self.retry_at.is_some() => self.audio_end,
            None => self.bases.get(&self.request).copied().unwrap_or(self.audio_end),
        };
        self.shared.settled_until.store(settled, Ordering::Relaxed);
    }

    /// Redraw the box if the visible lines changed.
    fn redraw(&mut self) {
        let style = self.shared.style.lock_ok().clone();
        let canvas = self.shared.canvas;
        let full = format!("{} {}", self.committed, self.partial).trim().to_string();
        // Don't let the remembered text grow without end.
        if self.committed.len() > 600 {
            let mut cut = self.committed.len() - 400;
            while !self.committed.is_char_boundary(cut) {
                cut += 1;
            }
            let at = self.committed[cut..].find(' ').map(|i| cut + i + 1).unwrap_or(cut);
            self.committed = self.committed[at..].to_string();
        }
        let (_, font) = system_fonts();
        let px = (canvas.1 as f32 * style.size.clamp(0.02, 0.1)).max(10.0);
        let max_w = canvas.0 as f32 * 0.8;
        let all = wrap(font, px, &full, max_w);
        let n = style.lines.clamp(1, 3) as usize;
        let lines: Vec<String> = all[all.len().saturating_sub(n)..].to_vec();
        let shown = lines.join("\n");
        if shown == self.shown {
            return;
        }
        self.shown = shown.clone();
        *self.shared.text.lock_ok() = shown;
        // (Drawn before taking the lock every program frame needs.)
        let image = (!lines.is_empty()).then(|| {
            let img = render(&lines, canvas, style.size);
            let (cw, ch) = (canvas.0 as f32, canvas.1 as f32);
            let (w, h) = (img.width() as f32 / cw, img.height() as f32 / ch);
            let y = match style.place {
                CaptionPlace::Bottom => 0.93 - h,
                CaptionPlace::Top => 0.07,
            };
            let version = self.shared.version.fetch_add(1, Ordering::Relaxed) + 1;
            (version, Arc::new(multiply(img)), [(1.0 - w) / 2.0, y, w, h])
        });
        *self.shared.image.lock_ok() = image;
        (self.waker)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::speech::Scripted;

    fn w(text: &str, start: f64) -> Word {
        Word { text: text.into(), start, duration: 0.25 }
    }

    #[test]
    fn words_become_readable_cues() {
        let words = vec![w("Hello", 0.0), w("there.", 0.3), w("This", 2.0), w("is", 2.3), w("the", 2.6), w("show.", 2.9)];
        let cues = cues_from_words(10 * NS_PER_SEC, &words);
        assert_eq!(cues.len(), 2, "{cues:?}");
        assert_eq!(cues[0].text, "Hello there.");
        assert_eq!(cues[0].start, 10 * NS_PER_SEC);
        // At least a second on screen.
        assert_eq!(cues[0].end, 11 * NS_PER_SEC);
        assert_eq!(cues[1].text, "This is the show.");
        // Long runs are split.
        let long: Vec<Word> = (0..40).map(|i| w("word", i as f64 * 0.3)).collect();
        assert!(cues_from_words(0, &long).iter().all(|c| c.text.len() <= MAX_CUE_CHARS));
        let (txt, srt, vtt) = transcript_files(&cues, 9 * NS_PER_SEC, "Take");
        assert!(srt.starts_with("1\n00:00:01,000 --> 00:00:02,000\nHello there.\n\n2\n00:00:03,000"), "{srt}");
        assert!(vtt.starts_with("WEBVTT\n\n00:00:01.000 --> 00:00:02.000\n"), "{vtt}");
        assert!(txt.contains("\n[00:00:01] Hello there. This is the show.\n"), "{txt}");
        // A long pause starts a new paragraph.
        let later = vec![cues[0].clone(), Cue { start: 20 * NS_PER_SEC, end: 21 * NS_PER_SEC, text: "Next part.".into() }];
        assert!(transcript_files(&later, 9 * NS_PER_SEC, "Take").0.contains("\n[00:00:11] Next part."));
        assert_eq!(lines_for_file("one two three four five six seven eight nine ten eleven"), "one two three four five six\nseven eight nine ten eleven");
    }

    #[test]
    fn listens_shows_and_settles() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let status = Arc::new(Mutex::new(Status::default()));
        let cfg = CaptionsConfig { enabled: true, ..Default::default() };
        let c = Captions::start(&cfg, (1280, 720), rx, Box::new(|| Ok(Box::new(Scripted::new()) as Box<dyn Recognizer>)), status, Arc::new(|| {}));
        // Two seconds of "speech" (loud tone), on the program clock from 100 s.
        let t0 = 100 * NS_PER_SEC;
        for k in 0..200 {
            let samples: Vec<f32> = (0..960).map(|i| ((i / 2) as f32 * 0.1).sin() * 0.3).collect();
            tx.send(AudioBlock { pts: t0 + k * 10_000_000, rate: 48_000, channels: 2, samples }).unwrap();
        }
        let start = Instant::now();
        while !c.text().contains("back") && start.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let layer = c.layer().expect("captions on screen");
        assert!(layer.stream_only, "stream only unless asked");
        assert!(layer.rect[1] > 0.7, "near the bottom: {:?}", layer.rect);
        assert!(c.text().starts_with("Welcome back"), "{}", c.text());
        c.set_showing(false);
        assert!(c.layer().is_none());
        // Stopping a take: everything up to the end gets its final cues.
        c.settle(t0 + 2 * NS_PER_SEC, Duration::from_secs(3));
        let cues = c.cues_between(t0, t0 + 2 * NS_PER_SEC);
        assert!(!cues.is_empty());
        assert_eq!(cues[0].start, t0);
        assert!(cues[0].text.starts_with("Welcome back to the show."), "{cues:?}");
    }

    /// A recogniser that does what the test says.
    struct Puppet {
        events: Receiver<Event>,
        restarts: Arc<AtomicU64>,
    }

    impl Recognizer for Puppet {
        fn push(&mut self, _: &[f32]) {}
        fn restart(&mut self) -> u64 {
            1 + self.restarts.fetch_add(1, Ordering::Relaxed) + 1
        }
        fn events(&self) -> Receiver<Event> {
            self.events.clone()
        }
    }

    /// One passing error isn't "problem" for the rest of the show, and an
    /// error that comes straight back is waited out rather than asked for
    /// again and again (audit B19).
    #[test]
    fn a_passing_speech_error_clears_when_words_arrive() {
        let (tx, events) = crossbeam_channel::unbounded();
        let restarts = Arc::new(AtomicU64::new(0));
        let shared = Shared::new(&CaptionsConfig::default(), (1280, 720));
        *shared.status.lock_ok() = "listening".into();
        let mut r = Runner::new(shared.clone(), Box::new(Puppet { events, restarts: restarts.clone() }), Arc::new(|| {}));
        drop(tx);
        let status = || shared.status.lock_ok().clone();
        let speech = |t: i64| AudioBlock { pts: t, rate: 48_000, channels: 1, samples: vec![0.2; 480] };
        r.push(&speech(0));
        r.handle(Event::Error { request: 1, message: "it went away".into() });
        assert_eq!(status(), "problem: it went away");
        assert_eq!((r.request, restarts.load(Ordering::Relaxed)), (2, 1), "the first time, straight back");
        r.handle(Event::Partial { request: 2, text: "hello".into() });
        assert_eq!(status(), "listening");
        // The same error at once, over and over.
        for _ in 0..50 {
            r.push(&speech(NS_PER_SEC));
            r.handle(Event::Error { request: r.request, message: "Siri is off".into() });
            r.retry();
        }
        assert!(restarts.load(Ordering::Relaxed) <= 3, "{} restarts", restarts.load(Ordering::Relaxed));
        assert_eq!(status(), "problem: Siri is off");
        // Stopping a take meanwhile doesn't wait for words that won't come.
        r.push(&speech(9 * NS_PER_SEC));
        r.update_settled();
        assert!(shared.settled_until.load(Ordering::Relaxed) >= 9 * NS_PER_SEC);
        // Its time comes: listening again.
        r.retry_at = r.retry_at.map(|_| Instant::now());
        let before = restarts.load(Ordering::Relaxed);
        r.retry();
        assert_eq!(restarts.load(Ordering::Relaxed), before + 1);
        r.handle(Event::Final { request: r.request, text: "back".into(), words: vec![w("back", 0.0)] });
        assert_eq!(status(), "listening");
    }

    /// On Windows the words a request had settled come after its error, when
    /// the next one starts: they still go in the transcript (audit B19).
    #[test]
    fn words_that_come_after_an_error_are_kept() {
        let shared = Shared::new(&CaptionsConfig::default(), (1280, 720));
        let mut r = Runner::new(shared.clone(), Box::new(Puppet { events: crossbeam_channel::unbounded().1, restarts: Default::default() }), Arc::new(|| {}));
        r.push(&AudioBlock { pts: 5 * NS_PER_SEC, rate: 48_000, channels: 1, samples: vec![0.2; 480] });
        r.handle(Event::Error { request: 1, message: "out of memory".into() });
        assert_eq!(r.request, 2);
        r.handle(Event::Final { request: 1, text: "Hello there.".into(), words: vec![w("Hello", 0.0), w("there.", 0.3)] });
        let cues = shared.cues.lock_ok().clone();
        assert_eq!(cues.iter().map(|c| (c.start, c.text.as_str())).collect::<Vec<_>>(), [(5 * NS_PER_SEC, "Hello there.")]);
    }

    /// A minute of speech in a language without spaces is wrapped like any
    /// other, and never a picture wider than a graphics card can take.
    #[test]
    fn captions_without_spaces_fit_the_picture() {
        // (Japanese, Thai and Latin letters.)
        for word in ["\u{3053}\u{308c}\u{306f}\u{9577}\u{3044}", "\u{e2a}\u{e27}\u{e31}\u{e2a}\u{e14}\u{e35}", "abcdefghij"] {
            for canvas in [(1920, 1080), (3840, 2160)] {
                let shared = Shared::new(&CaptionsConfig { size: 0.1, ..Default::default() }, canvas);
                let mut r = Runner::new(shared.clone(), Box::new(Puppet { events: crossbeam_channel::unbounded().1, restarts: Default::default() }), Arc::new(|| {}));
                r.handle(Event::Partial { request: 1, text: word.repeat(60) });
                let image = shared.image.lock_ok();
                let (_, img, rect) = image.as_ref().expect("captions");
                assert!(rect[2] <= 0.9 && rect[0] >= 0.0 && rect[1] >= 0.0, "{word}: {rect:?}");
                assert!(img.width() < canvas.0 && img.height() < canvas.1, "{word}: {:?}", img.dimensions());
            }
        }
        // One line it's given whole.
        let img = render(&["abcdefghij".repeat(60)], (3840, 2160), 0.1);
        assert!(img.width() <= WIDEST);
    }

    /// Captions switched off while the system is still asking whether they
    /// may listen: nothing waits for the answer (audit B20).
    #[test]
    fn captions_turned_off_while_starting_dont_hold_the_window_up() {
        let (answer, asked) = crossbeam_channel::bounded::<()>(1);
        let (_audio, rx) = crossbeam_channel::unbounded();
        let status = Arc::new(Mutex::new(Status::default()));
        let (gone_tx, gone) = crossbeam_channel::bounded::<()>(0);
        struct Told(Scripted, #[allow(dead_code)] crossbeam_channel::Sender<()>);
        impl Recognizer for Told {
            fn push(&mut self, s: &[f32]) {
                self.0.push(s)
            }
            fn restart(&mut self) -> u64 {
                self.0.restart()
            }
            fn events(&self) -> Receiver<Event> {
                self.0.events()
            }
        }
        let make: MakeRecognizer = Box::new(move || {
            let _ = asked.recv_timeout(Duration::from_secs(5));
            Ok(Box::new(Told(Scripted::new(), gone_tx)) as Box<dyn Recognizer>)
        });
        let c = Captions::start(&CaptionsConfig::default(), (1280, 720), rx, make, status, Arc::new(|| {}));
        let since = Instant::now();
        drop(c);
        assert!(since.elapsed() < Duration::from_secs(1), "waited {:?}", since.elapsed());
        // Allowed after all: it sees it isn't wanted, and never listens.
        answer.send(()).unwrap();
        assert!(matches!(gone.recv_timeout(Duration::from_secs(3)), Err(RecvTimeoutError::Disconnected)), "the recogniser is let go");
    }

    /// Captions go above a title or ticker that's up and back when it's
    /// gone, don't jump as lines come in, and stay put when there's no room
    /// (audit M12).
    #[test]
    fn captions_keep_clear_of_graphics() {
        let style = CaptionsConfig::default();
        let at = |lines: f32| [0.3, 0.93 - 0.06 * lines, 0.4, 0.06 * lines];
        assert_eq!(clear_place(at(1.0), &style, &[]), at(1.0));
        let (title, ticker) = ([0.05, 0.76, 0.36, 0.14], [0.0, 0.932, 1.0, 0.0685]);
        let one = clear_place(at(1.0), &style, &[title]);
        let two = clear_place(at(2.0), &style, &[title]);
        assert!(one[1] + one[3] < 0.76 && (one[1] + one[3] - two[1] - two[3]).abs() < 1e-4, "{one:?} {two:?}");
        assert!(clear_place(at(2.0), &style, &[[0.0, 0.92, 1.0, 0.07]])[1] + 0.12 < 0.92, "an old ticker, a little higher");
        let c = clear_place(at(2.0), &style, &[ticker]);
        assert!(c[1] + c[3] < 0.925 && c[1] + c[3] > 0.9, "not touching a new one: {c:?}");
        // A comment over the title as well: the only free place is across
        // the middle, over faces, so they stay at the bottom.
        let comment = [0.05, 0.55, 0.42, 0.19];
        assert_eq!(clear_place(at(2.0), &style, &[title, comment]), at(2.0));
        assert!((clear_place(at(2.0), &style, &[[0.0, 0.0, 0.9, 0.9]])[1] - at(2.0)[1]).abs() < 1e-4, "no room");
        // At the top they go down.
        let top = CaptionsConfig { place: CaptionPlace::Top, ..style };
        assert!(clear_place([0.3, 0.07, 0.4, 0.06], &top, &[[0.8, 0.05, 0.15, 0.13]])[1] > 0.18);
        assert_eq!(clear_place([0.3, 0.07, 0.4, 0.06], &top, &[[0.0, 0.05, 0.9, 0.3]]), [0.3, 0.07, 0.4, 0.06], "not into the middle");
    }

    /// Whatever is up, and however big they're set, captions keep out of the
    /// middle of the picture, and in the vertical version they stay in the
    /// band (top or bottom) they were in.
    #[test]
    fn captions_never_cover_the_middle() {
        use crate::engine::vertical::graphic_rect;
        for place in [CaptionPlace::Bottom, CaptionPlace::Top] {
            for size in [0.03, 0.045, 0.06, 0.1] {
                for lines in 1..=3u32 {
                    let style = CaptionsConfig { place, size, lines, ..Default::default() };
                    let h = size * (1.25 * lines as f32 + 0.45);
                    let from = [0.1, if place == CaptionPlace::Bottom { 0.93 - h } else { 0.07 }, 0.8, h];
                    for (y, tall) in (0..20).flat_map(|k| [0.05, 0.14, 0.3].map(|t| (k as f32 * 0.05, t))) {
                        let c = clear_place(from, &style, &[[0.05, y, 0.4, tall], [0.3, 0.76, 0.3, 0.14]]);
                        let middle = if place == CaptionPlace::Bottom { c[1] >= 0.6 - 1e-4 } else { c[1] + c[3] <= 0.4 + 1e-4 };
                        assert!(middle || c == from, "{place:?} {size} {lines}: {c:?}");
                        let band = |r: [f32; 4]| graphic_rect(r, 16.0 / 9.0, 9.0 / 16.0)[1] < 0.4;
                        assert_eq!(band(c), band(from), "{place:?} {size} {lines}: {c:?}");
                    }
                }
            }
        }
    }
}
