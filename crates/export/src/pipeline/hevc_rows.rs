//! An original generated two-card scene. Compare actual software MP4
//! exports so losing the admission call cannot look like a successful test.
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use craft_media::isobmff::{TrackKind, open};
use effectcraft_project::render_queue::{AudioOutput, CodecProfile, OutputFormat, OutputModule, RenderSettings, TimeSpan};
use effectcraft_project::{BitDepth, Comp, ItemKind, LayerSource, Project, Solid, Value, build};
use effectcraft_render::{NoFootage, passes::block_on};
use effectcraft_time::FrameRate;

use crate::{Fanout, Job, JobOptions, export_with_setup, kept::RateReuse};

#[test]
fn builtin_hevc_takes_rows_and_preserves_packets_and_timing() {
    let mut project = Project::default();
    project.settings.bit_depth = BitDepth::Bpc8;
    let rate = FrameRate::FPS_25;
    let mut comp = Comp::new(514, 64, rate, rate.tick_of(4));
    comp.background = [0.1, 0.3, 0.7];
    for x in [21.5, 491.25] {
        let solid = Solid { width: 23, height: 11, color: [0.97, 0.21, 0.0], pixel_aspect: 1.0 };
        let item = project.add_item("Card", Default::default(), None, ItemKind::Solid(solid));
        let mut layer = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (23, 11), None);
        layer.props.prop_mut("transform/position").unwrap().value = Value::Vec3([x, 31.5, 0.0]);
        layer.props.prop_mut("transform/opacity").unwrap().value = Value::Scalar(69.0);
        if x > 256.0 {
            layer.out_point = rate.tick_of(2);
        }
        comp.layers.push(layer);
    }
    let comp = project.add_item("Cards", Default::default(), None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let dir = tempfile::tempdir().unwrap();
    for profile in [CodecProfile::Main, CodecProfile::Main10] {
        let mut output = OutputModule::for_format(OutputFormat::Hevc);
        output.codec.profile = profile;
        output.audio = AudioOutput::Off;
        let run = |disabled: bool| {
            let path = dir.path().join(format!("{profile:?}-{disabled}.mp4"));
            let job = Job {
                project: &project,
                comp,
                settings: &settings,
                output: &output,
                path: path.to_str().unwrap(),
                expr: None,
                footage: &NoFootage,
                accel: None,
                nested_switches: true,
                sink: None,
                options: JobOptions { strict_footage: true, ..Default::default() },
            };
            let mut hits = None;
            let report = block_on(export_with_setup(
                &job,
                &mut |_| true,
                RateReuse::Whole,
                false,
                Fanout::default(),
                |cx| {
                    // Simulate an explicit opt-out or an unset switch without
                    // mutating process state. Only movie_attempt may opt in.
                    cx.cpu_sink = false;
                    cx.hevc_rows = if disabled { OnceLock::from(false) } else { OnceLock::new() };
                    cx.hevc_vfr = None;
                    cx.sparse_tiles = false;
                    cx.exact_holds = false;
                },
                |cx| hits = Some(cx.packed_row_frames.load(Ordering::Relaxed)),
            ))
            .unwrap();
            assert_eq!(hits.unwrap() > 0, !disabled);
            assert_eq!(report.timing.encoder.contains("direct CPU row packs"), !disabled);
            let file = std::fs::File::open(&path).unwrap();
            let movie = open(&file).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            let video = movie.tracks.iter().find(|t| t.kind == TrackKind::Video).unwrap();
            assert_eq!(video.samples.len(), 4);
            let packets = video
                .samples
                .iter()
                .map(|sample| {
                    let data = &bytes[sample.offset as usize..][..sample.size as usize];
                    (sample.pts, sample.dts, sample.duration, sample.is_sync, data.to_vec())
                })
                .collect::<Vec<_>>();
            (video.timescale, packets)
        };
        assert_eq!(run(false), run(true), "{profile:?}");
    }
}
