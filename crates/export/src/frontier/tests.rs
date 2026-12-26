use std::path::Path;
use std::time::{Duration, Instant};

use effectcraft_color::Label;
use effectcraft_project::{Comp, ItemKind, Project};
use effectcraft_render::{NoFootage, passes::block_on};
use effectcraft_time::FrameRate;

use super::ranked::{Floor, Forecast, Ranking, Request, export_ranked_async};
use super::{Cancellation, Event, Outcome, Pass, Publication, Run, Status};
use crate::jnd::Class;
use crate::render_queue::{H264Preset, OutputModule, RenderSettings, TimeSpan};
use crate::shot::{Budget, GopCap, RdPoint, ShotCurve};
use crate::{Job, JobOptions, Report};

mod anytime;

const WINDOW: Duration = Duration::from_secs(600);

fn run(
    dir: &Path,
    delivery_cost: Duration,
    class: Class,
    predict: &mut dyn FnMut(Request<'_, '_>) -> Option<Forecast>,
    notify: &mut dyn FnMut(Event<'_>) -> bool,
) -> Outcome {
    exercise(dir, delivery_cost, class, predict, notify, None)
}

fn exercise(
    dir: &Path,
    delivery_cost: Duration,
    class: Class,
    predict: &mut dyn FnMut(Request<'_, '_>) -> Option<Forecast>,
    notify: &mut dyn FnMut(Event<'_>) -> bool,
    audited_group_cap: Option<u64>,
) -> Outcome {
    let mut project = Project::default();
    let rate = FrameRate::FPS_25;
    let comp = Comp::new(64, 64, rate, rate.tick_of(2));
    let id = project.add_item("Movie", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let outputs =
        [500, 1000, 2000, 4000].map(|bitrate_kbps| OutputModule { bitrate_kbps, h264_preset: H264Preset::Speed, keyframe_interval: 1, ..Default::default() });
    let paths = ["slow.mp4", "fast.mp4", "better.mp4", "delivery.mp4"].map(|name| dir.join(name).to_string_lossy().into_owned());
    let pass = |index: usize, estimate| Pass {
        estimate,
        job: Job {
            project: &project,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: id,
            settings: &settings,
            output: &outputs[index],
            path: &paths[index],
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: true, ..Default::default() },
        },
    };
    let previews = (0..3).map(|index| pass(index, Duration::from_millis(1))).collect();
    let (missing_loss, max_loss) = if audited_group_cap.is_some() { (1_000_000_000, 500_000_000) } else { (100, 80) };
    let shots = [0, 1].map(|i| Floor { frames: i..i + 1, class, missing_loss, max_loss });
    let max_bits = audited_group_cap.unwrap_or(1000);
    let groups = [1, 2].map(|end| GopCap { end, max_bits });
    let ranking = Ranking { shots: &shots, groups: &groups, video: Budget { max_bits: 2 * max_bits, max_encode_us: 10_000_000 }, predict };
    let delivery = pass(3, delivery_cost);
    let cancel = Cancellation::default();
    if audited_group_cap.is_some() {
        let audit = super::Audit { cache_bytes: 1 << 20, max_error: &[255, 255] };
        block_on(super::ranked::export_audited_async(previews, delivery, ranking, audit, WINDOW, &cancel, notify))
    } else {
        block_on(export_ranked_async(previews, delivery, ranking, WINDOW, &cancel, notify))
    }
}

fn forecast(request: &Request<'_, '_>, losses: [u64; 2], seconds: u64) -> Forecast {
    let issued = Instant::now();
    let curves = losses
        .into_iter()
        .zip(0_u64..)
        .map(|(estimated_distortion, start)| ShotCurve {
            frames: start..start + 1,
            alternatives: vec![RdPoint { qp_base: 0, preset: 0, estimated_gop_bits: vec![500], estimated_encode_us: 100, estimated_distortion }],
        })
        .collect();
    Forecast { setting: request.setting, issued, expires: issued + WINDOW, curves, overhead: Duration::from_secs(seconds), margin: Duration::from_millis(1) }
}

#[test]
fn direct_delivery_bypasses_preview_work() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut called = false;
    let outcome = run(
        dir.path(),
        WINDOW / 2,
        Class::Background,
        &mut |_| {
            called = true;
            None
        },
        &mut |_| true,
    );
    assert!(!called && outcome.delivery_fulfilled());
    assert!(matches!(outcome.published.as_slice(), [p] if p.index == outcome.delivery_index));
    assert!(dir.path().join("delivery.mp4").is_file());
    Ok(())
}

#[test]
fn protected_content_never_reaches_the_model() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    for class in [Class::Unknown, Class::Text, Class::Face, Class::Logo] {
        let mut called = false;
        let outcome = run(
            dir.path(),
            Duration::MAX,
            class,
            &mut |_| {
                called = true;
                None
            },
            &mut |_| true,
        );
        assert!(!called && outcome.frontier().is_none());
        assert!(matches!(outcome.status, Status::NotAdmitted { .. }));
    }
    Ok(())
}

