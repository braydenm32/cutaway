//! Capture devices: what's connected and what it can do.

use anyhow::{anyhow, Result};

pub use crate::media::testsrc::PATTERNS as TEST_PATTERN_NAMES;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Video,
    Audio,
}

/// A capture mode a video device offers.
#[derive(Debug, Clone, PartialEq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub fps: Vec<u32>,
    /// Compressed on the wire (decoded automatically).
    pub mjpeg_only: bool,
}

impl Mode {
    pub fn label(&self) -> String {
        let rates: Vec<String> = self.fps.iter().map(|f| f.to_string()).collect();
        format!("{}×{}  @ {} fps{}", self.width, self.height, rates.join("/"), if self.mjpeg_only { "  (MJPEG)" } else { "" })
    }
}

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub name: String,
    /// Platform identifier (stable across reconnects).
    pub id: String,
    /// Short, human readable list of supported modes.
    pub summary: String,
    pub max_channels: u32,
    /// Sample rate the device runs at (audio).
    #[allow(dead_code)]
    pub rate: u32,
    pub modes: Vec<Mode>,
}

/// List capture devices of one kind. Cameras (and sound inputs) that
/// share a name get one of their own ("CamStream 4K", "CamStream 4K (2)", …).
pub fn list(kind: Kind) -> Vec<DeviceInfo> {
    let found = crate::util::guard("Listing devices", || {
        let mut v = match kind {
            Kind::Video => crate::platform::list_video_devices(),
            Kind::Audio => crate::platform::list_audio_devices(),
        };
        number_alike(&mut v);
        Ok(v)
    });
    found.unwrap_or_else(|e| {
        eprintln!("{e:#}");
        Vec::new()
    })
}

/// Give devices with the same name names of their own: the first keeps it
/// (so settings saved before still find it), the rest get " (2)", " (3)"…
/// They're numbered in the order of their system IDs, not the order the
/// system happens to list them in, so the same camera keeps the same
/// number from one run to the next (the ID follows the USB port it's in).
pub fn number_alike(devices: &mut [DeviceInfo]) {
    let names: Vec<String> = devices.iter().map(|d| d.name.clone()).collect();
    let taken = |n: &str| names.iter().any(|e| e.eq_ignore_ascii_case(n));
    let mut done: Vec<String> = Vec::new();
    for name in &names {
        let key = name.to_lowercase();
        if done.contains(&key) {
            continue;
        }
        done.push(key.clone());
        let mut same: Vec<usize> = (0..devices.len()).filter(|&i| devices[i].name.to_lowercase() == key).collect();
        if same.len() < 2 {
            continue;
        }
        same.sort_by(|&a, &b| devices[a].id.cmp(&devices[b].id).then(a.cmp(&b)));
        let mut n = 2;
        for &i in &same[1..] {
            // (Never a name another device already has.)
            while taken(&format!("{name} ({n})")) {
                n += 1;
            }
            devices[i].name = format!("{} ({n})", devices[i].name);
            n += 1;
        }
    }
}

/// The camera a source uses: the one with its saved ID when that's plugged
/// in, otherwise by name (`find`), so a camera moved to another USB port
/// (which gives it a new ID) is still found.
///
/// `claimed` are the IDs the other sources have saved. A camera one of
/// them owns is never taken by name: with identical cards ("CamStream 4K",
/// "CamStream 4K (2)", …) unplugging one renumbers the rest, and its
/// source's name then points at another source's card. That source waits
/// for its own card instead (an error here; the watchdog keeps trying).
pub fn find_camera<'a>(spec: &str, id: &str, claimed: &[String], devices: &'a [DeviceInfo]) -> Result<&'a DeviceInfo> {
    let id = id.trim();
    if !id.is_empty() {
        if let Some(d) = devices.iter().find(|d| d.id == id) {
            return Ok(d);
        }
    }
    let by_name = find(spec, devices)?;
    let free = |d: &DeviceInfo| d.id.is_empty() || !claimed.iter().any(|c| c.trim() == d.id);
    if free(by_name) {
        return Ok(by_name);
    }
    // Moved to another port with others like it: the one of its kind
    // that no other source has saved, if there's exactly one.
    let family = unnumbered(spec.trim());
    let mut spare = devices.iter().filter(|d| free(d) && unnumbered(&d.name).eq_ignore_ascii_case(family));
    match (spare.next(), spare.next()) {
        (Some(d), None) => Ok(d),
        _ => Err(anyhow!("not plugged in (\"{}\" is now another source's camera)", by_name.name)),
    }
}

