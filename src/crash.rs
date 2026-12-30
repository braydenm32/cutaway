//! Noticing that Cutaway closed unexpectedly last time, and the emails a
//! person can send about it. Cutaway sends nothing itself: it opens a new
//! message in their own mail app, and shows them the problem report to
//! attach.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Where people write for help and with crash reports. While it's empty,
/// nothing about email shows anywhere, and a crash isn't asked about.
pub const SUPPORT_EMAIL: &str = "";

/// An address for scripted screenshots (main.rs, --ui-test).
static TEST_ADDRESS: OnceLock<String> = OnceLock::new();

/// The support address, or None while there isn't one.
pub fn support_address() -> Option<&'static str> {
    let a = TEST_ADDRESS.get().map(String::as_str).unwrap_or(SUPPORT_EMAIL).trim();
    (!a.is_empty()).then_some(a)
}

pub fn use_test_address(address: &str) {
    let _ = TEST_ADDRESS.set(address.to_string());
}

// ---- noticing a crash ------------------------------------------------------------------

/// This run's marker, while it's there.
static RUNNING: Mutex<Option<PathBuf>> = Mutex::new(None);

/// The marker: a small file beside the log (so on this computer, never a
/// settings folder that roams) that's there while Cutaway is open.
fn marker_file() -> PathBuf {
    crate::logging::path().with_file_name("Cutaway is open.txt")
}

/// The window is about to open: true when Cutaway closed unexpectedly last
/// time. Only for the one copy that holds the lock (another copy open at the
/// same time isn't a crash).
pub fn started() -> bool {
    let file = marker_file();
    crate::report::clear_kept(Some(KEEP_REPORTS));
    let crashed = begin(&file);
    *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
    crashed
}

/// Everything is saved and shut down: this wasn't a crash.
pub fn closed_cleanly() {
    if let Some(file) = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).take() {
        end(&file);
    }
}

/// Reports made for an email go after this long, as the log does.
const KEEP_REPORTS: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 3600);

/// Leaves the marker, and says whether the last run's was still there.
fn begin(file: &Path) -> bool {
    let left = file.exists();
    let text = format!("Cutaway {} is open (since {}). This file goes when it closes; if it's still here at the next start, Cutaway closed unexpectedly.\n", env!("CARGO_PKG_VERSION"), chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // One that can't be written can't be taken away either: it would be
    // taken for a crash at every start.
    std::fs::write(file, text).is_ok() && left
}

fn end(file: &Path) {
    let _ = std::fs::remove_file(file);
}

// ---- emails ------------------------------------------------------------------------------

/// What an email is about.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mail {
    Crash,
    Problem,
    Help,
}

/// A link that opens a new message in the person's mail app. None without an
/// address.
fn mailto(address: &str, subject: &str, body: &str) -> Option<String> {
    let address = address.trim();
    if address.is_empty() {
        return None;
    }
    let enc = crate::net::google::encode;
    // (Lines in a mail link end with both, whatever the system.)
    let body = body.replace("\r\n", "\n").replace('\n', "\r\n");
    Some(format!("mailto:{}?subject={}&body={}", enc(address).replace("%40", "@"), enc(subject), enc(&body)))
}

/// The message for `what`, with the name of the report to attach.
fn message(address: &str, what: Mail, report: Option<&str>) -> Option<String> {
    let version = env!("CARGO_PKG_VERSION");
    let system = match std::env::consts::OS {
        "macos" => "a Mac",
        "windows" => "Windows",
        "linux" => "Linux",
        other => other,
    };
    let subject = match what {
        Mail::Crash => format!("Cutaway {version} crash report"),
        Mail::Problem => format!("Cutaway {version} problem report"),
        Mail::Help => format!("Cutaway {version}: help"),
    };
    let mut body = String::new();
    if let Some(name) = report {
        body.push_str(&format!("PLEASE ATTACH THE REPORT BEFORE SENDING: \"{name}\" (an email can't pick it up by itself; {} is showing it).\n\n", file_manager()));
    }
    body.push_str(&match what {
        Mail::Crash => format!("Cutaway {version} on {system} closed unexpectedly.\n\nWhat I was doing when it closed:\n\n\n"),
        Mail::Problem => format!("Something went wrong in Cutaway {version} on {system}.\n\nWhat I was doing, and what happened:\n\n\n"),
        Mail::Help => format!("I'm using Cutaway {version} on {system}.\n\nWhat I'd like help with:\n\n\n"),
    });
    if report.is_some() {
        body.push_str("What's in the attached .zip:\n");
        for line in crate::report::CONTENTS {
            body.push_str(&format!("- {line}\n"));
        }
        body.push_str(&format!("{}\n", crate::report::LEFT_OUT));
    }
    mailto(address, &subject, &body)
}

