//! The session meeting: one voice meeting per session, outside the turn ring.
//!
//! Slice 1 (plan `s-fcf14763`): the work hold (this file + [`store`]), the
//! meeting's own Codex process and research tools (later modules), and the
//! dialog. Everything that mutates a session's meeting goes through ONE
//! serialized owner, [`MeetingSlot`], and is written to disk before it is
//! reported (EYES-2 68a5d6bc): an atomic rename protects the file's bytes, not
//! a read-modify-write raced by two callbacks.

pub mod caption;
pub mod diag;
pub mod external;
pub mod github;
pub mod history;
pub mod notes;
pub mod patch;
pub mod prompts;
pub mod runtime;
pub mod store;
pub mod tools;
pub mod web;

use anyhow::Result;
use serde::Serialize;
use specta::Type;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// The hold as the UI and the Driver see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct HoldView {
    pub active: bool,
    pub since: Option<String>,
    /// Why the stored state could not be read. While set, work stays held
    /// until Resume work writes a fresh state.
    pub state_error: Option<String>,
}

/// One session's meeting, behind its own lock.
pub struct MeetingSlot {
    pub(crate) inner: tokio::sync::Mutex<MeetingInner>,
    /// The newest run ever started here (0 = none). A run's pump persists
    /// transcript rows only while it is still the latest: a stale run's late
    /// events never reach the record (EYES-2 68a5d6bc).
    pub(crate) latest_run: std::sync::atomic::AtomicU64,
    /// The run the dialog is showing (0 = none). Events are emitted only for
    /// it; End clears it after the pump has flushed.
    pub(crate) live_run: std::sync::atomic::AtomicU64,
    /// Serializes the session's run creation and retirement (EYES-2
    /// 2b389712): a replacement Start waits until an earlier run has fully
    /// stopped and flushed. Taken before `inner`, never while holding it.
    pub(crate) lifecycle: tokio::sync::Mutex<()>,
    /// The newest Start request not yet ended (its attempt id). Only it may
    /// start; a start in progress is abandoned the moment it stops being the
    /// claim.
    pub(crate) claim: tokio::sync::watch::Sender<Option<String>>,
    /// Serializes the meeting-notes draft file and its save (slice 1b G): a
    /// new draft, a save and a discard never interleave, so a double click
    /// saves once and a save never buries a newer draft.
    pub(crate) notes: Arc<tokio::sync::Mutex<()>>,
}

/// The in-memory source of truth for one session's meeting.
pub struct MeetingInner {
    pub state: store::MeetingState,
    /// Set when the file existed but could not be read. The state then holds
    /// (fail closed) and the next successful write replaces it, keeping the
    /// unreadable bytes beside it for inspection.
    pub state_error: Option<String>,
    /// The meeting's live run, if one is starting, connected or ending.
    pub run: Option<runtime::ActiveRun>,
}

impl MeetingInner {
    fn load(data_dir: &std::path::Path, session_id: &str) -> Self {
        match store::load(data_dir, session_id) {
            store::Loaded::Missing => Self { state: store::MeetingState::fresh(), state_error: None, run: None },
            store::Loaded::Valid(state) => Self { state, state_error: None, run: None },
            store::Loaded::Unreadable(why) => {
                let mut state = store::MeetingState::fresh();
                state.hold.active = true;
                Self { state, state_error: Some(why), run: None }
            }
        }
    }

    pub fn hold_view(&self) -> HoldView {
        HoldView {
            active: self.state.hold.active,
            since: self.state.hold.since.clone(),
            state_error: self.state_error.clone(),
        }
    }
}

/// A paused meeting idle this long is ended (its transcript stays).
pub const PAUSED_IDLE_LIMIT: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// How long one research turn may run before it is stopped and the voice is
/// told it could not check (slice 1b E2, EYES-2 7dcc0029).
pub const RESEARCH_BOUND: std::time::Duration = std::time::Duration::from_secs(180);
/// How long a DEEP research turn may run (build 1: the user picks Quick or
/// Deep answers in the dialog).
pub const DEEP_RESEARCH_BOUND: std::time::Duration = std::time::Duration::from_secs(600);

/// How long a meeting's orientation may run before it is stopped and the
/// meeting continues with what it found (slice 1b F1; the user accepted 1–2
/// minutes of preparation at Start).
pub const ORIENT_BOUND: std::time::Duration = std::time::Duration::from_secs(240);

