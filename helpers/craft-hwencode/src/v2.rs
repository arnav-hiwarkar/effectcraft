//! Versioned wire probe and deterministic fault harness. The fleet API at
//! the crate root owns live policy. Synthetic packets never enter a muxer.
mod mock;
mod probe;
mod session;

pub use crate::{caps::*, plan::*, rate::*, Refusal};
pub use mock::*;
pub use probe::*;
pub use session::*;
