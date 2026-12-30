//! Starting and stopping a take: every file, its backup copy, timecode,
//! markers, and the side files (switch log, take notes, chapters, editor
//! timelines) written when it ends.

use crate::util::LockExt;
use super::export::{self, ExportFile, TakeExport};
use super::health::{self, DiskStatus, TakeMonitor};
use super::parts::{SoundFan, TakeFiles};
use super::recorder::{self, FileOpts, Marker, Markers, VideoStats};
use super::journal::MainStopped;
use super::{audio, encode, fmt_duration, next_boundary, podcast, switcher, Engine, LogLevel, ProgramTap, RecState, VIDEO_LATENCY};
use crate::config::TransitionMode;
use crate::media::mirror::Drives;
use crate::media::mp4::Brand;
use crate::media::{clock, Ns, NS_PER_SEC};
use crate::util::{human_size, safe_file_name};
use anyhow::{bail, Context, Result};
use crossbeam_channel::bounded;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Local date/time and seconds since midnight at host time `t`.
fn wall_clock_at(t: Ns) -> (chrono::DateTime<chrono::Local>, f64) {
    use chrono::Timelike;
    let at = chrono::Local::now() + chrono::Duration::nanoseconds(t - clock::now());
    let secs = at.num_seconds_from_midnight() as f64 + at.nanosecond().min(999_999_999) as f64 / 1e9;
    (at, secs)
}

/// Why a take can't start on this drive, if it can't.
/// A WAV's sound that didn't reach its writer in time, in words.
pub(crate) fn lost_sound(name: &str, lost: Ns) -> Option<String> {
    (lost > 0).then(|| {
        let secs = lost as f64 / NS_PER_SEC as f64;
        format!("{name}: {} of sound didn't reach its WAV in time because the drive couldn't keep up, so it's silent there", if secs < 60.0 { format!("{secs:.1} s") } else { format!("{} min {} s", secs as u64 / 60, secs as u64 % 60) })
    })
}

/// `stem.ext`, or `stem_2.ext` and so on when that's taken.
pub(crate) fn free_name(stem: &str, ext: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut name = format!("{stem}.{ext}");
    let mut n = 2;
    while taken(&name) {
        name = format!("{stem}_{n}.{ext}");
        n += 1;
    }
    name
}

/// Why nothing can be recorded to this folder, whatever the drive: none is
/// set, or only part of a path is (it would land wherever Cutaway happened
/// to be started from).
pub fn folder_problem(folder: &std::path::Path) -> Option<&'static str> {
    if folder.to_string_lossy().trim().is_empty() {
        Some("no folder is set for recordings")
    } else if !folder.is_absolute() {
        Some("the folder for recordings isn't a full path")
    } else {
        None
    }
}

/// The same for the backup copy's folder (nothing is wrong with none).
pub fn backup_folder_problem(output: &crate::config::OutputConfig) -> Option<&'static str> {
    let b = output.backup_folder.as_ref().filter(|p| !p.to_string_lossy().trim().is_empty())?;
    (!b.is_absolute()).then_some("the folder for the backup copy isn't a full path")
}

pub fn space_problem(d: &DiskStatus) -> Option<String> {
    let left = d.seconds_left();
    if d.free < health::MIN_START_BYTES || left.is_some_and(|s| s < health::MIN_START_SECONDS) {
        Some(format!(
            "not enough space on the drive for {} ({}). Free up space or choose another folder in Record & stream › Quality and files",
            d.path.display(),
            d.describe(),
        ))
    } else {
        None
    }
}

impl Engine {
    pub fn is_recording(&self) -> bool {
        self.take.lock_ok().is_some()
    }

    /// Space on the recording drive at the current settings.
    pub fn disk_status(&self) -> Option<DiskStatus> {
        let cfg = self.config();
        let channels: Vec<(u32, bool)> = self.audio.iter().map(|a| (a.input.channels(), a.record)).collect();
        let estimate = health::estimate_rate(&cfg, &channels);
        // While recording, the settled measured rate (the header's figure), else the estimate.
        let live = self.status.lock_ok().disk.clone().filter(|d| d.measured);
        let (rate, measured) = live.map(|d| (d.rate, true)).unwrap_or((estimate, false));
        health::disk_space(&cfg.output.folder).map(|(free, total)| DiskStatus { path: cfg.output.folder.clone(), free, total, rate, measured })
    }

    /// Record: now, or, while the last recording is still being saved, as
    /// soon as it is. True when it's waiting for that.
    pub fn record_when_saved(&self) -> Result<bool> {
        {
            let mut st = self.status.lock_ok();
            if matches!(st.rec, RecState::Finalizing { .. }) {
                st.rec_next = true;
                st.push(LogLevel::Info, "Recording starts as soon as the last one is saved");
                return Ok(true);
            }
        }
        self.start_recording().map(|_| false)
    }

    /// Record was pressed while the last recording was being saved, and it
    /// is now: time to start (said once).
    pub fn record_now_saved(&self) -> bool {
        let mut st = self.status.lock_ok();
        matches!(st.rec, RecState::Idle) && std::mem::take(&mut st.rec_next)
    }

    pub fn start_recording(&self) -> Result<PathBuf> {
        let mut guard = self.take.lock_ok();
        if guard.is_some() {
            bail!("already recording");
        }
        if matches!(self.status.lock_ok().rec, RecState::Finalizing { .. }) {
            bail!("still saving the last recording");
        }
        let cfg = self.config();
        let out = &cfg.output;
        if let Some(problem) = folder_problem(&out.folder) {
            bail!("{problem}. Choose the folder in Record & stream › Quality and files");
        }
        if let Some(problem) = backup_folder_problem(out) {
            bail!("{problem}. Choose it again, or turn Backup copy off, in Record & stream › Quality and files");
        }
        std::fs::create_dir_all(&out.folder).with_context(|| format!("can't create the recording folder {}", out.folder.display()))?;
        if let Some(problem) = self.disk_status().as_ref().and_then(space_problem) {
            bail!("{problem}");
        }
        // Record & stream › Recordings lists takes from the folders used before, too.
        // (On a thread: a backup folder on a sleeping drive can be slow to look at.)
        if let Some(dir) = crate::config::default_config_path().parent().map(|d| d.to_path_buf()) {
            let output = out.clone();
            std::thread::spawn(move || crate::recovery::remember_folders(&dir, &crate::recovery::folders_of(&output)));
        }
        // A close-up recorded far bigger than the picture it holds: say so.
        for s in cfg.sources.iter().filter(|s| s.records_own_file(&cfg.sources)) {
            if let Some((size, detail)) = s.oversized(&cfg.sources) {
                self.status.lock_ok().push(LogLevel::Warning, crate::config::oversized_note(&s.name, size, detail));
            }
        }
        let codec = out.codec.video_codec();
        if let Some(p) = encode::codec_problem(codec) {
            bail!("{p}; choose H.264 or HEVC in Record & stream › Quality and files");
        }
        let backend = encode::resolve_backend(codec, &out.encoder)?;
        let aac = if self.audio.is_empty() { None } else { Some(encode::create_aac(audio::MIX_RATE, 2, out.audio_bitrate_kbps)?) };
        let audio_cfg = aac.as_ref().map(|a| a.config());
        // Each input on its own track in the Program file: (input, name, mono, encoder).
        let mut track_encoders = Vec::new();
        if out.input_tracks && aac.is_some() {
            for (i, a) in self.audio.iter().enumerate() {
                let mono = cfg.audio.iter().find(|c| c.name == a.name).is_some_and(|c| c.program_left == c.program_right);
                let ch: u16 = if mono { 1 } else { 2 };
                let enc = encode::create_aac(audio::MIX_RATE, ch, (out.audio_bitrate_kbps * ch as u32 / 2).max(64))?;
                track_encoders.push((i, a.name.clone(), mono, enc));
            }
        }
        let track_cfgs: Vec<(String, crate::media::AudioConfig)> = track_encoders.iter().map(|t| (t.1.clone(), t.3.config())).collect();

        let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
        let prefix = cfg.take_prefix();
        let mut name = format!("{prefix}_{stamp}");
        let mut n = 2;
        while out.folder.join(&name).exists() {
            name = format!("{prefix}_{stamp}_{n}");
            n += 1;
        }
        let folder = out.folder.join(&name);
        std::fs::create_dir_all(&folder).with_context(|| format!("can't create the output folder {}", folder.display()))?;

        // Backup copy on another drive: a problem there never stops the take.
        let backup_folder = match out.backup_folder.as_ref().filter(|p| !p.as_os_str().is_empty()) {
            Some(b) => {
                let dir = b.join(&name);
                let same_drive = std::fs::canonicalize(b).ok().zip(std::fs::canonicalize(&out.folder).ok()).is_some_and(|(a, b)| a == b);
                if same_drive {
                    self.status.lock_ok().push(LogLevel::Warning, "The backup folder is the recording folder itself, so no backup is written.");
                    None
                } else {
                    match std::fs::create_dir_all(&dir) {
                        Ok(()) => {
                            if let Some((free, _)) = health::disk_space(&dir) {
                                if free < health::MIN_START_BYTES {
                                    self.status.lock_ok().push(LogLevel::Warning, format!("The backup drive has only {} free; the backup will stop when it fills.", human_size(free)));
                                }
                            }
                            Some(dir)
                        }
                        Err(e) => {
                            self.status.lock_ok().push(LogLevel::Warning, format!("No backup for this recording: can't create {} ({e}). Is the backup drive connected?", dir.display()));
                            None
                        }
                    }
                }
            }
            None => None,
        };

        let fps = self.info.fps;
        let t0 = next_boundary(fps);
        let t1 = Arc::new(AtomicI64::new(i64::MAX));
        let (wall, tc_secs) = wall_clock_at(t0);
        let markers: Markers = Arc::new(Mutex::new(Vec::new()));
        let opts = FileOpts {
            take_folder: folder.clone(),
            backup_folder: backup_folder.clone(),
            tc_seconds: out.timecode.then_some(tc_secs),
            tc_date: (wall.format("%Y-%m-%d").to_string(), wall.format("%H:%M:%S").to_string()),
            markers: markers.clone(),
            starts_at: 0,
            drives: Default::default(),
        };
        let tc_for = |fps: u32| out.timecode.then(|| recorder::tc_frame(tc_secs, fps));
        let container = out.effective_container();
        let ext = container.extension();
        let brand = match container {
            crate::config::Container::Mov => Brand::Mov,
            crate::config::Container::Mp4 => Brand::Mp4,
        };
        let proxies = out.proxies;
        if proxies {
            let _ = std::fs::create_dir_all(folder.join("Proxies"));
            if let Some(b) = &backup_folder {
                let _ = std::fs::create_dir_all(b.join("Proxies"));
            }
        }
        let proxy_backend = if proxies { Some(encode::resolve_backend(crate::media::VideoCodec::H264, "auto")?) } else { None };
        let files = TakeFiles::new(opts.clone(), brand, ext, self.status.clone(), SoundFan::new(Some(self.clips.clone())));
        let mut video_jobs = Vec::new();
        let mut stats = Vec::new();

        // One picture's video file (and its proxy): returns the file, and
        // where its frames go.
        let mut add_video = |label: String, stem: String, fps: u32, size: (u32, u32), with_audio: bool, rate: u32, retimer: Option<recorder::Retimer>, queue: usize, tracks: Vec<(String, crate::media::AudioConfig)>, clips: Option<Arc<super::clips::ClipBuffer>>| {
            let path = folder.join(format!("{stem}.{ext}"));
            let picture = files.picture(label.clone(), stem, fps, audio_cfg.clone().filter(|_| with_audio), tracks, 0, clips);
            let proxy = proxy_backend.map(|_| {
                let factor = recorder::proxy_factor(size.0, out.proxy_width);
                let pw = size.0 / factor;
                // Never more than the full-size file (ProRes rates are far higher anyway).
                let prate = encode::auto_bitrate_kbps(crate::media::VideoCodec::H264, pw, size.1 / factor, fps).clamp(1_500, 6_000).min(rate.max(300));
                recorder::ProxyJob { settings: recorder::video_settings(crate::media::VideoCodec::H264, fps, prate, "auto"), factor }
            });
            let (vtx, vrx) = bounded(queue);
            let st = Arc::new(VideoStats::default());
            stats.push((label.clone(), st.clone()));
            video_jobs.push((
                label.clone(),
                recorder::spawn_video(picture, files.clone(), vrx, recorder::video_settings(codec, fps, rate, if encode::is_auto(&out.encoder) { "auto" } else { backend }), retimer, t0, t1.clone(), st.clone(), proxy),
            ));
            (path, vtx, st)
        };

        // The program's files (Program, clean, vertical) come from the
        // compositor on the frame grid, but a frame it skips (too busy) or
        // that the encoder had no room for leaves a gap: the retimer fills
        // it with the frame before, so the file stays constant frame rate
        // and in time with everything else, and counts what it filled.
        let grid = || Some(recorder::Retimer::new(t0, fps, 0));
        let mut program_stats = Vec::new();
        // Program.
        {
            let (cw, ch) = self.info.canvas;
            let rate = encode::record_bitrate_kbps(codec, out.program_bitrate_kbps, cw, ch, fps);
            // Kept for clips and replays, whichever needs more.
            let keep = out.clip_seconds.max(cfg.replay.seconds.ceil() as u32).clamp(5, 600);
            self.clips.start(folder.clone(), fps, brand, audio_cfg.clone(), keep);
            let (path, vtx, st) = add_video("Program".into(), "Program".into(), fps, (cw, ch), true, rate, grid(), (fps as usize / 2).max(8), track_cfgs.clone(), Some(self.clips.clone()));
            program_stats.push(("Program".to_string(), st));
            files.add(ExportFile { path, name: "Program".into(), width: cw, height: ch, fps, has_audio: audio_cfg.is_some(), source: None, tc_frame: tc_for(fps), length: None, clean: false, start: 0, crop: None });
            self.video_taps.lock_ok().program = Some(ProgramTap { tx: vtx, from: t0 });
        }

        // The program without graphics, with the recording mix.
        if out.clean_program {
            let (cw, ch) = self.info.canvas;
            let rate = encode::record_bitrate_kbps(codec, out.program_bitrate_kbps, cw, ch, fps);
            let (path, vtx, st) = add_video("Program (clean)".into(), "Program_Clean".into(), fps, (cw, ch), true, rate, grid(), (fps as usize / 2).max(8), Vec::new(), None);
            program_stats.push(("Program (clean)".to_string(), st));
            files.add(ExportFile { path, name: "Program (clean)".into(), width: cw, height: ch, fps, has_audio: audio_cfg.is_some(), source: None, tc_frame: tc_for(fps), length: None, clean: true, start: 0, crop: None });
            self.video_taps.lock_ok().clean = Some(ProgramTap { tx: vtx, from: t0 });
        }

        // The vertical version, with the recording mix.
        if cfg.vertical.enabled && cfg.vertical.record {
            let (vw, vh) = cfg.vertical.size();
            let rate = encode::record_bitrate_kbps(codec, out.program_bitrate_kbps, vw, vh, fps);
            let (_, vtx, st) = add_video("Program (vertical)".into(), "Program_Vertical".into(), fps, (vw, vh), true, rate, grid(), (fps as usize / 2).max(8), Vec::new(), None);
            program_stats.push(("Program (vertical)".to_string(), st));
            self.video_taps.lock_ok().tall = Some(ProgramTap { tx: vtx, from: t0 });
        }

        // One file per source; the last stretch of each is kept for replays
        // from that camera (not ProRes: far too big to keep in memory).
        let keep_angles = !matches!(codec, crate::media::VideoCodec::ProRes(_));
        let mut angles = Vec::new();
        let mut iso_slots = Vec::new();
        let mut iso_numbers = Vec::new();
        for (i, s) in self.sources.iter().enumerate() {
            if !s.record {
                continue;
            }
            iso_slots.push((s.name.clone(), s.slot.clone()));
            let label = format!("ISO {} ({})", i + 1, s.name);
            // Files are numbered 01 to n with no gaps (sources not recorded
            // don't take a number); the name says which source it is.
            let stem = format!("ISO_{:02}_{}", iso_slots.len(), safe_file_name(&s.name));
            iso_numbers.push((s.uid, iso_slots.len()));
            let with_audio = out.iso_audio && audio_cfg.is_some();
            let rate = encode::record_bitrate_kbps(codec, out.iso_bitrate_kbps, s.size.0, s.size.1, s.fps);
            // Short queue: these can be camera buffers, and holding many
            // starves the camera's buffer pool.
            let retimer = Some(recorder::Retimer::new(t0, s.fps, s.slot.delay).from_first_picture());
            let angle = keep_angles.then(|| {
                let b = super::clips::ClipBuffer::new();
                b.start(folder.clone(), s.fps, brand, None, cfg.replay.seconds.ceil() as u32);
                angles.push((s.name.clone(), b.clone(), None));
                b
            });
            let (path, vtx, _) = add_video(label, stem, s.fps, s.size, with_audio, rate, retimer, 8, Vec::new(), angle);
            // (By identity: the switch log's angles stay right if sources move.)
            files.add(ExportFile { path, name: s.name.clone(), width: s.size.0, height: s.size.1, fps: s.fps, has_audio: with_audio, source: Some(s.uid as usize), tc_frame: tc_for(s.fps), length: None, clean: false, start: 0, crop: None });
            s.slot.start_iso_tap(vtx, t0);
        }
        // Close-ups saved as crops: no encoder, file or replay buffer of
        // their own. The timelines frame their shot from the wide camera's
        // file, and replays cut it from the wide camera's buffer.
        let mut crops = Vec::new();
        for s in self.sources.iter() {
            let Some((ef, virt)) = crop_file(s, &files.export(), 0) else { continue };
            let wide = self.sources.iter().find(|w| Some(w.uid) == s.crop_of).map(|w| w.name.clone()).unwrap_or_default();
            if let Some(b) = angles.iter().find(|a| a.0 == wide).map(|a| a.1.clone()) {
                angles.push((s.name.clone(), b, Some(virt.clone())));
            }
            let first = ef.crop.as_ref().and_then(|c| c.keys.first()).map(|k| k.1).unwrap_or([0.0, 0.0, 1.0, 1.0]);
            files.add(ef);
            crops.push((s.uid, virt, Arc::new(Mutex::new(vec![(0, first)]))));
        }

        // Recording mix, encoded once for every file.
        let mut mix_tap_ids = Vec::new();
        let mut tap = |kind: audio::MixKind| {
            let (atx, arx) = bounded(1000);
            let id = self.tap_ids.fetch_add(1, Ordering::Relaxed);
            self.mix_taps.lock_ok().push((id, kind, atx));
            mix_tap_ids.push(id);
            arx
        };
        let kbps = out.audio_bitrate_kbps;
        let audio_job = aac.map(|aac| {
            let make = Box::new(move || encode::create_aac(audio::MIX_RATE, 2, kbps));
            recorder::spawn_audio("Sound".into(), tap(audio::MixKind::Recording), t0, t1.clone(), aac, make, files.clone(), None, false, self.status.clone())
        });
        // Each input's own track.
        let mut track_jobs = Vec::new();
        for (k, (i, name, mono, enc)) in track_encoders.into_iter().enumerate() {
            let rx = tap(audio::MixKind::Track { input: i, post_fader: out.input_tracks_post_fader });
            let ch: u16 = if mono { 1 } else { 2 };
            let make = Box::new(move || encode::create_aac(audio::MIX_RATE, ch, (kbps * ch as u32 / 2).max(64)));
            track_jobs.push((name.clone(), recorder::spawn_audio(format!("{name}'s track"), rx, t0, t1.clone(), enc, make, files.clone(), Some(k), mono, self.status.clone())));
        }
        // The mix as a WAV (also the source of the podcast copy).
        let mut wavs = Vec::new();
        let mix_wav = (out.mix_wav || cfg.podcast.enabled) && !self.audio.is_empty();
        let mut mix_wav_tap = None;
        if mix_wav {
            let rx = tap(audio::MixKind::Recording);
            mix_wav_tap = mix_tap_ids.last().copied();
            wavs.push(("Mix".to_string(), recorder::spawn_wav(rx, folder.join("Mix"), out.wav_bit_depth, false, t0, t1.clone(), self.status.clone(), opts.clone())));
        }

        // WAVs.
        let mut raw_inputs = Vec::new();
        for a in self.audio.iter() {
            if !a.record {
                continue;
            }
            raw_inputs.push((a.name.clone(), a.shared.clone()));
            let base = folder.join(format!("Audio_{:02}_{}", raw_inputs.len(), safe_file_name(&a.name)));
            let (wtx, wrx) = bounded(3000);
            wavs.push((a.name.clone(), recorder::spawn_wav(wrx, base, out.wav_bit_depth, a.split, t0, t1.clone(), self.status.clone(), opts.clone())));
            a.shared.start_raw_tap(wtx, t0);
        }

        let live = self.switcher.live();
        // The journal: what the side files need, kept as the take goes, for
        // a rescue after a crash.
        let journal = files.start_journal(|files| {
            let start = super::journal::Start {
                take: name.clone(),
                t0,
                fps,
                canvas: self.info.canvas,
                wall: wall.to_rfc3339(),
                tc_seconds: tc_secs,
                first_scene: live.name.clone(),
                first_angle: self.switcher.angle_now(),
                files,
                setup: self.describe_setup(),
                output: out.clone(),
            };
            let dirs: Vec<&std::path::Path> = std::iter::once(folder.as_path()).chain(backup_folder.as_deref()).collect();
            super::journal::Journal::create(&dirs, start).map(Arc::new)
        });
        self.switcher.set_journal(journal.clone());
        for (uid, virt, keys) in &crops {
            let first = keys.lock_ok()[0].1;
            virt.start_log(shot_log(*uid, t0, t0, first, keys.clone(), journal.clone()));
        }
        let take = recorder::Take {
            folder: folder.clone(),
            t0,
            t1,
            // The REC clock counts from the files' first frame (t0), as the
            // markers and the take's length do, not from when the encoders
            // finished opening.
            started: instant_at(t0),
            wall,
            first_scene: live.name.clone(),
            first_angle: self.switcher.angle_now(),
            video_jobs,
            audio_job,
            track_jobs,
            files,
            wavs,
            mix_tap_ids,
            mix_wav_tap,
            markers,
            opts,
            tc_seconds: tc_secs,
            iso_slots,
            raw_inputs,
            journal,
            late: recorder::LateFiles {
                codec,
                backend: backend.to_string(),
                proxy_backend: proxy_backend.map(|b| b.to_string()),
                proxy_width: out.proxy_width,
                iso_bitrate_kbps: out.iso_bitrate_kbps,
                tc_seconds: out.timecode.then_some(tc_secs),
            },
            iso_numbers,
            last_pictures: Default::default(),
            crops,
            program_stats,
        };
        *self.take_monitor.lock_ok() = Some(TakeMonitor::new(folder.clone(), backup_folder.clone(), stats, take.opts.drives.clone()).hearing(take.files.sound.clone()));
        {
            let mut st = self.status.lock_ok();
            st.rec = RecState::Recording { since: take.started, folder: folder.clone() };
            st.rec_failed = None;
            st.rec_next = false;
            st.markers = 0;
            st.push(LogLevel::Info, format!("Recording to {}", folder.display()));
            if let Some(b) = &backup_folder {
                st.push(LogLevel::Info, format!("Backup copy to {}", b.display()));
            }
        }
        *self.angles.lock_ok() = angles;
        if let Some(backup) = backup_folder {
            self.say_when_main_stops(&take, backup);
        }
        *guard = Some(take);
        self.mix.reset_recording_loudness();
        (self.waker)();
        Ok(folder)
    }

