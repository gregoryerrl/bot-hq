//! Bridges MCP tool calls to the UI layer.
//!
//! The MCP HTTP handler invokes [`SignalingBridge::ask_user_choice`] /
//! [`SignalingBridge::mark_awaiting_user`]. Those calls fan out two ways:
//!
//! 1. A [`SignalingEvent`] is broadcast over `event_tx`; the UI subscribes and
//!    paints choice buttons or sets the awaiting-user flag.
//! 2. A `oneshot::Sender<String>` is parked in `pending`. For the blocking
//!    `request_approval`, the MCP handler awaits the matching
//!    `oneshot::Receiver` and the chosen option returns as the tool's value.
//!    For the non-blocking `ask_user_choice`, the handler returns a `{parked}`
//!    ack immediately and the user's pick is delivered out-of-band as a
//!    synthetic user message (not the tool's return value). The UI calls
//!    [`SignalingBridge::resolve_choice`] with the chosen option either way.
//!
//! The implementation is split across submodules — each owns one cohesive slice
//! of the bridge's surface and contributes its own `impl SignalingBridge` block:
//!
//! - [`tray`]         — user-blocking tools (ask/resolve/supersede/await/phase)
//! - [`action_gate`]  — Tool-Gate execute-on-approve (the `action_gate` tool)
//! - [`findings`]     — EYES-sign-off review findings + the commit gate
//! - [`cl_facade`]    — Context Library index/folder/rescan reads
//! - [`session_docs`] — per-session scratch documents
//! - [`util`]         — free helper functions

use crate::core::activity::ActivityTracker;
use crate::policy::{Policy, ViolationKind, ViolationsLog};
use crate::storage::row_begins::{CLOSE_RECAP_QUEUED, REVIEWER};
use crate::storage::{PersistedMessage, Storage};
use anyhow::Result;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use tokio::sync::{broadcast, oneshot, Mutex};

mod action_gate;
mod direct_commands;
pub(crate) mod application_control;
pub(crate) mod application_admin;
mod account_mask;
mod card_note;
mod compact_state;
mod driver_log;
pub(crate) mod control_claim;
pub(crate) mod control_events;
pub(crate) mod control_watches;
pub(crate) mod control_ci;
pub(crate) mod control_conditions;
mod control_halt;
mod say;
mod tell_driver;
pub(crate) mod control_since;
pub(crate) mod control_inbox;
mod control_deliver;
mod pressing_line;
pub mod control_hold;
mod native_control;
pub(crate) use native_control::task_drivers;
mod machine_state;
mod restart_control;
#[cfg(unix)]
mod restart_cut;
#[cfg(unix)]
mod restart_wakes;
#[cfg(unix)]
pub(crate) mod restart_worker;
pub(crate) mod peer_relay;
pub(crate) mod webview_lease;
pub use action_gate::{
    command_from_file, validate_run_timeout, validate_run_window, validate_urgent_reason, GateRequest,
    GATE_HISTORY_DEFAULT,
};
pub(crate) use action_gate::{AutoPublishPreparation, ParkOutcome, QUEUED_WHAT_NOW};
mod cl_facade;
mod cl_push;
pub use cl_push::{scan_then_push, LibraryPushKind, LibraryPushSeen, PushOutcome};
mod cl_refs;
mod cl_staleness;
pub use cl_staleness::RETIREMENT_MARKERS;
mod cl_write;
mod failing;
pub use failing::{FailingOn, TurnsFailing};
mod feedback;
mod findings;
mod gate_lines;
mod outward_body;
#[cfg(test)]
pub(crate) use outward_body::executed_scripts_split;
pub(crate) use outward_body::{commands_run, gate_surface, gh_api_read, help_pipe, is_gh_api_read, is_outward, GateSurface, GhApiGet, RunCommand, ShellKind, Word};
mod prod_read;
mod prompt_gate;
pub(crate) mod hook_answers;
pub(crate) use prompt_gate::PAUSED_ACTION_REFUSAL;
pub(crate) mod prod_read_configure;
mod readback;
mod refused_accounts;
mod review_reads;
pub use review_reads::TurnEnd;
mod session_docs;
pub(crate) mod refused_body;
pub(crate) use cl_facade::cl_index_page;
pub(crate) use session_docs::{
    add_doc_glimpse, doc_outline, doc_part, is_archive_slug, DocPart, DocRoom, DOC_LIST_NOTE, DOC_REPLY_BUDGET_BYTES,
};
mod tray;
mod turn_digest;
mod user_only;
pub(crate) use user_only::user_only_park;
pub use user_only::validate_user_only_reason;
pub use tray::{gate_age_secs, is_scheduled, temporary_halt_is, HaltWakeOutcome, Withdrawal, STALE_GATE_MAX_AGE_SECS};
pub(crate) use tray::StillValid;
mod util;

/// What `queue_close_card` did with an agent's close (feedback #73 (2)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseQueue {
    /// Queued for the reviewer's read (or the existing queued/pending card).
    Queued(String),
    /// No reviewer in the session: the caller parks the card directly.
    NoReviewer,
    /// The reviewer (slug) is Stalled/Dead and not recently active: the caller
    /// parks the card directly and says the review was skipped.
    ReviewerDown(String),
}

/// What an agent's close surfaces once (0081): `card` is the user-facing recap
/// on the close card; `detail` is the executor-facing material behind it (the
/// staleness sweep's hit list, the open advisories) — empty when there is none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CloseRecap {
    pub card: String,
    pub detail: String,
}

/// Clears a running-gate mark on drop (F9) — see
/// [`SignalingBridge::note_gate_running`].
pub struct RunningGateGuard {
    set: Arc<std::sync::Mutex<HashMap<(String, String), GateRunInfo>>>,
    key: (String, String),
}

/// When an approved gated command started, and the bound bot-hq runs it under
/// — what `gate_status` reports while it is executing (feedback #56: "RUNNING"
/// with no start and no elapsed time could not be told from a hang).
#[derive(Debug, Clone)]
pub struct GateRunInfo {
    pub started: std::time::Instant,
    /// The same instant as wall-clock UTC, for the reader.
    pub started_at: String,
    pub limit: std::time::Duration,
}

impl Drop for RunningGateGuard {
    fn drop(&mut self) {
        self.set.lock().unwrap_or_else(|p| p.into_inner()).remove(&self.key);
    }
}

/// Summary of a single `cl_rescan` pass.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ClRescanReport {
    /// Files newly discovered on disk and inserted into the index.
    pub added: Vec<String>,
    /// Existing index entries whose stored updated_at lagged disk mtime.
    pub touched: Vec<String>,
    /// Index entries pointing at files that no longer exist on disk.
    pub orphaned: Vec<String>,
    /// Index entries that already matched disk — nothing to do. The library's
    /// fs-watcher runs its own rescan within ~1 s of any edit, so after an
    /// edit the refreshed row is usually counted HERE, not in `touched`:
    /// empty lists plus a count mean "the index already matched", never "the
    /// edit went unseen" (feedback #20/#24).
    pub unchanged: usize,
}

/// What happened when a parked choice was resolved.
///
/// `Delivered` means a BLOCKING call (`request_approval`, the pre-push gate)
/// was still waiting and received the pick synchronously. `DeliveredOutOfBand`
/// is the normal outcome for every `ask_user_choice` (non-blocking since rc3
/// D35: the receiver is dropped at park time) and for any durable row whose
/// park predates a restart: the bridge persisted the answer as the user's row
/// in session storage. Gates carry their queued transition receipt; the caller
/// (`CoreAppState::resolve_choice`) notifies only answers still needing a wake.
/// The ring owns safe-boundary delivery — nothing is written to stdin here.
#[derive(Debug, Clone)]
pub enum ResolveOutcome {
    Delivered,
    DeliveredOutOfBand {
        session_id: String,
        /// What the answer SAYS — the composed replay text, before the phase
        /// envelope. Retained beside the receipt because it is meaningful even
        /// when nothing was recorded, and because it is what the composition
        /// tests assert on; when `receipt` is `Some` this is its `body()`.
        body: String,
        /// The row that authorizes wiring it, envelope included.
        ///
        /// `None` when the bridge had no storage or the insert failed. The
        /// caller then delivers nothing: B5 Task 2's invariant is that a
        /// message with no row does not reach an agent, and this is the one
        /// path where that changes behaviour — it used to wake the agent with
        /// text that existed nowhere else.
        receipt: Option<PersistedMessage>,
        /// The gate transition was queued to the ring. This says who owns
        /// scheduling/cleanup, not that a paused or busy ring already resumed.
        gate_notified: bool,
    },
    /// The pick would EXECUTE a gated command (action_gate / ToolBlocklist)
    /// whose requesting agent has moved on (client-side MCP timeout / restart),
    /// and the caller did not pass `confirm_stale`. NOTHING was flipped or
    /// executed — the command may now be invalid or destructive against a
    /// changed repo, so the UI must confirm and re-resolve with
    /// `confirm_stale = true`. Reject / non-executing picks never reach here.
    StaleGateNeedsConfirm {
        command: String,
        asked_at: Option<String>,
    },
}

/// Proof of the exact credential authenticated at HTTP ingress. It cannot be
/// used as a bearer token, and debug output never exposes its digest.
#[derive(Clone)]
pub(crate) struct McpTokenProof([u8; 32]);
impl std::fmt::Debug for McpTokenProof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("McpTokenProof(..)") }
}

/// What happened to a FOR YOU document ([`SignalingEvent::UserActionChanged`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserActionChange {
    /// Written, replaced or edited, and marked.
    Written,
    /// Its writer took the mark back (`kind: "none"`); the document stays.
    Retired,
    /// A Driver took one item off the list, or the user put it back.
    Settled { source: String, why: String },
    Restored,
    /// The user marked it done, or took that back.
    Done,
    NotDone,
}

/// What a [`SignalingEvent::ChoiceResolved`] is about. The window refreshes on
/// each; the control-event journal tells controllers of all but `Unanswered`.
/// It goes by this and not by what the card and the session say when it gets
/// to the event, which can be later. `halted_by`: who had declared the
/// session's halt when that was written, if it was halted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChoiceEnd {
    Answered { halted_by: Option<String> },
    /// The user cancelled its scheduled run.
    Cancelled { halted_by: Option<String> },
    /// Withdrawn, or replaced by another card.
    Retired,
    /// Nobody answered: bot-hq started or finished its run, or it was settled
    /// before.
    Unanswered,
}

#[derive(Debug, Clone)]
pub enum SignalingEvent {
    RingRecovered { session_id: String, slug: String, notice_id: Option<i64>, reason: String },
    /// A `user_action` document (FOR YOU) changed, by a participant (its slug)
    /// or by the user (`user`): journaled for controllers as `user_action`,
    /// woken only by a watch that names it.
    UserActionChanged { session_id: String, slug: String, by: String, change: UserActionChange },
    /// A native task's session ended a turn that the planner tells of
    /// (`native::area::TurnEndSeen`): journaled for controllers as
    /// `native_turn_end` under the session id `native:<project>`, and of no
    /// interest to anybody else.
    NativeTurnEnd {
        project: String,
        task: i64,
        number: i64,
        run: i64,
        count: i64,
        /// The first turn end the event covers (`count` when it is one).
        from: i64,
        failed: Option<String>,
        /// When bot-hq first checks whether the API answers again after
        /// that error, when it is to (`native::area::TurnEndSeen`).
        first_check: Option<String>,
    },
    /// bot-hq's check found that the API answers again after a native
    /// task's turn an API error ended, and bot-hq may not stop the session
    /// to deliver what waits (`native::area::ApiAnswersSeen`): journaled for
    /// controllers as `native_api_answers` under `native:<project>`, woken
    /// only by a watch that names it.
    NativeApiAnswers {
        project: String,
        task: i64,
        number: i64,
        run: i64,
        failed_at: String,
        checked_at: String,
        model: String,
        because: String,
    },
    /// Configuration saved outside the desktop editor.
    ConfigurationChanged,
    PendingChoice(PendingChoice),
    AwaitingUser {
        session_id: String,
        agent: String,
        reason: String,
        /// The `halt_id` the declaration minted — the halt instance's identity
        /// for a reader that must not confuse a delayed event with a newer
        /// halt (the control-event journal); a UUID, since two declarations
        /// can share a millisecond stamp. `None` when the slot could not be
        /// written.
        halt_id: Option<String>,
    },
    /// Resolved (so the UI can clean up its inline rendering).
    ChoiceResolved {
        choice_id: String,
        picked: String,
        end: ChoiceEnd,
    },
    /// A new message row was persisted to storage. Fired by every writer
    /// (the per-participant pumps, the host notices) after the row lands. Lets a
    /// `wait_for_change` caller block server-side instead of polling — the
    /// external driver's tool originally, and since its removal (2026-08-17)
    /// the plugin proxy's (`tauri_cmd/plugin_api.rs`).
    MessagePersisted {
        session_id: Arc<str>,
        message_id: i64,
    },
    /// Agent asked to close its own session via the `close_session` MCP tool.
    /// AppState picks this up, kills the agent subprocesses, and marks the
    /// session closed/archived in storage. Fire-and-forget — the agent
    /// gets killed before it sees the outcome, which is the right semantics
    /// for "close the session I'm in."
    SessionCloseRequest {
        session_id: String,
        agent: String,
        archive: bool,
    },
    /// Agent self-advanced the IPAV phase via the `advance_phase` MCP tool.
    /// AppState's signaling subscriber parses `target` and calls
    /// `core.advance_phase` so the IpavState updates, transition_notice
    /// fires, and the dashboard chip moves. `target` accepts full names
    /// or single-letter chips (see `IpavPhase::parse`).
    AgentAdvancePhase {
        session_id: String,
        agent: String,
        target: String,
    },
    /// The ring reached a turn boundary with a staged user response pending
    /// (the Stage toggle, 2026-08-15). Routed by main.rs to
    /// `AppState::deliver_staged`, which takes the stored content and sends
    /// it through the ordinary `send_user_response` path — answers first,
    /// message last, one release. Internal plumbing: the UI never sees this.
    StagedDeliveryDue {
        session_id: String,
        finished: Arc<AtomicBool>,
    },
    /// A staged user response was delivered (posted + released). The UI
    /// may already be showing a different staging of the same words.
    StageDelivered {
        session_id: String,
        id: String,
        choice_ids: Vec<String>,
    },
    /// A failed delivery restored a response, possibly joined with a newer
    /// one. Re-read the slot without
    /// clearing the draft or transferring the words through the event.
    StageMerged { session_id: String },
    /// The declarer's own stream showed the tool RESULT of its `halt` /
    /// `mark_awaiting_user` call (round 8, A1b). Routed by main.rs to
    /// `AppState::halt_declared`, which interrupts that participant's residual
    /// generation (rc3 D35). Keyed on the result, not on `AwaitingUser`,
    /// because the halt state is set inside the tool call while the ack is
    /// still being written — an interrupt fired from the state change raced
    /// the ack and usually won, so the declarer's transcript showed its own
    /// `halt` answered with claude-code's cancellation text. The result row is
    /// in the transcript before this fires. Internal plumbing: the UI never
    /// sees this.
    HaltAcked {
        session_id: String,
        agent: String,
        incarnation: Option<Arc<crate::agents::incarnation::Incarnation>>,
        /// The participant declared it, through its own halt tool. A halt that
        /// bot-hq declares under the participant's name is not its own, and it
        /// is never told that it was (`agents::turn_cut`).
        own: bool,
        /// The declaration was a TEMPORARY halt (a valid `wake_after_secs`,
        /// feedback #139): the self-interrupt then keeps a Codex declarer's
        /// running commands — the external job its halt waits on.
        temporary: bool,
    },
    /// A participant's pump saw a turn nobody dealt — claude-code started it
    /// itself, e.g. on a background task's notification — while ANOTHER
    /// participant held the ring (D3, the user's pick 2026-09-26). Routed by
    /// main.rs to `AppState::stray_turn`, which stops it. `epoch` is the
    /// participant's own epoch cell as the pump read it: a ring that has dealt
    /// this participant since has moved it, and then nothing is stopped.
    /// Internal plumbing: the UI never sees this.
    StrayTurn {
        session_id: String,
        agent: String,
        epoch: u64,
        incarnation: Arc<crate::agents::incarnation::Incarnation>,
        /// The pump's number for the stray turn when it was asked because the
        /// session is PAUSED (#216 A2): stopped whatever D3 would say, and
        /// ended if that same stray has not completed in time.
        paused_stray: Option<u64>,
    },
    /// A session document was written/updated (`session_doc_write`). The UI
    /// invalidates its doc queries so a freshly-written phase doc appears
    /// without a manual tab-switch. `slug` is the one the document is stored
    /// under; `None` when only a FOR YOU mark changed, which moves neither the
    /// text nor its time and has a `UserAction` event of its own.
    DocChanged {
        session_id: String,
        slug: Option<String>,
    },
    /// A Driver wrote its read on a card of this session (`app_control
    /// note`). For the window alone: the user reads it beside the card, and
    /// it is journaled for nobody.
    CardNoted {
        session_id: String,
    },
    /// A session's EYES findings changed (`eyes_flag` / `disposition_finding`).
    /// The UI refetches the per-session findings banner so the ⚠ count is live.
    FindingsChanged {
        session_id: String,
        finding_uid: String,
        operation: &'static str,
    },
    /// A session finished closing (after `core.close_session`). The UI
    /// navigates away from a now-closed session and refreshes its lists.
    SessionClosed {
        session_id: String,
    },
    /// Pending `mark_awaiting_user` halt rows were flipped to answered (by a
    /// user broadcast or a phase advance). The UI invalidates its tray queries
    /// so the "needs input" bell clears — a DB-only clear (clear_pending_halts)
    /// otherwise leaves the `list_pending_tray` cache stale. Scoped to the tray
    /// (not a full resync) per the per-event invalidation policy.
    HaltsCleared {
        session_id: String,
    },
    /// A session's Pause was written to its durable record (#199). The UI
    /// re-reads `get_session_pause`: the window can hear the session become
    /// paused before the row exists, and the bar's "by … at …" line comes
    /// from the row.
    PauseStored {
        session_id: String,
    },
    /// An agent's retry-supervisor liveness changed (B2: running / retrying /
    /// dead). The UI updates the per-agent health dot. `health` is the state
    /// string from `AgentHealth::as_str` — carried as a String so the signaling
    /// layer stays decoupled from the agents enum.
    AgentHealth {
        session_id: String,
        agent: String,
        health: String,
    },
    /// One journal event per quiet interval, never a runtime health change.
    QuietTurn { session_id: String, agent: String },
    /// An agent finished a turn and claude-code reported how full its context
    /// window is. Drives the per-agent context meter in the session header so
    /// the user can decide when to wrap a session rather than discovering the
    /// ceiling by hitting it.
    ///
    /// Only emitted when the *denominator* is known: claude-code reports
    /// `contextWindow` on the `result` event's `modelUsage` map, and a gateway
    /// provider may omit it. No event is better than a guessed percentage.
    AgentContext {
        session_id: String,
        agent: String,
        used_tokens: u64,
        context_window: u64,
        compacts_at: Option<u64>,
    },
    /// Runtime replacement/removal invalidates only this agent's live meter.
    ParticipantChanged { session_id: String, agent: String, context_reset: bool },
    /// A session's activity changed (idle / busy / awaiting-user /
    /// cancelling). Drives the chat-input lock + Cancel button: the UI disables
    /// input while `busy`/`cancelling`, re-enables on `idle`/`awaiting_user`.
    /// `state` is the `SessionActivity::as_str` string — carried as a String so
    /// the signaling layer stays decoupled from the core activity enum.
    /// `slot0_busy`/`slot1_busy` carry the per-agent busy flags (the derived
    /// `state` collapses them) so the UI can show *which* agent is working —
    /// e.g. a broadcast sets both busy at once.
    SessionActivity {
        session_id: String,
        state: String,
        slot0_busy: bool,
        slot1_busy: bool,
        /// Every busy TURN SLOT (round 12) — the two booleans above reach
        /// slots 0 and 1 only, so a roster of three or more never showed its
        /// later participants working. Additive: the pair stays for the
        /// telemetry table and the older readers; this is what the UI keys on.
        busy_slots: Vec<u32>,
        /// The same turns with the time each was handed out.
        busy_turns: Vec<crate::core::activity::BusyTurn>,
        /// How a paused session stands (#216 A4): `at_rest`,
        /// `turn_in_flight` or `exit_unconfirmed`; `None` unpaused.
        pause_detail: Option<String>,
    },
    /// A model call seen while the session's Pause was in effect (#216 A4):
    /// the rule says none is made — this is the evidence one was.
    PausedUsage {
        session_id: String,
        agent: String,
        at: String,
        source: String,
    },
    /// A participant was stopped by its provider's limit, or works again
    /// after one: `account` names the account, `detail` says which.
    ProviderLimit {
        session_id: String,
        agent: String,
        account: crate::core::provider_limits::ProviderAccount,
        detail: String,
    },
    /// An account's meter reached 90 % or 100 % of a window: `detail` names
    /// the window, the use and the reset.
    ProviderMeter {
        account: crate::core::provider_limits::ProviderAccount,
        detail: String,
    },
    /// Session-level attention flag from the idle-unflagged watchdog.
    /// `state=Some("idle_unflagged")` when the session sat Idle past grace with
    /// no tray flag parked after the first user prompt; `state=None` when the
    /// condition cleared (activity resumed or the user spoke). The UI shows a
    /// "needs direction" chip. String-typed so future attention kinds don't
    /// need a wire change.
    SessionAttention {
        session_id: String,
        state: Option<String>,
    },
    /// A gated command parked for the user is URGENT (feedback #52): the
    /// parking agent's reason, for the notification that fires even while the
    /// window is focused and re-fires until the gate is answered. Sent when
    /// an urgent gate becomes PENDING — at its park, or when a queued publish
    /// the reviewer has read is promoted.
    GateUrgent {
        session_id: String,
        choice_id: String,
        agent: String,
        reason: String,
        command: String,
        /// Feedback #127: a forced approval is notified while it is still
        /// QUEUED for the reviewer's read (`true`) and again when it parks
        /// (`false`); the toast says which, so "approve now" is never claimed
        /// for a card the user cannot yet answer.
        under_review: bool,
    },
}

#[derive(Debug, Clone)]
pub struct PendingChoice {
    pub choice_id: String,
    pub session_id: String,
    pub agent: String,
    pub question: String,
    pub options: Vec<String>,
    /// Optional richer-context fields for policy-initiated approval requests.
    /// `None` for plain `ask_user_choice` calls.
    pub approval: Option<ApprovalContext>,
}

