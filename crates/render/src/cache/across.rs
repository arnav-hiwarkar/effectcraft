//! Keys of a comp's pictures that also hold after an edit and in another session, for what an
//! export keeps on disk.
//!
//! [`Renderer::held_key`] compares the frames of one unchanged project, so it leaves out what is the
//! same at every time. [`Renderer::frame_key`] is the same walk with that put back: each layer a
//! frame can depend on is hashed whole, but for keyframed properties, which count with their value
//! at the frame's time. So an edit elsewhere in time keeps a frame's key. Motion in the shutter
//! counts the layers within its reach with all their keyframes. Where a picture depends on other
//! times in another way (echoes, paths a layer turns along) their values are not
//! known here: such a frame's key holds the whole content of the comp instead
//! ([`comp_content_key`]), and any edit changes it.
//!
//! Where a layer sits in time and how long a comp lasts are left out too: the walk hashes what they
//! decide (is the layer on, which source time does it show, does a nested comp reach this far). So
//! a frame keeps its key when an edit before it moves it.
//!
//! Some comps have no such keys at all ([`FrameKeys::new`]): with an expression in reach (it may
//! read the date or anything in the project), or an effect of a plug-in or an installed model.
//!
//! What is left out is named here, field by field; everything else counts through its `Debug`
//! form, a field added later too.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::{OnceLock, PoisonError, RwLock};

use effectcraft_effects::{object_matte, roto};
use effectcraft_keyframe::Value;
use effectcraft_project::{Comp, GroupKind, ItemId, ItemKind, Layer, LayerSource, Layers, Node, Project, PropGroup};
use effectcraft_time::Tick;

use super::held::Walk;
use super::{KeyState, hash_debug};
use crate::Renderer;
use crate::disk_cache::{Hash128, RENDER_VERSION, comp_content_key};
use crate::eval::EvalCtx;

#[cfg(test)]
mod tests;

/// Changes with what a frame's key is made of.
const VERSION: &str = "frame-key-4";

/// A 128-bit [`KeyState`]: these keys are kept on disk, where many come together.
#[derive(Default)]
struct WideHasher(Hash128);

impl Hasher for WideHasher {
    fn write(&mut self, bytes: &[u8]) {
        self.0.write(bytes);
    }
    fn finish(&self) -> u64 {
        let k = self.0.finish();
        (k ^ (k >> 64)) as u64
    }
}

impl std::fmt::Write for WideHasher {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.write(s.as_bytes());
        Ok(())
    }
}

impl KeyState for WideHasher {
    type Key = u128;
    fn start() -> Self {
        Self::default()
    }
    fn key(&self) -> u128 {
        self.0.finish()
    }
}

fn wide(write: impl FnOnce(&mut WideHasher)) -> u128 {
    let mut h = WideHasher::start();
    write(&mut h);
    h.key()
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    Comp(ItemId),
    Layer(ItemId, u64),
    /// A layer with its keyframes.
    Moving(ItemId, u64),
    Item(ItemId),
    /// All that is in a comp.
    Content(ItemId),
}

/// The parts of [`Renderer::frame_key`] that are the same for every frame of one comp in one
/// unchanged project, kept from the first frame that needs them.
pub struct FrameKeys {
    comp: ItemId,
    /// The renderer, project settings and generated channel dependencies.
    /// Absent when the source graph is unsafe to reuse across sessions.
    base: Option<u128>,
    stable_inputs: bool,
    /// The comps it shows, itself among them.
    comps: BTreeSet<ItemId>,
    /// The whole content of the comp ([`comp_content_key`]).
    whole: OnceLock<u128>,
    parts: RwLock<HashMap<Part, u128>>,
    activity: Option<Activity>,
}

/// In a static generated composition the set of active layers determines
/// the entire walk, including which off-screen parents and mattes it visits.
/// Each slot holds an ordinary frame key, never a substitute for one.
struct Activity {
    cuts: Vec<Tick>,
    slots: Vec<OnceLock<Option<u128>>>,
}

