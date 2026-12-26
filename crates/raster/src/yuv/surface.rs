//! Direct, synchronous conversion to caller-owned semi-planar 4:2:0 host memory.
//! No codec padding or field conversion. The caller owns negotiation and submission.

mod bytes;
pub use bytes::rgba8_pair;

use crate::{Image, Px};
use rayon::prelude::*;

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod native;

#[cfg(test)]
mod tests;

/// Destination layout and the default RGB precision for [`Surface::write_over`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Match [`super::Codes420::Eight`], including RGB8 rounding before the matrix.
    Nv12 { dither: bool },
    /// Float RGB to ten-bit codes, high-aligned in little-endian words. No RGB8 step.
    P010Le,
}

/// H.273 code points and range from the destination request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colour {
    pub primaries: u32,
    pub transfer: u32,
    pub matrix: u32,
    pub full_range: bool,
}

impl Colour {
    pub const BT709_LIMITED: Self = Self { primaries: 1, transfer: 1, matrix: 1, full_range: false };
}

/// A plane starting at its first visible sample. Stride is in bytes, including padding.
pub struct Plane<'a> {
    pub bytes: &'a mut [u8],
    pub stride: usize,
}

impl Plane<'_> {
    // Last-row padding need not be mapped. Restrict parallel iteration to this picture
    // even if the caller has supplied additional rows of backing storage.
    fn rows(&mut self, samples: usize, rows: usize, sample_bytes: usize) -> Option<&mut [u8]> {
        let active = samples.checked_mul(sample_bytes)?;
        if self.stride < active || !self.stride.is_multiple_of(sample_bytes) || self.stride > isize::MAX as usize {
            return None;
        }
        let end = (rows - 1).checked_mul(self.stride)?.checked_add(active)?;
        self.bytes.get_mut(..end)
    }
}

/// Separate Y and CbCr mappings, both top to bottom. Width and height are in luma pixels.
pub struct Surface<'a> {
    pub format: Format,
    pub colour: Colour,
    pub width: u32,
    pub height: u32,
    pub y: Plane<'a>,
    pub uv: Plane<'a>,
}

/// A refusal leaves both plane mappings untouched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteError {
    UnsupportedColour,
    InvalidDimensions,
    InvalidSourceLength,
    InvalidLumaPlane,
    InvalidChromaPlane,
}

// Scale the unrounded float code. Multiplication by four is exact
// and gives the Main10 offsets 64/512 and spans 876/896.
#[inline]
fn p010(v: f32) -> [u8; 2] {
    ((crate::whole(4.0 * v + 0.5) as u16) << 6).to_le_bytes()
}

