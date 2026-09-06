//! FlowTransfer library crate: engine, queue, persistence, adapters and UI.
//! The binary in `main.rs` is a thin wrapper so integration tests can drive
//! the engine directly.

pub mod checksum;
pub mod config;
pub mod db;
pub mod engine;
pub mod ipc;
pub mod media;
pub mod model;
pub mod queue;
pub mod ui;
pub mod util;
