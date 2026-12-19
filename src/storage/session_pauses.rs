//! `session_pauses` — a classic session's Pause, kept across a relaunch
//! (migration 0120, #199). The live activity tracker is the authority while
//! the session runs; this row is what a boot honours: a session with a row is
//! not started by the host's boot passes and fires none of its wakes until a
//! user's Send, Resume or a controller's resume releases the Pause, which
//! deletes the row.

use super::*;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;

/// Who took a Pause: the user (the button, the shortcut) or a controller.
pub const PAUSED_BY_USER: &str = "user";
pub const PAUSED_BY_CONTROLLER: &str = "controller";

/// The stored Pause of one session.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize, PartialEq, Eq, specta::Type)]
pub struct SessionPause {
    pub session_id: String,
    /// When the Pause was latched (RFC 3339 UTC).
    pub paused_at: String,
    /// [`PAUSED_BY_USER`] or [`PAUSED_BY_CONTROLLER`].
    pub paused_by: String,
    /// The controller's session and slug, when a controller paused it.
    pub controller_session: Option<String>,
    pub controller_slug: Option<String>,
    /// The last reading taken while the session ran (`stopping`,
    /// `turn_in_flight`, `exit_unconfirmed`, `at_rest`). Display only.
    pub state: String,
    pub state_at: String,
    /// The participant that held the turn when the Pause was taken.
    pub turn_participant_id: Option<i64>,
    /// The Pause outlived a relaunch.
    pub carried: bool,
}

/// Who is recording a Pause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PausedBy {
    User,
    Controller { session: String, slug: String },
}

const PAUSE_COLUMNS: &str = "session_id, paused_at, paused_by, controller_session, controller_slug, \
     state, state_at, turn_participant_id, carried";

impl Storage {
    /// Record that `session_id` is paused, by `by`, in reading `state`. The
    /// turn holder is copied from `sessions.current_turn_participant_id` in
    /// the same statement. A second Pause of a session still paused (the
    /// button pressed again) keeps the first one's time, pauser and holder
    /// and refreshes only the reading.
    pub async fn record_pause(&self, session_id: &str, by: &PausedBy, state: &str) -> Result<()> {
        let (paused_by, controller_session, controller_slug) = match by {
            PausedBy::User => (PAUSED_BY_USER, None, None),
            PausedBy::Controller { session, slug } => {
                (PAUSED_BY_CONTROLLER, Some(session.as_str()), Some(slug.as_str()))
            }
        };
        let now = now_utc();
        sqlx::query(
            "INSERT INTO session_pauses \
                 (session_id, paused_at, paused_by, controller_session, controller_slug, \
                  state, state_at, turn_participant_id, carried) \
             SELECT id, ?, ?, ?, ?, ?, ?, current_turn_participant_id, 0 \
               FROM sessions WHERE id = ? AND closed_at IS NULL \
             ON CONFLICT(session_id) DO UPDATE SET \
                 state = excluded.state, state_at = excluded.state_at",
        )
        .bind(&now)
        .bind(paused_by)
        .bind(controller_session)
        .bind(controller_slug)
        .bind(state)
        .bind(&now)
        .bind(session_id)
        .execute(&self.pool)
        .await
        .with_context(|| format!("recording the Pause of session {session_id}"))?;
        // A closed or unknown session inserts nothing: report it, so the
        // caller does not believe a Pause is kept that is not.
        if self.pause_of(session_id).await?.is_none() {
            anyhow::bail!("session {session_id} is not open; no Pause recorded");
        }
        Ok(())
    }

    /// Refresh the stored reading of a recorded Pause. No row, no change.
    pub async fn set_pause_state(&self, session_id: &str, state: &str) -> Result<()> {
        sqlx::query("UPDATE session_pauses SET state = ?, state_at = ? WHERE session_id = ?")
            .bind(state)
            .bind(now_utc())
            .bind(session_id)
            .execute(&self.pool)
            .await
            .with_context(|| format!("updating the Pause of session {session_id}"))?;
        Ok(())
    }

    /// Delete the recorded Pause. Returns the row that was there.
    pub async fn clear_pause(&self, session_id: &str) -> Result<Option<SessionPause>> {
        let row = sqlx::query_as::<_, SessionPause>(&format!(
            "DELETE FROM session_pauses WHERE session_id = ? RETURNING {PAUSE_COLUMNS}"
        ))
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await
        .with_context(|| format!("clearing the Pause of session {session_id}"))?;
        Ok(row)
    }

