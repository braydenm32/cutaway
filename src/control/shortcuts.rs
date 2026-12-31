//! Keyboard shortcuts: the built-in ones (each can be moved to another key
//! or turned off) and your own, which run any command.

use super::Action;
use crate::config::KeysConfig;
use eframe::egui::{Key, Modifiers};

/// A key with the modifiers held for it. `command` is ⌘ on a Mac and Ctrl
/// elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub key: Key,
    pub command: bool,
    pub shift: bool,
    pub alt: bool,
}

impl KeyCombo {
    pub const fn plain(key: Key) -> KeyCombo {
        KeyCombo { key, command: false, shift: false, alt: false }
    }

    pub fn new(key: Key, m: Modifiers) -> KeyCombo {
        KeyCombo { key, command: m.command, shift: m.shift, alt: m.alt }
    }

    /// "Cmd+Shift+G", "F5", "Space" (Cmd, Ctrl and ⌘ all mean ⌘ on a Mac
    /// and Ctrl elsewhere; Alt and Option are the same).
    pub fn parse(s: &str) -> Option<KeyCombo> {
        let s = s.trim();
        if s.is_empty() {
            return None;
        }
        let (mut command, mut shift, mut alt) = (false, false, false);
        let mut key = None;
        // "+" on its own is the plus key ("Cmd++").
        let parts: Vec<&str> = if let Some(head) = s.strip_suffix("++") { head.split('+').chain(["+"]).collect() } else { s.split('+').collect() };
        for p in parts {
            let p = p.trim();
            match p.to_lowercase().as_str() {
                "cmd" | "command" | "ctrl" | "control" | "⌘" | "^" => command = true,
                "shift" | "⇧" => shift = true,
                "alt" | "option" | "opt" | "⌥" => alt = true,
                "" => {}
                _ => {
                    if key.is_some() {
                        return None;
                    }
                    key = Key::from_name(p).or_else(|| Key::from_name(&p.to_uppercase())).or_else(|| Key::from_name(&capitalized(p)));
                    key?;
                }
            }
        }
        let key = key?;
        if is_modifier(key) {
            return None;
        }
        Some(KeyCombo { key, command, shift, alt })
    }

    /// As stored: "Cmd+Shift+G".
    pub fn code(&self) -> String {
        let mut s = String::new();
        if self.command {
            s.push_str("Cmd+");
        }
        if self.alt {
            s.push_str("Alt+");
        }
        if self.shift {
            s.push_str("Shift+");
        }
        s.push_str(self.key.name());
        s
    }

    /// As people on this computer write it: "⌘⇧G" on a Mac, "Ctrl+Shift+G"
    /// on Windows.
    pub fn label(&self) -> String {
        let key = match self.key {
            Key::Comma => ",",
            Key::Period => ".",
            Key::Plus => "+",
            Key::Minus => "-",
            k => k.name(),
        };
        if cfg!(target_os = "macos") {
            let mut s = String::new();
            if self.alt {
                s.push('⌥');
            }
            if self.shift {
                s.push('⇧');
            }
            if self.command {
                s.push('⌘');
            }
            s.push_str(key);
            s
        } else {
            let mut s = String::new();
            if self.command {
                s.push_str("Ctrl+");
            }
            if self.alt {
                s.push_str("Alt+");
            }
            if self.shift {
                s.push_str("Shift+");
            }
            s.push_str(key);
            s
        }
    }

    /// Keys taken by the numbered shortcuts (scenes, graphics, pads), which
    /// stay where they are.
    pub fn is_numbered(&self) -> bool {
        let digit = DIGITS.contains(&self.key) || self.key == TENTH;
        let f = PAD_KEYS.contains(&self.key);
        (digit && !self.command && (!self.shift || !self.alt)) || (f && !self.command && !self.alt && !self.shift)
    }
}

/// Shift, Ctrl, Alt and ⌘ on their own: never a shortcut's key.
pub fn is_modifier(key: Key) -> bool {
    matches!(key, Key::ShiftLeft | Key::ShiftRight | Key::ControlLeft | Key::ControlRight | Key::AltLeft | Key::AltRight | Key::SuperLeft | Key::SuperRight)
}