    /// The main drive stopping mid-take: said once, noted for a rescue, and
    /// everything that saves beside the files (clips, guests' own
    /// recordings) goes to the backup's folder from then on.
    fn say_when_main_stops(&self, take: &recorder::Take, backup: PathBuf) {
        let (status, clips, waker) = (self.status.clone(), self.clips.clone(), self.waker.clone());
        let (journal, main, t0) = (take.journal.clone(), take.folder.clone(), take.t0);
        take.opts.drives.on_main_stopped(move |s| {
            if let Some(j) = &journal {
                j.add(&super::journal::Entry::MainStopped(MainStopped { at: (s.when - t0).max(0), why: s.why.clone(), main: main.clone(), backup: backup.clone() }));
            }
            clips.move_to(&main, &backup);
            let mut st = status.lock_ok();
            // (As it ends, the Recording saved card says it instead.)
            let RecState::Recording { folder, .. } = &mut st.rec else { return };
            if *folder != main {
                return;
            }
            *folder = backup.clone();
            let text = format!("The main recording drive stopped: {}. Recording carries on to the backup drive, in {}", s.why, backup.display());
            st.push(LogLevel::Error, text.clone());
            st.alerts.push(text);
            drop(st);
            waker();
        });
    }

    /// Source `i` joined the show, or restarted, during the take: it gets
    /// a file of its own straight away, from the next program frame,
    /// named for when it starts ("ISO_03_Cam_2 (from 00-20-14).mp4") and
    /// placed there in the timelines. One that restarted shows its last
    /// picture there until it's back, as the program does; one that hasn't
    /// had a picture in this take starts its file with its first. (No sound
    /// in it: the mix is in the program and Mix.wav.) Returns what to say.
    pub(crate) fn start_late_iso(&self, i: usize) -> Option<String> {
        let s = self.sources.get(i)?;
        if s.crop_of.is_some() {
            // A close-up saved as a crop: no file, it carries on (or starts)
            // as a crop of its wide camera's file from here.
            let mut guard = self.take.lock_ok();
            let take = guard.as_mut()?;
            let from = next_boundary(self.info.fps) - take.t0;
            self.add_late_crop(take, s, from);
            return None;
        }
        if !s.record {
            return None;
        }
        let mut guard = self.take.lock_ok();
        let take = guard.as_mut()?;
        let late = take.late.clone();
        let fps = self.info.fps;
        // On the program's frame grid, like the take's start.
        let from = next_boundary(fps);
        let offset = from - take.t0;
        let number = match take.iso_numbers.iter().find(|n| n.0 == s.uid) {
            Some(n) => n.1,
            None => {
                let n = take.iso_numbers.iter().map(|n| n.1).max().unwrap_or(0) + 1;
                take.iso_numbers.push((s.uid, n));
                n
            }
        };
        let when = super::parts::when(offset);
        let label = format!("ISO {} ({}, from {when})", i + 1, s.name);
        let picture = take.files.picture(label.clone(), format!("ISO_{number:02}_{}", safe_file_name(&s.name)), s.fps, None, Vec::new(), offset, None);
        let path = take.folder.join(picture.first_file());
        let file = picture.first_file().to_string();
        let rate = encode::record_bitrate_kbps(late.codec, late.iso_bitrate_kbps, s.size.0, s.size.1, s.fps);
        let proxy = late.proxy_backend.as_ref().map(|backend| {
            let factor = recorder::proxy_factor(s.size.0, late.proxy_width);
            let prate = encode::auto_bitrate_kbps(crate::media::VideoCodec::H264, s.size.0 / factor, s.size.1 / factor, s.fps).clamp(1_500, 6_000).min(rate.max(300));
            recorder::ProxyJob { settings: recorder::video_settings(crate::media::VideoCodec::H264, s.fps, prate, backend), factor }
        });
        let (vtx, vrx) = bounded(8);
        let st = Arc::new(VideoStats::default());
        let mut retimer = recorder::Retimer::new(from, s.fps, s.slot.delay).from_first_picture();
        let last = take.last_pictures.get(&s.uid).filter(|_| take.files.has_pictures(s.uid as usize));
        let carries_on = last.is_some();
        if let Some(f) = last {
            retimer = retimer.holding(f.scaled(s.size.0, s.size.1), clock::now());
        }
        take.video_jobs.push((label.clone(), recorder::spawn_video(picture, take.files.clone(), vrx, recorder::video_settings(late.codec, s.fps, rate, &late.backend), Some(retimer), from, take.t1.clone(), st.clone(), proxy)));
        let ef = ExportFile {
            path,
            name: s.name.clone(),
            width: s.size.0,
            height: s.size.1,
            fps: s.fps,
            has_audio: false,
            source: Some(s.uid as usize),
            tc_frame: late.tc_seconds.map(|t| recorder::tc_frame(t + offset as f64 / NS_PER_SEC as f64, s.fps)),
            length: None,
            clean: false,
            start: offset,
            crop: None,
        };
        take.files.add_late(ef);
        take.iso_slots.push((s.name.clone(), s.slot.clone()));
        s.slot.start_iso_tap(vtx, from);
        if let Some(m) = self.take_monitor.lock_ok().as_mut() {
            m.add_file(label, st);
        }
        // Its close-ups saved as crops follow it into its new file.
        for c in self.sources.iter().filter(|c| c.crop_of == Some(s.uid)) {
            self.add_late_crop(take, c, offset);
        }
        Some(if carries_on { format!("recorded to its own file from now ({file})") } else { "its own file starts with its first picture".into() })
    }

    /// Close-up `s`, saved as a crop, from `from` (from the start of the
    /// take): in the wide camera's newest file, its shot noted from now.
    fn add_late_crop(&self, take: &mut recorder::Take, s: &super::SourceHandle, from: Ns) {
        let Some((ef, virt)) = crop_file(s, &take.files.export(), from) else { return };
        // Once for each file (the close-up and its wide camera may both
        // have restarted), unless that one has ended: it was changed by itself.
        if take.files.export().iter().any(|f| f.crop.is_some() && f.source == ef.source && f.path == ef.path && f.length.is_none()) {
            return;
        }
        let first = ef.crop.as_ref().and_then(|c| c.keys.first()).map(|k| k.1).unwrap_or([0.0, 0.0, 1.0, 1.0]);
        take.files.add_late(ef);
        let keys = match take.crops.iter_mut().find(|c| c.0 == s.uid) {
            Some(c) => {
                // (Remade: its controls are new.)
                c.1.stop_log();
                c.1 = virt.clone();
                c.2.clone()
            }
            None => {
                let keys = Arc::new(Mutex::new(Vec::new()));
                take.crops.push((s.uid, virt.clone(), keys.clone()));
                keys
            }
        };
        keys.lock_ok().push((from, first));
        virt.start_log(shot_log(s.uid, take.t0, take.t0 + from, first, keys, take.journal.clone()));
    }

    /// Drop a marker at what the program shows now. Returns its name.
    pub fn add_marker(&self, name: Option<String>) -> Result<String> {
        self.add_marker_as(name, false).map(|m| m.name)
    }

    /// The same, returning the marker (its time identifies it for
    /// `rename_marker` and `delete_marker`).
    pub fn add_marker_now(&self, name: Option<String>) -> Result<Marker> {
        self.add_marker_as(name, false)
    }

    /// This take's markers (and clips), in time order; none when not recording.
    pub fn take_markers(&self) -> Vec<Marker> {
        self.take.lock_ok().as_ref().map(|t| t.markers.lock_ok().clone()).unwrap_or_default()
    }

