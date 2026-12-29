//! ShinScan image engine: the 16-bit scan buffer, tone and view parameters, the WGSL shaders
//! that develop the image and build its histogram on the GPU, and the CPU mirror of the same
//! maths for saving full-resolution output. No UI or wgpu dependency.

mod apart;
pub mod book;
mod cards;
mod curve;
mod develop;
mod dust;
pub mod document;
mod filters;
mod huffman;
pub mod icc;
pub mod isrd;
mod items;
pub mod jbig2;
pub mod mrc;
mod profile;
pub use profile::{ItemProfile, deepen_receipt, fit_profile, fit_scan};
mod pack;
mod tiff_rows;
mod wide;
mod marks;
mod io;
mod jpeg;
pub mod meta;
pub mod native;
pub mod orient;
pub mod page;
mod pixels;
mod planes;
pub mod resample;
mod runs;
pub mod sampler;

pub use sampler::auto as auto_levels;
pub use develop::{
    DevelopedCropAnalysis, FilmProfile, analyze_developed_crop_8bit, develop_crop_rows_rgb16, develop_pre_levels,
    develop_px, develop_rgb16, histogram, is_developed_crop_gray8, is_developed_crop_gray16,
};
pub use io::{
    load_packed, load_tiff_native, load_tiff_native_page, load_tiff_native_pages, png_facts,
    tiff_page_count, JPEG_QUALITY, MasterFormat, OcrLine, OcrPage, OcrWord, PDF_JPEG_QUALITY,
    PdfColorSpace, PdfPage, PdfPicture, PdfSheet, PdfStreamWriter, PdfTextOverlay, TiffStreamWriter,
    crc32_bytes, crc32_file, inspect_master_native, inspect_master_rgba16, load_master_native,
    save_jpeg, save_jpeg_mode, save_jpeg_streamed, save_jpeg_streamed_icc, save_original_native,
    save_original_rgba16, save_original_verified, save_pdf, save_pdf_pages,
    save_pdf_pages_with_info, save_png1_bw_dpi, save_png8, save_png8_axes_dpi, save_png8_dpi,
    save_png8_streamed, save_png8_streamed_icc, save_png16_axes_dpi, save_png16_dpi,
    save_png16_streamed, save_png16_streamed_icc, save_tiff16, save_tiff16_axes_dpi, save_tiff16_dpi,
    save_tiff8_from_rgb16, save_tiff8_gray_dpi, save_tiff8_rgb_dpi, save_tiff_streamed,
    save_tiff_streamed_icc, verify_master, verify_master_native, write_atomic, zlib_compress_fast,
    zlib_decompress,
};
pub use book::{BookSpread, detect_book_spread, split_book_spread};
pub use isrd::{IsrdReport, has_ir_channel, heal_ir_dust};
pub use mrc::{MrcLayers, decompose_mrc};
pub use meta::{DEFAULT_ASSUMED_DPI, DepthProvenance, DpiProvenance, SourceColorModel, SourceFacts};
pub use pack::in_background;
pub use pixels::Pixels;
pub use native::{
    Packer, NativeImage, NativePixelLayout, checked_byte_len, checked_pixel_count, checked_rgba16_bytes,
};
pub use resample::{
    ExportDpi, ExportEncoding, ExportFormat, ExportOptions, ResampleMethod,
    reapply_redactions_rgb16, resample_rgb16, rgb16_to_gray_in_place, stream_export_rgb16_bands,
    stream_export_rgb16_bands_exact_px, threshold_to_bw1_packed, threshold_to_bw1_sauvola,
};
pub use dust::remove_dust;
pub use document::{Cleanup, Ink, PaperInk, fix_paper_and_ink, ItemEdges, Placement, Strength, center_content, centered, Lay, clean_borders, clean_document, clean_document_at, clean_document_with, place_on_paper_fed, place_on_paper_axes, place_on_sheet_axes, place_on_sheet_aligned, content_bounds, find_item, place_on_paper, ink, keep_printing, remove_stains};
pub use cards::{CARD_MM, CARD_RADIUS_MM, Card, card_at, card_marks, cut_card, find_cards, lone_card, nothing_else, only_cards, synthetic_cards};
pub use curve::{CURVE_MAX, Curve};
pub use filters::{Filters, apply_filters};
pub use apart::{Look, Thing, fold, thing_in, thing_like, things};
pub use items::{Item, cut_item, find_items, item_corners, lone_photo, suggest_area};
pub use marks::{Canvas, Mark, apply_marks, burn_boxes};
pub use orient::{Upright, upright};
pub use page::{OutputColor, PageFit, PageOptions, SheetAlign, SheetMode, SheetOrientation, find_page, find_page_with, fits_sheet, resolve_sheet_mm, sheet_offset_mm, straighten, to_black_and_white, to_gray};

