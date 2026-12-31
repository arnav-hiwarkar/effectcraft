//! CPU pointwise effects and compact evaluation of solid layers.

use effectcraft_raster::Px;
use rayon::prelude::*;

use crate::color::Pipe;
use crate::layers::Colours;
use crate::{Buf, FxStep, Image};

/// Keep the full cover's pixel phase, even for fractional glyph bearings.
/// Decline if the two additions on either axis would round differently
/// from the original cover, in effect space or on returning to layer space.
pub(crate) fn align_paint(buf: &mut Buf, size: [f64; 2], origin: [f64; 2]) {
    use effectcraft_effects::GRID_ALIGN;

    let Some((dx, dy, w, h)) = effectcraft_effects::cover_plan(buf.offset, buf.scale, size, buf.img.width, buf.img.height) else { return };
    let [left, top] = [dx, dy].map(|n| n % GRID_ALIGN);
    for (axis, full, kept) in [(0, dx, left), (1, dy, top)] {
        let covered = buf.offset[axis] + f64::from(full);
        let aligned = buf.offset[axis] + f64::from(kept);
        let shift = f64::from(full - kept);
        let back = origin[axis] * buf.scale;
        if (-aligned).ceil().max(0.0) != shift || aligned + shift != covered || (aligned - back) + shift != covered - back {
            buf.cover(size);
            return;
        }
    }
    // The reduction filter clamps an odd final row or column. Retain
    // complete blocks unless the covered buffer itself ends in that block.
    let tail = |end: u32, limit: u32| (end.div_ceil(GRID_ALIGN) * GRID_ALIGN).min(limit).saturating_sub(end);
    buf.pad_sides([left, top, tail(dx + buf.img.width, w), tail(dy + buf.img.height, h)]);
}

/// A full-resolution solid already covers its bounds. Use a smaller target
/// only after proving which dimensions cannot influence the output.
struct Samples(Option<Buf>);

impl crate::FxTarget for Samples {
    fn gpu(&mut self, _: &[FxStep]) -> bool {
        false
    }

    fn cpu(&mut self, f: &mut dyn FnMut(Buf) -> Buf) {
        self.0 = self.0.take().map(f);
    }

    fn cover(&mut self, _: [f64; 2]) {}
    fn align(&mut self, _: [f64; 2]) {}
}

impl crate::Renderer<'_> {
    /// Can the whole CPU stack run on just the painted text or shape?
    /// A pointwise effect alone is insufficient: Levels, for example, can
    /// lift zero alpha. These grades only map straight RGB under coverage.
    /// The ramp additionally reconstructs its full-grid coordinates.
    pub(crate) fn compact_paint(&self, ctx: &crate::EvalCtx, layer: &effectcraft_project::Layer) -> bool {
        use effectcraft_project::{GroupKind, LayerSource};

        if !matches!(layer.source, LayerSource::Shape | LayerSource::Text) || !layer.switches.effects || layer.switches.adjustment {
            return false;
        }
        let Some(fx) = layer.effects().filter(|g| !g.children.is_empty()) else { return false };
        if layer.is_3d() || self.outer.is_some() || layer.layer_styles().is_some() || self.active_accel().is_some() {
            return false;
        }
        // Shape motion is already in the effect input. Text placement can
        // instead choose the shutter sample count from the output corners.
        match layer.source {
            LayerSource::Shape if ctx.effects_in_comp(layer) => {}
            LayerSource::Text if !layer.switches.motion_blur && self.independent_2d(ctx, layer) => {
                // A very small or anisotropic transform may consume more
                // pyramid levels than the retained grid can represent.
                // Match raster_scale's minimum, without running a script.
                let Some(scale) = layer.transform().and_then(|tr| tr.get("scale")).filter(|p| !p.has_expression()) else { return false };
                let [x, y, _] = ctx.value(layer, scale).as_vec3();
                if !x.is_finite() || x.abs() != y.abs() || x.abs() < 100.0 / 16.0 || ctx.par_ratio(layer) != 1.0 {
                    return false;
                }
            }
            _ => return false,
        }
        let mut active = false;
        for group in fx.groups().filter(|g| g.enabled) {
            let GroupKind::Effect { effect } = &group.kind else { return false };
            if !matches!(
                effect.as_str(),
                "ec.generate.gradientramp"
                    | "ec.color.tint"
                    | "ec.color.tritone"
                    | "ec.color.brightnesscontrast"
                    | "ec.color.huesaturation"
                    | "ec.color.exposure"
                    | "ec.color.blackwhite"
                    | "ec.color.vibrance"
            ) {
                return false;
            }
            active = true;
        }
        active
    }

    /// Apply the layer's CPU effects to one already quantized uniform input.
    /// The caller establishes the solid's extent, placement and lack of masks.
    /// Keep the ordinary stack's time, seed, parameters and per-effect rounding.
    pub fn uniform_effect_pixel(&self, ctx: &crate::EvalCtx, layer: &effectcraft_project::Layer, pixel: Px) -> Option<Px> {
        if self.active_accel().is_some() || !crate::cache::pointwise(layer) {
            return None;
        }
        self.solid_samples(ctx, layer, pixel, (1, 1))?.data.first().copied()
    }

    /// A linear ramp with zero scatter and exactly one nonzero direction
    /// component reads only that coordinate. Run the ordinary effect over
    /// the full varying axis. Never infer flatness from rounded end colours.
    pub fn solid_ramp_strip(&self, ctx: &crate::EvalCtx, layer: &effectcraft_project::Layer, pixel: Px) -> Option<Image> {
        let [node] = layer.effects()?.children.as_slice() else { return None };
        let g = node.as_group()?;
        if self.active_accel().is_some()
            || ctx.expr.is_some()
            || !layer.switches.effects
            || !g.enabled
            || !matches!(&g.kind, effectcraft_project::GroupKind::Effect { effect } if effect == "ec.generate.gradientramp")
        {
            return None;
        }
        let p = effectcraft_effects::flatten_params(g, &mut |prop| ctx.value(layer, prop));
        if p.e("shape") != 0 || p.f("scatter") != 0.0 {
            return None;
        }
        let [x, y] = p.v2("start");
        let [u, v] = p.v2("end");
        let (dx, dy) = (u - x, v - y);
        if !(dx * dx + dy * dy).is_finite() || (dx == 0.0) == (dy == 0.0) {
            return None;
        }
        let (w, h) = ctx.source_size(layer);
        let size = if dx == 0.0 { (1, h) } else { (w, 1) };
        if size.0 == 0 || size.1 == 0 || size.0.max(size.1) > 8192 {
            return None;
        }
        self.solid_samples(ctx, layer, pixel, size)
    }

    fn solid_samples(&self, ctx: &crate::EvalCtx, layer: &effectcraft_project::Layer, pixel: Px, size: (u32, u32)) -> Option<Image> {
        let mut target = Samples(Some(Buf { img: Image::filled(size.0, size.1, pixel), offset: [0.0; 2], scale: 1.0 }));
        let origin = self.run_layer_effects_on(ctx, layer, &mut target);
        let buf = target.0?;
        if origin != [0.0; 2] || buf.offset != origin || buf.scale != 1.0 || (buf.img.width, buf.img.height) != size {
            return None;
        }
        Some(buf.img)
    }
}

