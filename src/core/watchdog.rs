//! Silence/stall watchdog (Batch 7). The retry supervisor classifies failures by
//! HTTP status, but a gateway "HTTP 200 empty/malformed" loop returns 200 — not a
//! retryable status — so a silently-hung agent reads `Running` forever (the
//! 2026-06-22 incident). This watchdog watches per-agent event silence: an agent
//! that is mid-turn (busy) but has emitted no token/tool event for
//! `STALL_THRESHOLD`, with no tool in flight, is flagged `Stalled`; when it
//! resumes it returns to `Running`. It only manages Running↔Stalled — the
//! supervisor owns Retrying/Dead. Runs in solo too (catches a hung executor).

use crate::core::activity::{ActivityTracker, SessionActivity};
use crate::core::ipav::IpavState;
use crate::signaling::SignalingBridge;
use crate::storage::{Envelope, MessageKind, Storage};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tracing::warn;

/// How long an agent can be busy + silent (no events, no tool in flight) before
/// it's flagged Stalled. Generous: tool execution is covered by `tools_in_flight`,
/// so this only bounds model "thinking" / API latency between events.
pub const STALL_THRESHOLD: Duration = Duration::from_secs(90);
/// A dealt turn that produces no visible work can still send runtime signals.
/// Check actual commands only once it reaches the threshold. A Codex census
/// runs ps, so it must not block the runtime or run under the activity lock.
async fn check_visible_work(activity: &ActivityTracker, slug: &str, live: &AgentLiveness) {
    let Some((epoch, since, census)) = activity.quiet_since(slug) else { return };
    if since.elapsed() < Duration::from_secs(600) || live.tools_in_flight() != 0 || activity.holds_wakes() {
        return;
    }
    if let Some((_, work)) = activity.background().into_iter().find(|(name, _)| name == slug) {
        let running = match work {
            super::activity::BackgroundWork::Reported(n) => Some(n),
            work => tokio::task::spawn_blocking(move || work.running()).await.ok().flatten(),
        };
        if running != Some(0) { return; }
    }
    if live.tools_in_flight() == 0 {
        activity.report_quiet(slug, epoch, since, census);
    }
}

/// How often the watchdog re-checks each agent.
pub const POLL_INTERVAL: Duration = Duration::from_secs(10);
/// How long a session may sit `Idle` after the first user prompt, with no tray
/// flag pending, before it's flagged idle-unflagged (chip + one HANDS nudge).
/// The measured stalls this exists for (13 "what happened?" probes, 9 with zero
/// flags) had silent gaps of 2 min–9.7 h; 90 s converts them into a parked
/// question ~2 min after the settle. User-picked 2026-08-05 (variant 1).
pub const IDLE_GRACE: Duration = Duration::from_secs(90);

/// Per-agent liveness, shared between the agent's pump (updates it) and the
/// session watchdog task (reads it). `std`-sync — the pump touches it from a
/// sync path between awaits.
pub struct AgentLiveness {
    last_event: Mutex<Instant>,
    /// Separate from the stall timer, which starts even before the first event.
    progress: Mutex<Progress>,
    tools_in_flight: AtomicU32,
    /// When the turn in flight opened (its first event), `None` between turns
    /// — the long-turn notice's clock (feedback #44/#45).
    turn_started: Mutex<Option<Instant>>,
    /// Tool calls made in the turn in flight.
    turn_tools: AtomicU32,
    /// The long-turn notice already went out for this turn.
    long_turn_noticed: std::sync::atomic::AtomicBool,
    /// The latest tool call of the turn in flight and when it started —
    /// feedback #44(2): what a turn was doing when Pause was pressed. Cleared
    /// when a turn opens and when one ends, so a Pause early in a turn never
    /// names the previous turn's tool (EYES P7).
    last_tool: Mutex<Option<(String, Instant)>>,
}

#[derive(Default)]
struct Progress {
    signal: Option<Instant>,
    visible: Option<Instant>,
}

/// What a participant's turn was doing at one instant (feedback #44(2)) — read
/// when the user presses Pause, before the interrupt ends the turn and clears
/// the clock.
#[derive(Debug, Clone, PartialEq)]
pub struct LivenessSnapshot {
    /// How long the turn in flight has run; `None` between turns.
    pub turn_age: Option<Duration>,
    /// Tool calls started and not yet returned.
    pub tools_in_flight: u32,
    /// The turn's latest tool call and how long ago it started. Running only
    /// if `tools_in_flight > 0`; otherwise it has returned.
    pub last_tool: Option<(String, Duration)>,
    /// Time since the agent's last event of any kind.
    pub idle_for: Duration,
}

/// How long one turn may run before the chat says so (feedback #44/#45): a
/// turn holding the ring for this long reads, from the tray, like a session
/// that stopped — and a typed message only lands at the turn's end.
pub const LONG_TURN: Duration = Duration::from_secs(20 * 60);

