//! Consume a final translated Normal layer in the movie packer. This
//! removes the intermediate RGBA32F write and read, even with a complex
//! backdrop. Keep the ordinary walk available on every admission failure.

use effectcraft_color::BlendMode;
use effectcraft_effects::Buf;
use effectcraft_project::{ItemId, Layer, LayerSource, Quality};
use effectcraft_raster::yuv::Codes420;
use effectcraft_raster::{Image, Sampling};
use effectcraft_render::{EvalCtx, MoviePack, Placement, Renderer, styles};
use effectcraft_time::Tick;

use crate::context::{Enc, GpuImage, init_resource};
use crate::walk;
use crate::yuv::{Composite, Conversion, MovieInput, YuvPipe};

#[derive(Clone, Copy)]
pub(in crate::yuv) enum Output {
    Planar,
    Surface,
    Bytes(MoviePack),
}

pub(in crate::yuv) struct CompositePipe {
    semiplanar: bool,
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::ComputePipeline,
}

impl YuvPipe {
    fn composite_pipe(&self, device: &wgpu::Device, output: Output) -> Option<&CompositePipe> {
        let (index, entry, shader) = match output {
            Output::Planar => (0, "composite420", include_str!("../../shaders/yuv_composite.wgsl")),
            Output::Surface => (1, "composite420", include_str!("../../shaders/yuv_composite.wgsl")),
            Output::Bytes(_) => (2, "movie8", include_str!("../../shaders/movie8.wgsl")),
        };
        let semiplanar = matches!(output, Output::Surface);
        self.composite[index]
            .get_or_init(|| {
                init_resource(device, "surface composite", || {
                    let source = [include_str!("../../shaders/yuv.wgsl"), include_str!("../../shaders/movie_layer.wgsl"), shader].join("\n");
                    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                        label: Some("surface composite"),
                        source: wgpu::ShaderSource::Wgsl(source.into()),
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
                        entry_point: Some(entry),
                        compilation_options: wgpu::PipelineCompilationOptions {
                            constants: &[("SEMIPLANAR", if semiplanar { 1.0 } else { 0.0 })],
                            ..Default::default()
                        },
                        cache: None,
                    });
                    CompositePipe { semiplanar, layout, pipeline }
                })
                .map_err(|err| log::warn!(target: "effectcraft_gpu", "surface composite unavailable: {err}"))
                .ok()
            })
            .as_ref()
    }
}

/// Ordinary planar chroma averages just the pixels present at odd edges.
/// Mean-colour encoders need a different rounding and replication rule.
pub(in crate::yuv) fn planar(
    e: &mut Enc,
    pipe: &YuvPipe,
    r: &Renderer,
    comp: ItemId,
    t: Tick,
    (w, h): (u32, u32),
    conversion: Conversion,
) -> Option<MovieInput> {
    let codes = conversion.output().codes;
    let columns = if codes == Codes420::Ten { 32 } else { 64 };
    if codes == Codes420::EightMean || w.div_ceil(columns) > e.g.device.limits().max_compute_workgroups_per_dimension {
        return walk::render(e, r, comp, t).map(MovieInput::from);
    }
    render(e, pipe, r, comp, t, (w, h), Output::Planar)
}

pub(in crate::yuv) fn render(e: &mut Enc, pipe: &YuvPipe, r: &Renderer, comp: ItemId, t: Tick, size: (u32, u32), output: Output) -> Option<MovieInput> {
    let mut tail = None;
    let mut canvas = walk::render_with_tail(e, r, comp, t, |e, ctx, layer, first| {
        tail = prepare(e, r, ctx, layer, first).map(|draw| (draw, first));
        tail.is_some()
    })?;
    let Some((Draw { at, src, opacity, bounded }, clear)) = tail else { return Some(canvas.into()) };
    let levels = r.pipe().levels;
    let translation = origin(&at, &src, size);
    // Retain fused packing for subpixel translations. Recover exact float
    // values before the first interpolation, as in the ordinary walk.
    let src = if src.texture.format() == wgpu::TextureFormat::Rgba8Unorm && translation.is_some_and(|xy| xy.iter().any(|v| v.fract() != 0.0)) {
        crate::ops::quantize(e, &src, 255.0)
    } else {
        src
    };
    let composite = translation.and_then(|origin| {
        let full_filter = matches!(at.sampling, Sampling::Bilinear) && !bounded;
        let layer = LayerInput { origin, opacity: opacity.min(1.0), levels, clear, full_filter };
        let repeat = matches!(output, Output::Bytes(MoviePack::Vp9Alpha(_)));
        pipe.composite_pipe(&e.g.device, output)?.bind(e, &src, size, layer, repeat)
    });
    if composite.is_none() {
        // An unsupported transform or unavailable pipeline must not cause
        // another frame request, upload or layer render.
        let src = if src.texture.format() == wgpu::TextureFormat::Rgba8Unorm { crate::ops::quantize(e, &src, 255.0) } else { src };
        canvas = walk::place_uploaded(e, &canvas, &src, &at, BlendMode::Normal, opacity, levels);
        if let Some(levels) = levels {
            canvas = crate::ops::quantize(e, &canvas, levels);
        }
    }
    e.mem_gate();
    Some(MovieInput { canvas, composite })
}

