//! Encoder interface and selection.
//!
//! * macOS: VideoToolbox (H.264 and HEVC, hardware) and AudioToolbox (AAC).
//! * Windows: Media Foundation (the graphics card's H.264/HEVC encoder, or
//!   Microsoft's software H.264; Windows' AAC encoder).
//! * Linux (development builds): OpenH264 and FDK-AAC, in software.

use crate::media::{AudioConfig, Ns, VideoCodec, VideoFrame, VideoPacket};
use anyhow::Result;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    /// Files: quality first.
    Record,
    /// Live: steady bitrate, low latency.
    Stream,
}

#[derive(Clone, Debug)]
pub struct VideoSettings {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    #[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
    pub purpose: Purpose,
    /// "auto" or a backend name from [`video_backends`].
    pub backend: String,
}

/// Receives encoded packets (from any thread).
pub type VideoSink = Arc<dyn Fn(VideoPacket) + Send + Sync>;

pub trait VideoEncoder: Send {
    /// Encode one frame. `pts` is the frame's time in the output (ns).
    fn encode(&mut self, frame: &VideoFrame, pts: Ns, force_keyframe: bool) -> Result<()>;
    /// Flush; every packet has been delivered to the sink when this returns.
    fn finish(&mut self) -> Result<()>;
    /// Change the bitrate from the next frame on (streaming, when the
    /// connection struggles). False if this encoder can't.
    fn set_bitrate(&mut self, _kbps: u32) -> bool {
        false
    }
}

pub trait AudioEncoder: Send {
    fn config(&self) -> AudioConfig;
    /// Add interleaved samples; returns any complete AAC frames.
    fn push(&mut self, samples: &[f32]) -> Result<Vec<Vec<u8>>>;
    /// Encode what's left. Frames past the input are not returned.
    fn finish(&mut self) -> Result<Vec<Vec<u8>>>;
}

/// Encoder backends available in this build, best first.
pub fn video_backends(codec: VideoCodec) -> Vec<&'static str> {
    let mut v = Vec::new();
    #[cfg(target_os = "macos")]
    {
        let _ = codec;
        v.push("videotoolbox");
    }
    #[cfg(windows)]
    v.extend(crate::platform::win::mf::video_backends(codec));
    #[cfg(not(any(target_os = "macos", windows)))]
    if codec == VideoCodec::H264 {
        v.push("openh264");
    }
    v
}

/// Why a codec can't be used in this build, if it can't.
pub fn codec_problem(codec: VideoCodec) -> Option<String> {
    if video_backends(codec).is_empty() {
        Some(if codec.is_prores() { "ProRes recording needs a Mac".to_string() } else { format!("{} isn't available in this build", codec_name(codec)) })
    } else {
        None
    }
}

pub fn is_hardware(backend: &str) -> bool {
    !matches!(backend, "openh264" | "mf-sw")
}

/// What `--probe-encoders` prints, a line each: the H.264 and HEVC
/// encoders this computer will use, ProRes, AAC, NDI and the GPU the
/// compositor draws with. (More › App › Diagnostics › Test encoders
/// shows the same.) It opens a GPU device, so it's slow-ish: not on the
/// UI thread.
pub fn probe_report() -> Vec<String> {
    let mut out = Vec::new();
    for codec in [VideoCodec::H264, VideoCodec::Hevc] {
        let names: Vec<&str> = video_backends(codec).iter().map(|b| describe_backend(b)).collect();
        out.push(format!("{}: {}", codec_name(codec), if names.is_empty() { "not available".into() } else { names.join(", ") }));
    }
    out.push(match codec_problem(crate::config::Codec::Prores.video_codec()) {
        None => "ProRes: available".into(),
        Some(why) => format!("ProRes: {why}"),
    });
    out.push(match create_aac(48_000, 2, 192) {
        Ok(_) => "AAC: available".into(),
        Err(e) => format!("AAC: {e:#}"),
    });
    out.push(format!("NDI: {}", if super::ndi::available() { "installed" } else { "not installed (optional: NDI Tools from ndi.video)" }));
    out.push(match super::compositor::create_device() {
        Ok((_, _, name)) => format!("Graphics card: {name}"),
        Err(e) => format!("Graphics card: {e:#}"),
    });
    out
}

