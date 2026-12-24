//! What Relay reads to name what is critical first (`relay/critical.ts`),
//! beside the tray and the runtimes: the Drivers bot-hq cannot give a turn,
//! and a last restart that did not end as asked. Read only.

use super::error::AppError;
use crate::signaling::{SignalingBridge, Stuck};
use crate::storage::Storage;
use serde::Serialize;
use specta::Type;
use std::sync::Arc;

/// An open Driver session bot-hq cannot give a turn by itself now, as
/// `machine_state`'s `cannot_be_woken` lists its controllers.
#[derive(Debug, Clone, Serialize, Type, PartialEq)]
pub struct StuckDriverView {
    pub session_id: String,
    pub kind: Stuck,
    pub why: String,
}

#[tauri::command]
#[specta::specta]
pub async fn list_stuck_drivers(
    storage: tauri::State<'_, Arc<Storage>>,
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
) -> Result<Vec<StuckDriverView>, AppError> {
    let rows = bridge.stuck_drivers(&storage).await.map_err(|e| AppError::DbError(e.to_string()))?;
    Ok(rows.into_iter().map(|(session_id, kind, why)| StuckDriverView { session_id, kind, why }).collect())
}

/// The last restart, when it did not end with the asked build running.
#[derive(Debug, Clone, Serialize, Type, PartialEq)]
pub struct RestartTroubleView {
    pub at: String,
    pub what: String,
    /// bot-hq is short of something until a person acts; otherwise it went on
    /// as before.
    pub needs_you: bool,
}

#[tauri::command]
#[specta::specta]
pub async fn get_restart_trouble(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
) -> Result<Option<RestartTroubleView>, AppError> {
    #[cfg(unix)]
    if let Some(local) = bridge.data_dir().map(|d| d.join(".local")) {
        let read = tokio::task::spawn_blocking(move || {
            crate::restart::status::last_trouble(&local, crate::restart::launched_by().as_deref())
        });
        let trouble = read.await.map_err(anyhow::Error::from).and_then(|r| r);
        return Ok(trouble?.map(|t| RestartTroubleView { at: t.at, what: t.what, needs_you: t.needs_you }));
    }
    #[cfg(not(unix))]
    let _ = &bridge;
    Ok(None)
}
