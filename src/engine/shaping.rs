//! Text the title font can't draw by itself: other scripts, joined and
//! right-to-left writing, and emoji. (Plain text in letters the font has
//! never comes here: `text` draws it letter by letter, as it always has.)
//!
//! The text is put in reading order, each piece of it is given a font that
//! has it (the title's own, else one the computer offers for that script,
//! as the app's window does), and the letters are joined and placed as the
//! font says. A character no font has is left out, never an empty box.

use crate::util::LockExt;
use fontique::{Attributes, Blob, Collection, CollectionOptions, FallbackKey, FontStyle, FontWeight, FontWidth, GenericFamily, Language, QueryFamily, QueryFont, QueryStatus, SourceCache, SourceCacheOptions};
use harfrust::{Direction, ShapeOptions, ShaperData, ShaperInstance, UnicodeBuffer};
use image::RgbaImage;
use skrifa::raw::TableProvider;
use skrifa::{FontRef, MetadataProvider};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use unicode_properties::emoji::EmojiStatus;
use unicode_properties::UnicodeEmoji;
use unicode_script::{Script, UnicodeScript};
use unicode_segmentation::UnicodeSegmentation;
use vello_cpu::{color, peniko, Glyph, Pixmap, RenderContext, Resources};

/// Fonts to try by name when the one the computer offers for a script
/// can't be drawn (macOS keeps newer Chinese fonts in a form of its own),
/// or for symbols, which belong to no script.
const BY_NAME: &[&str] = &[
    // macOS
    "Hiragino Sans GB", "Heiti SC", "Heiti TC", "Hiragino Sans", "Apple SD Gothic Neo", "Geeza Pro", "Arial Hebrew", "Kohinoor Devanagari", "Thonburi", "Arial Unicode MS", "Apple Symbols",
    // Windows
    "Microsoft YaHei", "Microsoft JhengHei", "Yu Gothic", "Malgun Gothic", "Segoe UI", "Nirmala UI", "Leelawadee UI", "Segoe UI Symbol", "Segoe UI Historic",
];

