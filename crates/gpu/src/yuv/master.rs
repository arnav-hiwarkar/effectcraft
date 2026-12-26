//! Planar deep movie readback. Use the same admission, queue pins and traffic
//! accounting as 4:2:0, with a separate pipeline and full-height chroma.
use effectcraft_project::ItemId;
use effectcraft_project::render_queue::AlphaMode;
use effectcraft_raster::yuv::Codes420;
use effectcraft_render::{MasterCrop, MasterFormat, MasterPlanes, MoviePack, Renderer};
use effectcraft_time::Tick;

use super::{Conversion, Layout, MovieKernel, Pending, Target, YuvPipe, parameters, submit};
use crate::context::{Enc, init_resource};
use crate::walk;

/// The output grid occupies the low halves of the first two uniform words.
/// A nonzero high half selects a crop and bounds loads to the logical canvas,
/// even when its pooled texture has a larger allocation. The third word
/// holds the signed origin. The master shader derives pitch from output width.
/// Keep all four values in the pool's canonical parameters for held canvases.
fn window(params: &mut [u8; 32], (w, h): (u32, u32), crop: MasterCrop) -> Option<u64> {
    let axis = |dst: u32, src: u32, origin: i32| {
        let start = i64::from(origin);
        let end = (start + i64::from(dst)).min(i64::from(src));
        (end - start.max(0)).max(0) as u64
    };
    let (sw, sh) = crop.source;
    let (x, y) = crop.origin;
    if sw == 0 || sh == 0 || w.max(h) > u32::from(u16::MAX) {
        return None;
    }
    params[2..4].copy_from_slice(&u16::try_from(sw).ok()?.to_le_bytes());
    params[6..8].copy_from_slice(&u16::try_from(sh).ok()?.to_le_bytes());
    params[8..10].copy_from_slice(&i16::try_from(x).ok()?.to_le_bytes());
    params[10..12].copy_from_slice(&i16::try_from(y).ok()?.to_le_bytes());
    Some(axis(w, sw, x) * axis(h, sh, y))
}

impl YuvPipe {
    fn master_pipe(&self, device: &wgpu::Device) -> Option<&wgpu::ComputePipeline> {
        self.master
            .get_or_init(|| {
                init_resource(device, "master", || {
                    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                        label: Some("master"),
                        source: wgpu::ShaderSource::Wgsl(concat!(include_str!("../shaders/yuv.wgsl"), "\n", include_str!("../shaders/master.wgsl")).into()),
                    });
                    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                        label: Some("master"),
                        bind_group_layouts: &[Some(&self.bgl)],
                        immediate_size: 0,
                    });
                    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                        label: Some("master"),
                        layout: Some(&layout),
                        module: &module,
                        entry_point: Some("master"),
                        compilation_options: Default::default(),
                        cache: None,
                    })
                })
                .map_err(|e| log::warn!(target: "effectcraft_gpu", "deep movie packing unavailable: {e}"))
                .ok()
            })
            .as_ref()
    }

    fn master_kernel(&self, device: &wgpu::Device, to: MoviePack, crop: Option<MasterCrop>, dst: &MasterPlanes<'_>) -> Option<MovieKernel<'_>> {
        let limits = device.limits();
        let (w, h) = dst.size;
        if w.max(h) > u32::from(u16::MAX) {
            return None;
        }
        let layout = Layout::new(w, h, Codes420::Ten.into(), &limits)?.movie();
        let full = dst.format == MasterFormat::Yuv444p12;
        let alpha = matches!(to, MoviePack::Rgba(_));
        let (bg, mode) = match to {
            MoviePack::Over(bg) if bg.into_iter().all(f32::is_finite) => (bg, 0),
            MoviePack::Rgba(AlphaMode::Straight) if full => ([0.0; 3], 32),
            MoviePack::Rgba(AlphaMode::Premultiplied) if full => ([0.0; 3], 64),
            MoviePack::Matte => ([0.0; 3], 128),
            _ => return None,
        };
        let cw = if full { w } else { w.div_ceil(2) };
        let pixels = u64::from(w) * u64::from(h);
        let chroma = u64::from(cw) * u64::from(h);
        if dst.y.len() as u64 != pixels
            || dst.cb.len() as u64 != chroma
            || dst.cr.len() as u64 != chroma
            || dst.alpha.as_ref().map(|a| a.len() as u64) != alpha.then_some(pixels)
        {
            return None;
        }
        // Word padding is independent for each plane. For width 5 the
        // luma row takes three words and each 422 chroma row takes two.
        let planes = 1 + u64::from(alpha);
        let active = 2 * (pixels * planes + 2 * chroma);
        let words = u64::from(w.div_ceil(2)) * planes + 2 * u64::from(cw.div_ceil(2));
        let size = words.checked_mul(u64::from(h))?.checked_mul(4)?;
        if size > limits.max_buffer_size || size > limits.max_storage_buffer_binding_size || size / 4 > u64::from(u32::MAX) {
            return None;
        }
        let mut params = parameters(layout, bg, Conversion::Main10);
        params[12] |= mode | (u8::from(full) << 4);
        let (input_size, loads, origin) = match crop {
            Some(crop) => (crop.source, window(&mut params, dst.size, crop)?, crop.origin),
            None => (dst.size, pixels, (0, 0)),
        };
        // Patch only windows fully contained by the source. A padded crop
        // needs a different tap count per group and can still reuse a hold.
        let patch = if loads == pixels {
            let origin = (u32::try_from(origin.0).ok()?, u32::try_from(origin.1).ok()?);
            Some(super::damage::Footprint::Master { full, alpha, origin })
        } else {
            None
        };
        Some(MovieKernel {
            path: if full { super::Path::Master444 } else { super::Path::Master422 },
            pipe: self.master_pipe(device)?,
            layout,
            params,
            size,
            active,
            loads,
            input_size,
            patch,
        })
    }
}

