//! Hardware video helper, independent of the EffectCraft app workspace.
//!
//! P0/P1 need no unsafe Rust. Future vendor bindings belong behind a safe
//! interface in a dedicated FFI module with documented safety invariants.
#![deny(unsafe_code)]

mod caps;
mod plan;
mod probe;
mod rate;
mod reason;

pub use caps::*;
pub use plan::*;
pub use probe::*;
pub use rate::*;
pub use reason::Refusal;
