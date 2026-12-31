//! GPU compositor (wgpu: Metal on macOS, DirectX 12 on Windows).
//!
//! Sources arrive as NV12 frames and are uploaded as two textures (Y and
//! CbCr); the shader converts to RGB, applies each source's crop, mirror,
//! colour and chroma key, and draws it with rounded corners, border and
//! shadow where the scene doesn't fill the screen. Wipes, pushes and dips
//! render both scenes off-screen and combine them. Graphics go on top.
//! The canvas is then converted back to NV12 for the encoders (at the
//! program size and, when streaming, at the stream size), and scaled to
//! RGBA for the monitors.

use super::graphics::GraphicLayer;
use super::switcher::Layout;
use super::vertical::{self, TallFrame};
use crate::config::{BackgroundMode, parse_color, FrameStyle, Matte, SourceLook, TransitionMode};
use crate::media::{Ns, Pixels, VideoFrame};
use crate::scene::PadState;
use anyhow::{anyhow, bail, Context, Result};
use crate::util::LockExt;
use crossbeam_channel::{unbounded, Receiver, Sender};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use wgpu::util::DeviceExt;

/// Uniforms for one draw (see `U` in compositor.wgsl).
#[repr(C)]
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Quad {
    rect: [f32; 4],
    uv: [f32; 4],
    params: [f32; 4],
    px: [f32; 4],
    style: [f32; 4],
    style2: [f32; 4],
    border: [f32; 4],
    color: [f32; 4],
    key: [f32; 4],
    key2: [f32; 4],
    keyrgb: [f32; 4],
    trans: [f32; 4],
    dip: [f32; 4],
    lut: [f32; 4],
    bg: [f32; 4],
}

impl Quad {
    fn full(alpha: f32, taps: f32, foot: [f32; 2]) -> Quad {
        Quad { rect: [-1.0, 1.0, 1.0, -1.0], uv: [0.0, 0.0, 1.0, 1.0], params: [alpha, taps, foot[0], foot[1]], ..Default::default() }
    }
}

/// A source's look, ready for the shader.
#[derive(Clone, Copy)]
struct LookGpu {
    uv: [f32; 4],
    color: [f32; 4],
    key: [f32; 4],
    key2: [f32; 4],
    keyrgb: [f32; 4],
    lut_strength: f32,
    /// Behind the people: 0 cut out, 1 blurred, 2 a picture; blur amount.
    bg_mode: f32,
    blur: f32,
}

impl Default for LookGpu {
    fn default() -> Self {
        LookGpu::from(&SourceLook::default())
    }
}

fn rgb01(s: &str, fallback: u32) -> [f32; 3] {
    let c = parse_color(s).unwrap_or(fallback);
    [((c >> 16) & 255) as f32 / 255.0, ((c >> 8) & 255) as f32 / 255.0, (c & 255) as f32 / 255.0]
}

impl From<&SourceLook> for LookGpu {
    fn from(l: &SourceLook) -> Self {
        let r = l.crop_rect();
        let uv = if l.mirror { [r[2], r[1], r[0], r[3]] } else { r };
        let k = rgb01(&l.key_color, 0x00d040);
        // Key colour's CbCr as the shader samples it (BT.709 video range).
        let cb = (128.0 + 224.0 * (-0.1146 * k[0] - 0.3854 * k[1] + 0.5 * k[2])) / 255.0;
        let cr = (128.0 + 224.0 * (0.5 * k[0] - 0.4542 * k[1] - 0.0458 * k[2])) / 255.0;
        LookGpu {
            uv,
            color: [l.brightness.clamp(-1.0, 1.0), l.contrast.clamp(0.0, 3.0), l.saturation.clamp(0.0, 3.0), l.warmth.clamp(-1.0, 1.0)],
            key: [cb, cr, l.key_similarity.clamp(0.0, 1.0) * 0.5, l.key_smoothness.clamp(0.0, 1.0) * 0.5],
            key2: [l.key_spill.clamp(0.0, 1.0), if l.chroma_key { 1.0 } else { 0.0 }, if l.remove_background { 1.0 } else { 0.0 }, 0.0],
            keyrgb: [k[0], k[1], k[2], l.tint.clamp(-1.0, 1.0)],
            lut_strength: if l.lut.is_some() { l.lut_strength.clamp(0.0, 1.0) } else { 0.0 },
            bg_mode: match l.background {
                BackgroundMode::Remove => 0.0,
                BackgroundMode::Blur => 1.0,
                BackgroundMode::Replace if l.background_image.is_some() => 2.0,
                // No picture chosen yet: blurred meanwhile.
                BackgroundMode::Replace => 1.0,
            },
            blur: l.background_blur.clamp(0.0, 1.0),
        }
    }
}

/// How much smaller than the picture a frame is before it has its whole
/// style (corners, border, shadow): it fades in as a frame shrinks from full
/// screen, and every layout's frames are past it, however tall they are.
const STYLE_FROM: f32 = 0.015;

/// Frame style in canvas pixels.
#[derive(Clone, Copy, Default)]
struct StyleGpu {
    radius: f32,
    border: f32,
    border_rgb: [f32; 3],
    shadow: f32,
}

impl StyleGpu {
    fn from(s: &FrameStyle, canvas: (u32, u32)) -> Self {
        let k = if s.for_1080 { FrameStyle::scale(canvas) } else { 1.0 };
        StyleGpu { radius: s.corner_radius.max(0.0) * k, border: s.border_width.max(0.0) * k, border_rgb: rgb01(&s.border_color, 0xffffff), shadow: s.shadow.clamp(0.0, 1.0) }
    }
}

/// A colour LUT on the GPU (a 3D texture), shared by a source's draws.
struct LutGpu {
    path: std::path::PathBuf,
    _tex: wgpu::Texture,
    view: wgpu::TextureView,
    points: f32,
    domain: [f32; 2],
}

/// A source's replacement background, on the GPU.
struct BgGpu {
    path: std::path::PathBuf,
    _tex: wgpu::Texture,
    view: wgpu::TextureView,
    /// Width / height.
    aspect: f32,
}

/// The size a picture for behind a source's people is kept at: at most 1920
/// wide, and no taller than a graphics card can take.
fn bg_size((w, h): (u32, u32)) -> (u32, u32) {
    let (w, h) = if w > 1920 { (1920, (h as u64 * 1920 / w as u64).max(1) as u32) } else { (w, h) };
    super::graphics::fit_within((w, h), 4096)
}

/// A picture for behind a source's people.
fn load_bg(device: &wgpu::Device, queue: &wgpu::Queue, path: &std::path::Path) -> Result<BgGpu> {
    let mut img = image::open(path).with_context(|| format!("can't open {}", path.display()))?.to_rgba8();
    let (w, h) = bg_size(img.dimensions());
    if (w, h) != img.dimensions() {
        img = image::imageops::resize(&img, w, h, image::imageops::FilterType::Triangle);
    }
    let tex = device.create_texture_with_data(
        queue,
        &wgpu::TextureDescriptor {
            label: Some("source background"),
            size: wgpu::Extent3d { width: img.width(), height: img.height(), depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        },
        wgpu::util::TextureDataOrder::LayerMajor,
        img.as_raw(),
    );
    let view = tex.create_view(&Default::default());
    Ok(BgGpu { path: path.to_path_buf(), _tex: tex, view, aspect: img.width() as f32 / img.height().max(1) as f32 })
}

/// A .cube LUT, on the GPU.
fn load_lut(device: &wgpu::Device, queue: &wgpu::Queue, path: &std::path::Path) -> Result<LutGpu> {
    let lut = crate::media::cube::Lut3d::load(path)?;
    let n = lut.size;
    let tex = device.create_texture_with_data(
        queue,
        &wgpu::TextureDescriptor {
            label: Some("lut"),
            size: wgpu::Extent3d { width: n, height: n, depth_or_array_layers: n },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        },
        wgpu::util::TextureDataOrder::LayerMajor,
        bytemuck::cast_slice(&lut.rgba_f16()),
    );
    let view = tex.create_view(&Default::default());
    Ok(LutGpu { path: path.to_path_buf(), _tex: tex, view, points: n as f32, domain: [lut.domain_min[0], lut.domain_max[0]] })
}

/// A file a source's look uses: its colour LUT, or the picture behind its people.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum LookFile {
    Lut,
    Background,
}

type LookKey = (LookFile, std::path::PathBuf);

enum LoadedLook {
    Lut(Arc<LutGpu>),
    Background(Arc<BgGpu>),
}

/// Reads look files on a thread of its own: a big picture or a slow drive
/// would hold up the frames otherwise.
struct LookLoader {
    ask: Option<Sender<LookKey>>,
    thread: Option<std::thread::JoinHandle<()>>,
    loaded: Receiver<(LookKey, Result<LoadedLook>)>,
    /// Asked for, not here yet.
    waiting: HashSet<LookKey>,
    /// Couldn't be used (said once): not tried again until it's chosen again.
    failed: HashSet<LookKey>,
}

impl LookLoader {
    fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Result<LookLoader> {
        let (ask, asked) = unbounded::<LookKey>();
        let (tx, loaded) = unbounded();
        let (device, queue) = (device.clone(), queue.clone());
        // (It ends with the compositor, when nobody can ask any more.)
        let thread = std::thread::Builder::new().name("look files".into()).spawn(move || {
            for key in asked {
                let r = crate::util::guard("Opening the file", || match key.0 {
                    LookFile::Lut => load_lut(&device, &queue, &key.1).map(|l| LoadedLook::Lut(Arc::new(l))),
                    LookFile::Background => load_bg(&device, &queue, &key.1).map(|b| LoadedLook::Background(Arc::new(b))),
                });
                if tx.send((key, r)).is_err() {
                    return;
                }
            }
        })?;
        Ok(LookLoader { ask: Some(ask), thread: Some(thread), loaded, waiting: HashSet::new(), failed: HashSet::new() })
    }

    /// Have `key` read, unless it's on its way or can't be used.
    fn want(&mut self, key: &LookKey) {
        if !self.failed.contains(key) && self.waiting.insert(key.clone()) {
            if let Some(ask) = &self.ask {
                let _ = ask.send(key.clone());
            }
        }
    }
}

impl Drop for LookLoader {
    fn drop(&mut self) {
        self.ask = None;
        // (Not while it's still reading: a drive that has gone could take minutes.)
        if let Some(t) = self.thread.take().filter(|_| self.waiting.is_empty()) {
            let _ = t.join();
        }
    }
}

/// Look files chosen (again) in the settings, for the compositor.
static CHOSEN: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

/// A look file was picked: if it couldn't be used before, it's tried again
/// (it may have been put right since).
pub fn look_file_chosen(path: &std::path::Path) {
    CHOSEN.lock_ok().push(path.to_path_buf());
}

/// The look files `l` uses: its LUT, and the picture behind the people.
fn look_files(l: &SourceLook) -> [Option<LookKey>; 2] {
    let some = |p: &Option<std::path::PathBuf>| p.clone().filter(|p| !p.as_os_str().is_empty());
    let bg = some(&l.background_image).filter(|_| l.remove_background && l.background == BackgroundMode::Replace);
    [some(&l.lut).map(|p| (LookFile::Lut, p)), bg.map(|p| (LookFile::Background, p))]
}

/// Which copy of a source's uniforms a draw uses (a source can appear in
/// several renders of one frame).
const SLOT_A: usize = 0;
const SLOT_B: usize = 1;
const SLOT_PREVIEW: usize = 2;
/// The vertical version.
const SLOT_TALL: usize = 3;

const COPY_ALIGN: u32 = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;

fn align(n: u32) -> u32 {
    n.div_ceil(COPY_ALIGN) * COPY_ALIGN
}

/// Tells `fs_rgba` that a picture's colours are multiplied by its alpha
/// (every graphic's are, see `graphics::multiply`).
const MULTIPLIED: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// Taps per axis to cover a reduction factor, and the footprint in uv.
fn reduction(src: (u32, u32), dst: (u32, u32)) -> (f32, [f32; 2]) {
    let fx = src.0 as f32 / dst.0 as f32;
    let fy = src.1 as f32 / dst.1 as f32;
    let f = fx.max(fy);
    let taps = if f <= 1.25 { 1.0 } else { f.ceil().min(4.0) };
    (taps, [1.0 / dst.0 as f32, 1.0 / dst.1 as f32])
}

/// `reduction` for a whole canvas made exactly 2, 4, 6 or 8 times smaller: a
/// tap where four pixels meet is their average already, so half as many per
/// axis give the very same picture.
fn canvas_reduction(src: (u32, u32), dst: (u32, u32)) -> (f32, [f32; 2]) {
    let (taps, foot) = reduction(src, dst);
    let k = src.0 / dst.0;
    if k % 2 == 0 && k <= 8 && src == (dst.0 * k, dst.1 * k) {
        return ((k / 2) as f32, foot);
    }
    (taps, foot)
}

/// How a source's picture is read where it's drawn smaller than it is.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shrink {
    /// Taps per axis: 1 (full size or bigger) or 2.
    taps: f32,
    /// How much of the output pixel's footprint they spread over.
    spread: f32,
    /// Which of its smaller copies they read (0: the picture itself, 1: half
    /// the size, 2: a quarter...), or how far between two of them.
    copy: f32,
}

/// The most copies a source has, itself included (the last: 1/32 the size).
const MOST_COPIES: u32 = 6;
/// Over how much of the way to the next copy one turns into the other (in
/// doublings), so a frame that glides past there doesn't change in a step.
const COPY_BLEND: f32 = 0.125;

/// The same for a source's picture, `src` pixels of it drawn `dst` pixels
/// big. (Shrunk only a little, the taps start close together, so a frame
/// that glides from full size to small softens smoothly rather than in a step.)
/// Two taps per axis cover up to 2.4 pixels: one blends two pixels across, so
/// they can be a little further apart than one (at two they'd miss every other
/// line). Smaller than that, they read a copy already averaged down to where
/// they cover it, so a small frame costs no more than a big one.
fn shrink(src: [f32; 2], dst: [f32; 2], copies: u32) -> Shrink {
    let f = (src[0] / dst[0].max(1.0)).max(src[1] / dst[1].max(1.0));
    if f <= 1.02 {
        return Shrink { taps: 1.0, spread: 0.0, copy: 0.0 };
    }
    let past = (f / 1.2).log2().max(0.0);
    let on = ((past.fract() - (1.0 - COPY_BLEND)) / COPY_BLEND).max(0.0);
    Shrink { taps: 2.0, spread: ((f - 1.0) / 0.5).min(1.0), copy: (past.floor() + on).min(copies as f32 - 1.0) }
}

/// How many copies a source of this size has, itself included.
fn copies(width: u32, height: u32) -> u32 {
    (width.min(height) / 2).max(2).ilog2().min(MOST_COPIES)
}

/// A render target that can be read back.
struct Target {
    tex: wgpu::Texture,
    view: wgpu::TextureView,
    buf: wgpu::Buffer,
    width: u32,
    height: u32,
    bpp: u32,
    stride: u32,
}

impl Target {
    fn new(dev: &wgpu::Device, label: &str, width: u32, height: u32, format: wgpu::TextureFormat, bpp: u32) -> Target {
        let tex = dev.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let stride = align(width * bpp);
        let buf = dev.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: (stride * height) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let view = tex.create_view(&Default::default());
        Target { tex, view, buf, width, height, bpp, stride }
    }

    fn copy(&self, enc: &mut wgpu::CommandEncoder) {
        enc.copy_texture_to_buffer(
            self.tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &self.buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(self.stride), rows_per_image: Some(self.height) },
            },
            wgpu::Extent3d { width: self.width, height: self.height, depth_or_array_layers: 1 },
        );
    }
}

/// NV12 output (Y + CbCr targets).
struct NvOut {
    y: Target,
    uv: Target,
    y_bind: wgpu::BindGroup,
    uv_bind: wgpu::BindGroup,
}

struct StreamCanvas {
    target: Target,
    /// Draws the program canvas onto it.
    copy: wgpu::BindGroup,
    out: NvOut,
}

struct SourceGpu {
    width: u32,
    height: u32,
    y: wgpu::Texture,
    uv: wgpu::Texture,
    /// Its smaller copies (kept as the textures' mip levels), made only when
    /// it's drawn small, once per picture: what draws each (Y, CbCr).
    copies: Vec<[(wgpu::TextureView, wgpu::BindGroup); 2]>,
    /// How many of them have this picture, and how many this frame needs.
    copied: u32,
    need: u32,
    /// Uniforms per slot (SLOT_A, SLOT_B, SLOT_PREVIEW).
    slots: Vec<(wgpu::Buffer, wgpu::BindGroup)>,
    thumb: Option<(Target, wgpu::Buffer, wgpu::BindGroup)>,
    /// The smaller copies its thumbnail is made from.
    thumb_copies: u32,
    serial: Option<u64>,
    /// Restarting: it shows its last picture until then, or its first new one.
    held_until: Option<Instant>,
    /// The picture its thumbnail was last made from.
    thumb_serial: Option<u64>,
    /// Person mask (background removal): texture and size, and the
    /// capture time of the mask in it.
    mask: Option<(wgpu::Texture, (u32, u32))>,
    mask_pts: Option<Ns>,
    /// Colour LUT, if the source has one.
    lut: Option<Arc<LutGpu>>,
    /// The picture behind the people, if the background is replaced.
    bg: Option<Arc<BgGpu>>,
}

impl SourceGpu {
    /// How the part `uv` of its picture is read in a frame at `px`.
    fn read_at(&self, uv: [f32; 4], px: [f32; 4]) -> Shrink {
        let shown = [(uv[2] - uv[0]).abs() * self.width as f32, (uv[3] - uv[1]).abs() * self.height as f32];
        shrink(shown, [px[2] - px[0], px[3] - px[1]], copies(self.width, self.height))
    }

    /// Some of this frame is drawn from smaller copy `copy` (or between two).
    fn needs(&mut self, copy: f32) {
        self.need = self.need.max(copy.ceil() as u32);
    }
}

struct GraphicGpu {
    _tex: wgpu::Texture,
    size: (u32, u32),
    /// Uniforms for the program and for the preview monitor.
    program: (wgpu::Buffer, wgpu::BindGroup),
    preview: (wgpu::Buffer, wgpu::BindGroup),
    /// For the vertical version, once it's on.
    tall: Option<(wgpu::Buffer, wgpu::BindGroup)>,
    used: bool,
}

/// The vertical version's canvas, its NV12 output and its monitor picture.
struct TallGpu {
    size: (u32, u32),
    canvas: Target,
    out: NvOut,
    preview: (Target, wgpu::BindGroup),
    /// The background picture, cropped to fill it.
    bg: Option<wgpu::BindGroup>,
    /// The replay label.
    label: Option<(wgpu::Buffer, wgpu::BindGroup)>,
    graphics: bool,
}

/// An off-screen whole-scene picture (for wipes, pushes and dips).
struct SceneTex {
    _tex: wgpu::Texture,
    view: wgpu::TextureView,
}

/// The sources a layout draws, bottom first (their uniforms are written).
enum Plan {
    One(Vec<usize>),
    /// Two scenes, blended.
    Two(Vec<usize>, Vec<usize>),
    /// The kept picture, blended with this scene.
    Kept(Vec<usize>),
}

/// How long a source that's restarting shows its last picture, waiting for
/// its first new one (a capture card can take a few seconds to open).
const HOLD: Duration = Duration::from_secs(10);

/// Results of one render.
#[derive(Default)]
pub struct Rendered {
    pub program: Option<VideoFrame>,
    pub stream: Option<VideoFrame>,
    /// RGBA, tightly packed.
    pub preview: Option<(u32, u32, Vec<u8>)>,
    /// The preview bus (next scene), RGBA.
    pub preview_bus: Option<(u32, u32, Vec<u8>)>,
    pub thumbs: Vec<(usize, u32, u32, Vec<u8>)>,
    /// Thumbnails asked for whose picture hasn't changed since the last.
    pub thumbs_same: Vec<usize>,
    /// The vertical version, and its monitor picture (RGBA).
    pub tall: Option<VideoFrame>,
    pub tall_preview: Option<(u32, u32, Vec<u8>)>,
    /// The program without graphics (titles, logos, tickers, captions,
    /// comments, web pages, the replay label).
    pub clean: Option<VideoFrame>,
}

/// What to produce this time.
#[derive(Default)]
pub struct Wants {
    pub program: bool,
    pub stream: Option<(u32, u32)>,
    pub preview: bool,
    pub preview_bus: bool,
    /// Sources whose thumbnails should be refreshed.
    pub thumbs: Vec<usize>,
    /// The vertical version (when it's on), and its monitor picture.
    pub tall: bool,
    pub tall_preview: bool,
    /// The program without graphics, for its own recording.
    pub clean: bool,
}

