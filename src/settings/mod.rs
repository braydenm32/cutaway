//! The settings pages: each edits a draft copy of the configuration, and
//! they open inside the main window as the rail's areas (ui/shell.rs).
//! Every page saves as you go, with Undo (see live.rs); only changes that
//! open, close or restart a source, an input or the program picture wait
//! on the page's bar for "Apply (restarts cameras)".

mod captions;
mod camcheck;
mod capture_picker;
mod comments;
mod control;
mod graphics;
mod guests;
mod help;
mod live;
mod macros;
mod prompter;
mod mixing;
mod preview;
mod outputs;
pub(crate) mod picks;
mod rotations;
mod rundown;
mod scenes;
mod scheduled;
mod shortcuts;
mod sound;
mod sources;
mod switching;
mod upload;
mod vertical;


use crate::util::LockExt;
use crate::config::{AudioConfig, Codec, Config, Container, Service, SourceConfig, StreamDestination};
use crate::devices::{self, DeviceInfo, Mode, TEST_PATTERN_NAMES};
use crate::engine::{LogLevel, LogLine};
use crate::ui::theme::*;
use eframe::egui::{self, vec2, Align, Color32, Layout, RichText};
pub use graphics::GraphicsView;
pub use mixing::MixView;
pub use switching::SwitchView;
pub use upload::GoogleJobs;
pub use sources::SourcesView;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Section {
    General,
    Sources,
    Audio,
    Mixing,
    Pads,
    Syrinscape,
    Program,
    Switching,
    Scenes,
    Graphics,
    Rundown,
    Macros,
    Prompter,
    Comments,
    Guests,
    Captions,
    Recording,
    Streaming,
    Vertical,
    Upload,
    Outputs,
    Control,
    Shortcuts,
    Diagnostics,
}

impl Section {
    pub(crate) const ALL: [Section; 24] = [
        Section::General,
        Section::Sources,
        Section::Audio,
        Section::Mixing,
        Section::Pads,
        Section::Syrinscape,
        Section::Program,
        Section::Switching,
        Section::Scenes,
        Section::Graphics,
        Section::Rundown,
        Section::Macros,
        Section::Prompter,
        Section::Comments,
        Section::Guests,
        Section::Captions,
        Section::Recording,
        Section::Streaming,
        Section::Vertical,
        Section::Upload,
        Section::Outputs,
        Section::Control,
        Section::Shortcuts,
        Section::Diagnostics,
    ];
    /// The name a page has in the code (as in the help table).
    fn from_ident(name: &str) -> Option<Section> {
        Section::ALL.into_iter().find(|s| format!("{s:?}") == name)
    }

    /// For scripted screenshots: "streaming", "sources", ...
    pub fn from_name(name: &str) -> Option<Section> {
        Section::ALL.into_iter().find(|s| s.label().to_lowercase().contains(&name.to_lowercase()))
    }

    /// Its name in the old Settings window (⌘K search still knows it by it).
    pub fn label(self) -> &'static str {
        match self {
            Section::General => "General & shows",
            Section::Sources => "Video sources",
            Section::Audio => "Audio inputs",
            Section::Mixing => "Mixing & headphones",
            Section::Pads => "Sound pads",
            Section::Syrinscape => "Syrinscape",
            Section::Program => "Program",
            Section::Switching => "Switching",
            Section::Scenes => "Scenes",
            Section::Graphics => "Graphics",
            Section::Rundown => "Rundown",
            Section::Macros => "Macros",
            Section::Prompter => "Teleprompter",
            Section::Comments => "Viewer comments",
            Section::Guests => "Remote guests",
            Section::Captions => "Captions",
            Section::Recording => "Recording",
            Section::Streaming => "Streaming",
            Section::Vertical => "Vertical version",
            Section::Upload => "Upload",
            Section::Outputs => "Screens & virtual camera",
            Section::Control => "Remote & MIDI",
            Section::Shortcuts => "Shortcuts",
            Section::Diagnostics => "Diagnostics",
        }
    }

}

/// The old Settings window's sidebar: a few groups, each with its pages as
/// tabs. The rail's areas (ui/nav.rs) took their place; the names stay
/// for ⌘K search to know them by.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
enum Group {
    Inputs,
    Sound,
    Look,
    Show,
    Output,
    General,
}

impl Group {
    const ALL: [Group; 6] = [Group::Inputs, Group::Sound, Group::Look, Group::Show, Group::Output, Group::General];

    fn label(self) -> &'static str {
        match self {
            Group::Inputs => "Inputs",
            Group::Sound => "Sound",
            Group::Look => "Look",
            Group::Show => "Show",
            Group::Output => "Output",
            Group::General => "General",
        }
    }

    fn summary(self) -> &'static str {
        match self {
            Group::Inputs => "Cameras, mics and guests",
            Group::Sound => "Mixing, headphones, pads",
            Group::Look => "Program, graphics, captions",
            Group::Show => "Scenes, switching, rundown",
            Group::Output => "Recording, streaming, screens",
            Group::General => "Shows, control, diagnostics",
        }
    }

    fn sections(self) -> &'static [Section] {
        match self {
            Group::Inputs => &[Section::Sources, Section::Audio, Section::Guests],
            Group::Sound => &[Section::Mixing, Section::Pads, Section::Syrinscape],
            Group::Look => &[Section::Program, Section::Graphics, Section::Captions],
            Group::Show => &[Section::Scenes, Section::Switching, Section::Rundown, Section::Macros, Section::Prompter, Section::Comments],
            Group::Output => &[Section::Recording, Section::Streaming, Section::Vertical, Section::Upload, Section::Outputs],
            Group::General => &[Section::General, Section::Control, Section::Shortcuts, Section::Diagnostics],
        }
    }
}

// ---- for ⌘K search (ui/search.rs) ----------------------------------------------------

/// Every setting that has help: its page, its name as the page writes it,
/// and what the help says.
pub fn setting_entries() -> impl Iterator<Item = (Section, &'static str, &'static str)> {
    help::entries().iter().map(|e| (e.page, e.label.as_str(), e.text.as_str()))
}

/// The folded part of its page a setting is drawn in, if it's in one.
pub fn folded_part(page: Section, label: &str) -> Option<&'static str> {
    help::part_of(page, label)
}

/// Light up (and scroll to) a setting's name the next time its page shows it.
pub fn light_setting(page: Section, label: &str) {
    help::find_target(page, label);
}

/// What the pre-show check's tick does (drawn under the status light).
pub fn pre_show_check_help() -> &'static str {
    help::PRE_SHOW_CHECK
}

/// The old window's groups: name, what was in it, and its first page.
pub fn old_groups() -> impl Iterator<Item = (&'static str, &'static str, Section)> {
    Group::ALL.into_iter().map(|g| (g.label(), g.summary(), g.sections()[0]))
}

/// What the old "Find a setting…" box found (a page, and a setting on it),
/// for the test that ⌘K finds all of it.
#[cfg(test)]
pub fn old_find(query: &str, max: usize) -> Vec<(Section, Option<String>)> {
    help::search(query, max).into_iter().map(|h| (h.page, h.label)).collect()
}

/// What the app should do after showing the window this frame.
pub enum SettingsAction {
    None,
    Close,
    /// `base`: the settings `cfg` was edited from, so only what changed
    /// since is applied (anything changed on the desk meanwhile stays).
    Apply { cfg: Config, base: Box<Config> },
    /// Replace every setting at once, as one Undo step: settings imported
    /// as the new show `show`, or (None) reset to defaults. Asked first on
    /// the page.
    Replace { cfg: Box<Config>, show: Option<String> },
    /// Rename or delete a saved show, or save this setup as one.
    Shows(ShowsEdit),
    /// Switch to a saved show (the app asks first, as the show menu does).
    SwitchShow(String),
    /// Turn the virtual camera on or off now.
    VirtualCamera(bool),
    /// Close and measure lip sync.
    MeasureSync,
    /// A page that saves as you go: apply this now (only what changed since
    /// `base`), as one Undo step called `label`.
    Live { cfg: Config, base: Box<Config>, label: String },
    /// The page's ↶ Undo and ↷ Redo (the app's own, as ⌘Z).
    Undo,
    Redo,
    /// Go to another place ("area/tab/section").
    Go(&'static str),
    /// Show (true) or hide the "Which one do I want?" card on Sources ›
    /// Close-ups & PTZ, and remember it.
    CloseupHelp(bool),
    /// Do something on the show now (a media player's next, say).
    Run(crate::control::Action),
    /// Scenes › Scenes › Edit its layout: Show › Edit layout on this scene
    /// (put in preview with Preview on; never taken to air).
    EditLayout(String),
    /// Make a name title that follows who's on air (the desk's one-click
    /// way, with its Undo and its note about names).
    MakeNameTitle,
    /// Load a web graphic's page again (by name).
    ReloadGraphic(String),
    /// Remove my settings and keys, then quit (asked first on the page).
    RemoveMyData,
}

/// What More › Shows asks the app to do with the saved shows.
pub enum ShowsEdit {
    /// From, to.
    Rename(String, String),
    /// Asked first on the page.
    Delete(String),
    /// Save the settings in effect under this name.
    Save(String),
}

/// The question before every setting is replaced.
#[derive(Clone)]
struct ReplaceCheck {
    cfg: Box<Config>,
    /// The file it's from and the new show it becomes; None: a reset.
    import: Option<(String, String)>,
    /// What an imported file would do.
    notes: Vec<String>,
}

/// The question's heading, and what will happen, in plain words. `open`:
/// the show that's open ("" for none); `unnamed`: what a setup that isn't a
/// show is first saved as; `waiting`: changes not applied yet.
fn replace_words(import: Option<&(String, String)>, open: &str, unnamed: Option<&str>, waiting: Option<&str>) -> (String, Vec<String>) {
    let all = "Sources, inputs, scenes, graphics and stream destinations all change at once, and the cameras restart.";
    let (heading, mut lines) = match import {
        Some((file, show)) => (
            format!("Import {file} as a new show?"),
            vec![
                match unnamed {
                    Some(m) if open.is_empty() => format!("It opens as a new show called \"{show}\". This setup isn't a show yet, so Cutaway first saves it as \"{m}\"."),
                    _ if open.is_empty() => "It takes the place of this setup.".into(),
                    _ => format!("It opens as a new show called \"{show}\". Your show \"{open}\" isn't changed: it stays in the list."),
                },
                format!("{all} ↶ Undo goes back to how things are now."),
            ],
        ),
        None => (
            "Reset to defaults?".into(),
            vec![
                if open.is_empty() {
                    "Every setting goes back to how it was the first time. This setup isn't saved as a show: to keep it, save it as one first.".into()
                } else {
                    format!("Every setting goes back to how it was the first time, and you carry on as \"No show\". Your show \"{open}\" isn't changed: it stays in the list.")
                },
                format!("{all} ↶ Undo puts everything back."),
            ],
        ),
    };
    lines.push(format!("{} stay as they are on this computer: the phone remote (on or off, its port and PIN), the MIDI controller and the headphones.", if import.is_some() { "These" } else { "The recordings folder and these" }));
    if let Some(w) = waiting {
        lines.push(format!("Some changes are still waiting for Apply ({w}) and would be left out. To keep them, choose Keep these settings, go to the page with the orange dot, and press Apply there."));
    }
    (heading, lines)
}

/// A graphic as it is on the program now, for the Graphics pages.
#[derive(Clone, Debug, Default)]
pub struct GraphicNow {
    pub name: String,
    pub on: bool,
    pub problem: Option<String>,
    /// A clock's text now.
    pub clock: Option<String>,
    /// A timer that's counting.
    pub running: bool,
}

/// Read-only facts the window shows (engine state, log, ...).
pub struct SettingsContext {
    pub recording: bool,
    pub streaming: bool,
    /// Bytes per second the take in progress writes, once settled (None:
    /// not recording or too early), with the estimate for the settings that
    /// take started with (so it's only quoted for those settings).
    pub disk_rate: Option<(f64, f64)>,
    pub engine_facts: Vec<(String, String)>,
    pub log: Vec<LogLine>,
    pub config_path: Option<PathBuf>,
    /// Where show profiles live (None in demo mode).
    pub profiles_dir: Option<PathBuf>,
    /// Last MIDI message received, for "learn".
    pub midi_last: Option<String>,
    pub midi_connected: Vec<String>,
    /// Remote control server port, while running.
    pub remote_port: Option<u16>,
    pub osc_port: Option<u16>,
    /// Live captions: "listening", or why not (None when off).
    pub captions_status: Option<String>,
    pub vcam_on: bool,
    /// Live level (dB) of each running input's channels, as the
    /// automatic switcher hears them (before processing), by its place in
    /// the settings in effect.
    pub input_levels: Vec<Vec<f32>>,
    /// Each running input's level as its meter on the desk shows it (dB,
    /// the loudest channel; `Engine::input_level`): the one level every
    /// screen shows (numbers audit #4). None while it isn't open.
    pub input_meters: Vec<Option<f32>>,
    /// Whether each running input is ON (heard in the mixes).
    pub input_on: Vec<bool>,
    /// The talkback key as it's set now ("B"), or empty when it has none.
    pub talkback_key: String,
    /// Undo's key as it's set now ("⌘Z"; empty when it has none), for the page's hints.
    pub undo_key: String,
    /// Syrinscape as the desk's connection sees it: what's playing, the
    /// volume, the last problem.
    pub syrin: crate::control::syrinscape::SyrinState,
    /// Pads' sound files longer than a pad plays, and how many minutes of
    /// each it does.
    pub cut_pads: Vec<(PathBuf, usize)>,
    /// The stinger video as loaded.
    pub stinger: Option<crate::engine::stinger::StingerInfo>,
    /// Remote guests: how they reach Cutaway, the links' start, who's on.
    pub guest_reach: crate::net::tunnel::TunnelState,
    pub guest_base: Option<String>,
    pub guest_status: Vec<crate::engine::guests::GuestInfo>,
    /// NDI receivers watching the program (None: not sending).
    pub ndi_watchers: Option<u32>,
    /// The sources on the program right now (by uid).
    pub on_air: Vec<u64>,
    /// The scene on the program right now, by name.
    pub on_air_scene: Option<String>,
    /// What ↶ Undo and ↷ Redo would undo or redo now.
    pub undo: Option<String>,
    pub redo: Option<String>,
    /// Running sources' pictures (by uid), as the multiview shows them.
    pub pictures: Vec<preview::Picture>,
    /// The same pictures as they arrive (by uid), for Check cameras.
    pub slots: Vec<(u64, Arc<crate::engine::FrameSlot>)>,
    /// The program's frame rate as it runs.
    pub show_fps: u32,
    /// Virtual PTZ cameras (by uid), for the shot they're on.
    pub virtual_ptz: Vec<(u64, Arc<crate::engine::ptz::VirtualPtz>)>,
    /// The graphics as they are on the program now.
    pub graphics_now: Vec<GraphicNow>,
    /// Graphics taking turns, by name: whether each is running.
    pub rotations_now: Vec<(String, bool)>,
}

pub use preview::Picture;
pub(crate) use scenes::{new_scene_menu, reset_to_layout_tip, scene_audio_menu, scene_cues_menu, RESET_TO_LAYOUT};

/// Applying would take sources or inputs out of a show that's recording or
/// live: asked first.
struct RemoveCheck {
    names: Vec<String>,
    /// Of those, the ones on the program right now.
    on_air: Vec<String>,
    /// Sources that stay but restart (a changed device, size, delay…).
    restarting: Vec<String>,
    /// Inputs that stay but reopen (a changed device, channels, delay…):
    /// their sound drops out for a moment.
    inputs: Vec<String>,
    /// Of those, the ones recording to a WAV of their own: it ends there.
    wavs: Vec<String>,
    recording: bool,
    streaming: bool,
}

type EncoderLists = (Vec<String>, Vec<String>);

pub struct SettingsUi {
    draft: Config,
    original: Config,
    section: Section,
    video: Vec<DeviceInfo>,
    audio: Vec<DeviceInfo>,
    /// Which refresh of the shared device catalog video/audio/outputs/encoders hold.
    cat_gen: u64,
    /// What this frame already worked out about the draft (live.rs).
    memo: std::cell::RefCell<live::Memo>,
    sel_source: usize,
    sel_audio: usize,
    sel_dest: usize,
    /// Signing in to Google (Record & stream › Upload) and scheduling on
    /// YouTube, while they're under way.
    jobs: std::rc::Rc<std::cell::RefCell<upload::GoogleJobs>>,
    /// Scheduled stream › Take it off YouTube: asking first.
    confirm_event_delete: bool,
    show_keys: HashSet<usize>,
    encoders: Arc<Mutex<Option<EncoderLists>>>,
    confirm_discard: bool,
    /// Diagnostics › Remove my settings and keys: asking first.
    confirm_forget: bool,
    confirm_remove: Option<RemoveCheck>,
    message: Option<(String, bool)>,
    /// The settings an Apply failed for: its error shows until they change.
    failed: Option<Box<Config>>,
    outputs: Vec<DeviceInfo>,
    sel_graphic: usize,
    /// A graphic was picked here (or asked for): a remembered one doesn't
    /// replace it.
    graphic_picked: bool,
    /// Which graphics a Graphics tab shows.
    gview: GraphicsView,
    profile_name: String,
    /// The show being renamed, and its new name so far.
    renaming: Option<(String, String)>,
    /// The show waiting for "Delete for good".
    deleting: Option<String>,
    /// The show (by name) being asked about before it's replaced.
    replacing: Option<String>,
    ndi_found: Arc<Mutex<Option<Result<Vec<String>, String>>>>,
    capture: capture_picker::CapturePicker,
    vcam_job: Arc<Mutex<Option<Result<String, String>>>>,
    vcam_busy: bool,
    learning: Option<usize>,
    /// The key or MIDI pad whose command is being typed (its table and row).
    typing_command: Option<(&'static str, usize)>,
    /// A shortcut waiting for its key.
    key_capture: Option<shortcuts::KeyCapture>,
    /// A menu or list was open as this frame began: Esc closes that, and
    /// isn't for the page. (By the time the page is drawn, one in the bar
    /// at the top has closed already.)
    pub menu_open: std::cell::Cell<bool>,
    /// Speech recognition languages (asked for once).
    languages: Option<Vec<(String, String)>>,
    /// What happened when the Stream Deck plugin was opened.
    plugin_note: Option<String>,
    /// The problem report just saved from Diagnostics, to email.
    report_saved: Option<PathBuf>,
    pending: Option<SettingsAction>,
    previews: std::collections::HashMap<String, (u64, egui::TextureHandle, (u32, u32))>,
    /// The logo in the graphics preview (and which graphic it is).
    logo_shown: Option<(usize, std::sync::Arc<image::RgbaImage>)>,
    /// Syrinscape: a connection for testing and browsing, what was opened.
    syrin: Option<crate::control::syrinscape::Syrinscape>,
    syrin_tested: bool,
    syrin_link: String,
    syrin_soundset: Option<String>,
    sel_segment: usize,
    sel_macro: usize,
    /// Scenes › Scenes: the scene picked, its new name being typed, and
    /// the scene waiting for "Delete".
    sel_scene: usize,
    scene_rename: Option<(usize, String)>,
    /// A new source's name being typed: (its index, its name before), so
    /// what refers to it follows once the new name is done, not at each
    /// keystroke (which could pass through another source's name).
    source_rename: Option<(usize, String)>,
    /// Why the last source rename was undone.
    source_rename_note: Option<String>,
    confirm_scene_delete: Option<usize>,
    /// The source (its place in the list) Remove is asking about, on a
    /// Sources tab: asked only when a scene or a close-up uses it.
    confirm_source_remove: Option<usize>,
    /// Apps that can be listened to (for "Sound from an app").
    apps: Option<Vec<String>>,
    /// Installing the Resolve script: what happened.
    resolve_note: Option<(String, bool)>,
    /// The LUT picked for a source, checked: (file, description or problem).
    lut_check: Option<(PathBuf, Result<String, String>)>,
    /// Sources › All sources › Check cameras, while it's open.
    camcheck: Option<camcheck::CamCheck>,
    /// Check cameras was asked for from elsewhere (the status light, the
    /// guide): it opens when Sources › All sources is next drawn.
    camcheck_wanted: bool,
    /// The virtual PTZ preset picked in the picture: (source, preset).
    sel_preset: Option<(usize, usize)>,
    /// The bottom bar's height, as last drawn.
    bar_h: f32,
    /// When a page that saves as you go last applied a change.
    last_live: Option<std::time::Instant>,
    /// Which part of the sources a Sources tab shows.
    view: SourcesView,
    /// A source was picked here (or asked for): a remembered one doesn't
    /// replace it.
    sel_picked: bool,
    /// The same for the input on Sound › Inputs.
    sel_audio_picked: bool,
    /// Which part of the mixing settings shows.
    mix_view: MixView,
    /// Which part of the switching settings shows (the Scenes tab it's on).
    switch_view: SwitchView,
    /// Syrinscape's volume on its page, while it's being set.
    syrin_volume: Option<f64>,
    /// The page as it was when it was opened (for "Undo changes on this page").
    page_start: Option<(Section, Config)>,
    /// What the next change saved is called in Undo, when it isn't the usual.
    next_label: Option<String>,
    /// The part of a page its section shows (More › Remote control's Phone remote,
    /// Stream Deck, OSC and MIDI; More › Shows, and More › App's General).
    part_only: Option<&'static str>,
    /// Replacing every setting (importing them, resetting them), waiting
    /// for a yes: the settings, the Undo step's name, the question.
    /// Settings to put in place once asked: the settings, the button, the
    /// question, and what's worth knowing about them first.
    confirm_replace: Option<ReplaceCheck>,
    /// What a setup that isn't a show yet is saved as before an import.
    unnamed: Option<String>,
    /// More › App › Diagnostics › Test encoders: what was found, while it looks.
    encoder_test: Arc<Mutex<Option<Vec<String>>>>,
    encoder_testing: bool,
    /// The remembered segment and macro were picked (once).
    tools_picked: bool,
}

const RESOLUTIONS: &[(u32, u32, &str)] = &[
    (1280, 720, "1280×720 (720p)"),
    (1920, 1080, "1920×1080 (1080p)"),
    (2560, 1440, "2560×1440 (1440p)"),
    (3840, 2160, "3840×2160 (4K UHD)"),
    (1080, 1920, "1080×1920 (vertical)"),
    (1080, 1080, "1080×1080 (square)"),
];
const RATES: &[u32] = &[24, 25, 30, 50, 60];

/// An input's level, over the fader's range (−60 to +12 dB, as MIDI and
/// the `gain` command use: numbers audit #2). It takes only a change made
/// on it: just drawing it never rounds or clamps the level, which isn't a
/// change of yours and mustn't be saved. Dragging moves in 0.5 dB steps;
/// the box takes any value.
fn gain_slider(ui: &mut egui::Ui, gain_db: &mut f64) -> egui::Response {
    let mut g = *gain_db as f32;
    let r = ui
        .horizontal(|ui| {
            let s = ui.add(egui::Slider::new(&mut g, -60.0..=12.0).show_value(false).step_by(0.5).clamping(egui::SliderClamping::Never));
            let mut v = g;
            let d = ui.add(egui::DragValue::new(&mut v).range(-60.0..=12.0).clamp_existing_to_range(false).speed(0.1).fixed_decimals(1).suffix(" dB"));
            if d.changed() {
                g = v;
            }
            let r = s.union(d);
            if r.double_clicked() {
                g = 0.0;
            }
            r
        })
        .inner;
    if (r.changed() || r.double_clicked()) && (g as f64 - *gain_db).abs() > 1e-6 && (r.dragged() || r.clicked() || r.has_focus() || r.double_clicked()) {
        *gain_db = g as f64;
    }
    r.on_hover_text("Double-click for 0 dB")
}

impl SettingsUi {
    pub fn new(cfg: Config) -> Self {
        let mut ui = SettingsUi {
            draft: cfg.clone(),
            original: cfg,
            section: Section::Sources,
            video: Vec::new(),
            audio: Vec::new(),
            cat_gen: 0,
            memo: Default::default(),
            sel_source: 0,
            sel_audio: 0,
            sel_dest: 0,
            jobs: Default::default(),
            confirm_event_delete: false,
            show_keys: HashSet::new(),
            encoders: Arc::new(Mutex::new(None)),
            confirm_discard: false,
            confirm_forget: false,
            confirm_remove: None,
            message: None,
            failed: None,
            outputs: Vec::new(),
            sel_graphic: 0,
            graphic_picked: false,
            gview: GraphicsView::Titles,
            profile_name: String::new(),
            renaming: None,
            deleting: None,
            replacing: None,
            ndi_found: Arc::new(Mutex::new(None)),
            capture: capture_picker::CapturePicker::new(),
            vcam_job: Arc::new(Mutex::new(None)),
            vcam_busy: false,
            learning: None,
            typing_command: None,
            key_capture: None,
            menu_open: Default::default(),
            languages: None,
            plugin_note: None,
            report_saved: None,
            pending: None,
            previews: Default::default(),
            logo_shown: None,
            syrin: None,
            syrin_tested: false,
            syrin_link: String::new(),
            syrin_soundset: None,
            sel_segment: 0,
            sel_macro: 0,
            sel_scene: 0,
            scene_rename: None,
            source_rename: None,
            source_rename_note: None,
            confirm_scene_delete: None,
            confirm_source_remove: None,
            apps: None,
            resolve_note: None,
            lut_check: None,
            camcheck: None,
            camcheck_wanted: false,
            sel_preset: None,
            bar_h: 48.0,
            last_live: None,
            view: SourcesView::Cameras,
            sel_picked: false,
            sel_audio_picked: false,
            mix_view: MixView::Mixer,
            switch_view: SwitchView::Switching,
            syrin_volume: None,
            page_start: None,
            next_label: None,
            part_only: None,
            confirm_replace: None,
            unnamed: None,
            encoder_test: Arc::new(Mutex::new(None)),
            encoder_testing: false,
            tools_picked: false,
        };
        ui.sync_catalog(true);
        picks::reset();
        ui
    }

