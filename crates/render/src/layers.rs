pub(crate) mod content;
mod stencil;
mod style_crop;
mod unseen;
pub(super) use unseen::PrecompCover;

use std::cell::RefCell;

use effectcraft_raster::Stored;
use effectcraft_raster::warp::{Known, Planned, Warp, WarpSource};
use rayon::iter::IntoParallelIterator;

use super::canvas::{Canvas, PointPixels, Source};
use super::frames::adaptive_samples;
use super::opts::{LayerTiming, Through};
use super::pointwise::Channels;
use super::{
    Arc, BlendMode, Buf, Comp, EvalCtx, Image, IndexedParallelIterator, IntoParallelRefIterator, IntoParallelRefMutIterator, ItemKind, Layer, LayerSource,
    Mat3, MatteKind, ParallelIterator, ParallelSlice, ParallelSliceMut, Quality, Region, Renderer, Sampling, Tick, WarpOpts, cache, color,
    composite_warp_changed, masks, styles, vec2,
};

#[cfg(test)]
std::thread_local! {
    pub(crate) static WINDOW_MATRICES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Bounded path probes shared by ordinary placement and paired effect-domain travel.
const SHUTTER_PROBES: usize = 8;

/// Source raster geometry, kept separate from its pixels so cache lookup does not draw it.
#[derive(Clone, Copy)]
struct SourceWindow {
    size: [u32; 2],
    offset: [f64; 2],
    scale: f64,
}

impl SourceWindow {
    fn of(buf: &Buf) -> Self {
        Self { size: [buf.img.width, buf.img.height], offset: buf.offset, scale: buf.scale }
    }

    // The cache-key probe and the painted shutter must agree on both
    // the fractional origin and the decision to use a single sample.
    fn union(mut windows: impl Iterator<Item = Self> + Clone) -> Option<Self> {
        let scale = windows.clone().next()?.scale;
        let offset = [0, 1].map(|i| windows.clone().map(|b| b.offset[i]).fold(f64::MIN, f64::max));
        let extent = |i: usize| windows.clone().map(|b| offset[i] - b.offset[i] + b.size[i] as f64).fold(0.0, f64::max).ceil();
        let (w, h) = (extent(0), extent(1));
        if windows.any(|b| (b.scale - scale).abs() > 1e-9) || !(w * h).is_finite() || w * h > (1u64 << 26) as f64 {
            return None;
        }
        Some(Self { size: [w as u32, h as u32], offset, scale })
    }
}

/// One CPU box blur, valid only within a single draw of an immutable composition.
/// The same solid item and renderer imply the same dimensions, effective raster
/// scale (including the solid pixel cap), bit depth and colour conversions.
#[derive(PartialEq)]
pub(super) struct SolidBlur {
    item: effectcraft_project::ItemId,
    quality: Quality,
    radius: u64,
    iterations: u64,
    dimensions: u32,
    repeat_edge: bool,
}

/// The last blurred solid drawn: its finished pixels, and their key in the layer cache.
pub(super) type SharedBlur = (SolidBlur, Arc<Buf>, Option<u64>);

/// Blend policy for placing a layer, including optional output-depth quantization.
#[derive(Clone, Copy)]
struct PlacementBlend {
    mode: BlendMode,
    opacity: f32,
    quantize: Option<f32>,
}

/// A motion-blur shutter: the comp's, or for a collapsed precomp's layers the outermost
/// containing comp's (they are drawn into its frames).
#[derive(Clone, Copy)]
struct Shutter {
    /// Shutter angle and phase as fractions of a frame.
    angle: f64,
    phase: f64,
    /// Frame duration (seconds).
    frame: f64,
    /// Samples Per Frame and Adaptive Sample Limit.
    samples: u32,
    limit: u32,
}

impl Shutter {
    /// Seconds from the frame time to sub-sample `i` of `n`, spread over the open shutter.
    fn offset(&self, i: usize, n: usize) -> f64 {
        let f = if n > 1 { i as f64 / (n - 1) as f64 } else { 0.0 };
        (self.phase + self.angle * f) * self.frame
    }
}

/// `files` (a content's) with the files of the buffers made of it that the layer cache kept:
/// `files` itself when they are all its own.
fn with_kept_files(files: Arc<crate::reads::ReadFiles>, kept: &[Arc<crate::reads::ReadFiles>]) -> Arc<crate::reads::ReadFiles> {
    if kept.iter().all(|f| Arc::ptr_eq(f, &files)) {
        return files;
    }
    let mut all = (*files).clone();
    kept.iter().for_each(|f| all.extend(f));
    Arc::new(all)
}

impl<'a> Renderer<'a> {
    /// The layer with its styles: exterior passes and body (cached per pass).
    pub(crate) fn styled(&self, ctx: &EvalCtx, layer: &Layer, mut timing: Option<&mut LayerTiming>) -> Option<StyledLayer> {
        let (content, ckey, files) = self.content_buf_timed(ctx, layer, timing.as_deref_mut())?;
        if !styles::active(ctx, layer) {
            return Some(StyledLayer { passes: vec![], body: content.clone(), content, key: ckey, ckey, plain: true, files });
        }
        let modes = styles::pass_blends(ctx, layer);
        let key = ckey.map(|k| cache::styles_key(ctx, layer, k));
        // (a cached body or pass may have been made of other files than the content: another
        // worker's, or one from disk; the styled layer lists the files of every buffer it holds)
        if let Some((body, body_files)) = self.cached(key) {
            let mut kept_files = vec![body_files];
            let passes: Option<Vec<_>> = modes
                .iter()
                .enumerate()
                .map(|(i, m)| {
                    self.cached(key.map(|k| cache::derive(k, i as u64 + 1))).map(|(b, f)| {
                        kept_files.push(f);
                        (b, *m)
                    })
                })
                .collect();
            if let Some(passes) = passes {
                let files = with_kept_files(files, &kept_files);
                return Some(StyledLayer { passes, body, content, key, ckey, plain: false, files });
            }
        }
        let t0 = web_time::Instant::now();
        let size = ctx.source_size(layer);
        let layer_size = if size.0 == 0 { [ctx.comp.width as f64, ctx.comp.height as f64] } else { [size.0 as f64, size.1 as f64] };
        let st = styles::render(ctx, layer, &content, layer_size);
        if let Some(t) = timing {
            t.cached = false;
            t.effects.push(("layerStyles".into(), t0.elapsed().as_secs_f64() * 1e3));
        }
        // The buffers the cache keeps (another worker's, if it kept them first), made of the
        // content's files; the styled layer then lists the files of every buffer it holds.
        let mut kept_files = vec![];
        let (body, f) = self.keep(key, Arc::new(st.body), &files);
        kept_files.push(f);
        let passes: Vec<_> = st
            .passes
            .into_iter()
            .enumerate()
            .map(|(i, (b, m))| {
                let (b, f) = self.keep(key.map(|k| cache::derive(k, i as u64 + 1)), Arc::new(b), &files);
                kept_files.push(f);
                (b, m)
            })
            .collect();
        let files = with_kept_files(files, &kept_files);
        Some(StyledLayer { passes, body, content, key, ckey, plain: false, files })
    }

    /// The styled layer's buffers in the blending space.
    pub(crate) fn styled_to_blend(&self, st: StyledLayer) -> StyledLayer {
        if self.pipe.to_blend().is_none() {
            return st;
        }
        let body = self.to_blend(st.body, st.key, &st.files);
        let content = if st.plain { body.clone() } else { self.to_blend(st.content, st.ckey, &st.files) };
        let passes =
            st.passes.into_iter().enumerate().map(|(i, (b, m))| (self.to_blend(b, st.key.map(|k| cache::derive(k, i as u64 + 1)), &st.files), m)).collect();
        StyledLayer { passes, body, content, ..st }
    }

    pub(crate) fn sampling(&self, layer: &Layer) -> effectcraft_raster::Sampling {
        if self.quality(layer) == Quality::Draft {
            // Draft quality: no interpolation (nearest neighbour), as After Effects' Draft.
            effectcraft_raster::Sampling::Nearest
        } else if self.opts.draft {
            effectcraft_raster::Sampling::Bilinear
        } else if layer.switches.sampling == Sampling::Bicubic {
            effectcraft_raster::Sampling::Bicubic
        } else {
            effectcraft_raster::Sampling::Bilinear
        }
    }

    /// The region of interest of a top-level 2D frame: (x, y) offset of the output in output
    /// pixels and its size. `None` renders the whole comp (no ROI, or a nested comp).
    pub fn roi_offset(&self) -> Option<(f64, f64, u32, u32)> {
        let r = self.opts.roi.filter(|_| self.top)?;
        let s = self.opts.scale;
        if r[2] <= 0.0 || r[3] <= 0.0 {
            return None;
        }
        Some(((r[0] * s).round(), (r[1] * s).round(), ((r[2] * s).round() as u32).max(1), ((r[3] * s).round() as u32).max(1)))
    }

    /// The region of interest's offset in output pixels for 3D projection (0 without one).
    pub(crate) fn out_offset(&self) -> (f64, f64) {
        self.roi_offset().map_or((0.0, 0.0), |(x, y, _, _)| (x, y))
    }

    /// Scaled comp pixel → output pixel: the region of interest's offset.
    fn out_matrix(&self) -> Mat3 {
        match self.roi_offset() {
            Some((x, y, _, _)) => Mat3::translate(vec2(-x, -y)),
            None => Mat3::IDENTITY,
        }
    }

    /// Buffer pixel → output pixel matrix for the layer at the context time.
    fn window_matrix(&self, ctx: &EvalCtx, layer: &Layer, window: SourceWindow) -> Mat3 {
        #[cfg(test)]
        WINDOW_MATRICES.with(|n| n.set(n.get() + 1));
        let l2c = if ctx.effects_in_comp(layer) { Mat3::IDENTITY } else { self.layer_to_comp(ctx, layer).0 };
        self.place_matrix(self.outer.map_or(l2c, |o| o * l2c), window)
    }

    /// Buffer pixel → output pixel matrix for a layer → (top-level) comp matrix.
    fn place_matrix(&self, l2c: Mat3, window: SourceWindow) -> Mat3 {
        let s = self.opts.scale;
        self.out_matrix()
            * Mat3::scale(vec2(s, s))
            * l2c
            * Mat3::scale(vec2(1.0 / window.scale, 1.0 / window.scale))
            * Mat3::translate(vec2(-window.offset[0], -window.offset[1]))
    }

    /// The collapsed precomp layers this comp is drawn through, outermost first.
    fn links(&self) -> impl Iterator<Item = &Through<'a>> {
        self.through.iter().map_while(Option::as_ref)
    }

    /// The shutter of a layer's motion blur: its comp's, or for a collapsed precomp's layers the
    /// outermost containing comp's.
    fn shutter(&self, ctx: &EvalCtx) -> Shutter {
        let c: &Comp = match self.links().next() {
            Some(l) => l.comp,
            None => ctx.comp,
        };
        Shutter {
            angle: c.shutter_angle / 360.0,
            phase: c.shutter_phase / 360.0,
            frame: c.frame_duration().seconds(),
            samples: c.motion_blur_samples,
            limit: c.motion_blur_adaptive_limit,
        }
    }

    /// Whether a layer moves within the shutter: its own motion blur, or that of a collapsed
    /// precomp layer it is drawn through.
    fn blurred(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        self.mb_on(ctx, layer) || (!self.through_lost && self.links().any(|l| l.blur))
    }

    /// The collapsed precomps' matrix (nested comp → the frame's comp) and the nested comp's time
    /// `dt` seconds into the outermost comp's shutter: each precomp layer moves if it is motion
    /// blurred, and times map down through each one (stretch, time remapping).
    fn outer_at(&self, ctx: &EvalCtx, dt: f64) -> (Option<Mat3>, Tick) {
        let shift = Tick::from_seconds_f64(dt);
        let mut outer: Option<Mat3> = None;
        let mut t: Option<Tick> = None;
        for l in self.links() {
            let at = EvalCtx { comp_id: l.comp_id, comp: l.comp, time: t.unwrap_or(l.time + shift), ..*ctx };
            let (m, _) = if l.blur { at.layer_to_comp(l.layer) } else { EvalCtx { time: l.time, ..at }.layer_to_comp(l.layer) };
            outer = Some(outer.map_or(m, |o| o * m));
            t = Some(at.nested_time(l.layer));
        }
        (outer, t.unwrap_or(ctx.time + shift))
    }

    /// [`Self::window_matrix`] for the motion-blur sub-sample `dt` seconds into the shutter: the
    /// layer moves if it is motion blurred, the collapsed precomps above it if theirs are.
    fn window_matrix_at(&self, ctx: &EvalCtx, layer: &Layer, window: SourceWindow, dt: f64) -> Mat3 {
        if self.through_lost || self.links().next().is_none() {
            return self.window_matrix(&ctx.at(ctx.time + Tick::from_seconds_f64(dt)), layer, window);
        }
        let (outer, t) = self.outer_at(ctx, dt);
        let lctx = if self.mb_on(ctx, layer) { ctx.at(t) } else { *ctx };
        let l2c = if ctx.effects_in_comp(layer) { Mat3::IDENTITY } else { self.layer_to_comp(&lctx, layer).0 };
        self.place_matrix(outer.map_or(l2c, |o| o * l2c), window)
    }

    /// Shape and text content that animates within the shutter (paths, Trim Paths, text
    /// animators…) of a motion-blurred layer: the times its source is drawn at and averaged,
    /// Samples Per Frame of them, as After Effects does for shape layers. `None` when the content
    /// holds still (compared through its cache key, which leaves the transform out).
    pub(crate) fn content_times(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Vec<Tick>> {
        if !matches!(layer.source, LayerSource::Shape | LayerSource::Text) || !self.mb_on(ctx, layer) {
            return None;
        }
        let sh = self.shutter(ctx);
        let independent = self.independent_2d(ctx, layer);
        if sh.angle <= 0.0 || (independent && cache::static_content(layer)) {
            return None;
        }
        let n = if self.opts.draft { 4 } else { (sh.samples as usize).clamp(2, 64) };
        let times: Vec<Tick> = (0..n).map(|i| self.outer_at(ctx, sh.offset(i, n)).1).collect();
        let values = if independent { cache::shutter_values(layer) } else { None };
        let key = |t: Tick| match &values {
            Some(values) => Some(values(&ctx.at(t))),
            None => cache::layer_key(&ctx.at(t), layer, 1.0, false, false),
        };
        // A brief excursion can return before the midpoint. The unblurred
        // fallback draws at frame time, which can be outside the shutter.
        let first = *times.first()?;
        let k0 = key(first)?;
        let moves = times.iter().copied().chain([ctx.time]).any(|t| t != first && key(t) != Some(k0));
        moves.then_some(times)
    }

    /// Placement samples for a shape whose transform is baked before composition-space
    /// effects. Probe returning paths independently of the preferred sample count, then use
    /// the ordinary adaptive range without changing source or mask sampling.
    pub(crate) fn effect_source_times(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Vec<Tick>> {
        self.effect_source_times_with(ctx, layer, None)
    }

    pub(crate) fn effect_source_times_with(&self, ctx: &EvalCtx, layer: &Layer, source: Option<&Buf>) -> Option<Vec<Tick>> {
        if self.paired_effect_source_for(ctx, layer).is_some() {
            return None;
        }
        let content = self.content_times(ctx, layer);
        if !ctx.effects_in_comp(layer) || !self.mb_on(ctx, layer) {
            return content;
        }
        // Content can still animate independently of the baked transform.
        if self.stationary_transform(ctx, layer) {
            return content;
        }
        let sh = self.shutter(ctx);
        if sh.angle <= 0.0 {
            return content;
        }
        let preferred = if self.opts.draft { 4 } else { (sh.samples as usize).clamp(2, 64) };
        let probes = preferred.max(SHUTTER_PROBES);
        let matrix = |i| self.layer_to_comp(&ctx.at(self.outer_at(ctx, sh.offset(i, probes)).1), layer).0.0;
        let first = matrix(0);
        if !(1..probes).any(|i| matrix(i) != first) {
            return content;
        }
        let samples = if self.opts.draft {
            4
        } else {
            let window = match source {
                Some(source) => SourceWindow::of(source),
                None => self.effect_source_window(ctx, layer, content.as_deref())?,
            };
            adaptive_samples(self.window_effect_travel(ctx, layer, window), sh.samples, sh.limit)
        };
        Some((0..samples).map(|i| self.outer_at(ctx, sh.offset(i, samples)).1).collect())
    }

    /// Predict the source's raster geometry without building its pixels. Masks retain this
    /// window; content blur unions the same per-time windows and uses the same fallback limits.
    fn effect_source_window(&self, ctx: &EvalCtx, layer: &Layer, times: Option<&[Tick]>) -> Option<SourceWindow> {
        let at = |ctx: &EvalCtx| {
            let contents = layer.props.sub("contents")?;
            let scale = self.raster_scale(ctx, layer);
            let window = super::shapes::raster_bounds(ctx, layer, contents)
                .map(|bounds| bounds.intersect(kurbo::Rect::new(-20000.0, -20000.0, 20000.0, 20000.0)))
                .and_then(|bounds| super::text::raster_window(bounds, scale, self.raster_clip(ctx, layer)));
            let (width, height, offset) = window.unwrap_or((1, 1, [0.0; 2]));
            Some(SourceWindow { size: [width, height], offset, scale })
        };
        let Some(times) = times else { return at(ctx) };
        let windows: Vec<_> = times.iter().filter_map(|time| at(&ctx.at(*time))).collect();
        windows.first()?;
        SourceWindow::union(windows.iter().copied()).or_else(|| at(ctx))
    }

    /// Whether a comp-space shape effect needs child and collapsed-ancestor motion sampled together.
    /// A single pre-averaged child buffer would otherwise combine unrelated shutter times at placement.
    pub fn paired_effect_motion(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        if self.paired_effect_source.is_some()
            || self.through_lost
            || !ctx.effects_in_comp(layer)
            || !self.mb_on(ctx, layer)
            || !self.links().any(|link| link.blur)
        {
            return false;
        }
        let shutter = self.shutter(ctx);
        if shutter.angle <= 0.0 {
            return false;
        }
        // Preferred endpoints alone can agree after a full excursion. Keep at least the
        // bounded travel probes, while retaining finer preferred-time detection too.
        let samples = (if self.opts.draft { 4 } else { shutter.samples.clamp(2, 64) as usize }).max(SHUTTER_PROBES);
        let (first_outer, first_time) = self.outer_at(ctx, shutter.offset(0, samples));
        let first_child = self.layer_to_comp(&ctx.at(first_time), layer).0;
        let mut child_moves = false;
        let mut outer_moves = false;
        for i in 1..samples {
            let (outer, time) = self.outer_at(ctx, shutter.offset(i, samples));
            child_moves |= self.layer_to_comp(&ctx.at(time), layer).0 != first_child;
            outer_moves |= outer != first_outer;
        }
        child_moves && outer_moves
    }

    /// Streams correlated effect/placement samples, keeping only one masked source and one result at a time.
    /// Source/content and mask blur retain their original policy; only the baked transform and outer placement
    /// advance together. The caller averages complete layer composites, including their blend and opacity.
    pub fn sample_paired_effect_motion(
        &self,
        ctx: &EvalCtx,
        layer: &Layer,
        mut draw: impl FnMut(&Renderer<'_>, &EvalCtx<'_>, f32) -> Option<()>,
    ) -> Option<()> {
        let source = self.masked_source(ctx, layer)?;
        let shutter = self.shutter(ctx);
        let samples = if self.opts.draft { 4 } else { adaptive_samples(self.paired_effect_travel(ctx, layer, &source), shutter.samples, shutter.limit) };
        for i in 0..samples {
            if self.abandoned() {
                break;
            }
            let (outer, time) = self.outer_at(ctx, shutter.offset(i, samples));
            let sample = Renderer {
                outer,
                through: [None; super::opts::MAX_THROUGH],
                through_lost: false,
                // These pixels also depend on the original masked source's context. Do not store them under
                // an ordinary instantaneous-layer key or replace the unchanged renderer's cached buffers.
                cache: None,
                paired_effect_source: Some((ctx.comp_id, layer.id.0, time, &source)),
                ..*self
            };
            draw(&sample, &ctx.at(time), 1.0 / samples as f32)?;
        }
        Some(())
    }

    /// A processed-layer cache key that also covers content motion blur (the averaged source
    /// depends on the content at every sub-sample).
    pub(crate) fn content_key(&self, ctx: &EvalCtx, layer: &Layer, key: Option<u64>) -> Option<u64> {
        let k = self.mask_gate_key(ctx, layer, key)?;
        // A later style or different placement policy can need the entire
        // logical rectangle even when the effect parameters are unchanged.
        let k = if self.compact_paint(ctx, layer) { cache::derive(k, 0x7061_696e_745f_7631) } else { k };
        // A layer that reads other layers through its effects' layer parameters gets them drawn
        // by this renderer: the switches it passes down (Switches Affect Nested Comps, what the
        // comps above pass down, motion blur on) change those pixels, not just the layers' own.
        let k = if cache::reads_layers(ctx, layer) { cache::derive(k, self.nested_look()) } else { k };
        let Some(times) = self.effect_source_times(ctx, layer) else { return Some(k) };
        if self.independent_2d(ctx, layer)
            && let Some(values) = cache::shutter_values(layer)
        {
            return Some(times.iter().fold(cache::derive(k, 0x6d62_7673), |d, t| cache::derive(d, values(&ctx.at(*t)))));
        }
        times.iter().try_fold(cache::derive(k, 0x6d62_6c72), |d, t| Some(cache::derive(d, cache::layer_key(&ctx.at(*t), layer, 1.0, false, false)?)))
    }

    /// Whether a layer is motion blurred: the render options, the comp's Enable Motion Blur
    /// switch in effect ([`Self::comp_motion_blur`]: a nested comp follows the comp it is
    /// rendered in when switches affect nested comps) and the layer's own switch. Layer motion,
    /// mask motion blur, effects that read the shutter and 3D all ask this.
    pub(crate) fn mb_on(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        self.opts.motion_blur && self.comp_motion_blur(ctx) && layer.switches.motion_blur
    }

    /// What a layer's mask motion blur may do in this render (see [`masks::MaskBlur`]): gated
    /// like [`Self::mb_on`] by the render options and the comp's switch in effect.
    pub(crate) fn mask_blur(&self, ctx: &EvalCtx, layer: &Layer) -> masks::MaskBlur {
        masks::MaskBlur {
            allowed: self.opts.motion_blur && self.comp_motion_blur(ctx),
            layer: layer.switches.motion_blur,
            samples: if self.opts.draft { 4 } else { ctx.comp.motion_blur_samples as usize },
        }
    }

    /// A cache key of a masked layer's buffer, told apart when mask motion blur can't run at all
    /// in this render ([`Self::mask_blur`]'s gate: the render options, the comp's switch in
    /// effect, which for a nested comp is not its own).
    /// The key has the layer's own motion blur state, but a mask set to On blurs without it.
    pub(crate) fn mask_gate_key(&self, ctx: &EvalCtx, layer: &Layer, key: Option<u64>) -> Option<u64> {
        // Queue jobs share this cache but may override Proxy Use differently. The item's
        // proxy switch alone does not describe the source a renderer actually reads.
        let k = key?;
        // The viewer can run effects on a GPU even on CPU-composited frames.
        // Its old layer buffers do not attest which device made them.
        let k = if self.software_preview { cache::derive(k, 0x7072_6576_6370_7501) } else { k };
        let k = match self.opts.proxy {
            effectcraft_project::render_queue::ProxyUse::CurrentSettings => k,
            effectcraft_project::render_queue::ProxyUse::UseAll => cache::derive(k, 0x7072_6f78_7901),
            effectcraft_project::render_queue::ProxyUse::UseCompOnly => cache::derive(k, 0x7072_6f78_7902),
            effectcraft_project::render_queue::ProxyUse::UseNone => cache::derive(k, 0x7072_6f78_7903),
        };
        let masked = layer.masks().is_some_and(|m| !m.children.is_empty());
        Some(if masked && !self.mask_blur(ctx, layer).allowed { cache::derive(k, 0x6d62_6f66) } else { k })
    }

    /// No inherited motion or instance-specific values outside this layer's properties.
    pub(super) fn independent_2d(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        !layer.is_3d()
            && layer.parent.is_none()
            && layer.auto_orient == effectcraft_project::AutoOrient::Off
            && self.outer.is_none()
            && !self.through_lost
            && self.links().next().is_none()
            && ctx.property_overrides.is_empty()
            && ctx.media_overrides.is_empty()
    }

    /// A single placement is guaranteed without probing the shutter. Source
    /// animation and mask blur still run independently of this decision.
    pub fn single_placement(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        !self.blurred(ctx, layer) || self.stationary_transform(ctx, layer)
    }

    /// Only placement is constant. Source animation and mask blur sample independently.
    fn stationary_transform(&self, ctx: &EvalCtx, layer: &Layer) -> bool {
        self.independent_2d(ctx, layer) && layer.transform().is_some_and(|tr| !tr.any_animated())
    }

    /// Motion-blur sub-samples for a layer buffer (1 = no motion blur). As in After Effects, a 2D
    /// layer gets about one sample per output pixel its corners travel during the shutter,
    /// at least Samples Per Frame and at most the comp's Adaptive Sample Limit; a layer that
    /// does not move within the shutter is drawn once.
    fn mb_samples(&self, ctx: &EvalCtx, layer: &Layer, window: SourceWindow) -> usize {
        if self.paired_effect_source_for(ctx, layer).is_some() || self.single_placement(ctx, layer) {
            return 1;
        }
        // The temporal grid belongs to the original layer. A transparent
        // margin still moves when the layer rotates or scales. Drawing uses
        // the real (possibly trimmed) buffer and its own offset afterwards.
        let travel_window = self.untrimmed_shutter_window(ctx, layer, window).unwrap_or(window);
        let travel = self.window_shutter_travel(ctx, layer, travel_window);
        if travel < 1e-3 {
            return 1;
        }
        if self.opts.draft {
            return 4;
        }
        let sh = self.shutter(ctx);
        adaptive_samples(travel, sh.samples, sh.limit)
    }

    /// Recover the nominal placement extent for plain precomps and solids,
    /// including masks and CPU blur stacks. Damage planning may only have the
    /// original comp size, so it must choose the same times as a cached crop.
    fn untrimmed_shutter_window(&self, ctx: &EvalCtx, layer: &Layer, actual: SourceWindow) -> Option<SourceWindow> {
        if layer.switches.adjustment || layer.is_3d() || layer.layer_styles().is_some() || self.active_accel().is_some() {
            return None;
        }
        let scale = actual.scale;
        let (width, height) = match layer.source {
            LayerSource::Comp { item } if self.proxy_for(item).is_none() => {
                let c = self.project.comp(item)?;
                crate::frame_size(c.width, c.height, scale)
            }
            // An unmasked solid has no transparent margin before its effects.
            LayerSource::Solid { item } if layer.masks().is_some_and(|m| !m.children.is_empty()) => {
                let ItemKind::Solid(solid) = &self.project.item(item)?.kind else { return None };
                let (_, w, h) = super::pipeline::solid_size(solid.width, solid.height, self.opts.scale);
                (w, h)
            }
            _ => return None,
        };
        let mut full = SourceWindow { size: [width, height], offset: [0.0; 2], scale };
        for g in layer.effects().filter(|_| layer.switches.effects).into_iter().flat_map(|fx| fx.groups()).filter(|g| g.enabled) {
            let effectcraft_project::GroupKind::Effect { effect } = &g.kind else { return None };
            // Pointwise colour effects and Fill grow nothing beyond the picture, so a
            // stack trimmed for them (rect-culling) keeps the original extent. Their
            // parameters are not asked for: an expression is not evaluated twice.
            if matches!(effect.as_str(), "ec.generate.fill" | "ec.color.curves" | "ec.color.levels" | "ec.color.levelsic" | "ec.color.exposure") {
                continue;
            }
            if !matches!(effect.as_str(), "ec.blur.gaussian" | "ec.blur.fastbox") || g.any_prop(&mut |p| p.has_expression()) {
                return None;
            }
            let params = effectcraft_effects::flatten_params(g, &mut |p| ctx.value(layer, p));
            let pad = effectcraft_effects::blur_padding(effect, &params, scale, full.size)?;
            full.size = full.size.map(|v| v.saturating_add(pad.saturating_mul(2)));
            full.offset = full.offset.map(|v| v + f64::from(pad));
        }
        // Do not shrink a larger actual buffer (e.g. a different padding budget).
        let contains = (0..2).all(|i| {
            let start = full.offset[i] - actual.offset[i];
            start >= 0.0 && start + f64::from(actual.size[i]) <= f64::from(full.size[i])
        });
        contains.then_some(full)
    }

    /// The paired source can cross a composition-space effect field even when child and ancestor transforms
    /// cancel in the final image. Count that traversal too, at the output scale and at each probed ancestor scale.
    /// Keeping ancestor-only travel also preserves the density of the previous placement sampler.
    /// The same field traversal sizes unpaired sampling when only the child moves.
    fn paired_effect_travel(&self, ctx: &EvalCtx, layer: &Layer, buf: &Buf) -> f64 {
        self.window_effect_travel(ctx, layer, SourceWindow::of(buf))
    }

    fn window_effect_travel(&self, ctx: &EvalCtx, layer: &Layer, window: SourceWindow) -> f64 {
        let shutter = self.shutter(ctx);
        let placements: [(Mat3, Mat3); SHUTTER_PROBES] = std::array::from_fn(|i| {
            let (outer, time) = self.outer_at(ctx, shutter.offset(i, SHUTTER_PROBES));
            (outer.unwrap_or(Mat3::IDENTITY), self.layer_to_comp(&ctx.at(time), layer).0)
        });
        let mut travel = self.window_shutter_travel(ctx, layer, window);
        travel = travel.max(Self::corner_travel(window, |i| self.place_matrix(placements[i].1, window)));
        travel = travel.max(Self::corner_travel(window, |i| self.place_matrix(placements[i].0 * placements[i].1, window)));
        // A changing ancestor scale must not hide the child's field traversal behind a smaller center-time scale.
        // The matrices were evaluated once above; these additional bounded probes only apply stored transforms.
        for (outer, _) in &placements {
            travel = travel.max(Self::corner_travel(window, |i| self.place_matrix(*outer * placements[i].1, window)));
        }
        travel
    }

    /// Largest distance (output pixels) a corner of the layer buffer moves during the shutter,
    /// measured along the path at a few points.
    fn window_shutter_travel(&self, ctx: &EvalCtx, layer: &Layer, window: SourceWindow) -> f64 {
        let shutter = self.shutter(ctx);
        Self::corner_travel(window, |i| self.window_matrix_at(ctx, layer, window, shutter.offset(i, SHUTTER_PROBES)))
    }

    fn corner_travel(window: SourceWindow, mut matrix: impl FnMut(usize) -> Mat3) -> f64 {
        let (w, h) = (window.size[0] as f64, window.size[1] as f64);
        let corners = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h), (w * 0.5, h * 0.5)];
        let mut points = |i| {
            let m = matrix(i);
            corners.map(|(x, y)| m.apply(vec2(x, y)))
        };
        let mut prev = points(0);
        let mut travel = corners.map(|_| 0.0_f64);
        for i in 1..SHUTTER_PROBES {
            let pts = points(i);
            for (k, (a, b)) in prev.iter().zip(&pts).enumerate() {
                travel[k] += (b.x - a.x).hypot(b.y - a.y);
            }
            prev = pts;
        }
        travel.into_iter().fold(0.0, f64::max)
    }

    /// Canvas pixels that compositing `buf` for `layer` at `pl` can change: the transformed
    /// buffer's bounds plus the resampling footprint, at every motion-blur sub-sample.
    /// Stencil/silhouette modes and perspective fall back to the whole canvas.
    ///
    /// A quantised buffer placed pixel-exactly (integer translation, Normal, 100%) over a blank
    /// canvas leaves exactly its own (quantised) pixels: nothing to re-quantise.
    fn footprint(&self, ctx: &EvalCtx, layer: &Layer, (buf, pl): (&Buf, &Placement), opacity: f32, blank: bool, size: (u32, u32)) -> Region {
        if layer.blend_mode.is_stencil() || pl.matrices.iter().any(|m| !m.is_affine()) {
            return Region::Full;
        }
        if blank
            && let [m] = pl.matrices.as_slice()
            && layer.blend_mode == BlendMode::Normal
            && opacity == 1.0
            && !layer.track_matte.is_some_and(|tm| tm.layer != layer.id && ctx.comp.layer(tm.layer).is_some())
            && !layer.preserve_transparency
            && self.pipe.to_blend().is_none()
            && whole_pixel_shift(m)
        {
            return Region::Empty;
        }
        checked_landing(pl, buf, size).map_or(Region::Full, Region::Rect)
    }

    /// How a processed layer buffer lands in the output: one buffer → output matrix, or one per
    /// motion-blur sub-sample (averaged), with the layer's sampling filter and dissolve seed.
    pub fn placement(&self, ctx: &EvalCtx, layer: &Layer, buf: &Buf) -> Placement {
        self.window_placement(ctx, layer, SourceWindow::of(buf))
    }

    /// The same placement as drawing a plain solid, without allocating its
    /// pixel buffer. This describes placement only, including every adaptive
    /// shutter sample. Opacity, matte input and compositing remain separate.
    pub fn plain_solid_placement(&self, ctx: &EvalCtx, layer: &Layer) -> Option<Placement> {
        if !self.independent_2d(ctx, layer)
            || layer.switches.adjustment
            || layer.layer_styles().is_some()
            || !layer.masks()?.children.is_empty()
            || !layer.effects()?.children.is_empty()
        {
            return None;
        }
        let grid = self.solid_grid(layer)?;
        let window = SourceWindow { size: [grid.width, grid.height], offset: [0.0; 2], scale: grid.scale };
        Some(self.window_placement(ctx, layer, window))
    }

    /// Placement and source dimensions for a white adjustment matte with
    /// no coverage inputs besides its geometry. The caller must separately
    /// prove the effect stack's input reach before cropping the backdrop.
    pub fn white_adjustment_placement(&self, ctx: &EvalCtx, layer: &Layer) -> Option<(Placement, (u32, u32))> {
        if !layer.switches.adjustment
            || layer.blend_mode != BlendMode::Normal
            || !self.independent_2d(ctx, layer)
            || layer.track_matte.is_some()
            || layer.preserve_transparency
            || !layer.masks()?.children.is_empty()
            || layer.layer_styles().is_some()
            || !self.single_placement(ctx, layer)
            || layer.props.any_prop(&mut |p| p.has_expression())
        {
            return None;
        }
        let grid = self.solid_grid(layer)?;
        let window = SourceWindow { size: [grid.width, grid.height], offset: [0.0; 2], scale: grid.scale };
        Some((self.window_placement(ctx, layer, window), (grid.width, grid.height)))
    }

    fn window_placement(&self, ctx: &EvalCtx, layer: &Layer, window: SourceWindow) -> Placement {
        self.placement_at(ctx, layer, window, self.mb_samples(ctx, layer, window))
    }

    /// Where each buffer of a styled layer lands, all at the same motion-blur sub-samples, so
    /// the whole stack can be composited one sub-sample at a time.
    pub fn styled_placement(&self, ctx: &EvalCtx, layer: &Layer, st: &StyledLayer) -> StyledPlacement {
        let bufs = std::iter::once(&st.content).chain(st.passes.iter().map(|(b, _)| b)).chain(std::iter::once(&st.body));
        let samples = bufs.map(|b| self.mb_samples(ctx, layer, SourceWindow::of(b))).max().unwrap_or(1);
        let at = |b: &Buf| self.placement_at(ctx, layer, SourceWindow::of(b), samples);
        StyledPlacement { content: at(&st.content), passes: st.passes.iter().map(|(b, _)| at(b)).collect(), body: at(&st.body), samples }
    }

    fn placement_at(&self, ctx: &EvalCtx, layer: &Layer, window: SourceWindow, samples: usize) -> Placement {
        let (sampling, seed) = (self.sampling(layer), layer.id.0 as u32);
        let matrices = self.placement_matrices(ctx, layer, window, samples).collect();
        Placement { matrices, sampling, seed }
    }

    fn placement_matrices<'b>(&'b self, ctx: &'b EvalCtx, layer: &'b Layer, window: SourceWindow, samples: usize) -> impl Iterator<Item = Mat3> + 'b {
        let shutter = (samples > 1).then(|| self.shutter(ctx));
        (0..samples.max(1)).map(move |i| {
            if let Some(shutter) = shutter {
                self.window_matrix_at(ctx, layer, window, shutter.offset(i, samples))
            } else {
                self.window_matrix(ctx, layer, window)
            }
        })
    }

    /// Compare the placement of an unprocessed 2D solid at two times without drawing its pixels.
    /// This proves geometry only. The caller must separately prove visibility, opacity, source
    /// and matte equality and exclude masks, styles, effects, proxies and expressions.
    pub fn same_solid_placement(&self, ctx: &EvalCtx, layer: &Layer, other: Tick) -> bool {
        let LayerSource::Solid { item } = layer.source else { return false };
        let Some(ItemKind::Solid(solid)) = self.project.item(item).map(|i| &i.kind) else { return false };
        if !self.independent_2d(ctx, layer) {
            return false;
        }
        let (scale, w, h) = super::pipeline::solid_size(solid.width, solid.height, self.opts.scale);
        let window = SourceWindow { size: [w, h], offset: [0.0; 2], scale };
        let other = ctx.at(other);
        let samples = self.mb_samples(ctx, layer, window);
        if samples == 0 || samples != self.mb_samples(&other, layer, window) {
            return false;
        }
        let first = self.placement_matrices(ctx, layer, window, samples);
        let second = self.placement_matrices(&other, layer, window, samples);
        first.zip(second).all(|(a, b)| a.0.iter().flatten().zip(b.0.iter().flatten()).all(|(x, y)| x.is_finite() && x.to_bits() == y.to_bits()))
    }

    /// Draw a processed layer into `target` (transform, motion blur) with `mode`/`opacity`.
    pub(crate) fn place(&self, ctx: &EvalCtx, layer: &Layer, buf: &Buf, target: &mut Image, mode: BlendMode, opacity: f32) {
        self.place_changed(&self.placement(ctx, layer, buf), buf, target, PlacementBlend { mode, opacity, quantize: None });
    }

    /// [`Self::place`], returning the target pixels it changed when the warp tracked them (then
    /// also quantised to `quantize` levels; see [`composite_warp_changed`]).
    fn place_changed(&self, pl: &Placement, buf: &Buf, target: &mut Image, blend: PlacementBlend) -> Option<[u32; 4]> {
        let PlacementBlend { mode, opacity, quantize } = blend;
        let opts = WarpOpts { sampling: pl.sampling, opacity, mode, seed: pl.seed, clip: self.clip.map(|c| c.to_rect()) };
        if let [m] = pl.matrices.as_slice() {
            return composite_warp_changed(target, &buf.img, m, &opts, quantize);
        }
        // Sub-samples sum straight into one buffer (each warp is row-parallel).
        let mut source = WarpSource::new(&buf.img);
        if let Some(drawn) = source.blend_shutter_changed(target, &pl.matrices, &opts, quantize) {
            return Some(drawn);
        }
        // Like the whole shutter below, average all samples before applying opacity,
        // blend mode and the caller's eventual quantisation.
        let sum = WarpOpts { sampling: pl.sampling, clip: opts.clip, ..Default::default() };
        if !mode.is_stencil()
            && let Some((acc, x, y)) = source.isolated((target.width, target.height), &pl.matrices, &sum)
        {
            target.blend_from_at(&acc, x, y, mode, opacity, pl.seed);
            return None;
        }
        let mut acc = Image::new(target.width, target.height);
        let k = 1.0 / pl.matrices.len() as f32;
        for m in &pl.matrices {
            if self.abandoned() {
                return None;
            }
            source.accumulate(&mut acc, m, opts.sampling, k);
        }
        target.blend_from(&acc, mode, opacity, pl.seed);
        None
    }

    /// Cheap identity for the mixed-radii case: item plus resolved radius.
    /// A mismatch against the retained buffer skips full validation (and
    /// seeding) for this layer, bounding the overhead when radii vary and
    /// reuse can never hit; the next layer seeds afresh.
    fn blur_fingerprint(&self, ctx: &EvalCtx, layer: &Layer) -> Option<(effectcraft_project::ItemId, u64)> {
        use effectcraft_keyframe::Value;
        use effectcraft_project::Node;

        let LayerSource::Solid { item } = layer.source else { return None };
        // Expression layers are rejected by `solid_blur`; don't evaluate them here either.
        if cache::has_expression(&layer.props) {
            return None;
        }
        let [Node::Group(g)] = layer.effects()?.children.as_slice() else { return None };
        let Value::Scalar(radius) = ctx.value(layer, g.get("radius")?) else { return None };
        Some((item, radius.to_bits()))
    }

    fn solid_blur(&self, ctx: &EvalCtx, layer: &Layer) -> Option<SolidBlur> {
        use effectcraft_keyframe::Value;
        use effectcraft_project::{GroupKind, Node};

        let LayerSource::Solid { item } = layer.source else { return None };
        // A layer with an expression is never shared, so reject it before evaluating anything.
        if cache::has_expression(&layer.props) {
            return None;
        }
        if layer.switches.adjustment
            || !layer.switches.effects
            || layer.switches.collapse
            || layer.track_matte.is_some()
            || layer.preserve_transparency
            || self.active_accel().is_some()
            || self.profile.is_some()
            || self.footage.called_off()
        {
            return None;
        }
        let [Node::Group(g)] = layer.effects()?.children.as_slice() else { return None };
        if !matches!(&g.kind, GroupKind::Effect { effect } if effect == "ec.blur.fastbox")
            || !g.enabled
            || g.children.len() != 4
            || !self.independent_2d(ctx, layer)
            || layer.layer_styles().is_some()
            || layer.masks().is_some_and(|m| !m.children.is_empty())
        {
            return None;
        }
        // Accept only the complete, flat built-in schema. Resolve keys at this
        // layer's time before comparing, including the fractional radius.
        let value = |name| g.get(name).map(|p| ctx.value(layer, p));
        let Value::Scalar(radius) = value("radius")? else { return None };
        let Value::Scalar(iterations) = value("iterations")? else { return None };
        let Value::Enum(dimensions) = value("dimensions")? else { return None };
        let Value::Bool(repeat_edge) = value("repeatEdge")? else { return None };
        Some(SolidBlur { item, quality: self.quality(layer), radius: radius.to_bits(), iterations: iterations.to_bits(), dimensions, repeat_edge })
    }

    /// A translated solid has no filter footprint outside the source pixels
    /// under the clip. Do not populate a whole-layer cache entry with a piece.
    fn draw_clipped_solid(&self, ctx: &EvalCtx, layer: &Layer, canvas: &mut Canvas, opacity: f32, blank: bool) -> Option<Region> {
        let r = self.clip?;
        if self.job.is_none()
            || self.depth != 0
            || self.profile.is_some()
            || self.opts.backend != crate::Backend::Cpu
            || self.whole_raster
            || !self.top
            || !r.within(canvas.width, canvas.height)
            || !matches!(layer.source, LayerSource::Solid { .. })
            || layer.blend_mode != BlendMode::Normal
            || layer.track_matte.is_some()
            || layer.preserve_transparency
            || layer.switches.collapse
            || layer.layer_styles().is_some()
            || layer.masks().is_some_and(|m| !m.children.is_empty())
            || layer.effects().is_some_and(|fx| !fx.children.is_empty())
            || !self.independent_2d(ctx, layer)
            || self.blurred(ctx, layer)
            || cache::has_expression(&layer.props)
            || self.pipe.to_blend().is_some()
        {
            return None;
        }
        let grid = self.solid_grid(layer)?;
        let area = u64::from(r.x1 - r.x0) * u64::from(r.y1 - r.y0);
        if area > u64::from(grid.width) * u64::from(grid.height) / 16 {
            return None;
        }
        let window = SourceWindow { size: [grid.width, grid.height], offset: [0.0; 2], scale: grid.scale };
        let m = self.window_matrix(ctx, layer, window);
        if !whole_pixel_shift(&m) || m.0[2] != [0.0, 0.0, 1.0] || !m.0[0][2].is_finite() || !m.0[1][2].is_finite() {
            return None;
        }
        // The whole-shift raster path samples by direct indexing, including
        // at the first and last visible pixels. Fractional placement must
        // retain the original neighbour samples and takes the ordinary path.
        let axis = |lo, hi, shift: f64, extent: u32| {
            let at = |v: u32| (f64::from(v) - shift).clamp(0.0, f64::from(extent)) as u32;
            (at(lo), at(hi))
        };
        let (x0, x1) = axis(r.x0, r.x1, m.0[0][2], grid.width);
        let (y0, y1) = axis(r.y0, r.y1, m.0[1][2], grid.height);
        if x0 == x1 || y0 == y1 {
            return Some(Region::Empty);
        }
        let img = Image::filled(x1 - x0, y1 - y0, grid.pixel);
        let buf = Arc::new(Buf { img, offset: [-f64::from(x0), -f64::from(y0)], scale: grid.scale });
        Some(self.draw_plain(ctx, layer, (&buf, None), canvas, opacity, blank))
    }

    fn draw_plain(&self, ctx: &EvalCtx, layer: &Layer, (buf, key): (&Arc<Buf>, Option<u64>), canvas: &mut Canvas, opacity: f32, blank: bool) -> Region {
        // Worked out once, for the bounds and the warp: with motion blur it evaluates the layer's
        // transform, its expressions and its parents' at every probe and sub-sample.
        let pl = self.placement(ctx, layer, buf);
        // Pixels the warp tracks are quantised as it blends them (nothing left to do); the
        // footprint is still needed when it doesn't, or when no pixel needs quantising.
        let footprint = self.footprint(ctx, layer, (buf, &pl), opacity, blank, (canvas.width, canvas.height));
        let quantize = if footprint == Region::Empty { None } else { self.pipe.levels };
        let matte = self.track_matte(ctx, layer);
        if matte.is_some() || layer.preserve_transparency {
            let canvas = canvas.image();
            let size = (canvas.width, canvas.height);
            // The transparent exterior participates in the blend even
            // when both isolated pictures fit in small windows.
            if layer.blend_mode.is_stencil()
                && opacity.is_finite()
                && let Some((image, x, y)) = self.isolated_crop(size, &pl, buf, 1.0, None)
            {
                let provider = matte.map(|(m, kind)| {
                    let (image, x, y) = self.matte_landing(ctx, m, size);
                    (Coverage::placed(image, x, y), kind)
                });
                return stencil::blend(canvas, Coverage::placed(image, x, y), provider, layer.blend_mode, opacity, layer.preserve_transparency);
            }
            // Zero times a nonfinite alpha can change even untouched pixels.
            let finite = !layer.preserve_transparency || canvas.data.par_iter().all(|p| p[3].is_finite());
            // (a stencil's transparent pixels act on the canvas too)
            #[cfg(test)]
            let finite = finite && !self.full_canvas_reference;
            if finite && !layer.blend_mode.is_stencil() {
                let crop = match matte {
                    Some(matte) => Some(self.matte_crop(ctx, matte, &pl, buf, size)),
                    None => self.isolated_crop(size, &pl, buf, 1.0, None),
                };
                if let Some((iso, x, y)) = crop {
                    return self.blend_matted_crop(layer, (iso, x, y), canvas, opacity);
                }
            }
            let mut iso = Image::new(canvas.width, canvas.height);
            self.place_changed(&pl, buf, &mut iso, PlacementBlend { mode: BlendMode::Normal, opacity: 1.0, quantize: None });
            self.composite_iso(ctx, layer, iso, canvas, opacity);
            return footprint;
        }
        let blend = PlacementBlend { mode: layer.blend_mode, opacity, quantize };
        // (a profile times each layer's drawing)
        if self.profile.is_none()
            && let Some(warp) = self.later((buf, key), canvas, &pl, blend, footprint)
        {
            if let Some(warp) = warp {
                canvas.draw(*warp);
            }
            return Region::Empty;
        }
        // Keep a fixed export crop compact even when a moving stencil
        // settles. A single pose uses the ordinary warp's sampling order.
        let size = (canvas.width, canvas.height);
        if (pl.matrices.len() > 1 || layer.blend_mode.is_stencil())
            && let Some((rect, dst)) = canvas.window_image(self.clip)
        {
            let opts = WarpOpts { sampling: pl.sampling, opacity, mode: layer.blend_mode, seed: pl.seed, clip: Some(rect.to_rect()) };
            let mut source = WarpSource::new(&buf.img);
            let origin = (rect.x0, rect.y0);
            if let [m] = pl.matrices.as_slice() {
                if source.stencil_at(dst, size, origin, m, &opts) {
                    if let Some(levels) = quantize {
                        crate::color::quantize(dst, levels);
                    }
                    return Region::Empty;
                }
            } else if source.blend_shutter_at(dst, size, origin, &pl.matrices, &opts, quantize).is_some() {
                // The final row blend already rounded integer destinations.
                return Region::Empty;
            }
        }
        match self.place_changed(&pl, buf, canvas.image(), blend) {
            Some(_) if quantize.is_some() => Region::Empty,
            drawn => narrow(footprint, drawn),
        }
    }

    /// [`Self::draw_layer_reusing`] on an image, on its own.
    pub(crate) fn draw_layer(&self, ctx: &EvalCtx, layer: &Layer, image: &mut Image, blank: bool) -> Region {
        let mut canvas = Canvas::of(std::mem::replace(image, Image::new(0, 0)));
        let changed = self.draw_layer_reusing(ctx, layer, &mut canvas, blank, &mut None);
        *image = canvas.finish();
        changed
    }

    /// Draw a 2D layer on `canvas`; returns the region it may have changed that is left to
    /// re-quantise.
    pub(super) fn draw_layer_reusing(&self, ctx: &EvalCtx, layer: &Layer, canvas: &mut Canvas, blank: bool, previous: &mut Option<SharedBlur>) -> Region {
        let blur = match previous.as_ref() {
            Some((key, ..)) if self.blur_fingerprint(ctx, layer) != Some((key.item, key.radius)) => None,
            _ => self.solid_blur(ctx, layer),
        };
        let shared = previous.take().filter(|(key, ..)| Some(key) == blur.as_ref());
        let opacity = ctx.opacity(layer) as f32 * self.opacity_mul;
        if self.quality(layer) == Quality::Wireframe && !layer.switches.adjustment {
            self.draw_wireframe(ctx, layer, canvas.image());
            return Region::Full;
        }
        if opacity <= 0.0 && !layer.switches.adjustment {
            log::trace!(target: "effectcraft_cover", "cpu_skip job={:?} comp={} tick={} reason=opacity", self.job, ctx.comp_id.0, ctx.time.0);
            return Region::Empty;
        }
        if layer.switches.adjustment {
            return self.draw_adjustment(ctx, layer, canvas, opacity);
        }
        if self.out_of_sight(ctx, layer, (canvas.width, canvas.height)) {
            log::trace!(target: "effectcraft_cover", "cpu_skip job={:?} comp={} tick={} reason=outside", self.job, ctx.comp_id.0, ctx.time.0);
            return Region::Empty;
        }
        if self.paired_effect_motion(ctx, layer) {
            let canvas = canvas.image();
            // The original canvas remains the immutable backdrop until every
            // sample succeeds. Initialize the scratch image on its first use.
            let mut accumulated = Image::new(canvas.width, canvas.height);
            let mut sample_canvas = Image { width: canvas.width, height: canvas.height, data: Vec::new() };
            let sampled = self.sample_paired_effect_motion(ctx, layer, |sample, at, weight| {
                sample_canvas.data.clone_from(&canvas.data);
                sample.draw_layer(at, layer, &mut sample_canvas, blank);
                accumulated.data.par_iter_mut().zip(&sample_canvas.data).with_min_len(4096).for_each(|(dst, src)| {
                    for channel in 0..4 {
                        dst[channel] += src[channel] * weight;
                    }
                });
                Some(())
            });
            if sampled.is_some() {
                *canvas = accumulated;
            }
            return Region::Full;
        }
        if self.clip.is_some()
            && let Some(changed) = self.draw_clipped_solid(ctx, layer, canvas, opacity, blank)
        {
            return changed;
        }
        // Only the finished pixels are shared. Placement, opacity, blend and
        // quantisation still belong to this layer. Release a miss before building.
        if let Some((blur, body, key)) = shared {
            log::trace!(target: "effectcraft_cover", "cpu_blur outcome=reused pixels={}", body.img.data.len());
            let changed = self.draw_plain(ctx, layer, (&body, key), canvas, opacity, blank);
            *previous = Some((blur, body, key));
            return changed;
        }
        if blur.is_some() {
            log::trace!(target: "effectcraft_cover", "cpu_blur outcome=no_matching_predecessor");
        }
        let mut timing = self.profile.map(|_| LayerTiming { depth: self.depth, layer: layer.name.clone(), ..Default::default() });
        let t0 = web_time::Instant::now();
        let Some(st) = self.for_part(ctx, layer).styled(ctx, layer, timing.as_mut()) else { return Region::Empty };
        let st = self.styled_to_blend(st);
        let t1 = web_time::Instant::now();
        let changed = if st.plain {
            *previous = blur.map(|key| (key, st.body.clone(), st.key));
            self.draw_plain(ctx, layer, (&st.body, st.key), canvas, opacity, blank)
        } else {
            self.composite_styled(ctx, layer, &st, canvas.image(), opacity, true)
        };
        if let (Some(prof), Some(mut timing)) = (self.profile, timing) {
            timing.process_ms = (t1 - t0).as_secs_f64() * 1e3;
            timing.composite_ms = t1.elapsed().as_secs_f64() * 1e3;
            if let Ok(mut v) = prof.lock() {
                v.push(timing);
            }
        }
        changed
    }

    /// Composite a styled layer: exterior passes with their own modes and the body with the
    /// layer's mode, the outside of a Stroke combined beside the body where they share a pixel
    /// (see `styles::blend_beside_body`); the layer's opacity fades the whole stack. Knockout
    /// clears what is below the layer's content; switched-off R/G/B channels keep the values
    /// below. With motion blur the whole stack is composited at each sub-sample and the results
    /// averaged, so the passes and the body cover the layers below together, as they do at each
    /// sub-sample. A Dissolve body is the exception: its sub-samples are averaged first and
    /// dissolved once, as a plain Dissolve layer is, so its grain does not turn into a ramp.
    pub(crate) fn composite_styled(&self, ctx: &EvalCtx, layer: &Layer, st: &StyledLayer, canvas: &mut Image, opacity: f32, allow_crop: bool) -> Region {
        let bl = styles::blending(ctx, layer);
        let pl = self.styled_placement(ctx, layer, st);
        let (w, h) = (canvas.width, canvas.height);
        let bounds = styled_rect(layer, st, &pl, bl.knockout > 0, w, h);
        let rect = self.clip.map_or(bounds, |c| bounds.intersect(c));
        let matte = self.track_matte(ctx, layer);
        let isolate = matte.is_some() || layer.preserve_transparency;
        // The final non-isolated mix writes only this rectangle. Content,
        // style properties and placement have already been evaluated. An
        // isolated stack still owes the caller its matte evaluation.
        if allow_crop && !isolate && (rect.x0 >= rect.x1 || rect.y0 >= rect.y1) {
            return Region::Empty;
        }
        if allow_crop
            && rect == bounds
            && (!isolate || self.clip.is_none())
            && style_crop::eligible(st, &pl, layer.blend_mode, rect, canvas)
            && (!layer.preserve_transparency || canvas.data.par_iter().all(|p| p[3].is_finite()))
        {
            let tmp = style_crop::average(canvas, rect, st, &pl, layer.blend_mode, isolate, bl.knockout > 0);
            if isolate {
                let crop = (tmp, rect.x0, rect.y0);
                let crop = match matte {
                    Some(matte) => self.mask_crop(ctx, matte, crop, (canvas.width, canvas.height)),
                    None => crop,
                };
                return self.blend_matted_crop(layer, crop, canvas, opacity);
            }
            mix_styled(canvas, &tmp, rect, (rect.x0, rect.y0), bl.channels, opacity);
            return Region::Rect(rect);
        }
        // Scratch for the knockout shape and the body/ring shares, reused across sub-samples
        // and only cleared inside `rect` (the only pixels they are drawn on).
        let split = !isolate && matches!(layer.blend_mode, BlendMode::Dissolve | BlendMode::DancingDissolve);
        let beside = !split && st.passes.iter().any(|(_, b)| b.coverage == styles::PassCoverage::BodyGap);
        let scratch = RefCell::new((
            if (!isolate && bl.knockout > 0) || beside { Image::new(w, h) } else { Image::new(0, 0) },
            if beside { Image::new(w, h) } else { Image::new(0, 0) },
        ));
        if isolate {
            let iso = average_samples(Backdrop::Clear(w, h), pl.samples, rect, |i, img| {
                warp_stack(img, st, &pl, i, BlendMode::Normal, rect, &mut scratch.borrow_mut());
            });
            self.composite_iso(ctx, layer, iso, canvas, opacity);
            return Region::Full;
        }
        let knock = |i: usize, img: &mut Image| {
            if bl.knockout > 0 {
                knock_out(img, &st.content, &pl.content, i, &mut scratch.borrow_mut().0, rect);
            }
        };
        let tmp = if split {
            let mut below = average_samples(Backdrop::Canvas(canvas), pl.samples, rect, |i, img| {
                knock(i, img);
                warp_passes(img, st, &pl, i);
            });
            let body = average_samples(Backdrop::Clear(w, h), pl.samples, rect, |i, img| warp_sample(img, &st.body, &pl.body, i, BlendMode::Normal));
            below.blend_from(&body, layer.blend_mode, 1.0, pl.body.seed);
            below
        } else {
            average_samples(Backdrop::Canvas(canvas), pl.samples, rect, |i, img| {
                knock(i, img);
                warp_stack(img, st, &pl, i, layer.blend_mode, rect, &mut scratch.borrow_mut());
            })
        };
        // Outside `rect` the stack changed nothing, so the mix is the identity there.
        mix_styled(canvas, &tmp, rect, (0, 0), bl.channels, opacity);
        Region::Full
    }

    /// How to place a plain layer on a canvas of `size` once more layers are ready, when that is all
    /// there is to it. `Some(None)`: there is nothing to draw.
    fn later(
        &self,
        (buf, key): (&Arc<Buf>, Option<u64>),
        canvas: &Canvas,
        pl: &Placement,
        blend: PlacementBlend,
        footprint: Region,
    ) -> Option<Option<Box<Warp<Source>>>> {
        let PlacementBlend { mode, opacity, quantize } = blend;
        let size = (canvas.width, canvas.height);
        let [m] = pl.matrices.as_slice() else {
            return self.later_shutter(buf, canvas, pl, blend, footprint);
        };
        let opts = WarpOpts { sampling: pl.sampling, opacity, mode, seed: pl.seed, clip: self.clip.map(|c| c.to_rect()) };
        // The footprint has nothing to round where the layer's own rounded pixels are copied onto a
        // clear canvas. Rounding them again changes nothing, and a canvas of bytes takes them.
        let quantize = quantize.or(self.pipe.levels.filter(|_| Warp::<Source>::is_copy(m, &opts)));
        let known = Known { bytes: || self.cache?.bytes_of(key?, buf), clear: || self.cache?.clear_tiles_of(key?, buf) };
        match Warp::plan(size, Source(buf.clone()), known, m, &opts, quantize) {
            Planned::Later(warp) => Some(Some(warp)),
            Planned::Nothing => Some(None),
            Planned::Now(_) => None,
        }
    }

    /// A small shutter does not need to expand a byte backdrop to floats.
    /// Keep its unrounded coverage and colour until the final layer blend.
    fn later_shutter(&self, buf: &Buf, canvas: &Canvas, pl: &Placement, blend: PlacementBlend, footprint: Region) -> Option<Option<Box<Warp<Source>>>> {
        let Region::Rect(rect) = footprint else { return None };
        let PlacementBlend { mode, opacity, quantize } = blend;
        let size = (canvas.width, canvas.height);
        let area = u64::from(rect.x1 - rect.x0) * u64::from(rect.y1 - rect.y0);
        if quantize != Some(255.0)
            || self.clip.is_some()
            || mode.is_stencil()
            || !(0.0..=1.0).contains(&opacity)
            || area > u64::from(size.0) * u64::from(size.1) / 8
            || canvas.byte_rows(effectcraft_raster::Pack::Premultiplied).is_none()
        {
            return None;
        }
        let (img, x, y) = self.isolated_crop(size, pl, buf, 1.0, None)?;
        if img.is_empty() {
            return Some(None);
        }
        if !img.data.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        // Only translate the finished sum. No second filter, source-byte
        // shortcut or layer cache key is valid for this intermediate.
        let source = Source(Arc::new(Buf { img, offset: [0.0; 2], scale: 1.0 }));
        let m = Mat3::translate(vec2(f64::from(x), f64::from(y)));
        let opts = WarpOpts { sampling: effectcraft_raster::Sampling::Nearest, opacity, mode, seed: pl.seed, clip: None };
        let known = Known { bytes: || None, clear: || None };
        match Warp::plan(size, source, known, &m, &opts, quantize) {
            Planned::Later(warp) => Some(Some(warp)),
            Planned::Nothing => Some(None),
            Planned::Now(_) => None,
        }
    }

    /// What [`Self::place_changed`] draws on transparent black in Normal mode, and its origin.
    fn isolated_crop(&self, size: (u32, u32), pl: &Placement, buf: &Buf, opacity: f32, window: Option<color::PxRect>) -> Option<(Image, u32, u32)> {
        let clip = match (window, self.clip) {
            (Some(a), Some(b)) => Some(a.intersect(b)),
            (a, b) => a.or(b),
        };
        if pl.matrices.len() != 1 {
            return WarpSource::new(&buf.img).isolated_shutter_window(size, &pl.matrices, pl.sampling, opacity, clip.map(|r| r.to_rect()));
        }
        // A single warp returns before sampling at zero opacity. Shutters
        // scale the completed sum, which may contain nonfinite values.
        if opacity <= 0.0 {
            return Some((Image::new(0, 0), 0, 0));
        }
        let opts = WarpOpts { sampling: pl.sampling, opacity, clip: clip.map(|c| c.to_rect()), ..Default::default() };
        WarpSource::new(&buf.img).isolated(size, &pl.matrices, &opts)
    }

    /// A canvas-sized buffer can still contain a tiny visible shape. Keep
    /// the warp's tracked bounds when the copy is small, including the
    /// empty sentinel, before combining two independently placed images.
    fn tracked_landing(&self, size: (u32, u32), pl: &Placement, buf: &Buf, opacity: f32) -> (Image, u32, u32) {
        let mut img = Image::new(size.0, size.1);
        let blend = PlacementBlend { mode: BlendMode::Normal, opacity, quantize: None };
        if let Some([x, y, right, bottom]) = self.place_changed(pl, buf, &mut img, blend) {
            if x >= right || y >= bottom {
                return (Image::new(0, 0), 0, 0);
            }
            let (w, h) = (right - x, bottom - y);
            if w as usize * h as usize <= img.data.len() / 4 {
                return (img.crop(i64::from(x), i64::from(y), w, h), x, y);
            }
        }
        (img, 0, 0)
    }

    /// The provider's video switch does not affect a track matte read.
    fn matte_landing(&self, ctx: &EvalCtx, m: &Layer, size: (u32, u32)) -> (Image, u32, u32) {
        self.matte_landing_in(ctx, m, size, None)
    }

    /// A Classic 3D fragment never reads the provider beyond its own
    /// projected bounds. Keep placement and filtering on the original grid.
    pub(crate) fn matte_landing_in(&self, ctx: &EvalCtx, m: &Layer, size: (u32, u32), window: Option<color::PxRect>) -> (Image, u32, u32) {
        if m.is_active_at(ctx.time)
            && let Some(buf) = self.layer_buf(ctx, m)
        {
            let mo = ctx.opacity(m) as f32;
            let pl = self.placement(ctx, m, &buf);
            if pl.matrices.len() == 1 && mo <= 0.0 {
                return (Image::new(0, 0), 0, 0);
            }
            let landing = self.isolated_crop(size, &pl, &buf, mo, window).unwrap_or_else(|| self.tracked_landing(size, &pl, &buf, mo));
            if (landing.0.width, landing.0.height) == size && m.masks().is_some_and(|masks| !masks.children.is_empty()) {
                // Luma reads RGB even at zero alpha. Omitted samples must
                // match the exact transparent black returned by Image::get.
                let compact = Coverage::placed(landing.0, 0, 0).trimmed_by(|p| p.iter().any(|v| v.to_bits() != 0));
                return (compact.image, compact.x, compact.y);
            }
            landing
        } else {
            (Image::new(0, 0), 0, 0)
        }
    }

    /// [`Self::apply_track_matte`] on a layer drawn alone at an origin of a canvas of `size`.
    /// Keep the two landings independent. The matte may extend beyond the layer,
    /// and an inverted matte still acts where its own picture is transparent.
    fn matte_crop(&self, ctx: &EvalCtx, (m, kind): (&Layer, MatteKind), pl: &Placement, buf: &Buf, size: (u32, u32)) -> (Image, u32, u32) {
        let inverted = matches!(kind, MatteKind::AlphaInverted | MatteKind::LumaInverted);
        // A medium-sized shutter can pass the isolation limit yet dwarf
        // its matte. Above a quarter frame the reverse window in mask_crop
        // is unlikely to help. Use this estimate only to choose draw order.
        let frame = u64::from(size.0) * u64::from(size.1);
        let body = if inverted {
            None
        } else {
            checked_landing(pl, buf, size).map(|rect| {
                let r = self.clip.map_or(rect, |clip| rect.intersect(clip));
                u64::from(r.x1 - r.x0) * u64::from(r.y1 - r.y0)
            })
        };
        let provider_first = body.is_some_and(|area| area > frame / 4);
        if !provider_first && let Some(crop) = self.isolated_crop(size, pl, buf, 1.0, None) {
            log::trace!(target: "effectcraft_cover", "cpu_matte outcome=body_first frame={frame} pixels={}", crop.0.data.len());
            return self.mask_crop(ctx, (m, kind), crop, size);
        }
        let (matte, mx, my) = self.matte_landing(ctx, m, size);
        // Only the actual provider can limit the warp. For a medium body
        // avoid scanning source alpha unless the saving is substantial.
        let small = body.is_none_or(|area| area > frame - frame / 4 || matte.data.len() as u64 <= area / 4);
        let limit = (!inverted && small && (matte.width, matte.height) != size && finite_warp_alpha(pl, &buf.img)).then_some(color::PxRect {
            x0: mx,
            y0: my,
            x1: mx + matte.width,
            y1: my + matte.height,
        });
        let crop = if provider_first || limit.is_some() { self.isolated_crop(size, pl, buf, 1.0, limit) } else { None };
        let outcome = if crop.is_none() {
            "tracked_fallback"
        } else if limit.is_some() {
            "provider_limited"
        } else {
            "provider_first"
        };
        let crop = crop.unwrap_or_else(|| self.tracked_landing(size, pl, buf, 1.0));
        log::trace!(target: "effectcraft_cover", "cpu_matte outcome={outcome} frame={frame} pixels={}", crop.0.data.len());
        Self::combine_matte(crop, (matte, mx, my), None, kind, size)
    }

    /// Clip only the matte's destination. The layer stays intact so an
    /// inverted matte still acts wherever its own picture is transparent.
    fn mask_crop(&self, ctx: &EvalCtx, (m, kind): (&Layer, MatteKind), crop: (Image, u32, u32), size: (u32, u32)) -> (Image, u32, u32) {
        let (ref iso, x, y) = crop;
        let area = color::PxRect { x0: x, y0: y, x1: x.saturating_add(iso.width), y1: y.saturating_add(iso.height) };
        let (matte, mx, my, drawn) = if m.is_active_at(ctx.time)
            && let Some(buf) = self.layer_buf(ctx, m)
        {
            let mo = ctx.opacity(m) as f32;
            let pl = self.placement(ctx, m, &buf);
            let window = matte_window(size, area, &pl, &buf, mo);
            if let Some((img, left, top)) = self.isolated_crop(size, &pl, &buf, mo, window) {
                (img, left, top, None)
            } else {
                let mut img = Image::new(size.0, size.1);
                let drawn = self.place_changed(&pl, &buf, &mut img, PlacementBlend { mode: BlendMode::Normal, opacity: mo, quantize: None });
                (img, 0, 0, drawn)
            }
        } else {
            (Image::new(0, 0), 0, 0, None)
        };
        Self::combine_matte(crop, (matte, mx, my), drawn, kind, size)
    }

    fn combine_matte(
        (mut iso, mut x, mut y): (Image, u32, u32),
        (matte, mx, my): (Image, u32, u32),
        drawn: Option<[u32; 4]>,
        kind: MatteKind,
        size: (u32, u32),
    ) -> (Image, u32, u32) {
        let bounds = [x.saturating_sub(mx), y.saturating_sub(my), (x + iso.width).saturating_sub(mx), (y + iso.height).saturating_sub(my)];
        let written = drawn.unwrap_or([0, 0, matte.width, matte.height]);
        if !matte_bounds_safe(&matte, written, bounds, kind) {
            // A NaN factor can change transparent pixels, but only inside
            // the provider. Restore that area without re-evaluating either layer.
            let [l, t, r, b] = written;
            let body = color::PxRect { x0: x, y0: y, x1: x + iso.width, y1: y + iso.height };
            let mask = color::PxRect { x0: mx + l, y0: my + t, x1: mx + r, y1: my + b };
            let area = join_rect(body, mask).clamp_to(size.0, size.1);
            let (dx, dy) = (i64::from(area.x0) - i64::from(x), i64::from(area.y0) - i64::from(y));
            iso = iso.into_crop(dx, dy, area.x1 - area.x0, area.y1 - area.y0);
            (x, y) = (area.x0, area.y0);
        }
        Self::apply_landed_matte(&mut iso, (x, y), (matte, mx, my), kind);
        (iso, x, y)
    }

    fn apply_landed_matte(iso: &mut Image, (x, y): (u32, u32), (matte, mx, my): (Image, u32, u32), kind: MatteKind) {
        let inverted = matches!(kind, MatteKind::AlphaInverted | MatteKind::LumaInverted);
        if (x, y, iso.width, iso.height) == (mx, my, matte.width, matte.height) {
            iso.data.par_iter_mut().zip(matte.data.par_iter()).for_each(|(p, q)| apply_matte_pixel(p, *q, kind));
            return;
        }
        // Pair contiguous spans once per row. An inverted matte leaves
        // the exterior unchanged. Positive coverage there is exactly +0,
        // but multiplication still matters for signed zeros and NaNs.
        let top = my.saturating_sub(y).min(iso.height) as usize;
        let bottom = (my + matte.height).saturating_sub(y).min(iso.height) as usize;
        if inverted && (top == bottom || mx >= x + iso.width || x >= mx + matte.width) {
            return;
        }
        let exterior = |span: &mut [effectcraft_raster::Px]| {
            for p in span {
                for v in p {
                    *v *= 0.0;
                }
            }
        };
        let mask = Coverage::placed(matte, mx, my);
        let (first, end) = if inverted { (top, bottom) } else { (0, iso.height as usize) };
        iso.rows_mut().skip(first).take(end - first).for_each(|(j, row)| {
            let (left, span) = mask.row(y as usize + j, x as usize, row.len());
            let right = left + span.len();
            if !inverted {
                exterior(&mut row[..left]);
                exterior(&mut row[right..]);
            }
            row[left..right].iter_mut().zip(span).for_each(|(p, q)| apply_matte_pixel(p, *q, kind));
        });
    }

    /// With Preserve Transparency the canvas alpha has already been checked.
    fn blend_matted_crop(&self, layer: &Layer, (mut iso, x, y): (Image, u32, u32), canvas: &mut Image, opacity: f32) -> Region {
        if iso.is_empty() {
            return Region::Empty;
        }
        if layer.preserve_transparency {
            let below = &*canvas;
            iso.rows_mut().for_each(|(j, row)| {
                for (i, p) in row.iter_mut().enumerate() {
                    let alpha = below.get(i64::from(x) + i as i64, i64::from(y) + j as i64)[3];
                    for c in p.iter_mut() {
                        *c *= alpha;
                    }
                }
            });
        }
        canvas.blend_from_at(&iso, x, y, layer.blend_mode, opacity, layer.id.0 as u32);
        // A nonfinite matte can expand the isolation past the body.
        Region::Rect(color::PxRect { x0: x, y0: y, x1: x + iso.width, y1: y + iso.height })
    }

    /// Apply the track matte / preserve transparency to an isolated layer render, then blend.
    pub(crate) fn composite_iso(&self, ctx: &EvalCtx, layer: &Layer, iso: Image, canvas: &mut Image, opacity: f32) {
        self.composite_iso_with(ctx, layer, iso, canvas, opacity, None);
    }

    /// [`Self::composite_iso`] with the track matte's pixels already drawn (`matte`, e.g. a 3D
    /// matte seen through the camera); otherwise the matte layer is placed in 2D.
    pub(crate) fn composite_iso_with(&self, ctx: &EvalCtx, layer: &Layer, mut iso: Image, canvas: &mut Image, opacity: f32, matte_img: Option<Image>) {
        self.apply_track_matte(ctx, layer, &mut iso, matte_img);
        if layer.preserve_transparency {
            iso.data.par_iter_mut().zip(canvas.data.par_iter()).for_each(|(p, q)| {
                for c in p.iter_mut() {
                    *c *= q[3];
                }
            });
        }
        canvas.blend_from(&iso, layer.blend_mode, opacity, layer.id.0 as u32);
    }

    /// Whole-canvas path for stencils, styled stacks and pre-rendered 3D mattes.
    fn apply_track_matte(&self, ctx: &EvalCtx, layer: &Layer, img: &mut Image, matte_img: Option<Image>) {
        let Some((m, kind)) = self.track_matte(ctx, layer) else { return };
        let landing = match matte_img {
            Some(image) if (image.width, image.height) == (img.width, img.height) => (image, 0, 0),
            _ => self.matte_landing(ctx, m, (img.width, img.height)),
        };
        Self::apply_landed_matte(img, (0, 0), landing, kind);
    }

    /// Coverage alone, before the frame's effects, opacity and blend with the canvas.
    pub(crate) fn make_adjustment_matte(&self, ctx: &EvalCtx, layer: &Layer, size: (u32, u32)) -> Option<Coverage> {
        let track = self.track_matte(ctx, layer);
        // An unmasked adjustment solid is white in every channel. Prove
        // coverage using the source grid before allocating its pixel plane.
        // Reuse even a failed placement so expressions run just once.
        let prepared = if layer.switches.adjustment
            && (track.is_some() || (self.active_accel().is_none() && !layer.is_3d() && layer.track_matte.is_none()))
            && !layer.blend_mode.is_stencil()
            // Only the pointwise path intersects every write with the
            // clip, including the implicit unit exterior of an inverse.
            && (self.clip.is_none() || (!layer.is_3d() && cache::pointwise(layer)))
            && layer.masks().is_none_or(|masks| masks.children.is_empty())
            && let Some(grid) = self.solid_grid(layer)
        {
            let window = SourceWindow { size: [grid.width, grid.height], offset: [0.0; 2], scale: grid.scale };
            // A stationary solid has a single placement even with its
            // shutter enabled. Never substitute a centre pose for a sum.
            let placement = self.window_placement(ctx, layer, window);
            if let [matrix] = placement.matrices.as_slice()
                && matrix.0[2] == [0.0, 0.0, 1.0]
            {
                if let Some((m, kind)) = track {
                    if covers_canvas(matrix, window.size, size) {
                        let landing = self.matte_landing(ctx, m, size);
                        log::trace!(target: "effectcraft_cover", "cpu_adjustment_matte outcome=white_provider");
                        return Some(Coverage::on_white(landing, kind, size));
                    }
                } else if whole_pixel_shift(matrix) {
                    log::trace!(target: "effectcraft_cover", "cpu_adjustment_matte outcome=white_rect");
                    return Some(Coverage::white_rect([matrix.0[0][2], matrix.0[1][2]], window.size, size));
                }
            }
            Some(placement)
        } else {
            None
        };
        log::trace!(target: "effectcraft_cover", "cpu_adjustment_matte outcome={}", if prepared.is_some() { "placement_declined" } else { "ineligible" });
        let mut foot = self.source(ctx, layer)?;
        let _ = masks::apply(ctx, layer, &mut foot, self.mask_blur(ctx, layer));
        let placement = prepared.unwrap_or_else(|| self.placement(ctx, layer, &foot));
        let whole = || {
            let mut image = Image::new(size.0, size.1);
            self.place_changed(&placement, &foot, &mut image, PlacementBlend { mode: BlendMode::Normal, opacity: 1.0, quantize: None });
            self.apply_track_matte(ctx, layer, &mut image, None);
            Coverage::placed(image, 0, 0)
        };
        // A stencil also acts where the layer covers nothing.
        if layer.blend_mode.is_stencil() {
            return Some(whole());
        }
        let (image, x, y) = match track {
            Some(matte) => self.matte_crop(ctx, matte, &placement, &foot, size),
            None => {
                let Some(crop) = self.isolated_crop(size, &placement, &foot, 1.0, None) else { return Some(whole().trimmed()) };
                crop
            }
        };
        Some(Coverage::placed(image, x, y).trimmed())
    }

    /// Consecutive full-canvas adjustments can share the same colour index.
    /// Keep each layer's opacity, working-space round trip and final rounding.
    /// Don't probe stateful expressions or their parent transforms ahead of time.
    pub(crate) fn draw_adjustment_run(&self, ctx: &EvalCtx, layers: &[&Layer], canvas: &mut Canvas) -> usize {
        if self.active_accel().is_some() || canvas.width == 0 || canvas.height == 0 {
            return 0;
        }
        let size = (canvas.width, canvas.height);
        let run: Vec<_> = layers
            .iter()
            .copied()
            .take_while(|l| {
                l.switches.adjustment
                    && !l.is_3d()
                    && l.parent.is_none()
                    && !l.props.any_prop(&mut |p| p.has_expression())
                    && cache::pointwise(l)
                    && self.adjusts_all(ctx, l, size)
            })
            .map(|l| (l, ctx.opacity(l) as f32 * self.opacity_mul))
            .collect();
        #[cfg(test)]
        super::pipeline::ADJUSTMENT_PASSES.with(|n| n.set(n.get() + run.len()));
        static BURN_DODGE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("EFFECTCRAFT_FUSE_BURN_DODGE").is_some_and(|v| v == "1"));
        if !run.is_empty() && !self.adjust_by_channel(ctx, &run, canvas, *BURN_DODGE) {
            if *BURN_DODGE {
                log::trace!(target: "effectcraft_cover", "cpu_grade outcome=bands layers={}", run.len());
            }
            self.adjust_canvas(ctx, &run, canvas, None);
        }
        run.len()
    }

    /// For independent channels, the whole sequence is one lookup including
    /// layer boundaries. Both blending-space conversions are curves only.
    pub(super) fn adjust_by_channel(&self, ctx: &EvalCtx, run: &[(&Layer, f32)], canvas: &mut Canvas, burn_dodge: bool) -> bool {
        if (self.clip.is_some() && !self.fuse_window_grades) || self.pipe.levels.is_none() {
            return false;
        }
        let mut uses_burn_dodge = false;
        for &(layer, _) in run {
            let common = matches!(
                layer.blend_mode,
                BlendMode::Normal
                    | BlendMode::Screen
                    | BlendMode::Multiply
                    | BlendMode::Add
                    | BlendMode::Overlay
                    | BlendMode::SoftLight
                    | BlendMode::HardLight
                    | BlendMode::Lighten
                    | BlendMode::Darken
                    | BlendMode::Difference
            );
            // Burn and Dodge also use only the matching component and alpha,
            // including the classic modes' fade toward a neutral value.
            if !common {
                let supported = matches!(
                    layer.blend_mode,
                    BlendMode::ColorBurn
                        | BlendMode::ClassicColorBurn
                        | BlendMode::LinearBurn
                        | BlendMode::ColorDodge
                        | BlendMode::ClassicColorDodge
                        | BlendMode::LinearDodge
                );
                if !burn_dodge || self.pipe.levels != Some(255.0) || !supported {
                    return false;
                }
                uses_burn_dodge = true;
            }
            if !independent_grade(ctx, layer) {
                return false;
            }
        }
        // Only map the entire backing when it is exactly the requested
        // window. A full backing with a smaller clip still needs bands.
        let (window, pixels) = canvas.point_pixels(self.clip);
        if window != self.clip {
            return false;
        }
        let count = match &pixels {
            PointPixels::Bytes(px) => px.len(),
            PointPixels::Floats(px) => px.len(),
        };
        let alphas = if self.pipe.levels == Some(255.0) && count >= 4096 {
            match &pixels {
                PointPixels::Bytes(px) => Channels::alphas(px, |p| p[3]),
                PointPixels::Floats(px) => Channels::alphas(px, |p| (p[3] * 255.0 + 0.5) as u8),
            }
        } else {
            Vec::new()
        };
        let Some(table) = Channels::build(self.pipe, count, &alphas, |mut data| {
            let n = data.len();
            for &(layer, opacity) in run {
                self.adjust_band(ctx, layer, &mut data, Band { stride: n, cols: 0..n, matte: None, grade: None }, opacity);
            }
            data
        }) else {
            return false;
        };
        // A miss is a compact row of original pixels. With full coverage the
        // adjustment has no spatial inputs, including at the layer boundaries.
        // Miss rows are tightly packed at (0, 0). A global clip here
        // would silently drop translucent or non-quantized samples.
        let local = Renderer { clip: None, ..*self };
        log::trace!(target: "effectcraft_cover", "cpu_grade layers={} pixels={count} window={} burn_dodge={uses_burn_dodge}", run.len(), window.is_some());
        match pixels {
            PointPixels::Bytes(px) => table.map_bytes(px, |row| {
                let size = (row.len() as u32, 1);
                local.adjust_in_bands(ctx, run, (row, size), None, None);
            }),
            PointPixels::Floats(px) => table.map_floats(px, |row| {
                let size = (row.len() as u32, 1);
                local.adjust_in_bands(ctx, run, (row, size), None, None);
            }),
        }
        true
    }

    /// Adjustment layer: effects applied to the comp below, limited to the layer's footprint
    /// and its track matte, and blended back in the layer's blend mode.
    fn draw_adjustment(&self, ctx: &EvalCtx, layer: &Layer, canvas: &mut Canvas, opacity: f32) -> Region {
        #[cfg(test)]
        super::pipeline::ADJUSTMENT_PASSES.with(|n| n.set(n.get() + 1));
        let size = (canvas.width, canvas.height);
        if size.0 == 0 || size.1 == 0 || self.clip.is_some_and(|c| c.x0 >= c.x1 || c.y0 >= c.y1) {
            return Region::Empty;
        }
        let matte = if self.adjusts_all(ctx, layer, size) {
            None
        } else {
            let Some(matte) = self.adjustment_matte(ctx, layer, size) else { return Region::Full };
            Some(matte)
        };
        // (only such layers are drawn in part, see `Renderer::damage`; a run of 3D layers is rounded
        // to the project's depth once, after its last)
        if (self.clip.is_some() || self.active_accel().is_none()) && !layer.is_3d() && cache::pointwise(layer) {
            self.adjust_canvas(ctx, &[(layer, opacity)], canvas, matte.as_deref());
            return Region::Empty;
        }
        let whole = color::PxRect { x0: 0, y0: 0, x1: size.0, y1: size.1 };
        let covered = matte.as_deref().map_or(whole, Coverage::rect);
        let empty = covered.x0 >= covered.x1 || covered.y0 >= covered.y1;
        // A stateful effect expression still observes this sample when the
        // moving footprint leaves the canvas. It also rules out a bounded
        // reach below. Keep the empty fast path for expression-free stacks.
        if empty {
            let stateful = layer.switches.effects && layer.effects().is_some_and(|fx| fx.groups().any(|g| g.enabled && cache::has_expression(g)));
            if stateful {
                let _ = self.adjusted_backdrop(ctx, layer, canvas.image(), whole);
            }
            return Region::Empty;
        }
        let canvas = canvas.image();
        let Some((mut adjusted, seen)) = self.adjusted_backdrop(ctx, layer, canvas, covered) else { return Region::Full };
        // The adjusted pixel of the first covered one.
        let (left, top) = (covered.x0 - seen.x0, covered.y0 - seen.y0);
        if let Some(c) = self.pipe.to_blend() {
            // The return transform is pixel-local even when the stack was
            // unbounded. Its coordinates are relative to the effect input.
            let output = color::PxRect { x0: left, y0: top, x1: covered.x1 - seen.x0, y1: covered.y1 - seen.y0 };
            color::convert_rect(&mut adjusted, output, &c);
        }
        if layer.blend_mode != BlendMode::Normal {
            // The adjusted comp is a layer in that mode over the comp below, as in After Effects:
            // an adjustment layer with no effects in Screen screens the comp with itself (#2618).
            let mut iso = adjusted;
            if covered != seen {
                iso = iso.crop(i64::from(left), i64::from(top), covered.x1 - covered.x0, covered.y1 - covered.y0);
            }
            if let Some(matte) = &matte {
                matte.multiply(&mut iso);
            }
            canvas.blend_from_at(&iso, covered.x0, covered.y0, layer.blend_mode, opacity, layer.id.0 as u32);
            return Region::Rect(covered);
        }
        let (stride, from) = (size.0 as usize, adjusted.width as usize);
        let cols = covered.x0 as usize..covered.x1 as usize;
        canvas.data[covered.y0 as usize * stride..covered.y1 as usize * stride].par_chunks_mut(stride).enumerate().for_each(|(j, row)| {
            let adjusted = &adjusted.data[(top as usize + j) * from + left as usize..];
            let mask = matte.as_deref().map(|m| (m, covered.y0 as usize + j));
            mix_covered_row(&mut row[cols.clone()], adjusted, mask, cols.start, |c, a, coverage| {
                let k = coverage * opacity;
                for i in 0..4 {
                    c[i] += (a[i] - c[i]) * k;
                }
            });
        });
        Region::Rect(covered)
    }

    /// One directional kernel reads the unchanged backdrop. Without a
    /// colour conversion it can borrow even a whole-canvas input.
    fn directional_backdrop(&self, ctx: &EvalCtx, layer: &Layer, canvas: &Image, covered: color::PxRect) -> Option<Image> {
        let fx = layer.effects().filter(|_| layer.switches.effects)?;
        let mut enabled = fx.groups().filter(|g| g.enabled);
        let g = enabled.next()?;
        if !matches!(&g.kind, effectcraft_project::GroupKind::Effect { effect } if effect == "ec.blur.directional")
            || enabled.next().is_some()
            || self.active_accel().is_some()
            || self.pipe.from_blend().is_some()
            || !self.opts.scale.is_finite()
            || self.opts.scale <= 0.0
            || fx.any_prop(&mut |p| p.has_expression())
        {
            return None;
        }
        let params = effectcraft_effects::flatten_params(g, &mut |p| ctx.value(layer, p));
        let output = [covered.x0, covered.y0, covered.x1, covered.y1];
        let length = params.f("length") * self.opts.scale;
        let mut img = effectcraft_raster::directional_blur_region(canvas, params.f("direction"), length, [0; 2], output)?;
        // Match run_effect_stack before opacity, matte and blend.
        self.pipe.quantize(&mut img);
        Some(img)
    }

    /// Return working-space pixels and the exact rectangle they occupy in the canvas.
    fn adjusted_backdrop(&self, ctx: &EvalCtx, layer: &Layer, canvas: &Image, covered: color::PxRect) -> Option<(Image, color::PxRect)> {
        if let Some(img) = self.directional_backdrop(ctx, layer, canvas, covered) {
            return Some((img, covered));
        }
        let size = (canvas.width, canvas.height);
        let whole = color::PxRect { x0: 0, y0: 0, x1: size.0, y1: size.1 };
        // Effects that read around a pixel need the comp below beyond the layer as well.
        let reach = self.adjustment_reach(ctx, layer);
        #[cfg(test)]
        let reach = reach.filter(|_| !self.full_canvas_reference);
        let seen = reach.map_or(whole, |([rx, ry], from_origin)| {
            let (x1, y1) = (covered.x1.saturating_add(rx), covered.y1.saturating_add(ry));
            // A box-pass blur's running sums start at each line's first pixel, so
            // their rounding matches the full canvas only when the crop starts
            // at the canvas origin. The right and bottom still crop at the reach:
            // covered pixels read no further, and the sums that reach them have
            // seen exactly the full canvas's inputs in the same order.
            let (x0, y0) = if from_origin { (0, 0) } else { (covered.x0.saturating_sub(rx), covered.y0.saturating_sub(ry)) };
            color::PxRect { x0, y0, x1, y1 }.clamp_to(size.0, size.1)
        });
        let (width, height) = (seen.x1 - seen.x0, seen.y1 - seen.y0);
        let (ox, oy) = self.out_offset();
        let o = [-ox - f64::from(seen.x0), -oy - f64::from(seen.y0)];
        let img = if seen == whole { canvas.clone() } else { canvas.crop(i64::from(seen.x0), i64::from(seen.y0), width, height) };
        let mut below = Buf { img, offset: o, scale: self.opts.scale };
        // Effects run in the working space, not the linear blending space.
        if let Some(c) = self.pipe.from_blend() {
            color::convert(&mut below.img, &c);
        }
        // Even when a long blur needs the whole canvas as input, its
        // final outputs need only cover the adjustment matte.
        let (left, top) = (covered.x0 - seen.x0, covered.y0 - seen.y0);
        let output = (reach.is_some() && covered != seen).then_some([left, top, covered.x1 - seen.x0, covered.y1 - seen.y0]);
        let mut adjusted = if seen == whole && output.is_none() {
            self.apply_effects(ctx, layer, below, true)
        } else {
            let window = effectcraft_effects::AdjustmentWindow { x: seen.x0, y: seen.y0, canvas_width: size.0, output };
            self.adjust_window(ctx, layer, below, window)
        };
        // Accept a compact result only on the exact requested grid. All
        // other effects keep the usual frame-change and crop handling.
        let compact_offset = [o[0] - f64::from(left), o[1] - f64::from(top)];
        let compact_size = (covered.x1 - covered.x0, covered.y1 - covered.y0);
        if output.is_some() && adjusted.offset == compact_offset && (adjusted.img.width, adjusted.img.height) == compact_size {
            return Some((adjusted.img, covered));
        }
        // An effect that changed the frame (Motion Tile's Output size): back onto the canvas.
        if let Some((dx, dy)) = effectcraft_effects::adjustment_crop(adjusted.offset, o, (adjusted.img.width, adjusted.img.height), (width, height)) {
            adjusted.img = adjusted.img.into_crop(dx, dy, width, height);
        }
        if adjusted.img.width != width || adjusted.img.height != height {
            return None;
        }
        Some((adjusted.img, seen))
    }

    /// How many pixels of the comp below, around each it changes, the adjustment layer's effects
    /// read, and whether the crop must start at the canvas origin for a box-pass blur's running
    /// sums to round as the full canvas's do. `None`: any, or it matters where they are. (An
    /// accelerator's blurs have their own reach.)
    pub(crate) fn adjustment_reach(&self, ctx: &EvalCtx, layer: &Layer) -> Option<([u32; 2], bool)> {
        if cache::pointwise(layer) {
            return Some(([0; 2], false));
        }
        let Some(fx) = layer.effects().filter(|_| layer.switches.effects) else { return Some(([0; 2], false)) };
        if self.active_accel().is_some() || fx.any_prop(&mut |p| p.has_expression()) {
            return None;
        }
        // A different starting point for a running box sum can move the
        // result across a hard edge threshold. Keep those mixed stacks whole.
        let edge_sensitive = fx.groups().any(|g| {
            let effectcraft_project::GroupKind::Effect { effect } = &g.kind else { return false };
            g.enabled && matches!(effect.as_str(), "ec.blur.smart" | "ec.blur.bilateral")
        });
        // Each effect reads what the one before it made. Noise needs the
        // canvas coordinates even though it reads no neighbouring pixels.
        let (mut uses_origin, mut other_spatial, mut box_pass) = (false, false, false);
        let reach = fx.groups().filter(|g| g.enabled).try_fold([0_u32; 2], |reach, g| {
            let effectcraft_project::GroupKind::Effect { effect } = &g.kind else { return None };
            if cache::pointwise_effect(effect) || effectcraft_effects::audio_fx::is_audio_effect(effect) {
                return Some(reach);
            }
            let params = effectcraft_effects::flatten_params(g, &mut |p| ctx.value(layer, p));
            if effectcraft_effects::noise_accepts_window(effect, &params, self.opts.scale) {
                uses_origin = true;
                return Some(reach);
            }
            let [x, y] = if edge_sensitive {
                [effectcraft_effects::edge_blur_reach(effect, &params, self.opts.scale)?; 2]
            } else {
                effectcraft_effects::blur_reach_xy(effect, &params, self.opts.scale)?
            };
            if effect == "ec.blur.directional" {
                uses_origin = true;
            } else {
                other_spatial |= x != 0 || y != 0;
                box_pass |= effectcraft_effects::blur_is_box_pass(effect, &params, self.opts.scale);
            }
            Some([reach[0].checked_add(x)?, reach[1].checked_add(y)?])
        })?;
        // Keep the full-canvas running-sum start when combined with
        // a previously unbounded origin-dependent effect.
        (!(uses_origin && other_spatial)).then_some((reach, box_pass))
    }

    /// Does the adjustment layer cover every canvas pixel fully? The usual one does: a solid of
    /// the comp's size that was not moved, masked or matted.
    fn adjusts_all(&self, ctx: &EvalCtx, layer: &Layer, (width, height): (u32, u32)) -> bool {
        let LayerSource::Solid { item } = &layer.source else { return false };
        let Some(ItemKind::Solid(solid)) = self.project.item(*item).map(|i| &i.kind) else { return false };
        let masked = layer.masks().is_some_and(|m| {
            m.groups().any(|g| g.enabled && !matches!(g.kind, effectcraft_project::GroupKind::Mask { mode: effectcraft_project::MaskMode::None, .. }))
        });
        // Match mb_samples without probing any animated transform ahead
        // of the layer's draw. A moving shutter still needs its footprint.
        if masked || layer.track_matte.is_some() || (self.blurred(ctx, layer) && !self.stationary_transform(ctx, layer)) {
            return false;
        }
        let (scale, w, h) = super::pipeline::solid_size(solid.width, solid.height, self.opts.scale);
        let m = self.window_matrix(ctx, layer, SourceWindow { size: [w, h], offset: [0.0; 2], scale });
        covers_canvas(&m, [w, h], (width, height))
    }

    fn adjust_canvas(&self, ctx: &EvalCtx, run: &[(&Layer, f32)], canvas: &mut Canvas, matte: Option<&Coverage>) {
        let size = (canvas.width, canvas.height);
        match canvas.point_pixels(self.clip) {
            (window, PointPixels::Bytes(px)) => self.adjust_in_bands(ctx, run, (px, size), window, matte),
            (window, PointPixels::Floats(px)) => self.adjust_in_bands(ctx, run, (px, size), window, matte),
        }
    }

    /// Pointwise adjustments over the drawn part of the canvas. A matte
    /// belongs to a single adjustment and always ends a full-coverage run.
    fn adjust_in_bands<P: Stored>(
        &self,
        ctx: &EvalCtx,
        run: &[(&Layer, f32)],
        (canvas, (width, height)): (&mut [P], (u32, u32)),
        window: Option<color::PxRect>,
        matte: Option<&Coverage>,
    ) {
        let backing = window.unwrap_or(color::PxRect { x0: 0, y0: 0, x1: width, y1: height });
        let r = self.clip.map_or(backing, |clip| clip.intersect(backing));
        // Where nothing is covered the canvas stays as it is.
        let r = matte.map_or(r, |m| m.rect().intersect(r));
        if r.x0 >= r.x1 || r.y0 >= r.y1 {
            return;
        }
        // Slice in backing coordinates. Keep the same logical band height
        // and look up coverage in canvas coordinates even for a narrow tile.
        let [x0, x1] = [r.x0, r.x1].map(|x| (x - backing.x0) as usize);
        let [y0, y1] = [r.y0, r.y1].map(|y| (y - backing.y0) as usize);
        let stride = (backing.x1 - backing.x0) as usize;
        let band = (64 * 1024 / width as usize).max(1);
        // The effect result is independent of coverage even when the final
        // blend varies at every pixel. Compile up to, but excluding, that blend.
        let grade = match run {
            [(layer, _)]
                if matte.is_some() && self.pipe.levels.is_some() && !layer.props.any_prop(&mut |p| p.has_expression()) && independent_grade(ctx, layer) =>
            {
                let count = (x1 - x0) * (y1 - y0);
                Channels::build(self.pipe, count, &[], |data| self.grade(ctx, layer, data))
            }
            _ => None,
        };
        // The pointwise allowlist excludes effects that read mask paths.
        // The rectangle has already clipped the rows and columns. With no
        // stored patch, every remaining sample has unit coverage, so equal
        // input colours also share the final blend. Keep a built LUT first.
        let matte = matte.filter(|m| grade.is_some() || m.opaque_extent.is_none() || !m.image.is_empty());
        let anywhere = matte.is_none();
        canvas[y0 * stride..y1 * stride].par_chunks_mut(band * stride).enumerate().for_each(|(b, rows)| {
            if self.abandoned() {
                return;
            }
            let top = r.y0 as usize + b * band;
            if anywhere && let Some(mut colours) = Colours::of(rows, stride, x0..x1) {
                let n = colours.each.len();
                for &(layer, opacity) in run {
                    self.adjust_band(ctx, layer, &mut colours.each, Band { stride: n, cols: 0..n, matte: None, grade: None }, opacity);
                }
                colours.spread(rows, stride, x0..x1);
                return;
            }
            let matte = matte.map(|m| (m, r.x0 as usize, top));
            for &(layer, opacity) in run {
                self.adjust_band(ctx, layer, rows, Band { stride, cols: x0..x1, matte, grade: grade.as_ref() }, opacity);
            }
        });
    }

    /// Before the matte and blend. Only called for coordinate-independent effects.
    fn grade(&self, ctx: &EvalCtx, layer: &Layer, data: Vec<effectcraft_raster::Px>) -> Vec<effectcraft_raster::Px> {
        let mut img = Image { width: data.len() as u32, height: 1, data };
        if let Some(c) = self.pipe.from_blend() {
            color::convert(&mut img, &c);
        }
        let mut adjusted = self.apply_effects(ctx, layer, Buf { img, offset: [0.0; 2], scale: self.opts.scale }, true).img;
        if let Some(c) = self.pipe.to_blend() {
            color::convert(&mut adjusted, &c);
        }
        adjusted.data
    }

    fn adjust_band<P: Stored>(&self, ctx: &EvalCtx, layer: &Layer, rows: &mut [P], band: Band<'_>, opacity: f32) {
        let Band { stride, cols, matte, grade } = band;
        let n = rows.len() / stride * cols.len();
        let mut adjusted = Vec::with_capacity(n);
        for row in rows.chunks(stride) {
            P::read(&row[cols.clone()], &mut adjusted);
        }
        let run = |data| self.grade(ctx, layer, data);
        if let Some(table) = grade {
            table.map_floats(&mut adjusted, |rest| crate::pointwise::by_colour(run, rest));
        } else if matte.is_some()
            && let Some(mut colours) = Colours::of(&adjusted, n, 0..n)
        {
            colours.each = run(colours.each);
            colours.spread(&mut adjusted, n, 0..n);
        } else {
            adjusted = run(adjusted);
        }
        let mut row: Vec<effectcraft_raster::Px> = Vec::with_capacity(cols.len());
        for (j, (stored, adjusted)) in rows.chunks_mut(stride).zip(adjusted.chunks(cols.len())).enumerate() {
            let stored = &mut stored[cols.clone()];
            row.clear();
            P::read(stored, &mut row);
            let mix = |p: &mut [f32; 4], a: &[f32; 4], coverage: f32| {
                *p = mix_adjustment(*p, *a, layer.blend_mode, opacity, coverage);
            };
            let x = matte.map_or(0, |(_, x, _)| x);
            mix_covered_row(&mut row, adjusted, matte.map(|(m, _, top)| (m, top + j)), x, mix);
            P::write(stored, &row, self.pipe.levels);
        }
    }
}

