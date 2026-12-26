//! Consume a final pixel-aligned Normal layer in the surface packer. This
//! removes the intermediate RGBA32F write and read, even with a complex
//! backdrop. Keep the ordinary walk available on every admission failure.

use effectcraft_color::BlendMode;
use effectcraft_effects::Buf;
use effectcraft_project::{ItemId, Layer, LayerSource, Quality};
use effectcraft_raster::{Image, Sampling};
use effectcraft_render::{EvalCtx, Renderer, styles};
use effectcraft_time::Tick;

use crate::context::{Enc, GpuImage, init_resource};
use crate::walk;
use crate::yuv::{Composite, MovieInput, YuvPipe};

pub(in crate::yuv) struct CompositePipe {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::ComputePipeline,
}

impl YuvPipe {
    fn composite_pipe(&self, device: &wgpu::Device) -> Option<&CompositePipe> {
        self.composite
            .get_or_init(|| {
                init_resource(device, "surface composite", || {
                    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                        label: Some("surface composite"),
                        source: wgpu::ShaderSource::Wgsl(
                            concat!(include_str!("../../shaders/yuv.wgsl"), "\n", include_str!("../../shaders/yuv_composite.wgsl")).into(),
                        ),
                    });
                    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                        label: Some("surface layer"),
                        entries: &[
                            wgpu::BindGroupLayoutEntry {
                                binding: 0,
                                visibility: wgpu::ShaderStages::COMPUTE,
                                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                                count: None,
                            },
                            wgpu::BindGroupLayoutEntry {
                                binding: 1,
                                visibility: wgpu::ShaderStages::COMPUTE,
                                ty: wgpu::BindingType::Texture {
                                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                                    view_dimension: wgpu::TextureViewDimension::D2,
                                    multisampled: false,
                                },
                                count: None,
                            },
                        ],
                    });
                    let bindings = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some("surface composite"),
                        bind_group_layouts: &[Some(&self.bgl), Some(&layout)],
                        immediate_size: 0,
                    });
                    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                        label: Some("surface composite"),
                        layout: Some(&bindings),
                        module: &module,
                        entry_point: Some("yuv420"),
                        compilation_options: wgpu::PipelineCompilationOptions { constants: &[("SEMIPLANAR", 1.0)], ..Default::default() },
                        cache: None,
                    });
                    CompositePipe { layout, pipeline }
                })
                .map_err(|err| log::warn!(target: "effectcraft_gpu", "surface composite unavailable: {err}"))
                .ok()
            })
            .as_ref()
    }
}

pub(super) fn render(e: &mut Enc, pipe: &YuvPipe, r: &Renderer, comp: ItemId, t: Tick, size: (u32, u32)) -> Option<MovieInput> {
    let mut composite = None;
    let canvas = walk::render_with_tail(e, r, comp, t, |e, ctx, layer| {
        composite = prepare(e, pipe, r, ctx, layer, size);
        composite.is_some()
    })?;
    Some(MovieInput { canvas, composite })
}

fn prepare(e: &mut Enc, pipe: &YuvPipe, r: &Renderer, ctx: &EvalCtx, layer: &Layer, size: (u32, u32)) -> Option<Composite> {
    if !matches!(layer.source, LayerSource::Footage { .. } | LayerSource::Solid { .. } | LayerSource::Shape | LayerSource::Text)
        || layer.switches.adjustment
        || layer.blend_mode != BlendMode::Normal
        || layer.preserve_transparency
        || layer.track_matte.is_some()
        || r.quality(layer) == Quality::Wireframe
        || (layer.switches.effects && layer.effects().is_some_and(|fx| !fx.children.is_empty()))
        || r.pipe().to_blend().is_some()
        || r.profile.is_some()
        || styles::active(ctx, layer)
        || r.paired_effect_motion(ctx, layer)
    {
        return None;
    }
    let opacity = r.layer_opacity(ctx, layer);
    if !opacity.is_finite() || opacity <= 0.0 {
        return None;
    }

    // Use the same source selection as draw_picture / composite_layer.
    // Reject non-integral transforms before allocating a GPU texture.
    let place = |body: &Buf| {
        let at = r.placement(ctx, layer, body);
        let [m] = at.matrices.as_slice() else { return None };
        let [[a, b, x], [c, d, y], last] = m.0;
        if matches!(at.sampling, Sampling::Bicubic)
            || [a, b, c, d] != [1.0, 0.0, 0.0, 1.0]
            || last != [0.0, 0.0, 1.0]
            || x.fract() != 0.0
            || y.fract() != 0.0
            || x >= f64::from(size.0)
            || y >= f64::from(size.1)
            || x <= -f64::from(body.img.width)
            || y <= -f64::from(body.img.height)
        {
            return None;
        }
        Some([x as i32, y as i32])
    };
    let (origin, src) = if let Some(p) = walk::picture(r, ctx, layer) {
        let shape = Buf { img: Image { width: p.img.width, height: p.img.height, data: Vec::new() }, offset: [0.0; 2], scale: p.scale };
        (place(&shape)?, e.g.upload_picture(&p.img, p.conversion)?)
    } else {
        let st = r.styled_layer(ctx, layer)?;
        if !st.plain {
            return None;
        }
        (place(&st.body)?, e.g.upload_buf(&st.body)?)
    };
    pipe.composite_pipe(&e.g.device)?.bind(e, &src, size, origin, opacity.min(1.0), r.pipe().levels)
}

impl CompositePipe {
    fn bind(&self, e: &Enc, src: &GpuImage, size: (u32, u32), [x, y]: [i32; 2], opacity: f32, levels: Option<f32>) -> Option<Composite> {
        let extent = src.texture.size();
        if (extent.width, extent.height) != (src.width, src.height) {
            return None;
        }
        let params = [x as u32, y as u32, opacity.to_bits(), levels.unwrap_or(0.0).to_bits(), levels.map_or(0.0, |l| 1.0 / l).to_bits(), 0, 0, 0];
        let uniform = e.g.buffer_init(Some("surface layer"), bytemuck::cast_slice(&params), wgpu::BufferUsages::UNIFORM);
        e.uses(src);
        let view = src.texture.create_view(&Default::default());
        let group = e.g.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("surface layer"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
            ],
        });
        let span = |start: i32, len: u32, bound: u32| {
            let start = i64::from(start);
            (i64::from(bound).min(start + i64::from(len)) - start.max(0)).max(0) as u64
        };
        let loads = span(x, src.width, size.0) * span(y, src.height, size.1);
        Some(Composite { pipeline: self.pipeline.clone(), group, loads })
    }
}
