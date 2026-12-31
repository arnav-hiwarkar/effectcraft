//! Optional final conversion of an already composited linear RGBA16F frame.
//! The caller must negotiate the same H.273 tags at the encoder and muxer.
//! No gamut mapping, tone mapping, scaling, padding or implicit depth reduction.

use super::{Colour, Format, Surface, WriteError, p010};
use effectcraft_color::ColorSpace;
use half::f16;
use rayon::prelude::*;

/// Linear input in the named space's primaries and reference-white units.
/// HLG is scene referred. PQ is display referred.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Rec709,
    Rec2100Pq,
    Rec2100Hlg,
}

impl Signal {
    pub fn colour(self) -> Colour {
        match self {
            Self::Rec709 => Colour::BT709_LIMITED,
            Self::Rec2100Pq => Colour { primaries: 9, transfer: 16, matrix: 9, full_range: false },
            Self::Rec2100Hlg => Colour { primaries: 9, transfer: 18, matrix: 9, full_range: false },
        }
    }

    fn space(self) -> ColorSpace {
        match self {
            Self::Rec709 => ColorSpace::Rec709,
            Self::Rec2100Pq => ColorSpace::Rec2100Pq,
            Self::Rec2100Hlg => ColorSpace::Rec2100Hlg,
        }
    }
}

/// Tight, top-down, opaque linear pixels. Never narrow an f32 render for this path.
pub struct Frame<'a> {
    pub pixels: &'a [[f16; 4]],
    pub width: u32,
    pub height: u32,
    pub signal: Signal,
}

/// Describes only the completed host write, including its actual plane pitches.
/// Does not attest encoder submission, bitstream tags or HDR mastering metadata.
#[derive(Debug, PartialEq, Eq)]
pub struct Receipt {
    pub colour: Colour,
    pub format: Format,
    pub width: u32,
    pub height: u32,
    pub y_stride: usize,
    pub uv_stride: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Surface(WriteError),
    NonFiniteOrNonOpaque,
}

/// Reuse across frames. Index by the exact half bits, with no interpolation.
pub struct Converter {
    signal: Signal,
    encoded: Vec<f32>,
}

impl Converter {
    pub fn new(signal: Signal) -> Self {
        let curve = signal.space().curve();
        let encoded = (0..=u16::MAX)
            .map(|bits| {
                let v = f16::from_bits(bits).to_f32();
                if v.is_finite() && v >= 0.0 { curve.encode(v).clamp(0.0, 1.0) } else { 0.0 }
            })
            .collect();
        Self { signal, encoded }
    }

    /// Refusals leave both planes untouched. Require exact, even codec geometry.
    pub fn write(&self, frame: Frame<'_>, dst: &mut Surface<'_>) -> Result<Receipt, Error> {
        if frame.signal != self.signal || dst.colour != self.signal.colour() || (self.signal != Signal::Rec709 && dst.format != Format::P010Le) {
            return Err(Error::Surface(WriteError::UnsupportedColour));
        }
        let (w, h) = (frame.width as usize, frame.height as usize);
        if (frame.width, frame.height) != (dst.width, dst.height) || w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
            return Err(Error::Surface(WriteError::InvalidDimensions));
        }
        if w.checked_mul(h) != Some(frame.pixels.len()) {
            return Err(Error::Surface(WriteError::InvalidSourceLength));
        }
        // Validate before dispatch so even a bad final pixel cannot leave a partial frame.
        if frame.pixels.par_iter().any(|p| p[3] != f16::ONE || p[..3].iter().any(|v| !v.is_finite())) {
            return Err(Error::NonFiniteOrNonOpaque);
        }
        match dst.format {
            Format::Nv12 { .. } => self.pack(frame.pixels, dst, |v| [crate::whole(v + 0.5) as u8]),
            Format::P010Le => self.pack(frame.pixels, dst, p010),
        }
        .map_err(Error::Surface)?;
        Ok(Receipt { colour: dst.colour, format: dst.format, width: dst.width, height: dst.height, y_stride: dst.y.stride, uv_stride: dst.uv.stride })
    }

    fn pack<const N: usize>(&self, pixels: &[[f16; 4]], dst: &mut Surface<'_>, code: impl Fn(f32) -> [u8; N] + Sync) -> Result<(), WriteError> {
        let (w, h) = (dst.width as usize, dst.height as usize);
        let (ys, uvs) = (dst.y.stride, dst.uv.stride);
        let y = dst.y.rows(w, h, N).ok_or(WriteError::InvalidLumaPlane)?;
        let uv = dst.uv.rows(w, h / 2, N).ok_or(WriteError::InvalidChromaPlane)?;
        let (kr, kg, kb, db, dr) = match self.signal {
            Signal::Rec709 => (0.2126, 0.7152, 0.0722, 1.8556, 1.5748),
            _ => (0.2627, 0.6780, 0.0593, 1.8814, 1.4746),
        };
        let format = dst.format;
        pixels.par_chunks_exact(2 * w).zip(y.par_chunks_mut(2 * ys)).zip(uv.par_chunks_mut(uvs)).enumerate().for_each(|(cy, ((src, luma), chroma))| {
            let uv = chroma[..w * N].as_chunks_mut::<N>().0;
            for (cx, pair) in uv.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let (mut cb, mut cr) = (0., 0.);
                for (dy, row) in luma.chunks_mut(ys).enumerate() {
                    for x in 2 * cx..2 * cx + 2 {
                        let p = src[dy * w + x];
                        let [r, g, b] = [0, 1, 2].map(|i| {
                            let v = self.encoded[p[i].to_bits() as usize];
                            match format {
                                Format::P010Le => v,
                                Format::Nv12 { dither } => {
                                    let byte = if dither { crate::dither_u8(v, x as u32, (2 * cy + dy) as u32) } else { crate::byte(v) as u8 };
                                    crate::yuv::UNIT8[byte as usize]
                                }
                            }
                        });
                        let l = kr * r + kg * g + kb * b;
                        row[x * N..(x + 1) * N].copy_from_slice(&code(16. + 219. * l));
                        cb += (b - l) / db;
                        cr += (r - l) / dr;
                    }
                }
                *pair = [code(128. + 224. * cb / 4.), code(128. + 224. * cr / 4.)];
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests;
