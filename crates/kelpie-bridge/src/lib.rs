//! `kelpie-bridge`: exposes the agents of a local herdr session over the Kelpie API.

mod api;
pub mod config;
pub mod devices;
mod events;
pub mod pair;
pub mod push;
mod server;
pub mod sessions;
mod state;
mod sync;
pub mod terminal;
pub mod transcript;
pub mod uploads;

pub use server::{BridgeOptions, ServeError, run};
