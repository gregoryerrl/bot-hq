//! Spawn a `claude-code` subprocess wired up with stream-json IO + the
//! MCP-signaling server. Returns an `AgentHandle` the core layer drives.
//!
//! This module also owns the vocabulary everything downstream of a spawn
//! speaks — `AgentHandle`, `AgentEvent`, `AgentHealth`, `ContextUsage`,
//! `RetryPolicy`, `SpawnConfig`. It was written so a SECOND backend could build
//! against it rather than duplicate a parallel vocabulary; rc3 D9 deleted that
//! backend, and the separation stays because it is what made the deletion a
//! no-op downstream — nothing past `AgentHandle` ever knew which one it had.

use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::LazyLock;
use std::sync::Mutex;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

use crate::agents::events;
use crate::agents::input;
use crate::agents::protocol::{ControlRequest, OutgoingUserMessage};
use crate::storage::{AgentConfig, PersistedMessage};

/// Global registry of live agent and host-command child PIDs. Updated by
/// their owners on spawn and exit. Read
/// by `reap_all_children` from `main.rs`'s panic hook + signal handler
/// so the children get SIGKILL even when the tokio runtime can't be
/// trusted (panic-abort / SIGTERM paths skip Drop chains entirely).
pub static CHILD_PIDS: LazyLock<Mutex<HashSet<u32>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// A participant's process groups, by `(session, slug)`, and whether a Pause
/// holds it (#216, EYES 84548bd0): the process-level Pause for a Claude Code
/// runtime the prompt gate does not guard. The mark is the participant's, not
/// one process's — a runtime that starts while it is set (the supervisor's
/// retry, a replacement) is stopped as it registers, so nothing it starts by
/// itself reaches a model before Resume. Every process the participant owns
/// is listed (a replacement starts before its predecessor exits), and each is
/// signalled by its own group, so continuing one never releases another.
///
/// A process that cannot be stopped — the platform has no stop (Windows), or
/// the signal failed — is ENDED, through its owner's own kill (the
/// [`StopControl`] it registered with: the supervisor kills the very child it
/// waits on, so a recycled pid is never signalled), and the participant's
/// slot keeps its mark on every platform, so a runtime registering under it
/// later is stopped or ended in the same way (EYES 5b805da8).
///
/// A stop is a signal, and one that lands while a process executes another
/// program in its place (a launcher) is lost though `kill` reports success
/// (feedback #250). So after each stop the processes' state is read back, and
/// the signal sent again until it shows ([`read_back`]).
#[derive(Default)]
struct Group {
    members: Vec<Member>,
    frozen: bool,
    readback: StopReadback,
    /// The newest stop's number: only its own reader settles `readback`.
    stop: u64,
    /// A test's stand-in for a platform without a process stop.
    #[cfg(test)]
    no_stop: bool,
    /// How many of a test's next stop signals are lost, `kill` reporting success.
    #[cfg(test)]
    lose_stops: std::cell::Cell<usize>,
}

struct Member {
    pid: u32,
    /// The owner's kill. `None` only for a test's bare process, which is
    /// ended by its group instead.
    end: Option<StopControl>,
    /// Its end was asked for; [`await_ended`] waits for it to unregister.
    ending: bool,
}

static GROUPS: LazyLock<Mutex<HashMap<(String, String), Group>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn groups() -> std::sync::MutexGuard<'static, HashMap<(String, String), Group>> {
    GROUPS.lock().unwrap_or_else(|p| p.into_inner())
}

/// What a Pause did to a participant's processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupStop {
    /// Every process it owns was sent the stop. Whether they stopped is read
    /// back meanwhile: [`await_stopped`].
    Signalled,
    /// A process it owns could not be stopped (Windows, or a failed signal)
    /// and was ended by its owner's kill. The participant is stale until
    /// Resume starts it again; [`await_ended`] confirms the exit.
    Ended,
    /// It owns no process now. Marked: one that starts is stopped (or ended)
    /// as it registers.
    Absent,
}

/// What the state of a participant's processes says of the Pause's stop.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopReadback {
    /// Nothing is owed: no stop was sent, or each process reads stopped.
    #[default]
    Settled,
    /// A stop was sent and is not read back yet.
    Waiting,
    /// A process still ran when [`STOP_READBACK`] was over.
    Unconfirmed,
}

/// How long a stop is read back and sent again. The moment in which one is
/// lost lasts milliseconds; the rest is room for a loaded machine.
pub(crate) const STOP_READBACK: Duration = Duration::from_secs(3);
/// Between two reads.
const STOP_READ_EVERY: Duration = Duration::from_millis(10);

#[derive(Clone, Copy)]
enum GroupSignal {
    Stop,
    Continue,
    Kill,
}

/// Signal a whole process group. `false` where the platform cannot (Windows
/// has no stop or continue) or the signal failed.
fn signal_group(pid: u32, signal: GroupSignal) -> bool {
    #[cfg(unix)]
    {
        let sig = match signal {
            GroupSignal::Stop => libc::SIGSTOP,
            GroupSignal::Continue => libc::SIGCONT,
            GroupSignal::Kill => libc::SIGKILL,
        };
        // SAFETY: kill(2) is thread-safe; -pid targets the group the child
        // leads (process_group(0) at spawn).
        unsafe { libc::kill(-(pid as i32), sig) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, signal);
        false
    }
}

impl Group {
    fn stop(&self, pid: u32) -> bool {
        #[cfg(test)]
        if self.no_stop {
            return false;
        }
        #[cfg(test)]
        if self.lose_stops.get() > 0 {
            self.lose_stops.set(self.lose_stops.get() - 1);
            return true;
        }
        signal_group(pid, GroupSignal::Stop)
    }

    /// The processes the Pause's stop is owed by: not those being ended.
    fn held(&self) -> Vec<u32> {
        self.members.iter().filter(|m| !m.ending).map(|m| m.pid).collect()
    }
}

/// A stop was just sent to `group`: read its processes' state back on a thread
/// of its own, sending the stop again to one that runs, until each reads
/// stopped, [`STOP_READBACK`] is over, or a newer stop or Resume takes over.
fn read_back(session: &str, agent: &str, group: &mut Group) {
    static STOPS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let stop = STOPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    group.stop = stop;
    group.readback = StopReadback::Waiting;
    let key = (session.to_string(), agent.to_string());
    let until = std::time::Instant::now() + STOP_READBACK;
    let reader = std::thread::Builder::new().name("pause-readback".into()).spawn(move || loop {
        std::thread::sleep(STOP_READ_EVERY);
        // The read itself is made without the lock: on Linux it goes through
        // every process of the machine.
        let Some(held) = groups().get(&key).filter(|g| g.frozen && g.stop == stop).map(Group::held) else { return };
        let mut running = super::stop_state::running(&held);
        let mut g = groups();
        let Some(group) = g.get_mut(&key).filter(|g| g.frozen && g.stop == stop) else { return };
        // One that ended meanwhile, or is being ended, is owed no stop.
        let held = group.held();
        running.retain(|pid| held.contains(pid));
        if running.is_empty() {
            group.readback = StopReadback::Settled;
            return;
        }
        if std::time::Instant::now() >= until {
            warn!(session = %key.0, agent = %key.1, ?running, "a Pause's stop was not confirmed: these processes do not read stopped");
            group.readback = StopReadback::Unconfirmed;
            return;
        }
        for pid in running {
            // A failure here is a group that just ended, which the next read sees.
            group.stop(pid);
        }
    });
    if let Err(e) = reader {
        warn!(session, agent, error = %e, "a Pause's stop could not be read back");
        group.readback = StopReadback::Unconfirmed;
    }
}

/// What the Pause of `session` still waits for from its stops: `Waiting`
/// while one is read back, else `Unconfirmed` when one was not confirmed.
pub(crate) fn stop_readback(session: &str) -> StopReadback {
    let g = groups();
    let of_session = || g.iter().filter(|((s, _), group)| s == session && group.frozen).map(|(_, group)| group.readback);
    [StopReadback::Waiting, StopReadback::Unconfirmed].into_iter().find(|state| of_session().any(|r| r == *state)).unwrap_or_default()
}

/// Wait until the stop sent to `agent` is read back. `true` when each of its
/// processes reads stopped (or a Resume ended the stop), `false` when one
/// still ran at the end.
pub(crate) async fn await_stopped(session: &str, agent: &str) -> bool {
    let key = (session.to_string(), agent.to_string());
    loop {
        match groups().get(&key).filter(|g| g.frozen).map(|g| g.readback) {
            None | Some(StopReadback::Settled) => return true,
            Some(StopReadback::Unconfirmed) => return false,
            // The reader ends by itself, within its bound.
            Some(StopReadback::Waiting) => {}
        }
        tokio::time::sleep(STOP_READ_EVERY).await;
    }
}

impl Member {
    /// End this process through its owner (or, for a test's bare process,
    /// its group). Marks it `ending` for [`await_ended`].
    fn end(&mut self) {
        self.ending = true;
        match &self.end {
            Some(end) => end.end_for_pause(),
            None => {
                signal_group(self.pid, GroupSignal::Kill);
            }
        }
    }
}

/// Register a runtime's process under its participant, with its owner's kill.
pub(crate) fn register_owned_group(session: &str, agent: &str, pid: u32, end: Option<StopControl>) {
    let mut g = groups();
    let group = g.entry((session.to_string(), agent.to_string())).or_default();
    let mut member = Member { pid, end, ending: false };
    let signalled = group.frozen && group.stop(pid);
    if group.frozen && !signalled {
        warn!(session, agent, pid, "a runtime that started while its participant is held by a Pause could not be stopped; ending it");
        // Not left running unseen while paused: ended, as a failed stop is.
        member.end();
    }
    group.members.push(member);
    if signalled {
        // Just spawned, it may be executing its program at this very moment.
        read_back(session, agent, group);
    }
}

/// A test's bare process, ended by its group when it must be.
#[cfg(test)]
pub(crate) fn register_group(session: &str, agent: &str, pid: u32) {
    register_owned_group(session, agent, pid, None);
}

pub(crate) fn unregister_group(session: &str, agent: &str, pid: u32) {
    let mut g = groups();
    let key = (session.to_string(), agent.to_string());
    if let Some(group) = g.get_mut(&key) {
        group.members.retain(|m| m.pid != pid);
        if group.members.is_empty() {
            group.readback = StopReadback::Settled;
            if !group.frozen {
                g.remove(&key);
            }
        }
    }
}

/// Stop every process `agent` owns in `session` until [`continue_groups`] —
/// ending, through its owner, any that cannot be stopped — and mark the
/// participant so a runtime it starts meanwhile is held too.
pub(crate) fn stop_group(session: &str, agent: &str) -> GroupStop {
    let mut g = groups();
    let group = g.entry((session.to_string(), agent.to_string())).or_default();
    group.frozen = true;
    if group.members.is_empty() {
        return GroupStop::Absent;
    }
    let mut ended = false;
    let mut signalled = false;
    for pid in group.held() {
        if group.stop(pid) {
            signalled = true;
        } else {
            warn!(session, agent, pid, "a Pause could not stop this runtime's process; ending it");
            if let Some(member) = group.members.iter_mut().find(|m| m.pid == pid) {
                member.end();
            }
            ended = true;
        }
    }
    if signalled {
        read_back(session, agent, group);
    }
    if ended || group.members.iter().any(|m| m.ending) { GroupStop::Ended } else { GroupStop::Signalled }
}

/// Wait until every process of `agent` whose end was asked for has exited —
/// its owner unregisters it only after reaping it. `false` at the deadline.
pub(crate) async fn await_ended(session: &str, agent: &str, deadline: tokio::time::Instant) -> bool {
    let key = (session.to_string(), agent.to_string());
    loop {
        let pending = groups().get(&key).is_some_and(|g| g.members.iter().any(|m| m.ending));
        if !pending {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Continue every stopped participant of `session` and clear the marks.
/// Returns `(continued, failed)` processes; one that cannot be continued is
/// ended through its owner (it would otherwise stay stopped with its mark
/// gone), and its participant starts again through the stale-session path.
pub(crate) fn continue_groups(session: &str) -> (usize, usize) {
    let mut g = groups();
    let (mut continued, mut failed) = (0, 0);
    g.retain(|(s, agent), group| {
        if s != session {
            return true;
        }
        if group.frozen {
            group.frozen = false;
            group.readback = StopReadback::Settled;
            for member in group.members.iter_mut().filter(|m| !m.ending) {
                if signal_group(member.pid, GroupSignal::Continue) {
                    continued += 1;
                } else {
                    failed += 1;
                    warn!(session = %s, agent = %agent, pid = member.pid, "a stopped runtime could not be continued; ending it");
                    member.end();
                }
            }
        }
        !group.members.is_empty()
    });
    (continued, failed)
}

/// Does a Pause STOP `agent`'s processes (rather than end them)? Not on
/// Windows, which has no process stop.
pub(crate) fn stops_processes(session: &str, agent: &str) -> bool {
    #[cfg(test)]
    if groups().get(&(session.to_string(), agent.to_string())).is_some_and(|g| g.no_stop) {
        return false;
    }
    let _ = (session, agent);
    cfg!(unix)
}

/// Make `agent` of `session` behave as on a platform with no process stop.
#[cfg(test)]
pub(crate) fn simulate_no_stop(session: &str, agent: &str) {
    groups().entry((session.to_string(), agent.to_string())).or_default().no_stop = true;
}

/// Lose the next `n` stop signals to `agent` of `session`, as a process that is
/// executing another program does.
#[cfg(all(test, unix))]
pub(crate) fn lose_stops(session: &str, agent: &str, n: usize) {
    groups().entry((session.to_string(), agent.to_string())).or_default().lose_stops.set(n);
}

/// Is `agent` of `session` marked stopped?
#[cfg(test)]
pub(crate) fn group_stopped(session: &str, agent: &str) -> bool {
    groups().get(&(session.to_string(), agent.to_string())).is_some_and(|g| g.frozen)
}

/// A test's stand-in runtime: its group is killed when this drops, so a
/// failing assertion never leaves a stopped or ticking process behind.
#[cfg(all(test, unix))]
pub(crate) struct ReapGroup(pub u32);

#[cfg(all(test, unix))]
impl Drop for ReapGroup {
    fn drop(&mut self) {
        signal_group(self.0, GroupSignal::Kill);
    }
}

/// Check the fixture group with the same observer Pause uses.
#[cfg(all(test, unix))]
pub(crate) fn fixture_group_reads_stopped(pgid: u32) -> bool {
    super::stop_state::running(&[pgid]).is_empty()
}

/// A test's stand-in runtime in a group of its own: it writes a line to `out`
/// every 20 ms, and it has written one when this returns. macOS's `/bin/sh`
/// starts by executing itself again as bash, and a stop that lands in that
/// moment is lost though `kill` reports success (#237, #240): a test that
/// stops the process must not send its signal before the loop runs.
#[cfg(all(test, unix))]
pub(crate) fn spawn_ticker(out: &std::path::Path) -> std::process::Child {
    use std::os::unix::process::CommandExt;
    let child = crate::process::command("sh")
        .arg("-c")
        .arg(format!("while :; do echo t >> '{}'; sleep 0.02; done", out.display()))
        .process_group(0)
        .spawn()
        .unwrap();
    let reap = ReapGroup(child.id());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !std::fs::metadata(out).is_ok_and(|m| m.len() > 0) {
        assert!(std::time::Instant::now() < deadline, "the stand-in runtime wrote nothing in 10 s");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    std::mem::forget(reap); // the caller's from here
    child
}

/// The processes `agent` of `session` owns.
#[cfg(test)]
pub(crate) fn groups_of(session: &str, agent: &str) -> Vec<u32> {
    groups().get(&(session.to_string(), agent.to_string())).map(|g| g.members.iter().map(|m| m.pid).collect()).unwrap_or_default()
}

/// Sync, signal-safe child reaper. Walks the registered PIDs and
/// force-kills each via the per-platform `kill_child` (unix SIGKILL /
/// Windows TerminateProcess) — no tokio, no async, no Drop chain.
///
/// Uses `try_lock` (not `lock`) so the panic hook can't deadlock against
/// a spawn-in-progress on another thread, and so a same-thread panic
/// mid-`insert()` doesn't recurse. Worst case on contention: one
/// cleanup cycle skipped — preferable to a hang.
pub fn reap_all_children() {
    let pids = match CHILD_PIDS.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    // Gated-command owners unregister and reap under this same lock. Do not
    // copy PIDs out: they could be reaped/reused before the later signal.
    // Agent owners still have their older reap-then-remove ordering.
    for &pid in pids.iter() {
        kill_child(pid);
    }
}

/// Force-kill one child by PID. Best-effort: a kill that fails (process
/// already gone, access denied) is skipped, matching the unix kill(2)
/// semantics of ignoring the return value.
#[cfg(unix)]
pub(crate) fn kill_child(pid: u32) {
    // SAFETY: libc::kill is async-signal-safe + thread-safe; valid pids are
    // u32 from std/tokio's child.id() which fits in i32 for every realistic
    // process number on darwin/linux. We signal `-pid` — the process GROUP
    // led by `pid`. Every agent is spawned as a group leader
    // (`process_group(0)`), so this reaps its tool children (npm/pytest/
    // dev-servers) too; they'd otherwise reparent to init and survive.
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

/// Windows twin of the SIGKILL path. OpenProcess/TerminateProcess are
/// plain Win32 calls, callable from any thread including a panic hook —
/// no async-signal-safety concept applies on Windows. A NULL handle
/// (process already exited, or access denied) is skipped. Note Windows
/// has no kill-children-on-parent-exit semantics, so this walk is just
/// as load-bearing here as the unix one (Ghost-Brian).
#[cfg(windows)]
pub(crate) fn kill_child(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, TerminateProcess, PROCESS_TERMINATE,
    };
    // SAFETY: handle is null-checked before use and closed exactly once;
    // TerminateProcess on a PROCESS_TERMINATE handle is documented
    // thread-safe.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !handle.is_null() {
            TerminateProcess(handle, 1);
            CloseHandle(handle);
        }
    }
}

/// Liveness of an agent's retry supervisor, surfaced to the UI as a health dot
/// (B2). Plain enum — the serializable Tauri payload is built at the
/// `tauri_events` boundary via [`AgentHealth::as_str`], so the agents layer
/// stays free of `specta`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentHealth {
    /// Running normally.
    Running,
    /// Hit a transient API error; backing off + auto-resuming.
    Retrying,
    /// Mid-turn but silent too long — no tokens/tool events while busy with no
    /// tool in flight (e.g. an upstream "HTTP 200 empty/malformed" loop the
    /// supervisor can't classify as a retryable status). Recoverable: clears to
    /// Running on the next event (Batch 7 stall watchdog).
    Stalled,
    /// Supervisor gave up — permanent error / exhausted retries / exited.
    Dead,
}

impl AgentHealth {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentHealth::Running => "running",
            AgentHealth::Retrying => "retrying",
            AgentHealth::Stalled => "stalled",
            AgentHealth::Dead => "dead",
        }
    }
}

/// High-level events a session-orchestrator consumes from an agent.
#[derive(Debug, Clone)]
pub enum AgentEvent {
    RuntimeIdle(super::turn_status::RuntimeIdle),
    /// Claude Code echoed a stdin message (`--replay-user-messages`): it
    /// accepted that prompt into the conversation. Carries the message's
    /// `uuid` — a dealt page's id (#216). A prompt a hook blocked is not
    /// echoed.
    PromptEchoed(String),
    /// Retry startup observation. The pump publishes it before acknowledging;
    /// no model work resumes against an old effort record.
    EffortObserved {
        current: Option<super::effort::EffortPair>,
        /// Success says whether the interrupted turn may continue. A held
        /// session still records the observation, but leaves the child idle.
        acknowledged: tokio::sync::watch::Sender<Option<std::result::Result<bool, String>>>,
    },
    /// Plain prose chunk from the assistant.
    Text(String),
    /// Characters the participant wrote that arrived as a thinking block and
    /// so are not posted (`events::UnpostedLines`, feedback #244). The count
    /// alone: the pump keeps it until the participant is told.
    Unposted { chars: u64 },
    /// claude-code closed a turn that never ran (`ResultEvent::ran_no_turn`).
    /// It ends nothing: a page dealt meanwhile still waits for its own turn.
    NoTurnRan,
    /// What the provider reported of the account's limit windows, by itself
    /// in this participant's stream. The pump keeps it; no turn reads it.
    Meters(Vec<crate::core::provider_limits::MeterReading>),
    /// Text that is NOT the model's speech: claude-code's own synthetic
    /// message (`message.model == "<synthetic>"` — an API error, a usage
    /// limit) and this supervisor's notes. Persisted as a system notice that
    /// names the participant, never as the participant talking (feedback #17:
    /// "API Error: Connection refused" read as the reviewer saying it).
    Notice(String),
    /// Such a message where the CLI also names what the request failed on.
    /// `status` is the HTTP status when it says one. Built by [`AgentEvent::api_error`].
    ApiError {
        class: super::api_error::ApiErrorClass,
        status: Option<u16>,
        text: String,
    },
    /// Agent invoked a tool (typically `ask_user_choice` or `mark_awaiting_user`).
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    /// Tool call's result echoed back into the conversation (after MCP fulfilled it).
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
    },
    /// Agent finished its turn (the `result` stream event).
    TurnComplete {
        stop_reason: Option<String>,
        subtype: Option<String>,
        /// True when the turn FAILED — `result.is_error`, a non-`success`
        /// subtype, or a populated `api_error_status` (e.g. an API 400). A
        /// failed turn's buffered text must NOT be peer-forwarded: forwarding
        /// it bounces the error to the peer, the peer replies, and that
        /// re-triggers the failing agent — an unbounded error-spam loop
        /// (Rain on the DeepSeek gateway, 2026-05-29).
        is_error: bool,
        /// Upstream API HTTP status when the turn failed on an API error
        /// (e.g. `529` Overloaded, `503`, `429`). `None` on success or on a
        /// non-API failure. The retry supervisor reads this to decide whether
        /// the failure is transient (auto-resume) or permanent (surface it).
        api_error_status: Option<u16>,
        /// What this turn's `result` event said about the context window —
        /// **including when it said nothing usable** (rc3 P7).
        ///
        /// It was `Option<ContextUsage>`, which threw the absences away: a
        /// gateway that never reports `contextWindow` and an agent that never
        /// finished a turn both arrived as `None`, so the question "does the
        /// window arrive at all on that provider" was unanswerable after the
        /// fact. [`ContextReport::usable`] is still the meter's reading, and it
        /// is derived rather than carried alongside, so the two cannot disagree.
        context: ContextReport,
    },
    /// System/init event — agent is ready and reporting its session metadata.
    /// (The wire `SystemEvent::Init` also carries `model`/`cwd`, but no
    /// consumer reads them, so they are not forwarded here.)
    Init {
        session_id: Option<String>,
        /// The CLI's `apiKeySource` — `none` for a subscription login.
        api_key_source: Option<String>,
    },
    /// How many background tasks the participant's claude-code process has
    /// RUNNING — its own count, from `background_tasks_changed`, updated
    /// whenever the set changes. Not speech and not a turn: the pump reads it
    /// to know when stopping a self-started turn would also cancel live
    /// background work (claude-code's interrupt cancels the process's
    /// background agents with the turn).
    BackgroundTasks { running: usize },
    /// Which claude-code runs this participant (`claude_code_version` of its
    /// `init`). Not speech and no turn: the pump names it in a log line.
    CliVersion(String),
    /// Codex: where to look for commands that run outside a turn. Codex
    /// reports no count of them, so the driver hands out its app-server's
    /// process tree once, at its start. Not speech and not a turn.
    CommandTree(std::sync::Weak<crate::agents::codex::spawn::CommandTree>),
    /// One API call's prompt size, mid-turn (B1e): the point-in-time `usage`
    /// of a top-level `assistant` message, summed as the context numerator is.
    /// Not speech and not a turn boundary; the pump compares it with the last
    /// reported window and writes the handoff reminder's due file when a
    /// context-row threshold is crossed inside a turn.
    AssistantUsage { used_tokens: u64 },
    /// claude-code compacted the participant's context (`compact_boundary`):
    /// everything before is now a summary. Not speech and not a turn — it can
    /// arrive before a dealt turn's first event, in the middle of a turn, or in
    /// a turn nobody dealt. The pump announces it to the ring and re-arms the
    /// context warnings. Token counts are claude-code's own, when it sent them.
    Compacted {
        /// `"auto"` (the context filled) or `"manual"` (`/compact`).
        trigger: Option<String>,
        pre_tokens: Option<u64>,
        post_tokens: Option<u64>,
    },
    /// bot-hq's own post-compaction hook ran and printed this participant's
    /// handoff file (`agents::handoff`) — the stream's `hook_response` for
    /// `SessionStart:compact`, recognised by the file's marker. It precedes the
    /// [`Self::Compacted`] it belongs to. `has_doc` is false when the file was
    /// the "you have no handoff doc" text.
    HandoffInjected { has_doc: bool },
    /// A runtime that puts the handoff back itself (Codex, through
    /// `thread/inject_items`) was refused: the same text is held for the
    /// front of the participant's next dealt page. `has_doc` as above;
    /// `words` counts the user's messages held with it. Precedes the
    /// [`Self::Compacted`] it belongs to.
    HandoffHeld { has_doc: bool, words: Option<usize> },
    /// The NEXT completion ends this ring turn, as the connector knows it: an
    /// interrupted Codex turn reported ahead of a queued newer turn. The driver
    /// sends it right before that completion; the supervisor may forward its
    /// own `Health` between the two, so the pump keeps it until a completion
    /// takes it. The interrupt stamp may already name the newer turn (a Pause
    /// after its page was published), so it is not the completion's owner
    /// here (review cad2bba9). State, not speech.
    EndedTurnEpoch(u64),
    /// The second post-compaction hook printed the user's own words since this
    /// participant's handoff doc was last written (`agents::handoff::
    /// render_user_words`), recognised by its marker; `count` is how many
    /// messages it carried. Precedes the [`Self::Compacted`] it belongs to.
    UserWordsInjected { count: usize },
    /// Process exited. Carries exit-status string for log/observability.
    Exited(String),
    /// Retry-supervisor liveness transition (B2), relayed by the participant's
    /// pump to the UI as a health dot. Not produced by the stream-json translator —
    /// emitted directly by `supervise` at running/retrying/dead transitions.
    Health(AgentHealth),
}

impl AgentEvent {
    /// An [`AgentEvent::ApiError`]. The line of a refusal is made fit to be
    /// shown here, once: a mark, an event and a halt take it as it is.
    pub fn api_error(class: super::api_error::ApiErrorClass, status: Option<u16>, text: String) -> Self {
        let text = match class {
            super::api_error::ApiErrorClass::Refused => super::api_error::shown_line(&text),
            _ => text,
        };
        Self::ApiError { class, status, text }
    }
}

/// How full an agent's context window is, as of its last completed turn.
///
/// Raw components rather than a bare percentage: the UI wants "620K / 1M" in a
/// tooltip alongside "62%", and a pre-divided float throws that away. The
/// division is trivial; the operands are not recoverable.
///
/// Two properties worth knowing before building on this:
/// - **Stale mid-turn.** Only refreshed on a `result` event, so it describes
///   the last *completed* turn, not the in-flight one.
/// - **Non-monotonic.** claude-code auto-compacts, which makes `used_tokens`
///   drop. Do not treat a decrease as a bug or design a UI that assumes the
///   number only climbs.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextUsage {
    /// Model id the figures belong to (the `modelUsage` map key).
    pub model: String,
    /// `inputTokens + cacheReadInputTokens + cacheCreationInputTokens`.
    ///
    /// Cached tokens are included deliberately: caching changes what a token
    /// *costs*, not whether it *occupies the window*. Omitting them
    /// under-reports by orders of magnitude (2 vs 23,957 on a measured turn).
    pub used_tokens: u64,
    /// The model's total context window, straight from `contextWindow`.
    /// Guaranteed non-zero — a zero or absent value yields `None` upstream
    /// rather than a division by zero.
    pub context_window: u64,
}

impl ContextUsage {
    /// Occupancy in the range 0.0..=1.0 (values >1.0 are possible in principle
    /// and are the caller's problem to clamp for display).
    /// Test-only since round 7 (2026-08-17): no production caller — kept as a test seam, not shipped.
    #[cfg(test)]
    pub fn fraction(&self) -> f64 {
        self.used_tokens as f64 / self.context_window as f64
    }
}

/// Why a `result` event's context figures are, or are not, a meter reading.
///
/// Recorded per reading (rc3 P7) because the three failures are different
/// facts about the provider, and a bare "no reading" conflates them with an
/// agent that simply has not finished a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextVerdict {
    /// Both operands present and plausible — the meter moves.
    Usable,
    /// No `modelUsage` entry carried a non-zero `contextWindow`. **This is the
    /// one the 2026-08-12 `Prompt is too long` incident needs distinguished:**
    /// a participant whose provider never sends a window has no meter at all,
    /// so nothing could have warned anyone.
    NoWindow,
    /// A window arrived, but the point-in-time `usage` object did not, so there
    /// is no numerator.
    NoUsage,
    /// `used_tokens` overshoots the reported window by more than the plausible
    /// band — the provider's denominator is wrong, not the agent's occupancy,
    /// and dividing by it produces a confident 100% that means nothing.
    ImplausibleWindow,
}

impl ContextVerdict {
    /// The stored form (`context_readings.verdict`).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Usable => "usable",
            Self::NoWindow => "no_window",
            Self::NoUsage => "no_usage",
            Self::ImplausibleWindow => "implausible_window",
        }
    }
}

/// Everything one `result` event reported about the context window, usable or
/// not — the raw operands plus the verdict on them (rc3 **P7**).
///
/// **The operands are kept even when they are unusable.** An implausible
/// window is still what the provider said, and a reading with a numerator but
/// no denominator still tells you the prompt size. Persisting the raw figures
/// is what makes "what was its context doing before it died" answerable after
/// the session is closed; a pre-divided percentage, or a `None`, is not
/// recoverable.
///
/// Nothing here substitutes a configured `models.context_window` for a missing
/// report. Whether it SHOULD is exactly the question this record exists to
/// settle with evidence, and filling it in as though it were measured would
/// destroy that evidence.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextReport {
    /// The `modelUsage` key the figures were read from. `None` when no entry
    /// carried a usable window.
    pub model: Option<String>,
    /// `input_tokens + cache_read_input_tokens + cache_creation_input_tokens`
    /// off the point-in-time `usage` object. `None` when that object is absent.
    pub used_tokens: Option<u64>,
    /// `contextWindow` exactly as reported, including an implausible one.
    /// `None` when absent or zero.
    pub reported_window: Option<u64>,
    pub verdict: ContextVerdict,
}

impl ContextReport {
    /// A report from a `result` event that carried no usable window.
    pub fn none(verdict: ContextVerdict) -> Self {
        Self {
            model: None,
            used_tokens: None,
            reported_window: None,
            verdict,
        }
    }

    /// The meter's reading, or `None` when this turn did not produce one.
    ///
    /// **Derived, never carried beside the operands.** The UI's figure and the
    /// recorded figures are then the same numbers by construction — the pairing
    /// that used to be two fields is the class of drift that shipped three
    /// wrong context numerators.
    pub fn usable(&self) -> Option<ContextUsage> {
        if self.verdict != ContextVerdict::Usable {
            return None;
        }
        Some(ContextUsage {
            model: self.model.clone()?,
            used_tokens: self.used_tokens?,
            context_window: self.reported_window?,
        })
    }
}

