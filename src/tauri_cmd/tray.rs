//! Pending choice / question commands.

use crate::core::state::StagedResponse;
use crate::core::AppState as CoreAppState;
use crate::signaling::{HaltDriver, SignalingBridge};
use crate::tauri_cmd::error::AppError;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::sync::Arc;

/// Outcome of resolving a choice. `NeedsStaleConfirm` means the pick would run a
/// gated command whose requesting agent has moved on (client timeout / restart)
/// — nothing ran; the UI must confirm (the command may be invalid/destructive
/// against a changed repo) and re-call with `confirm_stale = true`.
#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResolveResult {
    Resolved,
    NeedsStaleConfirm {
        command: String,
        asked_at: Option<String>,
    },
}

#[tauri::command]
#[specta::specta]
pub async fn resolve_choice(
    core: tauri::State<'_, Arc<CoreAppState>>,
    choice_id: String,
    picked: String,
    confirm_stale: bool,
) -> Result<ResolveResult, AppError> {
    let _admission = core.bridge.restart_barrier.admit()?;
    use crate::signaling::ResolveOutcome;
    let outcome = core.resolve_choice(&choice_id, picked, confirm_stale).await?;
    Ok(match outcome {
        ResolveOutcome::StaleGateNeedsConfirm { command, asked_at } => {
            ResolveResult::NeedsStaleConfirm { command, asked_at }
        }
        _ => ResolveResult::Resolved,
    })
}

/// The session's declared halt (rc3 D35) — a SESSION state, never a tray row.
/// `None` = not halted. One slot by construction; the freshest declaration is
/// the one the user reads.
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct SessionHaltView {
    pub declared_by: String,
    pub reason: String,
    pub declared_at: String,
    /// A TEMPORARY halt's wake instant (RFC3339-Z; round 12) — the banner
    /// counts down to it. `None` = an ordinary halt, until the user's message.
    pub wake_at: Option<String>,
    /// As in [`OpenSessionHalt`].
    pub at_rest: bool,
    /// Whose move it is, when not the user's (`bridge.halt_drivers`).
    pub driver: Option<HaltDriver>,
}

#[tauri::command]
#[specta::specta]
pub async fn get_session_halt(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    session_id: String,
) -> Result<Option<SessionHaltView>, AppError> {
    let Some(storage) = bridge.storage_handle().await else {
        return Ok(None);
    };
    let Some((declared_by, reason, declared_at)) = storage.session_halt(&session_id).await? else {
        return Ok(None);
    };
    let wake_at = storage.session_halt_wake_at(&session_id).await?;
    let driver = bridge.halt_drivers(&storage, &[(&session_id, &declared_by)]).await?.pop().flatten();
    Ok(Some(SessionHaltView {
        at_rest: crate::core::sequencer::halt_is_at_rest(&declared_by, &reason),
        declared_by,
        reason,
        declared_at,
        wake_at,
        driver,
    }))
}

/// One open session's halt, for the cross-session surfaces — the dashboard
/// cards and the header bell (the user, 2026-09-25: a halted session showed
/// "your move" on neither).
#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct OpenSessionHalt {
    pub session_id: String,
    pub declared_by: String,
    pub reason: String,
    pub declared_at: String,
    /// Set for a TEMPORARY halt: the instant the host wakes the declarer.
    pub wake_at: Option<String>,
    /// The ring stopped by itself and nobody asked anything: consensus, a full
    /// lap of passes, or the round cap (`core::sequencer::halt_is_at_rest`).
    pub at_rest: bool,
    /// Whose move it is, when not the user's (`bridge.halt_drivers`).
    pub driver: Option<HaltDriver>,
}

#[tauri::command]
#[specta::specta]
pub async fn list_session_halts(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
) -> Result<Vec<OpenSessionHalt>, AppError> {
    let Some(storage) = bridge.storage_handle().await else {
        return Ok(Vec::new());
    };
    let halts = storage.open_session_halts().await?;
    let whose: Vec<(&str, &str)> = halts.iter().map(|(session, by, ..)| (session.as_str(), by.as_str())).collect();
    let drivers = bridge.halt_drivers(&storage, &whose).await?;
    Ok(halts
        .into_iter()
        .zip(drivers)
        .map(|((session_id, declared_by, reason, declared_at, wake_at), driver)| OpenSessionHalt {
            at_rest: crate::core::sequencer::halt_is_at_rest(&declared_by, &reason),
            session_id,
            declared_by,
            reason,
            declared_at,
            wake_at,
            driver,
        })
        .collect())
}

