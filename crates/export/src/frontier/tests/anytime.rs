use std::fs::File;
use std::time::Duration;

use craft_media::isobmff::{TrackKind, open};
use effectcraft_project::{Comp, ItemId, ItemKind, LayerSource, Project, Solid, build};
use effectcraft_render::{NoFootage, passes::block_on};
use effectcraft_time::FrameRate;

use super::WINDOW;
use crate::frontier::{Cancellation, Event, HeldPreview, Outcome, Pass, Publication, Status, export_adaptive_async, export_held_async};
use crate::render_queue::{AudioOutput, Channels, OutputFormat, OutputModule, RenderSettings, TimeSpan};
use crate::{Job, JobOptions, Report};

const RATE: FrameRate = FrameRate::FPS_29_97;
const COST: Duration = Duration::from_secs(1);

fn scene(on: i64, off: i64) -> (Project, ItemId) {
    let mut project = Project::default();
    let mut comp = Comp::new(129, 97, RATE, RATE.tick_of(165));
    comp.work_area = (RATE.tick_of(15), comp.duration);
    let solid = Solid { color: [1.0, 0.0, 0.0], width: 32, height: 32, pixel_aspect: 1.0 };
    let item = project.add_item("Card", Default::default(), None, ItemKind::Solid(solid));
    let mut layer = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (32, 32), None);
    (layer.in_point, layer.out_point) = (RATE.tick_of(on), RATE.tick_of(off));
    comp.layers.push(layer);
    let id = project.add_item("Movie", Default::default(), None, ItemKind::Comp(comp.into()));
    (project, id)
}

