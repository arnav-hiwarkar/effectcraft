//! Rank windows using sparse spatial edges and temporal differences on all
//! three planes. This ranks probes only. Every full-frame score is still due.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use super::{Clip, Result};

pub(super) struct Window {
    activity: u64,
    pub start: usize,
    pub frames: usize,
    pub raw: PathBuf,
}

impl Clip {
    pub(super) fn windows(&self, root: &Path) -> Result<Vec<Window>> {
        let mut source = File::open(&self.reference)?;
        let mut windows = Vec::new();
        for shot in &self.shots {
            let frames = shot.len().min(12);
            let slack = shot.len() - frames;
            let mut best = (0, shot.start);
            let mut last = None;
            for step in 0..=4 {
                let start = shot.start + slack * step / 4;
                if last == Some(start) {
                    continue;
                }
                last = Some(start);
                let activity = self.activity(&mut source, start, frames)?;
                if activity > best.0 {
                    best = (activity, start);
                }
            }
            let start = best.1;
            let raw = root.join(format!("shot-{start}.yuv"));
            source.seek(SeekFrom::Start(start as u64 * self.frame_bytes() as u64))?;
            let size = (frames * self.frame_bytes()) as u64;
            if io::copy(&mut source.by_ref().take(size), &mut File::create(&raw)?)? != size {
                return Err("short reference window".into());
            }
            windows.push(Window { activity: best.0, start, frames, raw });
        }
        // Expensive or difficult shots may reject a recipe early. Restore
        // chronological order before reporting any complete prediction.
        windows.sort_by_key(|w| std::cmp::Reverse(w.activity));
        Ok(windows)
    }

    fn activity(&self, source: &mut File, start: usize, frames: usize) -> Result<u64> {
        let bytes = self.depth.div_ceil(8);
        let mut previous = Vec::new();
        let mut total = 0_u64;
        let mut row = vec![0; self.width * bytes];
        for index in start..start + frames {
            let mut offset = index as u64 * self.frame_bytes() as u64;
            let mut current = Vec::with_capacity(3 * 4 * self.width);
            for scale in [1, 2, 2] {
                let (width, height) = (self.width / scale, self.height / scale);
                for n in [1, 3, 5, 7] {
                    let y = height * n / 8;
                    source.seek(SeekFrom::Start(offset + (y * width * bytes) as u64))?;
                    let line = &mut row[..width * bytes];
                    source.read_exact(line)?;
                    let mut left: Option<u16> = None;
                    for code in line.chunks_exact(bytes) {
                        let value = if bytes == 1 { u16::from(code[0]) } else { u16::from_le_bytes([code[0], code[1]]) };
                        if let Some(x) = left {
                            total += u64::from(value.abs_diff(x));
                        }
                        if let Some(&x) = previous.get(current.len()) {
                            total += u64::from(value.abs_diff(x));
                        }
                        current.push(value);
                        left = Some(value);
                    }
                }
                offset += (width * height * bytes) as u64;
            }
            previous = current;
        }
        Ok(total)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::Clip;
    use effectcraft_export::shot::quality::Target;

    #[test]
    fn late_chroma_pulse_selects_a_contiguous_window_without_joining_shots() {
        let dir = tempfile::tempdir().unwrap();
        let reference = dir.path().join("reference.yuv");
        let clip = Clip {
            width: 16,
            height: 8,
            depth: 8,
            fps: 25,
            shots: vec![0..2, 2..26],
            reference,
            model: String::new(),
            stream: false,
            target: Target::new(95.0, 90.0).unwrap(),
        };
        let bytes = clip.frame_bytes();
        let mut raw = vec![128; bytes * 26];
        raw[25 * bytes + 128..].fill(220);
        fs::write(&clip.reference, &raw).unwrap();
        let windows = clip.windows(dir.path()).unwrap();
        let [active, flat] = windows.as_slice() else { panic!("expected both shots") };
        assert_eq!(active.start + active.frames, 26);
        assert!(active.start >= 2);
        assert_eq!(fs::read(&active.raw).unwrap(), raw[bytes * active.start..]);
        assert_eq!(fs::read(&flat.raw).unwrap(), raw[..2 * bytes]);
    }
}
