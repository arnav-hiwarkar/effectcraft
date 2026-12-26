//! Rasterize both visualizer coverages together, then color the row before
//! reusing its storage. Pixel centers stay in the original image coordinates.

use rayon::prelude::*;

use super::{Buf, MarksPlan, Seg, over, premul};
use crate::util::{lerp3, smoothstep};

const BAND: usize = 8;

struct Bounds {
    left: usize,
    right: usize,
    top: usize,
    bottom: usize,
}

impl Bounds {
    // Keep raster_segs' independent rounding for each radius. In particular
    // a halo candidate need not be inside the original core's sample box.
    fn new(s: &Seg, radius: f64, width: usize, height: usize) -> Self {
        let pad = radius + 1.0;
        Self {
            left: (s.a[0].min(s.b[0]) - pad).floor().max(0.0) as usize,
            right: ((s.a[0].max(s.b[0]) + pad).ceil().max(0.0) as usize).min(width),
            top: (s.a[1].min(s.b[1]) - pad).floor().max(0.0) as usize,
            bottom: ((s.a[1].max(s.b[1]) + pad).ceil().max(0.0) as usize).min(height),
        }
    }
}

struct Mark {
    segment: Seg,
    core: Bounds,
    outer: Bounds,
    halo: Option<f64>,
}

impl Mark {
    fn row(&self, y: usize, coverage: &mut [[f32; 2]]) {
        let s = self.segment;
        let py = y as f64 + 0.5;
        let (dx, dy) = (s.b[0] - s.a[0], s.b[1] - s.a[1]);
        let l2 = dx * dx + dy * dy;
        let core_row = self.core.top <= y && y < self.core.bottom;
        let left = self.outer.left;
        for (i, pair) in coverage[left..self.outer.right].iter_mut().enumerate() {
            let x = left + i;
            let px = x as f64 + 0.5;
            let t = if l2 > 1e-12 { (((px - s.a[0]) * dx + (py - s.a[1]) * dy) / l2).clamp(0.0, 1.0) } else { 0.0 };
            let d = ((px - s.a[0] - dx * t).powi(2) + (py - s.a[1] - dy * t).powi(2)).sqrt();
            let add = |slot: &mut f32, inner: f64, outer: f64| {
                if d >= outer {
                    return;
                }
                let c = if d <= inner { 1.0 } else { 1.0 - smoothstep(inner as f32, outer as f32, d as f32) } * s.v;
                if c > *slot {
                    *slot = c;
                }
            };
            if core_row && self.core.left <= x && x < self.core.right {
                add(&mut pair[0], s.r - 0.5, s.r + 0.5);
            }
            if let Some(r) = self.halo {
                add(&mut pair[1], -0.5, r + 0.5);
            }
        }
    }
}

#[derive(Default)]
struct Scratch {
    active: Vec<usize>,
    row: Vec<[f32; 2]>,
}