impl AgentLiveness {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            last_event: Mutex::new(Instant::now()),
            progress: Mutex::default(),
            tools_in_flight: AtomicU32::new(0),
            turn_started: Mutex::new(None),
            turn_tools: AtomicU32::new(0),
            long_turn_noticed: std::sync::atomic::AtomicBool::new(false),
            last_tool: Mutex::new(None),
        })
    }

    /// The pump opened a turn (its first event). Idempotent within a turn.
    pub fn turn_opened(&self) {
        let mut started = self.turn_started.lock().unwrap_or_else(|p| p.into_inner());
        if started.is_none() {
            *started = Some(Instant::now());
            self.turn_tools.store(0, Ordering::Release);
            self.long_turn_noticed.store(false, Ordering::Release);
            *self.last_tool.lock().unwrap_or_else(|p| p.into_inner()) = None;
        }
    }

    /// What the turn is doing right now (feedback #44(2)).
    pub fn snapshot(&self) -> LivenessSnapshot {
        LivenessSnapshot {
            turn_age: self
                .turn_started
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .map(|t| t.elapsed()),
            tools_in_flight: self.tools_in_flight(),
            last_tool: self
                .last_tool
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
                .map(|(name, at)| (name.clone(), at.elapsed())),
            idle_for: self.idle_for(),
        }
    }

    /// Once per turn: `(age, tool calls)` when the turn in flight has run past
    /// `threshold` and has not been announced yet.
    pub fn take_long_turn(&self, threshold: Duration) -> Option<(Duration, u32)> {
        let age = (*self.turn_started.lock().unwrap_or_else(|p| p.into_inner()))?.elapsed();
        if age < threshold || self.long_turn_noticed.swap(true, Ordering::AcqRel) {
            return None;
        }
        Some((age, self.turn_tools.load(Ordering::Acquire)))
    }

    /// Any event from the agent → it's alive; reset the silence timer.
    pub fn touch(&self) {
        *self.last_event.lock().unwrap_or_else(|p| p.into_inner()) = Instant::now();
    }

    pub(super) fn signal(&self) {
        self.progress.lock().unwrap_or_else(|p| p.into_inner()).signal = Some(Instant::now());
    }

    /// The pump processes one event at a time. Use its arrival instant
    /// once its text or tool row is stored, regardless of storage latency.
    pub(super) fn visible(&self) {
        let mut progress = self.progress.lock().unwrap_or_else(|p| p.into_inner());
        progress.visible = progress.signal;
    }

    pub(super) fn progress_ages_ms(&self) -> (Option<u64>, Option<u64>) {
        let progress = self.progress.lock().unwrap_or_else(|p| p.into_inner());
        let now = Instant::now();
        let age = |at| now.duration_since(at).as_millis() as u64;
        (progress.signal.map(age), progress.visible.map(age))
    }

    /// A tool call started (ToolUse). While > 0, stall detection is suppressed —
    /// a long `cargo build` / `npm install` emits no events until its ToolResult.
    /// A counter (not a bool) because claude-code can emit parallel tool calls.
    /// `name` is kept as the turn's latest tool, for the Pause snapshot.
    pub fn tool_started(&self, name: &str) {
        self.tools_in_flight.fetch_add(1, Ordering::Release);
        self.turn_tools.fetch_add(1, Ordering::Release);
        *self.last_tool.lock().unwrap_or_else(|p| p.into_inner()) =
            Some((name.to_string(), Instant::now()));
    }

    /// A tool call's result returned (ToolResult). Saturating — never underflow.
    pub fn tool_finished(&self) {
        let _ = self.tools_in_flight.fetch_update(
            Ordering::Release,
            Ordering::Acquire,
            |n| Some(n.saturating_sub(1)),
        );
    }

    /// Turn ended → no tools can still be in flight (results precede
    /// TurnComplete). Resets the counter so a stranded ToolUse-without-ToolResult
    /// can't wedge stall detection off forever.
    pub fn reset_tools(&self) {
        self.tools_in_flight.store(0, Ordering::Release);
        // …and the turn is over: the long-turn clock stops with it, and its
        // tool record goes too.
        *self.turn_started.lock().unwrap_or_else(|p| p.into_inner()) = None;
        *self.last_tool.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    pub fn tools_in_flight(&self) -> u32 {
        self.tools_in_flight.load(Ordering::Acquire)
    }

    pub fn idle_for(&self) -> Duration {
        self.last_event
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .elapsed()
    }
}

/// Pure decision: given an agent's current signals + its last-reported health,
/// what health (if any) should the watchdog emit? Only flips Running↔Stalled;
/// returns `None` (no change) for everything else — crucially, it never
/// overrides a supervisor-owned `Retrying`/`Dead`. `None` current = no
/// transition reported = assume running.
fn stall_decision(
    busy: bool,
    tools_in_flight: u32,
    idle: Duration,
    current: Option<&str>,
    threshold: Duration,
) -> Option<&'static str> {
    let stalled_now = busy && tools_in_flight == 0 && idle > threshold;
    match current {
        None | Some("running") if stalled_now => Some("stalled"),
        Some("stalled") if !stalled_now => Some("running"),
        _ => None,
    }
}

/// What the idle-unflagged check decided for one poll tick.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(crate) struct IdleDecision {
    /// Show / keep the "needs direction" attention chip.
    pub chip: bool,
    /// Additionally nudge HANDS to declare state (once per user-silence window).
    pub nudge: bool,
}

/// Pure decision for the idle-unflagged watchdog (the "What happened?" fix —
/// a session must always be working or visibly asking; bare `Idle` past grace
/// with no tray flag after the first prompt is the anomaly).
///
/// - `idle_for` — how long the session has been continuously `Idle`; `None`
///   when it isn't idle.
/// - `user_broadcasts` — count of user prompts broadcast this session. 0 =
///   pre-first-task (the roster legitimately waits; never fire).
/// - `pending_tray` — a question/halt/gate is parked: legitimately waiting on
///   the user; never fire.
/// - `nudged_at` — the broadcast count when the last nudge was sent. A nudge
///   fires at most once per user-silence window; a new user prompt moves the
///   count and re-arms it.
/// - `hands_down` — HANDS health is dead/retrying/stalled: a nudge can't be
///   answered, so chip only (and the nudge stays un-consumed for recovery).
/// - `halted` — the session's halt slot is filled: the stop is DECLARED
///   (an agent recap, the provider-limit stall, the error streak, spin, the
///   all-pass yield, the round cap, consensus — every stop fills the slot as
///   of 2026-08-15). Suppress like `pending_tray`: the banner is the state,
///   and the floor is the user's. With every legitimate stop declared, this
///   watchdog's remaining subject is the WEDGE — idle with an empty slot,
///   empty tray and no gate, which normal operation can no longer produce.
/// - `held` — the work is held for a meeting (B(a), plan of s-fcf14763): the
///   floor is the user's until Resume work, exactly like a declared halt.
#[allow(clippy::too_many_arguments)] // one flag per independent input; a struct would only rename them
pub(crate) fn idle_unflagged_decision(
    idle_for: Option<Duration>,
    user_broadcasts: u64,
    pending_tray: bool,
    nudged_at: Option<u64>,
    hands_down: bool,
    halted: bool,
    held: bool,
    grace: Duration,
) -> IdleDecision {
    let chip = idle_for.is_some_and(|d| d >= grace)
        && user_broadcasts > 0
        && !pending_tray
        && !halted
        && !held;
    let nudge = chip && nudged_at != Some(user_broadcasts) && !hands_down;
    IdleDecision { chip, nudge }
}