/// Additional CPU-only runs after evaluating this frame's parameters. Never
/// use these predicates for damage: other frames may read neighbours, masks,
/// files or the host. A rejected step keeps its live host and original geometry.
pub(crate) fn conditional(id: &str, has_masks: bool) -> Option<fn(&crate::Params) -> bool> {
    let check: fn(&crate::Params) -> bool = match id {
        "ec.blur.gaussian" => |p| p.f("blurriness") == 0.0,
        "ec.blur.fastbox" => |p| p.f("radius") == 0.0,
        "ec.blur.directional" => |p| p.f("length") == 0.0,
        "ec.generate.fill" if !has_masks => |_| true,
        "ec.generate.fill" => |p| !p.b("allMasks") && p.f("fillMask") < 1.0,
        "ec.channel.setchannels" => |p| ["sourceLayer1", "sourceLayer2", "sourceLayer3", "sourceLayer4"].iter().all(|k| own(p, k)),
        "ec.channel.combiner" => |p| !p.b("useSecondLayer") || own(p, "sourceLayer"),
        "ec.channel.setmatte" => |p| own(p, "takeMatteFromLayer"),
        "ec.channel.blend" => |p| own(p, "blendWithLayer"),
        "ec.channel.calculations" => |p| own(p, "secondLayer"),
        "ec.channel.compoundarithmetic" => |p| own(p, "secondSource"),
        "ec.color.colorama" => |p| own(p, "inputPhase/addPhase") && own(p, "masking/maskLayer"),
        "ec.key.luma" | "ec.key.colorkey" => |p| p.f("edgeThin") == 0.0 && p.f("edgeFeather") == 0.0,
        "ec.key.screen" => |p| ["screenPreblur", "screenShrinkGrow", "screenSoftness"].iter().all(|k| p.f(k) == 0.0),
        "ec.key.colordifference" => |p| p.e("view") != 8, // four-up view
        "ec.key.advancedspill" => |p| p.e("method") == 1, // manual key colour
        "ec.color.lumetri" => |p| {
            p.e("basicCorrection/inputLut") != 1
                && p.e("creative/look") != 1
                && [
                    "vignette/vignetteAmount",
                    "creative/adjustments/sharpen",
                    "hslSecondary/correction/sharpen",
                    "hslSecondary/refine/denoise",
                    "hslSecondary/refine/blur",
                ]
                .iter()
                .all(|k| p.f(k) == 0.0)
        },
        _ => return None,
    };
    Some(check)
}

fn own(p: &crate::Params, name: &str) -> bool {
    p.get(name).and_then(effectcraft_keyframe::Value::as_layer).is_none()
}