thread_local! {
    /// While a frame of the program is being drawn (`if_known`): whether
    /// something it needed wasn't known.
    static ONLY_KNOWN: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Draw something for a frame of the program, which can't wait: None if a
/// font would have to be looked for or read first. (Then it's drawn in the
/// background, where that can take its time.)
pub fn if_known<T>(draw: impl FnOnce() -> T) -> Option<T> {
    struct Done;
    impl Drop for Done {
        fn drop(&mut self) {
            ONLY_KNOWN.set(None);
        }
    }
    let _done = Done;
    ONLY_KNOWN.set(Some(false));
    let out = draw();
    (ONLY_KNOWN.get() == Some(false)).then_some(out)
}

/// Whether this is a frame that can't wait.
pub fn in_a_frame() -> bool {
    ONLY_KNOWN.get().is_some()
}

/// Something isn't known yet: whether to do without it (a frame that can't
/// wait), instead of finding it now.
pub fn do_without() -> bool {
    if !in_a_frame() {
        return false;
    }
    ONLY_KNOWN.set(Some(true));
    true
}

/// The size letters are tried out at.
const INK_PX: f32 = 32.0;

/// A font file as the shaper and the painter need it.
pub struct Loaded {
    data: peniko::FontData,
    shaper: ShaperData,
    /// A variable font at the weight asked for.
    instance: Option<ShaperInstance>,
    coords: Vec<i16>,
    upem: f32,
    /// What it's known to draw, or not: characters, and whole emoji.
    draws: Mutex<HashMap<String, bool>>,
}

impl Loaded {
    pub fn new(blob: Blob<u8>, index: u32, variations: &[(skrifa::Tag, f32)]) -> Option<Loaded> {
        let data = peniko::FontData::new(blob, index);
        let font = FontRef::from_index(data.data.as_ref(), index).ok()?;
        // The Mac's font of last resort "has" every character, as a box.
        if font.localized_strings(skrifa::string::StringId::FAMILY_NAME).any(|n| n.chars().filter(|c| c.is_alphabetic()).collect::<String>() == "LastResort") {
            return None;
        }
        let shaper = ShaperData::new(&font);
        let instance = (!variations.is_empty()).then(|| ShaperInstance::from_variations(&font, variations.iter().map(|v| harfrust::Variation { tag: v.0, value: v.1 })));
        let coords = instance.iter().flat_map(|i| i.coords()).map(|c| c.to_bits()).collect();
        let upem = font.head().ok()?.units_per_em().max(1) as f32;
        Some(Loaded { data, shaper, instance, coords, upem, draws: Default::default() })
    }

    /// Whether this font really draws `c`: it's in the font, and something
    /// comes out (some fonts list letters in a form that can't be drawn here).
    fn has(&self, c: char) -> bool {
        self.known(c.encode_utf8(&mut [0; 4]), || {
            let font = FontRef::from_index(self.data.data.as_ref(), self.data.index).ok()?;
            font.charmap().map(c).map(|g| vec![Glyph { id: g.to_u32(), x: 0.0, y: 0.0 }])
        })
    }

    /// The same for a whole emoji, which can be several characters.
    fn has_picture(&self, cluster: &str) -> bool {
        self.known(cluster, || Some(self.shape(cluster, false, Script::Common, INK_PX).0))
    }

    fn known(&self, text: &str, glyphs: impl Fn() -> Option<Vec<Glyph>>) -> bool {
        if let Some(&known) = self.draws.lock_ok().get(text) {
            return known;
        }
        if do_without() {
            return false;
        }
        let ok = glyphs().is_some_and(|g| self.leaves_ink(g));
        self.draws.lock_ok().insert(text.to_string(), ok);
        ok
    }

    fn leaves_ink(&self, mut glyphs: Vec<Glyph>) -> bool {
        glyphs.retain(|g| g.id != 0);
        if glyphs.is_empty() {
            return false;
        }
        for g in &mut glyphs {
            (g.x, g.y) = (g.x + INK_PX, g.y + INK_PX * 2.0);
        }
        let side = INK_PX as u16 * 3;
        let (mut ctx, mut res, mut px) = (RenderContext::new(side, side), Resources::new(), Pixmap::new(side, side));
        ctx.set_paint(color::OpaqueColor::<color::Srgb>::WHITE);
        self.paint(&mut ctx, &mut res, INK_PX, &glyphs);
        ctx.render(&mut px, &mut res);
        px.data_as_u8_slice().chunks_exact(4).any(|p| p[3] > 0)
    }

    fn paint(&self, ctx: &mut RenderContext, res: &mut Resources, em: f32, glyphs: &[Glyph]) {
        ctx.glyph_run(res, &self.data).font_size(em).hint(false).normalized_coords(&self.coords).fill_glyphs(glyphs.iter().copied());
    }

    /// Shape one piece of text: its glyphs from the pen's position, and how
    /// far the pen moves.
    fn shape(&self, text: &str, rtl: bool, script: Script, em: f32) -> (Vec<Glyph>, f32) {
        let Ok(font) = FontRef::from_index(self.data.data.as_ref(), self.data.index) else { return (Vec::new(), 0.0) };
        let mut buf = UnicodeBuffer::new();
        buf.push_str(text);
        buf.set_direction(if rtl { Direction::RightToLeft } else { Direction::LeftToRight });
        if let Ok(s) = script.short_name().parse::<harfrust::Script>() {
            buf.set_script(s);
        }
        let shaper = self.shaper.shaper(&font).instance(self.instance.as_ref()).build();
        let out = shaper.shape(buf, ShapeOptions::new());
        let k = em / self.upem;
        let mut pen = 0.0;
        let mut glyphs = Vec::new();
        for (i, p) in out.glyph_infos().iter().zip(out.glyph_positions()) {
            // (0 is the font's empty box.)
            if i.glyph_id == 0 {
                continue;
            }
            glyphs.push(Glyph { id: i.glyph_id, x: pen + p.x_offset as f32 * k, y: -p.y_offset as f32 * k });
            pen += p.x_advance as f32 * k;
        }
        (glyphs, pen)
    }
}

/// A line of shaped text, placed from its left end at height 0.
pub struct Shaped {
    runs: Vec<Run>,
    pub width: f32,
}

struct Run {
    font: Arc<Loaded>,
    em: f32,
    glyphs: Vec<Glyph>,
    /// From and to, across.
    span: (f32, f32),
}

/// Characters that only steer the ones around them, and are never drawn.
fn silent(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ad}' | '\u{e0000}'..='\u{e007f}') || (c.is_control() && !c.is_whitespace())
}