/// The idle-unflagged watchdog's handles into one session, threaded from the
/// spawn site. Separate struct so `run_stall_watchdog`'s signature stays
/// readable.
#[derive(Clone)]
pub struct IdleWatch {
    pub storage: Storage,
    /// The participant the nudge summons — the first one holding `edit_files`
    /// (rc3 D10/D11: a capability, not a name), falling back to slot 0 when
    /// nobody does, because a review-only session still deserves the nudge.
    /// Computed at spawn and refreshed with a live roster change; this field
    /// carries the current target rather than re-resolving it on every tick.
    ///
    /// An id to SUMMON with, not a stdin to write to. The nudge used to go
    /// straight into that stdin, which woke a generation the ring had not dealt:
    /// its rows posted, its completion carried a stale epoch and was discarded,
    /// and the busy flag was set for turn slot 0 whether or not slot 0 was this
    /// participant. Now the row is persisted and the ring is released with this
    /// id as a mention, so the wake is a real turn — dealt, marked and completed
    /// like every other.
    pub hands_participant_id: Option<i64>,
    pub ipav: Arc<tokio::sync::Mutex<IpavState>>,
    /// Bumped by `AppState::broadcast` on every user prompt. In-memory on
    /// purpose: a storage count races the first poll at session start.
    pub user_broadcasts: Arc<AtomicU64>,
}

#[derive(Clone)]
pub struct WatchdogRoster {
    pub scope: Arc<crate::agents::incarnation::Incarnation>,
    pub agents: Vec<(String, Weak<AgentLiveness>)>,
    pub hands_slug: Option<String>,
    pub idle_watch: Option<IdleWatch>,
    pub changing: bool,
}

pub(crate) type LiveWatchdogRoster = Arc<std::sync::Mutex<WatchdogRoster>>;

#[cfg(test)]
pub(crate) fn empty_roster() -> LiveWatchdogRoster {
    Arc::new(std::sync::Mutex::new(WatchdogRoster { scope: crate::agents::incarnation::Incarnation::new(), agents: vec![], hands_slug: None, idle_watch: None, changing: false }))
}

pub(super) async fn check_agent_stall(
    bridge: &Arc<SignalingBridge>,
    session_id: &str,
    slug: &str,
    activity: &ActivityTracker,
    scope: &Arc<crate::agents::incarnation::Incarnation>,
    observe: impl FnOnce() -> (u32, Duration),
) {
    // Read silence under the same lock as a turn's recovery. An earlier
    // sample cannot reinstate a stall after the completion touched liveness.
    let mut stalled = false;
    bridge.update_agent_health(session_id.to_string(), slug, |current| {
        let (tools, silent) = observe();
        let next = stall_decision(activity.is_busy_slug(slug), tools, silent, current, STALL_THRESHOLD);
        stalled = next.or(current) == Some("stalled");
        next
    });
    if stalled {
        if let Some(epoch) = activity.busy_epoch(slug) {
            if let Some(tx) = bridge.session_ring(session_id).await {
                // Best effort on this tick. A full queue is retried on
                // the next stalled tick. Silence itself proves nothing.
                let _ = tx.try_send(crate::core::sequencer::SequencerCommand::CheckStalled {
                    slug: slug.to_string(), epoch,
                }.from_incarnation(scope));
            }
        }
    }
}

/// Per-session watchdog loop. Holds `Weak<AgentLiveness>` per agent so it
/// self-terminates when its live roster registry is dropped — no leaked
/// task. Emits health only on change via the bridge registry, and runs the
/// idle-unflagged nudge (see [`IdleWatch`]).
///
/// The ten-minute visible-work check is separate from runtime health. Until the round-3 audit this doc also claimed it
/// "watches the peer-forward router (`router`): a dead router while agents are
/// live is an anomaly (forwarding is down) — warn + emit a router-health event
/// once." `core/router.rs` was deleted by task 14 and there has never been a
/// router-health event: a grep for one across `src/` returned exactly one hit,
/// that sentence. The claim survived its subject by four days and described a
/// monitor that does not exist, in the file that documents this session's
/// monitoring — so a reader checking whether forwarding was watched came away
/// believing it was. Nothing watches forwarding, and with one turn engine there
/// is no separate forwarder left to watch.
///
/// `agents` is keyed by participant SLUG, so a session with three participants
/// gets three health streams instead of two (rc3 D10 — it was a `Vec<(Author,
/// …)>`, and `Author` had exactly two agent variants; the type itself is now
/// deleted). `hands_slug` names the participant whose health the idle nudge is
/// suppressed on; `None` when this session has nobody that can act on it.
///
/// **This doc block has now produced two stale claims in one session** — the
/// phantom router-health watch above (round-3 F1) and the tense of that clause
/// (EYES, `a6ea28ff`), fourteen lines apart. Both were justifying asides about
/// subsystems that had been deleted, and neither was reachable by any check the
/// repo runs. If a third turns up, the block is the defect, not the sentence.
pub async fn run_stall_watchdog(
    session_id: String,
    roster: Weak<std::sync::Mutex<WatchdogRoster>>,
    activity: Arc<ActivityTracker>,
    bridge: Arc<SignalingBridge>,
) {
    watch_session(session_id, roster, activity, bridge, POLL_INTERVAL, IDLE_GRACE).await;
}

