//! Per-session activity — the source of truth for the chat-input lock +
//! Cancel button (interrupt redesign, Batch 2). Mirrors the `awaiting`
//! `Arc<AtomicBool>` pattern: created per session in `spawn_session_handle`,
//! shared with each participant's pump (which clears its own `busy` on
//! `TurnComplete`), the ring (`hand_turn_to` — the one busy-TRUE writer, rc3
//! D19b) and the boot phase (`boot_then_start`, which marks everyone busy while
//! they orient and lets each pump clear itself), and emits a `SessionActivity`
//! SignalingEvent whenever the derived state changes.

use crate::signaling::SignalingBridge;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
enum IdleNudgeGate {
    Normal,
    WaitingForInput,
    Armed(Instant),
}

/// Session-level activity, as surfaced to the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionActivity {
    /// Every participant idle, not awaiting the user — input ENABLED.
    Idle,
    /// At least one agent mid-turn — input DISABLED, Cancel shown.
    Busy,
    /// An agent parked a question for the user — input ENABLED (it's the user's
    /// turn). Distinct from `Idle` so the UI can signal "your move".
    AwaitingUser,
    /// A cancel is in flight (kill issued, settling) — input DISABLED until it
    /// returns to `Idle`.
    Cancelling,
    /// The user clicked Stop — agents interrupted and HELD. Input ENABLED (the
    /// user steers by typing, resumes, or closes). Distinct from `Idle`: while
    /// paused nothing releases the ring — a tray answer's wake and the idle
    /// watchdog both check `holds_wakes` first — so the session cannot wake
    /// itself; only a user action (Send / Resume) clears it.
    Paused,
}

impl SessionActivity {
    /// Wire string — the contract with the frontend `session:activity` payload.
    /// Locked by a test; don't drift.
    pub fn as_str(self) -> &'static str {
        match self {
            SessionActivity::Idle => "idle",
            SessionActivity::Busy => "busy",
            SessionActivity::AwaitingUser => "awaiting_user",
            SessionActivity::Cancelling => "cancelling",
            SessionActivity::Paused => "paused",
        }
    }

    /// Pure derivation from the four inputs. Priority (highest first):
    /// `cancelling` > `paused` > `awaiting` > `busy` (ANY participant) > `idle`.
    /// `cancelling` wins so a kill-in-flight is never masked by residual busy;
    /// `paused` wins over `awaiting`/`busy` so a Stop lands in Paused the moment
    /// the interrupt settles (a straggler busy agent is about to be interrupted —
    /// the commanded state is Paused); `awaiting` wins over `busy` so a parked
    /// question re-opens input even though a turn is technically still in flight.
    ///
    /// B4b: took the retired `brian_busy, rain_busy` before the participant rekey (those
    /// were the field names then; they are `slot0_busy`/`slot1_busy` now). The
    /// collapse to `any_busy` is what makes this N-participant-shaped — and it
    /// is also why per-participant edges must be tracked separately (see
    /// `Inner::per_agent_changed`), since this state cannot express a hand-off.
    pub fn derive(any_busy: bool, awaiting: bool, cancelling: bool, paused: bool) -> Self {
        if cancelling {
            SessionActivity::Cancelling
        } else if paused {
            SessionActivity::Paused
        } else if awaiting {
            SessionActivity::AwaitingUser
        } else if any_busy {
            SessionActivity::Busy
        } else {
            SessionActivity::Idle
        }
    }
}

/// Guarded mutable state. Kept behind one `Mutex` so concurrent set/clear from
/// every pump + the dispatch sites serialize — no interleave can emit a
/// spurious intermediate (e.g. a momentary `Idle` between one participant's
/// `Busy` and the next's during a hand-off).
struct Inner {
    idle_nudge: IdleNudgeGate,
    /// Per-participant busy, keyed by participant **slug**. B4b: was
    /// `brian_busy` / `rain_busy` — the retired names of the day, now `slot0_busy` /
    /// `slot1_busy`.
    ///
    /// Slug, not `participant_id`, on purpose: `set_busy` is slug-keyed and runs
    /// at every turn end, so an id key would force a slug→id lookup on the hot
    /// path for
    /// no gain. The slug IS the legacy author string by construction — 0044
    /// mapped `slug` 1:1 onto `author` and `ensure_session_roster` preserves
    /// that — so it is the one key both worlds already agree on. B5 switches the
    /// key to the id in one diff.
    ///
    /// An absent slug reads as `false`; nothing pre-registers a roster here.
    busy: HashMap<String, bool>,
    /// The dealt generation owning each busy mark. Boot and process teardown
    /// use unscoped marks; a turn completion may clear only its own generation.
    busy_epochs: HashMap<String, u64>,
    /// When each busy participant's turn was handed out (UTC, RFC 3339); no
    /// entry while it is not busy. What the turn's age is counted from.
    busy_since: HashMap<String, String>,
    work: HashMap<String, TurnWork>,
    cancelling: bool,
    /// Self-started turns in flight (#216 A2): slug → the pump's number for
    /// that stray turn. Not "busy" (no ring turn is held, and D3 reads busy),
    /// but a Pause waits for them like a busy turn: its idle wait and the
    /// cancel's settle count them, so a stray that ignores the interrupt
    /// reaches the kill.
    strays: HashMap<String, u64>,
    /// A Pause's process stop is still owed (#216, EYES 6ec6fcd7): the cancel
    /// does not settle — the session does not read Paused — until the
    /// unguarded runtimes are stopped or ended.
    pause_stop_pending: bool,
    /// When the standing Pause was latched (UTC, RFC 3339); `None` unpaused
    /// (#216 A4).
    paused_at: Option<String>,
    /// The standing Pause's escalation ended runtimes it could not stop and
    /// their exits were not confirmed in time (#216 A4, EYES 5b805da8): the
    /// session reads paused, but not "at rest".
    exit_unconfirmed: bool,
    /// The newest model call seen while the standing Pause was in effect (its
    /// stop settled) — what "no model call is made while paused" must never
    /// show (#216 A4).
    paused_usage: Option<PausedUsage>,
    /// Last pause detail emitted, so an in-flight transition while the state
    /// stays `paused` still reaches the window and the journal.
    last_detail: Option<&'static str>,
    /// Last derived state we emitted — so we only fire on an actual change.
    last: SessionActivity,
    /// Last per-participant flags we emitted. Tracked separately from `last`
    /// because the derived `state` collapses every participant into a single
    /// `Busy`: a turn handover (one participant's `busy` clears, the next's is
    /// set by the ring) leaves `state == Busy` throughout, so without this the
    /// per-participant transition would be suppressed and the UI would
    /// mislabel who's working.
    last_busy: HashMap<String, bool>,
    /// The turn starts last emitted: a participant handed a new turn while its
    /// flag was still up changes nothing else, and its age would run on.
    last_since: HashMap<String, String>,
    /// What each participant said (`say`) in the turn it holds.
    said: HashMap<String, SaidLines>,
    /// The serial of the newest account in `said`.
    said_serial: u64,
}

/// How many lines a participant may say in one turn.
pub(crate) const LINES_A_TURN: u32 = 8;

/// The lines of one turn, or of what a runtime does with no turn dealt
/// (`epoch` none). A new deal opens a new account.
struct SaidLines {
    serial: u64,
    epoch: Option<u64>,
    /// The turn's end was judged. The account stays until the next deal, so
    /// that a call of the ended turn finds its count and no fresh one.
    judged: bool,
    /// Taken: stored ones and those still being written.
    lines: u32,
    writing: u32,
    bytes: usize,
}

impl SaidLines {
    /// Whether a call belongs here while the turn `epoch` is dealt. A judged
    /// account stands for calls with no turn dealt too: the pump lowers the
    /// turn's mark right after it read the account.
    fn is_of(&self, epoch: Option<u64>) -> bool {
        self.epoch == epoch || (epoch.is_none() && self.judged)
    }
}

/// What a turn said (`say`) besides its text, read once at its end.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Said {
    /// Of the lines stored by then.
    pub bytes: usize,
    /// A line was still being written: whether it stands is not known.
    pub undecided: bool,
}

/// A line taken from its turn's account before it is written, so that calls
/// made at once cannot pass the bound together. Dropped without
/// [`stored`](Self::stored) it is free again.
pub(crate) struct SaidLine {
    tracker: Arc<ActivityTracker>,
    slug: String,
    serial: u64,
    left: u32,
    bytes: Option<usize>,
}

impl SaidLine {
    pub(crate) fn left(&self) -> u32 {
        self.left
    }

    pub(crate) fn stored(mut self, bytes: usize) {
        self.bytes = Some(bytes);
    }
}

impl Drop for SaidLine {
    fn drop(&mut self) {
        let mut g = self.tracker.inner.lock().unwrap_or_else(|p| p.into_inner());
        // Another account since: that turn ended, and this line counts in none.
        if let Some(account) = g.said.get_mut(&self.slug).filter(|a| a.serial == self.serial) {
            account.writing -= 1;
            match self.bytes {
                Some(bytes) => {
                    account.bytes += bytes;
                    if let Some(work) = g.work.get_mut(&self.slug) { work.visible(); }
                }
                None => account.lines -= 1,
            }
        }
    }
}

// A separate clock from the supervisor's. Boot has no dealt epoch. A retry
// or meter update is a runtime signal but does not advance visible work.
struct TurnWork {
    since: tokio::time::Instant,
    reported: bool,
    direct: usize,
    census: u64,
}

impl TurnWork {
    fn visible(&mut self) {
        self.since = tokio::time::Instant::now();
        self.reported = false;
    }
}

/// Covers a direct command through teardown, even if the RPC went away.
pub(crate) struct DirectWork {
    tracker: Arc<ActivityTracker>,
    slug: String,
    epoch: u64,
}

impl Drop for DirectWork {
    fn drop(&mut self) {
        let mut g = self.tracker.inner.lock().unwrap_or_else(|p| p.into_inner());
        if g.busy_epochs.get(&self.slug) == Some(&self.epoch) {
            if let Some(work) = g.work.get_mut(&self.slug) {
                work.direct = work.direct.saturating_sub(1);
            }
        }
    }
}

impl ActivityTracker {
    pub(crate) fn direct_work(self: &Arc<Self>, slug: &str, epoch: u64) -> DirectWork {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if g.busy_epochs.get(slug) == Some(&epoch) {
            if let Some(work) = g.work.get_mut(slug) {
                work.direct += 1;
                work.census += 1;
            }
        }
        DirectWork { tracker: self.clone(), slug: slug.to_owned(), epoch }
    }

    pub(super) fn visible_work(&self, slug: &str, epoch: Option<u64>) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if epoch.is_some() && g.busy_epochs.get(slug).copied() == epoch {
            if let Some(work) = g.work.get_mut(slug) { work.visible(); }
        }
    }

    pub(super) fn quiet_since(&self, slug: &str) -> Option<(u64, tokio::time::Instant, u64)> {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let work = g.work.get(slug)?;
        (!work.reported && work.direct == 0).then_some((*g.busy_epochs.get(slug)?, work.since, work.census))
    }

    /// Compare the exact turn and last work again after the command census.
    pub(super) fn report_quiet(&self, slug: &str, epoch: u64, since: tokio::time::Instant, census: u64) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if g.cancelling || self.is_paused() || self.is_work_held() || g.busy_epochs.get(slug) != Some(&epoch) { return; }
        let Some(work) = g.work.get_mut(slug) else { return };
        if work.census != census || work.since != since || work.reported || work.direct != 0 { return; }
        work.reported = true;
        self.bridge.notify_quiet_turn(&self.session_id, slug);
    }

    pub(crate) fn no_visible_work_ms(&self) -> Option<u64> {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if g.cancelling || self.is_paused() || self.is_work_held() { return None; }
        g.work.values().filter(|w| w.reported && w.direct == 0).map(|w| w.since.elapsed().as_millis() as u64).max()
    }
}

