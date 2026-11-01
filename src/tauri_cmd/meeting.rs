//! Session meeting commands (the voice meeting, slice 1).
//!
//! Thin wrappers over `meeting::MeetingRegistry` (the per-session serialized
//! owner) and `AppState::set_work_hold`, which writes the hold to disk before
//! it tells the activity tracker and the ring.

use crate::core::AppState as CoreAppState;
use crate::meeting::HoldView;
use crate::tauri_cmd::error::AppError;
use serde::Serialize;
use specta::Type;
use std::sync::Arc;

/// What the session view needs to draw the hold banner.
#[derive(Debug, Clone, Serialize, Type)]
pub struct MeetingHoldView {
    pub hold: HoldView,
    /// Participants still finishing a turn: a hold is "requested" until this
    /// empties, then "held".
    pub busy: Vec<String>,
    /// An approved gated command is still running (a hold cannot stop it).
    pub running_gate: bool,
}

async fn hold_view(core: &CoreAppState, session_id: &str) -> Result<MeetingHoldView, AppError> {
    let hold = core.meetings.hold_view(session_id).await.map_err(|e| AppError::Validation(format!("{e:#}")))?;
    let busy = core.bridge.busy_participants(session_id).await;
    let running_gate = core.bridge.has_running_gate(session_id);
    Ok(MeetingHoldView { hold, busy, running_gate })
}

/// The session's work hold, with what is still in flight.
#[tauri::command]
#[specta::specta]
pub async fn meeting_hold_get(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
) -> Result<MeetingHoldView, AppError> {
    hold_view(&core, &session_id).await
}

/// Hold or resume the session's work. `on = false` is the ONLY release: the
/// Resume work button calls it, and nothing else does.
#[tauri::command]
#[specta::specta]
pub async fn meeting_hold_set(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    on: bool,
) -> Result<MeetingHoldView, AppError> {
    core.set_work_hold(&session_id, on)
        .await
        .map_err(|e| AppError::Internal(format!("the work hold could not be saved: {e:#}")))?;
    hold_view(&core, &session_id).await
}
