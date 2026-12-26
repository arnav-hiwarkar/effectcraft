//! A MOV sample entry alone cannot confirm the chroma or alpha of a reused frame.
use std::sync::atomic::{AtomicU64, Ordering};

use craft_video::prores::{ChromaFormat, Frame};
use effectcraft_project::render_queue::{Channels, OutputFormat, OutputModule};
use effectcraft_project::{BitDepth, Comp};
use effectcraft_render::{MasterFormat, MasterPlanes, MoviePack};
use web_time::Instant;

use super::{Cx, FrameSample, Input, Pixels, Stage};
use crate::{ExportError, Result};

#[derive(Default)]
pub(super) struct Master {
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

    pub(super) fn can_pack_master(&self, comp: &Comp, size: (u32, u32)) -> bool {
        self.output.format == OutputFormat::ProRes
            && self.project.settings.bit_depth != BitDepth::Bpc8
            && self.kept.get().is_none()
            && self.job.accel.is_some_and(|a| a.available())
            && self.choice().is_none_or(|c| c.renderer == crate::JobRenderer::Gpu)
            && self.takes_planes(comp, size)
            && std::env::var_os("EFFECTCRAFT_GPU_MASTER").is_none_or(|v| v != "0")
    }

    pub(super) fn master_frames(&self, comp: &Comp, ks: Vec<u64>, (channels, w, h): (Channels, u32, u32), chroma: ChromaFormat) -> Vec<Pixels> {
        let to = match channels {
            Channels::Rgb => MoviePack::Over(comp.background),
            Channels::Rgba => MoviePack::Rgba(self.output.alpha_mode),
            Channels::Alpha => MoviePack::Matte,
        };
        let draw = |k, on| {
            let gpu = on == crate::JobRenderer::Gpu;
            if gpu && let Some(frame) = self.master_picture(comp, k, (w, h), chroma, to) {
                return (Pixels::ProRes(Ok(frame)), Some(true));
            }
            // Never route a declined deep request through byte RGBA.
            let img = self.frame_on(comp, k, on);
            (Input::ProRes(chroma).pack(self, comp, &img, channels, w, h), gpu.then_some(false))
        };
        self.timed(Stage::Render, || {
            self.draw_nested(comp, &ks);
            // Count the winning compositor's pictures only, after Auto drops
            // its warm-ups and losing samples. Held frames need no new pack.
            self.render_frames(ks, draw, |_, (pixels, result)| {
                if let Some(accepted) = result {
                    let counter = if accepted { &self.master.packed } else { &self.master.retried };
                    counter.fetch_add(1, Ordering::Relaxed);
                }
                pixels
            })
        })
    }

    fn master_picture(&self, comp: &Comp, k: u64, (w, h): (u32, u32), chroma: ChromaFormat, to: MoviePack) -> Option<Frame> {
        let FrameSample::Progressive(time) = self.settings.sample(comp, k) else { return None };
        let r = self.renderer_on(crate::JobRenderer::Gpu);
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
        accel.comp_frame_master(&r, self.job.comp, time, to, dst)?;
        // As with Main 10, reject shifted words, impossible levels and
        // incomplete colour planes before any encoder sees this picture.
        let valid = |plane: &[u16], high: u16| plane.iter().all(|&v| (64 * scale..=high * scale).contains(&v));
        if !valid(&frame.y, 940) || !valid(&frame.cb, 960) || !valid(&frame.cr, 960) || frame.alpha.as_ref().is_some_and(|a| a.iter().any(|&v| v > 4095)) {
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
        let storage = format!("{}, {grid}, {}-bit colour, {alpha}", profile.label(), om.output_bits());
        if self.passed_through.get().is_some() {
            return storage;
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
        let mut label = format!("{storage}, {input}, {checked} sample headers checked");
        if packed + retried > 0 {
            let device = self.job.accel.map_or_else(String::new, |a| a.name());
            label.push_str(&format!(", deep GPU packing ({device}): {packed} pictures accepted, {retried} float retries"));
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
