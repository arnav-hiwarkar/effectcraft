//! Linux video-only AV1 super-resolution experiment. Inputs are trusted
//! operator settings and full-resolution, headerless I420, never project data.
#[cfg(target_os = "linux")]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, BufWriter};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::Path;
    use std::process::Command;
    use std::sync::atomic::AtomicBool;

    use effectcraft_software::ladder::{Delivery, Policy, encode};
    use effectcraft_software::{Install, Provider, Request};

    fn digest(hex: &str) -> io::Result<[u8; 32]> {
        if !hex.is_ascii() || hex.len() != 64 {
            return Err(io::Error::other("expected SHA-256 hex"));
        }
        let mut result = [0; 32];
        for (i, b) in result.iter_mut().enumerate() {
            *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).map_err(io::Error::other)?;
        }
        Ok(result)
    }

    let mut args = std::env::args().collect::<Vec<_>>();
    let cuts = if args.len() == 16 && args[14] == "--cuts" {
        let values = args[15].split(',').map(str::parse::<u32>).collect::<Result<Vec<_>, _>>()?;
        args.truncate(14);
        values
    } else {
        Vec::new()
    };
    let [_, mode, program, pin, source, destination, width, height, num, den, count, kbps, gop, threads]: [String; 14] =
        args.try_into().map_err(
            |_| "expected uniform|adaptive|screen|screen-control AOMENC SHA256 INPUT.i420 OUTPUT.ivf WIDTH HEIGHT FPS_NUM FPS_DEN FRAMES KBPS GOP THREADS [--cuts END,END,...]",
        )?;
    let policy = match mode.as_str() {
        "uniform" => Policy::Uniform,
        "adaptive" => Policy::Adaptive,
        "screen" => Policy::Screen,
        "screen-control" => Policy::ScreenControl,
        _ => return Err("expected uniform, adaptive, screen or screen-control".into()),
    };
    let request = Request {
        provider: Provider::AomAv1Good6,
        width: width.parse()?,
        height: height.parse()?,
        fps_num: num.parse()?,
        fps_den: den.parse()?,
        frames: count.parse()?,
        target_kbps: kbps.parse()?,
        keyint: gop.parse()?,
        threads: threads.parse()?,
    };
    let install = Install { executable: Path::new(&program), expected_sha256: digest(&pin)? };
    let hash = |file: &mut File| {
        let result = Command::new("/usr/bin/sha256sum").stdin(file.try_clone()?).output()?;
        if !result.status.success() {
            return Err(io::Error::other("cannot hash encoder"));
        }
        digest(String::from_utf8_lossy(&result.stdout).split_whitespace().next().unwrap_or_default())
    };
    let mut input = File::open(source)?;
    // Publish only a fully drained file, never replace a destination.
    let stage = format!("{destination}.{}.partial", std::process::id());
    let file = OpenOptions::new().create_new(true).write(true).mode(0o600).open(&stage)?;
    let result = (|| {
        let mut out = BufWriter::new(file);
        let runs = encode(request, install, hash, &AtomicBool::new(false), Delivery { policy, cuts: &cuts }, &mut input, &mut out)?;
        out.get_ref().sync_all()?;
        fs::hard_link(&stage, &destination)?;
        Ok::<_, io::Error>(runs)
    })();
    if let Err(error) = fs::remove_file(&stage) {
        eprintln!("could not remove staging link: {error}");
    }
    for run in result? {
        if matches!(policy, Policy::Screen | Policy::ScreenControl) {
            println!("classified\t{}\t{}\t{}", run.start, run.frames, u8::from(run.graphics));
        } else {
            println!("requested\t{}\t{}\t{}", run.start, run.frames, run.denominator);
        }
    }
    eprintln!("IVF drained. Tool use, scale signaling, decode and seam quality remain unverified.");
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn main() -> Result<(), &'static str> {
    Err("the installed AV1 resolution trial requires Linux")
}