    /// Put back a row a release deleted and then gave up (the latch was
    /// never lowered). Only while the session is open.
    pub async fn restore_pause(&self, row: &SessionPause) -> Result<()> {
        let res = sqlx::query(
            "INSERT OR REPLACE INTO session_pauses \
                 (session_id, paused_at, paused_by, controller_session, controller_slug, \
                  state, state_at, turn_participant_id, carried) \
             SELECT id, ?, ?, ?, ?, ?, ?, ?, ? FROM sessions WHERE id = ? AND closed_at IS NULL",
        )
        .bind(&row.paused_at)
        .bind(&row.paused_by)
        .bind(&row.controller_session)
        .bind(&row.controller_slug)
        .bind(&row.state)
        .bind(&row.state_at)
        .bind(row.turn_participant_id)
        .bind(row.carried)
        .bind(&row.session_id)
        .execute(&self.pool)
        .await
        .with_context(|| format!("restoring the Pause of session {}", row.session_id))?;
        anyhow::ensure!(res.rows_affected() == 1, "session {} is not open; its Pause was not restored", row.session_id);
        Ok(())
    }

    pub async fn pause_of(&self, session_id: &str) -> Result<Option<SessionPause>> {
        let row = sqlx::query_as::<_, SessionPause>(&format!(
            "SELECT {PAUSE_COLUMNS} FROM session_pauses WHERE session_id = ?"
        ))
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await
        .with_context(|| format!("reading the Pause of session {session_id}"))?;
        Ok(row)
    }

    /// Every recorded Pause of an open session, oldest first.
    pub async fn paused_sessions(&self) -> Result<Vec<SessionPause>> {
        let rows = sqlx::query_as::<_, SessionPause>(&format!(
            "SELECT {PAUSE_COLUMNS} FROM session_pauses \
              WHERE session_id IN (SELECT id FROM sessions WHERE closed_at IS NULL) \
              ORDER BY paused_at, session_id"
        ))
        .fetch_all(&self.pool)
        .await
        .context("listing paused sessions")?;
        Ok(rows)
    }

    /// At boot, before any session starts: every recorded Pause outlived the
    /// relaunch. Mark each `carried`, set its reading to `at_rest` (no runtime
    /// of the old process is left to write), and clear the turn record of
    /// those sessions — the holder is kept in the Pause row, and the column is
    /// telemetry and the restart tool's count of held turns, which must not
    /// count a turn that no process holds. Returns how many rows it carried.
    pub async fn carry_pauses_at_boot(&self) -> Result<u64> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let res = sqlx::query(
            "UPDATE session_pauses SET carried = 1, state = 'at_rest', state_at = ? \
              WHERE session_id IN (SELECT id FROM sessions WHERE closed_at IS NULL)",
        )
        .bind(now_utc())
        .execute(&mut *tx)
        .await
        .context("carrying the recorded Pauses")?;
        sqlx::query(
            "UPDATE sessions SET current_turn_participant_id = NULL \
              WHERE id IN (SELECT session_id FROM session_pauses)",
        )
        .execute(&mut *tx)
        .await
        .context("clearing the turn record of paused sessions")?;
        tx.commit().await?;
        Ok(res.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 0120 on a database at 0119 holding an open and a closed session: the
    /// table is created empty and the sessions are as they were — nothing was
    /// paused before a Pause could be stored.
    #[tokio::test]
    async fn a_database_at_0119_moves_to_0120_with_no_pause_and_its_sessions_unchanged() {
        use sqlx::migrate::Migrator;
        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
        use std::str::FromStr;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::from_str("sqlite::memory:").unwrap().foreign_keys(true))
            .await
            .unwrap();
        let through_0119 = Migrator {
            migrations: std::borrow::Cow::Owned(super::super::MIGRATOR.iter().filter(|m| m.version <= 119).cloned().collect()),
            ignore_missing: super::super::MIGRATOR.ignore_missing,
            locking: super::super::MIGRATOR.locking,
            no_tx: super::super::MIGRATOR.no_tx,
        };
        through_0119.run(&pool).await.unwrap();
        for (id, closed) in [("open", None), ("closed", Some("2026-12-01T00:00:00Z"))] {
            sqlx::query(
                "INSERT INTO sessions (id, title, created_at, closed_at, current_turn_participant_id) \
                 VALUES (?, 't', '2026-12-01T00:00:00Z', ?, 4)",
            )
            .bind(id)
            .bind(closed)
            .execute(&pool)
            .await
            .unwrap();
        }
        let snapshot = |pool: sqlx::SqlitePool| async move {
            sqlx::query_as::<_, (String, Option<String>, Option<i64>)>(
                "SELECT id, closed_at, current_turn_participant_id FROM sessions ORDER BY id",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        };
        let before = snapshot(pool.clone()).await;
        super::super::MIGRATOR.run(&pool).await.unwrap();
        let version: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations").fetch_one(&pool).await.unwrap();
        assert!(version >= 120, "the database did not reach 0120 (it is at {version})");
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_pauses").fetch_one(&pool).await.unwrap();
        assert_eq!(rows, 0);
        assert_eq!(snapshot(pool.clone()).await, before);
    }

    #[tokio::test]
    async fn a_pause_is_recorded_with_its_pauser_and_holder_and_cleared() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "t", None).await.unwrap();
        s.set_current_turn("s1", Some(7)).await;
        s.record_pause("s1", &PausedBy::User, "turn_in_flight").await.unwrap();
        let p = s.pause_of("s1").await.unwrap().unwrap();
        assert_eq!(p.paused_by, PAUSED_BY_USER);
        assert_eq!(p.controller_session, None);
        assert_eq!(p.state, "turn_in_flight");
        assert_eq!(p.turn_participant_id, Some(7));
        assert!(!p.carried);