    /// Copy the shared device list when a newer one is ready (it is filled in the
    /// background, so this never waits and a page never freezes on a camera).
    fn sync_catalog(&mut self, opening: bool) {
        // (Opening Settings may start a fresh look if the last is old; a page already open doesn't.)
        let c = if opening { devices::catalog() } else { devices::catalog_now() };
        if c.generation != self.cat_gen {
            self.cat_gen = c.generation;
            self.video = c.video.clone();
            self.audio = c.audio.clone();
            self.outputs = c.outputs.clone();
            *self.encoders.lock_ok() = Some((c.h264.clone(), c.h265.clone()));
        }
    }

    pub fn section(&self) -> Section {
        self.section
    }

    pub fn open_at(mut self, section: Section) -> Self {
        self.section = section;
        self
    }

    /// Open with source `i` split into `n` close-ups, ready to frame.
    pub fn with_split(mut self, i: usize, n: usize) -> Self {
        self.split_source(i, n);
        self
    }

    /// Show this source on the Video sources page.
    pub fn select_source(mut self, i: usize) -> Self {
        self.sel_source = i;
        self.sel_picked = true;
        self
    }

    /// The source picked on the Sources pages, by name (remembered on this
    /// computer: forensics settings #2).
    pub fn source_name(&self) -> Option<String> {
        self.draft.sources.get(self.sel_source).map(|s| s.name.clone())
    }

    /// Pick the source remembered from last time, unless one was picked
    /// already. By name, never by place (a reorder would point elsewhere);
    /// gone: the first.
    pub fn restore_source(&mut self, name: &str) {
        if !self.sel_picked {
            self.sel_picked = true;
            if let Some(i) = self.draft.sources.iter().position(|s| s.name == name) {
                self.sel_source = i;
            }
        }
    }

    /// Which graphics the page shows (the Graphics area's tab).
    pub fn set_graphics_view(&mut self, v: GraphicsView) {
        self.gview = v;
    }

    /// The graphic picked on the Graphics pages, by name (remembered on
    /// this computer, so going back lands on it).
    pub fn graphic_name(&self) -> Option<String> {
        self.draft.graphics.get(self.sel_graphic).map(|g| g.name.clone())
    }

    /// Pick the graphic remembered from last time, unless one was picked
    /// already. By name; gone: the first.
    pub fn restore_graphic(&mut self, name: &str) {
        if !self.graphic_picked {
            self.pick_graphic(name);
        }
    }

    /// Show this graphic (by name) on the Graphics pages.
    pub fn pick_graphic(&mut self, name: &str) {
        self.graphic_picked = true;
        if let Some(i) = self.draft.graphics.iter().position(|g| g.name.eq_ignore_ascii_case(name)) {
            self.sel_graphic = i;
        }
    }

    /// The rundown segment and the macro picked on More › Show tools, by
    /// name (remembered on this computer, as the source is).
    pub fn tool_picks(&self) -> (Option<String>, Option<String>) {
        (self.draft.rundown.segments.get(self.sel_segment).map(|s| s.name.clone()), self.draft.macros.get(self.sel_macro).map(|m| m.name.clone()))
    }

    /// Pick the segment and macro remembered from last time, once. By
    /// name; gone: the first.
    pub fn restore_tool_picks(&mut self, segment: Option<&str>, mac: Option<&str>) {
        if self.tools_picked {
            return;
        }
        self.tools_picked = true;
        if let Some(i) = segment.and_then(|n| self.draft.rundown.segments.iter().position(|s| s.name == n)) {
            self.sel_segment = i;
        }
        if let Some(i) = mac.and_then(|n| self.draft.macros.iter().position(|m| m.name == n)) {
            self.sel_macro = i;
        }
    }

    /// The input picked on Sound › Inputs, by name (remembered on this
    /// computer, as the source is).
    pub fn input_name(&self) -> Option<String> {
        self.draft.audio.get(self.sel_audio).map(|a| a.name.clone())
    }

    /// Pick the input remembered from last time, once (by name; gone: the first).
    pub fn restore_input(&mut self, name: &str) {
        if !self.sel_audio_picked {
            self.sel_audio_picked = true;
            if let Some(i) = self.draft.audio.iter().position(|a| a.name == name) {
                self.sel_audio = i;
            }
        }
    }

    /// Which part of the mixing settings the page shows (Sound › Mixer, or
    /// Headphones & talkback).
    pub fn set_mix_view(&mut self, v: MixView) {
        self.mix_view = v;
    }

    /// Which part of the switching settings the page shows (Scenes ›
    /// Switching or Auto-switching).
    pub fn set_switch_view(&mut self, v: SwitchView) {
        self.switch_view = v;
    }

    /// Which part of the sources the page shows (the Sources area's tab).
    /// The part of More › Remote control or More › App's General page its
    /// section shows ("remote", "streamdeck", "osc"; "shows"), or all.
    /// Open Check cameras the next time Sources › All sources is drawn, as
    /// its button there does (the status light's Checks, the guide).
    pub fn want_camcheck(&mut self) {
        self.camcheck_wanted = true;
    }

    pub fn set_part_only(&mut self, part: Option<&'static str>) {
        self.part_only = part;
    }

    pub fn set_sources_view(&mut self, v: SourcesView) {
        self.view = v;
    }

    /// A camera renamed elsewhere (People & names): what's being edited
    /// here that names it follows, so nothing points at the old name.
    pub fn follow_rename(&mut self, uid: u64, old: &str, new: &str) {
        self.forget_derived();
        for s in &mut self.draft.sources {
            if s.uid == uid && uid != 0 {
                s.name = new.to_string();
            }
            if s.framed_from().is_some_and(|f| f.trim().eq_ignore_ascii_case(old.trim())) {
                s.device = format!("frame:{new}");
            }
            if s.virtual_ptz_of().is_some_and(|f| f.trim().eq_ignore_ascii_case(old.trim())) {
                s.device = format!("vptz:{new}");
            }
        }
    }

    /// Scenes › Scenes with this scene picked, and asking whether to remove it (for the UI self-test).
    pub fn select_scene(mut self, i: usize, confirm_delete: bool) -> Self {
        self.sel_scene = i;
        self.confirm_scene_delete = confirm_delete.then_some(i);
        self
    }

    /// Change the settings being edited, as the page would (for the UI self-test).
    pub fn edit_draft(&mut self, f: impl FnOnce(&mut Config)) {
        self.forget_derived();
        f(&mut self.draft);
    }

    /// The settings as they are being edited (for the UI self-test).
    pub fn draft_config(&self) -> Config {
        self.draft.clone()
    }

    /// Changes not applied yet (on a page that saves as you go, only those
    /// held back for its Apply: the rest is applied by itself).
    pub fn dirty(&self) -> bool {
        self.unapplied()
    }

    /// Called by the app after it tried to apply (`now`: the settings in
    /// effect).
    pub fn applied(&mut self, result: Result<(), String>, now: &Config) {
        self.forget_derived();
        match result {
            Ok(()) => {
                // New sources and inputs got their identities: keep them, so
                // applying again finds them rather than opening them anew.
                if self.draft.sources.len() == now.sources.len() {
                    for (d, n) in self.draft.sources.iter_mut().zip(&now.sources) {
                        d.uid = n.uid;
                    }
                }
                if self.draft.audio.len() == now.audio.len() {
                    for (d, n) in self.draft.audio.iter_mut().zip(&now.audio) {
                        d.uid = n.uid;
                    }
                }
                // (The lists differ when something was added meanwhile
                // outside Settings: new ones are found by name instead.)
                for d in 0..self.draft.sources.len() {
                    if self.draft.sources[d].uid == 0 {
                        let name = &self.draft.sources[d].name;
                        if let Some(n) = now.sources.iter().find(|n| &n.name == name && self.draft.sources.iter().all(|o| o.uid != n.uid)) {
                            self.draft.sources[d].uid = n.uid;
                        }
                    }
                }
                for d in 0..self.draft.audio.len() {
                    if self.draft.audio[d].uid == 0 {
                        let name = &self.draft.audio[d].name;
                        if let Some(n) = now.audio.iter().find(|n| &n.name == name && self.draft.audio.iter().all(|o| o.uid != n.uid)) {
                            self.draft.audio[d].uid = n.uid;
                        }
                    }
                }
                self.original = self.draft.clone();
                self.message = Some(("Saved".into(), false));
                self.failed = None;
            }
            Err(e) => {
                self.message = Some((e, true));
                self.failed = Some(Box::new(self.draft.clone()));
            }
        }
    }

