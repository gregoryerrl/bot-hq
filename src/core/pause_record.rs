//! A classic session's Pause, kept in the database while the app runs so a
//! relaunch can honour it (#199; the row is `session_pauses`, migration
//! 0120). The live activity tracker stays the authority: the row is written
//! AFTER the Pause's interrupt is under way, so a slow or busy database
//! delays only the record, never the stop (#216, EYES 8ab2bcc6).
//!
//! **Why a book beside the row.** The write comes late, and a release (the
//! user's Send, Resume, a controller's resume, a staged answer) can land
//! between the latch and the write — or a second Pause after that release.
//! A release bumps the session's `releases` count as it lowers the latch,
//! and a write is made only while the count is the one its Pause read at
//! the latch: a write for a Pause that was released since is dropped,
//! whatever became of the runtime it was taken on (a respawn swaps the
//! tracker, so the tracker alone cannot say).
//!
//! **The row goes before the latch, and nothing global waits for it.**
//! A release takes the session's own serial lock (the one its writes take)
//! BEFORE the sessions lock, deletes a row that may be stored, and only then
//! lowers the latch (EYES 9dd81325, 4th review): a delete that fails refuses
//! the Send or Resume and the Pause stands, so a relaunch can never bring
//! back a Pause the session has already been released from. Waiting on the
//! writer happens under the session's own lock, never under the sessions
//! lock another session's Pause needs (EYES 581d89c4). A release that ends
//! without lowering the latch (the Send failed on its way) puts the deleted
//! row back; a late write of the standing Pause waits behind the serial lock
//! and is then made as usual.
//!
//! **An uncertain write counts as stored** (EYES 9dd81325). A row is marked
//! possibly stored BEFORE its insert is awaited, so an insert that committed
//! and then reported an error — or whose future was dropped — is still
//! deleted by the next release. An ordinary Send of a session with nothing
//! stored makes no database write.

use std::collections::HashMap;
use std::sync::Arc;

use crate::core::activity::{ActivityTracker, PAUSE_STOPPING};
use crate::storage::{PausedBy, SessionPause, Storage};

#[derive(Default, Clone, Debug)]
struct Book {
    /// How many times this session's Pause was released in this process.
    releases: u64,
    /// A row may be in the database (a write was attempted, or a boot found one).
    maybe_stored: bool,
    /// The session's own serial lock: its writes and releases, one at a time.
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

/// Why a Send or Resume was refused: the stored Pause could not be deleted.
pub(crate) const PAUSE_NOT_CLEARED_REFUSAL: &str = "The session stays paused: bot-hq could not delete its \
     stored Pause, and releasing it now would let a relaunch bring the Pause back after work had resumed. \
     Try again in a moment.";

/// A release in progress: the session's serial lock, held until the latch
/// is lowered or the release is given up, and the row it deleted.
///
/// **An owned operation** (EYES 04c25118): a release that ends without
/// lowering the latch puts the deleted row back — through [`finish`]
/// normally, and from `Drop` when the request carrying it is cancelled
/// between the delete and the latch. The drop path marks the row possibly
/// stored at once and restores it on a task that keeps the serial lock, so
/// no write or release of the session runs before the row is back.
///
/// [`finish`]: Self::finish
pub(crate) struct PauseRelease {
    serial: Option<tokio::sync::OwnedMutexGuard<()>>,
    session_id: String,
    deleted: Option<SessionPause>,
    lowered: bool,
    book: Arc<std::sync::Mutex<HashMap<String, Book>>>,
    storage: Storage,
}

impl PauseRelease {
    /// The latch is being lowered, under the sessions lock: every later
    /// write of an earlier Pause is dropped. No await.
    pub(crate) fn lower(&mut self, records: &PauseRecords) {
        let mut book = records.book();
        let entry = book.entry(self.session_id.clone()).or_default();
        entry.releases += 1;
        self.lowered = true;
    }

    /// The row to put back, if the release never lowered the latch; marks
    /// it possibly stored from this moment.
    fn take_restore(&mut self) -> Option<SessionPause> {
        if self.lowered {
            return None;
        }
        let row = self.deleted.take()?;
        self.book.lock().unwrap_or_else(|p| p.into_inner()).entry(self.session_id.clone()).or_default().maybe_stored = true;
        Some(row)
    }

