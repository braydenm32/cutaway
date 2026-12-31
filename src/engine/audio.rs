//! Audio: aligning inputs to the host clock and mixing the program.
//!
//! Every input (an interface, a loopback device, a test tone) runs on its
//! own clock, which drifts against the host clock by a few parts per
//! million. Over an hour that is tens of milliseconds - enough to wreck lip
//! sync - so each input goes through an [`Aligner`]: a high-quality
//! resampler whose ratio is steered so that the audio stays locked to its
//! capture timestamps.

use crate::util::LockExt;
use super::dsp::{Leveller, Limiter, LoudnessMeter, VoiceStrip};
use super::{Meter, Status};
use crate::config::VoiceProcessing;
use crate::media::{clock, AudioBlock, Ns, NS_PER_SEC};
use crossbeam_channel::{Receiver, Sender};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use rubato::{Adjustable, Async, FixedAsync, Resampler, SincInterpolationParameters, SincInterpolationType, WindowFunction};
use std::collections::VecDeque;

pub const MIX_RATE: u32 = 48_000;
/// Mixer block: 10 ms.
pub const BLOCK: usize = 480;
pub const BLOCK_NS: Ns = 10_000_000;

/// Resamples one stereo input onto the host timeline.
pub struct Aligner {
    in_rate: u32,
    resampler: Async<f32>,
    /// Interleaved stereo frames not yet consumed.
    buf: VecDeque<f32>,
    /// Global index of the first frame in `buf`.
    head: u64,
    /// (global frame index, capture time) for each received block.
    anchors: VecDeque<(u64, Ns)>,
    aligned: bool,
    err_filtered: f64,
    integral: f64,
    pub last_error_ns: f64,
    pub ratio: f64,
    /// Times the input had to be re-lined-up after audio arrived late.
    pub realigns: u64,
    was_aligned: bool,
    fade_in: bool,
    scratch_in: Vec<f32>,
    scratch_out: Vec<f32>,
}

impl Aligner {
    pub fn new(in_rate: u32) -> Self {
        let params = SincInterpolationParameters::new(64, WindowFunction::BlackmanHarris2)
            .oversampling_factor(128)
            .interpolation(SincInterpolationType::Cubic);
        let ratio = MIX_RATE as f64 / in_rate as f64;
        let resampler = Async::<f32>::new_sinc(ratio, 1.1, &params, BLOCK, 2, FixedAsync::Output).expect("resampler");
        Aligner {
            in_rate,
            resampler,
            buf: VecDeque::new(),
            head: 0,
            anchors: VecDeque::new(),
            aligned: false,
            err_filtered: 0.0,
            integral: 0.0,
            last_error_ns: 0.0,
            ratio: 1.0,
            realigns: 0,
            was_aligned: false,
            fade_in: false,
            scratch_in: Vec::new(),
            scratch_out: vec![0.0; BLOCK * 2 * 2],
        }
    }

    fn end(&self) -> u64 {
        self.head + (self.buf.len() / 2) as u64
    }

    /// Add stereo frames captured at `pts`.
    pub fn push(&mut self, pts: Ns, stereo: &[f32]) {
        let idx = self.end();
        self.anchors.push_back((idx, pts));
        self.buf.extend(stereo.iter().copied());
        // Keep at most ~10 s.
        let max = (self.in_rate as usize) * 2 * 10;
        if self.buf.len() > max {
            let drop = (self.buf.len() - max) / 2;
            self.drop_frames(drop as u64);
            self.aligned = false;
        }
    }

    fn drop_frames(&mut self, n: u64) {
        let n = n.min((self.buf.len() / 2) as u64);
        self.buf.drain(..(n as usize * 2));
        self.head += n;
        while self.anchors.len() > 1 && self.anchors[1].0 <= self.head {
            self.anchors.pop_front();
        }
    }

    /// Capture time of global frame `idx`.
    fn time_at(&self, idx: u64) -> Option<Ns> {
        let a = self.anchors.iter().rev().find(|a| a.0 <= idx).or(self.anchors.front())?;
        let frames = idx as i64 - a.0 as i64;
        Some(a.1 + frames * NS_PER_SEC / self.in_rate as i64)
    }

    fn delay_ns(&self) -> Ns {
        self.resampler.output_delay() as i64 * NS_PER_SEC / MIX_RATE as i64
    }

    /// Fill `out` (BLOCK stereo frames) with the audio for the block that
    /// starts at `t`. Returns false (and silence) when there's no audio.
    pub fn read(&mut self, t: Ns, out: &mut [f32]) -> bool {
        out.fill(0.0);
        if self.buf.is_empty() {
            self.aligned = false;
            return false;
        }
        let delay = self.delay_ns();
        if !self.aligned {
            let Some(head_t) = self.time_at(self.head) else { return false };
            let target = t + delay;
            if head_t > target + BLOCK_NS {
                return false; // this input starts later
            }
            let offset = ((target - head_t) as i128 * self.in_rate as i128 / NS_PER_SEC as i128) as i64;
            if offset > 0 {
                self.drop_frames(offset as u64);
            } else if offset < 0 {
                let n = (-offset) as usize;
                for _ in 0..n * 2 {
                    self.buf.push_front(0.0);
                }
                // The silence goes in before the first frame: number the
                // frames after it on (rather than back from the first, which
                // can't go below zero for audio that's only just started).
                for a in &mut self.anchors {
                    a.0 += n as u64;
                }
            }
            self.resampler.reset();
            let _ = self.resampler.set_resample_ratio_relative(1.0, false);
            self.ratio = 1.0;
            self.err_filtered = 0.0;
            self.integral = 0.0;
            self.aligned = true;
            if self.was_aligned {
                self.realigns += 1;
            }
            self.was_aligned = true;
            self.fade_in = true;
        }
        let needed = self.resampler.input_frames_next();
        if self.buf.len() / 2 < needed {
            // Not enough audio yet (late delivery): realign next time.
            self.aligned = false;
            return false;
        }
        self.scratch_in.clear();
        self.scratch_in.extend(self.buf.drain(..needed * 2));
        self.head += needed as u64;
        while self.anchors.len() > 1 && self.anchors[1].0 <= self.head {
            self.anchors.pop_front();
        }
        let input = InterleavedSlice::new(&self.scratch_in, 2, needed).expect("input");
        let cap = self.scratch_out.len() / 2;
        let mut output = InterleavedSlice::new_mut(&mut self.scratch_out, 2, cap).expect("output");
        let (_, produced) = match self.resampler.process_into_buffer(&input, &mut output, None) {
            Ok(r) => r,
            Err(_) => {
                self.aligned = false;
                return false;
            }
        };
        let n = produced.min(BLOCK);
        out[..n * 2].copy_from_slice(&self.scratch_out[..n * 2]);
        if self.fade_in {
            // Ramp up over 5 ms after starting or re-lining-up, so a gap
            // doesn't become a click.
            self.fade_in = false;
            let ramp = (MIX_RATE as usize / 200).min(n);
            for (i, f) in out.chunks_exact_mut(2).take(ramp).enumerate() {
                let g = i as f32 / ramp as f32;
                f[0] *= g;
                f[1] *= g;
            }
        }

        // Steer: the next unconsumed frame should be the one that lands at
        // the end of this block (plus the resampler's own delay).
        if let Some(head_t) = self.time_at(self.head) {
            let err = (head_t - delay - (t + BLOCK_NS)) as f64;
            self.last_error_ns = err;
            if err.abs() > 40e6 {
                self.aligned = false;
            } else {
                self.err_filtered += 0.05 * (err - self.err_filtered);
                let e = self.err_filtered / 1e9;
                self.integral = (self.integral + e * 0.01).clamp(-0.05, 0.05);
                let rel = (1.0 + 0.3 * e + 0.05 * self.integral).clamp(0.99, 1.01);
                self.ratio = rel;
                let _ = self.resampler.set_resample_ratio_relative(rel, true);
            }
        }
        true
    }
}

/// Peak and RMS (dB) per channel, accumulated over a few blocks.
#[derive(Default, Clone)]
pub struct MeterAcc {
    peak: Vec<f32>,
    sum_sq: Vec<f64>,
    n: usize,
}

impl MeterAcc {
    pub fn add(&mut self, samples: &[f32], channels: usize) {
        if self.peak.len() != channels {
            self.peak = vec![0.0; channels];
            self.sum_sq = vec![0.0; channels];
            self.n = 0;
        }
        for frame in samples.chunks(channels) {
            for (c, s) in frame.iter().enumerate() {
                self.peak[c] = self.peak[c].max(s.abs());
                self.sum_sq[c] += (*s as f64) * (*s as f64);
            }
        }
        self.n += samples.len() / channels.max(1);
    }

    /// (peak dB, rms dB) per channel; resets.
    pub fn take(&mut self) -> (Vec<f32>, Vec<f32>) {
        let db = |v: f64| if v <= 1e-9 { -100.0 } else { (20.0 * v.log10()) as f32 };
        let peak = self.peak.iter().map(|p| db(*p as f64)).collect();
        let rms = self.sum_sq.iter().map(|s| db((s / self.n.max(1) as f64).sqrt())).collect();
        self.peak.iter_mut().for_each(|p| *p = 0.0);
        self.sum_sq.iter_mut().for_each(|s| *s = 0.0);
        self.n = 0;
        (peak, rms)
    }
}

/// Pick two channels (1-based) of an interleaved block as stereo.
pub fn select_stereo(block: &AudioBlock, left: u32, right: u32) -> Vec<f32> {
    let ch = block.channels.max(1) as usize;
    let l = (left.max(1) as usize - 1).min(ch - 1);
    let r = (right.max(1) as usize - 1).min(ch - 1);
    let mut out = Vec::with_capacity(block.frames() * 2);
    for f in block.samples.chunks(ch) {
        out.push(f[l]);
        out.push(f[r]);
    }
    out
}

/// The same as the two channels change (put in the middle, or put back):
/// from one pair to the other over the block, as a jump could click.
fn change_sides(block: &AudioBlock, from: (u32, u32), to: (u32, u32)) -> Vec<f32> {
    let mut out = select_stereo(block, from.0, from.1);
    let n = block.frames().max(1) as f32;
    for (k, (a, b)) in out.iter_mut().zip(select_stereo(block, to.0, to.1)).enumerate() {
        *a += (b - *a) * ((k / 2 + 1) as f32 / n);
    }
    out
}

/// Where an input's raw audio goes while recording.
pub struct RawTap {
    pub tx: Sender<AudioBlock>,
    /// Send audio from this host time on (earlier audio is replayed from
    /// the mixer's history, so delayed inputs start on time).
    pub from: Ns,
    pub id: u64,
    /// Sound that didn't fit (the WAV writer fell behind: a slow drive).
    pub dropped: Ns,
}