#[test]
fn a_new_forecast_can_veto_a_planned_upgrade() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut repriced = false;
    let mut predict = |request: Request<'_, '_>| {
        Some(match request.index {
            0 => forecast(&request, [60, 60], 3),
            1 => forecast(&request, [30, 30], 1),
            _ if request.published.is_empty() => forecast(&request, [10, 10], 5),
            _ => {
                repriced = true;
                // Lower total loss but a regression in the last shot.
                forecast(&request, [0, 40], 1)
            }
        })
    };
    let outcome = run(dir.path(), Duration::MAX, Class::Background, &mut predict, &mut |_| true);
    assert!(repriced && matches!(outcome.status, Status::NotAdmitted { .. }));
    assert!(matches!(outcome.published.as_slice(), [p] if p.report.path.ends_with("fast.mp4")));
    assert!(dir.path().join("fast.mp4").is_file());
    assert!(!dir.path().join("slow.mp4").exists() && !dir.path().join("better.mp4").exists());
    Ok(())
}

#[test]
fn expired_over_cap_and_over_budget_predictions_do_no_work() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut predict = |request: Request<'_, '_>| {
        let mut price = forecast(&request, [0, 0], 1);
        match request.index {
            0 => price.expires = price.issued,
            1 => price.curves[0].alternatives[0].estimated_gop_bits = vec![1100],
            _ => price.overhead = WINDOW,
        }
        Some(price)
    };
    let mut events = 0;
    let outcome = run(dir.path(), Duration::MAX, Class::Background, &mut predict, &mut |_| {
        events += 1;
        true
    });
    assert!(matches!(outcome.status, Status::NotAdmitted { .. }));
    assert_eq!(events, 0);
    assert!(dir.path().read_dir()?.next().is_none());
    Ok(())
}

#[test]
fn cancelling_upgrade_at_final_progress_keeps_the_first_movie() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut predict = |request: Request<'_, '_>| match request.index {
        1 => Some(forecast(&request, [30, 30], 1)),
        2 => Some(forecast(&request, [10, 10], 5)),
        _ => None,
    };
    let outcome = run(
        dir.path(),
        Duration::MAX,
        Class::Background,
        &mut predict,
        &mut |event| !matches!(event, Event::Progress { index: 2, progress } if progress.done == progress.total),
    );
    assert!(matches!(outcome.status, Status::Cancelled));
    assert!(matches!(outcome.published.as_slice(), [p] if p.report.path.ends_with("fast.mp4")));
    assert!(dir.path().join("fast.mp4").metadata()?.len() > 0);
    assert!(!dir.path().join("better.mp4").exists() && !dir.path().join("delivery.mp4").exists());
    Ok(())
}

#[test]
fn a_late_link_retains_its_receipt_without_fulfilling_delivery() {
    let mut published = Vec::new();
    let mut run = Run { start: Instant::now(), budget: WINDOW, cancel: &Cancellation::default(), notify: &mut |_| true };
    let receipt = Publication { index: 0, report: Report::default(), shared_frames: 0, cycle_frames: 0, observations: Vec::new(), elapsed: WINDOW };
    assert!(matches!(run.record(receipt, &mut published, true), Err(Status::Deadline)));
    assert!(!published.is_empty());
}