use rayon::prelude::*;
use std::path::Path;

/// A 16-bit RGBA image (alpha is reserved for the infrared channel later).
pub struct Image16 {
    pub width: u32,
    pub height: u32,
    /// Row-major RGBA, 4 × u16 per pixel.
    pub data: Vec<u16>,
    /// Samples are sRGB-encoded (what scanners and image files deliver); `false` means linear
    /// light (the synthetic scans, raw film data).
    pub srgb: bool,
}

impl Clone for Image16 {
    /// On all cores: most of the time goes into the system handing out the memory.
    fn clone(&self) -> Self {
        const PART: usize = 1 << 17;
        let mut data = vec![0u16; self.data.len()];
        data.par_chunks_mut(PART).zip(self.data.par_chunks(PART)).for_each(|(to, from)| to.copy_from_slice(from));
        Self { width: self.width, height: self.height, data, srgb: self.srgb }
    }
}

impl Image16 {
    pub fn bytes(&self) -> &[u8] {
        bytemuck::cast_slice(&self.data)
    }

    /// [`Pixels::sample`].
    pub fn sample(&self, x: i64, y: i64, r: i64) -> [f32; 3] {
        Pixels::from(self).sample(x, y, r)
    }
}

/// A hand crop: left, top, right, bottom as fractions (0–1) of the page it was drawn on.
pub type CropRect = [f32; 4];

/// The pixel rectangle a crop covers on a `w`×`h` image: at least one pixel, inside the image.
pub fn crop_pixels(f: CropRect, w: u32, h: u32) -> [u32; 4] {
    let px = |v: f32, n: u32| (v.clamp(0.0, 1.0) * n as f32).round() as u32;
    let (x0, y0) = (px(f[0], w).min(w - 1), px(f[1], h).min(h - 1));
    let (x1, y1) = (px(f[2], w).clamp(x0 + 1, w), px(f[3], h).clamp(y0 + 1, h));
    [x0, y0, x1, y1]
}

/// The part of `img` a crop keeps (pixels copied, never resampled).
pub fn crop_fraction(img: &Image16, f: CropRect) -> Image16 {
    let [x0, y0, x1, y1] = crop_pixels(f, img.width, img.height);
    let (w, sw) = ((x1 - x0) as usize, img.width as usize);
    let mut data = vec![0u16; w * (y1 - y0) as usize * 4];
    data.par_chunks_mut((w * 4).max(1)).zip(y0 as usize..y1 as usize).for_each(|(out, y)| {
        out.copy_from_slice(&img.data[(y * sw + x0 as usize) * 4..(y * sw + x1 as usize) * 4]);
    });
    Image16 { width: w as u32, height: y1 - y0, data, srgb: img.srgb }
}

/// The same crop after the page turns `quarters` × 90° clockwise (as [`rotate_quarters`]).
pub fn turn_crop(f: CropRect, quarters: i32) -> CropRect {
    let [l, t, r, b] = f;
    match quarters.rem_euclid(4) {
        1 => [1.0 - b, l, 1.0 - t, r],
        2 => [1.0 - r, 1.0 - b, 1.0 - l, 1.0 - t],
        3 => [t, 1.0 - r, b, 1.0 - l],
        _ => f,
    }
}

/// Turns the image by `quarters` × 90° clockwise. Lossless: pixels are moved, never resampled.
pub fn rotate_quarters(img: &Image16, quarters: u8) -> Image16 {
    let q = quarters % 4;
    if q == 0 {
        return img.clone();
    }
    let (w, h) = (img.width as usize, img.height as usize);
    let (nw, nh) = if q == 2 { (w, h) } else { (h, w) };
    let mut data = vec![0u16; w * h * 4];
    data.par_chunks_mut(nw * 4).enumerate().for_each(|(ny, row)| {
        for nx in 0..nw {
            // Source pixel that lands at (nx, ny).
            let (x, y) = match q {
                1 => (ny, h - 1 - nx),
                2 => (w - 1 - nx, h - 1 - ny),
                _ => (w - 1 - ny, nx),
            };
            row[nx * 4..][..4].copy_from_slice(&img.data[(y * w + x) * 4..][..4]);
        }
    });
    Image16 { width: nw as u32, height: nh as u32, data, srgb: img.srgb }
}