struct Draw {
    at: Placement,
    src: GpuImage,
    opacity: f32,
    bounded: bool,
}

// A zero interpolation weight does not cancel a NaN, or an infinity
// produced by subtraction of opposite extremes. Prove both lerps safe
// for small sprites only. Never sweep a full movie texture on the CPU.
fn bounded_sprite(img: &Image) -> bool {
    img.data.len() <= 4096 && img.data.as_flattened().iter().all(|v| v.abs() <= f32::MAX / 16.0)
}

fn prepare(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, first: bool) -> Option<Draw> {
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
    let (at, src, bounded) = if let Some((frame, scale)) = walk::movie_levels(r, ctx, layer) {
        // Only a lone full-opacity layer can defer expansion to canvas_pixel.
        // The bind below also requires a single integer-aligned tap.
        let src = if first && opacity >= 1.0 { e.g.upload_movie_texture(&frame)? } else { e.upload_levels(&frame)? };
        let shape = Buf { img: Image { width: src.width, height: src.height, data: Vec::new() }, offset: [0.0; 2], scale };
        // All four components come from bytes, so no NaN or overflow is possible.
        (r.placement(ctx, layer, &shape), src, true)
    } else if let Some(p) = walk::picture(r, ctx, layer) {
        if p.img.is_empty() {
            return None;
        }
        let shape = Buf { img: Image { width: p.img.width, height: p.img.height, data: Vec::new() }, offset: [0.0; 2], scale: p.scale };
        (r.placement(ctx, layer, &shape), e.g.upload_picture(&p.img, p.conversion)?, p.conversion.is_none() && bounded_sprite(&p.img))
    } else {
        let st = r.styled_layer(ctx, layer)?;
        if !st.plain || st.body.img.is_empty() {
            return None;
        }
        (r.placement(ctx, layer, &st.body), e.g.upload_buf(&st.body)?, bounded_sprite(&st.body.img))
    };
    Some(Draw { at, src, opacity, bounded })
}

fn origin(at: &Placement, src: &GpuImage, size: (u32, u32)) -> Option<[f32; 2]> {
    let [m] = at.matrices.as_slice() else { return None };
    let [[a, b, x], [c, d, y], last] = m.0;
    if matches!(at.sampling, Sampling::Bicubic)
        || [a, b, c, d] != [1.0, 0.0, 0.0, 1.0]
        || last != [0.0, 0.0, 1.0]
        || !x.is_finite()
        || !y.is_finite()
        || (!matches!(at.sampling, Sampling::Bilinear) && (x.fract() != 0.0 || y.fract() != 0.0))
        || x >= f64::from(size.0)
        || y >= f64::from(size.1)
        || x <= -f64::from(src.width)
        || y <= -f64::from(src.height)
    {
        return None;
    }
    // Match the precision of the inverse translation uploaded by warp_plan.
    Some([x as f32, y as f32])
}

struct LayerInput {
    origin: [f32; 2],
    opacity: f32,
    levels: Option<f32>,
    clear: bool,
    full_filter: bool,
}

