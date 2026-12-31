//! Opt-in, uncalibrated rate translation. Never infer quality from a JPEG slider.
//! Millibits per pixel per frame, then VT quality in thousandths. Interpolate
//! between anchors so adjacent project settings do not fall into large buckets.
use super::{EncodedPacket, ExportError, HardwareCodec, HardwareRefusal, HardwareRequest, NvencCq, Point};

const HEVC8: [(u8, u32, u16); 5] = [(1, 18, 280), (40, 54, 560), (70, 125, 780), (90, 280, 914), (100, 550, 990)];
const HEVC10: [(u8, u32, u16); 5] = [(1, 22, 300), (40, 65, 580), (70, 150, 800), (90, 336, 930), (100, 660, 995)];

fn anchors(table: &[(u8, u32, u16); 5], q: u8) -> Option<(u32, u16)> {
    let pair = table.windows(2).find(|p| (p[0].0..=p[1].0).contains(&q))?;
    let (low, high) = (pair[0], pair[1]);
    let interpolate = |a: u32, b: u32| a + (b - a) * u32::from(q - low.0) / u32::from(high.0 - low.0);
    Some((interpolate(low.1, high.1), interpolate(low.2.into(), high.2.into()) as u16))
}

#[derive(Clone, Copy)]
pub(super) struct Plan {
    pub average: u32,
    peak: u32,
    vt: Option<u16>,
    pub cqp: Option<u8>,
    pub bytes: u64,
    frames: u64,
}

impl Plan {
    pub(super) fn new(r: &HardwareRequest) -> Result<Self, HardwareRefusal> {
        let invalid = || HardwareRefusal::Declined("unsupported hardware rate intent, depth or duration".into());
        let [num, den] = r.rate.map(u128::from);
        if num == 0
            || den == 0
            || r.frames == 0
            || r.width == 0
            || r.height == 0
            || !matches!((r.codec, r.bit_depth), (HardwareCodec::H264, 8) | (HardwareCodec::Hevc, 8 | 10))
        {
            return Err(invalid());
        }
        let (average, vt) = match (r.codec, r.quality) {
            // Both codecs preserve explicit bitrate. H.264 has no project QP setting.
            (_, None) if (50..=500_000).contains(&r.bitrate_kbps) => (r.bitrate_kbps, None),
            (HardwareCodec::Hevc, Some(q)) => {
                let (mbpp, point) = anchors(if r.bit_depth == 10 { &HEVC10 } else { &HEVC8 }, q).ok_or_else(invalid)?;
                let bits = u128::from(r.width) * u128::from(r.height) * num * u128::from(mbpp);
                let kbps = bits.div_ceil(den * 1_000_000);
                // Refuse an upper clamp that would silently underfund the user's setting.
                if kbps > 500_000 {
                    return Err(invalid());
                }
                (kbps.max(50) as u32, Some(point))
            }
            _ => return Err(invalid()),
        };
        let bytes = (u128::from(average) * 125 * u128::from(r.frames) * den).div_ceil(num);
        let bytes = u64::try_from(bytes).map_err(|_| invalid())?;
        let peak = match r.codec {
            HardwareCodec::H264 => average * 2,
            HardwareCodec::Hevc => (average * 5).div_ceil(2),
            HardwareCodec::Av1 => return Err(invalid()),
        };
        Ok(Self { average, peak, vt, cqp: None, bytes, frames: r.frames })
    }

    pub(super) fn fixed(r: &HardwareRequest) -> Result<Self, HardwareRefusal> {
        let qp = r
            .hevc_cqp()
            .filter(|_| r.keyint >= 2)
            .ok_or_else(|| HardwareRefusal::Declined("fixed QP requires HEVC quality mode and a key interval of at least two".into()))?;
        // Keep the size estimate only for the publication guard. No bitrate
        // or VT point is sent to the fixed-QP encoder.
        Ok(Self { cqp: Some(qp), vt: None, ..Self::new(r)? })
    }

    // The project HEVC curve is a monotone starting point for CQ. Only
    // fixed() tells the exporter to require that QP on every slice.
    pub(super) fn nvenc_target(self, r: &HardwareRequest) -> Result<NvencCq, HardwareRefusal> {
        let quality = r
            .hevc_cqp()
            .filter(|_| r.keyint >= 2 && self.cqp.is_none())
            .ok_or_else(|| HardwareRefusal::Declined("NVENC target quality requires HEVC quality and a predicted picture".into()))?;
        Ok(NvencCq { quality, peak_kbps: self.peak })
    }

    pub(super) fn point(self, r: &HardwareRequest) -> Result<Point, HardwareRefusal> {
        let (codec, profile) = match (r.codec, r.bit_depth) {
            (HardwareCodec::H264, _) => ("h264", "high"),
            (HardwareCodec::Hevc, 10) => ("hevc", "main10"),
            (HardwareCodec::Hevc, _) => ("hevc", "main"),
            (HardwareCodec::Av1, _) => return Err(HardwareRefusal::Declined("VideoToolbox rate intent has no AV1".into())),
        };
        let mut value = serde_json::json!({
            "codec":codec, "profile":profile, "bit_depth":r.bit_depth, "width":r.width, "height":r.height,
            "rate":r.rate, "keyint":r.keyint, "fallback_kbps":r.bitrate_kbps, "bitrate_kbps":self.average,
            "max_kbps":self.peak, "frames":self.frames, "match_video_bytes":self.bytes
        });
        if let Some(q) = self.vt {
            value["bitrate_kbps"] = 0.into();
            value["vt_quality_permille"] = q.into();
            value["quality_first"] = true.into();
            value["project_quality"] = r.quality.into();
        }
        serde_json::from_value(value).map_err(|_| HardwareRefusal::Declined("could not encode the VT intent".into()))
    }

