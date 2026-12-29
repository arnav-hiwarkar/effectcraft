//! Shadow replay of one Classic run followed by a plain 2D cover. Only
//! the full draw is authoritative. In particular the numeric check reads
//! its rounded backdrop, so this cannot justify skipping it in production.
use super::{BlendMode, Buf, EvalCtx, Image, Layer, LightKind, Mat3, PxRect, Renderer, Surface, Tick, composite_pixels, gather};
use crate::three_d::tests::{light, set, setup_sized, solid3};
use crate::{NoFootage, RenderOpts};
use effectcraft_keyframe::Value;
use effectcraft_project::{BitDepth, Quality};

/// One bit per absolute canvas pixel. A set bit requests all fragments
/// there, including every shadow ray. No mask is full demand.
pub(super) struct Demand(Vec<u64>);

impl Demand {
    pub(super) fn needs(&self, i: usize) -> bool {
        self.0[i / 64] & (1 << (i % 64)) != 0
    }

    fn behind(r: &Renderer, ctx: &EvalCtx, run: &[&Layer], above: &[&Layer], body: &Buf, backdrop: &Image) -> Option<Self> {
        // No propagation across a second reader, adjustment or sky boundary.
        let &[cover] = above else { return None };
        if run.is_empty()
            || run.iter().any(|l| !l.is_3d() || l.switches.adjustment || l.environment_background || r.quality(l) == Quality::Wireframe)
            || crate::three_d::adv::active(r, ctx)
            || r.clip.is_some()
            || r.part.is_some()
            || !r.independent_2d(ctx, cover)
            || cover.switches.adjustment
            || cover.switches.collapse
            || cover.track_matte.is_some()
            || cover.preserve_transparency
            || cover.blend_mode != BlendMode::Normal
            || r.quality(cover) == Quality::Wireframe
            || cover.layer_styles().is_some()
            || !cover.masks()?.children.is_empty()
            || !cover.effects()?.children.is_empty()
            || cover.props.any_prop(&mut |p| p.has_expression())
            || r.layer_opacity(ctx, cover) != 1.0
            || (body.img.width, body.img.height) != (backdrop.width, backdrop.height)
            || r.placement(ctx, cover, body).matrices != [Mat3::IDENTITY]
        {
            return None;
        }

        // Use alpha entering Normal over, before layer rounding. Even a
        // zero destination weight cannot erase NaN or infinity. Reject
        // signed zero and extended values conservatively on either side.
        let canonical = |v: &f32| !v.is_sign_negative() && *v <= 1.0;
        let mut words = vec![0; backdrop.data.len().div_ceil(64)];
        for (i, (src, dst)) in body.img.data.iter().zip(&backdrop.data).enumerate() {
            if src[3] != 1.0 || !src.iter().chain(dst).all(canonical) {
                words[i / 64] |= 1 << (i % 64);
            }
        }
        Some(Self(words))
    }
}

