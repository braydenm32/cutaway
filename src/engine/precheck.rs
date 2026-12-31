//! The pre-show check: everything that can be tested without going live.

use crate::util::LockExt;
use super::{encode, health, recorder, take, Engine};
use crate::config::StreamDestination;
use crossbeam_channel::{unbounded, Receiver};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// Neither good nor bad: not looked at yet, or it may not matter.
    Note,
    Ok,
    Warn,
    Fail,
}

#[derive(Clone, Debug)]
pub struct CheckItem {
    pub level: Level,
    pub what: String,
    pub detail: String,
}

/// The worst of these, or OK.
pub fn worst(items: &[CheckItem]) -> Level {
    items.iter().map(|i| i.level).fold(Level::Ok, Level::max)
}

/// A camera or capture card (not a screen, test picture, network feed,
/// player or close-up).
pub fn is_camera(device: &str) -> bool {
    let d = device.trim().to_lowercase();
    let other = ["test", "media", "ndi:", "frame:", "vptz:", "phone:", "guest:", "guest-screen:"];
    !(crate::platform::capture::is_screen(&d) || other.iter().any(|p| d.starts_with(p)) || super::netsrc::parse_spec(device).is_some())
}

/// The check for the NDI runtime, when the show uses NDI.
pub const NDI: &str = "NDI";
/// The line for trying every encoder at once.
pub const ENCODERS: &str = "Encoders";

fn item(level: Level, what: impl Into<String>, detail: impl Into<String>) -> CheckItem {
    CheckItem { level, what: what.into(), detail: detail.into() }
}

/// Whether an input is quiet until something plays: the sound pads, and
/// another app's sound (music). Its silence is nothing to look into before a
/// show, as a mic's is.
fn waits_to_play(cfg: &crate::config::AudioConfig) -> bool {
    cfg.is_pads() || cfg.device.trim().starts_with("app:")
}

/// The talkback mic's line: it isn't in the show, whatever its ON says.
/// `others`: another mic is on. `silent`: no sound from it now. `saved`:
/// where its voice is still recorded, if anywhere.
fn talkback_item(what: String, others: bool, silent: bool, saved: Option<&str>) -> CheckItem {
    if !others {
        let only = saved.map(|s| format!(", only {s}")).unwrap_or_default();
        item(Level::Warn, what, format!("your talkback mic, so it's left out of the recording and stream, and no other mic is on: nobody's voice will be in the recording or the stream{only} (pick a separate mic in Sound › Other › Headphones & talkback)"))
    } else if silent {
        item(Level::Warn, what, "your talkback mic: silent right now (muted at the source, or nobody talking?)")
    } else {
        item(Level::Ok, what, "your talkback mic: left out of the recording and stream, heard only while you hold TALK")
    }
}

/// Where a talkback mic is still recorded: its own WAV has it, and so does
/// its own track in the Program file, unless that's as heard in the mix.
fn talkback_saved(wav: bool, out: &crate::config::OutputConfig) -> Option<&'static str> {
    if wav {
        Some("in this mic's own WAV file")
    } else {
        (out.input_tracks && !out.input_tracks_post_fader).then_some("on this mic's own track in the Program file")
    }
}

