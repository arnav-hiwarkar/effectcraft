use super::plan;
use craft_hwencode::*;

fn caps(backend: Backend) -> DeviceCaps {
    candidate_caps(backend, plan().adapter, "candidate".into())
}

fn quality(level: f32) -> Plan {
    Plan { rate_control: RateIntent::ConstantQuality { level }, ..plan() }
}

#[test]
fn vt_quality_never_competes_with_a_bitrate_guess() {
    let level = 0.82;
    for rate_control in [RateIntent::ConstantQuality { level }, RateIntent::QualityCapped { level, peak_kbps: 9000 }] {
        let actual = map_rate(Backend::Vt, &Plan { rate_control, ..plan() }).unwrap();
        let settings = actual.settings;
        assert!(settings.contains(&("Quality".into(), level.to_string())));
        assert!(!settings.iter().any(|(k, _)| k == "AverageBitRate"));
        assert_eq!(settings.iter().any(|(k, _)| k == "DataRateLimits"), matches!(rate_control, RateIntent::QualityCapped { .. }));
    }
}

#[test]
fn amf_discloses_cqp_and_rejects_an_unavailable_cap() {
    let mut p = quality(0.7);
    let mut actual = map_rate(Backend::Amf, &p).unwrap();
    assert!(actual.approximate && actual.mode_label.contains("approximate"));
    actual.approximate = false;
    assert_eq!(verify_actual(&p, &actual, Backend::Amf), Err(Refusal::SettingsMismatch));
    p.rate_control = RateIntent::QualityCapped { level: 0.7, peak_kbps: 9000 };
    assert_eq!(map_rate(Backend::Amf, &p), Err(Refusal::RateModeUnsupported));
    assert_eq!(caps(Backend::Amf).check(&p), Err(Refusal::RateModeUnsupported));
}

#[test]
fn higher_quality_lowers_nvenc_quantizer_and_changed_echo_fails() {
    let cq = |p: &Plan| map_rate(Backend::Nvenc, p).unwrap().settings.into_iter().find(|(k, _)| k == "cq").unwrap().1.parse::<u32>().unwrap();
    assert!(cq(&quality(0.9)) < cq(&quality(0.4)));
    let p = quality(0.7);
    let mut actual = map_rate(Backend::Nvenc, &p).unwrap();
    actual.notes.push("driver diagnostic".into());
    assert!(verify_actual(&p, &actual, Backend::Nvenc).is_ok());
    actual.settings.pop();
    assert_eq!(verify_actual(&p, &actual, Backend::Nvenc), Err(Refusal::SettingsMismatch));
}

#[test]
fn nvenc_quality_extremes_remain_explicit_and_lookahead_fits_the_group() {
    for (codec, profile, depth) in [(Codec::H264, Profile::High, 8), (Codec::Hevc, Profile::Main10, 10), (Codec::Av1, Profile::Main, 8)] {
        for rate_control in [RateIntent::ConstantQuality { level: 1.0 }, RateIntent::QualityCapped { level: 1.0, peak_kbps: 12000 }] {
            for keyint in [1, 7, 120] {
                let plan = Plan { codec, profile, depth, keyint, rate_control, quality: QualityIntent::Archive, ..plan() };
                let actual = map_rate(Backend::Nvenc, &plan).unwrap();
                let settings: std::collections::HashMap<_, _> = actual.settings.into_iter().collect();
                let number = |name: &str| settings[name].parse::<u32>().unwrap();
                assert!(number("cq") > 0);
                assert!(number("rc-lookahead") < keyint);
                assert!(number("rc-lookahead") + number("frameIntervalP") <= 32);
                assert!(settings["spatialAQ"] != "true" || settings["temporalAQ"] != "true");
            }
        }
    }
}

