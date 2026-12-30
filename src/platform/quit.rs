//! Quitting the app from outside the window: on a Mac, Cmd+Q, Quit in the
//! Dock or the app menu, and logging out or shutting down. Those don't
//! close the window first, so they'd skip the "Quit while recording?"
//! question that closing the window asks. They're sent here instead: the
//! app is asked (on its next pass) to close the way the window's close
//! button does, which asks first when something's running.
//!
//! Logging out, restarting or shutting down goes ahead at once: nobody may
//! be there to answer, and quitting stops the recording and the stream
//! cleanly and saves them (as Quit in the question does).
//!
//! Windows doesn't wait for that by itself: it asks every program, then
//! ends them. So there the shutdown is held, with a reason Windows can show,
//! while the app closes itself the usual way (`platform::win::session`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// Something's running that quitting would stop (the app keeps this up to date).
static ASK_FIRST: AtomicBool = AtomicBool::new(false);
/// A quit came from outside the window and is waiting for the app.
static REQUESTED: AtomicBool = AtomicBool::new(false);
/// The Mac is logging out, restarting or shutting down.
pub static LOGGING_OUT: AtomicBool = AtomicBool::new(false);
static WAKE: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);

/// Start sending quits here. `wake` gets the app to its next pass.
pub fn install(wake: Arc<dyn Fn() + Send + Sync>) {
    *WAKE.lock().unwrap_or_else(|e| e.into_inner()) = Some(wake);
    #[cfg(target_os = "macos")]
    super::macos::quit::install();
    #[cfg(windows)]
    super::win::session::install();
}

fn wake() {
    let wake = WAKE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(w) = wake {
        w();
    }
}

/// Whether a quit now would stop something (recording, live, saving, or
/// settings waiting for Apply).
pub fn set_ask_first(ask: bool) {
    ASK_FIRST.store(ask, Ordering::Relaxed);
}

/// A quit from outside the window, if one came since last asked.
pub fn take_request() -> bool {
    REQUESTED.swap(false, Ordering::Relaxed)
}

/// The system or the user wants Cutaway to quit. True: go ahead now.
/// False: the app asks first (and quits if they say so). `system`: logging
/// out, restarting or shutting down.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn on_quit(system: bool) -> bool {
    if system || !ASK_FIRST.load(Ordering::Relaxed) {
        return true;
    }
    REQUESTED.store(true, Ordering::Relaxed);
    wake();
    false
}

/// Windows shutting down, restarting or signing out, held while the app
/// stops and saves.
pub struct Session {
    now: Mutex<Ending>,
    changed: Condvar,
}

#[derive(Default)]
struct Ending {
    /// Why Windows should wait, if it should (the app keeps this up to date).
    reason: Option<&'static str>,
    /// Windows is ending the session: the app is to save and close.
    ending: bool,
    /// The app has seen that and is closing.
    seen: bool,
    /// Everything's saved.
    saved: bool,
}

pub static SESSION: Session = Session::new();

/// How long the app gets to notice that Windows is shutting down. (It may be
/// stuck, or have a file window open: Windows isn't held for ever.)
#[cfg_attr(not(windows), allow(dead_code))]
pub const NOTICE_LIMIT: Duration = Duration::from_secs(30);