impl Pending<'_> {
    fn finish_master(self, dst: MasterPlanes<'_>) -> Option<()> {
        let w = self.layout.w as usize;
        let h = self.layout.h as usize;
        let cw = if dst.format == MasterFormat::Yuv444p12 { w } else { w.div_ceil(2) };
        self.finish_with(|view, copied| {
            let mut remaining = view;
            let mut plane = |samples: &mut [u16], width: usize| -> Result<(), String> {
                let row = width * 2;
                let stride = row.next_multiple_of(4);
                let (src, rest) = remaining.split_at_checked(stride * h).ok_or("short master readback")?;
                remaining = rest;
                let out: &mut [u8] = bytemuck::cast_slice_mut(samples);
                if row == stride {
                    out.copy_from_slice(src);
                } else {
                    for (to, from) in out.chunks_exact_mut(row).zip(src.chunks_exact(stride)) {
                        to.copy_from_slice(&from[..row]);
                    }
                }
                *copied += out.len() as u64;
                Ok(())
            };
            plane(dst.y, w)?;
            plane(dst.cb, cw)?;
            plane(dst.cr, cw)?;
            if let Some(a) = dst.alpha {
                plane(a, w)?;
            }
            Ok(())
        })
    }
}

impl crate::Gpu {
    pub(crate) fn render_master(&self, r: &Renderer, comp: ItemId, t: Tick, to: MoviePack, dst: MasterPlanes<'_>) -> Option<()> {
        self.render_master_window(r, comp, t, to, None, dst)
    }

    pub(crate) fn render_master_window(
        &self,
        r: &Renderer,
        comp: ItemId,
        t: Tick,
        to: MoviePack,
        crop: Option<MasterCrop>,
        dst: MasterPlanes<'_>,
    ) -> Option<()> {
        let source = crop.map_or(dst.size, |c| c.source);
        if cfg!(target_endian = "big") || r.opts.roi.is_some() || !self.ctx.can_wait() || walk::frame_size(r, comp, t)? != source {
            return None;
        }
        self.ctx.check_health().ok()?;
        let yp = self.ctx.yuv_pipe()?;
        let kernel = yp.master_kernel(&self.ctx.device, to, crop, &dst)?;
        let pending = {
            let mut e = Enc::new(&self.ctx);
            submit(&mut e, yp, kernel, Target::movie(&self.ctx.device), |e| walk::render(e, r, comp, t))?
        };
        pending.finish_master(dst)
    }
}

#[cfg(test)]
mod tests {
    use effectcraft_raster::Image;

    use super::*;

    type Packed = (Vec<u16>, Vec<u16>, Vec<u16>, Option<Vec<u16>>);

    fn pack_image(g: &crate::Gpu, src: &crate::context::GpuImage, size: (u32, u32), format: MasterFormat, to: MoviePack, crop: Option<MasterCrop>) -> Packed {
        let yp = g.ctx.yuv_pipe().unwrap();
        let (w, h) = size;
        let cw = if format == MasterFormat::Yuv444p12 { w } else { w.div_ceil(2) };
        let mut y = vec![0; (w * h) as usize];
        let mut cb = vec![0; (cw * h) as usize];
        let mut cr = cb.clone();
        let mut alpha = matches!(to, MoviePack::Rgba(_)).then(|| y.clone());
        let dst = MasterPlanes { size, format, y: &mut y, cb: &mut cb, cr: &mut cr, alpha: alpha.as_deref_mut() };
        let kernel = yp.master_kernel(&g.ctx.device, to, crop, &dst).unwrap();
        let pending = submit(&mut Enc::new(&g.ctx), yp, kernel, Target::movie(&g.ctx.device), |_| Some(src.clone())).unwrap();
        pending.finish_master(dst).unwrap();
        (y, cb, cr, alpha)
    }

