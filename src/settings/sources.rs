//! Sources › All sources (and its other tabs: Close-ups & PTZ, Network & phone feeds, Media & playlists): cameras, capture cards, the screen, test
//! pictures, media players and network inputs, plus each source's crop,
//! colour and keying.

use crate::util::LockExt;
use super::*;
use crate::config::{FramingConfig, FramingFollow, FramingShot, MediaConfig, SourceLook};
use crate::engine::netsrc::{self, NetSpec};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SourceKind {
    Device,
    Screen,
    Test,
    Media,
    SrtListen,
    SrtCall,
    Rtmp,
    Ndi,
    Framed,
    VirtualPtz,
    Phone,
    /// Made in Remote guests (with its audio input), so not offered here.
    Guest,
}

/// The picture a test source shows. With none chosen the engine picks one by
/// the source's place in the list (start_video in engine/sources.rs).
fn pattern_shown(device: &str, place: usize) -> &str {
    device.strip_prefix("test:").unwrap_or(TEST_PATTERN_NAMES[place % TEST_PATTERN_NAMES.len()])
}

impl SourceKind {
    /// The Type menu, in groups. The SRT and RTMP kinds share one entry
    /// ("Network feed") and are picked under it.
    const MENU: [(&'static str, &'static [SourceKind]); 4] = [
        ("Cameras and screens", &[SourceKind::Device, SourceKind::Screen, SourceKind::Phone]),
        ("Close-ups of part of a camera", &[SourceKind::VirtualPtz, SourceKind::Framed]),
        ("From the network", &[SourceKind::SrtListen, SourceKind::Ndi]),
        ("Other", &[SourceKind::Media, SourceKind::Test]),
    ];
    const NETWORK: [SourceKind; 3] = [SourceKind::SrtListen, SourceKind::SrtCall, SourceKind::Rtmp];

    fn is_network_feed(self) -> bool {
        Self::NETWORK.contains(&self)
    }

    fn of(device: &str) -> SourceKind {
        let d = device.trim().to_lowercase();
        if crate::platform::capture::is_screen(&d) {
            SourceKind::Screen
        } else if d == "test" || d.starts_with("test:") {
            SourceKind::Test
        } else if d == "media" {
            SourceKind::Media
        } else if d.starts_with("ndi:") {
            SourceKind::Ndi
        } else if d.starts_with("frame:") {
            SourceKind::Framed
        } else if d.starts_with("vptz:") {
            SourceKind::VirtualPtz
        } else if d.starts_with("phone:") {
            SourceKind::Phone
        } else if d.starts_with("guest:") || d.starts_with("guest-screen:") {
            SourceKind::Guest
        } else {
            match netsrc::parse_spec(device) {
                Some(NetSpec::SrtListen { .. }) => SourceKind::SrtListen,
                Some(NetSpec::SrtCall { .. }) => SourceKind::SrtCall,
                Some(NetSpec::RtmpListen { .. }) => SourceKind::Rtmp,
                None => SourceKind::Device,
            }
        }
    }

    fn label(self) -> &'static str {
        match self {
            SourceKind::Device => "Camera or capture card",
            SourceKind::Screen => "Screen, window or app",
            SourceKind::Test => "Test picture",
            SourceKind::Media => "Media player (video files, images)",
            SourceKind::SrtListen => "SRT (wait for a sender)",
            SourceKind::SrtCall => "SRT (pull from an address)",
            SourceKind::Rtmp => "RTMP (OBS, phones, encoders)",
            SourceKind::Ndi => "NDI (from another computer or device)",
            SourceKind::Framed => "Close-up that follows people (part of a camera)",
            SourceKind::VirtualPtz => "Close-up you aim (part of a camera)",
            SourceKind::Phone => "Phone camera (scan a QR code)",
            SourceKind::Guest => "Remote guest (set up in Remote guests)",
        }
    }

    /// The system ID that goes with `default_device` (a camera's).
    fn default_device_id(self, devices: &[DeviceInfo]) -> String {
        match self {
            SourceKind::Device => devices.first().map(|d| d.id.clone()).unwrap_or_default(),
            _ => String::new(),
        }
    }

    fn default_device(self, devices: &[DeviceInfo]) -> String {
        match self {
            SourceKind::Device => devices.first().map(|d| d.name.clone()).unwrap_or_else(|| "#1".into()),
            SourceKind::Screen => "screen".into(),
            SourceKind::Test => "test:smpte".into(),
            SourceKind::Media => "media".into(),
            SourceKind::SrtListen => "srt-in:9000".into(),
            SourceKind::SrtCall => "srt://192.168.1.10:9000".into(),
            SourceKind::Rtmp => format!("rtmp-in:1935/{}", random_key()),
            SourceKind::Ndi => "ndi:".into(),
            SourceKind::Framed => "frame:".into(),
            SourceKind::VirtualPtz => "vptz:".into(),
            SourceKind::Phone => format!("phone:{}", crate::engine::guests::new_id()),
            SourceKind::Guest => format!("guest:{}", crate::engine::guests::new_id()),
        }
    }
}

/// The port a network input listens on, if it's one that listens: (SRT
/// (UDP) or RTMP (TCP), port).
fn listen_port(device: &str) -> Option<(bool, u16)> {
    match netsrc::parse_spec(device)? {
        NetSpec::SrtListen { port, .. } => Some((true, port)),
        NetSpec::RtmpListen { port, .. } => Some((false, port)),
        NetSpec::SrtCall { .. } => None,
    }
}

/// `device` moved to the next port that no other listener in `taken` has
/// (two inputs on one port: the second can never start).
fn with_free_port(device: &str, taken: &[(bool, u16)]) -> String {
    let Some((srt, port)) = listen_port(device) else { return device.to_string() };
    if !taken.contains(&(srt, port)) {
        return device.to_string();
    }
    let Some(free) = (port.saturating_add(1)..=65535).find(|p| !taken.contains(&(srt, *p))) else { return device.to_string() };
    device.replacen(&format!(":{port}"), &format!(":{free}"), 1)
}

/// Under a network input whose password isn't here: what that means, and
/// what to do about it.
fn type_again(ui: &mut egui::Ui, device: &str) {
    if let Some(what) = netsrc::parse_spec(device).as_ref().and_then(netsrc::missing_secret) {
        ui.label("");
        let place = crate::secrets::place();
        ui.add(egui::Label::new(RichText::new(format!("⚠ Its {what} isn't here: it couldn't be read from the {place}, or these settings were imported. Nobody can connect until you type it in again.")).color(AMBER())).wrap());
        ui.end_row();
    }
}

/// A stream key for an RTMP input: random (from the system), long enough
/// that nobody else on the network can guess it.
fn random_key() -> String {
    format!("cam-{}", crate::engine::guests::new_id())
}

/// The Sources area's tabs that show sources: All sources lists every
/// source and can add every kind; the others show their part of the list,
/// with an Add for their kind.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SourcesView {
    /// Every source (Sources › All sources; the tab's id is still "cameras").
    Cameras,
    /// Close-ups cut from a camera, auto-framing and PTZ cameras.
    CloseUps,
    /// SRT, RTMP, NDI and phone cameras.
    Network,
    /// Media players.
    Media,
}

impl SourcesView {
    fn shows(self, s: &SourceConfig) -> bool {
        let k = SourceKind::of(&s.device);
        match self {
            SourcesView::Cameras => true,
            SourcesView::CloseUps => matches!(k, SourceKind::Framed | SourceKind::VirtualPtz) || s.ptz.control != crate::config::PtzControl::None,
            SourcesView::Network => k.is_network_feed() || matches!(k, SourceKind::Ndi | SourceKind::Phone),
            SourcesView::Media => k == SourceKind::Media,
        }
    }
}

/// A camera or capture card (what Check cameras looks at).
pub(super) fn is_camera(s: &SourceConfig) -> bool {
    SourceKind::of(&s.device) == SourceKind::Device
}

/// A test picture.
pub(super) fn is_test(s: &SourceConfig) -> bool {
    SourceKind::of(&s.device) == SourceKind::Test
}

/// A camera close-ups can be cut from (not a close-up itself, a media
/// player or a guest).
fn is_wide(s: &SourceConfig) -> bool {
    !matches!(SourceKind::of(&s.device), SourceKind::Framed | SourceKind::VirtualPtz | SourceKind::Media | SourceKind::Guest)
}

/// Where Close-ups & PTZ keeps the camera chosen under From.
const CLOSEUP_FROM: &str = "closeup_from";

/// A split's button: making close-ups, or (on a camera that has some,
/// which the new ones replace) saying so. The same words everywhere.
pub(super) fn split_text(replaces: bool, n: usize) -> String {
    if replaces { format!("Replace the close-ups with {n}") } else { format!("Into {n} close-ups") }
}

/// Why a close-up can't be added yet.
const NEEDS_A_CAMERA: &str = "Add the camera it's a close-up of first.";
/// The hover on every ＋ Phone camera.
const PHONE_ADD_TIP: &str = "A phone joins by scanning a QR code. Phones join through the guest link, so this switches Guests on if it's off.";
/// Said once when adding a phone camera switched Guests on.
const PHONE_TURNED_GUESTS_ON: &str = "Phone camera added. Phones join through the guest link, so Guests is now switched on (Sources › Guests).";

/// A copy of a source for Duplicate: its own name, and its own link or
/// port where two sources can't share one (a phone's QR code, a listener).
fn duplicate_source(s: &SourceConfig, list: &[SourceConfig], taken: &[(bool, u16)]) -> SourceConfig {
    // (Not the original's identity: it's a new source.)
    let mut copy = SourceConfig { uid: 0, name: unique(list.iter().map(|s| s.name.clone()).collect(), &s.name), ..s.clone() };
    if copy.phone_id().is_some() {
        copy.device = SourceKind::Phone.default_device(&[]);
    }
    copy.device = with_free_port(&copy.device, taken);
    copy
}

/// Whether the PTZ fold can do anything for this kind of source: a camera
/// (or a network feed from one) can be a PTZ camera, and a close-up you aim
/// keeps its presets there. A screen, a test picture, a media player, a
/// phone and a guest have nothing to steer.
/// What uses the source at `i` of `draft`, for "are you sure" before it's
/// removed: "scene Wide", "close-up Maya". (Scenes point at the sources as
/// they're applied, `applied`, until the next Apply; a source added since
/// is in none.)
pub(super) fn source_uses(draft: &crate::config::Config, applied: &crate::config::Config, i: usize) -> Vec<String> {
    let Some(s) = draft.sources.get(i) else { return Vec::new() };
    let mut out = Vec::new();
    if let Some(was) = applied.sources.iter().position(|o| o.uid == s.uid && s.uid != 0) {
        out.extend(draft.scenes.iter().filter(|sc| sc.layers.iter().any(|l| l.source == was)).map(|sc| format!("scene {}", sc.name)));
    }
    out.extend(draft.sources.iter().filter(|c| c.cut_from().is_some_and(|f| f.trim().eq_ignore_ascii_case(s.name.trim()))).map(|c| format!("close-up {}", c.name)));
    out
}

fn can_have_ptz(kind: SourceKind) -> bool {
    !matches!(kind, SourceKind::Screen | SourceKind::Test | SourceKind::Media | SourceKind::Phone | SourceKind::Guest)
}

/// Whether the source can go away during a show (unplugged, the network,
/// the app closed): everything but a test picture, which Cutaway draws.
fn can_drop(kind: SourceKind) -> bool {
    kind != SourceKind::Test
}