impl Engine {
    /// Checks that run instantly on this computer.
    pub fn local_checks(&self) -> Vec<CheckItem> {
        let mut out = Vec::new();
        let cfg = self.config();
        // Pictures.
        for (i, s) in self.sources.iter().enumerate() {
            let what = format!("Video: {}", s.name);
            // Offline as everywhere else; or nothing has come at all yet.
            if self.source_offline(i) || s.preview.latest().is_none() {
                let d = s.input.net.lock_ok().detail.clone();
                out.push(item(Level::Fail, what, if d.is_empty() { "no picture".to_string() } else { format!("no picture ({d})") }));
                continue;
            }
            // A black picture usually means a lens cap or a sleeping camera.
            let luma = s.preview.latest().map(|(_, f)| {
                let px = f.rgba.chunks_exact(4).step_by(7);
                let (sum, n) = px.fold((0.0f64, 0u32), |(a, n), p| (a + 0.2126 * p[0] as f64 + 0.7152 * p[1] as f64 + 0.0722 * p[2] as f64, n + 1));
                sum / n.max(1) as f64 / 255.0
            });
            match luma {
                Some(l) if l < 0.03 => out.push(item(Level::Warn, what, "the picture is black (lens cap? camera asleep?)")),
                _ => out.push(item(Level::Ok, what, s.description())),
            }
        }
        // When the cameras were last checked against each other.
        let cameras: Vec<&crate::config::SourceConfig> = cfg.sources.iter().filter(|s| is_camera(&s.device)).collect();
        if !cameras.is_empty() {
            let last = cameras.iter().filter_map(|s| s.camera.last_check.as_ref().map(|l| l.when.clone())).max();
            out.push(camera_check_item(last));
        }
        // Sound, at the level its meter shows.
        let levels = self.input_levels();
        let talk_mic = self.mix.talkback_input();
        // (Whether anyone else could be heard.)
        let others = self.audio.iter().enumerate().any(|(i, a)| Some(i) != talk_mic && a.shared.is_on() && !waits_to_play(&a.input.cfg));
        for (i, a) in self.audio.iter().enumerate() {
            let what = format!("Audio: {}", a.name);
            if self.input_offline(i) {
                out.push(item(Level::Fail, what, "no signal from the device"));
                continue;
            }
            let peak = levels.get(i).copied().flatten().unwrap_or(-120.0);
            if talk_mic == Some(i) {
                out.push(talkback_item(what, others, peak < -60.0 && !a.input.from_source(), talkback_saved(a.record, &cfg.output)));
                continue;
            }
            if !a.shared.is_on() {
                out.push(item(Level::Warn, what, "turned off in the mix"));
            } else if peak < -60.0 && waits_to_play(&a.input.cfg) {
                out.push(item(Level::Ok, what, format!("{} · ready, nothing playing now", a.description())));
            } else if peak < -60.0 && !a.input.from_source() {
                out.push(item(Level::Warn, what, "silent right now (muted at the source, or nobody talking?)"));
            } else {
                out.push(item(Level::Ok, what, format!("{} · level {:.0} dB", a.description(), peak.max(-90.0))));
            }
        }
        if self.audio.is_empty() {
            out.push(item(Level::Warn, "Sound", "no microphone or other input, so nobody's voice will be recorded"));
        }
        // Graphics that can't be drawn, web pages that don't load, and
        // captions that aren't listening: a line for each.
        for (i, (g, (_, on, problem))) in cfg.graphics.iter().zip(self.graphics.list()).enumerate() {
            out.extend(graphic_problem(g, problem).map(|p| graphic_item(&g.name, p, on || crate::control::graphic_used(&cfg, i))));
        }
        if let Some(p) = self.captions_problem() {
            out.push(item(Level::Warn, "Live captions", p));
        }
        // NDI, if the show uses it.
        let ndi_sources = cfg.sources.iter().any(|s| s.device.trim().to_lowercase().starts_with("ndi:"));
        if ndi_sources || cfg.ndi_out.program || cfg.ndi_out.sources {
            match super::ndi::api_ready() {
                Ok(()) => out.push(item(Level::Ok, NDI, "installed")),
                Err(_) => out.push(item(Level::Fail, NDI, "isn't installed on this computer, and this show uses it (install it below)")),
            }
        }
        // Recording space.
        match self.disk_status() {
            Some(d) => match take::space_problem(&d) {
                Some(p) => out.push(item(Level::Fail, "Recording drive", p)),
                None => {
                    let level = if d.low() { Level::Warn } else { Level::Ok };
                    out.push(item(level, "Recording drive", d.describe()));
                }
            },
            None => out.push(item(Level::Warn, "Recording drive", format!("can't read the free space of {}", cfg.output.folder.display()))),
        }
        if let Some(problem) = take::backup_folder_problem(&cfg.output) {
            out.push(item(Level::Fail, "Backup drive", format!("{problem}, so recording won't start: choose it again in Record & stream › Quality and files")));
        } else if let Some(b) = cfg.output.backup_folder.as_ref().filter(|p| !p.as_os_str().is_empty()) {
            let probe = b.join(".cutaway-write-test");
            let writable = std::fs::create_dir_all(b).and_then(|_| std::fs::write(&probe, b"ok")).is_ok();
            let _ = std::fs::remove_file(&probe);
            match (writable, health::disk_space(b)) {
                (false, _) => out.push(item(Level::Fail, "Backup drive", format!("can't write to {} (is the drive connected?)", b.display()))),
                (true, Some((free, _))) if free < health::MIN_START_BYTES => out.push(item(Level::Warn, "Backup drive", format!("only {} free", crate::util::human_size(free)))),
                (true, Some((free, _))) => out.push(item(Level::Ok, "Backup drive", format!("{} free", crate::util::human_size(free)))),
                (true, None) => out.push(item(Level::Ok, "Backup drive", "writable")),
            }
        }
        // FAT32 drives: no file over 4 GB, so a take (or its backup) stops short.
        for w in health::fat_warnings(&cfg.output.folder, cfg.output.backup_folder.as_deref(), health::fat_drive) {
            let what = if w.starts_with("The backup drive") { "Backup drive" } else { "Recording drive" };
            out.push(item(Level::Warn, what, w));
        }
        // The encoders are tried in the background (see `encoder_plan`);
        // how much they'll have to do is worked out here.
        if let Some(plan) = self.encoder_plan() {
            let o = &cfg.output;
            let hardware = encode::resolve_backend(o.codec.video_codec(), &o.encoder).is_ok_and(encode::is_hardware);
            if let Some(text) = size_verdict(&plan.jobs, o.proxies, hardware) {
                out.push(item(Level::Warn, "Show size", text));
            }
        }
        if let Some(f) = &self.status.lock_ok().fatal {
            out.push(item(Level::Fail, "Cutaway", format!("save what you can and restart it: {f}")));
        }
        out
    }
}

