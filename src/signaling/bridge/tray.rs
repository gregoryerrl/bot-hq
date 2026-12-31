//! Signaling tools that park a tray entry: `ask_user_choice` (non-blocking —
//! parks and returns a `{parked}` ack; the pick arrives out-of-band) and
//! `request_approval` (the agent-facing path parks too and latches the ring;
//! the blocking form awaits the user's oneshot and is what the pre-push hook
//! route uses), plus their
//! supersede + resolve machinery, `mark_awaiting_user`,
//! `request_phase_advance`, and the pending-choice snapshots. This is the
//! biggest slice of the bridge — everything that parks a oneshot, mirrors a
//! tray row, or sets the session's awaiting-halt flag.

use super::util::{gate_verdict, outcome_from_picked, parse_tray_ts, user_words_of_answer};
use super::*;
use crate::storage::row_begins::{
    GATE_CANCELLED, GATE_NOT_RUN, GATE_SCHEDULED, GATE_STOPPED, PUBLISH_NOT_RUN, SCHEDULED_RESULT, SYSTEM_WARNING,
};
use crate::storage::MessageKind;
use uuid::Uuid;

/// A pending gated command older than this (seconds) gets a confirm step on
/// approve — the repo context it was asked against has likely moved on. Sized
/// well above the observed median answer latency (minutes) so routine
/// approvals stay one-click.
pub const STALE_GATE_MAX_AGE_SECS: i64 = 900;

/// Age of a tray row in seconds, from its `asked_at` (now_utc RFC3339-Z;
/// sqlite `datetime('now')` shape accepted defensively). None = unparseable.
///
/// The two-branch parse is [`parse_tray_ts`], which this file already imports
/// (round-2 audit G4). It used to be hand-rolled here — same two branches, same
/// fallback, same `None` — eight lines from the helper sitting at the top of the
/// same module. Worth naming rather than quietly deleting: the duplicate is what
/// makes a tolerance change land in one of two places, and the tolerance is the
/// thing this pair exists for.
pub fn gate_age_secs(asked_at: &str) -> Option<i64> {
    Some((chrono::Utc::now() - parse_tray_ts(asked_at)?).num_seconds())
}

/// How a park ended: returned at once with the `{"status":"parked",…}` ack
/// (the non-blocking tools), or held open until the card was answered (the
/// host's blocking gates), in which case the decision travels with its
/// attribution.
enum Asked {
    Parked(String),
    Decided(GateDecision),
}

/// How often a fenced gate ([`SignalingBridge::request_gate_decision_while`])
/// checks that its asker is still current.
pub(crate) const GATE_FENCE_EVERY: std::time::Duration = std::time::Duration::from_millis(250);

/// A fenced gate's test of its asker: true while the asker is current.
pub(crate) type StillValid = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// Withdraws a fenced gate's card when its waiting future is dropped before
/// a decision (the asker went away). Cleared once the wait ends on its own.
struct WithdrawOnDrop {
    bridge: std::sync::Weak<SignalingBridge>,
    choice_id: Option<String>,
}

impl Drop for WithdrawOnDrop {
    fn drop(&mut self) {
        let (Some(choice_id), Some(bridge)) = (self.choice_id.take(), self.bridge.upgrade()) else { return };
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move {
                bridge.withdraw_for_host(&choice_id, "the waiting request ended").await;
            });
        }
    }
}

/// What [`SignalingBridge::withdraw_question_for`] did — the three states an
/// agent's `withdraw_question` answer must keep apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withdrawal {
    /// A pending row (in-memory park or the durable tray row) was withdrawn.
    Withdrawn,
    /// Nothing pending under that id (unknown, or already resolved/withdrawn).
    NotPending,
    /// The row is pending but was parked by another participant — untouched.
    NotYours,
    /// The row's owner could not be READ (a storage error), so the "yours
    /// only" scoping could not be applied — untouched (round 10). This is the
    /// tool's one control (`withdraw_question` is deliberately ungated because
    /// this scoping IS the gate), so a read failure refuses rather than
    /// letting the withdrawal through against a row that may be a peer's.
    Unverifiable,
    /// The session was paused while the withdrawal waited (#216 A3): its
    /// commit fence refused the write — untouched.
    Paused,
}

/// The command the app RUNS for an approved gate whose asker can no longer run
/// it: a Tool-Gate command (`action` — the agent's blocked Bash), or a push
/// gate's rebuilt `git push` (`ApprovalContext::command`, round 12). `None` for
/// every other approval — nothing executes on a generic yes.
fn executable_command(ctx: &super::ApprovalContext) -> Option<String> {
    match ctx.kind {
        crate::policy::ViolationKind::ToolBlocklist => Some(ctx.action.clone()),
        // Explicit, not a catch-all (EYES, round 12): a future kind that sets
        // `command` must opt in here — nothing becomes executable by default.
        crate::policy::ViolationKind::PushGate => ctx.command.clone(),
        _ => None,
    }
}

/// Bound for a late-approved push re-run: a network push of a real branch,
/// not a local command — `DEFAULT_TIMEOUT` (120 s) is the action_gate bound
/// and too short for the first network op to ride `command_text` (EYES F11).
/// Stated in the OOB row that carries the output.
const PUSH_RERUN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// The runner and the overdue diagnosis must agree on the bound. Only a
/// push hook's own card gets the longer push replay timeout.
pub(super) fn gate_run_plan(command: &str, row: Option<&crate::storage::SessionTrayEntry>) -> (Option<Vec<String>>, std::time::Duration) {
    let push = crate::policy::push_rerun_refspecs(command)
        .filter(|_| row.is_none_or(|r| r.prompt.starts_with("Allow `git push`")));
    let limit = if push.is_some() {
        PUSH_RERUN_TIMEOUT
    } else {
        row.and_then(|r| r.run_timeout_secs)
            .and_then(|s| u64::try_from(s).ok())
            .map(std::time::Duration::from_secs)
            .unwrap_or(crate::policy::tool_gate::DEFAULT_TIMEOUT)
    };
    (push, limit)
}

/// A guard covers preparation, execution and readback. Neither its presence
/// nor its absence proves anything about a child process or external effects.
#[derive(serde::Serialize)]
pub(super) struct OverdueGate {
    choice_id: String,
    since: String,
    elapsed_ms: u64,
    limit_secs: u64,
    guard_held: bool,
}

impl OverdueGate {
    pub(super) fn notice(&self) -> String {
        let (from, ownership) = if self.guard_held {
            ("run guard acquired", "still holds")
        } else {
            ("claim recorded", "does not hold")
        };
        format!(
            "OVERDUE gate {} — {} at {}, {} ms elapsed against a {} s bound. \
             bot-hq {ownership} the run guard. No result is recorded. Process state and outcome are unknown. Do not re-run it.",
            self.choice_id, from, self.since, self.elapsed_ms, self.limit_secs
        )
    }
}

impl SignalingBridge {
    pub(super) fn overdue_gate(&self, row: &crate::storage::SessionTrayEntry) -> Option<OverdueGate> {
        let claimed = row.run_started_at.as_deref()?;
        let command = row.command_text.as_deref()?;
        if row.run_refusal.is_some() || row.result_row_id.is_some() || row.ran_ms.is_some() || row.exit_code.is_some() {
            return None;
        }
        let (since, elapsed, limit, guard_held) = match self.gate_run_info(&row.session_id, &row.choice_id) {
            Some(run) => (run.started_at, run.started.elapsed(), run.limit, true),
            None => {
                let age = (chrono::Utc::now() - parse_tray_ts(claimed)?).to_std().ok()?;
                (claimed.to_owned(), age, gate_run_plan(command, Some(row)).1, false)
            }
        };
        (elapsed > limit).then(|| OverdueGate {
            choice_id: row.choice_id.clone(), since, elapsed_ms: elapsed.as_millis() as u64,
            limit_secs: limit.as_secs(), guard_held,
        })
    }
}

/// How often the scheduler looks for a windowed gate whose start has come
/// (feedback #66a). The motivating windows are six minutes long; a run lands
/// within this of its start.
pub const SCHEDULED_GATE_TICK: std::time::Duration = std::time::Duration::from_secs(10);

/// An approved, windowed gate the scheduler still owes a run: no result row,
/// no refusal (a cancel is one), a start recorded. The tray view and the
/// Cancel read the same predicate.
pub fn is_scheduled(row: &crate::storage::SessionTrayEntry) -> bool {
    row.status == "answered"
        && matches!(gate_verdict(row.picked_option.as_deref().unwrap_or("")), crate::policy::ViolationOutcome::Approved)
        && row.command_text.is_some()
        && row.run_not_before.is_some()
        && row.result_row_id.is_none()
        && row.run_refusal.is_none()
        && row.run_started_at.is_none()
}

/// The longest one wait of a temporary halt's timer runs before it re-reads
/// the wall clock and the halt slot (see `arm_temporary_halt`).
pub const HALT_WAIT_CHUNK: std::time::Duration = std::time::Duration::from_secs(60);

/// How long a halt handoff (the ring's clear of the slot up to its deal)
/// holds watch wakes back at most. The ring ends each handoff it begins right
/// after its deal; the bound only covers a ring that stopped in between.
pub const HALT_HANDOFF_HOLD: std::time::Duration = std::time::Duration::from_secs(300);

/// The handoff tokens' source: each handoff is owned by the one that began it.
static HALT_HANDOFF_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// What the ring did with a temporary halt's wake (`SequencerCommand::HaltWake`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HaltWakeOutcome {
    /// The ring cleared the halt and deals the declarer's turn.
    Released,
    /// The slot no longer holds the halt the timer was armed for.
    NotCurrent,
    /// Not now and not by this timer: Pause or a work hold (their own release
    /// re-arms it), or no storage.
    Skipped(&'static str),
    /// An approval gate is pending; the timer re-checks on its gate clock.
    GatePending,
    /// The ring cannot deal right now (a live turn, boot, a roster boundary, a
    /// restart's parked deals, a failed read); the halt stands and the timer
    /// asks again shortly.
    Deferred(&'static str),
}

/// How often a timer whose wake the ring deferred asks again.
pub const HALT_WAKE_RETRY: std::time::Duration = std::time::Duration::from_secs(2);

/// A delay is observable. The reason for it is not (#183).
fn wake_timing(wake_at: &str, now: &str) -> String {
    if let (Some(due), Some(actual)) = (parse_tray_ts(wake_at), parse_tray_ts(now)) {
        let ms = (actual - due).num_milliseconds();
        if ms > 60_000 {
            return format!("scheduled for {wake_at}, woke {now}, {}.{:03} seconds late", ms / 1000, ms % 1000);
        }
    }
    format!("woke {now}")
}

/// Whether the standing halt is the temporary halt a timer was armed for: the
/// same instant and the same id (none for none).
pub fn temporary_halt_is(current: &crate::storage::HaltSnapshot, wake_at: &str, halt_id: Option<&str>) -> bool {
    // The identity is exact: a timer with no id (a halt an older build wrote)
    // matches only a slot with no id, never a stamped halt that replaced it
    // at the same instant.
    current.wake_at.as_deref() == Some(wake_at) && current.halt_id.as_deref() == halt_id
}

/// How long the temporary-halt timer waits next, at wall-clock `now` for a
/// halt due at `wake`: the time left, capped at `chunk` ([`HALT_WAIT_CHUNK`]
/// in production); `None` once the instant has passed, which is the signal to
/// fire. Pure, so the chunking that bounds the sleep-clock drift is pinned by
/// a test rather than by closing a laptop lid.
pub fn halt_wait_chunk(
    now: chrono::DateTime<chrono::Utc>,
    wake: chrono::DateTime<chrono::Utc>,
    chunk: std::time::Duration,
) -> Option<std::time::Duration> {
    let left = (wake - now).to_std().ok().filter(|d| !d.is_zero())?;
    Some(left.min(chunk))
}

/// The `picked_option` a queued gate carries when its own issuer withdrew it
/// (`withdraw_question`) — `gate_status` shows it as the reason.
const ISSUER_WITHDRAWAL_REASON: &str = "withdrawn by the participant that issued it";

/// A pending card a new park replaces (#216 A3, EYES 7473a8b4): its stored
/// row is retired in the same fenced write that inserts the replacement, and
/// its in-memory state only after that write landed. `id` 0: no stored row.
#[derive(Clone)]
pub(crate) struct Superseded {
    pub(crate) id: i64,
    pub(crate) choice_id: String,
    pub(crate) was_gate: bool,
}

/// An approved gated command that was actually run: its exit code (`None` when
/// bot-hq could not start it) and how long it took. It carries the running
/// mark, so the gate reads "running" until the caller has linked the delivery
/// row and drops this.
struct GateRan {
    exit_code: Option<i32>,
    ran_ms: u64,
    _running: super::RunningGateGuard,
}

/// A terminal refusal needs delivery just as a run does; a scheduled promise,
/// failed claim or duplicate is not a new result and must not wake the ring.
enum GateRunOutcome {
    Ran(GateRan),
    Refused,
    Unchanged,
}

#[derive(Clone, Copy)]
enum GateRunAuthority {
    UserApproval,
    ReviewedAuto { body_row_id: i64 },
}

impl GateRunOutcome {
    fn into_ran(self) -> Option<GateRan> {
        match self {
            Self::Ran(run) => Some(run),
            _ => None,
        }
    }
}

/// What stands beside a session's awaiting flag, under the flags' lock.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct AwaitingMark {
    /// How often the session was flagged as awaiting.
    raised: u64,
    /// A halt whose slot could not be written stands: storage shows none.
    pub(super) unrecorded_halt: bool,
}

/// What the rows say keeps a session waiting on the user.
struct WaitsOn {
    /// Who declared the standing halt (`system`: the host).
    halt_by: Option<String>,
    /// Whether a gate is pending.
    gate: bool,
}

async fn waits_on(storage: &Storage, session_id: &str) -> Result<WaitsOn> {
    let halt_by = storage.session_halt(session_id).await?.map(|(by, _, _)| by);
    let gate = !storage.pending_gate_ids(session_id).await?.is_empty();
    Ok(WaitsOn { halt_by, gate })
}

impl SignalingBridge {
    /// Flag the session as awaiting the user, and — for a park that YIELDS the
    /// session — tell the ring who is now blocked.
    ///
    /// `asker` is the caller's slug. It is resolved to a participant id here
    /// because this is the layer that holds both the session and the roster; the
    /// ring holds neither, and an id it cannot resolve is a state it should not
    /// have to reason about. An unresolvable slug sends `None`, which the ring
    /// treats as "halt outright" — the old behaviour, and the safe direction.
    pub(crate) async fn set_session_awaiting(&self, session_id: &str, asker: &str, halt_ring: bool) {
        {
            let flags = self.session_awaiting.lock().await;
            // Counted for a session with no flag too: a runtime registering
            // one meanwhile must not have this raise cleared as if unseen.
            self.awaiting_marks.lock().unwrap_or_else(|p| p.into_inner()).entry(session_id.to_string()).or_default().raised += 1;
            if let Some(flag) = flags.get(session_id) {
                flag.store(true, Ordering::Release);
            }
        }
        // HALT THE RING, not just the cursors (rc3 D35: a halt is a halt — the
        // ring stops where it stands, no lap).
        //
        // `halt_ring` is false for `request_approval` / the action gate: those
        // park through the GATE latch instead (`notify_ring_gate`), which also
        // parks the ring but is lifted by ANSWERING the gate rather than by a
        // user message. Same outcome the user decreed — "Approval gate halts
        // the session" — different release.
        //
        // `try_send`, not `send`: this runs inside a tool call that must not
        // block on the ring's queue, and a full channel already has a halt or a
        // completion in it. A closed channel means the session is tearing down.
        let seq = if halt_ring {
            self.session_sequencer.lock().await.get(session_id).cloned()
        } else {
            None
        };
        if let Some(tx) = seq {
            // WHO declared it — the holder declaring ends its turn; a
            // non-holder leaves the live turn alone (rc3 D35).
            let participant_id = {
                let storage_guard = self.storage.lock().await;
                let storage = storage_guard.clone();
                drop(storage_guard);
                match storage {
                    Some(s) => s
                        .participant_by_slug(session_id, asker)
                        .await
                        .ok()
                        .flatten()
                        .map(|p| p.id),
                    None => None,
                }
            };
            if participant_id.is_none() {
                tracing::warn!(
                    session_id,
                    asker,
                    "a parked question named a participant the roster does not hold; \
                     the whole cycle halts rather than finishing its lap"
                );
            }
            if tx
                .try_send(crate::core::sequencer::SequencerCommand::HaltDeclared {
                    participant_id,
                })
                .is_err()
            {
                tracing::warn!(
                    session_id,
                    "parked question did not reach the ring — the cycle may keep \
                     handing out turns nobody can use"
                );
            }
        }
        // Reflect the flag flip into the derived activity NOW — emit AwaitingUser
        // immediately instead of waiting for the agent's TurnComplete set_busy
        // (the dot-lag bug). Weak upgrade: the tracker may be gone if the session
        // closed mid-flight → silent no-op. The lock is dropped before refresh().
        let tracker = self
            .session_activity
            .lock()
            .await
            .get(session_id)
            .and_then(Weak::upgrade);
        if let Some(tracker) = tracker {
            tracker.refresh();
        }
    }

    /// Called by the MCP `tools/call` handler for `ask_user_choice`. Parks the
    /// question and returns IMMEDIATELY with `{"status":"parked","choice_id"}`
    /// — it does NOT block waiting for the user. The pick is delivered later
    /// out-of-band (resolve_choice → synthetic user message), so a slow human
    /// no longer ties up the agent's MCP request until it client-side times out.
    ///
    /// Auto-supersedes the most recent pending question from this same
    /// `(session_id, agent)` — the new ask replaces the old one in the tray,
    /// the old gets `status='superseded'`, and the new row's `supersedes_id`
    /// points at the old. This kills the retry-duplicate cascade without
    /// relying on agent discipline.
    pub async fn ask_user_choice(
        &self,
        session_id: String,
        agent: String,
        question: String,
        options: Vec<String>,
    ) -> Result<String> {
        let superseded = self
            .auto_supersede_prior_pending(&session_id, &agent, &question, false)
            .await;
        self.ask_user_choice_inner(
            session_id, agent, question, options, None, superseded, false, false,
        )
        .await
    }

    /// Policy-initiated approval request, BLOCKING — holds the call open until
    /// the user picks, so the caller gets the answer in-band.
    ///
    /// **Host-internal callers only**, specifically the pre-push git hook
    /// (`server.rs::handle_pre_push`), which maps the pick onto a process exit
    /// code and so needs a synchronous bool. Agent-facing MCP calls must use
    /// [`Self::request_approval_parked`] — an agent blocking here hits its
    /// client's ~60s timeout while the human is still deciding and cannot tell
    /// "queued" from "failed". That is the ghost state `action_gate` was moved
    /// off in `2ab07b4`; this sibling kept the old contract and it fired live
    /// on a production query (2026-07-28T15:55Z).
    pub async fn request_approval(
        &self,
        session_id: String,
        agent: String,
        question: String,
        options: Vec<String>,
        ctx: ApprovalContext,
    ) -> Result<String> {
        // A host GATE: it blocks the session (latch + gate slot).
        self.request_approval_inner(session_id, agent, question, options, ctx, true, true)
            .await
    }

    /// An AGENT's approval request, PARKED — the agent-facing path, and since
    /// round 12 a TRAY item, not a gate (the user's split: "request_approval
    /// is tray parkable, approval_gates are session blockers"). Same
    /// violation-recording machinery as [`Self::request_approval`], any menu
    /// (the agent's own labels), returns the `{"status":"parked","choice_id":…}`
    /// acknowledgment at once and delivers the pick out-of-band as a user row
    /// — exactly like `ask_user_choice`, which is what it now is plus an audit
    /// record. It latches NOTHING: the session keeps working and the agent
    /// waits for the answer row before acting. The host's gates (`action_gate`,
    /// the push hook, the reviewer-down override) are the session blockers.
    pub async fn request_approval_parked(
        &self,
        session_id: String,
        agent: String,
        question: String,
        options: Vec<String>,
        ctx: ApprovalContext,
    ) -> Result<String> {
        self.request_approval_inner(session_id, agent, question, options, ctx, false, false)
            .await
    }

    /// Shared body of the two entry points above. `blocking` and `gate` are
    /// the differences between them — see their docs for which caller gets
    /// which: the hook route blocks AND gates; the agent tool parks a request.
    async fn request_approval_inner(
        &self,
        session_id: String,
        agent: String,
        question: String,
        options: Vec<String>,
        ctx: ApprovalContext,
        blocking: bool,
        gate: bool,
    ) -> Result<String> {
        let superseded = self
            .auto_supersede_prior_pending(&session_id, &agent, &question, gate && ctx.kind == crate::policy::ViolationKind::PushGate)
            .await;
        self.ask_user_choice_inner(
            session_id,
            agent,
            question,
            options,
            Some(ctx),
            superseded,
            blocking,
            gate,
        )
        .await
    }

    /// Explicit supersede: agent passes the choice_id of a stale question
    /// they want to replace + the new question text/options. Same effect as
    /// `ask_user_choice` from the user's perspective (parks and returns
    /// immediately; the pick arrives out-of-band) but the linkage to a SPECIFIC
    /// stale row is deterministic (vs the auto-supersede heuristic which only
    /// catches the latest). Returns the parked acknowledgment for the new
    /// question.
    pub async fn supersede_question_with_new(
        &self,
        session_id: String,
        agent: String,
        stale_choice_id: String,
        question: String,
        options: Vec<String>,
    ) -> Result<String> {
        // ONE read of the stale row: its internal id (the new row's
        // `supersedes_id` FK) and — round 11 — its owner. "Replace a stale
        // question YOU parked" is the tool's promise, and `withdraw_question`
        // already refuses a peer's row; this path retired any row by
        // choice_id, from any participant, in any session. A read ERROR
        // refuses too (the scoping is the only control here); a missing row
        // falls through — nothing to protect, and the new question is still
        // the caller's to park.
        let storage = self.storage.lock().await.clone();
        let stale = match &storage {
            Some(storage) => match storage.get_tray_entry(&stale_choice_id).await {
                Ok(Some(row)) => {
                    // The answer-vs-supersede race (Batch 9 T3, dissect #17):
                    // the user's pick for this row landed ten seconds after an
                    // agent superseded it — the answer was delivered against a
                    // retired row (answered_at NULL, the pick stranded) and
                    // the replacement was never seen. A row that is no longer
                    // pending has an answer in flight or landed: REFUSE and
                    // point the agent at reading it instead of replacing it.
                    // (A pick still STAGED client-side is invisible here —
                    // that half of the race closes at delivery, which answers
                    // the original row whatever happened since.)
                    if row.status != "pending" {
                        anyhow::bail!(
                            "not superseded: {stale_choice_id} is '{}' — an answer landed                              or is in flight; read the user's pick instead of replacing                              the question",
                            row.status
                        );
                    }
                    if row.agent != agent || row.session_id != session_id {
                        tracing::warn!(
                            %stale_choice_id,
                            asker = %agent,
                            owner = %row.agent,
                            "refusing to supersede a question parked by another participant or session"
                        );
                        anyhow::bail!(
                            "not superseded: {stale_choice_id} was parked by another participant \
                             (or in another session); you can only supersede your own questions"
                        );
                    }
                    // A GATE is not a question (round 12): it latched the ring
                    // when it opened, and retiring it here would leave that
                    // latch with no lift — the same leak the auto-supersede
                    // path had. An approval is answered in the gate, or
                    // withdrawn with `withdraw_question` (which does release
                    // the latch); it is never replaced by a question.
                    if crate::storage::is_gate_row(&row.kind, row.options_json.as_deref()) {
                        anyhow::bail!(
                            "not superseded: {stale_choice_id} is an approval gate, not a \
                             question — it is answered in the gate (or withdrawn with \
                             withdraw_question); park your new question with ask_user_choice"
                        );
                    }
                    Some(Superseded { id: row.id, choice_id: stale_choice_id.clone(), was_gate: false })
                }
                Ok(None) => None,
                Err(e) => {
                    tracing::warn!(?e, %stale_choice_id, "supersede: the stale row could not be read; refusing");
                    anyhow::bail!("not superseded: {stale_choice_id} could not be read; try again");
                }
            },
            None => None,
        };
        // The stale row is retired in the new row's own fenced write, and in
        // memory (its oneshot, the UI's ChoiceResolved) only once that write
        // landed (#216 A3, EYES 7473a8b4). A stale row that was never stored
        // is still dropped from memory.
        let stale = stale.or_else(|| {
            storage.is_none().then(|| Superseded { id: 0, choice_id: stale_choice_id.clone(), was_gate: false })
        });
        // Post the new question with the supersedes_id link in place. Like a
        // normal ask_user_choice this is non-blocking — it parks and returns;
        // the pick arrives out-of-band.
        self.ask_user_choice_inner(
            session_id,
            agent,
            question,
            options,
            None,
            stale,
            false,
            false,
        )
        .await
    }

    /// Dedupe a true RE-ASK: mark a prior pending question from
    /// `(session_id, agent)` with the SAME `prompt` as superseded + remove it
    /// from `pending`. Returns that row's internal id (for the new row's
    /// `supersedes_id`), or None when there's no matching prior pending.
    ///
    /// Matching on `prompt` is load-bearing: it kills the timeout-retry
    /// duplicate cascade (G2 — the agent re-issues the SAME ask after a
    /// client-side timeout) WITHOUT collapsing DISTINCT questions/gates. Distinct
    /// pending from one agent must accumulate in the tray so the user can answer
    /// them all when they return from AFK — superseding them on every new ask
    /// (the old behavior) defeated that.
    async fn auto_supersede_prior_pending(
        &self,
        session_id: &str,
        agent: &str,
        prompt: &str,
        push_gate: bool,
    ) -> Option<Superseded> {
        let storage = self.storage.lock().await.clone()?;
        let rows = storage.tray_entries_for_session(session_id).await.ok()?;
        // F10: compared REDACTED on both sides. The stored prompt is redacted at
        // the park (and a row parked on 1.0.7 holds it raw), while `prompt` is
        // the raw re-ask — a raw compare would never match a question that
        // carries a secret, and the G2 duplicates would come back (EYES E2).
        let prompt = crate::policy::secret_scan::redact(prompt);
        // A push retry can change both the preview and the late approval
        // warning (#166). Keep the full comparison for ordinary questions.
        fn asked(p: &str) -> &str {
            crate::policy::push_preview::question(p.strip_suffix(crate::signaling::server::NO_LATE_PUSH).unwrap_or(p))
        }
        let latest = rows.into_iter().rev().find(|q| {
            if q.agent != agent || q.status != "pending" {
                return false;
            }
            let prior = crate::policy::secret_scan::redact(&q.prompt);
            if push_gate && crate::storage::is_gate_row(&q.kind, q.options_json.as_deref()) {
                asked(&prior) == asked(&prompt)
            } else {
                prior == prompt
            }
        })?;
        // Retired in the new row's own fenced write, and in memory — its
        // oneshot, its ring latch, the UI's state — only once that write
        // landed (#216 A3, EYES 7473a8b4): a replacement a Pause refuses
        // leaves this card and its latch standing. See `retire_superseded`.
        Some(Superseded {
            id: latest.id,
            choice_id: latest.choice_id.clone(),
            was_gate: crate::storage::is_gate_row(&latest.kind, latest.options_json.as_deref()),
        })
    }

    /// The in-memory half of retiring a card a new park replaced — run only
    /// once the replacement's write (which retired the stored row) landed.
    /// Drops the parked oneshot (a still-listening client gets the standard
    /// cancellation) and tells the UI to clear its inline state.
    ///
    /// **A retired GATE releases the latch it opened** (round 12). The ring
    /// drops an id from `open_gates` only on `GateResolved`, and this path
    /// used to retire the row, the oneshot and the UI state without sending
    /// one — so a byte-identical re-park from the same agent (the pre-push
    /// prompt, re-pushed after a client-timeout kill) left the stale id
    /// latched: answering the NEW gate lifted nothing and the session read
    /// "dealing is parked" until restart. Sent BEFORE the new row's
    /// `GateOpened`, so the ring's set never holds a dead id beside a live
    /// one. `superseding_a_pending_approval_releases_its_gate_latch` pins it.
    async fn retire_superseded(&self, session_id: &str, stale: &Superseded) {
        self.pending.lock().await.remove(&stale.choice_id);
        if stale.was_gate {
            self.settle_awaiting(session_id).await;
            self.notify_ring_gate(session_id, &stale.choice_id, false).await;
        }
        let _ = self.event_tx.send(SignalingEvent::ChoiceResolved {
            choice_id: stale.choice_id.clone(),
            picked: "(superseded)".to_string(),
            end: ChoiceEnd::Retired,
        });
    }

    /// Is `choice_id` parked in memory? (Tests outside the bridge.)
    #[cfg(test)]
    pub(crate) async fn has_pending_choice(&self, choice_id: &str) -> bool {
        self.pending.lock().await.contains_key(choice_id)
    }

    /// How many choices are parked in memory. (Tests outside the bridge.)
    #[cfg(test)]
    pub(crate) async fn pending_choice_count(&self) -> usize {
        self.pending.lock().await.len()
    }