        // A second Pause keeps the first one's time, pauser and holder.
        s.set_current_turn("s1", Some(9)).await;
        let ctl = PausedBy::Controller { session: "c1".into(), slug: "driver".into() };
        s.record_pause("s1", &ctl, "at_rest").await.unwrap();
        let q = s.pause_of("s1").await.unwrap().unwrap();
        assert_eq!((q.paused_at.as_str(), q.paused_by.as_str()), (p.paused_at.as_str(), PAUSED_BY_USER));
        assert_eq!(q.turn_participant_id, Some(7));
        assert_eq!(q.state, "at_rest");

        s.set_pause_state("s1", "exit_unconfirmed").await.unwrap();
        assert_eq!(s.pause_of("s1").await.unwrap().unwrap().state, "exit_unconfirmed");
        assert_eq!(s.paused_sessions().await.unwrap().len(), 1);
        assert!(s.clear_pause("s1").await.unwrap().is_some());
        assert!(s.clear_pause("s1").await.unwrap().is_none());
        assert_eq!(s.pause_of("s1").await.unwrap(), None);
        // No row: a state refresh changes nothing.
        s.set_pause_state("s1", "at_rest").await.unwrap();
        assert_eq!(s.pause_of("s1").await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_controllers_pause_names_it() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "t", None).await.unwrap();
        let ctl = PausedBy::Controller { session: "c1".into(), slug: "driver".into() };
        s.record_pause("s1", &ctl, "stopping").await.unwrap();
        let p = s.pause_of("s1").await.unwrap().unwrap();
        assert_eq!(p.paused_by, PAUSED_BY_CONTROLLER);
        assert_eq!(p.controller_session.as_deref(), Some("c1"));
        assert_eq!(p.controller_slug.as_deref(), Some("driver"));
        assert_eq!(p.turn_participant_id, None);
    }

    #[tokio::test]
    async fn a_closed_or_unknown_session_records_no_pause() {
        let s = Storage::memory().await.unwrap();
        assert!(s.record_pause("nope", &PausedBy::User, "at_rest").await.is_err());
        s.create_session("s1", "t", None).await.unwrap();
        s.close_session("s1", false).await.unwrap();
        assert!(s.record_pause("s1", &PausedBy::User, "at_rest").await.is_err());
        assert_eq!(s.pause_of("s1").await.unwrap(), None);
    }

    #[tokio::test]
    async fn closing_a_paused_session_deletes_its_pause() {
        let s = Storage::memory().await.unwrap();
        s.create_session("s1", "t", None).await.unwrap();
        s.record_pause("s1", &PausedBy::User, "at_rest").await.unwrap();
        s.close_session("s1", false).await.unwrap();
        assert_eq!(s.pause_of("s1").await.unwrap(), None);
        assert!(s.paused_sessions().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_boot_carries_every_recorded_pause_and_clears_its_turn_record() {
        let s = Storage::memory().await.unwrap();
        for id in ["s1", "s2"] {
            s.create_session(id, "t", None).await.unwrap();
            s.set_current_turn(id, Some(3)).await;
        }
        s.record_pause("s1", &PausedBy::User, "turn_in_flight").await.unwrap();
        assert_eq!(s.carry_pauses_at_boot().await.unwrap(), 1);
        let p = s.pause_of("s1").await.unwrap().unwrap();
        assert!(p.carried);
        assert_eq!(p.state, "at_rest");
        assert_eq!(p.turn_participant_id, Some(3), "the holder is kept in the Pause row");
        let held = |id: &'static str| {
            let s = s.clone();
            async move {
                let (h,): (Option<i64>,) =
                    sqlx::query_as("SELECT current_turn_participant_id FROM sessions WHERE id = ?")
                        .bind(id)
                        .fetch_one(s.pool())
                        .await
                        .unwrap();
                h
            }
        };
        assert_eq!(held("s1").await, None);
        assert_eq!(held("s2").await, Some(3), "a session that is not paused keeps its record");
    }
}
