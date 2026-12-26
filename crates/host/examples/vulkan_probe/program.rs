//! Explicitly pinned helper, no PATH search or arbitrary encoder arguments.
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use effectcraft_software::{Install, pinned_ffmpeg};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::codec::{Clip, Codec};

pub struct Program {
    file: File,
    pub digest: String,
    pub device: u32,
}

impl Program {
    pub fn load() -> Result<Self> {
        let path = PathBuf::from(std::env::var_os("EFFECTCRAFT_HW_FFMPEG").ok_or("no helper configured")?);
        let digest = std::env::var("EFFECTCRAFT_HW_FFMPEG_SHA256").map_err(|_| "missing helper pin")?;
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("expected 64 hexadecimal SHA-256 digits".into());
        }
        let mut pin = [0; 32];
        for (byte, digits) in pin.iter_mut().zip(digest.as_bytes().as_chunks::<2>().0) {
            *byte = u8::from_str_radix(std::str::from_utf8(digits)?, 16)?;
        }
        let device = match std::env::var_os("EFFECTCRAFT_VULKAN_DEVICE") {
            Some(n) => n.to_str().ok_or("invalid device index")?.parse()?,
            None => 0,
        };
        let install = Install { executable: &path, expected_sha256: pin };
        let file = pinned_ffmpeg(&install, |file| {
            let mut sha = Sha256::new();
            io::copy(file, &mut sha)?;
            Ok(sha.finalize().into())
        })?;
        Ok(Self { file, digest, device })
    }

    fn command(&self, dir: &Path) -> Command {
        let mut cmd = Command::new(format!("/proc/self/fd/{}", self.file.as_raw_fd()));
        cmd.env_clear().env("LC_ALL", "C").current_dir(dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        cmd.args(["-nostdin", "-hide_banner", "-v", "error"]);
        cmd
    }

    pub fn inventory(&self, dir: &Path) -> Result<String> {
        let path = dir.join("encoders.txt");
        let mut cmd = self.command(dir);
        cmd.arg("-encoders").stdout(File::create_new(&path)?);
        execute(&mut cmd, &path, 1 << 20, 10)?;
        let mut text = String::new();
        File::open(path)?.take(1 << 20).read_to_string(&mut text)?;
        Ok(text)
    }

    pub fn encode(&self, dir: &Path, clip: &Clip, frames: usize, name: &str) -> Result<()> {
        let mut cmd = self.command(dir);
        cmd.args(["-xerror", "-n", "-noauto_conversion_filters", "-init_hw_device", &format!("vulkan=vk:{}", self.device), "-filter_hw_device", "vk"]);
        cmd.args(["-f", "rawvideo", "-pixel_format", "yuv422p10le", "-video_size", &format!("{}x{}", clip.width, clip.height)]);
        cmd.args(["-framerate", "25", "-i", "input.yuv", "-map", "0:v:0", "-frames:v", &frames.to_string(), "-an"]);
        cmd.args(["-vf", "hwupload,format=vulkan", "-c:v", clip.codec.encoder(), "-color_range", "tv", "-colorspace", "bt709"]);
        cmd.args(["-color_primaries", "bt709", "-color_trc", "bt709"]);
        match clip.codec {
            Codec::ProRes => cmd.args(["-profile:v", "2", "-use_editlist", "0", "-f", "mov"]),
            Codec::Ffv1 => cmd.args(["-level:v", "3", "-g", "1", "-coder", "1", "-slicecrc", "1", "-f", "matroska"]),
        };
        let limit = clip.output_limit(frames);
        cmd.args(["-fs", &limit.to_string(), name]);
        execute(&mut cmd, &dir.join(name), limit, 120)
    }
}

// Regular files avoid unbounded pipe buffers and blocked reader threads. Kill
// and reap on timeout and on wait errors before the staging directory drops.
fn execute(cmd: &mut Command, output: &Path, limit: u64, seconds: u64) -> Result<()> {
    let mut child = cmd.spawn()?;
    let start = Instant::now();
    let failure = loop {
        if start.elapsed() >= Duration::from_secs(seconds) {
            break "helper deadline exceeded";
        }
        if output.metadata().is_ok_and(|m| m.len() > limit) {
            break "helper output exceeded the trial bound";
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let meta = output.symlink_metadata()?;
                if !meta.is_file() || meta.len() == 0 || meta.len() > limit {
                    return Err("invalid helper output".into());
                }
                return Ok(());
            }
            Ok(Some(status)) => return Err(format!("helper exited with {status}").into()),
            Err(_) => break "helper wait failed",
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    let _ = child.kill();
    let _ = child.wait();
    Err(failure.into())
}

pub fn listed(text: &str, encoder: &str) -> bool {
    text.lines().any(|line| {
        let mut fields = line.split_ascii_whitespace();
        fields.next().is_some_and(|flags| flags.len() == 6 && flags.starts_with('V')) && fields.next() == Some(encoder)
    })
}

#[test]
fn exact_video_encoder_required() {
    let list = " V....D ffv1_vulkan example\n A..... prores_vulkan audio\n V..... prores_vulkan_old alias\n V..... av1_vulkan prores_vulkan";
    assert!(listed(list, "ffv1_vulkan"));
    assert!(listed(list, "av1_vulkan"));
    assert!(!listed(list, "prores_vulkan"));
}
