//! Consume a final affine Normal or Screen layer in the movie packer. This
//! removes the intermediate RGBA32F write and read, even with a complex
//! backdrop. Keep the ordinary walk available on every admission failure.

use effectcraft_color::BlendMode;
use effectcraft_effects::Buf;
use effectcraft_geom::Mat3;
use effectcraft_project::{ItemId, Layer, LayerSource, MatteKind, Quality};
use effectcraft_raster::yuv::Codes420;
use effectcraft_raster::{Image, Sampling};
use effectcraft_render::{EvalCtx, MoviePack, Placement, Renderer, styles};
use effectcraft_time::Tick;

use crate::context::{Enc, GpuImage, init_resource};
use crate::yuv::{Composite, Conversion, MovieInput, YuvPipe};
use crate::{ops, walk};

#[derive(Clone, Copy)]
pub(in crate::yuv) enum Output {
    Planar,
    Surface,
    Bytes(MoviePack),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Variant {
    Single,
    Translated,
    Affine,
    ScreenTranslated,
    ScreenAffine,
}

impl Variant {
    fn affine(self) -> bool {
        matches!(self, Self::Affine | Self::ScreenAffine)
    }

    fn shader(self) -> String {
        if self == Self::Single {
            return include_str!("../../shaders/movie_layer.wgsl").to_owned();
        }
        // Keep the HDR quotient helper out of the Normal pipelines. A
        // compiler rejection or a cold Screen build cannot disable them.
        let blend = if matches!(self, Self::ScreenTranslated | Self::ScreenAffine) {
            concat!(include_str!("../../shaders/hdr_division.wgsl"), "\n", include_str!("../../shaders/movie_screen.wgsl"))
        } else {
            "fn movie_blend(dst: vec4<f32>, s: vec4<f32>) -> vec4<f32> { return s + dst * (1.0 - s.a); }"
        };
        let sample = if self.affine() {
            include_str!("../../shaders/movie_affine.wgsl")
        } else {
            include_str!("../../shaders/movie_translate.wgsl")
        };
        [sample, blend, include_str!("../../shaders/movie_shutter.wgsl")].join("\n")
    }

    fn words(self) -> usize {
        match self {
            Self::Single => 8,
            Self::Translated | Self::ScreenTranslated => HEADER_WORDS + 4 * MAX_SHIFTS,
            Self::Affine | Self::ScreenAffine => HEADER_WORDS + 12 * MAX_SHIFTS,
        }
    }
}

pub(in crate::yuv) struct CompositePipe {
    semiplanar: bool,
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::ComputePipeline,
}

impl YuvPipe {
    fn composite_pipe(&self, device: &wgpu::Device, output: Output, variant: Variant) -> Option<&CompositePipe> {
        let (index, entry, shader) = match output {
            Output::Planar => (0, "composite420", include_str!("../../shaders/yuv_composite.wgsl")),
            Output::Surface => (1, "composite420", include_str!("../../shaders/yuv_composite.wgsl")),
            Output::Bytes(_) => (2, "movie8", include_str!("../../shaders/movie8.wgsl")),
        };
        let semiplanar = matches!(output, Output::Surface);
        // A driver declining the affine loop must leave translations usable.
        let extended = variant != Variant::Single;
        self.composite[index + 3 * variant as usize]
            .get_or_init(|| {
                init_resource(device, "surface composite", || {
                    let layer = variant.shader();
                    let source = [include_str!("../../shaders/yuv.wgsl"), include_str!("../../shaders/movie_sample.wgsl"), &layer, shader].join("\n");
                    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                        label: Some("surface composite"),
                        source: wgpu::ShaderSource::Wgsl(source.into()),
                    });
                    let texture = |binding| wgpu::BindGroupLayoutEntry {
                        binding,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: false },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    };
                    let uniform = wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::COMPUTE,
                        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                        count: None,
                    };
                    let entries = [uniform, texture(1), texture(2)];
                    let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                        label: Some("surface layer"),
                        entries: &entries[..if extended { 3 } else { 2 }],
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
        tail = prepare(e, r, ctx, layer, size, first).map(|draw| (draw, first));
        tail.is_some()
    })?;
    let Some((draw, clear)) = tail else { return Some(canvas.into()) };
    let levels = r.pipe().levels;
    let repeat = matches!(output, Output::Bytes(MoviePack::Vp9Alpha(_)));
    // Raw UNORM must be expanded before any interpolation, matte,
    // accumulation or blend. Only a lone integer translation can carry
    // the original codes straight to the final packer.
    let mut draw = draw;
    let mut eligible = true;
    if draw.src.texture.format() == wgpu::TextureFormat::Rgba8Unorm {
        let shift = match draw.at.matrices.as_slice() {
            [m] => origin(m, draw.at.sampling, &draw.src, size),
            _ => None,
        };
        eligible = draw.at.matrices.len() != 1 || shift.is_some();
        let direct = clear && draw.opacity == 1.0 && levels == Some(255.0)
            && draw.variant() == Variant::Single && shift.is_some_and(|xy| xy.iter().all(|v| v.fract() == 0.0));
        if !direct {
            draw.src = ops::quantize(e, &draw.src, 255.0);
        }
    }
    let composite = eligible.then(|| draw.plan(size, levels, clear, repeat)).flatten().and_then(|plan| {
        let pipeline = pipe.composite_pipe(&e.g.device, output, plan.variant)?;
        log::trace!(
            target: "effectcraft_gpu",
            "movie composite {:?} on {size:?}, {} of {} poses, {} logical texture loads",
            plan.variant,
            if plan.variant == Variant::Single { 1 } else { plan.words[5] },
            draw.at.matrices.len(),
            plan.loads
        );
        Some(pipeline.bind(e, &draw, &plan))
    });
    if composite.is_none() {
        log::trace!(target: "effectcraft_gpu", "movie composite fallback {:?} on {size:?}", draw.variant());
        // A declined plan must not request either picture twice.
        if draw.src.texture.format() == wgpu::TextureFormat::Rgba8Unorm {
            draw.src = ops::quantize(e, &draw.src, 255.0);
        }
        canvas = draw.place(e, &canvas, levels);
        if let Some(levels) = levels {
            canvas = ops::quantize(e, &canvas, levels);
        }
    }
    e.mem_gate();
    Some(MovieInput { canvas, composite })
}

