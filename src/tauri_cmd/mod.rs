//! Tauri command layer. Each `#[tauri::command]` is a thin wrapper over
//! existing `SignalingBridge` / `Storage` methods — no business logic lives
//! here. Errors map to [`error::AppError`], a `Serialize + Type` enum the
//! frontend can match on via `tauri-specta`-generated TypeScript bindings.
//!
//! Commands are domain-grouped:
//! - [`sessions`] — session CRUD + lifecycle
//! - [`meeting`] — the session meeting (the voice meeting): its work hold
//! - [`messages`] — chronological chat fetch
//! - [`roles`] — Roles tab: role templates + their default model (rc3 D8)
//! - [`models`] — saved-model registry + default-model app setting
//! - [`native`] — native tasks: a project's tasks, their sessions and views (the planner)
//! - [`native_driver`] — a project's Driver: a message for it, what was said, Codex's requests to the user
//! - [`cl`] — Context Library index + folder search, audit, rescan
//! - [`claude_config`] — Claude Config surface (global + per-role overrides)
//! - [`tray`] — the pending tray: questions, approvals, resolve, staged responses
//! - [`files`] — the viewer's contained file read (`read_workspace_file`)
//! - [`docs`] — session documents (IPAV tabs)
//! - [`policy`] — session/global/project policy get + set
//! - [`tool_gate`] — global + per-session Tool Gate keyword lists
//! - [`plugins`] — plugin install/enable/disable
//! - [`updates`] — GitHub-release update check (check-and-notify)
//! - [`terminal`] — the session terminal (PTY) commands
//! - [`feedback`] — agent feedback rows
//! - [`findings`] — the reviewer's findings (EYES sign-off gate)
//! - [`plugin_api`] — the plugin runtime's single enforcement point
//! - [`screenshot`] — webview capture helpers (no commands of its own)
//! - [`error`] — the shared [`error::AppError`] type
//!
//! `tauri_specta_gen::builder()` wires the full set into the Tauri builder's
//! invoke handler at startup (`main.rs`).

pub mod claude_config;
pub mod cl;
pub mod docs;
pub mod error;
pub mod feedback;
pub mod files;
pub mod findings;
pub mod meeting;
pub mod menu_bar;
pub mod messages;
pub mod models;
pub mod native;
pub mod native_driver;
pub mod notifications;
pub mod participant_changes;
pub mod plugin_api;
pub mod plugins;
pub mod policy;
pub mod roles;
pub mod screenshot;
pub mod sessions;
pub mod terminal;
pub mod tool_gate;
pub mod tray;
pub mod telemetry;
pub mod updates;

pub use error::AppError;