/// A name without the " (2)" that `number_alike` adds.
fn unnumbered(name: &str) -> &str {
    name.strip_suffix(')')
        .and_then(|n| n.rsplit_once(" ("))
        .filter(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .map_or(name, |(base, _)| base)
}

/// The sound input an input's settings point at: the one with its saved ID
/// when that's plugged in, otherwise by name (`find`), so a mic moved to
/// another USB port (a new ID) is still found. The name only finds a device
/// no other input has saved (`claimed`): with identical capture cards, the
/// others are renumbered while one is unplugged, so its name would
/// otherwise open another card's sound. (The same rule as for cameras.)
pub fn find_input<'a>(spec: &str, id: &str, claimed: &[String], devices: &'a [DeviceInfo]) -> Result<&'a DeviceInfo> {
    let id = id.trim();
    if !id.is_empty() {
        if let Some(d) = devices.iter().find(|d| d.id == id) {
            return Ok(d);
        }
    }
    let d = find(spec, devices)?;
    if claimed.iter().any(|c| !c.trim().is_empty() && c.trim() == d.id) {
        anyhow::bail!("{} isn't connected", spec.trim());
    }
    Ok(d)
}

/// The frame rate a new source starts at: the programme's, or the nearest
/// the device offers at that size (at any size when it has no such mode),
/// so a 25 fps show's cameras start at 25, not 30.
pub fn starting_fps(program_fps: u32, modes: &[Mode], size: (u32, u32)) -> u32 {
    let at_size: Vec<u32> = modes.iter().filter(|m| (m.width, m.height) == size).flat_map(|m| m.fps.iter().copied()).collect();
    let rates = if at_size.is_empty() { modes.iter().flat_map(|m| m.fps.iter().copied()).collect() } else { at_size };
    rates.into_iter().filter(|r| *r > 0).min_by_key(|r| (r.abs_diff(program_fps), std::cmp::Reverse(*r))).unwrap_or(program_fps.max(1))
}

/// How well a camera format fits a source's size and rate (the best is the
/// largest): the exact size first (else the smallest larger one, else the
/// largest), then whether it has the frame rate, then its quality (higher
/// is better: uncompressed before MJPEG). Size before rate, so a rate the
/// size lacks is converted rather than the picture scaled up. (Used by the
/// Mac camera code; Windows ranks its modes the same way.)
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn format_rank(size: (u32, u32), want: (u32, u32), has_rate: bool, quality: u8) -> (u8, i64, bool, u8) {
    let area = size.0 as i64 * size.1 as i64;
    let fit = if size == want {
        2
    } else if size.0 >= want.0 && size.1 >= want.1 {
        1
    } else {
        0
    };
    // Among larger formats the smallest wins; among smaller, the largest.
    (fit, if fit >= 1 { -area } else { area }, has_rate, quality)
}

/// The listed camera a source's settings point at, if it's plugged in
/// (by ID, else by its exact name).
pub fn chosen<'a>(spec: &str, id: &str, devices: &'a [DeviceInfo]) -> Option<&'a DeviceInfo> {
    let id = id.trim();
    (!id.is_empty()).then(|| devices.iter().find(|d| d.id == id)).flatten().or_else(|| devices.iter().find(|d| d.name == spec))
}

