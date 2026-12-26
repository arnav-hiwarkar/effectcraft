//! Movie seams with a changing soundtrack and recurring pictures.
use std::path::Path;
use std::sync::Arc;

use craft_media::isobmff::{FourCc, TrackKind, open};
use effectcraft_media::MediaPool;
use effectcraft_project::render_queue::{AudioOutput, OutputFormat, OutputModule, RateControlMode, RenderSettings};
use effectcraft_project::{Comp, Footage, FootageKind, ItemId, ItemKind, LayerSource, Project, Proxy, Solid, build};
use effectcraft_raster::Image;
use effectcraft_render::FootageSource;
use effectcraft_time::{FrameRate, Tick};

use crate::{Cx, Job, JobOptions, export_with_setup, kept::RateReuse};

const RATE: FrameRate = FrameRate::FPS_29_97;
const GROUP: u32 = 3;
const FRAMES: u64 = 16;

// A sweep has a different phase and frequency at each appearance of the
// same picture. A periodic tone alone could hide a repeated block.
struct Sweep;

fn wave(index: i64, sr: u32) -> f32 {
    let t = index as f64 / f64::from(sr);
    0.45 * (std::f64::consts::TAU * t * (740.0 + 1400.0 * t)).sin() as f32
}

impl FootageSource for Sweep {
    fn frame(&self, _: ItemId, _: &Footage, _: Tick) -> Option<Arc<Image>> {
        panic!("audio-only layer requested a picture")
    }

    fn audio(&self, _: ItemId, _: &Footage, start: Tick, n: usize, sr: u32) -> Option<Vec<f32>> {
        let first = start.to_units_floor(i64::from(sr));
        Some((first..first + n as i64).flat_map(|i| [wave(i, sr); 2]).collect())
    }
}

fn scene() -> (Project, ItemId, ItemId) {
    let mut project = Project::default();
    let mut comp = Comp::new(64, 48, RATE, RATE.tick_of(1 + FRAMES as i64));
    comp.work_area = (RATE.tick_of(1), comp.duration);
    let solid = Solid { color: [0.9, 0.1, 0.2], width: 32, height: 32, pixel_aspect: 1.0 };
    let item = project.add_item("Pulse", Default::default(), None, ItemKind::Solid(solid));
    let mut pulse = build::layer(&mut project, &comp, "Pulse", LayerSource::Solid { item }, (32, 32), None);
    // A A A B A | tail. B differs only at its interior picture.
    (pulse.in_point, pulse.out_point) = (RATE.tick_of(11), RATE.tick_of(12));
    comp.layers.push(pulse);
    let sound = Footage { kind: FootageKind::Audio, duration: comp.duration, has_audio: true, has_video: false, ..Default::default() };
    let item = project.add_item("Sweep", Default::default(), None, ItemKind::Footage(sound));
    comp.layers.push(build::layer(&mut project, &comp, "Sweep", LayerSource::Footage { item }, (0, 0), None));
    let id = project.add_item("Movie", Default::default(), None, ItemKind::Comp(comp.into()));
    (project, id, item)
}

fn job<'a>(project: &'a Project, comp: ItemId, settings: &'a RenderSettings, output: &'a OutputModule, path: &'a str) -> Job<'a> {
    Job {
        project,
        comp,
        settings,
        output,
        path,
        footage: &Sweep,
        expr: None,
        accel: None,
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, cache_budget: Some(1 << 20), ..Default::default() },
    }
}

#[test]
fn avc_long_hold_keeps_one_seed_and_can_stop_inside_a_replay() {
    use effectcraft_project::render_queue::H264Preset;
    use effectcraft_render::passes::block_on;

    let (mut project, id, _) = scene();
    project.settings.gpu_acceleration = false;
    let comp = project.comp_mut(id).unwrap();
    comp.layers.truncate(1);
    comp.duration = RATE.tick_of(60 * i64::from(GROUP));
    comp.work_area = (Tick::ZERO, comp.duration);
    comp.layers[0].in_point = Tick::ZERO;
    comp.layers[0].out_point = comp.duration;
    let settings = RenderSettings::default();
    let mut output = OutputModule::for_format(OutputFormat::H264);
    output.h264_preset = H264Preset::Balanced;
    output.keyframe_interval = GROUP;
    output.audio = AudioOutput::Off;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hold.mp4");
    let j = job(&project, id, &settings, &output, path.to_str().unwrap());
    let encode = |progress: &mut dyn FnMut(&crate::Progress) -> bool| {
        block_on(export_with_setup(&j, progress, RateReuse::Whole, true, Default::default(), |cx| cx.splice_replay = true, |_| {}))
    };
    let mut stopped = 0;
    let cancelled = encode(&mut |p| {
        stopped = p.done;
        p.done <= u64::from(GROUP)
    });
    assert!(matches!(cancelled, Err(crate::ExportError::Cancelled)));
    assert_eq!(stopped, u64::from(GROUP) + 1);
    let report = encode(&mut |_| true).unwrap();
    let replay = report.timing.packet_replay.unwrap();
    assert_eq!(report.frames, settings.frame_count(project.comp(id).unwrap()));
    assert_eq!(report.frames - replay.muxed_frames, u64::from(GROUP));
    assert_eq!(replay.planned_frames, replay.muxed_frames);
    assert!(replay.first_miss.is_none());
}

