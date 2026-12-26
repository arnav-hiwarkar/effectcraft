//! Screen-space coverage for Classic 3D. A 2D provider has the same
//! landing as in the flat compositor, regardless of its consumer's depth.
use std::sync::{Arc, OnceLock};

use effectcraft_color::BlendMode;
use effectcraft_project::{Layer, MatteKind};
use rayon::prelude::*;

use super::{Item, Matte3d, Surface, composite_into, prepare_all, scene_lights};
use crate::color::PxRect;
use crate::layers::{join_rect, matte_factor};
use crate::{EvalCtx, Renderer};

pub(super) enum ScreenMatte {
    Full(Arc<Vec<f32>>),
    Window {
        x: usize,
        y: usize,
        width: usize,
        height: usize,
        values: Arc<Vec<f32>>,
        outside: f32,
        expanded: OnceLock<Arc<Vec<f32>>>,
    },
}

impl ScreenMatte {
    fn new(values: Vec<f32>, area: PxRect, kind: MatteKind, out: (u32, u32)) -> Self {
        let (width, height) = (area.x1 - area.x0, area.y1 - area.y0);
        if (width, height) == out {
            return Self::Full(Arc::new(values));
        }
        Self::Window {
            x: area.x0 as usize,
            y: area.y0 as usize,
            width: width as usize,
            height: height as usize,
            values: Arc::new(values),
            outside: matte_factor([0.0; 4], kind),
            expanded: OnceLock::new(),
        }
    }

    #[inline]
    pub(super) fn factor(&self, col: usize, row: usize, stride: usize) -> f32 {
        match self {
            Self::Full(values) => values[row * stride + col],
            Self::Window { x, y, width, height, values, outside, .. } => {
                let (u, v) = (col.wrapping_sub(*x), row.wrapping_sub(*y));
                if u < *width && v < *height { values[v * *width + u] } else { *outside }
            }
        }
    }

    pub(super) fn window(&self, out: (u32, u32)) -> Matte3d {
        match self {
            Self::Full(values) => Matte3d { values: values.clone(), rect: [0, 0, out.0, out.1], inverted: false },
            Self::Window { x, y, width, height, values, outside, .. } => Matte3d {
                values: values.clone(),
                rect: [*x as u32, *y as u32, *width as u32, *height as u32],
                inverted: *outside == 1.0,
            },
        }
    }

    /// Compatibility for dense consumers. Expand only once per layer.
    pub(super) fn dense(&self, out: (u32, u32)) -> Arc<Vec<f32>> {
        match self {
            Self::Full(values) => values.clone(),
            Self::Window { x, y, width, values, outside, expanded, .. } => expanded
                .get_or_init(|| {
                    let stride = out.0 as usize;
                    let mut full = vec![*outside; stride * out.1 as usize];
                    if *width > 0 {
                        for (j, src) in values.chunks_exact(*width).enumerate() {
                            let start = (*y + j) * stride + *x;
                            full[start..start + *width].copy_from_slice(src);
                        }
                    }
                    Arc::new(full)
                })
                .clone(),
        }
    }
}

const EMPTY: PxRect = PxRect { x0: 0, y0: 0, x1: 0, y1: 0 };

/// Each prepared item's bounds already include every surviving shutter
/// sample, the sampling margin and the full frame for near-plane crossings.
fn projected_bounds(items: &[Item]) -> PxRect {
    items.iter().filter(|it| it.draw).fold(EMPTY, |area, it| {
        let [x0, y0, x1, y1] = it.bbox.map(|v| v as u32);
        join_rect(area, PxRect { x0, y0, x1, y1 })
    })
}

pub(super) fn matte_for(r: &Renderer, ctx: &EvalCtx, layer: &Layer, out: (u32, u32), consumers: Option<&[Item]>) -> Option<Arc<ScreenMatte>> {
    let tm = layer.track_matte?;
    let m = ctx.comp.layer(tm.layer).filter(|m| m.id != layer.id)?;
    // Both fragment loops reject pixels outside each consumer's bbox
    // before reading its matte. An inverted exterior remains visible
    // inside those boxes. Dense API callers still get the full picture.
    let window = consumers.map(projected_bounds);
    let (values, area) = if !m.is_3d() {
        let (img, x, y) = r.matte_landing_in(ctx, m, out, window);
        let area = PxRect { x0: x, y0: y, x1: x + img.width, y1: y + img.height };
        (img.data.par_iter().map(|&q| matte_factor(q, tm.kind)).collect(), area)
    } else if m.is_active_at(ctx.time) {
        let mut solo = m.clone();
        solo.track_matte = None;
        solo.preserve_transparency = false;
        solo.blend_mode = BlendMode::Normal;
        // The accelerator receives the finished factors, never the solo
        // plane's deferred blur plan. Sample its padded, blurred buffer here.
        let software = Renderer { defer_dof: false, ..*r };
        let its = prepare_all(&software, ctx, &solo, 0, out, true, None);
        let bounds = projected_bounds(&its);
        let area = window.map_or(bounds, |w| bounds.intersect(w));
        let count = (area.x1 - area.x0) as usize * (area.y1 - area.y0) as usize;
        let mut values = vec![matte_factor([0.0; 4], tm.kind); count];
        if !its.is_empty() {
            let lights = scene_lights(ctx);
            let target = Surface { data: &mut values, area, stride: out.0 as usize };
            composite_into(target, &its, &lights, &[], m.id.0 as u32, |_| [0.0; 4], |p| matte_factor(p, tm.kind));
        }
        (values, area)
    } else {
        (Vec::new(), EMPTY)
    };
    Some(Arc::new(ScreenMatte::new(values, area, tm.kind, out)))
}

