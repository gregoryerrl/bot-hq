//! The project Driver: one Codex conversation per project, started under
//! the user's own Codex login and settings (slice 2 of the plan,
//! `docs/plans/2026-11-10-native-tasks-and-driver.md`).
//!
//! Built so far: what becomes of the requests Codex puts to its host
//! ([`requests`]), one start of the Driver's process with its conversation
//! ([`host`]), and what the Driver reads and does through bot-hq
//! ([`tools`]). Nothing starts a host yet: the Driver's instructions and its
//! screen follow, and with the screen whoever keeps the hosts and ends them
//! with the area.

pub mod host;
pub mod requests;
pub mod tools;
