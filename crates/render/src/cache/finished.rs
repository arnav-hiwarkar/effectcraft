//! One processed buffer from a strict, single-picture CPU queue run. The session
//! owns the slot but neither its viewer map nor any persistent store participates.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use effectcraft_project::render_queue::{
    ColorDepth, CurrentOrOff, EffectsMode, FieldRender, OutputFormat, OutputModule, Pulldown, RenderQuality, RenderQueueItem, RenderSettings, SwitchOverride,
};
use effectcraft_project::{AutoOrient, Comp, GroupKind, ItemId, ItemKind, LayerSource, Node, Project, ProjectSettings, PropGroup, Quality, Value};

use super::{LayerCache, layer_key};
use crate::memory::{Accountant, MemoryHolder};
use crate::{NoFootage, RenderOpts, Renderer};

const MAX_BYTES: usize = 64 << 20;

// Visit only a small static property tree before doing any key evaluation.
// In particular do not evaluate an expression to decide whether it is safe.
fn static_group(group: &PropGroup, depth: usize, remaining: &mut usize) -> bool {
    if depth > 2 || group.children.len() > *remaining {
        return false;
    }
    *remaining -= group.children.len();
    group.children.iter().all(|node| match node {
        Node::Group(g) => static_group(g, depth + 1, remaining),
        Node::Prop(p) => {
            p.expr.is_none()
                && p.keys.is_empty()
                && match p.value {
                    Value::Scalar(v) => v.is_finite(),
                    Value::Vec3(v) => v.iter().all(|x| x.is_finite()),
                    Value::Bool(_) | Value::Enum(_) => true,
                    _ => false,
                }
        }
    })
}

/// Evidence for exactly one layer demand. A u64 key only locates the entry
/// after both jobs have established the same immutable inputs.
pub struct QueueBlur {
    closed: Weak<AtomicBool>,
    exporter: Weak<dyn Send + Sync>,
    comp: Weak<Comp>,
    inputs: Inputs,
}

#[derive(PartialEq)]
struct Inputs {
    item: u64,
    comp: ItemId,
    source: ItemId,
    size: (u32, u32),
    aspect: u64,
    color: [u32; 3],
    project: ProjectSettings,
    settings: RenderSettings,
    output: OutputModule,
    path: String,
    nested_switches: bool,
    key: u64,
}

impl QueueBlur {
    /// Only accept settings for which the exporter's project overrides are
    /// identities. This lets us derive its actual final key on the source graph.
    pub fn new(
        project: &Project,
        item: &RenderQueueItem,
        path: &str,
        nested_switches: bool,
        closed: &Arc<AtomicBool>,
        exporter: Weak<dyn Send + Sync>,
    ) -> Option<Self> {
        let s = &item.settings;
        let out = &item.output;
        if closed.load(Ordering::Acquire)
            || !matches!(out.format, OutputFormat::PngSequence | OutputFormat::TargaSequence)
            || out.crop != Default::default()
            || out.resize.enabled
            || s.quality != RenderQuality::Best
            || s.resolution != 1.0
            || s.skip_existing
            || s.field_render != FieldRender::Off
            || s.pulldown != Pulldown::Off
            || s.pulldown_origin.is_some()
            || s.motion_blur_override() != SwitchOverride::Current
            || s.frame_blending != SwitchOverride::Current
            || s.effects != EffectsMode::Current
            || s.solo != CurrentOrOff::Current
            || s.color_depth != ColorDepth::Current
            || project.settings.blend_linear
            || !project.settings.working_gamma.is_finite()
            || project.settings.working_gamma <= 0.0
            || [path, &out.output, &out.name, &s.name, &project.settings.comment].iter().any(|v| v.len() > 4096)
        {
            return None;
        }

        // Bound the graph walk. Reject even unused external inputs and proxies.
        if project.items.len() > 256 {
            return None;
        }
        for (id, i) in &project.items {
            let generated = match i.kind {
                ItemKind::Folder | ItemKind::Solid(_) => true,
                ItemKind::Comp(_) => *id == item.comp,
                ItemKind::Footage(_) => false,
            };
            if !generated || i.proxy.is_some() || i.id != *id {
                return None;
            }
        }
        let comp = project.comp_arc(item.comp)?;
        let [layer] = comp.layers.as_arcs() else { return None };
        let mut remaining = 64;
        if !static_group(&layer.props, 0, &mut remaining) {
            return None;
        }
        let LayerSource::Solid { item: source } = layer.source else { return None };
        let ItemKind::Solid(solid) = &project.item(source)?.kind else { return None };
        let [Node::Group(blur)] = layer.effects()?.children.as_slice() else { return None };
        if s.frame_count(&comp) != 1
            || s.effective_scale(&comp) != 1.0
            || comp.essential.is_some()
            || !solid.color.iter().all(|v| v.is_finite())
            || !solid.pixel_aspect.is_finite()
            || !layer.switches.video
            || !layer.switches.effects
            || layer.switches.quality != Quality::Best
            || layer.switches.guide
            || layer.switches.adjustment
            || layer.switches.collapse
            || layer.switches.motion_blur
            || layer.is_3d()
            || layer.auto_orient != AutoOrient::Off
            || layer.parent.is_some()
            || layer.track_matte.is_some()
            || layer.preserve_transparency
            || layer.layer_styles().is_some()
            || layer.masks().is_some_and(|g| !g.children.is_empty())
            || !matches!(&blur.kind, GroupKind::Effect { effect } if effect == "ec.blur.fastbox")
            || !blur.enabled
            || blur.children.len() != 4
            || !matches!(blur.get("radius")?.value, Value::Scalar(_))
            || !matches!(blur.get("iterations")?.value, Value::Scalar(_))
            || !matches!(blur.get("dimensions")?.value, Value::Enum(_))
            || !matches!(blur.get("repeatEdge")?.value, Value::Bool(_))
        {
            return None;
        }
        let opts = RenderOpts { proxy: s.proxy_use, guides: s.guide_layers == CurrentOrOff::Current, nested_switches, ..Default::default() };
        let renderer = Renderer::new(project, &NoFootage, opts);
        let ctx = renderer.ctx(item.comp, &comp, s.frame_time(&comp, 0));
        let key = layer_key(&ctx, layer, renderer.raster_scale(&ctx, layer), false, false);
        let key = renderer.content_key(&ctx, layer, renderer.clipped_key(&ctx, layer, key))?;
        Some(Self {
            closed: Arc::downgrade(closed),
            exporter,
            comp: Arc::downgrade(&comp),
            inputs: Inputs {
                item: item.id,
                comp: item.comp,
                source,
                size: (solid.width, solid.height),
                aspect: solid.pixel_aspect.to_bits(),
                color: solid.color.map(f32::to_bits),
                project: project.settings.clone(),
                settings: s.clone(),
                output: out.clone(),
                path: path.to_owned(),
                nested_switches,
                key,
            },
        })
    }