/// Classify an upstream API HTTP status as transient (worth an automatic
/// resume + retry) vs. permanent (surface to the user — retrying won't help).
///
/// Transient: overload / rate-limit / gateway / timeout statuses that usually
/// clear on their own within seconds — `408` request timeout, `425` too early,
/// `429` rate limit, `500` internal, `502` bad gateway, `503` unavailable,
/// `504` gateway timeout, `529` overloaded (the Anthropic "API Error:
/// Overloaded" that stranded a session 2026-06-01). Everything else — notably
/// `400`/`401`/`403`/`404`/`413`/`422` — is a permanent/semantic failure where
/// a blind retry just re-fails (e.g. the DeepSeek system-role 400).
pub fn is_transient_api_error(status: u16) -> bool {
    matches!(status, 408 | 425 | 429 | 500 | 502 | 503 | 504 | 529)
}

#[derive(Debug, Clone)]
pub struct SpawnConfig {
    pub agent_name: String,
    pub config: AgentConfig,
    /// Path to a file holding the assembled system prompt, passed via
    /// `--append-system-prompt-file`. Routing the multi-KB prompt through a file
    /// (not an inline arg) keeps the command line under Windows' 32,767-char
    /// `CreateProcessW` limit. Cross-platform safe.
    pub system_prompt_path: PathBuf,
    pub mcp_config_path: Option<PathBuf>,
    pub working_dir: Option<PathBuf>,
    /// Override the claude binary (for tests). Defaults to `"claude"`.
    pub claude_bin: Option<String>,
    /// Session this agent belongs to. Exported as `BOT_HQ_SESSION_ID` so
    /// the git pre-push hook can resolve session-scoped approvals.
    pub session_id: String,
    /// claude-code session UUID to resume (per-agent, captured from a prior
    /// spawn's `init` stream-json event and persisted on the bot-hq session
    /// row). When Some, the command line gains `--resume <uuid>` so the
    /// child picks up its previous conversation. When None, claude assigns
    /// a fresh UUID — we capture that one in the next `init` event.
    pub resume_session_id: Option<String>,
    /// Project name (CL / policy key) this session targets, if any. Threaded so
    /// HANDS's injected hooks resolve the project's policy at tool-call time
    /// (push/commit gates; the Tool Gate keyword list itself is global, not
    /// per-project). `None` for the projectless singleton.
    pub project: Option<String>,
    /// bot-hq data dir — the injected PreToolUse hook needs it to resolve the
    /// project's policy at tool-call time.
    pub data_dir: PathBuf,
    // `session_effort` / `session_ultracode` lived here and are GONE. They were
    // the participant's own D12 columns (`p.effort` / `p.ultracode`) carried down
    // under a name that said "session", and their only production readers were
    // the precedence overlay + exclusion rule that `build_command` used to run.
    // `reconcile_spawn_knobs` now runs that at the caller, which holds `Storage`
    // and can therefore RECORD the result; `overrides` below arrives already
    // reconciled.
    /// This participant's invite-time capability snapshot, read from
    /// `session_participants` at spawn.
    ///
    /// It is what decides the child's PERMISSION POSTURE in [`build_command`] —
    /// previously `cfg.agent_name == "rain"`. A role holding
    /// [`Capability::EditFiles`] gets bypass mode plus the Tool Gate hook; a
    /// role without it gets `dontAsk` + the read-only allow/deny lists. That is
    /// the same split the name check made (the seeded HANDS set holds
    /// `edit_files`, the seeded EYES set does not) sourced from the role
    /// instead of from who the agent is.
    ///
    /// [`ResolvedCapabilities::Unreadable`] takes the RESTRICTIVE branch — see
    /// that type for why every gated decision fails closed.
    pub capabilities: crate::agents::ResolvedCapabilities,
    /// This participant's Claude-config overrides, already resolved against its
    /// ROLE (`claude_config::resolve_agent_overrides`).
    ///
    /// Resolved by the caller rather than here because the key is a role slug
    /// and only the spawn path has the roster to reach one. It arrives resolved
    /// for the same reason the system prompt does: `build_command` and
    /// `spawn_agent_for` each used to load and resolve the store separately off
    /// `agent_name`, which is two reads that can disagree and two places for a
    /// key to go stale — and both went stale at once when slugs became
    /// role-derived.
    pub overrides: crate::claude_config::AgentOverride,
    /// Blank the claude CLI's own commit and PR attribution for this
    /// participant (feedback #90). Resolved by the caller from the session's
    /// policy (`Policy::forbids_cli_attribution`): when the policy forbids a
    /// word the CLI's trailer contains, the CLI would otherwise instruct the
    /// agent to write a commit the `commit-msg` hook refuses. `false` leaves
    /// the CLI's default alone.
    pub blank_cli_attribution: bool,
    /// Give a Claude participant that may not edit the reads of `gh api`,
    /// `git stash` and `git apply`, judged by a hook, in place of three whole
    /// bans. Set only when its Claude Code refuses a call whose hook fails
    /// ([`hook_failure_blocks`]). No effect on an editing participant, nor on
    /// Codex, whose own hook decides.
    pub opened_reads: bool,
    /// The participant's claude-code refuses a call whose hook stalls or dies
    /// ([`hook_failure_blocks`]); then the Tool Gate's hook asks for that.
    pub hook_failure_blocks: bool,
    /// Claude Code's sandbox for this participant (#217 C2b-3), prepared by
    /// the caller when the session's policy says `on`
    /// (`policy::sandbox_settings::prepare`, which refuses the spawn when it
    /// cannot be); `build_command` puts it into the participant's
    /// `--settings`. `None`: no sandbox, the settings exactly as before.
    pub sandbox: Option<crate::policy::sandbox_settings::SandboxSettings>,
    /// The participant's hook ticket (#217 C2b-2,
    /// `signaling::bridge::hook_answers`), carried to its runtime as
    /// `BOT_HQ_HOOK_TICKET` so a git hook inside its sandbox can ask the app
    /// for signed answers. Derived from this spawn's MCP secret; `None` for a
    /// spawn that registers none.
    pub hook_ticket: Option<String>,
    /// The user MCP servers this participant's mcp-config forwards, by name —
    /// the keys of the map `core::session::user_mcp_servers_for_agent` chose,
    /// after the capability and the role's overrides (feedback #141). Only the
    /// restricted posture reads it: under `dontAsk` a forwarded server's tools
    /// are denied unless `mcp__<name>` is allowed, so the config file alone
    /// would hand a role a server it cannot call (an editing role runs in
    /// bypass mode, which allows every forwarded tool already). Empty for a
    /// Codex participant (no claude mcp-config).
    pub forwarded_mcp: Vec<String>,
    /// The Claude config dir this participant is spawned into — the child's
    /// `CLAUDE_CONFIG_DIR` — or `None` for the CLI's default `~/.claude`.
    /// Decided by the caller from the participant's spawn snapshot
    /// (`core::session::resolve_participant_account`), never from the model
    /// row at resume time: claude-code's session store lives inside the dir,
    /// so a `--resume` anywhere else starts blank.
    pub account_dir: Option<String>,
    /// The account signed in to that dir at THIS spawn (email, organisation
    /// id), as the CLI reported it — carried to the pump so a usage limit is
    /// marked against the account answering now, not the one recorded at
    /// the participant's first spawn (a `/login` swap in between would land
    /// the new account's limit on the old one — EYES 69979e2f). `None` for a
    /// gateway participant or when the status could not be read.
    pub account_email: Option<String>,
    pub account_org: Option<String>,
    /// The Codex connector's own settings (`agents::codex::spawn::CodexSpawn`)
    /// when this participant's model row runs through Codex; `None` for
    /// claude-code. `spawn_supervised_agent` picks the spawn function by it.
    pub codex: Option<crate::agents::codex::spawn::CodexSpawn>,
}

/// Inherited environment that would pick the child's credential or billing
/// for it, cleared from every spawn before bot-hq sets its own (spec §6: build
/// the child env explicitly, never inherit auth-related variables blindly).
/// Names, never a prefix: `CLAUDE_CODE_SILENT_TURN_REMINDER` is deliberately
/// inherited, and a user may export `CLAUDE_CODE_MAX_OUTPUT_TOKENS`. The list
/// is what the 2.1.284 binary reads for auth/billing (EYES, strings over the
/// binary): the two API credentials and the OAuth token (+ its refresh and
/// file-descriptor forms), the config-dir pointer itself, the Console-profile
/// sign-in (`ANTHROPIC_PROFILE` / `ANTHROPIC_CONFIG_DIR` — API billing), the
/// cloud-provider switches (billing off the subscription), and the base URL,
/// which `build_command` sets only for a gateway model and which an
/// inherited value would otherwise reach a first-party participant through.
pub const AUTH_ENV_SCRUB: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_PROFILE",
    "ANTHROPIC_CONFIG_DIR",
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR",
    "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];

/// Make the child's account explicit: clear every inherited auth/billing
/// variable ([`AUTH_ENV_SCRUB`]), then point `CLAUDE_CONFIG_DIR` at the
/// account's dir when it is not the default. **Call it before any env of
/// bot-hq's own** — `Command`'s env is last-write-wins, so a scrub that ran
/// after the model row's `ANTHROPIC_AUTH_TOKEN` would delete the gateway
/// credential (pinned by `a_gateway_models_token_survives_the_account_scrub`).
pub fn apply_account_env(cmd: &mut Command, account_dir: Option<&str>) {
    for name in AUTH_ENV_SCRUB {
        cmd.env_remove(name);
    }
    if let Some(dir) = account_dir.filter(|d| !d.is_empty()) {
        cmd.env("CLAUDE_CONFIG_DIR", dir);
    }
}

/// The login command for a config dir, as the user runs it in their own
/// terminal — in this machine's shell (`agents::account_setup`, which the
/// Model dialog's commands come from too). `--claudeai` is the subscription
/// sign-in; the interactive `/login` menu also offers the Console path, which
/// is API billing (spec goal 4).
pub fn login_command(account_dir: &str) -> String {
    crate::agents::account_setup::login_command(crate::agents::account_setup::Shell::host(), account_dir)
}

/// What `claude auth status --json` said about a config dir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthProbe {
    /// A signed-in account. `auth_method` is the CLI's word (`claude.ai` for a
    /// subscription); the identity fields are what it reported.
    LoggedIn {
        auth_method: Option<String>,
        email: Option<String>,
        org_id: Option<String>,
        subscription_type: Option<String>,
    },
    /// The CLI answered and the dir holds no credential.
    LoggedOut,
    /// The CLI could not be asked, or its answer could not be read: a launch
    /// error, the timeout, or a body that is not the JSON shape. **Never
    /// "logged out"** — a spawn goes ahead and the CLI reports its own error.
    Unreadable(String),
}

/// How long `claude auth status` may take before the spawn stops waiting on
/// it. The probe is a CLI start with no model call (about a second measured);
/// a hung probe must not keep a session from starting.
pub const AUTH_STATUS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Read a dir's sign-in state from the CLI's own report. `claude auth status
/// --json` makes no model call and costs no quota (probed on 2.1.284, gate
/// `a7e94fdd`), which is why it is the login check: a `claude -p` ping cannot
/// tell a limited account from a logged-out one. The dir is checked to exist
/// first — the CLI creates a missing one on contact.
pub async fn auth_status(claude_bin: &str, account_dir: Option<&str>) -> AuthProbe {
    if let Some(dir) = account_dir.filter(|d| !d.is_empty()) {
        if !std::path::Path::new(dir).is_dir() {
            return AuthProbe::LoggedOut;
        }
    }
    let mut cmd = auth_status_command(claude_bin, account_dir);
    match tokio::time::timeout(AUTH_STATUS_TIMEOUT, cmd.output()).await {
        Ok(Ok(out)) => parse_auth_status(&String::from_utf8_lossy(&out.stdout)),
        Ok(Err(e)) => AuthProbe::Unreadable(format!("couldn't launch claude: {e}")),
        Err(_) => AuthProbe::Unreadable(format!(
            "claude auth status did not answer within {}s",
            AUTH_STATUS_TIMEOUT.as_secs()
        )),
    }
}

/// The same fixed, account-isolated probe for launch and controller reads.
pub(crate) fn auth_status_command(claude_bin: &str, account_dir: Option<&str>) -> Command {
    let mut cmd = crate::process::tokio_command(claude_bin);
    crate::appimage_env::scrub_tokio(&mut cmd);
    apply_account_env(&mut cmd, account_dir);
    cmd.args(["auth", "status", "--json"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    cmd
}

/// The JSON half of [`auth_status`], decided from the fields `loggedIn` and
/// `authMethod` — never from the process exit code, which a shell pipeline
/// reported wrongly in the probe that measured this shape. Anything that is
/// not the shape is [`AuthProbe::Unreadable`].
pub fn parse_auth_status(body: &str) -> AuthProbe {
    let v: serde_json::Value = match serde_json::from_str(body.trim()) {
        Ok(v) => v,
        Err(e) => return AuthProbe::Unreadable(format!("claude auth status: {e}")),
    };
    let Some(logged_in) = v.get("loggedIn").and_then(|b| b.as_bool()) else {
        return AuthProbe::Unreadable("claude auth status: no loggedIn field".into());
    };
    let field = |k: &str| v.get(k).and_then(|s| s.as_str()).map(str::to_string);
    let auth_method = field("authMethod");
    if !logged_in || auth_method.as_deref() == Some("none") {
        return AuthProbe::LoggedOut;
    }
    AuthProbe::LoggedIn {
        auth_method,
        email: field("email"),
        org_id: field("orgId"),
        subscription_type: field("subscriptionType"),
    }
}

/// One participant's stdin, reachable only with a receipt for a row in THIS
/// participant's session.
///
/// The sender is private and the public way in is [`deliver`](Self::deliver),
/// which takes a [`PersistedMessage`]. That is the whole point of the type:
/// before B5 Task 2 the host paths pushed a `String` at an agent with no row
/// behind it, so what the agent read was invisible to the user, and nothing but
/// discipline stopped the next one. Now the argument has to be proof of a row.
///
/// A `ParticipantInput` built from a channel of your own is harmless — it
/// writes to that channel, not to an agent. The only senders that reach a live
/// subprocess come from [`spawn_agent`].
#[derive(Clone, Debug)]
pub struct ParticipantInput {
    /// The session whose rows this stdin accepts — see [`deliver`](Self::deliver).
    ///
    /// `Arc<str>` to match [`PersistedMessage::session_id`], so the compare is
    /// against the same representation and a clone of this input (the watchdog
    /// and the turn sequencer each hold one) is a refcount bump.
    session_id: Arc<str>,
    tx: mpsc::Sender<OutgoingUserMessage>,
    latest: Arc<std::sync::Mutex<Option<super::turn_status::TurnPage>>>,
    /// Advanced only when the ring actually releases this input's holder.
    recovered_epoch: Arc<super::turn_status::Recovered>,
}

/// The ring always knows the deal number, even when a missing pump cell is
/// the reason the completion came back unbound.
pub(crate) struct PageEpoch<'a> {
    pub number: u64,
    pub cell: Option<&'a std::sync::atomic::AtomicU64>,
    /// The page's id, minted by the caller when the page carries a page line
    /// (#216): the stdin message's `uuid`, which Claude Code echoes when it
    /// accepts the prompt. `None`: a fresh one, and no page line.
    pub id: Option<uuid::Uuid>,
    /// Called once, when the page has its place in the input and before anybody
    /// can take it from there; never for a page that does not go out.
    pub handing_over: Option<&'a (dyn Fn() + Send + Sync)>,
}

/// The exact text one turn page puts on a participant's stdin: the page line
/// when the page has an id the prompt gate knows it by (#216), the preface (why
/// bot-hq ended the last turn, the reviewer's digest, what was not posted),
/// then the batch. One definition, because the prompt
/// gate compares a dealt page with this text byte for byte.
pub(crate) fn turn_page_text(page_id: Option<&uuid::Uuid>, preface: Option<&str>, msgs: &[PersistedMessage]) -> String {
    let page = PersistedMessage::wire_batch(msgs);
    let body = match preface {
        Some(p) if !p.is_empty() => format!("{p}{}{page}", crate::storage::WIRE_JOIN),
        _ => page,
    };
    match page_id {
        Some(id) => format!("{}{body}", crate::core::prompt_gate::page_line(&id.to_string())),
        None => body,
    }
}

impl ParticipantInput {
    pub(crate) fn new(
        session_id: impl Into<Arc<str>>,
        tx: mpsc::Sender<OutgoingUserMessage>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            tx,
            latest: Default::default(),
            recovered_epoch: Default::default(),
        }
    }

    /// Write a persisted row to this participant's stdin. Returns whether it
    /// landed: `false` means either the receipt was for another session or the
    /// input pump has exited (the subprocess is gone). Neither is something a
    /// caller here can remediate — but several want to log or skip a busy-flag
    /// flip, so it is reported rather than swallowed.
    ///
    /// The wire is [`PersistedMessage::wire`] and nothing else. A caller with
    /// something to add to the text has to add it to the ROW, before the insert.
    ///
    /// ## The session-scope check lives here, and only here
    ///
    /// A receipt carries the session its row was written into, and delivering it
    /// into a DIFFERENT session's agent wires one session's text into another's
    /// process while the row sits in the wrong channel. The check used to sit on
    /// `SessionHandle::send_to_all`, which was the only caller that knew both
    /// ids — and that left two receipt-carrying routes past it:
    /// `SessionAgent::deliver`, and the three-hop
    /// `agent.handle.input().deliver(&receipt)` reachable through three `pub`
    /// items. Receipt-gated is not scope-gated, and those two were receipt-gated
    /// only.
    ///
    /// Both of those routes END here, so this is the narrow point: give the
    /// stdin its own session id and every receipt-carrying write is compared,
    /// with one copy of the comparison. (`send_to_all` and `SessionAgent::deliver`
    /// were deleted in round 7 as callerless; every remaining route is this one.)
    ///
    /// Be exact about the size of the claim. Within this type there are four
    /// writes to `tx` — this one, [`deliver_batch`](Self::deliver_batch) and
    /// the private [`relay`](Self::relay) (`send_unrouted`, the fourth, went
    /// with the router) — so what holds is: **every write to a participant's
    /// stdin that carries a receipt is scope-checked.** `deliver_batch` is the
    /// other receipt-carrying one and runs this same comparison per row. `relay`
    /// carries no receipt and puts no row on record: it has one call site that
    /// authors its own text — see `relay`'s doc. **One unrecorded
    /// stdin writes, not one.** Neither is touched here.
    ///
    /// And this is a check on the receipt, not on the channel. Two capabilities
    /// have to be told apart, because they are not equally reachable:
    ///
    /// - **Minting an input under a session id of your choosing** is reachable
    ///   from OUTSIDE this crate, not just in-crate as this paragraph used to
    ///   say. `ParticipantInput::new` is `pub(crate)`, but
    ///   [`AgentHandle::from_parts`] is `pub`, re-exported from `crate::agents`,
    ///   takes the session id as a plain parameter, and
    ///   [`AgentHandle::input`] hands the result back — so any consumer of the
    ///   `bot_hq` lib target (`tests/` included) can mint one. Compiled and run
    ///   as an integration test before this was written; it needs no
    ///   `pub(crate)` item.
    /// - **Pointing that input at a LIVE agent's stdin** additionally needs that
    ///   agent's raw `Sender<OutgoingUserMessage>`, and no public API returns
    ///   one: the field on this type is private, so is `AgentHandle::input_tx`,
    ///   and no function anywhere in the crate has that sender as a return type.
    ///   The senders that reach a subprocess are created inside [`spawn_agent`]
    ///   and `spawn_supervised_agent`, so misfiling one stays a build-time
    ///   obligation on those two — the same obligation
    ///   [`crate::core::sequencer::SequencerDeps::inputs`] carries for its map
    ///   keys.
    ///
    /// So an outside forge writes into its own channel (harmless, as the type
    /// doc says); an in-crate one can write into another agent's. What this
    /// check rules out, in both cases, is a receipt from session B reaching an
    /// input constructed for session A.
    ///
    /// Drops rather than panics, and warns. A mismatch is a routing bug in the
    /// caller; the containment that matters is that the wrong agent does not
    /// read it, and killing the process on top of that helps nobody. It cannot
    /// pass silently: the row is already written, so the text is still in its
    /// own channel and the warning names both sides.
    pub async fn deliver(&self, msg: &PersistedMessage) -> bool {
        if msg.session_id() != &*self.session_id {
            warn!(
                session = %self.session_id,
                receipt_session = %msg.session_id(),
                message_id = msg.message_id(),
                "refusing to deliver a receipt from another session"
            );
            return false;
        }
        self.send_page(msg.wire(), None).await
    }

    /// Write a whole BATCH of persisted rows to this participant's stdin as ONE
    /// message. Returns whether it landed, on the same terms as
    /// [`deliver`](Self::deliver).
    ///
    /// ## Why this exists, and why it is not a loop over `deliver`
    ///
    /// One [`OutgoingUserMessage`] is one stream-json line
    /// ([`pump_inputs`](crate::agents::input::pump_inputs)), and claude-code
    /// opens a TURN on the first line it reads. So delivering a nine-row backlog
    /// row-at-a-time did not hand the participant nine rows to read — it handed
    /// it one row and then interrupted it eight times, mid-turn. Measured across
    /// four sessions on 2026-08-13: the user's own message arrived somewhere
    /// other than the front of the batch **37 times out of 44**, including row 9
    /// of 9. One session's reviewer spent its turn on a peer's test run while the
    /// user's actual instruction sat unread at the end of the batch.
    ///
    /// Coalescing is therefore not a performance tweak. It is what makes the
    /// order the ring already establishes — ascending id, so the newest row last
    /// — the order the participant actually reads in.
    ///
    /// ## All or nothing, deliberately
    ///
    /// A mismatched receipt refuses the WHOLE batch rather than skipping that
    /// row. A mismatch is a routing bug in the caller (see
    /// [`deliver`](Self::deliver)); delivering the remainder would put a
    /// partially-correct transcript in front of the agent, which is harder to
    /// reason about than none of it. Same for the send: it either lands whole or
    /// not at all, and the caller's cursor moves accordingly.
    ///
    /// An empty batch sends nothing and reports success — there is no row to
    /// fail to deliver. The turn path never calls it that way (it returns on an
    /// empty page first), so this is a total function rather than a live case.
    ///
    /// ## The receipt gate
    ///
    /// This is the FOURTH write to `tx` in this type, and the second one that
    /// carries receipts — see the size-of-the-claim paragraph on
    /// [`deliver`](Self::deliver). It is scope-checked per receipt, so the claim
    /// there is unchanged in substance: every write to a participant's stdin
    /// that carries a receipt is compared against the channel it is for.
    pub async fn deliver_batch(&self, msgs: &[PersistedMessage]) -> bool {
        self.deliver_batch_prefaced(None, msgs).await
    }

    /// [`deliver_batch`](Self::deliver_batch) with a host-authored PREFACE in
    /// front of the page — the reviewer's turn digest (feedback #76), which is
    /// not a row and carries no receipt. The same one write, the same
    /// all-or-nothing: the preface goes out only with a page it belongs to,
    /// never on its own (an empty page sends nothing, preface or not).
    pub async fn deliver_batch_prefaced(&self, preface: Option<&str>, msgs: &[PersistedMessage]) -> bool {
        self.deliver_turn_page(preface, msgs, None).await
    }

    pub(crate) async fn deliver_turn_page(
        &self,
        preface: Option<&str>,
        msgs: &[PersistedMessage],
        epoch: Option<PageEpoch<'_>>,
    ) -> bool {
        // Checked BEFORE anything is sent, across the whole batch, so a bad row
        // in the middle cannot leave a prefix on the wire.
        for msg in msgs {
            if msg.session_id() != &*self.session_id {
                warn!(
                    session = %self.session_id,
                    receipt_session = %msg.session_id(),
                    message_id = msg.message_id(),
                    batch = msgs.len(),
                    "refusing to deliver a batch containing a receipt from another session"
                );
                return false;
            }
        }
        if msgs.is_empty() {
            return true;
        }
        let page_id = epoch.as_ref().and_then(|e| e.id);
        self.send_page(turn_page_text(page_id.as_ref(), preface, msgs), epoch).await
    }

    pub(crate) fn request_idle(&self, epoch: u64) {
        if let Some(page) = self
            .latest
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            page.request_idle(epoch);
        }
    }

    pub(crate) fn recovered_epoch(&self) -> Arc<super::turn_status::Recovered> {
        self.recovered_epoch.clone()
    }

    pub(crate) fn retire_if_idle(&self, epoch: u64) -> bool {
        let latest = self.latest.lock().unwrap_or_else(|p| p.into_inner());
        if latest.as_ref().is_some_and(|page| page.claim_idle(epoch)) {
            self.recovered_epoch.retire(epoch);
            return true;
        }
        false
    }

    pub(crate) fn matches_hook(&self, epoch: u64, call: super::turn_status::HookCall<'_>) -> bool {
        self.latest.lock().unwrap_or_else(|p| p.into_inner()).as_ref()
            .is_some_and(|page| page.matches_hook(epoch, call))
    }

    #[cfg(test)]
    pub(crate) fn confirmed_idle(&self, epoch: u64) -> bool {
        self.latest
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|page| page.confirmed_idle(epoch))
    }

    async fn send_page(
        &self,
        text: String,
        epoch: Option<PageEpoch<'_>>,
    ) -> bool {
        let Ok(permit) = self.tx.reserve().await else {
            return false;
        };
        let mut msg = OutgoingUserMessage::text(text);
        let mut latest = self.latest.lock().unwrap_or_else(|p| p.into_inner());
        // Cancellation while waiting for capacity leaves the previous deal in
        // force. Once reserved, publishing and sending have no suspension point.
        if let Some(epoch) = epoch {
            msg.page = Some(match epoch.id {
                Some(id) => super::turn_status::TurnPage::with_id(epoch.number, id),
                None => super::turn_status::TurnPage::new(epoch.number),
            });
            if let Some(cell) = epoch.cell {
                cell.store(epoch.number, std::sync::atomic::Ordering::Release);
            }
            if let Some(handing_over) = epoch.handing_over {
                handing_over();
            }
        }
        *latest = msg.page.clone();
        permit.send(msg);
        true
    }

    /// True once the receiving half is gone — a permanent API error or an
    /// exhausted retry budget drops the supervisor's receiver.
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }

    /// Hand a message to the CURRENT incarnation. Private to this module
    /// because it is supervisor plumbing, not a send.
    ///
    /// Only the supervisor's forwarding call is re-pointing. The other caller
    /// authors input, under a recording contract of its own:
    ///
    /// - the bridge in [`supervise`]'s select, which forwards whatever came off
    ///   `out_input_rx`. That message WAS authored one channel upstream, and if
    ///   it arrived via [`deliver`](Self::deliver) it has a row behind it. Pure
    ///   re-pointing;
    /// - the `pending_nudge` write at the top of `supervise`'s outer loop. That
    ///   string is authored INSIDE `supervise`, where the transient-API retry
    ///   sets it, and nothing in this file writes it to storage — `supervise`
    ///   holds no `Storage` at all. So the resumed child reads a `[bot-hq]`
    ///   instruction that appears in no channel and no transcript.
    ///
    /// That makes the nudge the one ungated, unrecorded write to a
    /// participant's stdin (`send_unrouted`, once the other, went with the
    /// router) — see the size-of-the-claim paragraph on [`deliver`](Self::deliver).
    /// Recording it means giving `supervise` a way to write a row, which it has
    /// no dependency on today; it is noted here rather than fixed.
    async fn relay(
        &self,
        msg: OutgoingUserMessage,
    ) -> Result<(), mpsc::error::SendError<OutgoingUserMessage>> {
        self.tx.send(msg).await
    }
}

/// Driver handle for one running agent subprocess.
pub struct AgentHandle {
    /// Public process label for matching a hook to the child that called it.
    /// It grants nothing. The supervisor updates it on each retry.
    pub(crate) hook_runtime: Arc<std::sync::atomic::AtomicU64>,
    pub effort_control: super::effort::EffortControl,
    incarnation: Arc<crate::agents::incarnation::Incarnation>,
    stopped: Option<StopObserver>,
    pub name: String,
    pub event_rx: mpsc::Receiver<AgentEvent>,
    /// Private so the only way to this agent's stdin is [`AgentHandle::input`],
    /// which hands back a [`ParticipantInput`] — receipt-gated by construction.
    input_tx: ParticipantInput,
    /// Out-of-band stdin channel for `control_request` interrupts (the cancel
    /// path). Separate from `input_tx` so an interrupt preempts queued user
    /// messages, exactly as the binary's control protocol expects.
    pub control_tx: mpsc::Sender<ControlRequest>,
    kill_tx: Arc<Mutex<Option<StopSender>>>,
    /// The turn epoch that was live the last time bot-hq ITSELF interrupted this
    /// agent (`NO_INTERRUPT_EPOCH` = never). Shared with the agent's pump, which
    /// reads it when a turn completes `is_error:true`: claude-code reports an
    /// aborted turn as an error (`result` with `terminal_reason:
    /// "aborted_streaming"`, `is_error:true` — `signaling/protocol.rs`), so
    /// without this a user Pause or the agent's own `halt` was indistinguishable
    /// from an API failure, and two of them in a row fired the pump's
    /// "turns are failing back-to-back … close the session" halt over the reason
    /// the agent had just declared (measured 3× on 2026-08-17, every one false).
    ///
    /// Keyed on the EPOCH rather than a bare flag on purpose: an interrupt to an
    /// idle agent is a documented harmless no-op (the typed-Send preempt fires
    /// it at every agent), and a flag set with no turn in flight would survive to
    /// swallow the NEXT turn's genuine error. The epoch stamped while idle is the
    /// one this agent last completed with, which no future completion can carry.
    interrupted_epoch: Arc<std::sync::atomic::AtomicU64>,
}

/// [`AgentHandle::interrupted_epoch`]'s "never interrupted" value.
pub const NO_INTERRUPT_EPOCH: u64 = u64::MAX;

/// None is still running; a terminal result is sent after connector cleanup
/// and child wait, independently of a possibly full event channel.
pub(crate) type StopObserver = tokio::sync::watch::Receiver<Option<std::result::Result<(), String>>>;

#[derive(Clone, Copy, Debug)]
pub(crate) enum StopCause {
    Permanent,
    Pause,
}

pub(crate) enum StopSender {
    Plain(oneshot::Sender<()>),
    Owned(oneshot::Sender<StopCause>),
}

#[derive(Clone)]
pub(crate) struct StopControl {
    incarnation: Arc<crate::agents::incarnation::Incarnation>,
    kill: Arc<Mutex<Option<StopSender>>>,
    stopped: Option<StopObserver>,
}

impl StopControl {
    pub fn kill(&self) {
        self.end(StopCause::Permanent);
    }

    pub(crate) fn end_for_pause(&self) {
        self.end(StopCause::Pause);
    }

    fn end(&self, cause: StopCause) {
        self.incarnation.stop_commands("parent process stopped",None,true);
        match self.kill.lock().unwrap_or_else(|p| p.into_inner()).take() {
            Some(StopSender::Plain(tx)) => { let _ = tx.send(()); }
            Some(StopSender::Owned(tx)) => { let _ = tx.send(cause); }
            None => {}
        }
    }
    /// Wait for the runtime's cleanup receipt, without asking it to stop.
    pub async fn wait_stopped(&self, timeout: Duration) -> std::result::Result<(), String> {
        let observer = self.stopped.clone().ok_or("runtime has no shutdown observer")?;
        tokio::time::timeout(timeout, observe_stop(observer)).await
            .map_err(|_| "runtime shutdown was not acknowledged before the deadline".to_string())?
    }
    pub async fn retire_and_wait(&self, timeout: Duration) -> std::result::Result<(), String> {
        self.incarnation.retire().await;
        self.kill();
        let observer = self.stopped.clone().ok_or("runtime has no shutdown observer")?;
        tokio::time::timeout(timeout, observe_stop(observer)).await
            .map_err(|_| "runtime shutdown was not acknowledged before the deadline".to_string())?
    }
}