/// How long a stopped research turn has to be SEEN completing after its
/// interrupt before the meeting is ended instead (EYES-2 67b4d900).
pub const RESEARCH_STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Every session's meeting owner.
pub struct MeetingRegistry {
    data_dir: PathBuf,
    slots: std::sync::Mutex<HashMap<String, Arc<MeetingSlot>>>,
    /// How long a hold change waits for a live ring (tests shorten it).
    delivery_timeout: std::time::Duration,
    /// How long a paused meeting may stay idle before it is ended (tests
    /// shorten it).
    pub(crate) idle: std::time::Duration,
    /// How long a research turn may run ([`RESEARCH_BOUND`]; tests shorten it).
    pub(crate) research_bound: std::time::Duration,
    /// How long a Deep research turn may run ([`DEEP_RESEARCH_BOUND`]).
    pub(crate) deep_bound: std::time::Duration,
    /// [`RESEARCH_STOP_WAIT`] (tests shorten it).
    pub(crate) research_stop_wait: std::time::Duration,
    /// [`ORIENT_BOUND`] (tests shorten it).
    pub(crate) orient_bound: std::time::Duration,
}

impl MeetingRegistry {
    /// The sessions with a meeting starting or live.
    pub(crate) fn starting_or_live(&self) -> Vec<String> {
        self.slots.lock().unwrap_or_else(|e|e.into_inner()).iter().filter(|(_, slot)|
            slot.live_run.load(std::sync::atomic::Ordering::Acquire) != 0 || slot.claim.borrow().is_some()
        ).map(|(session, _)| session.clone()).collect()
    }
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            slots: std::sync::Mutex::new(HashMap::new()),
            delivery_timeout: crate::signaling::WORK_HOLD_DELIVERY_TIMEOUT,
            idle: PAUSED_IDLE_LIMIT,
            research_bound: RESEARCH_BOUND,
            deep_bound: DEEP_RESEARCH_BOUND,
            research_stop_wait: RESEARCH_STOP_WAIT,
            orient_bound: ORIENT_BOUND,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_delivery_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.delivery_timeout = timeout;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_idle(mut self, idle: std::time::Duration) -> Self {
        self.idle = idle;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_research_bound(mut self, bound: std::time::Duration) -> Self {
        self.research_bound = bound;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_orient_bound(mut self, bound: std::time::Duration) -> Self {
        self.orient_bound = bound;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_research_stop_wait(mut self, wait: std::time::Duration) -> Self {
        self.research_stop_wait = wait;
        self
    }

    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    /// The session's slot, loading its state on first use. The id is
    /// validated by the store before any path is built from it.
    pub fn slot(&self, session_id: &str) -> Result<Arc<MeetingSlot>> {
        store::meeting_dir(&self.data_dir, session_id)?;
        let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(slot) = slots.get(session_id) {
            return Ok(Arc::clone(slot));
        }
        let slot = Arc::new(MeetingSlot {
            inner: tokio::sync::Mutex::new(MeetingInner::load(&self.data_dir, session_id)),
            latest_run: std::sync::atomic::AtomicU64::new(0),
            live_run: std::sync::atomic::AtomicU64::new(0),
            lifecycle: tokio::sync::Mutex::new(()),
            claim: tokio::sync::watch::Sender::new(None),
            notes: Arc::new(tokio::sync::Mutex::new(())),
        });
        slots.insert(session_id.to_string(), Arc::clone(&slot));
        Ok(slot)
    }

    pub async fn hold_view(&self, session_id: &str) -> Result<HoldView> {
        let slot = self.slot(session_id)?;
        let inner = slot.inner.lock().await;
        Ok(inner.hold_view())
    }

    /// Turn the work hold on or off, write-through, WITHOUT telling a live
    /// session (tests and the store's own seam). The app uses
    /// [`set_hold_live`](Self::set_hold_live).
    pub async fn set_hold(&self, session_id: &str, on: bool, by: &str) -> Result<HoldView> {
        let slot = self.slot(session_id)?;
        let mut inner = slot.inner.lock().await;
        write_hold(&self.data_dir, session_id, &mut inner, on, by)
    }

    /// The hold change end to end, under ONE lock (EYES-2 b211990a): persist,
    /// then apply to the live session (tracker latch, ring command, deferred
    /// temporary halt). Holding the session's meeting lock across the
    /// publication means two changes reach the tracker and the ring in the
    /// order they were written — a stale release cannot land after a newer
    /// hold. On a write error nothing is published. The delivery says whether
    /// the ring took the command; the caller reports anything but delivered.
    pub async fn set_hold_live(
        &self,
        bridge: &Arc<crate::signaling::SignalingBridge>,
        session_id: &str,
        on: bool,
        by: &str,
    ) -> Result<(HoldView, crate::signaling::WorkHoldDelivery)> {
        let slot = self.slot(session_id)?;
        let mut inner = slot.inner.lock().await;
        let view = write_hold(&self.data_dir, session_id, &mut inner, on, by)?;
        let delivery = bridge.set_work_hold_within(session_id, on, self.delivery_timeout).await;
        drop(inner);
        Ok((view, delivery))
    }
}

/// Persist a hold change into `inner` (the caller holds the slot lock). On a
/// write error neither the file nor `inner` changed.
fn write_hold(
    data_dir: &std::path::Path,
    session_id: &str,
    inner: &mut MeetingInner,
    on: bool,
    by: &str,
) -> Result<HoldView> {
    let mut next = inner.state.clone();
    next.version = store::STATE_VERSION;
    if on {
        if !next.hold.active || next.hold.since.is_none() {
            next.hold.since = Some(crate::storage::now_utc());
        }
        next.hold.active = true;
        next.hold.by = Some(by.to_string());
    } else {
        next.hold = store::HoldState::default();
    }
    if inner.state_error.is_some() {
        keep_unreadable_copy(data_dir, session_id);
    }
    store::save(data_dir, session_id, &next)?;
    inner.state = next;
    inner.state_error = None;
    Ok(inner.hold_view())
}

/// Before the first write over a state file that could not be read, copy the
/// unreadable bytes aside (`state.json.unreadable-<stamp>`) so the replace
/// does not destroy the evidence. A COPY, not a rename: if the write after it
/// fails, the unreadable file must still be there to keep the hold on.
/// Best effort.
fn keep_unreadable_copy(data_dir: &std::path::Path, session_id: &str) {
    if let Ok(path) = store::state_path(data_dir, session_id) {
        if path.is_file() {
            let stamp = crate::storage::now_utc().replace([':', '.'], "-");
            let _ = std::fs::copy(&path, path.with_file_name(format!("state.json.unreadable-{stamp}")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_hold_is_written_before_it_is_reported_and_survives_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        let reg = MeetingRegistry::new(dir.path().to_path_buf());
        assert!(!reg.hold_view("s-1").await.unwrap().active);
        let on = reg.set_hold("s-1", true, "user").await.unwrap();
        assert!(on.active && on.since.is_some());
        assert_eq!(store::hold_seed(dir.path(), "s-1"), store::HoldSeed::Held);
        // A fresh registry (an app restart) reads the same hold.
        let again = MeetingRegistry::new(dir.path().to_path_buf());
        assert!(again.hold_view("s-1").await.unwrap().active);
        let off = again.set_hold("s-1", false, "user").await.unwrap();
        assert!(!off.active);
        assert_eq!(store::hold_seed(dir.path(), "s-1"), store::HoldSeed::NotHeld);
    }

    /// Unreadable state is held, says why, and only a successful write (the
    /// Resume) clears it — keeping the unreadable bytes beside the new file.
    #[tokio::test]
    async fn unreadable_state_holds_until_a_write_replaces_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = store::state_path(dir.path(), "s-2").unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{torn").unwrap();
        let reg = MeetingRegistry::new(dir.path().to_path_buf());
        let view = reg.hold_view("s-2").await.unwrap();
        assert!(view.active && view.state_error.is_some(), "{view:?}");
        let resumed = reg.set_hold("s-2", false, "user").await.unwrap();
        assert!(!resumed.active && resumed.state_error.is_none());
        assert_eq!(store::hold_seed(dir.path(), "s-2"), store::HoldSeed::NotHeld);
        let kept = std::fs::read_dir(path.parent().unwrap()).unwrap()
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.starts_with("state.json.unreadable-")).count();
        assert_eq!(kept, 1, "the unreadable bytes are kept, not destroyed");
    }

    /// A failed write changes nothing in memory (EYES-2 68a5d6bc): the hold
    /// stays as it was and the caller is told.
    #[tokio::test]
    async fn a_failed_write_leaves_the_hold_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let reg = MeetingRegistry::new(dir.path().to_path_buf());
        reg.set_hold("s-3", true, "user").await.unwrap();
        // Make the meeting dir unwritable by replacing it with a file.
        let mdir = store::meeting_dir(dir.path(), "s-3").unwrap();
        std::fs::remove_dir_all(&mdir).unwrap();
        std::fs::write(&mdir, b"not a dir").unwrap();
        assert!(reg.set_hold("s-3", false, "user").await.is_err());
        assert!(reg.hold_view("s-3").await.unwrap().active, "memory still says held");
    }

    fn live_session(bridge: &Arc<crate::signaling::SignalingBridge>) -> Arc<crate::core::ActivityTracker> {
        crate::core::ActivityTracker::new(
            "s-live",
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            Arc::clone(bridge),
            vec!["hands".into()],
        )
    }

    /// EYES-2 b211990a: the whole change — file, tracker, ring command — runs
    /// under the session's meeting lock, so concurrent Start/Resume calls
    /// publish in the order they were written: at the end the tracker, the
    /// registry, the disk AND the last command the ring received all agree.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_hold_changes_reach_the_tracker_and_ring_in_write_order() {
        use crate::core::sequencer::SequencerCommand;
        let dir = tempfile::tempdir().unwrap();
        let bridge = crate::signaling::SignalingBridge::new();
        let tracker = live_session(&bridge);
        bridge.register_session_activity("s-live".into(), Arc::downgrade(&tracker)).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(256);
        bridge.register_session_sequencer("s-live".into(), tx).await;
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let mut tasks = Vec::new();
        for i in 0..24 {
            let (reg, bridge) = (Arc::clone(&reg), Arc::clone(&bridge));
            tasks.push(tokio::spawn(async move {
                reg.set_hold_live(&bridge, "s-live", i % 3 != 0, "user").await.unwrap().1
            }));
        }
        for t in tasks {
            assert_eq!(t.await.unwrap(), crate::signaling::WorkHoldDelivery::Delivered);
        }
        let mut last = None;
        while let Ok(cmd) = rx.try_recv() {
            if let SequencerCommand::WorkHold { on } = cmd { last = Some(on); }
        }
        let memory = reg.hold_view("s-live").await.unwrap().active;
        assert_eq!(store::hold_seed(dir.path(), "s-live").held(), memory, "disk");
        assert_eq!(tracker.is_work_held(), memory, "tracker");
        assert_eq!(last, Some(memory), "the ring's last command");
    }

    /// A ring that cannot take the command does not lose the hold state: the
    /// tracker (authoritative) carries it, and the caller is told — a full
    /// channel times out, a closed one reports closed, no ring reports none.
    #[tokio::test]
    async fn an_undelivered_hold_change_is_reported_and_the_tracker_still_carries_it() {
        use crate::signaling::WorkHoldDelivery as D;
        let dir = tempfile::tempdir().unwrap();
        let bridge = crate::signaling::SignalingBridge::new();
        let tracker = live_session(&bridge);
        bridge.register_session_activity("s-live".into(), Arc::downgrade(&tracker)).await;
        let reg = MeetingRegistry::new(dir.path().to_path_buf()).with_delivery_timeout(std::time::Duration::from_millis(50));
        assert_eq!(reg.set_hold_live(&bridge, "s-live", true, "user").await.unwrap().1, D::NoRing);
        assert!(tracker.is_work_held());
        // A full channel: one slot, already taken, nobody reading.
        let (tx, _rx_full) = tokio::sync::mpsc::channel(1);
        tx.try_send(crate::core::sequencer::SequencerCommand::Pause).unwrap();
        bridge.register_session_sequencer("s-live".into(), tx).await;
        assert_eq!(reg.set_hold_live(&bridge, "s-live", false, "user").await.unwrap().1, D::TimedOut);
        assert!(!tracker.is_work_held(), "the release applies through the tracker");
        assert!(!store::hold_seed(dir.path(), "s-live").held(), "and on disk");
        // A closed channel: the ring is ending.
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        drop(rx);
        bridge.register_session_sequencer("s-live".into(), tx).await;
        assert_eq!(reg.set_hold_live(&bridge, "s-live", true, "user").await.unwrap().1, D::Closed);
        assert!(tracker.is_work_held());
    }

    /// Concurrent writers are serialized: N toggles from N tasks leave the file
    /// and memory agreeing, whatever the interleaving.
    #[tokio::test]
    async fn concurrent_hold_changes_are_serialized() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Arc::new(MeetingRegistry::new(dir.path().to_path_buf()));
        let mut tasks = Vec::new();
        for i in 0..16 {
            let reg = Arc::clone(&reg);
            tasks.push(tokio::spawn(async move { reg.set_hold("s-4", i % 2 == 0, "user").await.unwrap() }));
        }
        for t in tasks { t.await.unwrap(); }
        let memory = reg.hold_view("s-4").await.unwrap().active;
        let disk = store::hold_seed(dir.path(), "s-4").held();
        assert_eq!(memory, disk);
    }
}
