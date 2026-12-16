//! `kelpie-bridge`: exposes the agents of a local herdr session, or of herdr-core (the Herdr
//! desktop app), over the Kelpie API.

mod api;
pub mod backend;
pub mod config;
pub mod devices;
pub mod doctor;
mod events;
mod files;
pub mod mcp;
mod models;
mod nanocode;
pub mod pair;
pub mod push;
pub mod revocation;
mod server;
pub mod sessions;
mod sessions_core;
mod shells;
mod state;
mod sync;
mod sync_core;
pub mod terminal;
pub mod transcript;
pub mod uploads;

pub use server::{BridgeOptions, ServeError, run};