impl SettingsUi {
    pub(super) fn sources(&mut self, ui: &mut egui::Ui, info: &SettingsContext) {
        let view = self.view;
        if view == SourcesView::Cameras && std::mem::take(&mut self.camcheck_wanted) && self.camcheck.is_none() {
            self.start_camcheck(info);
        }
        if view == SourcesView::Cameras && self.camcheck.is_some() {
            self.camcheck(ui, info);
            return;
        }
        match view {
            SourcesView::Cameras => {
                ui.horizontal(|ui| {
                    if ui.button("Rescan devices").clicked() {
                        devices::refresh_catalog();
                    }
                    self.camcheck_button(ui, info);
                    hint(ui, &match self.video.len() {
                        0 if devices::catalog_busy() => "Looking for cameras…".to_string(),
                        0 => "No cameras or capture cards found on this computer".to_string(),
                        1 => "1 camera or capture card found on this computer".to_string(),
                        n => format!("{n} cameras or capture cards found on this computer"),
                    });
                });
            }
            SourcesView::CloseUps => {
                self.which_closeup_card(ui);
                self.closeup_guide(ui);
            }
            SourcesView::Network => hint(ui, "Pictures that arrive over the network: OBS or an encoder (SRT, RTMP), NDI from another computer, or a phone's camera."),
            SourcesView::Media => hint(ui, "Videos and pictures that play as a source: an intro, a loop behind the titles, a clip to cut to."),
        }
        ui.add_space(6.0);
        let n = self.draft.sources.len();
        if self.sel_source >= n {
            self.sel_source = n.saturating_sub(1);
        }
        let shown: Vec<usize> = (0..n).filter(|&i| view.shows(&self.draft.sources[i])).collect();
        // (Not on the way to another page, which is to show the one picked here.)
        if !shown.contains(&self.sel_source) && self.pending.is_none() {
            if let Some(&first) = shown.first() {
                self.sel_source = first;
            }
        }
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(220.0);
                for &i in &shown {
                    let s = &self.draft.sources[i];
                    let text = format!("{}  {}", i + 1, s.name);
                    let sub = short_device(&s.device);
                    let b = egui::Button::selectable(self.sel_source == i, RichText::new(format!("{text}\n{sub}")).size(TEXT_STATE)).min_size(vec2(220.0, 40.0));
                    if ui.add(b).clicked() {
                        self.sel_source = i;
                        self.sel_picked = true;
                    }
                }
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| match view {
                    SourcesView::Cameras => self.camera_list_buttons(ui),
                    SourcesView::CloseUps => self.filtered_list_buttons(ui, &shown),
                    SourcesView::Network => {
                        if ui.button("＋ Network feed").on_hover_text("SRT, waiting for a sender (change it to RTMP or NDI under Type)").clicked() {
                            self.add_source(SourceKind::SrtListen, "Feed");
                        }
                        if ui.button("＋ Phone camera").on_hover_text(PHONE_ADD_TIP).clicked() {
                            self.add_phone_camera();
                        }
                        self.filtered_list_buttons(ui, &shown);
                    }
                    SourcesView::Media => {
                        if ui.button("＋ Media player").clicked() {
                            self.add_source(SourceKind::Media, "Media");
                        }
                        self.filtered_list_buttons(ui, &shown);
                    }
                });
                self.source_remove_question(ui);
            });
            ui.add_space(14.0);
            ui.vertical(|ui| {
                if shown.is_empty() {
                    hint(
                        ui,
                        match view {
                            SourcesView::Cameras => "No sources yet. Add your cameras, capture cards, the screen, a media player or a network input.",
                            SourcesView::CloseUps => "No close-ups or PTZ cameras yet. Make close-ups from a camera above, or turn on PTZ control for a camera in All sources.",
                            SourcesView::Network => "No network feeds yet.",
                            SourcesView::Media => "No media players yet.",
                        },
                    );
                } else {
                    self.source_detail(ui, info);
                }
            });
        });
    }

    /// ＋ Add (a menu of every kind of source), Duplicate, Remove, ↑ ↓ and
    /// Split into close-ups… under the full list.
    fn camera_list_buttons(&mut self, ui: &mut egui::Ui) {
        let n = self.draft.sources.len();
        let mut add = None;
        let mut go_guests = false;
        // (Until the first look for devices is done, a new camera would get an empty default.)
        let loading = self.video.is_empty() && devices::catalog_busy();
        if loading {
            hint(ui, "Looking for devices…");
        }
        // A close-up is cut from a camera that's there already.
        let has_wide = self.draft.sources.iter().any(is_wide);
        ui.add_enabled_ui(!loading, |ui| ui.menu_button("＋ Add", |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            let group = |ui: &mut egui::Ui, first: bool, text: &str| {
                if !first {
                    ui.add_space(4.0);
                }
                ui.label(RichText::new(text).size(TEXT_BODY).color(TEXT_DIM()));
            };
            group(ui, true, "Cameras and screens");
            let free = self.video.iter().any(|d| !self.draft.sources.iter().any(|s| devices::chosen(&s.device, &s.device_id, &self.video).is_some_and(|u| u.id == d.id)));
            let camera = ui.add_enabled(free, egui::Button::new("Camera or capture card"));
            let camera = if free { camera } else { camera.on_disabled_hover_text("Every camera this computer has is already a source. Plug another one in, or change a source's Device.") };
            if camera.clicked() {
                add = Some(SourceKind::Device);
            }
            if ui.button("Screen, window or app").on_hover_text("Share your screen, one window or one app, like in a video call").clicked() {
                add = Some(SourceKind::Screen);
            }
            if ui.button("Phone camera").on_hover_text(PHONE_ADD_TIP).clicked() {
                add = Some(SourceKind::Phone);
            }
            group(ui, false, "Close-ups of part of a camera");
            for (kind, text, tip) in [
                (SourceKind::VirtualPtz, "Close-up you aim", "One close-up of part of a camera's picture, which you aim and zoom yourself. For one of each person at once, use Split into close-ups…"),
                (SourceKind::Framed, "Close-up that follows people", "One close-up of part of a camera's picture that finds the people and follows them by itself"),
            ] {
                let b = ui.add_enabled(has_wide, egui::Button::new(text));
                let b = if has_wide { b.on_hover_text(tip) } else { b.on_disabled_hover_text(NEEDS_A_CAMERA) };
                if b.clicked() {
                    add = Some(kind);
                }
            }
            group(ui, false, "From the network");
            if ui.button("Network feed (SRT or RTMP)").on_hover_text("From OBS, an encoder or a phone app. It starts as SRT, waiting for a sender; change it under Feed").clicked() {
                add = Some(SourceKind::SrtListen);
            }
            if ui.button("NDI").on_hover_text("From another computer or device on your network").clicked() {
                add = Some(SourceKind::Ndi);
            }
            if ui.button("Remote guest ›").on_hover_text("Someone joining by link from a browser. Guests are added in Sources › Guests, with their sound").clicked() {
                go_guests = true;
            }
            group(ui, false, "Other");
            if ui.button("Media player").on_hover_text("Play videos, pictures and music from a playlist").clicked() {
                add = Some(SourceKind::Media);
            }
            if ui.button("Test picture").on_hover_text("Colour bars or a pattern, to try things without a camera").clicked() {
                add = Some(SourceKind::Test);
            }
            if add.is_some() || go_guests {
                ui.close();
            }
        }));
        if go_guests {
            self.pending = Some(SettingsAction::Go("sources/guests/guests"));
        }
        match add {
            Some(SourceKind::Device) => {
                let used: Vec<&str> = self.draft.sources.iter().filter_map(|s| devices::chosen(&s.device, &s.device_id, &self.video)).map(|d| d.id.as_str()).collect();
                if let Some((device, id)) = self.video.iter().find(|d| !used.contains(&d.id.as_str())).map(|d| (d.name.clone(), d.id.clone())) {
                    self.add_source(SourceKind::Device, "Cam");
                    if let Some(s) = self.draft.sources.last_mut() {
                        (s.device, s.device_id) = (device, id);
                    }
                }
            }
            Some(SourceKind::Screen) => self.add_source(SourceKind::Screen, "Screen"),
            Some(SourceKind::Test) => self.add_source(SourceKind::Test, "Test picture"),
            Some(SourceKind::Media) => self.add_source(SourceKind::Media, "Media"),
            Some(SourceKind::Phone) => self.add_phone_camera(),
            Some(SourceKind::SrtListen) => self.add_source(SourceKind::SrtListen, "Feed"),
            Some(SourceKind::Ndi) => self.add_source(SourceKind::Ndi, "NDI"),
            Some(k @ (SourceKind::VirtualPtz | SourceKind::Framed)) => self.add_close_up(k),
            _ => {}
        }
        if let Some(edit) = list_buttons(ui, n, self.sel_source, None) {
            if edit == ListEdit::Remove {
                self.remove_source_asking();
            } else {
                self.source_list_edit(edit);
            }
        }
        let can_split = self.draft.sources.get(self.sel_source).is_some_and(|s| s.framed_from().is_none() && s.virtual_ptz_of().is_none());
        // (On a line of its own: after the arrows it would stretch the list, and
        // take that much from the settings beside it.)
        ui.end_row();
        ui.add_enabled_ui(can_split, |ui| {
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            let sel = self.draft.sources.get(self.sel_source).map(|s| s.name.clone()).unwrap_or_default();
            let cuts = self.draft.sources.iter().filter(|c| c.virtual_ptz_of().is_some_and(|f| f.trim().eq_ignore_ascii_case(sel.trim()))).count();
            ui.menu_button("Split into close-ups…", |ui| {
                ui.label(RichText::new("Close-ups of the people in it, each its own source").color(TEXT_DIM()).size(TEXT_BODY));
                if cuts > 0 {
                    ui.label(RichText::new(format!("It has {cuts} close-ups already: these replace them.")).color(TEXT_DIM()).size(TEXT_BODY));
                }
                for n in [2, 3] {
                    if ui.button(split_text(cuts > 0, n)).clicked() {
                        self.split_source(self.sel_source, n);
                        ui.close();
                    }
                }
            })
            .response
            .on_hover_text("Make a close-up of each person in this camera, to aim on its picture");
        });
    }

    /// Duplicate, Remove and the arrows, on the picked source.
    fn source_list_edit(&mut self, edit: ListEdit) {
        let taken: Vec<(bool, u16)> = self.draft.sources.iter().filter_map(|s| listen_port(&s.device)).collect();
        apply_list_edit(
            &mut self.draft.sources,
            &mut self.sel_source,
            edit,
            false,
            |_| None, // ＋ Add is each tab's own
            |s, list| duplicate_source(s, list, &taken),
        );
        self.sel_picked = true;
    }

    /// Duplicate and Remove under a tab that shows part of the list
    /// (moving is on All sources, where the number keys' order shows).
    fn filtered_list_buttons(&mut self, ui: &mut egui::Ui, shown: &[usize]) {
        let on = shown.contains(&self.sel_source);
        if ui.add_enabled(on, egui::Button::new("Duplicate")).clicked() {
            self.source_list_edit(ListEdit::Duplicate);
        }
        if ui.add_enabled(on, egui::Button::new("Remove")).on_hover_text("Undo puts it back").clicked() {
            self.remove_source_asking();
        }
    }

    /// Remove the picked source: at once when nothing uses it (Undo puts
    /// it back), asked first (under the list) when a scene or a close-up
    /// does.
    fn remove_source_asking(&mut self) {
        if source_uses(&self.draft, &self.original, self.sel_source).is_empty() {
            self.source_list_edit(ListEdit::Remove);
        } else {
            self.confirm_source_remove = Some(self.sel_source);
        }
    }

    /// The question remove_source_asking left, under the list.
    fn source_remove_question(&mut self, ui: &mut egui::Ui) {
        let Some(i) = self.confirm_source_remove else { return };
        let uses = source_uses(&self.draft, &self.original, i);
        let Some(name) = self.draft.sources.get(i).filter(|_| i == self.sel_source && !uses.is_empty()).map(|s| s.name.clone()) else {
            // Another source was picked, or nothing uses it any more.
            self.confirm_source_remove = None;
            return;
        };
        ui.add_space(6.0);
        let in_scenes = uses.iter().any(|u| u.starts_with("scene "));
        let cut = uses.iter().any(|u| u.starts_with("close-up "));
        let note = format!(
            "Used by: {}.{}{}",
            uses.join(", "),
            if in_scenes { " Its place in those scenes goes empty." } else { "" },
            if cut { " A close-up of it needs another camera to be a close-up of." } else { "" }
        );
        match remove_question(ui, &name, &note) {
            Some(true) => {
                self.source_list_edit(ListEdit::Remove);
                self.confirm_source_remove = None;
            }
            Some(false) => self.confirm_source_remove = None,
            None => {}
        }
    }

    /// A new phone camera, picked: the same from Sources › All sources,
    /// Network & phone feeds and Guests. A phone joins through the guest
    /// link, so this switches Guests on, and says so when it does.
    pub(super) fn add_phone_camera(&mut self) {
        let was_on = self.draft.guests.enabled;
        self.add_source(SourceKind::Phone, "Phone");
        if !was_on {
            self.message = Some((PHONE_TURNED_GUESTS_ON.to_string(), false));
        }
    }

    /// One close-up (not a Split into close-ups… set) cut from the picked source if it
    /// can be, else from the first camera.
    fn add_close_up(&mut self, kind: SourceKind) {
        let picked = self.draft.sources.get(self.sel_source).filter(|s| is_wide(s));
        let Some(wide) = picked.or_else(|| self.draft.sources.iter().find(|s| is_wide(s))).map(|s| (s.name.clone(), s.fps)) else { return };
        self.add_source(kind, "Close-up");
        if let Some(s) = self.draft.sources.last_mut() {
            s.device = format!("{}:{}", if kind == SourceKind::Framed { "frame" } else { "vptz" }, wide.0);
            s.fps = wide.1;
        }
    }

    /// The listeners other sources than the selected one have: (SRT, port).
    fn other_listeners(&self) -> Vec<(bool, u16)> {
        self.draft.sources.iter().enumerate().filter(|(i, _)| *i != self.sel_source).filter_map(|(_, s)| listen_port(&s.device)).collect()
    }

    /// A new source of this kind at the end of the list, picked.
    fn add_source(&mut self, kind: SourceKind, base: &str) {
        let name = unique(self.draft.sources.iter().map(|s| s.name.clone()).collect(), base);
        let mut s = SourceConfig { name, device: kind.default_device(&self.video), device_id: kind.default_device_id(&self.video), record: kind != SourceKind::Media, ..Default::default() };
        // The show's frame rate (or the nearest the camera has), not a fixed 30.
        let modes = devices::chosen(&s.device, &s.device_id, &self.video).map(|d| d.modes.clone()).unwrap_or_default();
        s.fps = devices::starting_fps(self.draft.program.fps, &modes, (s.width, s.height));
        if kind == SourceKind::Phone {
            let p = super::guests::phone_source(&s.name);
            (s.device, s.width, s.height, s.fps, s.network_latency_ms) = (p.device, p.width, p.height, p.fps, p.network_latency_ms);
            self.draft.guests.enabled = true;
        }
        let taken: Vec<(bool, u16)> = self.draft.sources.iter().filter_map(|s| listen_port(&s.device)).collect();
        s.device = with_free_port(&s.device, &taken);
        self.draft.sources.push(s);
        self.sel_source = self.draft.sources.len() - 1;
        self.sel_picked = true;
    }

    /// The cameras a close-up can be made from: (place in the list, name,
    /// how many close-ups it has of either kind, how many of them are the
    /// ones you aim, which a new split replaces).
    fn closeup_wides(&self) -> Vec<(usize, String, usize, usize)> {
        let of = |from: Option<&str>, name: &str| from.is_some_and(|f| f.trim().eq_ignore_ascii_case(name.trim()));
        self.draft
            .sources
            .iter()
            .enumerate()
            .filter(|(_, s)| is_wide(s))
            .map(|(i, s)| {
                let aimed = self.draft.sources.iter().filter(|c| of(c.virtual_ptz_of(), &s.name)).count();
                let following = self.draft.sources.iter().filter(|c| of(c.framed_from(), &s.name)).count();
                (i, s.name.clone(), aimed + following, aimed)
            })
            .collect()
    }

    /// The camera Close-ups & PTZ splits: the one chosen under From, else
    /// the one picked in the list if it can be, else the widest picture.
    fn closeup_from(&self, ui: &egui::Ui, wides: &[(usize, String, usize, usize)]) -> usize {
        ui.data(|d| d.get_temp(egui::Id::unique(CLOSEUP_FROM))).filter(|i| wides.iter().any(|w| w.0 == *i)).unwrap_or_else(|| {
            wides.iter().find(|w| w.0 == self.sel_source).map(|w| w.0).unwrap_or_else(|| wides.iter().max_by_key(|w| self.draft.sources[w.0].width).map(|w| w.0).unwrap_or(0))
        })
    }

    /// Close-ups & PTZ, "Which one do I want?": the four ways to a tighter
    /// picture, one line each, with the button that starts it (the same
    /// as Split into close-ups…, ＋ Add and the PTZ part do). Closed with
    /// ✕, which is remembered; "Which one?" on the box below opens it again.
    fn which_closeup_card(&mut self, ui: &mut egui::Ui) {
        if self.original.ui.hide_closeup_help {
            return;
        }
        let wides = self.closeup_wides();
        let from = self.closeup_from(ui, &wides);
        let (from_name, aimed) = wides.iter().find(|w| w.0 == from).map(|w| (w.1.clone(), w.3)).unwrap_or_default();
        let has_wide = !wides.is_empty();
        // A camera whose PTZ part can be turned on: the one picked, else the first.
        let steerable = |s: &SourceConfig| is_wide(s) && can_have_ptz(SourceKind::of(&s.device));
        let ptz_cam = self.draft.sources.get(self.sel_source).filter(|s| steerable(s)).map(|_| self.sel_source).or_else(|| self.draft.sources.iter().position(steerable));
        let mut split = None;
        let mut add = None;
        let mut set_up_ptz = false;
        let mut hide = false;
        egui::Frame::new().fill(RAISED()).corner_radius(6.0).inner_margin(egui::Margin::symmetric(12, 10)).show(ui, |ui| {
            ui.set_width(ui.available_width().min(760.0));
            ui.horizontal(|ui| {
                ui.label(RichText::new("Which one do I want?").strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(egui::Button::new(RichText::new("✕").color(TEXT_DIM())).frame(false)).on_hover_text("Hide this. \"Which one?\" below brings it back").clicked() {
                        hide = true;
                    }
                });
            });
            ui.add_space(2.0);
            on_card(ui);
            egui::Grid::new("which_closeup").num_columns(2).spacing(vec2(12.0, 6.0)).show(ui, |ui| {
                ui.add_enabled_ui(has_wide, |ui| {
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                    ui.menu_button("Split into close-ups…", |ui| {
                        ui.label(RichText::new(format!("From {from_name} (change it under From, below)")).color(TEXT_DIM()).size(TEXT_BODY));
                        if aimed > 0 {
                            ui.label(RichText::new(format!("It has {aimed} close-ups already: these replace them.")).color(TEXT_DIM()).size(TEXT_BODY));
                        }
                        for n in [2, 3] {
                            if ui.button(split_text(aimed > 0, n)).clicked() {
                                split = Some(n);
                                ui.close();
                            }
                        }
                    })
                    .response
                    .on_disabled_hover_text(NEEDS_A_CAMERA);
                });
                hint(ui, "Two or three people share one camera, and each should have a picture of their own.");
                ui.end_row();
                for (kind, text, when) in [
                    (SourceKind::VirtualPtz, "Close-up you aim", "One extra shot of part of a camera, which you point and zoom yourself and save as presets."),
                    (SourceKind::Framed, "Close-up that follows people", "One extra shot that finds the people in a camera and keeps them in the picture by itself."),
                ] {
                    if ui.add_enabled(has_wide, egui::Button::new(format!("＋ {text}"))).on_disabled_hover_text(NEEDS_A_CAMERA).clicked() {
                        add = Some(kind);
                    }
                    hint(ui, when);
                    ui.end_row();
                }
                if ui.button("A real PTZ camera ›").on_hover_text("Add the camera in Sources › All sources, then turn on its PTZ camera control there. This opens it for the camera picked").clicked() {
                    set_up_ptz = true;
                }
                hint(ui, "A motorised camera on your network: Cutaway pans, tilts and zooms the camera itself.");
                ui.end_row();
            });
        });
        ui.add_space(8.0);
        if let Some(n) = split {
            self.split_source(from, n);
        }
        if let Some(kind) = add {
            self.add_close_up(kind);
        }
        if set_up_ptz {
            // (With no camera yet, All sources is where one is added.)
            if let Some(i) = ptz_cam {
                self.sel_source = i;
                self.sel_picked = true;
                super::help::open_part(("ptz", i));
            }
            self.pending = Some(SettingsAction::Go("sources/cameras/list"));
        }
        if hide {
            self.pending = Some(SettingsAction::CloseupHelp(false));
        }
    }

    /// Close-ups & PTZ: a close-up of each person from one camera, in
    /// three steps (forensics guide #5), using Split into close-ups….
    fn closeup_guide(&mut self, ui: &mut egui::Ui) {
        let wides = self.closeup_wides();
        let help_hidden = self.original.ui.hide_closeup_help;
        let mut show_help = false;
        egui::Frame::new().fill(RAISED()).corner_radius(6.0).inner_margin(egui::Margin::symmetric(12, 10)).show(ui, |ui| {
            on_card(ui);
            ui.set_width(ui.available_width().min(760.0));
            ui.horizontal(|ui| {
                ui.label(RichText::new("Two or three people in one camera? Give each a close-up of their own").strong());
                if help_hidden && ui.add(egui::Button::new(RichText::new("Which one?").size(TEXT_SMALL).color(ACCENT())).frame(false)).on_hover_text("The kinds of close-up and PTZ camera, and when to use each").clicked() {
                    show_help = true;
                }
            });
            ui.label(RichText::new("1. Pick the camera and how many people.  2. Drag each box on its picture onto a person.  3. Apply: the close-ups start, with a scene of them side by side.").color(TEXT_DIM()).size(TEXT_BODY));
            ui.add_space(4.0);
            if wides.is_empty() {
                hint(ui, "Add a camera in All sources first.");
                return;
            }
            let mut from = self.closeup_from(ui, &wides);
            ui.horizontal_wrapped(|ui| {
                ui.label("From");
                let shown = wides.iter().find(|w| w.0 == from).map(|w| w.1.clone()).unwrap_or_default();
                dropdown(ui, "closeup_from_combo", &shown, 180.0, 300.0, |ui| {
                    for (i, name, cuts, _) in &wides {
                        let text = if *cuts > 0 { format!("{name} ({cuts} close-ups)") } else { name.clone() };
                        ui.selectable_value(&mut from, *i, text);
                    }
                });
                // (A split replaces the close-ups you aim, not one that follows people.)
                let has = wides.iter().find(|w| w.0 == from).map(|w| w.3).unwrap_or(0) > 0;
                for n in [2, 3] {
                    let (text, tip) = if has {
                        (split_text(true, n), format!("{n} close-ups in place of the ones it has, one box per person to drag into place"))
                    } else {
                        (format!("＋ {n} close-ups"), format!("{n} close-ups you aim, one box per person to drag into place"))
                    };
                    let b = egui::Button::new(RichText::new(text).color(Color32::WHITE)).fill(ACCENT_FILL());
                    if ui.add(b).on_hover_text(tip).clicked() {
                        self.split_source(from, n);
                    }
                }
            });
            ui.data_mut(|d| d.insert_temp(egui::Id::unique(CLOSEUP_FROM), from));
        });
        if show_help {
            self.pending = Some(SettingsAction::CloseupHelp(true));
        }
    }

    fn source_detail(&mut self, ui: &mut egui::Ui, info: &SettingsContext) {
        self.source_picture(ui, info);
        if let Some((size, detail)) = self.draft.sources.get(self.sel_source).and_then(|s| s.oversized(&self.draft.sources)) {
            let name = self.draft.sources[self.sel_source].name.clone();
            ui.add(egui::Label::new(RichText::new(format!("⚠ {}.", crate::config::oversized_note(&name, size, detail))).color(AMBER())).wrap());
        }
        let applied: Vec<String> = self.original.sources.iter().map(|s| s.device.trim().to_string()).collect();
        let mut guests_on = false;
        let guests_enabled = self.draft.guests.enabled;
        let ndi = self.ndi_found.lock_ok().clone();
        // Sources a close-up can be cut from: (name, fps).
        let wides: Vec<(String, u32)> = self
            .draft
            .sources
            .iter()
            .enumerate()
            .filter(|(i, s)| *i != self.sel_source && s.framed_from().is_none() && s.virtual_ptz_of().is_none())
            .map(|(_, s)| (s.name.clone(), s.fps))
            .collect();
        // Which of them record their own file (a close-up can be saved as a crop of those).
        let recorded_wides: Vec<String> = self.draft.sources.iter().filter(|s| s.record && s.cut_from().is_none()).map(|s| s.name.clone()).collect();
        let scene_names: Vec<String> = self.draft.effective_scenes().iter().map(|s| s.name.clone()).collect();
        // The cameras the other sources have saved (never this one's by name).
        let claimed: Vec<String> = self.draft.sources.iter().enumerate().filter(|(i, s)| *i != self.sel_source && !s.device_id.trim().is_empty()).map(|(_, s)| s.device_id.trim().to_string()).collect();
        // Other cameras' remembered settings, to copy from.
        let others: Vec<(String, crate::config::CameraNotes)> = self
            .draft
            .sources
            .iter()
            .enumerate()
            .filter(|(i, s)| *i != self.sel_source && is_camera(s) && !s.camera.filled().is_empty())
            .map(|(_, s)| (s.name.clone(), s.camera.clone()))
            .collect();
        let listeners = self.other_listeners();
        // A name typed for another source (picked away from) is done.
        if self.source_rename.as_ref().is_some_and(|(i, _)| *i != self.sel_source) {
            self.commit_source_rename();
            self.source_rename_note = None;
        }
        let mut name_focused = false;
        let rename_note = self.source_rename_note.clone();
        let Some(src) = self.draft.sources.get_mut(self.sel_source) else {
            hint(ui, "No sources yet. Add your cameras, capture cards, the screen, a media player or a network input.");
            return;
        };
        let devices = &self.video;
        let mut scan_ndi = false;
        let kind = SourceKind::of(&src.device);
        let old_name = src.name.clone();
        // Running already: it's renamed (and who's in it named) in People & names.
        let running = src.uid != 0 && self.original.sources.iter().any(|o| o.uid == src.uid);
        let mut go_people = false;
        let mut media_cmd = None;
        egui::Grid::new("source_detail").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
            label(ui, "Name");
            if running {
                {
                    let who = match (src.person.trim(), src.role.trim()) {
                        ("", _) if src.guest_id().is_some() => "the name the guest types".to_string(),
                        ("", _) => "nobody named".to_string(),
                        (p, "") => p.to_string(),
                        (p, r) => format!("{p}, {r}"),
                    };
                    // (Nobody's in a media player: only its name is there.)
                    let player = kind == SourceKind::Media;
                    let link = if player { "Rename ›" } else { "Rename or name people ›" };
                    // On one line when they fit, else one under another.
                    let wide = |ui: &egui::Ui, t: &str, font: egui::FontId| ui.painter().layout_no_wrap(t.to_string(), font, Color32::WHITE).size().x;
                    let body = egui::TextStyle::Body.resolve(ui.style());
                    let one_line = wide(ui, &format!("{}· {who}", src.name), body) + wide(ui, link, egui::FontId::proportional(TEXT_SMALL)) + ui.spacing().item_spacing.x * 2.0 + ui.spacing().button_padding.x * 2.0 < ui.available_width();
                    let rows = |ui: &mut egui::Ui| {
                        ui.add(egui::Label::new(RichText::new(&src.name).color(TEXT_STRONG())).truncate());
                        if !player {
                            ui.add(egui::Label::new(RichText::new(if one_line { format!("· {who}") } else { who }).color(TEXT_DIM())).truncate());
                        }
                        if ui.add(egui::Button::new(RichText::new(link).size(TEXT_SMALL).color(ACCENT())).frame(false)).on_hover_text("Names are changed in one place: Sources › People & names").clicked() {
                            go_people = true;
                        }
                    };
                    if one_line {
                        ui.horizontal(|ui| rows(ui));
                    } else {
                        ui.vertical(|ui| rows(ui));
                    }
                }
            } else {
                name_focused = ui.add_sized(box_size(ui, 240.0), egui::TextEdit::singleline(&mut src.name)).has_focus();
            }
            ui.end_row();
            if let Some(note) = &rename_note {
                ui.label("");
                ui.add(egui::Label::new(RichText::new(format!("⚠ {note}")).color(AMBER())).wrap());
                ui.end_row();
            }

            label(ui, "Type");
            let mut chosen = None;
            let shown = if kind.is_network_feed() { "Network feed (SRT or RTMP)" } else { kind.label() };
            egui::ComboBox::from_id_salt("source_kind").selected_text(shown).width(300.0).height(520.0).show_ui(ui, |ui| {
                for (g, (group, kinds)) in SourceKind::MENU.iter().enumerate() {
                    if g > 0 {
                        ui.add_space(4.0);
                    }
                    ui.label(RichText::new(*group).size(TEXT_BODY).color(TEXT_DIM()));
                    for &k in kinds.iter() {
                        let (on, text) = if k.is_network_feed() { (kind.is_network_feed(), "Network feed (SRT or RTMP)") } else { (k == kind, k.label()) };
                        let resp = ui.selectable_label(on, text);
                        // (The old names, virtual PTZ camera and auto-framed
                        // close-up, are still found by ⌘K: ui/search.rs.)
                        let resp = match k {
                            SourceKind::VirtualPtz => resp.on_hover_text("A shot of part of a wide camera that you aim yourself, with presets to go back to"),
                            SourceKind::Framed => resp.on_hover_text("A shot of part of a wide camera that finds the people and follows them by itself"),
                            _ => resp,
                        };
                        if resp.clicked() && !on {
                            chosen = Some(k);
                        }
                    }
                }
            });
            ui.end_row();
            if kind.is_network_feed() {
                label(ui, "Feed");
                egui::ComboBox::from_id_salt("feed_kind").selected_text(kind.label()).width(300.0).show_ui(ui, |ui| {
                    for k in SourceKind::NETWORK {
                        if ui.selectable_label(k == kind, k.label()).clicked() && k != kind {
                            chosen = Some(k);
                        }
                    }
                });
                ui.end_row();
            }
            if matches!(kind, SourceKind::VirtualPtz | SourceKind::Framed) {
                ui.label("");
                hint(ui, "Two people on one camera? Use a close-up you aim, or one that follows them.");
                ui.end_row();
            }
            if let Some(k) = chosen {
                src.device = with_free_port(&k.default_device(devices), &listeners);
                src.device_id = k.default_device_id(devices);
                if k == SourceKind::Framed {
                    src.device = format!("frame:{}", wides.first().map(|w| w.0.as_str()).unwrap_or(""));
                    src.framing = FramingConfig::default();
                }
                if k == SourceKind::VirtualPtz {
                    src.device = format!("vptz:{}", wides.first().map(|w| w.0.as_str()).unwrap_or(""));
                    src.ptz = crate::config::PtzConfig::default();
                }
                if k == SourceKind::Media || matches!(k, SourceKind::SrtListen | SourceKind::SrtCall | SourceKind::Rtmp | SourceKind::Ndi | SourceKind::Phone) {
                    src.record = k != SourceKind::Media;
                }
                if k == SourceKind::Phone {
                    let p = super::guests::phone_source(&src.name);
                    (src.device, src.width, src.height, src.fps, src.network_latency_ms) = (p.device, p.width, p.height, p.fps, p.network_latency_ms);
                    guests_on = true;
                }
            }

            match kind {
                SourceKind::Device => {
                    label(ui, "Device");
                    video_device_combo(ui, &mut src.device, &mut src.device_id, devices);
                    ui.end_row();
                    let dev = devices::chosen(&src.device, &src.device_id, devices);
                    let modes = dev.map(|d| d.modes.clone()).unwrap_or_default();
                    if !modes.is_empty() {
                        label(ui, "Device modes");
                        mode_combo(ui, &modes, src);
                        ui.end_row();
                    }
                }
                SourceKind::Test => {
                    label(ui, "Pattern");
                    let current = pattern_shown(&src.device, self.sel_source).to_string();
                    egui::ComboBox::from_id_salt("pattern").selected_text(crate::media::testsrc::pattern_label(&current)).show_ui(ui, |ui| {
                        for p in TEST_PATTERN_NAMES {
                            if ui.selectable_label(current == *p, crate::media::testsrc::pattern_label(p)).clicked() {
                                src.device = format!("test:{p}");
                            }
                        }
                    });
                    ui.end_row();
                }
                SourceKind::SrtListen => {
                    label(ui, "Listen on port");
                    let (mut port, mut pass) = match netsrc::parse_spec(&src.device) {
                        Some(NetSpec::SrtListen { port, passphrase }) => (port, passphrase.unwrap_or_default()),
                        _ => (9000, String::new()),
                    };
                    // (One that couldn't be read is typed in again from nothing.)
                    let lost = Some(pass.clone()).filter(|p| crate::secrets::missing(p));
                    if lost.is_some() {
                        pass.clear();
                    }
                    let a = ui.add(egui::DragValue::new(&mut port).range(1024..=65535)).changed();
                    ui.end_row();
                    label(ui, "Passphrase");
                    let b = ui
                        .horizontal(|ui| {
                            let c = ui.add(egui::TextEdit::singleline(&mut pass).desired_width(200.0).hint_text(if lost.is_some() { "type it in again" } else { "none (anyone can send)" })).changed();
                            let d = ui.button("New").on_hover_text("A random passphrase").clicked();
                            if d {
                                pass = format!("{}{}", crate::engine::guests::new_id(), crate::engine::guests::new_id());
                            }
                            c || d
                        })
                        .inner;
                    if a || b {
                        let pass = pass.trim();
                        src.device = match lost.filter(|_| !b) {
                            Some(p) => format!("srt-in:{port}?passphrase={p}"),
                            None if pass.is_empty() => format!("srt-in:{port}"),
                            None => format!("srt-in:{port}?passphrase={}", crate::net::google::encode(pass)),
                        };
                    }
                    ui.end_row();
                    type_again(ui, &src.device);
                    if let Some(NetSpec::SrtListen { passphrase: Some(p), .. }) = netsrc::parse_spec(&src.device).filter(|s| netsrc::missing_secret(s).is_none()) {
                        if let Err(e) = crate::net::srt::check_passphrase(&p) {
                            ui.label("");
                            ui.add(egui::Label::new(RichText::new(format!("⚠ {e}")).color(AMBER())).wrap());
                            ui.end_row();
                        }
                    }
                }
                SourceKind::SrtCall => {
                    label(ui, "Address");
                    ui.add(egui::TextEdit::singleline(&mut src.device).desired_width(320.0).hint_text("srt://host:port?streamid=..."));
                    ui.end_row();
                    type_again(ui, &src.device);
                }
                SourceKind::Rtmp => {
                    let (mut port, mut key) = match netsrc::parse_spec(&src.device) {
                        Some(NetSpec::RtmpListen { port, key }) => (port, key),
                        _ => (1935, String::new()),
                    };
                    let lost = Some(key.clone()).filter(|k| crate::secrets::missing(k));
                    if lost.is_some() {
                        key.clear();
                    }
                    label(ui, "Listen on port");
                    let a = ui.add(egui::DragValue::new(&mut port).range(1024..=65535)).changed();
                    ui.end_row();
                    label(ui, "Stream key");
                    let b = ui
                        .horizontal(|ui| {
                            let c = ui.add(egui::TextEdit::singleline(&mut key).desired_width(160.0).hint_text(if lost.is_some() { "type it in again" } else { "any" })).changed();
                            let d = ui.button("New key").clicked();
                            if d {
                                key = random_key();
                            }
                            c || d
                        })
                        .inner;
                    if a || b {
                        src.device = format!("rtmp-in:{port}/{}", lost.filter(|_| !b).as_deref().unwrap_or(key.trim()));
                    }
                    ui.end_row();
                    type_again(ui, &src.device);
                }
                SourceKind::Ndi => {
                    label(ui, "NDI source");
                    ui.horizontal(|ui| {
                        let mut name = src.device.trim().strip_prefix("ndi:").unwrap_or("").to_string();
                        let r = egui::ComboBox::from_id_salt("ndi_source").selected_text(if name.is_empty() { "choose…".to_string() } else { name.clone() }).width(260.0).show_ui(ui, |ui| {
                            match &ndi {
                                Some(Ok(list)) if !list.is_empty() => {
                                    for n in list {
                                        ui.selectable_value(&mut name, n.clone(), n);
                                    }
                                }
                                Some(Ok(_)) => {
                                    ui.label(RichText::new("No NDI sources found on the network").color(TEXT_DIM()));
                                }
                                Some(Err(e)) => {
                                    ui.label(RichText::new(e).color(AMBER()));
                                }
                                None => {
                                    ui.label(RichText::new("Press Find to look for sources").color(TEXT_DIM()));
                                }
                            }
                        });
                        let _ = r;
                        if ui.button("Find").clicked() {
                            scan_ndi = true;
                        }
                        src.device = format!("ndi:{name}");
                    });
                    ui.end_row();
                }
                SourceKind::Framed => {
                    let from = src.framed_from().unwrap_or("").to_string();
                    label(ui, "Close-up of");
                    dropdown(ui, "frame_from", if from.is_empty() { "choose…" } else { &from }, 240.0, 420.0, |ui| {
                        if wides.is_empty() {
                            ui.label(RichText::new("Add the wide camera first").color(TEXT_DIM()));
                        }
                        for (name, _) in &wides {
                            if ui.selectable_label(name.eq_ignore_ascii_case(&from), name).clicked() {
                                src.device = format!("frame:{name}");
                            }
                        }
                    });
                    ui.end_row();
                    if let Some((_, fps)) = wides.iter().find(|w| w.0.eq_ignore_ascii_case(&from)) {
                        src.fps = *fps;
                    }
                    framing_editor(ui, &mut src.framing);
                }
                SourceKind::VirtualPtz => {
                    let from = src.virtual_ptz_of().unwrap_or("").to_string();
                    label(ui, "Close-up of");
                    dropdown(ui, "vptz_from", if from.is_empty() { "choose…" } else { &from }, 240.0, 420.0, |ui| {
                        if wides.is_empty() {
                            ui.label(RichText::new("Add the wide camera first").color(TEXT_DIM()));
                        }
                        for (name, _) in &wides {
                            if ui.selectable_label(name.eq_ignore_ascii_case(&from), name).clicked() {
                                src.device = format!("vptz:{name}");
                            }
                        }
                    });
                    ui.end_row();
                    if let Some((_, fps)) = wides.iter().find(|w| w.0.eq_ignore_ascii_case(&from)) {
                        src.fps = *fps;
                    }
                    label(ui, "Zoom limit");
                    ui.add(egui::Slider::new(&mut src.ptz.max_zoom, 1.0..=4.0).step_by(0.1).suffix("×"));
                    ui.end_row();
                    label(ui, "Moves to presets take");
                    ui.add(egui::Slider::new(&mut src.ptz.glide_seconds, 0.2..=6.0).step_by(0.1).suffix(" s"));
                    ui.end_row();
                }
                SourceKind::Screen | SourceKind::Media | SourceKind::Phone | SourceKind::Guest => {}
            }

            // After the Name, Type and Device rows, which come first on the
            // page: what happens if it drops while it's on air (forensics settings #5).
            // (Not on a test picture, which can't drop; one set before stays to be undone.)
            if can_drop(kind) || !src.on_drop_scene.is_empty() {
                label(ui, "If it drops while on air");
                let shown = if src.on_drop_scene.is_empty() {
                    "Don't switch".to_string()
                } else if scene_names.contains(&src.on_drop_scene) {
                    format!("Cut to {}", src.on_drop_scene)
                } else {
                    format!("Cut to {} (no such scene now)", src.on_drop_scene)
                };
                dropdown(ui, "src_on_drop", &shown, 240.0, 420.0, |ui| {
                    ui.selectable_value(&mut src.on_drop_scene, String::new(), "Don't switch");
                    for n in &scene_names {
                        ui.selectable_value(&mut src.on_drop_scene, n.clone(), format!("Cut to {n}"));
                    }
                });
                ui.end_row();
            }

            let network = matches!(kind, SourceKind::SrtListen | SourceKind::SrtCall | SourceKind::Rtmp | SourceKind::Ndi | SourceKind::Phone | SourceKind::Guest);
            label(ui, match kind {
                SourceKind::Device | SourceKind::Screen => "Capture size",
                SourceKind::Framed | SourceKind::VirtualPtz => "Output size",
                _ => "Picture size",
            });
            size_combo(ui, "src_size", &mut src.width, &mut src.height, (7680, 4320));
            ui.end_row();
            if !matches!(kind, SourceKind::Framed | SourceKind::VirtualPtz) {
                label(ui, "Frame rate");
                let modes = devices.iter().find(|d| d.name == src.device).map(|d| d.modes.clone()).unwrap_or_default();
                let allowed = modes.iter().find(|m| m.width == src.width && m.height == src.height).map(|m| m.fps.clone());
                fps_picker(ui, "src_fps", &mut src.fps, allowed.as_deref());
                ui.end_row();
            }
            if network {
                label(ui, "Buffer");
                ui.add(egui::DragValue::new(&mut src.network_latency_ms).range(40..=3000).speed(10).suffix(" ms"));
                ui.end_row();
            }
            if kind == SourceKind::VirtualPtz {
                // Its own file, or a crop of the wide camera's in the editor timelines.
                label(ui, "Record");
                let wide = src.virtual_ptz_of().unwrap_or("").to_string();
                let wide_recorded = recorded_wides.iter().any(|w| w.trim().eq_ignore_ascii_case(wide.trim()));
                ui.horizontal(|ui| {
                    tick(ui, &mut src.record);
                    if src.record && !wide.is_empty() {
                        let own = "as its own video file".to_string();
                        let crop = format!("as a crop of {wide}");
                        egui::ComboBox::from_id_salt("vptz_save_as").selected_text(if src.save_as_crop { &crop } else { &own }).width(220.0).show_ui(ui, |ui| {
                            ui.selectable_value(&mut src.save_as_crop, false, own.as_str()).on_hover_text("A file of its own: what it showed, ready to use");
                            ui.selectable_value(&mut src.save_as_crop, true, crop.as_str())
                                .on_hover_text(format!("Lighter: no file of its own. The editor timelines use {wide}'s file, zoomed in to the same shot, so you can reframe it there"));
                        });
                        if src.save_as_crop && !wide_recorded {
                            ui.label(RichText::new("⚠").color(AMBER())).on_hover_text(format!("{wide} isn't recorded, so this gets its own file"));
                        }
                    }
                });
                ui.end_row();
            } else {
                label(ui, "Record to its own file");
                tick(ui, &mut src.record);
                ui.end_row();
            }
            if !matches!(kind, SourceKind::Framed | SourceKind::VirtualPtz) {
                label(ui, "Delay");
                ui.add(egui::DragValue::new(&mut src.delay_ms).range(0..=2000).suffix(" ms"));
                ui.end_row();
            }
        });
        ui.add_space(8.0);
        match kind {
            SourceKind::Device => {
                // (The camera it would really open: by its saved ID first.)
                if let Some(d) = crate::devices::find_camera(&src.device, &src.device_id, &claimed, &self.video).ok().filter(|_| !src.device.trim().is_empty()) {
                    hint(ui, &format!("Reports: {}", if d.summary.is_empty() { "no format details" } else { &d.summary }));
                } else if !self.video.is_empty() {
                    ui.label(RichText::new("⚠ This device isn't connected right now. It will connect by itself when plugged in.").color(AMBER()));
                }
            }
            SourceKind::Screen => {
                if let Some(d) = self.capture.show(ui, &src.device) {
                    src.device = d;
                }
                if !cfg!(windows) {
                    hint(ui, "Allow Screen Recording for Cutaway in System Settings → Privacy & Security if macOS asks.");
                }
            }
            SourceKind::Test => {}
            SourceKind::Media => {
                if running {
                    // Next, restart and the rest, as the tile and the `media` command do.
                    use crate::control::MediaCmd as M;
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Now").color(TEXT_DIM()));
                        for (text, tip, cmd) in [("⏮", "Previous", M::Previous), ("⏯", "Play or pause", M::Toggle), ("⏭", "Next", M::Next), ("⇤", "From the beginning", M::Restart)] {
                            if ui.add(egui::Button::new(text).min_size(vec2(36.0, 28.0))).on_hover_text(tip).clicked() {
                                media_cmd = Some(cmd);
                            }
                        }
                    });
                    ui.add_space(4.0);
                }
                media_editor(ui, &mut src.media, src.uid);
                hint(ui, &format!("To hear its sound, add an audio input set to \"Sound from {}\".", src.name));
            }
            SourceKind::SrtListen | SourceKind::Rtmp => {
                if let Some((srt, port)) = listen_port(&src.device).filter(|l| listeners.contains(l)) {
                    let what = if srt { "SRT" } else { "RTMP" };
                    ui.label(RichText::new(format!("⚠ Another source already listens for {what} on port {port}, so this one can't start. Pick another port.")).color(AMBER()));
                }
                if let Some(spec) = netsrc::parse_spec(&src.device) {
                    ui.label(RichText::new("Send to:").strong());
                    ui.label(RichText::new(netsrc::sender_address(&spec)).monospace().color(ACCENT()));
                }
                hint(ui, &format!("For OBS, a phone app (e.g. Larix), a hardware encoder or another computer: H.264 or HEVC with AAC sound. To hear it, add an audio input set to \"Sound from {}\".", src.name));
            }
            SourceKind::Framed => {
                if let Some(p) = crate::platform::vision::problem() {
                    ui.label(RichText::new(format!("⚠ Following people isn't available here: {p}. The whole picture is shown instead.")).color(AMBER()));
                }
                let from = src.framed_from().unwrap_or("the wide camera");
                hint(ui, &format!(
                    "Finds the people in {from} and cuts out a shot that follows them, gliding like a camera operator: another camera without one. {how}; nothing leaves the computer.",
                    how = if cfg!(target_os = "macos") { "People are found by Apple's Vision framework" } else { "People are found by a small open model on the graphics card" }
                ));
            }
            SourceKind::VirtualPtz => {
                let from = src.virtual_ptz_of().unwrap_or("the wide camera");
                hint(ui, &format!("A camera operator inside {from}: pan, tilt and zoom with the Close-ups & PTZ panel on the Show screen, the Stream Deck or the remote, and save shots as presets it glides to."));
            }
            SourceKind::SrtCall => hint(ui, "Cutaway connects to an SRT listener (a receiver, an encoder or a relay) and pulls its stream. If the sender uses a passphrase, add &passphrase=… to the address."),
            SourceKind::Phone | SourceKind::Guest => {
                let id = src.link_id().map(|l| l.0.to_string()).unwrap_or_default();
                let link = info.guest_base.as_ref().filter(|_| applied.contains(&src.device.trim().to_string())).map(|b| format!("{b}/g/{id}"));
                if kind == SourceKind::Phone {
                    match &link {
                        Some(link) => {
                            ui.horizontal(|ui| {
                                qr_code(ui, link, 150.0);
                                ui.vertical(|ui| {
                                    ui.label(RichText::new("Scan with the phone's camera app").strong());
                                    ui.add(egui::Label::new(RichText::new(link).monospace().size(TEXT_BODY)).truncate());
                                    if ui.small_button("Copy link").clicked() {
                                        ui.ctx().copy_text(link.clone());
                                    }
                                });
                            });
                        }
                        None => hint(ui, "Its QR code appears here once Guests are on and this is applied."),
                    }
                    if guests_enabled {
                        hint(ui, "A phone joins through the guest link, which is why Guests is switched on (Sources › Guests).");
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("⚠ Guests is switched off (Sources › Guests), so a phone can't join.").color(AMBER()));
                            if ui.small_button("Switch Guests on").clicked() {
                                guests_on = true;
                            }
                        });
                    }
                    hint(ui, "Picture only, up to 1080p, straight over your network; hold the phone sideways. Safari on iPhone, Chrome on Android.");
                } else if src.guest_screen_id().is_some() {
                    let whose = src.guest_screen_id().and_then(|id| self.original.sources.iter().find(|s| s.guest_id() == Some(id))).map(|s| s.name.clone()).unwrap_or_else(|| "the guest".into());
                    hint(ui, &format!("{whose}'s screen: they share it (the whole screen, a window or a tab) with the Share screen button on their page, and it arrives here. Turn it off in Remote guests."));
                } else {
                    if let Some(link) = &link {
                        ui.horizontal(|ui| {
                            ui.add(egui::Label::new(RichText::new(link).monospace().size(TEXT_BODY)).truncate());
                            if ui.small_button("Copy link").clicked() {
                                ui.ctx().copy_text(link.clone());
                            }
                        });
                    }
                    hint(ui, &format!("A guest who joins by link. Their sound arrives as the audio input \"Sound from {}\"; their links, and adding or removing spots, are in Remote guests.", src.name));
                }
            }
            SourceKind::Ndi => {
                super::ndi_offer(ui);
            }
        }
        ui.add_space(10.0);
        let is_virtual = kind == SourceKind::VirtualPtz;
        let is_ndi = kind == SourceKind::Ndi;
        let presets = match src.ptz.presets.len() {
            0 => "no presets".to_string(),
            1 => "1 preset".to_string(),
            n => format!("{n} presets"),
        };
        let (ptz_title, ptz_state) = if is_virtual {
            ("Presets", presets)
        } else if src.ptz.control == crate::config::PtzControl::None {
            ("PTZ camera control", "off".to_string())
        } else {
            ("PTZ camera control", format!("{} · {presets}", src.ptz.control.label().split(" (").next().unwrap_or("")))
        };
        // (Not where there's no camera to steer; one that's set stays, to be seen and undone.)
        if can_have_ptz(kind) || src.ptz != crate::config::PtzConfig::default() {
            part(ui, ("ptz", self.sel_source), ptz_title, &ptz_state, src.has_ptz(), |ui| ptz_editor(ui, &mut src.ptz, is_virtual, is_ndi));
        }
        let look = look_summary(&src.look);
        part(ui, ("look", self.sel_source), "Picture adjustments", &look, false, |ui| {
            look_editor(ui, &mut src.look, src.uid, &mut self.lut_check);
        });
        if kind == SourceKind::Device {
            let model = src.camera.model_for(&src.device);
            let state = match (model, src.camera.filled().len()) {
                (crate::config::CameraModel::Webcam, _) => "no settings of its own".to_string(),
                (_, 0) => "not filled in".to_string(),
                (_, n) => format!("{n} remembered"),
            };
            part(ui, ("camera_notes", self.sel_source), "Camera's own settings", &state, false, |ui| {
                camera_notes_editor(ui, &mut src.camera, &src.device, &others);
            });
        }
        if guests_on {
            if !self.draft.guests.enabled {
                self.message = Some((PHONE_TURNED_GUESTS_ON.replace("Phone camera added. ", ""), false));
            }
            self.draft.guests.enabled = true;
        }
        if go_people {
            self.pending = Some(SettingsAction::Go("sources/people/who"));
        }
        if let Some(cmd) = media_cmd {
            let name = self.draft.sources[self.sel_source].name.clone();
            self.pending = Some(SettingsAction::Run(crate::control::Action::Media(crate::control::Target::Name(name), cmd)));
        }
        if scan_ndi {
            let out = self.ndi_found.clone();
            *out.lock_ok() = None;
            std::thread::spawn(move || {
                let r = crate::engine::ndi::find_sources(2500).map_err(|e| format!("{e:#}"));
                *out.lock_ok() = Some(r);
            });
        }
        // Renamed: what refers to it follows once the name is done (the
        // field let go of), not at every keystroke.
        if name_focused {
            if self.source_rename.is_none() {
                self.source_rename = Some((self.sel_source, old_name));
                self.source_rename_note = None;
            }
        } else {
            self.commit_source_rename();
        }
    }

    /// A source's new name is done: close-ups cut from it and sound taken
    /// from it follow it. A name another source already has (or none) is
    /// refused, and the old name comes back.
    pub(super) fn commit_source_rename(&mut self) {
        let Some((i, from)) = self.source_rename.take() else { return };
        if let Err(why) = follow_source_rename(&mut self.draft, i, &from) {
            self.source_rename_note = Some(why);
        }
    }
}

