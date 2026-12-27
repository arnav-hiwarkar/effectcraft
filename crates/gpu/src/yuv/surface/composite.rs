//! Consume a final affine Normal layer in the movie packer. This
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
use crate::walk::Prepared;
use crate::yuv::{Composite, Conversion, MovieInput, YuvPipe};
use crate::{ops, walk};

#[derive(Clone, Copy)]
pub(in crate::yuv) enum Output {
    Planar,
    PlanarMean,
    Surface,
    Bytes(MoviePack),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Variant {
    Single,
    Translated,
    Affine,
}

impl Variant {
    fn shader(self) -> &'static str {
        match self {
            Self::Single => include_str!("../../shaders/movie_layer.wgsl"),
            Self::Translated => concat!(include_str!("../../shaders/movie_translate.wgsl"), include_str!("../../shaders/movie_shutter.wgsl")),
            Self::Affine => concat!(include_str!("../../shaders/movie_affine.wgsl"), include_str!("../../shaders/movie_shutter.wgsl")),
        }
    }

    fn words(self) -> usize {
        match self {
            Self::Single => 8,
            Self::Translated => 12 + 4 * MAX_SHIFTS + MATTE_WORDS + BIN_WORDS,
            Self::Affine => 12 + 12 * MAX_SHIFTS + MATTE_WORDS + BIN_WORDS,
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
            Output::Planar | Output::PlanarMean => (0, "composite420", include_str!("../../shaders/yuv_composite.wgsl")),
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
                    let source = [include_str!("../../shaders/yuv.wgsl"), include_str!("../../shaders/movie_sample.wgsl"), layer, shader].join("\n");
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

/// Mean-colour VP9 repeats the last column and row before averaging RGB.
/// Ordinary planar chroma averages just the pixels present at odd edges.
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
    if w.div_ceil(columns) > e.g.device.limits().max_compute_workgroups_per_dimension {
        return walk::render(e, r, comp, t).map(MovieInput::from);
    }
    let output = if codes == Codes420::EightMean { Output::PlanarMean } else { Output::Planar };
    render(e, pipe, r, comp, t, (w, h), output)
}

pub(in crate::yuv) fn render(e: &mut Enc, pipe: &YuvPipe, r: &Renderer, comp: ItemId, t: Tick, size: (u32, u32), output: Output) -> Option<MovieInput> {
    if pipe.materialize_tail {
        log::trace!(target: "effectcraft_gpu", "movie tail materialized by request");
        return walk::render(e, r, comp, t).map(MovieInput::from);
    }
    let mut tail = None;
    let mut canvas = walk::render_with_tail(e, r, comp, t, |e, ctx, layer, start| {
        let clear = start.first;
        tail = prepare(e, r, ctx, layer, size, start).map(|draw| (draw, clear));
        tail.is_some()
    })?;
    let (draw, clear) = match tail {
        Some((Prepared::Ready(draw), clear)) => (draw, clear),
        Some((Prepared::Failed, _)) => return None,
        Some((Prepared::Empty, _)) | None => return Some(canvas.into()),
    };
    let levels = r.pipe().levels;
    let repeat = matches!(output, Output::PlanarMean | Output::Bytes(MoviePack::Vp9Alpha(_)));
    let mut draw = draw;
    let composite = draw.plan(size, levels, clear, repeat).and_then(|plan| {
        let pipeline = pipe.composite_pipe(&e.g.device, output, plan.variant)?;
        if plan.expand {
            draw.src = ops::quantize(e, &draw.src, 255.0);
        }
        Some(pipeline.bind(e, &draw, &plan))
    });
    if composite.is_none() {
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
    at: Placement,
    src: GpuImage,
    opacity: f32,
    bounded: bool,
    matte: Option<Track>,
    preserve: bool,
}

struct Track {
    img: GpuImage,
    origin: [u32; 2],
    kind: MatteKind,
}

// A zero interpolation weight does not cancel a NaN, or an infinity
// produced by subtraction of opposite extremes. Prove both lerps safe
// for small sprites only. Never sweep a full movie texture on the CPU.
fn bounded_sprite(img: &Image) -> bool {
    img.data.len() <= 4096 && img.data.as_flattened().iter().all(|v| v.abs() <= f32::MAX / 16.0)
}

fn prepare(e: &mut Enc, r: &Renderer, ctx: &EvalCtx, layer: &Layer, size: (u32, u32), start: walk::DrawStart<'_>) -> Option<Prepared<Draw>> {
    if !matches!(layer.source, LayerSource::Footage { .. } | LayerSource::Solid { .. } | LayerSource::Shape | LayerSource::Text)
        || layer.switches.adjustment
        || layer.blend_mode != BlendMode::Normal
        || r.quality(layer) == Quality::Wireframe
        || r.pipe().to_blend().is_some()
        || r.profile.is_some()
        || styles::active(ctx, layer)
        || r.paired_effect_motion(ctx, layer)
    {
        return None;
    }
    let blur = layer.effects().filter(|fx| layer.switches.effects && !fx.children.is_empty());
    if let Some(fx) = blur {
        for node in &fx.children {
            let effectcraft_project::Node::Group(group) = node else { return None };
            let effectcraft_project::GroupKind::Effect { effect } = &group.kind else { return None };
            if !matches!(effect.as_str(), "ec.blur.gaussian" | "ec.blur.fastbox") {
                return None;
            }
        }
    }
    let opacity = r.layer_opacity(ctx, layer);
    if !opacity.is_finite() || opacity <= 0.0 {
        return None;
    }

    let decoded = if start.cover.is_none() && blur.is_none() { walk::Picture::read(r, ctx, layer) } else { None };
    // Never place the unfiltered picture for an effect layer. Animated
    // blurs stay on the GPU. Static ones use the ordinary cached body.
    let (at, src, bounded) = if blur.is_some() {
        match walk::resident_fx(e, r, ctx, layer) {
            Some(Prepared::Ready((shape, img))) => (r.placement(ctx, layer, &shape), img, false),
            Some(Prepared::Failed) => return Some(Prepared::Failed),
            Some(Prepared::Empty) => return Some(Prepared::Empty),
            None => {
                let Some(st) = r.styled_layer(ctx, layer) else { return Some(Prepared::Empty) };
                if !st.plain || st.body.img.is_empty() {
                    return None;
                }
                let Some(img) = e.g.upload_buf(&st.body) else { return Some(Prepared::Failed) };
                (r.placement(ctx, layer, &st.body), img, bounded_sprite(&st.body.img))
            }
        }
    } else if let Some(picture) = start.cover.or(decoded.as_ref()) {
        let bounded = match picture {
            walk::Picture::Levels(..) => true,
            walk::Picture::Float(p) if p.img.is_empty() => return None,
            walk::Picture::Float(p) => p.conversion.is_none() && bounded_sprite(&p.img),
        };
        // Wait for the clipped, de-duplicated tap count before expanding.
        let (src, scale) = picture.upload(e, true)?;
        let shape = Buf { img: Image { width: src.width, height: src.height, data: Vec::new() }, offset: [0.0; 2], scale };
        (r.placement(ctx, layer, &shape), src, bounded)
    } else {
        let st = r.styled_layer(ctx, layer)?;
        if !st.plain || st.body.img.is_empty() {
            return None;
        }
        (r.placement(ctx, layer, &st.body), e.g.upload_buf(&st.body)?, bounded_sprite(&st.body.img))
    };
    let matte = match r.track_matte(ctx, layer) {
        Some((m, kind)) => {
            let Some((img, origin)) = walk::placed_matte(e, r, ctx, m, size, true) else { return Some(Prepared::Failed) };
            Some(Track { img, origin, kind })
        }
        None => None,
    };
    Some(Prepared::Ready(Draw { at, src, opacity, bounded, matte, preserve: layer.preserve_transparency }))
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
const MAX_SHIFTS: usize = 32;
const MATTE_WORDS: usize = 4;
const BINS: usize = 32;
const BIN_WORDS: usize = 4 + 2 * BINS;

// One bit per original pose, including repeated holds. Coarsening each
// axis independently can add candidates but cannot remove a covered tap.
// Host and shader index relative to the same half-open shutter union.
fn shutter_bins(bounds: [u32; 4], poses: &[[u32; 4]], bounded: bool) -> [u32; BIN_WORDS] {
    let mut words = [0; BIN_WORDS];
    let area = |[l, t, r, b]: [u32; 4]| u128::from(r - l) * u128::from(b - t);
    if poses.len() < 4 || poses.iter().copied().map(area).sum::<u128>() * 2 >= area(bounds) * poses.len() as u128 {
        return words;
    }
    for axis in 0..2 {
        let extent = bounds[axis + 2] - bounds[axis];
        let shift = extent.div_ceil(BINS as u32).next_power_of_two().trailing_zeros();
        words[axis] = shift;
        let base = 4 + axis * BINS;
        for (i, pose) in poses.iter().enumerate() {
            let lo = (pose[axis] - bounds[axis]) >> shift;
            let hi = (pose[axis + 2] - 1 - bounds[axis]) >> shift;
            for bits in &mut words[base + lo as usize..=base + hi as usize] {
                *bits |= 1u32 << i;
            }
        }
    }
    // Always safe to skip an entirely empty bin. Keep the original
    // arithmetic in occupied bins unless the sprite is known bounded.
    words[2] = if bounded { 2 } else { 1 };
    words
}

struct Plan {
    variant: Variant,
    expand: bool,
    words: [u32; 12 + 12 * MAX_SHIFTS + MATTE_WORDS + BIN_WORDS],
    loads: u64,
    float_inputs: u64,
}

impl Draw {
    fn variant(&self) -> Variant {
        if self.at.matrices.iter().any(|m| {
            let [[a, b, _], [c, d, _], _] = m.0;
            [a, b, c, d] != [1.0, 0.0, 0.0, 1.0]
        }) {
            Variant::Affine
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
            return walk::place_uploaded(e, canvas, &self.src, &self.at, BlendMode::Normal, self.opacity, levels);
        }
        let blank = e.zeros(canvas.width, canvas.height);
        let mut iso = walk::place_uploaded(e, &blank, &self.src, &self.at, BlendMode::Normal, 1.0, None);
        if let Some(Track { img, origin: [x, y], kind }) = &self.matte {
            // A later refusal (e.g. a foreground mip) must not re-read
            // the matte. Restore transparent black before inversion.
            let full;
            let mask = if (img.width, img.height) == (canvas.width, canvas.height) {
                img
            } else {
                full = e.crop(img, -i64::from(*x), -i64::from(*y), canvas.width, canvas.height);
                &full
            };
            iso = ops::matte(e, &iso, mask, *kind);
        }
        if self.preserve {
            iso = ops::preserve(e, &iso, canvas);
        }
        ops::blend_full(e, canvas, &iso, BlendMode::Normal, self.opacity, self.at.seed, levels)
    }

    fn plan(&self, size: (u32, u32), levels: Option<f32>, clear: bool, repeat: bool) -> Option<Plan> {
        let n = self.at.matrices.len();
        let extent = self.src.texture.size();
        if !(1..=MAX_SHIFTS).contains(&n) || (extent.width, extent.height) != (self.src.width, self.src.height) {
            return None;
        }
        let bytes = self.src.texture.format() == wgpu::TextureFormat::Rgba8Unorm;
        if bytes && levels != Some(255.0) {
            return None;
        }
        let samples = |len: u32| u64::from(len) + u64::from(repeat && !len.is_multiple_of(2));
        let canvas = samples(size.0) * samples(size.1);
        let mut loads = if clear { 0 } else { canvas };
        let mut matte_bounds = [0; MATTE_WORDS];
        let matte = match &self.matte {
            None => 0,
            Some(Track { img, origin: [x, y], kind }) => {
                let right = x.checked_add(img.width)?;
                let bottom = y.checked_add(img.height)?;
                if right > size.0 || bottom > size.1 {
                    return None;
                }
                matte_bounds = [*x, *y, right, bottom];
                // Only the logical last column/row receives a VP9 repeat.
                let cols = if right == size.0 { samples(right) } else { u64::from(right) };
                let rows = if bottom == size.1 { samples(bottom) } else { u64::from(bottom) };
                loads += (cols - u64::from(*x)) * (rows - u64::from(*y));
                match kind {
                    MatteKind::Alpha => 1,
                    MatteKind::AlphaInverted => 2,
                    MatteKind::Luma => 3,
                    MatteKind::LumaInverted => 4,
                }
            }
        };
        let float_inputs = loads;
        let variant = self.variant();
        let mut words = [0; 12 + 12 * MAX_SHIFTS + MATTE_WORDS + BIN_WORDS];
        let q = levels.unwrap_or(0.0).to_bits();
        let inv = levels.map_or(0.0, |l| 1.0 / l).to_bits();
        let full = matches!(self.at.sampling, Sampling::Bilinear) && !self.bounded;
        let mut bounds = [size.0, size.1, 0, 0];
        let mut poses = [[0; 4]; MAX_SHIFTS];
        let mut flags = u32::from(clear);
        for (i, m) in self.at.matrices.iter().enumerate() {
            // Reject the entire sequence on a miss. Never renormalize
            // a subset of the shutter or switch sources between samples.
            let ([left, top, right, bottom], taps) = if variant == Variant::Affine {
                let record = self.affine(m, size)?;
                let base = 12 + 12 * i;
                words[base..base + 12].copy_from_slice(&record);
                ([record[8], record[9], record[10], record[11]], 4)
            } else {
                let [x, y] = origin(m, self.at.sampling, &self.src, size)?;
                let dx = u32::from(full || x.fract() != 0.0);
                let dy = u32::from(full || y.fract() != 0.0);
                if variant == Variant::Single {
                    // The final quantizer alone recovers an unmixed integer
                    // tap on transparent black. Every mix needs codes first.
                    let recover = bytes && (!clear || self.opacity != 1.0 || dx != 0 || dy != 0);
                    let layer_flags = u32::from(clear) | (u32::from(recover) << 1);
                    words[..8].copy_from_slice(&[x.to_bits(), y.to_bits(), self.opacity.min(1.0).to_bits(), q, inv, layer_flags, dx, dy]);
                } else {
                    let base = 12 + 4 * i;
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
            poses[i] = [left, top, right, bottom];
            // The foreground and sampler are fixed within this dispatch.
            // Compare the device records, including filter axes or clip
            // bounds. Reuse only consecutive poses, never reorder the sum.
            if i > 0 {
                let stride = if variant == Variant::Affine { 12 } else { 4 };
                let base = 12 + stride * i;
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
        if variant == Variant::Single {
            return Some(Plan { variant, expand: false, words, loads, float_inputs });
        }
        let opacity = if n == 1 && self.matte.is_none() && !self.preserve { self.opacity.min(1.0) } else { self.opacity };
        words[..4].copy_from_slice(&[opacity.to_bits(), q, inv, (1.0 / n as f32).to_bits()]);
        words[4..8].copy_from_slice(&[flags, n as u32, u32::from(self.preserve), matte]);
        words[8..12].copy_from_slice(&bounds);
        let end = variant.words();
        words[end - BIN_WORDS - MATTE_WORDS..end - BIN_WORDS].copy_from_slice(&matte_bounds);
        words[end - BIN_WORDS..end].copy_from_slice(&shutter_bins(bounds, &poses[..n], self.bounded));
        // Limit repeated UNORM recovery to the work of one full-source
        // bilinear pass. Long dense sweeps share a float expansion. Count
        // repeated edges and distinct pose runs, excluding both float inputs.
        let expand = bytes && n > 1 && loads - float_inputs > 4 * u64::from(self.src.width) * u64::from(self.src.height);
        words[end - BIN_WORDS + 3] = u32::from(bytes && !expand);
        Some(Plan { variant, expand, words, loads, float_inputs })
    }
}

impl CompositePipe {
    fn bind(&self, e: &Enc, draw: &Draw, plan: &Plan) -> Composite {
        let params = &plan.words[..plan.variant.words()];
        let uniform = e.g.buffer_init(Some("surface layer"), bytemuck::cast_slice(params), wgpu::BufferUsages::UNIFORM);
        e.uses(&draw.src);
        let view = draw.src.texture.create_view(&Default::default());
        let matte = draw.matte.as_ref().map(|Track { img, .. }| {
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
        Composite {
            semiplanar: self.semiplanar,
            pipeline: self.pipeline.clone(),
            group,
            loads: plan.loads,
            float_inputs: plan.float_inputs,
            bytes_per_load,
            _matte: matte,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Pattern, Scene, gpu, opts, set, v3};
    use crate::yuv::surface::conversion;
    use crate::yuv::{Packing, Target, start_for};
    use effectcraft_keyframe::{Keyframe, Value};
    use effectcraft_project::{BitDepth, Footage, TrackMatte};
    use effectcraft_raster::yuv::surface::Format;
    use effectcraft_render::disk_cache::Frame8;
    use effectcraft_render::{Backend, FloatCurve, FootageSource, RenderOpts};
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
            top.props.prop_mut("transform/position").unwrap().keys =
                vec![Keyframe::new(Tick::ZERO, v3(-6.0, 12.0)), Keyframe::new(Tick::from_seconds_f64(0.5), v3(56.0, 23.25))];
            match motion {
                Pan => {}
                Tilt => set(&mut top, "transform/rotation", Value::Scalar(7.0)),
                Spin => {
                    top.props.prop_mut("transform/rotation").unwrap().keys =
                        vec![Keyframe::new(Tick::ZERO, Value::Scalar(-35.0)), Keyframe::new(Tick::from_seconds_f64(0.5), Value::Scalar(90.0))];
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
    fn moving_movie_matte_keeps_its_offset_through_packing_and_mip_fallback() {
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let size = (257, 133);
        let t = Tick::from_seconds_f64(0.25);
        for (kind, scale, mode) in [
            (MatteKind::Alpha, 100.0, Conversion::Rgb8(Codes420::EightMean.into())),
            (MatteKind::LumaInverted, 100.0, Conversion::Main10),
            (MatteKind::AlphaInverted, 25.0, Conversion::Main10),
        ] {
            let mut s = Scene::new(BitDepth::Bpc32);
            s.comp.width = size.0;
            s.comp.height = size.1;
            s.comp.enable_motion_blur = true;
            s.comp.motion_blur_samples = 7;
            *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
            let mut mask = s.footage(37, 29);
            mask.switches.video = false;
            mask.switches.motion_blur = true;
            set(&mut mask, "transform/rotation", Value::Scalar(23.0));
            set(&mut mask, "transform/opacity", Value::Scalar(67.0));
            mask.props.prop_mut("transform/position").unwrap().keys =
                vec![Keyframe::new(Tick::ZERO, v3(185.5, 92.25)), Keyframe::new(Tick::from_seconds_f64(0.5), v3(300.0, 152.0))];
            let mut top = s.solid([0.87, 0.22, 0.47], size.0, size.1);
            top.switches.sampling = effectcraft_project::Sampling::Bilinear;
            top.track_matte = Some(TrackMatte { layer: s.push(mask), kind });
            if scale < 100.0 {
                set(&mut top, "transform/scale", v3(scale, scale));
                set(&mut top, "transform/position", v3(235.0, 118.5));
            }
            s.push(top);
            let source = Counted::default();
            let mut r = Renderer::new(&s.p, &source, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(gpu);
            let pack = |fuse: bool| {
                let pending = crate::yuv::start(&mut Enc::new(g), pipe, size, [0.13; 3], mode, |e| {
                    if !fuse {
                        return walk::render(e, &r, s.cid, t).map(MovieInput::from);
                    }
                    let input = planar(e, pipe, &r, s.cid, t, size, mode)?;
                    if scale < 100.0 {
                        assert!(input.composite.is_none(), "foreground mip must decline after matte preparation");
                    } else {
                        let track = input.composite.as_ref()?._matte.as_ref()?;
                        assert!(track.width < size.0 && track.height < size.1, "movie matte stayed full size");
                    }
                    Some(input)
                })
                .unwrap();
                let bytes = pending.finish_with(|view, _| Ok(view.to_vec())).unwrap();
                (bytes, source.0.swap(0, Ordering::Relaxed))
            };
            let (want, reads) = pack(false);
            let (got, requests) = pack(true);
            assert_eq!(got, want, "{kind:?}, scale {scale}");
            assert!(reads > 0);
            assert_eq!(requests, reads, "a declined tail cannot read the mask again");
        }
    }

    #[test]
    fn movie_tail_uses_the_padded_blur_before_rotating_a_moving_layer() {
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let t = Tick::from_seconds_f64(0.25);
        for (id, parameter, scale, matte) in
            [("ec.blur.gaussian", "blurriness", 130.0, false), ("ec.blur.fastbox", "radius", -105.0, true), ("ec.blur.gaussian", "blurriness", 25.0, true)]
        {
            let mut s = Scene::new(BitDepth::Bpc32);
            s.comp.enable_motion_blur = true;
            s.comp.motion_blur_samples = 8;
            s.comp.motion_blur_adaptive_limit = 16;
            *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
            let size = (s.comp.width, s.comp.height);
            let mut top = s.footage(23, 17);
            if matte {
                let mut mask = s.solid([0.3, 0.7, 0.8], 53, 35);
                mask.switches.video = false;
                top.track_matte = Some(TrackMatte { layer: s.push(mask), kind: MatteKind::Luma });
            }
            s.effect(&mut top, id, &[(parameter, Value::Scalar(4.75)), ("repeatEdge", Value::Bool(false))]);
            top.switches.motion_blur = true;
            top.props.prop_mut("transform/position").unwrap().keys =
                vec![Keyframe::new(Tick::ZERO, v3(17.25, 12.75)), Keyframe::new(Tick::from_seconds_f64(0.5), v3(78.0, 51.0))];
            set(&mut top, "transform/rotation", Value::Scalar(31.0));
            set(&mut top, "transform/scale", v3(scale, scale.abs()));
            s.push(top);
            let source = Counted::default();
            let mut r = Renderer::new(&s.p, &source, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(gpu);
            let pack = |fuse: bool| {
                let pending = crate::yuv::start(&mut Enc::new(g), pipe, size, [0.2; 3], Conversion::Main10, |e| {
                    if !fuse {
                        return walk::render(e, &r, s.cid, t).map(MovieInput::from);
                    }
                    let input = render(e, pipe, &r, s.cid, t, size, Output::Planar)?;
                    assert_eq!(input.composite.is_some(), scale.abs() >= 50.0, "{id} at {scale}%");
                    Some(input)
                })
                .unwrap();
                (pending.finish().unwrap(), source.0.swap(0, Ordering::Relaxed))
            };
            let (expected, reads) = pack(false);
            let (actual, fused_reads) = pack(true);
            assert_eq!(actual, expected, "{id} at {scale}%");
            assert_eq!(fused_reads, reads, "repeated input for {id} at {scale}%");
        }
    }

    #[test]
    fn shutter_bins_keep_every_filtered_edge_and_skip_empty_diagonal_regions() {
        let poses: [[u32; 4]; MAX_SHIFTS] = std::array::from_fn(|i| {
            let x = 7 + 32 * i as u32;
            let y = 5 + 13 * i as u32;
            [x, y, x + 19, y + 10]
        });
        let bounds = [7, 5, poses[31][2], poses[31][3]];
        let bins = shutter_bins(bounds, &poses, true);
        let candidates = |x, y| {
            let col = (x - bounds[0]) >> bins[0];
            let row = (y - bounds[1]) >> bins[1];
            bins[4 + col as usize] & bins[4 + BINS + row as usize]
        };
        for (i, &[l, t, r, b]) in poses.iter().enumerate() {
            for y in t..b {
                for x in l..r {
                    assert_ne!(candidates(x, y) & (1u32 << i), 0, "pose {i} at ({x}, {y})");
                }
            }
        }
        assert_eq!(candidates(bounds[0], bounds[3] - 1), 0);
        let mut visits = 0;
        for y in bounds[1]..bounds[3] {
            for x in bounds[0]..bounds[2] {
                visits += candidates(x, y).count_ones();
            }
        }
        let dense = (bounds[2] - bounds[0]) * (bounds[3] - bounds[1]) * poses.len() as u32;
        assert!(visits * 10 < dense, "{visits} pose candidates for {dense} dense visits");
    }

    #[test]
    fn sparse_shutter_bins_match_materialized_holds_at_clipped_and_odd_edges() {
        use effectcraft_geom::vec2;

        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let src = g.upload_image(&crate::tests::pattern(5, 15, 11)).unwrap();
        for (surface, affine, bounded) in [(false, false, true), (true, true, true), (false, true, false), (true, false, false)] {
            let size = if surface { (128, 76) } else { (129, 77) };
            let backdrop = g.upload_image(&crate::tests::pattern(8, size.0, size.1)).unwrap();
            let matte = g.upload_image(&crate::tests::pattern(11, size.0, size.1)).unwrap();
            let matrices = (0..32)
                .map(|i| {
                    let group = f64::from(i / 8);
                    let pos = Mat3::translate(vec2(3.75 + 38.0 * group, 3.5 + 21.0 * group));
                    if affine { pos * Mat3::rotate_deg(23.0) * Mat3::scale(vec2(-1.3, 0.9)) } else { pos }
                })
                .collect();
            let draw = Draw {
                at: Placement { matrices, sampling: Sampling::Bilinear, seed: 0 },
                src: src.clone(),
                opacity: 0.77,
                bounded,
                matte: Some(Track { img: matte, origin: [0; 2], kind: MatteKind::LumaInverted }),
                preserve: true,
            };
            let pack = |fuse: bool| {
                let (target, pipeline, output) = if surface {
                    (Target::StagedSurface, pipe.surface_pipeline(&g.device, None).unwrap(), Output::Surface)
                } else {
                    (Target::Staged, &pipe.pipe, Output::Planar)
                };
                let packing = Packing { target, pipeline, resize: None };
                start_for(&mut Enc::new(g), pipe, size, [0.17; 3], Conversion::Main10, packing, |e| {
                    if !fuse {
                        return Some(MovieInput::from(draw.place(e, &backdrop, None)));
                    }
                    let plan = draw.plan(size, None, false, false)?;
                    let bins = plan.variant.words() - BIN_WORDS;
                    assert_ne!(plan.words[bins + 2], 0, "the sparse sweep must use the filtered bounds");
                    let pipeline = pipe.composite_pipe(&g.device, output, plan.variant)?;
                    Some(MovieInput { canvas: backdrop.clone(), composite: Some(pipeline.bind(e, &draw, &plan)) })
                })
                .unwrap()
                .finish_with(|view, _| Ok(view.to_vec()))
                .unwrap()
            };
            assert_eq!(pack(true), pack(false), "surface {surface}, affine {affine}, bounded {bounded}");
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
    fn affine_shutter_declines_an_unsupported_middle_sample_before_dispatch() {
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let mirror = Mat3([[-1.0, 0.0, 16.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
        let mut draw = Draw {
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
                Conversion::Rgb8(Yuv420 { codes: Codes420::EightMean, dither: true }),
            ] {
                let pack = |fuse: bool| {
                    let pending = crate::yuv::start(&mut Enc::new(g), pipe, (w, h), bg, mode, |e| {
                        if !fuse {
                            return walk::render(e, &r, s.cid, Tick::ZERO).map(MovieInput::from);
                        }
                        let input = planar(e, pipe, &r, s.cid, Tick::ZERO, (w, h), mode)?;
                        assert!(input.composite.is_some(), "missed fused planar output at {w}x{h} {:?}", mode.output());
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

    fn byte_movie() -> (Scene, Levels) {
        use effectcraft_project::{FootageKind, ItemKind};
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
        (s, source)
    }

    #[test]
    fn byte_movie_recovers_before_opacity_and_tracks_float_backdrop_and_matte_reads() {
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        for masked in [false, true] {
            let (mut s, source) = byte_movie();
            let size = (s.comp.width, s.comp.height);
            let mut top = s.p.comp_mut(s.cid).unwrap().layers.remove(0);
            set(&mut top, "transform/opacity", Value::Scalar(43.0));
            let mut card = s.solid([0.23, 0.47, 0.19], size.0, size.1);
            set(&mut card, "transform/opacity", Value::Scalar(67.0));
            s.push(card);
            if masked {
                let mut m = s.solid([0.79, 0.2, 0.17], 13, 9);
                m.switches.video = false;
                top.track_matte = Some(TrackMatte { layer: s.push(m), kind: MatteKind::LumaInverted });
                top.preserve_transparency = true;
            }
            s.push(top);
            let mut r = Renderer::new(&s.p, &source, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(gpu);
            let mode = Conversion::Rgb8(Codes420::EightMean.into());
            let pack = |fuse: bool| {
                let mut traffic = 0;
                let pending = crate::yuv::start(&mut Enc::new(g), pipe, size, [0.17; 3], mode, |e| {
                    if !fuse {
                        return walk::render(e, &r, s.cid, Tick::ZERO).map(MovieInput::from);
                    }
                    let input = planar(e, pipe, &r, s.cid, Tick::ZERO, size, mode)?;
                    let composite = input.composite.as_ref()?;
                    assert_eq!(composite.bytes_per_load, 4);
                    let pixels = u64::from(size.0.next_multiple_of(2)) * u64::from(size.1.next_multiple_of(2));
                    traffic = pixels * (4 + 16);
                    if masked {
                        let mask = composite._matte.as_ref()?;
                        assert!(mask.width < size.0 && mask.height < size.1);
                        traffic += u64::from(mask.width) * u64::from(mask.height) * 16;
                    }
                    Some(input)
                })
                .unwrap();
                let bytes = pending.finish_with(|view, _| Ok(view.to_vec())).unwrap();
                assert_eq!(source.1.swap(0, Ordering::Relaxed), 1);
                (bytes, traffic)
            };
            let (want, _) = pack(false);
            let before = g.packed_movie_traffic();
            let (got, traffic) = pack(true);
            assert_eq!(got, want, "masked {masked}");
            assert_eq!(g.packed_movie_traffic().texture_reads - before.texture_reads, traffic);
        }
    }

    #[test]
    fn clipped_byte_shutters_keep_native_taps_and_dense_motion_expands_once() {
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let t = Tick::from_seconds_f64(0.25);
        // Seven distinct poses. The translated right edge uses two taps
        // and the reflection uses four, including the affine filter halo.
        for (x, scale, columns, taps, bytes) in [(129.75, 100.0, 17, 2, 4), (137.75, -100.0, 10, 4, 4), (48.75, 100.0, 98, 2, 16)] {
            let (mut s, source) = byte_movie();
            let size = (s.comp.width, s.comp.height);
            let comp = s.p.comp_mut(s.cid).unwrap();
            comp.enable_motion_blur = true;
            comp.motion_blur_samples = 7;
            let mut top = comp.layers.remove(0);
            top.switches.motion_blur = true;
            top.preserve_transparency = true;
            set(&mut top, "transform/scale", v3(scale, 100.0));
            set(&mut top, "transform/opacity", Value::Scalar(63.0));
            top.props.prop_mut("transform/position").unwrap().keys =
                vec![Keyframe::new(Tick::ZERO, v3(x - 1.0, 30.5)), Keyframe::new(Tick::from_seconds_f64(0.5), v3(x + 1.0, 30.5))];
            let mut card = s.solid([0.21, 0.47, 0.63], size.0, size.1);
            set(&mut card, "transform/opacity", Value::Scalar(51.0));
            s.push(card);
            let mut mask = s.solid([0.23, 0.79, 0.47], 13, 9);
            mask.switches.video = false;
            set(&mut mask, "transform/position", v3(93.0, 30.5));
            top.track_matte = Some(TrackMatte { layer: s.push(mask), kind: MatteKind::LumaInverted });
            s.push(top);
            let mut r = Renderer::new(&s.p, &source, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(gpu);
            let mode = Conversion::Rgb8(Codes420::EightMean.into());
            let pack = |fuse: bool| {
                let mut expected = 0;
                let pending = crate::yuv::start(&mut Enc::new(g), pipe, size, [0.19; 3], mode, |e| {
                    if !fuse {
                        return walk::render(e, &r, s.cid, t).map(MovieInput::from);
                    }
                    let input = planar(e, pipe, &r, s.cid, t, size, mode)?;
                    let draw = input.composite.as_ref()?;
                    assert_eq!(draw.bytes_per_load, bytes);
                    let mask = draw._matte.as_ref()?;
                    // Only the last column of this cropped mask repeats.
                    let float = 98 * 62 + u64::from(mask.width + 1) * u64::from(mask.height);
                    expected = float * 16 + 7 * columns * 62 * taps * bytes;
                    Some(input)
                })
                .unwrap();
                let output = pending.finish_with(|view, _| Ok(view.to_vec())).unwrap();
                assert_eq!(source.1.swap(0, Ordering::Relaxed), 1);
                (output, expected)
            };
            let (want, _) = pack(false);
            let before = g.packed_movie_traffic();
            let (got, expected) = pack(true);
            assert_eq!(got, want, "position {x}");
            assert_eq!(g.packed_movie_traffic().texture_reads - before.texture_reads, expected, "position {x}");
        }
    }

    #[test]
    fn held_movie_upload_is_shared_across_packed_draws_until_replaced_or_trimmed() {
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        g.trim_uploads();
        let pipe = g.yuv_pipe().unwrap();
        let (s, source) = byte_movie();
        let (w, h) = (s.comp.width, s.comp.height);
        let bytes = source.0.rgba.len();
        let changed = Levels(Arc::new(Frame8 { width: w, height: h, rgba: vec![0; bytes] }), AtomicUsize::new(0));
        let start = |source: &Levels| {
            let mut r = Renderer::new(&s.p, source, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(gpu);
            let mode = Conversion::Rgb8(Codes420::Ten.into());
            crate::yuv::start(&mut Enc::new(g), pipe, (w, h), [0.13; 3], mode, |e| {
                let input = planar(e, pipe, &r, s.cid, Tick::ZERO, (w, h), mode)?;
                assert_eq!(input.composite.as_ref()?.bytes_per_load, 4);
                Some(input)
            })
            .unwrap()
        };
        let before = g.transfer_stats();
        let first = start(&source);
        let second = start(&source);
        assert_eq!(g.transfer_stats().upload_bytes - before.upload_bytes, bytes as u64);
        let want = second.finish().unwrap();
        let other = start(&changed).finish().unwrap();
        assert_ne!(want, other);
        assert_eq!(first.finish().unwrap(), want);
        assert_eq!(start(&source).finish().unwrap(), want);
        g.trim_uploads();
        assert_eq!(start(&source).finish().unwrap(), want);
        assert_eq!(g.transfer_stats().upload_bytes - before.upload_bytes, 4 * bytes as u64);
        assert_eq!(source.1.load(Ordering::Relaxed), 4);
        assert_eq!(changed.1.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn movie_levels_expand_before_filtering_including_affine_taps() {
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let (mut s, source) = byte_movie();
        let (width, height) = (s.comp.width, s.comp.height);
        for (dx, opacity, angle, scale, bytes) in [
            (0.0, 100.0, 0.0, 100.0, Some(4)),
            (-3.0, 100.0, 0.0, 100.0, Some(4)),
            (0.25, 100.0, 0.0, 100.0, Some(4)),
            (0.0, 57.0, 0.0, 100.0, Some(4)),
            (0.25, 57.0, 0.0, 100.0, Some(4)),
            (0.0, 100.0, 17.0, 100.0, Some(4)),
            (0.0, 100.0, 17.0, 25.0, None),
        ] {
            let layer = &mut s.p.comp_mut(s.cid).unwrap().layers[0];
            set(layer, "transform/position", v3(f64::from(width) * 0.5 + dx, f64::from(height) * 0.5));
            set(layer, "transform/opacity", Value::Scalar(opacity));
            set(layer, "transform/rotation", Value::Scalar(angle));
            set(layer, "transform/scale", v3(scale, scale));
            let mut r = Renderer::new(&s.p, &source, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(gpu);
            for mode in [Conversion::Rgb8(Codes420::Eight.into()), Conversion::Rgb8(Codes420::Ten.into()), Conversion::Rgb8(Codes420::EightMean.into())] {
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
                    let taps = if angle != 0.0 {
                        4
                    } else if dx.fract() != 0.0 {
                        2
                    } else {
                        1
                    };
                    let repeat = mode.output().codes == Codes420::EightMean;
                    let cols = width - dx.abs() as u32 + u32::from(repeat && dx >= 0.0 && !width.is_multiple_of(2));
                    let rows = height + u32::from(repeat && !height.is_multiple_of(2));
                    let visible = u64::from(cols) * u64::from(rows);
                    assert_eq!(g.packed_movie_traffic().texture_reads - before.texture_reads, visible * taps * 4);
                }
            }
        }
    }

    #[test]
    fn opaque_panels_skip_blurred_uploads_only_when_the_last_pixel_is_hidden() {
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let mut s = Scene::new(BitDepth::Bpc8);
        let size = (s.comp.width, s.comp.height);
        let back = s.solid([0.91, 0.33, 0.21], size.0, size.1);
        s.push(back);
        let mut blur = s.solid([0.18, 0.87, 0.41], 23, 17);
        s.effect(&mut blur, "ec.blur.gaussian", &[("blurriness", Value::Scalar(4.0))]);
        s.push(blur);
        // Two panels cover all but the final pixel of this odd canvas.
        for (w, h, x, y) in [(97, 60, 48.5, 30.0), (96, 1, 48.0, 60.5), (1, 1, 96.5, 60.5)] {
            let mut panel = s.solid([0.11, 0.27, 0.64], w, h);
            set(&mut panel, "transform/position", v3(x, y));
            s.push(panel);
        }
        let pack = |scene: &Scene, export| {
            let mut r = Renderer::new(&scene.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(gpu);
            r.gpu_cover_union = true;
            r.gpu_export = export;
            let mode = Conversion::Rgb8(Codes420::EightMean.into());
            let before = g.transfer_stats();
            let result = crate::yuv::start(&mut Enc::new(g), pipe, size, [0.1; 3], mode, |e| planar(e, pipe, &r, scene.cid, Tick::ZERO, size, mode))
                .unwrap()
                .finish()
                .unwrap();
            (result, g.transfer_stats().uploads - before.uploads)
        };
        let (reference, all) = pack(&s, false);
        let (covered, kept) = pack(&s, true);
        assert_eq!(covered, reference);
        assert!(kept < all, "a covered blur should never upload");
        for mode in [BlendMode::Screen, BlendMode::Normal] {
            let corner = &mut s.p.comp_mut(s.cid).unwrap().layers[0];
            corner.blend_mode = mode;
            corner.switches.video = mode == BlendMode::Screen;
            let ordinary = pack(&s, false);
            assert_ne!(ordinary.0, covered, "the last pixel has to reveal the background");
            assert_eq!(pack(&s, true), ordinary, "a gap or Screen must retain the original draws");
        }
    }

    #[test]
    fn opaque_movie_cover_reuses_its_proof_and_has_no_backdrop_load() {
        use effectcraft_project::{AlphaMode, FootageKind, ItemKind};
        use effectcraft_render::Accelerator;
        let Some(gpu) = gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        let mut s = Scene::new(BitDepth::Bpc8);
        let (width, height) = (s.comp.width, s.comp.height);
        let hidden = s.solid([0.5, 0.3, 0.1], 31, 23);
        s.push(hidden);
        let mut top = s.footage(width, height);
        let LayerSource::Footage { item } = &top.source else { panic!("footage layer") };
        let ItemKind::Footage(f) = &mut s.p.item_mut(*item).unwrap().kind else { panic!("footage") };
        f.kind = FootageKind::Video;
        f.path = "opaque.mov".into();
        f.alpha = AlphaMode::Ignore;
        f.duration = Tick::from_seconds_f64(2.0);
        top.switches.sampling = effectcraft_project::Sampling::Bilinear;
        s.push(top);
        let rgba = crate::tests::pattern(7, width, height)
            .data
            .into_iter()
            .flat_map(|mut p| {
                p[3] = 1.0;
                effectcraft_raster::quantize_px_u8(p)
            })
            .collect();
        let source = Levels(Arc::new(Frame8 { width, height, rgba }), AtomicUsize::new(0));
        let mut r = Renderer::new(&s.p, &source, RenderOpts { backend: Backend::Gpu, ..opts() });
        r.accel = Some(gpu);
        let mode = Conversion::Rgb8(Codes420::EightMean.into());
        let pack = |fuse: bool| {
            let pending = crate::yuv::start(&mut Enc::new(g), pipe, (width, height), [0.3; 3], mode, |e| {
                if !fuse {
                    return walk::render(e, &r, s.cid, Tick::ZERO).map(MovieInput::from);
                }
                let input = planar(e, pipe, &r, s.cid, Tick::ZERO, (width, height), mode)?;
                let draw = input.composite.as_ref().unwrap();
                let samples = u64::from(width.next_multiple_of(2)) * u64::from(height.next_multiple_of(2));
                assert_eq!(draw.loads, samples, "the covered prefix must not add a canvas read");
                assert_eq!(draw.bytes_per_load, 4, "the original movie levels feed the packer");
                Some(input)
            })
            .unwrap();
            let result = pending.finish().unwrap();
            assert_eq!(source.1.swap(0, Ordering::Relaxed), 1, "the covering frame was requested twice");
            result
        };
        let expected = pack(false);
        assert_eq!(pack(true), expected);

        // Enter through the same accelerator method as Cx::start_yuv420.
        // Software adapters retain the materialized conversion.
        let before = g.packed_movie_traffic();
        let pending = gpu.comp_frame_yuv420(&r, s.cid, Tick::ZERO, [0.3; 3], mode.output()).unwrap();
        assert_eq!(pending.finish().unwrap(), expected);
        assert_eq!(source.1.load(Ordering::Relaxed), 1);
        if !g.software {
            let samples = u64::from(width.next_multiple_of(2)) * u64::from(height.next_multiple_of(2));
            assert_eq!(g.packed_movie_traffic().texture_reads - before.texture_reads, samples * 4);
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