/// Pixels just came through a CPU effect. Avoid a round trip for a short
/// pointwise run before the next CPU effect. Keep spatial work, expensive
/// colour transforms and unbounded runs on the accelerator. The settings
/// here have already been evaluated, including any expressions.
pub(crate) fn host_prefix(steps: &[FxStep], cpu_follows: bool) -> usize {
    let mut colours = 0;
    for (i, step) in steps.iter().enumerate() {
        let id = step.spec.id;
        if id.starts_with("ec.control.") {
            continue;
        }
        let cheap = match id {
            "ec.channel.invert" => independent(step),
            "ec.color.brightnesscontrast" => step.ctx.params.b("useLegacy"),
            "ec.generate.fill" => !effectcraft_effects::fill_uses_masks(&step.ctx),
            "ec.color.tint" | "ec.color.tritone" | "ec.channel.shiftchannels" | "ec.channel.solidcomposite" => true,
            _ => false,
        };
        if !cheap {
            return if effectcraft_effects::catalog::gpu_supported(id, &step.ctx) { 0 } else { i };
        }
        colours += 1;
        if colours > 2 {
            return 0;
        }
    }
    if cpu_follows || colours == 0 { steps.len() } else { 0 }
}

/// Output alpha depends on input alpha alone. Each output colour channel depends
/// only on its own input and alpha. This survives premultiplication, clamping
/// to rounded alpha, and composition of any number of these operations.
fn independent(step: &FxStep) -> bool {
    independent_channels(step.spec.id, || step.ctx.params.e("channel"))
}

pub(crate) fn independent_channels(id: &str, channel: impl FnOnce() -> u32) -> bool {
    match id {
        "ec.channel.invert" => matches!(channel(), 0..=3 | effectcraft_effects::INVERT_ALPHA),
        "ec.stylize.ccthreshold" => matches!(channel(), 1 | 3),
        // Only admitted after the instance checks above.
        "ec.generate.fill"
        | "ec.blur.gaussian"
        | "ec.blur.fastbox"
        | "ec.blur.directional"
        | "ec.channel.arithmetic"
        | "ec.channel.removecolormatting"
        | "ec.color.brightnesscontrast"
        | "ec.color.cccoloroffset"
        | "ec.color.curves"
        | "ec.color.exposure"
        | "ec.color.gammapedestalgain"
        | "ec.color.levels"
        | "ec.color.levelsic"
        | "ec.color.psarbitrarymap"
        | "ec.stylize.ccthresholdrgb"
        | "ec.stylize.posterize"
        | "ec.stylize.strobe"
        | "ec.utility.cineon"
        | "ec.utility.hdrcompander" => true,
        id => id.starts_with("ec.control."),
    }
}

/// Evaluate the actual effects, including every intermediate rounding. The
/// dimensions and origin are immaterial for these effects.
fn evaluate(pipe: Pipe, steps: &[FxStep], data: Vec<Px>) -> Vec<Px> {
    let img = Image { width: data.len() as u32, height: 1, data };
    let input = Buf { img, offset: [0.0; 2], scale: 1.0 };
    evaluate_buf(pipe, steps, input).img.data
}

fn evaluate_buf(pipe: Pipe, steps: &[FxStep], input: Buf) -> Buf {
    steps.iter().fold(input, |part, step| {
        let mut part = effectcraft_effects::apply(step.spec, &step.ctx, part);
        pipe.quantize(&mut part.img);
        part
    })
}

/// All opaque input codes in one ramp. A grey pixel carries three independent
/// queries, even if an effect changes alpha midway through the stack.
pub(crate) struct Channels {
    levels: f32,
    ramp: Vec<Px>,
    clear: Px,
    // Offsets of sampled translucent byte ramps. Zero means absent.
    partial: Vec<u16>,
}

impl Channels {
    /// Sample only to decide which ramps to build. A missing alpha is a
    /// cache miss, never an approximation. Limit extra queries to 1/16 of
    /// the input and at most 32,639 (all valid translucent byte pairs).
    pub(crate) fn alphas<P>(pixels: &[P], code: impl Fn(&P) -> u8) -> Vec<u8> {
        let mut counts = [0usize; 256];
        let stride = pixels.len().div_ceil(1024).max(1);
        for p in pixels.iter().step_by(stride) {
            counts[code(p) as usize] += 1;
        }
        (1..255u8).filter(|&a| counts[a as usize] * stride >= (a as usize + 1) * 16).collect()
    }

    fn new(pipe: Pipe, steps: &[FxStep], pixels: usize, alphas: &[u8]) -> Option<Self> {
        if !steps.iter().all(independent) {
            return None;
        }
        Self::build(pipe, pixels, alphas, |data| evaluate(pipe, steps, data))
    }

