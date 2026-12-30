//! Edit layout's frames: the lines they snap to as they're dragged, their
//! place and size in pixels, the order Tab goes round them in, and giving a
//! picture's framing to the other scenes. Pure maths, tested here; ui.rs
//! draws it and handles the mouse and the keys.

use crate::scene::{Layer, Scene, MAX_FRAME, MIN_FRAME};

/// How near (a part of the program's width or height) a frame has to be to
/// a line to snap to it.
const NEAR: f32 = 0.012;
/// Closer than this is on the line.
const ON: f32 = 1e-4;

/// Lines across the program: `x` are upright ones (how far across), `y`
/// level ones (how far down), as parts of its width and height.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Lines {
    pub x: Vec<f32>,
    pub y: Vec<f32>,
}

/// What frame `at` can snap to: the edges and centre of the program, then
/// the edges and centres of the other frames (where they're in the picture).
pub(super) fn snap_lines(layers: &[Layer], at: usize) -> Lines {
    let mut out = Lines { x: vec![0.0, 0.5, 1.0], y: vec![0.0, 0.5, 1.0] };
    let add = |to: &mut Vec<f32>, start: f32, size: f32| {
        for v in [start, start + size / 2.0, start + size] {
            if (-ON..=1.0 + ON).contains(&v) && !to.iter().any(|t| (t - v).abs() < ON) {
                to.push(v);
            }
        }
    };
    for (_, l) in layers.iter().enumerate().filter(|(i, _)| *i != at) {
        add(&mut out.x, l.x, l.w);
        add(&mut out.y, l.y, l.h);
    }
    out
}

/// `start` dragged by `by` (parts of the program): its edges and centre snap
/// to `lines` near them, and it's kept where part of it still shows. Also
/// the lines it's on now, to draw.
pub(super) fn moved(start: &Layer, by: [f32; 2], lines: &Lines) -> (Layer, Lines) {
    let (x, on_x) = move_along(start.x + by[0], start.w, &lines.x);
    let (y, on_y) = move_along(start.y + by[1], start.h, &lines.y);
    (Layer { x, y, ..*start }, Lines { x: on_x, y: on_y })
}

fn move_along(v: f32, size: f32, lines: &[f32]) -> (f32, Vec<f32>) {
    let parts = [0.0, size / 2.0, size];
    // (Never snapped to where none of it shows.)
    let (least, most) = (-size + 0.02, 0.98);
    let snapped = lines
        .iter()
        .flat_map(|t| parts.iter().map(move |p| t - p))
        .filter(|to| (to - v).abs() < NEAR && *to >= least && *to <= most)
        .min_by(|a, b| (a - v).abs().total_cmp(&(b - v).abs()));
    match snapped {
        Some(to) => (to, on(lines, &parts.map(|p| to + p))),
        None => (v.max(least).min(most), Vec::new()),
    }
}

/// `start` made bigger or smaller by dragging its bottom right corner by
/// `by`: its right and bottom edges snap to `lines` near them. With
/// `keep_shape` the height follows the width (and one of the two snaps).
/// Also the lines it's on now, to draw.
pub(super) fn resized(start: &Layer, by: [f32; 2], keep_shape: bool, lines: &Lines) -> (Layer, Lines) {
    let mut l = *start;
    let ok = |size: f32| (MIN_FRAME..=MAX_FRAME).contains(&size);
    // The size that puts an edge on the nearest line, and how far that is.
    let near = |from: f32, size: f32, lines: &[f32]| lines.iter().map(|t| t - from).filter(|s| ok(*s) && (s - size).abs() < NEAR).min_by(|a, b| (a - size).abs().total_cmp(&(b - size).abs()));
    l.w = (start.w + by[0]).clamp(MIN_FRAME, MAX_FRAME);
    let (mut on_x, mut on_y) = (false, false);
    if keep_shape {
        let shape = start.w / start.h.max(1e-4);
        l.h = l.w / shape;
        let (w, h) = (near(l.x, l.w, &lines.x), near(l.y, l.h, &lines.y).filter(|h| ok(h * shape)));
        match (w, h) {
            (Some(w), h) if h.is_none_or(|h| (w - l.w).abs() <= (h - l.h).abs()) => (l.w, l.h) = (w, w / shape),
            (_, Some(h)) => (l.w, l.h) = (h * shape, h),
            _ => {}
        }
        (on_x, on_y) = (w.is_some(), h.is_some());
    } else {
        l.h = (start.h + by[1]).clamp(MIN_FRAME, MAX_FRAME);
        if let Some(w) = near(l.x, l.w, &lines.x) {
            (l.w, on_x) = (w, true);
        }
        if let Some(h) = near(l.y, l.h, &lines.y) {
            (l.h, on_y) = (h, true);
        }
    }
    let guides = Lines { x: if on_x { on(&lines.x, &[l.x + l.w]) } else { Vec::new() }, y: if on_y { on(&lines.y, &[l.y + l.h]) } else { Vec::new() } };
    (l, guides)
}