/// Live controls and taps for one input, shared with the engine.
pub struct InputShared {
    gain: AtomicU32,
    /// On air (unmuted), as shown in the UI.
    on: AtomicBool,
    /// Scheduled on/off changes: (mix time, on, fade length).
    changes: Mutex<VecDeque<(Ns, bool, Ns)>>,
    to_recording: AtomicBool,
    to_stream: AtomicBool,
    processing: Mutex<VoiceProcessing>,
    processing_version: AtomicU64,
    /// Raw blocks (all channels, native rate) for the WAV recorder.
    raw_tap: Mutex<Option<RawTap>>,
    tap_ids: AtomicU64,
    /// Host time the last audio arrived.
    last_seen: AtomicI64,
    resyncs: AtomicU64,
    /// Per-channel level (linear, fast attack, slow release) of the raw input.
    levels: Mutex<Vec<f32>>,
    /// Compressor gain reduction (dB) for the UI.
    reduction: AtomicU32,
    /// Turned down while others talk.
    duck: AtomicBool,
    /// Shared out by the automatic mixer.
    automix: AtomicBool,
    /// How far the automatic mixer has it down right now (dB, for the UI).
    automix_db: AtomicU32,
    /// The channels heard left and right (1-based, left in the high half), if
    /// changed since it was opened (0: those it was opened with).
    sides: AtomicU64,
    /// Which of the two has had someone talking.
    one_side: Mutex<OneSide>,
}

/// Notices sound on only one of the two channels an input puts left and
/// right (one mic plugged into a two-input interface: heard in one ear).
#[derive(Default)]
struct OneSide {
    /// How long (seconds) someone has talked on the left only, on the right
    /// only, and with both sides having sound of their own.
    left: f32,
    right: f32,
    both: f32,
}

/// Louder than this (dB) is someone talking.
const TALKING_DB: f32 = -40.0;
/// This much quieter, the other side has nothing plugged in (a second mic in
/// the room would pick up more).
const NOTHING_THERE_DB: f32 = 30.0;
/// The other side has a sound of its own when it's nearer than that and over
/// this: an empty input's hiss is under it, and a word dying away over that
/// hiss isn't someone else.
const SOUND_THERE_DB: f32 = -50.0;
/// This much talking on one side only.
const ONE_SIDE_SECS: f32 = 30.0;
/// And no more than this on the other (a knock, a cable going in). Past it,
/// it's two mics, or music: stereo on purpose, and never asked about.
const OTHER_SIDE_SECS: f32 = 5.0;

impl OneSide {
    /// `secs` more, with these levels (dB) on the left and the right.
    fn step(&mut self, left: f32, right: f32, secs: f32) {
        let (loud, quiet) = (left.max(right), left.min(right));
        if loud < TALKING_DB {
            return;
        }
        if loud - quiet < NOTHING_THERE_DB {
            if quiet > SOUND_THERE_DB {
                self.both += secs;
            }
        } else if left > right {
            self.left += secs;
        } else {
            self.right += secs;
        }
    }

    /// The side with all the talking (true: the left), once there's been
    /// enough of it.
    fn only(&self) -> Option<bool> {
        let alone = |a: f32, b: f32| a >= ONE_SIDE_SECS && b + self.both < OTHER_SIDE_SECS;
        if alone(self.left, self.right) {
            Some(true)
        } else {
            alone(self.right, self.left).then_some(false)
        }
    }
}

impl InputShared {
    pub fn new(cfg: &crate::config::AudioConfig) -> Arc<Self> {
        let s = Arc::new(InputShared {
            gain: AtomicU32::new(0),
            on: AtomicBool::new(cfg.in_program),
            changes: Mutex::new(VecDeque::new()),
            to_recording: AtomicBool::new(cfg.to_recording),
            to_stream: AtomicBool::new(cfg.to_stream),
            processing: Mutex::new(cfg.processing.clone()),
            processing_version: AtomicU64::new(1),
            raw_tap: Mutex::new(None),
            tap_ids: Default::default(),
            last_seen: Default::default(),
            resyncs: Default::default(),
            levels: Mutex::new(Vec::new()),
            reduction: AtomicU32::new(0),
            duck: AtomicBool::new(cfg.duck),
            automix: AtomicBool::new(cfg.automix),
            automix_db: AtomicU32::new(0f32.to_bits()),
            sides: AtomicU64::new(0),
            one_side: Default::default(),
        });
        s.set_gain_db(cfg.gain_db);
        s
    }
    pub fn start_raw_tap(&self, tx: Sender<AudioBlock>, from: Ns) {
        let id = self.tap_ids.fetch_add(1, Ordering::Relaxed) + 1;
        *self.raw_tap.lock_ok() = Some(RawTap { tx, from, id, dropped: 0 });
    }
    pub fn last_seen(&self) -> Ns {
        self.last_seen.load(Ordering::Relaxed)
    }
    /// Stop sending to the WAV recorder. Returns how much sound didn't
    /// fit on the way (it fell behind), which is silent in its file.
    pub fn stop_raw_tap(&self) -> Ns {
        self.raw_tap.lock_ok().take().map_or(0, |t| t.dropped)
    }
    pub fn set_gain_db(&self, db: f64) {
        // (Not a number would silence every mix it's in.)
        let db = if db.is_nan() { 0.0 } else { db };
        self.gain.store((10f64.powf(db / 20.0) as f32).to_bits(), Ordering::Relaxed);
    }
    /// Turn on or off now (with a short fade so it doesn't click).
    pub fn set_in_program(&self, on: bool) {
        self.set_on_at(on, 0, 20_000_000);
    }
    /// Turn on or off at mix time `at`, fading over `fade` (scene audio:
    /// timed to match the picture change).
    pub fn set_on_at(&self, on: bool, at: Ns, fade: Ns) {
        self.on.store(on, Ordering::Relaxed);
        self.changes.lock_ok().push_back((at, on, fade.max(5_000_000)));
    }
    pub fn is_on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }
    pub fn set_routing(&self, to_recording: bool, to_stream: bool) {
        self.to_recording.store(to_recording, Ordering::Relaxed);
        self.to_stream.store(to_stream, Ordering::Relaxed);
    }
    pub fn set_duck(&self, on: bool) {
        self.duck.store(on, Ordering::Relaxed);
    }
    pub fn set_automix(&self, on: bool) {
        self.automix.store(on, Ordering::Relaxed);
    }
    /// How far the automatic mixer has this mic down (dB, 0 = not), or
    /// None when it isn't one of the auto-mixed mics.
    pub fn automix_db(&self) -> Option<f32> {
        self.automix.load(Ordering::Relaxed).then(|| f32::from_bits(self.automix_db.load(Ordering::Relaxed)))
    }
    pub fn set_processing(&self, p: &VoiceProcessing) {
        let mut cur = self.processing.lock_ok();
        if *cur != *p {
            *cur = p.clone();
            self.processing_version.fetch_add(1, Ordering::Relaxed);
        }
    }
    /// Hear these channels (1-based) left and right, from now on.
    pub fn set_sides(&self, left: u32, right: u32) {
        self.sides.store((left as u64) << 32 | right as u64, Ordering::Relaxed);
        *self.one_side.lock_ok() = Default::default();
    }
    /// The channels heard left and right, given those it was opened with.
    fn sides(&self, left: u32, right: u32) -> (u32, u32) {
        match self.sides.load(Ordering::Relaxed) {
            0 => (left, right),
            s => ((s >> 32) as u32, s as u32),
        }
    }
    /// Someone's been talking for a good while on one side only, and nothing
    /// is on the other: true for the left.
    pub fn one_sided(&self) -> Option<bool> {
        self.one_side.lock_ok().only()
    }
    /// Looks at the two channels it puts left and right (after
    /// `update_levels`).
    fn note_sides(&self, b: &AudioBlock, left: u32, right: u32) {
        if left == right {
            return;
        }
        let levels = self.levels_db();
        let at = |c: u32| levels.get(c.max(1) as usize - 1).copied();
        if let (Some(l), Some(r)) = (at(left), at(right)) {
            self.one_side.lock_ok().step(l, r, b.frames() as f32 / b.rate.max(1) as f32);
        }
    }
    pub fn resyncs(&self) -> u64 {
        self.resyncs.load(Ordering::Relaxed)
    }
    /// Level of each channel of the raw input, in dB.
    pub fn levels_db(&self) -> Vec<f32> {
        self.levels.lock_ok().iter().map(|l| if *l <= 1e-6 { -120.0 } else { 20.0 * l.log10() }).collect()
    }
    /// Compressor gain reduction in dB (0 when not compressing).
    pub fn reduction_db(&self) -> f32 {
        f32::from_bits(self.reduction.load(Ordering::Relaxed))
    }
    fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Relaxed))
    }
    fn update_levels(&self, b: &AudioBlock) {
        let ch = b.channels.max(1) as usize;
        let frames = b.frames().max(1);
        let mut lv = self.levels.lock_ok();
        if lv.len() != ch {
            *lv = vec![0.0; ch];
        }
        // Release of about 300 ms per block length.
        let decay = (-(frames as f32 / b.rate.max(1) as f32) / 0.3).exp();
        for c in 0..ch {
            let sum: f32 = b.samples.iter().skip(c).step_by(ch).map(|s| s * s).sum();
            let rms = (sum / frames as f32).sqrt();
            lv[c] = rms.max(lv[c] * decay);
        }
    }
}

pub struct MixInput {
    pub rx: Receiver<AudioBlock>,
    pub left: u32,
    pub right: u32,
    pub delay: Ns,
    pub shared: Arc<InputShared>,
    /// Gaps are normal (sound from a media player or network source).
    pub gaps_expected: bool,
}

/// Which mix a consumer wants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MixKind {
    /// Heard in the recorded files.
    Recording,
    /// Sent to the live stream (levelled if that's on).
    Stream,
    /// One input on its own (after processing, before its on/off), for
    /// solo monitoring.
    Input(usize),
    /// One input for its own track in the files: after processing, and
    /// either before the fader or as heard in the mix.
    Track { input: usize, post_fader: bool },
    /// An output feed: the recording or stream mix without the inputs in
    /// `minus` (bit per input: a caller's own voice), with talkback when
    /// it's on.
    Feed { stream: bool, minus: u64, talkback: bool },
}

/// Consumers of the mixes (recording, streaming, monitoring), by id.
pub type MixTaps = Arc<Mutex<Vec<(u64, MixKind, Sender<AudioBlock>)>>>;

/// Recording-mix sound that didn't fit in a tap (its writer fell behind:
/// a slow drive), by tap id, until asked (`tap_drops`).
static TAP_DROPS: Mutex<Vec<(u64, Ns)>> = Mutex::new(Vec::new());

fn note_tap_drop(id: u64) {
    let mut d = TAP_DROPS.lock_ok();
    match d.iter_mut().find(|e| e.0 == id) {
        Some(e) => e.1 += BLOCK_NS,
        None => d.push((id, BLOCK_NS)),
    }
}

