//! Hardware-only packing at the final opaque composition boundary.
mod byte;

pub(crate) use byte::ByteSurface;
use effectcraft_raster::Image;
use effectcraft_raster::yuv::surface::{Colour, Format, Plane, Surface, WriteError};

pub(super) fn pack(img: &Image, bg: [f32; 3], format: Format, w: u32, h: u32) -> Option<Vec<u8>> {
    pack_with(img, format, w, h, |dst| dst.write_over(img, bg))
}

impl ByteSurface {
    pub(super) fn pack_over(self, img: &Image, bg: [f32; 3], w: u32, h: u32) -> Option<Vec<u8>> {
        let format = match self {
            Self::Nv12 => Format::Nv12 { dither: false },
            Self::P010Le => Format::P010Le,
        };
        pack_with(img, format, w, h, |dst| dst.write_over_rgb8(img, bg))
    }
}

/// Even output and exact geometry only. In particular do not reinterpret a
/// padded codec frame as an already cropped or scaled source.
fn pack_with(img: &Image, format: Format, w: u32, h: u32, write: impl FnOnce(&mut Surface<'_>) -> Result<(), WriteError>) -> Option<Vec<u8>> {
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
    write(&mut surface).ok()?;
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

    #[test]
    fn same_p010_layout_keeps_deep_ramp_distinct_from_byte_render_on_float_retry() {
        use effectcraft_project::render_queue::{AlphaMode, Channels};

        let bg = [0.2, 0.5, 0.75];
        let mut img = Image::new(1024, 4);
        for (i, p) in img.data.iter_mut().enumerate() {
            let v = (i % 1024) as f32 / 1023.0;
            *p = match i / 1024 {
                0 => [v, v, v, 1.0],
                1 => [v, 0.0, 1.0 - v, 1.0],
                2 => [0.25 * v, 0.0, 0.25, 0.25],
                _ if i % 2 == 0 => [f32::NAN, -0.2, 1.2, 0.5],
                _ => [0.0, 0.0, 0.0, f32::NAN],
            };
        }
        let rgba = img.to_rgba8_over(bg);
        for layout in [ByteSurface::Nv12, ByteSurface::P010Le] {
            let retry = layout.pack_over(&img, bg, img.width, img.height).unwrap();
            assert_eq!(retry, layout.pack(&rgba, img.width, img.height).unwrap());
        }
        let deep = pack(&img, bg, Format::P010Le, img.width, img.height).unwrap();
        let source = crate::deep::Source { img: &img, channels: Channels::Rgb, mode: AlphaMode::Straight, bg };
        let mut y = vec![0; img.data.len()];
        let mut u = vec![0; img.data.len() / 4];
        let mut v = vec![0; img.data.len() / 4];
        source.pack::<2, 2>(img.width as usize, &mut y, &mut u, &mut v);
        let expected: Vec<_> = y.into_iter().chain(u.into_iter().zip(v).flat_map(|(u, v)| [u, v])).flat_map(|n| (n << 6).to_le_bytes()).collect();
        assert_eq!(deep, expected);
        let steps = |bytes: &[u8]| bytes[..2 * img.width as usize].as_chunks::<2>().0.windows(2).filter(|pair| pair[0] != pair[1]).count();
        let byte = ByteSurface::P010Le.pack_over(&img, bg, img.width, img.height).unwrap();
        assert!(steps(&deep) > steps(&byte));
    }
}
