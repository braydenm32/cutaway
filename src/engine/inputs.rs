//! The engine's devices: each video source and audio input can be closed
//! and reopened while everything else keeps running, so a camera that's
//! unplugged (or wasn't plugged in at start) comes back by itself.

use crate::util::LockExt;
use super::audio::InputShared;
use super::feed::AudioHub;
use super::netsrc::NetStatus;
use super::player::PlayerControl;
use super::sources::{self, Running, SourceSlot};
use crate::config::{AudioConfig, SourceConfig};
use crate::devices::{self, DeviceInfo, Kind};
use crate::media::{clock, AudioBlock, NS_PER_SEC};
use anyhow::Result;
use crossbeam_channel::Sender;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// Test pictures and tones never disconnect.
fn is_generated(device: &str) -> bool {
    let d = device.trim().to_lowercase();
    d == "test" || d.starts_with("test:") || d == "pads"
}

/// Whether opening needs the list of connected devices.
pub fn needs_device_list(device: &str) -> bool {
    let d = device.trim().to_lowercase();
    !(is_generated(&d) || crate::platform::capture::is_screen(&d) || d == "default" || d.is_empty() || d == "media" || d.starts_with("source:") || d.starts_with("ndi:") || d.starts_with("frame:") || d.starts_with("vptz:") || d.starts_with("app:") || d == "pads" || d.starts_with("guest:") || d.starts_with("guest-screen:") || d.starts_with("phone:") || super::netsrc::is_network(&d))
}

pub struct VideoInput {
    pub index: usize,
    /// As it was opened. (Its name can change while it runs: see `name`.)
    pub cfg: SourceConfig,
    /// What it's called now.
    name: Mutex<String>,
    pub slot: Arc<SourceSlot>,
    hub: Arc<AudioHub>,
    running: Mutex<Option<Box<dyn Running>>>,
    description: Mutex<String>,
    /// Media player controls, when this source is a player.
    pub player: Mutex<Option<Arc<PlayerControl>>>,
    /// Connection state, for network and NDI inputs.
    pub net: NetStatus,
    links: sources::Links,
    /// The camera it has open (its system ID).
    camera: Mutex<Option<String>>,
}

impl VideoInput {
    /// `peers`: every source's frames by name (auto-framed sources are cut
    /// from one of them).
    /// `camera_ids`: every source's saved camera ID (a camera another
    /// source owns is never taken by name).
    /// `known`: the close-up it was, whose people it goes on with.
    pub fn new(index: usize, cfg: SourceConfig, slot: Arc<SourceSlot>, hub: Arc<AudioHub>, peers: Arc<Vec<(String, Arc<SourceSlot>)>>, camera_ids: sources::CameraIds, known: Option<&super::framing::FramingShared>) -> Arc<Self> {
        use super::framing::FramingShared;
        let framing = cfg.framed_from().is_some().then(|| known.map_or_else(|| FramingShared::new(&cfg.framing), |k| FramingShared::carry_on(&cfg.framing, k)));
        // (Nobody's named until it has found them.)
        slot.named.store(framing.is_none() || cfg.framing.follow == crate::config::FramingFollow::Everyone, Ordering::Relaxed);
        let ptz = super::ptz::PtzCamera::for_source(&cfg);
        Arc::new(VideoInput {
            index,
            name: Mutex::new(cfg.name.clone()),
            cfg,
            slot,
            hub,
            running: Mutex::new(None),
            description: Mutex::new("not connected".into()),
            player: Mutex::new(None),
            net: Default::default(),
            links: sources::Links { peers, framing, ptz: Mutex::new(ptz), camera_ids },
            camera: Mutex::new(None),
        })
    }

    /// What the source is called now.
    pub fn name(&self) -> String {
        self.name.lock_ok().clone()
    }

    pub fn uid(&self) -> u64 {
        self.cfg.uid
    }

    /// Renamed while it runs (the engine does this for the kinds that carry
    /// on through a rename: `sources::keeps_running_when_renamed`).
    pub fn set_name(&self, name: &str) {
        *self.name.lock_ok() = name.to_string();
    }

