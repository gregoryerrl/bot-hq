//! A classic session's Pause, kept in the database while the app runs so a
//! relaunch can honour it (#199; the row is `session_pauses`, migration
//! 0120). The live activity tracker stays the authority: the row is written
//! AFTER the Pause's interrupt is under way, so a slow or busy database
//! delays only the record, never the stop (#216, EYES 8ab2bcc6).
//!
//! **Why a book beside the row.** The write comes late, and a release (the
//! user's Send, Resume, a controller's resume, a staged answer) can land
//! between the latch and the write — or a second Pause after that release.
//! A release bumps the session's `releases` count at once, under the
//! sessions lock that lowers the latch, and a write is made only while the
//! count is the one its Pause read at the latch: a write for a Pause that
//! was released since is dropped, whatever became of the runtime it was
//! taken on (a respawn swaps the tracker, so the tracker alone cannot say).
//!
//! **The release's delete waits for nothing held** (EYES 581d89c4). Under
//! the sessions lock a release only marks the row's delete owed
//! ([`PauseRecords::release_now`], no await); the delete itself
//! ([`PauseRecords::settle`]) runs after that lock is dropped, under the
//! session's own serial lock, which the writes take too. Whichever comes
//! first settles it: a newer Pause's write replaces an owed row whole, and
//! a delete finding nothing owed does nothing.
//!
//! **An uncertain write counts as stored** (EYES 9dd81325). A row is marked
//! possibly stored BEFORE its insert is awaited, so an insert that committed
//! and then reported an error — or whose future was dropped — is still
//! deleted by the next release. A delete that fails stays owed and is tried
//! again by the next release or write; the caller says so, because a
//! relaunch before then brings the Pause back (the session comes back
//! paused, never running unasked). An ordinary Send of a session never
//! paused in this process costs no database write.

use std::collections::HashMap;
use std::sync::Arc;

use crate::core::activity::{ActivityTracker, PAUSE_STOPPING};
use crate::storage::{PausedBy, Storage};

#[derive(Default, Clone, Debug)]
struct Book {
    /// How many times this session's Pause was released in this process.
    releases: u64,
    /// A row may be in the database (a write was attempted, or a boot found one).
    maybe_stored: bool,
    /// A release asked for the row's delete and it has not succeeded yet.
    delete_owed: bool,
    /// The session's own serial lock: its writes and deletes, one at a time.
    serial: Arc<tokio::sync::Mutex<()>>,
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

/// What a session was told when its released Pause could not be deleted.
pub(crate) const PAUSE_NOT_CLEARED_NOTICE: &str = "[System: The session is resumed, but bot-hq could not \
     delete the stored Pause: a relaunch of the app before it is deleted would bring the session back paused \
     (Resume releases it again). bot-hq tries again at the next Send or Resume.]";

#[derive(Default)]
pub(crate) struct PauseRecords {
    book: std::sync::Mutex<HashMap<String, Book>>,
}

impl PauseRecords {
    fn book(&self) -> std::sync::MutexGuard<'_, HashMap<String, Book>> {
        self.book.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn serial(&self, session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(&self.book().entry(session_id.to_string()).or_default().serial)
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
        let serial = self.serial(session_id);
        let _serial = serial.lock().await;
        if !self.current(session_id, stamp) {
            return RecordOutcome::Superseded;
        }
        let owed = {
            let mut book = self.book();
            let entry = book.entry(session_id.to_string()).or_default();
            // Possibly stored from here on, whatever the awaits below report.
            entry.maybe_stored = true;
            entry.delete_owed
        };
        // A released Pause's row still owed its delete: this Pause replaces
        // it whole rather than inheriting its time, pauser and holder.
        if owed {
            if let Err(e) = storage.clear_pause(session_id).await {
                tracing::warn!(session_id, error = %e, "pause: an owed delete failed; the new Pause is not stored");
                return RecordOutcome::Failed(e.to_string());
            }
            if let Some(entry) = self.book().get_mut(session_id) {
                entry.delete_owed = false;
            }
        }
        let state = stamp.activity.pause_detail().unwrap_or(PAUSE_STOPPING);
        match storage.record_pause(session_id, by, state).await {
            Ok(()) => RecordOutcome::Recorded,
            Err(e) => {
                tracing::warn!(session_id, error = %e, "pause: the Pause could not be stored; it holds in memory only");
                RecordOutcome::Failed(e.to_string())
            }
        }
    }