/// Source `i` of `cfg` was called `from`: if its new name is free, point
/// the close-ups cut from it and the sound taken from it at the new name;
/// otherwise put the old name back and say why.
fn follow_source_rename(cfg: &mut crate::config::Config, i: usize, from: &str) -> Result<(), String> {
    let Some(to) = cfg.sources.get(i).map(|s| s.name.clone()) else { return Ok(()) };
    if to == from {
        return Ok(());
    }
    let taken = cfg.sources.iter().enumerate().any(|(j, s)| j != i && s.name.trim().eq_ignore_ascii_case(to.trim()));
    if to.trim().is_empty() || taken {
        cfg.sources[i].name = from.to_string();
        return Err(if taken { format!("Another source is already called \"{}\", so it's still called \"{from}\".", to.trim()) } else { format!("A source needs a name, so it's still called \"{from}\".") });
    }
    for s in &mut cfg.sources {
        if s.framed_from().is_some_and(|f| f.eq_ignore_ascii_case(from)) {
            s.device = format!("frame:{to}");
        }
        if s.virtual_ptz_of().is_some_and(|f| f.eq_ignore_ascii_case(from)) {
            s.device = format!("vptz:{to}");
        }
    }
    for a in &mut cfg.audio {
        if a.device.trim().strip_prefix("source:").is_some_and(|n| n.trim().eq_ignore_ascii_case(from)) {
            a.device = format!("source:{to}");
        }
    }
    Ok(())
}

