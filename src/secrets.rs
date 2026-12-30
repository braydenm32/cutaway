//! Stream keys, passwords and tokens kept in the computer's own safe place
//! (the Keychain on Mac, Credential Manager on Windows) instead of in the
//! settings file. The file keeps a placeholder like "@keychain:3f9a01c2b7de".
//!
//! All of them live in ONE entry (a list of placeholder → value), so a Mac
//! asks at most once to let Cutaway read it, even after an update.
//!
//! If the safe place can't be used (no Keychain, or the person said no),
//! values stay in the settings file as before, and nothing is lost.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

pub const PREFIX: &str = "@keychain:";

/// What stands for a password that was left out of an exported file, inside
/// the address it belongs to. (An address without one would let anyone in.
/// It's also too short for an SRT passphrase, so an older Cutaway refuses it.)
pub const TAKEN_OUT: &str = "@removed";

/// A placeholder still where a key or password should be: its value couldn't
/// be read, or was left out of the file. It's never used as the value.
pub fn missing(v: &str) -> bool {
    let v = v.trim();
    v.starts_with(PREFIX) || v == TAKEN_OUT
}

/// The computer's safe place, by the name its owner knows.
pub fn place() -> &'static str {
    if cfg!(windows) { "Credential Manager" } else { "Keychain" }
}

/// A field that belongs to one of a list (a destination, a source). Its
/// placeholder stays in it when the value can't be read, so it goes where the
/// field goes: noted by its place in the list, it would end up in another one
/// once the list changed.
fn in_a_list(name: &str) -> bool {
    name.starts_with("streaming.destinations.") || name.starts_with("sources.")
}

/// Set when a key couldn't go in the safe place and stayed in the settings
/// file, so the window can say so once (review G13).
static WRITE_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Said already this session (a failing store fails at every save).
static WRITE_FAILURE_SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// True once after keys had to stay in the settings file (once a session).
pub fn take_write_failure() -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    WRITE_FAILED.swap(false, Relaxed) && !WRITE_FAILURE_SAID.swap(true, Relaxed)
}

/// Where the list is kept.
pub trait Store: Send {
    /// The saved text, or None if there isn't any yet.
    fn read(&self) -> Result<Option<String>, String>;
    fn write(&self, text: &str) -> Result<(), String>;
    /// Remove the entry altogether.
    fn forget(&self) -> Result<(), String>;
}

pub struct Vault<S: Store> {
    store: S,
    map: Option<BTreeMap<String, String>>,
    /// Reading failed: don't write over what's there this session.
    broken: bool,
}

impl<S: Store> Vault<S> {
    pub fn new(store: S) -> Self {
        Vault { store, map: None, broken: false }
    }

    fn map(&mut self) -> Option<&mut BTreeMap<String, String>> {
        if self.map.is_none() && !self.broken {
            match self.store.read() {
                Ok(text) => {
                    let map = match text {
                        None => BTreeMap::new(),
                        Some(t) => match serde_json::from_str(&t) {
                            Ok(m) => m,
                            Err(e) => {
                                eprintln!("Saved keys and passwords couldn't be read ({e}); keeping them in the settings file");
                                self.broken = true;
                                return None;
                            }
                        },
                    };
                    self.map = Some(map);
                }
                Err(e) => {
                    eprintln!("Couldn't open the saved keys and passwords ({e}); keeping them in the settings file");
                    self.broken = true;
                }
            }
        }
        self.map.as_mut()
    }

