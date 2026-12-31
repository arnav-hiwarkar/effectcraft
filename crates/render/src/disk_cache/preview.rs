//! Live, exact CPU previews. The session's DiskCache is the rendezvous, but
//! ordinary viewer disk entries do not prove which compositor ran, or whether
//! conversion to display bytes was lossless. Never admit one from disk.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};

use effectcraft_project::{BitDepth, Comp, FrameBlend, GroupKind, ItemId, ItemKind, LayerSource, Project, ProjectSettings, Solid};
use effectcraft_raster::{Image, Pack, expand_u8};
use effectcraft_time::Tick;
use rayon::prelude::*;

use crate::color::PxRect;
use crate::{RenderOpts, Renderer};

const MAX_FRAMES: usize = 1024;
const MAX_LAYER_VISITS: usize = 512;
const MAX_NESTING: usize = 8;

// Weak ownership leaves the existing viewer in charge of pixel lifetime.
// The callback abstracts over the frontend's image type, with no UI dependency.
type Pixels = Box<dyn AsRef<[u8]> + Send + Sync>;
type BorrowPixels = Arc<dyn Fn() -> Option<Pixels> + Send + Sync>;

struct Viewer<T>(Arc<T>, fn(&T) -> &[u8]);

impl<T> AsRef<[u8]> for Viewer<T> {
    fn as_ref(&self) -> &[u8] {
        (self.1)(&self.0)
    }
}

/// A live viewer image held only while a single export sample is converted.
pub struct PreviewFrame {
    width: u32,
    height: u32,
    pixels: Pixels,
}

#[derive(Default)]
pub struct PreviewCache(Mutex<Option<Series>>);

struct Series {
    id: ItemId,
    comp: Weak<Comp>,
    nested: BTreeMap<ItemId, Weak<Comp>>,
    nested_switches: bool,
    settings: ProjectSettings,
    solids: Vec<(ItemId, Solid)>,
    cuts: Option<Vec<Tick>>,
    frames: VecDeque<(Tick, BorrowPixels)>,
}

fn solid(project: &Project, id: ItemId) -> Option<&Solid> {
    let item = project.item(id)?;
    let ItemKind::Solid(s) = &item.kind else { return None };
    item.proxy.is_none().then_some(s)
}

impl Series {
    fn new(r: &Renderer, id: ItemId, comp: &Arc<Comp>) -> Option<Self> {
        let project = r.project;
        if project.settings.comment.len() > 4096 {
            return None;
        }
        let mut solids = Vec::new();
        let mut nested = BTreeMap::new();
        // Bound the expanded work including repeated instances. A cyclic path
        // necessarily runs out of depth or visits. Never render a child alone:
        // its time, quality and shutter can all depend on the enclosing comp.
        let mut pending = vec![(comp.clone(), 0)];
        let mut remaining = MAX_LAYER_VISITS;
        while let Some((current, depth)) = pending.pop() {
            remaining = remaining.checked_sub(current.layers.len())?;
            if current.essential.is_some() {
                return None;
            }
            for layer in &current.layers {
                match layer.source {
                    LayerSource::Solid { item } => solids.push((item, solid(project, item)?.clone())),
                    LayerSource::Shape | LayerSource::Null => {}
                    LayerSource::Comp { item } => {
                        if depth >= MAX_NESTING
                            || layer.switches.collapse
                            || layer.switches.frame_blend != FrameBlend::Off
                            || crate::fx_host::has_essential_overrides(layer)
                            || project.item(item)?.proxy.is_some()
                        {
                            return None;
                        }
                        let child = project.comp_arc(item)?;
                        nested.insert(item, Arc::downgrade(&child));
                        pending.push((child, depth + 1));
                    }
                    _ => return None,
                }
                if layer.switches.guide || layer.is_3d() || crate::cache::has_expression(&layer.props) {
                    return None;
                }
                if let Some(fx) = layer.effects()
                    && !fx.groups().all(|g| {
                        matches!(&g.kind, GroupKind::Effect { effect } if matches!(effect.as_str(),
                            "ec.blur.gaussian" | "ec.blur.fastbox" | "ec.stylize.glow" | "ec.perspective.dropshadow"))
                    })
                {
                    return None;
                }
            }
        }
        Some(Self {
            id,
            comp: Arc::downgrade(comp),
            nested,
            nested_switches: r.opts.nested_switches,
            settings: project.settings.clone(),
            solids,
            cuts: r.static_activity_cuts(id),
            frames: VecDeque::new(),
        })
    }