    /// The settings as a page inside the main window (a rail area), not a
    /// window of its own: the rail and the top bar's tabs stand in for the
    /// sidebar and tabs, so this draws the page and the bottom bar under it.
    /// (Finding a setting is ⌘K search, ui/search.rs.) Esc (not while
    /// typing) asks to close, as ✕ did.
    pub fn show_page(&mut self, ui: &mut egui::Ui, info: &SettingsContext) -> SettingsAction {
        let ctx = ui.ctx().clone();
        self.sync_catalog(false);
        if devices::catalog_busy() {
            // (Pick up the new list as soon as the background look is done.)
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        let normal = ctx.global_style();
        let mut larger = page_style(&ctx, &normal);
        ui.set_style(larger.clone());
        // (Lists that drop down take the window's style, not the page's.)
        larger.spacing.scroll = always_shown_bar();
        ctx.set_global_style(larger);
        let typing = ctx.memory(|m| m.focused().is_some());
        let esc = self.key_capture.is_none() && !typing && !self.menu_open.get() && !egui::Popup::is_any_open(&ctx) && ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut action = SettingsAction::None;
        let size = ui.available_size();
        let body_h = (size.y - self.bar_h).max(120.0);
        ui.allocate_ui_with_layout(vec2(size.x, body_h), Layout::top_down(Align::Min), |ui| {
            ui.set_min_height(body_h);
            egui::ScrollArea::vertical().id_salt(self.section).max_height(body_h).auto_shrink([false, false]).show(ui, |ui| self.page(ui, info));
        });
        // (The page may have edited the draft.)
        self.forget_derived();
        let top = ui.cursor().top();
        ui.separator();
        // (As wide as the window, not the page: a page that's too wide for the
        // window can't take Apply out of it.)
        let bar = egui::Rect::from_min_size(ui.cursor().min, vec2(size.x, ui.available_height().max(1.0)));
        if let Some(a) = ui.scope_builder(egui::UiBuilder::new().max_rect(bar), |ui| self.live_bar(ui, info)).inner {
            action = a;
        }
        if matches!(action, SettingsAction::None) {
            if let Some(a) = self.live_step(&ctx) {
                action = a;
            }
        }
        self.bar_h = ui.min_rect().bottom() - top + ui.spacing().item_spacing.y;
        if let Some(a) = self.after(&ctx, esc) {
            action = a;
        }
        self.forget_derived();
        ctx.set_global_style(normal);
        action
    }

    /// Asked to leave the page (for Show): closes now when nothing's
    /// changed, or asks "Discard your changes?" first (true: closed).
    pub fn leave(&mut self) -> bool {
        if self.dirty() {
            self.confirm_discard = true;
            false
        } else {
            true
        }
    }

    /// Waiting for an answer or a key: the show's keys stay off meanwhile.
    pub fn busy(&self) -> bool {
        self.key_capture.is_some() || self.confirm_discard || self.confirm_forget || self.confirm_event_delete || self.confirm_replace.is_some() || self.confirm_remove.is_some()
    }

    /// Open one of the page's folded parts (by the id it's drawn with).
    pub fn unfold(&self, part: &str) {
        help::open_part(part);
    }

    /// Go to another page, keeping every change made so far.
    pub fn go_to(&mut self, section: Section) {
        // (A file window still open was for the page it was opened on.)
        if section != self.section {
            picks::reset();
        }
        self.section = section;
    }

    /// The page itself (its settings, top to bottom).
    fn page(&mut self, ui: &mut egui::Ui, info: &SettingsContext) {
        ui.add_space(4.0);
        note_page_width(ui);
        if narrow_page() {
            // (The scroll bar has a place of its own: words go right to the edge here.)
            ui.set_max_width(ui.available_width() - 8.0);
        }
        help::set_page(Some(self.section));
        match self.section {
            Section::General => self.general(ui, info),
            Section::Sources => self.sources(ui, info),
            Section::Audio => self.audio_inputs(ui, info),
            Section::Mixing => self.mixing(ui, info),
            Section::Pads => self.pads(ui, info),
            Section::Syrinscape => self.syrinscape(ui, info),
            Section::Program => self.program(ui),
            Section::Switching => self.switching(ui, info),
            Section::Graphics => self.graphics(ui, info),
            Section::Rundown => self.rundown(ui),
            Section::Scenes => self.scenes(ui, info),
            Section::Macros => self.macros(ui),
            Section::Prompter => self.prompter(ui),
            Section::Comments => self.comments(ui),
            Section::Guests => self.guests(ui, info),
            Section::Captions => self.captions(ui, info),
            Section::Recording => self.recording(ui, info),
            Section::Streaming => self.streaming(ui, info),
            Section::Vertical => self.vertical(ui),
            Section::Upload => self.upload(ui),
            Section::Outputs => self.outputs(ui, info),
            Section::Control => self.control(ui, info),
            Section::Shortcuts => self.shortcuts(ui),
            Section::Diagnostics => self.diagnostics(ui, info),
        }
        help::set_page(None);
        ui.add_space(12.0);
        // (What's drawn after it, like a dialog, has a width of its own.)
        PAGE_W.set(1000.0);
    }

    /// After the page: what it asked for, the "are you sure?" boxes, and
    /// closing (`close`: asked to close, by Esc or leaving the page).
    fn after(&mut self, ctx: &egui::Context, close: bool) -> Option<SettingsAction> {
        let mut action = None;
        // (Esc that answers a question here closes only the question.)
        let close = close && !self.busy();
        if let Some(a) = self.pending.take() {
            action = Some(a);
        }
        if let Some(a) = self.confirm_remove_window(ctx) {
            action = Some(a);
        }
        if let Some(a) = self.confirm_replace_window(ctx) {
            action = Some(a);
        }
        self.confirm_event_delete_window(ctx);
        if close {
            if self.dirty() {
                self.confirm_discard = true;
            } else {
                action = Some(SettingsAction::Close);
            }
        }
        if self.confirm_discard {
            let r = egui::Modal::new(egui::Id::unique("discard_settings")).show(ctx, |ui| {
                ui.set_width(340.0);
                ui.heading("Discard your changes?");
                match self.live_problem() {
                    Some(problem) => {
                        ui.label(RichText::new(format!("⚠ {problem}")).color(AMBER()));
                        ui.label("Until that's fixed, changes made since then aren't saved either. Keep editing to fix it, or discard them.");
                    }
                    None => {
                        ui.label("Some changes here wait for Apply because they open, close or restart sources. Everything else is already saved.");
                    }
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Discard").clicked() {
                        action = Some(SettingsAction::Close);
                        self.confirm_discard = false;
                    }
                    if ui.button("Keep editing").clicked() {
                        self.confirm_discard = false;
                    }
                });
            });
            if r.should_close() {
                self.confirm_discard = false;
            }
        }
        if self.confirm_forget {
            let mut done = false;
            let r = egui::Modal::new(egui::Id::unique("remove_my_data")).show(ctx, |ui| {
                ui.set_width(460.0);
                ui.heading("Remove your settings and keys from this computer?");
                ui.label("Cutaway closes, then removes:");
                for line in [
                    "your settings and every saved show",
                    if cfg!(windows) { "stream keys, passwords and sign-ins saved in Credential Manager" } else { "stream keys, passwords and sign-ins saved in the Keychain" },
                    "the log, the window's place and the list of uploads still to go",
                    "Cutaway's own copy of the guest link helper (cloudflared)",
                ] {
                    ui.label(format!("• {line}"));
                }
                ui.add_space(4.0);
                ui.label(RichText::new("Your recordings stay where they are, and so does Cutaway itself. To keep your settings, export them first (More › Shows). This can't be undone.").color(TEXT_DIM()));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("Remove and quit").color(ERROR())).clicked() {
                        action = Some(SettingsAction::RemoveMyData);
                        done = true;
                    }
                    if ui.button("Cancel").clicked() {
                        done = true;
                    }
                });
            });
            if done || r.should_close() {
                self.confirm_forget = false;
            }
        }
        action
    }

    fn confirm_replace_window(&mut self, ctx: &egui::Context) -> Option<SettingsAction> {
        let ReplaceCheck { cfg, import, notes } = self.confirm_replace.clone()?;
        let mut action = None;
        let mut done = false;
        let waiting = self.waiting_for_apply();
        let r = egui::Modal::new(egui::Id::unique("replace_settings")).show(ctx, |ui| {
            ui.set_width(440.0);
            let (heading, lines) = replace_words(import.as_ref(), self.original.ui.profile.trim(), self.unnamed.as_deref(), waiting.as_deref());
            ui.heading(heading);
            for l in lines {
                ui.add_space(4.0);
                ui.label(l);
            }
            if !notes.is_empty() {
                ui.add_space(6.0);
                ui.label(RichText::new("What these settings do:").strong());
                // (In a low window the list scrolls sooner, so the buttons stay in it.)
                let most = (ctx.content_rect().height() - 420.0).clamp(60.0, 180.0);
                egui::ScrollArea::vertical().max_height(most).show(ui, |ui| {
                    for n in &notes {
                        ui.label(format!("• {n}"));
                    }
                });
                ui.label(RichText::new("Stream keys and passwords aren't brought in: type yours again where needed.").color(TEXT_DIM()));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                // (Red only for a reset: an import leaves every show as it was.)
                let button = if import.is_some() {
                    egui::Button::new(RichText::new("Import as a new show").color(Color32::WHITE)).fill(ACCENT_FILL())
                } else {
                    egui::Button::new(RichText::new("Reset to defaults").color(ERROR()))
                };
                if ui.add(button).clicked() {
                    action = Some(SettingsAction::Replace { cfg, show: import.map(|(_, show)| show) });
                    done = true;
                }
                if ui.button("Keep these settings").clicked() {
                    done = true;
                }
            });
        });
        if done || r.should_close() {
            self.confirm_replace = None;
        }
        action
    }

    /// Ask before the settings in `path` become a new show, named after the
    /// file.
    pub fn ask_import(&mut self, path: &std::path::Path, shows: Option<&std::path::Path>) {
        match Config::load_import(path) {
            Ok((cfg, notes)) => {
                let part = |p: Option<&std::ffi::OsStr>| p.map(|n| n.to_string_lossy().trim().to_string()).unwrap_or_default();
                let base = Some(part(path.file_stem())).filter(|n| !n.is_empty()).unwrap_or_else(|| "Imported show".into());
                let (unnamed, show) = shows.map_or((None, base.clone()), |d| crate::control::profiles::import_names(d, &base, &self.original.ui.profile));
                self.unnamed = unnamed;
                self.confirm_replace = Some(ReplaceCheck { cfg: Box::new(cfg), import: Some((part(path.file_name()), show)), notes });
            }
            Err(e) => self.message = Some((format!("Couldn't import: {e:#}"), true)),
        }
    }

    /// Apply the draft, unless that takes sources or inputs out of a show
    /// that's recording or live, or restarts one: then ask first.
    fn apply(&mut self, info: &SettingsContext) -> SettingsAction {
        // A scene's (or source's) name still being typed counts.
        self.commit_scene_rename();
        self.commit_source_rename();
        if info.recording || info.streaming {
            let (names, on_air) = self.leaving(&info.on_air);
            let restarting = self.restarting();
            let (inputs, wavs) = self.reopening_inputs();
            if !names.is_empty() || !restarting.is_empty() || !inputs.is_empty() {
                self.confirm_remove = Some(RemoveCheck { names, on_air, restarting, inputs, wavs, recording: info.recording, streaming: info.streaming });
                return SettingsAction::None;
            }
        }
        SettingsAction::Apply { cfg: self.draft.clone(), base: Box::new(self.original.clone()) }
    }

    /// The sources that stay but reopen when applied (what the engine's
    /// `apply_lineup` remakes), close-ups following their wide camera.
    fn restarting(&self) -> Vec<String> {
        use crate::config::source_key;
        let (old, new) = (self.original.with_framed_rates(), self.draft.with_framed_rates());
        let mut names: Vec<String> = new
            .sources
            .iter()
            .filter(|s| s.uid != 0 && old.sources.iter().find(|o| o.uid == s.uid).is_some_and(|o| source_key(o) != source_key(s)))
            .map(|s| s.name.clone())
            .collect();
        loop {
            let more: Vec<String> = new
                .sources
                .iter()
                .filter(|s| s.uid != 0 && old.sources.iter().any(|o| o.uid == s.uid) && !names.iter().any(|n| n.eq_ignore_ascii_case(&s.name)))
                .filter(|s| s.cut_from().is_some_and(|from| names.iter().any(|n| n.trim().eq_ignore_ascii_case(from.trim()))))
                .map(|s| s.name.clone())
                .collect();
            if more.is_empty() {
                break;
            }
            names.extend(more);
        }
        names
    }

    /// The inputs that stay but reopen when applied (review D7), and those of
    /// them recording to a WAV of their own (it ends there).
    fn reopening_inputs(&self) -> (Vec<String>, Vec<String>) {
        use crate::config::audio_key;
        let (mut inputs, mut wavs) = (Vec::new(), Vec::new());
        for a in self.draft.audio.iter().filter(|a| a.uid != 0) {
            if let Some(o) = self.original.audio.iter().find(|o| o.uid == a.uid && audio_key(o) != audio_key(a)) {
                inputs.push(a.name.clone());
                if o.record {
                    wavs.push(a.name.clone());
                }
            }
        }
        (inputs, wavs)
    }

    /// The sources and inputs applying would remove, and which of them are
    /// on the program now.
    fn leaving(&self, on_air: &[u64]) -> (Vec<String>, Vec<String>) {
        let video: HashSet<u64> = self.draft.sources.iter().map(|s| s.uid).collect();
        let audio: HashSet<u64> = self.draft.audio.iter().map(|a| a.uid).collect();
        let gone_video: Vec<&SourceConfig> = self.original.sources.iter().filter(|s| s.uid != 0 && !video.contains(&s.uid)).collect();
        let mut names: Vec<String> = gone_video.iter().map(|s| s.name.clone()).collect();
        for a in self.original.audio.iter().filter(|a| a.uid != 0 && !audio.contains(&a.uid)) {
            // (A guest spot's input shares its source's name.)
            if !names.iter().any(|n| n.eq_ignore_ascii_case(&a.name)) {
                names.push(a.name.clone());
            }
        }
        let live = gone_video.iter().filter(|s| on_air.contains(&s.uid)).map(|s| s.name.clone()).collect();
        (names, live)
    }

    fn confirm_remove_window(&mut self, ctx: &egui::Context) -> Option<SettingsAction> {
        let check = self.confirm_remove.as_ref()?;
        let mut action = None;
        let mut done = false;
        let what = match (check.recording, check.streaming) {
            (true, true) => "recording and live",
            (true, false) => "recording",
            _ => "live",
        };
        let r = egui::Modal::new(egui::Id::unique("confirm_remove_sources")).show(ctx, |ui| {
            ui.set_width(420.0);
            let one = check.names.len() == 1;
            if check.names.is_empty() && check.restarting.is_empty() {
                let one = check.inputs.len() == 1;
                ui.heading(format!("Reopen {} while {what}?", if one { "this input" } else { "these inputs" }));
                ui.add_space(4.0);
            } else if check.names.is_empty() {
                let one = check.restarting.len() == 1;
                ui.heading(format!("Restart {} while {what}?", if one { "this source" } else { "these sources" }));
                ui.add_space(4.0);
                ui.label(format!("{} {} for a moment as soon as you apply, to take the new settings. On air, {} last picture stays up until {} back, for up to ten seconds.", list_names(&check.restarting), if one { "restarts" } else { "restart" }, if one { "its" } else { "their" }, if one { "it's" } else { "they're" }));
                if check.recording {
                    ui.label(if one {
                        "Its own file ends there and a new one starts straight away; the program keeps recording."
                    } else {
                        "Their own files end there and new ones start straight away; the program keeps recording."
                    });
                }
            } else {
                ui.heading(format!("Remove {} while {what}?", if one { "this" } else { "these" }));
                ui.add_space(4.0);
                ui.label(format!("{} {} the show as soon as you apply.", list_names(&check.names), if one { "leaves" } else { "leave" }));
                if check.recording {
                    ui.label(if one { "Its recording ends there; everything else keeps recording." } else { "Their recordings end there; everything else keeps recording." });
                }
                if !check.restarting.is_empty() {
                    ui.label(format!("{} also {} for a moment.", list_names(&check.restarting), if check.restarting.len() == 1 { "restarts" } else { "restart" }));
                }
            }
            if !check.inputs.is_empty() {
                let one = check.inputs.len() == 1;
                ui.label(format!(
                    "{} {} for a moment as soon as you apply: {} sound drops out of the {} for about a second.",
                    list_names(&check.inputs),
                    if one { "reopens" } else { "reopen" },
                    if one { "its" } else { "their" },
                    if check.recording { "recording" } else { "stream" }
                ));
                if let Some(text) = wav_ends(&check.inputs, &check.wavs).filter(|_| check.recording) {
                    ui.label(text);
                }
            }
            if !check.on_air.is_empty() {
                ui.add_space(4.0);
                let on = list_names(&check.on_air);
                let (is, its) = if check.on_air.len() == 1 { ("is", "its") } else { ("are", "their") };
                ui.label(RichText::new(format!("⚠ {on} {is} on the program right now: take another scene first. Otherwise {its} part of the picture goes empty, or, if nothing else is in the scene, the program cuts to the first scene that shows something.")).color(AMBER()));
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let go = if !check.names.is_empty() {
                    "Remove and apply"
                } else if check.restarting.is_empty() {
                    "Reopen and apply"
                } else {
                    "Restart and apply"
                };
                if ui.button(RichText::new(go).color(ERROR())).clicked() {
                    action = Some(SettingsAction::Apply { cfg: self.draft.clone(), base: Box::new(self.original.clone()) });
                    done = true;
                }
                if ui.button("Keep editing").clicked() {
                    done = true;
                }
            });
        });
        if done || r.should_close() {
            self.confirm_remove = None;
        }
        action
    }

    /// Changes not applied yet on this page (held for its Apply).
    pub fn section_dirty(&self, s: Section) -> bool {
        self.held(s)
    }

    // ---- General ------------------------------------------------------------------

    /// More › App › General (the app's own settings), or More › Shows
    /// (`part_only` "shows": saved shows, and the settings file).
    fn general(&mut self, ui: &mut egui::Ui, info: &SettingsContext) {
        if self.part_only == Some("shows") {
            self.shows(ui, info);
            ui.add_space(14.0);
            self.settings_file(ui, info);
            return;
        }
        title(ui, "General", "Times of day, the size and appearance of the window, how sharp its monitors are, and updates.");
        egui::Grid::new("general").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
            label(ui, "Interface size");
            ui.vertical(|ui| {
                ui.add(percent(&mut self.draft.ui.scale, 0.75..=2.0, "").step_by(0.05));
                // (Drawn at less than what's asked for: say so, and why.)
                let most = crate::ui::most_zoom(ui.ctx().content_rect().size() * ui.ctx().zoom_factor());
                if self.draft.ui.scale > most + 0.005 {
                    ui.label(RichText::new(format!("This window has room for {:.0}%. Make the window bigger to get {:.0}%.", (most * 100.0).floor(), self.draft.ui.scale * 100.0)).size(TEXT_BODY).color(TEXT_DIM()));
                }
            });
            ui.end_row();
            label(ui, "Appearance");
            // (On two rows where the page is narrow, so none is cut.)
            row(ui, |ui| {
                for look in crate::config::Look::ALL {
                    ui.selectable_value(&mut self.draft.ui.look, look, look.label());
                }
            });
            ui.end_row();
            // How the app's own monitors are drawn (saved with the show's
            // program settings, as before; they wait for Apply, as there).
            let p = &mut self.draft.program;
            label(ui, "Program monitor quality");
            ui.add(egui::Slider::new(&mut p.preview_width, 480..=1920).step_by(32.0).suffix(" px wide"));
            ui.end_row();
            label(ui, "Multiview quality");
            ui.add(egui::Slider::new(&mut p.multiview_width, 160..=960).step_by(32.0).suffix(" px wide"));
            ui.end_row();
            label(ui, "Updates");
            ui.vertical(|ui| {
                ui.tick_box(&mut self.draft.ui.check_updates, "look for a newer Cutaway when it starts");
                let can = self.draft.ui.check_updates;
                outlined(ui, |ui| ui.add_enabled(can, egui::Checkbox::new(&mut self.draft.ui.auto_update, "download it by itself, and put it in when I quit")));
            });
            ui.end_row();
        });
    }

    /// Exporting, importing or resetting all the settings (More ›
    /// Shows; where the file is: Diagnostics).
    fn settings_file(&mut self, ui: &mut egui::Ui, info: &SettingsContext) {
        subtitle(ui, "All the settings");
        if info.config_path.is_none() {
            hint(ui, "Demo mode: settings aren't saved.");
        }
        ui.add_space(6.0);
        row(ui, |ui| {
            if ui.button("Export settings…").on_hover_text("A copy of these settings, without stream keys and passwords").clicked() {
                picks::start_save(ui.ctx(), "settings-export", ("Cutaway settings", &["toml"]), "cutaway.toml".into());
            }
            if let Some(path) = picks::take_one("settings-export") {
                self.message = Some(match self.live_part().save_without_secrets(&path) {
                    Ok(()) => (format!("Exported to {} (without stream keys and passwords)", path.display()), false),
                    Err(e) => (format!("Export failed: {e:#}"), true),
                });
            }
            if ui.button("Import settings…").on_hover_text("Opens a file's settings as a new show, after asking; the show you have open stays as it is").clicked() {
                picks::start(ui.ctx(), "settings-import", picks::What::File, Some(("Cutaway settings", &["toml"])));
            }
            if let Some(path) = picks::take_one("settings-import") {
                self.ask_import(&path, info.profiles_dir.as_deref());
            }
            if ui.button("Reset to defaults…").on_hover_text("Every setting back to how it was the first time, after asking; the show you have open stays as it is").clicked() {
                let mut fresh = Config::new_show();
                fresh.output.folder = self.draft.output.folder.clone();
                self.confirm_replace = Some(ReplaceCheck { cfg: Box::new(fresh), import: None, notes: Vec::new() });
            }
        });
    }

    // ---- Audio --------------------------------------------------------------------

    fn audio_inputs(&mut self, ui: &mut egui::Ui, info: &SettingsContext) {
        title(
            ui,
            "Audio inputs",
            "Microphones, interfaces and other sound. Each input can be saved as a WAV and feed the mixes.",
        );
        row(ui, |ui| {
            if ui.button("Rescan devices").clicked() {
                devices::refresh_catalog();
            }
            hint(ui, &match self.audio.len() {
                0 => "No sound inputs found".to_string(),
                1 => "1 sound input found".to_string(),
                n => format!("{n} sound inputs found"),
            });
            ui.separator();
            // (Changes waiting for Apply first: it measures what's running.)
            let unsaved = self.unapplied();
            let b = ui.add_enabled(!unsaved, egui::Button::new("Measure lip sync…"));
            if b.on_hover_text(if unsaved { "Apply the changes waiting below first" } else { "Clap once: Cutaway works out the audio and video delays" }).clicked() {
                self.pending = Some(SettingsAction::MeasureSync);
            }
        });
        ui.add_space(6.0);
        let n = self.draft.audio.len();
        if self.sel_audio >= n {
            self.sel_audio = n.saturating_sub(1);
        }
        list_and_settings(ui, |ui| {
            page_list(ui, |ui| {
                ui.set_width(list_width());
                for i in 0..n {
                    let a = &self.draft.audio[i];
                    let level = input_level(&self.original, &info.input_meters, a.uid);
                    // (A long name takes more lines: the row grows with it, so
                    // the level under it stays clear of the words.)
                    let text = row_text(ui, RichText::new(format!("{}\n{} · {} ch", a.name, short_audio_device(&a.device), a.channels)).size(TEXT_STATE), list_width());
                    let h = (text.size().y + 19.0).max(52.0);
                    let b = egui::Button::selectable(self.sel_audio == i, text).min_size(vec2(list_width(), h));
                    let r = ui.add(b);
                    // A live level along the bottom of the row.
                    let strip = egui::Rect::from_min_max(egui::pos2(r.rect.left() + 8.0, r.rect.bottom() - 9.0), egui::pos2(r.rect.right() - 8.0, r.rect.bottom() - 5.0));
                    match level {
                        Some(db) => paint_level(ui, strip, db),
                        None if self.original.audio.iter().all(|o| o.uid != a.uid || a.uid == 0) => {
                            ui.painter().text(egui::pos2(strip.right(), strip.center().y), egui::Align2::RIGHT_CENTER, "Apply to hear it", egui::FontId::proportional(TEXT_SMALL), TEXT_DIM());
                        }
                        None => {}
                    }
                    if r.clicked() {
                        self.sel_audio = i;
                    }
                }
                ui.add_space(6.0);
                // (Until the first look for devices is done, a new input would just be "default".)
                let loading = self.audio.is_empty() && devices::catalog_busy();
                ui.horizontal_wrapped(|ui| {
                    if loading {
                        hint(ui, "Looking for devices…");
                    }
                    if let Some(edit) = list_buttons(ui, n, self.sel_audio, Some("＋ Add")).filter(|e| !(loading && matches!(e, ListEdit::Add))) {
                        let audio = &self.audio;
                        apply_list_edit(
                            &mut self.draft.audio,
                            &mut self.sel_audio,
                            edit,
                            false,
                            |list| {
                                // A mic not used yet, a USB one before the
                                // computer's own (guide #2).
                                let used: Vec<&str> = list.iter().filter_map(|a| devices::chosen(&a.device, &a.device_id, audio)).map(|d| d.id.as_str()).collect();
                                let free: Vec<DeviceInfo> = audio.iter().filter(|d| !used.contains(&d.id.as_str())).cloned().collect();
                                let (device, device_id) = devices::best_mic(&free).or(audio.first()).map(|d| (d.name.clone(), d.id.clone())).unwrap_or(("default".into(), String::new()));
                                let name = unique(list.iter().map(|a| a.name.clone()).collect(), &crate::config::audio_input_name(&device));
                                Some(AudioConfig { name, device, device_id, ..Default::default() })
                            },
                            |a, list| AudioConfig { uid: 0, name: unique(list.iter().map(|a| a.name.clone()).collect(), &format!("{} copy", a.name)), ..a.clone() },
                        );
                    }
                });
            });
            ui.add_space(14.0);
            let sound_sources: Vec<String> = self
                .draft
                .sources
                .iter()
                .filter(|s| {
                    let d = s.device.trim().to_lowercase();
                    d == "media" || d.starts_with("ndi:") || crate::engine::netsrc::is_network(&d)
                })
                .map(|s| s.name.clone())
                .collect();
            let ducking_on = self.draft.mix.ducking;
            let automix_on = self.draft.mix.automix;
            ui.vertical(|ui| {
                let Some(a) = self.draft.audio.get_mut(self.sel_audio) else {
                    hint(ui, "No audio inputs. Add your microphone or audio interface.");
                    return;
                };
                let devices = &self.audio;
                let max = devices::chosen(&a.device, &a.device_id, devices).map(|d| d.max_channels.max(1)).unwrap_or(64).min(64);
                let level = input_level(&self.original, &info.input_meters, a.uid);
                let unapplied = self.original.audio.iter().all(|o| o.uid != a.uid || a.uid == 0);
                egui::Grid::new("audio_detail").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                    label(ui, "Name");
                    ui.add_sized(box_size(ui, 240.0), egui::TextEdit::singleline(&mut a.name));
                    ui.end_row();
                    label(ui, "Level");
                    match level {
                        Some(db) => {
                            row(ui, |ui| {
                                let (rect, _) = ui.allocate_exact_size(vec2(240.0, 10.0), egui::Sense::hover());
                                paint_level(ui, rect, db);
                                ui.label(RichText::new(format!("{:>4.0} dB", db.max(-99.0))).monospace().color(TEXT_DIM()));
                            });
                        }
                        None if unapplied => hint(ui, "Apply (below) to hear it"),
                        None => hint(ui, "no sound yet (the input isn't open)"),
                    }
                    ui.end_row();
                    label(ui, "Device");
                    ui.vertical(|ui| {
                        let opened = audio_device_combo(ui, &mut a.device, &mut a.device_id, devices, &sound_sources, self.apps.as_deref());
                        if opened && self.apps.is_none() {
                            self.apps = Some(crate::platform::app_audio::list());
                        }
                        if a.device.starts_with("app:") {
                            hint(ui, if cfg!(target_os = "macos") { "Needs Screen Recording permission (System Settings → Privacy & Security)." } else { "The app is found by name each time Cutaway starts." });
                        }
                    });
                    ui.end_row();
                    let stereo_only = a.device.starts_with("source:") || a.is_pads() || a.device.starts_with("app:");
                    if stereo_only {
                        a.channels = 2;
                    }
                    a.program_left = a.program_left.clamp(1, a.channels);
                    a.program_right = a.program_right.clamp(1, a.channels);
                    label(ui, "Fader");
                    gain_slider(ui, &mut a.gain_db);
                    ui.end_row();
                    label(ui, "On");
                    ui.tick_box(&mut a.in_program, "heard in the mixes");
                    ui.end_row();
                    label(ui, "Heard in");
                    row(ui, |ui| {
                        ui.tick_box(&mut a.to_recording, "the recording");
                        ui.tick_box(&mut a.to_stream, "the live stream");
                    });
                    ui.end_row();
                    label(ui, "Record to WAV");
                    tick(ui, &mut a.record);
                    ui.end_row();
                    label(ui, "Delay");
                    ui.add(egui::DragValue::new(&mut a.delay_ms).range(0..=2000).suffix(" ms"));
                    ui.end_row();
                });
                ui.add_space(10.0);
                // The rows few inputs need, folded away; open by itself for
                // an input that has one of them changed, so nothing set is hidden.
                let changed = input_advanced_changed(a, max);
                let adv_id = ui.make_persistent_id("input_advanced");
                let showing = (self.sel_audio, a.uid);
                if ui.data(|d| d.get_temp::<(usize, u64)>(adv_id)) != Some(showing) {
                    ui.data_mut(|d| d.insert_temp(adv_id, showing));
                    if let Some(mut fold) = egui::collapsing_header::CollapsingState::load(ui.ctx(), adv_id) {
                        fold.set_open(!changed.is_empty());
                        fold.store(ui.ctx());
                    }
                }
                let state = if changed.is_empty() { "channels, ducking, auto-mix".to_string() } else { format!("changed: {}", changed.join(", ")) };
                part(ui, "input_advanced", "Advanced", &state, !changed.is_empty(), |ui| {
                    egui::Grid::new("audio_advanced").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                        label(ui, "Channels to capture");
                        row(ui, |ui| {
                            ui.add(egui::DragValue::new(&mut a.channels).range(1..=max));
                            if max < 64 {
                                hint(ui, &format!("device offers up to {max}"));
                            }
                        });
                        ui.end_row();
                        label(ui, "Program left / right");
                        row(ui, |ui| {
                            channel_combo(ui, "left", &mut a.program_left, a.channels);
                            channel_combo(ui, "right", &mut a.program_right, a.channels);
                            if a.program_left == a.program_right {
                                hint(ui, "(mono to both sides)");
                            }
                        });
                        ui.end_row();
                        label(ui, "Duck under voices");
                        row(ui, |ui| {
                            ui.tick_box(&mut a.duck, "turn down while others talk");
                            if a.duck && !ducking_on {
                                hint(ui, "(ducking is off: Sound › Mixer)");
                            }
                        });
                        ui.end_row();
                        label(ui, "Auto-mix");
                        row(ui, |ui| {
                            ui.tick_box(&mut a.automix, "a mic: up while talking, down while others talk");
                            if a.automix && !automix_on {
                                hint(ui, "(automatic mic mixing is off: Sound › Mixer)");
                            }
                        });
                        ui.end_row();
                        label(ui, "One file per channel");
                        ui.tick_box(&mut a.split_channels, "mono WAVs");
                        ui.end_row();
                    });
                });
                let state = mixing::processing_summary(&a.processing);
                part(ui, ("fx", self.sel_audio), "Voice processing", &state, a.processing.enabled, |ui| mixing::processing_editor(ui, &mut a.processing));
            });
        });
    }

    // ---- Program ------------------------------------------------------------------

    fn program(&mut self, ui: &mut egui::Ui) {
        title(ui, "Program picture", "The switched picture you record and stream, and how frames look in it.");
        let p = &mut self.draft.program;
        egui::Grid::new("program").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
            label(ui, "Size");
            size_combo(ui, "prog_size", &mut p.width, &mut p.height, (7680, 4320));
            ui.end_row();
            label(ui, "Frame rate");
            fps_picker(ui, "prog_fps", &mut p.fps, None);
            ui.end_row();
            label(ui, "Background colour");
            let mut rgb = crate::config::parse_color(&p.background_color)
                .map(|c| [(c >> 16) as u8, (c >> 8) as u8, c as u8])
                .unwrap_or([16, 19, 26]);
            if ui.color_edit_button_srgb(&mut rgb).changed() {
                p.background_color = format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
            }
            ui.end_row();
            label(ui, "Background image");
            row(ui, |ui| {
                let mut text = p.background_image.as_ref().map(|x| x.display().to_string()).unwrap_or_default();
                if ui.add(egui::TextEdit::singleline(&mut text).hint_text("none").desired_width(300.0)).changed() {
                    p.background_image = if text.trim().is_empty() { None } else { Some(PathBuf::from(text.trim())) };
                }
                if let Some(f) = picks::take_one("prompter-background") {
                    p.background_image = Some(f);
                }
                if ui.button("Choose…").clicked() {
                    picks::start(ui.ctx(), "prompter-background", picks::What::File, Some(("Images", &["png", "jpg", "jpeg"])));
                }
                if p.background_image.is_some() && ui.button("Clear").clicked() {
                    p.background_image = None;
                }
            });
            ui.end_row();
            if let Some(img) = &p.background_image {
                if !crate::util::exists_recent(img) {
                    ui.label("");
                    ui.label(RichText::new("⚠ That file doesn't exist; the colour will be used.").color(AMBER()));
                    ui.end_row();
                }
            }
        });
        ui.add_space(14.0);
        subtitle(ui, "Frames that don't fill the screen");
        let st = &mut self.draft.style;
        egui::Grid::new("style").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
            label(ui, "Rounded corners");
            ui.add(egui::Slider::new(&mut st.corner_radius, 0.0..=80.0).clamping(egui::SliderClamping::Edits).suffix(" px"));
            ui.end_row();
            label(ui, "Border");
            row(ui, |ui| {
                ui.add(egui::Slider::new(&mut st.border_width, 0.0..=20.0).clamping(egui::SliderClamping::Edits).suffix(" px"));
                let mut rgb = crate::config::parse_color(&st.border_color).map(|c| [(c >> 16) as u8, (c >> 8) as u8, c as u8]).unwrap_or([255, 255, 255]);
                if ui.color_edit_button_srgb(&mut rgb).changed() {
                    st.border_color = format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
                }
            });
            ui.end_row();
            label(ui, "Drop shadow");
            ui.add(fine_percent(&mut st.shadow, 0.0..=1.0));
            ui.end_row();
        });
    }

    // ---- Recording ----------------------------------------------------------------

    fn recording(&mut self, ui: &mut egui::Ui, info: &SettingsContext) {
        title(ui, "Quality and files", "Where recordings go, their format and quality, and what's saved with them for editing.");
        let scan = self.encoders.lock_ok().clone();
        let show = self.draft.ui.profile.clone();
        let o = &mut self.draft.output;
        let (pw, ph, pfps) = (self.draft.program.width, self.draft.program.height, self.draft.program.fps);
        egui::Grid::new("recording").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
            label(ui, "Save recordings in");
            row(ui, |ui| {
                let mut folder = o.folder.display().to_string();
                if ui.add(egui::TextEdit::singleline(&mut folder).desired_width(340.0)).changed() {
                    o.folder = PathBuf::from(folder);
                }
                if ui.button("Choose…").clicked() {
                    picks::start_folder(ui.ctx(), "recording-folder", &o.folder);
                }
                if let Some(f) = picks::take_one("recording-folder") {
                    o.folder = f;
                }
            });
            ui.end_row();
            if let Some(p) = crate::engine::take::folder_problem(&o.folder) {
                ui.label("");
                ui.add(egui::Label::new(RichText::new(format!("⚠ Recording won't start: {p}.")).color(AMBER())).wrap());
                ui.end_row();
            }
            label(ui, "Recording name");
            row(ui, |ui| {
                ui.add(egui::TextEdit::singleline(&mut o.take_prefix).desired_width(160.0));
                let named = crate::config::take_prefix_for(&o.take_prefix, &show);
                let mut h = format!("→ {named}_{}", chrono::Local::now().format("%Y-%m-%d_%H-%M-%S"));
                if o.take_prefix.trim().is_empty() || o.take_prefix.trim().eq_ignore_ascii_case("take") {
                    h.push_str(if show.trim().is_empty() { "  (choose a show and recordings are named after it)" } else { "  (named after the show)" });
                }
                hint(ui, &h);
            });
            ui.end_row();
            label(ui, "Backup copy");
            row(ui, |ui| {
                let mut text = o.backup_folder.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
                if ui.add(egui::TextEdit::singleline(&mut text).hint_text("off: choose a folder on another drive").desired_width(300.0)).changed() {
                    o.backup_folder = if text.trim().is_empty() { None } else { Some(PathBuf::from(text.trim())) };
                }
                if ui.button("Choose…").clicked() {
                    picks::start(ui.ctx(), "backup-folder", picks::What::Folder, None);
                }
                if let Some(f) = picks::take_one("backup-folder") {
                    o.backup_folder = Some(f);
                }
                if o.backup_folder.is_some() && ui.button("Off").clicked() {
                    o.backup_folder = None;
                }
            });
            ui.end_row();
            if let Some(p) = crate::engine::take::backup_folder_problem(o) {
                ui.label("");
                ui.add(egui::Label::new(RichText::new(format!("⚠ Recording won't start: {p}.")).color(AMBER())).wrap());
                ui.end_row();
            }
            label(ui, "Instant clips");
            row(ui, |ui| {
                ui.label("the Clip button saves the last");
                ui.add(egui::DragValue::new(&mut o.clip_seconds).range(5..=600).suffix(" s"));
            });
            ui.end_row();
        });
        {
            let cfg = &self.draft;
            // The take's measured rate only for the settings it's recording
            // with; for any others, the estimate for them (numbers audit #13).
            let draft_rate = crate::engine::health::estimate_for(cfg);
            let measured = info.disk_rate.filter(|(_, take)| *take == draft_rate).map(|(r, _)| r);
            let rate = measured.unwrap_or(draft_rate);
            let free = crate::engine::health::disk_space_lately(&cfg.output.folder).map(|(f, _)| f);
            ui.add_space(4.0);
            hint(ui, &format!(
                "These settings write about {}/hour ({}){}.",
                crate::util::human_size((rate * 3600.0) as u64),
                if measured.is_some() { "measured on this recording" } else { "estimated" },
                free.map(|f| format!(". The drive has room for about {}", crate::engine::health::fmt_left(f as f64 / rate.max(1.0)))).unwrap_or_default()
            ));
            hint(ui, "Recordings are written so that if Cutaway closes mid-recording they keep everything up to about the last second, and after a power cut all but the last few seconds; Cutaway mends them next time it opens.");
            if let Some(b) = cfg.output.backup_folder.as_ref() {
                if b == &cfg.output.folder {
                    ui.label(RichText::new("⚠ The backup folder is the recording folder; pick a folder on another drive.").color(AMBER()));
                }
            }
        }
        ui.add_space(10.0);

        let o = &mut self.draft.output;
        let quality = format!(
            "{} · {} · {}",
            if o.container == Container::Mov || o.codec.is_prores() { "MOV" } else { "MP4" },
            crate::engine::encode::codec_name(o.codec.video_codec()),
            if o.codec.is_prores() || (o.iso_bitrate_kbps == 0 && o.program_bitrate_kbps == 0) { "automatic quality".to_string() } else { "set bitrates".to_string() }
        );
        part(ui, "rec_quality", "Formats and quality", &quality, false, |ui| {
            egui::Grid::new("rec_quality_grid").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                label(ui, "File format");
                egui::ComboBox::from_id_salt("container").selected_text(container_label(o.container)).width(fit(ui, 260.0)).show_ui(ui, |ui| {
                    for c in [Container::Mp4, Container::Mov] {
                        ui.selectable_value(&mut o.container, c, container_label(c));
                    }
                });
                ui.end_row();
                label(ui, "Codec");
                egui::ComboBox::from_id_salt("codec").selected_text(crate::engine::encode::codec_name(o.codec.video_codec())).width(fit(ui, 260.0)).show_ui(ui, |ui| {
                    ui.selectable_value(&mut o.codec, Codec::H264, "H.264: opens everywhere");
                    ui.selectable_value(&mut o.codec, Codec::H265, "H.265: smaller files, slower to edit on older computers");
                    ui.separator();
                    let prores_ok = crate::engine::encode::codec_problem(Codec::Prores.video_codec()).is_none();
                    for (c, text) in [
                        (Codec::ProresProxy, "ProRes 422 Proxy: light editing copies"),
                        (Codec::ProresLt, "ProRes 422 LT"),
                        (Codec::Prores, "ProRes 422: smooth editing, big files"),
                        (Codec::ProresHq, "ProRes 422 HQ: highest quality"),
                    ] {
                        ui.add_enabled_ui(prores_ok, |ui| {
                            ui.selectable_value(&mut o.codec, c, text);
                        });
                    }
                    if !prores_ok {
                        ui.label(RichText::new("ProRes needs a Mac").color(TEXT_DIM()).size(TEXT_BODY));
                    }
                });
                ui.end_row();
                if o.codec.is_prores() {
                    ui.label("");
                    hint(ui, &format!(
                        "ProRes is recorded as MOV, at about {} GB an hour for the program alone.",
                        crate::engine::encode::auto_bitrate_kbps(o.codec.video_codec(), pw, ph, pfps) as u64 * 3600 / 8 / 1_000_000
                    ));
                    ui.end_row();
                }
                label(ui, "Encoder");
                let list = scan.as_ref().map(|(h264, h265)| if o.codec == Codec::H264 { h264.clone() } else { h265.clone() });
                encoder_combo(ui, "rec_encoder", &mut o.encoder, list.as_deref());
                ui.end_row();
                if !o.codec.is_prores() {
                    label(ui, "Source file bitrate");
                    bitrate_field(ui, &mut o.iso_bitrate_kbps, "set from each source's size and rate");
                    ui.end_row();
                    label(ui, "Program bitrate");
                    let auto = crate::engine::encode::auto_bitrate_kbps(o.codec.video_codec(), pw, ph, pfps);
                    bitrate_field(ui, &mut o.program_bitrate_kbps, &format!("{} Mbps here", auto / 1000));
                    ui.end_row();
                }
                label(ui, "Audio in video files");
                egui::ComboBox::from_id_salt("abr").selected_text(aac_label(o.audio_bitrate_kbps, "recorded")).show_ui(ui, |ui| {
                    for r in [128, 160, 192, 256, 320] {
                        ui.selectable_value(&mut o.audio_bitrate_kbps, r, aac_label(r, "recorded"));
                    }
                });
                ui.end_row();
                label(ui, "Program audio in sources");
                ui.tick_box(&mut o.iso_audio, "the recording mix");
                ui.end_row();
                label(ui, "WAV files");
                egui::ComboBox::from_id_salt("wav").selected_text(format!("{}-bit{}", o.wav_bit_depth, if o.wav_bit_depth == 32 { " float" } else { "" })).show_ui(ui, |ui| {
                    ui.selectable_value(&mut o.wav_bit_depth, 16, "16-bit");
                    ui.selectable_value(&mut o.wav_bit_depth, 24, "24-bit");
                    ui.selectable_value(&mut o.wav_bit_depth, 32, "32-bit float");
                });
                ui.end_row();
            });
        });

        let podcast_on = self.draft.podcast.enabled;
        let o = &mut self.draft.output;
        let extras: Vec<&str> = [
            (o.timecode, "timecode"),
            (o.export_timelines, "timelines"),
            (o.daw_sessions, "audio sessions"),
            (o.resolve_project, "Resolve"),
            (o.proxies, "proxies"),
            (o.input_tracks, "input tracks"),
            (o.mix_wav || podcast_on, "mix WAV"),
            (o.clean_program, "program without graphics"),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, n)| n)
        .collect();
        let state = if extras.is_empty() { "nothing extra".to_string() } else { extras.join(", ") };
        part(ui, "rec_editing", "For editing", &state, false, |ui| {
            // What a video editor opens, together: the timelines, and the
            // Resolve script's file with the button that installs the script.
            egui::Grid::new("rec_editing_grid").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                label(ui, "Editor timelines");
                ui.tick_box(&mut o.export_timelines, "Final Cut Pro, DaVinci Resolve and Premiere Pro");
                ui.end_row();
                label(ui, "DaVinci Resolve");
                ui.vertical(|ui| {
                    row(ui, |ui| {
                        ui.tick_box(&mut o.resolve_project, "a project from each recording");
                        if ui.button("Install the Resolve script").on_hover_text("Adds \"Cutaway - Build project from a recording\" to Resolve's Workspace → Scripts menu").clicked() {
                            self.resolve_note = Some(match crate::engine::sessions::install_resolve_script() {
                                Ok(p) => {
                                    // The script builds from what each take saves.
                                    o.resolve_project = true;
                                    (format!("Installed in {}. In Resolve: Workspace → Scripts → Cutaway - Build project from a recording (Open in Resolve on a recording also installs it, and the script then builds that recording).", p.display()), false)
                                }
                                Err(e) => (format!("Couldn't install it: {e:#}"), true),
                            });
                        }
                    });
                    if let Some((note, err)) = &self.resolve_note {
                        ui.label(RichText::new(note).color(if *err { AMBER() } else { GREEN() }).size(TEXT_BODY));
                    }
                });
                ui.end_row();
            });
            ui.add_space(2.0);
            hint(ui, editing_saves(o.export_timelines, o.resolve_project));
            ui.add_space(8.0);
            egui::Grid::new("rec_editing_more_grid").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                label(ui, "Timecode");
                ui.tick_box(&mut o.timecode, "the time of day, in every file");
                ui.end_row();
                label(ui, "Audio sessions");
                ui.tick_box(&mut o.daw_sessions, "REAPER and other music apps");
                ui.end_row();
                label(ui, "Proxy files");
                row(ui, |ui| {
                    ui.tick_box(&mut o.proxies, "small copies, up to");
                    ui.add_enabled(o.proxies, egui::DragValue::new(&mut o.proxy_width).range(320..=1920).speed(16).suffix(" px wide"));
                });
                ui.end_row();
                label(ui, "Each input on its own track");
                ui.tick_box(&mut o.input_tracks, "in the Program file");
                ui.end_row();
                if o.input_tracks {
                    label(ui, "Input tracks");
                    row(ui, |ui| {
                        ui.selectable_value(&mut o.input_tracks_post_fader, false, "before the fader (clean)");
                        ui.selectable_value(&mut o.input_tracks_post_fader, true, "as heard in the mix");
                    });
                    ui.end_row();
                }
                label(ui, "Program without graphics");
                ui.tick_box(&mut o.clean_program, "Program_Clean, to redo titles and logos in the edit");
                ui.end_row();
                label(ui, "Mix WAV");
                if podcast_on {
                    outlined(ui, |ui| ui.add_enabled(false, egui::Checkbox::new(&mut true.clone(), "saved (the podcast copy is made from it)")));
                } else {
                    ui.tick_box(&mut o.mix_wav, "Mix.wav");
                }
                ui.end_row();
            });
        });

        let p = &mut self.draft.podcast;
        let state = if p.enabled { format!("on · {} LUFS", p.target_lufs) } else { "off".to_string() };
        part(ui, "rec_podcast", "Podcast", &state, false, |ui| {
            egui::Grid::new("podcast").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                label(ui, "Podcast copy");
                ui.tick_box(&mut p.enabled, "an .m4a of the mix after each recording");
                ui.end_row();
                if p.enabled {
                    label(ui, "Loudness");
                    row(ui, |ui| {
                        for (v, t) in [(-16.0, "−16 LUFS (Apple, Spotify)"), (-14.0, "−14"), (-19.0, "−19 (mono speech)")] {
                            ui.selectable_value(&mut p.target_lufs, v, t);
                        }
                    });
                    ui.end_row();
                    label(ui, "Channels");
                    row(ui, |ui| {
                        ui.selectable_value(&mut p.mono, false, "stereo");
                        ui.selectable_value(&mut p.mono, true, "mono");
                        egui::ComboBox::from_id_salt("pod_br").selected_text(format!("{} kbps", p.bitrate_kbps)).show_ui(ui, |ui| {
                            for r in [64, 96, 128, 160, 192, 256] {
                                ui.selectable_value(&mut p.bitrate_kbps, r, format!("{r} kbps"));
                            }
                        });
                    });
                    ui.end_row();
                    label(ui, "Podcast name");
                    ui.add(egui::TextEdit::singleline(&mut p.show).hint_text("the show's name").desired_width(260.0));
                    ui.end_row();
                    label(ui, "Episode title");
                    ui.add(egui::TextEdit::singleline(&mut p.title).hint_text("blank: podcast name and date").desired_width(260.0));
                    ui.end_row();
                    label(ui, "Author");
                    ui.add(egui::TextEdit::singleline(&mut p.author).desired_width(260.0));
                    ui.end_row();
                }
            });
        });
    }

    // ---- Streaming ----------------------------------------------------------------

    fn streaming(&mut self, ui: &mut egui::Ui, info: &SettingsContext) {
        let scheduled = self.draft.schedule.start_time().is_some() || !self.draft.schedule.youtube_id.is_empty();
        if self.draft.streaming.destinations.is_empty() && !scheduled {
            self.streaming_empty(ui);
            return;
        }
        title(ui, "Streaming", "Go live to any number of places at once: the computer makes the stream once and sends it to each.");
        let scan = self.encoders.lock_ok().clone();
        let n = self.draft.streaming.destinations.len();
        if self.sel_dest >= n {
            self.sel_dest = n.saturating_sub(1);
        }
        list_and_settings(ui, |ui| {
            page_list(ui, |ui| {
                ui.set_width(list_width());
                for i in 0..n {
                    let d = &mut self.draft.streaming.destinations[i];
                    let warn = if d.problem().is_some() { "  ⚠" } else { "" };
                    let text = row_text(ui, RichText::new(format!("{}{warn}\n{}", d.name, d.service.label())).size(TEXT_STATE), 186.0);
                    let h = (text.size().y + ui.spacing().button_padding.y * 2.0).max(40.0);
                    ui.allocate_ui_with_layout(vec2(list_width(), h), Layout::left_to_right(Align::Center), |ui| {
                        tick(ui, &mut d.enabled).on_hover_text("Go live here: include this destination when you go live. Untick it to keep it set up but skip it.");
                        // (In a column, so the words start at the left as in every list.)
                        ui.vertical(|ui| {
                            ui.set_width(186.0);
                            if ui.add(egui::Button::selectable(self.sel_dest == i, text).min_size(vec2(186.0, h))).clicked() {
                                self.sel_dest = i;
                            }
                        });
                    });
                }
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    egui::ComboBox::from_id_salt("add_dest").selected_text("＋ Add").width(90.0).show_ui(ui, |ui| {
                        for s in Service::ALL {
                            if ui.selectable_label(false, s.label()).clicked() {
                                self.add_destination(s);
                            }
                        }
                    });
                    if let Some(edit) = list_buttons(ui, n, self.sel_dest, None) {
                        let changed = apply_list_edit(
                            &mut self.draft.streaming.destinations,
                            &mut self.sel_dest,
                            edit,
                            false,
                            |_| None,
                            |d, list| StreamDestination { name: unique(list.iter().map(|d| d.name.clone()).collect(), &format!("{} copy", d.name)), ..d.clone() },
                        );
                        if changed {
                            // Which keys are showing is by place.
                            self.show_keys.clear();
                        }
                    }
                });
            });
            ui.add_space(14.0);
            ui.vertical(|ui| {
                let sel = self.sel_dest;
                let Some(d) = self.draft.streaming.destinations.get_mut(sel) else {
                    hint(ui, "Add YouTube, Twitch, Facebook, Kick, any RTMP server, or an SRT receiver. To put the chat on screen, set Viewer comments under More › Show tools.");
                    return;
                };
                egui::Grid::new("dest_detail").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                    label(ui, "Name");
                    ui.add_sized(box_size(ui, 240.0), egui::TextEdit::singleline(&mut d.name));
                    ui.end_row();
                    label(ui, "Service");
                    let before = d.service;
                    egui::ComboBox::from_id_salt("service").selected_text(d.service.label()).width(fit(ui, 240.0)).show_ui(ui, |ui| {
                        for s in Service::ALL {
                            ui.selectable_value(&mut d.service, s, s.label());
                        }
                    });
                    if d.service != before {
                        let was_default = d.server.trim().is_empty() || d.server == before.default_server();
                        if was_default {
                            d.server = d.service.default_server().into();
                        }
                        if d.name == before.label() {
                            d.name = d.service.label().into();
                        }
                    }
                    ui.end_row();
                    label(ui, if d.service.is_srt() { "Address" } else { "Server" });
                    ui.add(egui::TextEdit::singleline(&mut d.server).desired_width(380.0).hint_text(d.service.default_server()));
                    ui.end_row();
                    label(ui, if d.service.is_srt() { "Stream ID (optional)" } else { "Stream key" });
                    row(ui, |ui| {
                        let show = self.show_keys.contains(&sel);
                        // (One that couldn't be read is typed in again from nothing.)
                        let lost = crate::secrets::missing(&d.key);
                        let mut typed = String::new();
                        let key = if lost { &mut typed } else { &mut d.key };
                        ui.add(egui::TextEdit::singleline(key).password(!show).desired_width(300.0));
                        if !typed.is_empty() {
                            d.key = typed;
                        }
                        if ui.button(if show { "Hide" } else { "Show" }).clicked() {
                            if show {
                                self.show_keys.remove(&sel);
                            } else {
                                self.show_keys.insert(sel);
                            }
                        }
                    });
                    ui.end_row();
                    label(ui, "Sends");
                    row(ui, |ui| {
                        ui.round_value(&mut d.vertical, false, "the program");
                        ui.round_value(&mut d.vertical, true, "the vertical version (9:16)");
                    });
                    ui.end_row();
                });
                if d.vertical && !self.draft.vertical.enabled {
                    ui.label(RichText::new("⚠ The vertical version is off: turn it on in Vertical version.").color(AMBER()));
                }
                ui.add_space(6.0);
                hint(ui, d.service.help());
                if let Some(p) = d.problem() {
                    ui.label(RichText::new(format!("⚠ {p}")).color(AMBER()));
                }
            });
        });

        ui.add_space(14.0);
        let s = &mut self.draft.streaming;
        let up = (s.video_bitrate_kbps + s.audio_bitrate_kbps) as f64 / 1000.0;
        let enabled = s.destinations.iter().filter(|d| d.enabled).count();
        // The frame rate it's really sent at: never faster than the program's
        // (numbers audit #20).
        let program_fps = self.draft.program.fps;
        let sent_fps = s.fps.min(program_fps).max(1);
        let state = format!("{}×{} · {} fps · {:.1} Mbps", s.width, s.height, sent_fps, up);
        part(ui, "stream_quality", "Quality", &state, false, |ui| {
            egui::Grid::new("stream_quality_grid").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                label(ui, "Size");
                size_combo(ui, "stream_size", &mut s.width, &mut s.height, (3840, 2160));
                ui.end_row();
                label(ui, "Frame rate");
                row(ui, |ui| {
                    fps_picker(ui, "stream_fps", &mut s.fps, None);
                    if s.fps > program_fps {
                        hint(ui, &format!("sent at {program_fps} fps: the program's own rate (Scenes › Program picture)"));
                    }
                });
                ui.end_row();
                label(ui, "Video bitrate");
                row(ui, |ui| {
                    ui.add(egui::DragValue::new(&mut s.video_bitrate_kbps).range(500..=50_000).speed(50).suffix(" kbps"));
                    let (lo, hi) = recommended_kbps(s.width, s.height, s.fps);
                    hint(ui, &format!("typical for this size: {lo}–{hi} kbps"));
                });
                ui.end_row();
                // A service's own advice beats the size's typical range (review G11).
                if s.video_bitrate_kbps > TWITCH_KBPS && s.destinations.iter().any(|d| d.enabled && d.service == crate::config::Service::Twitch) {
                    ui.label("");
                    ui.label(RichText::new(format!("⚠ Twitch advises {TWITCH_KBPS} kbps or less for most channels; above that, some viewers may buffer.")).color(AMBER()).size(TEXT_BODY));
                    ui.end_row();
                }
                label(ui, "Audio bitrate");
                egui::ComboBox::from_id_salt("stream_abr").selected_text(format!("AAC {} kbps", s.audio_bitrate_kbps)).show_ui(ui, |ui| {
                    for r in [96, 128, 160, 192, 256, 320] {
                        ui.selectable_value(&mut s.audio_bitrate_kbps, r, aac_label(r, "sent"));
                    }
                });
                ui.end_row();
                label(ui, "Encoder");
                let list = scan.as_ref().map(|(h264, _)| h264.clone());
                encoder_combo(ui, "stream_encoder", &mut s.encoder, list.as_deref());
                ui.end_row();
            });
            hint(ui, &format!("Upload needed: about {up:.1} Mbps per destination, {:.1} Mbps for the {enabled} on. Keep it under ~70% of your upload speed.", up * enabled as f64));
        });
        let s = &mut self.draft.streaming;
        let ask_end = &mut self.draft.ui.confirm_end_stream;
        let state = [(s.auto_reconnect, "reconnects"), (s.record_when_live, "records too"), (s.adaptive_bitrate, "adapts to the connection")]
            .into_iter()
            .filter(|(on, _)| *on)
            .map(|(_, t)| t)
            .collect::<Vec<_>>()
            .join(", ");
        part(ui, "stream_rel", "Going live", &state, false, |ui| {
            egui::Grid::new("stream_rel_grid").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                label(ui, "If a connection drops");
                ui.tick_box(&mut s.auto_reconnect, "reconnect");
                ui.end_row();
                label(ui, "Give up after");
                ui.add_enabled(
                    s.auto_reconnect,
                    egui::DragValue::new(&mut s.max_retries).range(0..=100).custom_formatter(|v, _| {
                        if v == 0.0 { "never (keep trying)".into() } else { format!("{v} attempts") }
                    }),
                );
                ui.end_row();
                label(ui, "When going live");
                ui.tick_box(&mut s.record_when_live, "also start recording");
                ui.end_row();
                // Stopping a recording always takes a hold (the REC button) or a
                // yes (keys), so only the stream has a choice here.
                label(ui, "Ask before");
                ui.tick_box(ask_end, "ending a live stream");
                ui.end_row();
                label(ui, "Slow connection");
                ui.tick_box(&mut s.adaptive_bitrate, "lower the bitrate while it can't keep up");
                ui.end_row();
            });
        });
        self.scheduled(ui, info.streaming);
    }

    /// A new destination of this service, picked.
    fn add_destination(&mut self, s: Service) {
        let names = self.draft.streaming.destinations.iter().map(|d| d.name.clone()).collect();
        // The first one also turns on recording when you go live (it can
        // be unticked), so a stream that drops still leaves a copy here.
        if self.draft.streaming.destinations.is_empty() {
            self.draft.streaming.record_when_live = true;
        }
        let base = match s {
            Service::CustomRtmp => "Custom",
            other => other.label(),
        };
        self.draft.streaming.destinations.push(StreamDestination {
            name: unique(names, base),
            service: s,
            server: s.default_server().into(),
            key: String::new(),
            enabled: true,
            vertical: false,
        });
        self.sel_dest = self.draft.streaming.destinations.len() - 1;
    }

    /// Record & stream › Streaming for a show that only records: what streaming
    /// would add, and one way to start (nothing about it shows on the desk
    /// until then).
    fn streaming_empty(&mut self, ui: &mut egui::Ui) {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            ui.set_max_width(520.0);
            ui.label(RichText::new("Nowhere to stream to yet").size(TEXT_HEADING).color(TEXT_STRONG()));
            ui.add_space(6.0);
            ui.add(egui::Label::new(RichText::new("This show records only, so the Show screen shows nothing about streaming. Add where to go live (YouTube, Twitch, Facebook, Kick, any RTMP server or an SRT receiver) and Go live appears beside Record.").color(TEXT_DIM())).wrap());
            ui.add_space(14.0);
            let add = ui.add(egui::Button::new(RichText::new("＋ Add a destination").size(TEXT_STATE).color(Color32::WHITE)).fill(ACCENT_FILL()).min_size(vec2(220.0, 40.0)));
            let mut picked = None;
            egui::Popup::from_toggle_button_response(&add).show(|ui| {
                ui.set_min_width(220.0);
                for s in Service::ALL {
                    if ui.add(egui::Button::new(RichText::new(s.label()).size(TEXT_BODY)).frame(false).min_size(vec2(210.0, 30.0))).clicked() {
                        picked = Some(s);
                        ui.close();
                    }
                }
            });
            if let Some(s) = picked {
                self.add_destination(s);
            }
            ui.add_space(14.0);
            ui.add(egui::Label::new(RichText::new("Once there's a destination, this page also has Scheduled stream: set the next show up ahead and go live by itself at the start time.").size(TEXT_BODY).color(TEXT_DIM())).wrap());
        });
    }

    // ---- Diagnostics ----------------------------------------------------------------

    fn save_report(&mut self, path: &Path, info: &SettingsContext) {
        let devices: Vec<String> = self
            .video
            .iter()
            .map(|d| format!("Video: {} {}", d.name, d.summary))
            .chain(self.audio.iter().map(|d| format!("Audio: {} {}", d.name, d.summary)))
            .collect();
        let report = crate::report::Report { cfg: &self.draft, facts: &info.engine_facts, devices: &devices, log: crate::logging::path() };
        self.message = Some(match report.write(path) {
            Ok(()) => {
                crate::logging::reveal_file(path);
                self.report_saved = Some(path.to_path_buf());
                (format!("Saved {}. Send it by email or attach it to your message.", path.display()), false)
            }
            Err(e) => (format!("Couldn't save the report: {e:#}"), true),
        });
    }

    fn diagnostics(&mut self, ui: &mut egui::Ui, info: &SettingsContext) {
        title(ui, "Diagnostics", "What Cutaway is using, the devices and video formats on this computer, and the log.");
        egui::Grid::new("facts").num_columns(2).spacing(TABLE_GAP).show(ui, |ui| {
            label(ui, "Version");
            ui.label(format!("Cutaway {}", env!("CARGO_PKG_VERSION")));
            ui.end_row();
            label(ui, "Settings file");
            row(ui, |ui| match &info.config_path {
                Some(p) => {
                    path_text(ui, p);
                    if ui.small_button("Show").clicked() {
                        crate::logging::reveal_file(p);
                    }
                }
                None => hint(ui, "Demo mode: settings aren't saved."),
            });
            ui.end_row();
            label(ui, "Log file");
            row(ui, |ui| {
                path_text(ui, &crate::logging::path());
                if ui.small_button("Show").clicked() {
                    crate::logging::reveal();
                }
            });
            ui.end_row();
            label(ui, "Problem report");
            ui.vertical(|ui| {
                if ui.button("Save a problem report…").clicked() {
                    picks::start_save(ui.ctx(), "problem-report", ("Zip", &["zip"]), crate::report::file_name());
                }
                if let Some(path) = picks::take_one("problem-report") {
                    self.save_report(&path, info);
                }
                if let (Some(saved), Some(to)) = (&self.report_saved, crate::crash::support_address()) {
                    row(ui, |ui| {
                        ui.label("Report saved");
                        if ui.button("Email it").on_hover_text(crate::ui::EMAIL_IT.replace("{to}", to)).clicked() {
                            if let Err(e) = crate::crash::write_email(crate::crash::Mail::Problem, Some(saved)) {
                                self.message = Some((e, true));
                            }
                        }
                    });
                }
                hint(ui, "One .zip to send when something goes wrong: the log, the last recording's note, your settings and devices. Stream keys and passwords are taken out.");
            });
            ui.end_row();
            label(ui, "Your data");
            ui.vertical(|ui| {
                let busy = info.recording || info.streaming;
                let r = ui.add_enabled(!busy && info.config_path.is_some(), egui::Button::new("Remove my settings and keys…"));
                if r.clicked() {
                    self.confirm_forget = true;
                }
                if busy {
                    r.on_disabled_hover_text("Stop recording and streaming first");
                }
                hint(ui, "Everything Cutaway keeps about you on this computer goes, and Cutaway closes. Recordings stay.");
            });
            ui.end_row();
            for (k, v) in &info.engine_facts {
                // (Some are named after a source.)
                let name = shorten(ui, k, egui::TextStyle::Body.resolve(ui.style()), 300.0);
                ui.scope(|ui| label(ui, &name)).response.on_hover_text(k);
                ui.add(egui::Label::new(v).wrap());
                ui.end_row();
            }
        });
        ui.add_space(12.0);
        // What the command line's --list-devices and --probe-encoders print, as buttons.
        row(ui, |ui| {
            subtitle(ui, "Devices");
            if ui.small_button("List devices again").on_hover_text("Look for cameras, capture cards and audio inputs plugged in since (as --list-devices does)").clicked() {
                devices::refresh_catalog();
            }
            let all: Vec<String> = self.video.iter().map(|d| format!("Video: {} {}", d.name, d.summary)).chain(self.audio.iter().map(|d| format!("Audio: {} {}", d.name, d.summary))).collect();
            if ui.small_button("Copy").clicked() {
                ui.ctx().copy_text(all.join("\n"));
                self.message = Some(("Devices copied to the clipboard".into(), false));
            }
        });
        for (title_text, list) in [("Video", &self.video), ("Audio", &self.audio)] {
            ui.label(RichText::new(title_text).strong());
            if list.is_empty() {
                hint(ui, "none found");
            }
            for d in list {
                ui.label(format!("• {}", d.name));
                if !d.summary.is_empty() {
                    ui.label(RichText::new(format!("    {}", d.summary)).size(TEXT_BODY).color(TEXT_DIM()));
                }
            }
            ui.add_space(4.0);
        }
        ui.add_space(12.0);
        row(ui, |ui| {
            subtitle(ui, "Formats this computer can use");
            let testing = self.encoder_testing && self.encoder_test.lock_ok().is_none();
            if ui.add_enabled(!testing, egui::Button::new(if testing { "Checking…" } else { "Check formats" }).small()).on_hover_text("Which kinds of video and sound file this computer can make, NDI and the graphics card (as --probe-encoders does)").clicked() {
                *self.encoder_test.lock_ok() = None;
                self.encoder_testing = true;
                let out = self.encoder_test.clone();
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    *out.lock_ok() = Some(crate::engine::encode::probe_report());
                    ctx.request_repaint();
                });
            }
        });
        match self.encoder_test.lock_ok().clone() {
            Some(lines) => {
                for l in lines {
                    ui.label(RichText::new(l).size(TEXT_BODY));
                }
            }
            None if self.encoder_testing => hint(ui, "Looking (it takes a few seconds)…"),
            None => hint(ui, "Press Check formats to see what recording and streaming can use on this computer."),
        }
        ui.add_space(12.0);
        row(ui, |ui| {
            subtitle(ui, "Log");
            if ui.small_button("Copy").clicked() {
                let text: Vec<String> = info.log.iter().map(|l| format!("{} {:?} {}", l.time, l.level, l.text)).collect();
                ui.ctx().copy_text(text.join("\n"));
                self.message = Some(("Log copied to the clipboard".into(), false));
            }
        });
        egui::Frame::new().fill(BG()).inner_margin(CARD_TIGHT).corner_radius(CORNER).show(ui, |ui| {
            ui.set_width(ui.available_width());
            if info.log.is_empty() {
                hint(ui, "empty");
            }
            for l in info.log.iter().rev().take(80) {
                let color = match l.level {
                    LogLevel::Info => TEXT_DIM(),
                    LogLevel::Warning => AMBER(),
                    LogLevel::Error => ERROR(),
                };
                ui.label(RichText::new(format!("{}  {}", l.time, l.text)).monospace().size(TEXT_BODY).color(color));
            }
        });
    }
}