    /// Refresh the stored reading once the Pause's stop has settled. Nothing
    /// when the Pause was released or replaced, or was never stored.
    pub(crate) async fn refresh(&self, storage: &Storage, session_id: &str, stamp: &PauseStamp) {
        let serial = self.serial(session_id);
        let _serial = serial.lock().await;
        let stored = self.book().get(session_id).is_some_and(|b| b.maybe_stored && !b.delete_owed);
        if !stored || !self.current(session_id, stamp) {
            return;
        }
        let state = stamp.activity.pause_detail().unwrap_or(PAUSE_STOPPING);
        if let Err(e) = storage.set_pause_state(session_id, state).await {
            tracing::warn!(session_id, error = %e, "pause: the stored reading could not be refreshed");
        }
    }

    /// A release of the session's Pause, called under the sessions lock as
    /// the latch is lowered. No await: every later write of an earlier Pause
    /// is dropped from here on, and a row that may be stored is marked for
    /// its delete. Returns whether a delete is owed — the caller runs
    /// [`settle`](Self::settle) once it has dropped the sessions lock.
    pub(crate) fn release_now(&self, session_id: &str) -> bool {
        let mut book = self.book();
        let entry = book.entry(session_id.to_string()).or_default();
        entry.releases += 1;
        if entry.maybe_stored {
            entry.delete_owed = true;
        }
        entry.delete_owed
    }