impl Session {
    const fn new() -> Session {
        Session { now: Mutex::new(Ending { reason: None, ending: false, seen: false, saved: false }), changed: Condvar::new() }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Ending> {
        self.now.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_reason(&self, reason: Option<&'static str>) {
        self.lock().reason = reason;
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn reason(&self) -> Option<&'static str> {
        self.lock().reason
    }

    /// The app, every pass: whether to save and close now, without asking.
    pub fn is_ending(&self) -> bool {
        let mut now = self.lock();
        if now.ending && !now.seen {
            now.seen = true;
            self.changed.notify_all();
        }
        now.ending
    }

    /// The app is closing already, for whatever reason: Windows shutting
    /// down, now or before it's done, waits for that.
    pub fn closing(&self) {
        self.lock().seen = true;
        self.changed.notify_all();
    }

    /// The app has saved everything: Windows can carry on.
    pub fn saved(&self) {
        self.lock().saved = true;
        self.changed.notify_all();
    }

    #[cfg(all(test, not(windows)))]
    pub fn is_saved(&self) -> bool {
        self.lock().saved
    }

    /// As when Cutaway has just been opened.
    #[cfg(all(test, not(windows)))]
    pub fn begin_again(&self) {
        *self.lock() = Ending::default();
    }

    /// Windows is ending the session: have the app save and close, and wait
    /// until it has. False if it never noticed within `limit`.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn end(&self, limit: Duration) -> bool {
        self.lock().ending = true;
        wake();
        let (now, _) = self.changed.wait_timeout_while(self.lock(), limit, |n| !n.seen && !n.saved).unwrap_or_else(|e| e.into_inner());
        if !now.seen && !now.saved {
            return false;
        }
        // (However long a big recording takes: Windows shows why it's
        // waiting, and lets whoever's there go ahead anyway.)
        let _now = self.changed.wait_while(now, |n| !n.saved).unwrap_or_else(|e| e.into_inner());
        true
    }
}

/// Why Windows should wait before shutting down, in words it shows on its
/// own screen (after Cutaway's name). None: nothing would be lost.
pub fn hold_reason(recording: bool, live: bool, saving: bool) -> Option<&'static str> {
    match (recording || saving, live) {
        (true, true) => Some("Saving your recording and ending your live stream. Windows carries on when that's done."),
        (true, false) => Some("Saving your recording. Windows carries on when that's done."),
        (false, true) => Some("Ending your live stream. Windows carries on when that's done."),
        (false, false) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quits_ask_first_only_when_something_runs() {
        let woken = Arc::new(AtomicBool::new(false));
        let w = woken.clone();
        *WAKE.lock().unwrap() = Some(Arc::new(move || w.store(true, Ordering::Relaxed)));
        set_ask_first(false);
        assert!(on_quit(false), "nothing running: quits at once");
        assert!(!take_request());
        set_ask_first(true);
        assert!(!on_quit(false), "recording: asks first");
        assert!(woken.load(Ordering::Relaxed) && take_request());
        assert!(!take_request(), "(once)");
        assert!(on_quit(true), "logging out goes ahead (it stops and saves cleanly)");
        assert!(!take_request());
        set_ask_first(false);
    }
    #[test]
    fn a_windows_shutdown_waits_until_the_recording_is_saved() {
        let s = Arc::new(Session::new());
        assert!(!s.is_ending(), "nothing's shutting down");
        s.set_reason(hold_reason(true, false, false));
        assert!(s.reason().is_some_and(|r| r.contains("recording")));
        let saved = Arc::new(AtomicBool::new(false));
        let (windows, done) = (s.clone(), saved.clone());
        let held = std::thread::spawn(move || {
            let noticed = windows.end(Duration::from_secs(600));
            (noticed, done.load(Ordering::SeqCst))
        });
        // The app, on its next pass, sees it and saves.
        while !s.is_ending() {
            std::thread::yield_now();
        }
        saved.store(true, Ordering::SeqCst);
        s.saved();
        assert_eq!(held.join().unwrap(), (true, true), "Windows goes on only once it's saved");
    }

    /// Windows shut down while Cutaway is quitting already (and so not
    /// looking for a shutdown): it still waits for the recording.
    #[test]
    fn a_windows_shutdown_waits_for_a_quit_already_under_way() {
        let s = Arc::new(Session::new());
        s.closing();
        let saved = Arc::new(AtomicBool::new(false));
        let (windows, done) = (s.clone(), saved.clone());
        let held = std::thread::spawn(move || {
            let noticed = windows.end(Duration::from_millis(20));
            (noticed, done.load(Ordering::SeqCst))
        });
        // (Well past the limit: it isn't the limit that lets go.)
        while !s.lock().ending {
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(200));
        assert!(!held.is_finished(), "still saving");
        saved.store(true, Ordering::SeqCst);
        s.saved();
        assert_eq!(held.join().unwrap(), (true, true));
    }

    #[test]
    fn a_stuck_app_doesnt_hold_windows_for_ever() {
        assert!(!Session::new().end(Duration::from_millis(20)));
    }

    /// Windows cuts a reason off at 256 characters.
    #[test]
    fn windows_only_waits_when_something_would_be_lost() {
        assert_eq!(hold_reason(false, false, false), None);
        for (rec, live, saving) in [(true, true, false), (true, false, false), (false, true, false), (false, false, true), (false, true, true)] {
            assert!(hold_reason(rec, live, saving).is_some_and(|r| r.encode_utf16().count() < 256));
        }
        assert_eq!(hold_reason(false, false, true), hold_reason(true, false, false), "still saving counts as the recording");
    }
}
