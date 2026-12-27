//! Scene-graph features in output picture order. A label means a source or
//! generator can contribute, including behind other layers. No pixels, expression
//! results, motion-blur samples or codec references are inspected. Never use
//! these features as proof of equality, visibility or a perceptual loss floor.

use std::ops::Range;
use std::sync::atomic::Ordering;

use effectcraft_project::render_queue::{CurrentOrOff, EffectsMode, FrameSample};
use effectcraft_project::{Comp, FrameBlend, GroupKind, ItemKind, Layer, LayerSource, PropGroup};
use effectcraft_time::Tick;

use crate::Job;
use crate::plan::ExportPlan;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// A solid, vector graphic or empty canvas.
    Flat,
    Text,
    Gradient,
    /// Includes imported stills, sequences and active video proxies.
    Footage,
    /// Procedural noise or grain. Camera noise is not inferred.
    Noise,
    /// An unmodelled contributor, e.g. a time-remapped precomp or external effect.
    Unknown,
}

const ALL: [Class; 6] = [Class::Flat, Class::Text, Class::Gradient, Class::Footage, Class::Noise, Class::Unknown];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Classes(u8);

impl Classes {
    fn insert(&mut self, class: Class) {
        self.0 |= 1 << class as u8;
    }

    pub fn contains(self, class: Class) -> bool {
        self.0 & (1 << class as u8) != 0
    }

    pub fn iter(self) -> impl Iterator<Item = Class> {
        ALL.into_iter().filter(move |&class| self.contains(class))
    }

    /// A candidate for screen-specific probes. Moving graphics qualify too.
    pub fn screen_only(self) -> bool {
        self.0 != 0 && self.iter().all(|class| matches!(class, Class::Flat | Class::Text))
    }
}

impl std::fmt::Debug for Classes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub frames: Range<u64>,
    pub classes: Classes,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Coverage([u64; ALL.len()]);

impl Coverage {
    /// Count each picture at most once per class, including mixed-field pictures.
    /// Counts across classes can exceed the length of the requested range.
    pub fn frames_with(&self, class: Class) -> u64 {
        self.0[class as usize]
    }
}

#[derive(Debug)]
pub struct Timeline {
    segments: Vec<Segment>,
}

impl Timeline {
    /// Compile once per job. Storage scales with graph events, independent of
    /// picture size and movie length. Decline audio, cancellation, arithmetic
    /// overflow and graphs over the traversal budget without returning a prefix.
    pub fn compile(job: &Job<'_>) -> Option<Self> {
        let cancelled = || job.options.stop.is_some_and(|stop| stop.load(Ordering::Relaxed));
        if cancelled() {
            return None;
        }
        let plan = ExportPlan::compile(job).ok()?;
        let fields = matches!(plan.sample(0)?, FrameSample::Fields { .. });
        let comp = job.project.comp(job.comp)?;
        let mut walk = Walk { job, plan, fields, layers: 4096, nodes: 65_536, events: Vec::new() };
        walk.visit(comp, Tick::ZERO, Tick::ZERO..comp.duration, 0)?;
        let mut timeline = Self { segments: Vec::new() };
        walk.events.sort_unstable_by_key(|event| event.frame);
        let mut counts = [0i32; ALL.len()];
        let mut start = 0;
        for event in walk.events {
            if start < event.frame {
                timeline.emit(start..event.frame, counts);
                start = event.frame;
            }
            for class in event.classes.iter() {
                counts[class as usize] += event.delta;
            }
        }
        timeline.emit(start..walk.plan.frames(), counts);
        (!cancelled()).then_some(timeline)
    }

    fn emit(&mut self, frames: Range<u64>, counts: [i32; ALL.len()]) {
        if frames.is_empty() {
            return;
        }
        let mut classes = Classes::default();
        for class in ALL {
            if counts[class as usize] > 0 {
                classes.insert(class);
            }
        }
        if classes == Classes::default() {
            classes.insert(Class::Flat);
        }
        if let Some(last) = self.segments.last_mut()
            && last.classes == classes
        {
            last.frames.end = frames.end;
            return;
        }
        self.segments.push(Segment { frames, classes });
    }