impl Renderer<'_> {
    /// Boundaries at which a static generated layer stack can change.
    /// Callers still establish snapshot, renderer and source identity.
    pub(crate) fn static_activity_cuts(&self, id: ItemId) -> Option<Vec<Tick>> {
        // An attached device can incorporate the previous frame's clipped
        // layer key. The shutter can also reach across an activity boundary.
        if self.accel.is_some() {
            return None;
        }
        let comp = self.project.comp(id)?;
        if comp.layers.len() > 4096 || self.key_uses_shutter(comp, self.comp_motion_blur(&self.ctx(id, comp, Tick::ZERO))) {
            return None;
        }
        let mut cuts = Vec::with_capacity(2 * comp.layers.len());
        for layer in &comp.layers {
            if !super::held::fixed_source(layer, false) || looks_elsewhere(layer) || layer.props.any_prop(&mut |p| !p.keys.is_empty() || p.has_expression()) {
                return None;
            }
            cuts.extend([layer.in_point, layer.out_point]);
        }
        cuts.sort_unstable();
        cuts.dedup();
        Some(cuts)
    }
}

impl Activity {
    fn new(r: &Renderer, id: ItemId, samples: u64) -> Option<Self> {
        if samples < 16 {
            return None;
        }
        let cuts = r.static_activity_cuts(id)?;
        if cuts.len() as u64 >= samples / 2 {
            return None;
        }
        let slots = (0..=cuts.len()).map(|_| OnceLock::new()).collect();
        Some(Self { cuts, slots })
    }
}

impl FrameKeys {
    /// For frames of `comp` by `r`, or a renderer with the same project and options.
    pub fn new(r: &Renderer, comp: ItemId) -> FrameKeys {
        let (base, comps, stable_inputs) = Self::base(r, comp).map_or_else(Default::default, |(base, comps, stable)| (Some(base), comps, stable));
        FrameKeys { comp, base, comps, stable_inputs, whole: OnceLock::new(), parts: RwLock::default(), activity: None }
    }

    /// For an export that will request many keys from this same renderer.
    /// Keep all file and packet validity checks independent of this memo.
    pub fn for_export(r: &Renderer, comp: ItemId, samples: u64) -> Self {
        let mut keys = Self::new(r, comp);
        if keys.stable_inputs {
            keys.activity = Activity::new(r, comp, samples);
        }
        keys
    }

    /// Whether a second frame-key walk within this unchanged job can skip
    /// re-reading external inputs. This covers only the key calculation.
    /// The encoded payload's recorded source files must still be validated.
    pub fn stable_inputs(&self) -> bool {
        self.stable_inputs
    }

    /// Check the source graph once. The time-specific walk can stop at a blended
    /// precomp, proxy or override and never see what draws its other samples.
    fn base(r: &Renderer, comp: ItemId) -> Option<(u128, BTreeSet<ItemId>, bool)> {
        let mut stable = true;
        let mut pending = vec![comp];
        let mut visited = BTreeSet::new();
        let mut numbered = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !visited.insert(id) {
                continue;
            }
            let mut ids = HashSet::new();
            for layer in &r.project.comp(id)?.layers {
                // Part::Layer assumes unique IDs. Expressions can see data the
                // whole-comp fallback omits, or fail on a later evaluation.
                if !ids.insert(layer.id) || made_by_others(layer) || super::has_expression(&layer.props) {
                    return None;
                }
                // Walk::layer calls reads::lut_files even for groups whose
                // source parameter is animated or currently missing.
                stable = stable && enabled_effects(layer).all(|id| effectcraft_effects::lut_params(id).is_empty());
                if let LayerSource::Comp { item } = layer.source {
                    pending.push(item);
                    if layer.reads_layer_numbers() {
                        numbered.insert(item);
                    }
                }
            }
        }