#[test]
fn fixed_avc_groups_replay_between_edits_and_drain_a_singleton_tail() {
    use effectcraft_project::render_queue::H264Preset;
    use effectcraft_project::{Keyframe, Value};
    use effectcraft_render::{disk_cache::DiskCache, passes::block_on};

    // A B A C A | tail. All full groups have the same endpoints. A test
    // comparing only those would incorrectly replace both interior edits.
    let centers = [16, 24, 48, 16, 40, 48, 16, 24, 48, 16, 32, 48, 16, 24, 48, 32];
    let (mut project, id, _) = scene();
    project.settings.gpu_acceleration = false;
    let comp = project.comp_mut(id).unwrap();
    comp.layers.truncate(1);
    let layer = &mut comp.layers[0];
    (layer.in_point, layer.out_point) = comp.work_area;
    layer.props.prop_mut("transform/position").unwrap().keys = centers
        .iter()
        .enumerate()
        .map(|(i, &x)| Keyframe::new(RATE.tick_of(i as i64 + 1), Value::Vec3([f64::from(x), 24.0, 0.0])))
        .collect();
    let settings = RenderSettings::default();
    let dir = tempfile::tempdir().unwrap();
    for preset in [H264Preset::Speed, H264Preset::Balanced, H264Preset::Quality] {
        let mut output = OutputModule::for_format(OutputFormat::H264);
        output.h264_preset = preset;
        output.keyframe_interval = GROUP;
        output.audio = AudioOutput::Off;
        let disk = DiskCache::open(dir.path().join(format!("cache-{preset:?}")), 32 << 20).unwrap();
        let render = |name: &str, even, splice, cached: bool| {
            let path = dir.path().join(format!("{name}-{preset:?}.mp4"));
            let mut j = job(&project, id, &settings, &output, path.to_str().unwrap());
            j.options.kept = cached.then_some(disk.as_ref());
            let report = block_on(export_with_setup(&j, &mut |_| true, RateReuse::Whole, even, Default::default(), |cx| cx.splice_replay = splice, |_| {}))
                .unwrap();
            assert_eq!(report.frames, FRAMES);
            disk.flush();
            (std::fs::read(path).unwrap(), report.timing)
        };
        let (reference, plain) = render("fresh", true, false, false);
        assert!(plain.packet_replay.is_none());
        let (cold, timing) = render("cold", true, true, true);
        assert!(reference == cold, "{preset:?} changed a sample or the container clock");
        let receipt = timing.packet_replay.unwrap();
        assert_eq!(receipt.muxed_frames, 2 * u64::from(GROUP));
        assert_eq!(receipt.planned_frames, receipt.muxed_frames);
        assert_eq!(timing.reused_frames, 0);
        let movie = open(cold.as_slice()).unwrap();
        let [track] = movie.tracks.as_slice() else { panic!("expected one video track") };
        let mut shown: Vec<_> = track.samples.iter().map(|s| s.pts + track.edit_offset).collect();
        shown.sort_unstable();
        assert!(shown.into_iter().eq((0..FRAMES as i64).map(|i| i * RATE.den)));
        let (warm, timing) = render("warm", true, true, true);
        assert!(reference == warm);
        assert!(timing.reused_frames >= 3 * u64::from(GROUP));
        assert!(timing.packet_replay.is_none());
        assert!(render("continuous", false, true, false).1.packet_replay.is_none());
    }
}

#[test]
fn cold_hevc_seeks_cross_replayed_groups_and_the_fresh_tail() {
    use effectcraft_project::{Keyframe, Value};

    // Original solid motion, A A B A B | tail. The two groups have identical
    // endpoints. B starts at frame 6 but at offset 3 among freshly encoded
    // pictures. Only seeking to its middle distinguishes it from A.
    let centers = [16_u32, 24, 48, 16, 24, 48, 16, 40, 48, 16, 24, 48, 16, 40, 48, 32];
    let (mut project, id, _) = scene();
    project.settings.gpu_acceleration = false;
    let comp = project.comp_mut(id).unwrap();
    comp.background = [0.0, 0.0, 1.0];
    comp.layers.truncate(1);
    let layer = &mut comp.layers[0];
    (layer.in_point, layer.out_point) = comp.work_area;
    layer.props.prop_mut("transform/position").unwrap().keys = centers
        .iter()
        .enumerate()
        .map(|(i, &x)| Keyframe::new(RATE.tick_of(i as i64 + 1), Value::Vec3([f64::from(x), 24.0, 0.0])))
        .collect();

    assert_seeks(&project, id, centers.len(), false, |i, image| {
        let center = centers[i];
        // Check both edges against the authored pose, away from compression noise.
        for x in (4..64).step_by(8) {
            let pixel = image.data[image.idx(x, 24)];
            assert_eq!(pixel[0] > pixel[2] + 0.2, (center - 16..center + 16).contains(&x), "frame {i}, x={x}");
        }
    });
}

