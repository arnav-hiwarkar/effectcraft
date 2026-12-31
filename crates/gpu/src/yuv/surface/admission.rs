//! Before packing the first user frame, run the requested shader and transfer
//! path on generated premultiplied pixels. Keep the result local to this pipe.
//! Calibration never borrows an export slot or advances damage history.

use std::sync::OnceLock;

use effectcraft_raster::Image;
use effectcraft_raster::yuv::Frame420;
use effectcraft_raster::yuv::surface::{Colour, Plane, Surface};

use super::{Buffers, Codes420, Conversion, Enc, Format, Layout, ResizeQuality, SurfaceResize, Target, YuvPipe};
use crate::GpuContext;
use crate::yuv::{Dispatch, parameters, record};

/// Indexed by planar/semiplanar, filter, and conversion including dithering.
#[derive(Default)]
pub(in crate::yuv) struct Admission([[[OnceLock<bool>; 7]; 3]; 2]);

const BG: [f32; 3] = [0.125, 0.625, 0.375];
// Exercise the final partial chroma word when a tight NV12 row cannot fit.
const PLANAR_WIDTH: u32 = 22;
const SURFACE_WIDTH: u32 = 24;
const H: u32 = 10;

impl YuvPipe {
    pub(super) fn admitted(&self, g: &GpuContext, resize: Option<SurfaceResize>, mode: Conversion, format: Option<Format>) -> Option<&wgpu::ComputePipeline> {
        let semi = format.is_some();
        let pipeline = if semi { self.surface_pipeline(&g.device, resize)? } else { self.packing_pipeline(&g.device, resize, false)? };
        let filter = match resize.map(|r| r.quality) {
            None => 0,
            Some(ResizeQuality::Low) => 1,
            Some(ResizeQuality::High) => 2,
        };
        let index = match mode {
            Conversion::Main10 => 6,
            Conversion::Rgb8(to) => {
                let kind = match to.codes {
                    Codes420::Eight => 0,
                    Codes420::EightMean => 1,
                    Codes420::Ten => 2,
                };
                2 * kind + usize::from(to.dither)
            }
        };
        let accepted = self.admission.0[usize::from(semi)][filter][index].get_or_init(|| {
            let pass = self.calibrate(g, pipeline, resize, mode, format) == Some(true);
            let to = mode.output();
            log::info!(target: "effectcraft_gpu", "packing probe surface={format:?} filter={filter} codes={:?} dither={} main10={} staged={} exact={pass}",
                to.codes, to.dither, index == 6, Target::movie(&g.device).staged());
            pass
        });
        accepted.then_some(pipeline)
    }

    fn calibrate(
        &self,
        g: &GpuContext,
        pipeline: &wgpu::ComputePipeline,
        resize: Option<SurfaceResize>,
        mode: Conversion,
        format: Option<Format>,
    ) -> Option<bool> {
        let factor = if resize.is_some() { 2 } else { 1 };
        let width = if format.is_some() { SURFACE_WIDTH } else { PLANAR_WIDTH };
        let mut image = Image::new(factor * width, factor * H);
        for (i, pixel) in image.data.iter_mut().enumerate() {
            let a = (i % 5) as f32 * 0.25;
            let channel = |n: usize| ((i * n) % 1024) as f32 * (a / 1024.0);
            *pixel = [channel(197), channel(43), channel(71), a];
        }
        let src = g.image(image.width, image.height);
        let data = bytemuck::cast_slice(&image.data);
        g.transfers.count(true, data.len());
        g.write_texture(&src.texture, data, image.width * 16);
        let layout = Layout::new(width, H, mode.output(), &g.device.limits())?.movie();
        let bytes = if format.is_some() { layout.surface_bytes()? } else { layout.size() };
        let target = Target::movie(&g.device);
        let buffers = Buffers::prepare(&g.device, bytes, parameters(layout, BG, mode), None, target).ok()?;
        let mut e = Enc::new(g);
        let dispatch = Dispatch { extent: layout, readers: usize::from(target.staged()), bgra: None };
        let enc = record(&mut e, self, &src, dispatch, &buffers.output, pipeline, None);
        if let Some(staging) = &buffers.staging {
            enc.copy_buffer_to_buffer(&buffers.output.storage, 0, staging, 0, bytes);
        }
        e.submit();
        let scaled = match resize.map(|r| r.quality) {
            None => image,
            Some(ResizeQuality::Low) => effectcraft_raster::warp::resample(&image, width, H),
            Some(ResizeQuality::High) => image.resize_bicubic(width, H),
        };
        let expected = reference(&scaled, mode, format)?;
        g.transfers.count(false, bytes as usize);
        let equal = g
            .read_mapped(buffers.mapped_buffer(), |actual| {
                if format.is_some() {
                    return Ok(actual == expected.as_slice());
                }
                // Use the movie reader, including its independent chroma pitch.
                // Padding may be arbitrary and must never reach the consumer.
                let planes = if layout.sample == 1 {
                    Frame420::Bits8(layout.read_counted(actual, &mut 0)?)
                } else {
                    Frame420::Bits10(layout.read_counted(actual, &mut 0)?)
                };
                Ok(active_bytes(planes) == expected)
            })
            .ok()?;
        g.check_health().ok()?;
        Some(equal)
    }
}

