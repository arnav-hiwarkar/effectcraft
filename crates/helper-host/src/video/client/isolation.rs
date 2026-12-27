//! A helper can front several drivers. Before hello only the installation is
//! known. Once a device is selected, its crashes must not disable its siblings.
use std::ffi::OsString;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::{BLOCK_ID, Device, EncodeOpen, VideoError};
use crate::blocklist;

#[cfg(target_os = "linux")]
mod drm;

pub(super) fn setting(cmd: &Command, name: &str) -> Option<OsString> {
    match cmd.get_envs().find(|(key, _)| *key == name) {
        Some((_, value)) => value.map(OsString::from),
        None => std::env::var_os(name),
    }
}

// Bind reordering to the child launch. The explicit B1 trials imply one
// reordered picture even when the operator leaves the environment unset.
pub(super) fn bridge_reorder(cmd: &Command) -> Option<u32> {
    let b1 = cmd.get_args().any(|arg| arg == "--mf-b1" || arg.to_str().is_some_and(|s| s.starts_with("--encode-mode=b1-")));
    match setting(cmd, "EFFECTCRAFT_HW_BFRAMES").as_deref() {
        None => Some(u32::from(b1)),
        Some(n) if n == "0" && !b1 => Some(0),
        Some(n) if n == "1" => Some(1),
        _ => None,
    }
}

// This is a cache generation, never a trust check. Do not retain local paths.
fn executable(path: &Path, key: &mut DefaultHasher) {
    path.canonicalize().as_deref().unwrap_or(path).hash(key);
    if let Ok(meta) = path.metadata() {
        meta.len().hash(key);
        meta.modified().ok().hash(key);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()).hash(key);
        }
    }
}

/// This exact request, then the same request at any bitrate. Zero is never a
/// measured bitrate, so a quality request cannot fall inside a tested range.
fn request_keys(mut key: DefaultHasher, device: &Device, open: &EncodeOpen) -> Result<(u64, u64), VideoError> {
    let plan = |open: &EncodeOpen| serde_json::to_vec(&(device, open)).map_err(|e| VideoError::Request(e.to_string()));
    let mut range = key.clone();
    ("bitrate range", plan(&EncodeOpen { bitrate_kbps: 0, ..open.clone() })?).hash(&mut range);
    plan(open)?.hash(&mut key);
    Ok((key.finish(), range.finish()))
}

pub(super) struct Adapter {
    installation: String,
    #[cfg(target_os = "linux")]
    render_node: Option<OsString>,
    settings: u64,
}

impl Adapter {
    pub fn new(cmd: &Command) -> Result<Self, VideoError> {
        let path = Path::new(cmd.get_program());
        if !path.is_absolute() {
            return Err(VideoError::Request("a video adapter needs an absolute executable path".into()));
        }
        let mut key = DefaultHasher::new();
        executable(path, &mut key);
        if let Some(program) = setting(cmd, "EFFECTCRAFT_HW_FFMPEG").filter(|p| Path::new(p).is_absolute()) {
            executable(Path::new(&program), &mut key);
        }
        for name in ["EFFECTCRAFT_HW_PROVIDER", "EFFECTCRAFT_HW_RENDER_NODE", "EFFECTCRAFT_HW_DRIVER_REVISION"] {
            setting(cmd, name).hash(&mut key);
        }
        let installation = format!("{BLOCK_ID}-{:016x}", key.finish());
        // A trial or VT rate point changes the probe, not the physical device.
        for arg in cmd.get_args() {
            arg.hash(&mut key);
        }
        for name in ["EFFECTCRAFT_HW_RATE", "EFFECTCRAFT_HW_BFRAMES", "EFFECTCRAFT_NVENC_TRIAL", "EFFECTCRAFT_VAAPI_ASYNC", "EFFECTCRAFT_VT_ASYNC_DEPTH"] {
            setting(cmd, name).hash(&mut key);
        }
        Ok(Self {
            installation,
            #[cfg(target_os = "linux")]
            render_node: setting(cmd, "EFFECTCRAFT_HW_RENDER_NODE"),
            settings: key.finish(),
        })
    }

    pub fn launch_id(&self) -> &str {
        &self.installation
    }