/// Decline before modifying any pixels if the two radii cannot be nested.
/// Scratch scales with the row width and mark count, never the canvas area.
pub(super) fn draw(b: &mut Buf, plan: &MarksPlan) -> bool {
    let (w, h) = (b.img.width as usize, b.img.height as usize);
    if w == 0 || h == 0 {
        return true;
    }
    if !plan.thickness.is_finite() || plan.thickness < 0.0 || !plan.softness.is_finite() || w.checked_mul(h) != Some(b.img.data.len()) {
        return false;
    }
    let mut marks = Vec::with_capacity(plan.segs.len());
    let (mut top, mut bottom) = (h, 0);
    for &s in &plan.segs {
        let halo = (plan.softness > 0.0).then(|| s.r + plan.thickness * plan.softness + 0.5);
        let radius = halo.unwrap_or(s.r);
        if !s.r.is_finite() || s.r < 0.0 || !radius.is_finite() || !s.a.into_iter().chain(s.b).all(f64::is_finite) {
            return false;
        }
        let outer = Bounds::new(&s, radius, w, h);
        if outer.left < outer.right && outer.top < outer.bottom {
            top = top.min(outer.top);
            bottom = bottom.max(outer.bottom);
            marks.push(Mark { segment: s, core: Bounds::new(&s, s.r, w, h), outer, halo });
        }
    }
    if plan.composite && marks.is_empty() {
        return true;
    }
    let [ir, ig, ib, _] = plan.inside;
    let [red, green, blue, _] = plan.outside;
    // Replacement clears untouched margins in the same pass as the marks.
    let (start, stop) = if plan.composite { (top, bottom) } else { (0, h) };
    let rows = &mut b.img.data[start * w..stop * w];
    rows.par_chunks_mut(w * BAND.min(h)).enumerate().for_each_init(Scratch::default, |scratch, (band, pixels)| {
        let first = start + band * BAND;
        let end = first + pixels.len() / w;
        scratch.active.clear();
        if first < bottom && top < end {
            for (i, mark) in marks.iter().enumerate() {
                if mark.outer.top < end && first < mark.outer.bottom {
                    scratch.active.push(i);
                }
            }
        }
        if scratch.active.is_empty() {
            if !plan.composite {
                pixels.fill([0.0; 4]);
            }
            return;
        }
        scratch.row.resize(w, [0.0; 2]);
        for (dy, row) in pixels.chunks_exact_mut(w).enumerate() {
            let y = first + dy;
            let (mut left, mut right) = (w, 0);
            for &i in &scratch.active {
                let mark = &marks[i];
                if mark.outer.top <= y && y < mark.outer.bottom {
                    left = left.min(mark.outer.left);
                    right = right.max(mark.outer.right);
                    mark.row(y, &mut scratch.row);
                }
            }
            if left >= right {
                if !plan.composite {
                    row.fill([0.0; 4]);
                }
                continue;
            }
            if !plan.composite {
                row[..left].fill([0.0; 4]);
                row[right..].fill([0.0; 4]);
            }
            for (px, pair) in row[left..right].iter_mut().zip(&mut scratch.row[left..right]) {
                let [core, halo] = std::mem::take(pair);
                let a = core.max(halo);
                if a > 0.0 {
                    let color = lerp3([red, green, blue], [ir, ig, ib], core / a);
                    let base = if plan.composite { *px } else { [0.0; 4] };
                    *px = over(base, premul(color, a));
                } else if !plan.composite {
                    *px = [0.0; 4];
                }
            }
        }
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generate3::audio::{draw_marks, draw_planes};
    use effectcraft_raster::Image;

    fn source() -> Buf {
        let mut img = Image::new(113, 57);
        for (i, px) in img.data.iter_mut().enumerate() {
            *px = [i as f32 / 7000.0, -0.0, 1.5, (i % 5) as f32 / 4.0];
        }
        Buf { img, offset: [0.25, -1.5], scale: 0.5 }
    }

    fn plan(segs: Vec<Seg>) -> MarksPlan {
        MarksPlan { segs, thickness: 3.25, softness: 0.5, inside: [1.1, 0.7, 0.1, 1.0], outside: [0.2, 0.3, 0.9, 1.0], composite: false }
    }

    fn same_bits(a: &Buf, b: &Buf) {
        assert_eq!(a.img.data.len(), b.img.data.len());
        for (i, (lhs, rhs)) in a.img.data.iter().zip(&b.img.data).enumerate() {
            assert_eq!(lhs.map(f32::to_bits), rhs.map(f32::to_bits), "pixel {i}");
        }
    }

    #[test]
    fn host_driven_spectrum_and_waveform_match_the_plane_renderer() {
        use crate::generate3::tests::{Tone, square_mask};
        use crate::{EffectCtx, EffectEnv, Params};
        use effectcraft_keyframe::Value;

        let masks = square_mask();
        let host = Tone;
        let env = EffectEnv { host: Some(&host), masks: &masks, comp_time: 0.75, ..Default::default() };
        let size = [226.0, 114.0];
        for id in ["ec.generate.audiospectrum", "ec.generate.audiowaveform"] {
            let spec = crate::find(id).unwrap();
            let mut params = Params { values: spec.params.iter().map(|p| (p.id.to_string(), crate::default_value(p, size))).collect() };
            params.values.insert("audioLayer".into(), Value::Layer(Some(1)));
            for display in 0..3 {
                params.values.insert("displayOptions".into(), Value::Enum(display));
                params.values.insert("usePolarPath".into(), Value::Bool(display == 1));
                params.values.insert("path".into(), crate::num(if display == 2 { 1.0 } else { 0.0 }));
                params.values.insert("compositeOnOriginal".into(), Value::Bool(display != 0));
                let ctx = EffectCtx { params: &params, time: 0.75, layer_size: size, seed: 3, adjustment: false, env };
                let mut reference = source();
                let marks = crate::marks_plan(id, &ctx, &reference).unwrap();
                assert!(!marks.segs.is_empty());
                draw_planes(&mut reference, &marks);
                let actual = crate::apply(spec, &ctx, source());
                same_bits(&actual, &reference);
            }
        }
    }

    #[test]
    fn row_pairs_match_both_planes_for_clipped_crossing_and_disjoint_marks() {
        let shapes = vec![
            Seg { a: [-80.2, 3.5], b: [123.9, 47.0], r: 1.625, v: 1.0 },
            Seg { a: [62.5, -1.0], b: [56.5, 73.0], r: 0.05, v: 0.5 },
            Seg { a: [56.5, 32.5], b: [56.5, 32.5], r: 4.0, v: 0.875 },
            Seg { a: [56.5, 32.5], b: [56.5, 32.5], r: 0.5, v: 1.0 },
            Seg { a: [115.5, 56.5], b: [116.0, 57.0], r: 1.5, v: 1.0 },
        ];
        let dense = (0..113).map(|x| Seg { a: [x as f64, 0.0], b: [x as f64, 57.0], r: 1.5, v: 1.0 }).collect();
        let mut marks = plan(vec![]);
        for segments in [vec![], shapes[2..].to_vec(), shapes, dense] {
            marks.segs = segments;
            for softness in [0.0, 0.001, 1.5] {
                marks.softness = softness;
                for composite in [false, true] {
                    marks.composite = composite;
                    let mut actual = source();
                    let mut reference = actual.clone();
                    draw_planes(&mut reference, &marks);
                    assert!(draw(&mut actual, &marks), "finite case fell back");
                    same_bits(&actual, &reference);
                }
            }
        }
    }

    #[test]
    fn bad_last_mark_refuses_before_clearing_or_blending_the_first() {
        let dot = Seg { a: [12.0, 9.5], b: [12.0, 9.5], r: 1.25, v: 1.0 };
        let marks = plan(vec![dot, Seg { a: [f64::NAN, 2.0], ..dot }]);
        let mut actual = source();
        let mut reference = actual.clone();
        assert!(!draw(&mut actual, &marks));
        same_bits(&actual, &reference);
        draw_marks(&mut actual, &marks);
        draw_planes(&mut reference, &marks);
        same_bits(&actual, &reference);
    }
}
