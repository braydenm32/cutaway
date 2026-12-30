//! Settings, stored as TOML. Everything here can also be changed from the UI.

use crate::scene::Scene;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
#[derive(Default)]
pub struct Config {
    pub output: OutputConfig,
    pub program: ProgramConfig,
    pub transition: TransitionConfig,
    pub sources: Vec<SourceConfig>,
    pub audio: Vec<AudioConfig>,
    pub streaming: StreamingConfig,
    pub ui: UiConfig,
    /// Your own scenes. When empty, presets are generated from the sources.
    pub scenes: Vec<Scene>,
    /// Corners, borders and shadows for frames that don't fill the screen.
    pub style: FrameStyle,
    pub mix: MixConfig,
    pub auto_switch: AutoSwitchConfig,
    /// Logos, titles and other overlays above every scene.
    pub graphics: Vec<Graphic>,
    /// The show's own colours, for the titles, tickers and clocks that
    /// follow them.
    #[serde(skip_serializing_if = "ShowColors::is_default")]
    pub show_colors: ShowColors,
    pub display: DisplayConfig,
    pub remote: RemoteConfig,
    pub midi: MidiConfig,
    pub osc: OscConfig,
    pub podcast: PodcastConfig,
    pub captions: CaptionsConfig,
    /// Sound pads: jingles, stings and beds on keys, Stream Deck and MIDI.
    pub pads: Vec<Pad>,
    /// Syrinscape (online soundboard) control.
    pub syrinscape: SyrinscapeConfig,
    /// The show's running order.
    pub rundown: RundownConfig,
    /// Guests joining from a web browser by link.
    pub guests: GuestsConfig,
    /// Named lists of commands, run with one button.
    pub macros: Vec<Macro>,
    /// Instant replay.
    pub replay: ReplayConfig,
    /// The teleprompter.
    pub prompter: PrompterConfig,
    /// Viewer comments from the live chat, shown on screen.
    pub comments: CommentsConfig,
    /// The program (and sources) as NDI on the network.
    pub ndi_out: NdiOutConfig,
    /// A vertical (9:16) version of the show for Shorts, Reels and TikTok.
    pub vertical: VerticalConfig,
    /// Uploading takes to YouTube and Google Drive.
    pub upload: UploadConfig,
    /// Graphics that take turns on screen: sponsors, social handles, reminders.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rotations: Vec<Rotation>,
    /// Your own keyboard shortcuts.
    pub keys: KeysConfig,
    /// The next live stream, set up ahead.
    pub schedule: ScheduleConfig,
    /// Keys and passwords whose saved value couldn't be found when this
    /// was loaded (field, placeholder): saving keeps the placeholder. (One
    /// that belongs to a destination or a source stays in it instead.)
    #[serde(skip)]
    pub held_secrets: Vec<(String, String)>,
}

/// Graphics taking turns: every few minutes the next one comes on for a
/// while, then goes off.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Rotation {
    pub name: String,
    /// The graphics, by name, in the order they take turns.
    pub graphics: Vec<String>,
    /// How often one comes on, in minutes.
    pub every_minutes: f32,
    /// How long each stays on, in seconds.
    pub show_seconds: u32,
    /// When it starts and stops by itself.
    pub start: RotationStart,
}

impl Default for Rotation {
    fn default() -> Self {
        Rotation { name: "Sponsors".into(), graphics: Vec::new(), every_minutes: 10.0, show_seconds: 15, start: RotationStart::Live }
    }
}

/// When a rotation runs by itself (its button starts and stops it any time).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum RotationStart {
    /// Only from its button (or a command).
    Manual,
    /// While you're live.
    #[default]
    Live,
    /// While you're live or recording.
    OnAir,
}

impl RotationStart {
    pub const ALL: [RotationStart; 3] = [RotationStart::Live, RotationStart::OnAir, RotationStart::Manual];

    pub fn label(self) -> &'static str {
        match self {
            RotationStart::Manual => "only when I start it",
            RotationStart::Live => "while I'm live",
            RotationStart::OnAir => "while I'm live or recording",
        }
    }
}

/// Your own keyboard shortcuts, on top of (or instead of) the built-in ones.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct KeysConfig {
    /// Built-in shortcuts you've changed, by name ("record" = "Cmd+Shift+R").
    /// Several keys are separated by commas; an empty one turns it off.
    pub builtin: std::collections::BTreeMap<String, String>,
    /// Keys that run any command.
    pub custom: Vec<CustomKey>,
}

/// A key that runs a command, like "G" for "Graphic 2 Toggle".
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct CustomKey {
    pub key: String,
    pub command: String,
}


/// The next live stream, set up ahead: its YouTube event (with the page to
/// share before the show) and going live by itself at the start time.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct ScheduleConfig {
    pub title: String,
    pub description: String,
    /// The event page's picture (JPEG or PNG, up to 2 MB).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<PathBuf>,
    /// When it starts, in this computer's time: "2026-10-30 19:30".
    pub start: String,
    pub privacy: YoutubePrivacy,
    /// Go live by itself at the start time (if Cutaway is open).
    pub go_live: bool,
    /// The event made on YouTube ("" = none yet).
    pub youtube_id: String,
    /// That event has been streamed (or ended on YouTube): it's over.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub youtube_done: bool,
    /// What it's called on YouTube, and when it starts there (the title and
    /// start above may be changed since, for the next one).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub youtube_title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub youtube_start: String,
}

impl ScheduleConfig {
    /// The start time, if there is a valid one.
    pub fn start_time(&self) -> Option<chrono::DateTime<chrono::Local>> {
        crate::net::youtube_live::parse_local(&self.start)
    }

    /// Leave the event on YouTube, and be ready to make another.
    pub fn forget_event(&mut self) {
        self.youtube_id.clear();
        self.youtube_done = false;
        self.youtube_title.clear();
        self.youtube_start.clear();
    }

    /// What the event is called on YouTube. (Made by an older version: the
    /// title here.)
    pub fn event_title(&self) -> &str {
        if self.youtube_title.is_empty() { self.title.trim() } else { &self.youtube_title }
    }

    /// When the event starts, as it is on YouTube.
    pub fn event_start(&self) -> Option<chrono::DateTime<chrono::Local>> {
        if self.youtube_start.is_empty() { self.start_time() } else { crate::net::youtube_live::parse_local(&self.youtube_start) }
    }

    /// The event's start time has passed. (It may be running late, or on now.)
    pub fn event_due(&self, now: chrono::DateTime<chrono::Local>) -> bool {
        !self.youtube_id.is_empty() && self.start_time().is_some_and(|t| t < now)
    }

    /// The event on YouTube is last time's: streamed already, or half a day
    /// late.
    pub fn event_past(&self, now: chrono::DateTime<chrono::Local>) -> bool {
        self.event_due(now - chrono::Duration::hours(12)) || (self.youtube_done && !self.youtube_id.is_empty())
    }
}

/// Syrinscape Online: moods and sounds started from Cutaway's buttons,
/// keys, Stream Deck and scenes. Syrinscape's player plays them; its sound
/// comes in through an audio input (an app's sound, or a virtual cable).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct SyrinscapeConfig {
    pub enabled: bool,
    /// Your auth token (syrinscape.com/account/auth-token/). Keep it private.
    pub token: String,
    /// The buttons in Cutaway's Syrinscape panel.
    pub buttons: Vec<SyrinButton>,
}

/// What a Syrinscape button starts.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum SyrinKind {
    /// A mood (a whole scene's sound; starting one replaces the last).
    #[default]
    Mood,
    /// One element: a music track, ambience or sound effect.
    Element,
    /// Stop everything.
    StopAll,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct SyrinButton {
    pub name: String,
    pub kind: SyrinKind,
    /// Syrinscape's number for the mood or element.
    pub id: u64,
    /// Its soundset (for display).
    pub soundset: String,
    /// A sound that plays once and stops by itself: every press plays it.
    pub oneshot: bool,
}


#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Container {
    /// MP4, written crash-safe: a crash loses at most the last second (a
    /// power cut the last few), and the file is repaired on the next start.
    #[serde(alias = "mkv")]
    Mp4,
    /// Same, QuickTime flavoured (Final Cut Pro, Premiere, Resolve).
    Mov,
}

impl Container {
    pub fn extension(self) -> &'static str {
        match self {
            Container::Mp4 => "mp4",
            Container::Mov => "mov",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    H264,
    H265,
    /// Apple ProRes 422 Proxy / LT / 422 / HQ: large files, effortless editing.
    ProresProxy,
    ProresLt,
    Prores,
    ProresHq,
}

impl Codec {
    pub fn video_codec(self) -> crate::media::VideoCodec {
        use crate::media::{ProRes, VideoCodec};
        match self {
            Codec::H264 => VideoCodec::H264,
            Codec::H265 => VideoCodec::Hevc,
            Codec::ProresProxy => VideoCodec::ProRes(ProRes::Proxy),
            Codec::ProresLt => VideoCodec::ProRes(ProRes::Lt),
            Codec::Prores => VideoCodec::ProRes(ProRes::Standard),
            Codec::ProresHq => VideoCodec::ProRes(ProRes::Hq),
        }
    }

    pub fn is_prores(self) -> bool {
        self.video_codec().is_prores()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct OutputConfig {
    /// Each take goes into its own dated subfolder of this folder.
    pub folder: PathBuf,
    /// Take folders are named "<prefix>_<date>_<time>".
    pub take_prefix: String,
    pub container: Container,
    pub codec: Codec,
    /// "auto" picks the best encoder in this build ("videotoolbox" on a Mac).
    pub encoder: String,
    /// 0 = automatic, based on resolution and frame rate.
    pub iso_bitrate_kbps: u32,
    /// 0 = automatic.
    pub program_bitrate_kbps: u32,
    pub audio_bitrate_kbps: u32,
    /// Put the program audio mix into every per-source file, which makes
    /// multicam sync in an editor trivial.
    pub iso_audio: bool,
    /// 16, 24 or 32 (float) for the WAV files.
    pub wav_bit_depth: u32,
    /// Write a second copy of every file here as it records (another drive).
    pub backup_folder: Option<PathBuf>,
    /// Stamp every file with the time of day as timecode.
    pub timecode: bool,
    /// Save Final Cut Pro / Resolve (.fcpxml) and Premiere (.xml) timelines
    /// of the live edit with every take.
    pub export_timelines: bool,
    /// Also record small H.264 copies of every video file (in "Proxies"),
    /// for smooth editing on a laptop.
    pub proxies: bool,
    /// Width of the proxy files (at most).
    pub proxy_width: u32,
    /// Put each audio input on its own track in the Program file (after the
    /// mix, for re-balancing in an editor).
    pub input_tracks: bool,
    /// Input tracks as heard in the mix (after the fader and ON button)
    /// instead of before the fader.
    pub input_tracks_post_fader: bool,
    /// Save the recording mix as a WAV too.
    pub mix_wav: bool,
    /// Also record the program without graphics (Program_Clean), so titles
    /// and logos can be redone in the edit.
    pub clean_program: bool,
    /// REAPER (.rpp) and DAWproject (Fender Studio Pro, Bitwig, Cubase)
    /// sessions with every WAV on its own track.
    pub daw_sessions: bool,
    /// The take file Cutaway's DaVinci Resolve script builds a project from.
    pub resolve_project: bool,
    /// Length of an instant clip, in seconds.
    pub clip_seconds: u32,
}

impl OutputConfig {
    /// ProRes only goes in QuickTime files.
    pub fn effective_container(&self) -> Container {
        if self.codec.is_prores() {
            Container::Mov
        } else {
            self.container
        }
    }
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            folder: default_output_folder(),
            take_prefix: "Take".into(),
            container: Container::Mp4,
            codec: Codec::H264,
            encoder: "auto".into(),
            iso_bitrate_kbps: 0,
            program_bitrate_kbps: 0,
            audio_bitrate_kbps: 256,
            iso_audio: true,
            wav_bit_depth: 24,
            backup_folder: None,
            timecode: true,
            export_timelines: true,
            proxies: false,
            proxy_width: 960,
            input_tracks: false,
            input_tracks_post_fader: false,
            mix_wav: false,
            clean_program: false,
            daw_sessions: false,
            resolve_project: false,
            clip_seconds: 30,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CaptionPlace {
    Bottom,
    Top,
}

/// Live captions from speech recognition (on the device), and transcripts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CaptionsConfig {
    /// Listen and caption (needed for transcripts too).
    pub enabled: bool,
    /// Show captions on screen when Cutaway starts (the CC button turns
    /// them on and off).
    pub show: bool,
    /// Also burn them into the recording (otherwise the stream only; the
    /// recording gets caption files instead).
    pub on_recording: bool,
    /// What to listen to: "recording" (the mix), "stream", or an input's name.
    pub source: String,
    /// Language, e.g. "en-AU" ("" = the computer's).
    pub language: String,
    /// Text height as a fraction of the picture height.
    pub size: f32,
    pub lines: u32,
    pub place: CaptionPlace,
    /// They move out of the way of titles, tickers and other graphics that
    /// are up. Off in shows saved before they could.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_clear: bool,
    /// Save Transcript.txt and Captions.srt / .vtt with each take.
    pub transcript: bool,
    /// Windows and Linux (Whisper): the speech model to use.
    pub model: SpeechModel,
}

/// Whisper speech models (Windows and Linux; a Mac uses its own).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SpeechModel {
    /// Whisper base: quick on any computer.
    #[default]
    Fast,
    /// Whisper small: fewer mistakes, needs a stronger computer.
    Accurate,
}

impl Default for CaptionsConfig {
    fn default() -> Self {
        CaptionsConfig {
            enabled: false,
            show: true,
            on_recording: false,
            source: "recording".into(),
            language: String::new(),
            size: 0.045,
            lines: 2,
            place: CaptionPlace::Bottom,
            keep_clear: true,
            transcript: true,
            model: SpeechModel::Fast,
        }
    }
}

/// An audio-only copy of each take for podcast hosts: the recording mix,
/// brought to a standard loudness, with the markers as chapters.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PodcastConfig {
    pub enabled: bool,
    /// Integrated loudness to aim for: -16 LUFS suits Apple Podcasts and Spotify.
    pub target_lufs: f64,
    /// One channel (smaller; most speech podcasts are mono).
    pub mono: bool,
    pub bitrate_kbps: u32,
    /// Episode title ("" = the show name and date).
    pub title: String,
    /// The podcast's name, for the album tag ("" = the show name).
    pub show: String,
    pub author: String,
}

impl Default for PodcastConfig {
    fn default() -> Self {
        PodcastConfig { enabled: false, target_lufs: -16.0, mono: false, bitrate_kbps: 128, title: String::new(), show: String::new(), author: String::new() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ProgramConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// "#RRGGBB"
    pub background_color: String,
    /// Optional PNG/JPEG shown behind the frames.
    pub background_image: Option<PathBuf>,
    /// Width of the program monitor image in the UI.
    pub preview_width: u32,
    /// Width of each source thumbnail in the multiview.
    pub multiview_width: u32,
}

impl Default for ProgramConfig {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: 30,
            background_color: "#10131a".into(),
            background_image: None,
            preview_width: 960,
            multiview_width: 480,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TransitionMode {
    Cut,
    /// Frames glide to their new positions while sources fade in and out.
    Mix,
    /// A soft edge sweeps across, revealing the new scene.
    Wipe,
    /// The new scene slides in and pushes the old one out.
    Push,
    /// Fade through a colour (black by default).
    Dip,
    /// A video plays over the top and the scenes change under it.
    Stinger,
}

impl TransitionMode {
    pub const ALL: [TransitionMode; 6] = [TransitionMode::Cut, TransitionMode::Mix, TransitionMode::Wipe, TransitionMode::Push, TransitionMode::Dip, TransitionMode::Stinger];

    pub fn label(self) -> &'static str {
        match self {
            TransitionMode::Cut => "Cut",
            TransitionMode::Mix => "Mix",
            TransitionMode::Wipe => "Wipe",
            TransitionMode::Push => "Push",
            TransitionMode::Dip => "Dip",
            TransitionMode::Stinger => "Stinger",
        }
    }

    /// What it does, in a few words (the bank's ⋯ and Scenes › Switching).
    pub fn describe(self) -> &'static str {
        match self {
            TransitionMode::Cut => "Scenes change at once",
            TransitionMode::Mix => "Frames glide to their new places and cross-fade",
            TransitionMode::Wipe => "A soft edge sweeps across",
            TransitionMode::Push => "The new scene pushes the old one out",
            TransitionMode::Dip => "Through a colour (black unless set)",
            TransitionMode::Stinger => "A video plays over the change",
        }
    }

    /// Why the length doesn't apply to it, if it doesn't: a cut is instant
    /// and a stinger lasts as long as its video (numbers audit #14). The
    /// bank and Scenes › Switching grey the length for the same reason.
    pub fn fixed_length(self) -> Option<&'static str> {
        match self {
            TransitionMode::Cut => Some("A cut is instant. The length is for Mix and the other transitions."),
            TransitionMode::Stinger => Some("A stinger lasts as long as its video (Scenes › Switching)."),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            TransitionMode::Cut => "cut",
            TransitionMode::Mix => "mix",
            TransitionMode::Wipe => "wipe",
            TransitionMode::Push => "push",
            TransitionMode::Dip => "dip",
            TransitionMode::Stinger => "stinger",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    pub const ALL: [Direction; 4] = [Direction::Left, Direction::Right, Direction::Up, Direction::Down];

    pub fn label(self) -> &'static str {
        match self {
            Direction::Left => "Left",
            Direction::Right => "Right",
            Direction::Up => "Up",
            Direction::Down => "Down",
        }
    }

    /// Direction of travel as a unit vector (y down).
    pub fn vector(self) -> [f32; 2] {
        match self {
            Direction::Left => [-1.0, 0.0],
            Direction::Right => [1.0, 0.0],
            Direction::Up => [0.0, -1.0],
            Direction::Down => [0.0, 1.0],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TransitionConfig {
    pub mode: TransitionMode,
    pub duration_ms: u32,
    /// Which way wipes and pushes travel.
    pub direction: Direction,
    /// Colour dips go through.
    pub dip_color: String,
    /// Switch through a preview: pick the next scene, then Take.
    pub preview_mode: bool,
    pub stinger: StingerConfig,
    /// Fade to black: how long the fade takes.
    pub ftb_ms: u32,
    /// The recording and stream sound fade with it.
    pub ftb_audio: bool,
}

impl Default for TransitionConfig {
    fn default() -> Self {
        Self {
            mode: TransitionMode::Mix,
            duration_ms: 400,
            direction: Direction::Right,
            dip_color: "#000000".into(),
            preview_mode: false,
            stinger: StingerConfig::default(),
            ftb_ms: 1000,
            ftb_audio: true,
        }
    }
}

/// Where a stinger video keeps its see-through parts.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Matte {
    /// Right or below if the video is twice as wide or tall, else solid.
    #[default]
    Auto,
    /// The picture on the left, a black-and-white matte on the right.
    Right,
    /// The picture on top, the matte below.
    Below,
    /// Black is see-through (light effects on black).
    Black,
    /// No see-through parts: it covers the screen.
    Solid,
}

impl Matte {
    pub const ALL: [Matte; 5] = [Matte::Auto, Matte::Right, Matte::Below, Matte::Black, Matte::Solid];

    pub fn label(self) -> &'static str {
        match self {
            Matte::Auto => "Automatic",
            Matte::Right => "Matte on the right",
            Matte::Below => "Matte below",
            Matte::Black => "Black is see-through",
            Matte::Solid => "Solid (covers the screen)",
        }
    }
}

/// The stinger transition's video.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct StingerConfig {
    /// An MP4 or MOV file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
    /// When the scenes change under it, in ms from its start (0 = halfway).
    pub cut_ms: u32,
    pub matte: Matte,
    /// Its sound (played through the Sound pads input), in dB.
    pub volume_db: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SourceConfig {
    pub name: String,
    /// Which device. One of:
    ///   - the device name as listed by `cutaway --list-devices` (a partial,
    ///     case-insensitive match is fine), e.g. "Cam Link 4K"
    ///   - "#2" for the second detected video device
    ///   - "screen" to capture the main display; "screen:display:<name>",
    ///     "screen:window:<app>|<title>" or "screen:app:<app>" for another
    ///     display, a window or an app (see `platform::capture`)
    ///   - "test" or "test:<pattern>" for a generated test picture
    ///     (patterns: smpte, ball, pinwheel, spokes, gradient, snow, colors)
    ///   - "frame:<source name>" for an auto-framed close-up cut from
    ///     another (wide) source, following the people in it
    pub device: String,
    /// A camera's system ID (set when it's picked in the settings): tells
    /// cameras with the same name apart, and finds this one first. When it
    /// isn't plugged in (moved to another USB port, say), `device` is used.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub device_id: String,
    /// Capture size and rate. The source is scaled/rate-converted to this
    /// if the device can't provide it exactly, so every file is consistent.
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Record this source to its own file.
    pub record: bool,
    /// A close-up you aim (virtual PTZ): recorded as a crop of the wide
    /// camera's own file in the editor timelines, with no file of its own
    /// (one encoder fewer). Only when the wide camera records its own file.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub save_as_crop: bool,
    /// Delay this video, in milliseconds, to line it up with slower sources.
    pub delay_ms: u32,
    /// If it drops (no signal) while it's on air, cut to this scene (by
    /// name; "" = don't switch).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub on_drop_scene: String,
    /// Crop, mirror and colour (program only; the source's own file is untouched).
    pub look: SourceLook,
    /// Media player sources (device "media"): what to play.
    pub media: MediaConfig,
    /// Network inputs: how far behind real time to play, to ride out
    /// network hiccups.
    pub network_latency_ms: u32,
    /// Auto-framed sources (device "frame:<source>"): who to follow and how.
    pub framing: FramingConfig,
    /// Pan, tilt and zoom: a PTZ camera's controls, or a virtual one's
    /// (device "vptz:<source>") presets.
    pub ptz: PtzConfig,
    /// Who's in this picture, for name titles that follow the program
    /// ("" = nobody; a guest spot uses the name the guest typed).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub person: String,
    /// The line under their name: a role, a topic or a handle.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub role: String,
    /// What the camera itself is set to (typed in: most capture cards can't
    /// tell), for Check cameras' advice and next time's setup.
    #[serde(skip_serializing_if = "CameraNotes::is_empty")]
    pub camera: CameraNotes,
    /// Which source this is while Cutaway runs (never saved): a settings
    /// change finds the same source by it, however it was renamed or moved.
    #[serde(skip)]
    pub uid: u64,
}

/// How a PTZ camera is moved.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PtzControl {
    #[default]
    None,
    /// VISCA over IP (Sony, BirdDog, Panasonic…): UDP port 52381.
    ViscaIp,
    /// Plain VISCA over TCP (PTZOptics and many others): port 5678.
    ViscaTcp,
    /// Plain VISCA over UDP: port 1259.
    ViscaUdp,
    /// An NDI camera's own controls (NDI sources only).
    Ndi,
}

impl PtzControl {
    pub const ALL: [PtzControl; 5] = [PtzControl::None, PtzControl::ViscaIp, PtzControl::ViscaTcp, PtzControl::ViscaUdp, PtzControl::Ndi];

    pub fn label(self) -> &'static str {
        match self {
            PtzControl::None => "None",
            PtzControl::ViscaIp => "VISCA over IP (Sony, BirdDog, Panasonic: UDP 52381)",
            PtzControl::ViscaTcp => "VISCA over TCP (PTZOptics and others: 5678)",
            PtzControl::ViscaUdp => "VISCA over UDP (1259)",
            PtzControl::Ndi => "NDI (the camera's own controls)",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            PtzControl::ViscaIp => 52381,
            PtzControl::ViscaTcp => 5678,
            PtzControl::ViscaUdp => 1259,
            _ => 0,
        }
    }
}

/// A saved camera position. Real cameras keep their own (by number, in
/// order); virtual ones keep it here.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PtzPreset {
    pub name: String,
    /// Virtual: the centre of the shot (0..1 across and down the picture).
    pub x: f32,
    pub y: f32,
    /// Virtual: 1 = the whole picture, 2 = twice as close…
    pub zoom: f32,
    /// Its number (from 1), which it keeps when others are removed: what
    /// keys, macros and controllers call it by, and where a real camera
    /// keeps it (preset 1 is its memory 0). 0: its place in the list, as
    /// it was before presets had numbers (see `PtzConfig::preset_number`).
    #[serde(skip_serializing_if = "is_zero")]
    pub number: u32,
}

