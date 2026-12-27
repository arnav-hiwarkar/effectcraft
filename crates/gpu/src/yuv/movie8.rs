//! Byte movie inputs share the movie buffer budget and map lifetime with I420.
//! Compile their entry point separately so a decline leaves planar export usable.

use effectcraft_project::ItemId;
use effectcraft_project::render_queue::AlphaMode;
use effectcraft_raster::yuv::Yuv420;
use effectcraft_render::{MovieBytes, MoviePack, Renderer};
use effectcraft_time::Tick;

use super::{Conversion, Layout, MovieKernel, Pending, Target, YuvPipe, parameters, submit};
use crate::context::{Enc, init_resource};
use crate::walk;

impl YuvPipe {
    fn byte_kernel(&self, device: &wgpu::Device, (w, h): (u32, u32), to: MoviePack, dither: bool) -> Option<MovieKernel<'_>> {
        let limits = device.limits();
        let layout = Layout::new(w, h, Yuv420::default(), &limits)?.movie();
        let pixels = u64::from(w) * u64::from(h);
        let cells = u64::from(w.div_ceil(2)) * u64::from(h.div_ceil(2));
        let alpha = matches!(to, MoviePack::Vp9Alpha(_));
        let (size, active, loads) = if alpha { (layout.size() + layout.planes().0, 2 * (pixels + cells), 4 * cells) } else { (4 * pixels, 4 * pixels, pixels) };
        if size > limits.max_storage_buffer_binding_size || size > limits.max_buffer_size || size / 4 > u64::from(u32::MAX) {
            return None;
        }
        let (bg, mode) = match to {
            MoviePack::Over(bg) if bg.into_iter().all(f32::is_finite) => (bg, 0),
            MoviePack::Over(_) => return None,
            MoviePack::Rgba(AlphaMode::Straight) | MoviePack::Vp9Alpha(AlphaMode::Straight) => ([0.0; 3], 32),
            MoviePack::Rgba(AlphaMode::Premultiplied) | MoviePack::Vp9Alpha(AlphaMode::Premultiplied) => ([0.0; 3], 64),
            MoviePack::Matte => ([0.0; 3], 128),
        };
        let mut params = parameters(layout, bg, Conversion::Rgb8(Yuv420 { dither, ..Default::default() }));
        // Low byte of the little-endian flags word, shared with yuv.wgsl.
        params[12] |= mode | (u8::from(alpha) << 4);
        let pipe = self
            .movie8
            .get_or_init(|| {
                init_resource(device, "movie8", || {
                    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                        label: Some("movie8"),
                        source: wgpu::ShaderSource::Wgsl(
                            concat!(
                                include_str!("../shaders/yuv.wgsl"),
                                "\nfn canvas_pixel(pos: vec2<u32>) -> vec4<f32> { return textureLoad(frame, pos, 0); }\n",
                                include_str!("../shaders/movie8.wgsl")
                            )
                            .into(),
                        ),
                    });
                    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some("movie8"),
                        bind_group_layouts: &[Some(&self.bgl)],
                        immediate_size: 0,
                    });
                    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                        label: Some("movie8"),
                        layout: Some(&layout),
                        module: &module,
                        entry_point: Some("movie8"),
                        compilation_options: Default::default(),
                        cache: None,
                    })
                })
                .map_err(|e| log::warn!(target: "effectcraft_gpu", "movie byte pack unavailable: {e}"))
                .ok()
            })
            .as_ref()?;
        let path = if alpha { super::Path::Vp9Alpha } else { super::Path::Rgba };
        let patch = if alpha { super::damage::Footprint::Vp9Alpha } else { super::damage::Footprint::Rgba };
        Some(MovieKernel { path, pipe, layout, params, size, active, loads, input_size: (w, h), patch: Some(patch) })
    }
}

impl Pending<'_> {
    fn finish_bytes(self, to: MoviePack) -> Option<MovieBytes> {
        let l = self.layout;
        self.finish_with(|view, copied| {
            if matches!(to, MoviePack::Vp9Alpha(_)) {
                let colour = l.read_counted(view, copied)?;
                let tail = view.get(l.size() as usize..).ok_or("missing GPU coverage plane")?;
                let coverage = crate::readback::rows(tail, l.w as usize, l.stride as usize, l.h as usize)?;
                *copied += coverage.len() as u64;
                Ok(MovieBytes::Vp9Alpha(colour, coverage))
            } else {
                let row = l.w as usize * 4;
                let bytes = crate::readback::rows(view, row, row, l.h as usize)?;
                *copied += bytes.len() as u64;
                Ok(MovieBytes::Rgba(bytes))
            }
        })
    }
}

