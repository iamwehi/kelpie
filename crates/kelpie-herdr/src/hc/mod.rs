//! Client for herdr-core (`hc`), the terminal runtime behind the Herdr desktop app.
//!
//! herdr-core is a separate program from herdr, with its own socket and API: JSON-RPC 2.0, one
//! message per line (protocol generation 1, `hc schema`). Every terminal is a core terminal; the
//! desktop app labels the ones it shows with `herdr.space` and `herdr.tab` and keeps the names
//! of spaces and tabs in the core's `herdr-app` document. A terminal is an agent while its
//! program reports a status (OSC 7501).

mod client;
pub mod socket;
mod types;

#[cfg(feature = "fake")]
pub mod fake;

pub use client::{CallError, Client, EventStream, StreamError};
pub use types::{
    DocValue, Foreground, Hello, Notification, ReadResult, RunParams, Status, SubscribeParams,
    Subscribed, Terminal, TerminalEvent,
};

/// The protocol generation this client speaks.
pub const GENERATION: u32 = 1;

/// Name of the document in which the desktop app keeps its spaces and tabs.
pub const LAYOUT_DOC: &str = "herdr-app";

/// Label naming the desktop app's space of a terminal.
pub const SPACE_LABEL: &str = "herdr.space";
/// Label naming the desktop app's tab of a terminal.
pub const TAB_LABEL: &str = "herdr.tab";
