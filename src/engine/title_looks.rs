//! The ready-made looks for titles, besides the plain box (which is
//! `graphics::render_title`): an accent bar, two tones, and a banner right
//! across the picture. Each is drawn at the size it's shown at, once, when
//! its words, colours or size change.
//!
//! Sizes are shares of the picture's shorter side. Text sits by the height
//! of its capitals rather than its line height, so the space above and
//! below it looks even whatever the font.

use super::text::{draw_text, ellipsize, fill_rect, fonts, text_width};
use crate::config::{Graphic, TitleLook};
use ab_glyph::{Font, FontArc, PxScale};
use image::RgbaImage;

/// How close to the picture's edge these looks come, as a share of it: a
/// title set nearer (or partly off the picture) is moved in to here.
const EDGE: f32 = 0.025;
/// How far in from the sides a banner's text stays.
const BANNER_EDGE: f32 = 0.05;
/// The smallest a long name makes its title, before it's shortened with "…".
const SMALLEST: f32 = 0.35;
/// How much smaller a long second line gets by itself, before the whole
/// title does.
const SMALLER_ROLE: f32 = 0.8;

/// A title's sizes, as shares of the picture's shorter side.
struct Sizes {
    name: f32,
    role: f32,
    /// The accent bar down the left edge, or the line along the top.
    bar: f32,
    /// Between the bar (or the edge) and the text, and right of the text.
    side: f32,
    /// Above the name's capitals and below the last line.
    top: f32,
    /// From the name's baseline to the top of the second line's capitals.
    gap: f32,
}

const ACCENT_BAR: Sizes = Sizes { name: 0.052, role: 0.032, bar: 0.022, side: 0.028, top: 0.030, gap: 0.024 };
/// (`gap` here is the space above and below the second line in its band.)
const TWO_TONE: Sizes = Sizes { name: 0.052, role: 0.032, bar: 0.0, side: 0.028, top: 0.023, gap: 0.017 };
const BANNER: Sizes = Sizes { name: 0.078, role: 0.036, bar: 0.009, side: 0.0, top: 0.034, gap: 0.028 };

type Rgb = [u8; 3];

struct Colors {
    text: Rgb,
    background: Rgb,
    accent: Rgb,
    /// How solid the background is.
    alpha: u8,
}

impl Colors {
    fn of(cfg: &Graphic) -> Colors {
        let d = Graphic::default();
        let rgb = |s: &str, default: &str| super::graphics::rgb_of(s, crate::config::parse_color(default).unwrap_or(0));
        Colors {
            text: rgb(&cfg.text_color, &d.text_color),
            background: rgb(&cfg.box_color, &d.box_color),
            accent: rgb(&cfg.accent_color, &d.accent_color),
            alpha: (cfg.box_opacity.clamp(0.0, 1.0) * 255.0) as u8,
        }
    }

    /// The text on the accent colour: the text colour, unless it can't be
    /// read there (white on yellow) and the background colour can.
    fn on_accent(&self) -> Rgb {
        let text = contrast(self.text, self.accent);
        if text < 3.0 && contrast(self.background, self.accent) > text { self.background } else { self.text }
    }

    /// The second line on the background: a little quieter than the name.
    fn quiet(&self) -> Rgb {
        std::array::from_fn(|i| ((self.text[i] as u16 * 4 + self.background[i] as u16) / 5) as u8)
    }
}

/// The colour of the name on a two-tone title's accent band.
pub fn on_accent(cfg: &Graphic) -> [u8; 3] {
    Colors::of(cfg).on_accent()
}

fn solid(c: Rgb) -> [u8; 4] {
    [c[0], c[1], c[2], 255]
}

