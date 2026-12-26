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

    let dir = tempfile::tempdir().unwrap();
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    output.keyframe_interval = GROUP;
    output.audio = AudioOutput::Off;
    let settings = RenderSettings::default();
    let encode = |splice: bool| {
        let path = dir.path().join(format!("seek-{splice}.mp4"));
        let job = job(&project, id, &settings, &output, path.to_str().unwrap());
        let report = effectcraft_render::passes::block_on(export_with_setup(
            &job,
            &mut |_| true,
            RateReuse::Whole,
            false,
            Default::default(),
            |cx| {
                cx.exact_holds = false;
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
        assert_eq!(track.samples.len(), centers.len());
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
    for (i, &center) in centers.iter().enumerate() {
        let t = RATE.tick_of(i as i64);
        let image = reference.frame_at(&fresh, t).unwrap();
        // Check both edges against the authored pose, away from compression noise.
        for x in (4..64).step_by(8) {
            let pixel = image.data[image.idx(x, 24)];
            assert_eq!(pixel[0] > pixel[2] + 0.2, (center - 16..center + 16).contains(&x), "frame {i}, x={x}");
        }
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
    let output = OutputModule::for_format(OutputFormat::Hevc);
    let eligible = |p: &Project| {
        let job = job(p, id, &settings, &output, "test.mp4");
        let cx = Cx::new(&job);
        crate::cert::ExactBatch::for_splice(&cx, &[0, 3]).is_some()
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

fn render(path: &Path, sr: u32, splice: bool) -> (Vec<Vec<u8>>, Vec<f32>) {
    let (project, id, _) = scene();
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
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
        },
        |_| {},
    ))
    .unwrap();
    assert!(report.audio);
    assert_eq!(report.frames, FRAMES);
    if splice {
        assert!(report.timing.encoder.contains("planned 9 frames, muxed 9"), "{}", report.timing.encoder);
    } else {
        assert!(!report.timing.encoder.contains("in-movie replay"));
    }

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
fn repeated_pictures_keep_one_gapless_aac_track() {
    let dir = tempfile::tempdir().unwrap();
    for sr in [44_100, 48_000] {
        let (reference, fresh) = render(&dir.path().join(format!("fresh-{sr}.mp4")), sr, false);
        let (packets, pcm) = render(&dir.path().join(format!("splice-{sr}.mp4")), sr, true);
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
    use effectcraft_render::{LayerCache, disk_cache::DiskCache};

    let (mut project, id, _) = scene();
    project.settings.gpu_acceleration = false;
    project.comp_mut(id).unwrap().layers.truncate(1);
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    output.keyframe_interval = GROUP;
    output.audio = AudioOutput::Off;
    let settings = RenderSettings::default();
    let dir = tempfile::tempdir().unwrap();
    let disk = DiskCache::open(dir.path().join("cache"), 32 << 20).unwrap();
    let export = |name: &str, cached: bool| {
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
            |cx| cx.splice_replay = cached,
            |_| {},
        ))
        .unwrap();
        disk.flush();
        (std::fs::read(path).unwrap(), report.timing)
    };
    let (reference, _) = export("reference.mp4", false);
    let (cold, first) = export("cold.mp4", true);
    assert!(reference == cold);
    assert_eq!(first.reused_frames, 0);
    assert!(first.encoder.contains("planned 9 frames, muxed 9"), "{}", first.encoder);

    // The distinct pulse follows two replayed groups and must be available
    // at its own key on a warm run. A disk hit precludes a second schedule.
    let (warm, second) = export("warm.mp4", true);
    assert!(reference == warm);
    assert!(second.reused_frames >= 2 * u64::from(GROUP));
    assert!(!second.encoder.contains("in-movie replay"), "{}", second.encoder);
}