pub fn describe_backend(backend: &str) -> &'static str {
    match backend {
        "videotoolbox" => "VideoToolbox (hardware)",
        "openh264" => "OpenH264 (software)",
        #[cfg(windows)]
        other => crate::platform::win::mf::describe_backend(other),
        #[cfg(not(windows))]
        _ => "unknown",
    }
}

pub fn codec_name(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "H.264",
        VideoCodec::Hevc => "H.265/HEVC",
        VideoCodec::ProRes(p) => p.label(),
    }
}

/// Resolve "auto" to a real backend name.
pub fn resolve_backend(codec: VideoCodec, wanted: &str) -> Result<&'static str> {
    let list = video_backends(codec);
    if wanted.is_empty() || wanted.eq_ignore_ascii_case("auto") {
        return list.first().copied().ok_or_else(|| anyhow::anyhow!("this version of Cutaway can't record or stream {}", codec_name(codec)));
    }
    list.into_iter()
        .find(|b| b.eq_ignore_ascii_case(wanted))
        .ok_or_else(|| anyhow::anyhow!("the encoder \"{wanted}\" isn't on this computer for {}: choose Automatic", codec_name(codec)))
}

/// Whether a backend setting means "pick for me".
pub fn is_auto(wanted: &str) -> bool {
    wanted.is_empty() || wanted.eq_ignore_ascii_case("auto")
}

pub fn create_video(s: &VideoSettings, sink: VideoSink) -> Result<Box<dyn VideoEncoder>> {
    create_video_noting(s, sink).map(|(e, _)| e)
}

/// An encoder that started, the backend it runs on, and a note when
/// "auto" had to hand over to another one.
pub type Started = (Box<dyn VideoEncoder>, &'static str, Option<String>);

/// Like [`create_video`], but with "auto" a backend that won't start (a
/// graphics card out of encoder sessions, a driver that refuses another
/// 4K encode) hands over to the next one in the list instead of failing
/// the file. The note says what happened, for the status log.
pub fn create_video_noting(s: &VideoSettings, sink: VideoSink) -> Result<(Box<dyn VideoEncoder>, Option<String>)> {
    start_video(s, sink).map(|(e, _, note)| (e, note))
}

/// [`create_video_noting`], also saying which backend it ended up on.
pub fn start_video(s: &VideoSettings, sink: VideoSink) -> Result<Started> {
    if !is_auto(&s.backend) {
        let b = resolve_backend(s.codec, &s.backend)?;
        return Ok((create_backend(s, b, sink)?, b, None));
    }
    start_video_on(s, &auto_backends(s), sink)
}

/// What "auto" chooses from, best first.
pub fn auto_backends(s: &VideoSettings) -> Vec<&'static str> {
    #[cfg(test)]
    if let Some(kinds) = bad_encoder::kinds(s.bitrate_kbps) {
        return kinds;
    }
    video_backends(s.codec)
}

