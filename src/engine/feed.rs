//! Turning compressed media (from a file, a network stream or NDI) into
//! source pictures and mixer audio on the host clock.

use crate::util::LockExt;
use super::decode::{create_aac_decoder, create_video_decoder, AudioDecoder, DecoderSetup, Reorder, ToMix, VideoDecoder};
use super::sources::SourceSlot;
use crate::media::{clock, AudioBlock, Ns, VideoCodec, VideoFrame, NS_PER_SEC};
use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, Sender};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Audio from video sources (media players, network inputs), for audio
/// inputs set to "source:<name>".
#[derive(Default)]
pub struct AudioHub {
    map: Mutex<HashMap<String, Sender<AudioBlock>>>,
    /// The sound pads, for an input set to "pads".
    pub pads: Mutex<Option<Arc<super::pads::PadBank>>>,
    /// Lines for the Log (taken by the engine).
    notes: Mutex<Vec<String>>,
}

impl AudioHub {
    pub fn new() -> Arc<Self> {
        Arc::new(AudioHub::default())
    }

    fn key(name: &str) -> String {
        name.trim().to_lowercase()
    }

    pub fn register(&self, name: &str, tx: Sender<AudioBlock>) {
        self.map.lock_ok().insert(Self::key(name), tx);
    }

    pub fn unregister(&self, name: &str) {
        self.map.lock_ok().remove(&Self::key(name));
    }

    pub fn send(&self, name: &str, block: AudioBlock) {
        if let Some(tx) = self.map.lock_ok().get(&Self::key(name)) {
            let _ = tx.try_send(block);
        }
    }

    pub fn take_notes(&self) -> Vec<String> {
        std::mem::take(&mut self.notes.lock_ok())
    }
}

/// Keeps the hub registration for an audio input.
pub struct HubInput {
    pub hub: Arc<AudioHub>,
    pub name: String,
}

impl Drop for HubInput {
    fn drop(&mut self) {
        self.hub.unregister(&self.name);
    }
}

/// Delivers pictures to a source slot at their (host clock) times, like a
/// camera would.
pub struct Pacer {
    tx: Option<Sender<VideoFrame>>,
    thread: Option<JoinHandle<()>>,
}

/// Pictures the pacer may hold: the latency's worth at up to 60 fps, with
/// room for bursts (a 4K picture is 12 MB, so not a fixed 120).
fn pacer_room(latency: Ns) -> usize {
    let ms = (latency / 1_000_000).max(0) as usize;
    (ms * 60 / 1000 * 5 / 4 + 8).clamp(16, 120)
}

/// A picture this far ahead of now (more than the buffer, with room for
/// jitter) has a nonsense time and is dropped.
fn too_far_ahead(wait: Ns, latency: Ns) -> bool {
    wait > latency.max(0) + 2 * NS_PER_SEC
}

impl Pacer {
    pub fn new(slot: Arc<SourceSlot>, stop: Arc<AtomicBool>, latency: Ns) -> Pacer {
        let (tx, rx): (Sender<VideoFrame>, Receiver<VideoFrame>) = bounded(pacer_room(latency));
        let thread = std::thread::Builder::new()
            .name("pacer".into())
            .spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let f = match rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(f) => f,
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => break, // the source has gone
                    };
                    if too_far_ahead(f.pts - clock::now(), latency) {
                        continue; // nonsense time: drop
                    }
                    clock::sleep_until(f.pts);
                    slot.push(f);
                }
            })
            .expect("thread");
        Pacer { tx: Some(tx), thread: Some(thread) }
    }

    pub fn send(&self, f: VideoFrame) {
        if let Some(tx) = &self.tx {
            let _ = tx.send_timeout(f, Duration::from_millis(500));
        }
    }
}