    /// Park an ordinary question that bot-hq asks for `agent`, as `choice_id`.
    pub(super) async fn park_question_as(&self, choice_id: String, session_id: &str, agent: &str, question: String, options: Vec<String>) -> Result<()> {
        self.ask_user_choice_decided(session_id.into(), agent.into(), question, options, None, None, false, false, None, Some(choice_id))
            .await
            .map(|_| ())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn ask_user_choice_inner(
        &self,
        session_id: String,
        agent: String,
        question: String,
        options: Vec<String>,
        approval: Option<ApprovalContext>,
        superseded: Option<Superseded>,
        blocking: bool,
        gate: bool,
    ) -> Result<String> {
        match self
            .ask_user_choice_decided(session_id, agent, question, options, approval, superseded, blocking, gate, None, None)
            .await?
        {
            Asked::Parked(ack) => Ok(ack),
            Asked::Decided(decision) => Ok(decision.picked),
        }
    }

    /// The host's blocking gate, answered WITH its attribution: what the pick
    /// was and whether a delegated controller made it — the push hook's reply
    /// is built from this (feedback #140/#142). Same park as
    /// [`Self::request_approval`]; only the return differs.
    pub async fn request_gate_decision(
        &self,
        session_id: String,
        agent: String,
        question: String,
        options: Vec<String>,
        ctx: ApprovalContext,
    ) -> Result<GateDecision> {
        let superseded = self
            .auto_supersede_prior_pending(&session_id, &agent, &question, ctx.kind == crate::policy::ViolationKind::PushGate)
            .await;
        match self
            .ask_user_choice_decided(session_id, agent, question, options, Some(ctx), superseded, true, true, None, None)
            .await?
        {
            Asked::Decided(decision) => Ok(decision),
            Asked::Parked(_) => Err(anyhow::anyhow!("a blocking gate was parked without a decision")),
        }
    }

    /// [`Self::request_gate_decision`] for an asker that can be retired while
    /// its card waits (a strict git hook's ticket, #217 C2b-2d).
    ///
    /// - `still_valid` joins the fence this task runs under (a Pause's), and
    ///   both are checked under the database writer at the card's write — the
    ///   same write that retires a card it supersedes. A retired asker
    ///   therefore writes no card and supersedes nothing.
    /// - The withdrawal is armed before the card is parked in memory: a wait
    ///   dropped at any point after (the hook went away) withdraws it.
    /// - Once parked, `still_valid` is checked at once and every
    ///   [`GATE_FENCE_EVERY`]; a failed check withdraws the card.
    ///
    /// The call answers an error in each of those cases.
    pub(crate) async fn request_gate_decision_while(
        &self,
        session_id: String,
        agent: String,
        question: String,
        options: Vec<String>,
        ctx: ApprovalContext,
        still_valid: StillValid,
    ) -> Result<GateDecision> {
        if !still_valid() {
            anyhow::bail!("the asker was retired before its card was parked");
        }
        let claim = {
            let still_valid = still_valid.clone();
            match crate::storage::current_commit_fence() {
                Some(outer) => outer.also(move || still_valid()),
                None => crate::storage::CommitFence::new(move || still_valid()),
            }
        };
        crate::storage::with_commit_fence(Some(claim), async move {
            let superseded = self
                .auto_supersede_prior_pending(&session_id, &agent, &question, ctx.kind == crate::policy::ViolationKind::PushGate)
                .await;
            match self
                .ask_user_choice_decided(session_id, agent, question, options, Some(ctx), superseded, true, true, Some(still_valid), None)
                .await?
            {
                Asked::Decided(decision) => Ok(decision),
                Asked::Parked(_) => Err(anyhow::anyhow!("a blocking gate was parked without a decision")),
            }
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn ask_user_choice_decided(
        &self,
        session_id: String,
        agent: String,
        question: String,
        options: Vec<String>,
        approval: Option<ApprovalContext>,
        superseded: Option<Superseded>,
        // `true` = hold the request open until the UI resolves (request_approval
        // / pre-push gate — a git hook awaits a synchronous bool). `false` =
        // park and return immediately (ask_user_choice / supersede); the answer
        // arrives out-of-band. See the branch at the end of this fn.
        blocking: bool,
        // `true` = a session-blocking GATE (the host's: a Tool-Gate park, the
        // push hook, the reviewer-down override): `kind = approval`, the ring
        // latches, the gate slot renders it. `false` with an approval context
        // = an agent's `request_approval` (round 12): `kind = request`, a tray
        // item, audited, latching nothing. Ignored when `approval` is None.
        gate: bool,
        // A blocking park's asker that can be retired while it waits
        // ([`Self::request_gate_decision_while`]): the card is withdrawn when
        // this fails or the wait is dropped. None for every other park.
        fence: Option<StillValid>,
        // The card's id where its caller must find it again by that
        // ([`crate::storage::unread_card_id`]); None makes a new one.
        card: Option<String>,
    ) -> Result<Asked> {
        // **F10: the question and its options are redacted ONCE, here** — every
        // park goes through this function (questions, requests, gates,
        // supersedes), so the in-memory park, the pending event and the stored
        // row hold the same strings, and a pick of a listed option compares
        // equal to the option it came from. A clean string comes back untouched,
        // so a gate's menu stays byte-identical to `GATE_OPTIONS_JSON`. The
        // command itself (`command_text`) is not redacted: it runs as written.
        let question = crate::policy::secret_scan::redact_string(question);
        let options: Vec<String> = options
            .into_iter()
            .map(crate::policy::secret_scan::redact_string)
            .collect();
        let choice_id = card.unwrap_or_else(|| Uuid::new_v4().to_string());
        // A fenced park's withdrawal, armed before anything of the card
        // exists: this future dropped at any await below (the asker went
        // away) withdraws whatever of it was parked — the in-memory park, the
        // row, the ring latch. Cleared only by a decision or an explicit
        // withdrawal.
        let mut withdraw_guard = WithdrawOnDrop {
            bridge: self.me.clone(),
            choice_id: fence.as_ref().map(|_| choice_id.clone()),
        };
        // Persist the command for an action_gate (ToolBlocklist) approval so it
        // can still execute on approve after the in-memory oneshot is gone
        // (client timeout / restart). Extracted before `approval` moves into
        // PendingChoice below. Round 12: a push gate carries its rebuilt,
        // sha-pinned `git push` the same way (`ApprovalContext::command`), for
        // the late approve whose hook has died.
        let command_text = approval.as_ref().and_then(executable_command);
        // Captured before `approval` moves into the park below: the gate latch
        // keys on this (rc3 D35) — AND on `gate` (round 12): an approval
        // context makes the row AUDITED; `gate` makes it a BLOCKER. The host's
        // gates pass true; an agent's `request_approval` passes false and
        // parks a `request` row in the tray.
        let is_approval = approval.is_some();
        let is_gate = is_approval && gate;
        let (tx, rx) = oneshot::channel::<GateDecision>();
        let choice = PendingChoice {
            choice_id: choice_id.clone(),
            session_id: session_id.clone(),
            agent: agent.clone(),
            question: question.clone(),
            options: options.clone(),
            approval,
        };
        self.pending.lock().await.insert(
            choice_id.clone(),
            Parked {
                tx,
                choice: choice.clone(),
                gate: is_gate,
            },
        );

        // Mirror into the question cache for durable per-session state. The
        // in-chat tray + dashboard counter read from this table, and the row
        // survives restart even though the parked oneshot in `pending` does
        // not. Best-effort: if storage isn't wired yet (test bridges built
        // via ::new), continue without persisting.
        // The row says what it is: a policy-initiated ask — an approval
        // context, whatever its menu — is an `approval`; a question is a
        // `choice`. `kind = approval` is the durable GATE MARKER: it is what
        // latches the ring below and what every lift path reads back
        // (`is_gate_row` — resolve, withdraw, the respawn reseed). Round 11:
        // this used to require the exact `["Approve","Reject"]` menu as well,
        // while the latch fired on the context alone — so a `request_approval`
        // with the agent's own labels latched a gate that nothing could lift.
        // The render slot is the frontend's call (`isApproval`): a canonical
        // menu is the one-click Approve/Reject gate, a custom menu shows its
        // own labels there. Readers still accept the pre-round-8 shape
        // (`choice` + gate menu) through `is_gate_row`.
        // Round 12: an agent's `request_approval` is a `request` — audited
        // like an approval, parked like a question, latching nothing.
        let kind = if is_gate {
            crate::storage::QuestionKind::Approval
        } else if is_approval {
            crate::storage::QuestionKind::Request
        } else {
            crate::storage::QuestionKind::Choice
        };
        if let Err(refused) = self.persist_question(
            &session_id,
            &choice_id,
            &agent,
            kind,
            &question,
            Some(&options),
            superseded.as_ref().filter(|s| s.id != 0).map(|s| s.id),
            command_text.as_deref(),
        )
        .await
        {
            // #216 A3 (EYES 31ada6d1): the session was paused while this park
            // waited for the database writer. Nothing was written — the card
            // it would have replaced still stands; the in-memory park goes
            // too, and the caller is told why.
            self.pending.lock().await.remove(&choice_id);
            return Err(refused);
        }
        if let Some(stale) = &superseded {
            self.retire_superseded(&session_id, stale).await;
        }

        // rc3 **D35** — the user's rule, replacing two earlier regimes:
        //
        // - An ordinary QUESTION parks a row and touches NOTHING else. No
        //   awaiting flag, no ring command. The session keeps working; the
        //   answer travels with the user's next Send (D34).
        // - An APPROVAL halts the session: the gate latch parks the ring until
        //   the user answers. **Keyed on the approval CONTEXT, not on
        //   `blocking`** — the action gate parks non-blocking (the agent gets
        //   "parked, outcome out-of-band" and carries on), and keying the
        //   latch on `blocking` let `s-86a81478` roll straight through a
        //   parked gate: the ring never latched, the session never stopped,
        //   and the user never got the floor. The asker's CURRENT turn is not
        //   cut either way; the latch stops the next deal.
        // - An agent's REQUEST (round 12) parks like a question: no awaiting
        //   flag, no latch — the user's split between "tray parkable" and
        //   "session blockers".
        if is_gate {
            self.set_session_awaiting(&session_id, &agent, false).await;
            self.notify_ring_gate(&session_id, &choice_id, true).await;
        }

        // Best-effort broadcast. If no subscribers, the request still parks
        // until resolve_choice is called (mostly a concern for tests).
        let _ = self.event_tx.send(SignalingEvent::PendingChoice(choice));

        if !blocking {
            // Non-blocking primary path (ask_user_choice / supersede): park and
            // return IMMEDIATELY. `rx` drops here — we never await it — but the
            // Parked{tx} stays in `pending` so the UI snapshot and
            // list_my_pending_questions still see the open question. When
            // resolve_choice lands the pick, its `tx.send` fails (rx gone) and
            // falls through to the existing OOB stdin-injection path, which
            // delivers the answer as a synthetic user message. That is the SAME
            // path that already handled client-side timeouts — here it's primary,
            // so there's no ~30s dead-wait and no timeout-then-poll dance.
            let mut parked = serde_json::json!({
                "status": "parked",
                "choice_id": choice_id,
            });
            // Only the user may answer it (#151): asked for, or kept from the
            // card this one replaced.
            let asked = super::user_only::park_user_only().is_some();
            if let Some(note) = self.user_only_note(&choice_id, asked, superseded.is_some()).await {
                parked["note"] = serde_json::json!(note);
            }
            return Ok(Asked::Parked(parked.to_string()));
        }
        // Blocking path (request_approval / pre-push gate): the caller needs a
        // synchronous decision (a git hook awaits a bool), so hold the request
        // open until the UI resolves.
        let canceled = || anyhow::anyhow!("ask_user_choice canceled before user picked an option");
        let decision = match fence {
            None => rx.await.map_err(|_| canceled())?,
            Some(still_valid) => {
                // Withdrawn on every way out but a decision: a failed check
                // below, or this future dropped by a caller that went away
                // (`withdraw_guard`, armed before the park).
                let mut rx = rx;
                loop {
                    if !still_valid() {
                        // Unfenced: the fence this park ran under has fallen
                        // with the asker, and must not refuse its cleanup.
                        crate::storage::without_commit_fence(self.withdraw_for_host(&choice_id, "the asker was retired")).await;
                        withdraw_guard.choice_id = None;
                        return Err(anyhow::anyhow!("the asker was retired while its card waited; the card was withdrawn"));
                    }
                    tokio::select! {
                        picked = &mut rx => {
                            withdraw_guard.choice_id = None;
                            break picked.map_err(|_| canceled())?;
                        }
                        _ = tokio::time::sleep(GATE_FENCE_EVERY) => {}
                    }
                }
            }
        };
        let _ = self.event_tx.send(SignalingEvent::ChoiceResolved {
            choice_id,
            picked: decision.picked.clone(),
            end: ChoiceEnd::Answered { halted_by: decision.halted_by.clone() },
        });
        Ok(Asked::Decided(decision))
    }

    /// Best-effort write of a question row to storage. The bridge's in-memory
    /// `pending` map is still the source of truth for the blocking oneshot,
    /// but the storage row is what the UI tray reads. Failures are logged
    /// and swallowed so the agent's tool call doesn't fail on a DB hiccup.
    #[allow(clippy::too_many_arguments)]
    async fn persist_question(
        &self,
        session_id: &str,
        choice_id: &str,
        agent: &str,
        kind: crate::storage::QuestionKind,
        prompt: &str,
        options: Option<&[String]>,
        supersedes_id: Option<i64>,
        command_text: Option<&str>,
    ) -> Result<()> {
        let Some(storage) = self.storage.lock().await.clone() else {
            return Ok(());
        };
        // A typed gate (`prod_read`, `prod_read_configure`) carries its kind
        // from this INSERT — never marked after the card is visible.
        let exec_kind = command_text.and(super::action_gate::park_kind());
        if let Err(e) = storage
            .insert_tray_entry_replacing(
                session_id,
                choice_id,
                agent,
                kind,
                prompt,
                options,
                supersedes_id,
                command_text,
                exec_kind,
                true,
                super::user_only::park_user_only().as_deref(),
            )
            .await
        {
            // Best-effort, but for two refusals that mean no park at all: the
            // session was paused meanwhile (#216 A3), or the card this would
            // replace was answered or withdrawn first (EYES b38970af).
            if crate::storage::is_fenced_out(&e)
                || e.chain().any(|cause| cause.to_string().contains(crate::storage::REPLACED_CARD_SETTLED))
            {
                return Err(e);
            }
            tracing::warn!(?e, choice_id, "persist_question failed");
            return Ok(());
        }
        // A gated command's body hash (0084) is recorded HERE — before the
        // card's event goes out — so an approval can never land on a row
        // that has no hash yet (EYES 16629ec7 nit).
        if let Some(command) = command_text {
            let sha = match super::action_gate::park_body_sha() {
                Some(sha) => Some(sha),
                None => self.body_files_digest(session_id, command).await.and_then(Result::ok),
            };
            if let Some(sha) = sha {
                if let Err(e) = storage.set_tray_body_sha(choice_id, &sha).await {
                    tracing::warn!(?e, choice_id, "could not record the gate's body hash");
                }
            }
            // An edit's live text (0088), as the coverage check read it (#260).
            if let Some(sha) = super::action_gate::park_live_sha() {
                if let Err(e) = storage.set_tray_live_body_sha(choice_id, &sha).await {
                    tracing::warn!(?e, choice_id, "could not record the live body's hash");
                }
            }
            // …and the scripts it runs that are readable now (0096, feedback #55).
            self.record_script_pins(session_id, choice_id, command).await;
        }
        Ok(())
    }

    /// Withdraw a pending question (agent abandons it; no answer will arrive).
    /// Removes the parked oneshot AND updates the storage row to status=withdrawn
    /// so the UI tray drops it. Returns true if a question was actually withdrawn,
    /// false if the choice_id was unknown or already resolved.
    /// `asker` scopes the withdrawal to the participant that PARKED the row
    /// (A4). Without it any participant could clear any other's question out of
    /// the user's tray — including a review-only one, which has no way to ask a
    /// question of its own and therefore no reason to be retracting one. `None`
    /// means a window discard. Automatic withdrawals use `withdraw_for_host`.
    ///
    /// A mismatch is a no-op reported as "not yours", not an error: the caller
    /// asked for a state that already holds — that row is not theirs to worry
    /// about.
    pub async fn withdraw_question(&self, choice_id: &str, asker: Option<&str>) -> bool {
        matches!(
            self.withdraw_question_for(choice_id, asker).await,
            Withdrawal::Withdrawn
        )
    }

    /// [`Self::withdraw_question`] with the reason a `false` would have hidden:
    /// the tool's answer must not call another participant's still-pending row
    /// "not pending" (round 9) — that told the caller a state that does not
    /// hold, when the bridge knew exactly why it refused.
    pub async fn withdraw_question_for(&self, choice_id: &str, asker: Option<&str>) -> Withdrawal {
        let (who, why) = match asker {
            Some(slug) => (slug, "withdraw_question"),
            None => ("the window", "Discard"),
        };
        self.withdraw_as(choice_id, asker, who, why).await
    }

    pub(super) async fn withdraw_for_host(&self, choice_id: &str, why: &'static str) -> Withdrawal {
        self.withdraw_as(choice_id, None, "bot-hq", why).await
    }

    async fn withdraw_as(&self, choice_id: &str, asker: Option<&str>, who: &str, why: &str) -> Withdrawal {
        // ONE read of the row serves both questions asked of it (round 11 —
        // it used to be read twice, across three storage locks): whose is it,
        // and is it a gate. No storage at all (tests / bootstrap) reads as
        // "no row".
        let storage = self.storage.lock().await.clone();
        let row = match &storage {
            Some(storage) => match storage.get_tray_entry(choice_id).await {
                Ok(row) => row,
                Err(e) => {
                    if asker.is_some() {
                        // "Yours only" — a read ERROR is not "no owner": it
                        // refuses (round 10). Folding the error into `None`
                        // let the withdrawal go ahead, which for the one
                        // control this ungated tool has is fail-OPEN.
                        tracing::warn!(
                            ?e,
                            choice_id,
                            "withdraw_question: the row's owner could not be read; refusing"
                        );
                        return Withdrawal::Unverifiable;
                    }
                    None
                }
            },
            None => None,
        };
        if let (Some(asker), Some(row)) = (asker, row.as_ref()) {
            // A row that does not exist falls through: there is no owner to
            // protect.
            if row.agent != asker {
                tracing::warn!(
                    choice_id,
                    asker,
                    owner = %row.agent,
                    "refusing to withdraw a question parked by another participant"
                );
                return Withdrawal::NotYours;
            }
        }
        // rc3 D35: a withdrawn approval (agent abandons its gate, or an
        // external caller discards one) must lift the ring's gate latch too, or
        // the session stays halted on a gate nobody can answer any more. Read
        // BEFORE the withdraw flips the row away from `pending` — the latch
        // discriminator matches pending rows only.
        let gate_session = row
            .as_ref()
            .filter(|row| {
                row.status == "pending"
                    && crate::storage::is_gate_row(&row.kind, row.options_json.as_deref())
            })
            .map(|row| row.session_id.clone());
        // **The DURABLE row counts too.** The return value was "was there an
        // in-memory park?", so withdrawing a row that outlived its process — a
        // question parked before a restart, which is the case the durable row
        // exists for — reported "no-op: choice_id was not pending" to the agent
        // while actually withdrawing it. The tool's own answer said the opposite
        // of what happened.
        //
        // The durable row is withdrawn FIRST, and the in-memory park after:
        // an agent's withdrawal admitted before a Pause and refused by its
        // commit fence (#216 A3) touches nothing — not the row, not the park,
        // not the ring latch.
        let mut withdrew_row = false;
        if let Some(storage) = storage {
            match storage.withdraw_card_as(choice_id, None, who, why).await {
                Ok(rows) => withdrew_row = rows > 0,
                Err(e) if crate::storage::is_fenced_out(&e) => return Withdrawal::Paused,
                Err(e) => {
                    tracing::warn!(?e, choice_id, "withdraw_question storage update failed")
                }
            }
            // A QUEUED outward publish (0080) is withdrawn by its issuer the
            // same way (feedback #83): it has no in-memory park and its status
            // is not `pending`, so the update above matched nothing and the
            // tool answered "was not pending" for a command nobody wanted any
            // more — which then summoned the reviewer and prompted the user.
            // The asker check above already ran: only the issuer gets here
            // (EYES, plan point 7 — a reviewer's lever stays the finding).
            if !withdrew_row && row.as_ref().is_some_and(|r| r.status == crate::storage::TRAY_STATUS_QUEUED) {
                let reason = if asker.is_some() { ISSUER_WITHDRAWAL_REASON } else { why };
                match storage.withdraw_card_as(choice_id, Some(reason), who, why).await {
                    Ok(rows) => withdrew_row = rows > 0,
                    Err(e) if crate::storage::is_fenced_out(&e) => return Withdrawal::Paused,
                    Err(e) => {
                        tracing::warn!(?e, choice_id, "withdrawing a queued gate failed")
                    }
                }
            }
        }
        let parked = self.pending.lock().await.remove(choice_id);
        let was_parked = parked.is_some();
        // Drop the oneshot — the agent's blocking caller (if any) gets the
        // standard "canceled" error.
        drop(parked);
        if let Some(session_id) = gate_session {
            self.settle_awaiting(&session_id).await;
            self.notify_ring_gate(&session_id, choice_id, false).await;
        }
        // A withdrawn reviewer-override request is consumed unanswered — the
        // reviewer-recovery void routes here, and a stale request must never
        // linger to be approved against a future down-incident.
        self.pending_override_requests
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(choice_id);
        if was_parked || withdrew_row {
            // Tell the UI (round 12) — the bell and the dashboard badges
            // refresh on this event; the supersede paths always sent it, the
            // withdraw path (agent tool AND the user's Discard) did not, so a
            // discarded question stayed counted until the next unrelated
            // tray event.
            let _ = self.event_tx.send(SignalingEvent::ChoiceResolved {
                choice_id: choice_id.to_string(),
                picked: "(withdrawn)".to_string(),
                end: ChoiceEnd::Retired,
            });
            Withdrawal::Withdrawn
        } else {
            Withdrawal::NotPending
        }
    }

    /// A session's QUEUED outward gates (0080) — never part of the user's tray
    /// (`list_questions_for_session` leaves them out on purpose), listed for
    /// the agent that issued them.
    pub async fn list_queued_gates_for_session(
        &self,
        session_id: &str,
    ) -> Result<Vec<crate::storage::SessionTrayEntry>> {
        let Some(storage) = self.storage.lock().await.clone() else {
            return Ok(Vec::new());
        };
        storage.queued_gates_for_session(session_id).await
    }

    /// Snapshot the `session_tray` table for a session. Convenience for the UI
    /// + the agent-facing `list_my_pending_questions` MCP tool.
    pub async fn list_questions_for_session(
        &self,
        session_id: &str,
    ) -> Result<Vec<crate::storage::SessionTrayEntry>> {
        let Some(storage) = self.storage.lock().await.clone() else {
            return Ok(Vec::new());
        };
        storage.tray_entries_for_session(session_id).await
    }

    /// All pending tray rows across OPEN sessions (closed sessions are
    /// excluded). Durable source for the header notifier's per-session
    /// "needs your input [N]" counts — survives restart, unlike the in-memory
    /// pending map.
    pub async fn list_pending_tray_open(&self) -> Result<Vec<crate::storage::SessionTrayEntry>> {
        let Some(storage) = self.storage.lock().await.clone() else {
            return Ok(Vec::new());
        };
        storage.pending_tray_open_sessions().await
    }

    /// Convenience entry (`confirm_stale = false`): the plugin proxy + tests
    /// for fresh gates, rejects, and non-command asks. A STALE gated-command
    /// Approve through this path returns `StaleGateNeedsConfirm` rather than
    /// executing — see [`resolve_choice_confirmable`].
    pub async fn resolve_choice(&self, choice_id: &str, picked: String) -> Result<ResolveOutcome> {
        self.resolve_choice_confirmable(choice_id, picked, false)
            .await
    }

    /// Called by the UI when the user clicks a choice button. `confirm_stale =
    /// true` lets an explicitly-confirmed Approve EXECUTE a stale gated command
    /// (the requesting agent has moved on; the user has acknowledged the repo
    /// state may have changed).
    pub async fn resolve_choice_confirmable(
        &self,
        choice_id: &str,
        picked: String,
        confirm_stale: bool,
    ) -> Result<ResolveOutcome> {
        self.resolve_choice_attributed(choice_id, picked, confirm_stale, None).await
    }

    pub(crate) async fn resolve_choice_attributed(
        &self, choice_id: &str, picked: String, confirm_stale: bool,
        claim: Option<&super::control_claim::ControlClaim>,
    ) -> Result<ResolveOutcome> {
        let _admission = self.restart_barrier.admit()?;
        let picked = if claim.is_some() { crate::policy::secret_scan::redact_string(picked) } else { picked };
        let actor = claim.map(|c| &c.actor);
        // SAFETY GATE: a gated command whose requesting agent has moved on
        // (client-side MCP timeout / restart) would run blind on a one-click
        // Approve, against a repo state that may have changed since it was
        // parked. Detect that BEFORE the atomic flip and bail to
        // StaleGateNeedsConfirm so nothing flips or executes until the user
        // confirms. Reject / non-executing picks are always safe and skip this.
        // (A vanishingly-small race exists if the agent's receiver drops in the
        // window between this peek and the flip below; the cost is one execution
        // of a command that was live <1ms ago — current context — so it's
        // acceptable. The real target is long-stale / post-restart commands.)
        if !confirm_stale
            && matches!(gate_verdict(&picked), crate::policy::ViolationOutcome::Approved)
        {
            if let Some((command, asked_at)) = self.stale_gated_command(choice_id).await {
                return Ok(ResolveOutcome::StaleGateNeedsConfirm { command, asked_at });
            }
        }

        // **Whose gate is this — asked BEFORE the flip.** After it, the only way
        // to tell is a second read, and that read's failure is indistinguishable
        // from "not a gate": `.ok().flatten()` swallowed it, the lift never
        // fired, and the ring stayed latched for the life of the process. The
        // withdraw path has always read first; this one now does too. The row's
        // kind and asker ride along (0081): a `close` card's Approve is a close
        // request, decided after the same lift.
        let gate_row = {
            let storage = self.storage.lock().await.clone();
            match storage {
                Some(storage) => match storage.get_tray_entry(choice_id).await {
                    Ok(row) => row
                        .filter(|row| {
                            row.status == "pending"
                                && crate::storage::is_gate_row(&row.kind, row.options_json.as_deref())
                        })
                        .map(|row| (row.session_id, row.kind, row.agent, row.close_archive)),
                    Err(e) => {
                        // Not silent, and not fatal: the flip below still runs,
                        // and the latch reseeds from the durable rows on the
                        // next respawn.
                        tracing::warn!(
                            ?e,
                            choice_id,
                            "gate check before resolve failed; if this was a gate its \
                             latch will not lift until the session respawns"
                        );
                        None
                    }
                },
                None => None,
            }
        };
        // Flip the row pending→answered first (so the UI/tray updates even if the
        // in-memory parked entry is gone — e.g. after a restart). `rows == 1`
        // means THIS call won the atomic transition; gate resolve-time
        // gated-command execution on it so a duplicate / stale resolve can't
        // double-run. This is the durable exactly-once that replaces the
        // in-memory oneshot's guarantee.
        let settled = {
            let storage = self.storage.lock().await.clone();
            match storage {
                Some(storage) if claim.is_some() => self.claim_delegated_answer(&storage, choice_id, &picked, claim.unwrap()).await?,
                Some(storage) => match storage.answer_tray_entry(choice_id, &picked).await {
                    Ok(settled) => settled,
                    Err(e) => {
                        tracing::warn!(?e, choice_id, "answer_question storage update failed");
                        None
                    }
                },
                None => None,
            }
        };
        let flipped = settled.is_some();
        let halted_by = settled.and_then(|card| card.halted_by);
        // The ring may resume as soon as it sees the resolution. Carry this
        // through delivery so it never wakes before the answer/result exists
        // or before the bridge has finished clearing the approval's wait flag.
        let gate_resolution = if flipped {
            gate_row.as_ref().map(|(session_id, kind, agent, archive)| {
                (session_id.clone(), agent.clone(),
                 kind == crate::storage::QuestionKind::Close.as_str()
                    && matches!(gate_verdict(&picked), crate::policy::ViolationOutcome::Approved), *archive)
            })
        } else {
            None
        };
        if flipped {
            if let Some((session_id, kind, agent, _)) = gate_row {
                // 0081: a `close` card's verdict, on the flip only (so a duplicate
                // resolve cannot close twice or decline twice). Approve → the same
                // `SessionCloseRequest` the agent's direct close emits, routed by
                // main.rs to `AppState::close_session` — D15's epilogue runs
                // unchanged. Reject → a row telling the executor to keep working;
                // its typed reasoning still arrives as the user's answer row.
                if kind == crate::storage::QuestionKind::Close.as_str() {
                    if matches!(gate_verdict(&picked), crate::policy::ViolationOutcome::Approved) {
                        tracing::info!(session = %session_id, %agent, decision_actor = ?actor, "close card APPROVED — closing");
                        // Requested below, after the ring receives its quiet
                        // latch clear. The epilogue can then summon its turn.
                    } else {
                        let storage = self.storage.lock().await.clone();
                        if let Some(storage) = storage {
                            let _ = crate::core::post_system_notice(
                                &storage,
                                Some(self),
                                &session_id,
                                crate::storage::MessageKind::SystemNotice,
                                format!(
                                    "[System: {} DECLINED close card {choice_id} ({picked}). The session stays open; follow the decision's instructions.]",
                                    actor.map(|a| format!("{} of {}", a.slug, a.session_id)).unwrap_or_else(|| "the user".into())
                                ),
                                None,
                            )
                            .await;
                        }
                    }
                }
            }
            // A reviewer-down override REQUEST resolves here (vision alignment,
            // 2026-08-14): Approve moves the reason into the active override —
            // the commit gate reads it — and Reject drops the request so the
            // block stands. Consumed either way, and only on the flip, so a
            // duplicate resolve cannot re-apply it.
            let pending_override = self
                .pending_override_requests
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(choice_id);
            if let Some((session_id, reason)) = pending_override {
                // An Approve/Reject gate: only the listed Approve lifts a block.
                if matches!(gate_verdict(&picked), crate::policy::ViolationOutcome::Approved) {
                    tracing::warn!(
                        session = %session_id,
                        reason = %reason,
                        "reviewer-down commit block override APPROVED"
                    );
                    self.reviewer_override
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(session_id.clone(), reason);
                    // Publishes queued for the downed reviewer's read can never
                    // settle now — release them to the user, marked unreviewed
                    // (feedback #32).
                    self.release_queued_outward_unreviewed(&session_id).await;
                } else {
                    tracing::info!(
                        session = %session_id,
                        "reviewer-down override request REJECTED; the block stands"
                    );
                }
            }
        }
        let mut delivered: Result<ResolveOutcome> = async {
        let parked = self.pending.lock().await.remove(choice_id);
        match parked {
            Some(p) => {
                // Write violation record FIRST (before unblocking the agent)
                // so the audit trail captures the decision even if the agent
                // crashes immediately after receiving the result.
                let outcome = if p.choice.options.iter().map(String::as_str).eq(["Approve", "Reject"]) {
                    gate_verdict(&picked)
                } else {
                    outcome_from_picked(&picked)
                };
                if let (Some(log), Some(ctx)) = (self.violations.as_ref(), &p.choice.approval) {
                    let _ = log
                        .record(
                            p.choice.session_id.clone(),
                            p.choice.agent.clone(),
                            ctx.kind,
                            ctx.action.clone(),
                            outcome,
                            match actor {
                                Some(a) => Some(format!("Decision by {} of {}. {}", a.slug, a.session_id, ctx.detail.as_deref().unwrap_or(""))),
                                None => ctx.detail.clone(),
                            },
                        )
                        .await;
                }

                // Ready the live caller before unblocking its hook, preserving
                // an agent halt or remaining gates. Recheck after a possible
                // long OOB run, immediately before notifying the ring.
                if p.gate {
                    self.prepare_gate_release(&p.choice.session_id).await;
                } else if !self.session_is_held(&p.choice.session_id).await {
                    self.clear_session_awaiting(&p.choice.session_id).await;
                }
                // The decision's own row, written BEFORE the waiter is
                // unblocked. A LIVE waiter (the push hook) takes the decision
                // in-band and nothing else would record it: a controller's
                // decision has posted this notice since 0114, and a human's
                // does too now (feedback #140 — the typed reason reached the
                // hook as a bare rejection and left no row behind). With no
                // live waiter the answer becomes its own OOB row below, so
                // only the controller's attribution notice is kept there.
                let live_waiter = !p.tx.is_closed();
                if live_waiter || actor.is_some() {
                    if let Some(storage) = self.storage_handle().await {
                        let who = match actor {
                            Some(a) => format!("{} of {}", a.slug, a.session_id),
                            None => "the user".to_string(),
                        };
                        crate::core::post_system_notice(&storage, Some(self), &p.choice.session_id,
                            crate::storage::MessageKind::SystemNotice,
                            format!("Decision {choice_id} answered by {who}: {picked}"), None).await;
                    }
                }
                let decision = GateDecision {
                    choice_id: choice_id.to_string(),
                    picked,
                    actor: actor.cloned(),
                    halted_by,
                };
                match p.tx.send(decision) {
                    // The live hook proceeds on its own: a push on approve,
                    // nothing on reject. bot-hq runs nothing on this arm.
                    Ok(()) => Ok(ResolveOutcome::Delivered),
                    Err(decision) => {
                        let picked = decision.picked;
                        let end = match flipped {
                            true => ChoiceEnd::Answered { halted_by: decision.halted_by },
                            false => ChoiceEnd::Unanswered,
                        };
                        // Nobody is waiting on the oneshot. For `ask_user_choice`
                        // that is the NORMAL case — the tool is non-blocking (rc3
                        // D35) and dropped its receiver at park time — so this is the
                        // primary path, not a fallback; for a blocking approval it
                        // means the client-side MCP timeout beat the pick. Either
                        // way the answer becomes the user's row; the gated command,
                        // if any, comes from the in-memory approval ctx.
                        // Round 12: a push gate's rebuilt command runs HERE
                        // and only here — the `Ok(())` arm above means the
                        // hook is alive and proceeds with its own push, so
                        // running it there too would push twice (EYES F3).
                        let command = p.choice.approval.as_ref().and_then(executable_command);
                        let command = command.as_deref();
                        // Age-stamp from the durable row (the in-memory park
                        // carries no ask-time); a miss just omits the line.
                        let asked_at = {
                            let storage = self.storage.lock().await.clone();
                            match storage {
                                Some(storage) => storage
                                    .get_tray_entry(choice_id)
                                    .await
                                    .ok()
                                    .flatten()
                                    .map(|row| row.asked_at),
                                None => None,
                            }
                        };
                        let is_gate = p.gate;
                        Ok(self
                            .deliver_oob(
                                choice_id,
                                p.choice.session_id.clone(),
                                &p.choice.question,
                                &p.choice.options,
                                picked,
                                command,
                                flipped,
                                end,
                                asked_at,
                                is_gate,
                                actor,
                            )
                            .await)
                    }
                }
            }
            None => {
                // No in-memory parked oneshot (the #2 reopened-session bug: the
                // session was closed — oneshot dropped — then reopened, and the
                // resumed agent re-asked with a NEW choice_id while the user
                // answered the OLD tray row). Reconstruct from the durable
                // session_tray row and fall back to OOB stdin delivery so
                // CoreAppState injects the answer into the live (respawned)
                // session — the only channel to a resumed subprocess.
                let q = {
                    let storage = self.storage.lock().await.clone();
                    match storage {
                        Some(storage) => storage.get_tray_entry(choice_id).await?,
                        None => None,
                    }
                };
                let Some(q) = q else {
                    return Err(anyhow::anyhow!("no pending choice with id {choice_id}"));
                };
                let options: Vec<String> = q
                    .options_json
                    .as_deref()
                    .and_then(|j| serde_json::from_str(j).ok())
                    .unwrap_or_default();
                // **The audit record, on this path too** (round 10). The
                // in-memory branch above writes violations.jsonl from the
                // approval context it parked with; a gate answered after a
                // restart (or after `unregister_session` dropped the park) came
                // through here and was never recorded, while the descriptor
                // told the agent every outcome is. The context is not on the
                // row, so the KIND is reconstructed from the row's shape: a
                // gated command is the Tool Gate's; any other gate row is a
                // generic approval (a push gate resolves in-band with its hook
                // blocked on it, so it does not reach here). **Only when the
                // row FLIPPED** (round 11) — a repeat click on an answered gate
                // flips nothing, runs nothing and lifts nothing, and used to
                // append a second, possibly contradicting record. And the pick
                // is read the way the live branch reads it: the fail-closed
                // `gate_verdict` for the host's canonical menu, the label
                // mapper for an agent's own menu (`request_approval`), which
                // `gate_verdict` audited as Denied on an approving pick.
                let is_request = q.kind == crate::storage::QuestionKind::Request.as_str();
                if flipped
                    && (is_request || crate::storage::is_gate_row(&q.kind, q.options_json.as_deref()))
                {
                    if let Some(log) = self.violations.as_ref() {
                        let (kind, action) = match q.command_text.as_deref() {
                            // A push gate's row carries its rebuilt `git push`
                            // (round 12) — the audit names the gate it is.
                            Some(cmd) if crate::policy::push_rerun_refspecs(cmd).is_some() => {
                                (crate::policy::ViolationKind::PushGate, cmd.to_string())
                            }
                            Some(cmd) => (crate::policy::ViolationKind::ToolBlocklist, cmd.to_string()),
                            None => (crate::policy::ViolationKind::GenericApproval, q.prompt.clone()),
                        };
                        let outcome = if crate::storage::is_gate_options(q.options_json.as_deref()) {
                            gate_verdict(&picked)
                        } else {
                            outcome_from_picked(&picked)
                        };
                        let _ = log
                            .record(
                                q.session_id.clone(),
                                q.agent.clone(),
                                kind,
                                action,
                                outcome,
                                Some(match actor {
                                    Some(a) => format!("Decision by {} of {}; resolved from the durable tray row", a.slug, a.session_id),
                                    None => "resolved from the durable tray row (no live park)".to_string(),
                                }),
                            )
                            .await;
                    }
                }
                let is_gate = crate::storage::is_gate_row(&q.kind, q.options_json.as_deref());
                let end = match flipped {
                    true => ChoiceEnd::Answered { halted_by },
                    false => ChoiceEnd::Unanswered,
                };
                Ok(self
                    .deliver_oob(
                        choice_id,
                        q.session_id.clone(),
                        &q.prompt,
                        &options,
                        picked,
                        q.command_text.as_deref(),
                        flipped,
                        end,
                        Some(q.asked_at.clone()),
                        is_gate,
                        actor,
                    )
                    .await)
            }
        }
        }.await;
        if let Some((session_id, agent, closing, archive)) = gate_resolution {
            let may_resume = self.prepare_gate_release(&session_id).await;
            let notified = self.notify_ring_gate_with_resume(&session_id, choice_id, false, !closing && may_resume).await;
            if let Ok(ResolveOutcome::DeliveredOutOfBand { gate_notified, .. }) = &mut delivered {
                *gate_notified = notified;
            }
            if closing {
                self.request_session_close(session_id, agent, archive);
            }
        }
        delivered
    }

    /// An internal retry may deliver work after a mechanical host stop. Clear
    /// that recap only after a page actually landed, never on an empty deal or
    /// a drain stopped by Pause. Agent halts and pending gates still own the
    /// awaiting flag; reuse the same conditional cleanup as a gate release.
    pub(crate) async fn clear_host_halt_after_delivery(&self, session_id: &str) {
        self.reached("handed over");
        let tracker = self.session_activity.lock().await.get(session_id).and_then(std::sync::Weak::upgrade);
        if tracker.is_some_and(|activity| activity.holds_wakes()) {
            return;
        }
        let Some(storage) = self.storage.lock().await.clone() else { return };
        match storage.session_halt(session_id).await {
            Ok(Some((by, _, _))) if by == "system" => {
                // prepare_gate_release's UPDATE is author-predicated, so an
                // agent halt arriving after this read cannot be erased.
                self.prepare_gate_release(session_id).await;
            }
            Err(error) => tracing::warn!(session_id, %error, "work delivered but host halt state could not be read"),
            _ => {}
        }
    }

    /// Complete the old approval's cleanup BEFORE handing scheduling to the
    /// ring. AppState must not subsequently clear a recap the ring just wrote.
    async fn prepare_gate_release(&self, session_id: &str) -> bool {
        if let Some(storage) = self.storage.lock().await.clone() {
            match storage.clear_host_session_halt(session_id).await {
                Ok(true) => self.notify_halts_cleared(session_id.to_string()),
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(session_id, %error, "gate resolved but host halt could not be readied");
                    return false;
                }
            }
            match waits_on(&storage, session_id).await {
                Ok(WaitsOn { halt_by: Some(by), .. }) if by != "system" => return false,
                Ok(WaitsOn { gate: true, .. }) => return true,
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(session_id, %error, "gate resolved but what the session waits on is unreadable; holding");
                    return false;
                }
            }
        }
        self.clear_session_awaiting(session_id).await;
        true
    }

    /// A gate went without an answer (withdrawn, or replaced by a newer
    /// park): the session stops reading `awaiting_user` when nothing else
    /// keeps it waiting — no pending gate and no standing halt, a host's
    /// included (#263). Every answer clears the flag itself; these two had
    /// nobody to do it, so a turn still at work read as waiting on the user.
    async fn settle_awaiting(&self, session_id: &str) {
        let Some(storage) = self.storage.lock().await.clone() else { return };
        let seen = self.awaiting_raised(session_id).await;
        match waits_on(&storage, session_id).await {
            Ok(WaitsOn { halt_by: None, gate: false }) => {
                self.clear_awaiting_unless_raised(session_id, seen).await;
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(session_id, %error, "a gate went unanswered but what the session waits on is unreadable; holding"),
        }
    }

    /// How often the session was flagged as awaiting: read BEFORE the rows a
    /// [`Self::clear_awaiting_unless_raised`] decides by.
    async fn awaiting_raised(&self, session_id: &str) -> u64 {
        let _flags = self.session_awaiting.lock().await;
        self.awaiting_marks.lock().unwrap_or_else(|p| p.into_inner()).get(session_id).map_or(0, |mark| mark.raised)
    }

    /// Clear the flag, unless the session was flagged again since `seen` was
    /// read or a halt with no row stands. Every setter writes its row before
    /// it flags the session, so a park the rows did not show yet has raised
    /// the count, or will set the flag after this. Nothing is ever set back
    /// here, so an answer that lands meanwhile cannot be undone.
    async fn clear_awaiting_unless_raised(&self, session_id: &str, seen: u64) -> bool {
        {
            let flags = self.session_awaiting.lock().await;
            let mark = self.awaiting_marks.lock().unwrap_or_else(|p| p.into_inner()).get(session_id).copied().unwrap_or_default();
            if mark.raised != seen || mark.unrecorded_halt {
                return false;
            }
            if let Some(flag) = flags.get(session_id) {
                flag.store(false, Ordering::Release);
            }
        }
        let tracker = self.session_activity.lock().await.get(session_id).and_then(std::sync::Weak::upgrade);
        if let Some(tracker) = tracker {
            tracker.refresh();
        }
        true
    }

    /// Persist + broadcast a tray answer as the user's row — **the primary
    /// delivery for every `ask_user_choice`** (the tool parks and drops its
    /// receiver at park time, rc3 D35, so `resolve_choice`'s in-memory `send`
    /// always misses and lands here) and the only one for a durable row whose
    /// park predates a restart. Builds the compact user message, runs any
    /// approved gated command when `flipped` (the atomic exactly-once already
    /// won), invalidates the bell / tray via `ChoiceResolved`, and returns
    /// `DeliveredOutOfBand` — carrying the RECEIPT — so
    /// `CoreAppState::resolve_choice` can wake an idle ring. The callers differ
    /// only in where `session_id` / `question` / `command_text` come from.
    /// (This used to be documented as the two "receiver-gone" fallbacks; that
    /// was true until the tool stopped blocking.)
    #[allow(clippy::too_many_arguments)]
    async fn deliver_oob(
        &self,
        choice_id: &str,
        session_id: String,
        question: &str,
        options: &[String],
        picked: String,
        command_text: Option<&str>,
        flipped: bool,
        end: ChoiceEnd,
        asked_at: Option<String>,
        is_gate: bool,
        actor: Option<&crate::storage::ControlActor>,
    ) -> ResolveOutcome {
        // The "approved since you asked" block decorates QUESTIONS only (round
        // 10, B5). A gate is not a premise that a later gate can overtake — and
        // every approved gate lands as its own answer row with its own output,
        // so on an approval row the block only ever listed the sibling gates of
        // the same batch ("… merge 528 (8m later) … whether it succeeded is not
        // recorded", `s-766f4ab9`), telling the agent nothing it did not already
        // have and warning it about a premise a gate does not carry.
        //
        // `is_gate` comes from the CALLER (round 12): the parked approval
        // context on the live path, `is_gate_row` on the durable-row path —
        // the same predicate every latch path reads. This used to re-derive
        // it from `command_text || canonical menu`, which missed an agent's
        // `request_approval` with its own labels, so that gate got the
        // mooting block its doc excludes.
        let mooting = if is_gate {
            Vec::new()
        } else {
            self.gates_approved_since(&session_id, choice_id, asked_at.as_deref())
                .await
        };
        // **F10: the answer is built from REDACTED pieces, and the user's own
        // words are kept as written** (the user's pick `7e3308f1`: "redact every
        // stored row except what you type yourself"). Redacting the composed
        // body instead redacted a token the user typed into their answer on
        // purpose.
        //
        // Whether the pick is one of the options is decided FIRST, against the
        // options as they are held: a listed pick is agent text — and a row
        // parked on 1.0.7 holds its options raw — so it is redacted; an unlisted
        // pick is the user typing, and is not.
        use crate::policy::secret_scan::{redact, redact_string};
        let listed = options.contains(&picked);
        let shown_pick = if listed { redact(&picked) } else { std::borrow::Cow::Borrowed(picked.as_str()) };
        let question = redact(question);
        let options: Vec<String> = options.iter().map(|o| redact(o).into_owned()).collect();
        // The WHOLE command is redacted before the body cuts its first line to
        // 160 characters (EYES 008f1973): cut first, and a token straddling the
        // cut falls under its pattern's minimum length and survives the scan.
        let command_shown = command_text.map(redact);
        let mooting: Vec<(String, String)> = mooting
            .into_iter()
            .map(|(command, answered_at)| (redact_string(command), answered_at))
            .collect();
        // What the approved command's run produced, when one ran (0087).
        let mut gate_run: Option<GateRan> = None;
        let answerer = if actor.is_some() { "the delegated controller" } else { "the user" };
        let mut body = super::util::oob_resolution_body_by(
            choice_id,
            &question,
            &options,
            &shown_pick,
            listed,
            asked_at.as_deref(),
            command_shown.as_deref(),
            &mooting,
            answerer,
        );
        if let Some(actor) = actor {
            body.insert_str(0, &format!("Delegated answer by {} of {}.\n", actor.slug, actor.session_id));
        }
        if flipped {
            // The gate runs the command and reads the verdict RAW; only what it
            // writes is redacted — the command's output, which is how a secret
            // it printed would otherwise reach the agent, every peer and
            // claude-code's transcript.
            let mut run = String::new();
            gate_run = self
                .maybe_run_gated(&session_id, choice_id, command_text, &picked, &mut run, false)
                .await.into_ran();
            body.push_str(&redact(&run));
        }
        if flipped
            && command_text.is_none()
            && question.ends_with(crate::signaling::server::NO_LATE_PUSH)
            && matches!(gate_verdict(&picked), crate::policy::ViolationOutcome::Approved)
        {
            body.push_str(
                "\n\nNothing was pushed: the push had ended before this answer. Run the command again \
                 from the push on; it is asked for again.",
            );
        }
        // The phase is read HERE, not in `CoreAppState::resolve_choice` where it
        // used to be. The envelope is part of the row, so it has to be known
        // before the INSERT; reading it after and prepending it to the wire is
        // precisely how this path came to record one thing and deliver another.
        //
        // The alternative — carry the receipt out and let core apply the phase —
        // cannot work: a receipt is immutable, so core would either wire the
        // undecorated body (dropping `[PHASE: X]` from what the agent reads) or
        // write a second row for one answer. So the lookup moves to the bridge
        // instead, following `session_activity` — the one other per-session map
        // here that holds a `Weak` back into a live session's state.
        //
        // It also costs core nothing it was relying on: core read the phase
        // microseconds later under the sessions lock, so the only observable
        // difference is a concurrent `advance_phase` landing in that window,
        // where taking the post-time phase is the correct one — it is the phase
        // the row says the agent was told.
        // The open-blocking banner rides EVERY user-origin delivery, not only
        // the typed-message path (Batch 9 T12, dissect #21): a tray answer
        // landing while a blocking finding was open used to carry a bare
        // phase envelope, so the banner appeared on one delivery and vanished
        // on the next while the finding still gated commits. Same fail-safe-0
        // posture as `broadcast_user_message` — the banner is salience, not
        // the gate.
        let open_blocking = {
            let storage = self.storage.lock().await.clone();
            match storage {
                Some(s) => s
                    .count_open_blocking_findings(&session_id)
                    .await
                    .unwrap_or(0) as usize,
                None => 0,
            }
        };
        let envelope = self
            .current_session_phase(&session_id)
            .await
            .map(|phase| {
                crate::storage::Envelope::phase(phase.name()).with_open_blocking(open_blocking)
            });
        let receipt = {
            let storage = self.storage.lock().await.clone();
            // A failed claim alone does not make a pick late (the card
            // might already be answered). Bind the already masked pick to
            // the human message itself. Never affect its delivery on error.
            let mut envelope = envelope;
            if !flipped && actor.is_none() && !is_gate && command_text.is_none() {
                if let Some(s) = &storage {
                    match s.get_tray_entry(choice_id).await {
                        Ok(Some(row)) if row.session_id == session_id && row.ended_question() => {
                            envelope = Some(envelope.unwrap_or_default().with_late_pick(&row, &shown_pick));
                        }
                        Err(e) => tracing::warn!(?e, choice_id, "could not check a late question pick"),
                        _ => {}
                    }
                }
            }
            match storage {
                // The VERBATIM door (F10): every piece of `body` that is not the
                // user's own words was redacted above, and the store must not
                // redact what they typed.
                Some(storage) => match storage
                    .post_to_channel_verbatim(
                        session_id.as_str(),
                        // `origin = "user"` + no slug: the OOB replay is the
                        // user's own answer, not a host injection, and this is
                        // what `insert_message(Author::User, ..)` resolved to
                        // before the envelope forced the direct call.
                        if actor.is_some() { "system" } else { "user" },
                        None,
                        if actor.is_some() { MessageKind::SystemNotice.as_str() } else { MessageKind::Text.as_str() },
                        // Borrowed, not moved: `body` is returned to the caller
                        // too (see the outcome's field doc). One copy, exactly
                        // as the `&body` this replaced.
                        body.as_str(),
                        envelope,
                    )
                    .await
                {
                    Ok(m) => {
                        // The answer is the user's own words — recorded for the
                        // put-back after a compaction (B1d) as the pick with the
                        // question it answered, built from the redacted pieces;
                        // never the body, which carries the gate's output.
                        let words = user_words_of_answer(choice_id, &question, &shown_pick, command_shown.as_deref());
                        if actor.is_none() {
                            if let Err(e) = storage.record_user_words(&session_id, m.message_id(), &words).await {
                                tracing::warn!(?e, %session_id, "the tray answer was not recorded as the user's words");
                            }
                        }
                        Some(m)
                    }
                    Err(e) => {
                        tracing::warn!(
                            ?e,
                            %session_id,
                            "out-of-band choice-resolution message failed to persist"
                        );
                        None
                    }
                },
                None => {
                    tracing::warn!(
                        %session_id,
                        "resolve_choice: agent receiver gone AND no storage wired — \
                         pick recorded but not delivered"
                    );
                    None
                }
            }
        };
        if let Some(receipt) = &receipt {
            self.notify_message_persisted(Arc::from(session_id.as_str()), receipt.message_id());
            if flipped && actor.is_none() {
                self.schedule_user_wait(&session_id, Some(receipt.message_id()));
            }
        }
        // 0087: link the gate to its run — the delivery row that carries the
        // (already redacted) output, the exit code and the time — so
        // `gate_status` can answer with them. The running mark is held until
        // the link is written, so a status read never falls between "no longer
        // running" and "linked".
        if let Some(ran) = gate_run.take() {
            if let Some(storage) = self.storage.lock().await.clone() {
                if let Err(e) = storage
                    .set_tray_run_result(
                        choice_id,
                        receipt.as_ref().map(|r| r.message_id()),
                        ran.exit_code,
                        ran.ran_ms,
                    )
                    .await
                {
                    tracing::warn!(?e, choice_id, "could not record the gate's run result");
                }
            }
            drop(ran);
        }
        if flipped && is_gate {
            if let (Some(receipt), Some(storage)) = (&receipt, self.storage.lock().await.clone()) {
                if let Err(error) = storage.link_gate_resolution(choice_id, receipt.message_id()).await {
                    tracing::warn!(%error, choice_id, "could not link the gate answer receipt");
                }
            }
        }
        // Without this the row flips to `answered` in the DB but the cached
        // pending counts (bell + tray) never invalidate.
        let _ = self.event_tx.send(SignalingEvent::ChoiceResolved {
            choice_id: choice_id.to_string(),
            picked,
            end,
        });
        ResolveOutcome::DeliveredOutOfBand {
            session_id,
            body,
            receipt,
            gate_notified: false,
        }
    }

    /// `(command, answered_at)` for gated commands in this session APPROVED
    /// AFTER `asked_at` — the events that may have overtaken the question now
    /// being replayed (issues.md #18). Oldest-first; the row being resolved is
    /// excluded, and a rejected gate never ran so it is not an overtaking event.
    ///
    /// Fail-open in every direction (no `asked_at`, no storage, query error,
    /// unparseable timestamp → empty): this decorates a replay the agent needs
    /// either way, so it must never be able to fail the delivery. Same posture
    /// as the age-stamp it sits beside.
    ///
    /// Scope is this session on purpose. A push from ANOTHER session can moot a
    /// question here too, but nothing in `session_tray` observes that — it would
    /// need a repo-state watcher, which is a different mechanism (filed, not
    /// built).
    async fn gates_approved_since(
        &self,
        session_id: &str,
        resolving_choice_id: &str,
        asked_at: Option<&str>,
    ) -> Vec<(String, String)> {
        let Some(asked) = asked_at.and_then(parse_tray_ts) else {
            return Vec::new();
        };
        let Some(storage) = self.storage.lock().await.clone() else {
            return Vec::new();
        };
        let Ok(rows) = storage.answered_gates_for_session(session_id).await else {
            return Vec::new();
        };
        rows.into_iter()
            .filter(|row| row.choice_id != resolving_choice_id)
            .filter(|row| {
                matches!(
                    gate_verdict(row.picked_option.as_deref().unwrap_or("")),
                    crate::policy::ViolationOutcome::Approved
                )
            })
            .filter_map(|row| {
                let answered_at = row.answered_at?;
                let command = row.command_text?;
                let ts = parse_tray_ts(&answered_at)?;
                (ts > asked).then_some((command, answered_at))
            })
            .collect()
    }

    /// Run an approved action_gate (ToolBlocklist) command at resolve time and
    /// append its output to the OOB `body`. This is the ONLY path an approved
    /// PARKED command runs through: `action_gate` parks and returns at once
    /// (rc3 D35; an auto-allowed keyword executes directly and never parks),
    /// so nothing runs "in-band" — every approval lands here through
    /// `deliver_oob`, whether the agent's tool future is still open, timed out
    /// or predates a restart. `command` is None for any non-executing tray
    /// item; a no-op unless the pick is Approved. Callers gate this on the
    /// atomic status flip so it runs exactly once.
    ///
    /// Distinguishes a new run/refusal from an unchanged request. A run holds
    /// its running mark until the caller has linked the delivery row.
    async fn maybe_run_gated(
        &self,
        session_id: &str,
        choice_id: &str,
        command: Option<&str>,
        picked: &str,
        body: &mut String,
        deferred: bool,
    ) -> GateRunOutcome {
        let Some(command) = command else { return GateRunOutcome::Unchanged };
        // Only the LISTED Approve runs a parked command (`gate_verdict`): the
        // user's own words are carried to the agent, never executed as a yes.
        if !matches!(gate_verdict(picked), crate::policy::ViolationOutcome::Approved) {
            return GateRunOutcome::Unchanged;
        }
        self.run_authorized_gate(session_id, choice_id, command, body, deferred, GateRunAuthority::UserApproval).await
    }

    async fn run_authorized_gate(
        &self,
        session_id: &str,
        choice_id: &str,
        command: &str,
        body: &mut String,
        deferred: bool,
        authority: GateRunAuthority,
    ) -> GateRunOutcome {
        // The gate's row: the body hash its review covered (0084), for an
        // edit the live body its reviewer's diff was made against (0088), and
        // the bound the agent asked for (0093).
        let row = match self.storage.lock().await.clone() {
            Some(storage) => storage.get_tray_entry(choice_id).await.ok().flatten(),
            None => None,
        };
        if let GateRunAuthority::ReviewedAuto { body_row_id } = authority {
            if !row.as_ref().is_some_and(|r| !r.approval_required && r.body_row_id == Some(body_row_id)
                && r.reviewed_at.is_some() && r.status == "queued") {
                return GateRunOutcome::Unchanged;
            }
        }
        // The run window (0098, feedback #66a): closed → refused; not yet open
        // → the run is SCHEDULED for its start (the scheduler calls back here
        // with `deferred`), and this approval delivers only the promise.
        if let Some(r) = row.as_ref() {
            let now = crate::storage::now_utc();
            if let (false, Some(not_before)) = (deferred, r.run_not_before.as_deref()) {
                if now.as_str() < not_before {
                    let behind = self.gate_waits_behind(r).await.map(|g| super::gate_lines::waits_behind_text(&g)).unwrap_or_default();
                    body.push_str(&format!(
                        "Scheduled: the run window opens at {} UTC, so bot-hq runs `{command}` then, \
                         unattended, unless the user cancels it from the Tray tab first. The output \
                         arrives as its own row when it runs; gate_status says \"scheduled\" until then.{behind}",
                        super::action_gate::window_time(not_before)
                    ));
                    if let Some(storage) = self.storage.lock().await.clone() {
                        let (notice, envelope) = super::action_gate::with_command(command, |shown| {
                            format!(
                                "{GATE_SCHEDULED} {} approved — scheduled to run at {} UTC (window closes {}): {shown}{behind}",
                                &choice_id[..choice_id.len().min(8)],
                                super::action_gate::window_time(not_before),
                                r.run_not_after.as_deref().map(super::action_gate::window_time).unwrap_or_default()
                            )
                        });
                        let _ = crate::core::post_system_notice(
                            &storage,
                            Some(self),
                            session_id,
                            MessageKind::SystemNotice,
                            notice,
                            envelope,
                        )
                        .await;
                    }
                    return GateRunOutcome::Unchanged;
                }
            }
        }
        let (push_rerun, limit) = gate_run_plan(command, row.as_ref());
        // **The one claim before any run** (0100, EYES 2577e626): the stamp
        // both paths take atomically, so an approval inside the window and the
        // scheduler's tick can never both run the command, and a run the app
        // was cut off in is found at boot. A claim that fails means a run is
        // in progress or done — nothing runs twice, and this is not a refusal
        // of the gate, so no refusal is recorded.
        let Ok(_admission) = self.restart_barrier.admit() else { return GateRunOutcome::Unchanged; };
        // #216 A3: an automatic run is checked against the session's Pause
        // again AT its claim — the tick's own check came before the policy
        // reads and the awaits since. Held, it stays queued and runs at the
        // first tick after Resume. (A run the USER approved runs as approved.)
        // The check is the claim's own commit fence (EYES 31ada6d1): taken
        // here, and checked again once the claim holds the database writer.
        let auto_fence = if matches!(authority, GateRunAuthority::ReviewedAuto { .. }) {
            match self.pause_admission(session_id, true).await {
                Some(fence) => fence,
                None => {
                    tracing::info!(session_id, choice_id, "automatic publication held at its claim: the session is paused");
                    return GateRunOutcome::Unchanged;
                }
            }
        } else {
            None
        };
        if let Some(storage) = self.storage.lock().await.clone() {
            let claim = match authority {
                GateRunAuthority::UserApproval => storage.claim_gate_run(choice_id).await,
                GateRunAuthority::ReviewedAuto { body_row_id } => {
                    match crate::storage::with_commit_fence(auto_fence, storage.claim_auto_gate_run(choice_id, body_row_id)).await {
                        Err(error) if crate::storage::is_fenced_out(&error) => {
                            tracing::info!(session_id, choice_id, "automatic publication held at its claim: paused while it waited for the database");
                            return GateRunOutcome::Unchanged;
                        }
                        other => other,
                    }
                }
            };
            match claim {
                Ok(true) => {
                    if matches!(authority, GateRunAuthority::ReviewedAuto { .. }) {
                        let _ = self.event_tx.send(SignalingEvent::ChoiceResolved {
                            choice_id: choice_id.into(), picked: "Auto-run started".into(), end: ChoiceEnd::Unanswered,
                        });
                    }
                }
                Ok(false) => {
                    if let Some(refusal) = row.as_ref().and_then(|r| r.run_refusal.as_deref()) {
                        // Only a run that was cut off keeps its start (#180).
                        let started = row.as_ref().and_then(|r| r.run_started_at.as_deref()).map(super::action_gate::window_time);
                        body.push_str(&match started {
                            Some(started) => {
                                format!("NOT RUN AGAIN: this command's run started at {started} UTC and was cut off ({refusal}).")
                            }
                            None => format!("NOT RUN: bot-hq had refused this gate's run already ({refusal})."),
                        });
                        return GateRunOutcome::Unchanged;
                    }
                    let started = row
                        .as_ref()
                        .and_then(|r| r.run_started_at.as_deref())
                        .map(super::action_gate::window_time)
                        .unwrap_or_else(|| "earlier".to_string());
                    body.push_str(&format!(
                        "NOT RUN AGAIN: this command's run already started at {started} UTC (it is \
                         running or finished); gate_status has its outcome."
                    ));
                    return GateRunOutcome::Unchanged;
                }
                Err(e) => {
                    tracing::warn!(?e, choice_id, "the gate run could not be claimed; not running");
                    body.push_str("NOT RUN: bot-hq could not record that the run started, so it did not start it.");
                    return GateRunOutcome::Unchanged;
                }
            }
        }
        if let Some(r) = row.as_ref() {
            let now = crate::storage::now_utc();
            if let Some(not_after) = r.run_not_after.as_deref() {
                if now.as_str() > not_after {
                    let refusal = format!(
                        "NOT RUN: the run window closed at {} UTC (now {}), so bot-hq refused to run \
                         it. Re-issue the command with a new window if it is still wanted.",
                        super::action_gate::window_time(not_after),
                        super::action_gate::window_time(&now)
                    );
                    self.refuse_approved_run(
                        session_id,
                        choice_id,
                        command,
                        row.as_ref(),
                        body,
                        &refusal,
                        &format!("the run window closed at {not_after}"),
                        "approved but NOT RUN: the run window had closed",
                    )
                    .await;
                    return GateRunOutcome::Refused;
                }
            }
        }
        // F9: while this runs the session is WAITING, not idle — the watchdog
        // reads the mark; the guard clears it whichever way we leave.
        let running = self.note_gate_running(session_id, choice_id, limit);
        let started = std::time::Instant::now();
        let ran = |exit_code: Option<i32>| GateRan {
            exit_code,
            ran_ms: started.elapsed().as_millis() as u64,
            _running: running,
        };
        // **An approved `prod_read_configure`** (Stage B): a local policy write,
        // never a shell run — only a row typed so from its INSERT, and only on
        // the user's own Approve. A row that merely LOOKS like one (its
        // command opens the same way, untyped) runs nothing either.
        let configure = row.as_ref().and_then(|r| r.exec_kind.as_deref()) == Some(super::prod_read_configure::EXEC_KIND);
        if configure || command.starts_with(super::prod_read_configure::COMMAND_HEAD) {
            let refused = match (configure, authority) {
                (false, _) => Some((
                    "NOT RUN: this card's command reads like a prod_read_configure card but the gate was not \
                     parked by that tool, so nothing was written. Use prod_read_configure."
                        .to_string(),
                    "not a prod_read_configure gate".to_string(),
                )),
                (true, GateRunAuthority::ReviewedAuto { .. }) => Some((
                    "NOT RUN: a prod_read_configure card is written only on the user's own Approve.".to_string(),
                    "no automatic policy write".to_string(),
                )),
                (true, GateRunAuthority::UserApproval) => {
                    let agent = row.as_ref().map(|r| r.agent.clone()).unwrap_or_default();
                    match self.apply_prod_read_configure(session_id, &agent, command).await {
                        Ok(text) => {
                            body.push_str(&text);
                            return GateRunOutcome::Ran(ran(Some(0)));
                        }
                        Err(refusal) => Some(refusal),
                    }
                }
            };
            if let Some((refusal, short)) = refused {
                self.refuse_approved_run(
                    session_id,
                    choice_id,
                    command,
                    row.as_ref(),
                    body,
                    &refusal,
                    &short,
                    "approved but NOT RUN: prod_read_configure refused",
                )
                .await;
                return GateRunOutcome::Refused;
            }
        }
        // **A push re-run** (round 12): the command is the sha-pinned `git push`
        // the hook's death left unrun. It gets a single-use nonce its own
        // pre-push hook redeems (instead of parking a second gate), a bound
        // sized for a network push rather than a local command (EYES F11), and
        // one line saying so — the agent reads the OOB row.
        if let Some(refspecs) = push_rerun {
            if self.refuse_moved_push(session_id, choice_id, command, row.as_ref(), body, true).await {
                return GateRunOutcome::Refused;
            }
            let nonce = self.mint_push_nonce(session_id, choice_id, refspecs);
            body.push_str(
                "Late approval: the hook that asked had already gone (the agent's \
                 `git push` was killed before you answered), so bot-hq re-ran the \
                 push it approved — the same commit, pinned by sha — with a \
                 600 s bound.\nOutput:\n",
            );
            let out = self
                .execute_gated_with(
                    session_id,
                    command,
                    PUSH_RERUN_TIMEOUT,
                    &[("BOT_HQ_PUSH_NONCE", nonce.as_str())],
                )
                .await;
            // Redeemed by the hook, or never presented (no hook, or the run died
            // first): either way nothing may redeem it later.
            self.discard_push_nonce(&nonce);
            return GateRunOutcome::Ran(match out {
                Ok(run) => {
                    body.push_str(&run.text);
                    ran(Some(run.exit_code))
                }
                Err(e) => {
                    body.push_str(&format!("bot-hq could not re-run `{command}`: {e}"));
                    ran(None)
                }
            });
        }
        // A pre-existing approval cannot bind a same-named file in the
        // session folder. Refuse before opening either bodies or scripts.
        if let Some(reason) = super::outward_body::wrapper_path_refusal(command) {
            self.refuse_approved_run(
                session_id, choice_id, command, row.as_ref(), body, reason, reason,
                "approved but NOT RUN: relative file under a directory-changing wrapper",
            ).await;
            return GateRunOutcome::Refused;
        }
        // Feedback #22: the review covered the body FILES as they were when
        // this parked; an edit since then would publish content nobody read.
        // Re-hash and refuse on any change or a missing file (0084). A row
        // with no recorded hash (parked before 0084) runs, and says so. The
        // bytes hashed here are kept: they are what the publish's read-back
        // compares with (feedback #57 #60 #97 — never a later re-read).
        let mut approved_files: Vec<(String, Vec<u8>)> = Vec::new();
        if let Some(current) = self.body_files_snapshot(session_id, command).await {
            let recorded = row.as_ref().and_then(|r| r.body_sha256.clone());
            let refusal = match (&recorded, &current) {
                (_, Err(path)) => Some((
                    format!(
                        "NOT RUN: the body file `{path}` is missing at approval, so nothing was \
                         published. Re-issue the command once it exists — the reviewer reads it first."
                    ),
                    format!("the body file `{path}` was missing at approval"),
                )),
                (Some(then), Ok((now, _))) if then != now => Some((
                    "NOT RUN: a body file of this command changed after it was reviewed, so \
                     nothing was published — the reviewed command no longer matches what would go \
                     out. Re-issue the command; the reviewer reads the new body first."
                        .to_string(),
                    "a body file changed after it was reviewed".to_string(),
                )),
                _ => None,
            };
            if let Some((refusal, short)) = refusal {
                self.refuse_approved_run(
                    session_id,
                    choice_id,
                    command,
                    row.as_ref(),
                    body,
                    &refusal,
                    &short,
                    "approved but NOT RUN: body file changed or missing after review",
                )
                .await;
                return GateRunOutcome::Refused;
            }
            if recorded.is_none() {
                body.push_str(
                    "Note: no body hash was recorded when this was parked (it predates the \
                     check), so the body file was not re-checked before running.\n",
                );
            }
            if let Ok((_, files)) = current {
                approved_files = files;
            }
        }
        // An approved EDIT replaces a live body. If that body changed after the
        // edit was queued or parked against it, running the edit would
        // overwrite the change with a body whose diff nobody saw — refused,
        // the same shape as the body-file check (EYES, s-3158eb35; 0088). So
        // is one the user approved whose last notice showed its diff against
        // another live text than there is now, be it the first one again, or
        // whose notice cannot be read to tell. A re-read of the LIVE body that
        // fails is not evidence of a change: the edit runs and the result says
        // it was not re-checked.
        if let Some(then) = row.as_ref().and_then(|r| r.live_body_sha256.clone()) {
            let live = self.live_body_sha(session_id, command).await;
            let another = match &live {
                Ok(Some(now)) if *now != then => Ok(true),
                Ok(Some(now)) if matches!(authority, GateRunAuthority::UserApproval) => {
                    self.last_diff_was_against_another(session_id, row.as_ref(), now).await
                }
                _ => Ok(false),
            };
            let refusal = match another {
                Ok(true) => Some((
                    "NOT RUN: the live body this edit replaces changed after the edit was asked \
                     for, so the edit was not made — it would overwrite that change. Re-issue \
                     the command; a reviewer in this session reads the new diff first.",
                    "the live body changed after the edit was asked for",
                    "approved but NOT RUN: the live body changed after the edit was asked for",
                )),
                Ok(false) => None,
                Err(error) => {
                    tracing::warn!(session_id, choice_id, %error, "which live text an edit's notice shows could not be read");
                    Some((
                        "NOT RUN: which live text the difference of this edit was shown for could not be \
                         read, so the edit was not made — it could overwrite a change nobody saw. Re-issue \
                         the command; a reviewer in this session reads the new diff first.",
                        "which live text the edit's difference was shown for could not be read",
                        "approved but NOT RUN: the live text of the edit's diff could not be read",
                    ))
                }
            };
            if let Some((refusal, short, audit)) = refusal {
                self.refuse_approved_run(session_id, choice_id, command, row.as_ref(), body, refusal, short, audit).await;
                return GateRunOutcome::Refused;
            }
            if let Err(why) = live {
                body.push_str(&format!(
                    "Note: the live body could not be re-read before running ({why}), so it was \
                     not re-checked.\n"
                ));
            }
        }
        // The scripts the command RUNS that were pinned at park (0096, feedback
        // #55): a changed or missing one refuses the run — the user approved
        // the script as it was, not whatever the path holds now. One the park
        // could not read is not pinned and runs as it is, with a note.
        match self
            .check_script_pins(session_id, command, row.as_ref().and_then(|r| r.pinned_scripts.as_deref()))
            .await
        {
            Ok(notes) => {
                for note in notes {
                    body.push_str(&note);
                    body.push('\n');
                }
            }
            Err((refusal, short)) => {
                self.refuse_approved_run(
                    session_id,
                    choice_id,
                    command,
                    row.as_ref(),
                    body,
                    &refusal,
                    &short,
                    "approved but NOT RUN: a pinned script changed or went missing",
                )
                .await;
                return GateRunOutcome::Refused;
            }
        }
        // The verdict line above already says "approved" and names the command;
        // this is the output, headed by one short line so an empty stdout is
        // still visibly a result rather than nothing.
        // A prod_read (group K, 0089): the database password reaches psql in
        // its environment, read now from the project's configured file. Only a
        // row the prod_read handler marked gets it — never on the strength of
        // the command's text.
        let prod_read = row.as_ref().and_then(|r| r.exec_kind.as_deref()) == Some("prod_read");
        let mut envs: Vec<(String, String)> = Vec::new();
        if prod_read {
            let cfg = self.resolve_policy_for(session_id).await.ok().and_then(|p| p.prod_read);
            // The card was parked under ONE block: if the block changed since
            // (a `prod_read_configure` write, a hand edit), the command would
            // pair that card's target with the new credential. Checked before
            // the password is read; a card parked before the check carries no
            // fingerprint and refuses too.
            if let Some(why) = cfg.as_ref().and_then(|c| c.connection_problem()) {
                let refusal = format!("NOT RUN: {why}. No password was read.");
                self.refuse_approved_run(session_id, choice_id, command, row.as_ref(), body, &refusal, "the prod_read block is a connection string", "approved but NOT RUN: prod_read connection string").await;
                return GateRunOutcome::Refused;
            }
            if let Some(cfg) = cfg.as_ref() {
                if super::prod_read::parked_fingerprint(command) != Some(cfg.fingerprint().as_str()) {
                    self.refuse_approved_run(
                        session_id,
                        choice_id,
                        command,
                        row.as_ref(),
                        body,
                        "NOT RUN: the prod_read configuration changed since this card was parked (or the \
                         card predates the check), so its query was not sent and no password was read. \
                         Re-issue prod_read; the new card shows the current target.",
                        "the prod_read configuration changed since the card",
                        "approved but NOT RUN: prod_read configuration changed",
                    )
                    .await;
                    return GateRunOutcome::Refused;
                }
            }
            match cfg.as_ref().map(super::prod_read::password) {
                Some(Ok(password)) => envs.push(("PGPASSWORD".to_string(), password)),
                Some(Err(why)) => {
                    let refusal = format!("NOT RUN: the prod_read password could not be read ({why}).");
                    self.refuse_approved_run(session_id, choice_id, command, row.as_ref(), body, &refusal, "the prod_read password could not be read", "approved but NOT RUN: prod_read password unreadable").await;
                    return GateRunOutcome::Refused;
                }
                None => {
                    self.refuse_approved_run(session_id, choice_id, command, row.as_ref(), body, "NOT RUN: the project no longer configures prod_read.", "prod_read is no longer configured", "approved but NOT RUN: prod_read not configured").await;
                    return GateRunOutcome::Refused;
                }
            }
        }
        // The last step before the run: nothing slow stands between the two.
        if self.refuse_moved_push(session_id, choice_id, command, row.as_ref(), body, false).await {
            return GateRunOutcome::Refused;
        }
        body.push_str("Output:\n");
        let env_refs: Vec<(&str, &str)> = envs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        // `limit` is the bound the running mark announced: the agent's
        // `timeout_secs` when the row carries one, else the default.
        let executed = self.execute_gated_with(session_id, command, limit, &env_refs).await;
        GateRunOutcome::Ran(match executed {
            Ok(run) => {
                // Group K (EYES): a data read's answer can be megabytes — a
                // query, a log read. Its row keeps the head and the tail.
                if prod_read || self.data_read_in(session_id, command).await.is_some() {
                    body.push_str(&cap_data_read_output(&run.text));
                } else {
                    body.push_str(&run.text);
                }
                // Feedback #57 #60 #97: what landed, read back and compared
                // with what was approved — or one line saying why not.
                if super::outward_body::is_outward(command) {
                    body.push_str(
                        &self
                            .read_back_publish(session_id, command, &run.stdout, run.exit_code, &approved_files)
                            .await,
                    );
                }
                ran(Some(run.exit_code))
            }
            Err(e) => {
                body.push_str(&format!("action_gate could not run `{command}`: {e}"));
                // A command that never started is not "approved, waiting": the
                // row says so where `gate_status` and the chat's gate chip
                // read it (EYES 47818935), the way a refused run does.
                if let Some(storage) = self.storage.lock().await.clone() {
                    let why = format!("could not start: {e}");
                    let why: String = why.chars().take(200).collect();
                    if let Err(e) = storage.set_tray_run_refusal(choice_id, &why).await {
                        tracing::warn!(?e, choice_id, "could not record that the gate's command never started");
                    }
                }
                ran(None)
            }
        })
    }

    /// The folder a push was written for stays with its card, and it runs only
    /// while the same repository lies there. True: refused, and told.
    async fn refuse_moved_push(
        &self,
        session_id: &str,
        choice_id: &str,
        command: &str,
        row: Option<&crate::storage::SessionTrayEntry>,
        body: &mut String,
        rerun: bool,
    ) -> bool {
        let pins = row.and_then(|r| r.pinned_scripts.as_deref());
        let needs_one = rerun || row.is_some_and(|r| crate::policy::push_check::card_says_held(&r.prompt, command));
        let remote = row.is_some_and(|r| crate::policy::push_check::card_says_remote(&r.prompt, command));
        let Some((refusal, short)) = self.moved_push_place(session_id, command, pins, needs_one, remote).await else { return false };
        let told = "approved but NOT RUN: the push's repository changed or is not known";
        self.refuse_approved_run(session_id, choice_id, command, row, body, &refusal, &short, told).await;
        true
    }

    /// Execute only a previously reviewed policy-authorized row. This never
    /// resolves a user choice or records user words; the result is a host row.
    pub(super) async fn execute_reviewed_auto_gate(&self, row: &crate::storage::SessionTrayEntry) -> bool {
        let Some(storage) = self.storage.lock().await.clone() else { return false };
        let (Some(command), Some(body_row_id)) = (row.command_text.as_deref(), row.body_row_id) else { return false };
        let mut output = String::new();
        let outcome = self.run_authorized_gate(
            &row.session_id, &row.choice_id, command, &mut output, true,
            GateRunAuthority::ReviewedAuto { body_row_id },
        ).await;
        if matches!(outcome, GateRunOutcome::Unchanged) { return false; }
        let (body, envelope) = super::action_gate::with_command(command, |shown| format!(
            "Automatic publication {} — authorized by auto_allow after review; no user approval was requested.\n{shown}\n{}",
            row.choice_id, crate::policy::secret_scan::redact(&output),
        ));
        let receipt = crate::core::post_system_notice(&storage, Some(self), &row.session_id, MessageKind::SystemNotice, body, envelope).await;
        let (code, ms) = match &outcome {
            GateRunOutcome::Ran(run) => (run.exit_code, run.ran_ms),
            GateRunOutcome::Refused => (None, 0),
            GateRunOutcome::Unchanged => unreachable!(),
        };
        let linked = storage.set_tray_run_result(&row.choice_id, receipt.as_ref().map(|r| r.message_id()), code, ms).await;
        if let Err(error) = &linked {
            tracing::warn!(%error, choice_id = %row.choice_id, "automatic publication result could not be linked");
        }
        drop(outcome);
        let _ = self.event_tx.send(SignalingEvent::ChoiceResolved {
            choice_id: row.choice_id.clone(), picked: "Auto-allowed after review".into(), end: ChoiceEnd::Unanswered,
        });
        if receipt.is_some() && linked.is_ok() {
            self.wake_gate_result_reader(&storage, row).await;
        }
        true
    }

    /// Run one scheduled gate whose window has opened (feedback #66a), in its
    /// folder's line (`gate_lines.rs`): through the same `maybe_run_gated` an
    /// approval does (body hashes, pins, the window's end). Its output lands
    /// as a `[system]` row linked to the gate, and the UI is told. `waited`:
    /// the line that says what it waited for. Whether it ran or was refused;
    /// `None` when neither.
    pub(super) async fn run_scheduled_gate(&self, storage: &Storage, row: &crate::storage::SessionTrayEntry, waited: Option<&str>) -> Option<bool> {
        let command = row.command_text.as_deref()?;
        // Held until the result is stored, so a restart never falls between
        // the run and its record.
        let lease = self.restart_barrier.admit().ok()?;
        let id8: String = row.choice_id.chars().take(8).collect();
        let mut run = String::new();
        let outcome = self
            .maybe_run_gated(&row.session_id, &row.choice_id, Some(command), "Approve", &mut run, true)
            .await;
        let started = match &outcome {
            GateRunOutcome::Unchanged => return None,
            GateRunOutcome::Ran(_) => true,
            GateRunOutcome::Refused => false,
        };
        let (body, envelope) = super::action_gate::with_command(command, |shown| format!(
            "{SCHEDULED_RESULT} {id8} result at {} UTC — approved at {} for the window {} – {}: {shown}\n{}{}",
            super::action_gate::window_time(&crate::storage::now_utc()),
            row.answered_at.as_deref().map(super::action_gate::window_time).unwrap_or_default(),
            row.run_not_before.as_deref().map(super::action_gate::window_time).unwrap_or_default(),
            row.run_not_after.as_deref().map(super::action_gate::window_time).unwrap_or_default(),
            waited.unwrap_or_default(),
            crate::policy::secret_scan::redact(&run)
        ));
        let receipt = crate::core::post_system_notice(
            storage,
            Some(self),
            &row.session_id,
            MessageKind::SystemNotice,
            body,
            envelope,
        )
        .await;
        let (exit_code, ran_ms) = match &outcome {
            GateRunOutcome::Ran(run) => (run.exit_code, run.ran_ms),
            GateRunOutcome::Refused => (None, 0),
            GateRunOutcome::Unchanged => unreachable!(),
        };
        let linked = storage.set_tray_run_result(
            &row.choice_id, receipt.as_ref().map(|r| r.message_id()), exit_code, ran_ms,
        ).await;
        if let Err(error) = &linked {
            tracing::warn!(%error, choice_id = %row.choice_id, "could not record the scheduled gate's run result");
        }
        // Publish the result before waking its reader; keep the running
        // mark until that durable link exists. An unrecorded result is
        // never advertised as available to the participant.
        drop(outcome);
        drop(lease);
        if receipt.is_some() && linked.is_ok() {
            self.wake_gate_result_reader(storage, row).await;
        }
        // The tray tab and the scheduled strip refetch on this.
        let _ = self.event_tx.send(SignalingEvent::ChoiceResolved {
            choice_id: row.choice_id.clone(),
            picked: "Approve".to_string(),
            end: ChoiceEnd::Unanswered,
        });
        Some(started)
    }

    async fn wake_gate_result_reader(&self, storage: &Storage, row: &crate::storage::SessionTrayEntry) {
        if !matches!(storage.get_session(&row.session_id).await, Ok(Some(session)) if session.closed_at.is_none()) {
            return;
        }
        let issuer = match storage.participant_by_slug(&row.session_id, &row.agent).await {
            Ok(issuer) => issuer,
            Err(error) => {
                tracing::warn!(%error, choice_id = %row.choice_id, "could not find the scheduled result's reader");
                return;
            }
        };
        let reader = if issuer.as_ref().is_some_and(|p| p.enabled) {
            issuer
        } else {
            match storage.next_active_participant(&row.session_id, issuer.as_ref()).await {
                Ok(reader) => reader,
                Err(error) => {
                    tracing::warn!(%error, choice_id = %row.choice_id, "could not find a successor to read the scheduled result");
                    return;
                }
            }
        };
        let Some(reader) = reader else { return };
        let tx = self.session_sequencer.lock().await.get(&row.session_id).cloned();
        if let Some(tx) = tx {
            // These result workers are outside the ring and hold no bridge lock, so
            // it can wait for queue space. A Summon queues behind live work,
            // gates, Pause and declared halts; a UserMessage would release them.
            if tx.send(crate::core::sequencer::SequencerCommand::Summon { participant_id: reader.id }).await.is_err() {
                tracing::warn!(choice_id = %row.choice_id, "scheduled result persisted but its ring closed before the wake");
            }
        }
    }

    /// At boot (0100): the runs the previous process was cut off in — claimed,
    /// no result, no refusal — are REPORTED, never re-run: whether the command
    /// did its work is unknown, and running it again is the one thing that
    /// must not happen. Each gets a refusal (`gate_status` says it), and its
    /// session, if still open, a `⛔` row. Returns how many were found.
    pub async fn report_interrupted_gate_runs(&self) -> usize {
        let Some(storage) = self.storage.lock().await.clone() else { return 0 };
        let rows = match storage.interrupted_gate_runs().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "the interrupted gate runs could not be read");
                return 0;
            }
        };
        for row in &rows {
            let started = row.run_started_at.as_deref().map(super::action_gate::window_time).unwrap_or_default();
            let short = format!(
                "its run started at {started} UTC and bot-hq stopped before it finished; whether the command \
                 did its work is unknown and it was NOT run again"
            );
            if let Err(e) = storage.set_tray_run_interrupted(&row.choice_id, &short).await {
                tracing::warn!(?e, choice_id = %row.choice_id, "could not record the interrupted run");
                continue;
            }
            let open = storage
                .get_session(&row.session_id)
                .await
                .ok()
                .flatten()
                .is_some_and(|s| s.closed_at.is_none());
            if open {
                let id8: String = row.choice_id.chars().take(8).collect();
                let _ = crate::core::post_system_notice(
                    &storage,
                    Some(self),
                    &row.session_id,
                    MessageKind::SystemNotice,
                    format!(
                        "{GATE_STOPPED} {id8}'s approved command started at {started} UTC and bot-hq stopped before it \
                         finished. It was NOT run again — check the target yourself before re-issuing: `{}`",
                        crate::policy::secret_scan::redact(row.command_text.as_deref().unwrap_or(""))
                    ),
                    None,
                )
                .await;
            }
            tracing::warn!(choice_id = %row.choice_id, session = %row.session_id, "an approved gate's run was interrupted by a previous process; reported, not re-run");
        }
        rows.len()
    }

