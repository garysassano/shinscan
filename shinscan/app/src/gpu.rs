//! The image view and histogram on the GPU (shinscan-gpu). Programs are built on a worker at
//! startup; the scan texture is (re)uploaded whenever the app shows a new image.

use std::sync::Arc;
use rune::wgpu;

use shinscan_gpu::{Build, ComputeProgram, Draw, GpuWidget, Prepare, RenderProgram, Uniform};
use shinscan_image::{HIST_BYTES, Image16, Params, Tone, View, hist_draw_wgsl, hist_wgsl, upload_rows, view_wgsl};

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
}

/// The uploaded scan and the bind groups that read it.
struct Tex {
    rev: u64,
    size: (u32, u32),
    view_group: wgpu::BindGroup,
    hist_group: wgpu::BindGroup,
}

struct BeforeTex {
    rev: u64,
    size: (u32, u32),
    view_group: wgpu::BindGroup,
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
    }
}

/// The raw scan as an `Rgba16Uint` texture, uploaded in chunks of at most ~64 MB.
fn upload(device: &wgpu::Device, queue: &wgpu::Queue, img: &Image16) -> wgpu::TextureView {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("scan"),
        size: wgpu::Extent3d { width: img.width, height: img.height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Uint,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let rows = upload_rows(img.width);
    let row_bytes = img.width as usize * 8;
    let mut y = 0;
    while y < img.height {
        let h = rows.min(img.height - y);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &texture, mip_level: 0, origin: wgpu::Origin3d { x: 0, y, z: 0 }, aspect: wgpu::TextureAspect::All },
            &img.bytes()[y as usize * row_bytes..(y + h) as usize * row_bytes],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row_bytes as u32), rows_per_image: Some(h) },
            wgpu::Extent3d { width: img.width, height: h, depth_or_array_layers: 1 },
        );
        y += h;
    }
    texture.create_view(&Default::default())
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
        let Some(img) = s.image.clone() else { return };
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
            let tex = new_tex(res, cx, &img, rev);
            res.tex = Some(tex);
            res.hist_tone = None;
        }
        let Some(tex) = &res.tex else { return };
        let img_size = tex.size;
        let (draw_view, backdrop) = match embed {
            Some(sh) => (
                View { center: [view.center[0] - sh.offset_px.0, view.center[1] - sh.offset_px.1], zoom: view.zoom },
                -1.0, // discard outside item so Rune's white sheet rect shines through
            ),
            None => (view, crate::ui::backdrop()),
        };
        cx.write(&res.view_params, &Params::new([0.0, 0.0, size.0, size.1], size, img_size, draw_view, srgb, &tone).backdrop(backdrop));
        // The histogram is of the levels' input: before black/white/midtones and the curves,
        // so the markers under it sit on the tones they move (see `levels.rs`).
        let input = Tone { black: 0.0, white: 1.0, gamma: 1.0, curve: Default::default(), channel_curves: Default::default(), ..tone };
        if res.hist_tone != Some(input) {
            res.hist_tone = Some(input);
            cx.write(&res.hist_params, &Params::new([0.0; 4], (1.0, 1.0), img_size, View { center: [0.0; 2], zoom: 1.0 }, true, &input));
            cx.encoder().clear_buffer(&res.bins, 0, None);
            let (gx, gy) = Params::hist_groups(img_size);
            let group = &res.tex.as_ref().unwrap().hist_group;
            res.hist.dispatch(cx.encoder(), &[group], [gx, gy, 1]);
        }
    }

    fn draw(&self, res: &Res, cx: &mut Draw<'_, '_>) {
        if let Some(t) = &res.tex {
            cx.quad(&res.view, &[&t.view_group]);
        }
    }
}

fn new_tex(res: &Res, cx: &Prepare<'_, '_, State>, img: &Arc<Image16>, rev: u64) -> Tex {
    let device = cx.device();
    let tex_view = upload(device, cx.queue(), img);
    let t = wgpu::BindingResource::TextureView(&tex_view);
    Tex {
        rev,
        size: img.size(),
        view_group: res.view.bind(device, 0, &[res.view_params.binding(), t.clone()]),
        hist_group: res.hist.bind(device, 0, &[res.hist_params.binding(), t, res.bins.as_entire_binding()]),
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
        if res.before_tex.as_ref().map(|t| t.rev) != Some(rev) {
            let tex_view = upload(cx.device(), cx.queue(), &img);
            let view_group = res.view.bind(cx.device(), 0, &[res.before_params.binding(), wgpu::BindingResource::TextureView(&tex_view)]);
            res.before_tex = Some(BeforeTex { rev, size: img.size(), view_group });
        }
        let Some(tex) = &res.before_tex else { return };
        let base_size = if is_split { full } else { size };
        // Lock zoom & pan pixel-for-pixel when Before and After share identical dimensions;
        // otherwise fit cleanly to the full canvas (or pane in Side-by-side).
        let base_view = if embed.is_none() && after_size == Some(tex.size) && after_view.zoom > 0.0 {
            after_view
        } else {
            View::fit(tex.size, base_size)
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
        cx.write(&res.before_params, &Params::new([0.0, 0.0, size.0, size.1], size, tex.size, view, srgb, &tone).backdrop(crate::ui::backdrop()));
    }

    fn draw(&self, res: &Res, cx: &mut Draw<'_, '_>) {
        if let Some(t) = &res.before_tex {
            cx.quad(&res.view, &[&t.view_group]);
        }
    }
}