/// Mix the full covered row, including both opaque margins of an inverted
/// patch. A dense matte always spans the requested interval.
fn mix_covered_row(dst: &mut [[f32; 4]], adjusted: &[[f32; 4]], mask: Option<(&Coverage, usize)>, x: usize, mix: impl Fn(&mut [f32; 4], &[f32; 4], f32)) {
    let (left, alpha) = mask.map_or((0, &[][..]), |(m, y)| m.row(y, x, dst.len()));
    let mut pairs = dst.iter_mut().zip(adjusted);
    for (p, a) in pairs.by_ref().take(left) {
        mix(p, a, 1.0);
    }
    // Drive zip from the mask so its end cannot consume a trailing pixel.
    for (m, (p, a)) in alpha.iter().zip(pairs.by_ref()) {
        mix(p, a, m[3]);
    }
    for (p, a) in pairs {
        mix(p, a, 1.0);
    }
}

/// Coverage stored at a canvas origin. Ordinarily only the stored area
/// participates. A small inverted patch over white has a unit exterior.
#[derive(Debug, PartialEq)]
pub(crate) struct Coverage {
    pub(crate) image: Image,
    x: u32,
    y: u32,
    opaque_extent: Option<color::PxRect>,
}

impl Coverage {
    fn placed(image: Image, x: u32, y: u32) -> Self {
        Self { image, x, y, opaque_extent: None }
    }