        let base = wide(|h| {
            VERSION.hash(h);
            RENDER_VERSION.hash(h);
            env!("CARGO_PKG_VERSION").hash(h);
            comp.0.hash(h);
            hash_debug(h, &r.project.settings);
            hash_debug(h, &r.opts);
            r.expr.is_some().hash(h);
            r.active_accel().map(|a| a.build()).hash(h);
            // Object IDs count even hidden layers. Keep ordinary precomps
            // independent of insertions outside the frame's time span.
            numbered.len().hash(h);
            for id in numbered {
                if let Some(source) = r.project.comp(id) {
                    id.hash(h);
                    source.layers.len().hash(h);
                    for layer in &source.layers {
                        layer.id.hash(h);
                    }
                }
            }
        });
        Some((base, visited, stable))
    }

    fn part(&self, part: Part, make: impl FnOnce(&mut WideHasher)) -> u128 {
        if let Some(k) = self.parts.read().unwrap_or_else(PoisonError::into_inner).get(&part) {
            return *k;
        }
        let k = wide(make);
        self.parts.write().unwrap_or_else(PoisonError::into_inner).insert(part, k);
        k
    }

    /// The comp but for its layers, with what a layer that is off still changes: whether any is
    /// soloed, and whether any reads pixels.
    pub(super) fn comp(&self, ctx: &EvalCtx) -> u128 {
        self.part(Part::Comp(ctx.comp_id), |h| {
            ctx.comp_id.0.hash(h);
            let bare = Comp { layers: Layers::new(), ..ctx.comp.clone() };
            let mut form = bare.pixel_form_with(false, &|_| false).into_owned();
            // The markers left are protected regions: how fast the rest plays goes by the duration.
            if form.markers.is_empty() {
                form.duration = Tick::ZERO;
            }
            hash_debug(h, &form);
            (ctx.comp.any_solo(), crate::pipeline::comp_reads_pixels(ctx.comp)).hash(h);
        })
    }

    /// `layer` without its keyframes and its place in time: the walk hashes the values, the source
    /// time and whether it is on.
    pub(super) fn layer(&self, ctx: &EvalCtx, layer: &Layer) -> u128 {
        self.part(Part::Layer(ctx.comp_id, layer.id.0), |h| {
            let mut form = placeless(layer);
            leave_out_keys(&mut form.props);
            hash_debug(h, &form);
            hash_fonts(h, layer);
        })
    }

    /// `layer` over all of its own time: only its place in the comp's is left out.
    pub(super) fn moving(&self, ctx: &EvalCtx, layer: &Layer) -> u128 {
        self.part(Part::Moving(ctx.comp_id, layer.id.0), |h| {
            hash_debug(h, &placeless(layer));
            hash_fonts(h, layer);
        })
    }

    /// The whole content of a comp shown inside this one.
    pub(super) fn content(&self, r: &Renderer, id: ItemId) -> u128 {
        self.part(Part::Content(id), |h| FrameKeys::new(r, id).whole(r.project).hash(h))
    }

    /// The whole content of the comp, for a picture that depends on other times.
    fn whole(&self, project: &Project) -> u128 {
        *self.whole.get_or_init(|| {
            wide(|h| {
                comp_content_key(project, self.comp).hash(h);
                for c in self.comps.iter().filter_map(|id| project.comp(*id)) {
                    c.layers.iter().for_each(|l| hash_fonts(h, l));
                }
            })
        })
    }

    /// The item a layer shows. (What is in a comp is walked.)
    pub(super) fn item(&self, project: &Project, id: ItemId) -> u128 {
        self.part(Part::Item(id), |h| {
            id.0.hash(h);
            let Some(item) = project.item(id) else { return };
            hash_debug(h, &item.proxy);
            if let ItemKind::Comp(comp) = &item.kind {
                // A wireframe still draws the bounds outside the source duration.
                (comp.width, comp.height, comp.pixel_aspect.to_bits()).hash(h);
            } else {
                hash_debug(h, &item.kind);
            }
        })
    }
}

/// The font each style of `layer`'s texts is drawn with: a face installed later may be nearer to
/// what a style asks for.
fn hash_fonts(h: &mut WideHasher, layer: &Layer) {
    use effectcraft_text::fonts::{FaceData, face, resolve};
    let mut styles = BTreeSet::new();
    layer.props.visit_props(&mut |p| {
        for text in std::iter::once(&p.value).chain(p.keys.iter().map(|k| &k.value)).filter_map(Value::as_text) {
            styles.extend(text.runs().into_iter().map(|r| (r.style.font, r.style.style)));
        }
    });
    for (family, style) in &styles {
        let r = resolve(family, style);
        let face = face(r.face);
        let info = &face.info;
        let file = match &info.data {
            FaceData::File(path) => Some(path),
            _ => None,
        };
        hash_debug(h, &(&info.family, &info.style, info.index, file, r.synth_bold, r.synth_italic, r.missing, r.instance));
    }
}