/// One staged tray pick, as the composer's Send hands it over (rc3 D34).
#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct StagedPick {
    pub choice_id: String,
    pub picked: String,
}

/// **The composer's Send when tray picks are staged (rc3 D34):** the typed
/// message plus every staged answer, delivered as ONE user response. Answers
/// record first, the message posts last (framing the turn), and exactly one
/// ring release fires. `text` may be empty when at least one pick is staged —
/// answering without commentary is a complete response.
#[tauri::command]
#[specta::specta]
pub async fn send_user_response(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    text: String,
    picks: Vec<StagedPick>,
) -> Result<(), AppError> {
    send_user_response_from_window(&core, &session_id, &text, picks).await
}

pub(crate) async fn send_user_response_from_window(
    core: &CoreAppState, session_id: &str, text: &str, picks: Vec<StagedPick>,
) -> Result<(), AppError> {
    let _admission = core.bridge.restart_barrier.admit()?;
    // Startup BEFORE any pick resolves (EYES U2): the picks record first and
    // the message posts last, so a send that failed on a dormant session
    // would already have applied its answers. Idempotent; refuses a closed row.
    core.ensure_session_started(session_id).await?;
    core.send_user_response(
        session_id,
        text,
        picks.into_iter().map(|p| (p.choice_id, p.picked)).collect(),
        // The user pressed Send — the immediate path, which preempts. The other
        // caller is `deliver_staged`, and it passes `Staged`.
        crate::core::state::UserSend::Typed,
    )
    .await?;
    Ok(())
}

/// The staged response, as the frontend rehydrates it after a reload.
#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct StagedResponseView {
    // Which staging it is, for a page that hands back what it read; without
    // it the slot is held against the text and the picks.
    #[serde(default)]
    pub id: Option<String>,
    pub text: String,
    pub picks: Vec<StagedPick>,
}

/// What a page last read from the slot, handed back with a change of it;
/// `held: null` is an empty slot.
#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct StagedRead {
    pub held: Option<StagedResponseView>,
}

impl StagedRead {
    fn held(self) -> Option<StagedResponse> {
        self.held.map(|v| StagedResponse {
            id: v.id,
            pick_since: Default::default(),
            text: v.text,
            picks: v.picks.into_iter().map(|p| (p.choice_id, p.picked)).collect(),
        })
    }
}

/// **Stage a response for boundary delivery** (the Stage toggle,
/// 2026-08-15): the message + currently staged tray picks are held by the
/// backend and delivered as one ordinary user response at the ring's next
/// turn boundary — never mid-turn, never superseding the holder. Pause
/// stays the only interrupt. Re-staging replaces the previous stage; with
/// `read`, only one that still stands as it was read.
#[tauri::command]
#[specta::specta]
pub async fn stage_user_response(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    text: String,
    picks: Vec<StagedPick>,
    read: Option<StagedRead>,
) -> Result<(), AppError> {
    let _admission = core.bridge.restart_barrier.admit()?;
    core.stage_user_response(
        &session_id,
        &text,
        picks.into_iter().map(|p| (p.choice_id, p.picked)).collect(),
        read.map(StagedRead::held),
    )
    .await
    .map_err(|e| AppError::Validation(e.to_string()))
}

/// Un-toggle Stage: the message returns to the (editable) box; nothing
/// delivers. `read` as in [`stage_user_response`].
#[tauri::command]
#[specta::specta]
pub async fn unstage_user_response(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
    read: Option<StagedRead>,
) -> Result<(), AppError> {
    let _admission = core.bridge.restart_barrier.admit()?;
    core.unstage_user_response(&session_id, read.map(StagedRead::held))
        .await
        .map_err(|e| AppError::Validation(e.to_string()))
}

/// The currently staged response, if any — `null` when nothing is staged.
#[tauri::command]
#[specta::specta]
pub async fn get_staged_response(
    core: tauri::State<'_, Arc<CoreAppState>>,
    session_id: String,
) -> Result<Option<StagedResponseView>, AppError> {
    Ok(core.staged_response(&session_id).await.map(StagedResponseView::from))
}