/// The line for when the cameras were last checked against each other.
fn camera_check_item(last: Option<String>) -> CheckItem {
    match last {
        Some(when) => item(Level::Ok, "Camera check", format!("last checked {when} (Sources › All sources › Check cameras)")),
        None => item(Level::Note, "Camera check", "not checked yet: Sources › All sources › Check cameras matches their colour and brightness"),
    }
}

/// The line for a graphic that isn't working: only worth a warning if the
/// show uses it.
fn graphic_item(name: &str, problem: String, used: bool) -> CheckItem {
    let what = format!("Graphic: {name}");
    if used { item(Level::Warn, what, problem) } else { item(Level::Note, what, format!("nothing in this show puts it on by itself, but a Stream Deck key, a remote or its own button still would: {problem}")) }
}

/// What's wrong with a graphic, if anything: what it says itself, or that
/// its picture's file has gone since it was read.
fn graphic_problem(g: &crate::config::Graphic, problem: Option<String>) -> Option<String> {
    use crate::config::GraphicKind;
    match g.kind {
        GraphicKind::Image if g.image.as_os_str().is_empty() => Some("no picture chosen (Graphics › All graphics)".into()),
        GraphicKind::Image if !g.image.is_file() => Some(format!("can't find its picture file, {} (choose it again in Graphics › All graphics)", g.image.display())),
        GraphicKind::Image => problem.map(|p| format!("can't open its picture: {p}")),
        GraphicKind::Web if g.url.trim().is_empty() => Some("no web address set (Graphics › Tickers & web overlays)".into()),
        GraphicKind::Web => problem.map(|p| format!("the web page isn't showing: {p}")),
        _ => problem,
    }
}

/// Every encoder a show will run at once: a file each for the program
/// (and its clean and vertical versions) and each recorded source, plus
/// the stream. A graphics card can run out of encoder sessions, so they
/// are all opened together, the way recording does.
#[derive(Clone, Debug)]
pub struct EncoderPlan {
    pub jobs: Vec<(String, encode::VideoSettings)>,
    /// What the recording uses, for the "all fine" line.
    pub description: String,
}

