//! Project Settings ▸ HDR on the finished canvas without the CPU round trip
//! (`EFFECTCRAFT_GPU_HDR_OUTPUT`), against `effectcraft_render::color::output_hdr`.

use effectcraft_color::Conversion;
use effectcraft_project::HdrMode;
use effectcraft_render::RenderOpts;

use super::*;

const SPACES: [ColorSpace; 4] = [ColorSpace::Srgb, ColorSpace::DisplayP3, ColorSpace::Rec2020, ColorSpace::AcesCg];

/// A device with the trial forced on or off, counting canvas fallbacks.
fn device(g: &Gpu, resident: bool) -> Gpu {
    let mut ctx = g.ctx.without_kernel("grade_chain");
    ctx.hdr_output = resident;
    ctx.placement = crate::placement::Placement::from_flags(Some(std::ffi::OsStr::new("1")), None);
    Gpu::from_context(ctx)
}

#[test]
fn resident_hdr_output_matches_the_cpu_without_a_canvas_round_trip() {
    let Some(g) = gpu() else { return };
    let (on, off) = (device(g, true), device(g, false));
    for depth in [BitDepth::Bpc8, BitDepth::Bpc16, BitDepth::Bpc32] {
        for mode in [HdrMode::Compand, HdrMode::ToneMap] {
            for (space, out, linearize) in
                [(ColorSpace::Srgb, None, false), (ColorSpace::Srgb, Some(ColorSpace::Rec709), true), (ColorSpace::AcesCg, Some(ColorSpace::DisplayP3), true)]
            {
                let mut s = blend_scene(depth, BlendMode::Normal);
                let mut bright = s.solid([3.0, 1.5, 0.5], 30, 20);
                bright.blend_mode = BlendMode::Add;
                s.push(bright);
                s.p.settings.working_space = Some(space);
                s.p.settings.output_space = out;
                s.p.settings.linearize = linearize;
                s.p.settings.hdr = mode;
                let label = format!("{depth:?} {mode:?} {space:?} to {out:?}, linear {linearize}");
                let render = |g: &Gpu| {
                    let r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() }).with_accel(Some(g));
                    let (t0, p0) = (g.ctx.transfer_stats(), g.ctx.placement_stats().unwrap());
                    let img = g.render(&r, s.cid, Tick::ZERO).expect("the GPU renders the frame");
                    let (t1, p1) = (g.ctx.transfer_stats(), g.ctx.placement_stats().unwrap());
                    (img, t1.readbacks - t0.readbacks, t1.readback_bytes - t0.readback_bytes, p1.canvas_hdr - p0.canvas_hdr)
                };
                let (image, reads, bytes, fallbacks) = render(&on);
                let (_, old_reads, old_bytes, old_fallbacks) = render(&off);
                assert_eq!((fallbacks, old_fallbacks), (0, 1), "{label}");
                // The caller's own download is all that is left.
                assert_eq!((reads, old_reads), (1, 2), "{label}");
                assert_eq!(old_bytes, 2 * bytes, "{label}");
                let cpu = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Cpu, ..opts() }).comp_frame_cpu(s.cid, Tick::ZERO);
                let mut d = diff(&cpu, &image, tolerance(depth));
                d.quantized = depth != BitDepth::Bpc32;
                check(&label, Some(d), 0.0);
            }
        }
    }
}

