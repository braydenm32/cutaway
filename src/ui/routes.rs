//! Every place a person can go and every action they can take, by the
//! stable ids of the route map (shots/4-route-map.md). `was` is how each
//! could be reached in 0.9.7; the tests in nav.rs make sure none of those
//! ways in is lost as the calm redesign moves things.
//!
//! Keys, commands and the phone remote have ids of their own (`key.*`,
//! `cmd.*`, `rem.*`), so a button's `was` lists only how the button itself
//! is reached: RECORD is `main.rec.record` (a click), ⌘R is `key.record`,
//! the phone's RECORD is `rem.header.record`, OSC/MIDI/Stream Deck
//! `record` is `cmd.record`.
//!
//! `legacy: true`: still drawn in its 0.9.7 place (the old header, the
//! Settings window...). Each redesign PR flipped its routes to `false` once
//! the new home in nav.rs was drawn and every `was` still reached it; since
//! redesign PR 11 (the More area, and the Settings window's last code
//! gone) none is left, and a new route starts out moved.
// (⌘K search reads the labels; the rest is read by the tests.)
#![allow(dead_code)]

/// A way in.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Input {
    /// A click, drag or hold you can see to do.
    Mouse,
    /// Right-click only.
    RightClick,
    /// Shown only while hovering.
    Hover,
    /// A key on the main window (built in or your own).
    Key,
    /// The phone remote page (or the prompter page) in a browser.
    Phone,
    StreamDeck,
    Midi,
    Osc,
    /// `/api/...` on the remote's web server.
    Http,
    /// The command line.
    Cli,
    /// Shown, nothing to press.
    Display,
}
use Input::*;

pub struct Route {
    pub id: &'static str,
    /// What it's called, for search (⌘K) and the cheat sheet.
    pub label: &'static str,
    pub was: &'static [Input],
    pub legacy: bool,
}

/// Moved to its new home (redesign PR 1 on: the rail, the top bar and the
/// status light).
const fn m(id: &'static str, label: &'static str, was: &'static [Input]) -> Route {
    Route { id, label, was, legacy: false }
}

/// Commands come in through your own keys, Stream Deck "Command", MIDI,
/// OSC `/cutaway/<verb>` and `/api/action?do=` (and macros).
const CMD: &[Input] = &[Key, StreamDeck, Midi, Osc, Http];

