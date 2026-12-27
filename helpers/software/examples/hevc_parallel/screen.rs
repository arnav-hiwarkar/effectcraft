//! Compare each signalled layout with the default layout at the same thread budget on identical
//! generated I420 samples. Every decision is per scene, including the worst
//! frame on any plane. A rejected candidate is a valid measurement.
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use effectcraft_software::{HevcParallelism, Install, Picture, Provider, Request, encode_into};

const FRAMES: usize = 6;
type Errors = [[u64; 3]; FRAMES];

fn errors(source: &[u8], mut decoded: impl Read, pixels: usize) -> io::Result<Errors> {
    let mut result = [[0; 3]; FRAMES];
    let mut buffer = vec![0; pixels];
    let mut input = source;
    for frame in &mut result {
        for (sse, n) in frame.iter_mut().zip([pixels, pixels / 4, pixels / 4]) {
            let (plane, rest) = input.split_at_checked(n).ok_or_else(|| io::Error::other("short source"))?;
            input = rest;
            decoded.read_exact(&mut buffer[..n])?;
            *sse = plane.iter().zip(&buffer).map(|(a, b)| u64::from(a.abs_diff(*b)).pow(2)).sum();
        }
    }
    if !input.is_empty() || decoded.read(&mut [0])? != 0 {
        return Err(io::Error::other("extra picture data"));
    }
    Ok(result)
}

// Both sides have the same number of samples and peak code. The PSNR
// difference cancels both terms. Equal lossless planes have zero loss.
fn loss(base: u64, candidate: u64) -> f64 {
    if base == candidate { 0.0 } else { 10.0 * (candidate as f64 / base as f64).log10() }
}

struct ResultRow {
    bytes: u64,
    adapter: Duration,
    errors: Errors,
}

impl ResultRow {
    fn accepts(&self, candidate: &Self) -> bool {
        let pooled: [f64; 3] = std::array::from_fn(|c| {
            let total = |r: &Self| r.errors.iter().map(|f| f[c]).sum();
            loss(total(self), total(candidate))
        });
        let worst = self.errors.iter().flatten().zip(candidate.errors.iter().flatten()).map(|(&a, &b)| loss(a, b)).fold(f64::NEG_INFINITY, f64::max);
        // A single short run can veto a candidate, never prove a speedup.
        let slower_and_larger = candidate.adapter > self.adapter && candidate.bytes > self.bytes;
        let pass = !slower_and_larger && candidate.bytes * 100 <= self.bytes * 105 && pooled.iter().all(|&d| d <= 0.10) && worst <= 0.50;
        println!(
            "bytes={}->{} adapter_ns={}->{} slower_and_larger={slower_and_larger} loss_YUV_dB={pooled:.4?} worst_loss_dB={worst:.4} decision={}",
            self.bytes,
            candidate.bytes,
            self.adapter.as_nanos(),
            candidate.adapter.as_nanos(),
            if pass { "pass" } else { "reject" }
        );
        pass
    }
}

fn source(scene: &str, w: usize, h: usize) -> Vec<u8> {
    let size = w * h * 3 / 2;
    let mut data = vec![0; FRAMES * size];
    for (t, frame) in data.chunks_exact_mut(size).enumerate() {
        let (y, uv) = frame.split_at_mut(w * h);
        for (j, row) in y.chunks_exact_mut(w).enumerate() {
            for (i, sample) in row.iter_mut().enumerate() {
                let x = i + 11 * t;
                let d = (i.abs_diff(w / 2 + t * 24 - 60)).pow(2) + j.abs_diff(h / 2).pow(2);
                *sample = match scene {
                    "title" => 32 + 184 * usize::from(j.abs_diff(h / 2) < 48 && i % 43 < 6 && i / 43 <= t * 5),
                    "cards" => 40 + (i / 160 + j / 128 + t / 2) % 4 * 52,
                    "demo" => {
                        if d < 10000 {
                            215
                        } else {
                            24 + (x + j) % 152
                        }
                    }
                    "footage-proxy" => 40 + (((x / 4) ^ (j / 3)) % 128) + ((x * 1531) ^ (j * 9173)) % 32,
                    "heavy-proxy" => 24 + (x % 89 + (j + 5 * t) % 53 + (d / 100) % 67),
                    _ => {
                        if d < 12000 || (x + j) % 181 < 4 {
                            215
                        } else {
                            32
                        }
                    }
                } as u8;
            }
        }
        let (u, v) = uv.split_at_mut(w * h / 4);
        for (i, (a, b)) in u.iter_mut().zip(v).enumerate() {
            *a = (72 + (i % (w / 2) + t * 7) % 109) as u8;
            *b = (80 + (i / (w / 2) + t * 9) % 101) as u8;
        }
    }
    data
}