    fn matches(&self, project: &Project, id: ItemId, comp: &Arc<Comp>, nested_switches: bool) -> bool {
        self.id == id
            && self.comp.upgrade().is_some_and(|old| Arc::ptr_eq(&old, comp))
            && self.settings == project.settings
            && (self.nested.is_empty() || self.nested_switches == nested_switches)
            && self.nested.iter().all(|(&id, old)| {
                let Some(item) = project.item(id) else { return false };
                let ItemKind::Comp(child) = &item.kind else { return false };
                item.proxy.is_none() && old.upgrade().is_some_and(|old| Arc::ptr_eq(&old, child))
            })
            && self.solids.iter().all(|(id, value)| solid(project, *id) == Some(value))
    }
}

fn eligible(r: &Renderer, id: ItemId) -> Option<Arc<Comp>> {
    // No guides, proxies or 3D layers in this domain. Check nested
    // switch inheritance separately for series with precomps.
    let RenderOpts {
        scale,
        motion_blur: true,
        guides: _,
        draft: false,
        view: None,
        camera: None,
        backend: _,
        roi: None,
        proxy: _,
        nested_switches: _,
        draft_shadows: _,
        skip_hdr_step: false,
    } = r.opts
    else {
        return None;
    };
    if scale != 1.0 || r.depth != 0 || r.clip.is_some() || r.part.is_some() || r.profile.is_some() {
        return None;
    }
    if r.active_accel().is_some() || r.project.settings.bit_depth != BitDepth::Bpc8 || r.project.item(id)?.proxy.is_some() {
        return None;
    }
    r.project.comp_arc(id)
}

impl PreviewCache {
    pub(super) fn clear(&self) {
        if let Ok(mut slot) = self.0.lock() {
            *slot = None;
        }
    }