async fn observe_stop(mut observer: StopObserver) -> std::result::Result<(), String> {
    loop {
        if let Some(result) = observer.borrow().clone() { return result; }
        observer.changed().await.map_err(|_| "runtime stopped reporting before shutdown was acknowledged".to_string())?;
    }
}

impl AgentHandle {
    pub(crate) fn stop_control(&self) -> StopControl {
        StopControl { incarnation: self.incarnation.clone(), kill: self.kill_tx.clone(), stopped: self.stopped.clone() }
    }
    pub(crate) fn with_stop_observer(mut self, observer: StopObserver) -> Self {
        self.stopped = Some(observer);
        self
    }

    pub async fn wait_stopped(&self) -> std::result::Result<(), String> {
        let observer = self.stopped.clone().ok_or("runtime has no shutdown observer")?;
        observe_stop(observer).await
    }

    /// Stop the owned runtime and wait for its cleanup receipt. A missing,
    /// failed or timed-out receipt is NOT proof of shutdown.
    pub async fn stop_and_wait(&mut self, timeout: Duration) -> std::result::Result<(), String> {
        self.kill();
        tokio::time::timeout(timeout, self.wait_stopped()).await
            .map_err(|_| "runtime shutdown was not acknowledged before the deadline".to_string())?
    }

    pub async fn retire_and_wait(&mut self, timeout: Duration) -> std::result::Result<(), String> {
        self.incarnation.retire().await;
        self.stop_and_wait(timeout).await
    }
    /// The host-write fence shared with THIS handle's pump, never re-derived
    /// from a slug. A model/account replacement gets a fresh handle and fence.
    pub fn incarnation(&self) -> Arc<crate::agents::incarnation::Incarnation> {
        Arc::clone(&self.incarnation)
    }

    /// Revoke/drain host writers before requesting process termination. This
    /// is not an OS exit acknowledgement; publication must also settle the
    /// process lifecycle. Ordinary kill/Drop retain their normal pump cleanup.
    /// Do not hold a registry lock (such as AppState.sessions) that admitted
    /// callbacks need while awaiting this drain.
    pub async fn retire(&mut self) {
        self.incarnation.retire().await;
        self.kill();
    }
    /// Assemble a handle from channels a caller owns, rather than from a spawn.
    ///
    /// **Its production caller was the native loop, which rc3 D9 deleted.** What
    /// still uses it is `core::session`'s test scaffolding, and it stays `pub`
    /// for the same reason it was written: an alternative agent implementation
    /// needs a way in, and the handle is a pure channel struct so anything that
    /// produces one plugs into `supervise` and the participant's pump unchanged.
    /// `kill_tx` stays private, hence this constructor.
    ///
    /// `session_id` is the session this agent belongs to, and it is what
    /// [`ParticipantInput::deliver`] compares a receipt against. It is a
    /// parameter rather than something read off the channels because the
    /// channels carry no identity — the caller is the last place that knows.
    /// The Codex connector uses `from_channels` to receive the stop cause.
    /// This constructor keeps the original untyped signal for other callers.
    pub fn from_parts(
        name: String,
        session_id: impl Into<Arc<str>>,
        event_rx: mpsc::Receiver<AgentEvent>,
        input_tx: mpsc::Sender<OutgoingUserMessage>,
        control_tx: mpsc::Sender<ControlRequest>,
        kill_tx: oneshot::Sender<()>,
    ) -> Self {
        Self::from_channels(name, session_id, event_rx, input_tx, control_tx, StopSender::Plain(kill_tx))
    }

    pub(crate) fn from_channels(
        name: String,
        session_id: impl Into<Arc<str>>,
        event_rx: mpsc::Receiver<AgentEvent>,
        input_tx: mpsc::Sender<OutgoingUserMessage>,
        control_tx: mpsc::Sender<ControlRequest>,
        kill_tx: StopSender,
    ) -> Self {
        Self {
            name,
            hook_runtime: new_hook_runtime(),
            effort_control: Default::default(),
            stopped: None,
            event_rx,
            input_tx: ParticipantInput::new(session_id, input_tx),
            control_tx,
            kill_tx: Arc::new(Mutex::new(Some(kill_tx))),
            interrupted_epoch: Arc::new(std::sync::atomic::AtomicU64::new(NO_INTERRUPT_EPOCH)),
            incarnation: crate::agents::incarnation::Incarnation::new(),
        }
    }

    /// This agent's stdin. Clone it to hand a long-lived task (the idle
    /// watchdog, the turn sequencer) its own way in — every clone carries
    /// the session id with it, so a clone is still scope-checked as well as
    /// receipt-gated. Those are two different guarantees: see
    /// [`ParticipantInput::deliver`].
    pub fn input(&self) -> &ParticipantInput {
        &self.input_tx
    }

    /// Best-effort kill. Idempotent (subsequent calls no-op).
    pub fn kill(&mut self) {
        self.stop_control().kill();
    }

    /// Best-effort interrupt: queue a `control_request` to abort the in-flight
    /// turn WITHOUT killing the process (warm cache, no `--resume`). Returns
    /// whether it was queued; a full or closed control channel returns `false`
    /// and the caller escalates to [`kill`](Self::kill). `request_id` correlates
    /// the `control_response` ACK.
    ///
    /// Private on purpose: the only way to interrupt from outside is
    /// [`interrupt_at`](Self::interrupt_at), which records the epoch — so a
    /// caller cannot compile the version that forgets to. Core reaches it via
    /// `core::session::SessionAgent::interrupt`.
    fn interrupt(&self, request_id: impl Into<String>) -> bool {
        self.control_tx
            .try_send(ControlRequest::interrupt(request_id))
            .is_ok()
    }

    /// [`interrupt`](Self::interrupt), recording the turn epoch that is live for
    /// this agent as it happens, so the pump can tell the aborted turn's
    /// `is_error` completion from a real failure. Every host-side interrupt of a
    /// participant goes through `core::session::SessionAgent::interrupt`, which
    /// supplies the epoch off the participant's own cell.
    pub fn interrupt_at(&self, request_id: impl Into<String>, epoch: u64) -> bool {
        let request_id = request_id.into();
        self.incarnation.stop_commands(&request_id,Some(epoch),false);
        self.interrupted_epoch
            .store(epoch, std::sync::atomic::Ordering::Release);
        self.interrupt(request_id)
    }

    /// The cell [`interrupt_at`](Self::interrupt_at) writes — handed to this
    /// agent's pump at spawn.
    pub fn interrupted_epoch(&self) -> Arc<std::sync::atomic::AtomicU64> {
        Arc::clone(&self.interrupted_epoch)
    }
}

impl Drop for AgentHandle {
    fn drop(&mut self) {
        self.kill();
    }
}

pub async fn spawn_agent(cfg: SpawnConfig) -> Result<AgentHandle> {
    ensure_claude_runnable(cfg.claude_bin.as_deref().unwrap_or("claude"))?;
    let cmd = build_command(&cfg);
    spawn_with_command(cfg, cmd).await
}

pub(crate) const HOOK_RUNTIME_ENV: &str = "BOT_HQ_RUNTIME_ID";

pub(crate) fn new_hook_runtime() -> Arc<std::sync::atomic::AtomicU64> {
    Arc::new(std::sync::atomic::AtomicU64::new(uuid::Uuid::new_v4().as_u64_pair().1))
}

async fn spawn_with_command(cfg: SpawnConfig, mut cmd: Command) -> Result<AgentHandle> {
    let hook_runtime = new_hook_runtime();
    cmd.env(HOOK_RUNTIME_ENV, hook_runtime.load(std::sync::atomic::Ordering::Relaxed).to_string());

    let (event_tx, event_rx) = mpsc::channel::<AgentEvent>(256);
    let (input_tx, input_rx) = mpsc::channel::<OutgoingUserMessage>(64);
    let (control_tx, control_rx) = mpsc::channel::<ControlRequest>(8);
    let (kill_tx, kill_rx) = oneshot::channel::<StopCause>();
    let (stopped_tx, stopped_rx) = tokio::sync::watch::channel(None);

    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Put each agent (and every tool child it spawns via Bash — npm/pytest/
    // dev-servers) in its OWN process group, so a cancel/close/crash-reap can
    // kill the whole group instead of just the parent. Without this, a
    // long-running tool child reparents to init on kill and keeps running
    // (CPU, file locks). `process_group(0)` makes the child a group LEADER
    // with PGID == its PID, so the registered `child.id()` doubles as the
    // group id; the kill paths signal `-pid`. Unix-only — Windows job-object
    // reaping is a tracked follow-up (the single-PID `kill_child` stands in).
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.as_std_mut().process_group(0);
    }

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "spawning claude-code for agent {}; bin={}",
            cfg.agent_name,
            cfg.claude_bin.as_deref().unwrap_or("claude")
        )
    })?;

    // Register PID for crash-path reaping. None on platforms that don't
    // expose pids (we only ship darwin/linux) or after the child has
    // already been reaped — the registration is best-effort either way.
    let child_pid = child.id();
    // The handle's kill and incarnation exist before the process registers,
    // so a Pause that must end it reaches it through its owner (#216).
    let kill_tx = Arc::new(Mutex::new(Some(StopSender::Owned(kill_tx))));
    let incarnation = crate::agents::incarnation::Incarnation::new();
    if let Some(pid) = child_pid {
        CHILD_PIDS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(pid);
        let end = StopControl { incarnation: incarnation.clone(), kill: kill_tx.clone(), stopped: Some(stopped_rx.clone()) };
        register_owned_group(&cfg.session_id, &cfg.agent_name, pid, Some(end));
    }

    let stdin = child.stdin.take().context("subprocess missing stdin")?;
    let stdout = child.stdout.take().context("subprocess missing stdout")?;
    let stderr = child.stderr.take().context("subprocess missing stderr")?;

    let replies = super::effort::ClaudeReplies::new();
    let effort_control = super::effort::EffortControl::claude(replies.clone(), control_tx.clone(), cfg.config.base_url.is_some());
    let turns = Arc::new(std::sync::Mutex::new(super::turn_status::RuntimeTurns::default()));
    tokio::spawn(events::pump_events_with_controls(stdout, event_tx.clone(), Some(replies), Some(turns.clone())));
    tokio::spawn(events::pump_stderr(stderr, cfg.agent_name.clone()));
    tokio::spawn(input::pump_inputs_observed(
        stdin,
        input_rx,
        control_rx,
        cfg.agent_name.clone(),
        Some(turns.clone()),
    ));

    let event_tx_for_lifecycle = event_tx.clone();
    let agent_name = cfg.agent_name.clone();
    let group_session = cfg.session_id.clone();
    #[cfg(unix)]
    let participant = child_pid.map(super::descendant_stop::Participant::register);
    tokio::spawn(async move {
        #[cfg(unix)]
        let mut detached = None;
        let (result, message) = tokio::select! {
            _cause = kill_rx => {
                info!(agent = %agent_name, "kill signalled");
                #[cfg(unix)]
                if let (Ok(StopCause::Permanent), Some(owner)) = (_cause, participant.as_ref()) {
                    detached = Some(owner.before_group().await);
                }
                // Reap the whole process group, not just the leader: tool
                // children the agent spawned via Bash share its PGID and would
                // otherwise reparent to init and keep running. SIGKILL the
                // group (`-pid`, valid because process_group(0) made the child
                // a group leader), then let tokio reap the leader zombie.
                #[cfg(unix)]
                if let Some(pid) = child_pid {
                    // SAFETY: kill(2) is thread-safe; -pid targets the group.
                    unsafe { libc::kill(-(pid as i32), libc::SIGKILL); }
                }
                let _ = child.start_kill();
                let result = child.wait().await.map(|_| ()).map_err(|e| format!("waiting for killed child: {e}"));
                (result, "killed by supervisor".to_string())
            }
            res = child.wait() => {
                let msg = match &res {
                    Ok(status) => format!("status={status:?}"),
                    Err(e) => format!("wait error: {e}"),
                };
                warn!(agent = %agent_name, msg = %msg, "agent exited");
                (res.map(|_| ()).map_err(|e| format!("waiting for child: {e}")), msg)
            }
        };
        #[cfg(unix)]
        drop(participant);
        if let Some(pid) = child_pid {
            CHILD_PIDS.lock().unwrap_or_else(|p| p.into_inner()).remove(&pid);
            unregister_group(&group_session, &agent_name, pid);
        }
        // The stdout and stdin tasks can outlive child.wait(). Invalidate
        // their idle evidence before the supervisor can install a retry.
        turns.lock().unwrap_or_else(|p| p.into_inner()).retire();
        #[cfg(unix)]
        if let Some(list) = detached { list.after_group().await; }
        let _ = stopped_tx.send(Some(result));
        let _ = event_tx_for_lifecycle.send(AgentEvent::Exited(message)).await;
    });

    info!(agent = %cfg.agent_name, "agent spawned");

    Ok(AgentHandle {
        name: cfg.agent_name,
        hook_runtime,
        effort_control,
        stopped: Some(stopped_rx),
        event_rx,
        input_tx: ParticipantInput::new(cfg.session_id, input_tx),
        control_tx,
        kill_tx,
        interrupted_epoch: Arc::new(std::sync::atomic::AtomicU64::new(NO_INTERRUPT_EPOCH)),
        incarnation,
    })
}

/// Retry policy for the agent supervisor: how many consecutive transient API
/// failures to absorb (auto-resume) before surfacing the error and stopping,
/// plus the backoff schedule between attempts. A successful turn resets the
/// budget.
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    pub max_retries: u32,
    pub base_delay: Duration,
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        // ~2s, 4s, 8s, 16s, 30s — ≈60s of patience over 5 attempts, which
        // comfortably outlasts a typical Anthropic "Overloaded" blip, then
        // gives up with a clear message so a real outage doesn't loop forever.
        Self {
            max_retries: 5,
            base_delay: Duration::from_secs(2),
            max_delay: Duration::from_secs(30),
        }
    }
}

impl RetryPolicy {
    /// Backoff before the Nth retry (1-based): `base * 2^(n-1)`, capped at
    /// `max_delay`.
    pub fn backoff(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(16);
        self.base_delay
            .saturating_mul(1u32 << shift)
            .min(self.max_delay)
    }
}

/// Spawn an agent under a retry supervisor. The returned `AgentHandle` exposes
/// STABLE event/input channels: when a child dies on a *transient* upstream API
/// error (e.g. `529` Overloaded), the supervisor auto-resumes it
/// (`--resume <uuid>`) with capped backoff and a continue-nudge — transparently
/// to the caller and the peer pump, with no channel rewiring. A permanent error
/// (e.g. `400`), a clean exit, or exhausting `max_retries` ends the supervisor
/// and closes the channels (the peer pump then unwinds on its own).
///
/// The first incarnation is spawned synchronously so spawn failures surface to
/// the caller via `?`, matching `spawn_agent`'s contract.
pub async fn spawn_supervised_agent(cfg: SpawnConfig, policy: RetryPolicy) -> Result<AgentHandle> {
    let (out_event_tx, out_event_rx) = mpsc::channel::<AgentEvent>(256);
    let (out_input_tx, out_input_rx) = mpsc::channel::<OutgoingUserMessage>(64);
    let (out_control_tx, out_control_rx) = mpsc::channel::<ControlRequest>(8);
    let (kill_tx, kill_rx) = oneshot::channel::<StopCause>();
    let (stopped_tx, stopped_rx) = tokio::sync::watch::channel(None);

    let name = cfg.agent_name.clone();
    // Cloned before `cfg` moves into `supervise`. The OUTER handle's stdin is
    // what every caller holds — each respawned incarnation is bridged onto it —
    // so this is the input whose session id has to be right.
    let session_id: Arc<str> = Arc::from(cfg.session_id.as_str());
    let effort_control;
    let hook_runtime;
    // The connector, by the model row's runtime (0102): the Codex driver
    // fills the same handle, so the supervisor and the pump never know which.
    match cfg.config.runtime() {
        crate::agents::runtime::Runtime::Codex => {
            let first = crate::agents::codex::spawn::spawn_codex_agent(cfg.clone()).await?;
            hook_runtime = first.hook_runtime.clone();
            effort_control = first.effort_control.clone();
            let _ = effort_control.status().await;
            tokio::spawn(async move { let result = supervise(
                cfg,
                policy,
                first,
                out_event_tx,
                out_input_rx,
                out_control_rx,
                kill_rx,
                crate::agents::codex::spawn::spawn_codex_agent,
            ).await; let _ = stopped_tx.send(Some(result)); });
        }
        crate::agents::runtime::Runtime::ClaudeCode => {
            let first = spawn_agent(cfg.clone()).await?;
            hook_runtime = first.hook_runtime.clone();
            effort_control = first.effort_control.clone();
            let _ = effort_control.status().await;
            tokio::spawn(async move { let result = supervise(
                cfg,
                policy,
                first,
                out_event_tx,
                out_input_rx,
                out_control_rx,
                kill_rx,
                spawn_agent,
            ).await; let _ = stopped_tx.send(Some(result)); });
        }
    }

    Ok(AgentHandle {
        name,
        hook_runtime,
        effort_control,
        stopped: Some(stopped_rx),
        event_rx: out_event_rx,
        input_tx: ParticipantInput::new(session_id, out_input_tx),
        control_tx: out_control_tx,
        kill_tx: Arc::new(Mutex::new(Some(StopSender::Owned(kill_tx)))),
        interrupted_epoch: Arc::new(std::sync::atomic::AtomicU64::new(NO_INTERRUPT_EPOCH)),
        incarnation: crate::agents::incarnation::Incarnation::new(),
    })
}

async fn stop_current(agent: &mut AgentHandle, cause: Result<StopCause, oneshot::error::RecvError>) -> Result<(), String> {
    let control = agent.stop_control();
    control.end(cause.unwrap_or(StopCause::Permanent));
    control.wait_stopped(Duration::from_secs(30)).await
}

/// Supervisor task body. Bridges one child incarnation at a time onto the
/// stable outer channels, retrying transient API failures. Generic over the
/// respawn fn so the retry logic is testable with fake incarnations.
#[allow(clippy::too_many_arguments)]
async fn supervise<S, Fut>(
    mut cfg: SpawnConfig,
    policy: RetryPolicy,
    first: AgentHandle,
    out_event_tx: mpsc::Sender<AgentEvent>,
    mut out_input_rx: mpsc::Receiver<OutgoingUserMessage>,
    mut out_control_rx: mpsc::Receiver<ControlRequest>,
    mut kill_rx: oneshot::Receiver<StopCause>,
    mut spawn_next: S,
) -> std::result::Result<(), String> where
    S: FnMut(SpawnConfig) -> Fut + Send,
    Fut: std::future::Future<Output = Result<AgentHandle>> + Send,
{
    let agent = cfg.agent_name.clone();
    let effort_control = first.effort_control.clone();
    let hook_runtime = first.hook_runtime.clone();
    let mut incarnation = first;
    let mut consecutive_transient: u32 = 0;
    let mut pending_nudge: Option<String> = None;
    // Disabled once `out_control_rx` closes (handle dropped) so the closed branch
    // can't busy-loop on `None`. The user-input `None` arm tears the loop down first.
    let mut control_open = true;

    // A full event/input queue must not prevent a stop from reaching the
    // child. Await the same shutdown receipt on every cancellation boundary.
    macro_rules! interruptible {
        ($future:expr) => {
            tokio::select! {
                biased;
                cause = &mut kill_rx => return stop_current(&mut incarnation, cause).await,
                value = $future => value,
            }
        };
    }

    loop {
        // A freshly respawned `--resume` child idles until it receives input —
        // nudge it to pick up the interrupted turn.
        // An interrupt queued during readback/publication cancels that private
        // continuation, just as an interrupt takes priority over ordinary input.
        while let Ok(ctl) = out_control_rx.try_recv() {
            if ctl.request.subtype == "interrupt" { pending_nudge = None; }
            let _ = incarnation.control_tx.try_send(ctl);
        }
        if let Some(nudge) = pending_nudge.take() {
            let _ = interruptible!(incarnation.input_tx.relay(OutgoingUserMessage::text(nudge)));
        }

        let mut last_error_status: Option<u16> = None;

        // Bridge this incarnation until its event channel CLOSES. Closure (not
        // the `Exited` event) is the end-of-incarnation signal: the channel
        // closes only once both the stdout pump and the lifecycle task have
        // dropped their senders, so every event — including the final
        // `TurnComplete` carrying the error status — has already been received.
        // This makes classification race-free regardless of Exited/Result order.
        loop {
            tokio::select! {
                biased;
                cause = &mut kill_rx => return stop_current(&mut incarnation, cause).await,
                ctl = out_control_rx.recv(), if control_open => {
                    match ctl {
                        // Relay the interrupt to the CURRENT incarnation's stdin
                        // (follows respawns automatically). Best-effort: a full or
                        // closed control channel just drops it and the cancel path
                        // escalates to SIGKILL. Placed above user input so an
                        // interrupt preempts any queued messages.
                        Some(ctl) => {
                            let _ = incarnation.control_tx.try_send(ctl);
                        }
                        None => control_open = false,
                    }
                }
                msg = out_input_rx.recv() => {
                    match msg {
                        Some(msg) => {
                            if let Err(e) = interruptible!(incarnation.input_tx.relay(msg)) {
                                // The incarnation's stdin pump has died (its
                                // receiver dropped), so the child is now deaf to
                                // ALL input — yet its event channel can stay open
                                // while stdout lingers, so the `None => break`
                                // path below would NOT catch it. Bridging on would
                                // silently drop every user/peer message (the #4
                                // user→HANDS desync, invisible + unrecoverable).
                                // Tear down instead: dropping `out_input_rx` closes
                                // the public sender → `is_stale()` → the next
                                // `ensure_session_started` evicts + respawns.
                                warn!(agent = %agent, error = %e, "incarnation input pump died; terminating supervisor so the session goes stale and respawns");
                                return incarnation.stop_and_wait(Duration::from_secs(30)).await;
                            }
                        }
                        None => {
                            // Caller dropped the handle → tear down.
                            return incarnation.stop_and_wait(Duration::from_secs(30)).await;
                        }
                    }
                }
                ev = incarnation.event_rx.recv() => {
                    match ev {
                        // Suppress Exited: forwarding it would make the peer
                        // pump terminate before a possible retry. Channel close
                        // below is the real signal.
                        Some(AgentEvent::Exited(reason)) => {
                            debug!(agent = %agent, %reason, "incarnation exited; awaiting channel close");
                        }
                        Some(ev) => {
                            match &ev {
                                AgentEvent::Init { session_id: Some(id), .. } => {
                                    cfg.resume_session_id = Some(id.clone());
                                }
                                AgentEvent::TurnComplete { is_error, api_error_status, .. } => {
                                    if *is_error {
                                        last_error_status = *api_error_status;
                                    } else {
                                        // A healthy turn clears the retry budget;
                                        // if we'd been retrying, signal recovery.
                                        if consecutive_transient > 0 {
                                            let _ = interruptible!(out_event_tx.send(AgentEvent::Health(AgentHealth::Running)));
                                        }
                                        consecutive_transient = 0;
                                        last_error_status = None;
                                    }
                                }
                                _ => {}
                            }
                            let _ = interruptible!(out_event_tx.send(ev));
                        }
                        None => break, // incarnation fully ended
                    }
                }
            }
        }

        hook_runtime.store(0, std::sync::atomic::Ordering::Release);
        incarnation.wait_stopped().await?;
        effort_control.disconnected().await;
        let transient = last_error_status
            .map(is_transient_api_error)
            .unwrap_or(false);

        if transient && consecutive_transient < policy.max_retries {
            consecutive_transient += 1;
            let status = last_error_status.unwrap_or(0);
            let delay = policy.backoff(consecutive_transient);
            warn!(
                agent = %agent, status, attempt = consecutive_transient,
                delay_ms = delay.as_millis() as u64,
                "agent hit transient API error; auto-resuming after backoff"
            );
            let _ = interruptible!(out_event_tx.send(AgentEvent::Health(AgentHealth::Retrying)));
            tokio::select! {
                _ = &mut kill_rx => return Ok(()),
                _ = tokio::time::sleep(delay) => {}
            }
            pending_nudge = Some(format!(
                "[bot-hq] Your previous turn was interrupted by a transient upstream API error \
                 (HTTP {status}) and has been automatically resumed. Continue exactly where you \
                 left off — re-issue the action you were about to take. Do NOT repeat work you \
                 already completed or committed."
            ));
            if let Some(pair) = effort_control.retry_pair() {
                cfg.overrides.effort = Some(pair.effort);
                cfg.overrides.ultracode = Some(pair.ultracode);
            }
            match spawn_next(cfg.clone()).await {
                Ok(next) => {
                    hook_runtime.store(next.hook_runtime.load(std::sync::atomic::Ordering::Acquire), std::sync::atomic::Ordering::Release);
                    effort_control.replace_runtime(&next.effort_control).await;
                    incarnation = next;
                    let observed = interruptible!(effort_control.status());
                    let (acknowledged, mut receipt) = tokio::sync::watch::channel(None);
                    if interruptible!(out_event_tx.send(AgentEvent::EffortObserved { current: observed.current, acknowledged })).is_err() {
                        return incarnation.stop_and_wait(Duration::from_secs(30)).await;
                    }
                    let result = interruptible!(tokio::time::timeout(Duration::from_secs(30), async {
                        loop {
                            if let Some(result) = receipt.borrow().clone() { return result; }
                            if receipt.changed().await.is_err() { return Err("effort publication receipt closed".to_string()); }
                        }
                    }));
                    match result {
                        Ok(Ok(true)) => {}
                        Ok(Ok(false)) => pending_nudge = None,
                        _ => {
                            let _ = interruptible!(out_event_tx.send(AgentEvent::Notice("Resumed runtime effort could not be published. The runtime was stopped; restart its agents to recover safely.".into())));
                            return incarnation.stop_and_wait(Duration::from_secs(30)).await;
                        }
                    }
                    continue;
                }
                Err(e) => {
                    warn!(agent = %agent, error = %e, "respawn failed after transient error");
                    let _ = interruptible!(out_event_tx.send(AgentEvent::Notice(format!(
                            "could not resume after a transient API error (HTTP {status}): {e}. \
                             Reopen the session to retry."
                        ))));
                    return Ok(());
                }
            }
        }

        if transient {
            // Budget exhausted — a real outage, not a blip. Surface it.
            let status = last_error_status.unwrap_or(0);
            warn!(agent = %agent, status, retries = consecutive_transient, "transient API errors exhausted retry budget");
            let _ = interruptible!(out_event_tx.send(AgentEvent::Notice(format!(
                    "Stopped after {consecutive_transient} consecutive transient API errors \
                     (last: HTTP {status}). The upstream API stayed unavailable — reopen the \
                     session to resume from here."
                ))));
        }
        // Clean exit / permanent error / retries exhausted: returning drops
        // `out_event_tx`, so the peer pump sees its channel close and unwinds.
        return Ok(());
    }
}

/// The read-only deny list lives in `policy::read_only_rules` since the Codex
/// connector: one set of constants renders claude-code's `--disallowedTools`
/// here AND decides the Codex hook's refusals, so the two enforcers cannot
/// drift. The `eyes_denies_*` tests below iterate those same constants.
#[cfg(test)]
pub(crate) use crate::policy::read_only_rules::{
    GH_ISSUE_WRITE_VERBS, GH_PR_WRITE_VERBS, GH_RELEASE_WRITE_VERBS, GH_REPO_WRITE_VERBS,
    GIT_BRANCH_WRITE_VERBS,
};

/// The model row's `cli_settings` (0079) as the map `--settings` is built from.
///
/// Empty when the row carries none, and — deliberately — empty with a warning
/// when it carries anything but a JSON object: claude-code silently ignores a
/// malformed `--settings` in `-p` mode, and on the edit-capable branch that
/// argument also carries the Tool-Gate hook, so one bad character in a model
/// row must never take the gate down with it. The Settings → Models save path
/// refuses non-objects too; this is the belt for a row written any other way.
fn model_cli_settings(
    config: &AgentConfig,
    agent_name: &str,
) -> serde_json::Map<String, serde_json::Value> {
    let Some(raw) = config.cli_settings.as_deref() else {
        return serde_json::Map::new();
    };
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::Object(map)) => map,
        Ok(_) => {
            warn!(
                agent = %agent_name,
                model = %config.model_name,
                "models.cli_settings is not a JSON object — ignored, nothing injected"
            );
            serde_json::Map::new()
        }
        Err(e) => {
            warn!(
                agent = %agent_name,
                model = %config.model_name,
                error = %e,
                "models.cli_settings is not valid JSON — ignored, nothing injected"
            );
            serde_json::Map::new()
        }
    }
}

/// The `--disallowedTools` value for a participant that may not edit files —
/// rendered from `policy::read_only_rules` (the one list both connectors
/// enforce). Covered by the `eyes_denies_*` tests, which assert against the
/// same `*_WRITE_VERBS` consts.
///
/// Selected by CAPABILITY, never by slug — the caller is
/// `if !cfg.capabilities.grants(Capability::EditFiles)`.
fn build_read_only_disallowed_tools(opened: bool) -> String {
    crate::policy::read_only_rules::claude_disallowed_tools(opened)
}

