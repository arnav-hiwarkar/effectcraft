//! Video protocol v2. These types do no I/O. The host must bound the JSON
//! line before deserializing it and check the reply against the request.
use serde::{Deserialize, Serialize};

use super::{AdapterKey, Backend, DeviceCaps, Plan, Refusal};

pub const VIDEO_VERSION: u32 = 2;

/// The video section of hello. Its device list contains claims only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoHello {
    pub version: u32,
    pub app_min: String,
    pub devices: Vec<DeviceCaps>,
}

/// Namespace for per-plan probe results. A driver or helper change invalidates
/// earlier results. Crash blocking is scoped to just (adapter, driver).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeKey {
    pub backend: Backend,
    pub adapter: AdapterKey,
    pub driver: String,
    pub helper_version: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeRequest {
    pub version: u32,
    pub id: u64,
    pub key: ProbeKey,
    pub plan: Plan,
}

impl VideoHello {
    pub fn request(&self, id: u64, helper_version: &str, backend: Backend, plan: Plan) -> Result<ProbeRequest, Refusal> {
        if self.version != VIDEO_VERSION {
            return Err(Refusal::VersionMismatch);
        }
        let mut devices = self.devices.iter().filter(|d| d.backend == backend).peekable();
        if devices.peek().is_none() {
            return Err(Refusal::NoDevice);
        }
        let device = devices.find(|d| d.adapter == plan.adapter).ok_or(Refusal::AdapterMismatch)?;
        let key = ProbeKey { backend, adapter: device.adapter.clone(), driver: device.driver.clone(), helper_version: helper_version.into() };
        let request = ProbeRequest { version: VIDEO_VERSION, id, key, plan };
        request.check(device, helper_version)?;
        Ok(request)
    }
}

impl ProbeRequest {
    /// Recheck deserialized requests at the helper boundary.
    pub fn check(&self, device: &DeviceCaps, helper_version: &str) -> Result<(), Refusal> {
        if self.version != VIDEO_VERSION || self.key.helper_version != helper_version {
            return Err(Refusal::VersionMismatch);
        }
        if self.id == 0 || self.key.driver.is_empty() || helper_version.is_empty() {
            return Err(Refusal::InvalidMessage);
        }
        if self.key.backend != device.backend || self.key.driver != device.driver || self.key.adapter != device.adapter {
            return Err(Refusal::AdapterMismatch);
        }
        device.check(&self.plan)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActualSettings {
    /// Reconstructed from applied settings, including the selected adapter.
    pub plan: Plan,
    pub vendor_preset: String,
    pub vendor_rate: String,
    pub approximate: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Opened {
    pub actual: ActualSettings,
    pub codec_config: Vec<u8>,
    pub delay: u32,
    pub reorder: u32,
}

impl Opened {
    /// Structural checks only. The codec-specific configuration and samples
    /// still need parsing before the host may mux anything.
    pub fn check(&self, plan: &Plan) -> Result<(), Refusal> {
        if self.actual.plan != *plan || self.actual.approximate {
            return Err(Refusal::SettingsMismatch);
        }
        if self.codec_config.is_empty()
            || self.actual.vendor_preset.is_empty()
            || self.actual.vendor_rate.is_empty()
            || self.delay > 64
            || self.reorder > self.delay
        {
            return Err(Refusal::InvalidMessage);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeResponse {
    pub version: u32,
    pub id: u64,
    pub result: ProbeResult,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProbeResult {
    Accepted { key: ProbeKey, opened: Box<Opened> },
    Refused { reason: Refusal },
}

impl ProbeResponse {
    pub fn checked(self, request: &ProbeRequest) -> Result<Opened, Refusal> {
        if self.version != VIDEO_VERSION || request.version != VIDEO_VERSION {
            return Err(Refusal::VersionMismatch);
        }
        if self.id == 0 || self.id != request.id {
            return Err(Refusal::InvalidMessage);
        }
        match self.result {
            ProbeResult::Refused { reason } => Err(reason),
            ProbeResult::Accepted { key, opened } => {
                if key != request.key || key.adapter != request.plan.adapter {
                    return Err(Refusal::AdapterMismatch);
                }
                opened.check(&request.plan)?;
                Ok(*opened)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    Off,
    Auto,
    Required,
}

#[derive(Debug, PartialEq)]
pub enum Selection<T> {
    Encoder(T),
    Software(Refusal),
}

impl Policy {
    /// Wrap only probe, open and reservation. Once this returns the session,
    /// submit/poll/flush errors propagate directly and must abort publication.
    pub fn start<T>(self, open: impl FnOnce() -> Result<T, Refusal>) -> Result<Selection<T>, Refusal> {
        if self == Self::Off {
            return Ok(Selection::Software(Refusal::Disabled));
        }
        match open() {
            Ok(session) => Ok(Selection::Encoder(session)),
            Err(reason) if self == Self::Auto && reason != Refusal::Cancelled => Ok(Selection::Software(reason)),
            Err(reason) => Err(reason),
        }
    }
}
