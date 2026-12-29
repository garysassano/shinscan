//! The image view and histogram on the GPU (shinscan-gpu). Programs are built on a worker at
//! startup; the scan texture is (re)uploaded whenever the app shows a new image.

use std::sync::Arc;
use rune::wgpu;

use shinscan_gpu::{Build, ComputeProgram, Draw, GpuWidget, Prepare, RenderProgram, Uniform, binding};
use shinscan_image::{HIST_BYTES, NativeImage, Params, Texel, Tone, View, hist_draw_wgsl, hist_wgsl, upload_rows, view_wgsl};

use crate::tile_cache::{
    DEFAULT_TILE_CACHE_BYTES, DEFAULT_TILE_SIZE, DetailRegion, GpuResidencyBreakdown,
    MAX_DETAIL_TEX_BYTES, TileCache, TileGeneration, detail_view_for_region,
    plan_detail_viewport, visible_image_rect,
};
use crate::State;

pub const IMAGE_SLOT: u32 = 1;
pub const HIST_SLOT: u32 = 2;
/// The histogram again, faint, under the tone curve.
pub const CURVE_SLOT: u32 = 3;

pub struct Res {
    view: RenderProgram,
    hist_draw: RenderProgram,
    hist: ComputeProgram,
    view_params: Uniform<Params>,
    before_params: Uniform<Params>,
    hist_params: Uniform<Params>,
    /// One per histogram drawing (the panel's, the curve's backdrop): same bins, own size.
    hist_draw_params: [Uniform<Params>; 2],
    bins: wgpu::Buffer,
    hist_draw_group: [wgpu::BindGroup; 2],
    tex: Option<Tex>,
    /// The page before its changes, left of the divider in Split.
    before: Option<BeforeTex>,
    before_tiles: TileCache,
    /// Tone the histogram was last built for.
    hist_tone: Option<Tone>,
    /// Byte-limited LRU decoded tile cache for 1:1+ full-detail zoom on reduced overviews.
    tile_cache: TileCache,
    /// Generation guard invalidating stale tile requests on pan/edit/rotation/page change.
    tile_gen: TileGeneration,
}

/// Shared GPU scan texture budget (384 MiB RGBA16: keeps 600 dpi A4 at 1:1 while
/// automatically downscaling 1200 dpi / oversized scans for display preview; full `Arc<NativeImage>`
/// always stays untouched for edits and export).
pub(crate) const MAX_GPU_TEX_BYTES: u64 = 384 << 20;

/// What a picture may take beside `other`: half for two large ones, and what a small one leaves.
pub(crate) fn texture_budget(other: Option<(u32, u32)>) -> u64 {
    let bytes = other.map_or(0, |(w, h)| (w as u64 * h as u64).saturating_mul(8));
    MAX_GPU_TEX_BYTES - bytes.min(MAX_GPU_TEX_BYTES / 2)
}

/// Splits a slot's GPU texture budget into `(overview_budget, detail_budget)`.
/// Images that already fit at 1:1 (`factor == 1`) keep 100% of `slot_budget` with zero detail
/// reservation; oversized images that require box reduction (`factor > 1`) reserve up to
/// [`MAX_DETAIL_TEX_BYTES`] (capped at `slot_budget / 3`) for the 1:1 tiled zoom window so
/// `overview + detail <= slot_budget` strictly.
pub(crate) fn split_slot_budget(dims: (u32, u32), max_dim: u32, slot_budget: u64) -> (u64, u64) {
    if gpu_preview_factor(dims.0, dims.1, max_dim, slot_budget) == 1 {
        (slot_budget, 0)
    } else {
        let detail = MAX_DETAIL_TEX_BYTES.min(slot_budget / 3);
        (slot_budget.saturating_sub(detail), detail)
    }
}

