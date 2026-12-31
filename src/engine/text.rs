//! Text drawn into pictures: titles, captions, Stream Deck keys.
//!
//! Letters the font has are drawn one by one. Anything else (another
//! script, joined or right-to-left writing, emoji) goes through `shaping`,
//! which finds a font on this computer that has it.

use super::shaping::{self, Loaded, Shaped};
use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use image::RgbaImage;
use crate::util::LockExt;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;
use unicode_segmentation::UnicodeSegmentation;

/// A font for titles, captions and keys.
#[derive(Clone)]
pub struct Face {
    font: FontArc,
    bold: bool,
    file: Option<Arc<Path>>,
    /// The same font for `shaping`, read the first time it's needed.
    shaped: Arc<OnceLock<Option<Arc<Loaded>>>>,
}

impl std::ops::Deref for Face {
    type Target = FontArc;
    fn deref(&self) -> &FontArc {
        &self.font
    }
}

impl Face {
    fn new(font: FontArc, bold: bool, file: Option<&Path>) -> Face {
        Face { font, bold, file: file.map(Arc::from), shaped: Default::default() }
    }

    fn read(path: &Path, bold: bool) -> Option<Face> {
        let font = std::fs::read(path).ok().and_then(|b| FontArc::try_from_vec(b).ok())?;
        Some(Face::new(font, bold, Some(path)))
    }

    fn loaded(&self) -> Option<&Arc<Loaded>> {
        let load = || {
            let bytes = match &self.file {
                Some(f) => std::fs::read(f).ok()?,
                None => epaint_default_fonts::UBUNTU_LIGHT.to_vec(),
            };
            Loaded::new(bytes.into(), 0, &[]).map(Arc::new)
        };
        match self.shaped.get() {
            Some(l) => l.as_ref(),
            None if shaping::do_without() => None,
            None => self.shaped.get_or_init(load).as_ref(),
        }
    }

    /// Whether this font has every letter of `text`, with nothing to join
    /// or turn round.
    fn plain(&self, text: &str) -> bool {
        text.chars().all(|c| !shaping::needs(c) && self.font.glyph_id(c).0 != 0)
    }
}

/// One line of text, laid out and ready to draw.
pub struct Line {
    face: Face,
    size: f32,
    text: String,
    pub width: f32,
    shaped: Option<Shaped>,
}

pub fn line(face: &Face, size: f32, text: &str) -> Line {
    let made = |width: f32, shaped: Option<Shaped>| Line { face: face.clone(), size, text: text.to_string(), width, shaped };
    if face.plain(text) {
        return made(plain_width(face, size, text), None);
    }
    // (`size` is the height of a line here, and the em is a part of it.)
    let em = size * face.units_per_em().unwrap_or(1000.0) / face.height_unscaled().max(1.0);
    let s = shaping::shape(face.loaded(), face.bold, em, text);
    made(s.width, Some(s))
}

impl Line {
    pub fn draw(&self, img: &mut RgbaImage, x: f32, baseline: f32, rgb: [u8; 3]) {
        match &self.shaped {
            Some(s) => s.draw(img, x, baseline, rgb),
            None => draw_plain(img, &self.face, self.size, x, baseline, &self.text, rgb),
        }
    }
}

/// Fonts for titles: the one chosen, else a system font, else built in.
/// Each file is read once (a clock redraws every second).
pub fn fonts(custom: &Path) -> (Face, Face) {
    // (With when the file was changed: a replaced one is read again.)
    type Chosen = HashMap<PathBuf, (Option<SystemTime>, Option<Face>)>;
    static CHOSEN: OnceLock<Mutex<Chosen>> = OnceLock::new();
    static SYSTEM: OnceLock<(Face, Face)> = OnceLock::new();
    if !custom.as_os_str().is_empty() {
        let cache = CHOSEN.get_or_init(Default::default);
        let known = cache.lock_ok().get(custom).cloned();
        let face = if shaping::in_a_frame() {
            // (As it was last read: no looking at the disk, which can be
            // asleep or across a network.)
            known.or_else(|| {
                shaping::do_without();
                None
            }).and_then(|k| k.1)
        } else {
            let changed = std::fs::metadata(custom).and_then(|m| m.modified()).ok();
            match known {
                Some((was, Some(f))) if was == changed => Some(f),
                // (A file that isn't there yet is tried again next time.)
                _ => {
                    let f = Face::read(custom, false);
                    cache.lock_ok().insert(custom.to_path_buf(), (changed, f.clone()));
                    f
                }
            }
        };
        if let Some(f) = face {
            return (f.clone(), f);
        }
    }
    SYSTEM.get_or_init(title_system_fonts).clone()
}