fn capitalized(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + &c.as_str().to_lowercase()).unwrap_or_default()
}

pub const DIGITS: [Key; 9] = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
/// 0: the tenth scene (and Alt+0 the tenth graphic), after 1–9.
pub const TENTH: Key = Key::Num0;

/// The key the numbered shortcuts see for a press: the number key itself
/// when it typed a symbol instead. Shift+1 types "!" on most keyboards (and
/// on a German one Shift+7 types "/", Shift+0 "=" and ⌥5 "["), which egui
/// reports as that symbol's key; where the key is on the keyboard
/// (`physical`) still says it's the 1. Anything else stays as it is: a key
/// that types a digit, and the number pad's arrows with Num Lock off.
pub fn numbered_combo(combo: KeyCombo, physical: Option<Key>) -> KeyCombo {
    let is_digit = |k: Key| DIGITS.contains(&k) || k == TENTH;
    match physical {
        Some(p) if is_digit(p) && !is_digit(combo.key) && is_symbol(combo.key) => KeyCombo { key: p, ..combo },
        _ => combo,
    }
}

/// What a held key is remembered by, so letting it go is noticed: its place
/// on the keyboard, not what it types, which changes if Shift is let go
/// first (Shift+/ goes down as "?" and comes up as "/").
pub fn held_place(key: Key, physical: Option<Key>) -> Key {
    physical.unwrap_or(key)
}

/// Keys egui names after the symbol they type.
fn is_symbol(key: Key) -> bool {
    use Key::*;
    matches!(key, Colon | Comma | Backslash | Slash | Pipe | Questionmark | Exclamationmark | OpenBracket | CloseBracket | OpenCurlyBracket | CloseCurlyBracket | Backtick | Minus | Period | Plus | Equals | Semicolon | Quote)
}

/// The number key for the i-th scene or graphic (from 0): 1–9, then 0.
pub fn number_key(i: usize) -> Option<Key> {
    DIGITS.get(i).copied().or((i == 9).then_some(TENTH))
}

/// The same as people write it: "1"…"9", "0".
pub fn number_label(i: usize) -> Option<String> {
    number_key(i).map(|k| KeyCombo::plain(k).label())
}
pub const PAD_KEYS: [Key; 12] = [Key::F1, Key::F2, Key::F3, Key::F4, Key::F5, Key::F6, Key::F7, Key::F8, Key::F9, Key::F10, Key::F11, Key::F12];

/// The shortcuts Cutaway comes with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Builtin {
    Settings,
    Undo,
    Redo,
    Record,
    Transition,
    Edit,
    Marker,
    Auto,
    Take,
    CutPreview,
    Captions,
    NextSegment,
    PreviousSegment,
    Clip,
    Talkback,
    /// Back to the scene on air before this one.
    Back,
    /// A marker now, then type its name.
    NamedMarker,
    /// ⌘K: search settings, pages and the desk.
    Search,
    /// The virtual camera on or off (no key until you give it one).
    VirtualCamera,
    /// The second screen on or off (no key until you give it one).
    SecondScreen,
}

impl Builtin {
    pub const ALL: [Builtin; 20] = [
        Builtin::Take,
        Builtin::CutPreview,
        Builtin::Back,
        Builtin::Transition,
        Builtin::Auto,
        Builtin::Captions,
        Builtin::Marker,
        Builtin::NamedMarker,
        Builtin::Clip,
        Builtin::Talkback,
        Builtin::NextSegment,
        Builtin::PreviousSegment,
        Builtin::VirtualCamera,
        Builtin::SecondScreen,
        Builtin::Edit,
        Builtin::Undo,
        Builtin::Redo,
        Builtin::Record,
        Builtin::Settings,
        Builtin::Search,
    ];

