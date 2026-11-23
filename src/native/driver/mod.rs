//! The project Driver: one Codex conversation per project, started under
//! the user's own Codex login and settings (slice 2 of the plan,
//! `docs/plans/2026-11-10-native-tasks-and-driver.md`).
//!
//! Built so far: what becomes of the requests Codex puts to its host
//! ([`requests`]), one start of the Driver's process with its conversation
//! ([`host`]), what the Driver reads and does through bot-hq ([`tools`]),
//! its fixed instructions ([`prompts`]), what it is told of bot-hq's
//! records with a message ([`memory`]), whose words each turn of its
//! thread took (`provenance`), and who keeps the projects'
//! Drivers, hands the user's messages over and ends every conversation
//! with the area ([`keep`]). The window's commands for a Driver are
//! outside the area (`tauri_cmd/native_driver.rs`), and its panel stands
//! beside a project's planner (`frontend/src/components/DriverChat.tsx`).

pub mod host;
pub mod keep;
pub mod memory;
pub mod prompts;
pub mod requests;
pub mod tools;

mod ground;
mod provenance;
mod voice;
mod research;
