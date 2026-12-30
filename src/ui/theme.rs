//! Cutaway's colours and text sizes.
//!
//! The colours belong to the look that's chosen (More › App › General ›
//! Appearance): today's dark, light, or charcoal grey. Each colour is a function
//! (`BG()`, `ACCENT()`, …) that reads the chosen look's palette, so nothing
//! that draws needs to know which look is on. They keep their capital-letter
//! names from when they were constants.
//!
//! The same in every look: red is on air and recording, green is preview,
//! amber is something to check, an orange red is something that failed, and
//! pictures and meters sit on black. Text
//! drawn over a picture or a coloured fill stays white; text on a panel is
//! `TEXT_STRONG()`. What's drawn on black in every look (over a picture, on a
//! meter) takes `DARK`'s greys, not the chosen look's.
//!
//! Corners, margins and button heights are named here too, under the colours.
#![allow(non_snake_case)]
use eframe::egui::{Color32, Margin, Response, Stroke, Ui, WidgetText};
use std::sync::atomic::{AtomicUsize, Ordering};

const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
    Color32::from_rgb(r, g, b)
}

macro_rules! palette {
    ($($(#[$doc:meta])* $field:ident $name:ident),* $(,)?) => {
        /// One look's colours.
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct Palette {
            /// Dark looks start from egui's dark widgets, light from its light ones.
            pub dark: bool,
            $($(#[$doc])* pub $field: Color32,)*
        }
        $($(#[$doc])* pub fn $name() -> Color32 { palette().$field })*
    };
}

palette! {
    /// The page behind everything (and the darkest surface in a dark look).
    bg BG,
    /// Bars, the rail, the column, windows and pop-ups.
    panel PANEL,
    /// Buttons, cards, scene buttons, a camera's name bar.
    raised RAISED,
    /// Dividers and outlines.
    line LINE,
    /// Ordinary text on a panel (egui's labels).
    text TEXT,
    /// Text that matters on a panel: names, values, headings. White in the
    /// dark looks. Not for text over a picture or a coloured fill (white).
    text_strong TEXT_STRONG,
    /// A form's field names in Settings.
    text_label TEXT_LABEL,
    text_dim TEXT_DIM,
    /// A box you type in: set apart from the page (BG) and panels (PANEL)
    /// so an empty one doesn't look like a blank row.
    field FIELD,
    /// Grey example text in an empty box: readable on FIELD, plainly not
    /// what's typed.
    placeholder PLACEHOLDER,
    /// A button's words, and the tick in a tick box.
    button_text BUTTON_TEXT,
    /// The outline of a tick box or a round button, and a slider: seen
    /// against the page, a panel and a card.
    control CONTROL,
    /// A button under the pointer.
    hover HOVER,
    /// The chosen tab, list row or toggle; selected text.
    selection SELECTION,
    /// On air: outlines and dots round what's on it, tally. Red means
    /// this and recording, nothing else that sits beside it (REC is a solid
    /// red pill while recording and grey otherwise, LIVE has its own pink,
    /// buttons like TAKE and FTB aren't red).
    on_air ON_AIR,
    /// The same as a fill, under white text (the program's badge, the scene
    /// and the tiles on air).
    on_air_fill ON_AIR_FILL,
    /// The same as words on a panel or a button.
    on_air_text ON_AIR_TEXT,
    /// A deep red: fills under white text, the program's outline when
    /// nothing is recording.
    on_air_dim ON_AIR_DIM,
    /// Recording: the REC pill is solid this red while a take runs (and
    /// grey, with a grey dot, when it isn't), as is the ● REC chip on the
    /// program picture.
    rec_live REC_LIVE,
    /// A red recording dot.
    rec_dot REC_DOT,
    /// Errors, failures and things that can't be undone, as text and marks:
    /// an orange red, so it's never taken for on air or recording.
    error ERROR,
    /// The same as a fill, under white text (the "no signal" label on the
    /// program picture, a button that deletes for good).
    error_fill ERROR_FILL,
    /// A deep orange red behind a whole message, under white text.
    error_dim ERROR_DIM,
    rec_edge REC_EDGE,
    /// Pressed-and-held across the REC pill (to stop): a see-through dark.
    rec_hold REC_HOLD,
    /// Pressed-and-held across the other hold buttons (Fade to black, a mic
    /// OFF, disconnecting a guest): see-through, not red.
    hold_fill HOLD_FILL,
    /// TAKE: the main switching action (CUT is a plain button).
    take TAKE,
    take_hover TAKE_HOVER,
    neutral_hover NEUTRAL_HOVER,
    /// An input that's off (not heard in the mixes).
    off OFF,
    /// Something to check: text, dots and outlines on a panel.
    amber AMBER,
    /// A soft amber fill, under TEXT_STRONG.
    amber_dim AMBER_DIM,
    /// Amber where it has to glow: a lit button's fill (under black text),
    /// and marks on black (meters, pictures). AMBER in the dark looks.
    amber_bright AMBER_BRIGHT,
    /// Preview, fine, on: text, dots and outlines on a panel.
    green GREEN,
    /// A deep green fill, under white text (PREVIEW).
    green_dim GREEN_DIM,
    /// Green on black (meters, pictures) and under black text.
    green_bright GREEN_BRIGHT,
    accent ACCENT,
    /// The main button of a window or a page, under white text.
    accent_fill ACCENT_FILL,
    /// The accent as a solid label under white text, where a picture may be
    /// behind it (AUTO on the program, the name beside the pointer in a drag).
    accent_solid ACCENT_SOLID,
    /// Edit layout's guide lines, where a frame snaps: a colour nothing
    /// else on the monitors has (they're drawn over the pictures, so it's
    /// the same in every look).
    guide GUIDE,
    /// "On air" for streaming, so it reads differently from recording red.
    live LIVE,
    /// GOING LIVE pulses between these; the GO LIVE button's edge.
    live_dim LIVE_DIM,
    live_glow LIVE_GLOW,
    live_edge LIVE_EDGE,
    /// Text about going live ("Connecting to YouTube").
    live_soft LIVE_SOFT,
    /// Live, but a destination isn't.
    live_trouble LIVE_TROUBLE,
}

/// Text on a selected row (the blue [`SELECTION`] fill): white in every look.
pub fn ON_SELECTION() -> Color32 {
    Color32::WHITE
}
/// The quieter second line on a selected row: a soft white (the usual dim
/// grey can't be read on the blue).
pub fn ON_SELECTION_DIM() -> Color32 {
    Color32::from_white_alpha(215)
}
/// The top of a level meter, where sound is about to clip: the red every
/// meter has (an orange one would run into the amber under it).
pub fn METER_RED() -> Color32 {
    ON_AIR()
}
/// What a level meter's bars stand on: black in every look.
pub fn METER_BACK() -> Color32 {
    rgb(8, 9, 12)
}
/// Where a picture goes, until there is one: near black in every look.
pub fn PICTURE_BACK() -> Color32 {
    rgb(12, 14, 18)
}
/// Second-line text on a camera's name bar while it's in preview (the bar
/// is GREEN_DIM): a soft white (the usual dim grey can't be read on it).
pub fn DIM_ON_PREVIEW() -> Color32 {
    Color32::from_white_alpha(225)
}
/// Longer text on a panel (a viewer's comment), and the AUDIO heading: a
/// little softer than TEXT_STRONG in the dark looks.
pub fn TEXT_SOFT() -> Color32 {
    if palette().dark { Color32::from_gray(225) } else { TEXT_STRONG() }
}
/// The number key on a scene button that isn't on air or next.
pub fn SCENE_KEY() -> Color32 {
    if palette().dark { Color32::from_white_alpha(170) } else { TEXT_DIM() }
}
/// The two labels on the program for what else it goes to, under white text.
/// They're over the picture, so they're the same in every look.
pub fn CHIP_CAMERA() -> Color32 {
    rgb(100, 100, 204)
}
pub fn CHIP_SCREEN() -> Color32 {
    rgb(76, 114, 134)
}
/// A Syrinscape mood or sound that's playing, under black text.
pub fn SOUND_ON() -> Color32 {
    rgb(150, 110, 220)
}
/// The background of a question about removing something: a panel with a
/// little of the error colour in it (less in the light look, or the grey
/// text on it gets faint).
pub fn ERROR_SOFT() -> Color32 {
    error_soft(palette())
}
fn error_soft(p: &Palette) -> Color32 {
    p.panel.lerp_to_gamma(p.error, if p.dark { 0.12 } else { 0.06 })
}
/// The shadow under a card that floats over the desk.
pub fn SHADOW() -> Color32 {
    Color32::from_black_alpha(if palette().dark { 120 } else { 70 })
}

/// How strongly two colours stand apart (the WCAG contrast ratio: 1 is
/// none, 21 is black on white).
fn contrast(a: Color32, b: Color32) -> f32 {
    fn lum(c: Color32) -> f32 {
        let f = |v: u8| {
            let v = v as f32 / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
    }
    let (x, y) = (lum(a), lum(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// `color` as it can be read on `surface`: itself where it can, else moved
/// towards white or black just far enough. For colours that come from
/// outside Cutaway (a viewer's own name colour in a chat).
pub fn readable(color: Color32, surface: Color32) -> Color32 {
    let end = if contrast(Color32::WHITE, surface) > contrast(Color32::BLACK, surface) { Color32::WHITE } else { Color32::BLACK };
    (0..=10).map(|k| color.lerp_to_gamma(end, k as f32 / 10.0)).find(|c| contrast(*c, surface) >= 4.5).unwrap_or(end)
}

/// Dark: Cutaway's look since the start, cool blue-grey.
pub const DARK: Palette = Palette {
    dark: true,
    bg: rgb(14, 16, 20),
    panel: rgb(22, 25, 31),
    raised: rgb(34, 38, 46),
    line: rgb(52, 57, 68),
    text: rgb(140, 140, 140),
    text_strong: Color32::WHITE,
    text_label: rgb(200, 205, 214),
    text_dim: rgb(140, 147, 160),
    field: rgb(27, 31, 39),
    placeholder: rgb(130, 136, 149),
    button_text: rgb(215, 215, 215),
    control: rgb(104, 114, 132),
    hover: rgb(48, 54, 66),
    selection: rgb(40, 90, 160),
    on_air: rgb(232, 52, 64),
    on_air_fill: rgb(222, 42, 54),
    on_air_text: rgb(246, 96, 104),
    on_air_dim: rgb(120, 30, 38),
    rec_live: rgb(204, 38, 48),
    rec_dot: rgb(255, 64, 64),
    error: rgb(255, 116, 76),
    error_fill: rgb(190, 60, 8),
    error_dim: rgb(116, 44, 16),
    rec_edge: rgb(255, 110, 110),
    rec_hold: Color32::from_rgba_premultiplied(0, 0, 0, 110),
    hold_fill: Color32::from_rgba_premultiplied(70, 70, 70, 70),
    take: rgb(52, 112, 204),
    take_hover: rgb(40, 92, 174),
    neutral_hover: rgb(60, 66, 80),
    off: rgb(58, 62, 74),
    amber: rgb(245, 166, 35),
    amber_dim: rgb(110, 72, 16),
    amber_bright: rgb(245, 166, 35),
    green: rgb(58, 196, 112),
    green_dim: rgb(28, 96, 58),
    green_bright: rgb(58, 196, 112),
    accent: rgb(90, 160, 255),
    // ACCENT at 55%, as the "＋ Make a name title" buttons always were.
    accent_fill: Color32::from_rgba_premultiplied(50, 88, 140, 140),
    accent_solid: rgb(52, 112, 204),
    guide: rgb(255, 72, 224),
    live: rgb(214, 40, 120),
    live_dim: rgb(60, 24, 44),
    live_glow: rgb(150, 30, 90),
    live_edge: rgb(110, 30, 70),
    live_soft: rgb(230, 120, 170),
    live_trouble: rgb(170, 90, 20),
};

/// Charcoal grey: plain grey with no colour of its own, like an edit suite,
/// so pictures are judged against a neutral surround.
pub const CHARCOAL: Palette = Palette {
    bg: rgb(22, 22, 22),
    panel: rgb(34, 34, 34),
    raised: rgb(50, 50, 50),
    line: rgb(74, 74, 74),
    text: rgb(158, 158, 158),
    text_label: rgb(208, 208, 208),
    text_dim: rgb(154, 154, 154),
    field: rgb(42, 42, 42),
    placeholder: rgb(145, 145, 145),
    button_text: rgb(222, 222, 222),
    control: rgb(124, 124, 124),
    hover: rgb(66, 66, 66),
    selection: rgb(70, 92, 124),
    neutral_hover: rgb(78, 78, 78),
    off: rgb(72, 72, 72),
    take: rgb(64, 114, 190),
    take_hover: rgb(50, 94, 162),
    accent: rgb(122, 170, 236),
    accent_fill: Color32::from_rgba_premultiplied(67, 94, 130, 140),
    accent_solid: rgb(64, 114, 190),
    on_air_text: rgb(251, 108, 116),
    guide: rgb(255, 72, 224),
    ..DARK
};

/// Light: pale grey panels and white buttons, for bright rooms and daytime.
pub const LIGHT: Palette = Palette {
    dark: false,
    bg: rgb(226, 229, 235),
    panel: rgb(240, 242, 245),
    raised: rgb(252, 252, 253),
    line: rgb(192, 198, 209),
    text: rgb(58, 64, 76),
    text_strong: rgb(16, 19, 25),
    text_label: rgb(58, 64, 76),
    text_dim: rgb(94, 102, 116),
    field: rgb(255, 255, 255),
    placeholder: rgb(108, 115, 129),
    button_text: rgb(43, 48, 58),
    control: rgb(120, 128, 142),
    hover: rgb(238, 242, 248),
    selection: rgb(42, 98, 196),
    on_air: rgb(220, 38, 52),
    on_air_fill: rgb(220, 38, 52),
    on_air_text: rgb(196, 28, 42),
    on_air_dim: rgb(176, 44, 54),
    rec_live: rgb(204, 38, 48),
    rec_dot: rgb(226, 40, 50),
    error: rgb(186, 54, 4),
    error_fill: rgb(190, 60, 8),
    error_dim: rgb(166, 62, 22),
    rec_edge: rgb(240, 120, 126),
    rec_hold: Color32::from_rgba_premultiplied(0, 0, 0, 110),
    hold_fill: Color32::from_rgba_premultiplied(0, 0, 0, 40),
    take: rgb(40, 104, 210),
    take_hover: rgb(28, 84, 180),
    neutral_hover: rgb(228, 233, 242),
    off: rgb(186, 192, 203),
    amber: rgb(146, 84, 0),
    amber_dim: rgb(244, 214, 160),
    amber_bright: rgb(245, 166, 35),
    green: rgb(18, 114, 62),
    green_dim: rgb(24, 122, 68),
    green_bright: rgb(58, 196, 112),
    accent: rgb(26, 98, 204),
    accent_fill: rgb(28, 104, 214),
    accent_solid: rgb(28, 104, 214),
    guide: rgb(255, 72, 224),
    live: rgb(204, 30, 110),
    live_dim: rgb(150, 40, 96),
    live_glow: rgb(204, 30, 110),
    live_edge: rgb(214, 110, 160),
    live_soft: rgb(176, 40, 104),
    live_trouble: rgb(170, 90, 20),
};

const ALL: [Palette; 3] = [DARK, LIGHT, CHARCOAL];
static CURRENT: AtomicUsize = AtomicUsize::new(0);

/// The chosen look's colours.
pub fn palette() -> &'static Palette {
    &ALL[CURRENT.load(Ordering::Relaxed).min(ALL.len() - 1)]
}

/// Which palette a look is: `Look::Match` goes by the computer's own
/// light or dark appearance (dark when it doesn't say).
pub fn palette_for(look: crate::config::Look, system_dark: Option<bool>) -> usize {
    use crate::config::Look;
    match look {
        Look::Dark => 0,
        Look::Light => 1,
        Look::Charcoal => 2,
        Look::Match => {
            if system_dark == Some(false) {
                1
            } else {
                0
            }
        }
    }
}

/// Draws `add`'s tick boxes and round buttons with an outline that can be
/// seen. (egui gives them a button's outline, and a slider's fill: a plain
/// grey square looks ticked.)
pub fn outlined<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let w = &mut ui.visuals_mut().widgets;
    let was = (w.inactive.bg_fill, w.inactive.bg_stroke, w.hovered.bg_fill);
    w.inactive.bg_fill = FIELD();
    w.inactive.bg_stroke = Stroke::new(1.0, CONTROL());
    w.hovered.bg_fill = HOVER();
    let r = add(ui);
    let w = &mut ui.visuals_mut().widgets;
    (w.inactive.bg_fill, w.inactive.bg_stroke, w.hovered.bg_fill) = was;
    r
}

/// `ui.checkbox` and egui's round buttons, `outlined`.
pub trait TickBoxes {
    fn tick_box(&mut self, on: &mut bool, text: impl Into<WidgetText>) -> Response;
    fn round(&mut self, on: bool, text: impl Into<WidgetText>) -> Response;
    fn round_value<V: PartialEq>(&mut self, now: &mut V, this: V, text: impl Into<WidgetText>) -> Response;
}

impl TickBoxes for Ui {
    fn tick_box(&mut self, on: &mut bool, text: impl Into<WidgetText>) -> Response {
        outlined(self, |ui| {
            // (Long words go on to another line where a narrow page ends.)
            let was = ui.style().wrap_mode;
            if crate::settings::narrow_page() {
                ui.style_mut().wrap_mode = Some(eframe::egui::TextWrapMode::Wrap);
            }
            let r = ui.checkbox(on, text.into());
            ui.style_mut().wrap_mode = was;
            r
        })
    }
    fn round(&mut self, on: bool, text: impl Into<WidgetText>) -> Response {
        outlined(self, |ui| ui.radio(on, text.into()))
    }
    fn round_value<V: PartialEq>(&mut self, now: &mut V, this: V, text: impl Into<WidgetText>) -> Response {
        outlined(self, |ui| ui.radio_value(now, this, text.into()))
    }
}

/// Makes palette `index` the one the colours come from. True if it changed
/// (the caller then restyles the window).
pub fn choose(index: usize) -> bool {
    CURRENT.swap(index.min(ALL.len() - 1), Ordering::Relaxed) != index.min(ALL.len() - 1)
}

/// Text sizes: every label in Cutaway is one of these five.
/// Hints, tags and second lines.
pub const TEXT_SMALL: f32 = 11.5;
/// Buttons, lists and most labels.
pub const TEXT_BODY: f32 = 13.0;
/// What's going on now: the REC and LIVE pills, ON/OFF, loudness,
/// levels, the scene and source names on the monitors.
pub const TEXT_STATE: f32 = 14.0;
/// A window's or card's heading.
pub const TEXT_HEADING: f32 = 16.0;
/// Big: clocks, "The engine couldn't start", the clap.
pub const TEXT_TITLE: f32 = 22.0;

/// Corners: cards, messages, lists and big buttons (as egui's own buttons
/// and windows have).
pub const CORNER: f32 = 6.0;
/// Pictures, tiles, and the labels on them. (Pills are half their height.)
pub const CORNER_SMALL: f32 = 3.0;

/// The room inside a card on a page or in the column.
pub const CARD: Margin = Margin::symmetric(12, 10);
/// Inside a box with a list or a log in it.
pub const CARD_TIGHT: Margin = Margin::same(8);
/// Inside a small card that floats (the search, "Recording saved").
pub const CARD_FLOATING: Margin = Margin::same(12);
/// Inside a card that stands alone and waits for you.
pub const CARD_BIG: Margin = Margin::same(20);

/// The least height of a button: the usual one, and the small one in a row
/// of other things.
pub const BUTTON: f32 = 28.0;
pub const BUTTON_SMALL: f32 = 24.0;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Look;

    #[test]
    fn dark_is_the_look_cutaway_always_had() {
        // The colours Cutaway had before it had looks (0.9.14). Changing one
        // of these changes what everyone on the default sees. (Two were too
        // faint to read and have moved since: example text, and Take under
        // the pointer, which its white word sits on.)
        let d = &DARK;
        assert!(d.dark);
        let was = [
            (d.bg, (14, 16, 20)), (d.panel, (22, 25, 31)), (d.raised, (34, 38, 46)), (d.line, (52, 57, 68)),
            (d.text_strong, (255, 255, 255)), (d.text_dim, (140, 147, 160)), (d.field, (27, 31, 39)), (d.placeholder, (130, 136, 149)),
            (d.on_air, (232, 52, 64)), (d.on_air_dim, (120, 30, 38)), (d.rec_live, (204, 38, 48)), (d.rec_dot, (255, 64, 64)), (d.rec_edge, (255, 110, 110)),
            (d.take, (52, 112, 204)), (d.take_hover, (40, 92, 174)), (d.neutral_hover, (60, 66, 80)), (d.off, (58, 62, 74)),
            (d.amber, (245, 166, 35)), (d.amber_dim, (110, 72, 16)), (d.amber_bright, (245, 166, 35)),
            (d.green, (58, 196, 112)), (d.green_dim, (28, 96, 58)), (d.green_bright, (58, 196, 112)), (d.accent, (90, 160, 255)), (d.guide, (255, 72, 224)),
            (d.live, (214, 40, 120)), (d.live_dim, (60, 24, 44)), (d.live_glow, (150, 30, 90)), (d.live_edge, (110, 30, 70)), (d.live_soft, (230, 120, 170)), (d.live_trouble, (170, 90, 20)),
        ];
        for (i, (now, (r, g, b))) in was.into_iter().enumerate() {
            assert_eq!(now, Color32::from_rgb(r, g, b), "colour {i} of the dark look changed");
        }
        assert_eq!(d.rec_hold, Color32::from_rgba_premultiplied(0, 0, 0, 110));
        assert_eq!(d.hold_fill, Color32::from_rgba_premultiplied(70, 70, 70, 70));
        assert_eq!(d.accent_fill, d.accent.gamma_multiply(0.55));
    }

    #[test]
    fn every_look_can_be_read() {
        for (name, p) in [("dark", &DARK), ("light", &LIGHT), ("charcoal", &CHARCOAL)] {
            let check = |what: &str, a: Color32, b: Color32, least: f32| {
                let c = contrast(a, b);
                assert!(c >= least, "{name}: {what} has contrast {c:.2}, under {least}");
            };
            for (surface, s) in [("the page", p.bg), ("a panel", p.panel), ("a button", p.raised), ("a text box", p.field)] {
                check(&format!("strong text on {surface}"), p.text_strong, s, 7.0);
                check(&format!("text on {surface}"), p.text, s, 4.5);
                check(&format!("form labels on {surface}"), p.text_label, s, 4.5);
                check(&format!("a button's words on {surface}"), p.button_text, s, 4.5);
                check(&format!("dim text on {surface}"), p.text_dim, s, 4.5);
                check(&format!("a link on {surface}"), p.accent, s, 4.5);
                check(&format!("on-air red on {surface}"), p.on_air, s, 3.0);
                check(&format!("on-air words on {surface}"), p.on_air_text, s, 4.5);
                check(&format!("words about going live on {surface}"), p.live_soft, s, 4.5);
                check(&format!("an error on {surface}"), p.error, s, 4.5);
                check(&format!("green on {surface}"), p.green, s, 4.5);
                check(&format!("amber on {surface}"), p.amber, s, 4.5);
                check(&format!("example text's grey, and the info mark, on {surface}"), p.placeholder, s, 3.0);
            }
            check("example text in a text box", p.placeholder, p.field, 4.5);
            // Tick boxes and sliders show where they are, and a tick shows in its box.
            for (surface, s) in [("the page", p.bg), ("a panel", p.panel), ("a card", p.raised)] {
                check(&format!("a tick box on {surface}"), p.control, s, 3.0);
            }
            check("a tick in its box", p.button_text, p.field, 4.5);
            // White text sits on these fills in every look.
            for (fill, f) in [
                ("the selection", p.selection), ("Take", p.take), ("Take under the pointer", p.take_hover), ("on air", p.on_air_fill), ("the on-air bar", p.on_air_dim),
                ("the preview bar", p.green_dim), ("the REC pill", p.rec_live), ("the live pill", p.live), ("going live", p.live_dim), ("going live, lit", p.live_glow),
                ("live with trouble", p.live_trouble), ("the no signal label", p.error_fill), ("an error message", p.error_dim), ("an accent label", p.accent_solid),
                ("the virtual camera's label", CHIP_CAMERA()), ("the second screen's label", CHIP_SCREEN()),
                ("a main button on the page", p.bg.blend(p.accent_fill)), ("a main button on a panel", p.panel.blend(p.accent_fill)), ("a main button on a card", p.raised.blend(p.accent_fill)),
            ] {
                check(&format!("white on {fill}"), Color32::WHITE, f, 4.5);
            }
            // (The second line of a picked row, and of a tile in preview: this white, over that fill.)
            check("a picked row's second line on the selection", p.selection.blend(ON_SELECTION_DIM()), p.selection, 4.5);
            check("a name in preview", p.green_dim.blend(DIM_ON_PREVIEW()), p.green_dim, 4.5);
            // Black text sits on the lit fills, and they show on black pictures.
            for (fill, f) in [("lit amber", p.amber_bright), ("lit green", p.green_bright)] {
                check(&format!("black on {fill}"), Color32::BLACK, f, 7.0);
            }
            check("strong text on the soft amber fill", p.text_strong, p.amber_dim, 4.5);
            check("black on a sound that's playing", Color32::BLACK, SOUND_ON(), 4.5);
            check("text on a question about removing", p.text_dim, error_soft(p), 4.5);
            // On black in every look: the dark look's greys and reds, and what's lit on a meter.
            for (what, c) in [("dim text", DARK.text_dim), ("an error", DARK.error), ("recording", DARK.rec_dot), ("green", p.green_bright), ("amber", p.amber_bright)] {
                check(&format!("{what} on black"), c, METER_BACK(), 4.5);
            }
            // A button stands off its panel by its fill or, in the light look, its outline.
            check("a line on a panel", p.line, p.panel, 1.3);
        }
    }

    #[test]
    fn an_error_isnt_on_air_red() {
        // Where a red or an amber is round the colour wheel, in degrees (red is 0, amber near 37).
        fn hue(c: Color32) -> f32 {
            let (r, g, b) = (c.r() as f32, c.g() as f32, c.b() as f32);
            60.0 * (g - b) / (r - r.min(g).min(b)).max(1.0)
        }
        for (name, p) in [("dark", &DARK), ("light", &LIGHT), ("charcoal", &CHARCOAL)] {
            for e in [p.error, p.error_fill, p.error_dim] {
                for red in [p.on_air, p.on_air_fill, p.on_air_text, p.on_air_dim, p.rec_live, p.rec_dot] {
                    assert!(hue(e) - hue(red) >= 11.0, "{name}: {e:?} is too near {red:?}");
                }
                assert!(hue(p.amber) - hue(e) >= 11.0, "{name}: {e:?} is too near amber");
            }
        }
    }

    #[test]
    fn a_look_picks_its_colours() {
        assert_eq!(palette_for(Look::Dark, Some(false)), 0);
        assert!(!ALL[palette_for(Look::Light, Some(true))].dark);
        assert!(ALL[palette_for(Look::Charcoal, Some(false))].dark);
        assert_eq!(ALL[palette_for(Look::Charcoal, None)].bg, CHARCOAL.bg);
        // Match my computer: light only when the computer says light.
        assert!(!ALL[palette_for(Look::Match, Some(false))].dark);
        assert_eq!(palette_for(Look::Match, Some(true)), 0);
        assert_eq!(palette_for(Look::Match, None), 0);
    }

    #[test]
    fn a_viewers_own_colour_can_be_read() {
        for p in [&DARK, &LIGHT, &CHARCOAL] {
            for surface in [p.panel, p.raised, p.amber_bright] {
                // Twitch's blue, spring green, chocolate; Cutaway's own purple.
                for c in [rgb(0, 0, 255), rgb(0, 255, 127), rgb(210, 105, 30), rgb(155, 107, 255), Color32::WHITE, Color32::BLACK] {
                    let shown = readable(c, surface);
                    assert!(contrast(shown, surface) >= 4.5, "{c:?} shows as {shown:?} on {surface:?}");
                }
            }
        }
        // One that's fine stays as it is.
        assert_eq!(readable(rgb(0, 255, 127), DARK.panel), rgb(0, 255, 127));
    }

    /// Every colour comes from here, so every look has its own. A few places
    /// are drawn over a picture, or show a colour that isn't Cutaway's: a
    /// comment on the line or just above it says so ("every look", "picture").
    #[test]
    fn no_colour_is_typed_in_by_hand() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![src.join("ui.rs")];
        for dir in ["ui", "settings"] {
            files.extend(std::fs::read_dir(src.join(dir)).unwrap().map(|f| f.unwrap().path()));
        }
        let mut found = Vec::new();
        for file in files.iter().filter(|f| !f.ends_with("theme.rs")) {
            let text = std::fs::read_to_string(file).unwrap().replace("\r\n", "\n");
            let lines: Vec<&str> = text.lines().collect();
            for (i, line) in lines.iter().enumerate() {
                let typed = ["Color32::from_rgb(", "Color32::from_gray(", "Color32::from_hex(", "hex_color!("].iter().any(|c| line.contains(c));
                let why = |l: &str| l.split_once("//").is_some_and(|(_, c)| c.contains("every look") || c.contains("picture") || c.contains("own colour"));
                if typed && !lines[i.saturating_sub(4)..=i].iter().any(|l| why(l)) {
                    found.push(format!("{}:{}: {}", file.display(), i + 1, line.trim()));
                }
            }
        }
        let plain: Vec<String> = files.iter().filter(|f| !f.ends_with("theme.rs")).flat_map(|f| {
            let text = std::fs::read_to_string(f).unwrap();
            text.lines().enumerate().filter(|(_, l)| {
                // (Without `ui` in front: the call may be on a line of its own.)
                [".checkbox(", ".radio(", ".radio_value("].iter().any(|c| l.contains(c)) || (["Checkbox::", "RadioButton::"].iter().any(|c| l.contains(c)) && !l.contains("outlined("))
            }).map(|(i, _)| format!("{}:{}", f.display(), i + 1)).collect::<Vec<_>>()
        }).collect();
        assert!(plain.is_empty(), "use ui.tick_box, ui.round or ui.round_value, whose outline can be seen:\n{}", plain.join("\n"));
        assert!(found.is_empty(), "colours typed in by hand (use one from ui/theme.rs):\n{}", found.join("\n"));
    }
}
