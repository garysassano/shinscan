//! The image view and histogram on the GPU (shinscan-gpu). Programs are built on a worker at
//! startup; the scan texture is (re)uploaded whenever the app shows a new image.

use std::sync::Arc;

use shinscan_gpu::{Build, ComputeProgram, Draw, GpuWidget, Prepare, RenderProgram, Uniform};
use shinscan_image::{HIST_BYTES, Image16, Params, Tone, View, hist_draw_wgsl, hist_wgsl, upload_rows, view_wgsl};

use crate::State;

pub const IMAGE_SLOT: u32 = 1;
pub const HIST_SLOT: u32 = 2;

pub struct Res {
    view: RenderProgram,
    hist_draw: RenderProgram,
    hist: ComputeProgram,
    view_params: Uniform<Params>,
    hist_params: Uniform<Params>,
    hist_draw_params: Uniform<Params>,
    bins: wgpu::Buffer,
    hist_draw_group: wgpu::BindGroup,
    tex: Option<Tex>,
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

pub fn build(b: &Build<'_>) -> Res {
    let device = b.device;
    let view = RenderProgram::new(device, "view", &view_wgsl());
    let hist_draw = RenderProgram::new(device, "hist_draw", &hist_draw_wgsl());
    let hist = ComputeProgram::new(device, "hist", &hist_wgsl(), "accumulate");
    view.warm(device, b.format);
    hist_draw.warm(device, b.format);
    let hist_draw_params = Uniform::new(device, "hist draw");
    let bins = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("bins"),
        size: HIST_BYTES,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let hist_draw_group = hist_draw.bind(device, 0, &[hist_draw_params.binding(), bins.as_entire_binding()]);
    Res {
        view,
        hist_draw,
        hist,
        view_params: Uniform::new(device, "view"),
        hist_params: Uniform::new(device, "hist"),
        hist_draw_params,
        bins,
        hist_draw_group,
        tex: None,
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
        s.rect_px = size;
        let Some(img) = s.image.clone() else { return };
        let rev = s.image_rev;
        if s.view.zoom == 0.0 {
            s.view = View::fit(s.live_size.unwrap_or(img.size()), size);
        }
        let (view, tone) = (s.view, Tone { srgb_input: s.image.as_ref().is_some_and(|i| i.srgb), ..s.tone });
        if res.tex.as_ref().map(|t| t.rev) != Some(rev) {
            let tex = new_tex(res, cx, &img, rev);
            res.tex = Some(tex);
            res.hist_tone = None;
        }
        let Some(tex) = &res.tex else { return };
        let img_size = tex.size;
        cx.write(&res.view_params, &Params::new([0.0, 0.0, size.0, size.1], size, img_size, view, srgb, &tone).backdrop(crate::ui::backdrop()));
        if res.hist_tone != Some(tone) {
            res.hist_tone = Some(tone);
            cx.write(&res.hist_params, &Params::new([0.0; 4], (1.0, 1.0), img_size, View { center: [0.0; 2], zoom: 1.0 }, true, &tone));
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

pub struct HistWidget;

impl GpuWidget<State, Res> for HistWidget {
    fn prepare(&mut self, res: &mut Res, cx: &mut Prepare<'_, '_, State>) {
        let (size, srgb) = (cx.slot.size(), cx.srgb_blend());
        // From state, not the texture: the image widget may upload it later in this frame.
        let s = cx.state();
        let Some(img_size) = s.image.as_ref().map(|i| i.size()) else { return };
        let (view, tone) = (s.view, Tone { srgb_input: s.image.as_ref().is_some_and(|i| i.srgb), ..s.tone });
        cx.write(&res.hist_draw_params, &Params::new([0.0, 0.0, size.0, size.1], size, img_size, view, srgb, &tone));
    }

    fn draw(&self, res: &Res, cx: &mut Draw<'_, '_>) {
        if res.tex.is_some() {
            cx.quad(&res.hist_draw, &[&res.hist_draw_group]);
        }
    }
}
