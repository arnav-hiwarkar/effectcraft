//! Native session defaults. Only the bundled executable and its adjacent
//! evidence are eligible. Project and settings directories never supply code.
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use effectcraft_helper_host::video::client::InstalledCalibration;

use super::{Command, HELPER_ARG, HardwareExporter, VideoAdapter, VideoHelperEncoder, VideoProvider};

const LIMIT: u64 = 256 * 1024;

fn providers(program: &Path, bytes: &[u8]) -> Option<Vec<VideoAdapter>> {
    let tables: Vec<InstalledCalibration> = serde_json::from_slice(bytes).ok()?;
    if !(1..=5).contains(&tables.len()) {
        return None;
    }
    let mut adapters = Vec::new();
    for table in tables {
        let provider = VideoProvider::advertised(&table.api)?;
        if provider == VideoProvider::MediaFoundation || !table.qualified() || adapters.iter().any(|a: &VideoAdapter| a.provider == Some(provider)) {
            return None;
        }
        let node = table.render_node;
        if node.is_some() && !(cfg!(target_os = "linux") && matches!(provider, VideoProvider::Vaapi | VideoProvider::Qsv)) {
            return None;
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

fn load(program: &Path) -> Option<Vec<VideoAdapter>> {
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
    providers(program, &bytes)
}

pub(crate) fn installed() -> Option<HardwareExporter> {
    if std::env::var_os("EFFECTCRAFT_AUTO_HARDWARE").is_some_and(|value| value != "1") {
        return None;
    }
    let program = effectcraft_helper_host::video::find_video_helper()?;
    if !program.is_absolute() || !program.symlink_metadata().ok()?.is_file() {
        return None;
    }
    // Keep the absence of calibration visible to the exporter. An empty
    // fleet never participates in movie planning or suppresses software reuse.
    let mut hardware = VideoHelperEncoder::configured(load(&program).unwrap_or_default());
    hardware.automatic_history = true;
    hardware.start_timeout = std::time::Duration::from_secs(5);
    Some(HardwareExporter { files: Default::default(), hardware, automatic: true })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn calibration_cannot_supply_commands_or_downgrade_chroma() {
        let table = json!({
            "api":"qsv", "generation":"driver-test", "quality":[{
                "key":"0123456789abcdef", "points":4, "worst_scene_bd_pct_yuv":[0,1,2], "worst_scene_bd_pct_vmaf":1,
                "median_speed_vs_patched_sw":1.6, "independent_decode_and_metadata_passed":true
            }]
        });
        let program = std::env::current_exe().unwrap();
        let parse = |value: serde_json::Value| providers(&program, &serde_json::to_vec(&value).unwrap());
        let adapters = parse(json!([table])).unwrap();
        assert_eq!((adapters[0].command)().get_program(), program.as_os_str());
        assert!(parse(json!([table, table])).is_none());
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
