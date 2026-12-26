//! Headless smoke report for the mock backend. No driver or helper is started.
#![deny(unsafe_code)]

use std::env;
use std::error::Error;
use std::fs::File;
use std::io::{self, Write};
use std::process::ExitCode;

use craft_hwencode::v2::*;
use serde_json::{Value, json};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const COLOUR: Colour = Colour { primaries: 1, transfer: 1, matrix: 1, range: Range::Limited };

fn mock_device() -> DeviceCaps {
    let h264 = CodecCaps {
        codec: Codec::H264,
        profile: Profile::High,
        depth: 8,
        chroma: Chroma::Yuv420,
        alpha: false,
        min_size: [64, 64],
        max_size: [3840, 2160],
        alignment: [2, 2],
        max_rate: [60, 1],
        rate_modes: vec![RateMode::BitratePeak, RateMode::ConstantQuality],
        max_kbps: 100_000,
        max_keyint: 120,
        qualities: vec![QualityIntent::Quality],
        colours: vec![COLOUR],
        hdr_static: false,
        low_power: false,
    };
    let hevc = CodecCaps { codec: Codec::Hevc, profile: Profile::Main10, depth: 10, ..h264.clone() };
    DeviceCaps {
        adapter: AdapterKey("mock:0".into()),
        backend: Backend::Mock,
        driver: "synthetic".into(),
        codecs: vec![h264, hevc],
        max_w: 3840,
        max_h: 2160,
        sessions_free: Some(1),
    }
}

fn cases(device: &DeviceCaps) -> Vec<Plan> {
    let mut plans = Vec::new();
    for caps in &device.codecs {
        for (width, height) in [(1920, 1080), (3840, 2160)] {
            for rate_control in [RateIntent::BitratePeak { kbps: 15_000, peak_kbps: 25_000 }, RateIntent::ConstantQuality { level: 0.75 }] {
                plans.push(Plan {
                    adapter: device.adapter.clone(),
                    codec: caps.codec,
                    profile: caps.profile,
                    depth: caps.depth,
                    chroma: Chroma::Yuv420,
                    alpha: false,
                    width,
                    height,
                    rate: [30_000, 1001],
                    keyint: 60,
                    rate_control,
                    quality: QualityIntent::Quality,
                    colour: COLOUR,
                    hdr: None,
                    low_power: false,
                });
            }
        }
    }
    plans
}

fn report() -> Result<(Value, bool), Refusal> {
    let device = mock_device();
    let mock = MockEncoder::new(device.clone())?;
    let hello = VideoHello { version: VIDEO_VERSION, app_min: "0.27.1".into(), devices: vec![device.clone()] };
    let mut results = Vec::new();
    let mut passed = true;
    for (index, plan) in cases(&device).into_iter().enumerate() {
        let request = hello.request(index as u64 + 1, VERSION, Backend::Mock, plan)?;
        let result = mock.probe(&request).and_then(|response| response.checked(&request));
        let (opened, reason) = match result {
            Ok(opened) => (Some(opened), None),
            Err(reason) => {
                passed = false;
                eprintln!("Probe {} failed with {reason}", request.id);
                (None, Some(reason))
            }
        };
        results.push(json!({
            "requested": request.plan, "opened": opened, "reason": reason,
            "probe_key": request.key, "blacklisted": false,
            "adapter_match": request.key.adapter == device.adapter,
            "bytes_per_frame_crossing_cpu": null, "sustained_fps_60s": null,
            "output_bytes": null, "psnr_db": null
        }));
    }
    let report = json!({
        "kind": "mock", "hardware_verified": false, "version": VIDEO_VERSION,
        "machine": env::consts::ARCH, "os": env::consts::OS, "gpu": null,
        "driver": device.driver, "backend": device.backend, "backend_version": VERSION,
        "helper_version": VERSION, "transport": "in_process", "results": results
    });
    Ok((report, passed))
}

fn run() -> Result<ExitCode, Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let mut path = None;
    while let Some(arg) = args.next() {
        if arg == "--backend" {
            let backend = args.next().ok_or("Missing backend")?;
            if backend != "mock" {
                eprintln!("{}", json!({"status": "refused", "reason": Refusal::NoDevice}));
                return Err("Only --backend mock is available in this harness.".into());
            }
        } else if arg == "--json" && path.is_none() {
            path = Some(args.next().ok_or("Missing report path")?);
        } else {
            return Err("Usage: hwencode-probe-v2 [--backend mock] [--json NEW_FILE]".into());
        }
    }
    let (report, passed) = report()?;
    let mut out: Box<dyn Write> = match path {
        Some(path) => Box::new(File::create_new(path)?),
        None => Box::new(io::stdout()),
    };
    serde_json::to_writer_pretty(&mut out, &report)?;
    writeln!(out)?;
    out.flush()?;
    eprintln!("Mock probe complete. Hardware speed and picture quality were not measured.");
    Ok(if passed { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn main() -> ExitCode {
    run().unwrap_or_else(|error| {
        eprintln!("{error}");
        ExitCode::FAILURE
    })
}