// ---- widgets ---------------------------------------------------------------------------

/// What a page is for, in a line (the tab above names it).
pub(super) fn title(ui: &mut egui::Ui, _text: &str, sub: &str) {
    ui.add(egui::Label::new(RichText::new(sub).color(TEXT_DIM())).wrap());
    ui.add_space(10.0);
}

/// The rows under an input's Advanced fold that aren't as a new input has
/// them, by name (`max`: how many channels its device offers). A device
/// with one channel captured as one isn't a change.
pub(super) fn input_advanced_changed(a: &AudioConfig, max: u32) -> Vec<&'static str> {
    let d = AudioConfig::default();
    let mono_device = max == 1 && (a.channels, a.program_left, a.program_right) == (1, 1, 1);
    let mut out = Vec::new();
    if a.channels != d.channels && !mono_device {
        out.push("Channels to capture");
    }
    if (a.program_left, a.program_right) != (d.program_left, d.program_right) && !mono_device {
        out.push("Program left / right");
    }
    if a.duck != d.duck {
        out.push("Duck under voices");
    }
    if a.automix != d.automix {
        out.push("Auto-mix");
    }
    if a.split_channels != d.split_channels {
        out.push("One file per channel");
    }
    out
}

/// A file's place on Diagnostics, on more lines when it's long, with room
/// for the button after it.
fn path_text(ui: &mut egui::Ui, path: &std::path::Path) {
    // (On one line, cut in its middle: a long one wrapped over several lines
    // ran into the row below on a page's first frame. Hover has all of it.)
    let full = path.display().to_string();
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let shown = shorten(ui, &full, font, (ui.available_width() - 70.0).max(100.0));
    let r = ui.add(egui::Label::new(RichText::new(&shown).monospace().color(TEXT_DIM())).truncate());
    if shown != full {
        r.on_hover_text(full);
    }
}