impl CompositePipe {
    fn bind(&self, e: &Enc, src: &GpuImage, size: (u32, u32), layer: LayerInput, repeat: bool) -> Option<Composite> {
        let LayerInput { origin: [x, y], opacity, levels, clear, full_filter } = layer;
        let extent = src.texture.size();
        if (extent.width, extent.height) != (src.width, src.height) {
            return None;
        }
        // A filtered axis includes the leading pixel where only the
        // second tap touches the source, even when its weight is zero.
        let dx = u32::from(full_filter || x.fract() != 0.0);
        let dy = u32::from(full_filter || y.fract() != 0.0);
        // On a clear canvas with unit opacity and no interpolation,
        // canvas_pixel quantizes the original UNORM code directly. Any mix
        // needs exact expand_u8 values before it, even for a single layer.
        let bytes_per_load = if src.texture.format() == wgpu::TextureFormat::Rgba8Unorm {
            if !clear || opacity != 1.0 || levels != Some(255.0) || dx != 0 || dy != 0 {
                return None;
            }
            4
        } else {
            16
        };
        let params = [
            x.to_bits(),
            y.to_bits(),
            opacity.to_bits(),
            levels.unwrap_or(0.0).to_bits(),
            levels.map_or(0.0, |l| 1.0 / l).to_bits(),
            u32::from(clear),
            dx,
            dy,
        ];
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
        let span = |start: f32, len: u32, bound: u32, extra: u32| {
            let first = start.ceil() as i64;
            let end = first + i64::from(len);
            let visible = (i64::from(bound).min(end) - (first - i64::from(extra)).max(0)).max(0) as u64;
            // VP9 colour repeats the last column and row for the mean.
            visible + u64::from(repeat && !bound.is_multiple_of(2) && visible > 0 && end >= i64::from(bound))
        };
        let samples = |n: u32| u64::from(n) + u64::from(repeat && !n.is_multiple_of(2));
        let backdrop = if clear { 0 } else { samples(size.0) * samples(size.1) };
        let taps = u64::from((1 + dx) * (1 + dy));
        let loads = backdrop + taps * span(x, src.width, size.0, dx) * span(y, src.height, size.1, dy);
        Some(Composite { semiplanar: self.semiplanar, pipeline: self.pipeline.clone(), group, loads, bytes_per_load })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Pattern, Scene, gpu, opts, set, v3};
    use crate::yuv::surface::conversion;
    use crate::yuv::{Packing, Target, start_for};
    use effectcraft_keyframe::Value;
    use effectcraft_project::BitDepth;
    use effectcraft_raster::yuv::surface::Format;
    use effectcraft_render::{Backend, FootageSource, RenderOpts};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Counted(AtomicUsize);

