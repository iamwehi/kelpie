//! The live terminal: the WebSocket to a pane's pseudo-terminal on the bridge.

mod stream;

pub(crate) use stream::MAX_INCOMING;
pub use stream::{TerminalEvent, TerminalInput, TerminalOutput, TerminalStream};