    #[test]
    fn signed_window_counts_only_visible_taps_and_never_aliases_a_shifted_crop() {
        let mut left = [0; 32];
        let mut top = left;
        let mut crop = MasterCrop { source: (13, 13), origin: (-3, 1) };
        assert_eq!(window(&mut left, (13, 13), crop), Some(10 * 12));
        crop.origin = (1, -3);
        assert_eq!(window(&mut top, (13, 13), crop), Some(12 * 10));
        assert_ne!(left, top);
        crop.origin = (13, 7);
        assert_eq!(window(&mut top, (3, 3), crop), Some(0));
        crop.origin = (i32::MAX, 0);
        assert!(window(&mut top, (3, 3), crop).is_none());
    }

    #[test]
    fn cropped_master_matches_cropping_the_float_image_before_packing() {
        let Some(g) = crate::tests::gpu() else { return };
        let source = (73, 21);
        let mut img = Image::new(source.0, source.1);
        for (i, p) in img.data.iter_mut().enumerate() {
            let a = [0.0, 0.0002, 0.5001, 0.5005, 1.0][i % 5];
            p[3] = a;
            p[(i + i / 73) % 3] = a;
        }
        let canvas = g.ctx.upload_image(&img).unwrap();
        let over = MoviePack::Over([0.1, 0.7, 0.4]);
        for (origin, size) in [((1, 3), (69, 17)), ((-1, -3), source), ((3, 1), source), ((72, 20), (3, 3))] {
            let crop = MasterCrop { source, origin };
            let (w, h) = size;
            let cut = img.crop(i64::from(origin.0), i64::from(origin.1), w, h);
            let reference = g.ctx.upload_image(&cut).unwrap();
            for (format, to) in [
                (MasterFormat::Yuv422p10, over),
                (MasterFormat::Yuv422p10, MoviePack::Matte),
                (MasterFormat::Yuv444p12, MoviePack::Rgba(AlphaMode::Straight)),
                (MasterFormat::Yuv444p12, MoviePack::Rgba(AlphaMode::Premultiplied)),
            ] {
                let actual = pack_image(g, &canvas, size, format, to, Some(crop));
                assert_eq!(actual, pack_image(g, &reference, size, format, to, None), "{format:?} {origin:?}");
            }
        }
    }

    #[test]
    fn deep_planes_keep_odd_edges_and_only_average_chroma_horizontally_in_422() {
        let Some(g) = crate::tests::gpu() else { return };
        // Two workgroups in each direction, odd luma and odd 422 chroma.
        let (w, h) = (69, 17);
        let mut img = Image::new(w, h);
        for (i, p) in img.data.iter_mut().enumerate() {
            let a = [0.0, 0.5001, 0.5005, 1.0, 0.25][i % 5];
            let primary = (i + i / w as usize) % 3;
            p[primary] = a;
            p[3] = a;
        }
        let src = g.ctx.upload_image(&img).unwrap();
        let pack = |format, to| pack_image(g, &src, (w, h), format, to, None);
        let full = MasterFormat::Yuv444p12;
        let (y, cb, cr, a) = pack(full, MoviePack::Rgba(AlphaMode::Premultiplied));
        let (straight, _, _, sa) = pack(full, MoviePack::Rgba(AlphaMode::Straight));
        let (matte, u, v, _) = pack(full, MoviePack::Matte);
        let (half, blue, red, _) = pack(MasterFormat::Yuv422p10, MoviePack::Over([0.0; 3]));
        assert_eq!(a, sa);
        let coverage = a.unwrap();
        assert!(coverage[1] < coverage[2]);
        for (i, &[r, g, b, a]) in img.data.iter().enumerate() {
            assert_eq!(coverage[i], (a * 4095.0).round() as u16);
            let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            let code = |level: f32| ((64.0 + 876.0 * level) * 4.0).round() as u16;
            assert!(y[i].abs_diff(code(l)) <= 1);
            assert!(straight[i].abs_diff(code(if a > 0.0 { l / a } else { 0.0 })) <= 1);
            assert!(matte[i].abs_diff(code(a)) <= 1);
            assert_eq!((u[i], v[i]), (2048, 2048));
            assert!(y[i].abs_diff(4 * half[i]) <= 2);
            let chroma = |c: f32| ((512.0 + 896.0 * c) * 4.0).round() as u16;
            assert!(cb[i].abs_diff(chroma((b - l) / 1.8556)) <= 1);
            assert!(cr[i].abs_diff(chroma((r - l) / 1.5748)) <= 1);
        }
        for (wide, narrow) in [(&cb, &blue), (&cr, &red)] {
            let rows = wide.chunks_exact(w as usize).zip(narrow.chunks_exact(w.div_ceil(2) as usize));
            for (row, cells) in rows {
                for (pair, &c) in row.chunks(2).zip(cells) {
                    // Compare twice the 12-bit mean, allowing both roundings.
                    let sum = pair[0] + pair.last().unwrap();
                    assert!(sum.abs_diff(8 * c) <= 5);
                }
            }
        }
    }
}
