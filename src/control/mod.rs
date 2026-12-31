//! Remote control: every button on the desk as a short text command, so
//! MIDI controllers, the phone/tablet remote, Stream Deck (via its website
//! or HTTP plugins), Bitfocus Companion and scripts can all drive Cutaway.
//!
//! Commands (case-insensitive; numbers count from 1):
//!
//! ```text
//! scene:3  scene:Host        take a scene (with the current transition)
//! cut:3                      take a scene with a cut
//! preview:3                  put a scene in preview      take / cut   preview to program
//! press:3                    as the desk's scene button: preview with Preview on, else take
//! preview:on  preview:off  preview:toggle   Preview mode on or off
//! scene:#3                   (#: always the third button, even if a scene is called "3")
//! back                       back to the scene on air before this one
//! transition:mix             cut, mix, wipe, push or dip
//! record  record:on  record:off       live  live:on  live:off
//! marker  marker:Big moment
//! auto  auto:on  auto:off    automatic switching
//! graphic:Logo  graphic:2:on  graphic:2:off
//! mute:Mic  unmute:Mic  audio:Mic (toggle)   gain:Mic:-6
//! media:Clips:play / pause / toggle / restart / next / previous
//! source:2                   source 2 full screen (to preview in preview mode)
//! preview-source:2           source 2 full screen in preview, whatever the mode
//! captions  captions:on  captions:off   live captions on screen
//! pad:1  pad:Applause        a sound pad (press: plays, or stops if playing)
//! pad:1:play / stop / release           pads:stop    every pad
//! talkback  talkback:on  talkback:off   the producer's mic to presenters
//! syrinscape:2  syrinscape:Tavern       a Syrinscape button (by number or name)
//! syrinscape:mood:19  syrinscape:element:1541818  syrinscape:stop  syrinscape:volume:0.8
//! clip  clip:30              save the last 30 seconds of the recording as a clip
//! timer:Countdown:start / pause / toggle / reset / stop    a clock graphic's timer
//! rundown:next  rundown:previous  rundown:start  rundown:stop  rundown:3  rundown:Interview
//! ftb  ftb:on  ftb:off       fade to black (and back)
//! ptz:Cam 2:preset:3  ptz:Cam 2:preset:Wide  ptz:Cam 2:store:3  ptz:Cam 2:home
//! ptz:Cam 2:left / right / up / down / in / out (:0.5 = half speed)  ptz:Cam 2:stop
//! replay  replay:8  replay:8:slow  replay:stop      the last seconds again
//! macro:Intro  macro:2       run a macro          wait:1.5   (in macros and cues)
//! prompter:play / pause / toggle / faster / slower / top / back / forward
//! comment:next  comment:hide  comment:toggle        viewer comments on screen
//! precheck:start  precheck:cancel   answer the pre-show check open on the desk
//! vcam  vcam:on  vcam:off    the virtual camera (the program as a camera in Zoom, Teams…)
//! screen  screen:on  screen:off        the second screen
//! ```

pub mod keys;
pub mod midi;
pub mod osc;
pub mod profiles;
pub mod remote;
pub mod rundown;
pub mod shortcuts;
pub mod state;
pub mod syrinscape;
pub mod ws;

use crate::config::{Config, TransitionMode};
use crossbeam_channel::Sender;

#[derive(Clone, Debug, PartialEq)]
pub enum Toggle {
    On,
    Off,
    Toggle,
}

/// A scene, source, graphic or input: by number (from 1) or by name.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A number: a position, unless something is named that number.
    Index(usize),
    Name(String),
    /// `#3`: always the position, whatever the names. The phone remote and
    /// the Stream Deck send these, since their buttons mean a place.
    Place(usize),
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Target::Index(i) | Target::Place(i) => write!(f, "{}", i + 1),
            Target::Name(n) => write!(f, "{n}"),
        }
    }
}

impl Target {
    pub fn parse(s: &str) -> Target {
        let s = s.trim();
        if let Some(n) = s.strip_prefix('#').and_then(|n| n.trim().parse::<usize>().ok()).filter(|&n| n >= 1) {
            return Target::Place(n - 1);
        }
        match s.parse::<usize>() {
            Ok(n) if n >= 1 => Target::Index(n - 1),
            _ => Target::Name(s.to_string()),
        }
    }