/// What this computer has plugged in, kept for the whole run and filled on
/// a worker thread: listing cameras can open each one (slow on Windows),
/// so no screen waits for it.
#[derive(Debug, Default)]
pub struct Catalog {
    pub video: Vec<DeviceInfo>,
    pub audio: Vec<DeviceInfo>,
    /// Sound outputs (headphones, talkback).
    pub outputs: Vec<DeviceInfo>,
    /// Video encoders found for H.264 and H.265, best first.
    pub h264: Vec<String>,
    pub h265: Vec<String>,
    /// Bumped on every refresh, so a reader knows when to copy again.
    pub generation: u64,
}

struct CatalogState {
    current: std::sync::Arc<Catalog>,
    loaded: bool,
    running: bool,
    again: bool,
    /// The engine has finished opening its sources: only then may a look
    /// at the devices begin (it opens cameras, which must not overlap).
    released: bool,
    last: Option<std::time::Instant>,
}

/// Background refresh at most this often when something asks.
const CATALOG_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(30);

fn catalog_state() -> &'static std::sync::Mutex<CatalogState> {
    static S: std::sync::OnceLock<std::sync::Mutex<CatalogState>> = std::sync::OnceLock::new();
    S.get_or_init(|| std::sync::Mutex::new(CatalogState { current: Default::default(), loaded: false, running: false, again: false, released: false, last: None }))
}

fn build_catalog(generation: u64) -> Catalog {
    // Media Foundation and WASAPI need COM on this thread.
    #[cfg(windows)]
    crate::platform::win::com();
    let encoders = |c: crate::config::Codec| crate::engine::encode::video_backends(c.video_codec()).into_iter().map(String::from).collect::<Vec<_>>();
    Catalog {
        video: list(Kind::Video),
        audio: list(Kind::Audio),
        outputs: crate::util::guard("Listing sound outputs", || Ok(crate::platform::list_output_devices())).unwrap_or_default(),
        h264: encoders(crate::config::Codec::H264),
        h265: encoders(crate::config::Codec::H265),
        generation,
    }
}

/// Look again in the background. A request made while a look is under way
/// makes it go round once more, so a camera plugged in meanwhile shows up.
pub fn refresh_catalog() {
    let Ok(mut s) = catalog_state().lock() else { return };
    if s.running || !s.released {
        // (Not yet released: it goes ahead when the engine is up.)
        s.again = true;
        return;
    }
    s.running = true;
    drop(s);
    let spawned = std::thread::Builder::new().name("device-catalog".into()).spawn(|| loop {
        let generation = catalog_state().lock().map(|s| s.current.generation + 1).unwrap_or(1);
        let found = std::sync::Arc::new(build_catalog(generation));
        let Ok(mut s) = catalog_state().lock() else { return };
        s.current = found;
        s.loaded = true;
        s.last = Some(std::time::Instant::now());
        if s.again {
            s.again = false;
        } else {
            s.running = false;
            return;
        }
    });
    if spawned.is_err() {
        if let Ok(mut s) = catalog_state().lock() {
            s.running = false;
        }
    }
}

/// The engine is up (or could not start): looking at the devices may begin,
/// and does so now if it was asked for or has never run.
pub fn release_catalog() {
    let go = match catalog_state().lock() {
        Ok(mut s) if !s.released => {
            s.released = true;
            let go = s.again || !s.loaded;
            s.again = false;
            go
        }
        _ => false,
    };
    if go {
        refresh_catalog();
    }
}

/// The devices last found (empty until the first look is done), starting a
/// background look when it has never run or is older than 30 s. Never waits.
pub fn catalog() -> std::sync::Arc<Catalog> {
    let (current, stale) = match catalog_state().lock() {
        Ok(s) => (s.current.clone(), !s.running && s.last.is_none_or(|t| t.elapsed() > CATALOG_MAX_AGE)),
        Err(_) => return Default::default(),
    };
    if stale {
        refresh_catalog();
    }
    current
}

/// The devices last found, without starting a look.
pub fn catalog_now() -> std::sync::Arc<Catalog> {
    catalog_state().lock().map(|s| s.current.clone()).unwrap_or_default()
}