fn pass<'a>(scene: &'a (Project, ItemId), settings: &'a RenderSettings, output: &'a OutputModule, path: &'a str) -> Pass<'a> {
    let job = Job {
        project: &scene.0,
        comp: scene.1,
        settings,
        output,
        path,
        footage: &NoFootage,
        expr: None,
        accel: None,
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    Pass { job, estimate: COST }
}

#[test]
fn compact_movie_expands_to_every_original_rgb_sample_and_its_duration() {
    let dir = tempfile::tempdir().unwrap();
    let [preview, target] = ["held.mov", "full.mov"].map(|name| dir.path().join(name).to_string_lossy().into_owned());
    let scene = scene(75, 105);
    let output = OutputModule::for_format(OutputFormat::Uncompressed);
    let settings = RenderSettings::default();
    let offer = HeldPreview { path: &preview, min_stride: 10, estimate: COST };
    let delivery = pass(&scene, &settings, &output, &target);
    let result = block_on(export_held_async(offer, delivery, WINDOW, &Cancellation::default(), &mut |_| true));
    assert!(result.delivery_fulfilled(), "{result:?}");
    let small = File::open(preview).unwrap();
    let full = File::open(target).unwrap();
    let (a, b) = (open(&small).unwrap(), open(&full).unwrap());
    let (x, y) = (&a.tracks[0], &b.tracks[0]);
    assert_eq!((x.width, x.height), (y.width, y.height));
    assert!(x.samples.len() * 10 <= y.samples.len());
    assert_eq!(a.duration * u64::from(b.timescale), b.duration * u64::from(a.timescale));
    let stride = y.samples.len() / x.samples.len();
    let mut changes = 0;
    let mut last = None;
    for (i, sample) in y.samples.iter().enumerate() {
        let held = &x.samples[i / stride];
        let at = sample.pts * i64::from(x.timescale);
        assert!((held.pts * i64::from(y.timescale)..(held.pts + i64::from(held.duration)) * i64::from(y.timescale)).contains(&at));
        let rgb = b.read_sample(&full, 0, i).unwrap();
        assert_eq!(a.read_sample(&small, 0, i / stride).unwrap(), rgb);
        changes += usize::from(last.as_ref().is_some_and(|p| p != &rgb));
        last = Some(rgb);
    }
    assert!(changes >= 2);
}

#[test]
fn off_grid_cut_at_a_batch_seam_and_single_frame_pulse_prevent_compaction() {
    for scene in [scene(15 + 64, 165), scene(75, 76)] {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("delivery.mov");
        let preview = dir.path().join("preview.mov");
        let settings = RenderSettings::default();
        let output = OutputModule::for_format(OutputFormat::Uncompressed);
        let mut delivery = pass(&scene, &settings, &output, target.to_str().unwrap());
        delivery.estimate = Duration::MAX;
        let offer = HeldPreview { path: preview.to_str().unwrap(), min_stride: 10, estimate: COST };
        let result = block_on(export_held_async(offer, delivery, WINDOW, &Cancellation::default(), &mut |_| true));
        assert!(matches!(result.status, Status::NotAdmitted { .. }));
        assert!(result.published.is_empty() && !preview.exists() && !target.exists());
    }
}

#[test]
fn cancellation_at_delivery_drain_preserves_a_complete_alpha_and_sound_preview() {
    let dir = tempfile::tempdir().unwrap();
    let [small, middle, target] = ["small.mov", "middle.mov", "delivery.mov"].map(|name| dir.path().join(name).to_string_lossy().into_owned());
    let scene = scene(75, 76);
    let settings = RenderSettings { time_span: TimeSpan::Custom { start: RATE.tick_of(74), end: RATE.tick_of(77) }, ..Default::default() };
    let output = OutputModule { format: OutputFormat::Uncompressed, channels: Channels::Rgba, audio: AudioOutput::On, ..Default::default() };
    let delivery = pass(&scene, &settings, &output, &target);
    let result = block_on(export_adaptive_async(
        &[&small, &middle],
        COST,
        delivery,
        WINDOW,
        &Cancellation::default(),
        &mut |event| !matches!(event, Event::Progress { index: 2, progress } if progress.done == progress.total),
    ));
    assert!(matches!(result.status, Status::Cancelled), "{result:?}");
    assert!(matches!(result.published.as_slice(), [p] if p.report.path == small));
    assert!(std::fs::metadata(middle).is_err() && std::fs::metadata(target).is_err());
    let file = File::open(small).unwrap();
    let movie = open(&file).unwrap();
    let video = movie.tracks.iter().find(|t| t.kind == TrackKind::Video).unwrap();
    let audio = movie.tracks.iter().find(|t| t.kind == TrackKind::Audio).unwrap();
    assert!(!audio.samples.is_empty());
    assert_eq!(video.samples.len() as u64, settings.frame_count(scene.0.comp(scene.1).unwrap()));
    assert!(video.samples.iter().all(|s| s.size == 4 * video.width * video.height));
}

#[test]
fn preflight_checks_even_the_names_a_large_budget_would_skip() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("delivery.mov");
    let small = dir.path().join("preview.mov");
    let scene = scene(75, 76);
    let output = OutputModule::for_format(OutputFormat::Uncompressed);
    let settings = RenderSettings::default();
    let delivery = pass(&scene, &settings, &output, target.to_str().unwrap());
    let paths = [small.to_str().unwrap(), target.to_str().unwrap()];
    let result = block_on(export_adaptive_async(&paths, COST, delivery, WINDOW, &Cancellation::default(), &mut |_| true));
    assert!(matches!(result.status, Status::Invalid { .. }));
    assert!(!small.exists() && !target.exists());
}

#[test]
fn late_link_does_not_displace_the_movie_available_at_the_deadline() {
    let receipt = |index, elapsed| Publication { index, elapsed, report: Report::default(), shared_frames: 0, cycle_frames: 0, observations: Vec::new() };
    let published = vec![receipt(0, WINDOW / 2), receipt(1, WINDOW)];
    let outcome = Outcome { status: Status::Deadline, delivery_index: 1, published, elapsed: WINDOW, deadline_missed: true };
    assert!(outcome.available_before(WINDOW / 2).is_none());
    assert!(outcome.available_before(WINDOW).unwrap().index < outcome.frontier().unwrap().index);
    assert!(!outcome.delivery_fulfilled());
}