#[test]
fn hidden_matte_shutter_changes_only_between_centers_and_replays_from_the_right_timeline_group() {
    use effectcraft_color::BlendMode;
    use effectcraft_project::{Keyframe, MatteKind, TrackMatte, Value};

    let mut project = Project::default();
    project.settings.gpu_acceleration = false;
    let mut comp = Comp::new(64, 48, RATE, RATE.tick_of(1 + FRAMES as i64));
    comp.work_area = (RATE.tick_of(1), comp.duration);
    comp.enable_motion_blur = true;
    comp.shutter_angle = 270.0;
    comp.shutter_phase = 0.0;
    let mut solid = |name: &str, color, width| {
        let solid = Solid { color, width, height: 48, pixel_aspect: 1.0 };
        let item = project.add_item(name, Default::default(), None, ItemKind::Solid(solid));
        build::layer(&mut project, &comp, name, LayerSource::Solid { item }, (width, 48), None)
    };
    let mut matte = solid("Aperture", [1.0; 3], 16);
    let mut ink = solid("Ink", [1.0, 0.0, 0.0], 64);
    let base = solid("Base", [0.0, 0.0, 0.4], 64);
    matte.switches.video = false;
    matte.switches.motion_blur = true;
    ink.track_matte = Some(TrackMatte { layer: matte.id, kind: MatteKind::Alpha });
    ink.blend_mode = BlendMode::Screen;
    ink.preserve_transparency = true;

    // A A B A B | tail. Every frame center is x=32. Only the interior
    // exposure moves, with equal travel and sample count in both directions.
    // The second B needs timeline 6, not its fresh packet offset 3.
    let moves = [16.0, 16.0, 48.0, 16.0, 48.0];
    let hold = |t, x| Keyframe::new(Tick(t), Value::Vec3([x, 24.0, 0.0])).hold();
    let mut keys = vec![hold(0, 32.0)];
    for (g, &x) in moves.iter().enumerate() {
        let at = RATE.tick_of(2 + g as i64 * i64::from(GROUP)).0;
        let frame = RATE.tick_of(1).0;
        keys.extend([hold(at + frame / 8, x), hold(at + 5 * frame / 8, 32.0)]);
    }
    matte.props.prop_mut("transform/position").unwrap().keys = keys;
    comp.layers.extend([matte, ink, base]);
    let id = project.add_item("Exposure", Default::default(), None, ItemKind::Comp(comp.into()));
    assert_seeks(&project, id, FRAMES as usize, false, |i, image| {
        if i % GROUP as usize == 1 {
            let left = image.data[image.idx(16, 24)][0];
            let right = image.data[image.idx(48, 24)][0];
            let contrast = if moves[i / GROUP as usize] < 32.0 { left - right } else { right - left };
            assert!(contrast > 0.2, "exposure at frame {i}: left {left}, right {right}");
        }
    });

    // With the output shutter disabled the intermediate poses disappear.
    // Trimming the hidden provider must still invalidate the affected groups.
    let settings = RenderSettings { motion_blur: false, ..Default::default() };
    let output = OutputModule::for_format(OutputFormat::Hevc);
    let destinations = |project: &Project| {
        let job = job(project, id, &settings, &output, "matte.mp4");
        let mut cx = Cx::new(&job);
        cx.exact_holds = false;
        let comp = cx.comp().unwrap();
        assert!(super::image_period(&cx, comp, FRAMES, 1 << 20).is_none());
        super::plan(&cx, comp, FRAMES, GROUP, true, 1 << 20).unwrap_or_default().iter().map(|h| h.at).collect::<Vec<_>>()
    };
    assert_eq!(destinations(&project), [3, 6, 9, 12]);
    project.comp_mut(id).unwrap().layers[0].out_point = RATE.tick_of(11);
    assert_eq!(destinations(&project), [3, 6]);
    project.comp_mut(id).unwrap().layers[1].blend_mode = BlendMode::Dissolve;
    assert!(destinations(&project).is_empty());
}

#[test]
fn deep_card_stack_seeks_keep_the_cut_and_the_fresh_singleton() {
    let mut project = Project::default();
    project.settings.gpu_acceleration = false;
    let mut comp = Comp::new(64, 48, RATE, RATE.tick_of(1 + FRAMES as i64));
    comp.work_area = (RATE.tick_of(1), comp.duration);
    let cut = 3 * u64::from(GROUP);
    // A A A B B | tail. Switch the top card on for B only.
    for i in 0..32 {
        let color = if i == 0 { [0.9, 0.1, 0.1] } else { [0.1, 0.1, 0.9] };
        let solid = Solid { color, width: 32, height: 32, pixel_aspect: 1.0 };
        let item = project.add_item("Card", Default::default(), None, ItemKind::Solid(solid));
        let mut card = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (32, 32), None);
        if i == 0 {
            card.in_point = RATE.tick_of(1 + cut as i64);
            card.out_point = RATE.tick_of(FRAMES as i64);
        }
        comp.layers.push(card);
    }
    let id = project.add_item("Cards", Default::default(), None, ItemKind::Comp(comp.into()));
    assert_seeks(&project, id, FRAMES as usize, true, |i, image| {
        let px = image.data[image.idx(32, 24)];
        assert_eq!(px[0] > px[2], (cut..FRAMES - 1).contains(&(i as u64)), "card at frame {i}");
    });
}

#[test]
fn long_holds_stop_at_a_last_sample_pulse_a_returning_ramp_and_a_trim() {
    use effectcraft_project::{Keyframe, Value};

    let (mut project, id, _) = scene();
    let k = 60_u64;
    let total = 100 * k + 2;
    let time = |i: u64| RATE.tick_of(11 + i as i64);
    let comp = project.comp_mut(id).unwrap();
    comp.duration = time(total);
    comp.work_area = (time(0), comp.duration);
    let layer = &mut comp.layers[0];
    layer.in_point = time(0);
    layer.out_point = time(90 * k + 1);
    let start = RATE.tick_of(7);
    layer.start_time = start;
    let opacity = |i, percent| Keyframe::new(time(i) - start, Value::Scalar(percent)).hold();
    layer.props.prop_mut("transform/opacity").unwrap().keys = vec![opacity(0, 100.0), opacity(71 * k - 1, 0.0), opacity(71 * k, 100.0)];
    let pose = |i, x| Keyframe::new(time(i) - start, Value::Vec3([x, 24.0, 0.0]));
    layer.props.prop_mut("transform/position").unwrap().keys =
        vec![pose(0, 32.0).hold(), pose(80 * k, 32.0), pose(80 * k + k / 2, 52.0), pose(81 * k - 1, 32.0)];

    let settings = RenderSettings::default();
    let output = OutputModule::for_format(OutputFormat::Hevc);
    let job = job(&project, id, &settings, &output, "spans.mp4");
    let mut cx = Cx::new(&job);
    let plan = |cx: &Cx<'_>, room| super::plan(cx, cx.comp().unwrap(), total, k as u32, true, room);
    cx.exact_holds = false;
    assert!(plan(&cx, 1 << 20).is_none());
    cx.exact_holds = true;
    assert!(plan(&cx, 1).is_none());
    let hits = plan(&cx, 1 << 20).unwrap();
    let fresh = [0, 70, 71, 80, 81, 90, 91];
    let mut actual = hits.iter();
    for group in 0..100 {
        if fresh.contains(&group) {
            continue;
        }
        let hit = actual.next().unwrap();
        assert_eq!(hit.at, group * k);
        let captured = fresh.partition_point(|&g| g < group) * k as usize;
        assert_eq!((hit.source, hit.captured), (captured - k as usize, captured));
    }
    assert!(actual.next().is_none(), "tail cannot supply or consume a full group");
}