/// True until the first look has finished, or while one is under way.
pub fn catalog_busy() -> bool {
    catalog_state().lock().map(|s| s.running || !s.loaded).unwrap_or(false)
}

/// How likely a sound input is the mic someone speaks into: a USB or
/// interface mic (2) before the computer's own (1), before virtual cables,
/// app loopbacks and a nearby phone (0). By name: that's all the systems
/// tell us.
pub fn mic_rank(name: &str) -> u8 {
    let n = name.to_lowercase();
    let virtual_ = ["blackhole", "loopback", "vb-audio", "vb-cable", "cable output", "voicemeeter", "soundflower", "stereo mix", "what u hear", "zoomaudio", "teams audio", "virtual", "iphone", "ipad", "aggregate", "multi-output", "monitor of"];
    let built_in = ["built-in", "builtin", "internal", "macbook", "imac", "mac mini", "mac studio", "realtek", "microphone array", "intel", "smart sound", "conexant", "synaptics", "cirrus", "default"];
    if virtual_.iter().any(|w| n.contains(w)) {
        0
    } else if built_in.iter().any(|w| n.contains(w)) {
        1
    } else {
        2
    }
}

/// The input a new show (or ＋ Add) should start with: the best ranked by
/// `mic_rank`, the first of equals (forensics guide #2: a laptop's own mic
/// isn't picked over a USB mic that's plugged in).
pub fn best_mic(devices: &[DeviceInfo]) -> Option<&DeviceInfo> {
    let best = devices.iter().map(|d| mic_rank(&d.name)).max()?;
    devices.iter().find(|d| mic_rank(&d.name) == best)
}

/// Match a device spec from the settings: exact name, partial name
/// (case-insensitive) or "#N" (1-based).
pub fn find<'a>(spec: &str, devices: &'a [DeviceInfo]) -> Result<&'a DeviceInfo> {
    let spec = spec.trim();
    let found = if let Some(n) = spec.strip_prefix('#') {
        n.trim().parse::<usize>().ok().and_then(|i| i.checked_sub(1)).and_then(|i| devices.get(i))
    } else {
        let want = spec.to_lowercase();
        devices
            .iter()
            .find(|d| d.name.to_lowercase() == want || d.id == spec)
            .or_else(|| devices.iter().find(|d| d.name.to_lowercase().contains(&want)))
    };
    found.ok_or_else(|| {
        let names: Vec<&str> = devices.iter().map(|d| d.name.as_str()).collect();
        anyhow!("no device matches \"{spec}\". Found: {}", if names.is_empty() { "none".into() } else { names.join(", ") })
    })
}

/// Summarise modes for display: "1920×1080@30/60, 1280×720@60 (+3 more)".
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn summarize(modes: &[Mode]) -> String {
    let mut parts: Vec<String> = modes
        .iter()
        .map(|m| {
            let rates: Vec<String> = m.fps.iter().map(|f| f.to_string()).collect();
            format!("{}×{}@{}", m.width, m.height, rates.join("/"))
        })
        .collect();
    let more = parts.len().saturating_sub(6);
    parts.truncate(6);
    let mut s = parts.join(", ");
    if more > 0 {
        s.push_str(&format!(" (+{more} more)"));
    }
    s
}