/// The loop of [`run_stall_watchdog`], with its two times as arguments so that a
/// test can run it.
pub(crate) async fn watch_session(
    session_id: String,
    roster: Weak<std::sync::Mutex<WatchdogRoster>>,
    activity: Arc<ActivityTracker>,
    bridge: Arc<SignalingBridge>,
    poll: Duration,
    idle_grace: Duration,
) {
    // Idle-unflagged tracking (loop-local; see `idle_unflagged_decision`).
    let mut idle_since: Option<Instant> = None;
    let mut nudged_at: Option<u64> = None;
    loop {
        tokio::time::sleep(poll).await;
        let Some(roster) = roster.upgrade() else { break };
        let snapshot = roster.lock().unwrap_or_else(|p| p.into_inner()).clone();
        drop(roster);
        if snapshot.changing { idle_since = None; continue; }
        let scope = snapshot.scope.clone();
        let Some(_lease) = scope.enter().await else { continue };
        let WatchdogRoster { agents, hands_slug, idle_watch, .. } = snapshot;
        for (slug, weak) in &agents {
            let Some(liveness) = weak.upgrade() else {
                continue; // this agent's pump has exited
            };
            check_agent_stall(&bridge, &session_id, slug, &activity, &scope,
                || (liveness.tools_in_flight(), liveness.idle_for())).await;
            check_visible_work(&activity, slug, &liveness).await;
            // Feedback #44/#45: a turn this long reads, from the tray, like a
            // stopped session. Say so ONCE per turn — as a row, which lands in
            // the chat now and interrupts nothing.
            if activity.is_busy_slug(slug) {
                if let Some((age, tools)) = liveness.take_long_turn(LONG_TURN) {
                    if let Some(storage) = bridge.storage_handle().await {
                        let _ = crate::core::post_system_notice(
                            &storage,
                            Some(&bridge),
                            &session_id,
                            crate::storage::MessageKind::SystemNotice,
                            format!(
                                "⏳ {slug} has been on one turn for {} min ({tools} tool call{} so \
                                 far) — it is working, not stopped. A typed message lands when \
                                 the turn ends; Pause interrupts it now.",
                                age.as_secs() / 60,
                                if tools == 1 { "" } else { "s" }
                            ),
                            None,
                        )
                        .await;
                    }
                }
            }
        }
        // ── Idle-unflagged watchdog (the "What happened?" fix) ──────────────
        // A session must always be either working or visibly asking. Bare
        // `Idle` past IDLE_GRACE with no pending tray row, after the first
        // user prompt, gets an attention chip + one HANDS nudge per
        // user-silence window. Detection is host-side because only the host
        // has post-settlement truth (a Stop hook fires before the final text
        // is routed and would false-block turns whose text wakes the peer).
        if let Some(idle_watch) = idle_watch.as_ref() {
            let state = activity.current();
            if state == SessionActivity::Idle {
                let since = *idle_since.get_or_insert_with(Instant::now);
                let broadcasts = idle_watch.user_broadcasts.load(Ordering::Acquire);
                // Only pay the (indexed) tray query once the cheap gates pass.
                let candidate = since.elapsed() >= idle_grace && broadcasts > 0;
                // Gates their reviewer did not read and is not shown any more:
                // nobody works on them, so neither they nor the cards about
                // them are a wait. Their asker has a way on of its own.
                let unread = if candidate { bridge.unread_gates(&session_id) } else { Vec::new() };
                let pending_tray = if candidate {
                    match idle_watch.storage.has_pending_tray_besides(&session_id, &unread).await {
                        // F9: an approved gate still EXECUTING is a wait too —
                        // the 09:09:51 nudge (s-e919d08c) fired during a
                        // two-minute `secrets-run` the user had just approved.
                        Ok(p) => p || bridge.has_running_gate(&session_id),
                        // Fail closed-to-quiet: a storage error must not spam
                        // chips/nudges off a guess.
                        Err(e) => {
                            warn!(session_id = %session_id, error = %e,
                                  "idle watchdog: pending-tray query failed; skipping tick");
                            true
                        }
                    }
                } else {
                    true // not a candidate yet — value unused beyond suppressing
                };
                // A filled halt slot is a DECLARED stop — every stop fills it
                // now (2026-08-15: "HALT means the floor is the user's"), so
                // idle-under-a-halt is the design, never the anomaly. Same
                // lazy gate and same fail-quiet posture as the tray query.
                // Every declared stop fills the session's HALT SLOT (agent
                // halts, provider-limit, error-streak, spin, the all-pass
                // yield, the round cap, consensus), so the slot is the one
                // suppression signal the nudge needs — a halted session is
                // declared, not stalled.
                let halted = if candidate {
                    match idle_watch.storage.session_halt(&session_id).await {
                        Ok(h) => h.is_some(),
                        Err(e) => {
                            warn!(session_id = %session_id, error = %e,
                                  "idle watchdog: halt-slot query failed; skipping tick");
                            true
                        }
                    }
                } else {
                    true
                };
                // Suppress the nudge when the participant it is addressed to is
                // down — it would be pushed into a dead stdin. Keyed on that
                // participant's slug (rc3 D10); no `hands_slug` means nobody can
                // act on the nudge, which is not the same as "the actor is
                // down", so the decision runs unsuppressed and the chip still
                // reaches the user.
                let hands_down = hands_slug.as_deref().is_some_and(|s| {
                    matches!(
                        bridge.current_agent_health(&session_id, s).as_deref(),
                        Some("dead") | Some("retrying") | Some("stalled")
                    )
                });
                let decision = idle_unflagged_decision(
                    candidate.then(|| since.elapsed()),
                    broadcasts,
                    pending_tray,
                    nudged_at,
                    hands_down,
                    halted,
                    activity.is_work_held(),
                    idle_grace,
                );
                // One call covers both directions: sets the chip while the
                // anomaly holds, clears it if a tray flag appears mid-idle
                // (legitimately waiting again). The bridge dedupes.
                bridge.notify_session_attention(
                    session_id.clone(),
                    (decision.chip && activity.idle_nudge_armed()).then_some("idle_unflagged"),
                );
                if decision.nudge {
                    // Re-verify at the send boundary: the user may have paused
                    // or spoken between the poll read and here.
                    if activity.current() == SessionActivity::Idle
                        && !activity.holds_wakes()
                        && activity.idle_nudge_due(since, idle_grace)
                    {
                        nudged_at = Some(broadcasts);
                        deliver_idle_nudge(&session_id, idle_watch, &bridge, &unread).await;
                    }
                } else if decision.chip && nudged_at == Some(broadcasts) {
                    // The wedge outlived this window's one nudge — measured in
                    // s-d6352684 (2026-08-15): a nudge-woken generation ended
                    // on prose with no tool, its completion was discarded
                    // outside the ring, and the session sat bannerless with
                    // the nudge spent. The net stops detecting and DECLARES:
                    // every stop is a HALT, even the stop nobody declared.
                    // Filling the slot flips `halted` on the next poll, so
                    // this fires once per wedge and never spams.
                    if activity.current() == SessionActivity::Idle
                        && !activity.holds_wakes()
                    {
                        let _ = bridge
                            .mark_awaiting_user_for(
                                session_id.clone(),
                                "system".to_string(),
                                idle_halt_reason(&unread),
                            )
                            .await;
                    }
                }
            } else {
                idle_since = None;
                // Transition out of Idle clears the chip (bridge dedupes, so
                // calling this every non-idle poll is a cheap no-op).
                bridge.notify_session_attention(session_id.clone(), None);
            }
        }
    }
}