/// Smallest integer box-reduction factor so an `Rgba16Uint` texture fits both `max_dim`
/// (`device.limits().max_texture_dimension_2d`) and `max_bytes`.
pub(crate) fn gpu_preview_factor(width: u32, height: u32, max_dim: u32, max_bytes: u64) -> u32 {
    let max_dim = max_dim.max(1);
    let max_bytes = max_bytes.max(8);
    let mut f = width.max(height).div_ceil(max_dim).max(1);
    loop {
        let tw = width.div_ceil(f) as u64;
        let th = height.div_ceil(f) as u64;
        if tw <= max_dim as u64 && th <= max_dim as u64 && tw.saturating_mul(th).saturating_mul(8) <= max_bytes {
            return f;
        }
        f = f.saturating_add(1);
    }
}

/// Computes full GPU residency breakdown for the page (overview and
/// active 1:1 detail viewport), staging chunk, and thumbnail textures.
pub(crate) fn estimate_residency_breakdown(
    main: Option<(u32, u32)>,
    viewport_px: (f32, f32),
    view: View,
    max_dim: u32,
    thumbnails_bytes: u64,
) -> GpuResidencyBreakdown {
    let Some(dims) = main else { return GpuResidencyBreakdown { thumbnails_bytes, ..Default::default() } };
    let (ov_budget, det_budget) = split_slot_budget(dims, max_dim, MAX_GPU_TEX_BYTES);
    let f = gpu_preview_factor(dims.0, dims.1, max_dim, ov_budget);
    let (tw, th) = (dims.0.div_ceil(f), dims.1.div_ceil(f));
    let detail = (det_budget > 0)
        .then(|| plan_detail_viewport(dims, (tw, th), viewport_px, view, DEFAULT_TILE_SIZE, 1, max_dim, det_budget))
        .flatten();
    GpuResidencyBreakdown {
        main_overview_bytes: (tw as u64).saturating_mul(th as u64).saturating_mul(8),
        main_detail_bytes: detail.map_or(0, |r| r.gpu_bytes()),
        staging_chunk_bytes: GpuResidencyBreakdown::staging_for_width(tw, th),
        thumbnails_bytes,
        in_flight_bytes: 0,
    }
}

/// Converts a full-resolution `View` into the uploaded display texture's pixel coordinates.
fn scale_view_for_tex(view: View, full: (u32, u32), tex: (u32, u32)) -> View {
    if full == tex || full.0 == 0 || full.1 == 0 || tex.0 == 0 || tex.1 == 0 {
        return view;
    }
    let sx = tex.0 as f32 / full.0 as f32;
    let sy = tex.1 as f32 / full.1 as f32;
    let s = sx.min(sy);
    View { center: [view.center[0] * sx, view.center[1] * sy], zoom: view.zoom / s }
}

/// The view that shows, in the leftmost `width` of a canvas `full` wide, what `view` shows there.
fn left_part(view: View, full: f32, width: f32) -> View {
    View { center: [view.center[0] - (full - width) / 2.0 / view.zoom.max(1e-6), view.center[1]], zoom: view.zoom }
}

struct DetailTex {
    region: DetailRegion,
    view_group: wgpu::BindGroup,
}

/// The uploaded scan and the bind groups that read it.
struct Tex {
    rev: u64,
    full_size: (u32, u32),
    tex_size: (u32, u32),
    texel: Texel,
    detail_budget: u64,
    view_group: wgpu::BindGroup,
    hist_group: wgpu::BindGroup,
    /// How far the overview is reduced.
    factor: u32,
    detail: Option<DetailTex>,
}

struct BeforeTex {
    rev: u64,
    tex_size: (u32, u32),
    texel: Texel,
    detail_budget: u64,
    view_group: wgpu::BindGroup,
    detail: Option<DetailTex>,
}