/// `text` cut with … in its middle where it's wider than `width`, for a name
/// that would otherwise push what's beside it out of the window. Its end
/// stays: "CamStream 4K 2" and "CamStream 4K 3" differ there.
pub(crate) fn shorten(ui: &egui::Ui, text: &str, font: egui::FontId, width: f32) -> String {
    let painter = ui.painter();
    cut_middle(text, width, &|t| painter.layout_no_wrap(t.to_string(), font.clone(), Color32::WHITE).size().x)
}

/// `shorten`, given how wide a text is. The end that stays is the last word
/// or words, as far as they fit in under half the room (or, with a long last
/// word, its last letters).
fn cut_middle(text: &str, width: f32, wide: &dyn Fn(&str) -> f32) -> String {
    if wide(text) <= width {
        return text.to_string();
    }
    let chars: Vec<char> = text.trim().chars().collect();
    let part = |r: &[char]| r.iter().collect::<String>();
    let room = (width - wide("…")).max(0.0);
    // The most letters from the end that fit in their share…
    let share = room * 0.45;
    let mut end = 0;
    while end + 1 < chars.len() && wide(&part(&chars[chars.len() - end - 1..])) <= share {
        end += 1;
    }
    // …from the start of a word, if one starts there.
    let tail = &chars[chars.len() - end..];
    let end = tail.iter().position(|c| c.is_whitespace()).map_or(end, |at| end - at);
    let tail = part(&chars[chars.len() - end..]);
    let with = |start: usize| format!("{}…{tail}", part(&chars[..start]).trim_end());
    // The most from the start that fits beside it.
    let (mut fits, mut over) = (0, chars.len() - end);
    while fits + 1 < over {
        let try_ = (fits + over) / 2;
        if wide(&with(try_)) <= width { fits = try_ } else { over = try_ }
    }
    with(fits)
}

/// A name at most `width` wide: a longer one is cut in its middle (see
/// `shorten`), with all of it on hover, so what comes after it keeps its place.
pub(super) fn short_label(ui: &mut egui::Ui, text: RichText, width: f32) -> egui::Response {
    let width = width.max(40.0);
    let whole = egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Body);
    let Some(format) = whole.job.sections.first().map(|s| s.format.clone()).filter(|_| whole.size().x > width) else {
        return ui.add(egui::Label::new(whole));
    };
    let shown = shorten(ui, whole.text(), format.font_id.clone(), width);
    let cut = ui.painter().layout_job(egui::text::LayoutJob::single_section(shown, format));
    ui.add(egui::Label::new(cut)).on_hover_text(whole.text())
}

/// A dropdown of names, `width` wide or a little more (`most`) for a long
/// one, which is then cut (see `shorten`) with all of it on hover. (On its own a
/// dropdown grows with the name, and pushes what's after it away.)
pub(super) fn dropdown<R>(ui: &mut egui::Ui, id: impl std::hash::Hash + std::fmt::Debug, picked: &str, width: f32, most: f32, list: impl FnOnce(&mut egui::Ui) -> R) -> egui::Response {
    let (width, most) = (fit(ui, width), fit(ui, most));
    let shown = dropdown_text(ui, picked, most);
    let cut = shown != picked;
    let r = egui::ComboBox::from_id_salt(id).selected_text(shown).width(width).show_ui(ui, list).response;
    if cut { r.on_hover_text(picked) } else { r }
}

/// What a dropdown at most `most` wide shows of the name picked in it.
fn dropdown_text(ui: &egui::Ui, picked: &str, most: f32) -> String {
    let s = ui.spacing();
    let room = most - s.button_padding.x * 2.0 - s.icon_width - s.icon_spacing * 2.0;
    shorten(ui, picked, egui::TextStyle::Button.resolve(ui.style()), room)
}

/// The file picked in a row, before its Choose… and Clear buttons: a long
/// name is cut to leave them room.
pub(super) fn file_text(ui: &mut egui::Ui, name: String) {
    let room = ui.available_width() - 170.0;
    short_label(ui, RichText::new(name), room);
}

/// Names to tick in a table's cell, side by side, on as many lines as they
/// need. (Straight in the cell, only the first line counts towards the
/// row's height and the rest is drawn over the next row.) `body` is given
/// the most a name can take, for `tick_name`.
pub(super) fn tick_names(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui, f32)) {
    ui.vertical(|ui| {
        let room = ui.available_width() - ui.spacing().icon_width - ui.spacing().icon_spacing * 2.0;
        ui.horizontal_wrapped(|ui| body(ui, room));
    });
}

pub(super) fn tick_name(ui: &mut egui::Ui, on: &mut bool, name: &str, room: f32) -> egui::Response {
    let shown = shorten(ui, name, egui::TextStyle::Button.resolve(ui.style()), room);
    let cut = shown != name;
    let r = ui.tick_box(on, shown);
    if cut { r.on_hover_text(name) } else { r }
}

/// For a grey card (a frame filled with RAISED): the fill of buttons and
/// dropdowns is that same grey, so on the card they get a lighter one. Call
/// it first thing inside the frame.
pub(super) fn on_card(ui: &mut egui::Ui) {
    let v = &mut ui.visuals_mut().widgets.inactive;
    v.weak_bg_fill = LINE();
}

/// What a list's row says, laid out `width` wide (with a button's
/// margins), so the row can be made to fit it.
pub(super) fn row_text(ui: &egui::Ui, text: RichText, width: f32) -> Arc<egui::Galley> {
    egui::WidgetText::from(text).into_galley(ui, Some(egui::TextWrapMode::Wrap), width - ui.spacing().button_padding.x * 2.0, egui::TextStyle::Button)
}

/// A slider for a share (0.4) shown as a percentage by `show` (given 40).
/// Its box reads what's typed the same way, so typing 40 means 40%.
fn shown_as_percent<'a, N: egui::emath::Numeric>(value: &'a mut N, range: std::ops::RangeInclusive<N>, show: impl Fn(f64) -> String + 'a) -> egui::Slider<'a> {
    let now = value.to_f64();
    // (Clicking in the box and out again reads its text too: untouched, it
    // means the value as it is, not the rounded one it shows.)
    let untouched = show(now * 100.0);
    egui::Slider::new(value, range)
        .custom_formatter(move |v, _| show(v * 100.0))
        // (Given as it will be kept: were it a hair off the kept value, the box
        // would rewrite its text after every key, and the next key land in that.)
        .custom_parser(move |text| if text == untouched { Some(now) } else { typed_percent(text).map(|v| N::from_f64(v).to_f64()) })
}

/// What's typed in a percentage's box, as a share: "40", "40%" and "40% of
/// the picture" are all 0.4. A comma is a decimal point ("12,5"): no
/// percentage here gets to a thousand.
fn typed_percent(text: &str) -> Option<f64> {
    let number: String = text.chars().filter(|c| !c.is_whitespace()).map(|c| match c { '\u{2212}' => '-', ',' => '.', c => c }).take_while(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+')).collect();
    number.parse::<f64>().ok().map(|v| v / 100.0)
}

/// A share as a whole percentage, with `after` following it: "40%", or "40%
/// of the picture".
pub(super) fn percent<'a, N: egui::emath::Numeric>(value: &'a mut N, range: std::ops::RangeInclusive<N>, after: &'a str) -> egui::Slider<'a> {
    shown_as_percent(value, range, move |v| format!("{v:.0}%{after}"))
}

/// The same for places and amounts set finely: "40%", or "12.5%".
pub(super) fn fine_percent<'a, N: egui::emath::Numeric>(value: &'a mut N, range: std::ops::RangeInclusive<N>) -> egui::Slider<'a> {
    shown_as_percent(value, range, |v| {
        let v = (v * 10.0).round() / 10.0;
        format!("{v}%")
    })
}

/// A share either side of none: "+20", "-20".
pub(super) fn plus_minus<'a, N: egui::emath::Numeric>(value: &'a mut N, range: std::ops::RangeInclusive<N>) -> egui::Slider<'a> {
    shown_as_percent(value, range, |v| format!("{v:+.0}"))
}

/// A part of a page that folds away, with how it's set when folded.
pub(super) fn part<R>(ui: &mut egui::Ui, id: impl std::hash::Hash + std::fmt::Debug, name: &str, state: &str, open: bool, body: impl FnOnce(&mut egui::Ui) -> R) -> Option<R> {
    let mut job = egui::text::LayoutJob::default();
    job.append(name, 0.0, egui::TextFormat::simple(egui::FontId::proportional(TEXT_HEADING), TEXT_STRONG()));
    if !state.is_empty() {
        job.append(&format!("   {state}"), 0.0, egui::TextFormat::simple(egui::FontId::proportional(TEXT_BODY), TEXT_DIM()));
    }
    // (Kept to the page's width: how it's set can be a long list of names.)
    job.wrap = egui::text::TextWrapping::truncate_at_width((ui.available_width() - ui.spacing().indent - ui.spacing().button_padding.x).max(100.0));
    let heading = ui.painter().layout_job(job);
    let cut = heading.elided;
    let mut header = egui::CollapsingHeader::new(heading).default_open(open);
    let opening = ui.make_persistent_id(("opening", &id));
    if help::take_open_part(&format!("{id:?}")) {
        header = header.open(Some(true));
        ui.data_mut(|d| d.insert_temp(opening, true));
    }
    let r = header.id_salt(id).show(ui, |ui| {
        ui.add_space(4.0);
        FOLDS.set(FOLDS.get() + 1);
        let r = body(ui);
        FOLDS.set(FOLDS.get() - 1);
        ui.add_space(6.0);
        r
    });
    // Asked for from somewhere else: the page scrolls to it, all the while
    // it unfolds (it can only scroll as far as there's a page yet).
    if ui.data(|d| d.get_temp::<bool>(opening)).is_some() {
        r.header_response.scroll_to_me(Some(Align::TOP));
        if r.openness >= 1.0 && !ui.ctx().will_discard() {
            ui.data_mut(|d| d.remove::<bool>(opening));
        }
    }
    if cut {
        r.header_response.on_hover_text(state);
    }
    ui.add_space(4.0);
    r.body_returned
}

/// Record & stream › Quality and files, For editing: what each recording
/// saves for a video editor with these two choices, in one line. It says
/// what engine/take.rs writes when a take ends: with Editor timelines,
/// "<take>.fcpxml" and "<take> (Premiere).xml"; with DaVinci Resolve,
/// "<take> (Resolve).lua" (with the cut list either way). Open in Resolve
/// on a recording without that file writes it then, from the Premiere
/// timeline (engine/sessions.rs, prepare_resolve_take).
pub(super) fn editing_saves(timelines: bool, resolve: bool) -> &'static str {
    match (timelines, resolve) {
        (true, true) => "With these choices each recording saves: a timeline for Final Cut Pro and DaVinci Resolve (.fcpxml), a timeline for Premiere Pro (.xml), and the file Cutaway's Resolve script builds a project from (.lua).",
        (true, false) => "With these choices each recording saves: a timeline for Final Cut Pro and DaVinci Resolve (.fcpxml) and a timeline for Premiere Pro (.xml). Open in Resolve still works: it makes the Resolve script's file from the Premiere timeline when you press it.",
        (false, true) => "With these choices each recording saves: the file Cutaway's Resolve script builds a project from (.lua), with your cuts. No timelines for Final Cut Pro or Premiere Pro.",
        (false, false) => "With these choices each recording saves no timeline and no Resolve file: only the video and sound files, so an editor starts without your cuts.",
    }
}

pub(super) fn subtitle(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text.to_uppercase()).size(TEXT_BODY).strong().color(TEXT_DIM()).extra_letter_spacing(1.0));
    ui.add_space(2.0);
}

/// The width every setting's name takes, so rows line up down a page and
/// from page to page. (In a fold it's less by what the fold is set in, so the
/// settings themselves still start at the same place.)
const LABEL_W: f32 = 214.0;

/// How wide the list on the left of a page is.
const LIST_W: f32 = 220.0;

/// The list's width here: a narrow page leaves more for what's beside it.
pub(super) fn list_width() -> f32 {
    if narrow_page() && !stacked_page() { 170.0 } else { LIST_W }
}

thread_local! {
    /// How many folds (`part`) what's being drawn is inside.
    static FOLDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

thread_local! {
    /// How wide the page being drawn is.
    static PAGE_W: std::cell::Cell<f32> = const { std::cell::Cell::new(1000.0) };
}

/// Notes how wide the page about to be drawn is: a small window at a big
/// interface size has room for only two thirds of what the pages were laid
/// out for (about 908, in the smallest window at 100%).
pub(crate) fn note_page_width(ui: &egui::Ui) {
    PAGE_W.set(ui.available_width());
}

/// How wide the page is.
pub(super) fn page_width() -> f32 {
    PAGE_W.get()
}

/// The page is narrower than it was laid out for: a setting's row goes on to
/// another line where it would run past the edge.
pub(crate) fn narrow_page() -> bool {
    PAGE_W.get() < 890.0
}

/// So narrow that the settings go under the page's list, not beside it.
fn stacked_page() -> bool {
    PAGE_W.get() < 700.0
}

/// A row of controls: on one line, or on as many as a narrow page needs.
pub(crate) fn row<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<R> {
    if narrow_page() {
        // (From the top of its place in a table: centred there, a second line
        // would run into the setting below.)
        ui.vertical(|ui| ui.horizontal_wrapped(add)).inner
    } else {
        ui.horizontal(add)
    }
}

/// Words in a table's last column, on more lines where a narrow page ends.
/// (Not on a wide one: the first time a table is drawn it hasn't its columns'
/// widths yet, and they would wrap to a sliver for a moment.)
pub(crate) fn cell_words(ui: &mut egui::Ui, words: &str) {
    if narrow_page() {
        ui.add(egui::Label::new(words).wrap());
    } else {
        ui.label(words);
    }
}

/// Between two sliders in a `row`: a narrow page puts the second under the
/// first. (egui doesn't move a slider to the next line by itself.)
pub(super) fn or_below(ui: &mut egui::Ui) {
    if narrow_page() {
        ui.end_row();
    }
}

/// How wide a dropdown is: `width`, or what a narrow page has left for it.
pub(super) fn fit(ui: &egui::Ui, width: f32) -> f32 {
    if narrow_page() { width.min(ui.available_width().max(80.0)) } else { width }
}

/// A table that can't wrap: on a narrow page it scrolls sideways, with its
/// bar always in view, so its last columns can be reached.
pub(super) fn wide_table<R>(ui: &mut egui::Ui, id: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    if !narrow_page() {
        return add(ui);
    }
    // (In it, everything is as on a wide page.)
    let page = PAGE_W.replace(1000.0);
    let r = ui.scope(|ui| {
        ui.spacing_mut().scroll = always_shown_bar();
        egui::ScrollArea::horizontal()
            .id_salt(id)
            .show(ui, |ui| {
                ui.set_max_width(890.0);
                add(ui)
            })
            .inner
    });
    PAGE_W.set(page);
    r.inner
}

/// A page's list and the settings of what's picked in it: side by side, or
/// one over the other on a very narrow page.
pub(super) fn list_and_settings<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<R> {
    if stacked_page() {
        ui.vertical(add)
    } else {
        ui.horizontal_top(add)
    }
}

/// The list in `list_and_settings`. (Over the settings it scrolls in a low
/// box, so they start in view.)
pub(super) fn page_list<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    if !stacked_page() {
        return ui.vertical(add).inner;
    }
    ui.scope(|ui| {
        ui.spacing_mut().scroll = always_shown_bar();
        egui::ScrollArea::vertical().id_salt("page_list").max_height(170.0).show(ui, add).inner
    })
    .inner
}

fn label_width(ui: &egui::Ui) -> f32 {
    // (On a narrow page a longer name takes two lines.)
    (if narrow_page() { LABEL_W * 0.8 } else { LABEL_W }) - ui.spacing().indent * FOLDS.get() as f32
}

/// How much larger Settings' text is than the main window's.
const TEXT_SCALE: f32 = 1.12;

/// Settings' look: the window's, with larger text, and rows as tall as a
/// button from the start. (egui starts a row lower than that, so whatever
/// came before the first button or number in it sat 3 or 4 pixels too high.)
fn page_style(ctx: &egui::Context, normal: &egui::Style) -> egui::Style {
    let mut s = normal.clone();
    for f in s.text_styles.values_mut() {
        f.size = (f.size * TEXT_SCALE * 2.0).round() / 2.0;
    }
    s.spacing.interact_size.y = button_height(ctx, &s);
    // A slider's knob grows with its row: narrower for its height, it's as
    // wide as everywhere else.
    s.visuals.handle_shape = egui::style::HandleShape::Rect { aspect_ratio: 0.55 };
    // Long lists show as much as fits above or below any place in the window.
    s.spacing.combo_height = (ctx.content_rect().height() * 0.5 - 40.0).clamp(200.0, 420.0);
    s
}

/// How tall a button (a dropdown, a number, a box to type in) is.
pub(crate) fn button_height(ctx: &egui::Context, s: &egui::Style) -> f32 {
    let font = egui::TextStyle::Button.resolve(s);
    (ctx.fonts_mut(|f| f.row_height(&font)) + s.spacing.button_padding.y * 2.0).ceil()
}

/// A scroll bar that's there whenever there's more to see, not only under
/// the mouse.
pub(super) fn always_shown_bar() -> egui::style::ScrollStyle {
    egui::style::ScrollStyle { floating_width: 5.0, floating_allocated_width: 9.0, dormant_background_opacity: 0.4, dormant_handle_opacity: 0.6, ..egui::style::ScrollStyle::floating() }
}

/// The size of a box to type in, `width` wide and as tall as its row.
pub(super) fn box_size(ui: &egui::Ui, width: f32) -> egui::Vec2 {
    let width = if narrow_page() { width.min(ui.available_width().max(60.0)) } else { width };
    vec2(width, ui.spacing().interact_size.y)
}

/// A tick box with no words of its own. (It's as wide as it's tall: as tall
/// as a row, its box would start to the right of the others.)
pub(super) fn tick(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let row = std::mem::replace(&mut ui.spacing_mut().interact_size.y, 20.0);
    let r = ui.tick_box(on, "");
    ui.spacing_mut().interact_size.y = row;
    r
}

/// A setting's name, with an ⓘ that explains it (on hover) when there's
/// more to say.
pub(super) fn label(ui: &mut egui::Ui, text: &str) {
    let help = help::get(text);
    let width = label_width(ui);
    ui.allocate_ui_with_layout(box_size(ui, width), Layout::left_to_right(Align::Center), |ui| {
        ui.set_min_width(width);
        ui.spacing_mut().item_spacing.x = 5.0;
        let words = RichText::new(text).color(TEXT_LABEL());
        // (A narrow page has less room for it: a long one takes two lines.)
        let words = if narrow_page() { egui::WidgetText::from(words).into_galley(ui, Some(egui::TextWrapMode::Wrap), width - 20.0, egui::TextStyle::Body).into() } else { egui::WidgetText::from(words) };
        let r = ui.add(egui::Label::new(words).selectable(false).sense(egui::Sense::hover()));
        if let Some((glow, first)) = help::lit(text) {
            // Found with ⌘K search: scrolled to, and lit for a moment.
            if first {
                r.scroll_to_me(Some(Align::Center));
            }
            ui.painter().rect_filled(r.rect.expand2(vec2(6.0, 3.0)), CORNER_SMALL, ACCENT().gamma_multiply(0.45 * glow));
            ui.ctx().request_repaint();
        }
        if let Some(h) = help {
            // The name explains itself after a moment; the ⓘ straight away.
            r.on_hover_ui(|ui| help_text(ui, h));
            let i = info_icon(ui);
            if i.hovered() {
                egui::Tooltip::for_widget(&i).gap(8.0).show(|ui| help_text(ui, h));
            }
        }
    });
}

fn help_text(ui: &mut egui::Ui, text: &str) {
    ui.set_max_width(360.0);
    ui.label(RichText::new(text).size(TEXT_STATE));
}

/// A table's column heading, explained on hover like a setting's name.
pub(super) fn column_head(ui: &mut egui::Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(RichText::new(text).color(TEXT_DIM()).size(TEXT_BODY));
        if let Some(h) = help::get(text) {
            let i = info_icon(ui);
            if i.hovered() {
                egui::Tooltip::for_widget(&i).gap(8.0).show(|ui| help_text(ui, h));
            }
        }
    });
}

/// A small ⓘ.
pub(super) fn info_icon(ui: &mut egui::Ui) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(15.0, 15.0), egui::Sense::hover());
    let c = if resp.hovered() { ACCENT() } else { PLACEHOLDER() };
    let p = ui.painter();
    p.circle_stroke(rect.center(), 6.5, egui::Stroke::new(1.1, c));
    p.text(rect.center() + vec2(0.0, 0.5), egui::Align2::CENTER_CENTER, "i", egui::FontId::proportional(TEXT_SMALL), c);
    resp
}

/// A checkbox that explains itself on hover (when there's more to say).
pub(super) fn check(ui: &mut egui::Ui, value: &mut bool, text: impl Into<egui::WidgetText>) -> egui::Response {
    let text: egui::WidgetText = text.into();
    let help = help::get(text.text());
    let r = ui.tick_box(value, text);
    match help {
        Some(h) => r.on_hover_ui(|ui| help_text(ui, h)),
        None => r,
    }
}

pub(super) fn hint(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).size(TEXT_BODY).color(TEXT_DIM())).wrap());
}

pub(super) fn short_audio_device(device: &str) -> String {
    match device {
        "test" => "Test tone".into(),
        d => short_device(d),
    }
}

pub(super) fn short_device(device: &str) -> String {
    match device {
        "test" => "Test picture".into(),
        d if d.starts_with("test:") => format!("Test picture ({})", crate::media::testsrc::pattern_label(&d[5..]).to_lowercase()),
        d if crate::platform::capture::is_screen(d) => crate::platform::capture::ScreenTarget::parse(d).map(|t| t.describe()).unwrap_or_default(),
        "default" => "System default".into(),
        "media" => "Media player".into(),
        "pads" => "Sound pads".into(),
        d if d.starts_with("source:") => format!("Sound from {}", d[7..].trim()),
        d if d.starts_with("app:") => format!("Sound from {}", d[4..].trim()),
        d if d.starts_with("ndi:") => format!("NDI {}", d[4..].trim()),
        d if d.starts_with("frame:") => format!("Close-up that follows people, from {}", d[6..].trim()),
        d if d.starts_with("vptz:") => format!("Close-up you aim, from {}", d[5..].trim()),
        d if d.starts_with("guest:") => "Remote guest (link)".into(),
        d if d.starts_with("guest-screen:") => "Guest's screen".into(),
        d if d.starts_with("phone:") => "Phone camera".into(),
        d if d.starts_with("srt-in:") => format!("SRT input :{}", d[7..].split('?').next().unwrap_or("")),
        d if d.starts_with("rtmp-in:") => format!("RTMP input :{}", d[8..].split('/').next().unwrap_or("")),
        d => d.chars().take(28).collect(),
    }
}

/// The gaps in a page's settings (name on the left, setting on the right)
/// and in its tables: the same on every page.
pub(super) const FORM_GAP: [f32; 2] = [16.0, 10.0];
pub(super) const TABLE_GAP: [f32; 2] = [12.0, 8.0];

/// What the buttons on a row of a table can ask for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum RowEdit {
    Up,
    Down,
    Remove,
}

