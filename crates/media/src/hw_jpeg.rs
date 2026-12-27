//! Experimental Linux nvJPEG worker. Only compressed bytes cross the process
//! boundary on input. The parent owns orientation and colour interpretation.
use std::io::{self, Cursor, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use image::{DynamicImage, ImageDecoder, ImageFormat, RgbImage};

use crate::convert::{AlphaOp, dynamic_to_image};
use effectcraft_raster::Image;

pub(crate) struct Session {
    path: PathBuf,
    worker: Mutex<Option<Worker>>,
    fast: bool,
}

impl Session {
    pub(crate) fn configured() -> Option<Self> {
        let path = PathBuf::from(std::env::var_os("EFFECTCRAFT_NVJPEG_WORKER")?);
        path.is_absolute().then(|| Self { path, worker: Mutex::default(), fast: std::env::var("EFFECTCRAFT_NVJPEG_MODE").as_deref() == Ok("fast") })
    }

    pub(crate) fn picture(&self, bytes: &[u8], op: AlphaOp) -> Option<Image> {
        let start = Instant::now();
        if bytes.len() > 64 << 20 || matches!(*self.worker.lock().ok()?, Some(Worker::Disabled)) {
            return None;
        }
        let mut header = image::codecs::jpeg::JpegDecoder::new(Cursor::new(bytes)).ok()?;
        let (w, h) = header.dimensions();
        let pixels = u64::from(w) * u64::from(h);
        if header.color_type() != image::ColorType::Rgb8 || !(1_000_000..=32 << 20).contains(&pixels) || pixels > crate::probe::MAX_STILL_PIXELS {
            return None;
        }
        let turn = header.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
        drop(header);
        let mut slot = self.worker.lock().ok()?;
        let cold = slot.is_none();
        let worker = slot.get_or_insert_with(|| match Worker::start(&self.path) {
            Ok(worker) => worker,
            Err(e) => {
                log::warn!("nvJPEG unavailable, using CPU: {e}");
                Worker::Disabled
            }
        });
        let rgb = match worker.request(bytes, w, h) {
            Ok(result) => result?,
            Err(e) => {
                log::warn!("nvJPEG worker failed, using CPU: {e}");
                *worker = Worker::Disabled;
                return None;
            }
        };
        drop(slot);
        let mut img = DynamicImage::ImageRgb8(rgb);
        img.apply_orientation(turn);
        let hw = dynamic_to_image(&img, op);
        if self.fast {
            return Some(hw);
        }
        let hw_ns = start.elapsed().as_nanos();
        drop(img);
        let start = Instant::now();
        let reference = crate::probe::load_oriented(bytes, Some(ImageFormat::Jpeg)).ok()?;
        let cpu = dynamic_to_image(&reference, op);
        let cpu_ns = start.elapsed().as_nanos();
        let same = hw.width == cpu.width && hw.height == cpu.height && hw.data == cpu.data;
        eprintln!("nvjpeg cold={cold} width={w} height={h} hw_ns={hw_ns} cpu_ns={cpu_ns} same={same}");
        Some(cpu)
    }
}

enum Worker {
    Disabled,
    Active(Child, UnixStream),
}

impl Worker {
    fn start(path: &Path) -> io::Result<Self> {
        let (socket, peer) = UnixStream::pair()?;
        let timeout = Some(Duration::from_secs(25));
        socket.set_read_timeout(timeout)?;
        socket.set_write_timeout(timeout)?;
        let child = Command::new(path).stdin(OwnedFd::from(peer.try_clone()?)).stdout(OwnedFd::from(peer)).spawn()?;
        Ok(Self::Active(child, socket))
    }

    fn request(&mut self, bytes: &[u8], w: u32, h: u32) -> io::Result<Option<RgbImage>> {
        let Self::Active(_, socket) = self else { return Ok(None) };
        let mut header = [0; 12];
        for (chunk, value) in header.chunks_exact_mut(4).zip([bytes.len() as u32, w, h]) {
            chunk.copy_from_slice(&value.to_le_bytes());
        }
        socket.write_all(&header)?;
        socket.write_all(bytes)?;
        let mut status = [0];
        socket.read_exact(&mut status)?;
        match status[0] {
            0 => Ok(None),
            1 => {
                let mut image = RgbImage::new(w, h);
                socket.read_exact(image.as_mut())?;
                Ok(Some(image))
            }
            _ => Err(io::Error::other("invalid nvJPEG response")),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Self::Active(child, _) = self {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use effectcraft_project::AlphaMode;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn unsupported_then_short_response_never_yields_partial_pixels() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("worker");
        std::fs::write(
            &path,
            r#"#!/bin/sh
dd bs=1 count=15 of=/dev/null 2>/dev/null
printf '\000'
dd bs=1 count=15 of=/dev/null 2>/dev/null
printf '\001ab'
"#,
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut worker = Worker::start(&path).unwrap();
        assert!(worker.request(b"abc", 1, 1).unwrap().is_none());
        assert!(worker.request(b"def", 1, 1).is_err());
    }

    #[test]
    fn verify_returns_cpu_pixels_even_when_worker_returns_wrong_colours() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("worker");
        let mut bytes = Vec::new();
        let img = RgbImage::from_pixel(1024, 1024, image::Rgb([240, 20, 10]));
        image::codecs::jpeg::JpegEncoder::new(&mut bytes).encode_image(&img).unwrap();
        std::fs::write(
            &path,
            format!("#!/bin/sh\ndd bs=1 count={} of=/dev/null 2>/dev/null\nprintf '\\001'\ndd if=/dev/zero bs=3072 count=1024 2>/dev/null\n", 12 + bytes.len()),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut session = Session { path, worker: Mutex::default(), fast: false };
        let op = AlphaOp::new(AlphaMode::Premultiplied, [0.; 3]);
        let result = session.picture(&bytes, op).unwrap();
        assert!(result.data[0][0] > result.data[0][1]);
        session.fast = true;
        assert!(session.picture(&bytes, op).is_none());
        assert!(matches!(session.worker.into_inner().unwrap(), Some(Worker::Disabled)));
    }
}
