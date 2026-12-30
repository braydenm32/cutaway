//! Cutaway: record many video sources at once (one file each), switch a
//! composited program feed live, stream it, and record audio from an
//! interface/DAW alongside — a software take on hardware like the
//! RØDECaster Video.
//!
//! Everything is built in: capture, GPU compositing, encoding, file
//! writing and streaming need nothing installed besides the app.

// Windows: an app, not a console program (no black window behind it).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod computer;
mod config;
mod control;
mod crash;
mod devices;
mod engine;
mod forget;
mod logging;
mod media;
mod net;
mod platform;
mod recovery;
mod region;
mod report;
mod scene;
mod secrets;
mod settings;
mod standins;
mod ui;
mod util;

/// Tests on Windows: an access violation takes the whole test run down
/// without saying which test caused it. libtest names each test's thread
/// after the test, so a first-chance exception handler can say.
#[cfg(all(test, windows))]
mod crash_report {
    use std::ffi::c_void;
    use std::io::Write;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[repr(C)]
    struct ExceptionRecord {
        code: u32,
        flags: u32,
        next: *mut ExceptionRecord,
        address: *mut c_void,
        params: u32,
        info: [usize; 15],
    }

    #[repr(C)]
    struct ExceptionPointers {
        record: *mut ExceptionRecord,
        context: *mut c_void,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AddVectoredExceptionHandler(first: u32, handler: unsafe extern "system" fn(*mut ExceptionPointers) -> i32) -> *mut c_void;
    }

    static SEEN: AtomicU32 = AtomicU32::new(0);

    unsafe extern "system" fn handler(p: *mut ExceptionPointers) -> i32 {
        // SAFETY: Windows passes valid exception pointers to the handler.
        let rec = unsafe { &*(*p).record };
        if rec.code == 0xC000_0005 && SEEN.fetch_add(1, Ordering::Relaxed) < 3 {
            let what = if rec.info[0] == 0 { "reading" } else if rec.info[0] == 1 { "writing" } else { "running" };
            let thread = std::thread::current();
            let mut err = std::io::stderr().lock();
            let _ = writeln!(err, "\n*** crash: access violation {what} {:#x} at {:p}, in test thread {:?}", rec.info[1], rec.address, thread.name());
            let _ = err.flush();
            let _ = writeln!(err, "{}", std::backtrace::Backtrace::force_capture());
            let _ = err.flush();
        }
        0 // keep searching: this only reports
    }

    extern "C" fn install() {
        // SAFETY: registers a handler that only reads the record and prints.
        unsafe {
            AddVectoredExceptionHandler(1, handler);
        }
    }

    // Runs when the test program starts, before main.
    #[used]
    #[unsafe(link_section = ".CRT$XCU")]
    static INSTALL: extern "C" fn() = install;
}

use crate::util::LockExt;
use anyhow::{Context, Result};
use clap::Parser;
use config::{AudioConfig, Config, SourceConfig, TransitionMode};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Parser, Debug)]
#[command(name = "cutaway", version, about = "Multi-camera ISO recorder and live switcher")]
struct Args {
    /// Settings file. Created with your detected devices on first run.
    #[arg(long)]
    config: Option<PathBuf>,

    /// List cameras, capture cards and audio inputs, then exit.
    #[arg(long)]
    list_devices: bool,

    /// Make the key that signs updates (once, kept off line), print its
    /// public half, then exit.
    #[arg(long, value_name = "FILE")]
    make_update_key: Option<PathBuf>,

    /// Sign a release's SHA256SUMS.txt (writes SHA256SUMS.txt.sig beside
    /// it) with the key given by --key, then exit.
    #[arg(long, value_name = "SHA256SUMS.txt", requires = "key")]
    sign_update: Option<PathBuf>,

    /// The update key, for --sign-update.
    #[arg(long, value_name = "FILE")]
    key: Option<PathBuf>,

    /// Show which video/audio encoders this machine will use, then exit.
    #[arg(long)]
    probe_encoders: bool,