struct Draw {
    mode: BlendMode,
    at: Placement,
    src: GpuImage,
    opacity: f32,
    bounded: bool,
    matte: Option<(GpuImage, [u32; 2], MatteKind)>,
    preserve: bool,
}

// A zero interpolation weight does not cancel a NaN, or an infinity
// produced by subtraction of opposite extremes. Prove both lerps safe
// for small sprites only. Never sweep a full movie texture on the CPU.
fn bounded_sprite(img: &Image) -> bool {
    img.data.len() <= 4096 && img.data.as_flattened().iter().all(|v| v.abs() <= f32::MAX / 16.0)
}

fn prepare(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, size: (u32, u32), first: bool) -> Option<Draw> {
    if !matches!(layer.source, LayerSource::Footage { .. } | LayerSource::Solid { .. } | LayerSource::Shape | LayerSource::Text)
        || layer.switches.adjustment
        || !matches!(layer.blend_mode, BlendMode::Normal | BlendMode::Screen)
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
        let src = if first && opacity >= 1.0 && layer.blend_mode == BlendMode::Normal {
            e.g.upload_movie_texture(&frame)?
        } else {
            e.upload_levels(&frame)?
        };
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
    let matte = match r.track_matte(ctx, layer) {
        Some((m, kind)) => {
            let (img, origin) = walk::placed_matte(e, r, ctx, m, size)?;
            Some((img, origin, kind))
        }
        None => None,
    };
    Some(Draw { mode: layer.blend_mode, at, src, opacity, bounded, matte, preserve: layer.preserve_transparency })
}

