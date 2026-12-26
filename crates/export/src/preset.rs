//! One software H.264 decision before the first encoder or packet lookup.
//! Heuristics only. Neither pixel rate nor nominal VBR measures quality or time.

use effectcraft_project::{BitDepth, Comp};
use effectcraft_time::FrameRate;

use crate::render_queue::{Channels, FieldRender, H264Preset, OutputFormat};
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
            ", Auto chose {:?}{reorder} ({}, {}, slice worker limit {}, {:.1} MP/s per worker, target {:.3} bits/pixel, heuristic)",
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

impl Cx<'_> {
    /// Keep the cache key and every encoder restart on the same concrete setting.
    pub(crate) fn h264_preset(&self) -> H264Preset {
        self.h264_auto.get().map_or(self.output.h264_preset, |choice| choice.preset)
    }
}

pub(crate) fn slices(height: u32) -> usize {
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    cores.min(height.div_ceil(64) as usize).max(1)
}

pub(crate) fn admit(cx: &Cx<'_>, comp: &Comp, size: (u32, u32), rate: FrameRate, total: u64, threads: Option<usize>, external: bool) {
    // A helper may still decline before its first submission. Wait for
    // readmission so software sees its own worker limit, never the helper's.
    if external || cx.output.format != OutputFormat::H264 || cx.output.h264_preset != H264Preset::Auto {
        return;
    }
    cx.h264_auto.get_or_init(|| {
        let workers = slices(size.1).min(threads.unwrap_or(usize::MAX)).max(1);
        let pixels = f64::from(size.0) * f64::from(size.1) * rate.as_f64();
        choose(scene(cx.job, comp, size), pixels, workers, cx.output.bitrate_kbps.max(100), total)
    });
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

    #[test]
    fn only_the_software_attempt_can_commit_a_choice_and_every_layer_matters() {
        use effectcraft_color::Label;
        use effectcraft_project::{ItemKind, Keyframe, LayerSource, Project, Solid, Value, build};
        use effectcraft_render::NoFootage;

        use crate::render_queue::{ColorDepth, OutputModule, RenderSettings};

        let mut project = Project::default();
        let rate = FrameRate::new(30, 1);
        let size = (1920, 1080);
        let mut comp = Comp::new(size.0, size.1, rate, rate.tick_of(90));
        let solid = Solid { color: [0.2, 0.5, 1.0], width: 128, height: 128, pixel_aspect: 1.0 };
        let item = project.add_item("Card", Label::Red, None, ItemKind::Solid(solid));
        let layer = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (128, 128), None);
        let mut title = build::layer(&mut project, &comp, "Title", LayerSource::Text, size, None);
        title.in_point = rate.tick_of(89);
        comp.layers.push(layer);
        let id = project.add_item("Movie", Label::Sandstone, None, ItemKind::Comp(comp.into()));
        let pick = |project: &Project, color_depth, channels| {
            let job = Job {
                project,
                footage: &NoFootage,
                expr: None,
                accel: None,
                comp: id,
                settings: &RenderSettings { color_depth, ..Default::default() },
                output: &OutputModule { h264_preset: H264Preset::Auto, bitrate_kbps: 10_000, channels, ..Default::default() },
                path: "unused.mp4",
                sink: None,
                nested_switches: true,
                options: Default::default(),
            };
            let cx = Cx::new(&job);
            let comp = cx.comp().unwrap();
            admit(&cx, comp, size, rate, 90, Some(1), true);
            assert!(cx.h264_auto.get().is_none());
            admit(&cx, comp, size, rate, 90, Some(1), false);
            cx.h264_preset()
        };
        let rgb = |project: &Project| pick(project, ColorDepth::Bpc8, Channels::Rgb);
        assert_eq!(rgb(&project), H264Preset::Speed);
        assert_eq!(pick(&project, ColorDepth::Bpc16, Channels::Rgb), H264Preset::Balanced);
        assert_eq!(pick(&project, ColorDepth::Bpc8, Channels::Alpha), H264Preset::Balanced);
        let mut changed = project.clone();
        changed.comp_mut(id).unwrap().width -= 1;
        assert_eq!(rgb(&changed), H264Preset::Balanced);
        let mut changed = project.clone();
        changed.comp_mut(id).unwrap().layers[0].props.prop_mut("transform/position").unwrap().keys =
            vec![Keyframe::new(rate.tick_of(0), Value::Vec3([64.0, 64.0, 0.0])), Keyframe::new(rate.tick_of(89), Value::Vec3([256.0, 64.0, 0.0]))];
        assert_eq!(rgb(&changed), H264Preset::Balanced);
        project.comp_mut(id).unwrap().layers.push(title);
        assert_eq!(rgb(&project), H264Preset::Balanced);
    }
}