    pub(crate) fn build(pipe: Pipe, pixels: usize, alphas: &[u8], run: impl FnOnce(Vec<Px>) -> Vec<Px>) -> Option<Self> {
        let levels = pipe.levels?;
        if pixels < 16 * (levels as usize + 1) {
            return None;
        }
        let alphas = if levels == 255.0 { alphas } else { &[] };
        let extra: usize = alphas.iter().map(|&a| a as usize + 1).sum();
        let mut data = Vec::with_capacity(levels as usize + 2 + extra);
        data.extend((0..=levels as usize).map(|n| {
            let v = n as f32 * (1.0 / levels);
            [v, v, v, 1.0]
        }));
        let mut partial = if alphas.is_empty() { Vec::new() } else { vec![0; 256] };
        for &a in alphas {
            partial[a as usize] = data.len() as u16;
            data.extend((0..=a).map(|n| effectcraft_raster::expand_u8([n, n, n, a])));
        }
        data.push([0.0; 4]);
        let mut ramp = run(data);
        let clear = ramp.pop()?;
        Some(Self { levels, ramp, clear, partial })
    }

    fn partial_indices(&self, p: [u8; 4]) -> Option<[usize; 3]> {
        let [r, g, b, a] = p.map(usize::from);
        let base = *self.partial.get(a)? as usize;
        (base != 0 && r.max(g).max(b) <= a).then_some([base + r, base + g, base + b])
    }

    pub(crate) fn map_floats(&self, pixels: &mut [Px], fallback: impl Fn(&mut [Px]) + Sync) {
        pixels.par_chunks_mut(32 * 1024).for_each(|chunk| map_pixels(chunk, |p| self.get(p), &fallback));
    }

    /// Byte canvases already have exact codes. Pack the ramp once instead
    /// of expanding and rounding every canvas pixel on each layer.
    pub(crate) fn map_bytes(&self, pixels: &mut [[u8; 4]], fallback: impl Fn(&mut [[u8; 4]]) + Sync) {
        use effectcraft_raster::quantize_px_u8;
        let ramp: Vec<_> = self.ramp.iter().copied().map(quantize_px_u8).collect();
        let clear = quantize_px_u8(self.clear);
        let get = |p: [u8; 4]| {
            let [r, g, b] = match p[3] {
                255 => [p[0], p[1], p[2]].map(usize::from),
                0 => return (p == [0; 4]).then_some(clear),
                _ => self.partial_indices(p)?,
            };
            Some([ramp[r][0], ramp[g][1], ramp[b][2], ramp[r][3]])
        };
        pixels.par_chunks_mut(32 * 1024).for_each(|chunk| map_pixels(chunk, get, &fallback));
    }

    #[inline]
    fn get(&self, p: Px) -> Option<Px> {
        if p[3] != 1.0 {
            if p[3] == 0.0 || self.partial.is_empty() {
                return (p.map(f32::to_bits) == [0; 4]).then_some(self.clear);
            }
            let codes = p.map(|v| (v * 255.0 + 0.5) as u8);
            let [r, g, b] = self.partial_indices(codes)?;
            if effectcraft_raster::expand_u8(codes).map(f32::to_bits) != p.map(f32::to_bits) {
                return None;
            }
            return Some([self.ramp[r][0], self.ramp[g][1], self.ramp[b][2], self.ramp[r][3]]);
        }
        // An effect can follow a mask or resample. Never round its input
        // early, even by one ulp. The bit check rejects NaN and infinities too.
        let codes = [p[0], p[1], p[2]].map(|v| (v * self.levels + 0.5) as u16);
        if !(0..3).all(|i| (codes[i] as f32 * (1.0 / self.levels)).to_bits() == p[i].to_bits() && codes[i] as f32 <= self.levels) {
            return None;
        }
        let [r, g, b] = codes.map(usize::from);
        Some([self.ramp[r][0], self.ramp[g][1], self.ramp[b][2], self.ramp[r][3]])
    }
}

/// As on the canvas, work on each distinct colour once if there is enough repetition.
pub(crate) fn by_colour(run: impl FnOnce(Vec<Px>) -> Vec<Px>, pixels: &mut [Px]) {
    let n = pixels.len();
    if n == 0 {
        return;
    }
    match Colours::of(pixels, n, 0..n) {
        Some(mut colours) => {
            colours.each = run(colours.each);
            colours.spread(pixels, n, 0..n);
        }
        None => pixels.copy_from_slice(&run(pixels.to_vec())),
    }
}

/// An independent run, or the ordinary effects between two such runs.
/// A later run can use a table even when an earlier effect mixes channels.
struct Stage<'a> {
    steps: &'a [FxStep<'a>],
    table: Option<Channels>,
}

impl Stage<'_> {
    fn run(&self, pipe: Pipe, pixels: &mut [Px]) {
        let Some(t) = &self.table else {
            return by_colour(|data| evaluate(pipe, self.steps, data), pixels);
        };
        map_pixels(pixels, |p| t.get(p), |rest| by_colour(|data| evaluate(pipe, self.steps, data), rest));
    }
}