fn origin(m: &Mat3, sampling: Sampling, src: &GpuImage, size: (u32, u32)) -> Option<[f32; 2]> {
    let [[a, b, x], [c, d, y], last] = m.0;
    if matches!(sampling, Sampling::Bicubic)
        || [a, b, c, d] != [1.0, 0.0, 0.0, 1.0]
        || last != [0.0, 0.0, 1.0]
        || !x.is_finite()
        || !y.is_finite()
        || (!matches!(sampling, Sampling::Bilinear) && (x.fract() != 0.0 || y.fract() != 0.0))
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

// Uniform layout in movie_shutter.wgsl. Keep the original eight-word
// binding for ordinary single draws, even on drivers without the loop.
const HEADER_WORDS: usize = 16;
const MAX_SHIFTS: usize = 32;

struct Plan {
    variant: Variant,
    words: [u32; HEADER_WORDS + 12 * MAX_SHIFTS],
    loads: u64,
}

impl Draw {
    fn variant(&self) -> Variant {
        if self.at.matrices.iter().any(|m| {
            let [[a, b, _], [c, d, _], _] = m.0;
            [a, b, c, d] != [1.0, 0.0, 0.0, 1.0]
        }) {
            if self.mode == BlendMode::Screen { Variant::ScreenAffine } else { Variant::Affine }
        } else if self.mode == BlendMode::Screen {
            Variant::ScreenTranslated
        } else if self.at.matrices.len() != 1 || self.matte.is_some() || self.preserve {
            Variant::Translated
        } else {
            Variant::Single
        }
    }

    /// Copy the same inverse rows that warp_at would read. A single
    /// prefiltered sample would require a different source texture.
    fn affine(&self, m: &Mat3, size: (u32, u32)) -> Option<[u32; 12]> {
        if !matches!(self.at.sampling, Sampling::Bilinear)
            || m.0[2] != [0.0, 0.0, 1.0]
            || !m.0.iter().flatten().all(|v| v.is_finite())
            || size.0.max(size.1) > 1 << 23
        {
            return None;
        }
        let opts = ops::WarpOptions { sampling: self.at.sampling, mode: BlendMode::Normal, opacity: 1.0, seed: 0 };
        let plan = ops::warp_plan(size, (self.src.width, self.src.height), m, opts, None, None)?;
        let f = plan.params.f;
        // Even the largest admitted half-integer centre must give a finite
        // dot product. Preserve the original expression order in WGSL.
        if plan.depth != 0 || f[2] != [0.0, 0.0, 1.0, 0.0] || !f[..2].iter().flatten().all(|v| v.abs() <= f32::MAX / 33_554_432.0) {
            return None;
        }
        let mut record = [0; 12];
        record[..4].copy_from_slice(&f[0].map(f32::to_bits));
        record[4..8].copy_from_slice(&f[1].map(f32::to_bits));
        record[8..].copy_from_slice(&f[4].map(|v| v as u32));
        Some(record)
    }

    fn place(&self, e: &mut Enc, canvas: &GpuImage, levels: Option<f32>) -> GpuImage {
        if self.matte.is_none() && !self.preserve {
            return walk::place_uploaded(e, canvas, &self.src, &self.at, self.mode, self.opacity, levels);
        }
        let size = (canvas.width, canvas.height);
        let (mut iso, mut origin) = match ops::Isolation::new(size, &self.src, &self.at, 1.0) {
            Some(body) => body.local(e),
            None => {
                let blank = e.zeros(size.0, size.1);
                (walk::place_uploaded(e, &blank, &self.src, &self.at, BlendMode::Normal, 1.0, None), [0, 0])
            }
        };
        if let Some((img, offset, kind)) = &self.matte {
            (iso, origin) = ops::matte_at(e, (&iso, origin), (img, *offset), *kind);
        }
        ops::blend_at(e, canvas, (&iso, origin), (self.mode, self.preserve), self.opacity, self.at.seed, levels)
    }

    fn plan(&self, size: (u32, u32), levels: Option<f32>, clear: bool, repeat: bool) -> Option<Plan> {
        let n = self.at.matrices.len();
        let extent = self.src.texture.size();
        if !(1..=MAX_SHIFTS).contains(&n) || (extent.width, extent.height) != (self.src.width, self.src.height) {
            return None;
        }
        let samples = |len: u32| u64::from(len) + u64::from(repeat && !len.is_multiple_of(2));
        let canvas = samples(size.0) * samples(size.1);
        let mut loads = if clear { 0 } else { canvas };
        let mut mask_bounds = [0; 4];
        let matte = match &self.matte {
            None => 0,
            Some((img, [x, y], kind)) => {
                let right = x.checked_add(img.width)?;
                let bottom = y.checked_add(img.height)?;
                let extent = img.texture.size();
                if right > size.0 || bottom > size.1 || (extent.width, extent.height) != (img.width, img.height) {
                    return None;
                }
                mask_bounds = [*x, *y, right, bottom];
                // VP9 alpha repeats the last row/column only at odd canvas
                // edges. Interior odd crop sizes do not imply extra reads.
                let width = u64::from(img.width) + u64::from(repeat && right == size.0 && !right.is_multiple_of(2));
                let height = u64::from(img.height) + u64::from(repeat && bottom == size.1 && !bottom.is_multiple_of(2));
                loads += width * height;
                match kind {
                    MatteKind::Alpha => 1,
                    MatteKind::AlphaInverted => 2,
                    MatteKind::Luma => 3,
                    MatteKind::LumaInverted => 4,
                }
            }
        };
        let variant = self.variant();
        let mut words = [0; HEADER_WORDS + 12 * MAX_SHIFTS];
        let q = levels.unwrap_or(0.0).to_bits();
        let inv = levels.map_or(0.0, |l| 1.0 / l).to_bits();
        let full = matches!(self.at.sampling, Sampling::Bilinear) && !self.bounded;
        let mut bounds = [size.0, size.1, 0, 0];
        let mut flags = u32::from(clear);
        let mut active = 0;
        for m in &self.at.matrices {
            let i = active;
            let ([left, top, right, bottom], taps) = if variant.affine() {
                let record = self.affine(m, size)?;
                let base = HEADER_WORDS + 12 * i;
                words[base..base + 12].copy_from_slice(&record);
                ([record[8], record[9], record[10], record[11]], 4)
            } else {
                let Some([x, y]) = origin(m, self.at.sampling, &self.src, size) else {
                    // Only discard a translated shutter pose that the full
                    // accumulator also skips. The inflated warp bounds keep
                    // edge and zero-weight filter taps on the ordinary path.
                    if n == 1 || m.0[2] != [0.0, 0.0, 1.0] || !m.0.iter().flatten().all(|v| v.is_finite()) || self.at.sampling == Sampling::Bicubic {
                        return None;
                    }
                    let opts = ops::WarpOptions { sampling: self.at.sampling, mode: BlendMode::Normal, opacity: 1.0, seed: 0 };
                    if ops::warp_plan(size, (self.src.width, self.src.height), m, opts, Some(1.0 / n as f32), None).is_some() {
                        return None;
                    }
                    continue;
                };
                let dx = u32::from(full || x.fract() != 0.0);
                let dy = u32::from(full || y.fract() != 0.0);
                if variant == Variant::Single {
                    words[..8].copy_from_slice(&[x.to_bits(), y.to_bits(), self.opacity.min(1.0).to_bits(), q, inv, u32::from(clear), dx, dy]);
                } else {
                    let base = HEADER_WORDS + 4 * i;
                    words[base..base + 4].copy_from_slice(&[x.to_bits(), y.to_bits(), dx, dy]);
                }
                let span = |start: f32, len: u32, bound: u32, extra: u32| {
                    let first = start.ceil() as i64;
                    let lo = (first - i64::from(extra)).clamp(0, i64::from(bound)) as u32;
                    let hi = (first + i64::from(len)).clamp(0, i64::from(bound)) as u32;
                    (lo, hi)
                };
                let (left, right) = span(x, self.src.width, size.0, dx);
                let (top, bottom) = span(y, self.src.height, size.1, dy);
                ([left, top, right, bottom], (1 + dx) * (1 + dy))
            };
            if left >= right || top >= bottom || right > size.0 || bottom > size.1 {
                return None;
            }
            active += 1;
            // The foreground and sampler are fixed within this dispatch.
            // Compare the device records, including filter axes or clip
            // bounds. Reuse only consecutive poses, never reorder the sum.
            if i > 0 {
                let stride = if variant.affine() { 12 } else { 4 };
                let base = HEADER_WORDS + stride * i;
                if words[base - stride..base] == words[base..base + stride] {
                    flags |= 1u32 << i;
                    continue;
                }
            }
            bounds = [bounds[0].min(left), bounds[1].min(top), bounds[2].max(right), bounds[3].max(bottom)];
            // Count logical taps over each clipped rectangle, including
            // transparent exterior taps and the VP9 repeated edge.
            let width = u64::from(right - left) + u64::from(repeat && !size.0.is_multiple_of(2) && right == size.0);
            let height = u64::from(bottom - top) + u64::from(repeat && !size.1.is_multiple_of(2) && bottom == size.1);
            loads += u64::from(taps) * width * height;
        }
        if active == 0 {
            return None;
        }
        if variant == Variant::Single {
            return Some(Plan { variant, words, loads });
        }
        let opacity = if n == 1 && self.matte.is_none() && !self.preserve { self.opacity.min(1.0) } else { self.opacity };
        words[..4].copy_from_slice(&[opacity.to_bits(), q, inv, (1.0 / n as f32).to_bits()]);
        // Iterate compacted records, but keep each pose's original 1/n weight.
        words[4..8].copy_from_slice(&[flags, active as u32, u32::from(self.preserve), matte]);
        words[8..12].copy_from_slice(&bounds);
        words[12..HEADER_WORDS].copy_from_slice(&mask_bounds);
        Some(Plan { variant, words, loads })
    }
}

impl CompositePipe {
    fn bind(&self, e: &Enc, draw: &Draw, plan: &Plan) -> Composite {
        let params = &plan.words[..plan.variant.words()];
        let uniform = e.g.buffer_init(Some("surface layer"), bytemuck::cast_slice(params), wgpu::BufferUsages::UNIFORM);
        e.uses(&draw.src);
        let view = draw.src.texture.create_view(&Default::default());
        let matte = draw.matte.as_ref().map(|(img, _, _)| {
            e.uses(img);
            img.clone()
        });
        let mask = matte.as_ref().map(|img| img.texture.create_view(&Default::default()));
        let entries = [
            wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&view) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(mask.as_ref().unwrap_or(&view)) },
        ];
        let group = e.g.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("surface layer"),
            layout: &self.layout,
            entries: &entries[..if plan.variant == Variant::Single { 2 } else { 3 }],
        });
        let bytes_per_load = if draw.src.texture.format() == wgpu::TextureFormat::Rgba8Unorm { 4 } else { 16 };
        Composite { semiplanar: self.semiplanar, pipeline: self.pipeline.clone(), group, loads: plan.loads, bytes_per_load, _matte: matte }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Pattern, Scene, gpu, opts, set, v3};
    use crate::yuv::surface::conversion;
    use crate::yuv::{Packing, Target, start_for};
    use effectcraft_keyframe::{Keyframe, Value};
    use effectcraft_project::{BitDepth, TrackMatte};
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
    fn ordered_shutter_and_matte_match_the_materialized_movie_and_skip_intermediate_passes() {
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let t = Tick::from_seconds_f64(0.25);
        #[derive(Clone, Copy)]
        enum Motion {
            Pan,
            Tilt,
            Spin,
            Mirror,
            Reduce,
        }
        use Motion::*;
        for (depth, samples, matte, preserve, motion, surface) in [
            (BitDepth::Bpc32, 16, None, false, Pan, false),
            (BitDepth::Bpc8, 7, Some(MatteKind::Alpha), false, Pan, true),
            (BitDepth::Bpc16, 16, Some(MatteKind::AlphaInverted), true, Pan, false),
            (BitDepth::Bpc32, 32, Some(MatteKind::Luma), true, Pan, true),
            (BitDepth::Bpc32, 1, Some(MatteKind::LumaInverted), false, Pan, false),
            (BitDepth::Bpc32, 1, None, true, Pan, false),
            (BitDepth::Bpc32, 33, Some(MatteKind::Alpha), true, Pan, false),
            (BitDepth::Bpc32, 16, Some(MatteKind::Luma), false, Tilt, true),
            (BitDepth::Bpc32, 32, Some(MatteKind::AlphaInverted), true, Spin, false),
            (BitDepth::Bpc16, 7, Some(MatteKind::Alpha), false, Spin, true),
            (BitDepth::Bpc32, 1, None, false, Mirror, false),
            (BitDepth::Bpc32, 16, Some(MatteKind::Luma), false, Reduce, true),
        ] {
            let mut s = Scene::new(depth);
            let size = if surface { (68, 34) } else { (67, 35) };
            s.comp.width = size.0;
            s.comp.height = size.1;
            s.comp.enable_motion_blur = samples > 1;
            s.comp.motion_blur_samples = samples;
            *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
            if preserve || matte.is_some() {
                let mut card = s.solid([0.23, 0.42, 0.88], size.0, size.1);
                set(&mut card, "transform/opacity", Value::Scalar(43.0));
                s.push(card);
            }
            let mut top = s.footage(48, 32);
            if let Some(kind) = matte {
                let mut m = s.footage(36, 30);
                m.switches.video = false;
                set(&mut m, "transform/rotation", Value::Scalar(13.0));
                set(&mut m, "transform/opacity", Value::Scalar(71.0));
                top.track_matte = Some(TrackMatte { layer: s.push(m), kind });
            }
            top.preserve_transparency = preserve;
            top.switches.motion_blur = samples > 1;
            set(&mut top, "transform/opacity", Value::Scalar(61.0));
            top.props.prop_mut("transform/position").unwrap().keys = vec![
                Keyframe::new(Tick::ZERO, v3(-6.0, 12.0)),
                Keyframe::new(Tick::from_seconds_f64(0.5), v3(56.0, 23.25)),
            ];
            match motion {
                Pan => {}
                Tilt => set(&mut top, "transform/rotation", Value::Scalar(7.0)),
                Spin => {
                    top.props.prop_mut("transform/rotation").unwrap().keys = vec![
                        Keyframe::new(Tick::ZERO, Value::Scalar(-35.0)),
                        Keyframe::new(Tick::from_seconds_f64(0.5), Value::Scalar(90.0)),
                    ];
                    set(&mut top, "transform/scale", v3(135.0, 80.0));
                }
                Mirror => set(&mut top, "transform/scale", v3(-120.0, 85.0)),
                Reduce => set(&mut top, "transform/scale", v3(25.0, 25.0)),
            }
            s.push(top);
            let source = Counted::default();
            let mut r = Renderer::new(&s.p, &source, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(gpu);
            let admitted = !matches!(motion, Reduce) && samples <= MAX_SHIFTS as u32;
            let mode = if depth == BitDepth::Bpc32 {
                Conversion::Main10
            } else {
                Conversion::Rgb8(effectcraft_raster::yuv::Yuv420 { codes: Codes420::Eight, dither: matches!(motion, Spin) })
            };
            let pack = |fuse: bool| {
                let (target, pipeline, output) = if surface {
                    (Target::StagedSurface, pipe.surface_pipeline(&g.device, None).unwrap(), Output::Surface)
                } else {
                    (Target::Staged, &pipe.pipe, Output::Planar)
                };
                let packing = Packing { target, pipeline, resize: None };
                let mut passes = 0;
                let pending = start_for(&mut Enc::new(g), pipe, size, [0.07, 0.12, 0.39], mode, packing, |e| {
                    let input = if fuse {
                        let input = render(e, pipe, &r, s.cid, t, size, output)?;
                        assert_eq!(input.composite.is_some(), admitted, "{samples} {matte:?}");
                        input
                    } else {
                        MovieInput::from(walk::render(e, &r, s.cid, t)?)
                    };
                    passes = e.pending_dispatches();
                    Some(input)
                })
                .unwrap();
                let bytes = pending.finish_with(|view, _| Ok(view.to_vec())).unwrap();
                (bytes, passes, source.0.swap(0, Ordering::Relaxed))
            };
            let (want, old, requests) = pack(false);
            let (got, new, actual) = pack(true);
            assert_eq!(got, want, "{depth:?} {samples} {matte:?}");
            assert_eq!(actual, requests, "repeated footage at {samples} {matte:?}");
            if admitted {
                assert!(new < old, "no intermediate passes removed at {samples} {matte:?}");
            }
        }
    }

    #[test]
    fn screen_export_matches_materialized_surfaces_with_job_observers_and_fallback() {
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let pipeline = pipe.surface_pipeline(&g.device, None).unwrap();
        let size = (100, 62);
        let bg = [0.12, 0.43, 0.23];
        let t = Tick::from_seconds_f64(0.25);
        for (depth, kind, rotation, samples, preserve, strict, bicubic) in [
            (BitDepth::Bpc8, None, 0.0, 1, false, false, false),
            (BitDepth::Bpc16, Some(MatteKind::Alpha), 0.0, 8, true, true, false),
            (BitDepth::Bpc32, Some(MatteKind::AlphaInverted), 17.0, 1, false, true, false),
            (BitDepth::Bpc32, Some(MatteKind::Luma), -11.0, 8, true, false, false),
            (BitDepth::Bpc32, Some(MatteKind::LumaInverted), 0.0, 8, false, true, false),
            (BitDepth::Bpc16, Some(MatteKind::AlphaInverted), 0.0, 1, false, true, true),
        ] {
            let mut s = Scene::new(depth);
            s.comp.width = size.0;
            s.comp.height = size.1;
            s.comp.enable_motion_blur = samples > 1;
            s.comp.motion_blur_samples = samples;
            *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
            let mut base = s.solid([0.24, 0.41, 0.73], size.0, size.1);
            set(&mut base, "transform/opacity", Value::Scalar(47.0));
            s.push(base);
            let mut top = s.footage(54, 32);
            top.blend_mode = BlendMode::Screen;
            top.preserve_transparency = preserve;
            top.switches.motion_blur = samples > 1;
            if bicubic {
                top.switches.sampling = effectcraft_project::Sampling::Bicubic;
            }
            set(&mut top, "transform/opacity", Value::Scalar(71.0));
            set(&mut top, "transform/rotation", Value::Scalar(rotation));
            top.props.prop_mut("transform/position").unwrap().keys = vec![
                Keyframe::new(Tick::ZERO, v3(42.0, 26.0)),
                Keyframe::new(Tick::from_seconds_f64(0.5), v3(92.5, 47.25)),
            ];
            if let Some(kind) = kind {
                let mut m = s.solid([0.31, 0.54, 0.17], 13, 15);
                m.switches.video = false;
                set(&mut m, "transform/position", v3(69.75, 35.5));
                set(&mut m, "transform/opacity", Value::Scalar(68.0));
                top.track_matte = Some(TrackMatte { layer: s.push(m), kind });
            }
            s.push(top);
            let format = if depth == BitDepth::Bpc32 { Format::P010Le } else { Format::Nv12 { dither: depth != BitDepth::Bpc8 } };
            let source = Counted::default();
            let draw = |fuse: bool, device_lease: bool| {
                let cache = effectcraft_render::LayerCache::new(8 << 20);
                let partial = std::sync::atomic::AtomicBool::new(false);
                let failure = std::sync::OnceLock::new();
                let mut r = Renderer::new(&s.p, &source, RenderOpts { backend: Backend::Gpu, ..opts() });
                r.accel = Some(gpu);
                r.cache = Some(&cache);
                r.partial = Some(&partial);
                r.job = strict.then_some(31);
                r.vector_failure = strict.then_some(&failure);
                let lease = if device_lease {
                    r.active_accel().unwrap().comp_frame_surface(&r, s.cid, t, bg, format).unwrap().finish().unwrap()
                } else {
                    let packing = Packing { target: Target::StagedSurface, pipeline, resize: None };
                    let pending = start_for(&mut Enc::new(g), pipe, size, bg, conversion(format), packing, |e| {
                        if !fuse {
                            return walk::render(e, &r, s.cid, t).map(MovieInput::from);
                        }
                        let input = render(e, pipe, &r, s.cid, t, size, Output::Surface)?;
                        assert_eq!(input.composite.is_some(), !bicubic, "{depth:?} {kind:?}");
                        Some(input)
                    })
                    .unwrap();
                    pending.lease(format).unwrap()
                };
                assert!(!partial.load(Ordering::Relaxed) && failure.get().is_none());
                (lease.bytes().to_vec(), source.0.swap(0, Ordering::Relaxed))
            };
            let reference = draw(false, false);
            assert_eq!(draw(true, false), reference, "{depth:?} {kind:?} {bicubic}");
            if !g.software {
                assert_eq!(draw(true, true), reference, "device lease {depth:?} {kind:?}");
            }
        }
    }

    #[test]
    fn cropped_movie_matte_keeps_main10_codes_and_counts_only_covered_edge_repeats() {
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let size = (67, 35);
        let backdrop = g.upload_image(&crate::tests::pattern(8, size.0, size.1)).unwrap();
        let src = g.upload_image(&Image::filled(size.0, size.1, [0.7, 0.2, 0.4, 0.87])).unwrap();
        let crop = crate::tests::pattern(3, 19, 19);
        let mask = g.upload_image(&crop).unwrap();
        let pack = |draw: &Draw, fuse: bool| {
            crate::yuv::start(&mut Enc::new(g), pipe, size, [0.2; 3], Conversion::Main10, |e| {
                if !fuse {
                    return Some(MovieInput::from(draw.place(e, &backdrop, None)));
                }
                let plan = draw.plan(size, None, false, false)?;
                let pipeline = pipe.composite_pipe(&g.device, Output::Planar, plan.variant)?;
                Some(MovieInput { canvas: backdrop.clone(), composite: Some(pipeline.bind(e, draw, &plan)) })
            })
            .unwrap()
            .finish()
            .unwrap()
        };
        let mirror = Mat3([[-1.0, 0.0, 67.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
        for (pos, transform) in [([16, 0], Mat3::IDENTITY), ([48, 16], mirror)] {
            let full = crop.crop(-i64::from(pos[0]), -i64::from(pos[1]), size.0, size.1);
            let padded = g.upload_image(&full).unwrap();
            let mut draw = Draw {
                mode: BlendMode::Normal,
                at: Placement { matrices: vec![transform; 2], sampling: Sampling::Bilinear, seed: 0 },
                src: src.clone(),
                opacity: 0.81,
                bounded: true,
                matte: None,
                preserve: false,
            };
            let reads = |d: &Draw| d.plan(size, None, false, true).unwrap().loads;
            let base = reads(&draw);
            for kind in MatteKind::ALL {
                draw.matte = Some((padded.clone(), [0, 0], kind));
                let reference = pack(&draw, false);
                let dense_reads = reads(&draw);
                draw.matte = Some((mask.clone(), pos, kind));
                assert_eq!(pack(&draw, true), reference, "packed {pos:?} {kind:?}");
                assert_eq!(pack(&draw, false), reference, "fallback {pos:?} {kind:?}");
                assert!(reads(&draw) < dense_reads);
                let width = crop.width + u32::from(pos[0] + crop.width == size.0);
                let height = crop.height + u32::from(pos[1] + crop.height == size.1);
                assert_eq!(reads(&draw) - base, u64::from(width) * u64::from(height));
            }
            for bad in [[49, 16], [48, 17], [u32::MAX, 0]] {
                draw.matte = Some((mask.clone(), bad, MatteKind::Alpha));
                assert!(draw.plan(size, None, false, false).is_none());
            }
        }
    }

    #[test]
    fn held_shutter_poses_skip_reads_but_keep_rounded_additions_and_revisits() {
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let size = (17, 17);
        let src = g.upload_image(&crate::tests::pattern(5, 16, 16)).unwrap();
        let backdrop = g.upload_image(&crate::tests::pattern(8, size.0, size.1)).unwrap();
        for reflected in [false, true] {
            let mut a = Mat3::IDENTITY;
            a.0[0][2] = 0.25;
            let mut b = a;
            b.0[0][2] = 0.75;
            if reflected {
                b.0[0][0] = -1.0;
                b.0[0][2] += 16.0;
            }
            let mut draw = Draw {
                mode: BlendMode::Normal,
                at: Placement { matrices: vec![a, b], sampling: Sampling::Bilinear, seed: 0 },
                src: src.clone(),
                opacity: 0.77,
                bounded: true,
                matte: None,
                preserve: false,
            };
            let reads = |draw: &Draw| draw.plan(size, None, false, false).unwrap().loads;
            let two = reads(&draw);
            draw.at.matrices = vec![a; 32];
            draw.at.matrices[11..].fill(b);
            assert_eq!(reads(&draw), two);
            let pack = |draw: &Draw, fuse: bool| {
                crate::yuv::start(&mut Enc::new(g), pipe, size, [0.2; 3], Conversion::Main10, |e| {
                    if !fuse {
                        return Some(MovieInput::from(draw.place(e, &backdrop, None)));
                    }
                    let plan = draw.plan(size, None, false, false)?;
                    let pipeline = pipe.composite_pipe(&g.device, Output::Planar, plan.variant)?;
                    Some(MovieInput { canvas: backdrop.clone(), composite: Some(pipeline.bind(e, draw, &plan)) })
                })
                .unwrap()
                .finish()
                .unwrap()
            };
            assert_eq!(pack(&draw, true), pack(&draw, false));
            draw.at.matrices[31] = a;
            let revisit = reads(&draw);
            assert!(revisit > two);
            // A one-ULP change in the last origin still costs another read.
            draw.at.matrices[30] = a;
            draw.at.matrices[31].0[0][2] = f64::from(0.25_f32.next_up());
            assert!(reads(&draw) > revisit);
            assert_eq!(pack(&draw, true), pack(&draw, false));
        }
    }

    #[test]
    fn translated_shutter_keeps_the_denominator_across_missing_and_repeated_poses() {
        use effectcraft_geom::vec2;
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let size = (69, 37);
        let backdrop = g.upload_image(&Image::filled(size.0, size.1, [0.17, 0.25, 0.31, 0.44])).unwrap();
        let src = g.upload_image(&crate::tests::pattern(7, 17, 13)).unwrap();
        let mask = g.upload_image(&crate::tests::pattern(9, 15, 11)).unwrap();
        let a = Mat3::translate(vec2(9.25, 7.0));
        let b = Mat3::translate(vec2(13.5, 8.25));
        let miss = Mat3::translate(vec2(-30.0, 3.0));
        let mut draw = Draw {
            mode: BlendMode::Screen,
            at: Placement { matrices: vec![a, b], sampling: Sampling::Bilinear, seed: 0 },
            src,
            opacity: 0.87,
            bounded: true,
            matte: Some((mask, [10, 7], MatteKind::LumaInverted)),
            preserve: true,
        };
        let pack = |draw: &Draw, fuse: bool| {
            crate::yuv::start(&mut Enc::new(g), pipe, size, [0.2; 3], Conversion::Main10, |e| {
                if !fuse {
                    return Some(MovieInput::from(draw.place(e, &backdrop, None)));
                }
                let plan = draw.plan(size, None, false, false)?;
                let pipeline = pipe.composite_pipe(&g.device, Output::Planar, plan.variant)?;
                Some(MovieInput { canvas: backdrop.clone(), composite: Some(pipeline.bind(e, draw, &plan)) })
            })
            .unwrap()
            .finish()
            .unwrap()
        };
        let plan = |draw: &Draw| draw.plan(size, None, false, false);
        let two = plan(&draw).unwrap().loads;
        draw.at.matrices = vec![miss, a, miss, a, b, miss];
        assert_eq!(plan(&draw).unwrap().loads, two);
        assert_eq!(pack(&draw, true), pack(&draw, false));
        draw.at.matrices = vec![miss, a, miss];
        assert!(plan(&draw).unwrap().loads < two);
        assert_eq!(pack(&draw, true), pack(&draw, false));
        draw.at.matrices = vec![miss, miss];
        assert!(plan(&draw).is_none());
        for invalid in [Mat3::translate(vec2(f64::NAN, 1.0)), Mat3::translate(vec2(-17.0, 1.0))] {
            draw.at.matrices = vec![a, invalid, b];
            assert!(plan(&draw).is_none());
        }
    }

    #[test]
    fn affine_shutter_declines_an_unsupported_middle_sample_before_dispatch() {
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let mirror = Mat3([[-1.0, 0.0, 16.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
        let mut draw = Draw {
            mode: BlendMode::Normal,
            at: Placement { matrices: vec![Mat3::IDENTITY, mirror, Mat3::IDENTITY], sampling: Sampling::Bilinear, seed: 0 },
            src: g.upload_image(&crate::tests::pattern(1, 16, 16)).unwrap(),
            opacity: 0.8,
            bounded: true,
            matte: None,
            preserve: false,
        };
        let plan = |draw: &Draw| draw.plan((17, 17), None, true, false);
        assert!(plan(&draw).is_some());
        for (row, column, value) in [(0, 0, 0.0), (0, 0, -0.125), (2, 0, 0.01), (1, 2, f64::NAN), (0, 2, -100.0)] {
            draw.at.matrices[1] = mirror;
            draw.at.matrices[1].0[row][column] = value;
            assert!(plan(&draw).is_none(), "accepted {row},{column} = {value}");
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
        for (dx, opacity, angle, blend, bytes) in [
            (0.0, 100.0, 0.0, BlendMode::Normal, Some(4)),
            (-3.0, 100.0, 0.0, BlendMode::Normal, Some(4)),
            (0.25, 100.0, 0.0, BlendMode::Normal, Some(16)),
            (0.0, 57.0, 0.0, BlendMode::Normal, Some(16)),
            (0.0, 100.0, 17.0, BlendMode::Normal, None),
            (0.0, 100.0, 17.0, BlendMode::Screen, Some(16)),
        ] {
            let layer = &mut s.p.comp_mut(s.cid).unwrap().layers[0];
            layer.blend_mode = blend;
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