pub fn build(b: &Build<'_>) -> Res {
    let device = b.device;
    let vf = wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT;
    let f = wgpu::ShaderStages::FRAGMENT;
    let c = wgpu::ShaderStages::COMPUTE;
    let view = RenderProgram::new(
        device,
        "view",
        &view_wgsl(),
        &[&[binding::uniform(0, vf), binding::texture_uint_2d(1, f)]],
    );
    let hist_draw = RenderProgram::new(
        device,
        "hist_draw",
        &hist_draw_wgsl(),
        &[&[binding::uniform(0, vf), binding::storage(1, f, true)]],
    );
    let hist = ComputeProgram::new(
        device,
        "hist",
        &hist_wgsl(),
        "accumulate",
        &[&[binding::uniform(0, c), binding::texture_uint_2d(1, c), binding::storage(2, c, false)]],
    );
    view.warm(device, b.format);
    hist_draw.warm(device, b.format);
    let hist_draw_params = [Uniform::new(device, "hist draw"), Uniform::new(device, "curve backdrop")];
    let bins = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("bins"),
        size: HIST_BYTES,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let hist_draw_group = [0, 1].map(|i| hist_draw.bind(device, 0, &[hist_draw_params[i].binding(), bins.as_entire_binding()]));
    Res {
        view,
        hist_draw,
        hist,
        view_params: Uniform::new(device, "view"),
        before_params: Uniform::new(device, "before"),
        hist_params: Uniform::new(device, "hist"),
        hist_draw_params,
        bins,
        hist_draw_group,
        tex: None,
        before: None,
        before_tiles: TileCache::new(DEFAULT_TILE_CACHE_BYTES),
        hist_tone: None,
        tile_cache: TileCache::new(DEFAULT_TILE_CACHE_BYTES),
        tile_gen: TileGeneration::new(),
    }
}

/// A texture of `(w, h)` pixels, filled in chunks of at most ~64 MiB. `rows` gives some of them.
fn upload_rows_of<'a>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    (w, h): (u32, u32),
    texel: Texel,
    mut rows: impl FnMut(u32, u32, &mut dyn FnMut(&[u8])) + 'a,
) -> wgpu::TextureView {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: match texel {
            Texel::Gray8 => wgpu::TextureFormat::R8Uint,
            Texel::Gray16 => wgpu::TextureFormat::R16Uint,
            Texel::Rgba8 => wgpu::TextureFormat::Rgba8Uint,
            Texel::Rgba16 => wgpu::TextureFormat::Rgba16Uint,
        },
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let step = upload_rows(w);
    let mut y = 0;
    while y < h {
        let ch = step.min(h - y);
        rows(y, ch, &mut |bytes| {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d { x: 0, y, z: 0 }, aspect: wgpu::TextureAspect::All },
                bytes,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * texel.bytes() as u32), rows_per_image: Some(ch) },
                wgpu::Extent3d { width: w, height: ch, depth_or_array_layers: 1 },
            )
        });
        y += ch;
    }
    texture.create_view(&Default::default())
}

/// A picture on the GPU.
struct Uploaded {
    view: wgpu::TextureView,
    size: (u32, u32),
    texel: Texel,
    detail_budget: u64,
}

/// The page as a texture with as few bytes a pixel as hold it. Checks
/// `max_texture_dimension_2d` and `MAX_GPU_TEX_BYTES` before allocating; falls back to a
/// box-reduced display overview when oversized while reserving detail headroom for 1:1+ zoom.
fn upload(device: &wgpu::Device, queue: &wgpu::Queue, img: &NativeImage, budget: u64) -> Uploaded {
    let max_dim = device.limits().max_texture_dimension_2d.max(1);
    let (ov_budget, detail_budget) = split_slot_budget(img.size(), max_dim, budget);
    let factor = gpu_preview_factor(img.width, img.height, max_dim, ov_budget);
    let mut room = Vec::new();
    let mut whole = |img: &NativeImage| {
        let view = upload_rows_of(device, queue, "scan", img.size(), img.texel(), |y, n, put| put(img.texels(y as usize, n as usize, &mut room)));
        Uploaded { view, size: img.size(), texel: img.texel(), detail_budget }
    };
    if factor == 1 {
        return whole(img);
    }
    let small = img.reduce(img.width.max(img.height).div_ceil(factor).max(1));
    if matches!(img.texel(), Texel::Gray8 | Texel::Gray16) {
        // Averages of gray are gray.
        return whole(&NativeImage::compact(&small));
    }
    let row = small.width as usize * 8;
    let view = upload_rows_of(device, queue, "scan", small.size(), Texel::Rgba16, |y, n, put| put(&small.bytes()[y as usize * row..][..n as usize * row]));
    Uploaded { view, size: small.size(), texel: Texel::Rgba16, detail_budget }
}

