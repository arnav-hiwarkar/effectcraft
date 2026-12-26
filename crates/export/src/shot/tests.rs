use effectcraft_project::{BitDepth, Comp};
use effectcraft_raster::yuv::{Frame420, Planes};
use effectcraft_time::FrameRate;

use super::*;
use crate::jnd::{self, Approximation, Backend, Block, Boundary, Class, Decline, FrameKey, Scene, Viewing};
use crate::render_queue::{CodecProfile, OutputModule, RateControlMode, RenderSettings, TimeSpan, VideoCodecOptions};

fn point(qp_base: u8, bits: u64, estimated_encode_us: u64, estimated_distortion: u64) -> RdPoint {
    RdPoint { qp_base, preset: 0, estimated_gop_bits: vec![bits], estimated_encode_us, estimated_distortion }
}

#[test]
fn fixed_forecasts_match_full_search_including_validation_and_overflow() {
    let caps = [GopCap { end: 2, max_bits: 8 }, GopCap { end: 4, max_bits: 10 }, GopCap { end: 5, max_bits: u64::MAX }];
    let layout = ShotLayout { shots: vec![Shot { frames: 0..4, gops: &caps[..2] }, Shot { frames: 4..5, gops: &caps[2..] }] };
    let mut curves = [
        ShotCurve { frames: 0..4, alternatives: vec![RdPoint { estimated_gop_bits: vec![7, 9], ..point(20, 1, 3, u64::MAX) }] },
        ShotCurve { frames: 4..5, alternatives: vec![point(20, 1, 2, 5)] },
    ];
    let compare = |curves: &[ShotCurve], max_bits, max_encode_us| {
        let budget = Budget { max_bits, max_encode_us };
        assert_eq!(layout.estimate_fixed(curves, budget), layout.allocate(curves, budget).map(|plan| plan.estimate));
    };
    compare(&curves, 17, 5);
    compare(&curves, 16, 5);
    compare(&curves, 17, 4);
    curves[1].alternatives[0].estimated_encode_us = u64::MAX;
    compare(&curves, u64::MAX, u64::MAX);
    curves[1].alternatives[0] = point(20, u64::MAX, 2, 5);
    compare(&curves, u64::MAX, u64::MAX);
    curves[1].alternatives[0] = point(20, 1, 2, 5);
    curves[0].alternatives[0].estimated_gop_bits.swap(0, 1);
    compare(&curves, 17, 5);
    // The malformed tail must still be reported after an over-cap prefix.
    curves[1].alternatives[0].estimated_gop_bits.clear();
    compare(&curves, 17, 5);
}

fn guard<'a>(profile: CodecProfile, cuts: &[u64], caps: &'a [GopCap]) -> (HevcGuard<'a>, u8) {
    let rate = FrameRate::FPS_25;
    let comp = Comp::new(19, 17, rate, rate.tick_of(caps.last().unwrap().end as i64));
    let settings = RenderSettings { time_span: TimeSpan::LengthOfComp, ..Default::default() };
    let codec = VideoCodecOptions { profile, rate_control: RateControlMode::Quality, ..Default::default() };
    let output = OutputModule { format: OutputFormat::Hevc, codec, ..Default::default() };
    let export = ExportPlan::resolve(&comp, &settings, &output, BitDepth::Bpc8);
    (HevcGuard::new(&export, cuts, caps).unwrap(), codec.hevc_qp())
}

fn scene(index: u64, blocks: &[Block]) -> Scene<'_> {
    Scene { key: FrameKey { index, width: 18, height: 16 }, blocks, boundary: Boundary::Continuous, viewing: Viewing::Typical }
}

fn textured() -> Frame420 {
    Frame420::Bits8(Planes { y: [16, 235].repeat(144), u: vec![128; 72], v: vec![128; 72] })
}

const BACKGROUND: Block = Block { class: Class::Background, motion_px: 8, grain_variance: 0 };
const VIDEO: Budget = Budget { max_bits: 100, max_encode_us: 100 };

