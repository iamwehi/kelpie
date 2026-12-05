//! Kelpie client library, used by the Android app through UniFFI and by `kelpie-cli`.

pub mod client;
pub mod ffi;
pub mod hosts;
pub mod sse;
pub mod ssh;
pub mod terminal;
pub mod transport;
pub mod upload;

pub use client::{BridgeClient, ClientError, EventStream, ReceivedEvent};

uniffi::setup_scaffolding!();

/// Version of this library, shown on the app's About screen.
#[uniffi::export]
pub fn core_version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}