    /// Render an eligible preview once. Other jobs stay on their usual path.
    /// The conversion must return immutable, premultiplied RGBA viewer pixels.
    pub fn render<T: Send + Sync + 'static>(
        &self,
        r: &Renderer,
        id: ItemId,
        t: Tick,
        convert: impl FnOnce(&Image) -> Arc<T>,
        bytes: fn(&T) -> &[u8],
    ) -> Option<Arc<T>> {
        let comp = eligible(r, id)?;
        let series = Series::new(r, id, &comp)?;
        let log = r.reads?;
        let mut cpu = r.with_accel(None);
        cpu.software_preview = true;
        let image = cpu.comp_frame(id, t);
        let viewer = convert(&image);
        let files = log.files();
        if files.is_complete() && !files.is_unkeyed() && files.is_empty() && !r.footage.called_off() {
            self.offer(series, r.project, t, &image, &viewer, bytes);
        }
        Some(viewer)
    }

    /// Check the actual stored pixels, including alpha, before losing the floats.
    fn offer<T: Send + Sync + 'static>(&self, series: Series, project: &Project, t: Tick, image: &Image, viewer: &Arc<T>, bytes: fn(&T) -> &[u8]) {
        let Some(comp) = series.comp.upgrade() else { return };
        if (image.width, image.height) != (comp.width, comp.height) {
            return;
        }
        let (pixels, tail) = bytes(viewer).as_chunks::<4>();
        if !tail.is_empty()
            || pixels.len() != image.data.len()
            || pixels.len() != comp.width as usize * comp.height as usize
            || !pixels.par_iter().zip(&image.data).with_min_len(4096).all(|(px, p)| expand_u8(*px).map(f32::to_bits) == p.map(f32::to_bits))
        {
            return;
        }
        let weak = Arc::downgrade(viewer);
        let borrow: BorrowPixels = Arc::new(move || -> Option<Pixels> { Some(Box::new(Viewer(weak.upgrade()?, bytes))) });
        let Ok(mut slot) = self.0.lock() else { return };
        if slot.as_ref().is_none_or(|s| !s.matches(project, series.id, &comp, series.nested_switches)) {
            *slot = Some(series);
        }
        let Some(s) = slot.as_mut() else { return };
        if let Some(i) = s.frames.iter().position(|(tick, _)| *tick == t) {
            s.frames.remove(i);
        } else if s.frames.len() >= MAX_FRAMES {
            s.frames.pop_front();
        }
        s.frames.push_back((t, borrow));
    }

    /// Match the actual export snapshot after its render settings overrides.
    /// Never copy pixels under the lock or use a nearby frame.
    pub fn get(&self, r: &Renderer, id: ItemId, t: Tick) -> Option<PreviewFrame> {
        self.lookup(r, id, t, false)
    }

    /// Export may also take a live preview within a proven static interval.
    /// A nested comp or any moving property still requires the exact tick.
    pub fn get_for_export(&self, r: &Renderer, id: ItemId, t: Tick) -> Option<PreviewFrame> {
        self.lookup(r, id, t, true)
    }

    fn lookup(&self, r: &Renderer, id: ItemId, t: Tick, holds: bool) -> Option<PreviewFrame> {
        let comp = eligible(r, id)?;
        let borrow = {
            let slot = self.0.lock().ok()?;
            let s = slot.as_ref().filter(|s| s.matches(r.project, id, &comp, r.opts.nested_switches))?;
            let exact = s.frames.iter().rev().find(|(tick, _)| *tick == t);
            let (_, borrow) = exact.or_else(|| {
                if !holds || r.accel.is_some() || !comp.covers(t) {
                    return None;
                }
                let cuts = s.cuts.as_ref()?;
                let i = cuts.partition_point(|&cut| cut <= t);
                let from = i.checked_sub(1).map(|j| cuts[j]).unwrap_or(Tick::ZERO);
                let to = cuts.get(i).copied().unwrap_or(comp.duration);
                s.frames.iter().rev().find(|(at, _)| *at >= from && *at < to && comp.covers(*at))
            })?;
            Arc::clone(borrow)
        };
        let pixels = borrow()?;
        let len = (comp.width as usize).checked_mul(comp.height as usize)?.checked_mul(4)?;
        (pixels.as_ref().as_ref().len() == len).then_some(PreviewFrame { width: comp.width, height: comp.height, pixels })
    }
}

impl PreviewFrame {
    /// Expand premultiplied bytes exactly as the compositor expands its canvas.
    pub fn expanded(&self) -> Image {
        let data = self.pixels.as_ref().as_ref().as_chunks::<4>().0.par_iter().map(|p| expand_u8(*p)).collect();
        Image { width: self.width, height: self.height, data }
    }

    /// Keep a packed export in bytes, using the regular canvas packer.
    pub fn packed(&self, to: Pack) -> Vec<u8> {
        let mut rgba = self.pixels.as_ref().as_ref().to_vec();
        rgba.as_chunks_mut::<4>().0.par_chunks_mut(4096).for_each(|chunk| to.convert(chunk));
        rgba
    }