#[test]
fn half_rate_proxy_retains_even_motion_but_cannot_predict_an_odd_flash() {
    use crate::frontier::{ProxyLadder, export_proxy_async};
    use effectcraft_project::{Keyframe, Value};

    let dir = tempfile::tempdir().unwrap();
    let [proxy, reference, target] = ["proxy.mov", "reference.mov", "full.mov"].map(|name| dir.path().join(name).to_string_lossy().into_owned());
    let rate = FrameRate::new(60, 1);
    let mut scene = scene(0, 165);
    let comp = scene.0.comp_mut(scene.1).unwrap();
    comp.width = 128;
    comp.height = 64;
    comp.background = [0.0; 3];
    comp.frame_rate = rate;
    let layer = &mut comp.layers[0];
    layer.props.prop_mut("transform/position").unwrap().keys =
        (0..6).map(|i| Keyframe::new(rate.tick_of(i), Value::Vec3([24.0 + 4.0 * i as f64, 32.0, 0.0]))).collect();
    layer.props.prop_mut("transform/opacity").unwrap().keys =
        (0..6).map(|i| Keyframe::new(rate.tick_of(i), Value::Scalar(if i == 3 { 0.0 } else { 100.0 }))).collect();
    let settings = RenderSettings { time_span: TimeSpan::Custom { start: rate.tick_of(0), end: rate.tick_of(6) }, ..Default::default() };
    let output = OutputModule::for_format(OutputFormat::Uncompressed);
    let control = RenderSettings { resolution: 0.5, ..settings.clone() };
    crate::export(&pass(&scene, &control, &output, &reference).job, &mut |_| true).unwrap();
    let delivery = pass(&scene, &settings, &output, &target);
    let ladder = ProxyLadder { paths: &[proxy.as_str()], first_estimate: COST, half_rate_first: true };
    let result = block_on(export_proxy_async(ladder, delivery, WINDOW, &Cancellation::default(), &mut |_| true));
    assert!(result.delivery_fulfilled(), "{result:?}");
    let read = |path| {
        let file = File::open(path).unwrap();
        let movie = open(&file).unwrap();
        let track = &movie.tracks[0];
        let samples: Vec<_> = (0..track.samples.len()).map(|i| movie.read_sample(&file, 0, i).unwrap()).collect();
        (movie.duration, movie.timescale, samples)
    };
    let (duration, scale, small) = read(proxy);
    let (original_duration, original_scale, truth) = read(reference);
    let (_, _, full) = read(target);
    assert_eq!(duration * u64::from(original_scale), original_duration * u64::from(scale));
    assert_eq!(small.len() * 2, truth.len());
    assert_eq!(full.len(), truth.len());
    assert!(small.iter().eq(truth.iter().step_by(2)));

    // Midpoint from the exact translation, two pixels at proxy scale.
    // An odd-only disappearance has the same endpoint transforms and pixels.
    let midpoint = |source: &[u8]| {
        let mut predicted = source.to_vec();
        for row in predicted.as_chunks_mut::<{ 64 * 3 }>().0.iter_mut() {
            row.rotate_right(2 * 3);
        }
        predicted
    };
    assert_eq!(midpoint(&small[0]), truth[1]);
    assert_ne!(midpoint(&small[1]), truth[3]);
    assert!(full[3].iter().all(|&v| v == 0) && full[2].iter().any(|&v| v != 0));
}

#[test]
fn half_rate_refuses_misaligned_start_odd_tail_or_a_forced_source_clock_before_writing() {
    use crate::frontier::{ProxyLadder, export_proxy_async};

    let dir = tempfile::tempdir().unwrap();
    let [proxy, target] = ["proxy.mov", "full.mov"].map(|name| dir.path().join(name).to_string_lossy().into_owned());
    let output = OutputModule::for_format(OutputFormat::Uncompressed);
    let mut scene = scene(0, 165);
    for (start, end, preserve) in [(1, 7, false), (0, 7, false), (0, 6, true)] {
        scene.0.comp_mut(scene.1).unwrap().preserve_frame_rate = preserve;
        let settings = RenderSettings { time_span: TimeSpan::Custom { start: RATE.tick_of(start), end: RATE.tick_of(end) }, ..Default::default() };
        let delivery = pass(&scene, &settings, &output, &target);
        let ladder = ProxyLadder { paths: &[proxy.as_str()], first_estimate: COST, half_rate_first: true };
        let result = block_on(export_proxy_async(ladder, delivery, WINDOW, &Cancellation::default(), &mut |_| true));
        assert!(matches!(result.status, Status::Invalid { .. }));
        assert!(dir.path().read_dir().unwrap().next().is_none());
    }
}

