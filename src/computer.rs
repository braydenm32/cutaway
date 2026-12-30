//! What belongs to this computer rather than to the show: the phone remote
//! (on or off, its port and PIN), the MIDI controller and the headphones.
//! A phone or Stream Deck that's connected stays connected when another
//! show is opened, and a show never brings another computer's devices.
//!
//! They're kept in `this-computer.toml`, beside the settings file, and
//! never in a show's file or an export. The running settings (`Config`)
//! hold them too, where the rest of the app reads them, and so does the
//! settings file: that copy is only read when this file isn't there (an
//! older Cutaway's settings) or can't be read.

use crate::config::Config;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Each is None until it's been used on this computer: until then, the
/// first show that comes with one (saved by an older Cutaway) gives it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Computer {
    /// Part of the controller's name ("" = every controller).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub midi_device: Option<String>,
    /// The device you listen on ("" = off).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headphones: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<RemoteHere>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteHere {
    pub enabled: bool,
    pub port: u16,
    pub pin: String,
}

impl Default for RemoteHere {
    fn default() -> Self {
        let r = crate::config::RemoteConfig::default();
        RemoteHere { enabled: r.enabled, port: r.port, pin: r.pin }
    }
}

/// How the name of one put aside because it couldn't be read starts.
pub const UNREADABLE: &str = "this-computer (couldn't open ";

/// Where they're kept, for the settings file `config_path`.
pub fn file(config_path: &Path) -> PathBuf {
    config_path.with_file_name("this-computer.toml")
}

/// Give `to` the computer's settings `from` has.
pub fn carry(from: &Config, to: &mut Config) {
    to.remote.enabled = from.remote.enabled;
    to.remote.port = from.remote.port;
    to.remote.pin = from.remote.pin.clone();
    to.midi.device = from.midi.device.clone();
    to.mix.monitor_device = from.mix.monitor_device.clone();
}

/// Take them out of `cfg`, which is going into a show's file or an export.
pub fn leave_out(cfg: &mut Config) {
    carry(&Config::default(), cfg);
}

