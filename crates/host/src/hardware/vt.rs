//! Explicit VT trials are isolated from the legacy provider list. A missing
//! calibration must leave the original request intact for software fallback.

use effectcraft_helper_host::video::vt::Calibration;

use super::*;

// H.264, HEVC and Main10 compete for the same video engine. This limit
// also covers probes, before a job exists. A nested export must never
// wait for the outer export to release its session.
static VIDEO_BUSY: AtomicBool = AtomicBool::new(false);

pub(super) struct VideoPermit;

impl VideoPermit {
    pub(super) fn acquire() -> Result<Self, HardwareRefusal> {
        VIDEO_BUSY
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map(|_| Self)
            .map_err(|_| HardwareRefusal::Declined("VideoToolbox video engine already reserved".into()))
    }
}

impl Drop for VideoPermit {
    fn drop(&mut self) {
        VIDEO_BUSY.store(false, Ordering::Release);
    }
}

impl VideoAdapter {
    /// Parse the operator's inline JSON after `--video-helper vt-rate-v1=`.
    /// See `docs/tessera/proc-vt-intent.md` for the table format.
    pub fn calibrated_vt(json: &str) -> Result<Self, String> {
        if json.len() > 64 * 1024 {
            return Err("VT rate v1 calibration exceeds 64 KiB".into());
        }
        let Calibration { program, points } =
            serde_json::from_str(json).map_err(|e| format!("invalid VT rate v1 table at line {}, column {}", e.line(), e.column()))?;
        if !(1..=128).contains(&points.len()) {
            return Err("VT rate v1 needs 1 to 128 calibration points".into());
        }
        // An unguarded row can match any frame count. Do not let it silently
        // replace a calibrated offline row when the export duration changes.
        if points.iter().any(Point::offline) && points.iter().any(|p| !p.offline()) {
            return Err("offline VT calibration requires a maximum frame QP on every row".into());
        }
        if points.iter().any(|p| p.calibration_device.is_some()) && points.iter().any(|p| p.calibration_device.is_none()) {
            return Err("a pinned VT calibration requires a device on every row".into());
        }
        let mut adapter = Self::at(VideoProvider::VideoToolbox, program)?;
        adapter.vt_points = Some(points);
        Ok(adapter)
    }
}

fn select<'a>(points: &'a [Point], r: &HardwareRequest) -> Result<&'a Point, HardwareRefusal> {
    // HardwareRequest is limited-range, progressive 4:2:0 by contract.
    if (r.primaries, r.transfer, r.matrix) != (1, 1, 1) {
        return Err(HardwareRefusal::Declined("VT rate v1 requires limited Rec. 709".into()));
    }
    let codec = match r.codec {
        HardwareCodec::H264 => Codec::H264,
        HardwareCodec::Hevc => Codec::Hevc,
        HardwareCodec::Av1 => return Err(HardwareRefusal::Declined("VT rate v1 has no AV1".into())),
    };
    let same_intent = points.iter().filter(|p| {
        p.project_quality == r.quality
            && p.bit_depth == r.bit_depth
            && p.codec == codec
            && p.width == r.width
            && p.height == r.height
            && p.rate == r.rate
            && p.keyint == r.keyint
            && p.fallback_kbps == r.bitrate_kbps
    });
    // An unguarded trial cannot stand in for a guarded calibration of
    // the same intent when a trim changes the duration.
    let guarded = same_intent.clone().any(|p| p.frames.is_some());
    let mut candidates = same_intent.filter(|p| p.frames.is_none_or(|n| n == r.frames));
    let Some(point) = candidates.next() else {
        return Err(HardwareRefusal::Declined(format!(
            "no VT rate v1 calibration for {codec:?} {}x{} at {}/{}, key interval {}, {} kbps",
            r.width, r.height, r.rate[0], r.rate[1], r.keyint, r.bitrate_kbps
        )));
    };
    if (guarded && point.frames.is_none()) || candidates.next().is_some() {
        return Err(HardwareRefusal::Declined("ambiguous VT rate v1 calibration".into()));
    }
    Ok(point)
}

