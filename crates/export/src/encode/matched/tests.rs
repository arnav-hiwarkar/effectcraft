use std::fs::File;

use craft_media::isobmff::open;
use effectcraft_project::render_queue::{AudioOutput, OutputModule, RenderSettings, TimeSpan};
use effectcraft_project::{ItemKind, Keyframe, Project, Solid, Value, build};
use effectcraft_render::{NoFootage, passes::block_on};
use effectcraft_time::FrameRate;

use super::*;
use crate::{ExportError, Job, JobOptions, export_even_groups_async};

const RATE: FrameRate = FrameRate::FPS_29_97;
const FRAMES: u64 = 32;
const GROUP: u32 = 4;

// Original generated card. Every boundary and the last picture match,
// even in the negative case. Only a late interior position distinguishes it.
fn with_card(changed: bool, run: impl FnOnce(Job<'_>)) {
    let mut project = Project::default();
    let mut comp = Comp::new(64, 48, RATE, RATE.tick_of(FRAMES as i64));
    let solid = Solid { color: [0.8, 0.1, 0.4], width: 16, height: 16, pixel_aspect: 1.0 };
    let item = project.add_item("Card", Default::default(), None, ItemKind::Solid(solid));
    let mut layer = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (16, 16), None);
    layer.props.prop_mut("transform/position").unwrap().keys = (0..FRAMES)
        .map(|i| {
            let x = if changed && i == FRAMES - 2 { 24.0 } else { [12.0, 32.0, 52.0, 32.0][i as usize % 4] };
            Keyframe::new(RATE.tick_of(i as i64), Value::Vec3([x, 24.0, 0.0]))
        })
        .collect();
    comp.layers.push(layer);
    let id = project.add_item("Loop", Default::default(), None, ItemKind::Comp(comp.into()));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("loop.mp4");
    let output = OutputModule {
        h264_preset: H264Preset::Auto,
        keyframe_interval: GROUP,
        audio: AudioOutput::Off,
        ..OutputModule::for_format(OutputFormat::H264)
    };
    run(Job {
        project: &project,
        footage: &NoFootage,
        expr: None,
        accel: None,
        comp: id,
        settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
        output: &output,
        path: path.to_str().unwrap(),
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    });
}

fn decode(path: &str) -> Vec<Picture> {
    let file = File::open(path).unwrap();
    let movie = open(&file).unwrap();
    let track = &movie.tracks[0];
    assert_eq!(track.samples.len() as u64, FRAMES);
    assert_eq!(i64::from(track.timescale), RATE.num);
    assert_eq!(movie.duration * RATE.num as u64, FRAMES * RATE.den as u64 * u64::from(movie.timescale));
    let CodecConfig::Avc(config) = &track.entries[0].codec else { panic!("expected AVC") };
    let mut decoder = Decoder::with_threads(1);
    decoder.configure_avcc(&config.to_bytes()).unwrap();
    let mut displayed = Vec::new();
    for (i, sample) in track.samples.iter().enumerate() {
        assert_eq!(sample.is_sync, i.is_multiple_of(GROUP as usize));
        assert_eq!(sample.dts, i as i64 * RATE.den);
        let bytes = movie.read_sample(&file, 0, i).unwrap();
        displayed.extend(decoder.decode(&bytes, sample.pts + track.edit_offset).unwrap());
    }
    displayed.extend(decoder.flush());
    assert!(decoder.take_error().is_none());
    assert_eq!(displayed.len() as u64, FRAMES);
    for (i, picture) in displayed.iter().enumerate() {
        assert_eq!(picture.pts, i as i64 * RATE.den);
        assert!(!picture.draft);
        assert_eq!((picture.width, picture.height), (64, 48));
    }
    displayed
}

#[test]
fn queue_replay_matches_fresh_balanced_in_display_order_through_the_final_edit() {
    with_card(false, |job| {
        let mut done = 0;
        let report = block_on(export_even_groups_async(&job, &mut |p| {
            assert!(p.done >= done);
            done = p.done;
            true
        }))
        .unwrap();
        assert_eq!((done, report.frames), (FRAMES, FRAMES));
        let replay = report.timing.packet_replay.unwrap();
        assert_eq!(replay.planned_frames, FRAMES - u64::from(GROUP));
        assert_eq!(replay.muxed_frames, replay.planned_frames);
        assert_eq!(report.timing.reused_frames, 0);
        assert!(report.timing.encoder.contains("moving graphics loop"));
        let actual = decode(job.path);

        let baseline = OutputModule { h264_preset: H264Preset::Balanced, ..job.output.clone() };
        let fixed = Job { output: &baseline, ..job };
        let ordinary = block_on(export_even_groups_async(&fixed, &mut |_| true)).unwrap();
        assert!(ordinary.timing.packet_replay.is_none());
        let expected = decode(fixed.path);
        assert_ne!(expected[0].y, expected[1].y);
        for (a, b) in actual.iter().zip(expected) {
            assert!(plane_equal((&a.y, a.y_stride), (&b.y, b.y_stride), 64, 48));
            assert!(plane_equal((&a.u, a.uv_stride), (&b.u, b.uv_stride), 32, 24));
            assert!(plane_equal((&a.v, a.uv_stride), (&b.v, b.uv_stride), 32, 24));
        }
    });
}