    /// The scheduler loop (feedback #66a): every [`SCHEDULED_GATE_TICK`] run
    /// what is due. Holds a `Weak`, so it ends with the bridge. Started once by
    /// `main.rs` after storage is wired; a restart needs no re-arm — the due
    /// rows are read from the table.
    pub fn spawn_scheduled_gate_runner(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(SCHEDULED_GATE_TICK).await;
                let Some(bridge) = weak.upgrade() else { break };
                bridge.scheduler_tick().await;
            }
        });
    }

    /// One pass of the scheduler. It waits for no command: what runs one is
    /// started in a task of its own (feedback #252), the scheduled gates by
    /// working folder, the reviewed automatic publications and the condition
    /// watches each unless their last pass still runs.
    pub(super) async fn scheduler_tick(self: &Arc<Self>) {
        self.start_due_gate_lines().await;
        self.spawn_one_pass(|b| &b.publications_running, |b| Box::pin(async move { b.run_reviewed_auto_publications().await; }));
        self.spawn_one_pass(|b| &b.reviews_running, |b| Box::pin(async move {
            b.show_idle_reviews_again().await;
            b.tell_cards_of_broken_pins().await;
        }));
        // Plan 5c-2: a watch wake deferred for busyness, a gate or the
        // rate limit fires here once nothing else prompts it.
        self.retry_all_watches().await;
        self.spawn_condition_pass();
    }

    /// Run `pass` in a task of its own, unless the last one still runs.
    pub(super) fn spawn_one_pass(
        self: &Arc<Self>,
        running: fn(&Self) -> &std::sync::atomic::AtomicBool,
        pass: fn(Arc<Self>) -> futures::future::BoxFuture<'static, ()>,
    ) {
        use std::sync::atomic::{AtomicBool, Ordering};
        if running(self).swap(true, Ordering::AcqRel) {
            return;
        }
        struct Done(Arc<SignalingBridge>, fn(&SignalingBridge) -> &AtomicBool);
        impl Drop for Done {
            fn drop(&mut self) {
                (self.1)(&self.0).store(false, Ordering::Release);
            }
        }
        let done = Done(Arc::clone(self), running);
        tokio::spawn(async move { pass(Arc::clone(&done.0)).await });
    }

    /// The session's scheduled gates (feedback #66a): approved, windowed,
    /// waiting for their window — `is_scheduled` over the answered gates.
    pub async fn scheduled_gates_for_session(&self, session_id: &str) -> Vec<crate::storage::SessionTrayEntry> {
        let Some(storage) = self.storage.lock().await.clone() else { return Vec::new() };
        storage
            .answered_gates_for_session(session_id)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(is_scheduled)
            .collect()
    }

    /// Every session's scheduled gates, the one that runs first first. `"9999"`
    /// is after any time stamp a window can hold.
    pub async fn scheduled_gates(&self) -> Result<Vec<crate::storage::SessionTrayEntry>> {
        let storage = self.storage_handle().await.ok_or_else(|| anyhow::anyhow!("storage not configured"))?;
        Ok(storage.due_scheduled_gates("9999").await?.into_iter().filter(is_scheduled).collect())
    }

    /// A close cancels the session's scheduled gates (EYES 2f046a6f): an
    /// approved command waiting for its window would otherwise run unattended
    /// after the session — with no participant left to read its output. Each
    /// gets a refusal and a `⛔` row; the close recap names them first, so the
    /// user approves the close knowing what it stops. Returns how many.
    pub async fn cancel_scheduled_at_close(&self, session_id: &str) -> usize {
        let scheduled = self.scheduled_gates_for_session(session_id).await;
        let Some(storage) = self.storage.lock().await.clone() else { return 0 };
        let mut cancelled = 0usize;
        for row in &scheduled {
            let due = row.run_not_before.as_deref().map(super::action_gate::window_time).unwrap_or_default();
            if let Err(e) = storage
                .set_tray_run_refusal(&row.choice_id, &format!("the session closed before the scheduled run (it was due at {due} UTC)"))
                .await
            {
                tracing::warn!(?e, choice_id = %row.choice_id, "could not cancel a scheduled gate at close");
                continue;
            }
            let id8: String = row.choice_id.chars().take(8).collect();
            let _ = crate::core::post_system_notice(
                &storage,
                Some(self),
                session_id,
                MessageKind::SystemNotice,
                format!(
                    "{GATE_CANCELLED} {id8} cancelled at close — it was due at {due} UTC and will not run: `{}`",
                    crate::policy::secret_scan::redact(row.command_text.as_deref().unwrap_or(""))
                ),
                None,
            )
            .await;
            cancelled += 1;
        }
        cancelled
    }

    /// The user's Cancel on a scheduled gate (feedback #66a): an approved,
    /// windowed command that has not run yet is marked refused — the scheduler
    /// skips it — with a channel row saying so. Errs when the gate is not
    /// scheduled (already ran, refused, cancelled, or never windowed).
    pub async fn cancel_scheduled_gate(&self, choice_id: &str) -> Result<String> {
        let storage = self
            .storage
            .lock()
            .await
            .clone()
            .ok_or_else(|| anyhow::anyhow!("storage not configured"))?;
        let row = storage
            .get_tray_entry(choice_id)
            .await?
            .ok_or_else(|| anyhow::anyhow!("no gate {choice_id}"))?;
        if !is_scheduled(&row) {
            anyhow::bail!("gate {choice_id} is not scheduled (it ran, was refused, or has no run window)");
        }
        let command = row.command_text.clone().unwrap_or_default();
        let now = crate::storage::now_utc();
        let short = format!("cancelled by the user at {} before the scheduled run", super::action_gate::window_time(&now));
        let halted_by = storage.set_tray_run_refusal(choice_id, &short).await?;
        if let Some(log) = self.violations.as_ref() {
            let _ = log
                .record(
                    row.session_id.clone(),
                    row.agent.clone(),
                    crate::policy::ViolationKind::ToolBlocklist,
                    command.clone(),
                    crate::policy::ViolationOutcome::Denied,
                    Some("approved, then cancelled by the user before the scheduled run".into()),
                )
                .await;
        }
        let id8: String = choice_id.chars().take(8).collect();
        let _ = crate::core::post_system_notice(
            &storage,
            Some(self),
            &row.session_id,
            MessageKind::SystemNotice,
            format!(
                "{GATE_CANCELLED} {id8} was cancelled by the user before it ran (it was due at {} UTC); it \
                 will not run: `{}`",
                row.run_not_before.as_deref().map(super::action_gate::window_time).unwrap_or_default(),
                crate::policy::secret_scan::redact(&command)
            ),
            None,
        )
        .await;
        let _ = self.event_tx.send(SignalingEvent::ChoiceResolved {
            choice_id: choice_id.to_string(),
            picked: short,
            end: ChoiceEnd::Cancelled { halted_by },
        });
        Ok(format!("scheduled gate {id8} cancelled; it will not run"))
    }

    /// Refuse an APPROVED gate at run time: the refusal in its result row,
    /// the audit record, the durable state `gate_status` reads (EYES 16629ec7:
    /// the row still reads Approve, so without it `gate_status` would say
    /// "executed"), and a system row in the chat.
    #[allow(clippy::too_many_arguments)]
    async fn refuse_approved_run(
        &self,
        session_id: &str,
        choice_id: &str,
        command: &str,
        row: Option<&crate::storage::SessionTrayEntry>,
        body: &mut String,
        refusal: &str,
        short: &str,
        audit: &str,
    ) {
        body.push_str(refusal);
        let automatic = row.is_some_and(|r| !r.approval_required);
        let not_run = if automatic { PUBLISH_NOT_RUN } else { GATE_NOT_RUN };
        if let Some(log) = self.violations.as_ref() {
            let _ = log
                .record(
                    session_id.to_string(),
                    row.map(|r| r.agent.clone()).unwrap_or_default(),
                    crate::policy::ViolationKind::ToolBlocklist,
                    command.to_string(),
                    crate::policy::ViolationOutcome::Denied,
                    Some(if automatic { format!("auto_allow after review: {audit}") } else { audit.into() }),
                )
                .await;
        }
        if let Some(storage) = self.storage.lock().await.clone() {
            if let Err(e) = storage.set_tray_run_refusal(choice_id, short).await {
                tracing::warn!(?e, choice_id, "could not record the run refusal");
            }
            let (notice, envelope) = super::action_gate::with_command(command, |shown| {
                format!("{not_run} {choice_id} did not run — {refusal}: {shown}")
            });
            let _ = crate::core::post_system_notice(
                &storage,
                Some(self),
                session_id,
                crate::storage::MessageKind::SystemNotice,
                notice,
                envelope,
            )
            .await;
        }
    }

    /// If `choice_id` is a PENDING gated command (action_gate / ToolBlocklist)
    /// old enough that the repo context it was asked against has likely moved
    /// on, return its `(command, asked_at)` — i.e. it is STALE and approving it
    /// deserves a confirm step. Returns None for fresh gates, non-command
    /// items, or already-resolved / unknown ids.
    ///
    /// Staleness is AGE-based, not receiver-based: since action_gate parks and
    /// returns immediately, the requesting agent is NEVER live-waiting on a
    /// oneshot — the old `tx.is_closed()` key would have marked every pending
    /// gate stale and forced a confirm on every approve. Execute-on-approve is
    /// now the designed path; the confirm is reserved for prompts that sat
    /// unanswered long enough for the tree to change underneath them.
    async fn stale_gated_command(&self, choice_id: &str) -> Option<(String, Option<String>)> {
        let storage = self.storage.lock().await.clone()?;
        let row = storage.get_tray_entry(choice_id).await.ok()??;
        if row.status != "pending" {
            return None;
        }
        let command = row.command_text?;
        if gate_age_secs(&row.asked_at).is_some_and(|age| age <= STALE_GATE_MAX_AGE_SECS) {
            return None; // fresh — approve executes without a confirm step
        }
        // Older than the window, or unparseable timestamp (treat unknown age as
        // stale: the confirm step is cheap, executing blind is not).
        Some((command, Some(row.asked_at)))
    }

    // (live_waiting_gates removed: with action_gate parking immediately, no
    // gate ever has a live-waiting receiver — staleness is age-based now, via
    // `gate_age_secs` / `STALE_GATE_MAX_AGE_SECS`.)


    /// Shared tail of `mark_awaiting_user` + `request_phase_advance`: write
    /// the session's HALT SLOT (rc3 D35 — one slot on the session row; no
    /// tray row of any kind, `kind=halt` is legacy DATA nothing writes), flag
    /// the session awaiting, then emit `AwaitingUser` so the UI shows the
    /// halt; the ring latches on `HaltDeclared` until the user acts.
    /// `halt_ring` is false when the RING ITSELF is the declarer: it has already
    /// stopped where it stands, and telling it again is the phantom-participant
    /// round-trip — `participant_by_slug("system")` finds nobody, warns, and
    /// hands the ring a second `halt()` (epoch + 1) for a stop it just made.
    async fn emit_halt_row(
        &self,
        session_id: String,
        agent: String,
        text: String,
        halt_ring: bool,
        wake_at: Option<String>,
    ) -> Option<String> {
        match self.emit_linked_halt(session_id,agent,text,halt_ring,wake_at,None,None).await {
            Ok(id) => id,
            Err(e) => {
                tracing::warn!(?e,"could not declare halt");
                None
            }
        }
    }

    async fn emit_linked_halt(
        &self,
        session_id: String,
        agent: String,
        text: String,
        halt_ring: bool,
        wake_at: Option<String>,
        link: Option<Box<dyn FnOnce(&str) -> Result<()> + Send + '_>>,
        hold: Option<(i64, i64)>,
    ) -> Result<Option<String>> {
        // F10: a halt reason is agent (or host) text — a recap often quotes a
        // command — so it is redacted once, here, and the stored slot and the
        // banner event carry the same string. Every halt path ends here:
        // `mark_awaiting_user`, `halt`, the temporary halt, the ring's own halt
        // and `request_phase_advance`.
        let text = crate::policy::secret_scan::redact_string(text);
        // **A halt is SESSION state, not a tray row (rc3 D35).** The user:
        // "halt should be complete different, and not even remotely close to
        // parkable items in tray. It is now a session channel feature." One
        // slot on the session row — a later declaration replaces the earlier,
        // so "there can never be 2 halts" is schema now, not a display rule.
        //
        // **The WRITE comes first, and its failure is now said out loud.** The
        // flip and the emit used to run ahead of it and ignore its result, so a
        // failed write produced a session that showed a halt banner, stopped its
        // ring, and had no halt anywhere in storage: the banner vanished at the
        // next restart while the reason it existed for did not. The stop still
        // happens either way — an agent that asked to stop must stop, and a
        // session that keeps dealing turns under a failed write is the worse of
        // the two — but a halt nobody can recover is not allowed to look
        // identical to one that persisted.
        //
        // **A restart-linked halt is LINKED before it is published** (#190).
        // Its id is minted here and handed to `link` (the restart's wake debt
        // records it) before the slot shows it, so no reader — a watch's
        // admission above all — ever sees the slot without its link. A link
        // that fails declares nothing.
        //
        // **A halt held for a watch (`hold`: its watch id and the caller's
        // participant id, B3.2) is written with its hold in ONE statement**,
        // which also checks that the watch can still wake the caller; a hold
        // refused declares nothing and the refusal is the caller's error.
        //
        // **A halt admitted before a Pause takes no effect after it** (#216
        // A3, EYES 6baf14e7): checked before the link (its first effect) and
        // again by the slot's write under the database writer; a refusal is
        // terminal — no awaiting flip, no ring stop, no banner, no fallback
        // row — so a delayed halt cannot stop a session the user resumed.
        anyhow::ensure!(crate::storage::commit_fence_holds(), crate::storage::COMMIT_FENCE_REFUSAL);
        let minted = uuid::Uuid::new_v4().to_string();
        let linked = link.is_some() || hold.is_some();
        if let Some(link) = link {
            link(&minted)?;
        }
        let mut halt_id = None;
        let recorded = {
            let storage = self.storage.lock().await.clone();
            match storage {
                Some(storage) => match match wake_at.as_deref() {
                    _ if hold.is_some() => {
                        let (watch, participant) = hold.unwrap_or_default();
                        storage
                            .declare_held_session_halt(&session_id, &agent, &text, wake_at.as_deref(), &minted, watch, participant)
                            .await
                    }
                    // A TEMPORARY halt (round 12) carries its wake instant in
                    // the same slot; the banner counts down to it.
                    Some(wake) => {
                        storage
                            .declare_temporary_session_halt_as(&session_id, &agent, &text, wake, &minted)
                            .await
                    }
                    None => storage.declare_session_halt_as(&session_id, &agent, &text, &minted).await,
                } {
                    Ok(Some(id)) => {
                        halt_id = Some(id);
                        true
                    }
                    // `Ok(false)` is the REFUSAL: the session is closed (or
                    // gone) and the declare matched no row (round 13,
                    // 828147ad). Nothing may follow — no awaiting flip, no
                    // ring `HaltDeclared`, no banner event, no fallback row —
                    // or the DB ghost the predicate closed becomes a runtime
                    // ghost: a session stopped and bannered with no halt in
                    // storage. The one caller racing a close (a pump's
                    // died-mid-turn declare, an agent halting into a
                    // concurrent close) simply loses, which is the point.
                    Ok(None) => {
                        tracing::debug!(
                            session_id,
                            "halt declare refused: the session is closed"
                        );
                        if hold.is_some() { anyhow::bail!("the session is closed; nothing was declared"); }
                        if linked { anyhow::bail!("restart recipient session is closed"); }
                        return Ok(None);
                    }
                    // Fenced out (above): nothing follows.
                    Err(e) if crate::storage::is_fenced_out(&e) => return Err(e),
                    // A linked halt that could not be written is an ERROR to
                    // its caller, which restores the link it replaced: the
                    // restart halt it would have replaced still stands.
                    // A refused or failed hold says why, as it is.
                    Err(e) if hold.is_some() => return Err(e),
                    Err(e) if linked => return Err(e.context("restart halt could not be recorded")),
                    Err(e) => {
                        tracing::warn!(?e, session_id, "declare_session_halt failed");
                        false
                    }
                },
                // No storage at all is the test/bootstrap shape, not a failure
                // to report to a user who has no session to read it in.
                None if linked => anyhow::bail!("{} halt could not be recorded", if hold.is_some() { "the held" } else { "restart" }),
                None => true,
            }
        };
        self.forget_released_halt(&session_id);
        if !recorded {
            // No row says this halt stands, so its flag says it alone
            // ([`Self::clear_awaiting_unless_raised`]).
            let _flags = self.session_awaiting.lock().await;
            self.awaiting_marks.lock().unwrap_or_else(|p| p.into_inner()).entry(session_id.clone()).or_default().unrecorded_halt = true;
        }
        self.set_session_awaiting(&session_id, &agent, halt_ring).await;
        if !recorded {
            // Best-effort, and on the same storage that just failed — but the
            // failure modes are not identical (a constraint on one statement, a
            // lock held by one writer), so it is worth the attempt. If this
            // fails too the warning above is the whole record.
            let storage = self.storage.lock().await.clone();
            if let Some(storage) = storage {
                crate::core::post_system_notice(
                    &storage,
                    Some(self),
                    session_id.as_str(),
                    crate::storage::MessageKind::SystemNotice,
                    format!("{SYSTEM_WARNING} this halt could not be recorded — the session has \
                     stopped and the banner is live, but it will not survive a \
                     restart. Re-declare it if the app is relaunched.]"),
                    None,
                )
                .await;
            }
        }
        let _ = self.event_tx.send(SignalingEvent::AwaitingUser {
            session_id,
            agent,
            reason: text,
            halt_id: halt_id.clone(),
        });
        Ok(halt_id)
    }

    pub(crate) async fn halt_for_restart(self:&Arc<Self>, session:&str, agent:&str, reason:String,
        id:&str, after:Option<std::time::Duration>) -> Result<Option<String>> {
        #[cfg(not(unix))]
        {let _=(session,agent,reason,id,after);anyhow::bail!("restart-linked halts are unavailable on this platform");}
        #[cfg(unix)]
        {
            use anyhow::Context as _;
            let local=self.data_dir().context("no restart data home")?.join(".local");
            let record=crate::restart::record::Record::open(&local,id)?;
            let request=record.request()?;
            let to=std::iter::once(&request.requested_by).chain(request.also_wake.iter())
                .find(|to|to.session==session && to.slug==agent).context("this participant is not a recipient of the restart")?;
            // The debt's lock is held for the whole step (link, publish, and
            // a rollback): a watch probing it meanwhile defers (#190).
            let mut receipt=crate::restart::wake::LockedDebt::get(&record,to).await?;
            anyhow::ensure!(crate::restart::status::outcome(&record.milestones()?).is_none(),"restart already finished; read restart_status");
            let wake=after.map(|d|(chrono::Utc::now()+chrono::Duration::from_std(d).unwrap_or_default()).to_rfc3339_opts(chrono::SecondsFormat::Millis,true));
            let prior=if after.is_none(){self.pending_halt_prompt(session,agent).await}else{None};
            // The link this declaration replaces — a restart halt that may
            // still stand. If the new halt is not published, the debt goes
            // back to naming it, so it stays linked: watches keep deferring
            // and the restart's own wake still releases it.
            let previous=receipt.debt.associated_halt.clone();
            let published=self.emit_linked_halt(session.into(),agent.into(),reason,true,wake.clone(),Some(Box::new(|stamp|{
                receipt.debt.associated_halt=Some(stamp.to_owned());receipt.save()
            })),None).await;
            let halt_id=match published {
                Ok(id)=>id,
                Err(e)=>{
                    if receipt.debt.associated_halt!=previous {
                        receipt.debt.associated_halt=previous;
                        if let Err(restore)=receipt.save() {
                            tracing::warn!(error=%restore,session,"the restart link could not be restored after a failed halt");
                        }
                    }
                    return Err(e);
                }
            };
            if let Some(at)=wake { self.arm_temporary_halt(session.into(),agent.into(),at,halt_id); }
            Ok(prior)
        }
    }

    /// `hold_for` (Stage B item 3, B3.2): a halt that only the named watch of
    /// the caller releases — its wake — beside its countdown and the user. The
    /// watch must be the caller's and wake; the hold is written with the halt
    /// in one statement (`Storage::declare_held_session_halt`), and admission
    /// in `control_watches` defers every other watch's wake while it stands.
    pub(crate) async fn halt_for_watch(self: &Arc<Self>, session: &str, agent: &str, reason: String, request_id: &str, after: Option<std::time::Duration>) -> Result<Option<String>> {
        use anyhow::Context as _;
        let storage = self.storage_handle().await.context("storage is unavailable")?;
        let participant = storage
            .participant_by_slug(session, agent)
            .await?
            .context("hold_for: you are not a participant of this session; nothing was declared")?;
        let Some(watch) = storage.control_watch(participant.id, request_id).await? else {
            let ids: Vec<String> = storage.control_watches_for(participant.id).await?.into_iter().map(|w| w.request_id).collect();
            anyhow::bail!(
                "hold_for: no watch of yours is named {request_id}; nothing was declared. Your watches: {}",
                if ids.is_empty() { "none".to_string() } else { ids.join(", ") }
            );
        };
        anyhow::ensure!(watch.wake, "hold_for: watch {request_id} has wake false and never wakes you; nothing was declared");
        let wake = after.map(|d| (chrono::Utc::now() + chrono::Duration::from_std(d).unwrap_or_default()).to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        let prior = if after.is_none() { self.pending_halt_prompt(session, agent).await } else { None };
        let halt_id = self.emit_linked_halt(session.into(), agent.into(), reason, true, wake.clone(), None, Some((watch.id, participant.id))).await?;
        if let Some(at) = wake {
            self.arm_temporary_halt(session.into(), agent.into(), at, halt_id);
        }
        Ok(prior)
    }

    /// Called by the MCP `tools/call` handler for `mark_awaiting_user` and
    /// `halt`. This is async (was previously sync) because we need to set the
    /// halt flag before the agent's next chunk can volley.
    ///
    /// Returns the prompt of an unanswered halt this agent already had parked,
    /// when there is one — the caller turns it into a warning on the ack. A
    /// halt blocks the session exactly as hard as a question, but carries none
    /// of the question discipline, so the post-batch study found agents
    /// satisfying "don't ask delegable questions" by yielding instead: 6.04h of
    /// one session's 8.15h blocked time was halts, including three in a row
    /// restating one unchanged state. Checked BEFORE the new row is persisted,
    /// or it would find itself.
    pub async fn mark_awaiting_user(
        &self,
        session_id: String,
        agent: String,
        reason: String,
    ) -> Option<String> {
        let prior = self.pending_halt_prompt(&session_id, &agent).await;
        self.emit_halt_row(session_id, agent, reason, true, None).await;
        prior
    }

    /// **A TEMPORARY HALT** (round 12, the user's Q2: "add a temporary halt …
    /// TEMPORARY HALT 00:03:57"): the same slot, banner and ring stop as
    /// [`Self::mark_awaiting_user`], plus a wake instant `wake_after` from now.
    /// The banner counts down to it; when it passes, [`Self::fire_temporary_halt`]
    /// clears the halt, posts a row saying so and SUMMONS the declarer for a turn
    /// (the D17 release with a mention) — so an agent waiting on CI, a deploy or
    /// a cron declares the wait, the UI shows the countdown, and the session
    /// wakes itself. A user message before the instant cancels it (the release
    /// clears the slot); a paused session or one with a gate open does not
    /// wake. Timers are in-memory; [`Self::rearm_temporary_halts`] re-arms them
    /// at boot.
    ///
    /// Returns no prior halt (feedback #144): declaring an external wait over
    /// a standing halt is the documented pattern — "re-declare if the wait
    /// continues"; a background task that re-invokes the declarer "may
    /// re-declare a fresher halt" — not a restatement of an unchanged state.
    pub async fn mark_temporary_halt(
        self: &Arc<Self>,
        session_id: String,
        agent: String,
        reason: String,
        wake_after: std::time::Duration,
    ) -> Option<String> {
        let wake_at = chrono::Utc::now() + chrono::Duration::from_std(wake_after).unwrap_or_default();
        self.declare_temporary_halt_at(session_id, agent, reason, wake_at).await;
        None
    }

    /// The temporary halt at an INSTANT (the agent's tool passes a duration;
    /// the pump's provider-limit resume passes the reset, #198): declare it and
    /// arm its timer under the id the declaration minted. Returns that id.
    pub(crate) async fn declare_temporary_halt_at(
        self: &Arc<Self>,
        session_id: String,
        agent: String,
        reason: String,
        wake_at: chrono::DateTime<chrono::Utc>,
    ) -> Option<String> {
        let wake_at = wake_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let halt_id = self
            .emit_halt_row(session_id.clone(), agent.clone(), reason, true, Some(wake_at.clone()))
            .await;
        // A halt fenced out by a Pause (#216 A3) was not declared: no timer.
        if !crate::storage::commit_fence_holds() {
            return None;
        }
        self.arm_temporary_halt(session_id, agent, wake_at, halt_id.clone());
        halt_id
    }

    /// Spawn the timer for a temporary halt: wait until `wake_at` (or fire now
    /// if it is past), then [`Self::fire_temporary_halt`]. Keyed by the halt's
    /// id AND its instant (#198): a later declaration — even one with the same
    /// instant, two participants limited in one provider window — has another
    /// id, so a replaced halt simply lets its old timer expire into nothing;
    /// `halt_id` is `None` only for a halt an older build wrote.
    ///
    /// The wait is in chunks of at most [`HALT_WAIT_CHUNK`], each recomputed
    /// from the WALL clock (EYES S8/P13, s-079dec53): one `tokio::time::sleep`
    /// for the whole delay runs on the monotonic clock, which stands still
    /// while a Mac sleeps, so a 30-minute halt declared before the lid closed
    /// woke 30 minutes after it reopened. Re-reading `Utc::now()` each chunk
    /// bounds that drift to one chunk, and re-reading the slot each chunk lets
    /// a replaced halt's timer end early instead of idling to its instant.
    fn arm_temporary_halt(self: &Arc<Self>, session_id: String, agent: String, wake_at: String, halt_id: Option<String>) {
        let bridge = Arc::clone(self);
        let Some(handle) = tokio::runtime::Handle::try_current().ok() else {
            tracing::warn!(session_id, "temporary halt armed outside a runtime; it will not wake");
            return;
        };
        handle.spawn(async move {
            // An instant that does not parse fires now, as the single sleep's
            // zero default did.
            let wake = chrono::DateTime::parse_from_rfc3339(&wake_at)
                .ok()
                .map(|t| t.with_timezone(&chrono::Utc))
                .unwrap_or_else(chrono::Utc::now);
            if bridge
                .wait_until_halt_instant(&session_id, &wake_at, halt_id.as_deref(), wake, HALT_WAIT_CHUNK, &chrono::Utc::now)
                .await
            {
                bridge.fire_temporary_halt(&session_id, &agent, &wake_at, halt_id.as_deref()).await;
            }
        });
    }

    /// The temporary halt's wait: chunks of at most `chunk` ([`HALT_WAIT_CHUNK`]
    /// in production; milliseconds in a test, so the test runs on real time
    /// — paused tokio time jumped the pool's acquire timeout while SQLite was
    /// still answering, EYES 128a11a9), each recomputed from `now` (the wall
    /// clock in production; a test's clock), until the instant has passed —
    /// `true`, fire — or the slot no longer holds this halt — `false`, a
    /// replaced or released halt ends its timer early. A read of the slot that
    /// FAILS keeps waiting (EYES 2f2a9d30): the slot is read once a minute, up
    /// to thousands of times for a long halt, and one passing database error
    /// must not leave the session halted for good. Returns the count of slot
    /// reads that SUCCEEDED beside the verdict, so a test can tell "waited
    /// through errors" from "waited with the slot in view".
    async fn wait_until_halt_instant(
        &self,
        session_id: &str,
        wake_at: &str,
        halt_id: Option<&str>,
        wake: chrono::DateTime<chrono::Utc>,
        chunk: std::time::Duration,
        now: &(dyn Fn() -> chrono::DateTime<chrono::Utc> + Sync),
    ) -> bool {
        self.wait_until_halt_instant_counting(session_id, wake_at, halt_id, wake, chunk, now).await.0
    }

    /// [`Self::wait_until_halt_instant`] with the number of successful slot reads.
    async fn wait_until_halt_instant_counting(
        &self,
        session_id: &str,
        wake_at: &str,
        halt_id: Option<&str>,
        wake: chrono::DateTime<chrono::Utc>,
        chunk: std::time::Duration,
        now: &(dyn Fn() -> chrono::DateTime<chrono::Utc> + Sync),
    ) -> (bool, usize) {
        let mut reads_ok = 0usize;
        while let Some(chunk) = halt_wait_chunk(now(), wake, chunk) {
            tokio::time::sleep(chunk).await;
            let storage = self.storage.lock().await.clone();
            if let Some(storage) = storage {
                match storage.session_halt_snapshot(session_id).await {
                    Ok(Some(current)) if temporary_halt_is(&current, wake_at, halt_id) => reads_ok += 1,
                    Ok(_) => {
                        tracing::debug!(session_id, wake_at, "temporary halt replaced or released mid-wait; its timer ends");
                        return (false, reads_ok + 1);
                    }
                    Err(e) => {
                        tracing::warn!(session_id, wake_at, error = %e, "reading the halt slot mid-wait failed; the timer keeps waiting");
                    }
                }
            }
        }
        (true, reads_ok)
    }

    /// Begin a halt handoff for this session: from just before the ring
    /// clears a halt to just after it deals the turn that halt was waiting
    /// for (a temporary halt's wake, a restart's wake). Watch admission defers
    /// while any handoff of the session stands, so a watch never sees the
    /// empty slot of a halt whose own wake has not been dealt yet and writes
    /// its notice ahead of that turn (#190, #198). The token is the owner's:
    /// only [`Self::end_halt_handoff`] with it removes it.
    pub(crate) fn begin_halt_handoff(&self, session_id: &str) -> u64 {
        let token = HALT_HANDOFF_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.halt_handoffs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(session_id.to_string())
            .or_default()
            .push((token, std::time::Instant::now()));
        token
    }

    /// A held halt's release (B3.2): the handoff the holder's wake began
    /// before its clear, left for the ring that takes its `HostWake`.
    pub(crate) fn park_watch_handoff(&self, session_id: &str, watch_id: i64, pending: i64, token: u64) {
        let replaced = self.watch_handoffs.lock().unwrap_or_else(|p| p.into_inner()).insert((session_id.to_string(), watch_id, pending), token);
        if let Some(old) = replaced {
            self.end_halt_handoff(session_id, old);
        }
    }

    /// The ring's side of [`Self::park_watch_handoff`]: the handoff of this
    /// wake, now the ring's to end after its deal (or at once if it deals
    /// nothing).
    pub(crate) fn take_watch_handoff(&self, session_id: &str, watch_id: i64, pending: i64) -> Option<u64> {
        self.watch_handoffs.lock().unwrap_or_else(|p| p.into_inner()).remove(&(session_id.to_string(), watch_id, pending))
    }

    pub(crate) fn remember_released_halt(&self, session_id: &str, woken: i64, halt: crate::storage::HaltSnapshot) {
        self.released_halts.lock().unwrap_or_else(|p| p.into_inner())
            .insert(session_id.into(), ReleasedHalt { woken, halt, first_ending: None });
    }

    pub(crate) fn forget_released_halt(&self, session_id: &str) {
        self.released_halts.lock().unwrap_or_else(|p| p.into_inner()).remove(session_id);
    }

    /// A status line and closing text together can override a pass. Keep
    /// the timer through that first turn. Only the woken participant's
    /// own turns can replace the halt.
    pub(crate) fn watch_turn_ended(&self, session_id: &str, by: i64, ending: crate::core::sequencer::TurnEnding) {
        use crate::core::sequencer::TurnEnding::{Passed, Spoke};
        let mut released = self.released_halts.lock().unwrap_or_else(|p| p.into_inner());
        let Some(saved) = released.get_mut(session_id).filter(|saved| saved.woken == by) else { return };
        let first = saved.first_ending.is_none();
        saved.first_ending.get_or_insert(ending);
        if ending != Passed && !(first && ending == Spoke && saved.halt.wake_at.is_some()) {
            released.remove(session_id);
        }
    }

    /// The ring's yield after a watch's wake that everyone only passed on: put
    /// back the halt that wake released, with its text, its declarer and, while
    /// it is still ahead, its wake time. A `hold_for` is not put back: the watch
    /// it named is the one that woke, or no longer wakes. The declarer, whose halt
    /// the ring then latches on; `None` when there is none, or it could not be
    /// recorded, and the ring says its own halt.
    pub(crate) async fn restore_released_halt(self: &Arc<Self>, session_id: &str) -> Option<String> {
        let ReleasedHalt { halt, first_ending, .. } = self.released_halts.lock().unwrap_or_else(|p| p.into_inner()).remove(session_id)?;
        let ahead = |at: &String| chrono::DateTime::parse_from_rfc3339(at).is_ok_and(|at| at > chrono::Utc::now());
        let wake_at = halt.wake_at.filter(ahead);
        if first_ending == Some(crate::core::sequencer::TurnEnding::Spoke) && wake_at.is_none() {
            return None;
        }
        let id = self.emit_halt_row(session_id.to_string(), halt.by.clone(), halt.reason, false, wake_at.clone()).await?;
        if let Some(storage) = self.storage_handle().await {
            let text = match &wake_at {
                Some(at) => format!("[System: After the watch's wake, the halt it released stands again. The session wakes at {at}.]"),
                None => "[System: nobody had anything to add after the watch's wake; the halt it released stands again.]".to_string(),
            };
            crate::core::post_system_notice(&storage, Some(self), session_id, crate::storage::MessageKind::SystemNotice, text, None).await;
        }
        if let Some(at) = wake_at {
            self.arm_temporary_halt(session_id.to_string(), halt.by.clone(), at, Some(id));
        }
        Some(halt.by)
    }

    /// End the handoff `token` began; another owner's handoff stands.
    pub(crate) fn end_halt_handoff(&self, session_id: &str, token: u64) {
        let mut handoffs = self.halt_handoffs.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(owned) = handoffs.get_mut(session_id) {
            owned.retain(|(t, _)| *t != token);
            if owned.is_empty() {
                handoffs.remove(session_id);
            }
        }
    }

    /// Whether a handoff of this session stands (one older than
    /// [`HALT_HANDOFF_HOLD`] is dropped: its ring stopped before ending it).
    pub(crate) fn halt_handoff_in_flight(&self, session_id: &str) -> bool {
        let mut handoffs = self.halt_handoffs.lock().unwrap_or_else(|p| p.into_inner());
        let Some(owned) = handoffs.get_mut(session_id) else { return false };
        owned.retain(|(_, began)| began.elapsed() < HALT_HANDOFF_HOLD);
        if owned.is_empty() {
            handoffs.remove(session_id);
            return false;
        }
        true
    }

    /// The ring's half of a temporary halt's wake, run inside the ring once
    /// it has found it can deal now: begin the handoff, clear the slot only if
    /// it still holds THIS halt (by id; a halt an older build wrote, with no
    /// id, only by its exact legacy row), post the row saying so and drop the
    /// awaiting flag. Returns the handoff token, which the ring ends after its
    /// deal, and the declarer to summon.
    pub(crate) async fn release_temporary_halt(
        &self,
        session_id: &str,
        agent: &str,
        wake_at: &str,
        halt_id: Option<&str>,
    ) -> std::result::Result<(u64, Vec<i64>), HaltWakeOutcome> {
        let Some(storage) = self.storage.lock().await.clone() else {
            return Err(HaltWakeOutcome::Skipped("no storage"));
        };
        let declared = match storage.session_halt_snapshot(session_id).await {
            Ok(Some(current)) if temporary_halt_is(&current, wake_at, halt_id) => current,
            Ok(_) => return Err(HaltWakeOutcome::NotCurrent),
            Err(_) => return Err(HaltWakeOutcome::Deferred("halt read failed")),
        };
        // The handoff begins BEFORE the slot is cleared, so a watch never sees
        // the empty slot outside it.
        let token = self.begin_halt_handoff(session_id);
        let cleared = match declared.halt_id.as_deref() {
            Some(id) => storage.clear_session_halt_if_id(session_id, id).await,
            None => storage.clear_session_halt_if_legacy(session_id, &declared.by, &declared.reason, &declared.at).await,
        };
        match cleared {
            Ok(true) => {}
            Ok(false) => {
                self.end_halt_handoff(session_id, token);
                return Err(HaltWakeOutcome::NotCurrent);
            }
            Err(e) => {
                self.end_halt_handoff(session_id, token);
                tracing::warn!(?e, session_id, "clearing a temporary halt at its wake failed; the halt stands");
                return Err(HaltWakeOutcome::Deferred("clear failed"));
            }
        }
        let now = crate::storage::now_utc();
        crate::core::post_system_notice(
            &storage,
            Some(self),
            session_id,
            crate::storage::MessageKind::SystemNotice,
            format!(
                "[System: temporary halt ended — {} (declared {}, {}). {agent} takes the next turn.]",
                declared.reason, declared.at, wake_timing(wake_at, &now)
            ),
            None,
        )
        .await;
        self.clear_session_awaiting(session_id).await;
        let mentions = match storage.participant_by_slug(session_id, agent).await {
            Ok(Some(p)) => vec![p.id],
            _ => Vec::new(),
        };
        tracing::info!(session_id, agent, wake_at, "temporary halt ended; waking the declarer");
        Ok((token, mentions))
    }

    /// The temporary halt's wake. Re-reads the slot first: if it no longer
    /// holds THIS halt (its id and instant — the halt was replaced, even by
    /// one with the same instant, or the user's message cleared it) nothing
    /// happens. A paused session does not wake (the pause is the user's). A
    /// session with an approval gate pending does not wake yet either (EYES
    /// F18 — clearing the slot would leave a stopped session bannerless): it
    /// re-checks every 30 s, up to ten times, then leaves the halt standing
    /// and says so in a row. Otherwise the wake goes to the RING
    /// (`SequencerCommand::HaltWake`), which owns the release: it clears the
    /// slot **by id** only when it can deal at once, under a handoff that
    /// holds watch wakes back until its deal — a system row, the awaiting flag
    /// dropped, and the declarer summoned for the next turn, the rotation
    /// resuming from where it was (rc3 D17). A second timer for the same halt
    /// finds nothing to clear and wakes nobody. A ring that is gone, or that
    /// ends before answering, leaves the halt standing for the ring that comes
    /// up next; a ring that cannot deal yet is asked again shortly.
    pub async fn fire_temporary_halt(&self, session_id: &str, agent: &str, wake_at: &str, halt_id: Option<&str>) {
        let Some(storage) = self.storage.lock().await.clone() else {
            return;
        };
        // No ring registered = the session is not live (closed, or not yet
        // respawned after a relaunch): nothing to deal to, so the halt stands
        // and `register_session_sequencer` re-arms it when the ring comes up.
        if !self.session_sequencer.lock().await.contains_key(session_id) {
            tracing::debug!(session_id, wake_at, "temporary halt expired on a session with no ring; it re-arms when one registers");
            return;
        }
        let mut gate_waits = 0u32;
        loop {
            loop {
                match storage.session_halt_snapshot(session_id).await {
                    Ok(Some(current)) if temporary_halt_is(&current, wake_at, halt_id) => {}
                    _ => {
                        tracing::debug!(session_id, wake_at, "temporary halt no longer current; no wake");
                        return;
                    }
                };
                let paused = self
                    .session_activity
                    .lock()
                    .await
                    .get(session_id)
                    .and_then(|w| w.upgrade())
                    .is_some_and(|t| t.is_paused());
                if paused {
                    tracing::debug!(session_id, "temporary halt expired on a PAUSED session; the pause is the user's — no wake");
                    return;
                }
                // A meeting work hold DEFERS the wake: the halt and its instant
                // stand, and Resume work re-arms it (`set_work_hold`), so a past
                // instant fires then. Never dropped, never dealt under the hold.
                if self.work_held(session_id).await {
                    tracing::debug!(session_id, "temporary halt expired while the work is held for a meeting; it fires at Resume work");
                    return;
                }
                let gates = storage.pending_gate_ids(session_id).await.unwrap_or_default();
                if gates.is_empty() {
                    break;
                }
                gate_waits += 1;
                if gate_waits > 10 {
                    crate::core::post_system_notice(
                        &storage,
                        Some(self),
                        session_id,
                        crate::storage::MessageKind::SystemNotice,
                        format!(
                            "{SYSTEM_WARNING} {agent}'s temporary halt expired, but an approval gate has been \
                             pending for five minutes — the wake was skipped; the halt stands until \
                             the gate is answered.]"
                        ),
                        None,
                    )
                    .await;
                    return;
                }
                tracing::debug!(session_id, gate_waits, "temporary halt expired behind an open gate; re-checking in 30 s");
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            };
            // The ring owns the release: it clears the slot only when it can deal
            // at once, under its own handoff. Until it says so the halt stands —
            // a ring that is gone or never answers leaves it for the next ring,
            // which re-arms it when it registers.
            let Some(ring) = self.session_sequencer.lock().await.get(session_id).cloned() else {
                tracing::debug!(session_id, wake_at, "temporary halt expired on a session with no ring; it re-arms when one registers");
                return;
            };
            let (reply, answer) = tokio::sync::oneshot::channel();
            let wake = crate::core::sequencer::SequencerCommand::HaltWake {
                halt_id: halt_id.map(str::to_owned),
                wake_at: wake_at.to_string(),
                agent: agent.to_string(),
                reply,
            };
            if ring.send(wake).await.is_err() {
                tracing::debug!(session_id, wake_at, "the ring stopped before a temporary halt's wake; the halt stands");
                return;
            }
            match answer.await {
                Ok(HaltWakeOutcome::Released) => return,
                Ok(HaltWakeOutcome::NotCurrent) => {
                    tracing::debug!(session_id, wake_at, "temporary halt replaced or released at its wake; no wake");
                    return;
                }
                Ok(HaltWakeOutcome::Skipped(why)) => {
                    tracing::debug!(session_id, why, "temporary halt's wake skipped; its own release re-arms it");
                    return;
                }
                Ok(HaltWakeOutcome::GatePending) => {
                    gate_waits += 1;
                    if gate_waits > 10 {
                        crate::core::post_system_notice(
                            &storage,
                            Some(self),
                            session_id,
                            crate::storage::MessageKind::SystemNotice,
                            format!(
                                "{SYSTEM_WARNING} {agent}'s temporary halt expired, but an approval gate has been \
                                 pending for five minutes — the wake was skipped; the halt stands until \
                                 the gate is answered.]"
                            ),
                            None,
                        )
                        .await;
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                }
                Ok(HaltWakeOutcome::Deferred(why)) => {
                    tracing::debug!(session_id, why, "the ring deferred a temporary halt's wake; asking again");
                    tokio::time::sleep(HALT_WAKE_RETRY).await;
                }
                Err(_) => {
                    tracing::debug!(session_id, wake_at, "the ring ended before answering a temporary halt's wake; the halt stands");
                    return;
                }
            }
        }
    }

    /// Re-arm ONE session's temporary halt when its ring registers (timers are
    /// in-memory; the session may have been relaunched, respawned or
    /// reopened): a past instant fires at once, a future one sleeps, no wake
    /// instant → nothing. Called from `register_session_sequencer`, so a wake
    /// always has a ring to deal to.
    pub async fn rearm_temporary_halt_for(self: &Arc<Self>, session_id: &str) {
        let Some(storage) = self.storage.lock().await.clone() else {
            return;
        };
        let halt = match storage.session_halt_snapshot(session_id).await {
            Ok(Some(halt)) => halt,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!(?e, session_id, "could not read the session's temporary halt");
                return;
            }
        };
        let Some(wake_at) = halt.wake_at else { return };
        tracing::info!(session_id, %wake_at, "re-arming a temporary halt for a ring that came up");
        self.arm_temporary_halt(session_id.to_string(), halt.by, wake_at, halt.halt_id);
    }

    /// **A halt the HOST declares under an agent's slug** — the provider-limit
    /// and error-streak halts (pump), the spin breaker (sequencer), the idle
    /// watchdog: same slot, banner and durable row as the agent's own
    /// `mark_awaiting_user`, PLUS the rc3 D35 self-interrupt at once via
    /// `HaltAcked` (round 8, A1b). The agent's own tool gets its interrupt from
    /// its pump when the tool RESULT lands in its stream — that is what keeps
    /// the interrupt from racing the tool ack — but a host-declared halt has no
    /// tool call, no ack and no result, so there is nothing to wait for and
    /// firing now is what "if a generation is in flight, stop it" means. Every
    /// host caller goes through here; a source guard keeps `mark_awaiting_user`
    /// itself to the JSON-RPC handler, so a host halt cannot quietly lose its
    /// interrupt again (the reviewer's finding on batch 13).
    pub async fn mark_awaiting_user_for(
        &self,
        session_id: String,
        agent: String,
        reason: String,
    ) -> Option<String> {
        let prior = self.mark_awaiting_user(session_id.clone(), agent.clone(), reason).await;
        self.notify_halt_acked(&session_id, &agent);
        prior
    }

    /// Pump-origin halt, called under the pump's incarnation write lease.
    /// Once persisted the halt is SESSION state and must still latch the ring;
    /// only the deferred process interrupt belongs to this incarnation.
    /// The provider-limit resume's halt (#198): a temporary halt at
    /// `wake_at` under the incarnation guard of
    /// [`Self::mark_awaiting_user_for_incarnation`] — a retired incarnation
    /// declares nothing — with the same self-interrupt acknowledgement.
    pub(crate) async fn mark_temporary_halt_at_for_incarnation(
        self: &Arc<Self>,
        session_id: String,
        agent: String,
        reason: String,
        wake_at: chrono::DateTime<chrono::Utc>,
        incarnation: &Arc<crate::agents::incarnation::Incarnation>,
    ) -> Option<String> {
        if !incarnation.is_active() { return None; }
        let id = self.declare_temporary_halt_at(session_id.clone(), agent.clone(), reason, wake_at).await;
        self.notify_incarnation_halt_acked(&session_id, &agent, incarnation, false, false);
        id
    }

    pub(crate) async fn mark_awaiting_user_for_incarnation(
        &self,
        session_id: String,
        agent: String,
        reason: String,
        incarnation: &Arc<crate::agents::incarnation::Incarnation>,
    ) -> Option<String> {
        if !incarnation.is_active() { return None; }
        let prior = self.mark_awaiting_user(session_id.clone(), agent.clone(), reason).await;
        self.notify_incarnation_halt_acked(&session_id, &agent, incarnation, false, false);
        prior
    }

    /// **The ring's own stop, declared without a round-trip.**
    ///
    /// The all-pass yield, the round cap, consensus and an unwound wedge are
    /// halts the RING makes — it has already cleared its holder and bumped its
    /// epoch by the time it says so. They used to be announced through
    /// `mark_awaiting_user(.., "system", ..)`, which resolves the asker against
    /// the roster, finds nobody (there is no `system` participant — 0044 made
    /// host rows `origin = 'system'` with a NULL participant precisely because
    /// there is no such row), warns about it, and then hands the ring a
    /// `HaltDeclared` for the stop it just made: a second `halt()`, epoch + 1,
    /// and a warning line per yield that reads like a roster bug.
    ///
    /// Same slot, same banner, same durable row — without the trip through a
    /// participant that does not exist.
    pub async fn declare_host_halt(&self, session_id: &str, reason: String) {
        self.emit_halt_row(session_id.to_string(), "system".to_string(), reason, false, None)
            .await;
    }

    /// Storage lookup behind the repeat-halt check. Best-effort: a bridge built
    /// without storage (tests) or a failed query simply reports "no prior".
    async fn pending_halt_prompt(&self, session_id: &str, agent: &str) -> Option<String> {
        // The session's ONE halt slot (rc3 D35): a prior halt from this same
        // agent that the user has not acted on yet.
        let storage = self.storage.lock().await.clone()?;
        // A standing TEMPORARY halt is an external wait, not a state the
        // agent is restating (feedback #144): a plain halt declared over it
        // says the wait ended and the floor is the user's. Read from the
        // stored wake instant, never from the reason's words.
        if storage.session_halt_wake_at(session_id).await.ok().flatten().is_some() {
            return None;
        }
        storage
            .session_halt(session_id)
            .await
            .ok()
            .flatten()
            .filter(|(by, _, _)| by == agent)
            .map(|(_, reason, _)| reason)
    }

    /// Agent-initiated IPAV phase advance request. Persists a chat message
    /// authored by the requesting agent (so the scroll shows the ask inline)
    /// and a halt question (so the tray + dashboard counter reflect it via the
    /// durable `list_pending_tray`, not the in-memory map), then sets the
    /// awaiting flag so the ring holds until the user acts.
    ///
    /// The user has two response paths, both clear the halt:
    ///   1. Pick a phase in the session header → the `advance_session_phase`
    ///      command → `AppState::advance_phase` (which also clears awaiting +
    ///      answers pending halt rows).
    ///
    ///      **This path did not exist until round 4**, and this comment claimed
    ///      it did — no Tauri command wrote the phase, and the chip it named was
    ///      a bare `<span>` on the dashboard tile. So the only reachable answer
    ///      was path 2, the implicit decline: this tool's stated purpose was
    ///      unreachable for as long as it has existed.
    ///   2. Type a reply → `AppState::broadcast` (which always clears halt
    ///      on user input). Implicit decline — phase stays put.
    pub async fn request_phase_advance(
        &self,
        session_id: String,
        agent: String,
        target: String,
        reason: String,
    ) {
        let body = format!("[PHASE REQUEST -> {target}] {reason}");
        {
            let storage = self.storage.lock().await.clone();
            if let Some(storage) = storage {
                // The receipt is dropped: this row records the agent's request,
                // and the only thing done with `body` afterwards is
                // `emit_halt_row` — a UI event, not a wire into any agent's
                // stdin. There is no send on this path for a receipt to gate.
                //
                // **Written as the REQUESTING PARTICIPANT, which it had never
                // been (round-3 F13).** This line used to read
                // `Author::parse(&agent).unwrap_or(Author::User)`, and `parse`
                // knew only `user`/`brian`/`rain` — so for every rc3 role slug
                // it returned `None` and the `unwrap_or` filed the row as
                // `origin = "user", slug = NULL`. An agent asking for a phase
                // advance was recorded, and RENDERED, as something the user
                // said: `ChatMessage.tsx` has no case for `Text`, so the row
                // fell through to ordinary authored prose under the user's
                // label. Agents read the transcript back, so the system was
                // manufacturing a user utterance — the mechanical version of
                // the fabricated-authorization failure the general rules exist
                // to prevent. A rename would have preserved it exactly, since
                // renaming does not teach a parser to see role slugs.
                match storage
                    .post_to_channel(
                        session_id.as_str(),
                        "participant",
                        Some(agent.as_str()),
                        crate::storage::MessageKind::Text.as_str(),
                        &body,
                        None,
                    )
                    .await
                {
                    Ok(m) => self
                        .notify_message_persisted(Arc::from(session_id.as_str()), m.message_id()),
                    Err(e) => {
                        tracing::warn!(?e, "request_phase_advance receipt row failed to persist")
                    }
                }
            }
        }
        self.emit_halt_row(session_id, agent, body, true, None).await;
    }
}

