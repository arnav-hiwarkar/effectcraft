//! Optional upload queue for Linux VAAPI. The host's exchange slots and
//! packet delay are separate from the encoder's device surfaces.
use std::ffi::OsStr;

use serde_json::{Value, json};

use super::{Open, Result, Surface, invalid};

// Visible payload requested via extra_hw_frames only. Driver padding, codec
// reference surfaces and the filter's own allocation are not observable here.
const EXTRA_BYTES: u64 = 128 << 20;

#[derive(Clone, Copy)]
pub(super) struct Queue {
    pub depth: u8,
    pub extra: u8,
}

impl Queue {
    // Called after Open::validate has bound the API, profile, layout and size.
    pub fn negotiate(plan: &Open, reorder: bool, requested: Option<&OsStr>) -> Result<Option<Self>> {
        let Some(value) = requested.filter(|_| plan.device == "vaapi") else {
            return Ok(None);
        };
        let depth = match value.to_str() {
            Some("1") => 1,
            Some("2") => 2,
            Some("4") => 4,
            _ => return Err(invalid("expected VAAPI async depth 1, 2 or 4")),
        };
        if reorder {
            return Err(invalid("VAAPI queue trial requires zero B-frames"));
        }
        // Leave room for upload and handoff while the encoder is busy. A large
        // Main10 request must decline rather than silently switching to NV12.
        let extra = depth + 2;
        if u64::from(extra) * plan.picture_len() > EXTRA_BYTES {
            return Err(invalid("VAAPI upload trial exceeds the extra surface budget"));
        }
        Ok(Some(Self { depth, extra }))
    }

    pub fn receipt(self, plan: &Open) -> Value {
        json!({
            "async_depth":self.depth, "extra_hw_frames":self.extra,
            "extra_visible_bytes":u64::from(self.extra) * plan.picture_len(),
            "surface":Surface::for_depth(plan.bit_depth), "driver_readback":false
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::DELAY;
    use super::*;

    fn plan(codec: &str, profile: &str, depth: u8, width: u32, height: u32) -> Open {
        let len = width * height * 3 / if depth == 10 { 1 } else { 2 };
        serde_json::from_value(json!({
            "job":1,"device":"vaapi","codec":codec,"profile":profile,"bit_depth":depth,
            "width":width,"height":height,"rate":[60000,1001],"bitrate_kbps":20000,"keyint":60,
            "colour":{"primaries":1,"transfer":1,"matrix":1,"range":"limited"},
            "slots":[{"in":{"offset":0,"len":len},"out":{"offset":len,"len":4096}}]
        }))
        .unwrap()
    }

    #[test]
    fn charge_the_negotiated_precision_without_downgrading_or_growing_packet_delay() {
        for (codec, profile, bits, surface) in [("h264", "high", 8, "nv12"), ("hevc", "main", 8, "nv12"), ("hevc", "main10", 10, "p010le")] {
            for (w, h) in [(128, 128), (1920, 1080), (3840, 2160), (4096, 2160)] {
                let p = plan(codec, profile, bits, w, h);
                p.validate("vaapi", p.picture_len() + 4096).unwrap();
                for depth in [1u8, 2, 4] {
                    let result = Queue::negotiate(&p, false, Some(OsStr::new(&depth.to_string())));
                    if bits == 10 && w >= 3840 && depth == 4 {
                        assert!(result.is_err());
                        continue;
                    }
                    let queue = result.unwrap().unwrap();
                    let request = queue.receipt(&p);
                    assert_eq!(request["surface"], surface);
                    assert_eq!(request["async_depth"], depth);
                    assert!(queue.extra > depth && u64::from(queue.extra) < DELAY);
                    assert!(request["extra_visible_bytes"].as_u64().unwrap() <= EXTRA_BYTES);
                    assert_eq!(request["driver_readback"], false);
                }
            }
        }
    }

    #[test]
    fn queue_is_explicit_and_scoped_to_vaapi_without_reordering() {
        let mut p = plan("hevc", "main10", 10, 1920, 1080);
        assert!(Queue::negotiate(&p, true, None).unwrap().is_none());
        for bad in ["", "0", "02", "3", "8", "4 -bf 1"] {
            assert!(Queue::negotiate(&p, false, Some(OsStr::new(bad))).is_err());
        }
        let depth = Some(OsStr::new("2"));
        assert!(Queue::negotiate(&p, true, depth).is_err());
        p.device = "qsv".into();
        assert!(Queue::negotiate(&p, false, depth).unwrap().is_none());
    }
}
