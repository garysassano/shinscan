//! The image view and histogram on the GPU (shinscan-gpu). Programs are built on a worker at
//! startup; the scan texture is (re)uploaded whenever the app shows a new image.

use std::sync::Arc;
use rune::wgpu;

use shinscan_gpu::{Build, ComputeProgram, Draw, GpuWidget, Prepare, RenderProgram, Uniform};
use shinscan_image::{HIST_BYTES, Image16, Params, Tone, View, hist_draw_wgsl, hist_wgsl, upload_rows, view_wgsl};

use crate::tile_cache::{
    DEFAULT_TILE_CACHE_BYTES, DEFAULT_TILE_SIZE, DetailRegion, GpuResidencyBreakdown,
    MAX_DETAIL_TEX_BYTES, TileCache, TileGeneration, TileSlot, detail_view_for_region,
    plan_detail_viewport, visible_image_rect,
};
use crate::{State, doc, tone_for};

pub const IMAGE_SLOT: u32 = 1;
pub const HIST_SLOT: u32 = 2;
/// The histogram again, faint, under the tone curve.
pub const CURVE_SLOT: u32 = 3;
/// Original scan for Split and Side-by-side A/B comparison.
pub const BEFORE_SLOT: u32 = 4;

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
    before_tex: Option<BeforeTex>,
    /// Tone the histogram was last built for.
    hist_tone: Option<Tone>,
    /// Byte-limited LRU decoded tile cache for 1:1+ full-detail zoom on reduced overviews.
    tile_cache: TileCache,
    /// Generation guard invalidating stale tile requests on pan/edit/rotation/page change.
    tile_gen: TileGeneration,
}

/// Shared GPU scan texture budget (384 MiB RGBA16: keeps 600 dpi A4 at 1:1 while
/// automatically downscaling 1200 dpi / oversized scans for display preview; full `Arc<Image16>`
/// always stays untouched for edits and export).
pub(crate) const MAX_GPU_TEX_BYTES: u64 = 384 << 20;

/// Reserve half for a large comparison, giving unused space from a smaller
/// companion back to the main image (and vice versa).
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

/// Computes full GPU residency breakdown for main + optional before textures (both overview and
/// active 1:1 detail viewport), staging chunk, and thumbnail textures.
pub(crate) fn estimate_residency_breakdown(
    main: Option<(u32, u32)>,
    before: Option<(u32, u32)>,
    viewport_px: (f32, f32),
    view: View,
    max_dim: u32,
    thumbnails_bytes: u64,
) -> GpuResidencyBreakdown {
    let slot_usage = |dims: (u32, u32), other: Option<(u32, u32)>| -> (u64, u64, u64) {
        let slot_budget = texture_budget(other);
        let (ov_budget, det_budget) = split_slot_budget(dims, max_dim, slot_budget);
        let f = gpu_preview_factor(dims.0, dims.1, max_dim, ov_budget);
        let tw = dims.0.div_ceil(f);
        let th = dims.1.div_ceil(f);
        let ov_bytes = (tw as u64).saturating_mul(th as u64).saturating_mul(8);
        let det_bytes = if det_budget > 0 {
            plan_detail_viewport(
                dims,
                (tw, th),
                viewport_px,
                view,
                DEFAULT_TILE_SIZE,
                1,
                max_dim,
                det_budget,
            )
            .map_or(0, |r| r.gpu_bytes())
        } else {
            0
        };
        let staging = GpuResidencyBreakdown::staging_for_width(tw, th);
        (ov_bytes, det_bytes, staging)
    };
    let (m_ov, m_det, m_stg) = main.map_or((0, 0, 0), |d| slot_usage(d, before));
    let (b_ov, b_det, b_stg) = before.map_or((0, 0, 0), |d| slot_usage(d, main));
    GpuResidencyBreakdown {
        main_overview_bytes: m_ov,
        main_detail_bytes: m_det,
        before_overview_bytes: b_ov,
        before_detail_bytes: b_det,
        staging_chunk_bytes: m_stg.max(b_stg),
        thumbnails_bytes,
        in_flight_bytes: 0,
    }
}