    /// A whole-pixel translation has no partially covered edge samples.
    /// Store only the unit exterior, with no patch to read or multiply.
    fn white_rect([x, y]: [f64; 2], [w, h]: [u32; 2], (width, height): (u32, u32)) -> Self {
        let axis = |start: f64, len: u32, limit: u32| {
            let clip = |v: f64| v.clamp(0.0, f64::from(limit)) as u32;
            (clip(start), clip(start + f64::from(len)))
        };
        let (x0, x1) = axis(x, w, width);
        let (y0, y1) = axis(y, h, height);
        let mut coverage = Self::placed(Image::new(0, 0), 0, 0);
        coverage.opaque_extent = Some(color::PxRect { x0, y0, x1, y1 });
        coverage
    }

    /// The provider itself can become the coverage buffer.
    fn on_white((mut image, x, y): (Image, u32, u32), kind: MatteKind, size: (u32, u32)) -> Self {
        image.data.par_iter_mut().for_each(|q| {
            let mut p = [1.0; 4];
            apply_matte_pixel(&mut p, *q, kind);
            *q = p;
        });
        if matches!(kind, MatteKind::AlphaInverted | MatteKind::LumaInverted) && (image.width, image.height) != size {
            let mut patch = Self::placed(image, x, y);
            patch.opaque_extent = Some(patch.inverse_extent(size));
            return patch;
        }
        Self::placed(image, x, y).trimmed()
    }