/// The same small buttons at the end of every row that can move or go
/// (row `i` of `n`): ↑, ↓ (when `movable`) and ✕, in that order in a row
/// filled from the right too.
pub(super) fn row_buttons(ui: &mut egui::Ui, i: usize, n: usize, movable: bool) -> Option<RowEdit> {
    let mut edit = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let mut buttons = [(RowEdit::Up, "↑", "Move up", i > 0), (RowEdit::Down, "↓", "Move down", i + 1 < n), (RowEdit::Remove, "✕", "Remove", true)];
        if ui.layout().prefer_right_to_left() {
            buttons.reverse();
        }
        for (what, text, tip, can) in buttons {
            if (movable || what == RowEdit::Remove) && ui.add_enabled(can, egui::Button::new(text).small()).on_hover_text(tip).clicked() {
                edit = Some(what);
            }
        }
    });
    edit
}

/// Do what a row's buttons asked to `list` (`i`: the row).
pub(super) fn apply_row_edit<T>(list: &mut Vec<T>, i: usize, edit: RowEdit) {
    match edit {
        RowEdit::Up if i > 0 && i < list.len() => list.swap(i, i - 1),
        RowEdit::Down if i + 1 < list.len() => list.swap(i, i + 1),
        RowEdit::Remove if i < list.len() => {
            list.remove(i);
        }
        _ => {}
    }
}

/// What the buttons under a list can ask for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ListEdit {
    Add,
    Duplicate,
    Remove,
    Up,
    Down,
}

/// The same buttons under every list in Settings, in the same order:
/// ＋ Add (`add`: its label, or None when the list has buttons of its own
/// for that), Duplicate, Remove, ↑, ↓. Put a list's special buttons after.
pub(super) fn list_buttons(ui: &mut egui::Ui, n: usize, sel: usize, add: Option<&str>) -> Option<ListEdit> {
    let mut edit = None;
    if let Some(label) = add {
        if ui.button(label).clicked() {
            edit = Some(ListEdit::Add);
        }
    }
    if ui.add_enabled(n > 0, egui::Button::new("Duplicate")).clicked() {
        edit = Some(ListEdit::Duplicate);
    }
    if ui.add_enabled(n > 0, egui::Button::new("Remove")).on_hover_text("Undo puts it back").clicked() {
        edit = Some(ListEdit::Remove);
    }
    // (↑ and ↓ stay together: both go to the next line when there's only room for one.)
    let arrow = |t: &str| ui.painter().layout_no_wrap(t.to_string(), egui::TextStyle::Button.resolve(ui.style()), Color32::WHITE).size().x + ui.spacing().button_padding.x * 2.0;
    if ui.layout().main_wrap() && ui.available_size_before_wrap().x < arrow("↑") + arrow("↓") + ui.spacing().item_spacing.x {
        ui.end_row();
    }
    if ui.add_enabled(n > 0 && sel > 0, egui::Button::new("↑")).on_hover_text("Move up").clicked() {
        edit = Some(ListEdit::Up);
    }
    if ui.add_enabled(n > 0 && sel + 1 < n, egui::Button::new("↓")).on_hover_text("Move down").clicked() {
        edit = Some(ListEdit::Down);
    }
    edit
}

/// "Remove {name}?", asked under a list only when something uses what's
/// being removed (`used`: where, in a sentence). Some(true): remove it;
/// Some(false): keep it.
pub(super) fn remove_question(ui: &mut egui::Ui, name: &str, used: &str) -> Option<bool> {
    let mut answer = None;
    egui::Frame::new().fill(ERROR_SOFT()).corner_radius(CORNER).inner_margin(CARD).show(ui, |ui| {
        ui.label(RichText::new(format!("Remove {name}?")).strong().color(TEXT_STRONG()));
        hint(ui, used);
        ui.horizontal(|ui| {
            if ui.add(egui::Button::new(RichText::new("Remove").color(Color32::WHITE)).fill(ERROR_FILL())).on_hover_text("Undo puts it back").clicked() {
                answer = Some(true);
            }
            if ui.button("Cancel").clicked() {
                answer = Some(false);
            }
        });
    });
    answer
}

/// Do what a list's buttons asked, keeping `sel` on the same item. `new`
/// makes the item for ＋ Add (None: nothing), `copy` the copy for Duplicate
/// (given the item and the list, to name it); an added item goes after the
/// picked one if `add_after`, otherwise last. True if the list changed.
pub(super) fn apply_list_edit<T>(list: &mut Vec<T>, sel: &mut usize, edit: ListEdit, add_after: bool, new: impl FnOnce(&[T]) -> Option<T>, copy: impl FnOnce(&T, &[T]) -> T) -> bool {
    let n = list.len();
    let at = (*sel).min(n.saturating_sub(1));
    match edit {
        ListEdit::Add => {
            let Some(item) = new(list) else { return false };
            let to = if add_after && n > 0 { at + 1 } else { n };
            list.insert(to, item);
            *sel = to;
        }
        ListEdit::Duplicate if n > 0 => {
            let item = copy(&list[at], list);
            list.insert(at + 1, item);
            *sel = at + 1;
        }
        ListEdit::Remove if n > 0 => {
            list.remove(at);
            *sel = at.min(list.len().saturating_sub(1));
        }
        ListEdit::Up if at > 0 => {
            list.swap(at, at - 1);
            *sel = at - 1;
        }
        ListEdit::Down if at + 1 < n => {
            list.swap(at, at + 1);
            *sel = at + 1;
        }
        _ => return false,
    }
    true
}

pub(super) fn unique(existing: Vec<String>, base: &str) -> String {
    let taken = |n: &str| existing.iter().any(|e| e.eq_ignore_ascii_case(n));
    if !taken(base) && !base.is_empty() {
        return base.to_string();
    }
    (2..).map(|i| format!("{base} {i}")).find(|n| !taken(n)).unwrap()
}

/// A camera is remembered by its system ID as well as its name, so
/// cameras with the same name ("CamStream 4K", "CamStream 4K (2)") each
/// stay the one that was picked.
pub(super) fn video_device_combo(ui: &mut egui::Ui, value: &mut String, id: &mut String, devices: &[DeviceInfo]) {
    let current = crate::devices::chosen(value, id, devices);
    let shown = current.map(|d| d.name.clone()).unwrap_or_else(|| short_device(value));
    let before = value.clone();
    dropdown(ui, "video_device", &shown, 300.0, 420.0, |ui| {
        if devices.is_empty() {
            ui.label(RichText::new("No cameras or capture cards found").color(TEXT_DIM()));
        }
        for d in devices {
            let on = current.is_some_and(|c| c.id == d.id);
            if ui.selectable_label(on, &d.name).on_hover_text(&d.summary).clicked() {
                (*value, *id) = (d.name.clone(), d.id.clone());
            }
        }
        ui.separator();
        ui.selectable_value(value, "screen".to_string(), "Screen capture");
        for p in TEST_PATTERN_NAMES {
            ui.selectable_value(value, format!("test:{p}"), format!("Test picture: {}", crate::media::testsrc::pattern_label(p).to_lowercase()));
        }
    });
    // Not a camera any more: no camera ID.
    if *value != before && !devices.iter().any(|d| d.name == *value) {
        id.clear();
    }
}

/// Returns true while the list is open (so the app list can be fetched).
pub(super) fn audio_device_combo(ui: &mut egui::Ui, value: &mut String, id: &mut String, devices: &[DeviceInfo], video_sources: &[String], apps: Option<&[String]>) -> bool {
    // (Inputs with the same name, like each capture card's sound, are told
    // apart by their system ID.)
    let current = crate::devices::chosen(value, id, devices);
    let shown = current.map(|d| d.name.clone()).unwrap_or_else(|| short_audio_device(value));
    let before = value.clone();
    let text = dropdown_text(ui, &shown, 420.0);
    let r = egui::ComboBox::from_id_salt("audio_device").selected_text(&text).width(fit(ui, 300.0)).height(420.0).show_ui(ui, |ui| {
        if devices.is_empty() {
            ui.label(RichText::new("No audio inputs found").color(TEXT_DIM()));
        }
        for d in devices {
            let on = current.is_some_and(|c| c.id == d.id);
            if ui.selectable_label(on, &d.name).on_hover_text(&d.summary).clicked() {
                (*value, *id) = (d.name.clone(), d.id.clone());
            }
        }
        ui.separator();
        ui.selectable_value(value, "default".to_string(), "System default input");
        ui.selectable_value(value, "test".to_string(), "Test tone");
        ui.selectable_value(value, "pads".to_string(), "Sound pads");
        if !video_sources.is_empty() {
            ui.separator();
            for v in video_sources {
                ui.selectable_value(value, format!("source:{v}"), format!("Sound from {v}"));
            }
        }
        if crate::platform::app_audio::available() {
            ui.separator();
            ui.label(RichText::new("Sound from an app").color(TEXT_DIM()).size(TEXT_BODY));
            match apps {
                None => {
                    ui.add(egui::Spinner::new().size(20.0));
                }
                Some([]) => {
                    ui.label(RichText::new("No apps found").color(TEXT_DIM()));
                }
                Some(list) => {
                    for app in list {
                        ui.selectable_value(value, format!("app:{app}"), format!("  {app}"));
                    }
                }
            }
        }
    });
    // Not a device any more: no device ID.
    if *value != before && !devices.iter().any(|d| d.name == *value) {
        id.clear();
    }
    if text != shown {
        r.response.on_hover_text(shown);
    }
    r.inner.is_some()
}

/// The frame rate to keep when a capture mode with these rates is picked:
/// the current one if the mode has it, else its fastest up to 60, else its
/// first; the current one when the mode lists none.
fn mode_fps(rates: &[u32], current: u32) -> u32 {
    if rates.is_empty() || rates.contains(&current) {
        return current;
    }
    rates.iter().copied().filter(|f| *f <= 60).max().or(rates.first().copied()).unwrap_or(current)
}

pub(super) fn mode_combo(ui: &mut egui::Ui, modes: &[Mode], src: &mut SourceConfig) {
    let current = modes.iter().find(|m| m.width == src.width && m.height == src.height);
    let text = current.map(|m| m.label()).unwrap_or_else(|| "custom".into());
    egui::ComboBox::from_id_salt("device_modes").selected_text(text).width(fit(ui, 300.0)).show_ui(ui, |ui| {
        for m in modes {
            if ui.selectable_label(current == Some(m), m.label()).clicked() {
                src.width = m.width;
                src.height = m.height;
                src.fps = mode_fps(&m.fps, src.fps);
            }
        }
    });
}

/// Picture size: a list of common sizes, and "Custom…" for typing width and height.
/// The number boxes only show for a custom size (or after picking Custom…).
pub(super) fn size_combo(ui: &mut egui::Ui, id: &str, w: &mut u32, h: &mut u32, max: (u32, u32)) {
    let key = ui.make_persistent_id(("custom_size", id));
    let asked: Option<(u32, u32)> = ui.data(|d| d.get_temp(key));
    let preset = RESOLUTIONS.iter().find(|r| r.0 == *w && r.1 == *h);
    let custom = preset.is_none() || asked == Some((*w, *h));
    let text = preset.filter(|_| !custom).map(|r| r.2.to_string()).unwrap_or_else(|| "Custom…".into());
    row(ui, |ui| {
        egui::ComboBox::from_id_salt(id).selected_text(text).width(190.0).show_ui(ui, |ui| {
            for &(rw, rh, label) in RESOLUTIONS {
                if ui.selectable_label(!custom && *w == rw && *h == rh, label).clicked() {
                    *w = rw;
                    *h = rh;
                    ui.data_mut(|d| d.remove_temp::<(u32, u32)>(key));
                }
            }
            if ui.selectable_label(custom, "Custom…").clicked() {
                ui.data_mut(|d| d.insert_temp(key, (*w, *h)));
            }
        });
        if custom {
            let before = (*w, *h);
            ui.add(egui::DragValue::new(w).range(160..=max.0).speed(2));
            ui.label("×");
            ui.add(egui::DragValue::new(h).range(90..=max.1).speed(2));
            if (*w, *h) != before && asked.is_some() {
                ui.data_mut(|d| d.insert_temp(key, (*w, *h)));
            }
        }
    });
}

pub(super) fn fps_picker(ui: &mut egui::Ui, id: &str, fps: &mut u32, allowed: Option<&[u32]>) {
    row(ui, |ui| {
        let options: Vec<u32> = allowed.map(|a| a.to_vec()).unwrap_or_else(|| RATES.to_vec());
        let key = ui.make_persistent_id(("custom_fps", id));
        let asked: Option<u32> = ui.data(|d| d.get_temp(key));
        let custom = !options.contains(fps) || asked == Some(*fps);
        let text = if custom && allowed.is_none() { "Custom…".to_string() } else { format!("{fps} fps") };
        egui::ComboBox::from_id_salt(id).selected_text(text).width(90.0).show_ui(ui, |ui| {
            for r in &options {
                if ui.selectable_label(!custom && fps == r, format!("{r} fps")).clicked() {
                    *fps = *r;
                    ui.data_mut(|d| d.remove_temp::<u32>(key));
                }
            }
            if ui.selectable_label(custom, "Custom…").clicked() {
                ui.data_mut(|d| d.insert_temp(key, *fps));
            }
        });
        if custom {
            let before = *fps;
            ui.add(egui::DragValue::new(fps).range(1..=120).suffix(" fps"));
            if *fps != before && asked.is_some() {
                ui.data_mut(|d| d.insert_temp(key, *fps));
            }
        }
        if let Some(a) = allowed {
            if !a.contains(fps) {
                ui.label(RichText::new("(converted from the device's rate)").size(TEXT_BODY).color(TEXT_DIM()));
            }
        }
    });
}

pub(super) fn channel_combo(ui: &mut egui::Ui, id: &str, value: &mut u32, channels: u32) {
    egui::ComboBox::from_id_salt(id).selected_text(format!("Ch {value}")).width(80.0).show_ui(ui, |ui| {
        for c in 1..=channels {
            ui.selectable_value(value, c, format!("Ch {c}"));
        }
    });
}

pub(super) fn encoder_combo(ui: &mut egui::Ui, id: &str, value: &mut String, detected: Option<&[String]>) {
    let shown = if value.eq_ignore_ascii_case("auto") || value.is_empty() {
        "Automatic (best available)".to_string()
    } else {
        format!("{value}{}", if crate::engine::encode::is_hardware(value) { "  (hardware)" } else { "" })
    };
    egui::ComboBox::from_id_salt(id).selected_text(shown).width(fit(ui, 260.0)).show_ui(ui, |ui| {
        ui.selectable_value(value, "auto".to_string(), "Automatic (best available)");
        match detected {
            None => {
                ui.label(RichText::new("No encoders listed").color(TEXT_DIM()));
            }
            Some([]) => {
                ui.label(RichText::new("No working encoders found").color(AMBER()));
            }
            Some(list) => {
                for e in list {
                    let label = format!("{e}{}", if crate::engine::encode::is_hardware(e) { "  (hardware)" } else { "  (software)" });
                    ui.selectable_value(value, e.clone(), label);
                }
            }
        }
    });
}

pub(super) fn bitrate_field(ui: &mut egui::Ui, value: &mut u32, auto_hint: &str) {
    row(ui, |ui| {
        let mut auto = *value == 0;
        if ui.tick_box(&mut auto, "Automatic").changed() {
            *value = if auto { 0 } else { 20_000 };
        }
        if auto {
            hint(ui, auto_hint);
            if auto_hint.starts_with("set from") {
                hint(ui, "(≈12 Mbps at 1080p30, ≈50 Mbps at 4K30)");
            }
        } else {
            ui.add(egui::DragValue::new(value).range(1_000..=300_000).speed(250).suffix(" kbps"));
        }
    });
}

pub(super) fn container_label(c: Container) -> &'static str {
    match c {
        Container::Mp4 => "MP4 (crash-safe)",
        Container::Mov => "MOV (crash-safe)",
    }
}

/// "A", "A and B", "A, B and C" (in quotes).
fn list_names(names: &[String]) -> String {
    let q: Vec<String> = names.iter().map(|n| format!("\u{201c}{n}\u{201d}")).collect();
    match q.len() {
        0 => String::new(),
        1 => q[0].clone(),
        n => format!("{} and {}", q[..n - 1].join(", "), q[n - 1]),
    }
}

/// What reopening `inputs` does to their own WAVs (`wavs`: those that have
/// one) in the recording being made.
fn wav_ends(inputs: &[String], wavs: &[String]) -> Option<String> {
    let whose = match (wavs.len(), inputs.len()) {
        (0, _) => return None,
        (1, 1) => "Its own WAV file ends".to_string(),
        (w, i) if w == i => "Their own WAV files end".to_string(),
        (1, _) => format!("{}'s own WAV file ends", list_names(wavs)),
        _ => format!("The WAV files of {} end", list_names(wavs)),
    };
    Some(format!("{whose} there for this recording; the next recording has {} again.", if wavs.len() == 1 { "it" } else { "them" }))
}

/// Rough, commonly published ranges for live streaming bitrates.
/// Twitch's advice for most channels (its own help pages).
const TWITCH_KBPS: u32 = 6000;

/// An AAC bitrate in the list: Windows' encoder tops out at 192 kbps, so
/// higher ones say what's really `done` ("sent", "recorded") there.
fn aac_label(kbps: u32, done: &str) -> String {
    if cfg!(windows) && kbps > 192 {
        format!("AAC {kbps} kbps ({done} as 192 on Windows)")
    } else {
        format!("AAC {kbps} kbps")
    }
}

pub(super) fn recommended_kbps(w: u32, h: u32, fps: u32) -> (u32, u32) {
    let pixels = w.max(h) as u64 * w.min(h) as u64;
    let high = fps > 30;
    match pixels {
        p if p <= 1280 * 720 => if high { (4500, 6000) } else { (3000, 4500) },
        p if p <= 1920 * 1080 => if high { (6000, 9000) } else { (4500, 6000) },
        p if p <= 2560 * 1440 => if high { (9000, 18000) } else { (6000, 13000) },
        _ => if high { (20000, 51000) } else { (13000, 34000) },
    }
}

/// Wherever NDI is chosen: when it isn't installed, offer to install NDI's
/// own free runtime (downloaded from NDI, its installer opened), and credit
/// NDI as its licence asks.
/// The displays drawn as they're arranged (like the system's Displays
/// settings), each with its number, name and size; click one to choose it.
/// `ours` is the one Cutaway's window is on. Returns the one clicked.
pub(crate) fn display_map(ui: &mut egui::Ui, displays: &[crate::platform::displays::Display], selected: Option<usize>, ours: Option<usize>, height: f32) -> Option<usize> {
    display_map_with(ui, displays, selected, ours, height, &[])
}

/// [`display_map`] with a picture of what's on each display (by index).
pub(crate) fn display_map_with(ui: &mut egui::Ui, displays: &[crate::platform::displays::Display], selected: Option<usize>, ours: Option<usize>, height: f32, pictures: &[Option<egui::TextureId>]) -> Option<usize> {
    use eframe::egui::{pos2, Align2, FontId, Rect, Sense, Stroke, StrokeKind};
    if displays.is_empty() {
        return None;
    }
    let (min_x, min_y) = displays.iter().fold((f32::MAX, f32::MAX), |(x, y), d| (x.min(d.x), y.min(d.y)));
    let (max_x, max_y) = displays.iter().fold((f32::MIN, f32::MIN), |(x, y), d| (x.max(d.x + d.w), y.max(d.y + d.h)));
    let width = ui.available_width().min(560.0);
    let scale = (width / (max_x - min_x)).min(height / (max_y - min_y));
    let size = vec2((max_x - min_x) * scale, (max_y - min_y) * scale);
    let (area, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter_at(area.expand(2.0));
    let mut clicked = None;
    for (i, d) in displays.iter().enumerate() {
        let r = Rect::from_min_size(pos2(area.left() + (d.x - min_x) * scale, area.top() + (d.y - min_y) * scale), vec2(d.w * scale, d.h * scale)).shrink(3.0);
        let resp = ui.interact(r, ui.scope_id().with(("display", i)), Sense::click());
        let chosen = selected == Some(i);
        let fill = if chosen { ACCENT().gamma_multiply(0.35) } else if resp.hovered() { HOVER() } else { RAISED() };
        painter.rect_filled(r, CORNER, fill);
        let on_picture = matches!(pictures.get(i), Some(Some(_)));
        if let Some(Some(tex)) = pictures.get(i) {
            let pic = r.shrink(4.0);
            painter.image(*tex, pic, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            // Darker, so the number and name read over it.
            painter.rect_filled(pic, CORNER_SMALL, Color32::from_black_alpha(if chosen { 70 } else { 120 }));
        }
        painter.rect_stroke(r, CORNER, Stroke::new(if chosen { 2.5 } else { 1.0 }, if chosen { ACCENT() } else { LINE() }), StrokeKind::Inside);
        if d.main {
            // The menu bar / taskbar side.
            let bar = if cfg!(windows) { Rect::from_min_max(pos2(r.left() + 6.0, r.bottom() - 9.0), pos2(r.right() - 6.0, r.bottom() - 5.0)) } else { Rect::from_min_max(pos2(r.left() + 6.0, r.top() + 5.0), pos2(r.right() - 6.0, r.top() + 9.0)) };
            painter.rect_filled(bar, 2.0, if on_picture { Color32::WHITE } else { TEXT_STRONG() }.gamma_multiply(0.24));
        }
        let small = r.height() < 70.0 || r.width() < 110.0;
        painter.text(r.center() - vec2(0.0, if small { 0.0 } else { 14.0 }), Align2::CENTER_CENTER, format!("{}", i + 1), FontId::proportional(if small { TEXT_HEADING } else { TEXT_TITLE }), if on_picture { Color32::WHITE } else { TEXT_STRONG() });
        if !small {
            let mut name = d.name.clone();
            let max_chars = ((r.width() - 12.0) / 6.5).max(4.0) as usize;
            if name.chars().count() > max_chars {
                name = name.chars().take(max_chars.saturating_sub(1)).collect::<String>() + "…";
            }
            painter.text(r.center() + vec2(0.0, 8.0), Align2::CENTER_CENTER, name, FontId::proportional(TEXT_SMALL), if on_picture { DARK.text_label } else { TEXT_SOFT() });
            let note = if ours == Some(i) { format!("{}×{} · Cutaway is here", d.pixels.0, d.pixels.1) } else { format!("{}×{}", d.pixels.0, d.pixels.1) };
            painter.text(r.center() + vec2(0.0, 23.0), Align2::CENTER_CENTER, note, FontId::proportional(TEXT_SMALL), if on_picture { DARK.text_label } else { TEXT_DIM() });
        }
        let resp = resp.on_hover_text(format!("{} {}: {}×{}{}", i + 1, d.name, d.pixels.0, d.pixels.1, if d.main { " (main display)" } else { "" }));
        if resp.clicked() {
            clicked = Some(i);
        }
    }
    clicked
}

/// The display Cutaway's main window is on, if known.
pub(crate) fn our_display(ctx: &egui::Context, displays: &[crate::platform::displays::Display]) -> Option<usize> {
    use crate::platform::displays;
    let (outer, native) = ctx.input_for(egui::ViewportId::ROOT, |i| (i.viewport().outer_rect, i.viewport().native_pixels_per_point.unwrap_or(1.0)));
    let zoom = ctx.zoom_factor();
    outer.and_then(|r| displays::containing(displays, displays::window_units([r.center().x * zoom, r.center().y * zoom], native)))
}

pub fn ndi_offer(ui: &mut egui::Ui) {
    use crate::net::ndi_install::{self, Stage};
    if crate::engine::ndi::available() {
        ndi_credit(ui);
        return;
    }
    ui.label(RichText::new("⚠ NDI isn't installed on this computer.").color(AMBER()));
    match ndi_install::stage() {
        Stage::Idle if ndi_install::installer().is_none() => {
            hint(ui, "Install the NDI runtime from ndi.video; Cutaway finds it as soon as it's there.");
        }
        Stage::Idle => {
            if ui.button("Install NDI…").on_hover_text("Downloads NDI's free runtime from NDI and opens its installer").clicked() {
                ndi_install::start();
            }
            hint(ui, "Downloads NDI's free runtime from NDI and opens its installer, which asks for your password. Cutaway picks NDI up as soon as it's installed.");
        }
        Stage::Downloading { got, total } => {
            row(ui, |ui| {
                ui.add(egui::Spinner::new().size(20.0));
                ui.label(format!("Downloading NDI… {}", ndi_install::progress_text(got, total)));
            });
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
        }
        Stage::Opened(_) => {
            hint(ui, "NDI's installer is open: follow its steps (it asks for your password). Cutaway picks NDI up as soon as it's installed.");
            row(ui, |ui| {
                if ui.small_button("Open the installer again").clicked() {
                    ndi_install::open_again();
                }
                if ui.small_button("Download it again").clicked() {
                    ndi_install::start();
                }
            });
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        }
        Stage::Failed(e) => {
            ui.add(egui::Label::new(RichText::new(format!("Couldn't get NDI: {e}")).color(AMBER())).wrap());
            row(ui, |ui| {
                if ui.button("Try again").clicked() {
                    ndi_install::start();
                }
                ui.hyperlink_to("Get it from NDI's website", ndi_install::PAGE);
            });
        }
    }
    ndi_credit(ui);
}

/// "NDI® is a registered trademark of Vizrt NDI AB", with a link to NDI.
pub fn ndi_credit(ui: &mut egui::Ui) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.label(RichText::new(crate::net::ndi_install::TRADEMARK).size(TEXT_BODY).color(TEXT_DIM()));
        ui.hyperlink_to(RichText::new("ndi.video").size(TEXT_BODY), crate::net::ndi_install::SITE);
    });
}