/// [`start_video`] on the first of `list` that will.
pub fn start_video_on(s: &VideoSettings, list: &[&'static str], sink: VideoSink) -> Result<Started> {
    let Some(first) = list.first().copied() else {
        anyhow::bail!("this version of Cutaway can't record or stream {}", codec_name(s.codec));
    };
    let first_err = match create_backend(s, first, sink.clone()) {
        Ok(e) => return Ok((e, first, None)),
        Err(e) => e,
    };
    for b in list.iter().skip(1).copied() {
        if let Ok(e) = create_backend(s, b, sink.clone()) {
            let mut note = format!("{} couldn't start ({first_err:#}), so {} is used instead", describe_backend(first), describe_backend(b));
            if !is_hardware(b) {
                note.push_str(". That one uses the processor, not the graphics card, so it may not keep up with several files or 4K");
            }
            return Ok((e, b, Some(note)));
        }
    }
    Err(first_err)
}

fn create_backend(s: &VideoSettings, backend: &'static str, sink: VideoSink) -> Result<Box<dyn VideoEncoder>> {
    #[cfg(test)]
    let (known_as, (backend, sink)) = (backend, bad_encoder::starting(s, backend, sink)?);
    let enc = create_real(s, backend, sink)?;
    #[cfg(test)]
    let enc = bad_encoder::wrap(s.bitrate_kbps, known_as, enc);
    Ok(enc)
}

fn create_real(s: &VideoSettings, backend: &'static str, sink: VideoSink) -> Result<Box<dyn VideoEncoder>> {
    match backend {
        #[cfg(target_os = "macos")]
        "videotoolbox" => Ok(Box::new(crate::platform::macos::vt::VtEncoder::new(s, sink)?)),
        #[cfg(windows)]
        b @ ("nvenc" | "amf" | "qsv" | "mf-hw" | "mf-sw") => Ok(Box::new(crate::platform::win::mf::MfVideoEncoder::new(s, b, sink)?)),
        #[cfg(not(any(target_os = "macos", windows)))]
        "openh264" => Ok(Box::new(software::OpenH264::new(s, sink)?)),
        other => anyhow::bail!("encoder {other} isn't built in"),
    }
}

pub fn create_aac(rate: u32, channels: u16, bitrate_kbps: u32) -> Result<Box<dyn AudioEncoder>> {
    #[cfg(test)]
    bad_encoder::may_start(bitrate_kbps)?;
    let enc = create_real_aac(rate, channels, bitrate_kbps)?;
    #[cfg(test)]
    let enc = bad_encoder::wrap_sound(bitrate_kbps, enc);
    Ok(enc)
}

fn create_real_aac(rate: u32, channels: u16, bitrate_kbps: u32) -> Result<Box<dyn AudioEncoder>> {
    #[cfg(target_os = "macos")]
    {
        Ok(Box::new(crate::platform::macos::aac::AtAacEncoder::new(rate, channels, bitrate_kbps)?))
    }
    #[cfg(windows)]
    {
        Ok(Box::new(crate::platform::win::mf::MfAacEncoder::new(rate, channels, bitrate_kbps)?))
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Ok(Box::new(software::FdkAac::new(rate, channels, bitrate_kbps)?))
    }
}

/// For tests: encoders that fail, as a graphics card's does when its driver
/// is reset. Known by their bitrate (each test uses its own odd one); every
/// other encoder is as it is.
#[cfg(test)]
pub mod bad_encoder {
    use super::*;
    use crate::util::LockExt;
    use crossbeam_channel::{unbounded, Sender};
    use std::collections::{HashMap, VecDeque};
    use std::sync::Mutex;

    /// What goes wrong with encoders of one bitrate.
    #[derive(Clone, Default)]
    pub struct Bad {
        /// Each one fails after this many pictures (or pushes of sound), the
        /// first in the list first; those after them work.
        pub fails_after: Vec<u32>,
        /// Every one does, once the list is used up.
        pub always: Option<u32>,
        /// It crashes instead of saying so.
        pub panics: bool,
        /// So many starts are refused before the first, and after it.
        pub refuses_first: u32,
        pub refuses: u32,
        /// It works on this many pictures at once: they come out that much
        /// later, and are lost if it fails. (Windows' own encoder does this.)
        pub takes_with_it: usize,
        /// Its pictures come out on a thread of its own, as a graphics
        /// card's do.
        pub on_a_thread: bool,
        /// What "auto" finds, best first (all of them really this
        /// computer's own). Only the first is bad.
        pub kinds: Vec<&'static str>,
        /// The ones that started, in order.
        pub ran: Vec<&'static str>,
        /// Called as one is let go of.
        pub dropped: Option<Arc<dyn Fn() + Send + Sync>>,
        /// How it stops answering, without an error: the first one started
        /// as the first says, and so on.
        pub goes_silent: Vec<Silent>,
        /// How many have started.
        pub started: u32,
        /// The one running fails at its next picture.
        pub now: bool,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum Silent {
        No,
        /// After this many pictures it takes more, and gives nothing back.
        Swallows(u32),
        /// It never comes back from the picture after so many.
        Hangs(u32),
        /// It never starts.
        AtTheStart,
        /// It never finishes.
        AtTheEnd,
    }

    fn never() -> ! {
        loop {
            std::thread::park();
        }
    }

    impl Bad {
        fn is(&self, backend: &str) -> bool {
            self.kinds.first().is_none_or(|k| *k == backend)
        }
    }

    static BAD: Mutex<Option<HashMap<u32, Bad>>> = Mutex::new(None);

    pub fn set(kbps: u32, bad: Bad) {
        BAD.lock_ok().get_or_insert_default().insert(kbps, bad);
    }

    /// (For one whose moment depends on something else.)
    pub fn fail_now(kbps: u32) {
        with(kbps, |b| b.now = true);
    }

    pub fn started(kbps: u32) -> u32 {
        with(kbps, |b| b.started).unwrap_or(0)
    }

    pub fn ran(kbps: u32) -> Vec<&'static str> {
        with(kbps, |b| b.ran.clone()).unwrap_or_default()
    }

    fn with<T>(kbps: u32, f: impl FnOnce(&mut Bad) -> T) -> Option<T> {
        BAD.lock_ok().as_mut()?.get_mut(&kbps).map(f)
    }

    pub(super) fn kinds(kbps: u32) -> Option<Vec<&'static str>> {
        with(kbps, |b| b.kinds.clone()).filter(|k| !k.is_empty())
    }

    pub(super) fn may_start(kbps: u32) -> Result<()> {
        let refused = with(kbps, |b| {
            let left = if b.started > 0 { &mut b.refuses } else { &mut b.refuses_first };
            let no = *left > 0;
            *left -= no as u32;
            b.started += !no as u32;
            no
        });
        anyhow::ensure!(refused != Some(true), "no encoder is free");
        Ok(())
    }

    /// Where an encoder's packets go on their way out: the last few are kept
    /// back, and the rest go through its thread, if it has one.
    #[derive(Clone)]
    struct Way {
        late: Arc<Mutex<VecDeque<VideoPacket>>>,
        out: VideoSink,
        thread: Option<Sender<Out>>,
    }

    enum Out {
        Packet(VideoPacket),
        /// Everything before this is out.
        All(Sender<()>),
    }

    impl Way {
        fn wait(&self) {
            if let Some(t) = &self.thread {
                let (tx, rx) = unbounded();
                let _ = t.send(Out::All(tx));
                let _ = rx.recv();
            }
        }
    }

    static WAYS: Mutex<Option<HashMap<u32, Way>>> = Mutex::new(None);

    /// Which backend really to use, and where its packets go.
    pub(super) fn starting(s: &VideoSettings, backend: &'static str, sink: VideoSink) -> Result<(&'static str, VideoSink)> {
        let kbps = s.bitrate_kbps;
        let real = if kinds(kbps).is_some() { video_backends(s.codec)[0] } else { backend };
        if with(kbps, |b| b.is(backend)) != Some(true) {
            with(kbps, |b| b.ran.push(backend));
            return Ok((real, sink));
        }
        may_start(kbps)?;
        let (hold, on_a_thread) = with(kbps, |b| {
            b.ran.push(backend);
            (b.takes_with_it, b.on_a_thread)
        })
        .unwrap();
        let mut way = Way { late: Default::default(), out: sink.clone(), thread: None };
        if on_a_thread {
            let (tx, rx) = unbounded();
            std::thread::spawn(move || {
                for o in rx {
                    match o {
                        Out::Packet(p) => sink(p),
                        Out::All(done) => drop(done.send(())),
                    }
                }
            });
            let t = tx.clone();
            way.out = Arc::new(move |p| drop(t.send(Out::Packet(p))));
            way.thread = Some(tx);
        }
        WAYS.lock_ok().get_or_insert_default().insert(kbps, way.clone());
        let sink = Arc::new(move |p| {
            let mut l = way.late.lock_ok();
            l.push_back(p);
            if l.len() > hold {
                (way.out)(l.pop_front().unwrap());
            }
        });
        Ok((real, sink))
    }

    fn next_limit(kbps: u32) -> Option<(u32, bool)> {
        with(kbps, |b| (if b.fails_after.is_empty() { b.always } else { Some(b.fails_after.remove(0)) }).map(|n| (n, b.panics))).flatten()
    }

    fn count(left: &mut Option<(u32, bool)>) -> Result<()> {
        if let Some((n, panics)) = left {
            if *n == 0 {
                assert!(!*panics, "the driver was reset");
                anyhow::bail!("the driver was reset");
            }
            *n -= 1;
        }
        Ok(())
    }

    struct Video(Box<dyn VideoEncoder>, Option<(u32, bool)>, u32, Silent);

    pub(super) fn wrap(kbps: u32, backend: &str, enc: Box<dyn VideoEncoder>) -> Box<dyn VideoEncoder> {
        if with(kbps, |b| b.is(backend)) != Some(true) {
            return enc;
        }
        let silent = with(kbps, |b| if b.goes_silent.is_empty() { Silent::No } else { b.goes_silent.remove(0) }).unwrap();
        if silent == Silent::AtTheStart {
            never();
        }
        Box::new(Video(enc, next_limit(kbps), kbps, silent))
    }

    impl Video {
        fn way(&self) -> Option<Way> {
            WAYS.lock_ok().as_ref().and_then(|w| w.get(&self.2).cloned())
        }
    }

    impl VideoEncoder for Video {
        fn encode(&mut self, frame: &VideoFrame, pts: Ns, force_keyframe: bool) -> Result<()> {
            anyhow::ensure!(with(self.2, |b| std::mem::take(&mut b.now)) != Some(true), "the driver was reset");
            count(&mut self.1)?;
            match &mut self.3 {
                Silent::Swallows(0) => return Ok(()),
                Silent::Hangs(0) => never(),
                Silent::Swallows(n) | Silent::Hangs(n) => *n -= 1,
                _ => {}
            }
            self.0.encode(frame, pts, force_keyframe)
        }
        fn finish(&mut self) -> Result<()> {
            if self.3 == Silent::AtTheEnd {
                never();
            }
            self.0.finish()?;
            if let Some(w) = self.way() {
                w.late.lock_ok().drain(..).for_each(|p| (w.out)(p));
                w.wait();
            }
            Ok(())
        }
    }

    impl Drop for Video {
        fn drop(&mut self) {
            if let Some(f) = with(self.2, |b| b.dropped.clone()).flatten() {
                f();
            }
            if let Some(w) = self.way() {
                w.wait();
            }
        }
    }

    struct Sound(Box<dyn AudioEncoder>, Option<(u32, bool)>);

    pub(super) fn wrap_sound(kbps: u32, enc: Box<dyn AudioEncoder>) -> Box<dyn AudioEncoder> {
        if with(kbps, |_| ()).is_none() {
            return enc;
        }
        Box::new(Sound(enc, next_limit(kbps)))
    }

    impl AudioEncoder for Sound {
        fn config(&self) -> AudioConfig {
            self.0.config()
        }
        fn push(&mut self, samples: &[f32]) -> Result<Vec<Vec<u8>>> {
            count(&mut self.1)?;
            self.0.push(samples)
        }
        fn finish(&mut self) -> Result<Vec<Vec<u8>>> {
            self.0.finish()
        }
    }
}