pub const ROUTES: &[Route] = &[
    // ---- main window header, right
    m("main.header.help", "Keys", &[Mouse]),
    m("main.header.settings", "Settings", &[Mouse]),
    m("main.header.update", "Update", &[Mouse]),
    m("win.update", "Update", &[Mouse]),
    m("main.header.typing", "Typing, keys paused", &[Display]),
    m("main.header.log", "Log", &[Mouse]),
    m("panel.log", "Log", &[Mouse]),
    m("main.header.health", "Status light", &[Mouse]),
    m("win.health", "Status light", &[Mouse]),
    // The status light's Checks: the pre-show check (its button and what it
    // opens share its one name), its tick, and Check cameras, which opens
    // on Sources › All sources.
    m("main.header.check", "Pre-show check", &[Mouse]),
    m("dlg.precheck", "Pre-show check", &[Mouse]),
    m("main.header.check.always", "Pre-show check before recording or going live", &[Mouse]),
    m("set.inputs.camcheck", "Check cameras", &[Mouse]),
    m("set.inputs.camnotes", "Camera's own settings", &[Mouse]),
    m("main.header.screen", "Second screen on or off (⋯ beside the transitions)", &[Mouse]),
    m("win.display", "Second screen", &[Mouse]),
    m("main.header.webcam", "Virtual camera on or off (⋯ beside the transitions)", &[Mouse]),
    m("main.header.clock", "Clock, 12 or 24 hour", &[Mouse]),
    // ---- header, left: show, recording, stream
    m("main.header.logo", "About Cutaway", &[Mouse]),
    m("win.about", "About", &[Mouse]),
    m("main.header.show", "Show menu", &[Mouse]),
    m("menu.show.switch", "Switch to another show", &[Mouse]),
    m("dlg.confirm.switch", "Switch show?", &[Mouse]),
    m("menu.show.save_as", "Save as a show", &[Mouse]),
    m("main.rec.record", "Record", &[Mouse]),
    m("main.rec.stop", "Stop recording", &[Mouse]),
    m("dlg.confirm.stoprec", "Stop recording?", &[Mouse]),
    m("main.rec.marker", "Marker", &[Mouse]),
    m("dlg.marker_name", "Named marker", &[Key]),
    m("menu.markers", "Markers so far", &[Mouse]),
    m("main.rec.clip", "Clip", &[Mouse]),
    m("main.rec.replay", "Replay", &[Mouse]),
    m("ctx.replay", "Replay angle and slow motion", &[RightClick]),
    m("main.rec.recent", "Recent recordings", &[Mouse]),
    m("main.rec.takecard", "Last recording", &[Mouse]),
    m("main.stream.golive", "Go live", &[Mouse]),
    m("main.stream.setup", "Set up streaming", &[Mouse]),
    m("main.stream.live", "End the stream", &[Mouse]),
    m("dlg.confirm.endstream", "End the stream?", &[Mouse]),
    m("main.stream.panel", "Stream", &[Display]),
    m("main.stream.scheduled", "Scheduled stream", &[Display]),
    // ---- monitors and Edit layout
    m("mon.engine_error", "Engine problem", &[Mouse]),
    Route { id: "mon.starting", label: "Starting", was: &[Display], legacy: false },
    m("mon.waiting.rescue", "Recovered recording", &[Mouse]),
    Route { id: "mon.preview", label: "Preview", was: &[Display], legacy: false },
    Route { id: "mon.preview.take", label: "Take", was: &[Mouse], legacy: false },
    Route { id: "mon.preview.cut", label: "Cut", was: &[Mouse], legacy: false },
    m("mon.tall", "Vertical monitor", &[Mouse]),
    Route { id: "mon.program", label: "Program", was: &[Display], legacy: false },
    m("mon.edit.overlay", "Move and size on the picture", &[Mouse]),
    m("mon.edit.toolbar", "Edit layout toolbar", &[Mouse]),
    m("edit.done", "Done editing", &[Mouse]),
    m("edit.redo", "Redo", &[Mouse]),
    m("edit.undo", "Undo", &[Mouse]),
    m("edit.frame.add", "Add source", &[Mouse]),
    m("edit.frame.remove", "Remove source", &[Mouse]),
    m("edit.frame.front", "To front", &[Mouse]),
    m("edit.frame.full", "Whole screen", &[Mouse]),
    m("edit.frame.fitfill", "Fit in frame or fill frame", &[Mouse]),
    m("edit.frame.zoom", "Zoom", &[Mouse]),
    m("edit.frame.reset", "Reset picture", &[Mouse]),
    m("edit.scene.name", "Scene name", &[Mouse]),
    m("menu.edit.audio", "Scene audio", &[Mouse]),
    m("menu.edit.cues", "Scene cues", &[Mouse]),
    m("menu.edit.newscene", "New scene", &[Mouse]),
    m("edit.scene.reset", "Reset scene to layout", &[Mouse]),
    m("edit.scene.duplicate", "Duplicate scene", &[Mouse]),
    m("edit.scene.delete", "Remove scene", &[Mouse]),
    // ---- multiview
    Route { id: "mv.tile", label: "Multiview tile", was: &[Mouse], legacy: false },
    Route { id: "mv.media", label: "Media play, next, restart", was: &[Mouse], legacy: false },
    Route { id: "mv.framing", label: "Who a close-up is following", was: &[Mouse], legacy: false },
    Route { id: "ctx.mv.framing", label: "Follow and shot", was: &[RightClick], legacy: false },
    Route { id: "ctx.mv.playlist", label: "Playlist", was: &[RightClick], legacy: false },
    Route { id: "ctx.mv.split", label: "Split into close-ups", was: &[RightClick], legacy: false },
    m("mv.guest_warn", "Guest link warning", &[Hover]),
    // ---- scene bank
    Route { id: "bank.transition", label: "Transition", was: &[Mouse], legacy: false },
    Route { id: "bank.ftb", label: "Fade to black", was: &[Mouse], legacy: false },
    Route { id: "bank.ms", label: "Transition length", was: &[Mouse], legacy: false },
    Route { id: "bank.preview", label: "Preview on or off", was: &[Mouse], legacy: false },
    Route { id: "bank.auto", label: "Auto-switching", was: &[Mouse], legacy: false },
    Route { id: "bank.cc", label: "Captions", was: &[Mouse], legacy: false },
    m("bank.edit", "Edit layout", &[Mouse]),
    Route { id: "bank.scene", label: "Scenes", was: &[Mouse], legacy: false },
    Route { id: "bank.overflow", label: "More scenes", was: &[Mouse], legacy: false },
    // ---- right-column panels
    m("panel.heading.fold", "Fold a panel", &[Mouse]),
    m("panel.heading.reorder", "Move a panel", &[Mouse]),
    m("panel.heading.setup", "Set up a panel", &[Mouse]),
    m("panel.column.width", "Panel column width", &[Mouse]),
    m("panel.rundown", "Rundown", &[Mouse]),
    m("menu.rundown.goto", "Go to a segment", &[Mouse]),
    m("panel.guests", "Guests", &[Mouse]),
    m("win.guest_qr", "Guest link QR code", &[Mouse]),
    m("panel.sound", "Sound pads", &[Mouse]),
    m("panel.sound.talk", "Talkback", &[Mouse]),
    m("panel.graphics", "Graphics", &[Mouse]),
    m("panel.graphics.edit_title", "Edit a title", &[Mouse]),
    m("dlg.title", "Title", &[Mouse]),
    m("panel.graphics.reload", "Reload a web graphic", &[Mouse]),
    m("panel.graphics.rotation", "Graphics taking turns", &[Mouse]),
    m("ctx.clock", "Start, pause and reset a timer", &[RightClick]),
    m("panel.macros", "Macros", &[Mouse]),
    m("panel.ptz", "Close-ups & PTZ panel", &[Mouse]),
    m("ctx.ptz.preset", "PTZ presets", &[Mouse, RightClick]),
    m("panel.comments", "Viewer comments", &[Mouse]),
    m("panel.prompter", "Teleprompter", &[Mouse]),
    m("panel.uploads", "Uploads", &[Mouse]),
    m("panel.audio", "Audio", &[Mouse]),
    m("audio.fader", "Fader", &[Mouse]),
    m("audio.onoff", "Mic on or off", &[Mouse]),
    m("audio.solo", "Listen to one input", &[Mouse]),
    m("audio.phones", "Headphone volume", &[Mouse]),
    // ---- windows and dialogs
    m("dlg.sync", "Measure lip sync", &[Mouse]),
    m("dlg.confirm.quit", "Quit while recording?", &[Mouse]),
    // (Only while there's a support address: src/crash.rs.)
    m("dlg.confirm.crash", "Cutaway closed unexpectedly last time", &[Mouse]),
    m("win.help.email", "Get help by email", &[Mouse]),
    m("win.guide", "First-show guide", &[Mouse]),
    // ---- the Settings window
    m("set.frame.titlebar", "Settings title bar", &[Mouse]),
    m("set.frame.find", "Find a setting", &[Mouse]),
    m("set.frame.revert", "Revert", &[Mouse]),
    m("set.frame.problem", "Go to the problem", &[Mouse]),
    m("set.frame.ok", "OK", &[Mouse]),
    m("set.frame.apply", "Apply", &[Mouse]),
    m("set.frame.cancel", "Cancel", &[Mouse]),
    m("set.modal.discard", "Discard changes?", &[Mouse]),
    m("set.modal.reset", "Reset settings", &[Mouse]),
    m("set.modal.remove", "Remove?", &[Mouse]),
    m("set.inputs.sources", "All sources", &[Mouse]),
    m("set.inputs.audio", "Inputs", &[Mouse]),
    m("set.inputs.guests", "Guests", &[Mouse]),
    m("set.sound.mixing", "Mixer", &[Mouse]),
    m("set.sound.pads", "Pads", &[Mouse]),
    m("set.sound.syrinscape", "Syrinscape", &[Mouse]),
    m("set.look.program", "Program picture", &[Mouse]),
    m("set.look.graphics", "All graphics", &[Mouse]),
    m("set.look.captions", "Captions", &[Mouse]),
    m("set.show.scenes", "Scenes", &[Mouse]),
    m("set.scenes.defaults", "Add missing layouts", &[Mouse]),
    m("set.show.switching", "Switching", &[Mouse]),
    m("set.show.rundown", "Rundown", &[Mouse]),
    m("set.show.macros", "Macros", &[Mouse]),
    m("set.show.prompter", "Teleprompter", &[Mouse]),
    m("set.show.comments", "Viewer comments", &[Mouse]),
    m("set.output.recording", "Quality and files", &[Mouse]),
    m("set.output.streaming", "Streaming", &[Mouse]),
    m("set.output.vertical", "Vertical version", &[Mouse]),
    m("set.output.upload", "Upload", &[Mouse]),
    m("set.output.outputs", "Screens & virtual camera", &[Mouse]),
    m("set.general.general", "General", &[Mouse]),
    m("set.general.control", "Remote control", &[Mouse]),
    m("set.general.shortcuts", "Shortcuts", &[Mouse]),
    m("set.general.diagnostics", "Diagnostics", &[Mouse]),
    // ---- keys
    m("key.settings", "Settings key", &[Key]),
    m("key.undo", "Undo key", &[Key]),
    m("key.redo", "Redo key", &[Key]),
    m("key.record", "Record key", &[Key]),
    m("key.transition", "Transition key", &[Key]),
    m("key.edit", "Edit layout key", &[Key]),
    m("key.marker", "Marker key", &[Key]),
    m("key.marker_named", "Named marker key", &[Key]),
    m("key.auto", "Auto-switching key", &[Key]),
    m("key.take", "Take key", &[Key]),
    m("key.cut", "Cut key", &[Key]),
    m("key.captions", "Captions key", &[Key]),
    m("key.segment_next", "Next segment key", &[Key]),
    m("key.segment_prev", "Previous segment key", &[Key]),
    m("key.clip", "Clip key", &[Key]),
    m("key.talkback", "Talkback key", &[Key]),
    Route { id: "key.back", label: "Last scene", was: &[Key], legacy: false },
    m("key.number", "Scene and source number keys", &[Key]),
    m("key.graphic", "Graphic keys", &[Key]),
    m("key.pad", "Sound pad keys", &[Key]),
    m("key.custom", "Your own keys", &[Key]),
    m("key.display", "Second screen keys", &[Key]),
    m("key.vcam", "Virtual camera key", &[Key]),
    m("key.screen", "Second screen on or off key", &[Key]),
    m("key.prompter_page", "Prompter page keys", &[Key]),
    // ---- commands
    m("cmd.scene", "scene", CMD),
    m("cmd.source", "source", CMD),
    m("cmd.take", "take", CMD),
    m("cmd.cut", "cut", CMD),
    m("cmd.transition", "transition", CMD),
    m("cmd.ftb", "ftb", CMD),
    m("cmd.record", "record", CMD),
    m("cmd.stop", "stop", CMD),
    m("cmd.golive", "golive", CMD),
    m("cmd.endstream", "endstream", CMD),
    m("cmd.marker", "marker", CMD),
    m("cmd.graphic", "graphic", CMD),
    m("cmd.title", "title", CMD),
    m("cmd.captions", "captions", CMD),
    m("cmd.auto", "auto", CMD),
    m("cmd.gain", "gain", CMD),
    m("cmd.mute", "mute", CMD),
    m("cmd.talkback", "talkback", CMD),
    m("cmd.pad", "pad", CMD),
    m("cmd.syrinscape", "syrinscape", CMD),
    m("cmd.timer", "timer", CMD),
    m("cmd.rundown", "rundown", CMD),
    m("cmd.media", "media", CMD),
    m("cmd.clip:N", "clip:N", CMD),
    m("cmd.replay:N", "replay:N", CMD),
    m("cmd.macro", "macro", CMD),
    m("cmd.wait", "wait", CMD),
    m("cmd.ptz", "ptz", CMD),
    m("cmd.prompter", "prompter", CMD),
    m("cmd.comment", "comment", CMD),
    m("cmd.guest", "guest", CMD),
    m("cmd.vcam", "vcam", CMD),
    m("cmd.screen", "screen", CMD),
    // ---- the phone remote and the prompter page
    m("rem.pin", "PIN", &[Phone]),
    m("rem.header.record", "Phone: Record", &[Phone]),
    m("rem.header.live", "Phone: Go live", &[Phone]),
    m("rem.header.marker", "Phone: Marker", &[Phone]),
    m("rem.header.clip", "Phone: Clip", &[Phone]),
    m("rem.header.replay", "Phone: Replay", &[Phone]),
    m("rem.header.ftb", "Phone: Fade to black", &[Phone]),
    m("rem.status", "Phone: status", &[Phone]),
    m("rem.monitor", "Phone: program picture", &[Phone]),
    m("rem.cut_take", "Phone: Cut and Take", &[Phone]),
    m("rem.rundown", "Phone: rundown", &[Phone]),
    m("rem.scenes", "Phone: scenes", &[Phone]),
    m("rem.switching", "Phone: switching", &[Phone]),
    m("rem.graphics", "Phone: graphics", &[Phone]),
    m("rem.macros", "Phone: macros", &[Phone]),
    m("rem.ptz", "Phone: PTZ", &[Phone]),
    m("rem.prompter", "Phone: teleprompter", &[Phone]),
    m("rem.comments", "Phone: viewer comments", &[Phone]),
    m("rem.timers", "Phone: timers", &[Phone]),
    m("rem.sound", "Phone: sound pads", &[Phone]),
    m("rem.audio", "Phone: audio", &[Phone]),
    m("rem.media", "Phone: media", &[Phone]),
    m("rem.tally_links", "Phone: tally lights", &[Phone]),
    m("rem.vcam", "Phone: virtual camera", &[Phone]),
    m("rem.tally", "Tally light page", &[Phone]),
    m("prompt.page", "Prompter page", &[Phone]),
    // ---- HTTP
    m("api.state", "/api/state", &[Http]),
    m("api.ws", "/api/ws", &[Http]),
    m("api.action", "/api/action", &[Http]),
    m("api.prompter", "/api/prompter", &[Http]),
    m("api.program_jpg", "/api/program.jpg", &[Http]),
    m("api.tally", "/api/tally", &[Http]),
    m("api.key_png", "/api/key images", &[Http]),
    m("api.icon", "/icon.png", &[Http]),
    // ---- Stream Deck (its 30 actions), OSC and MIDI
    m("sd.*", "Stream Deck actions", &[StreamDeck]),
    m("osc.in", "OSC commands", &[Osc]),
    m("osc.feedback", "OSC feedback", &[Osc]),
    m("midi.in", "MIDI notes and faders", &[Midi]),
    m("midi.learn", "MIDI learn", &[Mouse]),
    m("midi.lights", "MIDI pad lights", &[Midi]),
    // ---- the command line
    m("cli.version", "Version (--version)", &[Cli]),
    m("cli.list_devices", "List devices (--list-devices)", &[Cli]),
    m("cli.vcam_install", "--vcam-install", &[Cli]),
    m("cli.vcam_uninstall", "--vcam-uninstall", &[Cli]),
    m("cli.config", "Settings file (--config)", &[Cli]),
    m("cli.demo", "--demo", &[Cli]),
    m("cli.init", "--init", &[Cli]),
    m("cli.probe_encoders", "Check formats, test encoders (--probe-encoders)", &[Cli]),
    m("cli.stream_to", "--stream-to", &[Cli]),
    m("cli.measure_sync", "Measure lip sync (--measure-sync)", &[Cli]),
    m("cli.headless", "--headless", &[Cli]),
    m("cli.restream_test", "--restream-test", &[Cli]),
    m("cli.ui_test", "--ui-test", &[Cli]),
];

/// The route with this id.
pub fn route(id: &str) -> Option<&'static Route> {
    ROUTES.iter().find(|r| r.id == id)
}
