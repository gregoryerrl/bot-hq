//! A Codex worker: a native task run by Codex's own app-server daemon in a
//! worker home of its own (Stage B item 1; design in the project library,
//! `stage-b/codex-worker-design.md`, and the probe record beside it).
//!
//! The daemon of a worker home listens on a private Unix socket that speaks
//! WebSocket, one JSON-RPC message per text frame (measured on Codex CLI
//! 0.172.0, 2026-12-06). Nothing here listens on TCP, and nothing here is
//! the classic participant connector (`crate::agents::codex`): its patterns
//! are copied, never imported (`tests/native_border_test.rs`).

pub mod census;
pub mod daemon;
#[cfg(test)]
pub mod fake;
pub mod protocol;
pub mod runs;
pub mod rpc;
pub mod workers;
pub mod ws;