/// The gates of an idle session that nobody reads, as the subject of a
/// sentence: "Gate a is" or "Gates a, b are".
fn unread_gates_are(unread: &[String]) -> String {
    let (gates, are) = if unread.len() == 1 { ("Gate", "is") } else { ("Gates", "are") };
    format!("{gates} {} {are}", unread.join(", "))
}

/// The reason of the halt the watchdog declares when its nudge went unanswered.
fn idle_halt_reason(unread: &[String]) -> String {
    if unread.is_empty() {
        return "This session went idle with nothing declared — no halt, no question, no gate — and the nudge \
                went unanswered. Send a message to resume."
            .to_string();
    }
    format!(
        "This session went idle and the nudge went unanswered. {} queued, not read by the reviewer and shown to \
         nobody any more; nothing runs. Send a message to resume: it also shows a queued gate to its reviewer again, \
         unless the gate's card was answered \"Drop it\".",
        unread_gates_are(unread)
    )
}

/// The nudge the executor reads.
fn idle_nudge(unread: &[String]) -> String {
    const DECLARE: &str = "Declare state now, with a \
        tool rather than bare prose: continue work the user already directed if any \
        remains; park a question with your recommendation (ask_user_choice); yield with \
        a reason (halt / mark_awaiting_user); or ask to close if the task is done. Never \
        invent a direction or new work to satisfy this nudge — if no user-given \
        direction exists, the right response IS the question: ask which direction.";
    if unread.is_empty() {
        return format!(
            "This session went idle with no question parked and no halt flag — the user cannot tell settled from \
             stalled. {DECLARE}"
        );
    }
    format!(
        "This session went idle. {} queued and shown to no reviewer any more, so waiting changes nothing: issue the \
         identical command again (for a close card: call close_session again) to have it shown, or \
         withdraw_question to drop it. bot-hq put a card about it in the user's tray, in the name of the gate's asker. \
         {DECLARE}",
        unread_gates_are(unread)
    )
}