#[test]
fn candidates_screen_complete_plans_and_guard_vendor_exclusions() {
    use Backend::*;
    for backend in [Vt, Nvenc, Amf, Qsv, Vaapi, Mock] {
        let mut p = plan();
        assert_eq!(caps(backend).check(&p), Ok(()));
        assert!(map_rate(backend, &p).is_ok());
        p.low_power = true;
        if matches!(backend, Qsv | Vaapi) {
            assert!(caps(backend).check(&p).is_ok());
        }
    }
    let alpha = Plan { alpha: true, ..plan() };
    assert_eq!(caps(Nvenc).check(&alpha), Err(Refusal::AlphaUnsupported));
    assert_eq!(map_rate(Nvenc, &alpha), Err(Refusal::AlphaUnsupported));
    assert!(caps(Vt).check(&alpha).is_ok());
    assert!(map_rate(Vt, &alpha).is_ok());
    let av1 = Plan { codec: Codec::Av1, ..plan() };
    assert_eq!(map_rate(Vt, &av1), Err(Refusal::CodecUnsupported));
    let archive = Plan { quality: QualityIntent::Archive, ..quality(1.0) };
    assert_eq!(map_rate(Vt, &archive), Err(Refusal::RateModeUnsupported));
    assert!(map_rate(Nvenc, &archive).is_ok());
}

#[test]
fn locality_precedes_discrete_and_backend_preferences_and_policy_controls_failure() {
    let mut nvenc = caps(Backend::Nvenc);
    nvenc.adapter = AdapterKey("nvenc:0".into());
    let mut qsv = caps(Backend::Qsv);
    qsv.adapter = AdapterKey("qsv:0".into());
    let mut candidates =
        [Candidate { caps: nvenc, same_adapter_as_render: false, discrete: true }, Candidate { caps: qsv, same_adapter_as_render: true, discrete: false }];
    let pick = negotiate(Policy::Auto, &plan(), &candidates).chosen.unwrap();
    assert_eq!(pick.backend, Backend::Qsv);
    assert!(pick.predicted.sustained_fps.is_none());
    candidates[1].caps.sessions_free = Some(0);
    let second = negotiate(Policy::Auto, &plan(), &candidates);
    assert_eq!(second.chosen.unwrap().backend, Backend::Nvenc);
    assert_eq!(second.rejected[0].reason, Refusal::SessionLimit);
    candidates[0].caps.codecs.clear();
    let auto = negotiate(Policy::Auto, &plan(), &candidates);
    assert_eq!(auto.fallback_reason, Some(Refusal::SessionLimit));
    assert!(!auto.must_refuse_job());
    assert_eq!(negotiate(Policy::Auto, &plan(), &[]).fallback_reason, Some(Refusal::NoDevice));
    let required = negotiate(Policy::Required, &plan(), &candidates);
    assert!(required.must_refuse_job());
    assert!(required.fallback_reason.is_none());
    let off = negotiate(Policy::Off, &plan(), &candidates);
    assert!(off.chosen.is_none() && off.rejected.is_empty());
    assert_eq!(off.fallback_reason, Some(Refusal::Disabled));
}

fn session(fault: Fault) -> Session<MockEncoder> {
    Session::new(MockEncoder::new(fault, 0), plan(), 0)
}

#[test]
fn fallback_ends_when_the_encoder_might_have_consumed_input() {
    for (fault, reason) in
        [(Fault::CrashOnOpen, Refusal::HelperCrashed), (Fault::SessionLimitOnOpen, Refusal::SessionLimit), (Fault::GarbageConfig, Refusal::SettingsMismatch)]
    {
        let mut s = session(fault);
        assert!(s.may_fallback_to_software());
        assert_eq!(s.open(), Err(reason));
        assert!(s.may_fallback_to_software());
        assert_eq!(s.frames_submitted(), 0);
    }
    for (fault, reason) in [
        (Fault::GarbagePacket, Refusal::InvalidPacket),
        (Fault::WrongPts, Refusal::InvalidPacket),
        (Fault::Hang, Refusal::Timeout),
        (Fault::CrashAtFrame(0), Refusal::HelperCrashed),
    ] {
        let mut s = session(fault);
        s.open().unwrap();
        assert_eq!(s.submit(&[]), Err(reason));
        assert_eq!(s.state(), &State::Failed { reason, frames_submitted: 1 });
        assert!(!s.may_fallback_to_software());
        assert_eq!(s.flush(), Err(Refusal::InvalidState));
    }
    let mut s = session(Fault::CrashAtFrame(1));
    s.open().unwrap();
    assert!(!s.submit(&[1]).unwrap().is_empty());
    assert_eq!(s.submit(&[2]), Err(Refusal::HelperCrashed));
    assert!(!s.may_fallback_to_software());
    s.cancel();
    assert_eq!(s.state(), &State::Closed);
}