/// Shown as a colour picture unless told otherwise.
fn emoji(c: char) -> bool {
    use EmojiStatus::*;
    matches!(c.emoji_status(), EmojiPresentation | EmojiPresentationAndModifierBase | EmojiPresentationAndEmojiComponent | EmojiPresentationAndModifierAndEmojiComponent)
}

/// Whether a character needs any of this even when the title's font has
/// it: joined or right-to-left scripts, marks above and below, emoji.
pub fn needs(c: char) -> bool {
    use Script::*;
    if c.is_ascii() {
        return c.is_control();
    }
    silent(c) || emoji(c) || !matches!(c.script(), Latin | Greek | Cyrillic | Common | Han | Hiragana | Katakana | Hangul | Bopomofo | Armenian | Georgian) || ('\u{1100}'..='\u{11ff}').contains(&c)
}

/// Lay `text` out in `face` (at `em` pixels to the em) and whatever other
/// fonts it takes.
pub fn shape(face: Option<&Arc<Loaded>>, bold: bool, em: f32, text: &str) -> Shaped {
    let mut out = Shaped { runs: Vec::new(), width: 0.0 };
    // (One line: a line break or tab in it is a space.)
    let text: String = text.chars().map(|c| if c.is_whitespace() && c.is_control() { ' ' } else { c }).collect();
    if text.is_empty() {
        return out;
    }
    // Chinese characters among Japanese or Korean letters are drawn as theirs.
    let has = |s: &[Script]| text.chars().any(|c| s.contains(&c.script()));
    let east = if has(&[Script::Hiragana, Script::Katakana]) {
        Some("ja")
    } else if has(&[Script::Hangul]) {
        Some("ko")
    } else {
        None
    };
    let info = unicode_bidi::ParagraphBidiInfo::new(&text, None);
    let (levels, runs) = info.visual_runs(0..text.len());
    for run in runs {
        let rtl = levels[run.start].is_rtl();
        // Pieces in one font and script each.
        let mut pieces: Vec<(Arc<Loaded>, Script, String)> = Vec::new();
        for cluster in text[run].graphemes(true) {
            let before = pieces.last();
            let Some(font) = font_for(cluster, face, bold, east, before.map(|p| &p.0)) else { continue };
            let script = cluster.chars().map(|c| c.script()).find(|s| !matches!(s, Script::Common | Script::Inherited | Script::Unknown));
            match pieces.last_mut() {
                // Spaces, digits and full stops go with what's before them.
                Some(p) if Arc::ptr_eq(&p.0, &font) && (script.is_none_or(|s| s == p.1) || p.1 == Script::Common) => {
                    p.1 = script.unwrap_or(p.1);
                    p.2.push_str(cluster);
                }
                _ => pieces.push((font, script.unwrap_or(Script::Common), cluster.to_string())),
            }
        }
        if rtl {
            pieces.reverse();
        }
        for (font, script, piece) in pieces {
            let (mut glyphs, w) = font.shape(&piece, rtl, script, em);
            glyphs.iter_mut().for_each(|g| g.x += out.width);
            out.runs.push(Run { font, em, glyphs, span: (out.width, out.width + w) });
            out.width += w;
        }
    }
    out
}

