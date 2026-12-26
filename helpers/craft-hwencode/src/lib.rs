//! Hardware video helper, independent of the EffectCraft app workspace.
//!
//! P0/P1 need no unsafe Rust. Future vendor bindings belong behind a safe
//! interface in a dedicated FFI module with documented safety invariants.
#![deny(unsafe_code)]

mod caps;
mod mock;
mod plan;
mod probe;
mod rate;
mod reason;
mod session;

pub use caps::*;
pub use mock::*;
pub use plan::*;
pub use probe::*;
pub use rate::*;
pub use reason::Refusal;
pub use session::*;
