//! Cmd+Q, Quit in the Dock and logging out reach the app as `terminate:`,
//! which never closes the window first, so it would skip the "Quit while
//! recording?" question. winit's application delegate is given an
//! `applicationShouldTerminate:` that hands the decision to
//! `platform::quit::on_quit`: a quit that would stop something is
//! cancelled and the app asks instead (and closes if they say so); with
//! nothing running, or when the system is logging out, restarting or
//! shutting down, it goes ahead (quitting stops and saves cleanly).

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Imp, Sel};
use objc2::{msg_send, sel, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSApplicationTerminateReply};
use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager, NSUInteger};

/// `-[NSApplicationDelegate applicationShouldTerminate:]`.
unsafe extern "C-unwind" fn should_terminate(_this: *mut AnyObject, _cmd: Sel, _sender: *mut AnyObject) -> NSUInteger {
    let system = system_quit();
    if system {
        // (That isn't someone stopping the show.)
        crate::platform::quit::LOGGING_OUT.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    if crate::platform::quit::on_quit(system) {
        NSApplicationTerminateReply::TerminateNow.0
    } else {
        NSApplicationTerminateReply::TerminateCancel.0
    }
}

/// The quit comes from logging out, restarting or shutting down: its
/// Apple event says why (`keyAEQuitReason`). Cmd+Q has no Apple event and
/// Quit in the Dock gives no reason.
fn system_quit() -> bool {
    const KEY_AE_QUIT_REASON: u32 = u32::from_be_bytes(*b"why?");
    let Some(event) = NSAppleEventManager::sharedAppleEventManager().currentAppleEvent() else { return false };
    // SAFETY: `attributeDescriptorForKeyword:` takes an AEKeyword (a
    // FourCharCode, UInt32) and returns a descriptor or nil.
    let reason: Option<Retained<NSAppleEventDescriptor>> = unsafe { msg_send![&*event, attributeDescriptorForKeyword: KEY_AE_QUIT_REASON] };
    reason.is_some()
}

/// Give winit's application delegate the method (once, on the main thread
/// once the app is running).
pub fn install() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let Some(class) = AnyClass::get(c"WinitApplicationDelegate") else {
        eprintln!("quit: no application delegate to ask before quitting");
        return;
    };
    let name = sel!(applicationShouldTerminate:);
    // SAFETY: the function has the method's signature (self, _cmd, the
    // sender; returns NSApplicationTerminateReply, an NSUInteger), which
    // the type encoding states. Adding a method to a registered class is
    // allowed; it does nothing if the class has one already.
    let added = unsafe {
        let imp: Imp = std::mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> NSUInteger, Imp>(should_terminate);
        objc2::ffi::class_addMethod(class as *const AnyClass as *mut AnyClass, name, imp, c"Q@:@".as_ptr())
    };
    if !added.as_bool() {
        eprintln!("quit: the application delegate already decides about quitting");
        return;
    }
    // AppKit notes which methods a delegate has when it's set: set it
    // again so it sees the new one.
    let app = NSApplication::sharedApplication(mtm);
    if let Some(d) = app.delegate() {
        app.setDelegate(Some(&*d));
    }
}
