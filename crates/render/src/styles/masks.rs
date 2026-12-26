//! Distance fields and soft masks share one window. Only these intermediates are local.
//! Pass images, displacement, noise, gradient coordinates and clip alpha remain in layer space.

use std::borrow::Cow;

use effectcraft_effects::util::{Plane, box_radii};

use super::Styles;

pub(super) struct Masks<'a> {
    pub(super) alpha: Cow<'a, Plane>,
    origin: [usize; 2],
}

impl<'a> Masks<'a> {
    pub(super) fn new(alpha: &'a Plane, styles: &Styles, scale: f64) -> Self {
        // Bevel takes derivatives of a smoothed height field and needs its own support proof.
        if alpha.data.len() >= 16_384
            && styles.bevel.is_none()
            && let Some(halo) = halo(styles, scale)
            && let Some((local, origin)) = crop(alpha, halo)
        {
            return Self { alpha: Cow::Owned(local), origin };
        }
        Self { alpha: Cow::Borrowed(alpha), origin: [0, 0] }
    }

    /// Outside a cut edge the mask has already reached its constant tail. The raw distance
    /// itself need only agree up to the largest stroke radius, where coverage saturates.
    #[inline]
    pub(super) fn index(&self, i: usize, full_width: usize) -> usize {
        if matches!(self.alpha, Cow::Borrowed(_)) {
            return i;
        }
        let x = (i % full_width).saturating_sub(self.origin[0]).min(self.alpha.w - 1);
        let y = (i / full_width).saturating_sub(self.origin[1]).min(self.alpha.h - 1);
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
    let mut radius = None;
    for (size, spread) in filters.into_iter().flatten() {
        let size = size * scale;
        if !size.is_finite() || !spread.is_finite() {
            return None;
        }
        let hard = size * spread;
        let sigma = (size - hard).max(0.0) / 2.0;
        let blur = if sigma > 0.05 { box_radii(sigma, 3).into_iter().sum() } else { 0 };
        let reach = (hard.ceil() as usize).saturating_add(blur).saturating_add(2);
        radius = Some(reach.max(radius.unwrap_or(0)));
    }
    radius
}

fn crop(alpha: &Plane, halo: usize) -> Option<(Plane, [usize; 2])> {
    let w = alpha.w;
    // Alpha bounds used for gradient alignment have a visibility threshold. Here even a
    // subthreshold sample can seed a partial distance or contribute to a blur.
    let covered = |a: &f32| *a != 0.0;
    let mut rows = alpha.data.chunks_exact(w);
    let Some(top) = rows.position(|row| row.iter().any(covered)) else {
        // With no seeds the transform is uniformly FAR and the inverse mask is all ones.
        return Some((Plane::new(1, 1), [0, 0]));
    };
    let bottom = rows.rposition(|row| row.iter().any(covered)).map_or(top + 1, |last| top + last + 2);
    let (mut left, mut right) = (w, 0);
    for row in alpha.data.chunks_exact(w).take(bottom).skip(top) {
        left = row[..left].iter().position(covered).unwrap_or(left);
        right += row[right..].iter().rposition(covered).map_or(0, |last| last + 1);
        if left <= halo && right.saturating_add(halo) >= w {
            (left, right) = (0, w);
            break;
        }
    }
    let (x, y) = (left.saturating_sub(halo), top.saturating_sub(halo));
    let end = right.saturating_add(halo).min(w);
    let bottom = bottom.saturating_add(halo).min(alpha.h);
    let (width, height) = (end - x, bottom - y);
    if width * height > alpha.data.len() / 2 {
        return None;
    }
    let mut data = Vec::with_capacity(width * height);
    for row in alpha.data.chunks_exact(w).take(bottom).skip(y) {
        let strip = &row[x..end];
        if strip.iter().any(|a| !a.is_finite()) {
            return None;
        }
        data.extend_from_slice(strip);
    }
    Some((Plane { w: width, h: height, data }, [x, y]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::styles::{BlendMode, Blending, Buf, Glow, Gradient, Image, Satin, Shadow, Stroke, paint};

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
        let glow = |precise| Glow {
            mode: BlendMode::Screen,
            opacity: 0.7,
            noise: 0.1,
            gradient: Some(Gradient::default()),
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
            let mut img = Image::new(199, 137);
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
            let alpha = Plane::alpha(&buf.img);
            let local = Masks::new(&alpha, &styles, buf.scale);
            assert!(local.alpha.data.len() < alpha.data.len());
            let full = Masks { alpha: Cow::Borrowed(&alpha), origin: [0, 0] };
            let render = |masks: &Masks<'_>| paint(&styles, Blending::default(), buf.clone(), [199.0, 137.0], 17, &alpha, masks);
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
}