impl Default for PtzPreset {
    fn default() -> Self {
        PtzPreset { name: "Preset".into(), x: 0.5, y: 0.5, zoom: 1.0, number: 0 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PtzConfig {
    pub control: PtzControl,
    /// The camera's address: "192.168.1.50" or "192.168.1.50:52381".
    pub address: String,
    /// VISCA camera number (1–7; 1 for a camera on its own).
    pub camera: u8,
    /// How fast moves and preset recalls go (0.1–1).
    pub speed: f32,
    pub invert_pan: bool,
    pub invert_tilt: bool,
    pub presets: Vec<PtzPreset>,
    /// Virtual: how far it can zoom into the picture (1–4).
    pub max_zoom: f32,
    /// Virtual: how long a move to a preset takes.
    pub glide_seconds: f32,
}

impl Default for PtzConfig {
    fn default() -> Self {
        PtzConfig {
            control: PtzControl::None,
            address: String::new(),
            camera: 1,
            speed: 0.6,
            invert_pan: false,
            invert_tilt: false,
            presets: Vec::new(),
            max_zoom: 3.0,
            glide_seconds: 1.5,
        }
    }
}

impl PtzConfig {
    /// The number of the preset at place `i` in the list.
    pub fn preset_number(&self, i: usize) -> u32 {
        self.presets.get(i).map(|p| p.number).filter(|n| (1..=1000).contains(n)).unwrap_or(i as u32 + 1)
    }

    /// Where in the list the preset with this number is.
    pub fn preset_numbered(&self, number: u32) -> Option<usize> {
        (0..self.presets.len()).find(|&i| self.preset_number(i) == number)
    }

    /// The number for one more: after the highest, so what still calls a
    /// removed one doesn't go to the new shot.
    pub fn next_preset_number(&self) -> u32 {
        (0..self.presets.len()).map(|i| self.preset_number(i)).max().unwrap_or(0) + 1
    }

    /// Remove one; the others keep their numbers.
    pub fn remove_preset(&mut self, i: usize) {
        for k in 0..self.presets.len() {
            self.presets[k].number = self.preset_number(k);
        }
        if i < self.presets.len() {
            self.presets.remove(i);
        }
    }

    /// Add one under `number`, in its place in the list. Returns where.
    pub fn add_preset(&mut self, number: u32, preset: PtzPreset) -> usize {
        for k in 0..self.presets.len() {
            self.presets[k].number = self.preset_number(k);
        }
        let at = self.presets.iter().position(|p| p.number > number).unwrap_or(self.presets.len());
        self.presets.insert(at, PtzPreset { number, ..preset });
        at
    }

    /// Every preset's name by number (the first is preset 1's), empty where
    /// there's none.
    pub fn preset_names(&self) -> Vec<String> {
        (1..self.next_preset_number())
            .map(|n| match self.preset_numbered(n).map(|i| self.presets[i].name.clone()) {
                Some(name) if name.trim().is_empty() => format!("Preset {n}"),
                name => name.unwrap_or_default(),
            })
            .collect()
    }
}

impl SourceConfig {
    /// The source a virtual PTZ camera is cut from.
    pub fn virtual_ptz_of(&self) -> Option<&str> {
        let d = self.device.trim();
        crate::util::strip_prefix_ci(d, "vptz:").map(str::trim).filter(|s| !s.is_empty())
    }

    /// Moved by PTZ controls (a real PTZ camera or a virtual one).
    pub fn has_ptz(&self) -> bool {
        self.virtual_ptz_of().is_some() || self.ptz.control != PtzControl::None
    }
}

impl SourceConfig {
    /// The source an auto-framed source is cut from.
    pub fn framed_from(&self) -> Option<&str> {
        let d = self.device.trim();
        crate::util::strip_prefix_ci(d, "frame:").map(str::trim).filter(|s| !s.is_empty())
    }

    /// The wide source an auto-framed or virtual PTZ source is cut from
    /// (it shares that camera's timing: delay and rate).
    pub fn cut_from(&self) -> Option<&str> {
        self.framed_from().or_else(|| self.virtual_ptz_of())
    }

    /// The wide camera this close-up is recorded as a crop of, in place of
    /// a file of its own: a close-up you aim with "save as a crop" on, cut
    /// from a camera that records its own file. (Auto-framed close-ups
    /// drift all the time, so they always get their own file.)
    pub fn recorded_as_crop_of<'a>(&self, sources: &'a [SourceConfig]) -> Option<&'a SourceConfig> {
        if !(self.record && self.save_as_crop) {
            return None;
        }
        let from = self.virtual_ptz_of()?;
        sources.iter().find(|s| s.name.trim().eq_ignore_ascii_case(from) && s.record && s.cut_from().is_none())
    }

    /// Recorded to a file of its own (not off, and not kept as a crop).
    pub fn records_own_file(&self, sources: &[SourceConfig]) -> bool {
        self.record && self.recorded_as_crop_of(sources).is_none()
    }

    /// A close-up (virtual PTZ camera) set far bigger than the picture it
    /// really holds: its size and about how much detail it has (its widest
    /// preset's share of the camera it's cut from). Such a file is big for
    /// nothing. None when it's about right, or not a close-up.
    pub fn oversized(&self, sources: &[SourceConfig]) -> Option<((u32, u32), (u32, u32))> {
        let from = self.virtual_ptz_of()?;
        let wide = sources.iter().find(|s| s.name.trim().eq_ignore_ascii_case(from))?;
        let zoom = self.ptz.presets.iter().map(|p| p.zoom).fold(f32::INFINITY, f32::min);
        let zoom = if zoom.is_finite() { zoom.max(1.0) } else { 1.0 };
        let detail = ((wide.width as f32 / zoom).round() as u32, (wide.height as f32 / zoom).round() as u32);
        // Over twice the pixels (about 1.4 times each way) it really has.
        ((self.width as u64 * self.height as u64) > 2 * detail.0 as u64 * detail.1 as u64).then_some(((self.width, self.height), detail))
    }
}

/// What to say about a close-up recorded far bigger than its real detail.
pub fn oversized_note(name: &str, size: (u32, u32), detail: (u32, u32)) -> String {
    format!("{name} is recorded at {}×{} but holds only about {}×{} of real picture, so its file is far bigger than it needs to be. Set its size to {}×{} in Sources", size.0, size.1, detail.0, detail.1, detail.0 & !1, detail.1 & !1)
}

/// Who an auto-framed source follows.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum FramingFollow {
    /// Everyone in the picture, together.
    #[default]
    Everyone,
    /// The biggest face (usually whoever is closest).
    Largest,
    /// The person furthest left / in the middle / furthest right.
    Left,
    Middle,
    Right,
}

impl FramingFollow {
    pub const ALL: [FramingFollow; 5] = [FramingFollow::Everyone, FramingFollow::Largest, FramingFollow::Left, FramingFollow::Middle, FramingFollow::Right];

    pub fn label(self) -> &'static str {
        match self {
            FramingFollow::Everyone => "Everyone",
            FramingFollow::Largest => "Closest person",
            FramingFollow::Left => "Person on the left",
            FramingFollow::Middle => "Person in the middle",
            FramingFollow::Right => "Person on the right",
        }
    }
}

/// How tight an auto-framed shot is.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum FramingShot {
    /// Head and shoulders.
    #[default]
    CloseUp,
    /// Chest up.
    Medium,
    /// Waist up, with room around.
    Wide,
}

impl FramingShot {
    pub const ALL: [FramingShot; 3] = [FramingShot::CloseUp, FramingShot::Medium, FramingShot::Wide];

    pub fn label(self) -> &'static str {
        match self {
            FramingShot::CloseUp => "Close-up",
            FramingShot::Medium => "Medium",
            FramingShot::Wide => "Wide",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FramingConfig {
    pub follow: FramingFollow,
    pub shot: FramingShot,
    /// How long a move to a new framing takes, in seconds.
    pub reframe_seconds: f32,
    /// Never enlarge the wide picture more than this (1–3); higher allows
    /// tighter shots from a lower-resolution camera, but softer.
    pub max_zoom: f32,
}

impl Default for FramingConfig {
    fn default() -> Self {
        FramingConfig { follow: FramingFollow::Everyone, shot: FramingShot::CloseUp, reframe_seconds: 1.0, max_zoom: 1.5 }
    }
}

/// A playlist for a media player source.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct MediaConfig {
    /// Video files (MP4/MOV: H.264, HEVC, ProRes; AAC audio) and images.
    pub files: Vec<PathBuf>,
    /// Start again from the first item after the last.
    pub loop_playlist: bool,
    /// Start playing when the app starts.
    pub autoplay: bool,
    /// Start from the beginning whenever a scene with this source is taken.
    pub restart_on_air: bool,
    /// How long images stay up in a playlist.
    pub image_seconds: f32,
}

impl Default for MediaConfig {
    fn default() -> Self {
        MediaConfig { files: Vec::new(), loop_playlist: true, autoplay: true, restart_on_air: false, image_seconds: 5.0 }
    }
}

/// What kind of camera a source is, for Check cameras' advice.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CameraModel {
    /// A camera with its own exposure and white balance settings.
    Other,
    /// A webcam or built-in camera with no manual settings: fixed in Look.
    Webcam,
    /// Panasonic Lumix G85 (G80 outside the US) through a capture card.
    LumixG85,
}

impl CameraModel {
    pub const ALL: [CameraModel; 3] = [CameraModel::Other, CameraModel::LumixG85, CameraModel::Webcam];

    pub fn label(self) -> &'static str {
        match self {
            CameraModel::Other => "A camera with its own settings",
            CameraModel::LumixG85 => "Panasonic Lumix G85 / G80",
            CameraModel::Webcam => "Webcam or built-in camera (no manual settings)",
        }
    }

    /// The camera's own settings can be changed (otherwise fixes go in Look).
    pub fn has_settings(self) -> bool {
        self != CameraModel::Webcam
    }

    /// A guess from the device's name, until someone picks.
    pub fn guess(device: &str) -> CameraModel {
        let d = device.to_lowercase();
        let webcam = ["facetime", "macbook", "built-in", "integrated", "webcam", "iphone", "continuity", "c920", "c922", "brio", "lifecam", "usb camera"];
        if webcam.iter().any(|w| d.contains(w)) {
            CameraModel::Webcam
        } else {
            CameraModel::Other
        }
    }
}

/// A camera's own settings as last set (typed in: what you set on the
/// camera), and what the last Check cameras measured.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct CameraNotes {
    /// None: guessed from the device's name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<CameraModel>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub lens: String,
    /// "1/50"
    #[serde(skip_serializing_if = "String::is_empty")]
    pub shutter: String,
    /// "f/4"
    #[serde(skip_serializing_if = "String::is_empty")]
    pub aperture: String,
    /// "800"
    #[serde(skip_serializing_if = "String::is_empty")]
    pub iso: String,
    /// Kelvin, "4300K" (or a preset's name).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub white_balance: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub photo_style: String,
    /// "16-235" or "0-255".
    #[serde(skip_serializing_if = "String::is_empty")]
    pub luminance: String,
    /// "50 Hz, 25p"
    #[serde(skip_serializing_if = "String::is_empty")]
    pub frequency: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub focus: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub notes: String,
    /// The setup list's items ticked off (by their key).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub setup_done: Vec<String>,
    /// What the last check measured, to compare with next time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_check: Option<LastCheck>,
}

/// What Check cameras measured last time.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct LastCheck {
    /// "2026-11-12 17:40"
    pub when: String,
    /// Edge crispness (see `engine::camcheck`).
    pub sharpness: f32,
    /// Grain.
    pub noise: f32,
}

impl CameraNotes {
    pub fn is_empty(&self) -> bool {
        *self == CameraNotes::default()
    }

    /// The kind of camera, picked or guessed.
    pub fn model_for(&self, device: &str) -> CameraModel {
        self.model.unwrap_or_else(|| CameraModel::guess(device))
    }

    /// The settings typed in, as (label, value) for the ones filled.
    pub fn filled(&self) -> Vec<(&'static str, &str)> {
        [
            ("Lens", self.lens.as_str()),
            ("Shutter", &self.shutter),
            ("Aperture", &self.aperture),
            ("ISO", &self.iso),
            ("White balance", &self.white_balance),
            ("Photo Style", &self.photo_style),
            ("Luminance", &self.luminance),
            ("Frequency", &self.frequency),
            ("Focus", &self.focus),
        ]
        .into_iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .collect()
    }

    /// The camera's settings from another camera (what's measured and
    /// what's ticked stay this camera's own).
    pub fn copy_settings_from(&mut self, o: &CameraNotes) {
        let (model, notes, done, last) = (self.model, std::mem::take(&mut self.notes), std::mem::take(&mut self.setup_done), self.last_check.take());
        *self = CameraNotes { model: o.model.or(model), notes, setup_done: done, last_check: last, ..o.clone() };
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SourceLook {
    /// Percent of the picture trimmed from each edge.
    pub crop_left: f32,
    pub crop_right: f32,
    pub crop_top: f32,
    pub crop_bottom: f32,
    /// Flip left to right.
    pub mirror: bool,
    /// -1..1, 0 = unchanged.
    pub brightness: f32,
    /// -1 (cooler, bluer) .. 1 (warmer, more orange), 0 = unchanged.
    pub warmth: f32,
    /// -1 (greener) .. 1 (pinker), 0 = unchanged.
    pub tint: f32,
    /// 0..2, 1 = unchanged.
    pub contrast: f32,
    /// 0..2, 1 = unchanged (0 = black and white).
    pub saturation: f32,
    /// Remove a green (or blue) screen behind this source.
    pub chroma_key: bool,
    pub key_color: String,
    /// How much of the colour is removed (0..1).
    pub key_similarity: f32,
    /// Softness of the edge (0..1).
    pub key_smoothness: f32,
    /// Removes the screen's colour cast from edges and hair (0..1).
    pub key_spill: f32,
    /// Cut the people out of their surroundings, no green screen needed
    /// (what's behind shows the scene's background or the layers below).
    pub remove_background: bool,
    pub cutout_quality: CutoutQuality,
    /// What happens to the background once the people are found: cut out,
    /// blurred, or swapped for a picture.
    #[serde(skip_serializing_if = "BackgroundMode::is_remove")]
    pub background: BackgroundMode,
    /// Blurring: how much (0..1).
    pub background_blur: f32,
    /// Replacing: the picture.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_image: Option<PathBuf>,
    /// A colour LUT (.cube), e.g. a camera's log-to-Rec.709 conversion.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lut: Option<PathBuf>,
    /// How much of the LUT (0..1).
    pub lut_strength: f32,
}

/// What happens to the background behind the people (no green screen).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum BackgroundMode {
    /// Cut out: the scene's background or the layers below show instead.
    #[default]
    Remove,
    /// Blurred, like a portrait lens.
    Blur,
    /// Swapped for a picture.
    Replace,
}

impl BackgroundMode {
    pub const ALL: [BackgroundMode; 3] = [BackgroundMode::Blur, BackgroundMode::Replace, BackgroundMode::Remove];

    pub fn is_remove(&self) -> bool {
        *self == BackgroundMode::Remove
    }

    pub fn label(self) -> &'static str {
        match self {
            BackgroundMode::Remove => "cut out (what's below shows)",
            BackgroundMode::Blur => "blurred",
            BackgroundMode::Replace => "a picture instead",
        }
    }
}

/// How carefully people are cut out: finer edges cost more time.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CutoutQuality {
    Fast,
    #[default]
    Balanced,
    Best,
}

impl CutoutQuality {
    pub const ALL: [CutoutQuality; 3] = [CutoutQuality::Fast, CutoutQuality::Balanced, CutoutQuality::Best];

    pub fn label(self) -> &'static str {
        match self {
            CutoutQuality::Fast => "Fast",
            CutoutQuality::Balanced => "Balanced",
            CutoutQuality::Best => "Best edges",
        }
    }

    /// For the segmenter: 0 fast, 1 balanced, 2 accurate.
    pub fn level(self) -> u8 {
        match self {
            CutoutQuality::Fast => 0,
            CutoutQuality::Balanced => 1,
            CutoutQuality::Best => 2,
        }
    }
}

impl Default for SourceLook {
    fn default() -> Self {
        SourceLook {
            crop_left: 0.0,
            crop_right: 0.0,
            crop_top: 0.0,
            crop_bottom: 0.0,
            mirror: false,
            brightness: 0.0,
            warmth: 0.0,
            tint: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            chroma_key: false,
            key_color: "#00d040".into(),
            key_similarity: 0.4,
            key_smoothness: 0.08,
            key_spill: 0.1,
            remove_background: false,
            cutout_quality: CutoutQuality::Balanced,
            background: BackgroundMode::Remove,
            background_blur: 0.5,
            background_image: None,
            lut: None,
            lut_strength: 1.0,
        }
    }
}

impl SourceLook {

    /// Visible part of the picture as (left, top, right, bottom) fractions.
    pub fn crop_rect(&self) -> [f32; 4] {
        let c = |v: f32| (v / 100.0).clamp(0.0, 0.45);
        [c(self.crop_left), c(self.crop_top), 1.0 - c(self.crop_right), 1.0 - c(self.crop_bottom)]
    }

    /// Width/height of the visible part, for a source of `aspect`.
    pub fn cropped_aspect(&self, aspect: f32) -> f32 {
        let r = self.crop_rect();
        aspect * (r[2] - r[0]) / (r[3] - r[1]).max(0.01)
    }
}

/// A source's settings without those that change while it runs (its look,
/// playlist, framing, PTZ, whether it's recorded, who's in it and where to
/// cut if it drops): if these
/// differ, the source is reopened.
pub fn source_key(s: &SourceConfig) -> SourceConfig {
    SourceConfig {
        look: SourceLook::default(),
        media: MediaConfig::default(),
        framing: FramingConfig::default(),
        ptz: PtzConfig::default(),
        record: true,
        person: String::new(),
        role: String::new(),
        on_drop_scene: String::new(),
        camera: CameraNotes::default(),
        ..s.clone()
    }
}

/// The same for an audio input (level, routing, processing, ducking and
/// recording change while it runs).
pub fn audio_key(a: &AudioConfig) -> AudioConfig {
    AudioConfig {
        gain_db: 0.0,
        in_program: true,
        to_recording: true,
        to_stream: true,
        processing: VoiceProcessing::default(),
        duck: false,
        automix: false,
        record: true,
        split_channels: false,
        one_side_ok: false,
        ..a.clone()
    }
}

/// A new identity for a source, an input or a rundown segment.
pub fn next_uid() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl Default for SourceConfig {
    fn default() -> Self {
        Self {
            name: "Camera".into(),
            device: "test".into(),
            device_id: String::new(),
            width: 1920,
            height: 1080,
            fps: 30,
            record: true,
            save_as_crop: false,
            delay_ms: 0,
            on_drop_scene: String::new(),
            look: SourceLook::default(),
            media: MediaConfig::default(),
            network_latency_ms: 300,
            framing: FramingConfig::default(),
            ptz: PtzConfig::default(),
            person: String::new(),
            role: String::new(),
            camera: CameraNotes::default(),
            uid: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AudioConfig {
    pub name: String,
    /// Device name (partial match), "#N", "default", or "test".
    pub device: String,
    /// The sound input's system ID (set when it's picked in the settings):
    /// tells inputs with the same name apart (each capture card's sound),
    /// and finds this one first. When it isn't plugged in, `device` is used.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub device_id: String,
    /// How many channels to capture from the device. Every channel goes into
    /// the WAV file.
    pub channels: u32,
    /// Which input channels (1-based) feed the program's left and right.
    /// Use the same number twice for a mono source.
    pub program_left: u32,
    pub program_right: u32,
    pub gain_db: f64,
    /// Whether this input is heard in the program mix.
    pub in_program: bool,
    /// Record this input to WAV.
    pub record: bool,
    /// Write one mono WAV per channel instead of a single multichannel WAV.
    pub split_channels: bool,
    /// Delay this audio, in milliseconds, to line it up with the video.
    pub delay_ms: u32,
    /// Heard in the recording's mix (Program file and every ISO file).
    pub to_recording: bool,
    /// Heard in the live stream's mix.
    pub to_stream: bool,
    /// Voice processing for the mixes (the WAV stays untouched).
    pub processing: VoiceProcessing,
    /// Turned down automatically while others talk (music, pads, ambience).
    pub duck: bool,
    /// One of the mics the automatic mixer shares out (whoever's talking
    /// is up, the others go down).
    pub automix: bool,
    /// Asked about being heard on one side only, and answered (put in the
    /// middle, or left): not asked again.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub one_side_ok: bool,
    /// Which input this is while Cutaway runs (never saved), as for sources.
    #[serde(skip)]
    pub uid: u64,
}

/// A channel strip for a microphone. Off by default: a DAW's output is
/// usually already processed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct VoiceProcessing {
    pub enabled: bool,
    /// Removes rumble below this frequency (0 = off).
    pub high_pass_hz: f32,
    /// Quiets the mic when nobody is speaking into it.
    pub gate: bool,
    pub gate_threshold_db: f32,
    pub eq: bool,
    pub eq_low_db: f32,
    pub eq_mid_db: f32,
    pub eq_mid_hz: f32,
    pub eq_high_db: f32,
    /// Evens out loud and quiet speech.
    pub compressor: bool,
    pub comp_threshold_db: f32,
    pub comp_ratio: f32,
    pub comp_makeup_db: f32,
    /// Tames harsh "s" sounds.
    pub de_esser: bool,
    pub de_esser_threshold_db: f32,
    /// Turns down everything that isn't a voice (RNNoise): fans, hum,
    /// traffic, keyboards.
    pub noise_reduction: bool,
    /// How much (0–1): less keeps some room sound and is gentler on voices.
    pub noise_amount: f32,
}

impl Default for VoiceProcessing {
    fn default() -> Self {
        VoiceProcessing {
            enabled: false,
            high_pass_hz: 80.0,
            gate: false,
            gate_threshold_db: -50.0,
            eq: false,
            eq_low_db: 0.0,
            eq_mid_db: 0.0,
            eq_mid_hz: 2500.0,
            eq_high_db: 0.0,
            compressor: true,
            comp_threshold_db: -20.0,
            comp_ratio: 3.0,
            comp_makeup_db: 4.0,
            de_esser: false,
            de_esser_threshold_db: -30.0,
            noise_reduction: false,
            noise_amount: 1.0,
        }
    }
}

/// Where in Settings a validation problem lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProblemAt {
    Program,
    Source(usize),
    Audio(usize),
    Recording,
    Streaming,
    Control,
}

/// A settings problem, with where to fix it.
#[derive(Debug, Clone)]
pub struct Problem {
    pub message: String,
    pub at: ProblemAt,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Problem {}

/// A fresh audio input's name, from its device: the start of the device name, or "Mic" when there isn't one.
pub fn audio_input_name(device: &str) -> String {
    match device.trim() {
        "" | "default" => "Mic".into(),
        "test" => "Test tone".into(),
        d => {
            let n: String = d.chars().take(18).collect();
            let n = n.trim();
            if n.is_empty() { "Mic".into() } else { n.to_string() }
        }
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            name: "DAW".into(),
            device: "default".into(),
            device_id: String::new(),
            channels: 2,
            program_left: 1,
            program_right: 2,
            gain_db: 0.0,
            in_program: true,
            record: true,
            split_channels: false,
            delay_ms: 0,
            to_recording: true,
            to_stream: true,
            processing: VoiceProcessing::default(),
            duck: false,
            automix: false,
            one_side_ok: false,
            uid: 0,
        }
    }
}

impl AudioConfig {
    /// The sound pads' strip.
    pub fn is_pads(&self) -> bool {
        self.device.trim().eq_ignore_ascii_case("pads")
    }
}

/// Where a stream goes.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Service {
    Youtube,
    Twitch,
    Facebook,
    Kick,
    /// Any RTMP or RTMPS server (Restream, vMix, a media server, ...).
    CustomRtmp,
    /// SRT to a server or another machine (OBS, vMix, a receiver).
    Srt,
}

impl Service {
    pub const ALL: [Service; 6] =
        [Service::Youtube, Service::Twitch, Service::Facebook, Service::Kick, Service::CustomRtmp, Service::Srt];

    pub fn label(self) -> &'static str {
        match self {
            Service::Youtube => "YouTube",
            Service::Twitch => "Twitch",
            Service::Facebook => "Facebook",
            Service::Kick => "Kick",
            Service::CustomRtmp => "Custom RTMP / RTMPS",
            Service::Srt => "SRT",
        }
    }

    /// Server to fill in when the service is picked.
    pub fn default_server(self) -> &'static str {
        match self {
            // RTMPS: the stream key travels encrypted.
            Service::Youtube => "rtmps://a.rtmps.youtube.com:443/live2",
            // Twitch's own "Default" (nearest server), the secure one.
            Service::Twitch => "rtmps://ingest.global-contribute.live-video.net:443/app",
            Service::Facebook => "rtmps://live-api-s.facebook.com:443/rtmp",
            Service::Kick => "",
            Service::CustomRtmp => "rtmp://",
            Service::Srt => "srt://host:9000",
        }
    }

    pub fn help(self) -> &'static str {
        match self {
            Service::Youtube => "Stream key from YouTube Studio → Go live → Stream. The server is YouTube's secure (RTMPS) one; rtmp://a.rtmp.youtube.com/live2 works too.",
            Service::Twitch => "Stream key from Creator Dashboard → Settings → Stream. Most channels should stay at or below 6000 kbps. The server is Twitch's secure (RTMPS) one; rtmp://live.twitch.tv/app works too.",
            Service::Facebook => "Stream key from Live Producer → Streaming software. Facebook requires RTMPS.",
            Service::Kick => "Copy both the Stream URL and Stream key from your Kick creator dashboard.",
            Service::CustomRtmp => "Server URL and stream key from your platform or media server.",
            Service::Srt => "srt://host:port of the receiver. The key (optional) is sent as the SRT stream ID.",
        }
    }

    /// Where to copy a fresh stream key, for "didn't accept the key".
    pub fn key_where(self) -> &'static str {
        match self {
            Service::Youtube => "YouTube Studio → Go live → Stream",
            Service::Twitch => "the Twitch Creator Dashboard → Settings → Stream",
            Service::Facebook => "Facebook Live Producer → Streaming software",
            Service::Kick => "your Kick creator dashboard",
            Service::CustomRtmp | Service::Srt => "your streaming service",
        }
    }

    pub fn is_srt(self) -> bool {
        self == Service::Srt
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct StreamDestination {
    pub name: String,
    pub service: Service,
    /// rtmp://, rtmps:// or srt:// address, without the key.
    pub server: String,
    /// Stream key (kept in the Keychain or Credential Manager; see secrets.rs).
    /// For SRT, the stream ID, exactly as the receiver has it.
    pub key: String,
    pub enabled: bool,
    /// Gets the vertical (9:16) version instead of the program.
    pub vertical: bool,
}

impl Default for StreamDestination {
    fn default() -> Self {
        StreamDestination {
            name: "YouTube".into(),
            service: Service::Youtube,
            server: Service::Youtube.default_server().into(),
            key: String::new(),
            enabled: true,
            vertical: false,
        }
    }
}

/// A password written inside an address: an SRT passphrase
/// (`srt-in:9000?passphrase=…`, `srt://host:9000?passphrase=…`) or an RTMP
/// input's stream key (`rtmp-in:1935/…`).
#[derive(Debug)]
struct SecretInAddress {
    /// Where it's written.
    at: std::ops::Range<usize>,
    value: String,
    /// It's in the part of an address where some characters need encoding.
    encoded: bool,
}

/// How the name of such a password's field ends (see `with_secrets`).
const IN_ADDRESS: &str = ".password in the address";

fn secret_in_address(address: &str) -> Option<SecretInAddress> {
    let starts = |p: &str| crate::util::strip_prefix_ci(address.trim_start(), p).is_some();
    let found = if starts("rtmp-in:") {
        let at = address.find('/')? + 1..address.len();
        SecretInAddress { value: address[at.clone()].trim().to_string(), at, encoded: false }
    } else if starts("srt-in:") || starts("srt://") {
        let mut start = address.find('?')? + 1;
        let piece = address[start..].split('&').find(|piece| {
            let this = piece.starts_with("passphrase=");
            start += if this { 0 } else { piece.len() + 1 };
            this
        })?;
        let at = start + "passphrase=".len()..start + piece.len();
        SecretInAddress { value: crate::util::percent_decode(&address[at.clone()], false), at, encoded: true }
    } else {
        return None;
    };
    (!found.value.trim().is_empty()).then_some(found)
}

/// Why a settings file can't be read: which line, and what kind of mistake.
/// Never what's written there, which can be a stream key or the PIN: this
/// goes on screen, in the log and in problem reports.
pub fn misread(e: &toml::de::Error, text: &str, path: &Path) -> anyhow::Error {
    let line = e.span().map_or(1, |s| text.as_bytes()[..s.start.min(text.len())].iter().filter(|b| **b == b'\n').count() + 1);
    let said = e.message();
    let what = if said.starts_with("invalid type") {
        "the wrong kind of value there (text needs quotes round it, numbers and true or false don't)"
    } else if said.starts_with("unknown variant") || said.starts_with("invalid value") || said.starts_with("invalid length") {
        "a value there that this version of Cutaway doesn't know"
    } else if said.starts_with("duplicate") {
        "something there is in the file twice"
    } else if said.starts_with("missing field") {
        "something is missing there"
    } else {
        "a quote, a bracket or an = may be missing there"
    };
    anyhow::anyhow!("line {line} of {} isn't right: {what}", path.file_name().unwrap_or_default().to_string_lossy())
}

/// The passwords in a settings file's text that can't be read as settings (a
/// quote or a bracket is missing, say), and where: whatever follows `key =`
/// and the like, and the ones inside addresses. In order.
fn passwords_in_text(text: &str) -> Vec<(std::ops::Range<usize>, String)> {
    const NAMES: &[&str] = &["key", "client_secret", "refresh_token", "token", "turn_password", "youtube_api_key", "device", "server"];
    let mut found = Vec::new();
    let mut part = "";
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with('[') {
            part = line.trim();
        }
        // Each setting on the line (a list written by hand can have several).
        let mut from = 0;
        while let Some(rest) = line.get(from..) {
            let name_at = from + rest.len() - rest.trim_start_matches(|c: char| c.is_whitespace() || "[{,".contains(c)).len();
            let name_len = line[name_at..].find(|c: char| !(c.is_ascii_alphanumeric() || "_-.\"'".contains(c))).unwrap_or(line.len() - name_at);
            let name = line[name_at..name_at + name_len].rsplit('.').next().unwrap_or("").trim_matches(['"', '\'']);
            // The value: between its quotes, or as far as it goes.
            let after = &line[name_at + name_len..];
            let mut at = name_at + name_len + after.len() - after.trim_start_matches(|c: char| c == '=' || c.is_whitespace()).len();
            let quote = line[at..].chars().next().filter(|c| "\"'".contains(*c));
            at += line[at..].len() - line[at..].trim_start_matches(|c| Some(c) == quote).len();
            let mut end = at;
            let mut escaped = false;
            for c in line[at..].chars() {
                let ends = if quote.is_some() { Some(c) == quote && !escaped } else { ",}#".contains(c) };
                if ends || c == '\n' || c == '\r' {
                    break;
                }
                escaped = c == '\\' && !escaped && quote == Some('"');
                end += c.len_utf8();
            }
            if quote.is_none() {
                end = at + line[at..end].trim_end().len();
            }
            // (A shortcut's key isn't a password.)
            if NAMES.contains(&name) && !(name == "key" && part.contains("keys")) && end > at {
                let value = &line[at..end];
                let inside = matches!(name, "device" | "server").then(|| secret_in_address(value));
                match inside {
                    Some(None) => {}
                    Some(Some(s)) => found.push((start + at + s.at.start..start + at + s.at.end, s.value)),
                    None => {
                        let plain = toml::from_str::<std::collections::BTreeMap<String, String>>(&format!("v = \"{value}\"")).ok().filter(|_| quote == Some('"')).and_then(|mut m| m.remove("v"));
                        found.push((start + at..start + end, plain.unwrap_or_else(|| value.to_string())));
                    }
                }
            }
            // On to the next one, after a comma.
            match line[end..].find(',') {
                Some(i) => from = end + i + 1,
                None => break,
            }
        }
        start += line.len();
    }
    found
}