    /// End the release. One that never lowered the latch puts the row it
    /// deleted back, so the Pause that still stands stays stored. Returns
    /// whether that restore failed (the Pause is then in memory only).
    pub(crate) async fn finish(mut self) -> bool {
        let Some(row) = self.take_restore() else { return false };
        match self.storage.restore_pause(&row).await {
            Ok(()) => false,
            Err(e) => {
                tracing::warn!(session_id = %self.session_id, error = %e, "pause: a released row could not be put back");
                true
            }
        }
    }
}

impl Drop for PauseRelease {
    fn drop(&mut self) {
        let Some(row) = self.take_restore() else { return };
        let serial = self.serial.take();
        let storage = self.storage.clone();
        let session_id = self.session_id.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    let _serial = serial;
                    if let Err(e) = storage.restore_pause(&row).await {
                        tracing::warn!(%session_id, error = %e, "pause: a cancelled release's row could not be put back");
                    }
                });
            }
            Err(_) => tracing::warn!(%session_id, "pause: a cancelled release's row could not be put back (no runtime)"),
        }
    }
}

#[derive(Default)]
pub(crate) struct PauseRecords {
    book: Arc<std::sync::Mutex<HashMap<String, Book>>>,
}

impl PauseRecords {
    fn book(&self) -> std::sync::MutexGuard<'_, HashMap<String, Book>> {
        self.book.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn serial(&self, session_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(&self.book().entry(session_id.to_string()).or_default().serial)
    }