#[test]
fn a_failure_cannot_mask_an_elapsed_deadline() {
    let run = Run { start: Instant::now(), budget: Duration::ZERO, cancel: &Cancellation::default(), notify: &mut |_| true };
    let outcome = run.finish(Status::Failed(crate::io("link failed")), 0, Vec::new());
    assert!(outcome.deadline_missed && matches!(outcome.status, Status::Failed(_)));
}

#[test]
fn only_compatible_full_span_previews_supply_delivery_inputs() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut project = Project::default();
    let rate = FrameRate::FPS_25;
    let mut comp = Comp::new(64, 64, rate, rate.tick_of(3));
    let item = project.add_item(
        "Pulse",
        Label::Sandstone,
        None,
        ItemKind::Solid(effectcraft_project::Solid { color: [1.0, 0.0, 0.0], width: 64, height: 64, pixel_aspect: 1.0 }),
    );
    let mut pulse = effectcraft_project::build::layer(&mut project, &comp, "Pulse", effectcraft_project::LayerSource::Solid { item }, (64, 64), None);
    pulse.in_point = rate.tick_of(1);
    pulse.out_point = rate.tick_of(2);
    comp.layers.push(pulse);
    let id = project.add_item("Movie", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let footage = NoFootage;
    let delivery = OutputModule::default();
    let preview = OutputModule { bitrate_kbps: delivery.bitrate_kbps / 2, h264_preset: H264Preset::Speed, ..delivery.clone() };
    let mut changed = preview.clone();
    changed.crop.enabled = true;
    let mut baseline = None;
    // The middle budget can retain one allocation. The pulse must break
    // the hold even though both of its neighbours are blank.
    let cases = [(&preview, 1, false), (&preview, 8192, false), (&preview, 1 << 20, true), (&changed, 1 << 20, false)];
    for (i, (output, room, reuse)) in cases.into_iter().enumerate() {
        let paths = ["preview", "delivery"].map(|name| dir.path().join(format!("{name}-{i}.mp4")).to_string_lossy().into_owned());
        let pass = |output, index: usize| Pass {
            estimate: Duration::from_secs(1),
            job: Job {
                project: &project,
                footage: &footage,
                expr: None,
                accel: None,
                comp: id,
                settings: &settings,
                output,
                path: &paths[index],
                sink: None,
                nested_switches: true,
                options: JobOptions { strict_footage: true, ..Default::default() },
            },
        };
        let result = block_on(super::export_shared_async(vec![pass(output, 0)], pass(&delivery, 1), room, WINDOW, &Cancellation::default(), &mut |_| true));
        assert!(result.delivery_fulfilled());
        let final_movie = &result.published[1];
        assert_eq!(final_movie.shared_frames, if reuse { final_movie.report.frames } else { 0 });
        let bytes = std::fs::read(&paths[1])?;
        assert_eq!(baseline.get_or_insert_with(|| bytes.clone()), &bytes);
    }
    Ok(())
}

#[test]
fn a_cheap_forecast_cannot_publish_an_over_cap_movie() -> std::io::Result<()> {
    for cap in [1, 1_000_000] {
        let dir = tempfile::tempdir()?;
        let mut predict = |request: Request<'_, '_>| {
            if request.index != 1 {
                return None;
            }
            let mut prediction = forecast(&request, [0, 0], 1);
            for curve in &mut prediction.curves {
                curve.alternatives[0].estimated_gop_bits = vec![1];
            }
            Some(prediction)
        };
        let mut progress = false;
        let mut notify = |event: Event<'_>| {
            progress |= matches!(event, Event::Progress { .. });
            true
        };
        let outcome = exercise(dir.path(), Duration::MAX, Class::Background, &mut predict, &mut notify, Some(cap));
        assert!(progress && !outcome.delivery_fulfilled());
        if cap == 1 {
            assert!(matches!(outcome.status, Status::Failed(_)));
            assert!(outcome.published.is_empty() && dir.path().read_dir()?.next().is_none());
        } else {
            assert!(matches!(outcome.status, Status::NotAdmitted { .. }));
            assert!(matches!(outcome.published.as_slice(), [p] if p.observations.len() == 2 && p.observations.iter().all(|o| o.video_bits > 1)));
            assert!(dir.path().join("fast.mp4").is_file());
        }
    }
    Ok(())
}