/// Side-channel context for policy-initiated approval requests. Lets the UI
/// render the prompt differently (e.g., red border for `force_push`) and
/// gives `resolve_choice` enough metadata to write a proper violation record.
#[derive(Debug, Clone)]
pub struct ApprovalContext {
    pub kind: ViolationKind,
    pub action: String,
    pub detail: Option<String>,
    /// The command the app RUNS on a late approve — one the asker itself can
    /// no longer run (round 12). `Some` for a push gate whose hook may die
    /// before the user answers: `git push <remote> <local_oid>:<remote_ref> …`,
    /// sha-pinned so what was approved is what ships. A Tool-Gate command rides
    /// `action` as it always did; `None` for every other approval. It becomes
    /// the durable row's `command_text` and runs through `maybe_run_gated`
    /// only when the hook's waiter is gone (the live-hook path runs nothing —
    /// the hook proceeds with its own push).
    pub command: Option<String>,
}

/// A push re-run the app itself started on a late approve (round 12): the
/// pre-push hook inside that `git push` presents this nonce instead of asking
/// again, and `redeem_push_nonce` lets it through ONCE — provided the session
/// and the pushed refspecs are the ones that were approved. In-memory only: an
/// approval is redeemed by the process that minted it or not at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreApprovedPush {
    pub session_id: String,
    pub choice_id: String,
    /// `<local_oid>:<remote_ref>` per ref, as the re-run command pushes them.
    pub refspecs: Vec<String>,
}

/// What a blocking gate's waiter receives when the card is answered: the pick
/// as it was made, and the delegated controller that made it when one did
/// (`None` = the user). Known at resolve time, after the durable claim, and
/// carried rather than re-read: the hook route turns it into the reply the
/// hook prints for the executor (feedback #140/#142), and an attribution
/// taken from the row later could name a controller the claim never recorded.
#[derive(Debug, Clone, PartialEq)]
pub struct GateDecision {
    pub choice_id: String,
    pub picked: String,
    pub actor: Option<crate::storage::ControlActor>,
    /// Who had declared the session's halt then ([`ChoiceEnd`]).
    pub halted_by: Option<String>,
}

impl GateDecision {
    /// Who decided, in the words every attributed notice uses — `the user`, or
    /// the controller as `<slug> of <session> (delegated controller)`.
    pub fn decided_by(&self) -> String {
        match &self.actor {
            Some(a) => format!("{} of {} (delegated controller)", a.slug, a.session_id),
            None => "the user".to_string(),
        }
    }
}

/// Parked state for a pending choice. The oneshot resolves the agent's wait;
/// the cloned `choice` lets external readers (`list_pending_choices`) see the
/// question + options without losing the resolve-time-only approval context.
struct Parked {
    tx: oneshot::Sender<GateDecision>,
    choice: PendingChoice,
    /// Whether this park is a session-blocking GATE (latched the ring, renders
    /// in the gate slot) or an agent's tray-parked request / question (round
    /// 12). Read by the resolve path to shape the answer row.
    gate: bool,
}

/// A3b: per-session state for the close-delta soft-gate.
#[derive(Default)]
struct CloseGateState {
    /// The agent ran `cl_rescan` this session (proxy for a CL learnings write).
    cl_written: bool,
    /// We've already nudged once on `close_session` — let the next close go.
    close_nudged: bool,
    /// #31: `(project, term, source file)` concepts this session's CL writes
    /// explicitly mark as retired. Seeds the close-out staleness sweep. The
    /// source lets the sweep drop a declaration a later write retracts.
    retired: Vec<(String, String, Option<String>)>,
    /// `(project, file_path)` of every CL file this session wrote — the sweep
    /// does not report WORD terms in them (feedback #38).
    written: Vec<(String, String)>,
    /// The projects whose focus.md reorganize advice a reply already gave.
    focus_advised: std::collections::HashSet<String>,
    /// The library's HEAD when the session registered: at close, the files
    /// deleted or renamed since then seed the sweep with their names
    /// (feedback #38 — a renamed `eod.md` left 14 files citing it).
    library_head: Option<String>,
    /// We've already surfaced the staleness sweep once — like `close_nudged`,
    /// this makes the sweep advisory: it can never hold a close shut.
    sweep_nudged: bool,
    /// WS3 (2026-08-27): we've already listed the session's open ADVISORY
    /// findings once at close. Same advisory-not-gate shape as the sweep — the
    /// measured gap it closes: 174 of 189 advisories (92%) died undispositioned
    /// with their sessions, invisibly, because nothing ever surfaced them at
    /// the moment the session ended.
    advisories_nudged: bool,
}

#[derive(Clone)]
pub(crate) struct ReleasedHalt {
    woken: i64,
    halt: crate::storage::HaltSnapshot,
    first_ending: Option<crate::core::sequencer::TurnEnding>,
}

/// Shared signaling state.
pub struct SignalingBridge {
    lines: pressing_line::Lines,
    pub(crate) restart_barrier: Arc<crate::restart::barrier::Barrier>,
    #[cfg(unix)]
    restarts: restart_control::Coordinator,
    /// Serialize identical gate preparations, including hook/MCP retries.
    /// Weak entries keep an in-flight lock stable without retaining commands.
    gate_preparations: Mutex<HashMap<(String, String), Weak<Mutex<()>>>>,
    /// Sessions whose temporary halt's timer is handing the session over
    /// (the slot cleared by id, the release on its way to the ring), with
    /// when the handoff began. A watch defers while its controller's session
    /// is in here, so no watch notice lands between the clear and the deal
    /// (#198, EYES's plan review). Left when the deal is seen or after
    /// [`tray::HALT_HANDOFF_HOLD`].
    halt_handoffs: std::sync::Mutex<HashMap<String, Vec<(u64, std::time::Instant)>>>,
    /// The bridge's own handle, for a `&self` path that must call an
    /// `Arc<Self>` method (an approved `prod_read_configure` write goes
    /// through the library's guarded write, which pushes the library after).
    me: Weak<SignalingBridge>,
    participant_controls: Mutex<HashMap<String, Weak<Mutex<()>>>>,
    event_tx: broadcast::Sender<SignalingEvent>,
    pending: Mutex<HashMap<String, Parked>>,
    violations: Option<ViolationsLog>,
    /// `<data_dir>` for resolving policy.yaml on demand. None disables
    /// policy-aware tools (`check_commit_message` returns "ok" trivially).
    data_dir: Option<PathBuf>,
    /// session_id → optional project slug. Sessions register themselves at
    /// spawn time so policy-aware MCP tools can look up the right policy.
    session_projects: Mutex<HashMap<String, Option<String>>>,
    /// Latest refused replacement per session and writer (#288).
    refused_bodies: std::sync::Mutex<HashMap<(String, String), refused_body::Slot>>,
    /// Which version of a session doc each participant has seen WHOLE —
    /// `(session, participant, slug)` → the doc's `updated_at` as of that read
    /// or write, with how many leading lines of a too-long doc were read in
    /// ranges (feedback #102: the replace guard). In memory: after a relaunch
    /// the first replace of a doc someone else changed asks for one read.
    doc_seen: Mutex<HashMap<(String, String, String), session_docs::DocSeen>>,
    /// session_id → the agents' Context Library writes this run (feedback #76):
    /// what the reviewer's turn digest lists. Capped per session; in memory,
    /// so a relaunch forgets them — the library's git log keeps the record.
    cl_write_log: std::sync::Mutex<HashMap<String, std::collections::VecDeque<turn_digest::ClWriteRecord>>>,
    /// `(session, participant)` → where that participant's last turn digest
    /// ended (feedback #76). In memory: after a relaunch the first digest's
    /// window starts at the last row the participant read.
    digest_cursor: std::sync::Mutex<HashMap<(String, String), turn_digest::DigestCursor>>,
    /// session_id → "the session is waiting for user input" flag, shared with
    /// the session's `ActivityTracker` (it derives `AwaitingUser` from it) and
    /// the ring's D35 halt gate. When a halting tool (mark_awaiting_user /
    /// request_approval / a parked gate) fires, the bridge sets the flag
    /// synchronously BEFORE returning so the state is true before the caller's
    /// next chunk lands.
    session_awaiting: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// What stands beside each session's `session_awaiting` flag, read and
    /// written only while that map's lock is held (`tray::AwaitingMark`).
    awaiting_marks: std::sync::Mutex<HashMap<String, tray::AwaitingMark>>,
    /// Per-session turn-ring control channel, so parking a question can HALT the
    /// ring and not merely set a flag. See [`Self::register_session_sequencer`].
    session_sequencer: Mutex<
        HashMap<String, tokio::sync::mpsc::Sender<crate::core::sequencer::SequencerCommand>>,
    >,
    /// `session_id:slug` → how many times that participant has called
    /// `pass_turn` in the turn it currently holds (rc3 **D25**).
    ///
    /// **A turn carries at most one pass, and the second is incoherent by
    /// construction**: the first already recorded the whole of what a pass says.
    /// Counted here rather than in the pump because the refusal has to reach the
    /// AGENT, and the tool result is the only thing it reads synchronously.
    ///
    /// Cleared when the ring starts a turn for that participant, so the count is
    /// per-turn rather than per-session. It deliberately does NOT clear on
    /// anything the participant itself does — a wedged turn that never ends is
    /// exactly when this has to keep refusing.
    turn_passes: std::sync::Mutex<HashMap<String, u32>>,
    /// session_id → Weak ref to the session's ActivityTracker. Lets
    /// `set_session_awaiting` reflect an awaiting-flag flip into the derived
    /// activity immediately (emit AwaitingUser) instead of waiting for the next
    /// `set_busy`. Weak, not Arc: the tracker holds a strong
    /// `Arc<SignalingBridge>` (activity.rs), so a strong back-ref here would
    /// cycle and leak the tracker past session close; `upgrade()` returns None
    /// after close → a silent no-op.
    session_activity: Mutex<HashMap<String, Weak<ActivityTracker>>>,
    /// session_id → the lock that orders a tracker's STARTUP seed against a
    /// live hold change (EYES-2 f8d33987). The tracker is authoritative for
    /// the meeting work hold, so its seed must never overwrite a newer change
    /// applied while the session was starting.
    work_hold_locks: std::sync::Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// session_id → Weak ref to the session's IPAV state.
    ///
    /// Registered for exactly one reader: `deliver_oob` needs the current phase
    /// to put in the ENVELOPE of the out-of-band answer it posts. Before B5
    /// Task 2 the phase was applied in `CoreAppState::resolve_choice` after the
    /// row was already written, so the row and the agent's stdin disagreed by a
    /// `[PHASE: X]` line. The envelope has to be known at post time, so the
    /// phase has to be readable where the post happens.
    ///
    /// Weak, but NOT for `session_activity`'s reason — nothing here cycles, the
    /// IPAV state holds no bridge ref. It is Weak so that a session whose handle
    /// is dropped without a clean `unregister_session` (crash-reap, a close path
    /// that missed) leaves a dead ref rather than pinning its phase state for the
    /// process lifetime; `upgrade()` then returns None and the envelope goes out
    /// untagged. `unregister_session` still removes the entry on the normal path.
    session_phase: Mutex<HashMap<String, Weak<Mutex<crate::core::ipav::IpavState>>>>,
    /// Storage handle for out-of-band message injection. Set once via
    /// `set_storage` at startup. When a `resolve_choice` lands after the
    /// agent's blocking `ask_user_choice` tool call already client-side
    /// timed out (claude-code's MCP tool timeout is shorter than typical
    /// user-response latency), the answer is otherwise lost. We persist a
    /// synthetic user message so the participants see the resolution on their
    /// next turn. None on bridges constructed before storage is wired
    /// (test bridges + the pre-storage window in main).
    storage: Mutex<Option<Storage>>,
    /// Tauri AppHandle, populated from `setup()` once the webview exists.
    /// Internal MCP `webview_*` tools (jsonrpc.rs) reach the webview through
    /// this — bridge is the only shared handle accessible to the per-agent
    /// dispatchers, which don't have CoreAppState. Set-once; `None` in tests
    /// and during the pre-setup window.
    app_handle: std::sync::OnceLock<tauri::AppHandle>,
    app_state: std::sync::OnceLock<Weak<crate::core::AppState>>,
    /// The native planner's owner, for a delegated controller's `app_control`
    /// action `native` (`native_control`). Unset in tests and before the app
    /// has made the area's owner.
    native: std::sync::OnceLock<(Weak<crate::native::area::NativeHandle>, Weak<SignalingBridge>)>,
    /// The way into the control-event journal's task for a write that is
    /// answered once it is durable (`journal_native_turn_end`). Set when the
    /// task is started; unset in tests that drive the journal themselves.
    journal_requests: std::sync::OnceLock<tokio::sync::mpsc::UnboundedSender<control_events::JournalRequest>>,
    /// One at a time for the native changes that are asked under a
    /// `request_id`: the look for an earlier call under that id and this
    /// call's own word of it are one step (`native_control`).
    native_requests: Mutex<()>,
    machine_auth: machine_state::AuthCache,
    machine_power: machine_state::PowerCache,
    machine_record_scans: Arc<tokio::sync::Semaphore>,
    /// The newest reading of each provider account's windows; `None` until
    /// the stored ones are read back.
    provider_meters: Mutex<Option<crate::core::provider_limits::Meters>>,
    /// The environment a controller's checkout-setup terminal is started
    /// with, in a test: the app's own otherwise.
    #[cfg(test)]
    native_setup_env: std::sync::Mutex<Option<Vec<(std::ffi::OsString, std::ffi::OsString)>>>,
    /// The task tools as a controller holds them: one set for each
    /// controller participant (its session, its id) and project
    /// (`native_control`). A session's are dropped when it is unregistered.
    native_tools: std::sync::Mutex<HashMap<(String, i64, String), Arc<crate::native::tools::TaskTools>>>,
    #[cfg(test)]
    control_ticket_observer: std::sync::Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// Plan Batch 6 B: the webview lease — who may mutate the bot-hq window
    /// right now, and the generation the window mirrors (`webview_js`).
    pub(crate) webview_lease: std::sync::Mutex<crate::signaling::webview_js::LeaseState>,
    #[cfg(test)]
    webview_eval_override: std::sync::Mutex<Option<crate::signaling::webview_js::EvalOverride>>,
    #[cfg(test)]
    direct_spawn_barrier: std::sync::Mutex<Option<Arc<direct_commands::SpawnBarrier>>>,
    /// What a test does at a named point of a park (`action_gate.rs`, `reached`).
    #[cfg(test)]
    at_point: std::sync::Mutex<Option<action_gate::AtPoint>>,
    /// The `gh` an approved publish is read back with (`readback`, feedback
    /// #57 #60 #97): unset, the gate shell's own `gh`; a test sets a fake.
    gh_program: std::sync::OnceLock<PathBuf>,
    /// The app's terminal registry, shared with `AppState.terminals` — a
    /// controller's `app_control` native terminal and setup operations reach
    /// the same terminals the window renders. Set once at setup, like
    /// `app_handle`; `None` in tests and the pre-setup window.
    terminals: std::sync::OnceLock<Arc<crate::core::TerminalRegistry>>,
    /// A3b: per-session close-gate state — whether the agent touched the CL
    /// (`cl_rescan`, a proxy for the write-then-prune learnings delta) and
    /// whether we've already nudged it once on close. Drives the soft two-call
    /// gate in the `close_session` MCP handler.
    session_close_gate: Mutex<HashMap<String, CloseGateState>>,
    /// Serialises library pushes (F7b, 2026-09-06): two `cl_write_file` calls
    /// in one turn each spawned a push, and the second lost the race on the
    /// remote's ref ("cannot lock ref … expected <old sha>") — harmless when
    /// the first push carried both commits, a lost backup when it did not.
    /// One push at a time; a later push sees everything the earlier ones did.
    library_push_lock: Arc<tokio::sync::Mutex<()>>,
    /// Gated commands currently EXECUTING after an approve (F9, week 35):
    /// `(session_id, choice_id)`. The idle watchdog counts one as pending — a
    /// `secrets-run` that took two minutes after its approval drew an idle
    /// nudge at 09:09:51 while its output was still on its way. Cleared by
    /// the guard's drop, so a panicking execution cannot leave a phantom.
    running_gates: Arc<std::sync::Mutex<HashMap<(String, String), GateRunInfo>>>,
    /// Batch 7: latest health per (session_id, agent) — the wire string from
    /// `AgentHealth::as_str` ("running"/"retrying"/"stalled"/"dead"). Written by
    /// `notify_agent_health`; read by the fail-closed commit gate to block when a
    /// registered reviewer is Stalled/Dead. `std::sync::Mutex` (not tokio) because
    /// `notify_agent_health` is sync — mirrors ActivityTracker's pattern.
    agent_health: std::sync::Mutex<HashMap<(String, String), String>>,
    /// session_id → agent → the failures its session was halted for
    /// (`failing.rs`).
    failing: std::sync::Mutex<HashMap<String, HashMap<String, TurnsFailing>>>,
    /// (session_id, agent) → last time this agent made ANY bridge RPC call.
    /// Ground truth for "is the reviewer actually there": the health map above
    /// is event-derived and has reported an agent Stalled 4ms after its own
    /// tool call (2026-07-27 archive study, s-32196a61) — an agent talking to
    /// the bridge is alive regardless of what the health events last said.
    agent_rpc_seen: std::sync::Mutex<HashMap<(String, String), std::time::Instant>>,
    /// Batch 7: per-session HANDS override of the reviewer-down commit block —
    /// choice_id → (session_id, reason): reviewer-override REQUESTS parked and
    /// not yet decided. Written by `override_reviewer_block`, consumed by
    /// `resolve_choice_confirmable` (Approve → the reason moves into
    /// `reviewer_override`; Reject → dropped), voided by reviewer recovery.
    pub(super) pending_override_requests: std::sync::Mutex<HashMap<String, (String, String)>>,
    /// nonce → the push the app is re-running on a late approve (round 12).
    /// Minted by `maybe_run_gated` right before the re-run, redeemed ONCE by
    /// the re-run's own pre-push hook through `/hooks/pre-push`, discarded
    /// after the run either way. See [`PreApprovedPush`].
    push_nonces: std::sync::Mutex<HashMap<String, PreApprovedPush>>,
    /// session_id → reason. Set by the USER approving an override request
    /// (`resolve_choice_confirmable` consumes `pending_override_requests`),
    /// honored by `check_open_findings`, auto-cleared when the reviewer
    /// recovers to running.
    reviewer_override: std::sync::Mutex<HashMap<String, String>>,
    /// session_id → the slugs of the participants that can file findings.
    ///
    /// **What "the reviewer" means now that no agent is called Rain** (rc3
    /// D10/D11). The commit gate used to ask `current_agent_health(session,
    /// "rain")` and the override auto-clear used to fire on `agent == "rain"`;
    /// with role-derived slugs both would silently stop matching, and the gate
    /// fails OPEN — a review that cannot have happened would stop blocking the
    /// commit, with nothing to notice.
    ///
    /// Registered at spawn from the roster's capability snapshots — a reviewer is
    /// a participant that holds `file_finding`, which is bot-hq's own definition
    /// and not a guess about what a role MEANS. Empty (or unregistered) = this
    /// session has no reviewer, which is exactly what a solo session was.
    session_reviewers: std::sync::Mutex<HashMap<String, Vec<String>>>,
    /// Latest idle-unflagged attention state per session_id (value = the
    /// attention kind, e.g. "idle_unflagged"; absent = clear). Written by
    /// `notify_session_attention`; read by `get_session_runtime` to seed the
    /// UI chip on mount (the event fires only on change, mirroring
    /// `agent_health`). Sync `Mutex` — the notify path is sync.
    session_attention: std::sync::Mutex<HashMap<String, String>>,
    /// `session_id:agent` → the secret that agent's own mcp-config carries
    /// (C1-1). Minted per spawn, never persisted: it is only meaningful while
    /// the subprocess that holds it is alive, and a fresh spawn mints a fresh
    /// one.
    ///
    /// Absent means "this pair has no secret registered" — and since 1.0.5 that
    /// refuses like a wrong secret does; see [`SignalingBridge::mcp_token_matches`]
    /// for why no legitimate caller can be in that state.
    mcp_tokens: std::sync::Mutex<HashMap<String, String>>,
    /// Plan 5c-2: the least time between two wakes of one watch, in seconds
    /// (`control_watches::WAKE_MIN_GAP`); a test shortens it.
    pub(crate) watch_min_gap_secs: std::sync::atomic::AtomicU64,
    /// Stage B item 3: what reads a condition watch's world (`gh`, `git`, a
    /// path, a process) — the host's own unless a test put a fake here.
    pub(crate) condition_probe: std::sync::OnceLock<Arc<dyn control_conditions::ConditionProbe>>,
    /// One condition pass at a time: a pass still running is not doubled, so
    /// a slow `gh` never stacks passes or delays the gate runner.
    pub(crate) conditions_running: AtomicBool,
    /// One pass of the reviewed automatic publications at a time.
    publications_running: AtomicBool,
    /// One pass over the queued gates nobody is reading at a time.
    reviews_running: AtomicBool,
    /// What each session's participants read, and how often a queued gate was
    /// shown (`review_reads.rs`).
    review_reads: std::sync::Mutex<HashMap<String, review_reads::ReviewReads>>,
    /// One queued gate is shown again at a time, so that two reasons to do it
    /// never post it twice.
    showing_again: Mutex<()>,
    /// The working folders whose line of scheduled gates runs now
    /// (`gate_lines.rs`).
    gate_lines: std::sync::Mutex<std::collections::HashSet<PathBuf>>,
    /// A test's shift of the condition clock, in seconds (0 in the app).
    pub(crate) condition_clock_offset_secs: std::sync::atomic::AtomicI64,
    /// When the tick last tried to start a dormant controller for an ended
    /// condition watch (by the controller's session): at most once a minute
    /// each.
    pub(crate) condition_starts: std::sync::Mutex<HashMap<String, std::time::Instant>>,
    /// A held halt's release (B3.2): the halt handoff its holder's wake began
    /// before clearing the slot, by `(session, watch, pending event)`, until
    /// the ring takes the `HostWake` (`take_watch_handoff`) and ends it after
    /// its deal — other watches defer through it.
    pub(crate) watch_handoffs: std::sync::Mutex<HashMap<(String, i64, i64), u64>>,
    /// Restored on an all-pass lap unless something took its place.
    pub(crate) released_halts: std::sync::Mutex<HashMap<String, ReleasedHalt>>,
    /// Plan Batch 6: the least time between two relays from one participant
    /// to one target session, in seconds (default 60); a test shortens it.
    pub(crate) relay_min_gap_secs: std::sync::atomic::AtomicU64,
    /// This launch's secret for the hook routes (`/hooks/pre-push`,
    /// `/hooks/tool-gate`), minted by `main.rs` and written 0600 to
    /// `<data_dir>/.local/hook-token` for the hook subprocesses to present.
    /// Those routes carry no per-agent identity, and until 1.0.5 nothing at
    /// all: any local process reaching the port could park an approval card
    /// under an agent's name. `None` (never registered — tests, or a startup
    /// that failed to write the file) REFUSES the routes: a hook that cannot
    /// park falls back to its call-`action_gate` wording, which costs
    /// convenience, never safety.
    hook_token: std::sync::Mutex<Option<String>>,
    /// The app's key for the git hooks' strict-path answers (#217 C2b-2,
    /// `hook_answers`), set once by `main.rs`. `None` answers "unavailable",
    /// and a hook on its strict path refuses.
    hook_signing_key: std::sync::Mutex<Option<ed25519_dalek::SigningKey>>,
    /// The most recent detached library push (rc3 P6, detached for real in
    /// round 9). Production never awaits it — a CL write returns before the
    /// network round trip — but the tests that assert on the remote need to,
    /// so the handle is kept: `await_library_push` (test-only) drains it.
    library_push: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// What the last push of the library came to: `None` until one has been
    /// tried in this run of the app. Kept for whoever shows whether the
    /// library reaches its remote and has no session a refusal could be
    /// posted to (`library_push_seen`). The push itself is as it was.
    library_push_seen: std::sync::Mutex<Option<LibraryPushSeen>>,
}