    pub fn check(&self, version: &str, device: &Device, open: &EncodeOpen, budget: Duration) -> Result<Probe, VideoError> {
        let mut key = DefaultHasher::new();
        (&self.installation, version, &device.api, &device.id, &device.driver).hash(&mut key);
        // A generic bridge hello can identify only the API. Manual probes
        // still work without sysfs, but cannot qualify automatic selection.
        #[cfg(target_os = "linux")]
        let identified = if device.api.eq_ignore_ascii_case("qsv") || device.api.eq_ignore_ascii_case("vaapi") {
            let identity = self.render_node.as_deref().and_then(drm::identity);
            identity.hash(&mut key);
            identity.is_some()
        } else {
            true
        };
        #[cfg(not(target_os = "linux"))]
        let identified = true;
        let block_id = format!("{BLOCK_ID}-device-{:016x}", key.finish());
        if blocklist::video_blocked(&block_id) {
            return Err(VideoError::DeviceBlocked);
        }
        // Include advertised capabilities and the entire wire plan, including
        // layout, colour and optional controls. Only the job number is transient.
        self.settings.hash(&mut key);
        let (exact, range) = request_keys(key, device, open)?;
        let plan = blocklist::begin_probe(exact, budget).map_err(|failure| match failure {
            blocklist::ProbeFailure::Unsupported => VideoError::CachedUnsupported,
            blocklist::ProbeFailure::TimedOut(_) => VideoError::CachedTimeout,
        })?;
        Ok(Probe { block_id, plan, settings: identified.then_some(exact), range: identified.then_some(range) })
    }
}

pub(super) struct Probe {
    pub block_id: String,
    pub plan: blocklist::ProbeTicket,
    settings: Option<u64>,
    range: Option<u64>,
}

impl Probe {
    // Device strings alone may only identify an API. Also pin an
    // operator-maintained generation for the machine and driver stack.
    fn generation(installed: Option<&str>) -> Option<String> {
        let configured = match std::env::var("EFFECTCRAFT_HW_PAIR_GENERATION") {
            Ok(value) => Some(value),
            Err(std::env::VarError::NotPresent) => None,
            Err(std::env::VarError::NotUnicode(_)) => return None,
        };
        if let (Some(current), Some(expected)) = (configured.as_deref(), installed)
            && current != expected
        {
            return None;
        }
        configured.or_else(|| installed.map(String::from)).filter(|s| !s.trim().is_empty())
    }

    /// One exact request and length, for the paired throughput trial.
    pub fn pair_key(&self, frames: u64, installed: Option<&str>) -> Option<u64> {
        let generation = Self::generation(installed).filter(|_| frames != 0)?;
        let mut key = DefaultHasher::new();
        (generation, self.settings?, frames).hash(&mut key);
        Some(key.finish())
    }

    /// The same device and settings at any bitrate or length. The installed
    /// table must bound both.
    pub fn range_key(&self, installed: Option<&str>) -> Option<u64> {
        let mut key = DefaultHasher::new();
        (Self::generation(installed)?, self.range?).hash(&mut key);
        Some(key.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn a_range_key_ignores_the_bitrate_and_nothing_else() {
        let device = json!({"id":"0", "name":"gpu", "api":"qsv", "driver":"1"});
        let open = json!({
            "job":0, "device":"0", "codec":"hevc", "width":1920, "height":1080, "rate":[30, 1], "bitrate_kbps":8000,
            "profile":"main", "keyint":60, "slots":[], "colour":{"primaries":1, "transfer":1, "matrix":1, "range":"limited"}
        });
        let keys = |device: &Value, open: &Value| {
            let (device, open) = (serde_json::from_value(device.clone()).unwrap(), serde_json::from_value(open.clone()).unwrap());
            request_keys(DefaultHasher::new(), &device, &open).unwrap()
        };
        let base = keys(&device, &open);
        let mut rate = open.clone();
        rate["bitrate_kbps"] = json!(9000);
        assert_ne!(keys(&device, &rate).0, base.0);
        assert_eq!(keys(&device, &rate).1, base.1);
        for (field, value) in [
            ("codec", json!("h264")),
            ("width", json!(1280)),
            ("height", json!(720)),
            ("rate", json!([60, 1])),
            ("profile", json!("main10")),
            ("bit_depth", json!(10)),
            ("keyint", json!(30)),
            ("hevc_cqp", json!(24)),
            ("vt_quality_permille", json!(800)),
        ] {
            let mut changed = open.clone();
            changed[field] = value;
            assert_ne!(keys(&device, &changed).1, base.1, "{field}");
        }
        for field in ["id", "api", "driver"] {
            let mut changed = device.clone();
            changed[field] = json!("other");
            assert_ne!(keys(&changed, &open).1, base.1, "{field}");
        }
    }

    #[test]
    fn explicit_b_trials_cannot_be_downgraded_by_the_environment() {
        let mut cmd = Command::new("bridge");
        cmd.env_remove("EFFECTCRAFT_HW_BFRAMES");
        assert_eq!(bridge_reorder(&cmd), Some(0));
        cmd.env("EFFECTCRAFT_HW_BFRAMES", "1");
        assert_eq!(bridge_reorder(&cmd), Some(1));
        for flag in ["--mf-b1", "--encode-mode=b1-lp7-vbr", "--encode-mode=b1-speed-vbr"] {
            let mut trial = Command::new("bridge");
            trial.arg(flag).env_remove("EFFECTCRAFT_HW_BFRAMES");
            assert_eq!(bridge_reorder(&trial), Some(1));
            trial.env("EFFECTCRAFT_HW_BFRAMES", "0");
            assert!(bridge_reorder(&trial).is_none());
        }
    }
}
