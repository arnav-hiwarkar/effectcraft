//! Live VT property evidence, independent of the echoed launch plan.
use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use super::{EncodeParams, Trial, present};

#[derive(Deserialize)]
struct Envelope {
    #[serde(default, deserialize_with = "report_object")]
    vt_settings_v1: Option<Report>,
    // Read these from the original message so a repeated key cannot
    // overwrite contradictory evidence before the comparison.
    #[serde(default, deserialize_with = "present")]
    vt_quality_f64_bits: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    vt_average_bps: Option<u32>,
}

fn report_object<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Report>, D::Error> {
    super::receipt_object(d).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    #[serde(deserialize_with = "properties")]
    properties: BTreeMap<String, Row>,
    unconfirmed: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    state: String,
    status: i32,
    #[serde(default, deserialize_with = "present")]
    requested: Option<Value>,
    observed: Option<Value>,
}

// A later "confirmed" row must never overwrite an earlier disagreement.
fn properties<'de, D: Deserializer<'de>>(d: D) -> Result<BTreeMap<String, Row>, D::Error> {
    #[derive(Deserialize)]
    #[serde(transparent)]
    struct NamedRow(#[serde(deserialize_with = "super::receipt_object")] Row);

    struct Rows;
    impl<'de> serde::de::Visitor<'de> for Rows {
        type Value = BTreeMap<String, Row>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("unique VT property names")
        }

        fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut rows = BTreeMap::new();
            while let Some((name, NamedRow(row))) = map.next_entry()? {
                if rows.insert(name, row).is_some() {
                    return Err(serde::de::Error::custom("duplicate VT property"));
                }
            }
            Ok(rows)
        }
    }
    d.deserialize_map(Rows)
}

pub(in crate::video) struct Settings {
    expected: BTreeMap<&'static str, Value>,
    spatial: bool,
    seen: bool,
}

impl Settings {
    pub(in crate::video) fn new(p: &EncodeParams, trial: Option<&Trial>) -> Self {
        let mut expected = BTreeMap::from([
            ("RealTime", json!(false)),
            ("AllowFrameReordering", json!(false)),
            ("AllowOpenGOP", json!(false)),
            ("MaxKeyFrameInterval", json!(p.keyint)),
            ("ExpectedFrameRate", json!(f64::from(p.rate[0]) / f64::from(p.rate[1]))),
        ]);
        if let Some(q) = p.vt_quality_permille {
            expected.insert("Quality", json!(f64::from(q) / 1000.0));
        } else {
            expected.insert("AverageBitRate", json!(u64::from(p.bitrate_kbps) * 1000));
        }
        if let Some(Trial { expected: plan, .. }) = trial {
            for (name, value) in [
                ("DataRateLimits", json!(plan.data_rate_limits)),
                ("MaxAllowedFrameQP", json!(plan.max_frame_qp)),
                ("PrioritizeEncodingSpeedOverQuality", json!(plan.prioritize_speed)),
                ("MaxFrameDelayCount", json!(plan.max_frame_delay_count)),
                ("SuggestedLookAheadFrameCount", json!(plan.lookahead_frames)),
            ] {
                if !value.is_null() {
                    expected.insert(name, value);
                }
            }
        }
        Self { expected, spatial: trial.is_some_and(|t| t.expected.spatial_qp.is_some()), seen: false }
    }

    pub(in crate::video) fn confirmed(&self) -> bool {
        self.seen
    }

