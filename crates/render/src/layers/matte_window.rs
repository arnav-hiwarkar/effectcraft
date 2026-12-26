//! Isolate a placement without changing its sampling grid or its sample count.

use super::{BlendMode, Buf, Image, IntoParallelRefIterator, Mat3, ParallelIterator, Placement, WarpOpts, WarpSource, color::PxRect};

pub(super) fn isolate(size: (u32, u32), pl: &Placement, buf: &Buf, opacity: f32, clip: Option<PxRect>) -> Option<(Image, u32, u32)> {
    let opts = WarpOpts { sampling: pl.sampling, clip: clip.map(PxRect::to_rect), ..Default::default() };
    let mut source = WarpSource::new(&buf.img);
    if pl.matrices.len() == 1 {
        return source.isolated(size, &pl.matrices, &WarpOpts { opacity, ..opts });
    }
    let (acc, x, y) = source.isolated(size, &pl.matrices, &opts)?;
    // Apply opacity once, after averaging, just as in place_changed.
    let mut img = Image::new(acc.width, acc.height);
    img.blend_from(&acc, BlendMode::Normal, opacity, 0);
    Some((img, x, y))
}

/// Geometry can cover the canvas even though a mask left only a small patch.
/// Use only writes tracked by the completed Normal warp onto transparent black.
/// This includes filtered edges and NaNs. An empty warp can have a sentinel origin.
pub(super) fn written(image: &Image, drawn: Option<[u32; 4]>) -> Option<(Image, u32, u32)> {
    let [x, y, right, bottom] = drawn?;
    if x >= right || y >= bottom || right > image.width || bottom > image.height {
        return None;
    }
    let (w, h) = (right - x, bottom - y);
    if w as usize * h as usize > image.data.len() / 4 {
        return None;
    }
    Some((image.crop(i64::from(x), i64::from(y), w, h), x, y))
}

/// A provider too large for ordinary isolation can still be cheap over a small
/// foreground. Only clip the destination of the final warp. Both inputs have
/// already evaluated masks, effects and parented motion, including their reach.
pub(super) fn over_body(size: (u32, u32), pl: &Placement, buf: &Buf, opacity: f32, body: PxRect) -> Option<(Image, u32, u32)> {
    if pl.matrices.is_empty() || !body.within(size.0, size.1) || !(opacity > 0.0 && opacity <= 1.0) {
        return None;
    }
    // Bound the cost of proving the skipped exterior safe. Keep the row-wise
    // shutter on dense foregrounds and heavily downsampled sources.
    let canvas = u64::from(size.0) * u64::from(size.1);
    let area = u64::from(body.x1 - body.x0) * u64::from(body.y1 - body.y0);
    if area > canvas / 4 || buf.img.data.len() as u64 > canvas.saturating_mul(2) {
        return None;
    }
    // A NaN matte changes even transparent black outside the body. Check every
    // processed source channel, including hidden RGB. Leave ample headroom for
    // mip reduction, cubic taps, weighted accumulation and the luma dot product.
    // Bound inverses too, including those of samples that miss the body.
    let bounded = |m: &Mat3| m.is_affine() && m.0.iter().flatten().all(|v| v.abs() <= 1e12);
    if !pl.matrices.iter().all(|m| bounded(m) && m.inverse().as_ref().is_some_and(bounded))
        || !buf.img.data.par_iter().all(|p| p.iter().all(|v| v.abs() <= 65536.0))
    {
        return None;
    }
    let window = isolate(size, pl, buf, opacity, Some(body))?;
    #[cfg(test)]
    super::MATTE_WINDOW_PIXELS.set(window.0.data.len());
    Some(window)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vec2;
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
            assert!(isolate(size, &pl, &buf, opts.opacity, None).is_none());
            let (crop, x, y) = over_body(size, &pl, &buf, opts.opacity, body).unwrap();
            assert_eq!((x, y, x + crop.width, y + crop.height), (body.x0, body.y0, body.x1, body.y1));
            let reference = full.crop(i64::from(x), i64::from(y), crop.width, crop.height);
            assert!(reference.data.iter().any(|p| p[3] > 0.0));
            assert!(crop.data.iter().zip(&reference.data).all(|(p, q)| p.map(f32::to_bits) == q.map(f32::to_bits)));
        }
        let dense = PxRect { x0: 0, y0: 0, x1: size.0, y1: size.1 };
        assert!(over_body(size, &pl, &buf, 1.0, dense).is_none());
        assert!(over_body(size, &pl, &buf, f32::NAN, body).is_none());
        buf.img.data[0][1] = f32::NAN;
        assert!(over_body(size, &pl, &buf, 1.0, body).is_none());
        buf.img.data[0][1] = 0.2;
        pl.matrices.push(Mat3::scale(vec2(0.0, 1.0)));
        assert!(over_body(size, &pl, &buf, 1.0, body).is_none());
    }
}