/// A box-filtered copy whose longer side is at most `max` pixels (thumbnails).
pub fn reduce(img: &Image16, max: u32) -> Image16 {
    let f = img.width.max(img.height).div_ceil(max.max(1)).max(1) as usize;
    if f == 1 {
        return img.clone();
    }
    let w = img.width as usize * 4;
    reduce_rows(img.size(), f, img.srgb, |y, row| row.copy_from_slice(&img.data[y * w..][..w]))
}

/// Means over `f` × `f` pixels; `read` gives the rows as RGBA.
pub(crate) fn reduce_rows((w, h): (u32, u32), f: usize, srgb: bool, read: impl Fn(usize, &mut [u16]) + Sync) -> Image16 {
    let (w, h) = (w as usize, h as usize);
    let (rw, rh) = (w.div_ceil(f), h.div_ceil(f));
    let mut data = vec![0u16; rw * rh * 4];
    data.par_chunks_mut(rw * 4).enumerate().for_each_init(
        || (vec![0u16; w * 4], vec![[0u64; 4]; rw]),
        |(row, sums), (ry, out)| {
            sums.fill([0; 4]);
            let ys = ry * f..((ry + 1) * f).min(h);
            for y in ys.clone() {
                read(y, row);
                add_cells(row, f, sums);
            }
            for (rx, (o, sum)) in out.as_chunks_mut::<4>().0.iter_mut().zip(sums).enumerate() {
                let n = (ys.len() * (f.min(w - rx * f))) as u64;
                *o = sum.map(|s| (s / n) as u16);
            }
        },
    );
    Image16 { width: rw as u32, height: rh as u32, data, srgb }
}

wide::wide! {
    fn add_cells(rgba: &[u16], f: usize, sums: &mut [[u64; 4]]) {
        for (px, sum) in rgba.as_chunks::<4>().0.chunks(f).zip(sums) {
            let mut s = [0u64; 4];
            for p in px {
                for c in 0..4 {
                    s[c] += p[c] as u64;
                }
            }
            for c in 0..4 {
                sum[c] += s[c];
            }
        }
    }
}

/// Orange film mask of the synthetic negative (raw transmittance of unexposed film).
pub const SYNTH_BASE: [f32; 3] = [0.86, 0.55, 0.31];
/// Density range of the synthetic negative in stops: inversion with this `dmax` round-trips.
pub const SYNTH_DMAX: f32 = 5.0;

pub fn load_tiff(path: &Path) -> Result<Image16, String> {
    load_tiff_with_meta(path).map(|(img, _)| img)
}

/// Loads a TIFF image together with its header resolution, bit depth, and color model.
pub fn load_tiff_with_meta(path: &Path) -> Result<(Image16, SourceFacts), String> {
    let (size, data, meta) = tiff_rows::read(path, |_, _| Ok(4), u16::MAX, |channels, src: &[u16], dst: &mut [u16]| {
        for (px, src) in dst.chunks_exact_mut(4).zip(src.chunks_exact(channels)) {
            if channels == 1 {
                px[..3].fill(src[0]);
            } else {
                px[..3].copy_from_slice(&src[..3]);
            }
        }
    })?;
    Ok((Image16 { width: size.0, height: size.1, data, srgb: true }, meta))
}

fn hash(x: u32, y: u32) -> f32 {
    let mut h = x.wrapping_mul(374761393) ^ y.wrapping_mul(668265263);
    h = (h ^ (h >> 13)).wrapping_mul(1274126177);
    h ^= h >> 16;
    (h & 0xffff) as f32 / 65535.0
}