/// The font for one character with its marks (or a whole emoji), or None
/// when there's none for it.
fn font_for(cluster: &str, face: Option<&Arc<Loaded>>, bold: bool, east: Option<&'static str>, before: Option<&Arc<Loaded>>) -> Option<Arc<Loaded>> {
    let c = cluster.chars().find(|c| !silent(*c))?;
    if c.is_whitespace() {
        return face.or(before).cloned().or_else(|| find(' ', bold, None));
    }
    if !cluster.contains('\u{fe0e}') && (emoji(c) || cluster.contains('\u{fe0f}')) {
        let pictures = pictures();
        if let Some(f) = pictures.filter(|f| f.has_picture(cluster)) {
            return Some(f);
        }
    }
    // All of it, marks too, in one font if there is one.
    let all = |f: &&Arc<Loaded>| cluster.chars().filter(|c| !silent(*c)).all(|c| f.has(c));
    if let Some(f) = face.filter(all) {
        return Some(f.clone());
    }
    // A comma between Chinese characters looks like theirs.
    if c.script() == Script::Common {
        if let Some(f) = before.filter(all) {
            return Some(f.clone());
        }
    }
    let found = find(c, bold, east.filter(|_| c.script() == Script::Han));
    match found {
        Some(f) if all(&&f) => Some(f),
        // (A mark it lacks is left out.)
        found => face.filter(|f| f.has(c)).cloned().or(found),
    }
}

impl Shaped {
    /// Draw it with its left end at `x` and its letters standing on
    /// `baseline`. What's outside the picture is skipped.
    pub fn draw(&self, img: &mut RgbaImage, x: f32, baseline: f32, rgb: [u8; 3]) {
        // (Marks and slanted letters reach outside their own space.)
        let over = self.runs.iter().map(|r| r.em).fold(0.0, f32::max) * 2.0;
        let x0 = (x - over).floor().max(0.0);
        let x1 = (x + self.width + over).ceil().min(img.width() as f32);
        let y0 = (baseline - over).floor().max(0.0);
        let y1 = (baseline + over).ceil().min(img.height() as f32);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        // The painter's pictures are at most 65,535 wide; wide ones go in steps.
        const STEP: f32 = 8192.0;
        let mut from = x0;
        while from < x1 {
            let (w, h) = ((x1 - from).min(STEP) as u16, (y1 - y0) as u16);
            let mut ctx = RenderContext::new(w, h);
            let mut res = Resources::new();
            ctx.set_paint(color::AlphaColor::<color::Srgb>::from_rgb8(rgb[0], rgb[1], rgb[2]));
            for r in &self.runs {
                if x + r.span.1 + over < from || x + r.span.0 - over > from + w as f32 {
                    continue;
                }
                let near = |g: &&Glyph| x + g.x + over >= from && x + g.x - over <= from + w as f32;
                let glyphs: Vec<Glyph> = r.glyphs.iter().filter(near).map(|g| Glyph { id: g.id, x: x + g.x - from, y: baseline + g.y - y0 }).collect();
                r.font.paint(&mut ctx, &mut res, r.em, &glyphs);
            }
            let mut px = Pixmap::new(w, h);
            ctx.render(&mut px, &mut res);
            for (i, p) in px.data_as_u8_slice().chunks_exact(4).enumerate() {
                if p[3] == 0 {
                    continue;
                }
                let (ix, iy) = (from as u32 + i as u32 % w as u32, y0 as u32 + i as u32 / w as u32);
                blend(img.get_pixel_mut(ix, iy), p);
            }
            from += STEP;
        }
    }
}

