//! MIDI controllers: pads and buttons run commands; faders set input
//! levels; pads light up to show what's on air (where the controller
//! supports it).
//!
//! A mapping is a message ("note 36", "cc 20", "note 36 ch 10") and a
//! command (see `control`). For a fader, map a CC to `fader:<input>`.

use super::{Action, Request};
use crate::config::{MidiConfig, MidiMapping};
use crate::engine::Waker;
use crossbeam_channel::Sender;
use std::sync::{Arc, Mutex};

/// A parsed message pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Msg {
    Note { ch: u8, note: u8 },
    Cc { ch: u8, cc: u8 },
}

impl Msg {
    pub fn parse(s: &str) -> Option<Msg> {
        let words: Vec<String> = s.split_whitespace().map(|w| w.to_lowercase()).collect();
        let num = |i: usize| words.get(i).and_then(|w| w.parse::<u8>().ok());
        let ch = match words.iter().position(|w| w == "ch" || w == "channel") {
            Some(i) => num(i + 1)?.clamp(1, 16) - 1,
            None => 0,
        };
        match words.first()?.as_str() {
            "note" => Some(Msg::Note { ch, note: num(1)?.min(127) }),
            "cc" => Some(Msg::Cc { ch, cc: num(1)?.min(127) }),
            _ => None,
        }
    }

    pub fn describe(&self) -> String {
        match *self {
            Msg::Note { ch: 0, note } => format!("note {note}"),
            Msg::Note { ch, note } => format!("note {note} ch {}", ch + 1),
            Msg::Cc { ch: 0, cc } => format!("cc {cc}"),
            Msg::Cc { ch, cc } => format!("cc {cc} ch {}", ch + 1),
        }
    }

    /// From raw bytes: (message, value). Note-offs come back as value 0.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn from_bytes(b: &[u8]) -> Option<(Msg, u8)> {
        let (status, d1, d2) = (*b.first()?, *b.get(1)?, *b.get(2).unwrap_or(&0));
        let ch = status & 0x0f;
        match status & 0xf0 {
            0x90 => Some((Msg::Note { ch, note: d1 }, d2)),
            0x80 => Some((Msg::Note { ch, note: d1 }, 0)),
            0xB0 => Some((Msg::Cc { ch, cc: d1 }, d2)),
            _ => None,
        }
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn bytes(&self, value: u8) -> [u8; 3] {
        match *self {
            Msg::Note { ch, note } => [0x90 | ch, note, value.min(127)],
            Msg::Cc { ch, cc } => [0xB0 | ch, cc, value.min(127)],
        }
    }
}

/// The command a mapping runs for a message value (None: ignore).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn action_for(m: &MidiMapping, msg: Msg, value: u8) -> Option<Action> {
    let a = m.action.trim();
    if let Some(input) = a.strip_prefix("fader:") {
        let db = super::fader_db(value as f64 / 127.0);
        return Action::parse(&format!("gain:{input}:{db:.1}")).ok();
    }
    let pressed = match msg {
        Msg::Note { .. } => value > 0,
        Msg::Cc { .. } => value >= 64,
    };
    if pressed {
        Action::parse(a).ok()
    } else {
        // Letting go: hold pads, talkback and a moving camera stop, as with a held key.
        super::shortcuts::release_of(a)
    }
}

/// Shared with the settings window ("learn").
#[derive(Default)]
pub struct MidiShared {
    /// Last message received (for learning a mapping).
    pub last: Mutex<Option<(Msg, std::time::Instant)>>,
    /// Controllers connected.
    pub connected: Mutex<Vec<String>>,
}

/// A controller as the system lists it.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct Port {
    id: String,
    name: String,
}

/// How often to look for controllers plugged in or pulled out.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
const LOOK_EVERY: std::time::Duration = std::time::Duration::from_secs(1);

/// Between the controllers that are open and the ones there now: which of
/// the open ones are gone, and which of those there aren't open yet. (Two of
/// the same kind can look alike, so each counts once.)
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
fn changes(open: &[Port], there: &[Port]) -> (Vec<usize>, Vec<usize>) {
    let mut new: Vec<usize> = (0..there.len()).collect();
    let mut gone = Vec::new();
    for (i, o) in open.iter().enumerate() {
        match new.iter().position(|t| there[*t] == *o) {
            Some(at) => {
                new.remove(at);
            }
            None => gone.push(i),
        }
    }
    (gone, new)
}

pub fn available() -> bool {
    cfg!(any(target_os = "macos", windows))
}

#[cfg(any(target_os = "macos", windows))]
mod imp {
    use super::*;
    use crate::util::LockExt;
    use midir::{MidiInput, MidiInputConnection, MidiInputPort, MidiOutput, MidiOutputConnection};
    use std::collections::HashMap;

    /// The controllers that are open now.
    #[derive(Default)]
    struct Open {
        inputs: Vec<(Port, MidiInputConnection<()>)>,
        outputs: Vec<Lights>,
        /// Ones that couldn't be opened (said once each; tried again).
        refused: Vec<Port>,
    }