/// 24 patches, roughly the classic colour checker in display-encoded sRGB.
const PATCHES: [[f32; 3]; 24] = [
    [0.45, 0.32, 0.26], [0.76, 0.58, 0.50], [0.36, 0.48, 0.61], [0.35, 0.42, 0.26],
    [0.51, 0.50, 0.69], [0.39, 0.74, 0.67], [0.85, 0.47, 0.17], [0.29, 0.36, 0.65],
    [0.76, 0.33, 0.38], [0.36, 0.24, 0.42], [0.62, 0.74, 0.25], [0.89, 0.63, 0.18],
    [0.17, 0.24, 0.59], [0.27, 0.58, 0.29], [0.69, 0.19, 0.23], [0.93, 0.78, 0.13],
    [0.73, 0.33, 0.58], [0.0, 0.52, 0.65], [0.95, 0.95, 0.95], [0.78, 0.78, 0.78],
    [0.63, 0.63, 0.63], [0.48, 0.48, 0.48], [0.33, 0.33, 0.33], [0.2, 0.2, 0.2],
];

/// The positive scene, display-encoded 0..1, at normalised (u, v).
fn scene(u: f32, v: f32, w: f32, h: f32) -> [f32; 3] {
    // Background: a soft colour gradient.
    let mut c = [0.25 + 0.5 * u, 0.3 + 0.4 * v, 0.7 - 0.4 * u * v];
    // Colour checker, left half.
    let (px, py, pw, ph) = (0.05, 0.12, 0.42, 0.42);
    if u > px && u < px + pw && v > py && v < py + ph {
        let fx = (u - px) / pw * 6.0;
        let fy = (v - py) / ph * 4.0;
        let (ix, iy) = (fx as usize, fy as usize);
        let inset = fx.fract() > 0.08 && fx.fract() < 0.92 && fy.fract() > 0.08 && fy.fract() < 0.92;
        c = if inset { PATCHES[(iy.min(3)) * 6 + ix.min(5)] } else { [0.05; 3] };
    }
    // Zone plate, right: shows aliasing when zoomed out.
    let (cx, cy, r) = (0.74, 0.36, 0.22);
    let dx = (u - cx) * w / h;
    let dy = v - cy;
    let d2 = dx * dx + dy * dy;
    if d2 < r * r {
        let g = 0.5 + 0.5 * (d2 * 9000.0).cos();
        c = [g, g, g];
    }
    // Fine lines, top-right: one image pixel wide every 4 pixels.
    if u > 0.55 && v < 0.08 {
        let x = (u * w) as u32;
        let on = x % 4 == 0;
        c = if on { [0.95; 3] } else { [0.1; 3] };
    }
    // 21-step grey ramp along the bottom.
    if v > 0.82 && v < 0.94 && u > 0.05 && u < 0.95 {
        let s = (((u - 0.05) / 0.9) * 21.0).floor().min(20.0) / 20.0;
        c = [s, s, s];
    }
    c
}

/// A synthetic colour negative: `raw = base · 2^(-scene · dmax)` plus grain, so inverting with
/// `SYNTH_BASE` and `SYNTH_DMAX` recovers the scene.
pub fn synthetic_negative(width: u32, height: u32) -> Image16 {
    let (w, h) = (width as f32, height as f32);
    let mut data = vec![0u16; width as usize * height as usize * 4];
    data.par_chunks_mut(width as usize * 4).enumerate().for_each(|(y, row)| {
        let v = y as f32 / h;
        for x in 0..width as usize {
            let u = x as f32 / w;
            let p = scene(u, v, w, h);
            for c in 0..3 {
                let grain = (hash(x as u32 * 3 + c as u32, y as u32) - 0.5) * 0.06;
                let d = (p[c] * SYNTH_DMAX + grain).max(0.0);
                let t = SYNTH_BASE[c] * (-d).exp2();
                row[x * 4 + c] = (t.clamp(0.0, 1.0) * 65535.0) as u16;
            }
            row[x * 4 + 3] = 65535;
        }
    });
    Image16 { width, height, data, srgb: false }
}

/// Tone controls the user changes.
#[derive(Clone, Copy, Debug, PartialEq)]
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Tone {
    pub invert: bool,
    pub base: [f32; 3],
    pub dmax: f32,
    pub black: f32,
    pub white: f32,
    pub gamma: f32,
    pub exposure: f32,
    /// The image is sRGB-encoded: show it as is (and linearise it before inverting film).
    /// Taken from [`Image16::srgb`] by whoever develops the image.
    pub srgb_input: bool,
    /// Per-channel levels, set by the white/grey/black samplers (applied before the sliders).
    pub levels: Levels,
    /// Red, green and blue curves, each on its own channel, before [`Self::curve`] (as
    /// Photoshop's channel curves come before its RGB curve).
    pub channel_curves: [Curve; 3],
    /// The tone curve, applied last to all three channels.
    pub curve: Curve,
}

