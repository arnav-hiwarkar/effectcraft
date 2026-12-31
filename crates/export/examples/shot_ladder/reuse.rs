//! Exact, run-local reuse of independently measured shot candidates.
//! Format, base QP and encoder options are fixed for the entire sweep.
use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Instant;

use effectcraft_export::jnd::Class;
use effectcraft_export::shot::ladder::Segment;
use tempfile::{NamedTempFile, TempPath};

use super::Result;

struct Entry {
    owner: usize,
    protected: bool,
    bytes: u64,
    sample: [u8; 192],
    raw: TempPath,
}

#[derive(Default)]
struct Cache {
    recent: VecDeque<Entry>,
    retained: u64,
    peak: u64,
    compared: u64,
}

// Cheap rejection only. A match must survive a complete byte comparison,
// including chroma, low bits of 10-bit samples and every intervening frame.
fn sample(raw: &Path, bytes: u64) -> io::Result<[u8; 192]> {
    let mut file = File::open(raw)?;
    let mut key = [0; 192];
    let last = bytes.checked_sub(64).ok_or(io::ErrorKind::UnexpectedEof)?;
    for (offset, block) in [0, last / 2, last].into_iter().zip(key.as_chunks_mut::<64>().0.iter_mut()) {
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(block)?;
    }
    Ok(key)
}