/// Ensures `detail` holds a 1:1 full-resolution tile viewport covering the visible full-image
/// area when `draw_view.zoom >= 1.0` and the overview was reduced (`full_size != tex_size`).
#[allow(clippy::too_many_arguments)]
fn update_detail_tex(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    view_prog: &RenderProgram,
    params: &Uniform<Params>,
    tile_cache: &mut TileCache,
    tile_gen: &TileGeneration,
    img: &NativeImage,
    rev: u64,
    full_size: (u32, u32),
    tex_size: (u32, u32),
    detail_budget: u64,
    viewport_px: (f32, f32),
    draw_view: View,
    detail: &mut Option<DetailTex>,
) {
    if draw_view.zoom < 1.0 || full_size == tex_size || detail_budget == 0 {
        *detail = None;
        return;
    }
    if let (Some(existing), Some(vis)) = (detail.as_ref(), visible_image_rect(full_size, viewport_px, draw_view)) {
        if existing.region.contains_visible(vis) {
            return;
        }
    }
    let max_dim = device.limits().max_texture_dimension_2d.max(1);
    let Some(region) = plan_detail_viewport(
        full_size,
        tex_size,
        viewport_px,
        draw_view,
        DEFAULT_TILE_SIZE,
        1,
        max_dim,
        detail_budget,
    ) else {
        *detail = None;
        return;
    };
    let _token = tile_gen.bump();
    let pixels = tile_cache.assemble_region(img, rev, &region);
    let row = region.width as usize * 8;
    let tex_view = upload_rows_of(device, queue, "scan-detail", (region.width, region.height), Texel::Rgba16, |y, n, put| {
        put(&bytemuck::cast_slice(&pixels)[y as usize * row..][..n as usize * row])
    });
    let view_group = view_prog.bind(device, 0, &[params.binding(), wgpu::BindingResource::TextureView(&tex_view)]);
    *detail = Some(DetailTex { region, view_group });
}

fn record_gpu_residency(res: &Res, s: &State) {
    let bytes = |(w, h): (u32, u32), t: Texel| w as u64 * h as u64 * t.bytes() as u64;
    let main_ov = res.tex.as_ref().map_or(0, |t| bytes(t.tex_size, t.texel));
    let before = res.before.as_ref().map_or(0, |t| bytes(t.tex_size, t.texel) + t.detail.as_ref().map_or(0, |d| d.region.gpu_bytes()));
    let main_det = res.tex.as_ref().and_then(|t| t.detail.as_ref()).map_or(0, |d| d.region.gpu_bytes());
    let thumbs: u64 = s
        .pages
        .iter()
        .filter(|p| p.thumb.is_some())
        .filter_map(|p| p.small.as_ref())
        .map(|sm| (sm.width as u64).saturating_mul(sm.height as u64).saturating_mul(4))
        .sum();
    s.budgets.gpu.record_resident(
        main_ov
            .saturating_add(main_det)
            .saturating_add(before)
            .saturating_add(thumbs),
    );
}

pub struct ImageWidget;

