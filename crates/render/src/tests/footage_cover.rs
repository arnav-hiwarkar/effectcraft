//! Footage without transparency that fills the frame hides the layers below it, once it was read.

use std::sync::{Arc, Mutex};

use effectcraft_color::Label;
use effectcraft_keyframe::Value;
use effectcraft_project::{AlphaMode, BitDepth, Footage, FootageKind, ItemId, ItemKind, Layer, LayerSource, Project, build};
use effectcraft_raster::Pack;
use effectcraft_time::Tick;

use super::{add_effect_200, setup, solid};
use crate::color::PxRect;
use crate::{FootageSource, Image, RenderOpts, Renderer};

/// Movies filled with a pattern, except the one that is `lost`; notes which are read.
#[derive(Default)]
struct Reel {
    lost: Option<ItemId>,
    read: Mutex<Vec<ItemId>>,
}

impl FootageSource for Reel {
    fn frame(&self, item: ItemId, f: &Footage, _: Tick) -> Option<Arc<Image>> {
        self.read.lock().unwrap().push(item);
        if self.lost == Some(item) {
            return None;
        }
        let mut img = Image::new(f.width, f.height);
        for (i, p) in img.data.iter_mut().enumerate() {
            let v = ((i * 7 + item.0 as usize * 31) % 101) as f32 / 101.0;
            let a = if f.alpha == AlphaMode::Ignore || i % 3 > 0 { 1.0 } else { 0.5 };
            *p = [v * a, (1.0 - v) * a, 0.25 * a, a];
        }
        Some(Arc::new(img))
    }
}

struct Scene {
    p: Project,
    cid: ItemId,
    top: ItemId,
    bottom: ItemId,
}

/// A movie of `size` over a blurred solid over a blurred movie.
fn scene(depth: BitDepth, size: (u32, u32), change: impl Fn(&mut Footage, &mut Layer)) -> Scene {
    let (mut p, cid, comp) = setup();
    p.settings.bit_depth = depth;
    let clip = |path: &str, (width, height): (u32, u32)| Footage {
        path: path.into(),
        kind: FootageKind::Video,
        has_video: true,
        width,
        height,
        pixel_aspect: 1.0,
        duration: comp.duration,
        frame_rate: comp.frame_rate,
        alpha: AlphaMode::Ignore,
        loop_count: 1,
        ..Default::default()
    };
    let mut f = clip("top.mp4", size);
    let mut cover = build::layer(&mut p, &comp, "Top", LayerSource::Null, size, None);
    change(&mut f, &mut cover);
    let top = p.add_item("Top", Label::Aqua, None, ItemKind::Footage(f));
    cover.source = LayerSource::Footage { item: top };
    let bottom = p.add_item("Bottom", Label::Aqua, None, ItemKind::Footage(clip("bottom.mp4", (200, 100))));
    let mut back = build::layer(&mut p, &comp, "Bottom", LayerSource::Footage { item: bottom }, (200, 100), None);
    let mut soft = solid(&mut p, &comp, [0.9, 0.3, 0.1], 120, 60);
    for l in [&mut back, &mut soft] {
        add_effect_200(&mut p, l, "ec.blur.gaussian", &[("blurriness", Value::Scalar(8.0))]);
    }
    p.comp_mut(cid).unwrap().layers.extend([cover, soft, back]);
    Scene { p, cid, top, bottom }
}

impl Scene {
    /// The frame, the same as with every layer drawn, and whether the bottom movie was read for it.
    fn draw(&self, lost: Option<ItemId>) -> (Image, bool) {
        let reel = Reel { lost, ..Default::default() };
        let img = Renderer::new(&self.p, &reel, RenderOpts::default()).comp_frame_cpu(self.cid, Tick::ZERO);
        let read = reel.read.lock().unwrap().contains(&self.bottom);
        let (all, profile) = (Reel { lost, ..Default::default() }, Default::default());
        let mut r = Renderer::new(&self.p, &all, RenderOpts::default());
        // (a profile lists every layer, so each is drawn)
        r.profile = Some(&profile);
        assert_eq!(img, r.comp_frame_cpu(self.cid, Tick::ZERO));
        (img, read)
    }
}

#[test]
fn footage_that_fills_the_frame_hides_what_is_below_it() {
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        assert!(!scene(depth, (200, 100), |_, _| ()).draw(None).1, "{depth:?}");
        assert!(!scene(depth, (240, 130), |_, _| ()).draw(None).1, "{depth:?}, larger than the frame");
    }
}

#[test]
fn footage_that_leaves_anything_to_see_or_cannot_be_read_hides_nothing() {
    let set = |path: &'static str, v: Value| move |_: &mut Footage, l: &mut Layer| l.props.prop_mut(path).unwrap().value = v.clone();
    for depth in [BitDepth::Bpc8, BitDepth::Bpc32] {
        let full = scene(depth, (200, 100), |_, _| ());
        let (img, read) = full.draw(Some(full.top));
        assert!(read && img.get(100, 50)[3] > 0.0, "the layers below show without the picture");
        assert!(scene(depth, (200, 100), |f, _| f.alpha = AlphaMode::Straight).draw(None).1);
        assert!(scene(depth, (200, 100), set("transform/opacity", Value::Scalar(99.0))).draw(None).1);
        assert!(scene(depth, (200, 100), set("transform/position", Value::Vec3([100.5, 50.0, 0.0]))).draw(None).1);
        assert!(scene(depth, (200, 100), set("transform/rotation", Value::Scalar(2.0))).draw(None).1);
        assert!(scene(depth, (198, 100), |_, _| ()).draw(None).1);
    }
}

#[test]
fn a_strict_export_fails_on_hidden_footage_that_is_missing_but_not_otherwise() {
    let full = scene(BitDepth::Bpc8, (200, 100), |_, _| ());
    let expected = full.draw(None).0;
    for lost in [None, Some(full.bottom)] {
        let (reel, failure) = (Reel { lost, ..Default::default() }, Default::default());
        let mut r = Renderer::new(&full.p, &reel, RenderOpts::default());
        r.vector_failure = Some(&failure);
        assert_eq!(r.comp_frame_cpu(full.cid, Tick::ZERO), expected);
        assert!(reel.read.lock().unwrap().contains(&full.bottom));
        assert_eq!(failure.get().is_some_and(|why| why.contains("bottom.mp4")), lost.is_some());
    }
}

/// A small part of the frame is kept on its own: the cover is judged by that part.
#[test]
fn a_part_of_the_frame_under_a_cover_matches_the_whole() {
    let full = scene(BitDepth::Bpc8, (200, 100), |_, _| ());
    let whole = full.draw(None).0.packed(Pack::Straight);
    let part = PxRect { x0: 37, y0: 21, x1: 90, y1: 58 };
    let reel = Reel::default();
    let r = Renderer::new(&full.p, &reel, RenderOpts::default());
    let rows = (part.y0 as usize..part.y1 as usize).flat_map(|y| &whole[(y * 200 + part.x0 as usize) * 4..(y * 200 + part.x1 as usize) * 4]);
    assert!(r.comp_region_packed(full.cid, Tick::ZERO, part, Pack::Straight).iter().eq(rows));
    assert!(!reel.read.lock().unwrap().contains(&full.bottom));
}