impl From<StagedResponse> for StagedResponseView {
    fn from(StagedResponse { id, text, picks, .. }: StagedResponse) -> Self {
        let picks = picks.into_iter().map(|(choice_id, picked)| StagedPick { choice_id, picked }).collect();
        Self { id, text, picks }
    }
}

/// One durable `session_tray` row, projected for the session-view Tray tab.
/// Unlike the live in-memory pending view (`list_pending_choices`), this
/// surfaces every tray item for the session — pending AND resolved history —
/// so the tab shows what accumulated even across restarts.
#[derive(Debug, Clone, Serialize, Deserialize, Type, PartialEq)]
pub struct SessionTrayView {
    pub id: i64,
    pub session_id: String,
    pub choice_id: String,
    pub agent: String,
    pub kind: String,
    pub prompt: String,
    pub options: Vec<String>,
    pub status: String,
    pub picked_option: Option<String>,
    /// The gated command (action_gate / ToolBlocklist approvals); null otherwise.
    pub command_text: Option<String>,
    pub asked_at: String,
    pub answered_at: Option<String>,
    /// Why the parking agent marked this gate URGENT (feedback #52): the
    /// card shows it, the session tile turns red, and the OS notification
    /// fires even while bot-hq is focused, again every ten minutes until the
    /// gate is answered (at most six times). Null for an ordinary gate.
    pub urgent_reason: Option<String>,
    /// Why only the user in person may answer this card (0121): the card shows
    /// it, a controller's answer is refused, and the window takes no scripted
    /// press for one. Null for a card a controller may answer.
    pub user_only_reason: Option<String>,
    /// The run window (feedback #66a): the command runs no earlier than
    /// `run_not_before` and is refused after `run_not_after` (RFC3339 UTC).
    /// Null for a gate that runs at approval.
    pub run_not_before: Option<String>,
    pub run_not_after: Option<String>,
    /// True while an approved, windowed command still waits for its window to
    /// open — the scheduled strip shows it with a Cancel. False once it ran,
    /// was refused or was cancelled.
    pub scheduled: bool,
    /// The gate in front of a scheduled one, by the start of its id: gates of
    /// one working folder run one after another (feedback #252). Null when it
    /// can start as its window opens.
    pub waits_behind: Option<String>,
    /// True when this is a PENDING gated command whose requesting agent has moved
    /// on (client timeout / restart) — approving runs the command blind, so the
    /// UI warns + requires confirm. Computed at list time from the live in-memory
    /// pending map (false from the bare `From` conversion; the list commands set it).
    pub stale: bool,
    /// How an APPROVED gate's run ended (feedback #104): the command's exit
    /// code once it ran (124 = bot-hq's timeout), or why the run was refused
    /// (its body changed, its window passed). Both null while it has not run
    /// yet, and on rows from before 0085/0087. The chat's gate chip reads
    /// these so "approved" is never shown over a run that failed.
    pub exit_code: Option<i64>,
    pub run_refusal: Option<String>,
    /// The reviewer's read as data (0117, feedback #143): `reviewed`,
    /// `skipped`, `queued_for_review`, `not_applicable` (a push gate, a
    /// question) or `unrecorded` — derived by `storage::review_state`, the
    /// same derivation the controller's `choice` explanation uses. The card
    /// renders a line from it; `unrecorded` renders nothing (an unrecorded
    /// read is not an unreviewed card).
    pub review_state: String,
    pub reviewed_by: Option<String>,
    pub reviewed_at: Option<String>,
    /// On a PENDING gate with no read of its own: the read an earlier,
    /// identical gate of the session had (feedback #256). Set by the list
    /// commands; the row stays `unrecorded`.
    pub earlier_read: Option<crate::storage::EarlierRead>,
    /// Who answered an ANSWERED row — "the user", or "<slug> of <session>
    /// (delegated controller)" — from the same derivation the controller's
    /// `choice` read uses (`storage::tray_decider`). Null on a row nobody
    /// answered, and when the decider is unknown (then
    /// `decided_by_unknown` says why — never read as the user).
    pub decided_by: Option<String>,
    pub decided_by_unknown: Option<String>,
    /// What Drivers would pick on this PENDING card and why (`app_control
    /// note`): for the user to read, never a selected option. Set by the list
    /// commands.
    pub notes: Vec<crate::storage::CardNote>,
    // A Driver's explanation, separate from the pick the asker received.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_why: Option<String>,
}

