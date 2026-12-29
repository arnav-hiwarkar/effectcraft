//! Shadow control for the PNG census. Prove stillness over the entire root
//! interval, so no sampled key or pixel ever leaves this walk. A placement
//! can have its own transform, but every edge must preserve time and look.

use std::collections::{HashMap, HashSet};

use effectcraft_color::BlendMode;
use effectcraft_project::render_queue::FrameSample;
use effectcraft_project::{ItemId, ItemKind, Layer, LayerSource, Switches};
use effectcraft_time::Tick;

use super::{MAX_DEPTH, MAX_VISITS};
use crate::Renderer;

#[derive(Default)]
struct Proof {
    // None while active. Reusing a completion at a different depth could
    // conceal the renderer's nesting limit.
    children: HashMap<ItemId, Option<(usize, u64)>>,
    visits: usize,
}

impl Renderer<'_> {
    /// Diagnostic only. Count (distinct layer definitions, expanded visits
    /// per ordinary held walk) for a static CPU job with repeated children.
    /// Pass the first and last output samples of the monotone sequence.
    pub fn static_child_visits(&self, root: ItemId, endpoints: [FrameSample; 2]) -> Result<(usize, u64), &'static str> {
        if self.job.is_none() || self.depth != 0 || self.opts.backend != crate::Backend::Cpu || self.opts.draft {
            return Err("renderer");
        }
        let comp = self.project.comp(root).ok_or("missing_comp")?;
        if !endpoints.into_iter().all(|sample| matches!(sample, FrameSample::Progressive(t) if comp.covers(t))) {
            return Err("sampling");
        }
        let mut proof = Proof::default();
        let expanded = proof.visit(self, root, comp.duration, 0)?;
        if expanded <= proof.visits as u64 {
            return Err("no_sharing");
        }
        Ok((proof.visits, expanded))
    }
}

impl Proof {
    fn visit(&mut self, r: &Renderer, id: ItemId, duration: Tick, depth: usize) -> Result<u64, &'static str> {
        if depth > MAX_DEPTH {
            return Err("depth");
        }
        if let Some(entry) = self.children.get(&id) {
            let (at, count) = entry.ok_or("cycle")?;
            return (at == depth).then_some(count).ok_or("mixed_depth");
        }
        self.children.insert(id, None);
        let item = r.project.item(id).ok_or("missing_comp")?;
        let comp = item.as_comp().ok_or("missing_comp")?;
        if item.id != id || item.proxy.is_some() || comp.preserve_frame_rate || comp.preserve_resolution || comp.duration < duration {
            return Err("comp");
        }
        let ctx = r.ctx(id, comp, Tick::ZERO);
        let mut ids = HashSet::new();
        let mut expanded = 0_u64;
        for layer in &comp.layers {
            self.visits += 1;
            if self.visits > MAX_VISITS {
                return Err("budget");
            }
            if !ids.insert(layer.id) || !r.independent_2d(&ctx, layer) || !plain(layer, duration) {
                return Err("layer");
            }
            // Count each ordered slot, even on a hit. The original Walk
            // still charges all of them and alone determines actual runs.
            expanded = expanded.checked_add(1).ok_or("overflow")?;
            match layer.source {
                LayerSource::Comp { item } => {
                    let child = self.visit(r, item, duration, depth + 1)?;
                    expanded = expanded.checked_add(child).ok_or("overflow")?;
                }
                LayerSource::Solid { item } => {
                    let solid = r.project.item(item).ok_or("missing_solid")?;
                    if solid.id != item || solid.proxy.is_some() || !matches!(solid.kind, ItemKind::Solid(_)) {
                        return Err("solid");
                    }
                }
                _ => return Err("source"),
            }
        }
        self.children.insert(id, Some((depth, expanded)));
        Ok(expanded)
    }
}

fn plain(layer: &Layer, duration: Tick) -> bool {
    layer.switches == Switches::default()
        && layer.blend_mode == BlendMode::Normal
        && layer.in_point <= Tick::ZERO
        && layer.out_point >= duration
        && layer.start_time == Tick::ZERO
        && layer.stretch == 100.0
        && layer.props.get("timeRemap").is_none()
        && !layer.props.any_animated()
        && layer.track_matte.is_none()
        && layer.masks().is_none_or(|m| m.children.is_empty())
        && layer.effects().is_none_or(|fx| fx.children.is_empty())
        && layer.layer_styles().is_none()
        && !crate::fx_host::has_essential_overrides(layer)
}

#[cfg(test)]
mod tests {
    use effectcraft_color::Label;
    use effectcraft_keyframe::{Keyframe, Value};
    use effectcraft_project::{Comp, Project, Quality, Solid, build};
    use effectcraft_time::FrameRate;

    use super::super::{KeyHasher, KeyState, Walk};
    use super::{BlendMode, FrameSample, ItemId, ItemKind, LayerSource, MAX_VISITS, Renderer, Tick};
    use crate::NoFootage;

