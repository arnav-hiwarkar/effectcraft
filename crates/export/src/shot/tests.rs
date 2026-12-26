use super::*;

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