/// Opens a new message to the support address in the person's own mail app,
/// with the report shown beside it to attach. Nothing is sent from here.
pub fn write_email(what: Mail, report: Option<&Path>) -> Result<(), String> {
    let Some(address) = support_address() else { return Err("there's no support address in this version".into()) };
    let name = report.and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string());
    let Some(link) = message(address, what, name.as_deref()) else { return Ok(()) };
    if let Some(p) = report {
        crate::logging::reveal_file(p);
    }
    crate::util::open_with_system(Path::new(&link)).map_err(|e| format!("Couldn't open your mail app ({e}). You can write to {address} yourself."))
}

/// What the system's file manager is called.
pub fn file_manager() -> &'static str {
    if cfg!(target_os = "macos") {
        "Finder"
    } else if cfg!(windows) {
        "Explorer"
    } else {
        "the file manager"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cutaway-crash-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn a_clean_exit_asks_nothing() {
        let d = temp("clean");
        let file = d.join("open.txt");
        assert!(!begin(&file), "the first start ever");
        end(&file);
        assert!(!file.exists());
        assert!(!begin(&file), "closed cleanly last time");
        end(&file);
        // Closed twice (or the file already gone): fine.
        end(&file);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_crash_is_asked_about_once() {
        let d = temp("once");
        let file = d.join("open.txt");
        assert!(!begin(&file));
        // (Crashed: nothing took the marker away.)
        assert!(begin(&file));
        end(&file);
        assert!(!begin(&file), "asked about already");
        // Two crashes in a row: once for each.
        assert!(begin(&file));
        assert!(begin(&file));
        end(&file);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_marker_that_cant_be_written_isnt_a_crash_every_time() {
        let d = temp("stuck");
        // (A folder in its place: there, and never writable.)
        std::fs::create_dir_all(d.join("open.txt")).unwrap();
        assert!(!begin(&d.join("open.txt")));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Undoes percent-encoding, as a mail app does.
    fn decode(s: &str) -> String {
        let b = s.as_bytes();
        let (mut out, mut i) = (Vec::new(), 0);
        while i < b.len() {
            if b[i] == b'%' {
                out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
                i += 3;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_mail_link_is_well_formed() {
        let link = mailto("help@example.com", "A & B? 100% #1", "One = \"two\"\nThree + ü").unwrap();
        assert_eq!(link, "mailto:help@example.com?subject=A%20%26%20B%3F%20100%25%20%231&body=One%20%3D%20%22two%22%0D%0AThree%20%2B%20%C3%BC");
        // An address can't add to the link.
        assert_eq!(mailto(" a?cc=b@example.com ", "s", "b").unwrap(), "mailto:a%3Fcc%3Db@example.com?subject=s&body=b");
        for what in [Mail::Crash, Mail::Problem, Mail::Help] {
            let report = (what != Mail::Help).then_some("Cutaway problem report 2026-10-25 1930.zip");
            let link = message("help@example.com", what, report).unwrap();
            assert!(link.chars().all(|c| c.is_ascii_alphanumeric() || "-_.~%:@?&=".contains(c)), "{link}");
            assert_eq!((link.matches('?').count(), link.matches('&').count(), link.matches('@').count()), (1, 1, 1), "{link}");
            // Windows opens nothing longer than about 2,000 characters.
            assert!(link.len() < 2000, "{what:?}: {} characters", link.len());
            let (_, body) = link.split_once("&body=").unwrap();
            let body = decode(body);
            assert_eq!(report.is_some_and(|r| body.contains(r)), report.is_some());
            assert_eq!(body.contains("ATTACH"), report.is_some());
            for line in crate::report::CONTENTS {
                assert_eq!(body.contains(line), report.is_some(), "{line}");
            }
        }
        let crash = message("help@example.com", Mail::Crash, None).unwrap();
        assert!(decode(&crash).starts_with(&format!("mailto:help@example.com?subject=Cutaway {} crash report&", env!("CARGO_PKG_VERSION"))));
    }

    #[test]
    fn no_address_means_no_email() {
        for empty in ["", "  "] {
            assert_eq!(mailto(empty, "s", "b"), None);
            for what in [Mail::Crash, Mail::Problem, Mail::Help] {
                assert_eq!(message(empty, what, None), None);
            }
        }
        // The address built in: none, or a usable one.
        assert_eq!(support_address().is_some(), !SUPPORT_EMAIL.trim().is_empty());
        if let Some(a) = support_address() {
            assert!(a.split_once('@').is_some_and(|(user, host)| !user.is_empty() && host.contains('.')), "{a}");
            assert!(message(a, Mail::Help, None).is_some());
        }
    }
}