    /// A controller's lights, and what each was last sent.
    struct Lights {
        port: Port,
        out: MidiOutputConnection,
        sent: HashMap<Msg, u8>,
    }

    pub struct Midi {
        open: Arc<Mutex<Open>>,
        /// Let go of to end the thread that looks for controllers.
        stop: Option<Sender<()>>,
        pub shared: Arc<MidiShared>,
    }

    pub fn port_names() -> Vec<String> {
        let Ok(m) = MidiInput::new("Cutaway") else { return Vec::new() };
        m.ports().iter().filter_map(|p| m.port_name(p).ok()).collect()
    }

    /// What's needed to open a controller, whenever it's plugged in.
    struct Opener {
        cfg: MidiConfig,
        requests: Sender<Request>,
        waker: Waker,
        shared: Arc<MidiShared>,
        input: MidiInput,
        output: Option<MidiOutput>,
    }

    impl Opener {
        fn matches(&self, name: &str) -> bool {
            let want = self.cfg.device.trim().to_lowercase();
            want.is_empty() || name.to_lowercase().contains(&want)
        }

        /// Open what's been plugged in and let go of what's gone; the ones
        /// still there are left alone.
        fn look(&self, open: &mut Open) {
            let ports: Vec<_> = self.input.ports().into_iter().filter_map(|p| Some((Port { id: p.id(), name: self.input.port_name(&p).ok()? }, p))).filter(|(p, _)| self.matches(&p.name)).collect();
            let there: Vec<Port> = ports.iter().map(|(p, _)| p.clone()).collect();
            let before: Vec<Port> = open.inputs.iter().map(|(p, _)| p.clone()).collect();
            let (gone, new) = changes(&before, &there);
            for i in gone.iter().rev() {
                eprintln!("MIDI: {} was unplugged", open.inputs.remove(*i).0.name);
            }
            open.refused.retain(|p| there.contains(p));
            for i in &new {
                let (port, p) = &ports[*i];
                match self.connect(p) {
                    Ok(c) => {
                        eprintln!("MIDI: listening to {}", port.name);
                        open.refused.retain(|r| r != port);
                        open.inputs.push((port.clone(), c));
                    }
                    Err(e) if !open.refused.contains(port) => {
                        eprintln!("MIDI: couldn't open {}: {e}", port.name);
                        open.refused.push(port.clone());
                    }
                    Err(_) => {}
                }
            }
            let names: Vec<String> = open.inputs.iter().map(|(p, _)| p.name.clone()).collect();
            let mut connected = self.shared.connected.lock_ok();
            if *connected != names {
                *connected = names;
                drop(connected);
                (self.waker)();
            }
            let Some(output) = &self.output else { return };
            let ports: Vec<_> = output.ports().into_iter().filter_map(|p| Some((Port { id: p.id(), name: output.port_name(&p).ok()? }, p))).filter(|(p, _)| self.matches(&p.name)).collect();
            let there: Vec<Port> = ports.iter().map(|(p, _)| p.clone()).collect();
            let before: Vec<Port> = open.outputs.iter().map(|o| o.port.clone()).collect();
            let (gone, new) = changes(&before, &there);
            for i in gone.iter().rev() {
                open.outputs.remove(*i);
            }
            for i in &new {
                let (port, p) = &ports[*i];
                if let Some(out) = MidiOutput::new("Cutaway").ok().and_then(|o| o.connect(p, "Cutaway out").ok()) {
                    open.outputs.push(Lights { port: port.clone(), out, sent: HashMap::new() });
                }
            }
        }

        fn connect(&self, p: &MidiInputPort) -> anyhow::Result<MidiInputConnection<()>> {
            let input = MidiInput::new("Cutaway")?;
            let (map, tx, sh, wk) = (self.cfg.mappings.clone(), self.requests.clone(), self.shared.clone(), self.waker.clone());
            let cb = move |_t: u64, bytes: &[u8], _: &mut ()| {
                let Some((msg, value)) = Msg::from_bytes(bytes) else { return };
                *sh.last.lock_ok() = Some((msg, std::time::Instant::now()));
                for m in map.iter().filter(|m| Msg::parse(&m.message) == Some(msg)) {
                    if let Some(a) = action_for(m, msg, value) {
                        let _ = tx.send(Request { action: a, reply: None, deadline: None });
                        wk();
                    }
                }
            };
            input.connect(p, "Cutaway in", cb, ()).map_err(|e| anyhow::anyhow!("{e}"))
        }
    }

