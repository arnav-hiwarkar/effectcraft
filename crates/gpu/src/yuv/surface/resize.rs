//! Compare the actual semiplanar shader with the two independent CPU passes.
use super::*;
use crate::yuv::{start_for, tests::noise};
use effectcraft_raster::Image;
use effectcraft_raster::yuv::surface::{Colour, Plane, Surface};

const BG: [f32; 3] = [0.13, 0.61, 0.27];

fn reference(img: &Image, format: Format) -> Vec<u8> {
    let stride = img.width as usize * if format == Format::P010Le { 2 } else { 1 };
    let len = stride * img.height as usize;
    let mut bytes = vec![0; len + len / 2];
    let (y, uv) = bytes.split_at_mut(len);
    Surface { format, colour: Colour::BT709_LIMITED, width: img.width, height: img.height, y: Plane { bytes: y, stride }, uv: Plane { bytes: uv, stride } }
        .write_over(img, BG)
        .unwrap();
    bytes
}

// Use a staging copy so the test runs even without MAPPABLE_PRIMARY_BUFFERS.
// The same pipeline and dispatch write the wire format on all adapters.
fn packed(g: &crate::GpuContext, img: &Image, format: Format, resize: SurfaceResize) -> Vec<u8> {
    let size = (img.width, img.height);
    assert!(resize.supported(size));
    let pipe = g.yuv_pipe().unwrap();
    let src = g.upload_image(img).unwrap();
    let pipeline = pipe.surface_pipeline(&g.device, Some(resize)).unwrap();
    let packing = Packing { target: Target::Staged, pipeline, resize: Some(resize) };
    let pending = start_for(&mut Enc::new(g), pipe, size, BG, conversion(format), packing, |_| Some(src)).unwrap();
    let n = pending.layout.surface_bytes().unwrap() as usize;
    g.read_queued(pending.map, |view| Ok(view[..n].to_vec())).unwrap()
}

fn codes(bytes: &[u8], format: Format) -> Vec<u16> {
    if format != Format::P010Le {
        return bytes.iter().copied().map(u16::from).collect();
    }
    bytes
        .chunks_exact(2)
        .map(|b| {
            let word = u16::from_le_bytes([b[0], b[1]]);
            assert_eq!(word & 63, 0, "dirty P010 padding");
            word >> 6
        })
        .collect()
}

#[test]
fn fused_resize_matches_cpu_filters_then_surface_over() {
    let Some(gpu) = crate::tests::gpu() else { return };
    let g = gpu.context();
    for (sw, sh, w, h) in [(136, 36, 68, 18), (34, 9, 68, 18), (93, 27, 68, 18), (99, 19, 66, 18)] {
        let mut img = noise(sw, sh, sw);
        for (i, p) in img.data.iter_mut().enumerate() {
            if !p.iter().all(|v| v.is_finite()) || i % 11 == 0 {
                *p = [0.0; 4];
            }
        }
        for quality in [ResizeQuality::Low, ResizeQuality::High] {
            let resize = SurfaceResize { size: (w, h), quality };
            let scaled = match quality {
                ResizeQuality::Low => effectcraft_raster::warp::resample(&img, w, h),
                ResizeQuality::High => img.resize_bicubic(w, h),
            };
            for format in [Format::Nv12 { dither: false }, Format::Nv12 { dither: true }, Format::P010Le] {
                if !w.is_multiple_of(4) && format != Format::P010Le {
                    continue;
                }
                let got = codes(&packed(g, &img, format, resize), format);
                let want = codes(&reference(&scaled, format), format);
                assert_eq!(got.len(), want.len());
                let dyadic = sw == w * 2 || sw * 2 == w;
                let tolerance = u16::from(!g.software || !dyadic);
                for (i, (a, b)) in got.iter().zip(&want).enumerate() {
                    assert!(a.abs_diff(*b) <= tolerance, "{sw}x{sh} {resize:?} {format:?} sample {i} got {a}, expected {b}");
                }
            }
        }
    }
}

#[test]
fn fused_resize_preserves_deep_ramp_across_uhd_row() {
    let Some(gpu) = crate::tests::gpu() else { return };
    let mut img = Image::new(3840, 8);
    for (i, p) in img.data.iter_mut().enumerate() {
        let t = (i % 3840) as f32 / 3839.0;
        *p = [t, t, t, 1.0];
    }
    let format = Format::P010Le;
    let mut narrowed = img.clone();
    for p in &mut narrowed.data {
        let q = (p[0] * 255.0).round() / 255.0;
        *p = [q, q, q, 1.0];
    }
    let detail = |row: &[u16]| row.windows(2).filter(|v| v[0] < v[1]).count();
    let middle = |bytes: Vec<u8>| codes(&bytes, format)[1920..3840].to_vec();
    for quality in [ResizeQuality::Low, ResizeQuality::High] {
        let resize = SurfaceResize { size: (1920, 4), quality };
        let scaled = match quality {
            ResizeQuality::Low => effectcraft_raster::warp::resample(&img, 1920, 4),
            ResizeQuality::High => img.resize_bicubic(1920, 4),
        };
        let want = middle(reference(&scaled, format));
        let got = middle(packed(gpu.context(), &img, format, resize));
        let control = middle(packed(gpu.context(), &narrowed, format, resize));
        assert!(got.windows(2).all(|v| v[0] <= v[1]));
        assert!(got.iter().zip(&want).all(|(a, b)| a.abs_diff(*b) <= 1));
        assert_eq!(detail(&got), detail(&want));
        assert!(detail(&got) > detail(&control), "byte-derived control did not expose banding");
    }
}

#[test]
fn fused_resize_declines_padded_source_before_submitting() {
    let Some(gpu) = crate::tests::gpu() else { return };
    let g = gpu.context();
    let pipe = g.yuv_pipe().unwrap();
    let resize = Some(SurfaceResize { size: (8, 4), quality: ResizeQuality::High });
    let pipeline = pipe.surface_pipeline(&g.device, resize).unwrap();
    let packing = Packing { target: Target::Staged, pipeline, resize };
    let mut src = g.upload_image(&noise(18, 8, 91)).unwrap();
    src.width = 16;
    let before = g.packed_movie_traffic();
    let pending = start_for(&mut Enc::new(g), pipe, (16, 8), BG, conversion(Format::P010Le), packing, |_| Some(src));
    assert!(pending.is_none());
    assert_eq!(before.submissions, g.packed_movie_traffic().submissions);
}
