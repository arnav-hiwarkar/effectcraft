//! Original generated artwork. A red exposure interrupts a blue hold.
//! Both the track table and the public importer must place it at its own time.

use std::fs::File;
use std::path::Path;
use std::process::Command;

use craft_media::isobmff::{TrackKind, open};
use effectcraft_media::MediaPool;
use effectcraft_project::render_queue::{AudioOutput, CodecProfile, OutputFormat, OutputModule, RateControlMode, RenderSettings, TimeSpan};
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, Project, Solid, build};
use effectcraft_render::{NoFootage, disk_cache::DiskCache, passes::block_on};
use effectcraft_time::FrameRate;

use crate::{ExportError, Fanout, Job, JobOptions, export_with_setup, kept::RateReuse};

const RATE: FrameRate = FrameRate::FPS_29_97;
const FRAMES: i64 = 90;
const RED: i64 = 41;

fn pulse() -> (Project, ItemId) {
    let mut project = Project::default();
    let mut comp = Comp::new(64, 48, RATE, RATE.tick_of(FRAMES));
    comp.background = [0.0, 0.0, 1.0];
    let solid = Solid { width: 64, height: 48, color: [1.0, 0.0, 0.0], pixel_aspect: 1.0 };
    let item = project.add_item("Red", Default::default(), None, ItemKind::Solid(solid));
    let mut layer = build::layer(&mut project, &comp, "Red", LayerSource::Solid { item }, (64, 48), None);
    (layer.in_point, layer.out_point) = (RATE.tick_of(RED), RATE.tick_of(RED + 1));
    comp.layers.push(layer);
    let id = project.add_item("Pulse", Default::default(), None, ItemKind::Comp(comp.into()));
    (project, id)
}

fn check_packets(path: &Path, expected: &[String]) {
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v:0", "-show_entries", "packet=pts,dts,duration", "-of", "csv=p=0"])
        .arg(path)
        .output();
    if probe.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        return;
    }
    let probe = probe.unwrap();
    assert!(probe.status.success(), "{}", String::from_utf8_lossy(&probe.stderr));
    let packets = String::from_utf8(probe.stdout).unwrap();
    assert!(packets.lines().eq(expected.iter().map(String::as_str)), "{packets} vs {expected:?}");
}

/// A second decoder and presentation clock where installed. Sample the
/// result back onto the original frame grid, including the last frame.
fn check_playback(path: &Path) {
    let Ok(list) = Command::new("ffmpeg").args(["-hide_banner", "-decoders"]).output() else { return };
    if !String::from_utf8_lossy(&list.stdout).lines().any(|line| line.split_whitespace().nth(1) == Some("hevc")) {
        return;
    }
    let playback = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-threads", "1", "-i"])
        .arg(path)
        .args(["-an", "-vf", &format!("fps={}/{}", RATE.num, RATE.den), "-threads", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "-"])
        .output()
        .unwrap();
    assert!(playback.status.success(), "{}", String::from_utf8_lossy(&playback.stderr));
    let bytes = 64 * 48 * 3;
    assert_eq!(playback.stdout.len(), FRAMES as usize * bytes);
    for (k, image) in playback.stdout.chunks_exact(bytes).enumerate() {
        let center = (24 * 64 + 32) * 3;
        assert_eq!(image[center] > image[center + 2], k as i64 == RED, "external playback at {k}");
    }
}