    /// Swap each value for a placeholder before the file is written. An
    /// empty field that couldn't be filled in at load (`held`) gets its
    /// placeholder back, so it isn't lost. If saving to the safe place
    /// fails, values are left as they are (written to the file).
    pub fn hide(&mut self, mut fields: Vec<(String, &mut String)>, held: &[(String, String)]) {
        restore_held(&mut fields, held);
        let Some(map) = self.map() else {
            // The store couldn't be read: a key typed now goes in the file
            // as it is. Say so, rather than let it happen quietly.
            if fields.iter().any(|(_, v)| !v.trim().is_empty() && !missing(v)) {
                WRITE_FAILED.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            return;
        };
        let mut added = Vec::new();
        let mut ids = Vec::new();
        for (_, v) in fields.iter() {
            if v.trim().is_empty() || missing(v) {
                ids.push(None);
                continue;
            }
            let id = match map.iter().find(|(_, x)| x.as_str() == v.as_str()) {
                Some((id, _)) => id.clone(),
                None => {
                    let id = new_id();
                    map.insert(id.clone(), v.to_string());
                    added.push(id.clone());
                    id
                }
            };
            ids.push(Some(id));
        }
        if !added.is_empty() {
            let text = serde_json::to_string(&*map).unwrap_or_default();
            if let Err(e) = self.store.write(&text) {
                eprintln!("Couldn't save keys and passwords safely ({e}); keeping them in the settings file");
                WRITE_FAILED.store(true, std::sync::atomic::Ordering::Relaxed);
                if let Some(map) = self.map.as_mut() {
                    for id in &added {
                        map.remove(id);
                    }
                }
                return;
            }
        }
        for ((_, v), id) in fields.into_iter().zip(ids) {
            if let Some(id) = id {
                *v = format!("{PREFIX}{id}");
            }
        }
    }

    /// Fill in placeholders after the file is read. Returns the ones that
    /// couldn't be filled (left empty), by field name; one in a list keeps
    /// its placeholder instead (see `in_a_list`).
    pub fn reveal(&mut self, fields: Vec<(String, &mut String)>) -> Vec<(String, String)> {
        let mut held = Vec::new();
        for (name, v) in fields {
            let Some(id) = v.strip_prefix(PREFIX) else { continue };
            let id = id.trim().to_string();
            match self.map().and_then(|m| m.get(&id)) {
                Some(real) => *v = real.clone(),
                None if in_a_list(&name) => {}
                None => {
                    held.push((name, v.clone()));
                    v.clear();
                }
            }
        }
        held
    }

    /// Remove every saved value (Remove my data).
    pub fn forget(&mut self) -> Result<(), String> {
        self.store.forget()?;
        self.map = Some(BTreeMap::new());
        self.broken = false;
        Ok(())
    }

    /// Forget values no settings file uses any more.
    pub fn tidy(&mut self, used: &HashSet<String>) {
        if self.broken {
            return;
        }
        let Some(map) = self.map() else { return };
        let before = map.len();
        map.retain(|id, _| used.contains(id));
        if map.len() != before {
            let text = serde_json::to_string(&*map).unwrap_or_default();
            if let Err(e) = self.store.write(&text) {
                eprintln!("Couldn't tidy saved keys and passwords ({e})");
            }
        }
    }
}

/// Put back the placeholder of each empty field that couldn't be filled
/// in at load.
fn restore_held(fields: &mut [(String, &mut String)], held: &[(String, String)]) {
    for (name, v) in fields.iter_mut() {
        if v.is_empty() {
            if let Some((_, p)) = held.iter().find(|(n, _)| n == name) {
                **v = p.clone();
            }
        }
    }
}

fn new_id() -> String {
    let mut b = [0u8; 6];
    let _ = getrandom::fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The placeholder ids in a settings file's text.
pub fn ids_in(text: &str) -> impl Iterator<Item = String> + '_ {
    text.match_indices(PREFIX).map(move |(i, _)| {
        text[i + PREFIX.len()..].chars().take_while(|c| c.is_ascii_hexdigit()).collect()
    })
}

// ---- the computer's own store ----------------------------------------------------------

#[cfg(target_os = "macos")]
mod system {
    use security_framework::passwords;

    const SERVICE: &str = "Cutaway";
    const ACCOUNT: &str = "Settings keys and passwords";
    /// errSecItemNotFound
    const NOT_FOUND: i32 = -25300;

    pub struct System;

    impl super::Store for System {
        fn read(&self) -> Result<Option<String>, String> {
            match passwords::get_generic_password(SERVICE, ACCOUNT) {
                Ok(bytes) => Ok(Some(String::from_utf8_lossy(&bytes).into_owned())),
                Err(e) if e.code() == NOT_FOUND => Ok(None),
                Err(e) => Err(e.to_string()),
            }
        }
        fn write(&self, text: &str) -> Result<(), String> {
            passwords::set_generic_password(SERVICE, ACCOUNT, text.as_bytes()).map_err(|e| e.to_string())
        }
        fn forget(&self) -> Result<(), String> {
            match passwords::delete_generic_password(SERVICE, ACCOUNT) {
                Ok(()) => Ok(()),
                Err(e) if e.code() == NOT_FOUND => Ok(()),
                Err(e) => Err(e.to_string()),
            }
        }
    }

    pub fn available() -> bool {
        true
    }
}

#[cfg(windows)]
mod system {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };

    pub struct System;