    /// Use the live image as the row source. On refusal, pack the same
    /// picture once without re-rendering or changing its read record.
    pub fn packed_with<T>(&self, to: Pack, consume: impl FnOnce(&crate::ByteRows<'_>) -> Option<T>) -> Result<T, Vec<u8>> {
        let rows = crate::ByteRows::preview((self.width, self.height), self.pixels.as_ref().as_ref(), to);
        rows.and_then(|rows| consume(&rows)).ok_or_else(|| self.packed(to))
    }

    /// Extract just the requested damage rectangle. The rest of the frame
    /// stays in the viewer, including for an odd origin or odd row stride.
    pub fn packed_region(&self, rect: PxRect, to: Pack) -> Option<Vec<u8>> {
        if !rect.within(self.width, self.height) || rect.x0 == rect.x1 || rect.y0 == rect.y1 {
            return None;
        }
        let stride = self.width as usize * 4;
        let row = (rect.x1 - rect.x0) as usize * 4;
        let mut part = Vec::with_capacity(row * (rect.y1 - rect.y0) as usize);
        let bytes = self.pixels.as_ref().as_ref();
        for y in rect.y0..rect.y1 {
            let start = y as usize * stride + rect.x0 as usize * 4;
            part.extend_from_slice(bytes.get(start..start + row)?);
        }
        part.as_chunks_mut::<4>().0.par_chunks_mut(4096).for_each(|chunk| to.convert(chunk));
        Some(part)
    }
}

#[cfg(test)]
mod tests {
    use effectcraft_color::Label;
    use effectcraft_project::build;
    use effectcraft_time::FrameRate;

    use super::*;
    use crate::reads::ReadLog;
    use crate::{Backend, NoFootage};