/// Sensible recording bitrate (high quality, editing friendly).
pub fn auto_bitrate_kbps(codec: VideoCodec, width: u32, height: u32, fps: u32) -> u32 {
    // ~0.2 bits per pixel per frame for H.264: 1080p30 ≈ 12 Mbps,
    // 1080p60 ≈ 25 Mbps, 4K30 ≈ 50 Mbps, 4K60 ≈ 100 Mbps.
    let bpp = match codec {
        VideoCodec::H264 => 0.2,
        VideoCodec::Hevc => 0.12,
        VideoCodec::ProRes(p) => {
            // Fixed quality: scale Apple's 1080p29.97 figure.
            let k = width as f64 * height as f64 * fps as f64 / (1920.0 * 1080.0 * 29.97);
            return (p.mbps_1080p30() * 1000.0 * k) as u32;
        }
    };
    ((width as f64 * height as f64 * fps as f64 * bpp / 1000.0) as u32).clamp(2_000, 150_000)
}

/// The bitrate a recording will actually use (ProRes ignores the setting).
pub fn record_bitrate_kbps(codec: VideoCodec, setting: u32, width: u32, height: u32, fps: u32) -> u32 {
    if setting > 0 && !codec.is_prores() {
        setting
    } else {
        auto_bitrate_kbps(codec, width, height, fps)
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod software {
    use super::*;
    use crate::media::{h264, VideoConfig};
    use anyhow::{anyhow, Context};
    use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, RateControlMode, UsageType};
    use openh264::formats::YUVSlices;
    use openh264::{OpenH264API, Timestamp};

    pub struct OpenH264 {
        enc: Encoder,
        sink: VideoSink,
        config: Option<Arc<VideoConfig>>,
        width: u32,
        height: u32,
    }

    impl OpenH264 {
        pub fn new(s: &VideoSettings, sink: VideoSink) -> Result<Self> {
            let cfg = EncoderConfig::new()
                .bitrate(BitRate::from_bps(s.bitrate_kbps.saturating_mul(1000)))
                .max_frame_rate(FrameRate::from_hz(s.fps as f32))
                .rate_control_mode(RateControlMode::Bitrate)
                .skip_frames(false)
                .usage_type(UsageType::CameraVideoRealTime)
                .intra_frame_period(IntraFramePeriod::from_num_frames(s.fps * 2));
            let enc = Encoder::with_api_config(OpenH264API::from_source(), cfg).context("starting OpenH264")?;
            Ok(OpenH264 { enc, sink, config: None, width: s.width, height: s.height })
        }
    }

    impl VideoEncoder for OpenH264 {
        fn encode(&mut self, frame: &VideoFrame, pts: Ns, force_keyframe: bool) -> Result<()> {
            if frame.width != self.width || frame.height != self.height {
                return Err(anyhow!("frame is {}x{}, encoder expects {}x{}", frame.width, frame.height, self.width, self.height));
            }
            let (y, u, v) = frame.to_i420();
            let (w, h) = (self.width as usize, self.height as usize);
            let src = YUVSlices::new((&y, &u, &v), (w, h), (w, w / 2, w / 2));
            if force_keyframe {
                self.enc.force_intra_frame();
            }
            let bs = self.enc.encode_at(&src, Timestamp::from_millis((pts.max(0) / 1_000_000) as u64))?;
            let kind = bs.frame_type();
            if matches!(kind, FrameType::Skip | FrameType::Invalid) {
                return Ok(());
            }
            let annexb = bs.to_vec();
            if let Some(p) = h264::packet_from_annexb(VideoCodec::H264, (self.width, self.height), &annexb, None, pts, &mut self.config) {
                (self.sink)(p);
            }
            Ok(())
        }

        fn finish(&mut self) -> Result<()> {
            Ok(())
        }

        fn set_bitrate(&mut self, kbps: u32) -> bool {
            // ENCODER_OPTION_BITRATE with an SBitrateInfo for every layer.
            #[repr(C)]
            struct BitrateInfo {
                layer: std::os::raw::c_int,
                bitrate: std::os::raw::c_int,
            }
            const ENCODER_OPTION_BITRATE: std::os::raw::c_int = 5;
            const SPATIAL_LAYER_ALL: std::os::raw::c_int = 4;
            let mut info = BitrateInfo { layer: SPATIAL_LAYER_ALL, bitrate: (kbps.saturating_mul(1000)).min(i32::MAX as u32) as i32 };
            // SAFETY: the option and its struct are as OpenH264's headers define them.
            unsafe { self.enc.raw_api().set_option(ENCODER_OPTION_BITRATE, &mut info as *mut BitrateInfo as *mut std::ffi::c_void) == 0 }
        }
    }

    pub struct FdkAac {
        enc: fdk_aac::enc::Encoder,
        config: AudioConfig,
        pending: Vec<i16>,
        channels: usize,
        input_frames: u64,
        output_frames: u64,
        out: Vec<u8>,
    }

    impl FdkAac {
        pub fn new(rate: u32, channels: u16, bitrate_kbps: u32) -> Result<Self> {
            use fdk_aac::enc::{AudioObjectType, BitRate, ChannelMode, EncoderParams, Transport};
            let enc = fdk_aac::enc::Encoder::new(EncoderParams {
                bit_rate: BitRate::Cbr(bitrate_kbps * 1000),
                sample_rate: rate,
                transport: Transport::Raw,
                channels: if channels == 1 { ChannelMode::Mono } else { ChannelMode::Stereo },
                audio_object_type: AudioObjectType::Mpeg4LowComplexity,
            })
            .map_err(|e| anyhow!("AAC encoder: {e:?}"))?;
            let info = enc.info().map_err(|e| anyhow!("AAC encoder: {e:?}"))?;
            let asc = info.confBuf[..info.confSize as usize].to_vec();
            let config = AudioConfig {
                rate,
                channels,
                asc: if asc.is_empty() { h264::aac_asc(rate, channels) } else { asc },
                priming: info.nDelay,
            };
            Ok(FdkAac { enc, config, pending: Vec::new(), channels: channels as usize, input_frames: 0, output_frames: 0, out: vec![0; 8192] })
        }

        fn run(&mut self, flush_to: Option<u64>) -> Result<Vec<Vec<u8>>> {
            let chunk = 1024 * self.channels;
            let mut frames = Vec::new();
            while self.pending.len() >= chunk {
                let block: Vec<i16> = self.pending.drain(..chunk).collect();
                let mut used = 0;
                while used < block.len() {
                    let info = self.enc.encode(&block[used..], &mut self.out).map_err(|e| anyhow!("AAC encode: {e:?}"))?;
                    used += info.input_consumed.max(1);
                    if info.output_size > 0 {
                        if flush_to.is_none_or(|limit| self.output_frames * 1024 < limit) {
                            frames.push(self.out[..info.output_size].to_vec());
                        }
                        self.output_frames += 1;
                    }
                }
            }
            Ok(frames)
        }
    }

    impl AudioEncoder for FdkAac {
        fn config(&self) -> AudioConfig {
            self.config.clone()
        }

        fn push(&mut self, samples: &[f32]) -> Result<Vec<Vec<u8>>> {
            self.input_frames += (samples.len() / self.channels) as u64;
            self.pending.extend(samples.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0) as i16));
            self.run(None)
        }

        fn finish(&mut self) -> Result<Vec<Vec<u8>>> {
            // Push silence through the encoder delay, keeping only frames
            // that cover real input.
            let limit = self.input_frames + self.config.priming as u64;
            let mut out = Vec::new();
            let mut guard = 0;
            while self.output_frames * 1024 < limit && guard < 16 {
                self.pending.extend(std::iter::repeat_n(0i16, 1024 * self.channels));
                out.extend(self.run(Some(limit))?);
                guard += 1;
            }
            Ok(out)
        }
    }
}