impl SettingsUi {
    /// Split source `i` into `n` close-ups side by side: virtual PTZ
    /// cameras cut from it, each with one preset over its part of the
    /// picture, named for where they are, for the boxes to be dragged onto
    /// the people. The first is picked (its picture shows the boxes).
    /// Close-ups already split from it are replaced (keeping their names
    /// where they fit, so scenes still find them), never added to.
    pub fn split_source(&mut self, i: usize, n: usize) {
        let Some(wide) = self.draft.sources.get(i).cloned() else { return };
        if wide.framed_from().is_some() || wide.virtual_ptz_of().is_some() || n < 2 {
            return;
        }
        let places: &[&str] = if n == 2 { &["left", "right"] } else { &["left", "middle", "right"] };
        // The close-ups split from it before: they make way for the new ones.
        let of_wide = |s: &SourceConfig| s.virtual_ptz_of().is_some_and(|f| f.trim().eq_ignore_ascii_case(wide.name.trim()));
        let old: Vec<SourceConfig> = self.draft.sources.iter().filter(|s| of_wide(s)).cloned().collect();
        let mut at = self.draft.sources.iter().position(of_wide).unwrap_or(i + 1);
        self.draft.sources.retain(|s| !of_wide(s));
        let i = self.draft.sources.iter().position(|s| s.name == wide.name).unwrap_or(i);
        at = at.min(self.draft.sources.len()).max(i + 1);
        // After auto-framed close-ups cut from it.
        while self.draft.sources.get(at).is_some_and(|s| s.framed_from().is_some_and(|f| f.trim().eq_ignore_ascii_case(wide.name.trim()))) {
            at += 1;
        }
        let first = at;
        for (k, place) in places.iter().enumerate().take(n) {
            let names = self.draft.sources.iter().map(|s| s.name.clone()).collect();
            // "Cam 1 left" again for the one on the left, not "Cam 1 left 2".
            let base = format!("{} {place}", wide.name);
            let reused = old.iter().find(|o| o.name.eq_ignore_ascii_case(&base));
            let name = unique(names, &base);
            // (All that was set on the one it takes the place of stays: who's
            // in it, its colour, its file. Only the shot is new.)
            let before = reused.cloned().unwrap_or_else(|| SourceConfig { record: true, ptz: crate::config::PtzConfig { max_zoom: 3.0, ..Default::default() }, ..Default::default() });
            let ptz = crate::config::PtzConfig {
                max_zoom: before.ptz.max_zoom.max(n as f32),
                presets: vec![crate::config::PtzPreset { name: place.to_string(), x: (k as f32 + 0.5) / n as f32, y: 0.5, zoom: n as f32, number: 1 }],
                ..before.ptz.clone()
            };
            let close = SourceConfig {
                name,
                device: format!("vptz:{}", wide.name),
                // At zoom n the shot is 1/n of the camera's picture: that
                // size keeps every pixel without blowing any up (and is
                // the cheapest to cut out and record).
                width: (wide.width / n as u32).max(640) & !1,
                height: (wide.height / n as u32).max(360) & !1,
                fps: wide.fps,
                ptz,
                // Its identity too: the same source to the scenes, the desk
                // and the files.
                ..before
            };
            self.draft.sources.insert(at, close);
            at += 1;
        }
        self.sel_source = first;
        self.sel_picked = true;
        self.sel_preset = Some((first, 0));
        self.section = Section::Sources;
    }
}

