//! Installation metadata and packaging requirements. Validation checks
//! structure only. It does not sign a binary or authenticate its contents.
use crate::{Backend, Refusal};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelperManifest {
    pub name: String,
    pub version: String,
    pub protocol_version: u32,
    pub app_min: String,
    pub backends: Vec<Backend>,
    pub binary: String,
    pub sha256: Option<String>,
}

impl HelperManifest {
    /// Accept one filename under the install directory. Reject drive
    /// prefixes and alternate streams as well as directory traversal.
    pub fn validate(&self) -> Result<(), Refusal> {
        if !(1..=2).contains(&self.protocol_version) {
            return Err(Refusal::VersionMismatch);
        }
        if self.name.trim().is_empty()
            || self.binary.trim().is_empty()
            || self.binary.trim() == "."
            || self.binary.contains("..")
            || self.binary.contains(['/', '\\', ':', '\0'])
            || self.backends.is_empty()
            || self.sha256.as_ref().is_some_and(|s| s.len() != 64 || !s.bytes().all(|c| c.is_ascii_hexdigit()))
        {
            return Err(Refusal::InvalidMessage);
        }
        let mut seen = std::collections::HashSet::new();
        if !self.backends.iter().all(|backend| seen.insert(backend)) {
            return Err(Refusal::InvalidMessage);
        }
        Ok(())
    }
}

/// Resolve only under the app bundle or installation root, never via PATH.
pub fn install_relative_path(os: &str) -> Option<&'static str> {
    match os {
        "macos" => Some("Contents/Helpers/effectcraft-helper-video"),
        "windows" => Some("helpers/effectcraft-helper-video.exe"),
        "linux" => Some("helpers/effectcraft-helper-video"),
        _ => None,
    }
}

/// Release work still to do. These notes convey no signing status.
pub const SIGNING_NOTES: &[&str] = &[
    "macOS requires inside-out signing, hardened runtime and notarization. Check sandbox-inherit entitlements.",
    "Windows requires per-binary signing and SmartScreen review.",
    "Linux needs /dev/dri access, including Flatpak device permissions.",
    "Contain vendor licences with a hand-written ABI and runtime loading. Do not redistribute SDK headers.",
    "The helper ownership decision remains open.",
];