    /// Position in a list of names. A number is a position, unless
    /// something is named that number ("scene:2" with a scene called "2").
    pub fn find(&self, names: &[String]) -> Option<usize> {
        match self {
            Target::Index(i) => names.iter().position(|x| x.trim() == (i + 1).to_string()).or((*i < names.len()).then_some(*i)),
            Target::Name(n) => names.iter().position(|x| x.eq_ignore_ascii_case(n)),
            Target::Place(i) => (*i < names.len()).then_some(*i),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum MediaCmd {
    Play,
    Pause,
    Toggle,
    Restart,
    Next,
    Previous,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PadCmd {
    /// Like pressing the pad: plays, or stops it if it's playing.
    Press,
    /// Let go (hold pads stop).
    Release,
    Play,
    Stop,
}

impl PadCmd {
    /// The word after a pad's name or number (None: it isn't a command).
    fn parse(word: &str) -> Option<PadCmd> {
        Some(match word.trim().to_lowercase().as_str() {
            "play" | "start" => PadCmd::Play,
            "stop" => PadCmd::Stop,
            "release" | "up" => PadCmd::Release,
            "press" | "toggle" | "down" => PadCmd::Press,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TimerCmd {
    Start,
    Pause,
    Toggle,
    /// Back to the start.
    Reset,
    /// Pause and go back to the start.
    Stop,
}

/// Moving a PTZ camera (real or virtual).
#[derive(Clone, Debug, PartialEq)]
pub enum PtzCmd {
    /// Move at these speeds (-1..1: right and up are positive) until Stop.
    Drive { pan: f32, tilt: f32 },
    /// Zoom at this speed (-1 out .. 1 in) until Stop.
    Zoom(f32),
    Stop,
    Home,
    Recall(Target),
    Store(Target),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReplayCmd {
    /// Play the last `seconds` (None: as set), in slow motion or not, from
    /// the program or a camera (None: as set).
    Play { seconds: Option<f32>, slow: bool, angle: Option<ReplayAngle> },
    Stop,
}

/// What a replay shows.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum ReplayAngle {
    /// The program, as it went out.
    #[default]
    Program,
    /// One source, from its own recording.
    Source(Target),
    /// Up to four sources at once, in a grid.
    Quad,
}

impl ReplayAngle {
    /// From settings or a command word: "" or "program", "quad", or a source.
    pub fn parse(s: &str) -> ReplayAngle {
        match s.trim().to_lowercase().as_str() {
            "" | "program" | "pgm" => ReplayAngle::Program,
            "quad" | "all" | "angles" | "every angle" | "grid" => ReplayAngle::Quad,
            _ => ReplayAngle::Source(Target::Name(s.trim().to_string())),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PrompterCmd {
    Play,
    Pause,
    Toggle,
    Faster,
    Slower,
    /// Back to the start.
    Top,
    /// A screenful back / forward.
    Back,
    Forward,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CommentCmd {
    /// Show the next comment waiting (oldest first).
    Next,
    Hide,
    /// Hide the one showing, or show the next.
    Toggle,
    /// Show this one (its id from the state's `comments.recent`).
    Show(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Scene(Target),
    CutTo(Target),
    Preview(Target),
    /// As the desk's scene button: to preview with Preview on, else on air.
    Press(Target),
    /// Preview mode on or off.
    PreviewMode(Toggle),
    /// Preview to program with the transition.
    Take,
    /// Preview to program, instantly.
    Cut,
    /// Back to the scene on air before this one.
    Back,
    Transition(TransitionMode),
    Record(Toggle),
    Live(Toggle),
    Marker(Option<String>),
    Auto(Toggle),
    Graphic(Target, Toggle),
    /// Start or stop graphics taking turns.
    Rotation(Target, Toggle),
    Audio(Target, Toggle),
    /// Input level in dB (MIDI faders).
    Gain(Target, f64),
    Media(Target, MediaCmd),
    /// A source full screen: straight on air (to preview with Preview on),
    /// like Shift+clicking its tile on the desk.
    Source(Target),
    /// A source full screen in preview, whether Preview is on or not (a
    /// Stream Deck Guest key set to preview).
    PreviewSource(Target),
    /// Live captions on screen.
    Captions(Toggle),
    Pad(Target, PadCmd),
    /// Stop every pad.
    PadsStop,
    /// The producer's mic in the presenters' (and guests') ears.
    Talkback(Toggle),
    Syrinscape(syrinscape::SyrinCmd),
    /// Save the last N seconds (None: as set) as a clip.
    Clip(Option<u32>),
    /// A clock graphic's countdown or stopwatch.
    Timer(Target, TimerCmd),
    Rundown(rundown::RundownCmd),
    /// Fade the program to black and back.
    Ftb(Toggle),
    Ptz(Target, PtzCmd),
    Replay(ReplayCmd),
    Macro(Target),
    /// Pause a macro or a list of cues (seconds).
    Wait(f32),
    Prompter(PrompterCmd),
    Comment(CommentCmd),
    /// Answer the pre-show check open on the desk: true starts (anyway),
    /// false cancels.
    Precheck(bool),
    /// The virtual camera: the program as a camera in other apps.
    VirtualCamera(Toggle),
    /// The second screen (program, multiview or prompter on another screen).
    SecondScreen(Toggle),
}

/// A fader position (0..1) as a level: 0 is silence (-60 dB), 0.79 is
/// 0 dB, the top is +12 dB.
pub fn fader_db(position: f64) -> f64 {
    let v = position.clamp(0.0, 1.0) * 127.0;
    if v < 0.5 {
        -60.0
    } else if v <= 100.0 {
        -40.0 + 40.0 * v / 100.0
    } else {
        12.0 * (v - 100.0) / 27.0
    }
}

fn toggle(s: Option<&str>) -> Result<Toggle, String> {
    match s.map(|s| s.trim().to_lowercase()).as_deref() {
        None | Some("") | Some("toggle") => Ok(Toggle::Toggle),
        Some("on") | Some("start") | Some("1") | Some("true") => Ok(Toggle::On),
        Some("off") | Some("stop") | Some("0") | Some("false") => Ok(Toggle::Off),
        Some(o) => Err(format!("\"{o}\" should be on, off or toggle")),
    }
}

impl Action {
    pub fn parse(s: &str) -> Result<Action, String> {
        let s = s.trim();
        let (verb, rest) = s.split_once(':').map(|(a, b)| (a, Some(b))).unwrap_or((s, None));
        let verb = verb.trim().to_lowercase();
        fn need<'a>(r: Option<&'a str>, verb: &str) -> Result<&'a str, String> {
            r.filter(|x| !x.trim().is_empty()).ok_or_else(|| format!("\"{verb}\" needs something after the colon"))
        }
        Ok(match verb.as_str() {
            "scene" | "take" if rest.is_some() => Action::Scene(Target::parse(need(rest, &verb)?)),
            "take" => Action::Take,
            "back" | "last" => Action::Back,
            "cut" if rest.is_some() => Action::CutTo(Target::parse(need(rest, &verb)?)),
            "cut" => Action::Cut,
            "preview" | "pvw" => {
                let r = need(rest, &verb)?;
                // (Words, not 1 and 0: preview:1 is the first scene.)
                match r.trim().to_lowercase().as_str() {
                    "on" => Action::PreviewMode(Toggle::On),
                    "off" => Action::PreviewMode(Toggle::Off),
                    "toggle" => Action::PreviewMode(Toggle::Toggle),
                    _ => Action::Preview(Target::parse(r)),
                }
            }
            "press" | "button" => Action::Press(Target::parse(need(rest, &verb)?)),
            "transition" => {
                let m = need(rest, &verb)?.trim().to_lowercase();
                Action::Transition(TransitionMode::ALL.into_iter().find(|t| t.name() == m).ok_or_else(|| format!("unknown transition \"{m}\""))?)
            }
            "record" | "rec" => Action::Record(toggle(rest)?),
            "live" | "stream" => Action::Live(toggle(rest)?),
            "marker" | "mark" => Action::Marker(rest.map(|r| r.trim().to_string()).filter(|r| !r.is_empty())),
            "auto" | "autoswitch" => Action::Auto(toggle(rest)?),
            "graphic" | "gfx" | "overlay" => {
                let r = need(rest, &verb)?;
                let (target, t) = match r.rsplit_once(':') {
                    Some((a, b)) if toggle(Some(b)).is_ok() => (a, Some(b)),
                    _ => (r, None),
                };
                Action::Graphic(Target::parse(target), toggle(t)?)
            }
            "rotation" | "rotate" | "sponsors" => {
                let r = need(rest, &verb)?;
                let (target, t) = match r.rsplit_once(':') {
                    Some((a, b)) if toggle(Some(b)).is_ok() => (a, Some(b)),
                    _ => (r, None),
                };
                Action::Rotation(Target::parse(target), toggle(t)?)
            }
            "mute" => Action::Audio(Target::parse(need(rest, &verb)?), Toggle::Off),
            "unmute" => Action::Audio(Target::parse(need(rest, &verb)?), Toggle::On),
            "audio" | "input" => {
                let r = need(rest, &verb)?;
                let (target, t) = match r.rsplit_once(':') {
                    Some((a, b)) if toggle(Some(b)).is_ok() => (a, Some(b)),
                    _ => (r, None),
                };
                Action::Audio(Target::parse(target), toggle(t)?)
            }
            "gain" | "fader" => {
                let r = need(rest, &verb)?;
                let (target, db) = r.rsplit_once(':').ok_or("gain needs an input and a level, e.g. gain:Mic:-6")?;
                let db: f64 = db.trim().trim_end_matches("dB").trim().parse().ok().filter(|v: &f64| !v.is_nan()).ok_or_else(|| format!("\"{db}\" isn't a level in dB"))?;
                Action::Gain(Target::parse(target), db.clamp(-60.0, 12.0))
            }
            "media" | "player" => {
                let r = need(rest, &verb)?;
                let (target, cmd) = r.rsplit_once(':').ok_or("media needs a source and a command, e.g. media:Clips:play")?;
                let cmd = match cmd.trim().to_lowercase().as_str() {
                    "play" => MediaCmd::Play,
                    "pause" => MediaCmd::Pause,
                    "toggle" | "playpause" => MediaCmd::Toggle,
                    "restart" | "start" => MediaCmd::Restart,
                    "next" => MediaCmd::Next,
                    "previous" | "prev" => MediaCmd::Previous,
                    other => return Err(format!("unknown media command \"{other}\"")),
                };
                Action::Media(Target::parse(target), cmd)
            }
            "source" | "camera" => Action::Source(Target::parse(need(rest, &verb)?)),
            "preview-source" | "previewsource" => Action::PreviewSource(Target::parse(need(rest, &verb)?)),
            "captions" | "cc" | "subtitles" => Action::Captions(toggle(rest)?),
            "pad" | "sound" => {
                let r = need(rest, &verb)?;
                let (target, cmd) = r.rsplit_once(':').and_then(|(a, b)| Some((a, PadCmd::parse(b)?))).unwrap_or((r, PadCmd::Press));
                if target.trim().eq_ignore_ascii_case("all") && cmd == PadCmd::Stop {
                    Action::PadsStop
                } else {
                    Action::Pad(Target::parse(target), cmd)
                }
            }
            "pads" if rest.is_some_and(|r| r.trim().eq_ignore_ascii_case("stop")) => Action::PadsStop,
            "talkback" | "tb" => Action::Talkback(toggle(rest)?),
            "syrinscape" | "syrin" => Action::Syrinscape(syrinscape::SyrinCmd::parse(need(rest, &verb)?)?),
            "clip" => match rest.map(str::trim).filter(|r| !r.is_empty()) {
                None => Action::Clip(None),
                Some(r) => Action::Clip(Some(r.trim_end_matches('s').trim().parse::<u32>().map_err(|_| format!("\"{r}\" isn't a number of seconds"))?.clamp(1, 600))),
            },
            "timer" | "countdown" | "stopwatch" => {
                let r = need(rest, &verb)?;
                let (target, cmd) = match r.rsplit_once(':') {
                    Some((a, b)) => match b.trim().to_lowercase().as_str() {
                        "start" | "go" | "play" => (a, TimerCmd::Start),
                        "pause" | "hold" => (a, TimerCmd::Pause),
                        "toggle" => (a, TimerCmd::Toggle),
                        "reset" | "restart" => (a, TimerCmd::Reset),
                        "stop" => (a, TimerCmd::Stop),
                        other => return Err(format!("unknown timer command \"{other}\" (start, pause, toggle, reset or stop)")),
                    },
                    None => (r, TimerCmd::Toggle),
                };
                Action::Timer(Target::parse(target), cmd)
            }
            "rundown" | "segment" => Action::Rundown(rundown::RundownCmd::parse(rest.unwrap_or("next"))),
            "ftb" | "black" | "fadetoblack" => Action::Ftb(toggle(rest)?),
            "ptz" => {
                let r = need(rest, &verb)?;
                let parts: Vec<&str> = r.split(':').map(str::trim).collect();
                let num = |s: Option<&&str>| -> Result<f32, String> {
                    match s {
                        None => Ok(1.0),
                        Some(v) => v.parse::<f32>().ok().filter(|x| !x.is_nan()).map(|x| x.clamp(0.05, 1.0)).ok_or_else(|| format!("\"{v}\" isn't a speed (0.1 to 1)")),
                    }
                };
                // The camera can have colons in its name: find the command word.
                let words = ["preset", "recall", "store", "save", "home", "left", "right", "up", "down", "in", "out", "zoomin", "zoomout", "stop"];
                let k = parts.iter().position(|p| words.contains(&p.to_lowercase().as_str())).filter(|&k| k > 0).ok_or("ptz needs a camera and a move, e.g. ptz:Cam 2:preset:1")?;
                let cam = Target::parse(&parts[..k].join(":"));
                let arg = parts.get(k + 1);
                let cmd = match parts[k].to_lowercase().as_str() {
                    "preset" | "recall" => PtzCmd::Recall(Target::parse(arg.ok_or("which preset?")?)),
                    "store" | "save" => PtzCmd::Store(Target::parse(arg.ok_or("which preset?")?)),
                    "home" => PtzCmd::Home,
                    "left" => PtzCmd::Drive { pan: -num(arg)?, tilt: 0.0 },
                    "right" => PtzCmd::Drive { pan: num(arg)?, tilt: 0.0 },
                    "up" => PtzCmd::Drive { pan: 0.0, tilt: num(arg)? },
                    "down" => PtzCmd::Drive { pan: 0.0, tilt: -num(arg)? },
                    "in" | "zoomin" => PtzCmd::Zoom(num(arg)?),
                    "out" | "zoomout" => PtzCmd::Zoom(-num(arg)?),
                    _ => PtzCmd::Stop,
                };
                Action::Ptz(cam, cmd)
            }
            "replay" => {
                let mut seconds = None;
                let mut slow = false;
                let mut angle = None;
                for part in rest.unwrap_or("").split(':').map(str::trim).filter(|p| !p.is_empty()) {
                    let p = part.to_lowercase();
                    match p.as_str() {
                        "stop" | "off" | "end" => return Ok(Action::Replay(ReplayCmd::Stop)),
                        "slow" | "slowmo" | "slow-mo" => slow = true,
                        "play" | "normal" => {}
                        n => match n.trim_end_matches('s').parse::<f32>() {
                            Ok(v) if !v.is_nan() => seconds = Some(v.clamp(1.0, 60.0)),
                            // Anything else is the angle: a source's name, or "quad".
                            _ => angle = Some(ReplayAngle::parse(part)),
                        },
                    }
                }
                Action::Replay(ReplayCmd::Play { seconds, slow, angle })
            }
            "macro" => Action::Macro(Target::parse(need(rest, &verb)?)),
            "wait" | "pause" | "delay" => {
                let r = need(rest, &verb)?.trim();
                let secs = if let Some(ms) = r.strip_suffix("ms") { ms.trim().parse::<f32>().map(|v| v / 1000.0) } else { r.trim_end_matches('s').trim().parse::<f32>() };
                Action::Wait(secs.map_err(|_| format!("\"{r}\" isn't a number of seconds"))?.clamp(0.0, 600.0))
            }
            "prompter" | "teleprompter" => Action::Prompter(match rest.unwrap_or("toggle").trim().to_lowercase().as_str() {
                "play" | "start" | "go" => PrompterCmd::Play,
                "pause" | "stop" | "hold" => PrompterCmd::Pause,
                "toggle" | "" => PrompterCmd::Toggle,
                "faster" | "up" | "+" => PrompterCmd::Faster,
                "slower" | "down" | "-" => PrompterCmd::Slower,
                "top" | "start-over" | "reset" => PrompterCmd::Top,
                "back" | "previous" | "prev" => PrompterCmd::Back,
                "forward" | "next" | "skip" => PrompterCmd::Forward,
                other => return Err(format!("unknown prompter command \"{other}\"")),
            }),
            "comment" | "comments" | "chat" => Action::Comment(match rest.unwrap_or("toggle").trim().to_lowercase().as_str() {
                "next" | "show" => CommentCmd::Next,
                "hide" | "off" | "clear" => CommentCmd::Hide,
                "toggle" | "" => CommentCmd::Toggle,
                other => match other.parse::<u64>() {
                    Ok(id) => CommentCmd::Show(id),
                    Err(_) => return Err(format!("unknown comment command \"{other}\" (next, hide, toggle or a comment's number)")),
                },
            }),
            "precheck" | "check" => match rest.unwrap_or("").trim().to_lowercase().as_str() {
                "start" | "go" | "ok" | "yes" => Action::Precheck(true),
                "cancel" | "close" | "no" | "stop" => Action::Precheck(false),
                other => return Err(format!("unknown pre-show check command \"{other}\" (start or cancel)")),
            },
            "vcam" | "virtualcamera" | "virtual-camera" | "virtual_camera" => Action::VirtualCamera(toggle(rest)?),
            "screen" | "secondscreen" | "second-screen" | "second_screen" => Action::SecondScreen(toggle(rest)?),
            "" => return Err("there's no command yet".into()),
            other => return Err(format!("\"{other}\" isn't a command Cutaway knows")),
        })
    }
}

impl Action {
    /// In words, for lists of cues.
    pub fn describe(&self) -> String {
        let t = |x: &Toggle, on: &str, off: &str, both: &str| match x {
            Toggle::On => on.to_string(),
            Toggle::Off => off.to_string(),
            Toggle::Toggle => both.to_string(),
        };
        match self {
            Action::Scene(x) => format!("Take scene {x}"),
            Action::CutTo(x) => format!("Cut to scene {x}"),
            Action::Preview(x) => format!("Preview scene {x}"),
            Action::Press(x) => format!("Scene {x} (as its button on the Show screen: preview with Preview on)"),
            Action::PreviewMode(x) => t(x, "Preview on", "Preview off", "Preview on/off"),
            Action::Take => "Take".into(),
            Action::Cut => "Cut".into(),
            Action::Back => "Back to the last scene".into(),
            Action::Transition(m) => format!("Transition: {}", m.label()),
            Action::Record(x) => t(x, "Start recording", "Stop recording", "Record on/off"),
            Action::Live(x) => t(x, "Go live", "End the stream", "Live on/off"),
            Action::Marker(n) => n.as_ref().map(|n| format!("Marker \"{n}\"")).unwrap_or_else(|| "Add a marker".into()),
            Action::Auto(x) => t(x, "Automatic switching on", "Automatic switching off", "Automatic switching on/off"),
            Action::Graphic(g, x) => format!("{} {g}", t(x, "Show", "Hide", "Show/hide")),
            Action::Rotation(r, x) => format!("{} rotation {r}", t(x, "Start", "Stop", "Start/stop")),
            Action::Audio(a, x) => format!("{} {a}", t(x, "Turn on", "Turn off", "Turn on/off")),
            Action::Gain(a, db) => format!("{a} to {db:+.1} dB"),
            Action::Media(s, c) => format!("{s}: {}", format!("{c:?}").to_lowercase()),
            Action::Source(s) => format!("Source {s} full screen"),
            Action::PreviewSource(s) => format!("Preview source {s} full screen"),
            Action::Captions(x) => t(x, "Captions on", "Captions off", "Captions on/off"),
            Action::Pad(p, c) => match c {
                PadCmd::Press => format!("Pad {p}"),
                PadCmd::Play => format!("Play pad {p}"),
                PadCmd::Stop => format!("Stop pad {p}"),
                PadCmd::Release => format!("Release pad {p}"),
            },
            Action::PadsStop => "Stop every pad".into(),
            Action::Talkback(x) => t(x, "Talkback on", "Talkback off", "Talkback on/off"),
            Action::Syrinscape(c) => match c {
                syrinscape::SyrinCmd::Button(b) => format!("Syrinscape {b}"),
                syrinscape::SyrinCmd::StopButton(b) => format!("Syrinscape: stop {b}"),
                syrinscape::SyrinCmd::Play(k, id) => format!("Syrinscape: play {k:?} {id}").to_lowercase(),
                syrinscape::SyrinCmd::Stop(k, id) => format!("Syrinscape: stop {k:?} {id}").to_lowercase(),
                syrinscape::SyrinCmd::StopAll => "Syrinscape: stop everything".into(),
                syrinscape::SyrinCmd::Volume(v) => format!("Syrinscape volume {:.0}%", v * 100.0),
            },
            Action::Clip(s) => s.map(|s| format!("Save a {s} s clip")).unwrap_or_else(|| "Save a clip".into()),
            Action::Timer(c, cmd) => format!("{c}: {}", format!("{cmd:?}").to_lowercase()),
            Action::Rundown(c) => match c {
                rundown::RundownCmd::Start => "Rundown: start".into(),
                rundown::RundownCmd::Next => "Rundown: next".into(),
                rundown::RundownCmd::Previous => "Rundown: previous".into(),
                rundown::RundownCmd::Stop => "Rundown: stop".into(),
                rundown::RundownCmd::Go(s) => format!("Rundown: go to {s}"),
            },
            Action::Ftb(x) => t(x, "Fade to black", "Fade up from black", "Fade to black / back"),
            Action::Ptz(c, cmd) => match cmd {
                PtzCmd::Recall(p) => format!("{c}: go to preset {p}"),
                PtzCmd::Store(p) => format!("{c}: save preset {p}"),
                PtzCmd::Home => format!("{c}: home"),
                PtzCmd::Stop => format!("{c}: stop moving"),
                PtzCmd::Zoom(z) => format!("{c}: zoom {}", if *z > 0.0 { "in" } else { "out" }),
                PtzCmd::Drive { pan, tilt } => format!(
                    "{c}: move {}",
                    if pan.abs() >= tilt.abs() {
                        if *pan > 0.0 { "right" } else { "left" }
                    } else if *tilt > 0.0 {
                        "up"
                    } else {
                        "down"
                    }
                ),
            },
            Action::Replay(r) => match r {
                ReplayCmd::Stop => "Stop the replay".into(),
                ReplayCmd::Play { seconds, slow, angle } => {
                    let secs = seconds.map(|s| format!(" the last {s:.0} s")).unwrap_or_default();
                    let from = match angle {
                        None => String::new(),
                        Some(ReplayAngle::Program) => " of the program".into(),
                        Some(ReplayAngle::Source(t)) => format!(" from {t}"),
                        Some(ReplayAngle::Quad) => " from every angle".into(),
                    };
                    format!("Replay{secs}{from}{}", if *slow { " in slow motion" } else { "" })
                }
            },
            Action::Macro(m) => format!("Macro {m}"),
            Action::Wait(s) => format!("Wait {s} s"),
            Action::Prompter(p) => format!("Prompter: {}", format!("{p:?}").to_lowercase()),
            Action::Comment(c) => match c {
                CommentCmd::Next => "Show the next comment".into(),
                CommentCmd::Hide => "Hide the comment".into(),
                CommentCmd::Toggle => "Comment on/off".into(),
                CommentCmd::Show(id) => format!("Show comment {id}"),
            },
            Action::Precheck(true) => "Pre-show check: start".into(),
            Action::Precheck(false) => "Pre-show check: cancel".into(),
            Action::VirtualCamera(x) => t(x, "Virtual camera on", "Virtual camera off", "Virtual camera on/off"),
            Action::SecondScreen(x) => t(x, "Second screen on", "Second screen off", "Second screen on/off"),
        }
    }
}

/// Every command the show keeps (macros, MIDI mappings, your own keys, the
/// rundown's and the scenes' cues), each with where it is: its owner's name
/// (and which of those with that name), and its place there.
fn commands(cfg: &mut Config) -> Vec<(String, &mut String)> {
    let mut seen = std::collections::HashMap::<String, usize>::new();
    let mut nth = |kind: &str, name: &str| {
        let owner = format!("{kind} {name}");
        let n = seen.entry(owner.clone()).or_default();
        *n += 1;
        format!("{owner} #{n}")
    };
    let mut out = Vec::new();
    for m in &mut cfg.macros {
        let owner = nth("macro", &m.name);
        out.extend(m.commands.iter_mut().enumerate().map(|(i, c)| (format!("{owner} {i}"), c)));
    }
    for m in &mut cfg.midi.mappings {
        out.push((nth("midi", &m.message), &mut m.action));
    }
    for k in &mut cfg.keys.custom {
        out.push((nth("key", &k.key), &mut k.command));
    }
    for s in &mut cfg.rundown.segments {
        let owner = nth("segment", &s.name);
        out.extend(s.cues.iter_mut().enumerate().map(|(i, c)| (format!("{owner} {i}"), c)));
    }
    for s in &mut cfg.scenes {
        let owner = nth("scene", &s.name);
        out.extend(s.cues.iter_mut().enumerate().map(|(i, c)| (format!("{owner} {i}"), c)));
    }
    out
}

/// Sources renamed since `old` (told by their identity): the commands that
/// name one (`media:Clips:play`, `ptz:Cam 2:home`…) and the replay's camera
/// go on meaning the same one.
pub fn follow_sources(cfg: &mut Config, old: &Config) {
    let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
    // (All worked out from the old names, so two can swap.)
    let renamed: Vec<(String, String)> = old
        .sources
        .iter()
        .filter_map(|o| cfg.sources.iter().find(|s| s.uid == o.uid && s.uid != 0 && !same(&s.name, &o.name)).map(|s| (o.name.trim().to_string(), s.name.trim().to_string())))
        .collect();
    if renamed.is_empty() {
        return;
    }
    let new_name = |n: &str| renamed.iter().find(|(o, _)| same(o, n)).map(|(_, new)| new.as_str());
    for (_, c) in commands(cfg) {
        let Some((verb, rest)) = c.split_once(':') else { continue };
        let to = match verb.trim().to_lowercase().as_str() {
            "source" | "camera" | "preview-source" | "previewsource" => new_name(rest).map(String::from),
            "media" | "player" => rest.rsplit_once(':').and_then(|(n, cmd)| Some(format!("{}:{cmd}", new_name(n)?))),
            // (The name, then what to do; a name can have a colon in it.)
            "ptz" => rest.match_indices(':').find_map(|(i, _)| Some(format!("{}{}", new_name(&rest[..i])?, &rest[i..]))),
            "replay" => {
                let parts: Vec<&str> = rest.split(':').collect();
                parts.iter().any(|p| new_name(p).is_some()).then(|| parts.iter().map(|p| new_name(p).unwrap_or(p)).collect::<Vec<_>>().join(":"))
            }
            _ => None,
        };
        if let Some(to) = to {
            *c = format!("{verb}:{to}");
        }
    }
    if let Some(n) = new_name(&cfg.replay.angle) {
        cfg.replay.angle = n.to_string();
    }
}

/// An Undo or Redo step put settings back into `cfg` (it was `now`; `after`:
/// the settings just after the step was made). What the step itself puts back
/// says the names that go with it, so it's left alone: following it again
/// could give it to another input that had the name in between. Only what
/// stays as it is `now`, because it was picked on the desk since, goes on
/// picking the same input or source (`follow_inputs`, `follow_sources`).
pub fn follow_since(cfg: &mut Config, now: &Config, after: &Config) {
    let mut followed = cfg.clone();
    followed.follow_inputs(now);
    follow_sources(&mut followed, now);
    // (The scenes are all as they are now: `Snapshot` keeps those apart.)
    cfg.scenes = std::mem::take(&mut followed.scenes);
    let names = |c: &Config| {
        let mut all = std::collections::HashMap::new();
        each_name(&mut Config { scenes: Vec::new(), ..c.clone() }, &mut |at, n| {
            all.insert(at, n.clone());
        });
        all
    };
    let (now, after, followed) = (names(now), names(after), names(&followed));
    each_name(cfg, &mut |at, n| {
        if now.get(&at) == Some(&*n) && after.get(&at) != Some(&*n) {
            if let Some(f) = followed.get(&at) {
                *n = f.clone();
            }
        }
    });
}

/// Everything that picks an input or a source by its name, but for the
/// scenes' sound: `f` gets where it is, and the name (or the whole command).
fn each_name(cfg: &mut Config, f: &mut dyn FnMut(String, &mut String)) {
    cfg.input_picks().into_iter().for_each(|(at, n)| f(at, n));
    commands(cfg).into_iter().for_each(|(at, c)| f(at, c));
    f("replay".into(), &mut cfg.replay.angle);
}

/// Scenes were moved, renamed or deleted (`before` → `after`, by name):
/// what the show keeps that picks a scene goes on picking the same one.
/// Commands saved in macros, MIDI mappings, your own keys and cues that
/// take a scene by number (`scene:3`) get its new number; anything that
/// names a renamed scene (`scene:Wide`, a rundown segment, "if it drops,
/// cut to", automatic switching, vertical layouts) gets its new name. A
/// deleted scene's references are left as they are. True if anything changed.
/// (Numbers from outside, like the number keys, a Stream Deck key or an OSC
/// message, mean the button in that place, so they aren't changed.)
pub fn follow_scenes(cfg: &mut Config, before: &[String], after: &[String]) -> bool {
    if before == after {
        return false;
    }
    let renamed = scene_renames(before, after);
    let new_name = |n: &str| renamed.iter().find(|(a, _)| a.eq_ignore_ascii_case(n.trim())).map(|(_, b)| b.clone());
    let new_pos = |i: usize| -> Option<usize> {
        let name = before.get(i)?;
        let name = new_name(name).unwrap_or_else(|| name.clone());
        after.iter().position(|a| *a == name)
    };
    let mut changed = false;
    let mut fix = |c: &mut String| {
        if let Some(n) = follow_command(c, before, &new_pos, &new_name) {
            *c = n;
            changed = true;
        }
    };
    commands(cfg).into_iter().for_each(|(_, c)| fix(c));
    let mut rename = |n: &mut String| {
        if let Some(x) = new_name(n) {
            *n = x;
            changed = true;
        }
    };
    for s in &mut cfg.sources {
        rename(&mut s.on_drop_scene);
    }
    rename(&mut cfg.auto_switch.wide_scene);
    for r in &mut cfg.auto_switch.rules {
        rename(&mut r.scene);
    }
    for s in &mut cfg.rundown.segments {
        rename(&mut s.scene);
    }
    for l in &mut cfg.vertical.layouts {
        rename(&mut l.scene);
    }
    changed
}

/// An Undo or Redo step put the scenes back from `now` to `then` (by name):
/// the commands that followed the scenes when the step was made (numbers
/// that moved up when a scene was removed, say) are put back as they were
/// in it. By their numbers alone that can't be told: `scene:2` may have
/// meant the scene that was removed or the one that took its place. One
/// edited since keeps its edit. `was`: the settings just before the undo;
/// `step`: the step's own. True if anything changed.
pub fn unfollow_scenes(cfg: &mut Config, was: &Config, step: &Config, now: &[String], then: &[String]) -> bool {
    if now == then {
        return false;
    }
    let list = |c: &mut Config| commands(c).into_iter().map(|(at, c)| (at, c.clone())).collect::<Vec<_>>();
    let (mut was, mut step) = (was.clone(), step.clone());
    let kept = list(&mut step);
    // What each of them became when the change was made.
    follow_scenes(&mut step, then, now);
    let became = list(&mut step);
    let was: std::collections::HashMap<String, String> = list(&mut was).into_iter().collect();
    let back: std::collections::HashMap<String, String> = kept.into_iter().zip(became).filter(|((at, _), (_, b))| was.get(at) == Some(b)).map(|(k, _)| k).collect();
    let mut changed = false;
    for (at, c) in commands(cfg) {
        if let Some(b) = back.get(&at).filter(|b| *b != c) {
            *c = b.clone();
            changed = true;
        }
    }
    changed
}

/// Scenes renamed between two lists of the same scenes (old name, new
/// name): the same place, a name the other list doesn't have. Lists of
/// another length (a scene added or deleted) aren't renames, nor scenes
/// that only moved.
pub fn scene_renames(before: &[String], after: &[String]) -> Vec<(String, String)> {
    if before.len() != after.len() {
        return Vec::new();
    }
    before.iter().zip(after).filter(|(a, b)| a != b && !after.contains(a) && !before.contains(b)).map(|(a, b)| (a.clone(), b.clone())).collect()
}

/// A command that picks a scene, made to pick it where it is now (None:
/// it doesn't pick a scene, or still picks the same one).
fn follow_command(c: &str, before: &[String], new_pos: &dyn Fn(usize) -> Option<usize>, new_name: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let (verb, rest) = c.split_once(':')?;
    if !matches!(verb.trim().to_lowercase().as_str(), "scene" | "take" | "cut" | "preview" | "pvw" | "press" | "button") || rest.trim().is_empty() {
        return None;
    }
    match Target::parse(rest) {
        // (A number that's a scene's name is that name.)
        Target::Index(i) if !before.iter().any(|n| n.trim() == (i + 1).to_string()) => {
            let j = new_pos(i)?;
            (j != i).then(|| format!("{verb}:{}", j + 1))
        }
        _ => new_name(rest.trim()).map(|n| format!("{verb}:{n}")),
    }
}

/// What in the show picks the scene at `i` (in `names`), for "are you sure"
/// before it's deleted: "Macro Break", "MIDI note 36", "Rundown: Intro"…
pub fn scene_uses(cfg: &Config, names: &[String], i: usize) -> Vec<String> {
    let Some(name) = names.get(i) else { return Vec::new() };
    let picks = |c: &str| match Action::parse(c) {
        Ok(Action::Scene(t) | Action::CutTo(t) | Action::Preview(t) | Action::Press(t)) => t.find(names) == Some(i),
        _ => false,
    };
    let mut out = Vec::new();
    for m in &cfg.macros {
        if m.commands.iter().any(|c| picks(c)) {
            out.push(format!("macro {}", m.name));
        }
    }
    for m in cfg.midi.mappings.iter().filter(|m| picks(&m.action)) {
        out.push(format!("MIDI {}", m.message));
    }
    for k in cfg.keys.custom.iter().filter(|k| picks(&k.command)) {
        out.push(format!("the {} key", k.key));
    }
    for s in &cfg.rundown.segments {
        if s.scene.eq_ignore_ascii_case(name) || s.cues.iter().any(|c| picks(c)) {
            out.push(format!("rundown segment {}", s.name));
        }
    }
    for s in cfg.sources.iter().filter(|s| s.on_drop_scene.eq_ignore_ascii_case(name)) {
        out.push(format!("\"if it drops\" on {}", s.name));
    }
    if cfg.auto_switch.wide_scene.eq_ignore_ascii_case(name) || cfg.auto_switch.rules.iter().any(|r| r.scene.eq_ignore_ascii_case(name)) {
        out.push("automatic switching".into());
    }
    out
}

/// Whether the show puts the graphic at `i` on by itself or by something set
/// up for it: on from the start, naming whoever's on air, or by a scene, a
/// macro, a key, a MIDI pad, the rundown or a rotation. (Any graphic can
/// still be put on by hand.)
pub fn graphic_used(cfg: &Config, i: usize) -> bool {
    let Some(g) = cfg.graphics.get(i) else { return false };
    let names: Vec<String> = cfg.graphics.iter().map(|g| g.name.clone()).collect();
    g.visible
        || (g.follow && g.auto_secs > 0)
        || cfg.rotations.iter().any(|r| r.graphics.iter().any(|n| n.eq_ignore_ascii_case(&g.name)))
        || commands(&mut cfg.clone()).iter().any(|(_, c)| matches!(Action::parse(c), Ok(Action::Graphic(t, on)) if on != Toggle::Off && t.find(&names) == Some(i)))
}

/// A request from a controller, with somewhere to send the result.
pub struct Request {
    pub action: Action,
    pub reply: Option<Sender<Result<String, String>>>,
    /// When the one who asked stops waiting for the answer (the phone and
    /// Stream Deck then say Cutaway didn't answer), if they wait.
    pub deadline: Option<std::time::Instant>,
}

impl Request {
    /// A command for the picture (a scene, a take, the transition, fade to
    /// black, a macro) that reaches the desk after the one who asked was
    /// told it didn't answer (the desk was held up, say by a file picker):
    /// it isn't done late. Three scenes tapped meanwhile would otherwise
    /// flicker through on air one after another.
    pub fn too_late(&self, now: std::time::Instant) -> bool {
        self.deadline.is_some_and(|d| now >= d) && self.action.switches()
    }
}

impl Action {
    /// Changes what's on air or in preview.
    pub fn switches(&self) -> bool {
        matches!(
            self,
            Action::Scene(_) | Action::CutTo(_) | Action::Preview(_) | Action::Press(_) | Action::PreviewMode(_) | Action::Take | Action::Cut | Action::Back | Action::Transition(_) | Action::Source(_) | Action::PreviewSource(_) | Action::Ftb(_) | Action::Macro(_)
        )
    }
}

/// Commands worth offering in pickers (MIDI learn, the remote), as
/// (command, label).
pub fn suggestions(cfg: &Config) -> Vec<(String, String)> {
    let mut v = Vec::new();
    for (i, s) in cfg.effective_scenes().iter().enumerate() {
        v.push((format!("scene:{}", i + 1), format!("Scene {}: {}", i + 1, s.name)));
    }
    for (i, s) in cfg.effective_scenes().iter().enumerate() {
        v.push((format!("preview:{}", i + 1), format!("Preview {}: {}", i + 1, s.name)));
    }
    v.extend(
        [
            ("take", "Take (preview to program)"),
            ("cut", "Cut (preview to program)"),
            ("back", "Back to the last scene"),
            ("preview:toggle", "Preview on/off"),
            ("record", "Record on/off"),
            ("live", "Go live / end stream"),
            ("marker", "Add a marker"),
            ("auto", "Automatic switching on/off"),
            ("captions", "Captions on/off"),
            ("clip", "Save a clip (the last few seconds)"),
            ("transition:cut", "Transition: cut"),
            ("transition:mix", "Transition: mix"),
            ("transition:wipe", "Transition: wipe"),
            ("transition:push", "Transition: push"),
            ("transition:dip", "Transition: dip"),
            ("transition:stinger", "Transition: stinger"),
            ("ftb", "Fade to black / back up"),
            ("replay", "Instant replay"),
            ("replay:slow", "Instant replay in slow motion"),
            ("screen", "Second screen on/off"),
        ]
        .map(|(a, b)| (a.to_string(), b.to_string())),
    );
    if crate::platform::vcam::available() {
        v.push(("vcam".into(), "Virtual camera on/off".into()));
    }
    for g in &cfg.graphics {
        v.push((format!("graphic:{}", g.name), format!("Graphic on/off: {}", g.name)));
    }
    for r in &cfg.rotations {
        v.push((format!("rotation:{}", r.name), format!("Rotation start/stop: {}", r.name)));
    }
    for g in cfg.graphics.iter().filter(|g| g.kind == crate::config::GraphicKind::Clock && g.clock.is_timer()) {
        v.push((format!("timer:{}:toggle", g.name), format!("Timer start/pause: {}", g.name)));
        v.push((format!("timer:{}:reset", g.name), format!("Timer reset: {}", g.name)));
    }
    if !cfg.rundown.segments.is_empty() {
        v.push(("rundown:next".into(), "Rundown: next segment".into()));
        v.push(("rundown:previous".into(), "Rundown: previous segment".into()));
        v.push(("rundown:stop".into(), "Rundown: stop".into()));
        for (i, s) in cfg.rundown.segments.iter().enumerate() {
            v.push((format!("rundown:{}", i + 1), format!("Rundown {}: {}", i + 1, s.name)));
        }
    }
    for m in &cfg.macros {
        v.push((format!("macro:{}", m.name), format!("Macro: {}", m.name)));
    }
    for a in &cfg.audio {
        v.push((format!("audio:{}", a.name), format!("Audio on/off: {}", a.name)));
    }
    for (i, s) in cfg.sources.iter().enumerate() {
        v.push((format!("source:{}", i + 1), format!("Source {}: {} full screen", i + 1, s.name)));
    }
    for (i, p) in cfg.pads.iter().enumerate() {
        v.push((format!("pad:{}", i + 1), format!("Pad {}: {}", i + 1, p.name)));
    }
    if !cfg.pads.is_empty() {
        v.push(("pads:stop".into(), "Stop every pad".into()));
    }
    if cfg.syrinscape.enabled {
        for (i, b) in cfg.syrinscape.buttons.iter().enumerate() {
            v.push((format!("syrinscape:{}", i + 1), format!("Syrinscape {}: {}", i + 1, b.name)));
        }
        v.push(("syrinscape:stop".into(), "Syrinscape: stop everything".into()));
    }
    if !cfg.mix.talkback_input.trim().is_empty() {
        v.push(("talkback".into(), "Talkback on/off".into()));
    }
    for s in cfg.sources.iter().filter(|s| s.device.trim().eq_ignore_ascii_case("media")) {
        for (c, l) in [("toggle", "play/pause"), ("restart", "restart"), ("next", "next")] {
            v.push((format!("media:{}:{c}", s.name), format!("{}: {l}", s.name)));
        }
    }
    v
}

/// The same for a key or a MIDI pad, which can be held down: talkback while
/// it is, first. (Nothing lets go of a macro's step or a cue, so it isn't
/// offered there.)
pub fn held_suggestions(cfg: &Config) -> Vec<(String, String)> {
    let mut v = suggestions(cfg);
    if let Some(i) = v.iter().position(|(c, _)| c == "talkback") {
        v.insert(i, ("talkback:on".into(), "Talkback (while held)".into()));
    }
    v
}

/// A command typed for a key or a MIDI pad: what it does in words, or what's
/// wrong with it. `list` is what the picker beside it offers. Only a MIDI
/// control can be a fader.
pub fn check_typed(command: &str, list: &[(String, String)], midi: bool) -> Result<String, String> {
    let c = command.trim();
    if let Some((_, words)) = list.iter().find(|(code, _)| code.eq_ignore_ascii_case(c)) {
        return Ok(words.clone());
    }
    if let Some(input) = c.strip_prefix("fader:").map(str::trim).filter(|x| midi && !x.is_empty()) {
        return Ok(format!("Fader: {input} level"));
    }
    match Action::parse(c)? {
        Action::Wait(_) => Err("waiting only works in macros and cues".into()),
        a => Ok(a.describe()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_typed_command_is_checked_in_plain_words() {
        use super::{check_typed, held_suggestions, Config};
        let list = held_suggestions(&Config::default());
        let check = |c: &str| check_typed(c, &list, false);
        // One the picker offers reads as it does there; any other in words.
        assert_eq!(check(" Record "), Ok("Record on/off".into()));
        assert_eq!(check("record:on"), Ok("Start recording".into()));
        assert_eq!(check("cut:2"), Ok("Cut to scene 2".into()));
        // Not a command, not finished, nothing yet, or no use on a key.
        assert_eq!(check("sceen:2"), Err("\"sceen\" isn't a command Cutaway knows".into()));
        assert_eq!(check("scene:"), Err("\"scene\" needs something after the colon".into()));
        assert_eq!(check(""), Err("there's no command yet".into()));
        assert_eq!(check("wait:2"), Err("waiting only works in macros and cues".into()));
        // A fader is a MIDI control's, never a key's.
        assert!(check("fader:Mic").is_err());
        assert_eq!(check_typed("fader:Mic", &list, true), Ok("Fader: Mic level".into()));
        assert!(check_typed("fader:", &list, true).is_err());
    }

    #[test]
    fn held_talkback_is_offered_for_keys_and_pads_only() {
        use super::{held_suggestions, shortcuts, suggestions, Config};
        let mut cfg = Config::default();
        let talk = |v: Vec<(String, String)>| v.into_iter().map(|(c, _)| c).filter(|c| c.starts_with("talkback")).collect::<Vec<_>>();
        assert!(talk(held_suggestions(&cfg)).is_empty(), "no talkback mic chosen");
        cfg.mix.talkback_input = "Desk mic".into();
        assert_eq!(talk(held_suggestions(&cfg)), ["talkback:on", "talkback"]);
        assert_eq!(talk(suggestions(&cfg)), ["talkback"], "a macro or a cue would leave it open");
        assert!(shortcuts::release_of("talkback:on").is_some());
        assert_eq!(shortcuts::describe_command(&cfg, "talkback:on"), "Talkback (while held)");
    }

    #[test]
    fn late_switching_requests_are_dropped() {
        use super::{Action, Request};
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let req = |cmd: &str, deadline| Request { action: Action::parse(cmd).unwrap(), reply: None, deadline };
        let gone = Some(now - Duration::from_secs(1));
        for cmd in ["scene:2", "cut:3", "preview:2", "press:1", "take", "cut", "back", "transition:mix", "source:2", "ftb:on", "preview:on", "macro:Intro"] {
            assert!(req(cmd, gone).too_late(now), "{cmd}");
            assert!(!req(cmd, Some(now + Duration::from_secs(1))).too_late(now), "{cmd} in time");
            assert!(!req(cmd, None).too_late(now), "{cmd} from MIDI or OSC: nobody waits");
        }
        // Not about the picture: still done.
        for cmd in ["marker", "record:off", "audio:1:off", "graphic:Logo:on", "pad:1"] {
            assert!(!req(cmd, gone).too_late(now), "{cmd}");
        }
    }

    /// The packed plugin people install (and the release carries) is the
    /// plugin folder as it is now: change the folder, run streamdeck/pack.sh.
    #[test]
    fn streamdeck_plugin_is_packed_from_the_folder() {
        use std::io::Read;
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("streamdeck");
        let mut zip = zip::ZipArchive::new(std::fs::File::open(root.join("Cutaway.streamDeckPlugin")).unwrap()).unwrap();
        let mut packed = std::collections::BTreeMap::new();
        for i in 0..zip.len() {
            let mut f = zip.by_index(i).unwrap();
            if f.is_dir() {
                continue;
            }
            let mut bytes = Vec::new();
            f.read_to_end(&mut bytes).unwrap();
            packed.insert(f.name().map(|n| n.to_string()).unwrap_or_default(), bytes);
        }
        let mut on_disk = std::collections::BTreeMap::new();
        let mut dirs = vec![root.join("app.cutaway.streamdeck.sdPlugin")];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    dirs.push(p);
                } else if p.file_name().is_some_and(|n| n != ".DS_Store") {
                    let name = p.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
                    on_disk.insert(name, std::fs::read(&p).unwrap());
                }
            }
        }
        let names = |m: &std::collections::BTreeMap<String, Vec<u8>>| m.keys().cloned().collect::<Vec<_>>();
        assert_eq!(names(&packed), names(&on_disk), "streamdeck/Cutaway.streamDeckPlugin is out of date: run streamdeck/pack.sh");
        for (name, bytes) in &on_disk {
            assert!(packed[name] == *bytes, "{name} differs in streamdeck/Cutaway.streamDeckPlugin: run streamdeck/pack.sh");
        }
    }

    use super::*;

    #[test]
    fn saved_commands_follow_their_scene() {
        use crate::config::{AutoRule, CustomKey, Macro, MidiMapping, Segment, SourceConfig};
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut cfg = Config::default();
        cfg.macros.push(Macro { name: "Break".into(), commands: vec!["scene:2".into(), "wait:1".into(), "Cut: 3".into(), "scene:Host".into()], ..Default::default() });
        cfg.midi.mappings.push(MidiMapping { message: "note 36".into(), action: "preview:1".into() });
        cfg.keys.custom.push(CustomKey { key: "G".into(), command: "scene:7".into() });
        cfg.rundown.segments.push(Segment { name: "Intro".into(), scene: "Host".into(), cues: vec!["take:2".into()], ..Default::default() });
        cfg.sources.push(SourceConfig { name: "Cam 2".into(), on_drop_scene: "Wide".into(), ..Default::default() });
        cfg.auto_switch.rules.push(AutoRule { input: "Mic".into(), channel: 1, scene: "Host".into() });
        let before = names(&["Wide", "Host", "Guest", "7"]);
        // Wide moves to the end: Host is 1, Guest 2.
        let after = names(&["Host", "Guest", "7", "Wide"]);
        assert!(follow_scenes(&mut cfg, &before, &after));
        assert_eq!(cfg.macros[0].commands, vec!["scene:1", "wait:1", "Cut:2", "scene:Host"]);
        assert_eq!(cfg.midi.mappings[0].action, "preview:4");
        assert_eq!(cfg.keys.custom[0].command, "scene:7", "a scene called 7 is picked by name");
        assert_eq!(cfg.rundown.segments[0].cues, vec!["take:1"]);
        assert_eq!(cfg.sources[0].on_drop_scene, "Wide");
        // Nothing moved: nothing changes.
        assert!(!follow_scenes(&mut cfg, &after, &after));
        // Host renamed: names follow, numbers stay.
        let renamed = names(&["Presenter", "Guest", "7", "Wide"]);
        assert!(follow_scenes(&mut cfg, &after, &renamed));
        assert_eq!(cfg.macros[0].commands[3], "scene:Presenter");
        assert_eq!(cfg.macros[0].commands[0], "scene:1");
        assert_eq!(cfg.rundown.segments[0].scene, "Presenter");
        assert_eq!(cfg.auto_switch.rules[0].scene, "Presenter");
        // Guest deleted: what pointed at it stays; what was after it moves up.
        cfg.keys.custom[0].command = "cut:2".into();
        cfg.midi.mappings[0].action = "scene:4".into();
        assert!(follow_scenes(&mut cfg, &renamed, &names(&["Presenter", "7", "Wide"])));
        assert_eq!(cfg.keys.custom[0].command, "cut:2");
        assert_eq!(cfg.midi.mappings[0].action, "scene:3");
    }

    /// Remove a scene, undo it, redo it, undo it: what picked it by number
    /// picks it again, and what picked its neighbour still does.
    #[test]
    fn undoing_a_removed_scene_puts_its_keys_and_macros_back_on_it() {
        use crate::config::{CustomKey, Macro, MidiMapping, Segment};
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (all, without) = (names(&["Wide", "Host", "Guest"]), names(&["Wide", "Guest"]));
        let mut cfg = Config::default();
        // (Two macros with the same name are told apart.)
        for c in ["scene:2", "scene:3"] {
            cfg.macros.push(Macro { name: "Macro".into(), commands: vec!["wait:1".into(), c.into()], ..Default::default() });
        }
        cfg.midi.mappings.push(MidiMapping { message: "note 36".into(), action: "preview:2".into() });
        cfg.keys.custom.push(CustomKey { key: "G".into(), command: "cut:3".into() });
        cfg.keys.custom.push(CustomKey { key: "H".into(), command: "scene:2".into() });
        cfg.rundown.segments.push(Segment { name: "Intro".into(), cues: vec!["take:2".into()], ..Default::default() });
        let step = cfg.clone();
        follow_scenes(&mut cfg, &all, &without);
        assert_eq!(cfg.keys.custom[0].command, "cut:2", "Guest moved up");
        // One is changed by hand before the undo: it isn't put back.
        cfg.keys.custom[1].command = "scene:1".into();
        let removed = cfg.clone();
        let mut undone = removed.clone();
        follow_scenes(&mut undone, &without, &all);
        assert!(unfollow_scenes(&mut undone, &removed, &step, &without, &all));
        assert_eq!((&undone.macros, &undone.midi, &undone.rundown), (&step.macros, &step.midi, &step.rundown));
        assert_eq!(undone.keys.custom[0].command, "cut:3");
        assert_eq!(undone.keys.custom[1].command, "scene:1", "the edit stays");
        // Redo, with the settings as they were just before the undo.
        let mut redone = undone.clone();
        follow_scenes(&mut redone, &all, &without);
        unfollow_scenes(&mut redone, &undone, &removed, &all, &without);
        assert_eq!((&redone.macros, &redone.midi, &redone.keys), (&removed.macros, &removed.midi, &removed.keys));
        // Nothing moved: nothing's touched.
        assert!(!unfollow_scenes(&mut redone, &undone, &step, &all, &all));
    }

    #[test]
    fn commands_follow_a_renamed_media_player() {
        use crate::config::{CustomKey, Macro, MidiMapping, SourceConfig};
        let mut old = Config::default();
        old.sources = vec![SourceConfig { uid: 1, name: "Clips".into(), device: "media".into(), ..Default::default() }, SourceConfig { uid: 2, name: "Cam: 2".into(), ..Default::default() }];
        old.macros.push(Macro { name: "Break".into(), commands: ["media:clips:play", "player: Clips :next", "source:Clips", "media:1:pause", "scene:Clips", "marker:Clips"].map(String::from).to_vec(), ..Default::default() });
        old.midi.mappings.push(MidiMapping { message: "note 1".into(), action: "ptz:Cam: 2:preset:Wide".into() });
        old.keys.custom.push(CustomKey { key: "G".into(), command: "replay:8:slow:Clips".into() });
        old.scenes = vec![crate::scene::Scene { name: "Break".into(), cues: vec!["media:Clips:restart".into()], ..Default::default() }];
        old.replay.angle = "clips".into();
        let mut new = old.clone();
        new.rename_source(0, "Films").unwrap();
        new.rename_source(1, "Stage").unwrap();
        follow_sources(&mut new, &old);
        // (Its number, a scene or a marker that happen to say the same stay.)
        assert_eq!(new.macros[0].commands, ["media:Films:play", "player:Films:next", "source:Films", "media:1:pause", "scene:Clips", "marker:Clips"]);
        assert_eq!(new.midi.mappings[0].action, "ptz:Stage:preset:Wide");
        assert_eq!(new.keys.custom[0].command, "replay:8:slow:Films");
        assert_eq!(new.scenes[0].cues, ["media:Films:restart"]);
        assert_eq!(new.replay.angle, "Films");
        // Undone, they go back.
        let mut back = new.clone();
        back.rename_source(0, "Clips").unwrap();
        follow_sources(&mut back, &new);
        assert_eq!(back.scenes[0].cues, ["media:Clips:restart"]);
        // Another show's sources have other identities: nothing follows.
        let mut other = old.clone();
        (other.sources[0].uid, other.sources[0].name) = (7, "Else".into());
        let was = other.clone();
        follow_sources(&mut other, &old);
        assert_eq!(other, was);
    }

    #[test]
    fn says_what_uses_a_scene() {
        use crate::config::{Macro, SourceConfig};
        let mut cfg = Config::default();
        cfg.macros.push(Macro { name: "Break".into(), commands: vec!["scene:2".into()], ..Default::default() });
        cfg.sources.push(SourceConfig { name: "Cam 1".into(), on_drop_scene: "Host".into(), ..Default::default() });
        let names: Vec<String> = ["Wide", "Host"].iter().map(|s| s.to_string()).collect();
        assert_eq!(scene_uses(&cfg, &names, 1), vec!["macro Break", "\"if it drops\" on Cam 1"]);
        assert!(scene_uses(&cfg, &names, 0).is_empty());
    }

    #[test]
    fn parses_commands() {
        assert_eq!(Action::parse("scene:3"), Ok(Action::Scene(Target::Index(2))));
        assert_eq!(Action::parse("Scene: Host"), Ok(Action::Scene(Target::Name("Host".into()))));
        assert_eq!(Action::parse("take"), Ok(Action::Take));
        assert_eq!(Action::parse("rotation:Sponsors:off"), Ok(Action::Rotation(Target::Name("Sponsors".into()), Toggle::Off)));
        assert_eq!(Action::parse("rotation:1"), Ok(Action::Rotation(Target::Index(0), Toggle::Toggle)));
        assert_eq!(Action::parse("cut:2"), Ok(Action::CutTo(Target::Index(1))));
        assert_eq!(Action::parse("record:off"), Ok(Action::Record(Toggle::Off)));
        assert_eq!(Action::parse("live"), Ok(Action::Live(Toggle::Toggle)));
        assert_eq!(Action::parse("back"), Ok(Action::Back));
        assert_eq!(Action::parse(" Back "), Ok(Action::Back));
        assert_eq!(Action::parse("marker:Big moment"), Ok(Action::Marker(Some("Big moment".into()))));
        assert_eq!(Action::parse("graphic:Lower third:on"), Ok(Action::Graphic(Target::Name("Lower third".into()), Toggle::On)));
        assert_eq!(Action::parse("graphic:2"), Ok(Action::Graphic(Target::Index(1), Toggle::Toggle)));
        assert_eq!(Action::parse("mute:Mic 1"), Ok(Action::Audio(Target::Name("Mic 1".into()), Toggle::Off)));
        assert_eq!(Action::parse("media:Clips:next"), Ok(Action::Media(Target::Name("Clips".into()), MediaCmd::Next)));
        assert_eq!(Action::parse("transition:wipe"), Ok(Action::Transition(TransitionMode::Wipe)));
        assert_eq!(Action::parse("gain:Mic:-6"), Ok(Action::Gain(Target::Name("Mic".into()), -6.0)));
        assert_eq!(Action::parse("source:2"), Ok(Action::Source(Target::Index(1))));
        assert_eq!(Action::parse("preview-source:#2"), Ok(Action::PreviewSource(Target::Place(1))));
        assert_eq!(Action::parse("cc:off"), Ok(Action::Captions(Toggle::Off)));
        assert_eq!(Action::parse("pad:2"), Ok(Action::Pad(Target::Index(1), PadCmd::Press)));
        assert_eq!(Action::parse("pad:Applause:stop"), Ok(Action::Pad(Target::Name("Applause".into()), PadCmd::Stop)));
        assert_eq!(Action::parse("pad:Ding: dong"), Ok(Action::Pad(Target::Name("Ding: dong".into()), PadCmd::Press)));
        assert_eq!(Action::parse("pads:stop"), Ok(Action::PadsStop));
        assert_eq!(Action::parse("pad:all:stop"), Ok(Action::PadsStop));
        assert_eq!(Action::parse("talkback:on"), Ok(Action::Talkback(Toggle::On)));
        assert_eq!(Action::parse("clip"), Ok(Action::Clip(None)));
        assert_eq!(Action::parse("clip:45s"), Ok(Action::Clip(Some(45))));
        assert!(Action::parse("clip:soon").is_err());
        assert_eq!(Action::parse("timer:Back in:start"), Ok(Action::Timer(Target::Name("Back in".into()), TimerCmd::Start)));
        assert_eq!(Action::parse("countdown:2"), Ok(Action::Timer(Target::Index(1), TimerCmd::Toggle)));
        assert!(Action::parse("timer:Clock:explode").is_err());
        assert_eq!(Action::parse("rundown"), Ok(Action::Rundown(rundown::RundownCmd::Next)));
        assert_eq!(Action::parse("rundown:prev"), Ok(Action::Rundown(rundown::RundownCmd::Previous)));
        assert_eq!(Action::parse("rundown:3"), Ok(Action::Rundown(rundown::RundownCmd::Go(Target::Index(2)))));
        assert_eq!(Action::parse("pad:Applause").unwrap().describe(), "Pad Applause");
        assert_eq!(Action::parse("graphic:2:on").unwrap().describe(), "Show 2");
        assert_eq!(Action::parse("timer:Back in:start").unwrap().describe(), "Back in: start");
        assert_eq!(Action::parse("ftb"), Ok(Action::Ftb(Toggle::Toggle)));
        assert_eq!(Action::parse("ftb:on"), Ok(Action::Ftb(Toggle::On)));
        assert_eq!(Action::parse("ptz:Cam 2:preset:3"), Ok(Action::Ptz(Target::Name("Cam 2".into()), PtzCmd::Recall(Target::Index(2)))));
        assert_eq!(Action::parse("ptz:2:left:0.5"), Ok(Action::Ptz(Target::Index(1), PtzCmd::Drive { pan: -0.5, tilt: 0.0 })));
        assert_eq!(Action::parse("ptz:Cam: 1:up"), Ok(Action::Ptz(Target::Name("Cam:1".into()), PtzCmd::Drive { pan: 0.0, tilt: 1.0 })));
        assert_eq!(Action::parse("ptz:Cam:store:Wide"), Ok(Action::Ptz(Target::Name("Cam".into()), PtzCmd::Store(Target::Name("Wide".into())))));
        assert_eq!(Action::parse("ptz:Cam:out"), Ok(Action::Ptz(Target::Name("Cam".into()), PtzCmd::Zoom(-1.0))));
        assert!(Action::parse("ptz:preset:1").is_err());
        assert_eq!(Action::parse("replay"), Ok(Action::Replay(ReplayCmd::Play { seconds: None, slow: false, angle: None })));
        assert_eq!(Action::parse("replay:8:slow"), Ok(Action::Replay(ReplayCmd::Play { seconds: Some(8.0), slow: true, angle: None })));
        assert_eq!(Action::parse("replay:Cam 2:slow"), Ok(Action::Replay(ReplayCmd::Play { seconds: None, slow: true, angle: Some(ReplayAngle::Source(Target::Name("Cam 2".into()))) })));
        assert_eq!(Action::parse("replay:quad:5"), Ok(Action::Replay(ReplayCmd::Play { seconds: Some(5.0), slow: false, angle: Some(ReplayAngle::Quad) })));
        assert_eq!(Action::parse("replay:program"), Ok(Action::Replay(ReplayCmd::Play { seconds: None, slow: false, angle: Some(ReplayAngle::Program) })));
        assert_eq!(Action::parse("replay:stop"), Ok(Action::Replay(ReplayCmd::Stop)));
        assert_eq!(Action::parse("vcam"), Ok(Action::VirtualCamera(Toggle::Toggle)));
        assert_eq!(Action::parse("vcam:on"), Ok(Action::VirtualCamera(Toggle::On)));
        assert_eq!(Action::parse("VCam:off"), Ok(Action::VirtualCamera(Toggle::Off)));
        assert_eq!(Action::parse("screen"), Ok(Action::SecondScreen(Toggle::Toggle)));
        assert_eq!(Action::parse("screen:off"), Ok(Action::SecondScreen(Toggle::Off)));
        assert_eq!(Action::parse("macro:Intro"), Ok(Action::Macro(Target::Name("Intro".into()))));
        assert_eq!(Action::parse("wait:1.5"), Ok(Action::Wait(1.5)));
        assert_eq!(Action::parse("wait:250ms"), Ok(Action::Wait(0.25)));
        assert_eq!(Action::parse("prompter:faster"), Ok(Action::Prompter(PrompterCmd::Faster)));
        assert_eq!(Action::parse("comment:next"), Ok(Action::Comment(CommentCmd::Next)));
        assert_eq!(Action::parse("comment:12"), Ok(Action::Comment(CommentCmd::Show(12))));
        assert!(Action::parse("comment:bogus").is_err());
        assert_eq!(Action::parse("precheck:start"), Ok(Action::Precheck(true)));
        assert_eq!(Action::parse("precheck:Cancel"), Ok(Action::Precheck(false)));
        assert!(Action::parse("precheck").is_err());
        assert_eq!(Action::parse("ptz:Cam 2:preset:Wide").unwrap().describe(), "Cam 2: go to preset Wide");
        assert!(Action::parse("explode").is_err());
        assert_eq!(fader_db(0.0), -60.0);
        assert!((fader_db(100.0 / 127.0)).abs() < 1e-9);
        assert!((fader_db(1.0) - 12.0).abs() < 1e-9);
        assert!(Action::parse("scene:").is_err());
        assert_eq!(Target::Name("host".into()).find(&["Wide".into(), "Host".into()]), Some(1));
    }

    /// What a script or a controller sends when its sum goes wrong. Minus
    /// infinity is a fader all the way down.
    #[test]
    fn refuses_what_isnt_a_number() {
        for c in ["gain:Room:nan", "gain:Room:NaN dB", "fader:Room:-nan", "ptz:4:left:nan", "ptz:4:in:NaN"] {
            assert!(Action::parse(c).is_err(), "{c}");
        }
        assert_eq!(Action::parse("gain:Room:nan").unwrap_err(), "\"nan\" isn't a level in dB");
        assert_eq!(Action::parse("gain:Room:-inf"), Ok(Action::Gain(Target::Name("Room".into()), -60.0)));
        assert_eq!(Action::parse("gain:Room:inf"), Ok(Action::Gain(Target::Name("Room".into()), 12.0)));
        // Not a number of seconds either: a camera could be called that.
        assert_eq!(Action::parse("replay:Nan"), Ok(Action::Replay(ReplayCmd::Play { seconds: None, slow: false, angle: Some(ReplayAngle::Source(Target::Name("Nan".into()))) })));
    }

    #[test]
    fn preview_mode_and_the_desk_button() {
        assert_eq!(Action::parse("preview:on"), Ok(Action::PreviewMode(Toggle::On)));
        assert_eq!(Action::parse("Preview: OFF"), Ok(Action::PreviewMode(Toggle::Off)));
        assert_eq!(Action::parse("preview:toggle"), Ok(Action::PreviewMode(Toggle::Toggle)));
        // 1 is the first scene here, not "on".
        assert_eq!(Action::parse("preview:1"), Ok(Action::Preview(Target::Index(0))));
        assert_eq!(Action::parse("press:2"), Ok(Action::Press(Target::Index(1))));
        assert_eq!(Action::parse("press:Host"), Ok(Action::Press(Target::Name("Host".into()))));
        assert!(Action::parse("press").is_err());
        assert_eq!(Action::parse("preview:on").unwrap().describe(), "Preview on");
    }

    #[test]
    fn a_hash_number_is_always_a_place() {
        // Scenes called "2" and "1" after a reorder: the phone's second
        // button means the second scene, not the one named 2.
        let names: Vec<String> = ["2", "1", "Wide"].iter().map(|s| s.to_string()).collect();
        assert_eq!(Action::parse("scene:#2"), Ok(Action::Scene(Target::Place(1))));
        assert_eq!(Target::parse("#2").find(&names), Some(1));
        assert_eq!(Target::parse("2").find(&names), Some(0), "typed numbers still find a scene named that number first");
        assert_eq!(Target::parse("#4").find(&names), None);
        assert_eq!(Target::parse("#0"), Target::Name("#0".into()));
        assert_eq!(Target::parse("#Host"), Target::Name("#Host".into()));
        assert_eq!(Action::parse("graphic:#3:on"), Ok(Action::Graphic(Target::Place(2), Toggle::On)));
        assert_eq!(Action::parse("pad:#1:press"), Ok(Action::Pad(Target::Place(0), PadCmd::Press)));
        assert_eq!(Target::Place(1).to_string(), "2");
    }
}