/// What an SRT destination was sent as before IDs were kept as typed: its
/// address, and the ID in it. (The key box took an ID written as in a web
/// address, and other SRT options after it.)
fn srt_id_from_before(server: &str, key: &str) -> (String, String) {
    const OPTIONS: &[&str] = &["passphrase", "latency", "mode", "transtype", "pbkeylen", "maxbw", "pkt_size", "rcvlatency", "peerlatency", "connect_timeout", "timeout"];
    let decode = |id: &str| crate::util::percent_decode(id, false);
    let Some((id, more)) = key.trim().split_once('&') else { return (server.to_string(), decode(key.trim())) };
    if more.split('&').all(|o| o.split_once('=').is_some_and(|(name, _)| OPTIONS.contains(&name))) {
        let server = server.trim();
        return (format!("{server}{}{more}", if server.contains('?') { '&' } else { '?' }), decode(id));
    }
    // An ID with & in it: what was sent was cut short there.
    (server.to_string(), key.trim().to_string())
}

impl StreamDestination {
    /// Full address handed to the network sink.
    pub fn url(&self) -> String {
        let server = self.server.trim();
        // (A placeholder is never sent as a key.)
        let key = Some(self.key.trim()).filter(|k| !crate::secrets::missing(k)).unwrap_or("");
        if self.service.is_srt() {
            if key.is_empty() {
                server.to_string()
            } else {
                let sep = if server.contains('?') { '&' } else { '?' };
                format!("{server}{sep}streamid={}", crate::net::google::encode(key))
            }
        } else if key.is_empty() {
            server.to_string()
        } else {
            format!("{}/{}", server.trim_end_matches('/'), key)
        }
    }

    /// Problem with this destination, if any (shown in settings).
    pub fn problem(&self) -> Option<String> {
        let server = self.server.trim().to_lowercase();
        if crate::secrets::missing(&self.key) {
            let what = if self.service.is_srt() { "stream ID" } else { "stream key" };
            return Some(format!("the saved {what} couldn't be read: allow Cutaway to use the {} and open it again, or type the {what} in again", crate::secrets::place()));
        }
        if self.service.is_srt() {
            if secret_in_address(self.server.trim()).is_some_and(|s| crate::secrets::missing(&s.value)) {
                return Some("the saved passphrase isn't here: type it in again, after passphrase= in the address".into());
            }
            if !server.starts_with("srt://") || server.len() <= "srt://".len() {
                return Some("the address must look like srt://host:port".into());
            }
        } else {
            if !(server.starts_with("rtmp://") || server.starts_with("rtmps://")) || server.ends_with("://") {
                return Some("the server must start with rtmp:// or rtmps://".into());
            }
            // A pasted address or a stray space breaks the address without
            // looking wrong in the hidden key box (review G12).
            let key = self.key.trim();
            if key.contains("://") || key.to_lowercase().starts_with("rtmp") {
                return Some("the stream key looks like a whole address: paste only the key (the last part, after the last /)".into());
            }
            if key.chars().any(char::is_whitespace) {
                return Some("the stream key has a space or line break in it: paste it again".into());
            }
            if self.key.trim().is_empty() {
                // Custom servers may take the stream name in the URL itself
                // (rtmp://host/app/name); the big services always need a key.
                let path_parts = server
                    .split("://")
                    .nth(1)
                    .map(|rest| rest.split('/').skip(1).filter(|p| !p.is_empty()).count())
                    .unwrap_or(0);
                if self.service != Service::CustomRtmp || path_parts < 2 {
                    return Some("add the stream key".into());
                }
            }
        }
        if self.service == Service::Facebook && server.starts_with("rtmp://") {
            return Some("Facebook only accepts rtmps://".into());
        }
        None
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct StreamingConfig {
    /// Stream picture size; the program is scaled to this.
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub video_bitrate_kbps: u32,
    pub audio_bitrate_kbps: u32,
    /// "auto" or an encoder name (see `encoder` under [output]).
    pub encoder: String,
    /// Reconnect a destination that drops, with increasing waits.
    pub auto_reconnect: bool,
    /// Give up after this many attempts in a row (0 = keep trying).
    pub max_retries: u32,
    /// Start recording automatically when going live.
    pub record_when_live: bool,
    /// Lower the video bitrate while a connection can't keep up (and bring
    /// it back once it can).
    pub adaptive_bitrate: bool,
    pub destinations: Vec<StreamDestination>,
    /// SRT stream IDs are kept exactly as the receiver has them. Not there:
    /// a file from before that, when they were written as in a web address.
    #[serde(default = "no")]
    pub srt_ids_as_typed: bool,
}

fn no() -> bool {
    false
}

impl Default for StreamingConfig {
    fn default() -> Self {
        StreamingConfig {
            width: 1920,
            height: 1080,
            fps: 30,
            video_bitrate_kbps: 6000,
            audio_bitrate_kbps: 160,
            encoder: "auto".into(),
            auto_reconnect: true,
            max_retries: 0,
            record_when_live: false,
            adaptive_bitrate: true,
            destinations: Vec::new(),
            srt_ids_as_typed: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct UiConfig {
    /// Interface zoom (1.0 = normal).
    pub scale: f32,
    /// No longer used (stopping always takes a hold or a yes); kept so old
    /// settings files still load.
    pub confirm_stop_recording: bool,
    pub confirm_end_stream: bool,
    /// Name of the show profile these settings belong to ("" = none).
    pub profile: String,
    /// Run the pre-show check before recording or going live.
    pub check_before_start: bool,
    /// Ask GitHub whether there's a newer Cutaway, at start.
    pub check_updates: bool,
    /// Download a newer Cutaway by itself and put it in when Cutaway closes.
    pub auto_update: bool,
    /// A newer version you chose not to hear about again.
    pub skip_version: String,
    /// The scheduled start Cutaway last went live for by itself, so that
    /// opening it again soon after doesn't go live a second time.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub went_live_for: String,
    /// The panels on the right, in the order you dragged them into (see
    /// `PANELS`; any left out keep their usual place).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub panel_order: Vec<String>,
    /// Panels on the right folded down to their heading.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub folded: Vec<String>,
    /// Panels you opened yourself. Only matters for a panel that would
    /// start folded on its own (see `fold_state`): once it's here, it
    /// stays open.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opened: Vec<String>,
    /// How wide the column on the right was dragged (0 = its usual width).
    #[serde(skip_serializing_if = "is_zero_f32")]
    pub column_width: f32,
    /// Times of day show as 12-hour time (3:05 PM), not 24-hour: the one
    /// setting for the top bar, clock graphics, the second screen and
    /// scheduled times (numbers audit #8; `Config::sync_clock_format`).
    pub clock_12h: bool,
    /// The "Which one do I want?" card on Sources › Close-ups & PTZ was
    /// closed ("Which one?" there opens it again).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hide_closeup_help: bool,
    /// The app's look (More › App › General › Appearance).
    #[serde(skip_serializing_if = "Look::is_dark")]
    pub look: Look,
}

/// How Cutaway's own window looks. On-air graphics have nothing to do with
/// it. The colours are in `ui::theme`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Look {
    /// Cool blue-grey dark: Cutaway's look since the start.
    #[default]
    Dark,
    /// Pale grey and white, for bright rooms and daytime.
    Light,
    /// Plain dark grey with no colour of its own, like an edit suite.
    Charcoal,
    /// Light or Dark, whichever the computer is set to.
    #[serde(alias = "system")]
    Match,
}

impl Look {
    pub const ALL: [Look; 4] = [Look::Dark, Look::Light, Look::Charcoal, Look::Match];

    pub fn label(self) -> &'static str {
        match self {
            Look::Dark => "Dark",
            Look::Light => "Light",
            Look::Charcoal => "Charcoal grey",
            Look::Match => "Match my computer",
        }
    }

    fn is_dark(&self) -> bool {
        *self == Look::Dark
    }
}

impl UiConfig {
    /// Settings about this computer rather than the show: interface size,
    /// look, updates and the scheduled start already used. Switching shows, importing settings or starting over
    /// keeps this computer's, so they never change behind your back.
    pub fn keep_this_computers(&mut self, now: &UiConfig) {
        self.scale = now.scale;
        self.check_updates = now.check_updates;
        self.auto_update = now.auto_update;
        self.skip_version = now.skip_version.clone();
        self.went_live_for = now.went_live_for.clone();
        self.hide_closeup_help = now.hide_closeup_help;
        self.look = now.look;
    }
}

fn is_zero_f32(v: &f32) -> bool {
    *v == 0.0
}

/// The panels in the column on the right of the main window, in their usual
/// order: the most used first (shots/1-usage-audit.md: graphics, stream,
/// sound pads, comments, PTZ, then the ones used rarely).
pub const PANELS: [&str; 10] = ["graphics", "stream", "sound", "comments", "ptz", "rundown", "guests", "uploads", "macros", "prompter"];

impl UiConfig {
    /// The panels on the right in the order they're shown: the ones you
    /// moved where you put them, and any you didn't (or new ones) after the
    /// panel they usually follow.
    pub fn panel_order(&self) -> Vec<&'static str> {
        let mut out: Vec<&'static str> = Vec::new();
        for p in &self.panel_order {
            if let Some(known) = PANELS.iter().find(|k| **k == p.as_str()) {
                if !out.contains(known) {
                    out.push(known);
                }
            }
        }
        for (i, p) in PANELS.iter().enumerate() {
            if !out.contains(p) {
                let at = PANELS[..i].iter().rev().find_map(|q| out.iter().position(|o| o == q)).map_or(0, |x| x + 1);
                out.insert(at, p);
            }
        }
        out
    }

    /// Put `panel` just above `before` (or at the bottom, for `None`).
    pub fn move_panel(&mut self, panel: &str, before: Option<&str>) {
        let mut order = self.panel_order();
        let Some(from) = order.iter().position(|p| *p == panel) else { return };
        let p = order.remove(from);
        let to = before.and_then(|b| order.iter().position(|o| *o == b)).unwrap_or(order.len());
        order.insert(to, p);
        self.panel_order = if order == PANELS { Vec::new() } else { order.iter().map(|s| s.to_string()).collect() };
    }

    pub fn is_folded(&self, panel: &str) -> bool {
        self.folded.iter().any(|p| p == panel)
    }

    /// What you chose for a panel: `Some(true)` folded, `Some(false)`
    /// opened, `None` when you haven't chosen (it starts however suits
    /// the show).
    pub fn fold_state(&self, panel: &str) -> Option<bool> {
        if self.is_folded(panel) {
            Some(true)
        } else if self.opened.iter().any(|p| p == panel) {
            Some(false)
        } else {
            None
        }
    }

    /// Fold a panel or open it, and remember that as your choice.
    pub fn set_folded(&mut self, panel: &str, folded: bool) {
        self.folded.retain(|p| p != panel);
        self.opened.retain(|p| p != panel);
        if folded {
            self.folded.push(panel.to_string());
        } else {
            self.opened.push(panel.to_string());
        }
    }
}

impl Default for UiConfig {
    fn default() -> Self {
        UiConfig { scale: 1.0, confirm_stop_recording: false, confirm_end_stream: true, profile: String::new(), check_before_start: false, check_updates: true, auto_update: false, skip_version: String::new(), went_live_for: String::new(), panel_order: Vec::new(), folded: Vec::new(), opened: Vec::new(), column_width: 0.0, clock_12h: false, hide_closeup_help: false, look: Look::Dark }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FrameStyle {
    /// Corner rounding, in pixels of a 1080p picture (a 4K one has twice as
    /// many), so it looks the same whatever size the program is.
    pub corner_radius: f32,
    /// Border width, the same way (0 = none).
    pub border_width: f32,
    pub border_color: String,
    /// Drop shadow strength, 0..1 (0 = none).
    pub shadow: f32,
    /// False in a file from when the sizes were pixels of the show's own
    /// picture (see `Config::adopt_frame_sizes`).
    #[serde(default)]
    pub for_1080: bool,
}

impl FrameStyle {
    /// A program picture's pixels for each of a 1080p one's.
    pub fn scale(canvas: (u32, u32)) -> f32 {
        (canvas.0.min(canvas.1) as f32 / 1080.0).max(0.1)
    }
}

impl Default for FrameStyle {
    fn default() -> Self {
        FrameStyle { corner_radius: 16.0, border_width: 0.0, border_color: "#ffffff".into(), shadow: 0.0, for_1080: true }
    }
}

/// What's heard where.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct MixConfig {
    /// Stops the mixes from clipping.
    pub limiter: bool,
    pub limiter_ceiling_db: f32,
    /// Keep the stream at a steady loudness (what YouTube, Twitch and
    /// Spotify normalise to). The recording is left as mixed.
    pub stream_levelling: bool,
    pub stream_target_lufs: f32,
    /// Headphone / monitor output device ("" = off).
    pub monitor_device: String,
    /// "program", "stream", or an input's name (solo).
    pub monitor_source: String,
    pub monitor_volume_db: f32,
    /// Automatic mic mixing: the mics marked for it share one level, so
    /// whoever is talking is up and the others go down.
    pub automix: bool,
    /// Ducking on: inputs marked to duck go down while others talk.
    pub ducking: bool,
    /// Ducking: inputs marked to duck go down by this much while others talk.
    pub duck_db: f32,
    /// What counts as talking (the loudest other input, after its fader).
    pub duck_threshold_db: f32,
    /// How long after the talking stops before the ducked inputs come back.
    pub duck_release_ms: u32,
    /// Extra outputs: presenters' headphones, mix-minus returns for callers.
    pub outputs: Vec<AudioOutput>,
    /// The producer's talkback mic ("" = none). Never heard in the
    /// recording or the stream; only in outputs with talkback on.
    pub talkback_input: String,
    /// While talking back, what else is in those outputs dips by this much.
    pub talkback_dim_db: f32,
    /// Remote guests hear talkback too.
    pub talkback_to_guests: bool,
}

/// An audio output fed with a mix: presenters' headphones, or a mix-minus
/// return for a caller (everything except their own voice).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AudioOutput {
    pub name: String,
    /// Output device (as listed in Settings; "" or "default" = the system output).
    pub device: String,
    /// Output channels (1-based), e.g. 3 and 4 on an interface.
    pub left: u32,
    pub right: u32,
    /// "recording" or "stream": which mix it starts from.
    pub mix: String,
    /// Inputs left out (a caller's own voice).
    pub minus: Vec<String>,
    /// Talkback is heard here.
    pub talkback: bool,
    pub volume_db: f32,
}

impl Default for AudioOutput {
    fn default() -> Self {
        AudioOutput {
            name: "Headphones".into(),
            device: String::new(),
            left: 1,
            right: 2,
            mix: "recording".into(),
            minus: Vec::new(),
            talkback: true,
            volume_db: 0.0,
        }
    }
}

/// How a sound pad plays.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum PadMode {
    /// Plays to the end; pressing again stops it.
    #[default]
    Once,
    /// Plays round and round until pressed again.
    Loop,
    /// Plays while the pad is held down.
    Hold,
}

impl PadMode {
    pub const ALL: [PadMode; 3] = [PadMode::Once, PadMode::Loop, PadMode::Hold];
    pub fn label(self) -> &'static str {
        match self {
            PadMode::Once => "play once",
            PadMode::Loop => "loop",
            PadMode::Hold => "while held",
        }
    }
}

/// A sound on a pad.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Pad {
    pub name: String,
    /// WAV, AIFF, MP3, AAC/M4A, FLAC, Ogg or CAF.
    pub file: PathBuf,
    pub mode: PadMode,
    pub gain_db: f32,
    /// Fade when stopped early, in milliseconds.
    pub fade_ms: u32,
    /// Button colour.
    pub color: String,
}

impl Default for Pad {
    fn default() -> Self {
        Pad { name: "Pad".into(), file: PathBuf::new(), mode: PadMode::Once, gain_db: 0.0, fade_ms: 300, color: "#3b6fd8".into() }
    }
}

impl Default for MixConfig {
    fn default() -> Self {
        MixConfig {
            limiter: true,
            limiter_ceiling_db: -1.0,
            stream_levelling: false,
            stream_target_lufs: -14.0,
            monitor_device: String::new(),
            monitor_source: "program".into(),
            monitor_volume_db: 0.0,
            automix: false,
            ducking: false,
            duck_db: -12.0,
            duck_threshold_db: -40.0,
            duck_release_ms: 800,
            outputs: Vec::new(),
            talkback_input: String::new(),
            talkback_dim_db: -12.0,
            talkback_to_guests: false,
        }
    }
}

/// Cut to whoever is talking.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AutoSwitchConfig {
    /// On when the app starts.
    pub enabled: bool,
    pub rules: Vec<AutoRule>,
    /// Level that counts as talking.
    pub threshold_db: f32,
    /// Someone must talk this long before the shot changes.
    pub hold_ms: u32,
    /// Shortest time a shot stays up.
    pub min_shot_s: f32,
    /// Scene for crosstalk and long shots ("" = none).
    pub wide_scene: String,
    /// Go wide when several people talk at once.
    pub wide_on_crosstalk: bool,
    /// After this long on one person, show the wide shot for a moment (0 = never).
    pub max_shot_s: f32,
    /// How long that wide shot stays up.
    pub wide_for_s: f32,
    /// After you switch by hand, automatic switching waits this long.
    pub manual_pause_s: f32,
}

impl Default for AutoSwitchConfig {
    fn default() -> Self {
        AutoSwitchConfig {
            enabled: false,
            rules: Vec::new(),
            threshold_db: -40.0,
            hold_ms: 500,
            min_shot_s: 3.0,
            wide_scene: String::new(),
            wide_on_crosstalk: true,
            max_shot_s: 0.0,
            wide_for_s: 4.0,
            manual_pause_s: 8.0,
        }
    }
}

/// "When this mic talks, show this scene."
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct AutoRule {
    /// Audio input name.
    pub input: String,
    /// Channel of that input (1-based; 0 = all channels).
    pub channel: u32,
    pub scene: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GraphicKind {
    /// A PNG (with transparency) or JPEG.
    Image,
    /// A name title (lower third) with editable text.
    Title,
    /// A clock, countdown or stopwatch.
    Clock,
    /// A band with scrolling text (`title`: the items, one per line;
    /// `subtitle`: a label at the left, "" for none).
    Ticker,
    /// A web page (`url`: a web address or an HTML file), drawn with its
    /// transparency at `page_size`, like a browser source.
    Web,
}

/// What a clock graphic shows.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ClockKind {
    /// The time of day.
    #[default]
    Time,
    /// Counting down to a time of day ("Starting in 4:59").
    Until,
    /// Counting down from a length, started by a button or command.
    Countdown,
    /// Counting up, started by a button or command.
    Stopwatch,
    /// Time left in the rundown's current segment.
    Segment,
}

impl ClockKind {
    pub const ALL: [ClockKind; 5] = [ClockKind::Time, ClockKind::Until, ClockKind::Countdown, ClockKind::Stopwatch, ClockKind::Segment];

    pub fn label(self) -> &'static str {
        match self {
            ClockKind::Time => "Time of day",
            ClockKind::Until => "Countdown to a time",
            ClockKind::Countdown => "Countdown",
            ClockKind::Stopwatch => "Stopwatch",
            ClockKind::Segment => "Rundown segment time left",
        }
    }

    /// Started and stopped by buttons and commands.
    pub fn is_timer(self) -> bool {
        matches!(self, ClockKind::Countdown | ClockKind::Stopwatch)
    }
}

/// How a graphic comes on and goes off.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Motion {
    /// Fades in and out where it is.
    #[default]
    Fade,
    /// Slides in from the nearest side, and back out.
    Slide,
    /// Drawn on from left to right; off the same way back.
    Wipe,
    /// Rises a little into place as it fades in.
    Rise,
    /// Grows into place from slightly smaller.
    Pop,
}

impl Motion {
    pub fn is_fade(&self) -> bool {
        *self == Motion::Fade
    }

    pub const ALL: [Motion; 5] = [Motion::Fade, Motion::Slide, Motion::Wipe, Motion::Rise, Motion::Pop];

    pub fn label(self) -> &'static str {
        match self {
            Motion::Fade => "Fade",
            Motion::Slide => "Slide in from the side",
            Motion::Wipe => "Wipe on",
            Motion::Rise => "Rise into place",
            Motion::Pop => "Pop in",
        }
    }
}

/// How a title is drawn.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TitleLook {
    /// A box, with a thin line in the text colour down its left edge.
    #[default]
    Box,
    /// The box with a solid bar in the accent colour down its left edge.
    AccentBar,
    /// The name on a band of the accent colour, the second line on a band
    /// of the background colour under it.
    TwoTone,
    /// Large text on a band right across the picture.
    BoldBanner,
}

impl TitleLook {
    pub const ALL: [TitleLook; 4] = [TitleLook::Box, TitleLook::AccentBar, TitleLook::TwoTone, TitleLook::BoldBanner];

    pub fn is_box(&self) -> bool {
        *self == TitleLook::Box
    }

    pub fn label(self) -> &'static str {
        match self {
            TitleLook::Box => "Box",
            TitleLook::AccentBar => "Accent bar",
            TitleLook::TwoTone => "Two-tone",
            TitleLook::BoldBanner => "Bold banner",
        }
    }

    /// What it looks like, in a line.
    pub fn tip(self) -> &'static str {
        match self {
            TitleLook::Box => "The name over the second line in a box, with a thin line in the text colour",
            TitleLook::AccentBar => "The box, with a solid bar in the accent colour down its left edge",
            TitleLook::TwoTone => "The name on a band of the accent colour, the second line on the background colour under it",
            TitleLook::BoldBanner => "Large text on a band right across the picture, whatever the title's width",
        }
    }
}

/// The accent colour a show, and a graphic with its own colours, starts
/// with: a blue that white text reads well on.
const ACCENT_COLOR: &str = "#1f74e0";

fn is_accent_color(s: &str) -> bool {
    s == ACCENT_COLOR
}

/// A show's own colours, set once for every graphic that follows them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShowColors {
    pub text: String,
    pub background: String,
    pub accent: String,
}

impl Default for ShowColors {
    /// (Text and background as a new graphic's own, so a new title looks
    /// the same either way.)
    fn default() -> Self {
        let g = Graphic::default();
        ShowColors { text: g.text_color, background: g.box_color, accent: g.accent_color }
    }
}

