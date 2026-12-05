//! `kelpie-bridge`: exposes the agents of a local herdr session over the Kelpie API.

mod api;
pub mod config;
pub mod devices;
pub mod doctor;
mod events;
mod files;
pub mod pair;
pub mod push;
pub mod revocation;
mod server;
pub mod sessions;
mod state;
mod sync;
pub mod terminal;
pub mod transcript;
pub mod uploads;

pub use server::{BridgeOptions, ServeError, run};