impl Engine {
    /// What to open for the encoder check, or None while a take or stream
    /// is already using the encoders (opening more then proves nothing).
    pub fn encoder_plan(&self) -> Option<EncoderPlan> {
        if self.is_recording() || self.is_streaming() {
            return None;
        }
        let cfg = self.config();
        let out = &cfg.output;
        let codec = out.codec.video_codec();
        let fps = self.info.fps;
        let backend = if encode::is_auto(&out.encoder) { "auto" } else { out.encoder.as_str() };
        let file = |w: u32, h: u32, fps: u32, kbps: u32| {
            let mut s = recorder::video_settings(codec, fps, encode::record_bitrate_kbps(codec, kbps, w, h, fps), backend);
            (s.width, s.height) = (w & !1, h & !1);
            s
        };
        let (cw, ch) = self.info.canvas;
        let mut jobs = vec![("Program".to_string(), file(cw, ch, fps, out.program_bitrate_kbps))];
        if out.clean_program {
            jobs.push(("Program (clean)".into(), file(cw, ch, fps, out.program_bitrate_kbps)));
        }
        if cfg.vertical.enabled && cfg.vertical.record {
            let (vw, vh) = cfg.vertical.size();
            jobs.push(("Program (vertical)".into(), file(vw, vh, fps, out.program_bitrate_kbps)));
        }
        for (i, s) in self.sources.iter().enumerate().filter(|(_, s)| s.record) {
            jobs.push((format!("ISO {} ({})", i + 1, s.name), file(s.size.0, s.size.1, s.fps.max(1), out.iso_bitrate_kbps)));
        }
        let st = &cfg.streaming;
        if st.destinations.iter().any(|d| d.enabled) {
            jobs.push((
                "Stream".into(),
                encode::VideoSettings {
                    codec: crate::media::VideoCodec::H264,
                    width: st.width & !1,
                    height: st.height & !1,
                    fps: st.fps.min(fps).max(1),
                    bitrate_kbps: st.video_bitrate_kbps,
                    purpose: encode::Purpose::Stream,
                    backend: if encode::is_auto(&st.encoder) { "auto".into() } else { st.encoder.clone() },
                },
            ));
        }
        Some(EncoderPlan { jobs, description: self.encoder_description() })
    }
}

/// A 1080p30 file's pixels a second: the unit "this show is N times that"
/// counts in.
const HD30: f64 = 1920.0 * 1080.0 * 30.0;
/// How many 1080p30 files' worth a graphics-card encoder is trusted with
/// before the check says it may be too much (a guess on the cautious side:
/// four 4K30 files, or sixteen 1080p30 ones).
const HARDWARE_LIMIT: f64 = 16.0;

/// A line when the show may be too much for this computer: every file
/// (and proxy) it records and the stream, in 1080p30 files' worth.
/// (The software encoder has its own warning in the encoder check.)
fn size_verdict(jobs: &[(String, encode::VideoSettings)], proxies: bool, hardware: bool) -> Option<String> {
    if !hardware {
        return None;
    }
    let px = |s: &encode::VideoSettings| s.width as f64 * s.height as f64 * s.fps.max(1) as f64;
    let files = jobs.iter().filter(|(l, _)| l != "Stream").count();
    let mut load: f64 = jobs.iter().map(|(_, s)| px(s)).sum::<f64>() / HD30;
    if proxies {
        // Each file's proxy, at about a quarter of its pixels.
        load += jobs.iter().filter(|(l, _)| l != "Stream").map(|(_, s)| px(s) / 4.0).sum::<f64>() / HD30;
    }
    if load <= HARDWARE_LIMIT {
        return None;
    }
    let big = jobs.iter().filter(|(l, s)| l != "Stream" && s.width as u64 * s.height as u64 > 2560 * 1440).count();
    let at_4k = if big > 0 { format!(" ({big} of them 4K)") } else { String::new() };
    Some(format!(
        "This show records {files} files{at_4k}{}, about {:.0} times the work of one 1080p file. That may be too much for this computer: if the test recording repeats frames, record fewer sources (untick Record on some), use 1080p sources{}.",
        if jobs.iter().any(|(l, _)| l == "Stream") { " and streams" } else { "" },
        load,
        if proxies { ", or turn off proxy files" } else { "" }
    ))
}

