//! Bind the bridge's live forced-IDR trial to the accepted open. An installed
//! encoder can report which route it ran, but cannot attest physical execution.

use super::{Codec, EncodeParams, Opened};

#[derive(serde::Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub(super) enum LiveProbe {
    #[serde(rename = "forced_idr")]
    ForcedIdr { codec: Codec, width: u32, height: u32, rate: [u32; 2], keyint: u32, checked_packets: u32 },
}

// Never downgrade a malformed extension to a legacy reply. Check the raw
// receipt first with typed deserialization so duplicate fields also fail.
pub(super) fn claims_bridge(json: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(json)
        .is_ok_and(|v| ["requested_rate", "probe_frames", "live_probe", "d3d11va_verified_frames"].iter().any(|key| v.get(key).is_some()))
}

impl Opened {
    /// Return the requested rate mode and number of validated probe packets.
    /// The v1 bridge buffers exactly its delay beyond the second IDR. One
    /// reordered picture needs a fourth packet to exercise the B picture too.
    pub fn confirmed_probe(&self, api: &str, p: &EncodeParams, depth: u8) -> Option<(&'static str, u32)> {
        let bridge = self.bridge.as_ref()?;
        let &LiveProbe::ForcedIdr { codec, width, height, rate, keyint, checked_packets } = bridge.live_probe.as_ref()?;
        let mode = bridge.confirmed_request(api, &p.profile, depth, p.bitrate_kbps)?;
        // The MF bridge always round-trips the complete zero-reorder probe.
        // Never accept a generic IDR receipt or credit the decode to another API.
        let mf = api.eq_ignore_ascii_case("mf");
        if bridge.d3d11va_verified_frames != mf.then_some(checked_packets)
            || (mf && (self.reorder != 0 || depth != 8 || bridge.requested_intel.is_some()))
            || !self.hardware
            || p.vt_quality_permille.is_some()
            || !p.device.eq_ignore_ascii_case(api)
            || (codec, width, height, rate, keyint) != (p.codec, p.width, p.height, p.rate, p.keyint)
            || self.reorder > 1
            || checked_packets != 3 + self.reorder
            || checked_packets.checked_add(self.delay)? != bridge.probe_frames
        {
            return None;
        }
        Some((mode, checked_packets))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::wire::{Colour, ColourRange};
    use serde_json::json;

    #[test]
    fn live_probe_binds_main10_and_counts_only_packets_checked_before_open() {
        let mut params = EncodeParams {
            device: "qsv".into(),
            codec: Codec::Hevc,
            width: 3840,
            height: 2160,
            rate: [30000, 1001],
            bitrate_kbps: 4000,
            vt_quality_permille: None,
            profile: "main10".into(),
            keyint: 60,
            colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: ColourRange::Limited },
        };
        let mut receipt = json!({
            "provider":"qsv","profile":"main10","bit_depth":10,"probe_frames":12,
            "requested_rate":{"mode":"vbr","average_kbps":4000,"peak_kbps":8000,"buffer_kbits":8000,"driver_readback":false},
            "live_probe":{"kind":"forced_idr","codec":"hevc","width":3840,"height":2160,"rate":[30000,1001],"keyint":60,"checked_packets":4}
        });
        let mut opened = Opened {
            bridge: Some(serde_json::from_value(receipt.clone()).unwrap()),
            job: 1,
            surface: true,
            codec_config: vec![],
            delay: 8,
            reorder: 1,
            hardware: true,
            vt_quality_permille: None,
        };
        assert_eq!(opened.confirmed_probe("QSV", &params, 10), Some(("VBR", 4)));
        assert!(opened.confirmed_probe("QSV", &params, 8).is_none());
        for (field, value) in [
            ("codec", json!("h264")),
            ("rate", json!([30, 1])),
            ("width", json!(1920)),
            ("height", json!(1080)),
            ("keyint", json!(30)),
            ("checked_packets", json!(12)),
        ] {
            let mut changed = receipt.clone();
            changed["live_probe"][field] = value;
            opened.bridge = Some(serde_json::from_value(changed).unwrap());
            assert!(opened.confirmed_probe("QSV", &params, 10).is_none(), "{field}");
        }
        opened.bridge = Some(serde_json::from_value(receipt.clone()).unwrap());
        opened.hardware = false;
        assert!(opened.confirmed_probe("QSV", &params, 10).is_none());
        opened.hardware = true;
        params.device = "amf".into();
        assert!(opened.confirmed_probe("QSV", &params, 10).is_none());
        receipt["live_probe"]["kind"] = json!("listing");
        assert!(serde_json::from_value::<super::super::BridgeReceipt>(receipt).is_err());
    }
}