    impl FootageSource for Counted {
        fn frame(&self, item: ItemId, footage: &effectcraft_project::Footage, t: Tick) -> Option<Arc<Image>> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Pattern.frame(item, footage, t)
        }
    }

    #[test]
    fn zero_weight_neighbours_can_change_aligned_and_one_axis_samples() {
        for neighbour in [f32::NAN, f32::INFINITY, -f32::MAX] {
            let mut img = Image::new(2, 2);
            let a = if neighbour.is_finite() { f32::MAX } else { 0.5 };
            img.data.fill([a, 0.0, 0.0, 1.0]);
            img.data[3][0] = neighbour;
            assert!(!bounded_sprite(&img));
            for (x, y) in [(0.5, 0.5), (0.5, 0.75), (0.75, 0.5)] {
                assert!(img.sample_bilinear(x, y)[0].is_nan());
            }
        }
    }

    #[test]
    fn bilinear_warp_keeps_leading_halo_and_zero_weight_taps() {
        struct Extreme;
        impl FootageSource for Extreme {
            fn frame(&self, _: ItemId, _: &effectcraft_project::Footage, _: Tick) -> Option<Arc<Image>> {
                let mut img = Image::new(4, 4);
                img.data.fill([0.4, 0.2, 0.1, 1.0]);
                img.data[0][0] = f32::INFINITY;
                img.data[5][1] = f32::MAX;
                img.data[6][1] = -f32::MAX;
                img.data[10][2] = f32::NAN;
                Some(Arc::new(img))
            }
        }
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let mut s = Scene::new(BitDepth::Bpc32);
        s.comp.width = 16;
        s.comp.height = 10;
        *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
        let top = s.footage(4, 4);
        s.push(top);
        for (x, y) in [(8.0, 5.0), (8.25, 5.0), (8.0, 5.25)] {
            set(&mut s.p.comp_mut(s.cid).unwrap().layers[0], "transform/position", v3(x, y));
            let mut r = Renderer::new(&s.p, &Extreme, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(gpu);
            let pack = |fuse: bool| {
                crate::yuv::start(&mut Enc::new(g), pipe, (16, 10), [0.1; 3], Conversion::Main10, |e| {
                    if !fuse {
                        return walk::render(e, &r, s.cid, Tick::ZERO).map(MovieInput::from);
                    }
                    let input = planar(e, pipe, &r, s.cid, Tick::ZERO, (16, 10), Conversion::Main10)?;
                    assert_eq!(input.composite.as_ref()?.loads, 5 * 5 * 4);
                    Some(input)
                })
                .unwrap()
                .finish()
                .unwrap()
            };
            assert_eq!(pack(false), pack(true), "translated to {x},{y}");
        }
    }

    #[test]
    fn compare_clipped_footage_over_translucent_card_with_two_pass_output() {
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let pipeline = pipe.surface_pipeline(&g.device, None).unwrap();
        let bg = [0.21, 0.67, 0.45];
        for (depth, format, w, backdrop) in [
            (BitDepth::Bpc8, Format::Nv12 { dither: false }, 68, true),
            (BitDepth::Bpc16, Format::Nv12 { dither: true }, 68, true),
            (BitDepth::Bpc32, Format::P010Le, 66, true),
            (BitDepth::Bpc32, Format::P010Le, 3840, true),
            (BitDepth::Bpc32, Format::P010Le, 3840, false),
            (BitDepth::Bpc8, Format::Nv12 { dither: false }, 68, false),
        ] {
            let mut s = Scene::new(depth);
            s.comp.width = w;
            s.comp.height = 34;
            *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
            if backdrop {
                let mut card = s.solid([0.17, 0.39, 0.52], w, 34);
                set(&mut card, "transform/opacity", Value::Scalar(43.0));
                s.push(card);
            }
            let mut top = s.footage(40, 24);
            set(&mut top, "transform/opacity", Value::Scalar(73.0));
            s.push(top);
            // The 40x24 layer is anchored at (20, 12). Count the visible
            // filter footprint, including transparent taps at either edge.
            for (x, y, taps) in [
                (13.0, 24.0, Some(33 * 22_u64)),
                (f64::from(w) - 8.0, 24.0, Some(28 * 22)),
                (30.25, 24.0, Some(41 * 22 * 2)),
                (13.0, 24.25, Some(33 * 22 * 2)),
                (1.25, 24.25, Some(22 * 22 * 4)),
                (f64::from(w) - 1.25, 24.25, Some(22 * 22 * 4)),
                (30.25, 24.0, None),
            ] {
                let layer = &mut s.p.comp_mut(s.cid).unwrap().layers[0];
                layer.switches.sampling = if taps.is_some() { effectcraft_project::Sampling::Bilinear } else { effectcraft_project::Sampling::Bicubic };
                set(layer, "transform/position", v3(x, y));
                let source = Counted::default();
                let mut r = Renderer::new(&s.p, &source, RenderOpts { backend: Backend::Gpu, ..opts() });
                r.accel = Some(gpu);
                let pack = |fuse: bool| {
                    // Exercise the same shader on adapters without direct mapping.
                    let packing = Packing { target: Target::StagedSurface, pipeline, resize: None };
                    let pending = start_for(&mut Enc::new(g), pipe, (w, 34), bg, conversion(format), packing, |e| {
                        if fuse {
                            let input = render(e, pipe, &r, s.cid, Tick::ZERO, (w, 34), Output::Surface)?;
                            assert_eq!(input.composite.is_some(), taps.is_some(), "{depth:?} at {x},{y}");
                            Some(input)
                        } else {
                            walk::render(e, &r, s.cid, Tick::ZERO).map(MovieInput::from)
                        }
                    })
                    .unwrap();
                    pending.lease(format).unwrap().bytes().to_vec()
                };
                let expected = pack(false);
                let requests = source.0.swap(0, Ordering::Relaxed);
                let before = g.packed_movie_traffic();
                let got = pack(true);
                let reads = g.packed_movie_traffic().texture_reads - before.texture_reads;
                if let Some(taps) = taps {
                    let full = 16 * u64::from(w) * 34;
                    assert!(if backdrop { reads > full } else { reads < full });
                    assert_eq!(reads, 16 * taps + if backdrop { full } else { 0 }, "{depth:?} at {x},{y}");
                }
                assert_eq!(source.0.load(Ordering::Relaxed), requests, "repeated source read at {x},{y}");
                assert_eq!(got, expected, "{depth:?} at {x},{y}");
            }
        }
    }

    #[test]
    fn planar_fusion_matches_two_pass_words_including_row_padding() {
        use effectcraft_raster::yuv::Yuv420;

        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let bg = [0.17, 0.41, 0.83];
        // Exercise a partial luma word, a partial chroma word, a full
        // workgroup and all partial-cell shapes on translucent footage.
        for (w, h, pan) in [
            (66, 18, false),
            (70, 18, false),
            (70, 18, true),
            (128, 32, false),
            (67, 18, false),
            (68, 17, false),
            (65, 17, false),
            (71, 19, true),
            (1, 1, false),
            (1, 17, false),
            (67, 1, false),
            (3839, 17, false),
        ] {
            let mut s = Scene::new(BitDepth::Bpc32);
            s.comp.width = w;
            s.comp.height = h;
            *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
            let mut top = if w == 1 || h == 1 { s.solid([0.92, 0.18, 0.04], w, h) } else { s.footage(w, h) };
            if pan {
                set(&mut top, "transform/position", v3(34.3, 9.6));
            }
            s.push(top);
            let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(gpu);
            for mode in [
                Conversion::Rgb8(Yuv420 { codes: Codes420::Eight, dither: true }),
                Conversion::Rgb8(Codes420::Ten.into()),
                Conversion::Main10,
                Conversion::Rgb8(Codes420::EightMean.into()),
            ] {
                let pack = |fuse: bool| {
                    let pending = crate::yuv::start(&mut Enc::new(g), pipe, (w, h), bg, mode, |e| {
                        if !fuse {
                            return walk::render(e, &r, s.cid, Tick::ZERO).map(MovieInput::from);
                        }
                        let input = planar(e, pipe, &r, s.cid, Tick::ZERO, (w, h), mode)?;
                        let admitted = mode.output().codes != Codes420::EightMean;
                        assert_eq!(input.composite.is_some(), admitted);
                        Some(input)
                    })
                    .unwrap();
                    // Compare storage before the reader strips padding.
                    pending.finish_with(|view, _| Ok(view.to_vec())).unwrap()
                };
                let expected = pack(false);
                assert_eq!(pack(true), expected, "{w}x{h} {:?}", mode.output());
            }
        }
    }

    #[test]
    fn only_an_unmixed_movie_can_feed_unorm_taps_directly_to_the_packer() {
        use effectcraft_project::{Footage, FootageKind, ItemKind};
        use effectcraft_render::FloatCurve;
        use effectcraft_render::disk_cache::Frame8;

        struct Levels(Arc<Frame8>, AtomicUsize);
        impl FootageSource for Levels {
            fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
                panic!("the movie already supplied the pixels")
            }

            fn frame8(&self, _: ItemId, _: &Footage, _: Tick, _: Option<(u32, u32)>, _: FloatCurve) -> Option<Arc<Frame8>> {
                self.1.fetch_add(1, Ordering::Relaxed);
                Some(self.0.clone())
            }
        }

        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let mut s = Scene::new(BitDepth::Bpc8);
        let (width, height) = (s.comp.width, s.comp.height);
        let mut top = s.footage(width, height);
        let LayerSource::Footage { item } = &top.source else { panic!("footage layer") };
        let ItemKind::Footage(f) = &mut s.p.item_mut(*item).unwrap().kind else { panic!("footage") };
        f.kind = FootageKind::Video;
        f.path = "movie.mov".into();
        f.duration = Tick::from_seconds_f64(2.0);
        top.switches.sampling = effectcraft_project::Sampling::Bilinear;
        s.push(top);
        let rgba = crate::tests::pattern(7, width, height).data.into_iter().flat_map(effectcraft_raster::quantize_px_u8).collect();
        let source = Levels(Arc::new(Frame8 { width, height, rgba }), AtomicUsize::new(0));
        for (dx, opacity, angle, bytes) in [
            (0.0, 100.0, 0.0, Some(4)),
            (-3.0, 100.0, 0.0, Some(4)),
            (0.25, 100.0, 0.0, Some(16)),
            (0.0, 57.0, 0.0, Some(16)),
            (0.0, 100.0, 17.0, None),
        ] {
            let layer = &mut s.p.comp_mut(s.cid).unwrap().layers[0];
            set(layer, "transform/position", v3(f64::from(width) * 0.5 + dx, f64::from(height) * 0.5));
            set(layer, "transform/opacity", Value::Scalar(opacity));
            set(layer, "transform/rotation", Value::Scalar(angle));
            let mut r = Renderer::new(&s.p, &source, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(gpu);
            for mode in [Conversion::Rgb8(Codes420::Eight.into()), Conversion::Rgb8(Codes420::Ten.into())] {
                let pack = |fuse: bool| {
                    crate::yuv::start(&mut Enc::new(g), pipe, (width, height), [0.13, 0.45, 0.71], mode, |e| {
                        if !fuse {
                            return walk::render(e, &r, s.cid, Tick::ZERO).map(MovieInput::from);
                        }
                        let input = planar(e, pipe, &r, s.cid, Tick::ZERO, (width, height), mode)?;
                        assert_eq!(input.composite.as_ref().map(|c| c.bytes_per_load), bytes);
                        Some(input)
                    })
                    .unwrap()
                    .finish_with(|view, _| Ok(view.to_vec()))
                    .unwrap()
                };
                let expected = pack(false);
                let before = g.packed_movie_traffic();
                let reads = source.1.load(Ordering::Relaxed);
                assert_eq!(pack(true), expected, "offset {dx}, opacity {opacity}, angle {angle}");
                assert_eq!(source.1.load(Ordering::Relaxed) - reads, 1);
                if bytes == Some(4) {
                    let visible = u64::from(width - dx.abs() as u32) * u64::from(height);
                    assert_eq!(g.packed_movie_traffic().texture_reads - before.texture_reads, visible * 4);
                }
            }
        }
    }

    #[test]
    fn alternating_main10_and_p010_changes_layout_on_the_same_storage() {
        use effectcraft_raster::yuv::Frame420;

        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        pipe.trim();
        let surface = pipe.surface_pipeline(&g.device, None).unwrap();
        let mut s = Scene::new(BitDepth::Bpc32);
        let size = (128, 32);
        s.comp.width = size.0;
        s.comp.height = size.1;
        *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
        let top = s.footage(size.0, size.1);
        s.push(top);
        let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
        r.accel = Some(gpu);
        let pack = |uv: bool| {
            let (target, pipeline) = if uv { (Target::StagedSurface, surface) } else { (Target::Staged, &pipe.pipe) };
            let packing = Packing { target, pipeline, resize: None };
            start_for(&mut Enc::new(g), pipe, size, [0.11, 0.25, 0.74], Conversion::Main10, packing, |e| {
                let output = if uv { Output::Surface } else { Output::Planar };
                let input = render(e, pipe, &r, s.cid, Tick::ZERO, size, output)?;
                assert!(input.composite.is_some());
                Some(input)
            })
            .unwrap()
        };
        let first = pack(false);
        let storage = first.buffers.output.storage.clone();
        let planes = first.finish().unwrap();
        let Frame420::Bits10(p) = &planes else { panic!("expected Main10") };
        let interleaved = p.u.iter().zip(&p.v).flat_map(|(u, v)| [u, v]);
        let expected: Vec<_> = p.y.iter().chain(interleaved).flat_map(|&code| (code << 6).to_le_bytes()).collect();
        let next = pack(true);
        assert_eq!(next.buffers.output.storage, storage);
        assert_eq!(next.lease(Format::P010Le).unwrap().bytes(), expected);
        let last = pack(false);
        assert_eq!(last.buffers.output.storage, storage);
        assert_eq!(last.finish().unwrap(), planes);
    }

    #[test]
    fn odd_surface_is_declined_before_render_or_map() {
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let pipeline = pipe.surface_pipeline(&g.device, None).unwrap();
        for format in [Format::Nv12 { dither: false }, Format::P010Le] {
            for size in [(67, 34), (68, 33), (1, 1), (3840, 2159)] {
                for target in [Target::Surface, Target::StagedSurface] {
                    let packing = Packing { target, pipeline, resize: None };
                    let pending = start_for(&mut Enc::new(g), pipe, size, [0.0; 3], conversion(format), packing, |_| -> Option<MovieInput> {
                        panic!("odd surface reached the compositor")
                    });
                    assert!(pending.is_none());
                }
            }
        }
    }
}