impl Inner {
    fn arm_idle_nudge(&mut self) {
        if matches!(self.idle_nudge, IdleNudgeGate::WaitingForInput) {
            self.idle_nudge = IdleNudgeGate::Armed(Instant::now());
        }
    }

    /// `slug`'s account, or a new one for `epoch`.
    fn said_by(&mut self, slug: &str, epoch: Option<u64>) -> &mut SaidLines {
        let serial = &mut self.said_serial;
        self.said.entry(slug.to_string()).or_insert_with(|| {
            *serial += 1;
            SaidLines { serial: *serial, epoch, judged: false, lines: 0, writing: 0, bytes: 0 }
        })
    }

    fn busy_of(&self, slug: &str) -> bool {
        self.busy.get(slug).copied().unwrap_or(false)
    }

    /// Mark `slug` busy with the turn `epoch` names (`None`: orienting at
    /// boot). The same turn marked again keeps its start.
    fn begin(&mut self, slug: &str, epoch: Option<u64>) {
        if !self.busy_of(slug) || self.busy_epochs.get(slug).copied() != epoch {
            self.busy_since.insert(slug.to_string(), crate::storage::now_utc());
            self.said.remove(slug);
            if epoch.is_some() {
                self.work.insert(slug.to_owned(), TurnWork { since: tokio::time::Instant::now(), reported: false, direct: 0, census: 0 });
            } else {
                self.work.remove(slug);
            }
        }
        self.busy.insert(slug.to_string(), true);
        match epoch {
            Some(epoch) => self.busy_epochs.insert(slug.to_string(), epoch),
            None => self.busy_epochs.remove(slug),
        };
    }

    fn end(&mut self, slug: &str) {
        self.busy.insert(slug.to_string(), false);
        self.busy_epochs.remove(slug);
        self.busy_since.remove(slug);
        self.work.remove(slug);
    }

    /// The turns in flight by turn slot, in slot order.
    fn turns(&self, slugs: &[String]) -> Vec<BusyTurn> {
        let turn = |(slot, slug): (usize, &String)| {
            self.busy_of(slug).then(|| BusyTurn {
                slot: slot as u32,
                started_at: self.busy_since.get(slug).cloned().unwrap_or_default(),
            })
        };
        slugs.iter().enumerate().filter_map(turn).collect()
    }

    fn any_busy(&self) -> bool {
        self.busy.values().any(|b| *b)
    }

    /// A turn of any kind still in flight: a dealt one, or one a runtime
    /// started by itself.
    fn any_turn(&self) -> bool {
        self.any_busy() || !self.strays.is_empty()
    }

    /// Did any participant's busy flag change since the last emit?
    ///
    /// Compared by EFFECTIVE value (absent == `false`) in both directions, not
    /// by map equality: `set_busy_slug(x, false)` on a participant that was never
    /// registered inserts a `false` where `last_busy` holds no key at all, and
    /// structural inequality there would emit a spurious transition that the
    /// two-bool version never emitted.
    fn per_agent_changed(&self) -> bool {
        self.busy
            .iter()
            .any(|(slug, busy)| self.last_busy.get(slug).copied().unwrap_or(false) != *busy)
            || self
                .last_busy
                .iter()
                .any(|(slug, was)| self.busy.get(slug).copied().unwrap_or(false) != *was)
    }
}

/// A participant's turn in flight: its turn slot, and when the turn was handed
/// to it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, specta::Type)]
pub struct BusyTurn {
    pub slot: u32,
    /// UTC, RFC 3339.
    pub started_at: String,
}

/// A model call seen while the session's Pause was in effect (#216 A4).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct PausedUsage {
    pub slug: String,
    /// When: the event's own time where the wire carries one, else its
    /// arrival — `source` says which.
    pub at: String,
    pub source: &'static str,
}

/// How a paused session stands (#216 A4): the Pause took and nothing runs;
/// a turn is still stopping; or a runtime was not seen to stop, or one it ended
/// to exit.
pub const PAUSE_AT_REST: &str = "at_rest";
pub const PAUSE_TURN_IN_FLIGHT: &str = "turn_in_flight";
pub const PAUSE_EXIT_UNCONFIRMED: &str = "exit_unconfirmed";
/// The Pause's own stop is still owed (its cancel or process stop has not
/// settled) with no turn tracked: not at rest yet (EYES 9fb38dcc).
pub const PAUSE_STOPPING: &str = "stopping";

/// Per-session activity tracker. Hold via `Arc`; all mutators take `&self`.
pub struct ActivityTracker {
    inner: Mutex<Inner>,
    /// Shared with the session's `awaiting` halt flag (set by
    /// `mark_awaiting_user` / `ask_user_choice`). Read at derive time; a caller
    /// that flips it must also call [`refresh`](Self::refresh).
    awaiting: Arc<AtomicBool>,
    /// The Stop/pause latch (interrupt lands the session in `Paused`, not
    /// `Idle`). Unlike `awaiting` it is tracker-owned — no MCP tool flips it;
    /// only core paths do, via [`set_paused`](Self::set_paused). The wake paths
    /// read it (with `cancelling`, via `holds_wakes`): a tray answer's release
    /// and the idle watchdog; the sequencer reads `is_paused` at its D35 gate.
    paused: AtomicBool,
    /// See [`fence_respawn`](Self::fence_respawn).
    respawn_fenced: AtomicBool,
    /// Changes even if a Pause is later released before a queued control acts.
    pause_generation: AtomicU64,
    /// The meeting work hold (B(a), plan of s-fcf14763). Seeded from the
    /// meeting state file at spawn (unreadable state seeds it ON) and set by
    /// `SignalingBridge::set_work_hold` BEFORE the ring hears `WorkHold`.
    /// Only the user's Resume work clears it.
    work_hold: AtomicBool,
    /// Did EVERY participant reach idle at any point since the current cancel began?
    ///
    /// This is the difference between "the interrupt was honored and the agent
    /// has since started the user's new turn" and "the agent never stopped".
    /// Both look busy at the end of the escalation window, but only the first
    /// one may skip the SIGKILL — see `AppState::escalation_outcome`. Cleared
    /// by `set_cancelling(true)`, set by `recompute_locked` whenever both
    /// per-agent flags are down.
    idled_since_cancel: AtomicBool,
    bridge: Arc<SignalingBridge>,
    session_id: String,
    /// This session's participant slugs in turn order, refreshed on publication.
    ///
    /// One job, which used to be done by the literal strings `"brian"` and
    /// `"rain"` (rc3 D10): filling the frozen two-boolean wire payload
    /// (`slot0_busy` / `slot1_busy`), whose fields name slots 0 and 1 and no
    /// longer name agents — read as `slot(0)` / `slot(1)` in
    /// `recompute_locked`. (The other job it once had — translating the
    /// deleted router's two-party `Author` discriminant onto a slug — went with
    /// the router; `set_busy_slug` is the only busy setter now.)
    ///
    /// A session with one participant has one entry and a session with three has
    /// three; the frozen pair carries the first two, `busy_slots` (round 12)
    /// carries every busy one.
    slugs: Mutex<Vec<String>>,
    /// The prompt gate (#216): what each participant's `UserPromptSubmit` hook
    /// is told while this session is paused or not. Here because the hook's
    /// route, the sequencer's deal and the pump's completion all already hold
    /// this tracker.
    pub prompt_gate: crate::core::prompt_gate::PromptGate,
    /// What each participant's live runtime says of the commands it runs
    /// outside a turn, by slug: what a stop of bot-hq would cut although
    /// nobody holds a turn. No entry: nothing was reported.
    background: Mutex<HashMap<String, BackgroundWork>>,
    /// Whether the participant of a slug is orienting, as its pump reads it:
    /// set once by the spawn, unset for a session that does not boot.
    orienting: std::sync::OnceLock<Box<dyn Fn(&str) -> bool + Send + Sync>>,
}

/// Where to read how many commands a runtime runs in the background.
#[derive(Debug, Clone)]
pub enum BackgroundWork {
    /// claude-code's own count, sent whenever it changes.
    Reported(usize),
    /// Codex reports none: its process tree is listed when somebody asks.
    Codex(std::sync::Weak<crate::agents::codex::spawn::CommandTree>),
}

impl BackgroundWork {
    /// How many run now; `None` when it cannot be told. For Codex this runs
    /// `ps` and counts the commands of a turn in flight too.
    pub fn running(&self) -> Option<usize> {
        match self {
            Self::Reported(n) => Some(*n),
            // The driver is gone, and its commands went with it.
            Self::Codex(tree) => tree.upgrade().map_or(Some(0), |tree| tree.commands_running()),
        }
    }
}

impl ActivityTracker {
    /// Record where `slug`'s background work is read; `None` once its runtime
    /// has ended (a dead process's number says nothing about the next one).
    pub fn set_background(&self, slug: &str, work: Option<BackgroundWork>) {
        // A count read outside the lock no longer applies if the source
        // changed, even if the new source later reports the same count.
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(turn) = g.work.get_mut(slug) { turn.census += 1; }
        let mut map = self.background.lock().unwrap_or_else(|p| p.into_inner());
        match work {
            Some(work) => map.insert(slug.to_string(), work),
            None => map.remove(slug),
        };
    }

    /// Every participant's background work, in name order.
    pub fn background(&self) -> Vec<(String, BackgroundWork)> {
        let map = self.background.lock().unwrap_or_else(|p| p.into_inner());
        let mut all: Vec<_> = map.iter().map(|(slug, work)| (slug.clone(), work.clone())).collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    }

    pub(crate) fn replace_roster(&self, slugs: Vec<String>) {
        self.background.lock().unwrap_or_else(|p| p.into_inner()).retain(|slug, _| slugs.contains(slug));
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.busy.retain(|slug, _| slugs.contains(slug));
        g.busy_epochs.retain(|slug, _| slugs.contains(slug));
        g.busy_since.retain(|slug, _| slugs.contains(slug));
        g.work.retain(|slug, _| slugs.contains(slug));
        g.said.retain(|slug, _| slugs.contains(slug));
        g.strays.retain(|slug, _| slugs.contains(slug));
        self.prompt_gate.retain(&slugs);
        *self.slugs.lock().unwrap_or_else(|p| p.into_inner()) = slugs;
        self.recompute_locked(&mut g, true);
    }
    pub fn new(
        session_id: impl Into<String>,
        awaiting: Arc<AtomicBool>,
        bridge: Arc<SignalingBridge>,
        slugs: Vec<String>,
    ) -> Arc<Self> {
        let session_id = session_id.into();
        // A new tracker is a new set of runtimes: a stop mark a previous one of
        // this session left (#216) does not carry over to them.
        crate::agents::spawn::continue_groups(&session_id);
        Arc::new(Self {
            inner: Mutex::new(Inner {
                idle_nudge: IdleNudgeGate::Normal,
                busy: HashMap::new(),
                busy_epochs: HashMap::new(),
                busy_since: HashMap::new(),
                work: HashMap::new(),
                cancelling: false,
                strays: HashMap::new(),
                pause_stop_pending: false,
                paused_at: None,
                exit_unconfirmed: false,
                paused_usage: None,
                last_detail: None,
                last: SessionActivity::Idle,
                last_busy: HashMap::new(),
                last_since: HashMap::new(),
                said: HashMap::new(),
                said_serial: 0,
            }),
            awaiting,
            paused: AtomicBool::new(false),
            respawn_fenced: AtomicBool::new(false),
            pause_generation: AtomicU64::new(0),
            work_hold: AtomicBool::new(false),
            idled_since_cancel: AtomicBool::new(false),
            bridge,
            session_id,
            slugs: Mutex::new(slugs),
            prompt_gate: Default::default(),
            background: Mutex::default(),
            orienting: Default::default(),
        })
    }

