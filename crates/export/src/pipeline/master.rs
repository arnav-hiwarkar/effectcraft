//! A MOV sample entry alone cannot confirm the chroma or alpha of a reused frame.
use std::sync::atomic::{AtomicU64, Ordering};

use craft_video::prores::{ChromaFormat, Frame};
use effectcraft_project::render_queue::{Channels, FieldRender, OutputFormat, OutputModule};
use effectcraft_project::{BitDepth, Comp};
use effectcraft_render::{MasterCrop, MasterFormat, MasterPlanes, MoviePack};
use web_time::Instant;

use super::{Cx, FrameSample, Input, Pixels, ReadLog, Stage};
use crate::{ExportError, Result};

#[derive(Default)]
pub(super) struct Master {
    gpu: std::sync::OnceLock<bool>,
    checked: AtomicU64,
    packed: AtomicU64,
    retried: AtomicU64,
}

impl Cx<'_> {
    /// Both cached and fresh samples cross this boundary before muxing.
    pub(crate) fn verify_master(&self, data: &[u8], size: (u32, u32)) -> Result<()> {
        if self.output.format == OutputFormat::ProRes {
            verify(data, size, self.output)?;
            self.master.checked.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }

    /// Snapshot the packing policy before the packet lookup, even if Auto
    /// has yet to choose a renderer. Frame keys already identify the device.
    pub(crate) fn gpu_master_policy(&self) -> bool {
        self.output.format == OutputFormat::ProRes
            && self.project.settings.bit_depth != BitDepth::Bpc8
            && self.settings.field_render == FieldRender::Off
            && !self.output.resize.enabled
            && *self.master.gpu.get_or_init(|| std::env::var_os("EFFECTCRAFT_GPU_MASTER").is_none_or(|v| v != "0"))
    }

    pub(super) fn can_pack_master(&self, comp: &Comp, size: (u32, u32)) -> bool {
        self.gpu_master_policy()
            && self.job.accel.is_some_and(|a| a.available())
            && self.choice().is_none_or(|c| c.renderer == crate::JobRenderer::Gpu)
            && !self.deferred()
            && self.output.output_size(comp, self.settings) == size
    }

    /// Recheck at every replay boundary, after Auto and any float retry.
    pub(crate) fn live_gpu_master(&self) -> bool {
        self.output.format == OutputFormat::ProRes
            && self.master.packed.load(Ordering::Relaxed) > 0
            && self.master.retried.load(Ordering::Relaxed) == 0
            && self.job.accel.is_some_and(|a| a.available())
    }

    fn master_crop(&self, comp: &Comp, size: (u32, u32)) -> Option<MasterCrop> {
        let source = self.settings.output_size(comp);
        let (top, left, _, _) = self.output.crop.edges(source.0, source.1, self.settings.effective_scale(comp));
        (source != size || (left, top) != (0, 0)).then_some(MasterCrop { source, origin: (left, top) })
    }

    pub(super) fn master_frames(&self, comp: &Comp, ks: Vec<u64>, (channels, w, h): (Channels, u32, u32), chroma: ChromaFormat) -> Vec<Pixels> {
        let try_device = self.can_pack_master(comp, (w, h));
        let direct_crop = self.use_master_crop();
        let to = match channels {
            Channels::Rgb => MoviePack::Over(comp.background),
            Channels::Rgba => MoviePack::Rgba(self.output.alpha_mode),
            Channels::Alpha => MoviePack::Matte,
        };
        let draw = |k, on| {
            let gpu = try_device && on == crate::JobRenderer::Gpu;
            if gpu {
                let log = self.kept.get().map(|kept| kept.log());
                if let Some(frame) = self.master_picture(comp, k, (w, h), chroma, to, log.as_ref()) {
                    return (Pixels::ProRes(Ok(frame)), Some(true), log.map(ReadLog::into_files));
                }
            }
            // Never route a declined deep request through byte RGBA.
            let pixels = if direct_crop {
                self.cropped_master(comp, k, on, (channels, w, h), chroma)
            } else {
                let img = self.frame_on(comp, k, on);
                Input::ProRes(chroma).pack(self, comp, &img, channels, w, h)
            };
            let files = self.kept.get().and_then(|kept| kept.files(k));
            (pixels, gpu.then_some(false), files)
        };
        self.timed(Stage::Render, || {
            self.draw_nested(comp, &ks);
            // Count the winning compositor's pictures only, after Auto drops
            // its warm-ups and losing samples. Held frames need no new pack.
            self.render_frames(ks, draw, |k, (pixels, result, files)| {
                // Both probes draw the first tick. The last trial to draw
                // need not be the one whose picture goes to the encoder.
                if let Some(kept) = self.kept.get() {
                    match files {
                        Some(files) => kept.note(k, files),
                        None => kept.forget(k),
                    }
                }
                if let Some(accepted) = result {
                    let counter = if accepted { &self.master.packed } else { &self.master.retried };
                    counter.fetch_add(1, Ordering::Relaxed);
                }
                pixels
            })
        })
    }

    fn master_picture(&self, comp: &Comp, k: u64, (w, h): (u32, u32), chroma: ChromaFormat, to: MoviePack, reads: Option<&ReadLog>) -> Option<Frame> {
        let FrameSample::Progressive(time) = self.settings.sample(comp, k) else { return None };
        let mut r = self.renderer_on(crate::JobRenderer::Gpu);
        r.reads = reads;
        let accel = r.active_accel().filter(|a| a.available())?;
        let (format, bits, scale) = match chroma {
            ChromaFormat::Yuv444 => (MasterFormat::Yuv444p12, 12, 4),
            ChromaFormat::Yuv422 => (MasterFormat::Yuv422p10, 10, 1),
        };
        let start = Instant::now();
        let alpha = matches!(to, MoviePack::Rgba(_));
        let mut frame = Frame::new(w, h, chroma, bits, alpha).ok()?;
        // Zero is a legal coverage. A backend that leaves alpha untouched
        // must not turn an opaque picture into a transparent one.
        if let Some(a) = frame.alpha.as_mut() {
            a.fill(u16::MAX);
        }
        let dst = MasterPlanes { size: (w, h), format, y: &mut frame.y, cb: &mut frame.cb, cr: &mut frame.cr, alpha: frame.alpha.as_deref_mut() };
        if let Some(crop) = self.master_crop(comp, (w, h)) {
            accel.comp_frame_master_crop(&r, self.job.comp, time, to, crop, dst)?;
        } else {
            accel.comp_frame_master(&r, self.job.comp, time, to, dst)?;
        }
        // As with Main 10, reject shifted words, impossible levels and
        // incomplete colour planes before any encoder sees this picture.
        // Use a reduction inside each block so a valid UHD frame does not
        // need an early-exit branch for each of its 33 million samples.
        let valid = |plane: &[u16], low: u16, high: u16| {
            plane.chunks(4096).all(|words| words.iter().fold(true, |ok, &v| ok & (low..=high).contains(&v)))
        };
        if !valid(&frame.y, 64 * scale, 940 * scale)
            || !valid(&frame.cb, 64 * scale, 960 * scale)
            || !valid(&frame.cr, 64 * scale, 960 * scale)
            || frame.alpha.as_ref().is_some_and(|a| !valid(a, 0, 4095))
        {
            return None;
        }
        accel.frame_end();
        self.gpu_rendered.store(true, Ordering::Relaxed);
        if let Some(ft) = &self.frame_times {
            ft.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((k, start.elapsed().as_secs_f64()));
        }
        Some(frame)
    }

    pub(super) fn master_description(&self) -> String {
        let om = self.job.output;
        let profile = om.effective_prores_profile();
        let grid = if profile.is_4444() { "4:4:4" } else { "4:2:2" };
        let alpha = match om.channels {
            Channels::Rgb => "no alpha",
            Channels::Alpha => "matte only, no alpha channel",
            Channels::Rgba => "16-bit alpha coding",
        };
        let storage = format!("{grid}, {}-bit colour, {alpha}", om.output_bits());
        if self.passed_through.get().is_some() {
            return format!("{}, {storage}", profile.label());
        }
        // A 4444 bitstream can originate in the byte path. Alpha coding
        // precision is distinct from the precision of the source samples.
        let input = if self.project.settings.bit_depth == BitDepth::Bpc8 {
            "RGBA8 source, 10-bit encoder input"
        } else if profile.is_4444() {
            "12-bit encoder input"
        } else {
            "10-bit encoder input"
        };
        let checked = self.master.checked.load(Ordering::Relaxed);
        let packed = self.master.packed.load(Ordering::Relaxed);
        let retried = self.master.retried.load(Ordering::Relaxed);
        let mut label = format!("{storage}, {input}");
        if om.channels == Channels::Rgba {
            let bits = if self.project.settings.bit_depth == BitDepth::Bpc8 { 8 } else { 12 };
            let mode = match om.alpha_mode {
                effectcraft_project::render_queue::AlphaMode::Straight => "straight",
                effectcraft_project::render_queue::AlphaMode::Premultiplied => "premultiplied",
            };
            label.push_str(&format!(", {bits}-bit coverage before coding, {mode}"));
        }
        label.push_str(&format!(", {checked} sample headers checked"));
        if packed + retried > 0 {
            let device = self.job.accel.map_or_else(String::new, |a| a.name());
            label.push_str(&format!(", deep GPU packing ({device}): {packed} pictures accepted, {retried} float retries"));
            if packed > 0 && let Some(comp) = self.comp() {
                let (w, h) = om.output_size(comp, self.settings);
                if let Some(MasterCrop { origin: (x, y), source: (sw, sh) }) = self.master_crop(comp, (w, h)) {
                    label.push_str(&format!(", GPU crop {w}×{h} at ({x}, {y}) from {sw}×{sh}"));
                }
            }
        }
        label
    }
}