    pub(super) fn guard(self) -> Guard {
        Guard { plan: self, bytes: 0, frames: 0 }
    }
}

pub(super) struct Guard {
    plan: Plan,
    bytes: u64,
    frames: u64,
}

impl Guard {
    pub(super) fn fixed_luma_qp(&self) -> Option<u8> {
        self.plan.cqp
    }

    pub(super) fn observe(&mut self, batch: &[EncodedPacket], last: bool) -> Result<(), ExportError> {
        let failed = || ExportError::Encode("hardware video byte or frame count overflow".into());
        for packet in batch {
            self.frames = self.frames.checked_add(1).ok_or_else(failed)?;
            self.bytes = self.bytes.checked_add(packet.data.len() as u64).ok_or_else(failed)?;
        }
        if self.frames > self.plan.frames
            || (last && (self.frames != self.plan.frames || u128::from(self.bytes.abs_diff(self.plan.bytes)) * 20 > u128::from(self.plan.bytes)))
        {
            return Err(ExportError::Encode(format!(
                "hardware output missed the requested frame count or video byte budget (5% tolerance), observed {} frames and {} video bytes, expected {} frames and {} video bytes",
                self.frames, self.bytes, self.plan.frames, self.plan.bytes
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> HardwareRequest {
        HardwareRequest {
            codec: HardwareCodec::Hevc,
            bit_depth: 8,
            quality: Some(70),
            frames: 300,
            width: 1920,
            height: 1080,
            rate: [30000, 1001],
            bitrate_kbps: 12000,
            keyint: 60,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        }
    }

    #[test]
    fn depth_pixels_cadence_and_quality_bind_the_budget() {
        let r = request();
        let base = Plan::new(&r).unwrap();
        for changed in [
            HardwareRequest { bit_depth: 10, ..r },
            HardwareRequest { quality: Some(80), ..r },
            HardwareRequest { width: 3840, ..r },
            HardwareRequest { rate: [60000, 1001], ..r },
        ] {
            assert!(Plan::new(&changed).unwrap().average > base.average);
        }
        let fast = Plan::new(&HardwareRequest { rate: [60000, 1001], ..r }).unwrap();
        assert!(fast.bytes.abs_diff(base.bytes) <= 125 * 11);
        // An installed AV1 encoder is a separate route. No hardware
        // calibration can be inferred from its nominal bitrate.
        for quality in [None, r.quality] {
            assert!(Plan::new(&HardwareRequest { codec: HardwareCodec::Av1, quality, ..r }).is_err());
        }
        let avc = HardwareRequest { codec: HardwareCodec::H264, ..r };
        assert!(Plan::new(&avc).is_err());
        let avc = HardwareRequest { quality: None, ..avc };
        assert_eq!(Plan::new(&avc).unwrap().average, r.bitrate_kbps);
        assert!(Plan::new(&HardwareRequest { bit_depth: 10, ..avc }).is_err());
        assert!(Plan::new(&HardwareRequest { frames: u64::MAX, rate: [1, u32::MAX], ..avc }).is_err());
    }

    #[test]
    fn higher_nvenc_quality_lowers_target_and_raises_the_cap_without_enforcing_fixed_qp() {
        for bit_depth in [8, 10] {
            let r = HardwareRequest { bit_depth, ..request() };
            let plan = Plan::new(&r).unwrap();
            let target = plan.nvenc_target(&r).unwrap();
            let better = HardwareRequest { quality: Some(95), ..r };
            let raised = Plan::new(&better).unwrap().nvenc_target(&better).unwrap();
            assert!(raised.quality < target.quality && raised.peak_kbps > target.peak_kbps);
            assert!(plan.guard().fixed_luma_qp().is_none());
            assert!(Plan::fixed(&r).unwrap().nvenc_target(&r).is_err());
            assert!(plan.nvenc_target(&HardwareRequest { quality: None, ..r }).is_err());
            assert!(plan.nvenc_target(&HardwareRequest { keyint: 1, ..r }).is_err());
        }
    }

    #[test]
    fn fixed_qp_preserves_the_byte_guard_and_never_reinterprets_bitrate() {
        let r = request();
        let plan = Plan::fixed(&r).unwrap();
        assert_eq!(plan.guard().fixed_luma_qp(), r.hevc_cqp());
        assert_eq!(plan.bytes, Plan::new(&r).unwrap().bytes);
        assert!(Plan::fixed(&HardwareRequest { quality: None, ..r }).is_err());
        assert!(Plan::fixed(&HardwareRequest { codec: HardwareCodec::H264, ..r }).is_err());
        assert!(Plan::fixed(&HardwareRequest { keyint: 1, ..r }).is_err());
    }

    #[test]
    fn a_small_valid_packet_cannot_pass_as_a_quality_match() {
        let r = HardwareRequest { frames: 1, bit_depth: 10, ..request() };
        let plan = Plan::new(&r).unwrap();
        let arg = plan.point(&r).unwrap().argument().unwrap();
        assert!(arg.contains("main10") && arg.contains("match_video_bytes") && !arg.contains("project_quality"));
        let packet = |n| EncodedPacket { data: vec![1; n], pts: 0, dts: 0, key: true };
        let mut guard = plan.guard();
        guard.observe(&[packet(plan.bytes as usize / 5)], false).unwrap();
        assert!(guard.observe(&[], true).is_err());
        assert!(plan.guard().observe(&[packet(plan.bytes as usize)], true).is_ok());
    }
}