impl VideoHelperEncoder {
    pub(super) fn open_calibrated_vt<'a>(
        &self,
        adapter: &VideoAdapter,
        points: &[Point],
        r: &HardwareRequest,
        by: Instant,
        stop: Option<&'a AtomicBool>,
    ) -> Result<Job<'a>, HardwareRefusal> {
        if self.vt_quality_permille.is_some() {
            return Err(HardwareRefusal::Declined("VT rate v1 conflicts with the legacy VT quality option".into()));
        }
        let point = select(points, r)?;
        let argument = point.argument().map_err(HardwareRefusal::Declined)?;
        let permit = VideoPermit::acquire()?;
        let mut command = (adapter.command)();
        command.arg(&argument);
        let mut helper = VideoHelper::start_adapter(command, self.options, by, stop).map_err(|e| adapter.refusal(e))?;
        running(stop)?;
        if adapter.probe {
            helper.set_pair_frames(r.frames);
        }
        if let Some(table) = &adapter.calibration {
            helper.require_calibration(table.clone());
        }
        let opened = helper.open_vt_encoder_bounded(point, MAX_EXCHANGE).map_err(|error| match adapter.refusal(error) {
            HardwareRefusal::Stopped => HardwareRefusal::Stopped,
            HardwareRefusal::Declined(why) => HardwareRefusal::Declined(format!("VT rate v1 probe or prepared settings unconfirmed ({why})")),
        })?;
        let live = helper.vt_settings_confirmed();
        if !live && (adapter.calibration.is_some() || point.offline() || point.calibration_device.is_some()) {
            return Err(HardwareRefusal::Declined("VT rate and timing property readback missing".into()));
        }
        if let Err(reason) = r.validate_configuration(&opened.codec_config, opened.reorder) {
            helper.reject(&reason);
            return Err(HardwareRefusal::Declined("invalid VT rate v1 codec configuration or reorder depth".into()));
        }
        if Instant::now() >= by {
            return Err(HardwareRefusal::Declined("VT rate v1 startup timed out".into()));
        }
        // Only validated operator settings appear here. A guard is a request,
        // never a claim about delivered bytes before the final flush.
        let plan = argument.trim_start_matches("--vt-rate-v1=");
        let description = if point.offline() {
            format!(
                "VideoToolbox (offline rate trial, project quality {:?}, fallback {} kbps, helper confirmed RealTime=false, PrioritizeEncodingSpeedOverQuality=false, prepared {plan})",
                r.quality, r.bitrate_kbps
            )
        } else if let Some(q) = opened.vt_quality_permille {
            format!(
                "VideoToolbox (helper confirmed quality {q}/1000 and inactive average, project quality {:?}, fallback {} kbps, prepared {plan})",
                r.quality, r.bitrate_kbps
            )
        } else {
            format!("VideoToolbox (VT rate v1 plan requested, prepared {plan})")
        };
        let description = if live && let Some(tag) = point.calibration_tag(helper.devices()) {
            format!("{description}, VT rate and timing read back at open, calibration_device={tag}")
        } else if live {
            format!("{description}, VT rate and timing read back at open")
        } else {
            format!("{description}, no VT property audit")
        };
        let probe = Some(EncoderProbe { checked_packets: None, delay_bound_frames: opened.delay, pair_key: helper.pair_key() });
        Ok(Job { helper, opened, description, bit_depth: r.bit_depth, quality: r.quality, guard: None, probe, hold: None, amf_qsv: false, video: Some(permit) })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn nested_video_reservation_declines_and_teardown_returns_it() -> Result<(), String> {
        let outer = VideoPermit::acquire().unwrap();
        let mut trial = adapter(json!([calibration()]))?;
        trial.command = Box::new(|| panic!("a nested export started a second VT probe"));
        let encoder = VideoHelperEncoder::from_adapters(vec![trial])?;
        assert!(matches!(encoder.open(&request(), None), Err(HardwareRefusal::Declined(why)) if why.contains("already reserved")));
        drop(outer);
        assert!(VideoPermit::acquire().is_ok());
        Ok(())
    }

    fn request() -> HardwareRequest {
        HardwareRequest {
            codec: HardwareCodec::Hevc,
            bit_depth: 8,
            quality: None,
            frames: 60,
            width: 3840,
            height: 2160,
            rate: [30000, 1001],
            keyint: 60,
            bitrate_kbps: 15000,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        }
    }

    fn calibration() -> Value {
        json!({
            "codec":"hevc", "profile":"main", "bit_depth":8, "width":3840, "height":2160,
            "rate":[30000,1001], "keyint":60, "fallback_kbps":15000,
            "bitrate_kbps":0, "vt_quality_permille":825
        })
    }

    fn adapter(points: Value) -> Result<VideoAdapter, String> {
        let program = std::env::current_exe().map_err(|e| e.to_string())?;
        let table = json!({"program":program, "points":points});
        format!("vt-rate-v1={table}").parse()
    }

    #[test]
    fn a_pinned_table_cannot_fall_through_to_an_unbound_trial() {
        let mut pinned = calibration();
        pinned["calibration_device"] = json!("vtcal1:hevc:main:8:0123456789abcdef");
        assert!(adapter(json!([pinned])).is_ok());
        let mut unbound = calibration();
        unbound["width"] = json!(1920);
        assert!(adapter(json!([pinned, unbound])).is_err());
    }

    #[test]
    fn a_trial_never_borrows_another_export_settings_point() -> Result<(), String> {
        let mut other = calibration();
        other["codec"] = json!("h264");
        other["profile"] = json!("high");
        other["vt_quality_permille"] = json!(700);
        let adapter = adapter(json!([other, calibration()]))?;
        let points = adapter.vt_points.as_deref().ok_or("no points")?;
        let r = request();
        let selected = select(points, &r).map_err(|why| format!("{why:?}"))?;
        assert!(selected.argument()?.contains("\"vt_quality_permille\":825"));
        for changed in [
            HardwareRequest { quality: Some(70), ..r },
            HardwareRequest { bit_depth: 10, ..r },
            HardwareRequest { width: 1920, ..r },
            HardwareRequest { height: 1080, ..r },
            HardwareRequest { rate: [30, 1], ..r },
            HardwareRequest { keyint: 120, ..r },
            HardwareRequest { bitrate_kbps: 12000, ..r },
            HardwareRequest { transfer: 16, ..r },
        ] {
            assert!(select(points, &changed).is_err());
        }
        Ok(())
    }

    #[test]
    fn a_trim_cannot_fall_through_to_an_unguarded_row_for_the_same_intent() -> Result<(), String> {
        let mut row = calibration();
        row["frames"] = json!(60);
        row["match_video_bytes"] = json!(3_003_000);
        let mixed = adapter(json!([calibration(), row]))?;
        let points = mixed.vt_points.as_deref().ok_or("no points")?;
        let trimmed = HardwareRequest { frames: 59, ..request() };
        assert!(select(points, &trimmed).is_err());
        assert!(select(points, &request()).is_err());

        let mut shorter = row.clone();
        shorter["frames"] = json!(59);
        shorter["match_video_bytes"] = json!(2_900_000);
        let guarded = adapter(json!([row, shorter]))?;
        let points = guarded.vt_points.as_deref().ok_or("no points")?;
        assert_eq!(select(points, &trimmed).map_err(|e| format!("{e:?}"))?.frames, Some(trimmed.frames));
        assert_eq!(select(points, &request()).map_err(|e| format!("{e:?}"))?.frames, Some(request().frames));
        Ok(())
    }

    #[test]
    fn offline_average_never_replaces_a_different_project_intent() -> Result<(), String> {
        let mut row = calibration();
        row.as_object_mut().unwrap().remove("vt_quality_permille");
        row["project_quality"] = json!(70);
        row["frames"] = json!(60);
        row["match_video_bytes"] = json!(3_003_000);
        row["bitrate_kbps"] = json!(18000);
        row["max_kbps"] = json!(54000);
        row["max_frame_qp"] = json!(24);
        assert!(adapter(json!([row, calibration()])).is_err());
        let exact = adapter(json!([row]))?;
        let points = exact.vt_points.as_deref().ok_or("no points")?;
        let r = HardwareRequest { quality: Some(70), ..request() };
        let arg = select(points, &r).map_err(|why| format!("{why:?}"))?.argument()?;
        assert!(arg.contains("\"bitrate_kbps\":18000"));
        assert!(!arg.contains("project_quality") && !arg.contains("fallback_kbps"));
        for changed in [
            HardwareRequest { frames: 59, ..r },
            HardwareRequest { bitrate_kbps: 18000, ..r },
            HardwareRequest { quality: Some(71), ..r },
            HardwareRequest { quality: None, ..r },
        ] {
            assert!(select(points, &changed).is_err());
        }
        let duplicate = adapter(json!([row, row]))?;
        assert!(select(duplicate.vt_points.as_deref().ok_or("no points")?, &r).is_err());
        Ok(())
    }

    #[test]
    fn an_unreachable_offline_peak_declines_before_any_helper_or_movie_input() -> Result<(), String> {
        let mut row = calibration();
        row.as_object_mut().unwrap().remove("vt_quality_permille");
        row["frames"] = json!(60);
        row["match_video_bytes"] = json!(3_003_000);
        row["bitrate_kbps"] = json!(12000);
        row["max_kbps"] = json!(12000);
        row["max_frame_qp"] = json!(26);
        let mut trial = adapter(json!([row]))?;
        trial.command = Box::new(|| panic!("an impossible matched average started the helper"));
        let encoder = VideoHelperEncoder::from_adapters(vec![trial])?;
        assert!(matches!(encoder.open(&request(), None), Err(HardwareRefusal::Declined(why)) if why.contains("one-second limit")));
        Ok(())
    }

    #[test]
    fn refusal_happens_before_start_and_cancellation_still_wins() -> Result<(), String> {
        let mut deep = calibration();
        deep["bit_depth"] = json!(10);
        let mut wrong = calibration();
        wrong["width"] = json!(1920);
        for (points, quality) in
            [(json!([deep]), None), (json!([wrong]), None), (json!([calibration(), calibration()]), None), (json!([calibration()]), Some(825))]
        {
            let mut adapter = adapter(points)?;
            let started = std::sync::Arc::new(AtomicBool::new(false));
            let mark = started.clone();
            adapter.command = Box::new(move || {
                mark.store(true, Ordering::Relaxed);
                Command::new("unused")
            });
            let mut encoder = VideoHelperEncoder::from_adapters(vec![adapter])?;
            encoder.vt_quality_permille = quality;
            assert!(matches!(encoder.open(&request(), None), Err(HardwareRefusal::Declined(_))));
            let stop = AtomicBool::new(true);
            assert!(matches!(encoder.open(&request(), Some(&stop)), Err(HardwareRefusal::Stopped)));
            assert!(!started.load(Ordering::Relaxed));
        }
        Ok(())
    }

    #[test]
    fn exact_mode_cannot_fail_over_to_unrelated_rate_control() -> Result<(), String> {
        let legacy = VideoAdapter::new(VideoProvider::Qsv, || Command::new("unused"));
        let exact = adapter(json!([calibration()]))?;
        assert!(VideoHelperEncoder::from_adapters(vec![legacy, exact]).is_err());
        Ok(())
    }
}