/// Per-channel black point, white point and gamma, on display-encoded values (like
/// Photoshop's Curves/Levels per channel). See [`sampler`].
#[derive(Clone, Copy, Debug, PartialEq)]
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Levels {
    pub black: [f32; 3],
    pub white: [f32; 3],
    pub gamma: [f32; 3],
}

impl Default for Levels {
    fn default() -> Self {
        Levels { black: [0.0; 3], white: [1.0; 3], gamma: [1.0; 3] }
    }
}

impl Levels {
    pub fn is_identity(&self) -> bool {
        *self == Levels::default()
    }
}

impl Default for Tone {
    fn default() -> Self {
        Tone {
            invert: true,
            base: SYNTH_BASE,
            dmax: SYNTH_DMAX,
            black: 0.0,
            white: 1.0,
            gamma: 1.0,
            exposure: 0.0,
            srgb_input: false,
            levels: Levels::default(),
            channel_curves: [Curve::default(); 3],
            curve: Curve::default(),
        }
    }
}

/// Pan/zoom: `center` in image pixels, `zoom` in target pixels per image pixel (0 = fit pending).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub center: [f32; 2],
    pub zoom: f32,
}

impl Default for View {
    fn default() -> Self {
        View { center: [0.0, 0.0], zoom: 0.0 }
    }
}

impl View {
    pub fn fit(img: (u32, u32), rect: (f32, f32)) -> View {
        let zoom = (rect.0 / img.0 as f32).min(rect.1 / img.1 as f32);
        View { center: [img.0 as f32 / 2.0, img.1 as f32 / 2.0], zoom }
    }
    /// Image pixel under a point at `p` (target pixels, relative to the rect's top-left).
    pub fn to_image(&self, p: [f32; 2], rect: (f32, f32)) -> [f32; 2] {
        [self.center[0] + (p[0] - rect.0 / 2.0) / self.zoom, self.center[1] + (p[1] - rect.1 / 2.0) / self.zoom]
    }
    /// Zoom by `factor` keeping the image pixel under `p` fixed.
    pub fn zoom_at(&mut self, p: [f32; 2], rect: (f32, f32), factor: f32) {
        let before = self.to_image(p, rect);
        self.zoom = (self.zoom * factor).clamp(0.01, 64.0);
        let after = self.to_image(p, rect);
        self.center[0] += before[0] - after[0];
        self.center[1] += before[1] - after[1];
    }
    pub fn pan(&mut self, dx_px: f32, dy_px: f32) {
        self.center[0] -= dx_px / self.zoom;
        self.center[1] -= dy_px / self.zoom;
    }
}

/// Uniform block shared by every shader: nine vec4s and the 16-point curve, 400 bytes; keep in
/// sync with `COMMON`.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Params {
    /// Where to draw in the pass's target, in pixels: x, y, w, h.
    pub rect: [f32; 4],
    /// Target width/height, image width/height.
    pub sizes: [f32; 4],
    /// Centre x/y in image pixels, zoom, 1 when the target wants sRGB-encoded output.
    pub view: [f32; 4],
    /// Film base rgb, invert flag.
    pub base: [f32; 4],
    /// Black, white, gamma, exposure.
    pub tone: [f32; 4],
    /// dmax, histogram stride, sRGB-input flag, backdrop grey (display-encoded, around the image).
    pub misc: [f32; 4],
    /// Per-channel levels: black rgb, white rgb, gamma rgb; in the first two w is what a sample of
    /// the scan's texture is times, and 1 for a gray one ([`Texel`]).
    pub lv_black: [f32; 4],
    pub lv_white: [f32; 4],
    /// Gamma rgb, and the number of tone-curve points in w.
    pub lv_gamma: [f32; 4],
    /// Tone-curve points: x, y, tangent, unused ([`Curve::packed`]).
    pub curve: [[f32; 4]; CURVE_MAX],
    /// Point counts of the red, green and blue curves (w unused).
    pub curve_n: [f32; 4],
    /// The red, green and blue curves' points, `CURVE_MAX` each, packed as `curve`.
    pub curve_rgb: [[f32; 4]; CURVE_MAX * 3],
}

impl Default for Params {
    fn default() -> Self {
        bytemuck::Zeroable::zeroed()
    }
}

pub const HIST_STRIDE: u32 = 4;
/// Histogram compute workgroup is 16×16 sample points.
pub const HIST_WG: u32 = 16;