impl Surface<'_> {
    /// Composite premultiplied `img` over opaque `bg`, both already in Rec. 709
    /// output transfer space. Only [`Colour::BT709_LIMITED`] is supported.
    ///
    /// Dimensions must match exactly and be nonzero. Odd sides count only real
    /// pixels in the last cell. Provide `width` Y samples per row and
    /// `2 * ceil(width / 2)` UV samples for each of `ceil(height / 2)` chroma rows.
    /// P010 strides must be even. Padding and trailing bytes are never written.
    pub fn write_over(&mut self, img: &Image, bg: [f32; 3]) -> Result<(), WriteError> {
        self.write_region(img, bg, None)
    }

    /// Like [`Self::write_over`] for a fully contained source window the
    /// size of this surface. Chroma pairs and dither start at output (0, 0),
    /// including when the source origin falls inside a chroma cell.
    pub fn write_over_window(&mut self, img: &Image, bg: [f32; 3], origin: (u32, u32)) -> Result<(), WriteError> {
        self.write_region(img, bg, Some(origin))
    }

    fn write_region(&mut self, img: &Image, bg: [f32; 3], origin: Option<(u32, u32)>) -> Result<(), WriteError> {
        match self.format {
            Format::Nv12 { .. } => self.write_rgb8_region(img, bg, origin),
            Format::P010Le => self.write(
                img,
                origin,
                |p, _, _| {
                    // Deep RGB treats NaN alpha as transparent and NaN colour as black.
                    let unit = |v: f32| if v > 0.0 { v.min(1.0) } else { 0.0 };
                    let k = 1.0 - unit(p[3]);
                    [0, 1, 2].map(|i| unit(p[i] + bg[i] * k))
                },
                p010,
            ),
        }
    }

    /// Like [`Self::write_over`], but always round composited RGB to the byte
    /// grid before the matrix. Use for 8-bpc renders even on a P010 destination.
    /// A deep render targeting ten bits must use [`Self::write_over`] instead.
    pub fn write_over_rgb8(&mut self, img: &Image, bg: [f32; 3]) -> Result<(), WriteError> {
        self.write_rgb8_region(img, bg, None)
    }

    /// Apply the RGB8 rounding of [`Self::write_over_rgb8`] to a contained
    /// window. A float retry of a byte render must still round before P010.
    pub fn write_over_rgb8_window(&mut self, img: &Image, bg: [f32; 3], origin: (u32, u32)) -> Result<(), WriteError> {
        self.write_rgb8_region(img, bg, Some(origin))
    }

    fn write_rgb8_region(&mut self, img: &Image, bg: [f32; 3], origin: Option<(u32, u32)>) -> Result<(), WriteError> {
        let dither = matches!(self.format, Format::Nv12 { dither: true });
        let rgb = |p: Px, x, y| {
            // As in Image::to_rgba8_over, NaN alpha makes all three bytes zero.
            let k = 1.0 - p[3].clamp(0.0, 1.0);
            [0, 1, 2].map(|i| {
                let v = p[i] + bg[i] * k;
                let byte = if dither { crate::dither_u8(v, x, y) } else { crate::byte(v) as u8 };
                super::UNIT8[byte as usize]
            })
        };
        match self.format {
            Format::Nv12 { .. } => self.write(img, origin, rgb, |v| [crate::whole(v + 0.5) as u8]),
            Format::P010Le => self.write(img, origin, rgb, p010),
        }
    }

    fn write<const N: usize>(
        &mut self,
        img: &Image,
        origin: Option<(u32, u32)>,
        rgb: impl Fn(Px, u32, u32) -> [f32; 3] + Sync,
        code: impl Fn(f32) -> [u8; N] + Sync,
    ) -> Result<(), WriteError> {
        if self.colour != Colour::BT709_LIMITED {
            return Err(WriteError::UnsupportedColour);
        }
        let (left, top) = origin.unwrap_or_default();
        if self.width == 0
            || self.height == 0
            || (origin.is_none() && (self.width, self.height) != (img.width, img.height))
            || left.checked_add(self.width).is_none_or(|end| end > img.width)
            || top.checked_add(self.height).is_none_or(|end| end > img.height)
        {
            return Err(WriteError::InvalidDimensions);
        }
        if (img.width as usize).checked_mul(img.height as usize) != Some(img.data.len()) {
            return Err(WriteError::InvalidSourceLength);
        }

        let (w, h) = (self.width as usize, self.height as usize);
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        let dither = matches!(self.format, Format::Nv12 { dither: true });
        let (ys, uvs) = (self.y.stride, self.uv.stride);
        let uv_samples = w.div_ceil(2) * 2;
        let y = self.y.rows(w, h, N).ok_or(WriteError::InvalidLumaPlane)?;
        let uv = self.uv.rows(uv_samples, h.div_ceil(2), N).ok_or(WriteError::InvalidChromaPlane)?;

        // Both native and scalar paths see the same output-local row pair.
        // Keep the source stride through the last row, including on odd heights.
        let (left, top, stride) = (left as usize, top as usize, img.width as usize);
        let source = &img.data[top * stride..(top + h) * stride];
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        let cpu = super::dispatch::detect(w);
        let pairs = source.par_chunks(2 * stride).zip(y.par_chunks_mut(2 * ys)).zip(uv.par_chunks_mut(uvs));
        pairs.enumerate().for_each(|(cy, ((src, luma), chroma))| {
            let rows = if src.len() == stride { 1 } else { 2 };
            let uv = &mut chroma.as_chunks_mut::<N>().0[..uv_samples];
            let start = 0;
            #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
            let start = if rows == 2
                && let Some(cpu) = cpu
            {
                let (top, bottom) = src.split_at(stride);
                let (top, bottom) = (&top[left..left + w], &bottom[left..left + w]);
                let (yt, yb) = luma.split_at_mut(ys);
                let dst = [yt.as_chunks_mut::<N>().0, yb.as_chunks_mut::<N>().0];
                native::run(cpu, [top, bottom], dst, uv, dither.then_some((2 * cy) as u32), &rgb, &code);
                w / native::WIDTH * native::WIDTH
            } else {
                start
            };
            for (cx, pair) in uv.as_chunks_mut::<2>().0.iter_mut().enumerate().skip(start / 2) {
                let x = cx * 2;
                let cols = (w - x).min(2);
                let (mut cb, mut cr) = (0.0, 0.0);
                // Keep TL, TR, BL, BR addition order even on half-code ties.
                for (dy, (row, dst)) in src.chunks_exact(stride).zip(luma.chunks_mut(ys)).enumerate() {
                    let out = &mut dst.as_chunks_mut::<N>().0[x..x + cols];
                    for (dx, sample) in out.iter_mut().enumerate() {
                        let [r, g, b] = rgb(row[left + x + dx], (x + dx) as u32, (2 * cy + dy) as u32);
                        let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                        *sample = code(16.0 + 219.0 * l);
                        cb += (b - l) / 1.8556;
                        cr += (r - l) / 1.5748;
                    }
                }
                let count = (cols * rows) as f32;
                *pair = [code(128.0 + 224.0 * cb / count), code(128.0 + 224.0 * cr / count)];
            }
        });
        Ok(())
    }
}