    /// Its name in the settings file.
    pub fn id(self) -> &'static str {
        match self {
            Builtin::Settings => "settings",
            Builtin::Undo => "undo",
            Builtin::Redo => "redo",
            Builtin::Record => "record",
            Builtin::Transition => "transition",
            Builtin::Edit => "edit",
            Builtin::Marker => "marker",
            Builtin::Auto => "auto",
            Builtin::Take => "take",
            Builtin::CutPreview => "cut",
            Builtin::Captions => "captions",
            Builtin::NextSegment => "next",
            Builtin::PreviousSegment => "previous",
            Builtin::Clip => "clip",
            Builtin::Talkback => "talkback",
            Builtin::Back => "back",
            Builtin::NamedMarker => "named_marker",
            Builtin::Search => "search",
            Builtin::VirtualCamera => "vcam",
            Builtin::SecondScreen => "screen",
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Builtin::Settings => "Open the settings area you last had open",
            Builtin::Undo => "Undo a change to a scene, a title's text or a setting",
            Builtin::Redo => "Redo",
            Builtin::Record => "Start / stop recording",
            Builtin::Transition => "Switch between Cut and your transition",
            Builtin::Edit => "Open or close Edit layout",
            Builtin::Marker => "Add a marker while recording",
            Builtin::Auto => "Automatic switching on / off",
            Builtin::Take => "Take the preview scene to program (preview mode)",
            Builtin::CutPreview => "Cut the preview scene to program (preview mode)",
            Builtin::Captions => "Live captions on screen / off",
            Builtin::NextSegment => "Next rundown segment",
            Builtin::PreviousSegment => "Previous rundown segment",
            Builtin::Clip => "Save a clip of the last few seconds while recording",
            Builtin::Talkback => "Talkback: your mic in the presenters' ears while held",
            Builtin::Back => "Back to the last scene (the one on air before this)",
            Builtin::NamedMarker => "Add a marker and type its name while recording",
            Builtin::Search => "Search settings, pages and the Show screen (works while typing too)",
            Builtin::VirtualCamera => "Virtual camera on / off (the program as a camera in Zoom, Teams, Meet…)",
            Builtin::SecondScreen => "Second screen on / off",
        }
    }

    pub fn defaults(self) -> Vec<KeyCombo> {
        let cmd = |key| KeyCombo { key, command: true, shift: false, alt: false };
        match self {
            Builtin::Settings => vec![cmd(Key::Comma)],
            Builtin::Undo => vec![cmd(Key::Z)],
            Builtin::Redo => {
                let mut v = vec![KeyCombo { key: Key::Z, command: true, shift: true, alt: false }];
                if !cfg!(target_os = "macos") {
                    v.push(cmd(Key::Y));
                }
                v
            }
            Builtin::Record => vec![cmd(Key::R)],
            Builtin::Transition => vec![KeyCombo::plain(Key::T)],
            Builtin::Edit => vec![KeyCombo::plain(Key::E)],
            Builtin::Marker => vec![KeyCombo::plain(Key::M)],
            Builtin::Auto => vec![KeyCombo::plain(Key::A)],
            Builtin::Take => vec![KeyCombo::plain(Key::Space)],
            Builtin::CutPreview => vec![KeyCombo::plain(Key::Enter)],
            Builtin::Captions => vec![KeyCombo::plain(Key::C)],
            Builtin::NextSegment => vec![KeyCombo::plain(Key::N)],
            Builtin::PreviousSegment => vec![KeyCombo { key: Key::N, command: false, shift: true, alt: false }],
            Builtin::Clip => vec![KeyCombo::plain(Key::K)],
            Builtin::Talkback => vec![KeyCombo::plain(Key::B)],
            Builtin::Back => vec![KeyCombo::plain(Key::Backspace)],
            Builtin::NamedMarker => vec![KeyCombo { key: Key::M, command: false, shift: true, alt: false }],
            Builtin::Search => vec![cmd(Key::K)],
            // No key of their own: pick one here if you use them.
            Builtin::VirtualCamera | Builtin::SecondScreen => Vec::new(),
        }
    }
}

/// What a key does.
#[derive(Clone, Debug, PartialEq)]
pub enum Binding {
    Builtin(Builtin),
    /// One of yours: a command (its text, as typed).
    Command(String),
}