#[test]
fn variable_holds_preserve_fractional_timing_audio_and_backward_seeks() {
    let (project, comp) = pulse();
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let dir = tempfile::tempdir().unwrap();
    let cache = DiskCache::open(dir.path().join("cache"), 1 << 24).unwrap();
    for profile in [CodecProfile::Main, CodecProfile::Main10] {
        let mut output = OutputModule::for_format(OutputFormat::Hevc);
        output.codec.rate_control = RateControlMode::Quality;
        output.codec.profile = profile;
        output.audio = AudioOutput::On;
        output.audio_sample_rate = 48_000;
        output.keyframe_interval = 1;
        if profile == CodecProfile::Main10 {
            // Odd requested dimensions round down at the HEVC boundary.
            output.resize.enabled = true;
            output.resize.lock_aspect = false;
            output.resize.width = 65;
            output.resize.height = 49;
        }
        let path = dir.path().join(format!("{profile:?}.mp4"));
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
            options: JobOptions { strict_footage: true, kept: Some(&cache), ..Default::default() },
        };
        let mut counts = None;
        let mut done = 0;
        let report = block_on(export_with_setup(
            &job,
            &mut |p| {
                assert!(p.done >= done && p.done <= p.total);
                done = p.done;
                true
            },
            RateReuse::Whole,
            false,
            Fanout::default(),
            |cx| cx.hevc_vfr = Some(Default::default()),
            |cx| counts = cx.hevc_vfr.as_ref().unwrap().get().copied(),
        ))
        .unwrap();
        let (encodes, written, _) = counts.expect("VFR admitted");
        assert_eq!(encodes, 3, "blue, one red exposure, then blue across another proof boundary");
        assert_eq!((report.width, report.height), (64, 48));
        assert!(report.audio && encodes < written && written < report.frames);
        assert_eq!((done, report.frames), (FRAMES as u64, FRAMES as u64));
        assert_eq!(report.timing.reused_frames, 0);
        let file = File::open(&path).unwrap();
        let movie = open(&file).unwrap();
        let video = movie.tracks.iter().find(|t| t.kind == TrackKind::Video).unwrap();
        let audio = movie.tracks.iter().find(|t| t.kind == TrackKind::Audio).unwrap();
        assert_eq!(video.samples.len() as u64, written);
        assert_eq!(i64::from(video.timescale), RATE.num);
        assert!(video.edits.is_empty() && !audio.samples.is_empty());
        assert_eq!(audio.edits[0].segment_duration, video.tkhd_duration);
        assert_eq!(video.tkhd_duration, movie.duration);
        let mut end = 0;
        let mut packets = Vec::new();
        for sample in &video.samples {
            assert!(sample.is_sync && sample.duration > 0);
            assert_eq!((sample.pts, sample.dts), (end, end));
            packets.push(format!("{end},{end},{}", sample.duration));
            end += i64::from(sample.duration);
        }
        assert_eq!(end, FRAMES * RATE.den);
        assert_eq!(i64::from(video.samples.last().unwrap().duration), RATE.den);
        check_packets(&path, &packets);
        check_playback(&path);
        let footage = effectcraft_media::probe(&path).unwrap();
        assert_eq!(footage.frame_rate, RATE);
        let pool = MediaPool::new();
        for k in (0..FRAMES).chain([RED, 0, RED + 1, RED - 1, FRAMES - 1, RED]) {
            let image = pool.frame_at(&footage, RATE.tick_of(k)).unwrap();
            let pixel = image.data[image.idx(32, 24)];
            assert_eq!(pixel[0] > pixel[2], k == RED, "{profile:?} at {k}: {pixel:?}");
        }
    }
}