    /// Match trimming a canvas of ones with the stored rectangle pasted
    /// into it. Only a stripe spanning a complete axis can remove an edge.
    fn inverse_extent(&self, (width, height): (u32, u32)) -> color::PxRect {
        let whole = color::PxRect { x0: 0, y0: 0, x1: width, y1: height };
        let (w, h) = (self.image.width, self.image.height);
        let vertical = h == height && (self.x == 0 || self.x + w == width);
        let horizontal = w == width && (self.y == 0 || self.y + h == height);
        let area = u64::from(width) * u64::from(height);
        if !(vertical || horizontal) || u64::from(w) * u64::from(h) < area / 4 {
            return whole;
        }
        // A fully masked stripe has no surviving pixel within its bounds.
        let [l, t, r, b] = self.bounds_by(|p| p[3] != 0.0).unwrap_or([w, h, 0, 0]);
        let mut kept = whole;
        if vertical {
            if self.x == 0 {
                kept.x0 = l;
            } else {
                kept.x1 = self.x + r;
            }
        } else if self.y == 0 {
            kept.y0 = t;
        } else {
            kept.y1 = self.y + b;
        }
        let remaining = u64::from(kept.x1 - kept.x0) * u64::from(kept.y1 - kept.y0);
        if remaining > area - area / 4 { whole } else { kept }
    }

