//! A log file, so problems can be diagnosed when Cutaway runs as an app
//! (with no terminal to print to), and a full record of any crash.
//!
//! macOS: ~/Library/Logs/Cutaway/Cutaway.log (also visible in Console.app).
//! Windows: %LOCALAPPDATA%\Cutaway\Logs\Cutaway.log.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

static PATH: OnceLock<PathBuf> = OnceLock::new();
/// Standard error is the log file (launched as an app, not from a terminal).
static STDERR_IS_LOG: AtomicBool = AtomicBool::new(false);

fn default_path() -> PathBuf {
    if cfg!(target_os = "macos") {
        crate::config::home_dir().join("Library/Logs/Cutaway/Cutaway.log")
    } else if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::config::home_dir().join("AppData").join("Local"))
            .join("Cutaway")
            .join("Logs")
            .join("Cutaway.log")
    } else {
        crate::config::default_config_path().with_file_name("cutaway.log")
    }
}

pub fn path() -> PathBuf {
    PATH.get().cloned().unwrap_or_else(default_path)
}

fn append(text: &str) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path()) {
        let _ = writeln!(f, "{text}");
    }
}

/// Logs are kept for this long.
const KEEP_LOGS: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 3600);

fn older_than_a_month(t: std::time::SystemTime) -> bool {
    t.elapsed().is_ok_and(|age| age > KEEP_LOGS)
}

/// Keep one previous log; don't grow forever, or keep anything (guests'
/// names, file paths) for longer than a month.
fn set_aside_when_due(path: &Path, previous: &Path) {
    let started = fs::metadata(path).ok().and_then(|m| m.created().or_else(|_| m.modified()).ok());
    let due = fs::metadata(path).map(|m| m.len() > 5_000_000).unwrap_or(false) || started.is_some_and(older_than_a_month);
    if due && fs::rename(path, previous).is_ok() {
        // Windows gives a file made again under the same name the old one's
        // creation date, so a new log would be a month old at once.
        #[cfg(windows)]
        if let Ok(f) = OpenOptions::new().create(true).append(true).open(path) {
            use std::os::windows::fs::FileTimesExt;
            let _ = f.set_times(fs::FileTimes::new().set_created(std::time::SystemTime::now()));
        }
    }
}

/// Set up the log file and the crash handler. Call first thing.
pub fn init() {
    let path = default_path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let previous = path.with_extension("previous.log");
    set_aside_when_due(&path, &previous);
    if fs::metadata(&previous).and_then(|m| m.modified()).is_ok_and(older_than_a_month) {
        let _ = fs::remove_file(&previous);
    }
    let _ = PATH.set(path.clone());

    // Started from Finder/Dock or the Start menu: everything normally
    // printed goes to the file.
    #[cfg(windows)]
    {
        use std::io::IsTerminal;
        if !std::io::stderr().is_terminal() {
            if let Ok(f) = OpenOptions::new().create(true).append(true).open(&path) {
                use std::os::windows::io::IntoRawHandle;
                let h = windows::Win32::Foundation::HANDLE(f.into_raw_handle());
                // SAFETY: the handle stays open for the life of the process.
                if unsafe { windows::Win32::System::Console::SetStdHandle(windows::Win32::System::Console::STD_ERROR_HANDLE, h) }.is_ok() {
                    STDERR_IS_LOG.store(true, Ordering::Relaxed);
                }
            }
        }
    }
    #[cfg(unix)]
    unsafe {
        if libc::isatty(2) == 0 {
            if let Ok(f) = OpenOptions::new().create(true).append(true).open(&path) {
                use std::os::fd::AsRawFd;
                if libc::dup2(f.as_raw_fd(), 2) >= 0 {
                    STDERR_IS_LOG.store(true, Ordering::Relaxed);
                }
            }
        }
    }
    let banner = format!(
        "\n=== Cutaway {} started {} ({} {}) ===",
        env!("CARGO_PKG_VERSION"),
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    if STDERR_IS_LOG.load(Ordering::Relaxed) {
        eprintln!("{banner}");
    } else {
        append(&banner);
    }

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current().name().unwrap_or("unnamed").to_string();
        let backtrace = std::backtrace::Backtrace::force_capture();
        let text = format!("INTERNAL ERROR in thread '{thread}': {info}\n{backtrace}");
        if STDERR_IS_LOG.load(Ordering::Relaxed) {
            eprintln!("{text}");
        } else {
            append(&text);
            default_hook(info);
        }
    }));
}

/// Started from Finder/Dock or the Start menu (what's printed goes to the
/// log, where nobody sees it).
pub fn started_from_desktop() -> bool {
    STDERR_IS_LOG.load(Ordering::Relaxed)
}

/// Write a line to the log (for problems outside the engine's own log,
/// e.g. a controller sending a command Cutaway doesn't know).
pub fn note(text: &str) {
    let line = format!("{} {text}", chrono::Local::now().format("%H:%M:%S"));
    if STDERR_IS_LOG.load(Ordering::Relaxed) {
        eprintln!("{line}");
    } else {
        append(&line);
    }
}

/// Show the log file in Finder (or the folder in the file manager).
pub fn reveal() {
    reveal_file(&path());
}

/// Show a file in Finder or Explorer (or its folder in the file manager).
pub fn reveal_file(p: &std::path::Path) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg("-R").arg(p).spawn();
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg(format!("/select,{}", p.display())).spawn();
    #[cfg(not(any(target_os = "macos", windows)))]
    if let Some(dir) = p.parent() {
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::os::windows::fs::FileTimesExt;

    #[test]
    fn a_new_log_starts_its_own_month() {
        let dir = std::env::temp_dir().join(format!("cutaway-log-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let (log, previous) = (dir.join("Cutaway.log"), dir.join("Cutaway.previous.log"));
        fs::write(&log, "a month of shows").unwrap();
        let old = std::time::SystemTime::now() - KEEP_LOGS - std::time::Duration::from_secs(3600);
        OpenOptions::new().write(true).open(&log).unwrap().set_times(fs::FileTimes::new().set_created(old)).unwrap();
        set_aside_when_due(&log, &previous);
        assert_eq!(fs::read_to_string(&previous).unwrap(), "a month of shows");
        fs::write(&log, "the next show").unwrap();
        // The next start leaves both alone.
        set_aside_when_due(&log, &previous);
        assert_eq!(fs::read_to_string(&log).unwrap(), "the next show");
        assert_eq!(fs::read_to_string(&previous).unwrap(), "a month of shows");
        let _ = fs::remove_dir_all(&dir);
    }
}