impl Computer {
    /// As kept on disk (nothing yet: none of them used). The error never
    /// quotes the file, nor what's wrong in it: that can be the PIN, and the
    /// log goes into problem reports.
    pub fn read(config_path: &Path) -> Result<Self> {
        let p = file(config_path);
        match std::fs::read_to_string(&p) {
            Ok(text) => toml::from_str(&text).map_err(|e| {
                let line = e.span().map_or(1, |s| text.as_bytes()[..s.start.min(text.len())].iter().filter(|b| **b == b'\n').count() + 1);
                anyhow!("line {line} of {} isn't right", p.file_name().unwrap_or_default().to_string_lossy())
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", p.display())),
        }
    }

    /// Cutaway starts: `cfg` (just read from `config_path`) gets this
    /// computer's settings; what isn't kept yet is what `cfg` says.
    pub fn start(cfg: &mut Config, config_path: &Path) -> Self {
        let mut here = Self::read(config_path).unwrap_or_else(|e| {
            eprintln!("{e:#} (using the settings file's copy)");
            Self::default()
        });
        here.put_into(cfg);
        here.follow(cfg);
        here
    }

    /// The window opens with `cfg` (as `start` left it). A file that couldn't
    /// be read is put aside first, or the next save would write over what was
    /// typed in it: then with what to say about it on screen.
    pub fn open(config_path: &Path, cfg: &Config) -> (Self, Option<String>) {
        let (mut here, bad) = match Self::read(config_path) {
            Ok(here) => (here, None),
            Err(e) => {
                let name = format!("{UNREADABLE}{}).toml", chrono::Local::now().format("%Y-%m-%d %H-%M-%S"));
                let kept = std::fs::rename(file(config_path), config_path.with_file_name(&name)).is_ok();
                let kept = if kept { format!(" The file is kept as \"{name}\".") } else { String::new() };
                (Self::default(), Some(format!("Cutaway couldn't read this computer's own settings: {e:#}. The phone remote and its PIN, the MIDI controller and the headphones are as they were before: set them in Cutaway.{kept}")))
            }
        };
        here.follow(cfg);
        (here, bad)
    }

    /// What's in use in `cfg` now is this computer's.
    pub fn follow(&mut self, cfg: &Config) {
        let (r, midi, out) = (&cfg.remote, cfg.midi.device.trim(), cfg.mix.monitor_device.trim());
        if self.remote.is_some() || r.enabled {
            self.remote = Some(RemoteHere { enabled: r.enabled, port: r.port, pin: r.pin.clone() });
        }
        if self.midi_device.is_some() || !midi.is_empty() || cfg.midi.enabled {
            self.midi_device = Some(midi.to_string());
        }
        if self.headphones.is_some() || !out.is_empty() {
            self.headphones = Some(out.to_string());
        }
    }

    fn put_into(&self, cfg: &mut Config) {
        if let Some(r) = &self.remote {
            (cfg.remote.enabled, cfg.remote.pin) = (r.enabled, r.pin.clone());
            // (One typed by hand that the app doesn't take would keep every
            // later change from being saved.)
            if r.port >= 1024 {
                cfg.remote.port = r.port;
            }
        }
        if let Some(d) = &self.midi_device {
            cfg.midi.device = d.clone();
        }
        if let Some(d) = &self.headphones {
            cfg.mix.monitor_device = d.clone();
        }
    }

    /// `show` is being opened in place of `now`: it gets this computer's
    /// settings. One never used here is taken from the show, once, if an
    /// older Cutaway saved it there.
    pub fn open_show(&mut self, show: &mut Config, now: &Config) {
        self.follow(now);
        let mut theirs = Self::default();
        theirs.follow(show);
        self.remote = self.remote.take().or(theirs.remote);
        self.midi_device = self.midi_device.take().or(theirs.midi_device);
        self.headphones = self.headphones.take().or(theirs.headphones);
        carry(now, show);
        self.put_into(show);
    }

    /// Keep them on disk, if that isn't what's there already.
    pub fn save(&self, config_path: &Path) -> Result<()> {
        if Self::read(config_path).is_ok_and(|was| was == *self) {
            return Ok(());
        }
        let text = format!("# This computer's own settings, whichever show is open (Cutaway writes this file).\n\n{}", toml::to_string_pretty(self)?);
        crate::config::write_settings_text(&file(config_path), &text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::profiles;

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cutaway-computer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn with(pin: &str, port: u16, midi: &str, out: &str) -> Config {
        let mut c = Config::default();
        c.remote.enabled = !pin.is_empty();
        (c.remote.pin, c.remote.port) = (pin.into(), port);
        c.midi.device = midi.into();
        c.mix.monitor_device = out.into();
        c
    }

    fn here(c: &Config) -> (bool, u16, &str, &str, &str) {
        (c.remote.enabled, c.remote.port, &c.remote.pin, &c.midi.device, &c.mix.monitor_device)
    }

    /// A show's file as an older Cutaway wrote it, with the PIN and devices in it.
    fn old_show(dir: &Path, name: &str, mut c: Config) {
        c.ui.profile = name.into();
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(format!("{name}.toml")), toml::to_string_pretty(&c).unwrap()).unwrap();
    }

    #[test]
    fn switching_between_old_shows_keeps_this_computers_pin_and_devices() {
        let d = temp("switch");
        let (config, shows) = (d.join("config.toml"), d.join("profiles"));
        // As an older version left it: Friday open, Sunday saved with others.
        let mut cfg = with("111111", 8790, "nanoKONTROL", "Headphones (USB)");
        cfg.save(&config).unwrap();
        let mut sunday = with("222222", 9000, "APC mini", "default");
        sunday.output.folder = "/Volumes/Sunday".into();
        sunday.remote.marker_labels = "Amen".into();
        old_show(&shows, "Friday", with("111111", 8790, "nanoKONTROL", "Headphones (USB)"));
        old_show(&shows, "Sunday", sunday);
        let mut computer = Computer::start(&mut cfg, &config);
        let ours = (true, 8790, "111111", "nanoKONTROL", "Headphones (USB)");
        assert_eq!(here(&cfg), ours);
        for name in ["Sunday", "Friday", "Sunday"] {
            let mut show = profiles::load(&shows, name).unwrap();
            computer.open_show(&mut show, &cfg);
            assert_eq!(here(&show), ours, "{name}");
            cfg = show;
        }
        assert_eq!(cfg.output.folder, PathBuf::from("/Volumes/Sunday"), "the recording folder is the show's");
        assert_eq!(cfg.remote.marker_labels, "Amen", "so are the marker names");
        // Changed while Sunday is open: it's the computer's in Friday too.
        cfg.remote.pin = "333333".into();
        cfg.mix.monitor_device = String::new();
        let mut show = profiles::load(&shows, "Friday").unwrap();
        computer.open_show(&mut show, &cfg);
        assert_eq!(here(&show), (true, 8790, "333333", "nanoKONTROL", ""), "off stays off");
        // Kept over a restart, whatever the settings file says by then.
        computer.save(&config).unwrap();
        let mut again = Config::load(&config).unwrap();
        assert_eq!(Computer::start(&mut again, &config), computer);
        assert_eq!(here(&again), here(&show));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_show_file_has_no_pin_or_devices_in_it() {
        let d = temp("file");
        let mut cfg = with("111111", 9100, "nanoKONTROL", "Headphones (USB)");
        cfg.midi.enabled = true;
        cfg.osc.port = 9200;
        profiles::save(&d, "Friday", &cfg).unwrap();
        let text = std::fs::read_to_string(d.join("Friday.toml")).unwrap();
        for word in ["111111", "9100", "nanoKONTROL", "Headphones (USB)"] {
            assert!(!text.contains(word), "{word}");
        }
        let back = profiles::load(&d, "Friday").unwrap();
        assert!(back.midi.enabled && back.osc.port == 9200, "the rest is the show's");
        // An export the same.
        let export = d.join("export.txt");
        cfg.save_without_secrets(&export).unwrap();
        let text = std::fs::read_to_string(&export).unwrap();
        assert!(!text.contains("111111") && !text.contains("9100") && !text.contains("nanoKONTROL") && !text.contains("Headphones (USB)"));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_computer_that_never_had_them_takes_an_old_shows_once() {
        let d = temp("once");
        let config = d.join("config.toml");
        // A fresh install: nothing used yet, and nothing written about it.
        let mut cfg = Config::default();
        let mut computer = Computer::start(&mut cfg, &config);
        assert_eq!(computer, Computer::default());
        assert_eq!(here(&cfg), here(&Config::default()));
        // A show saved now brings nothing.
        let mut show = Config::default();
        computer.open_show(&mut show, &cfg);
        assert_eq!(computer, Computer::default());
        // An old one gives its own, once.
        let mut first = with("222222", 9000, "APC mini", "");
        computer.open_show(&mut first, &show);
        assert_eq!(here(&first), (true, 9000, "222222", "APC mini", ""));
        // The next gives only what's still missing.
        let mut second = with("111111", 8790, "nanoKONTROL", "default");
        computer.open_show(&mut second, &first);
        assert_eq!(here(&second), (true, 9000, "222222", "APC mini", "default"));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_damaged_file_falls_back_on_the_settings_files_copy() {
        let d = temp("damaged");
        let config = d.join("config.toml");
        std::fs::write(file(&config), "[remote\npin = ").unwrap();
        let mut cfg = with("111111", 8790, "", "default");
        let computer = Computer::start(&mut cfg, &config);
        assert_eq!(here(&cfg), (true, 8790, "111111", "", "default"));
        computer.save(&config).unwrap();
        assert_eq!(Computer::read(&config).unwrap(), computer, "and it's written afresh");
        std::fs::remove_dir_all(&d).ok();
    }

    /// `pin = 482913`, typed by hand without its quotes: neither the log nor
    /// the screen (which goes in the log too) says it, and what was typed is
    /// kept rather than written over.
    #[test]
    fn a_mistyped_pin_is_never_said_and_the_file_is_kept() {
        for typed in ["pin = 482913", "pin = \"482913", "pin 482913", "port = \"482913\"", "482913"] {
            let d = temp("typo");
            let config = d.join("config.toml");
            let text = format!("# Mine\n[remote]\nenabled = true\n{typed}\n");
            std::fs::write(file(&config), &text).unwrap();
            let said = format!("{:#} {0:?}", Computer::read(&config).unwrap_err());
            assert!(!said.contains("482913") && said.contains("line 4 of this-computer.toml"), "{said}");
            let mut cfg = with("111111", 8790, "", "");
            Computer::start(&mut cfg, &config);
            let (computer, bad) = Computer::open(&config, &cfg);
            let bad = bad.unwrap();
            assert!(!bad.contains("482913") && bad.contains("line 4"), "{bad}");
            assert_eq!(here(&cfg), (true, 8790, "111111", "", ""));
            computer.save(&config).unwrap();
            let kept = std::fs::read_dir(&d).unwrap().flatten().find(|e| e.file_name().to_string_lossy().starts_with(UNREADABLE)).unwrap();
            assert_eq!(std::fs::read_to_string(kept.path()).unwrap(), text);
            // Said once: the next start reads the new one.
            assert_eq!(Computer::open(&config, &cfg), (computer, None));
            std::fs::remove_dir_all(&d).ok();
        }
    }

    #[test]
    fn a_port_the_app_doesnt_take_is_left_out() {
        let d = temp("port");
        let config = d.join("config.toml");
        std::fs::write(file(&config), "[remote]\nenabled = true\nport = 80\npin = \"4821\"\n").unwrap();
        let mut cfg = with("111111", 8790, "", "");
        Computer::start(&mut cfg, &config);
        assert_eq!(here(&cfg), (true, 8790, "4821", "", ""));
        assert!(cfg.validate().is_ok(), "or no later change could be saved");
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn an_old_export_brings_no_pin_or_devices() {
        let d = temp("import");
        let p = d.join("theirs.toml");
        std::fs::write(&p, toml::to_string_pretty(&with("999999", 9999, "Theirs", "Their speakers")).unwrap()).unwrap();
        let (cfg, notes) = Config::load_import(&p).unwrap();
        assert_eq!(here(&cfg), here(&Config::default()));
        assert!(!notes.iter().any(|n| n.contains("remote")), "{notes:?}");
        std::fs::remove_dir_all(&d).ok();
    }
}