/// A data read's output, capped for its result row (group K, EYES): the
/// first 48 KB and the last 8 KB, with how much was left out between.
pub(super) fn cap_data_read_output(text: &str) -> String {
    const HEAD: usize = 48 * 1024;
    const TAIL: usize = 8 * 1024;
    if text.len() <= HEAD + TAIL {
        return text.to_string();
    }
    let head_end = crate::text::floor_char_boundary(text, HEAD);
    let tail_start = crate::text::ceil_char_boundary(text, text.len() - TAIL);
    format!(
        "{}\n[… {} bytes not shown …]\n{}",
        &text[..head_end],
        tail_start - head_end,
        &text[tail_start..]
    )
}

#[cfg(test)]
mod tests {
    /// Group K (EYES): a data read's result row keeps the first 48 KB and
    /// the last 8 KB, and says how much it left out.
    #[test]
    fn a_data_reads_output_is_capped_head_and_tail() {
        let short = "a\nb\n";
        assert_eq!(super::cap_data_read_output(short), short);
        let long = format!("HEAD{}TAIL", "é".repeat(40_000));
        let capped = super::cap_data_read_output(&long);
        assert!(capped.starts_with("HEAD") && capped.ends_with("TAIL"), "{}", &capped[..20]);
        assert!(capped.contains("bytes not shown"));
        assert!(capped.len() < 60 * 1024, "{}", capped.len());
    }

