//! Hardware-only packing at the final opaque composition boundary.
mod byte;

pub(crate) use byte::ByteSurface;
use effectcraft_raster::Image;
use effectcraft_raster::yuv::surface::{Colour, Format, Plane, Surface};

/// Even output and exact geometry only. In particular do not reinterpret a
/// padded codec frame as an already cropped or scaled source.
pub(super) fn pack(img: &Image, bg: [f32; 3], format: Format, w: u32, h: u32) -> Option<Vec<u8>> {
    if (img.width, img.height) != (w, h) || w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
        return None;
    }
    let stride = (w as usize).checked_mul(if format == Format::P010Le { 2 } else { 1 })?;
    let y_len = stride.checked_mul(h as usize)?;
    let len = y_len.checked_add(y_len / 2)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).ok()?;
    bytes.resize(len, 0);
    let (y, uv) = bytes.split_at_mut(y_len);
    let mut surface = Surface {
        format, colour: Colour::BT709_LIMITED, width: w, height: h,
        y: Plane { bytes: y, stride }, uv: Plane { bytes: uv, stride },
    };
    surface.write_over(img, bg).ok()?;
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_input_preserves_sub_byte_detail_and_refuses_implicit_padding() {
        let mut image = Image::filled(2, 2, [0.5, 0.5, 0.5, 1.0]);
        image.data[1] = [0.501, 0.501, 0.501, 1.0];
        let bg = [0.; 3];
        let p = pack(&image, bg, Format::P010Le, 2, 2).unwrap();
        let code = |n: usize| u16::from_le_bytes([p[n * 2], p[n * 2 + 1]]);
        assert!(code(1) > code(0));
        assert!((0..6).all(|n| code(n) & 63 == 0));
        assert_eq!(code(4), code(5));
        let n = pack(&image, bg, Format::Nv12 { dither: false }, 2, 2).unwrap();
        assert_eq!(n[0], n[1]);
        assert_eq!(p.len(), n.len() * 2);
        assert!(pack(&image, bg, Format::P010Le, 4, 2).is_none());
    }
}