/// What an `advance_phase` call actually did — **the tool's honest answer**.
///
/// It used to be the literal `"phase advanced"`, unconditionally, which was true
/// only while an advance always happened. Once a vote gates the phase, the
/// common answer is "not yet", and the agent ACTS on this string: told it
/// advanced, it writes the next phase's document and starts mutating while the
/// session is still in the previous phase and the reviewer has not voted. The
/// vote would gate the phase while behaviour followed the tool's word, which
/// defeats the feature exactly.
///
/// So all three variants are distinguishable by their FIRST TOKEN, because a
/// model skimming a tool result reads the opening and moves on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhaseAdvanceOutcome {
    /// Every active participant voted; the phase moved. The only variant that
    /// reads like success.
    Advanced { target: String },
    /// The vote is recorded and **the phase has not moved**. `superseded`
    /// carries the timestamp of this participant's own earlier ballot that
    /// this vote replaced (the work changed under it) — said aloud because
    /// the silent replacement cost a session four detective-work votes.
    VoteRecorded { target: String, voted: usize, of: usize, superseded: Option<String> },
    /// The caller is outside the electorate, so its vote would count toward
    /// nothing while appearing to advance the phase.
    Refused { reason: String },
}

impl PhaseAdvanceOutcome {
    /// The text handed to the agent.
    ///
    /// Four properties, each answering a way the previous wording failed:
    /// refusal is the first token (every other tool here returns a terse success
    /// token, so the SHAPE alone read as done); the CURRENT phase is named, not
    /// just the target (reading the target as current is the exact failure); the
    /// prohibition is concrete rather than abstract; and the invalidation rule is
    /// stated so re-voting is expected rather than surprising.
    pub fn message(&self, current_phase: &str) -> String {
        match self {
            Self::Advanced { target } => format!("ADVANCED — the session is now in {target}."),
            Self::VoteRecorded { target, voted, of, superseded } => format!(
                "NOT ADVANCED — the session is still in {current_phase}.\n{}\
                 Your vote to advance to {target} is recorded ({voted} of {of} participants).\n\
                 The phase moves only when every active participant has voted for this same \
                 state of the work. Do NOT act as though you are in {target}: no {target}-phase \
                 edits, no work that belongs to it. Your peers read this turn's output when the \
                 ring hands them their next turn; expect their votes then. If a peer posts \
                 findings, address them — changing the work (including a phase-doc write) \
                 invalidates the votes cast on the old state, including your own, and everyone \
                 re-votes.",
                match superseded {
                    Some(t) => format!(
                        "(Your earlier ballot from {t} was cast on a previous state of the \
                         work and no longer counts — this vote replaces it.)\n"
                    ),
                    None => String::new(),
                }
            ),
            Self::Refused { reason } => format!(
                "REFUSED — your vote was not recorded, and the session is still in \
                 {current_phase}. Reason: {reason}"
            ),
        }
    }
}

impl SignalingBridge {
    /// The session's roster as (display_name, slug) pairs for the peer-wait
    /// deadlock guard (`jsonrpc::peer_shaped_reason`, 1.0.0 Batch 6 M6):
    /// enabled participants only, so a disabled role's name stops tripping
    /// refusals. Falls back to the example pair on ANY failure — an
    /// unreadable roster must not silently DISARM the guard that stopped a
    /// 100-minute stall (s-96fda118).
    pub(crate) async fn roster_peer_tokens(&self, session_id: &str) -> Vec<(String, String)> {
        let fallback = || {
            vec![
                ("HANDS".to_string(), "hands".to_string()),
                ("EYES".to_string(), "eyes".to_string()),
            ]
        };
        let Some(storage) = self.storage.lock().await.clone() else {
            return fallback();
        };
        match storage.participants_for_session(session_id).await {
            Ok(rows) if !rows.is_empty() => rows
                .into_iter()
                .filter(|p| p.enabled)
                .map(|p| (p.display_name, p.slug))
                .collect(),
            _ => fallback(),
        }
    }