    use super::*;
    use crate::policy::ViolationOutcome;

    #[tokio::test]
    async fn restart_barrier_preserves_both_gate_authorities_for_later_claim() {
        let bridge=SignalingBridge::new();
        let storage=Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1","fixture",None).await.unwrap();
        if storage.participant_by_slug("s1","hands").await.unwrap().is_none() {
            storage.insert_participant("s1","hands","Fixture",None,None,r#"["edit_files","run_bash"]"#,"active",0).await.unwrap();
        }
        storage.insert_tray_entry("s1","human","hands",crate::storage::QuestionKind::Approval,
            "fixture",Some(&["Approve".into(),"Reject".into()]),None,Some("printf fixture")).await.unwrap();
        storage.answer_tray_entry("human","Approve").await.unwrap();
        let row=storage.post_to_channel("s1","system",None,"system_notice","fixture review",None).await.unwrap().message_id();
        storage.insert_queued_gate_with_approval("s1","auto","hands","fixture","printf fixture",false).await.unwrap();
        storage.set_tray_body_row("auto",row).await.unwrap();
        assert!(storage.mark_auto_gate_reviewed("auto",row).await.unwrap());
        assert!(bridge.restart_barrier.try_close("r-test").unwrap());
        for (id,auth) in [("human",GateRunAuthority::UserApproval),("auto",GateRunAuthority::ReviewedAuto{body_row_id:row})] {
            assert!(matches!(bridge.run_authorized_gate("s1",id,"printf fixture",&mut String::new(),true,auth).await,GateRunOutcome::Unchanged));
            assert!(storage.get_tray_entry(id).await.unwrap().unwrap().run_started_at.is_none());
        }
        assert!(bridge.restart_barrier.open("r-test"));
        assert!(storage.claim_gate_run("human").await.unwrap());
        assert!(storage.claim_auto_gate_run("auto",row).await.unwrap());
    }

    #[tokio::test]
    async fn an_expired_duplicate_cannot_refuse_an_already_claimed_run() {
        let bridge = SignalingBridge::new();
        let storage = Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage.insert_tray_entry(
            "s1", "expired", "a", crate::storage::QuestionKind::Approval,
            "fixture", Some(&["Approve".into(), "Reject".into()]), None, Some("never-run"),
        ).await.unwrap();
        storage.set_tray_run_window("expired", "2000-01-01T00:00:00.000Z", "2000-01-02T00:00:00.000Z").await.unwrap();
        storage.answer_tray_entry("expired", "Approve").await.unwrap();
        assert!(storage.claim_gate_run("expired").await.unwrap());
        let before = storage.messages_for_session("s1", None).await.unwrap().len();
        let mut body = String::new();
        assert!(matches!(bridge.maybe_run_gated("s1", "expired", Some("never-run"), "Approve", &mut body, true).await, GateRunOutcome::Unchanged));
        assert!(body.contains("NOT RUN AGAIN"));
        assert!(storage.get_tray_entry("expired").await.unwrap().unwrap().run_refusal.is_none());
        assert_eq!(storage.messages_for_session("s1", None).await.unwrap().len(), before);
    }

    /// **A phase request is recorded as the AGENT that asked, not as the user**
    /// (round-3 F13).
    ///
    /// The bug this pins was live, not hypothetical. The receipt used to be
    /// written `Author::parse(&agent).unwrap_or(Author::User)`, and `parse`
    /// knew only `user` / `brian` / `rain` — so for every rc3 role slug it
    /// returned `None` and the fallback filed the row as `origin = "user"`,
    /// `participant_id = NULL`.
    ///
    /// Why that is worse than a wrong label: `ChatMessage.tsx` has no case for
    /// `Text`, so the row rendered as ordinary authored prose under the USER's
    /// name, and agents read the transcript back. The system was manufacturing
    /// a user utterance — the mechanical form of the fabricated-authorization
    /// failure the general rules exist to prevent.
    ///
    /// It also survived every earlier sweep by construction: a rename of the
    /// two variants would have left `parse` exactly as unable to see a role
    /// slug, so the `unwrap_or` would still fire. Only deleting the type
    /// removed the fallback.
    #[tokio::test]
    async fn a_phase_request_is_attributed_to_the_agent_that_asked() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage
            .ensure_session_roster("s1", crate::storage::MAX_SESSION_PARTICIPANTS)
            .await
            .unwrap();

        bridge
            .request_phase_advance("s1".into(), "eyes".into(), "Apply".into(), "ready".into())
            .await;

        let rows = storage.messages_for_session("s1", None).await.unwrap();
        let receipt = rows
            .iter()
            .find(|m| m.content.contains("[PHASE REQUEST -> Apply]"))
            .expect("the receipt row was written");
        assert_eq!(
            receipt.author, "eyes",
            "the requesting participant owns the row; `user` is the bug"
        );
        assert_ne!(
            receipt.author, "user",
            "a phase request must never render as something the user said"
        );
    }

    /// **Parking a question must HALT THE RING, not merely set a flag.**
    ///
    /// The regression this pins was live on 2026-08-12: `ask_user_choice` set
    /// the awaiting flag, which only gates cursor advance, so the ring kept
    /// dealing turns while the session was blocked on a human. Each participant
    /// woke with nothing new delivered and no legal move, and passed — ~15 model
    /// calls in 1m44s with both alternating "standing by".
    ///
    /// It could not self-terminate, which is why the flag was not enough: a pass
    /// casts no vote AND retracts its own, and any prose at all is a substantive
    /// ending that clears the whole tally. So the agents kept resetting the very
    /// consensus that would have stopped them, by saying they had nothing to say.
    ///
    /// `SequencerCommand::HaltDeclared` was written, documented in six places
    /// and covered by two sequencer tests — with no production sender. This is
    /// that sender.
    #[tokio::test]
    async fn a_halt_reaches_the_ring_and_a_question_does_not() {
        // **Changed subject at rc3 D35 — it used to assert both doors halt.**
        // The user's rule split them: *"A halt is a halt. Still working means
        // still working."* `mark_awaiting_user` is a participant declaring the
        // session waits — the ring stops. `ask_user_choice` parks a row and
        // touches NOTHING; the session keeps working and the answer travels
        // with the user's next Send (D34). The old behaviour put peers to work
        // under a ⏸ HALT banner (questions halted after a lap) — both halves
        // of that are gone.
        use crate::core::sequencer::SequencerCommand;
        use std::sync::atomic::AtomicBool;

        for (door, expects_halt) in [("ask_user_choice", false), ("mark_awaiting_user", true)] {
            let bridge = SignalingBridge::new();
            let storage = crate::storage::Storage::memory().await.unwrap();
            bridge.set_storage(storage.clone()).await;
            storage.create_session("s1", "t", None).await.unwrap();
            bridge
                .register_session_awaiting("s1".into(), Arc::new(AtomicBool::new(false)))
                .await;
            let (tx, mut rx) = tokio::sync::mpsc::channel(8);
            bridge.register_session_sequencer("s1".into(), tx).await;

            match door {
                "ask_user_choice" => {
                    bridge
                        .ask_user_choice(
                            "s1".into(),
                            "hands".into(),
                            "close?".into(),
                            vec!["yes".into(), "no".into()],
                        )
                        .await
                        .unwrap();
                }
                _ => {
                    bridge
                        .mark_awaiting_user("s1".into(), "hands".into(), "blocked".into())
                        .await;
                }
            }

            if expects_halt {
                assert!(
                    matches!(rx.try_recv(), Ok(SequencerCommand::HaltDeclared { .. })),
                    "{door} declared a halt and the ring was never told"
                );
            } else {
                assert!(
                    rx.try_recv().is_err(),
                    "{door} is a parked QUESTION — it must not touch the ring at all"
                );
            }
        }
    }

    /// **The RELEASE, which is the half that was missing.**
    ///
    /// A halt with no release is worse than no halt: `HaltDeclared` sets
    /// `holder = None`, and the sequencer's only un-halt is a `UserMessage`. When
    /// this shipped without a release path, the first `mark_awaiting_user` of a
    /// session stopped the cycle permanently — the participants kept their
    /// subprocesses, received zero deliveries, and ran blind on whatever was
    /// already in their stdin. It looked like three agents working; it was three
    /// agents talking past each other.
    ///
    /// So this asserts the PAIR. Halting alone passing a test is exactly what
    /// let the bug through.
    #[tokio::test]
    async fn a_parked_question_halts_the_ring_and_a_user_message_releases_it() {
        use crate::core::sequencer::SequencerCommand;
        use std::sync::atomic::AtomicBool;

        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        bridge
            .register_session_awaiting("s1".into(), Arc::new(AtomicBool::new(false)))
            .await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        bridge.register_session_sequencer("s1".into(), tx).await;

        bridge
            .mark_awaiting_user("s1".into(), "hands".into(), "blocked".into())
            .await;
        assert!(
            matches!(rx.try_recv(), Ok(SequencerCommand::HaltDeclared { .. })),
            "parking must halt the ring"
        );

        bridge.notify_ring_user_message("s1", Vec::new(), true, Vec::new()).await;
        assert!(
            matches!(rx.try_recv(), Ok(SequencerCommand::UserMessage { .. })),
            "a user message must RELEASE the halt — without this the cycle never restarts"
        );
    }

    /// A blocking approval is a hook waiting on a bool, not the session yielding.
    /// It must NOT halt the cycle: the holder still holds its turn, the ring is
    /// already waiting on the completion, and halting there stopped a cycle that
    /// was not stuck. Every gated `git commit` goes through this path.
    #[tokio::test]
    async fn any_approval_opens_a_gate_blocking_or_parked() {
        use std::sync::atomic::AtomicBool;
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        bridge
            .register_session_awaiting("s1".into(), Arc::new(AtomicBool::new(false)))
            .await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        bridge.register_session_sequencer("s1".into(), tx).await;

        // **The latch keys on the approval CONTEXT, not on `blocking`** — the
        // defect found live in `s-86a81478`: the action gate parks
        // NON-blocking (the agent gets "parked" and carries on), and a
        // blocking-keyed latch let the session roll straight through a parked
        // gate. Both modes must open one.
        //
        // Blocking (the pre-push hook shape) — holds open, so it is spawned.
        let bridge2 = bridge.clone();
        tokio::spawn(async move {
            let _ = bridge2
                .ask_user_choice_inner(
                    "s1".into(),
                    "hands".into(),
                    "run it?".into(),
                    vec!["Approve".into(), "Reject".into()],
                    Some(super::super::ApprovalContext {
                        kind: crate::policy::ViolationKind::PushGate,
                        action: "git push".into(),
                        detail: None,
                        command: None,
                    }),
                    None,
                    true,
                    true,
                )
                .await;
        });
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        assert!(
            matches!(
                rx.try_recv(),
                Ok(crate::core::sequencer::SequencerCommand::GateOpened { .. })
            ),
            "a blocking approval must open a gate — the session halts on it"
        );

        // Parked (the action-gate shape): blocking = false, ack returns
        // immediately, and the gate must STILL open.
        let _ = bridge
            .ask_user_choice_inner(
                "s1".into(),
                "hands".into(),
                "Run gated command?".into(),
                vec!["Approve".into(), "Reject".into()],
                Some(super::super::ApprovalContext {
                    kind: crate::policy::ViolationKind::ToolBlocklist,
                    action: "rm -rf build".into(),
                    detail: None,
                    command: None,
                }),
                None,
                false,
                true,
            )
            .await;
        assert!(
            matches!(
                rx.try_recv(),
                Ok(crate::core::sequencer::SequencerCommand::GateOpened { .. })
            ),
            "a PARKED approval must open a gate too — this is the s-86a81478 hole"
        );

        // And an ordinary question (no approval context) must NOT.
        let _ = bridge
            .ask_user_choice(
                "s1".into(),
                "hands".into(),
                "which?".into(),
                vec!["a".into(), "b".into()],
            )
            .await;
        assert!(
            rx.try_recv().is_err(),
            "a question is not a gate; the ring hears nothing"
        );
    }

    /// **An agent's `request_approval` is a TRAY item** (round 12 — the user's
    /// split: "request_approval is tray parkable, approval_gates are session
    /// blockers"). It carries the agent's OWN menu — here the canonical pair,
    /// the shape the descriptor's convention produces — parks a `request` row,
    /// latches NOTHING (no `GateOpened`, no awaiting flag), and the pick comes
    /// back as the agent's label, audited. (Round 11 had made the same call
    /// latch and render as a gate — "a custom-labelled approval latched a gate
    /// nothing could lift" — which is the behaviour the user reported as issue
    /// #1: a question on the input box. The host's gates keep the latch:
    /// `any_approval_opens_a_gate_blocking_or_parked`.)
    #[tokio::test]
    async fn an_agents_request_parks_in_the_tray_and_latches_nothing() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        let awaiting = Arc::new(AtomicBool::new(false));
        bridge
            .register_session_awaiting("s1".into(), Arc::clone(&awaiting))
            .await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        bridge.register_session_sequencer("s1".into(), tx).await;