impl Drop for Pacer {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// How far back the drift of a sender's clock is judged over (in seconds).
const DRIFT_SECS: i64 = 15;
/// The most a stream is moved in a second to follow its sender's clock: far
/// more than any clock is out by, and far less than anyone hears or sees. (It
/// also puts back the delay a slow network left, and is the most `sound_at`
/// can follow.)
const DRIFT_STEP: Ns = 2_000_000;
/// Sound for longer ago than this has missed the mixer.
const TOO_LATE: Ns = super::audio::MIX_LATENCY - 10_000_000;
/// All of it arriving that late for this long: the stream starts again.
const LATE_FOR: Ns = NS_PER_SEC / 2;

/// The sender's clock against this computer's, from how long before its time
/// each thing arrives. The network only ever makes things later, so the
/// earliest arrival in a while shows where the clock is, whatever the jitter.
#[derive(Default)]
struct Drift {
    /// The most time in hand in each of the last seconds: (second, time).
    best: VecDeque<(i64, Ns)>,
    /// What it was in the first of them.
    usual: Option<Ns>,
    /// When it began (host time).
    since: Option<Ns>,
}

impl Drift {
    /// Something arrived at `now` with `spare` time in hand.
    fn arrived(&mut self, now: Ns, spare: Ns) {
        let sec = now / NS_PER_SEC;
        match self.best.back_mut() {
            Some(b) if b.0 == sec => b.1 = b.1.max(spare),
            _ => self.best.push_back((sec, spare)),
        }
        while self.best.front().is_some_and(|b| b.0 <= sec - DRIFT_SECS) {
            self.best.pop_front();
        }
        let since = *self.since.get_or_insert(now);
        if self.usual.is_none() && now - since >= DRIFT_SECS * NS_PER_SEC {
            self.usual = self.now();
        }
    }

    fn now(&self) -> Option<Ns> {
        self.best.iter().map(|b| b.1).max()
    }

    /// How much time in hand is usual (so far, if it hasn't been judged yet).
    fn normal(&self) -> Option<Ns> {
        self.usual.or(self.now())
    }

    /// Whether anything has arrived in the last couple of seconds.
    fn going(&self, now: Ns) -> bool {
        self.best.back().is_some_and(|b| b.0 >= now / NS_PER_SEC - 2)
    }

    /// How far to move the stream now to put back what has drifted.
    fn step(&self) -> Ns {
        match (self.usual, self.now()) {
            (Some(u), Some(n)) => ((u - n) / 5).clamp(-DRIFT_STEP, DRIFT_STEP),
            _ => 0,
        }
    }

    /// The stream was moved by `by`: everything has that much more in hand.
    fn moved(&mut self, by: Ns) {
        self.best.iter_mut().for_each(|b| b.1 += by);
    }
}

/// Decodes one incoming stream (network or NDI) and plays it out a fixed
/// delay behind real time, which absorbs network jitter.
pub struct Feeder {
    pub name: String,
    hub: Arc<AudioHub>,
    out_size: (u32, u32),
    latency: Ns,
    pacer: Pacer,
    video: Option<(VideoCodec, Vec<Vec<u8>>, Box<dyn VideoDecoder>)>,
    pending_params: Option<(VideoCodec, Vec<Vec<u8>>)>,
    reorder: Reorder,
    bframes: bool,
    waiting_for_key: bool,
    audio: Option<(Vec<u8>, Box<dyn AudioDecoder>, ToMix)>,
    audio_next: Option<Ns>,
    /// host time = stream time + offset
    offset: Option<Ns>,
    /// How its clock runs against this computer's, by its sound and by its
    /// pictures (they can be sent at different times), and when that was
    /// last put right.
    sound_drift: Drift,
    picture_drift: Drift,
    eased: Ns,
    /// Since when all its sound has come too late to be heard.
    late_since: Option<Ns>,
    /// When the Log was last told of that.
    late_said: Option<Ns>,
    pub errors: Vec<String>,
    decoded: Vec<VideoFrame>,
}

impl Feeder {
    pub fn new(name: &str, slot: Arc<SourceSlot>, hub: Arc<AudioHub>, out_size: (u32, u32), latency_ms: u32, stop: Arc<AtomicBool>) -> Feeder {
        Feeder {
            name: name.to_string(),
            hub,
            out_size,
            latency: latency_ms.clamp(20, 5000) as i64 * 1_000_000,
            pacer: Pacer::new(slot, stop, latency_ms.clamp(20, 5000) as i64 * 1_000_000),
            video: None,
            pending_params: None,
            reorder: Reorder::new(0),
            bframes: false,
            waiting_for_key: true,
            audio: None,
            audio_next: None,
            offset: None,
            sound_drift: Drift::default(),
            picture_drift: Drift::default(),
            eased: 0,
            late_since: None,
            late_said: None,
            errors: Vec::new(),
            decoded: Vec::new(),
        }
    }