pub struct Compositor {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pub adapter_name: String,
    canvas: Target,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// 1×1 white (no mask).
    white: wgpu::TextureView,
    /// 1×1×1 (no LUT).
    no_lut: wgpu::TextureView,
    /// Fade to black: how far (0..1), and a black quad to draw it.
    black: f32,
    black_bind: (wgpu::Buffer, wgpu::BindGroup),
    yuv_pipe: wgpu::RenderPipeline,
    rgba_pipe: wgpu::RenderPipeline,
    out_y_pipe: wgpu::RenderPipeline,
    out_uv_pipe: wgpu::RenderPipeline,
    layer_pipe: wgpu::RenderPipeline,
    /// Make a source's smaller copies (Y, CbCr).
    copy_pipes: [wgpu::RenderPipeline; 2],
    trans_pipe: wgpu::RenderPipeline,
    sources: Vec<SourceGpu>,
    looks: Vec<LookGpu>,
    /// The files each source's look uses, and what reads them.
    look_files: Vec<[Option<LookKey>; 2]>,
    loader: LookLoader,
    style: StyleGpu,
    background: [f64; 3],
    bg_image: Option<(wgpu::Texture, wgpu::BindGroup)>,
    program_out: NvOut,
    stream_out: Option<NvOut>,
    /// The stream's own canvas, for graphics only the stream gets
    /// (captions): a copy of the program with those on top.
    stream_canvas: Option<StreamCanvas>,
    /// The program without graphics, and its NV12 output.
    clean: Option<(Target, NvOut)>,
    preview: (Target, wgpu::BindGroup),
    preview_bus: Option<Target>,
    thumb_width: u32,
    graphics: HashMap<(usize, u64), GraphicGpu>,
    /// Off-screen scenes and the uniforms that combine them.
    scene_a: Option<SceneTex>,
    scene_b: Option<SceneTex>,
    trans: Option<(wgpu::Buffer, wgpu::BindGroup)>,
    /// The picture on screen when a transition was cut short by another, and
    /// what mixes it with the scene coming in; and the one kept before it.
    kept: Option<(SceneTex, (wgpu::Buffer, wgpu::BindGroup))>,
    kept_spare: Option<SceneTex>,
    /// The stinger's picture (and its matte), and whether to draw it.
    stinger: Option<SourceGpu>,
    stinger_pipe: wgpu::RenderPipeline,
    stinger_draw: bool,
    /// An instant replay over the program (and its "REPLAY" label).
    replay: Option<SourceGpu>,
    replay_draw: bool,
    replay_label: Option<(wgpu::Texture, (wgpu::Buffer, wgpu::BindGroup))>,
    replay_label_on: bool,
    /// The vertical version, when it's on, and what's in it this time.
    tall: Option<TallGpu>,
    tall_frames: Vec<TallFrame>,
    /// The background picture (kept to crop it for the vertical version).
    bg_view: Option<(wgpu::TextureView, (u32, u32))>,
}

/// Tests that open the GPU take turns: Windows' software GPU on the test
/// machines (WARP) can crash when several devices are made and used at once.
#[cfg(test)]
pub(crate) fn test_gpu_turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock().unwrap_or_else(|e| e.into_inner())
}

/// The GPU interfaces to start: just the system's own (Metal on macOS,
/// DirectX 12 on Windows) when it has a real GPU there, otherwise all of
/// them, so an unusual Windows PC still starts. (Starting every interface
/// loads and probes Vulkan and OpenGL too.) `WGPU_BACKEND` still decides
/// when it's set.
pub fn gpu_backends() -> wgpu::Backends {
    static CHOSEN: OnceLock<wgpu::Backends> = OnceLock::new();
    *CHOSEN.get_or_init(|| {
        if let Some(b) = wgpu::Backends::from_env() {
            return b;
        }
        let native = if cfg!(target_os = "macos") {
            wgpu::Backends::METAL
        } else if cfg!(windows) {
            wgpu::Backends::DX12
        } else {
            return wgpu::Backends::all();
        };
        let mut d = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
        d.backends = native;
        let instance = wgpu::Instance::new(d);
        let adapters = pollster::block_on(instance.enumerate_adapters(native));
        if adapters.iter().any(|a| a.get_info().device_type != wgpu::DeviceType::Cpu) {
            native
        } else {
            wgpu::Backends::all()
        }
    })
}

/// Create a GPU device for compositing.
pub fn create_device() -> Result<(wgpu::Device, wgpu::Queue, String)> {
    let request = |backends: wgpu::Backends| {
        let mut d = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
        d.backends = backends;
        let instance = wgpu::Instance::new(d);
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
            ..Default::default()
        }))
    };
    let backends = gpu_backends();
    let adapter = match request(backends) {
        Ok(a) => Ok(a),
        // (Anything else there is, rather than not starting.)
        Err(_) if backends != wgpu::Backends::all() && wgpu::Backends::from_env().is_none() => request(wgpu::Backends::all()),
        Err(e) => Err(e),
    }
    .map_err(|e| anyhow!("there's no graphics card Cutaway can use: {e}"))?;
    let info = adapter.get_info();
    let name = format!("{} ({:?})", info.name, info.backend);
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("cutaway compositor"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::downlevel_defaults().using_resolution(adapter.limits()),
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .context("opening the graphics card")?;
    // A GPU error while running is logged rather than ending the app.
    device.on_uncaptured_error(Arc::new(|e| eprintln!("GPU error: {e}")));
    Ok((device, queue, name))
}

pub struct CompositorSettings {
    pub canvas: (u32, u32),
    pub background_rgb: [u8; 3],
    pub background_image: Option<image::RgbaImage>,
    pub preview_width: u32,
    pub thumb_width: u32,
}

impl Compositor {
    pub fn new(s: &CompositorSettings) -> Result<Compositor> {
        let (device, queue, adapter_name) = create_device()?;
        // Anything the GPU rejects while setting up becomes an error here.
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let c = Self::build(s, device, queue, adapter_name)?;
        if let Some(e) = pollster::block_on(scope.pop()) {
            bail!("the graphics card couldn't be set up: {e}");
        }
        Ok(c)
    }