    /// Rename the marker at `at` in the take being recorded (they're
    /// written when it stops).
    pub fn rename_marker(&self, at: Ns, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            bail!("a marker needs a name");
        }
        self.edit_markers(|m| rename_marker_in(m, at, name), super::journal::Entry::Rename { at, name: name.to_string() })
    }

    /// Take the marker at `at` out of the take being recorded.
    pub fn delete_marker(&self, at: Ns) -> Result<()> {
        self.edit_markers(|m| remove_marker_in(m, at), super::journal::Entry::Delete { at })
    }

    fn edit_markers(&self, f: impl FnOnce(&mut Vec<Marker>) -> bool, logged: super::journal::Entry) -> Result<()> {
        let guard = self.take.lock_ok();
        let Some(take) = guard.as_ref() else { bail!("the recording has stopped, so its markers are saved") };
        let mut markers = take.markers.lock_ok();
        if !f(&mut markers) {
            bail!("that marker isn't in this recording any more");
        }
        if let Some(j) = &take.journal {
            j.add(&logged);
        }
        let count = markers.len();
        drop(markers);
        drop(guard);
        self.status.lock_ok().markers = count;
        (self.waker)();
        Ok(())
    }

    fn add_marker_as(&self, name: Option<String>, clip: bool) -> Result<Marker> {
        let guard = self.take.lock_ok();
        let Some(take) = guard.as_ref() else { bail!("markers go into a recording; start recording first") };
        // The program monitor shows frames VIDEO_LATENCY behind real time.
        let at = (clock::now() - VIDEO_LATENCY - take.t0).max(0);
        let mut markers = take.markers.lock_ok();
        let name = name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| format!("Marker {}", markers.len() + 1));
        let marker = Marker { at, name: name.clone(), scene: self.switcher.live().name, clip };
        markers.push(marker.clone());
        markers.sort_by_key(|m| m.at);
        if let Some(j) = &take.journal {
            j.add(&super::journal::Entry::Marker(marker.clone()));
        }
        let count = markers.len();
        drop(markers);
        drop(guard);
        let mut st = self.status.lock_ok();
        st.markers = count;
        st.push(LogLevel::Info, format!("{name} at {}", fmt_duration(Duration::from_nanos(at as u64))));
        drop(st);
        (self.waker)();
        Ok(marker)
    }

    /// Save the last `seconds` of the recording (the setting when None) as
    /// its own file in the take's Clips folder, marked in the take.
    pub fn save_clip(&self, seconds: Option<u32>) -> Result<String> {
        let number = self.clips.reserve()?;
        let seconds = seconds.unwrap_or(self.config().output.clip_seconds).clamp(1, 600);
        let name = format!("Clip {number}");
        let _ = self.add_marker_as(Some(name.clone()), true);
        let (clips, status, waker) = (self.clips.clone(), self.status.clone(), self.waker.clone());
        let saving = std::thread::Builder::new().name("save clip".into()).spawn(move || {
            // Let what's on screen now reach the file first.
            std::thread::sleep(Duration::from_nanos((VIDEO_LATENCY + 700_000_000) as u64));
            let msg = match clips.save(seconds, number) {
                Ok(clip) => {
                    let file = clip.path.file_name().unwrap_or_default().to_string_lossy().to_string();
                    (LogLevel::Info, format!("Saved {file} ({:.0} s) in the recording's Clips folder", clip.seconds))
                }
                Err(e) => (LogLevel::Warning, format!("{name} couldn't be saved: {e:#}")),
            };
            status.lock_ok().push(msg.0, msg.1);
            waker();
        })?;
        // (Quitting waits for it, as for a recording: or a big clip is cut off.)
        self.finalizers.lock_ok().push(saving);
        Ok(format!("Clip {number}"))
    }

    /// Stop recording. Files are finalized in the background; watch
    /// `status.rec` (or call `wait_finalized`).
    pub fn stop_recording(&self) {
        // (Finalizing is set before the take is let go of, so a new one
        // can't start in between and lose its program to this one's ending.)
        let mut guard = self.take.lock_ok();
        let Some(take) = guard.take() else { return };
        self.switcher.set_journal(None);
        for (_, virt, _) in &take.crops {
            virt.stop_log();
        }
        let folder = take.folder.clone();
        let drives = take.opts.drives.clone();
        drives.recording_ends();
        // (Where it's really being saved, if the main drive stopped.)
        let saving_to = take.opts.backup_folder.clone().filter(|_| drives.main_stopped().is_some()).unwrap_or_else(|| folder.clone());
        self.status.lock_ok().rec = RecState::Finalizing { folder: saving_to, step: "Catching the last frames".into(), done: 0.0, left_mb: 0 };
        drop(guard);
        self.clips.stop();
        for (_, a, _) in self.angles.lock_ok().drain(..) {
            a.stop();
        }
        let fps = self.info.fps;
        let t1 = next_boundary(fps);
        take.t1.store(t1, Ordering::Relaxed);
        (self.waker)();

        let taps = self.video_taps.clone();
        // The take's own: sources may have been added or removed since it started.
        let slots = take.iso_slots.clone();
        let inputs = take.raw_inputs.clone();
        let mix_taps = self.mix_taps.clone();
        let monitor = self.take_monitor.clone();
        let (status, switcher, waker) = (self.status.clone(), self.switcher.clone(), self.waker.clone());
        let graphics = self.graphics.clone();
        let summary = self.describe_setup();
        let cfg = self.config();
        let (cw, ch) = self.info.canvas;
        let stream_since = self.stream_started_at();
        let captions = self.captions().filter(|_| cfg.captions.enabled && cfg.captions.transcript);
        // Everything up to t1 has been captured, mixed and composited by then.
        let settle = (VIDEO_LATENCY + 2 * NS_PER_SEC / fps as i64).max(audio::MIX_LATENCY + audio::BLOCK_NS).max(300_000_000) + 100_000_000;
        let (status2, waker2, folder2) = (status.clone(), waker.clone(), folder.clone());
        let podcast_stop = self.podcast_stop.clone();
        let handle = std::thread::spawn(move || {
            // A bug while saving mustn't leave Cutaway "saving" for good (no
            // new take could start). The files stay, and so does the journal,
            // so the next start can rebuild the notes.
            let saved = crate::util::guard("saving the recording", move || {
                clock::sleep_until(t1 + settle);
                {
                    let mut t = taps.lock_ok();
                    t.program = None;
                    t.tall = None;
                    t.clean = None;
                }
                let mut problems = Vec::new();
                for (name, s) in &slots {
                    let dropped = s.stop_iso_tap();
                    if dropped > 0 {
                        problems.push(format!("{name}: the computer couldn't keep up, so {dropped} frames were skipped (the frame before is repeated in their place)"));
                    }
                }
                mix_taps.lock_ok().retain(|(i, ..)| !take.mix_tap_ids.contains(i));
                // Sound the WAV writers couldn't take in time (a drive that
                // can't keep up): silent in their files, so it's said.
                for (name, i) in &inputs {
                    problems.extend(lost_sound(name, i.stop_raw_tap()));
                }
                for &id in &take.mix_tap_ids {
                    let lost = audio::tap_drops(id);
                    if take.mix_wav_tap == Some(id) {
                        problems.extend(lost_sound("Mix", lost));
                    }
                }
                let t0 = take.t0;
                let wall = take.wall;
                let mut side = SideFiles {
                    folder: folder.clone(),
                    backup: take.opts.backup_folder.clone(),
                    first_scene: take.first_scene.clone(),
                    first_angle: take.first_angle,
                    markers: take.markers.lock_ok().clone(),
                    export_files: Vec::new(),
                    tc_seconds: take.tc_seconds,
                    on_air: graphics.on_air(take.t0, t1),
                    rescued: None,
                    note_latest: true,
                    drives: drives.clone(),
                    main_stopped: None,
                    whole: false,
                    further: Vec::new(),
                };
                let journal = take.journal.clone();
                let (take_folder, take_backup) = (take.folder.clone(), take.opts.backup_folder.clone());
                // What the window shows while it saves.
                let saving = |what: String, done: f32| {
                    if let RecState::Finalizing { step, done: d, .. } = &mut status.lock_ok().rec {
                        *step = what;
                        *d = done;
                    }
                    waker();
                };
                // Most of the work: the encoders finish and the files close
                // (90% of the bar); then the notes and timelines.
                let program_stats = take.program_stats.clone();
                let (files, crops) = (take.files.clone(), take.crops.clone());
                let mut report = {
                    let _said = SlowDrive::watch(&drives, &status, &waker);
                    take.collect_with(|what, f| saving(what, f * 0.9))
                };
                // (An encoder may start another file until it ends.)
                side.export_files = with_shots(&files.export(), &crops);
                // (Final once the encoders have finished.)
                for (label, s) in &program_stats {
                    problems.extend(recorder::frames_repeated_problem(label, s.repeated.load(Ordering::Relaxed), fps));
                }
                *monitor.lock_ok() = None;
                // The last words of the take, once recognised.
                let cues = captions.map(|c| {
                    saving("Waiting for the last captions".into(), 0.9);
                    c.settle(t1, Duration::from_secs(8));
                    c.cues_between(t0, t1)
                });
                report.problems.extend(problems);
                report.duration = Duration::from_nanos((t1 - t0).max(0) as u64);
                // The main drive stopped on the way: from here on the take is
                // the copy that goes furthest.
                let moved = drives.main_stopped().and_then(|s| side.use_best_copy(&mut report, MainStopped { at: (s.when - t0).max(0), why: s.why, main: folder.clone(), backup: side.backup.clone()? }));
                let folder = report.folder.clone();
                report.markers = side.markers.iter().filter(|m| !m.clip).map(|m| (m.at as f64 / NS_PER_SEC as f64, m.name.clone())).collect();
                let events = switcher.events_between(t0 + VIDEO_LATENCY, t1 + VIDEO_LATENCY);
                saving("Writing the timeline and notes".into(), 0.95);
                let (written, problems, noted) = side.write(&cfg, &report, &summary, &events, t0, t1, wall, fps, (cw, ch), stream_since, cues.as_deref());
                report.podcast_pending = cfg.podcast.enabled && side.ask({ let mix = folder.join("Mix.wav"); move || mix.exists() }).unwrap_or(false);
                // (First: the card shows only a few, and this one says what to do.)
                report.problems.splice(0..0, problems);
                // (The folder with a file still to be mended: its journal too.)
                let mut keep = side.backup_to_mend();
                if let Some((said, left)) = moved {
                    report.problems.insert(0, said);
                    if left && side.note_main_copy(&cfg, &report, &summary, wall) {
                        keep = Some(take_folder.clone());
                    }
                }
                // Saved: the journal kept for a rescue isn't needed. (Kept if
                // a note couldn't be written: the next start writes them.)
                if let Some(j) = journal {
                    if drives.backup_silent() {
                        take_backup.iter().for_each(|b| j.give_up(b));
                    }
                    if drives.main_silent() {
                        j.give_up(&take_folder);
                    }
                    if noted {
                        j.remove_but(keep.as_deref());
                    } else {
                        j.close();
                    }
                }
                let mut st = status.lock_ok();
                let total: u64 = report.files.iter().map(|f| f.1).sum();
                st.push(
                    LogLevel::Info,
                    format!("Saved {} files ({}), {} long, to {}", report.files.len(), human_size(total), fmt_duration(report.duration), folder.display()),
                );
                if !written.is_empty() {
                    st.push(LogLevel::Info, format!("Also saved: {}", written.join(", ")));
                }
                for p in &report.problems {
                    st.push(LogLevel::Warning, p.clone());
                }
                st.rec = RecState::Idle;
                let pending = report.podcast_pending;
                if !pending {
                    st.saved_takes.push(report.clone());
                }
                let mut ready = report.clone();
                st.last_take = Some(report);
                drop(st);
                waker();
                if pending {
                    let backup = side.backup.as_deref().filter(|_| !drives.backup_silent());
                    // (A bug here mustn't lose the recording's upload.)
                    let made = crate::util::guard("making the podcast", || Ok(make_podcast(&cfg, &folder, backup, &side.markers, wall, &status, &waker, &podcast_stop)));
                    let (made, problem) = made.unwrap_or_else(|e| {
                        let mut st = status.lock_ok();
                        st.background = None;
                        st.push(LogLevel::Error, format!("{e:#}"));
                        (None, None)
                    });
                    ready.podcast_pending = false;
                    ready.podcast = made;
                    ready.problems.extend(problem);
                    // Now uploads can go, with the podcast.
                    let mut st = status.lock_ok();
                    if let Some(r) = st.last_take.as_mut().filter(|r| r.folder == folder) {
                        *r = ready.clone();
                    }
                    st.saved_takes.push(ready);
                    drop(st);
                    waker();
                }
                Ok(())
            });
            if let Err(e) = saved {
                let mut st = status2.lock_ok();
                if matches!(st.rec, RecState::Finalizing { .. }) {
                    st.rec = RecState::Idle;
                }
                st.push(LogLevel::Error, format!("{e:#}. The recording's files are in {}", folder2.display()));
                drop(st);
                waker2();
            }
        });
        self.finalizers.lock_ok().push(handle);
    }
}

/// While the files are finished: says how much a slow drive still has to
/// take, which can be minutes when it has the only copy. Until it's dropped.
struct SlowDrive(crossbeam_channel::Sender<()>, Option<std::thread::JoinHandle<()>>);

impl SlowDrive {
    /// (A drive that keeps up has taken it all before the first look.)
    const EVERY: Duration = Duration::from_millis(700);

    fn watch(drives: &Arc<crate::media::mirror::Drives>, status: &Arc<Mutex<super::Status>>, waker: &super::Waker) -> SlowDrive {
        let (tx, over) = crossbeam_channel::bounded::<()>(0);
        let (drives, status, waker) = (drives.clone(), status.clone(), waker.clone());
        let say = move |mb: u64| {
            if let RecState::Finalizing { left_mb, .. } = &mut status.lock_ok().rec {
                *left_mb = mb;
            }
            waker();
        };
        let look = move || {
            while over.recv_timeout(Self::EVERY) == Err(crossbeam_channel::RecvTimeoutError::Timeout) {
                say(drives.left_to_write() / 1_000_000);
            }
            say(0);
        };
        let thread = std::thread::Builder::new().name("slow drive".into()).spawn(look).ok();
        SlowDrive(tx, thread)
    }
}

impl Drop for SlowDrive {
    fn drop(&mut self) {
        self.0 = crossbeam_channel::bounded(0).0; // (lets it go)
        if let Some(t) = self.1.take() {
            let _ = t.join();
        }
    }
}

/// The podcast copy, made from the mix WAV after the take is saved.
/// Returns the file, when made, and what went wrong with its backup copy.
#[allow(clippy::too_many_arguments)]
fn make_podcast(cfg: &crate::config::Config, folder: &std::path::Path, backup: Option<&std::path::Path>, markers: &[Marker], recorded: chrono::DateTime<chrono::Local>, status: &Arc<Mutex<super::Status>>, waker: &super::Waker, stop: &AtomicBool) -> (Option<PathBuf>, Option<String>) {
    let wav = folder.join("Mix.wav");
    if !wav.exists() {
        return (None, None);
    }
    let take_name = folder.file_name().unwrap_or_default().to_string_lossy().to_string();
    let file = format!("{take_name} (Podcast).m4a");
    let p = &cfg.podcast;
    let show = [p.show.trim(), cfg.ui.profile.trim()].into_iter().find(|s| !s.is_empty()).unwrap_or("").to_string();
    // The day the show was recorded, not when it finished saving.
    let now = recorded;
    let title = if !p.title.trim().is_empty() {
        p.title.trim().to_string()
    } else if !show.is_empty() {
        format!("{show} – {}", now.format("%-d %B %Y"))
    } else {
        take_name.clone()
    };
    let episode = podcast::Episode { title, show, author: p.author.clone(), date: now.format("%Y-%m-%d").to_string() };
    let chapters: Vec<(Ns, String)> = markers.iter().filter(|m| !m.clip).map(|m| (m.at, m.name.clone())).collect();
    let backup_file = backup.map(|b| b.join(&file));
    status.lock_ok().background = Some(("Making the podcast".into(), 0.0));
    waker();
    let mut last = Instant::now();
    let result = podcast::make(&wav, &folder.join(&file), backup_file.as_deref(), p, &episode, &chapters, &mut |f| {
        if last.elapsed() > Duration::from_millis(250) {
            last = Instant::now();
            status.lock_ok().background = Some(("Making the podcast".into(), f));
            waker();
        }
    }, stop);
    let mut st = status.lock_ok();
    st.background = None;
    let mut problem = None;
    let made = match result {
        Ok(r) => {
            st.push(
                LogLevel::Info,
                // (Measured as it's saved: in mono that's about 3 less than the
                // meter said while recording.)
                format!("Podcast saved: {file} ({}, {}; the mix was {:.1} LUFS{}, levelled {:+.1} dB)", human_size(r.size), fmt_duration(Duration::from_secs_f64(r.seconds)), r.measured_lufs, if p.mono { " in mono" } else { "" }, r.gain_db),
            );
            if let Some(e) = r.backup_problem {
                let e = format!("The podcast's backup copy is incomplete: {e}");
                st.push(LogLevel::Warning, e.clone());
                problem = Some(e);
            }
            Some(folder.join(&file))
        }
        Err(_) if stop.load(Ordering::Relaxed) => {
            st.push(LogLevel::Info, format!("The podcast copy of {take_name} wasn't finished: Cutaway quit (Mix.wav is kept)"));
            None
        }
        Err(e) => {
            st.push(LogLevel::Warning, format!("The podcast copy couldn't be made: {e:#}"));
            None
        }
    };
    drop(st);
    waker();
    (made, problem)
}

/// Writes one of a take's notes; one that can't be written (a full drive)
/// isn't left half there, and its name goes in `failed`.
fn write_note(dir: &std::path::Path, name: &str, failed: &mut Vec<String>, write: impl FnOnce(&std::path::Path) -> bool) {
    let path = dir.join(name);
    if !write(&path) {
        let _ = std::fs::remove_file(&path);
        failed.push(name.to_string());
    }
}

/// What's needed to write a take's side files once its media is done.
struct SideFiles {
    folder: PathBuf,
    backup: Option<PathBuf>,
    first_scene: String,
    first_angle: Option<usize>,
    markers: Vec<Marker>,
    export_files: Vec<ExportFile>,
    tc_seconds: f64,
    /// Graphics on screen during the take (the sponsor report).
    on_air: Vec<super::graphics::OnAir>,
    /// Rescued after a crash: what the repair did to each file.
    rescued: Option<Vec<String>>,
    /// Note this as the latest take (for the Resolve script).
    note_latest: bool,
    /// How the take's two drives did (see `FileOpts`).
    drives: Arc<Drives>,
    /// The main drive stopped part way, and `folder` is the backup's (or,
    /// for a rescue, either).
    main_stopped: Option<MainStopped>,
    /// Then: whether every file in `folder` is all there, and the ones that
    /// go further on the other drive. (After a crash nobody can tell.)
    whole: bool,
    further: Vec<String>,
}

/// In a take's backup folder: the main drive stopped, and this is the copy
/// to use. Recordings goes by it, and so does the rescue.
pub const FULL_COPY_NOTE: &str = "USE THIS COPY.txt";
/// In the main folder of such a take.
const MAIN_COPY_NOTE: &str = "MAIN COPY INCOMPLETE.txt";
/// And in its Take.txt.
const NOT_WHOLE: &str = "so this copy isn't complete. The one to use is in";

/// One of a take's notes, ready to write.
enum Note {
    Text(String),
    Dawproject(Arc<super::sessions::Session>),
}

fn put_text(path: &std::path::Path, text: &str) -> bool {
    #[cfg(test)]
    if crate::media::mirror::bad_drive::room(path).is_err() {
        // (As a full drive does: the file is made, and nothing fits in it.)
        let _ = std::fs::write(path, "");
        return false;
    }
    std::fs::write(path, text).is_ok()
}

impl Note {
    fn write(&self, path: &std::path::Path) -> bool {
        match self {
            Note::Text(t) => put_text(path, t),
            Note::Dawproject(s) => s.write_dawproject(path).is_ok(),
        }
    }
}

/// Writes a take's notes in `dir`: the names of the ones that failed.
fn write_notes(dir: &std::path::Path, notes: &[(String, Note)]) -> Vec<String> {
    let mut failed = Vec::new();
    for (name, note) in notes {
        write_note(dir, name, &mut failed, |p| note.write(p));
    }
    failed
}

impl SideFiles {
    /// Whether `folder` is on the backup drive.
    fn on_backup(&self) -> bool {
        self.main_stopped.as_ref().is_some_and(|m| m.backup == self.folder)
    }

