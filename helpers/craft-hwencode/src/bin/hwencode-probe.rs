//! Synthetic probe runner. Hardware runs require a separately installed
//! helper with the named vendor FFI on the target machine.
#![deny(unsafe_code)]

use std::{env, process::ExitCode};

use craft_hwencode::*;

const USAGE: &str = "Usage: hwencode-probe [--backend mock|videotoolbox|nvenc|amf|qsv|vaapi] [--codec h264|hevc|av1] [--width N] [--height N] [--frames N] [--quality 0..1] [--json]";
const HARDWARE_NOTE: &str = "The vendor FFI probe must run in the helper on named hardware.";

struct Options {
    backend: Backend,
    plan: Plan,
    frames: u32,
    json: bool,
}

fn options() -> Option<Options> {
    let mut args = env::args_os().skip(1);
    let mut backend = Backend::Mock;
    let mut adapter = AdapterKey("mock:probe".into());
    let mut codec = Codec::H264;
    let (mut width, mut height, mut frames) = (1920, 1080, 8);
    let mut rate_control = RateIntent::BitratePeak { kbps: 8000, peak_kbps: 12000 };
    let mut json = false;
    while let Some(arg) = args.next() {
        let flag = arg.to_str()?;
        if flag == "--json" {
            json = true;
            continue;
        }
        let value = args.next()?.into_string().ok()?;
        match flag {
            "--backend" => {
                backend = match value.as_str() {
                    "mock" => Backend::Mock,
                    "videotoolbox" => Backend::Vt,
                    "nvenc" => Backend::Nvenc,
                    "amf" => Backend::Amf,
                    "qsv" => Backend::Qsv,
                    "vaapi" => Backend::Vaapi,
                    _ => return None,
                };
                adapter = AdapterKey(format!("{value}:probe"));
            }
            "--codec" => {
                codec = match value.as_str() {
                    "h264" => Codec::H264,
                    "hevc" => Codec::Hevc,
                    "av1" => Codec::Av1,
                    _ => return None,
                }
            }
            "--width" => width = value.parse().ok()?,
            "--height" => height = value.parse().ok()?,
            "--frames" => frames = value.parse().ok()?,
            "--quality" => {
                let level = value.parse::<f32>().ok()?;
                if !(0.0..=1.0).contains(&level) {
                    return None;
                }
                rate_control = RateIntent::ConstantQuality { level };
            }
            _ => return None,
        }
    }
    if frames == 0 || width == 0 || height == 0 {
        return None;
    }
    let plan = Plan {
        adapter,
        codec,
        profile: if codec == Codec::H264 { Profile::High } else { Profile::Main },
        depth: 8,
        chroma: Chroma::Yuv420,
        alpha: false,
        width,
        height,
        rate: [30, 1],
        keyint: 60,
        rate_control,
        quality: QualityIntent::Balanced,
        colour: Colour { primaries: 1, transfer: 1, matrix: 1, range: Range::Limited },
        hdr: None,
        low_power: false,
    };
    Some(Options { backend, plan, frames, json })
}

fn run(report: &mut ProbeReport, frames: u32) -> Result<(), Refusal> {
    let plan = &report.requested;
    let caps = candidate_caps(report.backend, plan.adapter.clone(), report.driver.clone());
    let candidate = Candidate { caps, same_adapter_as_render: true, discrete: false };
    // Negotiation performs the whole-plan caps check before mapping rates.
    let receipt = negotiate(Policy::Auto, plan, &[candidate]);
    // A plan this backend can never take is refused with its real reason
    // even without the helper; only a viable plan reports HelperMissing.
    let chosen = receipt.chosen.ok_or(receipt.fallback_reason.unwrap_or(Refusal::NoDevice))?;
    if report.backend != Backend::Mock {
        return Err(Refusal::HelperMissing);
    }
    let bytes = usize::try_from(report.bytes_per_frame_cpu.min(1024 * 1024)).map_err(|_| Refusal::InvalidSlot)?;
    let payload = vec![0u8; bytes];
    let transport = InProcessTransport::new(MockEncoder::default());
    report.transport = transport.name().into();
    let mut session = Session::new(transport, plan.clone(), 0);
    let actual = session.open()?;
    verify_actual(plan, &actual, chosen.backend)?;
    for _ in 0..frames {
        session.submit(&payload)?;
    }
    session.flush()?;
    report.probe_frames_encoded = u32::try_from(session.packets_received()).map_err(|_| Refusal::InvalidPacket)?;
    report.size_bytes = Some(session.bytes_received());
    report.actual = Some(actual);
    report.packets_valid = true;
    Ok(())
}

fn probe(opts: Options) -> ProbeReport {
    let mock = opts.backend == Backend::Mock;
    let pixels = u64::from(opts.plan.width) * u64::from(opts.plan.height);
    // Report the full NV12 transfer budget even though the synthetic encoder
    // only inspects a bounded payload. Oversized dimensions fail caps.
    let mut report = ProbeReport {
        machine: env::var("HOSTNAME").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "unknown".into()),
        os: env::consts::OS.into(),
        gpu: if mock { "mock (synthetic, no hardware)" } else { "unprobed" }.into(),
        driver: if mock { "synthetic" } else { "unknown" }.into(),
        backend: opts.backend,
        helper_version: env!("CARGO_PKG_VERSION").into(),
        requested: opts.plan,
        actual: None,
        transport: if mock { "in-process" } else { "helper (unavailable)" }.into(),
        bytes_per_frame_cpu: pixels.checked_add(pixels / 2).unwrap_or(0),
        sustained_fps: None,
        size_bytes: None,
        psnr_db: None,
        refusal: None,
        probe_frames_encoded: 0,
        packets_valid: false,
    };
    if let Err(reason) = run(&mut report, opts.frames).and_then(|()| report.validate()) {
        report.refusal = Some(reason);
        report.actual = None;
    }
    report
}

fn main() -> ExitCode {
    let Some(opts) = options() else {
        eprintln!("{USAGE}");
        return ExitCode::from(64);
    };
    let json = opts.json;
    let report = probe(opts);
    if report.backend != Backend::Mock {
        eprintln!("{HARDWARE_NOTE}");
    }
    if json {
        match serde_json::to_string_pretty(&report) {
            Ok(output) => println!("{output}"),
            Err(error) => {
                eprintln!("Cannot serialize probe report: {error}");
                return ExitCode::from(2);
            }
        }
    } else {
        println!("{} on {} ({})", descriptor(report.backend).display_name, report.machine, report.os);
        println!("GPU: {}\nTransport: {}", report.gpu, report.transport);
        println!("NV12 bytes per frame: {}", report.bytes_per_frame_cpu);
        println!("Encoded frames: {}\nPackets valid: {}", report.probe_frames_encoded, report.packets_valid);
        if let Some(actual) = &report.actual {
            println!("Mode: {}", actual.mode_label);
        }
        if let Some(reason) = report.refusal {
            println!("Refused: {reason}");
        }
        println!("Sustained FPS and PSNR are unmeasured.");
    }
    if report.refusal.is_some() { ExitCode::from(2) } else { ExitCode::SUCCESS }
}