// The only animated input is a matte source with its video switch off.
// Frame 56 introduces a third pose exactly where classification restarts.
fn matte_loop() -> (Project, ItemId) {
    use effectcraft_project::{Keyframe, MatteKind, TrackMatte, Value};

    let (mut project, id) = scene(0, 165);
    let comp = project.comp(id).unwrap().clone();
    let mut matte = build::layer(&mut project, &comp, "Window", comp.layers[0].source.clone(), (32, 32), None);
    matte.switches.video = false;
    matte.props.prop_mut("transform/position").unwrap().keys = (0..120)
        .map(|i| {
            let x = if i == 56 {
                108.5
            } else if i % 2 == 0 {
                64.5
            } else {
                80.5
            };
            Keyframe::new(RATE.tick_of(i), Value::Vec3([x, 48.5, 0.0]))
        })
        .collect();
    let comp = project.comp_mut(id).unwrap();
    comp.background = [0.0; 3];
    comp.layers[0].track_matte = Some(TrackMatte { layer: matte.id, kind: MatteKind::Alpha });
    comp.layers.insert(0, matte);
    (project, id)
}

#[test]
fn recurring_matte_proxy_keeps_every_raw_sample_including_a_one_tick_exception() {
    let dir = tempfile::tempdir().unwrap();
    let [proxy, reference, target] = ["loop.mov", "control.mov", "requested.mov"].map(|name| dir.path().join(name).to_string_lossy().into_owned());
    let scene = matte_loop();
    let output = OutputModule::for_format(OutputFormat::Uncompressed);
    let settings = RenderSettings { time_span: TimeSpan::Custom { start: RATE.tick_of(0), end: RATE.tick_of(120) }, ..Default::default() };
    let control = RenderSettings { resolution: 0.5, ..settings.clone() };
    crate::export(&pass(&scene, &control, &output, &reference).job, &mut |_| true).unwrap();
    let mut delivery = pass(&scene, &settings, &output, &target);
    delivery.estimate = Duration::MAX;
    let result = block_on(export_adaptive_async(&[&proxy], COST, delivery, WINDOW, &Cancellation::default(), &mut |_| true));
    assert!(matches!(result.status, Status::NotAdmitted { .. }), "{result:?}");
    let receipt = result.frontier().unwrap();
    assert!(receipt.cycle_frames > receipt.report.frames / 2, "cycle_frames={} frames={}", receipt.cycle_frames, receipt.report.frames);
    assert!(!std::path::Path::new(&target).exists());

    let (a, b) = (File::open(proxy).unwrap(), File::open(reference).unwrap());
    let (actual, expected) = (open(&a).unwrap(), open(&b).unwrap());
    let (x, y) = (&actual.tracks[0], &expected.tracks[0]);
    assert_eq!((x.width, x.height, x.timescale, x.samples.len()), (y.width, y.height, y.timescale, y.samples.len()));
    for (i, (p, q)) in x.samples.iter().zip(&y.samples).enumerate() {
        assert_eq!((p.pts, p.duration), (q.pts, q.duration));
        assert_eq!(actual.read_sample(&a, 0, i).unwrap(), expected.read_sample(&b, 0, i).unwrap(), "frame {i}");
    }
    let at = |i| actual.read_sample(&a, 0, i).unwrap();
    assert_ne!(at(54), at(55));
    assert_ne!(at(54), at(56));
    assert_eq!(at(54), at(58));
}