impl GpuWidget<State, Res> for ImageWidget {
    fn prepare(&mut self, res: &mut Res, cx: &mut Prepare<'_, '_, State>) {
        let (size, scale, srgb) = (cx.slot.size(), cx.slot.scale, cx.srgb_blend());
        let s = cx.state();
        s.scale = scale;
        let previous = s.rect_px;
        s.rect_px = size;
        s.fit_changed |= previous != size;
        let Some(img) = s.image.clone() else {
            res.tex = None;
            res.before = None;
            res.tile_cache.clear();
            res.before_tiles.clear();
            s.budgets.gpu.record_resident(0);
            return;
        };
        let split = s.split.clone().filter(|(_, b)| s.live_size.is_none() && b.size() == img.size());
        let divider = (size.0 * s.divider).round();
        let plain = crate::doc::shown(s).map_or_else(Tone::default, |p| p.plain_tone());
        let budget = texture_budget(split.as_ref().map(|(_, b)| b.size()));
        let rev = s.image_rev;
        let embed = s.active_embed_sheet();
        let extent = if let Some(sh) = embed {
            (sh.sheet_px.0.max(1.0) as u32, sh.sheet_px.1.max(1.0) as u32)
        } else {
            s.live_size.unwrap_or(img.size())
        };
        // Keep Fit active when the strip moves or a panel is resized. Preserve manual zoom.
        let refit = previous != size && s.view.zoom == View::fit(extent, previous).zoom;
        if s.view.zoom == 0.0 || refit {
            let fit = View::fit(extent, size);
            // Refresh the status percentage once layout has measured the image slot.
            s.fit_changed |= fit.zoom != s.view.zoom;
            s.view = fit;
        }
        let (view, tone) = (s.view, Tone { srgb_input: img.srgb, ..s.shown_tone() });
        if split.is_none() {
            res.before = None;
            res.before_tiles.clear();
        }
        let max_dim = cx.device().limits().max_texture_dimension_2d.max(1);
        let (overview, detail) = split_slot_budget(img.size(), max_dim, budget);
        let factor = gpu_preview_factor(img.width, img.height, max_dim, overview);
        if let Some(t) = res.tex.as_mut().filter(|t| t.detail_budget != detail) {
            t.detail_budget = detail;
            t.detail = None;
        }
        if res.tex.as_ref().map(|t| (t.rev, t.factor)) != Some((rev, factor)) {
            res.tex = None;
            res.tile_gen.bump();
            res.tile_cache.invalidate_except(rev);
            let tex = new_tex(res, cx, &img, rev, budget, factor);
            res.tex = Some(tex);
            res.hist_tone = None;
        }
        let (full_size, tex_size, texel, detail_budget) = match &res.tex {
            Some(t) => (t.full_size, t.tex_size, t.texel, t.detail_budget),
            None => return,
        };
        let (draw_view, backdrop) = match embed {
            Some(sh) => (
                View { center: [view.center[0] - sh.offset_px.0, view.center[1] - sh.offset_px.1], zoom: view.zoom },
                -1.0, // discard outside item so Rune's white sheet rect shines through
            ),
            None => (view, crate::ui::backdrop()),
        };
        if let Some(tex) = res.tex.as_mut() {
            update_detail_tex(
                cx.device(),
                cx.queue(),
                &res.view,
                &res.view_params,
                &mut res.tile_cache,
                &res.tile_gen,
                &img,
                rev,
                full_size,
                tex_size,
                detail_budget,
                size,
                draw_view,
                &mut tex.detail,
            );
        }
        let (draw_size, draw_tex_view, drawn) = match res.tex.as_ref().and_then(|t| t.detail.as_ref()) {
            Some(det) => ((det.region.width, det.region.height), detail_view_for_region(draw_view, det.region), Texel::Rgba16),
            None => (tex_size, scale_view_for_tex(draw_view, full_size, tex_size), texel),
        };
        cx.write(&res.view_params, &Params::new([0.0, 0.0, size.0, size.1], size, draw_size, draw_tex_view, srgb, &tone).backdrop(backdrop).texel(drawn));
        if let Some((rev, img)) = split {
            if res.before.as_ref().map(|t| t.rev) != Some(rev) {
                res.before = None;
                res.before_tiles.invalidate_except(rev);
                let Uploaded { view: tex, size: tex_size, texel, detail_budget } = upload(cx.device(), cx.queue(), &img, budget);
                let view_group = res.view.bind(cx.device(), 0, &[res.before_params.binding(), wgpu::BindingResource::TextureView(&tex)]);
                res.before = Some(BeforeTex { rev, tex_size, texel, detail_budget, view_group, detail: None });
            }
            let Some(t) = res.before.as_mut() else { return };
            // The detail covers the whole canvas, so that dragging the divider uploads nothing.
            update_detail_tex(
                cx.device(), cx.queue(), &res.view, &res.before_params, &mut res.before_tiles, &res.tile_gen,
                &img, rev, full_size, t.tex_size, t.detail_budget, size, draw_view, &mut t.detail,
            );
            let (draw_size, view, drawn) = match &t.detail {
                Some(det) => ((det.region.width, det.region.height), detail_view_for_region(left_part(draw_view, size.0, divider), det.region), Texel::Rgba16),
                None => (t.tex_size, scale_view_for_tex(left_part(draw_view, size.0, divider), full_size, t.tex_size), t.texel),
            };
            let tone = Tone { srgb_input: img.srgb, ..plain };
            cx.write(&res.before_params, &Params::new([0.0, 0.0, divider, size.1], size, draw_size, view, srgb, &tone).backdrop(backdrop).texel(drawn));
        }
        // The histogram is of the levels' input: before black/white/midtones and the curves,
        // so the markers under it sit on the tones they move (see `levels.rs`).
        let input = Tone { black: 0.0, white: 1.0, gamma: 1.0, curve: Default::default(), channel_curves: Default::default(), ..tone };
        if res.hist_tone != Some(input) {
            res.hist_tone = Some(input);
            cx.write(&res.hist_params, &Params::new([0.0; 4], (1.0, 1.0), tex_size, View { center: [0.0; 2], zoom: 1.0 }, true, &input).texel(texel));
            cx.encoder().clear_buffer(&res.bins, 0, None);
            let (gx, gy) = Params::hist_groups(tex_size);
            let group = &res.tex.as_ref().unwrap().hist_group;
            res.hist.dispatch(cx.encoder(), &[group], [gx, gy, 1]);
        }
        record_gpu_residency(res, cx.state());
    }