    fn live(&self) -> bool {
        self.closed.upgrade().is_some_and(|flag| !flag.load(Ordering::Acquire)) && self.comp.strong_count() > 0 && self.exporter.strong_count() > 0
    }

    fn matches(&self, next: &Self) -> bool {
        // A Weak keeps allocation identity unique. Arc::make_mut on the comp
        // copies or dissociates it on any edit, even if no undo state survives.
        self.live() && self.closed.ptr_eq(&next.closed) && self.exporter.ptr_eq(&next.exporter) && self.comp.ptr_eq(&next.comp) && self.inputs == next.inputs
    }
}

pub(super) struct Slot {
    proof: QueueBlur,
    pixels: Arc<LayerCache>,
}

impl LayerCache {
    pub fn discard_queue_blur(&self) {
        if let Ok(mut slot) = self.finished.lock() {
            *slot = None;
        }
    }

    /// Move only the finished float pixels into an independently evictable
    /// holder. No job keys, derived byte views, tiles or LRU history survive.
    pub fn save_queue_blur(&self, proof: QueueBlur, cpu: &LayerCache) -> Option<usize> {
        if !proof.live() || cpu.persistent().is_some() || cpu.gated() {
            return None;
        }
        let key = proof.inputs.key;
        let limit = MAX_BYTES.min(cpu.budget() / 4);
        let mut entry = {
            let mut g = cpu.inner.lock().ok()?;
            if g.map.len() != 1 || !matches!((g.hits, g.misses), (0, 1) | (1, 0)) {
                return None;
            }
            g.take(key)?
        };
        let files = &entry.files;
        let buf = entry.pixels.layer()?;
        let bytes = buf.img.data.capacity().checked_mul(size_of::<effectcraft_raster::Px>())?;
        if bytes > limit
            || Arc::strong_count(buf) != 1
            || buf.img.is_empty()
            || (buf.img.width as usize).checked_mul(buf.img.height as usize)? != buf.img.data.len()
            || buf.scale != 1.0
            || !buf.offset.iter().all(|v| v.is_finite())
            || !files.is_empty()
            || !files.is_complete()
            || files.is_unkeyed()
            || files.is_partial()
            || files.object_matte_mismatch()
        {
            return None;
        }
        entry.whole = None;
        entry.clear = None;
        entry.bytes = bytes;
        entry.files = Arc::default();
        let pixels = Arc::new(LayerCache::new(limit));
        pixels.inner.lock().ok()?.put(key, entry);
        let holder: Arc<dyn MemoryHolder> = pixels.clone();
        Accountant::global().register(&holder);
        {
            let g = self.inner.lock().ok()?;
            if bytes > g.budget / 4 || !proof.live() {
                return None;
            }
            *self.finished.lock().ok()? = Some(Box::new(Slot { proof, pixels }));
        }
        Accountant::global().note_growth(bytes);
        Some(bytes)
    }

    /// Consume the slot once, including on mismatch. Only seed an empty queue
    /// cache. The actual draw still has to request this key through get().
    pub fn seed_queue_blur(&self, next: &QueueBlur, cpu: &LayerCache) -> bool {
        let Some(slot) = self.finished.lock().ok().and_then(|mut slot| slot.take()) else { return false };
        if !slot.proof.matches(next) || cpu.persistent().is_some() || cpu.gated() {
            return false;
        }
        let key = next.inputs.key;
        let Some(mut entry) = slot.pixels.inner.lock().ok().and_then(|mut g| g.take(key)) else { return false };
        let bytes = entry.bytes;
        let limit = self.budget() / 4;
        {
            let Ok(mut g) = cpu.inner.lock() else { return false };
            if g.clock != 0 || !g.map.is_empty() || bytes > limit.min(g.budget / 4) || g.unused_limit.is_some_and(|max| bytes > max) {
                return false;
            }
            // Keep the cold draw's float warp path even though this lookup
            // will count as reuse. Do not create a derived byte buffer.
            entry.whole = Some(None);
            entry.reused = false;
            entry.used = crate::memory::tick();
            g.clock += 1;
            entry.last_use = g.clock;
            g.put(key, entry);
        }
        Accountant::global().note_growth(bytes);
        cpu.holds(key)
    }
}