/// The rows as the window lists them: how old a gate is, and what Drivers
/// noted on the cards that wait. A card is shown without its notes rather than
/// not at all when they cannot be read.
async fn tray_views(
    bridge: &SignalingBridge,
    rows: Vec<crate::storage::SessionTrayEntry>,
    session_id: Option<&str>,
) -> Vec<SessionTrayView> {
    let storage = bridge.storage_handle().await;
    let mut notes = match &storage {
        Some(storage) if rows.iter().any(|r| r.status == "pending") => {
            storage.card_notes_pending(session_id).await.unwrap_or_else(|e| {
                tracing::warn!(error = %e, "the notes on open cards could not be read");
                Vec::new()
            })
        }
        _ => Vec::new(),
    };
    let mut views = Vec::with_capacity(rows.len());
    for e in rows {
        let reads = e.status == "pending" && crate::storage::review_state(&e) == crate::storage::ReviewState::Unrecorded;
        let behind = if crate::signaling::is_scheduled(&e) { bridge.gate_waits_behind(&e).await } else { None };
        let mut view = SessionTrayView::from(e).with_staleness();
        view.waits_behind = behind;
        view.notes = notes.extract_if(.., |n| n.choice_id == view.choice_id).collect();
        if let (true, Some(storage)) = (reads, &storage) {
            view.earlier_read = storage.earlier_read(&view.choice_id).await.unwrap_or_else(|e| {
                tracing::warn!(error = %e, "what was read before an open gate could not be read");
                None
            });
        }
        views.push(view);
    }
    views
}

impl From<crate::storage::SessionTrayEntry> for SessionTrayView {
    fn from(e: crate::storage::SessionTrayEntry) -> Self {
        let options = e.options().unwrap_or_default();
        let withdrawal = e.withdrawal();
        let scheduled = crate::signaling::is_scheduled(&e);
        let review_state = crate::storage::review_state(&e).as_str().to_string();
        let (decided_by, decided_by_unknown) =
            match crate::storage::tray_decider(&e.status, Ok(Some(e.decision_actor_json.clone()))) {
                None => (None, None),
                Some(Ok(by)) => (Some(by), None),
                Some(Err(why)) => (None, Some(why)),
            };
        let answer_why = decided_by.as_ref().and_then(|_| {
            let actor: serde_json::Value = serde_json::from_str(e.decision_actor_json.as_deref()?).ok()?;
            Some(actor.get("why")?.as_str()?.to_owned())
        });
        Self {
            id: e.id,
            session_id: e.session_id,
            choice_id: e.choice_id,
            agent: e.agent,
            kind: e.kind,
            prompt: e.prompt,
            options,
            status: e.status,
            picked_option: withdrawal.or(e.picked_option),
            command_text: e.command_text,
            asked_at: e.asked_at,
            answered_at: e.answered_at,
            scheduled,
            waits_behind: None,
            urgent_reason: e.urgent_reason,
            user_only_reason: e.user_only_reason,
            run_not_before: e.run_not_before,
            run_not_after: e.run_not_after,
            stale: false,
            exit_code: e.exit_code,
            run_refusal: e.run_refusal,
            review_state,
            reviewed_by: e.reviewed_by,
            reviewed_at: e.reviewed_at,
            earlier_read: None,
            decided_by,
            decided_by_unknown,
            answer_why,
            notes: Vec::new(),
        }
    }
}

impl SessionTrayView {
    /// Set `stale` for a pending gated-command row: true when the prompt is
    /// older than the stale-gate window. Age-based, not receiver-based —
    /// action_gate parks immediately, so no gate ever has a live-waiting
    /// receiver and the old liveness key marked every pending gate stale.
    fn with_staleness(mut self) -> Self {
        use crate::signaling::{gate_age_secs, STALE_GATE_MAX_AGE_SECS};
        // `is_none_or`, not `!…is_some_and`: an UNPARSEABLE `asked_at` reads as
        // stale, which is the deliberate side to fail on — a row whose age
        // cannot be established gets the confirm step rather than one-click
        // approval. The double negative said the same thing and hid it.
        self.stale = self.status == "pending"
            && self.command_text.is_some()
            && gate_age_secs(&self.asked_at).is_none_or(|a| a > STALE_GATE_MAX_AGE_SECS);
        self
    }
}

