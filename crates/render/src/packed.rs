//! Finished compositor frames in BT.709 limited range. For a deep composition
//! targeting P010, use [`Request::write_surface`] with [`Precision::Deep`].
//! The owned reference [`Request::convert`] models an eight-bit RGB source.

pub mod plan;
pub mod surface;

use effectcraft_raster::Image;
use effectcraft_raster::yuv::surface::{Format, Surface};
use effectcraft_raster::yuv::{Codes420, Frame420, Planes, Yuv420, rgba_to_yuv420_mean};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RgbaMode {
    Over,
    Straight,
    Premultiplied,
    Matte,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sink {
    I420(Codes420),
    /// Mean-colour chroma plus a full-resolution, undithered alpha plane.
    Vp9Alpha {
        premultiplied: bool,
    },
    Nv12,
    P010,
    Rgba8(RgbaMode),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub sink: Sink,
    pub dither: bool,
}

impl From<Yuv420> for Request {
    fn from(to: Yuv420) -> Self {
        Self { sink: Sink::I420(to.codes), dither: to.dither }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum PackedFrame {
    I420(Frame420),
    Vp9Alpha {
        colour: Planes<u8>,
        alpha: Vec<u8>,
    },
    /// Tightly packed Y followed by UV pairs, both with width bytes per row.
    Nv12 {
        y: Vec<u8>,
        uv: Vec<u8>,
    },
    /// As NV12, in native u16 words with the low six bits clear.
    P010 {
        y: Vec<u16>,
        uv: Vec<u16>,
    },
    Rgba8(Vec<u8>),
}

pub const RING_BYTES: u64 = 256 << 20;
pub const RING_SLOTS: usize = 3;

impl Sink {
    /// Bytes in one device buffer. Invocations own eight pixels per row.
    /// Hardware inputs require complete 2×2 cells. Never truncate a row or column.
    pub fn buffer_bytes(self, w: u32, h: u32) -> Option<u64> {
        if w == 0 || h == 0 || (matches!(self, Self::Nv12 | Self::P010) && (w | h) & 1 != 0) {
            return None;
        }
        let stride = u64::from(w.checked_next_multiple_of(8)?);
        let rows = u64::from(h);
        let chroma = rows.div_ceil(2);
        stride.checked_mul(match self {
            Self::I420(Codes420::Ten) | Self::P010 => 2 * (rows + chroma),
            Self::I420(_) | Self::Nv12 => rows + chroma,
            Self::Vp9Alpha { .. } => 2 * rows + chroma,
            Self::Rgba8(_) => 4 * rows,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Precision {
    Byte,
    Deep,
}

impl Request {
    /// Write directly to a negotiated CPU mapping, including padded strides.
    /// Decline an incompatible mapping before touching either plane. A deep
    /// P010 job never passes through an eight-bit colour or dither stage.
    pub fn write_surface(self, img: &Image, bg: [f32; 3], precision: Precision, dst: &mut Surface<'_>) -> Option<()> {
        self.sink.buffer_bytes(img.width, img.height)?;
        match (self.sink, dst.format, precision) {
            (Sink::P010, Format::P010Le, Precision::Deep) => dst.write_over(img, bg).ok(),
            (Sink::P010, Format::P010Le, Precision::Byte) if !self.dither => dst.write_over_rgb8(img, bg).ok(),
            (Sink::Nv12, Format::Nv12 { dither }, _) if dither == self.dither => dst.write_over_rgb8(img, bg).ok(),
            _ => None,
        }
    }


    /// CPU reference for the same finished float image. No resizing or padding.
    pub fn convert(self, img: &Image, bg: [f32; 3]) -> Option<PackedFrame> {
        let (w, h) = (img.width, img.height);
        self.sink.buffer_bytes(w, h)?;
        if (w as usize).checked_mul(h as usize)? != img.data.len() {
            return None;
        }
        let dither = self.dither;
        let over = |codes| Yuv420 { codes, dither }.over_movie_fitted(img, bg, w, h);
        Some(match self.sink {
            Sink::I420(codes) => PackedFrame::I420(over(codes)?),
            Sink::Vp9Alpha { premultiplied } => {
                let mode = if premultiplied { RgbaMode::Premultiplied } else { RgbaMode::Straight };
                let px = mode.convert(img, bg, dither);
                PackedFrame::Vp9Alpha { colour: rgba_to_yuv420_mean(&px, w as usize, h as usize), alpha: px.as_chunks::<4>().0.iter().map(|p| p[3]).collect() }
            }
            Sink::Nv12 => {
                let Frame420::Bits8(p) = over(Codes420::Eight)? else { return None };
                PackedFrame::Nv12 { y: p.y, uv: p.u.into_iter().zip(p.v).flat_map(|(u, v)| [u, v]).collect() }
            }
            Sink::P010 => {
                let Frame420::Bits10(p) = over(Codes420::Ten)? else { return None };
                PackedFrame::P010 { y: p.y.into_iter().map(|y| y << 6).collect(), uv: p.u.into_iter().zip(p.v).flat_map(|(u, v)| [u << 6, v << 6]).collect() }
            }
            Sink::Rgba8(mode) => PackedFrame::Rgba8(mode.convert(img, bg, dither)),
        })
    }
}

impl RgbaMode {
    pub fn convert(self, img: &Image, bg: [f32; 3], dither: bool) -> Vec<u8> {
        match self {
            Self::Over if dither => img.to_rgba8_over_dithered(bg),
            Self::Over => img.to_rgba8_over(bg),
            Self::Straight if dither => img.to_rgba8_dithered(),
            Self::Straight => img.to_rgba8(),
            Self::Premultiplied => premultiplied8(img, dither),
            Self::Matte => img
                .data
                .iter()
                .flat_map(|p| {
                    let a = (p[3].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    [a, a, a, 255]
                })
                .collect(),
        }
    }
}

fn premultiplied8(img: &Image, dither: bool) -> Vec<u8> {
    let w = img.width.max(1) as usize;
    let mut out = Vec::with_capacity(img.data.len() * 4);
    for (i, p) in img.data.iter().enumerate() {
        // A NaN upper bound would panic in the colour clamp. Its alpha byte is zero.
        let a = if p[3].is_nan() { 0.0 } else { p[3].clamp(0.0, 1.0) };
        let a8 = (a * 255.0 + 0.5) as u8;
        let (x, y) = ((i % w) as u32, (i / w) as u32);
        for channel in &p[..3] {
            let v = channel.clamp(0.0, a);
            // Dither may round up past the rounded alpha; premultiplied colour never exceeds it.
            out.push(if dither { effectcraft_raster::dither_u8(v, x, y).min(a8) } else { (v * 255.0 + 0.5) as u8 });
        }
        out.push(a8);
    }
    out
}
