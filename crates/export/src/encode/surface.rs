//! Hardware-only packing at the final opaque composition boundary.
mod byte;

pub(crate) use byte::ByteSurface;
use super::{Input, Pixels};
use effectcraft_project::render_queue::OutputModule;
use effectcraft_raster::Image;
use effectcraft_raster::yuv::surface::{Colour, Format, Plane, Surface, WriteError};

pub(super) fn pack(img: &Image, bg: [f32; 3], format: Format, w: u32, h: u32) -> Option<Vec<u8>> {
    pack_with(img, format, w, h, |dst| dst.write_over(img, bg))
}

impl Input {
    /// Pack an in-bounds crop after field weaving, before allocating a cropped
    /// float image. Padding and codec rounding still go through the usual fit.
    pub(crate) fn pack_surface_crop(self, img: &Image, bg: [f32; 3], om: &OutputModule, scale: f64, (w, h): (u32, u32)) -> Option<Pixels> {
        if om.resize.enabled || !om.crop.enabled {
            return None;
        }
        let (top, left, bottom, right) = om.crop.edges(img.width, img.height, scale);
        if [top, left, bottom, right].iter().any(|&v| v < 0)
            || (w, h) == (img.width, img.height)
            || img.width.checked_sub(left as u32)?.checked_sub(right as u32)? != w
            || img.height.checked_sub(top as u32)?.checked_sub(bottom as u32)? != h
        {
            return None;
        }
        let origin = (left as u32, top as u32);
        match self {
            Self::Surface { format, .. } => {
                let bytes = allocate(format, w, h, |dst| dst.write_over_window(img, bg, origin))?;
                Some(Pixels::Surface(format, bytes))
            }
            Self::ByteSurface(layout) => {
                let bytes = allocate(layout.format(), w, h, |dst| dst.write_over_rgb8_window(img, bg, origin))?;
                Some(Pixels::ByteSurface(layout, bytes))
            }
            _ => None,
        }
    }
}

impl ByteSurface {
    fn format(self) -> Format {
        match self {
            Self::Nv12 => Format::Nv12 { dither: false },
            Self::P010Le => Format::P010Le,
        }
    }

    pub(super) fn pack_over(self, img: &Image, bg: [f32; 3], w: u32, h: u32) -> Option<Vec<u8>> {
        pack_with(img, self.format(), w, h, |dst| dst.write_over_rgb8(img, bg))
    }
}

/// Even output and exact geometry only. In particular do not reinterpret a
/// padded codec frame as an already cropped or scaled source.
fn pack_with(img: &Image, format: Format, w: u32, h: u32, write: impl FnOnce(&mut Surface<'_>) -> Result<(), WriteError>) -> Option<Vec<u8>> {
    if (img.width, img.height) != (w, h) {
        return None;
    }
    allocate(format, w, h, write)
}

fn allocate(format: Format, w: u32, h: u32, write: impl FnOnce(&mut Surface<'_>) -> Result<(), WriteError>) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) {
        return None;
    }
    let stride = (w as usize).checked_mul(if format == Format::P010Le { 2 } else { 1 })?;
    let y_len = stride.checked_mul(h as usize)?;
    let len = y_len.checked_add(y_len / 2)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len).ok()?;
    bytes.resize(len, 0);
    let (y, uv) = bytes.split_at_mut(y_len);
    let mut surface = Surface { format, colour: Colour::BT709_LIMITED, width: w, height: h, y: Plane { bytes: y, stride }, uv: Plane { bytes: uv, stride } };
    write(&mut surface).ok()?;
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_crop_origins_restart_chroma_and_dither_at_the_first_visible_sample() {
        use effectcraft_project::render_queue::OutputFormat;

        let mut om = OutputModule::for_format(OutputFormat::Hevc);
        om.crop.enabled = true;
        om.crop.left = 3;
        om.crop.top = 1;
        om.crop.right = 2;
        om.crop.bottom = 2;
        let mut image = Image::new(135, 9);
        for (i, px) in image.data.iter_mut().enumerate() {
            let a = ((i * 193) % 1024) as f32 / 1023.0;
            *px = [a * 0.75, a * 0.3, a * 1.1, a];
        }
        image.set(3, 1, [0.0001, 0.0, 0.0, 0.0002]);
        image.set(132, 6, [0.7, f32::NAN, -0.1, 0.93]);
        image.set(131, 6, [0.1, 0.9, 0.4, f32::NAN]);
        let cropped = crate::pipeline::crop(&image, 1, 3, 2, 2);
        let bg = [0.71, 0.09, 0.31];
        for layout in [ByteSurface::Nv12, ByteSurface::P010Le] {
            let input = Input::ByteSurface(layout);
            let actual = input.pack_surface_crop(&image, bg, &om, 1.0, (130, 6)).unwrap();
            let Pixels::ByteSurface(kind, bytes) = actual else { panic!("lost byte source on retry") };
            assert_eq!(kind, layout);
            assert_eq!(bytes, layout.pack(&cropped.to_rgba8_over(bg), 130, 6).unwrap());
            if layout == ByteSurface::P010Le {
                assert_ne!(bytes, pack(&cropped, bg, Format::P010Le, 130, 6).unwrap());
            }
        }
        for format in [Format::P010Le, Format::Nv12 { dither: true }] {
            let input = Input::Surface { format, lease: false };
            let actual = input.pack_surface_crop(&image, bg, &om, 1.0, (130, 6)).unwrap();
            let Pixels::Surface(layout, bytes) = actual else { panic!("lost surface negotiation") };
            assert_eq!(layout, format);
            assert_eq!(bytes, pack(&cropped, bg, format, 130, 6).unwrap());
            assert!(input.pack_surface_crop(&image, bg, &om, 1.0, (132, 6)).is_none());
            om.resize.enabled = true;
            assert!(input.pack_surface_crop(&image, bg, &om, 1.0, (130, 6)).is_none());
            om.resize.enabled = false;
            om.crop.left = -1;
            assert!(input.pack_surface_crop(&image, bg, &om, 1.0, (134, 6)).is_none());
            om.crop.left = 3;
        }
    }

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