/// How much recording-mix sound didn't fit in tap `id` (forgotten once
/// asked): it's silent in what that tap records.
pub fn tap_drops(id: u64) -> Ns {
    let mut d = TAP_DROPS.lock_ok();
    let n = d.iter().find(|e| e.0 == id).map_or(0, |e| e.1);
    d.retain(|e| e.0 != id);
    n
}

/// Settings for the master section, shared with the engine.
pub struct MixShared {
    limiter: AtomicBool,
    ceiling_db: AtomicU32,
    levelling: AtomicBool,
    target_lufs: AtomicU32,
    reset_recording: AtomicBool,
    reset_stream: AtomicBool,
    automix: AtomicBool,
    ducking: AtomicBool,
    duck_db: AtomicU32,
    duck_threshold_db: AtomicU32,
    duck_release_ms: AtomicU32,
    /// How far ducked inputs are down right now (dB, for the UI).
    ducking_db: AtomicU32,
    /// The talkback mic (input index, -1 = none) and whether it's pressed.
    talkback_input: AtomicI64,
    talkback_on: AtomicBool,
    talkback_dim_db: AtomicU32,
    /// Fade to black for the recording and stream mixes: (start, length,
    /// from, to) in mix time.
    program_fade: Mutex<(Ns, Ns, f32, f32)>,
    /// Inputs added, removed or moved: waiting for the mixer to take them
    /// up, and the last change it has.
    lineup: Mutex<Option<MixLineup>>,
    lineup_done: AtomicU64,
    lineups: AtomicU64,
    /// The stream mix's meter is on screen (there's somewhere to stream
    /// to). Without that, and with nothing taking the stream mix, its
    /// master section is skipped.
    stream_shown: AtomicBool,
}

/// One input in a new line-up: one the mixer already has (by its old
/// number; its identity is there in case it has gone), or a new one.
pub enum MixSlot {
    Keep(usize, Arc<InputShared>),
    New(MixInput),
}

/// A new line-up of inputs, with their names.
pub struct MixLineup {
    pub slots: Vec<MixSlot>,
    pub names: Vec<String>,
    generation: u64,
}

impl MixShared {
    pub fn new(cfg: &crate::config::MixConfig) -> Arc<Self> {
        let m = Arc::new(MixShared {
            limiter: AtomicBool::new(true),
            ceiling_db: AtomicU32::new(0),
            levelling: AtomicBool::new(false),
            target_lufs: AtomicU32::new(0),
            reset_recording: AtomicBool::new(false),
            reset_stream: AtomicBool::new(false),
            automix: AtomicBool::new(false),
            ducking: AtomicBool::new(false),
            duck_db: AtomicU32::new(0),
            duck_threshold_db: AtomicU32::new(0),
            duck_release_ms: AtomicU32::new(800),
            ducking_db: AtomicU32::new(0f32.to_bits()),
            talkback_input: AtomicI64::new(-1),
            talkback_on: AtomicBool::new(false),
            talkback_dim_db: AtomicU32::new(0),
            program_fade: Mutex::new((0, 0, 1.0, 1.0)),
            lineup: Mutex::new(None),
            lineup_done: AtomicU64::new(0),
            lineups: AtomicU64::new(0),
            stream_shown: AtomicBool::new(true),
        });
        m.apply(cfg);
        m
    }

