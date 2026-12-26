//! The renderer sees only real source pixels. Transparent padding is in
//! output coordinates and must never participate in field selection.

use super::{BitDepth, Image, PxRect};

#[derive(Clone, Copy)]
pub(super) struct Window {
    pub(super) source: PxRect,
    offset: (u32, u32),
    size: (u32, u32),
}

impl Window {
    pub(super) fn new((w, h): (u32, u32), (top, left, bottom, right): (i32, i32, i32, i32), depth: BitDepth) -> Option<Self> {
        // Retain the packed 8-bit path's existing admission. Only float
        // renders at deep project depths opt into the extra placement.
        if depth == BitDepth::Bpc8 && [top, left, bottom, right].iter().any(|&edge| edge < 0) {
            return None;
        }
        let window = Self::readback((w, h), (top, left, bottom, right))?;
        let (width, height) = window.size;
        // Charge the padded result too. Larger draws retain the existing
        // whole-canvas optimizations that a renderer clip disables.
        if u64::from(width) * u64::from(height) > u64::from(w) * u64::from(h) / 4 {
            return None;
        }
        Some(window)
    }

    /// A final transfer window leaves the compositor unclipped, so even large
    /// crops can reduce the transfer without disabling whole-frame rendering.
    pub(super) fn readback((w, h): (u32, u32), (top, left, bottom, right): (i32, i32, i32, i32)) -> Option<Self> {
        let axis = |side: u32, near: i32, far: i32| {
            let start = near.max(0) as u32;
            let end = side.checked_sub(far.max(0) as u32)?;
            if start >= end {
                // A collapsed crop has special one-pixel semantics. Also
                // decline a window entirely outside the composition.
                return None;
            }
            let offset = near.min(0).unsigned_abs();
            let size = (end - start).checked_add(offset)?.checked_add(far.min(0).unsigned_abs())?;
            Some((start, end, offset, size))
        };
        let (x0, x1, x, width) = axis(w, left, right)?;
        let (y0, y1, y, height) = axis(h, top, bottom)?;
        // Avoid materializing an enlarged padded image that the full-frame
        // bicubic sampler may be able to skip entirely.
        if width > i32::MAX as u32 || height > i32::MAX as u32 || u64::from(width) * u64::from(height) >= u64::from(w) * u64::from(h) {
            return None;
        }
        Some(Self { source: PxRect { x0, y0, x1, y1 }, offset: (x, y), size: (width, height) })
    }

    pub(super) fn matches(self, img: &Image) -> bool {
        img.width == self.source.x1 - self.source.x0 && img.height == self.source.y1 - self.source.y0
    }

    /// Place the source directly in the visible grid. Chroma phase is
    /// anchored to the output, including an odd left or top pad.
    pub(super) fn main10(self, img: &Image, bg: [f32; 3], coded: (u32, u32)) -> Option<effectcraft_raster::yuv::Planes<u16>> {
        let (x, y) = self.offset;
        crate::deep::sink::unscaled(img, bg, (-(x as i32), -(y as i32)), self.size, coded)
    }

    pub(super) fn finish(self, img: Image) -> Image {
        if self.size == (img.width, img.height) {
            return img;
        }
        // Preserve all four premultiplied components, including HDR colour
        // above alpha. Background flattening belongs to the channel writer.
        let (x, y) = self.offset;
        let (width, height) = self.size;
        let mut out = Image::new(width, height);
        let rows = out.data.chunks_exact_mut(width as usize).skip(y as usize);
        for (dst, src) in rows.zip(img.data.chunks_exact(img.width as usize)) {
            dst[x as usize..][..src.len()].copy_from_slice(src);
        }
        out
    }
}