    pub(crate) fn new_with(violations: Option<ViolationsLog>, data_dir: Option<PathBuf>) -> Arc<Self> {
        // Sized generously: every stream chunk fires MessagePersisted and several
        // consumers share this one channel (the Tauri subscriber, external
        // wait_for_change, the main.rs control handler). A small buffer let a
        // brief consumer stall drop low-frequency-but-critical control events
        // (SessionCloseRequest / AgentAdvancePhase) under a chunk flood. 1024
        // gives wide headroom; the main.rs handler also no longer blocks its
        // recv loop on slow work (it hands off to a serial worker).
        let (event_tx, _) = broadcast::channel(1024);
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            restart_barrier: Default::default(),
            #[cfg(unix)]
            restarts: Default::default(),
            event_tx,
            pending: Mutex::new(HashMap::new()),
            violations,
            data_dir,
            watch_min_gap_secs: std::sync::atomic::AtomicU64::new(control_watches::WAKE_MIN_GAP.as_secs()),
            condition_probe: std::sync::OnceLock::new(),
            conditions_running: AtomicBool::new(false),
            publications_running: AtomicBool::new(false),
            reviews_running: AtomicBool::new(false),
            review_reads: Default::default(),
            showing_again: Mutex::new(()),
            gate_lines: Default::default(),
            condition_clock_offset_secs: std::sync::atomic::AtomicI64::new(0),
            condition_starts: std::sync::Mutex::new(HashMap::new()),
            watch_handoffs: std::sync::Mutex::new(HashMap::new()),
            released_halts: std::sync::Mutex::new(HashMap::new()),
            relay_min_gap_secs: std::sync::atomic::AtomicU64::new(peer_relay::RELAY_MIN_GAP.as_secs()),
            session_projects: Mutex::new(HashMap::new()),
            refused_bodies: Default::default(),
            doc_seen: Mutex::new(HashMap::new()),
            cl_write_log: std::sync::Mutex::new(HashMap::new()),
            digest_cursor: std::sync::Mutex::new(HashMap::new()),
            session_awaiting: Mutex::new(HashMap::new()),
            awaiting_marks: std::sync::Mutex::new(HashMap::new()),
            session_sequencer: Mutex::new(HashMap::new()),
            gate_preparations: Mutex::new(HashMap::new()),
            lines: Default::default(),
            halt_handoffs: std::sync::Mutex::new(HashMap::new()),
            participant_controls: Mutex::new(HashMap::new()),
            session_activity: Mutex::new(HashMap::new()),
            work_hold_locks: std::sync::Mutex::new(HashMap::new()),
            session_phase: Mutex::new(HashMap::new()),
            storage: Mutex::new(None),
            app_handle: std::sync::OnceLock::new(),
            app_state: std::sync::OnceLock::new(),
            native: std::sync::OnceLock::new(),
            journal_requests: std::sync::OnceLock::new(),
            native_requests: Mutex::new(()),
            machine_auth: machine_state::AuthCache::default(),
            machine_power: machine_state::PowerCache::default(),
            machine_record_scans: Arc::new(tokio::sync::Semaphore::new(2)),
            provider_meters: Mutex::new(None),
            #[cfg(test)]
            native_setup_env: std::sync::Mutex::new(None),
            native_tools: std::sync::Mutex::new(HashMap::new()),
            #[cfg(test)]
            control_ticket_observer: std::sync::Mutex::new(None),
            webview_lease: std::sync::Mutex::new(Default::default()),
            #[cfg(test)]
            webview_eval_override: std::sync::Mutex::new(None),
            #[cfg(test)]
            direct_spawn_barrier: std::sync::Mutex::new(None),
            #[cfg(test)]
            at_point: Default::default(),
            gh_program: std::sync::OnceLock::new(),
            terminals: std::sync::OnceLock::new(),
            session_close_gate: Mutex::new(HashMap::new()),
            library_push_lock: Arc::new(tokio::sync::Mutex::new(())),
            running_gates: Arc::new(std::sync::Mutex::new(HashMap::new())),
            agent_health: std::sync::Mutex::new(HashMap::new()),
            failing: std::sync::Mutex::new(HashMap::new()),
            agent_rpc_seen: std::sync::Mutex::new(HashMap::new()),
            reviewer_override: std::sync::Mutex::new(HashMap::new()),
            pending_override_requests: std::sync::Mutex::new(HashMap::new()),
            push_nonces: std::sync::Mutex::new(HashMap::new()),
            session_reviewers: std::sync::Mutex::new(HashMap::new()),
            session_attention: std::sync::Mutex::new(HashMap::new()),
            turn_passes: std::sync::Mutex::new(HashMap::new()),
            mcp_tokens: std::sync::Mutex::new(HashMap::new()),
            hook_token: std::sync::Mutex::new(None),
            hook_signing_key: std::sync::Mutex::new(None),
            library_push: std::sync::Mutex::new(None),
            library_push_seen: std::sync::Mutex::new(None),
        })
    }

    pub fn new() -> Arc<Self> {
        Self::new_with(None, None)
    }

    /// Construct a bridge with a violations log attached. Approval-class
    /// resolutions write a record after the user picks an option.
    /// Test-only since round 7 (2026-08-17): no production caller — kept as a test seam, not shipped.
    #[cfg(test)]
    pub fn with_violations_log(violations: ViolationsLog) -> Arc<Self> {
        Self::new_with(Some(violations), None)
    }

    /// Full-featured constructor: violations log + policy resolution root.
    /// Used in production; tests can use [`new`] or [`with_violations_log`]
    /// for partial setups.
    pub fn with_policy(violations: ViolationsLog, data_dir: PathBuf) -> Arc<Self> {
        Self::new_with(Some(violations), Some(data_dir))
    }

    /// Called by the session spawn code so the bridge can resolve the right
    /// project policy when this session's agents call policy-aware MCP tools.
    /// Idempotent — re-registering overwrites.
    pub async fn register_session(&self, session_id: String, project: Option<String>) {
        // The library's HEAD now, so the close-out sweep can name the CL files
        // deleted or renamed during the session (feedback #38).
        if let Some(lib) = self.library_root() {
            let head = tokio::task::spawn_blocking(move || cl_write::library_head(&lib))
                .await
                .ok()
                .flatten();
            let mut gate = self.session_close_gate.lock().await;
            let state = gate.entry(session_id.clone()).or_default();
            if state.library_head.is_none() {
                state.library_head = head;
            }
        }
        self.session_projects
            .lock()
            .await
            .insert(session_id, project);
    }

    /// `<data_dir>/library`, when a data dir is configured.
    fn library_root(&self) -> Option<PathBuf> {
        self.data_dir
            .as_ref()
            .map(|d| crate::paths::Paths::for_data_dir(d.clone()).cl_dir)
    }

    /// Wire the storage handle so the bridge can write out-of-band messages
    /// when a `resolve_choice` arrives after the agent's tool call already
    /// timed out. Called once at startup. Idempotent (overwrites).
    pub async fn set_storage(&self, storage: Storage) {
        *self.storage.lock().await = Some(storage);
    }

    /// The wired storage handle, or `None` before `set_storage`.
    ///
    /// Exposed so the tool gate can read the caller's participant row
    /// (`jsonrpc::resolve_caller_capabilities`) without the bridge growing a
    /// method per query. `None` is a real answer there, not an inconvenience:
    /// it is what makes "the roster could not be read" a distinct outcome from
    /// "the roster says you hold nothing".
    pub async fn storage_handle(&self) -> Option<Storage> {
        self.storage.lock().await.clone()
    }

    /// Hand the bridge a shared awaiting-flag pointer owned by the SessionHandle.
    /// The session's `ActivityTracker` derives `AwaitingUser` from this same
    /// flag. Setting it from inside the bridge (in mark_awaiting_user /
    /// request_approval) is what gives us a race-free halt.
    pub async fn register_session_awaiting(&self, session_id: String, flag: Arc<AtomicBool>) {
        self.session_awaiting.lock().await.insert(session_id, flag);
    }

    /// Hand the bridge the session's turn-ring control channel.
    ///
    /// **This is what makes a parked question actually halt the cycle.** The
    /// awaiting FLAG alone only stops cursors advancing, so before this the ring
    /// kept handing out turns while the session was blocked on a human: each
    /// participant woke with nothing new delivered, had no legal move, and
    /// passed. Observed live on 2026-08-12 as ~15 model calls in 1m44s, both
    /// participants alternating "standing by" — and it could not self-terminate,
    /// because a pass retracts its own done vote and any prose at all counts as
    /// substantive output, which clears the whole tally.
    ///
    /// `SequencerCommand::HaltDeclared` was written, documented and tested for
    /// exactly this, and had no production sender until now.
    pub async fn register_session_sequencer(
        self: &Arc<Self>,
        session_id: String,
        tx: tokio::sync::mpsc::Sender<crate::core::sequencer::SequencerCommand>,
    ) {
        self.session_sequencer.lock().await.insert(session_id.clone(), tx);
        // The turn numbers start over with the ring.
        self.review_reads_of(&session_id, |reads| reads.forget_turns());
        // Round 12: a TEMPORARY halt's timer is in-memory. A session that
        // comes (back) up with a wake instant in its slot — after a relaunch,
        // a respawn, a reopen — re-arms it here, the moment it has a ring to
        // deal to: a past instant fires at once, a future one sleeps.
        self.rearm_temporary_halt_for(&session_id).await;
        // 0080: a QUEUED outward publish's reviewer summons lived in the ring
        // that just died; the row survived. Re-summon so the queue settles
        // instead of stranding (P1 — the strand path the durable design exists
        // to close).
        self.rearm_queued_outward_for(&session_id).await;
        // Plan 5c-2: a controller's watch whose pending wake was refused for
        // want of a ring fires now that there is one.
        self.rearm_watches_for(&session_id).await;
    }

    /// Host-only scheduling primitive. The returned owner is tied to this
    /// particular ring's channel; a restart never transfers its authority.
    pub async fn reserve_roster_boundary(
        &self,
        session_id: &str,
        operation: &str,
    ) -> Result<crate::core::roster_boundary::RosterBoundary, String> {
        let tx = self.session_sequencer.lock().await.get(session_id).cloned()
            .ok_or_else(|| "The session has no running turn ring".to_string())?;
        crate::core::roster_boundary::RosterBoundary::acquire(tx, operation.to_string()).await
    }

    pub(crate) async fn stop_session_ring(&self, session_id: &str) {
        let tx = self.session_sequencer.lock().await.get(session_id).cloned();
        if let Some(tx) = tx {
            let (reply, ack) = tokio::sync::oneshot::channel();
            if tx.send(crate::core::sequencer::SequencerCommand::SessionEnded(reply)).await.is_ok() { let _ = ack.await; }
        }
    }

    pub(crate) async fn session_ring(&self, session_id: &str) -> Option<tokio::sync::mpsc::Sender<crate::core::sequencer::SequencerCommand>> {
        self.session_sequencer.lock().await.get(session_id).cloned()
    }

    /// Publication authority and participant registration share this lock.
    /// It is per session; a slow candidate never holds the global registry.
    pub(crate) async fn participant_control_lock(&self, session: &str) -> Arc<Mutex<()>> {
        let mut locks = self.participant_controls.lock().await;
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(session).and_then(Weak::upgrade) { return lock; }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(session.to_string(), Arc::downgrade(&lock));
        lock
    }

    /// Tell the ring an approval gate opened (`opened = true`) or resolved
    /// (`false`) — rc3 **D35**: while any gate is open the ring deals no turns.
    /// `try_send` like every ring notify: this runs inside tool calls and
    /// resolve paths that must not block on the ring's queue. A miss on
    /// `opened` is healed at the next respawn (the latch is seeded from the
    /// durable rows); a miss on `resolved` is healed the same way, and the
    /// user's release still drains the session's rows.
    pub async fn notify_ring_gate(&self, session_id: &str, choice_id: &str, opened: bool) {
        self.notify_ring_gate_with_resume(session_id, choice_id, opened, true).await;
    }

    pub(super) async fn notify_ring_gate_with_resume(&self, session_id: &str, choice_id: &str, opened: bool, resume: bool) -> bool {
        let seq = self.session_sequencer.lock().await.get(session_id).cloned();
        if let Some(tx) = seq {
            let choice_id = choice_id.to_string();
            let cmd = if opened {
                crate::core::sequencer::SequencerCommand::GateOpened { choice_id }
            } else {
                crate::core::sequencer::SequencerCommand::GateResolved { choice_id, resume }
            };
            if tx.try_send(cmd).is_err() {
                tracing::warn!(
                    session_id,
                    opened,
                    "a gate notification did not reach the ring; the latch reseeds on respawn"
                );
                return false;
            }
            true
        } else {
            false
        }
    }

    /// Mark a gated command as EXECUTING (F9): returns a guard whose drop
    /// clears the mark. While any gate of a session is running, the idle
    /// watchdog treats the session as pending — the user approved something
    /// whose output has not landed yet, which is a wait, not a stall.
    pub fn note_gate_running(
        &self,
        session_id: &str,
        choice_id: &str,
        limit: std::time::Duration,
    ) -> RunningGateGuard {
        let key = (session_id.to_string(), choice_id.to_string());
        let info = GateRunInfo {
            started: std::time::Instant::now(),
            started_at: crate::storage::now_utc(),
            limit,
        };
        self.running_gates.lock().unwrap_or_else(|p| p.into_inner()).insert(key.clone(), info);
        RunningGateGuard { set: Arc::clone(&self.running_gates), key }
    }

    /// The run in flight for this gate, when there is one: its start and bound.
    pub fn gate_run_info(&self, session_id: &str, choice_id: &str) -> Option<GateRunInfo> {
        self.running_gates
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&(session_id.to_string(), choice_id.to_string()))
            .cloned()
    }

    /// Is THIS approved gated command still executing? `gate_status` asks, so
    /// a long-running approved command reads "running", not "delivered"
    /// (feedback #15).
    pub fn is_gate_running(&self, session_id: &str, choice_id: &str) -> bool {
        self.running_gates
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(&(session_id.to_string(), choice_id.to_string()))
    }

    /// Is any approved gated command of this session still executing?
    pub fn has_running_gate(&self, session_id: &str) -> bool {
        self.running_gates
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .keys()
            .any(|(s, _)| s == session_id)
    }

    /// Mint the single-use nonce a push re-run carries (round 12). Random
    /// (a v4 UUID — 122 bits, the same source as every choice id), held only
    /// in memory, bound to the session and the exact refspecs being pushed.
    pub fn mint_push_nonce(&self, session_id: &str, choice_id: &str, refspecs: Vec<String>) -> String {
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        self.push_nonces
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                nonce.clone(),
                PreApprovedPush {
                    session_id: session_id.to_string(),
                    choice_id: choice_id.to_string(),
                    refspecs,
                },
            );
        nonce
    }

    /// Redeem a push nonce presented by a re-run's pre-push hook. **Remove
    /// first, then validate** (EYES F10): the entry leaves the map under the
    /// lock before anything is compared, so a second presentation — racing or
    /// later — finds nothing, and a mismatch is refused WITHOUT re-inserting.
    /// `refspecs` are the `<local_oid>:<remote_ref>` pairs the hook read off
    /// its stdin; they must equal the approved set exactly (order-free).
    pub fn redeem_push_nonce(
        &self,
        session_id: &str,
        nonce: &str,
        refspecs: &[String],
    ) -> std::result::Result<PreApprovedPush, String> {
        let entry = self
            .push_nonces
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(nonce);
        let Some(entry) = entry else {
            return Err("unknown or already-redeemed push nonce".to_string());
        };
        if entry.session_id != session_id {
            return Err("push nonce belongs to another session".to_string());
        }
        let mut approved = entry.refspecs.clone();
        let mut presented = refspecs.to_vec();
        approved.sort();
        presented.sort();
        if approved != presented {
            return Err(format!(
                "push nonce was minted for {} but the hook presents {}",
                approved.join(" "),
                presented.join(" ")
            ));
        }
        Ok(entry)
    }

    /// Drop an unredeemed nonce once its re-run has finished (the run failed
    /// before the hook ran, or the repo has no hook): nothing may redeem it
    /// later.
    pub fn discard_push_nonce(&self, nonce: &str) {
        self.push_nonces
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(nonce);
    }

    /// Mint-and-remember the secret one agent's mcp-config will carry (C1-1).
    ///
    /// Called at spawn, once per agent, with the value written into that
    /// agent's own config file and nowhere else.
    pub fn register_mcp_token(&self, session_id: &str, agent: &str, token: &str) {
        // The token and the webview lease change as ONE transition under the
        // lease lock (order: lease, then tokens — the order every proof check
        // under the lease lock uses), so a lease acquire can only see the
        // registry before or after a replacement, never between its halves
        // (eyes-2, c42ac1e9).
        let mut lease = self.webview_lease.lock().unwrap_or_else(|p| p.into_inner());
        let replaced = self
            .mcp_tokens
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(format!("{session_id}:{agent}"), token.to_string())
            .is_some_and(|previous| previous != token);
        // A replaced runtime's admitted-but-unexecuted webview actions are
        // retired work: move the generation they were stamped with.
        if replaced {
            self.credential_changed_locked(&mut lease, session_id, agent);
        }
    }

    /// Revoke only the retiring runtime's registration. A delayed cleanup
    /// carrying its old token must never revoke a replacement's new token.
    pub fn revoke_mcp_token(&self, session_id: &str, agent: &str, retiring_token: &str) -> bool {
        use subtle::ConstantTimeEq;
        // Same one-transition rule as `register_mcp_token`: lease lock first.
        let mut lease = self.webview_lease.lock().unwrap_or_else(|p| p.into_inner());
        let matches = {
            let mut tokens = self.mcp_tokens.lock().unwrap_or_else(|p| p.into_inner());
            let key = format!("{session_id}:{agent}");
            let matches = tokens.get(&key).is_some_and(|current|
                bool::from(current.as_bytes().ct_eq(retiring_token.as_bytes())));
            if matches { tokens.remove(&key); }
            matches
        };
        if matches {
            self.credential_changed_locked(&mut lease, session_id, agent);
        }
        matches
    }

    /// Does this caller hold the secret registered for the pair it claims to be?
    ///
    /// **Absent registration REFUSES.** Until 1.0.5 a pair with no secret on
    /// file was allowed through, on the argument that it was a session spawned
    /// before secrets existed and refusing it would break a live session at
    /// upgrade time. That argument has no client any more, and the reason is
    /// structural rather than a version count: this server binds an EPHEMERAL
    /// port on every launch and rewrites `signaling-addr`, and a subprocess
    /// carries the server address baked into its mcp-config. A subprocess from
    /// a previous launch — killed or orphaned, it does not matter — therefore
    /// cannot reach THIS server at all; every subprocess that can was spawned
    /// by this process, through the one spawn path that registers a fresh
    /// secret first (`core::session::participant_spawn_config`). What the
    /// allow arm actually admitted was the opposite of its intent: any caller
    /// that invented a session/agent pair — a browser page that found the
    /// port, another local process, a zero-grant plugin iframe — got the
    /// ungated tools, `webview_click` included (2026-09-06 sweep, S1).
    ///
    /// Constant-time compare (mirroring the deleted `external_server`): a timing oracle on a
    /// localhost secret is a stretch, but the cost of using the right primitive
    /// is nothing.
    ///
    /// **SCOPE — this is not an adversarial boundary between same-user agents,
    /// and should not be mistaken for one later.** The secret is written with
    /// `std::fs::write` into the per-agent temp dir at default permissions, and
    /// every participant runs as the same uid holding `Read` and `Bash`: a peer
    /// that goes LOOKING can read a sibling's config and present its token. What
    /// this closes is everything short of that — misrouting, guessing, a URL
    /// copied from a log, and any caller with no filesystem access to that
    /// sibling directory (a plugin webview, an external process). Making it hold
    /// against a determined peer needs the secret out of a readable file
    /// (per-agent 0600 at minimum, or handed over a channel only that
    /// subprocess can read), which is a separate change.
    pub fn mcp_token_matches(&self, session_id: &str, agent: &str, presented: Option<&str>) -> bool {
        self.mcp_token_proof(session_id, agent, presented).is_some()
    }

    pub(crate) fn mcp_token_proof(&self, session_id: &str, agent: &str, presented: Option<&str>) -> Option<McpTokenProof> {
        use sha2::{Digest, Sha256};
        use subtle::ConstantTimeEq;
        let tokens = self.mcp_tokens.lock().unwrap_or_else(|p| p.into_inner());
        let expected = tokens.get(&format!("{session_id}:{agent}"))?;
        let presented = presented?;
        bool::from(expected.as_bytes().ct_eq(presented.as_bytes()))
            .then(|| McpTokenProof(Sha256::digest(expected.as_bytes()).into()))
    }

    pub(crate) fn token_proof_is_current(&self, session: &str, agent: &str, proof: &McpTokenProof) -> bool {
        use sha2::{Digest, Sha256};
        use subtle::ConstantTimeEq;
        self.mcp_tokens.lock().unwrap_or_else(|p| p.into_inner()).get(&format!("{session}:{agent}"))
            .is_some_and(|token| bool::from(Sha256::digest(token.as_bytes()).as_slice().ct_eq(&proof.0)))
    }

    pub fn bind_app_state(&self, state: &Arc<crate::core::AppState>) {
        let _ = self.app_state.set(Arc::downgrade(state));
    }

    /// Register this launch's hook secret (see the `hook_token` field). Called
    /// once from `main.rs` after the token file is written.
    pub fn set_hook_token(&self, token: &str) {
        *self.hook_token.lock().unwrap_or_else(|p| p.into_inner()) = Some(token.to_string());
    }

    /// Does a `/hooks/*` caller hold this launch's hook secret? No secret
    /// registered → false (fail closed — the field doc says why); otherwise a
    /// constant-time compare, same as [`SignalingBridge::mcp_token_matches`].
    pub fn hook_token_matches(&self, presented: Option<&str>) -> bool {
        use subtle::ConstantTimeEq;
        let expected = self
            .hook_token
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        match (expected, presented) {
            (Some(expected), Some(presented)) => {
                expected.as_bytes().ct_eq(presented.as_bytes()).into()
            }
            _ => false,
        }
    }

    /// **Stop the ring where it stands** — rc3's Pause, minted at last.
    ///
    /// `SequencerCommand::Pause` and the whole held-queue machinery behind it
    /// shipped with NO producer: `cancel_session_turn` flipped the activity
    /// latch and nothing told the ring, so after an honoured interrupt the
    /// holder's `result` still completed its turn, the ring dealt the NEXT
    /// participant, and the user watched a fresh turn start under a ⏸ Paused
    /// banner. (If that turn then failed to settle, the escalation SIGKILLed
    /// everyone.)
    ///
    /// There is deliberately no `Resume` producer: a user message IS the
    /// release, and the ring's own `UserMessage`-while-paused arm does it —
    /// re-queuing the message so it keeps the mentions the user typed. A second
    /// release path would be two mechanisms for one job, which in this codebase
    /// is how the older one silently disables the newer.
    ///
    /// `try_send` like every ring notify: this runs inside the Stop path, which
    /// must not block on the ring's queue. A miss leaves the session in the
    /// behaviour it had before this existed.
    pub async fn notify_ring_pause(&self, session_id: &str) {
        let seq = self.session_sequencer.lock().await.get(session_id).cloned();
        if let Some(tx) = seq {
            if tx
                .try_send(crate::core::sequencer::SequencerCommand::Pause)
                .is_err()
            {
                tracing::warn!(
                    session_id,
                    "the pause did not reach the ring; it may deal one more turn"
                );
            }
        }
    }

    /// A halt that bot-hq declared under a participant's name: there is no tool
    /// result to wait for. main.rs routes it to `AppState::halt_declared`.
    pub fn notify_halt_acked(&self, session_id: &str, agent: &str) {
        let _ = self.event_tx.send(SignalingEvent::HaltAcked {
            session_id: session_id.to_string(),
            agent: agent.to_string(),
            incarnation: None,
            own: false,
            temporary: false,
        });
    }

    /// `own`: the declarer's `halt` / `mark_awaiting_user` tool RESULT landed
    /// in its own stream — the moment its residual generation can be
    /// interrupted without turning the tool ack into a rejection (round 8,
    /// A1b). Only the pump, which matched the result, says so.
    /// `temporary`: the halt was a TEMPORARY one by the halt tools' own rule
    /// (feedback #139) — only the pump, reading the declaration's own
    /// arguments, may say so; a host-declared halt is never one.
    pub fn notify_incarnation_halt_acked(&self, session_id: &str, agent: &str,
        incarnation: &Arc<crate::agents::incarnation::Incarnation>, own: bool, temporary: bool) {
        let _ = self.event_tx.send(SignalingEvent::HaltAcked {
            session_id: session_id.to_string(), agent: agent.to_string(),
            incarnation: Some(Arc::clone(incarnation)), own, temporary,
        });
    }

    /// A turn nobody dealt is running while another participant holds the
    /// ring (D3). Emitted by the pump; main.rs routes it to
    /// `AppState::stray_turn`.
    pub fn notify_stray_turn(&self, session_id: &str, agent: &str, epoch: u64,
        incarnation: &Arc<crate::agents::incarnation::Incarnation>) {
        let _ = self.event_tx.send(SignalingEvent::StrayTurn {
            session_id: session_id.to_string(),
            agent: agent.to_string(),
            epoch,
            incarnation: Arc::clone(incarnation),
            paused_stray: None,
        });
    }

    /// `agent` was stopped by its provider's limit, or works again after one:
    /// journaled as `provider_limit` (a default watch wakes on it).
    pub fn notify_provider_limit(&self, session_id: &str, agent: &str, account: &crate::core::provider_limits::ProviderAccount, detail: String) {
        let _ = self.event_tx.send(SignalingEvent::ProviderLimit {
            session_id: session_id.to_string(),
            agent: agent.to_string(),
            account: account.clone(),
            detail,
        });
    }

    /// What a provider reported of `account`'s windows: the newest is kept in
    /// memory, stored when [`Meters::observe`](crate::core::provider_limits::Meters::observe)
    /// says so, and a crossing is told to controllers. A failure is logged
    /// and costs the caller nothing.
    pub async fn note_provider_meters(&self, account: &crate::core::provider_limits::ProviderAccount, readings: &[crate::core::provider_limits::MeterReading]) {
        let now = chrono::Utc::now();
        let mut slot = self.provider_meters.lock().await;
        let meters = self.loaded_meters(&mut slot).await;
        let mut store = false;
        for reading in readings {
            let observed = meters.observe(account, reading, now);
            store |= observed.store;
            if let Some(detail) = observed.crossed {
                let _ = self.event_tx.send(SignalingEvent::ProviderMeter { account: account.clone(), detail });
            }
        }
        if !store {
            return;
        }
        // Written under the lock, so an older map never lands on a newer one.
        let Some(storage) = self.storage_handle().await else { return };
        let stored = match meters.to_store(now) {
            Ok(text) => storage.set_setting(crate::core::provider_limits::METERS_KEY, &text).await,
            Err(e) => Err(e.into()),
        };
        if let Err(e) = stored {
            tracing::warn!(?e, "the provider meters could not be stored");
        }
    }

    /// The newest reading of each account's windows, by account.
    pub async fn provider_meters(&self) -> Vec<crate::core::provider_limits::HeldMeter> {
        let mut slot = self.provider_meters.lock().await;
        self.loaded_meters(&mut slot).await.held()
    }

    /// The meters, read back from the last launch the first time.
    async fn loaded_meters<'a>(&self, slot: &'a mut Option<crate::core::provider_limits::Meters>) -> &'a mut crate::core::provider_limits::Meters {
        if slot.is_none() {
            let stored = match self.storage_handle().await {
                Some(storage) => storage.get_setting(crate::core::provider_limits::METERS_KEY).await.unwrap_or_else(|e| {
                    tracing::warn!(?e, "the stored provider meters could not be read");
                    None
                }),
                None => None,
            };
            *slot = Some(crate::core::provider_limits::Meters::restore(stored.as_deref()));
        }
        slot.get_or_insert_with(Default::default)
    }

    /// A model call of `agent` was seen while its session's Pause was in
    /// effect (#216 A4): journaled as `paused_usage` (a default watch wakes
    /// on it).
    pub fn notify_paused_usage(&self, session_id: &str, agent: &str, at: &str, source: &str) {
        let _ = self.event_tx.send(SignalingEvent::PausedUsage {
            session_id: session_id.to_string(),
            agent: agent.to_string(),
            at: at.to_string(),
            source: source.to_string(),
        });
    }

    /// A turn `agent`'s runtime started by itself while the session is
    /// PAUSED (#216 A2): `AppState::paused_stray_turn` stops it.
    pub fn notify_paused_stray_turn(&self, session_id: &str, agent: &str, epoch: u64, stray: u64,
        incarnation: &Arc<crate::agents::incarnation::Incarnation>) {
        let _ = self.event_tx.send(SignalingEvent::StrayTurn {
            session_id: session_id.to_string(),
            agent: agent.to_string(),
            epoch,
            incarnation: Arc::clone(incarnation),
            paused_stray: Some(stray),
        });
    }

    /// The ring reached a boundary with a stage pending: hand delivery to the
    /// app layer (main.rs routes this to `AppState::deliver_staged`).
    pub fn notify_staged_delivery_due(&self, session_id: &str) -> Weak<AtomicBool> {
        let finished = Arc::new(AtomicBool::new(false));
        let delivery = Arc::downgrade(&finished);
        let _ = self.event_tx.send(SignalingEvent::StagedDeliveryDue {
            session_id: session_id.to_string(), finished,
        });
        delivery
    }

    pub async fn finish_staged_delivery(&self, session_id: &str, finished: Arc<AtomicBool>) {
        if let Some(tx) = self.session_ring(session_id).await {
            let _ = tx.send(crate::core::sequencer::SequencerCommand::StageDeliveryFinished(finished)).await;
        }
    }

    /// A staged response was posted + released — the UI clears its toggle,
    /// draft, and just the picks for cards answered by this response.
    pub fn notify_stage_delivered(&self, session_id: &str, id: String, choice_ids: Vec<String>) {
        let _ = self.event_tx.send(SignalingEvent::StageDelivered {
            session_id: session_id.to_string(),
            id,
            choice_ids,
        });
    }

    pub fn notify_stage_merged(&self, session_id: &str) {
        let _ = self.event_tx.send(SignalingEvent::StageMerged { session_id: session_id.to_string() });
    }

    /// Tell the ring a STAGED user response now exists (or was withdrawn) —
    /// the Stage toggle (2026-08-15). The content stays in `AppState`; the
    /// ring holds only the flag and emits `StagedDeliveryDue` at the next
    /// turn boundary, where delivery cannot supersede a turn in flight.
    pub async fn notify_ring_stage(&self, session_id: &str, staged: bool) {
        let seq = self.session_sequencer.lock().await.get(session_id).cloned();
        if let Some(tx) = seq {
            let cmd = if staged {
                crate::core::sequencer::SequencerCommand::MessageStaged
            } else {
                crate::core::sequencer::SequencerCommand::MessageUnstaged
            };
            if tx.try_send(cmd).is_err() {
                tracing::warn!(
                    session_id,
                    staged,
                    "a stage notification did not reach the ring; the staged \
                     message waits for the next boundary the flag does reach"
                );
            }
        }
    }

    /// **Tell the ring the user spoke.** This is the RELEASE for a halt — the
    /// only one the sequencer has — and without it a parked question stops the
    /// cycle permanently.
    ///
    /// Shipped broken on 2026-08-13 for about two hours: `HaltDeclared` was
    /// wired with no release path, so the first `mark_awaiting_user` of a session
    /// halted the ring and nothing could restart it. The participants then ran
    /// on their initial prompt with no turn-taking and no delivery at all — 105
    /// messages and zero `participant_deliveries` rows in the session that caught
    /// it. Halting and releasing are two halves of one mechanism; ship them
    /// together or neither.
    ///
    /// **`mentions` is who the user named** (rc3 D17), already resolved to
    /// participant ids by the caller — the only caller that can, since it is the
    /// one holding the text and the session. Empty is the ordinary case.
    /// (This block sat on `notify_ring_gate` until round 12 — a merge put one
    /// function's doc on the other.)
    /// **`restarts_rotation` distinguishes a typed message from a tray/gate
    /// answer** (the starvation fix, 2026-08-27): a typed message resets the
    /// rotation to the front, an answer releases the ring and lets it step
    /// onward from the anchor. See the flag's doc on `SequencerCommand::
    /// UserMessage` for the measurement that forced the split.
    /// `answers_for`: the askers of the tray answers this release delivers
    /// (feedback #133) — empty for anything that is not an answer.
    /// `false`: no ring took it, its channel being full, closed or not there.
    pub async fn notify_ring_user_message(
        &self,
        session_id: &str,
        mentions: Vec<i64>,
        restarts_rotation: bool,
        answers_for: Vec<String>,
    ) -> bool {
        let seq = self.session_sequencer.lock().await.get(session_id).cloned();
        let Some(tx) = seq else { return false };
        let taken = tx
            .try_send(crate::core::sequencer::SequencerCommand::UserMessage {
                mentions,
                restarts_rotation,
                answers_for,
            })
            .is_ok();
        if !taken {
            tracing::warn!(
                session_id,
                "a user message did not reach the ring — a halted cycle will stay halted"
            );
        }
        taken
    }

    /// Record a `pass_turn` and say how many this participant has now made in
    /// the turn it holds (rc3 **D25**). `1` is the first and is legitimate.
    ///
    /// **The bound exists because the round cap cannot see this.** The cap counts
    /// LAPS of the ring, so a participant looping inside ONE turn — which is what
    /// a stale-epoch turn that never ends produces — spends real model calls
    /// while the counter it is supposed to trip stays at zero. Measured in
    /// `s-a4e9a1b4` on 2026-08-13: 141 `pass_turn` calls in the eight minutes
    /// after the last handover, one every two seconds, and the only thing that
    /// stopped it was the user watching.
    pub fn record_pass(&self, session_id: &str, agent: &str) -> u32 {
        let mut map = self
            .turn_passes
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let n = map.entry(format!("{session_id}:{agent}")).or_insert(0);
        *n += 1;
        *n
    }

    /// Forget a participant's pass count — called by the ring when it hands that
    /// participant a turn, which is the only event that makes a new pass
    /// legitimate.
    pub fn clear_passes(&self, session_id: &str, agent: &str) {
        self.turn_passes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&format!("{session_id}:{agent}"));
    }

    /// Whether a turn ring is reachable for this session — the observable half
    /// of [`Self::register_session_sequencer`], so the spawn-time join can be
    /// pinned by a test.
    /// Test-only since round 7 (2026-08-17): no production caller — kept as a test seam, not shipped.
    #[cfg(test)]
    pub async fn session_sequencer_registered(&self, session_id: &str) -> bool {
        self.session_sequencer.lock().await.contains_key(session_id)
    }

    /// Hand the bridge a Weak ref to the session's ActivityTracker so
    /// `set_session_awaiting` can refresh the derived activity the moment it
    /// flips the awaiting flag (emit AwaitingUser without waiting for the next
    /// `set_busy`). Weak — see the `session_activity` field doc.
    pub async fn register_session_activity(&self, session_id: String, tracker: Weak<ActivityTracker>) {
        self.session_activity.lock().await.insert(session_id, tracker);
    }

    fn work_hold_lock(&self, session_id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.work_hold_locks.lock().unwrap_or_else(|p| p.into_inner());
        Arc::clone(locks.entry(session_id.to_string()).or_default())
    }

    /// Register a starting session's tracker with its work-hold seed, as ONE
    /// step with respect to hold changes (EYES-2 f8d33987). `seed` reads the
    /// meeting state file INSIDE the lock: a hold change persisted before the
    /// read is in the seed; one persisted after it applies its tracker step
    /// under this same lock, after the registration, so it lands on the
    /// registered tracker instead of being overwritten by a stale seed.
    pub async fn register_session_activity_seeded(
        &self,
        session_id: String,
        tracker: &Arc<ActivityTracker>,
        seed: impl FnOnce() -> bool,
    ) {
        let lock = self.work_hold_lock(&session_id);
        let _ordered = lock.lock().await;
        tracker.set_work_hold(seed());
        self.register_session_activity(session_id, Arc::downgrade(tracker)).await;
    }

    /// Apply the meeting work hold to a live session (B(a), plan of
    /// s-fcf14763). The caller has ALREADY written it to the meeting state
    /// file and holds the session's meeting lock across this call
    /// (`MeetingRegistry::set_hold_live`), so two changes publish in the order
    /// they were persisted (EYES-2 b211990a). Order inside: the tracker latch
    /// first — it is AUTHORITATIVE for the ring's predicates whenever it
    /// exists, so a release the ring never hears cannot strand a hidden hold —
    /// then the ring's `WorkHold`, AWAITED with a bound rather than dropped
    /// on a full channel (it is the release's wake: the command serves what
    /// the hold kept waiting), then, on release only, a temporary halt that
    /// expired during the hold is re-armed so a past instant fires now.
    pub async fn set_work_hold(self: &Arc<Self>, session_id: &str, on: bool) -> WorkHoldDelivery {
        self.set_work_hold_within(session_id, on, WORK_HOLD_DELIVERY_TIMEOUT).await
    }

    pub(crate) async fn set_work_hold_within(self: &Arc<Self>, session_id: &str, on: bool, within: std::time::Duration) -> WorkHoldDelivery {
        // The tracker step is ordered against a starting session's seed
        // (`register_session_activity_seeded`); the ring send below is not —
        // the caller's meeting lock already orders hold changes among
        // themselves, and a starting ring seeds from the file.
        {
            let lock = self.work_hold_lock(session_id);
            let _ordered = lock.lock().await;
            let tracker = self.session_activity.lock().await.get(session_id).and_then(Weak::upgrade);
            if let Some(tracker) = &tracker {
                tracker.set_work_hold(on);
            }
        }
        let seq = self.session_sequencer.lock().await.get(session_id).cloned();
        let delivery = match seq {
            None => WorkHoldDelivery::NoRing,
            Some(tx) => match tokio::time::timeout(within, tx.send(crate::core::sequencer::SequencerCommand::WorkHold { on })).await {
                Ok(Ok(())) => WorkHoldDelivery::Delivered,
                Ok(Err(_)) => WorkHoldDelivery::Closed,
                Err(_) => {
                    tracing::warn!(session_id, on, "the work-hold change waited {within:?} for the ring and was not delivered; the tracker latch carries it");
                    WorkHoldDelivery::TimedOut
                }
            },
        };
        if !on {
            self.rearm_temporary_halt_for(session_id).await;
        }
        delivery
    }

    /// The slugs still finishing a turn (empty when no session is live).
    pub async fn busy_participants(&self, session_id: &str) -> Vec<String> {
        self.session_activity.lock().await.get(session_id).and_then(Weak::upgrade)
            .map(|t| t.busy_slugs()).unwrap_or_default()
    }

    /// Whether the live session's work is held for a meeting.
    pub async fn work_held(&self, session_id: &str) -> bool {
        self.session_activity.lock().await.get(session_id).and_then(Weak::upgrade)
            .is_some_and(|t| t.is_work_held())
    }

    /// Hand the bridge a Weak ref to the session's IPAV state — see the
    /// `session_phase` field for why the bridge needs to read a phase at all.
    pub async fn register_session_phase(
        &self,
        session_id: String,
        ipav: Weak<Mutex<crate::core::ipav::IpavState>>,
    ) {
        self.session_phase.lock().await.insert(session_id, ipav);
    }

    /// The session's current IPAV phase, or `None` if it was never registered
    /// (headless / tests) or has since closed. A `None` means the envelope goes
    /// out without a phase tag, which is honest: nothing knows what phase a dead
    /// session is in, and the row then records the untagged wire it will get.
    pub async fn current_session_phase(
        &self,
        session_id: &str,
    ) -> Option<crate::core::ipav::IpavPhase> {
        let ipav = self.session_phase.lock().await.get(session_id)?.upgrade()?;
        let phase = ipav.lock().await.current_phase;
        Some(phase)
    }

    /// Record which participants of a session can file findings — the reviewers
    /// the commit gate watches. Called once per spawn with the roster's own
    /// answer; an empty list means this session has no reviewer at all.
    pub fn register_session_reviewers(&self, session_id: String, slugs: Vec<String>) {
        self.session_reviewers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(session_id, slugs);
    }

    /// This session's reviewer slugs (empty when none are registered).
    pub(crate) fn session_reviewers(&self, session_id: &str) -> Vec<String> {
        self.session_reviewers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn is_reviewer(&self, session_id: &str, agent: &str) -> bool {
        self.session_reviewers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(session_id)
            .is_some_and(|slugs| slugs.iter().any(|s| s == agent))
    }

    /// Clear the awaiting flag for a session — called by core.broadcast when
    /// the user sends a message (which resumes the session).
    pub async fn clear_session_awaiting(&self, session_id: &str) {
        {
            let flags = self.session_awaiting.lock().await;
            if let Some(flag) = flags.get(session_id) {
                flag.store(false, Ordering::Release);
            }
            if let Some(mark) = self.awaiting_marks.lock().unwrap_or_else(|p| p.into_inner()).get_mut(session_id) {
                mark.unrecorded_halt = false;
            }
        }
        let tracker = self.session_activity.lock().await.get(session_id).and_then(Weak::upgrade);
        if let Some(tracker) = tracker {
            tracker.refresh();
        }
    }

    /// Drop ALL of a session's bridge-side per-session map state when it closes.
    /// Without this, the per-session maps grow unbounded across open→close cycles —
    /// each closed session leaks an entry (and dangling `Arc`s) for the process
    /// lifetime. Idempotent — absent entries are fine. Called from
    /// `core::close_session`.
    pub async fn unregister_session(&self, session_id: &str) {
        self.end_lines(session_id, None, None);
        // A controller's tools for the planner go with its session: a receipt of theirs is no
        // longer anybody's.
        self.native_tools.lock().unwrap_or_else(|p| p.into_inner()).retain(|(sid, _, _), _| sid != session_id);
        // An in-flight lifecycle/publication owner keeps the same lock across
        // close; retain it until its final strong reference is gone.
        self.participant_controls.lock().await.retain(|_, lock| lock.strong_count() > 0);
        // Keep an active preparation's lock through teardown/reopen; dead
        // entries are also pruned whenever another preparation starts.
        self.gate_preparations.lock().await.retain(|(sid, _), lock| sid != session_id || lock.strong_count() > 0);
        self.session_projects.lock().await.remove(session_id);
        self.review_reads.lock().unwrap_or_else(|p| p.into_inner()).remove(session_id);
        self.halt_handoffs.lock().unwrap_or_else(|p| p.into_inner()).remove(session_id);
        self.condition_starts.lock().unwrap_or_else(|p| p.into_inner()).remove(session_id);
        self.watch_handoffs.lock().unwrap_or_else(|p| p.into_inner()).retain(|(s, _, _), _| s != session_id);
        self.released_halts.lock().unwrap_or_else(|p| p.into_inner()).remove(session_id);
        {
            let mut flags = self.session_awaiting.lock().await;
            flags.remove(session_id);
            self.awaiting_marks.lock().unwrap_or_else(|p| p.into_inner()).remove(session_id);
        }
        self.session_activity.lock().await.remove(session_id);
        // The work-hold ordering lock goes with the session unless a hold
        // change or a startup step is holding it right now.
        self.work_hold_locks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|sid, lock| sid != session_id || Arc::strong_count(lock) > 1);
        self.session_phase.lock().await.remove(session_id);
        self.session_close_gate.lock().await.remove(session_id);
        self.agent_health
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(s, _), _| s != session_id);
        self.failing.lock().unwrap_or_else(|p| p.into_inner()).remove(session_id);
        // A gate still executing when its session closes: the mark goes with
        // the session (its guard's own drop is then a no-op). Nothing reads
        // `gate_status` for a closed session, and the watchdog must not count
        // a closed session's run as pending work.
        self.running_gates
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(s, _), _| s != session_id);
        self.reviewer_override
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(session_id);
        // pending — tokio Mutex of parked choices; a non-blocking ask_user_choice
        // leaves a Parked entry whose receiver was dropped. Drop this session's.
        self.pending
            .lock()
            .await
            .retain(|_, p| p.choice.session_id != session_id);
        // **The six that were never removed.** Sixteen per-session maps, each
        // needing its own line here, and six of them had none — found by reading
        // the registrations against this function rather than by anything going
        // wrong, which is the shape the audit calls "one map, one line, no type
        // saying so" (the fix for that is the PerSession registry, a refactor).
        //
        // `session_sequencer` is the expensive one: its `Sender` is the ring
        // task's last, so holding it here means `run_sequencer` never sees its
        // channel close and the task lives for the life of the process — one
        // orphan ring per closed session. `session_attention` is the visible
        // one: `get_session_runtime` seeds the UI chip from it, so REOPENING a
        // session id showed the previous run's attention badge.
        self.session_sequencer.lock().await.remove(session_id);
        self.turn_passes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|k, _| !k.starts_with(&format!("{session_id}:")));
        self.agent_rpc_seen
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(s, _), _| s != session_id);
        self.pending_override_requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|_, (s, _)| s != session_id);
        self.session_reviewers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(session_id);
        self.session_attention
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(session_id);
        self.mcp_tokens
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|k, _| !k.starts_with(&format!("{session_id}:")));
        self.refused_bodies.lock().unwrap().retain(|(sid, _), _| sid != session_id);
        // What each participant had seen of the session's docs (feedback #102)
        // dies with the session, from memory and, under the same lock, from
        // the store.
        {
            let mut seen = self.doc_seen.lock().await;
            seen.retain(|(sid, _, _), _| sid != session_id);
            self.forget_stored_doc_views(session_id).await;
        }
        // …and so do the reviewer's digest sources (feedback #76).
        self.cl_write_log
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(session_id);
        self.digest_cursor
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(sid, _), _| sid != session_id);
        // A push re-run's nonce (round 12) is consumed within its own run; a
        // closed session's leftover must not stay redeemable.
        self.push_nonces
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|_, pre| pre.session_id != session_id);
    }

    /// A3b: record that the agent ran `cl_rescan` or `cl_write_file` this
    /// session — a proxy for "persisted a learnings delta", which lifts the
    /// close-delta gate.
    pub async fn mark_cl_rescan(&self, session_id: &str) {
        self.session_close_gate
            .lock()
            .await
            .entry(session_id.to_string())
            .or_default()
            .cl_written = true;
    }

    /// #31: remember the concepts a CL write retired, so `staleness_sweep` can
    /// check the rest of the project's library for files still citing them.
    /// Bounded per session — a long session of rewrites can't grow unboundedly.
    /// `source` is the written file (project-relative).
    pub async fn record_retired_terms(
        &self,
        session_id: &str,
        project: &str,
        terms: Vec<String>,
        source: Option<&str>,
    ) {
        const MAX_RETIRED_PER_SESSION: usize = 60;
        if terms.is_empty() {
            return;
        }
        let mut gate = self.session_close_gate.lock().await;
        let state = gate.entry(session_id.to_string()).or_default();
        for term in terms {
            if state.retired.len() >= MAX_RETIRED_PER_SESSION {
                break;
            }
            if !state.retired.iter().any(|(p, t, _)| p == project && t == &term) {
                state.retired.push((project.to_string(), term, source.map(str::to_string)));
            }
        }
    }

    /// Remember a CL file this session wrote (feedback #38): the sweep skips
    /// it for WORD terms — it was just brought up to date by hand.
    pub(crate) async fn record_cl_write(&self, session_id: &str, project: &str, file_path: &str) {
        let mut gate = self.session_close_gate.lock().await;
        let state = gate.entry(session_id.to_string()).or_default();
        let entry = (project.to_string(), file_path.to_string());
        if !state.written.contains(&entry) {
            state.written.push(entry);
        }
    }

    /// #31 close-out staleness sweep: which OTHER CL files still cite a concept
    /// this session explicitly retired in a CL write, or the name of a CL
    /// file deleted or renamed since the session registered? Returns a capped,
    /// human-readable report the `close_session` handler surfaces ONCE, or
    /// `None` when there's nothing to say (no retired terms, no surviving hits,
    /// or already surfaced).
    ///
    /// Advisory by construction — it never blocks the close, it never edits, and
    /// it fires at most once per session. The gap it closes is mechanical, not
    /// disciplinary: the 2026-08-05 framing-rule session landed its decision in
    /// `decisions.md` and left `conventions.md:3` contradicting it for hours,
    /// with the "grep the old terms" rule live the whole time.
    pub async fn staleness_sweep(&self, session_id: &str) -> Option<String> {
        let (mut retired, written, head) = {
            let mut gate = self.session_close_gate.lock().await;
            let state = gate.entry(session_id.to_string()).or_default();
            if state.sweep_nudged {
                return None;
            }
            (state.retired.clone(), state.written.clone(), state.library_head.clone())
        };
        // Files removed or renamed in the library since the session began:
        // their names are retired terms too (feedback #38).
        if let (Some(lib), Some(head)) = (self.library_root(), head) {
            let gone = tokio::task::spawn_blocking(move || cl_write::library_files_removed_since(&lib, &head))
                .await
                .unwrap_or_default();
            for (project, name) in gone {
                if !retired.iter().any(|(p, t, _)| p == &project && t == &name) {
                    retired.push((project, name, None));
                }
            }
        }
        if retired.is_empty() {
            return None;
        }
        self.session_close_gate
            .lock()
            .await
            .entry(session_id.to_string())
            .or_default()
            .sweep_nudged = true;
        // Group by project; discard declarations subsequently retracted from
        // their source. Merely retaining a name in a retirement sentence is
        // intentional history, not evidence that the thing still exists.
        let mut by_project: HashMap<String, Vec<cl_write::RetiredTerm>> = HashMap::new();
        for (project, term, source) in retired {
            if let (Some(source), Some(root)) = (&source, self.cl_project_root(&project).await) {
                let still_declared = std::fs::read_to_string(root.join(source))
                    .map(|body| cl_write::declares_retirement(&body, &term))
                    .unwrap_or(false);
                if !still_declared {
                    continue;
                }
            }
            by_project
                .entry(project)
                .or_default()
                .push(cl_write::RetiredTerm { term, retired_by: source });
        }
        // A `_globals` write's ordinary words are looked for in the root's own
        // files and the session's project only (feedback #87 a-i); filenames
        // and paths still anywhere.
        let own_project = self.project_for_session(session_id).await;
        let mut hits: Vec<String> = Vec::new();
        for (project, terms) in by_project {
            let Some(root) = self.cl_project_root(&project).await else {
                continue;
            };
            let own: Vec<String> = written
                .iter()
                .filter(|(p, _)| p == &project)
                .map(|(_, f)| f.clone())
                .collect();
            let scope = if project == crate::storage::Project::GLOBALS {
                cl_write::WordScope::RootAndProject(own_project.clone().unwrap_or_default())
            } else {
                cl_write::WordScope::Whole
            };
            let found = tokio::task::spawn_blocking(move || {
                cl_write::sweep_project(&root, &project, &terms, &own, &scope)
            })
            .await
            .unwrap_or_default();
            hits.extend(found);
        }
        if hits.is_empty() {
            return None;
        }
        let total = hits.len();
        hits.truncate(cl_write::SWEEP_MAX_HITS);
        let more = total.saturating_sub(hits.len());
        let tail = if more > 0 {
            format!("\n…and {more} more.")
        } else {
            String::new()
        };
        Some(format!(
            "Close-out staleness sweep — this session's CL writes explicitly mark terms as retired (or CL files \
             were deleted or renamed) that OTHER library files still cite:\n{}{tail}\n\nEach \
             hit is either (a) a file that should have been updated with the change, or (b) a \
             legitimate historical mention. Fix actual stale claims with cl_edit_file; \
             historical mentions may remain. This report is advisory; the current close \
             request stands.",
            hits.join("\n")
        ))
    }

    /// `(cl_written, close_nudged)` for a session — the two facts rc3 D15's
    /// close epilogue needs to decide whether this session has already had its
    /// chance to write a learnings delta.
    ///
    /// **Read it BEFORE teardown.** [`Self::unregister_session`] drops the gate
    /// entry, so a caller that tears the session down first sees `(false,
    /// false)` and would ask an agent that already declined. A session with no
    /// entry has never touched the CL and was never nudged, which is what the
    /// default says.
    pub async fn close_gate_flags(&self, session_id: &str) -> (bool, bool) {
        let (mem_written, nudged) = {
            let gate = self.session_close_gate.lock().await;
            gate.get(session_id)
                .map(|s| (s.cl_written, s.close_nudged))
                .unwrap_or((false, false))
        };
        if mem_written {
            return (true, nudged);
        }
        // The in-memory flag is PER-PROCESS and a reopen respawns the process
        // (Batch 9 T5, dissect #10: close #1 said cl_written=true, the
        // respawned close #2 said false and re-nudged for a delta that had
        // been on disk for five minutes). Fall back to durable evidence: any
        // index-touched CL write for this session's project since the session
        // began. Fail-safe FALSE — an unreadable index must not suppress the
        // nudge.
        let durable = async {
            let storage = self.storage.lock().await.clone()?;
            let since = storage
                .get_session(session_id)
                .await
                .ok()
                .flatten()
                .map(|r| r.created_at)?;
            let project = self.project_for_session(session_id).await;
            storage
                .cl_written_since(project.as_deref(), &since)
                .await
                .ok()
        }
        .await
        .unwrap_or(false);
        (durable, nudged)
    }

    /// WS3 (2026-08-27): the session's open ADVISORY findings, surfaced ONCE at
    /// `close_session` so they stop dying silently — the user's pick on the
    /// 2026-08-27 review-layer scope question ("All three: + surface open
    /// advisories at session close"). Returns the capped list on the FIRST
    /// close attempt while open advisories exist, `None` afterwards or when
    /// there are none — advisory by construction, exactly like the staleness
    /// sweep: it can never hold a close shut, and the retry proceeds. The flag
    /// is set only when a report was actually produced, so a session that
    /// closes clean never burns its one surfacing on nothing.
    pub async fn open_advisories_report(&self, session_id: &str) -> Option<String> {
        let storage = self.storage.lock().await.clone()?;
        {
            let mut gate = self.session_close_gate.lock().await;
            let state = gate.entry(session_id.to_string()).or_default();
            if state.advisories_nudged {
                return None;
            }
        }
        let open = storage
            .findings_for_session(session_id)
            .await
            .ok()?
            .into_iter()
            .filter(|f| f.severity == "advisory" && f.status == "open")
            .collect::<Vec<_>>();
        if open.is_empty() {
            return None;
        }
        self.session_close_gate
            .lock()
            .await
            .entry(session_id.to_string())
            .or_default()
            .advisories_nudged = true;
        const SHOWN: usize = 10;
        let mut lines: Vec<String> = open
            .iter()
            .take(SHOWN)
            // Whole, not cut at 140 characters (feedback #87 b): the start of
            // a finding's text was all the executor could see of it.
            .map(|f| format!("- [{}] {}", f.finding_uid, f.summary.replace('\n', " ")))
            .collect();
        if open.len() > SHOWN {
            lines.push(format!("… and {} more (see the findings list)", open.len() - SHOWN));
        }
        Some(format!(
            "Before closing: {} open advisory finding(s) will archive undispositioned \
             with this session:\n{}\nDisposition each via disposition_finding (fixed / \
             rebutted), or relay what should outlive the session before approval. \
             This report is advisory; the current close request stands.",
            open.len(),
            lines.join("\n")
        ))
    }

    /// What closing the session would do with its own worktree now; `None` when
    /// it runs in none, or it cannot be read.
    async fn worktree_at_close(&self, session_id: &str) -> Option<crate::core::worktree_close::WorktreePreview> {
        let storage = self.storage.lock().await.clone()?;
        let row = storage.get_session(session_id).await.ok()??;
        let base = std::path::PathBuf::from(row.base_repo_path?);
        let worktree = std::path::PathBuf::from(row.working_repo_path?);
        tokio::task::spawn_blocking(move || crate::core::worktree_close::preview(&base, &worktree)).await.ok()?
    }

    /// The close card's recap (0081): everything the three close nudges used
    /// to surface one refusal at a time — the staleness sweep (demoted to a
    /// report line, F5), the open advisory findings, and whether a CL learnings
    /// delta was written this session — rendered ONCE, on the card the user
    /// reads and in the executor's tool result. Each sub-report still fires at
    /// most once per session (their flags), so a re-parked card after a Reject
    /// carries a shorter recap; the first one is in the channel either way.
    pub async fn close_recap(&self, session_id: &str) -> CloseRecap {
        let mut card: Vec<String> = Vec::new();
        let mut detail: Vec<String> = Vec::new();
        if let Some(sweep) = self.staleness_sweep(session_id).await {
            // Report-only (F5): the card gets one line, the executor gets the
            // hit list it can act on if any hit is real.
            let hits = sweep.lines().filter(|l| l.starts_with("  ")).count();
            card.push(format!(
                "Staleness sweep (advisory — historically vocabulary, not defects): {hits} file \
                 line(s) still use a term this session's CL writes retired; the executor has \
                 the list."
            ));
            detail.push(sweep);
        }
        if let Some(adv) = self.open_advisories_report(session_id).await {
            let n = adv
                .split_whitespace()
                .nth(2)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            card.push(format!(
                "{n} open advisory finding(s) will archive undispositioned with the session."
            ));
            detail.push(adv);
        }
        // Open BLOCKING findings too (feedback #73): the commit gate holds
        // them against a commit, not against a close, so an undispositioned
        // one archives with the session unless the recap names it — one whose
        // card is withdrawn as well, though it stops no commit.
        if let Some(storage) = self.storage.lock().await.clone() {
            let mut blocking = storage.findings_for_session(session_id).await.unwrap_or_default();
            blocking.retain(|f| f.status == "open" && f.severity == "blocking");
            if !blocking.is_empty() {
                card.push(format!(
                    "{} open BLOCKING finding(s) will archive undispositioned with the session.",
                    blocking.len()
                ));
                let list = blocking
                    .iter()
                    .map(|f| format!("- [{}] {}", f.finding_uid, f.summary.replace('\n', " ")))
                    .collect::<Vec<_>>()
                    .join("\n");
                detail.push(format!(
                    "Open blocking finding(s) — disposition each via disposition_finding (fixed / \
                     rebutted) before the close, or they archive as they stand:\n{list}"
                ));
            }
        }
        // What the close does with the session's own worktree: the files git
        // ignores there went with it and nobody was told.
        if let Some(line) = self.worktree_at_close(session_id).await.and_then(|seen| seen.card_line()) {
            detail.push(format!("{line} It is read again at the close itself."));
            card.push(line);
        }
        // Custom documents never promoted to the Context Library (feedback
        // #73): approved content that lives only in a session doc archives
        // with the session; the recap names them and the one call that carries
        // one over byte for byte.
        let unpromoted = self.unpromoted_custom_docs(session_id).await;
        if !unpromoted.is_empty() {
            let names = unpromoted
                .iter()
                .map(|d| match &d.promoted_to {
                    Some(to) => format!("`{}` (changed since its copy to {to})", d.slug),
                    None => format!("`{}`", d.slug),
                })
                .collect::<Vec<_>>()
                .join(", ");
            card.push(format!(
                "{} custom document(s) not in the Context Library — never promoted, or changed since — \
                 will archive with the session: {names}.",
                unpromoted.len()
            ));
            detail.push(format!(
                "Custom document(s) not in the Context Library — for each that should outlive the \
                 session, cl_write_file(project, file_path, session_doc: \"<slug>\") copies it byte \
                 for byte (a changed one is re-copied over its old copy); a scratch doc may simply \
                 archive:\n{}",
                unpromoted
                    .iter()
                    .map(|d| match (&d.promoted_to, &d.promoted_at) {
                        (Some(to), Some(at)) => format!(
                            "- `{}` ({} bytes, last written {}; copied to {to} at {at}, changed since)",
                            d.slug, d.body.len(), d.updated_at
                        ),
                        _ => format!("- `{}` ({} bytes, last written {}; never promoted)", d.slug, d.body.len(), d.updated_at),
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
        // Scheduled runs (feedback #66a; EYES 2f046a6f): a close CANCELS them —
        // nobody would be left to read their output — so the card says which
        // approved commands stop with it, before the user approves.
        let scheduled = self.scheduled_gates_for_session(session_id).await;
        if !scheduled.is_empty() {
            let list = scheduled
                .iter()
                .map(|r| {
                    format!(
                        "- {} · due {} UTC · `{}`",
                        &r.choice_id[..r.choice_id.len().min(8)],
                        r.run_not_before.as_deref().map(action_gate::window_time).unwrap_or_default(),
                        crate::policy::secret_scan::redact(r.command_text.as_deref().unwrap_or(""))
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            card.push(format!(
                "{} scheduled run(s) — approved commands waiting for their window — will be CANCELLED by \
                 this close and will not run.",
                scheduled.len()
            ));
            detail.push(format!(
                "Scheduled run(s) the close cancels — reject the close to let them run, or re-issue them \
                 in a later session:\n{list}"
            ));
        }
        let (cl_written, _) = self.close_gate_flags(session_id).await;
        card.push(if cl_written {
            "CL learnings delta: written this session.".to_string()
        } else {
            "CL learnings delta: NOT written this session (the executor was nudged once).".to_string()
        });
        CloseRecap { card: card.join("\n"), detail: detail.join("\n\n") }
    }

    /// Serialize the tool's read/nudge/recap/insert sequence. This key cannot
    /// collide with command keys (SHA-256 hex); the weak registry is shared.
    pub async fn close_request_guard(&self, session_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.gate_preparations.lock().await;
            locks.retain(|_, lock| lock.strong_count() > 0);
            let entry = locks.entry((session_id.to_string(), "close-request".to_string())).or_default();
            match entry.upgrade() {
                Some(lock) => lock,
                None => {
                    let lock = Arc::new(Mutex::new(()));
                    *entry = Arc::downgrade(&lock);
                    lock
                }
            }
        };
        lock.lock_owned().await
    }

    /// Queue an AGENT's close for the REVIEWER's read before the user's card
    /// (feedback #73 (2), the user's pick): the recap — the card text and its
    /// detail — is posted as the body row the reviewer must read, the reviewer
    /// is summoned, and the row sits QUEUED (kind `close`) until the reviewer's
    /// turn ends: `reviewer_turn_ended` then parks it for the user, or a
    /// blocking finding naming it withdraws it and the session keeps working.
    /// `None` when the agent has no reviewer in the session (a solo roster): the
    /// caller parks the card directly, as before. An existing queued or
    /// pending close card is returned instead of a second one.
    pub async fn queue_close_card(
        &self,
        session_id: &str,
        agent: &str,
        recap_card: &str,
        recap_detail: &str,
        archive: bool,
    ) -> Result<CloseQueue> {
        let storage = self
            .storage
            .lock()
            .await
            .clone()
            .ok_or_else(|| anyhow::anyhow!("storage not configured"))?;
        let Some(reviewer) = self.queued_reviewer(session_id, agent, None).await else {
            return Ok(CloseQueue::NoReviewer);
        };
        // A reviewer that is Stalled/Dead and not recently active cannot take
        // the read; waiting on its turn would leave the close stuck with no
        // card for the user (EYES d95f95c7). Park directly, and say so.
        let health = self.current_agent_health(session_id, &reviewer.slug);
        let down = health.as_deref().is_some_and(|h| h.eq_ignore_ascii_case("stalled") || h.eq_ignore_ascii_case("dead"))
            && !self.agent_rpc_recent(session_id, &reviewer.slug, findings::REVIEWER_LIVENESS_WINDOW);
        if down {
            return Ok(CloseQueue::ReviewerDown(reviewer.slug.clone()));
        }
        let close_kind = crate::storage::QuestionKind::Close.as_str();
        if let Some(existing) = storage
            .queued_gates_for_session(session_id)
            .await?
            .into_iter()
            .chain(storage.tray_entries_for_session(session_id).await?.into_iter().filter(|r| r.status == "pending"))
            .find(|r| r.kind == close_kind)
        {
            if existing.status == crate::storage::TRAY_STATUS_QUEUED {
                self.show_again_on_request(&storage, session_id, &existing, agent, reviewer.id).await;
            }
            return Ok(CloseQueue::Queued(existing.choice_id));
        }
        let choice_id = uuid::Uuid::new_v4().to_string();
        let action = if archive { "Close and archive" } else { "Close" };
        let question = crate::policy::secret_scan::redact_string(format!(
            "{action} this session? {agent} says the work is done.\n\n{recap_card}\n\n\
             Approve closes it (the close-out epilogue runs as usual); Reject keeps it \
             open — anything you type with the Reject is the next instruction."
        ));
        storage.insert_queued_close(session_id, &choice_id, agent, &question, archive).await?;
        let detail = if recap_detail.trim().is_empty() {
            String::new()
        } else {
            format!("\n\nDetail behind the recap:\n{recap_detail}")
        };
        let notice = format!(
            "{CLOSE_RECAP_QUEUED} (gate {choice_id}) — {agent}: {action} this \
             session.\n{recap_card}{detail}\n\n{REVIEWER} read the recap on this turn — what would \
             archive, what is still open. To keep the session open, file a `blocking` finding with \
             gate_id \"{choice_id}\" saying what must happen first. To let the close card park for \
             the user, end this turn with one line that says you read it. {}",
            action_gate::NOT_A_READ,
        );
        let Some(row) = crate::core::post_system_notice(
            &storage,
            Some(self),
            session_id,
            crate::storage::MessageKind::SystemNotice,
            notice,
            None,
        )
        .await
        else {
            let _ = storage.withdraw_queued_gate(&choice_id, "recap row could not be posted").await;
            anyhow::bail!("the close could not be queued: the recap row was not posted");
        };
        storage.set_tray_body_row(&choice_id, row.message_id()).await?;
        self.summon_participant(session_id, reviewer.id).await;
        Ok(CloseQueue::Queued(choice_id))
    }

    /// Park an AGENT's close for the user's word (0081): a `close` card in the
    /// gate slot — canonical Approve/Reject, the ring latched while it is up.
    /// Approve closes the session through the ordinary `SessionCloseRequest`;
    /// Reject posts a "keep working" row. No in-memory oneshot: a pending row
    /// with no parked oneshot is the post-restart shape `resolve_choice`
    /// already handles, so the card survives a relaunch like any gate.
    /// Returns the card's choice id. An identical pending card is returned
    /// instead of stacking a second one.
    pub async fn park_close_card(
        &self,
        session_id: &str,
        agent: &str,
        recap: &str,
        archive: bool,
    ) -> Result<String> {
        let storage = self
            .storage
            .lock()
            .await
            .clone()
            .ok_or_else(|| anyhow::anyhow!("storage not configured"))?;
        if let Some(existing) = storage
            .tray_entries_for_session(session_id)
            .await?
            .into_iter()
            .find(|r| r.status == "pending" && r.kind == crate::storage::QuestionKind::Close.as_str())
        {
            return Ok(existing.choice_id);
        }
        let choice_id = uuid::Uuid::new_v4().to_string();
        // F10: redacted here as well as at the store, so the card's event and
        // its row say the same thing (EYES N3). The recap is host-built counts
        // and flags today; this keeps it true if that ever changes.
        let action = if archive { "Close and archive" } else { "Close" };
        let question = crate::policy::secret_scan::redact_string(format!(
            "{action} this session? {agent} says the work is done.\n\n{recap}\n\n\
             Approve closes it (the close-out epilogue runs as usual); Reject keeps it \
             open — anything you type with the Reject is the next instruction."
        ));
        let options = vec!["Approve".to_string(), "Reject".to_string()];
        storage
            .insert_close_card(
                session_id,
                &choice_id,
                agent,
                &question,
                false,
                archive,
            )
            .await?;
        self.set_session_awaiting(session_id, agent, false).await;
        self.notify_ring_gate(session_id, &choice_id, true).await;
        let _ = self.event_tx.send(SignalingEvent::PendingChoice(PendingChoice {
            choice_id: choice_id.clone(),
            session_id: session_id.to_string(),
            agent: agent.to_string(),
            question,
            options,
            approval: Some(ApprovalContext {
                kind: ViolationKind::GenericApproval,
                action: "close_session".to_string(),
                detail: Some("close-card".to_string()),
                command: None,
            }),
        }));
        Ok(choice_id)
    }

    /// A3b: should the agent's `close_session` be soft-gated with a
    /// write-then-prune reminder instead of closing? True only on the FIRST
    /// close when adherence nudges are on and no CL write happened this session;
    /// records the nudge so the agent's NEXT `close_session` proceeds. False
    /// when nudges are off, the CL was touched, or we already nudged once.
    pub async fn should_nudge_close(&self, session_id: &str) -> bool {
        let storage = self.storage.lock().await.clone();
        let Some(storage) = storage else {
            return false; // no storage wired (test/pre-init) — never gate
        };
        if !storage.adherence_nudges_enabled().await {
            return false;
        }
        // The same evidence the recap reads (`close_gate_flags`): the
        // in-memory flag, else the durable one — a CL write this session made
        // BEFORE a relaunch. Reading the flag alone re-nudged a session whose
        // delta was on disk, while the card said "written this session"
        // (s-42bf34b3, 2026-10-13: the close after the relaunch).
        let (written, nudged) = self.close_gate_flags(session_id).await;
        if written || nudged {
            return false;
        }
        let mut gate = self.session_close_gate.lock().await;
        gate.entry(session_id.to_string()).or_default().close_nudged = true;
        true
    }

    // ---- Project helpers --------------------------------------------

    /// The live (registered, not yet closed) sessions of `project`, oldest
    /// id first — the sessions a rename or delete of the project would pull
    /// the floor from under (feedback #49: the command layer refuses while any
    /// exist, naming them).
    pub async fn live_sessions_of_project(&self, project: &str) -> Vec<String> {
        let mut ids: Vec<String> = self
            .session_projects
            .lock()
            .await
            .iter()
            .filter(|(_, p)| p.as_deref() == Some(project))
            .map(|(sid, _)| sid.clone())
            .collect();
        ids.sort();
        ids
    }

    /// Best-effort lookup. Returns the registered project (if any) or None
    /// if the session isn't registered yet.
    pub async fn project_for_session(&self, session_id: &str) -> Option<String> {
        self.session_projects
            .lock()
            .await
            .get(session_id)
            .cloned()
            .flatten()
    }

    /// Look up the registered project for `session_id` and, when a project
    /// is registered, resolve its CL root via storage's `cl_path_for_project`.
    /// Returns both because the callers that resolve project_root also pass
    /// the project name through to the underlying policy/audit fns.
    async fn resolve_project_and_root(
        &self,
        data_dir: &Path,
        session_id: &str,
    ) -> (Option<String>, Option<PathBuf>) {
        let project = self.project_for_session(session_id).await;
        let project_root = match project.as_deref() {
            Some(p) => {
                let storage = self.storage.lock().await.clone();
                match storage {
                    Some(storage) => storage.cl_path_for_project(data_dir, p).await.ok(),
                    None => None,
                }
            }
            None => None,
        };
        (project, project_root)
    }

    /// Load (resolve) policy for the given session. Falls back to default
    /// policy if data_dir isn't configured or the session isn't registered.
    /// Parse errors propagate — callers should map to a JSON-RPC error.
    pub async fn resolve_policy_for(&self, session_id: &str) -> Result<Policy> {
        let Some(data_dir) = self.data_dir.as_ref() else {
            return Ok(Policy::default());
        };
        let (project, project_root) = self.resolve_project_and_root(data_dir, session_id).await;
        Policy::resolve_at_root(
            data_dir,
            project.as_deref(),
            project_root.as_deref(),
            Some(session_id),
        )
    }

    /// Whether a Claude Code participant of `session_id` is spawned in
    /// Claude Code's sandbox, given the session's `resolved` policy (#217
    /// C2b-3; `policy::sandbox_choice`): an unresolvable policy reads the key
    /// alone from each tier and refuses where it is on or cannot be read.
    pub async fn sandbox_decision_for(
        &self,
        session_id: &str,
        resolved: &Result<Policy>,
    ) -> crate::policy::sandbox_choice::SandboxDecision {
        use crate::policy::sandbox_choice::{sandbox_decision, SandboxDecision};
        let Some(data_dir) = self.data_dir.as_ref() else {
            return match resolved {
                Ok(p) if p.sandbox == crate::policy::SandboxMode::On => SandboxDecision::On,
                _ => SandboxDecision::Off,
            };
        };
        let (project, project_root) = self.resolve_project_and_root(data_dir, session_id).await;
        sandbox_decision(resolved, data_dir, project.as_deref(), project_root.as_deref(), Some(session_id))
    }

    /// Delete the canonical session-policy snapshot. Called by
    /// `core::state::close_session` when the session closes — the snapshot is
    /// per-session state that must not leak into the next session (which
    /// re-seeds from the current blueprints). Idempotent; no-ops silently when
    /// the bridge has no `data_dir` (test bridges).
    pub async fn cleanup_session_policy(&self, session_id: &str) -> Result<()> {
        if let Some(data_dir) = &self.data_dir {
            crate::policy::session_policy::delete_session_policy(data_dir, session_id)?;
        }
        Ok(())
    }

    /// Direct access to the violations log (e.g., for the UI's recent-events
    /// panel). None when the bridge was constructed without a log.
    pub fn violations_log(&self) -> Option<&ViolationsLog> {
        self.violations.as_ref()
    }

    /// Audit `<data_dir>/config/general-policy.yaml` + the project's policy.yaml for
    /// mutations, honoring a non-default `projects.cl_path` when set. Wraps
    /// [`crate::policy::audit_policy_files_at_root`] for callers that only
    /// have a `(session_id, agent)` pair and don't want to thread storage
    /// through themselves. No-ops silently when the bridge has no `data_dir`.
    pub async fn audit_policy_files_for_session(
        &self,
        session_id: &str,
        caller_agent: &str,
    ) -> Result<()> {
        let Some(data_dir) = self.data_dir.as_ref() else {
            return Ok(());
        };
        let (project, project_root) = self.resolve_project_and_root(data_dir, session_id).await;
        crate::policy::audit_policy_files_at_root(
            data_dir,
            project.as_deref(),
            project_root.as_deref(),
            self.violations.as_ref(),
            session_id,
            caller_agent,
        )?;
        Ok(())
    }

    /// CL root path — used by callers that need to read auxiliary files
    /// (policy hash cache, etc.). None on test bridges built via `new()`.
    pub fn data_dir(&self) -> Option<&PathBuf> {
        self.data_dir.as_ref()
    }

    /// Stash the Tauri AppHandle once `setup()` has it. Idempotent — silently
    /// ignores a second call. Tests don't set this; internal MCP webview_*
    /// tools error with "AppHandle not initialized" when unset.
    pub fn set_app_handle(&self, handle: tauri::AppHandle) {
        let _ = self.app_handle.set(handle);
    }

    /// Get the stashed AppHandle. None until `setup()` runs, or in tests.
    pub fn app_handle(&self) -> Option<&tauri::AppHandle> {
        self.app_handle.get()
    }

    /// Stash the shared per-session terminal registry (same Arc as
    /// `AppState.terminals`). Idempotent, set once at setup.
    pub fn set_terminal_registry(&self, registry: Arc<crate::core::TerminalRegistry>) {
        let _ = self.terminals.set(registry);
    }

    /// The shared terminal registry. None until setup, or in tests — the
    /// terminal_* MCP tools error cleanly in that window.
    pub(crate) fn terminal_registry(&self) -> Option<&Arc<crate::core::TerminalRegistry>> {
        self.terminals.get()
    }

    /// Subscribe to all signaling events. The UI layer uses this to paint.
    pub fn subscribe(&self) -> broadcast::Receiver<SignalingEvent> {
        self.event_tx.subscribe()
    }

    pub(crate) fn notify_quiet_turn(&self, session_id: &str, agent: &str) {
        let _ = self.event_tx.send(SignalingEvent::QuietTurn { session_id: session_id.into(), agent: agent.into() });
    }

    /// Fire a `MessagePersisted` event. Called by the per-agent pumps + the
    /// user-broadcast helper after `storage.insert_message` returns the new
    /// row id. `wait_for_change` subscribes to these so callers need not poll —
    /// the plugin proxy's copy (`tauri_cmd/plugin_api.rs`) since the external
    /// driver was removed (2026-08-17).
    pub fn notify_message_persisted(&self, session_id: Arc<str>, message_id: i64) {
        let _ = self.event_tx.send(SignalingEvent::MessagePersisted {
            session_id,
            message_id,
        });
    }

    pub(crate) fn notify_ring_recovered(
        &self,
        session_id: &str,
        slug: &str,
        notice_id: Option<i64>,
        reason: String,
    ) {
        let _ = self.event_tx.send(SignalingEvent::RingRecovered {
            session_id: session_id.into(),
            slug: slug.into(),
            notice_id,
            reason,
        });
    }

    /// Fire a `HaltsCleared` event after pending awaiting-halt rows were flipped
    /// to answered, so the UI refetches `list_pending_tray` and the bell badge
    /// clears. Callers guard on `cleared > 0` so this only fires when a halt was
    /// actually pending. Fire-and-forget.
    pub fn notify_halts_cleared(&self, session_id: String) {
        let _ = self
            .event_tx
            .send(SignalingEvent::HaltsCleared { session_id });
    }

    /// Fire a `PauseStored` event once a session's Pause is in its durable
    /// record (#199), so the window re-reads who took it. Fire-and-forget.
    pub fn notify_pause_stored(&self, session_id: String) {
        let _ = self.event_tx.send(SignalingEvent::PauseStored { session_id });
    }

    pub(crate) fn notify_project_driver_worked(&self) {
        if let Some(app) = self.app_handle.get() {
            use tauri::Emitter;
            let _ = app.emit(crate::tauri_events::types::PROJECT_CHANGED, ());
        }
    }

    /// Fire a `SessionClosed` event after a session finished closing, so the UI
    /// can leave the closed session view + refresh its lists. An ended Driver
    /// changes the project list too, even before its replacement is made.
    pub async fn notify_session_closed(&self, session_id: String) {
        if let Some(app) = self.app_handle.get() {
            let storage = self.storage.lock().await.clone();
            if let Some(storage) = storage {
                match storage.project_driver_association(&session_id).await {
                    Ok(Some((_, false))) => crate::tauri_cmd::cl::emit_project_driver_changed(app),
                    Ok(_) => {}
                    Err(error) => tracing::warn!(%error, %session_id, "reading closed Driver association"),
                }
            }
        }
        let _ = self
            .event_tx
            .send(SignalingEvent::SessionClosed { session_id });
    }

    /// Called when the CURRENT close card wins its approval transition.
    /// Broadcasts a request; AppState's signaling subscriber processes it (kills agents,
    /// marks closed in storage). Fire-and-forget — by the time the agent
    /// reads our "ok" response, the subprocess might already be dying.
    pub fn request_session_close(&self, session_id: String, agent: String, archive: bool) {
        let _ = self.event_tx.send(SignalingEvent::SessionCloseRequest {
            session_id,
            agent,
            archive,
        });
    }

    /// Cast a participant's vote to advance the phase, and say what happened.
    ///
    /// **The phase moves only when every active participant has voted for the
    /// same state of the work** (migration 0062, the user's design). So this is
    /// a vote first and a transition second, and the caller has to be told which
    /// of the two it just did — the tool used to answer the literal string
    /// `"phase advanced"` unconditionally, which was true while the advance
    /// always happened and becomes false in the COMMON case now.
    ///
    /// ## Why this resolves synchronously instead of awaiting AppState
    ///
    /// Every input is in STORAGE, which this bridge already holds: the epoch and
    /// the electorate (0062), the fingerprint (`session_documents`), the target
    /// (the caller's argument). The live phase is in-memory `AppState` and is
    /// needed only to PERFORM an advance — which the agent does not wait on.
    ///
    /// The alternative was a `oneshot` on the event, and it is wrong for a
    /// reason recorded three lines from the handler it would attach to:
    /// `main.rs` says *"the slow work (close kills subprocesses) runs on a
    /// SEPARATE serial worker fed by an unbounded queue"*, and that worker takes
    /// `AgentAdvancePhase` and `SessionCloseRequest` off one FIFO. An agent
    /// awaiting there waits behind whatever is queued, including a close killing
    /// subprocesses. The rule in `tray.rs` is not "never block on a human" — it
    /// is **never block a tool call on something whose completion time you do
    /// not control**, and a serial worker carrying the slow work is exactly
    /// that.
    ///
    /// ## The one consequence, owned
    ///
    /// A crash between the vote landing and the event firing leaves a complete
    /// tally with the phase unmoved. It self-heals: the next `advance_phase`
    /// re-reads the same complete tally and re-fires. That is strictly better
    /// than the failure it replaces, which was telling an agent "advanced" when
    /// nothing had happened at all.
    pub async fn agent_advance_phase(
        &self,
        session_id: String,
        agent: String,
        target: String,
    ) -> PhaseAdvanceOutcome {
        let storage = { self.storage.lock().await.clone() };
        let Some(storage) = storage else {
            // No storage wired (tests, early boot): preserve the old
            // fire-and-forget behaviour rather than refusing an advance.
            let _ = self.event_tx.send(SignalingEvent::AgentAdvancePhase {
                session_id,
                agent,
                target: target.clone(),
            });
            return PhaseAdvanceOutcome::Advanced { target };
        };

        let me = match storage.participant_by_slug(&session_id, &agent).await {
            Ok(Some(p)) => p,
            _ => {
                // An unknown caller cannot be in the electorate, so it cannot
                // vote — but refusing outright would wedge a session whose
                // roster read failed. Fall back to the old behaviour.
                let _ = self.event_tx.send(SignalingEvent::AgentAdvancePhase {
                    session_id,
                    agent,
                    target: target.clone(),
                });
                return PhaseAdvanceOutcome::Advanced { target };
            }
        };

        // **`on_mention` holds the tool but sits outside the electorate.** Its
        // vote would count toward nothing while the tool said the phase moved,
        // and the actives would never vote because the advance looked done — a
        // dead phase with no signal. Refusing names the reason instead.
        if me.participation_mode != crate::storage::MODE_ACTIVE || !me.enabled {
            return PhaseAdvanceOutcome::Refused {
                reason: format!(
                    "you are `{}` in this session, which is outside the voting roster. \
                     Ask an active participant to call `advance_phase`, or raise it in \
                     the channel.",
                    me.participation_mode
                ),
            };
        }

        // A vote for the phase the session is ALREADY in moves nothing and
        // used to be recorded anyway ("your vote to advance to Verify is
        // recorded" — while in Verify; dissect #7). Refuse with the next move
        // named instead of banking a meaningless ballot.
        if let Some(current) = self.current_session_phase(&session_id).await {
            if current.name() == target {
                return PhaseAdvanceOutcome::Refused {
                    reason: format!(
                        "the session is already in {target} — a vote for the current \
                         phase moves nothing. Vote for the NEXT phase when your work \
                         crosses its boundary."
                    ),
                };
            }
        }

        // The same rule for the round (EYES, apply review): a failed epoch read
        // used to vote at epoch 0, where a stale round-0 ballot with the same
        // target and fingerprint would count beside it.
        let epoch = match storage.phase_epoch(&session_id).await {
            Ok(epoch) => epoch,
            Err(e) => {
                tracing::warn!(?e, %session_id, %agent, "reading the phase epoch failed");
                return PhaseAdvanceOutcome::Refused {
                    reason: format!(
                        "the session's phase round could not be read ({e:#}), so no vote was \
                         recorded. Call advance_phase again; if it keeps failing, tell the user."
                    ),
                };
            }
        };
        // **A state of the work that cannot be read is not voted on.** This
        // used to fall back to an empty fingerprint, so if the read failed for
        // everyone, every ballot "matched" and the phase could advance on a
        // tally about nothing (found while kill-testing the fingerprint,
        // s-d43b3630: a malformed query advanced the phase). Refusing costs the
        // voter one retry; the alternative is the vote's one guarantee gone.
        let fingerprint = match storage.phase_artifact_fingerprint(&session_id).await {
            Ok(fingerprint) => fingerprint,
            Err(e) => {
                tracing::warn!(?e, %session_id, %agent, "reading the phase documents' fingerprint failed");
                return PhaseAdvanceOutcome::Refused {
                    reason: format!(
                        "the state of the work could not be read ({e:#}), so no vote was \
                         recorded. Call advance_phase again; if it keeps failing, tell the user."
                    ),
                };
            }
        };
        // T6b: a re-vote on CHANGED work replaces an earlier ballot silently —
        // the agents inferred the invalidation by detective work (dissect #6:
        // four Plan votes, each discarded by the voter's own doc write, never
        // told). Detect the superseded ballot before casting and SAY so.
        let invalidated_prior = storage
            .latest_differently_fingerprinted_vote(&session_id, me.id, &target, &fingerprint, epoch)
            .await
            .ok()
            .flatten();
        if let Err(e) = storage
            .cast_phase_vote(&session_id, me.id, &target, &fingerprint, epoch)
            .await
        {
            tracing::warn!(?e, %session_id, %agent, "casting a phase vote failed");
        }
        let (voted, of) = storage
            .phase_vote_tally(&session_id, &target, &fingerprint, epoch)
            .await
            .unwrap_or((0, 0));

        match storage
            .all_active_voted_to_advance(&session_id, &target, &fingerprint, epoch)
            .await
        {
            Ok(true) => {
                let _ = self.event_tx.send(SignalingEvent::AgentAdvancePhase {
                    session_id,
                    agent,
                    target: target.clone(),
                });
                PhaseAdvanceOutcome::Advanced { target }
            }
            Ok(false) => PhaseAdvanceOutcome::VoteRecorded { target, voted, of, superseded: invalidated_prior.clone() },
            Err(e) => {
                tracing::warn!(?e, %session_id, "reading the phase tally failed");
                PhaseAdvanceOutcome::VoteRecorded { target, voted, of, superseded: invalidated_prior }
            }
        }
    }

    /// Publish an agent's context-window occupancy after a completed turn.
    /// Fire-and-forget; the UI subscriber maps it to `session:agent_context`.
    ///
    /// Call only with a known window — `context_window == 0` is rejected here
    /// as a last line of defence against a divide-by-zero reaching the UI.
    pub fn notify_agent_context(
        &self,
        session_id: String,
        agent: &str,
        used_tokens: u64,
        context_window: u64,
        compacts_at: Option<u64>,
    ) {
        if context_window == 0 {
            return;
        }
        let _ = self.event_tx.send(SignalingEvent::AgentContext {
            session_id,
            agent: agent.to_string(),
            used_tokens,
            context_window,
            compacts_at,
        });
    }

    pub fn notify_participant_changed(&self, session_id: &str, agent: &str) {
        let _ = self.event_tx.send(SignalingEvent::ParticipantChanged {
            session_id: session_id.into(), agent: agent.into(), context_reset: true,
        });
    }

    pub fn notify_participant_effort_changed(&self, session_id: &str, agent: &str) {
        let _ = self.event_tx.send(SignalingEvent::ParticipantChanged {
            session_id: session_id.into(), agent: agent.into(), context_reset: false,
        });
    }

    /// Publish an agent's retry-supervisor liveness change (B2). Fire-and-forget;
    /// the UI subscriber maps it to a `session:agent_health` event. `health` is
    /// the `AgentHealth::as_str` string ("running" / "retrying" / "dead").
    pub fn notify_agent_health(self: &Arc<Self>, session_id: String, agent: &str, health: &str) {
        self.update_agent_health(session_id, agent, |_| Some(health));
    }

    /// Decide from the current mark and publish through the usual recovery
    /// path. A clean finish must never overwrite a concurrent death.
    pub(crate) fn update_agent_health<'a>(
        self: &Arc<Self>, session_id: String, agent: &str,
        decide: impl FnOnce(Option<&str>) -> Option<&'a str>,
    ) {
        let health = {
            let mut cache = self.agent_health.lock().unwrap_or_else(|p| p.into_inner());
            let key = (session_id.clone(), agent.to_string());
            let Some(next) = decide(cache.get(&key).map(String::as_str)) else { return };
            cache.insert(key, next.to_string());
            next
        };
        // Batch 7: a recovered reviewer auto-clears any reviewer-down override —
        // the override is scoped to one down-incident, never persistent. Keyed on
        // the session's REGISTERED reviewers (rc3 D10) rather than on the literal
        // slug `rain`, which no participant is called any more.
        if health == "running" && self.is_reviewer(&session_id, agent) {
            self.reviewer_override
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&session_id);
            // A recovered reviewer also VOIDS any override request still
            // parked for the user — the down-incident it asked about is over,
            // and an approval landing later must not lift a future block.
            // Withdraw the tray row too (it un-parks the ring's gate latch);
            // spawned because this method is sync and the withdraw is not.
            let voided: Vec<String> = {
                let mut pending = self
                    .pending_override_requests
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                let ids: Vec<String> = pending
                    .iter()
                    .filter(|(_, (sid, _))| sid == &session_id)
                    .map(|(cid, _)| cid.clone())
                    .collect();
                for cid in &ids {
                    pending.remove(cid);
                }
                ids
            };
            if !voided.is_empty() {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    let bridge = Arc::clone(self);
                    handle.spawn(async move {
                        for cid in voided {
                            tracing::info!(
                                choice_id = %cid,
                                "reviewer recovered; withdrawing the parked override request"
                            );
                            bridge.withdraw_for_host(&cid, "the reviewer recovered").await;
                        }
                    });
                }
            }
        }
        // **A verdict that only ever reached the UI could not be read back**
        // (rc3 D26). The health map is in memory and the event is transient, so
        // once a window closed nothing recorded what bot-hq had CONCLUDED about
        // a participant — and a post-hoc dissection could not tell "the watchdog
        // called it stalled" from "the watchdog never ran". On 2026-08-13 that
        // ambiguity produced a wrong diagnosis of a live session: silence in the
        // log was read as the watchdog not firing, when the log was never going
        // to show it either way.
        //
        // INFO rather than debug: a transition is rare (a participant goes
        // stalled or recovers), it is exactly what someone reading a stalled
        // session wants, and `./start` tees the log to a file for that purpose.
        tracing::info!(
            session_id = %session_id,
            agent,
            health,
            "agent health"
        );
        let _ = self.event_tx.send(SignalingEvent::AgentHealth {
            session_id,
            agent: agent.to_string(),
            health: health.to_string(),
        });
    }

    /// Latest cached health for an agent ("running"/"retrying"/"stalled"/"dead"),
    /// or `None` if no transition has been reported (assume running — events fire
    /// only on change). Backs the Batch 7 fail-closed commit gate.
    pub fn current_agent_health(&self, session_id: &str, agent: &str) -> Option<String> {
        self.agent_health
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&(session_id.to_string(), agent.to_string()))
            .cloned()
    }

    /// Stamp "this agent just made a bridge RPC call". Called from the JSON-RPC
    /// tool dispatch — the single choke point every agent tool call crosses.
    pub fn note_agent_rpc(&self, session_id: &str, agent: &str) {
        self.agent_rpc_seen
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                (session_id.to_string(), agent.to_string()),
                std::time::Instant::now(),
            );
    }

    /// Whether the agent made any bridge RPC call within `within`. Overrides an
    /// event-derived Stalled/Dead verdict in the reviewer gate: activity on the
    /// wire is stronger evidence of liveness than the last health event.
    pub fn agent_rpc_recent(
        &self,
        session_id: &str,
        agent: &str,
        within: std::time::Duration,
    ) -> bool {
        self.agent_rpc_seen
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&(session_id.to_string(), agent.to_string()))
            .is_some_and(|t| t.elapsed() <= within)
    }

    /// Publish an idle-unflagged attention change. Deduped here (not at the
    /// caller): the watchdog re-evaluates every poll, so it calls this every
    /// 10s while the condition holds — only an actual transition reaches the
    /// wire. `state=None` clears. Mirrors `notify_agent_health`.
    pub fn notify_session_attention(&self, session_id: String, state: Option<&str>) {
        {
            let mut map = self
                .session_attention
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let changed = match state {
                Some(s) => map.insert(session_id.clone(), s.to_string()).as_deref() != Some(s),
                None => map.remove(&session_id).is_some(),
            };
            if !changed {
                return;
            }
        }
        let _ = self.event_tx.send(SignalingEvent::SessionAttention {
            session_id,
            state: state.map(str::to_string),
        });
    }

    /// Latest cached attention state for a session (`None` = clear / never set).
    pub fn current_session_attention(&self, session_id: &str) -> Option<String> {
        self.session_attention
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(session_id)
            .cloned()
    }

    /// The reviewer-down escape valve, as a REQUEST (vision alignment,
    /// 2026-08-14): the agent no longer overrides the block itself — it parks
    /// an Approve/Reject decision for the user and the session waits at the
    /// gate. Measured in `s-f6a441ff` (12:26Z): HANDS self-overrode with a
    /// four-line justification that was reasonable AND was still an agent
    /// asserting a path at a junction — "agents recommend; the user decides"
    /// is the vision's line, and a dead reviewer is a junction. The override
    /// takes effect only when the user picks Approve
    /// (`resolve_choice_confirmable` consumes the pending request); a
    /// recovered reviewer voids the request before it is answered.
    pub async fn override_reviewer_block(&self, session_id: &str, agent: &str, reason: &str) -> String {
        // One pending request per session — a duplicate call returns the
        // existing gate rather than stacking confusable prompts (the
        // action-gate's own rule).
        {
            let pending = self
                .pending_override_requests
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some((existing_choice, _)) = pending
                .iter()
                .find(|(_, (sid, _))| sid == session_id)
                .map(|(c, v)| (c.clone(), v.clone()))
            {
                return format!(
                    "override already requested (gate {existing_choice} pending) — the \
                     user's Approve/Reject decides; the outcome arrives out-of-band."
                );
            }
        }
        let parked = match self
            .ask_user_choice_inner(
                session_id.to_string(),
                agent.to_string(),
                format!(
                    "Reviewer is down — {agent} asks to override the review block.\n\n\
                     Reason: {reason}\n\nApprove lifts the commit block for this \
                     down-incident AND lets outward publishes (GitHub comments, PRs, \
                     releases) skip the reviewer's read: each still parks as its own \
                     Approve card for you, marked unreviewed, and any publish already \
                     queued for review is released to you now, except one that waits for a \
                     named reviewer who is well: that one stays queued for them. It \
                     auto-clears when the \
                     reviewer recovers. Reject keeps commits and outward publishes blocked \
                     until the reviewer is back."
                ),
                vec!["Approve".to_string(), "Reject".to_string()],
                Some(ApprovalContext {
                    kind: crate::policy::ViolationKind::GenericApproval,
                    action: format!("override reviewer-down block: {reason}"),
                    detail: Some("reviewer-override".to_string()),
                    command: None,
                }),
                None,
                false,
                true,
            )
            .await
        {
            Ok(p) => p,
            Err(e) => {
                return format!("could not park the override request: {e}");
            }
        };
        let choice_id = serde_json::from_str::<serde_json::Value>(&parked)
            .ok()
            .and_then(|v| {
                v.get("choice_id")
                    .and_then(|c| c.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_default();
        tracing::info!(
            session = %session_id,
            agent,
            reason = %reason,
            choice_id = %choice_id,
            "reviewer-down override REQUESTED; parked for the user's approval"
        );
        self.pending_override_requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                choice_id.clone(),
                (session_id.to_string(), reason.to_string()),
            );
        format!(
            "override REQUESTED — parked for the user's approval (gate {choice_id}); \
             the session waits at the gate. If approved, the block lifts for this \
             down-incident; if rejected, restore the reviewer or wait."
        )
    }

    /// The active reviewer-down override reason for a session, if any.
    pub fn reviewer_override_reason(&self, session_id: &str) -> Option<String> {
        self.reviewer_override
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(session_id)
            .cloned()
    }

    /// Publish a session's activity change (idle / busy / awaiting-user /
    /// cancelling). Fire-and-forget; the UI subscriber maps it to a
    /// `session:activity` event that gates the chat input + Cancel button.
    /// `state` is the `SessionActivity::as_str` string; `slot0_busy`/`slot1_busy`
    /// are the per-agent flags the UI uses to label which agent is working.
    pub fn notify_session_activity(
        &self,
        session_id: String,
        state: &str,
        slot0_busy: bool,
        slot1_busy: bool,
        busy_turns: Vec<crate::core::activity::BusyTurn>,
        pause_detail: Option<&str>,
    ) {
        self.persist_activity_event(&session_id, state, slot0_busy, slot1_busy);
        let _ = self.event_tx.send(SignalingEvent::SessionActivity {
            session_id,
            state: state.to_string(),
            slot0_busy,
            slot1_busy,
            busy_slots: busy_turns.iter().map(|turn| turn.slot).collect(),
            busy_turns,
            pause_detail: pause_detail.map(str::to_string),
        });
    }

    /// Mirror an activity transition into `activity_events` so the state side of
    /// the timeline outlives the UI that consumed it (migration 0042).
    ///
    /// Called from `ActivityTracker::recompute_locked`, which is SYNCHRONOUS and
    /// holds its state mutex — so the write is detached rather than awaited. Two
    /// consequences, both deliberate:
    ///
    /// * `Handle::try_current()` rather than a bare `tokio::spawn`. The tracker's
    ///   mutators (`set_busy`, `set_paused`, `refresh`) are plain `&self` methods
    ///   and nothing guarantees a runtime is entered at every call site; a bare
    ///   spawn would panic there. No runtime → no row, never a panic.
    /// * Ordering between detached writes is not guaranteed, which is why the
    ///   row carries its own `recorded_at` and queries sort by `id`.
    ///
    /// Fail-open throughout: this decorates a signal that gates the chat input,
    /// and losing telemetry must never disturb it.
    fn persist_activity_event(
        &self,
        session_id: &str,
        state: &str,
        slot0_busy: bool,
        slot1_busy: bool,
    ) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        // `try_lock`, not `lock().await`: this fn is sync. Every holder of this
        // mutex does clone-and-drop, so the window is nanoseconds and a miss is
        // vanishingly rare — but when it happens the row is dropped rather than
        // blocking the activity signal on it. `Storage` is a cheap handle clone
        // (connection pool), so what crosses into the task is not the mutex.
        let Some(storage) = self.storage.try_lock().ok().and_then(|g| g.clone()) else {
            return;
        };
        let session_id = session_id.to_string();
        let state = state.to_string();
        handle.spawn(async move {
            if let Err(e) = storage
                .insert_activity_event(&session_id, &state, slot0_busy, slot1_busy)
                .await
            {
                tracing::warn!(?e, %session_id, %state, "persisting activity event failed");
            }
        });
    }
}

#[cfg(test)]
mod phase_vote_tests {
    use super::*;
    use crate::storage::Storage;

    async fn seeded(n: usize) -> (std::sync::Arc<SignalingBridge>, Storage) {
        let bridge = SignalingBridge::new();
        let storage = Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage.ensure_session_roster("s1", n).await.unwrap();
        (bridge, storage)
    }

    /// **The feature, as one assertion.** The executor voting does NOT move the
    /// phase, and the tool says so — this is the turn the reviewer gets, and
    /// the string is what stops the agent acting as though it already advanced.
    #[tokio::test]
    async fn one_vote_of_two_records_without_advancing() {
        let (bridge, _s) = seeded(crate::storage::MAX_SESSION_PARTICIPANTS).await;
        let out = bridge
            .agent_advance_phase("s1".into(), "hands".into(), "Plan".into())
            .await;
        assert_eq!(
            out,
            PhaseAdvanceOutcome::VoteRecorded { target: "Plan".into(), voted: 1, of: 2, superseded: None }
        );
        let msg = out.message("Investigate");
        assert!(msg.starts_with("NOT ADVANCED"), "the refusal must be the first token: {msg}");
        assert!(msg.contains("still in Investigate"), "it must name the CURRENT phase: {msg}");
        assert!(msg.contains("Do NOT act as though you are in Plan"), "{msg}");
    }

    /// The second vote completes it, and only then does the phase move.
    #[tokio::test]
    async fn the_last_vote_advances() {
        let (bridge, _s) = seeded(crate::storage::MAX_SESSION_PARTICIPANTS).await;
        let mut sub = bridge.subscribe();
        bridge.agent_advance_phase("s1".into(), "hands".into(), "Plan".into()).await;
        assert!(
            sub.try_recv().is_err(),
            "an incomplete tally must NOT fire the advance event"
        );
        let out = bridge
            .agent_advance_phase("s1".into(), "eyes".into(), "Plan".into())
            .await;
        assert_eq!(out, PhaseAdvanceOutcome::Advanced { target: "Plan".into() });
        assert!(
            matches!(sub.try_recv(), Ok(SignalingEvent::AgentAdvancePhase { .. })),
            "a complete tally is what fires the advance"
        );
        assert!(out.message("Investigate").starts_with("ADVANCED"));
    }

    /// **`on_mention` holds the tool and is outside the electorate.** Accepting
    /// its vote would count it toward nothing while the tool reported an
    /// advance, and the actives would never vote because the phase looked moved
    /// — a dead phase with no signal anywhere.
    #[tokio::test]
    async fn an_on_mention_participant_is_refused_not_silently_counted() {
        let (bridge, storage) = seeded(crate::storage::MAX_SESSION_PARTICIPANTS).await;
        sqlx::query("UPDATE session_participants SET participation_mode = 'on_mention' WHERE slug = 'eyes'")
            .execute(storage.pool())
            .await
            .unwrap();
        let out = bridge
            .agent_advance_phase("s1".into(), "eyes".into(), "Plan".into())
            .await;
        assert!(matches!(out, PhaseAdvanceOutcome::Refused { .. }), "{out:?}");
        assert!(out.message("Investigate").starts_with("REFUSED"));
        let n: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM phase_votes")
            .fetch_one(storage.pool())
            .await
            .unwrap();
        assert_eq!(n.0, 0, "a refused vote must not be recorded");
    }

    /// Solo: the one active participant IS the electorate, so its vote advances
    /// immediately. Without this the feature would deadlock every solo session.
    #[tokio::test]
    async fn a_solo_session_advances_on_the_first_vote() {
        let (bridge, _s) = seeded(1).await;
        let out = bridge
            .agent_advance_phase("s1".into(), "hands".into(), "Plan".into())
            .await;
        assert_eq!(out, PhaseAdvanceOutcome::Advanced { target: "Plan".into() });
    }

    /// A vote is about a state of the work; when that state cannot be read, no
    /// ballot is cast. The read used to fall back to an empty fingerprint, on
    /// which every participant's vote agreed — so a failing read let the phase
    /// advance. Putting the `unwrap_or_default()` back turns this red.
    #[tokio::test]
    async fn an_unreadable_state_of_the_work_is_not_voted_on() {
        let (bridge, storage) = seeded(crate::storage::MAX_SESSION_PARTICIPANTS).await;
        sqlx::query("DROP TABLE session_documents").execute(storage.pool()).await.unwrap();
        for who in ["hands", "eyes"] {
            let out = bridge.agent_advance_phase("s1".into(), who.into(), "Plan".into()).await;
            match out {
                PhaseAdvanceOutcome::Refused { reason } => {
                    assert!(reason.contains("could not be read") && reason.contains("no vote was"), "{reason}")
                }
                other => panic!("{who}: a vote on an unreadable state must be refused, got {other:?}"),
            }
        }
        let votes: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM phase_votes WHERE session_id = 's1'")
            .fetch_one(storage.pool())
            .await
            .unwrap();
        assert_eq!(votes.0, 0, "nothing was cast");
    }

    /// The same for the ROUND: a failed epoch read used to vote at epoch 0.
    /// Putting `unwrap_or(0)` back turns this red.
    #[tokio::test]
    async fn an_unreadable_phase_round_is_not_voted_on() {
        let (bridge, storage) = seeded(crate::storage::MAX_SESSION_PARTICIPANTS).await;
        sqlx::query("ALTER TABLE sessions RENAME COLUMN phase_epoch TO phase_epoch_unreadable")
            .execute(storage.pool())
            .await
            .unwrap();
        let out = bridge.agent_advance_phase("s1".into(), "hands".into(), "Plan".into()).await;
        match out {
            PhaseAdvanceOutcome::Refused { reason } => {
                assert!(reason.contains("phase round could not be read") && reason.contains("no vote was"), "{reason}")
            }
            other => panic!("a vote in an unreadable round must be refused, got {other:?}"),
        }
        let votes: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM phase_votes WHERE session_id = 's1'")
            .fetch_one(storage.pool())
            .await
            .unwrap();
        assert_eq!(votes.0, 0, "nothing was cast");
    }

    /// **Editing the work invalidates the votes cast on it** — end to end, not
    /// at the storage layer. The reviewer votes, the author rewrites the doc,
    /// and the tally reopens because the fingerprint moved.
    #[tokio::test]
    async fn rewriting_the_work_reopens_a_completed_tally() {
        let (bridge, storage) = seeded(crate::storage::MAX_SESSION_PARTICIPANTS).await;
        bridge.agent_advance_phase("s1".into(), "eyes".into(), "Plan".into()).await;
        storage
            .upsert_session_document("s1", "investigate", "findings", Some("investigate"))
            .await
            .unwrap();
        let out = bridge
            .agent_advance_phase("s1".into(), "hands".into(), "Plan".into())
            .await;
        assert_eq!(
            out,
            PhaseAdvanceOutcome::VoteRecorded { target: "Plan".into(), voted: 1, of: 2, superseded: None },
            "the reviewer's vote was cast on work that has since changed, so only \
             the fresh vote counts and the tally reopens"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// EYES-2 f8d33987: a hold change that lands while a session is starting
    /// — between the seed's read and the tracker's publication — is applied
    /// to the registered tracker AFTER the seed, in both directions, instead
    /// of being overwritten by the stale seed. The interleaving is forced: the
    /// test holds the ordering lock where the startup step holds it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_hold_change_during_startup_is_not_overwritten_by_the_seed() {
        for (stale_seed, change) in [(false, true), (true, false)] {
            let bridge = SignalingBridge::new();
            let tracker = crate::core::ActivityTracker::new(
                "s1", Arc::new(std::sync::atomic::AtomicBool::new(false)), Arc::clone(&bridge), vec!["hands".into()]);
            // Startup is mid-step: it holds the ordering lock and has read a
            // seed that is about to go stale.
            let lock = bridge.work_hold_lock("s1");
            let startup = lock.lock().await;
            let applying = {
                let bridge = Arc::clone(&bridge);
                tokio::spawn(async move { bridge.set_work_hold_within("s1", change, std::time::Duration::from_millis(50)).await })
            };
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            assert!(!applying.is_finished(), "the change waits for the startup step");
            tracker.set_work_hold(stale_seed);
            bridge.register_session_activity("s1".into(), Arc::downgrade(&tracker)).await;
            drop(startup);
            applying.await.unwrap();
            assert_eq!(tracker.is_work_held(), change, "seed {stale_seed}: the newer change wins");
        }
    }

    /// The real startup step seeds inside the lock: a change persisted BEFORE
    /// the seed's read is in the seed itself.
    #[tokio::test]
    async fn the_startup_seed_is_read_inside_the_ordering_step() {
        let bridge = SignalingBridge::new();
        let tracker = crate::core::ActivityTracker::new(
            "s1", Arc::new(std::sync::atomic::AtomicBool::new(false)), Arc::clone(&bridge), vec!["hands".into()]);
        bridge.register_session_activity_seeded("s1".into(), &tracker, || true).await;
        assert!(tracker.is_work_held());
        assert!(bridge.work_held("s1").await, "registered and seeded in one step");
    }

    #[test]
    fn agent_health_registry_round_trips() {
        // Batch 7: notify_agent_health caches health per (session, agent); the
        // fail-closed commit gate reads it via current_agent_health.
        let bridge = SignalingBridge::new();
        assert_eq!(
            bridge.current_agent_health("s1", "eyes"),
            None,
            "unset = None (assume running; events fire only on change)"
        );
        bridge.notify_agent_health("s1".into(), "eyes", "stalled");
        assert_eq!(
            bridge.current_agent_health("s1", "eyes").as_deref(),
            Some("stalled")
        );
        // Latest write wins (recovery overwrites).
        bridge.notify_agent_health("s1".into(), "eyes", "running");
        assert_eq!(
            bridge.current_agent_health("s1", "eyes").as_deref(),
            Some("running")
        );
        // Distinct agents + sessions stay independent.
        assert_eq!(bridge.current_agent_health("s1", "hands"), None);
        assert_eq!(bridge.current_agent_health("s2", "eyes"), None);
    }

    /// **Every per-session map is actually emptied** (round-2 audit, R2).
    ///
    /// `unregister_session` has sixteen drain lines and, before this, ONE was
    /// pinned — `closing_a_session_unregisters_its_phase` below asserts on
    /// `session_phase` alone, and `session_sequencer` turned out to be covered
    /// from `sequencer.rs`'s own module. The reviewer cut the other fourteen in
    /// one go, with `session_phase` deliberately left in the cut set as a
    /// positive control, and the suite reported `1164 passed; 1 failed` — the
    /// control. Fourteen drains deleted green, including `session_attention`,
    /// whose absence was a USER-VISIBLE bug batch 1 had just fixed (reopening a
    /// session id showed the previous run's attention badge).
    ///
    /// Seeded by writing the maps directly rather than through sixteen
    /// registration APIs: this is a test of the DRAIN, and routing through the
    /// registrations would make it fail for reasons that are not the drain's.
    #[tokio::test]
    async fn unregister_session_empties_every_per_session_map() {
        let b = SignalingBridge::new();
        let sid = "s-doomed";
        let keep = "s-survivor";

        // Seed both sessions into all sixteen maps. `keep` is the negative
        // control: a drain that over-reaches (clear() instead of remove()) is
        // as wrong as one that never runs, and only a second session shows it.
        for s in [sid, keep] {
            b.session_projects
                .lock()
                .await
                .insert(s.into(), Some("p".into()));
            b.session_awaiting
                .lock()
                .await
                .insert(s.into(), Arc::new(AtomicBool::new(true)));
            b.awaiting_marks.lock().unwrap().insert(s.into(), Default::default());
            b.session_activity.lock().await.insert(s.into(), Weak::new());
            b.review_reads.lock().unwrap().insert(s.into(), Default::default());
            b.work_hold_locks.lock().unwrap().insert(s.into(), Arc::new(Mutex::new(())));
            b.session_phase.lock().await.insert(s.into(), Weak::new());
            b.session_close_gate
                .lock()
                .await
                .insert(s.into(), CloseGateState::default());
            b.session_sequencer
                .lock()
                .await
                .insert(s.into(), tokio::sync::mpsc::channel(1).0);
            b.pending.lock().await.insert(
                format!("{s}-choice"),
                Parked {
                    tx: tokio::sync::oneshot::channel().0,
                    choice: PendingChoice {
                        choice_id: format!("{s}-choice"),
                        session_id: s.into(),
                        agent: "hands".into(),
                        question: "q".into(),
                        options: vec!["a".into()],
                        approval: None,
                    },
                    gate: false,
                },
            );
            b.agent_health
                .lock()
                .unwrap()
                .insert((s.into(), "hands".into()), "running".into());
            b.turns_fail(s, "hands", FailingOn::Other, "a line", "claude ~/.claude".into(), None);
            b.agent_rpc_seen
                .lock()
                .unwrap()
                .insert((s.into(), "hands".into()), std::time::Instant::now());
            b.reviewer_override
                .lock()
                .unwrap()
                .insert(s.into(), "why".into());
            b.turn_passes.lock().unwrap().insert(format!("{s}:hands"), 1);
            b.pending_override_requests
                .lock()
                .unwrap()
                .insert(format!("{s}-req"), (s.into(), "hands".into()));
            b.session_reviewers
                .lock()
                .unwrap()
                .insert(s.into(), vec!["eyes".into()]);
            b.session_attention
                .lock()
                .unwrap()
                .insert(s.into(), "idle_unflagged".into());
            b.mcp_tokens
                .lock()
                .unwrap()
                .insert(format!("{s}:hands"), "tok".into());
            b.keep_body(
                (s.into(), "hands".into()),
                refused_body::Destination::Library { project: "example".into(), file: "notes.md".into() },
                refused_body::Source::Text("draft".into()), None,
            ).unwrap();
            b.doc_seen.lock().await.insert(
                (s.into(), "hands".into(), "plan".into()),
                session_docs::DocSeen { version: "v".into(), covered_to: usize::MAX },
            );
            b.cl_write_log.lock().unwrap().insert(s.into(), std::collections::VecDeque::new());
            b.digest_cursor
                .lock()
                .unwrap()
                .insert((s.into(), "eyes".into()), turn_digest::DigestCursor::default());
            // A gate still executing: the mark is inserted directly, so no
            // guard removes it behind the test's back.
            b.running_gates.lock().unwrap().insert(
                (s.into(), "gate".into()),
                GateRunInfo {
                    started: std::time::Instant::now(),
                    started_at: "2026-10-03T00:00:00Z".into(),
                    limit: std::time::Duration::from_secs(120),
                },
            );
        }

        b.unregister_session(sid).await;

        // `(map, still-holds-doomed, still-holds-survivor)` — both directions
        // per map, because a drain can fail two ways and only one of them is
        // the absent line. `clear()` where `remove()` was meant empties the map
        // for every LIVE session too, and a length check cannot tell the two
        // apart.
        let mut report: Vec<(&str, bool, bool)> = Vec::new();
        // The predicate is a token pattern, not a closure argument: a closure
        // passed INTO a macro has no call site to infer its parameter from, so
        // every one of the sixteen would need a spelled-out map type.
        macro_rules! check {
            ($name:literal, $guard:expr, |$m:ident, $s:ident| $body:expr) => {{
                let g = $guard;
                let probe = |$s: &str| -> bool {
                    let $m = &*g;
                    $body
                };
                report.push(($name, probe(sid), probe(keep)));
            }};
        }
        check!("session_projects", b.session_projects.lock().await, |m, s| {
            m.contains_key(s)
        });
        check!("session_awaiting", b.session_awaiting.lock().await, |m, s| {
            m.contains_key(s)
        });
        check!("awaiting_marks", b.awaiting_marks.lock().unwrap(), |m, s| {
            m.contains_key(s)
        });
        check!("session_activity", b.session_activity.lock().await, |m, s| {
            m.contains_key(s)
        });
        check!("work_hold_locks", b.work_hold_locks.lock().unwrap(), |m, s| {
            m.contains_key(s)
        });
        check!("session_phase", b.session_phase.lock().await, |m, s| {
            m.contains_key(s)
        });
        check!(
            "session_close_gate",
            b.session_close_gate.lock().await,
            |m, s| m.contains_key(s)
        );
        check!(
            "session_sequencer",
            b.session_sequencer.lock().await,
            |m, s| m.contains_key(s)
        );
        check!("pending", b.pending.lock().await, |m, s| {
            m.values().any(|p| p.choice.session_id == s)
        });
        check!("agent_health", b.agent_health.lock().unwrap(), |m, s| {
            m.keys().any(|(k, _)| k == s)
        });
        check!("failing", b.failing.lock().unwrap(), |m, s| m.contains_key(s));
        check!("agent_rpc_seen", b.agent_rpc_seen.lock().unwrap(), |m, s| {
            m.keys().any(|(k, _)| k == s)
        });
        check!(
            "reviewer_override",
            b.reviewer_override.lock().unwrap(),
            |m, s| m.contains_key(s)
        );
        check!("turn_passes", b.turn_passes.lock().unwrap(), |m, s| {
            m.keys().any(|k| k.starts_with(&format!("{s}:")))
        });
        check!(
            "pending_override_requests",
            b.pending_override_requests.lock().unwrap(),
            |m, s| m.values().any(|(owner, _)| owner == s)
        );
        check!(
            "session_reviewers",
            b.session_reviewers.lock().unwrap(),
            |m, s| m.contains_key(s)
        );
        check!(
            "session_attention",
            b.session_attention.lock().unwrap(),
            |m, s| m.contains_key(s)
        );
        check!("mcp_tokens", b.mcp_tokens.lock().unwrap(), |m, s| {
            m.keys().any(|k| k.starts_with(&format!("{s}:")))
        });
        check!("running_gates", b.running_gates.lock().unwrap(), |m, s| {
            m.keys().any(|(k, _)| k == s)
        });
        check!("refused_bodies", b.refused_bodies.lock().unwrap(), |m, s| {
            m.keys().any(|(k, _)| k == s)
        });
        check!("doc_seen", b.doc_seen.lock().await, |m, s| {
            m.keys().any(|(k, _, _)| k == s)
        });
        check!("cl_write_log", b.cl_write_log.lock().unwrap(), |m, s| {
            m.contains_key(s)
        });
        check!("digest_cursor", b.digest_cursor.lock().unwrap(), |m, s| {
            m.keys().any(|(k, _)| k == s)
        });
        check!("review_reads", b.review_reads.lock().unwrap(), |m, s| {
            m.contains_key(s)
        });

        // Tracks THIS test's manual `check!` list, so it moves when a map is
        // legitimately added or removed — 16 until round 6 deleted
        // `session_open_blocking` with the rest of the router's orphaned cache,
        // 16 again since `running_gates` became a map that carries each run's
        // start (2026-10-03), 17 with `doc_seen` (feedback #102, 2026-10-12),
        // 19 with `cl_write_log` + `digest_cursor` (feedback #76, 2026-10-13),
        // 20 with `work_hold_locks` (the session meeting's hold, 2026-11-01),
        // 22 with `awaiting_marks` (feedback #263) and `review_reads` (#157),
        // both 2026-12-25, 23 with `failing` (2026-12-27).
        // 24 with refused_bodies (#288).
        assert_eq!(report.len(), 24, "a map was dropped from this test's sweep");
        let undrained: Vec<&str> = report
            .iter()
            .filter(|(_, doomed, _)| *doomed)
            .map(|(n, _, _)| *n)
            .collect();
        assert!(
            undrained.is_empty(),
            "map(s) still holding the CLOSED session — each one outlives the \
             session it belongs to: {undrained:?}"
        );
        let over_reached: Vec<&str> = report
            .iter()
            .filter(|(_, _, survivor)| !*survivor)
            .map(|(n, _, _)| *n)
            .collect();
        assert!(
            over_reached.is_empty(),
            "map(s) that also dropped an UNRELATED live session — `clear()` \
             where `remove()` was meant: {over_reached:?}"
        );
    }

    /// **A seventeenth map cannot be added without a drain line** (round-2, R2).
    ///
    /// The behavioural test above pins the sixteen that exist; nothing pins the
    /// one somebody adds next, and THAT is the failure this function keeps
    /// having — six maps once had no drain line at all, and batch 1's own fix
    /// introduced a seventeenth (`mcp_tokens`) while its commit message said
    /// "all sixteen". The audit's structural answer is a `PerSession` registry
    /// so the type system says it; until that lands, this says it from the
    /// source.
    ///
    /// Derived, not restated: the expectation is computed from the struct's own
    /// fields, so the only way to pass is to agree with the declaration. There
    /// is deliberately NO exemption list — every `HashMap` field on this struct
    /// is per-session today, and a list of sanctioned absences is precisely the
    /// thing that rots into permission for the next one.
    ///
    /// **What this proves, exactly.** It answers one question — *is there a
    /// field `unregister_session` never mentions?* — and nothing more. It is a
    /// TEXT search over this file's source, so it cannot tell a drain from a
    /// comment: deleting the `session_attention` line and leaving a comment
    /// that says `self.session_attention` passes here, measured. The
    /// behavioural test above is what catches that, and only the PAIR is the
    /// guarantee; neither half is on its own.
    ///
    /// The `self.` prefix on the needle is load-bearing and must survive any
    /// refactor of this test: a bare-name needle is already satisfied by this
    /// function's own comment block, which writes `session_sequencer` and
    /// `session_attention` in backticks. That is round 1's "backticked NAME"
    /// doc-guard defect in a new place — a needle a mention can satisfy.
    #[test]
    fn every_hashmap_field_is_named_in_unregister_session() {
        // CRLF-normalized at the READ SITE. `include_str!` embeds the file
        // verbatim, so on a CRLF checkout (the Windows default without
        // `.gitattributes`) the `"\n}\n"` needle below is really `"\r\n}\r\n"`
        // and `find` returns None -> "unterminated struct".
        //
        // Deliberately NOT extracted into a testable scanner with a fixture,
        // unlike `participants.rs::reseed_statement`: that one takes arbitrary
        // string input and so has a real CRLF contract worth pinning, whereas
        // this parses exactly ONE known file and nothing else — "parse this
        // file deterministically" is its whole contract, and normalizing the
        // input satisfies it without inventing a seam.
        let src = &include_str!("mod.rs").replace("\r\n", "\n");

        let struct_start = src
            .find("pub struct SignalingBridge {")
            .expect("the struct declaration moved");
        let struct_body = &src[struct_start..][..src[struct_start..]
            .find("\n}\n")
            .expect("unterminated struct")];

        let fn_start = src
            .find("pub async fn unregister_session(&self, session_id: &str) {")
            .expect("unregister_session's signature moved");
        let fn_body = &src[fn_start..][..src[fn_start..]
            .find("\n    }\n")
            .expect("unterminated fn")];

        // Field name → the text of its declared type, joined across the
        // multi-line declarations (`session_sequencer` is one).
        let mut current: Option<(String, String)> = None;
        let mut fields: Vec<(String, String)> = Vec::new();
        for line in struct_body.lines().skip(1) {
            let t = line.trim_start();
            if t.starts_with("///") || t.starts_with("//") || t.starts_with('#') {
                continue;
            }
            let decl = t
                .strip_prefix("pub(super) ")
                .or_else(|| t.strip_prefix("pub(crate) "))
                .or_else(|| t.strip_prefix("pub "))
                .unwrap_or(t);
            match decl.split_once(':') {
                Some((name, rest))
                    if !name.is_empty()
                        && name
                            .chars()
                            .all(|c| c.is_ascii_lowercase() || c == '_' || c.is_ascii_digit()) =>
                {
                    if let Some(f) = current.take() {
                        fields.push(f);
                    }
                    current = Some((name.to_string(), rest.to_string()));
                }
                _ => {
                    if let Some((_, ty)) = current.as_mut() {
                        ty.push_str(t);
                    }
                }
            }
        }
        if let Some(f) = current.take() {
            fields.push(f);
        }

        let maps: Vec<&str> = fields
            .iter()
            .filter(|(_, ty)| ty.contains("HashMap"))
            .map(|(n, _)| n.as_str())
            .collect();
        // The floor exists so a silently-broken field parser cannot make the
        // sweep below vacuous. It used to be a hardcoded `>= 16`, which is a
        // tripwire on every legitimate field DELETION rather than a check on
        // the parser — round 6 removed one map and this fired reading "the
        // parser broke, not the code" when the code was exactly what changed.
        // Derived from the struct text instead, by a different rule than the
        // parser uses, so the two can disagree only if the parser is wrong.
        let declared = struct_body
            .lines()
            .filter(|l| {
                let t = l.trim_start();
                !t.starts_with("//") && !t.starts_with('#') && t.contains("HashMap")
            })
            .count();
        assert!(declared >= 8, "the struct text scan found {declared} HashMap lines — both counts broke");
        assert_eq!(
            maps.len(),
            declared,
            "the field parser found {} maps but {declared} lines declare one — \
             the parser broke, not the code: {maps:?}",
            maps.len()
        );

        let undrained: Vec<&&str> = maps
            .iter()
            .filter(|n| !fn_body.contains(&format!("self.{n}")))
            .collect();
        assert!(
            undrained.is_empty(),
            "per-session map(s) `unregister_session` never MENTIONS (this is a \
             source-text check — that they are mentioned is not proof they are \
             drained; `unregister_session_empties_every_per_session_map` proves \
             that). An unmentioned map is a leak that outlives its session, and \
             the last two found this way were an orphan ring task per closed \
             session and a stale attention badge on reopen: {undrained:?}"
        );
    }

    #[tokio::test]
    async fn closing_a_session_unregisters_its_phase() {
        // `session_phase` joins the maps `unregister_session` drains. Missing
        // from that list it would leak one entry per open→close cycle, and the
        // `Weak` does not save it: the key outlives the value.
        //
        // The Arc is held ALIVE across the unregister on purpose. If the test
        // dropped it, `current_session_phase` would return None either way and
        // pass whether or not the entry was ever removed — which is exactly the
        // hole the `drop(ipav)` case in `tray.rs` leaves open.
        let bridge = SignalingBridge::new();
        let ipav = Arc::new(Mutex::new(crate::core::ipav::IpavState::default()));
        ipav.lock().await.advance(crate::core::ipav::IpavPhase::Verify);
        bridge
            .register_session_phase("s1".into(), Arc::downgrade(&ipav))
            .await;
        bridge
            .register_session_phase("s2".into(), Arc::downgrade(&ipav))
            .await;
        assert_eq!(
            bridge.current_session_phase("s1").await,
            Some(crate::core::ipav::IpavPhase::Verify)
        );

        bridge.unregister_session("s1").await;
        assert!(
            bridge.session_phase.lock().await.get("s1").is_none(),
            "the map entry itself must go, not just the value behind the Weak"
        );
        assert_eq!(bridge.current_session_phase("s1").await, None);
        // Scoped to the session that closed.
        assert_eq!(
            bridge.current_session_phase("s2").await,
            Some(crate::core::ipav::IpavPhase::Verify)
        );
        assert!(Arc::strong_count(&ipav) > 0, "the live Arc is untouched");
    }

    /// Round 12: a push re-run's nonce is single-use and bound to the session
    /// and the approved refspecs — removed under the lock BEFORE it is
    /// compared (EYES F10), so a second presentation finds nothing and a
    /// mismatch is refused without re-inserting.
    #[test]
    fn a_push_nonce_redeems_once_for_its_session_and_refspecs() {
        let bridge = SignalingBridge::new();
        let spec = vec!["1111aaaa:refs/heads/x".to_string(), "2222bbbb:refs/heads/y".to_string()];
        let nonce = bridge.mint_push_nonce("s1", "c1", spec.clone());
        assert!(nonce.len() >= 32, "random, not guessable: {nonce}");
        // Wrong session: refused, and the entry is GONE (not re-inserted).
        let other = bridge.mint_push_nonce("s1", "c2", spec.clone());
        assert!(bridge.redeem_push_nonce("s2", &other, &spec).is_err());
        assert!(
            bridge.redeem_push_nonce("s1", &other, &spec).is_err(),
            "a refused nonce is spent, not returned to the map"
        );
        // Refspecs differ (the branch moved, or a different push): refused.
        let moved = bridge.mint_push_nonce("s1", "c3", spec.clone());
        assert!(bridge
            .redeem_push_nonce("s1", &moved, &["3333cccc:refs/heads/x".to_string()])
            .is_err());
        // The right session + the same set, order-free: redeemed exactly once.
        let mut reversed = spec.clone();
        reversed.reverse();
        let pre = bridge.redeem_push_nonce("s1", &nonce, &reversed).expect("first use redeems");
        assert_eq!(pre.choice_id, "c1");
        assert!(
            bridge.redeem_push_nonce("s1", &nonce, &spec).is_err(),
            "second presentation of the same nonce is refused"
        );
        // Unknown nonce: refused.
        assert!(bridge.redeem_push_nonce("s1", "nope", &spec).is_err());
        // Discard drops an unredeemed one.
        let n = bridge.mint_push_nonce("s1", "c4", spec.clone());
        bridge.discard_push_nonce(&n);
        assert!(bridge.redeem_push_nonce("s1", &n, &spec).is_err());
    }
}

/// How long a work-hold change waits for room in a live ring's channel.
pub const WORK_HOLD_DELIVERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// How a work-hold change reached the live session's ring. The tracker latch
/// (authoritative for dealing) is set in every case; this says whether the
/// ring's own command — the release's wake — arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkHoldDelivery {
    Delivered,
    /// No live ring: the session is not running; its ring seeds the hold from
    /// the meeting state file when it starts.
    NoRing,
    /// The ring's channel closed (it is ending); same as `NoRing` on respawn.
    Closed,
    /// The ring did not make room in time. The hold state still applies
    /// through the tracker, but a release's wake did not arrive.
    TimedOut,
}