/// Every shortcut, resolved from the settings.
#[derive(Clone, Debug, Default)]
pub struct Keymap {
    pub keys: Vec<(KeyCombo, Binding)>,
    /// Keys given two jobs, and other mistakes, in plain words.
    pub problems: Vec<String>,
    /// Built-in shortcuts whose key one of yours has taken, with that key:
    /// they don't work there any more.
    pub taken: Vec<(Builtin, KeyCombo)>,
}

/// The keys a built-in shortcut is on now: as set, or its defaults.
pub fn builtin_keys(cfg: &KeysConfig, b: Builtin) -> Vec<KeyCombo> {
    match cfg.builtin.get(b.id()) {
        Some(set) => split_keys(set).into_iter().filter_map(KeyCombo::parse).collect(),
        None => b.defaults(),
    }
}

/// "Cmd+R, F5" → ["Cmd+R", "F5"]. A comma where a key goes is the comma
/// key: "Cmd+," stays whole.
pub fn split_keys(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, c) in s.char_indices() {
        let part = s[start..i].trim();
        if c == ',' && !part.is_empty() && !part.ends_with('+') {
            out.push(part);
            start = i + 1;
        }
    }
    let last = s[start..].trim();
    if !last.is_empty() {
        out.push(last);
    }
    out
}

impl Keymap {
    pub fn new(cfg: &KeysConfig) -> Keymap {
        let mut map = Keymap::default();
        let add = |map: &mut Keymap, combo: KeyCombo, binding: Binding, what: String| {
            if combo.is_numbered() {
                map.problems.push(format!("{} is already used by the numbered shortcuts (scenes, graphics and pads), so it can't also be {what}", combo.label()));
                return;
            }
            if let Some((_, other)) = map.keys.iter().find(|(c, _)| *c == combo) {
                let other = match other {
                    Binding::Builtin(b) => b.describe().to_string(),
                    Binding::Command(c) => format!("\"{c}\""),
                };
                map.problems.push(format!("{} is set for both {other} and {what}: only the first works", combo.label()));
                return;
            }
            map.keys.push((combo, binding));
        };
        // Yours first: they win over a built-in on the same key.
        for (i, k) in cfg.custom.iter().enumerate() {
            if k.key.trim().is_empty() && k.command.trim().is_empty() {
                continue;
            }
            let Some(combo) = KeyCombo::parse(&k.key) else {
                map.problems.push(format!("Shortcut {}: \"{}\" isn't a key Cutaway knows", i + 1, k.key));
                continue;
            };
            if let Some(p) = command_problem(&k.key, &k.command) {
                map.problems.push(p);
                continue;
            }
            add(&mut map, combo, Binding::Command(k.command.trim().to_string()), format!("\"{}\"", k.command.trim()));
        }
        for b in Builtin::ALL {
            if let Some(set) = cfg.builtin.get(b.id()) {
                for part in split_keys(set) {
                    if KeyCombo::parse(part).is_none() {
                        map.problems.push(format!("{}: \"{}\" isn't a key Cutaway knows", b.describe(), part.trim()));
                    }
                }
            }
            for combo in builtin_keys(cfg, b) {
                // (A built-in on a key you've taken steps aside; the
                // Shortcuts page says so on its row.)
                if map.keys.iter().any(|(c, bind)| *c == combo && matches!(bind, Binding::Command(_))) {
                    map.taken.push((b, combo));
                    continue;
                }
                add(&mut map, combo, Binding::Builtin(b), b.describe().to_lowercase());
            }
        }
        map
    }

    pub fn find(&self, combo: KeyCombo) -> Option<&Binding> {
        self.keys.iter().find(|(c, _)| *c == combo).map(|(_, b)| b)
    }

    /// The keys for a built-in, as people write them ("" when it's off).
    pub fn label_of(&self, b: Builtin) -> String {
        self.keys.iter().filter(|(_, x)| *x == Binding::Builtin(b)).map(|(c, _)| c.label()).collect::<Vec<_>>().join(" / ")
    }
}

