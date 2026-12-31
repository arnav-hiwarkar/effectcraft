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

mod policy;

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
        let (identified, physical) = if needs_render_node(&device.api) {
            let identity = self.render_node.as_deref().and_then(drm::identity);
            identity.as_ref().map(|id| id.calibration).hash(&mut key);
            (identity.is_some(), identity.map(|id| id.physical))
        } else {
            (true, None)
        };
        #[cfg(not(target_os = "linux"))]
        let (identified, physical) = (true, None);
        let device_key = key.finish();
        let block_id = format!("{BLOCK_ID}-device-{device_key:016x}");
        let policy = std::env::var_os("EFFECTCRAFT_HW_PROBE_POLICY");
        if blocklist::video_blocked(&block_id) {
            if policy.is_some() {
                policy::receipt(device_key, None, "device_blocked", None);
            }
            return Err(VideoError::DeviceBlocked);
        }
        // Include advertised capabilities and the entire wire plan, including
        // layout, colour and optional controls. Only the job number is transient.
        self.settings.hash(&mut key);
        serde_json::to_vec(&(device, open)).map_err(|e| VideoError::Request(e.to_string()))?.hash(&mut key);
        let plan_key = key.finish();
        let ticket = || probe_ticket(&device.api, physical, plan_key, budget);
        let plan = match policy {
            None => ticket(),
            Some(value) => policy::check(&value, device_key, plan_key, ticket),
        }?;
        Ok(Probe { block_id, plan, physical, settings: identified.then_some(key.finish()) })
    }
}

fn needs_render_node(api: &str) -> bool {
    api.eq_ignore_ascii_case("qsv") || api.eq_ignore_ascii_case("vaapi")
}

fn probe_ticket(api: &str, physical: Option<u64>, plan: u64, budget: Duration) -> Result<Option<blocklist::ProbeTicket>, VideoError> {
    // An API-only hello can describe a different GPU on the next launch.
    // Without a resolved node, neither consult nor populate the negative cache.
    if needs_render_node(api) && physical.is_none() {
        return Ok(None);
    }
    blocklist::begin_probe(plan, budget).map(Some).map_err(|failure| match failure {
        blocklist::ProbeFailure::Unsupported => VideoError::CachedUnsupported,
        blocklist::ProbeFailure::TimedOut(_) => VideoError::CachedTimeout,
    })
}

pub(super) struct Probe {
    pub block_id: String,
    pub plan: Option<blocklist::ProbeTicket>,
    pub physical: Option<u64>,
    settings: Option<u64>,
}

impl Probe {
    pub fn pair_key(&self, frames: u64, installed: Option<&str>) -> Option<u64> {
        // Device strings alone may only identify an API. Also pin an
        // operator-maintained generation for the machine and driver stack.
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
        let generation = configured.as_deref().or(installed)?;
        if generation.trim().is_empty() || frames == 0 {
            return None;
        }
        let mut key = DefaultHasher::new();
        (generation, self.settings?, frames).hash(&mut key);
        Some(key.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negative_probes_require_a_resolved_device_for_qsv_and_vaapi() {
        let ticket = |api, physical| probe_ticket(api, physical, 42, Duration::from_secs(2)).unwrap();
        for api in ["qsv", "VAAPI", "QSV", "vaapi"] {
            assert!(ticket(api, None).is_none());
            assert!(ticket(api, Some(1)).is_some());
        }
        assert!(ticket("nvenc", None).is_some());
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