#[test]
fn guard_preserves_the_only_prefix_that_can_afford_the_last_shot() {
    let caps = [GopCap { end: 12, max_bits: 20 }, GopCap { end: 24, max_bits: 20 }];
    let (mut guard, base) = guard(CodecProfile::Main, &[12], &caps);
    let picture = textured();
    let blocks = [BACKGROUND; 2];
    let curves = [
        ShotCurve { frames: 0..12, alternatives: vec![point(base + 1, 8, 2, 2), point(base, 9, 3, 3)] },
        ShotCurve { frames: 12..24, alternatives: vec![point(base + 1, 10, 1, 1)] },
    ];
    let mut ledger = jnd::Budget::new(48);
    ledger.charge(Approximation::BoundedRewrite, Some(24)).unwrap();
    assert_eq!(guard.observe_hold(&picture, scene(0, &blocks), 13), Err(GuardError::Coverage));
    guard.observe_hold(&picture, scene(0, &blocks), 12).unwrap();
    assert_eq!(guard.allocate(&curves, VIDEO, &mut ledger), Err(GuardError::Coverage));
    guard.observe_hold(&picture, scene(12, &blocks), 12).unwrap();
    let mut short = jnd::Budget::new(ledger.remaining() - 1);
    assert_eq!(guard.allocate(&curves, VIDEO, &mut short), Err(GuardError::Allocation(ShotError::Infeasible)));
    assert_eq!(short.spent_on_qp(), 0);
    let plan = guard.allocate(&curves, VIDEO, &mut ledger).unwrap();
    assert_eq!(plan.selections[0].point.qp_base, base);
    assert_eq!(ledger.remaining(), 0);
    let frame = scene(0, &blocks);
    assert_eq!(ledger.propose(Backend::Analysis, frame.key, &picture, frame, 0).unwrap_err(), Decline::AlreadyAllocated);
}

#[test]
fn late_logo_on_clipped_edge_vetoes_entire_shot_and_deep_validation_survives_veto() {
    let caps = [GopCap { end: 3, max_bits: 20 }];
    let (mut guard, base) = guard(CodecProfile::Main10, &[], &caps);
    let blocks = [BACKGROUND; 2];
    let mut planes = Planes { y: [64, 940].repeat(144), u: vec![512; 72], v: vec![512; 72] };
    let deep = Frame420::Bits10(planes.clone());
    assert_eq!(guard.observe(&textured(), scene(0, &blocks)), Err(GuardError::Coverage));
    guard.observe(&deep, scene(0, &blocks)).unwrap();
    let clipped = [BACKGROUND, Block { class: Class::Logo, ..BACKGROUND }];
    guard.observe(&deep, scene(1, &clipped)).unwrap();
    planes.v[71] = 1024;
    assert_eq!(guard.observe(&Frame420::Bits10(planes), scene(2, &blocks)), Err(GuardError::Evidence(Decline::InvalidPlane)));
    guard.observe(&deep, scene(2, &blocks)).unwrap();
    let curves = [ShotCurve { frames: 0..3, alternatives: vec![point(base + 1, 1, 1, 1), point(base, 10, 2, 2)] }];
    let mut ledger = jnd::Budget::new(100);
    let plan = guard.allocate(&curves, VIDEO, &mut ledger).unwrap();
    assert_eq!(plan.selections[0].point.qp_base, base);
    assert_eq!(ledger.spent_on_qp(), 0);
}

#[test]
fn motion_credit_reaches_the_next_sample_after_a_hold_but_never_crosses_a_cut() {
    let caps = [GopCap { end: 4, max_bits: 20 }, GopCap { end: 5, max_bits: 20 }];
    let (mut guard, base) = guard(CodecProfile::Main, &[4], &caps);
    let blocks = [BACKGROUND; 2];
    let grain = [Block { grain_variance: 100, ..BACKGROUND }; 2];
    let picture = textured();
    guard.observe_hold(&picture, scene(0, &grain), 3).unwrap();
    guard.observe(&picture, scene(3, &blocks)).unwrap();
    guard.observe(&picture, scene(4, &blocks)).unwrap();
    let alternatives = vec![point(base + 3, 8, 2, 1), point(base, 10, 2, 2)];
    let curves = [ShotCurve { frames: 0..4, alternatives: alternatives.clone() }, ShotCurve { frames: 4..5, alternatives }];
    let plan = guard.allocate(&curves, VIDEO, &mut jnd::Budget::new(100)).unwrap();
    assert!(plan.selections[0].point.qp_base > base);
    assert_eq!(plan.selections[1].point.qp_base, base);
}