/// A command that's held, like a sound pad or moving a camera: press on the
/// way down, let go on the way up.
pub fn release_of(command: &str) -> Option<Action> {
    match Action::parse(command).ok()? {
        Action::Pad(t, super::PadCmd::Press) => Some(Action::Pad(t, super::PadCmd::Release)),
        Action::Talkback(super::Toggle::On) => Some(Action::Talkback(super::Toggle::Off)),
        Action::Ptz(t, super::PtzCmd::Drive { .. } | super::PtzCmd::Zoom(_)) => Some(Action::Ptz(t, super::PtzCmd::Stop)),
        _ => None,
    }
}

/// A page listing every shortcut, to print and keep by the keyboard.
pub fn cheat_sheet(cfg: &crate::config::Config) -> String {
    let map = Keymap::new(&cfg.keys);
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let (alt, shift) = if cfg!(target_os = "macos") { ("⌥", "⇧") } else { ("Alt+", "Shift+") };
    let mut rows: Vec<(String, String)> = Vec::new();
    let scenes = cfg.effective_scenes();
    // 1–9, then 0 for the tenth.
    let digit = |i: usize| ((i + 1) % 10).to_string();
    for (i, s) in scenes.iter().take(10).enumerate() {
        rows.push((digit(i), format!("Take {} ({shift}{} cuts straight to it)", s.name, digit(i))));
    }
    for (i, g) in cfg.graphics.iter().take(10).enumerate() {
        rows.push((format!("{alt}{}", digit(i)), format!("Show / hide {}", g.name)));
    }
    for (i, p) in cfg.pads.iter().take(12).enumerate() {
        rows.push((format!("F{}", i + 1), format!("Sound pad: {}", p.name)));
    }
    for (combo, b) in &map.keys {
        let what = match b {
            Binding::Builtin(b) => b.describe().to_string(),
            Binding::Command(c) => describe_command(cfg, c),
        };
        rows.push((combo.label(), what));
    }
    rows.extend(editor_keys().map(|(k, what)| (k, what.to_string())));
    let body: String = rows.iter().map(|(k, w)| format!("<tr><td><kbd>{}</kbd></td><td>{}</td></tr>\n", esc(k), esc(w))).collect();
    let show = if cfg.ui.profile.is_empty() { String::new() } else { format!(" · {}", esc(&cfg.ui.profile)) };
    let fn_note = if cfg!(target_os = "macos") { format!(" {}", esc(MAC_FN_KEYS)) } else { String::new() };
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Cutaway shortcuts</title><style>\
         body{{font:14px -apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif;margin:32px;color:#111}}\
         h1{{font-size:20px;margin:0 0 4px}} p{{color:#666;margin:0 0 18px}}\
         table{{border-collapse:collapse;width:100%;columns:2}} td{{padding:5px 10px;border-bottom:1px solid #ddd;vertical-align:top}}\
         td:first-child{{white-space:nowrap;width:1%}} kbd{{font:600 13px ui-monospace,Menlo,Consolas,monospace;background:#f2f2f2;border:1px solid #ccc;border-radius:4px;padding:1px 6px}}\
         @media print{{body{{margin:12mm}}}}</style></head><body>\
         <h1>Cutaway shortcuts{show}</h1><p>Going live has no key unless you give it one, so a stray key can't start or end a broadcast.{fn_note}</p>\
         <table>{body}</table><script>window.print&&setTimeout(()=>window.print(),300)</script></body></html>"
    )
}

/// The keys Edit layout has for the frame that's picked, with what each
/// does: fixed ones, listed wherever the keys are.
pub fn editor_keys() -> [(String, &'static str); 4] {
    let (command, alt) = if cfg!(target_os = "macos") { ("⌘ + ", "Option + ") } else { ("Ctrl + ", "Alt + ") };
    [
        ("Tab / Shift + Tab".into(), "In Edit layout: pick the next frame, or the one before"),
        ("← ↑ ↓ →".into(), "In Edit layout: move the picked frame a pixel (with Shift, ten)"),
        (format!("{command}← ↑ ↓ →"), "In Edit layout: make the picked frame bigger or smaller by a pixel (with Shift, ten)"),
        (format!("{alt}← ↑ ↓ →"), "In Edit layout: move the picture inside the picked frame (with Shift, ten pixels at a time)"),
    ]
}

/// On a Mac laptop F1–F12 change brightness, volume and so on unless Fn is
/// held: said wherever the sound pad keys are listed.
pub const MAC_FN_KEYS: &str = "On a MacBook, hold Fn with F1–F12 for the sound pads, or turn on \"Use F1, F2, etc. keys as standard function keys\" in System Settings › Keyboard (Keyboard Shortcuts › Function Keys).";

/// Capturing a key on a Mac with Control held: Control isn't a shortcut
/// modifier there (⌘ is), so the key would be saved without it and fire
/// on its own. Some(why) to refuse it.
pub fn capture_problem(m: Modifiers) -> Option<&'static str> {
    (cfg!(target_os = "macos") && m.ctrl && !m.command).then_some("Control isn't used for shortcuts on a Mac: use ⌘, ⇧ or ⌥ with the key instead.")
}

/// What's wrong with the command one of your own keys runs, as `Keymap::new`
/// lists it.
pub fn command_problem(key: &str, command: &str) -> Option<String> {
    let e = Action::parse(command).err()?;
    Some(format!("{}: {e}", KeyCombo::parse(key)?.label()))
}

/// A command in words, from the same list Settings offers. One that was
/// typed says what it does.
pub fn describe_command(cfg: &crate::config::Config, command: &str) -> String {
    super::held_suggestions(cfg).into_iter().find(|(code, _)| code == command.trim()).map(|(_, words)| words).or_else(|| Action::parse(command).ok().map(|a| a.describe())).unwrap_or_else(|| command.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CustomKey, KeysConfig};

    #[test]
    fn keys_read_and_write() {
        let c = KeyCombo::parse("cmd+shift+g").unwrap();
        assert_eq!((c.key, c.command, c.shift, c.alt), (Key::G, true, true, false));
        assert_eq!(c.code(), "Cmd+Shift+G");
        assert_eq!(KeyCombo::parse(&c.code()), Some(c));
        assert_eq!(KeyCombo::parse("Ctrl+Alt+F5").map(|c| c.code()), Some("Cmd+Alt+F5".into()));
        assert_eq!(KeyCombo::parse("space"), Some(KeyCombo::plain(Key::Space)));
        assert_eq!(KeyCombo::parse("Option+1").map(|c| (c.key, c.alt)), Some((Key::Num1, true)));
        assert_eq!(KeyCombo::parse("Cmd++").map(|c| c.key), Some(Key::Plus));
        assert_eq!(KeyCombo::parse("Cmd+,").map(|c| c.key), Some(Key::Comma));
        assert_eq!(split_keys("Cmd+R, F5"), ["Cmd+R", "F5"]);
        assert_eq!(split_keys("Cmd+,"), ["Cmd+,"]);
        assert_eq!(split_keys("Cmd+,, F5"), ["Cmd+,", "F5"]);
        assert_eq!(split_keys(","), [","]);
        assert!(split_keys("  ").is_empty());
        let mut cfg = KeysConfig::default();
        cfg.builtin.insert(Builtin::Settings.id().into(), "Cmd+,".into());
        assert!(Keymap::new(&cfg).problems.is_empty());
        assert_eq!(builtin_keys(&cfg, Builtin::Settings), Builtin::Settings.defaults());
        assert_eq!(KeyCombo::parse("Shift"), None, "a key is needed");
        assert_eq!(KeyCombo::parse("Ctrl+ControlLeft"), None);
        assert_eq!(KeyCombo::parse("G+H"), None, "one key only");
        assert_eq!(KeyCombo::parse("Hyper+Q"), None);
    }

    #[test]
    fn numbered_keys_stay_put() {
        assert!(KeyCombo::plain(Key::Num3).is_numbered());
        assert!(KeyCombo::parse("Shift+3").unwrap().is_numbered());
        assert!(KeyCombo::parse("Alt+3").unwrap().is_numbered());
        assert!(KeyCombo::plain(Key::F4).is_numbered());
        assert!(!KeyCombo::parse("Cmd+3").unwrap().is_numbered());
        assert!(!KeyCombo::parse("Shift+F4").unwrap().is_numbered());
        assert!(!KeyCombo::plain(Key::G).is_numbered());
    }

    #[test]
    fn shift_and_a_number_is_that_number_key() {
        let shift = Modifiers { shift: true, ..Default::default() };
        let alt = Modifiers { alt: true, ..Default::default() };
        // Shift+1 arrives as "!" (egui's Exclamationmark), with the 1 key's place.
        let c = numbered_combo(KeyCombo::new(Key::Exclamationmark, shift), Some(Key::Num1));
        assert_eq!((c.key, c.shift), (Key::Num1, true));
        assert!(c.is_numbered());
        // A German keyboard: Shift+7 is "/", Shift+0 "=", and on a Mac ⌥5 is "[".
        assert_eq!(numbered_combo(KeyCombo::new(Key::Slash, shift), Some(Key::Num7)).key, Key::Num7);
        assert_eq!(numbered_combo(KeyCombo::new(Key::Equals, shift), Some(Key::Num0)).key, Key::Num0);
        let g = numbered_combo(KeyCombo::new(Key::OpenBracket, alt), Some(Key::Num5));
        assert_eq!((g.key, g.alt), (Key::Num5, true));
        // A French keyboard's 6 key types "-".
        assert_eq!(numbered_combo(KeyCombo::plain(Key::Minus), Some(Key::Num6)).key, Key::Num6);
        // Unchanged: a digit typed, other keys, the number pad's arrows (Num Lock off), and no place known.
        assert_eq!(numbered_combo(KeyCombo::new(Key::Num2, shift), Some(Key::Num2)).key, Key::Num2);
        assert_eq!(numbered_combo(KeyCombo::plain(Key::Slash), Some(Key::Slash)).key, Key::Slash);
        assert_eq!(numbered_combo(KeyCombo::plain(Key::End), Some(Key::Num1)).key, Key::End);
        assert_eq!(numbered_combo(KeyCombo::plain(Key::ArrowLeft), Some(Key::Num4)).key, Key::ArrowLeft);
        assert_eq!(numbered_combo(KeyCombo::new(Key::Exclamationmark, shift), None).key, Key::Exclamationmark);
    }

    #[test]
    fn a_held_key_is_let_go_even_if_shift_went_first() {
        // Down with Shift ("?"), Shift let go, then up ("/").
        assert_eq!(held_place(Key::Questionmark, Some(Key::Slash)), held_place(Key::Slash, Some(Key::Slash)));
        // Another key coming up lets nothing go; no place known: what it types.
        assert_ne!(held_place(Key::Questionmark, Some(Key::Slash)), held_place(Key::Period, Some(Key::Period)));
        assert_eq!(held_place(Key::B, None), Key::B);
    }

    #[test]
    fn yours_and_the_built_in_ones() {
        let mut cfg = KeysConfig::default();
        let map = Keymap::new(&cfg);
        assert!(map.problems.is_empty(), "{:?}", map.problems);
        assert_eq!(map.find(KeyCombo::plain(Key::M)), Some(&Binding::Builtin(Builtin::Marker)));
        assert_eq!(map.find(KeyCombo::parse("Cmd+R").unwrap()), Some(&Binding::Builtin(Builtin::Record)));
        assert_eq!(map.find(KeyCombo::parse("Shift+N").unwrap()), Some(&Binding::Builtin(Builtin::PreviousSegment)));

        // Marker moved to Cmd+M, captions turned off, a key of your own on C.
        cfg.builtin.insert("marker".into(), "Cmd+M".into());
        cfg.builtin.insert("captions".into(), String::new());
        cfg.custom.push(CustomKey { key: "G".into(), command: "graphic:Logo".into() });
        cfg.custom.push(CustomKey { key: "C".into(), command: "pad:Applause".into() });
        let map = Keymap::new(&cfg);
        assert!(map.problems.is_empty(), "{:?}", map.problems);
        assert_eq!(map.find(KeyCombo::plain(Key::M)), None);
        assert_eq!(map.find(KeyCombo::parse("Cmd+M").unwrap()), Some(&Binding::Builtin(Builtin::Marker)));
        assert_eq!(map.find(KeyCombo::plain(Key::G)), Some(&Binding::Command("graphic:Logo".into())));
        assert_eq!(map.find(KeyCombo::plain(Key::C)), Some(&Binding::Command("pad:Applause".into())));
        assert_eq!(map.label_of(Builtin::Captions), "");

        // Yours win over a built-in; two of yours on one key is a problem.
        cfg.custom.push(CustomKey { key: "T".into(), command: "record".into() });
        cfg.custom.push(CustomKey { key: "g".into(), command: "marker".into() });
        cfg.custom.push(CustomKey { key: "2".into(), command: "marker".into() });
        cfg.custom.push(CustomKey { key: "Cmd+J".into(), command: "explode".into() });
        let map = Keymap::new(&cfg);
        assert_eq!(map.find(KeyCombo::plain(Key::T)), Some(&Binding::Command("record".into())));
        assert_eq!(map.label_of(Builtin::Transition), "", "it stepped aside");
        assert_eq!(map.find(KeyCombo::plain(Key::G)), Some(&Binding::Command("graphic:Logo".into())));
        assert_eq!(map.problems.len(), 3, "{:?}", map.problems);
        assert!(map.problems.iter().any(|p| p.contains("both")));
        assert!(map.problems.iter().any(|p| p.contains("numbered")));
        assert!(map.problems.iter().any(|p| p.contains("explode")));
        // The built-in on T is listed as taken by yours.
        assert_eq!(map.taken, vec![(Builtin::Transition, KeyCombo::plain(Key::T))]);
    }

    #[test]
    fn zero_is_the_tenth() {
        assert!(KeyCombo::plain(Key::Num0).is_numbered());
        assert!(KeyCombo::parse("Shift+0").unwrap().is_numbered());
        assert!(!KeyCombo::parse("Cmd+0").unwrap().is_numbered());
        let mut cfg = crate::config::Config::default();
        cfg.scenes = (1..=10).map(|i| crate::scene::Scene { name: format!("S{i}"), ..Default::default() }).collect();
        let html = cheat_sheet(&cfg);
        assert!(html.contains("<kbd>0</kbd></td><td>Take S10"), "{html}");
    }

    #[test]
    fn control_isnt_captured_on_a_mac() {
        let ctrl = Modifiers { ctrl: true, ..Default::default() };
        assert_eq!(capture_problem(ctrl).is_some(), cfg!(target_os = "macos"));
        assert!(capture_problem(Modifiers::COMMAND).is_none());
    }

    #[test]
    fn held_commands_let_go() {
        assert_eq!(release_of("pad:Applause"), Some(Action::Pad(crate::control::Target::Name("Applause".into()), crate::control::PadCmd::Release)));
        assert_eq!(release_of("record"), None);
        assert_eq!(release_of("talkback:on"), Action::parse("talkback:off").ok());
        // A camera moves for as long as the key is down.
        for way in ["left:0.5", "right", "up", "down:0.2", "in", "out:1", "zoomin"] {
            for cam in ["Cam 2", "#2"] {
                assert_eq!(release_of(&format!("ptz:{cam}:{way}")), Action::parse(&format!("ptz:{cam}:stop")).ok(), "{cam} {way}");
            }
        }
        // These do one thing on the press, or go on until they're told: letting go is nothing.
        for once in ["ptz:Cam 2:preset:1", "ptz:Cam 2:store:1", "ptz:Cam 2:home", "ptz:Cam 2:stop", "pad:1:play", "pad:1:stop", "talkback", "talkback:off", "syrinscape:1", "replay", "macro:1", "gain:Mic:-6"] {
            assert!(Action::parse(once).is_ok(), "{once}");
            assert_eq!(release_of(once), None, "{once}");
        }
    }

    #[test]
    fn a_sheet_to_print() {
        let mut cfg = crate::config::Config::default();
        cfg.keys.custom.push(CustomKey { key: "G".into(), command: "record".into() });
        let html = cheat_sheet(&cfg);
        assert!(html.contains("<kbd>G</kbd>"));
        assert!(html.contains("Add a marker while recording"));
    }
}
