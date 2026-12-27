//! Disposable, job-local advice. No reference picture or codec state lives here.

mod search;

use effectcraft_project::render_queue::{Channels, FieldRender, OutputFormat, RenderSettings, WebmVideoCodec};
use effectcraft_project::{AutoOrient, Comp, FrameBlend, GroupKind, ItemKind, Layer, LayerSource, Property, Renderer, Value};
use effectcraft_time::Tick;
pub(crate) use search::Region;

use super::{Arc, Cx, Frame420, Packet, Pixels, PxRect, Result, VideoEncoder};
use crate::content::{Class, Classes, Timeline};

/// One source observation and a bounded set of optional search regions.
/// The evidence for the spatial probe is independent of the timeline model.
#[derive(Clone, Debug)]
pub(crate) struct Priors {
    pub index: u64,
    pub size: (u32, u32),
    pub source: Option<SolidPrior>,
    pub repeated_rows: Option<Confidence>,
    /// Candidate for comparing all three HEVC input planes at native depth.
    pub still_input: bool,
    pub search: Vec<Region>,
}

impl Priors {
    /// A renderer-owned allocation is evidence about input conversion only.
    /// The encoder must compare its identity with the source of its scratch.
    pub(crate) fn shared<'a>(&self, pixels: &'a Pixels, index: u64, size: (u32, u32)) -> Option<&'a Arc<Frame420>> {
        match pixels {
            Pixels::Held420(shared) if self.index == index && self.size == size => Some(shared),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Confidence {
    Sampled,
    Analytic,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SolidPrior {
    pub layer: effectcraft_project::LayerId,
    pub region: Option<PxRect>,
    /// Relative to the preceding display sample, never to an inferred codec reference.
    pub transition: Option<Transition>,
    /// Suggested bias within the visible graphic only.
    pub qp_delta: Option<i8>,
    pub confidence: Confidence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Transition {
    PossibleCut,
    Still,
    /// Current to previous displacement, in quarter pixels.
    Motion {
        dx: i16,
        dy: i16,
    },
}

impl Transition {
    fn between(previous: [f64; 2], current: [f64; 2]) -> Option<Self> {
        if previous == current {
            return Some(Self::Still);
        }
        // A rounded vector can look chroma-aligned even when the actual
        // translation is fractional and both covering boxes happen to fit.
        let component = |delta: f64| (delta.abs() <= 64.0 && (delta * 4.0).fract() == 0.0).then_some((delta * 4.0) as i16);
        let dx = component(previous[0] - current[0])?;
        let dy = component(previous[1] - current[1])?;
        Some(Self::Motion { dx, dy })
    }
}

struct Translation<'a> {
    comp: &'a Comp,
    settings: &'a RenderSettings,
    layer: &'a Layer,
    position: &'a Property,
    anchor: [f64; 2],
    extent: (u32, u32),
}

impl<'a> Translation<'a> {
    fn new(job: &'a Cx<'_>, comp: &'a Comp, size: (u32, u32)) -> Option<Self> {
        if !std::ptr::eq(job.comp()?, comp)
            || comp.layers.len() != 1
            || comp.renderer != Renderer::Classic3D
            || comp.essential.is_some()
            || comp.pixel_aspect != 1.0
            || size != (comp.width, comp.height)
            || job.settings.effective_scale(comp) != 1.0
            || job.settings.field_render != FieldRender::Off
            || job.output.resize.enabled
            || job.output.crop.enabled
            || job.project.item(job.job.comp)?.proxy.is_some()
        {
            return None;
        }
        let layer = comp.layers.first()?;
        let LayerSource::Solid { item } = layer.source else { return None };
        let item = job.project.item(item)?;
        let ItemKind::Solid(solid) = &item.kind else { return None };
        let sw = &layer.switches;
        if item.proxy.is_some()
            || solid.pixel_aspect != 1.0
            || solid.width == 0
            || solid.height == 0
            || !solid.color.iter().all(|c| (0.0..=1.0).contains(c))
            || !layer.stretch.is_finite()
            || layer.stretch == 0.0
            || !sw.video
            || sw.guide
            || sw.adjustment
            || sw.collapse
            || sw.motion_blur
            || sw.frame_blend != FrameBlend::Off
            || layer.is_3d()
            || layer.parent.is_some()
            || layer.track_matte.is_some()
            || layer.auto_orient != AutoOrient::Off
            || layer.blend_mode != Default::default()
            || layer.preserve_transparency
            || layer.environment
            || layer.environment_background
        {
            return None;
        }
        let (position, anchor) = Self::plain_transform(layer)?;
        Some(Self { comp, settings: job.settings, layer, position, anchor, extent: (solid.width, solid.height) })
    }

    fn plain_transform(layer: &Layer) -> Option<(&Property, [f64; 2])> {
        if !matches!(layer.props.kind, GroupKind::Plain) || layer.props.children.len() > 4 {
            return None;
        }
        let tr = layer.transform()?;
        if tr.children.len() != 8 {
            return None;
        }
        for node in &layer.props.children {
            let group = node.as_group()?;
            if !matches!(group.kind, GroupKind::Plain) {
                return None;
            }
            match group.match_id.as_str() {
                "transform" if std::ptr::eq(group, tr) => {}
                "masks" | "effects" if group.children.is_empty() => {}
                "materialOptions" => {
                    if group.children.len() > 9 || !group.children.iter().all(|n| n.as_prop().is_some_and(|p| p.expr.is_none() && p.keys.is_empty())) {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        // Require the standard eight properties. No separated axes or alternate transforms.
        let fixed = |name: &str| tr.get(name).filter(|p| p.expr.is_none() && p.keys.is_empty()).map(|p| &p.value);
        let &Value::Vec3([ax, ay, _]) = fixed("anchor")? else { return None };
        let position = tr.get("position")?;
        if !ax.is_finite()
            || !ay.is_finite()
            || position.expr.is_some()
            || position.keys.len() > 4096
            || !matches!(position.value, Value::Vec3(_))
            || !position.keys.iter().all(|k| !k.muted && matches!(k.value, Value::Vec3(_)))
            || fixed("scale")? != &Value::Vec3([100.0; 3])
            || fixed("orientation")? != &Value::Vec3([0.0; 3])
            || fixed("opacity")? != &Value::Scalar(100.0)
            || ["rotation", "rotationX", "rotationY"].iter().any(|id| fixed(id) != Some(&Value::Scalar(0.0)))
        {
            return None;
        }
        Some((position, [ax, ay]))
    }

    fn sample(&self, index: u64) -> Option<(bool, [f64; 2])> {
        let t = self.settings.frame_time(self.comp, index);
        let Value::Vec3([x, y, _]) = self.position.value_at(self.layer.layer_time(t)) else { return None };
        (x.is_finite() && y.is_finite()).then(|| (self.layer.is_active_at(t), [x, y]))
    }

    fn footprint(&self, position: [f64; 2]) -> Option<PxRect> {
        let x = position[0] - self.anchor[0];
        let y = position[1] - self.anchor[1];
        let mut r = PxRect::covering(x, y, x + f64::from(self.extent.0), y + f64::from(self.extent.1), 0.0)?;
        r.x1 = r.x1.min(self.comp.width);
        r.y1 = r.y1.min(self.comp.height);
        (r.x0 < r.x1 && r.y0 < r.y1).then_some(r)
    }

    fn prior(&self, index: u64) -> Option<(SolidPrior, Option<PxRect>)> {
        let (active, position) = self.sample(index)?;
        let region = active.then(|| self.footprint(position)).flatten();
        let prior = index.checked_sub(1).and_then(|i| self.sample(i));
        let before = prior.filter(|(visible, _)| *visible).and_then(|(_, p)| self.footprint(p));
        let transition = prior.and_then(|(was_active, previous)| {
            if was_active != active {
                Some(Transition::PossibleCut)
            } else if region.is_some() {
                Transition::between(previous, position)
            } else {
                None
            }
        });
        let source = SolidPrior { layer: self.layer.id, region, transition, qp_delta: region.map(|_| -1), confidence: Confidence::Analytic };
        Some((source, before))
    }
}

struct StillInput<'a> {
    spans: crate::cert::still::StillSpans<'a>,
    bits: u8,
    settings: &'a RenderSettings,
    comp: &'a Comp,
    count: u64,
    interval: std::sync::Mutex<std::ops::Range<Tick>>,
}

impl<'a> StillInput<'a> {
    fn new(job: &'a Cx<'_>, comp: &'a Comp) -> Option<Self> {
        if job.options.staged_timeline || !comp.width.is_multiple_of(2) || !comp.height.is_multiple_of(2) {
            return None;
        }
        let bits = job.output.codec.profile.bit_depth();
        let spans = match bits {
            8 => crate::cert::still::StillSpans::new(job.job, comp)?,
            10 => crate::cert::still::StillSpans::for_deep_comparison(job.job, comp)?,
            _ => return None,
        };
        let count = job.settings.frame_count(comp);
        Some(Self { spans, bits, settings: job.settings, comp, count, interval: std::sync::Mutex::new(Tick::ZERO..Tick::ZERO) })
    }

    fn candidate(&self, pixels: &Pixels, index: u64) -> bool {
        let (w, h) = (self.comp.width, self.comp.height);
        let frame = match pixels {
            Pixels::Hevc10(p) => return self.bits == 10 && p.fits(w, h) && self.covers(index),
            Pixels::Yuv420(_, f) => f,
            Pixels::Held420(f) => f.as_ref(),
            _ => return false,
        };
        matches!((self.bits, frame), (8, Frame420::Bits8(_)) | (10, Frame420::Bits10(_))) && frame.fits(w, h) && self.covers(index)
    }

    fn covers(&self, index: u64) -> bool {
        if index == 0 || index >= self.count {
            return false;
        }
        // The next trim or transform event is exclusive, even when the
        // two cards on either side happen to have the same appearance.
        let previous = self.settings.frame_time(self.comp, index - 1);
        let now = self.settings.frame_time(self.comp, index);
        if previous >= now {
            return false;
        }
        // A worker can jump backwards between cards. Cache both ends of a
        // certified interval and never wait on another lane to read it.
        let cached = self.interval.try_lock().ok();
        if let Some(span) = cached.as_deref().filter(|span| span.contains(&previous)) {
            return now < span.end;
        }
        let Some(span) = self.spans.interval(previous) else { return false };
        let covered = now < span.end;
        if let Some(mut slot) = cached
            && !span.is_empty()
        {
            *slot = span;
        }
        covered
    }
}

pub(crate) struct Producer<'a> {
    size: (u32, u32),
    pair_content: Option<Timeline>,
    translation: Option<Translation<'a>>,
    still: Option<StillInput<'a>>,
    search_job: Option<&'a crate::Job<'a>>,
    saliency: Option<crate::cert::saliency::Plan<'a>>,
}

impl<'a> Producer<'a> {
    pub fn new(job: &'a Cx<'_>, comp: &'a Comp, size: (u32, u32)) -> Option<Self> {
        if cfg!(target_arch = "wasm32") || !std::env::var("EFFECTCRAFT_ENCODER_PRIORS").is_ok_and(|v| v == "1") {
            return None;
        }
        Self::enabled(job, comp, size)
    }

    fn enabled(job: &'a Cx<'_>, comp: &'a Comp, size: (u32, u32)) -> Option<Self> {
        let hevc = job.output.format == OutputFormat::Hevc
            && job.output.channels == Channels::Rgb
            && job.options.hardware.is_none()
            && size == (comp.width, comp.height)
            && std::ptr::eq(job.comp()?, comp);
        // Main10 has no widening scratch. Only the fixed-reference encoder
        // consumes its comparison requests.
        let still = if hevc
            && (job.output.codec.profile.bit_depth() == 8
                || (job.options.kept.is_none()
                    && job.output.codec.rate_control == effectcraft_project::render_queue::RateControlMode::Quality
                    && std::env::var("EFFECTCRAFT_HEVC_STILLS").as_deref() == Ok("1")))
        {
            StillInput::new(job, comp)
        } else {
            None
        };
        let search_job = hevc.then_some(job.job).filter(|_| crate::hevc_av1::render_hints_available());
        if hevc && search_job.is_none() {
            log::debug!(target: "effectcraft_export", "HEVC search priors declined=unsupported qp=unchanged");
        }
        // Only VP9 alpha takes RGBA input through the two-row verifier.
        let pairs = job.output.format == OutputFormat::WebM
            && job.output.webm_codec == WebmVideoCodec::Vp9
            && job.output.channels == Channels::Rgba
            && size.1 >= 4
            && size.1.is_multiple_of(2);
        let translation = Translation::new(job, comp, size);
        let report = log::log_enabled!(target: "effectcraft_export", log::Level::Debug);
        let analyze = pairs || report || (search_job.is_some() && translation.is_none());
        let content = if analyze { Timeline::compile(job.job) } else { None };
        if report {
            if let Some(timeline) = &content {
                for segment in timeline.segments() {
                    log::debug!(target: "effectcraft_export", "prior content start={} end={} classes={:?}",
                        segment.frames.start, segment.frames.end, segment.classes);
                }
            } else {
                log::debug!(target: "effectcraft_export", "prior content unavailable");
            }
        }
        // Both analytic walkers validate the entire layer stack, including
        // trimmed layers. Neither accepts footage or a noise generator. A
        // single such segment saves retrying both walks on every picture.
        // Missing evidence keeps the ordinary checks and the solid fast path.
        let search_job = search_job.filter(|_| {
            translation.is_some()
                || content
                    .as_ref()
                    .is_none_or(|timeline| !timeline.segments().iter().any(|s| s.classes.contains(Class::Footage) || s.classes.contains(Class::Noise)))
        });
        let saliency = search_job.filter(|_| std::env::var("EFFECTCRAFT_SALIENCY_ROI").as_deref() == Ok("1")).and_then(crate::cert::saliency::Plan::new);
        let pair_content = content.filter(|_| pairs);
        Some(Self { size, pair_content, translation, still, search_job, saliency })
    }

    pub(crate) fn for_frame(&self, pixels: &Pixels, index: u64) -> Option<Priors> {
        let (source, before) = self.translation.as_ref().and_then(|model| model.prior(index)).unzip();
        let screen_pairs = self.pair_content.as_ref().and_then(|timeline| timeline.at(index)).map(Classes::screen_only);
        let repeated_rows = match pixels {
            Pixels::Rgba(bytes) if probe(bytes, self.size, screen_pairs) => Some(Confidence::Sampled),
            _ => None,
        };
        let mut search = search::plane(self, index, source.zip(before.flatten()));
        if index > 0
            && search.is_empty()
            && let Some(plan) = &self.saliency
        {
            search::protect(plan, pixels, self.size, index, &mut search);
        }
        let still_input = self.still.as_ref().is_some_and(|plan| plan.candidate(pixels, index));
        let hints = Priors { index, size: self.size, source, repeated_rows, still_input, search };
        if let Some(s) = hints.source {
            log::trace!(target: "effectcraft_export", "prior index={index} layer={:?} region={:?} transition={:?} qp_delta={:?} confidence={:?}",
                s.layer, s.region, s.transition, s.qp_delta, s.confidence);
        }
        (still_input || source.is_some() || repeated_rows.is_some() || !hints.search.is_empty() || matches!(pixels, Pixels::Held420(_))).then_some(hints)
    }
}

/// WebM AV1 has no search hint input. Keep the same advisory trait boundary
/// as MP4 and distinguish delivery to the adapter from use by the codec.
pub(crate) fn submit_av1(producer: Option<&Producer<'_>>, encoder: &mut dyn VideoEncoder, pixels: &Pixels, index: u64) -> Result<Vec<Packet>> {
    let Some(producer) = producer else { return encoder.encode(pixels, index) };
    let hints = av1_hints(producer, pixels, index);
    encoder.encode_with_priors(pixels, index, hints.as_ref())
}

fn av1_hints(producer: &Producer<'_>, pixels: &Pixels, index: u64) -> Option<Priors> {
    let hints = producer.for_frame(pixels, index);
    if hints.as_ref().is_some_and(|h| h.source.is_some()) {
        log::debug!(target: "effectcraft_export", "WebM AV1 search prior index={index} declined=unsupported");
    }
    hints
}

pub(crate) fn submit_av1_shared(producer: Option<&Producer<'_>>, encoder: &mut dyn VideoEncoder, pixels: &Arc<Pixels>, index: u64) -> Result<Vec<Packet>> {
    let hints = producer.and_then(|p| av1_hints(p, pixels, index));
    encoder.encode_shared(pixels, index, hints.as_ref())
}

pub(crate) fn submit_av1_gop(producer: Option<&Producer<'_>>, encoder: &mut dyn VideoEncoder, pixels: &Pixels, index: u64) -> Result<(Vec<Packet>, usize)> {
    if producer.is_none() {
        return super::encode_gop_frame(encoder, pixels, index);
    }
    submit_av1(producer, encoder, pixels, index).map(super::gop_packets)
}

pub(super) fn submit_shared(producer: Option<&Producer<'_>>, encoder: &mut dyn VideoEncoder, pixels: &Arc<Pixels>, index: u64) -> Result<Vec<Packet>> {
    let hints = producer.and_then(|p| p.for_frame(pixels, index));
    encoder.encode_shared(pixels, index, hints.as_ref())
}

pub(super) fn submit(producer: Option<&Producer<'_>>, encoder: &mut dyn VideoEncoder, pixels: &Pixels, index: u64) -> Result<Vec<Packet>> {
    let Some(producer) = producer else { return encoder.encode(pixels, index) };
    let hints = producer.for_frame(pixels, index);
    encoder.encode_with_priors(pixels, index, hints.as_ref())
}

fn stride(bytes: &[u8], (w, h): (u32, u32)) -> Option<usize> {
    let row = (w as usize).checked_mul(4)?;
    (row != 0 && h > 1 && row.checked_mul(h as usize)? == bytes.len()).then_some(row)
}

fn probe(bytes: &[u8], size: (u32, u32), screen_pairs: Option<bool>) -> bool {
    let Some(row) = stride(bytes, size) else { return false };
    let n = row.min(64);
    if let Some(screen) = screen_pairs {
        if size.1 < 4 || !size.1.is_multiple_of(2) {
            return false;
        }
        // Screen graphics often have long blank margins. Try a central pair
        // first. For texture, try the adjacent pair while the rows are hot.
        // A and B may differ in ABAB. The consumer still compares every byte.
        let other = if screen { size.1 as usize / 4 } else { 1 };
        let offset = 2 * other * row;
        let x = (row - n) / 2;
        return [x, x + row].into_iter().all(|i| bytes[i..i + n] == bytes[offset + i..offset + i + n]);
    }
    let first = &bytes[..n];
    first == &bytes[row..row + n] || first == &bytes[bytes.len() - row..][..n]
}

/// Keep the last row of the matching prefix as the representative and the
/// entire middle. Only rows byte-identical to that representative are omitted.
pub(super) fn conversion_rows(bytes: &[u8], size: (u32, u32)) -> Option<std::ops::Range<usize>> {
    let row = stride(bytes, size)?;
    let first = &bytes[..row];
    let rest = bytes[row..].chunks_exact(row);
    let start = rest.clone().take_while(|r| *r == first).count();
    let height = size.1 as usize;
    let bottom = rest.rev().take(height - start - 1).take_while(|r| *r == first).count();
    (start > 0 || bottom > 0).then_some(start..height - bottom)
}

#[cfg(test)]
mod tests {
    use super::probe;

    #[test]
    fn deep_comparison_never_grants_a_byte_render_hold_and_rejects_a_trim() {
        use super::{Arc, Cx, Frame420, Pixels, StillInput};
        use effectcraft_project::render_queue::{CodecProfile, OutputFormat, OutputModule, RenderSettings};
        use effectcraft_project::{BitDepth, Comp, ItemKind, LayerSource, Project, Solid, build};
        use effectcraft_raster::yuv::Planes;
        use effectcraft_time::FrameRate;

        let mut project = Project::default();
        let rate = FrameRate::FPS_25;
        let mut comp = Comp::new(16, 16, rate, rate.tick_of(6));
        let solid = Solid { width: 16, height: 16, pixel_aspect: 1.0, color: [0.25; 3] };
        let item = project.add_item("Grey", Default::default(), None, ItemKind::Solid(solid));
        let mut card = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (16, 16), None);
        card.in_point = rate.tick_of(2);
        comp.layers.push(card);
        let id = project.add_item("Cards", Default::default(), None, ItemKind::Comp(comp.into()));
        let mut output = OutputModule::for_format(OutputFormat::Hevc);
        output.codec.profile = CodecProfile::Main10;
        let p = Pixels::Hevc10(Arc::new(Planes { y: vec![513; 256], u: vec![510; 64], v: vec![511; 64] }));
        let bytes = Pixels::Held420(Arc::new(Frame420::Bits8(Planes { y: vec![128; 256], u: vec![127; 64], v: vec![127; 64] })));
        for depth in [BitDepth::Bpc16, BitDepth::Bpc32] {
            project.settings.bit_depth = depth;
            let job = crate::Job {
                project: &project,
                comp: id,
                settings: &RenderSettings::default(),
                output: &output,
                path: "cards.mp4",
                expr: None,
                footage: &effectcraft_render::NoFootage,
                accel: None,
                nested_switches: true,
                sink: None,
                options: Default::default(),
            };
            let cx = Cx::new(&job);
            let comp = cx.comp().unwrap();
            let plan = StillInput::new(&cx, comp).unwrap();
            assert!(plan.candidate(&p, 3));
            assert!(!plan.candidate(&p, 2));
            assert!(!plan.candidate(&bytes, 3));
            assert!(crate::cert::still::StillSpans::new(&job, comp).is_none());
            assert!(crate::cert::still::StillSpans::for_gop(&job).is_none());
        }
    }

    #[test]
    fn still_input_stops_at_a_card_cut_and_declines_a_global_adjustment() {
        use super::{Arc, Cx, Frame420, Pixels, Producer, VideoEncoder, submit_shared};
        use effectcraft_project::render_queue::{OutputFormat, OutputModule, RenderSettings};
        use effectcraft_project::{Comp, ItemKind, LayerSource, Project, Solid, build};
        use effectcraft_raster::yuv::{Planes, Yuv420};
        use effectcraft_time::FrameRate;

        let mut project = Project::default();
        let rate = FrameRate::FPS_25;
        let size = (32, 32);
        let mut comp = Comp::new(size.0, size.1, rate, rate.tick_of(7));
        comp.work_area = (rate.tick_of(1), comp.duration);
        let solid = Solid { width: 32, height: 32, pixel_aspect: 1.0, color: [0.8, 0.2, 0.1] };
        let item = project.add_item("Red", Default::default(), None, ItemKind::Solid(solid));
        for start in [1, 4] {
            let mut card = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, size, None);
            card.in_point = rate.tick_of(start);
            comp.layers.push(card);
        }
        let id = project.add_item("Cards", Default::default(), None, ItemKind::Comp(comp.into()));
        let mut output = OutputModule::for_format(OutputFormat::Hevc);
        output.keyframe_interval = 5;
        let settings = RenderSettings::default();
        for adjustment in [false, true] {
            project.comp_mut(id).unwrap().layers[1].switches.adjustment = adjustment;
            let job = crate::Job {
                project: &project,
                comp: id,
                settings: &settings,
                output: &output,
                path: "cards.mp4",
                expr: None,
                footage: &effectcraft_render::NoFootage,
                accel: None,
                nested_switches: true,
                sink: None,
                options: Default::default(),
            };
            let cx = Cx::new(&job);
            let producer = Producer::enabled(&cx, cx.comp().unwrap(), size).unwrap();
            let codes = crate::encode::output_codes(&project.settings, output.channels);
            let encoder = || crate::hevc_av1::Hevc::new(size.0, size.1, rate, &output, codes, 6, None).unwrap();
            let (mut reference, mut trial) = (encoder(), encoder());
            let picture = |y| {
                let frame = Frame420::Bits8(Planes { y: vec![y; 1024], u: vec![128; 256], v: vec![128; 256] });
                Arc::new(Pixels::Yuv420(Yuv420::default(), frame))
            };
            let (a, b) = (picture(48), picture(192));
            if let Some(plan) = &producer.still {
                // Query the later card first. Its end alone would incorrectly
                // admit the transition when a different lane comes back to it.
                for index in [4, 3, 2, 5, 1, 3] {
                    assert_eq!(plan.covers(index), index != 3);
                }
                let _busy = plan.interval.lock().unwrap();
                assert!(plan.covers(4));
                assert!(!plan.covers(3));
            }
            // Same artwork across a trim. Deliberately contradict the second
            // hold with a different picture, then restore the old allocation.
            for (index, px) in [a.clone(), a.clone(), a.clone(), a.clone(), b, a].iter().enumerate() {
                let index = index as u64;
                let candidate = producer.for_frame(px, index).is_some_and(|h| h.still_input);
                assert_eq!(candidate, !adjustment && index != 0 && index != 3);
                let expected = reference.encode(px, index).unwrap();
                let actual = submit_shared(Some(&producer), &mut trial, px, index).unwrap();
                assert_eq!(actual.len(), expected.len());
                for (got, want) in actual.iter().zip(&expected) {
                    assert_eq!((&got.data, got.key, got.cto), (&want.data, want.key, want.cto));
                }
                // No group cache here. Only an admitted serial input keeps
                // a weak binding, and a key picture must clear it.
                assert_eq!(Arc::weak_count(px) != 0, candidate && index != 5);
            }
            assert!(reference.flush().unwrap().is_empty() && trial.flush().unwrap().is_empty());
        }
    }

    #[test]
    fn vp9_candidates_can_alternate_and_screen_margins_do_not_hide_a_central_title() {
        let size = (33, 8);
        let row = size.0 as usize * 4;
        let mut pair = vec![0; row * 2];
        pair[row..].fill(255);
        let mut bytes = pair.repeat(4);
        assert!(!probe(&bytes, size, None));
        assert!(probe(&bytes, size, Some(true)));
        assert!(probe(&bytes, size, Some(false)));
        bytes[4 * row + row / 2] = 1;
        assert!(!probe(&bytes, size, Some(true)));
        // The adjacent-pair probe can miss that change. Full verification
        // remains mandatory in repeated_vp9_pair.
        assert!(probe(&bytes, size, Some(false)));
        assert!(!probe(&bytes[..bytes.len() - 1], size, Some(true)));
    }
}
