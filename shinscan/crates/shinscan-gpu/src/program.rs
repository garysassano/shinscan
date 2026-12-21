//! Shader programs whose bind-group layouts come from the WGSL (naga reflection), with render
//! pipelines cached per target format.

use std::cell::RefCell;
use std::collections::HashMap;
use rune::wgpu;

/// Explicit bind-group layouts reflected from `wgsl`, one per group. Visibility is the stages
/// whose entry points use the binding, so one layout serves every format's pipeline.
fn reflect(device: &wgpu::Device, label: &str, wgsl: &str) -> Vec<wgpu::BindGroupLayout> {
    use naga::{AddressSpace as A, ImageClass as C, ScalarKind as K, ShaderStage as St, TypeInner as T};
    let module = naga::front::wgsl::parse_str(wgsl).unwrap_or_else(|e| panic!("{label}: {}", e.emit_to_string(wgsl)));
    let info = naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
        .validate(&module)
        .unwrap_or_else(|e| panic!("{label}: {}", e.emit_to_string(wgsl)));
    let mut groups: Vec<Vec<wgpu::BindGroupLayoutEntry>> = Vec::new();
    for (handle, var) in module.global_variables.iter() {
        let Some(rb) = &var.binding else { continue };
        let mut visibility = wgpu::ShaderStages::NONE;
        for (i, ep) in module.entry_points.iter().enumerate() {
            if !info.get_entry_point(i)[handle].is_empty() {
                visibility |= match ep.stage {
                    St::Vertex => wgpu::ShaderStages::VERTEX,
                    St::Fragment => wgpu::ShaderStages::FRAGMENT,
                    St::Compute => wgpu::ShaderStages::COMPUTE,
                    _ => wgpu::ShaderStages::NONE,
                };
            }
        }
        let ty = match (var.space, &module.types[var.ty].inner) {
            (A::Uniform, _) => wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            (A::Storage { access }, _) => wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: !access.contains(naga::StorageAccess::STORE) },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            (A::Handle, T::Sampler { comparison }) => {
                wgpu::BindingType::Sampler(if *comparison { wgpu::SamplerBindingType::Comparison } else { wgpu::SamplerBindingType::Filtering })
            }
            (A::Handle, T::Image { dim, arrayed, class }) => {
                let view_dimension = match (dim, arrayed) {
                    (naga::ImageDimension::D1, _) => wgpu::TextureViewDimension::D1,
                    (naga::ImageDimension::D2, false) => wgpu::TextureViewDimension::D2,
                    (naga::ImageDimension::D2, true) => wgpu::TextureViewDimension::D2Array,
                    (naga::ImageDimension::D3, _) => wgpu::TextureViewDimension::D3,
                    (naga::ImageDimension::Cube, false) => wgpu::TextureViewDimension::Cube,
                    (naga::ImageDimension::Cube, true) => wgpu::TextureViewDimension::CubeArray,
                };
                match class {
                    C::Sampled { kind, multi } => wgpu::BindingType::Texture {
                        sample_type: match kind {
                            K::Uint => wgpu::TextureSampleType::Uint,
                            K::Sint => wgpu::TextureSampleType::Sint,
                            _ => wgpu::TextureSampleType::Float { filterable: true },
                        },
                        view_dimension,
                        multisampled: *multi,
                    },
                    C::Depth { multi } => wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension, multisampled: *multi },
                    C::Storage { format, access } => wgpu::BindingType::StorageTexture {
                        access: match (access.contains(naga::StorageAccess::LOAD), access.contains(naga::StorageAccess::STORE)) {
                            (true, true) => wgpu::StorageTextureAccess::ReadWrite,
                            (true, false) => wgpu::StorageTextureAccess::ReadOnly,
                            _ => wgpu::StorageTextureAccess::WriteOnly,
                        },
                        format: storage_format(*format),
                        view_dimension,
                    },
                    C::External => panic!("{label}: external textures are not supported"),
                }
            }
            (space, _) => panic!("{label}: binding in unsupported space {space:?}"),
        };
        let g = rb.group as usize;
        if groups.len() <= g {
            groups.resize_with(g + 1, Vec::new);
        }
        groups[g].push(wgpu::BindGroupLayoutEntry { binding: rb.binding, visibility, ty, count: None });
    }
    groups
        .iter()
        .enumerate()
        .map(|(g, entries)| device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some(&format!("{label}/{g}")), entries }))
        .collect()
}

fn storage_format(f: naga::StorageFormat) -> wgpu::TextureFormat {
    use naga::StorageFormat as N;
    use wgpu::TextureFormat as W;
    match f {
        N::R32Uint => W::R32Uint,
        N::R32Float => W::R32Float,
        N::Rgba8Unorm => W::Rgba8Unorm,
        N::Rgba8Uint => W::Rgba8Uint,
        N::Rgba16Uint => W::Rgba16Uint,
        N::Rgba16Float => W::Rgba16Float,
        N::Rgba32Float => W::Rgba32Float,
        other => panic!("storage format {other:?} not mapped yet"),
    }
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
    pub fn new(device: &wgpu::Device, label: &str, wgsl: &str) -> RenderProgram {
        let groups = reflect(device, label, wgsl);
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

/// A compute program: one entry point, layouts reflected like [`RenderProgram`]'s.
pub struct ComputeProgram {
    pub pipeline: wgpu::ComputePipeline,
    groups: Vec<wgpu::BindGroupLayout>,
}

impl ComputeProgram {
    pub fn new(device: &wgpu::Device, label: &str, wgsl: &str, entry: &str) -> ComputeProgram {
        let groups = reflect(device, label, wgsl);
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