fn assert_seeks(project: &Project, id: ItemId, frames: usize, exact_holds: bool, verify: impl Fn(usize, &Image)) {
    let dir = tempfile::tempdir().unwrap();
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    output.keyframe_interval = GROUP;
    output.audio = AudioOutput::Off;
    let settings = RenderSettings::default();
    let encode = |splice: bool| {
        let path = dir.path().join(format!("seek-{splice}.mp4"));
        let job = job(project, id, &settings, &output, path.to_str().unwrap());
        let report = effectcraft_render::passes::block_on(export_with_setup(
            &job,
            &mut |_| true,
            RateReuse::Whole,
            false,
            Default::default(),
            |cx| {
                cx.exact_holds = exact_holds;
                cx.splice_replay = splice;
            },
            |cx| {
                let hits = splice.then_some(3 * u64::from(GROUP));
                assert_eq!(cx.replay_plan.get().copied(), hits);
                assert_eq!(cx.replay_written.load(std::sync::atomic::Ordering::Relaxed), hits.unwrap_or_default());
            },
        ))
        .unwrap();
        assert_eq!(report.frames, FRAMES);
        let bytes = std::fs::read(&path).unwrap();
        let movie = open(bytes.as_slice()).unwrap();
        let [track] = movie.tracks.as_slice() else { panic!("expected video only") };
        assert_eq!(i64::from(track.timescale), RATE.num);
        assert_eq!(track.samples.len(), frames);
        for (i, s) in track.samples.iter().enumerate() {
            assert_eq!(s.is_sync, i.is_multiple_of(GROUP as usize), "splice={splice} sync at {i}");
            assert_eq!(s.pts + track.edit_offset, i as i64 * RATE.den, "splice={splice} PTS at {i}");
            assert_eq!(i64::from(s.duration), RATE.den);
        }
        effectcraft_media::probe(&path).unwrap()
    };
    let fresh = encode(false);
    let replay = encode(true);
    let reference = MediaPool::new();
    let forward = MediaPool::new();
    let mut expected = Vec::new();
    for i in 0..frames {
        let t = RATE.tick_of(i as i64);
        let image = reference.frame_at(&fresh, t).unwrap();
        verify(i, &image);
        assert!(forward.frame_at(&replay, t).unwrap() == image, "forward frame {i}");
        expected.push(image);
    }
    // Each request starts with an empty pool. A previous sequential pass
    // must not satisfy the seek from cache. Step forward over each seam,
    // then jump back one group to the same phase in a different context.
    for start in (0..expected.len()).rev() {
        let cold = MediaPool::new();
        let next = (start + 1 < expected.len()).then_some(start + 1);
        for i in [Some(start), next, start.checked_sub(GROUP as usize)].into_iter().flatten() {
            let actual = cold.frame_at(&replay, RATE.tick_of(i as i64)).unwrap();
            assert!(actual == expected[i], "cold seek to {start}, decoded frame {i}");
        }
    }
}

#[test]
fn sound_cannot_hide_picture_dependencies() {
    let (project, id, item) = scene();
    let settings = RenderSettings::default();
    let eligible = |p: &Project| {
        let output = OutputModule::for_format(OutputFormat::Hevc);
        let hevc = job(p, id, &settings, &output, "test.mp4");
        let splice = crate::cert::ExactBatch::for_splice(&Cx::new(&hevc), &[0, 3]).is_some();
        let output = OutputModule::for_format(OutputFormat::H264);
        let avc = job(p, id, &settings, &output, "avc.mp4");
        let pictures = crate::cert::ExactBatch::for_avc_movie(&Cx::new(&avc), None, &[0, 3]).is_some();
        assert_eq!(splice, pictures);
        splice
    };
    assert!(eligible(&project));
    let mut solo = project.clone();
    solo.comp_mut(id).unwrap().layers[1].switches.solo = true;
    assert!(!eligible(&solo));
    let mut video = project.clone();
    let ItemKind::Footage(f) = &mut video.items.get_mut(&item).unwrap().kind else { panic!() };
    f.has_video = true;
    let footage = f.clone();
    assert!(!eligible(&video));
    let mut proxy = project;
    proxy.items.get_mut(&item).unwrap().proxy = Some(Box::new(Proxy { footage, enabled: true }));
    assert!(!eligible(&proxy));
}

// Rational, absolute positions. Rounding a group's duration repeatedly
// would drift even if every packet were otherwise valid.
fn boundary(frame: i64, sr: u32) -> i64 {
    frame * RATE.den * i64::from(sr) / RATE.num
}

fn render(path: &Path, sr: u32, splice: bool, format: OutputFormat) -> (Vec<Vec<u8>>, Vec<f32>) {
    let (project, id, _) = scene();
    let mut output = OutputModule::for_format(format);
    output.codec.rate_control = RateControlMode::Quality;
    output.keyframe_interval = GROUP;
    output.audio = AudioOutput::On;
    output.audio_sample_rate = sr;
    let settings = RenderSettings::default();
    let job = job(&project, id, &settings, &output, path.to_str().unwrap());
    let report = effectcraft_render::passes::block_on(export_with_setup(
        &job,
        &mut |_| true,
        RateReuse::Whole,
        false,
        Default::default(),
        |cx| {
            cx.exact_holds = true;
            cx.splice_replay = splice;
            cx.av1_displays = None;
        },
        |_| {},
    ))
    .unwrap();
    assert!(report.audio);
    assert_eq!(report.frames, FRAMES);
    if splice {
        let replay = report.timing.packet_replay.unwrap();
        assert_eq!(replay.planned_frames, 3 * u64::from(GROUP));
        assert_eq!(replay.muxed_frames, replay.planned_frames);
        assert!(replay.first_miss.is_none());
        assert!(report.timing.encoder.contains("planned 9 frames, muxed 9"), "{}", report.timing.encoder);
    } else {
        assert!(report.timing.packet_replay.is_none());
        assert!(!report.timing.encoder.contains("in-movie replay"));
    }

    audio_track(path, sr)
}

