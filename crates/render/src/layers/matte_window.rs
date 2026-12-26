//! Bounds shared by consumer and provider placement.

use super::{Image, IndexedParallelIterator, Mat3, ParallelIterator, ParallelSlice, Placement, color::PxRect, join_rect};

/// Check the inverse even for samples that miss the crop. Overflow in the
/// skipped exterior could otherwise turn a transparent pixel into NaN.
pub(super) fn bounded_transforms(pl: &Placement) -> bool {
    let bounded = |m: &Mat3| m.is_affine() && m.0.iter().flatten().all(|v| v.abs() <= f64::MAX / (8.0 * f64::from(u32::MAX)));
    pl.matrices.iter().all(|m| bounded(m) && m.inverse().as_ref().is_some_and(bounded))
}

/// A mask can leave a tiny patch in a canvas-sized adjustment. Inspect the
/// *finished* alpha after expansion, feather and mask blur. Do not crop the
/// source or alter the previously chosen placement or adaptive sample count.
pub(super) fn masked_window(size: (u32, u32), pl: &Placement, image: &Image) -> Option<PxRect> {
    let canvas = u64::from(size.0) * u64::from(size.1);
    let translation = |m: &Mat3| {
        let [[a, b, x], [c, d, y], last] = m.0;
        [a, b, c, d] == [1.0, 0.0, 0.0, 1.0] && last == [0.0, 0.0, 1.0] && x.abs() <= f64::from(u32::MAX) && y.abs() <= f64::from(u32::MAX)
    };
    if image.is_empty() || image.data.len() as u64 > canvas.saturating_mul(2) || pl.matrices.is_empty() || !pl.matrices.iter().all(translation) {
        return None;
    }
    // Include negative taps, arbitrarily faint alpha and nonfinite samples.
    // A fully covered diagonal already spans the entire source.
    let covered = |p: &effectcraft_raster::Px| p[3] != 0.0;
    if covered(image.data.first()?) && covered(image.data.last()?) {
        return None;
    }
    let source = image
        .data
        .par_chunks_exact(image.width as usize)
        .enumerate()
        .filter_map(|(y, row)| {
            let x0 = row.iter().position(covered)? as u32;
            let x1 = row.iter().rposition(covered)? as u32 + 1;
            Some(PxRect { x0, x1, y0: y as u32, y1: y as u32 + 1 })
        })
        .reduce_with(join_rect)
        .unwrap_or(PxRect { x0: 0, x1: 0, y0: 0, y1: 0 });
    if source.x0 == source.x1 {
        return Some(source);
    }
    let mut window = PxRect { x0: 0, x1: 0, y0: 0, y1: 0 };
    for m in &pl.matrices {
        // Unit translations never choose a mip level. Retain two pixels
        // for the widest cubic tap and one for fractional edge rounding.
        let (x, y) = (m.0[0][2], m.0[1][2]);
        let r = PxRect::covering(x + f64::from(source.x0), y + f64::from(source.y0), x + f64::from(source.x1), y + f64::from(source.y1), 3.0)?;
        window = join_rect(window, r.clamp_to(size.0, size.1));
        if u64::from(window.x1 - window.x0) * u64::from(window.y1 - window.y0) > canvas / 4 {
            return None;
        }
    }
    Some(window)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Buf, WarpOpts, vec2};
    use effectcraft_raster::warp::WarpSource;
    use effectcraft_raster::Sampling;

    #[test]
    fn sparse_adjustment_shutter_keeps_subthreshold_edges_across_misses() {
        let size = (131, 73);
        let mut src = Image::new(size.0, size.1);
        src.data[31 * 131 + 22] = [1e-12; 4];
        src.data[34 * 131 + 41] = [0.8; 4];
        let poses = vec![Mat3::translate(vec2(-2.75, 0.125)), Mat3::translate(vec2(11.5, -5.5)), Mat3::translate(vec2(200.0, 0.0))];
        let mut pl = Placement { matrices: poses, sampling: Sampling::Nearest, seed: 0 };
        for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
            pl.sampling = sampling;
            let rect = masked_window(size, &pl, &src).unwrap();
            let mut source = WarpSource::new(&src);
            let (crop, x, y) = source.isolated_shutter_window(size, &pl.matrices, sampling, 1.0, Some(rect.to_rect())).unwrap();
            let mut full = Image::new(size.0, size.1);
            assert!(source.blend_shutter(&mut full, &pl.matrices, &WarpOpts { sampling, ..Default::default() }));
            let expanded = crop.crop(-i64::from(x), -i64::from(y), size.0, size.1);
            assert!(crop.data.len() < full.data.len() / 4);
            assert!(full.data.iter().any(|p| p[3] > 0.0 && p[3] < 1e-8));
            assert!(expanded.data.iter().zip(&full.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{sampling:?}");
        }
        // A late parent scale invalidates the support proof even if earlier
        // poses were translations. A minified sample can read a different mip.
        pl.matrices.push(Mat3::scale(vec2(0.25, 0.25)));
        assert!(masked_window(size, &pl, &src).is_none());
        pl.matrices = vec![Mat3::IDENTITY];
        src.data[31 * 131 + 5][3] = f32::NAN;
        assert!(masked_window(size, &pl, &src).unwrap().x0 <= 5);
        src.data.fill([1.0; 4]);
        assert!(masked_window(size, &pl, &src).is_none());
    }

    #[test]
    fn clipped_shutter_keeps_the_weight_of_misses_and_refuses_unsafe_exteriors() {
        let size = (127, 79);
        let mut buf = Buf { img: Image::new(size.0, size.1), offset: [0.0; 2], scale: 1.0 };
        for (i, px) in buf.img.data.iter_mut().enumerate() {
            let v = (i % 43) as f32 / 50.0;
            *px = [v, 0.2, v * 0.75, 0.9];
        }
        let body = PxRect { x0: 47, y0: 18, x1: 62, y1: 43 };
        let a = Mat3::translate(vec2(-0.5, 1.25));
        let b = Mat3::translate(vec2(0.125, -0.25)) * Mat3::rotate_deg(4.5);
        // The last sample hits the canvas but misses the foreground.
        let miss = Mat3::translate(vec2(80.0, 0.0));
        let mut pl = Placement { matrices: vec![a, a, b, miss], sampling: Sampling::Nearest, seed: 0 };
        for sampling in [Sampling::Nearest, Sampling::Bilinear, Sampling::Bicubic] {
            pl.sampling = sampling;
            let opts = WarpOpts { sampling, opacity: 0.73, ..Default::default() };
            let mut full = Image::new(size.0, size.1);
            assert!(WarpSource::new(&buf.img).blend_shutter(&mut full, &pl.matrices, &opts));
            assert!(WarpSource::new(&buf.img).isolated_shutter(size, &pl.matrices, sampling, opts.opacity).is_none());
            let window = super::super::matte_window(size, body, &pl, &buf, opts.opacity).unwrap();
            let (crop, x, y) = WarpSource::new(&buf.img).isolated_shutter_window(size, &pl.matrices, sampling, opts.opacity, Some(window.to_rect())).unwrap();
            assert_eq!((x, y, x + crop.width, y + crop.height), (body.x0, body.y0, body.x1, body.y1));
            let reference = full.crop(i64::from(x), i64::from(y), crop.width, crop.height);
            assert!(reference.data.iter().any(|p| p[3] > 0.0));
            assert!(crop.data.iter().zip(&reference.data).all(|(p, q)| p.map(f32::to_bits) == q.map(f32::to_bits)));
        }
        let dense = PxRect { x0: 0, y0: 0, x1: size.0, y1: size.1 };
        assert!(super::super::matte_window(size, dense, &pl, &buf, 1.0).is_none());
        assert!(super::super::matte_window(size, body, &pl, &buf, f32::NAN).is_none());
        buf.img.data[0][1] = f32::NAN;
        assert!(super::super::matte_window(size, body, &pl, &buf, 1.0).is_none());
        buf.img.data[0][1] = 0.2;
        pl.matrices.push(Mat3::scale(vec2(0.0, 1.0)));
        assert!(super::super::matte_window(size, body, &pl, &buf, 1.0).is_none());
    }
}