/// How well one colour reads on another: 1 (not at all) to 21 (black on
/// white), as WCAG counts it.
fn contrast(a: Rgb, b: Rgb) -> f32 {
    let light = |c: Rgb| {
        let l = c.map(|v| {
            let v = v as f32 / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        });
        0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2]
    };
    let (a, b) = (light(a), light(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The height of a font's capitals, at size 1.
fn cap_height(font: &FontArc) -> f32 {
    let g = font.glyph_id('H').with_scale(PxScale::from(1000.0));
    font.outline_glyph(g).map(|o| -o.px_bounds().min.y / 1000.0).filter(|h| (0.3..1.2).contains(h)).unwrap_or(0.7)
}

/// A title's words, sized to fit.
struct Fitted {
    bold: FontArc,
    regular: FontArc,
    /// Every size is multiplied by this (pixels for a share of 1).
    unit: f32,
    name: String,
    role: String,
    name_px: f32,
    role_px: f32,
    /// The heights of the two lines' capitals, in pixels.
    name_cap: f32,
    role_cap: f32,
    /// The wider line, in pixels.
    text_w: f32,
}

/// Size a title's words for `width` pixels, `sides` of it (a share, as the
/// sizes are) taken by its bar and side gaps: a long second line gets a little smaller, then the whole
/// title does, as a long name always has; past `SMALLEST` the words are
/// shortened with "…".
fn fit(cfg: &Graphic, canvas: (u32, u32), s: &Sizes, sides: f32, width: f32) -> Fitted {
    let (bold, regular) = fonts(&cfg.font);
    let (name, role) = (cfg.title.trim(), cfg.subtitle.trim());
    // (Only a second line: it takes the name's place.)
    let (name, role) = if name.is_empty() { (role, "") } else { (name, role) };
    let full = canvas.0.min(canvas.1) as f32;
    let sides = sides * full;
    let (nw, rw) = (text_width(&bold, s.name * full, name), text_width(&regular, s.role * full, role));
    let k = (width / (nw.max(rw * SMALLER_ROLE) + sides)).clamp(SMALLEST, 1.0);
    let room = width - sides * k;
    let name_px = s.name * full * k;
    let role_px = s.role * full * k * (room / (rw * k).max(1.0)).clamp(SMALLER_ROLE, 1.0);
    // (Half a pixel over is rounding, not too long.)
    let name = ellipsize(&bold, name_px, name, room + 0.5);
    let role = ellipsize(&regular, role_px, role, room + 0.5);
    let text_w = text_width(&bold, name_px, &name).max(text_width(&regular, role_px, &role));
    let (name_cap, role_cap) = (cap_height(&bold) * name_px, cap_height(&regular) * role_px);
    Fitted { bold, regular, unit: full * k, name, role, name_px, role_px, name_cap, role_cap, text_w }
}

/// Draw a title in one of these looks (`cfg.look`; not the box).
pub fn render(cfg: &Graphic, canvas: (u32, u32)) -> RgbaImage {
    let c = Colors::of(cfg);
    if cfg.look == TitleLook::BoldBanner {
        return banner(cfg, canvas, &c);
    }
    let two = cfg.look == TitleLook::TwoTone;
    let s = if two { TWO_TONE } else { ACCENT_BAR };
    let w = (cfg.width.clamp(0.05, 1.0 - EDGE * 2.0) * canvas.0 as f32).round().max(2.0);
    let f = fit(cfg, canvas, &s, s.bar + s.side * 2.0, w);
    let has_role = !f.role.is_empty();
    let top = (s.top * f.unit).round();
    let name_line = top + f.name_cap.round();
    if two {
        let split = name_line + top;
        let pad = (s.gap * f.unit).round();
        let h = split + if has_role { pad * 2.0 + f.role_cap.round() } else { 0.0 };
        let mut img = blank(w, h, c.background, c.alpha);
        // (Solid: it's what the name is read against.)
        img.enumerate_pixels_mut().filter(|(_, y, _)| (*y as f32) < split).for_each(|(_, _, p)| *p = image::Rgba(solid(c.accent)));
        let x = (s.side * f.unit).round();
        draw_text(&mut img, &f.bold, f.name_px, x, name_line, &f.name, c.on_accent());
        draw_text(&mut img, &f.regular, f.role_px, x, split + pad + f.role_cap.round(), &f.role, c.text);
        return img;
    }
    let bar = (s.bar * f.unit).round().max(3.0);
    let role_line = name_line + if has_role { (s.gap * f.unit).round() + f.role_cap.round() } else { 0.0 };
    let mut img = blank(w, role_line + top, c.background, c.alpha);
    let h = img.height() as i32;
    fill_rect(&mut img, 0, 0, bar as i32, h, solid(c.accent));
    let x = bar + (s.side * f.unit).round();
    draw_text(&mut img, &f.bold, f.name_px, x, name_line, &f.name, c.text);
    draw_text(&mut img, &f.regular, f.role_px, x, role_line, &f.role, c.quiet());
    img
}

/// The bold banner: a band across the whole picture with a line of the
/// accent colour along its top. Its text starts where the title is set
/// across the picture, or as far left of that as it needs to fit.
fn banner(cfg: &Graphic, canvas: (u32, u32), c: &Colors) -> RgbaImage {
    let s = BANNER;
    let w = canvas.0 as f32;
    let f = fit(cfg, canvas, &s, 0.0, w * (1.0 - BANNER_EDGE * 2.0));
    let line = (s.bar * f.unit).round().max(2.0);
    let top = (s.top * f.unit).round();
    let name_line = line + top + f.name_cap.round();
    let role_line = name_line + if f.role.is_empty() { 0.0 } else { (s.gap * f.unit).round() + f.role_cap.round() };
    let mut img = blank(w, role_line + top, c.background, c.alpha);
    fill_rect(&mut img, 0, 0, w as i32, line as i32, solid(c.accent));
    let x = (cfg.x * w).min(w * (1.0 - BANNER_EDGE) - f.text_w).max(w * BANNER_EDGE).round();
    draw_text(&mut img, &f.bold, f.name_px, x, name_line, &f.name, c.text);
    draw_text(&mut img, &f.regular, f.role_px, x, role_line, &f.role, c.quiet());
    img
}

fn blank(w: f32, h: f32, rgb: Rgb, alpha: u8) -> RgbaImage {
    RgbaImage::from_pixel((w as u32).max(2), (h as u32).max(2), image::Rgba([rgb[0], rgb[1], rgb[2], alpha]))
}

/// Where a title in one of these looks goes (x, y, w, h as fractions of the
/// picture): where it's set, moved in from the edges if it's too near
/// them, pixel for pixel so its text is sharp. A banner is the picture's
/// width, and can sit right at the top or bottom.
pub fn place(cfg: &Graphic, image: (u32, u32), canvas: (u32, u32)) -> [f32; 4] {
    let edge = if cfg.look == TitleLook::BoldBanner { 0.0 } else { EDGE };
    let along = |at: f32, size: u32, of: u32| {
        let (size, of) = (size as f32, of.max(1) as f32);
        // (Taller than the picture, which only a tiny one could be: at the top.)
        let at = (at * of).min(of * (1.0 - edge) - size).max(of * edge).round();
        (at / of, size / of)
    };
    let x = if cfg.look == TitleLook::BoldBanner { 0.0 } else { cfg.x };
    let ((x, w), (y, h)) = (along(x, image.0, canvas.0), along(cfg.y, image.1, canvas.1));
    [x, y, w, h]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ShowColors;
    use crate::engine::graphics::{place as placed, render_title};

    const LOOKS: [TitleLook; 3] = [TitleLook::AccentBar, TitleLook::TwoTone, TitleLook::BoldBanner];

    fn title(look: TitleLook, name: &str, role: &str) -> Graphic {
        Graphic { look, accent_color: "#d01020".into(), ..Graphic::title("Names", name, role) }
    }

    fn is(p: &image::Rgba<u8>, c: Rgb) -> bool {
        p.0[..3].iter().zip(c).all(|(a, b)| a.abs_diff(b) < 3)
    }

    /// The box as it was before there were looks, step for step: titles in
    /// existing shows must not change.
    fn box_before(cfg: &Graphic, canvas: (u32, u32)) -> RgbaImage {
        use ab_glyph::ScaleFont;
        let (bold, regular) = fonts(&cfg.font);
        let ch = canvas.1 as f32;
        let (title_px, sub_px, pad, bar) = ((ch * 0.048).max(10.0), (ch * 0.032).max(8.0), ch * 0.022, (ch * 0.008).max(2.0));
        let has_sub = !cfg.subtitle.trim().is_empty();
        let tw = text_width(&bold, title_px, &cfg.title);
        let sw = if has_sub { text_width(&regular, sub_px, &cfg.subtitle) } else { 0.0 };
        let w = (tw.max(sw) + pad * 2.0 + bar).max(cfg.width * canvas.0 as f32).ceil() as u32;
        let h = (pad * 2.0 + title_px * 1.05 + if has_sub { sub_px * 1.35 } else { 0.0 }).ceil() as u32;
        let mut img = RgbaImage::from_pixel(w, h, image::Rgba([0x10, 0x18, 0x20, 191]));
        fill_rect(&mut img, 0, 0, bar as i32, h as i32, [255; 4]);
        draw_text(&mut img, &bold, title_px, bar + pad, pad + bold.as_scaled(PxScale::from(title_px)).ascent(), &cfg.title, [255; 3]);
        if has_sub {
            let y = pad + title_px * 1.05 + sub_px * 0.25 + regular.as_scaled(PxScale::from(sub_px)).ascent();
            draw_text(&mut img, &regular, sub_px, bar + pad, y, &cfg.subtitle, [195, 197, 199]);
        }
        img
    }

    #[test]
    fn a_title_in_the_box_look_is_drawn_as_it_always_was() {
        for (name, role) in [("Alex Morgan", "Presenter"), ("Alex Morgan", ""), ("Alexandra Constantinopoulos & Bartholomew Featherstone", "Hosts")] {
            for canvas in [(1920, 1080), (1280, 720)] {
                // As an old show file has it, and as one made now on show colours not changed yet.
                let old: Graphic = toml::from_str(&format!("kind = \"title\"\ntitle = \"{name}\"\nsubtitle = \"{role}\"\nx = 0.05\ny = 0.76\nwidth = 0.36")).unwrap();
                let new = Graphic::title("Title", name, role).colored(&ShowColors::default());
                assert!(new.use_show_colors && !old.use_show_colors);
                for g in [old, new] {
                    let img = render_title(&g, canvas);
                    assert!(img == box_before(&g, canvas), "{name} at {canvas:?}");
                    // And where it always was: its width set, its height following.
                    let h = 0.36 * canvas.0 as f32 / canvas.1 as f32 * img.height() as f32 / img.width() as f32;
                    assert_eq!(placed(&g, img.dimensions(), canvas), [0.05, 0.76, 0.36, h]);
                }
            }
        }
    }

    #[test]
    fn every_look_is_drawn_whole_inside_the_picture() {
        let long = ("Dr Alexandra Constantinopoulos-Whitfield & Bartholomew Featherstone", "Professor of comparative literature at the University of Edinburgh");
        for look in LOOKS {
            for canvas in [(1920, 1080), (640, 360), (1080, 1920)] {
                for (name, role) in [("Maya Chen", "Host"), ("Maya Chen", ""), long, ("", "Only a second line")] {
                    // Where it starts out, and off or over every edge, narrow and wide.
                    for (x, y, width) in [(0.05, 0.76, 0.36), (0.0, 0.0, 1.0), (1.0, 1.0, 0.1), (0.9, 0.97, 0.6)] {
                        let g = Graphic { x, y, width, ..title(look, name, role) };
                        let img = render_title(&g, canvas);
                        let what = format!("{look:?} {name:?} at {x},{y} {width} in {canvas:?}");
                        let [x, y, w, h] = placed(&g, img.dimensions(), canvas);
                        assert!(x >= 0.0 && y >= 0.0 && x + w <= 1.0001 && y + h <= 1.0001, "{what}: {:?}", [x, y, w, h]);
                        // Shown at the size it's drawn, so it's sharp.
                        assert!((w * canvas.0 as f32 - img.width() as f32).abs() < 0.1 && (h * canvas.1 as f32 - img.height() as f32).abs() < 0.1, "{what}");
                        assert!(img.pixels().filter(|p| p[0] > 150 && p[1] > 150).count() > 10, "{what}: no name");
                        assert!(img.pixels().filter(|p| is(p, [0xd0, 0x10, 0x20])).count() as u32 >= img.width().min(img.height()), "{what}: no accent colour");
                        // No text runs to the right or bottom edge (where it would be cut off).
                        let (iw, ih) = img.dimensions();
                        let edge = |px: &image::Rgba<u8>| px[0] > 150 && px[1] > 150;
                        assert!(!(0..ih).any(|y| edge(img.get_pixel(iw - 1, y))) && !(0..iw).any(|x| edge(img.get_pixel(x, ih - 1))), "{what}: cut off");
                    }
                }
            }
        }
    }

    #[test]
    fn a_banner_goes_right_across_and_two_tones_become_one_without_a_second_line() {
        let canvas = (1920, 1080);
        let g = title(TitleLook::BoldBanner, "Maya Chen", "Host");
        let img = render_title(&g, canvas);
        let [x, y, w, _] = placed(&g, img.dimensions(), canvas);
        assert_eq!((x, w), (0.0, 1.0));
        assert!((y - 0.76).abs() < 0.001, "at the title's height");
        let two = render_title(&title(TitleLook::TwoTone, "Maya Chen", "Host"), canvas);
        let one = render_title(&title(TitleLook::TwoTone, "Maya Chen", ""), canvas);
        let (accent, back) = ([0xd0, 0x10, 0x20], [0x10, 0x18, 0x20]);
        let right = |i: &RgbaImage, y: u32| *i.get_pixel(i.width() - 1, y);
        assert!(is(&right(&two, 0), accent) && is(&right(&two, two.height() - 1), back));
        assert!(is(&right(&one, 0), accent) && is(&right(&one, one.height() - 1), accent), "one band");
        assert!(one.height() < two.height());
    }

    /// White on yellow can't be read: the name takes the background colour.
    #[test]
    fn the_name_can_be_read_on_a_light_accent() {
        let g = |accent: &str| Graphic { accent_color: accent.into(), ..title(TitleLook::TwoTone, "Maya", "") };
        assert_eq!(on_accent(&g("#f2c200")), [0x10, 0x18, 0x20]);
        assert_eq!(on_accent(&g("#d01020")), [255; 3]);
        assert_eq!(on_accent(&g(&Graphic::default().accent_color)), [255; 3]);
    }

    #[test]
    fn a_long_name_gets_smaller_then_shorter() {
        let canvas = (1920, 1080);
        let f = |name: &str, width: f32| fit(&title(TitleLook::AccentBar, name, "Host"), canvas, &ACCENT_BAR, ACCENT_BAR.bar + ACCENT_BAR.side * 2.0, width);
        let (short, long, longest) = (f("Maya Chen", 700.0), f("Alexandra Constantinopoulos-Whitfield", 700.0), f("Alexandra Constantinopoulos-Whitfield", 200.0));
        assert!(long.name_px < short.name_px && long.name.ends_with("Whitfield"), "{} {}", long.name_px, long.name);
        assert!(longest.name.ends_with('…'), "{}", longest.name);
        // A long second line gets a little smaller by itself first.
        let long = "Professor of comparative literature, York";
        let width = text_width(&short.regular, short.role_px, long) * 0.9;
        let role = |r: &str| fit(&title(TitleLook::AccentBar, "Maya Chen", r), canvas, &ACCENT_BAR, 0.0, width);
        let (host, prof) = (role("Host"), role(long));
        assert!(prof.role_px < host.role_px && prof.name_px == host.name_px, "{} {}", prof.role_px, prof.name_px);
    }
}