#[test]
fn sparse_proxy_windows_share_planes_only_with_the_same_pose_and_packing() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::encode::Input;
    use crate::frontier::Cycle;
    use crate::pipeline::Held;
    use effectcraft_raster::yuv::Yuv420;

    let scene = matte_loop();
    let settings = RenderSettings { resolution: 0.5, time_span: TimeSpan::Custom { start: RATE.tick_of(0), end: RATE.tick_of(120) }, ..Default::default() };
    let output = OutputModule::for_format(OutputFormat::H264);
    let stop = AtomicBool::new(false);
    let mut request = pass(&scene, &settings, &output, "loop.mp4");
    request.job.options.stop = Some(&stop);
    let cx = crate::Cx::new(&request.job);
    let comp = cx.comp().unwrap();
    let (w, h) = crate::output_size(comp, &settings, &output);
    let size = (Channels::Rgb, w, h);
    let input = Input::Yuv420(Yuv420::default());
    let cache = Cycle::new(&cx, || true).unwrap();
    let first = block_on(cache.batch(&cx, &[0], size, input)).unwrap();
    let keys = [55, 56, 57, 58, 118];
    let later = block_on(cache.batch(&cx, &keys, size, input)).unwrap();
    assert!(Arc::ptr_eq(&first[0], &later[3]) && Arc::ptr_eq(&later[0], &later[2]));
    assert!(!Arc::ptr_eq(&first[0], &later[1]));
    for (k, picture) in keys.into_iter().zip(later) {
        let single = block_on(cx.movie_frames(comp, vec![k], &Held::new(), size, input));
        assert_eq!(picture.planes(8, w, h).unwrap(), single[0].planes(8, w, h).unwrap(), "frame {k}");
    }
    assert!(block_on(cache.batch(&cx, &[0], size, Input::Rgba8)).is_none());
    assert!(block_on(cache.batch(&cx, &[0], (Channels::Rgb, w + 2, h), input)).is_none());
    stop.store(true, Ordering::Release);
    assert!(block_on(cache.batch(&cx, &[0], size, input)).is_none());
}

#[test]
fn raw_replay_requires_the_actual_cached_picture_at_every_tick() {
    use crate::encode::Input;
    use crate::frontier::Cycle;

    let scene = matte_loop();
    let settings = RenderSettings { resolution: 0.5, ..Default::default() };
    let output = OutputModule::for_format(OutputFormat::Uncompressed);
    let request = pass(&scene, &settings, &output, "loop.mov");
    let cx = crate::Cx::new(&request.job);
    let (w, h) = crate::output_size(cx.comp().unwrap(), &settings, &output);
    let cache = Cycle::new(&cx, || true).unwrap();
    let frames = block_on(cache.batch(&cx, &[0, 1, 2], (Channels::Rgb, w, h), Input::Rgba8)).unwrap();
    let cells = cache.raw_slots(0, &frames).unwrap();
    assert!(std::ptr::eq(cells[0], cells[2]));
    assert!(!std::ptr::eq(cells[0], cells[1]));
    assert!(cache.raw_slots(1, &frames).is_none());
    let other = Cycle::new(&cx, || true).unwrap();
    let fresh = block_on(other.batch(&cx, &[0, 1, 2], (Channels::Rgb, w, h), Input::Rgba8)).unwrap();
    assert!(cache.raw_slots(0, &fresh).is_none());
}

#[test]
fn recurring_proxy_declines_motion_blur_broken_mattes_and_unfunded_retention() {
    use crate::frontier::Cycle;

    let mut scene = matte_loop();
    let output = OutputModule::for_format(OutputFormat::Uncompressed);
    let settings = RenderSettings { resolution: 0.5, ..Default::default() };
    let eligible = |scene: &(Project, ItemId), budget| {
        let mut request = pass(scene, &settings, &output, "loop.mov");
        request.job.options.cache_budget = budget;
        Cycle::new(&crate::Cx::new(&request.job), || true).is_some()
    };
    assert!(eligible(&scene, None));
    assert!(!eligible(&scene, Some(1)));
    scene.0.comp_mut(scene.1).unwrap().layers[0].switches.motion_blur = true;
    assert!(!eligible(&scene, None));
    let comp = scene.0.comp_mut(scene.1).unwrap();
    comp.layers[0].switches.motion_blur = false;
    comp.layers.remove(0);
    assert!(!eligible(&scene, None));
}