#[test]
fn flat_providers_match_whole_placement_for_cpu_and_accelerator() {
    use crate::three_d::tests::{setup_sized, solid3};
    use crate::{NoFootage, RenderOpts};
    use effectcraft_keyframe::Value;
    use effectcraft_project::TrackMatte;
    use effectcraft_raster::Image;
    use effectcraft_time::Tick;

    let out = (91, 49);
    let stride = out.0 as usize;
    let centre = [45.5, 24.5, 0.0];
    for (pos, size, opacity, active) in [
        ([61.25, 18.75, 0.0], (9, 5), 63.0, true),
        ([1.25, 47.5, 0.0], (9, 5), 63.0, true),
        ([-100.0, 0.0, 0.0], (9, 5), 63.0, true),
        (centre, out, 63.0, false),
        (centre, out, 0.0, true),
        (centre, out, 63.0, true),
    ] {
        let (mut p, cid, comp) = setup_sized(out.0, out.1);
        let mut mask = solid3(&mut p, &comp, [0.8, 0.4, 0.1], size.0, size.1, pos);
        mask.switches.three_d = false;
        mask.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(opacity);
        if !active {
            mask.in_point = Tick::from_seconds_f64(1.0);
        }
        let mut layer = solid3(&mut p, &comp, [1.0; 3], out.0, out.1, centre);
        p.comp_mut(cid).unwrap().layers.push(mask);
        let r = Renderer::new(&p, &NoFootage, RenderOpts::default());
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::ZERO);
        let m = &ctx.comp.layers[0];
        let mut full = Image::new(out.0, out.1);
        if active {
            let buf = r.layer_buf(&ctx, m).unwrap();
            r.place(&ctx, m, &buf, &mut full, BlendMode::Normal, ctx.opacity(m) as f32);
        }
        for kind in [MatteKind::Alpha, MatteKind::AlphaInverted, MatteKind::Luma, MatteKind::LumaInverted] {
            layer.track_matte = Some(TrackMatte { layer: m.id, kind });
            let matte = matte_for(&r, &ctx, &layer, out, None).unwrap();
            if size != out || !active || opacity == 0.0 {
                let ScreenMatte::Window { values, expanded, .. } = &*matte else { panic!("unexpected dense matte") };
                assert!(values.len() < full.data.len() / 4 && expanded.get().is_none());
            }
            let dense = matte.dense(out);
            assert!(Arc::ptr_eq(&dense, &matte.dense(out)));
            assert_eq!(dense.len(), full.data.len());
            for (i, &px) in full.data.iter().enumerate() {
                let expected = matte_factor(px, kind).to_bits();
                assert_eq!(matte.factor(i % stride, i / stride, stride).to_bits(), expected, "{kind:?} {pos:?} at {i}");
                assert_eq!(dense[i].to_bits(), expected);
            }
        }
    }
}

