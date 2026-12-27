//! A helper can front several drivers. Before hello only the installation is
//! known. Once a device is selected, its crashes must not disable its siblings.
use std::ffi::OsString;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::{BLOCK_ID, Device, EncodeOpen, VideoError};
use crate::blocklist;

// The bridge reports API names, not independent physical engines. Until
// a simultaneous throughput trial proves headroom, admit one probe or
// movie at a time, including across APIs. Never wait on a nested export.
static BRIDGE_BUSY: AtomicBool = AtomicBool::new(false);

pub(super) struct BridgePermit(());

impl BridgePermit {
    pub(super) fn acquire() -> Result<Arc<Self>, VideoError> {
        BRIDGE_BUSY
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map(|_| Arc::new(Self(())))
            .map_err(|_| VideoError::EngineBusy)
    }
}

impl Drop for BridgePermit {
    fn drop(&mut self) {
        BRIDGE_BUSY.store(false, Ordering::Release);
    }
}

pub(super) fn setting(cmd: &Command, name: &str) -> Option<OsString> {
    match cmd.get_envs().find(|(key, _)| *key == name) {
        Some((_, value)) => value.map(OsString::from),
        None => std::env::var_os(name),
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
        Ok(Self { installation, settings: key.finish() })
    }

    pub fn launch_id(&self) -> &str {
        &self.installation
    }

    pub fn check(&self, version: &str, device: &Device, open: &EncodeOpen, budget: Duration) -> Result<Probe, VideoError> {
        let mut key = DefaultHasher::new();
        (&self.installation, version, &device.api, &device.id, &device.driver).hash(&mut key);
        let block_id = format!("{BLOCK_ID}-device-{:016x}", key.finish());
        if blocklist::video_blocked(&block_id) {
            return Err(VideoError::DeviceBlocked);
        }
        // Include advertised capabilities and the entire wire plan, including
        // layout, colour and optional controls. Only the job number is transient.
        self.settings.hash(&mut key);
        serde_json::to_vec(&(device, open)).map_err(|e| VideoError::Request(e.to_string()))?.hash(&mut key);
        let plan = blocklist::begin_probe(key.finish(), budget).map_err(|failure| match failure {
            blocklist::ProbeFailure::Unsupported => VideoError::CachedUnsupported,
            blocklist::ProbeFailure::TimedOut(_) => VideoError::CachedTimeout,
        })?;
        Ok(Probe { block_id, plan })
    }
}

pub(super) struct Probe {
    pub block_id: String,
    pub plan: blocklist::ProbeTicket,
}
