//! livechat (Rust port) — library: network layer + UI boundary.
//!
//! The binary in `src/main.rs` wires a `host` or `client` network task to the TUI via the
//! channel types in [`events`].

pub mod connect;
pub mod events;
pub mod net;
pub mod prompt;
pub mod tui;