/// The user's Cancel on a scheduled gate (feedback #66a): an approved,
/// windowed command that has not run yet will not run. Errs when the gate is
/// not scheduled any more.
#[tauri::command]
#[specta::specta]
pub async fn cancel_scheduled_gate(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    choice_id: String,
) -> Result<String, AppError> {
    Ok(bridge.cancel_scheduled_gate(&choice_id).await?)
}

/// Every session's approved gates still waiting for their window, for Relay's
/// Control pane: a session's own page reads them out of its tray.
#[tauri::command]
#[specta::specta]
pub async fn list_scheduled_gates(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
) -> Result<Vec<SessionTrayView>, AppError> {
    let rows = bridge.scheduled_gates().await?;
    Ok(tray_views(&bridge, rows, None).await)
}

/// All tray rows for a session, oldest-first (the Tab filters/render decide
/// what to show). Reads the durable table via the bridge, so it survives
/// restarts and includes resolved history.
#[tauri::command]
#[specta::specta]
pub async fn list_session_tray(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    session_id: String,
) -> Result<Vec<SessionTrayView>, AppError> {
    let rows = bridge.list_questions_for_session(&session_id).await?;
    Ok(tray_views(&bridge, rows, Some(&session_id)).await)
}

/// All pending tray rows for OPEN sessions across the whole app — powers the
/// header notifier's per-session "needs your input [N]" counts. Durable, so it
/// survives a restart (unlike the in-memory `list_pending_choices`). Closed
/// sessions are excluded so dead-session pending isn't
/// surfaced as noise.
#[tauri::command]
#[specta::specta]
pub async fn list_pending_tray(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
) -> Result<Vec<SessionTrayView>, AppError> {
    let rows = bridge.list_pending_tray_open().await?;
    Ok(tray_views(&bridge, rows, None).await)
}