    /// The stream restarted (new connection): forget timing and decoders.
    pub fn reset(&mut self) {
        self.video = None;
        self.pending_params = None;
        self.audio = None;
        self.audio_next = None;
        self.offset = None;
        self.reorder.clear();
        self.bframes = false;
        self.waiting_for_key = true;
    }

    /// Host time for a stream time (of a sound or a picture that arrived at
    /// `now`), re-anchoring after jumps and following the sender's clock.
    fn host(&mut self, now: Ns, t: Ns, sound: bool) -> Ns {
        let target = now + self.latency;
        let Some(o) = self.offset.filter(|o| ((t + o) - target).abs() < 3 * NS_PER_SEC / 2) else {
            // The same connection, held up or jumped: what's usual is kept, so
            // it's eased back. (A new connection has no offset, and learns its
            // own. One that jumps ahead before that sent what it had saved up
            // all at once, which says nothing about what's usual.)
            let usual = self.offset.map(|o| match t + o < target {
                true => (self.sound_drift.normal(), self.picture_drift.normal()),
                false => (self.sound_drift.usual, self.picture_drift.usual),
            });
            let at = self.anchor(now, t);
            if let Some((sound, picture)) = usual {
                (self.sound_drift.usual, self.picture_drift.usual) = (sound, picture);
            }
            return at;
        };
        let spare = t + o - now;
        if sound {
            // (One that's late catches up, or a slow network has put it all behind.)
            if spare > -TOO_LATE {
                self.late_since = None;
            } else if now - *self.late_since.get_or_insert(now) > LATE_FOR {
                // (Once a minute at most: a bad network can do it over and over.)
                if self.late_said.is_none_or(|t| now - t > 60 * NS_PER_SEC) {
                    self.late_said = Some(now);
                    self.hub.notes.lock_ok().push(format!("{}: its sound was arriving too late, so it started again a little later", self.name));
                }
                // What's usual is kept: once the network is quick again, the
                // stream has more in hand than that, and is eased back to
                // where it was.
                let (sound, picture) = (self.sound_drift.normal(), self.picture_drift.normal());
                let at = self.anchor(now, t);
                (self.sound_drift.usual, self.picture_drift.usual) = (sound, picture);
                return at;
            }
        }
        if sound { &mut self.sound_drift } else { &mut self.picture_drift }.arrived(now, spare);
        if now - self.eased >= NS_PER_SEC {
            self.eased = now;
            // Sound and picture move together, so lip sync stays.
            let by = if self.sound_drift.going(now) { self.sound_drift.step() } else { self.picture_drift.step() };
            self.offset = Some(o + by);
            self.sound_drift.moved(by);
            self.picture_drift.moved(by);
            return t + o + by;
        }
        t + o
    }

    /// Stream time `t` plays the whole buffer from `now`, and the rest follows.
    fn anchor(&mut self, now: Ns, t: Ns) -> Ns {
        self.offset = Some(now + self.latency - t);
        self.audio_next = None;
        self.sound_drift = Drift::default();
        self.picture_drift = Drift::default();
        self.eased = now;
        self.late_since = None;
        now + self.latency
    }

    /// When sound of `frames` (at 48 kHz) that belongs at `host` plays: right
    /// after the last, moved a little at a time when they've grown apart.
    fn sound_at(&mut self, host: Ns, frames: usize) -> Ns {
        let long = frames as i64 * NS_PER_SEC / 48_000;
        let at = match self.audio_next {
            Some(n) if (n - host).abs() < 40_000_000 => n + ((host - n) / 20).clamp(-long / 500, long / 500),
            _ => host,
        };
        self.audio_next = Some(at + long);
        at
    }

    fn note(&mut self, e: String) {
        if self.errors.len() < 20 {
            eprintln!("{}: {e}", self.name);
            self.errors.push(e);
        }
    }

    /// The most recent decoding problem, if any.
    pub fn take_error(&mut self) -> Option<String> {
        self.errors.pop()
    }

    pub fn video_config(&mut self, codec: VideoCodec, params: Vec<Vec<u8>>) {
        if self.video.as_ref().is_some_and(|v| v.0 == codec && v.1 == params) {
            return;
        }
        self.pending_params = Some((codec, params));
    }