impl crate::Gpu {
    pub(crate) fn render_movie8(&self, r: &Renderer, comp: ItemId, t: Tick, to: MoviePack, dither: bool) -> Option<MovieBytes> {
        if r.opts.roi.is_some() || !self.ctx.can_wait() {
            return None;
        }
        let size = walk::frame_size(r, comp, t)?;
        let yp = self.ctx.yuv_pipe()?;
        let kernel = yp.byte_kernel(&self.ctx.device, size, to, dither)?;
        let pending = {
            let mut e = Enc::new(&self.ctx);
            submit(&mut e, yp, kernel, Target::movie(&self.ctx.device), |e| {
                #[cfg(not(target_arch = "wasm32"))]
                if !e.g.software {
                    use super::surface::composite::{Output, render};
                    return render(e, yp, r, comp, t, size, Output::Bytes(to));
                }
                walk::render(e, r, comp, t).map(super::MovieInput::from)
            })?
        };
        pending.finish_bytes(to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yuv::tests::{assert_parity, noise};
    use effectcraft_raster::yuv::{Frame420, rgba_to_yuv420_mean};

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn fused_movie_bytes_match_warp_at_clipped_alpha_edges() {
        use crate::tests::{Pattern, Scene, opts, set, v3};
        use crate::yuv::MovieInput;
        use crate::yuv::surface::composite::{Output, render};
        use effectcraft_keyframe::Value;
        use effectcraft_project::{BitDepth, MatteKind, TrackMatte};
        use effectcraft_render::{Backend, RenderOpts};

        let Some(gpu) = crate::tests::gpu() else { return };
        let g = gpu.context();
        let pipe = g.yuv_pipe().unwrap();
        for (w, h, card, depth, matte) in [
            (1, 1, false, BitDepth::Bpc8, false),
            (65, 17, true, BitDepth::Bpc16, false),
            (66, 18, false, BitDepth::Bpc32, false),
            (3839, 17, true, BitDepth::Bpc32, false),
            (17, 17, true, BitDepth::Bpc8, true),
            (67, 19, true, BitDepth::Bpc16, true),
            (65, 17, false, BitDepth::Bpc32, true),
        ] {
            let mut s = Scene::new(depth);
            s.comp.width = w;
            s.comp.height = h;
            *s.p.comp_mut(s.cid).unwrap() = s.comp.clone();
            if card {
                let mut base = s.solid([0.24, 0.64, 0.39], w, h);
                set(&mut base, "transform/opacity", Value::Scalar(27.0));
                s.push(base);
            }
            let mut top = s.footage(8, 6);
            if matte {
                let mut mask = s.solid([0.8, 0.2, 0.5], 7, 7);
                mask.switches.video = false;
                set(&mut mask, "transform/opacity", Value::Scalar(57.0));
                set(&mut mask, "transform/position", v3(f64::from(w) - 1.0, f64::from(h) - 1.0));
                top.track_matte = Some(TrackMatte { layer: s.push(mask), kind: MatteKind::Alpha });
                top.preserve_transparency = card;
            }
            set(&mut top, "transform/opacity", Value::Scalar(73.0));
            set(&mut top, "transform/position", v3(f64::from(w) - 0.75, f64::from(h) - 0.25));
            s.push(top);
            let mut r = Renderer::new(&s.p, &Pattern, RenderOpts { backend: Backend::Gpu, ..opts() });
            r.accel = Some(gpu);
            for to in [
                MoviePack::Rgba(AlphaMode::Straight),
                MoviePack::Rgba(AlphaMode::Premultiplied),
                MoviePack::Vp9Alpha(AlphaMode::Straight),
                MoviePack::Vp9Alpha(AlphaMode::Premultiplied),
                MoviePack::Matte,
                MoviePack::Over([0.16, 0.35, 0.47]),
            ] {
                let pack = |fuse: bool| {
                    let kernel = pipe.byte_kernel(&g.device, (w, h), to, depth != BitDepth::Bpc8).unwrap();
                    submit(&mut Enc::new(g), pipe, kernel, Target::Staged, |e| {
                        if !fuse {
                            return walk::render(e, &r, s.cid, Tick::ZERO).map(MovieInput::from);
                        }
                        let input = render(e, pipe, &r, s.cid, Tick::ZERO, (w, h), Output::Bytes(to))?;
                        // Fractional origin (w - 4.75, h - 3.25) touches the
                        // final five columns and four rows. Only VP9 repeats.
                        let repeat = matches!(to, MoviePack::Vp9Alpha(_));
                        let columns = |n: u32, limit: u32| u64::from(n.min(limit)) + u64::from(repeat && !n.is_multiple_of(2));
                        let draw = input.composite.as_ref()?;
                        let backdrop = u64::from(card) * columns(w, w) * columns(h, h);
                        // The 7×7 mask ends at the lower right. Its filter
                        // halo starts in workgroup 3 on both wide fixtures
                        // and covers the first group on the dense control.
                        let mask = if matte {
                            let left = if w == 17 { 0 } else { 48 };
                            let img = draw._matte.as_ref()?;
                            assert_eq!((img.width, img.height), (w - left, h));
                            columns(w, w - left) * columns(h, h)
                        } else {
                            0
                        };
                        assert_eq!(draw.loads, backdrop + mask + 4 * columns(w, 5) * columns(h, 4));
                        Some(input)
                    })
                    .unwrap()
                    .finish_bytes(to)
                    .unwrap()
                };
                match (pack(false), pack(true)) {
                    (MovieBytes::Rgba(want), MovieBytes::Rgba(got)) => assert_eq!(got, want, "{to:?} {w}x{h}"),
                    (MovieBytes::Vp9Alpha(colour, coverage), MovieBytes::Vp9Alpha(got, alpha)) => {
                        assert!(got.fits(w, h));
                        assert_eq!(alpha.len(), (w * h) as usize);
                        assert_eq!(alpha, coverage, "{to:?} {w}x{h}");
                        assert_eq!(got, colour, "{to:?} {w}x{h}");
                    }
                    _ => panic!("changed movie layout for {to:?}"),
                }
            }
        }
    }

    #[test]
    fn odd_movie_rows_match_cpu_colour_and_preserve_coverage_at_half_codes() {
        let Some(g) = crate::tests::gpu() else { return };
        let yp = g.ctx.yuv_pipe().unwrap();
        let bg = [0.1, 0.7, 0.4];
        for (w, h) in [(1, 1), (17, 7), (130, 34), (255, 3)] {
            let mut img = noise(w, h, 9);
            if w == 255 {
                for (i, p) in img.data.iter_mut().enumerate() {
                    let tie = ((i % 255) as f32 + 0.5) / 255.0;
                    p[3] = [tie.next_down(), tie, tie.next_up()][i / 255];
                }
            }
            let src = g.ctx.upload_image(&img).unwrap();
            for dither in [false, true] {
                let pack = |to| {
                    let kernel = yp.byte_kernel(&g.ctx.device, (w, h), to, dither).unwrap();
                    let before = g.ctx.packed_movie_traffic();
                    let pending = submit(&mut Enc::new(&g.ctx), yp, kernel, Target::movie(&g.ctx.device), |_| Some(src.clone())).unwrap();
                    let bytes = pending.finish_bytes(to).unwrap();
                    let after = g.ctx.packed_movie_traffic();
                    let mapped = after.map_bytes - before.map_bytes;
                    let (start, end) = match &bytes {
                        MovieBytes::Vp9Alpha(..) => (before.vp9_alpha, after.vp9_alpha),
                        MovieBytes::Rgba(_) => (before.rgba, after.rgba),
                    };
                    assert_eq!(end.map_bytes - start.map_bytes, mapped);
                    assert_eq!(end.host_payload - start.host_payload, after.host_reads - before.host_reads);
                    assert_eq!(mapped, after.storage_writes - before.storage_writes);
                    assert_eq!(mapped, after.host_reads - before.host_reads + (after.padding - before.padding));
                    bytes
                };
                let straight = if dither { img.to_rgba8_dithered() } else { img.to_rgba8() };
                let over = if dither { img.to_rgba8_over_dithered(bg) } else { img.to_rgba8_over(bg) };
                let mut premul = Vec::new();
                let mut matte = Vec::new();
                for (i, (p, bytes)) in img.data.iter().zip(straight.as_chunks::<4>().0).enumerate() {
                    let a = bytes[3];
                    matte.extend([a, a, a, 255]);
                    let upper = if p[3].is_nan() { 0.0 } else { p[3].clamp(0.0, 1.0) };
                    for &c in &p[..3] {
                        let v = c.clamp(0.0, upper);
                        let b = if dither { effectcraft_raster::dither_u8(v, i as u32 % w, i as u32 / w) } else { (v * 255.0 + 0.5) as u8 };
                        premul.push(b.min(a));
                    }
                    premul.push(a);
                }
                for (to, want) in [(MoviePack::Matte, &matte), (MoviePack::Over(bg), &over)] {
                    let MovieBytes::Rgba(got) = pack(to) else { panic!("expected RGBA") };
                    assert_eq!(got.len(), want.len());
                    assert!(got.iter().zip(want).all(|(a, b)| a.abs_diff(*b) <= u8::from(!g.ctx.software)));
                }
                for (mode, want) in [(AlphaMode::Straight, straight), (AlphaMode::Premultiplied, premul)] {
                    let MovieBytes::Rgba(got) = pack(MoviePack::Rgba(mode)) else { panic!("expected RGBA") };
                    assert_eq!(got.len(), want.len());
                    assert!(got.iter().zip(&want).all(|(a, b)| a.abs_diff(*b) <= u8::from(!g.ctx.software)));
                    let MovieBytes::Vp9Alpha(colour, alpha) = pack(MoviePack::Vp9Alpha(mode)) else { panic!("expected coverage") };
                    assert!(alpha.iter().copied().eq(want.as_chunks::<4>().0.iter().map(|p| p[3])));
                    assert!(alpha.iter().copied().eq(got.as_chunks::<4>().0.iter().map(|p| p[3])));
                    let reference = rgba_to_yuv420_mean(&want, w as usize, h as usize);
                    assert_parity(g, &Frame420::Bits8(colour), &Frame420::Bits8(reference), 0.001, "VP9 colour");
                }
            }
        }
    }
}
