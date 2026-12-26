//! One software H.264 decision before the first encoder or packet lookup.
//! Heuristics only. Neither pixel rate nor nominal VBR measures quality or time.

use effectcraft_project::{BitDepth, Comp};
use effectcraft_time::FrameRate;

use crate::render_queue::{Channels, FieldRender, H264Preset};
use crate::{Cx, Job};

pub(crate) struct Decision {
    pub preset: H264Preset,
    scene: &'static str,
    reason: &'static str,
    workers: usize,
    pixels_per_worker: f64,
    bits_per_pixel: f64,
}

impl Decision {
    pub fn summary(&self) -> String {
        let reorder = if self.preset == H264Preset::Speed { ", no B-frames" } else { "" };
        format!(
            ", Auto chose {:?}{reorder} ({}, {}, {} slice workers, {:.1} MP/s per worker, target {:.3} bits/pixel, heuristic)",
            self.preset,
            self.scene,
            self.reason,
            self.workers,
            self.pixels_per_worker / 1e6,
            self.bits_per_pixel
        )
    }
}

fn scene(job: &Job<'_>, comp: &Comp, size: (u32, u32)) -> Result<bool, &'static str> {
    if job.output.channels != Channels::Rgb || job.settings.field_render != FieldRender::Off || job.options.staged_timeline {
        return Err("outside progressive RGB delivery");
    }
    if job.output.crop.enabled || job.output.resize.enabled || size != (comp.width, comp.height) {
        return Err("cropped, resized or padded geometry");
    }
    if job.settings.color_depth.resolve(job.project.settings.bit_depth) != BitDepth::Bpc8 {
        return Err("deep render");
    }
    crate::cert::solid_motion(job, comp).ok_or("mixed or unclassified layers")
}

pub(crate) fn decide(cx: &Cx<'_>, comp: &Comp, size: (u32, u32), rate: FrameRate, total: u64, threads: Option<usize>) -> Decision {
    // Mirror the private pool's slice layout. Additional cores cannot
    // increase parallelism past the number of independent slices.
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    let workers = threads.unwrap_or(cores).min(cores).min(size.1.div_ceil(64) as usize).max(1);
    let pixels = f64::from(size.0) * f64::from(size.1) * rate.as_f64();
    choose(scene(cx.job, comp, size), pixels, workers, cx.output.bitrate_kbps.max(100), total)
}

fn choose(motion: Result<bool, &'static str>, pixels: f64, workers: usize, kbps: u32, total: u64) -> Decision {
    let pixels_per_worker = pixels / workers as f64;
    let bits_per_pixel = f64::from(kbps) * 1000.0 / pixels;
    let (scene, min_rate, pressure) = match motion {
        Ok(false) => ("plain solids", 0.10, 12e6),
        Ok(true) => ("position-keyed solids", 0.20, 24e6),
        Err(why) => (why, 0.0, 0.0),
    };
    // Preserve compression effort when there is little work to amortize,
    // sparse rate headroom or no reason to expect encoder pressure.
    let (preset, reason) = if motion.is_err() {
        (H264Preset::Balanced, "protect unassessed detail")
    } else if total < 4 || !pixels.is_finite() || pixels <= 0.0 {
        (H264Preset::Balanced, "short or unknown workload")
    } else if bits_per_pixel < min_rate {
        (H264Preset::Balanced, "limited bitrate for scene")
    } else if pixels_per_worker < pressure {
        (H264Preset::Balanced, "low per-worker demand")
    } else {
        (H264Preset::Speed, "high per-worker demand and bitrate headroom")
    };
    Decision { preset, scene, reason, workers, pixels_per_worker, bits_per_pixel }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_worker_capacity_and_rate_can_each_veto_speed() {
        let hd = 1920.0 * 1080.0 * 30.0;
        let cards = |moving, workers, kbps| choose(Ok(moving), hd, workers, kbps, 180).preset;
        assert_eq!(cards(false, 2, 10_000), H264Preset::Speed);
        assert_eq!(cards(false, 8, 10_000), H264Preset::Balanced);
        assert_eq!(cards(false, 2, 2_000), H264Preset::Balanced);
        assert_eq!(cards(true, 2, 10_000), H264Preset::Balanced);
        assert_eq!(cards(true, 2, 20_000), H264Preset::Speed);
        assert_eq!(cards(true, 4, 20_000), H264Preset::Balanced);

        let uhd = hd * 4.0;
        assert_eq!(choose(Ok(false), uhd, 8, 40_000, 180).preset, H264Preset::Speed);
        assert_eq!(choose(Err("title"), uhd, 1, 100_000, 180).preset, H264Preset::Balanced);
        assert_eq!(choose(Ok(false), uhd, 1, 100_000, 1).preset, H264Preset::Balanced);
    }
}
