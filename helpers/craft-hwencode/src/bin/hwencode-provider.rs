//! Explicit Linux video helper. See hwencode-provider/proc-providers.md for
//! installation, trust assumptions and the scope of the experiment.
#![forbid(unsafe_code)]

#[cfg(target_os = "linux")]
#[path = "hwencode-provider/mod.rs"]
mod provider;

#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    provider::run()
}

#[cfg(not(target_os = "linux"))]
fn main() -> std::process::ExitCode {
    eprintln!("hwencode-provider requires Linux and procfs");
    std::process::ExitCode::FAILURE
}
