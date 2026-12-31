//! Which frames of a comp an edit can change: frame caches keep the others.

use super::comp::{Comp, SpanChanges};
use super::item::{Heard, ItemId};
use super::layer::{Layer, LayerSource, reads_other_frames};
use super::swarm_preview::SwarmPreviewConfig;
use super::{Arc, GroupKind, LayerId, Node, Project, Tick};

/// Precomps nested deeper than this count as changed wherever they show.
const MAX_DEPTH: usize = 32;

type Seen = std::collections::HashMap<ItemId, Option<Vec<(Tick, Tick)>>>;

impl Project {
    /// The comp-time spans of `comp` where `self` may draw other pixels than `old` (the project
    /// before an edit): [`Comp::changed_spans`] of its layers, and for a precomp whose comp
    /// changed, the spans that comp changed in, where the precomp shows them (#1641). Layers that
    /// can't change the picture ([`Project::silent_layers`]) don't count, nor does the audio of
    /// layers no effect draws it from (`heard`, best of both states). Expressions can read
    /// anything, so any change (`outside` these comps too: another comp, an item's name) reaches
    /// the layers that have one. `None` when the edit can reach any frame.
    pub fn dirty_spans(&self, old: &Project, comp: ItemId, heard: &Heard, outside: bool) -> Option<Vec<(Tick, Tick)>> {
        self.dirty_spans_at(old, comp, heard, outside, 0, &mut std::collections::HashMap::new())
    }

    /// `seen`: the spans of the comps already walked in this call, so a precomp shared by many
    /// layers is walked once.
    fn dirty_spans_at(&self, old: &Project, comp: ItemId, heard: &Heard, outside: bool, depth: usize, seen: &mut Seen) -> Option<Vec<(Tick, Tick)>> {
        if depth > MAX_DEPTH {
            return None;
        }
        if let Some(spans) = seen.get(&comp) {
            return spans.clone();
        }
        let spans = self.comp_dirty_spans(old, comp, heard, outside, depth, seen);
        seen.insert(comp, spans.clone());
        spans
    }

    fn comp_dirty_spans(&self, old: &Project, comp: ItemId, heard: &Heard, outside: bool, depth: usize, seen: &mut Seen) -> Option<Vec<(Tick, Tick)>> {
        let (new_c, old_c) = (self.comp_arc(comp)?, old.comp_arc(comp)?);
        // Expressions may read what changed elsewhere, even from comps that didn't change.
        let reads_elsewhere = heard.expressions && outside;
        let quiet = self.silent_layers(comp, &new_c, heard);
        // An edit of this comp is outside the comps it nests: their expressions may read it
        // (`comp("Main").layer("Controls")`, at their own time).
        let nested_outside = outside || !Arc::ptr_eq(&new_c, &old_c);
        // Precomps (drawing the same comp before and after) whose comp changed: where they show it.
        let mut touched = Vec::new();
        let mut nested = Vec::new();
        let mut old_indices = None;
        let mut renumbered = std::collections::HashMap::new();
        for l in new_c.layers.iter().filter(|l| !quiet.contains(&l.id)) {
            let LayerSource::Comp { item } = l.source else { continue };
            let indices = old_indices.get_or_insert_with(|| old_c.layer_indices());
            if indices.get(&l.id).and_then(|&i| old_c.layers.get(i)).is_none_or(|before| before.source != l.source) {
                continue;
            }
            // (an unchanged `Arc` says nothing of the comps nested in it: walk it anyway)
            let (Some(n), Some(previous)) = (self.comp_arc(item), old.comp_arc(item)) else { continue };
            // Inserting a hidden layer changes object IDs even before its in
            // point. Only the numbered consumer sees that change. Keep the
            // child's ordinary spans available for its other instances.
            let inner = if !Arc::ptr_eq(&n, &previous)
                && l.reads_layer_numbers()
                && *renumbered.entry(item).or_insert_with(|| n.layers.iter().map(|l| l.id).ne(previous.layers.iter().map(|l| l.id)))
            {
                None
            } else {
                self.dirty_spans_at(old, item, heard, nested_outside, depth + 1, seen)
            };
            if inner.as_ref().is_some_and(Vec::is_empty) {
                continue;
            }
            touched.push(l.id);
            nested.extend(shown(l, &new_c, &n, inner));
        }
        if Arc::ptr_eq(&new_c, &old_c) && touched.is_empty() && !reads_elsewhere {
            return Some(vec![]);
        }
        let picture = |p: &Project, c: &Comp| {
            let mut c = c.clone();
            let quiet = p.silent_layers(comp, &c, heard);
            c.layers.retain(|l| !quiet.contains(&l.id));
            c
        };
        let (a, b) = (picture(old, &old_c), picture(self, &new_c));
        let elsewhere = heard.expressions && (outside || !new_c.same_pixels_with(&old_c, true, &|l| heard.contains(comp, l)) || !touched.is_empty());
        // Swarm-preview (flag-off): index-seeded expressions are judged on
        // the unfiltered comps, because silent layers (music, video-off)
        // still count in a layer's real index even though `picture` strips
        // them before `changed_spans`.
        let cfg = SwarmPreviewConfig::from_env();
        let extra = extra_reached(&new_c, &old_c, cfg);
        let changes = SpanChanges { elsewhere, touched: &touched, extra_reached: &extra };
        let mut spans = b.changed_spans_cfg(&a, heard.expressions, &|l| heard.contains(comp, l), changes, cfg)?;
        spans.extend(nested);
        // Collapse exact repeats before memoizing, or aligned copies multiply them at every
        // level. Keep first-seen order and all distinct cuts, even when the spans overlap.
        if spans.is_sorted() {
            spans.dedup();
        } else {
            let mut unique = std::collections::HashSet::new();
            spans.retain(|&span| unique.insert(span));
        }
        Some(spans)
    }
}