/// Discard a tray row from the UI without answering it — the user's bin for
/// stale questions they no longer want to answer.
///
/// Deliberately NOT `resolve_choice` with some sentinel pick: nothing is
/// delivered to the agent. Since `ask_user_choice` / `action_gate` /
/// `request_approval` all PARK, the requesting agent already holds its ack and
/// is not awaiting a value, so dropping the row tells it nothing and costs it
/// nothing.
///
/// The one caller that genuinely does await in-band is the pre-push git hook
/// (`signaling::server::handle_pre_push` → the BLOCKING `request_approval`).
/// Discarding that row drops the parked oneshot, its await returns a cancel
/// error, and `handle_pre_push` takes its `Err` branch → `approved = false`.
/// So a discarded push gate DENIES the push; it never hangs.
///
/// Returns true if a pending row was actually discarded, false if the id was
/// unknown or already resolved.
#[tauri::command]
#[specta::specta]
pub async fn discard_choice(
    bridge: tauri::State<'_, Arc<SignalingBridge>>,
    choice_id: String,
) -> Result<bool, AppError> {
    Ok(bridge.withdraw_question(&choice_id, None).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The page hands back the object it was given: which staging it read goes
    /// with it. One from before the field names none.
    #[test]
    fn a_staged_response_comes_back_from_the_page_as_the_one_it_was() {
        let held = StagedResponse {
            id: Some("s-1".into()),
            pick_since: Default::default(),
            text: "words".into(),
            picks: vec![("c-1".into(), "Yes".into())],
        };
        let page = serde_json::json!({ "held": StagedResponseView::from(held.clone()) });
        assert_eq!(serde_json::from_value::<StagedRead>(page).unwrap().held(), Some(held));
        let old = serde_json::json!({ "held": { "text": "words", "picks": [] } });
        assert_eq!(serde_json::from_value::<StagedRead>(old).unwrap().held().unwrap().id, None);
        let empty = serde_json::json!({ "held": null });
        assert_eq!(serde_json::from_value::<StagedRead>(empty).unwrap().held(), None);
    }

    /// A tray row with the given `asked_at`, pending and gated — the only shape
    /// `with_staleness` acts on.
    fn pending_gate_asked_at(asked_at: &str) -> SessionTrayView {
        SessionTrayView {
            id: 1,
            session_id: "s1".into(),
            choice_id: "c1".into(),
            agent: "hands".into(),
            kind: "gate".into(),
            prompt: "run it?".into(),
            options: vec!["Approve".into(), "Reject".into()],
            status: "pending".into(),
            picked_option: None,
            command_text: Some("git push".into()),
            asked_at: asked_at.into(),
            answered_at: None,
            urgent_reason: None,
            user_only_reason: None,
            run_not_before: None,
            run_not_after: None,
            scheduled: false,
            waits_behind: None,
            stale: false,
            exit_code: None,
            run_refusal: None,
            review_state: "unrecorded".into(),
            reviewed_by: None,
            reviewed_at: None,
            earlier_read: None,
            decided_by: None,
            decided_by_unknown: None,
            answer_why: None,
            notes: Vec::new(),
        }
    }

    /// **An `asked_at` that cannot be parsed marks the gate STALE**, so the user
    /// gets the confirm step instead of one-click approve.
    ///
    /// Found by mutation during the round-3 audit, and it is the reason this
    /// test exists at all: the predicate is
    /// `gate_age_secs(..).is_none_or(|a| a > MAX)`, and swapping `is_none_or`
    /// for `is_some_and` left the whole suite green. Those two differ on
    /// **exactly one input** — the unparseable timestamp — so every other case
    /// was pinned and this one was pinned by nothing. Which way it fails is a
    /// safety choice (a row whose age is unknowable is not a row to wave
    /// through), and a safety choice with no test is a comment.
    ///
    /// The three rows below are one per branch of that predicate, so a flip in
    /// either direction goes red rather than only the unparseable one.
    #[test]
    fn a_gate_whose_age_cannot_be_read_is_stale() {
        assert!(
            pending_gate_asked_at("not a timestamp").with_staleness().stale,
            "an unparseable asked_at must fail towards the confirm step"
        );
        assert!(
            pending_gate_asked_at("2020-01-01T00:00:00Z").with_staleness().stale,
            "an ancient gate is stale"
        );
        assert!(
            !pending_gate_asked_at(&crate::storage::now_utc()).with_staleness().stale,
            "a gate parked just now is not stale"
        );
    }

    #[tokio::test]
    async fn discard_drops_the_row_without_answering_the_agent() {
        // The user's trash button must not look like an answer. A parked
        // question's agent already has its ack, so discarding delivers nothing
        // TO THE AGENT: no pick is recorded and no user row is written. What a
        // discard DOES emit (round 12) is the UI-only `ChoiceResolved` with the
        // `(withdrawn)` marker — the same event the supersede paths send with
        // `(superseded)` — because `session:choice_resolved` is what refreshes
        // the bell and the dashboard badges (`Providers.tsx` → TRAY_KEYS);
        // without it a discarded question stayed counted until the next
        // unrelated tray event. Nothing in core or the agent path consumes that
        // event, so it cannot read as an answer.
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();

        let ack = bridge
            .ask_user_choice(
                "s1".into(),
                "hands".into(),
                "pick".into(),
                vec!["Yes".into(), "No".into()],
            )
            .await
            .unwrap();
        let cid = serde_json::from_str::<serde_json::Value>(&ack).unwrap()["choice_id"]
            .as_str()
            .unwrap()
            .to_string();

        let mut sub = bridge.subscribe();
        assert!(bridge.withdraw_question(&cid, None).await, "row was pending");

        // The only event a discard emits is the UI refresh carrying the
        // withdrawn marker — never a pick.
        let mut events = Vec::new();
        while let Ok(ev) = sub.try_recv() {
            events.push(ev);
        }
        assert_eq!(events.len(), 1, "exactly the UI refresh: {events:?}");
        match &events[0] {
            crate::signaling::SignalingEvent::ChoiceResolved { choice_id, picked, .. } => {
                assert_eq!(choice_id, &cid);
                assert_eq!(picked, "(withdrawn)", "a marker, not a pick");
            }
            other => panic!("discard emits the UI refresh only, got {other:?}"),
        }
        let rows = bridge.list_questions_for_session("s1").await.unwrap();
        let row = rows.iter().find(|r| r.choice_id == cid).expect("row exists");
        assert_eq!(row.status, "withdrawn");
        // The reason now occupies the same column as a queued withdrawal.
        // It is neither a choice of an option nor a human answer.
        let reason = row.withdrawal().unwrap();
        assert!(reason.ends_with(" by the window: Discard"), "{reason}");
        assert_eq!(row.picked_option.as_deref(), Some(reason.as_str()));
        assert!(!row.options().unwrap().contains(&reason));
        let shown = SessionTrayView::from(row.clone());
        assert!(shown.answered_at.is_none() && shown.decided_by.is_none());
    }

    #[tokio::test]
    async fn discard_of_an_unknown_id_is_false_not_an_error() {
        let bridge = SignalingBridge::new();
        assert!(!bridge.withdraw_question("nope", None).await);
    }

    #[test]
    fn tray_view_decodes_options_and_keeps_command() {
        let entry = crate::storage::SessionTrayEntry {
            close_archive: false,
            id: 1,
            session_id: "s".into(),
            choice_id: "c".into(),
            agent: "hands".into(),
            kind: "choice".into(),
            prompt: "Run gated command?".into(),
            options_json: Some(r#"["Approve","Reject"]"#.into()),
            status: "pending".into(),
            picked_option: None,
            asked_at: "t0".into(),
            answered_at: None,
            supersedes_id: None,
            command_text: Some("gh api user".into()),
            body_row_id: None,
            body_sha256: None,
            run_refusal: None,
            result_row_id: None,
            exit_code: None,
            ran_ms: None,
            live_body_sha256: None,
            exec_kind: None,
            run_timeout_secs: None,
            pinned_scripts: None,
            urgent_reason: Some("prod budget overrun".into()),
            user_only_reason: Some("it moves money".into()),
            run_not_before: Some("2026-10-13T01:18:00.000Z".into()),
            run_not_after: Some("2026-10-13T01:24:00.000Z".into()),
            run_started_at: None,
            approval_required: true,
            reviewed_at: None,
            reviewed_by: None,
            decision_actor_json: None,
        };
        let view: SessionTrayView = entry.into();
        assert_eq!(view.urgent_reason.as_deref(), Some("prod budget overrun"));
        assert_eq!(view.user_only_reason.as_deref(), Some("it moves money"));
        assert_eq!(view.run_not_before.as_deref(), Some("2026-10-13T01:18:00.000Z"));
        assert!(!view.scheduled, "pending, not approved: nothing scheduled");
        assert_eq!(view.options, vec!["Approve", "Reject"]);
        assert_eq!(view.command_text.as_deref(), Some("gh api user"));
        assert_eq!(view.status, "pending");
        assert_eq!(view.kind, "choice");
        assert_eq!((view.decided_by, view.decided_by_unknown), (None, None), "nobody decided a pending row");
    }

    /// Relay's Answered ledger: the view names the decider exactly as the
    /// controller's `choice` read does, and an unknown decider stays unknown.
    #[tokio::test]
    async fn tray_view_names_who_answered() {
        let s = crate::storage::Storage::memory().await.unwrap();
        s.create_session("s", "who", None).await.unwrap();
        let gate = ["Approve".to_string(), "Reject".to_string()];
        for id in ["user", "ctl", "bad"] {
            s.insert_tray_entry("s", id, "hands", crate::storage::QuestionKind::Approval, "Run?", Some(&gate), None, Some("true")).await.unwrap();
            s.answer_tray_entry(id, "Reject — not now").await.unwrap();
        }
        sqlx::query("UPDATE session_tray SET decision_actor_json = ? WHERE choice_id = 'ctl'")
            .bind(r#"{"slug":"driver","session_id":"s-ctl","why":"reviewed the change"}"#).execute(s.pool()).await.unwrap();
        sqlx::query("UPDATE session_tray SET decision_actor_json = '{}' WHERE choice_id = 'bad'").execute(s.pool()).await.unwrap();
        let views: Vec<SessionTrayView> = s.tray_entries_for_session("s").await.unwrap().into_iter().map(SessionTrayView::from).collect();
        let by = |id: &str| views.iter().find(|v| v.choice_id == id).map(|v| (v.decided_by.clone(), v.decided_by_unknown.is_some())).unwrap();
        assert_eq!(by("user"), (Some("the user".into()), false));
        assert_eq!(by("ctl"), (Some("driver of s-ctl (delegated controller)".into()), false));
        let card = views.iter().find(|v| v.choice_id == "ctl").unwrap();
        assert_eq!(card.answer_why.as_deref(), Some("reviewed the change"));
        assert_eq!(card.picked_option.as_deref(), Some("Reject — not now"));
        assert!(views.iter().filter(|v| v.choice_id != "ctl").all(|v| v.answer_why.is_none()));
        assert_eq!(by("bad"), (None, true), "an unreadable actor is unknown, never the user");
    }
}