/// A PTZ camera's controls and presets.
fn ptz_editor(ui: &mut egui::Ui, p: &mut crate::config::PtzConfig, is_virtual: bool, is_ndi: bool) {
    use crate::config::{PtzControl, PtzPreset};
    egui::Grid::new("ptz").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
        if !is_virtual {
            label(ui, "Controlled by");
            egui::ComboBox::from_id_salt("ptz_control").selected_text(p.control.label()).width(380.0).show_ui(ui, |ui| {
                for c in PtzControl::ALL {
                    if c == PtzControl::Ndi && !is_ndi {
                        continue;
                    }
                    ui.selectable_value(&mut p.control, c, c.label());
                }
            });
            ui.end_row();
            if matches!(p.control, PtzControl::ViscaIp | PtzControl::ViscaTcp | PtzControl::ViscaUdp) {
                label(ui, "Camera's address");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut p.address).desired_width(200.0).hint_text(format!("192.168.1.50 (port {})", p.control.default_port())));
                    ui.label("camera");
                    ui.add(egui::DragValue::new(&mut p.camera).range(1..=7)).on_hover_text("VISCA camera number: 1 unless it's daisy-chained");
                });
                ui.end_row();
            }
        }
        if is_virtual || p.control != PtzControl::None {
            label(ui, "Speed");
            ui.add(percent(&mut p.speed, 0.1..=1.0, ""));
            ui.end_row();
            label(ui, "Mounted upside down");
            ui.horizontal(|ui| {
                ui.checkbox(&mut p.invert_pan, "flip left/right");
                ui.checkbox(&mut p.invert_tilt, "flip up/down");
            });
            ui.end_row();
        }
    });
    if !is_virtual && p.control == PtzControl::None {
        hint(ui, "For network PTZ cameras: most use VISCA (see the camera's manual for its port and number).");
        return;
    }
    ui.add_space(6.0);
    subtitle(ui, "Presets");
    let mut remove = None;
    let numbers: Vec<u32> = (0..p.presets.len()).map(|i| p.preset_number(i)).collect();
    for (i, pr) in p.presets.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{}.", numbers[i])).color(TEXT_DIM()));
            ui.add_sized(box_size(ui, 180.0), egui::TextEdit::singleline(&mut pr.name));
            if is_virtual {
                hint(ui, &format!("{:.0}% across, {:.0}% down, {:.1}×", pr.x * 100.0, pr.y * 100.0, pr.zoom));
            }
            if row_buttons(ui, i, 0, false) == Some(RowEdit::Remove) {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        p.remove_preset(i);
    }
    if ui.button("＋ Preset").clicked() {
        let number = p.next_preset_number();
        let name = format!("Preset {number}");
        // A virtual camera's starts as a close-up in the middle, to drag
        // where it's wanted in the picture above.
        let zoom = if is_virtual { 2.0_f32.min(p.max_zoom.max(1.0)) } else { 1.0 };
        p.add_preset(number, PtzPreset { name, zoom, ..Default::default() });
    }
    hint(
        ui,
        if is_virtual {
            "Drag each preset's box on the picture above (scroll to zoom), or aim a shot with the Close-ups & PTZ panel on the Show screen and right-click a preset there to Save it. It starts on the first one; presets are recalled with a smooth move. Removing one leaves the others' numbers as they are, so keys and macros still go to the same shots."
        } else {
            "Presets live in the camera, under their numbers here (preset 1 is the camera's memory 0). Removing one leaves the others' numbers as they are, so keys and macros still go to the same shots. Aim a shot with the Close-ups & PTZ panel on the Show screen, then right-click a preset there to save it into the camera."
        },
    );
}

