//! A classic session's Pause, kept in the database while the app runs so a
//! relaunch can honour it (#199; the row is `session_pauses`, migration
//! 0120). The live activity tracker stays the authority: the row is written
//! AFTER the Pause's interrupt is under way, so a slow or busy database
//! delays only the record, never the stop (#216, EYES 8ab2bcc6).
//!
//! **Why a book beside the row.** The write comes late, and a release (the
//! user's Send, Resume, a controller's resume, a staged answer) can land
//! between the latch and the write — or a second Pause after that release.
//! Each release bumps the session's `releases` count under the same lock the
//! writes take, and a write is made only while the count is the one its
//! Pause read at the latch: a write for a Pause that was released since is
//! dropped, whatever became of the runtime it was taken on (a respawn swaps
//! the tracker, so the tracker alone cannot say). The release deletes the
//! row only when one was written (`recorded`), so an ordinary Send costs no
//! database write.

use std::collections::HashMap;
use std::sync::Arc;

use crate::core::activity::{ActivityTracker, PAUSE_STOPPING};
use crate::storage::{PausedBy, Storage};

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct Book {
    /// How many times this session's Pause was released in this process.
    releases: u64,
    /// A row for the current Pause is in the database.
    recorded: bool,
}

/// What a Pause read at its latch, to write its record with later.
#[derive(Clone)]
pub(crate) struct PauseStamp {
    releases: u64,
    generation: u64,
    activity: Arc<ActivityTracker>,
}

impl std::fmt::Debug for PauseStamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PauseStamp").field("releases", &self.releases).field("generation", &self.generation).finish()
    }
}

/// The outcome of a write, for the caller's notice.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RecordOutcome {
    Recorded,
    /// Released (or replaced by a newer Pause) before the write: nothing to keep.
    Superseded,
    /// The database refused: the Pause holds in memory only.
    Failed(String),
}

/// What a session was told when its Pause could not be stored.
pub(crate) const PAUSE_NOT_STORED_NOTICE: &str = "[System: This Pause is kept in memory only: bot-hq could \
     not store it, so it will not survive a relaunch of the app (an install, a quit or a crash would start \
     the session again). It holds as usual until Resume.]";

#[derive(Default)]
pub(crate) struct PauseRecords {
    /// Serializes the writes and the releases' deletes, so a check and the
    /// write it allows cannot be split by a release.
    serial: tokio::sync::Mutex<()>,
    book: std::sync::Mutex<HashMap<String, Book>>,
}

impl PauseRecords {
    fn book(&self) -> std::sync::MutexGuard<'_, HashMap<String, Book>> {
        self.book.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Read at the latch, under the sessions lock the releases also hold.
    pub(crate) fn stamp(&self, session_id: &str, generation: u64, activity: &Arc<ActivityTracker>) -> PauseStamp {
        let releases = self.book().get(session_id).map_or(0, |b| b.releases);
        PauseStamp { releases, generation, activity: Arc::clone(activity) }
    }

    fn current(&self, session_id: &str, stamp: &PauseStamp) -> bool {
        self.book().get(session_id).map_or(0, |b| b.releases) == stamp.releases
            && stamp.activity.is_paused()
            && stamp.activity.pause_generation() == stamp.generation
    }

    /// Write the Pause of `stamp`, unless it was released or replaced since.
    pub(crate) async fn record(&self, storage: &Storage, session_id: &str, stamp: &PauseStamp, by: &PausedBy) -> RecordOutcome {
        let _serial = self.serial.lock().await;
        if !self.current(session_id, stamp) {
            return RecordOutcome::Superseded;
        }
        let state = stamp.activity.pause_detail().unwrap_or(PAUSE_STOPPING);
        match storage.record_pause(session_id, by, state).await {
            Ok(()) => {
                self.book().entry(session_id.to_string()).or_default().recorded = true;
                RecordOutcome::Recorded
            }
            Err(e) => {
                tracing::warn!(session_id, error = %e, "pause: the Pause could not be stored; it holds in memory only");
                RecordOutcome::Failed(e.to_string())
            }
        }
    }

    /// Refresh the stored reading once the Pause's stop has settled. Nothing
    /// when the Pause was released or replaced, or was never stored.
    pub(crate) async fn refresh(&self, storage: &Storage, session_id: &str, stamp: &PauseStamp) {
        let _serial = self.serial.lock().await;
        if !self.current(session_id, stamp) || !self.book().get(session_id).is_some_and(|b| b.recorded) {
            return;
        }
        let state = stamp.activity.pause_detail().unwrap_or(PAUSE_STOPPING);
        if let Err(e) = storage.set_pause_state(session_id, state).await {
            tracing::warn!(session_id, error = %e, "pause: the stored reading could not be refreshed");
        }
    }