fn audio_track(path: &Path, sr: u32) -> (Vec<Vec<u8>>, Vec<f32>) {
    let samples = boundary(1 + FRAMES as i64, sr) - boundary(1, sr);
    let bytes = std::fs::read(path).unwrap();
    let movie = open(bytes.as_slice()).unwrap();
    let track = movie.tracks.iter().find(|t| t.kind == TrackKind::Audio).unwrap();
    assert_eq!(track.timescale, sr);
    let [edit] = track.edits.as_slice() else { panic!("expected one continuous audio edit") };
    let packet = craft_audio::aac::FRAME_LEN as u64;
    assert_eq!(edit.media_time, packet as i64);
    assert_eq!(edit.media_rate, 1 << 16);
    assert_eq!(edit.segment_duration * u64::from(sr), samples as u64 * u64::from(movie.timescale));
    assert_eq!(track.samples.len() as u64, 1 + (samples as u64).div_ceil(packet));
    let roll = track.sample_groups.iter().find(|g| g.grouping_type == FourCc(*b"roll")).unwrap();
    assert_eq!(roll.runs, [(track.samples.len() as u32, 1)]);
    assert_eq!(roll.descriptions, [(-1i16).to_be_bytes().to_vec()]);
    let packets = track
        .samples
        .iter()
        .enumerate()
        .map(|(i, s)| {
            assert_eq!(s.pts, (i as u64 * packet) as i64);
            assert_eq!(u64::from(s.duration), packet);
            bytes[s.offset as usize..][..s.size as usize].to_vec()
        })
        .collect();
    let footage = effectcraft_media::probe(path).unwrap();
    let pcm = MediaPool::new().try_audio_samples(&footage, Tick::ZERO, samples as usize, sr).unwrap();
    assert_eq!(pcm.len(), samples as usize * 2);
    (packets, pcm)
}

#[test]
fn continuous_avc_shares_a_returning_picture_without_repeating_the_sweep() {
    use effectcraft_raster::yuv::Yuv420;
    use effectcraft_render::passes::block_on;

    use crate::encode::Input;
    use crate::pipeline::Held;

    let (mut project, id, _) = scene();
    project.settings.gpu_acceleration = false;
    let settings = RenderSettings::default();
    let mut output = OutputModule::for_format(OutputFormat::H264);
    output.audio = AudioOutput::On;
    output.audio_sample_rate = 48_000;
    let j = job(&project, id, &settings, &output, "movie.mp4");
    let mut cx = Cx::new(&j);
    cx.exact_holds = false;
    cx.avc_recurrence = true;
    let comp = cx.comp().unwrap();
    let size = (effectcraft_project::render_queue::Channels::Rgb, comp.width, comp.height);
    let pictures = block_on(cx.movie_frames(comp, (0..FRAMES).collect(), &Held::new(), size, Input::Yuv420(Yuv420::default())));
    assert_eq!(pictures.len() as u64, FRAMES);
    assert!(Arc::ptr_eq(&pictures[0], pictures.last().unwrap()));
    assert!(pictures.iter().any(|p| !Arc::ptr_eq(p, &pictures[0])));

    let dir = tempfile::tempdir().unwrap();
    let render = |enabled| {
        let path = dir.path().join(format!("avc-{enabled}.mp4"));
        let j = job(&project, id, &settings, &output, path.to_str().unwrap());
        let report = block_on(export_with_setup(
            &j,
            &mut |_| true,
            RateReuse::Whole,
            false,
            Default::default(),
            |cx| {
                cx.exact_holds = false;
                cx.avc_recurrence = enabled;
            },
            |_| {},
        ))
        .unwrap();
        assert!(report.audio && report.timing.packet_replay.is_none());
        assert_eq!(report.frames, FRAMES);
        let bytes = std::fs::read(&path).unwrap();
        let movie = open(bytes.as_slice()).unwrap();
        let track = movie.tracks.iter().find(|t| t.kind == TrackKind::Video).unwrap();
        let video = track
            .samples
            .iter()
            .map(|s| (s.pts, s.duration, s.is_sync, bytes[s.offset as usize..][..s.size as usize].to_vec()))
            .collect::<Vec<_>>();
        (track.timescale, track.edit_offset, video, audio_track(&path, 48_000))
    };
    assert!(render(false) == render(true), "AVC samples, presentation times or live audio changed");
}

#[test]
fn matched_h264_replays_only_pictures_over_a_changing_soundtrack() {
    use effectcraft_project::render_queue::H264Preset;

    let (mut project, id, _) = scene();
    let comp = project.comp_mut(id).unwrap();
    let layer = &mut comp.layers[0];
    (layer.in_point, layer.out_point) = comp.work_area;
    let dir = tempfile::tempdir().unwrap();
    let settings = RenderSettings::default();
    let disk = effectcraft_render::disk_cache::DiskCache::open(dir.path().join("h264-cache"), 32 << 20).unwrap();
    let run = |h264_preset, cached| {
        let path = dir.path().join(format!("{h264_preset:?}-{cached}.mp4"));
        let output = OutputModule {
            h264_preset,
            keyframe_interval: 2,
            audio: AudioOutput::On,
            audio_sample_rate: 44_100,
            ..OutputModule::for_format(OutputFormat::H264)
        };
        let mut job = job(&project, id, &settings, &output, path.to_str().unwrap());
        job.options.cache_budget = None;
        if cached {
            job.options.kept = Some(disk.as_ref());
        }
        let report = effectcraft_render::passes::block_on(crate::export_even_groups_async(&job, &mut |_| true)).unwrap();
        assert_eq!(report.timing.reused_frames, 0);
        assert!(report.audio);
        assert_eq!(report.frames, FRAMES);
        assert_eq!(report.timing.packet_replay.is_some(), h264_preset == H264Preset::Auto);
        audio_track(&path, output.audio_sample_rate)
    };
    let (reference, fresh) = run(H264Preset::Balanced, false);
    for cached in [false, true] {
        let (packets, pcm) = run(H264Preset::Auto, cached);
        assert!(reference == packets, "AAC samples changed during H.264 replay");
        assert!(fresh == pcm, "decoded soundtrack changed during H.264 replay");
    }
}

