//! Original generated solids, a single red exposure on blue. Read back
//! through the media importer after closing both the encoder and the mux.

use std::sync::atomic::Ordering;

use effectcraft_color::Label;
use effectcraft_media::MediaPool;
use effectcraft_project::render_queue::{AudioOutput, CodecProfile, OutputFormat, OutputModule, RateControlMode, RenderSettings, TimeSpan, WebmVideoCodec};
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, Project, Solid, build};
use effectcraft_render::{NoFootage, disk_cache::DiskCache, passes::block_on};
use effectcraft_time::FrameRate;

use crate::{Fanout, Job, JobOptions, export_with_setup, kept::RateReuse};

fn pulse() -> (Project, ItemId) {
    let mut project = Project::default();
    let rate = FrameRate::new(10, 1);
    let mut comp = Comp::new(32, 32, rate, rate.tick_of(13));
    comp.background = [0.0, 0.0, 1.0];
    let solid = Solid { width: 32, height: 32, color: [1.0, 0.0, 0.0], pixel_aspect: 1.0 };
    let item = project.add_item("Red", Label::Red, None, ItemKind::Solid(solid));
    let mut layer = build::layer(&mut project, &comp, "Red", LayerSource::Solid { item }, (32, 32), None);
    layer.in_point = rate.tick_of(4);
    layer.out_point = rate.tick_of(5);
    comp.layers.push(layer);
    let id = project.add_item("Pulse", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    (project, id)
}

#[test]
fn held_movies_survive_cache_replay_and_seeks_across_a_one_frame_pulse() {
    let (project, comp) = pulse();
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let frames = settings.frame_count(project.comp(comp).unwrap());
    for (format, name) in [(OutputFormat::Av1, "pulse.mp4"), (OutputFormat::WebM, "pulse.webm")] {
        let dir = tempfile::tempdir().unwrap();
        let cache = DiskCache::open(dir.path().join("cache"), 1 << 24).unwrap();
        let path = dir.path().join(name);
        let mut output = OutputModule::for_format(format);
        output.webm_codec = WebmVideoCodec::Av1;
        output.codec.profile = CodecProfile::Main;
        output.codec.rate_control = RateControlMode::Quality;
        output.audio = AudioOutput::Off;
        output.keyframe_interval = 6;
        let job = Job {
            project: &project,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp,
            settings: &settings,
            output: &output,
            path: path.to_str().unwrap(),
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: true, kept: Some(&cache), ..Default::default() },
        };
        for warm in [false, true] {
            let mut skips = 0;
            let report = block_on(export_with_setup(
                &job,
                &mut |_| true,
                RateReuse::Whole,
                false,
                Fanout::default(),
                |cx| cx.av1_displays = Some(Default::default()),
                |cx| skips = cx.av1_displays.as_ref().unwrap().load(Ordering::Relaxed),
            ))
            .unwrap();
            cache.flush();
            assert_eq!(report.frames, frames);
            assert_eq!(report.timing.reused_frames, if warm { frames } else { 0 });
            assert_eq!(skips > 0, !warm, "cached packets must not count as fresh encoder skips");
            let movie = effectcraft_media::probe(&path).unwrap();
            let pool = MediaPool::new();
            for k in (0..frames).chain([12, 4, 3, 5, 6, 11, 0]) {
                let image = pool.frame_at(&movie, movie.frame_rate.tick_of(k as i64)).unwrap();
                let pixel = image.data[image.idx(16, 16)];
                assert_eq!(pixel[0] > pixel[2], k == 4, "{name} warm={warm} frame={k} pixel={pixel:?}");
            }
        }
    }
}