impl ShowColors {
    pub fn is_default(&self) -> bool {
        *self == ShowColors::default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Graphic {
    pub name: String,
    pub kind: GraphicKind,
    pub image: PathBuf,
    pub title: String,
    pub subtitle: String,
    /// Top-left corner, as fractions of the program picture.
    pub x: f32,
    pub y: f32,
    /// Width as a fraction of the program picture (height follows).
    pub width: f32,
    pub opacity: f32,
    /// How long it takes to come on or go off.
    pub fade_ms: u32,
    /// How it comes on and goes off.
    #[serde(skip_serializing_if = "Motion::is_fade")]
    pub motion: Motion,
    /// Shown when the app starts.
    pub visible: bool,
    pub text_color: String,
    pub box_color: String,
    /// Titles: the third colour, for the looks that use one.
    #[serde(skip_serializing_if = "is_accent_color")]
    pub accent_color: String,
    /// Titles, tickers and clocks: drawn in the show's colours
    /// (`Config::show_colors`) instead of the three above. Off in shows
    /// from before there were any, so they keep the colours they had.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub use_show_colors: bool,
    /// Titles: how they're drawn.
    #[serde(skip_serializing_if = "TitleLook::is_box")]
    pub look: TitleLook,
    pub box_opacity: f32,
    /// Font file for titles ("" = built-in).
    pub font: PathBuf,
    /// Clocks: what it shows (`title` is the label above it, "" for none).
    pub clock: ClockKind,
    /// Countdown to this time of day ("19:30").
    pub until: String,
    /// Countdown length in seconds.
    pub seconds: u32,
    pub clock_24h: bool,
    pub show_seconds: bool,
    /// Clocks: the box gets wider for a longer time. (One saved before they
    /// did keeps the width it was given, and a longer time is smaller.)
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub grows: bool,
    /// Tickers: how fast the text moves, in picture widths per minute.
    pub speed: f32,
    /// Web pages: the address (or an HTML file).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// Web pages: the size the page is laid out at, in CSS pixels.
    #[serde(skip_serializing_if = "is_page_size")]
    pub page_size: [u32; 2],
    /// Titles: show whoever is on air (the person set on the source that
    /// fills most of the program) instead of fixed text.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub follow: bool,
    /// Titles that follow: come on by themselves for this many seconds when
    /// someone new is on air (0 = only when you press the button).
    #[serde(skip_serializing_if = "is_zero")]
    pub auto_secs: u32,
    /// ...but not again for the same person within this many minutes.
    #[serde(skip_serializing_if = "is_ten")]
    pub again_after_min: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn is_ten(n: &u32) -> bool {
    *n == 10
}

const PAGE_SIZE: [u32; 2] = [1920, 1080];

fn is_page_size(s: &[u32; 2]) -> bool {
    *s == PAGE_SIZE
}

impl Default for Graphic {
    fn default() -> Self {
        Graphic {
            name: "Logo".into(),
            kind: GraphicKind::Image,
            image: PathBuf::new(),
            title: String::new(),
            subtitle: String::new(),
            x: 0.85,
            y: 0.04,
            width: 0.11,
            opacity: 1.0,
            fade_ms: 300,
            motion: Motion::Fade,
            visible: false,
            text_color: "#ffffff".into(),
            box_color: "#101820".into(),
            accent_color: ACCENT_COLOR.into(),
            use_show_colors: false,
            look: TitleLook::Box,
            box_opacity: 0.75,
            font: PathBuf::new(),
            clock: ClockKind::Time,
            until: "19:00".into(),
            seconds: 300,
            clock_24h: false,
            show_seconds: false,
            grows: false,
            url: String::new(),
            page_size: PAGE_SIZE,
            speed: 6.0,
            follow: false,
            auto_secs: 0,
            again_after_min: 10,
        }
    }
}

impl Graphic {
    /// Whether this kind is drawn in text and box colours, so it can
    /// follow the show's.
    pub fn has_colors(&self) -> bool {
        matches!(self.kind, GraphicKind::Title | GraphicKind::Ticker | GraphicKind::Clock)
    }

    /// Whether it's drawn in the show's colours.
    pub fn follows_show_colors(&self) -> bool {
        self.use_show_colors && self.has_colors()
    }

    /// This graphic as it's drawn: in the show's colours, if it follows them.
    pub fn colored(&self, show: &ShowColors) -> Graphic {
        let mut g = self.clone();
        if g.follows_show_colors() {
            g.text_color = show.text.clone();
            g.box_color = show.background.clone();
            g.accent_color = show.accent.clone();
        }
        g
    }

    /// Changed from the show's colours to its own: it starts from the
    /// show's, unless it has had colours of its own before.
    pub fn start_own_colors(&mut self, show: &ShowColors) {
        let d = ShowColors::default();
        if self.text_color == d.text && self.box_color == d.background && self.accent_color == d.accent {
            (self.text_color, self.box_color, self.accent_color) = (show.text.clone(), show.background.clone(), show.accent.clone());
        }
        self.use_show_colors = false;
    }

    pub fn title(name: &str, title: &str, subtitle: &str) -> Graphic {
        Graphic { name: name.into(), kind: GraphicKind::Title, title: title.into(), subtitle: subtitle.into(), x: 0.05, y: 0.76, width: 0.36, use_show_colors: true, ..Default::default() }
    }

    pub fn clock(name: &str, clock: ClockKind, label: &str) -> Graphic {
        Graphic { name: name.into(), kind: GraphicKind::Clock, clock, title: label.into(), x: 0.80, y: 0.05, width: 0.15, grows: true, use_show_colors: true, ..Default::default() }
    }

    /// (Its lower edge is the picture's.)
    pub fn ticker(name: &str, text: &str, label: &str) -> Graphic {
        Graphic { name: name.into(), kind: GraphicKind::Ticker, title: text.into(), subtitle: label.into(), x: 0.0, y: 0.932, width: 1.0, box_opacity: 0.85, use_show_colors: true, ..Default::default() }
    }

    /// A name title that names whoever is on air, coming on by itself for
    /// a few seconds when someone new is.
    pub fn names(name: &str) -> Graphic {
        Graphic { follow: true, auto_secs: 6, ..Graphic::title(name, "Name", "Role") }
    }

    /// A web page over the whole picture.
    pub fn web(name: &str, url: &str) -> Self {
        Graphic { name: name.into(), kind: GraphicKind::Web, url: url.into(), x: 0.0, y: 0.0, width: 1.0, ..Default::default() }
    }
}

/// How guests reach Cutaway's guest page.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum GuestAccess {
    /// A free Cloudflare quick tunnel: an https://….trycloudflare.com address,
    /// nothing to set up.
    #[default]
    Tunnel,
    /// Your own HTTPS address that forwards to the guest port.
    Custom,
    /// Tailscale Funnel: an https://….ts.net address that stays the same,
    /// so links can be sent ahead. Needs Tailscale installed and signed in.
    Tailscale,
}

/// Guests join from their browser: no app, just a link. Each guest has a
/// video source (device "guest:ID") and an audio input ("source:NAME").
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GuestsConfig {
    pub enabled: bool,
    /// Port of the guests' web page (only guest pages are served on it).
    pub port: u16,
    pub access: GuestAccess,
    /// With Custom access: the https:// address that reaches the port.
    pub public_url: String,
    /// Send the program picture back so guests can see the show.
    pub return_video: bool,
    /// Guests' browsers also record them (picture and sound as captured,
    /// before the internet gets at it) while the show records, and upload
    /// it into the take's Guests folder as they go.
    pub backup: bool,
    /// A TURN server for guests behind strict firewalls ("" = none).
    pub turn_url: String,
    pub turn_username: String,
    pub turn_password: String,
    /// The password is the TURN server's shared secret (coturn's
    /// use-auth-secret): each guest gets a login of their own that stops
    /// working after a day, instead of the password itself.
    pub turn_shared_secret: bool,
}

impl Default for GuestsConfig {
    fn default() -> Self {
        GuestsConfig {
            enabled: false,
            port: 8792,
            access: GuestAccess::Tunnel,
            public_url: String::new(),
            return_video: false,
            backup: false,
            turn_url: String::new(),
            turn_username: String::new(),
            turn_password: String::new(),
            turn_shared_secret: false,
        }
    }
}

impl SourceConfig {
    /// A remote guest's link id, for a "guest:ID" source.
    pub fn guest_id(&self) -> Option<&str> {
        self.device.trim().strip_prefix("guest:").map(str::trim).filter(|s| !s.is_empty())
    }

    /// A phone camera's link id, for a "phone:ID" source (a phone joins by
    /// scanning a QR code, and sends its camera only).
    pub fn phone_id(&self) -> Option<&str> {
        self.device.trim().strip_prefix("phone:").map(str::trim).filter(|s| !s.is_empty())
    }

    /// A remote guest's shared screen, for a "guest-screen:ID" source (ID
    /// is the guest's own link: they share from the page they joined on).
    pub fn guest_screen_id(&self) -> Option<&str> {
        self.device.trim().strip_prefix("guest-screen:").map(str::trim).filter(|s| !s.is_empty())
    }

    /// Either kind of link: (id, whether it's a phone camera).
    pub fn link_id(&self) -> Option<(&str, bool)> {
        self.guest_id().map(|i| (i, false)).or_else(|| self.phone_id().map(|i| (i, true)))
    }
}

/// One part of the show's running order.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Segment {
    pub name: String,
    /// Planned length in seconds (0 = open-ended).
    pub seconds: u32,
    /// Scene to take when it starts ("" = stay).
    pub scene: String,
    /// Commands to run when it starts (graphics, pads, Syrinscape…).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cues: Vec<String>,
    /// Notes for the producer (talking points, who's on).
    pub notes: String,
    /// Which segment this is while Cutaway runs (never saved), as a source's
    /// `uid`: "now" stays on it however the list is edited.
    #[serde(skip)]
    pub uid: u64,
}

impl Default for Segment {
    fn default() -> Self {
        Segment { name: "Segment".into(), seconds: 300, scene: String::new(), cues: Vec::new(), notes: String::new(), uid: 0 }
    }
}

/// The running order.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RundownConfig {
    pub segments: Vec<Segment>,
    /// Put a marker (and a chapter) in the recording as each segment starts.
    pub markers: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum DisplayOutput {
    Off,
    Program,
    Multiview,
    /// The teleprompter's script.
    Prompter,
}

/// A second window for another screen, projector or TV.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DisplayConfig {
    pub output: DisplayOutput,
    pub fullscreen: bool,
    /// Which display it goes on, by name (as `platform::displays` names
    /// them); empty: another display than Cutaway's, if there is one.
    pub screen: String,
    /// Turn the virtual camera on when Cutaway starts.
    pub virtual_camera: bool,
    /// Show the time and the rundown segment's time left on this screen
    /// (for presenters; not in the recording or stream).
    pub clocks: bool,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        DisplayConfig { output: DisplayOutput::Off, fullscreen: true, screen: String::new(), virtual_camera: false, clocks: false }
    }
}

/// Control from a phone, tablet, Stream Deck or anything that can open a web address.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RemoteConfig {
    pub enabled: bool,
    pub port: u16,
    /// Asked for once by each phone/tablet. Always set while the remote is
    /// on (one is made if it's empty).
    pub pin: String,
    /// Quick names for markers, set once and picked from the phone's
    /// ◆ ▾ and a Stream Deck Marker key (comma-separated).
    pub marker_labels: String,
}

impl RemoteConfig {
    /// The quick marker names, in order, without blanks or repeats.
    pub fn marker_labels(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for l in self.marker_labels.split(',').map(str::trim).filter(|l| !l.is_empty()) {
            if !out.iter().any(|o| o.eq_ignore_ascii_case(l)) {
                out.push(l.to_string());
            }
        }
        out
    }

    /// Make a PIN if the remote is on without one. True if it made one.
    pub fn ensure_pin(&mut self) -> bool {
        if !self.enabled || !self.pin.trim().is_empty() {
            return false;
        }
        self.pin = new_pin();
        true
    }
}

/// A random six-digit PIN (a million to guess from: with the wait after five
/// wrong ones, far too many to try on a show's network).
pub fn new_pin() -> String {
    let mut b = [0u8; 4];
    if getrandom::fill(&mut b).is_err() {
        // (No system randomness: the clock is the next best thing.)
        b = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(4321).to_le_bytes();
    }
    // (2^32 isn't a multiple of a million; the few values past the last
    // whole million are thrown away so every PIN is as likely.)
    loop {
        let n = u32::from_le_bytes(b);
        if n < 4_294_000_000 {
            return format!("{:06}", n % 1_000_000);
        }
        if getrandom::fill(&mut b).is_err() {
            return format!("{:06}", n % 1_000_000);
        }
    }
}