    fn build(s: &CompositorSettings, device: wgpu::Device, queue: wgpu::Queue, adapter_name: String) -> Result<Compositor> {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("compositor"),
            source: wgpu::ShaderSource::Wgsl(include_str!("compositor.wgsl").into()),
        });
        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("quad"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                tex_entry(2),
                tex_entry(3),
                tex_entry(4),
                tex_entry(6),
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D3,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("quad"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipe = |fs: &str, format: wgpu::TextureFormat, blend: Option<wgpu::BlendState>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(fs),
                layout: Some(&pl),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let rgba = wgpu::TextureFormat::Rgba8Unorm;
        // Colour blends over; alpha accumulates so the canvas stays opaque.
        let blend = Some(wgpu::BlendState {
            color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::SrcAlpha, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add },
            alpha: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add },
        });
        let yuv_pipe = pipe("fs_yuv", rgba, blend);
        let rgba_pipe = pipe("fs_rgba", rgba, blend);
        let layer_pipe = pipe("fs_layer", rgba, blend);
        let trans_pipe = pipe("fs_trans", rgba, None);
        let stinger_pipe = pipe("fs_stinger", rgba, blend);
        let out_y_pipe = pipe("fs_out_y", wgpu::TextureFormat::R8Unorm, None);
        let out_uv_pipe = pipe("fs_out_uv", wgpu::TextureFormat::Rg8Unorm, None);
        let copy_pipes = [pipe("fs_copy", wgpu::TextureFormat::R8Unorm, None), pipe("fs_copy", wgpu::TextureFormat::Rg8Unorm, None)];
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("linear"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });

        let (cw, ch) = s.canvas;
        let canvas = Target::new(&device, "canvas", cw, ch, rgba, 4);
        let white = device
            .create_texture_with_data(
                &queue,
                &wgpu::TextureDescriptor {
                    label: Some("white"),
                    size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::R8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &[255],
            )
            .create_view(&Default::default());
        let no_lut = Self::tiny_3d(&device, &queue);
        let black_tex = device.create_texture_with_data(
            &queue,
            &wgpu::TextureDescriptor {
                label: Some("black"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: rgba,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            &[0, 0, 0, 255],
        );
        let black_view = black_tex.create_view(&Default::default());
        let black_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("black"),
            contents: bytemuck::bytes_of(&Quad::full(0.0, 1.0, [0.0, 0.0])),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let black_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("black"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: black_buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&black_view) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&black_view) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&white) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&no_lut) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(&white) },
            ],
        });
        let loader = LookLoader::new(&device, &queue)?;
        let mut c = Compositor {
            program_out: NvOut::placeholder(&device),
            preview: (Target::new(&device, "preview", 2, 2, rgba, 4), Self::dummy_bind(&device, &queue, &layout, &sampler)),
            black: 0.0,
            black_bind: (black_buf, black_group),
            no_lut,
            white,
            device,
            queue,
            adapter_name,
            canvas,
            layout,
            sampler,
            yuv_pipe,
            rgba_pipe,
            out_y_pipe,
            out_uv_pipe,
            layer_pipe,
            copy_pipes,
            trans_pipe,
            sources: Vec::new(),
            looks: Vec::new(),
            look_files: Vec::new(),
            loader,
            style: StyleGpu::default(),
            preview_bus: None,
            graphics: HashMap::new(),
            scene_a: None,
            scene_b: None,
            trans: None,
            kept: None,
            kept_spare: None,
            stinger: None,
            stinger_pipe,
            stinger_draw: false,
            replay: None,
            replay_draw: false,
            replay_label: None,
            replay_label_on: false,
            tall: None,
            tall_frames: Vec::new(),
            bg_view: None,
            background: [s.background_rgb[0] as f64 / 255.0, s.background_rgb[1] as f64 / 255.0, s.background_rgb[2] as f64 / 255.0],
            bg_image: None,
            stream_out: None,
            stream_canvas: None,
            clean: None,
            thumb_width: s.thumb_width.max(32),
        };
        c.program_out = c.nv_out(cw, ch);
        c.set_preview_width(s.preview_width);
        if let Some(img) = &s.background_image {
            let tex = c.device.create_texture_with_data(
                &c.queue,
                &wgpu::TextureDescriptor {
                    label: Some("background"),
                    size: wgpu::Extent3d { width: img.width(), height: img.height(), depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: rgba,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                img.as_raw(),
            );
            let view = tex.create_view(&Default::default());
            let (taps, foot) = reduction((img.width(), img.height()), (cw, ch));
            let bind = c.bind(Quad::full(1.0, taps, foot), &view, &view).1;
            c.bg_image = Some((tex, bind));
            c.bg_view = Some((view, (img.width(), img.height())));
        }
        Ok(c)
    }

    /// A 1×1×1 3D texture (where a draw has no LUT).
    fn tiny_3d(dev: &wgpu::Device, queue: &wgpu::Queue) -> wgpu::TextureView {
        dev.create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: Some("no lut"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D3,
                format: wgpu::TextureFormat::Rgba16Float,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            bytemuck::cast_slice(&[0u16; 4]),
        )
        .create_view(&Default::default())
    }

    fn dummy_bind(dev: &wgpu::Device, queue: &wgpu::Queue, layout: &wgpu::BindGroupLayout, sampler: &wgpu::Sampler) -> wgpu::BindGroup {
        let tex = dev.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let buf = dev.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::bytes_of(&Quad::full(1.0, 1.0, [0.0, 0.0])),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        dev.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&Self::tiny_3d(dev, queue)) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(&view) },
            ],
        })
    }

    fn bind(&self, quad: Quad, a: &wgpu::TextureView, b: &wgpu::TextureView) -> (wgpu::Buffer, wgpu::BindGroup) {
        self.bind_mask(quad, a, b, &self.white, &self.no_lut, &self.white)
    }

    /// Uniforms and textures for one draw, with a mask, a LUT and a
    /// picture for behind the people.
    fn bind_mask(&self, quad: Quad, a: &wgpu::TextureView, b: &wgpu::TextureView, mask: &wgpu::TextureView, lut: &wgpu::TextureView, bg: &wgpu::TextureView) -> (wgpu::Buffer, wgpu::BindGroup) {
        let buf = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::bytes_of(&quad),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(a) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(b) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(mask) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(lut) },
                wgpu::BindGroupEntry { binding: 6, resource: wgpu::BindingResource::TextureView(bg) },
            ],
        });
        (buf, bind)
    }

    /// A source's uniform slots (program A/B, preview, vertical), with its
    /// mask, LUT and background picture (if any).
    fn source_slots(&self, y: &wgpu::Texture, uv: &wgpu::Texture, mask: Option<&wgpu::Texture>, lut: Option<&LutGpu>, bg: Option<&BgGpu>) -> Vec<(wgpu::Buffer, wgpu::BindGroup)> {
        let (yv, uvv) = (y.create_view(&Default::default()), uv.create_view(&Default::default()));
        let mv = mask.map(|m| m.create_view(&Default::default()));
        let mask_view = mv.as_ref().unwrap_or(&self.white);
        let lut_view = lut.map(|l| &l.view).unwrap_or(&self.no_lut);
        let bg_view = bg.map(|b| &b.view).unwrap_or(&self.white);
        (0..4).map(|_| self.bind_mask(Quad::full(0.0, 1.0, [0.0, 0.0]), &yv, &uvv, mask_view, lut_view, bg_view)).collect()
    }

    /// Fade to black: 0 = the program, 1 = black.
    pub fn set_black(&mut self, amount: f32) {
        let a = amount.clamp(0.0, 1.0);
        if (a - self.black).abs() > 1e-4 || (a == 0.0) != (self.black == 0.0) {
            self.black = a;
            self.queue.write_buffer(&self.black_bind.0, 0, bytemuck::bytes_of(&Quad::full(a, 1.0, [0.0, 0.0])));
        }
    }

    fn nv_out(&self, w: u32, h: u32) -> NvOut {
        self.nv_out_from(&self.canvas.view, w, h)
    }

    /// NV12 output of size w×h from a canvas-sized picture.
    fn nv_out_from(&self, view: &wgpu::TextureView, w: u32, h: u32) -> NvOut {
        self.nv_out_sized(view, (self.canvas.width, self.canvas.height), w, h)
    }

    /// NV12 output of size w×h from a picture of size `canvas`.
    fn nv_out_sized(&self, view: &wgpu::TextureView, canvas: (u32, u32), w: u32, h: u32) -> NvOut {
        let y = Target::new(&self.device, "out y", w, h, wgpu::TextureFormat::R8Unorm, 1);
        let uv = Target::new(&self.device, "out uv", w / 2, h / 2, wgpu::TextureFormat::Rg8Unorm, 2);
        let (ty, fy) = canvas_reduction(canvas, (w, h));
        let (tc, fc) = canvas_reduction(canvas, (w / 2, h / 2));
        let y_bind = self.bind(Quad::full(1.0, ty, fy), view, view).1;
        let uv_bind = self.bind(Quad::full(1.0, tc, fc), view, view).1;
        NvOut { y, uv, y_bind, uv_bind }
    }

    /// Turn the vertical version on (at `size`, with or without the
    /// program's graphics) or off.
    pub fn set_tall(&mut self, size: Option<(u32, u32)>, graphics: bool) {
        let size = size.map(|(w, h)| (w.max(16) & !1, h.max(16) & !1));
        if self.tall.as_ref().map(|t| t.size) == size {
            if let Some(t) = &mut self.tall {
                t.graphics = graphics;
            }
            return;
        }
        for g in self.graphics.values_mut() {
            g.tall = None;
        }
        let Some((w, h)) = size else {
            self.tall = None;
            return;
        };
        let canvas = Target::new(&self.device, "tall canvas", w, h, wgpu::TextureFormat::Rgba8Unorm, 4);
        let out = self.nv_out_sized(&canvas.view, (w, h), w, h);
        // Its monitor: as tall as the program's.
        let ph = self.preview.0.height.max(2);
        let pw = ((ph as u64 * w as u64 / h as u64) as u32).max(2) & !1;
        let pt = Target::new(&self.device, "tall preview", pw, ph, wgpu::TextureFormat::Rgba8Unorm, 4);
        let (taps, foot) = canvas_reduction((w, h), (pw, ph));
        let pbind = self.bind(Quad::full(1.0, taps, foot), &canvas.view, &canvas.view).1;
        let bg = self.bg_view.as_ref().map(|(view, (iw, ih))| {
            let c = vertical::crop(*iw as f32 / *ih as f32, w as f32 / h as f32, [0.5, 0.5], 1.0);
            let (taps, foot) = reduction(((*iw as f32 * (c[2] - c[0])) as u32, (*ih as f32 * (c[3] - c[1])) as u32), (w, h));
            self.bind(Quad { uv: c, ..Quad::full(1.0, taps, foot) }, view, view).1
        });
        self.tall = Some(TallGpu { size: (w, h), canvas, out, preview: (pt, pbind), bg, label: None, graphics });
    }

    /// What the vertical version shows this time.
    pub fn set_tall_frames(&mut self, frames: Vec<TallFrame>) {
        self.tall_frames = frames;
    }

    pub fn canvas_size(&self) -> (u32, u32) {
        (self.canvas.width, self.canvas.height)
    }

    /// Register a source (index = order of calls).
    pub fn add_source(&mut self, width: u32, height: u32) -> usize {
        let s = self.make_source(width, height, None, None);
        self.sources.push(s);
        self.sources.len() - 1
    }

    /// Sources added, removed or moved while running: `from[new] = Some(old)`
    /// keeps a source's textures (and its picture until the next frame
    /// arrives); new ones start empty at `sizes[new]`, except those that are
    /// a source restarting (`restarting[new] = Some(old)`): they show its
    /// last picture meanwhile, for a while (counted from the first restart,
    /// if it's restarted again before it's back). Looks follow with `set_looks`.
    pub fn set_lineup(&mut self, from: &[Option<usize>], restarting: &[Option<usize>], sizes: &[(u32, u32)]) {
        let mut old: Vec<Option<SourceGpu>> = std::mem::take(&mut self.sources).into_iter().map(Some).collect();
        let mut fresh = Vec::with_capacity(from.len());
        for (i, f) in from.iter().enumerate() {
            let last = f.or(restarting.get(i).copied().flatten());
            match last.and_then(|j| old.get_mut(j)).and_then(Option::take) {
                Some(s) if f.is_some() => fresh.push(s),
                Some(s) if s.serial.is_some() => fresh.push(SourceGpu { held_until: s.held_until.or(Some(Instant::now() + HOLD)), ..s }),
                _ => {
                    let (w, h) = sizes.get(i).copied().unwrap_or((1920, 1080));
                    fresh.push(self.make_source(w, h, None, None));
                }
            }
        }
        self.sources = fresh;
        self.looks.truncate(self.sources.len());
    }

    fn make_source(&self, width: u32, height: u32, lut: Option<Arc<LutGpu>>, bg: Option<Arc<BgGpu>>) -> SourceGpu {
        let (width, height) = (width.max(2) & !1, height.max(2) & !1);
        let mk = |label: &str, w: u32, h: u32, format| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: copies(width, height),
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
        };
        let y = mk("src y", width, height, wgpu::TextureFormat::R8Unorm);
        let uv = mk("src uv", width / 2, height / 2, wgpu::TextureFormat::Rg8Unorm);
        let (yv, uvv) = (y.create_view(&Default::default()), uv.create_view(&Default::default()));
        let slots = self.source_slots(&y, &uv, None, lut.as_deref(), bg.as_deref());
        let tw = self.thumb_width.min(width) & !1;
        let th = ((tw as u64 * height as u64 / width as u64) as u32).max(2) & !1;
        let thumb = Target::new(&self.device, "thumb", tw, th, wgpu::TextureFormat::Rgba8Unorm, 4);
        let s = shrink([width as f32, height as f32], [tw as f32, th as f32], copies(width, height));
        let q = Quad { style2: [0.0, 0.0, 0.0, s.copy], ..Quad::full(1.0, s.taps, [s.spread / tw as f32, s.spread / th as f32]) };
        let (tbuf, tbind) = self.bind(q, &yv, &uvv);
        SourceGpu { width, height, y, uv, copies: Vec::new(), copied: 0, need: 0, slots, thumb: Some((thumb, tbuf, tbind)), thumb_copies: s.copy.ceil() as u32, serial: None, held_until: None, thumb_serial: None, mask: None, mask_pts: None, lut, bg }
    }

    /// A person mask for source `index` (from a picture captured at `pts`):
    /// where it's 0 the background shows through. Skipped if already there.
    pub fn upload_mask(&mut self, index: usize, pts: Ns, mask: &crate::platform::vision::Mask) {
        let Some(s) = self.sources.get(index) else { return };
        if s.mask_pts == Some(pts) || mask.width == 0 || mask.height == 0 || mask.data.len() < (mask.width * mask.height) as usize {
            return;
        }
        let size = (mask.width, mask.height);
        if s.mask.as_ref().map(|m| m.1) != Some(size) {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("mask"),
                size: wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let slots = self.source_slots(&s.y, &s.uv, Some(&tex), s.lut.as_deref(), s.bg.as_deref());
            let s = &mut self.sources[index];
            s.slots = slots;
            s.mask = Some((tex, size));
        }
        let s = &mut self.sources[index];
        s.mask_pts = Some(pts);
        let tex = &s.mask.as_ref().unwrap().0;
        self.queue.write_texture(
            tex.as_image_copy(),
            &mask.data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size.0), rows_per_image: Some(size.1) },
            wgpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        );
    }

    /// Stop using source `index`'s mask (whole picture shown).
    pub fn clear_mask(&mut self, index: usize) {
        if let Some(s) = self.sources.get_mut(index) {
            s.mask_pts = None;
        }
    }

    /// Crop, mirror, colour and key for each source; corners, border and
    /// shadow for frames that don't fill the screen.
    /// A LUT or picture it hasn't yet is read in the background: until it's
    /// here (`take_loaded`), the source keeps the one it had.
    pub fn set_looks(&mut self, looks: &[SourceLook], style: &FrameStyle) {
        self.looks = looks.iter().map(LookGpu::from).collect();
        self.style = StyleGpu::from(style, (self.canvas.width, self.canvas.height));
        self.look_files = looks.iter().map(look_files).collect();
        let used = |k: &LookKey| self.look_files.iter().flatten().flatten().any(|u| u == k);
        self.loader.failed.retain(used);
        for i in 0..self.sources.len() {
            self.fit_looks(i);
        }
    }

    /// Source `i`'s LUT and background picture as its look has them: taken
    /// away, shared with a source that has them, or sent for.
    fn fit_looks(&mut self, i: usize) {
        let [lut, bg] = self.look_files.get(i).cloned().unwrap_or_default();
        let s = &self.sources[i];
        let has_lut = s.lut.as_ref().map(|g| &g.path) == lut.as_ref().map(|k| &k.1);
        let has_bg = s.bg.as_ref().map(|g| &g.path) == bg.as_ref().map(|k| &k.1);
        if has_lut && has_bg {
            return;
        }
        let (mut new_lut, mut new_bg) = (s.lut.clone(), s.bg.clone());
        if !has_lut {
            match &lut {
                Some(k) if !self.loader.failed.contains(k) => match self.sources.iter().filter_map(|s| s.lut.as_ref()).find(|g| g.path == k.1) {
                    Some(g) => new_lut = Some(g.clone()),
                    None => self.loader.want(k),
                },
                _ => new_lut = None,
            }
        }
        if !has_bg {
            match &bg {
                Some(k) if !self.loader.failed.contains(k) => match self.sources.iter().filter_map(|s| s.bg.as_ref()).find(|g| g.path == k.1) {
                    Some(g) => new_bg = Some(g.clone()),
                    None => self.loader.want(k),
                },
                _ => new_bg = None,
            }
        }
        self.put_looks(i, new_lut, new_bg);
    }

    /// Give source `i` this LUT and background picture.
    fn put_looks(&mut self, i: usize, lut: Option<Arc<LutGpu>>, bg: Option<Arc<BgGpu>>) {
        let s = &self.sources[i];
        let same = |a: Option<*const ()>, b: Option<*const ()>| a == b;
        let at = |l: &Option<Arc<LutGpu>>| l.as_ref().map(|a| Arc::as_ptr(a) as *const ());
        let bg_at = |b: &Option<Arc<BgGpu>>| b.as_ref().map(|a| Arc::as_ptr(a) as *const ());
        if same(at(&s.lut), at(&lut)) && same(bg_at(&s.bg), bg_at(&bg)) {
            return;
        }
        let slots = self.source_slots(&s.y, &s.uv, s.mask.as_ref().map(|m| &m.0), lut.as_deref(), bg.as_deref());
        let s = &mut self.sources[i];
        s.slots = slots;
        s.lut = lut;
        s.bg = bg;
    }

    /// LUTs and background pictures that have been read since last time go
    /// to their sources. Returns the ones that couldn't be: (source, why).
    pub fn take_loaded(&mut self) -> Vec<(usize, String)> {
        let mut problems = Vec::new();
        while let Ok((key, r)) = self.loader.loaded.try_recv() {
            self.loader.waiting.remove(&key);
            let kind = key.0 as usize;
            let mine: Vec<usize> = (0..self.sources.len()).filter(|&i| self.look_files.get(i).is_some_and(|f| f[kind].as_ref() == Some(&key))).collect();
            match r {
                Ok(l) => {
                    for i in mine {
                        let (lut, bg) = (self.sources[i].lut.clone(), self.sources[i].bg.clone());
                        match &l {
                            LoadedLook::Lut(g) => self.put_looks(i, Some(g.clone()), bg),
                            LoadedLook::Background(g) => self.put_looks(i, lut, Some(g.clone())),
                        }
                    }
                }
                Err(e) => {
                    self.loader.failed.insert(key.clone());
                    for i in mine {
                        problems.push((i, match key.0 {
                            LookFile::Lut => format!("the LUT wasn't used: {e:#}"),
                            LookFile::Background => format!("the background picture couldn't be used, so the background is blurred instead: {e:#}"),
                        }));
                        self.fit_looks(i);
                    }
                }
            }
        }
        // (Checked rather than waited for: the settings may be adding to it.)
        let chosen = CHOSEN.try_lock().map(|mut c| std::mem::take(&mut *c)).unwrap_or_default();
        if !chosen.is_empty() {
            self.loader.failed.retain(|k| !chosen.contains(&k.1));
            for i in 0..self.sources.len() {
                self.fit_looks(i);
            }
        }
        problems
    }

    /// Wait (up to `most`) for the files the looks need: before the first
    /// picture, when there's nothing on air to hold up. Returns what
    /// `take_loaded` does.
    pub fn wait_for_looks(&mut self, most: Duration) -> Vec<(usize, String)> {
        let until = Instant::now() + most;
        let mut problems = self.take_loaded();
        while !self.loader.waiting.is_empty() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
            problems.extend(self.take_loaded());
        }
        problems
    }

    /// Size of the program monitor picture (bigger when a full-screen
    /// output is open).
    pub fn set_preview_width(&mut self, width: u32) {
        let (cw, ch) = (self.canvas.width, self.canvas.height);
        let pw = (width.clamp(64, cw)) & !1;
        if self.preview.0.width == pw {
            return;
        }
        let ph = ((pw as u64 * ch as u64 / cw as u64) as u32).max(2) & !1;
        let preview = Target::new(&self.device, "preview", pw, ph, wgpu::TextureFormat::Rgba8Unorm, 4);
        let (taps, foot) = canvas_reduction((cw, ch), (pw, ph));
        let bind = self.bind(Quad::full(1.0, taps, foot), &self.canvas.view, &self.canvas.view).1;
        self.preview = (preview, bind);
        self.preview_bus = None;
        // The vertical monitor stays as tall as this one.
        if let Some(t) = self.tall.take() {
            self.set_tall(Some(t.size), t.graphics);
        }
    }

    pub fn preview_width(&self) -> u32 {
        self.preview.0.width
    }

    /// What goes behind source `i`'s people in a frame at `px`: the mode,
    /// the blur's radius (a fraction of the picture's width), and how much
    /// of the replacement picture shows (it fills the frame, cropped).
    fn bg_uniform(&self, i: usize, look: &LookGpu, px: [f32; 4]) -> [f32; 4] {
        let mut mode = look.bg_mode;
        let mut scale = [1.0, 1.0];
        if mode > 1.5 {
            match &self.sources[i].bg {
                Some(b) => {
                    let frame = (px[2] - px[0]).max(1.0) / (px[3] - px[1]).max(1.0);
                    scale = if frame > b.aspect { [1.0, b.aspect / frame] } else { [frame / b.aspect, 1.0] };
                }
                // Not loaded (yet, or it failed): blurred meanwhile.
                None => mode = 1.0,
            }
        }
        [mode, 0.004 + 0.036 * look.blur, scale[0], scale[1]]
    }

    /// Uniforms for source `i` drawn at `st` on a target of `target` pixels
    /// (the canvas, or the smaller preview).
    fn layer_quad(&self, i: usize, st: &PadState, target: (u32, u32)) -> Quad {
        let (cw, ch) = (self.canvas.width as f32, self.canvas.height as f32);
        let k = target.0 as f32 / cw;
        let (tw, th) = (target.0 as f32, target.1 as f32);
        let look = self.looks.get(i).copied().unwrap_or_default();
        let px = [st.x as f32 * k, st.y as f32 * k, (st.x + st.w) as f32 * k, (st.y + st.h) as f32 * k];
        // Style fades in as a frame shrinks from full screen.
        let gap = 1.0 - (st.w as f32 / cw).max(st.h as f32 / ch);
        let amount = (gap / STYLE_FROM).clamp(0.0, 1.0);
        let s = self.style;
        let shadow_off = [0.004 * cw * k, 0.006 * cw * k];
        let blur = 0.012 * cw * k;
        let margin = if s.shadow > 0.0 && amount > 0.0 { shadow_off[0].max(shadow_off[1]) + blur * 1.5 } else { 0.0 } + 1.0;
        let to_clip = |x: f32, y: f32| [x / tw * 2.0 - 1.0, 1.0 - y / th * 2.0];
        let a = to_clip(px[0] - margin, px[1] - margin);
        let b = to_clip(px[2] + margin, px[3] + margin);
        // The part of the (already cropped) picture this frame shows.
        let (lu, c) = (look.uv, st.crop);
        let uv = [lu[0] + (lu[2] - lu[0]) * c[0], lu[1] + (lu[3] - lu[1]) * c[1], lu[0] + (lu[2] - lu[0]) * c[2], lu[1] + (lu[3] - lu[1]) * c[3]];
        let read = self.sources[i].read_at(uv, px);
        Quad {
            rect: [a[0], a[1], b[0], b[1]],
            uv,
            params: [st.alpha as f32, read.taps, read.spread, read.spread],
            px,
            style: [s.radius * k, s.border * k, s.shadow, amount],
            style2: [shadow_off[0], shadow_off[1], blur, read.copy],
            border: [s.border_rgb[0], s.border_rgb[1], s.border_rgb[2], 0.0],
            color: look.color,
            key: look.key,
            // Background removal once there's a mask.
            key2: [look.key2[0], look.key2[1], if look.key2[2] > 0.5 && self.sources[i].mask_pts.is_some() { 1.0 } else { 0.0 }, look.key2[3]],
            keyrgb: look.keyrgb,
            lut: match &self.sources[i].lut {
                Some(l) if look.lut_strength > 0.0 => [look.lut_strength, l.domain[0], l.domain[1], l.points],
                _ => [0.0; 4],
            },
            bg: self.bg_uniform(i, &look, px),
            ..Default::default()
        }
    }

    /// Uniforms for source `f.source` filling its frame in the vertical
    /// version (cropped to its framing), with the frames' style.
    fn tall_quad(&self, f: &TallFrame, size: (u32, u32)) -> Quad {
        let i = f.source;
        let (tw, th) = (size.0 as f32, size.1 as f32);
        let look = self.looks.get(i).copied().unwrap_or_default();
        let src = &self.sources[i];
        let px = [f.rect[0] * tw, f.rect[1] * th, (f.rect[0] + f.rect[2]) * tw, (f.rect[1] + f.rect[3]) * th];
        let (fw, fh) = ((px[2] - px[0]).max(1.0), (px[3] - px[1]).max(1.0));
        let lu = look.uv;
        let shown = ((lu[2] - lu[0]).abs() * src.width as f32) / ((lu[3] - lu[1]).abs() * src.height as f32).max(1.0);
        let c = vertical::crop(shown, fw / fh, f.focus, f.zoom);
        let uv = [lu[0] + (lu[2] - lu[0]) * c[0], lu[1] + (lu[3] - lu[1]) * c[1], lu[0] + (lu[2] - lu[0]) * c[2], lu[1] + (lu[3] - lu[1]) * c[3]];
        // Corners, border and shadow on frames that don't fill it (in the
        // program's sizes, scaled to this picture's width).
        let k = tw / self.canvas.width as f32;
        let gap = 1.0 - f.rect[2].max(f.rect[3]);
        let amount = if f.rect[2] >= 0.999 || f.rect[3] >= 0.999 { 0.0 } else { (gap / STYLE_FROM).clamp(0.0, 1.0) };
        // No round corners where frames sit edge to edge with each other and
        // the picture's side: what's behind would show between them.
        let [x, y, w, h] = f.rect;
        let clear = x.min(y).min(1.0 - x - w).min(1.0 - y - h);
        let rounded = (clear / STYLE_FROM).clamp(0.0, 1.0);
        let st = self.style;
        let cw = self.canvas.width as f32;
        let shadow_off = [0.004 * cw * k, 0.006 * cw * k];
        let blur = 0.012 * cw * k;
        let margin = if st.shadow > 0.0 && amount > 0.0 { shadow_off[0].max(shadow_off[1]) + blur * 1.5 } else { 0.0 } + 1.0;
        let to_clip = |x: f32, y: f32| [x / tw * 2.0 - 1.0, 1.0 - y / th * 2.0];
        let a = to_clip(px[0] - margin, px[1] - margin);
        let b = to_clip(px[2] + margin, px[3] + margin);
        let read = src.read_at(uv, px);
        Quad {
            rect: [a[0], a[1], b[0], b[1]],
            uv,
            params: [f.alpha, read.taps, read.spread, read.spread],
            px,
            style: [st.radius * k * rounded, st.border * k, st.shadow, amount],
            style2: [shadow_off[0], shadow_off[1], blur, read.copy],
            border: [st.border_rgb[0], st.border_rgb[1], st.border_rgb[2], 0.0],
            color: look.color,
            key: look.key,
            key2: [look.key2[0], look.key2[1], if look.key2[2] > 0.5 && src.mask_pts.is_some() { 1.0 } else { 0.0 }, look.key2[3]],
            keyrgb: look.keyrgb,
            lut: match &src.lut {
                Some(l) if look.lut_strength > 0.0 => [look.lut_strength, l.domain[0], l.domain[1], l.points],
                _ => [0.0; 4],
            },
            bg: self.bg_uniform(i, &look, px),
            ..Default::default()
        }
    }

    /// Sources to draw for a layout, bottom first, with their uniforms written to `slot`.
    fn prepare_layers(&mut self, states: &[PadState], slot: usize, target: (u32, u32)) -> Vec<usize> {
        let mut order: Vec<usize> = (0..states.len().min(self.sources.len()))
            .filter(|&i| states[i].alpha > 0.001 && self.sources[i].serial.is_some())
            .collect();
        order.sort_by_key(|&i| states[i].zorder);
        for &i in &order {
            let q = self.layer_quad(i, &states[i], target);
            self.sources[i].needs(q.style2[3]);
            self.queue.write_buffer(&self.sources[i].slots[slot].0, 0, bytemuck::bytes_of(&q));
        }
        order
    }

    /// Make the smaller copies this frame needs of its pictures (unless they
    /// were made for an earlier frame): each half the size of the one before.
    fn make_copies(&mut self, enc: &mut wgpu::CommandEncoder) {
        for i in 0..self.sources.len() {
            let need = std::mem::take(&mut self.sources[i].need);
            if need <= self.sources[i].copied {
                continue;
            }
            if self.sources[i].copies.is_empty() {
                let s = &self.sources[i];
                let level = |t: &wgpu::Texture, k| t.create_view(&wgpu::TextureViewDescriptor { base_mip_level: k, mip_level_count: Some(1), ..Default::default() });
                let one = |t: &wgpu::Texture, k| {
                    let from = level(t, k - 1);
                    (level(t, k), self.bind(Quad::full(1.0, 1.0, [0.0, 0.0]), &from, &from).1)
                };
                let all = (1..copies(s.width, s.height)).map(|k| [one(&s.y, k), one(&s.uv, k)]).collect();
                self.sources[i].copies = all;
            }
            let s = &self.sources[i];
            for planes in &s.copies[s.copied as usize..need as usize] {
                for ((view, bind), pipe) in planes.iter().zip(&self.copy_pipes) {
                    let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("smaller copy"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment { view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store } })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    rp.set_pipeline(pipe);
                    rp.set_bind_group(0, bind, &[]);
                    rp.draw(0..4, 0..1);
                }
            }
            self.sources[i].copied = need;
        }
    }

    fn scene_tex(&self, label: &str) -> SceneTex {
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: self.canvas.width, height: self.canvas.height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        SceneTex { _tex: tex, view }
    }

    /// Upload graphics that are new or changed; forget ones no longer shown.
    fn prepare_graphics(&mut self, layers: &[GraphicLayer]) {
        for g in self.graphics.values_mut() {
            g.used = false;
        }
        for l in layers {
            if !self.graphics.contains_key(&l.key) {
                let img = &l.image;
                let tex = self.device.create_texture_with_data(
                    &self.queue,
                    &wgpu::TextureDescriptor {
                        label: Some("graphic"),
                        size: wgpu::Extent3d { width: img.width(), height: img.height(), depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                    },
                    wgpu::util::TextureDataOrder::LayerMajor,
                    img.as_raw(),
                );
                let view = tex.create_view(&Default::default());
                let program = self.bind(Quad::full(0.0, 1.0, [0.0, 0.0]), &view, &view);
                let preview = self.bind(Quad::full(0.0, 1.0, [0.0, 0.0]), &view, &view);
                self.graphics.insert(l.key, GraphicGpu { _tex: tex, size: (img.width(), img.height()), program, preview, tall: None, used: false });
            }
            if self.tall.is_some() && self.graphics[&l.key].tall.is_none() {
                let view = self.graphics[&l.key]._tex.create_view(&Default::default());
                let b = self.bind(Quad::full(0.0, 1.0, [0.0, 0.0]), &view, &view);
                self.graphics.get_mut(&l.key).unwrap().tall = Some(b);
            }
            let black = self.black;
            let g = self.graphics.get_mut(&l.key).unwrap();
            g.used = true;
            let [x, y, w, h] = l.rect;
            // Stream-only graphics (captions) go over the program after it's
            // faded, so they fade with it.
            let alpha = if l.stream_only { l.alpha * (1.0 - black) } else { l.alpha };
            for (buf, target_w) in [(&g.program.0, self.canvas.width), (&g.preview.0, self.preview.0.width)] {
                let dst = ((w * target_w as f32).max(1.0) as u32, (h * target_w as f32 * self.canvas.height as f32 / self.canvas.width as f32).max(1.0) as u32);
                // Only part of the picture may be shown (a ticker's text).
                let (uw, vh) = ((l.uv[2] - l.uv[0]).abs().max(1e-4), (l.uv[3] - l.uv[1]).abs().max(1e-4));
                let win = (((g.size.0 as f32 * uw) as u32).max(1), ((g.size.1 as f32 * vh) as u32).max(1));
                let (taps, foot) = reduction(win, dst);
                let foot = [foot[0] * uw, foot[1] * vh];
                let q = Quad {
                    rect: [x * 2.0 - 1.0, 1.0 - y * 2.0, (x + w) * 2.0 - 1.0, 1.0 - (y + h) * 2.0],
                    params: [alpha, taps, foot[0], foot[1]],
                    uv: l.uv,
                    style: MULTIPLIED,
                    ..Default::default()
                };
                self.queue.write_buffer(buf, 0, bytemuck::bytes_of(&q));
            }
            // The vertical version: across its width, low down.
            if let (Some(t), Some((buf, _))) = (&self.tall, &g.tall) {
                let (tw, th) = t.size;
                let r = vertical::graphic_rect(l.rect, self.canvas.width as f32 / self.canvas.height as f32, tw as f32 / th as f32);
                let dst = ((r[2] * tw as f32).max(1.0) as u32, (r[3] * th as f32).max(1.0) as u32);
                let (uw, vh) = ((l.uv[2] - l.uv[0]).abs().max(1e-4), (l.uv[3] - l.uv[1]).abs().max(1e-4));
                let win = (((g.size.0 as f32 * uw) as u32).max(1), ((g.size.1 as f32 * vh) as u32).max(1));
                let (taps, foot) = reduction(win, dst);
                let q = Quad {
                    rect: [r[0] * 2.0 - 1.0, 1.0 - r[1] * 2.0, (r[0] + r[2]) * 2.0 - 1.0, 1.0 - (r[1] + r[3]) * 2.0],
                    params: [alpha, taps, foot[0] * uw, foot[1] * vh],
                    uv: l.uv,
                    style: MULTIPLIED,
                    ..Default::default()
                };
                self.queue.write_buffer(buf, 0, bytemuck::bytes_of(&q));
            }
        }
        self.graphics.retain(|_, g| g.used);
    }

    /// Make every thumbnail again next time, changed or not.
    pub fn forget_thumbs(&mut self) {
        for s in &mut self.sources {
            s.thumb_serial = None;
        }
    }

    /// Upload a source's newest frame (skipped if it's already there).
    pub fn upload(&mut self, index: usize, frame: &VideoFrame) {
        let Some(s) = self.sources.get(index) else { return };
        // (A source that restarted counts its pictures from one again.)
        if (s.serial == Some(frame.serial) && s.held_until.is_none()) || frame.width < 2 || frame.height < 2 {
            return;
        }
        if frame.width & !1 != s.width || frame.height & !1 != s.height {
            // The device delivers a different size than configured (or
            // switched modes): follow it.
            let (lut, bg) = (self.sources[index].lut.clone(), self.sources[index].bg.clone());
            self.sources[index] = self.make_source(frame.width, frame.height, lut, bg);
        }
        let s = &mut self.sources[index];
        s.serial = Some(frame.serial);
        s.held_until = None;
        s.copied = 0;
        Self::write_frame(&self.queue, s, frame);
    }

    /// A frame's planes into a source's textures.
    fn write_frame(queue: &wgpu::Queue, s: &SourceGpu, frame: &VideoFrame) {
        let (w, h) = (s.width, s.height);
        let (yt, uvt) = (&s.y, &s.uv);
        frame.pixels.with_planes(|p| {
            // A short buffer would be a GPU validation error; skip it.
            let need = |stride: usize, rows: u32, row: usize| stride * (rows as usize - 1) + row;
            if p.y.len() < need(p.y_stride, h, w as usize) || p.uv.len() < need(p.uv_stride, h / 2, w as usize) {
                return;
            }
            queue.write_texture(
                yt.as_image_copy(),
                p.y,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(p.y_stride as u32), rows_per_image: Some(h) },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            queue.write_texture(
                uvt.as_image_copy(),
                p.uv,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(p.uv_stride as u32), rows_per_image: Some(h / 2) },
                wgpu::Extent3d { width: w / 2, height: h / 2, depth_or_array_layers: 1 },
            );
        });
    }

    /// The stinger picture to draw over the program this time (None: none).
    pub fn set_stinger(&mut self, frame: Option<&VideoFrame>, matte: Matte) {
        let Some(frame) = frame.filter(|f| f.width >= 2 && f.height >= 2) else {
            self.stinger_draw = false;
            return;
        };
        let fits = self.stinger.as_ref().is_some_and(|s| s.width == frame.width & !1 && s.height == frame.height & !1);
        if !fits {
            self.stinger = Some(self.make_source(frame.width, frame.height, None, None));
        }
        let s = self.stinger.as_mut().unwrap();
        if s.serial != Some(frame.serial) {
            s.serial = Some(frame.serial);
            Self::write_frame(&self.queue, s, frame);
        }
        // kind: 0 solid, 1 matte (at uv + offset), 2 black is see-through.
        let (uv, key) = match matte {
            Matte::Right => ([0.0, 0.0, 0.5, 1.0], [1.0, 0.5, 0.0, 0.0]),
            Matte::Below => ([0.0, 0.0, 1.0, 0.5], [1.0, 0.0, 0.5, 0.0]),
            Matte::Black => ([0.0, 0.0, 1.0, 1.0], [2.0, 0.0, 0.0, 0.0]),
            _ => ([0.0, 0.0, 1.0, 1.0], [0.0, 0.0, 0.0, 0.0]),
        };
        let q = Quad { uv, key, ..Quad::full(1.0, 1.0, [0.0, 0.0]) };
        self.queue.write_buffer(&s.slots[SLOT_A].0, 0, bytemuck::bytes_of(&q));
        // The vertical version: the middle of it, filling the tall picture.
        if let Some(t) = &self.tall {
            let shown = ((uv[2] - uv[0]) * s.width as f32) / ((uv[3] - uv[1]) * s.height as f32).max(1.0);
            let c = vertical::crop(shown, t.size.0 as f32 / t.size.1 as f32, [0.5, 0.5], 1.0);
            let tuv = [uv[0] + (uv[2] - uv[0]) * c[0], uv[1] + (uv[3] - uv[1]) * c[1], uv[0] + (uv[2] - uv[0]) * c[2], uv[1] + (uv[3] - uv[1]) * c[3]];
            self.queue.write_buffer(&s.slots[SLOT_TALL].0, 0, bytemuck::bytes_of(&Quad { uv: tuv, ..q }));
        }
        self.stinger_draw = true;
    }

    /// The replay picture to draw over the program (None: none), how solid
    /// it is, and whether to label it.
    pub fn set_replay(&mut self, frame: Option<&VideoFrame>, alpha: f32, label: bool) {
        let Some(frame) = frame.filter(|f| f.width >= 2 && f.height >= 2) else {
            self.replay_draw = false;
            return;
        };
        let fits = self.replay.as_ref().is_some_and(|s| s.width == frame.width & !1 && s.height == frame.height & !1);
        if !fits {
            self.replay = Some(self.make_source(frame.width, frame.height, None, None));
        }
        let r = self.replay.as_mut().unwrap();
        if r.serial != Some(frame.serial) {
            r.serial = Some(frame.serial);
            Self::write_frame(&self.queue, r, frame);
        }
        let a = alpha.clamp(0.0, 1.0);
        self.queue.write_buffer(&r.slots[SLOT_A].0, 0, bytemuck::bytes_of(&Quad::full(a, 1.0, [0.0, 0.0])));
        if let Some(t) = &self.tall {
            let c = vertical::crop(r.width as f32 / r.height as f32, t.size.0 as f32 / t.size.1 as f32, [0.5, 0.5], 1.0);
            self.queue.write_buffer(&r.slots[SLOT_TALL].0, 0, bytemuck::bytes_of(&Quad { uv: c, ..Quad::full(a, 1.0, [0.0, 0.0]) }));
        }
        if label && self.replay_label.is_none() {
            self.replay_label = Some(self.make_replay_label());
        }
        // Its label on the vertical version: top left, in from the edge.
        if let (Some((tex, _)), Some(t)) = (&self.replay_label, &self.tall) {
            let (tw, th) = (t.size.0 as f32, t.size.1 as f32);
            let w = tw * 0.32;
            let h = w / 3.6;
            let (x, y) = (tw * 0.06, th * 0.05);
            let q = Quad { rect: [x / tw * 2.0 - 1.0, 1.0 - y / th * 2.0, (x + w) / tw * 2.0 - 1.0, 1.0 - (y + h) / th * 2.0], ..Quad::full(a, 1.0, [0.0, 0.0]) };
            match &self.tall.as_ref().unwrap().label {
                Some((buf, _)) => self.queue.write_buffer(buf, 0, bytemuck::bytes_of(&q)),
                None => {
                    let view = tex.create_view(&Default::default());
                    let b = self.bind(q, &view, &view);
                    self.tall.as_mut().unwrap().label = Some(b);
                }
            }
        }
        if let Some((_, (buf, _))) = &self.replay_label {
            let (cw, ch) = (self.canvas.width as f32, self.canvas.height as f32);
            let h = (ch * 0.06).round();
            let w = h * 3.6;
            let (x, y) = (cw * 0.035, ch * 0.05);
            let q = Quad { rect: [x / cw * 2.0 - 1.0, 1.0 - y / ch * 2.0, (x + w) / cw * 2.0 - 1.0, 1.0 - (y + h) / ch * 2.0], ..Quad::full(a, 1.0, [0.0, 0.0]) };
            self.queue.write_buffer(buf, 0, bytemuck::bytes_of(&q));
        }
        self.replay_label_on = label;
        self.replay_draw = true;
    }

    /// "REPLAY" in white on red.
    fn make_replay_label(&self) -> (wgpu::Texture, (wgpu::Buffer, wgpu::BindGroup)) {
        let h = ((self.canvas.height as f32 * 0.06).round() as u32).max(16);
        let w = (h as f32 * 3.6) as u32;
        let mut img = image::RgbaImage::new(w, h);
        super::text::fill_rect(&mut img, 0, 0, w as i32, h as i32, [214, 36, 48, 235]);
        let (bold, _) = super::text::system_fonts();
        let size = h as f32 * 0.62;
        let tw = super::text::text_width(bold, size, "REPLAY");
        let base = (h as f32 + super::text::ascent(bold, size) * 0.72) / 2.0;
        super::text::draw_text(&mut img, bold, size, (w as f32 - tw) / 2.0, base, "REPLAY", [255, 255, 255]);
        let tex = self.device.create_texture_with_data(
            &self.queue,
            &wgpu::TextureDescriptor {
                label: Some("replay label"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            img.as_raw(),
        );
        let view = tex.create_view(&Default::default());
        let bind = self.bind(Quad::full(0.0, 1.0, [0.0, 0.0]), &view, &view);
        (tex, bind)
    }

    /// What `layout` draws, with the uniforms for it written.
    fn plan(&mut self, layout: &Layout) -> Plan {
        let canvas = (self.canvas.width, self.canvas.height);
        let uniforms = |mode: TransitionMode, t: f32, direction: &[f32; 2], dip: &[f32; 3]| {
            let kind = match mode {
                TransitionMode::Wipe => 2.0,
                TransitionMode::Push => 3.0,
                TransitionMode::Mix | TransitionMode::Cut => 5.0,
                _ => 4.0,
            };
            Quad { trans: [kind, t, direction[0], direction[1]], dip: [dip[0], dip[1], dip[2], 0.0], ..Quad::full(1.0, 1.0, [0.0, 0.0]) }
        };
        match layout {
            Layout::One(states) => Plan::One(self.prepare_layers(states, SLOT_A, canvas)),
            Layout::Stinger { under, .. } => self.plan(under),
            Layout::Two { from, to, mode, t, direction, dip } => {
                let a = self.prepare_layers(from, SLOT_A, canvas);
                let b = self.prepare_layers(to, SLOT_B, canvas);
                self.make_scene_textures();
                self.queue.write_buffer(&self.trans.as_ref().unwrap().0, 0, bytemuck::bytes_of(&uniforms(*mode, *t, direction, dip)));
                Plan::Two(a, b)
            }
            Layout::Kept { to, mode, t, direction, dip, .. } => {
                // (Nothing kept isn't expected: then just the scene.)
                let Some((_, (buf, _))) = &self.kept else { return Plan::One(self.prepare_layers(to, SLOT_A, canvas)) };
                self.queue.write_buffer(buf, 0, bytemuck::bytes_of(&uniforms(*mode, *t, direction, dip)));
                Plan::Kept(self.prepare_layers(to, SLOT_B, canvas))
            }
        }
    }

    /// The off-screen scenes a transition blends, once one needs them.
    fn make_scene_textures(&mut self) {
        if self.scene_a.is_none() {
            let (sa, sb) = (self.scene_tex("scene a"), self.scene_tex("scene b"));
            let bind = self.bind(Quad::full(1.0, 1.0, [0.0, 0.0]), &sa.view, &sb.view);
            self.scene_a = Some(sa);
            self.scene_b = Some(sb);
            self.trans = Some(bind);
        }
    }

    /// Keep the picture `was` draws (with its stinger, without graphics): the
    /// transition that comes next starts from it. It's drawn from the pictures
    /// each source showed last, so it's the one that was on screen.
    pub fn keep_picture(&mut self, was: &Layout) {
        // (That one may start from a kept picture itself.)
        if let Some(before) = was.to_keep() {
            self.keep_picture(before);
        }
        self.make_scene_textures();
        let plan = self.plan(was);
        let next = self.kept_spare.take().unwrap_or_else(|| self.scene_tex("kept"));
        let mut enc = self.device.create_command_encoder(&Default::default());
        self.make_copies(&mut enc);
        self.draw_plan(&mut enc, &next.view, &plan, None);
        if let (true, true, Some(s)) = (self.stinger_draw, matches!(was, Layout::Stinger { .. }), &self.stinger) {
            let mut rp = self.over_pass(&mut enc, "stinger", &next.view);
            rp.set_pipeline(&self.stinger_pipe);
            rp.set_bind_group(0, &s.slots[SLOT_A].1, &[]);
            rp.draw(0..4, 0..1);
        }
        self.queue.submit([enc.finish()]);
        let bind = self.bind(Quad::full(1.0, 1.0, [0.0, 0.0]), &next.view, &self.scene_b.as_ref().unwrap().view);
        self.kept_spare = self.kept.replace((next, bind)).map(|(t, _)| t);
    }

    fn clear_color(&self) -> wgpu::Color {
        wgpu::Color { r: self.background[0], g: self.background[1], b: self.background[2], a: 1.0 }
    }

    /// A pass that draws over what's on `view`.
    fn over_pass<'e>(&self, enc: &'e mut wgpu::CommandEncoder, label: &str, view: &wgpu::TextureView) -> wgpu::RenderPass<'e> {
        enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store } })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        })
    }

    /// The program: one scene, or a transition's two pictures blended.
    fn draw_plan(&self, enc: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, plan: &Plan, graphics: Option<&[(usize, u64)]>) {
        match plan {
            Plan::One(order) => self.scene_pass(enc, view, order, SLOT_A, graphics.map(|g| (g, true))),
            Plan::Two(a, b) => {
                self.scene_pass(enc, &self.scene_a.as_ref().unwrap().view, a, SLOT_A, None);
                self.scene_pass(enc, &self.scene_b.as_ref().unwrap().view, b, SLOT_B, None);
                self.blend_pass(enc, view, &self.trans.as_ref().unwrap().1, graphics);
            }
            Plan::Kept(b) => {
                self.scene_pass(enc, &self.scene_b.as_ref().unwrap().view, b, SLOT_B, None);
                self.blend_pass(enc, view, &self.kept.as_ref().unwrap().1 .1, graphics);
            }
        }
    }

    /// One scene (background + sources) onto a target, with its graphics
    /// (true: at the program's size, false: at the preview's).
    fn scene_pass(&self, enc: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, order: &[usize], slot: usize, graphics: Option<(&[(usize, u64)], bool)>) {
        let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(self.clear_color()), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if let Some((_, bind)) = &self.bg_image {
            rp.set_pipeline(&self.rgba_pipe);
            rp.set_bind_group(0, bind, &[]);
            rp.draw(0..4, 0..1);
        }
        rp.set_pipeline(&self.layer_pipe);
        for &i in order {
            rp.set_bind_group(0, &self.sources[i].slots[slot].1, &[]);
            rp.draw(0..4, 0..1);
        }
        if let Some((keys, program)) = graphics {
            rp.set_pipeline(&self.rgba_pipe);
            for k in keys {
                if let Some(g) = self.graphics.get(k) {
                    rp.set_bind_group(0, if program { &g.program.1 } else { &g.preview.1 }, &[]);
                    rp.draw(0..4, 0..1);
                }
            }
        }
    }

    /// Two whole pictures (in `bind`) blended onto a target, with the graphics on top.
    fn blend_pass(&self, enc: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, bind: &wgpu::BindGroup, graphics: Option<&[(usize, u64)]>) {
        let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("transition"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(self.clear_color()), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        rp.set_pipeline(&self.trans_pipe);
        rp.set_bind_group(0, bind, &[]);
        rp.draw(0..4, 0..1);
        rp.set_pipeline(&self.rgba_pipe);
        for k in graphics.unwrap_or_default() {
            if let Some(g) = self.graphics.get(k) {
                rp.set_bind_group(0, &g.program.1, &[]);
                rp.draw(0..4, 0..1);
            }
        }
    }

    /// Draw the program (and the preview bus) and produce what's wanted.
    pub fn render(&mut self, layout: &Layout, preview_bus: Option<&[PadState]>, graphics: &[GraphicLayer], pts: Ns, serial: u64, wants: &Wants) -> Result<Rendered> {
        crate::media::trim_readback_buffers();
        // Sources that didn't come back in time have no picture any more.
        for s in self.sources.iter_mut().filter(|s| s.held_until.is_some_and(|t| t <= Instant::now())) {
            (s.serial, s.thumb_serial, s.held_until) = (None, None, None);
        }
        if let Some((w, h)) = wants.stream {
            let fits = self.stream_out.as_ref().is_some_and(|o| o.y.width == w && o.y.height == h);
            if !fits {
                self.stream_out = Some(self.nv_out(w, h));
            }
        }
        if wants.clean && self.clean.is_none() {
            let target = Target::new(&self.device, "clean canvas", self.canvas.width, self.canvas.height, wgpu::TextureFormat::Rgba8Unorm, 4);
            let out = self.nv_out_from(&target.view, self.canvas.width, self.canvas.height);
            self.clean = Some((target, out));
        }
        self.prepare_graphics(graphics);
        let graphic_keys: Vec<(usize, u64)> = graphics.iter().filter(|g| !g.stream_only).map(|g| g.key).collect();
        let stream_keys: Vec<(usize, u64)> = graphics.iter().filter(|g| g.stream_only).map(|g| g.key).collect();
        // Stream-only graphics need the stream's own canvas.
        let use_sc = wants.stream.is_some() && !stream_keys.is_empty();
        if let (true, Some((w, h))) = (use_sc, wants.stream) {
            let fits = self.stream_canvas.as_ref().is_some_and(|sc| sc.out.y.width == w && sc.out.y.height == h);
            if !fits {
                let target = Target::new(&self.device, "stream canvas", self.canvas.width, self.canvas.height, wgpu::TextureFormat::Rgba8Unorm, 4);
                let copy = self.bind(Quad::full(1.0, 1.0, [0.0, 0.0]), &self.canvas.view, &self.canvas.view).1;
                let out = self.nv_out_from(&target.view, w, h);
                self.stream_canvas = Some(StreamCanvas { target, copy, out });
            }
        }

        // Uniforms for this frame.
        let plan = self.plan(layout);
        let want_bus = wants.preview_bus && preview_bus.is_some();
        let bus_order = match (want_bus, preview_bus) {
            (true, Some(states)) => {
                let size = (self.preview.0.width, self.preview.0.height);
                if self.preview_bus.as_ref().is_none_or(|t| (t.width, t.height) != size) {
                    self.preview_bus = Some(Target::new(&self.device, "preview bus", size.0, size.1, wgpu::TextureFormat::Rgba8Unorm, 4));
                }
                self.prepare_layers(states, SLOT_PREVIEW, size)
            }
            _ => Vec::new(),
        };

        for &i in &wants.thumbs {
            if let Some(s) = self.sources.get_mut(i).filter(|s| s.serial.is_some() && s.thumb_serial != s.serial) {
                s.needs(s.thumb_copies as f32);
            }
        }

        let mut enc = self.device.create_command_encoder(&Default::default());
        let clear = self.clear_color();
        self.make_copies(&mut enc);
        match (&plan, wants.clean, &self.clean) {
            // At rest, the program without graphics is the same scene: it's
            // drawn once and copied before the graphics go on.
            (Plan::One(_), true, Some((clean, _))) => {
                self.draw_plan(&mut enc, &self.canvas.view, &plan, None);
                enc.copy_texture_to_texture(self.canvas.tex.as_image_copy(), clean.tex.as_image_copy(), self.canvas.tex.size());
                let mut rp = self.over_pass(&mut enc, "graphics", &self.canvas.view);
                rp.set_pipeline(&self.rgba_pipe);
                for g in graphic_keys.iter().filter_map(|k| self.graphics.get(k)) {
                    rp.set_bind_group(0, &g.program.1, &[]);
                    rp.draw(0..4, 0..1);
                }
            }
            _ => self.draw_plan(&mut enc, &self.canvas.view, &plan, Some(&graphic_keys)),
        }
        // The stinger over everything.
        if self.stinger_draw && matches!(layout, Layout::Stinger { .. }) {
            if let Some(s) = &self.stinger {
                let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("stinger"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.canvas.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                rp.set_pipeline(&self.stinger_pipe);
                rp.set_bind_group(0, &s.slots[SLOT_A].1, &[]);
                rp.draw(0..4, 0..1);
            }
        }
        // A replay over the program (which already has its graphics).
        if self.replay_draw {
            if let Some(r) = &self.replay {
                let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("replay"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.canvas.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                rp.set_pipeline(&self.yuv_pipe);
                rp.set_bind_group(0, &r.slots[SLOT_A].1, &[]);
                rp.draw(0..4, 0..1);
                if let (true, Some((_, (_, bind)))) = (self.replay_label_on, &self.replay_label) {
                    rp.set_pipeline(&self.rgba_pipe);
                    rp.set_bind_group(0, bind, &[]);
                    rp.draw(0..4, 0..1);
                }
            }
        }
        // Fade to black, over everything.
        if self.black > 0.0 {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("black"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.canvas.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            rp.set_pipeline(&self.rgba_pipe);
            rp.set_bind_group(0, &self.black_bind.1, &[]);
            rp.draw(0..4, 0..1);
        }
        // The program without graphics: the same scenes (copied above) or
        // transition, stinger, replay (without its label) and fade to black.
        if let (true, Some((clean, _))) = (wants.clean, &self.clean) {
            match &plan {
                Plan::One(_) => {}
                // (The two pictures to blend are drawn already.)
                Plan::Two(..) => self.blend_pass(&mut enc, &clean.view, &self.trans.as_ref().unwrap().1, None),
                Plan::Kept(_) => self.blend_pass(&mut enc, &clean.view, &self.kept.as_ref().unwrap().1 .1, None),
            }
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("clean over"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &clean.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if let (true, true, Some(st)) = (self.stinger_draw, matches!(layout, Layout::Stinger { .. }), &self.stinger) {
                rp.set_pipeline(&self.stinger_pipe);
                rp.set_bind_group(0, &st.slots[SLOT_A].1, &[]);
                rp.draw(0..4, 0..1);
            }
            if let (true, Some(r)) = (self.replay_draw, &self.replay) {
                rp.set_pipeline(&self.yuv_pipe);
                rp.set_bind_group(0, &r.slots[SLOT_A].1, &[]);
                rp.draw(0..4, 0..1);
            }
            if self.black > 0.0 {
                rp.set_pipeline(&self.rgba_pipe);
                rp.set_bind_group(0, &self.black_bind.1, &[]);
                rp.draw(0..4, 0..1);
            }
        }
        if want_bus {
            let t = self.preview_bus.as_ref().unwrap();
            self.scene_pass(&mut enc, &t.view, &bus_order, SLOT_PREVIEW, Some((&graphic_keys, false)));
            t.copy(&mut enc);
        }
        // The vertical version: its own canvas, from the same sources.
        let tall_now = self.tall.is_some() && (wants.tall || wants.tall_preview);
        if tall_now {
            for n in 0..self.tall_frames.len() {
                let f = &self.tall_frames[n];
                let i = f.source;
                if f.alpha > 0.001 && self.sources.get(i).is_some_and(|s| s.serial.is_some()) {
                    let q = self.tall_quad(f, self.tall.as_ref().unwrap().size);
                    self.queue.write_buffer(&self.sources[i].slots[SLOT_TALL].0, 0, bytemuck::bytes_of(&q));
                    self.sources[i].needs(q.style2[3]);
                }
            }
            self.make_copies(&mut enc);
            let t = self.tall.as_ref().unwrap();
            let mut frames: Vec<&TallFrame> = self.tall_frames.iter().filter(|f| f.alpha > 0.001 && self.sources.get(f.source).is_some_and(|s| s.serial.is_some())).collect();
            frames.sort_by_key(|f| f.z);
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("tall"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.canvas.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if let Some(bind) = &t.bg {
                rp.set_pipeline(&self.rgba_pipe);
                rp.set_bind_group(0, bind, &[]);
                rp.draw(0..4, 0..1);
            }
            rp.set_pipeline(&self.layer_pipe);
            for f in &frames {
                rp.set_bind_group(0, &self.sources[f.source].slots[SLOT_TALL].1, &[]);
                rp.draw(0..4, 0..1);
            }
            if t.graphics {
                rp.set_pipeline(&self.rgba_pipe);
                for k in &graphic_keys {
                    if let Some((_, b)) = self.graphics.get(k).and_then(|g| g.tall.as_ref()) {
                        rp.set_bind_group(0, b, &[]);
                        rp.draw(0..4, 0..1);
                    }
                }
            }
            if let (true, true, Some(st)) = (self.stinger_draw, matches!(layout, Layout::Stinger { .. }), &self.stinger) {
                rp.set_pipeline(&self.stinger_pipe);
                rp.set_bind_group(0, &st.slots[SLOT_TALL].1, &[]);
                rp.draw(0..4, 0..1);
            }
            if let (true, Some(r)) = (self.replay_draw, &self.replay) {
                rp.set_pipeline(&self.yuv_pipe);
                rp.set_bind_group(0, &r.slots[SLOT_TALL].1, &[]);
                rp.draw(0..4, 0..1);
                if let (true, Some((_, b))) = (self.replay_label_on, &t.label) {
                    rp.set_pipeline(&self.rgba_pipe);
                    rp.set_bind_group(0, b, &[]);
                    rp.draw(0..4, 0..1);
                }
            }
            if self.black > 0.0 {
                rp.set_pipeline(&self.rgba_pipe);
                rp.set_bind_group(0, &self.black_bind.1, &[]);
                rp.draw(0..4, 0..1);
            }
        }
        let pass = |enc: &mut wgpu::CommandEncoder, target: &Target, pipe: &wgpu::RenderPipeline, bind: &wgpu::BindGroup| {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            rp.set_pipeline(pipe);
            rp.set_bind_group(0, bind, &[]);
            rp.draw(0..4, 0..1);
        };
        let mut reads: Vec<&Target> = Vec::new();
        if want_bus {
            reads.push(self.preview_bus.as_ref().unwrap());
        }
        if wants.program {
            let o = &self.program_out;
            pass(&mut enc, &o.y, &self.out_y_pipe, &o.y_bind);
            pass(&mut enc, &o.uv, &self.out_uv_pipe, &o.uv_bind);
            o.y.copy(&mut enc);
            o.uv.copy(&mut enc);
            reads.push(&o.y);
            reads.push(&o.uv);
        }
        if use_sc {
            let sc = self.stream_canvas.as_ref().unwrap();
            {
                let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("stream canvas"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &sc.target.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                rp.set_pipeline(&self.rgba_pipe);
                rp.set_bind_group(0, &sc.copy, &[]);
                rp.draw(0..4, 0..1);
                for k in &stream_keys {
                    if let Some(g) = self.graphics.get(k) {
                        rp.set_bind_group(0, &g.program.1, &[]);
                        rp.draw(0..4, 0..1);
                    }
                }
            }
            let o = &sc.out;
            pass(&mut enc, &o.y, &self.out_y_pipe, &o.y_bind);
            pass(&mut enc, &o.uv, &self.out_uv_pipe, &o.uv_bind);
            o.y.copy(&mut enc);
            o.uv.copy(&mut enc);
            reads.push(&o.y);
            reads.push(&o.uv);
        } else if wants.stream.is_some() {
            let o = self.stream_out.as_ref().unwrap();
            pass(&mut enc, &o.y, &self.out_y_pipe, &o.y_bind);
            pass(&mut enc, &o.uv, &self.out_uv_pipe, &o.uv_bind);
            o.y.copy(&mut enc);
            o.uv.copy(&mut enc);
            reads.push(&o.y);
            reads.push(&o.uv);
        }
        if let (true, Some((_, o))) = (wants.clean, &self.clean) {
            pass(&mut enc, &o.y, &self.out_y_pipe, &o.y_bind);
            pass(&mut enc, &o.uv, &self.out_uv_pipe, &o.uv_bind);
            o.y.copy(&mut enc);
            o.uv.copy(&mut enc);
            reads.push(&o.y);
            reads.push(&o.uv);
        }
        if wants.preview {
            pass(&mut enc, &self.preview.0, &self.rgba_pipe, &self.preview.1);
            self.preview.0.copy(&mut enc);
            reads.push(&self.preview.0);
        }
        if tall_now {
            let t = self.tall.as_ref().unwrap();
            if wants.tall {
                let o = &t.out;
                pass(&mut enc, &o.y, &self.out_y_pipe, &o.y_bind);
                pass(&mut enc, &o.uv, &self.out_uv_pipe, &o.uv_bind);
                o.y.copy(&mut enc);
                o.uv.copy(&mut enc);
                reads.push(&o.y);
                reads.push(&o.uv);
            }
            if wants.tall_preview {
                pass(&mut enc, &t.preview.0, &self.rgba_pipe, &t.preview.1);
                t.preview.0.copy(&mut enc);
                reads.push(&t.preview.0);
            }
        }
        let mut thumb_ids = Vec::new();
        let mut thumbs_same = Vec::new();
        for &i in &wants.thumbs {
            if let Some(s) = self.sources.get(i) {
                if let (Some((t, _, bind)), Some(serial)) = (&s.thumb, s.serial) {
                    if s.thumb_serial == Some(serial) {
                        thumbs_same.push(i);
                        continue;
                    }
                    pass(&mut enc, t, &self.yuv_pipe, bind);
                    t.copy(&mut enc);
                    reads.push(t);
                    thumb_ids.push(i);
                }
            }
        }
        self.queue.submit([enc.finish()]);

        // Read everything back.
        for t in &reads {
            t.buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        }
        self.device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| anyhow!("GPU: {e}"))?;
        let read = |t: &Target| -> Vec<u8> {
            let data = t.buf.slice(..).get_mapped_range().map(|v| v.to_vec()).unwrap_or_default();
            t.buf.unmap();
            data
        };
        let tight = |t: &Target, data: Vec<u8>| -> Vec<u8> {
            let row = (t.width * t.bpp) as usize;
            if row == t.stride as usize {
                return data;
            }
            let mut out = Vec::with_capacity(row * t.height as usize);
            for r in 0..t.height as usize {
                out.extend_from_slice(&data[r * t.stride as usize..r * t.stride as usize + row]);
            }
            out
        };
        // Frame buffers come from (and go back to) the readback pool.
        let read_pooled = |t: &Target| -> Vec<u8> {
            let data = t.buf.slice(..).get_mapped_range().map(|v| crate::media::readback_buffer(&v)).unwrap_or_default();
            t.buf.unmap();
            data
        };
        let nv12 = |o: &NvOut| -> VideoFrame {
            let y = read_pooled(&o.y);
            let uv = read_pooled(&o.uv);
            VideoFrame {
                width: o.y.width,
                height: o.y.height,
                pts,
                pixels: Arc::new(Pixels::Nv12 { y, y_stride: o.y.stride as usize, uv, uv_stride: o.uv.stride as usize, recycle: true }),
                serial,
            }
        };
        let mut out = Rendered::default();
        if want_bus {
            let t = self.preview_bus.as_ref().unwrap();
            let data = read(t);
            out.preview_bus = Some((t.width, t.height, tight(t, data)));
        }
        if wants.program {
            out.program = Some(nv12(&self.program_out));
        }
        if let (true, Some((_, o))) = (wants.clean, &self.clean) {
            out.clean = Some(nv12(o));
        }
        if use_sc {
            out.stream = Some(nv12(&self.stream_canvas.as_ref().unwrap().out));
        } else if wants.stream.is_some() {
            out.stream = Some(nv12(self.stream_out.as_ref().unwrap()));
        }
        if wants.preview {
            let t = &self.preview.0;
            let data = read(t);
            out.preview = Some((t.width, t.height, tight(t, data)));
        }
        for i in thumb_ids {
            let s = &self.sources[i];
            let t = &s.thumb.as_ref().unwrap().0;
            let data = read(t);
            out.thumbs.push((i, t.width, t.height, tight(t, data)));
        }
        for &(i, ..) in &out.thumbs {
            self.sources[i].thumb_serial = self.sources[i].serial;
        }
        out.thumbs_same = thumbs_same;
        if tall_now {
            let t = self.tall.as_ref().unwrap();
            if wants.tall {
                out.tall = Some(nv12(&t.out));
            }
            if wants.tall_preview {
                let p = &t.preview.0;
                let data = read(p);
                out.tall_preview = Some((p.width, p.height, tight(p, data)));
            }
        }
        Ok(out)
    }
}

impl NvOut {
    fn placeholder(dev: &wgpu::Device) -> NvOut {
        let y = Target::new(dev, "ph", 2, 2, wgpu::TextureFormat::R8Unorm, 1);
        let uv = Target::new(dev, "ph", 2, 2, wgpu::TextureFormat::Rg8Unorm, 2);
        let layout = dev.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: None, entries: &[] });
        let bg = dev.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &layout, entries: &[] });
        let bg2 = dev.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &layout, entries: &[] });
        NvOut { y, uv, y_bind: bg, uv_bind: bg2 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every test that opens the GPU takes its turn (see `test_gpu_turn`). One
    /// that doesn't can take the whole test run down on Windows' test
    /// machines, with a crash inside their software GPU.
    #[test]
    fn tests_that_open_the_gpu_take_turns() {
        for (file, text) in [("engine/compositor.rs", include_str!("compositor.rs")), ("engine/mod.rs", include_str!("mod.rs")), ("ui/starting.rs", include_str!("../ui/starting.rs"))] {
            for test in text.split("#[test]").skip(1) {
                // (Up to the end of the test itself: helpers come after some.)
                let test = test.split("\n    }\n").next().unwrap_or(test);
                let name = test.split("fn ").nth(1).and_then(|n| n.split('(').next()).unwrap_or("?");
                let opens = ["Engine::start(", "Compositor::new(", "small_engine(", "Desk::new("].iter().any(|o| test.contains(o));
                assert!(!opens || test.contains("test_gpu_turn()"), "{file}: {name} opens the GPU without taking its turn");
            }
        }
    }
    use crate::media::testsrc::rgb_to_yuv;

    fn solid(w: u32, h: u32, rgb: (f32, f32, f32), serial: u64) -> VideoFrame {
        let (y, u, v) = rgb_to_yuv(rgb.0, rgb.1, rgb.2);
        let mut uv = vec![0u8; (w * h / 2) as usize];
        for p in uv.chunks_mut(2) {
            p[0] = u;
            p[1] = v;
        }
        VideoFrame::new_nv12(w, h, 0, vec![y; (w * h) as usize], uv, serial)
    }

    #[test]
    fn composites_layers() {
        let _gpu = super::test_gpu_turn();
        let settings = CompositorSettings { canvas: (320, 180), background_rgb: [0, 0, 255], background_image: None, preview_width: 160, thumb_width: 64 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        let a = c.add_source(64, 36);
        let b = c.add_source(64, 36);
        c.upload(a, &solid(64, 36, (1.0, 0.0, 0.0), 1));
        c.upload(b, &solid(64, 36, (0.0, 1.0, 0.0), 1));
        let states = [
            PadState { x: 0, y: 0, w: 160, h: 90, alpha: 1.0, zorder: 2, crop: PadState::WHOLE },
            PadState { x: 80, y: 45, w: 160, h: 90, alpha: 1.0, zorder: 3, crop: PadState::WHOLE },
        ];
        let r = c.render(&Layout::One(states.to_vec()), None, &[], 0, 0, &Wants { program: true, stream: Some((160, 90)), preview: true, preview_bus: false, thumbs: vec![0], ..Default::default() }).unwrap();
        let p = r.program.unwrap();
        let px = |f: &VideoFrame, x: usize, y: usize| -> (u8, u8, u8) {
            f.pixels.with_planes(|pl| (pl.y[y * pl.y_stride + x], pl.uv[(y / 2) * pl.uv_stride + (x / 2) * 2], pl.uv[(y / 2) * pl.uv_stride + (x / 2) * 2 + 1]))
        };
        let near = |a: (u8, u8, u8), b: (u8, u8, u8)| (a.0 as i32 - b.0 as i32).abs() <= 3 && (a.1 as i32 - b.1 as i32).abs() <= 3 && (a.2 as i32 - b.2 as i32).abs() <= 3;
        let red = rgb_to_yuv(1.0, 0.0, 0.0);
        let green = rgb_to_yuv(0.0, 1.0, 0.0);
        let blue = rgb_to_yuv(0.0, 0.0, 1.0);
        assert!(near(px(&p, 20, 20), red), "{:?}", px(&p, 20, 20));
        assert!(near(px(&p, 120, 70), green), "green on top: {:?}", px(&p, 120, 70));
        assert!(near(px(&p, 300, 170), blue), "background: {:?}", px(&p, 300, 170));
        let s = r.stream.unwrap();
        assert_eq!((s.width, s.height), (160, 90));
        assert!(near(px(&s, 10, 10), red));
        let (pw, ph, prev) = r.preview.unwrap();
        assert_eq!((pw, ph, prev.len()), (160, 90, 160 * 90 * 4));
        assert!(prev[0] > 240 && prev[1] < 15, "preview top-left should be red");
        assert_eq!(r.thumbs.len(), 1);
        assert!(r.thumbs[0].3[0] > 240);
        // The same picture again: no new thumbnail, just "still the same".
        let thumbs = || Wants { thumbs: vec![0], ..Default::default() };
        c.upload(a, &solid(64, 36, (1.0, 0.0, 0.0), 1));
        let r = c.render(&Layout::One(states.to_vec()), None, &[], 0, 1, &thumbs()).unwrap();
        assert!(r.thumbs.is_empty());
        assert_eq!(r.thumbs_same, vec![0]);
        // A new picture, or new tiles: made again.
        c.upload(a, &solid(64, 36, (0.0, 1.0, 0.0), 2));
        let r = c.render(&Layout::One(states.to_vec()), None, &[], 0, 2, &thumbs()).unwrap();
        assert_eq!(r.thumbs.len(), 1);
        assert!(r.thumbs[0].3[1] > 240, "green now");
        c.forget_thumbs();
        let r = c.render(&Layout::One(states.to_vec()), None, &[], 0, 3, &thumbs()).unwrap();
        assert_eq!((r.thumbs.len(), r.thumbs_same.len()), (1, 0));
    }

    /// Rounded corners with no border have none of its colour in them
    /// (audit M8: white specks on every framed camera).
    #[test]
    fn rounded_corners_without_a_border_are_clean() {
        let _gpu = super::test_gpu_turn();
        let settings = CompositorSettings { canvas: (320, 180), background_rgb: [0, 0, 0], background_image: None, preview_width: 160, thumb_width: 64 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        c.add_source(64, 36);
        c.upload(0, &solid(64, 36, (0.0, 0.0, 0.0), 1));
        c.set_looks(&[SourceLook::default()], &FrameStyle { corner_radius: 16.0, border_width: 0.0, border_color: "#ffffff".into(), shadow: 0.0, for_1080: false });
        let tile = PadState { x: 80, y: 45, w: 160, h: 90, alpha: 1.0, zorder: 2, crop: PadState::WHOLE };
        let r = c.render(&Layout::One(vec![tile]), None, &[], 0, 0, &Wants { program: true, ..Default::default() }).unwrap();
        let brightest = r.program.unwrap().pixels.with_planes(|p| p.y.iter().copied().max().unwrap());
        assert!(brightest <= 17, "a black picture on black, at its brightest: {brightest}");
    }

    /// Fine detail in a picture shrunk into a small frame averages out: it
    /// isn't skipped (which draws false patterns that crawl as things move),
    /// and at full size it's untouched.
    #[test]
    fn a_shrunk_picture_has_no_false_patterns() {
        let _gpu = super::test_gpu_turn();
        let settings = CompositorSettings { canvas: (640, 360), background_rgb: [0, 0, 0], background_image: None, preview_width: 160, thumb_width: 90 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        // Stripes one pixel wide, black and white, from a camera twice and four times the canvas.
        for (i, (w, h)) in [(640u32, 360u32), (1280, 720), (2560, 1440)].into_iter().enumerate() {
            c.add_source(w, h);
            let y: Vec<u8> = (0..w * h).map(|p| if p % w % 2 == 0 { 16 } else { 235 }).collect();
            c.upload(i, &VideoFrame::new_nv12(w, h, 0, y, vec![128; (w * h / 2) as usize], 1));
        }
        c.set_looks(&[SourceLook::default(), SourceLook::default(), SourceLook { mirror: true, ..Default::default() }], &FrameStyle { corner_radius: 0.0, border_width: 0.0, shadow: 0.0, ..Default::default() });
        // The darkest and brightest inside its frame.
        let mut range = |i: usize, w: i32, h: i32, crop: [f32; 4]| {
            let mut states = vec![PadState::HIDDEN; 3];
            states[i] = PadState { x: 40, y: 30, w, h, alpha: 1.0, zorder: 1, crop };
            if w == 640 {
                (states[i].x, states[i].y) = (0, 0);
            }
            let r = c.render(&Layout::One(states), None, &[], 0, 0, &Wants { program: true, ..Default::default() }).unwrap();
            r.program.unwrap().pixels.with_planes(|p| {
                let inside: Vec<u8> = (36..30 + h - 6).flat_map(|y| (46..40 + w - 6).map(move |x| (x, y))).filter(|(x, y)| *x < 640 && *y < 360).map(|(x, y)| p.y[y as usize * p.y_stride + x as usize]).collect();
                (*inside.iter().min().unwrap(), *inside.iter().max().unwrap())
            })
        };
        assert_eq!(range(0, 640, 360, PadState::WHOLE), (16, 235), "full size: every line as it was");
        for (i, w, h) in [(1, 173, 97), (1, 230, 129), (1, 400, 225), (2, 173, 97), (2, 311, 175)] {
            let (low, high) = range(i, w, h, PadState::WHOLE);
            println!("source {i} into {w}x{h}: {low} to {high}");
            assert!(high - low < 80, "source {i} into {w}x{h}: {low} to {high}");
        }
        // Zoomed in to where it's nearly full size, it stays sharp.
        let (low, high) = range(1, 320, 180, [0.375, 0.375, 0.625, 0.625]);
        assert!(high - low > 200, "part of it, full size: {low} to {high}");
        // And its tile in the window.
        let r = c.render(&Layout::One(vec![PadState::HIDDEN; 3]), None, &[], 0, 1, &Wants { thumbs: vec![2], ..Default::default() }).unwrap();
        let t = &r.thumbs[0].3;
        let (low, high) = (t.chunks(4).map(|p| p[0]).min().unwrap(), t.chunks(4).map(|p| p[0]).max().unwrap());
        assert!(high - low < 60, "the tile: {low} to {high}");
    }

    /// What was cropped off a source doesn't show as a faint line at the edge
    /// of a small frame of it: white outside the crop, black inside, on black.
    #[test]
    fn a_small_frame_has_none_of_what_was_cropped_off() {
        let _gpu = super::test_gpu_turn();
        let settings = CompositorSettings { canvas: (640, 360), background_rgb: [0, 0, 0], background_image: None, preview_width: 160, thumb_width: 64 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        let (w, h) = (1280u32, 720u32);
        c.add_source(w, h);
        let y: Vec<u8> = (0..w * h).map(|p| if (128..w - 128).contains(&(p % w)) && (72..h - 72).contains(&(p / w)) { 16 } else { 235 }).collect();
        c.upload(0, &VideoFrame::new_nv12(w, h, 0, y, vec![128; (w * h / 2) as usize], 1));
        for mirror in [false, true] {
            let look = SourceLook { crop_left: 10.0, crop_right: 10.0, crop_top: 10.0, crop_bottom: 10.0, mirror, ..Default::default() };
            c.set_looks(&[look], &FrameStyle { corner_radius: 0.0, border_width: 0.0, shadow: 0.0, ..Default::default() });
            for (w, h) in [(480, 270), (425, 239), (400, 225), (330, 186), (300, 169), (247, 139), (128, 72)] {
                let tile = PadState { x: 40, y: 30, w, h, alpha: 1.0, zorder: 1, crop: PadState::WHOLE };
                let r = c.render(&Layout::One(vec![tile]), None, &[], 0, 0, &Wants { program: true, ..Default::default() }).unwrap();
                let brightest = r.program.unwrap().pixels.with_planes(|p| p.y.iter().copied().max().unwrap());
                println!("{w}x{h}: {brightest}");
                assert!(brightest < 24, "{w}x{h}, mirrored {mirror}: a line of what was cropped off, {brightest}");
            }
        }
    }

    /// The taps for a picture shrunk by more and more never thin out so far
    /// that detail is skipped, never blur more than they need to, and change
    /// little by little, so a frame gliding to a small one doesn't change in a
    /// step.
    #[test]
    fn shrinking_starts_gently() {
        let by = |f: f32| shrink([f * 200.0, f * 100.0], [200.0, 100.0], MOST_COPIES);
        let as_it_is = Shrink { taps: 1.0, spread: 0.0, copy: 0.0 };
        assert_eq!((by(1.0), by(0.5)), (as_it_is, as_it_is), "full size, or made bigger: one spot, as before");
        assert!(by(1.03).taps == 2.0 && by(1.03).spread < 0.1, "together at first: {:?}", by(1.03));
        assert_eq!(by(2.07), Shrink { taps: 2.0, spread: 1.0, copy: 0.0 }, "four cameras in a grid: from the picture itself");
        let mut last = by(1.03).copy;
        for k in 1030..=60_000 {
            let f = k as f32 / 1000.0;
            let s = by(f);
            // (In pixels of the copies it reads.)
            for copy in [s.copy.floor(), s.copy.ceil()] {
                let apart = f / 2.0f32.powf(copy) * s.spread / s.taps;
                assert!(apart <= 1.2 + 1e-3 && (copy == 0.0 || apart >= 0.54), "{f}: {apart} apart, {s:?}");
            }
            assert!(s.copy >= last && s.copy - last < 0.02, "{f}: {last} to {s:?}");
            last = s.copy;
        }
        assert_eq!((copies(3840, 2160), copies(64, 36), copies(2, 2)), (6, 4, 1));
    }

    /// What a picture reads of its source for each of its own pixels, as
    /// `sample_picture` does (between two copies the card reads both).
    fn reads(q: &Quad) -> f64 {
        let each = if q.params[1] > 1.0 { 5.0 } else { 2.0 };
        if q.style2[3].fract() > 0.0 { each * 2.0 } else { each }
    }

    /// Audit A12: averaging shrunk pictures mustn't cost so much that a modest
    /// laptop drops frames. The most a frame can ask for (a 4K program of
    /// eight 4K sources in a grid, with "program without graphics", the
    /// preview and the tiles) reads the pictures at most half as often again
    /// as before they were averaged, and one full size exactly as often.
    #[test]
    fn small_frames_cost_little_more_than_big_ones() {
        let _gpu = super::test_gpu_turn();
        let canvas = (3840u32, 2160u32);
        let settings = CompositorSettings { canvas, background_rgb: [0, 0, 0], background_image: None, preview_width: 960, thumb_width: 480 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        for _ in 0..8 {
            c.add_source(3840, 2160);
        }
        let area = |w: u32, h: u32| w as f64 * h as f64;
        let (monitor, tile) = ((c.preview.0.width, c.preview.0.height), (480, 270));
        // (reads of the sources now, before A12) for a scene on a target, and the copies it needs.
        let scene = |c: &Compositor, states: &[PadState], target: (u32, u32)| {
            states.iter().enumerate().filter(|(_, s)| s.alpha > 0.0).fold((0.0, 0.0, 0u32), |(now, was, need), (i, st)| {
                let q = c.layer_quad(i, st, target);
                let px = (q.rect[2] - q.rect[0]) as f64 / 2.0 * target.0 as f64 * (q.rect[1] - q.rect[3]) as f64 / 2.0 * target.1 as f64;
                (now + px * reads(&q), was + px * 2.0, need.max(q.style2[3].ceil() as u32))
            })
        };
        let copying = |need: u32| (1..=need).map(|k| area(3840 >> k, 2160 >> k) + area(1920 >> k, 1080 >> k)).sum::<f64>();
        // Making NV12 for one file, and the program monitor (now, before A12).
        let of = |r: (f32, [f32; 2]), to: (u32, u32)| (r.0 * r.0) as f64 * area(to.0, to.1);
        let half = (canvas.0 / 2, canvas.1 / 2);
        let file = (of(canvas_reduction(canvas, canvas), canvas) + of(canvas_reduction(canvas, half), half), of(reduction(canvas, canvas), canvas) + of(reduction(canvas, half), half));
        let screen = (of(canvas_reduction(canvas, monitor), monitor), of(reduction(canvas, monitor), monitor));

        let states = crate::scene::compose(None, &crate::scene::grid(8), 1.0, canvas, &[16.0 / 9.0; 8]);
        let (program, bus) = (scene(&c, &states, canvas), scene(&c, &states, monitor));
        let t = shrink([3840.0, 2160.0], [480.0, 270.0], MOST_COPIES);
        let tiles = 8.0 * area(tile.0, tile.1);
        let need = program.2.max(bus.2).max(t.copy.ceil() as u32);
        // (Before, the program without graphics was the whole scene again.)
        let now = program.0 + 8.0 * copying(need) + bus.0 + tiles * 5.0 + 2.0 * file.0 + screen.0;
        let was = 2.0 * program.1 + bus.1 + tiles * 2.0 + 2.0 * file.1 + screen.1;
        println!("eight 4K sources, everything on: {:.1} million reads, {:.1} before ({:.2} times)", now / 1e6, was / 1e6, now / was);
        assert!(now < was * 1.5, "{now} reads, {was} before");

        // One of them full size: nothing more than before.
        let full = PadState { x: 0, y: 0, w: 3840, h: 2160, alpha: 1.0, zorder: 1, crop: PadState::WHOLE };
        let one = scene(&c, &[full], canvas);
        assert_eq!((one.0, one.2), (one.1, 0), "full size");
        let bigger = scene(&c, &[PadState { crop: [0.3, 0.3, 0.7, 0.7], ..full }], canvas);
        assert_eq!((bigger.0, bigger.2), (bigger.1, 0), "zoomed in");
    }

    /// A source's smaller copies are made when it's drawn small, from its
    /// newest picture, and not at all while it's full size.
    #[test]
    fn small_frames_show_the_newest_picture() {
        let _gpu = super::test_gpu_turn();
        let settings = CompositorSettings { canvas: (320, 180), background_rgb: [0, 0, 0], background_image: None, preview_width: 160, thumb_width: 64 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        c.add_source(320, 180);
        let full = PadState { x: 0, y: 0, w: 320, h: 180, alpha: 1.0, zorder: 1, crop: PadState::WHOLE };
        let small = |k: i32| PadState { x: 160 - 160 / k, y: 90 - 90 / k, w: 320 / k, h: 180 / k, ..full };
        let near = |a: (u8, u8, u8), rgb: (f32, f32, f32)| {
            let b = rgb_to_yuv(rgb.0, rgb.1, rgb.2);
            (a.0.abs_diff(b.0)).max(a.1.abs_diff(b.1)).max(a.2.abs_diff(b.2)) <= 3
        };
        let draw = |c: &mut Compositor, st: PadState, bus: Option<PadState>, thumbs: Vec<usize>| {
            let r = c.render(&Layout::One(vec![st]), bus.map(|b| vec![b]).as_deref(), &[], 0, 0, &Wants { program: true, preview_bus: bus.is_some(), thumbs, ..Default::default() }).unwrap();
            let p = r.program.unwrap().pixels.with_planes(|p| (p.y[90 * p.y_stride + 160], p.uv[45 * p.uv_stride + 160], p.uv[45 * p.uv_stride + 161]));
            (p, r.preview_bus.map(|(w, h, d)| d[((h / 2 * w + w / 2) * 4) as usize]), r.thumbs.first().map(|t| t.3[0]))
        };
        let (red, green, white) = ((1.0, 0.0, 0.0), (0.0, 1.0, 0.0), (1.0, 1.0, 1.0));
        c.upload(0, &solid(320, 180, red, 1));
        assert!(near(draw(&mut c, full, None, vec![]).0, red));
        assert_eq!(c.sources[0].copied, 0, "full size: no copies");
        assert!(near(draw(&mut c, small(4), None, vec![]).0, red));
        assert_eq!(c.sources[0].copied, 1);
        // The next picture: from that one, however small, and each time only as many as it needs.
        c.upload(0, &solid(320, 180, green, 2));
        assert!(near(draw(&mut c, small(8), None, vec![]).0, green), "the newest picture");
        assert_eq!(c.sources[0].copied, 2);
        assert!(near(draw(&mut c, small(4), None, vec![]).0, green) && near(draw(&mut c, full, None, vec![]).0, green));
        // Small only in the preview, and in its tile.
        c.upload(0, &solid(320, 180, white, 3));
        let r = draw(&mut c, full, Some(small(4)), vec![]);
        assert!(r.1.unwrap() > 250 && c.sources[0].copied == 2, "the preview: {r:?}");
        c.upload(0, &solid(320, 180, red, 4));
        assert_eq!(draw(&mut c, full, None, vec![0]).2.map(|r| r > 250), Some(true), "its tile");
        c.upload(0, &solid(320, 180, white, 5));
        // And in the vertical version.
        c.set_tall(Some((90, 160)), false);
        c.set_tall_frames(vec![TallFrame { source: 0, rect: [0.25, 0.25, 0.5, 0.1], focus: [0.5, 0.5], zoom: 1.0, alpha: 1.0, z: 1 }]);
        let t = c.render(&Layout::One(vec![full]), None, &[], 0, 0, &Wants { tall: true, ..Default::default() }).unwrap().tall.unwrap();
        let y = t.pixels.with_planes(|p| p.y[48 * p.y_stride + 45]);
        assert!(y > 230 && c.sources[0].copied > 0, "the vertical version: {y}");
    }

    /// The monitor and the colour of a file are the plain average of the
    /// pixels each of theirs covers, whichever way that's worked out.
    #[test]
    fn a_smaller_canvas_is_its_average() {
        let _gpu = super::test_gpu_turn();
        assert_eq!(canvas_reduction((3840, 2160), (1920, 1080)).0, 1.0);
        assert_eq!(canvas_reduction((3840, 2160), (960, 540)).0, 2.0);
        assert_eq!(canvas_reduction((1920, 1080), (1920, 1080)).0, 1.0);
        for dst in [(1280, 720), (854, 480), (426, 240)] {
            assert_eq!(canvas_reduction((1920, 1080), dst), reduction((1920, 1080), dst), "not a whole number of pairs");
        }
        for (w, k) in [(320, 2usize), (160, 4)] {
            let settings = CompositorSettings { canvas: (640, 360), background_rgb: [0, 0, 0], background_image: None, preview_width: w, thumb_width: 64 };
            let mut c = match Compositor::new(&settings) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("skipping GPU test: {e:#}");
                    return;
                }
            };
            // Greys that look like noise.
            let y: Vec<u8> = (0..640 * 360u32).map(|i| 16 + (i.wrapping_mul(2_654_435_761) >> 16) as u8 % 220).collect();
            c.add_source(640, 360);
            c.upload(0, &VideoFrame::new_nv12(640, 360, 0, y.clone(), vec![128; 640 * 180], 1));
            let full = PadState { x: 0, y: 0, w: 640, h: 360, alpha: 1.0, zorder: 1, crop: PadState::WHOLE };
            let (pw, ph, px) = c.render(&Layout::One(vec![full]), None, &[], 0, 0, &Wants { preview: true, ..Default::default() }).unwrap().preview.unwrap();
            assert_eq!((pw as usize, ph as usize), (640 / k, 360 / k));
            for (i, p) in px.chunks(4).enumerate() {
                let (x, row) = (i % pw as usize * k, i / pw as usize * k);
                let sum: f32 = (0..k * k).map(|j| (y[(row + j / k) * 640 + x + j % k] as f32 - 16.0) * 255.0 / 219.0).sum();
                assert!((p[0] as f32 - sum / (k * k) as f32).abs() <= 1.6, "{k} times smaller, at {x}, {row}: {} instead of {}", p[0], sum / (k * k) as f32);
            }
        }
    }

    /// A transition cut short: the next one starts from the very picture
    /// that was on screen, whichever kinds they are, a stinger's included,
    /// and one after another. Graphics aren't in it (they carry on on top).
    #[test]
    fn a_new_transition_starts_from_the_picture_on_screen() {
        use super::super::switcher::Switcher;
        let _gpu = super::test_gpu_turn();
        let settings = CompositorSettings { canvas: (320, 180), background_rgb: [0, 0, 0], background_image: None, preview_width: 160, thumb_width: 64 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        let colours = [(1.0, 0.0, 0.0), (0.0, 1.0, 0.0), (0.0, 0.0, 1.0), (1.0, 1.0, 1.0)];
        for (i, rgb) in colours.into_iter().enumerate() {
            c.add_source(64, 36);
            c.upload(i, &solid(64, 36, rgb, 1));
        }
        let names: Vec<String> = ["Red", "Green", "Blue", "White"].iter().map(|s| s.to_string()).collect();
        let p = crate::scene::presets(&names);
        let pip = p.iter().find(|s| s.name == "Picture in picture").unwrap();
        // (As the program's loop draws one.)
        let mut serial = 0;
        let mut draw = |c: &mut Compositor, l: &Layout| {
            if let Some(was) = l.to_keep() {
                c.keep_picture(was);
            }
            serial += 1;
            let r = c.render(l, None, &[], 0, serial, &Wants { program: true, clean: true, ..Default::default() }).unwrap();
            let whole = |f: VideoFrame| f.pixels.with_planes(|p| (0..180 * 320).map(|i| p.y[i / 320 * p.y_stride + i % 320]).chain((0..90 * 320).map(|i| p.uv[i / 320 * p.uv_stride + i % 320])).collect::<Vec<u8>>());
            let (program, clean) = (whole(r.program.unwrap()), whole(r.clean.unwrap()));
            assert_eq!(program, clean, "the program without graphics is the same");
            program
        };
        let far = |a: &[u8], b: &[u8]| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        let modes = [TransitionMode::Mix, TransitionMode::Wipe, TransitionMode::Push, TransitionMode::Dip];
        for first in modes {
            for second in modes {
                let sw = Switcher::new((320, 180), vec![16.0 / 9.0; 4], p[0].clone());
                // (Not minutes: Windows counts from when the PC started.)
                sw.take(p[1].clone(), first, 6_000);
                sw.skip(Duration::from_millis(2_100));
                sw.take(p[2].clone(), second, 3_600_000);
                let l = sw.layout();
                // (What was on screen, drawn as it was then.)
                let was = draw(&mut c, l.to_keep().expect("cut short"));
                let now = draw(&mut c, &l);
                assert!(far(&was, &now) <= 2, "{first:?} then {second:?}: {}", far(&was, &now));
                assert!(sw.layout().to_keep().is_none(), "kept once");
                let still = draw(&mut c, &sw.layout());
                assert!(far(&was, &still) <= 2, "and it goes on from there");
                // Back to the first before that has finished: from this one.
                sw.take(p[0].clone(), TransitionMode::Mix, 3_600_000);
                let again = draw(&mut c, &sw.layout());
                assert!(far(&was, &again) <= 3, "{first:?}, {second:?}, then a Mix: {}", far(&was, &again));
            }
        }
        // A frame gliding to its corner, cut short.
        let sw = Switcher::new((320, 180), vec![16.0 / 9.0; 4], p[1].clone());
        sw.take(pip.clone(), TransitionMode::Mix, 6_000);
        sw.skip(Duration::from_millis(2_400));
        sw.take(p[3].clone(), TransitionMode::Mix, 3_600_000);
        let l = sw.layout();
        let was = draw(&mut c, l.to_keep().unwrap());
        assert!(far(&was, &draw(&mut c, &l)) <= 2, "from the middle of a glide");
        // A stinger while a mix is going: the mix finishes under it.
        let sw = Switcher::new((320, 180), vec![16.0 / 9.0; 4], p[0].clone());
        sw.take(p[1].clone(), TransitionMode::Mix, 3_600_000);
        sw.take_stinger(p[2].clone(), 7_200_000_000_000, 3_600_000_000_000, 0);
        match sw.layout() {
            Layout::Stinger { under, .. } => assert!(matches!(*under, Layout::Two { .. }), "still mixing"),
            _ => panic!("a stinger"),
        }
        // A mix while a stinger is playing: from the stinger's picture.
        let half = |rgb: (f32, f32, f32), serial| solid(320, 180, rgb, serial);
        c.set_stinger(Some(&half((0.0, 1.0, 1.0), 9)), Matte::Solid);
        let playing = draw(&mut c, &sw.layout());
        sw.take(p[3].clone(), TransitionMode::Mix, 3_600_000);
        let l = sw.layout();
        assert!(!matches!(l, Layout::Stinger { .. }));
        assert!(far(&playing, &draw(&mut c, &l)) <= 2, "from the stinger's picture");
    }

    /// The border is as thick and the corners as round in every layout,
    /// whatever its frames' shape, and the same part of the picture in 4K as
    /// in 1080p.
    #[test]
    fn borders_are_the_same_in_every_layout() {
        let _gpu = super::test_gpu_turn();
        let names: Vec<String> = ["A", "B", "C", "D"].map(String::from).to_vec();
        let mut scenes = crate::scene::presets(&names);
        scenes.push(crate::scene::grid(4));
        for (canvas, wide, cut) in [((1280u32, 720u32), 6, 8), ((1920, 1080), 9, 12), ((3840, 2160), 18, 23)] {
            let settings = CompositorSettings { canvas, background_rgb: [0, 0, 0], background_image: None, preview_width: 160, thumb_width: 64 };
            let mut c = match Compositor::new(&settings) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("skipping GPU test: {e:#}");
                    return;
                }
            };
            for i in 0..4 {
                c.add_source(64, 36);
                c.upload(i, &solid(64, 36, (0.0, 0.0, 0.0), 1));
            }
            c.set_looks(&vec![SourceLook::default(); 4], &FrameStyle { corner_radius: 40.0, border_width: 9.0, shadow: 0.0, ..Default::default() });
            let mut seen = 0;
            for scene in &scenes {
                let states = crate::scene::compose(None, scene, 1.0, canvas, &[16.0 / 9.0; 4]);
                let top = states.iter().filter(|s| s.alpha > 0.5).max_by_key(|s| s.zorder).copied().unwrap();
                if top.w as u32 >= canvas.0 && top.h as u32 >= canvas.1 {
                    continue;
                }
                let r = c.render(&Layout::One(states), None, &[], 0, 0, &Wants { program: true, ..Default::default() }).unwrap();
                let (x, y) = ((top.x + top.w / 2) as usize, (top.y.max(0) + top.h / 2) as usize);
                let (left, up) = (top.x.max(0) as usize, top.y.max(0) as usize);
                let (thick, dark) = r.program.unwrap().pixels.with_planes(|p| {
                    let lit = |x: usize, y: usize| p.y[y * p.y_stride + x] > 125;
                    ((up..y).filter(|y| lit(x, *y)).count() as i32, (0..200).take_while(|i| !lit(left + i, up + i)).count() as i32)
                });
                assert!((thick - wide).abs() <= 1, "{} at {canvas:?}: {thick} instead of {wide}", scene.name);
                // How far in from the corner the border starts.
                assert!((dark - cut).abs() <= 1, "{} at {canvas:?}: cut {dark} instead of {cut}", scene.name);
                seen += 1;
            }
            assert!(seen >= 4, "{seen} layouts");
        }
    }

    /// Four cameras fill the vertical picture edge to edge: nothing behind
    /// them shows where they meet.
    #[test]
    fn vertical_tiles_meet_without_a_gap() {
        let _gpu = super::test_gpu_turn();
        let settings = CompositorSettings { canvas: (1920, 1080), background_rgb: [0, 0, 0], background_image: None, preview_width: 160, thumb_width: 64 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        for i in 0..4 {
            c.add_source(64, 36);
            c.upload(i, &solid(64, 36, (1.0, 1.0, 1.0), 1));
        }
        c.set_looks(&vec![SourceLook::default(); 4], &FrameStyle { corner_radius: 40.0, border_width: 0.0, shadow: 0.0, ..Default::default() });
        let (tw, th) = (540u32, 960u32);
        c.set_tall(Some((tw, th)), false);
        for n in 2..=4 {
            c.set_tall_frames(vertical::frames(&crate::scene::grid(n), crate::config::VerticalMode::Auto, None, tw as f32 / th as f32, &vec![([0.5, 0.5], 1.0); 4], &[]));
            let t = c.render(&Layout::One(Vec::new()), None, &[], 0, n as u64, &Wants { tall: true, ..Default::default() }).unwrap().tall.unwrap();
            let darkest = t.pixels.with_planes(|p| (0..th as usize).flat_map(|y| &p.y[y * p.y_stride..][..tw as usize]).copied().min().unwrap());
            assert!(darkest > 225, "{n} cameras: {darkest}");
        }
    }

    #[test]
    fn a_very_tall_background_fits_a_graphics_card() {
        assert_eq!(bg_size((1000, 20_000)), (205, 4096));
        assert_eq!(bg_size((4000, 3000)), (1920, 1440));
        assert_eq!(bg_size((30_000, 2)), (1920, 1));
        assert_eq!(bg_size((1920, 1080)), (1920, 1080));
    }

    /// Reading a LUT or a picture doesn't hold up the frames: the source
    /// keeps the look it had until it's here. One that can't be used is said
    /// once, and tried again only when it's chosen again.
    #[cfg(unix)]
    #[test]
    fn look_files_are_read_in_the_background() {
        let _gpu = super::test_gpu_turn();
        let settings = CompositorSettings { canvas: (320, 180), background_rgb: [0, 0, 0], background_image: None, preview_width: 160, thumb_width: 64 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        let dir = std::env::temp_dir().join(format!("cutaway-looks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Two LUTs: all red, and all green (from a "drive" that doesn't answer until it's written to).
        let cube = |rgb: &str| format!("LUT_3D_SIZE 2\n{}", format!("{rgb}\n").repeat(8));
        let (quick, slow) = (dir.join("quick.cube"), dir.join("slow.cube"));
        std::fs::write(&quick, cube("1 0 0")).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(&slow).status().is_ok_and(|s| s.success()));
        c.add_source(64, 36);
        c.upload(0, &solid(64, 36, (0.5, 0.5, 0.5), 1));
        let full = PadState { x: 0, y: 0, w: 320, h: 180, alpha: 1.0, zorder: 1, crop: PadState::WHOLE };
        let luma = |c: &mut Compositor| {
            let r = c.render(&Layout::One(vec![full]), None, &[], 0, 0, &Wants { program: true, ..Default::default() }).unwrap();
            r.program.unwrap().pixels.with_planes(|p| p.y[90 * p.y_stride + 160] as i32)
        };
        let of = |p: &std::path::Path| [SourceLook { lut: Some(p.to_path_buf()), ..Default::default() }];
        let (red, green) = (rgb_to_yuv(1.0, 0.0, 0.0).0 as i32, rgb_to_yuv(0.0, 1.0, 0.0).0 as i32);
        c.set_looks(&of(&quick), &FrameStyle::default());
        assert!(c.wait_for_looks(Duration::from_secs(30)).is_empty());
        assert!((luma(&mut c) - red).abs() <= 3);
        // The slow one: nothing waits for it, and the old look stays.
        c.set_looks(&of(&slow), &FrameStyle::default());
        assert!(c.take_loaded().is_empty() && !c.loader.waiting.is_empty(), "still reading");
        assert!((luma(&mut c) - red).abs() <= 3, "the look it had, meanwhile");
        std::fs::write(&slow, cube("0 1 0")).unwrap();
        assert!(c.wait_for_looks(Duration::from_secs(30)).is_empty());
        assert!((luma(&mut c) - green).abs() <= 3, "and then the new one");
        // One that isn't a LUT: said once, however often the look changes.
        let bad = dir.join("bad.cube");
        std::fs::write(&bad, "not a LUT").unwrap();
        c.set_looks(&of(&bad), &FrameStyle::default());
        assert_eq!(c.wait_for_looks(Duration::from_secs(30)).len(), 1);
        for k in 0..5 {
            let mut l = of(&bad);
            l[0].brightness = k as f32 * 0.01;
            c.set_looks(&l, &FrameStyle::default());
            assert!(c.loader.waiting.is_empty(), "not read again");
        }
        assert!(c.take_loaded().is_empty());
        // Put right, and chosen again: used.
        std::fs::write(&bad, cube("1 0 0")).unwrap();
        c.set_looks(&of(&bad), &FrameStyle::default());
        look_file_chosen(&bad);
        assert!(c.wait_for_looks(Duration::from_secs(30)).is_empty());
        assert!((luma(&mut c) - red).abs() <= 3);
        // Another source with the same LUT shares it.
        c.add_source(64, 36);
        let l = of(&bad)[0].clone();
        c.set_looks(&[l.clone(), l], &FrameStyle::default());
        assert!(c.loader.waiting.is_empty() && c.sources[1].lut.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A source that restarts shows its last picture until its first new one
    /// (whatever number that has), or until it has been gone too long.
    #[test]
    fn a_restarting_source_holds_its_picture_for_a_while() {
        let _gpu = super::test_gpu_turn();
        let settings = CompositorSettings { canvas: (320, 180), background_rgb: [0, 0, 0], background_image: None, preview_width: 160, thumb_width: 64 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        let full = PadState { x: 0, y: 0, w: 320, h: 180, alpha: 1.0, zorder: 1, crop: PadState::WHOLE };
        let luma = |c: &mut Compositor| {
            let r = c.render(&Layout::One(vec![full]), None, &[], 0, 0, &Wants { program: true, ..Default::default() }).unwrap();
            r.program.unwrap().pixels.with_planes(|p| p.y[90 * p.y_stride + 160] as i32)
        };
        let (white, grey) = (rgb_to_yuv(1.0, 1.0, 1.0).0 as i32, rgb_to_yuv(0.5, 0.5, 0.5).0 as i32);
        c.add_source(64, 36);
        // (It hadn't shown anything yet: nothing to hold.)
        c.set_lineup(&[None], &[Some(0)], &[(64, 36)]);
        assert!(luma(&mut c) <= 17);
        c.upload(0, &solid(64, 36, (1.0, 1.0, 1.0), 1));
        c.set_lineup(&[None], &[Some(0)], &[(128, 72)]);
        assert!((luma(&mut c) - white).abs() <= 3, "its last picture");
        c.upload(0, &solid(128, 72, (0.5, 0.5, 0.5), 1));
        assert!((luma(&mut c) - grey).abs() <= 3, "its first new one, though it's number 1 as well");
        // The same size, too.
        c.set_lineup(&[None], &[Some(0)], &[(128, 72)]);
        c.upload(0, &solid(128, 72, (1.0, 1.0, 1.0), 1));
        assert!((luma(&mut c) - white).abs() <= 3);
        // It never comes back.
        c.set_lineup(&[None], &[Some(0)], &[(128, 72)]);
        // (Changed again before it's back: the time goes on from the first.)
        let until = c.sources[0].held_until;
        c.set_lineup(&[None], &[Some(0)], &[(64, 36)]);
        assert!(c.sources[0].held_until == until && (luma(&mut c) - white).abs() <= 3, "still its last picture");
        c.sources[0].held_until = Some(Instant::now());
        assert!(luma(&mut c) <= 17, "the background after a while");
        // One that was lost already, or a new one, starts empty.
        c.upload(0, &solid(128, 72, (1.0, 1.0, 1.0), 2));
        c.set_lineup(&[None], &[None], &[(128, 72)]);
        assert!(luma(&mut c) <= 17);
    }

    /// A white logo with black where it's see-through, made smaller over
    /// grey: no pixel darker than the grey (audit M9), and white
    /// still white.
    #[test]
    fn logos_have_no_dark_edge() {
        let _gpu = super::test_gpu_turn();
        let settings = CompositorSettings { canvas: (320, 180), background_rgb: [128, 128, 128], background_image: None, preview_width: 160, thumb_width: 64 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        let img = image::RgbaImage::from_fn(300, 300, |x, y| {
            let d = ((x as f32 - 150.0).powi(2) + (y as f32 - 150.0).powi(2)).sqrt();
            let a = (120.5 - d).clamp(0.0, 1.0) * 255.0;
            if a > 0.0 { image::Rgba([255, 255, 255, a as u8]) } else { image::Rgba([0, 0, 0, 0]) }
        });
        let g = GraphicLayer { key: (0, 1), image: Arc::new(crate::engine::graphics::multiply(img)), rect: [0.21, 0.13, 0.25, 0.25 * 16.0 / 9.0], alpha: 1.0, stream_only: false, uv: [0.0, 0.0, 1.0, 1.0] };
        let r = c.render(&Layout::One(Vec::new()), None, std::slice::from_ref(&g), 0, 0, &Wants { program: true, ..Default::default() }).unwrap();
        let (least, most) = r.program.unwrap().pixels.with_planes(|p| {
            let seen = || p.y.chunks(p.y_stride).flat_map(|row| &row[..320]);
            (*seen().min().unwrap(), *seen().max().unwrap())
        });
        let grey = rgb_to_yuv(128.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0).0;
        assert!(least + 2 >= grey && most >= 233, "darkest {least} on {grey}, brightest {most}");
    }

    /// Sources moved, removed and added while it runs keep their pictures.
    #[test]
    fn keeps_pictures_when_sources_move() {
        let _gpu = super::test_gpu_turn();
        let settings = CompositorSettings { canvas: (320, 180), background_rgb: [0, 0, 0], background_image: None, preview_width: 160, thumb_width: 64 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        c.add_source(64, 36);
        c.add_source(64, 36);
        c.add_source(64, 36);
        c.upload(0, &solid(64, 36, (1.0, 0.0, 0.0), 1));
        c.upload(1, &solid(64, 36, (0.0, 1.0, 0.0), 1));
        c.upload(2, &solid(64, 36, (0.0, 0.0, 1.0), 1));
        // The first goes, the others move up, a new one joins at the end.
        c.set_lineup(&[Some(1), Some(2), None], &[Some(1), Some(2), None], &[(64, 36), (64, 36), (128, 72)]);
        let full = PadState { x: 0, y: 0, w: 320, h: 180, alpha: 1.0, zorder: 1, crop: PadState::WHOLE };
        let draw = |c: &mut Compositor, which: usize| {
            let mut states = vec![PadState::HIDDEN; 3];
            states[which] = full;
            let r = c.render(&Layout::One(states), None, &[], 0, 0, &Wants { program: true, ..Default::default() }).unwrap();
            r.program.unwrap().pixels.with_planes(|pl| (pl.y[90 * pl.y_stride + 160], pl.uv[45 * pl.uv_stride + 160], pl.uv[45 * pl.uv_stride + 161]))
        };
        let near = |a: (u8, u8, u8), b: (u8, u8, u8)| (a.0 as i32 - b.0 as i32).abs() <= 3 && (a.1 as i32 - b.1 as i32).abs() <= 3 && (a.2 as i32 - b.2 as i32).abs() <= 3;
        assert!(near(draw(&mut c, 0), rgb_to_yuv(0.0, 1.0, 0.0)), "green is first now");
        assert!(near(draw(&mut c, 1), rgb_to_yuv(0.0, 0.0, 1.0)), "blue second");
        // The new one shows nothing until its first picture, then that.
        assert!(near(draw(&mut c, 2), rgb_to_yuv(0.0, 0.0, 0.0)), "new: background until it sends");
        c.upload(2, &solid(128, 72, (1.0, 1.0, 1.0), 5));
        assert!(near(draw(&mut c, 2), rgb_to_yuv(1.0, 1.0, 1.0)));
    }

    /// A frame showing only part of its picture (filled or zoomed in a
    /// scene) samples just that part.
    #[test]
    fn draws_part_of_a_picture() {
        let _gpu = super::test_gpu_turn();
        let settings = CompositorSettings { canvas: (320, 180), background_rgb: [0, 0, 0], background_image: None, preview_width: 160, thumb_width: 64 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        // Left half red, right half green.
        let (w, h) = (64u32, 36u32);
        let (red, green) = (rgb_to_yuv(1.0, 0.0, 0.0), rgb_to_yuv(0.0, 1.0, 0.0));
        let mut y = vec![0u8; (w * h) as usize];
        let mut uv = vec![0u8; (w * h / 2) as usize];
        for row in 0..h as usize {
            for x in 0..w as usize {
                let c = if x < w as usize / 2 { red } else { green };
                y[row * w as usize + x] = c.0;
                if row % 2 == 0 && x % 2 == 0 {
                    uv[(row / 2) * w as usize + x] = c.1;
                    uv[(row / 2) * w as usize + x + 1] = c.2;
                }
            }
        }
        let a = c.add_source(w, h);
        c.upload(a, &VideoFrame::new_nv12(w, h, 0, y, uv, 1));
        let at = |c: &mut Compositor, crop: [f32; 4], x: usize| {
            let st = PadState { x: 0, y: 0, w: 320, h: 180, alpha: 1.0, zorder: 1, crop };
            let r = c.render(&Layout::One(vec![st]), None, &[], 0, 0, &Wants { program: true, ..Default::default() }).unwrap();
            r.program.unwrap().pixels.with_planes(|pl| (pl.y[90 * pl.y_stride + x], pl.uv[45 * pl.uv_stride + x / 2 * 2], pl.uv[45 * pl.uv_stride + x / 2 * 2 + 1]))
        };
        let near = |a: (u8, u8, u8), b: (u8, u8, u8)| (a.0 as i32 - b.0 as i32).abs() <= 4 && (a.1 as i32 - b.1 as i32).abs() <= 4 && (a.2 as i32 - b.2 as i32).abs() <= 4;
        assert!(near(at(&mut c, PadState::WHOLE, 40), red) && near(at(&mut c, PadState::WHOLE, 280), green), "whole picture: red then green");
        assert!(near(at(&mut c, [0.5, 0.0, 1.0, 1.0], 40), green), "right half only: all green {:?}", at(&mut c, [0.5, 0.0, 1.0, 1.0], 40));
        assert!(near(at(&mut c, [0.0, 0.0, 0.5, 1.0], 280), red), "left half only: all red");
    }

    /// The vertical version: the scene's tall layout, each source cropped
    /// to its framing, over everything the program has (fade to black too).
    #[test]
    fn draws_the_vertical_version() {
        let _gpu = super::test_gpu_turn();
        use crate::config::VerticalMode;
        let settings = CompositorSettings { canvas: (320, 180), background_rgb: [0, 0, 0], background_image: None, preview_width: 160, thumb_width: 64 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        let a = c.add_source(64, 36);
        let b = c.add_source(64, 36);
        // Source a: white on the left half, black on the right.
        let (wy, wu, wv) = rgb_to_yuv(1.0, 1.0, 1.0);
        let (ky, _, _) = rgb_to_yuv(0.0, 0.0, 0.0);
        let y: Vec<u8> = (0..64 * 36).map(|i| if i % 64 < 32 { wy } else { ky }).collect();
        let uv: Vec<u8> = (0..64 * 18).flat_map(|_| [wu, wv]).collect();
        c.upload(a, &VideoFrame::new_nv12(64, 36, 0, y, uv, 1));
        c.upload(b, &solid(64, 36, (0.0, 1.0, 0.0), 1));
        let (tw, th) = (90u32, 160u32);
        c.set_tall(Some((tw, th)), true);
        let px = |f: &VideoFrame, x: usize, y: usize| -> (u8, u8, u8) {
            f.pixels.with_planes(|pl| (pl.y[y * pl.y_stride + x], pl.uv[(y / 2) * pl.uv_stride + (x / 2) * 2], pl.uv[(y / 2) * pl.uv_stride + (x / 2) * 2 + 1]))
        };
        let near = |a: (u8, u8, u8), b: (u8, u8, u8)| (a.0 as i32 - b.0 as i32).abs() <= 6 && (a.1 as i32 - b.1 as i32).abs() <= 6 && (a.2 as i32 - b.2 as i32).abs() <= 6;
        let scenes = crate::scene::presets(&["A".to_string(), "B".to_string()]);
        let sbs = scenes.iter().find(|s| s.name == "2 cameras").unwrap();
        let wants = Wants { tall: true, tall_preview: true, ..Default::default() };
        let tall = |c: &mut Compositor, scene: &crate::scene::Scene, focus: f32| {
            let framing = vec![([focus, 0.5], 1.0); 2];
            c.set_tall_frames(vertical::frames(scene, VerticalMode::Auto, None, tw as f32 / th as f32, &framing, &[]));
            c.render(&Layout::One(Vec::new()), None, &[], 0, 1, &wants).unwrap()
        };
        // Side by side becomes a over b.
        let r = tall(&mut c, sbs, 0.0);
        let t = r.tall.unwrap();
        assert_eq!((t.width, t.height), (tw, th));
        assert!(near(px(&t, 45, 40), rgb_to_yuv(1.0, 1.0, 1.0)), "a on top, framed left: white {:?}", px(&t, 45, 40));
        assert!(near(px(&t, 45, 120), rgb_to_yuv(0.0, 1.0, 0.0)), "b below: green {:?}", px(&t, 45, 120));
        let (pw, ph, rgba) = r.tall_preview.unwrap();
        assert_eq!((ph, rgba.len()), (90, (pw * ph * 4) as usize), "as tall as the program monitor");
        // Framed right: a's black half.
        let t = tall(&mut c, sbs, 1.0).tall.unwrap();
        assert!(near(px(&t, 45, 40), rgb_to_yuv(0.0, 0.0, 0.0)), "framed right: black {:?}", px(&t, 45, 40));
        // A full-screen scene fills it; faded to black, it's black.
        let t = tall(&mut c, &scenes[1], 0.5).tall.unwrap();
        assert!(near(px(&t, 45, 20), rgb_to_yuv(0.0, 1.0, 0.0)) && near(px(&t, 45, 150), rgb_to_yuv(0.0, 1.0, 0.0)));
        c.set_black(1.0);
        let t = tall(&mut c, &scenes[1], 0.5).tall.unwrap();
        assert!(near(px(&t, 45, 80), rgb_to_yuv(0.0, 0.0, 0.0)), "faded: {:?}", px(&t, 45, 80));
        c.set_black(0.0);
        // Off: nothing more.
        c.set_tall(None, true);
        assert!(tall(&mut c, sbs, 0.0).tall.is_none());
    }

    #[test]
    fn colour_luts_and_fade_to_black() {
        let _gpu = super::test_gpu_turn();
        let settings = CompositorSettings { canvas: (320, 180), background_rgb: [0, 0, 0], background_image: None, preview_width: 160, thumb_width: 64 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        let a = c.add_source(64, 36);
        c.upload(a, &solid(64, 36, (1.0, 0.0, 0.0), 1));
        // A LUT that swaps red and green.
        let n = 9;
        let mut cube = format!("TITLE \"swap\"\nLUT_3D_SIZE {n}\n");
        for b in 0..n {
            for g in 0..n {
                for r in 0..n {
                    let f = |i: usize| i as f32 / (n - 1) as f32;
                    cube.push_str(&format!("{} {} {}\n", f(g), f(r), f(b)));
                }
            }
        }
        let path = std::env::temp_dir().join(format!("cutaway-swap-{}.cube", std::process::id()));
        std::fs::write(&path, cube).unwrap();
        let states = [PadState { x: 0, y: 0, w: 320, h: 180, alpha: 1.0, zorder: 1, crop: PadState::WHOLE }];
        let px = |f: &VideoFrame, x: usize, y: usize| -> (u8, u8, u8) {
            f.pixels.with_planes(|pl| (pl.y[y * pl.y_stride + x], pl.uv[(y / 2) * pl.uv_stride + (x / 2) * 2], pl.uv[(y / 2) * pl.uv_stride + (x / 2) * 2 + 1]))
        };
        let near = |a: (u8, u8, u8), b: (u8, u8, u8), tol: i32| (a.0 as i32 - b.0 as i32).abs() <= tol && (a.1 as i32 - b.1 as i32).abs() <= tol && (a.2 as i32 - b.2 as i32).abs() <= tol;
        let wants = || Wants { program: true, ..Default::default() };
        let render = |c: &mut Compositor| c.render(&Layout::One(states.to_vec()), None, &[], 0, 0, &wants()).unwrap().program.unwrap();

        c.set_looks(&[SourceLook { lut: Some(path.clone()), ..Default::default() }], &FrameStyle::default());
        let problems = c.wait_for_looks(Duration::from_secs(30));
        assert!(problems.is_empty(), "{problems:?}");
        let p = render(&mut c);
        assert!(near(px(&p, 100, 100), rgb_to_yuv(0.0, 1.0, 0.0), 4), "red through the LUT is green: {:?}", px(&p, 100, 100));
        // Half strength: halfway between.
        c.set_looks(&[SourceLook { lut: Some(path.clone()), lut_strength: 0.5, ..Default::default() }], &FrameStyle::default());
        let p = render(&mut c);
        assert!(near(px(&p, 100, 100), rgb_to_yuv(0.5, 0.5, 0.0), 4), "{:?}", px(&p, 100, 100));
        // A broken LUT is reported, and the picture is untouched.
        let bad = path.with_extension("bad.cube");
        std::fs::write(&bad, "LUT_3D_SIZE 4\n0 0 0\n").unwrap();
        c.set_looks(&[SourceLook { lut: Some(bad.clone()), ..Default::default() }], &FrameStyle::default());
        let problems = c.wait_for_looks(Duration::from_secs(30));
        assert_eq!(problems.len(), 1);
        let p = render(&mut c);
        assert!(near(px(&p, 100, 100), rgb_to_yuv(1.0, 0.0, 0.0), 4));
        // Fade to black: halfway, then all the way.
        c.set_black(0.5);
        let p = render(&mut c);
        assert!(near(px(&p, 100, 100), rgb_to_yuv(0.5, 0.0, 0.0), 4), "half black: {:?}", px(&p, 100, 100));
        c.set_black(1.0);
        let p = render(&mut c);
        assert!(near(px(&p, 100, 100), rgb_to_yuv(0.0, 0.0, 0.0), 2), "black: {:?}", px(&p, 100, 100));
        c.set_black(0.0);
        let p = render(&mut c);
        assert!(near(px(&p, 100, 100), rgb_to_yuv(1.0, 0.0, 0.0), 4));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(&bad);
    }

    #[test]
    fn draws_a_stinger_over_the_program() {
        let _gpu = super::test_gpu_turn();
        let settings = CompositorSettings { canvas: (320, 180), background_rgb: [0, 0, 255], background_image: None, preview_width: 320, thumb_width: 64 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        let a = c.add_source(64, 36);
        c.upload(a, &solid(64, 36, (1.0, 0.0, 0.0), 1)); // red
        // A stinger twice as wide: green picture | matte (white top, black bottom).
        let (w, h) = (128u32, 36u32);
        let (gy, gu, gv) = rgb_to_yuv(0.0, 1.0, 0.0);
        let mut y = vec![0u8; (w * h) as usize];
        let mut uv = vec![128u8; (w * h / 2) as usize];
        for r in 0..h as usize {
            for col in 0..w as usize {
                y[r * w as usize + col] = if col < 64 { gy } else if r < 18 { 235 } else { 16 };
            }
        }
        for r in 0..(h / 2) as usize {
            for col in 0..32 {
                uv[r * w as usize + col * 2] = gu;
                uv[r * w as usize + col * 2 + 1] = gv;
            }
        }
        let sting = VideoFrame::new_nv12(w, h, 0, y, uv, 7);
        let rgb = |r: &Rendered, x: usize, y: usize| -> [u8; 3] {
            let (w, _, d) = r.preview.as_ref().unwrap();
            let i = (y * *w as usize + x) * 4;
            [d[i], d[i + 1], d[i + 2]]
        };
        let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(x, y)| (*x as i32 - y as i32).abs() <= 12);
        let wants = Wants { preview: true, ..Default::default() };
        let full = PadState { x: 0, y: 0, w: 320, h: 180, alpha: 1.0, zorder: 2, crop: PadState::WHOLE };
        let layout = Layout::Stinger { under: Box::new(Layout::One(vec![full])), elapsed: 0 };
        let (green, red) = ([0, 255, 0], [255, 0, 0]);

        c.set_stinger(Some(&sting), Matte::Right);
        let r = c.render(&layout, None, &[], 0, 1, &wants).unwrap();
        assert!(near(rgb(&r, 100, 30), green), "matte white: the stinger {:?}", rgb(&r, 100, 30));
        assert!(near(rgb(&r, 100, 150), red), "matte black: the program {:?}", rgb(&r, 100, 150));
        assert!(near(rgb(&r, 300, 30), green), "the picture fills the screen {:?}", rgb(&r, 300, 30));

        c.set_stinger(Some(&sting), Matte::Solid);
        let r = c.render(&layout, None, &[], 0, 2, &wants).unwrap();
        assert!(near(rgb(&r, 60, 150), green), "solid covers {:?}", rgb(&r, 60, 150));

        c.set_stinger(Some(&sting), Matte::Black);
        let r = c.render(&layout, None, &[], 0, 3, &wants).unwrap();
        assert!(near(rgb(&r, 60, 150), green), "bright shows {:?}", rgb(&r, 60, 150));
        assert!(near(rgb(&r, 300, 150), red), "black is see-through {:?}", rgb(&r, 300, 150));

        // No picture this time, or not a stinger layout: just the program.
        c.set_stinger(None, Matte::Right);
        let r = c.render(&layout, None, &[], 0, 4, &wants).unwrap();
        assert!(near(rgb(&r, 100, 30), red));
        c.set_stinger(Some(&sting), Matte::Right);
        let r = c.render(&Layout::One(vec![full]), None, &[], 0, 5, &wants).unwrap();
        assert!(near(rgb(&r, 100, 30), red));
    }

    fn half_and_half(w: u32, h: u32, left: (f32, f32, f32), right: (f32, f32, f32)) -> VideoFrame {
        let (yl, ul, vl) = rgb_to_yuv(left.0, left.1, left.2);
        let (yr, ur, vr) = rgb_to_yuv(right.0, right.1, right.2);
        let mut y = vec![0u8; (w * h) as usize];
        let mut uv = vec![0u8; (w * h / 2) as usize];
        for r in 0..h as usize {
            for c in 0..w as usize {
                y[r * w as usize + c] = if c < w as usize / 2 { yl } else { yr };
            }
        }
        for r in 0..(h / 2) as usize {
            for c in 0..(w / 2) as usize {
                let (u, v) = if c < w as usize / 4 { (ul, vl) } else { (ur, vr) };
                uv[r * w as usize + c * 2] = u;
                uv[r * w as usize + c * 2 + 1] = v;
            }
        }
        VideoFrame::new_nv12(w, h, 0, y, uv, 1)
    }

    #[test]
    fn styles_keys_transitions_and_graphics() {
        let _gpu = super::test_gpu_turn();
        let settings = CompositorSettings { canvas: (320, 180), background_rgb: [0, 0, 255], background_image: None, preview_width: 320, thumb_width: 64 };
        let mut c = match Compositor::new(&settings) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping GPU test: {e:#}");
                return;
            }
        };
        let a = c.add_source(64, 36);
        let b = c.add_source(64, 36);
        c.upload(a, &half_and_half(64, 36, (1.0, 0.0, 0.0), (1.0, 1.0, 0.0))); // red | yellow
        c.upload(b, &solid(64, 36, (0.0, 1.0, 0.0), 1)); // green
        let rgb = |r: &Rendered, x: usize, y: usize| -> [u8; 3] {
            let (w, _, d) = r.preview.as_ref().unwrap();
            let i = (y * *w as usize + x) * 4;
            [d[i], d[i + 1], d[i + 2]]
        };
        let near = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(x, y)| (*x as i32 - y as i32).abs() <= 12);
        let wants = Wants { preview: true, ..Default::default() };
        let full = PadState { x: 0, y: 0, w: 320, h: 180, alpha: 1.0, zorder: 2, crop: PadState::WHOLE };
        let hidden = PadState { alpha: 0.0, ..PadState::HIDDEN };
        let pip = PadState { x: 160, y: 90, w: 128, h: 72, alpha: 1.0, zorder: 3, crop: PadState::WHOLE };

        // Mirror: yellow on the left.
        let mut looks = vec![SourceLook { mirror: true, ..Default::default() }, SourceLook::default()];
        c.set_looks(&looks, &FrameStyle::default());
        let r = c.render(&Layout::One(vec![full, hidden]), None, &[], 0, 1, &wants).unwrap();
        assert!(near(rgb(&r, 40, 90), [255, 255, 0]), "mirrored: {:?}", rgb(&r, 40, 90));
        // Crop the right half away: all red, stretched to the frame.
        looks[0] = SourceLook { crop_right: 45.0, ..Default::default() };
        c.set_looks(&looks, &FrameStyle::default());
        let r = c.render(&Layout::One(vec![full, hidden]), None, &[], 0, 2, &wants).unwrap();
        assert!(near(rgb(&r, 250, 90), [255, 0, 0]), "cropped: {:?}", rgb(&r, 250, 90));
        // Saturation 0: grey.
        looks[0] = SourceLook { saturation: 0.0, ..Default::default() };
        c.set_looks(&looks, &FrameStyle::default());
        let r = c.render(&Layout::One(vec![full, hidden]), None, &[], 0, 3, &wants).unwrap();
        let g = rgb(&r, 40, 90);
        assert!((g[0] as i32 - g[1] as i32).abs() < 4 && (g[1] as i32 - g[2] as i32).abs() < 4, "grey: {g:?}");

        // Rounded corners, border and shadow on a picture-in-picture.
        looks[0] = SourceLook::default();
        let style = FrameStyle { corner_radius: 16.0, border_width: 4.0, border_color: "#ffffff".into(), shadow: 1.0, for_1080: false };
        c.set_looks(&looks, &style);
        let r = c.render(&Layout::One(vec![full, pip]), None, &[], 0, 4, &wants).unwrap();
        let corner = rgb(&r, 161, 91);
        assert!(!near(corner, [255, 255, 255]) && !near(corner, [0, 255, 0]) && corner[0] > 200, "corner is rounded off: {corner:?}");
        assert!(near(rgb(&r, 224, 91), [255, 255, 255]), "border: {:?}", rgb(&r, 224, 91));
        assert!(near(rgb(&r, 224, 120), [0, 255, 0]), "inside: {:?}", rgb(&r, 224, 120));
        // Chroma key on the green source: the picture below shows through.
        looks[1] = SourceLook { chroma_key: true, key_color: "#00ff00".into(), ..Default::default() };
        c.set_looks(&looks, &FrameStyle::default());
        let r = c.render(&Layout::One(vec![full, pip]), None, &[], 0, 5, &wants).unwrap();
        assert!(near(rgb(&r, 200, 120), [255, 0, 0]) || near(rgb(&r, 200, 120), [255, 255, 0]), "keyed: {:?}", rgb(&r, 200, 120));
        // Background removal: green full screen over red|yellow, with a
        // person mask covering only its right half.
        looks[1] = SourceLook { remove_background: true, ..Default::default() };
        c.set_looks(&looks, &FrameStyle::default());
        let full_top = PadState { zorder: 3, ..full };
        let r = c.render(&Layout::One(vec![full, full_top]), None, &[], 0, 50, &wants).unwrap();
        assert!(near(rgb(&r, 40, 90), [0, 255, 0]), "no mask yet: whole picture: {:?}", rgb(&r, 40, 90));
        let mask = crate::platform::vision::Mask { width: 16, height: 8, data: (0..128).map(|i| if i % 16 < 8 { 0 } else { 255 }).collect() };
        c.upload_mask(b, 7, &mask);
        let r = c.render(&Layout::One(vec![full, full_top]), None, &[], 0, 51, &wants).unwrap();
        assert!(near(rgb(&r, 40, 90), [255, 0, 0]), "background removed: {:?}", rgb(&r, 40, 90));
        assert!(near(rgb(&r, 280, 90), [0, 255, 0]), "person kept: {:?}", rgb(&r, 280, 90));
        c.clear_mask(b);
        let r = c.render(&Layout::One(vec![full, full_top]), None, &[], 0, 52, &wants).unwrap();
        assert!(near(rgb(&r, 40, 90), [0, 255, 0]), "mask cleared: {:?}", rgb(&r, 40, 90));
        // Blurred instead: its own (green) background, not what's below.
        c.upload_mask(b, 8, &mask);
        looks[1] = SourceLook { remove_background: true, background: BackgroundMode::Blur, ..Default::default() };
        c.set_looks(&looks, &FrameStyle::default());
        let r = c.render(&Layout::One(vec![full, full_top]), None, &[], 0, 53, &wants).unwrap();
        assert!(near(rgb(&r, 40, 90), [0, 255, 0]), "background blurred: {:?}", rgb(&r, 40, 90));
        // Swapped for a picture.
        let pic = std::env::temp_dir().join(format!("cutaway-bg-test-{}.png", std::process::id()));
        image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 255, 255])).save(&pic).unwrap();
        looks[1] = SourceLook { remove_background: true, background: BackgroundMode::Replace, background_image: Some(pic.clone()), ..Default::default() };
        c.set_looks(&looks, &FrameStyle::default());
        assert!(c.wait_for_looks(Duration::from_secs(30)).is_empty());
        let r = c.render(&Layout::One(vec![full, full_top]), None, &[], 0, 54, &wants).unwrap();
        assert!(near(rgb(&r, 40, 90), [255, 0, 255]), "background replaced: {:?}", rgb(&r, 40, 90));
        assert!(near(rgb(&r, 280, 90), [0, 255, 0]), "person kept: {:?}", rgb(&r, 280, 90));
        let _ = std::fs::remove_file(&pic);
        looks[1].background_image = Some(std::path::PathBuf::from("/nowhere/at/all.png"));
        c.set_looks(&looks, &FrameStyle::default());
        assert_eq!(c.wait_for_looks(Duration::from_secs(30)).len(), 1, "a missing picture is reported");
        let r = c.render(&Layout::One(vec![full, full_top]), None, &[], 0, 55, &wants).unwrap();
        assert!(near(rgb(&r, 40, 90), [0, 255, 0]), "blurred meanwhile: {:?}", rgb(&r, 40, 90));
        c.clear_mask(b);

        // Wipe halfway, travelling right: the new scene (green) on the left.
        c.set_looks(&[SourceLook::default(), SourceLook::default()], &FrameStyle::default());
        let full_b = PadState { zorder: 2, ..full };
        let two = |mode, t| Layout::Two { from: vec![full, hidden], to: vec![hidden, full_b], mode, t, direction: [1.0, 0.0], dip: [0.0, 0.0, 0.0] };
        let r = c.render(&two(TransitionMode::Wipe, 0.5), None, &[], 0, 6, &wants).unwrap();
        assert!(near(rgb(&r, 40, 90), [0, 255, 0]) && near(rgb(&r, 300, 90), [255, 255, 0]), "wipe: {:?} {:?}", rgb(&r, 40, 90), rgb(&r, 300, 90));
        // Dip halfway: black.
        let r = c.render(&two(TransitionMode::Dip, 0.5), None, &[], 0, 7, &wants).unwrap();
        assert!(near(rgb(&r, 160, 90), [0, 0, 0]), "dip: {:?}", rgb(&r, 160, 90));
        // Push halfway (new scene comes in from the left): old red/yellow
        // picture's left half now fills the right half.
        let r = c.render(&two(TransitionMode::Push, 0.5), None, &[], 0, 8, &wants).unwrap();
        assert!(near(rgb(&r, 40, 90), [0, 255, 0]) && near(rgb(&r, 200, 90), [255, 0, 0]), "push: {:?} {:?}", rgb(&r, 40, 90), rgb(&r, 200, 90));

        // A graphic on top, and the preview bus showing another scene.
        let img = image::RgbaImage::from_pixel(32, 16, image::Rgba([255, 0, 255, 255]));
        let g = GraphicLayer { key: (0, 1), image: Arc::new(img), rect: [0.5, 0.5, 0.25, 0.25], alpha: 1.0, stream_only: false, uv: [0.0, 0.0, 1.0, 1.0] };
        let wants = Wants { preview: true, preview_bus: true, ..Default::default() };
        let r = c.render(&Layout::One(vec![full, hidden]), Some(&[hidden, full_b]), std::slice::from_ref(&g), 0, 9, &wants).unwrap();
        assert!(near(rgb(&r, 200, 110), [255, 0, 255]), "graphic: {:?}", rgb(&r, 200, 110));
        // A stream-only graphic (captions): on the stream, not the program.
        let green = image::RgbaImage::from_pixel(32, 16, image::Rgba([0, 255, 0, 255]));
        let cap = GraphicLayer { key: (9, 1), image: Arc::new(green), rect: [0.0, 0.0, 0.25, 0.25], alpha: 1.0, stream_only: true, uv: [0.0, 0.0, 1.0, 1.0] };
        let wants2 = Wants { program: true, stream: Some((160, 90)), ..Default::default() };
        let r2 = c.render(&Layout::One(vec![full, hidden]), None, std::slice::from_ref(&cap), 0, 10, &wants2).unwrap();
        let luma = |f: &VideoFrame, x: usize, y: usize| f.pixels.with_planes(|p| p.y[y * p.y_stride + x]);
        let (p, st) = (r2.program.unwrap(), r2.stream.unwrap());
        // Green (luma ~173) on the stream only; elsewhere they match.
        let (s1, p1) = (luma(&st, 10, 5) as i32, luma(&p, 20, 10) as i32);
        assert!((s1 - 173).abs() < 12 && (p1 - 173).abs() > 30, "stream {s1} program {p1}");
        let (s2, p2) = (luma(&st, 120, 60) as i32, luma(&p, 240, 120) as i32);
        assert!((s2 - p2).abs() < 10, "stream {s2} program {p2}");
        // The program without graphics, drawn alongside: no magenta box.
        let wants3 = Wants { program: true, clean: true, ..Default::default() };
        for (layout, serial) in [(Layout::One(vec![full, hidden]), 11), (two(TransitionMode::Mix, 0.5), 12)] {
            let r3 = c.render(&layout, None, std::slice::from_ref(&g), 0, serial, &wants3).unwrap();
            let (p, cl) = (r3.program.unwrap(), r3.clean.unwrap());
            let (gp, gc) = (luma(&p, 200, 110) as i32, luma(&cl, 200, 110) as i32);
            assert!((gp - gc).abs() > 20, "graphic only on the program: {gp} vs {gc}");
            let (op, oc) = (luma(&p, 40, 40) as i32, luma(&cl, 40, 40) as i32);
            assert!((op - oc).abs() < 6, "the rest the same: {op} vs {oc}");
        }
        let (bw, _, bus) = r.preview_bus.as_ref().unwrap();
        let i = (20 * *bw as usize + 20) * 4;
        assert!(bus[i] < 20 && bus[i + 1] > 235, "preview bus shows green: {:?}", &bus[i..i + 3]);
        if let Ok(dir) = std::env::var("CUTAWAY_DUMP") {
            let (w, h, d) = r.preview.unwrap();
            image::RgbaImage::from_raw(w, h, d).unwrap().save(format!("{dir}/compositor.png")).unwrap();
        }
    }
}