    /// Pan, tilt and zoom controls (a PTZ camera, or a virtual one).
    pub fn ptz(&self) -> Option<Arc<super::ptz::PtzCamera>> {
        self.links.ptz.lock_ok().clone()
    }

    /// Follow new PTZ settings: adjust the controls, or remake them (and
    /// reopen an NDI camera so its receiver gets the new ones).
    pub fn update_ptz(&self, cfg: &SourceConfig, devices: &[DeviceInfo]) {
        let current = self.ptz();
        match &current {
            Some(p) if !p.needs_remaking(cfg) => p.configure(&cfg.ptz),
            None if !cfg.has_ptz() => {}
            _ => {
                *self.links.ptz.lock_ok() = super::ptz::PtzCamera::for_source(cfg);
                let ndi = |p: &Option<Arc<super::ptz::PtzCamera>>| p.as_ref().is_some_and(|p| p.ndi_rx.is_some());
                if ndi(&current) || ndi(&self.links.ptz.lock_ok()) {
                    let _ = self.open(devices);
                }
            }
        }
    }

    /// Live framing settings and state, for auto-framed sources.
    pub fn framing(&self) -> Option<&Arc<super::framing::FramingShared>> {
        self.links.framing.as_ref()
    }

    /// (Re)open the device. `devices` is only needed for real cameras.
    pub fn open(&self, devices: &[DeviceInfo]) -> Result<String> {
        self.close();
        let mut extras = sources::Extras::default();
        let (running, desc) =
            crate::util::guard("Opening the device", || sources::start_video(self.index, &self.cfg, devices, self.slot.clone(), &self.hub, &self.net, &self.links, &mut extras))?;
        *self.running.lock_ok() = Some(running);
        *self.description.lock_ok() = desc.clone();
        *self.player.lock_ok() = extras.player;
        *self.camera.lock_ok() = extras.camera_id;
        Ok(desc)
    }

    /// Open on a camera found by name, while the one it saved isn't
    /// plugged in (moved to another port, or a spare of the same kind).
    pub fn on_stand_in(&self) -> bool {
        let own = self.cfg.device_id.trim();
        !own.is_empty() && self.camera.lock_ok().as_deref().is_some_and(|c| c != own)
    }

    /// Its own camera (the saved ID) is plugged in.
    pub fn own_camera_listed(&self, cache: &mut DeviceCache) -> bool {
        let own = self.cfg.device_id.trim();
        !own.is_empty() && cache.video(&self.cfg.device).iter().any(|d| d.id == own)
    }

    /// Network/NDI inputs reconnect by themselves (and close-ups, auto-framed
    /// or aimed, follow their camera); the watchdog only reports them.
    pub fn self_managed(&self) -> bool {
        let d = self.cfg.device.trim().to_lowercase();
        super::netsrc::is_network(&d) || d.starts_with("ndi:") || d == "media" || d.starts_with("frame:") || d.starts_with("vptz:") || d.starts_with("guest:") || d.starts_with("guest-screen:") || d.starts_with("phone:")
    }

    pub fn close(&self) {
        let old = self.running.lock_ok().take();
        drop(old);
    }

    /// As if its driver did `f` when it's told to close.
    #[cfg(test)]
    pub fn on_close(&self, f: impl FnOnce() + Send + 'static) {
        struct Driver<F: FnOnce() + Send + 'static>(Option<F>, #[allow(dead_code)] Option<Box<dyn Running>>);
        impl<F: FnOnce() + Send + 'static> Drop for Driver<F> {
            fn drop(&mut self) {
                self.0.take().unwrap()();
            }
        }
        let mut running = self.running.lock_ok();
        *running = Some(Box::new(Driver(Some(f), running.take())));
    }

    pub fn is_open(&self) -> bool {
        self.running.lock_ok().is_some()
    }

    /// Open and delivering pictures.
    pub fn alive(&self) -> bool {
        self.is_open() && !self.slot.stale(3.0)
    }

    pub fn description(&self) -> String {
        self.description.lock_ok().clone()
    }

    pub fn reconnectable(&self) -> bool {
        !is_generated(&self.cfg.device)
    }
}