/// Who an auto-framed source follows, and how tight (grid rows).
fn framing_editor(ui: &mut egui::Ui, f: &mut FramingConfig) {
    label(ui, "Follow");
    egui::ComboBox::from_id_salt("frame_follow").selected_text(f.follow.label()).width(240.0).show_ui(ui, |ui| {
        for v in FramingFollow::ALL {
            ui.selectable_value(&mut f.follow, v, v.label());
        }
    });
    ui.end_row();
    label(ui, "Shot");
    ui.horizontal(|ui| {
        for v in FramingShot::ALL {
            ui.selectable_value(&mut f.shot, v, v.label());
        }
    });
    ui.end_row();
    label(ui, "Moves take");
    ui.add(egui::Slider::new(&mut f.reframe_seconds, 0.3..=4.0).step_by(0.1).suffix(" s"));
    ui.end_row();
    label(ui, "Zoom limit");
    ui.add(egui::Slider::new(&mut f.max_zoom, 1.0..=3.0).step_by(0.1).suffix("×"));
    ui.end_row();
}

fn media_editor(ui: &mut egui::Ui, m: &mut MediaConfig, uid: u64) {
    subtitle(ui, "Playlist");
    let mut remove = None;
    let mut swap = None;
    egui::Frame::new().fill(BG()).inner_margin(egui::Margin::same(8)).corner_radius(4.0).show(ui, |ui| {
        ui.set_width(ui.available_width().min(520.0));
        if m.files.is_empty() {
            hint(ui, "Empty. Add MP4/MOV videos (H.264, HEVC or ProRes, with AAC sound) or PNG/JPEG images.");
        }
        let n = m.files.len();
        for (i, f) in m.files.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{}.", i + 1)).color(TEXT_DIM()));
                let name = f.file_name().unwrap_or_default().to_string_lossy().to_string();
                let missing = !crate::util::exists_recent(f);
                // From the right: the buttons, "missing", then the name in what's left.
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    match row_buttons(ui, i, n, true) {
                        Some(RowEdit::Up) => swap = Some((i, i - 1)),
                        Some(RowEdit::Down) => swap = Some((i, i + 1)),
                        Some(RowEdit::Remove) => remove = Some(i),
                        None => {}
                    }
                    if missing {
                        ui.label(RichText::new("missing").color(AMBER()).size(TEXT_BODY));
                    }
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(egui::Label::new(RichText::new(&name).color(if missing { AMBER() } else { TEXT_STRONG() })).truncate().show_tooltip_when_elided(false)).on_hover_text(f.display().to_string());
                    });
                });
            });
        }
    });
    if let Some(i) = remove {
        m.files.remove(i);
    }
    if let Some((a, b)) = swap {
        m.files.swap(a, b);
    }
    if let Some(files) = super::picks::take(&format!("media-files-{uid}")) {
        m.files.extend(files);
    }
    if let Some(dir) = super::picks::take_one(&format!("media-folder-{uid}")) {
        m.files.extend(crate::engine::player::playable_in(&dir));
    }
    ui.horizontal(|ui| {
        if ui.button("Add files…").clicked() {
            super::picks::start(ui.ctx(), &format!("media-files-{uid}"), super::picks::What::Files, Some(("Videos and images", &["mp4", "mov", "m4v", "png", "jpg", "jpeg"])));
        }
        if ui.button("Add a folder…").clicked() {
            super::picks::start(ui.ctx(), &format!("media-folder-{uid}"), super::picks::What::Folder, None);
        }
    });
    ui.add_space(4.0);
    egui::Grid::new("media").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
        label(ui, "Loop");
        ui.checkbox(&mut m.loop_playlist, "the playlist");
        ui.end_row();
        label(ui, "When Cutaway starts");
        ui.checkbox(&mut m.autoplay, "play");
        ui.end_row();
        label(ui, "When taken");
        ui.checkbox(&mut m.restart_on_air, "start from the beginning");
        ui.end_row();
        label(ui, "Show images for");
        ui.add(egui::DragValue::new(&mut m.image_seconds).range(0.5..=600.0).speed(0.1).suffix(" s"));
        ui.end_row();
    });
}