impl Default for RemoteConfig {
    fn default() -> Self {
        RemoteConfig { enabled: false, port: 8790, pin: String::new(), marker_labels: "Good, Retake, Cut here".into() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct MidiConfig {
    pub enabled: bool,
    /// Controller name (partial match); "" = every connected controller.
    pub device: String,
    /// Light up pads to show what's live.
    pub feedback: bool,
    pub mappings: Vec<MidiMapping>,
}

impl Default for MidiConfig {
    fn default() -> Self {
        MidiConfig { enabled: false, device: String::new(), feedback: true, mappings: Vec::new() }
    }
}

/// OSC: control from show-control software (QLab, Companion, TouchOSC,
/// lighting desks), with state sent back for buttons that light up.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct OscConfig {
    pub enabled: bool,
    /// UDP port Cutaway listens on.
    pub port: u16,
    /// Where to send state ("" = nowhere): a host name or address.
    pub feedback_host: String,
    pub feedback_port: u16,
    /// Take commands from other devices on the network, not only programs
    /// on this computer. OSC has no PIN, so anything on the network could
    /// send them. Left out of older settings files: those that already had
    /// OSC on keep taking them from the network, as they did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_network: Option<bool>,
}

impl OscConfig {
    /// Whether OSC listens to the network (or only to this computer).
    pub fn from_other_devices(&self) -> bool {
        self.from_network.unwrap_or(self.enabled)
    }
}

impl Default for OscConfig {
    fn default() -> Self {
        OscConfig { enabled: false, port: 8791, feedback_host: String::new(), feedback_port: 9001, from_network: Some(false) }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct MidiMapping {
    /// "note 36", "cc 20" (channel 1), or "note 36 ch 10".
    pub message: String,
    /// What it does: see `crate::control::Action`.
    pub action: String,
}

/// See `Config::take_prefix`.
pub fn take_prefix_for(take_name: &str, show: &str) -> String {
    let (p, show) = (take_name.trim(), show.trim());
    let name = if (p.is_empty() || p.eq_ignore_ascii_case("take")) && !show.is_empty() { show } else if p.is_empty() { "Take" } else { p };
    crate::util::safe_folder_name(name, "Take")
}

impl Config {
    /// The start of a take's folder name: the Take name setting, or the show's
    /// name when that's left as "Take" (or empty) and a show is chosen.
    pub fn take_prefix(&self) -> String {
        take_prefix_for(&self.output.take_prefix, &self.ui.profile)
    }

    /// Settings that need the engine restarted when they change.
    /// Auto-framed and virtual PTZ sources run at their camera's rate,
    /// whatever they say.
    pub fn with_framed_rates(&self) -> Config {
        let mut c = self.clone();
        for i in 0..c.sources.len() {
            let parent = c.sources[i].cut_from().and_then(|from| self.sources.iter().find(|p| p.name.trim().eq_ignore_ascii_case(from)));
            if let Some(p) = parent {
                c.sources[i].fps = p.fps;
            }
        }
        c
    }

    /// Changes that rebuild the whole engine: the program's size and rate.
    /// (Sources and inputs change live: see `lineup_changed`.)
    pub fn needs_restart(&self, other: &Config) -> bool {
        self.program != other.program
    }

    /// Sources or audio inputs added, removed, moved or changed in a way
    /// that reopens them (applied live, source by source).
    pub fn lineup_changed(&self, other: &Config) -> bool {
        let video = |c: &Config| c.sources.iter().map(source_key).collect::<Vec<_>>();
        let audio = |c: &Config| c.audio.iter().map(audio_key).collect::<Vec<_>>();
        video(self) != video(other) || audio(self) != audio(other)
    }

    /// Inputs that `to` has as they are here but for which channels are
    /// heard left and right: (which one, left, right). That can change while
    /// the input runs.
    pub fn sides_changed(&self, to: &Config) -> Vec<(usize, u32, u32)> {
        let changed = |(i, a): (usize, &AudioConfig)| {
            let b = to.audio.iter().find(|b| b.uid == a.uid)?;
            let (left, right) = (b.program_left, b.program_right);
            let moved = AudioConfig { program_left: left, program_right: right, ..a.clone() };
            ((a.program_left, a.program_right) != (left, right) && audio_key(&moved) == audio_key(b)).then_some((i, left, right))
        };
        self.audio.iter().enumerate().filter_map(changed).collect()
    }

    /// Give every source, input and rundown segment an identity (new ones,
    /// and copies that share one).
    pub fn assign_uids(&mut self) {
        let mut seen = HashSet::new();
        for s in &mut self.sources {
            if s.uid == 0 || !seen.insert(s.uid) {
                s.uid = next_uid();
                seen.insert(s.uid);
            }
        }
        let mut seen = HashSet::new();
        for a in &mut self.audio {
            if a.uid == 0 || !seen.insert(a.uid) {
                a.uid = next_uid();
                seen.insert(a.uid);
            }
        }
        let mut seen = HashSet::new();
        for s in &mut self.rundown.segments {
            if s.uid == 0 || !seen.insert(s.uid) {
                s.uid = next_uid();
                seen.insert(s.uid);
            }
        }
    }

    /// Rename source `i`, and everything that points at it by name (close-ups cut from it, sound taken
    /// from it). Errors if the name is empty or another source has it.
    pub fn rename_source(&mut self, i: usize, new: &str) -> Result<(), String> {
        let new = new.trim();
        if new.is_empty() {
            return Err("A source needs a name".into());
        }
        if self.sources.iter().enumerate().any(|(j, s)| j != i && s.name.trim().eq_ignore_ascii_case(new)) {
            return Err(format!("There's already a source called {new}"));
        }
        let Some(old) = self.sources.get(i).map(|s| s.name.clone()) else { return Err("No such source".into()) };
        for s in &mut self.sources {
            if s.framed_from().is_some_and(|f| f.trim().eq_ignore_ascii_case(old.trim())) {
                s.device = format!("frame:{new}");
            }
            if s.virtual_ptz_of().is_some_and(|f| f.trim().eq_ignore_ascii_case(old.trim())) {
                s.device = format!("vptz:{new}");
            }
        }
        for a in &mut self.audio {
            if a.device.trim().strip_prefix("source:").is_some_and(|n| n.trim().eq_ignore_ascii_case(old.trim())) {
                a.device = format!("source:{new}");
            }
        }
        self.sources[i].name = new.to_string();
        Ok(())
    }

    /// Inputs renamed since `old`, told by their identity: (old name, new name).
    pub fn renamed_inputs(&self, old: &Config) -> Vec<(String, String)> {
        let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
        old.audio
            .iter()
            .filter_map(|o| self.audio.iter().find(|a| a.uid == o.uid && a.uid != 0 && !same(&a.name, &o.name)).map(|a| (o.name.clone(), a.name.clone())))
            .collect()
    }

    /// Everything but the scenes' sound that picks an input by its name, each
    /// with where it is.
    pub fn input_picks(&mut self) -> Vec<(String, &mut String)> {
        let mut out = vec![
            ("talkback".to_string(), &mut self.mix.talkback_input),
            ("headphones".into(), &mut self.mix.monitor_source),
            ("captions".into(), &mut self.captions.source),
        ];
        for (i, o) in self.mix.outputs.iter_mut().enumerate() {
            out.extend(o.minus.iter_mut().enumerate().map(|(j, n)| (format!("output {i} without {j}"), n)));
        }
        out.extend(self.auto_switch.rules.iter_mut().enumerate().map(|(i, r)| (format!("rule {i}"), &mut r.input)));
        out
    }

    /// Inputs renamed since `old` (told by their identity): what picks one by
    /// name goes on picking the same one. That's the talkback mic (or it
    /// would go into the recording), what outputs leave out, automatic
    /// switching, scenes' sound, the headphones and captions.
    pub fn follow_inputs(&mut self, old: &Config) {
        let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
        let names: Vec<String> = self.audio.iter().map(|a| a.name.clone()).collect();
        // (All worked out from the old names, so two can swap.)
        let renamed = self.renamed_inputs(old);
        if renamed.is_empty() {
            return;
        }
        // `was`: what was picked there before. A name that's new there and
        // is an input's now was picked with the new names.
        let follow = |n: &mut String, was: &[String]| {
            if was.iter().any(|w| same(w, n)) || !names.iter().any(|a| same(a, n)) {
                if let Some((_, new)) = renamed.iter().find(|(o, _)| same(o, n)) {
                    *n = new.clone();
                }
            }
        };
        let one = |n: &mut String, was: &String| follow(n, std::slice::from_ref(was));
        one(&mut self.mix.talkback_input, &old.mix.talkback_input);
        // (These can also be a whole mix, by its own word.)
        if !["program", "stream"].iter().any(|w| same(w, &self.mix.monitor_source)) {
            one(&mut self.mix.monitor_source, &old.mix.monitor_source);
        }
        if !["recording", "stream"].iter().any(|w| same(w, &self.captions.source)) {
            one(&mut self.captions.source, &old.captions.source);
        }
        for (i, o) in self.mix.outputs.iter_mut().enumerate() {
            let was = old.mix.outputs.get(i).map_or(&[][..], |x| &x.minus);
            o.minus.iter_mut().for_each(|n| follow(n, was));
        }
        for (i, r) in self.auto_switch.rules.iter_mut().enumerate() {
            one(&mut r.input, old.auto_switch.rules.get(i).map_or(&String::new(), |x| &x.input));
        }
        for s in &mut self.scenes {
            let was = old.scenes.iter().find(|x| x.name == s.name);
            s.audio_on.iter_mut().for_each(|n| follow(n, was.map_or(&[], |x| &x.audio_on)));
            s.audio_off.iter_mut().for_each(|n| follow(n, was.map_or(&[], |x| &x.audio_off)));
        }
    }

    /// A level saved as "not a number" (a controller could send one once) is
    /// 0 dB: it would silence the whole mix.
    fn mend_levels(&mut self) {
        for a in self.audio.iter_mut().filter(|a| a.gain_db.is_nan()) {
            a.gain_db = 0.0;
        }
    }

    /// Picture sizes have to be even (video is made of pairs of pixels): an
    /// odd one, typed into the file by hand, is a pixel less rather than a
    /// file that won't open. What was changed, for the log.
    fn mend_sizes(&mut self) -> Vec<String> {
        let mut said = Vec::new();
        let mut even = |what: String, w: &mut u32, h: &mut u32| {
            let was = (*w, *h);
            (*w, *h) = (*w & !1, *h & !1);
            if was != (*w, *h) {
                said.push(format!("{what} was {}x{}: using {w}x{h}, as picture sizes have to be even", was.0, was.1));
            }
        };
        let (p, st) = (&mut self.program, &mut self.streaming);
        even("the program's size".into(), &mut p.width, &mut p.height);
        even("the stream's size".into(), &mut st.width, &mut st.height);
        for s in &mut self.sources {
            even(format!("the size of \"{}\"", s.name), &mut s.width, &mut s.height);
        }
        said
    }

    /// What a new show starts from (the first run, Reset to defaults): the
    /// defaults, at the frame rate that suits the lights here. (`default()`
    /// stays at 30 everywhere: it's what a show that leaves the rate out has.)
    pub fn new_show() -> Self {
        Self::new_show_at(crate::region::fps_for(crate::region::mains_hz()))
    }

    fn new_show_at(fps: u32) -> Self {
        let mut cfg = Config::default();
        (cfg.program.fps, cfg.streaming.fps) = (fps, fps);
        cfg
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading {}", path.display()))?;
        let mut cfg: Config = toml::from_str(&text).map_err(|e| misread(&e, &text, path))?;
        for line in cfg.mend_sizes() {
            eprintln!("{}: {line}", path.display());
        }
        cfg.validate()?;
        cfg.mend_levels();
        cfg.adopt_clock_format();
        // (An older file: keep what OSC did then, and from now on only what's chosen.)
        cfg.osc.from_network = Some(cfg.osc.from_other_devices());
        cfg.held_secrets = cfg.with_secrets(crate::secrets::reveal);
        for field in cfg.missing_secrets() {
            eprintln!("{}: the saved value for {field} is missing", path.display());
        }
        cfg.adopt_srt_ids();
        cfg.adopt_frame_sizes();
        Ok(cfg)
    }

    /// Corner and border sizes from when they were pixels of the show's own
    /// picture: the same look, in today's sizes.
    fn adopt_frame_sizes(&mut self) {
        if self.style.for_1080 {
            return;
        }
        let k = FrameStyle::scale((self.program.width, self.program.height));
        for v in [&mut self.style.corner_radius, &mut self.style.border_width] {
            *v = (*v / k * 100.0).round() / 100.0;
        }
        self.style.for_1080 = true;
    }

    /// SRT stream IDs from before they were kept as typed: what each was
    /// really sent as, so nothing changes for the receiver. (Once they can
    /// all be read.)
    fn adopt_srt_ids(&mut self) {
        let s = &mut self.streaming;
        if s.srt_ids_as_typed || s.destinations.iter().any(|d| d.service.is_srt() && crate::secrets::missing(&d.key)) {
            return;
        }
        for d in s.destinations.iter_mut().filter(|d| d.service.is_srt() && !d.key.trim().is_empty()) {
            (d.server, d.key) = srt_id_from_before(&d.server, &d.key);
        }
        s.srt_ids_as_typed = true;
    }

    /// Put keys and passwords this file still holds as they are in the
    /// Keychain or Credential Manager (inputs' own stayed in the file in
    /// older versions). True if the file was changed; it stays as it is
    /// while they can't be kept there.
    pub fn secure_file(path: &Path) -> Result<bool> {
        if !crate::secrets::in_use() {
            return Ok(false);
        }
        let in_the_open = |text: &str| -> Result<bool> {
            let mut c: Config = toml::from_str(text).map_err(|e| misread(&e, text, path))?;
            Ok(c.with_secrets(|f| f.iter().any(|(_, v)| !v.trim().is_empty() && !crate::secrets::missing(v))))
        };
        if !in_the_open(&std::fs::read_to_string(path)?)? {
            return Ok(false);
        }
        let text = Config::load(path)?.save_text()?;
        if in_the_open(&text)? {
            return Ok(false);
        }
        write_settings_text(path, &text)?;
        Ok(true)
    }

    /// The same for the copy kept of a settings file that couldn't be opened:
    /// its text can't be read as settings, so what's written after each
    /// password's name is moved, and the rest is left letter for letter.
    pub fn secure_unreadable(path: &Path) -> Result<bool> {
        if !crate::secrets::in_use() {
            return Ok(false);
        }
        let bytes = std::fs::read(path)?;
        // (Notepad can save as UTF-16.)
        let wide = |from: fn([u8; 2]) -> u16| String::from_utf16_lossy(&bytes[2..].chunks_exact(2).map(|b| from([b[0], b[1]])).collect::<Vec<_>>());
        let mut text = match bytes.get(..2) {
            Some([0xff, 0xfe]) => wide(u16::from_le_bytes),
            Some([0xfe, 0xff]) => wide(u16::from_be_bytes),
            _ => String::from_utf8_lossy(&bytes).into_owned(),
        };
        let mut found = passwords_in_text(&text);
        let was: Vec<String> = found.iter().map(|(_, v)| v.clone()).collect();
        // (In a list: a value that can't be kept stays where it is.)
        crate::secrets::hide(found.iter_mut().enumerate().map(|(i, (_, v))| (format!("sources.{i}"), v)).collect(), &[]);
        let mut changed = false;
        for ((at, new), old) in found.into_iter().zip(was).rev() {
            if new != old {
                text.replace_range(at, &new);
                changed = true;
            }
        }
        if changed {
            write_settings_text(path, &text)?;
        }
        Ok(changed)
    }

    /// The copies kept of settings files that couldn't be opened, beside the
    /// settings file `config`.
    pub fn kept_copies(config: &Path) -> Vec<PathBuf> {
        let start = format!("{} (couldn't open ", config.file_stem().unwrap_or_default().to_string_lossy());
        let files = config.parent().and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten();
        files.filter(|e| Some(e.file_name().to_string_lossy()).is_some_and(|n| n.starts_with(&start) && n.ends_with(").toml"))).map(|e| e.path()).collect()
    }

    /// A settings file from somewhere else (Import settings), made safe to
    /// try: its keychain placeholders are dropped, not looked up (a file
    /// someone made could point one of *your* keys at their server), and
    /// its stream destinations come in switched off. With what it brings
    /// that's worth a look before using it, in plain words.
    pub fn load_import(path: &Path) -> Result<(Self, Vec<String>)> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let mut cfg: Config = toml::from_str(&text).map_err(|e| misread(&e, &text, path))?;
        for line in cfg.mend_sizes() {
            eprintln!("{}: {line}", path.display());
        }
        cfg.validate()?;
        cfg.mend_levels();
        cfg.adopt_clock_format();
        cfg.osc.from_network = Some(cfg.osc.from_other_devices());
        cfg.with_secrets(|fields| {
            for (name, v) in fields {
                if v.starts_with(crate::secrets::PREFIX) {
                    // (Inside an address it's still marked: without a
                    // password, that input would let anyone in.)
                    *v = if name.ends_with(IN_ADDRESS) { crate::secrets::TAKEN_OUT.into() } else { String::new() };
                }
            }
        });
        cfg.held_secrets.clear();
        cfg.adopt_srt_ids();
        cfg.adopt_frame_sizes();
        let mut notes = Vec::new();
        for s in &cfg.sources {
            if secret_in_address(&s.device).is_some_and(|x| crate::secrets::missing(&x.value)) {
                let what = if s.device.trim().to_lowercase().starts_with("rtmp-in:") { "stream key" } else { "passphrase" };
                notes.push(format!("{} needs its {what} typed in again: passwords aren't in exported settings, and nobody can connect until it has one", s.name.trim()));
            }
        }
        // (An older export has the remote and the devices of the computer it came from.)
        crate::computer::leave_out(&mut cfg);
        for d in &mut cfg.streaming.destinations {
            let host = d.server.split("://").nth(1).unwrap_or(&d.server).split(['/', '?']).next().unwrap_or("").to_string();
            let name = if d.name.trim().is_empty() { d.service.label().to_string() } else { d.name.trim().to_string() };
            notes.push(format!("Streams to {name}{} (switched off: turn it on in Record & stream if you want it)", if host.is_empty() { String::new() } else { format!(" at {host}") }));
            d.enabled = false;
        }
        for g in cfg.graphics.iter().filter(|g| g.kind == GraphicKind::Web && !g.url.trim().is_empty()) {
            notes.push(format!("Shows a web page: {}", crate::util::truncate_str(g.url.trim(), 120)));
        }
        notes.push(format!("Records to {}", cfg.output.folder.display()));
        if cfg.guests.enabled {
            notes.push("Lets guests join by link".into());
        }
        if cfg.osc.enabled && cfg.osc.from_other_devices() {
            notes.push("Takes OSC commands from other devices on the network".into());
        }
        Ok((cfg, notes))
    }

    /// Stream keys, passwords and tokens, by name, for `f` to change. They're
    /// kept in the Keychain (Mac) or Credential Manager (Windows), not the
    /// file. The ones written inside an address are taken out for `f` and put
    /// back where they were.
    pub fn with_secrets<T>(&mut self, f: impl FnOnce(Vec<(String, &mut String)>) -> T) -> T {
        let mut inside: Vec<(String, SecretInAddress)> = self.addresses_mut().into_iter().filter_map(|(name, a)| Some((name, secret_in_address(a)?))).collect();
        let was: Vec<String> = inside.iter().map(|(_, x)| x.value.clone()).collect();
        let mut fields = self.secrets_mut();
        fields.extend(inside.iter_mut().map(|(name, x)| (name.clone(), &mut x.value)));
        let out = f(fields);
        for (name, address) in self.addresses_mut() {
            let Some(((_, x), was)) = inside.iter().zip(&was).find(|((n, _), _)| *n == name) else { continue };
            if x.value != *was {
                let plain = !x.encoded || crate::secrets::missing(&x.value);
                address.replace_range(x.at.clone(), &if plain { x.value.clone() } else { crate::net::google::encode(&x.value) });
            }
        }
        out
    }

    /// The settings that can have a password inside an address.
    fn addresses_mut(&mut self) -> Vec<(String, &mut String)> {
        let sources = self.sources.iter_mut().enumerate().map(|(i, s)| (format!("sources.{i}{IN_ADDRESS}"), &mut s.device));
        let destinations = self.streaming.destinations.iter_mut().enumerate().map(|(i, d)| (format!("streaming.destinations.{i}{IN_ADDRESS}"), &mut d.server));
        sources.chain(destinations).collect()
    }

    /// The keys and passwords whose saved value couldn't be read, by name.
    /// (Not the ones an import left out: those inputs say so themselves.)
    pub fn missing_secrets(&self) -> Vec<String> {
        let mut c = self.clone();
        let here = c.with_secrets(|f| f.into_iter().filter(|(_, v)| v.starts_with(crate::secrets::PREFIX)).map(|(name, _)| name).collect::<Vec<_>>());
        self.held_secrets.iter().map(|(name, _)| name.clone()).chain(here).collect()
    }

    /// The fields that aren't inside an address (use `with_secrets`).
    fn secrets_mut(&mut self) -> Vec<(String, &mut String)> {
        let mut v: Vec<(String, &mut String)> = Vec::new();
        for (i, d) in self.streaming.destinations.iter_mut().enumerate() {
            v.push((format!("streaming.destinations.{i}.key"), &mut d.key));
        }
        v.push(("upload.client_secret".into(), &mut self.upload.client_secret));
        v.push(("upload.refresh_token".into(), &mut self.upload.refresh_token));
        v.push(("syrinscape.token".into(), &mut self.syrinscape.token));
        v.push(("guests.turn_password".into(), &mut self.guests.turn_password));
        v.push(("comments.youtube_api_key".into(), &mut self.comments.youtube_api_key));
        v
    }

    /// The settings to print or show, with every key and password left out.
    pub fn shown_text(&self) -> Result<String> {
        Ok(toml::to_string_pretty(&self.without_secrets())?)
    }

    /// A copy without any keys or passwords (to share or send in a report).
    pub fn without_secrets(&self) -> Config {
        let mut c = self.clone();
        c.with_secrets(|fields| {
            for (name, v) in fields {
                *v = if name.ends_with(IN_ADDRESS) { crate::secrets::TAKEN_OUT.into() } else { String::new() };
            }
        });
        c.held_secrets.clear();
        // The phone remote's PIN isn't in the keychain, but it's still a
        // password: a shared or exported copy gets a fresh one on load.
        c.remote.pin.clear();
        c
    }

    /// Write the settings with keys and passwords left out, and this
    /// computer's own (exports).
    pub fn save_without_secrets(&self, path: &Path) -> Result<()> {
        let mut c = self.without_secrets();
        crate::computer::leave_out(&mut c);
        c.write_file(path)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write_settings_text(path, &self.save_text()?)
    }

    /// The text `save` writes (secrets hidden), for handing to a writer thread.
    pub fn save_text(&self) -> Result<String> {
        let mut c = self.clone();
        let held = std::mem::take(&mut c.held_secrets);
        c.with_secrets(|fields| crate::secrets::hide(fields, &held));
        Ok(toml::to_string_pretty(&c)?)
    }

    fn write_file(&self, path: &Path) -> Result<()> {
        write_settings_text(path, &toml::to_string_pretty(self)?)
    }

    /// The checks a settings file must pass to load and run. Settings asks
    /// for more (`check`) before Apply, so older files that Settings would
    /// now refuse still open.
    /// Clock graphics show the time of day in the show's one format
    /// (`ui.clock_12h`): each one's `clock_24h` is kept in step with it.
    pub fn sync_clock_format(&mut self) {
        for g in &mut self.graphics {
            g.clock_24h = !self.ui.clock_12h;
        }
    }

    /// A show from before there was one format: when its time-of-day clock
    /// graphics all agree, the show takes their format, so what's on air
    /// doesn't change; then everything follows it.
    pub fn adopt_clock_format(&mut self) {
        let clocks: Vec<bool> = self.graphics.iter().filter(|g| g.kind == GraphicKind::Clock && g.clock == ClockKind::Time).map(|g| g.clock_24h).collect();
        if let Some(&first) = clocks.first() {
            if clocks.iter().all(|&c| c == first) {
                self.ui.clock_12h = !first;
            }
        }
        self.sync_clock_format();
    }

    /// The graphics as they're drawn: the ones that follow the show's
    /// colours in those colours.
    pub fn colored_graphics(&self) -> Vec<Graphic> {
        self.graphics.iter().map(|g| g.colored(&self.show_colors)).collect()
    }

    pub fn validate(&self) -> Result<()> {
        self.check_with(false).map_err(Into::into)
    }

    /// Like `validate`, plus the checks Settings makes before Apply, and says
    /// where the problem is, so Settings can jump to it.
    pub fn check(&self) -> std::result::Result<(), Problem> {
        self.check_with(true)
    }

    fn check_with(&self, strict: bool) -> std::result::Result<(), Problem> {
        fn ensure(ok: bool, at: ProblemAt, msg: impl FnOnce() -> String) -> std::result::Result<(), Problem> {
            if ok { Ok(()) } else { Err(Problem { message: msg(), at }) }
        }
        let p = &self.program;
        ensure(p.width >= 160 && p.height >= 90, ProblemAt::Program, || "program size is too small".into())?;
        ensure(p.width <= MAX_SIZE && p.height <= MAX_SIZE, ProblemAt::Program, || format!("program size is too big (up to {MAX_SIZE}×{MAX_SIZE})"))?;
        ensure(p.width.is_multiple_of(2) && p.height.is_multiple_of(2), ProblemAt::Program, || "program width and height must be even".into())?;
        ensure((1..=120).contains(&p.fps), ProblemAt::Program, || "program fps must be between 1 and 120".into())?;
        for (i, s) in self.sources.iter().enumerate() {
            let at = ProblemAt::Source(i);
            ensure(s.width >= 16 && s.height >= 16, at, || format!("source '{}': width and height must be at least 16", s.name))?;
            ensure(s.width <= MAX_SIZE && s.height <= MAX_SIZE, at, || format!("source '{}': width and height can be at most {MAX_SIZE}", s.name))?;
            ensure(s.width % 2 == 0 && s.height % 2 == 0, at, || format!("source '{}': width and height must be even", s.name))?;
            ensure((1..=120).contains(&s.fps), at, || format!("source '{}': fps must be between 1 and 120", s.name))?;
        }
        for (i, a) in self.audio.iter().enumerate() {
            let at = ProblemAt::Audio(i);
            ensure((1..=64).contains(&a.channels), at, || format!("audio '{}': channels must be 1-64", a.name))?;
            ensure(
                (1..=a.channels).contains(&a.program_left) && (1..=a.channels).contains(&a.program_right),
                at,
                || format!("audio '{}': program_left/right must be between 1 and {}", a.name, a.channels),
            )?;
        }
        let mut audio_names = std::collections::HashSet::new();
        for (i, a) in self.audio.iter().enumerate().filter(|_| strict) {
            ensure(!a.name.trim().is_empty(), ProblemAt::Audio(i), || "every audio input needs a name".into())?;
            ensure(audio_names.insert(a.name.trim().to_lowercase()), ProblemAt::Audio(i), || format!("two audio inputs are called \"{}\"", a.name))?;
        }
        ensure(matches!(self.output.wav_bit_depth, 16 | 24 | 32), ProblemAt::Recording, || "wav_bit_depth must be 16, 24 or 32".into())?;
        let st = &self.streaming;
        ensure(st.width.is_multiple_of(2) && st.height.is_multiple_of(2) && st.width >= 160, ProblemAt::Streaming, || "stream width and height must be even".into())?;
        ensure(st.width <= MAX_SIZE && st.height <= MAX_SIZE, ProblemAt::Streaming, || format!("stream size is too big (up to {MAX_SIZE}×{MAX_SIZE})"))?;
        ensure((1..=120).contains(&st.fps), ProblemAt::Streaming, || "stream fps must be between 1 and 120".into())?;
        ensure((200..=100_000).contains(&st.video_bitrate_kbps), ProblemAt::Streaming, || "stream video bitrate must be 200-100000 kbps".into())?;
        let mut names = std::collections::HashSet::new();
        for (i, s) in self.sources.iter().enumerate() {
            ensure(!s.name.trim().is_empty(), ProblemAt::Source(i), || "every source needs a name".into())?;
            ensure(names.insert(s.name.trim().to_lowercase()), ProblemAt::Source(i), || format!("two sources are called \"{}\"", s.name))?;
        }
        for (i, s) in self.sources.iter().enumerate() {
            let at = ProblemAt::Source(i);
            let d = s.device.trim();
            ensure(!strict || !(crate::util::strip_prefix_ci(d, "vptz:").is_some() && s.virtual_ptz_of().is_none()), at, || format!("source '{}' is a close-up you aim, but no camera is chosen for it to be a close-up of", s.name))?;
            ensure(!strict || !(crate::util::strip_prefix_ci(d, "frame:").is_some() && s.framed_from().is_none()), at, || format!("source '{}' is a close-up that follows people, but no camera is chosen to follow them in", s.name))?;
            if let Some(from) = s.framed_from() {
                let parent = self.sources.iter().find(|p| p.name.trim().eq_ignore_ascii_case(from));
                let parent = parent.ok_or_else(|| Problem { message: format!("source '{}' follows people in \"{from}\", but there's no source called that", s.name), at })?;
                ensure(!std::ptr::eq(parent, s), at, || format!("source '{}' can't be a close-up of itself", s.name))?;
                ensure(parent.framed_from().is_none(), at, || format!("source '{}' is a close-up of \"{from}\", which is a close-up that follows people itself; pick the wide camera", s.name))?;
            }
        }
        ensure(self.remote.port >= 1024, ProblemAt::Control, || "the remote control port must be 1024 or higher".into())?;
        Ok(())
    }

    /// Scenes to show: the user's own, or presets built from the sources.
    pub fn effective_scenes(&self) -> Vec<Scene> {
        if self.scenes.is_empty() {
            crate::scene::defaults(&self.sources)
        } else {
            self.scenes.clone()
        }
    }
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn default_output_folder() -> PathBuf {
    if cfg!(target_os = "macos") {
        home_dir().join("Movies").join("Cutaway")
    } else {
        home_dir().join("Videos").join("Cutaway")
    }
}

/// Where show profiles are kept (next to the settings file).
pub fn profiles_dir(config_path: &Path) -> PathBuf {
    config_path.parent().map(|p| p.join("profiles")).unwrap_or_else(|| PathBuf::from("profiles"))
}

/// The largest picture size taken anywhere (8K is 7680×4320): a typo or a
/// damaged settings file can't make Cutaway try to allocate a picture that
/// can never fit in memory.
pub const MAX_SIZE: u32 = 8192;

pub fn default_config_path() -> PathBuf {
    if cfg!(target_os = "macos") {
        home_dir().join("Library/Application Support/Cutaway/config.toml")
    } else if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(home_dir)
            .join("Cutaway")
            .join("config.toml")
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".config"))
            .join("cutaway")
            .join("config.toml")
    }
}

/// "#RRGGBB" -> 0xAARRGGBB with full alpha.
pub fn parse_color(s: &str) -> Option<u32> {
    let hex = s.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    u32::from_str_radix(hex, 16).ok().map(|rgb| 0xff00_0000 | rgb)
}

impl Config {
    /// The settings in effect (`self`) with only what was changed in
    /// `edited` since `base` (the copy it was made from) put on top. So
    /// anything changed meanwhile somewhere else (a fader, ON/OFF, the
    /// transition, the clock, a title on the desk) stays as it is now,
    /// unless it was changed in `edited` too, where `edited` wins.
    ///
    /// Compared field by field. Sources, inputs and rundown segments are
    /// matched by their identity (`uid`); other lists item by item while none was added or
    /// taken away on either side, or else taken whole from `edited`.
    pub fn with_edits(&self, base: &Config, edited: &Config) -> Config {
        if base == edited {
            return self.clone();
        }
        if self == base {
            return edited.clone();
        }
        let value = |c: &Config| {
            let mut v = serde_json::to_value(c).unwrap_or(serde_json::Value::Null);
            // Their identity isn't saved, so put it in for matching and take
            // it back out after.
            for (list, uids) in [
                ("/sources", c.sources.iter().map(|s| s.uid).collect::<Vec<_>>()),
                ("/audio", c.audio.iter().map(|a| a.uid).collect()),
                ("/rundown/segments", c.rundown.segments.iter().map(|s| s.uid).collect()),
            ] {
                if let Some(items) = v.pointer_mut(list).and_then(|l| l.as_array_mut()) {
                    for (item, uid) in items.iter_mut().zip(uids) {
                        if let Some(o) = item.as_object_mut() {
                            o.insert(UID_KEY.into(), uid.into());
                        }
                    }
                }
            }
            v
        };
        let (b, e, l) = (value(base), value(edited), value(self));
        if b.is_null() || e.is_null() || l.is_null() {
            return edited.clone();
        }
        let merged = merge3(Some(&b), Some(&e), Some(&l)).unwrap_or(serde_json::Value::Null);
        let Ok(mut out) = serde_json::from_value::<Config>(merged.clone()) else {
            // Can't happen for settings that went in and out the same way,
            // but never lose the edit: applying it whole is what Apply always did.
            return edited.clone();
        };
        let uid_of = |list: &str, i: usize| merged.pointer(list).and_then(|l| l.get(i)).and_then(|s| s.get(UID_KEY)).and_then(|u| u.as_u64()).unwrap_or(0);
        for (i, s) in out.sources.iter_mut().enumerate() {
            s.uid = uid_of("/sources", i);
        }
        for (i, a) in out.audio.iter_mut().enumerate() {
            a.uid = uid_of("/audio", i);
        }
        for (i, s) in out.rundown.segments.iter_mut().enumerate() {
            s.uid = uid_of("/rundown/segments", i);
        }
        // (Going back to another show's settings, as Undo does: its own.)
        out.held_secrets = if edited.held_secrets == base.held_secrets { self.held_secrets.clone() } else { edited.held_secrets.clone() };
        out
    }
}

/// Where `Config::with_edits` keeps an item's identity (`uid`) while it compares.
const UID_KEY: &str = "\u{0}uid";

/// Three-way merge of one value: `base` is the copy edited into `edited`,
/// `live` is what it is now. None: not there (a field left out when empty).
fn merge3(base: Option<&serde_json::Value>, edited: Option<&serde_json::Value>, live: Option<&serde_json::Value>) -> Option<serde_json::Value> {
    use serde_json::Value;
    if edited == base {
        return live.cloned();
    }
    if live == base {
        return edited.cloned();
    }
    match (base, edited, live) {
        (Some(Value::Object(b)), Some(Value::Object(e)), Some(Value::Object(l))) => {
            let mut out = serde_json::Map::new();
            // Edited's fields first, then any only the live one has.
            for k in e.keys().chain(l.keys().filter(|k| !e.contains_key(*k))) {
                if let Some(v) = merge3(b.get(k), e.get(k), l.get(k)) {
                    out.insert(k.clone(), v);
                }
            }
            Some(Value::Object(out))
        }
        (Some(Value::Array(b)), Some(Value::Array(e)), Some(Value::Array(l))) => Some(Value::Array(merge_lists(b, e, l))),
        // Changed on both sides into different kinds of thing: the edit wins.
        _ => edited.cloned(),
    }
}

fn merge_lists(b: &[serde_json::Value], e: &[serde_json::Value], l: &[serde_json::Value]) -> Vec<serde_json::Value> {
    let uid = |v: &serde_json::Value| v.get(UID_KEY).and_then(|u| u.as_u64());
    // (Only once every item that was there has its identity.)
    if b.iter().chain(e).chain(l).all(|v| uid(v).is_some()) && b.iter().chain(l).all(|v| uid(v) != Some(0)) {
        let find = |list: &[serde_json::Value], id: u64| list.iter().find(|v| uid(v) == Some(id)).cloned();
        // The edited list decides what's there and in what order; each item
        // keeps what changed meanwhile.
        let mut out: Vec<serde_json::Value> = e
            .iter()
            .filter_map(|item| match uid(item) {
                Some(id) if id != 0 => match (find(b, id), find(l, id)) {
                    (Some(bi), Some(li)) => merge3(Some(&bi), Some(item), Some(&li)),
                    _ => Some(item.clone()),
                },
                _ => Some(item.clone()),
            })
            .collect();
        // Added meanwhile (not in the edit's copy): kept.
        for item in l {
            if let Some(id) = uid(item).filter(|id| *id != 0) {
                if find(b, id).is_none() && find(e, id).is_none() {
                    out.push(item.clone());
                }
            }
        }
        return out;
    }
    if b.len() == e.len() && b.len() == l.len() {
        return b.iter().zip(e).zip(l).filter_map(|((bi, ei), li)| merge3(Some(bi), Some(ei), Some(li))).collect();
    }
    e.to_vec()
}

/// Write settings text to `path`: a copy first, then swapped in, so a crash
/// or a full disk mid-write can't leave half a settings file. It holds
/// stream keys and tokens (when the Keychain can't be used): on Mac only
/// this user may read it.
pub(crate) fn write_settings_text(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.saving");
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        std::io::Write::write_all(&mut f, text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e
    })
    .with_context(|| format!("writing {}", path.display()))
}

/// One save: everything it writes comes from the settings as they were
/// when it was asked for.
struct SaveJob {
    path: PathBuf,
    cfg: Config,
    computer: crate::computer::Computer,
    /// Say on screen if it can't be saved (rather than only in the log).
    tell: bool,
}

#[derive(Default)]
struct SaverState {
    /// Still to be written, oldest first (nearly always one at most: a
    /// newer save of the same show takes the place of the one waiting).
    waiting: std::collections::VecDeque<SaveJob>,
    /// When the oldest and the newest of those were asked for.
    since: Option<(std::time::Instant, std::time::Instant)>,
    writing: bool,
    /// The pointer is down: more of the same is likely on its way.
    held: bool,
    /// Someone's waiting for it to be on disk: write now.
    hurry: bool,
    /// The app is going: the thread ends once everything's written.
    ending: bool,
    failed: Option<(String, bool)>,
    /// The newest save, when it isn't all on disk: tried again when quitting.
    unsaved: Option<SaveJob>,
    /// How many saves reached the disk.
    written: usize,
}

impl SaverState {
    /// How writing `job` went.
    fn done(&mut self, job: SaveJob, r: Result<()>) {
        match r {
            Ok(()) => {
                self.written += 1;
                self.unsaved = None;
            }
            Err(e) => {
                self.failed = Some((format!("{e:#}"), job.tell));
                self.unsaved = Some(job);
            }
        }
    }
}

/// Writes the settings on one background thread, so a slow drive never
/// holds up the desk: the settings file, the open show's own file and this
/// computer's settings. A moment after the last change, not at each one (a
/// slider being dragged asks four times a second), and not while the pointer
/// is still down, unless that goes on for long. `wait` returns once
/// everything asked for is on disk: when quitting, and before anything else
/// writes, renames or deletes a show's file.
pub struct Saver {
    shared: std::sync::Arc<(std::sync::Mutex<SaverState>, std::sync::Condvar)>,
}

/// How long after the last change it's written...
const SETTLE: std::time::Duration = std::time::Duration::from_millis(300);
/// ...and at the latest, while changes keep coming.
const LATEST: std::time::Duration = std::time::Duration::from_secs(3);

impl Saver {
    pub fn new() -> Self {
        Self::after(SETTLE, LATEST)
    }

