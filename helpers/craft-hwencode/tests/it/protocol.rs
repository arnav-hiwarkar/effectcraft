use super::{device, plan};
use craft_hwencode::v2::*;

pub(super) fn request() -> ProbeRequest {
    VideoHello { version: VIDEO_VERSION, app_min: "0.27.1".into(), devices: vec![device()] }
        .request(1, env!("CARGO_PKG_VERSION"), Backend::Mock, plan())
        .unwrap()
}

#[test]
fn wire_refusal_keeps_its_reason_and_cannot_answer_another_request() {
    let req = request();
    let json = serde_json::to_string(&req).unwrap();
    assert_eq!(serde_json::from_str::<ProbeRequest>(&json).unwrap(), req);
    let reply = r#"{"version":2,"id":1,"result":{"status":"refused","reason":"session_limit"}}"#;
    let response: ProbeResponse = serde_json::from_str(reply).unwrap();
    assert_eq!(response.clone().checked(&req), Err(Refusal::SessionLimit));
    let other = ProbeRequest { id: req.id + 1, ..req };
    assert_eq!(response.checked(&other), Err(Refusal::InvalidMessage));
    for invalid in [reply.replace("session_limit", "unknown"), reply.replace(r#","reason":"session_limit""#, ""), reply.replace("refused", "accepted")] {
        assert!(serde_json::from_str::<ProbeResponse>(&invalid).is_err());
    }
}

#[test]
fn v1_or_stale_claims_cannot_authorize_a_probe() {
    let mut req = request();
    let mut caps = device();
    caps.driver.push_str("-new");
    assert_eq!(req.check(&caps, env!("CARGO_PKG_VERSION")), Err(Refusal::AdapterMismatch));
    req.version = 1;
    assert_eq!(req.check(&device(), env!("CARGO_PKG_VERSION")), Err(Refusal::VersionMismatch));
}

#[test]
fn fallback_is_explicit_and_cancellation_is_final() {
    let missing = || Err::<(), _>(Refusal::HelperMissing);
    assert_eq!(Policy::Auto.start(missing), Ok(Selection::Software(Refusal::HelperMissing)));
    assert_eq!(Policy::Required.start(missing), Err(Refusal::HelperMissing));
    assert_eq!(Policy::Auto.start(|| Err::<(), _>(Refusal::Cancelled)), Err(Refusal::Cancelled));
    assert_eq!(Policy::Off.start::<()>(|| panic!("disabled probe ran")), Ok(Selection::Software(Refusal::Disabled)));
}

#[test]
fn smoke_report_never_claims_hardware_measurements() {
    let run = std::process::Command::new(env!("CARGO_BIN_EXE_hwencode-probe-v2")).args(["--backend", "mock"]).output().unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    let report: serde_json::Value = serde_json::from_slice(&run.stdout).unwrap();
    assert_eq!(report["hardware_verified"], false);
    for name in ["machine", "os", "gpu", "driver", "backend_version", "helper_version", "transport"] {
        assert!(report.get(name).is_some(), "missing {name}");
    }
    let results = report["results"].as_array().unwrap();
    assert!(!results.is_empty());
    for row in results {
        let requested: Plan = serde_json::from_value(row["requested"].clone()).unwrap();
        let opened: Opened = serde_json::from_value(row["opened"].clone()).unwrap();
        opened.check(&requested).unwrap();
        assert_eq!(row["probe_key"]["backend"], "mock");
        assert_eq!(row["adapter_match"], true);
        assert_eq!(row["blacklisted"], false);
        for field in ["reason", "sustained_fps_60s", "bytes_per_frame_crossing_cpu", "output_bytes", "psnr_db"] {
            assert_eq!(row.get(field), Some(&serde_json::Value::Null), "misleading or missing {field}");
        }
    }
}
