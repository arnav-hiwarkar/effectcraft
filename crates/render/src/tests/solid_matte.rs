use super::*;
use crate::canvas::Canvas;
use crate::color::{PxRect, Region};
use crate::pipeline::MASKED_SOURCE_BUILDS;
use crate::{Image, LayerCache, NoFootage, RenderOpts, Renderer};
use effectcraft_project::BitDepth;
use effectcraft_raster::Pack;
use std::sync::Arc;

fn scene() -> (Project, ItemId) {
    let (mut p, cid, comp) = setup();
    p.settings.bit_depth = BitDepth::Bpc8;
    p.settings.working_space = None;
    p.settings.blend_linear = false;
    let mut matte = solid(&mut p, &comp, [0.27, 0.48, 0.71], 29, 17);
    matte.switches.video = false;
    matte.switches.motion_blur = true;
    matte.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(73.0);
    matte.props.prop_mut("transform/position").unwrap().keys = vec![
        Keyframe::new(Tick::ZERO, Value::Vec3([9.5, 10.25, 0.0])),
        Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec3([155.25, 88.5, 0.0])),
    ];
    let mut fill = solid(&mut p, &comp, [0.73, 0.21, 0.43], 202, 104);
    fill.props.prop_mut("transform/position").unwrap().value = Value::Vec3([100.0, 50.0, 0.0]);
    fill.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(67.0);
    fill.track_matte = Some(TrackMatte { layer: matte.id, kind: MatteKind::Alpha });
    let c = p.comp_mut(cid).unwrap();
    c.enable_motion_blur = true;
    c.layers.extend([matte, fill]);
    (p, cid)
}

// Build both full images before compositing, independent of solid admission
// and the packed sink. The backdrop is already rounded to project depth.
fn reference(r: &Renderer, ctx: &crate::EvalCtx, mut backdrop: Image) -> Image {
    let (provider, layer) = (&ctx.comp.layers[0], &ctx.comp.layers[1]);
    let mut mask = Image::new(200, 100);
    let buf = r.layer_buf(ctx, provider).unwrap();
    r.place(ctx, provider, &buf, &mut mask, BlendMode::Normal, ctx.opacity(provider) as f32);
    let mut body = Image::new(200, 100);
    let st = r.styled_to_blend(r.styled(ctx, layer, None).unwrap());
    r.place(ctx, layer, &st.body, &mut body, BlendMode::Normal, 1.0);
    r.composite_iso_with(ctx, layer, body, &mut backdrop, ctx.opacity(layer) as f32, Some(mask));
    r.pipe.quantize(&mut backdrop);
    backdrop
}

#[test]
fn a_moving_matte_on_a_solid_reaches_the_movie_byte_consumer() {
    let (mut p, cid) = scene();
    let t = Tick::from_seconds_f64(0.5);
    let opts = RenderOpts { motion_blur: true, ..Default::default() };
    let bg = [0.06, 0.15, 0.19];
    for kind in [MatteKind::Alpha, MatteKind::Luma, MatteKind::AlphaInverted, MatteKind::LumaInverted] {
        for mode in [BlendMode::Normal, BlendMode::Screen, BlendMode::Dissolve] {
            let layer = &mut p.comp_mut(cid).unwrap().layers[1];
            layer.track_matte.as_mut().unwrap().kind = kind;
            layer.blend_mode = mode;
            let r = Renderer::new(&p, &NoFootage, opts);
            let ctx = r.ctx(cid, p.comp(cid).unwrap(), t);
            let expected = reference(&r, &ctx, Image::new(200, 100)).to_rgba8_over(bg);
            for strict in [false, true] {
                let failure = Default::default();
                let cache = LayerCache::new(1 << 20);
                let mut export = Renderer::new(&p, &NoFootage, opts);
                export.cache = Some(&cache);
                export.job = strict.then_some(1);
                export.vector_failure = strict.then_some(&failure);
                MASKED_SOURCE_BUILDS.set(0);
                let actual = export.comp_frame_cpu_over_with(cid, t, bg, |rows| {
                    let mut all = vec![rows.background(); 200 * 100];
                    let mut pair = Vec::new();
                    let mut touched = 0;
                    for j in 0..50 {
                        let cols = rows.draw_pair(j, &mut pair);
                        assert_eq!(pair.len(), 2 * cols.len());
                        touched += pair.len();
                        for row in 0..2 {
                            let dst = (2 * j + row) * 200 + cols.start;
                            let src = row * cols.len();
                            all[dst..dst + cols.len()].copy_from_slice(&pair[src..src + cols.len()]);
                        }
                    }
                    if matches!(kind, MatteKind::Alpha | MatteKind::Luma) {
                        assert!(touched > 0 && touched < all.len() / 4, "sparse matte expanded to {touched} samples");
                    } else {
                        assert_eq!(touched, all.len(), "the inverted exterior remains visible");
                    }
                    Some(all.into_flattened())
                });
                let Ok(actual) = actual else { panic!("lost byte rows for {kind:?} {mode:?} strict {strict}") };
                assert_eq!(actual, expected, "{kind:?} {mode:?} strict {strict}");
                assert_eq!(MASKED_SOURCE_BUILDS.get(), 1, "only the moving provider needs a raster");
            }
        }
    }
}