#[test]
fn cancelling_an_elided_run_leaves_the_existing_movie_intact() {
    let (project, comp) = pulse();
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    output.audio = AudioOutput::Off;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keep.mp4");
    std::fs::write(&path, b"previous").unwrap();
    let job = Job {
        project: &project,
        comp,
        settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
        output: &output,
        path: path.to_str().unwrap(),
        expr: None,
        footage: &NoFootage,
        accel: None,
        nested_switches: true,
        sink: None,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    let result = block_on(export_with_setup(
        &job,
        &mut |p| p.done == 0,
        RateReuse::Whole,
        false,
        Fanout::default(),
        |cx| cx.hevc_vfr = Some(Default::default()),
        |_| {},
    ));
    assert!(matches!(result, Err(ExportError::Cancelled)));
    assert_eq!(std::fs::read(path).unwrap(), b"previous");
}

#[test]
fn admission_requires_a_sparse_proved_timeline_and_quality_rate_control() {
    use effectcraft_project::render_queue::RenderLog;
    use effectcraft_project::{Keyframe, Value};

    let (mut project, comp) = pulse();
    let fits = |project: &Project, mode, log| {
        let mut output = OutputModule::for_format(OutputFormat::Hevc);
        output.codec.rate_control = mode;
        output.audio = AudioOutput::Off;
        let job = Job {
            project,
            comp,
            settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
            output: &output,
            path: "preflight.mp4",
            expr: None,
            footage: &NoFootage,
            accel: None,
            nested_switches: true,
            sink: None,
            options: JobOptions { strict_footage: true, log, ..Default::default() },
        };
        let mut cx = crate::Cx::new(&job);
        cx.hevc_vfr = Some(Default::default());
        let c = cx.comp().unwrap();
        let setup = super::super::prepare_movie(&cx, c, c.width, c.height, job.settings.frame_count(c), false).unwrap();
        super::plan(&cx, &setup).is_some()
    };
    assert!(fits(&project, RateControlMode::Quality, RenderLog::ErrorsOnly));
    assert!(!fits(&project, RateControlMode::Bitrate, RenderLog::ErrorsOnly));
    assert!(!fits(&project, RateControlMode::Quality, RenderLog::PlusPerFrameInfo));
    let layer = &mut project.comp_mut(comp).unwrap().layers[0];
    (layer.in_point, layer.out_point) = (RATE.tick_of(0), RATE.tick_of(FRAMES));
    layer.props.prop_mut("transform/opacity").unwrap().keys =
        (0..FRAMES).map(|i| Keyframe::new(RATE.tick_of(i), Value::Scalar(if i % 2 == 0 { 100.0 } else { 0.0 }))).collect();
    assert!(!fits(&project, RateControlMode::Quality, RenderLog::ErrorsOnly), "alternating single-frame exposures are not holds");
}

#[test]
fn fragment_checkpoints_count_samples_and_keep_the_single_frame_pulse() {
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Receiver(AtomicU64);

    impl crate::FragmentStream for Receiver {
        fn bytes(&self, _: &[u8]) -> std::io::Result<()> {
            Ok(())
        }

        fn checkpoint(&self, samples: u64) -> std::io::Result<()> {
            self.0.store(samples, Ordering::Relaxed);
            Ok(())
        }
    }

    let (project, comp) = pulse();
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    output.audio = AudioOutput::Off;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("holds.mp4");
    let receiver = Receiver(AtomicU64::new(0));
    let mode = crate::FragmentedMp4 { stream: Some(&receiver) };
    let job = Job {
        project: &project,
        comp,
        settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
        output: &output,
        path: path.to_str().unwrap(),
        expr: None,
        footage: &NoFootage,
        accel: None,
        nested_switches: true,
        sink: None,
        options: JobOptions { strict_footage: true, fragmented_mp4: Some(mode), ..Default::default() },
    };
    let report =
        block_on(export_with_setup(&job, &mut |_| true, RateReuse::Whole, false, Fanout::default(), |cx| cx.hevc_vfr = Some(Default::default()), |_| {}))
            .unwrap();
    let file = File::open(&path).unwrap();
    let movie = open(&file).unwrap();
    let video = &movie.tracks[0];
    assert!(movie.fragmented && (video.samples.len() as u64) < report.frames);
    assert_eq!(receiver.0.load(Ordering::Relaxed), video.samples.len() as u64);
    let mut end = 0;
    for sample in &video.samples {
        assert_eq!((sample.dts, sample.pts), (end, end));
        end += i64::from(sample.duration);
    }
    assert_eq!(end, RATE.den * FRAMES);
    let pulse = video.samples.iter().find(|s| s.pts == RED * RATE.den).unwrap();
    assert_eq!(i64::from(pulse.duration), RATE.den);
    let footage = effectcraft_media::probe(&path).unwrap();
    let pool = MediaPool::new();
    for k in [RED - 1, RED, RED + 1] {
        let image = pool.frame_at(&footage, RATE.tick_of(k)).unwrap();
        let pixel = image.data[image.idx(32, 24)];
        assert_eq!(pixel[0] > pixel[2], k == RED);
    }
}

#[test]
fn irregular_returns_keep_every_transition_and_match_a_refused_packet_budget() {
    use effectcraft_project::{Keyframe, Value};

    // The first run of the second comparison batch is a new, one-frame
    // exposure. Its neighbours must still find the earlier blue and red.
    let (mut project, comp) = pulse();
    let c = project.comp_mut(comp).unwrap();
    let mut keys = Vec::new();
    let mut frames = 0;
    for run in 0..64 {
        let opacity = if run == 56 {
            50.0
        } else if run % 2 == 0 {
            0.0
        } else {
            100.0
        };
        keys.push(Keyframe::new(RATE.tick_of(frames), Value::Scalar(opacity)).hold());
        frames += if run == 56 { 1 } else { 9 + run % 5 };
    }
    c.duration = RATE.tick_of(frames);
    let layer = &mut c.layers[0];
    (layer.in_point, layer.out_point) = (RATE.tick_of(0), c.duration);
    layer.props.prop_mut("transform/opacity").unwrap().keys = keys;
    compare_returns(&project, comp, frames, 64, 3, "duration proof by event boundaries");
}

#[test]
fn an_unrelated_intro_does_not_disable_later_pose_reuse() {
    use effectcraft_project::{Keyframe, Value};

    let (mut project, comp) = pulse();
    let c = project.comp_mut(comp).unwrap();
    let mut frames = 0;
    let mut keys = Vec::new();
    // Nine unique intro poses evict every initial candidate. The later
    // alternation reuses the vacated slots across two batch boundaries.
    for run in 0..120 {
        let opacity = if run < 9 {
            5.0 + 10.0 * f64::from(run)
        } else if run % 2 == 0 {
            0.0
        } else {
            100.0
        };
        keys.push(Keyframe::new(RATE.tick_of(frames), Value::Scalar(opacity)).hold());
        frames += 8 + i64::from(run % 3);
    }
    c.duration = RATE.tick_of(frames);
    let layer = &mut c.layers[0];
    (layer.in_point, layer.out_point) = (RATE.tick_of(0), c.duration);
    layer.props.prop_mut("transform/opacity").unwrap().keys = keys;
    compare_returns(&project, comp, frames, 120, 11, "duration proof by sampled frames");
}

fn compare_returns(project: &Project, comp: ItemId, frames: i64, runs: u64, poses: u64, proof: &str) {
    let dir = tempfile::tempdir().unwrap();
    let cache = DiskCache::open(dir.path().join("cache"), 1 << 24).unwrap();
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    output.audio = AudioOutput::Off;
    let render = |budget, name: &str| {
        let path = dir.path().join(name);
        let job = Job {
            project,
            comp,
            settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
            output: &output,
            path: path.to_str().unwrap(),
            expr: None,
            footage: &NoFootage,
            accel: None,
            nested_switches: true,
            sink: None,
            options: JobOptions { strict_footage: true, kept: Some(&cache), cache_budget: Some(budget), ..Default::default() },
        };
        let mut counts = None;
        let report = block_on(export_with_setup(
            &job,
            &mut |_| true,
            RateReuse::Whole,
            false,
            Fanout::default(),
            |cx| cx.hevc_vfr = Some(Default::default()),
            |cx| counts = cx.hevc_vfr.as_ref().unwrap().get().copied(),
        ))
        .unwrap();
        let (encoded, written, _) = counts.unwrap();
        assert!(report.timing.encoder.contains(proof));
        assert_eq!(report.frames, frames as u64);
        let file = File::open(&path).unwrap();
        let movie = open(&file).unwrap();
        let [video] = movie.tracks.as_slice() else { panic!("expected video only") };
        assert_eq!(written, video.samples.len() as u64);
        let bytes = std::fs::read(&path).unwrap();
        let samples = video.samples.iter().map(|s| {
            let start = s.offset as usize;
            assert!(s.is_sync && s.dts == s.pts);
            (s.pts, s.duration, bytes[start..start + s.size as usize].to_vec())
        });
        (encoded, samples.collect::<Vec<_>>())
    };
    let (fresh, expected) = render(1, "fresh.mp4");
    let (reused, actual) = render(1 << 20, "returns.mp4");
    assert_eq!(fresh, runs, "each run must encode again when the packet cannot fit");
    assert_eq!(reused, poses, "one fresh encode per distinct pose");
    assert_eq!(actual, expected);
}

#[test]
fn event_proof_keeps_a_one_frame_insert_and_declines_keyed_interior_motion() {
    use effectcraft_project::{Keyframe, Value};

    let (mut project, comp) = pulse();
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    output.audio = AudioOutput::Off;
    let classify = |project: &Project| {
        let job = Job {
            project,
            comp,
            settings: &settings,
            output: &output,
            path: "event-proof.mp4",
            expr: None,
            footage: &NoFootage,
            accel: None,
            nested_switches: true,
            sink: None,
            options: JobOptions { strict_footage: true, ..Default::default() },
        };
        let cx = crate::Cx::new(&job);
        let group = (RATE.num / RATE.den) as u32;
        let total = settings.frame_count(cx.comp().unwrap());
        (super::event_runs(&cx, total, group), super::sampled_runs(&cx, total, group))
    };
    let (events, sampled) = classify(&project);
    assert_eq!(events, sampled);
    assert_eq!(events.unwrap(), [RED as u32, 1, (FRAMES - RED - 1) as u32]);

    let layer = &mut project.comp_mut(comp).unwrap().layers[0];
    (layer.in_point, layer.out_point) = (RATE.tick_of(0), RATE.tick_of(FRAMES));
    layer.props.prop_mut("transform/opacity").unwrap().keys =
        [(0, 100.0), (RED - 1, 100.0), (RED, 0.0), (RED + 1, 100.0)].map(|(i, opacity)| Keyframe::new(RATE.tick_of(i), Value::Scalar(opacity))).to_vec();
    let (events, sampled) = classify(&project);
    assert!(events.is_none());
    assert_eq!(sampled.unwrap(), [RED as u32, 1, (FRAMES - RED - 1) as u32]);

    // The same pulse expressed with steps lives in layer time. The first
    // key applies before its own instant and the last key has no successor.
    let layer = &mut project.comp_mut(comp).unwrap().layers[0];
    let offset = RATE.tick_of(7);
    layer.start_time = offset;
    layer.props.prop_mut("transform/opacity").unwrap().keys = vec![
        Keyframe::new(RATE.tick_of(8) - offset, Value::Scalar(100.0)).hold(),
        Keyframe::new(RATE.tick_of(RED) - offset, Value::Scalar(0.0)).hold(),
        Keyframe::new(RATE.tick_of(RED + 1) - offset, Value::Scalar(100.0)),
    ];
    let (events, sampled) = classify(&project);
    assert_eq!(events, sampled);
    assert_eq!(events.unwrap(), [RED as u32, 1, (FRAMES - RED - 1) as u32]);

    // Do not truncate an overfull proof. Classify the whole track in
    // sampled batches, including the boundary immediately after slot 63.
    let layer = &mut project.comp_mut(comp).unwrap().layers[0];
    layer.props.prop_mut("transform/opacity").unwrap().keys =
        (0..FRAMES).map(|i| Keyframe::new(RATE.tick_of(i) - offset, Value::Scalar(if i % 2 == 0 { 100.0 } else { 0.0 })).hold()).collect();
    assert!(classify(&project).0.is_none());
}

#[test]
fn stretched_holds_keep_the_layer_time_pulse_across_a_batch_boundary() {
    use effectcraft_project::{Keyframe, Value};

    let (mut project, comp) = pulse();
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    output.audio = AudioOutput::Off;
    let classify = |project: &Project| {
        let job = Job {
            project,
            comp,
            settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
            output: &output,
            path: "stretched.mp4",
            expr: None,
            footage: &NoFootage,
            accel: None,
            nested_switches: true,
            sink: None,
            options: JobOptions { strict_footage: true, ..Default::default() },
        };
        let cx = crate::Cx::new(&job);
        assert!(crate::cert::ExactBatch::for_private_track(&cx, &[0, 29]).is_none());
        assert!(super::event_runs(&cx, FRAMES as u64, 29).is_none());
        super::sampled_runs(&cx, FRAMES as u64, 29)
    };
    let layer = &mut project.comp_mut(comp).unwrap().layers[0];
    (layer.in_point, layer.out_point) = (RATE.tick_of(0), RATE.tick_of(FRAMES));
    layer.start_time = RATE.tick_of(30);
    layer.props.prop_mut("transform/opacity").unwrap().keys =
        [(0, 0.0), (2, 100.0), (4, 0.0)].map(|(i, v)| Keyframe::new(RATE.tick_of(i), Value::Scalar(v)).hold()).to_vec();

    // The layer-time interval [2, 4) includes its low key in both directions.
    // At -50% the only red sample is the first instant of the second batch.
    for (stretch, first, length) in [(50.0, 31, 1), (-50.0, 29, 1), (200.0, 34, 4), (-200.0, 23, 4)] {
        project.comp_mut(comp).unwrap().layers[0].stretch = stretch;
        assert_eq!(classify(&project).unwrap(), [first, length, FRAMES as u32 - first - length]);
    }
    project.comp_mut(comp).unwrap().layers[0].stretch = 0.0;
    assert!(classify(&project).is_none());
    let remap = build::Ids(&mut project.next_id).prop("timeRemap", "Time Remap", Value::Scalar(0.0));
    let layer = &mut project.comp_mut(comp).unwrap().layers[0];
    layer.stretch = -50.0;
    layer.props.children.push(remap.into());
    assert!(classify(&project).is_none());
}

#[test]
fn refused_hardware_preserves_a_hidden_matte_pulse_after_deep_crop() {
    use crate::{HardwareJob, HardwareRefusal, HardwareRequest, HardwareVideo};
    use effectcraft_project::render_queue::{Crop, Resize, ResizeQuality};
    use effectcraft_project::{BitDepth, MatteKind, TrackMatte};
    use std::sync::atomic::AtomicBool;

    struct Refuse;
    impl HardwareVideo for Refuse {
        fn open<'a>(&'a self, _: &HardwareRequest, _: Option<&'a AtomicBool>) -> Result<Box<dyn HardwareJob + 'a>, HardwareRefusal> {
            Err(HardwareRefusal::Declined("test provider unavailable".into()))
        }
    }

    let (mut project, comp) = pulse();
    project.settings.bit_depth = BitDepth::Bpc32;
    // Only the provider changes visibility, with its video switch off.
    let scene = project.comp(comp).unwrap().clone();
    let mut paint = build::layer(&mut project, &scene, "Paint", scene.layers[0].source.clone(), (64, 48), None);
    paint.track_matte = Some(TrackMatte { layer: scene.layers[0].id, kind: MatteKind::Alpha });
    let live = project.comp_mut(comp).unwrap();
    live.layers[0].switches.video = false;
    live.layers.push(paint);
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    output.codec.profile = CodecProfile::Main10;
    output.audio = AudioOutput::Off;
    output.crop = Crop { enabled: true, top: 1, left: -3, right: 1, bottom: -3, ..Default::default() };
    output.resize = Resize { enabled: true, width: 65, height: 49, lock_aspect: false, quality: ResizeQuality::High };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deep-holds.mp4");
    let job = Job {
        project: &project,
        comp,
        settings: &RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() },
        output: &output,
        path: path.to_str().unwrap(),
        expr: None,
        footage: &NoFootage,
        accel: None,
        nested_switches: true,
        sink: None,
        options: JobOptions { strict_footage: true, hardware: Some(&Refuse), ..Default::default() },
    };
    {
        let cx = crate::Cx::new(&job);
        // A diagnostic from a refused submit is insufficient. Only a fresh
        // open refusal before speculative rendering permits the private writer.
        cx.note_hardware(Err("before first frame dispatch".into()));
        assert!(crate::cert::ExactBatch::for_durations(&cx, None, &[0]).is_none());
    }
    let mut counts = None;
    let report = block_on(export_with_setup(
        &job,
        &mut |_| true,
        RateReuse::Whole,
        false,
        Fanout::default(),
        |cx| cx.hevc_vfr = Some(Default::default()),
        |cx| {
            assert!(cx.hardware_open_refused.get().is_some());
            assert!(crate::cert::ExactBatch::for_private_track(cx, &[0, 1]).is_none());
            counts = cx.hevc_vfr.as_ref().unwrap().get().copied();
        },
    ))
    .unwrap();
    let (encodes, samples, _) = counts.expect("duration writer admitted after open refusal");
    assert_eq!(encodes, 3);
    assert!(samples < report.frames);
    let file = File::open(&path).unwrap();
    let movie = open(&file).unwrap();
    let track = &movie.tracks[0];
    assert_eq!(track.samples.len() as u64, samples);
    let pulse = track.samples.iter().find(|s| s.pts == RED * RATE.den).unwrap();
    assert_eq!(i64::from(pulse.duration), RATE.den);
    let footage = effectcraft_media::probe(&path).unwrap();
    let pool = MediaPool::new();
    for k in [RED - 1, RED, RED + 1, RED] {
        let image = pool.frame_at(&footage, RATE.tick_of(k)).unwrap();
        let pixel = image.data[image.idx(32, 24)];
        assert_eq!(pixel[0] > pixel[2], k == RED);
    }
}