/// Estimates resident GPU scan texture bytes (`Rgba16Uint`, 8 bytes/px) for the active
/// main image and optional Before comparison image under `max_dim` and [`MAX_GPU_TEX_BYTES`].
pub(crate) fn estimate_residency_bytes(
    main: Option<(u32, u32)>,
    before: Option<(u32, u32)>,
    max_dim: u32,
) -> u64 {
    estimate_residency_breakdown(
        main,
        before,
        (1200.0, 840.0),
        View { center: [0.0, 0.0], zoom: 0.0 },
        max_dim,
        0,
    )
    .scan_texture_bytes()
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

struct DetailTex {
    region: DetailRegion,
    view_group: wgpu::BindGroup,
}

/// The uploaded scan and the bind groups that read it.
struct Tex {
    rev: u64,
    full_size: (u32, u32),
    tex_size: (u32, u32),
    detail_budget: u64,
    view_group: wgpu::BindGroup,
    hist_group: wgpu::BindGroup,
    detail: Option<DetailTex>,
}

struct BeforeTex {
    rev: u64,
    budget: u64,
    full_size: (u32, u32),
    tex_size: (u32, u32),
    detail_budget: u64,
    view_group: wgpu::BindGroup,
    detail: Option<DetailTex>,
}

pub fn build(b: &Build<'_>) -> Res {
    let device = b.device;
    let view = RenderProgram::new(device, "view", &view_wgsl());
    let hist_draw = RenderProgram::new(device, "hist_draw", &hist_draw_wgsl());
    let hist = ComputeProgram::new(device, "hist", &hist_wgsl(), "accumulate");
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
        before_tex: None,
        hist_tone: None,
        tile_cache: TileCache::new(DEFAULT_TILE_CACHE_BYTES),
        tile_gen: TileGeneration::new(),
    }
}

/// Uploads an `Rgba16Uint` buffer of dimensions `(w, h)` in chunks of at most ~64 MiB.
fn upload_rgba16_slice(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    w: u32,
    h: u32,
    bytes: &[u8],
) -> wgpu::TextureView {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Uint,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let rows = upload_rows(w);
    let row_bytes = w as usize * 8;
    let mut y = 0;
    while y < h {
        let ch = rows.min(h - y);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d { x: 0, y, z: 0 }, aspect: wgpu::TextureAspect::All },
            &bytes[y as usize * row_bytes..(y + ch) as usize * row_bytes],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row_bytes as u32), rows_per_image: Some(ch) },
            wgpu::Extent3d { width: w, height: ch, depth_or_array_layers: 1 },
        );
        y += ch;
    }
    texture.create_view(&Default::default())
}

/// The raw scan as an `Rgba16Uint` texture, uploaded in chunks of at most ~64 MB.
/// Checks `max_texture_dimension_2d` and `MAX_GPU_TEX_BYTES` before allocating; falls back to
/// a box-reduced display overview when oversized while reserving detail headroom for 1:1+ zoom.
fn upload(device: &wgpu::Device, queue: &wgpu::Queue, img: &Image16, budget: u64) -> (wgpu::TextureView, (u32, u32), u64) {
    let max_dim = device.limits().max_texture_dimension_2d.max(1);
    let (ov_budget, det_budget) = split_slot_budget(img.size(), max_dim, budget);
    let factor = gpu_preview_factor(img.width, img.height, max_dim, ov_budget);
    let reduced = (factor > 1).then(|| {
        let max_side = img.width.max(img.height).div_ceil(factor).max(1);
        shinscan_image::reduce(img, max_side)
    });
    let src = reduced.as_ref().unwrap_or(img);
    let view = upload_rgba16_slice(device, queue, "scan", src.width, src.height, src.bytes());
    (view, src.size(), det_budget)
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
    img: &Image16,
    rev: u64,
    slot: TileSlot,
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
    let pixels = tile_cache.assemble_region(img, rev, slot, &region);
    let bytes: &[u8] = bytemuck::cast_slice(&pixels);
    let tex_view = upload_rgba16_slice(device, queue, "scan-detail", region.width, region.height, bytes);
    let view_group = view_prog.bind(device, 0, &[params.binding(), wgpu::BindingResource::TextureView(&tex_view)]);
    *detail = Some(DetailTex { region, view_group });
}