/// The comp-time spans of `outer` where its precomp layer `l` shows the spans `inner` of its comp
/// `n` (`None`: all of it), widened by `outer`'s shutter. A time remap, Responsive Design
/// timing or an effect reading the layer at other times (Echo, Posterize Time…: [`reads_other_frames`],
/// or an effect picking the layer itself) can show any nested time anywhere: then the layer's
/// whole span.
fn shown(l: &Layer, outer: &Comp, n: &Comp, inner: Option<Vec<(Tick, Tick)>>) -> Vec<(Tick, Tick)> {
    let (before, after) = outer.shutter_margin();
    let whole = vec![(l.in_point - before, l.out_point + after)];
    let responsive = (l.stretch - 100.0).abs() > 1e-9 && n.markers.iter().any(|m| m.protected && m.duration > Tick::ZERO);
    let Some(inner) = inner else { return whole };
    if l.props.get("timeRemap").is_some() || responsive || reads_itself_elsewhen(l) {
        return whole;
    }
    // (a nested frame either side: Preserve Frame Rate holds nested frames, Frame Blending mixes
    // neighbours)
    let fd = n.frame_duration();
    inner
        .into_iter()
        .filter_map(|(s, e)| {
            let (x, y) = (l.comp_time(s - fd), l.comp_time(e + fd));
            let (lo, hi) = (x.min(y).max(l.in_point), x.max(y).min(l.out_point));
            (lo <= hi).then(|| (lo - before, hi + after))
        })
        .collect()
}

/// Some effect of `l` reads the layer at other times ([`reads_other_frames`]) or picks the layer
/// itself (a layer parameter set to its own layer).
fn reads_itself_elsewhen(l: &Layer) -> bool {
    let time_fx = |c: &Node| matches!(c, Node::Group(f) if matches!(&f.kind, GroupKind::Effect { effect } if reads_other_frames(effect)));
    l.picked_layers().contains(&l.id) || l.props.group("effects").is_some_and(|e| e.children.iter().any(time_fx))
}

/// Expression layers an edit reaches over their whole span because their
/// index in the full comp shifted (`wiggle()`/`random()` seed from it), or
/// because the layers changed relative order (an expression can look a
/// layer up by number through a name its text does not show). Empty unless
/// swarm-preview is enabled.
pub(crate) fn extra_reached(new_c: &Comp, old_c: &Comp, cfg: &SwarmPreviewConfig) -> Vec<LayerId> {
    if !cfg.enabled {
        return Vec::new();
    }
    fn any_expression(g: &super::PropGroup) -> bool {
        g.children.iter().any(|c| match c {
            Node::Prop(p) => p.expr.is_some(),
            Node::Group(g) => any_expression(g),
        })
    }
    let new_idx = new_c.layer_indices();
    let old_idx = old_c.layer_indices();
    let new_common = new_c.layers.iter().map(|l| l.id).filter(|id| old_idx.contains_key(id));
    let old_common = old_c.layers.iter().map(|l| l.id).filter(|id| new_idx.contains_key(id));
    let reordered = new_common.ne(old_common);
    new_c
        .layers
        .iter()
        .filter(|l| any_expression(&l.props))
        .filter(|l| reordered || old_idx.get(&l.id).is_some_and(|&i| new_idx.get(&l.id).is_some_and(|&j| i != j)))
        .map(|l| l.id)
        .collect()
}