// All centers and both shutter endpoints match. Only the motion within
// the exposure changes. Frame 56 creates a third motion at a proof seam.
fn exposure_loop() -> (Project, ItemId) {
    use effectcraft_project::{Keyframe, Value};
    use effectcraft_time::Tick;

    let mut scene = matte_loop();
    let comp = scene.0.comp_mut(scene.1).unwrap();
    comp.enable_motion_blur = true;
    comp.shutter_phase = 0.0;
    comp.shutter_angle = 180.0;
    comp.motion_blur_samples = 4;
    comp.motion_blur_adaptive_limit = 64;
    comp.layers[0].props.prop_mut("transform/position").unwrap().keys.clear();
    let card = &mut comp.layers[1];
    card.switches.motion_blur = true;
    let keys = &mut card.props.prop_mut("transform/position").unwrap().keys;
    let quarter = RATE.tick_of(1).0 / 4;
    for i in 0..72 {
        let t = RATE.tick_of(i);
        let center = Value::Vec3([64.5, 48.5, 0.0]);
        let excursion = match i {
            56 => 96.5,
            _ if i % 2 == 0 => 72.5,
            _ => 80.5,
        };
        keys.push(Keyframe::new(t, center.clone()));
        keys.push(Keyframe::new(Tick(t.0 + quarter), Value::Vec3([excursion, 48.5, 0.0])));
        keys.push(Keyframe::new(Tick(t.0 + 2 * quarter), center));
    }
    scene
}

#[test]
fn equal_frame_centers_and_shutter_endpoints_cannot_erase_a_mid_exposure_matte_change() {
    let dir = tempfile::tempdir().unwrap();
    let [proxy, final_path, half, full] = ["proxy.mov", "final.mov", "half.mov", "full.mov"].map(|name| dir.path().join(name).to_string_lossy().into_owned());
    let scene = exposure_loop();
    let settings = RenderSettings { time_span: TimeSpan::Custom { start: RATE.tick_of(0), end: RATE.tick_of(72) }, ..Default::default() };
    let output = OutputModule::for_format(OutputFormat::Uncompressed);
    let delivery = pass(&scene, &settings, &output, &final_path);
    let result = block_on(export_adaptive_async(&[&proxy], COST, delivery, WINDOW, &Cancellation::default(), &mut |_| true));
    assert!(result.delivery_fulfilled(), "{result:?}");
    let [small, requested] = result.published.as_slice() else { panic!("expected both movies") };
    assert!(small.report.width < requested.report.width);
    for (receipt, path, resolution) in [(small, half, 0.5), (requested, full, 1.0)] {
        assert!(receipt.cycle_frames > receipt.report.frames / 2, "resolution {resolution}: cycle_frames={} frames={}", receipt.cycle_frames, receipt.report.frames);
        let control = RenderSettings { resolution, ..settings.clone() };
        crate::export(&pass(&scene, &control, &output, &path).job, &mut |_| true).unwrap();
        let (a, b) = (File::open(&receipt.report.path).unwrap(), File::open(path).unwrap());
        let (actual, expected) = (open(&a).unwrap(), open(&b).unwrap());
        let (x, y) = (&actual.tracks[0], &expected.tracks[0]);
        assert_eq!((x.width, x.height, x.timescale, x.samples.len()), (y.width, y.height, y.timescale, y.samples.len()));
        let at = |i| actual.read_sample(&a, 0, i).unwrap();
        assert_ne!(at(54), at(55));
        assert_ne!(at(54), at(56));
        assert_ne!(at(55), at(56));
        assert_eq!(at(54), at(58));
        for (i, (p, q)) in x.samples.iter().zip(&y.samples).enumerate() {
            assert_eq!((p.pts, p.duration), (q.pts, q.duration));
            assert_eq!(at(i), expected.read_sample(&b, 0, i).unwrap(), "scale {resolution}, frame {i}");
        }
    }
}

#[test]
fn shutter_proof_can_stop_before_the_window_finishes() {
    use crate::frontier::Cycle;
    use std::cell::Cell;

    let scene = exposure_loop();
    let settings = RenderSettings { resolution: 0.5, ..Default::default() };
    let output = OutputModule::for_format(OutputFormat::H264);
    let request = pass(&scene, &settings, &output, "loop.mp4");
    let cx = crate::Cx::new(&request.job);
    let calls = Cell::new(0);
    let cache = Cycle::new(&cx, || {
        calls.set(calls.get() + 1);
        calls.get() < 12
    });
    assert!(cache.is_none());
    assert!(calls.get() > 1);
}
