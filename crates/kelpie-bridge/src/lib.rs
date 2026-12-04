//! `kelpie-bridge`: exposes the agents of a local herdr session over the Kelpie API.

mod api;
pub mod config;
pub mod devices;
mod events;
pub mod pair;
mod server;
pub mod sessions;
mod state;
mod sync;

pub use server::{BridgeOptions, ServeError, run};