pub struct AudioInputDev {
    pub index: usize,
    pub cfg: AudioConfig,
    tx: Sender<AudioBlock>,
    hub: Arc<AudioHub>,
    pub shared: Arc<InputShared>,
    running: Mutex<Option<Box<dyn Running>>>,
    description: Mutex<String>,
    channels: AtomicU32,
    /// The device IDs the show's other inputs have saved (see `devices::find_input`).
    claimed: Mutex<Vec<String>>,
}

/// The device IDs saved by every input but the `i`th.
pub fn claimed_by_others(list: &[AudioConfig], i: usize) -> Vec<String> {
    list.iter().enumerate().filter(|(j, a)| *j != i && !a.device_id.trim().is_empty()).map(|(_, a)| a.device_id.trim().to_string()).collect()
}

impl AudioInputDev {
    pub fn new(index: usize, cfg: AudioConfig, tx: Sender<AudioBlock>, shared: Arc<InputShared>, hub: Arc<AudioHub>) -> Arc<Self> {
        let channels = AtomicU32::new(cfg.channels);
        Arc::new(AudioInputDev { index, cfg, tx, hub, shared, running: Mutex::new(None), description: Mutex::new("not connected".into()), channels, claimed: Mutex::new(Vec::new()) })
    }

    /// The device IDs the other inputs have saved (when the show's inputs change).
    pub fn set_claimed(&self, claimed: Vec<String>) {
        *self.claimed.lock_ok() = claimed;
    }

    /// (Re)open the device. Returns a description and, if the device has
    /// fewer channels than configured, a note saying so.
    pub fn open(&self, devices: &[DeviceInfo]) -> Result<(String, Option<String>)> {
        self.close();
        let claimed = self.claimed.lock_ok().clone();
        let started = crate::util::guard("Opening the device", || sources::start_audio(self.index, &self.cfg, &claimed, devices, self.tx.clone(), &self.hub))?;
        let desc = format!("{} · {} ch @ {} Hz", started.description, started.channels, started.rate);
        let note = (started.channels as u32 != self.cfg.channels)
            .then(|| format!("the device gives {} channels ({} set)", started.channels, self.cfg.channels));
        self.channels.store(started.channels as u32, Ordering::Relaxed);
        *self.running.lock_ok() = Some(started.running);
        *self.description.lock_ok() = desc.clone();
        Ok((desc, note))
    }

    pub fn close(&self) {
        let old = self.running.lock_ok().take();
        drop(old);
    }

    pub fn is_open(&self) -> bool {
        self.running.lock_ok().is_some()
    }

    /// Open and delivering audio.
    pub fn alive(&self) -> bool {
        self.is_open() && clock::now() - self.shared.last_seen() < 3 * NS_PER_SEC
    }

    pub fn description(&self) -> String {
        self.description.lock_ok().clone()
    }

    pub fn channels(&self) -> u32 {
        self.channels.load(Ordering::Relaxed)
    }

    pub fn reconnectable(&self) -> bool {
        !is_generated(&self.cfg.device) && !self.from_source()
    }

    /// Sound from a video source: present whenever that source sends it
    /// (silence between clips is normal, not a fault).
    pub fn from_source(&self) -> bool {
        self.cfg.device.trim().starts_with("source:")
    }

    /// Quiet spells and gaps are normal: sound from a source or an app.
    pub fn gaps_expected(&self) -> bool {
        let d = self.cfg.device.trim();
        self.from_source() || d.starts_with("app:")
    }
}

/// Lists devices at most once per call site, only when needed.
#[derive(Default)]
pub struct DeviceCache {
    video: Option<Vec<DeviceInfo>>,
    audio: Option<Vec<DeviceInfo>>,
}

impl DeviceCache {
    pub fn video(&mut self, spec: &str) -> &[DeviceInfo] {
        if !needs_device_list(spec) {
            return &[];
        }
        self.video.get_or_insert_with(|| devices::list(Kind::Video))
    }

    pub fn audio(&mut self, spec: &str) -> &[DeviceInfo] {
        if !needs_device_list(spec) {
            return &[];
        }
        self.audio.get_or_insert_with(|| devices::list(Kind::Audio))
    }
}