    fn rect(&self) -> color::PxRect {
        self.opaque_extent.unwrap_or(color::PxRect { x0: self.x, y0: self.y, x1: self.x + self.image.width, y1: self.y + self.image.height })
    }

    /// Stored portion of a covered row and its offset in the requested span.
    fn row(&self, y: usize, x: usize, width: usize) -> (usize, &[effectcraft_raster::Px]) {
        let (left, top) = (self.x as usize, self.y as usize);
        let stride = self.image.width as usize;
        let (start, end) = (x.max(left), (x + width).min(left + stride));
        if y < top || y >= top + self.image.height as usize || start >= end {
            return (0, &[]);
        }
        let first = (y - top) * stride + (start - left);
        (start - x, &self.image.data[first..first + (end - start)])
    }

    /// Non-Normal blends receive the adjusted image at rect()'s origin.
    /// Its opaque exterior is already correct without a multiply pass.
    fn multiply(&self, iso: &mut Image) {
        let extent = self.rect();
        let top = self.y.max(extent.y0);
        let bottom = (self.y + self.image.height).min(extent.y1);
        if top >= bottom {
            return;
        }
        iso.rows_mut().skip((top - extent.y0) as usize).take((bottom - top) as usize).for_each(|(j, row)| {
            let (x, masks) = self.row(extent.y0 as usize + j, extent.x0 as usize, row.len());
            for (p, m) in row[x..].iter_mut().zip(masks) {
                for c in p {
                    *c *= m[3];
                }
            }
        });
    }

