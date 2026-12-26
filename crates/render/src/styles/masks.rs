//! Clip alpha, distance fields and soft masks share one window. Pass images, displacement,
//! noise and gradient coordinates remain in the original padded layer space.

use effectcraft_effects::util::{Plane, box_radii};
use effectcraft_raster::Image;
use rayon::prelude::*;

use super::Styles;

pub(super) struct Masks {
    pub(super) alpha: Plane,
    origin: [usize; 2],
}

impl Masks {
    pub(super) fn new(img: &Image, styles: &Styles, scale: f64) -> Self {
        if img.data.len() >= 16_384
            && let Some(halo) = halo(styles, scale)
            && let Some(local) = crop(img, halo)
        {
            return local;
        }
        Self::full(img)
    }

    pub(super) fn full(img: &Image) -> Self {
        Self { alpha: Plane::alpha(img), origin: [0, 0] }
    }

    pub(super) fn bounds(&self) -> [usize; 4] {
        let [x, y] = self.origin;
        [x, y, x + self.alpha.w, y + self.alpha.h]
    }

    /// A physical edge can repeat nonzero coverage indefinitely. Even an artificial edge
    /// can carry a tiny running-sum residual. Only skip shading when all four tails are zero.
    pub(super) fn pass_bounds(&self, p: &Plane, off: [f64; 2], full: [usize; 4]) -> [usize; 4] {
        if self.bounds() == full
            || !off.into_iter().all(f64::is_finite)
            || (0..p.w).any(|x| p.get(x, 0) != 0.0 || p.get(x, p.h - 1) != 0.0)
            || (0..p.h).any(|y| p.get(0, y) != 0.0 || p.get(p.w - 1, y) != 0.0)
        {
            return full;
        }
        // Round outward for the bilinear taps, including negative fractional displacements.
        let [x0, y0, x1, y1] = self.bounds();
        let lo = |v: usize, shift: f64, limit: usize| ((v as f64 + shift).floor() as usize).min(limit);
        let hi = |v: usize, shift: f64, limit: usize| ((v as f64 + shift).ceil() as usize).min(limit);
        [lo(x0, off[0], full[2]), lo(y0, off[1], full[3]), hi(x1, off[0], full[2]), hi(y1, off[1], full[3])]
    }

    /// Outside a cut edge the mask has already reached its constant tail. The raw distance
    /// itself need only agree up to the largest stroke radius, where coverage saturates.
    #[inline]
    pub(super) fn index(&self, x: usize, y: usize) -> usize {
        let x = x.saturating_sub(self.origin[0]).min(self.alpha.w - 1);
        let y = y.saturating_sub(self.origin[1]).min(self.alpha.h - 1);
        y * self.alpha.w + x
    }

    #[inline]
    pub(super) fn shifted(&self, p: &Plane, x: usize, y: usize, off: [f64; 2]) -> f32 {
        p.sample_at_origin(x as f64 + 0.5 - off[0], y as f64 + 0.5 - off[1], self.origin)
    }
}

/// Every mask starts at the same alpha, so take the maximum support, never the sum.
/// Displacement happens on read. Two spare pixels cover the half-pixel SDF convention,
/// precise glow's minimum falloff and one exterior seed even for a zero-radius stroke.
fn halo(styles: &Styles, scale: f64) -> Option<usize> {
    let filters = [
        styles.drop.as_ref().map(|d| (d.size, d.spread)),
        styles.inner_shadow.as_ref().map(|d| (d.size, d.spread)),
        styles.outer_glow.as_ref().map(|g| (g.size, if g.precise { 1.0 } else { g.spread })),
        styles.inner_glow.as_ref().map(|g| (g.size, if g.precise { 1.0 } else { g.spread })),
        styles.satin.as_ref().map(|s| (s.size, 0.0)),
        styles.stroke.as_ref().map(|s| (s.size, 1.0)),
    ];
    let blur_reach = |sigma| if sigma > 0.05 { box_radii(sigma, 3).into_iter().sum::<usize>() } else { 0 };
    let mut radius = (styles.gradient.is_some() || styles.color.is_some()).then_some(0);
    if let Some(bv) = &styles.bevel {
        let (size, sigma, soften) = bv.profile(scale);
        if ![size as f64, soften, bv.angle, bv.altitude, bv.depth, bv.hl.2 as f64, bv.sh.2 as f64].into_iter().all(f64::is_finite) {
            return None;
        }
        // A bevel's two smoothing chains are sequential. Beyond the profile radius
        // the height is constant (one for Pillow Emboss). Keep a further tap for
        // central differences so the artificial boundary never changes a lit normal.
        let reach = (size.ceil() as usize).saturating_add(blur_reach(sigma)).saturating_add(blur_reach(soften)).saturating_add(3);
        radius = Some(reach);
    }
    for (size, spread) in filters.into_iter().flatten() {
        let size = size * scale;
        if !size.is_finite() || !spread.is_finite() {
            return None;
        }
        let hard = size * spread;
        let sigma = (size - hard).max(0.0) / 2.0;
        let reach = (hard.ceil() as usize).saturating_add(blur_reach(sigma)).saturating_add(2);
        radius = Some(reach.max(radius.unwrap_or(0)));
    }
    radius
}

