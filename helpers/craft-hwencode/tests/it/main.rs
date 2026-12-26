mod fleet;

use craft_hwencode::*;

fn plan() -> Plan {
    Plan {
        adapter: AdapterKey("mock:0".into()),
        codec: Codec::Hevc,
        profile: Profile::Main10,
        depth: 10,
        chroma: Chroma::Yuv420,
        alpha: false,
        width: 3840,
        height: 2160,
        rate: [30_000, 1001],
        keyint: 60,
        rate_control: RateIntent::BitratePeak { kbps: 12_000, peak_kbps: 18_000 },
        quality: QualityIntent::Quality,
        colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: Range::Limited },
        hdr: None,
        low_power: false,
    }
}

fn device() -> DeviceCaps {
    let p = plan();
    let uhd = CodecCaps {
        codec: p.codec,
        profile: p.profile,
        depth: p.depth,
        chroma: p.chroma,
        alpha: p.alpha,
        min_size: [64, 64],
        max_size: [p.width, p.height],
        alignment: [2, 2],
        max_rate: [30, 1],
        rate_modes: vec![RateMode::BitratePeak, RateMode::ConstantQuality],
        max_kbps: 20_000,
        max_keyint: 120,
        qualities: vec![p.quality],
        colours: vec![p.colour],
        hdr_static: false,
        low_power: false,
    };
    let hd = CodecCaps { max_size: [1920, 1080], max_rate: [60, 1], ..uhd.clone() };
    DeviceCaps {
        adapter: p.adapter,
        backend: Backend::Mock,
        driver: "synthetic".into(),
        codecs: vec![uhd, hd],
        max_w: p.width,
        max_h: p.height,
        sessions_free: Some(1),
    }
}

#[test]
fn cannot_combine_the_best_limits_from_different_modes() {
    let mut caps = device();
    let mut p = plan();
    assert_eq!(caps.check(&p), Ok(()));
    p.rate = [60_000, 1001];
    assert_eq!(caps.check(&p), Err(Refusal::FrameRateUnsupported));
    caps.codecs.reverse();
    assert_eq!(caps.check(&p), Err(Refusal::FrameRateUnsupported));
    (p.width, p.height) = (1920, 1080);
    assert_eq!(caps.check(&p), Ok(()));
}

#[test]
fn malformed_or_excessive_rates_do_not_wrap_or_downgrade() {
    let caps = device();
    for rate in [[0, 1], [1, 0], [u32::MAX, 1001]] {
        assert_eq!(caps.check(&Plan { rate, ..plan() }), Err(Refusal::FrameRateUnsupported));
    }
    for rate_control in [
        RateIntent::ConstantQuality { level: f32::NAN },
        RateIntent::BitratePeak { kbps: 100, peak_kbps: 99 },
        RateIntent::BitratePeak { kbps: 100, peak_kbps: u32::MAX },
    ] {
        assert_eq!(caps.check(&Plan { rate_control, ..plan() }), Err(Refusal::RateValueUnsupported));
    }
    let p = Plan { rate_control: RateIntent::Cbr { kbps: 100 }, ..plan() };
    assert_eq!(caps.check(&p), Err(Refusal::RateModeUnsupported));
}

mod lifecycle;
mod protocol;

#[cfg(windows)]
mod mf;
