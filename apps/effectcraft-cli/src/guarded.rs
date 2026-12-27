//! The only Linux CLI executable which changes the allocator. Even an all-features
//! build keeps the ordinary Linux CLI and its workers on the system heap.

#[cfg(target_os = "linux")]
#[path = "main.rs"]
mod cli;

#[cfg(target_os = "linux")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(target_os = "linux")]
fn main() {
    use std::io::Write;

    let baseline = std::env::var("EFFECTCRAFT_SYSTEM_PEAK_KIB").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    if let Err(e) = effectcraft_host::peak::install(baseline) {
        let _ = writeln!(std::io::stderr(), "effectcraft-export-mi: {e}. Set EFFECTCRAFT_SYSTEM_PEAK_KIB from effectcraft-cli render --peak-rss");
        std::process::exit(2);
    }
    cli::main();
}

#[cfg(not(target_os = "linux"))]
fn main() {
    use std::io::Write;

    let _ = writeln!(std::io::stderr(), "effectcraft-export-mi requires Linux process peak RSS telemetry");
    std::process::exit(2);
}
