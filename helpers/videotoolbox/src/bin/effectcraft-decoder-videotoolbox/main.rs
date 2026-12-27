//! PROTOTYPE: decodes one bounded run of H.264 or HEVC pictures on a Mac's video hardware.
//!
//! EffectCraft's movie reader starts this separately supplied program only by explicit request
//! (`docs/tessera/full-decode.md`). It takes no arguments and opens no files: the compressed run comes on
//! stdin ([`wire`]), packed NV12 or P010 pictures go to stdout and one receipt goes to stderr.
//!
//! The receipt is written last, after every picture is out and the session confirmed again that
//! hardware decodes it. The reader publishes nothing without a complete receipt and a clean exit.
//!
//! All `unsafe` code is in `session`.

#[cfg(target_os = "macos")]
mod session;
#[cfg(any(target_os = "macos", test))]
mod wire;

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("this video decoder is for macOS");
    std::process::exit(1);
}

#[cfg(target_os = "macos")]
fn main() {
    if let Err(e) = run() {
        eprintln!("video decoder: {e}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "macos")]
fn run() -> Result<(), String> {
    use std::io::{Read, Write};

    let mut input = Vec::new();
    std::io::stdin().lock().take(wire::INPUT_LIMIT as u64 + 1).read_to_end(&mut input).map_err(|e| e.to_string())?;
    let job = wire::Job::parse(&input)?;
    let mut receipt = job.receipt();
    let mut pixels = std::io::stdout().lock();
    session::decode(&job, |ordinal, picture| {
        receipt.push_str(&job.receipt_line(ordinal, picture)?);
        pixels.write_all(picture).map_err(|e| e.to_string())
    })?;
    pixels.flush().map_err(|e| e.to_string())?;
    std::io::stderr().lock().write_all(receipt.as_bytes()).map_err(|e| e.to_string())
}
