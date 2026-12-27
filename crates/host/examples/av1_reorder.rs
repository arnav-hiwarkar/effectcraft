//! Offline admission of a generated IVF trial and movie. No provider selection.
#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use effectcraft_export::{HardwareCodec, HardwareRequest};
    use effectcraft_host::hardware::{inspect_reordered_av1, reordered_av1_trial};
    use std::io::{BufReader, Cursor};

    let [_, trial, movie]: [String; 3] = std::env::args().collect::<Vec<_>>().try_into().map_err(|_| "expected TRIAL.ivf MOVIE.ivf")?;
    let request = HardwareRequest {
        codec: HardwareCodec::Av1,
        width: 320,
        height: 192,
        rate: [30, 1],
        frames: 240,
        keyint: 60,
        bitrate_kbps: 0,
        quality: Some(70),
        bit_depth: 8,
        primaries: 1,
        transfer: 1,
        matrix: 1,
    };
    let plan = reordered_av1_trial(request)?;
    let config = inspect_reordered_av1(plan, BufReader::new(std::fs::File::open(trial)?))?;
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(movie)?.take(32 << 20).read_to_end(&mut bytes)?;
    if bytes.len() == 32 << 20 || inspect_reordered_av1(request, Cursor::new(&bytes))? != config {
        return Err("oversize movie or changed configuration".into());
    }
    // Truncate the actual input one byte before every packet end. Do
    // this after successful admission so the offsets are known valid.
    let mut offset = 32;
    for _ in 0..request.frames {
        let size = u32::from_le_bytes(bytes[offset..offset + 4].try_into()?) as usize;
        offset += 12 + size;
        if inspect_reordered_av1(request, Cursor::new(&bytes[..offset - 1])).is_ok() {
            return Err("accepted a truncated IVF packet".into());
        }
    }
    println!("accepted {} trial and {} movie pictures, rejected every packet truncation", plan.frames, request.frames);
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() -> Result<(), &'static str> {
    Err("av1_reorder requires Linux")
}