fn title_system_fonts() -> (Face, Face) {
    let bold = [
        "/System/Library/Fonts/Supplemental/Arial Bold.ttf",
        "/Library/Fonts/Arial Bold.ttf",
        "C:\\Windows\\Fonts\\arialbd.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
    ];
    let regular = [
        "/System/Library/Fonts/Supplemental/Arial.ttf",
        "/Library/Fonts/Arial.ttf",
        "C:\\Windows\\Fonts\\arial.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
    ];
    let builtin = |bold| Face::new(FontArc::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT).expect("built-in font"), bold, None);
    let b = bold.iter().find_map(|p| Face::read(Path::new(p), true)).unwrap_or_else(|| builtin(true));
    let r = regular.iter().find_map(|p| Face::read(Path::new(p), false)).unwrap_or_else(|| builtin(false));
    (b, r)
}

pub fn text_width(font: &Face, size: f32, text: &str) -> f32 {
    line(font, size, text).width
}

pub fn draw_text(img: &mut RgbaImage, font: &Face, size: f32, x: f32, baseline: f32, text: &str, rgb: [u8; 3]) {
    line(font, size, text).draw(img, x, baseline, rgb);
}

/// Whether `text` starts at the right (Arabic, Hebrew).
pub fn reads_right(text: &str) -> bool {
    text.chars().any(shaping::needs) && matches!(unicode_bidi::get_base_direction(text), unicode_bidi::Direction::Rtl)
}

fn plain_width(font: &FontArc, size: f32, text: &str) -> f32 {
    let f = font.as_scaled(PxScale::from(size));
    let mut w = 0.0;
    let mut prev = None;
    for c in text.chars() {
        let id = f.glyph_id(c);
        if let Some(p) = prev {
            w += f.kern(p, id);
        }
        w += f.h_advance(id);
        prev = Some(id);
    }
    w
}

fn draw_plain(img: &mut RgbaImage, font: &FontArc, size: f32, x: f32, baseline: f32, text: &str, rgb: [u8; 3]) {
    let f = font.as_scaled(PxScale::from(size));
    let mut pen = x;
    let mut prev = None;
    for c in text.chars() {
        let id = f.glyph_id(c);
        if let Some(p) = prev {
            pen += f.kern(p, id);
        }
        let glyph = id.with_scale_and_position(PxScale::from(size), ab_glyph::point(pen, baseline));
        let at = pen;
        pen += f.h_advance(id);
        prev = Some(id);
        // (Outside the picture: nothing to draw.)
        if pen + size < 0.0 || at - size > img.width() as f32 {
            continue;
        }
        if let Some(outlined) = font.outline_glyph(glyph) {
            let b = outlined.px_bounds();
            outlined.draw(|gx, gy, cov| {
                let (px, py) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                if px < 0 || py < 0 || px >= img.width() as i32 || py >= img.height() as i32 {
                    return;
                }
                let dst = img.get_pixel_mut(px as u32, py as u32);
                let a = cov.clamp(0.0, 1.0);
                // Over-blend in straight alpha.
                let da = dst[3] as f32 / 255.0;
                let oa = a + da * (1.0 - a);
                for k in 0..3 {
                    let s = rgb[k] as f32;
                    let d = dst[k] as f32;
                    dst[k] = if oa > 0.0 { ((s * a + d * da * (1.0 - a)) / oa).round() as u8 } else { 0 };
                }
                dst[3] = (oa * 255.0).round() as u8;
            });
        }
    }
}