#[test]
fn a_certified_opacity_expression_still_samples_the_single_frame_change() {
    use effectcraft_project::{Expression, Keyframe, Layer, Property, Value};
    use effectcraft_render::{EvalCtx, ExprHost};

    struct Identity(bool);
    impl ExprHost for Identity {
        fn preserves_scalar(&self, prop: &Property) -> bool {
            self.0 && prop.expr.as_ref().is_some_and(|e| e.text == "value")
        }
        fn eval(&self, _: &EvalCtx, _: &Layer, _: &Property, value: &Value) -> Result<Value, String> {
            Ok(value.clone())
        }
    }

    let (mut project, comp) = pulse();
    let layer = &mut project.comp_mut(comp).unwrap().layers[0];
    (layer.in_point, layer.out_point) = (RATE.tick_of(0), RATE.tick_of(FRAMES));
    let opacity = layer.props.prop_mut("transform/opacity").unwrap();
    opacity.expr = Some(Expression { text: "value".into(), enabled: true });
    opacity.keys = [(RED - 1, 0.0), (RED, 100.0), (RED + 1, 0.0)].map(|(k, v)| Keyframe::new(RATE.tick_of(k), Value::Scalar(v))).to_vec();
    let mut output = OutputModule::for_format(OutputFormat::Hevc);
    output.codec.rate_control = RateControlMode::Quality;
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let lengths = |host: &dyn ExprHost| {
        let job = Job {
            project: &project,
            comp,
            settings: &settings,
            output: &output,
            path: "pulse.mp4",
            expr: Some(host),
            footage: &NoFootage,
            accel: None,
            nested_switches: true,
            sink: None,
            options: JobOptions { strict_footage: true, ..Default::default() },
        };
        let cx = crate::Cx::new(&job);
        assert!(super::event_runs(&cx, FRAMES as u64, 16).is_none());
        super::sampled_runs(&cx, FRAMES as u64, 16)
    };
    assert!(lengths(&Identity(false)).is_none(), "matching syntax alone is not a host proof");
    assert_eq!(lengths(&Identity(true)).unwrap(), [RED as u32, 1, (FRAMES - RED - 1) as u32]);
}