    /// NaN is not empty, and even subnormal nonzero coverage matters.
    fn bounds_by(&self, covers: impl Fn(&effectcraft_raster::Px) -> bool + Copy + Sync + Send) -> Option<[u32; 4]> {
        self.image
            .data
            .par_chunks(self.image.width.max(1) as usize)
            .enumerate()
            .filter_map(|(y, row)| Some([row.iter().position(covers)? as u32, y as u32, row.iter().rposition(covers)? as u32 + 1, y as u32 + 1]))
            .reduce_with(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])
    }

    /// Drop clear margins only when the smaller image is worth a copy.
    fn trimmed(self) -> Self {
        self.trimmed_by(|p| p[3] != 0.0)
    }

    fn trimmed_by(self, covers: impl Fn(&effectcraft_raster::Px) -> bool + Copy + Sync + Send) -> Self {
        let Some([x0, y0, x1, y1]) = self.bounds_by(covers) else { return Self::placed(Image::new(0, 0), 0, 0) };
        let (w, h) = (x1 - x0, y1 - y0);
        let area = self.image.data.len();
        if w as usize * h as usize > area - area / 4 {
            return self;
        }
        Self::placed(self.image.crop(i64::from(x0), i64::from(y0), w, h), self.x + x0, self.y + y0)
    }
}

