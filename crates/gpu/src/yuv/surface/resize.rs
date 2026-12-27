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
    let packing = Packing { target: Target::StagedSurface, pipeline, resize: Some(resize) };
    let pending = start_for(&mut Enc::new(g), pipe, size, BG, conversion(format), packing, |_| Some(src)).unwrap();
    let n = pending.layout.surface_bytes().unwrap() as usize;
    let lease = pending.lease(format).unwrap();
    assert_eq!(lease.bytes().len(), n);
    lease.bytes().to_vec()
}

fn codes(bytes: &[u8], format: Format) -> Vec<u16> {
    if format != Format::P010Le {
        return bytes.iter().copied().map(u16::from).collect();
    }
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| {
            let word = u16::from_le_bytes([b[0], b[1]]);
            assert_eq!(word & 63, 0, "dirty P010 padding");
            word >> 6
        })
        .collect()
}

#[test]
fn two_pinned_leases_leave_room_for_resized_copies_without_chroma_padding() {
    let Some(gpu) = crate::tests::gpu() else { return };
    let g = gpu.context();
    let pipe = YuvPipe::new(&g.device).unwrap();
    for (w, format) in [(68, Format::Nv12 { dither: true }), (66, Format::P010Le)] {
        let size = (2 * w, 36);
        let resize = SurfaceResize { size: (w, 18), quality: ResizeQuality::High };
        let src = g.upload_image(&noise(size.0, size.1, w)).unwrap();
        let pipeline = pipe.surface_pipeline(&g.device, Some(resize)).unwrap();
        let submit = |target| {
            let packing = Packing { target, pipeline, resize: Some(resize) };
            start_for(&mut Enc::new(g), &pipe, size, BG, conversion(format), packing, |_| Some(src.clone()))
        };
        let held = submit(Target::StagedSurface).unwrap().lease(format).unwrap();
        let next = submit(Target::StagedSurface).unwrap().lease(format).unwrap();
        assert!(submit(Target::StagedSurface).is_none());
        let before = *pipe.traffic.lock().unwrap();
        let pending = submit(Target::TemporarySurface { staged: true }).unwrap();
        assert!(pending.layout.size() > pending.layout.surface_bytes().unwrap());
        let bytes = pending.copy_surface().unwrap();
        assert_eq!(bytes, held.bytes());
        assert_eq!(bytes, next.bytes());
        let after = *pipe.traffic.lock().unwrap();
        assert_eq!(after.leased_bytes, before.leased_bytes);
        let active = bytes.len() as u64;
        assert_eq!(after.map_bytes - before.map_bytes, active);
        assert_eq!(after.staging_reads - before.staging_reads, active);
        assert_eq!(after.staging_writes - before.staging_writes, active);
        assert_eq!(after.copied_surface_frames - before.copied_surface_frames, 1);
        assert_eq!(after.copied_surface_bytes - before.copied_surface_bytes, active);
        assert_eq!(after.surface, before.surface);
        assert_eq!(after.temporary_surface.copy_bytes() - before.temporary_surface.copy_bytes(), 4 * u128::from(active));
        assert_eq!(after.host_writes - before.host_writes, active);
        assert_eq!(after.host_reads - before.host_reads, active);
    }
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
fn half_scale_bicubic_keeps_every_shared_tap_and_rejects_near_half_shortcuts() {
    let Some(gpu) = crate::tests::gpu() else { return };
    let g = gpu.context();
    let format = Format::P010Le;
    let resize = SurfaceResize { size: (36, 36), quality: ResizeQuality::High };
    // Place one green impulse per 12x12 tile. For the inner output cell,
    // each tile challenges a different position in the shared 6x6 footprint.
    // The last two cases have just one exact half-scale axis.
    for (w, h) in [(72, 72), (71, 72), (72, 71)] {
        let mut img = Image::filled(w, h, [0.125, 0.125, 0.125, 1.0]);
        for j in 0..6 {
            for i in 0..6 {
                img.set(12 * i + 3 + i, 12 * j + 3 + j, [0.0, 1.0, 0.125, 1.0]);
            }
        }
        let expected = codes(&reference(&img.resize_bicubic(36, 36), format), format);
        let actual = codes(&packed(g, &img, format, resize), format);
        assert_eq!(actual.len(), expected.len());
        let exact = (w, h) == (72, 72);
        let tolerance = u16::from(!g.software || !exact);
        for (n, (&a, &b)) in actual.iter().zip(&expected).enumerate() {
            assert!(a.abs_diff(b) <= tolerance, "{w}x{h} sample {n} got {a}, expected {b}");
        }
        if exact {
            // Even the weakest corner coefficient must survive quantization.
            let flat = expected[5 * 36 + 5];
            for j in 0..6 {
                for i in 0..6 {
                    let origin: usize = (6 * j + 2) * 36 + 6 * i + 2;
                    assert!([0, 1, 36, 37].iter().any(|&k| actual[origin + k] != flat), "missing tap {i},{j}");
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
fn planar_resize_preserves_odd_chroma_and_maps_only_the_output() {
    use crate::yuv::tests::{assert_main10, assert_parity, ways};

    let Some(gpu) = crate::tests::gpu() else { return };
    let g = gpu.context();
    let pipe = YuvPipe::new(&g.device).unwrap();
    // Odd output and dyadic sampling exercise the last partial chroma
    // cell without introducing CPU vs GPU centre-coordinate differences.
    let (w, h) = (67, 19);
    let size = (2 * w, 2 * h);
    let mut img = noise(size.0, size.1, 41);
    for pixel in &mut img.data {
        if !pixel.iter().all(|v| v.is_finite()) {
            *pixel = [0.0; 4];
        }
    }
    let src = g.upload_image(&img).unwrap();
    for quality in [ResizeQuality::Low, ResizeQuality::High] {
        let scaled = match quality {
            ResizeQuality::Low => effectcraft_raster::warp::resample(&img, w, h),
            ResizeQuality::High => img.resize_bicubic(w, h),
        };
        let resize = SurfaceResize { size: (w, h), quality };
        let pipeline = pipe.packing_pipeline(&g.device, Some(resize), false).unwrap();
        for mode in ways().map(Conversion::Rgb8).chain([Conversion::Main10]) {
            let before = *pipe.traffic.lock().unwrap();
            let packing = Packing { target: Target::Staged, pipeline, resize: Some(resize) };
            let pending = start_for(&mut Enc::new(g), &pipe, size, BG, mode, packing, |_| Some(src.clone())).unwrap();
            let span = pending.layout.size();
            let got = pending.finish().unwrap();
            let after = *pipe.traffic.lock().unwrap();
            assert_eq!(after.map_bytes - before.map_bytes, span);
            assert_eq!(after.resized_planar.map_bytes - before.resized_planar.map_bytes, span);
            assert_eq!(after.resized_planar.copy_bytes(), after.copy_bytes());
            assert_eq!(after.resized_planar.bytes_per_pixel(), after.bytes_per_pixel());
            assert_eq!(after.planar, before.planar);
            assert_eq!(after.staging_writes - before.staging_writes, span);
            assert!(span < u64::from(size.0 * size.1) * 16);
            assert!(got.fits(w, h));
            match mode {
                Conversion::Main10 => assert_main10(gpu, &got, &scaled, BG),
                Conversion::Rgb8(to) => assert_parity(gpu, &got, &to.over(&scaled, BG), 0.001, "resized planar 4:2:0"),
            }
        }
    }
}

#[test]
fn half_scale_repack_matches_fresh_planes_and_surfaces_across_a_clipped_tile() {
    use crate::tests::{Pattern, Scene, gpu, v3};
    use effectcraft_keyframe::Keyframe;
    use effectcraft_project::BitDepth;
    use effectcraft_render::{Backend, LayerCache, RenderOpts};

    let Some(gpu) = gpu() else { return };
    let mut ctx = gpu.ctx.without_kernel("pointwise");
    ctx.damage = Some(Default::default());
    let tiled = crate::Gpu::from_context(ctx);
    let g = tiled.context();
    let mut s = Scene::new(BitDepth::Bpc32);
    let size = (520, 196);
    s.comp.width = size.0;
    s.comp.height = size.1;
    *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
    let base = s.solid([0.13, 0.4, 0.7], size.0, size.1);
    s.push(base);
    let mut mark = s.solid([0.9, 0.1, 0.3], 5, 5);
    let moved = Tick::from_seconds_f64(0.5);
    mark.props.prop_mut("transform/position").unwrap().keys = vec![Keyframe::new(Tick::ZERO, v3(454.5, 179.5)), Keyframe::new(moved, v3(518.5, 194.5))];
    s.push(mark);
    let cache = LayerCache::new(8 << 20);
    let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, motion_blur: false, ..Default::default() });
    r.cache = Some(&cache);
    r.gpu_export = true;
    let pipe = g.yuv_pipe().unwrap();
    for quality in [ResizeQuality::Low, ResizeQuality::High] {
        let resize = SurfaceResize { size: (260, 98), quality };
        for semi in [false, true] {
            let pipeline = pipe.packing_pipeline(&g.device, Some(resize), semi).unwrap();
            for format in [Format::Nv12 { dither: true }, Format::P010Le] {
                let pack = |time| {
                    let target = if semi { Target::StagedSurface } else { Target::Staged };
                    let packing = Packing { target, pipeline, resize: Some(resize) };
                    let pending =
                        start_for(&mut Enc::new(g), pipe, size, BG, conversion(format), packing, |e| crate::walk::render(e, &r, s.cid, time)).unwrap();
                    pending.finish_with(|view, _| Ok(view.to_vec())).unwrap()
                };
                g.clear_uploads();
                let first = pack(Tick::ZERO);
                let before = g.packed_movie_traffic();
                let patched = pack(moved);
                let after = g.packed_movie_traffic();
                assert!(patched != first);
                let writes = after.storage_writes - before.storage_writes;
                let staged = after.staging_writes - before.staging_writes;
                assert!(writes > 0 && writes <= staged && staged < patched.len() as u64);
                let taps = if quality == ResizeQuality::High { 16 } else { 4 };
                let active = writes - (after.padding - before.padding);
                let pixels = active * 2 / if format == Format::P010Le { 6 } else { 3 };
                assert_eq!(after.texture_reads - before.texture_reads, pixels * taps * 16);
                assert!(pack(moved) == patched);
                assert_eq!(after.submissions, g.packed_movie_traffic().submissions);
                g.clear_uploads();
                assert!(pack(moved) == patched, "{quality:?} {format:?} semiplanar={semi}");
            }
        }
    }
}