/// Pre-flight: ensure the `claude` binary is launchable on this platform, with
/// an actionable error when it isn't.
///
/// On Windows `std::process::Command` finds `claude.exe` but NOT npm's
/// `claude.cmd` (it appends `.exe` and ignores `PATHEXT`), and routing our
/// invocation through `cmd.exe` is unreliable. So we require a native `.exe` on
/// PATH and turn the otherwise-cryptic OS "program not found" into guidance
/// pointing at the native installer. No-op on unix, where a bare `claude` on
/// PATH is found and launched directly.
#[cfg(windows)]
pub(crate) fn ensure_claude_runnable(bin: &str) -> Result<()> {
    // An explicit path (custom bin / test override) is trusted as-is.
    if bin.contains('\\') || bin.contains('/') {
        return Ok(());
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs: Vec<std::path::PathBuf> = std::env::split_paths(&path).collect();
    // A native `.exe` on PATH is exactly what `Command::new(bin)` will launch.
    if dirs.iter().any(|d| d.join(format!("{bin}.exe")).is_file()) {
        return Ok(());
    }
    // npm installs a cmd-shim — detect it for a precise message.
    let has_shim = dirs
        .iter()
        .any(|d| d.join(format!("{bin}.cmd")).is_file() || d.join(format!("{bin}.bat")).is_file());
    if has_shim {
        anyhow::bail!(
            "claude-code is installed as an npm shim ('{bin}.cmd'), which bot-hq can't \
             launch reliably on Windows. Install the native build: run \
             `irm https://claude.ai/install.ps1 | iex` in PowerShell, then restart bot-hq."
        );
    }
    anyhow::bail!(
        "claude-code ('{bin}') was not found on PATH. Install it: run \
         `irm https://claude.ai/install.ps1 | iex` in PowerShell, then restart bot-hq."
    );
}

/// No-op on non-Windows: a bare `claude` on PATH is found and launched directly.
#[cfg(not(windows))]
pub(crate) fn ensure_claude_runnable(_bin: &str) -> Result<()> {
    Ok(())
}

/// Overlay the participant's own effort/ultracode picks onto the persistent
/// per-role overrides, reconcile the pair, then floor it — **the whole
/// precedence chain, in one place.**
///
/// The chain is two steps and a floor (no-inherit, 2026-08-25): the per-run
/// pick, else the role's default (`per_role[slug]` — `resolve_agent_overrides`
/// no longer lets effort/ultracode fall through to `_all`), else
/// [`crate::claude_config::DEFAULT_EFFORT`]. Every spawn therefore emits a
/// concrete `--effort` flag, which beats the user/project effort setting
/// while permitting a verified live per-message update. `pick_effort` / `pick_ultracode` are the
/// participant's D12 columns, and they WIN — a choice made for this run beats
/// a standing default.
///
/// ## Why the reconciliation exists
///
/// claude-code treats max-effort and ultracode as mutually exclusive (ultracode
/// implies xhigh + workflow orchestration; `max` is a distinct effort posture,
/// and emitting BOTH — `--effort max` plus `"ultracode":
/// true` in `--settings` — is undefined). Each surface's UI already stops a user
/// picking both, but a **cross-layer** overlay can still resolve to both:
/// persistent `max` under a per-run ultracode, or the reverse. Whichever knob was
/// EXPLICITLY picked for this run wins; with neither picked, ultracode wins.
///
/// ## Why it is a free function rather than inline in `build_command`
///
/// It ran there until round 4, inside a synchronous fn with no `Storage` — so
/// the resolved value existed only as a local, was emitted to the child process,
/// and was then unrecoverable. The UI could not say what a participant was
/// actually spawned with, and re-deriving it later answers a different question
/// ("what it WOULD be spawned with now"), which diverges the moment Claude Config
/// is edited mid-session. Hoisting it to the caller that holds `Storage` is what
/// lets the answer be RECORDED, the same call `slot0_model_at_spawn` already
/// made for the sibling fact.
///
/// Returns the effective pair. The caller persists it and hands `overrides` to
/// [`SpawnConfig`] already reconciled.
pub fn reconcile_spawn_knobs(
    persistent: &mut crate::claude_config::AgentOverride,
    pick_effort: Option<&str>,
    pick_ultracode: Option<bool>,
) {
    if pick_effort.is_some() {
        persistent.effort = pick_effort.map(str::to_string);
    }
    if pick_ultracode.is_some() {
        persistent.ultracode = pick_ultracode;
    }
    if persistent.ultracode == Some(true) && persistent.effort.as_deref() == Some("max") {
        // `pick_effort.is_some() && pick_ultracode.is_none()` is "this run chose
        // max and said nothing about ultracode", so the `max` is the deliberate
        // one and the inherited ultracode yields. Every other shape leaves
        // ultracode standing.
        if pick_effort.is_some() && pick_ultracode.is_none() {
            persistent.ultracode = None;
        } else {
            persistent.effort = None;
        }
    }
    if persistent.ultracode == Some(true) {
        // Ultracode pins effort to xhigh at runtime; record and emit the pair
        // explicitly so a role that never receives `--settings` (no edit_files)
        // still spawns with a truthful --effort flag, and so the
        // user's own settings.json effort cannot collide with the flag.
        persistent.effort = Some("xhigh".into());
    } else if persistent.effort.is_none() {
        // The no-inherit floor: nothing picked, role default absent.
        persistent.effort = Some(crate::claude_config::DEFAULT_EFFORT.into());
    }
}

#[cfg(all(test, not(windows)))]
mod ensure_claude_runnable_tests {
    use super::ensure_claude_runnable;
    #[test]
    fn noop_off_windows() {
        assert!(ensure_claude_runnable("claude").is_ok());
        assert!(ensure_claude_runnable("does-not-exist-xyz").is_ok());
    }
}

/// Blank the claude CLI's commit and PR attribution when the session's policy
/// forbids it ([`SpawnConfig::blank_cli_attribution`]). Written LAST into the
/// `--settings` map, over a role override or a model row that set the key: the
/// policy is what the `commit-msg` hook enforces, so a setting that brings the
/// trailer back would only produce commits the hook refuses.
///
/// The object form with empty strings is the one every CLI version accepts
/// (2.1.284's schema: `false` is "the same as {commit: \"\", pr: \"\", …}" but
/// "older versions reject true or false here"). Probed on 2.1.284: with it, the
/// "End git commit messages with" a co-author trailer instruction is absent
/// from the agent's context.
fn apply_attribution_policy(settings: &mut serde_json::Map<String, serde_json::Value>, cfg: &SpawnConfig) {
    if cfg.blank_cli_attribution {
        settings.insert("attribution".into(), serde_json::json!({ "commit": "", "pr": "" }));
    }
}

/// Only first-party Claude receives a larger default. Unknown gateway models
/// are not reliably clamped by the CLI; preserve their inherited/configured cap.
pub(crate) fn managed_output_limit(config: &AgentConfig) -> Option<String> {
    if let Some(value) = config.cli_settings.as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|s| s.get("env")?.get("CLAUDE_CODE_MAX_OUTPUT_TOKENS")?.as_str().map(str::to_owned)) {
        return Some(value);
    }
    let first_party = config.base_url.as_deref().is_none_or(|s| s.trim().is_empty())
        && (config.model_name.starts_with("claude-") || ["opus", "sonnet", "haiku"].contains(&config.model_name.as_str()));
    first_party.then(|| "64000".to_string())
}

fn apply_participant_knob_settings(settings: &mut serde_json::Map<String, Value>, cfg: &SpawnConfig) {
    let env = settings.entry("env").or_insert_with(|| serde_json::json!({}));
    if !env.is_object() { *env = serde_json::json!({}); }
    let env = env.as_object_mut().unwrap();
    // The settings-file env layer otherwise overrides --effort. Empty is the
    // CLI's no-pin value and also propagates to tools launched by the agent.
    env.insert("CLAUDE_CODE_EFFORT_LEVEL".into(), Value::String(String::new()));
    if let Some(limit) = managed_output_limit(&cfg.config) {
        env.entry("CLAUDE_CODE_MAX_OUTPUT_TOKENS").or_insert(Value::String(limit));
    }
    // The CLI's own default by name, so the pump knows it and a conversation
    // resumed past it compacts there too. Here and not in the process
    // environment, which a user's settings file overrides.
    use super::compact_window::{AutoCompactWindow, AUTO_COMPACT_WINDOW_ENV, DEFAULT_AUTO_COMPACT_WINDOW};
    if AutoCompactWindow::of(&cfg.config) == AutoCompactWindow::Default {
        env.insert(AUTO_COMPACT_WINDOW_ENV.into(), Value::String(DEFAULT_AUTO_COMPACT_WINDOW.to_string()));
    }
}

/// Whether to set `CLAUDE_CODE_SILENT_TURN_REMINDER` on a spawned agent, and to
/// what. `inherited` is bot-hq's own environment's value for it.
///
/// The CLI nudges a model that has made several tool calls without text ("The
/// user hasn't heard from you in a while …"). In a bot-hq ring every mid-turn
/// line is stored, shown, and delivered to the peers as reading material, and
/// the nudge produced exactly the filler the user's instructions ask agents to
/// leave out — about 15 times in one session, 7 in half an hour in another
/// (feedback #79, #91). The session view shows what the participant is running
/// instead. So it is switched off (`0`; probed on CLI 2.1.284: `0` and `false`
/// both stop it) — unless bot-hq itself was launched with the variable set,
/// which is then inherited untouched: the user's way to keep or tune it.
fn silent_turn_reminder_env(inherited: Option<std::ffi::OsString>) -> Option<&'static str> {
    inherited.is_none().then_some("0")
}

/// The CLI's switch for its "user hasn't heard from you" reminder.
pub const SILENT_TURN_REMINDER_ENV: &str = "CLAUDE_CODE_SILENT_TURN_REMINDER";

/// The `SessionStart` hook entry every participant is spawned with: after a
/// compaction (matcher `compact`) claude-code runs this binary's `policy-check
/// compact-handoff`, which prints the participant's rendered handoff file, and
/// puts what it printed into the compacted context (`agents::handoff`;
/// behaviour probed on CLI 2.1.284, s-d43b3630). The participant is named by
/// the `BOT_HQ_AGENT` env the hook inherits, as for the Tool Gate hook.
///
/// A resume or a fresh start does not match `compact`, so nothing is injected
/// then. Like the Tool Gate hook it rides `--settings`, so nothing is written
/// into the working repo, and the user's own hooks still run beside it.
///
/// A SECOND command in the same group, `policy-check compact-user-words`,
/// prints what the user said since that doc was last written, verbatim
/// (`agents::handoff::render_user_words`). Its own command because claude-code
/// caps each hook's output on its own (two 9 KB outputs arrived whole where one
/// 18 KB output became a preview — CLI 2.1.291, s-42bf34b3), and second because
/// the commands landed in settings order in every probe run, so the newer
/// words follow the older doc.
/// A third, separately capped command restores gate result receipts using
/// delivery identity rather than the handoff's timestamp.
fn compact_handoff_hook(exe: &std::path::Path, cfg: &SpawnConfig) -> serde_json::Value {
    let command = |subcommand: &str| {
        format!(
            "\"{}\" policy-check {subcommand} --data-dir \"{}\" --session \"{}\"",
            exe.display(),
            cfg.data_dir.display(),
            cfg.session_id,
        )
    };
    serde_json::json!([{
        "matcher": "compact",
        "hooks": [
            { "type": "command", "command": command("compact-handoff") },
            { "type": "command", "command": command("compact-state"), "timeout": 4 },
            { "type": "command", "command": command("compact-user-words") },
            { "type": "command", "command": command("compact-gate-results") },
        ],
    }])
}

/// The `PreCompact` hook entry every participant is spawned with: before
/// claude-code compacts, it runs this binary's `policy-check pre-compact`,
/// whose stdout claude-code appends to the prompt that writes the summary
/// (`agents::handoff::compaction_instructions`; probed on CLI 2.1.291,
/// s-079dec53). No matcher, so a manual `/compact` gets it too.
///
/// An explicit `timeout` (seconds): the CLI's default for a command hook is
/// 600 s, and a compaction waits on its PreCompact hooks. The hook reads one
/// file, so 10 s is generous. Its exit is always 0 — an exit 2 would block the
/// compaction — and an older binary answers the unknown subcommand the same
/// way, printing nothing.
fn pre_compact_hook(exe: &std::path::Path, cfg: &SpawnConfig) -> serde_json::Value {
    let command = format!(
        "\"{}\" policy-check pre-compact --data-dir \"{}\" --session \"{}\"",
        exe.display(),
        cfg.data_dir.display(),
        cfg.session_id,
    );
    serde_json::json!([{
        "hooks": [{ "type": "command", "command": command, "timeout": PRE_COMPACT_HOOK_TIMEOUT_SECS }],
    }])
}

/// How long claude-code waits for the `PreCompact` hook, in seconds.
pub const PRE_COMPACT_HOOK_TIMEOUT_SECS: u64 = 10;

/// The tools of claude-code that run a shell command, by the list 2.1.354
/// gives. No check of a command sees a later tool until it stands here.
const SHELL_TOOLS: &str = "Bash|Monitor";

/// The read-only posture's `PreToolUse` entry: before each shell command,
/// claude-code runs this binary's `policy-check shell-lint`, which refuses
/// the zsh `"$var:x"` trap (exit 2, the corrected command on stderr) and
/// otherwise exits 0 printing nothing (`policy::hooks::run_shell_lint`). An
/// editing participant gets the same lint inside its Tool Gate hook instead.
/// An older binary answers the unknown subcommand with exit 0, so a binary
/// swap under a live session lets the call through rather than failing it.
/// `judges_list`: it also refuses the git and `gh` changes of the deny list in
/// every spelling, for a participant without [`read_only_gate_hook`].
fn shell_lint_hook(exe: &std::path::Path, cfg: &SpawnConfig, judges_list: bool) -> serde_json::Value {
    let command = format!(
        "\"{}\" policy-check shell-lint --data-dir \"{}\" --session \"{}\"{}",
        exe.display(),
        cfg.data_dir.display(),
        cfg.session_id,
        if judges_list { " --read-only" } else { "" },
    );
    serde_json::json!([{
        "matcher": SHELL_TOOLS,
        "hooks": [{ "type": "command", "command": command }],
    }])
}

/// The read-only posture's deciding `PreToolUse` entry, present only under
/// [`SpawnConfig::opened_reads`]: `policy-check read-only-gate` refuses every
/// `gh` command, `git stash` and `git apply` but the reads that
/// `policy::read_only_rules::claude_denial` lets pass, and the rest of the
/// deny list in every spelling. It fails closed: `|| exit 2` turns a missing
/// or crashed program into a refusal, `onFailure` does so for one that stalls.
fn read_only_gate_hook(exe: &std::path::Path) -> serde_json::Value {
    let command = format!("\"{}\" policy-check read-only-gate || exit 2", exe.display());
    serde_json::json!({
        "matcher": SHELL_TOOLS,
        "hooks": [{
            "type": "command",
            "command": command,
            "timeout": READ_ONLY_GATE_TIMEOUT_SECS,
            "onFailure": "block",
        }],
    })
}

/// How long claude-code waits for that hook, in seconds, before it refuses
/// the call.
const READ_ONLY_GATE_TIMEOUT_SECS: u64 = 10;

/// The editing posture's deciding `PreToolUse` entry: `command` is this
/// program's `policy-check tool-gate`. With `fails_closed` a program that is
/// missing, crashes or stalls refuses the call, as in [`read_only_gate_hook`];
/// a claude-code that does not know how lets the call go on.
fn tool_gate_hook(mut command: String, fails_closed: bool) -> serde_json::Value {
    let mut hook = serde_json::json!({ "type": "command" });
    if fails_closed {
        command.push_str(" || exit 2");
        hook["timeout"] = TOOL_GATE_TIMEOUT_SECS.into();
        hook["onFailure"] = "block".into();
    }
    hook["command"] = command.into();
    serde_json::json!({ "matcher": SHELL_TOOLS, "hooks": [hook] })
}

/// How long claude-code waits for the Tool Gate's hook, in seconds. The hook
/// itself takes a tenth of a second on a busy machine and gives the app ten
/// seconds to park a command; the Codex hook has the same thirty.
const TOOL_GATE_TIMEOUT_SECS: u64 = 30;

/// The first Claude Code whose hooks know `onFailure: "block"` (its hooks
/// page). An older one lets the call go on when a hook stalls or dies.
const HOOK_FAILURE_BLOCKS_SINCE: (u32, u32, u32) = (2, 1, 295);

/// How long the version may take to come. It took 0.01 s when measured; the
/// first start of a program that is new on the disk takes longer, for macOS
/// checks it, and much longer on a busy machine.
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// Whether this Claude Code refuses a call whose hook stalls or dies, by what
/// `<bin> --version` answers now (it updates itself between two starts). No
/// answer, an unknown one, or Windows, where the hook's command line may meet
/// a shell without `||`: no.
pub(crate) async fn hook_failure_blocks(bin: &str) -> bool {
    hook_failure_blocks_within(bin, VERSION_PROBE_TIMEOUT).await
}