#[test]
fn a_borrowed_backdrop_stays_immutable_and_odd_clips_keep_noise_coordinates() {
    let (mut p, cid) = scene();
    let t = Tick::from_seconds_f64(0.5);
    let base = Arc::new(vec![[27, 88, 31, 137]; 200 * 100]);
    let backdrop = Image::filled(200, 100, effectcraft_raster::expand_u8(base[0]));
    let clip = PxRect { x0: 71, y0: 41, x1: 98, y1: 54 };
    for kind in [MatteKind::Alpha, MatteKind::Luma, MatteKind::AlphaInverted, MatteKind::LumaInverted] {
        for mode in [BlendMode::Screen, BlendMode::DancingDissolve, BlendMode::StencilLuma, BlendMode::SilhouetteAlpha] {
            let layer = &mut p.comp_mut(cid).unwrap().layers[1];
            layer.track_matte.as_mut().unwrap().kind = kind;
            layer.blend_mode = mode;
            layer.preserve_transparency = true;
            let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
            let ctx = r.ctx(cid, p.comp(cid).unwrap(), t);
            let expected = reference(&r, &ctx, backdrop.clone());
            let mut canvas = Canvas::shared(200, 100, base.clone()).unwrap();
            let changed = r.draw_layer_reusing(&ctx, &ctx.comp.layers[1], &mut canvas, false, &mut None);
            assert_eq!(changed, Region::Empty, "the byte write has already rounded its result");
            assert!(canvas.byte_rows(Pack::Straight).is_some());
            assert_eq!(canvas.finish().data, expected.data, "{kind:?} {mode:?}");
            assert!(base.iter().all(|&p| p == [27, 88, 31, 137]));
        }
        let layer = &mut p.comp_mut(cid).unwrap().layers[1];
        layer.preserve_transparency = false;
        layer.blend_mode = BlendMode::Dissolve;
        let mut r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), t);
        let full = reference(&r, &ctx, Image::new(200, 100));
        let expected = full.crop(i64::from(clip.x0), i64::from(clip.y0), clip.x1 - clip.x0, clip.y1 - clip.y0);
        r.clip = Some(clip);
        let mut canvas = Canvas::clipped(200, 100, clip);
        let changed = r.draw_layer_reusing(&ctx, &ctx.comp.layers[1], &mut canvas, true, &mut None);
        assert_eq!(changed, Region::Empty);
        assert_eq!(canvas.finish_part(clip).data, expected.data, "{kind:?} clipped");
    }
}

#[test]
fn only_interior_translation_shutters_can_skip_the_solid_plane() {
    use effectcraft_project::Sampling;

    let (mut p, cid, comp) = setup();
    let mut matte = solid(&mut p, &comp, [0.05, 0.45, 0.62], 25, 23);
    matte.switches.video = false;
    let mut fill = solid(&mut p, &comp, [0.19, 0.47, 0.85], 260, 140);
    fill.track_matte = Some(TrackMatte { layer: matte.id, kind: MatteKind::LumaInverted });
    fill.switches.motion_blur = true;
    let c = p.comp_mut(cid).unwrap();
    c.enable_motion_blur = true;
    c.layers.extend([matte, fill]);
    let t = Tick::from_seconds_f64(0.5);
    for (center, sampling, interior) in [(100.25, Sampling::Bilinear, true), (130.25, Sampling::Bilinear, false), (100.25, Sampling::Bicubic, false)] {
        let fill = &mut p.comp_mut(cid).unwrap().layers[1];
        fill.switches.sampling = sampling;
        fill.props.prop_mut("transform/position").unwrap().keys = vec![
            Keyframe::new(Tick::ZERO, Value::Vec3([center - 95.0, 47.25, 0.0])),
            Keyframe::new(Tick::from_seconds_f64(1.0), Value::Vec3([center + 95.0, 52.25, 0.0])),
        ];
        let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), t);
        let layer = &ctx.comp.layers[1];
        assert!(r.plain_solid_placement(&ctx, layer).unwrap().matrices.len() > 1);
        let mut actual = Image::filled(200, 100, [0.23, 0.21, 0.08, 0.57]);
        let expected = reference(&r, &ctx, actual.clone());
        MASKED_SOURCE_BUILDS.set(0);
        r.draw_layer(&ctx, layer, &mut actual, false);
        assert_eq!(MASKED_SOURCE_BUILDS.get(), if interior { 1 } else { 2 }, "{center} {sampling:?}");
        assert!(actual.data.iter().zip(&expected.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{center} {sampling:?}");
    }
}