        for (prompt, menu) in [
            ("Commit the #494 work?", vec!["Approve".to_string(), "Reject".to_string()]),
            (
                "Commit T4 (#516)?",
                vec![
                    "Approve — commit it".to_string(),
                    "Approve, and push + open the PR too".to_string(),
                    "Deny — I want to read the diff first".to_string(),
                    "Deny — change the commit message".to_string(),
                ],
            ),
        ] {
            let ack = bridge
                .request_approval_parked(
                    "s1".into(),
                    "hands".into(),
                    prompt.into(),
                    menu.clone(),
                    super::super::ApprovalContext {
                        kind: crate::policy::ViolationKind::PerAction,
                        action: format!("git commit — {prompt}"),
                        detail: None,
                        command: None,
                    },
                )
                .await
                .unwrap();
            let v: serde_json::Value = serde_json::from_str(&ack).unwrap();
            assert_eq!(v["status"], "parked");
            let choice_id = v["choice_id"].as_str().unwrap().to_string();
            assert!(rx.try_recv().is_err(), "a request latches nothing: no ring command for {prompt:?}");
            assert!(!awaiting.load(Ordering::SeqCst), "a request sets no awaiting flag");
            let row = storage.get_tray_entry(&choice_id).await.unwrap().unwrap();
            assert_eq!(row.kind, "request", "the row says what it is");
            assert!(
                !crate::storage::is_gate_row(&row.kind, row.options_json.as_deref()),
                "a request is not a gate — whatever its menu ({menu:?})"
            );
            // The user answers in the tray with one of the agent's own labels;
            // nothing lifts (nothing latched) and the pick is recorded verbatim.
            let pick = menu[0].clone();
            let outcome = bridge.resolve_choice(&choice_id, pick.clone()).await.unwrap();
            assert!(matches!(outcome, ResolveOutcome::DeliveredOutOfBand { .. }), "{outcome:?}");
            assert!(rx.try_recv().is_err(), "no GateResolved for a row that opened no gate");
            let row = storage.get_tray_entry(&choice_id).await.unwrap().unwrap();
            assert_eq!(row.picked_option.as_deref(), Some(pick.as_str()));
        }
    }

    /// Round 12: a re-ask that SUPERSEDES a pending approval must release the
    /// latch the old gate opened. `auto_supersede_prior_pending` retired the old
    /// row (status, oneshot, UI event) but never told the ring, and the ring
    /// drops an id from `open_gates` only on `GateResolved` — so a byte-identical
    /// re-park from the same agent (the pre-push prompt after a client-timeout
    /// kill, re-pushed) left the stale id latched: answering the NEW gate lifted
    /// nothing and the session stayed "dealing is parked" until restart.
    /// EYES 7473a8b4: a re-park that would supersede a pending gate, admitted
    /// while the session ran and kept waiting for the database writer while
    /// the user paused, is refused — and the gate it would have replaced
    /// still stands: its row pending, its park in memory, its ring latch held.
    #[tokio::test]
    async fn a_refused_replacement_leaves_the_pending_gate_and_its_latch_standing() {
        use crate::core::sequencer::SequencerCommand;
        use std::sync::atomic::AtomicBool;
        let db = tempfile::tempdir().unwrap();
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::file_for_test(db.path()).await;
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        bridge.register_session_awaiting("s1".into(), Arc::new(AtomicBool::new(false))).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        bridge.register_session_sequencer("s1".into(), tx).await;
        let tracker = crate::core::activity::ActivityTracker::new(
            "s1", Arc::new(AtomicBool::new(false)), bridge.clone(), vec!["hands".into()],
        );
        bridge.register_session_activity("s1".into(), Arc::downgrade(&tracker)).await;
        let ctx = || super::super::ApprovalContext {
            kind: crate::policy::ViolationKind::PushGate,
            action: "git push origin main".into(),
            detail: None,
            command: None,
        };
        let prompt = "Allow `git push` to `main` in this session's repo?";
        let park = |bridge: Arc<SignalingBridge>| async move {
            bridge
                .request_approval_inner("s1".into(), "hands".into(), prompt.into(),
                    vec!["Approve".into(), "Reject".into()], ctx(), false, true)
                .await
        };
        let first: serde_json::Value = serde_json::from_str(&park(bridge.clone()).await.unwrap()).unwrap();
        let first_id = first["choice_id"].as_str().unwrap().to_string();
        assert!(matches!(rx.try_recv(), Ok(SequencerCommand::GateOpened { .. })));

        let fence = bridge.pause_admission("s1", false).await.expect("admitted");
        let writer = storage.hold_writer().await;
        let again = tokio::spawn(crate::storage::with_commit_fence(fence, park(bridge.clone())));
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!again.is_finished(), "admitted, it waits for the writer");
        tracker.set_paused(true);
        writer.commit().await.unwrap();
        let refused = again.await.unwrap().unwrap_err();
        assert!(crate::storage::is_fenced_out(&refused), "{refused:#}");

        let rows = storage.tray_entries_for_session("s1").await.unwrap();
        assert_eq!(rows.len(), 1, "no replacement row: {rows:?}");
        assert_eq!((rows[0].choice_id.as_str(), rows[0].status.as_str()), (first_id.as_str(), "pending"));
        assert!(bridge.pending.lock().await.contains_key(&first_id), "the first gate is still parked");
        assert!(rx.try_recv().is_err(), "the ring heard nothing: the first gate's latch holds");
    }

    /// EYES b38970af: a re-park that would supersede a pending gate waits
    /// for the database writer while the user's answer to that gate lands
    /// first (simulated by the writer itself settling the row). The
    /// replacement is refused — no new row, the old card's in-memory park
    /// and ring latch untouched by it — and says the answer came first.
    #[tokio::test]
    async fn a_replacement_whose_card_was_answered_first_parks_nothing() {
        use crate::core::sequencer::SequencerCommand;
        use std::sync::atomic::AtomicBool;
        let db = tempfile::tempdir().unwrap();
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::file_for_test(db.path()).await;
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        bridge.register_session_awaiting("s1".into(), Arc::new(AtomicBool::new(false))).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        bridge.register_session_sequencer("s1".into(), tx).await;
        let ctx = || super::super::ApprovalContext {
            kind: crate::policy::ViolationKind::PushGate,
            action: "git push origin main".into(),
            detail: None,
            command: None,
        };
        let prompt = "Allow `git push` to `main` in this session's repo?";
        let park = |bridge: Arc<SignalingBridge>| async move {
            bridge
                .request_approval_inner("s1".into(), "hands".into(), prompt.into(),
                    vec!["Approve".into(), "Reject".into()], ctx(), false, true)
                .await
        };
        let first: serde_json::Value = serde_json::from_str(&park(bridge.clone()).await.unwrap()).unwrap();
        let first_id = first["choice_id"].as_str().unwrap().to_string();
        assert!(matches!(rx.try_recv(), Ok(SequencerCommand::GateOpened { .. })));

        let mut writer = storage.hold_writer().await;
        let again = tokio::spawn(park(bridge.clone()));
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!again.is_finished(), "it waits for the writer");
        sqlx::query("UPDATE session_tray SET status = 'answered', picked_option = 'Approve' WHERE choice_id = ?")
            .bind(&first_id)
            .execute(&mut *writer)
            .await
            .unwrap();
        writer.commit().await.unwrap();
        let refused = again.await.unwrap().unwrap_err();
        assert!(format!("{refused:#}").contains(crate::storage::REPLACED_CARD_SETTLED), "{refused:#}");

        let rows = storage.tray_entries_for_session("s1").await.unwrap();
        assert_eq!(rows.len(), 1, "no replacement row: {rows:?}");
        assert_eq!(rows[0].status, "answered", "the answer stands");
        assert!(bridge.pending.lock().await.contains_key(&first_id), "the replacement did not consume the answered card's park");
        assert!(rx.try_recv().is_err(), "the replacement sent the ring nothing");
    }

    #[tokio::test]
    async fn superseding_a_pending_approval_releases_its_gate_latch() {
        use crate::core::sequencer::SequencerCommand;
        use std::sync::atomic::AtomicBool;
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        bridge
            .register_session_awaiting("s1".into(), Arc::new(AtomicBool::new(false)))
            .await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        bridge.register_session_sequencer("s1".into(), tx).await;
        let ctx = || super::super::ApprovalContext {
            kind: crate::policy::ViolationKind::PushGate,
            action: "git push origin main".into(),
            detail: None,
            command: None,
        };
        let prompt = "Allow `git push` to `main` in this session's repo?";

        // The push-gate shape: a HOST gate (gate = true), parked so the test
        // does not block — the hook route's blocking twin goes through the
        // same `request_approval_inner` and the same auto-supersede.
        let ack = bridge
            .request_approval_inner(
                "s1".into(),
                "hands".into(),
                prompt.into(),
                vec!["Approve".into(), "Reject".into()],
                ctx(),
                false,
                true,
            )
            .await
            .unwrap();
        let first: serde_json::Value = serde_json::from_str(&ack).unwrap();
        let first_id = first["choice_id"].as_str().unwrap().to_string();
        match rx.try_recv() {
            Ok(SequencerCommand::GateOpened { choice_id }) => assert_eq!(choice_id, first_id),
            other => panic!("expected GateOpened for the first gate, got {other:?}"),
        }

        // The same agent re-parks the same prompt while the first is pending:
        // the first is auto-superseded.
        let ack = bridge
            .request_approval_inner(
                "s1".into(),
                "hands".into(),
                prompt.into(),
                vec!["Approve".into(), "Reject".into()],
                ctx(),
                false,
                true,
            )
            .await
            .unwrap();
        let second: serde_json::Value = serde_json::from_str(&ack).unwrap();
        let second_id = second["choice_id"].as_str().unwrap().to_string();
        assert_ne!(first_id, second_id);
        let first_row = storage.get_tray_entry(&first_id).await.unwrap().unwrap();
        assert_eq!(first_row.status, "superseded");

        // The ring must hear the OLD gate close before (or beside) the new one
        // opening — otherwise its `open_gates` keeps the dead id for ever.
        let mut resolved_first = false;
        let mut opened_second = false;
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                SequencerCommand::GateResolved { choice_id, .. } if choice_id == first_id => {
                    resolved_first = true
                }
                SequencerCommand::GateOpened { choice_id } if choice_id == second_id => {
                    opened_second = true
                }
                other => panic!("unexpected ring command {other:?}"),
            }
        }
        assert!(
            resolved_first,
            "superseding a pending APPROVAL must send GateResolved for the retired id"
        );
        assert!(opened_second, "the new gate still opens");
    }

    /// The question-supersede tool cannot retire an approval: a gate is answered
    /// in the gate or withdrawn, never replaced by a question — and an agent that
    /// tried would leave the ring latched on the retired id (same leak as above,
    /// through the explicit path).
    #[tokio::test]
    async fn supersede_question_refuses_to_retire_an_approval_gate() {
        use crate::core::sequencer::SequencerCommand;
        use std::sync::atomic::AtomicBool;
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        bridge
            .register_session_awaiting("s1".into(), Arc::new(AtomicBool::new(false)))
            .await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        bridge.register_session_sequencer("s1".into(), tx).await;
        // A host GATE (the Tool-Gate park shape), parked.
        let ack = bridge
            .ask_user_choice_inner(
                "s1".into(),
                "hands".into(),
                "Run gated command?".into(),
                vec!["Approve".into(), "Reject".into()],
                Some(super::super::ApprovalContext {
                    kind: crate::policy::ViolationKind::ToolBlocklist,
                    action: "psql -h prod …".into(),
                    detail: None,
                    command: None,
                }),
                None,
                false,
                true,
            )
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&ack).unwrap();
        let gate_id = v["choice_id"].as_str().unwrap().to_string();
        assert!(matches!(rx.try_recv(), Ok(SequencerCommand::GateOpened { .. })));

        let err = bridge
            .supersede_question_with_new(
                "s1".into(),
                "hands".into(),
                gate_id.clone(),
                "Which table first?".into(),
                vec!["users".into(), "orders".into()],
            )
            .await
            .expect_err("a gate id must be refused by the question-supersede tool");
        assert!(
            err.to_string().contains("approval gate"),
            "the refusal names what the id is: {err}"
        );
        // Untouched: still pending, still latched, nothing new parked.
        let row = storage.get_tray_entry(&gate_id).await.unwrap().unwrap();
        assert_eq!(row.status, "pending");
        assert!(rx.try_recv().is_err(), "no ring command for a refused supersede");
        assert_eq!(
            storage.tray_entries_for_session("s1").await.unwrap().len(),
            1,
            "no new question row was parked"
        );
    }

    /// Round 12: a push gate answered AFTER its hook died re-runs the push it
    /// approved — sha-pinned — and a push gate answered while its hook is alive
    /// runs nothing (the hook proceeds with its own push). Real git, temp
    /// repos: `work` pushes to the bare `origin`. No bot-hq hook is installed
    /// in `work`, so the re-run's nonce is minted, never presented, and
    /// discarded — the redemption round trip is pinned separately
    /// (`a_push_nonce_redeems_once_for_its_session_and_refspecs`, and the
    /// route test in `server.rs`).
    #[tokio::test]
    async fn a_late_approved_push_gate_re_runs_the_push_it_approved() {
        use std::process::Command;
        fn git(dir: &std::path::Path, args: &[&str]) -> String {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .expect("git runs");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }
        let tmp = tempfile::tempdir().unwrap();
        let bare = tmp.path().join("origin.git");
        let work = tmp.path().join("work");
        std::fs::create_dir_all(&bare).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        git(&bare, &["init", "--bare", "-q", "-b", "main"]);
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["remote", "add", "origin", bare.to_str().unwrap()]);
        std::fs::write(work.join("a.txt"), "a\n").unwrap();
        git(&work, &["add", "a.txt"]);
        git(&work, &["commit", "-q", "-m", "a"]);
        let sha_a = git(&work, &["rev-parse", "HEAD"]);

        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage
            .create_session("s1", "t", Some(work.to_str().unwrap()))
            .await
            .unwrap();
        bridge
            .register_session_awaiting(
                "s1".into(),
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
            )
            .await;
        let refs = vec![crate::policy::PushRef {
            local_ref: "refs/heads/main".into(),
            local_oid: sha_a.clone(),
            remote_ref: "refs/heads/main".into(),
            remote_oid: "0000000000000000000000000000000000000000".into(),
        }];
        let folder = crate::policy::push_check::rerun_folder(&work).expect("a repository");
        let command = crate::policy::push_rerun_in(&folder, "origin", &refs).expect("rebuildable");
        let ctx = || super::super::ApprovalContext {
            kind: crate::policy::ViolationKind::PushGate,
            action: crate::policy::push_gate_action(Some("main")),
            detail: Some("main".into()),
            command: Some(command.clone()),
        };

        // (1) The hook is ALIVE: `request_approval` (blocking) is what the route
        // awaits; the answer reaches it and the app runs nothing.
        let b2 = Arc::clone(&bridge);
        let c2 = ctx();
        let live = tokio::spawn(async move {
            b2.request_approval(
                "s1".into(),
                "hands".into(),
                "Allow `git push` to `main` in this session's repo?".into(),
                vec!["Approve".into(), "Reject".into()],
                c2,
            )
            .await
            .unwrap()
        });
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let rows = storage.tray_entries_for_session("s1").await.unwrap();
        let live_id = rows.last().unwrap().choice_id.clone();
        assert_eq!(rows.last().unwrap().command_text.as_deref(), Some(command.as_str()));
        bridge.resolve_choice(&live_id, "Approve".into()).await.unwrap();
        assert_eq!(live.await.unwrap(), "Approve");
        let remote_main = Command::new("git")
            .args(["rev-parse", "--verify", "-q", "refs/heads/main"])
            .current_dir(&bare)
            .output()
            .unwrap();
        assert!(
            !remote_main.status.success(),
            "a live hook means the app pushed NOTHING — the hook does its own push"
        );

        // (2) The hook is DEAD: the parked shape drops its receiver at park
        // time, exactly like a hook killed before the answer. The branch
        // moves on after the park; the approve still ships sha A, pinned.
        //
        // **The WIRE, not the halves** (EYES fd17516b): a plain shell pre-push
        // hook in `work` records what the re-run's child environment carries
        // — the minted nonce and the session id — so mint → env → child →
        // hook is one observation, not three tests that each trust the next.
        let hook_env = tmp.path().join("hook-env.txt");
        let hooks_dir = work.join(".git").join("hooks");
        std::fs::create_dir_all(&hooks_dir).unwrap();
        let hook = hooks_dir.join("pre-push");
        std::fs::write(
            &hook,
            format!(
                "#!/bin/sh\nprintf '%s %s' \"$BOT_HQ_PUSH_NONCE\" \"$BOT_HQ_SESSION_ID\" > '{}'\nexit 0\n",
                hook_env.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // The push gate is a HOST gate (gate = true), parked here so the test
        // does not block — the shape the hook route leaves behind when its
        // process dies.
        let ack = bridge
            .request_approval_inner(
                "s1".into(),
                "hands".into(),
                "Allow `git push` to `main` in this session's repo?".into(),
                vec!["Approve".into(), "Reject".into()],
                ctx(),
                false,
                true,
            )
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&ack).unwrap();
        let dead_id = v["choice_id"].as_str().unwrap().to_string();
        std::fs::write(work.join("b.txt"), "b\n").unwrap();
        git(&work, &["add", "b.txt"]);
        git(&work, &["commit", "-q", "-m", "b"]);
        let sha_b = git(&work, &["rev-parse", "HEAD"]);
        assert_ne!(sha_a, sha_b);

        let outcome = bridge.resolve_choice(&dead_id, "Approve".into()).await.unwrap();
        let ResolveOutcome::DeliveredOutOfBand { body, .. } = &outcome else {
            panic!("the dead-waiter path delivers out of band: {outcome:?}");
        };
        let remote_main = git(&bare, &["rev-parse", "refs/heads/main"]);
        assert_eq!(remote_main, sha_a, "the approved commit shipped — not the branch tip");
        // The answer row says what happened, names the bound, carries the output.
        assert!(body.contains("Late approval"), "{body}");
        assert!(body.contains("600 s"), "{body}");
        assert!(body.contains("exit") || body.contains("main"), "{body}");
        // The re-run's hook saw the session id AND a nonce — the join pinned.
        let seen = std::fs::read_to_string(&hook_env).expect("the re-run ran the repo's pre-push hook");
        let (nonce, sid) = seen.split_once(' ').expect("nonce and session id");
        assert_eq!(sid, "s1", "the child carried BOT_HQ_SESSION_ID: {seen:?}");
        assert_eq!(nonce.len(), 32, "the child carried the minted nonce: {seen:?}");
        assert!(nonce.chars().all(|c| c.is_ascii_hexdigit()), "{nonce}");
        // And it was discarded after the run: nothing redeems it later.
        let refspecs = crate::policy::push_rerun_refspecs(&command).unwrap();
        assert!(
            bridge.redeem_push_nonce("s1", nonce, &refspecs).is_err(),
            "a nonce the run did not redeem is discarded, not left redeemable"
        );
    }

    /// A push from another folder than the session's is run again there, and
    /// only while the repository it was made in lies there and pushes to the
    /// same place. Two linked worktrees of one repository are two folders.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_late_approved_push_runs_in_its_own_repository_or_not_at_all() {
        fn git(folder: &std::path::Path, args: &[&str]) -> String {
            let out = crate::process::command("git")
                .current_dir(folder)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let at = |name: &str| root.join(name);
        // Each with its own remote of the same name.
        for name in ["session", "other", "third"] {
            git(&root, &["init", "-q", "--bare", &format!("{name}.git")]);
            git(&root, &["init", "-q", "-b", "main", name]);
            git(&at(name), &["remote", "add", "origin", at(&format!("{name}.git")).to_str().unwrap()]);
            git(&at(name), &["commit", "-q", "--allow-empty", "-m", name]);
        }
        git(&at("other"), &["worktree", "add", "-q", "-b", "side", at("linked").to_str().unwrap()]);
        std::os::unix::fs::symlink(at("other"), at("link")).unwrap();

        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", Some(at("session").to_str().unwrap())).await.unwrap();
        let park = |branch: &str, command: String| {
            let bridge = Arc::clone(&bridge);
            let ctx = super::super::ApprovalContext {
                kind: crate::policy::ViolationKind::PushGate,
                action: crate::policy::push_gate_action(Some(branch)),
                detail: Some(branch.to_string()),
                command: Some(command),
            };
            let question = format!("Allow `git push` to `{branch}` in this session's repo?");
            async move {
                let ack = bridge
                    .request_approval_inner("s1".into(), "hands".into(), question, vec!["Approve".into(), "Reject".into()], ctx, false, true)
                    .await
                    .unwrap();
                let v: serde_json::Value = serde_json::from_str(&ack).unwrap();
                v["choice_id"].as_str().unwrap().to_string()
            }
        };
        let approve = |id: String| {
            let bridge = Arc::clone(&bridge);
            async move {
                match bridge.resolve_choice(&id, "Approve".into()).await.unwrap() {
                    ResolveOutcome::DeliveredOutOfBand { body, .. } => body,
                    other => panic!("{other:?}"),
                }
            }
        };
        let push = |folder: &str, branch: &str| {
            let refs = [crate::policy::PushRef {
                local_ref: format!("refs/heads/{branch}"),
                local_oid: git(&at(folder), &["rev-parse", "HEAD"]),
                remote_ref: format!("refs/heads/{branch}"),
                remote_oid: "0000000000000000000000000000000000000000".into(),
            }];
            let folder = crate::policy::push_check::rerun_folder(&at(folder)).unwrap();
            crate::policy::push_rerun_in(&folder, "origin", &refs).unwrap()
        };
        let refs = |remote: &str| git(&at(remote), &["for-each-ref", "--format=%(refname:short)"]);

        for (folder, branch) in [("other", "one"), ("linked", "two")] {
            let id = park(branch, push(folder, branch)).await;
            let body = approve(id).await;
            assert!(body.contains("Late approval"), "{body}");
        }
        assert_eq!((refs("other.git").as_str(), refs("session.git").as_str()), ("one\ntwo", ""));

        // What has become another repository, or pushes elsewhere, runs nothing.
        let told = |body: &str, why: &str| assert!(body.contains("NOT RUN: ") && body.contains(why) && body.contains("Nothing was pushed"), "{body}");
        let id = park("moved", push("other", "moved")).await;
        git(&at("other"), &["remote", "set-url", "--push", "origin", at("third.git").to_str().unwrap()]);
        told(&approve(id).await, "is not as it was");
        git(&at("other"), &["config", "--unset", "remote.origin.pushurl"]);

        let through_link = push("other", "linked").replace(at("other").to_str().unwrap(), at("link").to_str().unwrap());
        let id = park("linked", through_link).await;
        std::fs::remove_file(at("link")).unwrap();
        std::os::unix::fs::symlink(at("third"), at("link")).unwrap();
        told(&approve(id).await, "is not as it was");

        // A copy in the same place, with the same remote and the same commits.
        let id = park("copied", push("other", "copied")).await;
        std::fs::rename(at("other"), at("away")).unwrap();
        let id_gone = park("gone", format!("git -C \"{}\" push origin 1111aaaa:refs/heads/gone", at("other").display())).await;
        told(&approve(id_gone).await, "does not say in which repository");
        git(&root, &["clone", "-q", at("other.git").to_str().unwrap(), "other"]);
        told(&approve(id).await, "is not as it was");

        let id = park("later", push("third", "later")).await;
        std::fs::rename(at("third"), at("third-away")).unwrap();
        told(&approve(id).await, "is not as it was");

        // A card from before the folder was kept.
        let head = git(&at("session"), &["rev-parse", "HEAD"]);
        let id = park("old", format!("git push origin {head}:refs/heads/old")).await;
        told(&approve(id).await, "does not say in which repository");
        assert_eq!((refs("other.git").as_str(), refs("session.git").as_str(), refs("third.git").as_str()), ("one\ntwo", "", ""));
    }

    /// A second run of a gate that was refused never started; one of a gate
    /// whose run was cut off did (#180). Each is told as what it was.
    #[tokio::test]
    async fn a_second_run_says_whether_the_first_was_refused_or_cut_off() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        let gate = ["Approve".to_string(), "Reject".to_string()];
        for (id, cut_off) in [("refused", false), ("cut", true)] {
            storage
                .insert_tray_entry("s1", id, "hands", crate::storage::QuestionKind::Approval, "p", Some(&gate), None, Some("true"))
                .await
                .unwrap();
            assert!(storage.claim_gate_run(id).await.unwrap());
            if cut_off {
                storage.set_tray_run_interrupted(id, "why").await.unwrap();
            } else {
                storage.set_tray_run_refusal(id, "why").await.unwrap();
            }
            let mut body = String::new();
            bridge.maybe_run_gated("s1", id, Some("true"), "Approve", &mut body, false).await;
            if cut_off {
                assert!(body.starts_with("NOT RUN AGAIN: this command's run started at ") && body.ends_with(" UTC and was cut off (why)."), "{body}");
            } else {
                assert_eq!(body, "NOT RUN: bot-hq had refused this gate's run already (why).");
            }
        }
    }

    /// Feedback #166: a push that was part of a longer line is not run again by
    /// a late Approve, the answer says so, and the push asked for again
    /// replaces its card whichever of the two the first one was.
    #[tokio::test]
    async fn a_late_approve_of_a_push_inside_a_longer_line_runs_nothing_and_says_so() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        let plain = "Allow `git push` to `x` in this session's repo?".to_string();
        let told = format!("{plain}{}", crate::signaling::server::NO_LATE_PUSH);
        // The parked shape has no waiter: the hook has gone.
        let park = |question: String, command: Option<&str>| {
            let bridge = Arc::clone(&bridge);
            let ctx = super::super::ApprovalContext {
                kind: crate::policy::ViolationKind::PushGate,
                action: crate::policy::push_gate_action(Some("x")),
                detail: Some("x".into()),
                command: command.map(str::to_string),
            };
            async move {
                let ack = bridge
                    .request_approval_inner("s1".into(), "hands".into(), question, vec!["Approve".into(), "Reject".into()], ctx, false, true)
                    .await
                    .unwrap();
                let v: serde_json::Value = serde_json::from_str(&ack).unwrap();
                v["choice_id"].as_str().unwrap().to_string()
            }
        };
        let first = park(plain, Some("git push origin 1111aaaa:refs/heads/x")).await;
        let second = park(told, None).await;
        let first = storage.get_tray_entry(&first).await.unwrap().unwrap();
        assert_eq!(first.status, "superseded", "one push, one card");
        let outcome = bridge.resolve_choice(&second, "Approve".into()).await.unwrap();
        let ResolveOutcome::DeliveredOutOfBand { body, .. } = &outcome else {
            panic!("nobody waits for this answer: {outcome:?}");
        };
        assert!(body.contains("Nothing was pushed") && !body.contains("Late approval"), "{body}");
        assert_eq!(storage.get_tray_entry(&second).await.unwrap().unwrap().run_started_at, None);
    }

    /// A stand-in ring for the bridge's temporary-halt tests: forwards every
    /// command, and serves a `HaltWake` as the real ring does once it can deal
    /// (the ring-state holds are the sequencer's own tests): the release
    /// under a handoff, the reply, the halts-cleared event, the handoff ended
    /// at the deal, and the summons forwarded as the `UserMessage` the ring
    /// deals.
    fn fake_ring(
        bridge: &Arc<SignalingBridge>,
        cap: usize,
    ) -> (
        tokio::sync::mpsc::Sender<crate::core::sequencer::SequencerCommand>,
        tokio::sync::mpsc::Receiver<crate::core::sequencer::SequencerCommand>,
    ) {
        use crate::core::sequencer::SequencerCommand;
        let (tx, mut inner) = tokio::sync::mpsc::channel(cap);
        let (out, rx) = tokio::sync::mpsc::channel(cap);
        let bridge = Arc::clone(bridge);
        tokio::spawn(async move {
            while let Some(cmd) = inner.recv().await {
                let cmd = match cmd {
                    SequencerCommand::HaltWake { halt_id, wake_at, agent, reply } => {
                        let session = bridge.session_sequencer.lock().await.keys().next().cloned().unwrap_or_default();
                        match bridge.release_temporary_halt(&session, &agent, &wake_at, halt_id.as_deref()).await {
                            Ok((token, mentions)) => {
                                let _ = reply.send(HaltWakeOutcome::Released);
                                bridge.notify_halts_cleared(session.clone());
                                bridge.end_halt_handoff(&session, token);
                                SequencerCommand::UserMessage { mentions, restarts_rotation: true, answers_for: Vec::new() }
                            }
                            Err(outcome) => {
                                let _ = reply.send(outcome);
                                continue;
                            }
                        }
                    }
                    cmd => cmd,
                };
                if out.send(cmd).await.is_err() {
                    break;
                }
            }
        });
        (tx, rx)
    }

    /// A temporary halt that expires while the work is held for a meeting is
    /// DEFERRED, never dropped and never dealt under the hold: the halt and
    /// its instant stand, the ring hears nothing; Resume work re-arms it and
    /// the past instant fires then (3c05b555, B(a)).
    #[tokio::test]
    async fn a_temporary_halt_expiring_under_a_work_hold_fires_at_resume() {
        use crate::core::sequencer::SequencerCommand;
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage.ensure_session_roster("s1", 2).await.unwrap();
        let tracker = crate::core::ActivityTracker::new(
            "s1", Arc::new(std::sync::atomic::AtomicBool::new(false)), Arc::clone(&bridge), vec!["hands".into(), "eyes".into()]);
        bridge.register_session_activity("s1".into(), Arc::downgrade(&tracker)).await;
        let (tx, mut rx) = fake_ring(&bridge, 16);
        bridge.register_session_sequencer("s1".into(), tx).await;
        tracker.set_work_hold(true);
        bridge.mark_temporary_halt("s1".into(), "hands".into(), "CI".into(), std::time::Duration::from_millis(100)).await;
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert!(storage.session_halt("s1").await.unwrap().is_some(), "the halt stands under the hold");
        while let Ok(cmd) = rx.try_recv() {
            assert!(!matches!(cmd, SequencerCommand::UserMessage { .. }), "no wake under the hold: {cmd:?}");
        }
        // Resume work: the release reaches the ring, then the halt fires.
        assert_eq!(bridge.set_work_hold("s1", false).await, crate::signaling::WorkHoldDelivery::Delivered);
        let mut woke = false;
        for _ in 0..40 {
            if storage.session_halt("s1").await.unwrap().is_none() { woke = true; break; }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(woke, "the deferred halt fired at Resume");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let mut seen = Vec::new();
        while let Ok(cmd) = rx.try_recv() { seen.push(cmd); }
        let release = seen.iter().position(|c| matches!(c, SequencerCommand::WorkHold { on: false }));
        let wake = seen.iter().position(|c| matches!(c, SequencerCommand::UserMessage { .. }));
        assert!(matches!((release, wake), (Some(r), Some(w)) if r < w), "release first, then the wake: {seen:?}");
    }

    /// Round 12 (the user's Q2): a TEMPORARY halt fills the slot with a wake
    /// instant, and when it passes the bridge clears the halt, posts a row and
    /// releases the ring WITH A SUMMONS for the declarer — the session wakes
    /// itself. A halt declared over it, or a user's release before the
    /// instant, makes the timer a no-op; a pending gate defers the wake; a
    /// session with no ring leaves the halt for the ring that comes up.
    #[tokio::test]
    async fn a_temporary_halt_counts_down_and_wakes_its_declarer() {
        use crate::core::sequencer::SequencerCommand;
        use std::sync::atomic::{AtomicBool, Ordering};
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage.ensure_session_roster("s1", 2).await.unwrap();
        let hands_id = storage.participant_by_slug("s1", "hands").await.unwrap().unwrap().id;
        let awaiting = Arc::new(AtomicBool::new(false));
        bridge
            .register_session_awaiting("s1".into(), Arc::clone(&awaiting))
            .await;
        let (tx, mut rx) = fake_ring(&bridge, 8);
        bridge.register_session_sequencer("s1".into(), tx).await;
        let mut events = bridge.subscribe();

        bridge
            .mark_temporary_halt(
                "s1".into(),
                "hands".into(),
                "CI on PR #531".into(),
                std::time::Duration::from_millis(200),
            )
            .await;
        // Declared: the slot carries the reason AND the wake instant; the ring
        // was told to halt (the ordinary halt machinery).
        let (by, reason, _) = storage.session_halt("s1").await.unwrap().expect("halted");
        assert_eq!((by.as_str(), reason.as_str()), ("hands", "CI on PR #531"));
        let wake = storage.session_halt_wake_at("s1").await.unwrap().expect("a wake instant");
        assert!(wake.ends_with('Z'), "RFC3339-Z: {wake}");
        assert!(awaiting.load(Ordering::SeqCst), "a temporary halt halts");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(matches!(rx.try_recv(), Ok(SequencerCommand::HaltDeclared { .. })));

        // It expires: the slot clears, a row says so, the ring is released with
        // the declarer summoned, the awaiting flag drops.
        tokio::time::sleep(std::time::Duration::from_millis(700)).await;
        assert!(storage.session_halt("s1").await.unwrap().is_none(), "the halt ended on its own");
        assert_eq!(storage.session_halt_wake_at("s1").await.unwrap(), None);
        assert!(!awaiting.load(Ordering::SeqCst));
        let released = loop {
            match rx.try_recv() {
                Ok(SequencerCommand::UserMessage { mentions, .. }) => break mentions,
                Ok(_) => continue,
                Err(_) => panic!("the wake must release the ring"),
            }
        };
        assert_eq!(released, vec![hands_id], "the declarer is summoned for the next turn");
        let rows = storage.messages_for_session("s1", None).await.unwrap();
        assert!(
            rows.iter().any(|m| m.kind == "system_notice" && m.content.contains("temporary halt ended") && m.content.contains("CI on PR #531")),
            "a row records the wake: {:?}",
            rows.iter().map(|m| m.content.as_str()).collect::<Vec<_>>()
        );
        let mut cleared = false;
        while let Ok(ev) = events.try_recv() {
            if matches!(ev, SignalingEvent::HaltsCleared { .. }) {
                cleared = true;
            }
        }
        assert!(cleared, "the UI is told the halt cleared");
    }

    /// The timer's LOOP, driven by a test clock on REAL time with a
    /// millisecond chunk (EYES 2f2a9d30; 128a11a9 — paused tokio time jumped
    /// the pool's acquire timeout while SQLite was still answering, red on the
    /// Ubuntu runner only): a halt two hours out waits a chunk at a time and
    /// reads the slot each chunk; when the clock jumps past the instant (the
    /// Mac slept), it fires at the next read rather than two hours later; a
    /// slot that stops holding this halt ends it with `false`; a storage read
    /// that fails keeps it waiting. A single `sleep(delay)` put back INSIDE
    /// `wait_until_halt_instant` turns the first assertion red; that
    /// `arm_temporary_halt` calls the function is read in the code.
    #[tokio::test]
    async fn the_halt_timer_fires_within_one_chunk_of_a_clock_jump_and_survives_a_read_error() {
        use chrono::TimeZone;
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        let t0 = chrono::Utc.with_ymd_and_hms(2026, 10, 12, 8, 0, 0).unwrap();
        let wake = t0 + chrono::Duration::hours(2);
        let wake_at = wake.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let id = storage.declare_temporary_session_halt_stamped("s1", "hands", "CI", &wake_at).await.unwrap().unwrap();
        let chunk = std::time::Duration::from_millis(5);
        // The clock: `t0` for the first three reads, then two hours and a
        // second later — the Mac slept through the instant.
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let clock = {
            let reads = std::sync::Arc::clone(&reads);
            move || {
                let n = reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n < 3 { t0 } else { t0 + chrono::Duration::hours(2) + chrono::Duration::seconds(1) }
            }
        };
        let started = std::time::Instant::now();
        let (fire, slot_reads) = bridge.wait_until_halt_instant_counting("s1", &wake_at, Some(&id), wake, chunk, &clock).await;
        assert!(fire, "the instant passed with the slot still ours: fire");
        // Three chunk waits (one per `t0` read), then the fourth read sees the
        // jump and the wait ends: the clock is consulted every chunk, the slot
        // was READ (successfully) after each wait, and nothing waited anywhere
        // near the two hours a single sleep would have taken.
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 4, "one clock read per chunk, then the jump");
        assert_eq!(slot_reads, 3, "the slot was read after every chunk, and every read succeeded");
        assert!(started.elapsed() < std::time::Duration::from_secs(30), "chunked waits of {chunk:?}, not two hours");
        // Replaced mid-wait: the slot holds another instant → `false`, at the
        // first read.
        let other = (wake + chrono::Duration::minutes(5)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        storage.declare_temporary_session_halt("s1", "hands", "CI again", &other).await.unwrap();
        let steady = || t0;
        assert_eq!(
            bridge.wait_until_halt_instant_counting("s1", &wake_at, Some(&id), wake, chunk, &steady).await,
            (false, 1),
            "replaced: no fire"
        );
        // A read error is not a replacement: the wait goes on, with no read
        // succeeding, until the clock passes the instant.
        let id = storage.declare_temporary_session_halt_stamped("s1", "hands", "CI", &wake_at).await.unwrap().unwrap();
        storage.pool().close().await;
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let clock = move || {
            let n = reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n < 2 { t0 } else { wake }
        };
        assert_eq!(
            bridge.wait_until_halt_instant_counting("s1", &wake_at, Some(&id), wake, chunk, &clock).await,
            (true, 0),
            "errors logged, then fired on time"
        );
    }

    /// The timer's wait is chunked on the WALL clock (EYES S8/P13): a halt an
    /// hour out waits a minute at a time and recomputes from `Utc::now()`, so a
    /// Mac that slept mid-halt wakes the session at most one chunk late rather
    /// than the whole sleep late; the last chunk is the exact remainder; a
    /// passed instant means fire now.
    #[test]
    fn a_temporary_halts_wait_is_chunked_on_the_wall_clock() {
        use chrono::TimeZone;
        let now = chrono::Utc.with_ymd_and_hms(2026, 10, 12, 8, 0, 0).unwrap();
        let hour = now + chrono::Duration::hours(1);
        assert_eq!(halt_wait_chunk(now, hour, HALT_WAIT_CHUNK), Some(HALT_WAIT_CHUNK));
        assert_eq!(halt_wait_chunk(now, now + chrono::Duration::seconds(90), HALT_WAIT_CHUNK), Some(HALT_WAIT_CHUNK));
        assert_eq!(
            halt_wait_chunk(now, now + chrono::Duration::seconds(25), HALT_WAIT_CHUNK),
            Some(std::time::Duration::from_secs(25)),
            "the last chunk is the remainder"
        );
        assert_eq!(halt_wait_chunk(now, now, HALT_WAIT_CHUNK), None, "due now: fire");
        assert_eq!(halt_wait_chunk(now, now - chrono::Duration::minutes(30), HALT_WAIT_CHUNK), None, "overdue (the Mac slept): fire");
        assert_eq!(HALT_WAIT_CHUNK, std::time::Duration::from_secs(60));
        let due = "2026-10-12T08:00:00.000Z";
        for at in ["2026-10-12T07:59:59.000Z", due, "2026-10-12T08:01:00.000Z"] {
            assert_eq!(wake_timing(due, at), format!("woke {at}"));
        }
        let late = "2026-10-12T08:01:00.001Z";
        assert_eq!(wake_timing(due, late), format!("scheduled for {due}, woke {late}, 60.001 seconds late"));
        assert_eq!(wake_timing("unknown", late), format!("woke {late}"));
    }

    #[tokio::test]
    async fn a_temporary_halt_replaced_or_released_before_its_instant_does_not_wake() {
        use crate::core::sequencer::SequencerCommand;
        use std::sync::atomic::AtomicBool;
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage.ensure_session_roster("s1", 2).await.unwrap();
        bridge
            .register_session_awaiting("s1".into(), Arc::new(AtomicBool::new(false)))
            .await;
        let (tx, mut rx) = fake_ring(&bridge, 16);
        bridge.register_session_sequencer("s1".into(), tx).await;

        // Replaced: an ordinary halt declared over the temporary one owns the
        // slot; the old timer finds a different slot and does nothing.
        bridge
            .mark_temporary_halt("s1".into(), "hands".into(), "CI".into(), std::time::Duration::from_millis(150))
            .await;
        bridge.mark_awaiting_user("s1".into(), "hands".into(), "plain halt, yours".into()).await;
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let (_, reason, _) = storage.session_halt("s1").await.unwrap().expect("the ordinary halt stands");
        assert_eq!(reason, "plain halt, yours");
        assert!(storage.session_halt_wake_at("s1").await.unwrap().is_none());
        while let Ok(cmd) = rx.try_recv() {
            assert!(!matches!(cmd, SequencerCommand::UserMessage { .. }), "no wake: {cmd:?}");
        }

        // Released by the user before the instant: the slot is empty when the
        // timer fires — nothing happens.
        storage.clear_session_halt("s1").await.unwrap();
        bridge
            .mark_temporary_halt("s1".into(), "hands".into(), "CI again".into(), std::time::Duration::from_millis(150))
            .await;
        storage.clear_session_halt("s1").await.unwrap(); // the user's message, in effect
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(storage.session_halt("s1").await.unwrap().is_none());
        while let Ok(cmd) = rx.try_recv() {
            assert!(!matches!(cmd, SequencerCommand::UserMessage { .. }), "no wake after a release: {cmd:?}");
        }
        let rows = storage.messages_for_session("s1", None).await.unwrap();
        assert!(
            !rows.iter().any(|m| m.content.contains("temporary halt ended")),
            "no wake row was posted"
        );
    }

    /// #198 / EYES plan review: a temporary halt's timer wakes only the halt
    /// it was armed for, by id. A newer halt with the SAME instant (two
    /// participants limited in one provider window) is not the first timer's
    /// to release; two timers for one halt (a ring re-registration re-arms
    /// while the first still runs) wake it once; a slot released between the
    /// instant and the fire wakes nobody.
    #[tokio::test]
    async fn a_temporary_halts_wake_is_fenced_to_its_own_halt_id() {
        use crate::core::sequencer::SequencerCommand;
        use std::sync::atomic::AtomicBool;
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage.ensure_session_roster("s1", 2).await.unwrap();
        let eyes_id = storage.participant_by_slug("s1", "eyes").await.unwrap().unwrap().id;
        bridge.register_session_awaiting("s1".into(), Arc::new(AtomicBool::new(false))).await;
        let (tx, mut rx) = fake_ring(&bridge, 32);
        bridge.register_session_sequencer("s1".into(), tx).await;
        let wakes = |rx: &mut tokio::sync::mpsc::Receiver<SequencerCommand>| {
            let mut out = Vec::new();
            while let Ok(cmd) = rx.try_recv() {
                if let SequencerCommand::UserMessage { mentions, .. } = cmd {
                    out.push(mentions);
                }
            }
            out
        };
        let ended = |rows: &[crate::storage::Message]| {
            rows.iter().filter(|m| m.content.contains("temporary halt ended")).map(|m| m.content.clone()).collect::<Vec<_>>()
        };

        // The same instant, a newer halt by another declarer: one wake, eyes's.
        let at = chrono::Utc::now() + chrono::Duration::milliseconds(300);
        let first = bridge.declare_temporary_halt_at("s1".into(), "hands".into(), "limit A".into(), at).await.unwrap();
        let second = bridge.declare_temporary_halt_at("s1".into(), "eyes".into(), "limit B".into(), at).await.unwrap();
        assert_ne!(first, second);
        tokio::time::sleep(std::time::Duration::from_millis(900)).await;
        assert_eq!(wakes(&mut rx), vec![vec![eyes_id]], "only the standing halt's declarer is woken");
        let rows = storage.messages_for_session("s1", None).await.unwrap();
        let rows = ended(&rows);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].contains("limit B") && rows[0].contains("eyes takes the next turn"), "{rows:?}");

        // Two timers for one halt: the declaration's own and a re-arm.
        let at = chrono::Utc::now() + chrono::Duration::milliseconds(300);
        bridge.declare_temporary_halt_at("s1".into(), "eyes".into(), "limit C".into(), at).await.unwrap();
        bridge.rearm_temporary_halt_for("s1").await;
        tokio::time::sleep(std::time::Duration::from_millis(900)).await;
        assert_eq!(wakes(&mut rx).len(), 1, "one halt, one wake");
        let rows = storage.messages_for_session("s1", None).await.unwrap();
        assert_eq!(ended(&rows).iter().filter(|r| r.contains("limit C")).count(), 1);

        // Released between the instant and the fire: nothing.
        let at = chrono::Utc::now() - chrono::Duration::seconds(1);
        let wake_at = at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let id = storage.declare_temporary_session_halt_stamped("s1", "eyes", "limit D", &wake_at).await.unwrap().unwrap();
        storage.clear_session_halt("s1").await.unwrap();
        bridge.fire_temporary_halt("s1", "eyes", &wake_at, Some(&id)).await;
        assert!(wakes(&mut rx).is_empty());
        let rows = storage.messages_for_session("s1", None).await.unwrap();
        assert!(!ended(&rows).iter().any(|r| r.contains("limit D")));
        assert!(!bridge.halt_handoff_in_flight("s1"), "a fire that cleared nothing leaves no handoff");

        // A timer with no id (armed for a halt an older build wrote) never
        // wakes a stamped halt that replaced it at the same instant (EYES
        // `1a492129`)…
        let hands_id = storage.participant_by_slug("s1", "hands").await.unwrap().unwrap().id;
        let at = chrono::Utc::now() - chrono::Duration::seconds(1);
        let wake_at = at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        storage.declare_temporary_session_halt_stamped("s1", "hands", "legacy E", &wake_at).await.unwrap().unwrap();
        sqlx::query("UPDATE sessions SET halt_id = NULL WHERE id = 's1'").execute(storage.pool()).await.unwrap();
        let replacement = storage.declare_temporary_session_halt_stamped("s1", "eyes", "limit F", &wake_at).await.unwrap().unwrap();
        bridge.fire_temporary_halt("s1", "hands", &wake_at, None).await;
        assert_eq!(storage.session_halt_id("s1").await.unwrap().as_deref(), Some(replacement.as_str()), "F stands");
        assert!(wakes(&mut rx).is_empty(), "nobody is woken");
        // …and still wakes the legacy halt it was armed for.
        storage.clear_session_halt("s1").await.unwrap();
        storage.declare_temporary_session_halt_stamped("s1", "hands", "legacy G", &wake_at).await.unwrap().unwrap();
        sqlx::query("UPDATE sessions SET halt_id = NULL WHERE id = 's1'").execute(storage.pool()).await.unwrap();
        bridge.fire_temporary_halt("s1", "hands", &wake_at, None).await;
        assert!(storage.session_halt("s1").await.unwrap().is_none(), "the legacy halt is woken");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(wakes(&mut rx), vec![vec![hands_id]]);
    }

    /// #198, Pause and closed: a user-Paused session's due provider-limit
    /// halt does not wake (the Pause is the user's); a closed session gets no
    /// halt at all; a retired incarnation declares nothing.
    #[tokio::test]
    async fn a_provider_limit_resume_skips_a_paused_or_closed_session() {
        use crate::core::sequencer::SequencerCommand;
        use std::sync::atomic::AtomicBool;
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage.ensure_session_roster("s1", 2).await.unwrap();
        bridge.register_session_awaiting("s1".into(), Arc::new(AtomicBool::new(false))).await;
        let tracker = crate::core::ActivityTracker::new(
            "s1", Arc::new(AtomicBool::new(false)), Arc::clone(&bridge), vec!["hands".into(), "eyes".into()]);
        bridge.register_session_activity("s1".into(), Arc::downgrade(&tracker)).await;
        let (tx, mut rx) = fake_ring(&bridge, 16);
        bridge.register_session_sequencer("s1".into(), tx).await;
        let incarnation = crate::agents::incarnation::Incarnation::new();
        tracker.set_paused(true);
        let due = chrono::Utc::now() - chrono::Duration::seconds(1);
        let id = bridge
            .mark_temporary_halt_at_for_incarnation("s1".into(), "hands".into(), "⚠ Provider limit: \"x\"".into(), due, &incarnation)
            .await;
        assert!(id.is_some());
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(storage.session_halt_id("s1").await.unwrap(), id, "paused: the halt stands");
        while let Ok(cmd) = rx.try_recv() {
            assert!(!matches!(cmd, SequencerCommand::UserMessage { .. }), "no wake while paused: {cmd:?}");
        }
        // Closed: nothing is declared.
        storage.create_session("s2", "t", None).await.unwrap();
        storage.close_session("s2", false).await.unwrap();
        let none = bridge
            .mark_temporary_halt_at_for_incarnation("s2".into(), "hands".into(), "⚠ Provider limit: \"x\"".into(), due, &incarnation)
            .await;
        assert!(none.is_none() && storage.session_halt("s2").await.unwrap().is_none(), "a closed session gets no halt");
        // A retired incarnation declares nothing.
        tracker.set_paused(false);
        storage.clear_session_halt("s1").await.unwrap();
        let retired = crate::agents::incarnation::Incarnation::new();
        retired.retire().await;
        let none = bridge
            .mark_temporary_halt_at_for_incarnation("s1".into(), "hands".into(), "⚠ Provider limit: \"x\"".into(), due, &retired)
            .await;
        assert!(none.is_none() && storage.session_halt("s1").await.unwrap().is_none());
    }

    /// The ring owns the release (EYES `3078b766`): until a ring answers
    /// `Released`, the halt stands. A ring that is gone (its receiver
    /// dropped), or that ends before answering, leaves the halt and its
    /// instant in the slot, with no row and no handoff, for the ring that
    /// registers next; a ring that defers is asked again and then releases.
    /// Handoffs are owned: one owner ending its own leaves another's standing
    /// (EYES `62f3d768`).
    #[tokio::test]
    async fn a_temporary_halts_wake_stands_until_a_ring_releases_it() {
        use crate::core::sequencer::SequencerCommand;
        use std::sync::atomic::AtomicBool;
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage.ensure_session_roster("s1", 2).await.unwrap();
        bridge.register_session_awaiting("s1".into(), Arc::new(AtomicBool::new(false))).await;
        let at = chrono::Utc::now() - chrono::Duration::seconds(1);
        let wake_at = at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let id = storage.declare_temporary_session_halt_stamped("s1", "hands", "CI", &wake_at).await.unwrap().unwrap();
        let ended = |rows: &[crate::storage::Message]| rows.iter().any(|m| m.content.contains("temporary halt ended"));

        // A ring whose receiver is gone: the send fails, the halt stands.
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        drop(rx);
        bridge.register_session_sequencer("s1".into(), tx).await;
        bridge.fire_temporary_halt("s1", "hands", &wake_at, Some(&id)).await;
        assert_eq!(storage.session_halt_id("s1").await.unwrap().as_deref(), Some(id.as_str()), "the halt stands");
        assert_eq!(storage.session_halt_wake_at("s1").await.unwrap().as_deref(), Some(wake_at.as_str()));
        assert!(!ended(&storage.messages_for_session("s1", None).await.unwrap()));
        assert!(!bridge.halt_handoff_in_flight("s1"));

        // A ring that takes the command and ends without answering: the same.
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        bridge.register_session_sequencer("s1".into(), tx).await;
        let drop_it = tokio::spawn(async move {
            while let Some(cmd) = rx.recv().await {
                if matches!(cmd, SequencerCommand::HaltWake { .. }) {
                    return; // the reply sender drops with it
                }
            }
        });
        bridge.fire_temporary_halt("s1", "hands", &wake_at, Some(&id)).await;
        drop_it.await.unwrap();
        assert_eq!(storage.session_halt_id("s1").await.unwrap().as_deref(), Some(id.as_str()), "the halt stands");
        assert!(!ended(&storage.messages_for_session("s1", None).await.unwrap()));

        // A ring that defers once, then releases.
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        bridge.register_session_sequencer("s1".into(), tx).await;
        let ring = {
            let bridge = Arc::clone(&bridge);
            tokio::spawn(async move {
                let mut asked = 0;
                while let Some(cmd) = rx.recv().await {
                    if let SequencerCommand::HaltWake { halt_id, wake_at, agent, reply } = cmd {
                        asked += 1;
                        if asked == 1 {
                            let _ = reply.send(HaltWakeOutcome::Deferred("a live turn"));
                            continue;
                        }
                        let (token, _) = bridge.release_temporary_halt("s1", &agent, &wake_at, halt_id.as_deref()).await.unwrap();
                        let _ = reply.send(HaltWakeOutcome::Released);
                        bridge.end_halt_handoff("s1", token);
                        return asked;
                    }
                }
                asked
            })
        };
        bridge.fire_temporary_halt("s1", "hands", &wake_at, Some(&id)).await;
        assert_eq!(ring.await.unwrap(), 2, "asked again after the deferral");
        assert!(storage.session_halt("s1").await.unwrap().is_none(), "released by the ring");
        assert!(ended(&storage.messages_for_session("s1", None).await.unwrap()));

        // Owned handoffs.
        let a = bridge.begin_halt_handoff("s1");
        let b = bridge.begin_halt_handoff("s1");
        bridge.end_halt_handoff("s1", b);
        assert!(bridge.halt_handoff_in_flight("s1"), "another owner's ending leaves this one");
        bridge.end_halt_handoff("s1", a);
        assert!(!bridge.halt_handoff_in_flight("s1"));
    }

    #[tokio::test]
    async fn a_temporary_halt_does_not_wake_behind_an_open_gate_or_without_a_ring() {
        use crate::core::sequencer::SequencerCommand;
        use std::sync::atomic::AtomicBool;
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage.ensure_session_roster("s1", 2).await.unwrap();
        bridge
            .register_session_awaiting("s1".into(), Arc::new(AtomicBool::new(false)))
            .await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        bridge.register_session_sequencer("s1".into(), tx).await;
        // A gate is pending (a parked Tool-Gate command).
        bridge
            .ask_user_choice_inner(
                "s1".into(),
                "hands".into(),
                "Run gated command?".into(),
                vec!["Approve".into(), "Reject".into()],
                Some(super::super::ApprovalContext {
                    kind: crate::policy::ViolationKind::ToolBlocklist,
                    action: "rm -rf build".into(),
                    detail: None,
                    command: None,
                }),
                None,
                false,
                true,
            )
            .await
            .unwrap();
        bridge
            .mark_temporary_halt("s1".into(), "hands".into(), "CI".into(), std::time::Duration::from_millis(100))
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        // Expired behind the gate: the halt stands (the wake is deferred; it
        // re-checks every 30 s, past this test's patience).
        assert!(storage.session_halt("s1").await.unwrap().is_some(), "the halt stands behind an open gate");
        while let Ok(cmd) = rx.try_recv() {
            assert!(!matches!(cmd, SequencerCommand::UserMessage { .. }), "no wake behind a gate: {cmd:?}");
        }

        // No ring at all (a closed / not-yet-respawned session): the halt
        // stands for the ring that comes up.
        let b2 = SignalingBridge::new();
        let s2 = crate::storage::Storage::memory().await.unwrap();
        b2.set_storage(s2.clone()).await;
        s2.create_session("s9", "t", None).await.unwrap();
        b2.register_session_awaiting("s9".into(), Arc::new(AtomicBool::new(false))).await;
        b2.mark_temporary_halt("s9".into(), "hands".into(), "deploy".into(), std::time::Duration::from_millis(100))
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
        assert!(s2.session_halt("s9").await.unwrap().is_some(), "no ring, no wake — the halt stands");
        assert!(s2.session_halt_wake_at("s9").await.unwrap().is_some());
        // …and registering a ring re-arms it: a past instant fires now.
        let (tx9, mut rx9) = fake_ring(&b2, 8);
        b2.register_session_sequencer("s9".into(), tx9).await;
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(s2.session_halt("s9").await.unwrap().is_none(), "the ring that came up took the wake");
        assert!(matches!(rx9.try_recv(), Ok(SequencerCommand::UserMessage { .. })));
    }

    /// **The dc99564c wire, end to end** (round 13): a gate answered through
    /// `AppState::resolve_choice` on an idle ring — the real path, stub
    /// subprocesses only — with the halt slot read back from storage after.
    /// Three rows of the 12951cc3 table:
    ///   host-declared halt + gate  → released AND slot NULL (release ⇒ clear);
    ///   agent-declared halt + gate → command path runs, but NO release, slot
    ///                                and awaiting flag stand ("halt wins");
    ///   agent-declared halt + question → a user response releases + clears.
    /// Deleting the clear inside `user_responded`, the suppression predicate,
    /// or the release itself each reddens a different assertion here.
    #[tokio::test]
    async fn a_gate_answer_clears_a_host_halt_and_leaves_an_agents_standing() {
        use crate::core::sequencer::SequencerCommand;
        use std::sync::atomic::Ordering;
        /// `ask_user_choice_inner` returns the parked ACK the agent reads —
        /// `{"choice_id":"…","status":"parked"}` — not the bare id.
        fn cid(ack: &str) -> String {
            serde_json::from_str::<serde_json::Value>(ack).unwrap()["choice_id"]
                .as_str()
                .unwrap()
                .to_string()
        }
        let storage = crate::storage::Storage::memory().await.unwrap();
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        let server = crate::signaling::start_signaling_server(Arc::clone(&bridge))
            .await
            .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let state = crate::core::AppState::new(
            crate::paths::Paths::for_data_dir(tmp.path().to_path_buf()),
            storage.clone(),
            server,
        )
        .await;

        let park_gate = |sid: &str| {
            let bridge = Arc::clone(&bridge);
            let sid = sid.to_string();
            async move {
                bridge
                    .ask_user_choice_inner(
                        sid,
                        "hands".into(),
                        "Run gated command?".into(),
                        vec!["Approve".into(), "Reject".into()],
                        Some(super::super::ApprovalContext {
                            kind: crate::policy::ViolationKind::ToolBlocklist,
                            action: "echo hi".into(),
                            detail: None,
                            command: None,
                        }),
                        None,
                        false,
                        true,
                    )
                    .await
                    .unwrap()
            }
        };
        // (park_gate returns the raw ack; every use goes through `cid`.)

        // --- Row 1: host halt (consensus et al.) + gate → release AND clear.
        storage.create_session("s1", "t", None).await.unwrap();
        let (h1, _stdin1) = crate::core::session::stub_session_for_tests("s1", &bridge).await;
        let awaiting1 = Arc::clone(&h1.awaiting);
        bridge.register_session_awaiting("s1".into(), Arc::clone(&awaiting1)).await;
        let (tx1, mut rx1) = tokio::sync::mpsc::channel(16);
        bridge.register_session_sequencer("s1".into(), tx1).await;
        state.sessions.lock().await.insert("s1".into(), h1);
        let gate1 = cid(&park_gate("s1").await);
        bridge.declare_host_halt("s1", "All-pass yield".into()).await;
        awaiting1.store(true, Ordering::Release);
        state.resolve_choice(&gate1, "Approve".into(), false).await.unwrap();
        assert!(
            storage.session_halt("s1").await.unwrap().is_none(),
            "a host halt is cleared by the gate answer's release (release ⇒ clear)"
        );
        let mut released = 0;
        while let Ok(cmd) = rx1.try_recv() {
            match cmd {
                SequencerCommand::GateResolved { resume: true, .. } => released += 1,
                SequencerCommand::UserMessage { .. } => panic!("a gate must not get a second release"),
                _ => {}
            }
        }
        // The gate handler continues from the anchor (pinned by the sequencer
        // tests); AppState no longer sends a second, racy UserMessage.
        assert_eq!(released, 1, "the idle ring receives one gate transition");
        assert!(!awaiting1.load(Ordering::Acquire), "the awaiting flag cleared");

        // --- Row 2: AGENT halt + gate → suppressed ("halt wins", 12951cc3).
        storage.create_session("s2", "t", None).await.unwrap();
        let (h2, _stdin2) = crate::core::session::stub_session_for_tests("s2", &bridge).await;
        let awaiting2 = Arc::clone(&h2.awaiting);
        bridge.register_session_awaiting("s2".into(), Arc::clone(&awaiting2)).await;
        let (tx2, mut rx2) = tokio::sync::mpsc::channel(16);
        bridge.register_session_sequencer("s2".into(), tx2).await;
        state.sessions.lock().await.insert("s2".into(), h2);
        let gate2 = cid(&park_gate("s2").await);
        storage
            .declare_session_halt("s2", "hands", "recap: waiting on you")
            .await
            .unwrap();
        awaiting2.store(true, Ordering::Release);
        state.resolve_choice(&gate2, "Approve".into(), false).await.unwrap();
        let halt = storage.session_halt("s2").await.unwrap();
        assert_eq!(
            halt.as_ref().map(|(by, _, _)| by.as_str()),
            Some("hands"),
            "the agent's halt slot stands: {halt:?}"
        );
        while let Ok(cmd) = rx2.try_recv() {
            assert!(
                !matches!(cmd, SequencerCommand::UserMessage { .. } | SequencerCommand::GateResolved { resume: true, .. }),
                "no release under an agent's halt: {cmd:?}"
            );
        }
        assert!(
            awaiting2.load(Ordering::Acquire),
            "the awaiting flag stands too — banner and input state stay true"
        );

        // --- Row 3: the same agent halt + a QUESTION → a user response, as ever.
        let q = bridge
            .ask_user_choice_inner(
                "s2".into(),
                "hands".into(),
                "Which way?".into(),
                vec!["a".into(), "b".into()],
                None,
                None,
                false,
                false,
            )
            .await
            .unwrap();
        let q = cid(&q);
        state.resolve_choice(&q, "a".into(), false).await.unwrap();
        assert!(
            storage.session_halt("s2").await.unwrap().is_none(),
            "answering a question is a user response — it clears the halt"
        );
        let mut released2 = false;
        while let Ok(cmd) = rx2.try_recv() {
            if matches!(cmd, SequencerCommand::UserMessage { .. }) {
                released2 = true;
            }
        }
        assert!(released2, "and releases the ring");
    }

    /// A session with no ring registered must not panic or block — the bridge is
    /// shared with tests and with sessions torn down mid-flight.
    #[tokio::test]
    async fn parking_a_question_without_a_ring_is_a_silent_no_op() {
        use std::sync::atomic::AtomicBool;
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        bridge
            .register_session_awaiting("s1".into(), Arc::new(AtomicBool::new(false)))
            .await;
        // No `register_session_sequencer`.
        bridge
            .mark_awaiting_user("s1".into(), "hands".into(), "blocked".into())
            .await;
    }

    #[tokio::test]
    async fn ask_user_choice_parks_and_returns_immediately() {
        // ask_user_choice is non-blocking: it parks the question and returns a
        // `{status:"parked", choice_id}` ack right away — it does NOT wait for
        // the user, and (rc3 D35) it halts NOTHING: no awaiting flag, no ring
        // command — the assertions below check exactly that. The pick is
        // delivered later out-of-band.
        use std::sync::atomic::{AtomicBool, Ordering};
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        let flag = Arc::new(AtomicBool::new(false));
        bridge
            .register_session_awaiting("s1".into(), Arc::clone(&flag))
            .await;

        let mut sub = bridge.subscribe();
        // Inline (not spawned): returns immediately with the parked ack.
        let ack = bridge
            .ask_user_choice(
                "s1".into(),
                "hands".into(),
                "pick".into(),
                vec!["Yes".into(), "No".into()],
            )
            .await
            .unwrap();
        assert!(ack.contains("\"status\":\"parked\""), "ack: {ack}");
        assert!(ack.contains("choice_id"), "ack: {ack}");
        // rc3 D35: a parked QUESTION sets nothing — no awaiting flag, no ring
        // command. The session keeps working; only the row exists.
        assert!(
            !flag.load(Ordering::Acquire),
            "a parked question must not flag the session as awaiting"
        );

        let choice_id = loop {
            match sub.recv().await.unwrap() {
                SignalingEvent::PendingChoice(p) => break p.choice_id,
                _ => continue,
            }
        };

        // The parked oneshot's rx dropped when ask returned, so resolve lands via
        // the OOB path: a synthetic user message + awaiting cleared.
        let outcome = bridge.resolve_choice(&choice_id, "Yes".into()).await.unwrap();
        match outcome {
            ResolveOutcome::DeliveredOutOfBand { session_id, body, .. } => {
                assert_eq!(session_id, "s1");
                assert!(
                    body.contains("Picked: Yes"),
                    "body: {body}"
                );
            }
            other => panic!("non-blocking ask should resolve via OOB, got {other:?}"),
        }
        assert!(
            !flag.load(Ordering::Acquire),
            "resolve must clear the awaiting halt so the session resumes"
        );
        let msgs = storage.messages_for_session("s1", None).await.unwrap();
        assert!(msgs
            .iter()
            .any(|m| m.content.starts_with("Tray answer ") && m.content.contains("Picked: Yes")));
        // The answer is recorded as the user's own words — the pick with its
        // question, tied to the row — for the put-back after a compaction (B1d).
        let words = storage.user_words("s1", 64 * 1024).await.unwrap();
        assert_eq!(words.len(), 1, "{words:?}");
        assert_eq!(words[0].text, "Q: pick → Picked: Yes");
    }

    #[tokio::test]
    async fn the_oob_answer_records_the_phase_it_will_be_delivered_with() {
        // B5 Task 2 moved the phase lookup here from `CoreAppState::resolve_choice`,
        // which used to prepend `[PHASE: X]` to the wire AFTER this row was
        // written — so the row said one thing and the agent read another.
        //
        // The wire must be unchanged: `[PHASE: Plan]\n<replay body>`, exactly
        // what `with_phase_envelope(phase, body)` produced downstream before.
        use crate::core::ipav::{IpavPhase, IpavState};
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        let ipav = Arc::new(tokio::sync::Mutex::new(IpavState::default()));
        ipav.lock().await.advance(IpavPhase::Plan);
        bridge
            .register_session_phase("s1".into(), Arc::downgrade(&ipav))
            .await;
        storage
            .insert_tray_entry(
                "s1",
                "cid-phase",
                "hands",
                crate::storage::QuestionKind::Choice,
                "Pick something?",
                Some(&["A".to_string(), "B".to_string()]),
                None,
                None,
            )
            .await
            .unwrap();

        let outcome = bridge.resolve_choice("cid-phase", "A".into()).await.unwrap();
        let ResolveOutcome::DeliveredOutOfBand { body, receipt, .. } = outcome else {
            panic!("expected the OOB fallback path");
        };
        let receipt = receipt.expect("storage is wired, so the answer became a row");
        assert_eq!(receipt.body(), body, "the receipt is for THIS answer");
        assert_eq!(
            crate::storage::untimed_wire(&receipt.wire()),
            format!("[user] [PHASE: Plan]\n{body}")
        );

        // Dropping the session's IPAV state (its handle is gone, but nothing
        // called `unregister_session`) leaves a dead `Weak`. That is the honest
        // degradation: no phase is known, so the row records — and the agent
        // would read — an untagged body rather than a phase the session may
        // have left. The unregister path is covered separately, in `mod.rs`.
        drop(ipav);
        storage
            .insert_tray_entry(
                "s1",
                "cid-closed",
                "hands",
                crate::storage::QuestionKind::Choice,
                "Pick again?",
                Some(&["A".to_string()]),
                None,
                None,
            )
            .await
            .unwrap();
        let outcome = bridge.resolve_choice("cid-closed", "A".into()).await.unwrap();
        let ResolveOutcome::DeliveredOutOfBand { body, receipt, .. } = outcome else {
            panic!("expected the OOB fallback path");
        };
        // No phase to envelope (the session's IPAV state is gone), so the wire
        // is the body plus the speaker and nothing else — rc3 D23.
        assert_eq!(crate::storage::untimed_wire(&receipt.unwrap().wire()), format!("[user] {body}"));
    }

    #[tokio::test]
    async fn repeat_halt_with_no_user_reply_reports_the_prior() {
        // The treadmill the post-batch study found: three halts in a row
        // restating one unchanged state, blocking the session each time. A
        // still-pending halt row means the user hasn't replied (user input
        // clears halts), so the second yield is a repeat.
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();

        let first = bridge
            .mark_awaiting_user("s1".into(), "hands".into(), "temp.md ready, awaiting go".into())
            .await;
        assert!(first.is_none(), "the first yield has no prior halt");

        let second = bridge
            .mark_awaiting_user("s1".into(), "hands".into(), "temp.md still ready".into())
            .await;
        assert_eq!(
            second.as_deref(),
            Some("temp.md ready, awaiting go"),
            "a second yield with no user reply must surface the earlier one"
        );
    }

    /// Feedback #144: re-declaring an EXTERNAL wait is the documented pattern
    /// — "re-declare if the wait continues", "a background task may re-declare
    /// a fresher halt" — not the treadmill the note is for. No prior is
    /// reported when the new halt is temporary or the standing one is; a
    /// plain halt over a plain halt still reports, and the temporary-ness is
    /// read from the stored wake instant, never from the reason's words.
    #[tokio::test]
    async fn re_declaring_a_temporary_halt_is_not_a_repeat() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        let hour = std::time::Duration::from_secs(3600);

        // temporary → temporary (a background task re-invoked the declarer).
        assert!(bridge.mark_temporary_halt("s1".into(), "hands".into(), "waiting on CI".into(), hour).await.is_none());
        assert!(
            bridge.mark_temporary_halt("s1".into(), "hands".into(), "still waiting on CI; telegram 44 received".into(), hour).await.is_none(),
            "a refreshed external wait is not a repeat"
        );
        // temporary → plain: the wait is over, the floor is the user's.
        assert!(
            bridge.mark_awaiting_user("s1".into(), "hands".into(), "CI is red; your call".into()).await.is_none(),
            "a plain halt over a temporary one is a new state, not a repeat"
        );
        // plain → plain: the treadmill, still reported.
        assert_eq!(
            bridge.mark_awaiting_user("s1".into(), "hands".into(), "CI is still red".into()).await.as_deref(),
            Some("CI is red; your call")
        );
        // plain → temporary: starting an external wait over a plain halt is
        // not restating it either.
        assert!(bridge.mark_temporary_halt("s1".into(), "hands".into(), "re-running CI".into(), hour).await.is_none());
    }

    /// **A question is withdrawn by the participant that parked it, and by
    /// nobody else** (A4).
    ///
    /// `withdraw_question` took a `choice_id` and nothing else, so any
    /// participant could clear any other's question out of the user's tray —
    /// including a review-only one, which has no way to ask a question of its
    /// own and therefore no reason to be retracting one.
    ///
    /// Scoping is not gating: WHO may call the tool is a capability question and
    /// the parity oracle says that one is the user's. This is about WHICH ROW a
    /// caller may act on, which was never expressed anywhere.
    #[tokio::test]
    async fn a_question_is_only_withdrawable_by_its_asker() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage
            .insert_tray_entry(
                "s1",
                "q-1",
                "hands",
                crate::storage::QuestionKind::Choice,
                "Which batch next?",
                Some(&["one".to_string(), "two".to_string()]),
                None,
                None,
            )
            .await
            .unwrap();

        assert!(
            !bridge.withdraw_question("q-1", Some("eyes")).await,
            "a peer cleared a question it did not park"
        );
        let still_there = storage.get_tray_entry("q-1").await.unwrap().unwrap();
        assert_eq!(still_there.status, "pending", "and the row survived");
        // Round 9: the refusal is reported as WHAT it is — the row is pending
        // and someone else's — not as "not pending".
        assert_eq!(
            bridge.withdraw_question_for("q-1", Some("eyes")).await,
            Withdrawal::NotYours
        );
        assert_eq!(
            bridge.withdraw_question_for("nope", Some("eyes")).await,
            Withdrawal::NotPending
        );

        assert!(
            bridge.withdraw_question("q-1", Some("hands")).await,
            "the asker withdraws its own"
        );
        assert_eq!(
            storage.get_tray_entry("q-1").await.unwrap().unwrap().status,
            "withdrawn"
        );
    }

    /// Round 12: a withdrawal tells the UI. The auto-supersede and explicit
    /// supersede paths both emit `ChoiceResolved` for the retired row; the
    /// withdraw path (the agent's `withdraw_question` AND the user's Discard
    /// button → `discard_choice`) emitted nothing, so the bell count and the
    /// dashboard badges — which refresh on `session:choice_resolved` — stayed
    /// stale until some other tray event or the resync sweep.
    #[tokio::test]
    async fn a_withdrawal_emits_choice_resolved_for_the_ui() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage
            .insert_tray_entry(
                "s1",
                "q-9",
                "hands",
                crate::storage::QuestionKind::Choice,
                "Which batch next?",
                Some(&["one".to_string(), "two".to_string()]),
                None,
                None,
            )
            .await
            .unwrap();
        let mut sub = bridge.subscribe();
        // The user's Discard path passes no asker.
        assert_eq!(bridge.withdraw_question_for("q-9", None).await, Withdrawal::Withdrawn);
        let mut saw = false;
        while let Ok(ev) = sub.try_recv() {
            if let SignalingEvent::ChoiceResolved { choice_id, picked, .. } = ev {
                assert_eq!(choice_id, "q-9");
                assert_eq!(picked, "(withdrawn)");
                saw = true;
            }
        }
        assert!(saw, "withdrawing a row must emit ChoiceResolved so the bell and badges refresh");
        // A no-op withdrawal (already gone) emits nothing.
        let mut sub = bridge.subscribe();
        assert_eq!(bridge.withdraw_question_for("q-9", None).await, Withdrawal::NotPending);
        assert!(
            !matches!(sub.try_recv(), Ok(SignalingEvent::ChoiceResolved { .. })),
            "nothing to withdraw, nothing to announce"
        );
    }

    /// **The "yours only" scoping fails CLOSED on a storage error** (round 10).
    /// The owner read used to fold `Err` into "no owner" and the withdrawal
    /// went ahead — for an ungated tool whose only control is this scoping. A
    /// real error is induced by dropping the table the read goes through; the
    /// answer is `Unverifiable`, and nothing is touched.
    #[tokio::test]
    async fn a_withdrawal_whose_owner_cannot_be_read_is_refused() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        // A parked (in-memory) row too, so a fail-open path would have had
        // something to remove.
        let _ = bridge
            .ask_user_choice("s1".into(), "hands".into(), "Which?".into(), vec!["a".into()])
            .await;
        sqlx::query("DROP TABLE session_tray")
            .execute(storage.pool())
            .await
            .unwrap();
        assert_eq!(
            bridge.withdraw_question_for("anything", Some("eyes")).await,
            Withdrawal::Unverifiable,
            "an unreadable owner refuses instead of withdrawing"
        );
        assert!(
            !bridge.pending.lock().await.is_empty(),
            "and the in-memory park was left alone"
        );
    }

    /// **A halt whose write FAILS still stops the session, and says it did not
    /// persist** — the behavioural half, on a real storage error.
    ///
    /// EYES' correction to my own claim that this could not be induced: it can.
    /// `Storage::pool()` is public and this file's tests already run raw SQL
    /// through it, so dropping the column `declare_session_halt` writes makes
    /// the UPDATE return a genuine `Err` while `messages` stays intact for the
    /// notice. That closes what the source pin cannot see — an edit that keeps
    /// the order and swallows the error.
    #[tokio::test]
    async fn a_halt_that_cannot_be_recorded_still_stops_and_says_so() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        let mut events = bridge.subscribe();

        // The one column the halt write needs, gone. Everything else — the
        // session row, `messages` and its foreign key — is untouched.
        sqlx::query("ALTER TABLE sessions DROP COLUMN halt_reason")
            .execute(storage.pool())
            .await
            .expect("the column drops");

        bridge
            .mark_awaiting_user("s1".into(), "hands".into(), "waiting on you".into())
            .await;

        // 1. The session still STOPS. An agent that asked to stop must stop,
        //    whatever storage did.
        let stopped = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                match events.recv().await {
                    Ok(SignalingEvent::AwaitingUser { reason, .. }) => return reason,
                    Ok(_) => continue,
                    Err(e) => panic!("event channel closed: {e}"),
                }
            }
        })
        .await
        .expect("the halt still raises its banner when the write fails");
        assert_eq!(stopped, "waiting on you");

        // 2. And the user is TOLD it will not survive a restart, rather than
        //    being shown a banner indistinguishable from a durable one.
        let notices: Vec<String> = storage
            .messages_for_session("s1", None)
            .await
            .unwrap()
            .into_iter()
            .map(|m| m.content)
            .filter(|c| c.contains("could not be recorded"))
            .collect();
        assert_eq!(
            notices.len(),
            1,
            "a halt that failed to persist looks exactly like one that did: {notices:?}"
        );
    }

    /// **The halt is written before it is shown, and a failed write says so.**
    ///
    /// The old order flipped the awaiting flag and stopped the ring FIRST and
    /// ignored the write's result, so a failed `declare_session_halt` produced a
    /// session that was stopped, bannered, and had no halt in storage — the
    /// banner disappeared at the next restart while the reason for it did not.
    ///
    /// The ORDER half is asserted over the source because a true write
    /// FAILURE (an `Err`) still cannot be induced from a test. The no-match
    /// case CAN be now — since round 13 the UPDATE carries `closed_at IS
    /// NULL` and reports `Ok(false)`, the REFUSAL — and that path is pinned
    /// behaviorally by `a_halt_on_a_closed_session_is_refused_entirely`
    /// below: refusal is an early return, never `recorded = false` (which
    /// would banner a session that has no halt in storage — 828147ad).
    #[test]
    fn the_halt_is_recorded_before_it_is_shown() {
        let src = include_str!("tray.rs");
        let prod = src
            .split("mod tests {")
            .next()
            .expect("a split always yields a first part");
        let body = prod
            .split("async fn emit_halt_row")
            .nth(1)
            .expect("emit_halt_row exists")
            .split("\n    /// ")
            .next()
            .expect("a split always yields a first part");
        // The stamped writer (Plan 5c-1): the slot write that also hands the
        // banner event the halt's declared-at identity — under the id minted
        // before it, so a restart link is recorded first (#190).
        let write = body
            .find("declare_session_halt_as(")
            .expect("the halt is written");
        let link = body.find("link(&minted)").expect("a restart link is recorded");
        assert!(link < write, "a restart-linked halt is linked BEFORE the slot shows it (#190)");
        let stop = body
            .find("set_session_awaiting(")
            .expect("the halt stops the session");
        assert!(
            write < stop,
            "the session is stopped and bannered before the halt is recorded — a \
             write failure then leaves a halt that vanishes at the next restart"
        );
        assert!(
            body.contains("if !recorded"),
            "a halt that could not be recorded must not look identical to one that \
             persisted"
        );
        assert!(
            body.contains("Ok(None) => {"),
            "the closed-row REFUSAL must be its own arm — folding it into \
             `recorded = false` banners a session with no halt in storage \
             (828147ad)"
        );
    }

    /// **A halt on a closed session is refused entirely** (round 13,
    /// 828147ad). F1's `closed_at IS NULL` predicate made the no-match UPDATE
    /// reachable; deriving `recorded` from a bare `Ok` then produced the
    /// runtime ghost — awaiting flipped, `AwaitingUser` emitted, the
    /// not-recorded notice SUPPRESSED — for a session that held no halt. The
    /// refusal must leave no trace: flag untouched, no event, no notice row,
    /// slot empty.
    #[tokio::test]
    async fn a_halt_on_a_closed_session_is_refused_entirely() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage.close_session("s1", false).await.unwrap();

        let awaiting = Arc::new(AtomicBool::new(false));
        bridge
            .register_session_awaiting("s1".into(), Arc::clone(&awaiting))
            .await;
        let mut events = bridge.subscribe();

        bridge
            .mark_awaiting_user("s1".into(), "hands".into(), "ghost recap".into())
            .await;

        assert!(
            storage.session_halt("s1").await.unwrap().is_none(),
            "no slot on a closed row"
        );
        assert!(
            !awaiting.load(Ordering::Acquire),
            "the awaiting flag must not flip for a refused halt"
        );
        let mut saw_awaiting = false;
        while let Ok(ev) = events.try_recv() {
            if matches!(ev, SignalingEvent::AwaitingUser { .. }) {
                saw_awaiting = true;
            }
        }
        assert!(!saw_awaiting, "no banner event for a refused halt");
        let notices = storage
            .messages_for_session("s1", None)
            .await
            .unwrap()
            .into_iter()
            .filter(|m| m.content.contains("could not be recorded"))
            .count();
        assert_eq!(notices, 0, "no false not-recorded notice either");
    }

    #[tokio::test]
    async fn halt_after_the_user_replies_is_not_a_repeat() {
        // Answering the halt row is what the user's reply does; once it's no
        // longer pending, the next yield is a fresh state and must stay silent.
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();

        bridge
            .mark_awaiting_user("s1".into(), "hands".into(), "first".into())
            .await;
        // The real path a user reply takes (core::state::broadcast), not a
        // stand-in — this is the mechanism the guard's "still pending means
        // unanswered" assumption depends on.
        let cleared = storage.clear_session_halt("s1").await.unwrap();
        assert!(cleared, "the session's halt slot should have been set");

        let after = bridge
            .mark_awaiting_user("s1".into(), "hands".into(), "second".into())
            .await;
        assert!(after.is_none(), "a yield after the user acted is not a repeat");
    }

    #[tokio::test]
    async fn repeat_halt_check_is_per_agent() {
        // Rain halting doesn't make Brian's next halt a repeat — the discipline
        // is about one agent yielding twice on its own unchanged state.
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();

        bridge
            .mark_awaiting_user("s1".into(), "eyes".into(), "eyes waits".into())
            .await;
        let hands = bridge
            .mark_awaiting_user("s1".into(), "hands".into(), "hands waits".into())
            .await;
        assert!(hands.is_none(), "another agent's halt is not this agent's repeat");
    }

    #[tokio::test]
    async fn mark_awaiting_user_broadcasts() {
        let bridge = SignalingBridge::new();
        let mut sub = bridge.subscribe();
        bridge
            .mark_awaiting_user("s1".into(), "hands".into(), "ping".into())
            .await;
        let ev = sub.recv().await.unwrap();
        assert!(
            matches!(ev, SignalingEvent::AwaitingUser { session_id, agent, reason, .. }
            if session_id == "s1" && agent == "hands" && reason == "ping")
        );
    }

    #[tokio::test]
    async fn set_session_awaiting_refreshes_registered_activity_tracker() {
        // Bug B: parking a question must reflect the awaiting flip into the
        // derived activity IMMEDIATELY (emit AwaitingUser) via the registered
        // tracker — not wait for the agent's next set_busy (the dot-lag bug).
        use std::sync::atomic::AtomicBool;
        let bridge = SignalingBridge::new();
        let awaiting = Arc::new(AtomicBool::new(false));
        bridge
            .register_session_awaiting("s1".into(), Arc::clone(&awaiting))
            .await;
        // A real tracker sharing the same awaiting flag, registered as a Weak.
        let tracker = ActivityTracker::new(
            "s1",
            Arc::clone(&awaiting),
            bridge.clone(),
            vec!["hands".into(), "eyes".into()],
        );
        bridge
            .register_session_activity("s1".into(), Arc::downgrade(&tracker))
            .await;

        let mut sub = bridge.subscribe();
        bridge
            .mark_awaiting_user("s1".into(), "hands".into(), "ping".into())
            .await;

        // refresh() fires inside set_session_awaiting (before the AwaitingUser
        // event) → a SessionActivity{awaiting_user} must be among the emitted events.
        let mut saw_activity = false;
        while let Ok(ev) = sub.try_recv() {
            if let SignalingEvent::SessionActivity {
                session_id, state, ..
            } = ev
            {
                if session_id == "s1" && state == "awaiting_user" {
                    saw_activity = true;
                }
            }
        }
        assert!(
            saw_activity,
            "set_session_awaiting must refresh the registered tracker → emit SessionActivity awaiting_user"
        );
        tracker.mark_busy_for_epoch("hands", 1);
        bridge.clear_session_awaiting("s1").await;
        let mut saw_working = false;
        while let Ok(event) = sub.try_recv() {
            saw_working |= matches!(event, SignalingEvent::SessionActivity { state, .. } if state == "busy");
        }
        assert!(saw_working, "clearing the wait must restore the working indicator immediately");
    }

    /// A session whose asker is at work: its flag, its tracker, its ring.
    async fn at_work() -> (Arc<SignalingBridge>, Storage, Arc<ActivityTracker>, tokio::sync::mpsc::Receiver<crate::core::sequencer::SequencerCommand>) {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        let awaiting = Arc::new(AtomicBool::new(false));
        bridge.register_session_awaiting("s1".into(), Arc::clone(&awaiting)).await;
        let tracker = ActivityTracker::new("s1", awaiting, bridge.clone(), vec!["hands".into(), "eyes".into()]);
        bridge.register_session_activity("s1".into(), Arc::downgrade(&tracker)).await;
        let (tx, rx) = tokio::sync::mpsc::channel(32);
        bridge.register_session_sequencer("s1".into(), tx).await;
        tracker.mark_busy_for_epoch("hands", 1);
        assert_eq!(tracker.current().as_str(), "busy");
        (bridge, storage, tracker, rx)
    }

    /// Park an approval gate; its choice id.
    async fn park_gate(bridge: &Arc<SignalingBridge>, command: &str) -> String {
        let ctx = super::super::ApprovalContext { kind: crate::policy::ViolationKind::PushGate, action: command.into(), detail: None, command: None };
        let ack = bridge
            .request_approval_inner("s1".into(), "hands".into(), format!("Allow `{command}`?"), vec!["Approve".into(), "Reject".into()], ctx, false, true)
            .await
            .unwrap();
        serde_json::from_str::<serde_json::Value>(&ack).unwrap()["choice_id"].as_str().unwrap().to_string()
    }

    /// #263: a card its asker withdrew mid-turn waits on nobody, so the
    /// session reads as the work it is at. What else keeps it waiting — a
    /// second card, a halt, the host's own included — keeps it so.
    #[tokio::test]
    async fn a_withdrawn_gate_leaves_the_session_reading_what_it_is_at() {
        let (bridge, storage, tracker, _rx) = at_work().await;
        let reads = || tracker.current().as_str();
        let (first, second) = (park_gate(&bridge, "git push one").await, park_gate(&bridge, "git push two").await);
        assert_eq!(reads(), "awaiting_user");
        assert!(bridge.withdraw_question(&first, Some("hands")).await);
        assert_eq!(reads(), "awaiting_user", "the second card is still pending");
        assert!(bridge.withdraw_question(&second, Some("hands")).await);
        assert_eq!(reads(), "busy");

        for by in ["hands", "system"] {
            let card = park_gate(&bridge, "git push three").await;
            storage.declare_session_halt("s1", by, "stopped here").await.unwrap();
            assert!(bridge.withdraw_question(&card, Some("hands")).await);
            assert_eq!(reads(), "awaiting_user", "the halt of {by} stands");
            storage.clear_session_halt("s1").await.unwrap();
            bridge.clear_session_awaiting("s1").await;
        }
        // A card replaced by the same one parked again: the new one is pending.
        let old = park_gate(&bridge, "git push four").await;
        let new = park_gate(&bridge, "git push four").await;
        assert_ne!(old, new);
        assert_eq!(reads(), "awaiting_user");
        assert!(bridge.withdraw_question(&new, Some("hands")).await);
        assert_eq!(reads(), "busy");
    }

    /// Between the rows' read and the clear, a card can arrive and an answer
    /// can land: the card keeps the session waiting, the answer stays.
    #[tokio::test]
    async fn a_card_or_an_answer_between_the_read_and_the_clear_is_kept() {
        let (bridge, _storage, tracker, _rx) = at_work().await;
        let seen = bridge.awaiting_raised("s1").await;
        let card = park_gate(&bridge, "git push now").await;
        assert!(!bridge.clear_awaiting_unless_raised("s1", seen).await);
        assert_eq!(tracker.current().as_str(), "awaiting_user");
        let seen = bridge.awaiting_raised("s1").await;
        bridge.resolve_choice(&card, "Reject".into()).await.unwrap();
        assert_eq!(tracker.current().as_str(), "busy");
        bridge.clear_awaiting_unless_raised("s1", seen).await;
        assert_eq!(tracker.current().as_str(), "busy");
        // Raised for a session with no flag yet, and still counted.
        let seen = bridge.awaiting_raised("dormant").await;
        bridge.set_session_awaiting("dormant", "hands", false).await;
        assert!(!bridge.clear_awaiting_unless_raised("dormant", seen).await);
    }

    /// A halt whose slot could not be written has no row: a card withdrawn
    /// under it must not read as nothing left to wait for.
    #[tokio::test]
    async fn an_unrecorded_halt_outlives_a_withdrawn_gate() {
        let (bridge, storage, tracker, _rx) = at_work().await;
        let card = park_gate(&bridge, "git push now").await;
        sqlx::query("CREATE TRIGGER no_halt BEFORE UPDATE OF halt_reason ON sessions BEGIN SELECT RAISE(ABORT, 'no slot'); END").execute(storage.pool()).await.unwrap();
        bridge.mark_awaiting_user("s1".into(), "hands".into(), "READY".into()).await;
        assert!(storage.session_halt("s1").await.unwrap().is_none());
        assert!(bridge.withdraw_question(&card, Some("hands")).await);
        assert_eq!(tracker.current().as_str(), "awaiting_user");
        // The user's release takes the mark along with the flag.
        bridge.clear_session_awaiting("s1").await;
        let card = park_gate(&bridge, "git push again").await;
        assert!(bridge.withdraw_question(&card, Some("hands")).await);
        assert_eq!(tracker.current().as_str(), "busy");
    }

    /// [`SignalingBridge::clear_awaiting_unless_raised`] rests on every raise
    /// of the flag being counted: nothing but `set_session_awaiting` raises it.
    #[test]
    fn only_set_session_awaiting_raises_the_flag() {
        let mut folders = vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")];
        let mut raises = Vec::new();
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()) {
                if entry.is_dir() {
                    folders.push(entry);
                } else if entry.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&entry).unwrap();
                    // A file's own tests stand at its end.
                    let shipped = text.split("#[cfg(test)]\nmod tests").next().unwrap();
                    let packed: String = shipped.split_whitespace().collect();
                    let direct = packed.matches("awaiting.store(true").count() + packed.matches("awaiting.swap(true").count();
                    let by_map = packed.matches("session_awaiting.lock()").count();
                    if direct > 0 || by_map > 0 {
                        raises.push((entry.file_name().unwrap().to_string_lossy().into_owned(), direct, by_map));
                    }
                }
            }
        }
        raises.sort();
        // `by_map`: register, clear, unregister — and here the raise, the mark of a halt with no row, the count's read, the guarded clear.
        assert_eq!(raises, [("mod.rs".to_string(), 0, 3), ("tray.rs".to_string(), 0, 4)], "a new way to the awaiting flag: does it raise it uncounted?");
    }

    #[tokio::test]
    async fn resolve_unknown_choice_errors() {
        // No storage + no parked oneshot → genuinely unknown id → error.
        let bridge = SignalingBridge::new();
        let err = bridge.resolve_choice("nope", "x".into()).await.unwrap_err();
        assert!(err.to_string().contains("no pending choice"));
    }

    #[tokio::test]
    async fn resolve_reopened_session_choice_falls_back_to_oob() {
        // #2: after close+reopen the user may answer a choice_id whose parked
        // oneshot died with the old subprocess. The durable question row still
        // exists. resolve_choice must NOT error — it reconstructs the question
        // and returns the OOB fallback so the answer reaches the live agent.
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s-reopen", "t", None).await.unwrap();
        let opts = vec!["Yes".to_string(), "No".to_string()];
        storage
            .insert_tray_entry(
                "s-reopen",
                "old-choice-id",
                "hands",
                crate::storage::QuestionKind::Choice,
                "Ship it?",
                Some(&opts),
                None,
                None,
            )
            .await
            .unwrap();

        // No parked oneshot in the in-memory map (post-reopen state).
        let outcome = bridge
            .resolve_choice("old-choice-id", "Yes".into())
            .await
            .expect("reopened-session resolve should fall back, not error");
        match outcome {
            ResolveOutcome::DeliveredOutOfBand { session_id, body, .. } => {
                assert_eq!(session_id, "s-reopen");
                assert!(body.contains("Ship it?"), "body: {body}");
                assert!(body.contains("Yes"), "body: {body}");
            }
            other => panic!("expected OOB fallback, got {other:?}"),
        }
        // OOB message persisted for the agent to read on its next turn.
        let msgs = storage
            .messages_for_session("s-reopen", None)
            .await
            .unwrap();
        assert!(msgs
            .iter()
            .any(|m| m.content.starts_with("Tray answer ") && m.content.contains("Picked: Yes")));
        // Question row marked answered so the tray clears.
        let q = storage
            .get_tray_entry("old-choice-id")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(q.status, "answered");
    }

    #[tokio::test]
    async fn resolve_choice_oob_emits_choice_resolved() {
        // Regression: the out-of-band resolve paths (agent timed out, or a
        // post-restart reopened session) must emit ChoiceResolved so the bell /
        // tray caches invalidate. The in-band path emits it via the inner ask
        // future; the OOB branches used to only persist a synthetic message
        // (MessagePersisted → agent:messages:batch, which the UI excludes from
        // tray invalidation), leaving the bell stuck on a stale count.
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s-oob", "t", None).await.unwrap();
        let opts = vec!["Yes".to_string(), "No".to_string()];
        storage
            .insert_tray_entry(
                "s-oob",
                "cid-oob",
                "hands",
                crate::storage::QuestionKind::Choice,
                "Ship it?",
                Some(&opts),
                None,
                None,
            )
            .await
            .unwrap();

        // No parked oneshot → exercises the `None` OOB branch.
        let mut sub = bridge.subscribe();
        bridge.resolve_choice("cid-oob", "Yes".into()).await.unwrap();

        // Drain buffered events; one must be ChoiceResolved for our choice.
        let mut saw_resolved = false;
        while let Ok(ev) = sub.try_recv() {
            if let SignalingEvent::ChoiceResolved { choice_id, picked, .. } = ev {
                if choice_id == "cid-oob" && picked == "Yes" {
                    saw_resolved = true;
                    break;
                }
            }
        }
        assert!(
            saw_resolved,
            "OOB resolve must emit ChoiceResolved so the bell/tray invalidate"
        );
    }

    #[tokio::test]
    async fn resolve_after_agent_drop_falls_back_to_message() {
        // Simulates: agent calls ask_user_choice → claude-code MCP client
        // times out → drops the receiver. Some time later the orchestrator
        // calls resolve_choice. We expect Ok + a synthetic user message
        // persisted to storage so the agent learns the answer on next poll.
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        // Seed a session row so the FK in messages is satisfied.
        storage
            .create_session("s-fallback", "title", None)
            .await
            .unwrap();

        let mut sub = bridge.subscribe();
        let bridge_clone = Arc::clone(&bridge);
        let asker = tokio::spawn(async move {
            bridge_clone
                .ask_user_choice(
                    "s-fallback".into(),
                    "hands".into(),
                    "Pick something?".into(),
                    vec!["A".into(), "B".into()],
                )
                .await
        });
        // Grab the choice_id from the broadcast event.
        let choice_id = loop {
            match sub.recv().await.unwrap() {
                SignalingEvent::PendingChoice(p) => break p.choice_id,
                _ => continue,
            }
        };
        // Simulate client-side timeout: abort the agent's future, then yield
        // so the drop runs and the oneshot::Receiver is gone.
        asker.abort();
        let _ = asker.await; // collect the JoinError; we expect Aborted.
        tokio::task::yield_now().await;

        // Orchestrator resolves the (now-orphaned) choice.
        let outcome = bridge
            .resolve_choice(&choice_id, "A".into())
            .await
            .expect("resolve_choice should succeed even when agent receiver dropped");

        // Verify we surfaced the wake info to the caller so CoreAppState can
        // route the body through input_tx and actually unblock the subprocess.
        match outcome {
            ResolveOutcome::DeliveredOutOfBand { session_id, body, .. } => {
                assert_eq!(session_id, "s-fallback");
                assert!(body.contains("Picked: A"), "body: {body}");
            }
            other => panic!("expected DeliveredOutOfBand, got {other:?}"),
        }

        // Verify the out-of-band message also landed in storage (for UI + poll).
        let msgs = storage
            .messages_for_session("s-fallback", None)
            .await
            .unwrap();
        let oob = msgs
            .iter()
            .find(|m| m.content.starts_with("Tray answer "))
            .expect("expected the tray-answer user row");
        assert_eq!(oob.author, "user");
        assert!(oob.content.contains("Picked: A"));

        // The OOB insert must fire MessagePersisted so the chat reflects the
        // answer live (event-driven), not only after a manual tab-switch.
        let mut saw_persisted = false;
        for _ in 0..8 {
            match sub.try_recv() {
                Ok(SignalingEvent::MessagePersisted { session_id, .. })
                    if session_id.as_ref() == "s-fallback" =>
                {
                    saw_persisted = true;
                    break;
                }
                Ok(_) => continue,
                Err(_) => break,
            }
        }
        assert!(
            saw_persisted,
            "OOB resolve must fire MessagePersisted so the chat live-updates"
        );
    }

    #[tokio::test]
    async fn oob_replay_names_gates_approved_after_the_question_was_parked() {
        // The s-bb938f62 shape (issues.md #18): a question sits parked while the
        // action it asks about is approved through a SEPARATE gate, then the
        // stale answer replays. The replay must name that gate so the agent
        // doesn't adopt the dead premise as current state.
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s-moot", "title", None).await.unwrap();
        let opts = vec!["Push".to_string(), "discard".to_string()];

        // Question parked FIRST — no in-memory oneshot, so resolve takes the
        // reconstruct-from-storage path into deliver_oob.
        storage
            .insert_tray_entry(
                "s-moot",
                "cid-q",
                "hands",
                crate::storage::QuestionKind::Choice,
                "Re-push to staging?",
                Some(&opts),
                None,
                None,
            )
            .await
            .unwrap();
        // now_utc() is millisecond-precision; nudge past it so the gate's
        // answered_at is strictly after the question's asked_at even when the
        // in-memory DB answers both writes inside one millisecond.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;

        for (cid, command, pick) in [
            ("cid-gate-ok", "git push origin staging", "Approve"),
            ("cid-gate-no", "git reset --hard origin/main", "Reject"),
        ] {
            storage
                .insert_tray_entry(
                    "s-moot",
                    cid,
                    "hands",
                    crate::storage::QuestionKind::Choice,
                    "Run gated command?",
                    Some(&opts),
                    None,
                    Some(command),
                )
                .await
                .unwrap();
            storage.answer_tray_entry(cid, pick).await.unwrap();
        }

        let outcome = bridge
            .resolve_choice("cid-q", "discard".into())
            .await
            .expect("stale question resolves through the storage path");
        let ResolveOutcome::DeliveredOutOfBand { body, .. } = outcome else {
            panic!("expected the OOB fallback path");
        };
        assert!(body.contains("**Approved in this session after you asked:**"));
        assert!(body.contains("git push origin staging"));
        // A REJECTED gate never ran — naming it would invent an event.
        assert!(!body.contains("git reset --hard"));
        // And the block must not claim success, only approval: an
        // approved-but-FAILED command leaves an identical tray row.
        assert!(body.contains("whether it succeeded is not recorded"));
    }

    #[tokio::test]
    async fn oob_replay_omits_the_block_when_nothing_was_approved_after_the_ask() {
        // Guard against the inverse failure: decorating an ordinary replay with
        // an overtaking-event warning that has no event behind it.
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s-clean", "title", None).await.unwrap();
        let opts = vec!["A".to_string(), "B".to_string()];

        // Gate approved BEFORE the question was parked — it cannot have
        // overtaken a question that did not exist yet.
        storage
            .insert_tray_entry(
                "s-clean",
                "cid-gate-early",
                "hands",
                crate::storage::QuestionKind::Choice,
                "Run gated command?",
                Some(&opts),
                None,
                Some("git push origin main"),
            )
            .await
            .unwrap();
        storage
            .answer_tray_entry("cid-gate-early", "Approve")
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        storage
            .insert_tray_entry(
                "s-clean",
                "cid-q",
                "hands",
                crate::storage::QuestionKind::Choice,
                "Pick something?",
                Some(&opts),
                None,
                None,
            )
            .await
            .unwrap();

        let outcome = bridge.resolve_choice("cid-q", "A".into()).await.unwrap();
        let ResolveOutcome::DeliveredOutOfBand { body, .. } = outcome else {
            panic!("expected the OOB fallback path");
        };
        assert!(!body.contains("Approved in this session after you asked"));
        assert!(!body.contains("git push origin main"));
        assert!(body.contains("Picked: A"));
    }

    /// The block is for QUESTIONS (round 10, B5): an approval row resolved after
    /// a sibling gate was approved carries no "approved since you asked" list —
    /// its siblings each arrive as their own answer row.
    #[tokio::test]
    async fn oob_replay_of_an_approval_carries_no_mooting_block() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s-gates", "title", None).await.unwrap();
        let gate_opts = vec!["Approve".to_string(), "Reject".to_string()];
        // Two gates parked together (the merge pair from s-766f4ab9)…
        let command = format!("merge-tool 529 --squash {CANARY}");
        for (cid, cmd) in [
            ("cid-merge-528", "merge-tool 528 --squash"),
            ("cid-merge-529", command.as_str()),
        ] {
            storage
                .insert_tray_entry(
                    "s-gates",
                    cid,
                    "hands",
                    crate::storage::QuestionKind::Approval,
                    "Run gated command in this session's repo?",
                    Some(&gate_opts),
                    None,
                    Some(cmd),
                )
                .await
                .unwrap();
        }
        // …the first approved strictly after both were asked (now_utc() is
        // millisecond-precision; nudge past the inserts), then the second
        // resolved.
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        storage.answer_tray_entry("cid-merge-528", "Approve").await.unwrap();
        // No in-memory park (a durable-row resolve), so the body is the OOB one.
        // Reject, so nothing runs.
        let outcome = bridge
            .resolve_choice("cid-merge-529", "Reject".into())
            .await
            .unwrap();
        let ResolveOutcome::DeliveredOutOfBand { body, .. } = outcome else {
            panic!("expected the OOB path");
        };
        assert!(
            !body.contains("Approved in this session after you asked"),
            "an approval's answer must not list its sibling gates as mooting: {body}"
        );
        assert!(!body.contains("merge-tool 528"), "the sibling is not named here: {body}");
        assert!(body.contains(CANARY_RED) && !body.contains(CANARY), "{body}");
        let row = storage.get_tray_entry("cid-merge-529").await.unwrap().unwrap();
        assert_eq!(row.command_text.as_deref(), Some(command.as_str()));
    }

    #[tokio::test]
    async fn request_approval_blocks_and_returns_pick_in_band() {
        // Contrast with ask_user_choice: request_approval (and the pre-push gate)
        // BLOCKS — the caller's await returns the user's pick directly, in-band,
        // and resolve_choice reports Delivered. This is the synchronous path a
        // git hook depends on, and it must NOT regress to the parked-ack form.
        let bridge = SignalingBridge::new();
        let mut sub = bridge.subscribe();
        let bridge_clone = Arc::clone(&bridge);
        let ask = tokio::spawn(async move {
            bridge_clone
                .request_approval(
                    "s1".into(),
                    "hands".into(),
                    "Approve push?".into(),
                    vec!["Approve".into(), "Deny".into()],
                    ApprovalContext {
                        kind: ViolationKind::PushGate,
                        action: "git push".into(),
                        detail: None,
                        command: None,
                    },
                )
                .await
                .unwrap()
        });
        let choice_id = loop {
            match sub.recv().await.unwrap() {
                SignalingEvent::PendingChoice(p) => break p.choice_id,
                _ => continue,
            }
        };
        let outcome = bridge
            .resolve_choice(&choice_id, "Approve".into())
            .await
            .unwrap();
        let picked = ask.await.unwrap();
        assert_eq!(picked, "Approve", "blocking call returns the pick in-band");
        assert!(matches!(outcome, ResolveOutcome::Delivered));
    }

    #[tokio::test]
    async fn request_approval_parked_returns_immediately() {
        // The agent-facing twin must NOT hold the call open. Before this split
        // both callers blocked, so an agent's MCP client timed out at ~60s while
        // the human was still deciding and could not tell queued from failed —
        // it fired live on a production query (2026-07-28T15:55Z). No resolve
        // happens here: the await alone has to come back.
        let bridge = SignalingBridge::new();
        let ack = bridge
            .request_approval_parked(
                "s1".into(),
                "hands".into(),
                "Query prod?".into(),
                vec!["Approve".into(), "Deny".into()],
                ApprovalContext {
                    kind: ViolationKind::PerAction,
                    action: "bq query ...".into(),
                    detail: None,
                    command: None,
                },
            )
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&ack).expect("parked ack is JSON");
        assert_eq!(
            v.get("status").and_then(|s| s.as_str()),
            Some("parked"),
            "agent path parks instead of blocking"
        );
        assert!(
            v.get("choice_id").and_then(|s| s.as_str()).is_some(),
            "parked ack carries the choice_id so gate_status can find it"
        );
    }

    /// 0081: a close card is a gate — it latches the ring when parked and lifts
    /// it on either answer. Reject posts the keep-working row and requests no
    /// close; Approve requests the close (the jsonrpc tests cover Approve).
    #[tokio::test]
    async fn a_rejected_close_card_lifts_the_latch_and_keeps_the_session_open() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        storage.create_session("s1", "t", None).await.unwrap();
        bridge.set_storage(storage.clone()).await;
        let (ring_tx, mut ring_rx) = tokio::sync::mpsc::channel(16);
        bridge.register_session_sequencer("s1".into(), ring_tx).await;
        let mut sub = bridge.subscribe();

        let card = bridge.park_close_card("s1", "hands", "recap line", false).await.unwrap();
        let row = storage.get_tray_entry(&card).await.unwrap().unwrap();
        assert_eq!(row.kind, "close");
        assert_eq!(row.status, "pending");
        assert!(crate::storage::is_gate_row(&row.kind, row.options_json.as_deref()));
        assert!(matches!(
            ring_rx.try_recv(),
            Ok(crate::core::sequencer::SequencerCommand::GateOpened { choice_id }) if choice_id == card
        ));
        // Parking twice returns the same card.
        assert_eq!(bridge.park_close_card("s1", "hands", "again", false).await.unwrap(), card);

        bridge
            .resolve_choice(&card, "Reject — one more thing first".into())
            .await
            .unwrap();
        assert_eq!(storage.get_tray_entry(&card).await.unwrap().unwrap().status, "answered");
        assert!(matches!(
            ring_rx.try_recv(),
            Ok(crate::core::sequencer::SequencerCommand::GateResolved { choice_id, resume: true }) if choice_id == card
        ));
        let mut close_requests = 0;
        while let Ok(ev) = sub.try_recv() {
            if matches!(ev, SignalingEvent::SessionCloseRequest { .. }) {
                close_requests += 1;
            }
        }
        assert_eq!(close_requests, 0, "Reject must not close");
        let rows = storage.recent_row_bodies_upto("s1", i64::MAX, 20).await.unwrap();
        assert!(
            rows.iter().any(|r| r.contains(&format!("DECLINED close card {card}"))),
            "the executor is told to keep working: {rows:?}"
        );
    }

    #[tokio::test]
    async fn gate_resolution_reaches_the_ring_only_after_its_answer_is_recorded() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        storage.create_session("s1", "test", None).await.unwrap();
        bridge.set_storage(storage.clone()).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        bridge.register_session_sequencer("s1".into(), tx).await;
        storage.insert_tray_entry("s1", "gate", "hands", crate::storage::QuestionKind::Choice,
            "Approve this?", Some(&["Approve".into(), "Reject".into()]), None, None).await.unwrap();
        let resolver = Arc::clone(&bridge);
        let task = tokio::spawn(async move { resolver.resolve_choice("gate", "Reject — keep working".into()).await });
        let notification = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
        assert!(matches!(notification, crate::core::sequencer::SequencerCommand::GateResolved { resume: true, .. }));
        let rows = storage.recent_row_bodies_upto("s1", i64::MAX, 20).await.unwrap();
        assert!(rows.iter().any(|row| row.contains("Reject — keep working")), "the wake must see the answer");
        task.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn an_approved_close_clears_its_gate_without_resuming_ordinary_work() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        storage.create_session("s1", "test", None).await.unwrap();
        bridge.set_storage(storage).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        bridge.register_session_sequencer("s1".into(), tx).await;
        let mut events = bridge.subscribe();
        let card = bridge.park_close_card("s1", "hands", "recap", false).await.unwrap();
        assert!(matches!(rx.try_recv(), Ok(crate::core::sequencer::SequencerCommand::GateOpened { .. })));
        bridge.resolve_choice(&card, "Approve".into()).await.unwrap();
        assert!(matches!(rx.try_recv(), Ok(crate::core::sequencer::SequencerCommand::GateResolved { resume: false, .. })));
        let mut close = false;
        while let Ok(event) = events.try_recv() {
            close |= matches!(event, SignalingEvent::SessionCloseRequest { .. });
        }
        assert!(close, "the normal close path still runs");
    }

    #[tokio::test]
    async fn resolve_choice_delivered_clears_awaiting() {
        // Regression for "the session goes silent after the user answers": a
        // Delivered resolve must clear the awaiting halt the gate set. (The
        // original symptom was the deleted bilateral router dropping every
        // peer-forward while the flag stayed up; today the flag is what the D35
        // gate release and the input lock read, and a stale one still reads as
        // a session waiting on the user.) Uses request_approval (the blocking
        // path that yields Delivered); the non-blocking ask_user_choice sets no
        // flag at all — see ask_user_choice_parks_and_returns_immediately.
        use std::sync::atomic::{AtomicBool, Ordering};
        let bridge = SignalingBridge::new();
        let flag = Arc::new(AtomicBool::new(false));
        bridge
            .register_session_awaiting("s1".into(), Arc::clone(&flag))
            .await;
        let mut sub = bridge.subscribe();
        let bridge_clone = Arc::clone(&bridge);
        let ask = tokio::spawn(async move {
            bridge_clone
                .request_approval(
                    "s1".into(),
                    "hands".into(),
                    "Approve push?".into(),
                    vec!["Approve".into(), "Deny".into()],
                    ApprovalContext {
                        kind: ViolationKind::PushGate,
                        action: "git push".into(),
                        detail: None,
                        command: None,
                    },
                )
                .await
                .unwrap()
        });
        let choice_id = loop {
            match sub.recv().await.unwrap() {
                SignalingEvent::PendingChoice(p) => break p.choice_id,
                _ => continue,
            }
        };
        // The gate halts the session; set_session_awaiting runs before the
        // PendingChoice event emits, so this read is race-free.
        assert!(
            flag.load(Ordering::Acquire),
            "request_approval should set the awaiting halt"
        );
        let outcome = bridge
            .resolve_choice(&choice_id, "Approve".into())
            .await
            .unwrap();
        let _ = ask.await.unwrap();
        assert!(matches!(outcome, ResolveOutcome::Delivered));
        assert!(
            !flag.load(Ordering::Acquire),
            "a Delivered resolve must clear the awaiting halt so the session resumes"
        );
    }

    #[tokio::test]
    async fn request_approval_records_violation_on_resolve() {
        let dir = tempfile::tempdir().unwrap();
        let log = ViolationsLog::new(dir.path());
        let bridge = SignalingBridge::with_violations_log(log.clone());
        let mut sub = bridge.subscribe();
        let bridge_clone = Arc::clone(&bridge);
        let ask = tokio::spawn(async move {
            bridge_clone
                .request_approval(
                    "s1".into(),
                    "hands".into(),
                    "Approve push?".into(),
                    vec!["Approve once".into(), "Deny".into()],
                    ApprovalContext {
                        kind: ViolationKind::PushGate,
                        action: "git push origin main".into(),
                        detail: Some("per_branch_approval".into()),
                        command: None,
                    },
                )
                .await
                .unwrap()
        });
        let ev = sub.recv().await.unwrap();
        let choice_id = match ev {
            SignalingEvent::PendingChoice(p) => {
                assert!(p.approval.is_some());
                p.choice_id
            }
            other => panic!("expected PendingChoice, got {other:?}"),
        };
        bridge
            .resolve_choice(&choice_id, "Approve once".into())
            .await
            .unwrap();
        let picked = ask.await.unwrap();
        assert_eq!(picked, "Approve once");

        let recs = log.read_all().unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].kind, ViolationKind::PushGate);
        assert_eq!(recs[0].outcome, ViolationOutcome::Approved);
        assert_eq!(recs[0].action, "git push origin main");
    }

    #[tokio::test]
    async fn deny_picked_records_denied_outcome() {
        let dir = tempfile::tempdir().unwrap();
        let log = ViolationsLog::new(dir.path());
        let bridge = SignalingBridge::with_violations_log(log.clone());
        let mut sub = bridge.subscribe();
        let bridge_clone = Arc::clone(&bridge);
        let ask = tokio::spawn(async move {
            bridge_clone
                .request_approval(
                    "s1".into(),
                    "hands".into(),
                    "Approve force-push?".into(),
                    vec!["Approve".into(), "Deny".into()],
                    ApprovalContext {
                        kind: ViolationKind::ForcePush,
                        action: "git push --force origin main".into(),
                        detail: None,
                        command: None,
                    },
                )
                .await
                .unwrap()
        });
        let ev = sub.recv().await.unwrap();
        let choice_id = match ev {
            SignalingEvent::PendingChoice(p) => p.choice_id,
            other => panic!("expected PendingChoice, got {other:?}"),
        };
        bridge
            .resolve_choice(&choice_id, "Deny".into())
            .await
            .unwrap();
        ask.await.unwrap();
        let recs = log.read_all().unwrap();
        assert_eq!(recs[0].outcome, ViolationOutcome::Denied);
    }

    /// **A gate answered after a restart is still audited** (round 10). With no
    /// live park — the durable-row branch — the resolve used to write nothing
    /// to violations.jsonl while `request_approval`'s descriptor told the agent
    /// every outcome is recorded. The kind is reconstructed from the row: a
    /// gated command records as the Tool Gate's, a command-less approval as
    /// generic; a plain question still records nothing.
    #[tokio::test]
    async fn a_gate_resolved_from_the_durable_row_is_still_audited() {
        let dir = tempfile::tempdir().unwrap();
        let log = ViolationsLog::new(dir.path());
        let bridge = SignalingBridge::with_violations_log(log.clone());
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        let gate_opts = vec!["Approve".to_string(), "Reject".to_string()];
        // Rows written before "the restart": no in-memory park for either.
        storage
            .insert_tray_entry(
                "s1",
                "g-cmd",
                "hands",
                crate::storage::QuestionKind::Approval,
                "Run gated command in this session's repo?",
                Some(&gate_opts),
                None,
                Some("echo hi"),
            )
            .await
            .unwrap();
        storage
            .insert_tray_entry(
                "s1",
                "g-plain",
                "hands",
                crate::storage::QuestionKind::Approval,
                "Query prod read-only?",
                Some(&gate_opts),
                None,
                None,
            )
            .await
            .unwrap();
        storage
            .insert_tray_entry(
                "s1",
                "q-1",
                "hands",
                crate::storage::QuestionKind::Choice,
                "Which?",
                Some(&["a".to_string(), "b".to_string()]),
                None,
                None,
            )
            .await
            .unwrap();
        // Reject the command (nothing runs), approve the plain gate, answer
        // the question.
        bridge.resolve_choice("g-cmd", "Reject".into()).await.unwrap();
        bridge.resolve_choice("g-plain", "Approve".into()).await.unwrap();
        bridge.resolve_choice("q-1", "a".into()).await.unwrap();

        let recs = log.read_all().unwrap();
        assert_eq!(recs.len(), 2, "two gates audited, the question not: {recs:?}");
        assert_eq!(recs[0].kind, ViolationKind::ToolBlocklist);
        assert_eq!(recs[0].action, "echo hi");
        assert_eq!(recs[0].outcome, ViolationOutcome::Denied);
        assert_eq!(recs[1].kind, ViolationKind::GenericApproval);
        assert_eq!(recs[1].action, "Query prod read-only?");
        assert_eq!(recs[1].outcome, ViolationOutcome::Approved);
    }

    /// **The durable-row audit is written once, and reads the pick the way the
    /// live path does** (round 11). Two defects in the round-10 block: it was
    /// not gated on `flipped`, so a second `resolve_choice` on an already
    /// answered gate — which flips nothing, runs nothing and lifts nothing —
    /// appended a second, possibly contradicting record; and it classified
    /// every pick with the fail-closed `gate_verdict`, so a `request_approval`
    /// with its own labels (a gate since 76cd7aa) audited an approving pick
    /// as Denied, while the in-memory branch dispatches by menu.
    #[tokio::test]
    async fn the_durable_row_audit_is_written_once_and_reads_a_custom_menu() {
        let dir = tempfile::tempdir().unwrap();
        let log = ViolationsLog::new(dir.path());
        let bridge = SignalingBridge::with_violations_log(log.clone());
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        storage
            .insert_tray_entry(
                "s1",
                "g-custom",
                "hands",
                crate::storage::QuestionKind::Approval,
                "Query prod read-only?",
                Some(&["Approve — read only".to_string(), "Deny with reason".to_string()]),
                None,
                None,
            )
            .await
            .unwrap();
        bridge
            .resolve_choice("g-custom", "Approve — read only".into())
            .await
            .unwrap();
        // The second answer flips nothing: an already-answered row is not
        // pending, so the UPDATE matches no row.
        let _ = bridge.resolve_choice("g-custom", "Deny with reason".into()).await;

        let recs = log.read_all().unwrap();
        assert_eq!(recs.len(), 1, "one record for one gate, however often it is clicked: {recs:?}");
        assert_eq!(recs[0].kind, ViolationKind::GenericApproval);
        assert_eq!(
            recs[0].outcome,
            ViolationOutcome::Approved,
            "an approving pick from the agent's own menu audits as approved"
        );
    }

    #[tokio::test]
    async fn ask_user_choice_does_not_write_violation() {
        let dir = tempfile::tempdir().unwrap();
        let log = ViolationsLog::new(dir.path());
        let bridge = SignalingBridge::with_violations_log(log.clone());
        let mut sub = bridge.subscribe();
        let bridge_clone = Arc::clone(&bridge);
        let ask = tokio::spawn(async move {
            bridge_clone
                .ask_user_choice(
                    "s1".into(),
                    "hands".into(),
                    "pick".into(),
                    vec!["a".into(), "b".into()],
                )
                .await
                .unwrap()
        });
        let ev = sub.recv().await.unwrap();
        let choice_id = match ev {
            SignalingEvent::PendingChoice(p) => {
                assert!(p.approval.is_none());
                p.choice_id
            }
            other => panic!("expected PendingChoice, got {other:?}"),
        };
        bridge.resolve_choice(&choice_id, "a".into()).await.unwrap();
        ask.await.unwrap();
        let recs = log.read_all().unwrap();
        assert!(recs.is_empty(), "plain ask_user_choice should not log");
    }

    #[tokio::test]
    async fn ask_user_choice_auto_supersedes_reask_same_prompt() {
        // G2: when the same agent re-asks the SAME question (timeout-retry), the
        // prior pending row flips to 'superseded' and the new row links back via
        // supersedes_id — so a re-issue doesn't duplicate in the tray. Match is
        // on prompt: a re-ask has the same prompt.
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(&dir.path().join("test.db")).await.unwrap();
        storage.create_session("s1", "test", None).await.unwrap();

        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;

        // `ask_user_choice` is non-blocking: it returns the parked ack once
        // the row is inserted, so awaiting it IS the synchronization. (This
        // used to spawn + sleep 20 ms, which lost the race on Windows CI.)
        let first = bridge
            .ask_user_choice(
                "s1".into(),
                "hands".into(),
                "same question".into(),
                vec!["a".into(), "b".into()],
            )
            .await
            .unwrap();
        assert!(first.contains("parked"), "ack: {first}");

        // Re-ask the SAME prompt → supersedes the first.
        let second = bridge
            .ask_user_choice(
                "s1".into(),
                "hands".into(),
                "same question".into(),
                vec!["a".into(), "b".into()],
            )
            .await
            .unwrap();
        assert!(second.contains("parked"), "ack: {second}");

        let rows = storage.tray_entries_for_session("s1").await.unwrap();
        assert_eq!(rows.len(), 2, "two question rows expected");
        let first_row = &rows[0];
        let second_row = &rows[1];
        assert_eq!(first_row.status, "superseded");
        assert_eq!(second_row.status, "pending");
        assert_eq!(
            second_row.supersedes_id,
            Some(first_row.id),
            "new row should link back to the superseded row"
        );

        bridge
            .resolve_choice(&second_row.choice_id, "a".into())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn distinct_prompts_accumulate_not_superseded() {
        // The AFK-accumulate goal: two DIFFERENT questions from the same agent
        // both stay pending — auto-supersede only collapses a true re-ask of the
        // same prompt, not distinct questions.
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(&dir.path().join("test.db")).await.unwrap();
        storage.create_session("s1", "test", None).await.unwrap();

        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;

        // Non-blocking calls: each returns its parked ack after the insert,
        // so the two awaits are the synchronization (no spawn + sleep).
        bridge
            .ask_user_choice(
                "s1".into(),
                "hands".into(),
                "question one".into(),
                vec!["a".into(), "b".into()],
            )
            .await
            .unwrap();
        bridge
            .ask_user_choice(
                "s1".into(),
                "hands".into(),
                "question two".into(),
                vec!["a".into(), "b".into()],
            )
            .await
            .unwrap();

        let rows = storage.tray_entries_for_session("s1").await.unwrap();
        let pending: Vec<_> = rows.iter().filter(|r| r.status == "pending").collect();
        assert_eq!(
            pending.len(),
            2,
            "distinct prompts must both stay pending, got: {rows:?}"
        );

        // Clean up both parked oneshots.
        for r in &rows {
            let _ = bridge.resolve_choice(&r.choice_id, "a".into()).await;
        }
    }

    /// **A supersede is scoped to the caller's own rows** (round 11). The
    /// tool says "replace a stale question YOU parked … without disturbing
    /// the others", `withdraw_question` refuses a peer's row (`NotYours`), and
    /// this path — which retires a row and mints a new one — did no check at
    /// all: any participant holding the capability could retire another's
    /// pending question, or one from another session, by choice_id.
    #[tokio::test]
    async fn supersede_refuses_a_peers_row_and_another_sessions_row() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(&dir.path().join("test.db")).await.unwrap();
        storage.create_session("s1", "test", None).await.unwrap();
        storage.create_session("s2", "test", None).await.unwrap();
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        let opts = ["a".to_string(), "b".to_string()];
        storage
            .insert_tray_entry("s1", "eyes-cid", "eyes", crate::storage::QuestionKind::Choice, "eyes asks", Some(&opts), None, None)
            .await
            .unwrap();
        storage
            .insert_tray_entry("s2", "other-cid", "hands", crate::storage::QuestionKind::Choice, "other session", Some(&opts), None, None)
            .await
            .unwrap();

        // hands (s1) tries to supersede eyes's row.
        let res = bridge
            .supersede_question_with_new(
                "s1".into(),
                "hands".into(),
                "eyes-cid".into(),
                "rephrased".into(),
                vec!["x".into(), "y".into()],
            )
            .await;
        assert!(res.is_err(), "a peer's row is not yours to supersede");
        // hands (s1) tries to supersede its own slug's row in ANOTHER session.
        let res = bridge
            .supersede_question_with_new(
                "s1".into(),
                "hands".into(),
                "other-cid".into(),
                "rephrased".into(),
                vec!["x".into(), "y".into()],
            )
            .await;
        assert!(res.is_err(), "another session's row is not yours to supersede");

        // Both rows are untouched, and no new question was parked anywhere.
        let eyes = storage.get_tray_entry("eyes-cid").await.unwrap().unwrap();
        assert_eq!(eyes.status, "pending");
        let other = storage.get_tray_entry("other-cid").await.unwrap().unwrap();
        assert_eq!(other.status, "pending");
        assert_eq!(storage.tray_entries_for_session("s1").await.unwrap().len(), 1);
        assert_eq!(storage.tray_entries_for_session("s2").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn supersede_question_links_old_to_new() {
        // G1: the explicit supersede tool replaces a SPECIFIC stale by
        // choice_id and links the new row to it via supersedes_id.
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(&dir.path().join("test.db")).await.unwrap();
        storage.create_session("s1", "test", None).await.unwrap();

        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;

        // Seed a stale question directly via storage (skip the auto-
        // supersede path so we have a clean "stale exists, nothing else
        // pending" state for the explicit tool to target).
        storage
            .insert_tray_entry(
                "s1",
                "stale-cid",
                "hands",
                crate::storage::QuestionKind::Choice,
                "stale prompt",
                Some(&["a".to_string(), "b".to_string()]),
                None,
                None,
            )
            .await
            .unwrap();

        // supersede_question_with_new is non-blocking like ask_user_choice:
        // it returns a parked ack, not the pick (which arrives out-of-band) —
        // so awaiting it directly is the synchronization (no spawn + sleep).
        let ack = bridge
            .supersede_question_with_new(
                "s1".into(),
                "hands".into(),
                "stale-cid".into(),
                "rephrased".into(),
                vec!["x".into(), "y".into()],
            )
            .await
            .unwrap();
        assert!(ack.contains("\"status\":\"parked\""), "ack: {ack}");

        let rows = storage.tray_entries_for_session("s1").await.unwrap();
        assert_eq!(rows.len(), 2);
        let stale = &rows[0];
        let fresh = &rows[1];
        assert_eq!(stale.choice_id, "stale-cid");
        assert_eq!(stale.status, "superseded");
        assert_eq!(fresh.prompt, "rephrased");
        assert_eq!(fresh.status, "pending");
        assert_eq!(fresh.supersedes_id, Some(stale.id));

        bridge
            .resolve_choice(&fresh.choice_id, "x".into())
            .await
            .unwrap();
    }

    // ---- F10: tray questions redacted at the park --------------------------

    fn f10_token() -> String {
        format!("{}{}", "ghp_", "1234567890abcdefghijABCDEF")
    }

    const F10_GH: &str = "[redacted: a GitHub access token]";
    /// B4: the assignment canary, found by its key alone, and its marker.
    const CANARY: &str = crate::policy::secret_scan::CANARY_ASSIGNMENT;
    const CANARY_RED: &str = crate::policy::secret_scan::CANARY_REDACTED;

    /// F10 (plan C4a): a question and its options are redacted ONCE, at the
    /// park, so the in-memory park, the pending event and the stored row agree
    /// — which is what lets a pick of a listed option compare equal to it. A
    /// gate's constant menu stays byte-identical to `GATE_OPTIONS_JSON`.
    #[tokio::test]
    async fn a_parked_question_is_redacted_in_memory_in_the_event_and_in_the_row() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        let token = f10_token();
        let mut sub = bridge.subscribe();
        bridge
            .ask_user_choice(
                "s1".into(),
                "hands".into(),
                format!("Push with {CANARY} and {token}?"),
                vec![format!("Yes, {token}"), format!("No, {CANARY}")],
            )
            .await
            .unwrap();
        let event = loop {
            match sub.recv().await.unwrap() {
                SignalingEvent::PendingChoice(p) => break p,
                _ => continue,
            }
        };
        assert_eq!(event.question, format!("Push with {CANARY_RED} and {F10_GH}?"));
        assert_eq!(event.options, vec![format!("Yes, {F10_GH}"), format!("No, {CANARY_RED}")]);
        let parked = bridge
            .pending
            .lock()
            .await
            .get(&event.choice_id)
            .map(|p| (p.choice.question.clone(), p.choice.options.clone()))
            .expect("parked in memory");
        assert_eq!(parked, (event.question.clone(), event.options.clone()));
        let row = storage.get_tray_entry(&event.choice_id).await.unwrap().unwrap();
        assert_eq!(row.prompt, event.question);
        assert_eq!(row.options_json, Some(serde_json::to_string(&event.options).unwrap()));

        let ctx = ApprovalContext {
            kind: crate::policy::ViolationKind::GenericApproval,
            action: "deploy".into(),
            detail: None,
            command: None,
        };
        bridge
            .request_approval_parked(
                "s1".into(),
                "hands".into(),
                format!("Deploy with {CANARY} {token}?"),
                vec!["Approve".into(), "Reject".into()],
                ctx,
            )
            .await
            .unwrap();
        let rows = storage.tray_entries_for_session("s1").await.unwrap();
        let request = rows.iter().find(|r| r.prompt.starts_with("Deploy")).unwrap();
        assert_eq!(request.prompt, format!("Deploy with {CANARY_RED} {F10_GH}?"));
        // The Approve/Reject menu passes the park's redaction byte-identical
        // (a request row stores no options; the storage test pins the stored
        // gate menu against `GATE_OPTIONS_JSON`).
        let menu = bridge.pending.lock().await.get(&request.choice_id).map(|p| p.choice.options.clone());
        assert_eq!(menu, Some(vec!["Approve".to_string(), "Reject".to_string()]));
    }

    /// F10 (EYES N3): the close card's event and its stored row say the same
    /// redacted thing — the card never passes the park, so it redacts its own.
    #[tokio::test]
    async fn a_close_cards_event_and_row_carry_the_same_redacted_question() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        storage.create_session("s1", "t", None).await.unwrap();
        bridge.set_storage(storage.clone()).await;
        let mut sub = bridge.subscribe();
        let recap = format!("2 commits; the token {} was rotated; {CANARY}", f10_token());
        let card = bridge.park_close_card("s1", "hands", &recap, false).await.unwrap();
        let event = loop {
            match sub.recv().await.unwrap() {
                SignalingEvent::PendingChoice(p) => break p,
                _ => continue,
            }
        };
        assert_eq!(event.choice_id, card);
        assert!(event.question.contains(&format!("2 commits; the token {F10_GH} was rotated; {CANARY_RED}")), "{}", event.question);
        assert_eq!(storage.get_tray_entry(&card).await.unwrap().unwrap().prompt, event.question);
    }

    /// F10 (plan C4e): a halt reason is redacted once, where every halt path
    /// ends, so the stored slot and the banner event carry the same string.
    #[tokio::test]
    async fn a_halt_reason_is_stored_and_shown_redacted() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        let mut events = bridge.subscribe();
        bridge
            .mark_awaiting_user(
                "s1".into(),
                "hands".into(),
                format!("run `gh auth login --with-token <<< {}` then say go; {CANARY}", f10_token()),
            )
            .await;
        let shown = loop {
            match events.recv().await.unwrap() {
                SignalingEvent::AwaitingUser { reason, .. } => break reason,
                _ => continue,
            }
        };
        assert_eq!(shown, format!("run `gh auth login --with-token <<< {F10_GH}` then say go; {CANARY_RED}"));
        let stored = storage.session_halt("s1").await.unwrap().map(|(_, reason, _)| reason);
        assert_eq!(stored, Some(shown));
    }

    /// F10 (EYES E2): a re-ask that carries a secret still supersedes the first
    /// ask — the G2 dedupe compares REDACTED prompts — and so does a re-ask of
    /// a question a 1.0.7 build stored raw.
    #[tokio::test]
    async fn a_re_ask_carrying_a_secret_supersedes_the_first_even_on_a_raw_row() {
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        storage.create_session("s1", "t", None).await.unwrap();
        let question = format!("Push with {}?", f10_token());
        let opts = vec!["Yes".to_string(), "No".to_string()];
        async fn statuses(storage: &crate::storage::Storage) -> Vec<String> {
            sqlx::query_scalar("SELECT status FROM session_tray ORDER BY id")
                .fetch_all(storage.pool())
                .await
                .unwrap()
        }
        for _ in 0..2 {
            bridge
                .ask_user_choice("s1".into(), "hands".into(), question.clone(), opts.clone())
                .await
                .unwrap();
        }
        assert_eq!(statuses(&storage).await, ["superseded", "pending"]);
        // The pending row as a 1.0.7 build stored it: the prompt raw.
        sqlx::query("UPDATE session_tray SET prompt = ? WHERE status = 'pending'")
            .bind(&question)
            .execute(storage.pool())
            .await
            .unwrap();
        bridge
            .ask_user_choice("s1".into(), "hands".into(), question.clone(), opts)
            .await
            .unwrap();
        assert_eq!(statuses(&storage).await, ["superseded", "superseded", "pending"]);
    }
}