    /// Something about `folder`: None when its drive has stopped answering.
    fn ask<T: Send + 'static>(&self, f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        self.drives.ask(self.on_backup(), f)
    }

    /// Writes the side files (and copies them to the backup). Returns the
    /// names of the optional ones written, what went wrong, and whether every
    /// one is in the take's folder. If not, Take.txt isn't either, so with
    /// its journal kept the next start's rescue writes them all.
    #[allow(clippy::too_many_arguments)]
    fn write(
        &self,
        cfg: &crate::config::Config,
        report: &recorder::TakeReport,
        setup: &str,
        events: &[switcher::SwitchEvent],
        t0: Ns,
        t1: Ns,
        recorded: chrono::DateTime<chrono::Local>,
        fps: u32,
        canvas: (u32, u32),
        stream_since: Option<Ns>,
        cues: Option<&[super::captions::Cue]>,
    ) -> (Vec<String>, Vec<String>, bool) {
        // (Asking a drive that has stopped answering to write a note never
        // ends, so nothing is tried. The journal stays, for the next start.)
        if self.ask({ let dir = self.folder.clone(); move || dir.is_dir() }).is_none() {
            let (which, them) = match (self.drives.main_silent() && self.drives.backup_silent(), self.on_backup()) {
                (true, _) => ("Neither drive is", "them"),
                (_, true) => ("The backup drive isn't", "it"),
                (_, false) => ("The recording drive isn't", "it"),
            };
            return (Vec::new(), vec![format!("{which} answering, so the recording's notes couldn't be written. Connect {them} and open Cutaway again: it finishes the recording")], false);
        }
        let mut extra = Vec::new();
        let mut problems = Vec::new();
        let mut files: Vec<(String, String)> = Vec::new();
        files.push(("Switches.csv".into(), switch_log(t0, fps, &self.first_scene, events)));
        if !self.on_air.is_empty() {
            files.push(("Graphics on air.csv".into(), graphics_log(t0, fps, &self.on_air)));
            extra.push("Graphics on air.csv".to_string());
        }
        let take_name = self.folder.file_name().unwrap_or_default().to_string_lossy().to_string();
        if let Some(cues) = cues.filter(|c| !c.is_empty()) {
            let (txt, srt, vtt) = super::captions::transcript_files(cues, t0, &take_name);
            files.push(("Transcript.txt".into(), txt));
            files.push(("Captions.srt".into(), srt));
            files.push(("Captions.vtt".into(), vtt));
            extra.push("transcript and caption files".to_string());
        }
        // Chapters: the markers (not the clips), by YouTube's rules.
        let secs = |ns: Ns| ns as f64 / NS_PER_SEC as f64;
        let marks: Vec<(f64, String)> = self.markers.iter().filter(|m| !m.clip).map(|m| (secs(m.at), m.name.clone())).collect();
        let chapters = export::youtube_chapters(&marks, secs(t1 - t0));
        if let Some(c) = &chapters {
            files.push(("Chapters.txt".into(), format!("{c}\n")));
            extra.push("Chapters.txt".to_string());
            // Chapters for the stream's own recording (it started at a different moment).
            if let Some(s) = stream_since {
                let shift = secs(t0 - s);
                if shift.abs() > 1.0 {
                    let m: Vec<(f64, String)> = marks.iter().map(|(t, n)| (t + shift, n.clone())).filter(|(t, _)| *t >= 0.0).collect();
                    if let Some(c) = export::youtube_chapters(&m, secs(t1 - s)) {
                        files.push(("Chapters (stream).txt".into(), format!("{c}\n")));
                    }
                }
            }
        }
        // Editor timelines, only for files that were written.
        let written: HashSet<PathBuf> = report.files.iter().map(|f| f.0.clone()).collect();
        let mut timelines: Vec<(String, TakeExport)> = Vec::new();
        // The live edit: for the editor timelines, and the cut list the
        // Resolve script lays down (the same shots).
        let mut live_edit: Option<TakeExport> = None;
        if cfg.output.export_timelines || cfg.output.resolve_project {
            let mut efiles: Vec<ExportFile> = self.export_files.iter().filter(|f| written.contains(&f.path)).cloned().collect();
            if efiles.iter().any(|f| f.source.is_none()) {
                // Video files only; timecode only when stamped.
                for f in &mut efiles {
                    if !cfg.output.timecode {
                        f.tc_frame = None;
                    }
                }
                let frames = ((t1 - t0).max(0) as i128 * fps as i128 / NS_PER_SEC as i128) as i64;
                let recorded: HashSet<usize> = efiles.iter().filter_map(|f| f.source).collect();
                let cuts = export::cuts_from_switches(&self.first_scene, self.first_angle, events, t0, VIDEO_LATENCY, fps, frames, &recorded);
                let markers = self.markers.iter().map(|m| ((m.at as i128 * fps as i128 / NS_PER_SEC as i128) as i64, m.name.clone())).collect();
                let te = TakeExport { name: take_name.clone(), fps, width: canvas.0, height: canvas.1, frames, files: efiles, cuts, markers };
                if cfg.output.export_timelines {
                    timelines.push((format!("{take_name}.fcpxml"), te.clone()));
                    timelines.push((format!("{take_name} (Premiere).xml"), te.clone()));
                    extra.push("Final Cut / Resolve and Premiere timelines".to_string());
                }
                live_edit = Some(te);
            }
        }
        let info = take_info(setup, report, &self.markers, self.tc_seconds, recorded, cfg, !timelines.is_empty(), chapters.is_some(), self.rescued.as_deref());

        // Projects for audio software and Resolve.
        let session = if cfg.output.daw_sessions || cfg.output.resolve_project {
            let marks: Vec<(f64, String)> = self.markers.iter().map(|m| (m.at as f64 / 1e9, m.name.clone())).collect();
            let mut session = super::sessions::Session::from_folder(&self.folder, &marks, cfg.output.timecode.then_some(self.tc_seconds), fps).ok();
            // (The program in more than one file, or in one that started
            // late: each where it starts.)
            let program: Vec<&ExportFile> = self.export_files.iter().filter(|f| f.source.is_none() && !f.clean && written.contains(&f.path)).collect();
            if let Some(s) = session.as_mut().filter(|_| program.len() > 1 || program.first().is_some_and(|f| f.start > 0)) {
                let secs = |t: Ns| t as f64 / NS_PER_SEC as f64;
                s.video = program.iter().map(|f| (f.path.file_name().unwrap_or_default().to_string_lossy().to_string(), secs(f.start), secs(f.length.unwrap_or(t1 - t0) - f.start))).collect();
            }
            session
        } else {
            None
        };
        if let Some(s) = &session {
            if cfg.output.daw_sessions {
                files.push((format!("{take_name}.rpp"), s.reaper()));
                extra.push("REAPER and Studio Pro / Bitwig / Cubase sessions".to_string());
            }
            if cfg.output.resolve_project {
                extra.push("the file the DaVinci Resolve script reads".to_string());
            }
        }
        let videos: Vec<String> = self.export_files.iter().filter(|f| written.contains(&f.path)).filter_map(|f| f.path.file_name().map(|n| n.to_string_lossy().to_string())).collect();

        let have_mix = session.as_ref().is_some_and(|s| s.tracks.iter().any(|t| t.file == "Mix.wav"));
        let resolve_edit = live_edit.as_ref().map(|te| super::sessions::ResolveEdit::from_export(te, have_mix)).unwrap_or_default();

        let session = session.map(Arc::new);
        // Every note but Take.txt, for the copy of the take in `dir`.
        let notes_for = |dir: &std::path::Path| -> Vec<(String, Note)> {
            let mut notes: Vec<(String, Note)> = files.iter().map(|(name, text)| (name.clone(), Note::Text(text.clone()))).collect();
            for (name, te) in &timelines {
                // Point the timeline at the files next to it.
                let mut te = te.clone();
                for f in &mut te.files {
                    if let Some(n) = f.path.file_name() {
                        f.path = dir.join(n);
                    }
                }
                notes.push((name.clone(), Note::Text(if name.ends_with(".fcpxml") { export::fcpxml(&te) } else { export::premiere_xml(&te) })));
            }
            if let Some(s) = &session {
                if cfg.output.daw_sessions {
                    notes.push((format!("{take_name}.dawproject"), Note::Dawproject(s.clone())));
                }
                if cfg.output.resolve_project {
                    let timeline = timelines.iter().find(|t| t.0.ends_with(".fcpxml")).map(|t| t.0.as_str());
                    notes.push((format!("{take_name} (Resolve).lua"), Note::Text(s.resolve_lua(dir, &videos, timeline, canvas, &resolve_edit))));
                }
            }
            notes
        };
        let mut notes = notes_for(&self.folder);
        notes.extend(self.main_stopped.as_ref().map(|m| self.copy_note(m)));
        let mut unwritten = write_notes(&self.folder, &notes);
        // Take.txt last: it says the take is finished, so not while any
        // of the rest is missing, or a file still needs mending.
        let unmended = self.drives.unmended().iter().any(|p| p.starts_with(&self.folder));
        if unwritten.is_empty() && !unmended {
            write_note(&self.folder, "Take.txt", &mut unwritten, |p| put_text(p, &info));
        }
        // (Where the next start looks again for it.)
        let set_to = if self.on_backup() { "backup folder" } else { "recording folder" };
        if !unwritten.is_empty() {
            extra.clear();
            problems.push(format!("The recording's notes ({}) couldn't be written: is the drive full? Free up some space, then open Cutaway again with the same {set_to}: it writes them, and mends any file that needs it", unwritten.join(", ")));
        } else if unmended {
            problems.push(format!("A file couldn't be repaired yet: is the drive full? Free up some space, then open Cutaway again with the same {set_to}: it mends the file"));
        }
        // The Resolve script starts at the latest take.
        if let Some(dir) = crate::config::default_config_path().parent().filter(|_| self.note_latest) {
            let _ = std::fs::write(super::sessions::last_take_file(dir), self.folder.to_string_lossy().as_bytes());
        }
        // The backup copy is only complete once every file arrived there.
        let to_mend = self.backup_to_mend().is_some();
        if let Some(b) = &self.backup {
            let sizes: Vec<(PathBuf, u64)> = report.files.iter().filter_map(|(p, size)| Some((p.strip_prefix(&self.folder).ok()?.to_path_buf(), *size))).collect();
            // (Every one that stopped, also when its main file isn't listed.)
            let short: Vec<PathBuf> = self.drives.short_backups().iter().filter_map(|p| Some(p.strip_prefix(&self.folder).ok()?.to_path_buf())).collect();
            let (dir, main, notes) = (b.clone(), self.folder.clone(), notes_for(b));
            // (With a limit: this drive may have stopped answering.)
            let missing = self.drives.ask(true, move || {
                // The right size isn't enough: one whose writing stopped is short.
                let whole = |rel: &PathBuf, size: u64| std::fs::metadata(dir.join(rel)).is_ok_and(|m| m.len() == size);
                let mut missing: Vec<String> = short.iter().chain(sizes.iter().filter(|(rel, size)| !short.contains(rel) && !whole(rel, *size)).map(|f| &f.0)).map(|rel| rel.to_string_lossy().to_string()).collect();
                missing.extend(write_notes(&dir, &notes));
                if !to_mend && !put_text(&dir.join("Take.txt"), &info) {
                    // (Left as it is, even empty: the take is finished, so
                    // the next start mustn't "rescue" this copy.)
                    missing.push("Take.txt".into());
                }
                if !missing.is_empty() {
                    put_text(&dir.join("BACKUP INCOMPLETE.txt"), &format!("These files didn't fully reach the backup drive:\n{}\n\nThe main recording is in {}.\n", missing.join("\n"), main.display()));
                }
                missing
            });
            match missing {
                None => problems.push(format!("The backup drive stopped answering, so the backup copy in {} isn't complete", b.display())),
                Some(m) if m.is_empty() => extra.push(format!("backup in {}", b.display())),
                Some(_) if to_mend => problems.push(format!("A file on the backup drive couldn't be repaired yet: is that drive full? It may go further than the one here. Free up some space there, then open Cutaway again: it mends the file, in {}", b.display())),
                Some(m) => problems.push(format!("The backup copy didn't finish: {} of the files didn't fully reach {} (see BACKUP INCOMPLETE.txt there)", m.len(), b.display())),
            }
        }
        (extra, problems, unwritten.is_empty() && !unmended)
    }

    /// The backup's folder, when a file there that carried on alone, so may
    /// go further than the main one, is still to be mended: it's left for the
    /// next start.
    fn backup_to_mend(&self) -> Option<PathBuf> {
        let b = self.backup.clone().filter(|_| self.drives.main_stopped().is_some())?;
        // (Not one whose backup had stopped first: the main file has more.)
        let short = self.drives.short_backups();
        let ahead = |p: &PathBuf| p.strip_prefix(&b).is_ok_and(|rel| !short.contains(&self.folder.join(rel)));
        self.drives.unmended().iter().any(ahead).then_some(b)
    }

    /// The note for whichever copy of the take `folder` is, once the main
    /// drive stopped.
    fn copy_note(&self, m: &MainStopped) -> (String, Note) {
        let at = fmt_duration(Duration::from_nanos(m.at.max(0) as u64));
        let why = if m.why.is_empty() { String::new() } else { format!(" ({})", m.why) };
        if self.folder == m.backup {
            let what = if self.whole { "everything that was recorded" } else { "the most of the recording" };
            let end = if self.drives.both_stopped() { ", until this drive stopped too" } else { "" };
            let mut text = format!("This folder has {what}.\n\nThe main recording drive stopped {at} into it{why}. From there on it was saved only here, on the backup drive{end}.\nThe files in {} stop about there: use the ones in this folder.\n", m.main.display());
            if !self.further.is_empty() {
                text += &format!("\nThese files go further in {} than here:\n{}\n", m.main.display(), self.further.join("\n"));
            }
            if let Some(e) = self.earlier_extras(m) {
                text += &format!("\n{e}\n");
            }
            (FULL_COPY_NOTE.into(), Note::Text(text))
        } else {
            (MAIN_COPY_NOTE.into(), Note::Text(format!("The files in this folder stop about {at} into the recording, when this drive stopped{why}.\nFrom there on it was saved only on the backup drive. Use the copy in {}\n", m.backup.display())))
        }
    }

    /// Clips and guests' own recordings have one copy, where the recording
    /// was going at the time: what to say about those from before the main
    /// drive stopped, if there are any.
    fn earlier_extras(&self, m: &MainStopped) -> Option<String> {
        let kept = |sub: &str| {
            let dir = m.main.join(sub);
            self.drives.ask(false, move || dir.is_dir()).unwrap_or(false)
        };
        // (Its drive may be gone, so not only by looking there.)
        let clips = self.markers.iter().any(|k| k.clip && k.at < m.at) || kept("Clips");
        let guests = super::guests::started_hub().is_some_and(|h| h.has_backups_in(&m.main)) || kept("Guests");
        let what = match (clips, guests) {
            (true, true) => "Clips and guests' own recordings",
            (true, false) => "Clips",
            (false, true) => "Guests' own recordings",
            (false, false) => return None,
        };
        Some(format!("{what} from before that are only in {}", m.main.display()))
    }

    /// The main drive stopped part way. The copy that goes furthest becomes
    /// the take: its folder and files are what the report, the timelines, the
    /// podcast and the uploads use. What to say about it, and whether that's
    /// the backup (so the main folder is left behind).
    fn use_best_copy(&mut self, report: &mut recorder::TakeReport, m: MainStopped) -> Option<(String, bool)> {
        let ended = self.drives.ended();
        let main: f64 = ended.iter().filter_map(|e| e.main).sum();
        let copy: f64 = ended.iter().filter_map(|e| e.copy).sum();
        let silent = self.drives.backup_silent();
        // (As long as each other: the main drive only if it just filled up.)
        let use_backup = !silent && (copy > main + 0.5 || (self.drives.main_lost() && copy > main - 0.5));
        let (home, other) = if use_backup { (&m.backup, &m.main) } else { (&m.main, &m.backup) };
        let mut files = Vec::new();
        let mut further = Vec::new();
        let (unmended, short) = (self.drives.unmended(), self.drives.short_backups());
        for e in &ended {
            let Ok(rel) = e.path.strip_prefix(&m.main) else { continue };
            let (here, there) = if use_backup { (e.copy, e.main) } else { (e.main, e.copy) };
            if here.is_some() {
                let p = home.join(rel);
                let size = self.drives.ask(use_backup, { let p = p.clone(); move || std::fs::metadata(p).map(|m| m.len()).unwrap_or(0) }).unwrap_or(0);
                files.push((p, size));
            }
            // (One that can't be put right yet doesn't say how far it goes:
            // further, if it's the one that carried on, or the one here
            // can't be used at all.)
            let lost = here.is_none() && !unmended.contains(&home.join(rel));
            // (The one here carried on alone and waits to be put right: it's
            // the longer one, however far the other goes.)
            let waits_here = unmended.contains(&home.join(rel)) && short.contains(&e.path) != use_backup;
            let to_mend = there.is_none() && unmended.contains(&other.join(rel)) && (lost || short.contains(&e.path) == use_backup);
            if (!waits_here && (there.unwrap_or(0.0) > here.unwrap_or(0.0) + 2.0 || (there.is_some() && here.is_none()))) || to_mend {
                further.push(format!("{}{}", rel.display(), if to_mend { " (still to be repaired: open Cutaway again once that drive has some space)" } else { "" }));
            }
        }
        // (A file that stopped before the recording did isn't all there,
        // whichever copy is used.)
        self.whole = use_backup && !self.drives.both_stopped() && further.is_empty() && ended.iter().all(|e| e.copy.is_some()) && short.is_empty() && self.drives.stopped_files().is_empty();
        if !further.is_empty() {
            report.problems.insert(0, format!("Some files go further in {}: {}", other.display(), further.join(", ")));
        }
        let at = fmt_duration(Duration::from_nanos(m.at.max(0) as u64));
        let stopped = format!("The main recording drive stopped {at} into the recording ({})", m.why);
        let said = if use_backup && self.drives.both_stopped() {
            format!("{stopped}. The backup drive carried on until it stopped too. The most of it is on the backup drive, in {}", home.display())
        } else if use_backup {
            // (An encoder may have left a hole, which is in both copies.)
            let what = if self.whole { "Everything that was recorded" } else { "Most of the recording" };
            format!("{stopped}, and the backup drive carried on. {what} is on the backup drive, in {}", home.display())
        } else if silent {
            format!("{stopped}, and then the backup drive stopped answering. The recording up to there is in {}. If the backup drive has more, connect it and open Cutaway again: it's put right", home.display())
        } else if self.drives.both_stopped() || copy < main - 0.5 {
            format!("{stopped}, and the backup drive stopped too. What was recorded is in {}", home.display())
        } else {
            format!("The main recording drive filled up as the recording ended ({}). Its files were repaired and nothing was lost", m.why)
        };
        for f in &mut self.export_files {
            if let Ok(rel) = f.path.strip_prefix(&m.main) {
                f.path = home.join(rel);
            }
        }
        let extras = if use_backup { self.earlier_extras(&m) } else { None };
        let said = match extras {
            Some(e) => format!("{said}. {e}"),
            None => said,
        };
        self.further = further;
        (report.folder, report.files) = (home.clone(), files);
        report.podcast_pending = false; // (asked again below, in this folder)
        self.folder = home.clone();
        self.backup = (!use_backup).then(|| m.backup.clone());
        self.main_stopped = use_backup.then_some(m);
        Some((said, use_backup))
    }

    /// What the main drive has of a take that carried on in the backup: said
    /// there as far as that drive still takes it, so nobody edits it by
    /// mistake. A file there that's still to be mended leaves it unfinished
    /// (true), so the next start does that, and writes the rest of this.
    fn note_main_copy(&self, cfg: &crate::config::Config, report: &recorder::TakeReport, setup: &str, recorded: chrono::DateTime<chrono::Local>) -> bool {
        let Some(m) = &self.main_stopped else { return false };
        let to_mend = self.drives.unmended().iter().any(|p| p.starts_with(&m.main));
        let mut here = recorder::TakeReport { folder: m.main.clone(), duration: Duration::from_nanos(m.at.max(0) as u64).min(report.duration), ..Default::default() };
        here.problems.push(format!("The main recording drive stopped, {NOT_WHOLE} {}", m.backup.display()));
        let played: Vec<PathBuf> = self.drives.ended().iter().filter(|e| e.main.is_some()).map(|e| e.path.clone()).collect();
        let mut cfg = cfg.clone();
        (cfg.podcast.enabled, cfg.captions.transcript) = (false, false);
        let markers: Vec<Marker> = self.markers.iter().filter(|k| k.at <= m.at).cloned().collect();
        let (setup, tc) = (setup.to_string(), self.tc_seconds);
        let (name, note) = SideFiles { folder: m.main.clone(), ..self.bare() }.copy_note(m);
        let dir = m.main.clone();
        self.drives.ask(false, move || {
            here.files = played.into_iter().filter_map(|p| std::fs::metadata(&p).ok().map(|m| (p, m.len()))).collect();
            note.write(&dir.join(name));
            if to_mend {
                return;
            }
            // (Left even if it's cut short: this copy isn't one to rescue.)
            put_text(&dir.join("Take.txt"), &take_info(&setup, &here, &markers, tc, recorded, &cfg, false, false, None));
        });
        to_mend
    }

    /// Stop had called the main copy the one to use, and now this one (the
    /// backup's) is: what was said about the two is put right on both drives.
    fn main_gives_way(&self, m: &MainStopped) {
        let _ = std::fs::remove_file(m.backup.join("BACKUP INCOMPLETE.txt"));
        let (name, note) = SideFiles { folder: m.main.clone(), ..self.bare() }.copy_note(m);
        note.write(&m.main.join(name));
        // (Added at the end: on a full drive, writing it all again could lose
        // what's there.)
        use std::io::Write;
        let more = format!("\nProblems:\n  The main recording drive stopped, {NOT_WHOLE} {}\n", m.backup.display());
        let _ = std::fs::OpenOptions::new().append(true).open(m.main.join("Take.txt")).and_then(|mut f| f.write_all(more.as_bytes()));
    }

    /// Nothing but the drives (for the parts that need no more).
    fn bare(&self) -> SideFiles {
        SideFiles { folder: PathBuf::new(), backup: None, first_scene: String::new(), first_angle: None, markers: Vec::new(), export_files: Vec::new(), tc_seconds: 0.0, on_air: Vec::new(), rescued: None, note_latest: false, drives: self.drives.clone(), main_stopped: None, whole: false, further: Vec::new() }
    }
}