    /// Hand the mixer a new line-up of inputs; waits (up to a second) until
    /// it's using it, so taps made afterwards count inputs the new way.
    pub fn set_lineup(&self, slots: Vec<MixSlot>, names: Vec<String>) {
        let generation = self.lineups.fetch_add(1, Ordering::Relaxed) + 1;
        *self.lineup.lock_ok() = Some(MixLineup { slots, names, generation });
        let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while self.lineup_done.load(Ordering::Acquire) < generation && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    pub fn apply(&self, cfg: &crate::config::MixConfig) {
        self.limiter.store(cfg.limiter, Ordering::Relaxed);
        self.ceiling_db.store(cfg.limiter_ceiling_db.clamp(-12.0, 0.0).to_bits(), Ordering::Relaxed);
        self.levelling.store(cfg.stream_levelling, Ordering::Relaxed);
        self.target_lufs.store(cfg.stream_target_lufs.clamp(-30.0, -8.0).to_bits(), Ordering::Relaxed);
        self.ducking.store(cfg.ducking, Ordering::Relaxed);
        self.automix.store(cfg.automix, Ordering::Relaxed);
        self.duck_db.store(cfg.duck_db.clamp(-40.0, 0.0).to_bits(), Ordering::Relaxed);
        self.duck_threshold_db.store(cfg.duck_threshold_db.clamp(-70.0, -10.0).to_bits(), Ordering::Relaxed);
        self.duck_release_ms.store(cfg.duck_release_ms.clamp(50, 10_000), Ordering::Relaxed);
        self.talkback_dim_db.store(cfg.talkback_dim_db.clamp(-60.0, 0.0).to_bits(), Ordering::Relaxed);
    }
    /// Whether the stream mix's meter is shown (see `stream_shown`).
    pub fn set_stream_shown(&self, on: bool) {
        self.stream_shown.store(on, Ordering::Relaxed);
    }
    /// Which input is the talkback mic (never heard in the recording or stream).
    pub fn set_talkback_input(&self, input: Option<usize>) {
        self.talkback_input.store(input.map(|i| i as i64).unwrap_or(-1), Ordering::Relaxed);
    }
    pub fn talkback_input(&self) -> Option<usize> {
        let i = self.talkback_input.load(Ordering::Relaxed);
        (i >= 0).then_some(i as usize)
    }
    /// Talking back (held down).
    pub fn set_talkback(&self, on: bool) {
        self.talkback_on.store(on, Ordering::Relaxed);
    }
    pub fn talkback(&self) -> bool {
        self.talkback_on.load(Ordering::Relaxed)
    }
    /// The recording and stream mixes' level (0..1) at mix time `t`.
    pub fn program_gain_at(&self, t: Ns) -> f32 {
        let (at, dur, from, to) = *self.program_fade.lock_ok();
        if t <= at {
            return from;
        }
        let k = ((t - at) as f64 / dur.max(1) as f64).min(1.0) as f32;
        from + (to - from) * k
    }

    /// Fade the recording and stream mixes to `to` (0 silent, 1 full),
    /// starting at mix time `at`, over `dur`.
    pub fn fade_program(&self, to: f32, at: Ns, dur: Ns) {
        let from = self.program_gain_at(at);
        *self.program_fade.lock_ok() = (at, dur.max(1), from, to.clamp(0.0, 1.0));
    }

    /// How far the ducked inputs are turned down right now (dB, 0 = not).
    pub fn ducking_db(&self) -> f32 {
        f32::from_bits(self.ducking_db.load(Ordering::Relaxed))
    }
    /// Start measuring the integrated loudness of the recording afresh.
    pub fn reset_recording_loudness(&self) {
        self.reset_recording.store(true, Ordering::Relaxed);
    }
    pub fn reset_stream_loudness(&self) {
        self.reset_stream.store(true, Ordering::Relaxed);
    }
}

/// Loudness figures for the UI (LUFS; below -100 = silence).
#[derive(Clone, Debug, Default)]
pub struct Loudness {
    pub momentary: f32,
    pub short_term: f32,
    pub integrated: f32,
    /// Limiter gain reduction (dB).
    pub limiting: f32,
}

#[derive(Clone, Debug, Default)]
pub struct MixLoudness {
    pub recording: Loudness,
    pub stream: Loudness,
    /// What the leveller is doing to the stream (dB), when on.
    pub stream_gain_db: Option<f32>,
}

/// How far behind real time the mix runs, so every input has delivered.
/// (An input's own delay needs no more: it's given a later time, so its
/// sound is ready early.)
pub const MIX_LATENCY: Ns = 60_000_000;

/// Master section of one mix.
struct Master {
    limiter: Limiter,
    meter: LoudnessMeter,
    peaks: MeterAcc,
}

impl Master {
    fn new() -> Self {
        Master { limiter: Limiter::new(-1.0), meter: LoudnessMeter::new(), peaks: MeterAcc::default() }
    }
    fn finish(&mut self, buf: &mut [f32], shared: &MixShared) {
        if shared.limiter.load(Ordering::Relaxed) {
            self.limiter.set_ceiling(f32::from_bits(shared.ceiling_db.load(Ordering::Relaxed)) as f64);
            self.limiter.process(buf);
        } else {
            self.limiter.reduction_db = 0.0;
        }
        self.meter.push(buf);
        self.peaks.add(buf, 2);
    }
    fn loudness(&self) -> Loudness {
        Loudness {
            momentary: self.meter.momentary() as f32,
            short_term: self.meter.short_term() as f32,
            integrated: self.meter.integrated() as f32,
            limiting: self.limiter.reduction_db as f32,
        }
    }
}

/// Per-input state inside the mixer.
struct Strip {
    aligner: Option<Aligner>,
    chain: VoiceStrip,
    chain_version: u64,
    /// On/off fader position (0..1) and where it's heading.
    level: f32,
    target: f32,
    step: f32,
    /// The fader's gain at the end of the last block (a move slides from it).
    gain: f32,
    /// The channels it heard left and right in the last block it was sent.
    sides: Option<(u32, u32)>,
    realigns: u64,
    warned_at: Option<std::time::Instant>,
    meter: MeterAcc,
    history: VecDeque<AudioBlock>,
    fed: Option<u64>,
    /// Automatic mixing: how loud it's been lately (power), and its gain now (dB).
    am_env: f32,
    am_db: f32,
}

impl Strip {
    fn new(shared: &InputShared) -> Strip {
        let on = if shared.is_on() { 1.0 } else { 0.0 };
        shared.changes.lock_ok().clear();
        let chain_version = shared.processing_version.load(Ordering::Relaxed);
        Strip {
            aligner: None,
            chain: VoiceStrip::new(&shared.processing.lock_ok()),
            chain_version,
            level: on,
            target: on,
            step: 0.0,
            gain: shared.gain(),
            sides: None,
            realigns: 0,
            warned_at: None,
            meter: MeterAcc::default(),
            history: VecDeque::new(),
            fed: None,
            am_env: 0.0,
            am_db: 0.0,
        }
    }
}

/// A mix wanted by input number, after the inputs were renumbered
/// (`new_of[old]`). An input that's gone gives silence.
fn renumber(kind: MixKind, new_of: &[Option<usize>]) -> MixKind {
    let n = |i: usize| new_of.get(i).copied().flatten().unwrap_or(usize::MAX);
    match kind {
        MixKind::Input(i) => MixKind::Input(n(i)),
        MixKind::Track { input, post_fader } => MixKind::Track { input: n(input), post_fader },
        MixKind::Feed { stream, minus, talkback } => {
            let mut m = 0u64;
            for i in 0..64 {
                if minus & (1 << i) != 0 {
                    if let Some(k) = new_of.get(i).copied().flatten().filter(|k| *k < 64) {
                        m |= 1 << k;
                    }
                }
            }
            MixKind::Feed { stream, minus: m, talkback }
        }
        k => k,
    }
}

/// Take up a new line-up: inputs kept keep their state (timing, processing,
/// levels); new ones start fresh; every tap follows the new numbers.
fn take_lineup(l: MixLineup, inputs: &mut Vec<MixInput>, strips: &mut Vec<Strip>, names: &mut Vec<String>, taps: &MixTaps, status: &Mutex<Status>) {
    let mut old_inputs: Vec<Option<MixInput>> = std::mem::take(inputs).into_iter().map(Some).collect();
    let mut old_strips: Vec<Option<Strip>> = std::mem::take(strips).into_iter().map(Some).collect();
    let mut new_of = vec![None; old_inputs.len()];
    for (k, slot) in l.slots.into_iter().enumerate() {
        match slot {
            MixSlot::Keep(j, shared) => match (old_inputs.get_mut(j).and_then(Option::take), old_strips.get_mut(j).and_then(Option::take)) {
                (Some(i), Some(s)) => {
                    inputs.push(i);
                    strips.push(s);
                    new_of[j] = Some(k);
                }
                _ => {
                    // (Not expected.) Hold its place with silence.
                    strips.push(Strip::new(&shared));
                    inputs.push(MixInput { rx: crossbeam_channel::never(), left: 1, right: 2, delay: 0, shared, gaps_expected: true });
                }
            },
            MixSlot::New(input) => {
                strips.push(Strip::new(&input.shared));
                inputs.push(input);
            }
        }
    }
    *names = l.names;
    for t in taps.lock_ok().iter_mut() {
        t.1 = renumber(t.1, &new_of);
    }
    // Meters are by number: start them again.
    status.lock_ok().meters.retain(|k, _| !(k.len() > 1 && k.starts_with('a') && k[1..].bytes().all(|b| b.is_ascii_digit())));
}

/// The most the automatic mixer turns a quiet mic down.
const AUTOMIX_FLOOR_DB: f32 = -30.0;

fn db_to_gain(db: f32) -> f32 {
    if db == 0.0 {
        1.0
    } else {
        10f32.powf(db / 20.0)
    }
}

/// A block with its level sliding from one gain to another (a fader that's
/// moving would click if it jumped).
fn slide(buf: &[f32], from: f32, to: f32) -> Vec<f32> {
    let n = (buf.len() / 2).max(1) as f32;
    buf.iter().enumerate().map(|(k, s)| s * (from + (to - from) * ((k / 2) as f32 / n))).collect()
}

/// Gain sharing (the way Dan Dugan's automixer works): each mic's share of
/// how loud all of them are, as a level in dB. One person talking gets
/// (nearly) all of it; two at once split it; nobody talking leaves every
/// mic a little down, so the room noise doesn't add up. `mics` is each
/// mic's power this block; their recent loudness is kept in the strips.
fn automix_shares(strips: &mut [Strip], mics: &[(usize, f32)]) -> Vec<(usize, f32)> {
    // Fast to rise, about a quarter of a second to fall (10 ms blocks).
    const FALL: f32 = 0.96;
    // A quiet room, so silence still shares evenly.
    const NOISE: f32 = 1e-7;
    for &(i, p) in mics {
        let s = &mut strips[i];
        s.am_env = if p > s.am_env { p } else { s.am_env * FALL + p * (1.0 - FALL) };
    }
    if mics.len() < 2 {
        return mics.iter().map(|&(i, _)| (i, 0.0)).collect();
    }
    let total: f32 = mics.iter().map(|&(i, _)| strips[i].am_env + NOISE).sum();
    mics.iter().map(|&(i, _)| (i, (10.0 * ((strips[i].am_env + NOISE) / total).log10()).clamp(AUTOMIX_FLOOR_DB, 0.0))).collect()
}

/// Towards the share: up quickly (so the start of a word isn't lost),
/// down more gently (so it doesn't pump between words).
fn automix_step(now: f32, target: f32) -> f32 {
    if target > now {
        (now + 3.0).min(target)
    } else {
        (now - 0.6).max(target)
    }
}

/// The mixer loop: runs until `stop`.
#[allow(clippy::too_many_arguments)]
pub fn run_mixer(mut inputs: Vec<MixInput>, mut names: Vec<String>, taps: MixTaps, master: Arc<MixShared>, status: Arc<Mutex<Status>>, stop: Arc<AtomicBool>, latency: Ns) {
    let mut strips: Vec<Strip> = inputs.iter().map(|inp| Strip::new(&inp.shared)).collect();
    let mut rec = Master::new();
    let mut stream = Master::new();
    let mut stream_was_used = true;
    let mut leveller = Leveller::default();
    let mut feed_limiters: std::collections::HashMap<(bool, u64), Limiter> = std::collections::HashMap::new();
    let mut duck_until: Ns = 0;
    let mut duck_now_db = 0.0f32;
    let mut t = (clock::now() / BLOCK_NS) * BLOCK_NS;
    let mut buf = vec![0.0f32; BLOCK * 2];
    let mut n = 0u64;
    // (Kept between blocks rather than made each time.)
    let mut fresh_scratch: Vec<AudioBlock> = Vec::new();
    // (A bug in one block drops that block, not the sound for the rest of the show.)
    let mut steady = super::Steady::new("The sound mixer");
    while !stop.load(Ordering::Relaxed) {
        let ok = steady.step(&status, || {
            clock::sleep_until(t + BLOCK_NS + latency);
            let lineup = master.lineup.lock_ok().take();
            if let Some(l) = lineup {
                let generation = l.generation;
                take_lineup(l, &mut inputs, &mut strips, &mut names, &taps, &status);
                master.lineup_done.store(generation, Ordering::Release);
            }
            for (i, inp) in inputs.iter().enumerate() {
                let strip = &mut strips[i];
                let fresh = &mut fresh_scratch;
                fresh.clear();
                while let Ok(mut b) = inp.rx.try_recv() {
                    b.pts += inp.delay;
                    if strip.aligner.as_ref().is_none_or(|a| a.in_rate != b.rate) {
                        strip.aligner = Some(Aligner::new(b.rate));
                    }
                    let (left, right) = inp.shared.sides(inp.left, inp.right);
                    let stereo = match strip.sides.replace((left, right)) {
                        Some(was) if was != (left, right) => change_sides(&b, was, (left, right)),
                        _ => select_stereo(&b, left, right),
                    };
                    strip.aligner.as_mut().unwrap().push(b.pts, &stereo);
                    inp.shared.update_levels(&b);
                    if !inp.gaps_expected {
                        inp.shared.note_sides(&b, left, right);
                    }
                    fresh.push(b);
                }
                if !fresh.is_empty() {
                    inp.shared.last_seen.store(clock::now(), Ordering::Relaxed);
                }
                let block_end = |b: &AudioBlock| b.pts + b.frames() as i64 * NS_PER_SEC / b.rate.max(1) as i64;
                {
                    let mut tap = inp.shared.raw_tap.lock_ok();
                    // (A block that doesn't fit is counted: it's silent in the file.)
                    let send = |tap: &mut RawTap, b: &AudioBlock| {
                        if let Err(crossbeam_channel::TrySendError::Full(_)) = tap.tx.try_send(b.clone()) {
                            tap.dropped += b.frames() as i64 * NS_PER_SEC / b.rate.max(1) as i64;
                        }
                    };
                    match tap.as_mut() {
                        Some(tap) if strip.fed != Some(tap.id) => {
                            // New tap: replay what's still in history from `from`.
                            for b in strip.history.iter().chain(fresh.iter()) {
                                if block_end(b) > tap.from {
                                    send(tap, b);
                                }
                            }
                            strip.fed = Some(tap.id);
                        }
                        Some(tap) => {
                            for b in fresh.iter() {
                                send(tap, b);
                            }
                        }
                        None => strip.fed = None,
                    }
                }
                strip.history.extend(fresh.drain(..));
                let keep = inp.delay + latency + NS_PER_SEC / 2;
                while strip.history.len() > 1 && strip.history.back().map(|b| b.pts).unwrap_or(0) - strip.history[1].pts > keep {
                    strip.history.pop_front();
                }
                // Processing settings changed? (One change at a time: each
                // takes a moment to fade in.)
                let v = inp.shared.processing_version.load(Ordering::Relaxed);
                if v != strip.chain_version && !strip.chain.changing() {
                    strip.chain_version = v;
                    strip.chain.change(&inp.shared.processing.lock_ok());
                }
                // On/off changes due by now.
                let mut changes = inp.shared.changes.lock_ok();
                while let Some(&(at, on, fade)) = changes.front() {
                    if at > t {
                        break;
                    }
                    changes.pop_front();
                    strip.target = if on { 1.0 } else { 0.0 };
                    let blocks = (fade / BLOCK_NS).max(1) as f32;
                    strip.step = 1.0 / (blocks * BLOCK as f32);
                }
            }
            let wanted: Vec<MixKind> = taps.lock_ok().iter().map(|t| t.1).collect();
            // Inputs some feed leaves out: their contributions are kept to subtract.
            let minus_any: u64 = wanted.iter().fold(0, |m, k| if let MixKind::Feed { minus, .. } = k { m | minus } else { m });
            let talkback_input = master.talkback_input();
            let talkback_on = master.talkback();

            // Pass 1: each input's audio for this block, after its processing.
            let mut processed: Vec<Option<Vec<f32>>> = vec![None; inputs.len()];
            for (i, inp) in inputs.iter().enumerate() {
                let strip = &mut strips[i];
                let Some(a) = strip.aligner.as_mut() else { continue };
                let ok = a.read(t, &mut buf);
                if a.realigns != strip.realigns {
                    strip.realigns = a.realigns;
                    inp.shared.resyncs.store(a.realigns, Ordering::Relaxed);
                    if !inp.gaps_expected && strip.warned_at.is_none_or(|w| w.elapsed().as_secs() >= 30) {
                        strip.warned_at = Some(std::time::Instant::now());
                        status.lock_ok().push(
                            crate::engine::LogLevel::Warning,
                            format!("{}: the sound arrived late and was put back in time, so there may be a click. The computer may be doing too much.", names.get(i).map(String::as_str).unwrap_or("Audio")),
                        );
                    }
                }
                if !ok {
                    continue;
                }
                strip.chain.process(&mut buf);
                inp.shared.reduction.store(strip.chain.reduction_db().to_bits(), Ordering::Relaxed);
                strip.meter.add(&buf, 2);
                processed[i] = Some(buf.clone());
            }

            // Automatic mixing: the auto-mixed mics that are on share one level.
            let am_from: Vec<f32> = strips.iter().map(|s| s.am_db).collect();
            {
                let auto = master.automix.load(Ordering::Relaxed);
                let mics: Vec<(usize, f32)> = inputs
                    .iter()
                    .enumerate()
                    .filter(|(i, inp)| auto && inp.shared.automix.load(Ordering::Relaxed) && Some(*i) != talkback_input && (strips[*i].level > 0.0 || strips[*i].target > 0.0))
                    .filter_map(|(i, inp)| {
                        let b = processed[i].as_ref()?;
                        let g = inp.shared.gain();
                        Some((i, b.iter().map(|x| x * x).sum::<f32>() / b.len().max(1) as f32 * g * g))
                    })
                    .collect();
                let shares = automix_shares(&mut strips, &mics);
                for (i, strip) in strips.iter_mut().enumerate() {
                    let target = shares.iter().find(|(j, _)| *j == i).map(|(_, db)| *db).unwrap_or(0.0);
                    strip.am_db = automix_step(strip.am_db, target);
                    inputs[i].shared.automix_db.store(strip.am_db.to_bits(), Ordering::Relaxed);
                }
            }

            // Ducking: is anyone (not ducked, on air) talking?
            let threshold = 10f32.powf(f32::from_bits(master.duck_threshold_db.load(Ordering::Relaxed)) / 20.0);
            let talking = inputs.iter().enumerate().any(|(i, inp)| {
                let Some(b) = &processed[i] else { return false };
                if inp.shared.duck.load(Ordering::Relaxed) || Some(i) == talkback_input || (strips[i].level == 0.0 && strips[i].target == 0.0) {
                    return false;
                }
                let rms = (b.iter().map(|s| s * s).sum::<f32>() / b.len().max(1) as f32).sqrt();
                rms * inp.shared.gain() * strips[i].level.max(strips[i].target) > threshold
            });
            if talking {
                duck_until = t + master.duck_release_ms.load(Ordering::Relaxed) as i64 * 1_000_000;
            }
            let duck_db = f32::from_bits(master.duck_db.load(Ordering::Relaxed));
            let duck_target = if t < duck_until && master.ducking.load(Ordering::Relaxed) { duck_db } else { 0.0 };
            let duck_prev = duck_now_db;
            // Down in about 150 ms, back up in about 600 ms.
            let (down, up) = (duck_db.abs() / 15.0, duck_db.abs() / 60.0);
            duck_now_db = if duck_target < duck_now_db { (duck_now_db - down.max(0.1)).max(duck_target) } else { (duck_now_db + up.max(0.05)).min(duck_target) };
            master.ducking_db.store(duck_now_db.to_bits(), Ordering::Relaxed);
            let (duck_from, duck_to) = (10f32.powf(duck_prev / 20.0), 10f32.powf(duck_now_db / 20.0));

            // Pass 2: into the mixes.
            let mut rec_mix = vec![0.0f32; BLOCK * 2];
            let mut stream_mix = vec![0.0f32; BLOCK * 2];
            let mut solos: Vec<(usize, Vec<f32>)> = Vec::new();
            let mut tracks: Vec<(usize, bool, Vec<f32>)> = Vec::new();
            let mut contrib: Vec<(usize, bool, bool, Vec<f32>)> = Vec::new();
            let mut talkback_sig: Option<Vec<f32>> = None;
            for (i, inp) in inputs.iter().enumerate() {
                let strip = &mut strips[i];
                let g = inp.shared.gain();
                let g_from = std::mem::replace(&mut strip.gain, g);
                let Some(buf) = processed[i].as_ref() else { continue };
                if wanted.contains(&MixKind::Input(i)) {
                    solos.push((i, slide(buf, g_from, g)));
                }
                if wanted.contains(&MixKind::Track { input: i, post_fader: false }) {
                    tracks.push((i, false, buf.clone()));
                }
                let post = wanted.contains(&MixKind::Track { input: i, post_fader: true });
                if Some(i) == talkback_input {
                    // Talkback: only ever in feeds with talkback, while pressed.
                    if talkback_on {
                        talkback_sig = Some(slide(buf, g_from, g));
                    }
                    if post {
                        tracks.push((i, true, vec![0.0; buf.len()]));
                    }
                    continue;
                }
                let mut post_buf = if post { vec![0.0f32; buf.len()] } else { Vec::new() };
                let to_rec = inp.shared.to_recording.load(Ordering::Relaxed);
                let to_stream = inp.shared.to_stream.load(Ordering::Relaxed);
                if strip.level == 0.0 && strip.target == 0.0 {
                    if post {
                        tracks.push((i, true, post_buf));
                    }
                    continue;
                }
                let ducked = inp.shared.duck.load(Ordering::Relaxed);
                let (am_a, am_b) = (db_to_gain(am_from[i]), db_to_gain(strip.am_db));
                let keep = minus_any & (1u64 << i.min(63)) != 0 && i < 64;
                let mut mine = if keep { vec![0.0f32; buf.len()] } else { Vec::new() };
                let frames = buf.len() / 2;
                for (k, f) in buf.chunks_exact(2).enumerate() {
                    if strip.level != strip.target {
                        strip.level = if strip.target > strip.level { (strip.level + strip.step).min(strip.target) } else { (strip.level - strip.step).max(strip.target) };
                    }
                    let duck = if ducked { duck_from + (duck_to - duck_from) * (k as f32 / frames as f32) } else { 1.0 };
                    let am = am_a + (am_b - am_a) * (k as f32 / frames as f32);
                    // (A fader that's moving slides too, or it would click.)
                    let fader = g_from + (g - g_from) * (k as f32 / frames as f32);
                    let gl = fader * strip.level * duck * am;
                    let (l, r) = (f[0] * gl, f[1] * gl);
                    if post {
                        post_buf[2 * k] = l;
                        post_buf[2 * k + 1] = r;
                    }
                    if keep {
                        mine[2 * k] = l;
                        mine[2 * k + 1] = r;
                    }
                    if to_rec {
                        rec_mix[2 * k] += l;
                        rec_mix[2 * k + 1] += r;
                    }
                    if to_stream {
                        stream_mix[2 * k] += l;
                        stream_mix[2 * k + 1] += r;
                    }
                }
                if post {
                    tracks.push((i, true, post_buf));
                }
                if keep {
                    contrib.push((i, to_rec, to_stream, mine));
                }
            }
            // The mixes before their master sections, for feeds that leave someone out.
            let (rec_raw, stream_raw) = if minus_any != 0 { (rec_mix.clone(), stream_mix.clone()) } else { (Vec::new(), Vec::new()) };
            // Integrated loudness restarts with each take / stream.
            if master.reset_recording.swap(false, Ordering::Relaxed) {
                rec.meter.reset_integrated();
            }
            if master.reset_stream.swap(false, Ordering::Relaxed) {
                stream.meter.reset_integrated();
            }
            rec.finish(&mut rec_mix, &master);
            let levelling = master.levelling.load(Ordering::Relaxed);
            // (The leveller always runs, so a new stream starts at a settled
            // level.)
            if levelling {
                leveller.process(&mut stream_mix, f32::from_bits(master.target_lufs.load(Ordering::Relaxed)) as f64);
            }
            // The stream's limiter and loudness meter, while anyone could hear
            // or see them; fresh when they come back into use.
            let stream_used = master.stream_shown.load(Ordering::Relaxed) || taps.lock_ok().iter().any(|(_, k, _)| matches!(k, MixKind::Stream | MixKind::Feed { stream: true, .. }));
            if stream_used {
                if !stream_was_used {
                    stream = Master::new();
                }
                stream.finish(&mut stream_mix, &master);
            }
            stream_was_used = stream_used;
            let dim = 10f32.powf(f32::from_bits(master.talkback_dim_db.load(Ordering::Relaxed)) / 20.0);
            let rec_block = AudioBlock { pts: t, rate: MIX_RATE, channels: 2, samples: rec_mix };
            let stream_block = AudioBlock { pts: t, rate: MIX_RATE, channels: 2, samples: stream_mix };
            // Fade to black: what's recorded and streamed fades too (feeds to
            // headphones and callers don't).
            let (g0, g1) = (master.program_gain_at(t), master.program_gain_at(t + BLOCK_NS));
            // (At full level, the blocks themselves: no copies.)
            fn faded(b: &AudioBlock, g0: f32, g1: f32) -> std::borrow::Cow<'_, AudioBlock> {
                if g0 >= 1.0 && g1 >= 1.0 {
                    return std::borrow::Cow::Borrowed(b);
                }
                let n = b.samples.len() / 2;
                let mut out = b.clone();
                for (k, f) in out.samples.chunks_exact_mut(2).enumerate() {
                    let g = g0 + (g1 - g0) * (k as f32 / n as f32);
                    f[0] *= g;
                    f[1] *= g;
                }
                std::borrow::Cow::Owned(out)
            }
            let (rec_out, stream_out) = (faded(&rec_block, g0, g1), faded(&stream_block, g0, g1));
            // Each mix-minus feed worked out (and limited) once a block, however
            // many guests share it.
            let mut feeds: std::collections::HashMap<(bool, u64), Vec<f32>> = std::collections::HashMap::new();
            for (id, kind, tap) in taps.lock_ok().iter() {
                let block = match kind {
                    MixKind::Recording => rec_out.clone().into_owned(),
                    MixKind::Stream => stream_out.clone().into_owned(),
                    MixKind::Input(i) => match solos.iter().find(|s| s.0 == *i) {
                        Some((_, s)) => AudioBlock { pts: t, rate: MIX_RATE, channels: 2, samples: s.clone() },
                        None => AudioBlock { pts: t, rate: MIX_RATE, channels: 2, samples: vec![0.0; BLOCK * 2] },
                    },
                    MixKind::Track { input, post_fader } => match tracks.iter().find(|s| s.0 == *input && s.1 == *post_fader) {
                        Some((_, _, s)) => AudioBlock { pts: t, rate: MIX_RATE, channels: 2, samples: s.clone() },
                        None => AudioBlock { pts: t, rate: MIX_RATE, channels: 2, samples: vec![0.0; BLOCK * 2] },
                    },
                    MixKind::Feed { stream: is_stream, minus, talkback } => {
                        let mut out = if *minus == 0 {
                            if *is_stream { stream_block.samples.clone() } else { rec_block.samples.clone() }
                        } else {
                            feeds
                                .entry((*is_stream, *minus))
                                .or_insert_with(|| {
                                    let mut o = if *is_stream { stream_raw.clone() } else { rec_raw.clone() };
                                    for (i, to_rec, to_stream, c) in &contrib {
                                        if minus & (1u64 << i) != 0 && (if *is_stream { *to_stream } else { *to_rec }) {
                                            for (a, b) in o.iter_mut().zip(c) {
                                                *a -= b;
                                            }
                                        }
                                    }
                                    feed_limiters.entry((*is_stream, *minus)).or_insert_with(|| Limiter::new(-1.0)).process(&mut o);
                                    o
                                })
                                .clone()
                        };
                        if *talkback {
                            if let Some(tb) = &talkback_sig {
                                for (a, b) in out.iter_mut().zip(tb) {
                                    *a = *a * dim + b;
                                }
                            }
                        }
                        AudioBlock { pts: t, rate: MIX_RATE, channels: 2, samples: out }
                    }
                };
                if let (Err(crossbeam_channel::TrySendError::Full(_)), MixKind::Recording) = (tap.try_send(block), kind) {
                    note_tap_drop(*id);
                }
            }
            // (Feeds nobody listens to any more are forgotten.)
            if !feeds.is_empty() || !feed_limiters.is_empty() {
                feed_limiters.retain(|k, _| feeds.contains_key(k));
            }
            n += 1;
            if n.is_multiple_of(5) {
                let mut st = status.lock_ok();
                for (i, s) in strips.iter_mut().enumerate() {
                    if s.aligner.is_some() {
                        let (peak_db, rms_db) = s.meter.take();
                        st.meters.insert(format!("a{i}"), Meter { peak_db, rms_db });
                    }
                }
                let (peak_db, rms_db) = rec.peaks.take();
                // (Any block since the last look counts: the peaks are kept.)
                if peak_db.iter().any(|d| *d > super::health::SILENT_DB) {
                    st.mix_heard = Some(std::time::Instant::now());
                }
                st.meters.insert("mix".into(), Meter { peak_db, rms_db });
                let (peak_db, rms_db) = stream.peaks.take();
                st.meters.insert("stream".into(), Meter { peak_db, rms_db });
                st.loudness = MixLoudness { recording: rec.loudness(), stream: stream.loudness(), stream_gain_db: levelling.then_some(leveller.gain_db as f32) };
            }
            t += BLOCK_NS;
            let now = clock::now();
            if now > t + latency + 500_000_000 {
                // Fell far behind (machine asleep?): jump to now.
                t = (now - latency) / BLOCK_NS * BLOCK_NS;
            }
        });
        if !ok {
            t += BLOCK_NS;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1 kHz tone burst at input time `beep`, sampled at an input clock
    /// running `ppm` fast. Returns blocks with (slightly jittery) host
    /// timestamps, as a real device would deliver.
    fn simulate(rate: u32, ppm: f64, seconds: f64, beep: Ns) -> Vec<(Ns, Vec<f32>)> {
        let true_rate = rate as f64 * (1.0 + ppm * 1e-6);
        let per_block = 512usize;
        let mut out = Vec::new();
        let mut frame = 0u64;
        let mut jitter = 12345u64;
        while (frame as f64) / true_rate < seconds {
            let t0 = frame as f64 / true_rate;
            jitter = jitter.wrapping_mul(6364136223846793005).wrapping_add(1);
            let j = ((jitter >> 33) % 400) as i64 * 1000 - 200_000; // ±0.2 ms
            let pts = 1_000_000_000 + (t0 * 1e9) as i64 + j;
            let mut s = Vec::with_capacity(per_block * 2);
            for i in 0..per_block {
                let t = 1_000_000_000 + (((frame + i as u64) as f64 / true_rate) * 1e9) as i64;
                let v = if t >= beep && t < beep + 5_000_000 { 0.9 } else { 0.0 };
                s.push(v);
                s.push(v);
            }
            out.push((pts, s));
            frame += per_block as u64;
        }
        out
    }

    fn run(rate: u32, ppm: f64, seconds: f64) -> (f64, Ns) {
        let beep = 1_000_000_000 + ((seconds - 2.0) * 1e9) as i64;
        let blocks = simulate(rate, ppm, seconds, beep);
        let mut a = Aligner::new(rate);
        let mut bi = 0;
        let mut t = 1_000_000_000i64;
        let mut out = vec![0.0f32; BLOCK * 2];
        let mut worst_late = 0.0f64;
        let mut beep_at = None;
        let end = 1_000_000_000 + ((seconds - 0.5) * 1e9) as i64;
        while t < end {
            // Deliver everything captured up to t + 50 ms (mixer latency).
            while bi < blocks.len() && blocks[bi].0 <= t + 50_000_000 {
                a.push(blocks[bi].0, &blocks[bi].1);
                bi += 1;
            }
            a.read(t, &mut out);
            if t > 1_000_000_000 + 10 * NS_PER_SEC {
                worst_late = worst_late.max(a.last_error_ns.abs());
            }
            if beep_at.is_none() {
                if let Some(i) = out.chunks(2).position(|f| f[0] > 0.45) {
                    beep_at = Some(t + i as i64 * NS_PER_SEC / MIX_RATE as i64);
                }
            }
            t += BLOCK_NS;
        }
        (worst_late, beep_at.expect("beep not found") - beep)
    }

    #[test]
    fn locks_to_drifting_clock() {
        // 80 ppm fast for 10 minutes = 48 ms of drift if uncorrected.
        let (err, beep_offset) = run(48_000, 80.0, 600.0);
        eprintln!("48k +80ppm: worst error {:.3} ms, beep offset {:.3} ms", err / 1e6, beep_offset as f64 / 1e6);
        assert!(err < 1.0e6, "alignment error {err} ns");
        assert!(beep_offset.abs() < 1_500_000, "beep {beep_offset} ns off");
    }

    /// Audio that starts a few milliseconds into the block being read (an
    /// input just added, or just started): silence first, then the audio,
    /// in the right place.
    #[test]
    fn audio_starting_mid_block() {
        let mut a = Aligner::new(MIX_RATE);
        let t = 10 * NS_PER_SEC;
        // The first audio is captured 4 ms into the block.
        let start = t + 4_000_000;
        for k in 0..30 {
            a.push(start + k * BLOCK_NS, &vec![0.5f32; BLOCK * 2]);
        }
        let mut out = vec![0.0f32; BLOCK * 2];
        let mut blocks = Vec::new();
        for k in 0..6 {
            assert!(a.read(t + k * BLOCK_NS, &mut out) || k == 0);
            blocks.push(out.clone());
        }
        // Once it's going: steady audio, never a panic or a gap.
        assert!(blocks[4].iter().all(|v| (v - 0.5).abs() < 0.02), "steady: {:?}", &blocks[4][..8]);
    }

    #[test]
    fn converts_44k1() {
        let (err, beep_offset) = run(44_100, -30.0, 120.0);
        eprintln!("44.1k -30ppm: worst error {:.3} ms, beep offset {:.3} ms", err / 1e6, beep_offset as f64 / 1e6);
        assert!(err < 1.0e6, "alignment error {err} ns");
        assert!(beep_offset.abs() < 1_500_000, "beep {beep_offset} ns off");
    }

    /// Run the mixer on steady inputs (one constant value each, both
    /// channels) and return the last block each tap got.
    fn mix(values: &[f32], cfgs: Vec<crate::config::AudioConfig>, kinds: Vec<MixKind>, setup: impl FnOnce(&MixShared)) -> Vec<Vec<f32>> {
        let now = clock::now();
        let mut inputs = Vec::new();
        for (v, cfg) in values.iter().zip(cfgs) {
            let (tx, rx) = crossbeam_channel::bounded(2000);
            let mut t = now - 300_000_000;
            while t < now + 2_500_000_000 {
                tx.send(AudioBlock { pts: t, rate: MIX_RATE, channels: 2, samples: vec![*v; BLOCK * 2] }).unwrap();
                t += BLOCK_NS;
            }
            inputs.push(MixInput { rx, left: 1, right: 2, delay: 0, shared: InputShared::new(&cfg), gaps_expected: false });
        }
        let names = (0..inputs.len()).map(|i| format!("In {i}")).collect();
        let master = MixShared::new(&crate::config::MixConfig { limiter: false, ducking: true, ..Default::default() });
        setup(&master);
        let taps: MixTaps = Arc::new(Mutex::new(Vec::new()));
        let mut rxs = Vec::new();
        for (id, k) in kinds.into_iter().enumerate() {
            let (tx, rx) = crossbeam_channel::unbounded();
            taps.lock_ok().push((id as u64, k, tx));
            rxs.push(rx);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let st = Arc::new(Mutex::new(Status::default()));
        let (s2, m2) = (stop.clone(), master.clone());
        let th = std::thread::spawn(move || run_mixer(inputs, names, taps, m2, st, s2, 60_000_000));
        // Let it settle for 1.2 s of mixing, however busy the computer is
        // (a fixed sleep could end before a starved mixer had sent anything).
        let mut last: Vec<Option<Vec<f32>>> = vec![None; rxs.len()];
        let mut counts = vec![0usize; rxs.len()];
        let enough = (1_200_000_000 / BLOCK_NS) as usize;
        let start = std::time::Instant::now();
        while counts.iter().any(|&c| c < enough) && start.elapsed() < std::time::Duration::from_secs(20) {
            std::thread::sleep(std::time::Duration::from_millis(20));
            for (i, r) in rxs.iter().enumerate() {
                for b in r.try_iter() {
                    counts[i] += 1;
                    last[i] = Some(b.samples);
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
        th.join().unwrap();
        last.into_iter().map(Option::unwrap_or_default).collect()
    }

    fn input(duck: bool) -> crate::config::AudioConfig {
        crate::config::AudioConfig { duck, ..Default::default() }
    }

    #[test]
    fn mix_minus_leaves_the_caller_out() {
        let out = mix(&[0.1, 0.2, 0.05], vec![input(false), input(false), input(false)], vec![MixKind::Recording, MixKind::Feed { stream: false, minus: 0b010, talkback: false }], |_| {});
        let (all, minus) = (out[0][100], out[1][100]);
        assert!((all - 0.35).abs() < 0.01, "everyone: {all}");
        assert!((minus - 0.15).abs() < 0.01, "without input 2: {minus}");
    }

    /// Inputs removed, moved and added while it runs: kept ones carry on,
    /// and every tap follows its input to its new number.
    #[test]
    fn inputs_change_while_mixing() {
        let now = clock::now();
        let feed = |v: f32| {
            let (tx, rx) = crossbeam_channel::bounded(4000);
            let mut t = now - 300_000_000;
            while t < now + 3_000_000_000 {
                tx.send(AudioBlock { pts: t, rate: MIX_RATE, channels: 2, samples: vec![v; BLOCK * 2] }).unwrap();
                t += BLOCK_NS;
            }
            (tx, rx)
        };
        let cfg = input(false);
        let mut inputs = Vec::new();
        let mut keep_tx = Vec::new();
        let mut shared = Vec::new();
        for v in [0.1, 0.2, 0.05] {
            let (tx, rx) = feed(v);
            keep_tx.push(tx);
            let s = InputShared::new(&cfg);
            shared.push(s.clone());
            inputs.push(MixInput { rx, left: 1, right: 2, delay: 0, shared: s, gaps_expected: false });
        }
        let master = MixShared::new(&crate::config::MixConfig { limiter: false, ..Default::default() });
        let taps: MixTaps = Arc::new(Mutex::new(Vec::new()));
        let kinds = [MixKind::Recording, MixKind::Input(1), MixKind::Feed { stream: false, minus: 0b010, talkback: false }, MixKind::Track { input: 2, post_fader: false }];
        let mut rxs = Vec::new();
        for (id, k) in kinds.into_iter().enumerate() {
            let (tx, rx) = crossbeam_channel::unbounded();
            taps.lock_ok().push((id as u64, k, tx));
            rxs.push(rx);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let st = Arc::new(Mutex::new(Status::default()));
        let (s2, m2, t2, st2) = (stop.clone(), master.clone(), taps.clone(), st.clone());
        let names = vec!["A".to_string(), "B".to_string(), "C".to_string()];
        let th = std::thread::spawn(move || run_mixer(inputs, names, t2, m2, st2, s2, 60_000_000));
        std::thread::sleep(std::time::Duration::from_millis(600));
        let last = |r: &crossbeam_channel::Receiver<AudioBlock>| r.try_iter().last().map(|b| b.samples[100]).unwrap_or(-1.0);
        let before: Vec<f32> = rxs.iter().map(last).collect();
        assert!((before[0] - 0.35).abs() < 0.01 && (before[1] - 0.2).abs() < 0.01 && (before[2] - 0.15).abs() < 0.01 && (before[3] - 0.05).abs() < 0.01, "{before:?}");
        // A goes; B and C move up; D (0.4) joins at the end.
        let (_dtx, drx) = feed(0.4);
        let d = MixInput { rx: drx, left: 1, right: 2, delay: 0, shared: InputShared::new(&cfg), gaps_expected: false };
        master.set_lineup(vec![MixSlot::Keep(1, shared[1].clone()), MixSlot::Keep(2, shared[2].clone()), MixSlot::New(d)], vec!["B".into(), "C".into(), "D".into()]);
        let kinds_now: Vec<MixKind> = taps.lock_ok().iter().map(|t| t.1).collect();
        assert_eq!(kinds_now[1], MixKind::Input(0), "B's solo follows B");
        assert_eq!(kinds_now[2], MixKind::Feed { stream: false, minus: 0b001, talkback: false });
        assert_eq!(kinds_now[3], MixKind::Track { input: 1, post_fader: false });
        for r in &rxs {
            let _ = r.try_iter().count();
        }
        std::thread::sleep(std::time::Duration::from_millis(600));
        let after: Vec<f32> = rxs.iter().map(last).collect();
        stop.store(true, Ordering::Relaxed);
        th.join().unwrap();
        assert!((after[0] - 0.65).abs() < 0.01, "B + C + D: {after:?}");
        assert!((after[1] - 0.2).abs() < 0.01, "still B on its own: {after:?}");
        assert!((after[2] - 0.45).abs() < 0.01, "still without B: {after:?}");
        assert!((after[3] - 0.05).abs() < 0.01, "still C's track: {after:?}");
        assert!(!st.lock_ok().meters.contains_key("a3"));
    }

    #[test]
    fn talkback_reaches_feeds_only() {
        let feeds = vec![MixKind::Recording, MixKind::Feed { stream: false, minus: 0, talkback: true }, MixKind::Feed { stream: false, minus: 0, talkback: false }];
        let out = mix(&[0.2, 0.3], vec![input(false), input(false)], feeds.clone(), |m| {
            m.set_talkback_input(Some(1));
            m.set_talkback(true);
        });
        // The talkback mic is never in the recording; the feed hears it over
        // the mix dipped by 12 dB.
        assert!((out[0][100] - 0.2).abs() < 0.01, "recording: {}", out[0][100]);
        let dipped = 0.2 * 10f32.powf(-12.0 / 20.0);
        assert!((out[1][100] - (dipped + 0.3)).abs() < 0.01, "talkback feed: {}", out[1][100]);
        assert!((out[2][100] - 0.2).abs() < 0.01, "no-talkback feed: {}", out[2][100]);
        // Not pressed: nothing.
        let out = mix(&[0.2, 0.3], vec![input(false), input(false)], feeds, |m| m.set_talkback_input(Some(1)));
        assert!((out[1][100] - 0.2).abs() < 0.01);
    }

    #[test]
    fn fade_to_black_fades_the_program_only() {
        let kinds = vec![MixKind::Recording, MixKind::Stream, MixKind::Feed { stream: false, minus: 0, talkback: false }];
        let out = mix(&[0.2], vec![input(false)], kinds, |m| m.fade_program(0.0, 0, 1));
        assert!(out[0][100].abs() < 1e-6, "recording: {}", out[0][100]);
        assert!(out[1][100].abs() < 1e-6, "stream: {}", out[1][100]);
        assert!((out[2][100] - 0.2).abs() < 0.01, "headphones still hear it: {}", out[2][100]);
        let m = MixShared::new(&Default::default());
        m.fade_program(0.0, 1_000, 1_000);
        assert_eq!(m.program_gain_at(500), 1.0);
        assert!((m.program_gain_at(1_500) - 0.5).abs() < 1e-3);
        assert_eq!(m.program_gain_at(5_000), 0.0);
    }

    #[test]
    fn music_ducks_under_voices() {
        // Music at 0.1 (ducked), a voice at 0.3: the music drops 12 dB.
        let out = mix(&[0.1, 0.3], vec![input(true), input(false)], vec![MixKind::Recording], |_| {});
        let want = 0.3 + 0.1 * 10f32.powf(-12.0 / 20.0);
        assert!((out[0][100] - want).abs() < 0.01, "{} (want {want})", out[0][100]);
        // Nobody talking (the voice is below the threshold): music stays up.
        let out = mix(&[0.1, 0.001], vec![input(true), input(false)], vec![MixKind::Recording], |_| {});
        assert!((out[0][100] - 0.101).abs() < 0.01, "{}", out[0][100]);
        // Ducking switched off: the music stays up while the voice talks.
        let out = mix(&[0.1, 0.3], vec![input(true), input(false)], vec![MixKind::Recording], |m| m.apply(&crate::config::MixConfig { limiter: false, ducking: false, ..Default::default() }));
        assert!((out[0][100] - 0.4).abs() < 0.01, "{}", out[0][100]);
    }

    #[test]
    fn automix_shares_the_level() {
        let mic = || crate::config::AudioConfig { automix: true, ..Default::default() };
        let tracks = vec![MixKind::Track { input: 0, post_fader: true }, MixKind::Track { input: 1, post_fader: true }, MixKind::Track { input: 2, post_fader: true }];
        let on = |m: &MixShared| m.apply(&crate::config::MixConfig { limiter: false, automix: true, ..Default::default() });
        // One talking: they stay up, the quiet one goes down (as far as it goes).
        let out = mix(&[0.3, 0.003, 0.2], vec![mic(), mic(), input(false)], tracks.clone(), on);
        assert!((out[0][100] - 0.3).abs() < 0.01, "talker: {}", out[0][100]);
        let floor = 0.003 * 10f32.powf(AUTOMIX_FLOOR_DB / 20.0);
        assert!((out[1][100] - floor).abs() < 1e-4, "quiet mic: {} (want {floor})", out[1][100]);
        assert!((out[2][100] - 0.2).abs() < 0.01, "not an auto-mixed input: {}", out[2][100]);
        // Two talking equally: each 3 dB down, so together they're as loud as one.
        let out = mix(&[0.1, 0.1], vec![mic(), mic()], tracks.clone(), on);
        let half = 0.1 * 10f32.powf(-3.0103 / 20.0);
        assert!((out[0][100] - half).abs() < 0.002 && (out[1][100] - half).abs() < 0.002, "{} {}", out[0][100], out[1][100]);
        // Switched off: nothing changes.
        let out = mix(&[0.3, 0.003], vec![mic(), mic()], tracks, |_| {});
        assert!((out[1][100] - 0.003).abs() < 1e-4, "{}", out[1][100]);
    }

    /// An input with a lip sync delay is heard that much later, to the
    /// sample, and is whole with the usual wait: its sound is ready early.
    #[test]
    fn a_delayed_input_is_whole_without_a_longer_wait() {
        let stop = Arc::new(AtomicBool::new(false));
        let (now, later) = (InputShared::new(&input(false)), InputShared::new(&input(false)));
        // Clicks every half second, arriving as they're captured.
        let ((tx_a, rx_a), (tx_b, rx_b)) = (crossbeam_channel::unbounded(), crossbeam_channel::unbounded());
        let s1 = stop.clone();
        std::thread::spawn(move || {
            let mut t = clock::now() / BLOCK_NS * BLOCK_NS;
            while !s1.load(Ordering::Relaxed) {
                clock::sleep_until(t + BLOCK_NS);
                let b = AudioBlock { pts: t, rate: MIX_RATE, channels: 2, samples: vec![if t % (NS_PER_SEC / 2) == 0 { 0.5 } else { 0.0 }; BLOCK * 2] };
                let _ = (tx_a.send(b.clone()), tx_b.send(b));
                t += BLOCK_NS;
            }
        });
        let inputs = [(rx_a, 0, &now), (rx_b, 150_000_000, &later)].map(|(rx, delay, s)| MixInput { rx, left: 1, right: 2, delay, shared: s.clone(), gaps_expected: false });
        let taps: MixTaps = Arc::new(Mutex::new(Vec::new()));
        let rxs = [0, 1].map(|i| {
            let (tx, rx) = crossbeam_channel::unbounded();
            taps.lock_ok().push((i as u64, MixKind::Track { input: i, post_fader: true }, tx));
            rx
        });
        let master = MixShared::new(&crate::config::MixConfig { limiter: false, ..Default::default() });
        let s2 = stop.clone();
        let th = std::thread::spawn(move || run_mixer(inputs.into(), vec!["Now".into(), "Later".into()], taps, master, Arc::new(Mutex::new(Status::default())), s2, 60_000_000));
        std::thread::sleep(std::time::Duration::from_millis(2_600));
        stop.store(true, Ordering::Relaxed);
        th.join().unwrap();
        // Where each click starts, in samples since the clock's zero.
        let clicks = rxs.map(|r| {
            let (mut found, mut up) = (Vec::new(), false);
            for b in r.try_iter() {
                for (k, f) in b.samples.chunks_exact(2).enumerate() {
                    if (f[0] > 0.25) != up {
                        up = !up;
                        if up {
                            found.push(b.pts * MIX_RATE as i64 / NS_PER_SEC + k as i64);
                        }
                    }
                }
            }
            found
        });
        let apart: Vec<i64> = clicks[1].iter().filter_map(|c| clicks[0].iter().find(|a| (c - *a - 7_200).abs() < 1_000).map(|a| c - a)).collect();
        assert!(apart.len() >= 3, "every click in both: {clicks:?}");
        // (A busy computer can make both late, and sound that's put back in
        // time is a few milliseconds out, the once: said, and counted.)
        let out = apart.iter().filter(|d| (**d - 7_200).abs() > 24).count();
        let put_back = (now.resyncs() + later.resyncs()) as usize;
        assert!(out <= put_back && apart.len() - out >= 3, "150 ms is 7200 samples: {apart:?} ({put_back} put back in time)");
        assert!(later.resyncs() <= now.resyncs(), "{} {}", later.resyncs(), now.resyncs());
    }

    /// Riding a fader slides the level rather than jumping it a hundred
    /// times a second. Nothing fades in when the mixer starts.
    #[test]
    fn a_moving_fader_leaves_no_steps_in_the_mix() {
        ride_a_fader(MixKind::Recording, false);
    }

    /// Nor in the headphones with that input soloed, or in the presenters'
    /// ears while it's the talkback mic.
    #[test]
    fn a_moving_fader_leaves_no_steps_in_solo_or_talkback() {
        ride_a_fader(MixKind::Input(0), false);
        ride_a_fader(MixKind::Feed { stream: false, minus: 0, talkback: true }, true);
    }

    fn ride_a_fader(kind: MixKind, talkback: bool) {
        let stop = Arc::new(AtomicBool::new(false));
        let shared = InputShared::new(&crate::config::AudioConfig { gain_db: -6.0, ..input(false) });
        let (audio, rx) = crossbeam_channel::unbounded();
        let now = clock::now();
        for t in (now - 300_000_000..now + 8 * NS_PER_SEC).step_by(BLOCK_NS as usize) {
            audio.send(AudioBlock { pts: t, rate: MIX_RATE, channels: 2, samples: vec![0.5; BLOCK * 2] }).unwrap();
        }
        let inputs = vec![MixInput { rx, left: 1, right: 2, delay: 0, shared: shared.clone(), gaps_expected: false }];
        let taps: MixTaps = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = crossbeam_channel::unbounded();
        taps.lock_ok().push((1, kind, tx));
        let master = MixShared::new(&crate::config::MixConfig { limiter: false, ..Default::default() });
        if talkback {
            master.set_talkback_input(Some(0));
            master.set_talkback(true);
        }
        let s2 = stop.clone();
        let th = std::thread::spawn(move || run_mixer(inputs, vec!["Music".into()], taps, master, Arc::new(Mutex::new(Status::default())), s2, 60_000_000));
        std::thread::sleep(std::time::Duration::from_millis(400));
        let at = |db: f32| 0.5 * 10f32.powf(db / 20.0);
        let start: Vec<f32> = rx.try_iter().flat_map(|b| b.samples).step_by(2).collect();
        let peak = start.iter().fold(0f32, |a, b| a.max(*b));
        assert!((peak - at(-6.0)).abs() < 0.01, "starts at its own level: {peak}");
        // Down 30 dB and back up again, a decibel or so at a time; then all at once.
        for db in (0..60).map(|k| -6.0 - (30 - i32::abs(30 - k)) as f64) {
            shared.set_gain_db(db);
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        shared.set_gain_db(-60.0);
        std::thread::sleep(std::time::Duration::from_millis(200));
        stop.store(true, Ordering::Relaxed);
        th.join().unwrap();
        let ride: Vec<f32> = rx.try_iter().flat_map(|b| b.samples).step_by(2).collect();
        let step = ride.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(step < 0.002, "the biggest step between two samples: {step}");
        let end = *ride.last().unwrap();
        assert!((end - at(-60.0)).abs() < 1e-4, "and ends where the fader is: {end}");
    }

    /// One mic in a two-input interface: noticed after enough talking, and
    /// heard on both sides once it's put in the middle. Two mics, a one-mic
    /// input and a quiet room aren't.
    #[test]
    fn a_mic_on_one_side_only_is_noticed() {
        let block = |l: f32, r: f32| AudioBlock { pts: 0, rate: MIX_RATE, channels: 2, samples: [l, r].repeat(BLOCK) };
        let hear = |s: &InputShared, secs: usize, l: f32, r: f32| {
            for _ in 0..secs * 100 {
                let b = block(l, r);
                s.update_levels(&b);
                s.note_sides(&b, 1, 2);
            }
        };
        let heard = |secs: usize, l: f32, r: f32| {
            let s = InputShared::new(&input(false));
            hear(&s, secs, l, r);
            s
        };
        assert_eq!(heard(31, 0.1, 0.0001).one_sided(), Some(true));
        assert_eq!(heard(31, 0.0, 0.1).one_sided(), Some(false));
        assert_eq!(heard(20, 0.1, 0.0).one_sided(), None, "not long enough");
        assert_eq!(heard(60, 0.1, 0.02).one_sided(), None, "the other mic hears them too");
        assert_eq!(heard(60, 0.001, 0.0).one_sided(), None, "nobody talking");
        // A guest on the other side who's silent for the first half minute:
        // once they've talked it's stereo on purpose, however long the host
        // goes on alone after that.
        let s = heard(31, 0.1, 0.0);
        hear(&s, 6, 0.0, 0.1);
        assert_eq!(s.one_sided(), None);
        hear(&s, 300, 0.1, 0.0);
        assert_eq!(s.one_sided(), None);
        // In the middle: that channel on both sides, and no more to say. Then
        // put back.
        let s = heard(31, 0.0, 0.1);
        s.set_sides(2, 2);
        assert_eq!((s.sides(1, 2), s.one_sided()), ((2, 2), None));
        assert_eq!(select_stereo(&block(0.0, 0.1), 2, 2)[..4], [0.1; 4]);
        s.set_sides(1, 2);
        assert_eq!(s.sides(1, 2), (1, 2));
    }

    /// Real talking: words that rise and die away, with an empty input
    /// hissing beside them. The end of each word mustn't start the count
    /// again, and neither does a knock or two on the empty side.
    #[test]
    fn a_hissing_empty_input_is_still_noticed() {
        for hiss in [-65.0f32, -58.0, -52.0] {
            let s = InputShared::new(&input(false));
            let mut noticed = None;
            for k in 0..120 * 100 {
                // A word a second: 0.6 s of voice, then a pause.
                let t = (k % 100) as f32 / 100.0;
                let voice = if t < 0.6 { 0.14 * (t / 0.6 * std::f32::consts::PI).sin() } else { 0.0 };
                let knock = if k == 700 || k == 1900 { 0.3 } else { 0.0 };
                let b = AudioBlock { pts: 0, rate: MIX_RATE, channels: 2, samples: [voice, db_to_gain(hiss) + knock].repeat(BLOCK) };
                s.update_levels(&b);
                s.note_sides(&b, 1, 2);
                if s.one_sided().is_some() {
                    noticed.get_or_insert(k / 100);
                }
            }
            assert_eq!(s.one_sided(), Some(true), "with the empty input at {hiss} dB");
            assert!(noticed.unwrap() < 100, "noticed after {noticed:?} s, at {hiss} dB");
        }
    }

    /// A mic put in the middle while someone talks: its silent side comes up
    /// smoothly, where a jump would click. The same going back.
    #[test]
    fn putting_a_mic_in_the_middle_doesnt_click() {
        let mut tone = (0..).map(|k| (k as f32 * 220.0 * std::f32::consts::TAU / MIX_RATE as f32).cos() * 0.5);
        let mut block = || AudioBlock { pts: 0, rate: MIX_RATE, channels: 2, samples: tone.by_ref().take(BLOCK).flat_map(|s| [s, 0.0]).collect() };
        let mut heard = select_stereo(&block(), 1, 2);
        heard.extend(change_sides(&block(), (1, 2), (1, 1)));
        heard.extend(select_stereo(&block(), 1, 1));
        heard.extend(change_sides(&block(), (1, 1), (1, 2)));
        heard.extend(select_stereo(&block(), 1, 2));
        let right: Vec<f32> = heard.iter().skip(1).step_by(2).copied().collect();
        let step = right.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
        assert!(step < 0.02, "the biggest step between two samples: {step}");
        assert_eq!(right[BLOCK * 2 - 1], heard[(BLOCK * 2 - 1) * 2], "all the way there by the end of the block");
        assert_eq!(right[BLOCK * 4 - 1], 0.0, "and all the way back");
    }

    /// A level that isn't a number plays as 0 dB rather than silencing the
    /// whole mix. Minus infinity is still all the way down.
    #[test]
    fn a_level_that_isnt_a_number_doesnt_silence_the_mix() {
        let level = |db: f64| crate::config::AudioConfig { gain_db: db, ..Default::default() };
        let out = mix(&[0.1, 0.2, 0.4], vec![input(false), level(f64::NAN), level(f64::NEG_INFINITY)], vec![MixKind::Recording], |_| {});
        assert!((out[0][100] - 0.3).abs() < 0.01, "{}", out[0][100]);
    }

    #[test]
    fn meters() {
        let mut m = MeterAcc::default();
        m.add(&[0.5, -1.0, 0.5, 0.0], 2);
        let (p, r) = m.take();
        assert!((p[0] - -6.02).abs() < 0.1 && p[1].abs() < 0.01);
        assert!((r[0] - -6.02).abs() < 0.1);
    }

    /// A WAV writer that falls behind (a drive that can't keep up): the
    /// sound that didn't fit is counted, for the take's problems, rather
    /// than silently missing.
    #[test]
    fn sound_a_writer_couldnt_take_is_counted() {
        let now = clock::now();
        let (tx, rx) = crossbeam_channel::bounded(2000);
        let mut t = now - 300_000_000;
        while t < now + 2_000_000_000 {
            tx.send(AudioBlock { pts: t, rate: MIX_RATE, channels: 2, samples: vec![0.1; BLOCK * 2] }).unwrap();
            t += BLOCK_NS;
        }
        let cfg = crate::config::AudioConfig::default();
        let shared = InputShared::new(&cfg);
        // Writers that never read: room for a few blocks only.
        let (raw_tx, _raw_rx) = crossbeam_channel::bounded(5);
        shared.start_raw_tap(raw_tx, now);
        let (mix_tx, _mix_rx) = crossbeam_channel::bounded(5);
        let id = 0x5107_d215u64;
        let taps: MixTaps = Arc::new(Mutex::new(vec![(id, MixKind::Recording, mix_tx)]));
        let inputs = vec![MixInput { rx, left: 1, right: 2, delay: 0, shared: shared.clone(), gaps_expected: false }];
        let master = MixShared::new(&crate::config::MixConfig::default());
        let stop = Arc::new(AtomicBool::new(false));
        let st = Arc::new(Mutex::new(Status::default()));
        let s2 = stop.clone();
        let th = std::thread::spawn(move || run_mixer(inputs, vec!["In".into()], taps, master, st, s2, 60_000_000));
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(20) && TAP_DROPS.lock_ok().iter().all(|e| e.0 != id || e.1 < 20 * BLOCK_NS) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        stop.store(true, Ordering::Relaxed);
        th.join().unwrap();
        let lost_raw = shared.stop_raw_tap();
        assert!(lost_raw > 0, "the input's lost sound is counted");
        assert!(tap_drops(id) >= 20 * BLOCK_NS, "and the mix's");
        assert_eq!(tap_drops(id), 0, "(once)");
        assert_eq!(shared.stop_raw_tap(), 0);
    }
}