fn crop(img: &Image, halo: usize) -> Option<Masks> {
    let (w, h) = (img.width as usize, img.height as usize);
    // Find support before allocating a plane. Aligned gradients use a visibility threshold,
    // but even a subthreshold sample can seed a partial distance or contribute to a blur.
    let covered = |p: &[f32; 4]| p[3] != 0.0;
    let bounds = img
        .data
        .par_chunks(w)
        .enumerate()
        .with_min_len(16)
        .filter_map(|(y, row)| {
            let x = row.iter().position(covered)?;
            Some([x, y, row.iter().rposition(covered)? + 1, y + 1])
        })
        .reduce_with(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]);
    let Some([left, top, right, bottom]) = bounds else {
        // With no seeds the transform is uniformly FAR and the inverse mask is all ones.
        return Some(Masks { alpha: Plane::new(1, 1), origin: [0, 0] });
    };
    let (x, y) = (left.saturating_sub(halo), top.saturating_sub(halo));
    let end = right.saturating_add(halo).min(w);
    let bottom = bottom.saturating_add(halo).min(h);
    let (width, height) = (end - x, bottom - y);
    if width * height > img.data.len() / 2 {
        return None;
    }
    let mut data = Vec::with_capacity(width * height);
    for row in img.data.chunks_exact(w).take(bottom).skip(y) {
        for p in &row[x..end] {
            if !(0.0..=1.0).contains(&p[3]) {
                return None;
            }
            data.push(p[3]);
        }
    }
    Some(Masks { alpha: Plane { w: width, h: height, data }, origin: [x, y] })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::styles::{Bevel, BlendMode, Blending, Buf, Glow, GradOverlay, Gradient, Overlay, Satin, Shadow, Stroke, paint};

    #[test]
    fn shifted_pass_keeps_clamped_tails_and_fractional_taps() {
        let mut p = Plane::new(13, 9);
        p.data[14] = 0.75;
        let full = [0, 0, 141, 123];
        let off = [-12.25, 20.75];
        let masks = Masks { alpha: p.clone(), origin: [17, 59] };
        for tail in [0.0, 1e-20] {
            p.data[12] = tail;
            let [left, top, right, bottom] = masks.pass_bounds(&p, off, full);
            if tail == 0.0 {
                assert!(right - left < full[2] && bottom - top < full[3]);
            }
            for y in 0..full[3] {
                for x in 0..full[2] {
                    if !(left..right).contains(&x) || !(top..bottom).contains(&y) {
                        assert_eq!(masks.shifted(&p, x, y, off), 0.0);
                    }
                }
            }
        }
    }

    #[test]
    fn sparse_masks_match_every_padded_pass_and_body_pixel() {
        let shadow = |spread| Shadow {
            mode: BlendMode::Normal,
            color: [0.1, 0.2, 0.3],
            opacity: 0.8,
            offset: [48.1, -12.375],
            spread,
            size: 19.5,
            noise: 0.2,
            knocks_out: true,
        };
        let glow = |precise: bool| Glow {
            mode: BlendMode::Screen,
            opacity: 0.7,
            noise: 0.1,
            gradient: (!precise).then(Gradient::default),
            color: [0.2, 0.6, 0.4],
            precise,
            center: true,
            spread: 0.4,
            size: 13.5,
            range: 0.7,
            jitter: 0.25,
        };
        let styles = Styles {
            drop: Some(shadow(0.0)),
            inner_shadow: Some(shadow(0.3)),
            outer_glow: Some(glow(true)),
            inner_glow: Some(glow(false)),
            satin: Some(Satin { mode: BlendMode::Normal, color: [0.3; 3], opacity: 0.7, offset: [1.25, 2.5], size: 5.0, invert: false }),
            stroke: Some(Stroke { mode: BlendMode::Screen, color: [0.7; 3], size: 9.75, opacity: 0.6, position: 2 }),
            ..Styles::default()
        };
        // Include both cut edges, real physical edges, a faint isolated partial-distance
        // seed, and the no-seed case. Offsets can be larger than the filter halo.
        for mark in [Some((81, 71)), Some((0, 0)), Some((182, 124)), None] {
            compare_to_full(&styles, mark);
        }
    }

    #[test]
    fn overlay_clip_keeps_faint_coverage_separate_from_gradient_alignment() {
        let gradient = GradOverlay {
            mode: BlendMode::Normal,
            opacity: 0.85,
            gradient: Gradient::default(),
            angle: 29.0,
            style: 1,
            reverse: true,
            align: true,
            scale: 0.83,
            offset: [1.5, -0.5],
        };
        let color = Overlay { mode: BlendMode::Normal, color: [0.9, 0.1, 0.4], opacity: 0.75 };
        let styles = Styles { gradient: Some(gradient), color: Some(color), ..Styles::default() };
        compare_to_full(&styles, Some((81, 71)));
        compare_to_full(&styles, None);
    }

    #[test]
    fn bevel_normals_preserve_padded_edges_and_independent_strokes() {
        for style in 0..=4 {
            for technique in 0..=2 {
                let bevel = Bevel {
                    style,
                    technique,
                    depth: 2.3,
                    down: style == 3,
                    size: 11.75,
                    soften: if technique == 1 { 0.0 } else { 6.5 },
                    angle: 123.0,
                    altitude: 26.0,
                    hl: (BlendMode::Dissolve, [0.9; 3], 0.72),
                    sh: (BlendMode::Multiply, [0.13; 3], 0.88),
                };
                let stroke = Stroke { mode: BlendMode::Screen, color: [0.6; 3], size: 6.0, opacity: 0.5, position: 2 };
                let styles = Styles { bevel: Some(bevel), stroke: (technique != 1).then_some(stroke), ..Styles::default() };
                let mark = match technique {
                    0 => (81, 71),
                    1 => (0, 0),
                    _ => (182, 124),
                };
                compare_to_full(&styles, Some(mark));
                if style == 3 && technique == 0 {
                    compare_to_full(&styles, None);
                }
            }
        }
    }

    fn compare_to_full(styles: &Styles, mark: Option<(u32, u32)>) {
        let mut img = Image::new(199, 137);
        // Hidden RGB belongs to the body even when the mask omits it.
        img.set(151, 14, [0.3, -0.25, 0.0, 0.0]);
        if let Some((x, y)) = mark {
            for j in 0..13 {
                for i in 0..17 {
                    let a = if i == 0 { 0.17 } else { 1.0 };
                    img.set(x + i, y + j, [a, 0.2 * a, 0.0, a]);
                }
            }
            img.set(if x == 0 { 49 } else { x - 38 }, y, [0.0, 0.0, 0.0, 1e-10]);
        }
        let buf = Buf { img, offset: [11.5, 7.0], scale: 0.75 };
        let local = Masks::new(&buf.img, styles, buf.scale);
        let full = Masks::full(&buf.img);
        assert!(local.alpha.data.len() < full.alpha.data.len());
        let render = |masks: &Masks| paint(styles, Blending::default(), buf.clone(), [199.0, 137.0], 17, masks);
        let (a, b) = (render(&local), render(&full));
        assert_eq!(a.passes.len(), b.passes.len());
        let compare = |a: &Buf, b: &Buf| {
            assert_eq!(a.offset, b.offset);
            assert_eq!((a.img.width, a.img.height), (b.img.width, b.img.height));
            for (i, (p, q)) in a.img.data.iter().zip(&b.img.data).enumerate() {
                assert_eq!(p, q, "mark {mark:?}, pixel {i}");
            }
        };
        compare(&a.body, &b.body);
        for ((pass, mode), (reference, expected_mode)) in a.passes.iter().zip(&b.passes) {
            assert_eq!(mode, expected_mode);
            compare(pass, reference);
        }
    }
}