    fn draw(&self, res: &Res, cx: &mut Draw<'_, '_>) {
        if let Some(t) = &res.tex {
            let group = t.detail.as_ref().map_or(&t.view_group, |d| &d.view_group);
            cx.quad(&res.view, &[group]);
        }
        if let Some(t) = &res.before {
            let group = t.detail.as_ref().map_or(&t.view_group, |d| &d.view_group);
            cx.quad(&res.view, &[group]);
        }
    }
}

fn new_tex(res: &Res, cx: &Prepare<'_, '_, State>, img: &Arc<NativeImage>, rev: u64, budget: u64, factor: u32) -> Tex {
    let device = cx.device();
    let Uploaded { view: tex_view, size: tex_size, texel, detail_budget } = upload(device, cx.queue(), img, budget);
    let t = wgpu::BindingResource::TextureView(&tex_view);
    Tex {
        rev,
        full_size: img.size(),
        tex_size,
        texel,
        detail_budget,
        factor,
        view_group: res.view.bind(device, 0, &[res.view_params.binding(), t.clone()]),
        hist_group: res.hist.bind(device, 0, &[res.hist_params.binding(), t, res.bins.as_entire_binding()]),
        detail: None,
    }
}

/// `0`: the panel's histogram; `1`: the faint one under the tone curve.
pub struct HistWidget(pub usize);

impl GpuWidget<State, Res> for HistWidget {
    fn prepare(&mut self, res: &mut Res, cx: &mut Prepare<'_, '_, State>) {
        let (size, srgb) = (cx.slot.size(), cx.srgb_blend());
        // From state, not the texture: the image widget may upload it later in this frame.
        let s = cx.state();
        let Some(img_size) = s.image.as_ref().map(|i| i.size()) else { return };
        let (view, tone) = (s.view, Tone { srgb_input: s.image.as_ref().is_some_and(|i| i.srgb), ..s.shown_tone() });
        let p = Params::new([0.0, 0.0, size.0, size.1], size, img_size, view, srgb, &tone);
        cx.write(&res.hist_draw_params[self.0], &if self.0 == 1 { p.backdrop(0.35) } else { p });
    }

