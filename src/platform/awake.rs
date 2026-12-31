//! Keeping the computer (and its screens) awake during a show. A show run
//! only from a Stream Deck or the phone remote gives the computer no
//! keyboard or mouse, so without this a laptop could sleep mid-take and the
//! second screen could go dark.

/// How much to keep awake.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Awake {
    /// Nothing: sleep as usual.
    No,
    /// The computer, not its screens: files still being saved, a podcast
    /// being made, uploads going (an external drive mustn't be cut off).
    System,
    /// The computer and its screens: recording or live, or something
    /// showing on a second screen (the teleprompter too) or through the
    /// virtual camera.
    Display,
}

/// What a show needs kept awake.
pub fn awake_for(on_air: bool, showing: bool, saving: bool, uploading: bool) -> Awake {
    if on_air || showing {
        Awake::Display
    } else if saving || uploading {
        Awake::System
    } else {
        Awake::No
    }
}

/// Hold (or let go of) the "don't sleep" request. Cheap to call again with
/// the same value. Call it from one thread (the window's).
pub fn keep_awake(level: Awake) {
    use std::sync::Mutex;
    static NOW: Mutex<Awake> = Mutex::new(Awake::No);
    let Ok(mut now) = NOW.lock() else { return };
    if *now != level {
        *now = level;
        imp::set(level);
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use objc2_core_foundation::CFString;
    use std::sync::Mutex;

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(kind: *const CFString, level: u32, name: *const CFString, id: *mut u32) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
    }
    /// kIOPMAssertionLevelOn.
    const ON: u32 = 255;
    static HELD: Mutex<Option<u32>> = Mutex::new(None);

    pub fn set(level: super::Awake) {
        let Ok(mut held) = HELD.lock() else { return };
        // Let go of what's held, then ask for the new level.
        if let Some(id) = held.take() {
            unsafe { IOPMAssertionRelease(id) };
        }
        let kind = match level {
            super::Awake::No => return,
            // Keeping the display awake keeps the system awake too.
            super::Awake::Display => CFString::from_static_str("PreventUserIdleDisplaySleep"),
            super::Awake::System => CFString::from_static_str("PreventUserIdleSystemSleep"),
        };
        let name = CFString::from_static_str("Cutaway is recording, live, saving or showing the program");
        let mut id = 0u32;
        if unsafe { IOPMAssertionCreateWithName(&*kind, ON, &*name, &mut id) } == 0 {
            *held = Some(id);
        } else {
            crate::logging::note("couldn't ask macOS to stay awake during the show");
        }
    }
}

#[cfg(windows)]
mod imp {
    use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};

    pub fn set(level: super::Awake) {
        let flags = match level {
            super::Awake::Display => ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED,
            super::Awake::System => ES_CONTINUOUS | ES_SYSTEM_REQUIRED,
            super::Awake::No => ES_CONTINUOUS,
        };
        if unsafe { SetThreadExecutionState(flags) }.0 == 0 {
            crate::logging::note("couldn't ask Windows to stay awake during the show");
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    pub fn set(_level: super::Awake) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Saving and uploads keep the computer (not the screens) awake after
    /// Stop.
    #[test]
    fn stays_awake_until_the_files_are_saved() {
        assert_eq!(awake_for(true, false, false, false), Awake::Display);
        assert_eq!(awake_for(true, false, true, true), Awake::Display);
        assert_eq!(awake_for(false, false, true, false), Awake::System);
        assert_eq!(awake_for(false, false, false, true), Awake::System);
        assert_eq!(awake_for(false, false, false, false), Awake::No);
    }

    /// A projector or a video call fed by Cutaway, with nothing recording.
    #[test]
    fn stays_awake_while_the_program_shows_somewhere_else() {
        assert_eq!(awake_for(false, true, false, false), Awake::Display);
        assert_eq!(awake_for(false, true, true, true), Awake::Display);
    }
}