    /// Create the settings file if needed (auto-detecting devices), print it (without its keys and passwords) and exit.
    #[arg(long)]
    init: bool,

    /// Use N test pictures and a test tone instead of real devices.
    #[arg(long, value_name = "N")]
    demo: Option<usize>,

    /// Run without a window: record a take of --seconds and exit.
    #[arg(long)]
    headless: bool,

    /// Length of the headless take, in seconds.
    #[arg(long, default_value_t = 10.0)]
    seconds: f64,

    /// In headless mode, go to the next scene every this many seconds
    /// (alternating cuts and mixes).
    #[arg(long)]
    switch_every: Option<f64>,

    /// In headless mode, also go live to the destinations in Settings.
    #[arg(long)]
    stream: bool,

    /// Add a stream destination just for this run (rtmp://server/app/key,
    /// rtmps://... or srt://host:port). Can be given more than once.
    #[arg(long, value_name = "URL")]
    stream_to: Vec<String>,

    /// In headless mode, don't record (stream only).
    #[arg(long)]
    no_record: bool,

    /// In headless mode, drop a marker at every scene change.
    #[arg(long)]
    markers: bool,

    /// Measure lip sync (clap once within --seconds), print the delays it
    /// suggests and exit.
    #[arg(long)]
    measure_sync: bool,

    /// Test hook: end the stream halfway through and go live again.
    #[arg(long, hide = true)]
    restream_test: bool,

    /// Scripted UI actions, for automated screenshots.
    #[arg(long, hide = true)]
    ui_test: bool,

    /// Windows: install the virtual camera (run elevated by Cutaway).
    #[arg(long, hide = true)]
    vcam_install: bool,

    /// Windows: remove the virtual camera (run elevated by Cutaway).
    #[arg(long, hide = true)]
    vcam_uninstall: bool,
}

