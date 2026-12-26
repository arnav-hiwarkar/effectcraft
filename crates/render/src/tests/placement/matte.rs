use super::*;
use crate::Image;
use crate::color::{PxRect, Region};
use effectcraft_project::{Layer, Sampling};

const KINDS: [MatteKind; 4] = [MatteKind::Alpha, MatteKind::Luma, MatteKind::AlphaInverted, MatteKind::LumaInverted];

/// Keep both placements on the full canvas. This bypasses the pair crop
/// and the small-matte restriction on the output's quantization region.
fn compare(r: &Renderer<'_>, ctx: &EvalCtx<'_>, layer: &Layer, backdrop: &Image) -> Region {
    let (mut actual, mut full) = (backdrop.clone(), backdrop.clone());
    let mut iso = Image::new(full.width, full.height);
    let body = r.styled_to_blend(r.styled(ctx, layer, None).unwrap()).body;
    r.place(ctx, layer, &body, &mut iso, BlendMode::Normal, 1.0);
    r.composite_iso(ctx, layer, iso, &mut full, ctx.opacity(layer) as f32);
    let changed = r.draw_layer(ctx, layer, &mut actual, false);
    for (i, (p, q)) in actual.data.iter().zip(&full.data).enumerate() {
        assert_eq!(p.map(f32::to_bits), q.map(f32::to_bits), "pixel {i}, {:?}, {:?}", layer.track_matte, layer.blend_mode);
        if p != &backdrop.data[i] {
            let (x, y) = (i as u32 % full.width, i as u32 / full.width);
            match changed {
                Region::Rect(b) => assert!((b.x0..b.x1).contains(&x) && (b.y0..b.y1).contains(&y)),
                Region::Full => {}
                Region::Empty => panic!("missing dirty region at {x},{y}"),
            }
        }
    }
    changed
}

#[test]
fn asymmetric_shutters_keep_the_full_canvas_sampling_grid_and_inverted_exterior() {
    for large_fill in [true, false] {
        let (mut p, cid, comp) = setup();
        let (large, small) = ((221, 121), (19, 15));
        let ((mw, mh), (fw, fh)) = if large_fill { (small, large) } else { (large, small) };
        let mut matte = solid(&mut p, &comp, [0.16, 0.62, 0.85], mw, mh);
        let mut fill = solid(&mut p, &comp, [0.9, 0.1, 0.7], fw, fh);
        matte.switches.video = false;
        let end = Tick::from_seconds_f64(1.0);
        for (layer, big) in [(&mut matte, !large_fill), (&mut fill, large_fill)] {
            let x = if big { 100.125 } else { 8.75 };
            let y = if big { 50.125 } else { 12.625 };
            layer.props.prop_mut("transform/position").unwrap().keys =
                vec![Keyframe::new(Tick::ZERO, Value::Vec3([x - 37.0, y, 0.0])), Keyframe::new(end, Value::Vec3([x + 37.0, y, 0.0]))];
            layer.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(68.0);
            layer.props.prop_mut("transform/rotation").unwrap().value = Value::Scalar(4.5);
            layer.switches.motion_blur = true;
            layer.switches.sampling = if big { Sampling::Bicubic } else { Sampling::Bilinear };
        }
        let matte_id = matte.id;
        let c = p.comp_mut(cid).unwrap();
        c.enable_motion_blur = true;
        c.layers.extend([matte, fill]);
        let mut backdrop = Image::new(199, 99);
        for (i, pixel) in backdrop.data.iter_mut().enumerate() {
            let v = (i % 127) as f32 / 127.0;
            *pixel = [v * 0.25, v * 0.5, v, v];
        }
        for shutter in [false, true] {
            let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: shutter, ..Default::default() });
            let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::from_seconds_f64(0.5));
            let mut layer = ctx.comp.layers[1].clone();
            for kind in KINDS {
                layer.track_matte = Some(TrackMatte { layer: matte_id, kind });
                for (mode, preserve) in [(BlendMode::Normal, false), (BlendMode::Screen, true), (BlendMode::Dissolve, false)] {
                    layer.blend_mode = mode;
                    layer.preserve_transparency = preserve;
                    let changed = compare(&r, &ctx, &layer, &backdrop);
                    if large_fill && matches!(kind, MatteKind::Alpha | MatteKind::Luma) {
                        let Region::Rect(b) = changed else { panic!("expected bounded matte coverage") };
                        assert!((b.x1 - b.x0) * (b.y1 - b.y0) < backdrop.width * backdrop.height / 4);
                    }
                }
            }
        }
    }
}

#[test]
fn empty_or_disjoint_masks_have_opposite_support_when_inverted() {
    let (mut p, cid, comp) = setup();
    let mut matte = solid(&mut p, &comp, [0.7; 3], 11, 13);
    matte.out_point = Tick::from_seconds_f64(0.5);
    matte.props.prop_mut("transform/position").unwrap().value = Value::Vec3([31.5, 66.0, 0.0]);
    let matte_id = matte.id;
    let fill = solid(&mut p, &comp, [0.75; 3], 209, 115);
    p.comp_mut(cid).unwrap().layers.extend([matte, fill]);
    let backdrop = Image::filled(200, 100, [0.1, 0.2, 0.3, 0.4]);
    for (clip, time) in [(Some(PxRect { x0: 89, y0: 1, x1: 120, y1: 70 }), Tick::ZERO), (None, Tick::from_seconds_f64(0.5))] {
        let r = Renderer { clip, ..Renderer::new(&p, &NoFootage, Default::default()) };
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), time);
        let mut layer = ctx.comp.layers[1].clone();
        for kind in KINDS {
            layer.track_matte = Some(TrackMatte { layer: matte_id, kind });
            compare(&r, &ctx, &layer, &backdrop);
            let mut image = backdrop.clone();
            r.draw_layer(&ctx, &layer, &mut image, false);
            assert_eq!(image == backdrop, matches!(kind, MatteKind::Alpha | MatteKind::Luma));
        }
    }
}