/// Put a pixel whose colour is multiplied by its alpha over one whose
/// colour isn't.
fn blend(dst: &mut image::Rgba<u8>, src: &[u8]) {
    let a = src[3] as f32 / 255.0;
    let da = dst[3] as f32 / 255.0 * (1.0 - a);
    let oa = a + da;
    for k in 0..3 {
        dst[k] = ((src[k] as f32 + dst[k] as f32 * da) / oa).round().min(255.0) as u8;
    }
    dst[3] = (oa * 255.0).round() as u8;
}

/// What the computer's fonts were asked for so far, and the answers. (Apart
/// from the `Finder`, so a frame never waits while something is looked for.)
#[derive(Default)]
struct Found {
    /// By character, bold, and the language a Chinese character is in.
    fonts: HashMap<(char, bool, Option<&'static str>), Option<Arc<Loaded>>>,
    /// The colour emoji font, once looked for.
    pictures: Option<Option<Arc<Loaded>>>,
}

fn found() -> MutexGuard<'static, Found> {
    static FOUND: OnceLock<Mutex<Found>> = OnceLock::new();
    FOUND.get_or_init(Default::default).lock_ok()
}

/// A font on this computer that has `c`, looked for once.
fn find(c: char, bold: bool, east: Option<&'static str>) -> Option<Arc<Loaded>> {
    let known = || found().fonts.get(&(c, bold, east)).cloned();
    if let Some(f) = known() {
        return f;
    }
    if do_without() {
        return None;
    }
    let mut finder = finder();
    // (Another thread may have been looking for the same one.)
    if let Some(f) = known() {
        return f;
    }
    let f = finder.search(c, bold, east);
    found().fonts.insert((c, bold, east), f.clone());
    f
}

/// The colour emoji font, if there is one.
fn pictures() -> Option<Arc<Loaded>> {
    let known = || found().pictures.clone();
    if let Some(f) = known() {
        return f;
    }
    if do_without() {
        return None;
    }
    let mut finder = finder();
    if let Some(f) = known() {
        return f;
    }
    let f = finder.query('😀', false, vec![QueryFamily::Generic(GenericFamily::Emoji)], None);
    found().pictures = Some(f.clone());
    f
}

/// The computer's fonts. Looking through them takes a moment.
struct Finder {
    fonts: Option<(Collection, SourceCache)>,
    loaded: Vec<((u64, u32, bool), Option<Arc<Loaded>>)>,
    locale: Option<Language>,
}

fn finder() -> MutexGuard<'static, Finder> {
    static FINDER: OnceLock<Mutex<Finder>> = OnceLock::new();
    FINDER
        .get_or_init(|| Mutex::new(Finder { fonts: None, loaded: Vec::new(), locale: own_locale() }))
        .lock_ok()
}

/// The computer's language. (Simplified Chinese as "zh-SG": the font finder
/// takes "zh-CN" to mean whichever font it found for Chinese first.)
fn own_locale() -> Option<Language> {
    let l = Language::parse(&sys_locale::get_locale()?).ok()?;
    let simplified = l.language() == "zh" && l.script() != Some("Hant") && !matches!(l.region(), Some("HK" | "TW" | "MO"));
    if simplified { Language::parse("zh-SG").ok() } else { Some(l) }
}

/// Nothing can be looked for while a test holds this: a search that takes
/// as long as the test likes.
#[cfg(test)]
pub fn hold_searches() -> impl Sized {
    finder()
}

/// Look through the computer's fonts, which takes a moment, and find the
/// ones for these words, in the background: so the first name in another
/// script doesn't hold a frame of the program up.
pub fn get_ready(words: Vec<String>) {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let first = !STARTED.swap(true, std::sync::atomic::Ordering::Relaxed);
    let words: Vec<String> = words.into_iter().filter(|w| !w.is_ascii()).collect();
    if !first && words.is_empty() {
        return;
    }
    let _ = std::thread::Builder::new().name("fonts".into()).spawn(move || {
        finder().open();
        let (bold, regular) = super::text::system_fonts();
        for w in &words {
            super::text::line(bold, 24.0, w);
            super::text::line(regular, 24.0, w);
        }
    });
}