fn record_gpu_residency(res: &Res, s: &State) {
    let main_ov = res.tex.as_ref().map_or(0, |t| (t.tex_size.0 as u64) * (t.tex_size.1 as u64) * 8);
    let main_det = res.tex.as_ref().and_then(|t| t.detail.as_ref()).map_or(0, |d| d.region.gpu_bytes());
    let bef_ov = res.before_tex.as_ref().map_or(0, |t| (t.tex_size.0 as u64) * (t.tex_size.1 as u64) * 8);
    let bef_det = res.before_tex.as_ref().and_then(|t| t.detail.as_ref()).map_or(0, |d| d.region.gpu_bytes());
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
            .saturating_add(bef_ov)
            .saturating_add(bef_det)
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
            res.before_tex = None;
            res.tile_cache.clear();
            s.budgets.gpu.record_resident(0);
            return;
        };
        let budget = texture_budget(s.before_image.as_ref().map(|img| img.size()));
        if s.before_image.is_none() || res.before_tex.as_ref().is_some_and(|t| t.rev != s.before_rev) {
            res.before_tex = None;
            res.tile_cache.invalidate_slot_except(TileSlot::Before, s.before_rev);
        }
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
        if res.tex.as_ref().map(|t| t.rev) != Some(rev) {
            res.tex = None;
            res.tile_gen.bump();
            res.tile_cache.invalidate_slot_except(TileSlot::Main, rev);
            let tex = new_tex(res, cx, &img, rev, budget);
            res.tex = Some(tex);
            res.hist_tone = None;
        }
        let (full_size, tex_size, detail_budget) = match &res.tex {
            Some(t) => (t.full_size, t.tex_size, t.detail_budget),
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
                TileSlot::Main,
                full_size,
                tex_size,
                detail_budget,
                size,
                draw_view,
                &mut tex.detail,
            );
        }
        let (draw_size, draw_tex_view) = match res.tex.as_ref().and_then(|t| t.detail.as_ref()) {
            Some(det) => ((det.region.width, det.region.height), detail_view_for_region(draw_view, det.region)),
            None => (tex_size, scale_view_for_tex(draw_view, full_size, tex_size)),
        };
        cx.write(&res.view_params, &Params::new([0.0, 0.0, size.0, size.1], size, draw_size, draw_tex_view, srgb, &tone).backdrop(backdrop));
        // The histogram is of the levels' input: before black/white/midtones and the curves,
        // so the markers under it sit on the tones they move (see `levels.rs`).
        let input = Tone { black: 0.0, white: 1.0, gamma: 1.0, curve: Default::default(), channel_curves: Default::default(), ..tone };
        if res.hist_tone != Some(input) {
            res.hist_tone = Some(input);
            cx.write(&res.hist_params, &Params::new([0.0; 4], (1.0, 1.0), tex_size, View { center: [0.0; 2], zoom: 1.0 }, true, &input));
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
    }
}

