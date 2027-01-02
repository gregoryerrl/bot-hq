//! In-place retries for standalone writes. A failed transaction cannot be
//! replayed here: its reads and the authority under which it began may be stale.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Serialize;
use sqlx::query::Query;
use sqlx::sqlite::{SqliteArguments, SqliteQueryResult};
use sqlx::Sqlite;
use tokio::time::{sleep_until, timeout_at, Instant};

use super::Storage;

// The longest observed lock hold was 42 s. Give it room to clear without
// letting an abandoned writer postpone the producer's next row indefinitely.
pub(super) const WRITE_RETRY_WINDOW: Duration = Duration::from_secs(60);
const FIRST_PAUSE: Duration = Duration::from_millis(100);
const MAX_PAUSE: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct WriteCounters {
    retried: AtomicU64,
    lost: AtomicU64,
}

#[derive(Debug, Serialize)]
pub(crate) struct DatabaseWrites {
    pub writes_retried: u64,
    pub writes_lost: u64,
}

/// The loss was already logged at the storage boundary.
#[derive(Debug)]
pub(crate) struct WriteContentionExhausted;

impl std::fmt::Display for WriteContentionExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("database write contention did not clear before the retry deadline")
    }
}

fn sqlite_is_busy(error: &sqlx::Error) -> bool {
    let sqlx::Error::Database(db) = error else {
        return false;
    };
    let code = db.code().and_then(|code| code.parse::<i32>().ok());
    // SQLite keeps the primary result code in the low byte.
    matches!(code.map(|code| code & 0xff), Some(5 | 6))
}

/// An existing caller may add context to a SQLite error before classifying it.
pub(crate) fn sqlite_lock_contention(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<sqlx::Error>()
            .is_some_and(sqlite_is_busy)
    })
}

impl Storage {
    pub(crate) fn database_writes(&self) -> DatabaseWrites {
        DatabaseWrites {
            writes_retried: self.write_counters.retried.load(Relaxed),
            writes_lost: self.write_counters.lost.load(Relaxed),
        }
    }

