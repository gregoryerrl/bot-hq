//! In-place retries for standalone writes. A failed transaction cannot be
//! replayed here: its reads and the authority under which it began may be stale.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use anyhow::Result;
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
    pub sqlite_memory_management: bool,
}

/// The loss was already logged at the storage boundary.
#[derive(Debug)]
pub(crate) struct WriteContentionLost;

impl std::fmt::Display for WriteContentionLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("database write lost to lock contention")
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
            // SAFETY: a NUL-terminated static name. SQLite reads its
            // immutable compile-option list, without touching a connection.
            sqlite_memory_management: unsafe {
                libsqlite3_sys::sqlite3_compileoption_used(c"ENABLE_MEMORY_MANAGEMENT".as_ptr()) != 0
            },
        }
    }

    /// The driver-log transaction was discarded before COMMIT was sent.
    pub(crate) fn note_driver_log_drop(&self, session_id: &str, audit_id: i64, cause: &str) {
        self.write_counters.lost.fetch_add(1, Relaxed);
        tracing::warn!(table = "session_documents", kind = "driver_log", session_id, audit_id, %cause,
            "driver-log write lost before commit");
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
            pause = (pause * 2).min(MAX_PAUSE);
            let mut connection = match timeout_at(deadline, self.pool.acquire()).await {
                Ok(Ok(connection)) => connection,
                Ok(Err(error)) if sqlite_is_busy(&error) => {
                    last_busy = error;
                    continue;
                }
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
        }
        Err(self.note_write_loss(table, kind, session_id, last_busy))
    }

    /// A channel caller with a session guard keeps its single SQLite attempt.
    /// Report an exhausted lock wait the same way as exhausted retries.
    pub(super) fn one_try_result(
        &self,
        table: &str,
        kind: &str,
        session_id: &str,
        result: Result<SqliteQueryResult, sqlx::Error>,
    ) -> Result<SqliteQueryResult> {
        match result {
            Err(error) if sqlite_is_busy(&error) => {
                Err(self.note_write_loss(table, kind, session_id, error))
            }
            result => Ok(result?),
        }
    }

    fn note_write_loss(
        &self,
        table: &str,
        kind: &str,
        session_id: &str,
        error: sqlx::Error,
    ) -> anyhow::Error {
        self.write_counters.lost.fetch_add(1, Relaxed);
        tracing::warn!(table, kind, session_id, %error, "database write lost to lock contention");
        anyhow::Error::new(error).context(WriteContentionLost)
    }

    #[cfg(test)]
    pub(crate) async fn wait_for_write_retries(&self, expected: u64) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while self.database_writes().writes_retried < expected {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the write must reach its retry while the writer is held");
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
                .unwrap();
        storage.create_session("test", "Test", None).await.unwrap();
        storage.ensure_session_roster("test", 1).await.unwrap();
        // Warm the lock holder and both concurrent metadata writers.
        let first = storage.pool.acquire().await.unwrap();
        let second = storage.pool.acquire().await.unwrap();
        let third = storage.pool.acquire().await.unwrap();
        drop((first, second, third));
        (dir, storage)
    }

    #[tokio::test]
    async fn classic_pool_does_not_use_sqlites_shared_page_cache_group() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Storage::open(&dir.path().join("classic.db")).await.unwrap();
        let options: Vec<String> = sqlx::query_scalar("PRAGMA compile_options")
            .fetch_all(storage.pool())
            .await
            .unwrap();
        assert!(!options.is_empty(), "SQLite must report its compile options");
        let enabled = options.iter().any(|option| option == "ENABLE_MEMORY_MANAGEMENT");
        assert_eq!(storage.database_writes().sqlite_memory_management, enabled);
        assert!(!enabled, "linked SQLite exposes ENABLE_MEMORY_MANAGEMENT");
    }

    async fn unlock_on_retry<T>(
        storage: &Storage,
        writer: sqlx::Transaction<'static, Sqlite>,
        retries: u64,
        write: impl std::future::Future<Output = T>,
    ) -> T {
        tokio::pin!(write);
        let early = tokio::select! {
            result = &mut write => Some(result),
            () = storage.wait_for_write_retries(retries) => None,
        };
        writer.rollback().await.unwrap();
        match early {
            Some(result) => result,
            None => write.await,
        }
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
        let posted =
            unlock_on_retry(&storage, writer, 1, storage.insert_control_event(&event)).await;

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
        let ids = unlock_on_retry(&storage, writer, 1, async {
            let mut ids = Vec::new();
            for text in bodies {
                let posted = storage
                    .post_pump_row("test", Some(&participant.slug), "text", text)
                    .await
                    .unwrap();
                ids.push(posted.message_id());
            }
            ids
        })
        .await;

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
        let (reading, conversation) = unlock_on_retry(&storage, writer, 2, async {
            tokio::join!(
                storage.record_context_reading("test", &participant.slug, &report),
                storage.set_participant_claude_id("test", participant.id, "test-thread"),
            )
        })
        .await;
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
    async fn ordinary_channel_write_contention_counts_the_loss_without_retrying() {
        let (_dir, storage) = fixture().await;
        let storage = storage.with_write_retry_window(Duration::from_millis(500));
        let writer = storage.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let result = storage
            .post_to_channel_verbatim("test", "user", None, "text", "send", None)
            .await;
        writer.rollback().await.unwrap();
        let error = result.unwrap_err();
        assert!(error.is::<WriteContentionLost>(), "{error:#}");
        assert!(sqlite_lock_contention(&error), "{error:#}");
        assert_eq!(storage.database_writes().writes_retried, 0);
        assert_eq!(storage.database_writes().writes_lost, 1);
        assert_eq!(storage.latest_message_id("test").await.unwrap(), 0);
    }

    #[tokio::test]
    async fn replacement_connection_write_contention_uses_the_full_retry_window() {
        use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
        use sqlx::{Connection, SqliteConnection};
        use std::sync::{atomic::AtomicBool, Arc};

        let (dir, storage) = fixture().await;
        let retire = Arc::new(AtomicBool::new(false));
        let options = SqliteConnectOptions::new()
            .filename(dir.path().join("classic.db"))
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_millis(15));
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .after_release({
                let retire = retire.clone();
                move |_, _| {
                    let keep = !retire.swap(false, Relaxed);
                    Box::pin(async move { Ok(keep) })
                }
            })
            .connect_with(options.clone())
            .await
            .unwrap();
        let writer = storage.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();

        // This PRAGMA runs while establishing a new connection. Verify that
        // it really gives a lock error with the other connection's writer held.
        let replacement = options.pragma("user_version", "1");
        let error = SqliteConnection::connect_with(&replacement)
            .await
            .err()
            .expect("the replacement cannot take the writer");
        assert!(sqlite_is_busy(&error), "{error}");

        let window = Duration::from_millis(500);
        let mut storage = storage.with_write_retry_window(window);
        pool.set_connect_options(replacement);
        retire.store(true, Relaxed);
        storage.pool = pool;
        let started = Instant::now();
        let result = storage.insert_control_event(&journal_event()).await;
        let elapsed = started.elapsed();
        writer.rollback().await.unwrap();
        let error = result.unwrap_err();
        assert!(error.is::<WriteContentionLost>(), "{error:#}");
        assert!(elapsed >= window, "ended early after {elapsed:?}");
        assert!(
            !retire.load(Relaxed),
            "the warm connection was used and retired"
        );
        assert_eq!(storage.database_writes().writes_retried, 0);
        assert_eq!(storage.database_writes().writes_lost, 1);
    }

    #[tokio::test]
    async fn expired_write_contention_counts_the_loss_but_other_errors_do_not() {
        let (_dir, storage) = fixture().await;
        let storage = storage.with_write_retry_window(Duration::from_secs(1));
        let writer = storage.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let error = storage
            .insert_control_event(&journal_event())
            .await
            .unwrap_err();
        assert!(error.is::<WriteContentionLost>(), "{error:#}");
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
        assert!(!error.is::<WriteContentionLost>(), "{error:#}");
        assert_eq!(storage.database_writes().writes_retried, 1);
        assert_eq!(storage.database_writes().writes_lost, 1);
        let rows: Vec<i64> = sqlx::query_scalar("SELECT id FROM control_events")
            .fetch_all(&storage.pool)
            .await
            .unwrap();
        assert_eq!(rows, [42]);
    }
}