#[test]
fn delayed_packets_are_drained_and_excessive_delay_fails() {
    let delayed = || InProcessTransport::new(MockEncoder::new(Fault::None, 2));
    let mut s = Session::new(delayed(), Plan { keyint: 2, ..plan() }, 2);
    s.open().unwrap();
    assert!(s.submit(&[]).unwrap().is_empty());
    assert!(s.submit(&[]).unwrap().is_empty());
    let first = s.submit(&[]).unwrap();
    assert!(first[0].key);
    let rest = s.flush().unwrap();
    assert!(!rest[0].key && rest[1].key);
    assert_eq!(s.frames_submitted(), s.packets_received());
    assert_eq!(s.bytes_received(), first.iter().chain(&rest).map(|p| p.data.len() as u64).sum::<u64>());
    assert_eq!(s.state(), &State::Closed);
    let mut short = Session::new(delayed(), plan(), 0);
    short.open().unwrap();
    short.submit(&[]).unwrap();
    assert_eq!(short.submit(&[]), Err(Refusal::InvalidPacket));
}

#[test]
fn flush_requires_all_pts_once_and_a_fixed_decode_offset() {
    struct Buffered(Vec<Packet>);
    impl Encoder for Buffered {
        fn open(&mut self, p: &Plan) -> Result<ActualSettings, Refusal> {
            map_rate(Backend::Mock, p)
        }
        fn submit(&mut self, _: &[u8]) -> Result<Vec<Packet>, Refusal> {
            Ok(vec![])
        }
        fn flush(&mut self) -> Result<Vec<Packet>, Refusal> {
            Ok(std::mem::take(&mut self.0))
        }
        fn cancel(&mut self) {
            self.0.clear();
        }
    }

    let drain = |packets| {
        let mut s = Session::new(Buffered(packets), Plan { keyint: 2, ..plan() }, 2);
        s.open().unwrap();
        for _ in 0..3 {
            s.submit(&[]).unwrap();
        }
        s.flush()
    };
    let packet = |pts, dts, key| Packet { pts, dts, key, data: vec![0, 0, 0, 1, 1] };
    let valid = vec![packet(0, -1, true), packet(2, 0, true), packet(1, 1, false)];
    assert_eq!(drain(valid.clone()).unwrap(), valid);
    for (index, bad) in
        [(0, packet(0, -1, false)), (1, packet(2, 0, false)), (1, packet(2, -1, true)), (2, packet(2, 1, true)), (2, packet(1, i64::MIN, false))]
    {
        let mut packets = valid.clone();
        packets[index] = bad;
        assert_eq!(drain(packets), Err(Refusal::InvalidPacket));
    }
    assert_eq!(drain(valid[..2].to_vec()), Err(Refusal::InvalidPacket));
}

#[test]
fn credits_require_a_current_ack_and_cannot_exceed_the_budget() {
    let mut ring = ShmRing::new(2, 1024, 2048).unwrap();
    let first = ring.acquire().unwrap();
    let second = ring.acquire().unwrap();
    assert!(ring.acquire().is_none());
    assert_eq!(ring.free_slots(), 0);
    ring.release(first).unwrap();
    assert_eq!(ring.release(first), Err(Refusal::InvalidSlot));
    let fresh = ring.acquire().unwrap();
    assert_ne!(first, fresh);
    assert_eq!(ring.release(first), Err(Refusal::InvalidSlot));
    ring.release(fresh).unwrap();
    ring.release(second).unwrap();
    assert_eq!(ring.in_flight(), 0);
    assert!(ShmRing::new(2, 1024, ring.total_bytes() - 1).is_err());
    assert!(ShmRing::new(2, usize::MAX, usize::MAX).is_err());
    assert!(ShmRing::new(1, 1, usize::MAX).is_err());
}