#[test]
fn repeated_pictures_keep_one_gapless_aac_track() {
    let dir = tempfile::tempdir().unwrap();
    for sr in [44_100, 48_000] {
        let (reference, fresh) = render(&dir.path().join(format!("fresh-{sr}.mp4")), sr, false, OutputFormat::Hevc);
        let (packets, pcm) = render(&dir.path().join(format!("splice-{sr}.mp4")), sr, true, OutputFormat::Hevc);
        assert!(reference == packets, "AAC payload changed at {sr} Hz");
        assert!(fresh == pcm, "decoded waveform changed at {sr} Hz");
        for frame in (u64::from(GROUP)..FRAMES).step_by(GROUP as usize) {
            let seam = boundary(1 + frame as i64, sr);
            let error = |shift: i64| {
                (seam - 256..seam + 256)
                    .map(|i| {
                        let actual = pcm[2 * (i - boundary(1, sr)) as usize];
                        (actual - wave(i + shift, sr)).powi(2)
                    })
                    .sum::<f32>()
            };
            let energy = (seam - 256..seam + 256).map(|i| wave(i, sr).powi(2)).sum::<f32>();
            let best = (-4_i64..=4).min_by(|&a, &b| error(a).total_cmp(&error(b))).unwrap();
            assert!(best.abs() <= 1 && error(best) < energy / 4.0, "bad seam at frame {frame}, {sr} Hz, offset {best}");
        }
    }
}

#[test]
fn av1_replay_preserves_fresh_samples_seeks_and_live_audio_across_a_cut() {
    use craft_video::av1::decode::Decoder;

    let dir = tempfile::tempdir().unwrap();
    let fresh = dir.path().join("fresh.mp4");
    let replay = dir.path().join("replay.mp4");
    let sound = render(&fresh, 48_000, false, OutputFormat::Av1);
    assert!(sound == render(&replay, 48_000, true, OutputFormat::Av1));

    let video = |path: &Path| {
        let bytes = std::fs::read(path).unwrap();
        let movie = open(bytes.as_slice()).unwrap();
        let track = movie.tracks.iter().find(|t| t.kind == TrackKind::Video).unwrap();
        assert_eq!(track.samples.len() as u64, FRAMES);
        track
            .samples
            .iter()
            .map(|s| {
                let data = bytes[s.offset as usize..][..s.size as usize].to_vec();
                (s.pts, s.duration, s.is_sync, data)
            })
            .collect::<Vec<_>>()
    };
    let packets = video(&replay);
    assert!(packets == video(&fresh));
    let mut continuous = Decoder::with_threads(1);
    for group in packets.chunks(GROUP as usize) {
        let mut seek = Decoder::with_threads(1);
        for (i, (_, _, sync, data)) in group.iter().enumerate() {
            assert_eq!(*sync, i == 0);
            let decoded = continuous.decode(data).unwrap();
            let sought = seek.decode(data).unwrap();
            assert_eq!(decoded.len(), 1);
            assert_eq!(sought.len(), 1);
            assert_eq!(sought[0].planes, decoded[0].planes);
        }
    }
}

#[test]
fn main10_replays_the_same_timed_samples_across_an_interior_edit() {
    use craft_media::isobmff::CodecConfig;
    use effectcraft_project::render_queue::CodecProfile;
    use effectcraft_render::{LayerCache, disk_cache::DiskCache};

    let dir = tempfile::tempdir().unwrap();
    let disk = DiskCache::open(dir.path().join("ten-cache"), 32 << 20).unwrap();
    let (mut project, id, _) = scene();
    project.settings.gpu_acceleration = false;
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.profile = CodecProfile::Main10;
    output.codec.rate_control = RateControlMode::Quality;
    output.keyframe_interval = GROUP;
    output.audio = AudioOutput::Off;
    let settings = RenderSettings::default();
    let export = |splice, queued| {
        let path = dir.path().join(format!("ten-{splice}-{queued}.mp4"));
        let layers = LayerCache::new(1 << 20);
        let mut job = job(&project, id, &settings, &output, path.to_str().unwrap());
        if queued {
            job.accel = Some(&crate::pipeline::tests::NoAccel);
            job.options.caches = Some(crate::JobCaches { cpu: &layers, gpu: &layers });
            job.options.kept = Some(disk.as_ref());
        }
        let report = effectcraft_render::passes::block_on(export_with_setup(
            &job,
            &mut |_| true,
            RateReuse::Whole,
            false,
            Default::default(),
            |cx| {
                cx.exact_holds = true;
                cx.splice_replay = splice;
            },
            |_| {},
        ))
        .unwrap();
        assert_eq!(report.timing.encoder.contains("planned 9 frames, muxed 9"), splice, "{}", report.timing.encoder);
        let bytes = std::fs::read(path).unwrap();
        let movie = open(bytes.as_slice()).unwrap();
        let [track] = movie.tracks.as_slice() else { panic!("expected video only") };
        let Some(CodecConfig::Hevc(config)) = track.codec() else { panic!("expected HEVC") };
        assert_eq!((config.bit_depth_luma, config.bit_depth_chroma), (10, 10));
        assert_eq!(track.samples.len() as u64, FRAMES);
        let samples = track
            .samples
            .iter()
            .map(|s| {
                let data = bytes[s.offset as usize..][..s.size as usize].to_vec();
                (s.pts, s.dts, s.duration, s.is_sync, data)
            })
            .collect::<Vec<_>>();
        (config.to_bytes(), samples)
    };
    let reference = export(false, false);
    assert_eq!(reference, export(true, false));
    assert_eq!(reference, export(true, true));
}

#[test]
fn cold_solid_replay_with_app_caches_resumes_disk_capture_after_the_seam() {
    cold_replay(OutputFormat::Hevc);
}

#[test]
fn av1_cold_replay_keeps_the_edited_group_at_its_own_disk_address() {
    cold_replay(OutputFormat::Av1);
}