fn main() {
    // Started from a terminal on Windows: print there (--list-devices etc.).
    #[cfg(windows)]
    platform::win::attach_console();
    if let Err(e) = run() {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

/// The settings file can't be read (edited by hand, or written by a newer
/// version): keep a copy, say what's wrong and offer fresh settings.
fn settings_unreadable(path: &std::path::Path, e: &anyhow::Error) -> Result<Config> {
    eprintln!("error: {e:#}");
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "cutaway".into());
    let copy = path.with_file_name(format!("{stem} (couldn't open {}).toml", chrono::Local::now().format("%Y-%m-%d %H-%M-%S")));
    let kept = std::fs::copy(path, &copy).is_ok();
    if kept {
        secure_copy(&copy);
    }
    let why = format!("{:#}", e.root_cause());
    let mut text = format!("Cutaway couldn't read its settings file:\n\n{why}\n\n");
    if kept {
        text.push_str(&format!("A copy is kept as \"{}\", next to it, so nothing is lost. ", copy.file_name().unwrap_or_default().to_string_lossy()));
    }
    text.push_str("Your saved shows are still there (switch to one from the show list).");
    let fresh = "Start with fresh settings";
    let answer = rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title("Cutaway")
        .set_description(text)
        .set_buttons(rfd::MessageButtons::OkCancelCustom(fresh.into(), "Quit".into()))
        .show();
    let go = match answer {
        rfd::MessageDialogResult::Custom(s) => s == fresh,
        rfd::MessageDialogResult::Ok | rfd::MessageDialogResult::Yes => true,
        _ => false,
    };
    // Without a copy, fresh settings would overwrite the only one.
    anyhow::ensure!(go && kept, "{e:#}");
    let cfg = auto_config();
    cfg.save(path)?;
    eprintln!("Started with fresh settings; the old file is {}", copy.display());
    Ok(cfg)
}

/// A kept copy's passwords go in the Keychain, like the settings' own.
fn secure_copy(copy: &std::path::Path) {
    match Config::secure_unreadable(copy) {
        Ok(true) => eprintln!("{}: its passwords are in the {} now", copy.display(), secrets::place()),
        Ok(false) => {}
        Err(e) => eprintln!("{}: its passwords stay in it ({e:#})", copy.display()),
    }
}

fn run() -> Result<()> {
    // --version (as the updater asks a new version) answers without touching
    // the log.
    if std::env::args().skip(1).any(|a| a == "--version" || a == "-V") {
        Args::parse();
    }
    logging::init();
    let args = Args::parse();

    if let Some(path) = &args.make_update_key {
        let public = net::signing::make_key(path)?;
        println!("Made the update key: {}", path.display());
        println!("Keep that file private and off line. Its public key, to build into Cutaway:");
        println!("{public}");
        return Ok(());
    }
    if let (Some(sums), Some(key)) = (&args.sign_update, &args.key) {
        let (sig, note) = net::signing::sign_file(sums, key)?;
        println!("Signed: {}", sig.display());
        if let Some(n) = note {
            println!("Note: {n}");
        }
        return Ok(());
    }

    if args.list_devices {
        devices::print_devices();
        return Ok(());
    }

    #[cfg(windows)]
    if args.vcam_install || args.vcam_uninstall {
        return platform::win::vcam::install_elevated(args.vcam_uninstall).context("virtual camera");
    }

    // One Cutaway at a time (held until it exits). Test pictures and
    // scripted screenshots don't take it: they run beside another copy,
    // and only rescue takes when no other copy is running.
    let trial = args.demo.is_some() || args.ui_test;
    let instance = if args.init || args.probe_encoders { Instance::Unknown } else { lock_instance(!trial) };
    if matches!(instance, Instance::Another) && !trial {
        let text = "Cutaway is already open.";
        eprintln!("{text}");
        if !(args.headless || args.measure_sync) {
            let where_ = if cfg!(target_os = "macos") { "Dock" } else { "taskbar" };
            rfd::MessageDialog::new().set_level(rfd::MessageLevel::Info).set_title("Cutaway").set_description(format!("{text} Switch to it from the {where_}.")).set_buttons(rfd::MessageButtons::Ok).show();
            return Ok(());
        }
        anyhow::bail!("{text}");
    }
    // A take without its Take.txt may be one another copy is recording:
    // only rescued when no other copy is running. Without the lock held
    // (a trial run, or no lock could be made), a take still being written
    // to is left alone too.
    let rescue = match instance {
        Instance::Another => None,
        Instance::Only(Some(_)) => Some(recovery::Care::Holding),
        _ => Some(recovery::Care::Careful),
    };

    let cfg_path = args.config.clone().unwrap_or_else(config::default_config_path);
    let first_run = args.demo.is_none() && !cfg_path.exists();
    if args.demo.is_none() {
        // Inputs' passwords from an older version go in the Keychain.
        for file in std::iter::once(cfg_path.clone()).chain(control::profiles::files(&config::profiles_dir(&cfg_path))) {
            if file.exists() {
                match Config::secure_file(&file) {
                    Ok(true) => eprintln!("{}: its passwords are in the {} now", file.display(), secrets::place()),
                    Ok(false) => {}
                    Err(e) => eprintln!("{}: its passwords stay in it ({e:#})", file.display()),
                }
            }
        }
        // (And from the copies an older version kept.)
        Config::kept_copies(&cfg_path).iter().for_each(|c| secure_copy(c));
    }
    let mut cfg = if let Some(n) = args.demo {
        demo_config(n)
    } else if cfg_path.exists() {
        match Config::load(&cfg_path) {
            Ok(cfg) => cfg,
            // Nobody reads the log at the start of a show: say so on screen.
            Err(e) if logging::started_from_desktop() && !args.ui_test => settings_unreadable(&cfg_path, &e)?,
            Err(e) => return Err(e),
        }
    } else {
        let cfg = auto_config();
        cfg.save(&cfg_path)?;
        eprintln!("Created settings file {}", cfg_path.display());
        cfg
    };
    if args.demo.is_none() {
        // The remote and the devices are this computer's, whichever show is open.
        computer::Computer::start(&mut cfg, &cfg_path);
    }
    // The remote always has a PIN: one is made (and kept) for settings
    // from before that.
    let made_pin = cfg.remote.ensure_pin() && args.demo.is_none();
    if made_pin {
        cfg.save(&cfg_path)?;
        eprintln!("Made a PIN for the remote (see More › Remote control)");
    }
    if args.demo.is_some() {
        // Keep demo output next to the real recordings but don't overwrite settings.
        if let Ok(real) = Config::load(&cfg_path) {
            cfg.output.folder = real.output.folder;
        }
    }

    if args.init {
        println!("Settings: {}", cfg_path.display());
        println!("{}", cfg.shown_text()?);
        return Ok(());
    }

    if args.probe_encoders {
        for line in engine::encode::probe_report() {
            println!("{line}");
        }
        return Ok(());
    }

    for (i, url) in args.stream_to.iter().enumerate() {
        let srt = url.to_lowercase().starts_with("srt://");
        cfg.streaming.destinations.push(config::StreamDestination {
            name: format!("Command line {}", i + 1),
            service: if srt { config::Service::Srt } else { config::Service::CustomRtmp },
            server: url.clone(),
            key: String::new(),
            enabled: true,
            vertical: false,
        });
    }

    // Camera/microphone prompts (first launch only); answered in the background.
    platform::request_permissions();

    // Takes a crash left unfinished are repaired first: here for the
    // command line, in the background (with a progress card) in the window.
    if let (true, Some(care)) = (args.measure_sync || args.headless, rescue) {
        for folder in recovery::folders(&cfg) {
            for take in recovery::recover_unfinished(&folder, care) {
                eprintln!("Recovered an unfinished recording: {}", take.display());
            }
        }
    }
    if args.measure_sync {
        return measure_sync(&cfg, args.seconds);
    }
    if args.headless {
        let stream = args.stream || !args.stream_to.is_empty();
        return headless(&cfg, args.seconds, args.switch_every, stream, !args.no_record, args.restream_test, args.markers);
    }

    // With --demo, edits from the UI shouldn't overwrite the real settings.
    let save_path = if args.demo.is_some() { None } else { Some(cfg_path) };
    // Whether it closed unexpectedly last time: only asked about when there's
    // an address to write to, and only noticed by the one copy that's open.
    let mut crashed = crash::support_address().is_some() && !trial && rescue == Some(recovery::Care::Holding) && crash::started();
    if args.ui_test && std::env::var_os("CUTAWAY_UI_TEST_CRASH").is_some() {
        // For screenshots: as if it had, with a made-up address.
        crash::use_test_address("support@example.com");
        crashed = true;
    }
    let r = ui::run(cfg, save_path, args.ui_test, made_pin && !first_run, first_run, rescue, crashed);
    // Remove my settings and keys: now the window has saved its last.
    forget::run_if_wanted();
    drop(instance);
    r
}

/// Whether this is the only Cutaway running for this user.
enum Instance {
    /// It is. With the file, the lock is held as long as it stays open (the
    /// OS lets go of it when Cutaway ends, even in a crash); without, it
    /// was only looked at.
    Only(Option<std::fs::File>),
    /// Another copy holds the lock.
    Another,
    /// No lock could be made (a folder that can't be written, a file
    /// system without locks): carry on as before.
    Unknown,
}

/// Takes the lock (`hold`), or only looks whether another copy has it.
fn lock_instance(hold: bool) -> Instance {
    let dir = lock_dir();
    let _ = std::fs::create_dir_all(&dir);
    let Ok(file) = std::fs::OpenOptions::new().create(true).write(true).truncate(false).open(dir.join("cutaway.lock")) else { return Instance::Unknown };
    match file.try_lock() {
        Ok(()) => Instance::Only(hold.then_some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Instance::Another,
        Err(e) => {
            eprintln!("couldn't check for another Cutaway: {e}");
            Instance::Unknown
        }
    }
}

/// A folder on this computer for the lock: not the settings folder, which
/// may roam with the user (a network home), where a copy open on another
/// computer would stop this one starting.
fn lock_dir() -> PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if cfg!(windows) {
        var("LOCALAPPDATA").unwrap_or_else(std::env::temp_dir).join("Cutaway")
    } else if cfg!(target_os = "macos") {
        config::home_dir().join("Library/Caches/Cutaway")
    } else {
        var("XDG_RUNTIME_DIR").or_else(|| var("XDG_CACHE_HOME")).unwrap_or_else(|| config::home_dir().join(".cache")).join("cutaway")
    }
}

/// Listen for a clap and print the delays that would line everything up.
fn measure_sync(cfg: &Config, seconds: f64) -> Result<()> {
    let engine = engine::Engine::start(cfg, Arc::new(|| {}))?;
    std::thread::sleep(Duration::from_millis(1500));
    println!("Clap once, sharply, where every camera can see it ({seconds:.0} s)…");
    let job = engine.measure_sync(seconds as f32);
    while job.result.lock_ok().is_none() {
        std::thread::sleep(Duration::from_millis(100));
    }
    let r = job.result.lock_ok().clone().unwrap();
    if let Some(p) = &r.problem {
        println!("Problem: {p}");
    }
    for (kind, items) in [("Video", &r.video), ("Audio", &r.audio)] {
        for i in items {
            let found = if i.event.is_some() { format!("found (clarity {:.0})", i.confidence) } else { "not found".into() };
            println!("{kind:5}  {:<20} {found:<20} delay {} ms -> {} ms", i.name, i.current_ms, i.suggested_ms);
        }
    }
    Ok(())
}

/// First-run settings from whatever is plugged in.
fn auto_config() -> Config {
    let mut cfg = Config::new_show();
    let video = devices::list(devices::Kind::Video);
    for (i, d) in video.iter().take(8).enumerate() {
        // Two of the same camera (or names alike in their first letters)
        // still get names of their own.
        let base = short_name(&d.name, i);
        let mut name = base.clone();
        let mut n = 2;
        while cfg.sources.iter().any(|s| s.name.eq_ignore_ascii_case(&name)) {
            name = format!("{base} {n}");
            n += 1;
        }
        cfg.sources.push(SourceConfig {
            name,
            device: d.name.clone(),
            device_id: d.id.clone(),
            fps: devices::starting_fps(cfg.program.fps, &d.modes, (1920, 1080)),
            ..Default::default()
        });
    }
    if cfg.sources.is_empty() {
        cfg.sources = standins::made(cfg.program.fps);
    }
    // The mic you speak into: a USB mic before the laptop's own (forensics
    // guide #2). The guide says which one it is.
    let audio = devices::list(devices::Kind::Audio);
    if let Some(d) = devices::best_mic(&audio) {
        cfg.audio.push(AudioConfig { name: config::audio_input_name(&d.name), device: d.name.clone(), device_id: d.id.clone(), ..Default::default() });
    }
    cfg
}

fn short_name(device: &str, i: usize) -> String {
    let n: String = device.chars().take(18).collect();
    if n.trim().is_empty() { format!("Camera {}", i + 1) } else { n.trim().to_string() }
}

fn demo_config(n: usize) -> Config {
    let mut cfg = Config::default();
    for i in 0..n.clamp(1, 16) {
        cfg.sources.push(SourceConfig { name: format!("Cam {}", i + 1), device: "test".into(), ..Default::default() });
    }
    cfg.audio.push(AudioConfig { name: "Mic".into(), device: "test".into(), ..Default::default() });
    cfg
}

fn headless(cfg: &Config, seconds: f64, switch_every: Option<f64>, stream: bool, record: bool, restream: bool, markers: bool) -> Result<()> {
    let engine = engine::Engine::start(cfg, Arc::new(|| {}))?;
    println!("{} | {}", engine.encoder_description(), engine.info.compositor);
    std::thread::sleep(Duration::from_millis(800));
    if record {
        engine.start_recording()?;
    }
    if stream {
        engine.start_stream()?;
    }
    let scenes = cfg.effective_scenes();
    let start = Instant::now();
    let mut next_switch = switch_every;
    let mut next_report = 2.0;
    let mut restream_at = if restream { Some(seconds / 2.0) } else { None };
    let mut n = 0usize;
    while start.elapsed().as_secs_f64() < seconds {
        std::thread::sleep(Duration::from_millis(20));
        let t = start.elapsed().as_secs_f64();
        if let (Some(at), Some(every)) = (next_switch, switch_every) {
            if t >= at && !scenes.is_empty() {
                n += 1;
                let scene = &scenes[n % scenes.len()];
                let mode = if n.is_multiple_of(2) { TransitionMode::Cut } else { TransitionMode::Mix };
                println!("[{t:6.2}s] {} ({mode:?})", scene.name);
                engine.take_scene(scene, mode, cfg.transition.duration_ms);
                if markers && record {
                    engine.add_marker(Some(scene.name.clone()))?;
                }
                next_switch = Some(at + every);
            }
        }
        if restream_at.is_some_and(|at| t >= at) {
            restream_at = None;
            println!("[{t:6.2}s] ending the stream and going live again");
            engine.stop_stream();
            while engine.status.lock_ok().stream.stopping {
                std::thread::sleep(Duration::from_millis(20));
            }
            engine.start_stream()?;
        }
        let st = engine.status.lock_ok();
        if let Some(f) = &st.fatal {
            anyhow::bail!("engine failed: {f}");
        }
        if let Some(f) = &st.rec_failed {
            anyhow::bail!("recording failed: {f}");
        }
        if stream && t >= next_report {
            next_report += 2.0;
            let line: Vec<String> = st
                .stream
                .destinations
                .iter()
                .map(|d| format!("{}: {} {:.0} kbps", d.name, engine::streamer::describe(&d.state), d.kbps))
                .collect();
            println!("[{t:6.2}s] stream  {}", line.join(" | "));
        }
    }
    if stream {
        engine.stop_stream();
    }
    if record {
        engine.stop_recording();
    }
    engine.wait_finalized();
    if let Some(h) = engine::guests::started_hub() {
        h.shutdown();
    }
    // Stream shutdown runs in the background too; give it a moment.
    let deadline = Instant::now() + Duration::from_secs(8);
    while engine.is_streaming() || engine.status.lock_ok().stream.stopping {
        if Instant::now() > deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // (And the scheduled YouTube event is ended, if it had one.)
    engine.youtube_event.closing();
    if !engine.youtube_event.wait_ended(Duration::from_secs(20)) {
        println!("  The YouTube event may still be open: look in YouTube Studio.");
    }
    for text in engine.youtube_event.take_news().into_iter().filter_map(|n| n.say.map(|(text, _)| text).or(n.log)) {
        println!("  {text}");
    }
    let st = engine.status.lock_ok();
    for line in st.log.iter().filter(|l| l.level != engine::LogLevel::Info) {
        println!("  {:?}: {}", line.level, line.text);
    }
    if record {
        let report = st.last_take.clone().context("take was not finalized")?;
        for (f, size) in &report.files {
            println!("  {}  {}", util::human_size(*size), f.display());
        }
        // Repeated program frames only mean this computer couldn't draw
        // every frame in time (a CI runner has no graphics card); the files
        // still stay in time, so they're noted, not a failure.
        let (notes, problems): (Vec<&String>, Vec<&String>) = report.problems.iter().partition(|p| engine::recorder::is_repeat_note(p));
        for n in notes {
            println!("  note: {n}");
        }
        if !problems.is_empty() {
            anyhow::bail!("take finished with problems: {}", problems.iter().map(|p| p.as_str()).collect::<Vec<_>>().join("; "));
        }
    }
    Ok(())
}