fn new_tex(res: &Res, cx: &Prepare<'_, '_, State>, img: &Arc<Image16>, rev: u64, budget: u64) -> Tex {
    let device = cx.device();
    let (tex_view, tex_size, detail_budget) = upload(device, cx.queue(), img, budget);
    let t = wgpu::BindingResource::TextureView(&tex_view);
    Tex {
        rev,
        full_size: img.size(),
        tex_size,
        detail_budget,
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

/// Renders the untouched original scan for Split and Side-by-side comparison.
pub struct BeforeWidget;

impl GpuWidget<State, Res> for BeforeWidget {
    fn prepare(&mut self, res: &mut Res, cx: &mut Prepare<'_, '_, State>) {
        let (size, srgb) = (cx.slot.size(), cx.srgb_blend());
        let s = cx.state();
        let Some(img) = s.before_image.clone() else { return };
        let rev = s.before_rev;
        let source = doc::shown(s).map(|p| p.req.source);
        let after_size = s.image.as_ref().map(|i| i.size());
        let after_view = s.view;
        let embed = s.active_embed_sheet();
        let full = s.rect_px;
        let is_split = s.compare == crate::page_state::CompareMode::Split && full.0 > 0.0;
        let tone = Tone { srgb_input: img.srgb, ..tone_for(source) };
        let budget = texture_budget(after_size);
        if res.before_tex.as_ref().map(|t| (t.rev, t.budget)) != Some((rev, budget)) {
            res.before_tex = None;
            res.tile_gen.bump();
            res.tile_cache.invalidate_slot_except(TileSlot::Before, rev);
            let (tex_view, tex_size, detail_budget) = upload(cx.device(), cx.queue(), &img, budget);
            let view_group = res.view.bind(cx.device(), 0, &[res.before_params.binding(), wgpu::BindingResource::TextureView(&tex_view)]);
            res.before_tex = Some(BeforeTex { rev, budget, full_size: img.size(), tex_size, detail_budget, view_group, detail: None });
        }
        let (full_size, tex_size, detail_budget) = match &res.before_tex {
            Some(t) => (t.full_size, t.tex_size, t.detail_budget),
            None => return,
        };
        let base_size = if is_split { full } else { size };
        // Lock zoom & pan pixel-for-pixel when Before and After share identical dimensions;
        // otherwise fit cleanly to the full canvas (or pane in Side-by-side).
        let base_view = if embed.is_none() && after_size == Some(full_size) && after_view.zoom > 0.0 {
            after_view
        } else {
            View::fit(full_size, base_size)
        };
        // In Split mode, BEFORE_SLOT occupies the left [0..size.0] slice of [0..full.0].
        // Shift center.x so pixels in [0..size.0] align identically with base_view across the divider.
        let view = if is_split && base_view.zoom > 0.0 {
            View {
                center: [base_view.center[0] - (full.0 - size.0) * 0.5 / base_view.zoom, base_view.center[1]],
                zoom: base_view.zoom,
            }
        } else {
            base_view
        };
        if let Some(tex) = res.before_tex.as_mut() {
            update_detail_tex(
                cx.device(),
                cx.queue(),
                &res.view,
                &res.before_params,
                &mut res.tile_cache,
                &res.tile_gen,
                &img,
                rev,
                TileSlot::Before,
                full_size,
                tex_size,
                detail_budget,
                size,
                view,
                &mut tex.detail,
            );
        }
        let (draw_size, draw_tex_view) = match res.before_tex.as_ref().and_then(|t| t.detail.as_ref()) {
            Some(det) => ((det.region.width, det.region.height), detail_view_for_region(view, det.region)),
            None => (tex_size, scale_view_for_tex(view, full_size, tex_size)),
        };
        cx.write(&res.before_params, &Params::new([0.0, 0.0, size.0, size.1], size, draw_size, draw_tex_view, srgb, &tone).backdrop(crate::ui::backdrop()));
        record_gpu_residency(res, cx.state());
    }

    fn draw(&self, res: &Res, cx: &mut Draw<'_, '_>) {
        if let Some(t) = &res.before_tex {
            let group = t.detail.as_ref().map_or(&t.view_group, |d| &d.view_group);
            cx.quad(&res.view, &[group]);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn paired_previews_share_budget_and_small_companions_keep_full_detail() {
        let a4 = (4961, 7016);
        let reduced_bytes = |(w, h): (u32, u32), other| {
            let f = gpu_preview_factor(w, h, 16384, texture_budget(Some(other)));
            w.div_ceil(f) as u64 * h.div_ceil(f) as u64 * 8
        };
        for other in [a4, (9921, 14031), (320, 640)] {
            assert!(reduced_bytes(a4, other) + reduced_bytes(other, a4) <= MAX_GPU_TEX_BYTES);
        }
        assert_eq!(reduced_bytes(a4, (320, 640)), 4961 * 7016 * 8);
        assert_eq!(texture_budget(None), MAX_GPU_TEX_BYTES);
    }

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
    fn detail_zoom_residency_stays_within_budget_across_1200_dpi_split_and_small_adapters() {
        let a4_1200 = (9921, 14031);
        let a4_600 = (4961, 7016);
        let view_1to1 = View { center: [4960.0, 7015.0], zoom: 1.0 };
        for (main, before, max_dim) in [
            (a4_1200, None, 16_384),
            (a4_1200, Some(a4_1200), 16_384),
            (a4_1200, Some(a4_600), 16_384),
            (a4_1200, None, 4096),
            (a4_600, Some(a4_600), 2048),
        ] {
            let b = estimate_residency_breakdown(Some(main), before, (1200.0, 840.0), view_1to1, max_dim, 4 << 20);
            assert!(
                b.scan_texture_bytes() <= MAX_GPU_TEX_BYTES,
                "main={main:?} before={before:?} max_dim={max_dim} scan={} > {}",
                b.scan_texture_bytes(),
                MAX_GPU_TEX_BYTES
            );
            assert!(
                b.main_detail_bytes > 0,
                "oversized/reduced overview must engage 1:1 detail viewport for main={main:?} max_dim={max_dim}"
            );
        }
    }
}