/// The lines that one of `at` is on.
fn on(lines: &[f32], at: &[f32]) -> Vec<f32> {
    lines.iter().copied().filter(|t| at.iter().any(|v| (v - t).abs() < ON)).collect()
}

/// The frame Tab picks after `now` (`back`: Shift+Tab, the one before it),
/// round and round in the order you'd read them: along each row, then the
/// next row down. With none picked, the first (or the last).
pub(super) fn next_frame(layers: &[Layer], now: Option<usize>, back: bool) -> Option<usize> {
    let mut left: Vec<usize> = (0..layers.len()).collect();
    left.sort_by(|a, b| layers[*a].y.total_cmp(&layers[*b].y));
    let mut order = Vec::with_capacity(left.len());
    while let Some(top) = left.first().map(|i| layers[*i].y) {
        // (Tops this close together are one row.)
        let n = left.iter().take_while(|i| layers[**i].y <= top + 0.05).count().max(1);
        let mut row: Vec<usize> = left.drain(..n).collect();
        row.sort_by(|a, b| layers[*a].x.total_cmp(&layers[*b].x));
        order.extend(row);
    }
    let n = order.len();
    let at = now.and_then(|now| order.iter().position(|i| *i == now));
    let to = match (at, back) {
        _ if n == 0 => return None,
        (None, false) => 0,
        (None, true) => n - 1,
        (Some(at), false) => (at + 1) % n,
        (Some(at), true) => (at + n - 1) % n,
    };
    Some(order[to])
}

/// One of the four boxes for a frame's place and size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Measure {
    X,
    Y,
    W,
    H,
}

impl Measure {
    pub const ALL: [Measure; 4] = [Measure::X, Measure::Y, Measure::W, Measure::H];

    /// On the box.
    pub fn label(self) -> &'static str {
        match self {
            Measure::X => "X",
            Measure::Y => "Y",
            Measure::W => "W",
            Measure::H => "H",
        }
    }

    /// In words, for its hover text.
    pub fn describe(self) -> &'static str {
        match self {
            Measure::X => "How far the frame's left edge is from the left of the program",
            Measure::Y => "How far the frame's top edge is from the top of the program",
            Measure::W => "The frame's width",
            Measure::H => "The frame's height",
        }
    }

    /// In pixels of the program.
    pub fn of(self, l: &Layer, canvas: (u32, u32)) -> i32 {
        let (w, h) = (canvas.0 as f32, canvas.1 as f32);
        let v = match self {
            Measure::X => l.x * w,
            Measure::Y => l.y * h,
            Measure::W => l.w * w,
            Measure::H => l.h * h,
        };
        v.round() as i32
    }

    /// Put `l` at (or make it) `v` pixels, within what dragging allows: part
    /// of the frame always shows, and it's never too small to pick up.
    pub fn set(self, l: &mut Layer, v: i32, canvas: (u32, u32)) {
        let (w, h) = (v as f32 / canvas.0.max(1) as f32, v as f32 / canvas.1.max(1) as f32);
        match self {
            Measure::X => l.nudge(w - l.x, 0.0),
            Measure::Y => l.nudge(0.0, h - l.y),
            Measure::W => l.resize(w - l.w, 0.0),
            Measure::H => l.resize(0.0, h - l.h),
        }
    }
}

/// How many scenes besides `edited` show `source`.
pub(super) fn others_showing(scenes: &[Scene], edited: &str, source: usize) -> usize {
    scenes.iter().filter(|s| s.name != edited && s.layer_for(source).is_some()).count()
}

