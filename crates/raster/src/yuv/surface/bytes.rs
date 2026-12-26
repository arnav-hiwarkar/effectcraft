//! Already flattened byte inputs. Do not composite again or dither by position.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
use super::native;
use super::WriteError;
use crate::yuv::{BLOCK, luma_chroma};

/// Convert two equal even-width RGBA8 rows to Y and interleaved CbCr, ignoring
/// alpha. Each destination slice starts at the first affected sample and has
/// one sample per input column. The pure `code` function maps an unrounded
/// limited-range value in 8-bit units to its final storage bytes.
/// A malformed pair is refused before any plane is touched.
#[inline]
pub fn rgba8_pair<const N: usize>(
    [a, b]: [&[[u8; 4]]; 2],
    [yt, yb]: [&mut [[u8; N]]; 2],
    uv: &mut [[u8; N]],
    code: impl Fn(f32) -> [u8; N],
) -> Result<(), WriteError> {
    let width = a.len();
    if width == 0 || !width.is_multiple_of(2) || N == 0 {
        return Err(WriteError::InvalidDimensions);
    }
    if b.len() != width {
        return Err(WriteError::InvalidSourceLength);
    }
    if yt.len() != width || yb.len() != width {
        return Err(WriteError::InvalidLumaPlane);
    }
    if uv.len() != width {
        return Err(WriteError::InvalidChromaPlane);
    }
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    if a.len() >= native::WIDTH
        && let Some(cpu) = native::Cpu::try_new()
    {
        let rgb = |[r, g, b, _]: [u8; 4], _, _| {
            #[cfg(target_arch = "x86_64")]
            let unit = crate::yuv::unit;
            #[cfg(target_arch = "aarch64")]
            let unit = |x: u8| crate::yuv::UNIT8[x as usize];
            [r, g, b].map(unit)
        };
        native::run(cpu, [a, b], [&mut *yt, &mut *yb], uv, None, &rgb, &code);
        let end = a.len() / native::WIDTH * native::WIDTH;
        blocks::<2, N>(&a[end..], &b[end..], &mut yt[end..], &mut yb[end..], &mut uv[end..], &code);
        return Ok(());
    }
    let full = a.len() / BLOCK * BLOCK;
    blocks::<BLOCK, N>(&a[..full], &b[..full], &mut yt[..full], &mut yb[..full], &mut uv[..full], &code);
    blocks::<2, N>(&a[full..], &b[full..], &mut yt[full..], &mut yb[full..], &mut uv[full..], &code);
    Ok(())
}

#[inline]
fn blocks<const B: usize, const N: usize>(
    top: &[[u8; 4]],
    bottom: &[[u8; 4]],
    yt: &mut [[u8; N]],
    yb: &mut [[u8; N]],
    uv: &mut [[u8; N]],
    code: &impl Fn(f32) -> [u8; N],
) {
    let rgb = top.as_chunks::<B>().0.iter().zip(bottom.as_chunks::<B>().0);
    let luma = yt.as_chunks_mut::<B>().0.iter_mut().zip(yb.as_chunks_mut::<B>().0);
    for (((a, b), (ya, yb)), pairs) in rgb.zip(luma).zip(uv.as_chunks_mut::<B>().0) {
        let y = |l| code(16.0 + 219.0 * l);
        let a = luma_chroma(a, ya, y);
        let b = luma_chroma(b, yb, y);
        for (i, pair) in pairs.as_chunks_mut::<2>().0.iter_mut().enumerate() {
            let j = 2 * i;
            *pair = [0, 1].map(|c| code(128.0 + 224.0 * (a[c][j] + a[c][j + 1] + b[c][j] + b[c][j + 1]) / 4.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_pairs_leave_every_plane_untouched() {
        let src = [[255u8; 4]; 18];
        for (top, bottom, luma, chroma) in [(17, 17, 17, 17), (18, 16, 18, 18), (18, 18, 17, 18), (18, 18, 18, 16)] {
            let mut a = [[7]; 18];
            let mut b = a;
            let mut uv = a;
            let result = rgba8_pair([&src[..top], &src[..bottom]], [&mut a[..luma], &mut b[..luma]], &mut uv[..chroma], |_| [0]);
            assert!(result.is_err());
            assert_eq!([a, b, uv], [[[7]; 18]; 3]);
        }
    }
}