    fn draw(&self, res: &Res, cx: &mut Draw<'_, '_>) {
        if res.tex.is_some() {
            cx.quad(&res.hist_draw, &[&res.hist_draw_group[self.0]]);
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_preview_factor_keeps_600_dpi_a4_at_full_res_and_reduces_oversized_scans() {
        // 300 dpi and 600 dpi A4 fit within 8192/16384 adapters and the 384 MiB texture cap.
        assert_eq!(gpu_preview_factor(2480, 3508, 8192, MAX_GPU_TEX_BYTES), 1);
        assert_eq!(gpu_preview_factor(4961, 7016, 8192, MAX_GPU_TEX_BYTES), 1);
        assert_eq!(gpu_preview_factor(4961, 7016, 16384, MAX_GPU_TEX_BYTES), 1);

        // 1200 dpi A4 (9921 x 14031 x 8 = 1.06 GiB) exceeds MAX_GPU_TEX_BYTES -> downscales to <= 384 MiB.
        let f_1200 = gpu_preview_factor(9921, 14031, 16384, MAX_GPU_TEX_BYTES);
        assert_eq!(f_1200, 2);
        let tw = 9921u32.div_ceil(f_1200) as u64;
        let th = 14031u32.div_ceil(f_1200) as u64;
        assert!(tw * th * 8 <= MAX_GPU_TEX_BYTES);

        // Exceeding adapter max_texture_dimension_2d (e.g., long banner or 8192-limit GPU) scales down strictly within limit.
        let f_long = gpu_preview_factor(2480, 24000, 16384, MAX_GPU_TEX_BYTES);
        assert!(24000u32.div_ceil(f_long) <= 16384);
        assert!(f_long >= 2);
        let f_8k = gpu_preview_factor(9000, 4000, 8192, MAX_GPU_TEX_BYTES);
        assert!(9000u32.div_ceil(f_8k) <= 8192);
        assert_eq!(f_8k, 2);
    }

    #[test]
    fn scale_view_for_tex_maps_full_resolution_bounds_onto_reduced_texture() {
        let full = (9921, 14031);
        let tex = (4961, 7016);
        let fit = View::fit(full, (800.0, 1000.0));
        let scaled = scale_view_for_tex(fit, full, tex);
        assert!((scaled.center[0] - tex.0 as f32 / 2.0).abs() < 1e-3);
        assert!((scaled.center[1] - tex.1 as f32 / 2.0).abs() < 1e-3);
        // Full image width maps to the exact same screen pixel span on the reduced texture.
        let full_screen_w = full.0 as f32 * fit.zoom;
        let tex_screen_w = tex.0 as f32 * scaled.zoom;
        assert!((full_screen_w - tex_screen_w).abs() < 0.25, "full={full_screen_w} tex={tex_screen_w}");
    }

    #[test]
    fn both_sides_of_the_divider_line_up_and_share_the_budget() {
        let (view, canvas) = (View { center: [300.0, 200.0], zoom: 1.7 }, (900.0, 600.0));
        for width in [18.0, 450.0, 882.0] {
            let (whole, part) = (view.to_image([12.0, 80.0], canvas), left_part(view, canvas.0, width).to_image([12.0, 80.0], (width, canvas.1)));
            assert!((whole[0] - part[0]).abs() < 1e-2 && (whole[1] - part[1]).abs() < 1e-2, "{width}: {whole:?} {part:?}");
        }
        for dims in [(4961u32, 7016u32), (9921, 14031), (640, 320)] {
            let (overview, detail) = split_slot_budget(dims, 16_384, texture_budget(Some(dims)));
            let f = gpu_preview_factor(dims.0, dims.1, 16_384, overview);
            let one = dims.0.div_ceil(f) as u64 * dims.1.div_ceil(f) as u64 * 8 + detail;
            assert!(2 * one <= MAX_GPU_TEX_BYTES, "{dims:?}");
        }
        assert_eq!(texture_budget(None), MAX_GPU_TEX_BYTES);
    }

    #[test]
    fn detail_zoom_stays_within_the_budget_on_large_scans_and_small_adapters() {
        let view = View { center: [4960.0, 7015.0], zoom: 1.0 };
        for (main, max_dim) in [((9921, 14031), 16_384), ((9921, 14031), 4096), ((4961, 7016), 2048)] {
            let b = estimate_residency_breakdown(Some(main), (1200.0, 840.0), view, max_dim, 4 << 20);
            assert!(b.scan_texture_bytes() <= MAX_GPU_TEX_BYTES, "{main:?} at {max_dim}: {}", b.scan_texture_bytes());
            assert!(b.main_detail_bytes > 0, "a reduced overview needs the 1:1 detail: {main:?} at {max_dim}");
        }
    }
}
