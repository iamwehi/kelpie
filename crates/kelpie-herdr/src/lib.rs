//! Client for the herdr socket API (newline-delimited JSON over a unix socket), and, in [`hc`],
//! for herdr-core's.
//!
//! See `docs/VERIFY.md` §1 for the protocol facts this crate relies on.

mod client;
pub mod generated;
pub mod hc;
pub mod launch;
mod line;
pub mod socket;
pub mod version;
pub mod wire;

#[cfg(feature = "fake")]
pub mod fake;

pub use client::{CallError, Client, Created, EventStream, Pong, StreamError};
pub use line::LineError;
