//! What a session reports for each property, beside what was asked for.
//! A setter can succeed and the driver still keep another value, so only a
//! matching read counts as confirmed. Diagnostic: refusals stay in `vt`.
use crate::rate::confirmed;
use serde_json::{Map, Value, json};

/// Read even when not set, because the driver's own choice changes a comparison.
pub const OBSERVED: [&str; 10] = [
    "EncoderID",
    "PrioritizeEncodingSpeedOverQuality",
    "MaxFrameDelayCount",
    "SuggestedLookAheadFrameCount",
    "SpatialAdaptiveQPLevel",
    "MaxAllowedFrameQP",
    "MaxKeyFrameIntervalDuration",
    "Quality",
    "AverageBitRate",
    "DataRateLimits",
];

#[derive(Default)]
pub struct Settings {
    properties: Map<String, Value>,
    unconfirmed: Vec<&'static str>,
}

/// Whole numbers print without a fraction, so 60 and 60.0 compare equal.
pub fn number(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9e15 { json!(n as i64) } else { json!(n) }
}

fn same(wanted: &Value, actual: &Value) -> bool {
    // Only a fractional request may come back in single precision.
    if wanted.is_null() || actual.is_null() {
        return false;
    }
    wanted == actual || (wanted.is_f64() && wanted.as_f64().is_some_and(|n| confirmed(actual.as_f64(), n)))
}

impl Settings {
    pub fn has(&self, name: &str) -> bool {
        self.properties.contains_key(name)
    }

    /// `status` is the read's own result. A null `actual` was read, but is
    /// neither equal to the request nor a plain value.
    pub fn add(&mut self, name: &'static str, wanted: Option<Value>, status: i32, actual: Option<Value>) {
        // An out parameter on a failed read cannot confirm the request.
        let actual = actual.filter(|_| status == 0);
        let state = match (&wanted, &actual) {
            (Some(wanted), Some(actual)) if same(wanted, actual) => "confirmed",
            (Some(_), Some(_)) => "differs",
            (Some(_), None) => "unreadable",
            (None, Some(_)) => "not_set",
            (None, None) => "unavailable",
        };
        if matches!(state, "differs" | "unreadable") {
            self.unconfirmed.push(name);
        }
        let mut row = json!({"state": state, "status": status});
        for (key, value) in [("requested", wanted), ("observed", actual)] {
            if let Some(value) = value {
                row[key] = value;
            }
        }
        self.properties.insert(name.into(), row);
    }

    /// One line for a refusal, or None when every request was confirmed.
    pub fn describe(&self) -> Option<String> {
        let one = |name: &&str| {
            let row = &self.properties[*name];
            format!("{name} requested {}, {} {} (status {})", row["requested"], row["state"], row["observed"], row["status"])
        };
        (!self.unconfirmed.is_empty()).then(|| self.unconfirmed.iter().map(one).collect::<Vec<_>>().join("; "))
    }

    pub fn receipt(self) -> Value {
        json!({"properties": self.properties, "unconfirmed": self.unconfirmed})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_reads_and_unrepresentable_values_cannot_confirm_a_request() {
        let mut all = Settings::default();
        all.add("RealTime", Some(json!(false)), -1, Some(json!(false)));
        all.add("Quality", Some(Value::Null), 0, Some(Value::Null));
        all.add("AllowFrameReordering", Some(json!(false)), 0, Some(json!(0)));
        let receipt = all.receipt();
        assert_eq!(receipt["unconfirmed"], json!(["RealTime", "Quality", "AllowFrameReordering"]));
        assert!(receipt["properties"]["RealTime"].get("observed").is_none());
    }

    #[test]
    fn a_setting_the_driver_kept_or_hid_is_never_reported_as_confirmed() {
        let mut all = Settings::default();
        let fps = 30000.0 / 1001.0;
        all.add("ExpectedFrameRate", Some(number(fps)), 0, Some(number(f64::from(fps as f32))));
        all.add("MaxKeyFrameInterval", Some(json!(60)), 0, Some(number(60.0)));
        assert!(all.describe().is_none());
        // A rate that needs more than single precision has to match exactly.
        all.add("AverageBitRate", Some(json!(20_000_001)), 0, Some(number(20_000_000.0)));
        all.add("RealTime", Some(json!(false)), 0, Some(json!(true)));
        all.add("DataRateLimits", Some(json!([2_500_000, 1])), 0, Some(Value::Null));
        all.add("AllowOpenGOP", Some(json!(false)), -12900, None);
        all.add("Quality", None, 0, Some(number(0.5)));
        all.add("MaxAllowedFrameQP", None, -12900, None);
        assert!(all.has("Quality") && !all.has("EncoderID"));
        let line = all.describe().unwrap();
        assert!(line.contains("RealTime requested false") && !line.contains("Quality"), "{line}");
        let receipt = all.receipt();
        assert_eq!(receipt["unconfirmed"], json!(["AverageBitRate", "RealTime", "DataRateLimits", "AllowOpenGOP"]));
        assert!(receipt["properties"]["Quality"].get("requested").is_none());
        assert!(receipt["properties"]["AllowOpenGOP"].get("observed").is_none());
    }
}