    impl Midi {
        pub fn start(cfg: &MidiConfig, requests: Sender<Request>, waker: Waker) -> anyhow::Result<Midi> {
            let shared = Arc::new(MidiShared::default());
            let opener = Opener {
                cfg: cfg.clone(),
                requests,
                waker,
                shared: shared.clone(),
                input: MidiInput::new("Cutaway")?,
                output: if cfg.feedback { Some(MidiOutput::new("Cutaway")?) } else { None },
            };
            // What's plugged in now, at once; then a look every second on a
            // thread, for one plugged in later or whose cable was knocked out.
            let open = Arc::new(Mutex::new(Open::default()));
            opener.look(&mut open.lock_ok());
            let (stop, stopped) = crossbeam_channel::bounded::<()>(0);
            let theirs = open.clone();
            std::thread::Builder::new().name("midi".into()).spawn(move || {
                while stopped.recv_timeout(LOOK_EVERY) == Err(crossbeam_channel::RecvTimeoutError::Timeout) {
                    let mut open = theirs.lock_ok();
                    // (Stopped while waiting its turn: open nothing more.)
                    if stopped.try_recv() == Err(crossbeam_channel::TryRecvError::Disconnected) {
                        return;
                    }
                    // (A controller can answer oddly while it's being pulled
                    // out; the next look tries again.)
                    let _ = crate::util::guard("Looking for MIDI controllers", || {
                        opener.look(&mut open);
                        Ok(())
                    });
                }
            })?;
            Ok(Midi { open, stop: Some(stop), shared })
        }

        /// Light pads: (message, value). Only changes are sent.
        pub fn feedback(&mut self, lights: &[(Msg, u8)]) {
            // (While a controller is being opened, which can take a moment,
            // nothing waits here: the next pass sends them.)
            let Ok(mut open) = self.open.try_lock() else { return };
            for o in &mut open.outputs {
                for (m, v) in lights {
                    if o.sent.get(m) == Some(v) {
                        continue;
                    }
                    o.sent.insert(*m, *v);
                    let _ = o.out.send(&m.bytes(*v));
                }
            }
        }
    }

    impl Drop for Midi {
        /// Let go of every controller before returning: MIDI may be started
        /// again straight after, and Windows gives each to one user at a time.
        fn drop(&mut self) {
            self.stop = None;
            let open = std::mem::take(&mut *self.open.lock_ok());
            drop(open);
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use super::*;

    pub struct Midi {
        pub shared: Arc<MidiShared>,
    }

    pub fn port_names() -> Vec<String> {
        Vec::new()
    }

    impl Midi {
        pub fn start(_cfg: &MidiConfig, _requests: Sender<Request>, _waker: Waker) -> anyhow::Result<Midi> {
            anyhow::bail!("MIDI controllers aren't available in this build (macOS and Windows only)")
        }
        pub fn feedback(&mut self, _lights: &[(Msg, u8)]) {}
    }
}

pub use imp::{port_names, Midi};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_and_mappings() {
        assert_eq!(Msg::parse("note 36"), Some(Msg::Note { ch: 0, note: 36 }));
        assert_eq!(Msg::parse("CC 20 ch 10"), Some(Msg::Cc { ch: 9, cc: 20 }));
        assert_eq!(Msg::parse("note 36 ch 10").unwrap().describe(), "note 36 ch 10");
        assert_eq!(Msg::from_bytes(&[0x99, 36, 100]), Some((Msg::Note { ch: 9, note: 36 }, 100)));
        assert_eq!(Msg::from_bytes(&[0x80, 36, 64]), Some((Msg::Note { ch: 0, note: 36 }, 0)));
        let m = MidiMapping { message: "note 36".into(), action: "scene:2".into() };
        assert_eq!(action_for(&m, Msg::Note { ch: 0, note: 36 }, 90), Some(Action::parse("scene:2").unwrap()));
        assert_eq!(action_for(&m, Msg::Note { ch: 0, note: 36 }, 0), None, "note off does nothing");
        let t = MidiMapping { message: "note 37".into(), action: "talkback:on".into() };
        assert_eq!(action_for(&t, Msg::Note { ch: 0, note: 37 }, 0), Action::parse("talkback:off").ok(), "letting go of talkback");
        let f = MidiMapping { message: "cc 7".into(), action: "fader:Mic".into() };
        assert_eq!(action_for(&f, Msg::Cc { ch: 0, cc: 7 }, 100), Some(Action::parse("gain:Mic:0").unwrap()));
        assert_eq!(action_for(&f, Msg::Cc { ch: 0, cc: 7 }, 127), Some(Action::parse("gain:Mic:12").unwrap()));
    }
    #[test]
    fn a_controller_plugged_in_later_is_opened_and_one_pulled_out_let_go() {
        let port = |id: &str, name: &str| Port { id: id.into(), name: name.into() };
        let (pads, faders) = (port("usb1", "Launchpad"), port("usb2", "nanoKONTROL2"));
        assert_eq!(changes(&[], &[pads.clone()]), (vec![], vec![0]), "plugged in after Cutaway started");
        assert_eq!(changes(&[pads.clone(), faders.clone()], &[faders.clone()]), (vec![0], vec![]), "its cable knocked out; the other left alone");
        assert_eq!(changes(&[faders.clone()], &[faders.clone(), pads.clone()]), (vec![], vec![1]), "plugged back in");
        assert_eq!(changes(&[pads.clone()], &[pads.clone(), pads.clone()]), (vec![], vec![1]), "a second one just like it");
        assert_eq!(changes(&[pads.clone(), pads.clone()], &[pads.clone()]), (vec![1], vec![]));
        assert_eq!(changes(&[pads.clone()], &[pads]), (vec![], vec![]));
    }
}