#[test]
fn autotune_publishes_only_the_winning_preset_after_actual_decode() -> std::io::Result<()> {
    let mut project = Project::default();
    let rate = FrameRate::FPS_25;
    let comp = Comp::new(64, 64, rate, rate.tick_of(2));
    let id = project.add_item("Movie", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let output = OutputModule { keyframe_interval: 1, ..Default::default() };
    for cap in [1, 1_000_000] {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("tuned.mp4").to_string_lossy().into_owned();
        let job = Job {
            project: &project,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: id,
            settings: &settings,
            output: &output,
            path: &path,
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: true, ..Default::default() },
        };
        let mut seen = Vec::new();
        let mut predict = |request: Request<'_, '_>| {
            seen.push(request.job.output.h264_preset);
            assert_eq!(request.job.output.bitrate_kbps, output.bitrate_kbps);
            // Quality would win by distortion, but its all-in cost cannot fit.
            // Balanced is slower and bigger for the same loss as Speed.
            let mut price = match request.index {
                2 => forecast(&request, [0, 0], WINDOW.as_secs()),
                1 => forecast(&request, [1, 1], 2),
                _ => forecast(&request, [1, 1], 1),
            };
            for curve in &mut price.curves {
                curve.alternatives[0].preset = request.index as u8;
                curve.alternatives[0].estimated_gop_bits = vec![cap.min(1 + request.index as u64)];
            }
            Some(price)
        };
        let shots = [0, 1].map(|i| Floor { frames: i..i + 1, class: Class::Background, missing_loss: u64::MAX, max_loss: 500_000_000 });
        let groups = [1, 2].map(|end| GopCap { end, max_bits: cap });
        let ranking = Ranking { shots: &shots, groups: &groups, video: Budget { max_bits: 2 * cap, max_encode_us: 10_000_000 }, predict: &mut predict };
        let audit = super::Audit { cache_bytes: 1 << 20, max_error: &[255, 255] };
        let pass = Pass { job, estimate: Duration::from_millis(1) };
        let tuned = block_on(super::ranked::export_autotuned_async(pass, ranking, audit, WINDOW, &Cancellation::default(), &mut |_| true));
        assert_eq!(seen, [H264Preset::Speed, H264Preset::Balanced, H264Preset::Quality]);
        assert_eq!(tuned.selected, Some(H264Preset::Speed));
        assert_eq!(output.h264_preset, H264Preset::Balanced);
        if cap == 1 {
            assert!(matches!(tuned.outcome.status, Status::Failed(_)));
            assert!(tuned.outcome.published.is_empty() && dir.path().read_dir()?.next().is_none());
        } else {
            assert!(tuned.outcome.delivery_fulfilled(), "{:?}", tuned.outcome);
            assert!(matches!(tuned.outcome.published.as_slice(), [p] if p.observations.len() == 2 && p.report.path == path));
            assert!(Path::new(&path).is_file());
        }
    }
    Ok(())
}

