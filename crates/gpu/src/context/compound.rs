//! Optional Compound Blur map binding. Keep its extra layout and shader out of
//! ordinary effect pipelines, including on devices that reject the third input.

use std::sync::OnceLock;

use super::{Enc, GpuContext, GpuImage, KernelImages, Params, build_pipeline, init_resource, kernel_module, tex_entry};

const ENTRY: &str = "fxn_cb_direct";

#[derive(Clone)]
pub(crate) struct DirectMap {
    pub(crate) limits: wgpu::Limits,
    pipeline: OnceLock<Option<MapPipeline>>,
}

impl DirectMap {
    pub(super) fn new(limits: wgpu::Limits) -> Self {
        Self { limits, pipeline: OnceLock::new() }
    }

    pub(crate) fn pipeline(&self, g: &GpuContext) -> Option<&MapPipeline> {
        self.pipeline
            .get_or_init(|| {
                let slots = self.limits.max_sampled_textures_per_shader_stage;
                if slots < 3 {
                    log::warn!("gpu: using Compound Blur map rows: direct sampling needs 3 sampled textures per shader stage, device allows {slots}");
                    return None;
                }
                MapPipeline::build(g).inspect_err(|why| log::warn!("gpu: using Compound Blur map rows: {why}")).ok()
            })
            .as_ref()
    }
}

#[derive(Clone)]
pub(crate) struct MapPipeline {
    layout: wgpu::BindGroupLayout,
    pipe: wgpu::ComputePipeline,
}

impl MapPipeline {
    fn build(g: &GpuContext) -> Result<Self, String> {
        let device = &g.device;
        let layout = init_resource(device, ENTRY, || {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some(ENTRY), entries: &[tex_entry(0)] })
        })?;
        let pipeline_layout = init_resource(device, ENTRY, || {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(ENTRY),
                bind_group_layouts: &[Some(&g.bgl), Some(&layout)],
                immediate_size: 0,
            })
        })?;
        let module = kernel_module(device, ENTRY, &[include_str!("../shaders/fx_noise.wgsl"), include_str!("../shaders/compound_direct.wgsl")])?;
        let pipe = build_pipeline(device, &module, &pipeline_layout, ENTRY)?;
        Ok(Self { layout, pipe })
    }

    pub(crate) fn blend(&self, e: &mut Enc, map: &GpuImage, levels: &[GpuImage], out: &GpuImage) {
        e.uses(map);
        let view = map.texture.create_view(&Default::default());
        let group = e.g.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(ENTRY),
            layout: &self.layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
        });
        let groups = (out.width.div_ceil(16), out.height.div_ceil(16));
        for (k, pair) in levels.windows(2).enumerate() {
            let mut p = Params::default();
            p.u[0][0] = k as u32;
            let images = KernelImages { src: &pair[0], aux: Some(&pair[1]), out };
            e.dispatch_bound((ENTRY, &self.pipe), &p, images, None, groups, Some(&group));
        }
    }
}

#[cfg(test)]
#[test]
fn direct_map_matches_rows_past_the_binding_limit_and_falls_back_without_a_third_texture() {
    use effectcraft_effects::{Buf, EffectCtx, EffectEnv, EffectHost, LayerPixels};
    use effectcraft_keyframe::Value;
    use effectcraft_render::{Accelerator, FxStep};

    let Some(shared) = crate::tests::gpu() else { return };
    let mut reference = shared.context().without_kernel("classic3d");
    reference.direct_blur_map = None;
    let reference = crate::Gpu::from_context(reference);
    // Disable the row kernel so a silent fallback cannot pass the parity check.
    let mut direct = shared.context().without_kernel("fxn_cb_level");
    let limits = wgpu::Limits { max_storage_buffer_binding_size: 32 * 30 * 16, ..direct.device.limits() };
    direct.upload_staging = crate::upload::Staging::new(Some(limits.clone()));
    direct.direct_blur_map = Some(DirectMap::new(limits.clone()));
    let direct = crate::Gpu::from_context(direct);
    let mut fallback = shared.context().without_kernel("classic3d");
    fallback.upload_staging = crate::upload::Staging::default();
    fallback.direct_blur_map = Some(DirectMap::new(wgpu::Limits { max_sampled_textures_per_shader_stage: 2, ..limits }));
    let fallback = crate::Gpu::from_context(fallback);
    let input = Buf { img: crate::tests::pattern(7, 16, 16), offset: [0.0; 2], scale: 1.0 };
    let spec = effectcraft_effects::find("ec.blur.compound").unwrap();
    struct Map;
    impl EffectHost for Map {
        fn layer(&self, _: u64, _: bool) -> Option<LayerPixels> {
            let buf = Buf { img: crate::tests::pattern(11, 13, 9), offset: [0.0; 2], scale: 1.0 };
            Some(LayerPixels { buf, size: [13.0, 9.0] })
        }

        fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
            None
        }
    }
    let env = EffectEnv { host: Some(&Map), ..Default::default() };
    for stretch in [None, Some(false), Some(true)] {
        let mut params = effectcraft_effects::Params::default();
        if let Some(stretch) = stretch {
            params.values.insert("blurLayer".into(), Value::Layer(Some(1)));
            params.values.insert("stretchMapToFit".into(), Value::Bool(stretch));
        }
        for (blur, invert) in [(4.0, false), (4.1, true), (4.0, true)] {
            params.values.insert("maximumBlur".into(), crate::tests::n(blur));
            params.values.insert("invertBlur".into(), Value::Bool(invert));
            let ctx = || EffectCtx { params: &params, time: 0.0, layer_size: [16.0; 2], seed: 0, adjustment: false, env };
            let run = |gpu: &crate::Gpu| gpu.effects(&[FxStep { spec, ctx: ctx() }], &input, None);
            let cpu = (spec.render)(&ctx(), input.clone());
            let expected = run(&reference).unwrap();
            let actual = run(&direct).unwrap();
            assert_eq!((actual.offset, actual.scale), (cpu.offset, cpu.scale));
            let diff = crate::tests::diff(&cpu.img, &actual.img, 1e-3);
            assert_eq!(diff.over, 0, "blur {blur}, stretch {stretch:?}, invert {invert}: {diff:?}");
            assert_eq!(actual.offset, expected.offset);
            assert_eq!((actual.img.width, actual.img.height), (expected.img.width, expected.img.height));
            assert_eq!(bytemuck::cast_slice::<_, u32>(&actual.img.data), bytemuck::cast_slice::<_, u32>(&expected.img.data));
            let before = fallback.context().transfer_stats();
            let copied = run(&fallback);
            if blur > 4.0 {
                assert!(copied.is_none());
                assert_eq!(before, fallback.context().transfer_stats());
            } else {
                assert_eq!(copied.unwrap().img, expected.img);
            }
        }
    }
}
