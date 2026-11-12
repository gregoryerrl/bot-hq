//! Terminal subtab commands: per-session PTY open / input / resize.
//!
//! Thin wrappers over `core::TerminalRegistry` (`src/core/terminal.rs`).
//! Output does NOT flow through commands — the PTY reader emits coalesced
//! `terminal:output` events (base64 chunks) the frontend subscribes to;
//! `terminal_open` returns the scrollback snapshot for replay-on-mount.
//!
//! The snapshot and the events are places in one stream: a snapshot says
//! where it ends (`end`), an event where it begins (`start`), and both say
//! which terminal they are of (`terminal`). A window drops what its snapshot
//! holds already, and reads the terminal anew (`terminal_snapshot`) when a
//! piece is missing.

use crate::core::AppState as CoreAppState;
use crate::tauri_cmd::error::AppError;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct TerminalOpenView {
    /// Base64 of the retained scrollback — replayed into xterm on mount so a
    /// re-opened tab (or re-opened session view) shows recent history.
    pub snapshot_b64: String,
    pub cols: u16,
    pub rows: u16,
    /// Where the snapshot ends in the terminal's output: the count of bytes
    /// a `terminal:output` event's `start` is given in. Output that begins
    /// before it is in the snapshot up to here.
    pub end: u64,
    /// Which terminal this is, among all the app has made in this run. A
    /// terminal that takes another's place under the same key has a greater
    /// number and counts its output from 0 again.
    pub terminal: u64,
}

impl From<crate::core::terminal::Shown> for TerminalOpenView {
    fn from(shown: crate::core::terminal::Shown) -> Self {
        Self {
            snapshot_b64: base64::engine::general_purpose::STANDARD.encode(shown.snapshot),
            cols: shown.cols,
            rows: shown.rows,
            end: shown.end,
            terminal: shown.terminal,
        }
    }
}

/// Ensure the session's shell is running (spawning it in the session's
/// working repo on first open) and return the replay snapshot + geometry.
#[tauri::command]
#[specta::specta]
pub async fn terminal_open(
    app: tauri::AppHandle,
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
) -> Result<TerminalOpenView, AppError> {
    let cwd = core
        .storage
        .get_session(&session_id)
        .await?
        .ok_or_else(|| AppError::NotFound(format!("session {session_id}")))?
        .working_repo_path
        .map(std::path::PathBuf::from);
    let term = core
        .terminals
        .ensure(&session_id, cwd, Some(app))
        .await?;
    Ok(term.shown().into())
}

/// The terminal that is kept under `session_id` (a session's id, or the key
/// of a task's own terminal), as it is now: what `terminal_open` answers
/// with, for a terminal that is there already. Nothing is made, started or
/// written to; a terminal whose program has ended is still read. A window
/// asks for this when a piece of the terminal's output did not reach it, and
/// shows the terminal anew from the answer.
#[tauri::command]
#[specta::specta]
pub async fn terminal_snapshot(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
) -> Result<TerminalOpenView, AppError> {
    let term = core
        .terminals
        .get_any(&session_id)
        .await
        .ok_or_else(|| AppError::NotFound(format!("no terminal for {session_id}")))?;
    Ok(term.shown().into())
}

/// Forward user keystrokes (xterm `onData` — UTF-8 text incl. escape
/// sequences) into the PTY. No-op error if the shell isn't running.
#[tauri::command]
#[specta::specta]
pub async fn terminal_input(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    data: String,
) -> Result<(), AppError> {
    let term = core
        .terminals
        .get_live(&session_id)
        .await
        .ok_or_else(|| AppError::NotFound(format!("no live terminal for {session_id}")))?;
    term.write_input(data.as_bytes())?;
    Ok(())
}

/// Propagate the frontend fit addon's geometry to the PTY.
#[tauri::command]
#[specta::specta]
pub async fn terminal_resize(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    cols: u16,
    rows: u16,
) -> Result<(), AppError> {
    let term = core
        .terminals
        .get_live(&session_id)
        .await
        .ok_or_else(|| AppError::NotFound(format!("no live terminal for {session_id}")))?;
    term.resize(cols, rows)?;
    Ok(())
}