/// The bold and regular system fonts (or the built-in one), loaded once.
pub fn system_fonts() -> &'static (Face, Face) {
    static FONTS: OnceLock<(Face, Face)> = OnceLock::new();
    FONTS.get_or_init(|| fonts(Path::new("")))
}

/// Break `text` into lines no wider than `max_w` pixels: between words, and
/// between any two characters in Chinese and Japanese, which have no
/// spaces. A word too long for a line (a web address, or Thai, whose words
/// aren't told apart) goes on to the next.
pub fn wrap(font: &Face, size: f32, text: &str, max_w: f32) -> Vec<String> {
    let fits = |s: &str| text_width(font, size, s) <= max_w;
    // Pieces that stay whole, each with the space before it.
    let mut pieces: Vec<(&str, String)> = Vec::new();
    for word in text.split_whitespace() {
        let mut gap = " ";
        for part in breakable(word) {
            if fits(&part) {
                pieces.push((gap, part));
                gap = "";
                continue;
            }
            let mut piece = String::new();
            for c in part.graphemes(true) {
                piece.push_str(c);
                if piece.len() > c.len() && !fits(&piece) {
                    piece.truncate(piece.len() - c.len());
                    pieces.push((gap, std::mem::replace(&mut piece, c.to_string())));
                    gap = "";
                }
            }
            pieces.push((gap, piece));
            gap = "";
        }
    }
    let mut lines = Vec::new();
    let mut line = String::new();
    for (gap, piece) in pieces {
        let candidate = if line.is_empty() { piece.clone() } else { format!("{line}{gap}{piece}") };
        if !line.is_empty() && !fits(&candidate) {
            lines.push(std::mem::replace(&mut line, piece));
        } else {
            line = candidate;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// A word as the parts a line can end after: Chinese and Japanese can break
/// after any character, but not before a full stop or closing bracket, nor
/// after an opening one.
fn breakable(word: &str) -> Vec<String> {
    let east = |c: char| matches!(c, '\u{2e80}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{ff00}'..='\u{ff60}' | '\u{20000}'..='\u{3ffff}');
    let stays = |c: char| "、。，．：；！？）」』】〕〉》’”ー々ぁぃぅぇぉっゃゅょァィゥェォッャュョ…,.!?:;)".contains(c);
    let opens = |c: char| "（「『【〔〈《‘“(".contains(c);
    let mut out: Vec<String> = Vec::new();
    let mut last = None;
    for g in word.graphemes(true) {
        let c = g.chars().next().unwrap_or(' ');
        let split = last.is_some_and(|l| (east(l) || east(c)) && !stays(c) && !opens(l));
        match out.last_mut() {
            Some(p) if !split => p.push_str(g),
            _ => out.push(g.to_string()),
        }
        last = g.chars().next();
    }
    out
}

/// Shorten `text` with an ellipsis to fit `max_w` pixels.
pub fn ellipsize(font: &Face, size: f32, text: &str, max_w: f32) -> String {
    if text_width(font, size, text) <= max_w {
        return text.to_string();
    }
    let ends: Vec<usize> = text.grapheme_indices(true).map(|(i, _)| i).collect();
    let cut = |n: usize| text[..ends.get(n).copied().unwrap_or(0)].trim_end().to_string() + "…";
    let fits = |n: usize| text_width(font, size, &cut(n)) <= max_w;
    // (Halving: each try lays the line out again, and it can be a long one.)
    let (mut least, mut most) = (0, ends.len());
    while most - least > 1 {
        let n = (least + most) / 2;
        if fits(n) {
            least = n;
        } else {
            most = n;
        }
    }
    if fits(least) { cut(least) } else { String::new() }
}

/// Ascent of a font at a size, in pixels.
pub fn ascent(font: &FontArc, size: f32) -> f32 {
    font.as_scaled(PxScale::from(size)).ascent()
}

/// Fill a rectangle (clipped), blending straight alpha over what's there.
pub fn fill_rect(img: &mut RgbaImage, x: i32, y: i32, w: i32, h: i32, rgba: [u8; 4]) {
    let a = rgba[3] as f32 / 255.0;
    for py in y.max(0)..(y + h).min(img.height() as i32) {
        for px in x.max(0)..(x + w).min(img.width() as i32) {
            let d = img.get_pixel_mut(px as u32, py as u32);
            let da = d[3] as f32 / 255.0;
            let oa = a + da * (1.0 - a);
            for k in 0..3 {
                d[k] = if oa > 0.0 { ((rgba[k] as f32 * a + d[k] as f32 * da * (1.0 - a)) / oa).round() as u8 } else { 0 };
            }
            d[3] = (oa * 255.0).round() as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_and_shortens() {
        let (_, f) = system_fonts();
        let lines = wrap(f, 20.0, "the quick brown fox jumps over the lazy dog", 120.0);
        assert!(lines.len() >= 3, "{lines:?}");
        assert!(lines.iter().all(|l| text_width(f, 20.0, l) <= 120.0 || !l.contains(' ')));
        let s = ellipsize(f, 20.0, "a very long scene name indeed", 80.0);
        assert!(s.ends_with('…') && text_width(f, 20.0, &s) <= 80.0, "{s}");
    }

    /// How many pixels a line leaves, drawn on nothing, in black.
    fn ink(face: &Face, text: &str) -> (usize, RgbaImage) {
        let l = line(face, 48.0, text);
        let mut img = RgbaImage::new(l.width.ceil() as u32 + 40, 100);
        l.draw(&mut img, 20.0, 60.0, [0, 0, 0]);
        (img.pixels().filter(|p| p[3] > 64).count(), img)
    }

    /// Whether anything in `text` is drawn as a font's empty box.
    fn boxed(face: &Face, text: &str) -> bool {
        text.chars().any(|c| face.glyph_id(c).0 == 0) && line(face, 48.0, text).shaped.is_none()
    }

    /// Names and comments in any script: every letter some font here has is
    /// drawn, and one that none has is left out, never an empty box (audit
    /// B8). Which fonts there are depends on the computer: run with
    /// --nocapture to see what this one lacks.
    #[test]
    fn other_scripts_and_emoji_are_never_empty_boxes() {
        let samples = [
            ("Chinese", "王小明，你好"), ("Japanese", "田中さくら 東京"), ("Korean", "김민준 서울"), ("Arabic", "محمد الأحمد"), ("Hebrew", "דוד כהן"), ("Hindi", "प्रिया शर्मा"),
            ("Thai", "สมชาย ใจดี"), ("Greek", "Ελένη"), ("Cyrillic", "Дмитрий"), ("emoji", "👋 😂 🔥"), ("a flag and a family", "🇦🇺👨\u{200d}👩\u{200d}👧"), ("Vietnamese", "Nguyễn"),
        ];
        let (bold, regular) = system_fonts();
        for face in [bold, regular] {
            for (what, text) in samples {
                assert!(!boxed(face, text), "{what}");
                let (n, _) = ink(face, text);
                if n == 0 {
                    eprintln!("this computer has no font for {what}: {text} is left out");
                }
                // A name in it beside one in ordinary letters: those are always there.
                assert!(ink(face, &format!("Maya {text}")).0 > 300, "{what}");
            }
            // No font has these: no box, and no gap.
            let odd = "\u{1fffe}\u{ffff}\u{2fffe}";
            assert_eq!(ink(face, odd).0, 0);
            assert!((text_width(face, 48.0, &format!("Ma{odd}ya")) - text_width(face, 48.0, "Ma") - text_width(face, 48.0, "ya")).abs() < 4.0);
            // The picture symbols that come with the app are on every computer.
            assert!(ink(face, "🎧").0 > 100 && ink(face, "👋").0 > 100);
        }
        assert_eq!(line(bold, 20.0, "").width, 0.0);
        assert!(line(bold, 20.0, "One\nTwo\tThree").width > 0.0);
    }

    /// Hebrew reads from the right: its first letter is drawn last, and a
    /// name in it beside English ones doesn't turn those round.
    #[test]
    fn right_to_left_names_read_from_the_right() {
        let (_, face) = system_fonts();
        if ink(face, "שי").0 == 0 {
            eprintln!("skipping: no Hebrew font on this computer");
            return;
        }
        let start = |text: &str, w: u32| image::imageops::crop_imm(&ink(face, text).1, 0, 0, 20 + w, 100).to_image();
        // The second letter is where a line starts for us.
        let w = text_width(face, 48.0, "י") as u32 - 1;
        assert!(start("שי", w) == start("י", w), "the second letter is on the left");
        assert!(start("שי", w) != start("ש", w));
        let w = text_width(face, 48.0, "Maya ") as u32 - 1;
        assert!(start("Maya שי 👋", w) == start("Maya 👋", w), "English first stays first");
        assert!(reads_right("שלום Maya") && !reads_right("Maya שלום") && !reads_right("12"));
    }

    /// Arabic letters join into a word.
    #[test]
    fn arabic_letters_join() {
        let (_, face) = system_fonts();
        if ink(face, "محمد").0 == 0 {
            eprintln!("skipping: no Arabic font on this computer");
            return;
        }
        let gaps = |text: &str| {
            let (_, img) = ink(face, text);
            let inked: Vec<bool> = (0..img.width()).map(|x| (0..img.height()).any(|y| img.get_pixel(x, y)[3] > 64)).collect();
            inked.windows(2).filter(|w| w[0] && !w[1]).count() - 1
        };
        assert_eq!(gaps("محمد"), 0, "one unbroken stroke");
        assert!(gaps("م\u{200c}ح\u{200c}م\u{200c}د") > 0, "(kept apart, there are gaps)");
    }

    /// Chinese has no spaces to break at, and Thai neither: they still go
    /// on to the next line instead of off the picture.
    #[test]
    fn text_without_spaces_wraps() {
        let (_, f) = system_fonts();
        for text in ["今晚的节目太棒了，谢谢你们的精彩分享！我在上海看直播，大家好。", "สวัสดีครับรายการดีมากเลยครับขอบคุณสำหรับความรู้ดีๆจากกรุงเทพมหานคร", "https://example.com/a/very/long/address/that/never/ends/at/all"] {
            let w = (text_width(f, 30.0, text) / 3.5).max(60.0);
            let lines = wrap(f, 30.0, text, w);
            assert!(lines.iter().all(|l| text_width(f, 30.0, l) <= w), "{lines:?}");
            assert_eq!(lines.concat(), text, "all of it there");
            assert!(!lines.iter().any(|l| l.starts_with(['，', '。', '！'])), "{lines:?}");
        }
        assert_eq!(wrap(f, 30.0, "你好 Maya 你好", 10_000.0), ["你好 Maya 你好"]);
    }

    /// Plain names are drawn exactly as they always were, letter by letter.
    #[test]
    fn plain_names_are_drawn_as_before() {
        let (bold, _) = system_fonts();
        for text in ["Maya Chen", "Zoë Müller & José", "Seán O'Neil: \"Ep. 12\" •"] {
            assert!(line(bold, 40.0, text).shaped.is_none(), "{text}");
        }
        assert!(line(bold, 40.0, "Maya 👋").shaped.is_some());
    }

    /// Cutting a line short finds the same place however long it is, and
    /// doesn't lay it out once for every letter it drops.
    #[test]
    fn a_very_long_line_is_shortened_quickly() {
        let (bold, _) = system_fonts();
        for text in ["Christopher Montgomery-Smith & Alexandra Papadopoulos", "节目太棒了，谢谢你们的精彩分享！我在上海看直播", "שלום לכולם וברוכים הבאים"] {
            for w in [60.0, 200.0, 333.0] {
                let ends: Vec<usize> = text.grapheme_indices(true).map(|(i, _)| i).collect();
                let want = ends.iter().rev().map(|e| text[..*e].trim_end().to_string() + "…").find(|s| text_width(bold, 40.0, s) <= w).unwrap();
                assert_eq!(ellipsize(bold, 40.0, text, w), want);
            }
        }
        let s = ellipsize(bold, 40.0, &"今晚的节目太棒了".repeat(2000), 900.0);
        assert!(s.ends_with('…') && text_width(bold, 40.0, &s) <= 900.0 && s.chars().count() > 8, "{s}");
        assert_eq!(ellipsize(bold, 40.0, "Maya", 1.0), "");
    }
}
