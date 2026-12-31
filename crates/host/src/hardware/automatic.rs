//! Native session defaults. Only the bundled executable and its adjacent
//! evidence are eligible. Project and settings directories never supply code.
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use effectcraft_helper_host::video::client::{CalibrationWorkload, InstalledCalibration};
use effectcraft_project::render_queue::RateControlMode;

use super::{
    Codec, Command, ExportJob, HELPER_ARG, HardwareCodec, HardwareExporter, HardwareRequest, OutputFormat, VideoAdapter, VideoHelperEncoder, VideoProvider,
};

const LIMIT: u64 = 256 * 1024;

// Explicit probe support does not qualify an API for bundled Auto.
const WINDOWS_AUTO: &[VideoProvider] = &[VideoProvider::Nvenc, VideoProvider::Amf, VideoProvider::Qsv];
const OTHER_AUTO: &[VideoProvider] = &[VideoProvider::VideoToolbox, VideoProvider::Nvenc, VideoProvider::Amf, VideoProvider::Qsv, VideoProvider::Vaapi];
const AUTO: &[VideoProvider] = if cfg!(windows) { WINDOWS_AUTO } else { OTHER_AUTO };

fn providers(program: &Path, bytes: &[u8], allowed: &[VideoProvider], require_workload: bool) -> Option<Vec<VideoAdapter>> {
    let tables: Vec<InstalledCalibration> = serde_json::from_slice(bytes).ok()?;
    if !(1..=allowed.len()).contains(&tables.len()) {
        return None;
    }
    let mut adapters = Vec::new();
    for mut table in tables {
        let provider = VideoProvider::advertised(&table.api)?;
        if !allowed.contains(&provider) || !table.qualified() || adapters.iter().any(|a: &VideoAdapter| a.provider == Some(provider)) {
            return None;
        }
        let node = table.render_node;
        if node.is_some() && !(cfg!(target_os = "linux") && matches!(provider, VideoProvider::Vaapi | VideoProvider::Qsv)) {
            return None;
        }
        if require_workload {
            table.require_workload();
        }
        let program = program.to_owned();
        let mut adapter = VideoAdapter::probe(provider, move || {
            let mut command = Command::new(&program);
            command.arg(HELPER_ARG);
            if provider != VideoProvider::VideoToolbox {
                // Use the packaged encoder, never a PATH or project lookup.
                let ffmpeg = program.with_file_name(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" });
                command.env("EFFECTCRAFT_HW_FFMPEG", ffmpeg);
                if let Some(n) = node {
                    command.env("EFFECTCRAFT_HW_RENDER_NODE", format!("/dev/dri/renderD{n}"));
                }
            }
            command
        });
        adapter.calibration = Some(Arc::new(table));
        adapters.push(adapter);
    }
    Some(adapters)
}

// Do this before handing a hardware hook to the exporter. A hook changes
// which software history and cut planning paths can run, even on refusal.
pub(super) fn unavailable(adapters: &[VideoAdapter], job: &ExportJob) -> Option<&'static str> {
    if adapters.is_empty() {
        return Some("no valid bundled quality calibration");
    }
    let item = job.item;
    let output = &item.output;
    let (codec, bit_depth) = match output.format {
        OutputFormat::H264 => (Codec::H264, 8),
        OutputFormat::Hevc if output.codec.rate_control == RateControlMode::Bitrate => (Codec::Hevc, output.codec.profile.bit_depth()),
        _ => return Some("no bundled calibration for this rate control"),
    };
    let comp = job.project.comp(item.comp)?;
    let (width, height) = effectcraft_export::output_size(comp, &item.settings, output);
    let movie = CalibrationWorkload { codec, bit_depth, width, height, frames: item.settings.frame_count(comp), kbps: output.bitrate_kbps };
    adapters
        .iter()
        .all(|a| a.calibration.as_ref().is_some_and(|table| table.probe_priority(movie).is_none()))
        .then_some("no bundled calibration for this movie")
}

pub(super) fn candidates<'a>(adapters: impl Iterator<Item = &'a VideoAdapter>, r: HardwareRequest) -> Vec<&'a VideoAdapter> {
    let codec = match r.codec {
        HardwareCodec::H264 => Codec::H264,
        HardwareCodec::Hevc => Codec::Hevc,
        HardwareCodec::Av1 => return Vec::new(),
    };
    let movie = CalibrationWorkload { codec, bit_depth: r.bit_depth, width: r.width, height: r.height, frames: r.frames, kbps: r.bitrate_kbps };
    let mut ranked: Vec<_> = adapters.filter_map(|a| a.calibration.as_ref()?.probe_priority(movie).map(|speed| (a, speed))).collect();
    // Stable ties preserve the installation order. Only a live probe and
    // exact calibration key can admit any of these candidates.
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    ranked.into_iter().map(|(a, _)| a).collect()
}

