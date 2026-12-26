//! Bounds shared by consumer and provider placement.

use super::{Mat3, Placement};

/// Check the inverse even for samples that miss the crop. Overflow in the
/// skipped exterior could otherwise turn a transparent pixel into NaN.
pub(super) fn bounded_transforms(pl: &Placement) -> bool {
    let bounded = |m: &Mat3| m.is_affine() && m.0.iter().flatten().all(|v| v.abs() <= f64::MAX / (8.0 * f64::from(u32::MAX)));
    pl.matrices.iter().all(|m| bounded(m) && m.inverse().as_ref().is_some_and(bounded))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Buf, Image, WarpOpts, color::PxRect, vec2};
    use effectcraft_raster::warp::WarpSource;
    use effectcraft_raster::Sampling;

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