#[test]
fn surface_import_checks_storage_and_adapter_before_use() {
    let p = plan();
    let mut pool = SurfacePool {
        adapter: p.adapter.clone(),
        format: SurfaceFormat::P010,
        width: p.width,
        height: p.height,
        count: 2,
        bytes_per_surface: u64::from(p.width) * u64::from(p.height) * 3,
    };
    assert!(pool.validate(&p).is_ok());
    pool.format = SurfaceFormat::Nv12;
    assert!(pool.validate(&p).is_err());
    pool.format = SurfaceFormat::P010;
    pool.bytes_per_surface -= 1;
    assert!(pool.validate(&p).is_err());
    pool.bytes_per_surface = u64::MAX;
    assert!(pool.validate(&p).is_err());
    pool.adapter = AdapterKey("other".into());
    assert_eq!(pool.validate(&p), Err(Refusal::AdapterMismatch));
}

#[test]
fn cache_is_specific_to_plan_and_expires_at_the_ttl_boundary() {
    let key = ProbeKey {
        backend: Backend::Mock,
        adapter: plan().adapter,
        driver: "mock".into(),
        helper_version: "test".into(),
        plan_fingerprint: fingerprint(&plan()),
    };
    let mut cache = ProbeCache::default();
    let outcome = ProbeOutcome::Refused(Refusal::SessionLimit);
    cache.insert(key.clone(), CacheEntry { verified_at: 10, ttl_secs: 5, outcome: outcome.clone() });
    assert_eq!(cache.get(&key, 14), Some(&outcome));
    assert_eq!(cache.get(&key, 15), None);
    let changed = ProbeKey { plan_fingerprint: fingerprint(&quality(0.6)), ..key };
    assert!(cache.get(&changed, 11).is_none());
}

#[test]
fn backoff_grows_across_plans_but_success_or_driver_change_unblocks() {
    let mut list = Blacklist::default();
    let a = plan().adapter;
    let b = Backend::Mock;
    let first = list.record_crash(b, &a, "v1", 0);
    assert!(list.is_blacklisted(b, &a, "v1", 1));
    assert!(!list.is_blacklisted(b, &a, "v2", 1));
    let expiry = (1..=3600).find(|&t| !list.is_blacklisted(b, &a, "v1", t)).unwrap();
    assert!(list.record_crash(b, &a, "v1", expiry) > first);
    assert!(list.is_blacklisted(b, &a, "v1", expiry * 2));
    for _ in 0..80 {
        list.record_crash(b, &a, "v1", 1000);
    }
    assert!(!list.is_blacklisted(b, &a, "v1", 4600));
    list.record_success(b, &a, "v1");
    assert!(!list.is_blacklisted(b, &a, "v1", 1001));
    assert_eq!(list.record_crash(b, &a, "v1", 1002), first);
}

fn report() -> ProbeReport {
    ProbeReport {
        machine: "test".into(),
        os: "test".into(),
        gpu: "synthetic".into(),
        driver: "mock".into(),
        backend: Backend::Mock,
        helper_version: "test".into(),
        requested: plan(),
        actual: Some(map_rate(Backend::Mock, &plan()).unwrap()),
        transport: "test".into(),
        bytes_per_frame_cpu: 0,
        sustained_fps: None,
        size_bytes: None,
        psnr_db: None,
        refusal: None,
        probe_frames_encoded: 1,
        packets_valid: true,
    }
}

#[test]
fn child_must_finish_and_supply_consistent_evidence() {
    use ProbeOutcome::*;
    assert_eq!(outcome_from_child(false, true, None), Refused(Refusal::Timeout));
    assert_eq!(outcome_from_child(false, false, Some(report())), Refused(Refusal::ProbeCrashed));
    assert_eq!(outcome_from_child(true, false, None), Refused(Refusal::ProbeFrameFailed));
    let mut r = report();
    assert!(matches!(outcome_from_child(true, false, Some(r.clone())), Verified { .. }));
    let mut changed = r.clone();
    changed.actual.as_mut().unwrap().settings.clear();
    assert_eq!(outcome_from_child(true, false, Some(changed)), Refused(Refusal::SettingsMismatch));
    r.packets_valid = false;
    assert_eq!(r.validate(), Err(Refusal::ProbeFrameFailed));
    r.refusal = Some(Refusal::HelperMissing);
    assert_eq!(r.validate(), Err(Refusal::SettingsMismatch));
    r.actual = None;
    assert_eq!(outcome_from_child(true, false, Some(r.clone())), Refused(Refusal::HelperMissing));
    r.driver = " ".into();
    assert_eq!(r.validate(), Err(Refusal::InvalidMessage));
    assert_eq!(outcome_from_child(true, false, Some(r)), Refused(Refusal::ProbeFrameFailed));
}