/// `layer` without its place in time, and its markers: only expressions read those, and a comp that
/// has any has no keys.
fn placeless(layer: &Layer) -> Layer {
    let mut form = layer.picture_form(false).unwrap_or_else(|| layer.clone());
    form.markers.clear();
    (form.start_time, form.in_point, form.out_point) = (Tick::ZERO, Tick::ZERO, Tick::ZERO);
    form
}

/// Without the keyframes of `g`'s properties, but for whether there are none, one or more: some
/// content is drawn another way when it may move.
fn leave_out_keys(g: &mut PropGroup) {
    for c in &mut g.children {
        match c {
            Node::Prop(p) => {
                if !p.keys.is_empty() {
                    p.value = Value::Scalar(p.keys.len().min(2) as f64);
                    p.keys.clear();
                }
            }
            Node::Group(sub) => leave_out_keys(sub),
        }
    }
}

/// The part of a [`Walk`] that makes a key hold after an edit.
pub(super) struct Across<'r> {
    pub keys: &'r FrameKeys,
    /// The picture depends on other times than its own.
    pub other_times: bool,
}

impl<'r> Across<'r> {
    pub fn new(keys: &'r FrameKeys) -> Self {
        Across { keys, other_times: false }
    }
}

fn enabled_effects(layer: &Layer) -> impl Iterator<Item = &str> {
    layer.effects().into_iter().flat_map(|fx| fx.groups()).filter(|g| g.enabled).filter_map(|g| match &g.kind {
        GroupKind::Effect { effect } => Some(effect.as_str()),
        _ => None,
    })
}

/// Has the layer an effect that looks at one other time whatever the frame's is (so it doesn't
/// count as reading the clock), or at the numbers and names of a comp's layers?
pub(super) fn looks_elsewhere(layer: &Layer) -> bool {
    enabled_effects(layer).any(|e| effectcraft_effects::reads_fixed_time(e) || e.starts_with("ec.3d."))
}

/// Has the layer an effect of another plug-in, or one that a separately installed model draws?
/// Either may give other pixels in the next session.
fn made_by_others(layer: &Layer) -> bool {
    enabled_effects(layer).any(|e| !e.starts_with("ec.") || e == roto::ID || e == object_matte::ID)
}

impl Renderer<'_> {
    /// A key of the picture `comp` shows at `t` that holds after edits and in later sessions, as
    /// long as the files the picture is made of stay the same: with the same key the same pixels.
    /// `keys` is this comp's ([`FrameKeys::new`]). `None`: not known (render the frame).
    pub fn frame_key(&self, comp: ItemId, t: Tick, keys: &FrameKeys) -> Option<u128> {
        if comp != keys.comp || self.partial.is_some_and(|p| p.load(std::sync::atomic::Ordering::Relaxed)) {
            return None;
        }
        if let Some(activity) = &keys.activity {
            // is_active_at includes the in point and excludes the out point.
            let index = activity.cuts.partition_point(|&cut| cut <= t);
            return *activity.slots[index].get_or_init(|| self.walk_frame_key(comp, t, keys));
        }
        self.walk_frame_key(comp, t, keys)
    }

    fn walk_frame_key(&self, comp: ItemId, t: Tick, keys: &FrameKeys) -> Option<u128> {
        let base = keys.base?;
        let ctx = self.ctx(comp, self.project.comp(comp)?, t);
        let mut h = WideHasher::start();
        base.hash(&mut h);
        let mut walk = Walk::across(self, keys);
        walk.comp(&mut h, &ctx, self.comp_motion_blur(&ctx), 0)?;
        if walk.other_times() {
            t.0.hash(&mut h);
            keys.whole(self.project).hash(&mut h);
        }
        Some(h.key())
    }
}