    /// A release of the session's Pause, called under the sessions lock with
    /// the latch lowered: every later write of an earlier Pause is dropped,
    /// and a stored row is deleted. A failed delete keeps `recorded`, so the
    /// next release tries again.
    pub(crate) async fn release(&self, storage: &Storage, session_id: &str) {
        let _serial = self.serial.lock().await;
        let recorded = {
            let mut book = self.book();
            let entry = book.entry(session_id.to_string()).or_default();
            entry.releases += 1;
            entry.recorded
        };
        if !recorded {
            return;
        }
        match storage.clear_pause(session_id).await {
            Ok(_) => {
                if let Some(entry) = self.book().get_mut(session_id) {
                    entry.recorded = false;
                }
            }
            Err(e) => tracing::warn!(session_id, error = %e, "pause: the stored Pause could not be cleared"),
        }
    }

    #[cfg(test)]
    pub(crate) fn is_recorded(&self, session_id: &str) -> bool {
        self.book().get(session_id).is_some_and(|b| b.recorded)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn fixture() -> (Storage, Arc<ActivityTracker>, PauseRecords) {
        let storage = Storage::memory().await.unwrap();
        storage.create_session("s1", "t", None).await.unwrap();
        let tracker = ActivityTracker::new(
            "pause-record-fixture",
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
            crate::signaling::SignalingBridge::new(),
            vec!["hands".into()],
        );
        (storage, tracker, PauseRecords::default())
    }

    #[tokio::test]
    async fn a_pause_is_written_and_its_release_deletes_it() {
        let (storage, activity, records) = fixture().await;
        let stamp = records.stamp("s1", activity.latch_pause(), &activity);
        assert_eq!(records.record(&storage, "s1", &stamp, &PausedBy::User).await, RecordOutcome::Recorded);
        assert!(storage.pause_of("s1").await.unwrap().is_some());
        activity.set_paused(false);
        records.release(&storage, "s1").await;
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
        assert!(!records.is_recorded("s1"));
    }

    /// The write comes after the interrupt; a release that lands first wins,
    /// even when the session came back on a fresh tracker that never paused.
    #[tokio::test]
    async fn a_write_after_its_release_is_dropped() {
        let (storage, activity, records) = fixture().await;
        let stamp = records.stamp("s1", activity.latch_pause(), &activity);
        // The resume respawned the session: the old tracker still reads paused.
        records.release(&storage, "s1").await;
        assert_eq!(records.record(&storage, "s1", &stamp, &PausedBy::User).await, RecordOutcome::Superseded);
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
    }

    /// Pause, Resume, Pause, with both writes late: only the second Pause is
    /// kept, with its own time.
    #[tokio::test]
    async fn repeated_pause_and_resume_keeps_only_the_standing_pause() {
        let (storage, activity, records) = fixture().await;
        let first = records.stamp("s1", activity.latch_pause(), &activity);
        activity.set_paused(false);
        records.release(&storage, "s1").await;
        let second = records.stamp("s1", activity.latch_pause(), &activity);
        assert_eq!(records.record(&storage, "s1", &first, &PausedBy::User).await, RecordOutcome::Superseded);
        let ctl = PausedBy::Controller { session: "c1".into(), slug: "driver".into() };
        assert_eq!(records.record(&storage, "s1", &second, &ctl).await, RecordOutcome::Recorded);
        assert_eq!(storage.pause_of("s1").await.unwrap().unwrap().paused_by, crate::storage::PAUSED_BY_CONTROLLER);
        // A second press while still paused replaces the latch's generation:
        // the older stamp's late write is dropped, the row stands.
        let third = records.stamp("s1", activity.latch_pause(), &activity);
        assert_eq!(records.record(&storage, "s1", &second, &PausedBy::User).await, RecordOutcome::Superseded);
        assert_eq!(records.record(&storage, "s1", &third, &PausedBy::User).await, RecordOutcome::Recorded);
        assert_eq!(storage.pause_of("s1").await.unwrap().unwrap().paused_by, crate::storage::PAUSED_BY_CONTROLLER);
        activity.set_paused(false);
        records.release(&storage, "s1").await;
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_refused_write_is_reported_and_leaves_nothing_to_delete() {
        let (storage, activity, records) = fixture().await;
        storage.close_session("s1", false).await.unwrap();
        let stamp = records.stamp("s1", activity.latch_pause(), &activity);
        assert!(matches!(records.record(&storage, "s1", &stamp, &PausedBy::User).await, RecordOutcome::Failed(_)));
        assert!(!records.is_recorded("s1"));
    }

    #[tokio::test]
    async fn the_reading_is_refreshed_only_for_the_standing_stored_pause() {
        let (storage, activity, records) = fixture().await;
        let stamp = records.stamp("s1", activity.latch_pause(), &activity);
        // Not stored yet: nothing to refresh.
        records.refresh(&storage, "s1", &stamp).await;
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
        records.record(&storage, "s1", &stamp, &PausedBy::User).await;
        storage.set_pause_state("s1", "turn_in_flight").await.unwrap();
        records.refresh(&storage, "s1", &stamp).await;
        let state = storage.pause_of("s1").await.unwrap().unwrap().state;
        assert_eq!(Some(state.as_str()), activity.pause_detail());
    }
}