#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::*;
    use crate::util::LockExt;
    use crate::media::mp4::{Brand, Mp4Writer};
    use crate::media::testsrc::{TestPattern, TestTone};
    use std::sync::Mutex;

    /// The stream's encoder can ease off mid-stream (adaptive bitrate).
    #[test]
    fn bitrate_changes_while_encoding() {
        let sizes = Arc::new(Mutex::new(Vec::<usize>::new()));
        let s2 = sizes.clone();
        let s = VideoSettings { codec: VideoCodec::H264, width: 320, height: 180, fps: 30, bitrate_kbps: 3000, purpose: Purpose::Stream, backend: "auto".into() };
        let mut enc = create_video(&s, Arc::new(move |p| s2.lock_ok().push(p.data.len()))).unwrap();
        // A noisy picture, so the bitrate is what limits it.
        let mut seed = 1u32;
        let mut noise = |n: usize| -> Vec<u8> {
            (0..n)
                .map(|i| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    // Detail everywhere: a gradient with grain.
                    ((i % 256) as u8 / 2).wrapping_add((seed >> 27) as u8)
                })
                .collect()
        };
        let mut run = |enc: &mut Box<dyn VideoEncoder>, from: i64| {
            for i in from..from + 60 {
                let pts = i * 1_000_000_000 / 30;
                let f = VideoFrame::new_nv12(320, 180, pts, noise(320 * 180), noise(320 * 90), i as u64);
                enc.encode(&f, pts, false).unwrap_or_else(|e| panic!("frame {i}: {e:#}"));
            }
        };
        run(&mut enc, 0);
        let before: usize = sizes.lock_ok().drain(..).skip(30).sum();
        assert!(enc.set_bitrate(500), "this encoder takes a new bitrate");
        run(&mut enc, 60);
        let after: usize = sizes.lock_ok().drain(..).skip(30).sum();
        assert!(after * 3 < before, "much less after lowering it: {before} → {after} bytes");
    }

    #[test]
    fn encode_real_file() {
        let packets = Arc::new(Mutex::new(Vec::new()));
        let p2 = packets.clone();
        let s = VideoSettings { codec: VideoCodec::H264, width: 320, height: 180, fps: 30, bitrate_kbps: 800, purpose: Purpose::Record, backend: "auto".into() };
        let mut enc = create_video(&s, Arc::new(move |p| p2.lock_ok().push(p))).unwrap();
        let mut tp = TestPattern::new("ball", 320, 180);
        for i in 0..60i64 {
            let pts = i * 1_000_000_000 / 30;
            let img = tp.render(pts, 30);
            let f = VideoFrame::new_nv12(320, 180, pts, img.y, img.uv, i as u64);
            enc.encode(&f, pts, false).unwrap();
        }
        enc.finish().unwrap();
        let mut aac = create_aac(48000, 2, 128).unwrap();
        let tone = TestTone::new(48000, 2, 440.0);
        let mut afr = Vec::new();
        for i in 0..200 {
            afr.extend(aac.push(&tone.render(i * 10_000_000, 480)).unwrap());
        }
        afr.extend(aac.finish().unwrap());
        assert_eq!(afr.len(), (96_000 + aac.config().priming as usize).div_ceil(1024));

        let path = std::env::temp_dir().join(format!("cutaway-enc-{}.mp4", std::process::id()));
        let mut w = Mp4Writer::create(&path, Brand::Mp4).unwrap();
        let packets = packets.lock_ok();
        assert_eq!(packets.len(), 60);
        assert!(packets[0].keyframe);
        let v = w.add_video(&packets[0].config, 30);
        let a = w.add_audio(&aac.config());
        let mut ai = 0;
        for p in packets.iter() {
            while (ai as i64 * 1024 * 1_000_000_000 / 48000) <= p.pts && ai < afr.len() {
                w.write(a, ai as i64 * 1024 * 1_000_000_000 / 48000, &afr[ai], true).unwrap();
                ai += 1;
            }
            w.write(v, p.dts, &p.data, p.keyframe).unwrap();
        }
        while ai < afr.len() {
            w.write(a, ai as i64 * 1024 * 1_000_000_000 / 48000, &afr[ai], true).unwrap();
            ai += 1;
        }
        w.set_timecode(30, (10 * 3600 + 20 * 60 + 30) * 30 + 15);
        w.set_chapters(vec![(500_000_000, "Marker 1".into()), (1_200_000_000, "Marker 2".into())]);
        w.finish().unwrap();
        if let Ok(o) = std::process::Command::new("ffprobe").args(["-v", "error", "-show_chapters", "-show_entries", "stream_tags=timecode", "-of", "compact"]).arg(&path).output() {
            let out = String::from_utf8_lossy(&o.stdout);
            assert!(out.contains("timecode=10:20:30:15"), "{out}");
            assert!(out.contains("start_time=0.000000|end=500|end_time=0.500000|tag:title=Start"), "{out}");
            assert!(out.contains("start_time=0.500000|end=1200|end_time=1.200000|tag:title=Marker 1"), "{out}");
            assert!(out.contains("start=1200|start_time=1.200000") && out.contains("tag:title=Marker 2"), "{out}");
        }
        // ffmpeg must decode it without errors.
        let out = std::process::Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(&path).args(["-f", "null", "-"]).output();
        if let Ok(o) = out {
            assert!(o.stderr.is_empty(), "{}", String::from_utf8_lossy(&o.stderr));
            let probe = std::process::Command::new("ffprobe")
                .args(["-v", "error", "-show_entries", "stream=codec_name,nb_frames,duration,start_time", "-of", "compact"])
                .arg(&path)
                .output()
                .unwrap();
            let s = String::from_utf8_lossy(&probe.stdout);
            assert!(s.contains("codec_name=h264|start_time=0.000000|duration=2.000000|nb_frames=60"), "{s}");
            assert!(s.contains("codec_name=aac|start_time=0.000000"), "{s}");
        }
    }
}