async fn hook_failure_blocks_within(bin: &str, limit: Duration) -> bool {
    if !cfg!(unix) {
        return false;
    }
    let mut cmd = crate::process::tokio_command(bin);
    cmd.arg("--version").stdin(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    match tokio::time::timeout(limit, cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => version_blocks(&String::from_utf8_lossy(&out.stdout)),
        _ => false,
    }
}

/// The version is the answer's first word: `2.1.354 (Claude Code)`.
fn version_blocks(answer: &str) -> bool {
    let word = answer.split_whitespace().next().unwrap_or_default();
    let numbers: Option<Vec<u32>> = word.split('.').map(|n| n.parse().ok()).collect();
    matches!(numbers.as_deref(), Some([major, minor, patch])
        if (*major, *minor, *patch) >= HOOK_FAILURE_BLOCKS_SINCE)
}

/// The mid-turn handoff reminder's `PreToolUse` entry (B1e), for BOTH
/// postures and every tool (no matcher): `policy-check handoff-due` prints the
/// participant's due file — written by its pump when a mid-turn reading
/// crossed a context-row threshold — as `additionalContext`, or nothing. It is
/// its own hook rather than a branch of the Tool Gate's allow path, so the one
/// hook that decides permissions keeps printing nothing on allow, and the
/// reminder also reaches a turn that never runs Bash. Exit 0 always; an older
/// binary answers the unknown subcommand the same way.
fn handoff_due_hook(exe: &std::path::Path, cfg: &SpawnConfig) -> serde_json::Value {
    let command = format!(
        "\"{}\" policy-check handoff-due --data-dir \"{}\" --session \"{}\"",
        exe.display(),
        cfg.data_dir.display(),
        cfg.session_id,
    );
    serde_json::json!({
        "hooks": [{ "type": "command", "command": command, "timeout": HANDOFF_DUE_HOOK_TIMEOUT_SECS }],
    })
}

/// How long claude-code waits for the `handoff-due` hook, in seconds: it
/// reads one small file.
pub const HANDOFF_DUE_HOOK_TIMEOUT_SECS: u64 = 5;

/// The prompt gate's `UserPromptSubmit` entry (#216), for BOTH postures:
/// before every turn's first model call — dealt or started by the CLI itself
/// (a background command's end, a Monitor, a cron) — `policy-check
/// prompt-gate` asks the running app, as this participant (its own
/// mcp-config, token included), whether the session is paused, and exits 2
/// (no model call) unless the answer is an explicit allow. `None` without an
/// mcp-config: no participant identity to ask with (tests, never a spawn).
fn prompt_gate_hook(exe: &std::path::Path, cfg: &SpawnConfig) -> Option<serde_json::Value> {
    let mcp = cfg.mcp_config_path.as_ref()?;
    let command = format!(
        "\"{}\" policy-check prompt-gate --data-dir \"{}\" --session \"{}\" --mcp-config \"{}\"",
        exe.display(),
        cfg.data_dir.display(),
        cfg.session_id,
        mcp.display(),
    );
    Some(serde_json::json!([{
        "hooks": [{ "type": "command", "command": command, "timeout": PROMPT_GATE_HOOK_TIMEOUT_SECS }],
    }]))
}

/// bot-hq's hooks — the Pause guard above all (#216) — must run whatever a
/// model row or a project's `.claude/settings.json` says: `disableAllHooks`
/// in a lower layer turns OFF every hook, ours included, and the `--settings`
/// layer outranks it (probed on CLI 2.1.347: a project `true` silenced the
/// hook; `false` here restored it). A managed policy outranks this layer; the
/// pump reports a runtime whose gate never ran.
fn keep_hooks_on(settings: &mut serde_json::Map<String, serde_json::Value>) {
    if settings.contains_key("hooks") {
        settings.insert("disableAllHooks".into(), serde_json::Value::Bool(false));
    }
}

/// How long claude-code waits for the prompt gate, in seconds. The hook's own
/// request gives up after `policy::hooks::PROMPT_GATE_TIMEOUT` and blocks.
pub const PROMPT_GATE_HOOK_TIMEOUT_SECS: u64 = 10;

/// Remove each private variable of `vars` (the app's environment, read at
/// build time) from a child's environment (#217 C2a, `policy::boundary`).
/// Called before any variable of bot-hq's own is set, so what bot-hq sets for
/// the runtime itself (a gateway row's token) is set after and kept.
pub(crate) fn remove_private_env<I, K, V>(cmd: &mut Command, vars: I)
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<std::ffi::OsStr>,
    V: AsRef<std::ffi::OsStr>,
{
    for name in crate::policy::boundary::private_env_names(vars) {
        cmd.env_remove(name);
    }
}

/// The boundary in a Claude Code participant's `--settings` (#217 C2a), both
/// postures: the private files as `Read(…)` deny rules, joined to any deny
/// list a role override or the model row brought, and — when the program's
/// own path is known — the `SessionStart` step that unsets private variables
/// before each Bash command. A `permissions` of a shape Claude Code does not
/// document would make it ignore the whole settings argument in `-p` mode
/// (hooks included), so it is replaced by the boundary's, said in the log.
fn apply_boundary(settings: &mut serde_json::Map<String, serde_json::Value>, cfg: &SpawnConfig, exe: Option<&std::path::Path>) {
    use crate::policy::boundary;
    let rules = boundary::read_deny_rules(Some(&cfg.data_dir), cfg.working_dir.as_deref());
    // A spawn with a prepared sandbox gets the step that keeps the sandbox
    // runtime's own proxy (#235); [`apply_sandbox`] follows.
    let group = || exe.map(|exe| boundary::env_scrub_group(exe, &cfg.data_dir, cfg.sandbox.is_some()));
    if let Err(why) = boundary::merge_into(settings, &rules, group()) {
        warn!(agent = %cfg.agent_name, %why, "the participant's settings: replaced by the boundary's deny rules");
        settings.remove("permissions");
        if let Err(why) = boundary::merge_into(settings, &rules, group()) {
            warn!(agent = %cfg.agent_name, %why, "the boundary could not be added to the participant's settings");
        }
    }
}

/// Claude Code's sandbox in a participant's `--settings` (#217 C2b-3), after
/// [`apply_boundary`]: the prepared block merged with a role's or model row's
/// own `sandbox` (only what narrows is kept; what is dropped is logged), the
/// file tools' deny rules joined to `permissions.deny`. Should those rules
/// not join, `permissions` is replaced by the boundary's rules and these
/// together — the participant never starts sandboxed without them. Nothing
/// when the spawn has no sandbox.
fn apply_sandbox(settings: &mut serde_json::Map<String, serde_json::Value>, cfg: &SpawnConfig) {
    use crate::policy::sandbox_settings;
    let Some(prepared) = &cfg.sandbox else {
        return;
    };
    match sandbox_settings::apply(settings, prepared) {
        Ok(dropped) if dropped.is_empty() => {}
        Ok(dropped) => warn!(
            agent = %cfg.agent_name,
            dropped = %dropped.join(", "),
            "the participant's own sandbox settings: what does not narrow the sandbox was left out"
        ),
        Err(why) => {
            warn!(agent = %cfg.agent_name, %why, "the participant's settings: permissions replaced by the boundary's and the sandbox's deny rules");
            let mut deny = crate::policy::boundary::read_deny_rules(Some(&cfg.data_dir), cfg.working_dir.as_deref());
            deny.extend(prepared.edit_denies.iter().cloned());
            settings.insert("permissions".into(), serde_json::json!({ "deny": deny }));
        }
    }
}

fn build_command(cfg: &SpawnConfig) -> Command {
    build_command_with_skill_budget(cfg, std::env::var_os(SKILL_BUDGET_ENV))
}

const SKILL_BUDGET_ENV: &str = "SLASH_COMMAND_TOOL_CHAR_BUDGET";

fn build_command_with_skill_budget(
    cfg: &SpawnConfig,
    inherited: Option<std::ffi::OsString>,
) -> Command {
    let bin = cfg.claude_bin.as_deref().unwrap_or("claude");
    let mut cmd = crate::process::tokio_command(bin);
    // Scrub FIRST, before any env of ours: under an AppImage launch a child
    // inherits the payload's LD_LIBRARY_PATH and PYTHONHOME, which kills
    // `git` over HTTPS, `curl` and `python3` in the agent's own shell. A no-op
    // when bot-hq is not running from a payload. See `appimage_env`.
    crate::appimage_env::scrub_tokio(&mut cmd);
    // Then the account: inherited auth/billing variables out, the participant's
    // own config dir in — still before any env of ours, so the model row's
    // gateway token below is never the thing that gets scrubbed.
    apply_account_env(&mut cmd, cfg.account_dir.as_deref());
    // Then the boundary (#217 C2a): every private variable of the app's own
    // environment out — still before any env of ours, so a gateway token the
    // model row sets below is the runtime's, not inherited.
    remove_private_env(&mut cmd, std::env::vars_os());
    cmd.arg("-p")
        .args(["--input-format", "stream-json"])
        .args(["--output-format", "stream-json"])
        .arg("--replay-user-messages")
        .env("CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS", "1")
        // `--verbose` is REQUIRED when combining `-p` + stream-json IO.
        // See docs/stream-json-events.md.
        .arg("--verbose")
        .args([
            "--append-system-prompt-file",
            &cfg.system_prompt_path.display().to_string(),
        ]);

    // Per-role Claude-config overrides (Settings → Claude Config), already
    // resolved AND reconciled by the caller — see [`reconcile_spawn_knobs`] and
    // `core/session.rs`'s `spawn_plan`. This function CONSUMES the effective
    // set; it does not derive it.
    //
    // It used to derive it here, from two `SpawnConfig` fields the caller filled
    // from the participant row. That put the only implementation of the
    // precedence chain inside a synchronous fn with no `Storage`, which is why
    // the resolved value could not be recorded — and recording it is the only
    // way the UI can say what a participant was actually spawned with, since
    // re-resolving at read time answers "what it would be spawned with now".
    let agent_override = cfg.overrides.clone();

    // Keep skill descriptions small even on large windows. Check the merged
    // settings in each posture and leave the role's env overrides last.
    let pass_settings = |cmd: &mut Command, settings: Value| {
        if inherited.is_none() && settings["env"].get(SKILL_BUDGET_ENV).is_none() {
            cmd.env(SKILL_BUDGET_ENV, "8000");
        }
        cmd.args(["--settings", &settings.to_string()]);
    };

    if let Some(mcp) = &cfg.mcp_config_path {
        cmd.args(["--mcp-config", &mcp.display().to_string()])
            .arg("--strict-mcp-config");
    }

    // Resume a prior claude-code conversation for this agent if we have its
    // UUID stored. Lets a user close bot-hq and reopen the same session
    // without losing the agent's accumulated context. `--resume` coexists
    // with `-p` (`--help`: bracketed value skips the interactive picker).
    if let Some(resume_id) = &cfg.resume_session_id {
        cmd.args(["--resume", resume_id]);
    }

    // Permission posture is CAPABILITY-dependent — it asks whether this
    // participant's role was granted `edit_files`, not what the agent is called.
    //
    // A role that MAY edit runs with `--dangerously-skip-permissions`:
    // bot-hq is its permission layer (policy.yaml + UI dialogs + git hooks),
    // and letting claude-code prompt in parallel would double-gate, leak
    // prompts into stream-json (never reaching our UI), and hang the agent.
    //
    // A role that may NOT edit is review-only and must be MECHANICALLY unable
    // to mutate. A prompt instruction alone failed (2026-05-28: the reviewer of
    // the day ran Edit + git commit + gh issue create on a client repo).
    // `--dangerously-skip-
    // permissions` (bypass mode) is not our read-only permission posture.
    // Bare tool-name denies remove tools independently; scoped command rules
    // below still use dontAsk rather than depending on bypass behavior.
    // Instead: `dontAsk` (no prompts, deny-by-default) + an allowlist of read-
    // only tools + an explicit denylist of the mutation surface. Deny wins
    // over allow, so `Bash` is allowed wholesale for read-only investigation
    // while mutating git/gh invocations are blocked (verified: colon-form
    // `Bash(cmd:*)` matching holds under dontAsk on claude 2.1.x). The
    // internal MCP server `bot-hq-signaling` is allowed as a unit; its gated
    // tools are checked server-side against this same set
    // (signaling/jsonrpc.rs).
    //
    // Parity: `edit_files` is in the seeded HANDS set and absent from the
    // seeded EYES set, so the two roles land on exactly the branches
    // `agent_name == "rain"` used to send them to. What changes is that a THIRD
    // role now lands somewhere deliberate instead of silently getting bypass
    // mode for not being called "rain".
    if !cfg.capabilities.grants(crate::agents::Capability::EditFiles) {
        // A read-only participant may reach its model through a third-party
        // Anthropic-compatible gateway (DeepSeek, via ANTHROPIC_BASE_URL). claude-code >= 2.1.156
        // serializes a SessionStart hook's `additionalContext` (a plugin's
        // SessionStart hook injects one) as a `role:"system"` entry inside
        // the request's `messages` array. The real Anthropic API tolerates
        // that; DeepSeek's gateway only accepts user/assistant roles and
        // rejects it ("unknown variant `system`, expected user or assistant"
        // → API Error 400). The LOAD-BEARING fix is the local normalizing
        // proxy (`agents::llm_proxy`): such a participant's ANTHROPIC_BASE_URL routes
        // through it and EVERY role:"system" entry in `messages[]` is hoisted
        // into the top-level `system` field before it reaches DeepSeek —
        // source-agnostic, so it also catches the plugin-sync injection that
        // running full (non-bare) mode brings back.
        //
        // We deliberately do NOT pass `--bare`. `--bare` (minimal mode,
        // CLAUDE_CODE_SIMPLE=1) was once kept as belt-and-suspenders against
        // that injection, but it ALSO disables claude-code's deferred-tool
        // loader (`ToolSearch`) — which left the reviewer with Grep/Glob/WebFetch/
        // ToolSearch/TodoWrite all inert ("exists but is not enabled in this
        // context"), i.e. its whole read-investigation surface beyond Read/
        // Bash. Since the proxy already neutralizes the role:"system"
        // injection --bare was guarding against, dropping --bare restores the
        // tool loader at no safety cost. Auth + routing are unaffected:
        // ANTHROPIC_AUTH_TOKEN + ANTHROPIC_BASE_URL are set as env below
        // regardless of mode. Read-only enforcement lives in `dontAsk` + the
        // allow/deny lists, NOT in --bare. (Trade-off: without --bare a
        // read-only participant syncs plugins + autodiscovers
        // CLAUDE.md/auto-memory the same as an editing one — heavier startup;
        // suppress per-agent via the override env if needed.)
        cmd.args(["--permission-mode", "dontAsk"]);
        // The read-only set, plus every user MCP server this spawn forwards
        // (feedback #141): the role's explicit allows, as `mcp__<name>` — a
        // server as a unit, the way the user chose it in the Roles editor.
        // The names come from the same filtered map that wrote the mcp-config,
        // so the config and the permission never name different servers.
        let mut allowed = String::from(
            "Read Grep Glob WebFetch WebSearch ToolSearch TodoWrite BashOutput KillShell Bash mcp__bot-hq-signaling",
        );
        for name in &cfg.forwarded_mcp {
            allowed.push_str(" mcp__");
            allowed.push_str(name);
        }
        cmd.args(["--allowedTools", &allowed]);
        // Read-only enforcement for EYES: deny BY WRITE VERB (not blanket noun)
        // for tools whose read forms we keep (`git branch`, `gh`), so the reads
        // fall through to the allowed `Bash` (deny wins over allow). Verb lists +
        // rationale live on the `*_WRITE_VERBS` consts above; the value is
        // assembled by `build_read_only_disallowed_tools`, and the `eyes_denies_*`
        // tests assert against the SAME consts so enforcement + test can't drift.
        //
        // The narrower bans go only together with the hook that then decides,
        // and that hook needs this program's path.
        let exe = std::env::current_exe();
        let opened = cfg.opened_reads && exe.is_ok();
        let disallowed = build_read_only_disallowed_tools(opened);
        cmd.args(["--disallowedTools", &disallowed]);
        // The model's own CLI settings (0079) ride `--settings` on THIS branch
        // too. Until 2026-09-06 only the edit-capable branch passed
        // `--settings` (it carries the Tool-Gate hook), so a `modelOverrides`
        // entry would have reached the executor and left the reviewer on the
        // CLI's 200k default for the same model. The read-only posture is
        // `dontAsk` + the lists above; one hook decides beside them, for the
        // three kinds that have a read which passes (`read_only_gate_hook`).
        //
        // The other hooks this posture carries are not permission hooks: the
        // post-compaction handoff (`agents::handoff`), which every participant
        // gets because every participant's context is compacted, and the zsh
        // `$var:x` lint (`policy-check shell-lint`, feedback #96 — filed by a
        // reviewer whose `git show "$c:path"` loop printed nothing). The lint
        // is never the Tool Gate, and on a pass it prints nothing, so the
        // permission layer above still decides. The model row's keys fill in
        // around them.
        let mut settings = serde_json::Map::new();
        match exe {
            Ok(exe) => {
                let mut pre_tool_use = shell_lint_hook(&exe, cfg, !opened);
                if let Some(groups) = pre_tool_use.as_array_mut() {
                    if opened {
                        groups.push(read_only_gate_hook(&exe));
                    }
                    groups.push(handoff_due_hook(&exe, cfg));
                }
                let mut hooks = serde_json::json!({
                    "SessionStart": compact_handoff_hook(&exe, cfg),
                    "PreCompact": pre_compact_hook(&exe, cfg),
                    "PreToolUse": pre_tool_use,
                });
                if let Some(gate) = prompt_gate_hook(&exe, cfg) {
                    hooks["UserPromptSubmit"] = gate;
                }
                settings.insert("hooks".into(), hooks);
            }
            Err(e) => warn!(
                agent = %cfg.agent_name,
                error = %e,
                "current_exe() failed — the compaction and shell-lint hooks were NOT injected"
            ),
        }
        for (k, v) in model_cli_settings(&cfg.config, &cfg.agent_name) {
            settings.entry(k).or_insert(v);
        }
        apply_attribution_policy(&mut settings, cfg);
        apply_participant_knob_settings(&mut settings, cfg);
        apply_boundary(&mut settings, cfg, std::env::current_exe().ok().as_deref());
        apply_sandbox(&mut settings, cfg);
        keep_hooks_on(&mut settings);
        pass_settings(&mut cmd, Value::Object(settings));
    } else {
        cmd.arg("--dangerously-skip-permissions");
        cmd.args(["--disallowedTools", &crate::policy::read_only_rules::claude_participant_denials()]);

        // Mechanical backstop for a role that may edit. It runs in bypass mode,
        // where permission prompts are skipped. Bare-name native delegation
        // removal above does not enforce shell policy, so inject a
        // PreToolUse hook that calls back into THIS binary's `policy-check
        // tool-gate` to match each shell command against the GLOBAL Tool Gate
        // keyword config BEFORE it executes: a `gate` keyword blocks the direct
        // call (exit 2) and routes the agent to the `action_gate` MCP tool,
        // which surfaces Approve/Reject and runs the command on approval; an
        // `auto_allow`/unmatched command is allowed through. This replaces the
        // per-project `tool_blocklist` role after the 2026-05-29 fabricated-
        // comment incident. A role WITHOUT `edit_files` is exempt: this hook is
        // injected only on this branch, and that role is already mechanically
        // read-only via the deny list above (its mutation surface is blocked
        // regardless of any hook). Injected via `--settings` (a process arg) so
        // NOTHING is written into the working repo's tree — it lives bot-hq-side, never in the working repo.
        match std::env::current_exe() {
            Ok(exe) => {
                let mut hook_cmd = format!(
                    "\"{}\" policy-check tool-gate --data-dir \"{}\"",
                    exe.display(),
                    cfg.data_dir.display(),
                );
                if let Some(project) = &cfg.project {
                    hook_cmd.push_str(&format!(" --project \"{project}\""));
                }
                hook_cmd.push_str(&format!(" --session \"{}\"", cfg.session_id));
                let mut settings = serde_json::json!({
                    "hooks": {
                        "PreToolUse": [
                            tool_gate_hook(hook_cmd, cfg.hook_failure_blocks),
                            handoff_due_hook(&exe, cfg),
                        ],
                        "SessionStart": compact_handoff_hook(&exe, cfg),
                        "PreCompact": pre_compact_hook(&exe, cfg),
                    }
                });
                if let Some(gate) = prompt_gate_hook(&exe, cfg) {
                    settings["hooks"]["UserPromptSubmit"] = gate;
                }
                // Fold in the agent's override fragment (skillOverrides /
                // enabledPlugins / ultracode). Built with serde_json so the
                // payload is always valid — avoids claude-code's silent-ignore
                // of malformed `--settings` in `-p` mode.
                if let serde_json::Value::Object(ref mut map) = settings {
                    for (k, v) in
                        crate::claude_config::overrides::settings_fragment(&agent_override)
                    {
                        map.insert(k, v);
                    }
                    // The model's CLI settings (0079) fill only the keys the
                    // role override left empty: a per-role override is the
                    // user's explicit word about THIS participant, a model row
                    // speaks for every participant on that model.
                    for (k, v) in model_cli_settings(&cfg.config, &cfg.agent_name) {
                        map.entry(k).or_insert(v);
                    }
                    apply_attribution_policy(map, cfg);
                    apply_participant_knob_settings(map, cfg);
                    apply_boundary(map, cfg, Some(&exe));
                    apply_sandbox(map, cfg);
                    keep_hooks_on(map);
                }
                pass_settings(&mut cmd, settings);
            }
            Err(e) => {
                warn!(
                    agent = %cfg.agent_name,
                    error = %e,
                    "current_exe() failed — tool-gate PreToolUse hook NOT injected; \
                     falling back to prompt-level gating only"
                );
                // The boundary's deny rules need no program path: they still
                // ride (#217 C2a). Its SessionStart step does need one, so
                // without it private variables reach Bash commands from the
                // shell's startup files.
                let mut settings = serde_json::Map::new();
                apply_boundary(&mut settings, cfg, None);
                apply_sandbox(&mut settings, cfg);
                pass_settings(&mut cmd, Value::Object(settings));
            }
        }
    }

    // Env-vars per ARCHITECTURE.md "Agents" section.
    cmd.env("ANTHROPIC_MODEL", &cfg.config.model_name);
    // The registry's window is the CLI's window for a model id it does not
    // recognise as Claude's own (OpenRouter, DeepSeek, …): claude-code
    // 2.1.291 reads CLAUDE_CODE_MAX_CONTEXT_TOKENS only for such ids and
    // keeps its own catalog for Claude ids, so this is inert on an Anthropic
    // row. It is the lever `modelOverrides` is not — that one makes the CLI
    // send the mapped Claude model's request profile, which a gateway serving
    // a different model rejects (OpenRouter 400 `configuration_update`,
    // 2026-10-07). Zero and NULL hand the CLI nothing; the pump's mismatch
    // notice then names the row.
    if let Some(window) = cfg.config.context_window.filter(|w| *w > 0) {
        cmd.env("CLAUDE_CODE_MAX_CONTEXT_TOKENS", window.to_string());
    }
    // BOT_HQ_SESSION_ID is read by the git pre-push hook to overlay
    // session-scoped approvals onto the resolved policy.
    cmd.env("BOT_HQ_SESSION_ID", &cfg.session_id);
    // BOT_HQ_AGENT lets the pre-push hook attribute the push-approval prompt to
    // the pushing agent (a read-only participant cannot push).
    // All agents route through build_command, so this lands for every participant.
    cmd.env("BOT_HQ_AGENT", &cfg.agent_name);
    // The git hooks' ticket for the strict path (#217 C2b-2). Not a private
    // name, so the scrub keeps it; read only by bot-hq's own hooks.
    if let Some(ticket) = &cfg.hook_ticket {
        cmd.env(crate::signaling::HOOK_TICKET_ENV, ticket);
    }
    if let Some(value) = silent_turn_reminder_env(std::env::var_os(SILENT_TURN_REMINDER_ENV)) {
        cmd.env(SILENT_TURN_REMINDER_ENV, value);
    }
    if let Some(token) = &cfg.config.auth_token {
        if !token.is_empty() {
            cmd.env("ANTHROPIC_AUTH_TOKEN", token);
        }
    }
    // Route a custom (non-Anthropic) gateway through the local normalizing
    // proxy so any `role:"system"` message claude-code injects at request-
    // build time is hoisted out before it reaches a stricter gateway that
    // would 400 on it (a DeepSeek-backed participant). See `agents::llm_proxy`
    // for the full rationale. Falls back to the raw base_url if the proxy
    // didn't start. Agents with no base_url (the first-party API) get no
    // override and never touch the proxy.
    if let Some(base) = crate::agents::llm_proxy::proxied_base_url(
        cfg.config.base_url.as_deref(),
        crate::agents::llm_proxy::proxy_addr(),
    ) {
        cmd.env("ANTHROPIC_BASE_URL", base);
    }

    // A forced effort env ignores successful live controls. Remove an inherited
    // host value too; --effort keeps the participant choice above user/project
    // settings while allowing a cache-preserving per-message update.
    cmd.env_remove("CLAUDE_CODE_EFFORT_LEVEL");
    if let Some(effort) = &agent_override.effort {
        cmd.args(["--effort", effort]);
    }
    // Per-agent override env (auto-memory / CLAUDE.md suppression).
    // Applied to ALL agents. The skill/plugin `--settings` fragments above are
    // editing-participant-only (a read-only one's `--settings` holds only the
    // handoff hook, the model row's keys and the attribution policy), but these
    // ENV overrides are the lever to keep it lean now that nothing runs --bare.
    for (k, v) in crate::claude_config::overrides::env_vars(&agent_override) {
        if k != "CLAUDE_CODE_EFFORT_LEVEL" { cmd.env(k, v); }
    }

    // Always pin the subprocess cwd. A repo-less session must not inherit
    // the app's own cwd — in dev that's the bot-hq repo itself, and the
    // claude-code child would adopt that repo's CLAUDE.md + user-scope
    // auto-memory as session context (observed bleed: s-79f8aafe quoted
    // stale memory). data_dir always exists by spawn time (paths.rs boot
    // init creates it).
    let wd = cfg.working_dir.as_deref().unwrap_or(&cfg.data_dir);
    cmd.current_dir(wd);

    cmd
}

/// The environment `build_command` would hand the child, as owned strings.
///
/// The sibling of [`debug_command`] for the half that does not ride on argv:
/// the auto-memory/CLAUDE.md switches are env vars, so a test that
/// only reads args cannot see them. Exists so a spawn assembled in
/// `core::session` can be asserted through the ACTUAL command rather than
/// through the `SpawnConfig` field it was built from — the difference between
/// pinning a wire and pinning its two halves.
#[cfg(test)]
pub fn debug_env(cfg: &SpawnConfig) -> Vec<(String, String)> {
    let cmd = build_command(cfg);
    cmd.as_std()
        .get_envs()
        .filter_map(|(k, v)| {
            Some((
                k.to_string_lossy().to_string(),
                v?.to_string_lossy().to_string(),
            ))
        })
        .collect()
}

/// Build the path-string form of the claude command for diagnostics / logging.
/// Not used by spawn; tests use it to assert flag set.
#[cfg(test)]
pub fn debug_command(cfg: &SpawnConfig) -> Vec<String> {
    let cmd = build_command(cfg);
    let std_cmd = cmd.as_std();
    let mut out = vec![std_cmd.get_program().to_string_lossy().to_string()];
    for arg in std_cmd.get_args() {
        out.push(arg.to_string_lossy().to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::AgentConfig;
    use std::path::Path;

    #[tokio::test]
    async fn a_receipt_from_another_session_never_reaches_stdin() {
        // The check used to live on `SessionHandle::send_to_all`, which left
        // `SessionAgent::deliver` and `agent.handle.input().deliver(&receipt)`
        // as receipt-gated but NOT scope-gated routes to the same stdin. Both
        // end here, so this is the test that covers all three.
        let storage = crate::storage::Storage::memory().await.unwrap();
        storage.create_session("s-a", "a", None).await.unwrap();
        storage.create_session("s-b", "b", None).await.unwrap();
        let (tx, mut rx) = mpsc::channel(4);
        let input = ParticipantInput::new("s-a", tx);

        let kind = crate::storage::MessageKind::Text.as_str();
        let from_b = storage
            .post_to_channel("s-b", "user", None, kind, "meant for the other session", None)
            .await
            .unwrap();
        assert!(
            !input.deliver(&from_b).await,
            "a receipt from another session is refused, and the refusal is reported"
        );
        assert!(
            rx.try_recv().is_err(),
            "session A's agent must not read session B's row"
        );

        // A scope check, not a blanket refusal: this input's own session lands.
        let from_a = storage
            .post_to_channel("s-a", "user", None, kind, "meant for this session", None)
            .await
            .unwrap();
        assert!(input.deliver(&from_a).await);
        // Raw, as the agent's stdin receives it: who wrote it (rc3 D23 —
        // `[user]` here, and that is the point of the label: a receipt from
        // another session would arrive looking identical without it) and when
        // the row was posted, its own `created_at` to the minute (feedback
        // #58). This is the one delivery test that keeps the time in; the
        // others strip it to pin structure.
        let page = storage.channel_after("s-a", 0, 10).await.unwrap();
        let minute = &page.rows.last().expect("the row this test posted").created_at[..16];
        assert_eq!(
            rx.try_recv().unwrap().message.content,
            format!("[user · {minute}Z] meant for this session")
        );
    }

    #[tokio::test]
    async fn a_batch_carrying_one_foreign_receipt_is_refused_whole() {
        // The batch form of the test above, and the property is deliberately
        // stronger than "the foreign row is dropped": a mismatch is a routing
        // bug in the caller, and handing the agent the REST of the batch would
        // put a partially-correct transcript in front of it — harder to reason
        // about, from either side, than none of it. So nothing goes out, and
        // `deliver_backlog`'s cursor stays put because the write reported
        // failure.
        let storage = crate::storage::Storage::memory().await.unwrap();
        storage.create_session("s-a", "a", None).await.unwrap();
        storage.create_session("s-b", "b", None).await.unwrap();
        let (tx, mut rx) = mpsc::channel(4);
        let input = ParticipantInput::new("s-a", tx);
        let kind = crate::storage::MessageKind::Text.as_str();

        let mine = storage
            .post_to_channel("s-a", "user", None, kind, "first", None)
            .await
            .unwrap();
        let theirs = storage
            .post_to_channel("s-b", "user", None, kind, "not mine", None)
            .await
            .unwrap();
        let also_mine = storage
            .post_to_channel("s-a", "user", None, kind, "third", None)
            .await
            .unwrap();

        assert!(
            !input
                .deliver_batch(&[mine.clone(), theirs, also_mine.clone()])
                .await,
            "one out-of-scope receipt refuses the batch"
        );
        assert!(
            rx.try_recv().is_err(),
            "and refusing means NOTHING was written — not the good rows either"
        );

        // A scope check, not a blanket refusal.
        assert!(input.deliver_batch(&[mine, also_mine]).await);
        assert_eq!(
            crate::storage::untimed_wire(&rx.try_recv().unwrap().message.content),
            format!("[user] first{}[user] third", crate::storage::WIRE_JOIN),
            "the batch is each row's own wire, joined — no batch-level decoration"
        );
    }

    #[tokio::test]
    async fn an_empty_batch_writes_nothing_and_reports_success() {
        // Total rather than live: `deliver_backlog` returns on an empty page
        // before it gets here. Reporting failure would be the wrong answer
        // anyway — there is no row that failed to arrive — and it would stop a
        // drain that has nothing left to do.
        let (tx, mut rx) = mpsc::channel(4);
        let input = ParticipantInput::new("s-a", tx);
        assert!(input.deliver_batch(&[]).await);
        assert!(rx.try_recv().is_err(), "an empty batch is not an empty line");
    }

    #[tokio::test]
    async fn a_buffered_page_invalidates_the_previous_turns_idle_receipt() {
        use crate::agents::turn_status::RuntimeTurns;
        use std::sync::atomic::AtomicU64;
        let (tx, mut rx) = mpsc::channel(2);
        let input = ParticipantInput::new("test", tx);
        let epoch = AtomicU64::new(0);
        assert!(input.send_page("one".into(), Some(PageEpoch { number: 1, cell: None, id: None, handing_over: None })).await);
        let mut runtime = RuntimeTurns::default();
        runtime.input(rx.recv().await.unwrap().page, true);
        runtime.idle().unwrap().confirm();
        assert!(input.confirmed_idle(1));
        assert!(input.send_page("two".into(), Some(PageEpoch { number: 2, cell: Some(&epoch), id: None, handing_over: None })).await);
        // Still waiting in the *outer* input queue; the child still reports
        // the previous turn idle. Neither epoch can retire this delivery.
        assert!(!input.confirmed_idle(2));
        assert!(!input.confirmed_idle(1));
    }

    /// The caller hears of a page before its reader can have it, once, and not at
    /// all of one that did not go out.
    #[tokio::test]
    async fn a_page_is_announced_before_it_can_be_taken_and_only_if_it_goes_out() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (tx, rx) = mpsc::channel(1);
        let rx = std::sync::Mutex::new(rx);
        let input = ParticipantInput::new("test", tx);
        let heard = AtomicUsize::new(0);
        let handing_over = || {
            heard.fetch_add(1, Ordering::Relaxed);
            assert!(rx.lock().unwrap().try_recv().is_err(), "nobody has it yet");
        };
        let page = |number| Some(PageEpoch { number, cell: None, id: None, handing_over: Some(&handing_over) });
        assert!(input.send_page("one".into(), page(1)).await);
        assert_eq!(heard.load(Ordering::Relaxed), 1);
        // No place: the wait for one is given up.
        assert!(tokio::time::timeout(std::time::Duration::from_millis(20), input.send_page("two".into(), page(2))).await.is_err());
        assert_eq!(heard.load(Ordering::Relaxed), 1);
        assert_eq!(rx.lock().unwrap().try_recv().unwrap().message.content, "one");
        rx.lock().unwrap().close();
        assert!(!input.send_page("three".into(), page(3)).await);
        assert_eq!(heard.load(Ordering::Relaxed), 1);
    }

    fn cfg() -> SpawnConfig {
        SpawnConfig {
            agent_name: "hands".into(),
            config: AgentConfig {
                agent_name: "hands".into(),
                provider: "anthropic".into(),
                model_name: "claude-opus-4-7".into(),
                base_url: None,
                auth_token: Some("sk-test".into()),
                updated_at: String::new(),
                context_window: None,
                cli_settings: None,
                claude_config_dir: None,
                runtime: String::new(),
            },
            system_prompt_path: Path::new("/tmp/bot-hq-test-prompt.txt").to_path_buf(),
            mcp_config_path: Some(Path::new("/tmp/mcp.json").to_path_buf()),
            working_dir: Some(Path::new("/tmp/repo").to_path_buf()),
            claude_bin: Some("claude".into()),
            session_id: "test-session".into(),
            resume_session_id: None,
            project: Some("acme-app-exporter".into()),
            data_dir: Path::new("/tmp/data").to_path_buf(),
            capabilities: crate::agents::ResolvedCapabilities::Known(
                crate::agents::CapabilitySet::preset_hands(),
            ),
            overrides: crate::claude_config::AgentOverride::default(),
            blank_cli_attribution: false,
            opened_reads: false,
            hook_failure_blocks: false,
            sandbox: None,
            hook_ticket: None,
            account_dir: None,
            account_email: None,
            account_org: None,
            codex: None,
            forwarded_mcp: Vec::new(),
        }
    }

    /// The child's env as `build_command` sets it, REMOVALS included — the
    /// `(name, None)` pairs `debug_env` drops. An inherited credential is only
    /// provably gone when its removal is in this list.
    fn env_ops(c: &SpawnConfig) -> Vec<(String, Option<String>)> {
        build_command(c)
            .as_std()
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect()
    }

    /// 0090: the account is explicit. Every inherited auth/billing variable in
    /// [`AUTH_ENV_SCRUB`] is REMOVED from the child (the app may have been
    /// launched from a shell that exports an API key, which would move the
    /// participant off the subscription silently), and `CLAUDE_CONFIG_DIR` is
    /// set only for a custom account — the default dir is left to the CLI, an
    /// explicit `~/.claude` being a different Keychain item.
    #[test]
    fn apply_account_env_scrubs_the_auth_list_and_sets_the_dir_only_for_a_custom_account() {
        let mut c = cfg();
        c.config.auth_token = None;
        let ops = env_ops(&c);
        for name in AUTH_ENV_SCRUB {
            assert!(
                ops.iter().any(|(k, v)| k == name && v.is_none()),
                "{name} must be removed from the child env: {ops:?}"
            );
        }
        assert!(
            !ops.iter().any(|(k, v)| k == "CLAUDE_CONFIG_DIR" && v.is_some()),
            "the default account sets no CLAUDE_CONFIG_DIR: {ops:?}"
        );

        c.account_dir = Some("/Users/me/.claude-acct-2".into());
        let ops = env_ops(&c);
        assert!(
            ops.iter()
                .any(|(k, v)| k == "CLAUDE_CONFIG_DIR" && v.as_deref() == Some("/Users/me/.claude-acct-2")),
            "a custom account sets CLAUDE_CONFIG_DIR: {ops:?}"
        );
        // The dir is set AFTER its own removal (last write wins), so the env
        // the child sees carries the value, not the removal.
        let last = ops.iter().rev().find(|(k, _)| k == "CLAUDE_CONFIG_DIR").unwrap();
        assert_eq!(last.1.as_deref(), Some("/Users/me/.claude-acct-2"));
    }

    /// The ordering pin (E4): the scrub runs BEFORE bot-hq's own env, so a
    /// gateway model's credential and base URL — set by `build_command` from
    /// the model row — survive it, on a custom account too. Move
    /// `apply_account_env` below `cmd.env("ANTHROPIC_AUTH_TOKEN", …)` and this
    /// goes red: the removal would be the last write.
    /// #217 C2a: BOTH postures carry the boundary — the private files as
    /// absolute `Read(…)` deny rules (bot-hq's own databases under the
    /// participant's data folder among them) and the `SessionStart` step that
    /// unsets private variables before each Bash command, after the
    /// compaction group, its paths single-quoted. Delete `apply_boundary` on
    /// either branch and its half goes red.
    #[test]
    fn both_postures_carry_the_boundary_rules_and_its_session_start_step() {
        for (who, c) in [("the edit-capable role", cfg()), ("the read-only role", eyes_cfg())] {
            let s = settings_arg_of(&c).unwrap_or_else(|| panic!("{who} passes --settings"));
            let deny: Vec<&str> = s["permissions"]["deny"].as_array().unwrap_or_else(|| panic!("{who}: {s}")).iter().filter_map(|r| r.as_str()).collect();
            // Key files under home, the data folder and the working folder (#236).
            for rule in ["Read(//**/.env)", "Read(~/**/*.pem)", "Read(//tmp/data/**/*.pem)", "Read(//tmp/repo/**/*.key)", "Read(~/.ssh/**)", "Read(//tmp/data/.local/*.db)"] {
                assert!(deny.contains(&rule), "{who}: {rule} missing from {deny:?}");
            }
            let start = s["hooks"]["SessionStart"].as_array().unwrap_or_else(|| panic!("{who}: {s}"));
            assert_eq!(start.first().and_then(|g| g["matcher"].as_str()), Some("compact"), "{who}: {s}");
            let step = start.last().unwrap();
            assert!(step.get("matcher").is_none(), "{who}: every source of a session start: {s}");
            let command = step["hooks"][0]["command"].as_str().unwrap();
            assert!(command.ends_with("policy-check private-env-file --data-dir '/tmp/data'") && command.starts_with('\''), "{who}: {command}");
            assert_eq!(s["disableAllHooks"], serde_json::json!(false), "{who}: {s}");
        }
    }

    /// A deny list the model row brings is kept and joined; a `permissions`
    /// of a shape Claude Code does not document is replaced, so the whole
    /// settings argument is not ignored with the hooks in it.
    #[test]
    fn a_model_rows_deny_rules_are_joined_and_a_strange_permissions_is_replaced() {
        for c in [cfg(), eyes_cfg()] {
            let mut joined = c.clone();
            joined.config.cli_settings = Some(r#"{"permissions": {"deny": ["Bash(curl:*)"], "allow": ["WebFetch"]}}"#.into());
            let s = settings_arg_of(&joined).unwrap();
            let deny = s["permissions"]["deny"].as_array().unwrap();
            assert_eq!(deny[0], serde_json::json!("Bash(curl:*)"), "{s}");
            assert!(deny.contains(&serde_json::json!("Read(//**/.env)")), "{s}");
            assert_eq!(s["permissions"]["allow"], serde_json::json!(["WebFetch"]), "{s}");

            let mut strange = c.clone();
            strange.config.cli_settings = Some(r#"{"permissions": "all"}"#.into());
            let s = settings_arg_of(&strange).unwrap();
            assert!(s["permissions"]["deny"].as_array().unwrap().contains(&serde_json::json!("Read(//**/.env)")), "{s}");
            assert!(s["hooks"]["SessionStart"].as_array().unwrap().len() >= 2, "{s}");
        }
    }

    /// #217 C2b-3: a prepared sandbox reaches `--settings` on both postures —
    /// the block, merged with the model row's own `sandbox` keeping only what
    /// narrows, and the file tools' deny rules beside the boundary's. Without
    /// one, the settings carry the model row's `sandbox` untouched and no
    /// sandbox rule. Deleting either `apply_sandbox` call turns its half red.
    #[test]
    fn a_prepared_sandbox_reaches_the_settings_of_both_postures() {
        use crate::policy::sandbox_settings::SandboxSettings;
        let prepared = SandboxSettings {
            block: serde_json::json!({
                "enabled": true,
                "allowUnsandboxedCommands": false,
                "network": { "allowedDomains": ["github.com"], "strictAllowlist": true },
                "filesystem": { "denyWrite": ["/tmp/data"] }
            }),
            edit_denies: vec!["Edit(//tmp/data)".into(), "Edit(//tmp/data/**)".into()],
            network: Default::default(),
            gh_config_dir: Some(std::path::PathBuf::from("/tmp/data/.local/sandbox-gh")),
        };
        let row = r#"{"sandbox": {"excludedCommands": ["git *"], "filesystem": {"denyRead": ["~/.pgpass"]}}}"#;
        for c in [cfg(), eyes_cfg()] {
            let who = c.agent_name.clone();
            let mut on = c.clone();
            on.config.cli_settings = Some(row.into());
            on.sandbox = Some(prepared.clone());
            let s = settings_arg_of(&on).unwrap();
            assert_eq!(s["sandbox"]["enabled"], serde_json::json!(true), "{who}: {s}");
            assert!(s["sandbox"].get("excludedCommands").is_none(), "{who}: {s}");
            assert_eq!(s["sandbox"]["filesystem"]["denyRead"], serde_json::json!(["~/.pgpass"]), "{who}: {s}");
            let deny = s["permissions"]["deny"].as_array().unwrap();
            assert!(deny.contains(&serde_json::json!("Edit(//tmp/data/**)")), "{who}: {s}");
            assert!(deny.contains(&serde_json::json!("Read(//**/.env)")), "{who}: {s}");
            assert_eq!(s["env"]["GH_CONFIG_DIR"], "/tmp/data/.local/sandbox-gh", "{who}: {s}");
            assert_eq!(s["env"]["GH_NO_UPDATE_NOTIFIER"], "1", "{who}: {s}");
            // The scrub step keeps the sandbox runtime's own proxy (#235).
            let step = |s: &serde_json::Value| s["hooks"]["SessionStart"].as_array().unwrap().last().unwrap()["hooks"][0]["command"].as_str().unwrap().to_string();
            assert!(step(&s).ends_with("policy-check private-env-file --data-dir '/tmp/data' --sandboxed"), "{who}: {s}");

            // An `allow` the host check cannot read: `permissions` replaced by
            // the deny rules, and gh's variables still in.
            let mut odd = on.clone();
            odd.config.cli_settings = Some(r#"{"permissions": {"allow": "WebFetch(domain:x.example)"}}"#.into());
            let s = settings_arg_of(&odd).unwrap();
            assert!(s["permissions"].get("allow").is_none(), "{who}: {s}");
            assert!(s["permissions"]["deny"].as_array().unwrap().contains(&serde_json::json!("Edit(//tmp/data)")), "{who}: {s}");
            assert_eq!(s["env"]["GH_CONFIG_DIR"], "/tmp/data/.local/sandbox-gh", "{who}: {s}");
            assert_eq!(s["env"]["GH_NO_UPDATE_NOTIFIER"], "1", "{who}: {s}");
            assert!(step(&s).ends_with("--data-dir '/tmp/data' --sandboxed"), "{who}: {s}");

            // A `permissions` the rules cannot join: replaced, the rules kept.
            let mut strange = on.clone();
            strange.config.cli_settings = Some(r#"{"permissions": {"deny": "all"}}"#.into());
            let s = settings_arg_of(&strange).unwrap();
            let deny = s["permissions"]["deny"].as_array().unwrap();
            assert!(deny.contains(&serde_json::json!("Edit(//tmp/data)")) && deny.contains(&serde_json::json!("Read(//**/.env)")), "{who}: {s}");
            assert!(step(&s).ends_with("--data-dir '/tmp/data' --sandboxed"), "{who}: {s}");

            let mut off = c.clone();
            off.config.cli_settings = Some(row.into());
            let s = settings_arg_of(&off).unwrap();
            assert_eq!(s["sandbox"], serde_json::from_str::<serde_json::Value>(row).unwrap()["sandbox"], "{who}: {s}");
            assert!(!s.to_string().contains("Edit(//"), "{who}: {s}");
            assert!(!s.to_string().contains("GH_CONFIG_DIR"), "{who}: {s}");
            assert!(step(&s).ends_with("policy-check private-env-file --data-dir '/tmp/data'"), "{who}: the opted-out step is unmarked: {s}");
        }
    }

    /// The private variables of the app's environment are removed from the
    /// child; plain ones are not touched; what bot-hq sets afterwards for the
    /// runtime itself stands.
    #[test]
    fn private_variables_are_removed_and_a_token_set_afterwards_stands() {
        let mut cmd = Command::new("true");
        remove_private_env(
            &mut cmd,
            [("CANARY_API_TOKEN", "canary-value-0301"), ("CANARY_PLAIN", "x"), ("CANARY_URL", "https://u:canary-value-0302@example.invalid"), ("ANTHROPIC_AUTH_TOKEN", "inherited")],
        );
        cmd.env("ANTHROPIC_AUTH_TOKEN", "the-rows-own");
        let ops: Vec<(String, Option<String>)> = cmd
            .as_std()
            .get_envs()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned())))
            .collect();
        let last_of = |name: &str| ops.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.clone());
        assert_eq!(last_of("CANARY_API_TOKEN"), Some(None), "{ops:?}");
        assert_eq!(last_of("CANARY_URL"), Some(None), "{ops:?}");
        assert_eq!(last_of("CANARY_PLAIN"), None, "{ops:?}");
        assert_eq!(last_of("ANTHROPIC_AUTH_TOKEN"), Some(Some("the-rows-own".into())), "{ops:?}");
    }

    #[test]
    fn a_gateway_models_token_survives_the_account_scrub() {
        let mut c = cfg();
        c.config.auth_token = Some("ds-token".into());
        c.config.base_url = Some("https://api.deepseek.com/anthropic".into());
        c.account_dir = Some("/Users/me/.claude-acct-2".into());
        let ops = env_ops(&c);
        let last_of = |name: &str| ops.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v.clone());
        assert_eq!(last_of("ANTHROPIC_AUTH_TOKEN"), Some(Some("ds-token".into())));
        assert!(
            last_of("ANTHROPIC_BASE_URL").flatten().is_some(),
            "the gateway base URL is still set: {ops:?}"
        );
        assert_eq!(
            last_of("CLAUDE_CONFIG_DIR"),
            Some(Some("/Users/me/.claude-acct-2".into()))
        );
    }

    /// `parse_auth_status` over the two bodies gate `a7e94fdd` measured on
    /// 2.1.284 (the default dir signed in; an empty custom dir), plus the
    /// shapes that are NOT an answer. Decided from the JSON — the exit code
    /// was never read.
    #[test]
    fn auth_status_json_decides_login() {
        let signed_in = r#"{
  "loggedIn": true,
  "authMethod": "claude.ai",
  "apiProvider": "firstParty",
  "analyticsDisabled": false,
  "projectsDirectory": "/Users/me/.claude/projects",
  "configDirectory": "/Users/me/.claude",
  "email": "me@example.com",
  "orgId": "a0e69d15-18db-47fd-9b4a-9f05a248ad41",
  "orgName": "me@example.com's Organization",
  "subscriptionType": "max"
}"#;
        assert_eq!(
            parse_auth_status(signed_in),
            AuthProbe::LoggedIn {
                auth_method: Some("claude.ai".into()),
                email: Some("me@example.com".into()),
                org_id: Some("a0e69d15-18db-47fd-9b4a-9f05a248ad41".into()),
                subscription_type: Some("max".into()),
            }
        );
        let empty_dir = r#"{
  "loggedIn": false,
  "authMethod": "none",
  "apiProvider": "firstParty",
  "analyticsDisabled": false,
  "projectsDirectory": "/tmp/x/projects",
  "configDirectory": "/tmp/x"
}"#;
        assert_eq!(parse_auth_status(empty_dir), AuthProbe::LoggedOut);
        for not_an_answer in ["", "not json", "[]", r#"{"email":"me@example.com"}"#] {
            assert!(
                matches!(parse_auth_status(not_an_answer), AuthProbe::Unreadable(_)),
                "{not_an_answer:?} is not an answer"
            );
        }
    }

    /// A missing custom dir is "logged out" without asking the CLI — which
    /// would create it on contact.
    #[tokio::test]
    async fn auth_status_reports_a_missing_custom_dir_as_logged_out_without_launching() {
        let probe = auth_status("/definitely/not/a/claude/binary", Some("/no/such/dir/for/bot-hq")).await;
        assert_eq!(probe, AuthProbe::LoggedOut);
    }

    /// The login command the refusal names: the subscription sign-in in this
    /// machine's shell, never the interactive menu that also offers Console
    /// (API billing). Each shell's exact text is pinned in `account_setup`.
    #[test]
    fn login_command_uses_the_subscription_sign_in() {
        use crate::agents::account_setup::{self, Shell};
        let command = login_command("/Users/me/.claude-acct-2");
        assert_eq!(command, account_setup::login_command(Shell::host(), "/Users/me/.claude-acct-2"));
        assert!(command.contains("claude auth login --claudeai"), "{command}");
        assert!(!command.contains("/login"), "{command}");
    }

    /// A config for a role WITHOUT `edit_files` — the read-only spawn posture.
    ///
    /// It still sets the agent name, but the name no longer decides anything
    /// here: it is kept because the per-agent claude-overrides lookup
    /// (`resolve_agent_overrides`) is keyed on it. What moves the posture is the
    /// capability set — `posture_follows_the_capability_set_not_the_name` is the
    /// test that proves the name is inert.
    fn eyes_cfg() -> SpawnConfig {
        let mut c = cfg();
        c.agent_name = "eyes".into();
        c.config.agent_name = "eyes".into();
        c.capabilities = crate::agents::ResolvedCapabilities::Known(
            crate::agents::CapabilitySet::preset_eyes(),
        );
        c
    }

    /// The `--settings` value of a built command, or `None` when the flag is
    /// absent — the read-only branch passed none at all until 0079.
    fn settings_arg_of(c: &SpawnConfig) -> Option<serde_json::Value> {
        let args = debug_command(c);
        let raw = args.iter().skip_while(|a| *a != "--settings").nth(1)?;
        Some(serde_json::from_str(raw).expect("--settings must be valid JSON"))
    }

    const FABLE_OVERRIDE: &str =
        r#"{"modelOverrides":{"claude-fable-5":"claude-fable-5-1"}}"#;

    /// 0079: a model row's `cli_settings` reaches the CLI on BOTH spawn
    /// postures. The read-only half is the wire that was missing: until this
    /// shipped, only the edit-capable branch built a `--settings` argument (for
    /// the Tool-Gate hook), so a `modelOverrides` fix for the executor left the
    /// reviewer on the same model's 200k default. Kill-test: delete the
    /// `model_cli_settings` block on either branch and its half goes red.
    #[test]
    fn model_cli_settings_reach_both_spawn_postures() {
        let mut hands = cfg();
        hands.config.cli_settings = Some(FABLE_OVERRIDE.into());
        let s = settings_arg_of(&hands).expect("edit-capable branch passes --settings");
        assert_eq!(
            s["modelOverrides"]["claude-fable-5"],
            serde_json::json!("claude-fable-5-1"),
            "got {s}"
        );
        assert!(
            s["hooks"]["PreToolUse"].is_array(),
            "the Tool-Gate hook must survive the merge: {s}"
        );

        let mut eyes = eyes_cfg();
        eyes.config.cli_settings = Some(FABLE_OVERRIDE.into());
        let s = settings_arg_of(&eyes).expect("read-only branch passes --settings too");
        assert_eq!(
            s["modelOverrides"]["claude-fable-5"],
            serde_json::json!("claude-fable-5-1"),
            "got {s}"
        );
        assert!(
            !s.to_string().contains("policy-check tool-gate"),
            "the read-only posture carries no Tool Gate hook — dontAsk + the lists enforce it: {s}"
        );
        assert!(
            s["hooks"]["PreToolUse"].to_string().contains("policy-check shell-lint"),
            "the shell-lint hook must survive the merge: {s}"
        );
        assert!(
            s["hooks"]["SessionStart"].is_array(),
            "the post-compaction handoff hook must survive the merge: {s}"
        );
    }

    /// The registry's `models.context_window` reaches the CLI as
    /// `CLAUDE_CODE_MAX_CONTEXT_TOKENS`, on both postures. The CLI (2.1.291)
    /// takes that variable as the window of a model id it does not recognise
    /// as Claude's own — the only lever it has for one: `modelOverrides` makes
    /// it send the mapped Claude model's request profile, which OpenRouter
    /// answered with `400 … configuration_update is not supported on
    /// xiaomi/mimo-v2.6-pro` (2026-10-07). Until this, the column had no reader
    /// at spawn and a 1.1M row ran at the CLI's 200k default. Kill-test: drop
    /// the `cmd.env("CLAUDE_CODE_MAX_CONTEXT_TOKENS", …)` line.
    #[test]
    fn the_registry_window_reaches_the_cli_env_on_both_postures() {
        for mut c in [cfg(), eyes_cfg()] {
            c.config.model_name = "xiaomi/mimo-v2.6-pro".into();
            c.config.context_window = Some(1_000_000);
            let env = debug_env(&c);
            assert!(
                env.contains(&("CLAUDE_CODE_MAX_CONTEXT_TOKENS".into(), "1000000".into())),
                "{}: {env:?}",
                c.agent_name
            );
        }
    }

    #[test]
    fn skill_budget_defaults_only_when_unset_on_both_postures() {
        const NAME: &str = "SLASH_COMMAND_TOOL_CHAR_BUDGET";
        for mut c in [cfg(), eyes_cfg()] {
            let budget = |c: &SpawnConfig, inherited| {
                let cmd = build_command_with_skill_budget(c, inherited);
                cmd.as_std().get_envs().find(|(k, _)| *k == NAME)
                    .map(|(_, v)| v.unwrap().to_owned())
            };
            assert_eq!(budget(&c, None), Some("8000".into()));
            for value in ["", "12345"] {
                assert_eq!(budget(&c, Some(value.into())), None);
                c.config.cli_settings = Some(serde_json::json!({"env": {(NAME): value}}).to_string());
                assert_eq!(budget(&c, None), None);
                assert_eq!(settings_arg_of(&c).unwrap()["env"][NAME], value);
                c.config.cli_settings = None;
            }
        }
    }

    /// No window on the row, or a zero (the dialog cannot save one, but a row
    /// written any other way can carry it), hands the CLI nothing — its own
    /// default stays, and the pump's mismatch notice says so.
    #[test]
    fn a_row_without_a_window_sets_no_max_context_env() {
        for window in [None, Some(0)] {
            let mut c = cfg();
            c.config.context_window = window;
            let env = debug_env(&c);
            assert!(
                !env.iter().any(|(k, _)| k == "CLAUDE_CODE_MAX_CONTEXT_TOKENS"),
                "{window:?}: {env:?}"
            );
        }
    }

    /// The window a conversation is compacted in, on both postures: passed by
    /// name where the CLI's own default is 400,000 tokens, and not at all for
    /// another provider, a model with a smaller window or a row that names its
    /// own.
    #[test]
    fn the_auto_compact_window_is_passed_only_where_it_is_the_clis_own_default() {
        const NAME: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
        for mut c in [cfg(), eyes_cfg()] {
            let passed = |c: &SpawnConfig| settings_arg_of(c).expect("--settings")["env"][NAME].clone();
            c.config.model_name = "claude-opus-5-6".into();
            c.config.context_window = Some(1_000_000);
            assert_eq!(passed(&c), "400000", "{}", c.agent_name);

            c.config.cli_settings = Some(r#"{"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"600000"}}"#.into());
            assert_eq!(passed(&c), "600000", "the row's own stands");
            c.config.cli_settings = Some(r#"{"autoCompactWindow":600000}"#.into());
            assert!(passed(&c).is_null(), "the variable would win over the row's key");
            c.config.cli_settings = None;

            for inert in [None, Some(200_000)] {
                c.config.context_window = inert;
                assert_eq!(passed(&c), "400000", "a row's window is inert for a Claude id");
            }
            c.config.context_window = Some(1_000_000);
            c.config.model_name = "claude-haiku-4-5".into();
            assert!(passed(&c).is_null(), "a model with a smaller window");
            c.config.model_name = "claude-opus-5-6".into();
            c.config.base_url = Some("https://gateway.example".into());
            assert!(passed(&c).is_null(), "a gateway's model compacts near its whole window");
            c.config.base_url = None;
            c.config.model_name = "vendor/model".into();
            assert!(passed(&c).is_null(), "an id the CLI cannot place");
        }
    }

    /// Control for the test above: with no `cli_settings` neither branch's
    /// `--settings` carries a `modelOverrides` key — the read-only branch's
    /// holds its hooks and nothing else.
    #[test]
    fn a_model_without_cli_settings_injects_nothing() {
        let s = settings_arg_of(&eyes_cfg()).expect("the handoff hook rides --settings");
        let keys: Vec<&str> = s.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["disableAllHooks", "env", "hooks", "permissions"], "hooks, managed env and the boundary's deny rules: {s}");
        let s = settings_arg_of(&cfg()).expect("hook branch always passes --settings");
        assert!(s.get("modelOverrides").is_none(), "got {s}");
    }

    /// A per-role override is the user's explicit word about THIS participant;
    /// the model row speaks for everyone on that model — so on a key both set,
    /// the override wins and the model fills only the gaps.
    #[test]
    fn a_role_override_outranks_the_model_row_on_a_shared_key() {
        use crate::claude_config::{save_overrides, ClaudeOverrides};
        let dir = tempfile::tempdir().unwrap();
        let mut store = ClaudeOverrides::default();
        store.per_role.entry("hands".into()).or_default().ultracode = Some(true);
        save_overrides(dir.path(), &store).unwrap();

        let mut c = cfg();
        c.data_dir = dir.path().to_path_buf();
        c.overrides = crate::claude_config::resolve_agent_overrides(
            &crate::claude_config::load_overrides(dir.path()),
            Some("hands"),
        );
        // The model row disagrees on `ultracode` AND adds a key of its own.
        c.config.cli_settings =
            Some(r#"{"ultracode":false,"modelOverrides":{"claude-fable-5":"claude-fable-5-1"}}"#.into());
        let s = settings_arg_of(&c).unwrap();
        assert_eq!(s["ultracode"], serde_json::json!(true), "override must win: {s}");
        assert_eq!(
            s["modelOverrides"]["claude-fable-5"],
            serde_json::json!("claude-fable-5-1"),
            "model row must fill the gap: {s}"
        );
    }

    /// A row that is not a JSON object injects nothing — and on the hook branch
    /// the hook is untouched. claude-code silently ignores a malformed
    /// `--settings` in `-p` mode, which would take the Tool Gate down with it.
    #[test]
    fn malformed_cli_settings_are_dropped_not_injected() {
        for bad in ["{not json", "[1,2]", "\"modelOverrides\"", "42"] {
            let mut hands = cfg();
            hands.config.cli_settings = Some(bad.into());
            let s = settings_arg_of(&hands).expect("hook branch always passes --settings");
            assert!(s["hooks"]["PreToolUse"].is_array(), "{bad}: hook lost: {s}");
            assert!(s.get("modelOverrides").is_none(), "{bad}: injected: {s}");

            let mut eyes = eyes_cfg();
            eyes.config.cli_settings = Some(bad.into());
            let s = settings_arg_of(&eyes).expect("the handoff hook rides --settings");
            assert!(s["hooks"]["SessionStart"].is_array(), "{bad}: hook lost: {s}");
            assert_eq!(s.as_object().unwrap().len(), 4, "{bad}: only hooks, their switch, managed env and the boundary's deny rules: {s}");
        }
    }

    #[test]
    fn agent_health_wire_strings() {
        // B2: the as_str values are the wire contract with the frontend
        // (session:agent_health payload + HealthDot styling) — lock them.
        assert_eq!(AgentHealth::Running.as_str(), "running");
        assert_eq!(AgentHealth::Retrying.as_str(), "retrying");
        assert_eq!(AgentHealth::Stalled.as_str(), "stalled");
        assert_eq!(AgentHealth::Dead.as_str(), "dead");
    }

    // A real process group under the fake participant, even on macOS,
    // where the setsid utility is unavailable.
    #[cfg(unix)]
    #[test]
    fn background_group_fixture() {
        use std::os::unix::process::CommandExt;
        if std::env::var_os("BHQ_GROUP_FIXTURE").is_none() { return; }
        let command = if std::env::var_os("BHQ_CHECK_ORDER").is_some() {
            // Save the original parent before a possible reparent to init.
            r#"owner=$PPID
               trap 'if kill -0 "$owner" 2>/dev/null; then echo live; else echo gone; fi > order; exit 0' TERM
               echo $$ > leaf
               n=0; while [ "$n" -lt 300 ]; do sleep 0.05; n=$((n+1)); done"#
        } else {
            "trap '' TERM; echo $$ > leaf; exec /bin/sleep 30"
        };
        let mut child = crate::process::command("/bin/sh")
            .args(["-c", command])
            .process_group(0).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
            .spawn().unwrap();
        child.wait().unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn permanent_stops_reach_background_groups_but_pause_does_not() {
        use crate::restart::procs::observe;
        // An isolated registry: the restart reaper must never see another
        // test's participant, even under a parallel suite.
        if std::env::var_os("BHQ_GROUP_HARNESS").is_none() {
            let result = crate::process::command(std::env::current_exe().unwrap())
                .args(["--exact", "agents::spawn::tests::permanent_stops_reach_background_groups_but_pause_does_not", "--nocapture"])
                .env("BHQ_GROUP_HARNESS", "1").status().unwrap();
            assert!(result.success());
            return;
        }
        let mut missed = vec![];
        for stop in ["close", "replacement", "pause escalation", "restart"] {
            let dir = tempfile::tempdir().unwrap();
            let mut cmd = crate::process::tokio_command(std::env::current_exe().unwrap());
            cmd.args(["--exact", "agents::spawn::tests::background_group_fixture"])
                .current_dir(dir.path()).env("BHQ_GROUP_FIXTURE", "1");
            let check_order = matches!(stop, "close" | "replacement");
            if check_order { cmd.env("BHQ_CHECK_ORDER", "1"); }
            let mut config = cfg();
            config.session_id = stop.to_string();
            let mut handle = spawn_with_command(config, cmd).await.unwrap();
            let pid = tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Some(pid) = std::fs::read_to_string(dir.path().join("leaf")).ok()
                        .and_then(|s| s.trim().parse::<u32>().ok()) { break pid; }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.unwrap();
            let (leaf, parent) = observe(pid).unwrap().unwrap();
            assert_eq!(groups_of(stop, "hands"), vec![parent]);
            assert_eq!(unsafe { libc::getpgid(pid as i32) }, pid as i32);
            let alive = || observe(pid).unwrap().is_some_and(|(p, _)| p.start == leaf.start);
            assert_eq!(stop_group(stop, "hands"), GroupStop::Signalled);
            assert!(await_stopped(stop, "hands").await);
            assert!(alive());
            assert_eq!(continue_groups(stop), (1, 0));
            match stop {
                "restart" => {
                    crate::agents::descendant_stop::at_restart().await;
                    reap_all_children();
                }
                "close" => handle.kill(),
                "pause escalation" => handle.stop_control().end_for_pause(),
                _ => handle.stop_control().retire_and_wait(Duration::from_secs(5)).await.unwrap(),
            }
            tokio::time::timeout(Duration::from_secs(5), handle.wait_stopped()).await.unwrap().unwrap();
            for _ in 0..30 {
                if !alive() { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let survives = alive();
            if survives != (stop == "pause escalation") { missed.push(stop); }
            if check_order && std::fs::read_to_string(dir.path().join("order")).as_deref().ok() != Some("gone\n") {
                missed.push("owner still alive at TERM or no TERM");
            }
            if survives {
                // SAFETY: our fixture's own child, checked again by birth.
                unsafe { libc::kill(pid as i32, libc::SIGKILL); }
            }
        }
        assert!(missed.is_empty(), "unexpected separate group lifetime at {missed:?}");
    }

    /// Batch 1 guarantee: killing an agent reaps its TOOL CHILDREN, not just the
    /// parent. We spawn a group leader that backgrounds a long-lived grandchild,
    /// group-kill via `kill_child(leader_pid)`, and assert the grandchild dies —
    /// proving we signal the process GROUP (`-pid`), not the lone parent. Without
    /// `process_group(0)` + the `-pid` signal this orphan would survive on init.
    #[cfg(unix)]
    #[test]
    fn kill_child_reaps_the_whole_process_group() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::process::CommandExt;
        use std::process::{Command as StdCommand, Stdio};

        // `sleep 600 &` = backgrounded grandchild; `echo $!` prints its pid; the
        // leader then `exec`s a blocking sleep so the group stays alive until we
        // kill it. `sh -c` runs without job control, so the bg job shares the
        // leader's PGID. `exec`, not a second fork: a fork racing the group
        // SIGKILL can leave its child alive on macOS (seen 2026-10-18, a
        // `sleep 600` orphaned on init), and stderr is null so a survivor can
        // never hold the test runner's output pipe open.
        let mut leader = StdCommand::new("sh")
            .arg("-c")
            .arg("sleep 600 & echo $!; exec sleep 600")
            .process_group(0) // mirror spawn_agent: leader is its group's leader
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sh leader");

        let stdout = leader.stdout.take().expect("piped stdout");
        let mut line = String::new();
        BufReader::new(stdout)
            .read_line(&mut line)
            .expect("read grandchild pid");
        let grandchild: i32 = line.trim().parse().expect("parse grandchild pid");

        // Alive before the kill.
        assert_eq!(
            unsafe { libc::kill(grandchild, 0) },
            0,
            "grandchild should be alive pre-kill"
        );

        // Group-kill through the production reaper.
        kill_child(leader.id());

        // Poll for the grandchild to vanish (signal delivery + init reaping the
        // reparented zombie is near-instant; the slack just avoids flakiness).
        let gone = (0..300).any(|_| {
            if unsafe { libc::kill(grandchild, 0) } != 0 {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            false
        });
        let _ = leader.wait(); // reap the leader zombie
        assert!(gone, "group-kill must reap the grandchild (tool child)");
    }

    #[test]
    fn transient_api_statuses_are_retryable() {
        for s in [408, 425, 429, 500, 502, 503, 504, 529] {
            assert!(is_transient_api_error(s), "{s} should be transient");
        }
    }

    #[test]
    fn permanent_api_statuses_are_not_retryable() {
        // 400 = the DeepSeek system-role rejection; auth/forbidden/not-found
        // and semantic 4xx never clear on a blind retry.
        for s in [400, 401, 403, 404, 409, 413, 422, 451] {
            assert!(!is_transient_api_error(s), "{s} should be permanent");
        }
    }

    #[test]
    fn backoff_doubles_then_caps() {
        let p = RetryPolicy {
            max_retries: 5,
            base_delay: Duration::from_secs(2),
            max_delay: Duration::from_secs(30),
        };
        assert_eq!(p.backoff(1), Duration::from_secs(2));
        assert_eq!(p.backoff(2), Duration::from_secs(4));
        assert_eq!(p.backoff(3), Duration::from_secs(8));
        assert_eq!(p.backoff(4), Duration::from_secs(16));
        assert_eq!(p.backoff(5), Duration::from_secs(30)); // 32 → capped
        assert_eq!(p.backoff(99), Duration::from_secs(30));
    }

    #[test]
    fn repo_less_spawn_falls_back_to_data_dir_cwd() {
        let mut c = cfg();
        c.working_dir = None;
        let cmd = build_command(&c);
        assert_eq!(cmd.as_std().get_current_dir(), Some(Path::new("/tmp/data")));
    }

    #[test]
    fn pinned_working_dir_wins_over_data_dir_fallback() {
        let cmd = build_command(&cfg());
        assert_eq!(cmd.as_std().get_current_dir(), Some(Path::new("/tmp/repo")));
    }

    /// **The agent subprocess carries the session id the git hooks read** —
    /// CODEBASE.md seam 6 listed this producer as UNPINNED ("cut ⇒ findings
    /// gate silently skipped, pushes under `ask` blocked") until round 8.
    /// Kill-tested: comment out the `BOT_HQ_SESSION_ID` env line in
    /// `build_command` and this goes red.
    /// #217 C2b-2: the hook ticket reaches the runtime when the spawn has one,
    /// and nothing named like it is set when it does not.
    #[test]
    fn build_command_carries_the_hook_ticket_when_the_spawn_has_one() {
        let env_of = |c: &SpawnConfig| {
            build_command(c).as_std().get_envs().find_map(|(k, v)| {
                (k == std::ffi::OsStr::new(crate::signaling::HOOK_TICKET_ENV)).then(|| v.map(|v| v.to_owned()))
            })
        };
        let mut c = cfg();
        assert_eq!(env_of(&c), None);
        c.hook_ticket = Some("t".repeat(64));
        assert_eq!(env_of(&c).flatten().as_deref(), Some(std::ffi::OsStr::new(&"t".repeat(64))));
    }

    #[test]
    fn build_command_sets_the_session_id_the_hooks_read() {
        let c = cfg();
        let cmd = build_command(&c);
        let sid = cmd.as_std().get_envs().find_map(|(k, v)| {
            (k == std::ffi::OsStr::new("BOT_HQ_SESSION_ID")).then(|| v.map(|v| v.to_owned()))
        });
        assert_eq!(
            sid.flatten().as_deref(),
            Some(std::ffi::OsStr::new(c.session_id.as_str())),
            "BOT_HQ_SESSION_ID must be set to the session id on every agent spawn"
        );
    }

    #[test]
    fn overrides_merge_into_settings_and_env() {
        use crate::claude_config::{save_overrides, ClaudeOverrides, SkillVisibility};
        let dir = tempfile::tempdir().unwrap();
        let mut store = ClaudeOverrides::default();
        let hands = store.per_role.entry("hands".into()).or_default();
        hands
            .skills
            .insert("my-skill".into(), SkillVisibility::UserInvocableOnly);
        hands.effort = Some("high".into());
        save_overrides(dir.path(), &store).unwrap();

        // The spawn path resolves the store against the ROLE and hands the
        // result to `build_command` — mirrored here by the caller.
        let mut c = cfg();
        c.data_dir = dir.path().to_path_buf();
        c.overrides = crate::claude_config::resolve_agent_overrides(
            &crate::claude_config::load_overrides(dir.path()),
            Some("hands"),
        );

        // The injected --settings carries the override fragment alongside the hook.
        let args = debug_command(&c);
        let settings_arg = args
            .iter()
            .skip_while(|a| *a != "--settings")
            .nth(1)
            .expect("--settings present");
        assert!(
            settings_arg.contains("skillOverrides"),
            "got {settings_arg}"
        );
        assert!(
            settings_arg.contains("user-invocable-only"),
            "got {settings_arg}"
        );
        assert!(
            settings_arg.contains("PreToolUse"),
            "hook must survive merge"
        );

        // Effort uses the mutable CLI flag; the force env is explicitly removed.
        let cmd = build_command(&c);
        assert_eq!(effort_flag(&c).as_deref(), Some("high"));
        assert!(cmd.as_std().get_envs().any(|(k, v)| k == "CLAUDE_CODE_EFFORT_LEVEL" && v.is_none()));
    }

    /// The persistent half of a cross-layer overlay, resolved the way the spawn
    /// path resolves it.
    ///
    /// **The three reconcile tests below used to write this to a file under
    /// `c.data_dir` and nothing read it back.** Overrides stopped being loaded
    /// inside `build_command` when they moved onto `SpawnConfig.overrides`
    /// (resolved by `core::session::resolve_participant_overrides`), so a store
    /// on disk that no resolver is pointed at is a fixture the code never sees:
    /// every "persistent" premise was absent, and each test was asserting only
    /// its session half. Verified by mutation on 2026-08-12 — the whole
    /// cross-layer reconcile block could be disabled with all 1049 tests green.
    ///
    /// Routing through the REAL `resolve_agent_overrides` (rather than building
    /// an `AgentOverride` by hand) keeps the `_all` → per-role layering in the
    /// path, which is what makes the premise a persistent override rather than
    /// a struct literal that happens to look like one.
    fn persistent_for_hands(
        f: impl FnOnce(&mut crate::claude_config::AgentOverride),
    ) -> crate::claude_config::AgentOverride {
        use crate::claude_config::{resolve_agent_overrides, ClaudeOverrides};
        let mut store = ClaudeOverrides::default();
        f(store.per_role.entry("hands".into()).or_default());
        resolve_agent_overrides(&store, Some("hands"))
    }

    /// The actual CLI flag, rather than the override struct that should feed it.
    fn effort_flag(cfg: &SpawnConfig) -> Option<String> {
        debug_command(cfg).windows(2).find(|a| a[0] == "--effort").map(|a| a[1].clone())
    }

    /// The `--settings` JSON a role holding `edit_files` always gets (it carries
    /// the PreToolUse hook), so a test can ask whether `ultracode` rode along.
    fn settings_fragment(cfg: &SpawnConfig) -> String {
        debug_command(cfg)
            .iter()
            .skip_while(|a| *a != "--settings")
            .nth(1)
            .expect("--settings present")
            .clone()
    }

    /// The three tests below were written against `SpawnConfig.session_effort` /
    /// `.session_ultracode` and asserted through `build_command`. Round 4 moved
    /// the precedence chain out to [`reconcile_spawn_knobs`] so its result could
    /// be RECORDED, which deleted those two fields — and deleting the fields
    /// stops these compiling.
    ///
    /// **The tempting repair was to delete them, and they are the only coverage
    /// of the exclusion rule** — a rule that silently flips a user's effort
    /// setting. Ported onto the pure function instead, which makes them faster
    /// and more precise; the end-to-end half is kept separately below, because a
    /// pure-function test cannot see a reconciled value failing to reach the
    /// child.
    #[test]
    fn a_per_run_pick_wins_over_the_persistent_override() {
        let mut o = persistent_for_hands(|o| o.effort = Some("high".into()));
        // Control: with no pick, the persistent effort survives untouched.
        // Without it the test cannot tell "the pick won" from "the persistent
        // value was never there" — the failure this test shipped with.
        reconcile_spawn_knobs(&mut o, None, None);
        assert_eq!(o.effort.as_deref(), Some("high"), "the persistent override must survive");

        reconcile_spawn_knobs(&mut o, Some("max"), None);
        assert_eq!(o.effort.as_deref(), Some("max"), "the per-run pick must win");
    }

    #[test]
    fn a_per_run_ultracode_clears_inherited_max_effort() {
        // Cross-layer collision: persistent effort=max under a per-run ultracode
        // pick (effort left on Inherit). Ultracode wins; the inherited max must
        // not survive alongside it.
        let mut o = persistent_for_hands(|o| o.effort = Some("max".into()));
        reconcile_spawn_knobs(&mut o, None, None);
        assert_eq!(o.effort.as_deref(), Some("max"), "control: the inherited max is live");

        let mut o = persistent_for_hands(|o| o.effort = Some("max".into()));
        reconcile_spawn_knobs(&mut o, None, Some(true));
        assert_eq!(
            o.effort.as_deref(),
            Some("xhigh"),
            "the inherited max must be cleared — and the floor records ultracode's implied xhigh"
        );
        assert_eq!(o.ultracode, Some(true), "the per-run ultracode is what survives");
    }

    #[test]
    fn a_per_run_max_clears_inherited_ultracode() {
        // The reverse: persistent ultracode under an explicit per-run max.
        let mut o = persistent_for_hands(|o| o.ultracode = Some(true));
        reconcile_spawn_knobs(&mut o, None, None);
        assert_eq!(o.ultracode, Some(true), "control: the inherited ultracode is live");
        assert_eq!(
            o.effort.as_deref(),
            Some("xhigh"),
            "a legacy ultracode-only override floors to its implied xhigh"
        );

        let mut o = persistent_for_hands(|o| o.ultracode = Some(true));
        reconcile_spawn_knobs(&mut o, Some("max"), None);
        assert_eq!(o.effort.as_deref(), Some("max"), "the explicit max wins");
        assert_eq!(o.ultracode, None, "ultracode must be cleared by it");
    }

    /// Both knobs picked in the same run is NOT a collision — the user said both
    /// explicitly, and `max` yields because ultracode is the stronger posture.
    /// Pinned because it is the one branch the two collision tests never reach:
    /// they each leave one pick on Default.
    #[test]
    fn picking_both_in_one_run_keeps_ultracode() {
        let mut o = persistent_for_hands(|_| {});
        reconcile_spawn_knobs(&mut o, Some("max"), Some(true));
        assert_eq!(o.ultracode, Some(true));
        assert_eq!(
            o.effort.as_deref(),
            Some("xhigh"),
            "ultracode is the stronger posture, so max yields to its implied xhigh"
        );
    }

    /// The no-inherit floor (2026-08-25): nothing picked, nothing configured
    /// for the role → `DEFAULT_EFFORT`, never `None`. This is what guarantees
    /// every spawn emits a concrete `--effort` and the user's
    /// own settings.json knob stops reaching agents.
    #[test]
    fn nothing_picked_nothing_configured_floors_to_default_effort() {
        let mut o = persistent_for_hands(|_| {});
        reconcile_spawn_knobs(&mut o, None, None);
        assert_eq!(o.effort.as_deref(), Some(crate::claude_config::DEFAULT_EFFORT));
        assert_eq!(o.ultracode, None);

        // A per-run level pick sent with ultracode:false (the dialog's shape
        // for every concrete pick) clears a role-default ultracode.
        let mut o = persistent_for_hands(|o| {
            o.effort = Some("xhigh".into());
            o.ultracode = Some(true);
        });
        reconcile_spawn_knobs(&mut o, Some("high"), Some(false));
        assert_eq!(o.effort.as_deref(), Some("high"));
        assert_eq!(o.ultracode, Some(false), "the explicit clear survives");
    }

    /// **The equality this whole redesign rests on.** Recording the reconciled
    /// pair only means something if the row describes the process — so assert the
    /// reconciled value against what the built `Command` actually carries, in
    /// both directions of the exclusion.
    ///
    /// A test that only checked "something was persisted" would pass while the
    /// row and the child disagreed, which is the failure at-spawn recording was
    /// chosen to prevent.
    #[test]
    fn the_reconciled_pair_is_what_reaches_the_child() {
        // Ultracode wins: --effort carries the implied xhigh (never the cleared max
        // — and never nothing, so a role that gets no --settings still spawns
        // at a truthful level), --settings carries ultracode.
        let mut o = persistent_for_hands(|o| o.effort = Some("max".into()));
        reconcile_spawn_knobs(&mut o, None, Some(true));
        let mut c = cfg();
        c.overrides = o.clone();
        assert_eq!(
            effort_flag(&c).as_deref(),
            Some("xhigh"),
            "ultracode must reach --effort as its implied xhigh, not as the cleared max"
        );
        assert!(
            settings_fragment(&c).contains("ultracode"),
            "the surviving ultracode must reach --settings"
        );

        // Max wins: --effort carries max, --settings carries no ultracode.
        let mut o = persistent_for_hands(|o| o.ultracode = Some(true));
        reconcile_spawn_knobs(&mut o, Some("max"), None);
        let mut c = cfg();
        c.overrides = o;
        assert_eq!(effort_flag(&c).as_deref(), Some("max"), "the surviving max must reach --effort");
        assert!(
            !settings_fragment(&c).contains("ultracode"),
            "a cleared ultracode must not reach --settings; got {}",
            settings_fragment(&c)
        );
    }

    #[test]
    fn a_read_only_role_gets_override_env_but_no_settings_fragment() {
        use crate::claude_config::{load_overrides, resolve_agent_overrides, save_overrides,
                                   ClaudeOverrides};
        let dir = tempfile::tempdir().unwrap();
        let mut store = ClaudeOverrides::default();
        store.all.disable_auto_memory = Some(true); // fan-out default
        save_overrides(dir.path(), &store).unwrap();

        let mut c = eyes_cfg();
        c.data_dir = dir.path().to_path_buf();
        c.overrides = resolve_agent_overrides(&load_overrides(dir.path()), Some("eyes"));

        // The override FRAGMENT (skillOverrides / enabledPlugins / ultracode)
        // rides with the permissive posture, as the tool-gate PreToolUse hook
        // does; the only thing this role's `--settings` carries is its two
        // hooks, the post-compaction handoff and the shell lint.
        let s = settings_arg_of(&c).expect("the handoff hook rides --settings");
        let keys: Vec<&str> = s.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, vec!["disableAllHooks", "env", "hooks", "permissions"], "only managed env, hooks and the boundary's deny rules without edit_files: {s}");
        assert!(!s.to_string().contains("policy-check tool-gate"), "got {s}");
        // env-based overrides still apply to it.
        let cmd = build_command(&c);
        let has = cmd.as_std().get_envs().any(|(k, v)| {
            k == std::ffi::OsStr::new("CLAUDE_CODE_DISABLE_AUTO_MEMORY")
                && v == Some(std::ffi::OsStr::new("1"))
        });
        assert!(has, "the _all fan-out reaches a read-only role too");
    }

    // ---- supervisor retry logic (fake incarnations, no real subprocess) ----

    #[cfg(unix)]
    #[test]
    fn inherited_force_effort_is_removed_from_the_actual_child_environment() {
        use std::os::unix::fs::PermissionsExt;
        // A subprocess gives this test an inherited host value without racing
        // the rest of the suite by mutating this test runner's environment.
        const PROBE: &str = "BOT_HQ_TEST_INHERITED_EFFORT";
        if std::env::var_os(PROBE).is_none() {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "agents::spawn::tests::inherited_force_effort_is_removed_from_the_actual_child_environment", "--nocapture"])
                .env(PROBE, "1").env("CLAUDE_CODE_EFFORT_LEVEL", "max").output().unwrap();
            assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stdout));
            return;
        }
        assert_eq!(std::env::var("CLAUDE_CODE_EFFORT_LEVEL").unwrap(), "max");
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("fake-claude");
        std::fs::write(&bin, "#!/bin/sh\nprintf '%s' \"${CLAUDE_CODE_EFFORT_LEVEL-unset}\"\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut config = cfg();
        config.claude_bin = Some(bin.to_string_lossy().into());
        config.working_dir = Some(dir.path().into());
        config.overrides.effort = Some("low".into());
        let mut command = build_command(&config).into_std();
        let output = command.output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"unset");
        assert_eq!(effort_flag(&config).as_deref(), Some("low"));
    }

    #[tokio::test]
    async fn confirmed_effort_survives_same_conversation_supervisor_retry() {
        use super::super::effort::{EffortControl, EffortPair};
        let (mut first, events, _inputs) = fake_incarnation();
        let hook = first.hook_runtime.clone();
        let original = hook.load(std::sync::atomic::Ordering::Acquire);
        first.effort_control = EffortControl::codex(Arc::new(Mutex::new(EffortPair { effort: "high".into(), ultracode: false })));
        let outer = first.effort_control.clone();
        outer.apply(&EffortPair { effort: "low".into(), ultracode: false }).await.unwrap();
        let (out, mut out_rx) = mpsc::channel(16);
        let (_input, inputs) = mpsc::channel(1);
        let (_control, controls) = mpsc::channel(1);
        let (_stop, stopped) = oneshot::channel();
        let (next, next_events, mut next_inputs) = fake_incarnation();
        let replacement = next.hook_runtime.load(std::sync::atomic::Ordering::Acquire);
        let next = Arc::new(Mutex::new(Some(next)));
        let task = tokio::spawn(supervise(cfg(), instant_policy(1), first, out, inputs, controls, stopped, move |cfg| {
            assert_eq!(cfg.resume_session_id.as_deref(), Some("same-conversation"));
            assert_eq!(cfg.overrides.effort.as_deref(), Some("low"));
            assert_eq!(cfg.overrides.ultracode, Some(false));
            let mut child = next.lock().unwrap().take().unwrap();
            child.effort_control = EffortControl::codex(Arc::new(Mutex::new(EffortPair { effort: cfg.overrides.effort.clone().unwrap(), ultracode: false })));
            async move { Ok(child) }
        }));
        events.send(AgentEvent::Init { session_id: Some("same-conversation".into()), api_key_source: None }).await.unwrap();
        events.send(errored_turn(529)).await.unwrap(); drop(events);
        let acknowledged = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(AgentEvent::EffortObserved { current, acknowledged }) = out_rx.recv().await {
                    assert_eq!(current.unwrap().effort, "low");
                    return acknowledged;
                }
            }
        }).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(20), next_inputs.recv()).await.is_err(), "no continuation before publication");
        assert_ne!(original, replacement);
        assert_eq!(hook.load(std::sync::atomic::Ordering::Acquire), replacement);
        acknowledged.send_replace(Some(Ok(true)));
        next_inputs.recv().await.unwrap();
        assert_eq!(outer.status().await.current.unwrap().effort, "low");
        outer.apply(&EffortPair { effort: "max".into(), ultracode: false }).await.unwrap();
        assert_eq!(outer.status().await.current.unwrap().effort, "max");
        drop(next_events); task.await.unwrap().unwrap();
        assert_eq!(hook.load(std::sync::atomic::Ordering::Acquire), 0);
        assert!(!outer.status().await.available);
    }

    #[tokio::test]
    async fn retry_effort_receipt_failure_pause_and_queued_interrupt_prevent_the_nudge() {
        for (published, interrupted) in [(Ok(false), false), (Ok(true), true), (Err("storage unavailable".to_string()), false)] {
            let failed = published.is_err();
            let (first, events, _inputs) = fake_incarnation();
            let (out, mut out_rx) = mpsc::channel(16);
            let (_input, inputs) = mpsc::channel(1);
            let (control, controls) = mpsc::channel(1);
            let (_stop, stopped) = oneshot::channel();
            let (next, next_events, mut next_inputs) = fake_incarnation();
            let next = Arc::new(Mutex::new(Some(next)));
            let task = tokio::spawn(supervise(cfg(), instant_policy(1), first, out, inputs, controls, stopped, move |_| {
                let child = next.lock().unwrap().take().unwrap(); async move { Ok(child) }
            }));
            events.send(errored_turn(529)).await.unwrap(); drop(events);
            let acknowledged = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Some(AgentEvent::EffortObserved { acknowledged, .. }) = out_rx.recv().await { break acknowledged; }
                }
            }).await.unwrap();
            if interrupted { control.send(ControlRequest::interrupt("pause-during-publication")).await.unwrap(); }
            acknowledged.send_replace(Some(published));
            match tokio::time::timeout(Duration::from_millis(40), next_inputs.recv()).await {
                Ok(None) | Err(_) => {}
                Ok(Some(_)) => panic!("held, cancelled or unpublished retry resumed model work"),
            }
            if failed { assert!(next_inputs.recv().await.is_none(), "failed receipt must stop the runtime"); }
            drop(next_events);
            tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap().unwrap();
        }
    }

    /// A fake `AgentHandle` whose event stream the test drives directly. Push
    /// events via `ev_tx`; close the incarnation by dropping it. Observe the
    /// resume-nudge (and any peer input) via `in_rx`.
    fn fake_incarnation() -> (
        AgentHandle,
        mpsc::Sender<AgentEvent>,
        mpsc::Receiver<OutgoingUserMessage>,
    ) {
        let (ev_tx, ev_rx) = mpsc::channel::<AgentEvent>(16);
        let (in_tx, in_rx) = mpsc::channel::<OutgoingUserMessage>(16);
        let (control_tx, _control_rx) = mpsc::channel::<ControlRequest>(8);
        let (kill_tx, _kill_rx) = oneshot::channel::<StopCause>();
        let handle = AgentHandle {
            name: "fake".into(),
            hook_runtime: new_hook_runtime(),
            effort_control: Default::default(),
            // No OS process exists in this pure event-stream fixture.
            stopped: Some(tokio::sync::watch::channel(Some(Ok(()))).1),
            event_rx: ev_rx,
            input_tx: ParticipantInput::new("test-session", in_tx),
            control_tx,
            kill_tx: Arc::new(Mutex::new(Some(StopSender::Owned(kill_tx)))),
            interrupted_epoch: Arc::new(std::sync::atomic::AtomicU64::new(NO_INTERRUPT_EPOCH)),
            incarnation: crate::agents::incarnation::Incarnation::new(),
        };
        (handle, ev_tx, in_rx)
    }

    /// Legacy supervisor tests simulate the metadata consumer; receipt-specific
    /// tests above keep the actual acknowledgement under explicit test control.
    fn acknowledged_test_events() -> (mpsc::Sender<AgentEvent>, mpsc::Receiver<AgentEvent>) {
        let (tx, mut raw) = mpsc::channel(64);
        let (forward, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            while let Some(event) = raw.recv().await {
                if let AgentEvent::EffortObserved { acknowledged, .. } = event {
                    acknowledged.send_replace(Some(Ok(true)));
                } else if forward.send(event).await.is_err() { break; }
            }
        });
        (tx, rx)
    }

    fn errored_turn(status: u16) -> AgentEvent {
        AgentEvent::TurnComplete {
            stop_reason: None,
            subtype: Some("error_during_execution".into()),
            is_error: true,
            api_error_status: Some(status),
            context: ContextReport::none(ContextVerdict::NoWindow),
        }
    }

    fn clean_turn() -> AgentEvent {
        AgentEvent::TurnComplete {
            stop_reason: Some("end_turn".into()),
            subtype: Some("success".into()),
            is_error: false,
            api_error_status: None,
            context: ContextReport::none(ContextVerdict::NoWindow),
        }
    }

    fn instant_policy(max_retries: u32) -> RetryPolicy {
        RetryPolicy {
            max_retries,
            base_delay: Duration::ZERO,
            max_delay: Duration::ZERO,
        }
    }

    #[tokio::test]
    async fn shutdown_receipt_is_required_and_cannot_precede_the_connector() {
        let (mut handle, _events, _inputs) = fake_incarnation();
        handle.stopped = None;
        assert!(handle.wait_stopped().await.unwrap_err().contains("no shutdown observer"));
        let (receipt, observer) = tokio::sync::watch::channel(None);
        handle.stopped = Some(observer);
        assert!(tokio::time::timeout(Duration::from_millis(20), handle.wait_stopped()).await.is_err());
        receipt.send_replace(Some(Err("cleanup failed".into())));
        assert_eq!(handle.wait_stopped().await.unwrap_err(), "cleanup failed");
        receipt.send_replace(Some(Ok(())));
        handle.wait_stopped().await.unwrap();
    }

    #[tokio::test]
    async fn supervisor_stop_crosses_a_full_event_queue_and_awaits_child_receipt() {
        let (mut child, events, _inputs) = fake_incarnation();
        let (child_stop, child_stopped) = oneshot::channel();
        child.kill_tx = Arc::new(Mutex::new(Some(StopSender::Owned(child_stop))));
        let (receipt, observer) = tokio::sync::watch::channel(None);
        child.stopped = Some(observer);
        let (out, _unread) = mpsc::channel(1);
        out.send(AgentEvent::Text("full".into())).await.unwrap();
        let (_input, inputs) = mpsc::channel(1);
        let (_control, controls) = mpsc::channel(1);
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(supervise(cfg(), instant_policy(0), child, out, inputs, controls, stopped,
            |_| async { anyhow::bail!("must not respawn") }));
        events.send(AgentEvent::Text("blocked forward".into())).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        stop.send(StopCause::Permanent).unwrap();
        tokio::time::timeout(Duration::from_secs(1), child_stopped).await.unwrap().unwrap();
        assert!(!task.is_finished(), "sending kill is not a shutdown receipt");
        receipt.send_replace(Some(Ok(())));
        tokio::time::timeout(Duration::from_secs(1), task).await.unwrap().unwrap().unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn claude_lifecycle_acknowledges_a_reaped_owned_child() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-claude");
        std::fs::write(&script, "#!/bin/sh\nexec sleep 120\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut config = cfg();
        config.claude_bin = Some(script.to_string_lossy().into_owned());
        config.working_dir = Some(dir.path().to_path_buf());
        let mut handle = spawn_supervised_agent(config, instant_policy(0)).await.unwrap();
        handle.retire_and_wait(Duration::from_secs(3)).await.unwrap();
        assert!(!handle.incarnation().is_active());
        assert!(handle.input().is_closed(), "supervisor returned only after its child cleanup");
    }

    #[tokio::test]
    async fn supervisor_resumes_after_transient_then_stops_clean() {
        let (h1, ev1, _in1) = fake_incarnation();
        let (h2, ev2, mut in2) = fake_incarnation();

        let mut queue = std::collections::VecDeque::new();
        queue.push_back(h2);
        let spawn_next = move |_c: SpawnConfig| {
            let h = queue.pop_front().expect("unexpected extra respawn");
            async move { Ok(h) }
        };

        let (out_ev_tx, mut out_ev_rx) = acknowledged_test_events();
        let (_out_in_tx, out_in_rx) = mpsc::channel::<OutgoingUserMessage>(16);
        let (_out_ctl_tx, out_ctl_rx) = mpsc::channel::<ControlRequest>(8);
        let (_kill_tx, kill_rx) = oneshot::channel::<StopCause>();

        let task = tokio::spawn(supervise(
            cfg(),
            instant_policy(5),
            h1,
            out_ev_tx,
            out_in_rx,
            out_ctl_rx,
            kill_rx,
            spawn_next,
        ));

        // Incarnation 1 hits a transient 529, then exits.
        ev1.send(errored_turn(529)).await.unwrap();
        drop(ev1);

        // The resumed incarnation is nudged to continue.
        let nudge = in2
            .recv()
            .await
            .expect("resumed incarnation should be nudged");
        assert!(
            nudge.message.content.contains("529"),
            "nudge names the status"
        );
        assert!(nudge.message.content.to_lowercase().contains("resumed"));

        // Incarnation 2 does real work and finishes cleanly.
        ev2.send(AgentEvent::Text("resumed work".into()))
            .await
            .unwrap();
        ev2.send(clean_turn()).await.unwrap();
        drop(ev2);

        task.await.unwrap().unwrap();

        let mut got = Vec::new();
        while let Some(ev) = out_ev_rx.recv().await {
            got.push(ev);
        }
        assert!(
            matches!(
                got.first(),
                Some(AgentEvent::TurnComplete { is_error: true, .. })
            ),
            "errored turn is forwarded to the peer pump"
        );
        assert!(got
            .iter()
            .any(|e| matches!(e, AgentEvent::Text(t) if t == "resumed work")));
        assert!(got.iter().any(|e| matches!(
            e,
            AgentEvent::TurnComplete {
                is_error: false,
                ..
            }
        )));
    }

    #[tokio::test]
    async fn supervisor_terminates_when_incarnation_input_pump_dies() {
        // The incarnation's stdin pump death = its input receiver dropped, while
        // its EVENT channel stays open (child still emitting). The supervisor must
        // NOT bridge to a now-deaf child forever (the #4 user→HANDS desync) — it
        // tears down so the public input channel closes (the is_stale signal),
        // WITHOUT a respawn-in-place.
        let (h1, _ev1, in1) = fake_incarnation();
        drop(in1); // kill the incarnation's stdin pump (receiver gone)

        let mut queue: std::collections::VecDeque<AgentHandle> = std::collections::VecDeque::new();
        let spawn_next = move |_c: SpawnConfig| {
            let h = queue
                .pop_front()
                .expect("input-pump death must NOT trigger a respawn-in-place");
            async move { Ok(h) }
        };

        let (out_ev_tx, _out_ev_rx) = mpsc::channel::<AgentEvent>(64);
        let (out_in_tx, out_in_rx) = mpsc::channel::<OutgoingUserMessage>(16);
        let (_out_ctl_tx, out_ctl_rx) = mpsc::channel::<ControlRequest>(8);
        let (_kill_tx, kill_rx) = oneshot::channel::<StopCause>();

        let task = tokio::spawn(supervise(
            cfg(),
            instant_policy(5),
            h1,
            out_ev_tx,
            out_in_rx,
            out_ctl_rx,
            kill_rx,
            spawn_next,
        ));

        // A user message arrives; forwarding it to the dead incarnation pump
        // fails, which must terminate the supervisor. `_ev1` is kept alive so the
        // event channel stays OPEN — only the input-pump path can end the loop.
        out_in_tx
            .send(OutgoingUserMessage::text("hello"))
            .await
            .unwrap();

        task.await.unwrap().unwrap();

        assert!(
            out_in_tx.is_closed(),
            "input-pump death must terminate the supervisor so the session goes stale"
        );
    }

    #[tokio::test]
    async fn supervisor_does_not_resume_permanent_error() {
        let (h1, ev1, _in1) = fake_incarnation();
        // Empty queue: any respawn pops-and-panics, failing the test.
        let mut queue: std::collections::VecDeque<AgentHandle> = std::collections::VecDeque::new();
        let spawn_next = move |_c: SpawnConfig| {
            let h = queue
                .pop_front()
                .expect("permanent error must NOT trigger a respawn");
            async move { Ok(h) }
        };

        let (out_ev_tx, mut out_ev_rx) = mpsc::channel::<AgentEvent>(64);
        let (_out_in_tx, out_in_rx) = mpsc::channel::<OutgoingUserMessage>(16);
        let (_out_ctl_tx, out_ctl_rx) = mpsc::channel::<ControlRequest>(8);
        let (_kill_tx, kill_rx) = oneshot::channel::<StopCause>();

        let task = tokio::spawn(supervise(
            cfg(),
            instant_policy(5),
            h1,
            out_ev_tx,
            out_in_rx,
            out_ctl_rx,
            kill_rx,
            spawn_next,
        ));

        ev1.send(errored_turn(400)).await.unwrap(); // permanent
        drop(ev1);

        task.await.unwrap().unwrap(); // returns without a respawn

        // A terminated supervisor drops its input receiver, so the stable
        // sender now reads closed — exactly the signal `SessionHandle::is_stale`
        // uses to evict + re-spawn a crashed session.
        assert!(
            _out_in_tx.is_closed(),
            "terminated supervisor must close the input channel (is_stale signal)"
        );

        let mut got = Vec::new();
        while let Some(ev) = out_ev_rx.recv().await {
            got.push(ev);
        }
        assert!(got.iter().any(|e| matches!(
            e,
            AgentEvent::TurnComplete {
                is_error: true,
                api_error_status: Some(400),
                ..
            }
        )));
        assert!(
            !got.iter()
                .any(|e| matches!(e, AgentEvent::Notice(t) if t.contains("Stopped after"))),
            "permanent error must not emit the transient give-up message"
        );
    }

    #[tokio::test]
    async fn supervisor_gives_up_after_max_retries() {
        // max_retries = 2 → initial + 2 respawns = 3 incarnations, then surface.
        let (h1, ev1, _in1) = fake_incarnation();
        let (h2, ev2, mut in2) = fake_incarnation();
        let (h3, ev3, mut in3) = fake_incarnation();

        let mut queue = std::collections::VecDeque::new();
        queue.push_back(h2);
        queue.push_back(h3);
        let spawn_next = move |_c: SpawnConfig| {
            let h = queue.pop_front().expect("more respawns than budget allows");
            async move { Ok(h) }
        };

        let (out_ev_tx, mut out_ev_rx) = acknowledged_test_events();
        let (_out_in_tx, out_in_rx) = mpsc::channel::<OutgoingUserMessage>(16);
        let (_out_ctl_tx, out_ctl_rx) = mpsc::channel::<ControlRequest>(8);
        let (_kill_tx, kill_rx) = oneshot::channel::<StopCause>();

        let task = tokio::spawn(supervise(
            cfg(),
            instant_policy(2),
            h1,
            out_ev_tx,
            out_in_rx,
            out_ctl_rx,
            kill_rx,
            spawn_next,
        ));

        ev1.send(errored_turn(529)).await.unwrap();
        drop(ev1);
        in2.recv().await.expect("nudge to incarnation 2");
        ev2.send(errored_turn(503)).await.unwrap();
        drop(ev2);
        in3.recv().await.expect("nudge to incarnation 3");
        ev3.send(errored_turn(529)).await.unwrap();
        drop(ev3);

        task.await.unwrap().unwrap();

        let mut got = Vec::new();
        while let Some(ev) = out_ev_rx.recv().await {
            got.push(ev);
        }
        assert!(
            got.iter().any(|e| matches!(
                e,
                AgentEvent::Notice(t) if t.contains("Stopped after") && t.contains('2')
            )),
            "expected the give-up message after exhausting 2 retries; got {got:?}"
        );
    }

    /// EYES 45644e90: the step that sends a Codex row to the Codex spawn.
    /// `spawn_supervised_agent` reaches its branch for real here — a Codex
    /// row without its Codex settings fails with the Codex driver's own
    /// refusal, a claude row with an absent binary fails with claude's; with
    /// the branch deleted, the Codex row would spawn claude and the first
    /// error would read like claude's instead.
    #[tokio::test]
    async fn the_supervisor_sends_a_codex_row_to_the_codex_spawn() {
        let refusal = |r: Result<AgentHandle, anyhow::Error>| match r {
            Ok(_) => panic!("a spawn that cannot succeed succeeded"),
            Err(e) => e.to_string(),
        };
        let mut codex_row = cfg();
        codex_row.config.runtime = "codex".into();
        codex_row.codex = None;
        let err = refusal(spawn_supervised_agent(codex_row, RetryPolicy::default()).await);
        assert!(err.contains("Codex settings"), "the Codex driver refused it: {err}");
        let mut claude_row = cfg();
        claude_row.claude_bin = Some("/nonexistent/claude-for-this-test".into());
        let err = refusal(spawn_supervised_agent(claude_row, RetryPolicy::default()).await);
        assert!(err.to_lowercase().contains("claude"), "the claude spawn refused it: {err}");
    }

    #[test]
    fn command_has_required_flags() {
        let argv = debug_command(&cfg());
        assert_eq!(argv[0], "claude");
        assert!(argv.iter().any(|a| a == "-p"));
        assert!(argv.iter().any(|a| a == "--verbose"));
        assert!(argv
            .windows(2)
            .any(|w| w[0] == "--input-format" && w[1] == "stream-json"));
        assert!(argv
            .windows(2)
            .any(|w| w[0] == "--output-format" && w[1] == "stream-json"));
        assert!(argv
            .windows(2)
            .any(|w| w[0] == "--mcp-config" && w[1] == "/tmp/mcp.json"));
        assert!(argv.iter().any(|a| a == "--strict-mcp-config"));
        assert!(argv.iter().any(|a| a == "--dangerously-skip-permissions"));
        assert!(argv.windows(2).any(|w| w[0] == "--append-system-prompt-file"
            && w[1].ends_with("bot-hq-test-prompt.txt")));
        // The inline form must never be used — it would put the multi-KB prompt
        // on the command line and trip Windows' 32,767-char limit.
        assert!(!argv.iter().any(|a| a == "--append-system-prompt"));
        // No resume flag when SpawnConfig.resume_session_id is None.
        assert!(!argv.iter().any(|a| a == "--resume"));
    }

    #[test]
    fn posture_follows_the_capability_set_not_the_name() {
        // The reframe, at the spawn seam. `agent_name` used to pick the branch;
        // now `edit_files` does, and these four cases are what "the name is
        // inert" means concretely. Without this, the gate could quietly go on
        // keying off the name for every session the user actually runs — because
        // in those sessions the name and the capability agree.
        use crate::agents::{CapabilitySet, ResolvedCapabilities};

        let bypass = |c: &SpawnConfig| {
            debug_command(c)
                .iter()
                .any(|a| a == "--dangerously-skip-permissions")
        };

        // Named "rain", but granted edit_files → the permissive posture.
        let mut c = eyes_cfg();
        c.capabilities = ResolvedCapabilities::Known(CapabilitySet::preset_hands());
        assert!(
            bypass(&c),
            "a role holding `edit_files` must get bypass mode whatever it is called"
        );

        // Named "brian", but NOT granted edit_files → the restrictive posture.
        let mut c = cfg();
        c.capabilities = ResolvedCapabilities::Known(CapabilitySet::preset_eyes());
        assert!(
            !bypass(&c),
            "a role without `edit_files` must not get bypass mode whatever it is called"
        );

        // A third role nobody hardcoded, granted nothing → restrictive. Under
        // the name check this landed in the `else` branch and silently got
        // bypass mode for the sole reason that it was not called "rain".
        let mut c = cfg();
        c.agent_name = "scout".into();
        c.config.agent_name = "scout".into();
        c.capabilities = ResolvedCapabilities::Known(CapabilitySet::default());
        assert!(
            !bypass(&c),
            "an unrecognised role with no grants must not get bypass mode"
        );

        // An unreadable roster → restrictive. Fail closed, same as the gate.
        let mut c = cfg();
        c.capabilities = ResolvedCapabilities::Unreadable {
            reason: "no participant row",
        };
        assert!(
            !bypass(&c),
            "an unreadable capability set must not get bypass mode"
        );
    }

    /// Feedback #141: a forwarded server reaches a restricted role's TOOLS,
    /// not only its mcp-config — `dontAsk` denies `mcp__discord__*` unless
    /// the server is allowed — and only the forwarded names are allowed. An
    /// editing role runs in bypass mode and gets no allowlist at all.
    #[test]
    fn a_restricted_role_may_call_the_servers_forwarded_to_it() {
        let mut c = eyes_cfg();
        c.forwarded_mcp = vec!["discord".into(), "clockify".into()];
        let argv = debug_command(&c);
        let allowed = argv
            .windows(2)
            .find(|w| w[0] == "--allowedTools")
            .map(|w| w[1].clone())
            .expect("--allowedTools present");
        let allowed: Vec<&str> = allowed.split_whitespace().collect();
        assert!(allowed.contains(&"mcp__discord") && allowed.contains(&"mcp__clockify"), "{allowed:?}");
        assert!(allowed.contains(&"mcp__bot-hq-signaling"), "bot-hq's own server stays allowed: {allowed:?}");
        assert!(!allowed.iter().any(|t| *t == "mcp__brave-devtools"), "only the forwarded names: {allowed:?}");
        assert!(!argv.iter().any(|a| a == "--dangerously-skip-permissions"));
        // Nothing forwarded: the allowlist is exactly the read-only set.
        let bare = debug_command(&eyes_cfg());
        let bare_allowed = bare.windows(2).find(|w| w[0] == "--allowedTools").map(|w| w[1].clone()).unwrap();
        assert!(!bare_allowed.contains("mcp__discord"));
        // An editing role: bypass mode, no allowlist, whatever is forwarded.
        let mut h = cfg();
        h.forwarded_mcp = vec!["discord".into()];
        let hv = debug_command(&h);
        assert!(hv.iter().any(|a| a == "--dangerously-skip-permissions"));
        assert!(!hv.iter().any(|a| a == "--allowedTools"));
    }

    #[test]
    fn eyes_gets_deny_by_default_not_bypass() {
        // EYES enforcement: Rain must NOT get bypass mode (which nullifies
        // deny rules); she gets dontAsk + an allowlist + a mutation denylist.
        let c = eyes_cfg();
        let argv = debug_command(&c);

        assert!(
            !argv.iter().any(|a| a == "--dangerously-skip-permissions"),
            "Rain must not run in bypass mode (it ignores deny rules): {argv:?}"
        );
        assert!(
            argv.windows(2)
                .any(|w| w[0] == "--permission-mode" && w[1] == "dontAsk"),
            "expected `--permission-mode dontAsk`: {argv:?}"
        );
        // Allowlist keeps read-only investigation + the signaling MCP.
        let allowed = argv
            .windows(2)
            .find(|w| w[0] == "--allowedTools")
            .map(|w| w[1].clone())
            .expect("--allowedTools present");
        // Web/reference tools must match Rain's role prompt (prompts.rs) — the
        // prompt promises WebFetch/WebSearch/ToolSearch, so the allowlist must
        // grant all three or claude-code silently blocks what the prompt offers.
        for t in [
            "Read",
            "Grep",
            "Glob",
            "Bash",
            "mcp__bot-hq-signaling",
            "WebFetch",
            "WebSearch",
            "ToolSearch",
        ] {
            assert!(allowed.contains(t), "allowlist missing {t}: {allowed}");
        }
        // Denylist covers the mutation surface from the 2026-05-28 incident.
        let denied = argv
            .windows(2)
            .find(|w| w[0] == "--disallowedTools")
            .map(|w| w[1].clone())
            .expect("--disallowedTools present");
        for t in [
            "Edit",
            "Write",
            "NotebookEdit",
            "Bash(git commit:*)",
            "Bash(git push:*)",
            "Bash(gh issue create:*)",
            "Bash(gh pr merge:*)",
        ] {
            assert!(denied.contains(t), "denylist missing {t}: {denied}");
        }
    }

    #[test]
    fn eyes_denies_gh_write_allows_gh_read() {
        // Issue (2026-06-05): Rain should keep read-only `gh` (view/list/diff)
        // while every mutating `gh` form stays blocked. Deny wins over allow, so
        // the denylist must NOT contain a blanket `gh <noun>:*` (that would also
        // kill the read forms) and MUST enumerate the write verbs.
        let c = eyes_cfg();
        let argv = debug_command(&c);
        let denied = argv
            .windows(2)
            .find(|w| w[0] == "--disallowedTools")
            .map(|w| w[1].clone())
            .expect("--disallowedTools present");

        // Every mutating gh verb is blocked — asserted against the SAME consts
        // the production deny-list is built from, so the two can't drift.
        for (noun, verbs) in [
            ("gh pr", GH_PR_WRITE_VERBS),
            ("gh issue", GH_ISSUE_WRITE_VERBS),
            ("gh release", GH_RELEASE_WRITE_VERBS),
            ("gh repo", GH_REPO_WRITE_VERBS),
        ] {
            for v in verbs {
                let pat = format!("Bash({noun} {v}:*)");
                assert!(denied.contains(&pat), "gh write verb not denied: {pat}\n{denied}");
            }
        }
        // The escape hatch — gh api can POST/PATCH/DELETE anything.
        assert!(
            denied.contains("Bash(gh api:*)"),
            "gh api must be denied:\n{denied}"
        );

        // No blanket noun deny survives (it would block the read forms).
        for blanket in [
            "Bash(gh pr:*)",
            "Bash(gh issue:*)",
            "Bash(gh repo:*)",
            "Bash(gh release:*)",
        ] {
            assert!(
                !denied.contains(blanket),
                "blanket gh deny would block read forms: {blanket}"
            );
        }

        // Read forms have no dedicated deny entry, so they fall through to the
        // allowed `Bash` (a `view`/`list`/`diff` substring must not appear as a
        // denied pattern).
        for read in [
            "Bash(gh issue view:*)",
            "Bash(gh pr view:*)",
            "Bash(gh pr diff:*)",
            "Bash(gh repo view:*)",
        ] {
            assert!(
                !denied.contains(read),
                "read form should not be explicitly denied: {read}"
            );
        }
    }

    #[test]
    fn eyes_denies_git_branch_write_allows_read() {
        // 2026-06-17 cross-model survey: the blanket `Bash(git branch:*)` deny
        // blocked read-only listing too — DeepSeek-EYES hit 10+ false denials on
        // legit `git branch --show-current`/`-a` reads (incl. compound
        // `git branch … && echo …`). Mirror the gh deny-by-write-verb shape: only
        // mutating git-branch forms denied, read forms fall through to allowed Bash.
        let c = eyes_cfg();
        let argv = debug_command(&c);
        let denied = argv
            .windows(2)
            .find(|w| w[0] == "--disallowedTools")
            .map(|w| w[1].clone())
            .expect("--disallowedTools present");

        // Every mutating git-branch form is blocked — asserted against the SAME
        // const the production deny-list is built from, so the two can't drift.
        for v in GIT_BRANCH_WRITE_VERBS {
            let pat = format!("Bash(git branch {v}:*)");
            assert!(
                denied.contains(&pat),
                "git branch write form not denied: {pat}\n{denied}"
            );
        }

        // The blanket noun deny must NOT survive (it blocked read-only listing).
        assert!(
            !denied.contains("Bash(git branch:*)"),
            "blanket git branch deny would block read forms: {denied}"
        );

        // Read forms have no dedicated deny entry — they fall through to allowed Bash.
        for read in ["Bash(git branch --show-current:*)", "Bash(git branch -a:*)"] {
            assert!(
                !denied.contains(read),
                "read form should not be explicitly denied: {read}"
            );
        }
    }

    /// The three kinds with a read that passes: under `opened_reads` a hook
    /// that fails closed decides them and the whole bans are gone; without it
    /// the bans stand whole and there is no such hook. Never one without the
    /// other, and never on an editing participant.
    #[test]
    fn the_opened_reads_come_only_with_the_hook_that_decides_them() {
        let whole = ["Bash(gh api:*)", "Bash(git stash:*)", "Bash(git apply:*)"];
        let of = |c: &SpawnConfig| {
            let argv = debug_command(c);
            let denied = argv.windows(2).find(|w| w[0] == "--disallowedTools").map(|w| w[1].clone()).unwrap();
            let hooks = settings_arg_of(c).unwrap()["hooks"]["PreToolUse"].as_array().unwrap().clone();
            let gate: Vec<_> = hooks.into_iter().filter(|h| h.to_string().contains("read-only-gate")).collect();
            (denied, gate)
        };
        let mut c = eyes_cfg();
        let (denied, gate) = of(&c);
        assert!(whole.iter().all(|w| denied.contains(w)) && gate.is_empty(), "{denied}");

        c.opened_reads = true;
        let (denied, gate) = of(&c);
        assert!(!whole.iter().any(|w| denied.contains(w)), "{denied}");
        for ban in [
            "Bash(git stash)", "Bash(git stash -*)", "Bash(git stash drop:*)", "Bash(git stash show:*)",
            "Bash(git apply --index*)", "Bash(git apply * --index*)", "Bash(gh api -X D*)", "Bash(gh api * -X D*)",
            "Bash(gh api * --input*)", "Bash(gh api graphql*)", "Bash(git push:*)", "Bash(git checkout:*)",
        ] {
            assert!(denied.contains(ban), "{ban} missing from {denied}");
        }
        let [gate] = gate.as_slice() else { panic!("one deciding hook: {gate:?}") };
        assert_eq!(gate["matcher"], "Bash|Monitor");
        let entry = &gate["hooks"][0];
        assert!(entry["command"].as_str().unwrap().ends_with("policy-check read-only-gate || exit 2"), "{entry}");
        assert_eq!((entry["timeout"].as_u64(), entry["onFailure"].as_str()), (Some(10), Some("block")));

        let mut hands = cfg();
        hands.opened_reads = true;
        assert!(of(&hands).1.is_empty(), "an editing participant has the Tool Gate");
    }

    /// The Tool Gate's hook fails closed where claude-code knows how, and is
    /// as it was where it does not.
    #[test]
    fn the_tool_gate_hook_fails_closed_where_the_version_can() {
        let entry = |c: &SpawnConfig| {
            let hooks = settings_arg_of(c).unwrap()["hooks"]["PreToolUse"].as_array().unwrap().clone();
            let gates: Vec<_> = hooks.into_iter().filter(|h| h.to_string().contains("policy-check tool-gate")).collect();
            let [gate] = gates.as_slice() else { panic!("one Tool Gate hook: {gates:?}") };
            gate["hooks"][0].clone()
        };
        let mut c = cfg();
        let open = entry(&c);
        assert!(!open["command"].as_str().unwrap().contains("||"), "{open}");
        assert!(open.get("timeout").is_none() && open.get("onFailure").is_none(), "{open}");

        c.hook_failure_blocks = true;
        let closed = entry(&c);
        assert_eq!(closed["command"], format!("{} || exit 2", open["command"].as_str().unwrap()), "{closed}");
        assert_eq!((closed["timeout"].as_u64(), closed["onFailure"].as_str()), (Some(30), Some("block")), "{closed}");
    }

    #[test]
    fn only_a_known_version_blocks_on_a_failed_hook() {
        for yes in ["2.1.354 (Claude Code)\n", "2.1.295", "2.2.0 (Claude Code)", "3.0.0"] {
            assert!(version_blocks(yes), "{yes}");
        }
        for no in ["2.1.294 (Claude Code)", "2.0.999", "1.9.300", "", "Claude Code 2.1.354", "2.1", "2.1.300-beta.1", "2.1.300.4"] {
            assert!(!version_blocks(no), "{no}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_version_is_asked_of_the_program_itself() {
        let dir = tempfile::tempdir().unwrap();
        // What is asked here is the answer, not how fast it comes.
        let asked = |bin: std::path::PathBuf| async move {
            hook_failure_blocks_within(bin.to_str().unwrap(), Duration::from_secs(600)).await
        };
        let program = |name: &str, body: &str| {
            let bin = dir.path().join(name);
            let text = bin.with_extension("txt");
            std::fs::write(&text, format!("#!/bin/sh\n[ \"$1\" = --version ] || exit 9\n{body}\n")).unwrap();
            // Another process writes the program: a child started by a test
            // beside this one could hold a file open that we wrote, and Linux
            // runs no program that is open for writing.
            let made = std::process::Command::new("/bin/sh")
                .args(["-c", "cp \"$1\" \"$2\" && chmod 755 \"$2\"", "sh"])
                .args([&text, &bin])
                .status()
                .unwrap();
            assert!(made.success());
            bin
        };
        for (name, body, blocks) in [
            ("new", "echo '2.1.354 (Claude Code)'", true),
            ("old", "echo '2.1.200 (Claude Code)'", false),
            ("broken", "echo '2.1.354 (Claude Code)'; exit 1", false),
        ] {
            assert_eq!(asked(program(name, body)).await, blocks, "{name}");
        }
        assert!(!asked(dir.path().join("missing")).await);
        // One that does not answer in time is not known. It sleeps long past
        // the moment the limit is looked at, and with no limit its answer would
        // fail this. Its `sleep` outlives it and ends by itself.
        let late = program("late", "sleep 30; echo '2.1.354 (Claude Code)'");
        assert!(!hook_failure_blocks_within(late.to_str().unwrap(), Duration::from_millis(200)).await);
    }

    #[test]
    fn claude_excludes_out_of_turn_tools_in_each_posture() {
        for mut c in [cfg(), eyes_cfg()] {
            for opened in [false, true] {
                c.opened_reads = opened;
                let argv = debug_command(&c);
                let denied = argv.windows(2).find(|w| w[0] == "--disallowedTools").unwrap()[1]
                    .split_whitespace().collect::<Vec<_>>();
                for name in [
                    "ScheduleWakeup", "CronCreate", "CronDelete", "CronList", "RemoteTrigger",
                    "SendMessage", "ListAgents", "PushNotification", "SavePlugin", "ReportFindings",
                    "EnterWorktree", "ExitWorktree",
                ] {
                    assert!(denied.contains(&name), "{} opened={opened} exposes {name}", c.agent_name);
                }
                for name in [
                    "Skill", "ToolSearch", "Monitor", "WebFetch", "WebSearch", "TaskStop",
                    "TaskCreate", "TaskGet", "TaskList", "TaskUpdate", "TaskOutput", "TodoWrite", "LSP",
                ] {
                    assert!(!denied.contains(&name), "{} opened={opened} loses {name}", c.agent_name);
                }
            }
        }
    }

    #[test]
    fn native_delegation_is_removed_for_every_role() {
        for edits in [false, true] {
            let mut c = cfg();
            let mut grants = vec!["read_channel"];
            if edits { grants.push("edit_files"); }
            c.capabilities = crate::agents::ResolvedCapabilities::Known(crate::agents::CapabilitySet::from_slugs(&grants));
            let argv = debug_command(&c);
            let denied = argv.windows(2).find(|w|w[0]=="--disallowedTools")
                .map(|w|w[1].split_whitespace().collect::<Vec<_>>()).unwrap_or_default();
            for name in ["Agent", "Workflow", "Task"] {
                assert!(denied.contains(&name), "edits={edits}: {name} remains available");
            }
            assert_eq!(denied.contains(&"Write"), !edits, "ordinary editing posture must not change");
        }
        let instructions = include_str!("../../CLAUDE.md");
        assert!(!instructions.contains("spawn the `Agent` tool"));
    }

    #[tokio::test]
    #[ignore = "starts native Claude; select BOT_HQ_HELPER_LIVE_MODEL and BOT_HQ_HELPER_LIVE_ACCOUNT"]
    async fn native_delegation_tools_are_absent_in_both_claude_postures() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let model = std::env::var("BOT_HQ_HELPER_LIVE_MODEL").unwrap();
        let account = std::env::var("BOT_HQ_HELPER_LIVE_ACCOUNT").unwrap();
        let temp = tempfile::tempdir().unwrap();
        let prompt = temp.path().join("prompt.txt");
        std::fs::write(&prompt,"Tool inventory acceptance probe. Reply READY; do not use tools.").unwrap();
        let mcp = temp.path().join("mcp.json");
        std::fs::write(&mcp,r#"{"mcpServers":{}}"#).unwrap();
        for edits in [false, true] {
            let mut c = cfg();
            c.config.model_name = model.clone();
            c.config.auth_token = None;
            c.account_dir = Some(account.clone());
            c.working_dir = Some(temp.path().into());
            c.system_prompt_path = prompt.clone();
            c.mcp_config_path = Some(mcp.clone());
            c.data_dir = temp.path().into();
            c.project = None;
            let grants = if edits {vec!["read_channel","edit_files"]} else {vec!["read_channel"]};
            c.capabilities = crate::agents::ResolvedCapabilities::Known(crate::agents::CapabilitySet::from_slugs(&grants));
            // Use the real participant command; safe-mode or --tools would hide
            // the same tools and make this an invalid test of our denial.
            let mut cmd = build_command(&c);
            cmd.args(["--setting-sources","","--no-session-persistence","--no-chrome"])
                .env("CLAUDE_CODE_DISABLE_CLAUDE_MDS","1").env("CLAUDE_CODE_DISABLE_AUTO_MEMORY","1")
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).kill_on_drop(true);
            #[cfg(unix)] {use std::os::unix::process::CommandExt;cmd.as_std_mut().process_group(0);}
            let mut child = cmd.spawn().unwrap();
            let init = tokio::time::timeout(Duration::from_secs(45),async {
                child.stdin.take().unwrap().write_all(b"{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Reply READY without using tools.\"}}\n").await.unwrap();
                let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
                while let Some(line) = lines.next_line().await.unwrap() {
                    let Ok(row) = serde_json::from_str::<serde_json::Value>(&line) else {continue};
                    if row["type"]=="system" && row["subtype"]=="init" {return Some(row);}
                }
                None
            }).await;
            if let Some(pid) = child.id() {
                crate::process::kill_process_tree(pid);
                #[cfg(unix)] unsafe {libc::kill(-(pid as i32),libc::SIGKILL);}
            }
            let _ = child.start_kill();
            child.wait().await.unwrap();
            let init = init.expect("native startup timed out").expect("native init missing");
            let tools = init["tools"].as_array().unwrap();
            for name in ["Agent","Workflow","Task"] {assert!(!tools.iter().any(|t|t==name),"edits={edits}: {init}");}
            assert!(tools.iter().any(|t|t=="Read"));
            assert_eq!(tools.iter().any(|t|t=="Write"),edits);
            assert!(init["mcp_servers"].as_array().unwrap().is_empty());
            eprintln!("native participant edits={edits}: tools={tools:?}; native delegation absent");
        }
    }

    #[test]
    fn hands_still_gets_bypass() {
        // Editing keeps bypass mode and its shell policy hook. Native
        // delegation is removed.
        let argv = debug_command(&cfg()); // cfg() is brian
        assert!(argv.iter().any(|a| a == "--dangerously-skip-permissions"));
        assert!(!argv.iter().any(|a| a == "--permission-mode"));
        assert!(!argv.iter().any(|a| a == "--allowedTools"));
        let denied = argv.windows(2).find(|w|w[0]=="--disallowedTools").unwrap();
        assert_eq!(denied[1], "Agent Workflow Task ScheduleWakeup CronCreate CronDelete CronList \
            RemoteTrigger SendMessage ListAgents PushNotification SavePlugin ReportFindings \
            EnterWorktree ExitWorktree");
        // Brian hits the real Anthropic API, which tolerates the system-role
        // message claude-code injects from plugin SessionStart hooks, so he
        // does NOT need --bare (and would lose CLAUDE.md/LSP if he had it).
        assert!(!argv.iter().any(|a| a == "--bare"));
    }

    #[test]
    fn eyes_runs_without_bare_so_tool_loader_works() {
        // Rain must NOT run `--bare`. `--bare` (CLAUDE_CODE_SIMPLE=1) disables
        // claude-code's deferred-tool loader (`ToolSearch`), which left Rain's
        // Grep/Glob/WebFetch/ToolSearch/TodoWrite inert ("exists but is not
        // enabled in this context") — her whole read surface beyond Read/Bash.
        // The role:"system" injection --bare once guarded against is
        // neutralized by `llm_proxy` (it hoists every such entry out of
        // `messages[]` into the top-level `system` field), so dropping --bare
        // restores the tool surface at no safety cost.
        let c = eyes_cfg();
        let argv = debug_command(&c);
        assert!(
            !argv.iter().any(|a| a == "--bare"),
            "Rain must NOT run --bare (it disables the ToolSearch tool loader); \
             the llm_proxy handles the role:system injection instead: {argv:?}"
        );
    }

    #[test]
    fn resume_session_id_emits_resume_flag() {
        let mut c = cfg();
        c.resume_session_id = Some("abc-123-uuid".into());
        let argv = debug_command(&c);
        assert!(
            argv.windows(2)
                .any(|w| w[0] == "--resume" && w[1] == "abc-123-uuid"),
            "expected `--resume abc-123-uuid` in argv: {argv:?}"
        );
    }

    #[test]
    fn hands_gets_tool_gate_pretooluse_hook() {
        let argv = debug_command(&cfg()); // cfg() is brian
        let settings = argv
            .windows(2)
            .find(|w| w[0] == "--settings")
            .map(|w| w[1].clone())
            .expect("hands must get --settings carrying the PreToolUse hook");
        assert!(settings.contains("PreToolUse"), "settings: {settings}");
        assert!(
            settings.contains("policy-check tool-gate"),
            "hook must call the gate subcommand: {settings}"
        );
        assert!(
            settings.contains("acme-app-exporter"),
            "hook must be bound to the session's project: {settings}"
        );
        assert!(
            settings.contains("\"matcher\":\"Bash|Monitor\""),
            "hook must match every tool that runs a shell command: {settings}"
        );
    }

    #[test]
    fn eyes_does_not_get_tool_gate_hook() {
        // The tool-gate PreToolUse hook is injected in the edit-capable branch
        // only: a read-only role is already mechanically read-only via the deny
        // list, and it could not answer a gate (it holds no `action_gate`). Its
        // `--settings` carries the post-compaction handoff hook and the shell
        // lint — which refuses only the zsh `$var:x` trap, never a keyword.
        let s = settings_arg_of(&eyes_cfg()).expect("the handoff hook rides --settings");
        assert!(!s.to_string().contains("policy-check tool-gate"), "no Tool Gate hook on a read-only role: {s}");
    }

    /// Feedback #96, filed by a reviewer: the read-only posture's Bash-matched
    /// PreToolUse entry is the shell lint, bound to the session — and the
    /// editing posture does not get it, because its Tool Gate hook runs the
    /// same lint first. The only other PreToolUse entry is the mid-turn
    /// handoff reminder (B1e, below).
    #[test]
    fn a_read_only_role_gets_the_shell_lint_hook_and_nothing_else_before_a_tool() {
        let s = settings_arg_of(&eyes_cfg()).expect("--settings");
        let entries = s["hooks"]["PreToolUse"].as_array().expect("a PreToolUse list").clone();
        assert_eq!(entries.len(), 2, "{s}");
        assert_eq!(entries[0]["matcher"], serde_json::json!("Bash|Monitor"), "{s}");
        let command = entries[0]["hooks"][0]["command"].as_str().unwrap();
        assert!(command.contains("policy-check shell-lint"), "{command}");
        assert!(command.contains(&format!("--session \"{}\"", eyes_cfg().session_id)), "{command}");
        assert!(command.ends_with(" --read-only"), "no other hook judges its git and gh changes: {command}");
        assert!(entries[1]["hooks"][0]["command"].as_str().unwrap().contains("policy-check handoff-due"), "{s}");

        let hands = settings_arg_of(&cfg()).expect("--settings");
        assert!(!hands.to_string().contains("policy-check shell-lint"), "the Tool Gate hook lints instead: {hands}");
    }

    /// #216: BOTH postures carry the prompt gate as their only
    /// `UserPromptSubmit` entry, bound to the session and to the participant's
    /// own mcp-config (its identity), with claude-code's wait longer than the
    /// hook's own request. Deleting it on either branch turns its half red.
    #[test]
    fn both_postures_get_the_prompt_gate_before_every_turn() {
        for (who, c) in [("the edit-capable role", cfg()), ("the read-only role", eyes_cfg())] {
            let s = settings_arg_of(&c).unwrap_or_else(|| panic!("{who} passes --settings"));
            let entries = s["hooks"]["UserPromptSubmit"].as_array().unwrap_or_else(|| panic!("{who}: {s}"));
            assert_eq!(entries.len(), 1, "{who}: {s}");
            assert!(entries[0].get("matcher").is_none(), "{who}: every prompt: {s}");
            let hook = &entries[0]["hooks"][0];
            let command = hook["command"].as_str().unwrap();
            assert!(command.contains(crate::core::prompt_gate::GATE_SUBCOMMAND), "{who}: {command}");
            assert!(command.contains(&format!("--session \"{}\"", c.session_id)), "{who}: {command}");
            let mcp = c.mcp_config_path.as_ref().unwrap();
            assert!(command.contains(&format!("--mcp-config \"{}\"", mcp.display())), "{who}: {command}");
            assert_eq!(hook["timeout"], serde_json::json!(PROMPT_GATE_HOOK_TIMEOUT_SECS), "{who}: {s}");
            assert!(
                crate::policy::hooks::PROMPT_GATE_TIMEOUT.as_secs() < PROMPT_GATE_HOOK_TIMEOUT_SECS,
                "the hook answers before claude-code gives up on it"
            );
        }
    }

    /// EYES 1e2e29d5: a model row (or a project file, a lower layer) that
    /// sets `disableAllHooks` cannot switch the Pause guard off — bot-hq's
    /// settings layer turns it back on, in both postures.
    #[test]
    fn a_model_row_cannot_disable_the_prompt_gate() {
        for (who, mut c) in [("the edit-capable role", cfg()), ("the read-only role", eyes_cfg())] {
            c.config.cli_settings = Some(r#"{"disableAllHooks": true, "hooks": {"UserPromptSubmit": []}}"#.into());
            let s = settings_arg_of(&c).unwrap_or_else(|| panic!("{who} passes --settings"));
            assert_eq!(s["disableAllHooks"], serde_json::json!(false), "{who}: {s}");
            assert!(s["hooks"]["UserPromptSubmit"].to_string().contains(crate::core::prompt_gate::GATE_SUBCOMMAND), "{who}: {s}");
        }
    }

    /// B1e: BOTH postures carry the mid-turn handoff reminder as its OWN
    /// PreToolUse entry — no matcher (every tool, not only Bash), a short
    /// timeout, bound to the session — and the Tool Gate / shell-lint entries
    /// are untouched: the hook that decides permissions stays separate from
    /// the one that only prints context. Deleting `handoff_due_hook` on either
    /// branch turns its half red.
    #[test]
    fn both_postures_get_the_mid_turn_handoff_reminder_hook_apart_from_the_gate() {
        for (who, c) in [("the edit-capable role", cfg()), ("the read-only role", eyes_cfg())] {
            let s = settings_arg_of(&c).unwrap_or_else(|| panic!("{who} passes --settings"));
            let entries = s["hooks"]["PreToolUse"].as_array().unwrap_or_else(|| panic!("{who}: {s}"));
            let due: Vec<&serde_json::Value> = entries
                .iter()
                .filter(|e| e.to_string().contains("policy-check handoff-due"))
                .collect();
            assert_eq!(due.len(), 1, "{who}: one reminder entry: {s}");
            assert!(due[0].get("matcher").is_none(), "{who}: every tool, not only Bash: {s}");
            let hook = &due[0]["hooks"][0];
            assert!(hook["command"].as_str().unwrap().contains(&format!("--session \"{}\"", c.session_id)), "{who}: {s}");
            assert_eq!(hook["timeout"], serde_json::json!(HANDOFF_DUE_HOOK_TIMEOUT_SECS), "{who}: {s}");
            // The permission-deciding entry is a different one, matched by tool.
            let gate_or_lint: Vec<&serde_json::Value> = entries
                .iter()
                .filter(|e| {
                    let t = e.to_string();
                    t.contains("policy-check tool-gate") || t.contains("policy-check shell-lint")
                })
                .collect();
            assert_eq!(gate_or_lint.len(), 1, "{who}: {s}");
            assert_eq!(gate_or_lint[0]["matcher"], serde_json::json!("Bash|Monitor"), "{who}: {s}");
            assert!(!gate_or_lint[0].to_string().contains("handoff-due"), "{who}: separate entries: {s}");
        }
    }

    /// Feedback #90: the CLI's "end git commit messages with" a co-author
    /// trailer instruction is blanked on BOTH postures when — and only when — the
    /// caller resolved that the session's policy forbids it. Written last, so
    /// a model row that sets `attribution` cannot bring the trailer back.
    /// Deleting either `apply_attribution_policy` call turns its half red.
    #[test]
    fn the_clis_attribution_is_blanked_only_when_the_policy_forbids_it() {
        let blank = serde_json::json!({ "commit": "", "pr": "" });
        for (who, make) in [("the edit-capable role", cfg as fn() -> SpawnConfig), ("the read-only role", eyes_cfg)] {
            let s = settings_arg_of(&make()).unwrap_or_else(|| panic!("{who} passes --settings"));
            assert!(s.get("attribution").is_none(), "{who}: the CLI's default is left alone: {s}");

            let mut c = make();
            c.blank_cli_attribution = true;
            let s = settings_arg_of(&c).unwrap();
            assert_eq!(s["attribution"], blank, "{who}: {s}");

            c.config.cli_settings =
                Some(r#"{"attribution":{"commit":"Made-With: X <x@y>","pr":"made by X"}}"#.into());
            let s = settings_arg_of(&c).unwrap();
            assert_eq!(s["attribution"], blank, "{who}: the policy outranks a model row: {s}");
        }
    }

    #[test]
    fn participant_settings_neutralize_file_effort_without_raising_gateway_limits() {
        for make in [cfg as fn() -> SpawnConfig, eyes_cfg] {
            let mut c = make();
            c.config.model_name = "claude-opus-5-5".into();
            let s = settings_arg_of(&c).unwrap();
            assert_eq!(s["env"]["CLAUDE_CODE_EFFORT_LEVEL"], "");
            assert_eq!(s["env"]["CLAUDE_CODE_MAX_OUTPUT_TOKENS"], "64000");
            assert!(s["hooks"].is_object(), "launch hooks must survive");
            c.config.cli_settings = Some(r#"{"env":{"CLAUDE_CODE_EFFORT_LEVEL":"max","CLAUDE_CODE_MAX_OUTPUT_TOKENS":"16000","TEST_KEEP":"yes"}}"#.into());
            let s = settings_arg_of(&c).unwrap();
            assert_eq!(s["env"]["CLAUDE_CODE_EFFORT_LEVEL"], "");
            assert_eq!(s["env"]["CLAUDE_CODE_MAX_OUTPUT_TOKENS"], "16000");
            assert_eq!(s["env"]["TEST_KEEP"], "yes");
            for model in ["deepseek-v4-pro", "deepseek/deepseek-v4.1-flash-1017"] {
                c.config.base_url = Some("https://gateway.invalid".into());
                c.config.model_name = model.into();
                c.config.cli_settings = None;
                let s = settings_arg_of(&c).unwrap();
                assert_eq!(s["env"]["CLAUDE_CODE_EFFORT_LEVEL"], "");
                assert!(s["env"].get("CLAUDE_CODE_MAX_OUTPUT_TOKENS").is_none(), "{model}: keep inherited limit");
            }
        }
    }

    #[tokio::test]
    #[ignore = "requires installed Claude CLI; settings control only, no inference"]
    async fn native_startup_effort_uses_user_file_env_without_inference() {
        for make in [cfg as fn() -> SpawnConfig, eyes_cfg] {
            let dir = tempfile::tempdir().unwrap();
            let account = dir.path().join("account"); std::fs::create_dir(&account).unwrap();
            std::fs::write(account.join("settings.json"), r#"{"env":{"CLAUDE_CODE_EFFORT_LEVEL":"max","CLAUDE_CODE_MAX_OUTPUT_TOKENS":"32000"}}"#).unwrap();
            let mut c=make(); c.config.auth_token=None; c.config.model_name="claude-opus-5-5".into();
            c.config.runtime="claude_code".into(); c.config.base_url=None;
            c.account_dir=Some(account.to_string_lossy().into()); c.data_dir=dir.path().into();
            c.working_dir=Some(dir.path().into()); c.overrides.effort=Some("low".into());
            c.system_prompt_path=dir.path().join("prompt.txt"); std::fs::write(&c.system_prompt_path,"Settings-only probe.").unwrap();
            let mcp=dir.path().join("mcp.json"); std::fs::write(&mcp,r#"{"mcpServers":{}}"#).unwrap(); c.mcp_config_path=Some(mcp);
            let mut cmd=build_command(&c);
            if !cmd.as_std().get_args().any(|s|s=="--strict-mcp-config") {cmd.arg("--strict-mcp-config");}
            cmd.args(["--tools","","--no-session-persistence"]);
            let mut handle=spawn_with_command(c,cmd).await.unwrap();
            let status=handle.effort_control.status().await;
            let stopped=handle.stop_and_wait(Duration::from_secs(5)).await;
            assert_eq!(status.current.as_ref().map(|p|p.effort.as_str()),Some("low"),"{status:?}");
            assert!(!status.available);
            assert!(status.reason.unwrap().contains("after this agent's first turn"));
            stopped.unwrap();
        }
    }

    /// Feedback #79 / #91: the CLI's "user hasn't heard from you" reminder is
    /// switched off for every spawned agent — unless bot-hq itself was launched
    /// with the variable set, which the child then inherits untouched. The
    /// wire half asserts the value the child ends up with, so it holds whether
    /// the suite runs from a plain shell or from inside a bot-hq agent (whose
    /// own shell inherits the `0` this code set).
    #[test]
    fn the_check_in_reminder_is_off_for_spawned_agents_unless_bot_hq_was_launched_with_it() {
        assert_eq!(silent_turn_reminder_env(None), Some("0"));
        assert_eq!(silent_turn_reminder_env(Some("1".into())), None, "the user's value is inherited");
        assert_eq!(silent_turn_reminder_env(Some("0".into())), None);

        let inherited = std::env::var_os(SILENT_TURN_REMINDER_ENV);
        for (who, c) in [("the edit-capable role", cfg()), ("the read-only role", eyes_cfg())] {
            let cmd = build_command(&c);
            let set = cmd
                .as_std()
                .get_envs()
                .find(|(k, _)| *k == std::ffi::OsStr::new(SILENT_TURN_REMINDER_ENV))
                .map(|(_, v)| v.map(|v| v.to_os_string()));
            let effective = match set {
                Some(explicit) => explicit,
                None => inherited.clone(),
            };
            assert_eq!(
                effective,
                Some(inherited.clone().unwrap_or_else(|| "0".into())),
                "{who}: the child runs with the reminder off, or with what bot-hq inherited"
            );
        }
    }

    /// The wire for the compaction summary's instructions: BOTH postures are
    /// spawned with a `PreCompact` hook running this binary's `policy-check
    /// pre-compact` for the session, with an explicit short timeout (the CLI's
    /// default is 600 s, and the compaction waits on it). Deleting the
    /// `pre_compact_hook` entry on either branch turns its half red.
    #[test]
    fn both_postures_get_the_pre_compaction_summary_hook() {
        for (who, c) in [("the edit-capable role", cfg()), ("the read-only role", eyes_cfg())] {
            let s = settings_arg_of(&c).unwrap_or_else(|| panic!("{who} passes --settings"));
            let entries = s["hooks"]["PreCompact"]
                .as_array()
                .unwrap_or_else(|| panic!("{who} has a PreCompact hook: {s}"));
            assert_eq!(entries.len(), 1, "{who}: {s}");
            assert!(entries[0].get("matcher").is_none(), "{who}: manual and auto compactions alike: {s}");
            let hook = &entries[0]["hooks"][0];
            let command = hook["command"].as_str().unwrap();
            assert!(command.contains("policy-check pre-compact"), "{who}: {command}");
            assert!(command.contains(&format!("--session \"{}\"", c.session_id)), "{who}: {command}");
            assert_eq!(hook["timeout"], serde_json::json!(PRE_COMPACT_HOOK_TIMEOUT_SECS), "{who}: {s}");
        }
        const _: () = assert!(PRE_COMPACT_HOOK_TIMEOUT_SECS <= 30, "a compaction waits on this hook");
    }

    /// The wire for the post-compaction handoff (`agents::handoff`): BOTH
    /// postures are spawned with a `SessionStart` hook, matcher `compact`, that
    /// runs this binary's `policy-check compact-handoff` for the session.
    /// Deleting the `compact_handoff_hook` entry on either branch turns its
    /// half red.
    #[test]
    fn both_postures_get_the_post_compaction_handoff_hook() {
        for (who, c) in [("the edit-capable role", cfg()), ("the read-only role", eyes_cfg())] {
            let s = settings_arg_of(&c).unwrap_or_else(|| panic!("{who} passes --settings"));
            let entries = s["hooks"]["SessionStart"]
                .as_array()
                .unwrap_or_else(|| panic!("{who} has a SessionStart hook: {s}"));
            // The second group is the boundary's (#217 C2a, its own test).
            assert_eq!(entries.len(), 2, "{who}: {s}");
            assert_eq!(entries[0]["matcher"], serde_json::json!("compact"), "{who}: only after a compaction");
            // Separate commands: doc, state, user words, then unread gate results (the
            // order the outputs land in), each its own hook output.
            let hooks = entries[0]["hooks"].as_array().unwrap();
            assert_eq!(hooks.len(), 4, "{who}: {s}");
            for (hook, subcommand) in hooks.iter().zip(["compact-handoff", "compact-state", "compact-user-words", "compact-gate-results"]) {
                let command = hook["command"].as_str().unwrap();
                assert!(command.contains(&format!("policy-check {subcommand} ")), "{who}: {command}");
                assert!(
                    command.contains(&format!("--session \"{}\"", c.session_id)),
                    "{who}: bound to the session: {command}"
                );
                assert!(
                    command.contains(&format!("--data-dir \"{}\"", c.data_dir.display())),
                    "{who}: {command}"
                );
            }
        }
    }
}
