//! Opt-in Linux native producer interface. No file names, handles or helper
//! choices come from the project. One imported surface per closed held shot.
use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use effectcraft_export::{ExportError, HardwareCodec, HardwarePacket, HardwareRequest};

use super::{Limits, POLL, annex_b_sample};

const MAX_OUTPUT: u64 = 64 << 20;

/// A single DRM_FORMAT_MOD_LINEAR object. Luma starts at zero. The UV
/// offset and both pitches are bytes. A producer must wait for the final
/// write fence and keep the allocation immutable until encode_held returns.
pub struct HeldSurface<'a> {
    pub object: BorrowedFd<'a>,
    pub y_pitch: u32,
    pub uv_pitch: u32,
    pub uv_offset: u32,
    pub format: Format,
    pub size: (u32, u32),
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Format {
    Nv12,
    P010Le,
}

/// The trusted installation and render node are explicit for each job.
pub struct Vaapi<'a> {
    pub program: &'a Path,
    pub sha256: [u8; 32],
    pub render_node: u8,
}

fn io_error(e: io::Error) -> ExportError {
    ExportError::Io(e.to_string())
}

fn validate(r: &HardwareRequest, s: &HeldSurface<'_>) -> Result<(), ExportError> {
    let unit = if s.format == Format::Nv12 { 1 } else { 2 };
    if r.codec != HardwareCodec::Hevc
        || r.quality.is_some()
        || !(1..=1_000_000).contains(&r.bitrate_kbps)
        || !(1..=240).contains(&r.frames)
        || r.frames > u64::from(r.keyint)
        || r.keyint > 100_000
        || !r.rate.iter().all(|v| (1..=1_000_000).contains(v))
        || [r.primaries, r.transfer, r.matrix] != [1; 3]
        || r.bit_depth != if unit == 1 { 8 } else { 10 }
        || s.size != (r.width, r.height)
        || ![r.width, r.height].into_iter().all(|v| (2..=8192).contains(&v) && v.is_multiple_of(2))
        || ![s.y_pitch, s.uv_pitch].into_iter().all(|v| (unit * r.width..=65536).contains(&v) && v.is_multiple_of(unit))
        || s.uv_offset < s.y_pitch * r.height
        || s.uv_offset > 1 << 30
        || !s.uv_offset.is_multiple_of(unit)
    {
        return Err(ExportError::Unsupported("expected one linear limited BT.709 NV12/P010 HEVC bitrate group".into()));
    }
    Ok(())
}

/// The peer counts advice attached to successfully submitted pictures.
/// Neither an applied quantizer nor a quality match is implied.
pub struct HeldGroup {
    pub config: Vec<u8>,
    pub packets: Vec<HardwarePacket>,
    pub advised: u32,
}

fn regions(r: &HardwareRequest, advice: &[Option<[u32; 4]>]) -> Result<Vec<String>, ExportError> {
    if !advice.is_empty() && advice.len() as u64 != r.frames {
        return Err(ExportError::Unsupported("expected a region decision per display picture".into()));
    }
    let mut args = Vec::with_capacity(4 * advice.len());
    for &rect in advice {
        if let Some([x, y, right, bottom]) = rect
            && (x >= right || right > r.width || y >= bottom || bottom > r.height)
        {
            return Err(ExportError::Unsupported("invalid VAAPI advice rectangle".into()));
        }
        args.extend(rect.unwrap_or_default().map(|v| v.to_string()));
    }
    Ok(args)
}

impl Vaapi<'_> {
    /// Returns hvcC and the complete locally timed group. No packet reaches
    /// the caller before a clean drain and the ordinary splice validator.
    /// Supply no advice or one optional half-open [left, top, right, bottom]
    /// region per display picture, requesting a small quality increase.
    pub fn encode_held(&self, r: &HardwareRequest, s: HeldSurface<'_>, advice: &[Option<[u32; 4]>], stop: &AtomicBool) -> Result<HeldGroup, ExportError> {
        validate(r, &s)?;
        let roi = regions(r, advice)?;
        if stop.load(Ordering::Relaxed) {
            return Err(ExportError::Cancelled);
        }
        if self.render_node < 128 || !self.program.is_absolute() {
            return Err(ExportError::Unsupported("expected an absolute peer path and a DRM render node".into()));
        }
        let mut exe = File::open(self.program).map_err(io_error)?;
        let meta = exe.metadata().map_err(io_error)?;
        if !meta.is_file() || meta.permissions().mode() & 0o6022 != 0 || exe.as_raw_fd() < 3 {
            return Err(ExportError::Unsupported("untrusted DMA-BUF peer".into()));
        }
        let pin = Limits { stop: Some(stop), by: None }.fingerprint(&mut exe);
        if stop.load(Ordering::Relaxed) {
            return Err(ExportError::Cancelled);
        }
        if pin.map_err(io_error)? != self.sha256 {
            return Err(ExportError::Unsupported("untrusted DMA-BUF peer".into()));
        }
        // Execute the open inode. Do not resolve the original path again.
        let mut out = tempfile::tempfile().map_err(io_error)?;
        let args = [
            u32::from(self.render_node),
            r.width,
            r.height,
            u32::from(r.bit_depth),
            s.y_pitch,
            s.uv_pitch,
            s.uv_offset,
            r.rate[0],
            r.rate[1],
            r.frames as u32,
            r.bitrate_kbps,
        ];
        let mut child = Command::new(format!("/proc/self/fd/{}", exe.as_raw_fd()))
            .env_clear()
            .arg("ECVA1")
            .args(args.map(|v| v.to_string()))
            .args(roi)
            .stdin(Stdio::from(s.object.try_clone_to_owned().map_err(io_error)?))
            .stdout(out.try_clone().map_err(io_error)?)
            .stderr(Stdio::null())
            .spawn()
            .map_err(io_error)?;
        let start = Instant::now();
        loop {
            let error = match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(Some(status)) => return Err(ExportError::Encode(format!("VAAPI direct import or encode refused ({status})"))),
                Err(e) => io_error(e),
                Ok(None) if stop.load(Ordering::Relaxed) => ExportError::Cancelled,
                Ok(None) if start.elapsed() >= Duration::from_secs(30) => ExportError::Encode("VAAPI held group timed out".into()),
                Ok(None) => {
                    std::thread::sleep(POLL);
                    continue;
                }
            };
            let _ = child.kill();
            child.wait().map_err(io_error)?;
            return Err(error);
        }
        let size = out.metadata().map_err(io_error)?.len();
        out.rewind().map_err(io_error)?;
        receive(r, out, size, advice.iter().flatten().count() as u32, stop)
    }
}