    /// One access unit of AVCC NAL units (parameter sets may be inline).
    pub fn video(&mut self, codec: VideoCodec, pts: Ns, dts: Ns, keyframe: bool, data: &[u8]) {
        if pts != dts {
            self.bframes = true;
        }
        if let Some((c, params)) = self.pending_params.take() {
            match create_video_decoder(&DecoderSetup { codec: c, parameter_sets: params.clone(), width: self.out_size.0, height: self.out_size.1, output: self.out_size }) {
                Ok(d) => {
                    self.video = Some((c, params, d));
                    self.waiting_for_key = true;
                }
                Err(e) => self.note(format!("{e:#}")),
            }
        }
        if self.video.as_ref().is_none_or(|v| v.0 != codec) {
            return;
        }
        if self.waiting_for_key {
            if !keyframe {
                return;
            }
            self.waiting_for_key = false;
        }
        let host = self.host(clock::now(), pts, false);
        self.decoded.clear();
        let mut decoded = std::mem::take(&mut self.decoded);
        let r = self.video.as_mut().unwrap().2.decode(data, host, &mut decoded);
        if let Err(e) = r {
            self.note(format!("{e:#}"));
            self.waiting_for_key = true;
            self.decoded = decoded;
            return;
        }
        // Streams with B-frames decode out of order: hold a few to sort.
        self.reorder.set_depth(if self.bframes { 3 } else { 0 });
        for f in decoded.drain(..) {
            let f = if (f.width, f.height) != self.out_size { f.scaled(self.out_size.0, self.out_size.1) } else { f };
            if let Some(out) = self.reorder.push(f) {
                self.pacer.send(out);
            }
        }
        self.decoded = decoded;
    }

    pub fn audio_config(&mut self, asc: &[u8]) {
        if self.audio.as_ref().is_some_and(|a| a.0 == asc) {
            return;
        }
        match create_aac_decoder(asc) {
            Ok(d) => {
                let mix = ToMix::new(d.rate(), d.channels());
                self.audio = Some((asc.to_vec(), d, mix));
                self.audio_next = None;
            }
            Err(e) => self.note(format!("{e:#}")),
        }
    }

    /// One raw AAC frame at stream time `pts`.
    pub fn audio(&mut self, pts: Ns, frame: &[u8]) {
        // The decoder's own delay makes its output that much late.
        let delay = self.audio.as_ref().map(|(_, d, _)| d.delay() as i64 * NS_PER_SEC / d.rate().max(1) as i64).unwrap_or(0);
        let host = self.host(clock::now(), pts - delay, true);
        let Some((_, dec, mix)) = self.audio.as_mut() else { return };
        let pcm = match dec.decode(frame) {
            Ok(p) => p,
            Err(e) => {
                let msg = format!("{e:#}");
                self.note(msg);
                return;
            }
        };
        if !mix.matches(dec.rate(), dec.channels()) {
            *mix = ToMix::new(dec.rate(), dec.channels());
        }
        let host = host - mix.held();
        let out = mix.push(&pcm);
        if out.is_empty() {
            return;
        }
        let at = self.sound_at(host, out.len() / 2);
        self.hub.send(&self.name, AudioBlock { pts: at, rate: 48_000, channels: 2, samples: out });
    }

    /// Raw audio (already PCM) at stream time `pts`, any rate/channels.
    pub fn pcm(&mut self, pts: Ns, rate: u32, channels: u16, samples: &[f32], mix: &mut Option<ToMix>) {
        self.pcm_at(clock::now(), pts, rate, channels, samples, mix)
    }

    /// The same, arriving at `now`.
    fn pcm_at(&mut self, now: Ns, pts: Ns, rate: u32, channels: u16, samples: &[f32], mix: &mut Option<ToMix>) {
        let host = self.host(now, pts, true);
        if mix.as_ref().is_none_or(|m| !m.matches(rate, channels)) {
            *mix = Some(ToMix::new(rate, channels));
        }
        let host = host - mix.as_ref().unwrap().held();
        let out = mix.as_mut().unwrap().push(samples);
        if out.is_empty() {
            return;
        }
        let at = self.sound_at(host, out.len() / 2);
        self.hub.send(&self.name, AudioBlock { pts: at, rate: 48_000, channels: 2, samples: out });
    }