    pub(in crate::video) fn observe(session: Option<&mut Self>, json: &str, flush: bool) -> Result<(), &'static str> {
        let reply: Envelope = serde_json::from_str(json).map_err(|_| "malformed VT settings receipt")?;
        let Some(report) = reply.vt_settings_v1 else {
            return if session.is_some_and(|s| s.seen) { Err("missing VT settings at flush") } else { Ok(()) };
        };
        let session = session.ok_or("VT settings on a non-VT session")?;
        if flush && !session.seen {
            return Err("VT settings missing at open");
        }
        if !report.unconfirmed.is_empty() {
            return Err("unconfirmed VT settings");
        }
        for (name, row) in &report.properties {
            let Some(wanted) = &row.requested else {
                if !matches!(row.state.as_str(), "not_set" | "unavailable") {
                    return Err("VT property missing its request");
                }
                continue;
            };
            let observed = row.observed.as_ref().ok_or("missing VT property observation")?;
            if row.status != 0 || row.state != "confirmed" || wanted.is_null() || !matches_value(name, wanted, observed, true) {
                return Err("VT property readback differs from request");
            }
            if matches!(name.as_str(), "AverageBitRate" | "Quality") && !session.expected.contains_key(name.as_str()) {
                return Err("unexpected VT rate control");
            }
        }
        for (name, value) in &session.expected {
            let wanted = report.properties.get(*name).and_then(|row| row.requested.as_ref()).ok_or("missing requested VT setting")?;
            if !matches_value(name, value, wanted, false) {
                return Err("VT property request differs from host plan");
            }
        }
        if session.expected.contains_key("Quality")
            && !report
                .properties
                .get("AverageBitRate")
                .is_some_and(|row| row.state == "not_set" && row.status == 0 && row.observed.as_ref().and_then(Value::as_u64) == Some(0))
        {
            return Err("VT quality requires an observed inactive average");
        }
        // Trial::confirm requires both fields for exact quality. Legacy
        // diagnostics can supply settings alone. When both forms are present,
        // compare the actual observation, not the two allowed roundings of
        // the request. Precision can change between open and flush.
        if reply.vt_quality_f64_bits.is_some() || reply.vt_average_bps.is_some() {
            let (Some(bits), Some(0)) = (reply.vt_quality_f64_bits, reply.vt_average_bps) else {
                return Err("incomplete VT quality evidence or active average");
            };
            let observed = report.properties.get("Quality").and_then(|row| row.observed.as_ref()).and_then(Value::as_f64);
            if !session.expected.contains_key("Quality") || observed.map(f64::to_bits) != Some(bits) {
                return Err("VT quality bits differ from the reported property observation");
            }
        }
        // The native helper maps the boolean in vt_rate_v1 to a platform
        // enum. Require an actual matching numeric read, never a default.
        if session.spatial && !report.properties.get("SpatialAdaptiveQPLevel").is_some_and(|row| row.requested.as_ref().is_some_and(Value::is_i64)) {
            return Err("missing VT spatial QP readback");
        }
        session.seen = true;
        Ok(())
    }
}