#[test]
fn measured_profiles_stay_private_and_cannot_cross_rate_or_expiry() -> std::io::Result<()> {
    use super::ranked::{Setting, calibration::calibrate_async, export_autotuned_async};

    let dir = tempfile::tempdir()?;
    let mut project = Project::default();
    let rate = FrameRate::FPS_25;
    let comp = Comp::new(64, 64, rate, rate.tick_of(2));
    let id = project.add_item("Movie", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let output = OutputModule::default();
    let changed = OutputModule { bitrate_kbps: output.bitrate_kbps / 2, ..output.clone() };
    let path = dir.path().join("calibrated.mp4").to_string_lossy().into_owned();
    let footage = NoFootage;
    let job = |output| Job {
        project: &project,
        footage: &footage,
        expr: None,
        accel: None,
        comp: id,
        settings: &settings,
        output,
        path: &path,
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    let source = job(&output);
    let cancel = Cancellation::default();
    let margin = Duration::from_millis(1);
    let audit = super::Audit { cache_bytes: 1 << 20, max_error: &[255] };
    let profile = block_on(calibrate_async(&source, Class::Background, audit.cache_bytes, WINDOW, &cancel)).unwrap();
    assert_eq!(profile.shared_frames, 2 * settings.frame_count(project.comp(id).unwrap()));
    assert!(dir.path().read_dir()?.next().is_none());
    for (module, valid_for) in [(&changed, WINDOW), (&output, Duration::ZERO)] {
        let candidate = job(module);
        let setting = Setting::H264 { kbps: module.bitrate_kbps, preset: module.h264_preset };
        let request = Request { index: 1, job: &candidate, setting, published: &[], remaining: WINDOW };
        assert!(profile.forecast(request, valid_for, margin, audit.max_error).is_none());
    }
    let mut measured = Vec::new();
    let mut predict = |request: Request<'_, '_>| {
        let price = profile.forecast(request, WINDOW, margin, audit.max_error)?;
        measured.push(price.curves[0].alternatives[0].clone());
        Some(price)
    };
    let shots = [Floor { frames: 0..2, class: Class::Background, missing_loss: u64::MAX, max_loss: u64::MAX }];
    let groups = [GopCap { end: 2, max_bits: u64::MAX }];
    let ranking = Ranking { shots: &shots, groups: &groups, video: Budget { max_bits: u64::MAX, max_encode_us: u64::MAX }, predict: &mut predict };
    let pass = Pass { job: job(&output), estimate: margin };
    let tuned = block_on(export_autotuned_async(pass, ranking, audit, WINDOW, &cancel, &mut |_| true));
    assert!(tuned.outcome.delivery_fulfilled(), "{:?}", tuned.outcome);
    assert_eq!(measured.len(), 3);
    let actual = tuned.outcome.published[0].observations[0];
    let winner = &measured[tuned.outcome.delivery_index];
    assert_eq!((actual.loss, actual.video_bits), (winner.estimated_distortion, winner.estimated_gop_bits[0]));
    assert!(measured.iter().all(|p| (p.estimated_distortion, p.estimated_gop_bits[0]) >= (actual.loss, actual.video_bits)));
    Ok(())
}

#[test]
fn unsupported_content_and_insufficient_uhd_memory_never_start_trials() -> std::io::Result<()> {
    use super::ranked::calibration::calibrate_async;
    use crate::render_queue::{AudioOutput, Channels, CodecProfile, OutputFormat, Resize, VideoCodecOptions};

    let dir = tempfile::tempdir()?;
    let path = dir.path().join("declined.mp4").to_string_lossy().into_owned();
    let mut project = Project::default();
    let rate = FrameRate::FPS_25;
    let comp = Comp::new(64, 64, rate, rate.tick_of(2));
    let id = project.add_item("Movie", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let resize = |width, height| Resize { enabled: true, width, height, lock_aspect: false, ..Default::default() };
    let deep = VideoCodecOptions { profile: CodecProfile::Main10, ..Default::default() };
    let cases = [
        (OutputModule::default(), Class::Text),
        (OutputModule::default(), Class::Unknown),
        (OutputModule { channels: Channels::Rgba, ..Default::default() }, Class::Background),
        (OutputModule { audio: AudioOutput::On, ..Default::default() }, Class::Background),
        (OutputModule { format: OutputFormat::Hevc, codec: deep, ..Default::default() }, Class::Background),
        (OutputModule { resize: resize(63, 64), ..Default::default() }, Class::Background),
        (OutputModule { resize: resize(3840, 2160), ..Default::default() }, Class::Background),
    ];
    for (output, class) in cases {
        let job = Job {
            project: &project,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: id,
            settings: &settings,
            output: &output,
            path: &path,
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: true, ..Default::default() },
        };
        let result = block_on(calibrate_async(&job, class, 1 << 20, WINDOW, &Cancellation::default()));
        assert!(matches!(result, Err(Status::Failed(crate::ExportError::Unsupported(_)))));
        assert!(dir.path().read_dir()?.next().is_none());
    }
    Ok(())
}

#[test]
fn compact_calibration_matches_fresh_delivery_for_each_preset() -> std::io::Result<()> {
    use effectcraft_project::{LayerSource, Solid, build};

    use super::ranked::{calibration::calibrate_async, export_autotuned_async};

    let dir = tempfile::tempdir()?;
    let mut project = Project::default();
    let rate = FrameRate::FPS_25;
    let mut comp = Comp::new(64, 64, rate, rate.tick_of(12));
    let solid = Solid { color: [0.8, 0.25, 0.4], width: 32, height: 32, pixel_aspect: 1.0 };
    let item = project.add_item("Card", Label::Red, None, ItemKind::Solid(solid));
    let layer = build::layer(&mut project, &comp, "Card", LayerSource::Solid { item }, (32, 32), None);
    comp.layers.push(layer);
    let id = project.add_item("Movie", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let output = OutputModule { keyframe_interval: 1, ..Default::default() };
    let path = dir.path().join("private.mp4").to_string_lossy().into_owned();
    let source = Job {
        project: &project,
        footage: &NoFootage,
        expr: None,
        accel: None,
        comp: id,
        settings: &settings,
        output: &output,
        path: &path,
        sink: None,
        nested_switches: true,
        options: JobOptions { strict_footage: true, ..Default::default() },
    };
    let cancel = Cancellation::default();
    // Twelve 6 KiB pictures cannot fit separately in this reservation.
    let profile = block_on(calibrate_async(&source, Class::Background, 8192, WINDOW, &cancel)).unwrap();
    let groups: Vec<_> = (1..=12).map(|end| GopCap { end, max_bits: u64::MAX }).collect();
    assert_eq!(profile.shared_frames, 2 * groups.len() as u64);
    assert!(dir.path().read_dir()?.next().is_none());
    let shots: Vec<_> = groups
        .iter()
        .map(|g| Floor { frames: g.end - 1..g.end, class: Class::Background, missing_loss: u64::MAX, max_loss: u64::MAX })
        .collect();
    let audit = super::Audit { cache_bytes: 1 << 20, max_error: &[255; 12] };
    for slot in 0..3 {
        let mut expected = Vec::new();
        let mut predict = |request: Request<'_, '_>| {
            if request.index != slot {
                return None;
            }
            let price = profile.forecast(request, WINDOW, Duration::from_millis(1), audit.max_error)?;
            for curve in &price.curves {
                let point = &curve.alternatives[0];
                expected.push((point.estimated_distortion, point.estimated_gop_bits[0]));
            }
            Some(price)
        };
        let video = Budget { max_bits: u64::MAX, max_encode_us: u64::MAX };
        let ranking = Ranking { shots: &shots, groups: &groups, video, predict: &mut predict };
        let fresh = dir.path().join(format!("fresh-{slot}.mp4")).to_string_lossy().into_owned();
        let job = Job { path: &fresh, options: JobOptions { strict_footage: true, ..Default::default() }, ..source };
        let pass = Pass { job, estimate: Duration::from_millis(1) };
        let tuned = block_on(export_autotuned_async(pass, ranking, audit, WINDOW, &cancel, &mut |_| true));
        assert!(tuned.outcome.delivery_fulfilled(), "{:?}", tuned.outcome);
        let actual = &tuned.outcome.published[0];
        assert_eq!(actual.shared_frames, 0);
        assert_eq!(expected.len(), groups.len());
        assert!(actual.observations.iter().map(|o| (o.loss, o.video_bits)).eq(expected));
    }
    Ok(())
}