/// Open every encoder in the plan at the same time and say whether they
/// all started, and on what.
pub fn check_encoders(plan: &EncoderPlan) -> CheckItem {
    const WHAT: &str = ENCODERS;
    let mut open = Vec::new();
    let mut failed = Vec::new();
    let mut notes = Vec::new();
    let mut software = false;
    for (label, s) in &plan.jobs {
        match encode::start_video(s, std::sync::Arc::new(|_| {})) {
            Ok((e, backend, note)) => {
                software |= !encode::is_hardware(backend);
                if let Some(n) = note {
                    notes.push(format!("{label}: {n}"));
                }
                open.push(e);
            }
            Err(e) => failed.push((label.clone(), format!("{e:#}"))),
        }
    }
    for mut e in open {
        let _ = e.finish();
    }
    let n = plan.jobs.len();
    let big = plan.jobs.iter().any(|(_, s)| s.width as u64 * s.height as u64 > 1920 * 1080);
    verdict(n, &failed, &notes, software, big, &plan.description).map_or_else(|| item(Level::Ok, WHAT, ok_line(n, &plan.description)), |(l, d)| item(l, WHAT, d))
}

fn ok_line(n: usize, description: &str) -> String {
    if n == 1 {
        description.to_string()
    } else {
        format!("{description} · all {n} start together")
    }
}

/// What's wrong with the encoders, if anything: (level, sentence).
fn verdict(n: usize, failed: &[(String, String)], notes: &[String], software: bool, big: bool, description: &str) -> Option<(Level, String)> {
    if let Some((first, why)) = failed.first() {
        let names: Vec<&str> = failed.iter().map(|(l, _)| l.as_str()).collect();
        let text = if n == 1 {
            format!("The encoder won't start: {why}. Pick another encoder in Record & stream › Quality and files.")
        } else {
            format!(
                "{} of {n} videos couldn't start at the same time ({}; {first}: {why}). Those would be empty. Record fewer sources (untick Record on some), use a smaller size, or pick another encoder in Record & stream › Quality and files.",
                failed.len(),
                names.join(", ")
            )
        };
        return Some((Level::Fail, text));
    }
    if software && (n > 1 || big) {
        let mut text = "The processor is making the video files, not the graphics card (updating the graphics driver may help). It can't keep up with more than one 1080p file, so expect skipped frames.".to_string();
        if !notes.is_empty() {
            text.push_str(&format!(" {}.", notes.join("; ")));
        }
        return Some((Level::Warn, text));
    }
    if !notes.is_empty() {
        return Some((Level::Warn, format!("{} · {}.", ok_line(n, description), notes.join("; "))));
    }
    None
}

/// The background half of the check: the encoders (when there's a plan)
/// and each stream destination, contacted without going live. Results
/// arrive on the channel as they come in.
pub fn check_in_background(plan: Option<EncoderPlan>, dests: Vec<StreamDestination>) -> Receiver<CheckItem> {
    let (tx, rx) = unbounded();
    if let Some(plan) = plan {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(check_encoders(&plan));
        });
    }
    add_destinations(&tx, dests);
    rx
}