    /// The owed delete, if it is still owed. An error leaves it owed.
    pub(crate) async fn settle(&self, storage: &Storage, session_id: &str) -> anyhow::Result<()> {
        let serial = self.serial(session_id);
        let _serial = serial.lock().await;
        if !self.book().get(session_id).is_some_and(|b| b.delete_owed) {
            return Ok(());
        }
        storage.clear_pause(session_id).await?;
        if let Some(entry) = self.book().get_mut(session_id) {
            entry.delete_owed = false;
            entry.maybe_stored = false;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn delete_owed(&self, session_id: &str) -> bool {
        self.book().get(session_id).is_some_and(|b| b.delete_owed)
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

    async fn release(records: &PauseRecords, storage: &Storage, activity: &ActivityTracker) {
        activity.set_paused(false);
        if records.release_now("s1") {
            records.settle(storage, "s1").await.unwrap();
        }
    }

    #[tokio::test]
    async fn a_pause_is_written_and_its_release_deletes_it() {
        let (storage, activity, records) = fixture().await;
        let stamp = records.stamp("s1", activity.latch_pause(), &activity);
        assert_eq!(records.record(&storage, "s1", &stamp, &PausedBy::User).await, RecordOutcome::Recorded);
        assert!(storage.pause_of("s1").await.unwrap().is_some());
        release(&records, &storage, &activity).await;
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
        assert!(!records.delete_owed("s1"));
        // A Send of a session with nothing stored owes nothing.
        assert!(!records.release_now("s1"));
    }

    /// The write comes after the interrupt; a release that lands first wins,
    /// even when the session came back on a fresh tracker that never paused.
    #[tokio::test]
    async fn a_write_after_its_release_is_dropped() {
        let (storage, activity, records) = fixture().await;
        let stamp = records.stamp("s1", activity.latch_pause(), &activity);
        // The resume respawned the session: the old tracker still reads paused.
        assert!(!records.release_now("s1"));
        assert_eq!(records.record(&storage, "s1", &stamp, &PausedBy::User).await, RecordOutcome::Superseded);
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
    }

    /// Pause, Resume, Pause, with both writes late: only the second Pause is
    /// kept, with its own time.
    #[tokio::test]
    async fn repeated_pause_and_resume_keeps_only_the_standing_pause() {
        let (storage, activity, records) = fixture().await;
        let first = records.stamp("s1", activity.latch_pause(), &activity);
        release(&records, &storage, &activity).await;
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
        release(&records, &storage, &activity).await;
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
    }

    /// A released Pause whose delete has not run yet, then a newer Pause
    /// whose write runs first: the newer one replaces the row whole, and the
    /// late delete finds nothing owed — the newer Pause stays stored.
    #[tokio::test]
    async fn a_newer_pause_written_before_the_owed_delete_survives_it() {
        let (storage, activity, records) = fixture().await;
        let first = records.stamp("s1", activity.latch_pause(), &activity);
        records.record(&storage, "s1", &first, &PausedBy::User).await;
        let old = storage.pause_of("s1").await.unwrap().unwrap();
        activity.set_paused(false);
        assert!(records.release_now("s1"), "the delete is owed");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let second = records.stamp("s1", activity.latch_pause(), &activity);
        let ctl = PausedBy::Controller { session: "c1".into(), slug: "driver".into() };
        assert_eq!(records.record(&storage, "s1", &second, &ctl).await, RecordOutcome::Recorded);
        records.settle(&storage, "s1").await.unwrap();
        let row = storage.pause_of("s1").await.unwrap().expect("the newer Pause stays stored");
        assert_eq!(row.paused_by, crate::storage::PAUSED_BY_CONTROLLER);
        assert_ne!(row.paused_at, old.paused_at, "not the released Pause's time");
    }

    /// A write whose outcome is unknown — here its future is dropped while
    /// its insert waits for a writer someone else holds, as a cancelled
    /// caller would leave it — counts as stored: the release owes the delete
    /// (EYES 9dd81325).
    #[tokio::test]
    async fn an_abandoned_write_is_deleted_by_the_release() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(&dir.path().join("t.db")).await.unwrap();
        storage.create_session("s1", "t", None).await.unwrap();
        let (_unused, activity, records) = fixture().await;
        let stamp = records.stamp("s1", activity.latch_pause(), &activity);
        let mut writer = storage.pool().acquire().await.unwrap();
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *writer).await.unwrap();
        let write = records.record(&storage, "s1", &stamp, &PausedBy::User);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(200), write).await.is_err(), "the write waits");
        sqlx::query("COMMIT").execute(&mut *writer).await.unwrap();
        drop(writer);
        activity.set_paused(false);
        assert!(records.release_now("s1"), "an abandoned write may have gone in: its delete is owed");
        records.settle(&storage, "s1").await.unwrap();
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
    }

    /// A delete that fails stays owed and is retried by the next release.
    #[tokio::test]
    async fn a_failed_delete_stays_owed_and_the_next_release_retries_it() {
        let (storage, activity, records) = fixture().await;
        let stamp = records.stamp("s1", activity.latch_pause(), &activity);
        records.record(&storage, "s1", &stamp, &PausedBy::User).await;
        activity.set_paused(false);
        assert!(records.release_now("s1"));
        sqlx::query("CREATE TRIGGER refuse_delete BEFORE DELETE ON session_pauses BEGIN SELECT RAISE(ABORT, 'refused'); END")
            .execute(storage.pool())
            .await
            .unwrap();
        assert!(records.settle(&storage, "s1").await.is_err());
        assert!(records.delete_owed("s1"));
        assert!(storage.pause_of("s1").await.unwrap().is_some());
        sqlx::query("DROP TRIGGER refuse_delete").execute(storage.pool()).await.unwrap();
        assert!(records.release_now("s1"), "the next Send owes it again");
        records.settle(&storage, "s1").await.unwrap();
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_refused_write_is_reported_and_its_release_still_tries_the_delete() {
        let (storage, activity, records) = fixture().await;
        storage.close_session("s1", false).await.unwrap();
        let stamp = records.stamp("s1", activity.latch_pause(), &activity);
        assert!(matches!(records.record(&storage, "s1", &stamp, &PausedBy::User).await, RecordOutcome::Failed(_)));
        activity.set_paused(false);
        assert!(records.release_now("s1"), "an uncertain write is deleted, not trusted");
        records.settle(&storage, "s1").await.unwrap();
        assert!(!records.delete_owed("s1"));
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