fn verify(data: &[u8], size: (u32, u32), om: &OutputModule) -> Result<()> {
    // SMPTE RDD 36 §5.1.1, Tables 1 and 7. The colour depth itself
    // is not signalled here. Check the frame, not the MOV fourcc.
    let (_, _, end) = craft_video::prores::FrameHeader::parse(data).map_err(|_| ExportError::Encode("Invalid ProRes frame header".into()))?;
    let Some(h) = data.first_chunk::<26>() else { return Err(ExportError::Encode("Short ProRes frame header".into())) };
    let dimensions = (u32::from(u16::from_be_bytes([h[16], h[17]])), u32::from(u16::from_be_bytes([h[18], h[19]])));
    let chroma = if om.effective_prores_profile().is_4444() { 3 } else { 2 };
    let alpha = if om.channels == Channels::Rgba { 2 } else { 0 };
    if end != data.len() || dimensions != size || h[20] >> 6 != chroma || h[25] & 15 != alpha {
        return Err(ExportError::Encode("ProRes sample size, dimensions, chroma or alpha disagree with the output module".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use effectcraft_project::render_queue::{AlphaMode, ProResProfile, RenderSettings};
    use effectcraft_project::{ItemId, ItemKind, Project};
    use effectcraft_raster::Image;
    use effectcraft_render::{Accelerator, Backend, NoFootage, Renderer, passes::block_on};
    use effectcraft_time::{FrameRate, Tick};

    use super::*;
    use crate::Job;
    use crate::pipeline::Held;

    #[test]
    fn the_mux_rejects_a_valid_frame_with_the_wrong_grid_or_an_unexpected_alpha_channel() {
        use craft_video::prores::{Encoder, EncoderConfig, Profile};

        let mut cfg = EncoderConfig::new(Profile::P4444, 16, 16);
        cfg.encode_alpha = true;
        let mut frame = Frame::new(16, 16, ChromaFormat::Yuv444, 12, true).unwrap();
        frame.y.fill(1600);
        frame.cb.fill(2048);
        frame.cr.fill(2048);
        frame.alpha.as_mut().unwrap().fill(1001);
        let packet = Encoder::with_config(cfg).encode(&frame).unwrap();
        let mut om = OutputModule::for_format(OutputFormat::ProRes);
        om.prores_profile = ProResProfile::Hq;
        om.channels = Channels::Rgba;
        // Promotion to 4444 is part of the output contract.
        verify(&packet, (16, 16), &om).unwrap();
        assert!(verify(&packet, (16, 15), &om).is_err());
        om.channels = Channels::Rgb;
        om.prores_profile = ProResProfile::P4444;
        assert!(verify(&packet, (16, 16), &om).is_err());

        let mut cfg = EncoderConfig::new(Profile::P4444, 16, 16);
        cfg.encode_alpha = false;
        frame.alpha = None;
        let packet = Encoder::with_config(cfg).encode(&frame).unwrap();
        verify(&packet, (16, 16), &om).unwrap();
        om.prores_profile = ProResProfile::Hq;
        assert!(verify(&packet, (16, 16), &om).is_err());
    }

    #[test]
    fn only_damaged_master_pictures_retry_and_the_retry_preserves_sub_ten_bit_steps() {
        struct Device;

        impl Accelerator for Device {
            fn name(&self) -> String {
                "test master".into()
            }
            fn comp_frame(&self, _: &Renderer, _: ItemId, t: Tick) -> Option<Image> {
                assert!(matches!(FrameRate::FPS_25.frame_at(t), 4 | 5));
                let mut img = Image::new(17, 7);
                for (p, v) in img.data.iter_mut().zip([0.5001, 0.5005]) {
                    *p = [v * v, v * v, v * v, v];
                }
                Some(img)
            }
            fn comp_frame_master(&self, _: &Renderer, _: ItemId, t: Tick, to: MoviePack, dst: MasterPlanes<'_>) -> Option<()> {
                assert!(matches!(to, MoviePack::Rgba(AlphaMode::Straight)));
                assert_eq!(dst.format, MasterFormat::Yuv444p12);
                let k = FrameRate::FPS_25.frame_at(t) as u16;
                dst.y.fill(1600);
                dst.cb.fill(2048);
                dst.cr.fill(2048);
                if k != 4 {
                    dst.alpha.unwrap().fill(k);
                }
                if k == 5 {
                    *dst.cr.last_mut().unwrap() = 0;
                }
                Some(())
            }
            fn comp_frame_master_crop(&self, r: &Renderer, _: ItemId, t: Tick, to: MoviePack, crop: MasterCrop, dst: MasterPlanes<'_>) -> Option<()> {
                assert!(matches!(to, MoviePack::Rgba(AlphaMode::Premultiplied)));
                assert_eq!(crop, MasterCrop { source: (17, 7), origin: (-1, -1) });
                assert_eq!(dst.size, crop.source);
                if let Some(reads) = r.reads {
                    reads.mark_incomplete();
                }
                if FrameRate::FPS_25.frame_at(t) == 4 {
                    return None;
                }
                dst.y.fill(256);
                dst.cb.fill(2048);
                dst.cr.fill(2048);
                let a = dst.alpha.unwrap();
                a.fill(0);
                a[18] = 1234;
                Some(())
            }
            fn supports_effect(&self, _: &str) -> bool {
                false
            }
            fn effects(&self, _: &[effectcraft_render::FxStep], _: &effectcraft_effects::Buf, _: Option<f32>) -> Option<effectcraft_effects::Buf> {
                None
            }
        }

        let mut project = Project::default();
        project.settings.gpu_acceleration = true;
        project.settings.bit_depth = BitDepth::Bpc32;
        let comp = Comp::new(17, 7, FrameRate::FPS_25, Tick::from_seconds_f64(1.0));
        let id = project.add_item("Comp", effectcraft_color::Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let mut output = OutputModule::for_format(OutputFormat::ProRes);
        output.channels = Channels::Rgba;
        output.alpha_mode = AlphaMode::Straight;
        let gpu = Mutex::new(Some(Backend::Gpu));
        let job = Job {
            project: &project,
            comp: id,
            settings: &RenderSettings::default(),
            output: &output,
            path: "out.mov",
            expr: None,
            footage: &NoFootage,
            accel: Some(&Device),
            nested_switches: true,
            sink: None,
            options: crate::JobOptions { renderer: Some(&gpu), ..Default::default() },
        };
        let cx = Cx::new(&job);
        let input = Input::ProRes(ChromaFormat::Yuv444);
        let pictures = block_on(cx.movie_frames(cx.comp().unwrap(), vec![2, 4, 5, 9], &Held::new(), (Channels::Rgba, 17, 7), input));
        assert_eq!(pictures.len(), 4);
        for (p, k) in pictures.iter().zip([2, 4, 5, 9]) {
            let Pixels::ProRes(Ok(frame)) = p.as_ref() else { panic!("expected a deep master") };
            let a = frame.alpha.as_ref().unwrap();
            if matches!(k, 4 | 5) {
                assert!(frame.y[0] < frame.y[1] && a[0] < a[1]);
            } else {
                assert_eq!(a[0], k);
            }
        }
        let receipt = cx.master_description();
        assert!(receipt.contains("12-bit coverage before coding, straight"), "{receipt}");
        assert!(receipt.contains("2 pictures accepted, 2 float retries"), "{receipt}");
        drop(cx);

        // Same dimensions, different origin. A native-only call would
        // silently send the wrong pixels. A retry must crop exactly once.
        let mut shifted = output.clone();
        shifted.alpha_mode = AlphaMode::Premultiplied;
        shifted.crop = effectcraft_project::render_queue::Crop { enabled: true, top: -1, left: -1, bottom: 1, right: 1, ..Default::default() };
        let shifted_job = Job { output: &shifted, ..job };
        let cx = Cx::new(&shifted_job);
        let pictures = block_on(cx.movie_frames(cx.comp().unwrap(), vec![2, 4], &Held::new(), (Channels::Rgba, 17, 7), input));
        let Pixels::ProRes(Ok(first)) = pictures[0].as_ref() else { panic!("missing accepted crop") };
        assert_eq!(first.alpha.as_ref().unwrap()[18], 1234);
        let Pixels::ProRes(Ok(retry)) = pictures[1].as_ref() else { panic!("missing cropped retry") };
        let a = retry.alpha.as_ref().unwrap();
        assert!(a[..18].iter().all(|&v| v == 0));
        assert!(a[18] > 0 && a[18] < a[19]);
        assert!(retry.y[18] < retry.y[19]);
        // Associated grey is a quarter here, unassociated grey would be half.
        assert!(retry.y[19] < 4 * (64 + 876 / 3));
        assert!(cx.master_description().contains("GPU crop 17×7 at (-1, -1)"));

        // A foreground disk cache must neither force float readback nor
        // attribute a refused attempt's incomplete log to its replacement.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let dir = tempfile::tempdir().unwrap();
            let disk = effectcraft_render::disk_cache::DiskCache::open(dir.path(), 1 << 20).unwrap();
            let cached = Job {
                options: crate::JobOptions { strict_footage: true, kept: Some(disk.as_ref()), renderer: Some(&gpu), ..Default::default() },
                ..shifted_job
            };
            let cx = Cx::new(&cached);
            for k in [2, 4] {
                let batch = block_on(cx.movie_frames(cx.comp().unwrap(), vec![k], &Held::new(), (Channels::Rgba, 17, 7), input));
                let Pixels::ProRes(Ok(frame)) = batch[0].as_ref() else { panic!("missing cached master") };
                let files = cx.kept.get().unwrap().files(k).unwrap();
                assert_eq!(files.is_complete(), k == 4);
                assert_eq!(frame.alpha.as_ref().unwrap()[18] == 1234, k == 2);
            }
            assert!(cx.master_description().contains("1 pictures accepted, 1 float retries"));
        }
    }
}