/// A camera's own settings as set on the camera (most capture cards can't
/// tell Cutaway), kept for Check cameras' advice and for next time, and
/// the things worth setting once on this kind of camera.
fn camera_notes_editor(ui: &mut egui::Ui, n: &mut crate::config::CameraNotes, device: &str, others: &[(String, crate::config::CameraNotes)]) {
    use crate::config::CameraModel;
    hint(ui, "What this camera is set to on the camera itself. Check cameras words its advice with these numbers (\"change 4300K to 4000K\"), and they're here for next time.");
    ui.add_space(4.0);
    let mut model = n.model_for(device);
    egui::Grid::new("camera_notes").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
        label(ui, "Kind of camera");
        egui::ComboBox::from_id_salt("camera_model").selected_text(model.label()).width(300.0).show_ui(ui, |ui| {
            for m in CameraModel::ALL {
                ui.selectable_value(&mut model, m, m.label());
            }
        });
        ui.end_row();
        if model.has_settings() {
            let field = |ui: &mut egui::Ui, name: &str, v: &mut String, example: &str| {
                label(ui, name);
                ui.add(egui::TextEdit::singleline(v).hint_text(example).desired_width(220.0));
                ui.end_row();
            };
            field(ui, "Lens", &mut n.lens, "12-60mm at 25mm");
            field(ui, "Shutter", &mut n.shutter, "1/50");
            field(ui, "Aperture", &mut n.aperture, "f/4");
            field(ui, "ISO", &mut n.iso, "800");
            field(ui, "White balance", &mut n.white_balance, "4300K");
            field(ui, "Photo Style", &mut n.photo_style, "Natural, contrast 0");
            field(ui, "Luminance level", &mut n.luminance, "16-235");
            field(ui, "Frequency, frame rate", &mut n.frequency, "50 Hz, 25p");
            field(ui, "Focus", &mut n.focus, "Manual");
        }
        label(ui, "Notes");
        ui.add(egui::TextEdit::multiline(&mut n.notes).hint_text("Battery swapped at the break").desired_rows(2).desired_width(300.0));
        ui.end_row();
    });
    if Some(model) != n.model && (n.model.is_some() || model != CameraModel::guess(device)) {
        n.model = Some(model);
    }
    if !model.has_settings() {
        hint(ui, "Its colour and brightness are matched in Picture adjustments (Warmth, Tint, Brightness): Check cameras says what to set.");
    }
    if model.has_settings() && !others.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Copy from").size(TEXT_BODY));
            for (name, o) in others {
                if ui.small_button(name).on_hover_text(format!("The same settings as {name} (cameras of the same kind should match)")).clicked() {
                    n.copy_settings_from(o);
                }
            }
        });
    }
    if let Some(l) = &n.last_check {
        hint(ui, &format!("Last checked {}.", l.when));
    }
    ui.add_space(6.0);
    let list = crate::engine::camcheck::setup_list(model);
    let done = list.iter().filter(|i| n.setup_done.iter().any(|d| d == i.key)).count();
    ui.label(RichText::new(format!("Set once on the camera ({done} of {} done)", list.len())).strong().size(TEXT_BODY));
    for item in list {
        let mut on = n.setup_done.iter().any(|d| d == item.key);
        if ui.checkbox(&mut on, RichText::new(item.text).size(TEXT_BODY)).changed() {
            n.setup_done.retain(|d| d != item.key);
            if on {
                n.setup_done.push(item.key.to_string());
            }
        }
    }
    if model == CameraModel::LumixG85 {
        hint(ui, "Menu names as on the G85; check your camera's manual if one isn't where you expect.");
    }
}

/// What's been done to a source's picture, in a few words.
fn look_summary(l: &SourceLook) -> String {
    let d = SourceLook::default();
    let mut on = Vec::new();
    if l.crop_left > 0.0 || l.crop_right > 0.0 || l.crop_top > 0.0 || l.crop_bottom > 0.0 {
        on.push("cropped");
    }
    if l.mirror {
        on.push("mirrored");
    }
    if l.brightness != d.brightness || l.contrast != d.contrast || l.saturation != d.saturation || l.warmth != d.warmth || l.tint != d.tint {
        on.push("colour");
    }
    if l.lut.is_some() {
        on.push("LUT");
    }
    if l.remove_background {
        on.push(match l.background {
            crate::config::BackgroundMode::Remove => "background removed",
            crate::config::BackgroundMode::Blur => "background blurred",
            crate::config::BackgroundMode::Replace => "background replaced",
        });
    }
    if l.chroma_key {
        on.push("green screen");
    }
    if on.is_empty() { "none".into() } else { on.join(", ") }
}

fn look_editor(ui: &mut egui::Ui, l: &mut SourceLook, uid: u64, lut_check: &mut Option<(std::path::PathBuf, Result<String, String>)>) {
    egui::Grid::new("look").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
        label(ui, "Crop left / right");
        ui.horizontal(|ui| {
            ui.add(egui::Slider::new(&mut l.crop_left, 0.0..=45.0).suffix("%").step_by(0.5));
            ui.add(egui::Slider::new(&mut l.crop_right, 0.0..=45.0).suffix("%").step_by(0.5));
        });
        ui.end_row();
        label(ui, "Crop top / bottom");
        ui.horizontal(|ui| {
            ui.add(egui::Slider::new(&mut l.crop_top, 0.0..=45.0).suffix("%").step_by(0.5));
            ui.add(egui::Slider::new(&mut l.crop_bottom, 0.0..=45.0).suffix("%").step_by(0.5));
        });
        ui.end_row();
        label(ui, "Mirror");
        ui.checkbox(&mut l.mirror, "flip left to right");
        ui.end_row();
        label(ui, "Brightness");
        ui.add(plus_minus(&mut l.brightness, -0.5..=0.5));
        ui.end_row();
        label(ui, "Contrast");
        ui.add(percent(&mut l.contrast, 0.5..=1.5, ""));
        ui.end_row();
        label(ui, "Saturation");
        ui.add(percent(&mut l.saturation, 0.0..=2.0, ""));
        ui.end_row();
        label(ui, "Warmth");
        ui.add(plus_minus(&mut l.warmth, -1.0..=1.0))
            .on_hover_text("Left is cooler (bluer), right is warmer (more orange). Check cameras says how much, to match another camera.");
        ui.end_row();
        label(ui, "Tint");
        ui.add(plus_minus(&mut l.tint, -1.0..=1.0))
            .on_hover_text("Left is greener, right is pinker.");
        ui.end_row();
        label(ui, "Colour look file");
        ui.vertical(|ui| {
            ui.horizontal(|ui| {
                let shown = l.lut.as_ref().and_then(|p| p.file_name()).map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| "none".into());
                file_text(ui, shown);
                if ui.button("Choose…").on_hover_text("A .cube file, e.g. your camera's log-to-Rec.709 LUT").clicked() {
                    super::picks::start(ui.ctx(), &format!("look-file-{uid}"), super::picks::What::File, Some(("Colour look file", &["cube", "CUBE"])));
                }
                if let Some(f) = super::picks::take_one(&format!("look-file-{uid}")) {
                    // (Picked again: read again, here and on air.)
                    crate::engine::compositor::look_file_chosen(&f);
                    *lut_check = None;
                    l.lut = Some(f);
                    l.lut_strength = 1.0;
                }
                if l.lut.is_some() && ui.button("Clear").clicked() {
                    l.lut = None;
                }
            });
            if let Some(path) = &l.lut {
                // Checked once, so a bad file shows straight away.
                if lut_check.as_ref().is_none_or(|(p, _)| p != path) {
                    *lut_check = Some((path.clone(), crate::media::cube::Lut3d::load(path).map(|l| l.describe()).map_err(|e| format!("{e:#}"))));
                }
                match &lut_check.as_ref().unwrap().1 {
                    Ok(what) => {
                        ui.add(percent(&mut l.lut_strength, 0.0..=1.0, "").text("strength"));
                        hint(ui, what);
                    }
                    Err(e) => {
                        ui.label(RichText::new(format!("⚠ {e}")).color(AMBER()));
                    }
                }
            }
        });
        ui.end_row();
        label(ui, "Background");
        ui.horizontal(|ui| {
            ui.checkbox(&mut l.remove_background, "change what's behind the people (no green screen)");
        });
        ui.end_row();
        if l.remove_background {
            label(ui, "Behind the people");
            ui.vertical(|ui| {
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("bg_mode").selected_text(l.background.label()).width(200.0).show_ui(ui, |ui| {
                        for m in crate::config::BackgroundMode::ALL {
                            ui.selectable_value(&mut l.background, m, m.label());
                        }
                    });
                    egui::ComboBox::from_id_salt("cutout_q").selected_text(l.cutout_quality.label()).width(110.0).show_ui(ui, |ui| {
                        for q in crate::config::CutoutQuality::ALL {
                            ui.selectable_value(&mut l.cutout_quality, q, q.label());
                        }
                    });
                });
                match l.background {
                    crate::config::BackgroundMode::Blur => {
                        ui.add(percent(&mut l.background_blur, 0.0..=1.0, "").text("blur"));
                    }
                    crate::config::BackgroundMode::Replace => {
                        ui.horizontal(|ui| {
                            let shown = l.background_image.as_ref().and_then(|p| p.file_name()).map(|f| f.to_string_lossy().to_string()).unwrap_or_else(|| "no picture yet (blurred meanwhile)".into());
                            file_text(ui, shown);
                            if let Some(f) = super::picks::take_one(&format!("source-background-{uid}")) {
                                crate::engine::compositor::look_file_chosen(&f);
                                l.background_image = Some(f);
                            }
                            if ui.button("Choose…").clicked() {
                                super::picks::start(ui.ctx(), &format!("source-background-{uid}"), super::picks::What::File, Some(("Pictures", &["png", "jpg", "jpeg", "webp", "bmp"])));
                            }
                        });
                        if let Some(p) = &l.background_image {
                            if !crate::util::exists_recent(p) {
                                ui.label(RichText::new("⚠ That file isn't there any more; the background is blurred instead.").color(AMBER()));
                            }
                        }
                    }
                    crate::config::BackgroundMode::Remove => {
                        hint(ui, "Put this source above slides, a picture or another camera in a scene.");
                    }
                }
            });
            ui.end_row();
        }
        if l.remove_background {
            ui.label("");
            match crate::platform::vision::problem() {
                Some(p) => {
                    ui.add(egui::Label::new(RichText::new(format!("⚠ Not available here: {p}.")).color(AMBER())).wrap());
                }
                None => {
                    if !cfg!(target_os = "macos") {
                        hint(ui, "(Fast, Balanced and Best edges only differ on a Mac.)");
                    } else {
                        ui.label("");
                    }
                }
            }
            ui.end_row();
        }
        label(ui, "Green / blue screen");
        ui.checkbox(&mut l.chroma_key, "remove the screen colour");
        ui.end_row();
        if l.chroma_key {
            label(ui, "Screen colour");
            ui.horizontal(|ui| {
                let mut rgb = crate::config::parse_color(&l.key_color).map(|c| [(c >> 16) as u8, (c >> 8) as u8, c as u8]).unwrap_or([0, 208, 64]);
                if ui.color_edit_button_srgb(&mut rgb).changed() {
                    l.key_color = format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
                }
                if ui.small_button("Green").clicked() {
                    l.key_color = "#00d040".into();
                }
                if ui.small_button("Blue").clicked() {
                    l.key_color = "#0047bb".into();
                }
            });
            ui.end_row();
            label(ui, "Amount");
            ui.add(fine_percent(&mut l.key_similarity, 0.05..=0.9));
            ui.end_row();
            label(ui, "Edge softness");
            ui.add(fine_percent(&mut l.key_smoothness, 0.0..=0.5));
            ui.end_row();
            label(ui, "Spill removal");
            ui.add(fine_percent(&mut l.key_spill, 0.0..=1.0));
            ui.end_row();
        }
    });
    ui.horizontal(|ui| {
        if ui.button("Reset picture adjustments").clicked() {
            *l = SourceLook::default();
        }
        hint(ui, "The program only (its own file stays untouched); applies live.");
    });
}