    /// Retry only after SQLite says the statement could not take the lock.
    /// Await every submitted statement to completion. Timing out a write
    /// future could lose its receipt while SQLite still commits the row.
    pub(super) async fn retry_write<'q>(
        &self,
        table: &str,
        kind: &str,
        session_id: &str,
        query: impl Fn() -> Query<'q, Sqlite, SqliteArguments<'q>>,
    ) -> Result<SqliteQueryResult> {
        let deadline = Instant::now() + self.write_retry_window;
        let mut last_busy = match query().execute(&self.pool).await {
            Err(error) if sqlite_is_busy(&error) => error,
            result => return Ok(result?),
        };
        let mut pause = FIRST_PAUSE;
        let mut retried = false;
        loop {
            sleep_until((Instant::now() + pause).min(deadline)).await;
            if Instant::now() >= deadline {
                break;
            }
            let mut connection = match timeout_at(deadline, self.pool.acquire()).await {
                Ok(Ok(connection)) => connection,
                // Pool saturation after the initial BUSY belongs to the same
                // retry window. A first-attempt pool error takes its usual path.
                Ok(Err(sqlx::Error::PoolTimedOut)) => continue,
                Ok(Err(error)) => return Err(error.into()),
                Err(_) => break,
            };
            if Instant::now() >= deadline {
                break;
            }
            if !retried {
                self.write_counters.retried.fetch_add(1, Relaxed);
                retried = true;
            }
            match query().execute(&mut *connection).await {
                Err(error) if sqlite_is_busy(&error) => last_busy = error,
                result => return Ok(result?),
            }
            pause = (pause * 2).min(MAX_PAUSE);
        }
        self.write_counters.lost.fetch_add(1, Relaxed);
        tracing::warn!(table, kind, session_id, error = %last_busy, "database write lost after lock contention");
        Err(last_busy).context(WriteContentionExhausted)
    }

    #[cfg(test)]
    pub(crate) fn with_write_retry_window(mut self, window: Duration) -> Self {
        self.write_retry_window = window;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::spawn::{ContextReport, ContextVerdict};
    use crate::storage::NewControlEvent;
    use tempfile::TempDir;

    async fn fixture() -> (TempDir, Storage) {
        let dir = tempfile::tempdir().unwrap();
        let storage =
            Storage::open_waiting(&dir.path().join("classic.db"), Duration::from_millis(15))
                .await
                .unwrap()
                .with_write_retry_window(Duration::from_secs(1));
        storage.create_session("test", "Test", None).await.unwrap();
        storage.ensure_session_roster("test", 1).await.unwrap();
        // Open two connections before taking the lock so neither statement is
        // testing a fresh connection's initialization under a held writer.
        let first = storage.pool.acquire().await.unwrap();
        let second = storage.pool.acquire().await.unwrap();
        drop((first, second));
        (dir, storage)
    }

    fn journal_event() -> NewControlEvent {
        NewControlEvent {
            kind: "halt_declared".into(),
            session_id: "test".into(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn journal_write_contention_retries_once_a_writer_releases() {
        let (_dir, storage) = fixture().await;
        let writer = storage.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let event = journal_event();
        let (posted, ()) = tokio::join!(storage.insert_control_event(&event), async {
            tokio::time::sleep(Duration::from_millis(60)).await;
            writer.rollback().await.unwrap();
        });

        let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM control_events")
            .fetch_all(&storage.pool)
            .await
            .unwrap();
        assert_eq!(ids, [posted.unwrap()]);
        assert_eq!(storage.database_writes().writes_retried, 1);
        assert_eq!(storage.database_writes().writes_lost, 0);
    }

    #[tokio::test]
    async fn channel_write_contention_keeps_three_rows_in_participant_order() {
        let (_dir, storage) = fixture().await;
        let writer = storage.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let participant = storage
            .participants_for_session("test")
            .await
            .unwrap()
            .remove(0);
        let bodies = ["one", "two", "three"];
        let (ids, ()) = tokio::join!(
            async {
                let mut ids = Vec::new();
                for text in bodies {
                    let posted = storage
                        .post_pump_row("test", Some(&participant.slug), "text", text)
                        .await
                        .unwrap();
                    ids.push(posted.message_id());
                }
                ids
            },
            async {
                tokio::time::sleep(Duration::from_millis(60)).await;
                writer.rollback().await.unwrap();
            }
        );

        let rows: Vec<(i64, String)> =
            sqlx::query_as("SELECT id, content FROM messages WHERE participant_id = ? ORDER BY id")
                .bind(participant.id)
                .fetch_all(&storage.pool)
                .await
                .unwrap();
        assert_eq!(
            rows,
            ids.into_iter()
                .zip(bodies.map(str::to_string))
                .collect::<Vec<_>>()
        );
        assert_eq!(storage.database_writes().writes_retried, 1);
        assert_eq!(storage.database_writes().writes_lost, 0);
    }

    #[tokio::test]
    async fn pump_metadata_write_contention_retries_both_writes() {
        let (_dir, storage) = fixture().await;
        let participant = storage
            .participants_for_session("test")
            .await
            .unwrap()
            .remove(0);
        let report = ContextReport::none(ContextVerdict::NoWindow);
        let writer = storage.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let (reading, conversation, ()) = tokio::join!(
            storage.record_context_reading("test", &participant.slug, &report),
            storage.set_participant_claude_id("test", participant.id, "test-thread"),
            async {
                tokio::time::sleep(Duration::from_millis(60)).await;
                writer.rollback().await.unwrap();
            }
        );
        conversation.unwrap();
        let rows = storage
            .context_readings_for_participant("test", &participant.slug, 10)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, reading.unwrap());
        let saved = storage
            .participant_by_id(participant.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.claude_session_id.as_deref(), Some("test-thread"));
        assert_eq!(storage.database_writes().writes_retried, 2);
        assert_eq!(storage.database_writes().writes_lost, 0);
    }

    #[tokio::test]
    async fn expired_write_contention_counts_the_loss_but_other_errors_do_not() {
        let (_dir, storage) = fixture().await;
        let storage = storage.with_write_retry_window(Duration::from_millis(280));
        let writer = storage.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let error = storage
            .insert_control_event(&journal_event())
            .await
            .unwrap_err();
        assert!(error.is::<WriteContentionExhausted>(), "{error:#}");
        assert_eq!(storage.database_writes().writes_retried, 1);
        assert_eq!(storage.database_writes().writes_lost, 1);
        writer.rollback().await.unwrap();

        // A duplicate id is a constraint failure. It must neither retry nor
        // be conflated with a lock-related loss.
        let insert = || {
            sqlx::query("INSERT INTO control_events (id, at, session_id, kind) VALUES (42, '', 'test', 'test')")
        };
        storage
            .retry_write("control_events", "test", "test", insert)
            .await
            .unwrap();
        let error = storage
            .retry_write("control_events", "test", "test", insert)
            .await
            .unwrap_err();
        assert!(!error.is::<WriteContentionExhausted>(), "{error:#}");
        assert_eq!(storage.database_writes().writes_retried, 1);
        assert_eq!(storage.database_writes().writes_lost, 1);
        let rows: Vec<i64> = sqlx::query_scalar("SELECT id FROM control_events")
            .fetch_all(&storage.pool)
            .await
            .unwrap();
        assert_eq!(rows, [42]);
    }
}