fn receive(r: &HardwareRequest, mut out: impl Read, mut remaining: u64, advised: u32, stop: &AtomicBool) -> Result<HeldGroup, ExportError> {
    let invalid = || ExportError::Encode("invalid VAAPI held group framing".into());
    if remaining > MAX_OUTPUT {
        return Err(invalid());
    }
    let mut sets = Default::default();
    let mut packets = Vec::with_capacity(r.frames as usize);
    for i in 0..r.frames {
        if stop.load(Ordering::Relaxed) {
            return Err(ExportError::Cancelled);
        }
        let mut header = [0; 4];
        out.read_exact(&mut header).map_err(io_error)?;
        let length = u32::from_le_bytes(header);
        if !(1..=16 << 20).contains(&length) {
            return Err(invalid());
        }
        remaining = remaining.checked_sub(4 + u64::from(length)).ok_or_else(invalid)?;
        let mut bytes = vec![0; length as usize];
        out.read_exact(&mut bytes).map_err(io_error)?;
        let (data, key) = annex_b_sample(&mut sets, &bytes).map_err(ExportError::Encode)?;
        let pts = (i * u64::from(r.rate[1])) as i64;
        packets.push(HardwarePacket { data, key, pts, dts: pts });
    }
    let mut receipt = [0; 4];
    out.read_exact(&mut receipt).map_err(io_error)?;
    if remaining != 4 || u32::from_le_bytes(receipt) != advised {
        return Err(invalid());
    }
    let [vps, sps, pps] = sets;
    let config = r.hevc_configuration(&vps, &sps, &pps).map_err(ExportError::Encode)?;
    r.closed_shot_entry(&config, &packets).map_err(ExportError::Encode)?;
    Ok(HeldGroup { config, packets, advised })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    fn request() -> HardwareRequest {
        HardwareRequest {
            codec: HardwareCodec::Hevc,
            width: 64,
            height: 64,
            bit_depth: 8,
            quality: None,
            frames: 2,
            rate: [30000, 1001],
            bitrate_kbps: 1000,
            keyint: 3,
            primaries: 1,
            transfer: 1,
            matrix: 1,
        }
    }

    #[test]
    fn reject_overlapping_chroma_and_mismatched_precision_before_launch() {
        let f = tempfile::tempfile().unwrap();
        let r = request();
        let mut s = HeldSurface { object: f.as_fd(), y_pitch: 72, uv_pitch: 72, uv_offset: 72 * 64, format: Format::Nv12, size: (64, 64) };
        assert!(validate(&r, &s).is_ok());
        s.uv_offset -= 1;
        assert!(validate(&r, &s).is_err());
        s.uv_offset += 1;
        assert!(validate(&HardwareRequest { bit_depth: 10, ..r }, &s).is_err());
    }

    #[test]
    fn identical_pixels_do_not_repeat_the_previous_regions() {
        let r = request();
        let rect = Some([0, 1, 64, 8]);
        assert!(regions(&r, &[rect]).is_err());
        assert!(regions(&r, &[None, Some([0, 0, 65, 8])]).is_err());
        let args = regions(&r, &[rect, None]).unwrap();
        assert_ne!(args[..4], args[4..]);
        assert!(args[4..].iter().all(|arg| arg == "0"));
    }

    #[test]
    fn incomplete_or_unbounded_groups_cannot_escape() {
        let r = request();
        let stop = AtomicBool::new(false);
        for length in [0u32, 4, u32::MAX] {
            let bytes = length.to_le_bytes();
            assert!(receive(&r, bytes.as_slice(), 4, 0, &stop).is_err());
        }
    }
}
