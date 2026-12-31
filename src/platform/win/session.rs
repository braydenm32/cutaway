//! Windows shutting down, restarting or signing out. Windows asks every
//! top-level window (WM_QUERYENDSESSION), tells it when it's really
//! happening (WM_ENDSESSION), and ends the program once that's answered.
//! The app's own window belongs to winit, which leaves both to Windows and
//! answers at once, and the app can't save from inside its answer. So a
//! hidden window of our own, on its own thread, takes them: it gives Windows
//! the reason to wait, tells the app to save and close as it usually does,
//! and answers only when that's done. This is how Microsoft says to do it
//! ("Application Shutdown Changes in Windows Vista").

use crate::platform::quit::{NOTICE_LIMIT, SESSION};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Start listening (once, for as long as Cutaway runs).
pub fn install() {
    let started = std::thread::Builder::new().name("windows shutdown".into()).spawn(|| {
        // SAFETY: the window is made, and its messages handled, on this thread.
        let Some(window) = (unsafe { open() }) else {
            crate::logging::note("shutdown: Windows won't wait for a recording to be saved (no window to ask)");
            return;
        };
        let mut msg = MSG::default();
        // SAFETY: a plain message loop; -1 (an error) ends it too.
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
            unsafe { DispatchMessageW(&msg) };
        }
        let _ = unsafe { DestroyWindow(window) };
    });
    if let Err(e) = started {
        crate::logging::note(&format!("shutdown: {e}"));
    }
}

/// The hidden window. (A message-only one isn't told about shutdowns.)
unsafe fn open() -> Option<HWND> {
    let module = GetModuleHandleW(None).ok()?;
    let class = WNDCLASSW { lpfnWndProc: Some(answer), hInstance: module.into(), lpszClassName: w!("CutawayShutdown"), ..Default::default() };
    // (Refused if it's there already, which is fine: the window says.)
    RegisterClassW(&class);
    // Its title is the name Windows lists it under.
    CreateWindowExW(WS_EX_TOOLWINDOW, w!("CutawayShutdown"), w!("Cutaway"), WS_OVERLAPPED, 0, 0, 0, 0, None, None, Some(module.into()), None).ok()
}

/// Give Windows the reason to wait, if there is one now.
unsafe fn hold(window: HWND) {
    if let Some(reason) = SESSION.reason() {
        if let Err(e) = ShutdownBlockReasonCreate(window, &HSTRING::from(reason)) {
            crate::logging::note(&format!("shutdown: Windows didn't take the reason to wait: {e}"));
        }
    }
}

/// An installer asking for Cutaway to close, with Windows staying up: that's
/// left to the main window, which asks first as it always has.
fn only_an_installer(flags: u32, shutting_down: bool) -> bool {
    flags & ENDSESSION_CLOSEAPP != 0 && flags & ENDSESSION_CRITICAL == 0 && !shutting_down
}

unsafe extern "system" fn answer(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        // Yes, straight away. Nothing is stopped yet, but a program that says
        // yes is told to end next, before the other programs are asked: if one
        // of those then calls the shutdown off, Cutaway has already saved and
        // closed.
        WM_QUERYENDSESSION => {
            hold(window);
            LRESULT(1)
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 && !only_an_installer(lparam.0 as u32, GetSystemMetrics(SM_SHUTTINGDOWN) != 0) {
                crate::logging::note("Windows is shutting down or signing out: saving and closing");
                // (Again: a recording may have started since it asked.)
                hold(window);
                if !SESSION.end(NOTICE_LIMIT) {
                    crate::logging::note("shutdown: Cutaway was busy and didn't close in time");
                }
            }
            let _ = ShutdownBlockReasonDestroy(window);
            LRESULT(0)
        }
        _ => DefWindowProcW(window, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::quit::hold_reason;
    use windows::Win32::System::Shutdown::ShutdownBlockReasonQuery;

    #[test]
    fn an_installer_isnt_a_shutdown() {
        assert!(!only_an_installer(0, true), "shutting down");
        assert!(!only_an_installer(ENDSESSION_LOGOFF, true), "signing out");
        assert!(only_an_installer(ENDSESSION_CLOSEAPP, false));
        assert!(!only_an_installer(ENDSESSION_CLOSEAPP, true), "Windows restarting for an update");
        assert!(!only_an_installer(ENDSESSION_CLOSEAPP | ENDSESSION_CRITICAL, false));
    }

    /// The whole answer, as Windows would ask: the reason goes up, a
    /// shutdown called off takes it down again, and a real one waits until
    /// the app has saved.
    #[test]
    fn windows_waits_while_the_recording_is_saved() {
        // (There's one `SESSION` for the whole app: no other test may see
        // this shutdown, while it's on or after.)
        let _turn = crate::engine::guests::test_turn();
        struct Over;
        impl Drop for Over {
            fn drop(&mut self) {
                SESSION.begin_again();
            }
        }
        let _over = Over;
        let window = unsafe { open() }.expect("a hidden window");
        let has_reason = || {
            let mut n = 0u32;
            unsafe { ShutdownBlockReasonQuery(window, None, &mut n) }.is_ok() && n > 1
        };
        SESSION.set_reason(hold_reason(true, false, false));
        assert_eq!(unsafe { SendMessageW(window, WM_QUERYENDSESSION, None, None) }.0, 1, "Windows is never refused");
        assert!(has_reason(), "it's told why to wait");
        unsafe { SendMessageW(window, WM_ENDSESSION, Some(WPARAM(0)), None) };
        assert!(!has_reason() && !SESSION.is_ending(), "called off: the show goes on");

        // The app, as its passes see it.
        let app = std::thread::spawn(|| {
            while !SESSION.is_ending() {
                std::thread::yield_now();
            }
            SESSION.saved();
        });
        unsafe { SendMessageW(window, WM_ENDSESSION, Some(WPARAM(1)), None) };
        // (Not joined first: had the answer not waited, this could be running still.)
        assert!(SESSION.is_ending() && !has_reason());
        app.join().unwrap();
        let _ = unsafe { DestroyWindow(window) };
    }
}