    fn tower(levels: usize) -> (Project, ItemId, ItemId) {
        let mut p = Project::default();
        let empty = || Comp::new(12, 8, FrameRate::FPS_30, Tick::from_seconds_f64(1.0));
        let mut leaf = empty();
        let item = p.add_item("Red", Label::Red, None, ItemKind::Solid(Solid { color: [1., 0., 0.], width: 3, height: 4, pixel_aspect: 1. }));
        let card = build::layer(&mut p, &leaf, "Card", LayerSource::Solid { item }, (3, 4), None);
        leaf.layers.push(card);
        let leaf = p.add_item("Leaf", Label::Red, None, ItemKind::Comp(leaf.into()));
        let mut root = leaf;
        for _ in 0..levels {
            let mut comp = empty();
            for x in [3., 5., 7., 9.] {
                let mut l = build::layer(&mut p, &comp, "Tile", LayerSource::Comp { item: root }, (12, 8), None);
                l.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, 4., 0.]);
                comp.layers.push(l);
            }
            root = p.add_item("Group", Label::Red, None, ItemKind::Comp(comp.into()));
        }
        (p, root, leaf)
    }

    #[test]
    fn shared_visits_match_the_expanded_walk_on_both_sides_of_the_limit() {
        for levels in [6, 7] {
            let (p, root, _) = tower(levels);
            let mut r = Renderer::new(&p, &NoFootage, Default::default());
            r.job = Some(1);
            let times = [Tick::ZERO, FrameRate::FPS_30.tick_of(29)];
            let (unique, expanded) = r.static_child_visits(root, times.map(FrameSample::Progressive)).unwrap();
            assert_eq!(unique, p.items.values().filter_map(|i| i.as_comp()).map(|c| c.layers.len()).sum::<usize>());
            assert!(expanded > unique as u64);
            let mut first = None;
            for t in times {
                let ctx = r.ctx(root, p.comp(root).unwrap(), t);
                let mut h = KeyHasher::start();
                let mut walk = Walk::new(&r);
                walk.visits = MAX_VISITS * 2;
                walk.comp(&mut h, &ctx, r.comp_motion_blur(&ctx), 0).unwrap();
                assert_eq!(expanded, (MAX_VISITS * 2 - walk.visits) as u64);
                assert_eq!(*first.get_or_insert(h.key()), h.key());
                assert_eq!(r.held_key(root, t), (levels == 6).then_some(h.key()));
            }
        }
    }

    #[test]
    fn fresh_pixels_expose_a_one_tick_change_below_repeated_placements() {
        let (mut p, root, leaf) = tower(2);
        let frames = |p: &Project| {
            let mut r = Renderer::new(p, &NoFootage, Default::default());
            r.job = Some(1);
            let endpoints = [Tick::ZERO, Tick(1)].map(FrameSample::Progressive);
            (r.static_child_visits(root, endpoints), r.comp_frame(root, Tick::ZERO), r.comp_frame(root, Tick(1)))
        };
        let (proof, a, b) = frames(&p);
        assert!(proof.is_ok());
        assert_eq!(a, b);
        let opacity = p.comp_mut(leaf).unwrap().layers[0].props.prop_mut("transform/opacity").unwrap();
        opacity.keys = vec![Keyframe::new(Tick::ZERO, Value::Scalar(100.)).hold(), Keyframe::new(Tick(1), Value::Scalar(0.))];
        let (proof, a, b) = frames(&p);
        assert!(proof.is_err());
        assert_ne!(a, b);
    }

    #[test]
    fn coverage_stops_before_the_end_and_excludes_fields() {
        let (p, root, _) = tower(1);
        let mut r = Renderer::new(&p, &NoFootage, Default::default());
        r.job = Some(1);
        let first = FrameSample::Progressive(Tick::ZERO);
        let end = p.comp(root).unwrap().duration;
        assert!(r.static_child_visits(root, [first, FrameSample::Progressive(end - Tick(1))]).is_ok());
        assert!(r.static_child_visits(root, [first, FrameSample::Progressive(end)]).is_err());
        let field = FrameSample::Fields { first: Tick::ZERO, second: Tick(1), upper_first: true };
        assert!(r.static_child_visits(root, [field; 2]).is_err());
    }

    #[test]
    fn another_placement_cannot_bypass_context_or_cycle_checks() {
        let (p, root, leaf) = tower(2);
        for change in 0..6 {
            let mut p = p.clone();
            let layers = &mut p.comp_mut(root).unwrap().layers;
            let id = layers[0].id;
            let last = &mut layers[3];
            match change {
                0 => last.switches.quality = Quality::Draft,
                1 => last.start_time = Tick(1),
                2 => last.source = LayerSource::Comp { item: leaf },
                3 => last.source = LayerSource::Comp { item: root },
                4 => last.blend_mode = BlendMode::DancingDissolve,
                _ => last.id = id,
            }
            let mut r = Renderer::new(&p, &NoFootage, Default::default());
            r.job = Some(1);
            assert!(r.static_child_visits(root, [Tick::ZERO, Tick(1)].map(FrameSample::Progressive)).is_err(), "change {change}");
        }
    }
}