pub fn print_devices() {
    for (kind, title) in [(Kind::Video, "Video sources"), (Kind::Audio, "Audio inputs")] {
        println!("{title}:");
        let list = list(kind);
        if list.is_empty() {
            println!("  (none found)");
        }
        for (i, d) in list.iter().enumerate() {
            println!("  #{:<2} {}", i + 1, d.name);
            if !d.summary.is_empty() {
                println!("       {}", d.summary);
            }
        }
        println!();
    }
    println!("Also available: device = \"screen\" (screen capture) and device = \"test\" (test pattern / tone).");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(name: &str) -> DeviceInfo {
        DeviceInfo { name: name.into(), id: format!("id-{name}"), summary: String::new(), max_channels: 2, rate: 48000, modes: vec![] }
    }

    #[test]
    fn finding() {
        let list = vec![dev("FaceTime HD Camera"), dev("Cam Link 4K")];
        assert_eq!(find("cam link", &list).unwrap().name, "Cam Link 4K");
        assert_eq!(find("#1", &list).unwrap().name, "FaceTime HD Camera");
        assert_eq!(find("id-Cam Link 4K", &list).unwrap().name, "Cam Link 4K");
        assert!(find("#3", &list).is_err());
        assert!(find("Elgato", &list).is_err());
    }

    fn cam(name: &str, id: &str) -> DeviceInfo {
        DeviceInfo { name: name.into(), id: id.into(), summary: String::new(), max_channels: 0, rate: 0, modes: vec![] }
    }

    /// Three of the same camera: a name each, numbered by ID (not by the
    /// order the system lists them), and each one found by its own ID.
    #[test]
    fn same_named_cameras() {
        let mut list = vec![
            cam("CamStream 4K", "0x22000007ca2113"),
            cam("MacBook Pro Camera", "6C707041-05AC-0011-0008-000000000001"),
            cam("CamStream 4K", "0x23000007ca2113"),
            cam("CamStream 4K", "0x21000007ca2113"),
        ];
        number_alike(&mut list);
        let names: Vec<&str> = list.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["CamStream 4K (2)", "MacBook Pro Camera", "CamStream 4K (3)", "CamStream 4K"]);
        // By ID first…
        assert_eq!(find_camera("CamStream 4K", "0x23000007ca2113", &[], &list).unwrap().name, "CamStream 4K (3)");
        // …by name when that ID isn't plugged in (moved to another port).
        assert_eq!(find_camera("CamStream 4K (2)", "0x99000007ca2113", &[], &list).unwrap().id, "0x22000007ca2113");
        // Settings from before IDs were saved: the first one, as before.
        assert_eq!(find_camera("CamStream 4K", "", &[], &list).unwrap().id, "0x21000007ca2113");
        assert_eq!(chosen("CamStream 4K", "0x22000007ca2113", &list).unwrap().name, "CamStream 4K (2)");
        assert_eq!(chosen("CamStream 4K (3)", "", &list).unwrap().id, "0x23000007ca2113");
        assert!(chosen("Elgato", "", &list).is_none());
        // A camera really called "X (2)" keeps its name.
        let mut odd = vec![cam("X", "b"), cam("X (2)", "z"), cam("X", "a")];
        number_alike(&mut odd);
        let names: Vec<&str> = odd.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["X (3)", "X (2)", "X"]);
    }

    #[test]
    fn new_sources_start_at_the_programme_rate() {
        let mode = |w, h, fps: &[u32]| Mode { width: w, height: h, fps: fps.to_vec(), mjpeg_only: false };
        let card = [mode(3840, 2160, &[24, 25, 30]), mode(1920, 1080, &[25, 30, 50, 60])];
        assert_eq!(starting_fps(25, &card, (1920, 1080)), 25);
        assert_eq!(starting_fps(50, &card, (1920, 1080)), 50);
        assert_eq!(starting_fps(50, &card, (3840, 2160)), 30, "the nearest it has at that size");
        assert_eq!(starting_fps(25, &[mode(1920, 1080, &[24, 30])], (1920, 1080)), 24);
        // A size it doesn't list: any of its rates.
        assert_eq!(starting_fps(60, &card, (1280, 720)), 60);
        // No device (a screen, a network feed): the programme's.
        assert_eq!(starting_fps(25, &[], (1920, 1080)), 25);
    }

    /// A 4K card asked for 30 fps that has 4K only at 25 (and 1080p at
    /// 30/60) stays 4K; the rate decides only between formats of one size.
    #[test]
    fn camera_formats_size_before_rate() {
        // (size, has 30 fps, quality)
        let formats = [((3840, 2160), false, 2), ((1920, 1080), true, 2), ((1280, 720), true, 2)];
        let best = |want: (u32, u32), list: &[((u32, u32), bool, u8)]| list.iter().max_by_key(|f| format_rank(f.0, want, f.1, f.2)).map(|f| (f.0, f.1, f.2));
        assert_eq!(best((3840, 2160), &formats).unwrap().0, (3840, 2160));
        assert_eq!(best((1920, 1080), &formats).unwrap().0, (1920, 1080));
        // No exact size: the smallest larger one, rate or not.
        assert_eq!(best((2560, 1440), &formats).unwrap().0, (3840, 2160));
        // Nothing large enough: the largest.
        assert_eq!(best((7680, 4320), &formats).unwrap().0, (3840, 2160));
        // Same size: the one with the rate, then the better quality.
        let same = [((1920, 1080), false, 2), ((1920, 1080), true, 0), ((1920, 1080), true, 1)];
        assert_eq!(best((1920, 1080), &same), Some(((1920, 1080), true, 1)));
    }

    /// Three capture cards' sound inputs, all called the same: numbered like
    /// the cameras, each found by its own ID, and settings saved before (a
    /// name, no ID) still open the first one.
    #[test]
    fn same_named_sound_inputs() {
        let raw = vec![
            cam("CamStream 4K", "coreaudio:AppleUSBAudioEngine:CamStream:4K:22000000:1"),
            cam("MacBook Pro Microphone", "coreaudio:BuiltInMicrophoneDevice"),
            cam("CamStream 4K", "coreaudio:AppleUSBAudioEngine:CamStream:4K:23000000:1"),
            cam("CamStream 4K", "coreaudio:AppleUSBAudioEngine:CamStream:4K:21000000:1"),
        ];
        let mut list = raw.clone();
        number_alike(&mut list);
        let names: Vec<&str> = list.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["CamStream 4K (2)", "MacBook Pro Microphone", "CamStream 4K (3)", "CamStream 4K"]);
        let id = |n: &str| list.iter().find(|d| d.name == n).unwrap().id.clone();
        let all: Vec<String> = ["CamStream 4K", "CamStream 4K (2)", "CamStream 4K (3)"].iter().map(|n| id(n)).collect();
        let others = |mine: &str| all.iter().filter(|i| *i != mine).cloned().collect::<Vec<_>>();
        // Each by its own ID.
        for n in ["CamStream 4K", "CamStream 4K (2)", "CamStream 4K (3)"] {
            assert_eq!(find_input(n, &id(n), &others(&id(n)), &list).unwrap().name, n);
        }
        // Saved before IDs were: the first one, as before.
        assert_eq!(find_input("CamStream 4K", "", &[], &list).unwrap().name, "CamStream 4K");
        assert_eq!(find_input("CamStream 4K (3)", "", &[], &list).unwrap().name, "CamStream 4K (3)");
        // A device that moved to another port (a new ID) is found by name.
        assert_eq!(find_input("MacBook Pro Microphone", "coreaudio:old", &all, &list).unwrap().name, "MacBook Pro Microphone");
        // Card 1 unplugged: card 2 is renumbered to card 1's name, but card
        // 1's input doesn't open card 2's sound, and card 2's still does.
        let mut gone: Vec<DeviceInfo> = raw.iter().filter(|d| d.id != id("CamStream 4K")).cloned().collect();
        number_alike(&mut gone);
        assert!(find_input("CamStream 4K", &id("CamStream 4K"), &others(&id("CamStream 4K")), &gone).is_err());
        assert_eq!(find_input("CamStream 4K (2)", &id("CamStream 4K (2)"), &others(&id("CamStream 4K (2)")), &gone).unwrap().id, id("CamStream 4K (2)"));
    }

    /// Three identical cards, each saved by its own source. One comes
    /// out: the others are renumbered, and its source must not pick up
    /// another source's card by name (it waits for its own).
    #[test]
    fn an_unplugged_card_doesnt_take_another_sources_camera() {
        let ids = ["0x21000007ca2113", "0x22000007ca2113", "0x23000007ca2113"];
        let plugged = |gone: &[&str]| {
            let mut v: Vec<DeviceInfo> = ids.iter().filter(|i| !gone.contains(i)).map(|i| cam("CamStream 4K", i)).collect();
            v.push(cam("MacBook Pro Camera", "built-in"));
            number_alike(&mut v);
            v
        };
        // The sources as saved with all three in: (name, ID).
        let all = plugged(&[]);
        let saved: Vec<(String, String)> = ids.iter().map(|i| (all.iter().find(|d| d.id == *i).unwrap().name.clone(), i.to_string())).collect();
        assert_eq!(saved.iter().map(|s| s.0.as_str()).collect::<Vec<_>>(), ["CamStream 4K", "CamStream 4K (2)", "CamStream 4K (3)"]);
        let pick = |list: &[DeviceInfo], k: usize| {
            let others: Vec<String> = saved.iter().enumerate().filter(|(j, _)| *j != k).map(|(_, s)| s.1.clone()).collect();
            find_camera(&saved[k].0, &saved[k].1, &others, list).map(|d| d.id.clone()).ok()
        };
        for gone in 0..3 {
            let list = plugged(&[ids[gone]]);
            for (k, id) in ids.iter().enumerate() {
                let want = (k != gone).then(|| id.to_string());
                assert_eq!(pick(&list, k), want, "card {} out: source {}", gone + 1, k + 1);
            }
        }
        // Two out at once (a hub dropping): still nobody shows another's.
        let list = plugged(&[ids[0], ids[1]]);
        assert_eq!((pick(&list, 0), pick(&list, 1), pick(&list, 2)), (None, None, Some(ids[2].to_string())));
        // Card 1 moved to a new port (a new ID nobody has saved): found, as before.
        let mut moved = plugged(&[ids[0]]);
        moved.push(cam("CamStream 4K", "0x24000007ca2113"));
        number_alike(&mut moved);
        assert_eq!(pick(&moved, 0).as_deref(), Some("0x24000007ca2113"));
        assert_eq!(pick(&moved, 1).as_deref(), Some(ids[1]));
        // And a camera on its own that moved port, by its name.
        let solo = vec![cam("Elgato Facecam", "new")];
        assert_eq!(find_camera("Elgato Facecam", "old", &["other".into()], &solo).unwrap().id, "new");
        assert_eq!(unnumbered("CamStream 4K (12)"), "CamStream 4K");
        assert_eq!(unnumbered("Cam (left)"), "Cam (left)");
    }
}

