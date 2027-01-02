//! `AppState`: top-level handle the UI layer holds.

use crate::agents::turn_cut::TurnCut;
use crate::core::activity::ActivityTracker;
use crate::core::broadcast::{broadcast_user_message, Authored};
use crate::core::close_learnings;
use crate::core::ipav::IpavPhase;
use crate::core::session::{spawn_existing_session, SessionAgent, SessionHandle};
use crate::core::worktree_close::{DeleteWord, WorktreeFate};
use crate::paths::Paths;
use crate::signaling::{SignalingBridge, SignalingEvent, SignalingServer};
use crate::storage::{MessageKind, Session, Storage};
use anyhow::{Context, Result};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use tauri::Emitter;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex};

/// Wire-only directive prepended to the first user message after a cancel
/// (interrupt redesign, Batch 3.1) so the `--resume`d agent reconciles any
/// partial state the force-interrupted turn left behind before acting.
const RECONCILE_DIRECTIVE: &str = "[System: your previous turn was force-interrupted (Stop). \
     Before acting on the message below, run `git status` to check the workspace and clear any \
     stale lock files or partial writes the interrupted operation may have left (e.g. a leftover \
     .git/index.lock).]";

/// The host-authored notice `resume_session` broadcasts when the user clicks
/// Resume on a paused session. Travels the normal `broadcast` path, so the
/// reconcile directive (if the pause came from a Stop) is prepended wire-only.
/// Nothing is "held" during a pause any more (rc3 D19 — every message is a
/// row, delivered off each participant's cursor): rows posted while paused
/// simply precede this notice in the participant's next batch, which is what
/// the text now says instead of promising a flush that does not exist.
pub(crate) const RESUME_NOTICE: &str = "▶ Resumed. Continue exactly where you left off — \
     finish your in-flight task. Anything posted while the session was paused \
     (peer messages, question answers) is in this same batch, above this line; \
     fold it in before proceeding.";

/// How long to wait for an interrupted agent to honor a `control_request` and go
/// idle before escalating to a SIGKILL. The interrupt keeps the process alive
/// (warm cache, no respawn); the SIGKILL fallback covers a dropped interrupt or a
/// wedged agent.
const INTERRUPT_ESCALATION: std::time::Duration = std::time::Duration::from_secs(2);
/// How long a Pause waits for the owner of a runtime it ended to reap it
/// before the session may read Paused (#216, EYES 89e0f230).
const PAUSE_EXIT_CONFIRMATION: std::time::Duration = std::time::Duration::from_secs(5);

/// Outcome of initiating a cancel (`AppState::cancel_session_turn`).
pub enum CancelOutcome {
    /// The session wasn't live (no-op). Nothing more to do.
    Done,
    /// An atomic command is active or a slow pump may have one queued. The
    /// cancel is deferred. The caller polls the guard until it clears (or a
    /// timeout), THEN runs `interrupt_then_escalate` so the working tree isn't left
    /// half-written. `Cancelling` is already set, so the UI shows "Cancelling…"
    /// for the whole window.
    Deferred(Arc<crate::core::AtomicWork>, PauseTicket),
    /// The common path: the caller spawns a detached task that runs
    /// `interrupt_then_escalate` — a `control_request` interrupt (abort the turn,
    /// keep the process: warm cache, no respawn) with a ~2s SIGKILL fallback.
    /// `Cancelling` is already set.
    Interrupting(PauseTicket),
}

/// The Pause a cancel latched, taken with the latch under the sessions lock
/// (#216, EYES 8ab2bcc6): its generation and the runtimes it is about —
/// `(slug, incarnation id)`. Its escalation acts only while that Pause
/// stands, and only on those runtimes: a worker that starts after a Resume,
/// a newer Pause or a replacement runtime does nothing to them.
#[derive(Clone, Debug)]
pub struct PauseTicket {
    generation: u64,
    runtimes: Vec<(String, String)>,
    /// What the Pause's database record is written with (#199) — `None` for
    /// a ticket made outside `cancel_session_turn_inner`.
    stamp: Option<crate::core::pause_record::PauseStamp>,
}

impl PauseTicket {
    fn of(handle: &SessionHandle, generation: u64) -> Self {
        let runtimes = handle.agents().map(|a| (a.slug.clone(), a.handle.incarnation().id().to_string())).collect();
        Self { generation, runtimes, stamp: None }
    }

    fn owns(&self, agent: &SessionAgent) -> bool {
        self.runtimes.iter().any(|(slug, id)| *slug == agent.slug && id == agent.handle.incarnation().id())
    }

    /// Does the Pause of this ticket still stand in `handle`?
    fn stands(&self, handle: &SessionHandle) -> bool {
        handle.activity.is_paused() && handle.activity.pause_generation() == self.generation
    }
}

/// How long a cancel waits for an in-flight atomic op (git commit / push /
/// migration) to clear before interrupting anyway. A hung op still gets
/// cancelled — the SIGKILL fallback reaps it — but the working tree is given
/// this long to not be left half-written.
pub const ATOMIC_OP_DEFERRAL_CAP: std::time::Duration = std::time::Duration::from_secs(8);

/// Wait for `flag` (the in-atomic-tool marker) to clear, polling lock-free every
/// 100 ms, up to `cap`. Returns `(waited_ms, capped)` — `capped` when the op was
/// still running at the deadline. Pure enough to test with a flag a task
/// clears; the wait used to be inlined in the Tauri command (round 11).
pub async fn await_atomic_op_or_cap(
    flag: &crate::core::AtomicWork,
    cap: std::time::Duration,
) -> (u64, bool) {
    let started = tokio::time::Instant::now();
    let deadline = started + cap;
    let mut capped = false;
    while flag.pending() {
        if tokio::time::Instant::now() >= deadline {
            capped = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    (started.elapsed().as_millis() as u64, capped)
}

/// Outcome of a cancel's interrupt→SIGKILL escalation, decided AFTER the
/// interrupt window. Pure (see [`AppState::escalation_outcome`]) so the
/// honored > superseded > sigkill precedence is unit-tested without a live session.
#[derive(Debug, PartialEq, Eq)]
enum EscalationOutcome {
    /// Every agent went idle in time — the interrupt was honored, process kept.
    InterruptHonored,
    /// A user message arrived during the window — it already aborted the stuck
    /// turn, so skip the SIGKILL (don't kill the user's fresh turn + warm cache).
    SupersededByUser,
    /// Interrupt not honored and not superseded — force-kill as the fallback.
    Sigkill,
}

/// One step of `broadcast`'s auto-heal respawn loop. Pure (see
/// [`AppState::broadcast_deliver_step`]) so the bounded-retry + branch logic is
/// unit-tested without a live session.
#[derive(Debug, PartialEq, Eq)]
enum DeliverStep {
    /// Healthy (or absent — errors at the `get` after the loop) → deliver under
    /// the current lock hold.
    Deliver,
    /// Present but stale and under the retry cap → respawn, then re-check.
    Respawn,
    /// Present but stale and the retry cap is hit → deliver best-effort (the send
    /// logs on failure) rather than loop forever.
    GiveUpBestEffort,
}

/// Everything an out-of-band tray answer does to a live session, decided in one
/// place from the three facts that bear on it: whether the session holds wakes
/// (the pause latch), whether the bridge managed to record the answer, and
/// whether any participant is mid-turn. Pure (see [`AppState::tray_wake`]) so
/// every combination is unit-tested without a live session.
///
/// Independent flags rather than an enum of named cases, because the bug this
/// replaced was exactly a case that bundled them. Gating the whole block on a
/// recorded row skipped the halt clear along with the send, leaving the session
/// parked on a question the user had already answered.
///
/// **The `deliver` flag this struct used to carry is gone, and that is rc3
/// D34.** It interrupted every agent (`tray-answer-preempt`, issues.md #27) and
/// reset the ring — so answering a parked question threw away the holder's
/// in-flight turn: the epoch moved and its completion was discarded on arrival.
/// #27's evidence was real (s-b69a5c01: an agent finishing a deliverable while
/// its superseding answer sat unread), but the cure predates the decree that
/// **Pause is the only real interrupt**. The answer row is already persisted by
/// the time this table is consulted, and delivery is a PULL — the next handover
/// drains it — so a running ring needs nothing from us: the answer frames the
/// next turn instead of aborting the current one. Only an IDLE ring needs a
/// wake, or the answer sits unread forever.
#[derive(Debug, PartialEq, Eq)]
struct TrayWake {
    /// Lift the tracker's awaiting flag (`clear_awaiting`, the input-lock
    /// driver — NOT the session's halt slot, which `user_responded` owns).
    /// Always — the user answered, and that stays true whatever happened to
    /// the row afterwards.
    clear_awaiting: bool,
    /// Wake an idle ring so the answer is read (`user_responded`, the D28 single
    /// entry point). Needs a receipt — waking with nothing behind it hands out a
    /// turn over an empty backlog — and needs the ring NOT running: waking a
    /// running ring is the interrupt D34 removed.
    release: bool,
}

/// Max respawn attempts in `broadcast`'s auto-heal loop before delivering
/// best-effort. Bounds a pathological respawn→stale→respawn cycle.
const BROADCAST_MAX_RESPAWNS: u32 = 3;

/// One staged tray answer: `(choice_id, the option the user picked)`. The pair
/// `send_user_response` destructures at its resolve loop.
type StagedPick = (String, String);

/// What the Stage toggle holds for one session: the typed message, and the tray
/// answers staged alongside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedResponse {
    /// Which staging this is: the same words staged again are another one. In
    /// the slot it is always set; a reading handed back without it is held
    /// against the slot by its content.
    pub id: Option<String>,
    pub text: String,
    pub picks: Vec<StagedPick>,
    // Host metadata only. Never sent to, or taken from, the composer.
    pub(crate) pick_since: HashMap<String, String>,
}

impl StagedResponse {
    fn new(text: String, picks: Vec<StagedPick>) -> Self {
        Self { id: Some(uuid::Uuid::new_v4().to_string()), text, picks, pick_since: HashMap::new() }
    }

    /// Is `self`, which a caller read, what the slot holds now?
    fn is_still(&self, held: &StagedResponse) -> bool {
        match &self.id {
            Some(id) => held.id.as_ref() == Some(id),
            None => self.text == held.text && self.picks == held.picks,
        }
    }
}

/// A send owns its response until it settles. The editable slot can
/// already hold the next one, even one with identical words.
#[derive(Default)]
struct Stages {
    slots: HashMap<String, StagedResponse>,
    taken: HashMap<String, StagedResponse>,
}

impl Stages {
    async fn persist_edit(&self, storage: &Storage, session: &str, next: Option<&str>) -> Result<()> {
        let taken = self.taken.get(session).map(|a| a.text.as_str());
        let pending = next.map(|text| joined_stage_text(taken.unwrap_or_default(), text));
        if pending.as_ref().is_some_and(|text| text.len() > crate::storage::WIRE_BODY_CLAMP_BYTES) {
            anyhow::bail!("The previous staged message is being delivered. Together the messages exceed the paste limit. Please try again in a moment.");
        }
        if let Err(error) = storage.set_staged_message(session, pending.as_deref().or(taken)).await {
            // The taken prefix is fixed under this lock. Empty and absent
            // both restore no words. Picks live only in the editable slot.
            let before = self.slots.get(session).map_or("", |s| s.text.as_str());
            if before != next.unwrap_or_default() {
                return Err(error);
            }
            tracing::warn!(?error, session, "could not refresh unchanged staged words");
        }
        Ok(())
    }
}

fn joined_stage_text(first: &str, second: &str) -> String {
    match (first.is_empty(), second.is_empty()) {
        (true, _) => second.to_owned(),
        (_, true) => first.to_owned(),
        _ => format!("{first}\n\n{second}"),
    }
}

impl StagedResponse {
    fn followed_by(mut self, newer: Self) -> Self {
        let replaced: HashSet<_> = newer.picks.iter().map(|(id, _)| id.as_str()).collect();
        self.picks.retain(|(id, _)| !replaced.contains(id.as_str()));
        self.picks.extend(newer.picks);
        self.pick_since.extend(newer.pick_since);
        self.id = Some(uuid::Uuid::new_v4().to_string());
        self.text = joined_stage_text(&self.text, &newer.text);
        self
    }
}

/// Refuses a change of the stage slot when it no longer holds what the caller
/// `read`; one that read nothing replaces as it always did.
fn still_as_read(slots: &HashMap<String, StagedResponse>, session_id: &str, read: Option<&Option<StagedResponse>>) -> Result<()> {
    let stands = match (read, slots.get(session_id)) {
        (None, _) | (Some(None), None) => true,
        (Some(Some(read)), Some(held)) => read.is_still(held),
        _ => false,
    };
    if !stands {
        anyhow::bail!("what is staged was delivered or changed a moment ago; look again");
    }
    Ok(())
}

/// Boundaries in a row a stage may fail to deliver before the ring stops being
/// re-armed for it (see `AppState::staged_attempts`).
pub const STAGED_DELIVERY_MAX_ATTEMPTS: u8 = 3;

/// **How a user message arrived — the one axis that decides whether it aborts an
/// in-flight turn.**
///
/// The user's design, and the reason the Stage feature exists at all: *"staged
/// messages should never interrupt the agents. It squeezes itself in the flow
/// without interrupting anything. The Pause button is the only real interrupt."*
///
/// A typed Send is the always-typeable unblock's spine — it must take effect NOW
/// rather than queue behind a turn in flight, so it fires a warm
/// `control_request` interrupt at every agent first. A STAGED message is the
/// opposite instrument: the user chose to queue it, and `deliver_staged` already
/// waits for a turn boundary to release it. Sharing `broadcast` meant it also
/// shared the preempt, so the queued message detonated on arrival — aborting the
/// very turn it had politely waited for. The wait made it worse, not better:
/// the boundary notification is async, so by delivery time the ring has usually
/// dealt the NEXT turn, and that fresh turn is what got cut.
///
/// This is rc3 D34's decree ("Pause is the only real interrupt") reaching the
/// one path D34 did not cover. D34 deleted the `tray-answer-preempt` outright
/// because a tray click is never urgent; the preempt here cannot be deleted,
/// because a typed Send legitimately needs it — so the decision is named instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserSend {
    /// The user pressed Send (or an equivalent immediate action). Preempts.
    Typed,
    /// A staged message released at a turn boundary. Never preempts.
    Staged,
}

impl UserSend {
    /// Whether this delivery may abort an in-flight turn.
    ///
    /// Extracted so the decision is a value a test can assert rather than a
    /// branch buried in `broadcast_as` — conventions.md's "pin the WIRE" rule.
    /// The two call sites that choose a variant are pinned separately.
    pub fn preempts(self) -> bool {
        matches!(self, UserSend::Typed)
    }

    /// Whether this delivery may abort a turn RIGHT NOW: never while the
    /// participants orient (feedback #10). An interrupt then aborts the boot
    /// response, the pump reports it as oriented, and READY claims agents are
    /// oriented that were cut off — every plugin-created session did this with
    /// its first prompt. What the message needs is the ring's boot hold, which
    /// delivers it after READY. Callers go through `SessionHandle::preempts`,
    /// which reads the session's own flag.
    pub fn preempts_while(self, booting: bool) -> bool {
        self.preempts() && !booting
    }
}

/// What an interrupt sent to `slug` now ends: `why` for a turn the ring dealt,
/// [`TurnCut::PausedStray`] for one that started by itself and is met by a
/// Pause, nothing for a participant at rest. Read BEFORE the interrupt, whose
/// completion clears both flags.
fn turn_cut_by(handle: &SessionHandle, slug: &str, why: TurnCut) -> Option<TurnCut> {
    if handle.activity.is_busy_slug(slug) {
        return Some(why);
    }
    handle.activity.stray_in_flight(slug).map(|_| if why == TurnCut::Pause { TurnCut::PausedStray } else { why })
}

/// A liveness reading as the cancel row records it (feedback #44(2)).
fn press_snapshot_from(
    holder: &str,
    s: &crate::core::watchdog::LivenessSnapshot,
) -> crate::storage::PressSnapshot {
    let ms = |d: std::time::Duration| i64::try_from(d.as_millis()).unwrap_or(i64::MAX);
    crate::storage::PressSnapshot {
        holder: holder.to_string(),
        turn_age_ms: s.turn_age.map(ms),
        tools_in_flight: i64::from(s.tools_in_flight),
        last_tool: s.last_tool.as_ref().map(|(name, _)| name.clone()),
        last_tool_age_ms: s.last_tool.as_ref().map(|(_, ago)| ms(*ago)),
        last_event_age_ms: ms(s.idle_for),
    }
}

/// The chat row a Pause posts when a participant was mid-turn (feedback
/// #44(2)): what the turn was doing when it was cut — for the user reading the
/// chat, and for the agent reading it back on resume. A tool is called running
/// only while one is in flight (EYES P7). During boot nobody holds a turn —
/// every participant is orienting — so the row says that instead.
fn pause_notice(s: &crate::storage::PressSnapshot, booting: bool) -> String {
    if booting {
        return "⏸ Paused during boot, while the participants were still orienting.".to_string();
    }
    let age = s
        .turn_age_ms
        .map(|ms| format!(" ({} in)", short_duration(ms)))
        .unwrap_or_default();
    let tool = match (s.last_tool.as_deref(), s.last_tool_age_ms) {
        (Some(name), Some(ago)) if s.tools_in_flight > 0 => format!(
            "{} running ({name}, started {} ago)",
            if s.tools_in_flight == 1 { "1 tool".to_string() } else { format!("{} tools", s.tools_in_flight) },
            short_duration(ago)
        ),
        (Some(name), Some(ago)) => {
            format!("no tool running (the last, {name}, started {} ago)", short_duration(ago))
        }
        _ if s.tools_in_flight > 0 => format!("{} tool call(s) running", s.tools_in_flight),
        _ => "no tool call yet this turn".to_string(),
    };
    format!(
        "⏸ Paused while {} held the turn{age}: {tool}; last activity {} ago.",
        s.holder,
        short_duration(s.last_event_age_ms)
    )
}

/// `45s`, `4m 02s`, `1h 07m` — a duration a person reads at a glance.
fn short_duration(ms: i64) -> String {
    let secs = ms.max(0) / 1000;
    match secs {
        s if s < 60 => format!("{s}s"),
        s if s < 3600 => format!("{}m {:02}s", s / 60, s % 60),
        s => format!("{}h {:02}m", s / 3600, (s % 3600) / 60),
    }
}

/// A controller's own broadcast, a resume.
#[derive(Clone, Copy)]
struct Controlled<'a> {
    claim: &'a crate::signaling::ControlClaim,
    /// `None` releases whatever halt stands.
    checked: Option<Checked<'a>>,
}

/// A resume bound to the halt its caller read.
#[derive(Clone, Copy)]
struct Checked<'a> {
    /// The one it may release; `None`: none stood.
    halt: Option<&'a crate::storage::HaltSnapshot>,
    did: &'a std::sync::Mutex<Resumed>,
}

impl Checked<'_> {
    fn did(&self, note: impl FnOnce(&mut Resumed)) {
        note(&mut self.did.lock().unwrap());
    }
}

/// What a checked resume did, also one that failed later.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Resumed {
    /// It started the runtime itself: another caller's start is not one.
    pub started: bool,
    pub pause_lifted: bool,
    pub halt_released: bool,
    /// The ring took the release, so a turn may be dealt. Not when a halt that
    /// came meanwhile stands.
    pub ring_released: bool,
    /// Nothing stands any more, and the ring did not take the release.
    pub ring_missed: bool,
    /// The last halt read failed, so the ring was left at rest.
    pub halt_unreadable: bool,
}

/// What a resume says that found another halt than the one its caller read.
const HALT_CHANGED: &str = "the session's halt changed after it was read; read session and decide again";

/// Whether a temporary halt's wake instant has passed.
fn halt_wake_due(halt: &crate::storage::HaltSnapshot) -> bool {
    let at = halt.wake_at.as_deref().and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok());
    at.is_some_and(|at| at <= chrono::Utc::now())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionStart { Explicit, View, QuietDriver }

enum RegistryDriverClose<'a> {
    Unregister(&'a str),
    DeleteOrReconcile,
}

pub struct AppState {
    pub paths: Paths,
    pub storage: Storage,
    pub bridge: Arc<SignalingBridge>,
    pub signaling_addr: SocketAddr,
    pub signaling_server: Mutex<Option<SignalingServer>>,
    pub sessions: Mutex<HashMap<String, SessionHandle>>,
    /// Serializes the spawn path in `ensure_session_started` so two
    /// concurrent calls for the same session (e.g. a double-mount of the
    /// session view firing `respawn_session` twice) can't both pass the
    /// contains_key check and spawn two rosters — the second insert
    /// would overwrite the first handle and orphan its subprocesses (untracked,
    /// so close_session can't reap them). Only the spawn path takes this; the
    /// fast already-running check short-circuits before acquiring it.
    spawn_gate: Mutex<()>,
    pub(crate) project_driver_gate: Mutex<()>,
    #[cfg(test)]
    session_starter: std::sync::Mutex<Option<Arc<dyn Fn(String, bool) -> futures::future::BoxFuture<'static, Result<SessionHandle>> + Send + Sync>>>,
    /// Called with the runtime a release started, before its claim is
    /// checked: a test's replacement or newer Pause in that window (#234).
    #[cfg(test)]
    release_start_probe: std::sync::Mutex<Option<Arc<dyn Fn(Arc<crate::core::ActivityTracker>) -> futures::future::BoxFuture<'static, ()> + Send + Sync>>>,
    lifecycle_locks: std::sync::Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>,
    /// Populated from Tauri's `setup()` once the AppHandle exists. The
    /// signaling MCP server starts BEFORE Tauri setup (see main.rs ordering), so
    /// any MCP tool that needs the webview (screenshot, click, scroll, etc.)
    /// has to wait for this to be filled. `OnceCell` because it's write-once
    /// at startup; no contention.
    pub app_handle: std::sync::OnceLock<tauri::AppHandle>,
    /// Populated from Tauri's `setup()` once the filesystem watcher is up. The
    /// plugin lifecycle registers + unregisters served dirs here. `OnceLock` —
    /// write-once at startup, like `app_handle`.
    pub fs_watcher: std::sync::OnceLock<crate::tauri_events::WatcherHandle>,
    /// Sessions awaiting a post-cancel reconciliation nudge (interrupt redesign,
    /// Batch 3.1). `cancel_session_turn` inserts; the next `broadcast` consumes
    /// it, prepending a wire-only directive so the resumed agent verifies the
    /// workspace (lock files / partial writes) before acting on the new message.
    pending_reconcile: Mutex<HashSet<String>>,
    /// The Pause records kept in the database (#199): the late write after a
    /// Pause's interrupt, and each release's delete — `pause_record`.
    pub(crate) pause_records: crate::core::pause_record::PauseRecords,
    /// How many boundaries in a row `deliver_staged` has FAILED to deliver a
    /// session's stage. Reset by a delivery or an unstage. At
    /// [`STAGED_DELIVERY_MAX_ATTEMPTS`] the stage stays (content + row) but the
    /// ring is no longer re-armed for it and a system row says so — a
    /// persistent send failure otherwise re-fires at every idle boundary
    /// forever (round 8, T2-4; never observed live, closed on principle).
    staged_attempts: std::sync::Mutex<HashMap<String, u8>>,
    /// The Stage toggle's content (2026-08-15): session_id → (text, staged
    /// tray picks), written when the user toggles Stage while the ring runs,
    /// taken by [`deliver_staged`](Self::deliver_staged) when the ring
    /// reaches a boundary. The SEQUENCER holds only a flag; the content
    /// lives here so a reloaded frontend can rehydrate its toggle and an
    /// unstage is a plain remove.
    staged_responses: Mutex<Stages>,
    /// The app's PTY terminals, by key: native task terminals and the
    /// checkout's setup terminal (the session's own Terminal subtab was
    /// removed 2026-12). Shared as an `Arc` so the signaling bridge's
    /// `app_control` native operations reach the same terminals.
    pub terminals: Arc<crate::core::TerminalRegistry>,
    /// Per-session meeting owners (the voice meeting, plan of s-fcf14763):
    /// every meeting mutation is serialized per session and written to disk
    /// before it is reported.
    pub meetings: Arc<crate::meeting::MeetingRegistry>,
    /// Sessions currently running rc3 D15's close-out learnings turn.
    ///
    /// The epilogue leaves the session handle ALIVE while it runs, so a second
    /// `close_session` in that window still finds a live session and would
    /// otherwise start a second epilogue — a double-clicked Close button, or
    /// the epilogue's own agent calling the `close_session` MCP tool on the
    /// turn we just gave it, which is the likely one. A close for a session in
    /// this set JOINS the running epilogue (`ClosePlan::JoinInFlight` — it
    /// tears nothing down; the winner does, after the turn) and applies only
    /// the archive half of its own request (round 11).
    epilogue_in_flight: Mutex<HashSet<String>>,
    /// Sessions whose [`teardown_session`](Self::teardown_session) is between
    /// its guard block and the end of its cleanup tail.
    ///
    /// Round 7 narrowed the `sessions` lock in `teardown_session` to the
    /// remove + kill + row close, so the tail (PTY reap, tray withdrawal,
    /// policy-snapshot cleanup, bridge unregister, worktree removal) runs
    /// unlocked — and at the time `ensure_session_started` consulted neither
    /// `closed_at` (a closed session's respawn was the Archive panel's
    /// "reopen for review") nor any other marker. A `respawn_session` landing
    /// in that gap (SessionView fires one on mount) got a fresh handle whose
    /// bridge registration, policy file and PTY the tail then tore down under
    /// it. (Since round 10 `ensure_session_started` DOES refuse a closed row —
    /// reopening is the explicit `reopen_session` — but the closed marker is
    /// still what covers the tail: the row is closed under the guard, the
    /// tail runs after, and this set is what a spawn in between reads.)
    /// This set is that marker: inserted under the same guard that removes
    /// the handle, read by `ensure_session_started` under the same lock,
    /// removed once the tail has finished. Nothing is held across I/O — the
    /// alternative, holding `spawn_gate` for the whole teardown, would sit
    /// across the worktree `spawn_blocking`, which is round 7's complaint
    /// with a narrower victim set. `std::sync::Mutex`: every hold is a
    /// non-awaiting insert / contains / remove.
    closing: std::sync::Mutex<HashSet<String>>,
}

/// **The closed-row refusal** `ensure_session_started` applies (round 10, B4),
/// pure so the rule has a test seat: a row with `closed_at` set is not
/// spawnable; reopening is `AppState::reopen_session`, which clears the column
/// before it spawns.
fn refuse_closed(session_id: &str, closed_at: Option<&str>) -> Result<()> {
    match closed_at {
        Some(when) => anyhow::bail!(
            "session {session_id} is closed (since {when}); reopen it first — viewing a \
             closed session no longer respawns its participants"
        ),
        None => Ok(()),
    }
}

/// The reopen announce row, pure so both variants have a test seat.
///
/// `learnings_owed` appends the CL note — worded SOFTLY on purpose: "no delta
/// recorded" cannot distinguish a crash-killed close epilogue from an agent
/// that was nudged and deliberately wrote nothing (writing nothing is a
/// first-class close outcome). The row informs; it never demands.
fn reopen_notice(learnings_owed: bool) -> String {
    let base = "[System: session REOPENED by the user. The prior close — and any \
                pre-close instruction to close — is void. The session is halted \
                until the user's next message; hold for it and treat that message \
                as the current task.";
    if learnings_owed {
        format!(
            "{base} No CL learnings delta was recorded for this session's project; \
             if the close was interrupted, consider writing one before closing \
             again.]"
        )
    } else {
        format!("{base}]")
    }
}

/// Who moved the phase — the one thing `advance_phase` must branch on.
///
/// A bool would do it and did not: the ring-release decision reads as an
/// incidental `false` at the call site, and the second caller inherited it
/// silently. The variants name the two cases so a third has to say which it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhaseAdvanceSource {
    /// A participant's own `advance_phase` tool call. Does NOT release the ring:
    /// the caller is mid-turn, so a release would deal a turn over an empty
    /// backlog (rc3 D28).
    Agent,
    /// The user picking a phase in the session header. RELEASES the ring: the
    /// session is halted because nobody is mid-turn, and this is the response
    /// that resumes it.
    ///
    /// Since the phase-advance vote landed (D37), its D36 escape valve — the user
    /// forcing past a stalled tally — is this same variant, not a third one: the
    /// round cap names the deadlock and points at the header control, and the
    /// transition it commits clears the stuck votes, so "who advanced" stays a
    /// single question.
    User,
}

impl PhaseAdvanceSource {
    /// Whether this advance is also a user response that should deal a turn.
    fn releases_ring(self) -> bool {
        matches!(self, Self::User)
    }
}

/// **The phase write: the in-memory move and the epoch bump, as one unit.**
///
/// ## Why this is a function and not two lines in `advance_phase`
///
/// Migration 0062 gave the phase-advance vote an epoch to close its TIME axis,
/// and justified the design by its call-site count — *"exactly ONE production
/// call site, `AppState`'s phase writer"*. That call site was never written.
/// `bump_phase_epoch` shipped with a definition, five calls across three tests in
/// its own file, and nothing else, so the column sat at 0, no vote was ever
/// invalidated by a transition, and no vote row was ever cleared (round 5, E1).
///
/// Nothing in this crate can construct an `AppState`, so a guard on
/// `advance_phase` itself could only read source text. Extracting the join gives
/// a function a test can actually call with a real `Storage` — conventions.md's
/// remedy for exactly this shape.
///
/// **The visibility is load-bearing.** This is deliberately not `pub`: 0062's
/// claim is frozen in an applied migration and can never be corrected, so the
/// code has to keep it true instead. One caller, `advance_phase`, which is the
/// phase writer 0062 names — the seam IS that writer, factored out so it can be
/// tested. Making this `pub` so an integration test can reach it would let a
/// second caller in and silently falsify an immutable artifact.
///
/// ## Ordering
///
/// The bump precedes the caller's `?`-fallible `insert_message`, and that is
/// deliberate for one specific path: if the message insert fails, `advance_phase`
/// returns `Err` with the in-memory phase already moved, and a bump placed after
/// it would leave the votes standing at the old epoch — the exact stale-vote
/// state this closes. Bumping first costs a re-vote there and never a phantom
/// advance.
///
/// That claim is scoped to the `insert_message` path and no further. A bump that
/// fails on its own is swallowed with a warning below, so the phase still moves
/// with stale votes — fail-open to precisely the behaviour that shipped before
/// this function existed, which is the right direction for a transition that
/// must not be blocked by a bookkeeping write.
///
/// Safe against eating the tally that authorized this very transition: that
/// tally is read and consumed in `signaling/bridge` before the event which
/// reaches `advance_phase` is sent. An ordering constraint, not an accident.
async fn commit_phase_transition(
    storage: &Storage,
    session_id: &str,
    ipav: &Mutex<crate::core::ipav::IpavState>,
    target: IpavPhase,
) {
    ipav.lock().await.advance(target);
    // Survives a restart (migration 0063). Before this, a session resumed at
    // Investigate whatever it had been doing, and every participant was handed
    // "Gather facts only. No Edit, Write, or mutating Bash" mid-Apply.
    if let Err(e) = storage
        .set_persisted_ipav_phase(session_id, target.tag())
        .await
    {
        tracing::warn!(?e, session_id, "persisting the IPAV phase");
    }
    // Clears every vote for this session as well as moving the epoch — both
    // halves of what a transition owes the tally. See bump_phase_epoch.
    if let Err(e) = storage.bump_phase_epoch(session_id).await {
        tracing::warn!(?e, session_id, "bumping the phase epoch");
    }
}

impl AppState {
    /// Production and control-path fixtures use the same weak facade binding.
    pub async fn new_shared(paths: Paths, storage: Storage, server: SignalingServer) -> Arc<Self> {
        let state = Arc::new(Self::new(paths, storage, server).await);
        state.bridge.bind_app_state(&state);
        state
    }

    pub async fn new(paths: Paths, storage: Storage, server: SignalingServer) -> Self {
        // The Pauses a previous run stored (#199): each one's release must
        // delete its row.
        let pause_records = crate::core::pause_record::PauseRecords::default();
        match storage.paused_sessions().await {
            Ok(rows) => rows.iter().for_each(|row| pause_records.note_stored(&row.session_id)),
            Err(e) => tracing::warn!(?e, "boot: the stored Pauses could not be read"),
        }
        let bridge = Arc::clone(&server.bridge);
        let addr = server.local_addr;
        let meetings = Arc::new(crate::meeting::MeetingRegistry::new(paths.data_dir.clone()));
        Self {
            paths,
            storage,
            bridge,
            signaling_addr: addr,
            signaling_server: Mutex::new(Some(server)),
            sessions: Mutex::new(HashMap::new()),
            spawn_gate: Mutex::new(()),
            project_driver_gate: Mutex::new(()),
            #[cfg(test)]
            session_starter: std::sync::Mutex::new(None),
            #[cfg(test)]
            release_start_probe: std::sync::Mutex::new(None),
            lifecycle_locks: std::sync::Mutex::new(HashMap::new()),
            app_handle: std::sync::OnceLock::new(),
            fs_watcher: std::sync::OnceLock::new(),
            pending_reconcile: Mutex::new(HashSet::new()),
            pause_records,
            staged_responses: Mutex::new(Stages::default()),
            staged_attempts: std::sync::Mutex::new(HashMap::new()),
            terminals: Arc::new(crate::core::TerminalRegistry::new()),
            meetings,
            epilogue_in_flight: Mutex::new(HashSet::new()),
            closing: std::sync::Mutex::new(HashSet::new()),
        }
    }

    /// Is this session between its teardown's guard block and the end of its
    /// cleanup tail? See the `closing` field. A poisoned lock reads as "not
    /// closing" — fail-OPEN, the opposite of a refusal guard's usual
    /// direction, accepted because the critical sections are a `HashSet`
    /// insert / contains / remove and cannot realistically panic.
    fn is_closing(&self, session_id: &str) -> bool {
        self.closing
            .lock()
            .map(|c| c.contains(session_id))
            .unwrap_or(false)
    }

    /// Whether a start holds (or queues on) the spawn gate now.
    #[cfg(test)]
    pub(crate) fn spawn_gate_held_for_tests(&self) -> bool {
        self.spawn_gate.try_lock().is_err()
    }

    pub(crate) fn lifecycle_lock(&self, session_id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.lifecycle_locks.lock().unwrap_or_else(|p| p.into_inner());
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(session_id).and_then(std::sync::Weak::upgrade) { return lock; }
        let lock = Arc::new(Mutex::new(()));
        locks.insert(session_id.to_string(), Arc::downgrade(&lock));
        lock
    }

    /// Set (`true`) or clear (`false`) the closing mark. Returns whether the
    /// call CHANGED the set — so `mark_closing(id, true)` answers "am I the
    /// teardown that owns this session's tail?", which is what makes
    /// `teardown_session` idempotent under two overlapping closes.
    fn mark_closing(&self, session_id: &str, closing: bool) -> bool {
        match self.closing.lock() {
            Ok(mut set) => {
                if closing {
                    set.insert(session_id.to_string())
                } else {
                    set.remove(session_id)
                }
            }
            Err(_) => false,
        }
    }

    /// Tell the frontend — and, through it, plugins holding `list_sessions`
    /// (`PluginHost` relays it as `sessions_changed`) — that a session row now
    /// exists and its handle is registered. Called by BOTH create paths
    /// (`tauri_cmd::sessions::create_session` and `dispatch_session_inner`)
    /// once `ensure_session_started` has run, so the invalidate never races the
    /// insert. Until round 7 the only emitter was `open_session`, the external
    /// driver's entry point, which had had no caller since the driver's
    /// removal — the event was never emitted in production while two live
    /// subscribers waited for it. No-op until the `AppHandle` is set in setup.
    pub fn notify_session_created(&self, session_id: &str) {
        if let Some(app) = self.app_handle.get() {
            let _ = app.emit(
                crate::tauri_events::types::SESSION_CREATED,
                serde_json::json!({ "session_id": session_id }),
            );
        }
    }

    /// Spawn subprocesses for an existing session row if not already running.
    /// Idempotent — safe to call repeatedly.
    /// Logs and returns Err if spawn fails, but does NOT poison the AppState.
    pub async fn ensure_session_started(&self, session_id: &str) -> Result<()> {
        self.ensure_session_started_inner(session_id, None, false, None, None, SessionStart::Explicit).await.map(drop)
    }

    pub(crate) async fn ensure_session_started_for_view(&self, session_id: &str) -> Result<()> {
        self.ensure_session_started_inner(session_id, None, false, None, None, SessionStart::View).await.map(drop)
    }

    pub(crate) async fn ensure_project_driver_started_quietly(&self, session_id: &str) -> Result<()> {
        self.ensure_session_started_inner(session_id, None, false, None, None, SessionStart::QuietDriver).await.map(drop)
    }

    /// [`Self::ensure_session_started`] for a start the HOST decided on
    /// someone's behalf (a condition watch's dormant controller, Stage B item
    /// 3): `recheck` runs once the startup and lifecycle locks are held, so
    /// what made the start owed — and may have changed while it queued (an
    /// unwatch, a revoked grant) — is read again before anything spawns.
    pub(crate) async fn ensure_session_started_rechecked(&self, session_id: &str, recheck: &(dyn Fn() -> futures::future::BoxFuture<'static, Result<()>> + Send + Sync)) -> Result<()> {
        self.ensure_session_started_inner(session_id, None, false, None, Some(recheck), SessionStart::Explicit).await.map(drop)
    }

    async fn spawn_existing_for_start(&self, session_id: &str, start_paused: Option<String>, quiet_driver_start: bool) -> Result<SessionHandle> {
        #[cfg(test)]
        {
            let starter = self.session_starter.lock().unwrap().clone();
            if let Some(starter) = starter {
                let handle = starter(session_id.to_string(), quiet_driver_start).await?;
                // The real spawn's seed, row and time included (#234).
                crate::core::pause_record::seed_stored_pause(&self.storage, session_id, &handle.activity, start_paused).await;
                return Ok(handle);
            }
        }
        spawn_existing_session(session_id, &self.paths, self.storage.clone(), self.bridge.clone(), self.signaling_addr, start_paused, quiet_driver_start).await
    }

    #[cfg(test)]
    pub(crate) fn set_session_starter(&self, starter: Arc<dyn Fn(String) -> futures::future::BoxFuture<'static, Result<SessionHandle>> + Send + Sync>) {
        self.set_session_starter_with_intent(Arc::new(move |id, _| starter(id)));
    }

    #[cfg(test)]
    pub(crate) fn set_session_starter_with_intent(&self, starter: Arc<dyn Fn(String, bool) -> futures::future::BoxFuture<'static, Result<SessionHandle>> + Send + Sync>) {
        *self.session_starter.lock().unwrap() = Some(starter);
    }

    #[cfg(test)]
    pub(crate) fn set_release_start_probe(&self, probe: Arc<dyn Fn(Arc<crate::core::ActivityTracker>) -> futures::future::BoxFuture<'static, ()> + Send + Sync>) {
        *self.release_start_probe.lock().unwrap() = Some(probe);
    }

    #[cfg(test)]
    pub(crate) fn start_gate_is_held(&self) -> bool { self.spawn_gate.try_lock().is_err() }

    /// The receipt, when this call started the runtime.
    pub(crate) async fn ensure_session_started_controlled(&self, session_id: &str, claim: &crate::signaling::ControlClaim) -> Result<Option<crate::signaling::StartedRuntime>> {
        self.ensure_session_started_inner(session_id, Some(claim), false, None, None, SessionStart::Explicit).await
    }

    /// Whether the session runs: a runtime is in the map and has not died.
    pub(crate) async fn has_live_runtime(&self, session_id: &str) -> bool {
        self.sessions.lock().await.get(session_id).is_some_and(|handle| !handle.is_stale())
    }

    /// `start_paused`: the new runtime comes up with its Pause latched (the
    /// tracker and the ring, before either can act), for a release that
    /// starts the session it is about to release (#199) — the release lowers
    /// it. It is the time that Pause was taken. A stale handle that was paused
    /// passes its Pause on the same way, when the release names no time.
    async fn ensure_session_started_inner(&self, session_id: &str, claim: Option<&crate::signaling::ControlClaim>, allow_paused_restart: bool, start_paused: Option<String>, recheck: Option<&(dyn Fn() -> futures::future::BoxFuture<'static, Result<()>> + Send + Sync)>, start: SessionStart) -> Result<Option<crate::signaling::StartedRuntime>> {
        let _admission = self.bridge.restart_barrier.admit()?;
        if let Some(claim) = claim { self.bridge.authorize_control_effect(claim).await?; }
        anyhow::ensure!(!self.is_closing(session_id), "session {session_id} is closing; retry once it has closed");
        // Fast path: already running AND healthy. A handle whose supervisor has
        // terminated (permanent API error / exhausted retry budget) lingers in
        // the map but is stale — fall through to evict + re-spawn so the
        // session recovers on the next interaction without an app restart.
        if let Some(handle) = self.sessions.lock().await.get(session_id) {
            if !handle.is_stale() {
                return Ok(None);
            }
            // #216 (EYES 39573ed7): a Pause ended a runtime it could not stop.
            // Nothing but Resume — or the user's Send, which resumes — starts
            // it again: a view, a tray answer or a host start leaves it down.
            if handle.activity.is_paused() && handle.activity.respawn_fenced() && !allow_paused_restart {
                tracing::info!(session_id, "a runtime the Pause ended stays down until Resume");
                return Ok(None);
            }
        }
        // Slow path: take the spawn gate so concurrent callers serialize, then
        // re-check under the gate — a racing call may have spawned while we
        // waited. Without this double-check two callers both pass the fast
        // check and spawn duplicate rosters (one gets orphaned).
        let _gate = self.spawn_gate.lock().await;
        let lifecycle = self.lifecycle_lock(session_id);
        let _lifecycle = lifecycle.lock().await;
        // A controller may have waited behind another startup/lifecycle action.
        if let Some(claim) = claim { self.bridge.authorize_control_effect(claim).await?; }
        // So may a start the host decided on: what owed it is read again here.
        if let Some(recheck) = recheck { recheck().await?; }
        let quiet_driver_start = start == SessionStart::QuietDriver;
        if start == SessionStart::View && self.storage.has_unworked_project_driver(session_id).await? {
            return Ok(None);
        }
        // **A stored Pause holds a session that is not running** (#199): a
        // view, a tray answer or a boot pass leaves it down, and a start on
        // someone's behalf (a controller's, a condition's) is refused. Only a
        // release — the user's Send, Resume, a controller's resume — starts
        // it, and that release deleted the row before it came here. A row
        // that cannot be read holds it too.
        if !allow_paused_restart && !self.sessions.lock().await.get(session_id).is_some_and(|h| !h.is_stale()) {
            if let Some(pause) = self.storage.pause_of(session_id).await? {
                anyhow::ensure!(
                    claim.is_none() && recheck.is_none(),
                    "session {session_id} is paused (since {}); it starts on an explicit Resume, not on a start",
                    pause.paused_at
                );
                tracing::info!(session_id, paused_at = %pause.paused_at, "a paused session stays down until Resume");
                return Ok(None);
            }
        }
        let mut retired_handle = None;
        let mut start_paused = start_paused;
        let mut replaced = None;
        {
            let mut sessions = self.sessions.lock().await;
            // Read under the SAME lock `teardown_session` inserts under: a
            // teardown in progress has removed the handle (so the fast path
            // above fell through) and its tail is still unregistering the
            // session's bridge state — a spawn now would be torn down under
            // itself. Once the tail is done the marker is gone and a respawn
            // (the Archive panel's reopen-for-review) proceeds normally.
            if self.is_closing(session_id) {
                anyhow::bail!("session {session_id} is closing; retry once it has closed");
            }
            if let Some(handle) = sessions.get(session_id) {
                if !handle.is_stale() {
                    return Ok(None);
                }
                if handle.activity.is_paused() && handle.activity.respawn_fenced() && !allow_paused_restart {
                    return Ok(None);
                }
                // A start on someone's behalf — a controller's, or one the host decided
                // for a condition's ending — never clears a Pause either.
                anyhow::ensure!((claim.is_none() && recheck.is_none()) || allow_paused_restart || !handle.activity.is_paused(), "paused runtime needs an explicit resume; start will not clear Pause");
                // Read under the lock a Pause is taken under: the runtime this
                // call takes out is the one its claim saw, or nothing goes.
                let ended = crate::signaling::RuntimeSeen::of(&handle.activity);
                if let Some(claim) = claim { claim.may_replace(&ended)?; }
                replaced = Some(ended);
                // Evict the stale (crashed) handle before re-spawning. Killing
                // already-dead agents is a no-op.
                if let Some(stale) = sessions.remove(session_id) {
                    start_paused = start_paused.or_else(|| stale.activity.paused_since());
                    if let Some(run) = &stale.change_run { run.cancel(); }
                    self.stop_roster_for_restart(&stale, TurnCut::StaleRuntime);
                    retired_handle = Some(stale);
                    tracing::info!(session_id, "evicted stale session handle; re-spawning");
                }
            }
        }
        if let Some(mut stale) = retired_handle {
            if let Err(error) = self.quiesce_session_handle(&mut stale).await {
                self.sessions.lock().await.insert(session_id.to_string(), stale);
                self.bridge.declare_host_halt(session_id, "Agent shutdown could not be confirmed; automatic restart is held. Retry restarting the session's agents.".into()).await;
                return Err(error);
            }
        }
        // **A closed row does not respawn** (round 10, B4 — the user's pick: a
        // closed session reopens on a Reopen button, not on a view). Until
        // this, viewing an archived session revived its whole roster — the
        // Archive tab's "reopen for review": four such rosters were alive at
        // once on 2026-08-18 from clicks made to copy session ids, one of them
        // idle-NUDGED post-close into burning a turn to re-close itself. The
        // one path that may spawn a roster for a closed row is
        // `reopen_session`, which clears `closed_at` FIRST and then lands here.
        // Read here rather than in the Tauri command so the auto-heal in
        // `broadcast_as` and `restart_session` inherit the refusal — a plugin
        // broadcast into a closed session must not revive it either.
        self.sync_project_driver_repo_for_start(session_id).await?;
        let row = self.storage.get_session(session_id).await?
            .ok_or_else(|| anyhow::anyhow!("session {session_id} does not exist"))?;
        refuse_closed(session_id, row.closed_at.as_deref())?;
        anyhow::ensure!(row.archived == 0, "reopen the archived session before starting it");
        if quiet_driver_start && row.driver_of.is_none() {
            return Ok(None);
        }
        // The roster seed moved into `spawn_session_handle` (B4b.2) — it is the
        // choke point every creation path shares, and this one was not: the
        // external driver's `open_session` (deleted 2026-08-17) never reached here.
        // A start that comes up while a Pause is stored (a release given up
        // meanwhile put its row back) comes up paused: the spawn seeds the
        // latch before the tracker is registered or the ring exists (#199,
        // `pause_record::seed_stored_pause`).
        if let Some(claim) = claim { claim.attempting(); }
        let mut handle = self.spawn_existing_for_start(session_id, start_paused, quiet_driver_start).await?;
        let started;
        {
            let mut sessions = self.sessions.lock().await;
            // The spawn above ran outside the map lock (it takes seconds). A
            // teardown that started meanwhile has already closed the row and
            // is unregistering the session's bridge state: registering this
            // handle would keep subprocesses alive for a session that no
            // longer exists. Kill them and report, rather than insert.
            if self.is_closing(session_id) {
                for agent in handle.agents_mut() {
                    agent.handle.kill();
                }
                anyhow::bail!("session {session_id} closed while its agents were spawning");
            }
            // The receipt is taken here, at the insert: only a start that put
            // its own runtime in the map hands one back (#234).
            started = crate::signaling::StartedRuntime::of(&handle.activity, replaced);
            sessions.insert(session_id.to_string(), handle);
        }
        // The path a RELAUNCH takes: this is where a session that was mid-stage
        // gets its message back.
        self.rehydrate_stage(session_id).await;
        Ok(Some(started))
    }

    /// **A boot brings back every open session holding a TEMPORARY halt.** A
    /// wake instant is a promise of a turn — to an agent waiting on CI, a
    /// deploy, or a relaunch it asked for itself (`scripts/relaunch.sh`) —
    /// and the wake needs a ring: `register_session_sequencer` re-arms the
    /// halt when the roster comes up, and a past instant fires at once. Until
    /// this, a halt that expired while the app was down woke nobody until
    /// the user happened to view the session. Sessions without a wake instant
    /// stay dormant, as after any relaunch. Each spawn is its own attempt: one
    /// session's failure is logged and the rest still come back.
    pub async fn respawn_temporarily_halted_sessions(&self) {
        let ids = match self.storage.sessions_with_temporary_halt().await {
            Ok(ids) => ids,
            Err(e) => {
                tracing::warn!(?e, "boot: could not list the sessions holding a temporary halt");
                return;
            }
        };
        for id in ids {
            if self.has_current_project_driver_link(&id).await {
                continue;
            }
            if self.stays_paused_at_boot(&id).await {
                continue;
            }
            match self.ensure_session_started(&id).await {
                Ok(()) => tracing::info!(session_id = %id, "boot: respawned a session holding a temporary halt; its wake re-arms"),
                Err(e) => tracing::warn!(session_id = %id, ?e, "boot: a session holding a temporary halt did not respawn"),
            }
        }
    }

    /// A boot pass leaves a session with a stored Pause down (#199): its
    /// wake waits for Resume. A row that cannot be read leaves it down too.
    pub(crate) async fn stays_paused_at_boot(&self, session_id: &str) -> bool {
        match self.storage.pause_of(session_id).await {
            Ok(None) => false,
            Ok(Some(pause)) => {
                tracing::info!(session_id, paused_at = %pause.paused_at, "boot: a paused session stays down until Resume; its wake waits");
                true
            }
            Err(e) => {
                tracing::warn!(session_id, ?e, "boot: the stored Pause could not be read; the session stays down");
                true
            }
        }
    }

    async fn has_current_project_driver_link(&self, session_id: &str) -> bool {
        match self.storage.project_driver_association(session_id).await {
            Ok(link) => link.is_some_and(|(_, active)| active),
            Err(error) => {
                tracing::warn!(%error, session_id, "boot: could not confirm the session's Driver designation");
                true
            }
        }
    }

    /// Plan 5c-2: a controller whose armed watch holds an undelivered wake for
    /// an attention-kind event asked to be woken for it — the same request a
    /// temporary halt makes — so a boot brings its roster back too; a
    /// message-level watch starts nothing. Run AFTER the control-event journal
    /// has started (its restart marker, reconciliation and watch re-arm), since
    /// that is what arms the watches from the durable journal; `main.rs` waits
    /// for that readiness without a bound, so a slow start delays this pass
    /// rather than skipping it (eyes-2 `6cc35f72`).
    pub async fn respawn_watching_controllers(&self) {
        let owed = match self.storage.sessions_owed_a_boot_start().await {
            Ok(owed) => owed,
            Err(e) => {
                tracing::warn!(?e, "boot: could not list the controllers holding an armed watch");
                return;
            }
        };
        // B3.1: a session owed only by conditions' endings starts as the
        // condition pass starts it — what owed it (the undelivered waking
        // ending, its owner's grant, no Pause) read again under the start's
        // locks. An event watch's attention starts as it always did. Both
        // come from the one read above; an unreadable condition list leaves
        // the recheck nothing owed, so it starts nothing.
        let conditions = if owed.iter().all(|(_, events)| *events) { Vec::new() } else { self.storage.ended_undelivered_condition_watches().await.unwrap_or_default() };
        for (id, events) in owed {
            if self.has_current_project_driver_link(&id).await {
                continue;
            }
            if self.stays_paused_at_boot(&id).await {
                continue;
            }
            let started = if events {
                self.ensure_session_started(&id).await
            } else {
                let watches: Vec<(i64, String)> = conditions.iter().filter(|w| w.session_id == id).map(|w| (w.id, w.slug.clone())).collect();
                let recheck = self.bridge.dormant_start_recheck(&self.storage, &id, &watches);
                self.ensure_session_started_rechecked(&id, &recheck).await
            };
            match started {
                Ok(()) => tracing::info!(session_id = %id, "boot: respawned a controller holding an armed watch; its wake fires when its ring is up"),
                Err(e) => tracing::warn!(session_id = %id, ?e, "boot: a controller holding an armed watch did not respawn"),
            }
        }
    }

    /// **Reopen a closed session** (round 10, B4): clear the row's `closed_at`
    /// / `archived` / halt slot, spawn the roster (`--resume` off each
    /// participant's own claude session id, as any respawn does), and tell the
    /// frontend. `notify_session_created` is the right event by its own
    /// documented meaning — "a session row now exists" for `list_sessions` and
    /// the plugins' `sessions_changed` — which is exactly what a reopen changes.
    /// A row that was not closed reopens nothing and spawns nothing: the
    /// SessionView's mount respawn already covers a live session.
    pub async fn reopen_session(&self, session_id: &str) -> Result<()> {
        let (_, startup_error) = self.reopen_session_inner(session_id, None).await?;
        if let Some(error) = startup_error { anyhow::bail!(error); }
        Ok(())
    }

    pub(crate) async fn reopen_session_controlled(&self, session_id: &str, claim: &crate::signaling::ControlClaim) -> Result<(bool, Option<String>)> {
        self.reopen_session_inner(session_id, Some(claim)).await
    }

    async fn reopen_session_inner(&self, session_id: &str, claim: Option<&crate::signaling::ControlClaim>) -> Result<(bool, Option<String>)> {
        let lifecycle = self.lifecycle_lock(session_id);
        let guard = lifecycle.lock().await;
        anyhow::ensure!(!self.epilogue_in_flight.lock().await.contains(session_id),
            "close-out is still finishing; retry reopening after it finishes");
        let moved = match claim {
            Some(claim) => self.bridge.reopen_controlled_session_row(claim, session_id).await?,
            None => self.storage.reopen_session(session_id).await?,
        };
        if !moved {
            // Not closed (or unknown): a second click that beat the view's
            // refetch, or a stale view of a row somebody else reopened. There
            // is nothing to reopen and nothing to fail — the storage half
            // returns `false` precisely so that this is harmless. Round 11:
            // this used to return an error, and the bar rendered the user's
            // double click as "Reopen failed: … not closed; nothing to reopen".
            tracing::debug!(session_id, "reopen: the row is not closed; nothing to do");
            return Ok((false, None));
        }
        tracing::info!(session_id, delegated = claim.is_some(), "session reopened; respawning its roster");
        // 1.0.1 Batch 3 (EYES F1/F4): a crash or OOM kill destroys the close
        // EPILOGUE (the learnings nudge) — not the durable fact of a write,
        // which close_gate_flags recovers from the CL index. The reopen is the
        // one user-initiated, per-session surface where saying so cannot
        // flood an upgrade (a boot sweep over `closed_at IS NULL` would flag
        // every deliberately-open session at once). Read BEFORE the announce
        // so the row can carry it.
        let (cl_written, _) = self.bridge.close_gate_flags(session_id).await;
        // The reopen announces itself IN the channel (1.0.0 Batch 1, dissect
        // s-43567984 #1): the respawned roster reads this row at its next
        // boundary instead of carrying pre-close context forward — the live
        // failure was an agent honoring a pre-close "close it" tray answer and
        // re-closing the session the user had just reopened. The storage half
        // has already filled the halt slot, so nothing is dealt a turn for
        // this row; it is bearings, not a summons.
        if crate::core::post_system_notice(
            &self.storage,
            Some(&self.bridge),
            session_id,
            crate::storage::MessageKind::SystemNotice,
            match claim {
                Some(claim) => format!("Session reopened by delegated controller {} of {}. The prior close and pre-close closing instructions are void. The session remains halted until a human message or explicit controller resume.{}", claim.actor.slug, claim.actor.session_id,
                    if cl_written { "" } else { " No CL learnings delta was recorded before the close." }),
                None => reopen_notice(!cl_written),
            },
            None,
        )
        .await
        .is_none()
        {
            tracing::warn!(
                session_id,
                "reopen: announce row not posted; the respawned roster has no on-screen account of the reopen"
            );
        }
        drop(guard);
        let started = match claim {
            Some(claim) => self.ensure_session_started_controlled(session_id, claim).await.map(drop),
            None => self.ensure_session_started(session_id).await,
        };
        // The row moved either way, so the frontend is told BEFORE the spawn
        // result is returned: the dashboard lists the session again, and a
        // failed spawn still surfaces — as the bar's inline error here, and as
        // the SessionView's own retry banner once its `get_session` refetches.
        self.notify_session_created(session_id);
        Ok((true, started.err().map(|error| error.to_string())))
    }

    /// Only a live participant can lose a turn to this stop. A Pause,
    /// preemption or halt may already have interrupted this very epoch.
    fn stop_roster_for_restart(&self, handle: &SessionHandle, why: TurnCut) {
        for agent in handle.agents() {
            let interrupted = agent.turn_epoch.as_ref().is_some_and(|epoch| {
                let stamp = agent.handle.interrupted_epoch().load(Ordering::Acquire);
                stamp != crate::agents::NO_INTERRUPT_EPOCH && stamp == epoch.load(Ordering::Acquire)
            });
            if !interrupted && agent.handle.incarnation().is_active() && !agent.handle.input().is_closed() {
                self.note_cut(&handle.id, &agent.slug, turn_cut_by(handle, &agent.slug, why));
            }
            agent.handle.stop_control().kill();
        }
    }

    /// Force-restart a session's roster: evict the live handle (killing every
    /// agent) and re-spawn from the CURRENT config. Agent overrides + the
    /// inherited Claude config are read at spawn, so this is how a running
    /// session picks up a Claude-config change made in Settings. Each agent
    /// resumes its prior claude-code conversation via `--resume`, so context
    /// is preserved. Unlike `close_session`, the session row stays open.
    pub async fn restart_session(&self, session_id: &str) -> Result<()> {
        let lifecycle = self.lifecycle_lock(session_id);
        let gate = lifecycle.lock().await;
        if !self.has_live_runtime(session_id).await && self.storage.has_unworked_project_driver(session_id).await? {
            return Ok(());
        }
        let mut retired_handle = None;
        {
            let mut sessions = self.sessions.lock().await;
            anyhow::ensure!(!self.is_closing(session_id), "session is closing");
            if let Some(handle) = sessions.remove(session_id) {
                if let Some(run) = &handle.change_run { run.cancel(); }
                self.stop_roster_for_restart(&handle, TurnCut::SessionRestart);
                retired_handle = Some(handle);
                tracing::info!(session_id, "restarting session to apply config change");
            }
        }
        if let Some(mut handle) = retired_handle {
            if let Err(error) = self.quiesce_session_handle(&mut handle).await {
                self.sessions.lock().await.insert(session_id.to_string(), handle);
                return Err(error);
            }
        }
        drop(gate);
        // Handle now absent → ensure_session_started re-spawns from scratch
        // (re-running build_command, which re-reads claude-overrides.json + the
        // per-agent mcp-config).
        self.ensure_session_started(session_id).await
    }

    /// Hard-cancel a session's in-flight turn — the Stop button (interrupt
    /// redesign, Batch 3 + 3.1 Part 1). Sets `Cancelling` (the UI shows
    /// "Cancelling…" + keeps the input locked for the whole kill window), then
    /// decides:
    /// - **immediate** kill of every agent's current incarnation (today's path)
    ///   when HANDS is not mid an atomic op, returning [`CancelOutcome::Done`];
    /// - **deferred** kill ([`CancelOutcome::Deferred`]) when HANDS is mid a
    ///   `git commit`/`git push`/migration — the caller polls the returned flag
    ///   and calls [`end_paused_runtimes`](Self::end_paused_runtimes) once it clears, so
    ///   the working tree is never left half-written.
    ///
    /// On a kill, each supervisor tears down, its pump's event channel closes,
    /// and the pump's post-loop activity clear flips that agent to idle — so once
    /// both clear, the session returns to `Idle` and the chat input unlocks. The
    /// handle is left in the map but goes stale (`input_tx` closed); the next
    /// user message respawns each agent via `--resume`, restoring prior context.
    /// No-op (`Done`) if the session isn't live.
    pub async fn cancel_session_turn(&self, session_id: &str) -> Result<CancelOutcome> {
        self.cancel_session_turn_inner(session_id, None).await
    }

    async fn cancel_session_turn_inner(&self, session_id: &str, control: Option<(&crate::signaling::ControlClaim, i64)>) -> Result<CancelOutcome> {
        // The pause command goes to the ring OUTSIDE the `sessions` lock (see
        // below); reaching this far past the early return is what decides it,
        // so no flag is needed (round 10 dropped a `pause_ring` that could only
        // ever be `true`).
        let deferred = {
            let mut sessions = self.sessions.lock().await;
            if let Some((claim, _)) = control { self.bridge.authorize_control_effect(claim).await?; }
            let Some(handle) = sessions.get_mut(session_id) else {
                return Ok(CancelOutcome::Done); // not live → no-op
            };
            if let Some((claim, audit)) = control { self.bridge.record_controlled_pause(claim, session_id, audit).await?; }
            // Mark Cancelling FIRST → the UI shows "Cancelling…" + keeps the
            // input locked for the whole kill window (immediate or deferred).
            // Then latch the pause (that order — see set_paused's ORDERING
            // note): once every pump goes idle the tracker auto-clears
            // cancelling and the session lands in Paused, not Idle — input
            // enabled, session held until the user steers, resumes, or closes.
            // The cancel settles (the session reads Paused) only once the
            // runtimes the prompt gate does not guard are stopped (#216) —
            // owed BEFORE the cancel is marked, or a session with nobody busy
            // would settle at the mark.
            handle.activity.begin_pause_stop();
            handle.activity.set_cancelling(true);
            let mut ticket = PauseTicket::of(handle, handle.activity.latch_pause());
            // Read under this lock, as the releases are: the record written
            // later is this Pause's only while no release came between (#199).
            ticket.stamp = Some(self.pause_records.stamp(session_id, ticket.generation, &handle.activity));
            // Only timestamp the request here. Cancellation still flows
            // through interrupt_at after the existing atomic-tool deferral.
            for agent in handle.agents() { agent.handle.incarnation().note_command_pause(); }
            // **And the RING, which until now was never told** (B1-F8, the
            // user's call 2026-08-16). The latch above is the UI's; without this
            // the interrupt ends the holder's turn, its `result` arrives as an
            // ordinary completion, and the ring deals the NEXT participant under
            // the Paused banner — a fresh turn started by a Stop.
            //
            // Sent BEFORE the interrupt goes out (below, past this block),
            // which is what makes the ordering safe: the completion the
            // interrupt causes cannot reach the ring ahead of a command queued
            // before the agent was even signalled.
            // A fresh cancel begins un-superseded; `broadcast` flips this true if a
            // user message arrives during the escalation window (then the SIGKILL
            // is skipped). Reset here so a prior supersede can't suppress THIS kill.
            handle
                .cancel_superseded
                .store(false, Ordering::Release);
            // An atomic tool may be active, or still queued behind a slow
            // event. Hand the guard to the caller without interrupting yet.
            let atomic = handle
                .in_atomic_tool
                .pending()
                .then(|| Arc::clone(&handle.in_atomic_tool));
            (atomic, ticket)
        };
        // Outside the `sessions` lock: `notify_ring_pause` takes the bridge's
        // own, and holding two is how a lock-order hazard starts. (The one
        // deliberate exception to that rule is `broadcast_as`, which keeps the
        // guard through delivery so the stale-check and the deliver cannot be
        // split by a respawn — it says so at its `break sessions`.)
        self.bridge.notify_ring_pause(session_id).await;
        match deferred {
            (Some(flag), ticket) => {
                tracing::info!(session_id, "cancel: deferring interrupt for atomic work or a slow pump");
                Ok(CancelOutcome::Deferred(flag, ticket))
            }
            (None, ticket) => Ok(CancelOutcome::Interrupting(ticket)),
        }
    }

    /// Resume a paused session (the Paused bar's Resume button). Releases the
    /// latch by broadcasting a host-authored resume notice through the normal
    /// [`broadcast`](Self::broadcast) path — which clears `paused` and consumes
    /// any pending post-cancel reconciliation directive; rows posted during the
    /// pause are already on the channel and precede the notice in each
    /// participant's next batch (nothing is held or flushed since rc3 D19).
    /// Auto-heals a SIGKILLed (stale) session via broadcast's respawn loop.
    /// No-op when the session isn't live or isn't paused (stale click).
    pub(crate) async fn resume_session_controlled(&self, session_id: &str, claim: &crate::signaling::ControlClaim) -> Result<()> {
        self.resume_controlled(session_id, Controlled { claim, checked: None }).await
    }

    /// [`Self::resume_session_controlled`] for a caller that looked at what
    /// stands: it releases `halt` and no other. When another stands by now, or
    /// one where none did, it is refused and that one stays. One that is placed
    /// while this runs stays too: the session was told of the resume by then,
    /// and `did` says that the ring was not released.
    pub(crate) async fn resume_session_checked(&self, session_id: &str, claim: &crate::signaling::ControlClaim,
        halt: Option<&crate::storage::HaltSnapshot>, did: &std::sync::Mutex<Resumed>) -> Result<()> {
        self.resume_controlled(session_id, Controlled { claim, checked: Some(Checked { halt, did }) }).await
    }

    async fn resume_controlled(&self, session_id: &str, controlled: Controlled<'_>) -> Result<()> {
        let claim = controlled.claim;
        let _admission = self.bridge.restart_barrier.admit()?;
        self.bridge.authorize_control_effect(claim).await?;
        let text = format!("Session resumed by delegated controller {} of {}. Continue the recorded task and queued directions.", claim.actor.slug, claim.actor.session_id);
        claim.attempting();
        self.broadcast_as_inner(session_id, &text, UserSend::Staged, Authored::ByController, Some(controlled)).await?;
        #[cfg(unix)]
        self.bridge.release_restart_pause(session_id).await?;
        Ok(())
    }

    /// The meeting work hold (B(a), plan of s-fcf14763). Written to the
    /// meeting state file FIRST, then applied to the live session (the
    /// tracker latch, then the ring) under the session's meeting lock, and
    /// announced. `on = false` is Resume work, the only release. A failed
    /// write changes nothing and returns the error, so the UI never shows a
    /// hold the disk does not record; the delivery says whether the ring took
    /// the command.
    pub async fn set_work_hold(&self, session_id: &str, on: bool) -> Result<(crate::meeting::HoldView, crate::signaling::WorkHoldDelivery)> {
        let (view, delivery) = self.meetings.set_hold_live(&self.bridge, session_id, on, "user").await?;
        if let Some(app) = self.app_handle.get() {
            use tauri::Emitter;
            let _ = app.emit(
                crate::tauri_events::types::MEETING_HOLD,
                crate::tauri_events::types::MeetingHoldEvent {
                    session_id: session_id.to_string(),
                    active: view.active,
                },
            );
        }
        Ok((view, delivery))
    }

    pub async fn resume_session(&self, session_id: &str) -> Result<()> {
        let _admission = self.bridge.restart_barrier.admit()?;
        let paused = self.sessions.lock().await.get(session_id)
            .is_some_and(|handle| handle.activity.is_paused())
            // A Pause kept across a relaunch holds a dormant session (#199):
            // Resume starts it through the broadcast.
            || self.storage.pause_of(session_id).await?.is_some();
        if paused {
            self.broadcast(session_id, RESUME_NOTICE, Authored::ByHost).await?;
        }
        // An explicit resume also releases a saved pre-restart Pause when
        // the new runtime has no in-memory latch (or has yet to start).
        #[cfg(unix)]
        self.bridge.release_restart_pause(session_id).await?;
        Ok(())
    }

    /// **The Stop button, end to end** (round 11): decide with
    /// [`cancel_session_turn`](Self::cancel_session_turn), then drive the
    /// interrupt → SIGKILL escalation OFF-THREAD — including the atomic-op
    /// deferral, which used to live in the Tauri command: the 8 s cap, the
    /// 100 ms poll and the `deferred_ms` telemetry were policy no test could
    /// reach and no non-Tauri caller could get right. Returns as soon as the
    /// escalation is detached, so the command (and any other caller) returns
    /// immediately and the UI keeps showing "Pausing…" for the window.
    ///
    /// `pressed_at` is stamped by the caller at the top, so `cancel_events.
    /// pressed_at` is when the USER acted, not when the escalation finished —
    /// the gap between the two is precisely what a user experiences as "Stop
    /// didn't do anything".
    pub async fn cancel_and_escalate(self: &Arc<Self>, session_id: &str, pressed_at: String) -> Result<()> {
        self.cancel_and_escalate_inner(session_id, pressed_at, None).await.map(|_| ())
    }

    pub(crate) async fn pause_session_controlled(self: &Arc<Self>, session_id: &str, claim: &crate::signaling::ControlClaim, audit: i64) -> Result<bool> {
        self.cancel_and_escalate_inner(session_id, crate::storage::now_utc(), Some((claim, audit))).await
    }

    async fn cancel_and_escalate_inner(self: &Arc<Self>, session_id: &str, pressed_at: String, control: Option<(&crate::signaling::ControlClaim, i64)>) -> Result<bool> {
        // **What the turn was doing, read FIRST** (feedback #44(2), EYES G1):
        // the interrupt ends the turn, and ending it clears its clock and tool
        // record. Recorded on the cancel row and said in the chat.
        let snapshot = self.press_snapshot(session_id).await;
        // During boot every participant is busy orienting and nobody holds a
        // turn, so the row must not say one was held (EYES, C20 review).
        let booting = self
            .sessions
            .lock()
            .await
            .get(session_id)
            .is_some_and(|h| h.booting.load(Ordering::Acquire));
        let outcome = self.cancel_session_turn_inner(session_id, control).await?;
        let paused = !matches!(outcome, CancelOutcome::Done);
        let stamp = match &outcome {
            CancelOutcome::Done => None,
            CancelOutcome::Interrupting(ticket) | CancelOutcome::Deferred(_, ticket) => ticket.stamp.clone(),
        };
        // The escalation is scheduled FIRST, then the press is said: a busy
        // database delays the notice, never the interrupt (#216, EYES
        // 8ab2bcc6).
        match outcome {
            CancelOutcome::Done => {}
            CancelOutcome::Interrupting(ticket) => {
                // The common path: interrupt every agent and drive the ~2s
                // SIGKILL escalation off-thread. Detached so this returns at
                // once. An `Arc<Self>` (not `&self`) so the task can re-acquire
                // `sessions` without holding it across the wait.
                let this = Arc::clone(self);
                let sid = session_id.to_string();
                let pressed_at = pressed_at.clone();
                let snapshot = snapshot.clone();
                tokio::spawn(async move {
                    this.interrupt_then_escalate(&sid, &pressed_at, 0, false, snapshot, ticket).await;
                });
            }
            CancelOutcome::Deferred(flag, ticket) => {
                // Poll atomic work and pump backlog before interrupting, with a
                // hard cap so a hung op still gets cancelled (the SIGKILL
                // fallback reaps it). Detached, like the common path.
                let this = Arc::clone(self);
                let sid = session_id.to_string();
                let pressed_at = pressed_at.clone();
                let snapshot = snapshot.clone();
                tokio::spawn(async move {
                    let (deferred_ms, capped) =
                        await_atomic_op_or_cap(&flag, ATOMIC_OP_DEFERRAL_CAP).await;
                    if capped {
                        tracing::warn!(
                            session_id = %sid,
                            "cancel: interruption deferral hit the cap — interrupting now"
                        );
                    }
                    // Recorded because this window is the leading candidate for
                    // "Stop kept working": it delays the interrupt by up to the
                    // cap before anything is even sent.
                    this.interrupt_then_escalate(&sid, &pressed_at, deferred_ms, capped, snapshot, ticket)
                        .await;
                });
            }
        }
        // The Pause's record, written only now that its stop is under way: a
        // busy database delays the record, never the interrupt (#199, EYES
        // 8ab2bcc6). One that cannot be written is said, so nobody believes a
        // relaunch will keep it.
        if let Some(stamp) = stamp {
            let by = match control {
                Some((claim, _)) => crate::storage::PausedBy::Controller {
                    session: claim.actor.session_id.clone(),
                    slug: claim.actor.slug.clone(),
                },
                None => crate::storage::PausedBy::User,
            };
            match self.pause_records.record(&self.storage, session_id, &stamp, &by).await {
                crate::core::pause_record::RecordOutcome::Failed(_) => self.say_pause_not_stored(session_id).await,
                // The window may already have read "no row" (#199).
                crate::core::pause_record::RecordOutcome::Recorded => {
                    self.bridge.notify_pause_stored(session_id.to_string())
                }
                crate::core::pause_record::RecordOutcome::Superseded => {}
            }
        }
        if let Some(snap) = snapshot.as_ref() {
            tracing::info!(session_id, ?snap, booting, "cancel: what the turn was doing at the press");
            crate::core::post_system_notice(
                &self.storage,
                Some(&self.bridge),
                session_id,
                MessageKind::SystemNotice,
                pause_notice(snap, booting),
                None,
            )
            .await;
        }
        Ok(paused)
    }

    /// The current roster's pump clocks (#241). A replacement cannot lend
    /// its readings to a snapshot of the previous runtime.
    pub(crate) async fn session_progress(&self, session_id: &str, activity: &Arc<ActivityTracker>) -> Option<serde_json::Value> {
        let sessions = self.sessions.lock().await;
        let handle = sessions.get(session_id)?;
        if !Arc::ptr_eq(&handle.activity, activity) {
            return None;
        }
        let readings = handle.agents().map(|agent| {
            let (signal, visible) = handle.liveness.iter()
                .find(|(slug, _)| slug == &agent.slug)
                .and_then(|(_, weak)| weak.upgrade())
                .map(|live| live.progress_ages_ms())
                .unwrap_or_default();
            serde_json::json!({"slug":agent.slug, "signal_age_ms":signal, "visible_age_ms":visible})
        }).collect();
        Some(serde_json::Value::Array(readings))
    }

    /// What the turn in flight is doing right now (feedback #44(2)). The holder
    /// is the BUSY participant — the activity tracker's view, the one the
    /// turn-status line shows. `None` when nobody is mid-turn, the session is
    /// not live, or the participant's pump is gone.
    pub async fn press_snapshot(&self, session_id: &str) -> Option<crate::storage::PressSnapshot> {
        let sessions = self.sessions.lock().await;
        let handle = sessions.get(session_id)?;
        handle.liveness.iter().find_map(|(slug, liveness)| {
            if !handle.activity.is_busy_slug(slug) {
                return None;
            }
            Some(press_snapshot_from(slug, &liveness.upgrade()?.snapshot()))
        })
    }

    /// Note why `slug`'s turn was ended, for its next page. `None`: it was in
    /// no turn, so there is nothing to say.
    fn note_cut(&self, session_id: &str, slug: &str, cut: Option<TurnCut>) {
        if let Some(cut) = cut {
            self.storage.note_turn_cut(session_id, slug, cut);
        }
    }

    /// The interrupt half of a cancel: send a `control_request` interrupt to both
    /// live agents (abort the in-flight turn, keep the process — warm cache, no
    /// `--resume` respawn), wait up to `INTERRUPT_ESCALATION` for them to go idle,
    /// and SIGKILL-escalate via [`end_paused_runtimes`](Self::end_paused_runtimes) only if
    /// they don't honor it in time. Queues the post-cancel reconciliation nudge in
    /// EITHER outcome. Driven by a detached task from the Tauri command — the
    /// non-atomic path immediately, the atomic-deferred path once the op completes.
    pub async fn interrupt_then_escalate(
        &self,
        session_id: &str,
        pressed_at: &str,
        deferred_ms: u64,
        deferral_capped: bool,
        // Read at the press, before this interrupt (feedback #44(2)).
        snapshot: Option<crate::storage::PressSnapshot>,
        // THIS Pause and the runtimes it is about, taken with the latch: the
        // only ones it may interrupt, stop, end or release (EYES 89e0f230,
        // 8ab2bcc6) — not a resumed session's, not a newer Pause's, not a
        // replacement runtime.
        ticket: PauseTicket,
    ) {
        let entered = std::time::Instant::now();
        let generation = ticket.generation;
        let (activity, cancel_superseded, hands_queued, eyes_queued) = {
            let sessions = self.sessions.lock().await;
            let Some(handle) = sessions.get(session_id) else {
                return; // session gone → nothing to cancel
            };
            if !ticket.stands(handle) {
                tracing::info!(session_id, "cancel: the Pause was resumed or replaced before its escalation began — nothing done");
                return;
            }
            // Participants that CANNOT edit files go first (side-effect-safe), then
            // the ones that can —
            // mirrors end_paused_runtimes. `interrupt` is best-effort (&self try_send);
            // a full/closed control channel returns false and the idle-watch below
            // times out into the SIGKILL fallback.
            //
            // KEEP the booleans. They used to be discarded, which made a DROPPED
            // interrupt indistinguishable from one the agent received and ignored
            // — two different bugs with the same symptom, and no way to tell them
            // apart after the fact.
            // Mutation-capable agents LAST — the ordering is the point, so iterate
            // by capability rather than by turn position (which puts the
            // executor at 0). rc3 D10/D11: was `a.slug != "brian"`, and with
            // role-derived slugs that predicate matched EVERY agent, so the
            // executor would have been interrupted first, mid-tool. `None` =
            // this session has no non-mutating peer.
            let mut eyes_queued: Option<bool> = None;
            for agent in handle.agents().filter(|a| !a.edits_files() && ticket.owns(a)) {
                let cut = turn_cut_by(handle, &agent.slug, TurnCut::Pause);
                let queued = agent.interrupt("cancel");
                self.note_cut(session_id, &agent.slug, cut);
                if !queued {
                    tracing::warn!(session_id, slug = %agent.slug, "cancel: peer interrupt was NOT queued");
                }
                eyes_queued = Some(eyes_queued.unwrap_or(true) && queued);
            }
            let hands_queued = handle.hands().is_some_and(|h| {
                ticket.owns(h) && {
                    let cut = turn_cut_by(handle, &h.slug, TurnCut::Pause);
                    let queued = h.interrupt("cancel");
                    self.note_cut(session_id, &h.slug, cut);
                    queued
                }
            });
            if !hands_queued {
                tracing::warn!(session_id, "cancel: HANDS interrupt was NOT queued");
            }
            (
                Arc::clone(&handle.activity),
                Arc::clone(&handle.cancel_superseded),
                hands_queued,
                eyes_queued,
            )
        };

        let deadline = tokio::time::Instant::now() + INTERRUPT_ESCALATION;
        let both_idle = activity.await_both_idle(deadline).await;
        let superseded = cancel_superseded.load(Ordering::Acquire);
        let idled = activity.idled_since_cancel();
        let outcome = Self::escalation_outcome(both_idle, superseded, idled);

        // #216 (EYES 84548bd0, 6ec6fcd7, 89e0f230): FIRST, before any
        // bookkeeping that awaits a database or a lock, the Pause's processes
        // are dealt with — the atomic grace was already given:
        // - a runtime the prompt gate does not guard is stopped at the
        //   process, or ENDED by its owner's kill where it cannot be stopped
        //   (Windows, a failed signal), its stale session fenced — only while
        //   THIS Pause stands (EYES 1818f988);
        // - on a timeout, the turns that did not stop are ended — only while
        //   THIS Pause stands, and only the runtimes it interrupted, checked
        //   under the reacquired lock;
        // - and each end is CONFIRMED (the owner reaped the process) before
        //   the session may read Paused: until `end_pause_stop` it still
        //   reads as stopping. A confirmation is waited for up to
        //   `PAUSE_EXIT_CONFIRMATION`; one that does not come is said.
        let stopped = activity.stop_unguarded_of(generation);
        let killed = if matches!(outcome, EscalationOutcome::Sigkill) {
            self.end_paused_runtimes(session_id, &ticket).await
        } else {
            Vec::new()
        };
        let confirm_by = tokio::time::Instant::now() + PAUSE_EXIT_CONFIRMATION;
        let mut unconfirmed: Vec<String> = Vec::new();
        for (slug, how) in &stopped {
            if *how == crate::agents::spawn::GroupStop::Ended
                && !crate::agents::spawn::await_ended(session_id, slug, confirm_by).await
            {
                unconfirmed.push(slug.clone());
            }
        }
        for (slug, end) in &killed {
            let left = confirm_by.saturating_duration_since(tokio::time::Instant::now());
            if let Err(e) = end.wait_stopped(left).await {
                tracing::warn!(session_id, agent = %slug, error = %e, "pause: the end of a runtime was not confirmed");
                unconfirmed.push(slug.clone());
            }
        }
        // A stop is read back too, never taken from the signal alone (#250).
        // The reading has run since the signal, within its own bound.
        let running = activity.confirm_stops(&stopped).await;
        let stop_window_ms = deferred_ms + entered.elapsed().as_millis() as u64;
        // An end not confirmed in time leaves the session paused but not at
        // rest (#216 A4): the readers and the window say so until Resume.
        if !unconfirmed.is_empty() {
            activity.mark_exit_unconfirmed(generation);
        }
        activity.end_pause_stop(generation);
        // The stored reading follows the settled one (display only, #199).
        if let Some(stamp) = &ticket.stamp {
            self.pause_records.refresh(&self.storage, session_id, stamp).await;
        }
        if !stopped.is_empty() {
            tracing::info!(session_id, ?stopped, ?running, window_ms = stop_window_ms, "pause: unguarded runtimes dealt with at the process");
        }

        // Record BEFORE acting: a SIGKILL tears the session down, and telemetry
        // written after that is telemetry you don't get for the case you most
        // need it. Best-effort — losing a row must never block a cancel.
        let record = crate::storage::CancelEventRecord {
            session_id: session_id.to_string(),
            pressed_at: pressed_at.to_string(),
            settled_at: crate::storage::now_utc(),
            deferred_ms: deferred_ms as i64,
            deferral_capped,
            slot0_interrupt_queued: Some(hands_queued),
            slot1_interrupt_queued: eyes_queued,
            both_idle,
            cancel_superseded: superseded,
            idled_since_cancel: idled,
            outcome: match outcome {
                EscalationOutcome::InterruptHonored => "honored",
                EscalationOutcome::SupersededByUser => "superseded",
                EscalationOutcome::Sigkill => "sigkill",
            }
            .to_string(),
            snapshot,
        };
        if let Err(e) = self.storage.insert_cancel_event(&record).await {
            tracing::warn!(?e, session_id, "cancel: could not record cancel event");
        }

        let ended_any = stopped.iter().any(|(_, how)| *how == crate::agents::spawn::GroupStop::Ended);
        if ended_any || !killed.is_empty() {
            self.pending_reconcile.lock().await.insert(session_id.to_string());
        }
        if !stopped.is_empty() {
            use crate::agents::spawn::GroupStop;
            let names = |want: GroupStop| -> Vec<&str> {
                stopped.iter().filter(|(_, how)| *how == want).map(|(slug, _)| slug.as_str()).collect()
            };
            let mut text = format!(
                "⚠ [System: Paused. bot-hq's Pause guard is not running for {}, so ",
                stopped.iter().map(|(slug, _)| slug.as_str()).collect::<Vec<_>>().join(", ")
            );
            let mut parts = Vec::new();
            let mut held = [names(GroupStop::Signalled), names(GroupStop::Absent)].concat();
            held.retain(|slug| !running.iter().any(|r| r == slug));
            if !held.is_empty() {
                parts.push(format!("{} is held stopped until Resume", held.join(", ")));
            }
            if !running.is_empty() {
                parts.push(format!(
                    "{} was sent the stop, and a process of it still ran {} s later: it may go on during the Pause",
                    running.join(", "),
                    crate::agents::spawn::STOP_READBACK.as_secs()
                ));
            }
            let ended = names(GroupStop::Ended);
            if !ended.is_empty() {
                parts.push(format!(
                    "{} could not be stopped and was ended; Resume starts it again",
                    ended.join(", ")
                ));
            }
            text.push_str(&parts.join(", and "));
            text.push_str(&format!(" ({stop_window_ms} ms after the Pause).]"));
            crate::core::post_system_notice(&self.storage, Some(&self.bridge), session_id, MessageKind::SystemNotice, text, None).await;
        }
        if !unconfirmed.is_empty() {
            unconfirmed.sort();
            unconfirmed.dedup();
            crate::core::post_system_notice(
                &self.storage,
                Some(&self.bridge),
                session_id,
                MessageKind::SystemNotice,
                format!(
                    "⚠ [System: Paused, but bot-hq could not confirm within {} s that the runtime of {} it ended has exited.]",
                    PAUSE_EXIT_CONFIRMATION.as_secs(),
                    unconfirmed.join(", ")
                ),
                None,
            )
            .await;
        }

        match outcome {
            EscalationOutcome::InterruptHonored => {
                // Process alive at a turn boundary (Cancelling auto-cleared to Idle).
                // Queue the nudge so the next user message reconciles the workspace.
                self.pending_reconcile
                    .lock()
                    .await
                    .insert(session_id.to_string());
                tracing::info!(
                    session_id,
                    "cancel: interrupt honored — process kept alive (warm cache)"
                );
            }
            EscalationOutcome::SupersededByUser => {
                // The user's message (with its own preempt interrupt in `broadcast`)
                // already aborted the stuck turn — a SIGKILL would needlessly kill
                // the fresh turn + warm cache. Skip it; clear any lingering
                // Cancelling AND the pause latch (the user already steered —
                // landing in Paused after their message would re-halt the session
                // they just woke). `broadcast` also clears it; this covers the
                // escalation racing ahead of that clear.
                // Only THIS Pause's: a newer one since stands (EYES 8ab2bcc6).
                let released = activity.release_pause_of(generation);
                tracing::info!(
                    session_id,
                    released,
                    "cancel: superseded by a user message — skipping SIGKILL fallback"
                );
            }
            EscalationOutcome::Sigkill => {
                // Already ended above, before the bookkeeping — or left alone
                // because the Pause was resumed or replaced meanwhile.
                tracing::warn!(
                    session_id,
                    secs = INTERRUPT_ESCALATION.as_secs(),
                    ended = killed.len(),
                    "cancel: interrupt not honored in time — SIGKILL fallback"
                );
            }
        }
    }

    /// The kill half of a cancel (the SIGKILL fallback of
    /// [`interrupt_then_escalate`](Self::interrupt_then_escalate) when a turn
    /// does not honour the interrupt in time). Re-acquires `sessions` and
    /// ends ONLY the runtimes the Pause of `ticket` interrupted
    /// (`(slug, incarnation id)`), and only while that Pause stands (EYES
    /// 89e0f230): a Resume, a newer Pause or a replacement runtime between
    /// the interrupt and now is left alone. Agents that cannot edit files go
    /// first (side-effect-safe); a mutation-capable one may be mid-tool, so
    /// it goes last. The stale session is fenced against any respawn but
    /// Resume's. Returns each ended runtime's stop control, to confirm its
    /// exit with.
    async fn end_paused_runtimes(
        &self,
        session_id: &str,
        ticket: &PauseTicket,
    ) -> Vec<(String, crate::agents::spawn::StopControl)> {
        let mut sessions = self.sessions.lock().await;
        let Some(handle) = sessions.get_mut(session_id) else { return Vec::new() };
        if !ticket.stands(handle) {
            tracing::info!(session_id, "cancel: the Pause was resumed or replaced before its kill — nothing ended");
            return Vec::new();
        }
        let mut ended = Vec::new();
        for edits in [false, true] {
            for agent in handle.agents_mut().filter(|a| a.edits_files() == edits && ticket.owns(a)) {
                let end = agent.handle.stop_control();
                end.end_for_pause();
                ended.push((agent.slug.clone(), end));
            }
        }
        if !ended.is_empty() {
            handle.activity.fence_respawn();
            tracing::info!(session_id, ended = ended.len(), "cancel: killed in-flight turn(s)");
        }
        ended
    }

    /// Close a session — both the user's Close button (`tauri_cmd::sessions`)
    /// and the agent's own `close_session` MCP tool (via the control-event
    /// worker in `main.rs`) land here.
    ///
    /// **rc3 D15 splits this.** When the session qualifies for a close-out
    /// learnings turn ([`close_learnings::decide`]), the row is closed and the
    /// UI is told immediately, the turn runs DETACHED, and teardown follows it.
    /// The close itself never waits: D15's *"a failed or slow write never
    /// delays the close and never leaves the session un-closable."* Every other
    /// session takes [`Self::teardown_session`] directly, which is this
    /// function's pre-D15 body unchanged.
    ///
    /// The ordering inside the epilogue arm is the load-bearing part. The row
    /// must be closed and `SessionClosed` fired BEFORE the turn, or the close
    /// blocks on it; teardown must come AFTER, or the agent's `cl_write_file`
    /// reaches a bridge that has already forgotten the session
    /// (`unregister_session` drops both the project map and the close gate).
    pub async fn close_session(
        self: &Arc<Self>,
        id: &str,
        archive: bool,
        path: close_learnings::ClosePath,
    ) -> Result<()> {
        self.close_session_inner(id, archive, path, DeleteWord::None, None).await.map(|_| ())
    }

    /// The user's own Close. `shown` is their word that the files git ignores
    /// go with the session's worktree, for the list a dialog showed
    /// (`WorktreePreview::digest`). `None`: another list is there now, so
    /// nothing was deleted and nothing was closed. The list is read once more
    /// where the worktree is removed: what an agent wrote until its runtime
    /// stopped, or in a close-out turn, is not deleted either.
    pub async fn close_session_by_user(self: &Arc<Self>, id: &str, archive: bool, shown: Option<String>) -> Result<Option<WorktreeFate>> {
        let word = match shown {
            None => DeleteWord::None,
            Some(shown) if self.lists_as_shown(id, &shown).await? => DeleteWord::Shown(shown),
            Some(_) => return Ok(None),
        };
        self.close_session_inner(id, archive, close_learnings::ClosePath::User, word, None).await.map(Some)
    }

    /// Is `shown` still the list of the ignored files in the session's worktree?
    async fn lists_as_shown(&self, id: &str, shown: &str) -> Result<bool> {
        let row = self.storage.get_session(id).await?;
        let Some((base, worktree)) = row.and_then(|row| row.base_repo_path.zip(row.working_repo_path)) else { return Ok(false) };
        let seen = tokio::task::spawn_blocking(move || crate::core::worktree_close::preview(std::path::Path::new(&base), std::path::Path::new(&worktree)))
            .await
            .context("reading the files in the session's worktree")?;
        Ok(seen.is_some_and(|seen| seen.digest == shown))
    }

    pub(crate) async fn close_session_controlled(self: &Arc<Self>, id: &str, archive: bool, delete_ignored: bool, claim: &crate::signaling::ControlClaim, audit: i64) -> Result<WorktreeFate> {
        let word = if delete_ignored { DeleteWord::Unseen } else { DeleteWord::None };
        self.close_session_inner(id, archive, close_learnings::ClosePath::User, word, Some((claim, audit))).await
    }

    async fn close_session_inner(self: &Arc<Self>, id: &str, archive: bool, path: close_learnings::ClosePath, word: DeleteWord, control: Option<(&crate::signaling::ControlClaim, i64)>) -> Result<WorktreeFate> {
        let outcome = self.close_session_with_epilogue(id, archive, path, word, control).await;
        self.finish_session_close(id, path, outcome).await
    }

    pub(super) async fn finish_session_close(
        self: &Arc<Self>, id: &str, path: close_learnings::ClosePath, outcome: Result<WorktreeFate>,
    ) -> Result<WorktreeFate> {
        // Teardown can fail after the row and its link have already closed.
        if outcome.is_err() {
            self.notify_project_driver_changed();
        }
        match self.storage.project_driver_association(id).await {
            Ok(Some((_, false))) if matches!(path, close_learnings::ClosePath::Agent) => {
                // The control worker also handles halts and staged delivery.
                let core = Arc::clone(self);
                tokio::spawn(async move { core.reconcile_project_drivers().await });
            }
            Ok(Some((_, false))) => self.reconcile_project_drivers().await,
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, session_id = %id, "checking for a closed project Driver"),
        }
        outcome
    }

    pub(crate) async fn close_driver_for_project_removal(&self, id: &str, unregister: Option<&str>) -> Result<()> {
        let registry_close = unregister.map_or(RegistryDriverClose::DeleteOrReconcile, RegistryDriverClose::Unregister);
        self.teardown_session(id, None, DeleteWord::None, None, Some(registry_close)).await?;
        Ok(())
    }

    /// The caller holds the session lifecycle lock until it finishes renaming.
    pub(crate) async fn quiesce_driver_for_rename(&self, id: &str) -> Result<bool> {
        let (mut handle, restart) = {
            let mut sessions = self.sessions.lock().await;
            let Some(handle) = sessions.get(id) else { return Ok(false) };
            anyhow::ensure!(!handle.booting.load(Ordering::Acquire) && !handle.agents().any(|agent| handle.is_orienting(agent)) && !handle.activity.turn_in_flight()
                && !handle.in_atomic_tool.pending()
                && handle.activity.current() != super::SessionActivity::Cancelling
                && handle.change_run.as_ref().is_none_or(|run| run.is_done()),
                "the project's Driver is working; rename it when the Driver is at rest");
            let restart = !handle.is_stale() && !handle.activity.is_paused();
            let handle = sessions.remove(id).expect("the session is still locked");
            self.stop_roster_for_restart(&handle, TurnCut::SessionRestart);
            (handle, restart)
        };
        if let Err(error) = self.quiesce_session_handle(&mut handle).await {
            self.sessions.lock().await.insert(id.to_string(), handle);
            return Err(error);
        }
        Ok(restart)
    }

    async fn close_session_with_epilogue(self: &Arc<Self>, id: &str, archive: bool, path: close_learnings::ClosePath, word: DeleteWord, control: Option<(&crate::signaling::ControlClaim, i64)>) -> Result<WorktreeFate> {
        if let Some((claim, _)) = control { self.bridge.authorize_control_effect(claim).await?; }
        let decision = self.close_epilogue_decision(id, path).await;
        // One short hold decides both facts: is an epilogue ALREADY in flight
        // for this session (round 11 — asked for every decision, because the
        // epilogue's own agent closing on the turn it was given decides
        // SkipBusy/SkipAlreadyHandled, never Run), and — only when the decision
        // wants a turn — did this call win the claim. `insert` returns false
        // when the id is already there, so the claim is atomic, and the
        // decision runs outside the hold — no `epilogue_in_flight` →
        // `sessions` lock nesting.
        let (claimed, in_flight) = {
            let mut set = self.epilogue_in_flight.lock().await;
            if set.contains(id) {
                (false, true)
            } else if decision == close_learnings::Epilogue::Run {
                (set.insert(id.to_string()), false)
            } else {
                (false, false)
            }
        };
        // Exhaustive on purpose — see `ClosePlan`. Deleting the epilogue arm
        // has to be a compile error, not a silently inert feature.
        match close_learnings::plan(decision, claimed, in_flight) {
            close_learnings::ClosePlan::TearDownNow => {
                self.teardown_session(id, Some(archive), word, control, None).await
            }
            close_learnings::ClosePlan::JoinInFlight => {
                if let Some((claim, audit)) = control {
                    let lifecycle = self.lifecycle_lock(id);
                    let _guard = lifecycle.lock().await;
                    self.bridge.close_controlled_session_row(claim, id, archive, audit).await?;
                    self.bridge.notify_session_closed(id.to_string()).await;
                    return Ok(WorktreeFate::Later);
                }
                // The other close owns the teardown; doing it here kills the
                // learnings turn it just started (B2-5). The row is already
                // closed by that path, so the user's Close has taken effect —
                // except the ARCHIVE half (round 11): the winner may have closed
                // unarchived, and
                // `close_session` cannot re-apply the flag on a closed row, so
                // a "close and archive" that joins applies it here.
                if archive {
                    match self.storage.archive_session(id).await {
                        Ok(true) => {
                            self.bridge.notify_session_closed(id.to_string()).await;
                        }
                        Ok(false) => {}
                        Err(e) => {
                            tracing::warn!(?e, session_id = %id, "close: archive on join failed");
                        }
                    }
                }
                tracing::debug!(
                    session_id = %id,
                    archive,
                    "close: an epilogue is already in flight; leaving the teardown to it"
                );
                Ok(WorktreeFate::Later)
            }
            close_learnings::ClosePlan::RunEpilogueFirst => {
                // Closed and off the UI's hands from here; the turn is epilogue.
                let closed = if let Some((claim, audit)) = control {
                    let lifecycle = self.lifecycle_lock(id);
                    let _guard = lifecycle.lock().await;
                    self.bridge.close_controlled_session_row(claim, id, archive, audit).await
                } else {
                    self.storage.close_session(id, archive).await
                };
                if let Err(error) = closed {
                    self.epilogue_in_flight.lock().await.remove(id);
                    return Err(error);
                }
                self.bridge.notify_session_closed(id.to_string()).await;
                let this = Arc::clone(self);
                let sid = id.to_string();
                tokio::spawn(async move {
                    this.run_close_epilogue(&sid).await;
                    // `archive` is already applied — the row closed before the
                    // turn. Retain ownership through teardown: otherwise a
                    // reopen in the gap could be killed by this old close.
                    if let Err(e) = this.teardown_session(&sid, None, word, None, None).await {
                        tracing::warn!(?e, session_id = %sid, "close epilogue: teardown failed");
                    }
                    // Release on both success and failure, without stranding
                    // the session on an old close-out claim.
                    this.epilogue_in_flight.lock().await.remove(&sid);
                });
                Ok(WorktreeFate::Later)
            }
        }
    }

    /// Does this session get a close-out learnings turn (rc3 D15)?
    ///
    /// Reads the three live facts [`close_learnings::decide`] needs and hands
    /// them over; the policy is entirely in `decide`, so the arms are unit-
    /// tested without a session. A session that is not live at all cannot take
    /// a turn, and an unreadable roster is treated as "no writer" — the silent
    /// skip, which is the safe direction: D15 would rather nothing happen than
    /// have a session prompted into writing the library on a guess.
    async fn close_epilogue_decision(
        &self,
        id: &str,
        path: close_learnings::ClosePath,
    ) -> close_learnings::Epilogue {
        let activity = {
            let sessions = self.sessions.lock().await;
            match sessions.get(id) {
                // A roster worker may have retired the writer but not yet
                // installed its replacement. No epilogue can run in that gap.
                Some(handle) if handle.change_run.as_ref().is_some_and(|run| !run.is_done()) =>
                    return close_learnings::Epilogue::SkipBusy,
                // A STALE handle is treated as no session at all, and that is
                // the sharpest edge here: `broadcast` auto-heals a stale
                // session by RESPAWNING it, so asking one for its learnings
                // would start a fresh subprocess with none of this session's
                // context and hand it "write what you learned" — the exact
                // filler D15 exists to prevent, produced by the mechanism meant
                // to capture knowledge. If the agents are gone, so is anything
                // they learned.
                Some(handle) if !handle.is_stale() => handle.activity.current(),
                _ => return close_learnings::Epilogue::SkipNoWriter,
            }
        };
        let any_writer = match self.storage.participants_for_session(id).await {
            Ok(roster) => roster.iter().any(|p| {
                p.enabled
                    && crate::agents::CapabilitySet::from_json(&p.capabilities)
                        .is_some_and(|caps| {
                            caps.contains(crate::agents::Capability::WriteContextLibrary)
                        })
            }),
            Err(e) => {
                tracing::warn!(?e, session_id = %id, "close epilogue: roster unreadable; skipping");
                false
            }
        };
        let (cl_written, close_nudged) = self.bridge.close_gate_flags(id).await;
        // Is the standing halt one of the pump's "this writer cannot answer"
        // declarations (provider limit / error streak)? Round 13,
        // `s-58f9a790`: the epilogue asked a credit-dead writer, read the
        // error text as a decline, and recorded "nothing worth recording"
        // over a session with real learnings. A read failure decides
        // "healthy" — a wrongly-run epilogue is the old behaviour, a wrongly
        // skipped one loses a write.
        let writer_unwell = close_learnings::writer_unwell(
            self.storage
                .session_halt(id)
                .await
                .ok()
                .flatten()
                .as_ref()
                .map(|(_, reason, _)| reason.as_str()),
        );
        let decision = close_learnings::decide(
            activity,
            any_writer,
            cl_written,
            close_nudged,
            writer_unwell,
            path,
        );
        if decision == close_learnings::Epilogue::SkipWriterUnwell {
            // The one Skip that posts a row: silence here is how the archive
            // gets a false "nothing worth recording" — or nothing at all —
            // where the truth is "the writer could not be asked".
            crate::core::post_system_notice(
                &self.storage,
                Some(self.bridge.as_ref()),
                id,
                crate::storage::MessageKind::SystemNotice,
                "⚠ [System: close-out learnings — skipped: the writer hit a provider \
                 limit or repeated errors and could not be asked. Anything this \
                 session learned was not recorded.]",
                None,
            )
            .await;
        }
        // **Three of the four arms were silent, and only one of them by
        // requirement.** D15 asks for `SkipNoWriter` to make no noise TO THE
        // USER — a row — and says nothing about the log. The cost of the other
        // two being silent was paid on 2026-08-13: no session had ever run an
        // epilogue, and nothing recorded which arm had refused it, so the
        // written-down diagnosis blamed a slow ring instead. Same argument D26
        // made for agent health the same morning.
        //
        // INFO, and the inputs alongside the verdict: a close happens once per
        // session, and a verdict without what produced it only moves the guess
        // one level down.
        tracing::info!(
            session_id = %id,
            ?decision,
            ?path,
            ?activity,
            any_writer,
            cl_written,
            close_nudged,
            writer_unwell,
            "close epilogue decision"
        );
        decision
    }

    /// The detached half of D15: ask, wait, and record what happened.
    ///
    /// Never returns an error — it is fire-and-forget by construction, and its
    /// only product is the row. A delivery failure and a decline both end here
    /// with a `system_notice`, saying different things, which is the D15 item
    /// this closes: *"a fire-and-forget write that FAILS looks identical to one
    /// that correctly declined."*
    async fn run_close_epilogue(&self, id: &str) {
        use close_learnings::Outcome;
        let outcome = match self
            .broadcast(
                id,
                close_learnings::CLOSE_LEARNINGS_PROMPT,
                Authored::ByHostInstruction("[System: close-out learnings]"),
            )
            .await
        {
            Err(e) => Outcome::Failed(e.to_string()),
            Ok(()) => {
                let activity = {
                    let sessions = self.sessions.lock().await;
                    sessions.get(id).map(|h| Arc::clone(&h.activity))
                };
                match activity {
                    // The handle vanished under us (a concurrent close). Not a
                    // failure to report — nothing was asked and nothing hung.
                    None => return,
                    Some(activity) => {
                        // WAIT FOR THE TURN, THEN FOR THE LAP — two separate
                        // ways to answer before the agents have said anything,
                        // and D15 shipped with both.
                        //
                        // 1. This used to wait `await_both_idle` immediately,
                        //    on a comment claiming `broadcast` marks every agent
                        //    busy before returning. It has not since `519cbba` —
                        //    the ring is the one busy-true writer, and
                        //    `broadcast_marks_nobody_busy` pins exactly that. So
                        //    the wait was answered by the idle state the
                        //    broadcast itself left behind, in 7ms, and every
                        //    close since recorded `Declined` while
                        //    `teardown_session` killed the agents as the ring
                        //    dealt the turn. No epilogue had ever run.
                        // 2. Arming on the busy edge is necessary and not
                        //    sufficient: `await_both_idle` returns on the FIRST
                        //    idle poll, and `hand_turn_to` deliberately leaves
                        //    "the sub-second gap between a completion and the
                        //    next handover" — so on an N≥2 roster the armed wait
                        //    could return in the gap after the first turn and
                        //    kill the participant about to write.
                        //
                        // Hence: arm on the turn starting, then wait for the LAP
                        // to end (the halt slot refilling, or sustained idle
                        // past the handover gap). The CL-write flag is read once
                        // afterwards — never as an early exit, which would tear
                        // down mid-lap and reintroduce (2) for whoever holds the
                        // turn at that moment.
                        let arm_deadline = tokio::time::Instant::now()
                            + close_learnings::CLOSE_EPILOGUE_ARM_TIMEOUT;
                        if !activity.await_turn_started(arm_deadline).await {
                            Outcome::NeverStarted
                        } else {
                            let deadline = tokio::time::Instant::now()
                                + close_learnings::CLOSE_EPILOGUE_TIMEOUT;
                            if activity
                                .await_lap_end(deadline, ActivityTracker::LAP_QUIET_WINDOW)
                                .await
                            {
                                let (wrote, _) = self.bridge.close_gate_flags(id).await;
                                if wrote {
                                    Outcome::Wrote
                                } else {
                                    Outcome::Declined
                                }
                            } else {
                                Outcome::TimedOut
                            }
                        }
                    }
                }
            }
        };
        self.post_close_learnings_row(id, &outcome).await;
    }

    /// Post the epilogue's outcome as a `system_notice`, exactly as the D7
    /// capped-halt notice does (`sequencer::announce_round_cap`): host-authored,
    /// so `origin = 'system'` with a NULL participant.
    ///
    /// **The post is the contract; the notification is the nicety** — a missed
    /// `notify_message_persisted` costs a refetch, a missed row costs the only
    /// account of what the close decided.
    async fn post_close_learnings_row(&self, id: &str, outcome: &close_learnings::Outcome) {
        let body = close_learnings::outcome_notice(outcome);
        if crate::core::post_system_notice(
            &self.storage,
            Some(&self.bridge),
            id,
            MessageKind::SystemNotice,
            body,
            None,
        )
        .await
        .is_none()
        {
            tracing::warn!(
                session_id = %id,
                ?outcome,
                "close epilogue: outcome row not posted; the close has no on-screen account"
            );
        }
    }

    /// Kill the session's processes and drop every trace of it from memory.
    ///
    /// `archive` is `Some(_)` on the direct path (this call closes the row too)
    /// and `None` when [`Self::close_session`]'s D15 epilogue arm already
    /// closed it — the row is closed once, before the epilogue, so the UI never
    /// waits on a learnings turn.
    async fn teardown_session(&self, id: &str, archive: Option<bool>, word: DeleteWord, control: Option<(&crate::signaling::ControlClaim, i64)>, registry_close: Option<RegistryDriverClose<'_>>) -> Result<WorktreeFate> {
        let lifecycle = self.lifecycle_lock(id);
        let _lifecycle = lifecycle.lock().await;
        let mut retired_handle = None;
        // **The global `sessions` lock is held for the remove + kill only.**
        // It used to be taken at the top and held to the end — across the PTY
        // reap, the DB close, the tray withdrawal, the policy-file cleanup, the
        // bridge unregister and a `spawn_blocking(git worktree remove)` — so
        // for the whole of one session's close every other session's
        // `broadcast_as`, `halt_declared`, `resolve_choice` wake,
        // `current_phase` and `get_session_runtime` blocked behind it (round 7).
        // Nothing below needs the map: the handle is out of it, the kills are
        // queued, and the rest is per-session I/O — EXCEPT the row close, which
        // stays under the guard on purpose: "removed from the map" and "closed
        // in storage" must be one step (one UPDATE; the slow work stays
        // outside). What CAN respawn a session in the gap after this block is
        // not `broadcast` (its `Deliver` step errors on a missing handle) but
        // `ensure_session_started` — `respawn_session` fires it on every
        // SessionView mount — so the guard also marks the session `closing`,
        // under this same lock, and `ensure_session_started` refuses the id
        // until the tail below has finished (round 8). The marker is cleared
        // at the end of this function on every path — and it is what makes
        // this function idempotent: two overlapping closes (the epilogue's
        // detached teardown and a user's Close in the same instant; two
        // `TearDownNow` plans) both reach here, and only the one that SET the
        // mark owns the tail. The other returns at once — the handle is
        // already out of the map, the row is being closed, and a second tail
        // would clear the mark while the first is still unregistering
        // (review, round 8).
        {
            let mut sessions = self.sessions.lock().await;
            if let Some((claim, _)) = control { self.bridge.authorize_control_effect(claim).await?; }
            if !self.mark_closing(id, true) {
                tracing::debug!(session_id = %id, "teardown already in progress; joining it");
                return Ok(WorktreeFate::Later);
            }
            let handle = sessions.remove(id);
            // **Row close BEFORE the kills** (round 13). The kill reaches the
            // pump immediately; the pump's died-mid-turn declaration then
            // raced the row close and stamped a ghost "stopped mid-turn —
            // send a message to respawn them" halt onto the closing session
            // (s-a73699ec: declared the same instant as `closed_at`;
            // s-b1d2591b: 37 ms before). With `closed_at` set first, the
            // declare's `closed_at IS NULL` predicate makes any straggler a
            // no-op — and a FAILED row close now kills nothing, leaving the
            // session genuinely respawnable.
            if let Some(archive) = archive {
                let closed = match control {
                    Some((claim, audit)) => self.bridge.close_controlled_session_row(claim, id, archive, audit).await,
                    None => self.storage.close_session(id, archive).await,
                };
                if let Err(e) = closed {
                    // Not torn down after all: put the handle back untouched.
                    if let Some(handle) = handle {
                        sessions.insert(id.to_string(), handle);
                    }
                    self.mark_closing(id, false);
                    return Err(e);
                }
            }
            if let Some(mut handle) = handle {
                if let Some(run) = &handle.change_run { run.cancel(); }
                if registry_close.is_some() {
                    // The row stays open until exit is confirmed. Fence the
                    // current epoch so the pump doesn't report a ghost halt.
                    self.stop_roster_for_restart(&handle, TurnCut::SessionRestart);
                } else {
                    for agent in handle.agents_mut() {
                        agent.handle.kill();
                    }
                }
                retired_handle = Some(handle);
            }
        }
        if let Some(mut handle) = retired_handle {
            if let Err(error) = self.quiesce_session_handle(&mut handle).await {
                // Keep prompt/config files owned while shutdown is unproven.
                // Do not remove the worktree under a possibly live process.
                self.sessions.lock().await.insert(id.to_string(), handle);
                self.mark_closing(id, false);
                return Err(error);
            }
        }
        if let Some(registry_close) = registry_close {
            let project = match registry_close {
                RegistryDriverClose::Unregister(name) => Some(name),
                RegistryDriverClose::DeleteOrReconcile => None,
            };
            if let Err(error) = self.storage.close_project_driver_after_stop(id, project).await {
                // No process remains, but the transaction did not close the
                // row. A later explicit start may create a fresh runtime.
                self.mark_closing(id, false);
                return Err(error);
            }
        }
        // A stage the user left on this session can never deliver now — drop
        // the content and clear the durable slot, so a relaunch does not
        // rehydrate a message for a session that no longer exists.
        {
            let mut stages = self.staged_responses.lock().await;
            stages.slots.remove(id);
            stages.taken.remove(id);
            if let Err(e) = self.storage.set_staged_message(id, None).await {
                tracing::warn!(?e, session_id = %id, "clearing the closed session's staged message failed");
            }
        }
        // End its meeting's Codex process, if a meeting is running. The
        // work hold and the transcript stay on disk with the session.
        self.meetings.end_session(id).await;
        // The session's pending tray items are moot now the agents are gone —
        // withdraw them so a closed session doesn't leave dead `pending` rows.
        // A QUEUED outward publish (0080) is named first: the sweep below
        // retires its row too, and silent loss is what the durable queue exists
        // to prevent.
        self.bridge.announce_queued_dropped_at_close(id).await;
        // An approved command still waiting for its run window would run
        // unattended after the close (EYES 2f046a6f): cancelled, with a row.
        let cancelled = self.bridge.cancel_scheduled_at_close(id).await;
        if cancelled > 0 {
            tracing::info!(session_id = %id, cancelled, "scheduled gate runs cancelled by the close");
        }
        if let Err(e) = self.storage.withdraw_pending_tray_for_session(id).await {
            tracing::warn!(?e, session_id = %id, "withdraw_pending_tray_for_session failed");
        }
        // Drop the canonical session-policy snapshot. It does not carry into
        // the next session this user opens — that session re-seeds from the
        // current general+project blueprints at spawn.
        if let Err(e) = self.bridge.cleanup_session_policy(id).await {
            tracing::warn!(?e, session_id = %id, "cleanup_session_policy failed");
        }
        // The rendered handoff files (`agents::handoff`) are for participants
        // that can still be compacted; none is left. A reopen re-renders them
        // from the docs, which stay with the session.
        self.storage.remove_handoff_files(id);
        // Drop the bridge's in-memory per-session state (project map + awaiting
        // flag) so closed sessions don't leak map entries for the process life.
        self.bridge.unregister_session(id).await;
        // Drop any queued post-cancel reconciliation flag (a session cancelled
        // then closed without a follow-up message would otherwise linger).
        self.pending_reconcile.lock().await.remove(id);
        // Worktree-isolated session: remove its worktree if (and only if) it
        // is clean and holds no ignored file but build output, or the closer
        // gave the word for those (`core::worktree_close`). Never forced — a
        // kept worktree outlives the session so its files are recoverable; the
        // session branch always survives. Whatever was kept or deleted is said
        // in the session's chat.
        let mut fate = WorktreeFate::None;
        if let Ok(Some(row)) = self.storage.get_session(id).await {
            if let (Some(base), Some(wt)) = (row.base_repo_path, row.working_repo_path) {
                let sid = id.to_string();
                match tokio::task::spawn_blocking(move || {
                    crate::core::worktree_close::close_worktree(
                        std::path::Path::new(&base),
                        std::path::Path::new(&wt),
                        &word,
                    )
                })
                .await
                {
                    Ok(closed) => {
                        tracing::info!(session_id = %sid, fate = ?closed, "the session's worktree at its close");
                        fate = closed;
                    }
                    Err(e) => {
                        tracing::warn!(?e, session_id = %sid, "worktree removal task failed");
                    }
                }
            }
        }
        if let Some(said) = fate.row() {
            crate::core::post_system_notice(&self.storage, Some(&*self.bridge), id, MessageKind::SystemNotice, said, None).await;
        }
        // Tell the UI the session is closed so it can navigate away from the
        // (now-closed) session view + refresh its session lists.
        self.bridge.notify_session_closed(id.to_string()).await;
        // Tail done: the session may be respawned again (Archive panel,
        // "reopen for review").
        self.mark_closing(id, false);
        Ok(fate)
    }

    pub async fn list_active_sessions(&self) -> Result<Vec<Session>> {
        self.storage.list_active_sessions().await
    }

    /// Clear the awaiting-user halt for a live session: flip the handle's
    /// atomic AND the bridge's mirror (kept in sync — both point at the same
    /// `Arc<AtomicBool>`, but the bridge copy is what survives if the
    /// `SessionHandle` is dropped).
    ///
    /// Does NOT touch pending-halt ROWS. That is [`Self::user_responded`]'s
    /// job, and it is the only thing that does it — this doc used to say
    /// "callers that also answer those call the halt-clear separately",
    /// which is the arrangement that let one caller forget for 52 occurrences
    /// (rc3 D28).
    async fn clear_awaiting(&self, handle: &SessionHandle, session_id: &str) {
        handle
            .awaiting
            .store(false, std::sync::atomic::Ordering::Release);
        self.bridge.clear_session_awaiting(session_id).await;
    }

    /// **The user responded.** Release the ring and clear the halt they answered
    /// — one call, because they are one event (rc3 **D28**).
    ///
    /// # Why this is a function and not two lines at each call site
    ///
    /// It was two lines at each call site, and they drifted. Three paths mean
    /// "the user responded" — a typed message, an answered tray card, a phase
    /// advance — and each did a different subset:
    ///
    /// | | releases the ring | clears the halt row |
    /// |---|---|---|
    /// | typed message | yes | yes |
    /// | **answered tray card** | yes | **no** |
    /// | phase advance | no | yes |
    ///
    /// So answering a question released the cycle and left its halt row pending
    /// for ever. The bell stayed lit, the user answered again, and the agent —
    /// legitimately, having a new question — parked another. **Measured across
    /// the session archive: 52 occasions where a second tray row opened while
    /// the first was still unanswered**, the worst a single row that sat
    /// unanswered while six more stacked behind it over 53 minutes.
    ///
    /// The user reported it as "answering a question didn't clear a halt, so
    /// they parked another halt after some time, now there are 2 halts in
    /// tray". Every half was individually correct.
    ///
    /// This is the third bug of exactly this shape: a halt shipped with no
    /// release (D19), a health verdict that reached the UI but no record (D26),
    /// and now a release without a clear. The pattern is one event wired through
    /// two halves at N call sites, where nothing makes the halves travel
    /// together. A function is what makes them travel together.
    ///
    /// `mentions` rides along because the ring release already carries it (D17);
    /// a tray answer passes none.
    ///
    /// **There is no `clear_halt` flag any more (2026-08-24, issues.md round
    /// 13).** It existed for one caller: the gate-answer resolve passed
    /// `false` so approving a command would not wipe an unrelated HALT (rc3
    /// D35, `s-86a81478`). But that same call RELEASED the ring — so the slot
    /// survived over a running session, the banner said "waiting on you" above
    /// participants visibly working (`s-b1d2591b`, 08-20 01:29Z), and the
    /// stale slot suppressed the idle watchdog. The invariant now: **whoever
    /// releases (or answers) also clears — a responded-to session holds no
    /// halt.** The AGENT-halt fork LANDED: tray `12951cc3` (answered
    /// 2026-08-24, "halt wins") — a gate answered under a standing agent halt
    /// runs its command without waking the ring, implemented as
    /// `gate_release_suppressed` BEFORE this call, never as a second
    /// clear-or-not path inside it.
    /// `restarts_rotation` rides through to the ring (the starvation fix,
    /// 2026-08-27): `true` for a typed message — the user steering, which
    /// resets the rotation to the front — and `false` for a tray/gate answer,
    /// which releases the ring without resetting, so the rotation steps onward
    /// and the participant after the asker is served. The halt clear does not
    /// depend on it: a responded-to session holds no halt either way.
    ///
    /// `answer_for`: the ASKER of the tray answer this response is (feedback
    /// #133), so a release the ring holds for a live turn can clear a halt
    /// that asker declared before reading it — `None` for everything else.
    async fn user_responded(
        &self,
        session_id: &str,
        mentions: Vec<i64>,
        release_ring: bool,
        restarts_rotation: bool,
        answer_for: Option<String>,
    ) {
        // The halt slot FIRST. If the ring release panicked or the process died
        // between the two, a cleared slot and a halted ring is a session the
        // next message fixes; a released ring and a standing slot is the
        // invisible half.
        match self.storage.clear_session_halt(session_id).await {
            Ok(true) => {
                self.bridge.notify_halts_cleared(session_id.to_string());
            }
            Ok(false) => {}
            Err(e) => tracing::warn!(?e, session_id, "clear_session_halt failed"),
        }
        // `advance_phase` is the one caller that does NOT release: a phase
        // self-advance answers the halt without being a message anyone reads,
        // so waking the ring on it would hand out a turn over an empty backlog.
        if release_ring {
            self.release_ring(session_id, mentions, restarts_rotation, answer_for).await;
        }
    }

    /// The one call that releases the ring. Its two callers see to the halt:
    /// [`Self::user_responded`] and [`Self::release_ring_if_free`]. Returns
    /// whether the ring took it.
    async fn release_ring(&self, session_id: &str, mentions: Vec<i64>, restarts_rotation: bool, answer_for: Option<String>) -> bool {
        self.bridge
            .notify_ring_user_message(session_id, mentions, restarts_rotation, answer_for.into_iter().collect())
            .await
    }

    /// Release the ring unless a halt stands, which clears nothing: the caller
    /// has put aside the one it may. A halt that stands, or that cannot be
    /// read, keeps the ring at rest. `checked` hears what became of it.
    async fn release_ring_if_free(&self, session_id: &str, mentions: Vec<i64>, restarts_rotation: bool, checked: Option<Checked<'_>>) {
        let standing = self.storage.session_halt_snapshot(session_id).await;
        if !matches!(standing, Ok(None)) {
            if let Some(checked) = checked.filter(|_| standing.is_err()) {
                checked.did(|did| did.halt_unreadable = true);
            }
            self.bridge.set_session_awaiting(session_id, "", false).await;
            return;
        }
        let taken = self.release_ring(session_id, mentions, restarts_rotation, None).await;
        if let Some(checked) = checked {
            checked.did(|did| (did.ring_released, did.ring_missed) = (taken, !taken));
        }
    }

    /// Clear exactly the halt a caller read; `false` when it stands no more.
    async fn clear_checked_halt(&self, session_id: &str, halt: &crate::storage::HaltSnapshot) -> Result<bool> {
        let cleared = match &halt.halt_id {
            Some(id) => self.storage.clear_session_halt_if_owned(session_id, id, &halt.by).await?,
            None => self.storage.clear_session_halt_if_legacy(session_id, &halt.by, &halt.reason, &halt.at).await?,
        };
        if cleared {
            self.bridge.notify_halts_cleared(session_id.to_string());
        }
        Ok(cleared)
    }

    /// The participants a user message summons, in the order they were named
    /// (rc3 **D17**).
    ///
    /// **An `@word` that names nobody is ordinary prose, never an error** (D1).
    /// The `@` picker in the composer makes the case rare by construction — it
    /// offers this session's participants and nothing else — but text also
    /// arrives from the plugin proxy, and a message REFUSED for naming a
    /// participant that has since left the roster would be a far worse failure
    /// than a word that did nothing. Same for a read error: the summons is
    /// dropped and the ring carries on, because the user's message landing one
    /// turn later beats it not landing.
    ///
    /// A disabled participant is dropped too. There is no process behind one, so
    /// handing it the turn would stop the cycle on a participant that cannot
    /// complete it — the frozen-cycle case the sequencer's module doc describes,
    /// reached deliberately instead of by accident.
    async fn resolve_mentions(&self, session_id: &str, text: &str) -> Vec<i64> {
        let slugs = crate::core::mentions::parse_mention_slugs(text);
        let mut ids = Vec::with_capacity(slugs.len());
        for slug in slugs {
            // Slug OR the user's label (rc3 D20, migration 0053). Without this
            // the label would break the property `speaker_of`'s doc rests on:
            // a participant reading `[skeptic]` must be reading the string the
            // user would type to summon it. The slug still resolves, so a label
            // that is not mention-shaped costs the alias, never the participant.
            match self.storage.participant_by_mention(session_id, &slug).await {
                Ok(Some(p)) if p.enabled => ids.push(p.id),
                Ok(Some(_)) => tracing::debug!(
                    session_id,
                    %slug,
                    "a mention named a disabled participant; ignored"
                ),
                Ok(None) => tracing::debug!(
                    session_id,
                    %slug,
                    "a mention named nobody in this session; it is ordinary prose"
                ),
                Err(e) => tracing::warn!(
                    session_id,
                    %slug,
                    ?e,
                    "resolving a mention failed; the summons is dropped"
                ),
            }
        }
        ids
    }

    /// The user-message paste gate: `Some(refusal)` when `len` exceeds the
    /// wire clamp, `None` when the message may pass.
    ///
    /// The threshold IS [`crate::storage::WIRE_BODY_CLAMP_BYTES`] — one
    /// constant, two layers. This gate refuses at the door with guidance the
    /// user can act on; the wire clamp truncates whatever gets past every
    /// door (agent dumps, rows already on record). Sharing the constant means
    /// an ACCEPTED user message is never truncated on delivery.
    fn oversized_message_refusal(len: usize) -> Option<String> {
        const CAP: usize = crate::storage::WIRE_BODY_CLAMP_BYTES;
        (len > CAP).then(|| {
            format!(
                "message is {len} bytes — the per-message cap is {CAP} (~50k \
                 tokens). A paste this size wedges the participants' context \
                 windows unrecoverably (s-f6a441ff: a 2.9 MB paste ended the \
                 session). Save the bulk to a file in the working repo and send \
                 the path instead — participants read files selectively."
            )
        })
    }

    pub async fn broadcast(&self, session_id: &str, text: &str, authored: Authored) -> Result<()> {
        self.broadcast_as(session_id, text, UserSend::Typed, authored).await
    }

    /// [`broadcast`](Self::broadcast) with the arrival mode named explicitly.
    /// See [`UserSend`] for why the mode exists and what it decides.
    pub async fn broadcast_as(
        &self,
        session_id: &str,
        text: &str,
        send: UserSend,
        authored: Authored,
    ) -> Result<()> {
        self.broadcast_as_inner(session_id, text, send, authored, None).await
    }

    async fn broadcast_as_inner(&self, session_id: &str, text: &str, send: UserSend, authored: Authored,
        controlled: Option<Controlled<'_>>) -> Result<()> {
        let _admission = self.bridge.restart_barrier.admit()?;
        // The paste gate, FIRST — before any respawn work is spent on a
        // message that will be refused. s-f6a441ff: a 2,977,078-byte paste of
        // prod logs was accepted, delivered, and lodged in both participants'
        // subprocess transcripts; every prompt after it exceeded even the 1M
        // window and the session died volleying "Prompt is too long". The
        // refusal carries the fix the user reached for themselves that day
        // ("i've put it in temp.md") — a file, referenced by path.
        if let Some(refusal) = Self::oversized_message_refusal(text.len()) {
            anyhow::bail!(refusal);
        }
        // Every broadcast releases the Pause, and the Pause's stored row goes
        // BEFORE its latch (#199, EYES 9dd81325): begun here, before the
        // sessions lock, so the wait for the database's writer is this
        // session's alone (EYES 581d89c4). A row that cannot be deleted
        // refuses the message and the Pause stands; a release that ends
        // without lowering the latch puts the row back.
        let mut release = self.pause_records.begin_release(&self.storage, session_id).await?;
        let result = self.broadcast_as_released(session_id, text, send, authored, controlled, &mut release).await;
        let given_up = release.deleted_row().filter(|_| !release.lowered()).map(|pause| pause.paused_at.clone());
        if release.finish().await {
            self.say_pause_not_stored(session_id).await;
        }
        // A release given up after a respawn left a running session with no
        // latch while its Pause is stored again: latch it (#199).
        if let Some(since) = given_up {
            self.relatch_stored_pause(session_id, since).await;
        }
        result
    }

    /// Latch a live session whose Pause, taken at `since`, is stored but whose
    /// tracker does not hold it, and tell the ring.
    async fn relatch_stored_pause(&self, session_id: &str, since: String) {
        let latched = {
            let sessions = self.sessions.lock().await;
            match sessions.get(session_id) {
                Some(handle) if !handle.activity.is_paused() => {
                    handle.activity.latch_pause_at(Some(since));
                    true
                }
                _ => false,
            }
        };
        if latched {
            self.bridge.notify_ring_pause(session_id).await;
        }
    }

    /// The one row a Resume across a relaunch posts (#199): who paused, when,
    /// what did not survive, and the participant whose turn was cut. Returns
    /// that participant when it is still enabled, to be dealt first.
    async fn say_pause_carried(&self, session_id: &str, pause: &crate::storage::SessionPause) -> Option<i64> {
        let by = match (pause.paused_by.as_str(), &pause.controller_slug, &pause.controller_session) {
            (crate::storage::PAUSED_BY_CONTROLLER, Some(slug), Some(session)) => format!("the delegated controller {slug} of {session}"),
            (crate::storage::PAUSED_BY_CONTROLLER, _, _) => "a delegated controller".to_string(),
            _ => "you".to_string(),
        };
        let holder = match pause.turn_participant_id {
            Some(id) => match self.storage.participants_for_session(session_id).await {
                Ok(roster) => roster.into_iter().find(|p| p.id == id && p.enabled),
                Err(e) => {
                    tracing::warn!(session_id, ?e, "reading the roster for the cut turn failed");
                    None
                }
            },
            None => None,
        };
        let mut body = format!(
            "[System: This session was paused across a relaunch (paused by {by} at {}). {}",
            pause.paused_at,
            crate::core::pause_record::PAUSE_CARRIED_NOTICE,
        );
        if let Some(p) = &holder {
            body.push_str(&format!(" @{}, your turn was cut by the Pause; nothing of it is replayed. Continue from the stored record.", p.slug));
        }
        body.push(']');
        crate::core::post_system_notice(&self.storage, Some(&self.bridge), session_id, MessageKind::SystemNotice, body, None).await;
        holder.map(|p| p.id)
    }

    /// The temporary halt standing in the slot, when its wake fell due: claimed
    /// and announced exactly as its timer would (`release_temporary_halt`),
    /// returning the handoff and its declarer. A halt not yet due, a plain
    /// halt or a lost claim fires nothing; the message then clears the slot
    /// as any user message does.
    async fn fire_overdue_halt_wake(&self, session_id: &str) -> Option<(u64, Vec<i64>)> {
        let halt = match self.storage.session_halt_snapshot(session_id).await {
            Ok(Some(halt)) => halt,
            Ok(None) => return None,
            Err(e) => {
                tracing::warn!(session_id, ?e, "reading the halt slot at a carried Resume failed");
                return None;
            }
        };
        if !halt_wake_due(&halt) {
            return None;
        }
        self.fire_halt_wake(session_id, &halt).await
    }

    /// The due wake of `halt` and of no other: its id is matched again.
    async fn fire_halt_wake(&self, session_id: &str, halt: &crate::storage::HaltSnapshot) -> Option<(u64, Vec<i64>)> {
        let wake_at = halt.wake_at.as_deref()?;
        match self.bridge.release_temporary_halt(session_id, &halt.by, wake_at, halt.halt_id.as_deref()).await {
            Ok(fired) => Some(fired),
            Err(outcome) => {
                tracing::info!(session_id, ?outcome, "the overdue wake was not fired at the carried Resume");
                None
            }
        }
    }

    /// A Pause whose row could not be written or put back holds in memory
    /// only: said, so nobody believes a relaunch will keep it.
    async fn say_pause_not_stored(&self, session_id: &str) {
        crate::core::post_system_notice(
            &self.storage,
            Some(&self.bridge),
            session_id,
            MessageKind::SystemNotice,
            crate::core::pause_record::PAUSE_NOT_STORED_NOTICE,
            None,
        )
        .await;
    }

    async fn broadcast_as_released(&self, session_id: &str, text: &str, send: UserSend, authored: Authored,
        controlled: Option<Controlled<'_>>, release: &mut crate::core::pause_record::PauseRelease) -> Result<()> {
        let claim = controlled.map(|c| c.claim);
        let checked = controlled.and_then(|c| c.checked);
        // Auto-heal: if the session went stale (e.g. an agent's stdin pump died,
        // closing the public input channel — a now-deaf agent that would silently
        // drop this message), evict + respawn it before delivering so the user's
        // message isn't lost. The check and the respawn can't be atomic
        // (`ensure_session_started` needs the lock, so we must drop it), so the
        // session could go stale again in the window between them — re-check under
        // the SAME lock hold we deliver under, respawning up to a few times. The
        // healthy `break sessions` keeps that hold through delivery (no TOCTOU);
        // an absent session breaks too → the `ok_or` below errors as before.
        // **This is the one deliberate exception to "never hold `sessions`
        // across a bridge/storage await"** (`cancel_session_turn` states the
        // rule): the hold spans the row insert, the mention resolve and the
        // ring release below, and it is kept because a respawn slipping between
        // the stale-check and the delivery is exactly the deaf-agent loss the
        // check exists to prevent (round 10 recorded the trade-off; the cost is
        // that other AppState callers wait a few DB round-trips per user send).
        let mut attempts = 0u32;
        // A controller's claim, bound to the runtime the last start THIS call
        // made put in the map, at its Pause then (#234): a Pause carried across
        // a relaunch leaves no runtime, and one whose runtimes ended leaves the
        // one the claim saw (#308). Never bound to a runtime another caller
        // started or to a newer Pause, and a further attempt goes on from it.
        let mut bound: Option<crate::signaling::ControlClaim> = None;
        let sessions = loop {
            let sessions = self.sessions.lock().await;
            let present_and_stale = match sessions.get(session_id) {
                Some(h) => h.is_stale(),
                // Absent → don't respawn here; error after the loop — unless
                // this release deleted a stored Pause (#199): a session paused
                // across a relaunch is dormant, and the user's Send or Resume
                // is what starts it.
                None => release.deleted_a_row(),
            };
            match Self::broadcast_deliver_step(present_and_stale, attempts) {
                // Healthy (deliver under this hold) or absent (→ ok_or err below).
                DeliverStep::Deliver => break sessions,
                DeliverStep::GiveUpBestEffort => {
                    tracing::warn!(
                        session_id,
                        attempts,
                        "session still stale after respawns; delivering best-effort"
                    );
                    break sessions;
                }
                DeliverStep::Respawn => {
                    drop(sessions); // release before ensure_session_started (it locks)
                    attempts += 1;
                    tracing::info!(
                        session_id,
                        attempt = attempts,
                        "session stale on broadcast; respawning before delivery"
                    );
                    // Started paused when this release lifts a stored Pause:
                    // nothing deals before the latch is lowered below.
                    let since = release.deleted_row().map(|pause| pause.paused_at.clone());
                    let started = self.ensure_session_started_inner(session_id, bound.as_ref().or(claim), true, since, None, SessionStart::Explicit).await?;
                    if let (Some(claim), Some(started)) = (claim, &started) {
                        bound = Some(bound.as_ref().unwrap_or(claim).with_started_target(started)?);
                    }
                    if let Some(checked) = checked.filter(|_| started.is_some()) {
                        checked.did(|did| did.started = true);
                    }
                    #[cfg(test)]
                    {
                        let probe = self.release_start_probe.lock().unwrap().clone();
                        if let (Some(probe), Some(started)) = (probe, &started) {
                            probe(Arc::clone(started.tracker())).await;
                        }
                    }
                }
            }
        };
        let handle = sessions
            .get(session_id)
            .ok_or_else(|| anyhow::anyhow!("no live session {session_id}"))?;
        match (&bound, claim) {
            // The start took seconds: the caller's grant is read again too.
            (Some(bound), _) => self.bridge.authorize_control_effect(bound).await?,
            (None, Some(claim)) => claim.check(&self.bridge)?,
            (None, None) => {}
        }
        // Before anything is lowered or posted: another halt than the one its
        // caller read refuses the resume. That one is cleared below, once the
        // row is stored, so a row that fails leaves it standing; when its wake
        // fell due under a carried Pause, that wake clears it.
        let due = checked.and_then(|c| c.halt).filter(|halt| {
            halt.halt_id.is_some() && halt_wake_due(halt) && release.deleted_row().is_some_and(|p| p.carried)
        });
        if let Some(checked) = checked {
            let standing = self.storage.session_halt_snapshot(session_id).await?;
            anyhow::ensure!(standing.as_ref() == checked.halt, HALT_CHANGED);
        }
        // Clear the awaiting flag BEFORE posting the user's reply so the
        // activity state leaves `AwaitingUser`.
        self.clear_awaiting(handle, session_id).await;
        // The ring's RELEASE is not here — it rides the notify below, AFTER the
        // row is posted. `clear_awaiting` only lowers a flag; the sequencer
        // halted on `HaltDeclared` and a user message is the only thing that
        // un-halts it, so releasing it here would hand out a turn over an empty
        // backlog and land the message a turn late.
        // A user message supersedes any in-flight cancel escalation: set this so
        // `interrupt_then_escalate` skips its SIGKILL (the message + its own
        // preempt-interrupt below already abort the stuck turn — a kill would
        // needlessly drop the fresh turn + warm cache). Set as EARLY as possible —
        // ahead of the awaits and the preempt interrupt — to close the window
        // where the ~2s escalation timer could fire first. Clear any lingering
        // Cancelling so the input/UI doesn't stick.
        handle
            .cancel_superseded
            .store(true, std::sync::atomic::Ordering::Release);
        handle.activity.set_cancelling(false);
        // A runtime a Pause ended (#216) is respawned below: its workspace is
        // reconciled like a killed turn's.
        if handle.activity.respawn_fenced() {
            self.pending_reconcile.lock().await.insert(session_id.to_string());
        }
        // A user message is the steer: release the pause latch so the dispatch
        // below runs the session normally (a Send while Paused = clarify/steer; the
        // Resume button routes here too, as a resume-notice broadcast).
        handle.activity.set_paused(false);
        // Its stored row is already gone (`broadcast_as_inner`); from here on
        // a late write of the Pause just released is dropped (#199).
        release.lower(&self.pause_records);
        if let Some(checked) = checked {
            checked.did(|did| did.pause_lifted = true);
        }
        let phase = handle.ipav.lock().await.current_phase;
        // Consume any queued post-cancel reconciliation directive for this
        // session (set by cancel_session_turn) — prepended wire-only so the
        // resumed agent reconciles partial state before acting on this message.
        let reconcile = self
            .pending_reconcile
            .lock()
            .await
            .remove(session_id)
            .then_some(RECONCILE_DIRECTIVE);
        // Human preemption (the always-typeable unblock's spine): the user's
        // message must take effect NOW, not queue behind a turn-in-flight (or an
        // idle agent-to-agent lap). Fire a warm control_request interrupt at
        // every agent BEFORE delivering. Verified harmless when idle
        // (control_response{success}, process survives, next message still
        // processed), and it aborts the in-flight turn when busy — so we don't
        // gate on the flaky activity `busy` signal. The pump's biased control
        // channel writes this ahead of the message on stdin, so each agent aborts
        // then reads the new message. No SIGKILL escalation (unlike cancel) — the
        // message IS the next work, and the process stays warm (no --resume).
        //
        // **A STAGED message takes none of this.** It is a queued message by the
        // user's own choice, released at a turn boundary — preempting it aborts
        // the turn it waited for. See [`UserSend`].
        //
        // **Nor does any send while the participants orient** (feedback #10):
        // the handle reads its own boot flag, so no caller can pass a stale one.
        //
        // **Nor a participant still orienting after a boot timeout** (D4; EYES,
        // plan item 5). The boot flag is down by then, so it no longer covers
        // them — and the abort would end their orientation early, which the
        // pump reported as a turn: the 2026-09-24 epoch-1 error in s-84c59f27.
        if handle.preempts(send) {
            for agent in handle.agents().filter(|a| !handle.is_orienting(a)) {
                let cut = turn_cut_by(handle, &agent.slug, TurnCut::NewerMessage);
                if agent.interrupt("user-preempt") {
                    self.note_cut(session_id, &agent.slug, cut);
                }
            }
        }
        // No recipient list: the row IS the delivery (rc3 D19). The ring hands
        // the turn to the front of the rotation and that participant drains the
        // row off its cursor; everyone else reads it when their turn comes.
        // A Pause that outlived a relaunch (#199): say once what was lost, and
        // name the participant whose turn it cut — before the message, so the
        // message stays the freshest row of the batch.
        let carried = release.deleted_row().filter(|p| p.carried).cloned();
        let cut_holder = match &carried {
            Some(pause) => self.say_pause_carried(session_id, pause).await,
            None => None,
        };
        // …and a temporary halt whose wake fell due while the Pause was carried
        // fires now, once (#199: "an overdue wake fires once, on Resume"): its
        // own claim of the slot and its own row, its declarer summoned with
        // this message's release — one ring command, so one deal each. A caller
        // that named the halt it may release has that one's wake or none.
        let halt_wake = match (&carried, checked, due) {
            (Some(_), None, _) => self.fire_overdue_halt_wake(session_id).await,
            (Some(_), Some(_), Some(halt)) => self.fire_halt_wake(session_id, halt).await,
            _ => None,
        };
        if let Some(checked) = checked.filter(|_| halt_wake.is_some()) {
            checked.did(|did| did.halt_released = true);
        }
        // The cut holder is dealt first unless the message names someone;
        // a fired wake's declarer is summoned after them.
        let summon_too = |mentions: &mut Vec<i64>| {
            if let (true, Some(holder)) = (mentions.is_empty(), cut_holder) {
                mentions.push(holder);
            }
            for id in halt_wake.iter().flat_map(|(_, woken)| woken) {
                if !mentions.contains(id) {
                    mentions.push(*id);
                }
            }
        };
        let restarts_rotation = authored != Authored::ByController;
        let id = match broadcast_user_message(&self.storage, session_id, text, phase, reconcile, authored).await {
            Ok(id) => id,
            Err(e) => {
                // What was released by then, a Pause or the halt of a fired
                // wake, is gone from the store: a ring that is not told would
                // rest with nothing left to say why.
                if checked.is_some() || halt_wake.is_some() {
                    let mut mentions = Vec::new();
                    summon_too(&mut mentions);
                    self.release_ring_if_free(session_id, mentions, restarts_rotation, checked).await;
                }
                // No other release follows, so nothing else would end the handoff.
                if let Some((token, _)) = halt_wake {
                    self.bridge.end_halt_handoff(session_id, token);
                }
                return Err(e);
            }
        };
        // **Who did the user name?** (rc3 D17.) Resolved HERE, on the one path
        // that writes an `origin = "user"` row — which is what makes "only the
        // user may mention" structural rather than a rule agents are asked to
        // follow. A participant that types `@advisor` writes text, and there is
        // no code anywhere that could act on it.
        let mut mentions = self.resolve_mentions(session_id, text).await;
        summon_too(&mut mentions);
        // Told AFTER the row exists, so the participant it wakes has something
        // to drain. Reversing these two hands out a turn over an empty backlog
        // and the message lands a turn late. Both halves of "the user responded"
        // ride this one call (rc3 D28).
        match checked {
            None => self.user_responded(session_id, mentions, true, restarts_rotation, None).await,
            Some(checked) => {
                // The checked halt and no other; a wake that fired has cleared
                // it. What cannot be cleared stands.
                if let Some(halt) = checked.halt {
                    match self.clear_checked_halt(session_id, halt).await {
                        Ok(cleared) => checked.did(|did| did.halt_released |= cleared),
                        Err(e) => tracing::warn!(session_id, ?e, "the halt a resume was to release could not be cleared"),
                    }
                }
                // Another one, declared while this resume was under way, keeps
                // the ring at rest: the row above tells the session of the
                // resume only.
                self.release_ring_if_free(session_id, mentions, restarts_rotation, Some(checked)).await;
            }
        }
        if let Some((token, _)) = halt_wake {
            self.bridge.end_halt_handoff(session_id, token);
        }
        // A user prompt re-arms the idle-unflagged watchdog's once-per-window
        // nudge (and its >0 count marks the session as having a task at all).
        if authored.is_users() {
            handle.activity.arm_idle_nudge();
        }
        handle
            .user_broadcasts
            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        // NOBODY is marked busy here. The ring hands the turn to the front of
        // the rotation and `hand_turn_to` marks THAT participant — the one
        // busy-true writer (rc3 D19b). This used to pre-mark every agent, which
        // read fine while the ring rotated (each pre-mark was laundered into a
        // real turn when its holder's deal came) and lied the moment the ring
        // stopped early: in s-ff729daa the second participant was never dealt a
        // turn before a halt, no turn end ever cleared its pre-mark, and the
        // input stayed locked under the HALT banner until the user force-paused
        // — three times in four minutes. The stale flag also read busy+silent to
        // the stall watchdog, which called a rightfully quiet participant
        // "stalled". A flag only the ring sets is a flag a stopped ring has
        // always cleared; `broadcast_marks_nobody_busy` pins this loop deleted.
        self.bridge
            .notify_message_persisted(Arc::from(session_id), id);
        Ok(())
    }

    /// **One Send, one event: the typed message plus every staged tray answer
    /// (rc3 D34).**
    ///
    /// The user's design, verbatim: *"remove the send button on tray items. On
    /// Halt, sending a message will also send all of the answers on all tray
    /// items."* Agreed for choices and not for approvals — an approval is
    /// synchronously blocked and answers on the spot in the gate; a choice is
    /// parkable, so its answer can travel with the message.
    ///
    /// What this replaces: each tray pick resolved on click, and the first one
    /// fired `user_responded` — so answering the first of three questions while
    /// halted released the ring and locked the box (D33) before the other two
    /// could be answered or a message added. Under this, picks stage in the UI
    /// and arrive here together; the answers are recorded FIRST and the typed
    /// message posts LAST, so it is the freshest row in the batch the released
    /// ring drains — the buried-user-message work (37 of 44 arrived buried)
    /// established that the last line frames the turn.
    ///
    /// Exactly one release fires, whichever branch runs: `broadcast` when there
    /// is text (it releases via its notify), else one `user_responded`. A pick
    /// that fails to resolve stays pending in the tray — visible, answerable
    /// again — rather than failing the whole Send.
    pub async fn send_user_response(
        &self,
        session_id: &str,
        text: &str,
        picks: Vec<StagedPick>,
        send: UserSend,
    ) -> Result<()> {
        let _admission = self.bridge.restart_barrier.admit()?;
        // Same paste gate as `broadcast`, checked BEFORE the picks resolve —
        // a Send refused halfway would consume the staged answers and drop the
        // message, leaving the user unsure what landed. Refuse whole instead:
        // picks stay staged, the message stays in the box, the error says why.
        if let Some(refusal) = Self::oversized_message_refusal(text.len()) {
            anyhow::bail!(refusal);
        }
        let mut answered = 0usize;
        for (choice_id, picked) in picks {
            // Straight to the bridge: record the answer, skip the wake. The
            // per-pick wake machinery (`resolve_choice`) is exactly what made
            // the first answer release the ring ahead of the rest.
            match self
                .bridge
                .resolve_choice_confirmable(&choice_id, picked, false)
                .await
            {
                Ok(crate::signaling::ResolveOutcome::StaleGateNeedsConfirm { .. }) => {
                    // Staged picks are never approvals — the gate owns those and
                    // answers them on the spot — so hitting the stale gate means
                    // the row changed shape under us. Leave it pending rather
                    // than approve anything by side effect.
                    tracing::warn!(
                        session_id,
                        choice_id = %choice_id,
                        "staged pick hit the stale gate; left pending"
                    );
                }
                Ok(_) => answered += 1,
                Err(e) => tracing::warn!(
                    ?e,
                    session_id,
                    choice_id = %choice_id,
                    "staged pick failed to resolve; left pending"
                ),
            }
        }
        if !text.trim().is_empty() {
            // The message is the release, and it posts after the answers — the
            // last row of the batch, framing the turn. `send` rides through:
            // this is the branch a staged delivery takes, and it is where the
            // preempt lived.
            return self.broadcast_as(session_id, text, send, Authored::ByUser).await;
        }
        if answered == 0 {
            return Err(anyhow::anyhow!(
                "nothing to send: empty message and no answers resolved"
            ));
        }
        // Under a controller's hold answers alone are recorded and release
        // nothing (`gate_release_suppressed`); on a paused session they stay
        // the steer that lifts the Pause.
        if self.bridge.session_is_held(session_id).await && !self.session_is_paused(session_id).await? {
            return Ok(());
        }
        // Answers alone. Mirror the slice of `broadcast` a release needs: the
        // engagement bump (the idle watchdog re-arms on user input) and the
        // pause latch down (a Send while paused is the steer). Nothing to drop
        // — the rows are persisted and the ring replays them off cursors.
        // The Pause's stored row goes before its latch, as in
        // `broadcast_as_inner` (#199).
        let mut release = self.pause_records.begin_release(&self.storage, session_id).await?;
        {
            let sessions = self.sessions.lock().await;
            if let Some(handle) = sessions.get(session_id) {
                handle.activity.arm_idle_nudge();
                handle
                    .user_broadcasts
                    .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                if handle.activity.respawn_fenced() {
                    self.pending_reconcile.lock().await.insert(session_id.to_string());
                }
                handle.activity.set_paused(false);
                release.lower(&self.pause_records);
            }
        }
        if release.finish().await {
            self.say_pause_not_stored(session_id).await;
        }
        self.user_responded(session_id, Vec::new(), true, true, None).await;
        Ok(())
    }

    async fn session_is_paused(&self, session_id: &str) -> Result<bool> {
        let live = self.sessions.lock().await.get(session_id).is_some_and(|h| h.activity.is_paused());
        Ok(live || self.storage.pause_of(session_id).await?.is_some())
    }

    /// Put a session's staged message back in the slot after a relaunch, and
    /// tell the fresh ring it is there.
    ///
    /// Both halves are needed and they are separate: the CONTENT lives in
    /// `staged_responses` (what `deliver_staged` sends) and the FLAG lives in
    /// the ring (what makes a boundary park and emit `StagedDeliveryDue`). A
    /// restart rebuilds neither, so before this the durable row would have sat
    /// there with nothing watching it.
    ///
    /// The stored text has no picks. On a same-process respawn keep the
    /// original slot and its picks. A live sender settles its own taken text.
    pub(super) async fn rehydrate_stage(&self, session_id: &str) {
        let mut stages = self.staged_responses.lock().await;
        if stages.taken.contains_key(session_id) {
            return;
        }
        if !stages.slots.contains_key(session_id) {
            match self.storage.staged_message(session_id).await {
                Ok(Some(text)) => {
                    stages.slots.insert(session_id.to_string(), StagedResponse::new(text, Vec::new()));
                }
                Ok(None) => return,
                Err(e) => {
                    tracing::warn!(?e, session_id, "reading the staged message failed");
                    return;
                }
            }
        }
        self.bridge.notify_ring_stage(session_id, true).await;
    }

    /// **Stage a user response** (the Stage toggle, 2026-08-15): hold the
    /// typed message + the staged tray picks for delivery at the ring's next
    /// turn boundary. Staging changes WHEN the user may compose, not when a
    /// message may land — delivery arrives as an ordinary user message
    /// between turns, and Pause stays the only interrupt. Re-staging
    /// replaces the previous stage (one slot, like the halt).
    ///
    /// `read`: what the slot held when the caller read it, for one that adds
    /// to it. A slot that changed since, by a delivery above all, is left as it
    /// is and the stage refused: what was delivered would be sent again.
    pub async fn stage_user_response(
        &self,
        session_id: &str,
        text: &str,
        picks: Vec<StagedPick>,
        read: Option<Option<StagedResponse>>,
    ) -> Result<()> {
        let _admission = self.bridge.restart_barrier.admit()?;
        if let Some(refusal) = Self::oversized_message_refusal(text.len()) {
            anyhow::bail!(refusal);
        }
        if text.trim().is_empty() && picks.is_empty() {
            anyhow::bail!("nothing to stage: empty message and no staged answers");
        }
        let mut stages = self.staged_responses.lock().await;
        still_as_read(&stages.slots, session_id, read.as_ref())?;
        let delivering = stages.taken.contains_key(session_id);
        stages.persist_edit(&self.storage, session_id, Some(text)).await?;
        let mut next = StagedResponse::new(text.to_string(), picks);
        let now = crate::storage::now_utc();
        let previous = stages.slots.get(session_id);
        for pick in &next.picks {
            let since = previous.filter(|s| s.picks.contains(pick)).and_then(|s| s.pick_since.get(&pick.0));
            next.pick_since.insert(pick.0.clone(), since.unwrap_or(&now).clone());
        }
        stages.slots.insert(session_id.to_string(), next);
        // The sender flags any successor after its own send. A second
        // delivery request now could overtake the first at an idle boundary.
        // Changing that successor must not replenish the sender's retries.
        if !delivering {
            if let Ok(mut a) = self.staged_attempts.lock() {
                a.remove(session_id);
            }
            self.bridge.notify_ring_stage(session_id, true).await;
        }
        drop(stages);
        self.bridge.schedule_user_wait(session_id, None);
        Ok(())
    }

    /// The user un-toggled Stage to edit: drop the content and lower the
    /// ring's flag. A boundary that already fired finds nothing to deliver
    /// and the ring simply yields — an open box over an idle ring, which is
    /// exactly what an editing user wants. `read` as in
    /// [`Self::stage_user_response`]: a caller that hands the words back must
    /// not do so for words just delivered.
    pub async fn unstage_user_response(&self, session_id: &str, read: Option<Option<StagedResponse>>) -> Result<()> {
        let mut stages = self.staged_responses.lock().await;
        still_as_read(&stages.slots, session_id, read.as_ref())?;
        let delivering = stages.taken.contains_key(session_id);
        stages.persist_edit(&self.storage, session_id, None).await?;
        stages.slots.remove(session_id);
        self.bridge.forget_user_stage(session_id);
        if !delivering {
            if let Ok(mut a) = self.staged_attempts.lock() {
                a.remove(session_id);
            }
            self.bridge.notify_ring_stage(session_id, false).await;
        }
        Ok(())
    }

    /// The staged content, if any — the frontend rehydrates its toggle from
    /// this after a reload.
    pub async fn staged_response(
        &self,
        session_id: &str,
    ) -> Option<StagedResponse> {
        self.staged_responses.lock().await.slots.get(session_id).cloned()
    }

    pub(crate) async fn has_staged_input(&self, session: &str) -> bool {
        let stages = self.staged_responses.lock().await;
        stages.slots.contains_key(session) || stages.taken.contains_key(session)
    }

    pub(crate) async fn staged_has_text(&self, session: &str) -> Option<bool> {
        self.staged_responses.lock().await.slots.get(session).map(|s| !s.text.trim().is_empty())
    }

    pub(crate) async fn answer_staged_since(&self, session: &str, choice: Option<&str>) -> Option<String> {
        let stages = self.staged_responses.lock().await;
        let times = &stages.slots.get(session)?.pick_since;
        match choice {
            Some(id) => times.get(id),
            None => times.values().min(),
        }.cloned()
    }

    /// The ring reached a boundary with a stage pending
    /// (`SignalingEvent::StagedDeliveryDue`, routed here by main.rs): take
    /// the content and deliver it through [`send_user_response`] — the ONE
    /// send path, so a staged send and a typed send are the same event
    /// (answers first, message last, one release; rc3 D34/D28). On failure
    /// the content is restored and the ring re-flagged, so the user's
    /// message survives to the next boundary instead of vanishing.
    pub async fn deliver_staged(&self, session_id: &str) {
        let Ok(_admission) = self.bridge.restart_barrier.admit() else {return;};
        let staged = {
            let mut stages = self.staged_responses.lock().await;
            if stages.taken.contains_key(session_id) {
                return;
            }
            let Some(staged) = stages.slots.remove(session_id) else { return };
            stages.taken.insert(session_id.to_string(), staged.clone());
            // Moving from slot to taken leaves the pending text unchanged.
            if let Err(e) = self.storage.set_staged_message(session_id, Some(&staged.text)).await {
                tracing::warn!(?e, session_id, "refreshing the staged message failed");
            }
            staged
        };
        let result = self
            .send_user_response(session_id, &staged.text, staged.picks.clone(), UserSend::Staged)
            .await;
        // A successful message can still leave a pick pending. Only a
        // recorded answer consumes the window's pick, including on retry.
        let mut choice_ids = Vec::new();
        if result.is_ok() {
            for (choice, _) in &staged.picks {
                if matches!(self.storage.get_tray_entry(choice).await, Ok(Some(row))
                    if row.session_id == session_id && row.status == "answered")
                {
                    choice_ids.push(choice.clone());
                }
            }
        }
        let mut stages = self.staged_responses.lock().await;
        if !stages.taken.get(session_id).is_some_and(|a| a.id == staged.id) {
            return; // Closed, or already a different lifetime of the session.
        }
        stages.taken.remove(session_id);
        match result {
            Ok(()) => {
                // The window could still pick the same card during the send.
                // Retire it here too, before persisting or rearming the slot.
                if let Some(next) = stages.slots.get_mut(session_id) {
                    let before = next.picks.len();
                    next.picks.retain(|(choice, _)| !choice_ids.contains(choice));
                    next.pick_since.retain(|choice, _| !choice_ids.contains(choice));
                    if next.picks.is_empty() && next.text.trim().is_empty() {
                        stages.slots.remove(session_id);
                    } else if next.picks.len() != before {
                        // A write based on the old id could put the pick back.
                        next.id = Some(uuid::Uuid::new_v4().to_string());
                    }
                }
                let next = stages.slots.get(session_id).map(|b| b.text.as_str());
                if let Err(e) = self.storage.set_staged_message(session_id, next).await {
                    tracing::warn!(?e, session_id, "a restart could replay the delivered message");
                }
                if let Ok(mut a) = self.staged_attempts.lock() {
                    a.remove(session_id);
                }
                if let Some(id) = staged.id {
                    self.bridge.notify_stage_delivered(session_id, id, choice_ids);
                }
                self.bridge.notify_ring_stage(session_id, next.is_some()).await;
            }
            Err(e) => {
                let restored = match stages.slots.remove(session_id) {
                    None => staged,
                    Some(newer) => staged.followed_by(newer),
                };
                if let Err(error) = self.storage.set_staged_message(session_id, Some(&restored.text)).await {
                    tracing::warn!(?error, session_id, "refreshing the restored stage failed");
                }
                stages.slots.insert(session_id.to_string(), restored);
                self.bridge.notify_stage_merged(session_id);
                let attempts = match self.staged_attempts.lock() {
                    Ok(mut a) => {
                        let n = a.entry(session_id.to_string()).or_insert(0);
                        *n = n.saturating_add(1);
                        *n
                    }
                    Err(_) => 1,
                };
                if attempts < STAGED_DELIVERY_MAX_ATTEMPTS {
                    tracing::warn!(
                        ?e,
                        session_id,
                        attempts,
                        "staged delivery failed; restoring the stage for the next boundary"
                    );
                    self.bridge.notify_ring_stage(session_id, true).await;
                } else {
                    // …but not forever: an idle ring re-fires the boundary at
                    // once, so a persistent failure would spin. Stop re-arming,
                    // say so in the channel; an unstage or a resend re-arms.
                    tracing::warn!(
                        ?e,
                        session_id,
                        attempts,
                        "staged delivery failed repeatedly; the stage stays but the ring is \
                         no longer re-armed for it"
                    );
                    drop(stages);
                    crate::core::post_system_notice(
                        &self.storage,
                        Some(&self.bridge),
                        session_id,
                        MessageKind::SystemNotice,
                        format!(
                            "⚠ [System: your staged message could not be delivered \
                             ({attempts} tries; last error: {e}). It is still staged — \
                             unstage and send it again to retry.]"
                        ),
                        None,
                    )
                    .await;
                }
            }
        }
    }

    /// Set IPAV phase + post a host "phase advanced to X" row so every
    /// participant sees the transition naturally. Also clears any awaiting-user
    /// halt — an agent that fired `request_phase_advance` has effectively been
    /// answered by the chip click, so the session should resume.
    pub async fn advance_phase(
        &self,
        session_id: &str,
        target: IpavPhase,
        source: PhaseAdvanceSource,
    ) -> Result<()> {
        let sessions = self.sessions.lock().await;
        let handle = sessions
            .get(session_id)
            .ok_or_else(|| anyhow::anyhow!("no live session {session_id}"))?;
        // A2 (adherence): remember the phase we're leaving, to detect Plan→Apply.
        let prev_phase = handle.ipav.lock().await.current_phase;

        self.clear_awaiting(handle, session_id).await;
        // **Whether this releases the ring depends on WHO advanced**, and that
        // is the whole reason `source` exists.
        //
        // An AGENT self-advance must not release: the participant is mid-turn —
        // it just called `advance_phase` — so waking the ring would hand out a
        // turn over an empty backlog (rc3 D28).
        //
        // A USER advance is the opposite case by construction. The session is
        // halted precisely because nobody is mid-turn, and the user picking a
        // phase IS the response that resumes it. Reusing the agent's `false`
        // here cleared the halt row, cleared the awaiting badge, advanced the
        // phase, persisted the notice — and dealt no turn, leaving a session
        // that looks answered and does nothing until the idle watchdog's grace
        // elapses. Found in review before it shipped; the premise in the
        // paragraph above is stated as a fact about the CALLER, and this path
        // is a caller it was never true for.
        self.user_responded(session_id, Vec::new(), source.releases_ring(), true, None)
            .await;

        // The in-memory move AND the epoch bump, together. Both callers of this
        // function reach it — main.rs's agent path and the user's phase picker —
        // and they are the only two, so one seam here is complete rather than
        // one-of-N. That matters: "reset on the right set of events" is the
        // predicate shape 0062's own text says this repo has shipped wrong five
        // times, and here the set is provably one. See commit_phase_transition
        // for the ordering and the visibility argument.
        commit_phase_transition(&self.storage, session_id, &handle.ipav, target).await;

        // No envelope: the canonical phase instruction shares the speaker's
        // line. Keep its complete text in chat as well as on the wire.
        //
        // Host-authored (`origin = "system"`), so participants read it as
        // `[system] [PHASE: X] …`. It went through the user-row writer until
        // round 7 and every participant read the transition as the USER's words
        // — the notice text is bot-hq's, and the transition may be an agent
        // vote's doing (D37); the user typed none of it.
        //
        // The `&'static str` goes in directly; it used to be pre-`to_string`d
        // because the wire moved the owned copy, and that consumer is gone.
        // A failed insert is not fatal here: the phase HAS moved (committed
        // above) and the participants learn it from the envelope of the next
        // row they read.
        crate::core::post_system_notice(
            &self.storage,
            Some(&self.bridge),
            session_id,
            MessageKind::PhaseChange,
            target.transition_notice(),
            None,
        )
        .await;
        // Posted as a row the executor reads at its next dealt turn.
        //
        // The reviewer is not WOKEN for it (issues.md #8). Waking the reviewer
        // on a phase transition bought nothing and cost a turn: it had no new
        // content to review, so the turn was a "holding for the executor's
        // plan" acknowledgment — and each one burned a slot of the router-era
        // `VOLLEY_HARD_CAP` budget that #24 showed was being exhausted before
        // substantive reviews could get through. Measured in this very session:
        // filler turns landing 7-45 s after each phase change, 40-116 chars
        // apiece.
        //
        // It loses no information: the phase-change row sits on the channel and
        // it reads it off its own cursor at its next dealt turn, alongside the
        // next message that actually has something in it. Provider-limit peer
        // notices are a different path (a host row plus a halt) and stay.
        // **No direct write.** The row is persisted, so every participant reads
        // it off its own cursor when the ring next deals it a turn — which is
        // also when it can act on it. Writing into a stdin here did something
        // else: the participant is mid-turn (it just called `advance_phase`), so
        // the message opened a generation the ring had not dealt, whose
        // completion carries a stale epoch and is discarded. The row was then
        // delivered a second time by the ring, off the cursor. `user_responded`
        // above deliberately passes `release_ring = false` — no wake is wanted
        // here (rc3 D28) — and this now matches that intent instead of
        // contradicting it.

        // A2 (adherence): the peer-ack the prompts don't mechanically enforce.
        // On the Plan→Apply boundary in a session with a peer, remind the executor
        // (HANDS) to confirm its reviewer's plan review before mutating.
        // Executor-only; no-op solo; gated by the adherence_nudges setting.
        if Self::should_peer_ack_nudge(prev_phase, target, handle.agent_count() > 1)
            && self.storage.adherence_nudges_enabled().await
        {
            // Still gated on the executor EXISTING — the reminder is addressed
            // to it and a session without one has nobody to remind — but the row
            // now reaches it through the ring, so no handle is needed here.
            if handle.hands().is_some() {
                // Its own `system` row (0044: host injections, NULL participant).
                // It cannot ride the phase-change row above — that one is the
                // user-visible "advanced to Apply" notice and this is a separate
                // instruction to one agent, so two messages means two rows.
                // Same as the phase row above: persisted, read off the cursor
                // at the executor's next dealt turn — which is when it can act
                // on the reminder — rather than written into a stdin mid-turn,
                // where it opened a generation outside the ring and arrived
                // twice. A missed nudge is a softer failure than a failed phase
                // advance: the helper warns, the transition stands.
                crate::core::post_system_notice(
                    &self.storage,
                    Some(&self.bridge),
                    session_id,
                    MessageKind::SystemNotice,
                    Self::APPLY_ENTRY_NUDGE,
                    None,
                )
                .await;
            }
        }
        Ok(())
    }

    /// The Plan→Apply nudge to HANDS.
    ///
    /// It must NOT tell the agent to `mark_awaiting_user` while it waits on its
    /// peer — that call is hard-REFUSED for a peer-shaped reason
    /// (`jsonrpc.rs::peer_shaped_reason`, shipped `3282708` to end a 100-minute
    /// mutual-deferral deadlock), so the old wording ordered something the tool
    /// rejects, and the rejection text then told the agent to do the opposite.
    /// Observed live three times in one session before it was reconciled.
    ///
    /// Waiting on a peer is not waiting on the user: what you post is a row the
    /// ring hands your peer on their next turn, so SAYING SO in the channel is
    /// the wake mechanism (the text used to promise router-style forwarding,
    /// deleted 2026-08-13). Pinned by
    /// `apply_nudge_never_tells_hands_to_park_on_the_user`.
    const APPLY_ENTRY_NUDGE: &'static str =
        "🔔 Entering Apply. Before you mutate: confirm your reviewer reviewed the plan — \
         pull session_doc_search(phase=\"plan\") and check their pushback landed. If it \
         hasn't, say so in the channel (your peers read it on their next turn — the \
         ring, not you, wakes them) and do non-mutating prep meanwhile. Don't park on \
         the USER for a peer wait.";

    /// A2 (adherence): whether a Plan→Apply boundary warrants the peer-ack
    /// nudge to the participant crossing it. Pure for testing; the caller
    /// additionally AND-gates the `adherence_nudges` setting.
    ///
    /// `has_peer` is *any* roster above one — the call site passes
    /// `handle.agent_count() > 1`, not a test for a particular participant. It
    /// was named `has_rain` and documented as "a duo session … the nudge to
    /// Brian" until round-4 F6; both described a session shape this gate never
    /// checked.
    fn should_peer_ack_nudge(prev: IpavPhase, target: IpavPhase, has_peer: bool) -> bool {
        has_peer && prev == IpavPhase::Plan && target == IpavPhase::Apply
    }

    /// Decide a cancel escalation's outcome after the interrupt window. Pure for
    /// testing; precedence is honored > superseded > sigkill (a user message that
    /// arrives can't resurrect a turn that already went idle, so `both_idle` wins).
    ///
    /// `idled_since_cancel` is what makes the superseded branch safe. A user
    /// message alone is NOT evidence the stuck turn aborted — it only proves the
    /// USER did something. If the agent never honored the interrupt, skipping
    /// the SIGKILL on that basis leaves it running after Stop.
    ///
    /// So the skip requires proof the turn actually stopped: the agents reached
    /// idle at some point since the cancel. That still protects the case the
    /// skip exists for — interrupt honored, then the user's message started a
    /// fresh turn that is busy again by the deadline — while an agent that never
    /// reached idle gets force-killed as the user asked.
    ///
    /// This is a SAFETY NET against any agent that doesn't honor a
    /// `control_request` in time (a future tool that blocks on stdin, a dropped
    /// interrupt), NOT a fix for a confirmed claude-code behavior. An earlier version of this comment asserted that claude-code
    /// cannot see interrupts while blocked on a synchronous Bash call; a live
    /// test on 2026-07-29 disproved that — it aborted a running `cargo build`
    /// ~2s after Stop and the process survived (PID unchanged), i.e.
    /// `InterruptHonored`. Which path actually causes a Stop not to hold is
    /// still unknown; `cancel_events` exists to answer that from data next time.
    fn escalation_outcome(
        both_idle: bool,
        cancel_superseded: bool,
        idled_since_cancel: bool,
    ) -> EscalationOutcome {
        if both_idle {
            EscalationOutcome::InterruptHonored
        } else if cancel_superseded && idled_since_cancel {
            EscalationOutcome::SupersededByUser
        } else {
            EscalationOutcome::Sigkill
        }
    }

    /// Decide one step of `broadcast`'s auto-heal loop. Pure for testing. A
    /// healthy OR absent handle delivers (absent then errors at the `get`); a
    /// present-but-stale handle respawns until the cap, then delivers best-effort.
    fn broadcast_deliver_step(present_and_stale: bool, attempts: u32) -> DeliverStep {
        if !present_and_stale {
            DeliverStep::Deliver
        } else if attempts >= BROADCAST_MAX_RESPAWNS {
            DeliverStep::GiveUpBestEffort
        } else {
            DeliverStep::Respawn
        }
    }

    /// **Does an AGENT-declared halt suppress a gate answer's release?**
    /// (12951cc3, the user's pick, 2026-08-24 — "halt wins".) True only when a
    /// halt is standing, its declarer is a participant rather than the host
    /// (`"system"` writes the mechanical stops: consensus, all-pass, round
    /// cap, spin), and the answered row is a GATE — answering a QUESTION is a
    /// user response and releases as ever. When it holds, the parked command
    /// still ran and its output row persisted; the ring stays down and the
    /// slot stands until the user's own message, which is what the banner
    /// promises. An unreadable row counts as a gate (fail toward keeping the
    /// halt: a halt wrongly kept is one message from cleared; one wrongly
    /// released is the s-b1d2591b lying banner).
    ///
    /// Under a CONTROLLER's hold every answer is suppressed, a question's too:
    /// the hold is the controller's to release, and the user's message. The
    /// controller hears of the answer as `decision_resolved`.
    fn gate_release_suppressed(halt_declared_by: Option<&str>, is_gate_row: bool) -> bool {
        halt_declared_by.is_some_and(|by| (is_gate_row && by != "system") || crate::storage::held_by(by).is_some())
    }

    /// Question/request answers notify the ring without interrupting a turn.
    /// The ring owns busy/deferral decisions; Pause must suppress the notice
    /// here because a UserMessage received while paused is a steering release.
    fn tray_wake(holds_wakes: bool, recorded: bool) -> TrayWake {
        TrayWake {
            clear_awaiting: true,
            release: !holds_wakes && recorded,
        }
    }

    pub async fn resolve_choice(
        &self, choice_id: &str, picked: String, confirm_stale: bool,
    ) -> Result<crate::signaling::ResolveOutcome> {
        let outcome = self.bridge.resolve_choice_confirmable(choice_id, picked, confirm_stale).await?;
        self.finish_choice_resolution(choice_id, outcome).await
    }

    pub(crate) async fn resolve_controlled_choice(
        &self, choice_id: &str, picked: String, confirm_stale: bool,
        claim: &crate::signaling::ControlClaim,
    ) -> Result<crate::signaling::ResolveOutcome> {
        let outcome = self.bridge.resolve_choice_attributed(choice_id, picked, confirm_stale, Some(claim)).await?;
        self.finish_choice_resolution(choice_id, outcome).await
    }

    async fn finish_choice_resolution(&self, choice_id: &str, outcome: crate::signaling::ResolveOutcome) -> Result<crate::signaling::ResolveOutcome> {
        use crate::signaling::ResolveOutcome;
        // A resolved tray answer is user engagement — the same contract as a
        // typed message for the idle-unflagged watchdog: it marks the session
        // as having a task and re-arms the once-per-window nudge. The d61d277
        // live smoke found tray-only input left the watchdog disarmed (only
        // `broadcast` bumped the counter). StaleGateNeedsConfirm is excluded:
        // nothing was flipped or delivered.
        // Was the resolved row a GATE? Read once here, for the suppression
        // predicate below. Fail-CLOSED to "gate" (round 13): an unreadable row
        // must not release a standing agent halt.
        let mut resolved_a_gate = true;
        // Who asked (feedback #133): the release carries the asker, so a halt
        // it declared before reading this answer can yield to it at replay.
        // Unreadable → unknown, which holds the release under such a halt.
        let mut asker: Option<String> = None;
        if matches!(
            outcome,
            ResolveOutcome::Delivered | ResolveOutcome::DeliveredOutOfBand { .. }
        ) {
            let row = self.storage.get_tray_entry(choice_id).await;
            resolved_a_gate = row
                .as_ref()
                .ok()
                .and_then(|r| r.as_ref())
                .map(|r| crate::storage::is_gate_row(&r.kind, r.options_json.as_deref()))
                .unwrap_or(true);
            asker = row.as_ref().ok().and_then(|r| r.as_ref()).map(|r| r.agent.clone());
            if let Ok(Some(entry)) = row {
                let sessions = self.sessions.lock().await;
                if let Some(handle) = sessions.get(&entry.session_id) {
                    handle.activity.arm_idle_nudge();
                    handle
                        .user_broadcasts
                        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                }
            }
        }
        // The OOB message already exists. Gates whose notification was queued
        // are wholly the bridge/ring's transition; questions and requests still
        // need a non-preempting notice so the ring can release or defer them.
        // Do not reinsert the answer or infer ring ownership from a UI snapshot.
        //
        // `receipt: None` means the answer was never recorded (no storage wired,
        // or the insert failed). Which of the four steps below that suppresses —
        // and which it must NOT — is [`AppState::tray_wake`]'s decision, kept
        // pure so every combination is a value a test can compare rather than a
        // shape a test has to guess at.
        if let ResolveOutcome::DeliveredOutOfBand {
            session_id, receipt, gate_notified, ..
        } = &outcome
        {
            if *gate_notified {
                // The bridge finished cleanup and queued the sole gate wake.
                // Even an idle snapshot here can race that already-queued
                // deal; a second UserMessage would erase its later Done vote.
                return Ok(outcome);
            }
            let sessions = self.sessions.lock().await;
            if let Some(handle) = sessions.get(session_id) {
                // The user's pick on 12951cc3 (2026-08-24, "halt wins"): a gate
                // answered under a standing AGENT halt runs its command and
                // persists the output row, but wakes nothing — no awaiting
                // clear, no release, slot intact. The bridge already skipped
                // its own awaiting-clear for this case; skipping here keeps
                // the two halves agreeing. Mechanical (host) stops release and
                // clear exactly as before.
                // The read fails TOWARD the standing halt (review note on the
                // 12951cc3 batch): `.ok()` would turn a DB hiccup into "no
                // halt" and release — silently restoring the behaviour the
                // user voted out. An unreadable slot on a GATE answer is
                // treated as an agent's halt standing; a question answer is a
                // user response and never suppresses, readable or not.
                let halt = match self.storage.session_halt(session_id).await {
                    Ok(h) => h,
                    Err(e) => {
                        tracing::warn!(?e, session_id, "halt read failed at gate resolve");
                        if resolved_a_gate {
                            return Ok(outcome);
                        }
                        None
                    }
                };
                if Self::gate_release_suppressed(
                    halt.as_ref().map(|(by, _, _)| by.as_str()),
                    resolved_a_gate,
                ) {
                    return Ok(outcome);
                }
                let step = Self::tray_wake(
                    handle.activity.holds_wakes(),
                    receipt.is_some(),
                );
                if step.clear_awaiting {
                    self.clear_awaiting(handle, session_id).await;
                }
                // `receipt.is_some()` is already folded into `step` by
                // `tray_wake`; the value itself is not needed here any more —
                // the stash that consumed it is gone.
                if receipt.is_some() {
                    // The PAUSED case needs nothing here. It used to stash the
                    // receipt for the next broadcast to deliver — and the
                    // broadcast then dropped what it collected, because the rows
                    // are in the channel already and every participant reads
                    // them off its own cursor (rc3 D19). A map written on one
                    // path and discarded on the other is not a queue; it is a
                    // leak with a comment.
                    // No interrupt (D34). A live holder retains this notice
                    // until its completion; an idle ring deals it now. Using
                    // any_busy here again would lose answers during wind-down
                    // or duplicate a wake against a stale activity reading.
                    if step.release {
                        // Release implies clear (2026-08-24): the row's KIND no
                        // longer decides the halt slot — a released ring with a
                        // standing slot was the `s-b1d2591b` lying banner. The
                        // suppression fork (an AGENT-declared halt keeps a gate
                        // answer from releasing at all) LANDED as the user's
                        // pick on tray `12951cc3` (answered 2026-08-24, "halt
                        // wins") — `gate_release_suppressed` above implements
                        // it, so a release reaching this line is already past
                        // that filter.
                        //
                        // `restarts_rotation = false` — THE starvation fix
                        // (2026-08-27): a tray or gate answer releases the ring
                        // but does not reset the rotation, so the ring steps
                        // onward from the anchor and the participant after the
                        // asker is served. When the executor parks a gate every
                        // turn, that participant is the reviewer — before this
                        // flag, every approval re-dealt the executor and the
                        // reviewer starved (137 events / 38 sessions / worst
                        // gap 478 min; see SequencerCommand::UserMessage).
                        self.user_responded(session_id, Vec::new(), true, false, asker.clone())
                            .await;
                    }
                }
            }
            // else: session closed in the gap between resolve and wake — the OOB
            // message persists in storage, so a future reopen still sees it.
        }
        Ok(outcome)
    }

    /// **A declared halt stops the DECLARER's own generation (rc3 D35,
    /// `s-86a81478`).** `mark_awaiting_user` ends the agent's turn ring-side,
    /// but the subprocess keeps generating after the tool ack — calling more
    /// tools for minutes under a ⏸ HALT banner, which is exactly the "HALT
    /// doesn't halt the agents" the user reported twice. Interrupting it here
    /// is not the user cutting anyone off: the agent DECLARED it is waiting,
    /// and this makes its own declaration true. Pause remains the only USER
    /// interrupt; peers are untouched (the ring latch already stops the next
    /// deal, and a non-declarer holding a live turn keeps it).
    ///
    /// **When it fires (round 8, A1b):** on `SignalingEvent::HaltAcked`, which
    /// the declarer's own PUMP emits when the ID-matched, non-error `ToolResult`
    /// of its `halt` / `mark_awaiting_user` call arrives in its stream — not on
    /// the `AwaitingUser` state change. Fired from the state change (rc3 D35's
    /// first cut) the interrupt reached the subprocess off the serial event
    /// worker while the tool's JSON-RPC ack was still being written, usually
    /// won, and the declarer's transcript showed its own `halt` answered with
    /// claude-code's cancellation text ("The user doesn't want to proceed with
    /// this tool use…"). By the time the result is in the stream there is
    /// nothing left to race; a halt whose result is an error took no effect
    /// and does not interrupt. `main.rs` pins the routing.
    ///
    /// `own`: the participant declared the halt itself. Its next page then says
    /// that this ended its turn, when it was still in one. A halt that bot-hq
    /// declares under its name (a provider limit, errored turns, a repeat)
    /// follows a dealt turn that has ended, though the busy mark can outlast
    /// that turn by a moment. What such a halt can still cut is a turn the
    /// runtime started by itself since: that one the page explains.
    pub async fn halt_declared(&self, session_id: &str, agent_slug: &str,
        incarnation: Option<Arc<crate::agents::incarnation::Incarnation>>, own: bool, temporary: bool) {
        let _lease = match incarnation.as_ref() {
            Some(i) => match i.enter().await { Some(lease) => Some(lease), None => return },
            None => None,
        };
        let sessions = self.sessions.lock().await;
        if let Some(handle) = sessions.get(session_id) {
            for agent in handle.agents() {
                if agent.slug == agent_slug && incarnation.as_ref()
                    .is_none_or(|i| agent.handle.incarnation().id() == i.id()) {
                    // A TEMPORARY halt names itself (feedback #139): the
                    // turn ends either way, but a Codex driver keeps the
                    // commands the declarer left running — the external job
                    // its halt waits on — for this reason only.
                    let reason = if temporary { crate::agents::protocol::TEMPORARY_HALT_INTERRUPT } else { "halt-self-declared" };
                    let cut = if own {
                        turn_cut_by(handle, agent_slug, TurnCut::OwnHalt)
                    } else {
                        handle.activity.stray_in_flight(agent_slug).map(|_| TurnCut::HostHalt)
                    };
                    if agent.interrupt(reason) {
                        self.note_cut(session_id, agent_slug, cut);
                    }
                }
            }
        }
    }

    /// **A turn nobody dealt, while another participant holds the ring, is
    /// stopped** (D3 — the user's pick `0e95f4be`, 2026-09-26). claude-code
    /// starts a turn by itself when a background task it ran finishes, and the
    /// pump asks for this when that turn arrives with someone else busy. Left
    /// running, it works beside the holder — two participants on turns at once
    /// (s-b175d9c0, 2026-09-25 07:19–07:20Z).
    ///
    /// Guards (EYES, plan items 1–2, plus live replacement):
    /// - a process-origin request must still name the installed incarnation;
    /// - an atomic operation is waited out first — a stray `git commit` or
    ///   push finishes, as a Pause defers — and one that outlasts the cap is
    ///   NOT interrupted at all (EYES a4821aeb);
    /// - at send time this participant's own epoch cell must still read
    ///   `epoch`: claude-code folds a dealt turn into a running one, so an
    ///   abort landing after a deal would eat that turn;
    /// - and someone else must still hold the ring.
    ///
    /// Stamped with `epoch`, so the stray's completion reads as bot-hq's own
    /// interrupt, never as an error. What claude-code handed the agent stays in
    /// its transcript; the agent acts on it at its next dealt turn. The window
    /// between the cell check and the interrupt landing is milliseconds; a deal
    /// inside it is reported as an errored turn, which says so and moves on.
    pub async fn stray_turn(&self, session_id: &str, agent_slug: &str, epoch: u64,
        incarnation: Option<Arc<crate::agents::incarnation::Incarnation>>) {
        let _lease = match incarnation.as_ref() {
            Some(i) => match i.enter().await { Some(lease) => Some(lease), None => return },
            None => None,
        };
        let atomic = {
            let sessions = self.sessions.lock().await;
            let Some(handle) = sessions.get(session_id) else {
                return;
            };
            if incarnation.as_ref().is_some_and(|i|
                !handle.agents().any(|agent| agent.slug == agent_slug && agent.handle.incarnation().id() == i.id())) {
                return;
            }
            Arc::clone(&handle.in_atomic_tool)
        };
        if atomic.pending() {
            let (waited_ms, capped) = await_atomic_op_or_cap(&atomic, ATOMIC_OP_DEFERRAL_CAP).await;
            // **A cap is a reason NOT to stop it** (EYES a4821aeb). Pause may
            // cut an atomic operation after its cap because the user asked it
            // to stop; this stop is automatic, and aborting a push waiting on
            // its gate or a long migration can leave a half-applied change or
            // a stale `index.lock`. Two turns overlapping is the lesser harm.
            if capped {
                tracing::warn!(
                    session_id,
                    agent = agent_slug,
                    waited_ms,
                    "stray turn: the interruption guard outlasted the cap"
                );
                return;
            }
            tracing::info!(
                session_id,
                agent = agent_slug,
                waited_ms,
                "stray turn: the interruption guard cleared"
            );
        }
        let holder = {
            let sessions = self.sessions.lock().await;
            let Some(handle) = sessions.get(session_id) else {
                return;
            };
            let Some(agent) = handle.agents().find(|a| a.slug == agent_slug) else {
                return;
            };
            if incarnation.as_ref().is_some_and(|i| agent.handle.incarnation().id() != i.id()) {
                return;
            }
            let cell_now = agent.turn_epoch.as_ref().map(|c| c.load(Ordering::Acquire));
            if cell_now != Some(epoch) {
                tracing::debug!(
                    session_id,
                    agent = agent_slug,
                    epoch,
                    ?cell_now,
                    "stray turn: the ring has dealt this participant since; not stopping it"
                );
                return;
            }
            let Some(holder) = handle.activity.busy_other_than(agent_slug) else {
                tracing::debug!(
                    session_id,
                    agent = agent_slug,
                    "stray turn: nobody else holds the ring now; not stopping it"
                );
                return;
            };
            if agent.handle.interrupt_at("stray-turn", epoch) {
                self.note_cut(session_id, agent_slug, Some(TurnCut::Stray));
            }
            holder
        };
        tracing::info!(
            session_id,
            agent = agent_slug,
            %holder,
            epoch,
            "stray turn stopped while another participant held the ring"
        );
        crate::core::post_system_notice(
            &self.storage,
            Some(&*self.bridge),
            session_id,
            MessageKind::SystemNotice,
            format!(
                "⚠ [System: {agent_slug} started a turn on its own while {holder} held the turn \
                 — it was stopped, and picks this up at its next turn.]"
            ),
            None,
        )
        .await;
    }

    /// **A turn a participant's runtime started by itself while the session
    /// is PAUSED** (#216 A2). Unlike D3's [`stray_turn`](Self::stray_turn) it
    /// is stopped whoever holds the ring and whatever background work runs —
    /// the user stopped the session — and it is CONFIRMED stopped:
    ///
    /// - an atomic operation is waited out up to `ATOMIC_OP_DEFERRAL_CAP`,
    ///   then the turn is interrupted anyway, as the Pause itself does;
    /// - just before the interrupt, under the sessions lock, the session must
    ///   still be paused, the incarnation the same, and THAT stray (the
    ///   pump's number) still in flight — a Resume, a respawn or a successor
    ///   stray between leaves it alone;
    /// - an interrupt that cannot be queued, or that the same stray has not
    ///   honoured within `INTERRUPT_ESCALATION`, ends the participant's
    ///   runtime, and the stale session is fenced against any respawn but
    ///   Resume's.
    ///
    /// The "stopped" notice is the pump's, at that stray's own completion.
    pub async fn paused_stray_turn(&self, session_id: &str, agent_slug: &str, epoch: u64, stray: u64,
        incarnation: Arc<crate::agents::incarnation::Incarnation>) {
        let Some(_lease) = incarnation.enter().await else { return };
        let (atomic, activity) = {
            let sessions = self.sessions.lock().await;
            let Some(handle) = sessions.get(session_id) else { return };
            if !handle.agents().any(|a| a.slug == agent_slug && a.handle.incarnation().id() == incarnation.id()) {
                return;
            }
            (Arc::clone(&handle.in_atomic_tool), Arc::clone(&handle.activity))
        };
        if atomic.pending() {
            let (waited_ms, capped) = await_atomic_op_or_cap(&atomic, ATOMIC_OP_DEFERRAL_CAP).await;
            tracing::info!(session_id, agent = agent_slug, waited_ms, capped, "paused stray turn: waited on the interruption guard");
        }
        // Stop it, or end it: `None` = nothing to do any more.
        let stop = |sessions: &mut HashMap<String, SessionHandle>, interrupt: bool| -> Option<bool> {
            let handle = sessions.get_mut(session_id)?;
            if !handle.activity.is_paused() || handle.activity.stray_in_flight(agent_slug) != Some(stray) {
                return None;
            }
            let agent = handle.agents_mut().find(|a| a.slug == agent_slug && a.handle.incarnation().id() == incarnation.id())?;
            if interrupt && agent.handle.interrupt_at("paused-stray-turn", epoch) {
                return Some(true);
            }
            agent.handle.stop_control().end_for_pause();
            handle.activity.fence_respawn();
            Some(false)
        };
        let interrupted = stop(&mut *self.sessions.lock().await, true);
        if interrupted.is_some() {
            self.note_cut(session_id, agent_slug, Some(TurnCut::PausedStray));
        }
        let ended = match interrupted {
            None => return,
            Some(true) => {
                tracing::info!(session_id, agent = agent_slug, stray, "paused stray turn: interrupted");
                let deadline = tokio::time::Instant::now() + INTERRUPT_ESCALATION;
                while tokio::time::Instant::now() < deadline && activity.stray_in_flight(agent_slug) == Some(stray) {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                stop(&mut *self.sessions.lock().await, false) == Some(false)
            }
            Some(false) => true,
        };
        if ended {
            tracing::warn!(session_id, agent = agent_slug, stray, "paused stray turn: not stopped in time; its runtime was ended");
            activity.stray_ended(agent_slug, stray);
            self.pending_reconcile.lock().await.insert(session_id.to_string());
            crate::core::post_system_notice(
                &self.storage,
                Some(&*self.bridge),
                session_id,
                MessageKind::SystemNotice,
                format!(
                    "⚠ [System: a turn {agent_slug} started on its own ran on while the session was paused and did \
                     not stop when asked — its runtime was ended. Resume starts it again.]"
                ),
                None,
            )
            .await;
        }
    }

    pub fn subscribe_signaling(&self) -> broadcast::Receiver<SignalingEvent> {
        self.bridge.subscribe()
    }

    pub async fn current_phase(&self, session_id: &str) -> Option<IpavPhase> {
        let sessions = self.sessions.lock().await;
        let handle = sessions.get(session_id)?;
        let phase = handle.ipav.lock().await.current_phase;
        Some(phase)
    }

    /// HEAD SHA captured when this session was spawned, used by the plugin
    /// capability `compute_apply_diff` to diff "everything applied this
    /// session". Returns
    /// None when no working repo, no `.git/`, the spawn-time capture failed,
    /// or the session has already closed.
    pub async fn session_start_sha(&self, session_id: &str) -> Option<String> {
        self.sessions
            .lock()
            .await
            .get(session_id)
            .and_then(|h| h.session_start_sha.clone())
    }

    /// Working-repo path for a live session, or None if no repo / not running.
    /// Pairs with `session_start_sha` for the plugin capability's `git diff`.
    pub async fn working_repo_path(&self, session_id: &str) -> Option<std::path::PathBuf> {
        self.sessions
            .lock()
            .await
            .get(session_id)
            .and_then(|h| h.working_repo_path.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Live session tests require RUN_LIVE_TESTS=1 (subprocesses spawn).
    // We unit-test the static pieces here.

    /// The ticket of the Pause standing in `session_id` now (tests that drive
    /// the escalation directly latch the Pause themselves).
    async fn ticket(state: &AppState, session_id: &str) -> PauseTicket {
        let sessions = state.sessions.lock().await;
        let handle = &sessions[session_id];
        PauseTicket::of(handle, handle.activity.pause_generation())
    }

    /// An `AppState` with one stub session `s1` live in it, no subprocesses.
    async fn state_with_stub() -> (AppState, Storage, tempfile::TempDir) {
        state_with_stub_storage(Storage::memory().await.unwrap()).await
    }

    async fn state_with_stub_storage(storage: Storage) -> (AppState, Storage, tempfile::TempDir) {
        storage.create_session("s1", "t", None).await.unwrap();
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        let server = crate::signaling::start_signaling_server(Arc::clone(&bridge))
            .await
            .unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let state = AppState::new(
            crate::paths::Paths::for_data_dir(tmp.path().to_path_buf()),
            storage.clone(),
            server,
        )
        .await;
        let (handle, _stdin) = crate::core::session::stub_session_for_tests("s1", &bridge).await;
        state.sessions.lock().await.insert("s1".into(), handle);
        (state, storage, tmp)
    }

    async fn pump_for_pause(
        state: &AppState,
        storage: &Storage,
    ) -> (tokio::sync::mpsc::Sender<crate::agents::AgentEvent>, tokio::task::JoinHandle<()>, Arc<crate::core::AtomicWork>) {
        let (mut cfg, ipav, work) = {
            let sessions = state.sessions.lock().await;
            let handle = &sessions["s1"];
            let agent = &handle.participants[0].handle;
            let cfg = crate::core::pump::PumpConfig::new(
                "s1", "hands", agent.interrupted_epoch(), agent.incarnation(),
                Arc::new(crate::agents::turn_status::Recovered::default()),
            );
            (cfg, handle.ipav.clone(), handle.in_atomic_tool.clone())
        };
        cfg.in_atomic_tool = Some(work.clone());
        let (events, receive) = tokio::sync::mpsc::channel(8);
        let task = tokio::spawn(crate::core::pump::pump_agent(cfg, receive, storage.clone(), ipav));
        (events, task, work)
    }

    #[tokio::test]
    async fn pump_pause_without_write_contention_interrupts_immediately() {
        use crate::agents::AgentEvent;

        let (state, storage, _tmp) = state_with_stub().await;
        let (events, pump, work) = pump_for_pause(&state, &storage).await;
        events.send(AgentEvent::Text("normally progressing".into())).await.unwrap();
        wait_for_pump_output(&storage).await;
        wait_for_pump_guard(&work, false).await;
        let outcome = state.cancel_session_turn("s1").await.unwrap();
        assert!(matches!(outcome, CancelOutcome::Interrupting(_)));
        assert!(!work.pending());
        drop(events);
        pump.await.unwrap();
    }

    async fn wait_for_pump_output(storage: &Storage) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while storage.latest_message_id("s1").await.unwrap() == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }).await.expect("the pump must have saved its first row");
    }

    async fn wait_for_pump_guard(work: &crate::core::AtomicWork, expected: bool) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while work.pending() != expected {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }).await.expect("the pump must reach the expected interruption guard state");
    }

    async fn pause_while_atomic_tool_is_queued(earlier_tool: bool) {
        use crate::agents::AgentEvent;
        use std::time::Duration;

        let db = tempfile::tempdir().unwrap();
        let storage = Storage::open_waiting(&db.path().join("t.db"), Duration::from_millis(1200))
            .await.unwrap().with_write_retry_window(Duration::from_secs(10));
        let (state, storage, _tmp) = state_with_stub_storage(storage).await;
        let (events, pump, work) = pump_for_pause(&state, &storage).await;
        if earlier_tool {
            events.send(AgentEvent::ToolUse {
                id: "earlier".into(),
                name: "Bash".into(),
                input: serde_json::json!({"command": "git commit"}),
            }).await.unwrap();
        } else {
            events.send(AgentEvent::Text("pump is running".into())).await.unwrap();
        }
        wait_for_pump_output(&storage).await;
        wait_for_pump_guard(&work, earlier_tool).await;

        // The first attempt will reach a warm connection rather than wait for
        // a new connection's pragmas. A separate connection holds the writer.
        let first = storage.pool().acquire().await.unwrap();
        let second = storage.pool().acquire().await.unwrap();
        drop((first, second));
        let writer = storage.pool().begin_with("BEGIN IMMEDIATE").await.unwrap();
        let blocked = if earlier_tool {
            AgentEvent::ToolResult {
                tool_use_id: "earlier".into(), content: "finished".into(), is_error: false,
            }
        } else {
            AgentEvent::Text("waiting for the writer".into())
        };
        events.send(blocked).await.unwrap();
        events.send(AgentEvent::ToolUse {
            id: "queued".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "git push"}),
        }).await.unwrap();

        // Acquiring a connection for the blocked write is downstream of
        // processing its ToolResult, which has already released A's guard.
        tokio::time::timeout(Duration::from_secs(3), async {
            while storage.pool().size() as usize - storage.pool().num_idle() < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.expect("the pump must reach its first write under the held lock");
        let _ = tokio::time::timeout(Duration::from_millis(600), async {
            while !work.pending() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await;
        assert_eq!(storage.database_writes().writes_retried, 0);
        let first_pause = state.cancel_session_turn("s1").await.unwrap();
        storage.wait_for_write_retries(1).await;
        let retry_pause = state.cancel_session_turn("s1").await.unwrap();

        // The handler can be dropped with queued events and an open retry.
        // A replacement must never inherit that backlog hold.
        pump.abort();
        assert!(pump.await.unwrap_err().is_cancelled());
        assert!(!work.pending());
        writer.rollback().await.unwrap();
        assert_eq!(
            (matches!(first_pause, CancelOutcome::Deferred(..)), matches!(retry_pause, CancelOutcome::Deferred(..))),
            (true, true),
            "Pause must defer on both the first write attempt and the retry with an atomic tool queued",
        );
    }

    #[tokio::test]
    async fn pump_pause_write_contention_defers_with_an_atomic_tool_queued() {
        pause_while_atomic_tool_is_queued(false).await;
    }

    #[tokio::test]
    async fn pump_pause_write_contention_stays_deferred_after_an_earlier_tool_result() {
        pause_while_atomic_tool_is_queued(true).await;
    }

    fn snapshot(tools_in_flight: i64, last_tool: Option<&str>) -> crate::storage::PressSnapshot {
        crate::storage::PressSnapshot {
            holder: "hands".into(),
            turn_age_ms: Some(1_390_000),
            tools_in_flight,
            last_tool: last_tool.map(String::from),
            last_tool_age_ms: last_tool.map(|_| 242_000),
            last_event_age_ms: 232_000,
        }
    }

    /// Feedback #44(2): the Pause row says what the turn was doing, and calls
    /// a tool running only while one is in flight (EYES P7).
    #[test]
    fn pause_notice_says_what_the_turn_was_doing() {
        assert_eq!(
            pause_notice(&snapshot(1, Some("Bash")), false),
            "⏸ Paused while hands held the turn (23m 10s in): 1 tool running \
             (Bash, started 4m 02s ago); last activity 3m 52s ago."
        );
        assert_eq!(
            pause_notice(&snapshot(0, Some("Bash")), false),
            "⏸ Paused while hands held the turn (23m 10s in): no tool running \
             (the last, Bash, started 4m 02s ago); last activity 3m 52s ago."
        );
        assert_eq!(
            pause_notice(&snapshot(0, None), false),
            "⏸ Paused while hands held the turn (23m 10s in): no tool call yet \
             this turn; last activity 3m 52s ago."
        );
        assert_eq!(short_duration(45_900), "45s");
        assert_eq!(short_duration(4_020_000), "1h 07m");
        // During boot every participant is busy orienting; nobody holds a turn.
        assert_eq!(
            pause_notice(&snapshot(1, Some("Bash")), true),
            "⏸ Paused during boot, while the participants were still orienting."
        );
    }

    #[tokio::test]
    async fn close_epilogue_host_prompt_wire_is_not_quoted() {
        let (state, storage, _tmp) = state_with_stub().await;
        // Keep the stub's input open, so broadcast does not try to respawn it.
        let (handle, _input) = crate::core::session::stub_session_for_tests("s1", &state.bridge).await;
        state.sessions.lock().await.insert("s1".into(), handle);
        // The fixture has no model to finish the epilogue. Drive the real
        // producer, then cancel its wait after the prompt has been persisted.
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(1), state.run_close_epilogue("s1")
        ).await;
        let rows = storage.channel_after("s1", 0, 100).await.unwrap().rows;
        let prompt = rows.iter().find(|r| r.content.contains("This session is closing")).unwrap();
        let wire = crate::storage::PersistedMessage::from_row(prompt).wire();
        assert_eq!(prompt.origin, "system");
        assert!(!wire.contains("> [System:"), "close prompt was quoted: {wire}");
        assert!(wire.contains("Writing nothing is the expected outcome"));
        assert_eq!(prompt.content, close_learnings::CLOSE_LEARNINGS_PROMPT, "the full instruction stays visible in chat");
        assert!(storage.user_words("s1", 10_000).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn phase_change_host_prompt_wire_is_not_quoted() {
        let (state, storage, _tmp) = state_with_stub().await;
        state.advance_phase("s1", IpavPhase::Verify, PhaseAdvanceSource::Agent).await.unwrap();
        let rows = storage.channel_after("s1", 0, 100).await.unwrap().rows;
        let row = rows.iter().find(|r| r.kind == "phase_change").unwrap();
        let wire = crate::storage::PersistedMessage::from_row(row).wire();
        assert_eq!(row.origin, "system");
        assert!(wire.contains("] [PHASE: Verify] Run tests"), "phase instruction was quoted: {wire}");
        assert_eq!(wire.matches("[PHASE: Verify]").count(), 1);
    }

    /// The snapshot reads the BUSY participant's liveness — the one the
    /// turn-status line shows — and nothing when nobody is mid-turn.
    #[tokio::test]
    async fn press_snapshot_reads_the_busy_participants_liveness() {
        let (state, _storage, _tmp) = state_with_stub().await;
        let liveness = crate::core::watchdog::AgentLiveness::new();
        liveness.turn_opened();
        liveness.tool_started("Bash");
        {
            let mut sessions = state.sessions.lock().await;
            let handle = sessions.get_mut("s1").unwrap();
            handle.liveness = vec![("hands".into(), Arc::downgrade(&liveness))];
        }
        assert_eq!(state.press_snapshot("s1").await, None, "nobody busy: no holder");

        state.sessions.lock().await["s1"].activity.set_busy_slug("hands", true);
        let snap = state.press_snapshot("s1").await.expect("hands is mid-turn");
        assert_eq!(snap.holder, "hands");
        assert_eq!(snap.tools_in_flight, 1);
        assert_eq!(snap.last_tool.as_deref(), Some("Bash"));
        assert!(snap.turn_age_ms.is_some() && snap.last_tool_age_ms.is_some());
        assert_eq!(state.press_snapshot("nope").await, None, "not live: nothing");
    }

    /// The press-time snapshot reaches the cancel row (feedback #44(2)).
    #[tokio::test]
    async fn a_stop_records_the_press_snapshot() {
        let (state, storage, _tmp) = state_with_stub().await;
        state.sessions.lock().await["s1"].activity.set_paused(true);
        let t = ticket(&state, "s1").await;
        state
            .interrupt_then_escalate("s1", "2026-09-25T03:00:00Z", 0, false, Some(snapshot(1, Some("Bash"))), t)
            .await;
        let rows = storage.list_cancel_events(Some("s1")).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].holder.as_deref(), Some("hands"));
        assert_eq!(rows[0].last_tool.as_deref(), Some("Bash"));
        assert_eq!(rows[0].tools_in_flight, Some(1));
    }

    /// #216, EYES 84548bd0, end to end through the Pause's escalation: a
    /// Claude Code participant whose prompt gate never asked (its hook was
    /// not set up, could not run, or a setting above bot-hq turned hooks off —
    /// no managed policy is touched: the stand-in runtime simply never asks)
    /// is stopped at the process once the interrupt is honoured, the channel
    /// says so with the window, and Resume continues it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_pause_stops_a_runtime_whose_gate_never_asked() {
        let sid = format!("s-pause-stop-{}", std::process::id());
        let storage = Storage::memory().await.unwrap();
        storage.create_session(&sid, "t", None).await.unwrap();
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        let server = crate::signaling::start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let state = AppState::new(crate::paths::Paths::for_data_dir(tmp.path().to_path_buf()), storage.clone(), server).await;
        let (handle, _stdin) = crate::core::session::stub_session_for_tests(&sid, &bridge).await;
        let activity = Arc::clone(&handle.activity);
        state.sessions.lock().await.insert(sid.clone(), handle);
        activity.prompt_gate.set_gated("hands", true);
        let out = tmp.path().join("ticks");
        let mut runtime = crate::agents::spawn::spawn_ticker(&out);
        crate::agents::spawn::register_group(&sid, "hands", runtime.id());
        let _reap = crate::agents::spawn::ReapGroup(runtime.id());
        let ticks = || std::fs::read_to_string(&out).map(|s| s.lines().count()).unwrap_or(0);
        activity.set_cancelling(true);
        activity.set_paused(true);
        let t = ticket(&state, &sid).await;
        state.interrupt_then_escalate(&sid, "2026-12-15T10:00:00Z", 0, false, None, t).await;
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let at = ticks();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(ticks(), at, "the unguarded runtime runs nothing while paused");
        let rows = storage.messages_for_session(&sid, None).await.unwrap();
        assert!(
            rows.iter().any(|m| m.content.starts_with("⚠ [System: Paused. bot-hq's Pause guard is not running for hands") && m.content.contains("ms after the Pause")),
            "{:?}",
            rows.iter().map(|m| &m.content).collect::<Vec<_>>()
        );
        activity.set_paused(false);
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let resumed = ticks();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(ticks() > resumed, "Resume continues it");

        // #250: a stop that never shows in the process's state is said, and
        // the session does not read at rest.
        crate::agents::spawn::lose_stops(&sid, "hands", usize::MAX);
        activity.set_cancelling(true);
        activity.set_paused(true);
        let t = ticket(&state, &sid).await;
        state.interrupt_then_escalate(&sid, "2026-12-15T10:05:00Z", 0, false, None, t).await;
        assert_eq!(activity.pause_detail(), Some(crate::core::activity::PAUSE_EXIT_UNCONFIRMED));
        let rows = storage.messages_for_session(&sid, None).await.unwrap();
        let said = &rows.last().unwrap().content;
        assert!(said.contains("hands was sent the stop, and a process of it still ran 3 s later") && !said.contains("held stopped"), "{said}");
        unsafe { libc::kill(-(runtime.id() as i32), libc::SIGKILL); }
        let _ = runtime.wait();
        crate::agents::spawn::unregister_group(&sid, "hands", runtime.id());
    }

    /// EYES G1: the snapshot is read BEFORE the cancel starts — the interrupt
    /// ends the turn and clears its clock — and it rides both escalation paths.
    #[test]
    fn a_stop_reads_the_snapshot_before_it_interrupts() {
        let code = include_str!("state.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let at = code
            .find("async fn cancel_and_escalate_inner(")
            .expect("cancel_and_escalate exists");
        let body = &code[at..];
        let body = &body[..body[1..].find("\n    pub ").map_or(body.len(), |n| n + 1)];
        let read = body.find(".press_snapshot(").expect("the snapshot is read");
        let cancel = body.find(".cancel_session_turn_inner(").expect("the cancel starts");
        assert!(read < cancel, "the snapshot must be read before the cancel begins");
        assert_eq!(
            body.matches(", snapshot, ticket)").count(),
            2,
            "both escalation paths carry the snapshot into the record, and the Pause's ticket"
        );
        let spawned = body.rfind("tokio::spawn(").expect("the escalation is detached");
        let said = body.find("post_system_notice(").expect("the press is said");
        assert!(spawned < said, "the escalation is scheduled before the press notice awaits the database (EYES 8ab2bcc6)");
        assert!(
            body.contains("h.booting.load(") && body.contains("pause_notice(snap, booting)"),
            "the Pause row is worded from the session's own boot flag"
        );
    }

    #[tokio::test]
    async fn failed_close_releases_the_epilogue_claim_for_a_retry() {
        let (state, storage, _tmp) = state_with_stub().await;
        let state = Arc::new(state);
        storage.ensure_session_roster("s1", 1).await.unwrap();
        let (handle, _stdin) = crate::core::session::stub_session_for_tests("s1", &state.bridge).await;
        state.sessions.lock().await.insert("s1".into(), handle);
        assert_eq!(state.close_epilogue_decision("s1", close_learnings::ClosePath::User).await, close_learnings::Epilogue::Run);
        sqlx::query("CREATE TRIGGER refuse_fixture_close BEFORE UPDATE OF closed_at ON sessions WHEN NEW.closed_at IS NOT NULL BEGIN SELECT RAISE(ABORT, 'fixture close failure'); END")
            .execute(storage.pool()).await.unwrap();
        assert!(state.close_session("s1", false, close_learnings::ClosePath::User).await.is_err());
        assert!(!state.epilogue_in_flight.lock().await.contains("s1"), "a failed row close must not poison all future closes");
        assert!(storage.get_session("s1").await.unwrap().unwrap().closed_at.is_none());
        assert!(state.sessions.lock().await.contains_key("s1"));
    }

    /// A close that joins another one decides nothing about the worktree: it
    /// says so, and its word to delete is not carried out by the other.
    #[tokio::test]
    async fn a_close_that_joins_another_leaves_the_worktree_to_it() {
        let (state, storage, tmp) = state_with_stub().await;
        let state = Arc::new(state);
        let (base, wt) = crate::core::worktree_close::worktree_with_a_report(tmp.path(), "s1");
        sqlx::query("UPDATE sessions SET working_repo_path = ?, base_repo_path = ? WHERE id = 's1'")
            .bind(wt.to_str().unwrap()).bind(base.to_str().unwrap()).execute(storage.pool()).await.unwrap();
        state.epilogue_in_flight.lock().await.insert("s1".into());
        let shown = || crate::core::worktree_close::preview(&base, &wt).map(|seen| seen.digest);
        let fate = state.close_session_by_user("s1", false, shown()).await.unwrap().unwrap();
        assert_eq!(fate, WorktreeFate::Later);
        assert_eq!(fate.json()["state"], "later");
        assert!(wt.join("REPORT.md").exists() && wt.join("target").exists());
        state.epilogue_in_flight.lock().await.remove("s1");
        state.mark_closing("s1", true);
        assert_eq!(state.close_session_by_user("s1", false, shown()).await.unwrap(), Some(WorktreeFate::Later));
        assert!(wt.join("REPORT.md").exists());
        state.mark_closing("s1", false);
    }

    /// "Close and delete these too" is a word on the list the dialog showed.
    /// Another list by then: nothing is deleted, the session is not closed.
    #[tokio::test]
    async fn the_users_word_to_delete_closes_only_on_the_list_they_saw() {
        let (state, storage, tmp) = state_with_stub().await;
        let state = Arc::new(state);
        let (base, wt) = crate::core::worktree_close::worktree_with_a_report(tmp.path(), "s1");
        sqlx::query("UPDATE sessions SET working_repo_path = ?, base_repo_path = ? WHERE id = 's1'")
            .bind(wt.to_str().unwrap()).bind(base.to_str().unwrap()).execute(storage.pool()).await.unwrap();
        let shown = || Some(crate::core::worktree_close::preview(&base, &wt).unwrap().digest);
        let seen = shown();
        std::fs::write(wt.join("REPORT.md"), "what I found, and more").unwrap();
        for word in [seen, Some(String::new())] {
            assert_eq!(state.close_session_by_user("s1", false, word).await.unwrap(), None);
            assert!(wt.join("REPORT.md").exists() && wt.join("target").exists(), "nothing is deleted");
            assert!(storage.get_session("s1").await.unwrap().unwrap().closed_at.is_none(), "nor closed");
            assert!(state.sessions.lock().await.contains_key("s1"), "nor stopped");
        }
        let fate = state.close_session_by_user("s1", false, shown()).await.unwrap().unwrap();
        assert!(matches!(&fate, WorktreeFate::Removed { deleted } if deleted.iter().any(|f| f.name == "REPORT.md")), "{fate:?}");
        assert!(!wt.exists() && storage.get_session("s1").await.unwrap().unwrap().closed_at.is_some());
        assert_eq!(state.close_session_by_user("s1", false, Some("gone".into())).await.unwrap(), None, "no worktree, no list");
    }

    #[tokio::test]
    async fn reopening_waits_for_close_out_teardown_ownership_to_end() {
        let (state, storage, _tmp) = state_with_stub().await;
        storage.close_session("s1", true).await.unwrap();
        state.epilogue_in_flight.lock().await.insert("s1".into());
        let error = state.reopen_session("s1").await.unwrap_err();
        assert!(error.to_string().contains("close-out is still finishing"));
        assert!(storage.get_session("s1").await.unwrap().unwrap().closed_at.is_some());
    }

    #[test]
    fn apply_nudge_never_tells_hands_to_park_on_the_user() {
        // The old wording said "wait for it (mark_awaiting_user)" — a call the
        // tool HARD-REFUSES for a peer-shaped reason
        // (jsonrpc.rs::peer_shaped_reason, shipped 3282708). A compliant agent
        // got refused and told to do the opposite of the nudge; it fired three
        // times in one session before this was reconciled.
        let nudge = AppState::APPLY_ENTRY_NUDGE;
        assert!(
            !nudge.contains("mark_awaiting_user"),
            "the Apply nudge must not order a call that mark_awaiting_user refuses"
        );
        // The refusal keys on these words anywhere in the reason, so the nudge
        // must not push HANDS toward parking at all.
        assert!(
            !nudge.contains("ask_user_choice"),
            "a peer wait is not a user decision — don't route it to the tray either"
        );
        // …while still carrying its actual job.
        assert!(nudge.contains("session_doc_search(phase=\"plan\")"));
        assert!(
            nudge.contains("read it on their next turn"),
            "must name the real wake mechanism: the ring hands the peer the row on \
             their next turn"
        );
        // The router-era promise must not come back: nothing forwards a turn's
        // output anywhere; the row is the delivery (rc3 D19).
        assert!(!nudge.contains("forwarded"), "no forwarding exists to promise");
    }

    #[test]
    fn smoke() {
        // Module compiles.
    }

    #[test]
    fn peer_ack_nudge_only_on_plan_to_apply_duo() {
        // A2: fires only when crossing Plan→Apply in a session with a peer.
        assert!(AppState::should_peer_ack_nudge(
            IpavPhase::Plan,
            IpavPhase::Apply,
            true
        ));
        // Solo (no peer) → no peer to ack.
        assert!(!AppState::should_peer_ack_nudge(
            IpavPhase::Plan,
            IpavPhase::Apply,
            false
        ));
        // Other transitions don't nudge.
        assert!(!AppState::should_peer_ack_nudge(
            IpavPhase::Investigate,
            IpavPhase::Plan,
            true
        ));
        // Re-entering Apply from Verify isn't the plan-review boundary.
        assert!(!AppState::should_peer_ack_nudge(
            IpavPhase::Verify,
            IpavPhase::Apply,
            true
        ));
    }

    // --- Batch 6: cancel escalation decision (cancel/new-message race fix) ---

    #[test]
    fn escalation_honored_when_both_idle_regardless_of_supersede() {
        // `both_idle` wins over supersede: a turn that already ended can't be
        // "saved" by a later user message, and there's nothing left to kill.
        assert_eq!(
            AppState::escalation_outcome(true, false, false),
            EscalationOutcome::InterruptHonored
        );
        assert_eq!(
            AppState::escalation_outcome(true, true, true),
            EscalationOutcome::InterruptHonored
        );
    }

    #[test]
    fn escalation_superseded_skips_sigkill_only_with_proof_the_turn_stopped() {
        // Busy at the deadline, user message arrived, AND the agents reached
        // idle in between → the interrupt WAS honored and this busy is the
        // user's fresh turn. Skipping the kill protects that turn.
        assert_eq!(
            AppState::escalation_outcome(false, true, true),
            EscalationOutcome::SupersededByUser
        );
    }

    #[test]
    fn escalation_sigkills_a_wedged_agent_even_after_a_user_message() {
        // The "Stop doesn't hold" bug. claude-code reads control_request from
        // stdin BETWEEN turns, so an agent blocked on a synchronous Bash call
        // never sees the cancel interrupt nor the message's preempt interrupt.
        // It never reached idle, so the user message is not evidence the turn
        // stopped — and skipping the kill on it alone left the agent running
        // after Stop. Force-kill instead.
        assert_eq!(
            AppState::escalation_outcome(false, true, false),
            EscalationOutcome::Sigkill
        );
    }

    #[test]
    fn escalation_sigkill_when_not_honored_and_not_superseded() {
        // Not idle, no user message → the interrupt was dropped/wedged → SIGKILL
        // fallback so a hung turn can't leave the working tree half-written.
        assert_eq!(
            AppState::escalation_outcome(false, false, false),
            EscalationOutcome::Sigkill
        );
    }

    // --- Batch 7: broadcast auto-heal respawn loop decision (TOCTOU fix) ---

    #[test]
    fn broadcast_delivers_when_healthy_or_absent() {
        // present_and_stale=false covers BOTH a healthy handle (deliver under the
        // current lock hold — no TOCTOU) and an absent one (delivers to the loop
        // exit, which then `ok_or`-errors). Either way: no respawn.
        assert_eq!(
            AppState::broadcast_deliver_step(false, 0),
            DeliverStep::Deliver
        );
        assert_eq!(
            AppState::broadcast_deliver_step(false, BROADCAST_MAX_RESPAWNS),
            DeliverStep::Deliver
        );
    }

    #[test]
    fn broadcast_respawns_stale_under_cap_then_gives_up() {
        // Present + stale → respawn each attempt up to the cap, then best-effort.
        for attempts in 0..BROADCAST_MAX_RESPAWNS {
            assert_eq!(
                AppState::broadcast_deliver_step(true, attempts),
                DeliverStep::Respawn,
                "attempt {attempts} under the cap must respawn"
            );
        }
        assert_eq!(
            AppState::broadcast_deliver_step(true, BROADCAST_MAX_RESPAWNS),
            DeliverStep::GiveUpBestEffort
        );
        assert_eq!(
            AppState::broadcast_deliver_step(true, BROADCAST_MAX_RESPAWNS + 5),
            DeliverStep::GiveUpBestEffort
        );
    }

    // --- issues.md #27: an OOB tray answer preempts the running turn ---

    #[test]
    fn an_agent_halt_suppresses_a_gate_release_and_nothing_else_does() {
        // 12951cc3 (2026-08-24, "halt wins"), the full table.
        // Agent halt + gate: suppressed — command ran, session stays halted.
        assert!(AppState::gate_release_suppressed(Some("hands"), true));
        // Host stops (consensus / all-pass / round cap / spin) keep resuming.
        assert!(!AppState::gate_release_suppressed(Some("system"), true));
        // No halt standing: nothing to protect.
        assert!(!AppState::gate_release_suppressed(None, true));
        // A QUESTION answer is a user response — releases under any halt.
        assert!(!AppState::gate_release_suppressed(Some("hands"), false));
        assert!(!AppState::gate_release_suppressed(Some("system"), false));
    }

    #[tokio::test]
    async fn a_resolved_gate_has_one_scheduling_owner_even_before_the_ring_runs() {
        use crate::core::sequencer::SequencerCommand;
        let (state, storage, _tmp) = state_with_stub().await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        state.bridge.register_session_sequencer("s1".into(), tx).await;
        storage.insert_tray_entry("s1", "gate", "hands", crate::storage::QuestionKind::Choice,
            "Approve?", Some(&["Approve".into(), "Reject".into()]), None, None).await.unwrap();
        // Deliberately do not run a sequencer: its queued gate notification
        // cannot mark a holder busy before AppState checks the idle snapshot.
        state.resolve_choice("gate", "Reject".into(), false).await.unwrap();
        let mut resolved = 0;
        let mut releases = 0;
        while let Ok(command) = rx.try_recv() {
            match command {
                SequencerCommand::GateResolved { .. } => resolved += 1,
                SequencerCommand::UserMessage { .. } => releases += 1,
                _ => {}
            }
        }
        assert_eq!(resolved, 1);
        assert_eq!(releases, 0, "the gate already owns its wake; do not retain a phantom answer");
        assert_eq!(state.sessions.lock().await["s1"].user_broadcasts.load(Ordering::Acquire), 1);
    }

    #[tokio::test]
    async fn a_gate_callback_does_not_erase_a_newer_ring_recap() {
        use crate::core::sequencer::SequencerCommand;
        let (state, storage, _tmp) = state_with_stub().await;
        let state = Arc::new(state);
        let awaiting = Arc::clone(&state.sessions.lock().await["s1"].awaiting);
        state.bridge.register_session_awaiting("s1".into(), Arc::clone(&awaiting)).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        state.bridge.register_session_sequencer("s1".into(), tx).await;
        storage.insert_tray_entry("s1", "gate", "hands", crate::storage::QuestionKind::Choice,
            "Approve?", Some(&["Approve".into(), "Reject".into()]), None, None).await.unwrap();
        // Block AppState's post-bridge bookkeeping while its gate notification
        // is delivered. The ring is allowed to write a new recap in this gap.
        let held = state.sessions.lock().await;
        let resolver = Arc::clone(&state);
        let task = tokio::spawn(async move { resolver.resolve_choice("gate", "Reject".into(), false).await });
        let command = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
        assert!(matches!(command, SequencerCommand::GateResolved { .. }));
        state.bridge.declare_host_halt("s1", "new ring recap".into()).await;
        drop(held);
        task.await.unwrap().unwrap();
        assert_eq!(storage.session_halt("s1").await.unwrap().unwrap().1, "new ring recap");
        assert!(awaiting.load(Ordering::Acquire));
        assert!(rx.try_recv().is_err(), "no second release after the ring handled the gate");
    }

    #[tokio::test]
    async fn a_gate_answer_preserves_agent_halts_and_clears_only_host_halts() {
        use crate::core::sequencer::SequencerCommand;
        for author in ["hands", "system"] {
            let (state, storage, _tmp) = state_with_stub().await;
            let awaiting = Arc::clone(&state.sessions.lock().await["s1"].awaiting);
            awaiting.store(true, Ordering::Release);
            state.bridge.register_session_awaiting("s1".into(), Arc::clone(&awaiting)).await;
            storage.declare_session_halt("s1", author, "standing halt").await.unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::channel(8);
            state.bridge.register_session_sequencer("s1".into(), tx).await;
            storage.insert_tray_entry("s1", "gate", "hands", crate::storage::QuestionKind::Choice,
                "Approve?", Some(&["Approve".into(), "Reject".into()]), None, None).await.unwrap();
            let outcome = state.resolve_choice("gate", "Reject".into(), false).await.unwrap();
            assert!(matches!(outcome, crate::signaling::ResolveOutcome::DeliveredOutOfBand { gate_notified: true, .. }));
            let command = rx.try_recv().unwrap();
            assert!(matches!(command, SequencerCommand::GateResolved { resume, .. } if resume == (author == "system")));
            assert!(rx.try_recv().is_err());
            assert_eq!(storage.session_halt("s1").await.unwrap().is_some(), author == "hands");
            assert_eq!(awaiting.load(Ordering::Acquire), author == "hands");
        }
    }

    #[tokio::test]
    async fn resolving_one_live_gate_keeps_the_wait_for_another() {
        let (state, storage, _tmp) = state_with_stub().await;
        let awaiting = Arc::clone(&state.sessions.lock().await["s1"].awaiting);
        state.bridge.register_session_awaiting("s1".into(), Arc::clone(&awaiting)).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        state.bridge.register_session_sequencer("s1".into(), tx).await;
        // A repo: a gate parks only in a session that can run it (#134).
        sqlx::query("UPDATE sessions SET working_repo_path = ? WHERE id = 's1'")
            .bind(_tmp.path().display().to_string()).execute(storage.pool()).await.unwrap();
        state.bridge.park_gated_command("s1", "hands", "printf first").await.unwrap();
        let gate_id = storage.tray_entries_for_session("s1").await.unwrap().into_iter()
            .find(|row| row.command_text.as_deref() == Some("printf first")).unwrap().choice_id;
        state.bridge.park_gated_command("s1", "hands", "printf second").await.unwrap();
        while rx.try_recv().is_ok() {}
        state.resolve_choice(&gate_id, "Reject".into(), false).await.unwrap();
        assert!(awaiting.load(Ordering::Acquire));
        assert_eq!(storage.pending_gate_ids("s1").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_absent_gate_notification_is_not_reported_as_a_queued_wake() {
        let (state, storage, _tmp) = state_with_stub().await;
        storage.insert_tray_entry("s1", "gate", "hands", crate::storage::QuestionKind::Choice,
            "Approve?", Some(&["Approve".into(), "Reject".into()]), None, None).await.unwrap();
        let outcome = state.resolve_choice("gate", "Reject".into(), false).await.unwrap();
        assert!(matches!(outcome, crate::signaling::ResolveOutcome::DeliveredOutOfBand { gate_notified: false, .. }));
    }

    #[tokio::test]
    async fn question_answers_notify_the_ring_once_but_never_release_pause() {
        use crate::core::sequencer::SequencerCommand;
        for kind in [crate::storage::QuestionKind::Choice, crate::storage::QuestionKind::Request] {
            for (busy, paused) in [(false, false), (true, false), (false, true), (true, true)] {
                let (state, storage, _tmp) = state_with_stub().await;
                let (tx, mut rx) = tokio::sync::mpsc::channel(8);
                state.bridge.register_session_sequencer("s1".into(), tx).await;
                {
                    let sessions = state.sessions.lock().await;
                    let handle = &sessions["s1"];
                    handle.activity.set_busy_slug("hands", busy);
                    handle.activity.set_paused(paused);
                }
                storage.insert_tray_entry("s1", "question", "hands", kind,
                    "Continue?", Some(&["Continue".into(), "Wait".into()]), None, None).await.unwrap();
                state.resolve_choice("question", "Continue".into(), false).await.unwrap();
                let commands: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
                assert_eq!(commands.len(), usize::from(!paused), "busy={busy}, paused={paused}: {commands:?}");
                assert!(commands.iter().all(|c| matches!(c, SequencerCommand::UserMessage { restarts_rotation: false, .. })));
                // Feedback #133: the release names the answer's asker.
                assert!(commands.iter().all(|c| matches!(c, SequencerCommand::UserMessage { answers_for, .. } if answers_for == &["hands".to_string()])), "{commands:?}");
            }
        }
    }

    #[test]
    fn tray_wake_covers_pause_and_recorded_answers() {
        // Notify without preempting; the ring decides when it is safe to deal.
        assert_eq!(
            AppState::tray_wake(false, true),
            TrayWake { clear_awaiting: true, release: true }
        );
        // Paused + recorded: no release. A tray answer must not lift a pause the
        // user deliberately set — whatever the busy flags say mid-drain. (There
        // is nothing to stash: the row is in the channel already.)
        assert_eq!(
            AppState::tray_wake(true, true),
            TrayWake { clear_awaiting: true, release: false }
        );
        // Unrecorded — the regression the flags exist for. The insert failing
        // gates the wake and nothing else: the halt still lifts, because that
        // follows from the user having answered rather than from the row. But
        // releasing over a receipt that never landed would hand out a turn on
        // an empty backlog.
        assert_eq!(
            AppState::tray_wake(false, false),
            TrayWake { clear_awaiting: true, release: false }
        );
        assert_eq!(
            AppState::tray_wake(true, false),
            TrayWake { clear_awaiting: true, release: false }
        );
    }

    #[test]
    fn a_tray_answer_interrupts_nobody() {
        // rc3 **D34**: the `tray-answer-preempt` interrupt is deleted, and this
        // pins the deletion. It was the issues.md #27 cure — abort every agent
        // so the answer takes effect at the next tool boundary — and it made a
        // tray click a hidden interrupt that reset the ring and discarded the
        // holder's completion. Pause is the only real interrupt; if this string
        // reappears in this file, that decree is being unwound.
        let src = include_str!("state.rs");
        // Assembled at runtime so this test's own source can never match it.
        let needle = format!("interrupt(\"{}\")", "tray-answer-preempt");
        assert!(
            !src.contains(&needle),
            "the tray-answer preempt must not come back"
        );
    }

    /// **A staged message must never abort a turn.**
    ///
    /// The user's stated reason for the Stage feature: *"staged messages should
    /// never interrupt the agents. It squeezes itself in the flow without
    /// interrupting anything. The Pause button is the only real interrupt —
    /// that's literally why I added the stage feature."*
    ///
    /// What shipped broken: `deliver_staged` → `send_user_response` →
    /// `broadcast`, which fires `interrupt("user-preempt")` at every agent. The
    /// queued message inherited the typed-Send preempt wholesale, so it aborted
    /// the turn it had politely waited for — and because the boundary
    /// notification is async, the turn it cut was usually the NEXT one, freshly
    /// dealt. Waiting made it worse rather than better.
    ///
    /// `teardown_session` holds the global `sessions` lock for the remove + kill
    /// ONLY. Held to the end of the function (as it was until round 7) it
    /// serialised every other session's broadcast, halt, tray wake and runtime
    /// read behind one session's PTY reap, DB close, policy cleanup and
    /// `git worktree remove`. No `AppState` can be built in tests, so the scope
    /// is pinned in the source: the guard is bound inside a nested block, and
    /// that block closes before the first thing that does I/O.
    #[test]
    fn teardown_holds_the_sessions_lock_for_the_kill_only() {
        let code = include_str!("state.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let at = code
            .find("async fn teardown_session(")
            .expect("teardown_session must exist");
        let body = &code[at..];
        let end = body[1..]
            .find("\n    pub async fn ")
            .map_or(body.len(), |n| n + 1);
        let body = &body[..end];
        // The guard is the first statement of an anonymous nested block: an
        // opening `{` alone on a body-level line, then the lock one indent in.
        // (A top-level `let mut sessions = …` at body indent — the shape that
        // held the lock to the end — does not match; checked by mutating it.)
        let nested = "\n        {\n            let mut sessions = self.sessions.lock().await;";
        let lock = body
            .find(nested)
            .expect("the sessions guard must be the first statement of its own nested block");
        // …and that block closes (a body-level `}`) before the first await
        // after the kills — the handle's quiescing (the session terminal's
        // reap stood here until that terminal was removed, 2026-12) — but
        // AFTER the row close, which must happen under the guard so "out of
        // the map" and "closed in storage" are one step (a broadcast in the
        // gap would respawn).
        let reap = body
            .find("quiesce_session_handle(")
            .expect("teardown quiesces the handle after the guard");
        let row_close = body
            .find("close_session(id, archive)")
            .expect("teardown closes the row");
        let close = body[lock..]
            .find("\n        }\n")
            .map(|n| lock + n)
            .expect("the guard's block closes");
        assert!(
            lock < row_close && row_close < close,
            "the row close must sit INSIDE the sessions guard's block"
        );
        assert!(
            close < reap,
            "the sessions guard's block must close before the handle is quiesced"
        );
    }

    /// **The D35 self-interrupt is keyed on the halt tool's RESULT, not on the
    /// halt state** (round 8, A1b). `main.rs`'s control worker routes
    /// `HaltAcked` to `halt_declared`; `AwaitingUser` no longer reaches it.
    /// Pinned in the source: `halt_declared` is called from exactly one arm and
    /// that arm matches `HaltAcked`; the forwarder list carries `HaltAcked` and
    /// not `AwaitingUser`. Kill-tested: route `AwaitingUser` to `halt_declared`
    /// again → red.
    #[test]
    fn the_halt_interrupt_is_routed_from_the_halt_ack_not_the_halt_state() {
        let main = include_str!("../main.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let calls: Vec<usize> = main
            .match_indices("halt_declared(")
            .map(|(i, _)| i)
            .collect();
        assert_eq!(calls.len(), 1, "halt_declared has exactly one caller in main.rs");
        assert!(main[calls[0]..].starts_with("halt_declared(&session_id, &agent, incarnation, own, temporary).await"),
            "the control worker must preserve the queued incarnation, not pass None, whose halt it is, and its kind");
        let arm_start = main[..calls[0]]
            .rfind("SignalingEvent::")
            .expect("the call sits inside a match arm");
        let arm = &main[arm_start..calls[0]];
        assert!(
            arm.starts_with("SignalingEvent::HaltAcked {"),
            "halt_declared must be reached from the HaltAcked arm, got: {}",
            &arm[..arm.len().min(80)]
        );
        assert!(
            !main.contains("SignalingEvent::AwaitingUser { session_id, agent, .. } =>"),
            "the AwaitingUser arm must not come back into the control worker"
        );
        // The forwarder that feeds the worker carries HaltAcked.
        let fwd = main
            .find("ev @ (SignalingEvent::SessionCloseRequest")
            .expect("the control-event forwarder exists");
        let fwd_block = &main[fwd..fwd + 400];
        assert!(fwd_block.contains("SignalingEvent::HaltAcked { .. }"), "HaltAcked is forwarded");
        assert!(
            !fwd_block.contains("SignalingEvent::AwaitingUser"),
            "AwaitingUser is not a control event any more"
        );
    }

    /// D3: `stray_turn` is reached from exactly one arm in main.rs — the
    /// `StrayTurn` one — and the control forwarder carries that event. Drop the
    /// arm or the forwarder line and this goes red; nothing else would.
    #[test]
    fn the_stray_turn_stop_is_routed_from_its_event() {
        let main = include_str!("../main.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let calls: Vec<usize> = main.match_indices(".stray_turn(").map(|(i, _)| i).collect();
        assert_eq!(calls.len(), 1, "stray_turn has exactly one caller in main.rs");
        assert!(main[calls[0]..].starts_with(".stray_turn(&session_id, &agent, epoch, Some(incarnation)).await"),
            "the spawned stop must retain the originating incarnation");
        let arm_start = main[..calls[0]]
            .rfind("SignalingEvent::")
            .expect("the call sits inside a match arm");
        assert!(
            main[arm_start..calls[0]].starts_with("SignalingEvent::StrayTurn {"),
            "stray_turn must be reached from the StrayTurn arm"
        );
        let fwd = main
            .find("ev @ (SignalingEvent::SessionCloseRequest")
            .expect("the control-event forwarder exists");
        assert!(
            main[fwd..fwd + 400].contains("SignalingEvent::StrayTurn { .. }"),
            "StrayTurn is forwarded to the control worker"
        );
    }

    /// #216 A2: the stub's `hands` with a LIVE control channel (so an
    /// interrupt can be queued — the stub's is closed) and a kill receiver,
    /// the session paused and stray `7` of hands in flight.
    async fn paused_stray_setup() -> (
        Arc<AppState>,
        Storage,
        tokio::sync::mpsc::Receiver<crate::agents::protocol::ControlRequest>,
        tokio::sync::oneshot::Receiver<()>,
        Arc<crate::agents::incarnation::Incarnation>,
        Arc<crate::core::activity::ActivityTracker>,
        tempfile::TempDir,
    ) {
        let (state, storage, tmp) = state_with_stub().await;
        let (ctx, crx) = tokio::sync::mpsc::channel(4);
        let (ktx, krx) = tokio::sync::oneshot::channel();
        let (itx, _irx) = tokio::sync::mpsc::channel(4);
        let (_etx, erx) = tokio::sync::mpsc::channel(1);
        let (incarnation, activity) = {
            let mut sessions = state.sessions.lock().await;
            let h = sessions.get_mut("s1").unwrap();
            h.participants[0].handle = crate::agents::AgentHandle::from_parts("hands".into(), "s1", erx, itx, ctx, ktx);
            h.participants[0].turn_epoch = Some(Arc::new(std::sync::atomic::AtomicU64::new(15)));
            h.activity.set_paused(true);
            h.activity.stray_started("hands", 7);
            (h.participants[0].handle.incarnation(), Arc::clone(&h.activity))
        };
        (Arc::new(state), storage, crx, krx, incarnation, activity, tmp)
    }

    async fn said(storage: &Storage, what: &str) -> bool {
        storage.messages_for_session("s1", None).await.unwrap().iter().any(|m| m.content.contains(what))
    }

    /// #216 A2: a turn a runtime started by itself while the session is
    /// paused is interrupted whoever holds the ring (nobody here), confirmed
    /// by that same stray's end; one that ignores the interrupt, or cannot be
    /// sent it, ends the runtime and fences the stale session; a Resume or a
    /// successor stray before the interrupt leaves it alone.
    #[tokio::test]
    async fn a_paused_stray_is_interrupted_and_ended_if_it_does_not_stop() {
        for case in ["honoured", "ignored", "unqueueable", "resumed", "successor"] {
            let (state, storage, mut crx, mut krx, incarnation, activity, _tmp) = paused_stray_setup().await;
            match case {
                "resumed" => activity.set_paused(false),
                "successor" => { activity.stray_ended("hands", 7); activity.stray_started("hands", 8); }
                _ => {}
            }
            if case == "unqueueable" {
                // A full control channel: the interrupt cannot be queued.
                let h = state.sessions.lock().await;
                for _ in 0..4 { let _ = h["s1"].participants[0].handle.control_tx.try_send(crate::agents::protocol::ControlRequest::interrupt("fill")); }
            }
            let task = tokio::spawn({
                let state = Arc::clone(&state);
                let incarnation = Arc::clone(&incarnation);
                async move { state.paused_stray_turn("s1", "hands", 15, 7, incarnation).await }
            });
            if case == "honoured" {
                assert!(crx.recv().await.is_some(), "the interrupt is queued");
                activity.stray_ended("hands", 7);
            }
            tokio::time::timeout(std::time::Duration::from_secs(5), task).await.expect("bounded").unwrap();
            let killed = krx.try_recv().is_ok();
            let fenced = activity.respawn_fenced();
            let told = said(&storage, "did not stop when asked").await;
            match case {
                "honoured" => assert!(!killed && !fenced && !told, "{case}"),
                "ignored" | "unqueueable" => {
                    assert!(killed && fenced && told, "{case}: killed={killed} fenced={fenced} told={told}");
                    assert_eq!(activity.stray_in_flight("hands"), None, "{case}");
                }
                _ => {
                    assert!(!killed && !fenced && !told, "{case}");
                    assert!(crx.try_recv().is_err(), "{case}: no interrupt");
                }
            }
        }
    }

    /// #216 A2 (the second occurrence): a Pause landing while a stray turn is
    /// already running waits for that stray like a dealt turn — honoured when
    /// it ends, the kill when it does not — where before it read "honoured"
    /// at once.
    #[tokio::test]
    async fn a_pause_during_a_running_stray_waits_for_it_and_kills_it_if_it_runs_on() {
        for ends in [true, false] {
            let (state, storage, _tmp) = state_with_stub().await;
            let activity = Arc::clone(&state.sessions.lock().await["s1"].activity);
            activity.stray_started("hands", 3);
            activity.begin_pause_stop();
            activity.set_cancelling(true);
            activity.set_paused(true);
            if ends {
                let a = Arc::clone(&activity);
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    a.stray_ended("hands", 3);
                });
            }
            let t = ticket(&state, "s1").await;
            state.interrupt_then_escalate("s1", "2026-12-15T10:00:00Z", 0, false, None, t).await;
            let rows = storage.list_cancel_events(Some("s1")).await.unwrap();
            assert_eq!(rows[0].outcome, if ends { "honored" } else { "sigkill" }, "ends={ends}");
            assert!(!activity.is_cancelling() || !ends, "settled once the stray ended");
        }
    }

    /// #216 (EYES 6ec6fcd7): the process stop happens BEFORE the cancel's
    /// bookkeeping — with the database's writer held by someone else, an
    /// unguarded runtime is already stopped while the escalation still waits
    /// to write its cancel row; and the session reads as stopping, not
    /// Paused, until the stop is done.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_pause_stops_an_unguarded_runtime_before_its_bookkeeping() {
        let sid = format!("s-pause-writer-{}", std::process::id());
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(&dir.path().join("t.db")).await.unwrap();
        storage.create_session(&sid, "t", None).await.unwrap();
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        let server = crate::signaling::start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let state = Arc::new(AppState::new(crate::paths::Paths::for_data_dir(dir.path().to_path_buf()), storage.clone(), server).await);
        let (handle, _stdin) = crate::core::session::stub_session_for_tests(&sid, &bridge).await;
        let activity = Arc::clone(&handle.activity);
        state.sessions.lock().await.insert(sid.clone(), handle);
        activity.prompt_gate.set_gated("hands", true);
        let out = dir.path().join("ticks");
        let mut runtime = crate::agents::spawn::spawn_ticker(&out);
        crate::agents::spawn::register_group(&sid, "hands", runtime.id());
        let _reap = crate::agents::spawn::ReapGroup(runtime.id());
        let ticks = || std::fs::read_to_string(&out).map(|s| s.lines().count()).unwrap_or(0);
        activity.begin_pause_stop();
        activity.set_cancelling(true);
        activity.set_paused(true);
        assert!(activity.is_cancelling(), "nobody busy, yet the stop is owed: still stopping");
        // Someone else holds the database's writer.
        let mut writer = storage.pool().acquire().await.unwrap();
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *writer).await.unwrap();
        let t = ticket(&state, &sid).await;
        let task = tokio::spawn({
            let state = Arc::clone(&state);
            let sid = sid.clone();
            async move { state.interrupt_then_escalate(&sid, "2026-12-15T10:00:00Z", 0, false, None, t).await }
        });
        // The stop settles while the writer is held: waited for, bounded,
        // rather than assumed done after a fixed time (#233: a slow runner).
        let settled = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while activity.is_cancelling() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(settled.is_ok(), "settled to Paused once stopped, the writer still held");
        // The stop is a signal: wait, bounded, until the ticker really reads
        // as stopped before taking the first count, so a tick in flight
        // when the signal was sent cannot land after it (#237's family: a
        // slow runner).
        let stat = || {
            let out = std::process::Command::new("ps").args(["-o", "stat=", "-p", &runtime.id().to_string()]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let stopped = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while !crate::agents::spawn::fixture_group_reads_stopped(runtime.id()) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(stopped.is_ok(), "the runtime reads as stopped: {}", stat());
        let at = ticks();
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(ticks(), at, "stopped while the writer is still held");
        assert!(!task.is_finished(), "the bookkeeping is what waits");
        sqlx::query("COMMIT").execute(&mut *writer).await.unwrap();
        drop(writer);
        task.await.unwrap();
        activity.set_paused(false);
        unsafe { libc::kill(-(runtime.id() as i32), libc::SIGKILL); }
        let _ = runtime.wait();
        crate::agents::spawn::unregister_group(&sid, "hands", runtime.id());
    }

    /// #216 (EYES 89e0f230): a Pause whose interrupt is IGNORED ends the
    /// runtime it interrupted before its bookkeeping — with the database's
    /// writer held by someone else — and the session reads as stopping until
    /// the owner confirms the exit; a Resume, or a newer Pause, during the
    /// wait leaves the runtime alone, and the older Pause cannot settle the
    /// newer one.
    #[tokio::test]
    async fn a_pause_that_times_out_ends_only_its_own_runtime_before_its_bookkeeping() {
        for case in ["ignored", "resumed", "newer"] {
            let sid = format!("s-pause-timeout-{case}-{}", std::process::id());
            let dir = tempfile::tempdir().unwrap();
            let storage = Storage::open(&dir.path().join("t.db")).await.unwrap();
            storage.create_session(&sid, "t", None).await.unwrap();
            let bridge = SignalingBridge::new();
            bridge.set_storage(storage.clone()).await;
            let server = crate::signaling::start_signaling_server(Arc::clone(&bridge)).await.unwrap();
            let state = Arc::new(AppState::new(crate::paths::Paths::for_data_dir(dir.path().to_path_buf()), storage.clone(), server).await);
            let (mut handle, _stdin) = crate::core::session::stub_session_for_tests(&sid, &bridge).await;
            let (ctx, _crx) = tokio::sync::mpsc::channel(4);
            let (ktx, mut krx) = tokio::sync::oneshot::channel();
            let (itx, _irx) = tokio::sync::mpsc::channel(4);
            let (_etx, erx) = tokio::sync::mpsc::channel(1);
            let (receipt, observer) = tokio::sync::watch::channel(None);
            handle.participants[0].handle =
                crate::agents::AgentHandle::from_parts("hands".into(), sid.as_str(), erx, itx, ctx, ktx).with_stop_observer(observer);
            let activity = Arc::clone(&handle.activity);
            state.sessions.lock().await.insert(sid.clone(), handle);
            // Under the newer Pause, an unguarded runtime whose process cannot
            // be stopped (simulated): only its own Pause may end it
            // (EYES 1818f988).
            let (_owner, mut owner_end) = {
                let (ktx, krx) = tokio::sync::oneshot::channel::<()>();
                let owner = crate::agents::AgentHandle::from_parts(
                    "eyes".into(), sid.as_str(), tokio::sync::mpsc::channel(1).1, tokio::sync::mpsc::channel(1).0,
                    tokio::sync::mpsc::channel(1).0, ktx,
                );
                if case == "newer" {
                    activity.prompt_gate.set_gated("eyes", true);
                    crate::agents::spawn::simulate_no_stop(&sid, "eyes");
                    crate::agents::spawn::register_owned_group(&sid, "eyes", 4_000_201, Some(owner.stop_control()));
                }
                (owner, krx)
            };
            // Its turn never honours the interrupt.
            activity.set_busy_slug("hands", true);
            activity.begin_pause_stop();
            activity.set_cancelling(true);
            activity.set_paused(true);
            let mut writer = storage.pool().acquire().await.unwrap();
            sqlx::query("BEGIN IMMEDIATE").execute(&mut *writer).await.unwrap();
            let t = ticket(&state, &sid).await;
            let task = tokio::spawn({
                let state = Arc::clone(&state);
                let sid = sid.clone();
                async move { state.interrupt_then_escalate(&sid, "2026-12-15T10:00:00Z", 0, false, None, t).await }
            });
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            match case {
                "resumed" => activity.set_paused(false),
                "newer" => {
                    activity.set_paused(false);
                    activity.begin_pause_stop();
                    activity.set_cancelling(true);
                    activity.set_paused(true);
                }
                _ => {}
            }
            let waited = tokio::time::Instant::now() + std::time::Duration::from_secs(4);
            let mut killed = false;
            while tokio::time::Instant::now() < waited {
                if krx.try_recv().is_ok() {
                    killed = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert_eq!(killed, case == "ignored", "{case}");
            assert!(!task.is_finished(), "{case}: the bookkeeping still waits for the writer");
            if case == "ignored" {
                assert!(activity.respawn_fenced(), "the stale session is fenced");
                // Its pump saw the exit; the owner has not confirmed it yet.
                activity.set_busy_slug("hands", false);
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                assert!(activity.is_cancelling(), "stopping until the exit is confirmed");
                receipt.send_replace(Some(Ok(())));
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                assert!(!activity.is_cancelling(), "settled to Paused once confirmed, writer still held");
            } else {
                assert!(!activity.respawn_fenced(), "{case}");
            }
            sqlx::query("COMMIT").execute(&mut *writer).await.unwrap();
            drop(writer);
            tokio::time::timeout(std::time::Duration::from_secs(10), task).await.expect("bounded").unwrap();
            if case == "newer" {
                activity.set_busy_slug("hands", false);
                assert!(activity.is_cancelling(), "the newer Pause's stop is still owed");
                assert!(owner_end.try_recv().is_err(), "the older Pause stops or ends nothing under the newer one");
                assert!(!activity.respawn_fenced());
            }
            let rows = storage.messages_for_session(&sid, None).await.unwrap();
            assert!(!rows.iter().any(|m| m.content.contains("could not confirm")), "{case}");
            activity.set_paused(false);
            if case == "newer" {
                crate::agents::spawn::unregister_group(&sid, "eyes", 4_000_201);
            }
        }
    }

    /// #216 (EYES 8ab2bcc6), through the PUBLIC Pause path: with the
    /// database's writer held by someone else, the interrupt still goes out
    /// at once — the press notice waits, not the stop; and a worker deferred
    /// by an atomic operation, starting after a Resume or a newer Pause,
    /// interrupts, ends, records and releases nothing of them.
    #[tokio::test]
    async fn the_public_pause_interrupts_before_its_notice_and_an_old_worker_touches_nothing_newer() {
        for case in ["writer", "resumed", "newer"] {
            let sid = format!("s-public-pause-{case}-{}", std::process::id());
            let dir = tempfile::tempdir().unwrap();
            let storage = Storage::open(&dir.path().join("t.db")).await.unwrap();
            storage.create_session(&sid, "t", None).await.unwrap();
            let bridge = SignalingBridge::new();
            bridge.set_storage(storage.clone()).await;
            let server = crate::signaling::start_signaling_server(Arc::clone(&bridge)).await.unwrap();
            let state = Arc::new(AppState::new(crate::paths::Paths::for_data_dir(dir.path().to_path_buf()), storage.clone(), server).await);
            let (mut handle, _stdin) = crate::core::session::stub_session_for_tests(&sid, &bridge).await;
            let (ctx, mut crx) = tokio::sync::mpsc::channel(4);
            let (ktx, mut krx) = tokio::sync::oneshot::channel();
            let (itx, _irx) = tokio::sync::mpsc::channel(4);
            let (_etx, erx) = tokio::sync::mpsc::channel(1);
            handle.participants[0].handle = crate::agents::AgentHandle::from_parts("hands".into(), sid.as_str(), erx, itx, ctx, ktx);
            // hands is mid-turn: the press has a snapshot, so a notice to write.
            let liveness = crate::core::watchdog::AgentLiveness::new();
            liveness.turn_opened();
            handle.liveness = vec![("hands".into(), Arc::downgrade(&liveness))];
            let activity = Arc::clone(&handle.activity);
            let atomic = Arc::clone(&handle.in_atomic_tool);
            state.sessions.lock().await.insert(sid.clone(), handle);
            activity.set_busy_slug("hands", true);
            if case == "writer" {
                let mut writer = storage.pool().acquire().await.unwrap();
                sqlx::query("BEGIN IMMEDIATE").execute(&mut *writer).await.unwrap();
                let press = tokio::spawn({
                    let state = Arc::clone(&state);
                    let sid = sid.clone();
                    async move { state.cancel_and_escalate(&sid, "2026-12-15T11:00:00Z".into()).await }
                });
                let interrupt = tokio::time::timeout(std::time::Duration::from_secs(1), crx.recv()).await;
                assert!(matches!(interrupt, Ok(Some(_))), "interrupted while the writer is held");
                assert!(!press.is_finished(), "the press notice is what waits");
                activity.set_busy_slug("hands", false);
                sqlx::query("COMMIT").execute(&mut *writer).await.unwrap();
                drop(writer);
                tokio::time::timeout(std::time::Duration::from_secs(10), press).await.expect("bounded").unwrap().unwrap();
                activity.set_paused(false);
                continue;
            }
            let atomic_hold = atomic.hold();
            state.cancel_and_escalate(&sid, "2026-12-15T11:00:00Z".into()).await.unwrap();
            activity.set_paused(false);
            if case == "newer" {
                activity.begin_pause_stop();
                activity.set_cancelling(true);
                activity.set_paused(true);
            }
            drop(atomic_hold);
            tokio::time::sleep(INTERRUPT_ESCALATION + std::time::Duration::from_millis(600)).await;
            assert!(crx.try_recv().is_err(), "{case}: the old worker interrupts nothing");
            assert!(krx.try_recv().is_err(), "{case}: and ends nothing");
            assert!(storage.list_cancel_events(Some(&sid)).await.unwrap().is_empty(), "{case}: nor records an escalation");
            if case == "newer" {
                assert!(activity.is_paused(), "the newer Pause stands");
                activity.set_busy_slug("hands", false);
                assert!(activity.is_cancelling(), "its own stop is still owed");
            }
            activity.set_paused(false);
        }
    }

    /// #199 (EYES, plan review): the Pause's record is written AFTER its
    /// interrupt — with the database's writer held, the interrupt goes out
    /// and no row exists yet; once the writer is free the row is there.
    #[tokio::test]
    async fn the_pause_record_waits_for_the_writer_and_the_interrupt_does_not() {
        let sid = format!("s-pause-record-writer-{}", std::process::id());
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(&dir.path().join("t.db")).await.unwrap();
        storage.create_session(&sid, "t", None).await.unwrap();
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        let server = crate::signaling::start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let state = Arc::new(AppState::new(crate::paths::Paths::for_data_dir(dir.path().to_path_buf()), storage.clone(), server).await);
        let (mut handle, _stdin) = crate::core::session::stub_session_for_tests(&sid, &bridge).await;
        let (ctx, mut crx) = tokio::sync::mpsc::channel(4);
        let (ktx, _krx) = tokio::sync::oneshot::channel();
        let (itx, _irx) = tokio::sync::mpsc::channel(4);
        let (_etx, erx) = tokio::sync::mpsc::channel(1);
        handle.participants[0].handle = crate::agents::AgentHandle::from_parts("hands".into(), sid.as_str(), erx, itx, ctx, ktx);
        let activity = Arc::clone(&handle.activity);
        state.sessions.lock().await.insert(sid.clone(), handle);
        activity.set_busy_slug("hands", true);
        let mut writer = storage.pool().acquire().await.unwrap();
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *writer).await.unwrap();
        let press = tokio::spawn({
            let state = Arc::clone(&state);
            let sid = sid.clone();
            async move { state.cancel_and_escalate(&sid, "2026-12-19T15:00:00Z".into()).await }
        });
        let interrupt = tokio::time::timeout(std::time::Duration::from_secs(1), crx.recv()).await;
        assert!(matches!(interrupt, Ok(Some(_))), "interrupted while the writer is held");
        assert!(!press.is_finished(), "the record is what waits");
        activity.set_busy_slug("hands", false);
        sqlx::query("COMMIT").execute(&mut *writer).await.unwrap();
        drop(writer);
        tokio::time::timeout(std::time::Duration::from_secs(10), press).await.expect("bounded").unwrap().unwrap();
        assert!(storage.pause_of(&sid).await.unwrap().is_some(), "stored once the writer was free");
        activity.set_paused(false);
    }

    /// #199 (EYES 581d89c4): a release whose delete waits for a held writer
    /// in one session holds no lock another session's Pause needs — that
    /// Pause's interrupt goes out at once.
    #[tokio::test]
    async fn a_release_waiting_for_the_writer_does_not_delay_another_sessions_pause() {
        let a = format!("s-pause-owed-a-{}", std::process::id());
        let b = format!("s-pause-owed-b-{}", std::process::id());
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(&dir.path().join("t.db")).await.unwrap();
        storage.create_session(&a, "t", None).await.unwrap();
        storage.create_session(&b, "t", None).await.unwrap();
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        let server = crate::signaling::start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let state = Arc::new(AppState::new(crate::paths::Paths::for_data_dir(dir.path().to_path_buf()), storage.clone(), server).await);
        // Session A: a stored Pause, released, its delete owed.
        let (handle_a, _stdin_a) = crate::core::session::stub_session_for_tests(&a, &bridge).await;
        let activity_a = Arc::clone(&handle_a.activity);
        state.sessions.lock().await.insert(a.clone(), handle_a);
        let stamp = state.pause_records.stamp(&a, activity_a.latch_pause(), &activity_a);
        state.pause_records.record(&storage, &a, &stamp, &crate::storage::PausedBy::User).await;
        // Session B: live, mid-turn, about to be paused.
        let (mut handle_b, _stdin_b) = crate::core::session::stub_session_for_tests(&b, &bridge).await;
        let (ctx, mut crx) = tokio::sync::mpsc::channel(4);
        let (ktx, _krx) = tokio::sync::oneshot::channel();
        let (itx, _irx) = tokio::sync::mpsc::channel(4);
        let (_etx, erx) = tokio::sync::mpsc::channel(1);
        handle_b.participants[0].handle = crate::agents::AgentHandle::from_parts("hands".into(), b.as_str(), erx, itx, ctx, ktx);
        let activity_b = Arc::clone(&handle_b.activity);
        state.sessions.lock().await.insert(b.clone(), handle_b);
        activity_b.set_busy_slug("hands", true);
        let mut writer = storage.pool().acquire().await.unwrap();
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *writer).await.unwrap();
        // A's Resume: its release waits for the writer before any lock is taken.
        let settle = tokio::spawn({
            let state = Arc::clone(&state);
            let a = a.clone();
            async move { state.resume_session(&a).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!settle.is_finished(), "A's delete waits for the writer");
        let press = tokio::spawn({
            let state = Arc::clone(&state);
            let b = b.clone();
            async move { state.cancel_and_escalate(&b, "2026-12-19T15:30:00Z".into()).await }
        });
        let interrupt = tokio::time::timeout(std::time::Duration::from_secs(1), crx.recv()).await;
        assert!(matches!(interrupt, Ok(Some(_))), "B is interrupted while A's delete waits");
        activity_b.set_busy_slug("hands", false);
        sqlx::query("COMMIT").execute(&mut *writer).await.unwrap();
        drop(writer);
        tokio::time::timeout(std::time::Duration::from_secs(10), settle).await.expect("bounded").unwrap().unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), press).await.expect("bounded").unwrap().unwrap();
        assert_eq!(storage.pause_of(&a).await.unwrap(), None, "A's released Pause is deleted");
        assert!(!activity_a.is_paused(), "and A is resumed");
        assert!(storage.pause_of(&b).await.unwrap().is_some(), "B's Pause is stored");
        activity_b.set_paused(false);
    }

    /// #199 (EYES 04c25118): a Send cancelled after its release deleted the
    /// stored row and before the latch was lowered — here it waits on a
    /// respawn that never finishes — puts the row back: a relaunch still
    /// finds the Pause the session never left.
    #[tokio::test]
    async fn a_send_cancelled_before_the_latch_puts_the_stored_pause_back() {
        let (state, storage, _tmp) = state_with_stub().await;
        let state = Arc::new(state);
        let spawning = Arc::new(tokio::sync::Notify::new());
        state.set_session_starter(Arc::new({
            let spawning = Arc::clone(&spawning);
            move |_| {
                spawning.notify_one();
                Box::pin(std::future::pending())
            }
        }));
        // The stub's stdin is closed: the handle reads stale, so the Send
        // respawns before it lowers the latch.
        let activity = Arc::clone(&state.sessions.lock().await["s1"].activity);
        assert!(state.sessions.lock().await["s1"].is_stale());
        let stamp = state.pause_records.stamp("s1", activity.latch_pause(), &activity);
        state.pause_records.record(&storage, "s1", &stamp, &crate::storage::PausedBy::User).await;
        let before = storage.pause_of("s1").await.unwrap().expect("stored");
        let send = tokio::spawn({
            let state = Arc::clone(&state);
            async move { state.broadcast("s1", "steer", Authored::ByUser).await }
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), spawning.notified()).await.expect("the Send reached the respawn");
        assert_eq!(storage.pause_of("s1").await.unwrap(), None, "the row went before the latch");
        send.abort();
        let _ = send.await;
        // The restore runs on its own task, under the session's serial lock:
        // the next release of the session waits for it.
        let restored = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(row) = storage.pause_of("s1").await.unwrap() {
                    break row;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the row is put back");
        assert_eq!(restored, before);
        assert!(activity.is_paused(), "the latch was never lowered");
    }

    /// #199: a session whose Pause is stored and that is not running (a
    /// relaunch left it dormant) is not started by a view, a boot pass or a
    /// temporary halt's wake; a start on someone's behalf is refused; only a
    /// release starts it — and a start that comes up while a row is stored
    /// comes up paused, its ring told.
    #[tokio::test]
    async fn a_stored_pause_keeps_a_dormant_session_down_until_a_release() {
        let (state, storage, _tmp) = state_with_stub().await;
        let bridge = Arc::clone(&state.bridge);
        let starts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        // The stub's inputs are kept: a runtime whose input is gone is stale.
        let inputs = Arc::new(std::sync::Mutex::new(Vec::new()));
        state.set_session_starter(Arc::new({
            let (starts, bridge, inputs) = (Arc::clone(&starts), Arc::clone(&bridge), Arc::clone(&inputs));
            move |sid| {
                starts.fetch_add(1, Ordering::SeqCst);
                let (bridge, inputs) = (Arc::clone(&bridge), Arc::clone(&inputs));
                Box::pin(async move {
                    // As the real spawn does, before anything can deal.
                    let (handle, input) = crate::core::session::stub_session_for_tests(&sid, &bridge).await;
                    inputs.lock().unwrap().push(input);
                    let storage = bridge.storage_handle().await.unwrap();
                    crate::core::pause_record::seed_stored_pause(&storage, &sid, &handle.activity, None).await;
                    Ok(handle)
                })
            }
        }));
        // Dormant, with a stored Pause and an overdue temporary halt.
        state.sessions.lock().await.remove("s1");
        storage.record_pause("s1", &crate::storage::PausedBy::User, "at_rest").await.unwrap();
        sqlx::query("UPDATE sessions SET halt_wake_at = '2026-12-01T00:00:00Z' WHERE id = 's1'")
            .execute(storage.pool())
            .await
            .unwrap();
        state.ensure_session_started("s1").await.unwrap();
        state.respawn_temporarily_halted_sessions().await;
        state.respawn_watching_controllers().await;
        assert_eq!(starts.load(Ordering::SeqCst), 0, "nothing started");
        assert!(!state.sessions.lock().await.contains_key("s1"));
        let recheck = || -> futures::future::BoxFuture<'static, Result<()>> { Box::pin(async { Ok(()) }) };
        let refused = state.ensure_session_started_rechecked("s1", &recheck).await.unwrap_err();
        assert!(refused.to_string().contains("explicit Resume"), "{refused}");
        assert_eq!(starts.load(Ordering::SeqCst), 0);
        // The condition pass's own check refuses it before anything is owed.
        let held = state.bridge.dormant_start_still_owed(&storage, "s1", &[]).await.unwrap_err();
        assert!(held.to_string().contains("paused (stored)"), "{held}");
        // A release's start, with the row still there (one given up put it
        // back): it comes up, and paused.
        let started = state.ensure_session_started_inner("s1", None, true, None, None, SessionStart::Explicit).await.unwrap();
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        let activity = Arc::clone(&state.sessions.lock().await["s1"].activity);
        assert!(activity.is_paused(), "seeded from the stored Pause");
        // Its receipt names the runtime it inserted (#234); a second start
        // finds that runtime running and hands back none.
        assert!(Arc::ptr_eq(started.expect("a receipt").tracker(), &activity));
        assert!(state.ensure_session_started_inner("s1", None, true, None, None, SessionStart::Explicit).await.unwrap().is_none());
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        activity.set_paused(false);
        inputs.lock().unwrap().clear();
    }

    /// #199 (EYES, C3 review): the real spawn seeds a stored Pause BEFORE
    /// the tracker is registered with the bridge and before the ring exists,
    /// and tells the new ring as its first command.
    #[test]
    fn the_spawn_seeds_a_stored_pause_before_the_tracker_and_the_ring_are_reachable() {
        let src = include_str!("session.rs");
        let body = &src[src.find("async fn spawn_session_handle(").unwrap()..];
        let seed = body.find("seed_stored_pause(").expect("the spawn seeds a stored Pause");
        let register = body.find(".register_session_activity_seeded(").unwrap();
        let ring = body.find("spawn_ring(deps, &bridge, &session.id, stored_pause)").expect("the ring is told at its construction");
        let tracker = body.find("ActivityTracker::new(").unwrap();
        assert!(tracker < seed && seed < register && register < ring, "seed after the tracker, before its registration and the ring");
        // A paused spawn does not boot: the primer goes past the ring.
        let no_boot = body.find("let is_first_spawn = is_first_spawn && !stored_pause;").expect("a paused spawn does not boot");
        for later in ["AtomicBool::new(is_first_spawn)", "seed_orienting(is_first_spawn", "boots: is_first_spawn,", "ring_kick.filter(|_| is_first_spawn)"] {
            assert!(no_boot < body.find(later).unwrap(), "{later} reads the paused-aware flag");
        }
        // The ring's Pause is queued before the ring runs and before the
        // bridge can reach its sender.
        let ring_fn = &src[src.find("async fn spawn_ring(").unwrap()..];
        let pause = ring_fn.find("SequencerCommand::Pause").unwrap();
        assert!(pause < ring_fn.find("tokio::spawn").unwrap() && pause < ring_fn.find(".register_session_sequencer(").unwrap());
    }


    /// #199: a Pause a previous run stored is one this run's release must
    /// delete — `AppState::new` reads them.
    #[tokio::test]
    async fn a_pause_stored_by_a_previous_run_is_deleted_by_this_runs_release() {
        let storage = Storage::memory().await.unwrap();
        storage.create_session("s1", "t", None).await.unwrap();
        storage.record_pause("s1", &crate::storage::PausedBy::User, "at_rest").await.unwrap();
        assert_eq!(storage.carry_pauses_at_boot().await.unwrap(), 1);
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        let server = crate::signaling::start_signaling_server(Arc::clone(&bridge)).await.unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let state = AppState::new(crate::paths::Paths::for_data_dir(tmp.path().to_path_buf()), storage.clone(), server).await;
        let release = state.pause_records.begin_release(&storage, "s1").await.unwrap();
        assert!(release.deleted_a_row());
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
        drop(release); // never lowered: the row goes back
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while storage.pause_of("s1").await.unwrap().is_none() {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("restored");
        assert!(storage.pause_of("s1").await.unwrap().unwrap().carried, "restored as it was, carried");
    }

    /// #216 (EYES 39573ed7): a stale session whose runtime a Pause ended is
    /// not respawned by a plain start (a view, a tray answer) while paused;
    /// Resume clears the fence.
    #[tokio::test]
    async fn a_runtime_the_pause_ended_is_not_respawned_before_resume() {
        let (state, _storage, _tmp) = state_with_stub().await;
        let starts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        state.set_session_starter(Arc::new({
            let starts = Arc::clone(&starts);
            move |_| {
                starts.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { anyhow::bail!("not in this test") })
            }
        }));
        // The stub's stdin is closed: its handle reads stale, as a runtime the
        // Pause ended does.
        let activity = Arc::clone(&state.sessions.lock().await["s1"].activity);
        assert!(state.sessions.lock().await["s1"].is_stale());
        activity.set_paused(true);
        activity.fence_respawn();
        state.ensure_session_started("s1").await.unwrap();
        assert_eq!(starts.load(Ordering::SeqCst), 0, "fenced: nothing spawned");
        activity.fence_respawn();
        activity.set_paused(true);
        activity.set_paused(false);
        assert!(!activity.respawn_fenced(), "Resume clears the fence");
        state.ensure_session_started("s1").await.unwrap_err();
        assert_eq!(starts.load(Ordering::SeqCst), 1, "unfenced: the stale session respawns as before");
    }

    /// D3: the stub's one agent, `hands`, with its epoch cell at `cell` and —
    /// when `eyes_busy` — `eyes` holding the ring. Returns hands' interrupt
    /// stamp, which reads `NO_INTERRUPT_EPOCH` until something stops it.
    async fn stray_setup(
        cell: u64,
        eyes_busy: bool,
    ) -> (
        Arc<AppState>,
        Storage,
        Arc<std::sync::atomic::AtomicU64>,
        tempfile::TempDir,
    ) {
        let (state, storage, tmp) = state_with_stub().await;
        let stamp = {
            let mut sessions = state.sessions.lock().await;
            let h = sessions.get_mut("s1").unwrap();
            h.participants[0].turn_epoch = Some(Arc::new(std::sync::atomic::AtomicU64::new(cell)));
            if eyes_busy {
                h.activity.set_busy_slug("eyes", true);
            }
            h.participants[0].handle.interrupted_epoch()
        };
        (Arc::new(state), storage, stamp, tmp)
    }

    async fn said_stopped(storage: &Storage) -> bool {
        storage
            .messages_for_session("s1", None)
            .await
            .unwrap()
            .iter()
            .any(|m| m.content.contains("hands started a turn on its own while eyes held the turn"))
    }

    #[tokio::test]
    async fn queued_interrupts_reject_a_retired_or_different_incarnation() {
        for retired in [false, true] {
            let (state, storage, stamp, _tmp) = stray_setup(15, true).await;
            let old = crate::agents::incarnation::Incarnation::new();
            if retired { old.retire().await; }
            // Even an active but different incarnation must not target the
            // installed handle just because its slug and epoch match.
            state.halt_declared("s1", "hands", Some(old.clone()), true, false).await;
            let _atomic_hold = state.sessions.lock().await["s1"].in_atomic_tool.hold();
            tokio::time::timeout(std::time::Duration::from_millis(100), state.stray_turn("s1", "hands", 15, Some(old)))
                .await.expect("a stale callback must not wait on the replacement's atomic tool");
            assert_eq!(stamp.load(Ordering::Acquire), crate::agents::NO_INTERRUPT_EPOCH);
            assert!(!said_stopped(&storage).await);
            let current = state.sessions.lock().await.get("s1").unwrap().participants[0].handle.incarnation();
            state.halt_declared("s1", "hands", Some(current), true, false).await;
            assert_eq!(stamp.load(Ordering::Acquire), 15, "a matching live incarnation still interrupts");
        }
    }

    /// Feedback #139: the self-interrupt names the halt it follows — a
    /// TEMPORARY halt sends `halt-temporary` (a Codex driver then keeps the
    /// declarer's running commands: the external job its halt waits on), a
    /// plain one `halt-self-declared`, as before.
    #[tokio::test]
    async fn a_temporary_halt_interrupts_with_its_own_reason() {
        let (state, _storage, _tmp) = state_with_stub().await;
        let (control_tx, mut control_rx) = tokio::sync::mpsc::channel(4);
        {
            let mut sessions = state.sessions.lock().await;
            let handle = sessions.get_mut("s1").unwrap();
            let (_event_tx, event_rx) = tokio::sync::mpsc::channel(1);
            let (input_tx, _input_rx) = tokio::sync::mpsc::channel(1);
            let (kill_tx, _kill_rx) = tokio::sync::oneshot::channel();
            handle.participants[0].handle = crate::agents::AgentHandle::from_parts("hands".into(), "s1", event_rx, input_tx, control_tx, kill_tx);
        }
        state.halt_declared("s1", "hands", None, true, true).await;
        assert_eq!(control_rx.try_recv().unwrap().request_id, crate::agents::protocol::TEMPORARY_HALT_INTERRUPT);
        state.halt_declared("s1", "hands", None, true, false).await;
        assert_eq!(control_rx.try_recv().unwrap().request_id, "halt-self-declared");
    }

    #[tokio::test]
    async fn replacing_the_roster_explains_only_the_turns_it_stops() {
        use crate::core::session::stub_session_for_tests;
        for (stale, busy, stray, interrupted, expected) in [
            (false, true, false, false, Some("restart this session’s agents after a configuration change")),
            (false, false, false, false, None),
            (true, true, false, false, Some("replacing this session’s stale runtime")),
            (true, false, true, false, Some("replacing this session’s stale runtime")),
            (true, false, false, false, None),
            (true, true, false, true, Some("the session was paused")),
        ] {
            let (mut state, storage, tmp) = state_with_stub().await;
            state.storage = storage.with_handoff_dir(tmp.path().join("handoffs"));
            let (mut handle, _input) = stub_session_for_tests("s1", &state.bridge).await;
            let agent = &mut handle.participants[0];
            agent.turn_epoch = Some(Arc::new(std::sync::atomic::AtomicU64::new(7)));
            if interrupted {
                agent.handle.interrupted_epoch().store(7, Ordering::Release);
                state.storage.note_turn_cut("s1", "hands", TurnCut::Pause);
            }
            handle.activity.set_busy_slug("hands", busy);
            if stray {
                handle.activity.stray_started("hands", 7);
            }
            if stale {
                // A dead peer makes the whole roster stale. Even a lingering
                // busy bit for that peer does not make this kill its cause.
                let (mut other, input) = stub_session_for_tests("s1", &state.bridge).await;
                drop(input);
                let mut peer = other.participants.remove(0);
                peer.slug = "peer".into();
                handle.participants.push(peer);
                handle.activity.stray_started("peer", 8);
            }
            assert_eq!(handle.is_stale(), stale);
            state.sessions.lock().await.insert("s1".into(), handle);
            let bridge = state.bridge.clone();
            state.set_session_starter(Arc::new(move |id| {
                let bridge = bridge.clone();
                Box::pin(async move { Ok(stub_session_for_tests(&id, &bridge).await.0) })
            }));
            if stale {
                state.ensure_session_started("s1").await.unwrap();
            } else {
                state.restart_session("s1").await.unwrap();
            }
            assert!(state.storage.turn_cuts("s1", "peer").is_empty());
            let cuts = state.storage.turn_cuts("s1", "hands");
            assert_eq!(cuts.len(), usize::from(expected.is_some()), "{cuts:?}");
            if let Some(reason) = expected {
                let page = crate::agents::turn_cut::text(&cuts).unwrap();
                assert!(page.contains(reason), "{page}");
                state.storage.settle_turn_cuts("s1", "hands", &cuts);
                assert!(state.storage.turn_cuts("s1", "hands").is_empty());
            }
        }
    }

    /// Every way bot-hq ends a turn notes why, and an interrupt that meets a
    /// participant at rest, or that could not be sent for a newer message or
    /// a stray turn, notes nothing: no turn ended by it.
    #[tokio::test]
    async fn an_interrupt_notes_why_it_ended_a_turn() {
        use TurnCut::*;
        for (case, busy, stray, sent, want) in [
            ("halt", true, false, true, Some(OwnHalt)),
            ("temporary halt", true, false, true, Some(OwnHalt)),
            ("halt", false, true, true, Some(OwnHalt)),
            ("halt", true, false, false, None),
            ("halt", false, false, true, None),
            ("bot-hq's halt", true, false, true, None),
            ("bot-hq's halt", false, false, true, None),
            ("bot-hq's halt", false, true, true, Some(HostHalt)),
            ("bot-hq's halt", false, true, false, None),
            ("pause", true, false, true, Some(Pause)),
            ("pause", true, false, false, Some(Pause)),
            ("pause", false, true, true, Some(PausedStray)),
            ("pause", false, false, true, None),
            ("message", true, false, true, Some(NewerMessage)),
            ("message", true, false, false, None),
            ("message", false, false, true, None),
            ("stray", false, true, true, Some(Stray)),
            ("stray", false, true, false, None),
            ("paused stray", false, true, true, Some(PausedStray)),
        ] {
            let label = format!("{case}, busy {busy}, stray {stray}, sent {sent}");
            let dir = tempfile::tempdir().unwrap();
            let storage = Storage::open(&dir.path().join("t.db")).await.unwrap();
            storage.create_session("s1", "t", None).await.unwrap();
            let bridge = SignalingBridge::new();
            bridge.set_storage(storage.clone()).await;
            let server = crate::signaling::start_signaling_server(Arc::clone(&bridge)).await.unwrap();
            let paths = crate::paths::Paths::for_data_dir(dir.path().to_path_buf());
            let state = Arc::new(AppState::new(paths, storage.clone(), server).await);
            let (mut handle, _stdin) = crate::core::session::stub_session_for_tests("s1", &bridge).await;
            let (ctx, crx) = tokio::sync::mpsc::channel(4);
            let (ktx, _krx) = tokio::sync::oneshot::channel();
            let (itx, _irx) = tokio::sync::mpsc::channel(4);
            let (_etx, erx) = tokio::sync::mpsc::channel(1);
            let agent = &mut handle.participants[0];
            agent.handle = crate::agents::AgentHandle::from_parts("hands".into(), "s1", erx, itx, ctx, ktx);
            agent.turn_epoch = Some(Arc::new(std::sync::atomic::AtomicU64::new(15)));
            let incarnation = agent.handle.incarnation();
            let activity = Arc::clone(&handle.activity);
            state.sessions.lock().await.insert("s1".into(), handle);
            let _crx = sent.then_some(crx); // dropped: the interrupt cannot be queued
            activity.set_busy_slug("hands", busy);
            if stray {
                activity.stray_started("hands", 7);
            }
            // The turn ends a moment after it was asked to.
            let ends = tokio::spawn({
                let activity = Arc::clone(&activity);
                async move {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                    activity.set_busy_slug("hands", false);
                    activity.stray_ended("hands", 7);
                }
            });
            match case {
                "halt" => state.halt_declared("s1", "hands", None, true, false).await,
                "bot-hq's halt" => state.halt_declared("s1", "hands", None, false, false).await,
                "temporary halt" => state.halt_declared("s1", "hands", None, true, true).await,
                "pause" => {
                    activity.set_paused(true);
                    let t = ticket(&state, "s1").await;
                    state.interrupt_then_escalate("s1", "2026-12-25T18:00:00Z", 0, false, None, t).await;
                }
                "message" => {
                    state.broadcast("s1", "something newer", Authored::ByUser).await.unwrap();
                }
                "stray" => {
                    activity.set_busy_slug("eyes", true);
                    state.stray_turn("s1", "hands", 15, None).await;
                }
                "paused stray" => {
                    activity.set_paused(true);
                    state.paused_stray_turn("s1", "hands", 15, 7, incarnation).await;
                }
                other => unreachable!("{other}"),
            }
            assert_eq!(storage.turn_cuts("s1", "hands"), want.into_iter().collect::<Vec<_>>(), "{label}");
            ends.await.unwrap();
            activity.set_paused(false);
        }
    }

    #[tokio::test]
    async fn a_persisted_host_halt_survives_retirement_but_its_interrupt_does_not() {
        let (state, storage, stamp, _tmp) = stray_setup(15, true).await;
        let old = crate::agents::incarnation::Incarnation::new();
        let mut events = state.bridge.subscribe();
        let (ring_tx, mut ring_rx) = tokio::sync::mpsc::channel(8);
        state.bridge.register_session_sequencer("s1".into(), ring_tx).await;
        let lease = old.enter().await.unwrap();
        state.bridge.mark_awaiting_user_for_incarnation("s1".into(), "hands".into(),
            "A recorded limit halt".into(), &old).await;
        drop(lease);
        old.retire().await;
        let scope = loop {
            match tokio::time::timeout(std::time::Duration::from_secs(2), events.recv()).await.unwrap().unwrap() {
                SignalingEvent::HaltAcked { incarnation, own, .. } => {
                    assert!(!own, "a halt that bot-hq declared");
                    break incarnation;
                }
                _ => {}
            }
        };
        assert_eq!(scope.as_ref().map(|i| i.id()), Some(old.id()));
        state.halt_declared("s1", "hands", scope, false, false).await;
        assert_eq!(stamp.load(Ordering::Acquire), crate::agents::NO_INTERRUPT_EPOCH);
        assert!(storage.session_halt("s1").await.unwrap().unwrap().1.contains("recorded limit halt"));
        assert!(matches!(ring_rx.try_recv(), Ok(crate::core::sequencer::SequencerCommand::HaltDeclared { .. })),
            "persisted session state remains a ring stop until a user release");
    }

    /// D3: a stray turn while another participant holds the ring is stopped,
    /// stamped with its own epoch (so its completion reads as bot-hq's
    /// interrupt), and a row says so.
    #[tokio::test]
    async fn a_stray_turn_is_stopped_while_another_participant_holds_the_turn() {
        let (state, storage, stamp, _tmp) = stray_setup(15, true).await;
        state.stray_turn("s1", "hands", 15, None).await;
        assert_eq!(stamp.load(Ordering::Acquire), 15);
        assert!(said_stopped(&storage).await);
    }

    /// D3 (EYES, plan item 2): the ring dealt this participant after the pump
    /// asked — claude-code folds a dealt turn into a running one, so stopping
    /// it now would eat the turn the ring just dealt. Left alone.
    #[tokio::test]
    async fn a_stray_turn_the_ring_has_dealt_since_is_left_alone() {
        let (state, storage, stamp, _tmp) = stray_setup(20, true).await;
        state.stray_turn("s1", "hands", 15, None).await;
        assert_eq!(stamp.load(Ordering::Acquire), crate::agents::NO_INTERRUPT_EPOCH);
        assert!(!said_stopped(&storage).await);
    }

    /// D3: nobody else holds the ring by the time the request is handled — the
    /// holder finished — so there is nothing to protect. Left alone.
    #[tokio::test]
    async fn a_stray_turn_with_nobody_else_holding_the_ring_is_left_alone() {
        let (state, storage, stamp, _tmp) = stray_setup(15, false).await;
        state.stray_turn("s1", "hands", 15, None).await;
        assert_eq!(stamp.load(Ordering::Acquire), crate::agents::NO_INTERRUPT_EPOCH);
        assert!(!said_stopped(&storage).await);
    }

    /// D3 (EYES, plan item 1): a stray `git commit` or push finishes before the
    /// stop lands, exactly as a Pause defers — the interrupt path it reuses has
    /// no deferral of its own.
    #[tokio::test]
    async fn a_stray_turn_waits_out_an_atomic_operation_before_it_is_stopped() {
        let (state, _storage, stamp, _tmp) = stray_setup(15, true).await;
        let atomic = {
            let sessions = state.sessions.lock().await;
            Arc::clone(&sessions.get("s1").unwrap().in_atomic_tool)
        };
        let atomic_hold = atomic.hold();
        let task = tokio::spawn({
            let state = Arc::clone(&state);
            async move { state.stray_turn("s1", "hands", 15, None).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert_eq!(
            stamp.load(Ordering::Acquire),
            crate::agents::NO_INTERRUPT_EPOCH,
            "not while the atomic operation runs"
        );
        drop(atomic_hold);
        task.await.unwrap();
        assert_eq!(stamp.load(Ordering::Acquire), 15, "stopped once it finished");
    }

    /// D3 (EYES a4821aeb): an atomic operation that outlasts the cap — a push
    /// waiting on its gate, a long migration — is NOT cut. Pause may cut one
    /// after its cap because the user asked; this stop is automatic, and an
    /// aborted migration or push is worse than two turns overlapping.
    #[tokio::test]
    async fn a_stray_turn_is_not_stopped_when_an_atomic_operation_outlasts_the_cap() {
        let (state, storage, stamp, _tmp) = stray_setup(15, true).await;
        let atomic = {
            let sessions = state.sessions.lock().await;
            Arc::clone(&sessions.get("s1").unwrap().in_atomic_tool)
        };
        let _atomic_hold = atomic.hold();
        // Virtual time for the wait only — the storage reads below run on the
        // real clock again.
        tokio::time::pause();
        state.stray_turn("s1", "hands", 15, None).await;
        tokio::time::resume();
        assert!(atomic.pending(), "still mid-operation past the cap");
        assert_eq!(stamp.load(Ordering::Acquire), crate::agents::NO_INTERRUPT_EPOCH);
        assert!(!said_stopped(&storage).await);
    }

    /// **Every host-declared halt interrupts** (round 8, A1b — the reviewer's
    /// blocking finding on the first cut). The agent's own `mark_awaiting_user`
    /// gets its D35 interrupt from its pump when the tool RESULT lands; a halt
    /// the HOST declares under an agent's slug (provider limit, error streak,
    /// spin breaker, idle watchdog) has no result to wait for and must fire it
    /// at once — that is `mark_awaiting_user_for`. So the bare
    /// `mark_awaiting_user(` may be called, in production, only by the JSON-RPC
    /// handler; every other production caller uses the host verb. Kill-tested:
    /// switch one host site back → red.
    #[test]
    fn host_declared_halts_go_through_the_interrupting_verb() {
        let files: &[(&str, &str)] = &[
            ("core/pump.rs", include_str!("pump.rs")),
            ("core/sequencer.rs", include_str!("sequencer.rs")),
            ("core/watchdog.rs", include_str!("watchdog.rs")),
            ("core/session.rs", include_str!("session.rs")),
            ("core/state.rs", include_str!("state.rs")),
        ];
        for (name, src) in files {
            let prod = match src.find("\n#[cfg(test)]") {
                Some(at) => &src[..at],
                None => src,
            };
            let code = prod
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                !code.contains(".mark_awaiting_user("),
                "{name}: a host-declared halt must use mark_awaiting_user_for (it interrupts)"
            );
        }
        // And the host verb interrupts: it emits the ack alongside the halt.
        let tray = include_str!("../signaling/bridge/tray.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let at = tray
            .find("pub async fn mark_awaiting_user_for(")
            .expect("the host verb exists");
        let body = &tray[at..at + 600];
        assert!(body.contains("self.notify_halt_acked("), "the host verb fires HaltAcked");
    }

    /// **A teardown cannot be respawned into** (round 8, R1).
    ///
    /// Round 7's narrowed guard left `teardown_session`'s cleanup tail
    /// unlocked, and `ensure_session_started` (`respawn_session` on every
    /// SessionView mount) consults no marker — so a spawn landing in that gap
    /// registered a handle the tail then unregistered under it. The marker is
    /// the `closing` set; the pin is where it is written and read: set INSIDE
    /// the guard block that removes the handle, cleared AFTER the tail's last
    /// step, and read by `ensure_session_started` INSIDE its own `sessions`
    /// re-check — a read outside that hold reopens the window (the reviewer's
    /// first check). No `AppState` can be built in tests; the source is the
    /// pin. Kill-tested: deleting the `is_closing` check goes red here.
    #[test]
    fn a_closing_session_is_marked_under_the_guard_and_refused_by_the_spawn_path() {
        let code = include_str!("state.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let body_of = |name: &str| {
            let at = code
                .find(&format!("async fn {name}("))
                .unwrap_or_else(|| panic!("{name} must exist"));
            let rest = &code[at..];
            // The body ends at the next fn at impl indent, pub or not.
            let end = [
                rest[1..].find("\n    pub async fn "),
                rest[1..].find("\n    async fn "),
                rest[1..].find("\n    pub fn "),
                rest[1..].find("\n    fn "),
            ]
            .into_iter()
            .flatten()
            .min()
            .map_or(rest.len(), |n| n + 1);
            rest[..end].to_string()
        };

        // teardown: mark inside the guard block, clear after the tail.
        let td = body_of("teardown_session");
        let nested = "\n        {\n            let mut sessions = self.sessions.lock().await;";
        let lock = td.find(nested).expect("teardown's guard block");
        let close = td[lock..]
            .find("\n        }\n")
            .map(|n| lock + n)
            .expect("teardown's guard block closes");
        let mark = td
            .find("self.mark_closing(id, true)")
            .expect("teardown must mark the session closing");
        assert!(
            lock < mark && mark < close,
            "the closing mark must be set INSIDE the sessions guard block"
        );
        let notify = td
            .find("notify_session_closed(")
            .expect("teardown notifies the UI last");
        let clear = td
            .rfind("self.mark_closing(id, false)")
            .expect("teardown must clear the closing mark");
        assert!(
            notify < clear,
            "the closing mark must be cleared AFTER the tail's last step"
        );
        // …and on the ONE early return (a failed row close, nothing torn down)
        // the mark is cleared first — otherwise that session stays marked
        // forever and can never be respawned (the reviewer's nit).
        let err_return = td[mark..]
            .find("return Err(e)")
            .map(|n| mark + n)
            .expect("the failed row close returns early");
        let err_clear = td[mark..]
            .find("self.mark_closing(id, false)")
            .map(|n| mark + n)
            .expect("the failed row close clears the mark");
        assert!(
            err_clear < err_return && err_return < close,
            "a failed row close must clear the closing mark before returning"
        );
        // Idempotence: the mark is the ownership test — a second overlapping
        // teardown returns before touching anything.
        let join = td[lock..]
            .find("return Ok(WorktreeFate::Later)")
            .map(|n| lock + n)
            .expect("a second teardown returns early");
        assert!(
            mark < join && join < close,
            "the second teardown must return inside the guard block, right after the mark"
        );

        // ensure_session_started: read inside the re-check, under the sessions
        // lock taken beneath the spawn gate.
        assert!(body_of("ensure_session_started").contains("self.ensure_session_started_inner(session_id, None, false, None, None, SessionStart::Explicit)"), "the human entry must use the shared guarded body");
        let es = body_of("ensure_session_started_inner");
        let gate = es
            .find("self.spawn_gate.lock().await")
            .expect("ensure_session_started takes the spawn gate");
        let recheck = es[gate..]
            .find("let mut sessions = self.sessions.lock().await;")
            .map(|n| gate + n)
            .expect("the re-check takes the sessions lock");
        let recheck_close = es[recheck..]
            .find("\n        }\n")
            .map(|n| recheck + n)
            .expect("the re-check block closes");
        let read = es[gate..]
            .find("self.is_closing(session_id)")
            .map(|n| gate + n)
            .expect("ensure_session_started must refuse a closing session");
        assert!(
            recheck < read && read < recheck_close,
            "the closing read must sit INSIDE the sessions re-check block, \
             not before the lock is taken and not after it is released"
        );
        // …and again after the spawn, before the insert: a teardown that ran
        // during the (seconds-long) spawn must not get a handle registered.
        let insert = es
            .find("sessions.insert(session_id.to_string(), handle)")
            .expect("the spawned handle is inserted");
        let read_after_spawn = es
            .rfind("self.is_closing(session_id)")
            .expect("the post-spawn closing read");
        assert!(
            read < read_after_spawn && read_after_spawn < insert,
            "the post-spawn closing read must precede the insert"
        );
    }

    /// The phase-change notice is HOST-authored (round 7). Nothing in this
    /// crate can build an `AppState` to drive `advance_phase` end to end (the
    /// `sessions` map is only populated by a real spawn), so the wire cannot be
    /// asserted here — this pins the source instead: the notice must go through
    /// `post_system_notice`, and the user-row writer must not appear anywhere
    /// in this file. Before the fix every participant read the transition as
    /// `[user] [PHASE: X] …` — the user "saying" the phase moved, when an
    /// agent's vote may have moved it (rc3 D37).
    #[test]
    fn the_phase_change_notice_is_a_system_row_not_a_user_row() {
        let code = include_str!("state.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let ap = code
            .find("pub async fn advance_phase(")
            .expect("advance_phase must exist");
        let body = &code[ap..];
        let end = body[1..]
            .find("\n    pub async fn ")
            .map_or(body.len(), |n| n + 1);
        let body = &body[..end];
        assert!(
            body.contains("post_system_notice(") && body.contains("MessageKind::PhaseChange"),
            "advance_phase must post its transition notice through post_system_notice \
             (origin = system): {body}"
        );
        // Assembled so the assertion cannot match its own text.
        let user_writer = format!("insert_{}_message(", "user");
        assert!(
            !code.contains(&user_writer),
            "core::state must not write any row through the user-row writer; a host \
             row that goes through it reaches every participant as [user]"
        );
    }

    /// Three assertions, because restoring the bug needs only one of them back:
    /// the decision, the GUARD that consults it, and the variant the staged path
    /// picks. The third is the one that was missing entirely.
    #[test]
    fn a_staged_message_never_preempts() {
        assert!(
            UserSend::Typed.preempts(),
            "a typed Send is the always-typeable unblock's spine and must take \
             effect now — a typed message that does NOT preempt is the opposite \
             bug, and just as real"
        );
        assert!(
            !UserSend::Staged.preempts(),
            "a staged message is queued by the user's own choice"
        );
        // Feedback #10: nothing preempts while the participants orient — the
        // interrupt would abort their boot responses and READY would claim
        // agents oriented that were cut off.
        assert!(UserSend::Typed.preempts_while(false));
        assert!(
            !UserSend::Typed.preempts_while(true),
            "a typed send during boot must not interrupt orientation"
        );
        assert!(!UserSend::Staged.preempts_while(false));

        // Comments stripped: prose about a symbol is a record, not a wire —
        // `phase_vote_wiring_test.rs` pays for this lesson at length, and this
        // file's own doc comments quote both the call form and the guard.
        let code = include_str!("state.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");

        // Assembled at runtime so this assertion cannot satisfy itself.
        let needle = format!("interrupt(\"{}\")", "user-preempt");
        let at = code
            .find(&needle)
            .expect("the typed-Send preempt must still exist");
        let before = &code[..at];
        // Guarded through the HANDLE, which reads the session's own boot flag
        // (EYES P4) — `send.preempts()` alone would interrupt orientation.
        let guard = before.rfind("if handle.preempts(send) {").expect(
            "the preempt must be guarded by the arrival mode AND the boot flag, through \
             the session handle, not fired unconditionally",
        );
        assert!(
            !before[guard..].contains('}'),
            "the `if handle.preempts(send)` block CLOSES before the preempt call, so \
             the interrupt is unconditional again and every staged message cuts \
             a turn"
        );
        // D4 (EYES, plan item 5): and it passes over every agent still
        // orienting after a boot timeout, when the boot flag above is down.
        assert!(
            before[guard..].contains(".filter(|a| !handle.is_orienting(a))"),
            "the typed-Send preempt must skip agents still orienting"
        );
        // …and the handle's check consults its boot cell, not a constant.
        let session_code = include_str!("session.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let method = session_code
            .find("pub fn preempts(&self, send: crate::core::state::UserSend) -> bool {")
            .expect("SessionHandle::preempts must exist");
        let body = &session_code[method..];
        let body = &body[..body.find("\n    }").expect("the method body closes")];
        assert!(
            body.contains("send.preempts_while(self.booting.load("),
            "SessionHandle::preempts must read the session's own boot cell: {body}"
        );

        // The staged path must pick the non-preempting variant. Scoped to
        // `deliver_staged`'s own body — finding `UserSend::Staged` anywhere in
        // the file proves nothing, which is the shape this codebase keeps
        // shipping.
        let ds = code
            .find("pub async fn deliver_staged")
            .expect("deliver_staged must exist");
        let body = &code[ds..];
        let end = body[1..]
            .find("\n    pub async fn ")
            .map_or(body.len(), |n| n + 1);
        assert!(
            body[..end].contains("UserSend::Staged"),
            "`deliver_staged` must deliver as Staged — without it the queued \
             message reaches `broadcast` as a typed Send and preempts, which is \
             exactly the bug this test exists for"
        );
    }

    /// **A stage that cannot deliver stops re-arming the ring** (round 8,
    /// T2-4). On a send failure `deliver_staged` restored the content and
    /// re-flagged the ring with no cap; an idle ring re-fires the boundary at
    /// once, so a persistent failure spins. The re-arm is now conditional on
    /// the attempt count and the capped path posts a system row. Source-pinned
    /// (no `AppState` in tests): the re-arm sits under the attempts check, and
    /// the capped arm posts through the helper. Kill-tested: make the re-arm
    /// unconditional → red.
    #[test]
    fn deliver_staged_stops_rearming_after_the_attempt_cap() {
        let code = include_str!("state.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let ds = code
            .find("pub async fn deliver_staged")
            .expect("deliver_staged must exist");
        let body = &code[ds..];
        let end = body[1..]
            .find("\n    pub async fn ")
            .map_or(body.len(), |n| n + 1);
        let body = &body[..end];
        let check = body
            .find("if attempts < STAGED_DELIVERY_MAX_ATTEMPTS")
            .expect("the re-arm is gated on the attempt count");
        let rearm = body
            .find("notify_ring_stage(session_id, true)")
            .expect("the failure path re-arms the ring");
        assert!(check < rearm, "the re-arm must sit under the attempts check");
        let capped = body[check..]
            .find("post_system_notice(")
            .expect("the capped arm tells the user in the channel");
        assert!(rearm < check + capped, "the notice belongs to the capped arm, after the re-arm");
        assert_eq!(
            body.matches("notify_ring_stage(session_id, true)").count(),
            1,
            "exactly one re-arm, the gated one"
        );
    }

    /// **s-ff729daa**: `broadcast` pre-marked every agent busy — duo-era
    /// delivery, redundant since D19b's `hand_turn_to` marks the participant
    /// the ring actually deals. A pre-mark on a participant the ring never
    /// reached (a halt landed two turns early) had no turn end to clear it, so
    /// `any_busy` stayed true, the input stayed locked under the HALT banner,
    /// and the user force-paused three times in four minutes to get the floor.
    /// The same stale flag read busy+silent to the stall watchdog, which called
    /// the rightfully quiet participant "stalled". The ring is the only
    /// busy-true writer; if this file marks anyone busy again, that lie is back.
    #[test]
    fn broadcast_marks_nobody_busy() {
        let src = include_str!("state.rs");
        // Production section only — this doc names the call forms in prose.
        let prod = src
            .split("mod tests {")
            .next()
            .expect("a split always yields a first part");
        for form in ["set_busy_slug(", ".set_busy("] {
            assert!(
                !prod.contains(form),
                "core::state calls `{form}` — the ring's hand_turn_to is the one \
                 busy-true writer, and a flag only the ring sets is a flag a \
                 stopped ring has always cleared (s-ff729daa)"
            );
        }
    }

    /// **Stop tells the RING, not only the activity latch** (B1-F8).
    ///
    /// `cancel_session_turn` set `paused` on the tracker — a UI state — and the
    /// ring was never told, so the interrupt's completion stepped the rotation
    /// and a new turn began under the ⏸ banner. The behaviour is pinned in
    /// `core::sequencer` (`a_pause_stops_the_next_deal_not_just_the_banner`);
    /// this pins the PRODUCER, which is the half that was missing for the whole
    /// life of the feature and cannot be observed from the ring's side.
    #[test]
    fn stopping_a_session_pauses_the_ring() {
        let src = include_str!("state.rs");
        let prod = src
            .split("mod tests {")
            .next()
            .expect("a split always yields a first part");
        let body = prod
            .split("async fn cancel_session_turn_inner(")
            .nth(1)
            .expect("cancel_session_turn exists")
            .split("\n    /// ")
            .next()
            .expect("a split always yields a first part");
        assert!(
            body.contains("notify_ring_pause("),
            "Stop must reach the ring — a paused banner over a ring that keeps \
             dealing is the state this fixed"
        );
    }

    /// **A boot respawns the sessions holding a TEMPORARY halt, and nothing
    /// else.** The wake (`fire_temporary_halt`) deals to a ring; after a boot
    /// no ring exists until something spawns the roster, so a halt that
    /// expired while the app was down — a CI wait, a relaunch the agent asked
    /// for through `scripts/relaunch.sh` — woke nobody until the user viewed
    /// the session. Source-asserted like its neighbours (`ensure_session_started`
    /// spawns real subprocesses): the boot path must reach the respawn, the
    /// respawn must select by wake instant and must go through THE one spawn
    /// path, and no boot sweep over every open session may come back (that
    /// flagged every deliberately-open session at once, 1.0.1 Batch 3).
    #[test]
    fn a_boot_respawns_the_sessions_holding_a_wake_instant_through_the_one_spawn_path() {
        let main = include_str!("../main.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            main.matches("respawn_temporarily_halted_sessions()").count(),
            1,
            "setup spawns the boot respawn exactly once"
        );
        let src = include_str!("state.rs");
        let prod = src.split("mod tests {").next().expect("a split always yields a first part");
        let body = prod
            .split("pub async fn respawn_temporarily_halted_sessions")
            .nth(1)
            .expect("respawn_temporarily_halted_sessions exists")
            .split("\n    }\n")
            .next()
            .expect("the function has a body");
        assert!(body.contains("sessions_with_temporary_halt()"), "selected by wake instant, not by `closed_at IS NULL`");
        assert!(body.contains("self.ensure_session_started(&id)"), "through the one spawn path");
        assert!(!body.contains("list_active_sessions") && !body.contains("list_sessions("), "no sweep over every open session");
    }

    /// **A relaunch mid-stage puts the user's words back, and tells the ring.**
    ///
    /// Stage held its content in `AppState.staged_responses` — process memory —
    /// so a relaunch dropped whatever the user had composed, while the composer
    /// rehydrated its "Staged ✓" toggle from the same empty map and showed them
    /// a stage that no longer existed. Migration 0058 gives the session row a
    /// slot; this pins that BOTH halves come back, because they are separate
    /// and either alone is useless: the CONTENT (what `deliver_staged` sends)
    /// and the ring's FLAG (what makes a boundary park and emit
    /// `StagedDeliveryDue`).
    ///
    /// Source-asserted: `rehydrate_stage` needs a live `CoreAppState` with
    /// subprocesses to exercise, the same reason its neighbours here are grep
    /// pins.
    #[test]
    fn a_restart_restores_both_halves_of_a_stage() {
        let src = include_str!("state.rs");
        let prod = src
            .split("mod tests {")
            .next()
            .expect("a split always yields a first part");
        let body = prod
            .split("async fn rehydrate_stage")
            .nth(1)
            .expect("rehydrate_stage exists")
            .split("\n    /// ")
            .next()
            .expect("a split always yields a first part");
        assert!(
            body.contains("staged_message("),
            "the stage comes back from the durable slot, not from memory"
        );
        assert!(
            body.contains("staged_responses"),
            "the CONTENT half: what `deliver_staged` will send"
        );
        assert!(
            body.contains("notify_ring_stage("),
            "the FLAG half: without it the fresh ring parks for nothing and the \
             message waits for a boundary that never fires"
        );
        // Every path that puts a live handle in the map rehydrates. Since round 7
        // deleted `open_session` (the external driver's create path) that is ONE
        // site — `ensure_session_started`, which both remaining create paths (the
        // dialog and the plugin proxy's `dispatch_session_inner`) and the respawn a
        // relaunch takes all go through. A second site would be a new spawn path,
        // and it must rehydrate too; zero would be the bug this guards.
        assert_eq!(
            prod.matches("self.rehydrate_stage(").count(),
            1,
            "every path that puts a live handle in the map must restore its stage — \
             the one spawn path is `ensure_session_started`"
        );
        let started = prod
            .split("async fn ensure_session_started_inner")
            .nth(1)
            .expect("ensure_session_started exists");
        assert!(
            started.contains("self.rehydrate_stage("),
            "and it is ensure_session_started that does it"
        );
    }

    /// **The D15 epilogue waits for the LAP it asked for, not for the first
    /// quiet instant.**
    ///
    /// Two shipped-and-fixed mistakes are pinned here, because they are one
    /// mistake at two depths and the second is only reachable once the first is
    /// fixed:
    ///
    /// 1. Waiting `await_both_idle` right after `broadcast`, on the premise that
    ///    the broadcast had marked everyone busy. It has not since `519cbba`
    ///    (`broadcast_marks_nobody_busy`, above, pins that), so the wait was
    ///    answered by the idle state the broadcast left — 7ms, `Declined`,
    ///    agents SIGKILLed as the ring dealt the turn. No epilogue had ever run.
    /// 2. Arming on the busy edge and then waiting `await_both_idle` anyway. The
    ///    ring clears the previous holder before it marks the next one, on
    ///    purpose (`hand_turn_to`'s doc, "the sub-second gap"), so the armed
    ///    wait can still return between two turns of the same lap.
    ///
    /// Asserted over the source: `run_close_epilogue` needs a live session with
    /// two subprocesses and a running ring to exercise, which is the same reason
    /// its sibling pins above are grep tests. What it checks is the property
    /// that failed twice — which waiter this path uses.
    #[test]
    fn the_close_epilogue_waits_for_the_lap_not_the_first_idle() {
        let src = include_str!("state.rs");
        let prod = src
            .split("mod tests {")
            .next()
            .expect("a split always yields a first part");
        let body = prod
            .split("async fn run_close_epilogue")
            .nth(1)
            .expect("run_close_epilogue exists")
            .split("\n    async fn ")
            .next()
            .expect("a split always yields a first part");
        for form in ["await_turn_started(", "await_lap_end("] {
            assert!(
                body.contains(form),
                "the close epilogue must `{form}` — arming on the turn AND waiting \
                 out the lap are each load-bearing; dropping either reports a \
                 decline the agents never made"
            );
        }
        assert!(
            !body.contains("await_both_idle("),
            "the close epilogue must not use `await_both_idle` — it returns on the \
             first idle poll, which inside a lap is the handover gap the ring keeps \
             deliberately (hand_turn_to's doc)"
        );
    }

    /// **A closed session reopens on a button, not on a view** (round 10, B4).
    /// The spawn path refuses a closed row, and the reopen clears the row
    /// BEFORE it spawns — so the refusal cannot bite the reopen, and nothing
    /// but the reopen can revive a closed roster. Pure rule + source pins,
    /// because `ensure_session_started` spawns real subprocesses.
    #[test]
    fn a_closed_row_is_refused_by_the_spawn_path_and_reopened_by_the_button() {
        assert!(refuse_closed("s1", None).is_ok(), "an open row spawns");
        let err = refuse_closed("s1", Some("2026-08-18T04:50:41Z"))
            .expect_err("a closed row is refused");
        assert!(err.to_string().contains("reopen it first"), "{err}");

        let src = include_str!("state.rs");
        let prod = src
            .split("mod tests {")
            .next()
            .expect("a split always yields a first part");
        let started = prod
            .split("async fn ensure_session_started_inner(")
            .nth(1)
            .expect("ensure_session_started_inner exists")
            .split("\n    pub ")
            .next()
            .expect("a split always yields a first part");
        let refuse = started
            .find("refuse_closed(")
            .expect("the spawn path applies the closed-row refusal");
        let spawn = started
            .find("spawn_existing_for_start(")
            .expect("the spawn path still spawns");
        assert!(refuse < spawn, "the refusal is read BEFORE anything is spawned");
        assert!(prod.contains("spawn_existing_session(session_id, &self.paths"), "the shared starter must retain the native spawn wire");

        let reopen = prod
            .split("async fn reopen_session_inner(")
            .nth(1)
            .expect("reopen_session exists")
            .split("\n    pub ")
            .next()
            .expect("a split always yields a first part");
        // 1.0.0 Batch 1 (issues.md 2026-08-24 + dissect s-43567984 #1): the
        // storage half now SETS a system halt (all four columns) instead of
        // clearing the slot — the watchdog gates on the slot, so the fresh
        // roster is never nudged into re-closing the session the user just
        // reopened. The state half ANNOUNCES the reopen in the channel before
        // anything spawns, so the respawned agents read the reopen as a row
        // instead of inheriting pre-close context invisibly.
        let row_move = reopen
            .find(".reopen_session(session_id)")
            .expect("the reopen moves the row through storage (which sets the system halt)");
        let announce = reopen
            .find("post_system_notice")
            .expect("the reopen announces itself in the channel");
        assert!(
            reopen.contains("reopen_notice("),
            "the announce row is built by reopen_notice — bearings for the fresh roster"
        );
        // 1.0.1 Batch 3: the durable learnings check is read BEFORE the
        // announce so the row can carry it — delete the call and this pins red.
        let owed = reopen
            .find("close_gate_flags(session_id)")
            .expect("the reopen reads the durable close-gate state");
        assert!(
            owed < announce,
            "close_gate_flags is read before the announce row is posted"
        );
        let start = reopen
            .find("ensure_session_started(session_id)")
            .expect("the reopen spawns through the one spawn path");
        let told = reopen
            .find("notify_session_created(session_id)")
            .expect("the reopen tells the frontend the row is live again");
        assert!(
            row_move < announce && announce < start && start < told,
            "move the row (halt set) → announce in-channel → spawn → tell the UI"
        );
        // Round 11: an already-open row is a success no-op — the storage half
        // returns `false` so a double click (or a stale view) is harmless, and
        // this path used to turn that into an error the bar rendered as
        // "Reopen failed". The no-op must return BEFORE the announce and spawn:
        // a second click must not re-announce over a live session.
        assert!(
            !reopen.contains("bail!"),
            "a not-closed row is not an error: the reopen is idempotent"
        );
        let noop = reopen
            .find("return Ok((false, None));")
            .expect("the not-closed row returns Ok without spawning");
        assert!(
            row_move < noop && noop < announce,
            "read the row → no-op if open → announce → spawn"
        );
    }

    /// **The reopen row's two variants** (1.0.1 Batch 3, EYES F1/F4). The
    /// crash-vs-deliberate distinction is unknowable from durable state, so
    /// the owed wording must stay SOFT — a "must write" here would demand a
    /// delta from an agent that legitimately declined one.
    #[test]
    fn the_reopen_notice_carries_the_learnings_state() {
        let owed = reopen_notice(true);
        let clean = reopen_notice(false);
        for n in [&owed, &clean] {
            assert!(n.contains("REOPENED"), "both variants announce the reopen");
            assert!(n.ends_with(']'), "the bracket closes in both variants");
        }
        assert!(
            owed.contains("No CL learnings delta was recorded"),
            "the owed variant says so"
        );
        assert!(
            owed.contains("consider writing one"),
            "soft wording — informs, never demands"
        );
        assert!(
            !clean.contains("learnings"),
            "a session whose project got its delta reopens without the note"
        );
    }

    /// **An unwell writer's close is decided from the halt slot, and the skip
    /// says so** (round 13, `s-58f9a790`). Source-pinned like its siblings:
    /// the decision path needs a live session to exercise.
    #[test]
    fn the_close_decision_reads_the_halt_and_the_unwell_skip_posts_a_row() {
        let src = include_str!("state.rs");
        let prod = src
            .split("mod tests {")
            .next()
            .expect("a split always yields a first part");
        let at = prod
            .find("async fn close_epilogue_decision(")
            .expect("close_epilogue_decision must exist");
        let body = &prod[at..at + 4000];
        assert!(
            body.contains(".session_halt(") && body.contains("writer_unwell"),
            "the decision must consult the standing halt for the pump's \
             cannot-answer markers"
        );
        assert!(
            body.contains("SkipWriterUnwell") && body.contains("post_system_notice"),
            "the unwell skip posts its honest row — a silent skip reads as \
             'nothing worth recording'"
        );
    }

    /// **The row closes before the kills** (round 13). The kill reaches the
    /// pump at once; its died-mid-turn declaration used to race the row close
    /// and stamp a ghost halt onto the closing session. Asserted over the
    /// source like its siblings: exercising it needs a live pump dying inside
    /// a real teardown. The storage half (`closed_at IS NULL` on both declare
    /// variants) is pinned in `storage/sessions.rs`; this pins the ORDER that
    /// makes the predicate see the closed row.
    #[test]
    fn the_teardown_closes_the_row_before_it_kills() {
        let src = include_str!("state.rs");
        let prod = src
            .split("mod tests {")
            .next()
            .expect("a split always yields a first part");
        let at = prod
            .find("async fn teardown_session(")
            .expect("teardown_session must exist");
        let body = &prod[at..];
        let close = body.find(".close_session(").expect("the row close is in the body");
        let kill = body.find(".kill()").expect("the kill loop is in the body");
        assert!(
            close < kill,
            "teardown must close the row before it kills the agents — the \
             reverse order is how the pump's death declaration stamped a ghost \
             halt onto a closed session (round 13)"
        );
    }

    /// **The epilogue's turn runs BEFORE anything is torn down.**
    ///
    /// The ordering was prose in a comment and control flow in one function, and
    /// the unregister half of teardown just became load-bearing twice over:
    /// `unregister_session` now drops the ring's `Sender`, so a teardown that
    /// ran first would leave the epilogue prompt with no ring to deal it — the
    /// turn could not start at all, and the outcome row would read
    /// `NeverStarted` for a session whose agent was perfectly willing.
    ///
    /// Asserted over the source for the same reason its siblings are: exercising
    /// it needs a live session with two subprocesses. What it pins is the ORDER
    /// inside the epilogue arm — the await of the turn, then the teardown.
    #[test]
    fn the_epilogue_turn_runs_before_the_teardown_that_unregisters_the_ring() {
        let src = include_str!("state.rs");
        let prod = src
            .split("mod tests {")
            .next()
            .expect("a split always yields a first part");
        let arm = prod
            .split("ClosePlan::RunEpilogueFirst =>")
            .nth(1)
            .expect("the epilogue arm exists")
            .split("\n    /// ")
            .next()
            .expect("a split always yields a first part");
        let epilogue = arm
            .find("run_close_epilogue(")
            .expect("the epilogue arm runs the epilogue");
        let teardown = arm
            .find("teardown_session(")
            .expect("the epilogue arm tears down afterwards");
        assert!(
            epilogue < teardown,
            "teardown runs before the epilogue's turn — `unregister_session` drops \
             the ring's Sender, so the turn the close just asked for could never \
             be dealt"
        );
        let release = arm.rfind("epilogue_in_flight.lock().await.remove(")
            .expect("the completed close releases its ownership");
        assert!(teardown < release, "reopen must not overtake the old close's teardown");
    }

    /// **s-f6a441ff: the paste gate.** One 2.9 MB user paste wedged both
    /// participants' contexts unrecoverably. Both user-text entry points —
    /// `broadcast` and `send_user_response` — refuse an oversized message at
    /// the top, whole, with the file-not-paste fix in the error.
    #[test]
    fn an_oversized_user_message_is_refused_with_the_fix_in_hand() {
        let cap = crate::storage::WIRE_BODY_CLAMP_BYTES;
        assert_eq!(
            AppState::oversized_message_refusal(cap),
            None,
            "at the cap passes — the wire clamp's boundary matches, so an \
             accepted message is never truncated"
        );
        let refusal = AppState::oversized_message_refusal(cap + 1)
            .expect("one byte over the cap refuses");
        assert!(
            refusal.contains("file") && refusal.contains(&cap.to_string()),
            "the refusal names the cap and the file-instead-of-paste fix: {refusal}"
        );

        // Both entry points consult the gate — the definition plus two calls.
        // A user-text path that skips it reintroduces the 2.9 MB session.
        let src = include_str!("state.rs");
        let prod = src
            .split("mod tests {")
            .next()
            .expect("a split always yields a first part");
        assert_eq!(
            prod.matches("oversized_message_refusal(").count(),
            4,
            "the paste gate guards broadcast, send_user_response AND \
             stage_user_response — every user-text entry point"
        );
    }

    /// rc3 **D28**: every way of responding clears the halt AND releases the
    /// ring — and there is exactly one function that can do either.
    ///
    /// The bug this pins is not hypothetical arithmetic. Answering a tray card
    /// released the ring and left the halt row pending, so the bell never
    /// cleared; the user answered again, the agent parked another question, and
    /// the tray grew. **52 occasions in the session archive where a second tray
    /// row opened while the first was still unanswered** — the worst, one row
    /// unanswered while six stacked behind it across 53 minutes.
    ///
    /// Asserted over the SOURCE because the alternative needs a live session
    /// with a real subprocess for each of three paths. What it checks is the
    /// property that actually failed: not "does this path clear the halt" — each
    /// path looked fine on its own — but "is there more than one place that
    /// can". A fourth path added tomorrow inherits both halves or fails here.
    /// The mapping the two call sites are pinned against above.
    #[test]
    fn only_a_user_advance_releases_the_ring() {
        assert!(PhaseAdvanceSource::User.releases_ring());
        assert!(
            !PhaseAdvanceSource::Agent.releases_ring(),
            "an agent is mid-turn when it self-advances; releasing deals a turn \
             over an empty backlog (rc3 D28)"
        );
    }

    #[test]
    fn responding_to_the_user_is_one_function_with_no_second_way_to_do_half_of_it() {
        let src = include_str!("state.rs");
        let prod = src
            .split("mod tests {")
            .next()
            .expect("a split always yields a first part");

        // The dotted CALL form, not the bare name: these docs name both
        // functions in prose, and a test that counted prose would measure its
        // own explanation. (It did, on the first run.)
        assert_eq!(
            prod.matches(".clear_session_halt(").count(),
            1,
            "the session's halt slot is cleared in exactly one place — a second \
             call site is a path that can forget the other half (rc3 D35: the \
             slot lives on the SESSION, not in the tray)"
        );
        // The ring release: the bridge method, called once, from the same place.
        assert_eq!(
            prod.matches(".notify_ring_user_message(").count(),
            1,
            "the ring is released in exactly one place, for the same reason"
        );

        // Release implies clear (2026-08-24, superseding the rc3 D35 shape
        // this guard used to pin). The old rule — a gate answer must not clear
        // the halt — kept the s-86a81478 recap alive, but the SAME call
        // released the ring, so the slot stood over a running session: the
        // `s-b1d2591b` lying banner, plus the watchdog's nudge suppressed by
        // a slot nobody was waiting on. `user_responded` therefore lost its
        // `clear_halt` flag: every responder clears. The remaining fork —
        // whether an AGENT-declared halt should suppress the RELEASE for gate
        // answers instead (command runs, ring stays down) — is the user's
        // parked tray pick `12951cc3`; option 1 adds a suppression predicate
        // BEFORE the call, never a second clear-or-not path inside it.
        assert!(
            !prod.contains("clear_halt: bool"),
            "user_responded takes no clear_halt flag — release implies clear; \
             a per-caller opt-out is how a released ring kept a standing halt \
             (s-b1d2591b)"
        );
        assert!(
            !prod.contains("answered_a_question"),
            "the row-kind derivation is gone with the flag; if the 12951cc3 \
             pick reintroduces a row-kind read it is a RELEASE-suppression \
             predicate, not a clear-or-not argument"
        );

        // **And the phase paths must not both pass the same source.** The ring
        // release is now a function of WHO advanced, and the failure this
        // catches shipped in review: the user-facing command reused the agent's
        // call verbatim, so picking a phase on a HALTED session cleared the halt
        // row, cleared the awaiting badge, advanced the phase, persisted the
        // notice — and dealt no turn. The session looked answered and did
        // nothing until the idle watchdog's grace elapsed.
        //
        // Source-level for the reason stated above: nothing in this crate can
        // build an `AppState` — the `sessions` map is only populated by a real
        // session start with a subprocess — so "drive the user path against a
        // halted session" is not a test that exists to be written here. This is
        // weaker than that test would be, and it is what the file can carry.
        let user_cmd = include_str!("../tauri_cmd/sessions.rs");
        assert!(
            user_cmd.contains("PhaseAdvanceSource::User"),
            "the user's phase command must advance as User — as Agent it clears \
             the halt and deals no turn, which is the silent-stall state"
        );
        assert!(
            !user_cmd.contains("PhaseAdvanceSource::Agent"),
            "nothing the USER invokes may advance as Agent"
        );
        // **The link that closes the chain.** Knowing the two call sites pass
        // the right variant, and that `releases_ring` maps them correctly, still
        // leaves `advance_phase` free to ignore both and pass a literal —
        // measured, not reasoned: replacing this call's third argument with
        // `false` restores the silent stall verbatim and passes all 1178 lib
        // tests. Three green links around a cut fourth is precisely the shape
        // this guard exists to refuse.
        assert!(
            prod.contains("source.releases_ring()"),
            "advance_phase must derive the ring release from `source` — a \
             literal there re-creates the silent stall with every other link \
             still green"
        );
        let agent_path = include_str!("../main.rs");
        assert!(
            agent_path.contains("PhaseAdvanceSource::Agent"),
            "a participant's own advance must stay Agent — releasing there deals \
             a turn over an empty backlog while the caller is still mid-turn"
        );

        // And every way of responding goes through it. Three today; the count is
        // deliberately not asserted, because a fourth is fine — routing around
        // it is not.
        let callers = prod.matches("user_responded(").count();
        assert!(
            callers >= 4,
            "expected the definition plus every response path to call it, found {callers}"
        );
    }

    /// rc3 **D16**: the UI's Close button is not capability-gated, and must
    /// never become so.
    ///
    /// `close_session` gates on `Capability::CloseSession` for AGENTS as of D16,
    /// which makes "a roster where nobody holds it" a legal configuration — it
    /// means the session ends when the user says so. That configuration is only
    /// usable because the button takes a different path:
    /// `tauri_cmd::sessions::close_session` → `CoreAppState::close_session`,
    /// which consults no capability set at all. Route it through the agent gate
    /// and a session whose roster ticks nothing becomes a session nobody can
    /// end, including its owner.
    ///
    /// Asserted over both files rather than one function body, because the
    /// hazard is a check appearing ANYWHERE on the path, not in one place.
    #[test]
    fn the_users_close_button_is_not_capability_gated() {
        for (name, src) in [
            ("core::state", include_str!("state.rs")),
            ("tauri_cmd::sessions", include_str!("../tauri_cmd/sessions.rs")),
        ] {
            let prod = src
                .split("mod tests {")
                .next()
                .expect("a split always yields a first part");
            for marker in [
                "allows_tool",
                "required_for",
                "ResolvedCapabilities",
                "capability_gated",
            ] {
                assert!(
                    !prod.contains(marker),
                    "{name} consults `{marker}` — the user's close path must not read \
                     an agent capability, or a roster that ticks nobody becomes a \
                     session its owner cannot end"
                );
            }
        }
    }

    /// rc3 **D17**: only a USER message is parsed for mentions.
    ///
    /// Enforced by construction rather than by asking agents not to: the parse
    /// lives behind `resolve_mentions`, which is PRIVATE — so no module outside
    /// `core::state` can reach it, and the compiler is what says so — and inside
    /// this file it is called from exactly one place, the user's own broadcast.
    /// A participant that writes `@advisor` writes text; there is no code that
    /// could act on it.
    ///
    /// The count is what this test is for. Adding a second call site is how the
    /// rule would be lost, and it would be lost SILENTLY — every existing test
    /// would still pass, because honouring a peer's mention breaks nothing that
    /// is currently asserted. It would instead compose into the summon loop D17
    /// describes: every turn substantive, so the tally never completes, spin
    /// detection never fires, and only the 500-lap round cap ends it.
    #[test]
    fn the_mention_parse_has_exactly_one_call_site_and_it_is_the_user_path() {
        let src = include_str!("state.rs");
        // Production code only. This test names the function in its own
        // assertions, and a self-counting test is a test that measures itself.
        let prod = src
            .split("mod tests {")
            .next()
            .expect("a split always yields a first part");
        // The definition, plus its one call. Anything above two is a second
        // path into the summons.
        assert_eq!(
            prod.matches("resolve_mentions(").count(),
            2,
            "mentions are parsed on the user's message and nowhere else — a \
             second call site would let a participant summon another"
        );
        // …and that call is inside `broadcast`, between the row being persisted
        // and the ring being told. Bounded at the notify so the haystack is the
        // step being described.
        let body = prod
            .split("pub async fn broadcast(")
            .nth(1)
            .expect("the user's broadcast path must exist");
        let body = &body[..body
            .find("user_responded(")
            .expect("the broadcast tells the ring, via the one response path (D28)")];
        assert!(
            body.contains("resolve_mentions("),
            "the parse belongs to the user's own message path"
        );
    }

    /// **A transition invalidates the votes cast about the phase it leaves.**
    ///
    /// The behaviour half of round 5's E1. Migration 0062 built the epoch to
    /// close the vote's TIME axis and justified it by having exactly one
    /// production call site; that call site did not exist, so the column stayed
    /// at 0 through every phase change the database recorded (125 by 2026-08-17,
    /// and the count only grows) and no tally was ever invalidated.
    ///
    /// This drives the seam directly with a real `Storage` — the reason the seam
    /// exists, since nothing in the crate can build an `AppState`. Asserted on
    /// BOTH halves the bump owes: the epoch moves, and the session's votes are
    /// cleared. Mutation-checked by deleting the bump from the seam.
    /// **The atomic-op deferral waits for the flag, and caps** (round 11 —
    /// this wait was inlined in the Tauri command, where no test could reach
    /// it). A flag that clears ends the wait then, uncapped; one that never
    /// clears ends it at the cap, flagged so the telemetry can say why the
    /// interrupt was late.
    #[tokio::test(start_paused = true)]
    async fn the_atomic_op_deferral_waits_for_the_flag_and_caps() {
        let flag = Arc::new(crate::core::AtomicWork::default());
        let clears = flag.hold();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            drop(clears);
        });
        let (waited_ms, capped) =
            await_atomic_op_or_cap(&flag, std::time::Duration::from_secs(8)).await;
        assert!(!capped, "the op cleared before the cap");
        assert!((300..8000).contains(&waited_ms), "waited for the op, not the cap: {waited_ms}ms");

        let stuck = Arc::new(crate::core::AtomicWork::default());
        let _stuck_hold = stuck.hold();
        let (waited_ms, capped) =
            await_atomic_op_or_cap(&stuck, std::time::Duration::from_millis(500)).await;
        assert!(capped, "a hung op is interrupted at the cap");
        assert!(waited_ms >= 500, "the full cap was given: {waited_ms}ms");
    }

    #[tokio::test]
    async fn a_phase_transition_invalidates_the_votes_cast_before_it() {
        let storage = Storage::memory().await.unwrap();
        storage.create_session("s1", "t", None).await.unwrap();
        storage.ensure_session_roster("s1", 2).await.unwrap();
        let roster = storage.participants_for_session("s1").await.unwrap();
        let ipav = Mutex::new(crate::core::ipav::IpavState::default());

        // A complete tally: every active participant has voted for Apply.
        let epoch = storage.phase_epoch("s1").await.unwrap();
        for p in &roster {
            storage
                .cast_phase_vote("s1", p.id, "Apply", "fp1", epoch)
                .await
                .unwrap();
        }
        assert!(
            storage
                .all_active_voted_to_advance("s1", "Apply", "fp1", epoch)
                .await
                .unwrap(),
            "precondition: the tally that authorizes this transition is complete"
        );

        commit_phase_transition(&storage, "s1", &ipav, IpavPhase::Apply).await;

        assert_eq!(
            ipav.lock().await.current_phase,
            IpavPhase::Apply,
            "the in-memory phase moved"
        );
        assert_eq!(
            storage.phase_epoch("s1").await.unwrap(),
            epoch + 1,
            "the epoch moved with the phase — without this every vote stays \
             valid forever and a Plan-era tally completes a later Plan (E1)"
        );
        assert!(
            !storage
                .all_active_voted_to_advance("s1", "Apply", "fp1", epoch)
                .await
                .unwrap(),
            "the tally that authorized this transition can no longer authorize \
             another one"
        );
        // 0076 (Batch 9 T6c): the rows survive the transition as AUDIT
        // history — the correctness property is entirely the epoch key above
        // (the pinned stale-epoch test), and the count below now proves the
        // history is KEPT rather than that it was wiped.
        let left: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM phase_votes WHERE session_id = 's1'")
                .fetch_one(storage.pool())
                .await
                .unwrap();
        assert_eq!(
            left.0, 2,
            "both ballots survive as history (0076) — what 0062 called \
             'deletion, not accumulation' is now carried by the epoch key \
             alone, and the audit rows are the accumulation we chose"
        );
        // 0063: the same transition is what makes the phase survive a restart.
        assert_eq!(
            storage.persisted_ipav_phase("s1").await.unwrap().as_deref(),
            Some("apply"),
            "the transition recorded the phase for the next session start — \
             without this a restart resumes at Investigate and hands a mid-Apply \
             executor 'No Edit, Write, or mutating Bash'"
        );
    }

    /// **A session with no recorded phase reads as Investigate, not as broken.**
    ///
    /// NULL is the state of every session that predates 0063 and of every session
    /// that has never transitioned, so it is the common case rather than an edge
    /// one. Pinned separately because the restore turns three different inputs
    /// into the same answer — NULL, an unparseable tag, and a read error — and a
    /// test of only the happy path would let any of the three become a panic.
    #[tokio::test]
    async fn a_session_that_never_transitioned_restores_to_investigate() {
        let storage = Storage::memory().await.unwrap();
        storage.create_session("s1", "t", None).await.unwrap();

        assert_eq!(
            storage.persisted_ipav_phase("s1").await.unwrap(),
            None,
            "a fresh session has recorded no phase"
        );
        assert_eq!(
            IpavPhase::parse("nonsense").unwrap_or_default(),
            IpavPhase::Investigate,
            "an unparseable tag falls back rather than failing the spawn"
        );

        // And the round trip the restore depends on, for every phase — the tag
        // written is the tag that parses back.
        for phase in [
            IpavPhase::Investigate,
            IpavPhase::Plan,
            IpavPhase::Apply,
            IpavPhase::Verify,
        ] {
            storage
                .set_persisted_ipav_phase("s1", phase.tag())
                .await
                .unwrap();
            let back = storage.persisted_ipav_phase("s1").await.unwrap().unwrap();
            assert_eq!(
                IpavPhase::parse(&back),
                Some(phase),
                "{} must survive the write/read round trip",
                phase.name()
            );
        }
    }

    /// **The seam stays mounted, and the bump stays inside it.**
    ///
    /// The test above never pins its own mount — it calls the seam directly, so
    /// deleting the call from `advance_phase` leaves it green and the epoch dead
    /// again. That is E1 moved up one level, and it is the failure this guard
    /// exists to make impossible.
    ///
    /// rustc does not cover it: a non-`pub` single-caller free fn would raise
    /// `dead_code`, but the test above is a same-file use, so the warning is
    /// silent under `cargo test` and `cargo clippy --all-targets` and appears
    /// only at `cargo build --release` — as a warning, exit 0. Detection at the
    /// last gate is not enforcement.
    ///
    /// Counts the DOTTED / CALL forms on the production half for the reason the
    /// sibling guard above records: a bare-name count measures the prose that
    /// explains the code. Both functions are therefore named BARE in every
    /// comment in this file — see the failure messages.
    #[test]
    fn the_phase_epoch_moves_with_the_phase_and_the_seam_stays_mounted() {
        let src = include_str!("state.rs");
        let prod = src
            .split("mod tests {")
            .next()
            .expect("a split always yields a first part");

        assert_eq!(
            prod.matches("commit_phase_transition(").count(),
            2,
            "exactly one definition and one call. Zero call sites is round 5's \
             E1 one level up: the seam's own test would stay green while the \
             epoch went dead again. If this reads 3, a COMMENT wrote the name \
             with a trailing `(` — name it bare in prose"
        );
        assert_eq!(
            prod.matches(".bump_phase_epoch(").count(),
            1,
            "the epoch bump lives inside the seam and nowhere else. Kept as an \
             exact count, not a floor: migration 0062 is applied and immutable \
             and says the epoch has 'exactly ONE production call site', so a \
             second caller would falsify a claim the tree can never correct. If \
             this reads 2, a COMMENT wrote the name with a leading `.` — name \
             it bare in prose"
        );
    }
}