    /// Maximal runs of equal labels. A boundary need not be a scene cut.
    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    pub fn at(&self, index: u64) -> Option<Classes> {
        self.segments.get(self.segments.partition_point(|s| s.frames.end <= index)).map(|s| s.classes)
    }

    /// Query any nonempty shot or GOP in this job's output clock.
    pub fn coverage(&self, frames: Range<u64>) -> Option<Coverage> {
        if frames.is_empty() || frames.end > self.segments.last()?.frames.end {
            return None;
        }
        let mut result = Coverage::default();
        let first = self.segments.partition_point(|s| s.frames.end <= frames.start);
        for s in self.segments[first..].iter().take_while(|s| s.frames.start < frames.end) {
            let length = frames.end.min(s.frames.end) - frames.start.max(s.frames.start);
            for class in s.classes.iter() {
                result.0[class as usize] += length;
            }
        }
        Some(result)
    }
}

struct Event {
    frame: u64,
    classes: Classes,
    delta: i32,
}

struct Walk<'a, 'job> {
    job: &'a Job<'job>,
    plan: ExportPlan<'a>,
    fields: bool,
    layers: usize,
    nodes: usize,
    events: Vec<Event>,
}

impl Walk<'_, '_> {
    // Each field stream is monotonic even across repeated pulldown samples.
    // Search the actual clock to preserve fractional rates and work-area offsets.
    fn lower_bound(&self, t: Tick, second_field: bool) -> Option<u64> {
        let (mut lo, mut hi) = (0, self.plan.frames());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let sample = match self.plan.sample(mid)? {
                FrameSample::Progressive(t) => t,
                FrameSample::Fields { second, .. } if second_field => second,
                FrameSample::Fields { first, .. } => first,
            };
            if sample < t {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        Some(lo)
    }

    fn record(&mut self, span: Range<Tick>, classes: Classes) -> Option<()> {
        if classes != Classes::default() {
            for field in 0..=u8::from(self.fields) {
                let start = self.lower_bound(span.start, field != 0)?;
                let end = self.lower_bound(span.end, field != 0)?;
                if start < end {
                    self.events.push(Event { frame: start, classes, delta: 1 });
                    self.events.push(Event { frame: end, classes, delta: -1 });
                }
            }
        }
        Some(())
    }

    fn visit(&mut self, comp: &Comp, offset: Tick, bounds: Range<Tick>, depth: usize) -> Option<()> {
        if depth > 16 {
            return None;
        }
        self.layers = self.layers.checked_sub(comp.layers.len())?;
        let job = self.job;
        let settings = job.settings;
        let solo = settings.solo == CurrentOrOff::Current && comp.any_solo();
        let guides = depth == 0 && settings.guide_layers == CurrentOrOff::Current;
        for layer in &comp.layers {
            if job.options.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)) {
                return None;
            }
            let sw = &layer.switches;
            if !layer.has_video() || (solo && !sw.solo) || (sw.guide && !guides) || (layer.environment && !layer.environment_background) {
                continue;
            }
            let shift = |t: Tick| offset.0.checked_add(t.0).map(Tick);
            let span = bounds.start.max(shift(layer.in_point)?)..bounds.end.min(shift(layer.out_point)?);
            if span.is_empty() {
                continue;
            }
            self.nodes = self.nodes.checked_sub(layer.props.children.len())?;
            let mut classes = Classes::default();
            let item = layer.source.item().and_then(|id| job.project.item(id));
            let proxy = item
                .and_then(|it| it.proxy.as_ref().filter(|p| settings.proxy_use.uses(matches!(it.kind, ItemKind::Comp(_)), p.enabled) && p.footage.has_video));
            if let Some(proxy) = proxy {
                classes.insert(Class::Footage);
                if proxy.footage.missing {
                    classes.insert(Class::Unknown);
                }
            } else {
                match (&layer.source, item.map(|it| &it.kind)) {
                    (LayerSource::Text, _) => classes.insert(Class::Text),
                    (LayerSource::Shape, _) => {
                        if let Some(contents) = layer.props.sub("contents") {
                            self.shapes(contents, &mut classes, 0)?;
                        }
                    }
                    (LayerSource::Solid { .. }, Some(ItemKind::Solid(_))) => {}
                    (LayerSource::Footage { .. }, Some(ItemKind::Footage(f))) => {
                        if !f.has_video {
                            continue;
                        }
                        classes.insert(Class::Footage);
                        if f.missing {
                            classes.insert(Class::Unknown);
                        }
                    }
                    (LayerSource::Comp { .. }, Some(ItemKind::Comp(child)))
                        if layer.stretch == 100.0
                            && !sw.collapse
                            && sw.frame_blend == FrameBlend::Off
                            && layer.props.get("timeRemap").is_none()
                            && !child.preserve_frame_rate
                            && child.essential.is_none() =>
                    {
                        let origin = shift(layer.start_time)?;
                        let end = Tick(origin.0.checked_add(child.duration.0)?);
                        let clipped = span.start.max(origin)..span.end.min(end);
                        if !clipped.is_empty() {
                            self.visit(child, origin, clipped, depth + 1)?;
                        }
                    }
                    _ => classes.insert(Class::Unknown),
                }
            }
            if layer.is_3d() || layer.track_matte.is_some() || sw.motion_blur || layer.environment {
                classes.insert(Class::Unknown);
            }
            self.generators(layer, &mut classes)?;
            if classes == Classes::default() && !sw.adjustment && matches!(layer.source, LayerSource::Solid { .. } | LayerSource::Shape) {
                classes.insert(Class::Flat);
            }
            self.record(span, classes)?;
        }
        Some(())
    }

    fn shapes(&mut self, group: &PropGroup, classes: &mut Classes, depth: usize) -> Option<()> {
        if depth > 32 {
            return None;
        }
        self.nodes = self.nodes.checked_sub(group.children.len())?;
        for child in group.groups().filter(|g| g.enabled) {
            if matches!(child.match_id.as_str(), "gfill" | "gstroke") {
                classes.insert(Class::Gradient);
            }
            self.shapes(child, classes, depth + 1)?;
        }
        Some(())
    }

    fn generators(&mut self, layer: &Layer, classes: &mut Classes) -> Option<()> {
        if let Some(styles) = layer.layer_styles().filter(|g| g.enabled && layer.can_have_styles()) {
            self.nodes = self.nodes.checked_sub(styles.children.len())?;
            for style in styles.groups().filter(|g| g.enabled && g.match_id != effectcraft_project::styles::BLENDING) {
                classes.insert(if style.match_id == "gradientOverlay" { Class::Gradient } else { Class::Unknown });
            }
        }
        let enabled = match self.job.settings.effects {
            EffectsMode::Current => layer.switches.effects,
            EffectsMode::AllOn => true,
            EffectsMode::AllOff => false,
        };
        if let Some(effects) = layer.effects().filter(|_| enabled) {
            self.nodes = self.nodes.checked_sub(effects.children.len())?;
            for group in effects.groups().filter(|g| g.enabled) {
                let GroupKind::Effect { effect } = &group.kind else {
                    classes.insert(Class::Unknown);
                    continue;
                };
                classes.insert(match effect.as_str() {
                    "ec.generate.gradientramp" | "ec.generate.fourcolor" | "ec.vr.colorgradients" => Class::Gradient,
                    "ec.noise.noise"
                    | "ec.noise.noisealpha"
                    | "ec.noise.noisehls"
                    | "ec.noise.noisehlsauto"
                    | "ec.noise.fractal"
                    | "ec.noise.turbulent"
                    | "ec.noise.curlnoise"
                    | "ec.noise.addgrain"
                    | "ec.noise.matchgrain"
                    | "ec.generate.fractal"
                    | "ec.vr.fractalnoise" => Class::Noise,
                    _ => Class::Unknown,
                });
            }
        }
        Some(())
    }
}

#[cfg(test)]
mod tests;