#[test]
fn sparse_replay_preserves_corner_holes_and_an_external_shadow() {
    // The projected receiver spans the canvas. A light from the left
    // throws the separate caster's shadow into a hole far from the caster.
    let (w, h) = (200, 100);
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        let (mut p, cid, comp) = setup_sized(w, h);
        p.settings.bit_depth = depth;
        let mut key = light(&mut p, &comp, LightKind::Parallel, [-200.0, 50.0, -500.0]);
        set(&mut key, "transform/poi", Value::Vec3([100.0, 50.0, 0.0]));
        set(&mut key, "lightOptions/castsShadows", Value::Bool(true));
        let mut caster = solid3(&mut p, &comp, [1.0; 3], 20, 20, [60.0, 50.0, 0.0]);
        set(&mut caster, "materialOptions/castsShadows", Value::Enum(2));
        let mut cover = solid3(&mut p, &comp, [0.2, 0.3, 0.4], w, h, [100.0, 50.0, 0.0]);
        cover.switches.three_d = false;
        let receiver = solid3(&mut p, &comp, [1.0; 3], 400, 200, [100.0, 50.0, 100.0]);
        p.comp_mut(cid).unwrap().layers.extend([key, caster, cover, receiver]);
        let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
        let cover = &ctx.comp.layers[2];
        let run = [&ctx.comp.layers[3]];
        let mut full = Image::new(w, h);
        r.draw_3d_run(&ctx, &run, &mut full);
        r.pipe.quantize(&mut full);
        assert!(full.get(115, 50)[0] < full.get(150, 50)[0]);

        let scene = gather(&r, &ctx, &run, (w, h), true);
        let casters: Vec<_> = scene.extra.iter().collect();
        assert_eq!(casters.len(), 1);
        let mut body = (*r.blend_layer_buf(&ctx, cover).unwrap()).clone();
        // Punch holes in the prepared pixels, keeping the exact same
        // placement and the same source for both composites.
        for holes in [&[][..], &[(0, 0)], &[(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1), (115, 50), (150, 50)]] {
            for &(x, y) in holes {
                body.img.set(x, y, [0.0; 4]);
            }
            let mask = Demand::behind(&r, &ctx, &run, &[cover], &body, &full).unwrap();
            let mut replay = Image::new(w, h);
            let area = PxRect { x0: 0, y0: 0, x1: w, y1: h };
            let target = Surface { data: &mut replay.data, area, stride: w as usize };
            composite_pixels(target, &scene.items, &scene.lights, &casters, run[0].id.0 as u32, (|p| p, |p| p), Some(&mask));
            r.pipe.quantize(&mut replay);
            // A full draw or bounding rectangle must not pass on equality alone.
            assert_eq!(replay.data.iter().filter(|p| p[3] > 0.0).count(), holes.len());
            let mut expected = full.clone();
            for image in [&mut replay, &mut expected] {
                r.place(&ctx, cover, &body, image, BlendMode::Normal, 1.0);
                r.pipe.quantize(image);
            }
            for (i, (actual, expected)) in replay.data.iter().zip(&expected.data).enumerate() {
                assert_eq!(actual.map(f32::to_bits), expected.map(f32::to_bits), "{depth:?} pixel {i}");
            }
        }
    }
}

#[test]
fn uncertain_pixels_and_backdrop_readers_restore_demand() {
    let (mut p, cid, comp) = setup_sized(66, 2);
    let receiver = solid3(&mut p, &comp, [1.0; 3], 66, 2, [33.0, 1.0, 0.0]);
    let mut cover = receiver.clone();
    cover.switches.three_d = false;
    let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
    let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
    let mut full = Image::new(66, 2);
    full.data[63][0] = f32::INFINITY;
    full.data[64][1] = f32::NAN;
    let mut body = (*r.blend_layer_buf(&ctx, &cover).unwrap()).clone();
    body.img.data[65][3] = 1.0_f32.next_down();
    body.img.data[66][0] = -0.0;
    let plan = |above: &[&Layer]| Demand::behind(&r, &ctx, &[&receiver], above, &body, &full);
    let mask = plan(&[&cover]).unwrap();
    for i in 0..full.data.len() {
        assert_eq!(mask.needs(i), (63..=66).contains(&i));
    }
    let mut reader = cover.clone();
    reader.switches.adjustment = true;
    assert!(plan(&[&reader, &cover]).is_none());
    assert!(plan(&[&reader]).is_none());
    reader.switches.three_d = true;
    assert!(Demand::behind(&r, &ctx, &[&receiver, &reader], &[&cover], &body, &full).is_none());
    set(&mut cover, "transform/opacity", Value::Scalar(99.0));
    assert!(plan(&[&cover]).is_none());
    set(&mut cover, "transform/opacity", Value::Scalar(100.0));
    cover.preserve_transparency = true;
    assert!(plan(&[&cover]).is_none());
    cover.preserve_transparency = false;
    set(&mut cover, "transform/position", Value::Vec3([33.25, 1.0, 0.0]));
    assert!(plan(&[&cover]).is_none());
}