#[cfg(test)]
mod mic_tests {
    use super::*;

    fn dev(name: &str) -> DeviceInfo {
        DeviceInfo { name: name.into(), id: name.into(), summary: String::new(), max_channels: 1, rate: 48_000, modes: Vec::new() }
    }

    /// The USB mic, not the laptop's own, and never a loopback first.
    #[test]
    fn picks_the_usb_mic() {
        let mac = [dev("MacBook Pro Microphone"), dev("BlackHole 2ch"), dev("Yeti Stereo Microphone")];
        assert_eq!(best_mic(&mac).unwrap().name, "Yeti Stereo Microphone");
        let win = [dev("Microphone Array (Realtek(R) Audio)"), dev("Microphone (Shure MV7)"), dev("CABLE Output (VB-Audio Virtual Cable)")];
        assert_eq!(best_mic(&win).unwrap().name, "Microphone (Shure MV7)");
        let alone = [dev("iPhone Microphone"), dev("MacBook Air Microphone")];
        assert_eq!(best_mic(&alone).unwrap().name, "MacBook Air Microphone");
        assert_eq!(best_mic(&[dev("BlackHole 2ch")]).unwrap().name, "BlackHole 2ch");
        assert!(best_mic(&[]).is_none());
        assert_eq!(mic_rank("Scarlett 2i2 USB"), 2);
        assert_eq!(mic_rank("ASIO: Focusrite USB ASIO"), 2);
    }
}
