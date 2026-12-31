//! A made-up studio for the manual's pictures (docs/pictures/retake.sh), in
//! the Linux build only: cameras, a mixer and a screen that behave as real
//! ones do but show drawn pictures. It's there while
//! CUTAWAY_UI_TEST_STUDIO names a folder with the pictures: each PNG in its
//! "cameras" folder is a camera with that name, and "screen.png" is what's
//! on the screen.

use super::{AudioSink, FrameSink};
use crate::devices::{DeviceInfo, Mode};
use crate::engine::sources::{AudioStarted, Running};
use crate::engine::{grid_index, grid_time};
use crate::media::{clock, AudioBlock, Ns, VideoFrame};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

const MIXER: &str = "Studio mixer";
const MICS: u16 = 4;

fn folder() -> Option<PathBuf> {
    std::env::var_os("CUTAWAY_UI_TEST_STUDIO").map(PathBuf::from)
}

/// The free space to show instead of this computer's own.
pub fn disk_space() -> Option<(u64, u64)> {
    folder().map(|_| (412_000_000_000, 1_000_000_000_000))
}

fn device(name: String, id: String, modes: Vec<Mode>, max_channels: u32) -> DeviceInfo {
    DeviceInfo { summary: crate::devices::summarize(&modes), name, id, max_channels, rate: 48_000, modes }
}

pub fn cameras() -> Vec<DeviceInfo> {
    let Some(files) = folder().and_then(|f| std::fs::read_dir(f.join("cameras")).ok()) else { return Vec::new() };
    let mut files: Vec<PathBuf> = files.flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "png")).collect();
    files.sort();
    let modes = vec![Mode { width: 1920, height: 1080, fps: vec![25, 30, 50, 60], mjpeg_only: false }];
    files.iter().filter_map(|p| Some(device(p.file_stem()?.to_string_lossy().into_owned(), p.to_string_lossy().into_owned(), modes.clone(), 0))).collect()
}

pub fn mics() -> Vec<DeviceInfo> {
    folder().map(|_| device(MIXER.into(), MIXER.into(), Vec::new(), MICS as u32)).into_iter().collect()
}

/// What's on the pretend screen, if there is one.
pub fn screen() -> Option<PathBuf> {
    folder().map(|f| f.join("screen.png"))
}

/// Lets go of the thread behind a device when it's closed.
struct Open {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(name: &str, body: impl FnOnce(&AtomicBool) + Send + 'static) -> Result<Open> {
    let stop = Arc::new(AtomicBool::new(false));
    let ours = stop.clone();
    let thread = std::thread::Builder::new().name(name.into()).spawn(move || body(&ours))?;
    Ok(Open { stop, thread: Some(thread) })
}

/// A camera (or the screen) with this still picture in front of it.
pub fn open_picture(file: &Path, w: u32, h: u32, fps: u32, sink: FrameSink) -> Result<Box<dyn Running>> {
    let picture = image::open(file).with_context(|| format!("{}", file.display()))?.to_rgba8();
    let still = crate::engine::player::image_frame(&picture, (w, h), 0);
    let fps = fps.max(1);
    let open = run("pretend camera", move |stop| {
        let mut k = grid_index(clock::now(), fps);
        while !stop.load(Ordering::Relaxed) {
            let t = grid_time(k, fps);
            clock::sleep_until(t);
            sink(VideoFrame { pts: t, serial: 0, ..still.clone() });
            // (Fell behind: skip ahead.)
            k = (k + 1).max(grid_index(clock::now(), fps) - 5);
        }
    })?;
    Ok(Box::new(open))
}

/// People round a table: each has a mic (a channel), and they take turns.
fn voice(mic: u16, t: f64) -> f32 {
    let turn = (t / 6.0).floor();
    let talking = turn.rem_euclid(3.0) as u16 == mic;
    let level = if talking { 0.34 } else { 0.012 };
    let syllable = (0.35 + 0.65 * (std::f64::consts::TAU * 2.3 * t).sin().abs()) * (0.75 + 0.25 * (std::f64::consts::TAU * 0.6 * t + mic as f64).sin());
    let pitch = [196.0, 118.0, 174.0, 150.0][mic as usize % 4] * std::f64::consts::TAU * t;
    let tone = pitch.sin() * 0.55 + (pitch * 2.0).sin() * 0.25 + (pitch * 3.0).sin() * 0.14 + (pitch * 5.0).sin() * 0.06;
    (level * syllable * tone) as f32
}

pub fn open_mics(dev: &DeviceInfo, channels: u32, sink: AudioSink) -> Result<AudioStarted> {
    let channels = channels.clamp(1, MICS as u32) as u16;
    let open = run("pretend mics", move |stop| {
        const BLOCK: Ns = 10_000_000;
        let mut t = (clock::now() / BLOCK + 1) * BLOCK;
        while !stop.load(Ordering::Relaxed) {
            clock::sleep_until(t + BLOCK); // a block is "captured" once it's complete
            let samples = (0..480).flat_map(|i| (0..channels).map(move |c| voice(c, t as f64 / 1e9 + i as f64 / 48_000.0))).collect();
            sink(AudioBlock { pts: t, rate: 48_000, channels, samples });
            t += BLOCK;
        }
    })?;
    Ok(AudioStarted { running: Box::new(open), description: dev.name.clone(), rate: 48_000, channels })
}

#[cfg(test)]
mod tests {
    use crate::config::Config;
    use std::path::Path;

    /// The manual's demo shows open, use only what's in their folder, and
    /// hold nothing private.
    #[test]
    fn the_demo_shows_open_and_hold_nothing_private() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/pictures");
        for show in ["demo-show.toml", "demo-cutout.toml"] {
            let text = std::fs::read_to_string(here.join(show)).unwrap();
            let c: Config = toml::from_str(&text).unwrap();
            for s in &c.sources {
                if s.device.ends_with("camera") || s.device.starts_with("Desk") {
                    let picture = here.join("sources/cameras").join(format!("{}.png", s.device));
                    assert!(image::open(&picture).is_ok(), "{show}: {}", picture.display());
                }
            }
            for private in ["key =", "pin =", "password", "/Users/", "/home/", "C:\\", "@"] {
                assert!(!text.contains(private), "{show} has {private}");
            }
        }
    }

    /// Several people talk in turn, so one meter leads at a time.
    #[test]
    fn the_mics_take_turns() {
        let loudest = |mic, turn: f64| (0..4800).map(|i| super::voice(mic, turn * 6.0 + i as f64 / 4800.0).abs()).fold(0.0, f32::max);
        for turn in 0..3u16 {
            for mic in 0..3 {
                assert_eq!(loudest(mic, turn as f64) > 0.1, mic == turn, "mic {mic}, turn {turn}");
            }
        }
    }
}
