//! The bitrate-only Intel selector is distinct from --encode-mode.
//! A fallback starts a new process and must not inherit the previous
//! candidate's requested power setting or speed level.
use super::{EncodeParams, Opened};

impl Opened {
    pub(super) fn matches_intel_trial(&self, requested: Option<&str>, process_bridge: bool, p: &EncodeParams, depth: u8) -> bool {
        let reported = self.bridge.as_ref().and_then(|bridge| bridge.requested_intel.as_deref());
        let Some(label) = requested else { return reported.is_none() };
        process_bridge
            && matches!(p.device.as_str(), "qsv" | "vaapi")
            && matches!(label.as_bytes(), [b'l', b'p', b'1'..=b'7'] | [b's', b't', b'd', b'1'..=b'7'])
            && reported == Some(label)
            && self.reorder == 0
            && self.confirmed_probe(&p.device, p, depth).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{BridgeReceipt, Codec, Colour, ColourRange, probe};
    use super::*;
    use serde_json::{Value, json};

    fn params(api: &str) -> EncodeParams {
        EncodeParams {
            device: api.into(),
            codec: Codec::Hevc,
            width: 3840,
            height: 2160,
            rate: [30000, 1001],
            bitrate_kbps: 12000,
            vt_quality_permille: None,
            profile: "main10".into(),
            keyint: 60,
            colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: ColourRange::Limited },
        }
    }

    fn receipt(api: &str) -> Value {
        json!({
            "job":1, "provider":api, "profile":"main10", "bit_depth":10, "probe_frames":11,
            "requested_intel":"lp4",
            "requested_rate":{"mode":"vbr","average_kbps":12000,"peak_kbps":24000,"buffer_kbits":24000,"driver_readback":false},
            "live_probe":{"kind":"forced_idr","codec":"hevc","width":3840,"height":2160,"rate":[30000,1001],"keyint":60,"checked_packets":3}
        })
    }

    fn session(value: Value) -> Opened {
        Opened {
            bridge: Some(serde_json::from_value(value).unwrap()),
            job: 1,
            surface: true,
            codec_config: vec![],
            delay: 8,
            reorder: 0,
            hardware: true,
            vt_quality_permille: None,
        }
    }

    #[test]
    fn incomplete_intel_telemetry_cannot_become_a_legacy_hardware_reply() {
        for raw in [
            r#"{"op":"encode.opened","hardware":true,"requested_intel":"lp4"}"#,
            r#"{"hardware":true,"requested_intel":{},"requested_intel":null}"#,
            r#"{"hardware":true,"requested_\u0069ntel":42}"#,
            r#"{"hardware":true,"applied_intel":"std4"}"#,
            r#"{"hardware":true,"intel_readback":true}"#,
        ] {
            assert!(serde_json::from_str::<BridgeReceipt>(raw).is_err());
            assert!(probe::claims_bridge(raw));
        }
        assert!(!probe::claims_bridge(r#"{"op":"encode.opened","hardware":true}"#));
        for key in ["applied_intel", "intel_readback"] {
            let mut reply = receipt("qsv");
            reply[key] = Value::Null;
            assert!(serde_json::from_value::<BridgeReceipt>(reply.clone()).is_ok());
            reply[key] = json!({"low_power":false,"target_usage":7});
            assert!(serde_json::from_value::<BridgeReceipt>(reply).is_err());
        }
    }

    #[test]
    fn intel_fallback_never_inherits_another_power_or_speed_request() {
        for api in ["qsv", "vaapi"] {
            let p = params(api);
            let mut reply = receipt(api);
            for level in 1..=7 {
                for power in ["lp", "std"] {
                    let label = format!("{power}{level}");
                    reply["requested_intel"] = json!(label);
                    let opened = session(reply.clone());
                    assert!(opened.matches_intel_trial(Some(&label), true, &p, 10));
                    assert!(!opened.matches_intel_trial(None, true, &p, 10));
                    assert_eq!(opened.matches_intel_trial(Some("lp4"), true, &p, 10), label == "lp4");
                }
            }
            reply["requested_intel"] = Value::Null;
            let mut plain = session(reply);
            assert!(plain.matches_intel_trial(None, true, &p, 10));
            assert!(!plain.matches_intel_trial(Some("lp4"), true, &p, 10));
            plain.bridge = None;
            assert!(plain.matches_intel_trial(None, false, &p, 10));
            assert!(!plain.matches_intel_trial(Some("lp4"), true, &p, 10));
        }
    }

    #[test]
    fn intel_echo_needs_consistent_live_bitrate_evidence() {
        let p = params("qsv");
        let accepts = |opened: &Opened| opened.matches_intel_trial(Some("lp4"), true, &p, 10);
        let mut opened = session(receipt("qsv"));
        assert!(accepts(&opened));
        assert!(!opened.matches_intel_trial(Some("lp4"), false, &p, 10));
        assert!(!opened.matches_intel_trial(Some("lp4"), true, &p, 8));
        opened.hardware = false;
        assert!(!accepts(&opened));
        assert!(!accepts(&session(receipt("vaapi"))));
        let mut cbr = receipt("qsv");
        cbr["requested_rate"] = json!({"mode":"cbr","average_kbps":12000,"peak_kbps":12000,"buffer_kbits":12000,"driver_readback":false});
        assert!(accepts(&session(cbr)));
        for (key, value) in [("requested_mode", json!("lp4-vbr")), ("probe_inputs", json!(1)), ("live_probe", Value::Null)] {
            let mut bad = receipt("qsv");
            bad[key] = value;
            assert!(!accepts(&session(bad)));
        }
        let mut bad = receipt("qsv");
        bad["requested_rate"]["peak_kbps"] = json!(12000);
        assert!(!accepts(&session(bad)));
        // Even a self-consistent four-packet B probe cannot attest this trial.
        let mut reordered = receipt("qsv");
        reordered["probe_frames"] = json!(12);
        reordered["live_probe"]["checked_packets"] = json!(4);
        let mut opened = session(reordered);
        opened.reorder = 1;
        assert!(!accepts(&opened));
    }
}