/// The place in the settings in effect of the input with this identity
/// (the running inputs, their levels and ON are by place).
fn running_input(applied: &Config, uid: u64) -> Option<usize> {
    if uid == 0 {
        return None;
    }
    applied.audio.iter().position(|a| a.uid == uid)
}

/// The live level (dB, as its meter on the desk shows it) of the applied
/// input with this identity, if it's open.
fn input_level(applied: &Config, meters: &[Option<f32>], uid: u64) -> Option<f32> {
    meters.get(running_input(applied, uid)?).copied().flatten()
}

/// Each channel's level (dB) of the applied input with this identity, as
/// the automatic switcher hears it.
pub(super) fn input_channels<'a>(applied: &Config, levels: &'a [Vec<f32>], uid: u64) -> Option<&'a Vec<f32>> {
    levels.get(running_input(applied, uid)?)
}

/// A level meter (dB) filling `rect` as far as the level reaches: green, amber near the top, red at the limit.
fn paint_level(ui: &egui::Ui, rect: egui::Rect, db: f32) {
    let p = ui.painter();
    p.rect_filled(rect, 2.0, METER_BACK());
    let frac = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
    if frac > 0.0 {
        let colour = if db > -3.0 { METER_RED() } else if db > -12.0 { AMBER_BRIGHT() } else { GREEN_BRIGHT() };
        p.rect_filled(egui::Rect::from_min_size(rect.min, vec2(rect.width() * frac, rect.height())), 2.0, colour);
    }
}