    fn artwork() -> (Project, ItemId, ItemId) {
        let mut project = Project::default();
        let mut comp = Comp::new(17, 13, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let solid = Solid { color: [0.9, 0.2, 0.3], width: 7, height: 9, pixel_aspect: 1.0 };
        let item = project.add_item("Solid", Label::Red, None, ItemKind::Solid(solid));
        let mut layer = build::layer(&mut project, &comp, "Solid", LayerSource::Solid { item }, (7, 9), None);
        layer.props.prop_mut("transform/opacity").unwrap().value = effectcraft_keyframe::Value::Scalar(50.0);
        comp.layers.push(layer);
        let id = project.add_item("Comp", Label::Red, None, ItemKind::Comp(comp.into()));
        (project, id, item)
    }

    #[test]
    fn a_live_export_hold_stops_at_both_edges_and_expires_with_its_owner() {
        let (mut project, id, item) = artwork();
        let layer = &mut project.comp_mut(id).unwrap().layers[0];
        (layer.in_point, layer.out_point) = (Tick(10), Tick(30));
        let log = ReadLog::new();
        let mut r = Renderer::new(&project, &NoFootage, RenderOpts::default());
        r.reads = Some(&log);
        let cache = PreviewCache::default();
        let live = cache.render(&r, id, Tick(15), |img| Arc::new(img.packed(Pack::Premultiplied)), Vec::as_slice).unwrap();
        assert!(cache.get(&r, id, Tick(10)).is_none());
        for at in [Tick(10), Tick(29)] {
            let hit = cache.get_for_export(&r, id, at).unwrap();
            assert_eq!(hit.expanded().data, r.comp_frame(id, at).data);
        }
        for at in [Tick(9), Tick(30)] {
            assert!(cache.get_for_export(&r, id, at).is_none());
        }
        let mut changed = project.clone();
        let ItemKind::Solid(solid) = &mut changed.item_mut(item).unwrap().kind else { panic!() };
        solid.color[1] = 0.7;
        assert!(cache.get_for_export(&Renderer::new(&changed, &NoFootage, r.opts), id, Tick(20)).is_none());
        drop(live);
        assert!(cache.get_for_export(&r, id, Tick(20)).is_none());
    }

    #[test]
    fn live_preview_matches_every_pack_and_expires_with_the_viewer() {
        let (project, id, _) = artwork();
        let log = ReadLog::new();
        let mut r = Renderer::new(&project, &NoFootage, RenderOpts { guides: true, backend: Backend::Auto, ..Default::default() });
        r.reads = Some(&log);
        let image = r.comp_frame(id, Tick::ZERO);
        let cache = PreviewCache::default();
        let convert = |img: &Image| Arc::new(img.packed(Pack::Premultiplied));
        let viewer = cache.render(&r, id, Tick::ZERO, convert, Vec::as_slice).unwrap();
        assert!(viewer.as_chunks::<4>().0.iter().any(|p| p[3] > 0 && p[3] < 255));
        let export = Renderer::new(&project, &NoFootage, RenderOpts::default());
        let hit = cache.get(&export, id, Tick::ZERO).unwrap();
        assert_eq!(hit.expanded().data, image.data);
        for to in [Pack::Premultiplied, Pack::Straight, Pack::Over([0.2, 0.7, 0.9]), Pack::Alpha] {
            assert_eq!(hit.packed(to), image.packed(to));
            let odd = hit.packed_with::<()>(to, |_| panic!("odd dimensions cannot supply complete row pairs"));
            assert_eq!(odd.unwrap_err(), image.packed(to));
            let rect = PxRect { x0: 3, y0: 1, x1: 14, y1: 10 };
            assert_eq!(hit.packed_region(rect, to).unwrap(), image.crop(3, 1, 11, 9).packed(to));
            assert!(hit.packed_region(PxRect { x1: image.width + 1, ..rect }, to).is_none());
        }
        assert!(cache.get(&export, id, Tick(1)).is_none());
        drop(hit);
        drop(viewer);
        assert!(cache.get(&export, id, Tick::ZERO).is_none());
    }

    fn wrap(project: &mut Project, item: ItemId) -> ItemId {
        let mut comp = Comp::new(17, 13, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let layer = build::layer(project, &comp, "Instance", LayerSource::Comp { item }, (17, 13), None);
        comp.layers.push(layer);
        project.add_item("Wrapper", Label::Red, None, ItemKind::Comp(comp.into()))
    }

    #[test]
    fn a_nested_preview_requires_every_generated_input_and_inherited_switch() {
        use effectcraft_keyframe::{Keyframe, Value};

        let (mut project, leaf, paint) = artwork();
        let t = FrameRate::FPS_25.tick_of(5);
        project.comp_mut(leaf).unwrap().layers[0].props.prop_mut("transform/opacity").unwrap().keys =
            vec![Keyframe::new(Tick::ZERO, Value::Scalar(0.0)), Keyframe::new(t, Value::Scalar(50.0))];
        let child = wrap(&mut project, leaf);
        let root = wrap(&mut project, child);
        let cache = PreviewCache::default();
        let reads = ReadLog::new();
        let mut r = Renderer::new(&project, &NoFootage, RenderOpts::default());
        r.reads = Some(&reads);
        let convert = |img: &Image| Arc::new(img.packed(Pack::Premultiplied));
        let live = cache.render(&r, root, t, convert, Vec::as_slice).unwrap();
        let hit = |p: &Project| cache.get(&Renderer::new(p, &NoFootage, r.opts), root, t);
        let expected = r.comp_frame(root, t);
        assert_ne!(expected.data, r.comp_frame(root, Tick::ZERO).data);
        assert_eq!(hit(&project.clone()).unwrap().expanded().data, expected.data);
        assert!(cache.get(&r, root, Tick::ZERO).is_none());
        assert!(cache.get_for_export(&r, root, Tick::ZERO).is_none());
        let opts = RenderOpts { nested_switches: !r.opts.nested_switches, ..r.opts };
        assert!(cache.get(&Renderer::new(&project, &NoFootage, opts), root, t).is_none());

        for id in [child, leaf] {
            let mut edited = project.clone();
            edited.comp_mut(id).unwrap().layers.clear();
            assert!(Arc::ptr_eq(&project.comp_arc(root).unwrap(), &edited.comp_arc(root).unwrap()));
            assert!(hit(&edited).is_none());
        }
        let mut edited = project.clone();
        let ItemKind::Solid(s) = &mut edited.item_mut(paint).unwrap().kind else { panic!() };
        s.color[2] = 1.0;
        assert!(hit(&edited).is_none());
        drop(live);
        assert!(hit(&project).is_none());
    }

    #[test]
    fn nested_proof_rejects_external_leaves_cycles_and_instance_changes() {
        let (mut project, leaf, item) = artwork();
        let root = wrap(&mut project, leaf);
        let rejected = |p: &Project| {
            let r = Renderer::new(p, &NoFootage, RenderOpts::default());
            assert!(Series::new(&r, root, &p.comp_arc(root).unwrap()).is_none());
        };
        let mut collapsed = project.clone();
        collapsed.comp_mut(root).unwrap().layers[0].switches.collapse = true;
        rejected(&collapsed);
        for source in [LayerSource::Text, LayerSource::Footage { item }, LayerSource::Comp { item: root }] {
            project.comp_mut(leaf).unwrap().layers[0].source = source;
            rejected(&project);
        }
    }

    #[test]
    fn viewer_only_or_external_sources_cannot_seed_export() {
        let (mut project, id, item) = artwork();
        let cache = PreviewCache::default();
        let rejected = |p: &Project| {
            let log = ReadLog::new();
            let mut r = Renderer::new(p, &NoFootage, RenderOpts { guides: true, ..Default::default() });
            r.reads = Some(&log);
            let convert = |_: &Image| -> Arc<Vec<u8>> { panic!("should decline before drawing") };
            assert!(cache.render(&r, id, Tick::ZERO, convert, Vec::as_slice).is_none());
        };
        project.comp_mut(id).unwrap().layers[0].switches.guide = true;
        rejected(&project);
        project.comp_mut(id).unwrap().layers[0].switches.guide = false;
        for source in [LayerSource::Text, LayerSource::Footage { item }, LayerSource::Comp { item }] {
            project.comp_mut(id).unwrap().layers[0].source = source;
            rejected(&project);
        }
    }

    #[test]
    fn a_shared_comp_alone_does_not_authorize_a_hit() {
        let (project, id, item) = artwork();
        let log = ReadLog::new();
        let mut r = Renderer::new(&project, &NoFootage, RenderOpts::default());
        r.reads = Some(&log);
        let image = r.comp_frame(id, Tick::ZERO);
        let cache = PreviewCache::default();
        let convert = |img: &Image| Arc::new(img.packed(Pack::Premultiplied));
        let viewer = cache.render(&r, id, Tick::ZERO, convert, Vec::as_slice).unwrap();
        assert!(viewer.as_chunks::<4>().0.iter().any(|p| p[3] > 0 && p[3] < 255));
        let hit = |p: &Project, opts| cache.get(&Renderer::new(p, &NoFootage, opts), id, Tick::ZERO).is_some();
        assert!(hit(&project.clone(), r.opts));
        let mut changed = project.clone();
        let ItemKind::Solid(s) = &mut changed.item_mut(item).unwrap().kind else { panic!() };
        s.color[0] = 0.0;
        assert!(!hit(&changed, r.opts));
        let mut edited = project.clone();
        edited.comp_mut(id).unwrap().layers.clear();
        assert!(!hit(&edited, r.opts));
        let mut deep = project.clone();
        deep.settings.bit_depth = BitDepth::Bpc16;
        assert!(!hit(&deep, r.opts));
        assert!(!hit(&project, RenderOpts { scale: 0.99999, ..r.opts }));
        assert!(!hit(&project, RenderOpts { draft: true, ..r.opts }));
        assert!(!hit(&project, RenderOpts { roi: Some([0.0, 0.0, 17.0, 13.0]), ..r.opts }));
        cache.clear();
        assert!(!hit(&project, r.opts));
        let mut changed = image.clone();
        changed.data[0][0] += 0.0001;
        let series = Series::new(&r, id, &project.comp_arc(id).unwrap()).unwrap();
        cache.offer(series, &project, Tick::ZERO, &changed, &viewer, Vec::as_slice);
        assert!(!hit(&project, r.opts));
        log.mark_partial();
        let _partial = cache.render(&r, id, Tick::ZERO, convert, Vec::as_slice).unwrap();
        assert!(!hit(&project, r.opts));
    }
}