/// Called only for stacks already checked by `cache::pointwise`.
fn independent_grade(ctx: &EvalCtx, layer: &Layer) -> bool {
    !layer.switches.effects
        || layer.effects().is_none_or(|fx| {
            fx.groups().filter(|g| g.enabled).all(|g| {
                let effectcraft_project::GroupKind::Effect { effect } = &g.kind else { return false };
                crate::pointwise::independent_channels(effect, || effectcraft_effects::flatten_params(g, &mut |pr| ctx.value(layer, pr)).e("channel"))
            })
        })
}

/// Normal interpolates the two images. Other modes follow Image::blend_from:
/// apply the matte before testing alpha, and opacity afterwards. The two
/// Dissolve modes, which would need coordinates, stay on the whole frame.
fn mix_adjustment(mut below: [f32; 4], adjusted: [f32; 4], mode: BlendMode, opacity: f32, coverage: f32) -> [f32; 4] {
    if mode == BlendMode::Normal {
        let k = coverage * opacity;
        for i in 0..4 {
            below[i] += (adjusted[i] - below[i]) * k;
        }
        return below;
    }
    let source = adjusted.map(|v| v * coverage);
    if source[3] <= 0.0 && !mode.is_stencil() {
        return below;
    }
    effectcraft_color::blend_pixel(mode, below, source.map(|v| v * opacity), 0.5)
}

/// Rows of a canvas to adjust.
struct Band<'a> {
    /// Pixels to a row, and those to change.
    stride: usize,
    cols: std::ops::Range<usize>,
    /// Optional channel table up to the layer blend.
    grade: Option<&'a Channels>,
    /// Coverage and the canvas origin of the selected columns in this band.
    matte: Option<(&'a Coverage, usize, usize)>,
}

/// The colours of some rows. Where a pixel is made of that pixel alone, equal ones become equal
/// ones, and each colour has to be worked out once: photos too have few to a band of rows.
pub(crate) struct Colours<P> {
    /// (some more than once: the places to look for one are few)
    pub(crate) each: Vec<P>,
    /// Which of them each pixel has.
    of: Vec<u32>,
}

/// Places to look for a colour.
const PLACES: usize = 1 << 14;

impl<P: Stored> Colours<P> {
    /// `None`: there are too many to gain by it.
    pub(crate) fn of(rows: &[P], stride: usize, cols: std::ops::Range<usize>) -> Option<Colours<P>> {
        let all = rows.len() / stride * cols.len();
        let first = *rows.get(cols.start)?;
        let bits = all.clamp(2, PLACES).next_power_of_two().ilog2();
        // (each names a colour; the first one until it is used)
        let mut places = vec![0u32; 1 << bits];
        let (mut each, mut of) = (vec![first], Vec::with_capacity(all));
        let (mut last, mut at) = (first, 0);
        for part in rows.chunks(stride).flat_map(|row| row[cols.clone()].chunks(1024)) {
            for p in part {
                if !last.same(*p) {
                    last = *p;
                    let place = &mut places[(p.mixed() >> (32 - bits)) as usize];
                    if !each[*place as usize].same(*p) {
                        *place = each.len() as u32;
                        each.push(*p);
                    }
                    at = *place;
                }
                of.push(at);
            }
            // Don't fill an eighth of a large band on noise. Keep the
            // longer trial for images already showing some repetition.
            let tried = of.len();
            if (tried >= 1024 && each.len() > tried - tried / 64) || (tried >= all / 8 && each.len() > tried / 4 * 3) {
                return None;
            }
        }
        Some(Colours { each, of })
    }

    /// Give the rows what `each` has become.
    pub(crate) fn spread(&self, rows: &mut [P], stride: usize, cols: std::ops::Range<usize>) {
        for (row, of) in rows.chunks_mut(stride).zip(self.of.chunks(cols.len())) {
            for (p, at) in row[cols.clone()].iter_mut().zip(of) {
                *p = self.each[*at as usize];
            }
        }
    }
}

/// A layer ready to composite (see [`Renderer::styled_layer`]).
pub struct StyledLayer {
    /// Exterior style passes (Drop Shadow, Outer Glow, the outside of a Stroke unless it is Normal on a Normal layer or the layer is a stencil or silhouette) with their blend modes.
    pub passes: Vec<(Arc<Buf>, styles::PassBlend)>,
    pub body: Arc<Buf>,
    /// Pre-style pixels (knockout shape).
    pub content: Arc<Buf>,
    /// Styled cache key (the content key when plain).
    pub(crate) key: Option<u64>,
    /// Content cache key.
    ckey: Option<u64>,
    /// No layer styles: composite `body` the usual way.
    pub plain: bool,
    /// The source files the layer's buffers were made of (see [`crate::reads`]).
    pub(crate) files: Arc<crate::reads::ReadFiles>,
}

/// Where a layer buffer lands (see [`Renderer::placement`]).
#[derive(Clone, Debug)]
pub struct Placement {
    /// Buffer pixel → output pixel; several = motion-blur sub-samples (equal weights).
    pub matrices: Vec<Mat3>,
    pub sampling: effectcraft_raster::Sampling,
    /// Dissolve noise seed.
    pub seed: u32,
}

/// The buffers of a styled layer placed at shared motion-blur sub-samples (see
/// [`Renderer::styled_placement`]).
#[derive(Clone, Debug)]
pub struct StyledPlacement {
    pub content: Placement,
    pub passes: Vec<Placement>,
    pub body: Placement,
    pub samples: usize,
}

/// Fade the composited stack once, after averaging all shutter samples.
fn mix_styled(canvas: &mut Image, tmp: &Image, rect: color::PxRect, origin: (u32, u32), channels: [bool; 3], opacity: f32) {
    let (x0, x1) = (rect.x0 as usize, rect.x1 as usize);
    let rows = canvas.data.par_chunks_mut(canvas.width.max(1) as usize).skip(rect.y0 as usize).take((rect.y1 - rect.y0) as usize);
    let src = tmp.data.par_chunks(tmp.width.max(1) as usize).skip((rect.y0 - origin.1) as usize);
    rows.zip(src).for_each(|(row, tmp_row)| {
        for (c, t) in row[x0..x1].iter_mut().zip(&tmp_row[(rect.x0 - origin.0) as usize..]) {
            for i in 0..4 {
                let v = if i < 3 && !channels[i] { c[i] } else { t[i] };
                c[i] += (v - c[i]) * opacity;
            }
        }
    });
}

fn warp_sample(target: &mut Image, buf: &Buf, at: &Placement, sample: usize, mode: BlendMode) {
    let opts = WarpOpts { sampling: at.sampling, opacity: 1.0, mode, seed: at.seed, clip: None };
    composite_warp_changed(target, &buf.img, &at.matrices[sample], &opts, None);
}

/// The exterior passes, bottom first, each composited in its own mode (the outside of a
/// Stroke included, for a Dissolve body drawn over them afterwards).
fn warp_passes(target: &mut Image, st: &StyledLayer, pl: &StyledPlacement, sample: usize) {
    for ((buf, blend), at) in st.passes.iter().zip(&pl.passes) {
        warp_sample(target, buf, at, sample, blend.mode);
    }
}

/// One sub-sample of the stack: the `Own` passes in their modes, then the body in
/// `body_mode`, combined beside the outside of a Stroke where they share a pixel.
/// `scratch` holds the placed body and ring shares; only `rect` of each is cleared or read.
fn warp_stack(
    target: &mut Image,
    st: &StyledLayer,
    pl: &StyledPlacement,
    sample: usize,
    body_mode: BlendMode,
    rect: color::PxRect,
    scratch: &mut (Image, Image),
) {
    let mut beside = None;
    for ((buf, blend), at) in st.passes.iter().zip(&pl.passes) {
        match blend.coverage {
            styles::PassCoverage::Own => warp_sample(target, buf, at, sample, blend.mode),
            styles::PassCoverage::BodyGap => beside = Some((buf, at, blend.mode)),
        }
    }
    match beside {
        Some((buf, at, mode)) => {
            let (body, ring) = scratch;
            clear_rect(body, rect);
            clear_rect(ring, rect);
            warp_sample(body, &st.body, &pl.body, sample, BlendMode::Normal);
            warp_sample(ring, buf, at, sample, BlendMode::Normal);
            styles::blend_beside_body(target, body, ring, body_mode, mode, pl.body.seed, [rect.x0, rect.y0, rect.x1, rect.y1]);
        }
        None => warp_sample(target, &st.body, &pl.body, sample, body_mode),
    }
}

#[inline]
pub(crate) fn matte_factor(q: [f32; 4], kind: MatteKind) -> f32 {
    match kind {
        MatteKind::Alpha => q[3],
        MatteKind::AlphaInverted => 1.0 - q[3],
        MatteKind::Luma => effectcraft_color::luminance(q[0], q[1], q[2]),
        MatteKind::LumaInverted => 1.0 - effectcraft_color::luminance(q[0], q[1], q[2]),
    }
    .clamp(0.0, 1.0)
}

