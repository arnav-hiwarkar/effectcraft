//! Compare two target qualities with the same peak, picture sequence and
//! preset. Report coded lengths only. No native rate or quality readback.
use std::process::Command;

use serde::{Deserialize, Serialize};

use super::{Codec, Open, Result, Trace, invalid};

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    pub quality: u8,
    pub peak_kbps: u32,
}

// A pair of numbers without field names cannot identify the peak units.
pub(super) fn target_object<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<Target>, D::Error> {
    struct Object;
    impl<'de> serde::de::Visitor<'de> for Object {
        type Value = Option<Target>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an NVENC target with quality and peak_kbps")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> std::result::Result<Self::Value, A::Error> {
            Target::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(Some)
        }
    }
    d.deserialize_map(Object)
}

#[derive(Serialize)]
pub(super) struct Evidence {
    comparison_quality: u8,
    comparison: [usize; 3],
    requested: [usize; 3],
}

impl Target {
    pub fn supports(self, api: &str, plan: &Open) -> bool {
        api == "nvenc"
            && plan.codec == Codec::Hevc
            && plan.keyint >= 2
            && (1..=51).contains(&self.quality)
            && (1..=1_250_000).contains(&self.peak_kbps)
    }

    pub fn apply(self, cmd: &mut Command) {
        let peak = format!("{}k", self.peak_kbps);
        cmd.args(["-rc", "vbr", "-cq", &self.quality.to_string(), "-b:v", "0", "-maxrate:v", &peak, "-bufsize:v", &peak]);
        cmd.args(["-spatial-aq", "0", "-temporal-aq", "0"]);
    }

    pub fn reference(self, mut run: impl FnMut(Self) -> Result<Trace>) -> Result<Evidence> {
        let other = Self { quality: if self.quality < 26 { 49 } else { 4 }, ..self };
        let comparison = triplet(run(other)?);
        let requested = triplet(run(self)?);
        let bytes = |sizes: [usize; 3]| sizes.into_iter().map(|n| n as u64).sum::<u64>();
        // A lower target number requests higher quality. A peak-bound
        // encoder or black-only stand-in may show no credible response.
        if bytes(requested).cmp(&bytes(comparison)) != other.quality.cmp(&self.quality) {
            return Err(invalid("missing or inverted NVENC target quality response"));
        }
        if triplet(run(other)?) != comparison {
            return Err(invalid("unstable NVENC target quality control"));
        }
        Ok(Evidence { comparison_quality: other.quality, comparison, requested })
    }
}

fn triplet(trace: Trace) -> [usize; 3] {
    [trace[0], trace[1], trace[2]]
}

impl Evidence {
    pub fn verify_live(&self, trace: Trace) -> Result<()> {
        if triplet(trace) != self.requested {
            return Err(invalid("live NVENC target quality probe changed"));
        }
        Ok(())
    }
}

// A small, deterministic patch leaves enough headroom for constrained
// peaks on a 4K job. All accepted pictures are at least 128 by 128.
// The patch is static after picture zero. Do not disturb chroma or padding.
pub(super) fn texture(bytes: &mut [u8], plan: &Open) {
    let step = plan.sample_bytes() as usize;
    for (y, row) in bytes.chunks_exact_mut(plan.width as usize * step).take(128).enumerate() {
        for (x, code) in row.iter_mut().skip(step - 1).step_by(step).take(128).enumerate() {
            *code = 32 + (((x * 37) ^ (y * 73) ^ (x * y)) % 192) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_quality_is_exclusive_and_requires_positive_quality_and_peak() {
        let mut request = serde_json::json!({
            "job":1,"device":"nvenc","codec":"hevc","profile":"main10","bit_depth":10,
            "width":3840,"height":2160,"rate":[30000,1001],"bitrate_kbps":0,"keyint":60,
            "nvenc_cq":{"quality":18,"peak_kbps":25000},
            "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},
            "slots":[{"in":{"offset":0,"len":24883200},"out":{"offset":24883200,"len":4096}}]
        });
        let mut plan: Open = serde_json::from_value(request.clone()).unwrap();
        request["nvenc_cq"] = serde_json::json!([18,25000]);
        assert!(serde_json::from_value::<Open>(request).is_err());
        assert!(plan.validate("nvenc", 256 << 20).is_ok());
        plan.hevc_cqp = Some(18);
        assert!(plan.validate("nvenc", 256 << 20).is_err());
        plan.hevc_cqp = None;
        plan.bitrate_kbps = 12000;
        assert!(plan.validate("nvenc", 256 << 20).is_err());
        plan.bitrate_kbps = 0;
        plan.device = "qsv".into();
        assert!(plan.validate("qsv", 256 << 20).is_err());
        plan.device = "nvenc".into();
        for (quality, peak_kbps) in [(0, 20000), (52, 20000), (18, 0), (18, u32::MAX)] {
            plan.nvenc_cq = Some(Target { quality, peak_kbps });
            assert!(plan.validate("nvenc", 256 << 20).is_err());
        }
    }

    #[test]
    fn requires_direction_repeatability_and_live_agreement_on_both_sides() {
        for quality in [4, 20, 26, 49] {
            let target = Target { quality, peak_kbps: 10000 };
            let trace = |q: Target| [100 - usize::from(q.quality); super::super::nvenc::CUT + 1];
            let evidence = target.reference(|q| Ok(trace(q))).unwrap();
            assert!(evidence.verify_live(trace(target)).is_ok());
            let mut changed = trace(target);
            changed[1] += 1;
            assert!(evidence.verify_live(changed).is_err());
            assert!(target.reference(|_| Ok(trace(target))).is_err());
            assert!(target.reference(|q| Ok(trace(q).map(|n| 200 - n))).is_err());
            let mut seen = false;
            assert!(target.reference(|q| {
                let mut sizes = trace(q);
                if q.quality != target.quality && std::mem::replace(&mut seen, true) {
                    sizes[0] += 1;
                }
                Ok(sizes)
            }).is_err());
        }
    }
}