fn cold_replay(format: OutputFormat) {
    use effectcraft_project::render_queue::TimeSpan;
    use effectcraft_render::{LayerCache, disk_cache::DiskCache};

    let (mut project, id, _) = scene();
    project.settings.gpu_acceleration = false;
    project.comp_mut(id).unwrap().layers.truncate(1);
    if format == OutputFormat::Av1 {
        // Non-opaque input forces the general exact-pose proof instead of
        // the opaque solid loop. Only the middle picture of B changes.
        let pulse = &mut project.comp_mut(id).unwrap().layers[0];
        pulse.props.prop_mut("transform/opacity").unwrap().value = effectcraft_project::Value::Scalar(71.0);
    }
    let mut output = OutputModule::for_format(format);
    output.codec.rate_control = RateControlMode::Quality;
    output.keyframe_interval = GROUP;
    output.audio = AudioOutput::Off;
    let dir = tempfile::tempdir().unwrap();
    let disk = DiskCache::open(dir.path().join("cache"), 32 << 20).unwrap();
    let export = |name: &str, cached: bool, time_span| {
        let settings = RenderSettings { time_span, ..Default::default() };
        let path = dir.path().join(name);
        let layers = LayerCache::new(1 << 20);
        let mut job = job(&project, id, &settings, &output, path.to_str().unwrap());
        if cached {
            job.accel = Some(&crate::pipeline::tests::NoAccel);
            job.options.caches = Some(crate::JobCaches { cpu: &layers, gpu: &layers });
            job.options.kept = Some(disk.as_ref());
        }
        let report = effectcraft_render::passes::block_on(export_with_setup(
            &job,
            &mut |_| true,
            RateReuse::Whole,
            false,
            Default::default(),
            |cx| {
                cx.splice_replay = cached;
                cx.av1_displays = None;
                if format == OutputFormat::Av1 {
                    cx.exact_holds = true;
                }
            },
            |_| {},
        ))
        .unwrap();
        disk.flush();
        (std::fs::read(path).unwrap(), report.timing)
    };
    let (reference, _) = export("reference.mp4", false, TimeSpan::WorkArea);
    let (cold, first) = export("cold.mp4", true, TimeSpan::WorkArea);
    assert!(reference == cold);
    assert_eq!(first.reused_frames, 0);
    assert!(first.encoder.contains("planned 9 frames, muxed 9"), "{}", first.encoder);

    let replay = first.packet_replay.unwrap();
    assert_eq!(replay.muxed_frames, 3 * u64::from(GROUP));
    assert_eq!(replay.planned_frames, replay.muxed_frames);
    assert!(replay.first_miss.is_none());

    // Four identical A groups could satisfy a warm hit count even if
    // capture never resumed for B or the tail. Request each in isolation
    // before a full warm export can repair a missing entry.
    let samples = |bytes: &[u8]| {
        let movie = open(bytes).unwrap();
        let [track] = movie.tracks.as_slice() else { panic!("expected video only") };
        track
            .samples
            .iter()
            .map(|s| (s.pts, s.dts, s.duration, s.is_sync, bytes[s.offset as usize..][..s.size as usize].to_vec()))
            .collect::<Vec<_>>()
    };
    let original = samples(&reference);
    let k = GROUP as usize;
    assert_eq!(original.len(), FRAMES as usize);
    assert!(original[3 * k + 1].4 != original[1].4, "pulse indistinguishable from the repeated card");
    for (name, range) in [("pulse.mp4", 3 * k..4 * k), ("tail.mp4", 5 * k..original.len())] {
        // The work area begins one frame into the comp.
        let start = RATE.tick_of(1 + range.start as i64);
        let end = RATE.tick_of(1 + range.end as i64);
        let span = TimeSpan::Custom { start, end };
        let (bytes, receipt) = export(name, true, span);
        assert!(receipt.packet_replay.is_none());
        if format == OutputFormat::Av1 {
            let (fresh, _) = export(&format!("fresh-{name}"), false, span);
            assert!(fresh == bytes);
        }
        let expected = &original[range];
        assert_eq!(receipt.reused_frames, expected.len() as u64, "{name}");
        assert!(!receipt.encoder.contains("in-movie replay"), "{}", receipt.encoder);
        let actual = samples(&bytes);
        assert_eq!(actual.len(), expected.len());
        for (got, want) in actual.iter().zip(expected) {
            assert_eq!(got.0, want.0 - expected[0].0, "{name} PTS");
            assert_eq!(got.1, want.1 - expected[0].1, "{name} DTS");
            assert_eq!((got.2, got.3), (want.2, want.3), "{name} duration and sync");
            assert!(got.4 == want.4, "{name} sample changed");
        }
    }

    let (warm, second) = export("warm.mp4", true, TimeSpan::WorkArea);
    assert!(reference == warm);
    assert!(second.reused_frames > 2 * u64::from(GROUP));
    assert!(second.packet_replay.is_none());
    assert!(!second.encoder.contains("in-movie replay"), "{}", second.encoder);
}