fn map_pixels<P: Copy>(pixels: &mut [P], get: impl Fn(P) -> Option<P>, fallback: impl Fn(&mut [P])) {
    // Opt in at process start until the cost on dense footage is known.
    static RETRY: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("EFFECTCRAFT_POINTWISE_RETRY").is_some_and(|v| v == "1"));
    map_spans(pixels, get, fallback, *RETRY);
}

fn map_spans<P: Copy>(mut pixels: &mut [P], get: impl Fn(P) -> Option<P>, fallback: impl Fn(&mut [P]), retry: bool) {
    const SPAN: usize = 512;
    while !pixels.is_empty() {
        let done = map_prefix(pixels, &get, &|misses| {
            if retry {
                log::trace!(target: "effectcraft_cover", "cpu_grade sparse_repair={}", misses.len());
            }
            fallback(misses);
        });
        pixels = &mut pixels[done..];
        if pixels.is_empty() {
            return;
        }
        // After either bailout, skip at least one span. Keep consecutive
        // dense spans in one fallback so they share a palette and setup.
        // Probes only choose where to restart. map_prefix checks every pixel.
        if !retry {
            return fallback(pixels);
        }
        // An odd stride avoids sampling just one column of a tiled pattern.
        let skip = pixels
            .as_chunks::<SPAN>()
            .0
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, span)| span.iter().step_by(SPAN / 8 - 1).take(8).all(|p| get(*p).is_some()))
            .map_or(pixels.len(), |(i, _)| i * SPAN);
        log::trace!(target: "effectcraft_cover", "cpu_grade fallback={skip} retry={}", pixels.len() - skip);
        fallback(&mut pixels[..skip]);
        pixels = &mut pixels[skip..];
    }
}

/// Return the number of pixels fully evaluated, including sparse repairs.
fn map_prefix<P: Copy>(pixels: &mut [P], get: &impl Fn(P) -> Option<P>, fallback: &impl Fn(&mut [P])) -> usize {
    // Keep sparse antialiased edges off the hot path. If misses are
    // common, switch the rest of the chunk back to the ordinary run.
    if pixels.iter().take(32).all(|p| get(*p).is_none()) {
        return 0;
    }
    let mut at = Vec::new();
    let mut other = Vec::new();
    let mut done = pixels.len();
    for (i, p) in pixels.iter_mut().enumerate() {
        if let Some(q) = get(*p) {
            *p = q;
        } else {
            at.push(i);
            other.push(*p);
            if other.len() >= 256 && other.len() * 4 > i {
                done = i + 1;
                break;
            }
        }
    }
    if !other.is_empty() {
        fallback(&mut other);
        for (i, q) in at.into_iter().zip(other) {
            pixels[i] = q;
        }
    }
    done
}

/// A photo may have millions of distinct colours before a tint and only
/// hundreds afterwards. Sample again before evaluating the expensive tail.
fn reduces(step: &FxStep) -> bool {
    matches!(
        step.spec.id,
        "ec.generate.fill"
            | "ec.color.blackwhite"
            | "ec.color.tint"
            | "ec.color.tritone"
            | "ec.color.cctoner"
            | "ec.stylize.threshold"
            | "ec.stylize.ccthreshold"
            | "ec.stylize.ccthresholdrgb"
            | "ec.stylize.posterize"
    )
}