fn measure(install: &Install<'_>, request: Request, input: &[u8], dir: &Path, checker: &Path, name: &str) -> io::Result<ResultRow> {
    let pixels = (request.width * request.height) as usize;
    let mut full = File::create_new(dir.join(format!("{name}.hevc")))?;
    let mut tail = File::create_new(dir.join(format!("{name}-tail.hevc")))?;
    let mut cursor = input;
    let start = Instant::now();
    let receipt = encode_into(
        request,
        Install { ..*install },
        super::sha256,
        &AtomicBool::new(false),
        pixels * 3,
        |i, planes| {
            for p in [planes.y, planes.u, planes.v] {
                cursor.read_exact(p)?;
            }
            Ok(u64::from(i * request.fps_den))
        },
        |p| {
            if (p.picture == Picture::HevcIdr) != p.index.is_multiple_of(request.keyint) {
                return Err(io::Error::other("unexpected IDR cadence"));
            }
            full.write_all(&p.bytes)?;
            if p.index >= request.keyint {
                tail.write_all(&p.bytes)?;
            }
            Ok(())
        },
    )?;
    let adapter = start.elapsed();
    println!("{name} adapter_ms={} bytes={}", adapter.as_millis(), receipt.payload_bytes);
    let grid = match request.hevc_parallelism() {
        None => [0, 0],
        Some(HevcParallelism::Wavefront { .. }) => [1, 1],
        Some(HevcParallelism::Tiles { columns, rows }) => [columns, rows],
    };
    let status =
        Command::new("bash").arg(checker).arg(dir).arg(name).args([request.width, request.height, grid[0], grid[1]].map(|v| v.to_string())).status()?;
    if !status.success() || !cursor.is_empty() || full.metadata()?.len() != receipt.payload_bytes {
        return Err(io::Error::other("incomplete or invalid parallel comparison"));
    }
    let decoded = File::open(dir.join(format!("{name}.yuv")))?;
    Ok(ResultRow { bytes: receipt.payload_bytes, adapter, errors: errors(input, decoded, pixels)? })
}

pub(super) fn run(install: Install<'_>, dir: &Path, checker: &Path) -> io::Result<[bool; 2]> {
    let accepted = compare(install, dir, checker, [(Provider::KvazaarHevcWpp, "wpp"), (Provider::KvazaarHevcTiles, "tiles")])?;
    println!("synthetic size, time and PSNR screen passed: wpp={} tiles={}", accepted[0], accepted[1]);
    Ok(accepted)
}

pub(super) fn compare<const N: usize>(install: Install<'_>, dir: &Path, checker: &Path, recipes: [(Provider, &str); N]) -> io::Result<[bool; N]> {
    let mut accepted = [true; N];
    for scene in ["demo", "title", "cards", "moving", "footage-proxy", "heavy-proxy", "moving4k"] {
        let (width, height, target_kbps) = if scene == "moving4k" { (3840, 2160, 8000) } else { (1026, 514, 2000) };
        let input = source(scene, width as usize, height as usize);
        let run = |provider, mode| {
            let request = Request { provider, width, height, fps_num: 30000, fps_den: 1001, frames: FRAMES as u32, target_kbps, keyint: 4, threads: 4 };
            measure(&install, request, &input, dir, checker, &format!("{scene}-{mode}"))
        };
        let base = run(Provider::KvazaarHevcFast, "auto")?;
        for (i, (provider, mode)) in recipes.into_iter().enumerate() {
            let trial = run(provider, mode)?;
            print!("{scene}-{mode} ");
            accepted[i] &= base.accepts(&trial);
        }
    }
    Ok(accepted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_joint_regression_inside_size_tolerance_at_identical_quality() {
        let base = ResultRow { bytes: 1000, adapter: Duration::from_millis(10), errors: [[100; 3]; FRAMES] };
        let mut trial = ResultRow { bytes: 1030, ..base };
        assert!(base.accepts(&trial));
        trial.adapter += Duration::from_micros(1);
        assert!(!base.accepts(&trial));
        trial.bytes = base.bytes;
        assert!(base.accepts(&trial));
    }

    #[test]
    fn rejects_more_bytes_or_a_single_chroma_dip_even_when_other_planes_improve() {
        let row = || ResultRow { bytes: 1000, adapter: Duration::ZERO, errors: [[100; 3]; FRAMES] };
        let mut trial = row();
        trial.errors[1][2] = 113;
        trial.errors[0] = [0; 3];
        assert!(!row().accepts(&trial));
        trial.errors = [[0; 3]; FRAMES];
        assert!(row().accepts(&trial));
        trial.bytes = 1100;
        assert!(!row().accepts(&trial));
        trial = row();
        trial.errors = [[103, 100, 100]; FRAMES];
        assert!(!row().accepts(&trial));
    }

    #[test]
    fn exact_planes_and_wrong_frame_counts_are_distinct() {
        let input = [32; FRAMES * 6];
        let zero = errors(&input, &input[..], 4).unwrap();
        let row = ResultRow { bytes: 100, adapter: Duration::ZERO, errors: zero };
        assert!(row.accepts(&row));
        let mut changed = input;
        changed[5] += 1;
        assert!(!row.accepts(&ResultRow { bytes: 90, errors: errors(&input, &changed[..], 4).unwrap(), ..row }));
        assert!(errors(&input, &input[1..], 4).is_err());
        assert!(errors(&input[1..], &input[..], 4).is_err());
    }
}
