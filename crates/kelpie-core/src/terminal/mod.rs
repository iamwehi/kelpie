//! The live terminal: the WebSocket to a pane's pseudo-terminal on the bridge.

#[cfg(feature = "vt")]
mod ffi;
#[cfg(feature = "vt")]
pub mod session;
mod stream;
#[cfg(feature = "vt")]
pub mod vt;

pub(crate) use stream::MAX_INCOMING;
pub use stream::{TerminalEvent, TerminalInput, TerminalOutput, TerminalStream};