    fn wide(name: &str) -> Vec<u16> {
        name.encode_utf16().chain([0]).collect()
    }

    /// Credential Manager, one named credential at a time.
    struct Creds;

    impl super::chunked::Creds for Creds {
        fn read(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
            let name = wide(name);
            let mut p: *mut CREDENTIALW = std::ptr::null_mut();
            // SAFETY: `p` is filled by Windows and freed with CredFree.
            unsafe {
                match CredReadW(PCWSTR(name.as_ptr()), CRED_TYPE_GENERIC, None, &mut p) {
                    Ok(()) => {
                        let c = &*p;
                        let bytes = if c.CredentialBlob.is_null() { Vec::new() } else { std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec() };
                        CredFree(p as *const _);
                        Ok(Some(bytes))
                    }
                    Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(None),
                    Err(e) => Err(e.message()),
                }
            }
        }
        fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
            let mut name = wide(name);
            let mut user = wide("Cutaway");
            let mut blob = bytes.to_vec();
            let cred = CREDENTIALW {
                Flags: CRED_FLAGS(0),
                Type: CRED_TYPE_GENERIC,
                TargetName: PWSTR(name.as_mut_ptr()),
                CredentialBlobSize: blob.len() as u32,
                CredentialBlob: blob.as_mut_ptr(),
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                UserName: PWSTR(user.as_mut_ptr()),
                ..Default::default()
            };
            // SAFETY: the buffers live until the call returns.
            unsafe { CredWriteW(&cred, 0) }.map_err(|e| e.message())
        }
        fn delete(&self, name: &str) -> bool {
            let name = wide(name);
            // SAFETY: a plain call with a string that lives until it returns.
            unsafe { CredDeleteW(PCWSTR(name.as_ptr()), CRED_TYPE_GENERIC, None) }.is_ok()
        }
    }

    impl super::Store for System {
        fn read(&self) -> Result<Option<String>, String> {
            super::chunked::read(&Creds)
        }
        fn write(&self, text: &str) -> Result<(), String> {
            super::chunked::write(&Creds, text)
        }
        fn forget(&self) -> Result<(), String> {
            super::chunked::forget(&Creds);
            Ok(())
        }
    }

    pub fn available() -> bool {
        true
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod system {
    /// Linux (for development): values stay in the settings file.
    pub struct System;

    impl super::Store for System {
        fn read(&self) -> Result<Option<String>, String> {
            Err("not supported here".into())
        }
        fn write(&self, _: &str) -> Result<(), String> {
            Err("not supported here".into())
        }
        fn forget(&self) -> Result<(), String> {
            Ok(())
        }
    }

    pub fn available() -> bool {
        false
    }
}

/// Credential Manager keeps at most 2560 bytes a credential, so the list is
/// split over several. To change it all at once (a crash part way through
/// mustn't leave half an old list and half a new one, and lose every key),
/// each save goes into a new numbered set, and one small "current" entry
/// then points at it; the old set is removed after.
#[cfg_attr(not(windows), allow(dead_code))]
mod chunked {
    /// One named credential at a time.
    pub trait Creds {
        fn read(&self, name: &str) -> Result<Option<Vec<u8>>, String>;
        fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String>;
        /// True if there was one.
        fn delete(&self, name: &str) -> bool;
    }

    const CHUNK: usize = 2000;
    const BASE: &str = "Cutaway/settings keys and passwords";

    fn current() -> String {
        format!("{BASE}/current")
    }
    /// Before sets: pieces 0, 1, 2… straight under the base name.
    fn legacy(i: usize) -> String {
        format!("{BASE}/{i}")
    }
    fn piece(set: u64, i: usize) -> String {
        format!("{BASE}/set {set}/{i}")
    }

    /// (set, pieces) from the "current" entry.
    fn pointer(c: &dyn Creds) -> Result<Option<(u64, usize)>, String> {
        let Some(b) = c.read(&current())? else { return Ok(None) };
        let t = String::from_utf8_lossy(&b).to_string();
        let (set, n) = t.trim().split_once(' ').ok_or("the saved keys' index is damaged")?;
        Ok(Some((set.parse().map_err(|_| "the saved keys' index is damaged")?, n.parse().map_err(|_| "the saved keys' index is damaged")?)))
    }

    pub fn read(c: &dyn Creds) -> Result<Option<String>, String> {
        let mut all = Vec::new();
        match pointer(c)? {
            Some((set, n)) => {
                for i in 0..n {
                    all.extend(c.read(&piece(set, i))?.ok_or("part of the saved keys is missing")?);
                }
                Ok(Some(String::from_utf8_lossy(&all).into_owned()))
            }
            None => {
                let mut i = 0;
                while let Some(part) = c.read(&legacy(i))? {
                    all.extend_from_slice(&part);
                    i += 1;
                }
                Ok((i > 0).then(|| String::from_utf8_lossy(&all).into_owned()))
            }
        }
    }

    pub fn write(c: &dyn Creds, text: &str) -> Result<(), String> {
        let old = pointer(c)?;
        let set = old.map(|(s, _)| s + 1).unwrap_or(1);
        let bytes = text.as_bytes();
        let parts: Vec<&[u8]> = if bytes.is_empty() { vec![&[][..]] } else { bytes.chunks(CHUNK).collect() };
        for (i, p) in parts.iter().enumerate() {
            c.write(&piece(set, i), p)?;
        }
        // The switch: one small write.
        c.write(&current(), format!("{set} {}", parts.len()).as_bytes())?;
        // Then the old set (or the list from before sets) goes.
        match old {
            Some((s, n)) => {
                for i in 0..n {
                    c.delete(&piece(s, i));
                }
            }
            None => {
                let mut i = 0;
                while c.delete(&legacy(i)) {
                    i += 1;
                }
            }
        }
        Ok(())
    }

    pub fn forget(c: &dyn Creds) {
        if let Ok(Some((s, n))) = pointer(c) {
            for i in 0..n {
                c.delete(&piece(s, i));
            }
        }
        c.delete(&current());
        let mut i = 0;
        while c.delete(&legacy(i)) {
            i += 1;
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::cell::RefCell;
        use std::collections::BTreeMap;

        #[derive(Default)]
        struct Mem {
            m: RefCell<BTreeMap<String, Vec<u8>>>,
            /// Fail the write after this many have gone through.
            fail_after: RefCell<Option<usize>>,
        }

        impl Creds for Mem {
            fn read(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
                Ok(self.m.borrow().get(name).cloned())
            }
            fn write(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
                let mut f = self.fail_after.borrow_mut();
                if let Some(n) = f.as_mut() {
                    if *n == 0 {
                        return Err("power cut".into());
                    }
                    *n -= 1;
                }
                self.m.borrow_mut().insert(name.to_string(), bytes.to_vec());
                Ok(())
            }
            fn delete(&self, name: &str) -> bool {
                self.m.borrow_mut().remove(name).is_some()
            }
        }

        #[test]
        fn a_write_that_stops_part_way_leaves_the_old_list() {
            let c = Mem::default();
            let old = "a".repeat(5000);
            write(&c, &old).unwrap();
            assert_eq!(read(&c).unwrap().as_deref(), Some(old.as_str()));
            *c.fail_after.borrow_mut() = Some(2);
            assert!(write(&c, &"b".repeat(5000)).is_err());
            assert_eq!(read(&c).unwrap().as_deref(), Some(old.as_str()), "still the whole old list");
            *c.fail_after.borrow_mut() = None;
            write(&c, "new").unwrap();
            assert_eq!(read(&c).unwrap().as_deref(), Some("new"));
            assert_eq!(c.m.borrow().len(), 2 + 1, "one piece, the pointer, and the unfinished piece of the failed set at most");
        }

        #[test]
        fn reads_and_replaces_the_list_from_before_sets() {
            let c = Mem::default();
            c.write(&legacy(0), b"{\"a\":").unwrap();
            c.write(&legacy(1), b"\"1\"}").unwrap();
            assert_eq!(read(&c).unwrap().as_deref(), Some("{\"a\":\"1\"}"));
            write(&c, "{}").unwrap();
            assert!(c.m.borrow().keys().all(|k| !k.ends_with("/0") || k.contains("set")), "the old pieces are gone");
            assert_eq!(read(&c).unwrap().as_deref(), Some("{}"));
            forget(&c);
            assert!(c.m.borrow().is_empty());
            assert_eq!(read(&c).unwrap(), None);
        }
    }
}

impl Store for Box<dyn Store> {
    fn read(&self) -> Result<Option<String>, String> {
        (**self).read()
    }
    fn write(&self, text: &str) -> Result<(), String> {
        (**self).write(text)
    }
    fn forget(&self) -> Result<(), String> {
        (**self).forget()
    }
}

static VAULT: Mutex<Option<Vault<Box<dyn Store>>>> = Mutex::new(None);

#[cfg(test)]
thread_local! {
    /// A pretend safe place for this test (see `tests::pretend`).
    static PRETEND: std::cell::RefCell<Option<Vault<Box<dyn Store>>>> = const { std::cell::RefCell::new(None) };
}

fn with<T>(f: impl FnOnce(&mut Vault<Box<dyn Store>>) -> T) -> Option<T> {
    // Tests never touch the real Keychain.
    #[cfg(test)]
    if PRETEND.with(|p| p.borrow().is_some()) {
        return PRETEND.with(|p| p.borrow_mut().as_mut().map(f));
    }
    if cfg!(test) || !system::available() || std::env::var_os("CUTAWAY_KEYS_IN_FILE").is_some() {
        return None;
    }
    let mut v = VAULT.lock().unwrap_or_else(|e| e.into_inner());
    Some(f(v.get_or_insert_with(|| Vault::new(Box::new(system::System)))))
}

/// Whether there's a safe place to use here at all.
pub fn in_use() -> bool {
    with(|_| ()).is_some()
}

/// See `Vault::hide`.
pub fn hide(fields: Vec<(String, &mut String)>, held: &[(String, String)]) {
    // When the store is off, values stay as they are; held placeholders
    // still go back, so a key that couldn't be read isn't lost.
    let mut fields = Some(fields);
    if with(|v| v.hide(fields.take().unwrap_or_default(), held)).is_none() {
        restore_held(&mut fields.unwrap_or_default(), held);
    }
}

/// See `Vault::reveal`.
pub fn reveal(fields: Vec<(String, &mut String)>) -> Vec<(String, String)> {
    let mut fields = Some(fields);
    if let Some(held) = with(|v| v.reveal(fields.take().unwrap_or_default())) {
        return held;
    }
    // No store here: a placeholder is never used as a key.
    let mut held = Vec::new();
    for (name, v) in fields.unwrap_or_default() {
        if v.starts_with(PREFIX) && !in_a_list(&name) {
            held.push((name, std::mem::take(v)));
        }
    }
    held
}

/// Remove every saved key and password from the Keychain or Credential
/// Manager (Remove my data).
pub fn forget_all() -> Result<(), String> {
    with(|v| v.forget()).unwrap_or(Ok(()))
}

/// The values that settings files still use, or None if that can't be told.
fn used_by_files(config_path: &Path) -> Option<HashSet<String>> {
    let mut used = HashSet::new();
    let mut files = Vec::new();
    // (The usual settings file too, when Cutaway was started with another.)
    for config in [config_path.to_path_buf(), crate::config::default_config_path()] {
        // Files beside it count: a copy kept because it couldn't be read can
        // be mended and put back, and it needs its keys then.
        let beside = config.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new(".")).to_path_buf();
        for dir in [beside, crate::config::profiles_dir(&config)] {
            if let Ok(rd) = std::fs::read_dir(dir) {
                files.extend(rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "toml") && !p.is_dir()));
            }
        }
        files.push(config);
    }
    for f in files {
        match std::fs::read(&f) {
            Ok(bytes) => used.extend(ids_in(&String::from_utf8_lossy(&bytes))),
            // Can't tell what it uses: keep everything.
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return None,
            Err(_) => {}
        }
    }
    Some(used)
}

