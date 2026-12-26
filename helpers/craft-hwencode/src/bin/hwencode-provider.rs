//! Explicit Linux and Windows video helper. See hwencode-provider/proc-providers.md for
//! installation, trust assumptions and the scope of the experiment.
#![forbid(unsafe_code)]

#[cfg(any(target_os = "linux", windows))]
#[path = "hwencode-provider/mod.rs"]
mod provider;

#[cfg(any(target_os = "linux", windows))]
fn main() -> std::io::Result<()> {
    provider::run()
}

#[cfg(not(any(target_os = "linux", windows)))]
fn main() -> std::process::ExitCode {
    eprintln!("hwencode-provider requires Windows or Linux with procfs");
    std::process::ExitCode::FAILURE
}