impl Params {
    pub fn new(rect: [f32; 4], target: (f32, f32), img: (u32, u32), view: View, encoded: bool, tone: &Tone) -> Params {
        Params {
            rect,
            sizes: [target.0, target.1, img.0 as f32, img.1 as f32],
            view: [view.center[0], view.center[1], view.zoom, if encoded { 1.0 } else { 0.0 }],
            base: [tone.base[0], tone.base[1], tone.base[2], if tone.invert { 1.0 } else { 0.0 }],
            tone: [tone.black, tone.white, tone.gamma, tone.exposure],
            misc: [tone.dmax, HIST_STRIDE as f32, if tone.srgb_input { 1.0 } else { 0.0 }, 0.0],
            lv_black: [tone.levels.black[0], tone.levels.black[1], tone.levels.black[2], 1.0],
            lv_white: [tone.levels.white[0], tone.levels.white[1], tone.levels.white[2], 0.0],
            lv_gamma: [tone.levels.gamma[0], tone.levels.gamma[1], tone.levels.gamma[2], tone.curve.packed().1],
            curve: tone.curve.packed().0,
            curve_n: {
                let n = |c: usize| tone.channel_curves[c].packed().1;
                [n(0), n(1), n(2), 0.0]
            },
            curve_rgb: {
                let mut all = [[0.0; 4]; CURVE_MAX * 3];
                for c in 0..3 {
                    all[c * CURVE_MAX..(c + 1) * CURVE_MAX].copy_from_slice(&tone.channel_curves[c].packed().0);
                }
                all
            },
        }
    }
    /// The grey drawn around the image (display-encoded 0..1).
    pub fn backdrop(mut self, grey: f32) -> Params {
        self.misc[3] = grey;
        self
    }
    /// How the scan's texture holds its pixels; as RGBA16 unless said.
    pub fn texel(mut self, t: Texel) -> Params {
        self.lv_black[3] = if matches!(t, Texel::Gray8 | Texel::Rgba8) { 257.0 } else { 1.0 };
        self.lv_white[3] = if matches!(t, Texel::Gray8 | Texel::Gray16) { 1.0 } else { 0.0 };
        self
    }
    /// Workgroups for the histogram pass over an image.
    pub fn hist_groups(img: (u32, u32)) -> (u32, u32) {
        let sx = img.0.div_ceil(HIST_STRIDE);
        let sy = img.1.div_ceil(HIST_STRIDE);
        (sx.div_ceil(HIST_WG), sy.div_ceil(HIST_WG))
    }
}

/// A pixel of the scan's texture: the smallest that holds the page without loss.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Texel {
    Gray8,
    Gray16,
    Rgba8,
    Rgba16,
}

impl Texel {
    pub fn bytes(self) -> usize {
        match self {
            Self::Gray8 => 1,
            Self::Gray16 => 2,
            Self::Rgba8 => 4,
            Self::Rgba16 => 8,
        }
    }
}

pub const HIST_BINS: usize = 256;
pub const HIST_BYTES: u64 = (HIST_BINS * 3 * 4) as u64;

const COMMON: &str = include_str!("shaders/common.wgsl");
const SCAN: &str = include_str!("shaders/scan.wgsl");
const VIEW: &str = include_str!("shaders/view.wgsl");
const HIST: &str = include_str!("shaders/hist.wgsl");
const HIST_DRAW: &str = include_str!("shaders/hist_draw.wgsl");

/// Image view: vertex `vs`, fragment `fs`. Group 0: 0 = Params, 1 = texture_2d<u32>.
pub fn view_wgsl() -> String {
    format!("{COMMON}\n{SCAN}\n{VIEW}")
}
/// Histogram: compute `accumulate`. Group 0: 0 = Params, 1 = texture_2d<u32>, 2 = bins (storage rw).
pub fn hist_wgsl() -> String {
    format!("{COMMON}\n{SCAN}\n{HIST}")
}
/// Histogram plot: vertex `vs`, fragment `fs`. Group 0: 0 = Params, 1 = bins (storage read).
pub fn hist_draw_wgsl() -> String {
    format!("{COMMON}\n{HIST_DRAW}")
}

/// Rows per upload chunk so one staging copy stays under ~64 MB, at 8 bytes a pixel.
pub fn upload_rows(width: u32) -> u32 {
    ((64u64 << 20) / (width as u64 * 8)).max(1) as u32
}