#[test]
fn first_webm_replays_motion_with_fresh_opus_or_paired_alpha_bytes() {
    use effectcraft_project::render_queue::Channels;
    use effectcraft_project::{Keyframe, Value};

    // A A B A B | tail. B's only edit is inside the group. Its first
    // occurrence follows a hit, so its fresh and timeline offsets differ.
    let centers = [16, 24, 48, 16, 24, 48, 16, 40, 48, 16, 24, 48, 16, 40, 48, 32];
    let dir = tempfile::tempdir().unwrap();
    for alpha in [false, true] {
        let (mut project, id, _) = scene();
        project.settings.gpu_acceleration = false;
        let comp = project.comp_mut(id).unwrap();
        if alpha {
            comp.layers.truncate(1);
        }
        let layer = &mut comp.layers[0];
        (layer.in_point, layer.out_point) = comp.work_area;
        layer.props.prop_mut("transform/position").unwrap().keys = centers
            .iter()
            .enumerate()
            .map(|(i, &x)| Keyframe::new(RATE.tick_of(i as i64 + 1), Value::Vec3([f64::from(x), 24.0, 0.0])))
            .collect();
        let mut output = OutputModule::for_format(OutputFormat::WebM);
        output.channels = if alpha { Channels::Rgba } else { Channels::Rgb };
        output.keyframe_interval = GROUP;
        output.audio = if alpha { AudioOutput::Off } else { AudioOutput::On };
        let settings = RenderSettings::default();
        let render = |splice: bool| {
            let path = dir.path().join(format!("motion-{alpha}-{splice}.webm"));
            let job = job(&project, id, &settings, &output, path.to_str().unwrap());
            let report = effectcraft_render::passes::block_on(export_with_setup(
                &job,
                &mut |_| true,
                RateReuse::Whole,
                false,
                Default::default(),
                |cx| {
                    cx.exact_holds = !alpha;
                    cx.splice_replay = splice;
                },
                |_| {},
            ))
            .unwrap();
            assert_eq!(report.audio, !alpha);
            assert_eq!(report.frames, FRAMES);
            assert_eq!(report.timing.reused_frames, 0);
            if splice {
                let receipt = report.timing.packet_replay.unwrap();
                assert_eq!(receipt.planned_frames, 3 * u64::from(GROUP));
                assert_eq!(receipt.muxed_frames, receipt.planned_frames);
                assert!(receipt.first_miss.is_none());
            } else {
                assert!(report.timing.packet_replay.is_none());
            }
            std::fs::read(path).unwrap()
        };
        let direct = render(false);
        let replay = render(true);
        assert!(direct == replay, "full WebM changed with alpha={alpha}");
        let movie = craft_media::matroska::open(replay.as_slice()).unwrap();
        assert_eq!(movie.tracks.len(), if alpha { 1 } else { 2 });
        let samples = &movie.tracks[0].samples;
        assert_eq!(samples.len(), centers.len());
        for (i, sample) in samples.iter().enumerate() {
            assert_eq!(sample.pts, crate::webm::frame_ms(RATE, i as u64));
            assert_eq!(sample.keyframe, i.is_multiple_of(GROUP as usize));
            assert_eq!(sample.addition.is_some(), alpha);
        }
    }
}

#[test]
fn eleven_pose_loop_replays_after_a_full_phase_rotation_and_seeks_into_the_tail() {
    use effectcraft_project::{Keyframe, Value};

    // A doubled intro earns one ordinary hit. Then every group starts at
    // a new phase until eleven 30-picture groups have elapsed.
    const K: u32 = 30;
    const PASS: u64 = 11 * K as u64;
    const INTRO: u64 = 2 * K as u64;
    const PHASE_HIT: u64 = INTRO + PASS;
    const TAIL: u64 = PHASE_HIT + PASS;
    let mut project = Project::default();
    project.settings.gpu_acceleration = false;
    let mut comp = Comp::new(32, 16, RATE, RATE.tick_of(TAIL as i64 + 1));
    let solid = Solid { color: [1.0, 0.0, 0.0], width: 8, height: 8, pixel_aspect: 1.0 };
    let item = project.add_item("Tile", Default::default(), None, ItemKind::Solid(solid));
    let mut layer = build::layer(&mut project, &comp, "Tile", LayerSource::Solid { item }, (8, 8), None);
    layer.props.prop_mut("transform/position").unwrap().keys = (0..=TAIL)
        .map(|i| {
            let x = if i < INTRO || i == TAIL { 28 } else { 4 + (i - INTRO) % 11 * 2 };
            Keyframe::new(RATE.tick_of(i as i64), Value::Vec3([x as f64, 8.0, 0.0]))
        })
        .collect();
    comp.layers.push(layer);
    let id = project.add_item("Phase", Default::default(), None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings::default();
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    output.keyframe_interval = K;
    output.audio = AudioOutput::Off;
    let dir = tempfile::tempdir().unwrap();
    // A smaller budget admits the ordinary dictionary but not the suffix.
    let small = job(&project, id, &settings, &output, "small.mp4");
    let cx = Cx::new(&small);
    let limited = super::plan(&cx, cx.comp().unwrap(), TAIL + 1, K, true, 16 << 10).unwrap();
    assert_eq!(limited.iter().map(|h| h.at).collect::<Vec<_>>(), [u64::from(K)]);
    let export = |splice| {
        let path = dir.path().join(format!("phase-{splice}.mp4"));
        let job = job(&project, id, &settings, &output, path.to_str().unwrap());
        let report = effectcraft_render::passes::block_on(export_with_setup(
            &job,
            &mut |_| true,
            RateReuse::Whole,
            false,
            Default::default(),
            |cx| {
                cx.splice_replay = splice;
                cx.exact_holds = false;
            },
            |cx| {
                let expected = splice.then_some(PASS + u64::from(K));
                assert_eq!(cx.replay_plan.get().copied(), expected);
                assert_eq!(cx.replay_written.load(std::sync::atomic::Ordering::Relaxed), expected.unwrap_or_default());
            },
        ))
        .unwrap();
        assert_eq!(report.frames, TAIL + 1);
        let bytes = std::fs::read(&path).unwrap();
        let movie = open(bytes.as_slice()).unwrap();
        let [track] = movie.tracks.as_slice() else { panic!("expected video only") };
        let samples = track
            .samples
            .iter()
            .map(|s| (s.pts, s.dts, s.duration, s.is_sync, bytes[s.offset as usize..][..s.size as usize].to_vec()))
            .collect::<Vec<_>>();
        (samples, effectcraft_media::probe(&path).unwrap())
    };
    let (fresh, reference) = export(false);
    let (reused, replay) = export(true);
    assert_eq!(fresh.len() as u64, TAIL + 1);
    assert!(fresh == reused);
    for i in [INTRO - 1, INTRO, PHASE_HIT - 1, PHASE_HIT, PHASE_HIT + 1, TAIL - 1, TAIL] {
        let t = RATE.tick_of(i as i64);
        assert!(MediaPool::new().frame_at(&reference, t).unwrap() == MediaPool::new().frame_at(&replay, t).unwrap(), "seek at {i}");
    }
}

mod matte;