#[test]
fn projected_mattes_match_the_full_rgba_run_at_absolute_shutter_positions() {
    use super::composite;
    use crate::three_d::tests::{setup_sized, solid3};
    use crate::{NoFootage, RenderOpts};
    use effectcraft_keyframe::{Keyframe, Value};
    use effectcraft_project::TrackMatte;
    use effectcraft_raster::Image;
    use effectcraft_time::Tick;

    let out = (193, 83);
    let stride = out.0 as usize;
    for (centre, size, travel) in [
        ([130.25, 31.75, 0.0], (17, 9), 240.0),
        ([1.25, 81.0, 0.0], (17, 9), 0.0),
        ([-120.0, 60.0, 0.0], (17, 9), 0.0),
        ([96.5, 41.5, 0.0], out, 0.0),
    ] {
        let (mut p, cid, comp) = setup_sized(out.0, out.1);
        let mut provider = solid3(&mut p, &comp, [0.25, 0.9, 0.4], size.0, size.1, centre);
        provider.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(67.0);
        if travel > 0.0 {
            provider.switches.motion_blur = true;
            let at = |t: f64| Keyframe::new(Tick::from_seconds_f64(t), Value::Vec3([centre[0] + travel * (t - 0.5), centre[1], 0.0]));
            provider.props.prop_mut("transform/position").unwrap().keys = vec![at(0.0), at(1.0)];
        }
        let mut layer = solid3(&mut p, &comp, [1.0; 3], out.0, out.1, centre);
        let c = p.comp_mut(cid).unwrap();
        c.enable_motion_blur = true;
        c.layers.push(provider);
        let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
        let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::from_seconds_f64(0.5));
        let m = &ctx.comp.layers[0];
        let items = prepare_all(&r, &ctx, m, 0, out, true, None);
        let mut full = Image::new(out.0, out.1);
        composite(&mut full, &items, &scene_lights(&ctx), &[], m.id.0 as u32);
        assert_eq!(full.data.iter().any(|p| p[3] > 0.0), centre[0] > 0.0);
        if travel > 0.0 {
            assert!(items[0].geos.len() > 1);
        }
        for kind in [MatteKind::Alpha, MatteKind::Luma, MatteKind::AlphaInverted, MatteKind::LumaInverted] {
            layer.track_matte = Some(TrackMatte { layer: m.id, kind });
            let matte = matte_for(&r, &ctx, &layer, out, None).unwrap();
            if size != out {
                let ScreenMatte::Window { values, expanded, .. } = &*matte else { panic!("full projected matte") };
                assert!(values.len() < full.data.len() / 4 && expanded.get().is_none());
            }
            let dense = matte.dense(out);
            for (i, &[r, g, b, a]) in full.data.iter().enumerate() {
                let luma = effectcraft_color::luminance(r, g, b);
                let expected = match kind {
                    MatteKind::Alpha => a,
                    MatteKind::Luma => luma,
                    MatteKind::AlphaInverted => 1.0 - a,
                    MatteKind::LumaInverted => 1.0 - luma,
                }
                .clamp(0.0, 1.0)
                .to_bits();
                assert_eq!(matte.factor(i % stride, i / stride, stride).to_bits(), expected, "{centre:?} {kind:?} at {i}");
                assert_eq!(dense[i].to_bits(), expected);
            }
        }
    }
}

#[test]
fn tiny_moving_consumers_bound_large_flat_and_projected_providers() {
    use super::{composite, gather};
    use crate::three_d::tests::{setup_sized, solid3};
    use crate::{NoFootage, RenderOpts};
    use effectcraft_keyframe::{Keyframe, Value};
    use effectcraft_project::TrackMatte;
    use effectcraft_raster::Image;
    use effectcraft_time::Tick;

    let out = (193, 83);
    for projected in [false, true] {
        let (mut p, cid, comp) = setup_sized(out.0, out.1);
        let mut provider = solid3(&mut p, &comp, [0.7, 0.5, 0.25], out.0, out.1, [96.5, 41.5, 0.0]);
        provider.switches.three_d = projected;
        provider.switches.video = false;
        provider.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(65.0);
        let mut fill = solid3(&mut p, &comp, [0.25, 0.5, 0.9], 11, 13, [116.5, 51.5, 0.0]);
        fill.switches.motion_blur = true;
        let at = |t, x| Keyframe::new(t, Value::Vec3([x, 51.5, 0.0]));
        fill.props.prop_mut("transform/position").unwrap().keys = vec![at(Tick::ZERO, 26.5), at(Tick::from_seconds_f64(1.0), 206.5)];
        let c = p.comp_mut(cid).unwrap();
        c.enable_motion_blur = true;
        c.layers.extend([provider, fill]);
        for kind in [MatteKind::Alpha, MatteKind::Luma, MatteKind::AlphaInverted, MatteKind::LumaInverted] {
            let layers = &mut p.comp_mut(cid).unwrap().layers;
            let id = layers[0].id;
            layers[1].track_matte = Some(TrackMatte { layer: id, kind });
            let r = Renderer::new(&p, &NoFootage, RenderOpts { motion_blur: true, ..Default::default() });
            let ctx = r.ctx(cid, p.comp(cid).unwrap(), Tick::from_seconds_f64(0.5));
            let run = [&ctx.comp.layers[1]];
            let reference = gather(&r, &ctx, &run, out, false);
            let mut full = Image::new(out.0, out.1);
            composite(&mut full, &reference.items, &reference.lights, &[], run[0].id.0 as u32);
            assert!(full.data.iter().any(|p| p[3] > 0.0));
            let mut actual = Image::new(out.0, out.1);
            r.draw_3d_run(&ctx, &run, &mut actual);
            assert_eq!(actual.data, full.data, "{kind:?}, projected {projected}");

            let compact = r.prepare_3d_run_windowed(&ctx, &run, out).unwrap();
            let dense = r.prepare_3d_run(&ctx, &run, out).unwrap();
            let small = compact.planes[0].matte.as_ref().unwrap();
            let whole = dense.planes[0].matte.as_ref().unwrap();
            assert!(compact.planes[0].geos.len() > 1);
            assert!(!small.values.is_empty() && small.values.len() < whole.len() / 4);
            let [x, y, w, h] = small.rect;
            assert!(x > 0 && y > 0);
            for j in 0..h {
                for i in 0..w {
                    let a = small.values[(j * w + i) as usize];
                    let b = whole[((j + y) * out.0 + x + i) as usize];
                    assert_eq!(a.to_bits(), b.to_bits());
                }
            }
        }
    }
}
