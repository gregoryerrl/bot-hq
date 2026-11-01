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
    /// Set on a change the live session did not acknowledge in time: the
    /// hold state applies regardless (the tracker is authoritative), but a
    /// release's wake may not have arrived.
    pub warning: Option<String>,
}

async fn hold_view(core: &CoreAppState, session_id: &str) -> Result<MeetingHoldView, AppError> {
    let hold = core.meetings.hold_view(session_id).await.map_err(|e| AppError::Validation(format!("{e:#}")))?;
    let busy = core.bridge.busy_participants(session_id).await;
    let running_gate = core.bridge.has_running_gate(session_id);
    Ok(MeetingHoldView { hold, busy, running_gate, warning: None })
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
    let (_, delivery) = core
        .set_work_hold(&session_id, on)
        .await
        .map_err(|e| AppError::Internal(format!("the work hold could not be saved: {e:#}")))?;
    let mut view = hold_view(&core, &session_id).await?;
    view.warning = delivery_warning(on, delivery);
    Ok(view)
}

/// What the user should know when the live session did not take the change.
fn delivery_warning(on: bool, delivery: crate::signaling::WorkHoldDelivery) -> Option<String> {
    use crate::signaling::WorkHoldDelivery as D;
    match (delivery, on) {
        (D::Delivered | D::NoRing | D::Closed, _) => None,
        (D::TimedOut, false) => Some(
            "Work resumed, but the session did not take the wake in time; send a message to continue.".into(),
        ),
        (D::TimedOut, true) => Some(
            "Hold saved and in force, but the session did not acknowledge it in time.".into(),
        ),
    }
}