/// Persist the chat-visible notice and the declare-state nudge as host rows,
/// then RELEASE THE RING with the executor summoned so it is dealt a real turn
/// that reads them (rc3 D19 — no stdin write; the body says why). Best-effort on
/// every edge: a failed insert degrades to the chip alone (already emitted by
/// the caller).
async fn deliver_idle_nudge(session_id: &str, idle_watch: &IdleWatch, bridge: &SignalingBridge, unread: &[String]) {
    let notice = if unread.is_empty() {
        "Session idled with no question or halt parked — nudged the executor to declare state.".to_string()
    } else {
        format!("Session idled. {} queued and shown to no reviewer any more — nudged the executor.", unread_gates_are(unread))
    };
    // TWO rows, because this site says two different things. NOTICE is the
    // one-line summary the user reads in the chat; NUDGE is the instruction
    // the executor reads. Before B5 Task 2 only NOTICE was recorded and NUDGE
    // went straight to stdin, so the chat's account of what the watchdog sent
    // was short by the entire instruction — the widest of the divergences.
    //
    // Both are host-authored — `origin = 'system'`, NULL participant (0044):
    // neither is anybody's turn output and there is no `system` roster row to
    // attribute them to. NOTICE used to go through the user-row writer and
    // reached every participant as `[user] Session idled…` — bot-hq in the
    // user's voice, the exact misattribution `speaker_of`'s doc forbids.
    crate::core::post_system_notice(
        &idle_watch.storage,
        Some(bridge),
        session_id,
        MessageKind::SystemNotice,
        notice,
        None,
    )
    .await;
    let phase = idle_watch.ipav.lock().await.current_phase;
    // No row, no wire. The chip is already up and NOTICE may already be in the
    // chat, so the user still sees that the session stalled.
    let Some(_nudge) = crate::core::post_system_notice(
        &idle_watch.storage,
        Some(bridge),
        session_id,
        MessageKind::SystemNotice,
        idle_nudge(unread),
        Some(Envelope::phase(phase.name()).with_system_prefix("[System: declare the session's state]")),
    )
    .await
    else {
        return;
    };
    // **The wake is a ring release, not a stdin write.** The nudge fires exactly
    // when no turn is coming — idle, nothing parked — so the row alone would sit
    // unread until the user typed, which is the one event this exists to spare
    // them. Releasing the ring deals a turn that reads the row off the backlog:
    // the participant is marked busy BY the ring (so the right one is marked,
    // and the chip stays clear while the nudge is unanswered), and its
    // completion is one the ring is expecting.
    //
    // Mentioned rather than left to the rotation: the nudge asks for a state
    // DECLARATION, and only the participant that can act on it should be woken
    // to give one.
    bridge
        .notify_ring_user_message(
            session_id,
            idle_watch.hands_participant_id.into_iter().collect(),
            // A targeted wake: the mention decides who is dealt, so the flag
            // is moot when the lookup succeeded. `true` keeps the pre-flag
            // fallback (reset to the front) for the degenerate no-id case —
            // the nudge asks for a state declaration and the front is the
            // participant that can give one.
            true,
            Vec::new(),
        )
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_default_watch_takes_ten_minutes_without_visible_work() {
        assert!(crate::storage::default_kind_matches("health", Some("no text and no tool call for 10 minutes")));
        assert!(!crate::storage::default_kind_matches("health", Some("stalled")));
    }

    #[tokio::test]
    async fn ten_minutes_without_visible_work_are_journaled_even_when_signals_arrive() {
        let bridge = SignalingBridge::new();
        let storage = Storage::memory().await.unwrap();
        bridge.set_storage(storage.clone()).await;
        let mut events = bridge.subscribe();
        let activity = ActivityTracker::new("w", Arc::new(false.into()), bridge.clone(), vec!["a".into()]);
        let live = AgentLiveness::new();
        let roster = empty_roster();
        roster.lock().unwrap().agents.push(("a".into(), Arc::downgrade(&live)));
        tokio::time::pause();
        activity.mark_busy_for_epoch("a", 1);
        let task = tokio::spawn(watch_session("w".into(), Arc::downgrade(&roster), activity.clone(), bridge.clone(),
            Duration::from_secs(1), IDLE_GRACE));
        tokio::task::yield_now().await;
        for seconds in [599, 1, 10] {
            live.signal();
            live.touch();
            tokio::time::advance(Duration::from_secs(seconds)).await;
            tokio::task::yield_now().await;
        }
        task.abort();
        tokio::time::resume();
        let journal = bridge.control_event_journal_for_tests();
        while let Ok(event) = events.try_recv() { journal.record(&event).await; }
        let page = storage.control_events_page(0, None, None, 20).await.unwrap();
        let quiet: Vec<_> = page.events.iter().filter(|e| e.kind == "health" &&
            e.detail.as_deref() == Some("no text and no tool call for 10 minutes")).collect();
        assert_eq!(quiet.len(), 1, "{page:?}");
        assert_eq!(quiet[0].agent.as_deref(), Some("a"));
        assert_eq!(bridge.current_agent_health("w", "a"), None);
    }

    #[tokio::test(start_paused = true)]
    async fn quiet_turn_checks_epoch_tools_commands_and_later_visible_work() {
        use crate::core::activity::BackgroundWork;
        let bridge = SignalingBridge::new();
        let tracker = ActivityTracker::new("w", Arc::new(false.into()), bridge, vec!["a".into(), "b".into()]);
        let live = AgentLiveness::new();
        let check = || check_visible_work(&tracker, "a", &live);
        let wait = |secs| tokio::time::advance(Duration::from_secs(secs));
        tracker.set_busy_slug("a", true); // orientation
        wait(900).await;
        check().await;
        assert_eq!(tracker.no_visible_work_ms(), None);
        tracker.mark_busy_for_epoch("a", 12);
        wait(599).await;
        check().await;
        assert_eq!(tracker.no_visible_work_ms(), None);
        wait(1).await;
        live.tool_started("example");
        check().await;
        assert_eq!(tracker.no_visible_work_ms(), None);
        live.tool_finished();
        tracker.set_background("a", Some(BackgroundWork::Reported(1)));
        check().await;
        assert_eq!(tracker.no_visible_work_ms(), None);
        tracker.set_background("a", None);
        let (epoch, at, census) = tracker.quiet_since("a").unwrap();
        tracker.set_background("a", Some(BackgroundWork::Reported(1)));
        tracker.report_quiet("a", epoch, at, census); // a command started after the census began
        assert_eq!(tracker.no_visible_work_ms(), None);
        tracker.set_background("a", None);
        let first = tracker.direct_work("a", 12);
        let second = tracker.direct_work("a", 12);
        drop(first);
        check().await;
        assert_eq!(tracker.no_visible_work_ms(), None);
        drop(second);
        tracker.set_paused(true);
        check().await;
        tracker.set_paused(false);
        assert_eq!(tracker.no_visible_work_ms(), None);
        tracker.visible_work("b", Some(12));
        check().await;
        assert_eq!(tracker.no_visible_work_ms(), Some(600_000));
        tracker.visible_work("a", Some(11)); // stale completion
        assert_eq!(tracker.no_visible_work_ms(), Some(600_000));
        tracker.visible_work("a", Some(12));
        assert_eq!(tracker.no_visible_work_ms(), None);
        wait(600).await;
        let (epoch, at, census) = tracker.quiet_since("a").unwrap();
        tracker.take_line("a").unwrap().stored(4);
        tracker.report_quiet("a", epoch, at, census); // late census
        assert_eq!(tracker.no_visible_work_ms(), None);
        wait(600).await;
        check().await;
        assert_eq!(tracker.no_visible_work_ms(), Some(600_000));
        tracker.mark_busy_for_epoch("a", 13);
        tracker.report_quiet("a", epoch, at, census);
        check().await;
        assert_eq!(tracker.no_visible_work_ms(), None);
        wait(600).await;
        check().await;
        assert_eq!(tracker.no_visible_work_ms(), Some(600_000));
        tracker.clear_busy_for_epoch("a", Some(13));
        assert_eq!(tracker.no_visible_work_ms(), None);
    }

    #[test]
    fn liveness_touch_and_tools() {
        let l = AgentLiveness::new();
        assert_eq!(l.tools_in_flight(), 0);
        l.tool_started("Bash");
        l.tool_started("Bash");
        assert_eq!(l.tools_in_flight(), 2);
        l.tool_finished();
        assert_eq!(l.tools_in_flight(), 1);
        l.reset_tools();
        assert_eq!(l.tools_in_flight(), 0);
        // Saturating: never underflow below 0.
        l.tool_finished();
        assert_eq!(l.tools_in_flight(), 0);
    }

    const T: Duration = Duration::from_secs(90);
    const PAST: Duration = Duration::from_secs(120); // > threshold
    const FRESH: Duration = Duration::from_secs(5); // < threshold

    /// Feedback #44(2) / EYES P7: the snapshot names the turn's latest tool
    /// while it runs, and once the turn ends the next one starts with none — a
    /// Pause early in a turn must not name the previous turn's tool.
    #[test]
    fn a_snapshot_names_this_turns_tool_and_no_earlier_one() {
        let l = AgentLiveness::new();
        assert_eq!(l.snapshot().turn_age, None, "between turns there is no turn age");
        l.turn_opened();
        l.tool_started("Bash");
        let s = l.snapshot();
        assert_eq!(s.tools_in_flight, 1);
        assert_eq!(s.last_tool.as_ref().map(|(n, _)| n.as_str()), Some("Bash"));
        assert!(s.turn_age.is_some());
        l.tool_finished();
        assert_eq!(l.snapshot().tools_in_flight, 0, "returned, so no longer running");
        l.reset_tools();
        l.turn_opened();
        assert_eq!(l.snapshot().last_tool, None, "a new turn starts with no tool");
    }

    /// Feedback #44/#45: a long turn is announced ONCE, counts its tool calls,
    /// and the clock stops at the turn's end.
    #[test]
    fn a_long_turn_is_announced_once_per_turn() {
        let lv = AgentLiveness::new();
        assert!(lv.take_long_turn(Duration::ZERO).is_none(), "no turn in flight");
        lv.turn_opened();
        lv.tool_started("Bash");
        lv.tool_started("Bash");
        assert_eq!(lv.take_long_turn(Duration::ZERO).map(|(_, t)| t), Some(2));
        assert!(lv.take_long_turn(Duration::ZERO).is_none(), "once per turn");
        lv.reset_tools();
        assert!(lv.take_long_turn(Duration::ZERO).is_none(), "the turn ended");
        lv.turn_opened();
        assert_eq!(lv.take_long_turn(Duration::ZERO).map(|(_, t)| t), Some(0), "a new turn re-arms");
        lv.turn_opened();
        assert!(lv.take_long_turn(Duration::from_secs(3600)).is_none(), "not long yet");
    }

    #[test]
    fn stall_decision_flags_busy_silent_no_tool() {
        // Running + busy + silent past threshold + no tool → Stalled.
        assert_eq!(stall_decision(true, 0, PAST, Some("running"), T), Some("stalled"));
        // None (no transition yet) is treated as running.
        assert_eq!(stall_decision(true, 0, PAST, None, T), Some("stalled"));
    }

    #[test]
    fn stall_decision_suppressed_by_tool_in_flight() {
        // A long tool call (no events while it runs) must NOT flag stalled.
        assert_eq!(stall_decision(true, 1, PAST, Some("running"), T), None);
    }

    #[test]
    fn stall_decision_needs_busy_and_silence() {
        // Idle agent (not busy) is expected to be silent → not stalled.
        assert_eq!(stall_decision(false, 0, PAST, Some("running"), T), None);
        // Busy but recently active → not stalled.
        assert_eq!(stall_decision(true, 0, FRESH, Some("running"), T), None);
    }

    #[test]
    fn stall_decision_recovers_from_stalled() {
        // Was stalled, now active (fresh) → back to running.
        assert_eq!(stall_decision(true, 0, FRESH, Some("stalled"), T), Some("running"));
        // Was stalled, tool now in flight → recovered.
        assert_eq!(stall_decision(true, 1, PAST, Some("stalled"), T), Some("running"));
        // Still stalled → no re-emit (only on change).
        assert_eq!(stall_decision(true, 0, PAST, Some("stalled"), T), None);
    }

    const GRACE: Duration = Duration::from_secs(90);
    const OVER: Option<Duration> = Some(Duration::from_secs(120));
    const UNDER: Option<Duration> = Some(Duration::from_secs(30));

    #[test]
    fn idle_decision_fires_after_grace_with_task_and_no_flag() {
        let d = idle_unflagged_decision(OVER, 3, false, None, false, false, false, GRACE);
        assert_eq!(d, IdleDecision { chip: true, nudge: true });
    }

    #[test]
    fn idle_decision_quiet_before_first_prompt() {
        // The pre-first-task wait is legitimate — never chip, never nudge.
        let d = idle_unflagged_decision(OVER, 0, false, None, false, false, false, GRACE);
        assert_eq!(d, IdleDecision { chip: false, nudge: false });
    }

    #[test]
    fn idle_decision_quiet_under_grace_or_not_idle() {
        assert!(!idle_unflagged_decision(UNDER, 3, false, None, false, false, false, GRACE).chip);
        assert!(!idle_unflagged_decision(None, 3, false, None, false, false, false, GRACE).chip);
    }

    #[test]
    fn idle_decision_suppressed_by_pending_tray() {
        // A parked question/halt/gate = legitimately waiting on the user.
        let d = idle_unflagged_decision(OVER, 3, true, None, false, false, false, GRACE);
        assert_eq!(d, IdleDecision { chip: false, nudge: false });
    }

    /// F9 (week 35): an APPROVED gate whose command is still executing marks
    /// the session as running one; the poll ORs that into `pending_tray`, so
    /// the two-minute `secrets-run` after its approval no longer draws a
    /// nudge. The mark clears on the guard's drop, whichever way the run ends.
    #[test]
    fn a_running_gate_counts_as_pending_until_its_guard_drops() {
        let bridge = SignalingBridge::new();
        assert!(!bridge.has_running_gate("s1"));
        let guard = bridge.note_gate_running("s1", "gate-1", std::time::Duration::from_secs(120));
        assert!(bridge.has_running_gate("s1"));
        assert!(!bridge.has_running_gate("s2"), "per session");
        // What the poll computes with the mark up: pending, so no nudge.
        let pending = bridge.has_running_gate("s1");
        assert_eq!(
            idle_unflagged_decision(OVER, 3, pending, None, false, false, false, GRACE),
            IdleDecision { chip: false, nudge: false }
        );
        drop(guard);
        assert!(!bridge.has_running_gate("s1"));
        assert!(idle_unflagged_decision(OVER, 3, bridge.has_running_gate("s1"), None, false, false, false, GRACE).nudge);
    }

    /// An idle session whose gate nobody is shown any more: the nudge and the
    /// halt name the gate, and neither says that no gate waits.
    #[test]
    fn an_idle_session_is_told_of_the_gate_nobody_reads() {
        let one = ["gate-1".to_string()];
        let nudge = idle_nudge(&one);
        assert!(nudge.starts_with("This session went idle. Gate gate-1 is queued and shown to no reviewer any more,"), "{nudge}");
        assert!(nudge.contains("issue the identical command again") && nudge.contains("withdraw_question") && nudge.contains("Declare state now"), "{nudge}");
        assert!(!nudge.contains("no question parked"), "a card about it is parked: {nudge}");
        let halt = idle_halt_reason(&["gate-1".to_string(), "gate-2".to_string()]);
        assert!(halt.contains("Gates gate-1, gate-2 are queued, not read") && !halt.contains("no gate"), "{halt}");
        assert!(halt.ends_with("unless the gate's card was answered \"Drop it\"."), "{halt}");
        assert!(idle_nudge(&[]).starts_with("This session went idle with no question parked and no halt flag"));
        assert!(idle_halt_reason(&[]).contains("no halt, no question, no gate"));
    }

    #[test]
    fn idle_decision_nudges_once_per_user_silence_window() {
        // Already nudged at broadcast #3 → chip stays, nudge doesn't repeat.
        let d = idle_unflagged_decision(OVER, 3, false, Some(3), false, false, false, GRACE);
        assert_eq!(d, IdleDecision { chip: true, nudge: false });
        // A new user prompt (count moved to 4) re-arms the nudge.
        let d = idle_unflagged_decision(OVER, 4, false, Some(3), false, false, false, GRACE);
        assert_eq!(d, IdleDecision { chip: true, nudge: true });
    }

    #[test]
    fn idle_decision_chip_only_when_hands_down() {
        // A dead/retrying/stalled HANDS can't answer — chip without nudge,
        // and the nudge stays un-consumed (nudged_at untouched by caller) so
        // recovery gets exactly one.
        let d = idle_unflagged_decision(OVER, 3, false, None, true, false, false, GRACE);
        assert_eq!(d, IdleDecision { chip: true, nudge: false });
    }

    #[test]
    fn idle_decision_suppressed_while_the_work_is_held() {
        // A meeting work hold is a declared stop the user owns (B(a)): no
        // chip, no nudge, until Resume work.
        let d = idle_unflagged_decision(OVER, 3, false, None, false, false, true, GRACE);
        assert!(!d.chip && !d.nudge, "{d:?}");
    }

    #[test]
    fn idle_decision_suppressed_while_a_halt_is_declared() {
        // A filled halt slot is a DECLARED stop (2026-08-15: every stop is a
        // HALT) — idle under a banner is the design, never the anomaly, so no
        // chip and no nudge, exactly like a pending tray row. (The retired
        // `declare_working` used to be the suppression here; the halt slot
        // replaced it.)
        let d = idle_unflagged_decision(OVER, 3, false, None, false, true, false, GRACE);
        assert_eq!(d, IdleDecision { chip: false, nudge: false });
    }

    #[test]
    fn stall_decision_never_overrides_supervisor() {
        // Retrying/Dead are supervisor-owned — the watchdog leaves them alone,
        // even if the agent looks stalled by the silence heuristic.
        assert_eq!(stall_decision(true, 0, PAST, Some("retrying"), T), None);
        assert_eq!(stall_decision(true, 0, PAST, Some("dead"), T), None);
    }

    #[tokio::test]
    async fn the_idle_nudge_writes_the_notice_and_the_nudge_as_two_rows() {
        // This site says two different things: NOTICE is the user's one-line
        // summary, NUDGE is Brian's instruction. Before B5 Task 2 only NOTICE
        // was recorded and NUDGE went straight to stdin, so the chat's account
        // of what the watchdog sent was incomplete by the whole instruction.
        let storage = Storage::memory().await.unwrap();
        storage.create_session("s1", "t", None).await.unwrap();
        let ipav = Arc::new(tokio::sync::Mutex::new(IpavState::default()));
        ipav.lock().await.advance(crate::core::ipav::IpavPhase::Apply);
        let idle_watch = IdleWatch {
            storage: storage.clone(),
            hands_participant_id: Some(1),
            ipav,
            user_broadcasts: Arc::new(AtomicU64::new(1)),
        };
        let bridge = SignalingBridge::new();
        // The ring, so the wake can be observed where it now happens.
        let (ring_tx, mut ring_rx) = tokio::sync::mpsc::channel(4);
        bridge
            .register_session_sequencer("s1".to_string(), ring_tx)
            .await;
        deliver_idle_nudge("s1", &idle_watch, &bridge, &[]).await;

        let rows = storage.channel_after("s1", 0, 100).await.unwrap().rows;
        assert_eq!(rows.len(), 2, "NOTICE and NUDGE are separate messages");
        // Host-authored too (round 7): the notice is bot-hq's one-line summary,
        // and until it posted as `system` every participant read it as
        // `[user] Session idled…` — the user "saying" a thing bot-hq did.
        assert_eq!(rows[0].origin, "system", "the notice is bot-hq talking, not the user");
        assert!(rows[0].participant_id.is_none());
        assert!(rows[0].content.starts_with("Session idled"));
        // The nudge is host-authored: `system` origin, no participant (0044).
        // rc3 D23: it renders `[system]` on the wire, and that matters here more
        // than anywhere — the nudge is bot-hq talking, and an agent that reads it
        // as the USER has been handed a fabricated instruction.
        assert_eq!(rows[1].origin, "system");
        assert!(rows[1].participant_id.is_none());
        let wire = crate::storage::PersistedMessage::from_row(&rows[1]).wire();
        assert!(wire.contains("[PHASE: Apply]\n[System:"), "host prompt was quoted: {wire}");
        assert!(rows[1].content.starts_with("This session went idle"));
        assert!(rows[1].content.contains("Never invent a direction or new work"), "the full instruction stays visible in chat");

        // **And the wake is a ring RELEASE, mentioning the participant that can
        // answer it.** It used to be a write into that participant's stdin,
        // which opened a generation the ring had not dealt: rows posted, the
        // completion carried a stale epoch and was discarded, and the busy flag
        // went to turn slot 0 whoever slot 0 happened to be. The nudge only
        // works if something wakes — it fires when no turn is coming — so the
        // wake stays; what changed is that the ring makes it a real turn.
        match ring_rx.try_recv() {
            Ok(crate::core::sequencer::SequencerCommand::UserMessage {
                mentions,
                restarts_rotation,
                ..
            }) => {
                assert_eq!(
                    mentions,
                    vec![1],
                    "the nudge asks for a state declaration, so it summons the \
                     participant that can give one"
                );
                assert!(
                    restarts_rotation,
                    "the nudge keeps the reset fallback for the no-id case"
                );
            }
            other => panic!("the idle nudge did not release the ring: {other:?}"),
        }
        assert!(
            ring_rx.try_recv().is_err(),
            "one wake, not one per row — the NOTICE is not addressed to anyone"
        );
    }
}