#[cfg(test)]
mod tests {
    use super::{follow_source_rename, listen_port, with_free_port, SourceKind};

    /// Rows are hidden only where they can't apply: no PTZ fold where
    /// there's no camera to steer (an NDI or network camera keeps it), and
    /// only a test picture can't drop.
    #[test]
    fn rows_that_cannot_apply() {
        use super::{can_drop, can_have_ptz};
        for (device, ptz, drop) in [
            ("FaceTime HD Camera", true, true),
            ("ndi:STUDIO (PTZ)", true, true),
            ("srt-in:9000", true, true),
            ("vptz:Cam 1", true, true),
            ("frame:Cam 1", true, true),
            ("screen", false, true),
            ("media", false, true),
            ("phone:abc", false, true),
            ("guest:abc", false, true),
            ("test:smpte", false, false),
        ] {
            let k = SourceKind::of(device);
            assert_eq!((can_have_ptz(k), can_drop(k)), (ptz, drop), "{device}");
        }
    }

    /// The Pattern box names the picture that's really showing, also when
    /// none was chosen and the source's place in the list picks it.
    #[test]
    fn the_pattern_box_names_the_picture_showing() {
        use super::pattern_shown;
        assert_eq!(pattern_shown("test", 0), "smpte");
        assert_eq!(pattern_shown("test", 1), "ball", "the second test picture is the bouncing ball");
        assert_eq!(pattern_shown("test", super::TEST_PATTERN_NAMES.len()), "smpte", "round again");
        assert_eq!(pattern_shown("test:snow", 1), "snow", "a chosen one stays");
    }

    /// A duplicate gets its own name, and its own QR link or port where
    /// two sources can't share one.
    #[test]
    fn a_duplicate_does_not_share_a_link_or_port() {
        use crate::config::SourceConfig;
        let list = vec![
            SourceConfig { name: "Phone".into(), device: "phone:abc".into(), ..Default::default() },
            SourceConfig { name: "Feed".into(), device: "srt-in:9000".into(), ..Default::default() },
            SourceConfig { name: "Screen".into(), device: "screen".into(), ..Default::default() },
        ];
        let taken: Vec<(bool, u16)> = list.iter().filter_map(|s| listen_port(&s.device)).collect();
        let phone = super::duplicate_source(&list[0], &list, &taken);
        assert_eq!(phone.name, "Phone 2");
        assert!(phone.phone_id().is_some_and(|id| id != "abc"), "{}", phone.device);
        assert_eq!(super::duplicate_source(&list[1], &list, &taken).device, "srt-in:9001");
        let screen = super::duplicate_source(&list[2], &list, &taken);
        assert_eq!((screen.name.as_str(), screen.device.as_str()), ("Screen 2", "screen"));
    }

    /// A duplicate is a new source: the page lets it be named, and the
    /// Apply bar says it's added, not that the original restarts.
    #[test]
    fn a_duplicate_is_a_new_source_until_its_applied() {
        use crate::config::{Config, SourceConfig};
        use crate::settings::live::held_list;
        let mut applied = Config { sources: vec![SourceConfig { name: "Cam 1".into(), device: "test".into(), ..Default::default() }], ..Default::default() };
        applied.assign_uids();
        let mut edited = applied.clone();
        let mut copy = super::duplicate_source(&applied.sources[0], &applied.sources, &[]);
        copy.device = "test:bars".into();
        // (Even moved above the original, it doesn't take its place.)
        edited.sources.insert(0, copy);
        assert_eq!(held_list(&applied, &edited).0, ["adds Cam 1 2"]);
        edited.assign_uids();
        assert_eq!(edited.sources[1].uid, applied.sources[0].uid);
    }

    /// Remove asks only about a source something uses, and says what: the
    /// scenes it's in (by where it was when last applied) and the close-ups
    /// cut from it. A source added since, or one in no scene, just goes.
    #[test]
    fn a_source_in_use_is_named_before_its_removed() {
        use crate::scene::{Layer, Scene};
        let src = |name: &str, device: &str, uid: u64| crate::config::SourceConfig { name: name.into(), device: device.into(), uid, ..Default::default() };
        let mut applied = crate::config::Config::default();
        applied.sources = vec![src("Wide", "cam", 1), src("Desk cam", "cam2", 2), src("Maya", "vptz:Wide", 3)];
        applied.scenes = vec![
            Scene { name: "Everyone".into(), layers: vec![Layer::at(0, 0.0, 0.0, 1.0, 1.0)], ..Default::default() },
            Scene { name: "Maya".into(), layers: vec![Layer::at(2, 0.0, 0.0, 1.0, 1.0)], ..Default::default() },
        ];
        let mut draft = applied.clone();
        assert_eq!(super::source_uses(&draft, &applied, 0), ["scene Everyone", "close-up Maya"]);
        assert!(super::source_uses(&draft, &applied, 1).is_empty(), "in no scene");
        assert_eq!(super::source_uses(&draft, &applied, 2), ["scene Maya"]);
        // Moved up the list, not applied yet: the scenes still mean the same source.
        draft.sources.swap(0, 1);
        assert_eq!(super::source_uses(&draft, &applied, 1), ["scene Everyone", "close-up Maya"]);
        // Added since the last Apply: in no scene.
        draft.sources.push(src("New", "cam3", 0));
        assert!(super::source_uses(&draft, &applied, 3).is_empty());
        assert!(super::source_uses(&draft, &applied, 9).is_empty());
    }

    /// Every kind you can make here is in the Type menu (or under its
    /// Network feed entry), once.
    #[test]
    fn type_menu_offers_every_kind() {
        let mut offered: Vec<SourceKind> = SourceKind::MENU.iter().flat_map(|(_, k)| k.iter().copied()).collect();
        offered.extend(SourceKind::NETWORK.iter().filter(|k| !offered.contains(k)).copied().collect::<Vec<_>>());
        for k in [
            SourceKind::Device,
            SourceKind::Screen,
            SourceKind::Test,
            SourceKind::Media,
            SourceKind::SrtListen,
            SourceKind::SrtCall,
            SourceKind::Rtmp,
            SourceKind::Ndi,
            SourceKind::Framed,
            SourceKind::VirtualPtz,
            SourceKind::Phone,
        ] {
            assert_eq!(offered.iter().filter(|&&o| o == k).count(), 1, "{}", k.label());
            assert_eq!(SourceKind::of(&k.default_device(&[])), k, "{}", k.label());
        }
        assert!(!offered.contains(&SourceKind::Guest));
    }

    /// A finished rename moves what refers to the source; a name another
    /// source has is refused, and nothing of that other source's moves.
    #[test]
    fn a_rename_follows_once_and_never_steals() {
        use crate::config::{AudioConfig, Config, SourceConfig};
        let src = |n: &str, d: &str| SourceConfig { name: n.into(), device: d.into(), ..Default::default() };
        let mut cfg = Config {
            sources: vec![src("Cam 1", "#1"), src("Cam 2", "#2"), src("Cam 1 close", "vptz:Cam 1"), src("Cam 2 close", "vptz:Cam 2")],
            audio: vec![AudioConfig { name: "One".into(), device: "source:Cam 1".into(), ..Default::default() }, AudioConfig { name: "Two".into(), device: "source:Cam 2".into(), ..Default::default() }],
            ..Default::default()
        };
        // Typed through "Cam 1" on the way to "Cam 1 wide": only the end counts.
        cfg.sources[1].name = "Cam 1 wide".into();
        assert!(follow_source_rename(&mut cfg, 1, "Cam 2").is_ok());
        assert_eq!(cfg.sources[2].device, "vptz:Cam 1");
        assert_eq!(cfg.sources[3].device, "vptz:Cam 1 wide");
        assert_eq!((cfg.audio[0].device.as_str(), cfg.audio[1].device.as_str()), ("source:Cam 1", "source:Cam 1 wide"));
        // Another source's name: refused, the old name back, nothing moved.
        cfg.sources[1].name = "cam 1".into();
        assert!(follow_source_rename(&mut cfg, 1, "Cam 1 wide").is_err());
        assert_eq!(cfg.sources[1].name, "Cam 1 wide");
        assert_eq!(cfg.sources[2].device, "vptz:Cam 1");
        assert_eq!(cfg.audio[0].device, "source:Cam 1");
    }

    /// A second SRT or RTMP input gets the next free port, not the one the
    /// first already listens on (SRT is UDP and RTMP TCP: they don't clash).
    #[test]
    fn new_listeners_get_a_free_port() {
        assert_eq!(listen_port("srt-in:9000?passphrase=abcdefghij"), Some((true, 9000)));
        assert_eq!(listen_port("rtmp-in:1935/key"), Some((false, 1935)));
        assert_eq!(listen_port("srt://10.0.0.4:9000"), None);
        let taken = [(true, 9000), (true, 9001), (false, 1935)];
        assert_eq!(with_free_port("srt-in:9000", &taken), "srt-in:9002");
        assert_eq!(with_free_port("rtmp-in:1935/abc", &taken), "rtmp-in:1936/abc");
        assert_eq!(with_free_port("srt-in:1935", &taken), "srt-in:1935");
        assert_eq!(with_free_port("srt-in:9005", &taken), "srt-in:9005");
        assert_eq!(with_free_port("FaceTime HD Camera", &taken), "FaceTime HD Camera");
    }
}