fn stages<'a>(pipe: Pipe, steps: &'a [FxStep<'a>], pixels: &[Px]) -> Vec<Stage<'a>> {
    let mut stages = Vec::new();
    let mut start = 0;
    // Bound the total ramp storage, including on very deep 16 bpc stacks.
    let mut remaining = 2 * 1024 * 1024 / size_of::<Px>();
    let mut i = 0;
    while i < steps.len() {
        if let Some(levels) = pipe.levels
            && remaining >= levels as usize + 2
            && independent(&steps[i])
        {
            let end = i + steps[i..].iter().take_while(|s| independent(s)).count();
            let alphas = if i == 0 && levels == 255.0 && pixels.len() >= 4096 { Channels::alphas(pixels, |p| (p[3] * 255.0 + 0.5) as u8) } else { Vec::new() };
            if let Some(table) = Channels::new(pipe, &steps[i..end], pixels.len(), &alphas) {
                if start < i {
                    stages.push(Stage { steps: &steps[start..i], table: None });
                }
                remaining -= table.ramp.len() + 1;
                stages.push(Stage { steps: &steps[i..end], table: Some(table) });
                start = end;
            }
            i = end;
        } else {
            i += 1;
        }
    }
    if start < steps.len() {
        stages.push(Stage { steps: &steps[start..], table: None });
    }
    stages
}

fn run_stages(pipe: Pipe, stages: &[Stage], pixels: &mut [Px]) {
    if let [only] = stages {
        return only.run(pipe, pixels);
    }
    by_colour(|data| evaluate_stages(pipe, stages, data), pixels);
}

fn evaluate_stages(pipe: Pipe, stages: &[Stage], mut data: Vec<Px>) -> Vec<Px> {
    for stage in stages {
        if stage.table.is_some() {
            stage.run(pipe, &mut data);
        } else {
            data = evaluate(pipe, stage.steps, data);
        }
    }
    data
}

/// An adjustment band has already tried the palette and owns its buffer.
/// Compile independent subruns even if some other effect or blend prevented
/// a single table for the entire canvas. Avoid copying or re-indexing the band.
pub(crate) fn apply_band(pipe: Pipe, steps: &[FxStep], mut buf: Buf) -> Buf {
    if pipe.levels != Some(255.0) || buf.img.data.len() < 4096 {
        return evaluate_buf(pipe, steps, buf);
    }
    let plan = stages(pipe, steps, &buf.img.data);
    buf.img.data = evaluate_stages(pipe, &plan, buf.img.data);
    buf
}

/// The last spatial kernel may already have emitted just the requested ROI.
/// Estimate read/write traffic for one fused run plus integer-depth rounding.
/// Cropping adds one ROI copy but saves both passes over the discarded pixels.
/// Equal traffic favours fewer passes.
/// Only used for grid-preserving stacks admitted by adjustment_reach.
pub(crate) fn trim_halo(pipe: Pipe, mut buf: Buf, [x, y, right, bottom]: [u32; 4]) -> Buf {
    if right > buf.img.width || bottom > buf.img.height || x >= right || y >= bottom {
        return buf;
    }
    let (w, h) = (right - x, bottom - y);
    let area = u64::from(w) * u64::from(h);
    let full = u64::from(buf.img.width) * u64::from(buf.img.height);
    let passes = if pipe.levels.is_some() { 2 } else { 1 };
    if area < (full - area).saturating_mul(passes) {
        buf.img = buf.img.into_crop(i64::from(x), i64::from(y), w, h);
        buf.offset[0] -= f64::from(x);
        buf.offset[1] -= f64::from(y);
    }
    buf
}

pub(crate) fn apply(pipe: Pipe, steps: &[FxStep], mut buf: Buf) -> Buf {
    let pixels = &mut buf.img.data;
    // At most one extra palette scan. Don't break up a table just to
    // re-index colours already handled in constant time.
    let split = steps.iter().position(reduces).map(|i| i + 1).filter(|&i| steps.len() - i >= 2 && !steps[i..].iter().all(independent)).unwrap_or(steps.len());
    let head = stages(pipe, &steps[..split], pixels);
    let tail = stages(pipe, &steps[split..], pixels);
    // A single non-table effect on high-diversity footage gains nothing
    // from copying every pixel out of and back into the layer. Probe a
    // few small spans, then give the kernel its original allocation.
    if steps.len() == 1
        && matches!(head.as_slice(), [Stage { table: None, .. }])
        && pixels.len() >= 16 * 1024
        // Keep effects with image-sized scratch (e.g. key mattes) in bands.
        && !steps[0].spec.id.starts_with("ec.key.")
        && crate::cache::pointwise_effect(steps[0].spec.id)
        && pixels.chunks_exact(pixels.len() / 4).all(|part| Colours::of(&part[..1024], 1024, 0..1024).is_none())
    {
        return evaluate_buf(pipe, steps, buf);
    }
    pixels.par_chunks_mut(32 * 1024).for_each(|chunk| {
        run_stages(pipe, &head, chunk);
        if !tail.is_empty() {
            run_stages(pipe, &tail, chunk);
        }
    });
    buf
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_effects::{EffectCtx, Params, find};
    use effectcraft_keyframe::Value;
    use effectcraft_project::{BitDepth, Project};

    #[test]
    fn table_recovers_after_dense_edges_and_repairs_unprobed_misses() {
        use std::cell::Cell;

        let mut project = Project::default();
        project.settings.bit_depth = BitDepth::Bpc8;
        let pipe = Pipe::of(&project.settings);
        let spec = find("ec.color.exposure").unwrap();
        let mut params = Params { values: spec.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
        params.values.insert("master/exposure".into(), Value::Scalar(-0.37));
        let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [1.0; 2], seed: 0, adjustment: false, env: Default::default() };
        let steps = [FxStep { spec, ctx }];
        let n = 32 * 1024;
        let table = Channels::new(pipe, &steps, n, &[]).unwrap();
        // The first hit in the third case bypasses the initial 32-pixel
        // test and forces the second bailout during sparse repair.
        for edge in [0..32, 0..256, 1..257, 0..n] {
            let mut pixels: Vec<_> = (0..n).map(|i| effectcraft_raster::expand_u8([i as u8, (i >> 8) as u8, !i as u8, 255])).collect();
            for p in &mut pixels[edge.clone()] {
                p[0] = p[0].next_up();
                assert!(table.get(*p).is_none());
            }
            // A second translucent edge can trip the density limit again
            // after a successful restart. The final isolated misses include
            // values that rounding to the nearest code would hide.
            if edge.start == 1 {
                pixels[1300..1650].fill([0.2, 0.1, 0.35, 0.49]);
            }
            if edge.end < n {
                pixels[n - 3][1] = pixels[n - 3][1].next_up();
                pixels[n - 2] = [0.2, 0.1, 0.35, 0.49];
                pixels[n - 1][2] = -0.0;
            }
            let off_grid = pixels.iter().filter(|p| table.get(**p).is_none()).count();
            let expected = evaluate(pipe, &steps, pixels.clone());
            let calls = Cell::new(0);
            let repaired = Cell::new(0);
            let misses = Cell::new(0);
            map_spans(
                &mut pixels,
                |p| table.get(p),
                |rest| {
                    calls.set(calls.get() + 1);
                    repaired.set(repaired.get() + rest.len());
                    misses.set(misses.get() + rest.iter().filter(|p| table.get(**p).is_none()).count());
                    by_colour(|data| evaluate(pipe, &steps, data), rest);
                },
                true,
            );
            assert!(pixels.iter().zip(expected).all(|(p, q)| p.map(f32::to_bits) == q.map(f32::to_bits)));
            assert_eq!(misses.get(), off_grid);
            if edge.end == n {
                assert_eq!(calls.get(), 1);
            } else {
                assert!(repaired.get() < n / 4);
            }
        }
    }

    #[test]
    fn channel_tables_preserve_coloured_inputs_including_invert_modes() {
        let mut project = Project::default();
        project.settings.bit_depth = BitDepth::Bpc8;
        let pipe = Pipe::of(&project.settings);
        let data: Vec<_> = (0..=255u8).map(|n| effectcraft_raster::expand_u8([n, n.wrapping_mul(31), !n, 255])).collect();
        for spec in effectcraft_effects::registry().iter().filter(|s| crate::cache::pointwise_effect(s.id)) {
            let mut params = Params { values: spec.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
            let channels = match spec.id {
                "ec.channel.invert" => effectcraft_effects::INVERT_ALPHA,
                "ec.stylize.ccthreshold" => 3,
                _ => 0,
            };
            for channel in 0..=channels {
                if channels > 0 {
                    params.values.insert("channel".into(), Value::Enum(channel));
                }
                let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [1.0; 2], seed: 0, adjustment: false, env: Default::default() };
                let steps = [FxStep { spec, ctx }];
                if let Some(table) = Channels::new(pipe, &steps, 8192, &[]) {
                    let want = evaluate(pipe, &steps, data.clone());
                    assert!(data.iter().zip(want).all(|(p, q)| table.get(*p) == Some(q)), "{} channel {channel}", spec.id);
                }
            }
        }
    }

    /// Each menu choice and switch of an effect that runs by colour, one at a time: where a pixel
    /// lies and which others there are makes no difference, and its channel table gives its result.
    #[test]
    fn no_option_of_a_fused_effect_reads_another_pixel_or_channel() {
        let mut project = Project::default();
        project.settings.bit_depth = BitDepth::Bpc8;
        let pipe = Pipe::of(&project.settings);
        // (a prime length, so that any step visits every pixel)
        let n = 251usize;
        let data: Vec<_> = (0..n)
            .map(|i| {
                let a = if i % 5 == 0 { (i % 200 + 30) as u8 } else { 255 };
                let [r, g, b] = [i * 3, i * 31, i * 57].map(|v| (v % (usize::from(a) + 1)) as u8);
                effectcraft_raster::expand_u8([r, g, b, a])
            })
            .collect();
        let at = |i: usize| i * 97 % n;
        for spec in effectcraft_effects::registry() {
            let accept = conditional(spec.id, false);
            if !crate::cache::pointwise_effect(spec.id) && accept.is_none() {
                continue;
            }
            let plain: std::collections::HashMap<_, _> = spec.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect();
            let options = spec.params.iter().flat_map(|p| {
                let choices: Vec<Value> = match &p.default {
                    // (past the last one an effect takes its last or its usual one)
                    Value::Enum(_) => (0..16).map(Value::Enum).collect(),
                    Value::Bool(on) => vec![Value::Bool(!on)],
                    _ => vec![],
                };
                choices.into_iter().map(move |v| Some((p.id.to_string(), v)))
            });
            for option in std::iter::once(None).chain(options) {
                let mut params = Params { values: plain.clone() };
                params.values.extend(option.clone());
                if accept.is_some_and(|accept| !accept(&params)) {
                    continue;
                }
                let ctx = EffectCtx { params: &params, time: 0.0, layer_size: [n as f64, 1.0], seed: 0, adjustment: false, env: Default::default() };
                let steps = [FxStep { spec, ctx }];
                let whole = evaluate(pipe, &steps, data.clone());
                let mixed = evaluate(pipe, &steps, (0..n).map(|i| data[at(i)]).collect());
                assert!((0..n).all(|i| mixed[i] == whole[at(i)]), "{} {option:?}: in another order", spec.id);
                assert!(evaluate(pipe, &steps, data[..40].to_vec()) == whole[..40], "{} {option:?}: without the others", spec.id);
                if let Some(table) = Channels::new(pipe, &steps, 8192, &[]) {
                    let same = data.iter().zip(&whole).filter(|(p, _)| p[3] == 1.0).all(|(p, q)| table.get(*p) == Some(*q));
                    assert!(same, "{} {option:?}: by channel", spec.id);
                }
            }
        }
    }

    #[test]
    fn channel_stack_matches_individual_effects_with_alpha_and_off_grid_inputs() {
        let settings = [
            ("ec.color.exposure", "master/exposure", Value::Scalar(-0.37)),
            ("ec.color.levels", "redGamma", Value::Scalar(1.42)),
            ("ec.color.curves", "alpha", Value::Str("0,0.2 1,0.8".into())),
            ("ec.color.levelsic", "green/greenGamma", Value::Scalar(0.77)),
            ("ec.color.brightnesscontrast", "contrast", Value::Scalar(34.0)),
        ];
        let params: Vec<_> = settings
            .iter()
            .map(|(id, key, value)| {
                let spec = find(id).unwrap();
                let mut params = Params { values: spec.params.iter().map(|p| (p.id.to_string(), p.default.clone())).collect() };
                params.values.insert(key.to_string(), value.clone());
                (spec, params)
            })
            .collect();
        let steps: Vec<_> = params
            .iter()
            .cycle()
            .take(20)
            .map(|(spec, params)| FxStep {
                spec,
                ctx: EffectCtx { params, time: 0.0, layer_size: [1.0; 2], seed: 0, adjustment: false, env: Default::default() },
            })
            .collect();
        for depth in [BitDepth::Bpc8, BitDepth::Bpc16] {
            let mut project = Project::default();
            project.settings.bit_depth = depth;
            let pipe = Pipe::of(&project.settings);
            let table = Channels::new(pipe, &steps, 1 << 20, &[]).unwrap();
            let n = table.levels as usize;
            let code = |i: usize| (i % (n + 1)) as f32 * (1.0 / table.levels);
            let mut data: Vec<_> = (0..=n).map(|i| [code(i), code(i * 19), code(i * 47), 1.0]).collect();
            data.push([0.0; 4]);
            let want = evaluate(pipe, &steps, data.clone());
            assert!(data.iter().zip(want).all(|(p, q)| table.get(*p) == Some(q)));
            assert!(table.get([f32::INFINITY, f32::NAN, -1.0, 1.0]).is_none());
            assert!(table.get([code(7).next_up(), 0.0, 0.0, 1.0]).is_none());
            if depth == BitDepth::Bpc8 {
                // Every valid premultiplied component/alpha pair, with
                // different components so a channel mix-up is visible.
                let alphas: Vec<_> = (1..255u8).collect();
                let partial = Channels::new(pipe, &steps[..5], 1 << 20, &alphas).unwrap();
                let mut pairs: Vec<_> = alphas.into_iter().flat_map(|a| (0..=a).map(move |n| [n, a - n, n / 2, a])).collect();
                let inputs: Vec<_> = pairs.iter().copied().map(effectcraft_raster::expand_u8).collect();
                let expected = evaluate(pipe, &steps[..5], inputs.clone());
                assert!(inputs.iter().zip(&expected).all(|(p, q)| partial.get(*p) == Some(*q)));
                assert!(partial.get(effectcraft_raster::expand_u8([55, 0, 0, 54])).is_none());
                partial.map_bytes(&mut pairs, |_| panic!("valid premultiplied pair missed"));
                assert!(pairs.into_iter().map(effectcraft_raster::expand_u8).eq(expected));

                let mut bytes: Vec<_> = data.iter().copied().map(effectcraft_raster::quantize_px_u8).collect();
                bytes.insert(17, [1, 27, 33, 54]);
                let want = evaluate(pipe, &steps, bytes.iter().copied().map(effectcraft_raster::expand_u8).collect());
                table.map_bytes(&mut bytes, |row| {
                    let got = evaluate(pipe, &steps, row.iter().copied().map(effectcraft_raster::expand_u8).collect());
                    for (p, q) in row.iter_mut().zip(got) {
                        *p = effectcraft_raster::quantize_px_u8(q);
                    }
                });
                assert!(bytes.into_iter().map(effectcraft_raster::expand_u8).eq(want));
                for (width, height) in [(0, 0), (1, 1), (137, 53)] {
                    let mut img = Image::new(width, height);
                    for (i, p) in img.data.iter_mut().enumerate() {
                        *p = match i % 101 {
                            1 => [f32::NAN, f32::INFINITY, -1.0, 1.0],
                            2 => [0.2, 0.1, 0.35, 0.49],
                            3 => [code(7).next_up(), 0.0, 0.0, 1.0],
                            _ => data[i % data.len()],
                        };
                    }
                    let want = evaluate(pipe, &steps, img.data.clone());
                    let got = apply(pipe, &steps, Buf { img, offset: [-3.0, 7.0], scale: 0.5 });
                    assert!(got.img.data == want);
                }
            }
        }
    }
}