/// Forget values that no settings file (`config_path`, the ones beside it, or
/// the saved shows) uses any more.
pub fn tidy(config_path: &Path) {
    if let Some(used) = used_by_files(config_path) {
        with(|v| v.tidy(&used));
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A pretend safe place.
    #[derive(Clone, Default)]
    pub struct Mem {
        pub text: Arc<Mutex<Option<String>>>,
        /// The person said no.
        pub fail_read: bool,
        pub fail_write: Arc<Mutex<bool>>,
    }

    /// From now on this test's settings keep their keys and passwords in
    /// `mem`, as if Cutaway had just been opened. None: nowhere to keep them.
    pub fn pretend(mem: Option<Mem>) {
        PRETEND.with(|p| *p.borrow_mut() = mem.map(|m| Vault::new(Box::new(m) as Box<dyn Store>)));
    }

    impl Store for Mem {
        fn read(&self) -> Result<Option<String>, String> {
            if self.fail_read {
                return Err("denied".into());
            }
            Ok(self.text.lock().unwrap().clone())
        }
        fn write(&self, text: &str) -> Result<(), String> {
            if *self.fail_write.lock().unwrap() {
                return Err("full".into());
            }
            *self.text.lock().unwrap() = Some(text.to_string());
            Ok(())
        }
        fn forget(&self) -> Result<(), String> {
            *self.text.lock().unwrap() = None;
            Ok(())
        }
    }

    #[test]
    fn hides_and_reveals() {
        let mem = Mem::default();
        let mut v = Vault::new(mem.clone());
        let (mut a, mut b, mut c) = ("live_abc".to_string(), String::new(), "live_abc".to_string());
        v.hide(vec![("a".into(), &mut a), ("b".into(), &mut b), ("c".into(), &mut c)], &[]);
        assert!(a.starts_with(PREFIX));
        assert_eq!(b, "");
        assert_eq!(a, c, "the same value shares one entry");
        assert!(!mem.text.lock().unwrap().clone().unwrap().is_empty());

        // A fresh run reads it back.
        let mut v = Vault::new(mem.clone());
        let held = v.reveal(vec![("a".into(), &mut a), ("b".into(), &mut b)]);
        assert!(held.is_empty());
        assert_eq!(a, "live_abc");

        // Saving the same value again doesn't add another.
        let mut a2 = "live_abc".to_string();
        v.hide(vec![("a".into(), &mut a2)], &[]);
        assert_eq!(a2, c);
        assert_eq!(v.map.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn missing_values_are_held_not_lost() {
        let mem = Mem { fail_read: true, ..Default::default() };
        let mut v = Vault::new(mem.clone());
        let mut k = format!("{PREFIX}0123456789ab");
        let held = v.reveal(vec![("upload.refresh_token".into(), &mut k)]);
        assert_eq!(k, "", "a placeholder is never used as a key");
        assert_eq!(held.len(), 1);

        // Saving puts the placeholder back; a new value stays in the file
        // (the store couldn't be read, so it isn't written over).
        let mut new = "typed".to_string();
        v.hide(vec![("upload.refresh_token".into(), &mut k), ("x".into(), &mut new)], &held);
        assert_eq!(k, format!("{PREFIX}0123456789ab"));
        assert_eq!(new, "typed");
        assert!(mem.text.lock().unwrap().is_none());
    }

    #[test]
    fn a_failed_write_keeps_values_in_the_file() {
        let mem = Mem::default();
        *mem.fail_write.lock().unwrap() = true;
        let mut v = Vault::new(mem.clone());
        let mut k = "secret".to_string();
        v.hide(vec![("k".into(), &mut k)], &[]);
        assert_eq!(k, "secret");
        assert!(v.map.as_ref().unwrap().is_empty());
    }

    /// "Start with fresh settings" keeps the old file beside the new one, "so
    /// nothing is lost": its keys have to stay too.
    #[test]
    fn a_kept_copy_of_the_settings_keeps_its_keys() {
        let dir = std::env::temp_dir().join(format!("cutaway-keys-{}", std::process::id()));
        let config = dir.join("config.toml");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(crate::config::profiles_dir(&config)).unwrap();
        std::fs::write(&config, format!("key = \"{PREFIX}0000000000aa\"\n")).unwrap();
        std::fs::write(crate::config::profiles_dir(&config).join("Quiz.toml"), format!("key = \"{PREFIX}0000000000bb\"\n")).unwrap();
        // (It's kept because it can't be read as settings: it may not even be text.)
        std::fs::write(dir.join("config (couldn't open 2026-12-30 19-30-00).toml"), [b"key = \"", PREFIX.as_bytes(), b"0000000000cc\"\n\xff\xfe ["].concat()).unwrap();
        let used = used_by_files(&config).unwrap();
        for id in ["0000000000aa", "0000000000bb", "0000000000cc"] {
            assert!(used.contains(id), "{id} is still used: {used:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tidy_forgets_unused() {
        let mem = Mem::default();
        let mut v = Vault::new(mem.clone());
        let (mut a, mut b) = ("one".to_string(), "two".to_string());
        v.hide(vec![("a".into(), &mut a), ("b".into(), &mut b)], &[]);
        let used: HashSet<String> = ids_in(&format!("key = \"{a}\"\n")).collect();
        v.tidy(&used);
        let mut v = Vault::new(mem);
        let held = v.reveal(vec![("a".into(), &mut a), ("b".into(), &mut b)]);
        assert_eq!(a, "one");
        assert_eq!(held.len(), 1);
    }
}
