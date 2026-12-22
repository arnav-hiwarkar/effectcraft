use super::*;
use crate::{EvalCtx, Image, NoFootage, RenderOpts, Renderer};
use effectcraft_effects::Buf;

// The same synthetic painted source as `fill_cover.rs`: no installed fonts, the same text
// effect-stack bounds.
fn source(scale: f64) -> Buf {
    let mut img = Image::new(20, 12);
    for y in 2..10 {
        for x in 2..18 {
            let alpha = if x == 2 || x == 17 || y == 2 || y == 9 { 0.5 } else { 1.0 };
            img.set(x, y, [0.8 * alpha, 0.2 * alpha, 0.1 * alpha, alpha]);
        }
    }
    Buf { img, offset: [7.0, -3.0], scale }
}

fn curved(alpha: &str) -> Buf {
    let (mut p, cid, comp) = setup();
    let mut layer = build::layer(&mut p, &comp, "Text", LayerSource::Text, (0, 0), None);
    add_effect_200(&mut p, &mut layer, "ec.color.curves", &[("rgb", Value::Str("0,0 0.5,0.8 1,1".into())), ("alpha", Value::Str(alpha.into()))]);
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = EvalCtx::new(&p, cid, &comp, Tick::ZERO);
    r.apply_effects(&ctx, &layer, source(4.0), false)
}

#[test]
fn curves_cover_the_layer_rectangle_only_when_they_can_paint_transparent_pixels() {
    // A hardened alpha edge still leaves 0 at 0: the buffer stays the size of what was painted.
    let out = curved("0,0 0.25,0 0.75,1 1,1");
    assert!(out.img.width < 128 && out.img.height < 128, "{} x {}", out.img.width, out.img.height);
    // Alpha 0 lifted to a half paints the whole layer, so the layer rectangle is still covered.
    let out = curved("0,0.5 1,1");
    assert!(out.img.width >= 800 && out.img.height >= 400, "{} x {}", out.img.width, out.img.height);
}

#[test]
fn compact_curves_match_the_full_covered_reference() {
    for scale in [0.5, 1.0, 4.0] {
        let (mut p, cid, comp) = setup();
        let mut layer = build::layer(&mut p, &comp, "Text", LayerSource::Text, (0, 0), None);
        add_effect_200(
            &mut p,
            &mut layer,
            "ec.color.curves",
            &[("rgb", Value::Str("0,0 0.5,0.8 1,1".into())), ("alpha", Value::Str("0,0 0.25,0 0.75,1 1,1".into()))],
        );
        let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        let ctx = EvalCtx::new(&p, cid, &comp, Tick::ZERO);
        let input = source(scale);
        let mut covered = input.clone();
        let (size, origin) = ctx.effect_bounds(&layer);
        covered.rebase(origin);
        covered.cover(size);
        covered.rebase([-origin[0], -origin[1]]);
        let actual = r.apply_effects(&ctx, &layer, input, false);
        let reference = r.apply_effects(&ctx, &layer, covered, false);
        assert!(actual.img.width < 128 && actual.img.height < 128, "scale {scale}");
        let mut partial_edge = false;
        let x0 = (-actual.offset[0]).min(-reference.offset[0]) as i32;
        let y0 = (-actual.offset[1]).min(-reference.offset[1]) as i32;
        let x1 = (f64::from(actual.img.width) - actual.offset[0]).max(f64::from(reference.img.width) - reference.offset[0]) as i32;
        let y1 = (f64::from(actual.img.height) - actual.offset[1]).max(f64::from(reference.img.height) - reference.offset[1]) as i32;
        for y in y0..y1 {
            for x in x0..x1 {
                let sample = |b: &Buf| b.img.sample_bilinear(f64::from(x) + b.offset[0] + 0.5, f64::from(y) + b.offset[1] + 0.5);
                let (a, b) = (sample(&actual), sample(&reference));
                partial_edge |= a[3] > 0.0 && a[3] < 1.0 && a[0] > 0.0;
                for c in 0..4 {
                    assert!((a[c] - b[c]).abs() < 1e-5, "scale {scale}, ({x}, {y}), channel {c}: {} != {}", a[c], b[c]);
                }
            }
        }
        assert!(partial_edge, "scale {scale}: partial alpha edge survived");
    }
}