fn load(program: &Path, require_workload: bool) -> Option<Vec<VideoAdapter>> {
    let path = program.with_file_name("effectcraft-hardware-v1.json");
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() > LIMIT {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > LIMIT {
        return None;
    }
    providers(program, &bytes, AUTO, require_workload)
}

pub(crate) fn installed() -> Option<HardwareExporter> {
    if std::env::var_os("EFFECTCRAFT_AUTO_HARDWARE").is_some_and(|value| value != "1") {
        return None;
    }
    let require_workload = std::env::var_os("EFFECTCRAFT_AUTO_REQUIRE_WORKLOAD").is_some_and(|v| v == "1");
    let program = effectcraft_helper_host::video::find_video_helper()?;
    let hardware = bundled(&program, require_workload)?;
    Some(HardwareExporter { files: Default::default(), hardware, automatic: true })
}

fn bundled(program: &Path, require_workload: bool) -> Option<VideoHelperEncoder> {
    if !program.is_absolute() || !program.symlink_metadata().ok()?.is_file() {
        return None;
    }
    // An empty fleet keeps missing calibration visible to Auto. Forced
    // Hardware rejects it before the exporter can select software.
    let mut hardware = VideoHelperEncoder::configured(load(program, require_workload).unwrap_or_default());
    hardware.automatic_history = true;
    hardware.start_timeout = std::time::Duration::from_secs(5);
    Some(hardware)
}

impl HardwareExporter {
    /// Require installed workload evidence, a matching live probe and
    /// physical session confirmation. Independent of the Auto preference.
    pub fn calibrated() -> Result<Self, String> {
        let program = effectcraft_helper_host::video::find_video_helper().ok_or("no bundled video helper installed")?;
        Self::calibrated_at(&program)
    }

    fn calibrated_at(program: &Path) -> Result<Self, String> {
        let hardware = bundled(program, true).ok_or("invalid bundled video helper")?;
        // Workload filtering can leave only empty tables from an older installation.
        if !hardware.adapters.iter().any(|a| a.calibration.as_ref().is_some_and(|table| table.qualified())) {
            return Err("no valid bundled quality calibration".into());
        }
        Self::confirmed(hardware)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn table(api: &str, speed: f64, frames: u64) -> serde_json::Value {
        json!({
            "api":api, "generation":"driver-test", "quality":[{
                "key":"0123456789abcdef", "points":4, "worst_scene_bd_pct_yuv":[0,1,2], "worst_scene_bd_pct_vmaf":1,
                "median_speed_vs_patched_sw":speed, "independent_decode_and_metadata_passed":true,
                "workload":{"codec":"hevc","bit_depth":8,"width":1920,"height":1080,"frames":frames,"kbps":8000}
            }]
        })
    }

    fn movie() -> HardwareRequest {
        HardwareRequest {
            codec: HardwareCodec::Hevc,
            bit_depth: 8,
            quality: None,
            frames: 30,
            width: 1920,
            height: 1080,
            rate: [30, 1],
            bitrate_kbps: 8000,
            keyint: 60,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        }
    }

    #[test]
    fn auto_reserves_startup_time_only_for_plausible_movies_and_prefers_the_faster_match() {
        let mut legacy = table("amf", 8.0, 30);
        legacy["quality"][0].as_object_mut().unwrap().remove("workload");
        let tables = json!([legacy, table("qsv", 2.0, 30), table("nvenc", 5.0, 90), table("vaapi", 3.0, 30)]);
        let program = std::env::current_exe().unwrap();
        let bytes = serde_json::to_vec(&tables).unwrap();
        let adapters = providers(&program, &bytes, OTHER_AUTO, false).unwrap();
        let movie = movie();
        let native = serde_json::to_vec(&tables.as_array().unwrap()[..3]).unwrap();
        let windows = providers(&program, &native, WINDOWS_AUTO, false).unwrap();
        let ranked = candidates(windows.iter(), movie).into_iter().filter_map(|a| a.provider).collect::<Vec<_>>();
        assert_eq!(ranked, [VideoProvider::Qsv, VideoProvider::Amf]);
        let order = |r| candidates(adapters.iter(), r).into_iter().filter_map(|a| a.provider).collect::<Vec<_>>();
        assert_eq!(order(movie), [VideoProvider::Vaapi, VideoProvider::Qsv, VideoProvider::Amf]);
        assert_eq!(order(HardwareRequest { frames: 90, ..movie }), [VideoProvider::Nvenc, VideoProvider::Amf]);
        for other in [
            HardwareRequest { bit_depth: 10, ..movie },
            HardwareRequest { bitrate_kbps: 8001, ..movie },
            HardwareRequest { codec: HardwareCodec::H264, ..movie },
            HardwareRequest { width: 1280, ..movie },
        ] {
            assert_eq!(order(other), [VideoProvider::Amf]);
        }
        assert!(candidates(adapters[1..].iter(), HardwareRequest { height: 720, ..movie }).is_empty());
        assert!(!adapters[1].calibration.as_ref().unwrap().accepts(123));

        let strict = providers(&program, &bytes, OTHER_AUTO, true).unwrap();
        let ranked = candidates(strict.iter(), movie).into_iter().filter_map(|a| a.provider).collect::<Vec<_>>();
        assert_eq!(ranked, [VideoProvider::Vaapi, VideoProvider::Qsv]);
        assert!(candidates(strict.iter(), HardwareRequest { height: 720, ..movie }).is_empty());

        // Filtering legacy rows must not hide a duplicate of a retained key.
        let mut duplicate = tables[1].clone();
        duplicate["quality"].as_array_mut().unwrap().push(tables[0]["quality"][0].clone());
        assert!(providers(&program, &serde_json::to_vec(&[duplicate]).unwrap(), OTHER_AUTO, true).is_none());
    }

    #[test]
    fn forced_calibration_rejects_missing_or_stale_evidence_without_software_history() {
        use effectcraft_export::{HardwareRefusal, HardwareVideo};

        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("helper");
        std::fs::write(&program, []).unwrap();
        assert!(HardwareExporter::calibrated_at(&program).is_err());

        let mut legacy = table("qsv", 2.0, 30);
        legacy["quality"][0].as_object_mut().unwrap().remove("workload");
        let path = dir.path().join("effectcraft-hardware-v1.json");
        std::fs::write(&path, json!([legacy]).to_string()).unwrap();
        assert!(HardwareExporter::calibrated_at(&program).is_err());

        std::fs::write(&path, json!([table("qsv", 2.0, 30)]).to_string()).unwrap();
        let exporter = HardwareExporter::calibrated_at(&program).unwrap();
        let hardware = &exporter.hardware;
        assert!(hardware.requires_hardware_api());
        assert!(hardware.requirement.check(true, false).is_err());
        assert!(!hardware.fallback_history() && !hardware.prefer_complete_history());
        assert!(!candidates(hardware.adapters.iter(), movie()).is_empty());
        let request = HardwareRequest { frames: 31, ..movie() };
        assert!(matches!(hardware.open(&request, None), Err(HardwareRefusal::Declined(reason)) if reason.contains("calibration")));
    }

    #[test]
    fn calibration_cannot_supply_commands_or_downgrade_chroma() {
        let table = json!({
            "api":"qsv", "generation":"driver-test", "quality":[{
                "key":"0123456789abcdef", "points":4, "worst_scene_bd_pct_yuv":[0,1,2], "worst_scene_bd_pct_vmaf":1,
                "median_speed_vs_patched_sw":1.6, "independent_decode_and_metadata_passed":true
            }]
        });
        let program = std::env::current_exe().unwrap();
        let parse = |value: serde_json::Value| providers(&program, &serde_json::to_vec(&value).unwrap(), AUTO, false);
        let adapters = parse(json!([table])).unwrap();
        assert_eq!((adapters[0].command)().get_program(), program.as_os_str());
        assert!(parse(json!([table, table])).is_none());
        // A missing render node must not let a foreign API into the Windows probe queue.
        for api in ["vaapi", "VideoToolbox", "MF", "D3D12VA"] {
            let mut foreign = table.clone();
            foreign["api"] = json!(api);
            let mixed = serde_json::to_vec(&json!([table, foreign])).unwrap();
            assert!(providers(&program, &mixed, WINDOWS_AUTO, false).is_none(), "{api}");
        }
        for key in ["0123456789ABCDEF", "+123456789abcdef"] {
            let mut invalid = table.clone();
            let mut extra = table["quality"][0].clone();
            extra["key"] = json!(key);
            invalid["quality"].as_array_mut().unwrap().push(extra);
            assert!(parse(json!([invalid])).is_none());
        }
        let mut legacy = table.clone();
        legacy["quality"][0].as_object_mut().unwrap().remove("worst_scene_bd_pct_vmaf");
        assert!(parse(json!([legacy])).is_none());
        let mut unsafe_path = table.clone();
        unsafe_path["program"] = json!("relative-helper");
        assert!(parse(json!([unsafe_path])).is_none());
        let mut loss = table;
        loss["quality"][0]["worst_scene_bd_pct_yuv"][1] = json!(3);
        assert!(parse(json!([loss])).is_none());
    }
}