/// Three small test prints on a white lid, turned a little as hands lay them (the test
/// scanner's "photos" scene, for multi-crop): `width`×`height` pixels at `dpi`.
pub fn synthetic_photos(width: u32, height: u32, dpi: f32) -> Image16 {
    let mm = dpi / 25.4;
    // Centre and size in mm, angle clockwise.
    let placed = [([60.0f32, 55.0f32], [90.0f32, 60.0f32], 4.0f32), ([158.0, 70.0], [50.0, 75.0], -8.0), ([100.0, 190.0], [120.0, 80.0], 0.0)];
    let prints: Vec<Image16> = placed.iter().map(|(_, s, _)| synthetic_print((s[0] * mm).max(1.0) as u32, (s[1] * mm).max(1.0) as u32)).collect();
    let lid = (0.86f32 * 65535.0) as u16; // linear, as the print
    let mut data = vec![0u16; width as usize * height as usize * 4];
    data.par_chunks_mut(width as usize * 4).enumerate().for_each(|(y, row)| {
        for x in 0..width as usize {
            let o = &mut row[x * 4..x * 4 + 4];
            o.copy_from_slice(&[lid, lid, lid, 65535]);
            for ((c, s, a), p) in placed.iter().zip(&prints) {
                let r = a.to_radians();
                let (dx, dy) = (x as f32 + 0.5 - c[0] * mm, y as f32 + 0.5 - c[1] * mm);
                let (u, v) = (dx * r.cos() + dy * r.sin() + s[0] * mm / 2.0, -dx * r.sin() + dy * r.cos() + s[1] * mm / 2.0);
                if u >= 0.0 && v >= 0.0 && (u as u32) < p.width && (v as u32) < p.height {
                    o.copy_from_slice(&p.data[(v as usize * p.width as usize + u as usize) * 4..][..4]);
                }
            }
        }
    });
    Image16 { width, height, data, srgb: false }
}

/// A synthetic reflective print (positive): the same test scene, stored as linear values the
/// way a flatbed delivers them, so the default non-inverted development shows it as is.
pub fn synthetic_print(width: u32, height: u32) -> Image16 {
    let (w, h) = (width as f32, height as f32);
    let mut data = vec![0u16; width as usize * height as usize * 4];
    data.par_chunks_mut(width as usize * 4).enumerate().for_each(|(y, row)| {
        let v = y as f32 / h;
        for x in 0..width as usize {
            let p = scene(x as f32 / w, v, w, h);
            for c in 0..3 {
                let noise = (hash(x as u32 * 3 + c as u32, y as u32) - 0.5) * 0.01;
                let lin = (p[c] + noise).clamp(0.0, 1.0).powf(2.2);
                row[x * 4 + c] = (lin * 65535.0) as u16;
            }
            row[x * 4 + 3] = 65535;
        }
    });
    Image16 { width, height, data, srgb: false }
}

impl Image16 {
    /// Interleaved RGB or gray samples, 8 or 16 bits, into RGBA16 (alpha = 65535).
    pub fn from_samples(width: u32, height: u32, channels: usize, samples: Samples<'_>) -> Result<Image16, String> {
        let n = width as usize * height as usize;
        let need = n * channels;
        let len = match samples {
            Samples::U8(s) => s.len(),
            Samples::U16(s) => s.len(),
        };
        if len < need || !(1..=4).contains(&channels) {
            return Err(format!("{len} samples for {width}x{height}x{channels}"));
        }
        let mut data = vec![65535u16; n * 4];
        data.par_chunks_mut(4).enumerate().for_each(|(i, px)| {
            let get = |c: usize| match samples {
                Samples::U8(s) => s[i * channels + c] as u16 * 257,
                Samples::U16(s) => s[i * channels + c],
            };
            if channels < 3 {
                let g = get(0);
                px[..3].fill(g);
            } else {
                for c in 0..3 {
                    px[c] = get(c);
                }
            }
        });
        Ok(Image16 { width, height, data, srgb: true })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Megapixels, for status text.
    pub fn megapixels(&self) -> f64 {
        self.width as f64 * self.height as f64 / 1e6
    }
}

/// Borrowed decoded samples.
#[derive(Clone, Copy)]
pub enum Samples<'a> {
    U8(&'a [u8]),
    U16(&'a [u16]),
}
