//! Shader programs with explicit static bind-group layouts and render pipelines cached per
//! target format (zero runtime WGSL reflection / `naga` dependency).

use std::cell::RefCell;
use std::collections::HashMap;
use rune::wgpu;

/// Helper constructors for static [`wgpu::BindGroupLayoutEntry`] declarations.
pub mod binding {
    use rune::wgpu;

    /// A uniform buffer binding (`var<uniform>`).
    pub const fn uniform(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
        wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }
    }

    /// A non-multisampled 2D unsigned-integer texture binding (`texture_2d<u32>`).
    pub const fn texture_uint_2d(binding: u32, visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
        wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Uint,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        }
    }

    /// A storage buffer binding (`var<storage, read>` or `var<storage, read_write>`).
    pub const fn storage(binding: u32, visibility: wgpu::ShaderStages, read_only: bool) -> wgpu::BindGroupLayoutEntry {
        wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }
    }
}

fn layouts(device: &wgpu::Device, label: &str, groups: &[&[wgpu::BindGroupLayoutEntry]]) -> Vec<wgpu::BindGroupLayout> {
    groups
        .iter()
        .enumerate()
        .map(|(g, entries)| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(&format!("{label}/{g}")),
                entries,
            })
        })
        .collect()
}

/// Bind groups by group index, from resources in binding order.
fn bind(device: &wgpu::Device, layouts: &[wgpu::BindGroupLayout], group: usize, resources: &[wgpu::BindingResource<'_>]) -> wgpu::BindGroup {
    let entries: Vec<_> = resources.iter().enumerate().map(|(i, r)| wgpu::BindGroupEntry { binding: i as u32, resource: r.clone() }).collect();
    device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &layouts[group], entries: &entries })
}

fn module(device: &wgpu::Device, label: &str, wgsl: &str) -> wgpu::ShaderModule {
    device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some(label), source: wgpu::ShaderSource::Wgsl(wgsl.into()) })
}

/// A vertex + fragment program (entry points `vs` and `fs`, a 4-vertex triangle strip, opaque),
/// with one pipeline per target format, made on first use or by [`RenderProgram::warm`].
pub struct RenderProgram {
    label: String,
    module: wgpu::ShaderModule,
    groups: Vec<wgpu::BindGroupLayout>,
    layout: wgpu::PipelineLayout,
    blend: Option<wgpu::BlendState>,
    pipelines: RefCell<HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>>,
}

impl RenderProgram {
    pub fn new(device: &wgpu::Device, label: &str, wgsl: &str, group_entries: &[&[wgpu::BindGroupLayoutEntry]]) -> RenderProgram {
        let groups = layouts(device, label, group_entries);
        let refs: Vec<Option<&wgpu::BindGroupLayout>> = groups.iter().map(Some).collect();
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some(label), bind_group_layouts: &refs, immediate_size: 0 });
        RenderProgram { label: label.into(), module: module(device, label, wgsl), groups, layout, blend: None, pipelines: RefCell::default() }
    }

    /// Premultiplied-alpha blending instead of opaque writes.
    pub fn blended(mut self) -> RenderProgram {
        self.blend = Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
        self.pipelines.get_mut().clear();
        self
    }

    /// Makes the pipeline for `format` now (the window's, on the worker), not at first draw.
    pub fn warm(&self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        self.pipeline(device, format);
    }

    pub fn pipeline(&self, device: &wgpu::Device, format: wgpu::TextureFormat) -> wgpu::RenderPipeline {
        self.pipelines
            .borrow_mut()
            .entry(format)
            .or_insert_with(|| {
                let m = &self.module;
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(&self.label),
                    layout: Some(&self.layout),
                    vertex: wgpu::VertexState { module: m, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                    fragment: Some(wgpu::FragmentState {
                        module: m,
                        entry_point: Some("fs"),
                        compilation_options: Default::default(),
                        targets: &[Some(wgpu::ColorTargetState { format, blend: self.blend, write_mask: wgpu::ColorWrites::ALL })],
                    }),
                    primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                    depth_stencil: None,
                    multisample: Default::default(),
                    multiview_mask: None,
                    cache: None,
                })
            })
            .clone()
    }

    /// A bind group for `group`, from resources in binding order (0, 1, …).
    pub fn bind(&self, device: &wgpu::Device, group: usize, resources: &[wgpu::BindingResource<'_>]) -> wgpu::BindGroup {
        bind(device, &self.groups, group, resources)
    }
}

/// A compute program: one entry point with explicit static bind-group layouts.
pub struct ComputeProgram {
    pub pipeline: wgpu::ComputePipeline,
    groups: Vec<wgpu::BindGroupLayout>,
}

impl ComputeProgram {
    pub fn new(
        device: &wgpu::Device,
        label: &str,
        wgsl: &str,
        entry: &str,
        group_entries: &[&[wgpu::BindGroupLayoutEntry]],
    ) -> ComputeProgram {
        let groups = layouts(device, label, group_entries);
        let refs: Vec<Option<&wgpu::BindGroupLayout>> = groups.iter().map(Some).collect();
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some(label), bind_group_layouts: &refs, immediate_size: 0 });
        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(label),
            layout: Some(&layout),
            module: &module(device, label, wgsl),
            entry_point: Some(entry),
            compilation_options: Default::default(),
            cache: None,
        });
        ComputeProgram { pipeline, groups }
    }

    pub fn bind(&self, device: &wgpu::Device, group: usize, resources: &[wgpu::BindingResource<'_>]) -> wgpu::BindGroup {
        bind(device, &self.groups, group, resources)
    }

    /// Records one compute pass dispatching `groups` workgroups.
    pub fn dispatch(&self, encoder: &mut wgpu::CommandEncoder, bind_groups: &[&wgpu::BindGroup], workgroups: [u32; 3]) {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&self.pipeline);
        for (i, g) in bind_groups.iter().enumerate() {
            pass.set_bind_group(i as u32, *g, &[]);
        }
        pass.dispatch_workgroups(workgroups[0], workgroups[1], workgroups[2]);
    }
}

/// A uniform buffer holding one `T`.
pub struct Uniform<T> {
    pub buffer: wgpu::Buffer,
    _t: std::marker::PhantomData<T>,
}

impl<T: bytemuck::Pod> Uniform<T> {
    pub fn new(device: &wgpu::Device, label: &str) -> Uniform<T> {
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: std::mem::size_of::<T>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Uniform { buffer, _t: std::marker::PhantomData }
    }

    pub fn binding(&self) -> wgpu::BindingResource<'_> {
        self.buffer.as_entire_binding()
    }
}
