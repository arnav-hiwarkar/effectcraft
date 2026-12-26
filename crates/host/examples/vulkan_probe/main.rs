//! Offline 10-bit 4:2:2 movie trial. See docs/tessera/vulkan-probe.md.
//! The command runs only on explicit invocation, outside the render queue.

#[cfg(target_os = "linux")]
mod codec;
#[cfg(target_os = "linux")]
mod program;
#[cfg(target_os = "linux")]
mod trial;

#[cfg(target_os = "linux")]
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[cfg(target_os = "linux")]
fn main() -> Result<()> {
    trial::run()
}

#[cfg(not(target_os = "linux"))]
fn main() -> Result<(), String> {
    Err("the pinned compute probe requires Linux".into())
}