    /// Read at the latch, under the sessions lock the releases lower it under.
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
        // Possibly stored from here on, whatever the await below reports.
        self.book().entry(session_id.to_string()).or_default().maybe_stored = true;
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
        let stored = self.book().get(session_id).is_some_and(|b| b.maybe_stored);
        if !stored || !self.current(session_id, stamp) {
            return;
        }
        let state = stamp.activity.pause_detail().unwrap_or(PAUSE_STOPPING);
        if let Err(e) = storage.set_pause_state(session_id, state).await {
            tracing::warn!(session_id, error = %e, "pause: the stored reading could not be refreshed");
        }
    }

    /// Begin a release, BEFORE the sessions lock is taken: take the
    /// session's serial lock and delete a row that may be stored. A delete
    /// that fails refuses the release ([`PAUSE_NOT_CLEARED_REFUSAL`]); the
    /// latch is then never lowered.
    pub(crate) async fn begin_release(&self, storage: &Storage, session_id: &str) -> anyhow::Result<PauseRelease> {
        let serial = self.serial(session_id).lock_owned().await;
        let mut release = PauseRelease {
            serial: Some(serial),
            session_id: session_id.to_string(),
            deleted: None,
            lowered: false,
            book: Arc::clone(&self.book),
            storage: storage.clone(),
        };
        if !self.book().get(session_id).is_some_and(|b| b.maybe_stored) {
            return Ok(release);
        }
        match storage.clear_pause(session_id).await {
            Ok(row) => {
                release.deleted = row;
                if let Some(entry) = self.book().get_mut(session_id) {
                    entry.maybe_stored = false;
                }
                Ok(release)
            }
            Err(e) => {
                tracing::warn!(session_id, error = %e, "pause: the stored Pause could not be deleted; the release is refused");
                anyhow::bail!(PAUSE_NOT_CLEARED_REFUSAL)
            }
        }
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
        let mut r = records.begin_release(storage, "s1").await.unwrap();
        activity.set_paused(false);
        r.lower(records);
        assert!(!r.finish().await);
    }

    #[tokio::test]
    async fn a_pause_is_written_and_its_release_deletes_it() {
        let (storage, activity, records) = fixture().await;
        let stamp = records.stamp("s1", activity.latch_pause(), &activity);
        assert_eq!(records.record(&storage, "s1", &stamp, &PausedBy::User).await, RecordOutcome::Recorded);
        assert!(storage.pause_of("s1").await.unwrap().is_some());
        release(&records, &storage, &activity).await;
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
    }

    /// The write comes after the interrupt; a release that lands first wins,
    /// even when the session came back on a fresh tracker that never paused.
    #[tokio::test]
    async fn a_write_after_its_release_is_dropped() {
        let (storage, activity, records) = fixture().await;
        let stamp = records.stamp("s1", activity.latch_pause(), &activity);
        // The resume respawned the session: the old tracker still reads paused.
        let mut r = records.begin_release(&storage, "s1").await.unwrap();
        r.lower(&records);
        r.finish().await;
        assert_eq!(records.record(&storage, "s1", &stamp, &PausedBy::User).await, RecordOutcome::Superseded);
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
    }

    /// A late write of the standing Pause waits behind a release in progress:
    /// dropped if the release lowers the latch, made if it does not.
    #[tokio::test]
    async fn a_late_write_waits_for_the_release_and_follows_its_outcome() {
        for lowers in [true, false] {
            let (storage, activity, records) = fixture().await;
            let records = Arc::new(records);
            let stamp = records.stamp("s1", activity.latch_pause(), &activity);
            let mut r = records.begin_release(&storage, "s1").await.unwrap();
            let write = tokio::spawn({
                let (records, storage) = (Arc::clone(&records), storage.clone());
                async move { records.record(&storage, "s1", &stamp, &PausedBy::User).await }
            });
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            assert!(!write.is_finished(), "the write waits for the release");
            if lowers {
                activity.set_paused(false);
                r.lower(&records);
            }
            r.finish().await;
            let outcome = write.await.unwrap();
            if lowers {
                assert_eq!(outcome, RecordOutcome::Superseded);
                assert_eq!(storage.pause_of("s1").await.unwrap(), None);
            } else {
                assert_eq!(outcome, RecordOutcome::Recorded);
                assert!(storage.pause_of("s1").await.unwrap().is_some());
            }
        }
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

    /// A write whose outcome is unknown — here its future is dropped while
    /// its insert waits for a writer someone else holds, as a cancelled
    /// caller would leave it — counts as stored: the release deletes it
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
        // Whatever the abandoned insert did, put a row there: the release
        // must still try the delete.
        storage.record_pause("s1", &PausedBy::User, "at_rest").await.unwrap();
        release(&records, &storage, &activity).await;
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
    }

    /// A delete that fails refuses the release: the latch is never lowered
    /// and the row stays. Once the database accepts it, the release goes.
    #[tokio::test]
    async fn a_failed_delete_refuses_the_release() {
        let (storage, activity, records) = fixture().await;
        let stamp = records.stamp("s1", activity.latch_pause(), &activity);
        records.record(&storage, "s1", &stamp, &PausedBy::User).await;
        sqlx::query("CREATE TRIGGER refuse_delete BEFORE DELETE ON session_pauses BEGIN SELECT RAISE(ABORT, 'refused'); END")
            .execute(storage.pool())
            .await
            .unwrap();
        let refused = records.begin_release(&storage, "s1").await.err().expect("refused");
        assert!(refused.to_string().contains("stays paused"));
        assert!(storage.pause_of("s1").await.unwrap().is_some());
        sqlx::query("DROP TRIGGER refuse_delete").execute(storage.pool()).await.unwrap();
        release(&records, &storage, &activity).await;
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
    }

    /// A release that ends without lowering the latch (the Send failed on
    /// its way) puts the row back as it was.
    #[tokio::test]
    async fn a_release_given_up_puts_the_row_back() {
        let (storage, activity, records) = fixture().await;
        storage.set_current_turn("s1", Some(5)).await;
        let stamp = records.stamp("s1", activity.latch_pause(), &activity);
        records.record(&storage, "s1", &stamp, &PausedBy::User).await;
        let before = storage.pause_of("s1").await.unwrap().unwrap();
        let r = records.begin_release(&storage, "s1").await.unwrap();
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
        assert!(!r.finish().await);
        assert_eq!(storage.pause_of("s1").await.unwrap(), Some(before));
        release(&records, &storage, &activity).await;
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
    }

    /// A release dropped between its delete and the latch (its request was
    /// cancelled) puts the row back before any other write or release of
    /// the session runs (EYES 04c25118).
    #[tokio::test]
    async fn a_release_dropped_before_the_latch_puts_the_row_back() {
        let (storage, activity, records) = fixture().await;
        let stamp = records.stamp("s1", activity.latch_pause(), &activity);
        records.record(&storage, "s1", &stamp, &PausedBy::User).await;
        let before = storage.pause_of("s1").await.unwrap().unwrap();
        let r = records.begin_release(&storage, "s1").await.unwrap();
        assert_eq!(storage.pause_of("s1").await.unwrap(), None);
        drop(r);
        // The next release of the session waits for the restore, then sees it.
        let r = records.begin_release(&storage, "s1").await.unwrap();
        assert_eq!(r.deleted.as_ref(), Some(&before), "the restored row is what the next release deletes");
        assert!(!r.finish().await);
        assert_eq!(storage.pause_of("s1").await.unwrap(), Some(before));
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
