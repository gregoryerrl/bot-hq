//! The project Driver: one Codex conversation per project, started under
//! the user's own Codex login and settings (slice 2 of the plan,
//! `docs/plans/2026-11-10-native-tasks-and-driver.md`).
//!
//! Built so far: what becomes of the requests Codex puts to its host
//! ([`requests`]), one start of the Driver's process with its conversation
//! ([`host`]), what the Driver reads and does through bot-hq ([`tools`]),
//! its fixed instructions ([`prompts`]) and what it is told of bot-hq's
//! records at a turn ([`memory`]). Nothing starts a host yet: the Driver's
//! screen follows, and with it whoever keeps the hosts and ends them with
//! the area.

pub mod host;
pub mod memory;
pub mod prompts;
pub mod requests;
pub mod tools;
