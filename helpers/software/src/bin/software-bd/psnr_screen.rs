//! One diagnostic pair of ladders. Never a substitute for the corpus gate.
use super::{EPS, curve, measure};
use std::io::{self, BufRead};
use std::process::ExitCode;

fn screen(args: &[String], input: impl BufRead) -> Result<bool, Box<dyn std::error::Error>> {
    let [width, height, frames, reference] = args else {
        return Err("expected --psnr-screen WIDTH HEIGHT FRAMES REFERENCE.i420".into());
    };
    let source = measure::Source::new(width, height, frames, reference)?;
    let mut base = Vec::new();
    let mut candidate = Vec::new();
    for line in input.lines() {
        let line = line?;
        let fields = line.split('\t').collect::<Vec<_>>();
        let [level, a, left, b, right] = fields.as_slice() else {
            return Err("expected level, base bytes, base decode, candidate bytes, candidate decode (TSV)".into());
        };
        let target = level.parse()?;
        for (arm, ladder, bytes, path) in [("base", &mut base, a, left), ("candidate", &mut candidate, b, right)] {
            let bytes = bytes.parse::<std::num::NonZeroU64>()?.get();
            let quality = measure::planes(&source, path)?;
            println!("{arm}\t{target}\t{bytes}\t{:.8}\t{:.8}\t{:.8}", quality[0], quality[1], quality[2]);
            ladder.push(curve::Point { target, bytes, quality: quality.into(), micros: None });
        }
    }
    let mut loss = false;
    let mut held = false;
    for (plane, name) in ["Y", "U", "V"].into_iter().enumerate() {
        let delta = match curve::compare(&base, &candidate, plane) {
            Ok(delta) => delta,
            Err(reason) => {
                eprintln!("{name} HOLD {reason}");
                held = true;
                continue;
            }
        };
        let (worst, bytes) = curve::worst_psnr_loss(&base, &candidate, plane)?;
        let rate = delta.rate.mean_log.exp_m1();
        loss |= rate > EPS || worst > EPS;
        println!("{name} BD-rate={:.10}% shared={:.5}..{:.5}dB worst_loss={worst:.10}dB at={bytes:.2}B", rate * 100., delta.low, delta.high);
    }
    if held && !loss {
        return Err("incomplete plane coverage".into());
    }
    Ok(loss)
}

pub(super) fn main(args: &[String]) -> ExitCode {
    match screen(args, io::stdin().lock()) {
        Ok(true) => {
            eprintln!("REGRESSION on PSNR screen");
            ExitCode::from(2)
        }
        Ok(false) => {
            println!("No PSNR loss detected. Perceptual quality unverified.");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("HOLD {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chroma_only_loss_rejects_identical_luma() {
        let dir = std::env::temp_dir().join(format!("psnr-screen-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let source = dir.join("source");
        std::fs::write(&source, [100; 6]).unwrap();
        let args = ["2".into(), "2".into(), "1".into(), source.display().to_string()];
        let mut rows = String::new();
        for (i, value) in [140, 130, 120, 110, 105].into_iter().enumerate() {
            let base = dir.join(format!("a{i}"));
            let candidate = dir.join(format!("b{i}"));
            let mut frame = [value; 6];
            std::fs::write(&base, frame).unwrap();
            if i == 2 {
                frame[5] += 1;
            }
            std::fs::write(&candidate, frame).unwrap();
            let bytes = 100 << i;
            rows.push_str(&format!("{i}\t{bytes}\t{}\t{bytes}\t{}\n", base.display(), candidate.display()));
        }
        assert!(screen(&args, rows.as_bytes()).unwrap());
        // A reversed luma ladder cannot hide the independent V regression.
        std::fs::write(dir.join("b2"), [135, 135, 135, 135, 120, 121]).unwrap();
        assert!(screen(&args, rows.as_bytes()).unwrap());
        std::fs::write(dir.join("b2"), [135, 135, 135, 135, 120, 120]).unwrap();
        assert!(screen(&args, rows.as_bytes()).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
