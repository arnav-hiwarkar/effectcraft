//! Linux live check. Use a trusted installation and a fresh output directory.
//! Generate a moving cross over tile boundaries and an independently decodable tail.
#[path = "hevc_parallel/screen.rs"]
mod screen;

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;

use effectcraft_software::{Install, Picture, Provider, Request, encode_into};

fn sha256(file: &mut File) -> io::Result<[u8; 32]> {
    let output = Command::new("sha256sum").stdin(file.try_clone()?).output()?;
    let mut digest = [0; 32];
    let text = std::str::from_utf8(&output.stdout).map_err(io::Error::other)?;
    if !output.status.success() || !text.is_ascii() || text.len() < 64 {
        return Err(io::Error::other("cannot fingerprint encoder"));
    }
    for (i, b) in digest.iter_mut().enumerate() {
        *b = u8::from_str_radix(&text[2 * i..2 * i + 2], 16).map_err(io::Error::other)?;
    }
    Ok(digest)
}

fn main() -> io::Result<()> {
    let args: Vec<_> = std::env::args_os().collect();
    if let [_, program, directory, check, mode] = args.as_slice() {
        let executable = Path::new(program);
        let expected_sha256 = sha256(&mut File::open(executable)?)?;
        let install = Install { executable, expected_sha256 };
        if mode == "require-screen" {
            let [accepted] = screen::compare(install, Path::new(directory), Path::new(check), [(Provider::KvazaarHevcScreen, "screen")])?;
            if !accepted {
                return Err(io::Error::other("screen recipe rejected by the size, time or decoded PSNR guard"));
            }
            return Ok(());
        }
        let require = match mode.to_str() {
            Some("measure") => None,
            Some("require-wpp") => Some(0),
            Some("require-tiles") => Some(1),
            _ => return Err(io::Error::other("expected measure, require-wpp, require-tiles or require-screen")),
        };
        let accepted = screen::run(install, Path::new(directory), Path::new(check))?;
        if require.is_some_and(|i| !accepted[i]) {
            return Err(io::Error::other("parallel recipe rejected by the size, time or decoded PSNR guard"));
        }
        return Ok(());
    }
    let (program, directory, intra) = match args.as_slice() {
        [_, program, directory] => (program, directory, false),
        [_, program, directory, flag] if flag == "--intra" => (program, directory, true),
        _ => return Err(io::Error::other("expected absolute kvazaar executable, output directory and optional --intra")),
    };
    let executable = Path::new(program);
    let expected_sha256 = sha256(&mut File::open(executable)?)?;
    let parallel = [
        // Five CTU columns can feed three staggered rows despite a larger pool.
        ("narrow", Provider::KvazaarHevcFast, 258, 194, 16),
        ("wpp", Provider::KvazaarHevcWpp, 1026, 514, 4),
        ("wide", Provider::KvazaarHevcTiles, 1024, 256, 2),
        ("grid", Provider::KvazaarHevcTiles, 1026, 514, 4),
        ("uhd", Provider::KvazaarHevcTiles, 3840, 2160, 8),
    ];
    let proxies = [
        ("serial", Provider::KvazaarHevcIntra, 320, 192, 1),
        ("overlap", Provider::KvazaarHevcIntra, 1026, 514, 2),
        ("proxy4k", Provider::KvazaarHevcIntra, 3840, 2160, 4),
    ];
    let cases = if intra { &proxies[..] } else { &parallel[..] };
    for &(name, provider, width, height, threads) in cases {
        let keyint = if intra { 1 } else { 4 };
        let request = Request { provider, width, height, fps_num: 30000, fps_den: 1001, frames: 6, target_kbps: 8000, keyint, threads };
        let dir = Path::new(directory);
        let mut full = File::create_new(dir.join(format!("{name}.hevc")))?;
        let mut tail = if intra { None } else { Some(File::create_new(dir.join(format!("{name}-tail.hevc")))?) };
        eprintln!("testing {name} {request:?}");
        let receipt = encode_into(
            request,
            Install { executable, expected_sha256 },
            sha256,
            &AtomicBool::new(false),
            3 * (width * height) as usize,
            |i, planes| {
                let cx = (width / 2 + 24 * i - 60) as usize;
                let cy = (height / 2 + 16 * i - 40) as usize;
                for (y, row) in planes.y.chunks_exact_mut(width as usize).enumerate() {
                    row.fill(if y.abs_diff(cy) < 12 { 210 } else { 40 });
                    row[cx - 12..cx + 12].fill(210);
                }
                planes.u.fill(100 + i as u8 * 6);
                planes.v.fill(160 - i as u8 * 6);
                Ok(u64::from(i * request.fps_den))
            },
            |packet| {
                if (packet.picture == Picture::HevcIdr) != packet.index.is_multiple_of(request.keyint) {
                    return Err(io::Error::other("unexpected IDR cadence"));
                }
                full.write_all(&packet.bytes)?;
                if let Some(tail) = &mut tail {
                    if packet.index >= request.keyint {
                        tail.write_all(&packet.bytes)?;
                    }
                } else {
                    File::create_new(dir.join(format!("{name}-{}.hevc", packet.index)))?.write_all(&packet.bytes)?;
                }
                Ok(())
            },
        )?;
        eprintln!("{receipt:?}");
    }
    Ok(())
}