/// The planes an encoder takes, against those of the CPU's HDR step: with the step resident,
/// nothing but the packed planes comes back from the device and no float canvas goes up again.
#[test]
fn resident_hdr_output_exports_planes_without_float_readback() {
    use effectcraft_raster::yuv::{Codes420, Frame420, Yuv420};
    use effectcraft_render::Accelerator;
    let Some(g) = gpu() else { return };
    let (on, off) = (device(g, true), device(g, false));
    let mut s = blend_scene(BitDepth::Bpc32, BlendMode::Normal);
    let mut bright = s.solid([3.0, 1.5, 0.5], 30, 20);
    bright.blend_mode = BlendMode::Add;
    s.push(bright);
    s.p.settings.working_space = Some(ColorSpace::Srgb);
    s.p.settings.linearize = true;
    s.p.settings.hdr = HdrMode::ToneMap;
    let samples = |f: &Frame420| -> Vec<u16> {
        match f {
            Frame420::Bits8(p) => [&p.y, &p.u, &p.v].into_iter().flatten().map(|&v| v.into()).collect(),
            Frame420::Bits10(p) => [&p.y, &p.u, &p.v].into_iter().flatten().copied().collect(),
        }
    };
    for codes in [Codes420::Eight, Codes420::Ten] {
        let planes = |g: &Gpu| {
            let r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() }).with_accel(Some(g));
            let before = g.ctx.transfer_stats();
            let frame = g.comp_frame_yuv420(&r, s.cid, Tick::ZERO, [0.1; 3], Yuv420 { codes, dither: false }).and_then(|p| p.finish()).expect("planes");
            let after = g.ctx.transfer_stats();
            (samples(&frame), after.readbacks - before.readbacks, after.float_payload - before.float_payload, after.upload_bytes - before.upload_bytes)
        };
        let (got, reads, floats, up) = planes(&on);
        let (want, old_reads, old_floats, old_up) = planes(&off);
        assert_eq!((reads, old_reads), (1, 2), "{codes:?}");
        assert!(floats == 0 && old_floats > 0, "{codes:?}: {floats} {old_floats}");
        assert!(up < old_up, "{codes:?}: {up} {old_up}");
        eprintln!("HDR planes {codes:?}: float readback {old_floats} to {floats} bytes, uploads {old_up} to {up}");
        // One 8-bit step of a colour is four ten-bit codes (`Accelerator::comp_frame_yuv420`).
        let step = if codes == Codes420::Ten { 4 } else { 1 };
        assert_eq!(got.len(), want.len());
        assert!(got.iter().zip(&want).all(|(a, b)| a.abs_diff(*b) <= step), "{codes:?}");
    }
}

/// Every channel level from below black to far over range, at several coverages, through the
/// step alone: no scene arithmetic to hide behind.
#[test]
fn hdr_kernel_follows_the_cpu_curves_over_range() {
    let Some(g) = gpu() else { return };
    let (w, h) = (512u32, 64u32);
    let mut src = Image::new(w, h);
    for (i, p) in src.data.iter_mut().enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        let v = (x as f32 / (w - 1) as f32).powi(3) * 64.0 - 0.05;
        let a = [1.0, 0.5, 1.0 / 255.0, 0.0][(y % 4) as usize];
        let hue = (y / 4) as f32 / 15.0;
        *p = [v * a, v * hue * a, (0.8 - v * hue * 0.1) * a, a];
    }
    let mut worst = 0.0f32;
    for mode in [HdrMode::Compand, HdrMode::ToneMap] {
        for from in SPACES {
            for to in SPACES {
                for linear in [false, true] {
                    let (lin, enc) = (Conversion::new(from, linear, to, true), Conversion::delinearize(to));
                    let mut want = src.clone();
                    effectcraft_render::color::output_hdr(&mut want, lin, mode, enc);
                    let mut e = crate::context::Enc::new(&g.ctx);
                    let img = e.g.upload_image(&src).unwrap();
                    let out = crate::ops::output_hdr(&mut e, &img, lin, mode, enc).expect("the conversions meet in linear light");
                    let got = e.download(&out).unwrap();
                    // Half a 12-bit code, relative above 1.
                    let d = diff(&want, &got, 0.5 / 4095.0);
                    assert_eq!(d.over, 0, "{mode:?} {from:?} to {to:?}, linear {linear}: max {} at {:?}", d.max, d.worst);
                    worst = worst.max(d.max);
                }
            }
        }
    }
    eprintln!("HDR kernel worst difference {worst:e}");
}

#[test]
fn hdr_output_declines_conversions_that_do_not_meet_in_linear_light() {
    let Some(g) = gpu() else { return };
    let mut e = crate::context::Enc::new(&g.ctx);
    let img = e.zeros(4, 4);
    let encoded = Conversion::new(ColorSpace::Srgb, true, ColorSpace::Rec2020, false);
    let out = Conversion::delinearize(ColorSpace::Rec2020);
    assert!(crate::ops::output_hdr(&mut e, &img, encoded, HdrMode::ToneMap, out).is_none());
    assert!(crate::ops::output_hdr(&mut e, &img, None, HdrMode::ToneMap, Conversion::linearize(ColorSpace::Srgb)).is_none());
}