// Only cadence and scalar quality may round to single precision on readback.
fn matches_value(name: &str, expected: &Value, actual: &Value, readback: bool) -> bool {
    if matches!(name, "ExpectedFrameRate" | "Quality")
        && let (Some(n), Some(value)) = (expected.as_f64(), actual.as_f64())
    {
        return value == n || (readback && n.fract() != 0.0 && value == f64::from(n as f32));
    }
    expected == actual
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_requires_observations_at_both_boundaries_and_the_right_provider() {
        let mut session = Settings { expected: BTreeMap::from([("Quality", json!(0.825))]), spatial: false, seen: false };
        let reply = json!({"vt_settings_v1":{"unconfirmed":[], "properties":{
            "Quality":{"requested":0.825,"observed":f64::from(0.825_f32),"status":0,"state":"confirmed"},
            "AverageBitRate":{"observed":0,"status":0,"state":"not_set"}
        }}});
        let line = reply.to_string();
        assert!(Settings::observe(None, &line, false).is_err());
        Settings::observe(Some(&mut session), "{}", false).unwrap();
        assert!(!session.confirmed());
        assert!(Settings::observe(Some(&mut session), &line, true).is_err());
        Settings::observe(Some(&mut session), &line, false).unwrap();
        assert!(session.confirmed());
        assert!(Settings::observe(Some(&mut session), "{}", true).is_err());
        for (property, key, value) in [
            ("Quality", "status", json!(-1)),
            ("Quality", "state", json!("differs")),
            ("Quality", "observed", json!(0.8251)),
            ("Quality", "requested", json!(0.8)),
            ("AverageBitRate", "observed", json!(500000)),
        ] {
            let mut changed = reply.clone();
            changed["vt_settings_v1"]["properties"][property][key] = value;
            assert!(Settings::observe(Some(&mut session), &changed.to_string(), true).is_err());
        }
        Settings::observe(Some(&mut session), &line, true).unwrap();
    }

    #[test]
    fn exact_quality_bits_bind_to_the_observation_in_each_reply() -> Result<(), &'static str> {
        let mut session = Settings { expected: BTreeMap::from([("Quality", json!(0.825))]), spatial: false, seen: false };
        let reply = |bits: f64, observed: f64| {
            json!({
                "vt_quality_f64_bits":bits.to_bits(), "vt_average_bps":0,
                "vt_settings_v1":{"unconfirmed":[], "properties":{
                    "Quality":{"requested":0.825,"observed":observed,"status":0,"state":"confirmed"},
                    "AverageBitRate":{"observed":0,"status":0,"state":"not_set"}
                }}
            })
            .to_string()
        };
        let double = 0.825_f64;
        let single = f64::from(double as f32);
        assert!(Settings::observe(Some(&mut session), &reply(double, single), false).is_err());
        assert!(!session.confirmed());
        Settings::observe(Some(&mut session), &reply(single, single), false)?;
        assert!(Settings::observe(Some(&mut session), &reply(single, double), true).is_err());
        Settings::observe(Some(&mut session), &reply(double, double), true)
    }

    #[test]
    fn duplicate_or_partial_scalar_evidence_cannot_hide_behind_valid_rows() -> Result<(), &'static str> {
        let mut session = Settings { expected: BTreeMap::from([("Quality", json!(1.0))]), spatial: false, seen: false };
        let rows = r#""vt_settings_v1":{"unconfirmed":[],"properties":{
            "Quality":{"requested":1,"observed":1,"status":0,"state":"confirmed"},
            "AverageBitRate":{"observed":0,"status":0,"state":"not_set"}
        }}"#;
        let scalar = format!(r#""vt_quality_f64_bits":{}"#, 1.0_f64.to_bits());
        let pair = format!(r#"{scalar},"vt_average_bps":0"#);
        let receipt = |fields: &str| format!("{{{fields},{rows}}}");
        Settings::observe(Some(&mut session), &receipt(&pair), false)?;
        // Keep duplicate names in the original JSON instead of constructing a map.
        for bad in [
            format!(r#""vt_quality_f64_bits":0,{pair}"#),
            format!(r#""vt_average_bps":1,{pair}"#),
            format!(r#"{scalar},"vt_average_bps":1"#),
            format!(r#"{scalar},"vt_average_bps":null"#),
            format!(r#""vt_quality_f64_bits":{},"vt_average_bps":0"#, f64::NAN.to_bits()),
            scalar,
            r#""vt_average_bps":0"#.into(),
        ] {
            assert!(Settings::observe(Some(&mut session), &receipt(&bad), true).is_err(), "{bad}");
        }
        Settings::observe(Some(&mut session), &receipt(&pair), true)
    }

    #[test]
    fn a_consistent_driver_echo_cannot_replace_the_host_bitrate_or_hide_an_earlier_row() {
        let mut session = Settings { expected: BTreeMap::from([("AverageBitRate", json!(20_000_001))]), spatial: false, seen: false };
        let row = r#""AverageBitRate":{"requested":20000000,"observed":20000000,"status":0,"state":"confirmed"}"#;
        let correct = row.replace("20000000", "20000001");
        let report = |rows: &str| r#"{"vt_settings_v1":{"unconfirmed":[],"properties":{ROWS}}}"#.replace("ROWS", rows);
        assert!(Settings::observe(Some(&mut session), &report(row), false).is_err());
        assert!(Settings::observe(Some(&mut session), &report(&format!("{row},{correct}")), false).is_err());
        Settings::observe(Some(&mut session), &report(&correct), false).unwrap();
    }
}