fn active_bytes(planes: Frame420) -> Vec<u8> {
    match planes {
        Frame420::Bits8(p) => [p.y, p.u, p.v].concat(),
        Frame420::Bits10(p) => p.y.into_iter().chain(p.u).chain(p.v).flat_map(u16::to_le_bytes).collect(),
    }
}

fn reference(image: &Image, mode: Conversion, format: Option<Format>) -> Option<Vec<u8>> {
    if let (None, Conversion::Rgb8(to)) = (format, mode) {
        return Some(active_bytes(to.over(image, BG)));
    }
    let wire = format.unwrap_or(Format::P010Le);
    let stride = image.width as usize * if wire == Format::P010Le { 2 } else { 1 };
    let len = stride * H as usize;
    let mut data = vec![0; len + len / 2];
    let (y, uv) = data.split_at_mut(len);
    Surface {
        format: wire,
        colour: Colour::BT709_LIMITED,
        width: image.width,
        height: H,
        y: Plane { bytes: &mut *y, stride },
        uv: Plane { bytes: &mut *uv, stride },
    }
    .write_over(image, BG)
    .ok()?;
    if format.is_some() {
        return Some(data);
    }
    // Planar Main10 stores low-aligned codes in separate chroma planes.
    let codes = |p: &[u8]| (u16::from_le_bytes([p[0], p[1]]) >> 6).to_le_bytes();
    Some(
        y.as_chunks::<2>()
            .0
            .iter()
            .map(|p| p.as_slice())
            .chain(uv.as_chunks::<4>().0.iter().map(|p| p.as_slice()))
            .chain(uv[2..].chunks(4))
            .flat_map(codes)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_rejects_planar_words_for_interleaved_input_and_caches_each_mode() {
        let Some(gpu) = crate::tests::gpu() else { return };
        let g = gpu.context();
        let pipe = YuvPipe::new(&g.device).unwrap();
        let format = Format::Nv12 { dither: false };
        let mode = super::super::conversion(format);
        // Same byte count and luma, wrong chroma order.
        assert_eq!(pipe.calibrate(g, &pipe.pipe, None, mode, Some(format)), Some(false));
        for format in [format, Format::Nv12 { dither: true }, Format::P010Le] {
            let mode = super::super::conversion(format);
            for quality in [None, Some(ResizeQuality::Low), Some(ResizeQuality::High)] {
                let resize = quality.map(|quality| SurfaceResize { size: (1920, 1080), quality });
                let before = g.transfer_stats();
                let admitted = pipe.admitted(g, resize, mode, Some(format)).is_some();
                let after = g.transfer_stats();
                assert!(after.readbacks > before.readbacks);
                if g.software {
                    assert!(admitted, "{format:?} {quality:?}");
                }
                assert_eq!(pipe.admitted(g, resize, mode, Some(format)).is_some(), admitted);
                assert_eq!(after.readbacks, g.transfer_stats().readbacks);
                if resize.is_some() {
                    let planar = pipe.admitted(g, resize, mode, None).is_some();
                    assert!(g.transfer_stats().readbacks > after.readbacks);
                    if g.software {
                        assert!(planar, "planar {format:?} {quality:?}");
                    }
                }
            }
        }
        assert_eq!(pipe.traffic.lock().unwrap().submissions, 0);
    }
}
