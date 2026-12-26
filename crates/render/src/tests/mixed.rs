//! Layers with a track matte or motion blur give the same pixels made a row at a time as in whole
//! pictures of the canvas, which a renderer that times each layer still takes.

use effectcraft_keyframe::{Keyframe, Value};
use effectcraft_project::{BitDepth, Comp, ItemId, Layer, MatteKind, Project, TrackMatte};
use effectcraft_time::{FrameRate, Tick};

use super::{setup, solid};
use crate::{NoFootage, RenderOpts, Renderer};

fn set(l: &mut Layer, path: &str, v: Value) {
    l.props.prop_mut(path).unwrap().value = v;
}

fn same_as_whole_pictures(p: &Project, comp: ItemId, t: Tick, what: &str) {
    let rows = Renderer::new(p, &NoFootage, RenderOpts::default());
    let times = std::sync::Mutex::default();
    let whole = Renderer { profile: Some(&times), ..Renderer::new(p, &NoFootage, RenderOpts::default()) };
    let (got, want) = (rows.comp_frame(comp, t), whole.comp_frame(comp, t));
    assert!(want.data.iter().any(|p| *p != want.data[0]), "{what}: nothing to see");
    assert!(got.data.iter().flatten().all(|v| v.is_finite()), "{what}: nonfinite pixel after quantization");
    let bits = |p: &[f32; 4]| p.map(f32::to_bits);
    let differ = got.data.iter().zip(&want.data).position(|(a, b)| bits(a) != bits(b));
    assert_eq!(differ.map(|i| (i % 200, i / 200, got.data[i], want.data[i])), None, "{what}");
}

/// A white square seen through a larger square, over grey.
fn matted(depth: BitDepth, edit: impl FnOnce(&mut Project, &mut Comp, &mut Layer, &mut Layer)) -> (Project, ItemId) {
    let (mut p, cid, mut comp) = setup();
    p.settings.bit_depth = depth;
    let mut matte = solid(&mut p, &comp, [1.0; 3], 90, 70);
    matte.switches.video = false;
    let mut l = solid(&mut p, &comp, [1.0; 3], 40, 40);
    l.track_matte = Some(TrackMatte { layer: matte.id, kind: MatteKind::Alpha });
    edit(&mut p, &mut comp, &mut l, &mut matte);
    let back = solid(&mut p, &comp, [0.2, 0.4, 0.6], 200, 60);
    comp.layers.extend([matte, l, back]);
    *p.comp_mut(cid).unwrap() = comp;
    (p, cid)
}

fn moving(comp: &mut Comp, l: &mut Layer) {
    comp.enable_motion_blur = true;
    l.switches.motion_blur = true;
    let at = |k: i64, x: f64| Keyframe::new(FrameRate::FPS_30.tick_of(k), Value::Vec3([x, 50.0, 0.0]));
    l.props.prop_mut("transform/position").unwrap().keys = vec![at(0, 70.0), at(4, 130.0)];
}

#[test]
fn opacity_above_all_of_it() {
    let t = FrameRate::FPS_30.tick_of(2);
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16] {
        for (layer, matte) in [(60.0, 80.0), (150.0, 50.0), (50.0, 150.0)] {
            let opacity = |l: &mut Layer, v: f64| set(l, "transform/opacity", Value::Scalar(v));
            let (p, cid) = matted(depth, |_, _, l, m| {
                opacity(l, layer);
                opacity(m, matte);
            });
            same_as_whole_pictures(&p, cid, t, &format!("{depth:?}, a layer of {layer}% through a matte of {matte}%"));
            let (p, cid) = matted(depth, |_, comp, l, _| {
                opacity(l, layer);
                l.track_matte = None;
                moving(comp, l);
            });
            same_as_whole_pictures(&p, cid, t, &format!("{depth:?}, a moving layer of {layer}%"));
        }
    }
}

/// Such a matte changes the canvas beside the layer too.
#[test]
fn mattes_with_pixels_that_are_no_numbers() {
    let t = FrameRate::FPS_30.tick_of(2);
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16] {
        let (p, cid) = matted(depth, |_, comp, _, m| {
            set(m, "transform/opacity", Value::Scalar(1e100));
            moving(comp, m);
        });
        same_as_whole_pictures(&p, cid, t, &format!("{depth:?}, endless opacity"));
    }
    for (opacity, what) in [(40.0, "a style"), (1e100, "a style of endless opacity")] {
        let (p, cid) = matted(BitDepth::Bpc8, |p, comp, l, m| {
            l.track_matte = Some(TrackMatte { layer: m.id, kind: MatteKind::Luma });
            let mut next = p.next_id;
            effectcraft_project::styles::add_style(m, &mut effectcraft_project::build::Ids(&mut next), "colorOverlay", &comp.global_light, true).unwrap();
            p.next_id = next;
            set(m, "layerStyles/colorOverlay/opacity", Value::Scalar(opacity));
        });
        same_as_whole_pictures(&p, cid, t, what);
    }
}