fn identical(left: &Path, right: &Path, mut bytes: u64, compared: &mut u64) -> io::Result<bool> {
    let mut left = File::open(left)?;
    let mut right = File::open(right)?;
    if left.metadata()?.len() != bytes || right.metadata()?.len() != bytes {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let mut a = vec![0; 65536];
    let mut b = vec![0; 65536];
    while bytes > 0 {
        let n = bytes.min(a.len() as u64) as usize;
        left.read_exact(&mut a[..n])?;
        right.read_exact(&mut b[..n])?;
        *compared += n as u64;
        if a[..n] != b[..n] {
            return Ok(false);
        }
        bytes -= n as u64;
    }
    Ok(true)
}

impl Cache {
    fn lookup(&mut self, raw: &Path, bytes: u64, protected: bool, key: &[u8; 192]) -> io::Result<Option<usize>> {
        // Bound the cost of near-identical sequences, e.g. a moving cursor
        // outside all sample windows. A missed repeat just runs the trials.
        let matches = self.recent.iter().enumerate().filter(|(_, e)| e.bytes == bytes && e.protected == protected && e.sample == *key);
        let mut hit = None;
        for (index, entry) in matches.take(2) {
            if identical(raw, &entry.raw, bytes, &mut self.compared)? {
                hit = Some(index);
                break;
            }
        }
        let Some(entry) = hit.and_then(|index| self.recent.remove(index)) else {
            return Ok(None);
        };
        let owner = entry.owner;
        self.recent.push_front(entry);
        Ok(Some(owner))
    }

    fn retain(&mut self, entry: Entry, budget: u64) -> io::Result<()> {
        while self.recent.len() >= 32 || self.retained + entry.bytes > budget {
            let old = self.recent.pop_back().ok_or(io::ErrorKind::InvalidInput)?;
            self.retained -= old.bytes;
            old.raw.close()?;
        }
        self.retained += entry.bytes;
        self.peak = self.peak.max(self.retained);
        self.recent.push_front(entry);
        Ok(())
    }
}

/// Return the index that owns each occurrence's IVF files. Keep the original
/// ranges and labels so that selection still visits every seam in order.
pub(super) fn sweep(
    dir: &Path,
    source: &mut File,
    frame_bytes: u64,
    segments: &mut [Segment],
    budget: u64,
    mut measure: impl FnMut(&Path, usize, &mut Segment) -> Result<()>,
) -> Result<Vec<usize>> {
    let start = Instant::now();
    let mut cache = Cache::default();
    let mut owners = Vec::with_capacity(segments.len());
    let (mut hits, mut saved, mut encoded) = (0, 0, 0);
    for index in 0..segments.len() {
        let (before, rest) = segments.split_at_mut(index);
        let shot = &mut rest[0];
        let bytes = (shot.frames.end - shot.frames.start) * frame_bytes;
        let mut file = NamedTempFile::new_in(dir)?;
        if io::copy(&mut (&mut *source).take(bytes), file.as_file_mut())? != bytes {
            return Err("short input shot".into());
        }
        let raw = file.into_temp_path();
        let protected = shot.class == Class::Unknown;
        let key = (bytes <= budget).then(|| sample(&raw, bytes)).transpose()?;
        if let Some(key) = &key
            && let Some(owner) = cache.lookup(&raw, bytes, protected, key)?
        {
            shot.trials.clone_from(&before[owner].trials);
            hits += 1;
            saved += shot.trials.len();
            owners.push(owner);
            eprintln!("reuse shot={index} owner={owner} trials_saved={}", shot.trials.len());
            raw.close()?;
            continue;
        }
        measure(&raw, index, shot)?;
        encoded += shot.trials.len();
        owners.push(index);
        if let Some(sample) = key {
            cache.retain(Entry { owner: index, protected, bytes, sample, raw }, budget)?;
        } else {
            raw.close()?;
        }
    }
    eprintln!(
        "sweep reuse_budget={budget} hits={hits} trial_encodes={encoded} trials_saved={saved} compared_bytes={} peak_retained_bytes={} sweep_ms={}",
        cache.compared,
        cache.peak,
        start.elapsed().as_millis()
    );
    Ok(owners)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use effectcraft_export::shot::ladder::{Setting, Trial, select};

    use super::*;
    use crate::GUARD;

    // Generate 256x128 10-bit frames differing only in an unsampled V word
    // after the first comparison block. Stand in for the external encoder.
    const FRAME: usize = 256 * 128 * 3;

    fn simulate(rows: &[(u8, Class)], budget: usize) -> Result<(Vec<Segment>, Vec<usize>, Vec<usize>)> {
        let dir = tempfile::tempdir()?;
        let mut source = tempfile::tempfile_in(dir.path())?;
        let mut shots = Vec::new();
        for (i, &(value, class)) in rows.iter().enumerate() {
            let mut frame = vec![0; FRAME];
            frame[FRAME - 128] = value;
            source.write_all(&frame)?;
            let start = i as u64;
            shots.push(Segment { frames: start..start + 1, class, trials: Vec::new() });
        }
        source.rewind()?;
        let mut calls = Vec::new();
        let owners = sweep(dir.path(), &mut source, FRAME as u64, &mut shots, budget as u64, |raw, index, shot| {
            calls.push(index);
            let value = std::fs::read(raw)?[FRAME - 128];
            let trial = |denom, bytes| Trial { setting: Setting { qp: 30, denom }, bytes, errors: vec![[0; 3]] };
            shot.trials.push(trial(8, 2000));
            if shot.class != Class::Unknown {
                shot.trials.push(trial(if value == 0 { 16 } else { 12 }, 100));
            }
            Ok(())
        })?;
        Ok((shots, owners, calls))
    }

    #[test]
    fn exact_repeats_share_measurements_but_can_require_different_seam_choices() -> Result<()> {
        let rows = [(0, Class::Blur), (1, Class::Background), (0, Class::Background), (0, Class::Unknown)];
        let (shots, owners, calls) = simulate(&rows, 3 * FRAME)?;
        assert_eq!(owners, [0, 1, 0, 3]);
        assert_eq!(calls, [0, 1, 3]);
        let selected = select(4, &shots, GUARD)?;
        // Only the first occurrence can use denom 16. The second borders a
        // protected shot whose denom 8 would exceed the allowed width step.
        assert_ne!(selected.trials[0], selected.trials[2]);
        let (uncached, _, all) = simulate(&rows, 0)?;
        assert_eq!(select(4, &uncached, GUARD)?, selected);
        assert_eq!(all.len(), rows.len());
        Ok(())
    }

    #[test]
    fn a_hit_refreshes_the_snapshot_and_oversized_shots_always_measure() -> Result<()> {
        let rows = [0, 1, 0, 2, 0, 1].map(|v| (v, Class::Blur));
        let (_, owners, _) = simulate(&rows, 2 * FRAME)?;
        assert_eq!(owners, [0, 1, 0, 3, 0, 5]);
        let (_, _, oversized) = simulate(&rows, FRAME - 1)?;
        assert_eq!(oversized.len(), rows.len());
        Ok(())
    }
}