#[test]
fn mixed_annex_b_delimiters_preserve_payloads_and_reject_bad_boundaries() {
    let data = annex_b_to_length_prefixed(&[0, 0, 1, 0x65, 2, 0, 0, 0, 1, 0x41]).unwrap();
    assert_eq!(validate_length_prefixed(&data), Ok(2));
    assert_eq!(data, [0, 0, 0, 2, 0x65, 2, 0, 0, 0, 1, 0x41]);
    for bad in [&[][..], &[0, 0, 1], &[5, 0, 0, 1, 2], &[0, 0, 1, 0, 0, 1, 2], &[0, 0, 1, 2, 0, 0, 1]] {
        assert_eq!(annex_b_to_length_prefixed(bad), Err(Refusal::InvalidPacket));
    }
    for bad in [&[][..], &[0, 0, 0, 0], &[255; 4], &data[..data.len() - 1], &[0, 0, 0, 1, 1, 2]] {
        assert_eq!(validate_length_prefixed(bad), Err(Refusal::InvalidPacket));
    }
}

#[test]
fn manifest_allows_only_an_installed_filename_and_unambiguous_backends() {
    let mut m = HelperManifest {
        name: "video".into(),
        version: "1".into(),
        protocol_version: 1,
        app_min: "1".into(),
        backends: vec![Backend::Mock],
        binary: "effectcraft-helper-video".into(),
        sha256: Some("ab".repeat(32)),
    };
    assert!(m.validate().is_ok());
    for binary in ["", "../video", "helpers/video", "helpers\\video", "C:video"] {
        assert!(HelperManifest { binary: binary.into(), ..m.clone() }.validate().is_err());
    }
    m.sha256 = Some("g".repeat(64));
    assert!(m.validate().is_err());
    m.sha256 = None;
    m.backends.push(Backend::Mock);
    assert!(m.validate().is_err());
    assert!(install_relative_path("macos").unwrap().starts_with("Contents/Helpers/"));
    assert!(install_relative_path("windows").unwrap().ends_with(".exe"));
    assert!(install_relative_path("linux").unwrap().ends_with(&m.binary));
    assert!(install_relative_path("unknown").is_none());
}

#[test]
fn cli_distinguishes_synthetic_success_missing_helper_and_usage_errors() {
    let invoke = |args: &[&str]| std::process::Command::new(env!("CARGO_BIN_EXE_hwencode-probe")).args(args).output().unwrap();
    let mock = invoke(&["--json", "--frames", "3", "--quality", "0.8"]);
    assert!(mock.status.success());
    let r: ProbeReport = serde_json::from_slice(&mock.stdout).unwrap();
    assert_eq!(r.probe_frames_encoded, 3);
    assert!(r.validate().is_ok() && r.packets_valid);
    assert!(r.sustained_fps.is_none() && r.psnr_db.is_none());
    assert!(r.bytes_per_frame_cpu > 1024 * 1024);
    let hardware = invoke(&["--json", "--backend", "nvenc"]);
    assert_eq!(hardware.status.code(), Some(2));
    let r: ProbeReport = serde_json::from_slice(&hardware.stdout).unwrap();
    assert_eq!(r.refusal, Some(Refusal::HelperMissing));
    assert!(r.actual.is_none() && !r.packets_valid);
    let bad = invoke(&["--quality", "NaN"]);
    assert_eq!(bad.status.code(), Some(64));
    assert!(!bad.stderr.is_empty());
}