#[test]
fn comparison_decodes_both_copies_even_when_the_timing_gate_would_skip_it() {
    with_card(false, |job| {
        let mut cx = Cx::new(&job);
        cx.even_groups = true;
        let comp = cx.comp().unwrap();
        let setup = super::super::prepare_movie(&cx, comp, 64, 48, FRAMES, false).unwrap();
        let mut room = PACKET_LIMIT;
        let proof = repeated(&cx, FRAMES, u64::from(GROUP)).unwrap();
        let mut frames = block_on(pictures(&cx, comp, &setup, proof)).unwrap();
        let baseline = Trial::encode(&cx, &setup, &frames, H264Preset::Balanced, &mut room).unwrap();
        assert_eq!(identical(&cx, &setup, [&baseline; 2], [&baseline; 2]), Some(true));
        frames.swap(0, 1);
        let changed = Trial::encode(&cx, &setup, &frames, H264Preset::Speed, &mut room).unwrap();
        assert_eq!(identical(&cx, &setup, [&baseline; 2], [&changed; 2]), Some(false));
        let different = Trial::encode(&cx, &setup, &frames, H264Preset::Balanced, &mut room).unwrap();
        assert!(baseline.compatible(&different));
        assert_eq!(identical(&cx, &setup, [&baseline; 2], [&baseline, &different]), Some(false));
        assert_eq!(identical(&cx, &setup, [&different, &baseline], [&different, &baseline]), Some(true));
    });
}

#[test]
fn late_edit_and_insufficient_memory_keep_the_ordinary_encoder() {
    for changed in [false, true] {
        with_card(changed, |mut job| {
            let cx = Cx::new(&job);
            let k = u64::from(GROUP);
            assert_eq!(repeated(&cx, FRAMES, k).is_some(), !changed);
            assert!(repeated(&cx, FRAMES + 1, k).is_none());
            drop(cx);
            if !changed {
                job.options.cache_budget = Some(1);
            }
            let report = block_on(export_even_groups_async(&job, &mut |_| true)).unwrap();
            assert!(report.timing.packet_replay.is_none());
            assert!(report.timing.encoder.contains("Auto chose Balanced"));
            let frames = decode(job.path);
            assert_eq!(frames[2].y != frames[FRAMES as usize - 2].y, changed);
        });
    }
}

#[test]
fn cancelling_a_replay_preserves_the_previous_delivery() {
    with_card(false, |job| {
        std::fs::write(job.path, b"previous movie").unwrap();
        let result = block_on(export_even_groups_async(&job, &mut |p| p.done == 0));
        assert!(matches!(result, Err(ExportError::Cancelled)));
        assert_eq!(std::fs::read(job.path).unwrap(), b"previous movie");
    });
}

#[test]
fn stride_padding_is_irrelevant_but_one_missing_or_changed_chroma_sample_is_not() {
    let reference = (&[1, 2, 3, 4][..], 2);
    assert!(plane_equal(reference, (&[1, 2, 99, 3, 4], 3), 2, 2));
    assert!(!plane_equal(reference, (&[1, 2, 99, 3, 5], 3), 2, 2));
    assert!(!plane_equal(reference, (&[1, 2, 99, 3], 3), 2, 2));
}

#[test]
fn neither_a_bigger_fast_group_nor_a_smaller_slow_group_can_win() {
    let base = (1000, Duration::from_millis(10));
    let candidate = |bytes, ms| worth_it(base, (bytes, Duration::from_millis(ms)));
    assert!(candidate(1000, 5));
    assert!(candidate(800, 10));
    assert!(!candidate(1001, 5));
    assert!(!candidate(800, 11));
    assert!(!candidate(999, 9));
    assert!(!candidate(800, 0));
}

#[test]
fn search_budget_depends_on_the_number_of_groups_actually_avoided() {
    let base = Duration::from_millis(100);
    let extra = Duration::from_millis(140);
    assert!(!search_fits(base * 7, extra));
    assert!(search_fits(base * 15, extra));
    assert!(!search_fits(base * 15, extra * 2));
}
