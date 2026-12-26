//! Isolate a shutter without changing its sampling grid or its sample count.

use super::{BlendMode, Buf, Image, IntoParallelRefIterator, Mat3, ParallelIterator, Placement, WarpOpts, WarpSource, color::PxRect};

pub(super) fn shutter(size: (u32, u32), pl: &Placement, buf: &Buf, opacity: f32, clip: Option<PxRect>) -> Option<(Image, u32, u32)> {
    let sum = WarpOpts { sampling: pl.sampling, clip: clip.map(PxRect::to_rect), ..Default::default() };
    let (acc, x, y) = WarpSource::new(&buf.img).isolated(size, &pl.matrices, &sum)?;
    // Apply opacity once, after averaging, just as in place_changed.
    let mut img = Image::new(acc.width, acc.height);
    img.blend_from(&acc, BlendMode::Normal, opacity, 0);
    Some((img, x, y))
}

/// A provider too large for ordinary isolation can still be cheap over a small
/// foreground. Only clip the destination of the final warp. Both inputs have
/// already evaluated masks, effects and parented motion, including their reach.
pub(super) fn over_body(size: (u32, u32), pl: &Placement, buf: &Buf, opacity: f32, body: PxRect) -> Option<(Image, u32, u32)> {
    if pl.matrices.len() < 2 || !body.within(size.0, size.1) || !(0.0..=1.0).contains(&opacity) {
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
    shutter(size, pl, buf, opacity, Some(body))
}