/// The entry for close-up `s`, saved as a crop, in the timelines: the
/// wide camera's file (the newest, still going, or about to go on in
/// another: see `parts::waits`) from `start` (from the start of the take),
/// with the shot it has now. None when it isn't a crop, or there's no such
/// file.
fn crop_file(s: &super::SourceHandle, files: &[ExportFile], start: Ns) -> Option<(ExportFile, Arc<super::ptz::VirtualPtz>)> {
    let wide = s.crop_of?;
    let virt = s.input.ptz().and_then(|p| p.virt.clone())?;
    let of_wide = |f: &&ExportFile| f.source == Some(wide as usize) && f.crop.is_none();
    let file = files.iter().rev().filter(of_wide).find(|f| f.length.is_none()).or_else(|| files.iter().rev().find(of_wide))?;
    let first = super::ptz::shot_fraction(virt.position(), (file.width, file.height), s.size);
    let crop = export::Crop { of: wide as usize, size: s.size, keys: vec![(start, first)] };
    Some((ExportFile { name: s.name.clone(), has_audio: false, source: Some(s.uid as usize), length: None, clean: false, start: start.max(file.start), crop: Some(crop), ..file.clone() }, virt))
}

/// Notes a crop's shot as it moves: in the take (for Stop) and its journal
/// (for a rescue).
/// `since`: when (host time) `first` was noted.
fn shot_log(uid: u64, t0: Ns, since: Ns, first: [f32; 4], keys: Arc<Mutex<Vec<(Ns, [f32; 4])>>>, journal: Option<Arc<super::journal::Journal>>) -> super::ptz::ShotLog {
    super::ptz::ShotLog::new(
        since,
        first,
        Box::new(move |at, rect| {
            let at = (at - t0).max(0);
            keys.lock_ok().push((at, rect));
            if let Some(j) = &journal {
                j.add(&super::journal::Entry::Shot { source: uid as usize, at, rect });
            }
        }),
    )
}

/// The take's entries with every crop's shots filled in.
fn with_shots(files: &[ExportFile], crops: &[recorder::CropLog]) -> Vec<ExportFile> {
    let mut files: Vec<ExportFile> = files.iter().filter(|f| !super::parts::waits(f, files)).cloned().collect();
    for f in &mut files {
        let Some(c) = f.crop.as_mut() else { continue };
        if let Some((_, _, keys)) = crops.iter().find(|k| Some(k.0 as usize) == f.source) {
            let mut all = keys.lock_ok().clone();
            all.sort_by_key(|k| k.0);
            // Its first shot where its file starts, then every move after.
            let first = c.keys.first().copied();
            c.keys = all;
            if let Some(first) = first {
                if c.keys.first().is_none_or(|k| k.0 > first.0) {
                    c.keys.insert(0, first);
                }
            }
        }
    }
    files
}

/// A file as the journal keeps it: by its name in the take folder (the
/// take may be rescued from its backup copy, or after it's moved).
pub(crate) fn journal_file(f: &ExportFile) -> ExportFile {
    let mut f = f.clone();
    if let Some(n) = f.path.file_name() {
        f.path = PathBuf::from(n);
    }
    f
}

/// A rescued take's side files from its journal: the same Switches.csv,
/// timelines, Resolve take file, chapters and markers a normal Stop
/// writes, as far as the files go. `files` are the media files that were
/// repaired (and their sizes), `length` how long the take is now,
/// `repair` what was done to each file. False when a note couldn't be
/// written (the journal is needed again).
///
/// `full_copy`: where all of the take is, when `dir` is only what the main
/// drive had when it stopped.
pub(crate) fn rebuild_from_journal(dir: &std::path::Path, r: &super::journal::Replay, full_copy: Option<&std::path::Path>, files: Vec<(PathBuf, u64)>, length: Duration, repair: Vec<String>, drives: Arc<Drives>) -> bool {
    let s = &r.start;
    let mut cfg = crate::config::Config::default();
    cfg.output = s.output.clone();
    // Made after Stop, so not for a rescued take.
    cfg.podcast.enabled = false;
    cfg.captions.transcript = false;
    let fps = s.fps.max(1);
    let t0 = s.t0;
    let t1 = t0 + length.as_nanos().min(i64::MAX as u128) as Ns;
    let wall = chrono::DateTime::parse_from_rfc3339(&s.wall).map(|w| w.with_timezone(&chrono::Local)).unwrap_or_else(|_| chrono::Local::now());
    let export_files = r.files.iter().map(|f| ExportFile { path: dir.join(&f.path), ..f.clone() }).collect();
    let mut report = recorder::TakeReport { folder: dir.to_path_buf(), files, duration: length, recorded_at: Some(wall), ..Default::default() };
    // The main drive stopped before the crash (so this is what it had, or
    // the backup, with all of it).
    let main_stopped = match full_copy {
        Some(full) => {
            report.problems.push(format!("The main recording drive stopped, {NOT_WHOLE} {}", full.display()));
            let known = r.main_stopped.clone();
            Some(MainStopped { at: known.as_ref().map_or(t1 - t0, |m| m.at), why: known.map(|m| m.why).unwrap_or_default(), main: dir.to_path_buf(), backup: full.to_path_buf() })
        }
        None => r.main_stopped.clone().filter(|m| m.main != dir).map(|m| MainStopped { backup: dir.to_path_buf(), ..m }),
    };
    // (Saved as usual, with the main copy as the recording: this one had
    // files that had to wait to be mended, or its drive wasn't answering.)
    let chosen = |m: &MainStopped| m.backup == dir && std::fs::read_to_string(m.main.join("Take.txt")).is_ok_and(|t| !t.contains(NOT_WHOLE));
    let (mut further, mut takes_over) = (Vec::new(), false);
    let main_stopped = match main_stopped {
        Some(m) if chosen(&m) => {
            // It is the one to use after all when it goes further, now that
            // its files are mended.
            let there: Vec<(PathBuf, f64)> = crate::recovery::media_in(&m.main).into_iter().map(|p| { let s = plays(&p); (p, s) }).collect();
            takes_over = report.files.iter().map(|f| plays(&f.0)).sum::<f64>() > there.iter().map(|f| f.1).sum::<f64>() + 0.5;
            if takes_over {
                let rel = |p: &PathBuf| p.strip_prefix(&m.main).ok().map(|r| r.to_path_buf());
                further = there.iter().filter_map(|(p, s)| rel(p).filter(|r| *s > plays(&dir.join(r)) + 2.0)).map(|r| r.display().to_string()).collect();
                Some(m)
            } else {
                report.problems.push(format!("This is the backup copy: the recording to use is in {}. Some files may go further here", m.main.display()));
                None
            }
        }
        m => m,
    };
    // The same switches Stop takes (those showing in the program by the end).
    let events: Vec<switcher::SwitchEvent> = r.events.iter().filter(|e| e.at >= t0 + VIDEO_LATENCY && e.at <= t1 + VIDEO_LATENCY).cloned().collect();
    let side = SideFiles {
        folder: dir.to_path_buf(),
        backup: None,
        first_scene: s.first_scene.clone(),
        first_angle: s.first_angle,
        markers: r.markers.clone(),
        export_files,
        tc_seconds: s.tc_seconds,
        on_air: Vec::new(),
        rescued: Some(repair),
        note_latest: false,
        drives,
        main_stopped,
        whole: false,
        further,
    };
    let noted = side.write(&cfg, &report, &s.setup, &events, t0, t1, wall, fps, s.canvas, None, None).2;
    if let (true, true, Some(m)) = (takes_over, noted, &side.main_stopped) {
        side.main_gives_way(m);
    }
    noted
}

/// How long a recording's file plays, in seconds (0: it doesn't).
fn plays(p: &std::path::Path) -> f64 {
    if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav")) {
        crate::media::wav::WavReader::open(p).map_or(0.0, |r| r.frames as f64 / r.rate.max(1) as f64)
    } else {
        crate::media::mp4::duration_secs(p).unwrap_or(0.0)
    }
}

pub(crate) fn timecode(ns: u64, fps: u32) -> String {
    let total_frames = ns as u128 * fps as u128 / 1_000_000_000;
    let fps = fps.max(1) as u128;
    let f = total_frames % fps;
    let s = total_frames / fps;
    format!("{:02}:{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60, f)
}

/// Edit decision list of every switch, relative to the start of the files.
/// Switches show up in the program `VIDEO_LATENCY` after the button press.
/// A name for a quoted CSV field: one line, no double quotes, and never
/// read as a formula when opened in a spreadsheet (a scene called
/// "=HYPERLINK(…)" stays text: a ' goes in front, as spreadsheets expect).
fn csv_text(name: &str) -> String {
    let t = crate::util::one_line(name).replace('"', "'");
    if t.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{t}")
    } else {
        t
    }
}

fn switch_log(t0: Ns, fps: u32, first_scene: &str, events: &[switcher::SwitchEvent]) -> String {
    let mut s = String::from("timecode,seconds,scene,transition,duration_ms\n");
    s += &format!("{},0.000,\"{}\",start,0\n", timecode(0, fps), csv_text(first_scene));
    for e in events {
        let ns = (e.at - VIDEO_LATENCY - t0).max(0) as u64;
        let mode = e.mode.name();
        let dur = if e.mode == TransitionMode::Cut { 0 } else { e.duration_ms };
        s += &format!("{},{:.3},\"{}\",{mode},{dur}\n", timecode(ns, fps), ns as f64 / 1e9, csv_text(&e.scene));
    }
    s
}

/// Each graphic shown in the take: how often, for how long, and when
/// (timed from the start of the files), for sponsors and the edit.
fn graphics_log(t0: Ns, fps: u32, on_air: &[super::graphics::OnAir]) -> String {
    let mut s = String::from("graphic,times_shown,seconds_on_screen,on_screen_at\n");
    for o in on_air {
        let at: Vec<String> = o.showings.iter().map(|(a, b)| format!("{} - {}", timecode((a - t0).max(0) as u64, fps), timecode((b - t0).max(0) as u64, fps))).collect();
        s += &format!("\"{}\",{},{:.1},\"{}\"\n", csv_text(&o.name), o.showings.len(), o.seconds(), at.join("; "));
    }
    s
}

#[allow(clippy::too_many_arguments)]
/// The `Instant` of a moment on the media clock (now or earlier; a moment
/// still ahead is fine too).
fn instant_at(t: Ns) -> Instant {
    let (now, now_ns) = (Instant::now(), clock::now());
    let ago = now_ns - t;
    if ago >= 0 {
        now.checked_sub(Duration::from_nanos(ago as u64)).unwrap_or(now)
    } else {
        now + Duration::from_nanos(ago.unsigned_abs())
    }
}

#[allow(clippy::too_many_arguments)]
fn take_info(setup: &str, report: &recorder::TakeReport, markers: &[Marker], tc_seconds: f64, recorded: chrono::DateTime<chrono::Local>, cfg: &crate::config::Config, timelines: bool, chapters: bool, rescued: Option<&[String]>) -> String {
    let timecode_on = cfg.output.timecode;
    let head = if rescued.is_some() { "Cutaway recording (recovered)" } else { "Cutaway recording" };
    let mut s = format!("{head}\nRecorded: {}\nLength: {}\n", recorded.format("%Y-%m-%d %H:%M"), fmt_duration(report.duration));
    if rescued.is_some() {
        s += "\nThis recording wasn't stopped normally (Cutaway closed, or the computer stopped, while recording).\n\
              Its files were repaired and play up to about the last second that was written. The switches\n\
              and markers were saved as the recording went, so its timelines, chapters and markers are here too.\n";
    }
    if timecode_on {
        let t = tc_seconds as u64;
        s += &format!("Timecode at start: {:02}:{:02}:{:02} (time of day)\n", t / 3600, (t / 60) % 60, t % 60);
    }
    s += &format!("\n{setup}\nFiles:\n");
    for (f, size) in &report.files {
        let name = f.strip_prefix(&report.folder).map(|r| r.to_string_lossy().to_string()).unwrap_or_else(|_| f.file_name().unwrap_or_default().to_string_lossy().to_string());
        s += &format!("  {name}  ({})\n", human_size(*size));
    }
    s += "  Switches.csv  (every scene change, timed from the start of the files)\n";
    if cfg.output.input_tracks {
        let how = if cfg.output.input_tracks_post_fader { "as heard in the mix" } else { "before the fader" };
        s += &format!("  Program: track 1 is the mix; then each input on its own track ({how})\n");
    }
    if cfg.podcast.enabled {
        s += "  (Podcast).m4a  (made from Mix.wav after the recording: levelled, with the markers as chapters)\n";
    }
    if cfg.captions.enabled && cfg.captions.transcript {
        s += "  Transcript.txt, Captions.srt, Captions.vtt  (from live captions; import the .srt into an editor or YouTube)\n";
    }
    if timelines {
        s += "  .fcpxml  (open in Final Cut Pro or DaVinci Resolve: a multicam clip and the live edit)\n";
        s += "  (Premiere).xml  (File → Import in Premiere Pro: the live edit, every camera on its own track)\n";
    }
    if chapters {
        s += "  Chapters.txt  (markers as a YouTube chapter list; paste into the video description)\n";
    }
    // Clips apart from the markers: they aren't chapters (the Recordings
    // list reads the markers back for uploads).
    for (title, clips) in [("Markers", false), ("Clips", true)] {
        let listed: Vec<&Marker> = markers.iter().filter(|m| m.clip == clips).collect();
        if !listed.is_empty() {
            s += &format!("\n{title}:\n");
            for m in listed {
                s += &format!("  {}  {}  (on air: {})\n", fmt_duration(Duration::from_nanos(m.at as u64)), m.name, m.scene);
            }
        }
    }
    if let Some(lines) = rescued.filter(|l| !l.is_empty()) {
        s += "\nRepair:\n";
        for l in lines {
            s += &format!("{l}\n");
        }
    }
    if !report.problems.is_empty() {
        s += "\nProblems:\n";
        for p in &report.problems {
            s += &format!("  {p}\n");
        }
    }
    // (Named for when it starts: a camera that came later, or a file that
    // carries on from another.)
    let later = report.files.iter().any(|(f, _)| f.file_name().is_some_and(|n| n.to_string_lossy().contains(" (from ")));
    s += if later { "\nAll files start at the same instant, but for those with \"from\" and a time in their name" } else { "\nAll files start at the same instant" };
    s += ", so they line up when placed at 00:00 on an editing timeline";
    s += if timecode_on { " (or sync them by timecode).\n" } else { ".\n" };
    s
}