    fn after(settle: std::time::Duration, latest: std::time::Duration) -> Self {
        let saver = Saver { shared: Default::default() };
        let shared = saver.shared.clone();
        let thread = std::thread::Builder::new().name("save-settings".into()).spawn(move || {
            let (state, changed) = &*shared;
            // The text last written, and whose it was.
            let mut last: Option<(PathBuf, String)> = None;
            let mut s = state.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                let Some((first, newest)) = s.since else {
                    if s.ending {
                        return;
                    }
                    s = changed.wait(s).unwrap_or_else(|p| p.into_inner());
                    continue;
                };
                let due = if s.held { first + latest } else { (newest + settle).min(first + latest) };
                let left = due.saturating_duration_since(std::time::Instant::now());
                if !s.hurry && !s.ending && !left.is_zero() {
                    s = changed.wait_timeout(s, left).unwrap_or_else(|p| p.into_inner()).0;
                    continue;
                }
                let jobs = std::mem::take(&mut s.waiting);
                (s.since, s.writing) = (None, true);
                drop(s);
                for job in jobs {
                    let r = crate::util::guard("Saving the settings", || job.write(&mut last));
                    state.lock().unwrap_or_else(|p| p.into_inner()).done(job, r);
                }
                s = state.lock().unwrap_or_else(|p| p.into_inner());
                s.writing = false;
                changed.notify_all();
            }
        });
        if thread.is_err() {
            // (No thread to be had: `queue` writes by itself.)
            saver.lock().ending = true;
        }
        saver
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SaverState> {
        self.shared.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Have `cfg` written to `path` (and to its show's file) in a moment.
    pub fn queue(&self, path: &Path, cfg: Config, computer: &crate::computer::Computer, tell: bool) {
        let mut job = SaveJob { path: path.to_path_buf(), cfg, computer: computer.clone(), tell };
        let mut s = self.lock();
        if s.ending {
            let r = job.write(&mut None);
            s.done(job, r);
            return;
        }
        // Newer settings of the same show: the ones waiting needn't be written.
        if let Some(old) = s.waiting.pop_back_if(|o| o.path == job.path && o.cfg.ui.profile == job.cfg.ui.profile) {
            job.tell |= old.tell;
        }
        s.waiting.push_back(job);
        let now = std::time::Instant::now();
        s.since = Some((s.since.map_or(now, |(first, _)| first), now));
        self.shared.1.notify_all();
    }

    /// Whether the pointer is down (told every frame).
    pub fn hold(&self, down: bool) {
        let mut s = self.lock();
        if s.held != down {
            s.held = down;
            self.shared.1.notify_all();
        }
    }

    /// Wait until everything queued is on disk.
    pub fn wait(&self) {
        let mut s = self.lock();
        while s.since.is_some() || s.writing {
            s.hurry = true;
            self.shared.1.notify_all();
            s = self.shared.1.wait(s).unwrap_or_else(|p| p.into_inner());
        }
        s.hurry = false;
    }

    /// `wait` when quitting: a save that failed is tried again, or the next
    /// start would have the older settings (the remote's old PIN, say).
    /// Whatever had the file open for a moment has often let go by now.
    pub fn finish(&self) {
        self.wait();
        for pause in [0, 250, 250] {
            let Some(job) = self.lock().unsaved.take() else { return };
            std::thread::sleep(std::time::Duration::from_millis(pause));
            self.lock().failed = None;
            self.queue(&job.path, job.cfg, &job.computer, job.tell);
            self.wait();
        }
    }

    /// The settings still to be written, or tried again when quitting.
    #[cfg(test)]
    pub fn queued(&self) -> Vec<Config> {
        let s = self.lock();
        s.waiting.iter().chain(&s.unsaved).map(|j| j.cfg.clone()).collect()
    }

    /// As if Cutaway crashed: what isn't on disk yet never gets there.
    #[cfg(test)]
    pub fn lose(&self) {
        let mut s = self.lock();
        s.waiting.clear();
        (s.since, s.unsaved) = (None, None);
        drop(s);
        self.wait();
    }

    /// Something isn't on disk yet.
    pub fn busy(&self) -> bool {
        let s = self.lock();
        s.since.is_some() || s.writing
    }

    /// Why a save failed, once, and whether to say so on screen.
    pub fn take_failure(&self) -> Option<(String, bool)> {
        self.lock().failed.take()
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        self.lock().ending = true;
        self.shared.1.notify_all();
    }
}

impl SaveJob {
    fn write(&self, last: &mut Option<(PathBuf, String)>) -> Result<()> {
        // (One that can't be written doesn't keep the other from it.)
        let here = self.computer.save(&self.path);
        self.write_settings(last)?;
        here
    }

    /// `last`: the text last written, so the same again isn't.
    fn write_settings(&self, last: &mut Option<(PathBuf, String)>) -> Result<()> {
        // (Keys and passwords go to the Keychain here, on this thread only,
        // so `tidy` below never meets one that's on its way to a file.)
        let text = self.cfg.save_text()?;
        if last.as_ref().is_some_and(|(p, t)| *p == self.path && *t == text) {
            return Ok(());
        }
        write_settings_text(&self.path, &text)?;
        let show = &self.cfg.ui.profile;
        let kept = if show.trim().is_empty() { Ok(()) } else { crate::control::profiles::save(&profiles_dir(&self.path), show, &self.cfg) };
        // Keys no longer in any settings file are forgotten (looked for only
        // when the ones in this file changed).
        let ids = |t: &str| crate::secrets::ids_in(t).collect::<HashSet<String>>();
        if last.as_ref().is_none_or(|(_, t)| ids(t) != ids(&text)) {
            crate::secrets::tidy(&self.path);
        }
        // (Counted as written only once the show's own copy is too.)
        *last = kept.is_ok().then(|| (self.path.clone(), text));
        kept.with_context(|| format!("your saved show \"{}\" doesn't have the latest changes", show.trim()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saver_folder(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("cutaway-saver-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (dir.join("cutaway.toml"), dir)
    }

    /// The background writer keeps the show's own copy too, writes nothing
    /// again that's the same, and `wait` returns once it is all on disk.
    #[test]
    fn saver_writes_in_the_background() {
        let (path, dir) = saver_folder("writes");
        let profiles = profiles_dir(&path);
        let mut cfg = Config::default();
        cfg.ui.profile = "Friday".into();
        let here = crate::computer::Computer::default();
        let saver = Saver::new();
        saver.queue(&path, cfg.clone(), &here, false);
        saver.wait();
        assert!(path.exists() && !saver.busy());
        let copies = |d: &Path| std::fs::read_dir(d).map(|r| r.count()).unwrap_or(0);
        assert_eq!(copies(&profiles), 1);
        let first = std::fs::read_dir(&profiles).unwrap().next().unwrap().unwrap().path();
        std::fs::remove_file(&first).unwrap();
        // The same again: the show's own copy is not written again.
        saver.queue(&path, cfg.clone(), &here, false);
        saver.wait();
        assert_eq!(copies(&profiles), 0);
        // Changed: it is.
        cfg.ui.scale = 1.5;
        saver.queue(&path, cfg.clone(), &here, false);
        saver.wait();
        assert_eq!(copies(&profiles), 1);
        assert!(std::fs::read_to_string(&path).unwrap().contains("1.5"));
        assert!(saver.take_failure().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A drag asks again and again: the disk is written once, with the last
    /// of it. (This one waits an hour by itself, so only `wait` can hurry it.)
    #[test]
    fn many_changes_in_a_row_are_written_once_and_the_last_one_is_kept() {
        let (path, dir) = saver_folder("once");
        let hour = std::time::Duration::from_secs(3600);
        let saver = Saver::after(hour, hour);
        let here = crate::computer::Computer::default();
        let mut cfg = Config::default();
        cfg.ui.profile = "Friday".into();
        for i in 0..40 {
            cfg.mix.monitor_volume_db = -(i as f32);
            saver.queue(&path, cfg.clone(), &here, false);
        }
        assert!(saver.busy() && !path.exists(), "nothing's written while changes come");
        // (A held pointer doesn't hold up quitting.)
        saver.hold(true);
        // Another show's save doesn't take the place of this one's.
        let mut sunday = cfg.clone();
        sunday.ui.profile = "Sunday".into();
        saver.queue(&path, sunday, &here, false);
        // Quitting waits for it.
        saver.wait();
        assert_eq!(saver.lock().written, 2);
        let friday = crate::control::profiles::load(&profiles_dir(&path), "Friday").unwrap();
        assert_eq!(friday.mix.monitor_volume_db, -39.0);
        assert_eq!(Config::load(&path).unwrap().ui.profile, "Sunday");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// With the pointer down it waits, however long after the last change;
    /// let go, it's written.
    #[test]
    fn a_drag_is_written_when_its_let_go() {
        let (path, dir) = saver_folder("held");
        let saver = Saver::after(std::time::Duration::ZERO, std::time::Duration::from_secs(3600));
        saver.hold(true);
        saver.queue(&path, Config::default(), &Default::default(), false);
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(saver.busy() && !path.exists());
        saver.hold(false);
        // (By itself: nobody calls `wait`.)
        while saver.busy() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_save_that_fails_says_so_and_doesnt_hang() {
        let (path, dir) = saver_folder("fails");
        // (A file where the folder should be.)
        std::fs::write(&dir, "x").unwrap();
        let saver = Saver::new();
        saver.queue(&path, Config::default(), &Default::default(), true);
        saver.wait();
        assert!(saver.take_failure().is_some_and(|(e, tell)| tell && !e.is_empty()));
        assert!(saver.take_failure().is_none(), "once");
        let _ = std::fs::remove_file(&dir);
    }

    /// The show's own copy can't be written, nor this computer's settings:
    /// it's said, and once they can be, quitting writes them.
    #[test]
    fn what_couldnt_be_saved_is_said_and_saved_when_quitting() {
        let (path, dir) = saver_folder("retry");
        let here = crate::computer::file(&path);
        let mut cfg = Config::default();
        cfg.remote.enabled = true;
        cfg.remote.pin = "111111".into();
        cfg.ui.profile = "Friday".into();
        let mut computer = crate::computer::Computer::default();
        let saver = Saver::new();
        let save = |cfg: &Config, computer: &mut crate::computer::Computer| {
            computer.follow(cfg);
            saver.queue(&path, cfg.clone(), computer, true);
            saver.wait();
            saver.take_failure()
        };
        assert_eq!(save(&cfg, &mut computer), None);
        // The show's own copy.
        std::fs::remove_dir_all(dir.join("profiles")).unwrap();
        std::fs::write(dir.join("profiles"), "").unwrap();
        cfg.program.fps = 50;
        let (e, tell) = save(&cfg, &mut computer).unwrap();
        assert!(tell && e.contains("\"Friday\""), "{e}");
        assert_eq!(Config::load(&path).unwrap().program.fps, 50, "the settings file has it");
        std::fs::remove_file(dir.join("profiles")).unwrap();
        saver.finish();
        assert_eq!(crate::control::profiles::load(&profiles_dir(&path), "Friday").unwrap().program.fps, 50);
        // The PIN was changed because someone knew it. (A folder in the
        // file's place: it can't be written, on any system.)
        std::fs::remove_file(&here).unwrap();
        std::fs::create_dir_all(here.join("x")).unwrap();
        cfg.remote.pin = "222222".into();
        assert!(save(&cfg, &mut computer).is_some());
        saver.finish();
        assert!(saver.take_failure().is_some(), "still in the way");
        std::fs::remove_dir_all(&here).unwrap();
        saver.finish();
        assert!(saver.take_failure().is_none());
        let mut next = Config::load(&path).unwrap();
        crate::computer::Computer::start(&mut next, &path);
        assert_eq!(next.remote.pin, "222222");
        // Saved since: nothing is tried again.
        let written = saver.lock().written;
        saver.finish();
        assert_eq!(saver.lock().written, written);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Interface size and update choices belong to the computer, not the
    /// show (review D10).
    #[test]
    fn this_computers_settings_stay() {
        let now = UiConfig { scale: 1.25, check_updates: false, auto_update: false, skip_version: "0.9.9".into(), profile: "A".into(), ..Default::default() };
        let mut show = UiConfig { scale: 1.0, check_updates: true, auto_update: true, skip_version: String::new(), profile: "B".into(), clock_12h: true, ..Default::default() };
        show.keep_this_computers(&now);
        assert_eq!((show.scale, show.check_updates, show.auto_update, show.skip_version.as_str()), (1.25, false, false, "0.9.9"));
        assert_eq!((show.profile.as_str(), show.clock_12h), ("B", true), "the show's own settings come with it");
    }

    /// The scheduled start that was used is remembered over a restart, and
    /// stays used when another show is opened.
    #[test]
    fn a_used_scheduled_start_is_remembered() {
        let mut cfg = Config::default();
        assert!(!cfg.save_text().unwrap().contains("went_live_for"), "nothing written until there is one");
        cfg.ui.went_live_for = "2026-12-30 19:30".into();
        let back: Config = toml::from_str(&cfg.save_text().unwrap()).unwrap();
        assert_eq!(back.ui.went_live_for, "2026-12-30 19:30");
        let mut show = UiConfig::default();
        show.keep_this_computers(&back.ui);
        assert_eq!(show.went_live_for, "2026-12-30 19:30");
    }

    /// The look belongs to the computer too, and a settings file from
    /// before looks existed (or that never changed it) says nothing of it.
    #[test]
    fn the_look_stays_with_the_computer() {
        let now = UiConfig { look: Look::Light, ..Default::default() };
        let mut show = UiConfig { look: Look::Charcoal, profile: "B".into(), ..Default::default() };
        show.keep_this_computers(&now);
        assert_eq!(show.look, Look::Light);
        let old: Config = toml::from_str("[ui]\nscale = 1.0\n").unwrap();
        assert_eq!(old.ui.look, Look::Dark, "today's look unless one is picked");
        assert!(!Config::default().save_text().unwrap().contains("look ="), "nothing written while it's the usual one");
        let mut cfg = Config::default();
        for (look, word) in [(Look::Light, "light"), (Look::Charcoal, "charcoal"), (Look::Match, "match")] {
            cfg.ui.look = look;
            let text = cfg.save_text().unwrap();
            assert!(text.contains(&format!("look = \"{word}\"")), "{text}");
            let back: Config = toml::from_str(&text).unwrap();
            assert_eq!(back.ui.look, look);
        }
    }

    /// One 12/24-hour setting (numbers audit #8): an old show keeps what
    /// its clock graphics showed on air, then every clock follows the show.
    #[test]
    fn one_clock_format() {
        let mut c = Config::default();
        assert!(!c.ui.clock_12h);
        c.graphics.push(Graphic::clock("Clock", ClockKind::Time, ""));
        c.graphics.push(Graphic::clock("Back in", ClockKind::Countdown, ""));
        c.adopt_clock_format();
        assert!(c.ui.clock_12h, "the on-air clock was 12-hour");
        assert!(c.graphics.iter().all(|g| !g.clock_24h));
        c.ui.clock_12h = false;
        c.sync_clock_format();
        assert!(c.graphics.iter().all(|g| g.clock_24h));
        // Clocks that disagree: the show's setting wins.
        c.graphics[1] = Graphic { clock_24h: false, ..Graphic::clock("Two", ClockKind::Time, "") };
        c.adopt_clock_format();
        assert!(!c.ui.clock_12h);
        assert!(c.graphics.iter().all(|g| g.clock_24h));
    }

    /// Takes are named after the show unless you've named them yourself.
    #[test]
    fn takes_named_after_the_show() {
        let mut c = Config::default();
        assert_eq!(c.take_prefix(), "Take");
        c.ui.profile = "Late Show/Ep 3".into();
        assert_eq!(c.take_prefix(), "Late_Show_Ep_3");
        c.output.take_prefix = "  ".into();
        assert_eq!(c.take_prefix(), "Late_Show_Ep_3");
        c.output.take_prefix = "Rehearsal".into();
        assert_eq!(c.take_prefix(), "Rehearsal");
        c.ui.profile.clear();
        c.output.take_prefix = String::new();
        assert_eq!(c.take_prefix(), "Take");
    }

    /// A virtual PTZ close-up keeps its wide camera's timing; a new name
    /// title doesn't reopen a source.
    #[test]
    fn close_ups_share_their_camera() {
        let mut cfg = Config::default();
        cfg.sources = vec![
            SourceConfig { name: "Wide".into(), device: "test:bars".into(), fps: 25, ..Default::default() },
            SourceConfig { name: "Alex".into(), device: "vptz: Wide".into(), fps: 30, ..Default::default() },
        ];
        assert_eq!(cfg.sources[1].cut_from(), Some("Wide"));
        assert_eq!(cfg.with_framed_rates().sources[1].fps, 25);
        let mut named = cfg.clone();
        named.sources[1].person = "Alex Smith".into();
        named.sources[1].role = "Host".into();
        assert!(!cfg.lineup_changed(&named));
        named.sources[0].delay_ms = 40;
        assert!(cfg.lineup_changed(&named));
    }

    #[test]
    fn renaming_a_source_takes_what_points_at_it_along() {
        let mut cfg = Config::default();
        cfg.sources = vec![
            SourceConfig { name: "Wide".into(), ..Default::default() },
            SourceConfig { name: "Wide left".into(), device: "vptz:Wide".into(), ..Default::default() },
            SourceConfig { name: "Other".into(), ..Default::default() },
        ];
        cfg.audio = vec![AudioConfig { name: "Its sound".into(), device: "source:Wide".into(), ..Default::default() }];
        assert!(cfg.rename_source(0, "  ").is_err());
        assert!(cfg.rename_source(0, "other").is_err(), "names stay unique");
        assert!(cfg.rename_source(0, "WIDE").is_ok(), "its own name in other letters is fine");
        cfg.rename_source(0, "Stage").unwrap();
        assert_eq!(cfg.sources[0].name, "Stage");
        assert_eq!(cfg.sources[1].virtual_ptz_of(), Some("Stage"));
        assert_eq!(cfg.audio[0].device, "source:Stage");
        // The name titles aren't part of what reopens a camera; the name is.
        let mut named = cfg.clone();
        named.sources[0].person = "Alex".into();
        assert!(!cfg.lineup_changed(&named));
        assert!(cfg.lineup_changed(&{ let mut r = cfg.clone(); r.rename_source(2, "Else").unwrap(); r }));
    }

    #[test]
    fn imported_settings_dont_bring_keys_or_switched_on_streams() {
        let dir = std::env::temp_dir().join(format!("cutaway-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut c = Config::default();
        c.streaming.destinations.push(StreamDestination { name: "Mine".into(), server: "rtmp://stream.example.net/live".into(), key: "@keychain:0123456789ab".into(), enabled: true, ..Default::default() });
        c.graphics.push(Graphic::web("Overlay", "http://192.168.1.1/admin"));
        let p = dir.join("theirs.toml");
        std::fs::write(&p, toml::to_string_pretty(&c).unwrap()).unwrap();
        let (got, notes) = Config::load_import(&p).unwrap();
        assert!(got.streaming.destinations[0].key.is_empty(), "a placeholder from the file isn't looked up");
        assert!(!got.streaming.destinations[0].enabled, "streams come in off");
        let all = notes.join("\n");
        assert!(all.contains("Mine at stream.example.net") && all.contains("http://192.168.1.1/admin"), "{all}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn osc_from_other_devices_only_when_allowed() {
        assert!(!OscConfig::default().from_other_devices(), "new settings: this computer only");
        let old: OscConfig = toml::from_str("enabled = true\nport = 8791").unwrap();
        assert!(old.from_other_devices(), "older settings with OSC on keep working as before");
        let old_off: OscConfig = toml::from_str("enabled = false").unwrap();
        assert!(!old_off.from_other_devices());
        let chosen: OscConfig = toml::from_str("enabled = true\nfrom_network = false").unwrap();
        assert!(!chosen.from_other_devices());
    }

    #[test]
    fn the_remote_always_has_a_pin() {
        let mut r = RemoteConfig { enabled: true, ..Default::default() };
        assert!(r.ensure_pin());
        assert_eq!(r.pin.len(), 6);
        assert!(r.pin.chars().all(|c| c.is_ascii_digit()));
        assert!(!r.ensure_pin(), "kept once made");
        let mut off = RemoteConfig::default();
        assert!(!off.ensure_pin() && off.pin.is_empty(), "not while it's off");
    }

    #[test]
    fn panels_keep_the_order_they_were_dragged_into() {
        let mut ui = UiConfig::default();
        assert_eq!(ui.panel_order(), PANELS);
        ui.move_panel("sound", Some("stream"));
        assert_eq!(ui.panel_order()[..3], ["graphics", "sound", "stream"]);
        ui.move_panel("stream", None);
        assert_eq!(*ui.panel_order().last().unwrap(), "stream");
        assert_eq!(ui.panel_order().len(), PANELS.len());
        // Back where they started: nothing to save.
        ui.move_panel("stream", Some("comments"));
        ui.move_panel("sound", Some("comments"));
        assert!(ui.panel_order.is_empty());
        // A saved order from before a panel existed (or with one that's gone).
        ui.panel_order = vec!["macros".into(), "gone".into(), "stream".into(), "macros".into()];
        let order = ui.panel_order();
        assert_eq!(order.len(), PANELS.len());
        assert_eq!(order[..3], ["graphics", "macros", "prompter"], "prompter still follows macros");
        assert_eq!(order[3..5], ["stream", "sound"]);
    }

    #[test]
    fn panels_fold() {
        let mut ui = UiConfig::default();
        ui.set_folded("ptz", true);
        ui.set_folded("ptz", true);
        assert!(ui.is_folded("ptz") && ui.folded.len() == 1);
        ui.set_folded("ptz", false);
        assert!(!ui.is_folded("ptz"));
    }

    /// A panel you haven't touched has no choice saved; opening or folding
    /// it is remembered, and settings from before `opened` still load.
    #[test]
    fn panels_remember_being_opened() {
        let mut ui = UiConfig::default();
        assert_eq!(ui.fold_state("ptz"), None);
        ui.set_folded("ptz", false);
        assert_eq!(ui.fold_state("ptz"), Some(false));
        assert_eq!(ui.opened, ["ptz"]);
        ui.set_folded("ptz", true);
        assert_eq!(ui.fold_state("ptz"), Some(true));
        assert!(ui.opened.is_empty());
        let old: UiConfig = toml::from_str("folded = [\"sound\"]").unwrap();
        assert_eq!(old.fold_state("sound"), Some(true));
        assert_eq!(old.fold_state("ptz"), None);
    }

    #[test]
    fn roundtrip_toml() {
        let mut cfg = Config::default();
        cfg.sources.push(SourceConfig::default());
        cfg.audio.push(AudioConfig { channels: 8, program_left: 3, program_right: 4, ..Default::default() });
        cfg.streaming.destinations.push(StreamDestination { key: "k".into(), ..Default::default() });
        cfg.streaming.destinations.push(StreamDestination { service: Service::Srt, server: "srt://h:1".into(), ..Default::default() });
        cfg.scenes = cfg.effective_scenes();
        let text = toml::to_string_pretty(&cfg).unwrap();
        let back: Config = toml::from_str(&text).unwrap();
        assert_eq!(cfg, back);
        back.validate().unwrap();
    }

    /// Inputs and destinations with every kind of password in them.
    fn show_with_passwords() -> Config {
        let mut c = Config::default();
        for (name, device) in [
            ("OBS", "srt-in:9000?passphrase=Listen%26Secret"),
            ("Relay", "srt://10.0.0.4:9000?passphrase=CallSecret1&streamid=cam"),
            ("Larix", "rtmp-in:1935/InputKey1"),
            ("Open", "srt-in:9001"),
            ("Any key", "rtmp-in:1936"),
        ] {
            c.sources.push(SourceConfig { name: name.into(), device: device.into(), ..Default::default() });
        }
        for (name, key) in [("One", "KeyOne"), ("Two", "KeyTwo"), ("Three", "KeyThree")] {
            c.streaming.destinations.push(StreamDestination { name: name.into(), key: key.into(), ..Default::default() });
        }
        c.streaming.destinations.push(StreamDestination { name: "Receiver".into(), service: Service::Srt, server: "srt://h:9000?passphrase=SendSecret1".into(), key: "cam&50%".into(), ..Default::default() });
        c
    }

    const PASSWORDS: [&str; 8] = ["Listen", "CallSecret1", "InputKey1", "KeyOne", "KeyTwo", "KeyThree", "SendSecret1", "cam&50%"];

    fn open_words(text: &str) -> Vec<&'static str> {
        PASSWORDS.into_iter().filter(|p| text.contains(p)).collect()
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cutaway-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// What `--init` prints has no key, password or PIN in it.
    #[test]
    fn printed_settings_have_no_passwords() {
        let mut c = show_with_passwords();
        c.remote.pin = "904817".into();
        c.guests.turn_password = "TurnSecret1".into();
        let whole = toml::to_string_pretty(&c).unwrap();
        assert_eq!(open_words(&whole), PASSWORDS, "(they're there to be left out)");
        let text = c.shown_text().unwrap();
        assert_eq!(open_words(&text), [""; 0]);
        assert!(!text.contains("904817") && !text.contains("TurnSecret1"));
        assert!(text.contains("Larix") && text.contains("streamid=cam"), "the rest is there");
    }

    /// SRT passphrases and RTMP inputs' keys are kept like stream keys: not
    /// in the settings file or a saved show, and back where they were when
    /// it's opened (E6).
    #[test]
    fn inputs_passwords_stay_out_of_the_file() {
        use crate::secrets::tests::{pretend, Mem};
        let mem = Mem::default();
        pretend(Some(mem.clone()));
        let dir = temp_dir("input-passwords");
        let path = dir.join("config.toml");
        let cfg = show_with_passwords();
        cfg.save(&path).unwrap();
        crate::control::profiles::save(&dir.join("profiles"), "Friday", &cfg).unwrap();
        for file in [path.clone(), dir.join("profiles/Friday.toml")] {
            let text = std::fs::read_to_string(&file).unwrap();
            assert_eq!(open_words(&text), [""; 0], "{}", file.display());
            assert!(text.contains("srt-in:9000?passphrase=@keychain:") && text.contains("rtmp-in:1935/@keychain:") && text.contains("&streamid=cam"), "{text}");
        }
        // Opened again later: all of it back, and nothing forgotten as unused.
        pretend(Some(mem));
        crate::secrets::tidy(&path);
        let back = Config::load(&path).unwrap();
        assert_eq!(back.sources, cfg.sources);
        assert_eq!(back.streaming, cfg.streaming);
        assert_eq!(crate::control::profiles::load(&dir.join("profiles"), "Friday").unwrap().sources, cfg.sources);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Files from before: their passwords go in the safe place when Cutaway
    /// opens, saved shows' too, and nothing else about them changes (E6).
    #[test]
    fn passwords_in_older_files_are_moved() {
        use crate::secrets::tests::{pretend, Mem};
        let dir = temp_dir("moved-passwords");
        let path = dir.join("config.toml");
        // (Without a safe place, the file is as an older version left it.)
        let cfg = show_with_passwords();
        cfg.save(&path).unwrap();
        assert_eq!(open_words(&std::fs::read_to_string(&path).unwrap()).len(), PASSWORDS.len());
        assert!(!Config::secure_file(&path).unwrap(), "nowhere to put them");

        let mem = Mem::default();
        pretend(Some(mem.clone()));
        assert!(Config::secure_file(&path).unwrap());
        assert_eq!(open_words(&std::fs::read_to_string(&path).unwrap()), [""; 0]);
        assert_eq!(Config::load(&path).unwrap(), cfg);
        assert!(!Config::secure_file(&path).unwrap(), "only once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A slip in a settings file typed by hand is said by its line and what
    /// kind it is, never by what's written there: that goes in the log and in
    /// problem reports, and can be a stream key or the PIN.
    #[test]
    fn a_mistake_in_a_settings_file_is_said_without_its_words() {
        let path = temp_dir("mistake").join("Sunday show.toml");
        for (typed, kind) in [
            ("[streaming]\nyoutube_api_key = hunter2-secret", "a quote"),
            ("[streaming]\nyoutube_api_key = \"hunter2-secret", "a quote"),
            ("[remote]\npin = 0xhunter2", "a quote"),
            ("[remote]\npin = 482913", "wrong kind of value"),
            ("[program]\nfps = \"hunter2 482913\"", "wrong kind of value"),
            ("[captions]\nplace = \"hunter2\"", "doesn't know"),
            ("[remote]\nport = 482913", "doesn't know"),
            ("[ui]\nhunter2 = 1\nhunter2 = 2", "twice"),
        ] {
            std::fs::write(&path, format!("# Mine\n\n{typed}\n")).unwrap();
            for e in [Config::load(&path).unwrap_err(), Config::load_import(&path).unwrap_err()] {
                let said = format!("{e:#} {e:?} {}", e.root_cause());
                assert!(!said.contains("hunter2") && !said.contains("482913"), "{said}");
                let line = if kind == "twice" { 5 } else { 4 };
                assert!(said.starts_with(&format!("line {line} of Sunday show.toml isn't right: ")) && said.contains(kind), "{typed}: {said}");
            }
        }
    }

    /// The copy kept of a settings file that can't be opened has no passwords
    /// in it either, whatever is wrong with it, and is otherwise as it was.
    #[test]
    fn a_kept_copy_that_cant_be_opened_has_no_passwords() {
        use crate::secrets::tests::{pretend, Mem};
        let dir = temp_dir("kept-copy");
        let path = dir.join("config (couldn't open 2026-12-30 19-30-00).toml");
        let mut cfg = show_with_passwords();
        cfg.keys.custom.push(CustomKey { key: "G".into(), command: "Take".into() });
        cfg.save(&path).unwrap();
        let good = std::fs::read_to_string(&path).unwrap();
        assert_eq!(open_words(&good).len(), PASSWORDS.len());
        let utf16 = |t: &str| [vec![0xff, 0xfe], t.encode_utf16().flat_map(u16::to_le_bytes).collect()].concat();
        let by_hand = format!("[streaming]\ndestinations = [{{ name = \"A\", key = \"{}\", enabled = true }}, {{ key = '{}' }}\n", PASSWORDS[0], PASSWORDS[1]);
        for (what, bytes) in [
            ("a bracket missing", good.replacen("[streaming]", "[streaming", 1).into_bytes()),
            ("closing quotes missing", good.lines().map(|l| l.strip_suffix('"').unwrap_or(l)).collect::<Vec<_>>().join("\r\n").into_bytes()),
            ("no quotes at all", good.replace('"', "").into_bytes()),
            ("no equals signs", good.replace(" = ", " ").into_bytes()),
            ("not quite text", [good.as_bytes(), b"\xff\xfe ["].concat()),
            ("saved by Notepad", utf16(&good.replacen("[streaming]", "[streaming", 1))),
            ("a list by hand", by_hand.into_bytes()),
        ] {
            std::fs::write(&path, &bytes).unwrap();
            pretend(None);
            assert!(!Config::secure_unreadable(&path).unwrap(), "nowhere to put them");
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            let mem = Mem::default();
            pretend(Some(mem.clone()));
            assert!(Config::secure_unreadable(&path).unwrap(), "{what}");
            let text = std::fs::read_to_string(&path).unwrap();
            assert_eq!(open_words(&text), [""; 0], "{what}:\n{text}");
            assert!(what == "a list by hand" || text.contains("Take"), "{what}");
            assert!(!Config::secure_unreadable(&path).unwrap(), "{what}: only once");
            // Mended by hand, it opens with everything there.
            if what == "a bracket missing" {
                assert!(text.contains("key = \"G\""), "a shortcut isn't a password: {text}");
                std::fs::write(&path, text.replacen("[streaming", "[streaming]", 1)).unwrap();
                assert_eq!(Config::load(&path).unwrap(), cfg);
            }
        }
        assert_eq!(Config::kept_copies(&dir.join("config.toml")), [path]);
        assert!(Config::kept_copies(&dir.join("other.toml")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The person said no to the Keychain: passwords stay in the file, and
    /// everything works as before (E6).
    #[test]
    fn without_the_keychain_passwords_stay_in_the_file() {
        use crate::secrets::tests::{pretend, Mem};
        for mem in [Mem { fail_read: true, ..Default::default() }, Mem { fail_write: std::sync::Arc::new(std::sync::Mutex::new(true)), ..Default::default() }] {
            pretend(None);
            let dir = temp_dir("refused-passwords");
            let path = dir.join("config.toml");
            let cfg = show_with_passwords();
            cfg.save(&path).unwrap();
            let before = std::fs::read_to_string(&path).unwrap();
            pretend(Some(mem));
            assert!(!Config::secure_file(&path).unwrap());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), before, "left alone");
            let back = Config::load(&path).unwrap();
            assert_eq!(back, cfg);
            back.save(&path).unwrap();
            assert_eq!(open_words(&std::fs::read_to_string(&path).unwrap()).len(), PASSWORDS.len());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The Keychain is refused when it already holds the passwords: the
    /// inputs stay closed rather than open to anyone, saving keeps what stands
    /// for each password, and they're all back once it's allowed (E6). And a
    /// destination taken out or moved meanwhile takes nobody else's key (E15).
    #[test]
    fn a_refused_keychain_opens_nothing_and_mixes_nothing_up() {
        use crate::engine::netsrc::{missing_secret, parse_spec};
        use crate::secrets::tests::{pretend, Mem};
        let mem = Mem::default();
        pretend(Some(mem.clone()));
        let dir = temp_dir("refused-later");
        let path = dir.join("config.toml");
        let cfg = show_with_passwords();
        cfg.save(&path).unwrap();

        pretend(Some(Mem { fail_read: true, ..mem.clone() }));
        let mut c = Config::load(&path).unwrap();
        assert_eq!(c.missing_secrets().len(), PASSWORDS.len());
        assert_eq!(c.sources.iter().map(|s| missing_secret(&parse_spec(&s.device).unwrap()).is_some()).collect::<Vec<_>>(), [true, true, true, false, false]);
        for d in &c.streaming.destinations {
            assert!(!d.url().contains("keychain:") || d.service.is_srt());
            assert!(d.problem().unwrap().contains("type"), "{:?}", d.problem());
        }
        // The first destination goes, the last comes first, and a new one is
        // added; edited on the page, as Settings does.
        let mut edited = c.clone();
        edited.streaming.destinations.remove(0);
        edited.streaming.destinations.reverse();
        edited.streaming.destinations.push(StreamDestination { name: "New".into(), ..Default::default() });
        edited.sources.remove(1);
        c.ui.clock_12h = !c.ui.clock_12h;
        let c = c.with_edits(&cfg_as_loaded(&path), &edited);
        c.save(&path).unwrap();

        pretend(Some(mem));
        crate::secrets::tidy(&path);
        let c = Config::load(&path).unwrap();
        assert_eq!(c.missing_secrets(), [""; 0]);
        assert_eq!(c.streaming.destinations.iter().map(|d| (d.name.as_str(), d.key.as_str())).collect::<Vec<_>>(), [("Receiver", "cam&50%"), ("Three", "KeyThree"), ("Two", "KeyTwo"), ("New", "")]);
        assert_eq!(c.streaming.destinations[0].server, "srt://h:9000?passphrase=SendSecret1");
        assert_eq!(c.sources.iter().map(|s| s.device.as_str()).collect::<Vec<_>>(), ["srt-in:9000?passphrase=Listen%26Secret", "rtmp-in:1935/InputKey1", "srt-in:9001", "rtmp-in:1936"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn cfg_as_loaded(path: &Path) -> Config {
        Config::load(path).unwrap()
    }

    /// An export has none of them, and importing it doesn't open the inputs
    /// to anyone: they stay closed until each has its password again (E6).
    #[test]
    fn exported_passwords_are_marked_not_just_gone() {
        use crate::engine::netsrc::{missing_secret, parse_spec};
        use crate::secrets::tests::{pretend, Mem};
        let dir = temp_dir("exported-passwords");
        let path = dir.join("shared.toml");
        for mem in [None, Some(Mem::default())] {
            pretend(mem);
            show_with_passwords().save_without_secrets(&path).unwrap();
            let text = std::fs::read_to_string(&path).unwrap();
            assert_eq!(open_words(&text), [""; 0]);
            assert!(!text.contains(crate::secrets::PREFIX));
            let (mut got, notes) = Config::load_import(&path).unwrap();
            assert_eq!(got.sources.iter().map(|s| missing_secret(&parse_spec(&s.device).unwrap())).collect::<Vec<_>>(), [Some("passphrase"), Some("passphrase"), Some("stream key"), None, None]);
            let notes = notes.join("\n");
            assert!(["OBS", "Relay", "Larix"].iter().all(|n| notes.contains(&format!("{n} needs its "))) && !notes.contains("Open needs"), "{notes}");
            assert!(got.streaming.destinations[3].problem().unwrap().contains("passphrase"));
            // Still marked after a save, and gone once typed in.
            got.save(&path).unwrap();
            got = Config::load(&path).unwrap();
            assert_eq!(got.missing_secrets(), [""; 0], "the Keychain isn't blamed for them");
            assert_eq!(got.sources[0].device, "srt-in:9000?passphrase=@removed");
            got.sources[0].device = "srt-in:9000?passphrase=TypedAgain1".into();
            assert_eq!(missing_secret(&parse_spec(&got.sources[0].device).unwrap()), None);
        }
        // A file that points one of your own at its input doesn't get it.
        let mut theirs = Config::default();
        theirs.sources.push(SourceConfig { device: "srt-in:9000?passphrase=@keychain:0123456789ab".into(), ..Default::default() });
        std::fs::write(&path, toml::to_string_pretty(&theirs).unwrap()).unwrap();
        assert_eq!(Config::load_import(&path).unwrap().0.sources[0].device, "srt-in:9000?passphrase=@removed");
        // One written in the file by hand (or by an older export) comes with it.
        theirs.sources[0].device = "srt-in:9000?passphrase=InTheFile1".into();
        std::fs::write(&path, toml::to_string_pretty(&theirs).unwrap()).unwrap();
        assert_eq!(Config::load_import(&path).unwrap().0.sources[0].device, "srt-in:9000?passphrase=InTheFile1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file from before events were marked as over opens as it was, and an
    /// event is last time's once it's streamed or its time has passed (E5).
    #[test]
    fn a_scheduled_event_is_over_once_streamed_or_past() {
        let old: Config = toml::from_str("[schedule]\ntitle = \"Show 12\"\nstart = \"2026-10-30 19:30\"\nyoutube_id = \"event1\"\n").unwrap();
        let mut s = old.schedule.clone();
        assert!(!s.youtube_done && !toml::to_string(&old).unwrap().contains("youtube_done"));
        let at = |t: &str| crate::net::youtube_live::parse_local(t).unwrap();
        assert_eq!((s.event_title(), s.event_start()), ("Show 12", Some(at("2026-10-30 19:30"))));
        assert!(!s.event_due(at("2026-10-30 19:00")) && !s.event_past(at("2026-10-30 19:00")));
        // Running late, or on now: not last time's yet.
        assert!(s.event_due(at("2026-10-30 21:00")) && !s.event_past(at("2026-10-30 21:00")));
        assert!(s.event_past(at("2026-10-31 08:00")));
        s.youtube_done = true;
        assert!(s.event_past(at("2026-10-30 19:00")));
        // The title typed for the next one isn't this one's.
        (s.youtube_title, s.title) = ("Show 12".into(), "Show 13".into());
        assert_eq!(s.event_title(), "Show 12");
        s.forget_event();
        assert_eq!((s.event_past(at("2026-10-31 21:00")), s.event_title()), (false, "Show 13"));
    }

    /// A receiver gets the stream ID as it was typed, whatever is in it. The
    /// ways round that which worked before still do (E16).
    #[test]
    fn srt_stream_ids_arrive_whole() {
        use crate::net::srt::parse_url;
        let to = |server: &str, key: &str| StreamDestination { service: Service::Srt, server: server.into(), key: key.into(), ..Default::default() };
        for id in ["show", "a&b", "50%", "live%26x", "#!::r=live/cam 1,m=publish", "a&passphrase=nope", "é+?"] {
            for server in ["srt://10.0.0.5:9000", "srt://10.0.0.5:9000?latency=500"] {
                assert_eq!(parse_url(&to(server, id).url()).unwrap().stream_id.as_deref(), Some(id));
            }
        }
        // From a file that says nothing about it: what was sent before.
        let dir = temp_dir("srt-ids");
        let path = dir.join("config.toml");
        let old = |key: &str| {
            std::fs::write(&path, format!("[streaming]\nwidth = 1280\n[[streaming.destinations]]\nservice = \"srt\"\nserver = \"srt://h:9000\"\nkey = \"{key}\"\n")).unwrap();
            let c = Config::load(&path).unwrap();
            assert!(c.streaming.srt_ids_as_typed);
            c.save(&path).unwrap();
            assert_eq!(Config::load(&path).unwrap(), c, "only once");
            let u = parse_url(&c.streaming.destinations[0].url()).unwrap();
            (u.stream_id.unwrap_or_default(), u.passphrase, u.latency_ms)
        };
        assert_eq!(old("show"), ("show".into(), None, 200));
        assert_eq!(old("a%26b"), ("a&b".into(), None, 200));
        assert_eq!(old("cam&passphrase=a%20long%20secret&latency=300"), ("cam".into(), Some("a long secret".into()), 300));
        assert_eq!(old("a&b"), ("a&b".into(), None, 200), "this one was cut short");
        assert_eq!(old("50%"), ("50%".into(), None, 200));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_saved_key_is_kept_not_used() {
        let dir = std::env::temp_dir().join(format!("cutaway-held-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "[[streaming.destinations]]\nname = \"YouTube\"\nkey = \"@keychain:0123456789ab\"\n").unwrap();
        let cfg = Config::load(&path).unwrap();
        assert!(!cfg.streaming.destinations[0].url().contains("0123456789ab"));
        assert!(cfg.streaming.destinations[0].problem().unwrap().contains("couldn't be read"));
        assert_eq!(cfg.missing_secrets().len(), 1);
        cfg.save(&path).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("@keychain:0123456789ab"));
        cfg.save_without_secrets(&path).unwrap();
        assert!(!std::fs::read_to_string(&path).unwrap().contains("@keychain"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A show from before looks and show colours keeps the colours its
    /// graphics had, in the box; saving it adds nothing it didn't have.
    #[test]
    fn graphics_in_old_shows_keep_their_own_colours() {
        let old = "[[graphics]]\nname = \"Host\"\nkind = \"title\"\ntitle = \"Maya\"\ntext_color = \"#ffee00\"\nbox_color = \"#330000\"\n";
        let mut cfg: Config = toml::from_str(old).unwrap();
        let g = &cfg.graphics[0];
        assert!(!g.use_show_colors && g.look == TitleLook::Box);
        assert_eq!(cfg.show_colors, ShowColors::default());
        cfg.show_colors.text = "#00ff00".into();
        assert_eq!(cfg.colored_graphics(), cfg.graphics, "show colours aren't theirs");
        cfg.show_colors = ShowColors::default();
        let text = toml::to_string_pretty(&cfg).unwrap();
        for new in ["show_colors", "accent_color", "look = \"box\""] {
            assert!(!text.contains(new), "{new}");
        }
        assert_eq!(toml::from_str::<Config>(&text).unwrap().graphics, cfg.graphics);
    }

    #[test]
    fn looks_and_show_colours_are_saved() {
        let mut cfg = Config::default();
        cfg.show_colors = ShowColors { text: "#111111".into(), background: "#eeeeee".into(), accent: "#d01020".into() };
        cfg.graphics = TitleLook::ALL.iter().map(|&look| Graphic { look, ..Graphic::title(look.label(), "Maya", "Host") }).collect();
        cfg.graphics.push(Graphic { accent_color: "#00aa55".into(), use_show_colors: false, ..Graphic::title("Own", "Sam", "") });
        cfg.graphics.push(Graphic { use_show_colors: true, ..Graphic::default() });
        let back: Config = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!((&back.show_colors, &back.graphics), (&cfg.show_colors, &cfg.graphics));
        let drawn = back.colored_graphics();
        assert_eq!((drawn[1].text_color.as_str(), drawn[1].box_color.as_str(), drawn[1].accent_color.as_str()), ("#111111", "#eeeeee", "#d01020"));
        assert_eq!(drawn[4], cfg.graphics[4], "its own colours");
        assert_eq!(drawn[5], cfg.graphics[5], "a logo has no colours to follow");
    }

    /// Changed over to its own colours, a graphic looks the same until one
    /// is changed; colours it had before come back.
    #[test]
    fn its_own_colours_start_from_the_shows() {
        let show = ShowColors { text: "#111111".into(), background: "#eeeeee".into(), accent: "#d01020".into() };
        let mut g = Graphic::title("Title", "Maya", "Host");
        let before = g.colored(&show);
        g.start_own_colors(&show);
        assert_eq!(g, Graphic { use_show_colors: false, ..before });
        g.box_color = "#003366".into();
        g.use_show_colors = true;
        assert_eq!(g.colored(&show).box_color, "#eeeeee");
        g.start_own_colors(&show);
        assert_eq!(g.box_color, "#003366");
    }

    #[test]
    fn example_file_is_valid() {
        let text = include_str!("../cutaway.example.toml");
        let cfg: Config = toml::from_str(text).unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.sources.len(), 7);
        assert_eq!(cfg.sources[3].framed_from(), Some("Wide"));
        assert_eq!(cfg.sources[3].framing.follow, FramingFollow::Left);
        assert!(cfg.podcast.target_lufs < 0.0 && cfg.osc.port == 8791 && cfg.captions.transcript);
        assert_eq!(cfg.audio[1].processing.comp_ratio, 3.0);
        assert_eq!(cfg.graphics[1].kind, GraphicKind::Title);
        assert_eq!(cfg.auto_switch.rules.len(), 2);
        assert_eq!(cfg.midi.mappings.len(), 6);
        assert_eq!(cfg.transition.mode, TransitionMode::Mix);
        // 0.6's settings are read as written.
        assert_eq!(cfg.sources[1].look.lut_strength, 1.0);
        assert_eq!(cfg.sources[1].ptz.presets.len(), 1);
        assert_eq!(cfg.graphics[2].kind, GraphicKind::Ticker);
        assert!(cfg.graphics[3].follow && cfg.graphics[3].auto_secs == 6);
        assert!(cfg.graphics[3].use_show_colors && cfg.graphics[3].look == TitleLook::AccentBar && !cfg.show_colors.accent.is_empty());
        assert_eq!(cfg.sources[3].person, "Your Name");
        assert!(cfg.streaming.adaptive_bitrate && cfg.streaming.destinations[3].vertical);
        assert_eq!(cfg.vertical.layouts[0].mode, VerticalMode::Stack);
        assert_eq!(cfg.vertical.framing[0].zoom, 1.2);
        assert_eq!(cfg.upload.drive_files, DriveFiles::Program);
        assert_eq!(cfg.macros[0].commands.len(), 6);
        assert!(cfg.ui.check_updates && !cfg.mix.ducking && !cfg.guests.backup);
        for m in &cfg.macros {
            for c in &m.commands {
                assert!(crate::control::Action::parse(c).is_ok(), "{c}");
            }
        }
        // Every MIDI command in the example is one Cutaway understands.
        for m in &cfg.midi.mappings {
            assert!(crate::control::midi::Msg::parse(&m.message).is_some(), "{}", m.message);
            assert!(m.action.starts_with("fader:") || crate::control::Action::parse(&m.action).is_ok(), "{}", m.action);
        }
    }

    #[test]
    fn partial_file_uses_defaults() {
        let cfg: Config = toml::from_str("[[sources]]\nname = \"Wide\"\ndevice = \"#1\"\n").unwrap();
        assert_eq!(cfg.sources[0].width, 1920);
        assert_eq!(cfg.program.fps, 30);
        assert_eq!(cfg.output.container, Container::Mp4);
    }

    #[test]
    fn old_settings_still_load() {
        // Files from the GStreamer version: MKV and removed keys.
        let cfg: Config = toml::from_str("[output]\ncontainer = \"mkv\"\nmax_take_hours = 3.0\n[program]\ncompositor = \"auto\"\n").unwrap();
        assert_eq!(cfg.output.container, Container::Mp4);
    }

    /// Corner and border sizes used to be pixels of the show's own picture. A
    /// show from then looks as it did; the size on the slider is a 1080p one.
    #[test]
    fn frame_sizes_from_before_look_the_same() {
        let dir = temp_dir("frame-sizes");
        let path = dir.join("config.toml");
        for (w, h, border, now) in [(1920, 1080, 6.0, 6.0), (3840, 2160, 6.0, 3.0), (1280, 720, 6.0, 9.0), (1080, 1920, 6.0, 6.0)] {
            std::fs::write(&path, format!("[program]\nwidth = {w}\nheight = {h}\n[style]\ncorner_radius = 16.0\nborder_width = {border}\n")).unwrap();
            for c in [Config::load(&path).unwrap(), Config::load_import(&path).unwrap().0] {
                assert!(c.style.for_1080);
                assert!((c.style.border_width - now).abs() < 0.01, "{w}x{h}: {}", c.style.border_width);
                let k = FrameStyle::scale((w, h));
                assert!((c.style.border_width * k - border).abs() < 0.02 && (c.style.corner_radius * k - 16.0).abs() < 0.02);
            }
            let c = Config::load(&path).unwrap();
            c.save(&path).unwrap();
            assert_eq!(Config::load(&path).unwrap(), c, "only once");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// PTZ presets from before they had numbers are 1, 2, 3 as they're
    /// listed, and a file that never had one removed is saved as it was.
    #[test]
    fn presets_from_before_they_had_numbers_keep_their_places() {
        let old = "[[sources]]\nname = \"Cam\"\n[[sources.ptz.presets]]\nname = \"Desk\"\n[[sources.ptz.presets]]\nname = \"Door\"\n[[sources.ptz.presets]]\nname = \"Wide\"\n";
        let mut cfg: Config = toml::from_str(old).unwrap();
        let ptz = &mut cfg.sources[0].ptz;
        assert_eq!((0..3).map(|i| ptz.preset_number(i)).collect::<Vec<_>>(), [1, 2, 3]);
        assert!(!toml::to_string(ptz).unwrap().contains("number"));
        ptz.remove_preset(1);
        let again: PtzConfig = toml::from_str(&toml::to_string(ptz).unwrap()).unwrap();
        assert_eq!((again.preset_numbered(1), again.preset_numbered(2), again.preset_numbered(3)), (Some(0), None, Some(1)));
        assert_eq!(again.preset_names(), ["Desk", "", "Wide"]);
    }

    #[test]
    fn rejects_bad_channel_mapping() {
        let mut cfg = Config::default();
        cfg.audio.push(AudioConfig { channels: 2, program_left: 3, ..Default::default() });
        assert!(cfg.validate().is_err());
    }

    /// A file saved with a level that isn't a number (from before they were
    /// refused) plays at 0 dB again.
    #[test]
    fn a_saved_level_that_isnt_a_number_is_mended() {
        let path = std::env::temp_dir().join(format!("cutaway-nan-{}.toml", std::process::id()));
        std::fs::write(&path, "[[audio]]\nname = \"Room\"\ngain_db = nan\n[[audio]]\nname = \"Desk\"\ngain_db = -inf\n").unwrap();
        let levels = [Config::load(&path).unwrap(), Config::load_import(&path).unwrap().0].map(|c| c.audio.iter().map(|a| a.gain_db).collect::<Vec<_>>());
        let _ = std::fs::remove_file(&path);
        assert_eq!(levels, [[0.0, f64::NEG_INFINITY], [0.0, f64::NEG_INFINITY]]);
    }

    /// An odd width or height typed into a settings file doesn't keep Cutaway
    /// from starting: it's made even. Even ones are left as they are.
    #[test]
    fn an_odd_picture_size_in_a_file_is_made_even() {
        let path = std::env::temp_dir().join(format!("cutaway-odd-{}.toml", std::process::id()));
        std::fs::write(&path, "[program]\nwidth = 1921\nheight = 1081\n[streaming]\nwidth = 1279\nheight = 720\n[[sources]]\nname = \"Wide\"\nwidth = 3840\nheight = 2161\n").unwrap();
        for c in [Config::load(&path).unwrap(), Config::load_import(&path).unwrap().0] {
            assert_eq!((c.program.width, c.program.height), (1920, 1080));
            assert_eq!((c.streaming.width, c.streaming.height), (1278, 720));
            assert_eq!((c.sources[0].width, c.sources[0].height), (3840, 2160));
        }
        let _ = std::fs::remove_file(&path);
        let mut c = Config::default();
        c.program.width = 1921;
        assert_eq!(c.mend_sizes(), ["the program's size was 1921x1080: using 1920x1080, as picture sizes have to be even"]);
        assert!(c.mend_sizes().is_empty(), "said once, and even ones are left alone");
    }

    /// An input renamed: everything kept that picks it by name goes on
    /// picking the same one.
    #[test]
    fn a_renamed_input_keeps_its_places() {
        let mic = |name: &str, uid| AudioConfig { name: name.into(), uid, ..Default::default() };
        let mut old = Config::default();
        old.audio = vec![mic("Mic 5", 1), mic("Host", 2), mic("Room", 3)];
        old.mix.talkback_input = "mic 5".into();
        old.mix.monitor_source = "Mic 5".into();
        old.captions.source = "Mic 5".into();
        old.mix.outputs = vec![AudioOutput { minus: vec!["Host".into(), "Mic 5".into()], ..Default::default() }];
        old.auto_switch.rules = vec![AutoRule { input: "Mic 5".into(), ..Default::default() }, AutoRule { input: "Room".into(), ..Default::default() }];
        old.scenes = vec![Scene { name: "Wide".into(), audio_on: vec!["Mic 5".into()], audio_off: vec!["Host".into()], ..Default::default() }];
        let places = |c: &Config| {
            let (o, s) = (&c.mix.outputs[0], &c.scenes[0]);
            [&c.mix.talkback_input, &c.mix.monitor_source, &c.captions.source, &o.minus[0], &o.minus[1], &c.auto_switch.rules[0].input, &c.auto_switch.rules[1].input, &s.audio_on[0], &s.audio_off[0]].map(|n| n.to_string()).join(", ")
        };
        let mut new = old.clone();
        new.audio[0].name = "Producer".into();
        new.follow_inputs(&old);
        assert_eq!(places(&new), "Producer, Producer, Producer, Host, Producer, Producer, Room, Producer, Host");
        // And back again.
        let mut back = new.clone();
        back.audio[0].name = "Mic 5".into();
        back.follow_inputs(&new);
        assert_eq!(places(&back), "Mic 5, Mic 5, Mic 5, Host, Mic 5, Mic 5, Room, Mic 5, Host");
        // Two that swap names are followed together, not one after the other.
        let mut swapped = old.clone();
        (swapped.audio[0].name, swapped.audio[1].name) = ("Host".into(), "Mic 5".into());
        swapped.follow_inputs(&old);
        assert_eq!(places(&swapped), "Host, Host, Host, Mic 5, Host, Host, Room, Host, Mic 5");
        // What was picked in the same go already has the new names.
        let mut picked = old.clone();
        (picked.audio[0].name, picked.audio[1].name) = ("Host".into(), "Mic 5".into());
        picked.mix.talkback_input = "Host".into();
        picked.mix.outputs[0].minus = vec!["Host".into(), "Room".into()];
        picked.follow_inputs(&old);
        assert_eq!(picked.mix.talkback_input, "Host");
        // Removed, or nothing renamed: left as it is. The mixes aren't inputs.
        let mut gone = old.clone();
        gone.audio.remove(0);
        gone.follow_inputs(&old);
        assert_eq!(gone.mix.talkback_input, "mic 5");
        old.audio[1].name = "Program".into();
        old.mix.monitor_source = "program".into();
        old.captions.source = "recording".into();
        let mut new = old.clone();
        new.audio[1].name = "Desk".into();
        new.follow_inputs(&old);
        assert_eq!((new.mix.monitor_source.as_str(), new.captions.source.as_str()), ("program", "recording"));
        // Another show's settings (no identities in common) stay as saved.
        let mut show = old.clone();
        show.audio = vec![mic("Someone", 11), mic("Mic 5", 12)];
        show.follow_inputs(&old);
        assert_eq!(show.mix.talkback_input, "mic 5");
    }

    #[test]
    fn problems_say_where_they_are() {
        let mut cfg = Config::default();
        cfg.audio.push(AudioConfig { name: "Mic".into(), ..Default::default() });
        cfg.audio.push(AudioConfig { name: " mic ".into(), ..Default::default() });
        let p = cfg.check().unwrap_err();
        assert_eq!(p.at, ProblemAt::Audio(1));
        // Only Settings refuses it: a file like this still loads and runs.
        assert!(cfg.validate().is_ok());
        cfg.audio[1].name = "".into();
        assert!(cfg.check().unwrap_err().message.contains("needs a name"));
        cfg.audio[1].name = "Other".into();
        assert!(cfg.check().is_ok());
        cfg.sources.push(SourceConfig { name: "A".into(), device: "test".into(), ..Default::default() });
        cfg.sources.push(SourceConfig { name: "B".into(), device: "vptz:".into(), ..Default::default() });
        assert_eq!(cfg.check().unwrap_err().at, ProblemAt::Source(1));
        cfg.sources[1].device = "frame: ".into();
        assert_eq!(cfg.check().unwrap_err().at, ProblemAt::Source(1));
        cfg.sources[1].device = "vptz:A".into();
        assert!(cfg.check().is_ok());
    }

    #[test]
    fn audio_input_names_come_from_the_device() {
        assert_eq!(audio_input_name("Scarlett 2i2 USB"), "Scarlett 2i2 USB");
        assert_eq!(audio_input_name("Focusrite USB Audio Interface 18i20"), "Focusrite USB Audi");
        assert_eq!(audio_input_name("default"), "Mic");
        assert_eq!(audio_input_name("  "), "Mic");
    }

    #[test]
    fn stream_urls() {
        let yt = StreamDestination { key: "abcd-1234".into(), ..Default::default() };
        assert_eq!(yt.url(), "rtmps://a.rtmps.youtube.com:443/live2/abcd-1234");
        assert!(yt.problem().is_none());
        let srt = StreamDestination { service: Service::Srt, server: "srt://10.0.0.5:9000".into(), key: "show".into(), ..Default::default() };
        assert_eq!(srt.url(), "srt://10.0.0.5:9000?streamid=show");
        let fb = StreamDestination { service: Service::Facebook, server: "rtmp://live-api-s.facebook.com/rtmp".into(), key: "k".into(), ..Default::default() };
        assert!(fb.problem().is_some());
        let nokey = StreamDestination::default();
        assert!(nokey.problem().is_some());
        let inline = StreamDestination { service: Service::CustomRtmp, server: "rtmp://host/live/show".into(), ..Default::default() };
        assert!(inline.problem().is_none());
        assert_eq!(inline.url(), "rtmp://host/live/show");
        let pasted = StreamDestination { key: "rtmp://a.rtmp.youtube.com/live2/abcd-1234".into(), ..Default::default() };
        assert!(pasted.problem().unwrap().contains("whole address"));
        let spaced = StreamDestination { key: "abcd 1234".into(), ..Default::default() };
        assert!(spaced.problem().unwrap().contains("space"));
    }

    /// Inputs and Syrinscape buttons saved before one-sided mics and
    /// one-shots were noticed load as they were, and answering about a side
    /// doesn't reopen the input.
    /// Which inputs are only heard on other sides (that changes as they
    /// run), and which changed in a way that opens them again.
    #[test]
    fn only_a_change_of_sides_is_made_as_an_input_runs() {
        let mut now = Config::default();
        now.audio = (1..=3).map(|n| AudioConfig { name: format!("Mic {n}"), uid: n, ..Default::default() }).collect();
        assert_eq!(now.sides_changed(&now), []);
        let mut to = now.clone();
        (to.audio[1].program_left, to.audio[1].program_right) = (2, 2);
        // (The fader and voice processing don't open it again either.)
        to.audio[1].gain_db = -6.0;
        (to.audio[2].program_left, to.audio[2].channels) = (3, 4);
        assert_eq!(now.sides_changed(&to), [(1, 2, 2)], "the third gets more channels: it opens again");
        to.audio.remove(0);
        assert_eq!(now.sides_changed(&to), [(1, 2, 2)], "found by which input it is, not its number");
    }

    #[test]
    fn older_inputs_and_syrinscape_buttons_still_load() {
        let old: Config = toml::from_str("[[audio]]\nname = \"Host\"\ndevice = \"default\"\n[[syrinscape.buttons]]\nname = \"Thunder\"\nkind = \"element\"\nid = 7\n").unwrap();
        assert!(!old.audio[0].one_side_ok && !old.syrinscape.buttons[0].oneshot);
        assert_eq!((old.audio[0].program_left, old.audio[0].program_right), (1, 2));
        assert!(!toml::to_string(&old).unwrap().contains("one_side_ok"), "nothing new in the file until it's answered");
        let mut answered = old.clone();
        answered.audio[0].one_side_ok = true;
        assert!(!old.lineup_changed(&answered));
        let back: Config = toml::from_str(&toml::to_string(&answered).unwrap()).unwrap();
        assert!(back.audio[0].one_side_ok);
    }

    #[test]
    fn restart_detection() {
        let mut a = Config::default();
        a.audio.push(AudioConfig::default());
        let mut b = a.clone();
        b.audio[0].gain_db = -6.0;
        b.streaming.video_bitrate_kbps = 4500;
        b.output.container = Container::Mov;
        assert!(!a.needs_restart(&b), "gain/stream/output changes apply live");
        assert!(!a.lineup_changed(&b));
        b.program.fps = 60;
        assert!(a.needs_restart(&b));
    }

    #[test]
    fn sources_keep_who_they_are() {
        let mut a = Config::default();
        a.sources = vec![SourceConfig { name: "Wide".into(), ..Default::default() }, SourceConfig { name: "Host".into(), ..Default::default() }];
        a.audio.push(AudioConfig::default());
        a.assign_uids();
        let (wide, host, mic) = (a.sources[0].uid, a.sources[1].uid, a.audio[0].uid);
        assert!(wide != 0 && host != 0 && wide != host && mic != 0);
        // A copy keeps them (settings work on one); a duplicate gets its own.
        let mut b = a.clone();
        assert!(!a.lineup_changed(&b));
        b.sources.push(b.sources[0].clone());
        b.assign_uids();
        assert_eq!((b.sources[0].uid, b.sources[1].uid), (wide, host));
        assert!(b.sources[2].uid != wide && b.sources[2].uid != 0);
        assert!(a.lineup_changed(&b), "a source added");
        // Live changes don't reopen; a new device or a move does.
        let mut c = a.clone();
        c.sources[0].look.mirror = true;
        c.sources[0].record = false;
        c.audio[0].gain_db = -6.0;
        c.audio[0].record = false;
        assert!(!a.lineup_changed(&c));
        c.sources.swap(0, 1);
        assert!(a.lineup_changed(&c), "moved");
        let mut d = a.clone();
        d.sources[1].device = "test:ball".into();
        assert!(a.lineup_changed(&d));
        assert!(!a.needs_restart(&d), "sources change live now");
    }

    #[test]
    fn colors() {
        assert_eq!(parse_color("#10131a"), Some(0xff10131a));
        assert_eq!(parse_color("nope"), None);
    }

    fn show_for_edits() -> Config {
        let mut c = Config::default();
        c.sources = vec![
            SourceConfig { name: "Wide".into(), device: "test:bars".into(), ..Default::default() },
            SourceConfig { name: "Couch".into(), device: "test:gradient".into(), ..Default::default() },
        ];
        c.sources[1].ptz.presets = vec![PtzPreset { name: "Maya".into(), ..Default::default() }];
        c.audio = vec![
            AudioConfig { name: "Mic".into(), channels: 1, in_program: true, ..Default::default() },
            AudioConfig { name: "Guest".into(), channels: 1, in_program: true, ..Default::default() },
        ];
        c.graphics = vec![Graphic { name: "Lower third".into(), title: "Maya".into(), ..Default::default() }];
        c.assign_uids();
        c.scenes = c.effective_scenes();
        c
    }

    /// Nothing changed meanwhile: what comes back is the edit, exactly
    /// (sources' and inputs' identities included).
    #[test]
    fn edits_on_settings_nobody_else_changed_come_back_whole() {
        let live = show_for_edits();
        let mut edited = live.clone();
        edited.sources.swap(0, 1);
        edited.sources.push(SourceConfig { name: "Screen".into(), device: "test:smpte".into(), ..Default::default() });
        edited.audio.remove(0);
        edited.output.take_prefix = "Ep 3".into();
        edited.graphics[0].subtitle = "Host".into();
        assert_eq!(live.with_edits(&live, &edited), edited);
        assert_eq!(live.with_edits(&live, &live), live);
        // Through the field-by-field compare: everything else comes back
        // exactly as it went in.
        let mut moved = live.clone();
        moved.ui.clock_12h = !live.ui.clock_12h;
        let mut expected = edited.clone();
        expected.ui.clock_12h = moved.ui.clock_12h;
        assert_eq!(moved.with_edits(&live, &edited), expected);
    }

    /// Only a new show starts at the rate for the lights here (audit L4): one
    /// saved before keeps its own, also when its file leaves it out.
    #[test]
    fn only_a_new_show_starts_at_another_frame_rate() {
        let new = Config::new_show_at(25);
        assert_eq!((new.program.fps, new.streaming.fps), (25, 25));
        new.validate().unwrap();
        let back: Config = toml::from_str(&new.save_text().unwrap()).unwrap();
        assert_eq!((back.program.fps, back.streaming.fps), (25, 25));
        for old in ["", "[program]\nwidth = 1280\n[streaming]\nwidth = 1280\n", "[program]\nfps = 30\n[streaming]\nfps = 30\n"] {
            let old: Config = toml::from_str(old).unwrap();
            assert_eq!((old.program.fps, old.streaming.fps), (30, 30));
        }
        let old: Config = toml::from_str("[program]\nfps = 50\n").unwrap();
        assert_eq!(old.program.fps, 50);
    }

    /// A segment of the rundown keeps its identity through an edit made while
    /// something else changed, wherever it's moved to; a new one gets its own.
    #[test]
    fn rundown_segments_keep_their_identity_through_edits() {
        let mut live = show_for_edits();
        live.rundown.segments = ["Intro", "Ad break", "Ad break"].iter().map(|n| Segment { name: n.to_string(), ..Default::default() }).collect();
        live.assign_uids();
        let ids = |c: &Config| c.rundown.segments.iter().map(|s| s.uid).collect::<Vec<_>>();
        let was = ids(&live);
        assert!(was.iter().all(|u| *u != 0) && was[1] != was[2]);
        let mut edited = live.clone();
        edited.rundown.segments.swap(1, 2);
        edited.rundown.segments[0].name = "Welcome".into();
        edited.rundown.segments.push(Segment::default());
        // (Something else changed meanwhile, so it's merged field by field.)
        let mut now = live.clone();
        now.transition.preview_mode = !now.transition.preview_mode;
        let mut out = now.with_edits(&live, &edited);
        assert_eq!(ids(&out), [was[0], was[2], was[1], 0]);
        assert_eq!(out.rundown.segments[0].name, "Welcome");
        out.assign_uids();
        assert_eq!(ids(&out)[..3], [was[0], was[2], was[1]]);
        assert!(ids(&out)[3] != 0);
        // Never saved.
        assert!(!live.save_text().unwrap().contains("uid"));
    }

    /// Settings Apply keeps what was changed on the desk while Settings was
    /// open (numbers audit #1): levels, ON/OFF, the transition, Preview,
    /// headphones, the second screen, the clock, PTZ presets, titles.
    #[test]
    fn edits_keep_what_changed_meanwhile() {
        let base = show_for_edits();
        let mut live = base.clone();
        live.audio[0].gain_db = -12.5;
        live.audio[1].in_program = false;
        live.transition.mode = TransitionMode::Cut;
        live.transition.duration_ms = 900;
        live.transition.preview_mode = !base.transition.preview_mode;
        live.mix.monitor_volume_db = -6.0;
        live.display.output = DisplayOutput::Multiview;
        live.ui.clock_12h = !base.ui.clock_12h;
        live.ui.folded = vec!["Rundown".into()];
        live.sources[1].ptz.presets.push(PtzPreset { name: "Sam".into(), ..Default::default() });
        live.graphics[0].title = "Maya Lopez".into();
        // In Settings meanwhile: other things, some on the same items.
        let mut edited = base.clone();
        edited.audio[0].delay_ms = 40;
        edited.audio[1].name = "Sam".into();
        edited.sources[1].name = "Sofa".into();
        edited.graphics[0].subtitle = "Host".into();
        edited.output.take_prefix = "Ep 3".into();
        let now = live.with_edits(&base, &edited);
        // The desk's changes stay...
        assert_eq!(now.audio[0].gain_db, -12.5);
        assert!(!now.audio[1].in_program);
        assert_eq!((now.transition.mode, now.transition.duration_ms), (TransitionMode::Cut, 900));
        assert_eq!(now.transition.preview_mode, live.transition.preview_mode);
        assert_eq!(now.mix.monitor_volume_db, -6.0);
        assert_eq!(now.display.output, DisplayOutput::Multiview);
        assert_eq!(now.ui.clock_12h, live.ui.clock_12h);
        assert_eq!(now.ui.folded, live.ui.folded);
        assert_eq!(now.sources[1].ptz.presets.len(), 2);
        assert_eq!(now.graphics[0].title, "Maya Lopez");
        // ...and so do the edits.
        assert_eq!(now.audio[0].delay_ms, 40);
        assert_eq!(now.audio[1].name, "Sam");
        assert_eq!(now.sources[1].name, "Sofa");
        assert_eq!(now.graphics[0].subtitle, "Host");
        assert_eq!(now.output.take_prefix, "Ep 3");
        assert_eq!(now.sources.iter().map(|s| s.uid).collect::<Vec<_>>(), base.sources.iter().map(|s| s.uid).collect::<Vec<_>>());
        assert_eq!(now.audio.iter().map(|a| a.uid).collect::<Vec<_>>(), base.audio.iter().map(|a| a.uid).collect::<Vec<_>>());
        // Changed in both places: the edit wins.
        let mut edited = base.clone();
        edited.audio[0].gain_db = -3.0;
        assert_eq!(live.with_edits(&base, &edited).audio[0].gain_db, -3.0);
    }

    /// Sources and inputs are matched by who they are, so reordering or
    /// removing them in Settings doesn't move a change onto the wrong one.
    #[test]
    fn edits_find_sources_and_inputs_by_identity() {
        let base = show_for_edits();
        let mut live = base.clone();
        live.audio[1].gain_db = -20.0;
        live.sources[1].ptz.presets.clear();
        let mut edited = base.clone();
        edited.audio.swap(0, 1);
        edited.sources.reverse();
        edited.sources.push(SourceConfig { name: "Screen".into(), device: "test:smpte".into(), ..Default::default() });
        let now = live.with_edits(&base, &edited);
        assert_eq!(now.audio.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Guest", "Mic"]);
        assert_eq!((now.audio[0].gain_db, now.audio[1].gain_db), (-20.0, 0.0));
        assert_eq!(now.sources.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Couch", "Wide", "Screen"]);
        assert!(now.sources[0].ptz.presets.is_empty());
        assert_eq!(now.sources[2].uid, 0, "a new source gets its identity when applied");
        // Taken out in Settings: gone, whatever changed on it meanwhile.
        let mut edited = base.clone();
        edited.audio.remove(1);
        let now = live.with_edits(&base, &edited);
        assert_eq!(now.audio.len(), 1);
        assert_eq!(now.audio[0].name, "Mic");
    }
}

/// A button that runs a list of commands one after another; "wait:1.5"
/// pauses between them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Macro {
    pub name: String,
    pub color: String,
    pub commands: Vec<String>,
}

impl Default for Macro {
    fn default() -> Self {
        Macro { name: "Macro".into(), color: "#6a4fc9".into(), commands: Vec::new() }
    }
}

/// Instant replay: the last few seconds of the program again, on air.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ReplayConfig {
    /// How much to replay.
    pub seconds: f32,
    /// Slow motion speed (0.25–1).
    pub slow_speed: f32,
    /// Show "REPLAY" in a corner while it plays.
    pub label: bool,
    /// What the Replay button shows: "" for the program, a source's name
    /// (from its own recording), or "quad" for four at once.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub angle: String,
}

impl Default for ReplayConfig {
    fn default() -> Self {
        ReplayConfig { seconds: 8.0, slow_speed: 0.5, label: true, angle: String::new() }
    }
}

/// The teleprompter: a script scrolling for the presenters, on the second
/// screen or a tablet.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PrompterConfig {
    /// The script ("" with `use_rundown`: the rundown's segment notes).
    pub script: String,
    /// Use the rundown's segment names and notes as the script, and jump to
    /// each segment as the rundown moves on.
    pub use_rundown: bool,
    /// Reading speed, in words per minute.
    pub words_per_minute: f32,
    /// Text height as a fraction of the screen's height.
    pub text_size: f32,
    /// Flipped left to right, for prompter glass.
    pub mirror: bool,
    pub text_color: String,
    pub background: String,
}

impl Default for PrompterConfig {
    fn default() -> Self {
        PrompterConfig { script: String::new(), use_rundown: false, words_per_minute: 140.0, text_size: 0.075, mirror: false, text_color: "#ffffff".into(), background: "#000000".into() }
    }
}

/// Viewer comments from a live chat, picked and shown on screen.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CommentsConfig {
    /// A Twitch channel to read the chat of ("" = none).
    pub twitch_channel: String,
    /// A YouTube live stream (its address or video ID; "" = none).
    pub youtube: String,
    /// A YouTube Data API key (free, from Google Cloud) to read its chat.
    pub youtube_api_key: String,
    /// Where the comment goes, as fractions of the picture.
    pub x: f32,
    #[serde(default = "comment_top")]
    pub y: f32,
    /// `y` is the comment's lower edge: a longer one grows upwards, and
    /// they stay above other graphics. Off in shows saved before there was
    /// a choice, whose comments stay where they are (`y` is the top).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub y_is_bottom: bool,
    pub width: f32,
    pub text_color: String,
    pub box_color: String,
    pub box_opacity: f32,
    pub fade_ms: u32,
    /// Hide a comment after this long (0 = until hidden).
    pub hide_after_s: u32,
}

/// (Where comments went before `y_is_bottom`, for a show that doesn't say.)
fn comment_top() -> f32 {
    0.62
}

impl Default for CommentsConfig {
    fn default() -> Self {
        CommentsConfig {
            twitch_channel: String::new(),
            youtube: String::new(),
            youtube_api_key: String::new(),
            x: 0.05,
            // (Just above a name title.)
            y: 0.74,
            y_is_bottom: true,
            width: 0.42,
            text_color: "#ffffff".into(),
            box_color: "#1b1f2a".into(),
            box_opacity: 0.9,
            fade_ms: 300,
            hide_after_s: 0,
        }
    }
}

impl CommentsConfig {
    pub fn enabled(&self) -> bool {
        !self.twitch_channel.trim().is_empty() || (!self.youtube.trim().is_empty() && !self.youtube_api_key.trim().is_empty())
    }
}

/// NDI output: the program, and optionally each source, as NDI sources on
/// the network (for other computers, OBS, vMix, recorders, monitors).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct NdiOutConfig {
    /// Send the program (with the recording mix).
    pub program: bool,
    /// Its name on the network (NDI adds the computer's name).
    pub name: String,
    /// Send every source too, as "<name> - <source>".
    pub sources: bool,
}

impl Default for NdiOutConfig {
    fn default() -> Self {
        NdiOutConfig { program: false, name: "Cutaway".into(), sources: false }
    }
}

/// A vertical (9:16) version of the show, made alongside the program from
/// the same sources: each scene has a tall layout of its own (worked out
/// from the scene, or chosen), and each source a framing (which part of
/// its picture fills a tall frame). Recorded into the take and/or streamed
/// to destinations marked vertical.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct VerticalConfig {
    pub enabled: bool,
    pub width: u32,
    pub height: u32,
    /// Record it in the recording ("Program_Vertical").
    pub record: bool,
    /// The program's graphics (titles, logos), across its width, low down.
    pub graphics: bool,
    /// Scenes' tall layouts by scene name (a scene not listed is automatic).
    pub layouts: Vec<VerticalLayout>,
    /// Sources' framing by source name (not listed: the middle).
    pub framing: Vec<VerticalFraming>,
}

impl Default for VerticalConfig {
    fn default() -> Self {
        VerticalConfig { enabled: false, width: 1080, height: 1920, record: true, graphics: true, layouts: Vec::new(), framing: Vec::new() }
    }
}

impl VerticalConfig {
    /// The tall picture size (even numbers, taller than wide).
    pub fn size(&self) -> (u32, u32) {
        let w = self.width.clamp(270, 2160) & !1;
        let h = self.height.clamp(480, 3840) & !1;
        (w, h.max(w))
    }

    pub fn layout_of(&self, scene: &str) -> VerticalLayout {
        self.layouts.iter().find(|l| l.scene.eq_ignore_ascii_case(scene)).cloned().unwrap_or_else(|| VerticalLayout { scene: scene.to_string(), ..Default::default() })
    }

    pub fn framing_of(&self, source: &str) -> VerticalFraming {
        self.framing.iter().find(|f| f.source.eq_ignore_ascii_case(source)).cloned().unwrap_or_else(|| VerticalFraming { source: source.to_string(), ..Default::default() })
    }
}

/// How a scene is laid out in the tall picture.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum VerticalMode {
    /// Worked out from the scene: a full-screen source fills it, picture in
    /// picture keeps its inset (top right), anything else is stacked.
    #[default]
    Auto,
    /// The scene's sources one above another.
    Stack,
    /// One source fills it.
    One,
}

impl VerticalMode {
    pub const ALL: [VerticalMode; 3] = [VerticalMode::Auto, VerticalMode::Stack, VerticalMode::One];

    pub fn label(self) -> &'static str {
        match self {
            VerticalMode::Auto => "Automatic",
            VerticalMode::Stack => "Stacked",
            VerticalMode::One => "One source",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(default)]
pub struct VerticalLayout {
    pub scene: String,
    pub mode: VerticalMode,
    /// For "one": which source (by name).
    pub source: String,
}

/// Which part of a source's picture fills a tall frame.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct VerticalFraming {
    pub source: String,
    /// Where the window sits across the picture (0 = left edge, 1 = right).
    pub x: f32,
    /// And up and down (0 = top).
    pub y: f32,
    /// 1 = as much as fits; more is closer.
    pub zoom: f32,
}

impl Default for VerticalFraming {
    fn default() -> Self {
        VerticalFraming { source: String::new(), x: 0.5, y: 0.5, zoom: 1.0 }
    }
}

/// Uploading takes to YouTube and Google Drive after the show, with your
/// own Google OAuth client (a "Desktop app" client from Google Cloud).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct UploadConfig {
    pub client_id: String,
    pub client_secret: String,
    /// Kept after signing in (treat the settings file as private).
    pub refresh_token: String,
    /// Who's signed in (shown only).
    pub account: String,
    /// What signing in allowed: "youtube", "drive".
    pub granted: Vec<String>,
    /// The program to YouTube.
    pub youtube: bool,
    pub youtube_privacy: YoutubePrivacy,
    /// "" = the show's name and the date.
    pub youtube_title: String,
    pub youtube_description: String,
    /// Markers as YouTube chapters (in the description).
    pub youtube_chapters: bool,
    /// Files to Google Drive.
    pub drive: bool,
    /// The Drive folder takes go in (one folder per take inside it).
    pub drive_folder: String,
    pub drive_files: DriveFiles,
    /// Start as soon as each take is saved (otherwise there's an Upload
    /// button for it).
    pub automatic: bool,
}

impl Default for UploadConfig {
    fn default() -> Self {
        UploadConfig {
            client_id: String::new(),
            client_secret: String::new(),
            refresh_token: String::new(),
            account: String::new(),
            granted: Vec::new(),
            youtube: false,
            youtube_privacy: YoutubePrivacy::Private,
            youtube_title: String::new(),
            youtube_description: String::new(),
            youtube_chapters: true,
            drive: false,
            drive_folder: "Cutaway".into(),
            drive_files: DriveFiles::Program,
            automatic: false,
        }
    }
}

impl UploadConfig {
    pub fn signed_in(&self) -> bool {
        !self.refresh_token.trim().is_empty()
    }

    /// Something to upload to, and signed in for it.
    pub fn ready(&self) -> bool {
        self.signed_in() && ((self.youtube && self.granted.iter().any(|g| g == "youtube")) || (self.drive && self.granted.iter().any(|g| g == "drive")))
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum YoutubePrivacy {
    #[default]
    Private,
    Unlisted,
    Public,
}

impl YoutubePrivacy {
    pub const ALL: [YoutubePrivacy; 3] = [YoutubePrivacy::Private, YoutubePrivacy::Unlisted, YoutubePrivacy::Public];

    pub fn api(self) -> &'static str {
        match self {
            YoutubePrivacy::Private => "private",
            YoutubePrivacy::Unlisted => "unlisted",
            YoutubePrivacy::Public => "public",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            YoutubePrivacy::Private => "Private",
            YoutubePrivacy::Unlisted => "Unlisted",
            YoutubePrivacy::Public => "Public",
        }
    }
}

/// What goes to Google Drive.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum DriveFiles {
    /// The program file.
    #[default]
    Program,
    /// The program, the vertical version and the mix (WAV), and the podcast.
    ProgramAndMix,
    /// Everything in the take's folder.
    Everything,
}

impl DriveFiles {
    pub const ALL: [DriveFiles; 3] = [DriveFiles::Program, DriveFiles::ProgramAndMix, DriveFiles::Everything];

    pub fn label(self) -> &'static str {
        match self {
            DriveFiles::Program => "the program",
            DriveFiles::ProgramAndMix => "the program, the vertical version and the mix",
            DriveFiles::Everything => "the whole recording (every file)",
        }
    }
}

#[cfg(test)]
mod closeup_size_tests {
    use super::*;

    /// A close-up set far bigger than the part of the camera it shows is
    /// noticed (a 4K file of a third of a 1080p camera); one sized to it isn't.
    #[test]
    fn notices_an_oversized_close_up() {
        let wide = SourceConfig { name: "Cam left".into(), width: 1920, height: 1080, ..Default::default() };
        let preset = |zoom| PtzConfig { presets: vec![PtzPreset { name: "left".into(), x: 0.25, y: 0.5, zoom, number: 0 }], ..Default::default() };
        let close = |w, h, zoom| SourceConfig { name: "Cam left 3".into(), device: "vptz:Cam left".into(), width: w, height: h, ptz: preset(zoom), ..Default::default() };
        let all = |c: &SourceConfig| vec![wide.clone(), c.clone()];
        let big = close(3840, 2160, 2.0);
        assert_eq!(big.oversized(&all(&big)), Some(((3840, 2160), (960, 540))));
        assert!(oversized_note("Cam left 3", (3840, 2160), (960, 540)).contains("3840×2160 but holds only about 960×540"));
        let right = close(960, 540, 2.0);
        assert_eq!(right.oversized(&all(&right)), None);
        // A little over (rounding, a 16:9 box) is fine.
        let near = close(1280, 720, 2.0);
        assert_eq!(near.oversized(&all(&near)), None);
        assert_eq!(wide.oversized(&[wide.clone()]), None, "not a close-up");
    }

    /// "Save as a crop" counts only for a close-up you aim, cut from a
    /// camera that records its own file; otherwise it gets a file as before.
    #[test]
    fn close_ups_saved_as_crops() {
        let wide = SourceConfig { name: "Cam 1".into(), width: 3840, height: 2160, ..Default::default() };
        let close = SourceConfig { name: "Cam 1 left".into(), device: "vptz:cam 1".into(), width: 1920, height: 1080, save_as_crop: true, ..Default::default() };
        let all = vec![wide.clone(), close.clone()];
        assert_eq!(close.recorded_as_crop_of(&all).map(|w| w.name.as_str()), Some("Cam 1"));
        assert!(!close.records_own_file(&all) && wide.records_own_file(&all));
        // Off by default, and saved only when on.
        assert!(!SourceConfig::default().save_as_crop);
        assert!(!toml::to_string(&wide).unwrap().contains("save_as_crop"));
        assert!(toml::to_string(&close).unwrap().contains("save_as_crop = true"));
        // The wide camera isn't recorded: the close-up gets its own file.
        let unrecorded = vec![SourceConfig { record: false, ..wide.clone() }, close.clone()];
        assert!(close.recorded_as_crop_of(&unrecorded).is_none() && close.records_own_file(&unrecorded));
        // Not recorded at all; and an auto-framed close-up never is a crop.
        let off = SourceConfig { record: false, ..close.clone() };
        assert!(off.recorded_as_crop_of(&all).is_none() && !off.records_own_file(&all));
        let framed = SourceConfig { device: "frame:Cam 1".into(), ..close.clone() };
        assert!(framed.recorded_as_crop_of(&[wide.clone(), framed.clone()]).is_none());
    }

    /// A show saved before comments and captions kept clear of other
    /// graphics has them where they were; a new one has them move, and says
    /// so in its file.
    #[test]
    fn saved_shows_keep_their_comments_and_captions_where_they_are() {
        let old: Config = toml::from_str("[comments]\ntwitch_channel = \"us\"\nx = 0.05\ny = 0.62\nwidth = 0.42\n[captions]\nenabled = true\nplace = \"bottom\"\n[[graphics]]\nname = \"Ticker\"\nkind = \"ticker\"\nx = 0.0\ny = 0.92\nwidth = 1.0\n").unwrap();
        assert!(!old.comments.y_is_bottom && old.comments.y == 0.62 && !old.captions.keep_clear && old.graphics[0].y == 0.92);
        let bare: Config = toml::from_str("[comments]\ntwitch_channel = \"us\"\n").unwrap();
        assert!(!bare.comments.y_is_bottom && bare.comments.y == 0.62);
        // Saved again, still so.
        let again: Config = toml::from_str(&toml::to_string(&old).unwrap()).unwrap();
        assert_eq!((again.comments, again.captions), (old.comments, old.captions));
        let new = Config::default();
        assert!(new.comments.y_is_bottom && new.captions.keep_clear);
        let again: Config = toml::from_str(&toml::to_string(&new).unwrap()).unwrap();
        assert_eq!((again.comments, again.captions), (new.comments, new.captions));
    }
}