impl Finder {
    fn open(&mut self) -> &mut (Collection, SourceCache) {
        self.fonts.get_or_insert_with(|| (Collection::new(CollectionOptions { shared: false, system_fonts: true }), SourceCache::new(SourceCacheOptions::default())))
    }

    fn search(&mut self, c: char, bold: bool, east: Option<&'static str>) -> Option<Arc<Loaded>> {
        use GenericFamily as G;
        let generic = |g: &[G]| g.iter().map(|g| QueryFamily::Generic(*g)).collect::<Vec<_>>();
        let script = match c.script() {
            Script::Common | Script::Inherited | Script::Unknown => None,
            s => fontique::Script::parse(s.short_name()).ok(),
        };
        if let Some(script) = script {
            // Chinese characters: in the style of the language they're in,
            // else the computer's own, then the others', since each font
            // has different ones.
            let named = |l: &str| Language::parse(l).ok().map(|l| FallbackKey::new(script, Some(&l)));
            let mut keys: Vec<FallbackKey> = east.and_then(named).into_iter().collect();
            keys.push(FallbackKey::new(script, self.locale.as_ref()));
            if c.script() == Script::Han {
                keys.extend(["zh-SG", "zh-TW", "ja", "ko"].iter().filter_map(|l| named(l)));
            }
            for key in keys {
                if let Some(f) = self.query(c, bold, Vec::new(), Some(key)) {
                    return Some(f);
                }
            }
        }
        let mut families = generic(&[G::SansSerif, G::SystemUi]);
        families.extend(BY_NAME.iter().map(|n| QueryFamily::Named(n)));
        families.extend(generic(&[G::Math, G::Serif, G::Monospace]));
        if let Some(f) = self.query(c, bold, families, None) {
            return Some(f);
        }
        // The symbols that come with the app, then (a symbol shown as a
        // picture at worst) the emoji.
        static BUNDLED: OnceLock<Vec<Arc<Loaded>>> = OnceLock::new();
        let bundled = BUNDLED.get_or_init(|| crate::ui::fonts::BUNDLED.iter().filter_map(|(_, b)| Loaded::new(Blob::from(b.to_vec()), 0, &[])).map(Arc::new).collect());
        bundled.iter().find(|f| f.has(c)).cloned().or_else(|| self.query(c, bold, generic(&[G::Emoji]), None))
    }

    /// The first of these fonts that can draw `c`.
    fn query(&mut self, c: char, bold: bool, families: Vec<QueryFamily<'_>>, key: Option<FallbackKey>) -> Option<Arc<Loaded>> {
        let mut fonts: Vec<QueryFont> = Vec::new();
        {
            let (collection, cache) = self.open();
            let mut q = collection.query(cache);
            q.set_attributes(Attributes::new(FontWidth::NORMAL, FontStyle::Normal, if bold { FontWeight::BOLD } else { FontWeight::NORMAL }));
            q.set_families(families);
            if let Some(key) = key {
                q.set_fallbacks(key);
            }
            q.matches_with(|f| {
                if f.charmap().and_then(|m| m.map(c)).is_some_and(|g| g != 0) {
                    fonts.push(f.clone());
                }
                if fonts.len() < 8 { QueryStatus::Continue } else { QueryStatus::Stop }
            });
        }
        fonts.into_iter().find_map(|f| self.load(f, bold).filter(|l| l.has(c)))
    }

    fn load(&mut self, f: QueryFont, bold: bool) -> Option<Arc<Loaded>> {
        let key = (f.blob.id(), f.index, bold && !f.synthesis.variation_settings().is_empty());
        if let Some((_, l)) = self.loaded.iter().find(|l| l.0 == key) {
            return l.clone();
        }
        let l = Loaded::new(f.blob.clone(), f.index, f.synthesis.variation_settings()).map(Arc::new);
        self.loaded.push((key, l.clone()));
        l
    }
}
