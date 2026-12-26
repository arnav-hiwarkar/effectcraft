//! Planar deep movie readback. Use the same admission, queue pins and traffic
//! accounting as 4:2:0, with a separate pipeline and full-height chroma.
use effectcraft_project::ItemId;
use effectcraft_project::render_queue::AlphaMode;
use effectcraft_raster::yuv::Codes420;
use effectcraft_render::{MasterFormat, MasterPlanes, MoviePack, Renderer};
use effectcraft_time::Tick;

use super::{Conversion, Layout, MovieKernel, Pending, Target, YuvPipe, parameters, submit};
use crate::context::{Enc, init_resource};
use crate::walk;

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

    fn master_kernel(&self, device: &wgpu::Device, to: MoviePack, dst: &MasterPlanes<'_>) -> Option<MovieKernel<'_>> {
        let limits = device.limits();
        let (w, h) = dst.size;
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
        Some(MovieKernel { pipe: self.master_pipe(device)?, layout, params, size, active, loads: pixels, input_size: dst.size, patch_codes: None })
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
        if cfg!(target_endian = "big") || r.opts.roi.is_some() || !self.ctx.can_wait() || walk::frame_size(r, comp, t)? != dst.size {
            return None;
        }
        self.ctx.check_health().ok()?;
        let yp = self.ctx.yuv_pipe()?;
        let kernel = yp.master_kernel(&self.ctx.device, to, &dst)?;
        let pending = {
            let mut e = Enc::new(&self.ctx);
            submit(&mut e, yp, kernel, Target::movie(&self.ctx.device), |e| walk::render(e, r, comp, t))?
        };
        pending.finish_master(dst)
    }
}
