//! Opt-in BGRA-first control for native NV12 exports. The two passes
//! always share a command buffer, so even concurrent exports can share
//! one intermediate on the device queue. Never map the intermediate.

use std::sync::{Mutex, OnceLock};

use crate::context::init_resource;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

#[derive(Default)]
pub(super) struct Control {
    pipeline: OnceLock<Option<wgpu::RenderPipeline>>,
    texture: Mutex<Option<wgpu::Texture>>,
}

impl Control {
    pub fn bytes(&self) -> u64 {
        self.texture.lock().ok().and_then(|t| t.as_ref().map(|t| u64::from(t.width()) * u64::from(t.height()) * 4)).unwrap_or(0)
    }

    pub fn trim(&self) {
        if let Ok(mut target) = self.texture.lock() {
            *target = None;
        }
    }

    pub fn prepare(&self, device: &wgpu::Device, (width, height): (u32, u32)) -> Option<Pass> {
        // One additional bounded allocation per context. Larger renders
        // retain their ordinary packer, with a decline receipt.
        if u64::from(width) * u64::from(height) > (32 << 20) / 4 {
            return None;
        }
        let pipeline = self
            .pipeline
            .get_or_init(|| init_resource(device, "BGRA control", || pipeline(device)).inspect_err(|err| log::warn!(target: "effectcraft_gpu", "{err}")).ok())
            .as_ref()?
            .clone();
        let mut target = self.texture.lock().ok()?;
        if target.as_ref().is_none_or(|t| (t.width(), t.height()) != (width, height)) {
            *target = None;
            *target = Some(
                init_resource(device, "BGRA target", || {
                    device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("BGRA control"),
                        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: FORMAT,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                    })
                })
                .inspect_err(|err| log::warn!(target: "effectcraft_gpu", "{err}"))
                .ok()?,
            );
        }
        Some(Pass { pipeline, view: target.as_ref()?.create_view(&Default::default()) })
    }
}

fn pipeline(device: &wgpu::Device) -> wgpu::RenderPipeline {
    let label = Some("BGRA control");
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label,
        source: wgpu::ShaderSource::Wgsl(concat!(include_str!("../shaders/yuv.wgsl"), "\n", include_str!("../shaders/bgra_first.wgsl")).into()),
    });
    // RGBA32F is unfilterable on devices without FLOAT32_FILTERABLE.
    let group = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label,
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
        ],
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label, bind_group_layouts: &[Some(&group)], immediate_size: 0 });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label,
        layout: Some(&layout),
        vertex: wgpu::VertexState { module: &module, entry_point: Some("bgra_vertex"), compilation_options: Default::default(), buffers: &[] },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("bgra_pixel"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState { format: FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

pub(super) struct Pass {
    pipeline: wgpu::RenderPipeline,
    pub view: wgpu::TextureView,
}

impl Pass {
    pub fn record(&self, device: &wgpu::Device, enc: &mut wgpu::CommandEncoder, uniform: &wgpu::Buffer, source: &wgpu::TextureView) {
        let label = Some("BGRA control");
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label,
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(source) },
            ],
        });
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.draw(0..3, 0..1);
    }
}