/// Rename the marker at `at`; false when there's none.
fn rename_marker_in(markers: &mut [Marker], at: Ns, name: &str) -> bool {
    markers.iter_mut().find(|m| m.at == at).map(|m| m.name = name.to_string()).is_some()
}

/// Take out the marker at `at`; false when there's none.
fn remove_marker_in(markers: &mut Vec<Marker>, at: Ns) -> bool {
    let before = markers.len();
    markers.retain(|m| m.at != at);
    markers.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_sound_in_words() {
        assert_eq!(lost_sound("Mic", 0), None);
        assert_eq!(lost_sound("Mic", 300_000_000).unwrap(), "Mic: 0.3 s of sound didn't reach its WAV in time because the drive couldn't keep up, so it's silent there");
        assert!(lost_sound("Mix", 125 * NS_PER_SEC).unwrap().contains("2 min 5 s"));
    }

    #[test]
    fn csv_names_are_never_formulas() {
        assert_eq!(csv_text("=HYPERLINK(\"http://x\")"), "'=HYPERLINK('http://x')");
        assert_eq!(csv_text("+1"), "'+1");
        assert_eq!(csv_text("@sum"), "'@sum");
        assert_eq!(csv_text("Two shot\nnext"), "Two shot next");
        assert_eq!(csv_text("Wide"), "Wide");
    }

    #[test]
    fn timecodes() {
        assert_eq!(timecode(0, 30), "00:00:00:00");
        assert_eq!(timecode(1_500_000_000, 30), "00:00:01:15");
        assert_eq!(timecode(3_661_000_000_000, 25), "01:01:01:00");
    }

    /// The REC clock's zero is the files' first frame: a take whose first
    /// frame was 2 s ago reads 2 s, whenever the encoders finished opening.
    #[test]
    fn rec_clock_counts_from_the_first_frame() {
        let ago = instant_at(clock::now() - 2 * NS_PER_SEC).elapsed().as_secs_f64();
        assert!((ago - 2.0).abs() < 0.05, "{ago}");
        let ahead = instant_at(clock::now() + NS_PER_SEC / 2);
        assert_eq!(ahead.elapsed(), Duration::ZERO, "not started yet: 0, not negative");
    }

    #[test]
    fn notes_say_when_the_take_started() {
        use chrono::TimeZone;
        let at = chrono::Local.with_ymd_and_hms(2026, 10, 20, 23, 50, 0).single().unwrap();
        let report = recorder::TakeReport { duration: Duration::from_secs(1800), ..Default::default() };
        let cfg = crate::config::Config::default();
        let clip = Marker { at: 0, name: "Clip 1".into(), scene: "Wide".into(), clip: true };
        let s = take_info("", &report, std::slice::from_ref(&clip), 0.0, at, &cfg, false, false, None);
        assert!(s.contains("Recorded: 2026-10-20 23:50"), "{s}");
        assert!(!s.contains("Chapters.txt") && s.contains("Clip 1"), "the clip is listed, but there are no chapters");
        // Clips are listed apart from the markers (they aren't chapters).
        let news = Marker { at: 120 * NS_PER_SEC, name: "News".into(), scene: "Wide".into(), clip: false };
        let s = take_info("", &report, &[clip, news], 0.0, at, &cfg, false, false, None);
        let (markers, clips) = s.split_once("\nClips:\n").expect("a Clips section");
        assert!(markers.contains("\nMarkers:\n  00:02:00  News") && !markers.contains("Clip 1"), "{s}");
        assert!(clips.starts_with("  00:00:00  Clip 1"), "{s}");
        // Not every file starts with the recording: it says which don't.
        assert!(s.contains("\nAll files start at the same instant, so they line up"), "{s}");
        let files = vec![("Program.mp4".into(), 1), ("Program (from 00-12-03).mp4".into(), 1)];
        let s = take_info("", &recorder::TakeReport { files, ..Default::default() }, &[], 0.0, at, &cfg, false, false, None);
        assert!(s.contains("\nAll files start at the same instant, but for those with \"from\" and a time in their name, so they line up"), "{s}");
    }

    /// A take rescued from its journal gets the same side files a normal
    /// Stop writes: switch log, chapters, markers, timelines, Resolve file.
    #[test]
    fn a_journal_rebuilds_what_stop_writes() {
        use super::super::journal::{self, Entry, Journal};
        let root = std::env::temp_dir().join(format!("cutaway-journal-take-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let name = "Show_2026-11-01_20-04-12";
        let (a, b) = (root.join("stopped").join(name), root.join("rescued").join(name));
        let mut cfg = crate::config::Config::default();
        cfg.output.export_timelines = true;
        cfg.output.resolve_project = true;
        cfg.output.timecode = true;
        cfg.podcast.enabled = false;
        let t0: Ns = 1_000 * NS_PER_SEC;
        let length = Duration::from_secs(120);
        let t1 = t0 + 120 * NS_PER_SEC;
        let wall = chrono::DateTime::parse_from_rfc3339("2026-11-01T20:04:12+01:00").unwrap().with_timezone(&chrono::Local);
        let file = |dir: &std::path::Path, f: &str, source| ExportFile { path: dir.join(f), name: f.trim_end_matches(".mp4").into(), width: 1920, height: 1080, fps: 30, has_audio: true, source, tc_frame: Some(72_252 * 30), length: None, clean: false, start: 0, crop: None };
        let files_of = |dir: &std::path::Path| vec![file(dir, "Program.mp4", None), file(dir, "ISO_01_Wide.mp4", Some(7)), file(dir, "ISO_02_Host.mp4", Some(9))];
        let sw = |s: i64, scene: &str, angle| switcher::SwitchEvent { at: t0 + VIDEO_LATENCY + s * NS_PER_SEC, scene: scene.into(), mode: TransitionMode::Cut, duration_ms: 0, angle };
        let events = vec![sw(20, "Host", Some(9)), sw(45, "Both", None), sw(80, "Wide", Some(7))];
        let mk = |s: i64, n: &str| Marker { at: s * NS_PER_SEC, name: n.into(), scene: "Wide".into(), clip: false };
        let markers = vec![mk(0, "Welcome"), mk(30, "News"), mk(70, "Guest")];
        let mut cut = files_of(&a);
        cut[2].length = Some(100 * NS_PER_SEC); // Host left the show
        for d in [&a, &b] {
            std::fs::create_dir_all(d).unwrap();
            for f in files_of(d) {
                std::fs::write(&f.path, b"x").unwrap();
            }
        }
        let report_of = |dir: &std::path::Path| recorder::TakeReport { folder: dir.to_path_buf(), files: files_of(dir).iter().map(|f| (f.path.clone(), 1)).collect(), duration: length, recorded_at: Some(wall), ..Default::default() };
        // A normal Stop.
        let side = SideFiles { folder: a.clone(), backup: None, first_scene: "Wide".into(), first_angle: Some(7), markers: markers.clone(), export_files: cut, tc_seconds: 72_252.0, on_air: Vec::new(), rescued: None, note_latest: false, drives: Default::default(), main_stopped: None, whole: false, further: Vec::new() };
        side.write(&cfg, &report_of(&a), "Setup", &events, t0, t1, wall, 30, (1920, 1080), None, None);
        // The same take, from its journal (markers renamed and taken out on the way).
        let start = journal::Start {
            take: name.into(),
            t0,
            fps: 30,
            canvas: (1920, 1080),
            wall: wall.to_rfc3339(),
            tc_seconds: 72_252.0,
            first_scene: "Wide".into(),
            first_angle: Some(7),
            files: files_of(&b).iter().map(journal_file).collect(),
            setup: "Setup".into(),
            output: cfg.output.clone(),
        };
        let j = Journal::create(&[b.as_path()], start).unwrap();
        j.add(&Entry::Marker(mk(0, "Welcome")));
        j.add(&Entry::Switch(events[0].clone()));
        j.add(&Entry::Marker(mk(30, "Marker 2")));
        j.add(&Entry::Marker(mk(50, "Oops")));
        j.add(&Entry::Delete { at: 50 * NS_PER_SEC });
        j.add(&Entry::Switch(events[1].clone()));
        j.add(&Entry::Rename { at: 30 * NS_PER_SEC, name: "News".into() });
        j.add(&Entry::Marker(mk(70, "Guest")));
        j.add(&Entry::Switch(events[2].clone()));
        j.add(&Entry::Ends { source: 9, length: 100 * NS_PER_SEC });
        j.close();
        let replay = journal::read(&b).unwrap();
        assert!(rebuild_from_journal(&b, &replay, None, report_of(&b).files, length, vec!["  Program.mp4: recovered 120.0 s".into()], Default::default()));

        let read = |d: &std::path::Path, f: &str| std::fs::read_to_string(d.join(f)).unwrap_or_else(|_| panic!("{f} missing in {}", d.display()));
        for f in ["Switches.csv", "Chapters.txt"] {
            assert_eq!(read(&a, f), read(&b, f), "{f}");
        }
        assert!(read(&a, "Switches.csv").contains("\"Host\",cut"));
        let same_place = |t: String| t.replace("rescued", "stopped");
        for f in [format!("{name}.fcpxml"), format!("{name} (Premiere).xml"), format!("{name} (Resolve).lua")] {
            assert_eq!(read(&a, &f), same_place(read(&b, &f)), "{f}");
        }
        assert!(read(&b, &format!("{name} (Resolve).lua")).contains("\n  edit = {"));
        let (stopped, rescued) = (read(&a, "Take.txt"), read(&b, "Take.txt"));
        let markers_of = |t: &str| t[t.find("\nMarkers:").unwrap()..].split("\n\n").next().unwrap().to_string();
        assert_eq!(markers_of(&stopped), markers_of(&rescued));
        assert!(rescued.starts_with("Cutaway recording (recovered)\nRecorded: ") && rescued.contains("Length: ") && rescued.contains("Repair:\n  Program.mp4: recovered"), "{rescued}");
        assert!(rescued.contains("  ISO_01_Wide.mp4  ("), "the files are listed with their sizes: {rescued}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A note that can't be written (a full drive) is said, and the take isn't
    /// marked finished, so the next start's rescue writes it from the journal.
    #[test]
    fn a_note_that_fails_keeps_the_journal_and_is_said() {
        use super::super::journal::{self, Journal};
        let root = std::env::temp_dir().join(format!("cutaway-notes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (dir, backup) = (root.join("Show_2026-11-01_20-04-12"), root.join("backup"));
        for d in [&dir, &backup] {
            std::fs::create_dir_all(d).unwrap();
            // (Something in the way of one note stands in for a full drive.)
            std::fs::write(d.join("Program.mp4"), b"x").unwrap();
        }
        std::fs::create_dir_all(dir.join("Switches.csv")).unwrap();
        let mut cfg = crate::config::Config::default();
        cfg.podcast.enabled = false;
        let file = ExportFile { path: dir.join("Program.mp4"), name: "Program".into(), width: 1920, height: 1080, fps: 30, has_audio: true, source: None, tc_frame: None, length: None, clean: false, start: 0, crop: None };
        let wall = chrono::Local::now();
        let start = journal::Start { take: "Show".into(), t0: 0, fps: 30, canvas: (1920, 1080), wall: wall.to_rfc3339(), tc_seconds: 0.0, first_scene: "Wide".into(), first_angle: None, files: vec![journal_file(&file)], setup: String::new(), output: cfg.output.clone() };
        let j = Journal::create(&[dir.as_path()], start).unwrap();
        let report = recorder::TakeReport { folder: dir.clone(), files: vec![(dir.join("Program.mp4"), 1)], duration: Duration::from_secs(60), ..Default::default() };
        let side = SideFiles { folder: dir.clone(), backup: Some(backup.clone()), first_scene: "Wide".into(), first_angle: None, markers: Vec::new(), export_files: vec![file], tc_seconds: 0.0, on_air: Vec::new(), rescued: None, note_latest: false, drives: Default::default(), main_stopped: None, whole: false, further: Vec::new() };
        let write = || side.write(&cfg, &report, "", &[], 0, 60 * NS_PER_SEC, wall, 30, (1920, 1080), None, None);
        let (extra, problems, noted) = write();
        assert!(!noted && !extra.iter().any(|e| e.contains("timelines")), "{extra:?}");
        assert!(problems.len() == 1 && problems[0].contains("Switches.csv") && problems[0].contains("open Cutaway again"), "{problems:?}");
        assert!(!dir.join("Take.txt").exists() && backup.join("Take.txt").exists() && !backup.join("BACKUP INCOMPLETE.txt").exists());
        j.close();
        // The next start: still no room, so it stays as it was...
        let rescue = || crate::recovery::find_unfinished(&root, crate::recovery::Care::Holding).iter().map(|t| crate::recovery::repair(t, |_, _| {})).collect::<Vec<_>>();
        // (The stand-in file is no video, so nothing is listed as recovered.)
        assert_eq!(rescue(), vec![false]);
        assert!(dir.join(journal::FILE).exists() && !dir.join("Take.txt").exists());
        // ...then there is.
        std::fs::remove_dir_all(dir.join("Switches.csv")).unwrap();
        assert_eq!(rescue(), vec![true]);
        assert!(dir.join("Switches.csv").is_file() && dir.join("Take.txt").exists() && !dir.join(journal::FILE).exists());
        // A backup that stopped is said even at the right size.
        side.drives.backup_short(&dir.join("Program.mp4"));
        let (_, problems, noted) = write();
        assert!(noted && problems.len() == 1 && problems[0].contains("backup copy didn't finish"), "{problems:?}");
        assert!(std::fs::read_to_string(backup.join("BACKUP INCOMPLETE.txt")).unwrap().contains("Program.mp4"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A take of two minutes with a backup, in folders of its own: the main
    /// one, the backup one, what Stop knows about it, and its journal.
    struct Kit {
        root: PathBuf,
        main: PathBuf,
        backup: PathBuf,
        cfg: crate::config::Config,
        side: SideFiles,
        report: recorder::TakeReport,
        journal: super::super::journal::Journal,
        wall: chrono::DateTime<chrono::Local>,
        /// The folder whose journal is kept.
        keep: Option<PathBuf>,
    }

    const TWO_MINUTES: Ns = 120 * NS_PER_SEC;

    impl Kit {
        fn new(what: &str) -> Kit {
            use super::super::journal::{Journal, Start};
            let root = std::env::temp_dir().join(format!("cutaway-kit-{}-{what}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let name = "Show_2026-11-01_20-04-12";
            let (main, backup) = (root.join("main").join(name), root.join("backup").join(name));
            let mut cfg = crate::config::Config::default();
            cfg.output.export_timelines = true;
            cfg.output.resolve_project = true;
            cfg.podcast.enabled = false;
            (cfg.output.folder, cfg.output.backup_folder) = (root.join("main"), Some(root.join("backup")));
            for d in [&main, &backup] {
                std::fs::create_dir_all(d).unwrap();
                for f in ["Program.mp4", "ISO_01_Wide.mp4"] {
                    std::fs::write(d.join(f), if d == &main { "short" } else { "all of it" }).unwrap();
                }
            }
            let file = |f: &str, source| ExportFile { path: main.join(f), name: f.into(), width: 1920, height: 1080, fps: 30, has_audio: true, source, tc_frame: None, length: None, clean: false, start: 0, crop: None };
            let files = vec![file("Program.mp4", None), file("ISO_01_Wide.mp4", Some(7))];
            let mk = |s: i64, n: &str| Marker { at: s * NS_PER_SEC, name: n.into(), scene: "Wide".into(), clip: false };
            let markers = vec![mk(0, "Welcome"), mk(10, "News"), mk(70, "Guest")];
            let wall = chrono::Local::now();
            let start = Start { take: name.into(), t0: 0, fps: 30, canvas: (1920, 1080), wall: wall.to_rfc3339(), tc_seconds: 0.0, first_scene: "Wide".into(), first_angle: Some(7), files: files.iter().map(journal_file).collect(), setup: String::new(), output: cfg.output.clone() };
            let journal = Journal::create(&[main.as_path(), backup.as_path()], start).unwrap();
            let side = SideFiles { folder: main.clone(), backup: Some(backup.clone()), first_scene: "Wide".into(), first_angle: Some(7), markers, export_files: files, tc_seconds: 0.0, on_air: Vec::new(), rescued: None, note_latest: false, drives: Default::default(), main_stopped: None, whole: false, further: Vec::new() };
            let report = recorder::TakeReport { folder: main.clone(), files: vec![(main.join("Program.mp4"), 5), (main.join("ISO_01_Wide.mp4"), 5)], duration: Duration::from_secs(120), recorded_at: Some(wall), ..Default::default() };
            Kit { root, main, backup, cfg, side, report, journal, wall, keep: None }
        }

        /// How far each file goes on each drive.
        fn ended(&self, main: Option<f64>, copy: Option<f64>) {
            for f in ["Program.mp4", "ISO_01_Wide.mp4"] {
                self.side.drives.file_ended(&self.main.join(f), main, copy);
            }
        }

        fn stopped(&self, secs: i64, why: &str) -> MainStopped {
            MainStopped { at: secs * NS_PER_SEC, why: why.into(), main: self.main.clone(), backup: self.backup.clone() }
        }

        /// As Stop does, once the files are closed.
        fn save(&mut self, stopped: Option<MainStopped>) -> bool {
            let moved = stopped.and_then(|m| self.side.use_best_copy(&mut self.report, m));
            let (_, problems, noted) = self.side.write(&self.cfg, &self.report, "", &[], 0, TWO_MINUTES, self.wall, 30, (1920, 1080), None, None);
            self.report.problems.splice(0..0, problems);
            self.keep = self.side.backup_to_mend();
            if let Some((said, left)) = moved {
                self.report.problems.insert(0, said);
                if left && self.side.note_main_copy(&self.cfg, &self.report, "", self.wall) {
                    self.keep = Some(self.main.clone());
                }
            }
            noted
        }

        /// A real recording of `secs` seconds in `p`, never finished.
        fn unfinished_video(p: &std::path::Path, secs: i64) {
            use crate::media::mp4::{tests::fake_video_config, Brand, Mp4Writer};
            let mut w = Mp4Writer::create(p, Brand::Mp4).unwrap();
            let v = w.add_video(&fake_video_config(), 30);
            for i in 0..secs * 30 {
                w.write(v, i * NS_PER_SEC / 30, &[0, 0, 0, 1, 0x65], i % 30 == 0).unwrap();
            }
        }

        /// The same, finished.
        fn video(p: &std::path::Path, secs: i64) {
            Self::unfinished_video(p, secs);
            assert!(matches!(crate::media::mp4::recover(p).unwrap(), crate::media::mp4::Recovery::Recovered { .. }));
        }

        /// The next start's rescue, to its end: the recordings its card names.
        fn next_start(&self) -> Vec<PathBuf> {
            let done = |d: &PathBuf| d.join("Take.txt").exists();
            let left: Vec<PathBuf> = self.unfinished();
            let state = crate::recovery::start_rescue(&crate::recovery::folders(&self.cfg), crate::recovery::Care::Holding, Arc::new(|| {}));
            let t0 = Instant::now();
            while !(state.lock_ok().finished && left.iter().all(done)) {
                assert!(t0.elapsed() < Duration::from_secs(60), "{left:?}");
                std::thread::sleep(Duration::from_millis(20));
            }
            let st = state.lock_ok();
            assert_eq!(st.takes, st.rescued);
            st.takes.clone()
        }

        fn unfinished(&self) -> Vec<PathBuf> {
            crate::recovery::folders(&self.cfg).iter().flat_map(|f| crate::recovery::find_unfinished(f, crate::recovery::Care::Holding)).map(|t| t.dir).collect()
        }

        fn read(&self, dir: &std::path::Path, f: &str) -> String {
            std::fs::read_to_string(dir.join(f)).unwrap_or_else(|_| panic!("{f} missing in {}", dir.display()))
        }
    }

    impl Drop for Kit {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// The program in two files, and in one that starts late: Stop puts each
    /// where it starts in the REAPER project and the Resolve file.
    #[test]
    fn a_program_in_parts_reaches_every_project() {
        let second = "Program (from 00-00-50).mp4";
        for (what, parts) in [("two", vec![("Program.mp4", 0, Some(50)), (second, 50, None)]), ("late", vec![(second, 50, None)])] {
            let mut k = Kit::new(&format!("parts-{what}"));
            k.cfg.output.daw_sessions = true;
            let program = k.side.export_files.remove(0);
            // (As they finished: the camera first.)
            std::fs::remove_file(k.main.join("Program.mp4")).unwrap();
            k.report.files.remove(0);
            for (f, start, end) in &parts {
                std::fs::write(k.main.join(f), "x").unwrap();
                k.report.files.push((k.main.join(f), 5));
                k.side.export_files.push(ExportFile { path: k.main.join(f), start: start * NS_PER_SEC, length: end.map(|e: i64| e * NS_PER_SEC), ..program.clone() });
            }
            k.save(None);
            let name = k.main.file_name().unwrap().to_string_lossy().to_string();
            let rpp = k.read(&k.main, &format!("{name}.rpp"));
            let lua = k.read(&k.main, &format!("{name} (Resolve).lua"));
            for (f, start, end) in &parts {
                let long = end.unwrap_or(120) - start;
                let at = if *start == 0 { "0".to_string() } else { format!("{start}.000000") };
                assert!(rpp.contains(&format!("      POSITION {at}\n      LENGTH {long}.000000\n      NAME \"{f}\"")), "{what}: {rpp}");
                let line = lua.split("  sounds = {").nth(1).unwrap_or_else(|| panic!("{what}: {lua}")).lines().find(|l| l.contains(f)).unwrap();
                assert!(line.contains(&format!("at = {}, frames = {}", start * 30, long * 30)), "{what}: {line}");
            }
        }
    }

    /// The main drive stops part way: everything after the show uses the
    /// backup's copy, each folder says which one to use, and nothing is left
    /// for a rescue.
    #[test]
    fn when_the_main_drive_stops_the_backup_is_the_recording() {
        let mut k = Kit::new("over");
        k.ended(Some(30.0), Some(120.0));
        assert!(k.save(Some(k.stopped(30, "the drive isn't there"))));
        assert_eq!(k.report.folder, k.backup);
        assert!(k.report.files.len() == 2 && k.report.files.iter().all(|(p, size)| p.starts_with(&k.backup) && *size == 9), "{:?}", k.report.files);
        // One message, which says where it is.
        assert_eq!(k.report.problems.len(), 1, "{:?}", k.report.problems);
        let said = &k.report.problems[0];
        assert!(said.contains("stopped 00:00:30 into the recording (the drive isn't there)") && said.contains("Everything that was recorded is on the backup drive") && said.contains(&k.backup.display().to_string()), "{said}");
        let full = k.read(&k.backup, FULL_COPY_NOTE);
        assert!(full.starts_with("This folder has everything that was recorded.") && full.contains("00:00:30"), "{full}");
        // The timelines open the backup's files.
        let name = "Show_2026-11-01_20-04-12";
        for f in [format!("{name}.fcpxml"), format!("{name} (Premiere).xml"), format!("{name} (Resolve).lua")] {
            let t = k.read(&k.backup, &f);
            assert!(!t.contains(&k.main.display().to_string()) && t.contains("Program.mp4"), "{f}: {t}");
        }
        assert!(k.read(&k.backup, "Take.txt").contains("Guest") && !k.backup.join("BACKUP INCOMPLETE.txt").exists());
        // What the main drive has, said there.
        assert!(k.read(&k.main, MAIN_COPY_NOTE).contains(&k.backup.display().to_string()));
        let left = k.read(&k.main, "Take.txt");
        assert!(left.contains("Length: 00:00:30") && left.contains("News") && !left.contains("Guest"), "{left}");
        assert!(!k.main.join(format!("{name}.fcpxml")).exists(), "nothing to edit from by mistake");
        k.journal.remove();
        assert_eq!(k.unfinished(), Vec::<PathBuf>::new());
    }

    /// The main drive stopped, and then the backup drive: the one that went
    /// further is the recording, and it says it isn't all of it.
    #[test]
    fn when_both_drives_stop_the_longer_copy_is_the_recording() {
        let mut k = Kit::new("both");
        k.side.drives.set_both_stopped();
        k.ended(Some(30.0), Some(90.0));
        k.save(Some(k.stopped(30, "gone")));
        assert_eq!(k.report.folder, k.backup);
        assert!(k.report.problems[0].contains("until it stopped too") && !k.report.problems[0].contains("complete"), "{:?}", k.report.problems);
        assert!(!k.read(&k.backup, FULL_COPY_NOTE).contains("complete"));

        // The backup drive went quiet for good: the main one is what's left.
        let mut k = Kit::new("quiet");
        k.side.drives.set_backup_silent();
        k.ended(Some(30.0), None);
        k.side.drives.backup_short(&k.main.join("Program.mp4"));
        k.save(Some(k.stopped(30, "gone")));
        assert_eq!(k.report.folder, k.main);
        assert!(k.report.problems[0].contains("backup drive stopped answering"), "{:?}", k.report.problems);
        assert!(!k.backup.join("Take.txt").exists() && !k.backup.join(FULL_COPY_NOTE).exists(), "nothing more was asked of it");
        assert!(k.main.join("Take.txt").exists() && !k.main.join(MAIN_COPY_NOTE).exists());
    }

    /// The backup drive had carried on alone, and wasn't answering when the
    /// recording was saved. When it's back, it turns out to have the longer
    /// copy: that's the one to use from then on, and each folder says so.
    #[test]
    fn a_backup_drive_thats_back_with_more_is_the_recording() {
        use super::super::journal::Entry;
        for (what, program, wide, longer) in [("more", 90, 90, true), ("more-but-one", 90, 5, true), ("less", 20, 20, false)] {
            let mut k = Kit::new(&format!("quiet-{what}"));
            for (f, secs) in [("Program.mp4", program), ("ISO_01_Wide.mp4", wide)] {
                Kit::video(&k.main.join(f), 30);
                Kit::unfinished_video(&k.backup.join(f), secs);
            }
            k.side.drives.set_backup_silent();
            k.ended(Some(30.0), None);
            k.journal.add(&Entry::MainStopped(k.stopped(30, "gone")));
            assert!(k.save(Some(k.stopped(30, "gone"))));
            assert_eq!(k.report.folder, k.main);
            k.journal.give_up(&k.backup);
            k.journal.remove_but(None);
            assert_eq!(k.unfinished(), vec![k.backup.clone()]);
            assert_eq!(k.next_start(), vec![k.backup.clone()]);
            let (main, copy) = (k.read(&k.main, "Take.txt"), k.read(&k.backup, "Take.txt"));
            assert_eq!(k.backup.join(FULL_COPY_NOTE).exists(), longer, "{what}");
            assert_eq!(k.main.join(MAIN_COPY_NOTE).exists(), longer, "{what}");
            assert_eq!(main.contains(&format!("The one to use is in {}", k.backup.display())), longer, "{what}: {main}");
            assert_eq!(copy.contains(&format!("the recording to use is in {}", k.main.display())), !longer, "{what}: {copy}");
            assert!(main.contains("News"), "nothing is lost from it: {main}");
            if longer {
                let note = k.read(&k.backup, FULL_COPY_NOTE);
                assert_eq!(note.contains(&format!("go further in {} than here:\nISO_01_Wide.mp4\n", k.main.display())), wide == 5, "{note}");
            }
            assert_eq!(k.unfinished(), Vec::<PathBuf>::new());
        }
    }

    /// Neither drive answers when the recording is saved: nothing is asked of
    /// them (it would never end), it's said, and the next start finishes it.
    #[test]
    fn notes_arent_written_to_a_drive_that_never_answers() {
        use super::super::journal::Entry;
        for both in [true, false] {
            let mut k = Kit::new(&format!("silent-{both}"));
            for d in [&k.main, &k.backup] {
                for f in ["Program.mp4", "ISO_01_Wide.mp4"] {
                    Kit::unfinished_video(&d.join(f), 30);
                }
            }
            k.side.drives.set_main_silent();
            if both {
                k.side.drives.set_backup_silent();
            }
            k.ended(None, None);
            k.journal.add(&Entry::MainStopped(k.stopped(30, "gone")));
            let before = std::fs::read_dir(&k.main).unwrap().count() + std::fs::read_dir(&k.backup).unwrap().count();
            let stopped = k.stopped(30, "gone");
            assert!(!k.save(Some(stopped)), "not finished");
            let who = if both { "Neither drive is answering" } else { "The recording drive isn't answering" };
            assert!(k.report.problems.iter().any(|p| p.starts_with(who) && p.contains("open Cutaway again")), "{:?}", k.report.problems);
            assert_eq!(std::fs::read_dir(&k.main).unwrap().count() + std::fs::read_dir(&k.backup).unwrap().count(), before, "nothing was written");
            k.journal.close();
            k.next_start();
            assert_eq!(k.unfinished(), Vec::<PathBuf>::new());
        }
    }

    /// A file that carried on in the backup and waits to be mended there
    /// doesn't "go further" on the main drive, though only that one plays.
    #[test]
    fn a_file_waiting_to_be_mended_isnt_the_shorter_one() {
        let mut k = Kit::new("waits-here");
        k.side.drives.couldnt_mend(&k.backup.join("Program.mp4"));
        k.side.drives.file_ended(&k.main.join("Program.mp4"), Some(30.0), None);
        k.side.drives.file_ended(&k.main.join("ISO_01_Wide.mp4"), Some(30.0), Some(120.0));
        k.save(Some(k.stopped(30, "the drive is full")));
        assert_eq!(k.report.folder, k.backup);
        assert!(!k.report.problems.iter().any(|p| p.contains("go further")), "{:?}", k.report.problems);
        assert!(k.report.problems.iter().any(|p| p.contains("couldn't be repaired yet")), "{:?}", k.report.problems);
        assert!(!k.read(&k.backup, FULL_COPY_NOTE).contains("go further"));
    }

    /// A file whose backup had stopped before the main drive did: the backup
    /// is still the recording, but nobody is told that it's all there, and
    /// the file is named, on the card and in the folder.
    #[test]
    fn a_backup_with_a_short_file_isnt_called_complete() {
        let mut k = Kit::new("not-whole");
        k.side.drives.backup_short(&k.main.join("ISO_01_Wide.mp4"));
        k.side.drives.file_ended(&k.main.join("Program.mp4"), Some(30.0), Some(120.0));
        k.side.drives.file_ended(&k.main.join("ISO_01_Wide.mp4"), Some(30.0), Some(10.0));
        k.save(Some(k.stopped(30, "gone")));
        assert_eq!(k.report.folder, k.backup);
        let said = &k.report.problems;
        assert!(said[0].contains("Most of the recording is on the backup drive") && said.iter().any(|p| p.contains("go further in") && p.contains("ISO_01_Wide.mp4") && !p.contains("Program")), "{said:?}");
        let note = k.read(&k.backup, FULL_COPY_NOTE);
        assert!(note.starts_with("This folder has the most of the recording") && note.contains(&format!("go further in {} than here:\nISO_01_Wide.mp4\n", k.main.display())), "{note}");
        assert!(!said.iter().any(|p| p.contains("omplete recording")) && !note.contains("complete"));

        // One with no backup at all, and one that stopped on both drives.
        let mut k = Kit::new("not-there");
        k.side.drives.file_ended(&k.main.join("Program.mp4"), Some(1.0), None);
        k.side.drives.file_ended(&k.main.join("ISO_01_Wide.mp4"), Some(30.0), Some(120.0));
        k.save(Some(k.stopped(30, "gone")));
        assert!(k.report.problems[0].contains("Most of the recording") && k.read(&k.backup, FULL_COPY_NOTE).contains("than here:\nProgram.mp4\n"), "{:?}", k.report.problems);
        let mut k = Kit::new("one-stopped");
        k.ended(Some(30.0), Some(120.0));
        k.side.drives.file_stopped("ISO 1");
        k.save(Some(k.stopped(30, "gone")));
        assert!(k.report.problems[0].contains("Most of the recording"), "{:?}", k.report.problems);
    }

    /// Clips have one copy, so those from before the main drive stopped are
    /// only there: it's said, on the card and in the folder.
    #[test]
    fn clips_from_before_the_main_drive_stopped_are_said() {
        let mut k = Kit::new("clips");
        k.ended(Some(30.0), Some(120.0));
        k.side.markers.push(Marker { at: 20 * NS_PER_SEC, name: "Clip 1".into(), scene: "Wide".into(), clip: true });
        k.save(Some(k.stopped(30, "gone")));
        let want = format!("Clips from before that are only in {}", k.main.display());
        assert!(k.report.problems[0].contains("Everything that was recorded") && k.report.problems[0].ends_with(&want), "{:?}", k.report.problems);
        assert!(k.read(&k.backup, FULL_COPY_NOTE).contains(&want));
        // Found there too, when nobody remembers (a rescue).
        std::fs::create_dir_all(k.main.join("Guests")).unwrap();
        assert!(k.side.earlier_extras(&k.stopped(30, "gone")).unwrap().starts_with("Clips and guests' own recordings from before"));
        let k = Kit::new("no-clips");
        assert_eq!(k.side.earlier_extras(&k.stopped(30, "gone")), None);
    }

    /// While saving waits for a slow drive, how much it still has to take is
    /// said, with Record waiting as well; and not once it's over.
    #[test]
    fn saving_says_what_a_slow_drive_still_has_to_take() {
        use crate::media::mirror::{bad_drive, MirrorFile};
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("cutaway-slow-drive-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let (p, b) = (dir.join("Program.mp4"), dir.join("backup.mp4"));
        bad_drive::set(&b, bad_drive::Bad::Hangs { at: 1000 });
        let drives = Arc::new(Drives::default());
        let mut f = MirrorFile::create_on(&p, Some(&b), Some(drives.clone())).unwrap();
        f.write_all(&vec![7; 3_500_000]).unwrap();
        let status = Arc::new(Mutex::new(super::super::Status::default()));
        status.lock_ok().rec = RecState::Finalizing { folder: dir.clone(), step: "Saving Program".into(), done: 0.4, left_mb: 0 };
        let line = |next| status.lock_ok().rec.saving_line(next).unwrap();
        assert_eq!(line(None), "Saving Program");
        let watch = SlowDrive::watch(&drives, &status, &(Arc::new(|| {}) as super::super::Waker));
        let until = Instant::now() + Duration::from_secs(60);
        while line(None) == "Saving Program" {
            assert!(Instant::now() < until, "never said");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(line(None), "Saving Program: 3 MB still to go to a slow drive");
        assert_eq!(line(Some("Then it records")), "Then it records: 3 MB still to go to a slow drive");
        drop(watch);
        assert_eq!(line(None), "Saving Program");
        assert_eq!(RecState::Idle.saving_line(None), None);
        drop(f);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The main drive is full to the last byte, so a file there that goes
    /// further than its backup can't be mended when it's saved: the next
    /// start does it, without a card, and it's named meanwhile.
    #[test]
    fn a_longer_main_file_still_to_mend_isnt_given_up_on() {
        use crate::media::mirror::bad_drive;
        let mut k = Kit::new("main-to-mend");
        let p = k.main.join("ISO_01_Wide.mp4");
        Kit::unfinished_video(&p, 30);
        bad_drive::no_room(&p, true);
        k.side.drives.couldnt_mend(&p);
        k.side.drives.backup_short(&p);
        k.side.drives.file_ended(&k.main.join("Program.mp4"), Some(30.0), Some(120.0));
        k.side.drives.file_ended(&p, None, Some(10.0));
        assert!(k.save(Some(k.stopped(30, "the drive is full"))), "the backup's folder has everything it needs");
        assert_eq!(k.report.folder, k.backup);
        assert!(k.report.problems.iter().any(|p| p.contains("ISO_01_Wide.mp4 (still to be repaired: open Cutaway again")), "{:?}", k.report.problems);
        assert_eq!(k.keep, Some(k.main.clone()));
        k.journal.remove_but(k.keep.as_deref());
        assert_eq!(k.unfinished(), vec![k.main.clone()], "the main folder is still to do");
        assert!(k.main.join(super::super::journal::FILE).exists() && !k.backup.join(super::super::journal::FILE).exists());
        // Still no room, so it waits; then there is some.
        crate::recovery::recover_unfinished(&k.root.join("main"), crate::recovery::Care::Holding);
        assert_eq!(k.unfinished(), vec![k.main.clone()]);
        bad_drive::no_room(&p, false);
        assert_eq!(k.next_start(), Vec::<PathBuf>::new(), "no card: the recording was saved");
        assert!(crate::media::mp4::duration_secs(&p).is_some_and(|s| s > 28.0));
        assert!(k.read(&k.main, "Take.txt").contains("The one to use is in") && k.main.join(MAIN_COPY_NOTE).exists());
        assert_eq!(k.unfinished(), Vec::<PathBuf>::new());

        // One that's no longer than its backup isn't named, but is mended too.
        let mut k = Kit::new("main-to-mend-short");
        k.side.drives.couldnt_mend(&k.main.join("Program.mp4"));
        k.side.drives.file_ended(&k.main.join("Program.mp4"), None, Some(120.0));
        k.save(Some(k.stopped(30, "the drive is full")));
        assert!(k.report.problems.len() == 1 && k.report.problems[0].contains("Everything that was recorded"), "{:?}", k.report.problems);
        assert_eq!(k.keep, Some(k.main.clone()));

        // Neither drive has room to mend its copy: only one whose backup had
        // stopped first goes further on the main drive.
        let mut k = Kit::new("both-to-mend");
        k.side.drives.leave_main("the drive is full".into());
        k.side.drives.set_both_stopped();
        k.side.drives.backup_short(&k.main.join("ISO_01_Wide.mp4"));
        for f in ["Program.mp4", "ISO_01_Wide.mp4"] {
            k.side.drives.couldnt_mend(&k.main.join(f));
            k.side.drives.couldnt_mend(&k.backup.join(f));
            k.side.drives.file_ended(&k.main.join(f), None, None);
        }
        k.side.drives.file_ended(&k.main.join("Audio_01_Desk.wav"), Some(30.0), Some(60.0));
        assert!(!k.save(Some(k.stopped(30, "the drive is full"))), "nothing is finished in the folder that's used");
        assert_eq!(k.report.folder, k.backup);
        let said = k.report.problems.iter().find(|p| p.contains("Some files go further")).expect("said");
        assert!(said.contains("ISO_01_Wide.mp4") && !said.contains("Program.mp4"), "{said}");
    }

    /// The same the other way round: both drives filled, the main copy is
    /// used, and a file that carried on in the backup is still to be mended.
    #[test]
    fn a_longer_backup_file_still_to_mend_isnt_given_up_on() {
        use crate::media::mirror::bad_drive;
        let mut k = Kit::new("backup-to-mend");
        k.side.drives.leave_main("it's almost full".into());
        k.side.drives.set_both_stopped();
        let p = k.backup.join("ISO_01_Wide.mp4");
        for f in [k.main.join("Program.mp4"), k.main.join("ISO_01_Wide.mp4"), k.backup.join("Program.mp4")] {
            Kit::video(&f, 30);
        }
        Kit::unfinished_video(&p, 40);
        bad_drive::no_room(&p, true);
        k.side.drives.couldnt_mend(&p);
        k.side.drives.file_ended(&k.main.join("Program.mp4"), Some(30.0), Some(30.0));
        k.side.drives.file_ended(&k.main.join("ISO_01_Wide.mp4"), Some(30.0), None);
        k.save(Some(k.stopped(30, "it's almost full")));
        assert_eq!(k.report.folder, k.main);
        let said = &k.report.problems;
        assert!(said.iter().any(|p| p.contains("go further") && p.contains("ISO_01_Wide.mp4")) && said.iter().any(|p| p.contains("on the backup drive couldn't be repaired yet")), "{said:?}");
        assert_eq!(k.keep, Some(k.backup.clone()));
        k.journal.add(&super::super::journal::Entry::MainStopped(k.stopped(30, "it's almost full")));
        k.journal.remove_but(k.keep.as_deref());
        assert_eq!(k.unfinished(), vec![k.backup.clone()]);
        bad_drive::no_room(&p, false);
        assert_eq!(k.next_start(), vec![k.backup.clone()]);
        assert!(crate::media::mp4::duration_secs(&p).is_some_and(|s| s > 38.0));
        // With that, it has more than the main copy: it's the one to use now,
        // and nothing says that it isn't.
        assert!(k.backup.join(FULL_COPY_NOTE).exists() && !k.backup.join("BACKUP INCOMPLETE.txt").exists());
        assert!(k.main.join(MAIN_COPY_NOTE).exists() && k.read(&k.main, "Take.txt").contains("The one to use is in"));
    }

    /// The main drive fills as the recording ends, with no room for its notes
    /// either: the next start writes them. It never calls that folder, which
    /// has everything, the incomplete one.
    #[test]
    fn a_whole_main_copy_is_never_called_incomplete() {
        use super::super::journal::Entry;
        use crate::media::mirror::bad_drive;
        let mut k = Kit::new("end-no-notes");
        for f in ["Program.mp4", "ISO_01_Wide.mp4"] {
            std::fs::write(k.main.join(f), "all of it").unwrap();
        }
        k.ended(Some(120.0), Some(120.0));
        k.side.drives.leave_main("the drive is full".into());
        k.journal.add(&Entry::MainStopped(k.stopped(120, "the drive is full")));
        bad_drive::no_room(&k.main.join("Switches.csv"), true);
        assert!(!k.save(Some(k.stopped(120, "the drive is full"))), "its notes are still to be written");
        assert!(k.report.problems[0].contains("nothing was lost") && k.backup.join("Take.txt").exists(), "{:?}", k.report.problems);
        k.journal.close();
        assert_eq!(k.unfinished(), vec![k.main.clone()]);
        bad_drive::no_room(&k.main.join("Switches.csv"), false);
        assert_eq!(k.next_start(), vec![k.main.clone()], "as it said it would");
        assert!(!k.main.join(MAIN_COPY_NOTE).exists() && !k.read(&k.main, "Take.txt").contains("isn't complete"));
    }

    /// The main drive fills as the last file closes, and its files are put
    /// right: nothing changes places.
    #[test]
    fn a_main_drive_that_fills_at_the_very_end_is_still_the_recording() {
        let mut k = Kit::new("end");
        for f in ["Program.mp4", "ISO_01_Wide.mp4"] {
            std::fs::write(k.main.join(f), "all of it").unwrap();
        }
        k.ended(Some(120.0), Some(120.0));
        assert!(k.save(Some(k.stopped(120, "the drive is full"))));
        assert_eq!(k.report.folder, k.main);
        assert!(k.report.problems.len() == 1 && k.report.problems[0].contains("nothing was lost"), "{:?}", k.report.problems);
        assert!(k.backup.join("Take.txt").exists() && !k.backup.join(FULL_COPY_NOTE).exists());
        // One that failed another way isn't trusted, though it's as long.
        let mut k = Kit::new("end-lost");
        k.side.drives.set_main_lost();
        k.ended(Some(120.0), Some(120.0));
        k.save(Some(k.stopped(120, "gone")));
        assert_eq!(k.report.folder, k.backup);
    }

    /// Cutaway closes unexpectedly after the main drive stopped: the backup
    /// is rescued as the whole recording, and the rest quietly put right.
    #[test]
    fn a_rescue_knows_the_backup_has_the_whole_recording() {
        use super::super::journal::{self, Entry};
        for main_heard in [true, false] {
            let k = Kit::new(&format!("crash-{main_heard}"));
            if !main_heard {
                // (Its drive was gone, so its journal doesn't say so.)
                std::fs::copy(k.main.join(journal::FILE), k.root.join("before")).unwrap();
            }
            k.journal.add(&Entry::MainStopped(k.stopped(30, "gone")));
            k.journal.close();
            if !main_heard {
                std::fs::copy(k.root.join("before"), k.main.join(journal::FILE)).unwrap();
            }
            assert_eq!(k.unfinished().len(), 2);
            let state = crate::recovery::start_rescue(&crate::recovery::folders(&k.cfg), crate::recovery::Care::Holding, Arc::new(|| {}));
            let t0 = Instant::now();
            while !(state.lock_ok().finished && k.unfinished().is_empty()) {
                assert!(t0.elapsed() < Duration::from_secs(60), "{:?}", k.unfinished());
                std::thread::sleep(Duration::from_millis(20));
            }
            let st = state.lock_ok().clone();
            assert!(st.takes == vec![k.backup.clone()] && st.rescued == st.takes, "only the whole one is news: {:?}", st.takes);
            // (Whether every file got there isn't known after a crash.)
            assert!(k.read(&k.backup, FULL_COPY_NOTE).starts_with("This folder has the most of the recording") && !k.backup.join(MAIN_COPY_NOTE).exists());
            assert!(k.read(&k.main, "Take.txt").contains("The one to use is in") && k.main.join(MAIN_COPY_NOTE).exists() && !k.main.join(FULL_COPY_NOTE).exists());
        }
    }

    /// A backup drive that's still full when the notes are written: said
    /// once, and no start afterwards calls it a recording to rescue.
    #[test]
    fn a_full_backup_drive_isnt_rescued_at_every_start() {
        use crate::media::mirror::bad_drive;
        let mut k = Kit::new("full-backup");
        std::fs::write(k.main.join("Program.mp4"), "all of it").unwrap();
        std::fs::write(k.main.join("ISO_01_Wide.mp4"), "all of it").unwrap();
        k.report.files.iter_mut().for_each(|f| f.1 = 9);
        for f in ["Take.txt", "Switches.csv"] {
            bad_drive::no_room(&k.backup.join(f), true);
        }
        // A file that stopped there and isn't among the main ones (it
        // couldn't be put right) is listed all the same.
        k.side.drives.backup_short(&k.main.join("ISO_02_Host.mp4"));
        assert!(k.save(None), "the main folder has everything");
        assert!(k.report.problems.len() == 1 && k.report.problems[0].contains("backup copy didn't finish"), "{:?}", k.report.problems);
        let note = k.read(&k.backup, "BACKUP INCOMPLETE.txt");
        assert!(note.contains("ISO_02_Host.mp4") && note.contains("Switches.csv") && note.contains("Take.txt") && !note.contains("Program.mp4"), "{note}");
        assert!(note.contains(&format!("The main recording is in {}.", k.main.display())), "{note}");
        k.journal.remove();
        assert_eq!(k.unfinished(), Vec::<PathBuf>::new());
    }

    /// A file that couldn't be mended for lack of room: the take stays
    /// unfinished, so the next start mends it, and it's said how.
    #[test]
    fn a_file_still_to_mend_keeps_the_recording_unfinished() {
        let mut k = Kit::new("unmended");
        k.side.drives.couldnt_mend(&k.main.join("Program.mp4"));
        assert!(!k.save(None), "the journal is needed again");
        k.journal.close();
        assert!(k.report.problems[0].contains("couldn't be repaired yet") && k.report.problems[0].contains("same recording folder"), "{:?}", k.report.problems);
        assert_eq!(k.unfinished(), vec![k.main.clone()], "only the main one");

        // The next start, with a real file and still no room, then with some.
        use crate::media::mirror::bad_drive;
        use crate::media::mp4::{tests::fake_video_config, Brand, Mp4Writer};
        let p = k.main.join("Program.mp4");
        let mut w = Mp4Writer::create(&p, Brand::Mp4).unwrap();
        let v = w.add_video(&fake_video_config(), 30);
        for i in 0..90i64 {
            w.write(v, i * NS_PER_SEC / 30, &[0, 0, 0, 1, 0x65], i % 30 == 0).unwrap();
        }
        drop(w);
        let rescue = || crate::recovery::recover_unfinished(&k.root.join("main"), crate::recovery::Care::Holding);
        bad_drive::no_room(&p, true);
        assert!(rescue().is_empty() && !k.main.join("Take.txt").exists() && k.main.join(super::super::journal::FILE).exists());
        bad_drive::no_room(&p, false);
        assert_eq!(rescue(), vec![k.main.clone()]);
        assert!(k.read(&k.main, "Take.txt").contains("Program.mp4: recovered"));
        assert!(rescue().is_empty(), "once");
    }

    #[test]
    fn a_source_restarted_twice_in_a_second_keeps_both_parts() {
        let stem = "ISO_02_Host (from 00-20-14)";
        assert_eq!(free_name(stem, "mp4", |_| false), "ISO_02_Host (from 00-20-14).mp4");
        let taken = ["ISO_02_Host (from 00-20-14).mp4", "ISO_02_Host (from 00-20-14)_2.mp4"];
        assert_eq!(free_name(stem, "mp4", |f| taken[..1].contains(&f)), taken[1]);
        assert_eq!(free_name(stem, "mp4", |f| taken.contains(&f)), "ISO_02_Host (from 00-20-14)_3.mp4");
    }

    #[test]
    fn an_empty_or_partial_recording_folder_is_refused() {
        let at = |f: &str| folder_problem(std::path::Path::new(f));
        assert!(at("").unwrap().contains("no folder is set") && at("  ").is_some());
        assert!(at("Recordings").unwrap().contains("isn't a full path"));
        assert!(at("~/Movies").is_some());
        assert_eq!(folder_problem(&std::env::temp_dir()), None);
        // The backup copy's folder, when there is one.
        let backup = |f: Option<&str>| backup_folder_problem(&crate::config::OutputConfig { backup_folder: f.map(PathBuf::from), ..Default::default() });
        assert!(backup(None).is_none() && backup(Some(" ")).is_none());
        assert!(backup(Some("Backups")).unwrap().contains("backup copy isn't a full path"));
        assert_eq!(backup(std::env::temp_dir().to_str()), None);
    }

    #[test]
    fn markers_are_renamed_and_removed_by_time() {
        let m = |at, name: &str| Marker { at, name: name.into(), scene: "Wide".into(), clip: false };
        let mut v = vec![m(10, "Marker 1"), m(20, "Marker 2")];
        assert!(rename_marker_in(&mut v, 20, "Guest arrives"));
        assert_eq!(v[1].name, "Guest arrives");
        assert!(!rename_marker_in(&mut v, 30, "Nope"));
        assert!(remove_marker_in(&mut v, 10));
        assert_eq!(v.len(), 1);
        assert!(!remove_marker_in(&mut v, 10));
    }

    #[test]
    fn refuses_a_nearly_full_drive() {
        let d = DiskStatus { path: "/x".into(), free: 50_000_000_000, total: 100_000_000_000, rate: 3_000_000.0, measured: false };
        assert!(space_problem(&d).is_none());
        let d = DiskStatus { free: 1_500_000_000, ..d };
        assert!(space_problem(&d).unwrap().contains("not enough space"));
        // Plenty of bytes but a huge data rate: under ten minutes.
        let d = DiskStatus { free: 3_000_000_000, rate: 10_000_000.0, ..d };
        assert!(space_problem(&d).is_some());
    }
}
