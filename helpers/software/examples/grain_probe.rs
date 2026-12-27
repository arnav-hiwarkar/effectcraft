//! Linux lab check. Emit a short AV1 low-overhead stream on stdout for
//! independent decode with synthesis on and off. No project or output file.
#[cfg(target_os = "linux")]
fn chart(seed: &mut u32, index: u32, noisy: bool) -> Vec<u8> {
    // Original procedural test chart. Two luma levels with a moving
    // boundary, plus a reproducible independent high-frequency signal.
    let mut y = vec![0; 640 * 360];
    for row in y.as_chunks_mut::<640>().0 {
        for (x, v) in row.iter_mut().enumerate() {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 17;
            *seed ^= *seed << 5;
            let base = if x < 240 + index as usize * 8 { 80 } else { 176 };
            *v = if noisy { base - 16 + (*seed >> 27) as u8 } else { base };
        }
    }
    y
}

/// Read exactly one decoded noisy test sequence. Compare the displayed
/// signal with the input and measure residual energy against the clean edge.
#[cfg(target_os = "linux")]
fn score() -> std::io::Result<()> {
    use std::io::{self, Read};

    let mut input = io::stdin().lock();
    let mut frame = vec![0u8; 640 * 360 * 3 / 2];
    let mut seed = 1;
    let mut error = 0i64;
    let mut energy = 0i64;
    let mut min_rms = f64::INFINITY;
    let mut max_rms = 0.0_f64;
    for index in 0..18 {
        input.read_exact(&mut frame)?;
        let noisy = chart(&mut seed, index, true);
        let clean = chart(&mut 1, index, false);
        let mut sum = 0i64;
        for ((&sample, y), base) in frame.iter().zip(noisy).zip(clean) {
            error += (i64::from(sample) - i64::from(y)).pow(2);
            sum += (i64::from(sample) - i64::from(base)).pow(2);
        }
        energy += sum;
        let rms = (sum as f64 / (640.0 * 360.0)).sqrt();
        min_rms = min_rms.min(rms);
        max_rms = max_rms.max(rms);
    }
    if input.read(&mut [0])? != 0 {
        return Err(io::Error::other("extra decoded data"));
    }
    let n = 640.0 * 360.0 * 18.0;
    let psnr = 10.0 * (255.0 * 255.0 * n / error as f64).log10();
    let residual = (energy as f64 / n).sqrt();
    println!("Y-PSNR {psnr:.5} residual-RMS {residual:.4} frame-range {min_rms:.4}..{max_rms:.4}");
    Ok(())
}

#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{self, Read, Write};
    use std::path::Path;
    use std::process::Command;
    use std::sync::atomic::AtomicBool;

    use effectcraft_software::{I420, Install, Provider, Request, encode};

    if std::env::args().nth(1).as_deref() == Some("score") {
        return Ok(score()?);
    }
    let args = std::env::args().collect::<Vec<_>>();
    let [_, path, pin, recipe, scene, rate, options @ ..] = args.as_slice() else {
        return Err("expected PATH SHA256 plain|grain|scene|aom|synth clean|noise|i420 KBPS [FRAMES KEYINT] or score".into());
    };
    let (frames, keyint) = match options {
        [] => (18u32, 8u32),
        [frames, keyint] => (frames.parse()?, keyint.parse()?),
        _ => return Err("expected both FRAMES and KEYINT".into()),
    };
    if !(1..=18).contains(&frames) {
        return Err("expected 1..18 chart frames".into());
    }
    let raw = match scene.as_str() {
        "clean" | "noise" => None,
        "i420" => {
            let mut bytes = vec![0; 640 * 360 * 3 / 2 * frames as usize];
            let mut input = io::stdin().lock();
            input.read_exact(&mut bytes)?;
            if input.read(&mut [0])? != 0 {
                return Err("extra I420 input".into());
            }
            Some(bytes)
        }
        _ => return Err("expected clean, noise or i420".into()),
    };
    let provider = match recipe.as_str() {
        "plain" => Provider::SvtAv1P10,
        "grain" => Provider::SvtAv1P10Grain8,
        "scene" => {
            let generated;
            let first = match &raw {
                Some(bytes) => &bytes[..640 * 360],
                None => {
                    generated = chart(&mut 1, 0, scene == "noise");
                    generated.as_slice()
                }
            };
            let noise = effectcraft_software::SceneNoise::estimate(640, 360, first).ok_or("insufficient scene noise")?;
            eprintln!("scene-level {}", noise.strength());
            Provider::SvtAv1SceneGrain(noise)
        }
        "aom" => Provider::AomAv1Realtime8,
        "synth" => Provider::AomAv1LumaGrain,
        _ => return Err("expected plain, grain, scene, aom or synth".into()),
    };
    let parse = |hex: &str| -> io::Result<[u8; 32]> {
        if !hex.is_ascii() || hex.len() != 64 {
            return Err(io::Error::other("invalid SHA-256 length"));
        }
        let mut bytes = [0; 32];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).map_err(io::Error::other)?;
        }
        Ok(bytes)
    };
    let install = Install { executable: Path::new(path), expected_sha256: parse(pin)? };
    let request = Request { provider, width: 640, height: 360, fps_num: 30, fps_den: 1, frames, target_kbps: rate.parse()?, keyint, threads: 2 };
    let mut output = io::stdout().lock();
    let mut seed = 1u32;
    let mut last_key = 0;
    let mut offset = 0;
    let receipt = encode(
        request,
        install,
        |file| {
            let result = Command::new("/usr/bin/sha256sum").stdin(file.try_clone()?).output()?;
            if !result.status.success() {
                return Err(io::Error::other("sha256sum failed"));
            }
            parse(String::from_utf8_lossy(&result.stdout).split_whitespace().next().unwrap_or_default())
        },
        &AtomicBool::new(false),
        |index| {
            if let Some(raw) = &raw {
                let pixels = 640 * 360;
                let frame = &raw[index as usize * (pixels * 3 / 2)..];
                let (y, uv) = frame.split_at(pixels);
                let (u, v) = uv[..pixels / 2].split_at(pixels / 4);
                return Ok(I420 { pts: u64::from(index), y: y.to_vec(), u: u.to_vec(), v: v.to_vec() });
            }
            let y = chart(&mut seed, index, scene == "noise");
            Ok(I420 { pts: u64::from(index), y, u: vec![128; 320 * 180], v: vec![128; 320 * 180] })
        },
        |packet| {
            if packet.picture == effectcraft_software::Picture::Av1ShownKey {
                last_key = packet.index;
                if provider.requests_film_grain() {
                    eprintln!("key {last_key} {offset}");
                }
            } else if packet.index - last_key >= request.keyint {
                return Err(io::Error::other("missed the requested key interval"));
            }
            offset += packet.bytes.len();
            output.write_all(&packet.bytes)
        },
    )?;
    eprintln!("{provider:?} {scene} {rate} kbps {} frames, {} payload bytes", receipt.packets, receipt.payload_bytes);
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() -> Result<(), &'static str> {
    Err("the installed encoder probe requires Linux")
}