/// Frame `from`'s source the way it is in `from` (Fit or Fill, zoom, and
/// where the picture's centred) in every scene but `edited`, the one it's
/// from. Their frames keep their place and size. How many scenes changed.
pub(super) fn share_framing(scenes: &mut [Scene], edited: &str, from: &Layer) -> usize {
    let mut n = 0;
    for s in scenes.iter_mut().filter(|s| s.name != edited) {
        let mut changed = false;
        for l in s.layers.iter_mut().filter(|l| l.source == from.source) {
            if (l.fill, l.zoom, l.focus) != (from.fill, from.zoom, from.focus) {
                (l.fill, l.zoom, l.focus) = (from.fill, from.zoom, from.focus);
                changed = true;
            }
        }
        n += changed as usize;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    const HD: (u32, u32) = (1920, 1080);

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    #[test]
    fn a_moved_frame_snaps_to_the_program_and_to_other_frames() {
        let layers = [Layer::at(0, 0.1, 0.1, 0.3, 0.3), Layer::at(1, 0.6, 0.55, 0.2, 0.2)];
        let lines = snap_lines(&layers, 1);
        // Its left edge near the other's right edge (0.4).
        let (l, on) = moved(&layers[1], [-0.193, 0.0], &lines);
        assert!(close(l.x, 0.4), "{}", l.x);
        // (Which puts its centre on the program's too: both lines show.)
        assert!(on.x.len() == 2 && close(on.x[0], 0.5) && close(on.x[1], 0.4), "{:?}", on.x);
        // Its centre on the other's (0.25 down), while across it's free.
        let (l, on) = moved(&layers[1], [0.03, -0.405], &lines);
        assert!(close(l.y, 0.15) && close(l.x, 0.63));
        assert!(on.x.is_empty() && on.y.iter().any(|y| close(*y, 0.25)));
        // The program's edges and centre, as ever.
        let (l, on) = moved(&layers[1], [0.195, -0.158], &lines);
        assert!(close(l.x + l.w, 1.0) && close(l.y + l.h / 2.0, 0.5));
        assert!(on.x == [1.0] && on.y[0] == 0.5, "{on:?}");
        // Away from every line it goes exactly where it's put, with nothing to draw.
        let (l, on) = moved(&layers[1], [0.05, 0.05], &lines);
        assert!(close(l.x, 0.65) && close(l.y, 0.6));
        assert_eq!(on, Lines::default());
    }

    #[test]
    fn the_nearest_line_wins() {
        // Lines at 0.5 (the program's centre) and 0.51 (a frame's edge).
        let layers = [Layer::at(0, 0.51, 0.0, 0.3, 0.3), Layer::at(1, 0.2, 0.6, 0.1, 0.1)];
        let (l, on) = moved(&layers[1], [0.308, 0.0], &snap_lines(&layers, 1));
        assert!(close(l.x, 0.51), "{}", l.x);
        assert_eq!(on.x, vec![0.51]);
    }

    #[test]
    fn a_slow_drag_gets_away_from_a_line() {
        // Always worked out from where the drag began, so a frame moved a
        // little at a time doesn't stay stuck to the line it's on.
        let l = Layer::at(0, 0.0, 0.3, 0.2, 0.2);
        let lines = snap_lines(&[l], 0);
        let at = |dx: f32| moved(&l, [dx, 0.0], &lines).0.x;
        assert_eq!(at(0.005), 0.0);
        assert!(close(at(0.015), 0.015));
    }

    #[test]
    fn a_frame_never_snaps_out_of_the_picture() {
        let l = Layer::at(0, 0.5, 0.2, 0.2, 0.2);
        let lines = snap_lines(&[l], 0);
        assert!(close(moved(&l, [0.495, 0.0], &lines).0.x, 0.98));
        assert!(close(moved(&l, [-0.695, 0.0], &lines).0.x, -0.18));
        assert!(close(moved(&l, [-9.0, 9.0], &lines).0.y, 0.98));
        // Frames that hang off the edge only offer the lines that show.
        let off = Layer::at(1, -0.3, 0.0, 0.4, 1.0);
        let x = snap_lines(&[l, off], 0).x;
        assert!(x.len() == 4 && close(x[3], 0.1), "{x:?}");
    }

    #[test]
    fn a_resized_frame_snaps_its_right_and_bottom_edges() {
        let layers = [Layer::at(0, 0.1, 0.1, 0.2, 0.2), Layer::at(1, 0.6, 0.45, 0.3, 0.3)];
        let lines = snap_lines(&layers, 0);
        // The right edge to the other's left edge, the bottom one to its middle.
        let (l, on) = resized(&layers[0], [0.295, 0.305], false, &lines);
        assert!(close(l.x + l.w, 0.6) && close(l.y + l.h, 0.6), "{l:?}");
        assert!(close(on.x[0], 0.6) && close(on.y[0], 0.6));
        assert_eq!((l.x, l.y), (0.1, 0.1), "the other corner stays");
        // Keeping its shape, one edge snaps and the other follows.
        let (l, on) = resized(&layers[0], [0.193, 0.0], true, &lines);
        assert!(close(l.w, 0.4) && close(l.h, 0.4));
        assert_eq!((on.x, on.y), (vec![0.5], vec![0.5]));
        // Never too small to pick up.
        let (l, on) = resized(&layers[0], [-1.0, -1.0], false, &lines);
        assert_eq!((l.w, l.h), (MIN_FRAME, MIN_FRAME));
        assert_eq!(on, Lines::default());
    }

    #[test]
    fn the_boxes_place_and_size_a_frame_to_the_pixel() {
        let mut l = Layer::at(0, 0.25, 0.25, 0.5, 0.5);
        assert_eq!(Measure::ALL.map(|m| m.of(&l, HD)), [480, 270, 960, 540]);
        for (m, v) in Measure::ALL.into_iter().zip([33, 17, 641, 363]) {
            m.set(&mut l, v, HD);
        }
        assert_eq!(Measure::ALL.map(|m| m.of(&l, HD)), [33, 17, 641, 363]);
        // Partly off the picture, as dragging allows, but never all of it.
        Measure::X.set(&mut l, -200, HD);
        assert_eq!(Measure::X.of(&l, HD), -200);
        Measure::X.set(&mut l, -5000, HD);
        assert_eq!(Measure::X.of(&l, HD), -603);
        Measure::Y.set(&mut l, 5000, HD);
        assert_eq!(Measure::Y.of(&l, HD), 1058);
        // No smaller or bigger than dragging makes it, and a frame hanging
        // off the left stays in view as it's made narrower.
        Measure::H.set(&mut l, 0, HD);
        assert_eq!(Measure::H.of(&l, HD), 54);
        Measure::H.set(&mut l, 9999, HD);
        assert_eq!(Measure::H.of(&l, HD), 1620);
        Measure::X.set(&mut l, -400, HD);
        Measure::W.set(&mut l, 100, HD);
        assert_eq!(Measure::W.of(&l, HD), 438);
    }

    #[test]
    fn tab_goes_round_the_frames_in_reading_order() {
        // As the 5-camera layout has them: the centre one first in the list.
        let layers = [Layer::at(0, 0.34, 0.25, 0.3, 0.45), Layer::at(1, 0.01, 0.02, 0.3, 0.45), Layer::at(2, 0.01, 0.5, 0.3, 0.45), Layer::at(3, 0.68, 0.01, 0.3, 0.45), Layer::at(4, 0.68, 0.5, 0.3, 0.45)];
        let mut now = None;
        let mut seen = Vec::new();
        for _ in 0..6 {
            now = next_frame(&layers, now, false);
            seen.push(now.unwrap());
        }
        assert_eq!(seen, [1, 3, 0, 2, 4, 1], "(tops a pixel or two apart are one row)");
        // Shift+Tab goes the other way.
        assert_eq!(next_frame(&layers, None, true), Some(4));
        assert_eq!(next_frame(&layers, Some(1), true), Some(4));
        assert_eq!(next_frame(&layers, Some(0), true), Some(3));
        // A frame that's gone counts as none picked; no frames, nothing.
        assert_eq!(next_frame(&layers, Some(9), false), Some(1));
        assert_eq!(next_frame(&layers[..1], Some(0), false), Some(0));
        assert_eq!(next_frame(&[], None, false), None);
    }

    #[test]
    fn a_framing_goes_to_every_other_scene_with_the_source() {
        let scene = |name: &str, layers: Vec<Layer>| Scene { name: name.into(), layers, ..Default::default() };
        let mut close_up = Layer::at(1, 0.5, 0.0, 0.5, 1.0);
        (close_up.fill, close_up.zoom, close_up.focus) = (true, 2.0, [0.3, 0.4]);
        let mut scenes = vec![
            scene("Two", vec![Layer::at(0, 0.0, 0.0, 0.5, 1.0), close_up]),
            scene("Wide", vec![Layer::at(0, 0.0, 0.0, 1.0, 1.0)]),
            scene("Guest", vec![Layer::at(1, 0.0, 0.0, 1.0, 1.0)]),
            scene("Corner", vec![Layer::at(0, 0.0, 0.0, 1.0, 1.0), Layer::at(1, 0.7, 0.7, 0.25, 0.25)]),
        ];
        let before = scenes.clone();
        assert_eq!(others_showing(&scenes, "Two", 1), 2);
        assert_eq!(share_framing(&mut scenes, "Two", &close_up), 2);
        for (s, at) in [(2, 0), (3, 1)] {
            let (l, was) = (scenes[s].layers[at], before[s].layers[at]);
            assert_eq!((l.fill, l.zoom, l.focus), (true, 2.0, [0.3, 0.4]));
            assert_eq!((l.source, l.x, l.y, l.w, l.h), (was.source, was.x, was.y, was.w, was.h), "the frame itself stays");
        }
        assert_eq!(scenes[..2], before[..2]);
        assert_eq!(scenes[3].layers[0], before[3].layers[0], "other sources stay");
        // Again: they have it already.
        assert_eq!(share_framing(&mut scenes, "Two", &close_up), 0);
        assert_eq!(others_showing(&scenes, "Two", 3), 0);
    }
}