    /// An already-decoded picture at stream time `pts` (NDI).
    pub fn picture(&mut self, pts: Ns, f: VideoFrame) {
        let host = self.host(clock::now(), pts, false);
        let f = if (f.width, f.height) != self.out_size { f.scaled(self.out_size.0, self.out_size.1) } else { f };
        self.pacer.send(VideoFrame { pts: host, ..f });
    }

    /// The video codec this stream announced.
    pub fn codec(&self) -> Option<VideoCodec> {
        self.pending_params.as_ref().map(|p| p.0).or_else(|| self.video.as_ref().map(|v| v.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stream of tone sent by a clock `ppm` millionths slow (or fast), for
    /// `secs`, arriving up to 30 ms late, through the mixer's own resampler.
    /// `late` adds to how long the nth piece (of 50 a second) takes. Returns the
    /// blocks with sound in each stretch of ten seconds, and the feeder.
    fn hear(latency_ms: u32, ppm: i64, secs: i64, late: impl Fn(i64) -> Ns) -> (Vec<usize>, Feeder) {
        use crate::engine::audio::{Aligner, BLOCK, BLOCK_NS, MIX_LATENCY};
        const PIECE: i64 = 20_000_000;
        let slot = SourceSlot::new(0, 0, 50_000_000);
        let hub = AudioHub::new();
        let (tx, rx) = crossbeam_channel::unbounded();
        hub.register("Feed", tx);
        let mut f = Feeder::new("Feed", slot, hub, (64, 36), latency_ms, Arc::new(AtomicBool::new(false)));
        let mut mix = None;
        let mut a = Aligner::new(48_000);
        let t0 = 1_000 * NS_PER_SEC;
        let mut out = vec![0.0f32; BLOCK * 2];
        let mut heard = vec![0usize; (secs / 10) as usize];
        let mut t = t0;
        let mut waiting: VecDeque<AudioBlock> = VecDeque::new();
        for k in 0..secs * 50 {
            // Sent when the sender's clock says, received a little later.
            let sent = t0 + k * PIECE + k * PIECE / 1_000_000 * ppm;
            let now = sent + (k * 7919 % 30) * 1_000_000 + late(k);
            let tone: Vec<f32> = (0..960).flat_map(|i| [((i as f32) * 0.05).sin() * 0.5; 2]).collect();
            f.pcm_at(now, k * PIECE, 48_000, 2, &tone, &mut mix);
            waiting.extend(rx.try_iter());
            while t + BLOCK_NS + MIX_LATENCY <= now {
                for b in waiting.drain(..) {
                    a.push(b.pts, &b.samples);
                }
                if a.read(t, &mut out) && out.iter().any(|s| s.abs() > 0.1) {
                    if let Some(h) = heard.get_mut(((t - t0) / (10 * NS_PER_SEC)) as usize) {
                        *h += 1;
                    }
                }
                t += BLOCK_NS;
            }
        }
        (heard, f)
    }

    /// A sender whose clock is a little out is followed: its sound neither
    /// runs out nor falls behind, however long the show. (Ten times as far out
    /// as real clocks are, so five minutes stand for a long evening.)
    #[test]
    fn follows_the_senders_clock() {
        for ppm in [500, -500] {
            let (heard, f) = hear(80, ppm, 300, |_| 0);
            assert!(heard[1..heard.len() - 1].iter().all(|h| *h >= 998), "{ppm} millionths: sound in every block: {heard:?}");
            let behind = f.sound_drift.now().unwrap() / 1_000_000;
            assert!((70..=90).contains(&behind), "{ppm} millionths: still 80 ms in hand, not {behind}");
        }
    }

    /// The network suddenly takes longer than the buffer allows for: the
    /// sound is back within a second or two, rather than never. A hiccup that
    /// catches up again changes nothing.
    #[test]
    fn sound_that_comes_too_late_starts_again() {
        let (heard, late) = hear(80, 0, 60, |n| if n >= 25 * 50 { 300_000_000 } else { 0 });
        assert!(heard[2] < 990 && heard[2] > 800, "a gap where it changed: {heard:?}");
        assert!(heard[3..5].iter().all(|h| *h >= 998), "and then all of it: {heard:?}");
        assert_eq!(late.hub.take_notes(), ["Feed: its sound was arriving too late, so it started again a little later"], "said once in the Log");
        let (_, before) = hear(80, 0, 20, |_| 0);
        let (_, after) = hear(80, 0, 40, |n| if (1250..1265).contains(&n) { 250_000_000 } else { 0 });
        // (Stream time against host time is where it was.)
        assert!((before.offset.unwrap() - after.offset.unwrap()).abs() < 5_000_000, "{:?} {:?}", before.offset, after.offset);
        assert!(after.hub.take_notes().is_empty());
    }

    /// A few seconds of slow network (audit A4): the stream starts again
    /// later, and comes back to where it was once the network has recovered,
    /// so its picture doesn't trail a local mixer's sound for the whole show.
    #[test]
    fn a_slow_spell_leaves_no_delay_behind() {
        let (_, before) = hear(300, 0, 20, |_| 0);
        let away = |f: &Feeder| (f.offset.unwrap() - before.offset.unwrap()).abs() / 1_000_000;
        // (The last: before it has been running long enough to know what's usual.)
        for (from, to) in [(25, 27), (25, 30), (5, 10)] {
            let slow = move |n: i64| if (from * 50..to * 50).contains(&n) { 600_000_000 } else { 0 };
            let (_, during) = hear(300, 0, to, slow);
            assert!(away(&during) > 500, "{from} to {to} s: it starts again later: {} ms", away(&during));
            let (heard, after) = hear(300, 0, 420, slow);
            assert!(away(&after) <= 5, "{from} to {to} s: {} ms later than it was", away(&after));
            let spell = (from / 10) as usize..=(to / 10) as usize;
            assert!(heard[1..41].iter().enumerate().all(|(i, h)| spell.contains(&(i + 1)) || *h >= 998), "{from} to {to} s: all its sound on the way back: {heard:?}");
        }
    }

    /// Nothing arrives for a while, then all of it at once (a stalled
    /// connection): the time jumps, both ways, and still comes back to where
    /// it was. A connection that starts with a few seconds sent at once
    /// doesn't learn that as its usual delay.
    #[test]
    fn a_stall_that_catches_up_leaves_no_delay_behind() {
        let (_, before) = hear(300, 0, 20, |_| 0);
        let later = |f: &Feeder| (f.offset.unwrap() - before.offset.unwrap()) / 1_000_000;
        // (The second: before it has been running long enough to know what's usual.)
        for (from, to) in [(1250, 1350), (300, 400), (1250, 1500)] {
            let stall = move |n: i64| if (from..to).contains(&n) { (to - n) * 20_000_000 } else { 0 };
            let (_, during) = hear(300, 0, to / 50 + 1, stall);
            assert!(later(&during) > 400, "{from} to {to}: later at first: {} ms", later(&during));
            let (heard, after) = hear(300, 0, 420, stall);
            assert!(later(&after).abs() <= 5, "{from} to {to}: {} ms later than it was", later(&after));
            assert!(heard[4..41].iter().all(|h| *h >= 998), "{from} to {to}: all its sound on the way back: {heard:?}");
        }
        for burst in [100, 220] {
            let saved = move |n: i64| if n < burst { (burst - n) * 20_000_000 } else { 0 };
            let (_, soon) = hear(300, 0, 20, saved);
            let (_, after) = hear(300, 0, 120, saved);
            assert!((later(&after) - later(&soon)).abs() <= 5, "{burst} pieces at once: {} ms later at first, {} ms at the end", later(&soon), later(&after));
        }
    }

    #[test]
    fn pacer_room_follows_latency() {
        // The latency's worth at 60 fps, plus room; never tiny or huge.
        assert_eq!(pacer_room(20_000_000), 16);
        assert_eq!(pacer_room(500_000_000), 45);
        assert!(pacer_room(1_000_000_000) >= 60 + 8);
        assert_eq!(pacer_room(5_000_000_000), 120);
    }

    #[test]
    fn pacer_keeps_pictures_within_a_long_buffer() {
        // A 3 s buffer puts every picture about 3 s ahead: keep them.
        assert!(!too_far_ahead(3 * NS_PER_SEC, 3 * NS_PER_SEC));
        assert!(!too_far_ahead(4_500_000_000, 3 * NS_PER_SEC));
        assert!(!too_far_ahead(300_000_000, 300_000_000));
        // Far beyond the buffer is a broken time.
        assert!(too_far_ahead(2_400_000_000, 300_000_000));
        assert!(too_far_ahead(6 * NS_PER_SEC, 3 * NS_PER_SEC));
    }
}