/// Contact each enabled stream destination without going live.
fn add_destinations(tx: &crossbeam_channel::Sender<CheckItem>, dests: Vec<StreamDestination>) {
    for d in dests.into_iter().filter(|d| d.enabled) {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let what = format!("Stream: {}", d.name);
            if let Some(p) = d.problem() {
                let _ = tx.send(item(Level::Fail, what, p));
                return;
            }
            let r = if d.service.is_srt() {
                crate::net::srt::SrtSender::connect(&d.url(), Duration::from_secs(4)).map(|s| s.close())
            } else {
                crate::net::rtmp::RtmpPublisher::probe(&d.url(), Duration::from_secs(5))
            };
            let _ = tx.send(match r {
                Ok(()) => item(Level::Ok, what, "the server answers"),
                Err(e) => {
                    let raw = format!("{e:#}");
                    let (plain, _) = crate::engine::streamer::explain_failure(&raw, d.service);
                    item(Level::Fail, what, if plain == raw { raw } else { format!("{plain} ({raw})") })
                }
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One encoder failing among several is a red line naming the files;
    /// the software encoder on a busy show is amber (review G3, G10).
    /// A big show gets a "may be too much" line; a usual one doesn't
    /// (review G9).
    /// The talkback mic isn't reported as on: it's said to be the talkback
    /// mic, with a warning when it's silent, or the only mic there is. Then
    /// it says where the voice is still kept, if it is.
    #[test]
    fn the_talkback_mic_is_called_that() {
        let ok = talkback_item("Audio: Desk".into(), true, false, None);
        assert_eq!(ok.level, Level::Ok);
        assert!(ok.detail.starts_with("your talkback mic: left out of the recording and stream"));
        let silent = talkback_item("Audio: Desk".into(), true, true, None);
        assert!(silent.level == Level::Warn && silent.detail.contains("silent right now"));
        let mut out = crate::config::OutputConfig::default();
        let only = |wav, out: &crate::config::OutputConfig| {
            let i = talkback_item("Audio: Desk".into(), false, true, talkback_saved(wav, out));
            assert_eq!(i.level, Level::Warn);
            assert!(i.detail.contains("no other mic is on"));
            i.detail
        };
        assert!(only(true, &out).contains("nobody's voice will be in the recording or the stream, only in this mic's own WAV file (pick"));
        assert!(only(false, &out).contains("nobody's voice will be in the recording or the stream (pick"));
        out.input_tracks = true;
        assert!(only(false, &out).contains("only on this mic's own track in the Program file"));
        out.input_tracks_post_fader = true;
        assert!(only(false, &out).contains("or the stream (pick"), "as heard in the mix: that track is silent");
    }

    /// Sound pads (and music from another app) are silent until they're
    /// played: no warning. A mic that's silent still gets one.
    #[test]
    fn only_a_mic_is_asked_why_its_silent() {
        let input = |device: &str| crate::config::AudioConfig { device: device.into(), ..Default::default() };
        assert!(waits_to_play(&input("pads")) && waits_to_play(&input("app:Spotify")));
        for mic in ["default", "", "Scarlett 18i20 USB Audio Interface", "test", "source:Guest"] {
            assert!(!waits_to_play(&input(mic)), "{mic}");
        }
    }

    #[test]
    fn show_size_line() {
        let file = |w: u32, h: u32| encode::VideoSettings { codec: crate::media::VideoCodec::H264, width: w, height: h, fps: 30, bitrate_kbps: 0, purpose: encode::Purpose::Record, backend: "auto".into() };
        let usual: Vec<_> = (0..5).map(|i| (format!("ISO {i}"), file(1920, 1080))).collect();
        assert_eq!(size_verdict(&usual, true, true), None);
        let heavy: Vec<_> = (0..5).map(|i| (format!("ISO {i}"), file(3840, 2160))).collect();
        let text = size_verdict(&heavy, false, true).unwrap();
        assert!(text.contains("5 files (5 of them 4K)") && text.contains("20 times"), "{text}");
        assert_eq!(size_verdict(&heavy, false, false), None, "the software encoder has its own warning");
    }

    #[test]
    fn encoder_verdicts() {
        assert_eq!(verdict(4, &[], &[], false, true, "H.264"), None);
        let failed = vec![("ISO 3 (Cam 3)".to_string(), "no more sessions".to_string())];
        let (level, text) = verdict(4, &failed, &[], false, false, "H.264").unwrap();
        assert_eq!(level, Level::Fail);
        assert!(text.contains("1 of 4") && text.contains("ISO 3 (Cam 3)"), "{text}");
        assert_eq!(verdict(1, &[], &[], true, false, "H.264"), None);
        assert_eq!(verdict(2, &[], &[], true, false, "H.264").unwrap().0, Level::Warn);
        assert_eq!(verdict(1, &[], &[], true, true, "H.264").unwrap().0, Level::Warn);
        let notes = vec!["ISO 2: NVIDIA couldn't start".to_string()];
        assert_eq!(verdict(3, &[], &notes, false, false, "H.264").unwrap().0, Level::Warn);
    }

    /// A logo whose file is gone, a web page that didn't load: a line each,
    /// and none for the ones that are fine (audit B22).
    #[test]
    fn broken_graphics_are_in_the_check() {
        use crate::config::{ClockKind, Graphic};
        let logo = |p: &str| Graphic { image: p.into(), ..Default::default() };
        assert!(graphic_problem(&logo(""), Some("choose an image file".into())).unwrap().contains("no picture chosen"));
        let gone = std::env::temp_dir().join(format!("cutaway-gone-{}.png", std::process::id()));
        image::RgbaImage::new(4, 4).save(&gone).unwrap();
        assert_eq!(graphic_problem(&logo(gone.to_str().unwrap()), None), None);
        std::fs::remove_file(&gone).unwrap();
        // (Still shown from memory, but not after Cutaway is started again.)
        assert!(graphic_problem(&logo(gone.to_str().unwrap()), None).unwrap().contains("can't find its picture file"));
        assert!(graphic_problem(&Graphic::web("Alerts", "https://example.com"), Some("it couldn't be opened".into())).unwrap().contains("isn't showing: it couldn't"));
        assert!(graphic_problem(&Graphic::web("Alerts", " "), None).is_some());
        assert_eq!(graphic_problem(&Graphic::web("Alerts", "https://example.com"), None), None);
        assert_eq!(graphic_problem(&Graphic::title("T", "Maya", ""), None), None);
        assert_eq!(graphic_problem(&Graphic::clock("C", ClockKind::Time, ""), None), None);
    }

    /// What hasn't been checked isn't given a tick, and doesn't stop Record.
    #[test]
    fn a_camera_check_never_done_isnt_an_ok() {
        assert_eq!(camera_check_item(None).level, Level::Note);
        assert_eq!(camera_check_item(Some("today".into())).level, Level::Ok);
        assert_eq!((worst(&[camera_check_item(None)]), worst(&[])), (Level::Ok, Level::Ok));
    }

    /// Only a graphic the show uses is worth a warning; one that only a button
    /// or a remote could put on is said to be, and doesn't stop Record.
    #[test]
    fn a_broken_graphic_nobody_uses_isnt_a_warning() {
        use crate::config::{Config, CustomKey, Graphic, Macro, MidiMapping, Rotation, Segment};
        let logo = |name: &str| Graphic { name: name.into(), image: "/gone.png".into(), ..Default::default() };
        let used = |change: &dyn Fn(&mut Config)| {
            let mut cfg = Config { graphics: vec![logo("Old logo"), logo("Sponsor")], ..Default::default() };
            change(&mut cfg);
            [0, 1].map(|i| crate::control::graphic_used(&cfg, i))
        };
        assert_eq!(used(&|_| {}), [false, false]);
        assert_eq!(used(&|c| c.graphics[1].visible = true), [false, true]);
        assert_eq!(used(&|c| c.graphics[1] = Graphic::names("Names")), [false, true]);
        assert_eq!(used(&|c| c.macros = vec![Macro { commands: vec!["wait:1".into(), "graphic:sponsor".into()], ..Default::default() }]), [false, true]);
        assert_eq!(used(&|c| c.midi.mappings = vec![MidiMapping { message: "note 1".into(), action: "graphic:2:on".into() }]), [false, true]);
        assert_eq!(used(&|c| c.keys.custom = vec![CustomKey { key: "G".into(), command: "graphic:Sponsor:toggle".into() }]), [false, true]);
        assert_eq!(used(&|c| c.rundown.segments = vec![Segment { cues: vec!["graphic:Sponsor:on".into()], ..Default::default() }]), [false, true]);
        assert_eq!(used(&|c| c.scenes = vec![crate::scene::Scene { cues: vec!["graphic:Sponsor:on".into()], ..Default::default() }]), [false, true]);
        assert_eq!(used(&|c| c.rotations = vec![Rotation { graphics: vec!["sponsor".into()], ..Default::default() }]), [false, true]);
        assert_eq!(used(&|c| c.scenes = vec![crate::scene::Scene { cues: vec!["graphic:Sponsor:off".into()], ..Default::default() }]), [false, false], "only ever taken off");
        let line = |used: bool| graphic_item("Sponsor", "can't find its picture file".into(), used);
        assert_eq!((line(true).level, line(false).level), (Level::Warn, Level::Note));
        assert!(line(false).detail.starts_with("nothing in this show puts it on by itself, but a Stream Deck key, a remote or its own button still would") && line(false).detail.ends_with("can't find its picture file"));
    }
}
