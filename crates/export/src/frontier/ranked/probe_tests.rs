use std::sync::atomic::AtomicBool;

use effectcraft_color::Label;
use effectcraft_project::{Comp, ItemKind, Project};
use effectcraft_render::NoFootage;
use effectcraft_time::FrameRate;

use super::*;
use crate::JobOptions;
use crate::render_queue::{RenderSettings, TimeSpan};
use crate::shot::RdPoint;

// Exercise the real selection round without exporting a movie or sleeping.
// The first two entries resolve to the same preset and effective 100 kb/s.
// The third uses a different rate and must still be priced independently.
fn round(first: u64, alias_ms: u64, validity: Duration, stopped: bool) -> (Vec<usize>, Result<usize, Status>) {
    let mut project = Project::default();
    let rate = FrameRate::FPS_25;
    let comp = Comp::new(64, 64, rate, rate.tick_of(1));
    let id = project.add_item("Movie", Label::Sandstone, None, ItemKind::Comp(comp.into()));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let outputs = [90, 100, 200, 400].map(|bitrate_kbps| OutputModule { bitrate_kbps, h264_preset: H264Preset::Speed, ..Default::default() });
    let stop = AtomicBool::new(stopped);
    let pass = |index: usize, ms| Pass {
        estimate: Duration::from_millis(ms),
        job: Job {
            project: &project,
            footage: &NoFootage,
            expr: None,
            accel: None,
            comp: id,
            settings: &settings,
            output: &outputs[index],
            path: ["a.mp4", "b.mp4", "c.mp4", "delivery.mp4"][index],
            sink: None,
            nested_switches: true,
            options: JobOptions { strict_footage: true, stop: (index == 1).then_some(&stop), ..Default::default() },
        },
    };
    let candidates = [10, alias_ms, 30]
        .into_iter()
        .enumerate()
        .map(|(index, ms)| {
            let pass = pass(index, ms);
            Candidate { index, setting: Setting::read(pass.job.output).unwrap(), destination: pass.job.path.into(), pass }
        })
        .collect::<Vec<_>>();
    let delivery = pass(3, 2000);
    let shots = [Floor { frames: 0..1, class: Class::Background, missing_loss: 100, max_loss: 90 }];
    let groups = [GopCap { end: 1, max_bits: 1000 }];
    let layout = layout(&delivery.job, &shots, &groups).unwrap();
    let mut calls = Vec::new();
    let mut predict = |request: Request<'_, '_>| {
        calls.push(request.index);
        let issued = Instant::now();
        let loss = if request.index == 0 { first } else { 0 };
        let point = RdPoint { qp_base: 0, preset: 0, estimated_gop_bits: vec![500], estimated_encode_us: 100, estimated_distortion: loss };
        Some(Forecast {
            setting: request.setting,
            issued,
            expires: issued + if request.index == 0 { validity } else { Duration::from_secs(2) },
            curves: vec![ShotCurve { frames: 0..1, alternatives: vec![point] }],
            overhead: Duration::from_millis(1),
            margin: Duration::from_millis(1),
        })
    };
    let mut ranking = Ranking { shots: &shots, groups: &groups, video: Budget { max_bits: 1000, max_encode_us: 1000 }, predict: &mut predict };
    let reference = Reference { losses: vec![100], expires: None };
    let run = Run { start: Instant::now(), budget: Duration::from_secs(1), cancel: &Cancellation::default(), notify: &mut |_| true };
    let selected = run.choose(&candidates, &delivery, &mut ranking, &layout, &reference, &[]).map(|score| score.slot);
    (calls, selected)
}

#[test]
fn skip_only_a_duplicate_that_cannot_beat_the_validated_score() {
    let long = Duration::from_secs(2);
    // At equal gain per unit time the earlier, faster winner is retained.
    let (calls, pick) = round(50, 20, long, false);
    assert_eq!(calls, [0, 2]);
    assert_eq!(pick.unwrap(), 0);
    let (calls, pick) = round(0, 10, long, false);
    assert_eq!(calls, [0, 2]);
    assert_eq!(pick.unwrap(), 0);
    // A small shift across that bound can make the other destination win.
    for (loss, floor) in [(51, 20), (50, 19), (0, 5), (91, 20)] {
        let (calls, pick) = round(loss, floor, long, false);
        assert_eq!(calls, [0, 1, 2]);
        assert_eq!(pick.unwrap(), 1);
    }
}

#[test]
fn expiring_evidence_and_stop_flags_are_never_elided() {
    for validity in [Duration::ZERO, Duration::from_millis(500)] {
        let (calls, _) = round(0, 20, validity, false);
        assert_eq!(calls, [0, 1, 2]);
    }
    let (calls, pick) = round(0, 20, Duration::from_secs(2), true);
    assert_eq!(calls, [0]);
    assert!(matches!(pick, Err(Status::Cancelled)));
}