fn apply_matte_pixel(p: &mut [f32; 4], q: [f32; 4], kind: MatteKind) {
    let k = matte_factor(q, kind);
    for c in p.iter_mut() {
        *c *= k;
    }
}

/// A matte is pointwise *after* the warp. Use the consumer's pixel edges
/// directly, leaving all filter taps, mip levels and row origins unchanged.
/// A small or heavily minified matte is cheaper to place independently than
/// to inspect the source for nonfinite values.
pub(super) fn matte_window(size: (u32, u32), area: color::PxRect, pl: &Placement, buf: &Buf, opacity: f32) -> Option<color::PxRect> {
    let pixels = |r: color::PxRect| u64::from(r.x1 - r.x0) * u64::from(r.y1 - r.y0);
    if !area.within(size.0, size.1) || !(0.0..=1.0).contains(&opacity) || pl.matrices.iter().any(|m| !m.is_affine()) {
        return None;
    }
    let landing = pixels(checked_landing(pl, buf, size)?);
    if landing == 0 || pixels(area) > landing / 4 || (buf.img.data.len() as u64).div_ceil(2) > landing {
        return None;
    }
    // Finite alone is insufficient: e.g. a difference between opposite
    // f32 extremes overflows in bilerp. Leave ample headroom for box sums,
    // 16 cubic taps, weighted shutter accumulation and conversion to luma.
    let bounded = |p: &effectcraft_raster::Px| p.iter().all(|v| v.abs() <= 65536.0);
    let data = &buf.img.data;
    let safe = if data.len() < 16384 { data.iter().all(bounded) } else { data.par_chunks(4096).all(|chunk| chunk.iter().all(bounded)) };
    safe.then_some(area)
}

/// A NaN matte factor turns even transparent black into NaNs. Check the matte's
/// written region only if it extends beyond the isolated layer.
fn matte_bounds_safe(matte: &Image, [l, t, r, b]: [u32; 4], [x0, y0, x1, y1]: [u32; 4], kind: MatteKind) -> bool {
    if l >= r || t >= b || (l >= x0 && t >= y0 && r <= x1 && b <= y1) {
        return true;
    }
    (t..b).into_par_iter().all(|y| {
        let i = y as usize * matte.width as usize;
        let safe = |a: u32, b: u32| matte.data[i + a as usize..i + b as usize].iter().all(|&p| !matte_factor(p, kind).is_nan());
        if (y0..y1).contains(&y) { safe(l, x0.clamp(l, r)) && safe(x1.clamp(l, r), r) } else { safe(l, r) }
    })
}

/// A zero matte must leave an alpha the final blend can skip. Reject
/// nonfinite or out-of-range coverage before skipping any source samples.
/// Keep coordinate arithmetic finite even at the largest u32 canvas size.
fn finite_warp_alpha(pl: &Placement, img: &Image) -> bool {
    let bounded = |m: &Mat3| m.is_affine() && m.0.iter().flatten().all(|v| v.abs() <= f64::MAX / (8.0 * f64::from(u32::MAX)));
    pl.matrices.iter().all(|m| bounded(m) && m.inverse().as_ref().is_some_and(bounded)) && img.data.par_iter().all(|p| (0.0..=1.0).contains(&p[3]))
}

/// Zero `rect` of `img` (scratch that is only drawn inside `rect`).
fn clear_rect(img: &mut Image, rect: color::PxRect) {
    let (w, x0, x1) = (img.width as usize, rect.x0 as usize, rect.x1 as usize);
    for y in rect.y0 as usize..rect.y1 as usize {
        img.data[y * w + x0..y * w + x1].fill([0.0; 4]);
    }
}

/// Clear the layer's knockout: what lies below the content's coverage. `k` is scratch for that
/// coverage; it is only ever drawn inside `rect`, so only `rect` is cleared.
fn knock_out(img: &mut Image, content: &Buf, at: &Placement, sample: usize, k: &mut Image, rect: color::PxRect) {
    let (w, x0, x1) = (img.width as usize, rect.x0 as usize, rect.x1 as usize);
    clear_rect(k, rect);
    warp_sample(k, content, at, sample, BlendMode::Normal);
    for y in rect.y0 as usize..rect.y1 as usize {
        let row = y * w;
        img.data[row + x0..row + x1].par_iter_mut().zip(k.data[row + x0..row + x1].par_iter()).for_each(|(p, q)| {
            let keep = 1.0 - q[3].clamp(0.0, 1.0);
            for c in p.iter_mut() {
                *c *= keep;
            }
        });
    }
}

/// The canvas pixels a styled layer's stack can change at any sub-sample: the union of where its
/// buffers land (the content too, when it knocks out). A stencil mode clears what lies outside
/// the layer, so then the whole canvas.
pub(crate) fn styled_rect(layer: &Layer, st: &StyledLayer, pl: &StyledPlacement, knockout: bool, w: u32, h: u32) -> color::PxRect {
    let full = color::PxRect { x0: 0, y0: 0, x1: w, y1: h };
    if layer.blend_mode.is_stencil() || st.passes.iter().any(|(_, b)| b.mode.is_stencil()) {
        return full;
    }
    let mut r = land_rect(&pl.body, &st.body, w, h);
    for ((buf, _), at) in st.passes.iter().zip(&pl.passes) {
        r = join_rect(r, land_rect(at, buf, w, h));
    }
    if knockout {
        r = join_rect(r, land_rect(&pl.content, &st.content, w, h));
    }
    r
}

/// Canvas pixels (of `w` × `h`) that `buf` may cover at any of `at`'s sub-samples.
pub(crate) fn land_rect(at: &Placement, buf: &Buf, w: u32, h: u32) -> color::PxRect {
    checked_landing(at, buf, (w, h)).unwrap_or(color::PxRect { x0: 0, y0: 0, x1: w, y1: h })
}

/// Half-open raster edges, including the last partial pixel at odd dimensions.
/// Clip *each* sample before union so a jump between opposite offscreen
/// edges does not add the entire span to the quantization or damage pass.
fn checked_landing(at: &Placement, buf: &Buf, (w, h): (u32, u32)) -> Option<color::PxRect> {
    let (bw, bh) = (f64::from(buf.img.width), f64::from(buf.img.height));
    let mut r = color::PxRect { x0: 0, y0: 0, x1: 0, y1: 0 };
    for m in &at.matrices {
        let mut bounds = effectcraft_geom::Rect::EMPTY;
        let [a, b, c] = m.0[2];
        for (x, y) in [(0.0, 0.0), (bw, 0.0), (0.0, bh), (bw, bh)] {
            // The homogeneous divisor is linear. Four positive values rule
            // out a horizon inside. Reject NaN before min/max can hide it.
            let divisor = a * x + b * y + c;
            let p = m.apply(vec2(x, y));
            if !divisor.is_finite() || divisor <= 0.0 || !p.x.is_finite() || !p.y.is_finite() {
                return None;
            }
            bounds.include(p);
        }
        // Retain the original raster margin and round out before clipping.
        let sample = color::PxRect::covering(bounds.x0, bounds.y0, bounds.x1, bounds.y1, 3.0)?;
        r = join_rect(r, sample.clamp_to(w, h));
    }
    Some(r)
}

/// The bounding rectangle of two rectangles (an empty one adds nothing).
pub(crate) fn join_rect(a: color::PxRect, b: color::PxRect) -> color::PxRect {
    if a.x0 >= a.x1 || a.y0 >= a.y1 {
        return b;
    }
    if b.x0 >= b.x1 || b.y0 >= b.y1 {
        return a;
    }
    color::PxRect { x0: a.x0.min(b.x0), y0: a.y0.min(b.y0), x1: a.x1.max(b.x1), y1: a.y1.max(b.y1) }
}

#[derive(Clone, Copy)]
enum Backdrop<'a> {
    Canvas(&'a Image),
    Clear(u32, u32),
}

/// Draw a complete pose directly for a still. For a shutter, accumulate
/// only the requested rectangle into the result, leaving the original
/// backdrop outside it even if a warp draws past the damage clip.
fn average_samples(backdrop: Backdrop<'_>, samples: usize, rect: color::PxRect, draw: impl Fn(usize, &mut Image)) -> Image {
    let mut sample = match backdrop {
        Backdrop::Canvas(img) => img.clone(),
        Backdrop::Clear(w, h) => Image::new(w, h),
    };
    if samples <= 1 {
        draw(0, &mut sample);
        return sample;
    }
    if rect.x0 >= rect.x1 || rect.y0 >= rect.y1 {
        return sample;
    }
    let w = sample.width as usize;
    let cols = rect.x0 as usize..rect.x1 as usize;
    let rows = rect.y0 as usize * w..rect.y1 as usize * w;
    let mut out = Image::new(sample.width, sample.height);
    if let Backdrop::Canvas(img) = backdrop {
        out.data[..rows.start].copy_from_slice(&img.data[..rows.start]);
        out.data[rows.end..].copy_from_slice(&img.data[rows.end..]);
        if cols.len() < w {
            out.data[rows.clone()].par_chunks_mut(w).zip(img.data[rows.clone()].par_chunks(w)).for_each(|(dst, src)| {
                dst[..cols.start].copy_from_slice(&src[..cols.start]);
                dst[cols.end..].copy_from_slice(&src[cols.end..]);
            });
        }
    }
    let k = 1.0 / samples as f32;
    for i in 0..samples {
        draw(i, &mut sample);
        out.data[rows.clone()].par_chunks_mut(w).zip(sample.data[rows.clone()].par_chunks_mut(w)).enumerate().for_each(|(j, (dst, src))| {
            let span = &mut src[cols.clone()];
            // Plain summation retains colour under zero alpha. Restore
            // the pose buffer while its row is hot, except after the last.
            for (a, p) in dst[cols.clone()].iter_mut().zip(span.iter()) {
                for c in 0..4 {
                    a[c] += p[c] * k;
                }
            }
            if i + 1 < samples {
                match backdrop {
                    Backdrop::Canvas(img) => {
                        let start = rows.start + j * w + cols.start;
                        span.copy_from_slice(&img.data[start..start + cols.len()]);
                    }
                    Backdrop::Clear(..) => span.fill([0.0; 4]),
                }
            }
        });
    }
    out
}

/// A whole-pixel translation covering every destination sample.
fn covers_canvas(m: &Mat3, [w, h]: [u32; 2], (width, height): (u32, u32)) -> bool {
    let spans = |at: f64, size: u32, canvas: u32| at <= 0.0 && at + f64::from(size) >= f64::from(canvas);
    m.is_affine() && whole_pixel_shift(m) && spans(m.0[0][2], w, width) && spans(m.0[1][2], h, height)
}

/// A move by whole pixels and nothing else.
fn whole_pixel_shift(m: &Mat3) -> bool {
    let k = &m.0;
    let whole = |v: f64| v.is_finite() && v == v.round();
    k[0][0] == 1.0 && k[1][1] == 1.0 && k[0][1] == 0.0 && k[1][0] == 0.0 && whole(k[0][2]) && whole(k[1][2])
}

/// The part of `footprint` a warp actually changed (`drawn`, see [`composite_warp_changed`]):
/// pixels it left alone are still quantised.
fn narrow(footprint: Region, drawn: Option<[u32; 4]>) -> Region {
    let Some([x0, y0, x1, y1]) = drawn else { return footprint };
    if x0 >= x1 || y0 >= y1 {
        return Region::Empty;
    }
    let r = color::PxRect { x0, y0, x1, y1 };
    match footprint {
        Region::Empty => Region::Empty,
        Region::Full => Region::Rect(r),
        Region::Rect(f) => {
            let q = color::PxRect { x0: r.x0.max(f.x0), y0: r.y0.max(f.y0), x1: r.x1.min(f.x1), y1: r.y1.min(f.y1) };
            if q.x0 >= q.x1 || q.y0 >= q.y1 { Region::Empty } else { Region::Rect(q) }
        }
    }
}

#[test]
fn offset_matte_spans_match_transparent_exterior_sampling() {
    let empty = Image::new(0, 0);
    let mut provider = Image::filled(7, 5, [0.13, 0.35, 0.29, 0.43]);
    provider.set(2, 1, [0.7, 0.24, 0.0, 0.0]);
    provider.set(4, 3, [0.0, f32::NAN, 0.0, 0.8]);
    let mut source = Image::filled(9, 7, [-0.5, -0.0, 0.2, 0.7]);
    source.set(0, 0, [f32::INFINITY, -0.25, 0.0, f32::NAN]);
    for kind in [MatteKind::Alpha, MatteKind::Luma, MatteKind::AlphaInverted, MatteKind::LumaInverted] {
        for (mx, my, matte) in [(0, 0, &provider), (3, 4, &provider), (6, 5, &provider), (11, 0, &provider), (0, 10, &provider), (4, 4, &empty)] {
            let mut actual = source.clone();
            Renderer::apply_landed_matte(&mut actual, (2, 3), (matte.clone(), mx, my), kind);
            for (i, (&p, &got)) in source.data.iter().zip(&actual.data).enumerate() {
                let x = (i % 9) as i64 + 2 - i64::from(mx);
                let y = (i / 9) as i64 + 3 - i64::from(my);
                let mut expected = p;
                apply_matte_pixel(&mut expected, matte.get(x, y), kind);
                for (a, b) in got.into_iter().zip(expected) {
                    assert!(a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan()), "{kind:?}, matte at {mx},{my}, pixel {i}");
                }
            }
        }
    }
}

#[test]
fn empty_positive_matte_must_still_multiply_nonfinite_source_alpha() {
    use effectcraft_project::{ItemId, Project, build};
    use effectcraft_time::FrameRate;

    let mut project = Project::default();
    let comp = Comp::new(41, 23, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
    let mut provider = build::layer(&mut project, &comp, "Inactive", LayerSource::Shape, (0, 0), None);
    provider.in_point = comp.frame_duration();
    let ctx = EvalCtx::new(&project, ItemId(1), &comp, Tick::ZERO);
    let renderer = Renderer::new(&project, &crate::NoFootage, Default::default());
    let pl = Placement { matrices: vec![Mat3::IDENTITY], sampling: effectcraft_raster::Sampling::Bilinear, seed: 0 };
    let mut source = Buf { img: Image::filled(41, 23, [0.25, 0.5, 0.75, 1.0]), offset: [0.0; 2], scale: 1.0 };
    for kind in [MatteKind::Alpha, MatteKind::Luma] {
        let draw = |buf: &Buf| renderer.matte_crop(&ctx, (&provider, kind), &pl, buf, (41, 23));
        assert!(draw(&source).0.is_empty());
        source.img.set(38, 19, [0.0, 0.0, 0.0, f32::NAN]);
        let (img, x, y) = draw(&source);
        assert!(img.get(38 - i64::from(x), 19 - i64::from(y))[3].is_nan());
        source.img.set(38, 19, [1.0; 4]);
    }
}

#[test]
fn inverse_edge_stripes_match_expanded_coverage_and_trim_before_mixing() {
    let size = (19, 13);
    for (x, y, w, h) in [(0, 0, 8, 13), (11, 0, 8, 13), (0, 0, 19, 7), (0, 6, 19, 7), (3, 0, 8, 13), (0, 12, 19, 1)] {
        for residual in [None, Some(0.75), Some(f32::NAN)] {
            let mut provider = Image::filled(w, h, [1.0; 4]);
            if let Some(a) = residual {
                let i = if x == 0 { w - 1 } else { 0 };
                let j = if y == 0 { h - 1 } else { 0 };
                provider.set(i, j, [a; 4]);
            }
            let mut full = Image::filled(size.0, size.1, [1.0; 4]);
            for j in 0..h {
                for i in 0..w {
                    let q = provider.get(i.into(), j.into());
                    full.set(x + i, y + j, [1.0 - q[3]; 4]);
                }
            }
            let expected = Coverage::placed(full, 0, 0).trimmed();
            let sparse = Coverage::on_white((provider, x, y), MatteKind::AlphaInverted, size);
            let r = expected.rect();
            assert_eq!(sparse.rect(), r);
            assert_eq!(sparse.image.data.len(), (w * h) as usize);
            let mut scaled = Image::filled(r.x1 - r.x0, r.y1 - r.y0, [1.0; 4]);
            sparse.multiply(&mut scaled);
            let mut mixed = Image::new(scaled.width, scaled.height);
            for (j, row) in mixed.data.chunks_mut(mixed.width as usize).enumerate() {
                let source = vec![[1.0; 4]; row.len()];
                mix_covered_row(row, &source, Some((&sparse, r.y0 as usize + j)), r.x0 as usize, |p, a, k| *p = a.map(|v| v * k));
            }
            for actual in [&mixed, &scaled] {
                for (p, q) in actual.data.iter().zip(&expected.image.data) {
                    assert!(p[3] == q[3] || (p[3].is_nan() && q[3].is_nan()), "{x} {y} {w} {h} {residual:?}");
                }
            }
        }
    }
}