    /// Participant-keyed busy setter, and now the only form — the two-party
    /// `Author` discriminant it was named against was deleted in the D10
    /// retirement. `"user"` is never passed here: every caller hands a roster
    /// slug (the deleted `set_busy` early-returned on it; this does not need to).
    pub fn set_busy_slug(&self, slug: &str, busy: bool) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if busy {
            g.begin(slug, None);
        } else {
            g.end(slug);
        }
        self.recompute_locked(&mut g, false);
    }

    /// A ring deal owns this mark until that generation ends or the process dies.
    pub fn mark_busy_for_epoch(&self, slug: &str, epoch: u64) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.arm_idle_nudge();
        g.begin(slug, Some(epoch));
        self.recompute_locked(&mut g, false);
    }

    /// Quiet startup can display idle attention but cannot create its own
    /// turn. Call before publishing the runtime to the bridge or ring.
    pub(crate) fn defer_idle_nudge(&self) {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).idle_nudge = IdleNudgeGate::WaitingForInput;
    }

    pub(crate) fn arm_idle_nudge(&self) {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).arm_idle_nudge();
    }

    pub(crate) fn idle_nudge_due(&self, idle_since: Instant, grace: Duration) -> bool {
        let gate = self.inner.lock().unwrap_or_else(|p| p.into_inner()).idle_nudge;
        match gate {
            IdleNudgeGate::Normal => true,
            IdleNudgeGate::WaitingForInput => false,
            IdleNudgeGate::Armed(armed) => idle_since.max(armed).elapsed() >= grace,
        }
    }

    pub(crate) fn idle_nudge_armed(&self) -> bool {
        !matches!(
            self.inner.lock().unwrap_or_else(|p| p.into_inner()).idle_nudge,
            IdleNudgeGate::WaitingForInput
        )
    }

    /// Return false for a stale completion; it must not make a newer turn idle.
    /// None clears an unscoped boot mark, never a dealt generation.
    pub fn clear_busy_for_epoch(&self, slug: &str, epoch: Option<u64>) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if g.busy_epochs.get(slug).copied() != epoch {
            return false;
        }
        g.end(slug);
        self.recompute_locked(&mut g, false);
        drop(g);
        if epoch.is_some() {
            self.bridge.end_lines(&self.session_id, Some(slug), epoch);
        }
        true
    }

    /// Is any participant mid-turn right now? The ring hands a turn out by
    /// setting exactly one of these flags, so this is the closest thing the
    /// app layer has to "the ring is running" — and it is the same signal the
    /// chat input locks on (rc3 D33), so the UI and the tray-answer path agree
    /// on what "working" means by construction.
    pub fn any_busy(&self) -> bool {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.any_busy()
    }

    /// Mark a cancel in-flight (`true`) or settled (`false`). Emits on change.
    pub fn set_cancelling(&self, cancelling: bool) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.cancelling = cancelling;
        if cancelling {
            // A fresh cancel starts with no evidence the agent stopped. Must be
            // reset here, or a previous cancel's idle would let this one skip
            // its SIGKILL.
            self.idled_since_cancel.store(false, Ordering::Release);
        }
        self.recompute_locked(&mut g, false);
    }

    /// Whether every participant has been idle at any point since the current cancel
    /// started. `escalation_outcome` uses it to tell an honored-then-resumed
    /// turn from one that never stopped.
    pub fn idled_since_cancel(&self) -> bool {
        self.idled_since_cancel.load(Ordering::Acquire)
    }

    /// Latch (`true`) or release (`false`) the pause. Set alongside
    /// `set_cancelling(true)` on Stop — when the interrupt settles the state
    /// lands in `Paused` instead of `Idle`. Cleared by Resume, a user Send
    /// (steer), or a supersede. Emits on change.
    ///
    /// ORDERING (Stop path): call `set_cancelling(true)` BEFORE this. Paused
    /// outranks Busy, so latching first would emit a momentary `paused`
    /// (input-enabled frame) before `cancelling` re-locks it. Cancelling-first
    /// makes the latch silent until the interrupt settles. Locked by
    /// `stop_settles_to_paused_not_idle`.
    pub fn set_paused(&self, paused: bool) {
        if paused {
            self.latch_pause();
        } else {
            let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
            self.release_locked(&mut g);
            self.recompute_locked(&mut g, false);
        }
    }

    /// [`set_paused`](Self::set_paused)`(true)`, returning the new Pause's
    /// generation — read under the same lock, so it is THIS Pause's (#216,
    /// EYES 8ab2bcc6: the escalation's ticket).
    pub fn latch_pause(&self) -> u64 {
        self.latch_pause_at(None)
    }

    /// [`latch_pause`](Self::latch_pause) for a Pause taken earlier: a spawn
    /// seeded from a stored Pause keeps the time it was taken (#234), so the
    /// readers do not show the relaunch's time.
    pub fn latch_pause_at(&self, at: Option<String>) -> u64 {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let generation = self.pause_generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.paused.store(true, Ordering::Release);
        // A new Pause: its own time, and nothing of the last one's evidence.
        g.paused_at = Some(at.unwrap_or_else(crate::storage::now_utc));
        g.exit_unconfirmed = false;
        g.paused_usage = None;
        self.recompute_locked(&mut g, false);
        generation
    }

    /// A user message superseded the Pause of `generation`: clear the cancel
    /// and the latch — unless a newer Pause replaced it meanwhile, which is
    /// left as it stands (EYES 8ab2bcc6). Returns whether it released.
    pub fn release_pause_of(&self, generation: u64) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if self.pause_generation.load(Ordering::Acquire) != generation {
            return false;
        }
        g.cancelling = false;
        self.release_locked(&mut g);
        self.recompute_locked(&mut g, false);
        true
    }

    fn release_locked(&self, g: &mut Inner) {
        self.paused.store(false, Ordering::Release);
        g.paused_at = None;
        g.exit_unconfirmed = false;
        g.paused_usage = None;
        // Under the same lock as the latch, so a stop decided against a
        // Pause can never land after the Resume that ended it.
        let (continued, failed) = crate::agents::spawn::continue_groups(&self.session_id);
        if continued + failed > 0 {
            tracing::info!(session_id = %self.session_id, continued, failed, "resume: continued the processes a Pause stopped");
        }
        g.pause_stop_pending = false;
        self.respawn_fenced.store(false, Ordering::Release);
    }

    /// **The process-level Pause** (#216, EYES 84548bd0). Stops — `SIGSTOP`
    /// on the process group — every Claude Code participant the prompt gate
    /// is not known to guard ([`PromptGate::armed`]: its hook never asked, or
    /// a dealt page reached the conversation without it asking), so a turn
    /// its runtime starts by itself cannot reach a model while paused. Only
    /// while the latch is set, checked under its lock; [`set_paused`]`(false)`
    /// continues them. Returns each participant it acted on and what the stop
    /// did ([`GroupStop`](crate::agents::spawn::GroupStop)). One that could
    /// not be stopped — Windows, or a failed signal — was ENDED by its
    /// owner's kill (EYES 5b805da8), whoever calls this: the Pause's
    /// escalation, the late discovery in a turn, a runtime starting under the
    /// Pause. Its stale session is then fenced against any respawn but
    /// Resume's — and so is any slot where a runtime that registers later
    /// would be ended rather than stopped (Windows).
    ///
    /// [`PromptGate::armed`]: crate::core::prompt_gate::PromptGate::armed
    /// [`set_paused`]: Self::set_paused
    pub fn stop_unguarded(&self) -> Vec<(String, crate::agents::spawn::GroupStop)> {
        self.stop_unguarded_inner(None)
    }

    /// [`stop_unguarded`](Self::stop_unguarded) for the Pause of
    /// `generation` only: nothing while a newer Pause (or none) stands —
    /// that Pause's own escalation owns its stop and its atomic grace
    /// (EYES 1818f988).
    pub fn stop_unguarded_of(&self, generation: u64) -> Vec<(String, crate::agents::spawn::GroupStop)> {
        self.stop_unguarded_inner(Some(generation))
    }

    fn stop_unguarded_inner(&self, generation: Option<u64>) -> Vec<(String, crate::agents::spawn::GroupStop)> {
        use crate::agents::spawn::GroupStop;
        let _g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if !self.paused.load(Ordering::Acquire) {
            return Vec::new();
        }
        if generation.is_some_and(|g| g != self.pause_generation.load(Ordering::Acquire)) {
            return Vec::new();
        }
        let stopped: Vec<(String, GroupStop)> = self
            .prompt_gate
            .unguarded()
            .into_iter()
            .map(|slug| {
                let stopped = crate::agents::spawn::stop_group(&self.session_id, &slug);
                (slug, stopped)
            })
            .collect();
        let ends = |slug: &str, how: GroupStop| {
            how == GroupStop::Ended
                || (how == GroupStop::Absent && !crate::agents::spawn::stops_processes(&self.session_id, slug))
        };
        if stopped.iter().any(|(slug, how)| ends(slug, *how)) {
            self.respawn_fenced.store(true, Ordering::Release);
        }
        stopped
    }

    /// Wait until the stops of [`stop_unguarded`](Self::stop_unguarded) are
    /// read back (a signal can be lost, feedback #250), and let the readers
    /// and the window have the result. Returns the participants a process of
    /// which still ran at the end; the Pause then does not read at rest.
    pub async fn confirm_stops(&self, stops: &[(String, crate::agents::spawn::GroupStop)]) -> Vec<String> {
        let mut unconfirmed = Vec::new();
        for (slug, how) in stops {
            if *how != crate::agents::spawn::GroupStop::Absent && !crate::agents::spawn::await_stopped(&self.session_id, slug).await {
                unconfirmed.push(slug.clone());
            }
        }
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        self.recompute_locked(&mut g, false);
        unconfirmed
    }

    /// A Pause began whose process stop is still owed: the cancel does not
    /// settle until [`end_pause_stop`](Self::end_pause_stop).
    pub fn begin_pause_stop(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.pause_stop_pending = true;
    }

    /// The process stop of the Pause of `generation` is done (or ended the
    /// runtimes it could not stop, and their exits are confirmed or timed
    /// out): the cancel may settle. A newer Pause's own stop stays owed
    /// (EYES 89e0f230).
    pub fn end_pause_stop(&self, generation: u64) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if self.pause_generation.load(Ordering::Acquire) != generation {
            return;
        }
        g.pause_stop_pending = false;
        self.recompute_locked(&mut g, false);
    }

    /// A Pause ended a runtime it could not stop (#216, EYES 39573ed7): the
    /// session's stale handle is not respawned by anything but Resume (or the
    /// user's Send, which resumes). Cleared by `set_paused(false)`.
    pub fn fence_respawn(&self) {
        self.respawn_fenced.store(true, Ordering::Release);
    }

    /// See [`fence_respawn`](Self::fence_respawn).
    pub fn respawn_fenced(&self) -> bool {
        self.respawn_fenced.load(Ordering::Acquire)
    }

    /// `slug`'s runtime started a turn by itself; the pump numbers it.
    pub fn stray_started(&self, slug: &str, stray: u64) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.strays.insert(slug.to_string(), stray);
        // While paused this moves the Pause off "at rest" (#216 A4).
        self.recompute_locked(&mut g, false);
    }

    /// That stray turn ended (completed, or its process went). Only that one:
    /// a successor's mark stays.
    pub fn stray_ended(&self, slug: &str, stray: u64) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if g.strays.get(slug) == Some(&stray) {
            g.strays.remove(slug);
            self.recompute_locked(&mut g, false);
        }
    }

    /// The stray turn of `slug` in flight, if any.
    pub fn stray_in_flight(&self, slug: &str) -> Option<u64> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).strays.get(slug).copied()
    }

    /// A turn of any kind still in flight: dealt, or started by a runtime
    /// itself (#216 A4).
    pub fn turn_in_flight(&self) -> bool {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).any_turn()
    }

    /// The Pause of `generation` ended runtimes whose exits were not seen in
    /// time (#216 A4): the session stays paused but does not read at rest.
    pub fn mark_exit_unconfirmed(&self, generation: u64) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if self.paused.load(Ordering::Acquire) && self.pause_generation.load(Ordering::Acquire) == generation {
            g.exit_unconfirmed = true;
            self.recompute_locked(&mut g, false);
        }
    }

    /// A model call of `slug` was seen (#216 A4). Recorded — and `true`
    /// returned — only while the Pause is in effect (latched and its cancel
    /// settled): during the cancel the turn the Pause interrupts may still
    /// finish an atomic tool, which is the grace, not a breach.
    pub fn note_usage(&self, slug: &str, at: String, source: &'static str) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if !self.paused.load(Ordering::Acquire) || g.cancelling {
            return false;
        }
        g.paused_usage = Some(PausedUsage { slug: slug.to_string(), at, source });
        true
    }

    /// How the session's Pause stands: `None` unpaused, else
    /// [`PAUSE_TURN_IN_FLIGHT`], [`PAUSE_EXIT_UNCONFIRMED`] or
    /// [`PAUSE_AT_REST`].
    pub fn pause_detail(&self) -> Option<&'static str> {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        self.pause_detail_locked(&g)
    }

    fn pause_detail_locked(&self, g: &Inner) -> Option<&'static str> {
        use crate::agents::spawn::{stop_readback, StopReadback};
        if !self.paused.load(Ordering::Acquire) {
            return None;
        }
        // The processes' own state, whoever sent the stop: the Pause, a late
        // discovery, or a runtime registering under it.
        let stops = stop_readback(&self.session_id);
        if g.any_turn() {
            Some(PAUSE_TURN_IN_FLIGHT)
        } else if g.cancelling || g.pause_stop_pending || stops == StopReadback::Waiting {
            Some(PAUSE_STOPPING)
        } else if g.exit_unconfirmed || stops == StopReadback::Unconfirmed {
            Some(PAUSE_EXIT_UNCONFIRMED)
        } else {
            Some(PAUSE_AT_REST)
        }
    }

    /// The Pause as the state readers show it (#216 A4): `machine_state`,
    /// `app_control session` and `since` carry these fields beside their own.
    /// The detail the `session:activity` wire carries — and the mount
    /// snapshot (`get_session_runtime`) with it: it qualifies the `paused`
    /// state only, `None` in any other.
    pub fn current_with_detail(&self) -> (SessionActivity, Option<&'static str>) {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let state = self.derive_locked(&g);
        (state, self.wire_detail_locked(&g, state))
    }

    fn derive_locked(&self, g: &Inner) -> SessionActivity {
        SessionActivity::derive(
            g.any_busy(),
            self.awaiting.load(Ordering::Acquire),
            g.cancelling,
            self.paused.load(Ordering::Acquire),
        )
    }

    fn wire_detail_locked(&self, g: &Inner, state: SessionActivity) -> Option<&'static str> {
        if state == SessionActivity::Paused { self.pause_detail_locked(g) } else { None }
    }

    pub fn pause_reading(&self) -> serde_json::Value {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        serde_json::json!({
            "paused": self.paused.load(Ordering::Acquire),
            "pause": self.pause_detail_locked(&g),
            "paused_at": g.paused_at,
            "turn_in_flight": g.any_turn(),
            "usage_after_pause": g.paused_usage,
        })
    }

    /// When the standing Pause was taken; `None` unpaused.
    pub(crate) fn paused_since(&self) -> Option<String> {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        self.is_paused().then(|| g.paused_at.clone().unwrap_or_else(crate::storage::now_utc))
    }

    pub(crate) fn pause_generation(&self) -> u64 {
        self.pause_generation.load(Ordering::Acquire)
    }

    /// Is a cancel still settling (the session reads as stopping)?
    pub fn is_cancelling(&self) -> bool {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).cancelling
    }

    /// Whether the pause latch is set. The sequencer reads it at its D35 gate;
    /// the wake paths read it through [`holds_wakes`](Self::holds_wakes).
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    /// The wake gate: while a cancel is settling OR the pause latch is set,
    /// nothing releases the ring — a stopped session must not wake itself
    /// (the router-era Exited best-effort forward after a SIGKILL fallback was
    /// exactly that bug). Read by `AppState::tray_wake` and the idle watchdog.
    pub fn holds_wakes(&self) -> bool {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.cancelling || self.paused.load(Ordering::Acquire) || self.work_hold.load(Ordering::Acquire)
    }

    /// Set or clear the meeting work hold. A plain store, like `set_paused`:
    /// the ring's own `WorkHold` command and this latch are both read where
    /// turns are dealt, so either alone keeps the session held.
    pub fn set_work_hold(&self, held: bool) {
        self.work_hold.store(held, Ordering::Release);
    }

    /// Whether the meeting work hold is set. Clearing the pause latch
    /// (`set_paused(false)`: Wake, a Send, a Driver resume) never touches it.
    pub fn is_work_held(&self) -> bool {
        self.work_hold.load(Ordering::Acquire)
    }

    /// The participants with a turn still in flight, by slug: what a work
    /// hold is waiting on before it is "held" rather than "requested".
    pub fn busy_slugs(&self) -> Vec<String> {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let mut slugs: Vec<String> = g.busy.iter().filter(|(_, b)| **b).map(|(s, _)| s.clone()).collect();
        slugs.sort();
        slugs
    }

    /// Re-derive + emit after the shared `awaiting` flag was flipped elsewhere
    /// (the dispatch path owns that flag; this reflects the change into activity).
    pub fn refresh(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        self.recompute_locked(&mut g, false);
    }

    /// Current derived state (test/observability).
    pub fn current(&self) -> SessionActivity {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        SessionActivity::derive(
            g.any_busy(),
            self.awaiting.load(Ordering::Acquire),
            g.cancelling,
            self.paused.load(Ordering::Acquire),
        )
    }

    /// Who is mid-turn right now OTHER than `slug` — the first such slug in
    /// name order, or `None`. The ring deals one turn at a time, so this is
    /// the holder on every ordinary path. Read for a turn nobody dealt (D3): a
    /// stray turn while someone else holds the ring is stopped.
    pub fn busy_other_than(&self, slug: &str) -> Option<String> {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let mut others: Vec<&String> = g
            .busy
            .iter()
            .filter(|(other, busy)| **busy && other.as_str() != slug)
            .map(|(other, _)| other)
            .collect();
        others.sort();
        others.first().map(|other| (*other).clone())
    }

    /// Participant-keyed busy read. An unknown slug reads idle, which is the
    /// honest answer for a participant that has never taken a turn.
    pub(crate) fn busy_epoch(&self, slug: &str) -> Option<u64> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).busy_epochs.get(slug).copied()
    }

    pub(crate) fn orients_by(&self, orienting: impl Fn(&str) -> bool + Send + Sync + 'static) {
        let _ = self.orienting.set(Box::new(orienting));
    }

    /// What `slug` says now is said while it orients: kept from its peers.
    pub(crate) fn is_orienting(&self, slug: &str) -> bool {
        self.orienting.get().is_some_and(|orienting| orienting(slug))
    }

    /// A line of `slug`'s turn now, or none when that turn has taken them all.
    /// The turn is the one dealt to it; without one the lines are counted
    /// until the next deal.
    pub(crate) fn take_line(self: &Arc<Self>, slug: &str) -> Option<SaidLine> {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let epoch = g.busy_epochs.get(slug).copied();
        if g.said.get(slug).is_some_and(|account| !account.is_of(epoch)) {
            g.said.remove(slug);
        }
        let account = g.said_by(slug, epoch);
        if account.lines >= LINES_A_TURN {
            return None;
        }
        account.lines += 1;
        account.writing += 1;
        Some(SaidLine { tracker: Arc::clone(self), slug: slug.to_string(), serial: account.serial, left: LINES_A_TURN - account.lines, bytes: None })
    }

    #[cfg(test)]
    pub(crate) fn lines_being_written(&self, slug: &str) -> u32 {
        self.inner.lock().unwrap_or_else(|p| p.into_inner()).said.get(slug).map_or(0, |account| account.writing)
    }

    /// What the turn `epoch` said, as its end is judged. It is read once and
    /// waits for nothing: a line still being written, and one asked for from
    /// here on, is charged to no turn.
    pub(crate) fn end_said(&self, slug: &str, epoch: Option<u64>) -> Said {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if g.said.get(slug).is_none_or(|account| !account.is_of(epoch)) {
            // The late end of a turn before says nothing of the one that runs.
            if g.busy_epochs.get(slug).copied() != epoch {
                return Said::default();
            }
            g.said.remove(slug);
        }
        let account = g.said_by(slug, epoch);
        if account.judged {
            return Said::default();
        }
        let said = Said { bytes: account.bytes, undecided: account.writing > 0 };
        account.judged = true;
        // What a runtime does with no turn dealt has no deal that parts it.
        if epoch.is_none() {
            g.said.remove(slug);
        }
        said
    }

    /// The turns in flight, by turn slot: what the live event carries, for a
    /// reader that asks.
    pub fn busy_turns(&self) -> Vec<BusyTurn> {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.turns(&self.slugs.lock().unwrap_or_else(|p| p.into_inner()))
    }

    pub fn is_busy_slug(&self, slug: &str) -> bool {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.busy_of(slug)
    }

    /// How long "nobody is busy" has to hold before it means the LAP ended
    /// rather than the ring being between two turns.
    ///
    /// `hand_turn_to` does not clear the previous holder — the pump does, at its
    /// own turn end, and the next deal marks the next participant later. That
    /// doc calls the window "the sub-second gap between a completion and the
    /// next handover" and keeps it deliberately (closing it buys a wedge). So a
    /// single idle reading is indistinguishable from mid-lap, and anything
    /// waiting for a lap to finish has to outlast the gap instead of racing it.
    pub const LAP_QUIET_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);

    /// Poll (50ms) until SOME participant is busy, or `deadline` elapses; returns
    /// whether a turn started in time.
    ///
    /// The arming half of "wait for the turn I asked for". A host-side broadcast
    /// marks nobody busy (`state::broadcast_marks_nobody_busy` pins that the ring
    /// is the only busy-true writer), so at the instant a prompt is delivered the
    /// tracker still reads idle — and a waiter that starts by asking "is everyone
    /// idle?" is answered yes by the state it created. That is exactly how the
    /// D15 close epilogue reported every session as declining in 7ms.
    ///
    /// A `false` here is its own outcome, not a timeout: the ring never dealt the
    /// turn. Callers should say so rather than folding it into "still running".
    pub async fn await_turn_started(&self, deadline: tokio::time::Instant) -> bool {
        loop {
            if self.any_busy() {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// Poll (50ms) until the LAP ends, or `deadline` elapses.
    ///
    /// The lap is over when either
    /// - the halt slot refills (`awaiting`) — an all-pass yield, consensus, the
    ///   round cap or an agent's own recap all fill it, and `derive` ranks
    ///   awaiting above busy, so this lands even if a straggler is still marked;
    ///   or
    /// - nobody has been busy for a continuous `quiet` window
    ///   ([`LAP_QUIET_WINDOW`]), which is what distinguishes the end of the lap
    ///   from the handover gap inside it. Any busy reading restarts the window.
    ///
    /// This is the difference between waiting for a lap and waiting for a turn:
    /// [`await_both_idle`](Self::await_both_idle) returns on the first idle poll,
    /// which is correct for the cancel escalation that owns it (an interrupt
    /// settles when the CURRENT turn stops) and wrong for anything that needs
    /// every participant to have had its say.
    pub async fn await_lap_end(&self, deadline: tokio::time::Instant, quiet: std::time::Duration) -> bool {
        let mut idle_since: Option<tokio::time::Instant> = None;
        loop {
            let (any_busy, awaiting) = {
                let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                (g.any_busy(), self.awaiting.load(Ordering::Acquire))
            };
            if awaiting {
                return true;
            }
            let now = tokio::time::Instant::now();
            if any_busy {
                idle_since = None;
            } else if now.duration_since(*idle_since.get_or_insert(now)) >= quiet {
                return true;
            }
            if now >= deadline {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// Poll (50ms) until NO participant is busy, or `deadline` elapses; returns
    /// whether they went idle in time. The cancel interrupt-escalation uses this:
    /// after a `control_request` interrupt, the turn's `result` event clears the
    /// agent's `busy` flag (and auto-clears Cancelling→Idle). If that doesn't land
    /// within the window — interrupt dropped, or a wedged agent — the caller
    /// escalates to a SIGKILL. A participant that never took a turn is absent from
    /// the map and reads idle, so a solo session just waits on HANDS.
    pub async fn await_both_idle(&self, deadline: tokio::time::Instant) -> bool {
        loop {
            {
                let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
                if !g.any_turn() {
                    return true;
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    fn recompute_locked(&self, g: &mut Inner, force: bool) {
        // A cancel auto-completes once EVERY participant has gone idle (the kill
        // settled) — clear `cancelling` so the state transitions
        // Cancelling → Paused (Stop sets the pause latch) or → Idle, instead
        // of sticking. Done BEFORE derive so the emitted state reflects it.
        // (Set true by `set_cancelling` on Stop; the agents' pumps then clear
        // their `busy` as they die.)
        if !g.any_turn() {
            // Record that the agents reached idle. Read after the escalation
            // window by `escalation_outcome`, which must not skip the SIGKILL
            // for an agent that never got here.
            self.idled_since_cancel.store(true, Ordering::Release);
        }
        if g.cancelling && !g.any_turn() && !g.pause_stop_pending {
            g.cancelling = false;
        }
        let next = SessionActivity::derive(
            g.any_busy(),
            self.awaiting.load(Ordering::Acquire),
            g.cancelling,
            self.paused.load(Ordering::Acquire),
        );
        // Fire on a change to the derived state OR to any per-participant flag —
        // the latter so a within-`Busy` transition (broadcast both-busy, peer
        // hand-off) still reaches the UI to relabel who's working.
        // The wire's detail qualifies the `paused` state only: while the
        // cancel still holds the state the latch stays silent (see
        // `set_paused`'s ORDERING note); the readers' `pause_reading` says
        // more.
        let detail = self.wire_detail_locked(g, next);
        if force || next != g.last || g.per_agent_changed() || g.busy_since != g.last_since || detail != g.last_detail {
            g.last = next;
            g.last_detail = detail;
            g.last_busy = g.busy.clone();
            g.last_since = g.busy_since.clone();
            // The wire payload carries exactly two booleans, derived from the
            // map, and they name the first two TURN SLOTS — not two agents
            // (rc3 D10). `busy_of` on a slug this session does not have reads
            // false, which is the right answer for a slot nobody occupies.
            //
            // **A roster-shaped payload here would be a UI change**, so the
            // shape stays: `list_session_participants` is the roster-shaped
            // read, and the session view asks it rather than growing this
            // event. That is the reason, and it does not expire — the previous
            // wording ("frozen while the session view is rewritten … a parallel
            // unit owns those files") was a merge-era instruction that outlived
            // its merge, and round 4 deleted the same premise from the three
            // sites that restated it.
            let slugs = self.slugs.lock().unwrap_or_else(|p| p.into_inner());
            let slot = |i: usize| {
                slugs
                    .get(i)
                    .is_some_and(|s| g.busy_of(s))
            };
            let (slot0_busy, slot1_busy) = (slot(0), slot(1));
            // Every turn in flight (round 12): the frozen pair reaches slots 0
            // and 1; a roster of three or more carries the rest here.
            self.bridge.notify_session_activity(
                self.session_id.clone(),
                next.as_str(),
                slot0_busy,
                slot1_busy,
                g.turns(&slugs),
                detail,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn replacing_the_roster_preserves_peer_epochs_and_relabels_slots() {
        let bridge = crate::signaling::SignalingBridge::new();
        let mut events = bridge.subscribe();
        let tracker = super::ActivityTracker::new("s1", std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            bridge, vec!["removed".into(), "peer".into()]);
        tracker.mark_busy_for_epoch("removed", 4);
        tracker.mark_busy_for_epoch("peer", 9);
        while events.try_recv().is_ok() {}
        tracker.replace_roster(vec!["peer".into(), "new".into()]);
        assert!(tracker.any_busy());
        tracker.clear_busy_for_epoch("peer", Some(8));
        assert!(tracker.any_busy(), "a stale epoch cannot clear the remaining peer");
        let event = events.try_recv().unwrap();
        match event {
            crate::signaling::SignalingEvent::SessionActivity { slot0_busy, slot1_busy, busy_slots, .. } => {
                assert!(slot0_busy); assert!(!slot1_busy); assert_eq!(busy_slots, vec![0]);
            }
            _ => panic!("expected reordered activity event"),
        }
        tracker.clear_busy_for_epoch("peer", Some(9));
        assert!(!tracker.any_busy(), "removed participant leaves no phantom busy mark");
    }
    use super::*;
    use crate::signaling::SignalingEvent;

    /// #216, EYES 84548bd0: the process-level Pause. A Claude Code runtime
    /// the prompt gate does not guard is stopped (`SIGSTOP` on its group)
    /// only while paused, nothing it runs advances while stopped — measured
    /// on a stand-in process that writes a tick every 20 ms, as a model call
    /// would be a write — a runtime that registers while its participant is
    /// stopped is stopped at once, an armed runtime is left alone, and Resume
    /// continues every one.
    #[cfg(unix)]
    #[test]
    fn a_pause_stops_an_unguarded_runtime_at_the_process_until_resume() {
        use crate::agents::spawn::{group_stopped, groups_of, register_group, unregister_group, GroupStop};
        let dir = tempfile::tempdir().unwrap();
        let ticker = |name: &str| {
            let out = dir.path().join(name);
            (crate::agents::spawn::spawn_ticker(&out), out)
        };
        let ticks = |path: &std::path::Path| std::fs::read_to_string(path).map(|s| s.lines().count()).unwrap_or(0);
        let settle = || std::thread::sleep(std::time::Duration::from_millis(150));
        let state = |pid: u32| {
            let out = std::process::Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        // A stop is a signal: poll, bounded, until the process reads as
        // stopped rather than sample once after a fixed wait (#237: a
        // slow runner had not applied it 150 ms later).
        let stopped = |pid: u32| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !crate::agents::spawn::fixture_group_reads_stopped(pid) {
                if std::time::Instant::now() > deadline {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            true
        };
        let session = format!("s-freeze-{}", std::process::id());
        let t = ActivityTracker::new(session.clone(), Arc::new(AtomicBool::new(false)), SignalingBridge::new(), vec!["hands".into(), "eyes".into()]);
        t.prompt_gate.set_gated("hands", true);
        t.prompt_gate.set_gated("eyes", true);
        t.prompt_gate.decide("eyes", "boot", false); // eyes' hook asked: armed
        let (mut hands, hands_out) = ticker("hands");
        let (mut eyes, eyes_out) = ticker("eyes");
        register_group(&session, "hands", hands.id());
        register_group(&session, "eyes", eyes.id());
        let _reap = [crate::agents::spawn::ReapGroup(hands.id()), crate::agents::spawn::ReapGroup(eyes.id())];
        settle();
        // Not paused: nothing is stopped.
        assert!(t.stop_unguarded().is_empty());
        t.set_paused(true);
        assert_eq!(t.stop_unguarded(), vec![("hands".to_string(), GroupStop::Signalled)]);
        assert!(group_stopped(&session, "hands") && !group_stopped(&session, "eyes"));
        assert!(stopped(hands.id()), "{}", state(hands.id()));
        let frozen_at = ticks(&hands_out);
        let eyes_at = ticks(&eyes_out);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(ticks(&hands_out), frozen_at, "nothing runs while stopped");
        assert!(ticks(&eyes_out) > eyes_at, "the armed runtime is not stopped");
        // A runtime that starts for the stopped participant meanwhile (the
        // supervisor's retry) is stopped as it registers.
        let (mut retry, retry_out) = ticker("retry");
        let _reap_retry = crate::agents::spawn::ReapGroup(retry.id());
        register_group(&session, "hands", retry.id());
        assert!(stopped(retry.id()), "{}", state(retry.id()));
        let retry_at = ticks(&retry_out);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(ticks(&retry_out), retry_at, "the retry is stopped too");
        assert_eq!(groups_of(&session, "hands"), vec![hands.id(), retry.id()], "both owned, each signalled by its own group");
        // Resume continues the stopped one and clears the marks.
        t.set_paused(false);
        settle();
        let resumed_at = ticks(&retry_out);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(ticks(&retry_out) > resumed_at, "continued at Resume");
        assert!(!group_stopped(&session, "hands"));
        let hands_resumed = ticks(&hands_out);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(ticks(&hands_out) > hands_resumed, "the earlier process is continued too, by its own group");
        for child in [&mut hands, &mut eyes, &mut retry] {
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL); }
            let _ = child.wait();
        }
        unregister_group(&session, "hands", hands.id());
        unregister_group(&session, "hands", retry.id());
        unregister_group(&session, "eyes", eyes.id());
    }

    /// #250: a stop signal that is lost is seen and sent again, for a running
    /// runtime and for one that registers under the Pause; until the processes
    /// read stopped the Pause reads `stopping`, never at rest. A stop that is
    /// never confirmed is said (`exit_unconfirmed`) until Resume.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_lost_stop_is_sent_again_and_one_never_confirmed_is_said() {
        use crate::agents::spawn::{lose_stops, register_group, spawn_ticker, unregister_group, GroupStop, ReapGroup};
        let dir = tempfile::tempdir().unwrap();
        let session = format!("s-lost-stop-{}", std::process::id());
        let bridge = SignalingBridge::new();
        let mut events = bridge.subscribe();
        let t = ActivityTracker::new(session.clone(), Arc::new(AtomicBool::new(false)), bridge, vec!["hands".into()]);
        t.prompt_gate.set_gated("hands", true);
        let hands_out = dir.path().join("hands");
        let mut hands = spawn_ticker(&hands_out);
        let _reap = ReapGroup(hands.id());
        register_group(&session, "hands", hands.id());
        let ticks = |out: &std::path::Path| std::fs::read_to_string(out).unwrap().lines().count();
        let state = |pid: u32| {
            let out = std::process::Command::new("ps").args(["-o", "stat=", "-p", &pid.to_string()]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };

        // Every stop is lost until the count is set to 0.
        lose_stops(&session, "hands", usize::MAX);
        t.set_paused(true);
        let stops = t.stop_unguarded();
        assert_eq!(stops, vec![("hands".to_string(), GroupStop::Signalled)]);
        assert_eq!(t.pause_detail(), Some(PAUSE_STOPPING), "kill reported success, and the process runs");
        lose_stops(&session, "hands", 0);
        assert!(t.confirm_stops(&stops).await.is_empty());
        assert_eq!(t.pause_detail(), Some(PAUSE_AT_REST));
        assert_eq!(last_pause_detail(&mut events), Some(Some(PAUSE_AT_REST.to_string())), "the window hears of it");
        assert!(crate::agents::spawn::fixture_group_reads_stopped(hands.id()), "{}", state(hands.id()));

        // The supervisor's retry, started while the Pause stands: it registers
        // the moment it is spawned, and its first stop is lost.
        let mut retry = spawn_ticker(&dir.path().join("retry"));
        let _reap_retry = ReapGroup(retry.id());
        lose_stops(&session, "hands", usize::MAX);
        register_group(&session, "hands", retry.id());
        assert_eq!(t.pause_detail(), Some(PAUSE_STOPPING));
        lose_stops(&session, "hands", 0);
        assert!(t.confirm_stops(&stops).await.is_empty());
        assert!(crate::agents::spawn::fixture_group_reads_stopped(retry.id()), "{}", state(retry.id()));
        t.set_paused(false);

        lose_stops(&session, "hands", usize::MAX);
        t.set_paused(true);
        assert_eq!(t.confirm_stops(&t.stop_unguarded()).await, vec!["hands".to_string()]);
        assert_eq!(t.pause_detail(), Some(PAUSE_EXIT_UNCONFIRMED), "it runs on, and the Pause says so");
        assert_eq!(last_pause_detail(&mut events), Some(Some(PAUSE_EXIT_UNCONFIRMED.to_string())));
        let before = ticks(&hands_out);
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(ticks(&hands_out) > before);
        t.set_paused(false);
        lose_stops(&session, "hands", 0);
        t.set_paused(true);
        assert!(t.confirm_stops(&t.stop_unguarded()).await.is_empty());
        assert_eq!(t.pause_detail(), Some(PAUSE_AT_REST), "the next Pause starts anew");

        t.set_paused(false);
        for child in [&mut hands, &mut retry] {
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL); }
            let _ = child.wait();
            unregister_group(&session, "hands", child.id());
        }
    }

    /// #216, EYES 5b805da8: where a Pause cannot stop a process (Windows; a
    /// failed signal), the runtime is ENDED by its owner's own kill — not
    /// left running, not signalled by a pid — and the stale session is
    /// fenced, whoever asked for the stop; a runtime that registers later
    /// under the held slot is ended as it registers; the end is confirmed
    /// only when the owner unregisters the reaped process; Resume clears the
    /// fence. Simulated on any platform: the stand-in owner is a handle's
    /// kill channel, the pids are never signalled.
    #[tokio::test]
    async fn a_runtime_a_pause_cannot_stop_is_ended_by_its_owner_and_fenced() {
        use crate::agents::spawn::{await_ended, register_owned_group, simulate_no_stop, unregister_group, GroupStop};
        let owner = || {
            let (ktx, krx) = tokio::sync::oneshot::channel::<()>();
            let handle = crate::agents::AgentHandle::from_parts(
                "hands".into(), "s", tokio::sync::mpsc::channel(1).1, tokio::sync::mpsc::channel(1).0,
                tokio::sync::mpsc::channel(1).0, ktx,
            );
            (handle, krx)
        };
        let session = format!("s-nostop-{}", std::process::id());
        let t = ActivityTracker::new(session.clone(), Arc::new(AtomicBool::new(false)), SignalingBridge::new(), vec!["hands".into()]);
        t.prompt_gate.set_gated("hands", true);
        simulate_no_stop(&session, "hands");
        // Fake pids: with no stop they are never signalled; the owner's kill
        // is the only way the end goes.
        let (first, mut first_kill) = owner();
        register_owned_group(&session, "hands", 4_000_001, Some(first.stop_control()));
        t.set_paused(true);
        assert_eq!(t.stop_unguarded(), vec![("hands".to_string(), GroupStop::Ended)]);
        assert!(first_kill.try_recv().is_ok(), "ended through its owner");
        assert!(t.respawn_fenced(), "the stale session is fenced");
        // A runtime registering under the held slot is ended as it does.
        let (late, mut late_kill) = owner();
        register_owned_group(&session, "hands", 4_000_002, Some(late.stop_control()));
        assert!(late_kill.try_recv().is_ok(), "a late registration is ended too");
        let soon = tokio::time::Instant::now() + std::time::Duration::from_millis(100);
        assert!(!await_ended(&session, "hands", soon).await, "not confirmed before the owner reaps it");
        unregister_group(&session, "hands", 4_000_001);
        unregister_group(&session, "hands", 4_000_002);
        assert!(await_ended(&session, "hands", soon).await, "confirmed once both are reaped");
        // A slot whose runtime is not there yet is fenced too where a later
        // one would be ended, not stopped.
        t.set_paused(false);
        assert!(!t.respawn_fenced(), "Resume clears the fence");
        t.set_paused(true);
        simulate_no_stop(&session, "hands");
        assert_eq!(t.stop_unguarded(), vec![("hands".to_string(), GroupStop::Absent)]);
        assert!(t.respawn_fenced());
        t.set_paused(false);
        drop((first, late));
    }

    /// EYES 89e0f230, 8ab2bcc6: an older Pause can neither settle nor release
    /// a newer one.
    #[test]
    fn an_older_pause_cannot_settle_a_newer_one() {
        let t = ActivityTracker::new("s-gen", Arc::new(AtomicBool::new(false)), SignalingBridge::new(), vec!["hands".into()]);
        t.begin_pause_stop();
        t.set_cancelling(true);
        t.set_paused(true);
        let older = t.pause_generation();
        t.set_paused(false);
        t.begin_pause_stop();
        t.set_cancelling(true);
        t.set_paused(true);
        t.end_pause_stop(older);
        assert!(t.is_cancelling(), "the newer Pause's stop is still owed");
        // Nor can an older Pause's supersede release the newer one (8ab2bcc6).
        assert!(!t.release_pause_of(older));
        assert!(t.is_paused() && t.is_cancelling());
        t.end_pause_stop(t.pause_generation());
        assert!(!t.is_cancelling(), "settled by its own");
        assert!(t.release_pause_of(t.pause_generation()) && !t.is_paused());
    }

    #[test]
    fn a_stale_completion_cannot_clear_a_newer_generations_busy_mark() {
        let t = ActivityTracker::new(
            "s1",
            Arc::new(AtomicBool::new(false)),
            SignalingBridge::new(),
            vec!["hands".into()],
        );
        t.mark_busy_for_epoch("hands", 1);
        t.mark_busy_for_epoch("hands", 2);
        assert!(!t.clear_busy_for_epoch("hands", Some(1)));
        assert!(!t.clear_busy_for_epoch("hands", None));
        assert!(t.is_busy_slug("hands"));
        assert!(t.clear_busy_for_epoch("hands", Some(2)));
        assert!(!t.any_busy());
        t.set_busy_slug("hands", true);
        assert!(t.clear_busy_for_epoch("hands", None), "boot has no dealt epoch");
        t.mark_busy_for_epoch("hands", 3);
        t.set_busy_slug("hands", false);
        assert!(!t.any_busy(), "process teardown can clear any generation");
    }

    #[test]
    fn as_str_wire_contract() {
        assert_eq!(SessionActivity::Idle.as_str(), "idle");
        assert_eq!(SessionActivity::Busy.as_str(), "busy");
        assert_eq!(SessionActivity::AwaitingUser.as_str(), "awaiting_user");
        assert_eq!(SessionActivity::Cancelling.as_str(), "cancelling");
        assert_eq!(SessionActivity::Paused.as_str(), "paused");
    }

    #[test]
    fn derive_priority() {
        use SessionActivity::*;
        // (any_busy, awaiting, cancelling, paused) — B4b collapsed the two
        // per-agent bools into one "any participant busy".
        // idle: nothing set.
        assert_eq!(SessionActivity::derive(false, false, false, false), Idle);
        // busy: any participant.
        assert_eq!(SessionActivity::derive(true, false, false, false), Busy);
        // awaiting beats busy (parked question re-opens input mid-turn).
        assert_eq!(SessionActivity::derive(true, true, false, false), AwaitingUser);
        assert_eq!(SessionActivity::derive(false, true, false, false), AwaitingUser);
        // paused beats awaiting + busy (Stop is the commanded state, even for a
        // straggler busy agent about to be interrupted / a parked question).
        assert_eq!(SessionActivity::derive(false, false, false, true), Paused);
        assert_eq!(SessionActivity::derive(true, false, false, true), Paused);
        assert_eq!(SessionActivity::derive(true, true, false, true), Paused);
        // cancelling beats everything, including paused (Stop sets both; the
        // UI shows "Stopping…" until the interrupt settles, then Paused).
        assert_eq!(SessionActivity::derive(true, true, true, false), Cancelling);
        assert_eq!(SessionActivity::derive(false, false, true, false), Cancelling);
        assert_eq!(SessionActivity::derive(true, true, true, true), Cancelling);
    }

    fn activity_state(ev: &SignalingEvent) -> Option<&str> {
        match ev {
            SignalingEvent::SessionActivity { state, .. } => Some(state),
            _ => None,
        }
    }

    /// `rx.recv()` with a deadline. A missing emit IS the regression these tests
    /// exist to catch, and a bare `recv().await` turns it into a hung test
    /// rather than a failing one — the B4b injection run (per-participant edge
    /// check removed) wedged instead of reporting, which is the worst shape a
    /// guard can have. 2s is far above the in-process broadcast latency.
    async fn next_event(
        rx: &mut tokio::sync::broadcast::Receiver<SignalingEvent>,
    ) -> SignalingEvent {
        tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("expected a SessionActivity emit within 2s; none arrived")
            .unwrap()
    }

    /// The meeting work hold holds every wake, and clearing the pause latch —
    /// what Wake, a Send and a Driver resume do — never clears it (B(a)).
    #[test]
    fn the_work_hold_holds_wakes_and_a_pause_release_does_not_clear_it() {
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), SignalingBridge::new());
        assert!(!t.is_work_held() && !t.holds_wakes());
        t.set_work_hold(true);
        assert!(t.is_work_held() && t.holds_wakes());
        t.set_paused(true);
        t.set_paused(false);
        assert!(t.is_work_held(), "a pause release leaves the hold");
        t.set_work_hold(false);
        assert!(!t.holds_wakes());
    }

    /// The last `pause_detail` the tracker put on the wire since the last
    /// drain, if it emitted at all.
    fn last_pause_detail(rx: &mut tokio::sync::broadcast::Receiver<SignalingEvent>) -> Option<Option<String>> {
        let mut last = None;
        while let Ok(ev) = rx.try_recv() {
            if let SignalingEvent::SessionActivity { pause_detail, .. } = ev {
                last = Some(pause_detail);
            }
        }
        last
    }

    /// #216 A4: a paused session reads at rest only when it is: a stray or a
    /// dealt turn in flight reads `turn_in_flight` (and goes on the wire), a
    /// Pause whose stopped runtimes were not seen to exit reads
    /// `exit_unconfirmed` — for that Pause only — and a release or a new
    /// Pause clears the last one's evidence.
    #[test]
    fn a_paused_session_reads_at_rest_only_when_nothing_runs() {
        let bridge = SignalingBridge::new();
        let mut rx = bridge.subscribe();
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), bridge);
        assert_eq!(t.pause_detail(), None, "unpaused");
        let generation = t.latch_pause();
        assert_eq!(last_pause_detail(&mut rx), Some(Some(PAUSE_AT_REST.to_string())));
        let reading = t.pause_reading();
        assert_eq!(reading["paused"], true);
        assert_eq!(reading["pause"], PAUSE_AT_REST);
        assert!(reading["paused_at"].is_string(), "{reading}");
        assert_eq!(reading["turn_in_flight"], false);
        assert!(reading["usage_after_pause"].is_null());

        // A stray: in flight, and said so on the wire.
        t.stray_started("hands", 1);
        assert_eq!(t.pause_detail(), Some(PAUSE_TURN_IN_FLIGHT));
        assert_eq!(last_pause_detail(&mut rx), Some(Some(PAUSE_TURN_IN_FLIGHT.to_string())));
        assert_eq!(t.pause_reading()["turn_in_flight"], true);
        t.stray_ended("hands", 1);
        assert_eq!(last_pause_detail(&mut rx), Some(Some(PAUSE_AT_REST.to_string())));

        // An exit not confirmed — of an older Pause changes nothing.
        t.mark_exit_unconfirmed(generation + 7);
        assert_eq!(t.pause_detail(), Some(PAUSE_AT_REST));
        t.mark_exit_unconfirmed(generation);
        assert_eq!(t.pause_detail(), Some(PAUSE_EXIT_UNCONFIRMED));
        assert_eq!(last_pause_detail(&mut rx), Some(Some(PAUSE_EXIT_UNCONFIRMED.to_string())));
        // A turn in flight says more than an unconfirmed exit.
        t.set_busy_slug("eyes", true);
        assert_eq!(t.pause_detail(), Some(PAUSE_TURN_IN_FLIGHT));
        t.set_busy_slug("eyes", false);
        assert_eq!(t.pause_detail(), Some(PAUSE_EXIT_UNCONFIRMED));

        // A Pause whose own stop is still owed, no turn tracked: stopping —
        // in the readers; the wire's state is `cancelling` and carries none.
        t.begin_pause_stop();
        t.set_busy_slug("hands", true);
        t.set_cancelling(true);
        let owed = t.latch_pause();
        t.set_busy_slug("hands", false);
        assert_eq!(t.pause_detail(), Some(PAUSE_STOPPING));
        assert_eq!(t.pause_reading()["pause"], PAUSE_STOPPING);
        assert_eq!(t.current_with_detail(), (SessionActivity::Cancelling, None));
        t.end_pause_stop(owed);
        assert_eq!(t.current_with_detail(), (SessionActivity::Paused, Some(PAUSE_AT_REST)));
        // A new Pause starts clean.
        t.latch_pause();
        assert_eq!(t.pause_detail(), Some(PAUSE_AT_REST));
        // Released: nothing of a Pause is read.
        t.set_paused(false);
        assert_eq!(last_pause_detail(&mut rx), Some(None));
        let reading = t.pause_reading();
        assert_eq!(reading["paused"], false);
        assert!(reading["pause"].is_null() && reading["paused_at"].is_null(), "{reading}");
    }

    /// #216 A4: a model call is recorded as evidence against the Pause only
    /// while the Pause is in effect — not unpaused, and not while the Pause's
    /// own cancel is still stopping the turn it caught (that turn's calls
    /// were already under way). Released or re-paused, the record goes.
    #[test]
    fn a_model_call_is_evidence_only_while_the_pause_is_in_effect() {
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), SignalingBridge::new());
        assert!(!t.note_usage("hands", "2026-12-15T12:00:00Z".into(), "arrival"), "unpaused");
        // The Stop path's order: a turn in flight, the cancel, then the latch.
        t.set_busy_slug("hands", true);
        t.set_cancelling(true);
        t.set_paused(true);
        assert!(!t.note_usage("hands", "2026-12-15T12:00:01Z".into(), "arrival"), "the cancel's own turn");
        assert!(t.pause_reading()["usage_after_pause"].is_null());
        // The turn ends: the cancel settles by itself.
        t.set_busy_slug("hands", false);
        assert!(t.note_usage("eyes", "2026-12-15T12:00:02Z".into(), "arrival"));
        assert_eq!(
            t.pause_reading()["usage_after_pause"],
            serde_json::json!({"slug": "eyes", "at": "2026-12-15T12:00:02Z", "source": "arrival"})
        );
        t.latch_pause();
        assert!(t.pause_reading()["usage_after_pause"].is_null(), "a new Pause, no old evidence");
        assert!(t.note_usage("hands", "2026-12-15T12:00:03Z".into(), "arrival"));
        t.set_paused(false);
        assert!(t.pause_reading()["usage_after_pause"].is_null(), "released");
    }

    fn tracker(
        session: &str,
        awaiting: Arc<AtomicBool>,
        bridge: Arc<SignalingBridge>,
    ) -> Arc<ActivityTracker> {
        // The two turn slots the deleted `Author` discriminant used to address. Named
        // after the seeded roles, because that is what a real session now
        // carries; these tests exercise the slot mapping, not the names.
        ActivityTracker::new(session, awaiting, bridge, vec!["hands".into(), "eyes".into()])
    }

    fn activity_tuple(ev: &SignalingEvent) -> Option<(&str, bool, bool)> {
        match ev {
            SignalingEvent::SessionActivity {
                state,
                slot0_busy,
                slot1_busy,
                ..
            } => Some((state, *slot0_busy, *slot1_busy)),
            _ => None,
        }
    }

    /// Round 12: a roster of three. The frozen pair names slots 0 and 1; the
    /// third participant's busy edge used to leave the wire unchanged (both
    /// booleans already false) — and on a live session it re-emitted with the
    /// pair unchanged, so the UI never learnt who at slot 2 was working.
    /// `busy_slots` carries every busy slot.
    #[tokio::test]
    async fn a_third_participants_busy_edge_reaches_the_wire() {
        let bridge = SignalingBridge::new();
        let mut rx = bridge.subscribe();
        let awaiting = Arc::new(AtomicBool::new(false));
        let t = ActivityTracker::new(
            "s1",
            awaiting,
            bridge.clone(),
            vec!["hands".into(), "eyes".into(), "hands-2".into()],
        );
        t.set_busy_slug("hands-2", true);
        let ev = next_event(&mut rx).await;
        match &ev {
            SignalingEvent::SessionActivity { state, slot0_busy, slot1_busy, busy_slots, .. } => {
                assert_eq!(state, "busy");
                assert!(!slot0_busy && !slot1_busy, "the pair cannot name slot 2");
                assert_eq!(busy_slots, &vec![2u32], "busy_slots names it");
            }
            other => panic!("expected SessionActivity, got {other:?}"),
        }
        t.set_busy_slug("hands", true);
        match &next_event(&mut rx).await {
            SignalingEvent::SessionActivity { busy_slots, slot0_busy, .. } => {
                assert!(slot0_busy);
                assert_eq!(busy_slots, &vec![0u32, 2u32]);
            }
            other => panic!("expected SessionActivity, got {other:?}"),
        }
    }

    /// A turn's age is counted from here: the same turn marked again keeps its
    /// start and says nothing, a new turn of a participant already marked busy
    /// is told although nothing else changed, and a turn that ended has none.
    #[tokio::test]
    async fn a_turns_start_reaches_the_wire_and_follows_the_turn() {
        let bridge = SignalingBridge::new();
        let mut rx = bridge.subscribe();
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), bridge.clone());
        let turns = |ev: &SignalingEvent| match ev {
            SignalingEvent::SessionActivity { busy_turns, .. } => busy_turns.clone(),
            other => panic!("expected SessionActivity, got {other:?}"),
        };
        t.mark_busy_for_epoch("eyes", 1);
        let first = turns(&next_event(&mut rx).await);
        assert_eq!(first.iter().map(|turn| turn.slot).collect::<Vec<_>>(), [1]);
        assert!(chrono::DateTime::parse_from_rfc3339(&first[0].started_at).is_ok());

        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        t.mark_busy_for_epoch("eyes", 1);
        assert!(rx.try_recv().is_err(), "the same turn");
        assert_eq!(t.busy_turns(), first);

        t.mark_busy_for_epoch("eyes", 2);
        let second = turns(&next_event(&mut rx).await);
        assert!(second[0].started_at > first[0].started_at, "the next turn has its own start");
        assert_eq!(t.busy_turns(), second);

        assert!(!t.clear_busy_for_epoch("eyes", Some(1)), "a late end of the first turn");
        assert_eq!(t.busy_turns(), second);
        assert!(t.clear_busy_for_epoch("eyes", Some(2)));
        assert!(turns(&next_event(&mut rx).await).is_empty() && t.busy_turns().is_empty());
    }

    #[tokio::test]
    async fn tracker_emits_only_on_change() {
        let bridge = SignalingBridge::new();
        let mut rx = bridge.subscribe();
        let awaiting = Arc::new(AtomicBool::new(false));
        let t = tracker("s1", awaiting.clone(), bridge.clone());

        // idle -> busy(brian)
        t.set_busy_slug("hands", true);
        assert_eq!(
            activity_tuple(&next_event(&mut rx).await),
            Some(("busy", true, false))
        );

        // redundant set (brian already busy): nothing changed → no emit.
        t.set_busy_slug("hands", true);
        assert!(rx.try_recv().is_err(), "no emit when nothing changed");

        // busy(brian) -> busy(brian+rain): derived state stays `busy`, but the
        // per-agent flags changed (a broadcast) → MUST re-emit so the UI can show
        // BOTH agents working, not just Brian.
        t.set_busy_slug("eyes", true);
        assert_eq!(
            activity_tuple(&next_event(&mut rx).await),
            Some(("busy", true, true))
        );

        // brian idle, rain still busy: still `busy`, but per-agent changed (a
        // peer hand-off) → re-emit with the new flags so the label follows.
        t.set_busy_slug("hands", false);
        assert_eq!(
            activity_tuple(&next_event(&mut rx).await),
            Some(("busy", false, true))
        );

        // both idle -> idle.
        t.set_busy_slug("eyes", false);
        assert_eq!(activity_state(&next_event(&mut rx).await), Some("idle"));

        // awaiting flips externally -> awaiting_user (after refresh).
        awaiting.store(true, Ordering::Release);
        t.refresh();
        assert_eq!(
            activity_state(&next_event(&mut rx).await),
            Some("awaiting_user")
        );
        awaiting.store(false, Ordering::Release);

        // Cancelling only "sticks" while an agent is busy (the kill is
        // settling). An agent goes busy, Stop sets cancelling (overrides busy),
        // then the agent dies (idle) → cancelling AUTO-CLEARS → Idle.
        t.set_busy_slug("hands", true);
        assert_eq!(activity_state(&next_event(&mut rx).await), Some("busy"));
        t.set_cancelling(true);
        assert_eq!(activity_state(&next_event(&mut rx).await), Some("cancelling"));
        t.set_busy_slug("hands", false);
        assert_eq!(activity_state(&next_event(&mut rx).await), Some("idle"));
    }

    #[tokio::test]
    async fn a_three_participant_handoff_still_emits_per_participant() {
        // B4b: the tracker is no longer two-agent-shaped. `derive` collapses
        // every participant into one `Busy`, so a hand-off produces NO state
        // change — the per-participant edge is the only thing that tells the UI
        // who is working. With a third participant the two-bool version fails
        // twice over: it cannot represent `scout` at all, so a session where
        // only `scout` is mid-turn would read `idle` and unlock the input under
        // a running agent.
        let bridge = SignalingBridge::new();
        let mut rx = bridge.subscribe();
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), bridge.clone());

        t.set_busy_slug("hands", true);
        assert_eq!(
            activity_tuple(&next_event(&mut rx).await),
            Some(("busy", true, false))
        );

        // A third participant joins the turn. Derived state stays `busy` and the
        // wire tuple is UNCHANGED (it carries only brian/rain until B8), but the
        // transition is real and must still emit.
        t.set_busy_slug("scout", true);
        assert_eq!(
            activity_tuple(&next_event(&mut rx).await),
            Some(("busy", true, false)),
            "a third participant's transition emits even though the wire can't name it"
        );

        // The hand-off: brian idles, scout keeps working. Both wire booleans are
        // now false — and the session is STILL busy. This is the assertion the
        // two-bool tracker could not make.
        t.set_busy_slug("hands", false);
        assert_eq!(
            activity_tuple(&next_event(&mut rx).await),
            Some(("busy", false, false)),
            "an unnamed participant still holds the session busy"
        );
        assert_eq!(t.current(), SessionActivity::Busy);
        assert!(t.is_busy_slug("scout"));
        assert!(!t.is_busy_slug("hands"));

        // Redundant set on the third participant: nothing changed → no emit.
        t.set_busy_slug("scout", true);
        assert!(rx.try_recv().is_err(), "no emit when nothing changed");

        // Last participant idles → idle.
        t.set_busy_slug("scout", false);
        assert_eq!(activity_state(&next_event(&mut rx).await), Some("idle"));
    }

    #[tokio::test]
    async fn clearing_an_unregistered_participant_emits_nothing() {
        // `set_busy_slug(x, false)` on a participant that never took a turn inserts a
        // `false` where the last-emitted map holds no key at all. Comparing the
        // maps structurally would emit a spurious transition here; comparing by
        // effective value (absent == false) does not. The two-bool tracker was
        // silent, and so must this be.
        let bridge = SignalingBridge::new();
        let mut rx = bridge.subscribe();
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), bridge.clone());
        t.set_busy_slug("eyes", false);
        assert!(rx.try_recv().is_err(), "clearing an idle participant is not a transition");
        assert_eq!(t.current(), SessionActivity::Idle);
    }

    #[tokio::test]
    async fn transitions_are_persisted_including_flag_only_changes() {
        // The reported-bug sequence, and the reason this table records per-agent
        // flag changes and not just derived-state changes: while `awaiting_user`
        // holds, slot 0 stopping produces NO state change. If that weren't
        // recorded, the newest row would still assert slot0_busy = 1 long after
        // that participant finished, and every query would inherit the stale claim.
        let bridge = SignalingBridge::new();
        let storage = crate::storage::Storage::memory().await.unwrap();
        storage.create_session("s1", "One", None).await.unwrap();
        bridge.set_storage(storage.clone()).await;

        let awaiting = Arc::new(AtomicBool::new(false));
        let t = tracker("s1", awaiting.clone(), bridge.clone());

        t.set_busy_slug("hands", true); // idle -> busy
        awaiting.store(true, Ordering::Release);
        t.refresh(); // busy -> awaiting_user, hands STILL working
        t.set_busy_slug("hands", false); // stays awaiting_user; flags change only

        // The writes are detached (recompute_locked is sync), so let them land.
        for _ in 0..50 {
            if storage.list_activity_events(Some("s1")).await.unwrap().len() >= 3 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let rows = storage.list_activity_events(Some("s1")).await.unwrap();
        let seq: Vec<(String, i64)> = rows
            .iter()
            .rev() // list is newest-first; read it forwards
            .map(|r| (r.state.clone(), r.slot0_busy))
            .collect();
        assert_eq!(
            seq,
            vec![
                ("busy".to_string(), 1),
                ("awaiting_user".to_string(), 1),
                ("awaiting_user".to_string(), 0),
            ],
            "the flag-only transition inside a stable awaiting_user must be recorded"
        );
    }

    #[tokio::test]
    async fn cancelling_set_while_idle_auto_clears() {
        // Defensive: if a cancel is somehow set when no agent is busy, it
        // auto-clears immediately (the kill has nothing to settle) — never a
        // stuck Cancelling that locks the input forever.
        let bridge = SignalingBridge::new();
        let awaiting = Arc::new(AtomicBool::new(false));
        let t = tracker("s1", awaiting, bridge);
        t.set_cancelling(true);
        assert_eq!(t.current(), SessionActivity::Idle);
    }

    #[tokio::test]
    async fn stop_settles_to_paused_not_idle() {
        // The Stop sequence: agents busy → Stop sets cancelling THEN paused
        // (that order — see set_paused's ORDERING note; the latch must be
        // silent while Cancelling holds the state) → both agents go idle →
        // cancelling auto-clears → the session lands in "paused" (input
        // enabled, duo held), NOT "idle".
        let bridge = SignalingBridge::new();
        let mut rx = bridge.subscribe();
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), bridge.clone());
        t.set_busy_slug("hands", true);
        assert_eq!(activity_state(&next_event(&mut rx).await), Some("busy"));
        t.set_cancelling(true);
        t.set_paused(true);
        assert_eq!(activity_state(&next_event(&mut rx).await), Some("cancelling"));
        t.set_busy_slug("hands", false);
        assert_eq!(activity_state(&next_event(&mut rx).await), Some("paused"));
        assert!(t.is_paused());
        // Resume releases the latch → Idle.
        t.set_paused(false);
        assert_eq!(activity_state(&next_event(&mut rx).await), Some("idle"));
        assert!(!t.is_paused());
    }

    #[tokio::test]
    async fn pause_while_idle_latches_immediately() {
        // Stop on an already-idle duo (e.g. between turns): no cancelling to
        // settle — the state flips straight to "paused" and holds until
        // released. Guards the walk-away case landing before any busy flag.
        let bridge = SignalingBridge::new();
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), bridge);
        t.set_paused(true);
        assert_eq!(t.current(), SessionActivity::Paused);
        t.set_paused(false);
        assert_eq!(t.current(), SessionActivity::Idle);
    }

    #[test]
    fn idled_since_cancel_is_false_while_an_agent_never_stops() {
        // The wedged case: Stop fires while HANDS is mid-Bash and the agent
        // never reaches idle, so there is no proof the turn stopped and the
        // SIGKILL must not be skipped.
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), SignalingBridge::new());
        t.set_busy_slug("hands", true);
        t.set_cancelling(true);
        assert!(!t.idled_since_cancel(), "agent never went idle");
    }

    #[test]
    fn idled_since_cancel_flips_once_both_agents_stop() {
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), SignalingBridge::new());
        t.set_busy_slug("hands", true);
        t.set_busy_slug("eyes", true);
        t.set_cancelling(true);
        assert!(!t.idled_since_cancel());
        t.set_busy_slug("hands", false);
        assert!(!t.idled_since_cancel(), "one agent idle is not both");
        t.set_busy_slug("eyes", false);
        assert!(t.idled_since_cancel(), "both idle = the interrupt landed");
    }

    #[test]
    fn idled_since_cancel_survives_the_agent_going_busy_again() {
        // Interrupt honored, then the user's message starts a fresh turn. Busy
        // again at the deadline, but the earlier idle is the proof that lets
        // the supersede branch protect that new turn.
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), SignalingBridge::new());
        t.set_busy_slug("hands", true);
        t.set_cancelling(true);
        t.set_busy_slug("hands", false);
        t.set_busy_slug("hands", true);
        assert!(t.idled_since_cancel());
    }

    #[test]
    fn a_new_cancel_clears_the_previous_cancels_proof() {
        // Otherwise an earlier cancel's idle would let the NEXT cancel skip its
        // SIGKILL against an agent that never stopped.
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), SignalingBridge::new());
        t.set_cancelling(true);
        assert!(t.idled_since_cancel(), "starts idle");
        t.set_busy_slug("hands", true);
        t.set_cancelling(false);
        t.set_cancelling(true);
        assert!(!t.idled_since_cancel(), "a fresh cancel starts with no proof");
    }

    #[tokio::test]
    async fn await_both_idle_true_when_already_idle() {
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), SignalingBridge::new());
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(500);
        assert!(t.await_both_idle(deadline).await);
    }

    #[tokio::test]
    async fn await_both_idle_false_when_busy_past_deadline() {
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), SignalingBridge::new());
        t.set_busy_slug("hands", true);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(120);
        assert!(!t.await_both_idle(deadline).await);
    }

    #[tokio::test]
    async fn await_both_idle_true_once_agent_goes_idle() {
        // The realistic interrupt case: an agent is busy when cancel fires, then
        // the interrupt's `result` event flips it idle within the window.
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), SignalingBridge::new());
        t.set_busy_slug("hands", true);
        let t2 = Arc::clone(&t);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            t2.set_busy_slug("hands", false);
        });
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(1000);
        assert!(t.await_both_idle(deadline).await);
    }

    #[tokio::test]
    async fn await_turn_started_is_false_when_the_ring_never_deals() {
        // The arming half's whole job: a broadcast marks nobody busy, so if the
        // ring never deals the turn nothing ever flips. Reported as its own
        // outcome (`NeverStarted`), not as a timeout.
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), SignalingBridge::new());
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(120);
        assert!(!t.await_turn_started(deadline).await);
    }

    #[tokio::test]
    async fn await_turn_started_sees_the_busy_edge() {
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), SignalingBridge::new());
        let t2 = Arc::clone(&t);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
            t2.set_busy_slug("hands", true);
        });
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(2000);
        assert!(t.await_turn_started(deadline).await);
    }

    /// **The fixture that separates "a turn ended" from "the lap ended".**
    ///
    /// `hand_turn_to` clears the previous holder at turn end and marks the next
    /// one later, so a two-participant lap reads busy → idle → busy. A waiter
    /// that returns on the first idle poll — which is what `await_both_idle`
    /// does, correctly, for the cancel escalation — stops in that gap and the
    /// caller tears the session down on top of the participant whose turn is
    /// about to start. That is the D15 epilogue bug one turn later.
    ///
    /// A busy → idle fixture cannot tell the two semantics apart: both return
    /// true, both look right. Only a fixture with a gap INSIDE it can, which is
    /// the CL's rule about aggregate-vs-point-in-time fixtures in its other
    /// clothes.
    #[tokio::test]
    async fn the_handover_gap_is_not_a_lap_end() {
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), SignalingBridge::new());
        let quiet = std::time::Duration::from_millis(300);
        let gap = std::time::Duration::from_millis(100);

        t.set_busy_slug("hands", true);
        let t2 = Arc::clone(&t);
        let driver = tokio::spawn(async move {
            // Participant 1 finishes.
            tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            t2.set_busy_slug("hands", false);
            // The handover gap — shorter than `quiet`, and the ring is mid-lap.
            tokio::time::sleep(gap).await;
            // Participant 2 is dealt, takes its turn, finishes. The lap ends
            // here, and only here.
            t2.set_busy_slug("eyes", true);
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            t2.set_busy_slug("eyes", false);
        });

        let started = tokio::time::Instant::now();
        let deadline = started + std::time::Duration::from_secs(5);
        assert!(t.await_lap_end(deadline, quiet).await, "the lap does end");
        let elapsed = started.elapsed();
        driver.await.unwrap();

        // Returning in the gap would land at ~180ms. The earliest honest answer
        // is p1 (80) + gap (100) + p2 (120) + quiet (300) = 600ms.
        assert!(
            elapsed >= std::time::Duration::from_millis(500),
            "returned after {elapsed:?} — that is inside the handover gap, before \
             the second participant had its turn"
        );
    }

    #[tokio::test]
    async fn a_refilled_halt_slot_ends_the_lap_even_with_a_straggler_busy() {
        // Every stop fills the halt slot, and `derive` ranks awaiting above busy
        // — so an all-pass yield / consensus / declared recap ends the wait
        // immediately, without paying the quiet window, even if a participant is
        // still marked busy on its way out.
        let awaiting = Arc::new(AtomicBool::new(false));
        let t = tracker("s1", awaiting.clone(), SignalingBridge::new());
        t.set_busy_slug("hands", true);
        awaiting.store(true, Ordering::Release);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(120);
        assert!(
            t.await_lap_end(deadline, ActivityTracker::LAP_QUIET_WINDOW)
                .await,
            "a refilled halt slot is the lap's end, whatever the busy map says"
        );
    }

    #[tokio::test]
    async fn await_lap_end_is_false_while_a_turn_runs_past_the_deadline() {
        let t = tracker("s1", Arc::new(AtomicBool::new(false)), SignalingBridge::new());
        t.set_busy_slug("hands", true);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(150);
        assert!(
            !t.await_lap_end(deadline, ActivityTracker::LAP_QUIET_WINDOW)
                .await
        );
    }
}
