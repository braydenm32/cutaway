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

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Something's running that quitting would stop (the app keeps this up to date).
static ASK_FIRST: AtomicBool = AtomicBool::new(false);
/// A quit came from outside the window and is waiting for the app.
static REQUESTED: AtomicBool = AtomicBool::new(false);
static WAKE: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);

/// Start sending quits here. `wake` gets the app to its next pass.
pub fn install(wake: Arc<dyn Fn() + Send + Sync>) {
    *WAKE.lock().unwrap_or_else(|e| e.into_inner()) = Some(wake);
    #[cfg(target_os = "macos")]
    super::macos::quit::install();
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
    let wake = WAKE.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(w) = wake {
        w();
    }
    false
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
}
