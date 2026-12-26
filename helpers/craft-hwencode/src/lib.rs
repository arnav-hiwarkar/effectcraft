//! Safe hardware media-engine policy and session logic for the video helper.
//!
//! Screen whole plans, translate vendor settings, negotiate a candidate and
//! validate probe evidence and packet streams across either transport. The
//! synthetic encoder exercises this boundary without measuring hardware.
//! Vendor FFI belongs in the named helper modules listed by [descriptor].
//! This crate neither loads drivers nor executes vendor calls.
#![deny(unsafe_code)]

mod caps;
pub mod manifest;
pub mod mock;
pub mod negotiate;
mod plan;
pub mod probe;
mod rate;
mod reason;
pub mod session;
pub mod transport;
pub mod vendor;
pub mod v2;

pub use caps::*;
pub use manifest::*;
pub use mock::*;
pub use negotiate::*;
pub use plan::*;
pub use probe::*;
pub use rate::*;
pub use reason::Refusal;
pub use session::*;
pub use transport::*;
pub use vendor::*;