/// A QR code for `text`, `size` points across, on a white card (phones
/// scan it from the screen).
pub fn qr_code(ui: &mut egui::Ui, text: &str, size: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), egui::Sense::hover());
    let Ok(code) = qrcode::QrCode::new(text.as_bytes()) else {
        ui.painter().rect_filled(rect, CORNER_SMALL, LINE());
        return resp;
    };
    let n = code.width();
    let quiet = 2.0;
    let cell = size / (n as f32 + quiet * 2.0);
    let p = ui.painter_at(rect);
    p.rect_filled(rect, CORNER, egui::Color32::WHITE);
    let colors = code.to_colors();
    for y in 0..n {
        let mut x = 0;
        while x < n {
            if colors[y * n + x] == qrcode::Color::Dark {
                // A run of dark cells as one rectangle (no seams).
                let start = x;
                while x < n && colors[y * n + x] == qrcode::Color::Dark {
                    x += 1;
                }
                let min = rect.min + vec2((start as f32 + quiet) * cell, (y as f32 + quiet) * cell);
                p.rect_filled(egui::Rect::from_min_size(min, vec2((x - start) as f32 * cell, cell)).expand(0.25), 0.0, egui::Color32::BLACK);
            } else {
                x += 1;
            }
        }
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A mode that lists no frame rates doesn't crash the menu.
    #[test]
    fn importing_and_resetting_say_what_becomes_of_the_open_show() {
        let import = Some(("Friday.toml".to_string(), "Friday 2".to_string()));
        let (h, l) = replace_words(import.as_ref(), "Friday", Some("My setup"), None);
        assert_eq!(h, "Import Friday.toml as a new show?");
        let all = l.join(" ");
        assert!(all.contains("a new show called \"Friday 2\"") && all.contains("\"Friday\" isn't changed") && !all.contains("My setup"), "{all}");
        let all = replace_words(import.as_ref(), "", Some("My setup"), None).1.join(" ");
        assert!(all.contains("first saves it as \"My setup\""), "{all}");
        let all = replace_words(None, "Friday", None, Some("Cameras")).1.join(" ");
        assert!(all.contains("carry on as \"No show\"") && all.contains("\"Friday\" isn't changed") && all.contains("(Cameras)"), "{all}");
        let all = replace_words(None, "", None, None).1.join(" ");
        assert!(all.contains("isn't saved as a show") && !all.contains("Apply"), "{all}");
    }

    #[test]
    fn an_import_is_named_after_its_file_and_never_after_a_saved_show() {
        let dir = std::env::temp_dir().join(format!("cutaway-ask-import-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shows = dir.join("profiles");
        crate::control::profiles::save(&shows, "Friday", &Config::default()).unwrap();
        let file = dir.join("friday.toml");
        std::fs::write(&file, toml::to_string_pretty(&Config::default()).unwrap()).unwrap();
        let mut win = SettingsUi::new(Config::default());
        win.ask_import(&file, Some(&shows));
        let asked = win.confirm_replace.clone().unwrap();
        assert_eq!(asked.import, Some(("friday.toml".into(), "friday 2".into())));
        assert_eq!(win.unnamed.as_deref(), Some("My setup"));
        // A file with the name this setup is about to be saved under.
        let mine = dir.join("My setup.toml");
        std::fs::copy(&file, &mine).unwrap();
        win.ask_import(&mine, Some(&shows));
        let asked = win.confirm_replace.clone().unwrap();
        let said = replace_words(asked.import.as_ref(), "", win.unnamed.as_deref(), None).1.join(" ");
        assert!(said.contains("a new show called \"My setup 2\"") && said.contains("first saves it as \"My setup\""), "{said}");
        // Once the open show is deleted, nothing on the page has its name.
        win.draft.ui.profile = "Friday".into();
        win.original.ui.profile = "Friday".into();
        win.page_start = Some((Section::General, win.original.clone()));
        win.shows_edited(Ok("Deleted".into()), &Config::default());
        let start = &win.page_start.as_ref().unwrap().1;
        assert_eq!([&win.draft.ui.profile, &win.original.ui.profile, &start.ui.profile], ["", "", ""]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn picking_a_mode_keeps_a_sensible_rate() {
        assert_eq!(mode_fps(&[25, 30, 60], 30), 30);
        assert_eq!(mode_fps(&[25, 50, 120], 30), 50);
        assert_eq!(mode_fps(&[120, 240], 30), 120);
        assert_eq!(mode_fps(&[], 30), 30);
    }

    /// Reopening a mic mid-recording: the question says its own WAV ends.
    #[test]
    fn reopening_a_mic_says_its_wav_ends() {
        let n = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(wav_ends(&n(&["Host"]), &n(&["Host"])).unwrap(), "Its own WAV file ends there for this recording; the next recording has it again.");
        assert_eq!(wav_ends(&n(&["Host"]), &[]), None);
        assert!(wav_ends(&n(&["Host", "Guest"]), &n(&["Host", "Guest"])).unwrap().starts_with("Their own WAV files end"));
        assert!(wav_ends(&n(&["Host", "Guest"]), &n(&["Guest"])).unwrap().starts_with("\u{201c}Guest\u{201d}'s own WAV file ends"));
        let mut cfg = Config::default();
        cfg.audio = vec![crate::config::AudioConfig { name: "Host".into(), uid: 4, ..Default::default() }, crate::config::AudioConfig { name: "Room".into(), uid: 5, record: false, ..Default::default() }];
        let mut s = SettingsUi::new(cfg);
        for a in &mut s.draft.audio {
            a.delay_ms = 40;
        }
        assert_eq!(s.reopening_inputs(), (n(&["Host", "Room"]), n(&["Host"])));
    }

    pub(super) fn ctx(recording: bool) -> SettingsContext {
        SettingsContext {
            recording,
            streaming: false,
            disk_rate: None,
            engine_facts: Vec::new(),
            log: Vec::new(),
            config_path: None,
            profiles_dir: None,
            midi_last: None,
            midi_connected: Vec::new(),
            remote_port: None,
            osc_port: None,
            captions_status: None,
            vcam_on: false,
            cut_pads: Vec::new(),
            input_levels: Vec::new(),
            input_meters: Vec::new(),
            input_on: Vec::new(),
            talkback_key: String::new(),
            undo_key: String::new(),
            syrin: Default::default(),
            stinger: None,
            guest_reach: Default::default(),
            guest_base: None,
            guest_status: Vec::new(),
            ndi_watchers: None,
            on_air: Vec::new(),
            on_air_scene: None,
            undo: None,
            redo: None,
            pictures: Vec::new(),
            slots: Vec::new(),
            show_fps: 30,
            virtual_ptz: Vec::new(),
            graphics_now: Vec::new(),
            rotations_now: Vec::new(),
        }
    }

    /// Runs `body` in a page `width` wide until its tables have settled;
    /// gives what the last pass gave.
    fn drawn<R>(ctx: &egui::Context, width: f32, events: Vec<egui::Event>, mut body: impl FnMut(&mut egui::Ui) -> R) -> R {
        let mut out = None;
        let mut input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 4000.0))), events, ..Default::default() };
        for _ in 0..4 {
            let mut o = ctx.run_ui(std::mem::take(&mut input), |ui| out = Some(body(ui)));
            o.textures_delta.clear();
            input.screen_rect = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(width, 4000.0)));
        }
        out.unwrap()
    }

    /// Clicks `at`, types `text` over what's there and presses Enter.
    fn type_over(ctx: &egui::Context, at: egui::Pos2, text: &str, mut body: impl FnMut(&mut egui::Ui)) {
        let click = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        let enter = |pressed| egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed, repeat: false, modifiers: Default::default() };
        drawn(ctx, 900.0, vec![egui::Event::PointerMoved(at)], &mut body);
        drawn(ctx, 900.0, vec![click(true)], &mut body);
        drawn(ctx, 900.0, vec![click(false)], &mut body);
        // (One key at a time, as people type.)
        for c in text.chars() {
            drawn(ctx, 900.0, vec![egui::Event::Text(c.into())], &mut body);
        }
        drawn(ctx, 900.0, vec![enter(true), enter(false)], &mut body);
    }

    /// Three of the same capture card stay tellable apart on a small button
    /// (audit L3): the end of the name, where they differ, is what stays.
    #[test]
    fn a_long_name_keeps_its_end() {
        let wide = |t: &str| t.chars().count() as f32;
        let cut = |t: &str, w: f32| cut_middle(t, w, &wide);
        let cards = ["CamStream 4K", "CamStream 4K 2", "CamStream 4K 3"];
        assert_eq!(cards.map(|c| cut(c, 8.0)), ["CamS… 4K", "CamSt… 2", "CamSt… 3"]);
        assert_eq!(cards.map(|c| cut(c, 14.0)), cards, "all of it where it fits");
        for w in 5..14 {
            let shown = cards.map(|c| cut(c, w as f32));
            assert!(shown.iter().all(|s| wide(s) <= w as f32), "{shown:?}");
            assert!(shown[0] != shown[1] && shown[1] != shown[2], "{w}: {shown:?}");
        }
        // No words: its last letters. A long last word: some of it.
        assert_eq!(cut("Friday_2026-12-30_Program.mp4", 13.0), "Friday_…m.mp4");
        assert_eq!(cut("Guest and Host side by side", 14.0), "Guest an… side");
        // Hardly any room, and none.
        assert_eq!(cut("CamStream 4K 2", 2.0), "C…");
        assert_eq!(cut("CamStream 4K 2", 0.0), "…");
        assert_eq!(cut("", 0.0), "");
    }

    /// A percentage's box takes a percentage: 40 is 40%, not the most there
    /// is (it used to be read as 40 times the whole picture, on air).
    #[test]
    fn typing_40_in_a_percentage_box_means_40_percent() {
        for (text, want) in [("40", 0.4), ("40%", 0.4), ("12.5", 0.125), ("12,5", 0.125), ("40% of the picture", 0.4), ("7 %", 0.07), ("400", 1.0), ("0.4", 0.02), ("nothing", 0.11), ("", 0.11)] {
            let ctx = egui::Context::default();
            let mut v = 0.11_f32;
            let r = drawn(&ctx, 900.0, vec![], |ui| ui.add(percent(&mut v, 0.02..=1.0, " of the picture")).rect);
            type_over(&ctx, r.right_center() - vec2(12.0, 0.0), text, |ui| {
                ui.add(percent(&mut v, 0.02..=1.0, " of the picture"));
            });
            assert!((v - want).abs() < 1e-6, "typed {text:?}: {v}, not {want}");
        }
        for (text, want) in [("20", 0.2), ("+20", 0.2), ("-20", -0.2), ("\u{2212}20", -0.2)] {
            assert_eq!(typed_percent(text), Some(want), "{text}");
        }
        assert_eq!(typed_percent("never"), None);
    }

    /// Typed a key at a time, a percentage is what was typed. (Kept as 32
    /// bits, "2" isn't quite 0.02, so the box rewrote itself as "+2" before
    /// the next key: 15 in Warmth became +51, and 12.5 across became 12.)
    #[test]
    fn a_percentage_typed_key_by_key_is_what_was_typed() {
        fn typed(text: &str, slider: impl for<'a> Fn(&'a mut f32) -> egui::Slider<'a>) -> f32 {
            let ctx = egui::Context::default();
            let mut v = 0.11_f32;
            let r = drawn(&ctx, 900.0, vec![], |ui| ui.add(slider(&mut v)).rect);
            type_over(&ctx, r.right_center() - vec2(12.0, 0.0), text, |ui| {
                ui.add(slider(&mut v));
            });
            v
        }
        let mut bad = Vec::new();
        for (text, want) in [("15", 0.15), ("20", 0.2), ("12", 0.12), ("+20", 0.2), ("-20", -0.2), ("-7.5", -0.075)] {
            let v = typed(text, |v| plus_minus(v, -1.0..=1.0));
            if (v - want).abs() > 1e-6 {
                bad.push(format!("either side of none, {text}: {v}"));
            }
        }
        for (text, want) in [("12.5", 0.125), ("33.3", 0.333), ("8.5", 0.085), ("62.5", 0.625), ("40", 0.4)] {
            let v = typed(text, |v| fine_percent(v, 0.0..=1.0));
            if (v - want).abs() > 1e-6 {
                bad.push(format!("fine, {text}: {v}"));
            }
        }
        for (text, want) in [("12.5", 0.125), ("3.5", 0.035), ("40%", 0.4)] {
            let v = typed(text, |v| percent(v, 0.02..=1.0, " of the picture"));
            if (v - want).abs() > 1e-6 {
                bad.push(format!("whole, {text}: {v}"));
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    fn settings_look(ui: &mut egui::Ui) {
        let style = page_style(ui.ctx(), &egui::Style { spacing: egui::style::Spacing { item_spacing: vec2(8.0, 6.0), button_padding: vec2(10.0, 5.0), ..Default::default() }, ..Default::default() });
        ui.set_style(style);
    }

    /// The words drawn by `body` in a window `size` big, in Settings' look:
    /// each with where it is.
    pub(super) fn words(ctx: &egui::Context, size: egui::Vec2, mut body: impl FnMut(&mut egui::Ui)) -> Vec<(String, egui::Rect)> {
        fn gather(s: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
            match s {
                egui::Shape::Text(t) if !t.galley.text().trim().is_empty() => out.push((t.galley.rows.first().map(|r| r.text()).unwrap_or_default(), t.galley.rect.translate(t.pos.to_vec2()))),
                egui::Shape::Vec(v) => v.iter().for_each(|s| gather(s, out)),
                _ => {}
            }
        }
        let mut found = Vec::new();
        for _ in 0..5 {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                settings_look(ui);
                body(ui)
            });
            out.textures_delta.clear();
            found.clear();
            out.shapes.iter().for_each(|s| gather(&s.shape, &mut found));
        }
        found
    }

    /// "A real PTZ camera ›" goes to a camera that can be one, with its PTZ
    /// part open. (With close-ups in the show it went to the first of those.)
    #[test]
    fn a_real_ptz_camera_opens_its_ptz_part() {
        let ctx = egui::Context::default();
        let source = |name: &str, device: &str| SourceConfig { name: name.into(), device: device.into(), ..Default::default() };
        let mut cfg = Config::default();
        cfg.sources = vec![source("Bars", "test:smpte"), source("Close", "vptz:Bars"), source("Stage", "srt-in:9000")];
        let info = self::ctx(false);
        let mut win = SettingsUi::new(cfg).open_at(Section::Sources);
        win.view = SourcesView::CloseUps;
        let size = vec2(900.0, 4000.0);
        let button = words(&ctx, size, |ui| win.sources(ui, &info)).into_iter().find(|(t, _)| t.starts_with("A real PTZ camera")).expect("its button").1;
        type_over(&ctx, button.center(), "", |ui| {
            settings_look(ui);
            win.sources(ui, &info);
        });
        assert!(matches!(win.pending, Some(SettingsAction::Go("sources/cameras/list"))));
        assert_eq!(win.sel_source, 2);
        win.pending = None;
        win.view = SourcesView::Cameras;
        let page = words(&ctx, size, |ui| win.sources(ui, &info));
        assert!(page.iter().any(|(t, _)| t == "Controlled by"), "{page:?}");
    }

    /// A part that opens because it was asked for elsewhere is scrolled to:
    /// in a small window it was under the bottom edge.
    #[test]
    fn a_part_asked_for_is_scrolled_to() {
        let ctx = egui::Context::default();
        let size = vec2(900.0, 400.0);
        let page = |ui: &mut egui::Ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_space(700.0);
                part(ui, ("ptz", 1), "PTZ camera", "off", false, |ui| {
                    ui.label("Controlled by");
                    ui.add_space(200.0);
                });
                ui.add_space(20.0);
            });
        };
        let at = |t: &str| {
            // (Over a second or so: it unfolds, and glides there.)
            let mut found = Vec::new();
            for _ in 0..12 {
                found = words(&ctx, size, page);
            }
            found.into_iter().find(|w| w.0.starts_with(t)).map(|w| w.1)
        };
        assert!(at("PTZ camera").is_none_or(|r| r.top() > size.y));
        help::open_part(("ptz", 1));
        let (heading, inside) = (at("PTZ camera").expect("in view"), at("Controlled by").expect("open"));
        assert!(heading.top() >= 0.0 && inside.bottom() < size.y - 150.0, "{heading:?} {inside:?}");
    }

    /// Tables know their widths before anything of them is shown: a page's
    /// very first frame has no words over each other.
    #[test]
    fn a_page_opens_without_words_on_top_of_each_other() {
        fn gather(s: &egui::Shape, out: &mut Vec<(String, egui::Rect)>) {
            match s {
                // (Row by row: a link can follow on the last row of a long line.)
                egui::Shape::Text(t) => out.extend(t.galley.rows.iter().filter(|r| !r.text().trim().is_empty()).map(|r| (r.text(), r.rect_without_leading_space().translate(t.pos.to_vec2())))),
                egui::Shape::Vec(v) => v.iter().for_each(|s| gather(s, out)),
                _ => {}
            }
        }
        // How many pairs of words are drawn over each other.
        let clashes = |out: &egui::FullOutput| {
            let mut words = Vec::new();
            for s in &out.shapes {
                let from = words.len();
                gather(&s.shape, &mut words);
                // (A long name in a box is cut at the box's edges.)
                words[from..].iter_mut().for_each(|w| w.1 = w.1.intersect(s.clip_rect));
            }
            let over = |a: &egui::Rect, b: &egui::Rect| {
                let both = a.intersect(*b);
                both.width() > 3.0 && both.height() > 3.0
            };
            (0..words.len()).flat_map(|i| (0..i).map(move |j| (i, j))).filter(|&(i, j)| over(&words[i].1, &words[j].1)).map(|(i, j)| format!("{} / {}", words[i].0, words[j].0)).collect::<Vec<_>>()
        };
        let mut bad = Vec::new();
        for cfg in [Config::default(), long_names()] {
            for s in Section::ALL {
                let ctx = egui::Context::default();
                let info = self::ctx(false);
                let mut win = SettingsUi::new(cfg.clone()).open_at(s);
                // The first frame is before the page is opened; the second is the page's first.
                for frame in 0..4 {
                    let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 3000.0))), time: Some(frame as f64), ..Default::default() };
                    let out = ctx.run_ui(input, |ui| {
                        if frame > 0 {
                            settings_look(ui);
                            win.page(ui, &info);
                        }
                    });
                    let found = clashes(&out);
                    if !found.is_empty() {
                        bad.push(format!("{s:?}, frame {frame}: {found:?}"));
                    }
                }
            }
        }
        assert!(bad.is_empty(), "{bad:#?}");
    }

    /// Everything in a row is on one line: its name, the sliders' numbers,
    /// the words after them and any button (each used to step down from the
    /// one before by 3 or 4 pixels).
    #[test]
    fn a_row_with_sliders_is_level() {
        let ctx = egui::Context::default();
        let (mut x, mut y, mut name) = (0.85_f32, 0.04_f32, String::from("Clock"));
        let mut slider = egui::Rect::NOTHING;
        let found = words(&ctx, vec2(900.0, 600.0), |ui| {
            egui::Grid::new("row").num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                let first = "Position";
                label(ui, first);
                ui.horizontal(|ui| {
                    slider = ui.add(fine_percent(&mut x, 0.0..=1.0).text("across").show_value(false)).rect;
                    ui.add(fine_percent(&mut y, 0.0..=1.0).text("down"));
                    let _ = ui.button("Choose…");
                });
                ui.end_row();
                label(ui, "Name");
                ui.horizontal(|ui| {
                    ui.add_sized(box_size(ui, 240.0), egui::TextEdit::singleline(&mut name));
                    ui.label("beside it");
                });
                ui.end_row();
            });
        });
        let mid = |w: &str| found.iter().find(|(t, _)| t == w).unwrap_or_else(|| panic!("no {w:?} in {found:?}")).1.center().y;
        for w in ["across", "4%", "down", "Choose…"] {
            assert!((mid(w) - mid("Position")).abs() < 1.1, "{w}: {} beside {}", mid(w), mid("Position"));
        }
        assert!((slider.center().y - mid("Position")).abs() < 1.1, "the slider: {slider:?}");
        for w in ["Clock", "beside it"] {
            assert!((mid(w) - mid("Name")).abs() < 1.1, "{w}: {} beside {}", mid(w), mid("Name"));
        }
    }

    /// A setting starts at the same place in a fold and out of it.
    #[test]
    fn settings_start_at_the_same_place_in_a_fold() {
        let ctx = egui::Context::default();
        let found = words(&ctx, vec2(900.0, 600.0), |ui| {
            let row = |ui: &mut egui::Ui, id: &str| {
                egui::Grid::new(id).num_columns(2).spacing(FORM_GAP).show(ui, |ui| {
                    label(ui, id);
                    ui.label(format!("{id} is here"));
                    ui.end_row();
                });
            };
            row(ui, "Before");
            part(ui, "p", "Fold", "", true, |ui| row(ui, "Inside"));
            row(ui, "After");
        });
        let left = |w: &str| found.iter().find(|(t, _)| t == w).unwrap_or_else(|| panic!("no {w:?} in {found:?}")).1.left();
        assert_eq!((left("Before is here"), left("Before is here")), (left("Inside is here"), left("After is here")));
        assert!(left("Inside") > left("Before"), "the fold is still set in");
    }

    /// No setting's name is wider than its column, which would push that
    /// page's settings to the right of every other page's.
    #[test]
    fn every_setting_has_room_for_its_name() {
        let ctx = egui::Context::default();
        let mut bad = Vec::new();
        words(&ctx, vec2(900.0, 600.0), |ui| {
            bad.clear();
            for e in help::entries() {
                let fold = if help::part_of(e.page, &e.label).is_some() { ui.spacing().indent } else { 0.0 };
                let w = ui.painter().layout_no_wrap(e.label.to_string(), egui::TextStyle::Body.resolve(ui.style()), Color32::WHITE).size().x + 5.0 + 15.0;
                if w > LABEL_W - fold {
                    bad.push(format!("{:?} {}: {w}", e.page, e.label));
                }
            }
        });
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    /// A long teleprompter script scrolls in its box: the settings under it
    /// stay in the window, the smallest one too.
    #[test]
    fn a_long_script_leaves_its_settings_in_view() {
        for h in [640.0, 800.0, 920.0] {
            let ctx = egui::Context::default();
            let mut win = SettingsUi::new(Config::default()).open_at(Section::Prompter);
            win.draft.prompter.script = "A line for the presenters to read out.\n".repeat(400);
            let found = words(&ctx, vec2(908.0, h), |ui| win.prompter(ui));
            let colours = found.iter().find(|(t, _)| t == "Colours").expect("the last setting").1;
            // (Above it: the top bar and the tabs. Under it: the bar with Undo.)
            assert!(colours.bottom() < h - 160.0, "{h}: {colours:?}");
        }
    }

    /// Long lists show as much as the window has room for, and say there's more.
    #[test]
    fn long_lists_are_as_tall_as_the_window_allows() {
        let ctx = egui::Context::default();
        for (h, most) in [(640.0, 280.0), (920.0, 420.0), (1080.0, 420.0)] {
            words(&ctx, vec2(1280.0, h), |ui| assert_eq!(ui.spacing().combo_height, most, "{h}"));
        }
        assert!(always_shown_bar().dormant_handle_opacity > 0.5);
    }

    /// Clicking in the box and out again leaves the value alone, though the
    /// box shows it rounded (captions at 3.5% show as 4%).
    #[test]
    fn looking_at_a_percentage_doesnt_round_it() {
        let ctx = egui::Context::default();
        let mut v = 0.035_f32;
        let r = drawn(&ctx, 900.0, vec![], |ui| ui.add(percent(&mut v, 0.025..=0.08, " of the height")).rect);
        type_over(&ctx, r.right_center() - vec2(12.0, 0.0), "", |ui| {
            ui.add(percent(&mut v, 0.025..=0.08, " of the height"));
        });
        assert_eq!(v, 0.035);
        // The finer ones say so.
        let shown = |v: f32| format!("{}%", (v as f64 * 1000.0).round() / 10.0);
        assert_eq!((shown(0.85), shown(0.125), shown(1.0)), ("85%".into(), "12.5%".into(), "100%".into()));
    }

    /// A show with everything named at length.
    fn long_names() -> Config {
        const NAME: &str = "The whole of the panel from the left of the stage, by the door";
        let source = |n: &str, device: String| SourceConfig { name: format!("{n}: {NAME}"), device, person: "Bartholomew Featherstonehaugh-Cholmondeley".into(), role: "Senior presenter and executive producer of the show".into(), ..Default::default() };
        let mut cfg = Config::default();
        cfg.sources = vec![source("1", "test".into()), source("2", format!("vptz:1: {NAME}")), source("3", format!("frame:1: {NAME}")), source("4", "media".into()), source("5", "srt-in:9000".into()), source("6", "phone:abc".into()), source("7", format!("ndi:STUDIO-MACBOOK-PRO-16.LOCAL ({NAME})")), source("8", format!("vptz:1: {NAME}")), source("9", NAME.into())];
        // (A close-up kept as a crop of a camera that isn't recorded: it has a ⚠ at the end.)
        cfg.sources[0].record = false;
        (cfg.sources[7].record, cfg.sources[7].save_as_crop) = (true, true);
        for (i, s) in cfg.sources.iter_mut().enumerate() {
            s.uid = i as u64 + 1;
            s.look.lut = Some(format!("/looks/{NAME}.cube").into());
            s.media.files = vec![format!("/films/{NAME}.mp4").into(), "/films/a.mp4".into()];
        }
        cfg.audio = (1..=3).map(|i| AudioConfig { name: format!("{i}: {NAME}"), device: "test".into(), uid: i, automix: true, duck: true, ..Default::default() }).collect();
        cfg.scenes = (1..=3).map(|i| crate::scene::Scene { name: format!("Scene {i}: {NAME}"), layers: vec![crate::scene::Layer::at(0, 0.0, 0.0, 1.0, 1.0), crate::scene::Layer::at(1, 0.6, 0.6, 0.3, 0.3)], ..Default::default() }).collect();
        cfg.mix.automix = true;
        cfg.mix.ducking = true;
        cfg.mix.talkback_input = cfg.audio[0].name.clone();
        cfg.mix.outputs = vec![crate::config::AudioOutput { name: format!("Headphones: {NAME}"), ..Default::default() }];
        cfg.auto_switch.rules = (1..=3).map(|i| crate::config::AutoRule { input: format!("{i}: {NAME}"), channel: 0, scene: format!("Scene {i}: {NAME}") }).collect();
        cfg.graphics = vec![crate::config::Graphic::title(NAME, NAME, NAME), crate::config::Graphic::ticker(&format!("Ticker: {NAME}"), NAME, NAME), crate::config::Graphic::clock(&format!("Clock: {NAME}"), crate::config::ClockKind::Time, NAME)];
        cfg.rotations = vec![crate::config::Rotation { name: NAME.into(), graphics: vec![NAME.into(), format!("Ticker: {NAME}"), format!("Gone: {NAME}")], ..Default::default() }];
        cfg.macros = vec![crate::config::Macro { name: NAME.into(), commands: vec![format!("scene:Scene 1: {NAME}"), format!("graphic:{NAME}:on"), format!("not a command: {NAME}")], ..Default::default() }];
        cfg.rundown.segments = vec![crate::config::Segment { name: NAME.into(), scene: format!("Scene 1: {NAME}"), cues: vec![format!("graphic:{NAME}:on")], ..Default::default() }];
        cfg.keys.custom = vec![crate::config::CustomKey { key: "G".into(), command: format!("graphic:{NAME}:toggle") }];
        cfg.midi.enabled = true;
        cfg.midi.mappings = vec![crate::config::MidiMapping { message: "note 36".into(), action: format!("scene:Scene 1: {NAME}") }];
        cfg.streaming.destinations = [Service::Youtube, Service::Twitch].map(|service| StreamDestination { name: NAME.into(), service, ..Default::default() }).to_vec();
        cfg.vertical.enabled = true;
        cfg.vertical.layouts = vec![crate::config::VerticalLayout { scene: format!("Scene 1: {NAME}"), mode: crate::config::VerticalMode::One, source: format!("1: {NAME}") }];
        cfg
    }

    /// No page is wider than the smallest window, whatever things are
    /// called: a page can't be scrolled sideways, so what's past the edge
    /// can't be read or pressed.
    #[test]
    fn long_names_fit_every_page_in_the_smallest_window() {
        let cfg = long_names();
        let info = SettingsContext {
            engine_facts: vec![("Wide angle of the whole panel, stage left, by the door".into(), "whole picture of Wide angle of the whole panel, stage left (couldn't load the library that finds people from its usual place)".into())],
            config_path: Some("/Users/somebody/Library/Application Support/Cutaway/shows for the whole of the season/settings.toml".into()),
            ..ctx(false)
        };
        // What the page gets in a window as small as it goes, less the rail
        // and the margins: at 100%, and at 150% in windows of 1280 and 1000.
        // (There a page's rows wrap, and its list goes over the settings.)
        const ROOMS: [f32; 3] = [908.0, 751.0, 575.0];
        let mut bad = Vec::new();
        for (room, s) in ROOMS.into_iter().flat_map(|r| Section::ALL.into_iter().map(move |s| (r, s))) {
            let egui = egui::Context::default();
            // (Every fold open.)
            egui.memory_mut(|m| m.set_everything_is_visible(true));
            let mut win = SettingsUi::new(cfg.clone()).open_at(s);
            let mut views: Vec<(String, Box<dyn Fn(&mut SettingsUi)>)> = vec![(String::new(), Box::new(|_| {}))];
            if s == Section::Sources {
                views = (0..cfg.sources.len()).map(|i| (cfg.sources[i].name.clone(), Box::new(move |w: &mut SettingsUi| w.sel_source = i) as Box<dyn Fn(&mut SettingsUi)>)).collect();
            }
            if s == Section::Mixing {
                views = vec![("mixer".into(), Box::new(|w| w.set_mix_view(MixView::Mixer))), ("phones".into(), Box::new(|w| w.set_mix_view(MixView::Phones)))];
            }
            if s == Section::Graphics {
                views = (0..cfg.graphics.len()).map(|i| (cfg.graphics[i].name.clone(), Box::new(move |w: &mut SettingsUi| w.sel_graphic = i) as Box<dyn Fn(&mut SettingsUi)>)).collect();
                views.push(("turns".into(), Box::new(|w| w.set_graphics_view(GraphicsView::Turns))));
            }
            for (name, set) in views {
                set(&mut win);
                let w = drawn(&egui, room, vec![], |ui| {
                    ui.scope(|ui| {
                        settings_look(ui);
                        ui.set_max_width(room);
                        win.page(ui, &info)
                    })
                    .response
                    .rect
                    .width()
                });
                if w > room + 0.5 {
                    let past = words(&egui, vec2(room, 4000.0), |ui| win.page(ui, &info)).into_iter().filter(|(_, r)| r.right() > room).map(|(t, _)| t);
                    bad.push(format!("{room} {s:?} {name}: {w} {:?}", past.collect::<Vec<_>>()));
                }
            }
        }
        assert!(bad.is_empty(), "wider than the window:\n{}", bad.join("\n"));
    }

    /// What the app does with what a page asked to save, over and over until
    /// it asks for nothing more (at most `most` times): how many times it asked.
    fn save_as_you_go(win: &mut SettingsUi, applied: &mut Config, most: usize) -> usize {
        let ctx = egui::Context::default();
        for n in 0..most {
            win.begin_pass(n as u64);
            win.forget_derived();
            let Some(SettingsAction::Live { cfg, base, .. }) = win.live_step(&ctx) else { return n };
            let mut now = applied.with_edits(&base, &cfg);
            now.assign_uids();
            now.sync_clock_format();
            *applied = now;
            win.applied_live(Ok(()), &cfg, applied);
        }
        most
    }

    /// One press of a page's "＋ …" or Duplicate, or of a choice in the menu
    /// that opens, is saved once and that's that. (One press of ＋ Segment used
    /// to add segments for as long as the page was open: review keys 1.)
    #[test]
    fn one_press_of_an_add_button_adds_once() {
        const SIZE: egui::Vec2 = vec2(908.0, 4000.0);
        let mut cfg = long_names();
        cfg.assign_uids();
        cfg.sync_clock_format();
        let info = self::ctx(false);
        let mut pages: Vec<(Section, fn(&mut SettingsUi))> = Section::ALL.into_iter().map(|s| (s, (|_| {}) as fn(&mut SettingsUi))).collect();
        pages.push((Section::Switching, |w| w.set_switch_view(SwitchView::Auto)));
        pages.push((Section::Mixing, |w| w.set_mix_view(MixView::Phones)));
        pages.push((Section::Graphics, |w| w.set_graphics_view(GraphicsView::Turns)));
        // The page opened afresh with these pressed one after another: what it
        // says then, and the page.
        let press = |(s, view): (Section, fn(&mut SettingsUi)), at: &[egui::Pos2]| {
            let egui = egui::Context::default();
            let mut win = SettingsUi::new(cfg.clone()).open_at(s);
            view(&mut win);
            let mut draw = |events: Vec<egui::Event>| {
                let _ = egui.run_ui(egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, SIZE)), events, ..Default::default() }, |ui| {
                    settings_look(ui);
                    win.page(ui, &info);
                });
            };
            draw(vec![]);
            draw(vec![]);
            for &pos in at {
                let button = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
                draw(vec![egui::Event::PointerMoved(pos)]);
                draw(vec![button(true)]);
                draw(vec![button(false)]);
            }
            (words(&egui, SIZE, |ui| win.page(ui, &info)), win)
        };
        // (Not those that open the system's own file window.)
        let adds = |t: &str| (t.starts_with('＋') || t == "Duplicate") && !t.starts_with("＋ Logo") && !t.starts_with("＋ Add sounds");
        let (mut bad, mut saved, mut pressed) = (Vec::new(), Vec::new(), 0);
        let mut seen = Vec::new();
        let mut settle = |page: Section, what: String, win: &mut SettingsUi| {
            let mut applied = cfg.clone();
            let n = save_as_you_go(win, &mut applied, 5);
            if n > 1 {
                bad.push(format!("{page:?}, {what}: saved {n} times or more"));
            }
            if n == 1 {
                saved.push(what);
            }
            if page == Section::Rundown && applied.rundown.segments.len() > 2 {
                bad.push(format!("{} segments", applied.rundown.segments.len()));
            }
        };
        for page in pages {
            let before = press(page, &[]).0;
            for (what, at) in before.iter().filter(|(t, _)| adds(t)) {
                pressed += 1;
                seen.push((page.0, what.clone()));
                let (after, mut win) = press(page, &[at.center()]);
                let menu: Vec<_> = if win.live_differs() || win.dirty() { vec![] } else { after.into_iter().filter(|(t, r)| !t.contains(['…', '›']) && !before.iter().any(|(b, br)| b == t && br == r)).collect() };
                settle(page.0, what.clone(), &mut win);
                for (item, r) in menu.into_iter().take(12) {
                    let mut win = press(page, &[at.center(), r.center()]).1;
                    settle(page.0, format!("{what} {item}"), &mut win);
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
        // (It did find them.)
        for what in ["＋ Segment", "Duplicate", "＋ Macro", "＋ Add a rule", "＋ Headphones", "＋ Add YouTube", "＋ Add graphics that take turns"] {
            assert!(saved.iter().any(|s| s.starts_with(what)), "{what} saved nothing: {saved:?} {seen:?}");
        }
        assert!(pressed > 15, "{pressed}");
    }

    /// Apply hands over the settings it was opened on with the edit, so the
    /// app puts on only what was changed here: a fader moved on the desk
    /// while Settings was open keeps its level (numbers audit #1), and a
    /// level changed here does apply. After a save, the next Apply starts
    /// from there.
    #[test]
    fn apply_keeps_desk_changes_made_meanwhile() {
        let mut cfg = Config::default();
        cfg.audio = vec![
            crate::config::AudioConfig { name: "Mic".into(), channels: 1, in_program: true, ..Default::default() },
            crate::config::AudioConfig { name: "Guest".into(), channels: 1, in_program: true, ..Default::default() },
        ];
        cfg.assign_uids();
        let mut live = cfg.clone();
        let mut win = SettingsUi::new(cfg);
        win.draft.audio[1].delay_ms = 40;
        // On the desk, while Settings is open.
        live.audio[0].gain_db = -18.0;
        live.transition.duration_ms = 1200;
        let SettingsAction::Apply { cfg, base, .. } = win.apply(&ctx(false)) else { panic!("applies") };
        let now = live.with_edits(&base, &cfg);
        assert_eq!(now.audio[0].gain_db, -18.0, "the fader moved on the desk stays");
        assert_eq!(now.transition.duration_ms, 1200);
        assert_eq!(now.audio[1].delay_ms, 40, "the change made in Settings applies");
        win.applied(Ok(()), &now);
        assert!(!win.dirty());
        // A level changed in Settings applies too, and the desk's other
        // change from before isn't undone by it.
        win.draft.audio[1].gain_db = -6.0;
        let SettingsAction::Apply { cfg, base, .. } = win.apply(&ctx(false)) else { panic!("applies") };
        let next = now.with_edits(&base, &cfg);
        assert_eq!((next.audio[0].gain_db, next.audio[1].gain_db), (-18.0, -6.0));
        assert_eq!(next.transition.duration_ms, 1200);
    }

    /// Just showing a level that isn't on a 0.5 dB step, or is below −40 dB,
    /// leaves it as it is, so the page doesn't look edited.
    #[test]
    fn showing_a_level_doesnt_change_it() {
        let ctx = egui::Context::default();
        for start in [-3.3, -55.0, 0.0, 12.0] {
            let mut g = start;
            for _ in 0..3 {
                let mut out = ctx.run_ui(Default::default(), |ui| {
                    gain_slider(ui, &mut g);
                });
                out.textures_delta.clear();
            }
            assert_eq!(g, start);
        }
    }

    /// Taking a source out while recording asks first; while not, it doesn't.
    #[test]
    fn asks_before_removing_while_recording() {
        let mut cfg = Config::default();
        cfg.sources = vec![
            SourceConfig { name: "Wide".into(), device: "test:bars".into(), ..Default::default() },
            SourceConfig { name: "Close".into(), device: "test:gradient".into(), ..Default::default() },
        ];
        cfg.assign_uids();
        let close_uid = cfg.sources[1].uid;
        let mut win = SettingsUi::new(cfg.clone());
        win.draft.sources.remove(1);
        win.draft.audio.clear();
        let mut info = ctx(true);
        info.on_air = vec![close_uid];
        assert!(matches!(win.apply(&info), SettingsAction::None));
        let check = win.confirm_remove.take().expect("asks");
        assert!(check.names.contains(&"Close".to_string()), "{:?}", check.names);
        assert_eq!(check.on_air, vec!["Close".to_string()]);
        assert!(matches!(win.apply(&ctx(false)), SettingsAction::Apply { .. }));
        assert!(win.confirm_remove.is_none());
        // Adding one while recording just applies.
        let mut win = SettingsUi::new(cfg.clone());
        win.draft.sources.push(SourceConfig { name: "New".into(), device: "test:smpte".into(), ..Default::default() });
        assert!(matches!(win.apply(&ctx(true)), SettingsAction::Apply { .. }));
    }

    /// Splitting a camera makes a close-up per person, side by side, cut
    /// from it and placed after it.
    #[test]
    fn splits_a_camera_into_close_ups() {
        let mut cfg = Config::default();
        cfg.sources = vec![
            SourceConfig { name: "Wide".into(), device: "test:bars".into(), width: 3840, height: 2160, ..Default::default() },
            SourceConfig { name: "Screen".into(), device: "test:gradient".into(), ..Default::default() },
        ];
        let mut win = SettingsUi::new(cfg).with_split(0, 2);
        let names: Vec<&str> = win.draft.sources.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Wide", "Wide left", "Wide right", "Screen"]);
        assert_eq!(win.sel_source, 1);
        let right = &win.draft.sources[2];
        assert_eq!(right.virtual_ptz_of(), Some("Wide"));
        assert_eq!((right.ptz.presets[0].x, right.ptz.presets[0].zoom), (0.75, 2.0));
        // Pixel for pixel: half a 4K picture is 1080p.
        assert_eq!((right.width, right.height), (1920, 1080));
        assert!(win.draft.validate().is_ok(), "{:?}", win.draft.validate());
        // Again, into three: they replace the two (the same names and
        // identities where they fit), never "Wide left 2".
        let (left, right) = (win.draft.sources[1].uid, win.draft.sources[2].uid);
        win.split_source(0, 3);
        let names: Vec<&str> = win.draft.sources.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Wide", "Wide left", "Wide middle", "Wide right", "Screen"]);
        assert_eq!((win.draft.sources[1].uid, win.draft.sources[3].uid), (left, right));
        assert_eq!(win.sel_source, 1);
        win.split_source(0, 2);
        let names: Vec<&str> = win.draft.sources.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Wide", "Wide left", "Wide right", "Screen"]);
        // A close-up isn't split again.
        let before = win.draft.sources.len();
        win.split_source(1, 2);
        assert_eq!(win.draft.sources.len(), before);
    }

    /// Splitting it again keeps who is in each close-up, and what else was
    /// set on it, where the close-up keeps its name (audit B21).
    #[test]
    fn splitting_again_keeps_who_is_in_each_close_up() {
        let mut cfg = Config::default();
        cfg.sources = vec![SourceConfig { name: "Wide".into(), device: "test:bars".into(), width: 3840, height: 2160, fps: 30, ..Default::default() }];
        let mut win = SettingsUi::new(cfg).with_split(0, 2);
        let left = &mut win.draft.sources[1];
        (left.person, left.role, left.on_drop_scene) = ("Maya Chen".into(), "Host".into(), "Break".into());
        (left.record, left.save_as_crop) = (false, true);
        left.look.brightness = 0.2;
        left.ptz.speed = 0.3;
        win.draft.sources[0].fps = 50;
        win.split_source(0, 3);
        let left = &win.draft.sources[1];
        assert_eq!((left.name.as_str(), left.person.as_str(), left.role.as_str(), left.on_drop_scene.as_str()), ("Wide left", "Maya Chen", "Host", "Break"));
        assert_eq!((left.record, left.save_as_crop, left.look.brightness, left.ptz.speed), (false, true, 0.2, 0.3));
        // The shot is the new split's.
        assert_eq!((left.width, left.height, left.fps), (1280, 720, 50));
        assert_eq!((left.ptz.presets.len(), left.ptz.presets[0].zoom), (1, 3.0));
        assert!(win.draft.sources[2].person.is_empty() && win.draft.sources[2].record, "the middle one is new");
    }

    /// The buttons under every list act the same way.
    #[test]
    fn list_buttons_add_copy_remove_and_move() {
        let mut v = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        let mut sel = 1;
        let new = |l: &[String]| Some(format!("new{}", l.len()));
        let copy = |x: &String, _: &[String]| format!("{x} copy");
        assert!(apply_list_edit(&mut v, &mut sel, ListEdit::Add, false, new, copy));
        assert_eq!((v.as_slice(), sel), (&["a".to_string(), "b".into(), "c".into(), "new3".into()][..], 3));
        sel = 1;
        assert!(apply_list_edit(&mut v, &mut sel, ListEdit::Add, true, new, copy));
        assert_eq!((v[2].as_str(), sel), ("new4", 2));
        sel = 0;
        apply_list_edit(&mut v, &mut sel, ListEdit::Duplicate, false, new, copy);
        assert_eq!((v[1].as_str(), sel), ("a copy", 1));
        apply_list_edit(&mut v, &mut sel, ListEdit::Down, false, new, copy);
        assert_eq!((v[2].as_str(), sel), ("a copy", 2));
        apply_list_edit(&mut v, &mut sel, ListEdit::Up, false, new, copy);
        apply_list_edit(&mut v, &mut sel, ListEdit::Up, false, new, copy);
        assert_eq!((v[0].as_str(), sel), ("a copy", 0));
        // Not past the ends.
        assert!(!apply_list_edit(&mut v, &mut sel, ListEdit::Up, false, new, copy));
        // Remove keeps a valid pick, also for the last; an empty list stays so.
        sel = v.len() - 1;
        apply_list_edit(&mut v, &mut sel, ListEdit::Remove, false, new, copy);
        assert_eq!(sel, v.len() - 1);
        let mut none: Vec<String> = Vec::new();
        let mut s0 = 0;
        for e in [ListEdit::Remove, ListEdit::Duplicate, ListEdit::Up, ListEdit::Down] {
            assert!(!apply_list_edit(&mut none, &mut s0, e, false, new, copy));
        }
        // A list with its own add buttons: ＋ Add does nothing here.
        assert!(!apply_list_edit(&mut v, &mut sel, ListEdit::Add, false, |_| None, copy));
    }

    /// The Advanced fold on Sound › Inputs opens for an input that has
    /// one of its rows changed, and says which; a new input has none.
    #[test]
    fn advanced_rows_that_are_changed_are_named() {
        let new = AudioConfig::default();
        assert!(input_advanced_changed(&new, 2).is_empty());
        // A one-channel mic taken as one channel is as it should be.
        assert!(input_advanced_changed(&AudioConfig { channels: 1, program_left: 1, program_right: 1, ..new.clone() }, 1).is_empty());
        assert_eq!(input_advanced_changed(&AudioConfig { channels: 8, program_left: 3, program_right: 4, ..new.clone() }, 8), ["Channels to capture", "Program left / right"]);
        assert_eq!(input_advanced_changed(&AudioConfig { duck: true, automix: true, split_channels: true, ..new.clone() }, 2), ["Duck under voices", "Auto-mix", "One file per channel"]);
        // Delay, gain and the rest in view don't open it.
        assert!(input_advanced_changed(&AudioConfig { delay_ms: 80, gain_db: -6.0, record: false, ..new }, 2).is_empty());
    }

    /// An input's live level is found by its identity in what's running,
    /// wherever it now sits in the list; new ones have none.
    #[test]
    fn input_levels_follow_the_input_not_its_place() {
        let mut cfg = Config::default();
        cfg.audio = vec![AudioConfig { name: "A".into(), uid: 11, ..Default::default() }, AudioConfig { name: "B".into(), uid: 12, ..Default::default() }];
        let meters = vec![Some(-20.0), Some(-6.0)];
        assert_eq!(input_level(&cfg, &meters, 11), Some(-20.0));
        assert_eq!(input_level(&cfg, &meters, 12), Some(-6.0));
        assert_eq!(input_level(&cfg, &meters, 99), None);
        assert_eq!(input_level(&cfg, &meters, 0), None);
        assert_eq!(input_level(&cfg, &[], 11), None);
        assert_eq!(input_level(&cfg, &[None, Some(-6.0)], 11), None, "not open yet");
        let levels = vec![vec![-30.0, -20.0], vec![-6.0]];
        assert_eq!(input_channels(&cfg, &levels, 12), Some(&vec![-6.0]));
        assert_eq!(input_channels(&cfg, &levels, 0), None);
    }

    /// While recording, a change that restarts a source asks first (with
    /// the close-ups cut from it); a new name title doesn't.
    #[test]
    fn asks_before_restarting_while_recording() {
        let mut cfg = Config::default();
        cfg.sources = vec![
            SourceConfig { name: "Wide".into(), device: "test:bars".into(), ..Default::default() },
            SourceConfig { name: "Alex".into(), device: "vptz:Wide".into(), ..Default::default() },
        ];
        cfg.assign_uids();
        let mut win = SettingsUi::new(cfg.clone());
        win.draft.sources[1].person = "Alex Smith".into();
        win.draft.sources[1].role = "Host".into();
        assert!(matches!(win.apply(&ctx(true)), SettingsAction::Apply { .. }));
        let mut win = SettingsUi::new(cfg.clone());
        win.draft.sources[0].delay_ms = 80;
        assert!(matches!(win.apply(&ctx(true)), SettingsAction::None));
        let check = win.confirm_remove.take().expect("asks");
        assert!(check.names.is_empty());
        assert_eq!(check.restarting, vec!["Wide".to_string(), "Alex".to_string()]);
        assert!(matches!(win.apply(&ctx(false)), SettingsAction::Apply { .. }));
    }

    /// A mic that reopens mid-recording asks too, like a camera (review D7).
    #[test]
    fn asks_before_reopening_an_input_while_recording() {
        let mut cfg = Config::default();
        cfg.audio = vec![crate::config::AudioConfig { name: "Guest mic".into(), device: "Mic A".into(), ..Default::default() }];
        cfg.assign_uids();
        let mut win = SettingsUi::new(cfg.clone());
        win.draft.audio[0].device = "Mic B".into();
        assert!(matches!(win.apply(&ctx(true)), SettingsAction::None));
        let check = win.confirm_remove.take().expect("asks");
        assert_eq!(check.inputs, vec!["Guest mic".to_string()]);
        assert!(matches!(win.apply(&ctx(false)), SettingsAction::Apply { .. }));
    }

    /// After applying, a source added in the window keeps the identity it
    /// was given, so applying again doesn't open it a second time.
    #[test]
    fn new_sources_keep_their_identity() {
        let mut cfg = Config::default();
        cfg.assign_uids();
        let mut win = SettingsUi::new(cfg.clone());
        win.draft.sources.push(SourceConfig { name: "New".into(), device: "test:smpte".into(), ..Default::default() });
        let mut now = win.draft.clone();
        now.assign_uids();
        win.applied(Ok(()), &now);
        assert_eq!(win.draft.sources.last().unwrap().uid, now.sources.last().unwrap().uid);
        assert!(!win.dirty());
    }
}
