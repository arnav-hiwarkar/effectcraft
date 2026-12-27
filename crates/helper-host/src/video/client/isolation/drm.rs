//! A DRM minor can move to another adapter. Bind cached results to the
//! device behind the node, without putting machine details in receipts.
use std::ffi::OsStr;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;

pub(super) fn identity(node: &OsStr) -> Option<u64> {
    let suffix = node.to_str()?.strip_prefix("/dev/dri/renderD")?;
    if suffix.len() != 3 || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let meta = fs::symlink_metadata(node).ok()?;
    if !meta.file_type().is_char_device() {
        return None;
    }
    let sys = Path::new("/sys/class/drm").join(format!("renderD{suffix}"));
    fingerprint(&sys, meta.rdev(), &fs::read_to_string("/proc/sys/kernel/osrelease").ok()?)
}

fn fingerprint(sys: &Path, device_number: u64, release: &str) -> Option<u64> {
    let dev = fs::read_to_string(sys.join("dev")).ok()?;
    let (major, minor) = dev.trim().split_once(':')?;
    if rustix::fs::makedev(major.parse().ok()?, minor.parse().ok()?) != device_number || release.trim().is_empty() {
        return None;
    }
    let pci = sys.join("device").canonicalize().ok()?;
    let driver = pci.join("driver").canonicalize().ok()?;
    let mut key = DefaultHasher::new();
    (device_number, &pci, driver, release.trim()).hash(&mut key);
    for attribute in ["vendor", "device", "subsystem_vendor", "subsystem_device", "revision"] {
        let value = fs::read_to_string(pci.join(attribute)).ok()?;
        let id = u16::from_str_radix(value.trim().strip_prefix("0x")?, 16).ok()?;
        id.hash(&mut key);
    }
    Some(key.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn the_same_render_node_cannot_reuse_another_adapters_calibration() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("effectcraft-drm-{}", std::process::id()));
        fs::create_dir(&root)?;
        let sys = root.join("renderD128");
        fs::create_dir(&sys)?;
        fs::write(sys.join("dev"), "226:128\n")?;
        for slot in ["slot0", "slot1"] {
            let pci = root.join(slot);
            fs::create_dir_all(pci.join("driver"))?;
            for field in ["vendor", "device", "subsystem_vendor", "subsystem_device", "revision"] {
                fs::write(pci.join(field), "0x1234\n")?;
            }
        }
        let link = sys.join("device");
        symlink(root.join("slot0"), &link)?;
        let number = rustix::fs::makedev(226, 128);
        let first = fingerprint(&sys, number, "kernel-a").unwrap();
        assert!(fingerprint(&sys, rustix::fs::makedev(226, 129), "kernel-a").is_none());
        assert_ne!(first, fingerprint(&sys, number, "kernel-b").unwrap());
        fs::remove_file(&link)?;
        symlink(root.join("slot1"), &link)?;
        assert_ne!(first, fingerprint(&sys, number, "kernel-a").unwrap());
        fs::remove_file(link.join("revision"))?;
        assert!(fingerprint(&sys, number, "kernel-a").is_none());
        fs::remove_dir_all(root)
    }
}
