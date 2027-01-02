//! Opt-in classic SQLite measurements. All data is generated in a temp
//! directory, and there is no argument that can name an existing database.

use super::*;
use crate::signaling::SignalingBridge;
use sqlx::{Connection, Sqlite, SqliteConnection, Transaction};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;
use tokio::{task::JoinSet, time::Instant};
use tracing::field::{Field, Visit};
use tracing_subscriber::{layer::SubscriberExt, Layer};

const MESSAGE_BYTES: i64 = 1_800;
// The built-in general rules at the measured base are 25,842 bytes on
// their own. The prompt builder adds role prose, capabilities, project focus
// and optional instructions. Model a mix of 32, 48 and 64 KiB prompts.
const PROMPT_BYTES: i64 = 48 * 1024;
const HISTORY_SESSIONS: i64 = 750;
const CARDS: i64 = 5_268;
const WORKERS: [&str; 2] = ["worker-a", "worker-b"];
const RESTART_NOTICE: &str = "SELECT id FROM messages WHERE session_id=? AND participant_id IS NULL AND origin='system' AND kind='system_notice' AND substr(content,1,length(?))=? ORDER BY id LIMIT 1";
const OPEN_CARDS: &str =
    "SELECT t.choice_id, t.session_id, t.asked_at, t.status FROM session_tray t JOIN sessions s ON s.id = t.session_id \
     WHERE t.status IN ('pending', 'queued') AND s.closed_at IS NULL";
const GATE_EXISTS: &str = "SELECT EXISTS(SELECT 1 FROM session_tray t \
    WHERE t.session_id = ?1 AND t.status IN ('pending', 'queued') \
      AND NOT EXISTS (SELECT 1 FROM json_each(?2) g \
          WHERE t.choice_id = g.value OR t.choice_id GLOB 'unread-' || g.value || '-*'))";
const ADDRESSES: &str = "SELECT account_email_at_spawn FROM session_participants WHERE account_email_at_spawn IS NOT NULL \
     UNION SELECT email FROM account_marks WHERE email IS NOT NULL \
     UNION SELECT each.value FROM app_settings held, json_each(held.value) each WHERE held.key = 'account_addresses'";

struct Rig {
    _dir: tempfile::TempDir,
    file: PathBuf,
    storage: Storage,
    readers: SqlitePool,
    checkpoint: SqliteConnection,
    read: ReadQueries,
}

impl Rig {
    async fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("classic.db");
        let storage = Storage::open(&file).await?;
        let options = SqliteConnectOptions::new().filename(&file);
        // Separate client pool so we can distinguish eight live SQLite
        // snapshots from the classic application's eight checkout slots.
        let readers = SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(options.clone())
            .await?;
        let checkpoint =
            SqliteConnection::connect_with(&options.busy_timeout(Duration::from_millis(75)))
                .await?;
        Ok(Self {
            _dir: dir,
            file,
            storage,
            readers,
            checkpoint,
            read: ReadQueries::new(),
        })
    }

    async fn seed(&self, total: i64) -> Result<()> {
        let started = Instant::now();
        let db = self.storage.pool();
        for id in ["director", WORKERS[0], WORKERS[1]] {
            self.storage.create_session(id, id, None).await?;
        }
        sqlx::query(
            "WITH RECURSIVE nums(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM nums WHERE n < ?)
             INSERT INTO sessions (id, title, closed_at, archived)
             SELECT printf('history-%04d', n), 'Synthetic history',
                    CASE WHEN n > 60 THEN '2026-12-01T00:00:00Z' END, n > 60 FROM nums",
        )
        .bind(HISTORY_SESSIONS)
        .execute(db)
        .await?;
        let mut participants = 0;
        let mut cards = 0;
        for first in (1..=total).step_by(40_000) {
            let last = (first + 39_999).min(total);
            sqlx::query(
                "WITH RECURSIVE nums(n) AS (VALUES(?1) UNION ALL SELECT n+1 FROM nums WHERE n < ?2),
                 payload(body) AS (SELECT printf('%0*d', ?3, 0))
                 INSERT INTO messages (session_id, origin, author, kind, content, created_at)
                 SELECT CASE n % 4 WHEN 0 THEN 'worker-a' WHEN 1 THEN 'worker-b'
                             ELSE printf('history-%04d', 1 + ((n / 6400) * 3 + n / 4 % 3) % ?4) END,
                        CASE WHEN (n / 4 + n % 4) % 16 = 0 THEN 'system' ELSE 'participant' END,
                        'user', CASE WHEN (n / 4 + n % 4) % 16 = 0 THEN 'system_notice' ELSE 'text' END,
                        body, '2026-12-01T00:00:00.000Z' FROM nums CROSS JOIN payload",
            ).bind(first).bind(last).bind(MESSAGE_BYTES).bind(HISTORY_SESSIONS).execute(db).await?;
            let next_participants = last * (HISTORY_SESSIONS + 3) / total;
            sqlx::query(
                "WITH selected AS (SELECT id, rowid FROM sessions
                    WHERE id LIKE 'history-%' OR id IN ('director', 'worker-a', 'worker-b')
                    ORDER BY rowid LIMIT ?2 OFFSET ?3)
                 INSERT INTO session_participants (session_id, slug, display_name, capabilities, prompt, account_email_at_spawn, turn_position)
                 SELECT s.id, 'agent-' || n, 'Synthetic participant',
                        CASE WHEN s.id = 'director' THEN '[\"control_bot_hq\"]' ELSE '[]' END,
                        printf('%0*d', ?1 + ((s.rowid + n) % 3 - 1) * 16384, 0),
                        printf('rig-%d@example.invalid', (s.rowid + n) % 8), n - 1
                   FROM selected s CROSS JOIN (SELECT 1 AS n UNION ALL SELECT 2)",
            ).bind(PROMPT_BYTES).bind(next_participants - participants).bind(participants).execute(db).await?;
            participants = next_participants;

            let next_cards = last * CARDS / total;
            if next_cards > cards {
                sqlx::query(
                    "WITH RECURSIVE nums(n) AS (VALUES (?1) UNION ALL SELECT n+1 FROM nums WHERE n < ?2),
                     widths AS (SELECT n, n / 10 + n % 10 AS width_key FROM nums),
                     bodies AS (SELECT n, CASE WHEN width_key % 100 = 0 THEN printf('%0*d',65536,0)
                          WHEN width_key % 5 = 0 THEN printf('%0*d',8192,0)
                          WHEN width_key % 2 = 0 THEN printf('%0*d',1024,0) END AS body FROM widths)
                     INSERT INTO session_tray (session_id, choice_id, agent, kind, prompt, command_text, status,
                         asked_at, answered_at, decision_actor_json, picked_option, run_started_at)
                     SELECT CASE WHEN n = 1 OR n % 10 = 0 THEN 'worker-a'
                                 WHEN n = 2 OR n % 10 = 1 THEN 'worker-b'
                                 ELSE printf('history-%04d', 1 + (n / 10 + n % 10 - 2) % ?4) END,
                            printf('card-%d', n), 'agent-1', 'approval', COALESCE(body, printf('%0*d',384,0)), body,
                            CASE WHEN n <= 2 THEN 'pending' WHEN n % 97 = 0 THEN 'queued' ELSE 'answered' END,
                            CASE WHEN n <= 202 THEN '2026-11-01T00:00:00.000Z' ELSE ?3 END,
                            CASE WHEN n BETWEEN 3 AND 202 THEN '2026-11-02T00:00:00.000Z'
                                 WHEN n > 202 AND n % 97 <> 0 THEN ?3 END,
                            CASE WHEN n % 2 = 0 AND n > 2 THEN '{\"session_id\":\"director\"}' END,
                            CASE WHEN n > 2 AND n % 97 <> 0 AND body IS NOT NULL THEN 'Approve' END,
                            CASE WHEN n > 2 AND n % 97 <> 0 AND body IS NOT NULL THEN ?3 END FROM bodies",
             ).bind(cards + 1).bind(next_cards).bind(now_utc()).bind(HISTORY_SESSIONS).execute(db).await?;
                cards = next_cards;
            }
        }
        sqlx::query(
            "INSERT INTO delegated_messages (source_session, source_participant, request_id, target_session, content_sha256, message_id)
             SELECT 'director', 1, printf('instruction-%d', id), session_id, 'fixture', id
             FROM messages WHERE id % 1024 < 4",
        ).execute(db).await?;
        // Historical gate rows exercised during full scans are finished,
        // never scheduled or eligible for execution.
        sqlx::query(
            "UPDATE session_tray SET result_row_id =
                    (SELECT MIN(m.id) FROM messages m WHERE m.session_id = session_tray.session_id)
                    WHERE picked_option = 'Approve' AND run_started_at IS NOT NULL",
        )
        .execute(db)
        .await?;
        // Steady-state address preservation normally finds the values already retained.
        sqlx::query("INSERT INTO app_settings (key, value) SELECT 'account_addresses', json_group_array(email)
                    FROM (SELECT DISTINCT account_email_at_spawn AS email FROM session_participants WHERE account_email_at_spawn IS NOT NULL)")
            .execute(db).await?;
        sqlx::query(
            "INSERT INTO control_events (at, session_id, kind, ref_id)
             SELECT created_at, session_id, 'message', CAST(id AS TEXT) FROM messages WHERE (id / 4 + id % 4 * 16) % 64 = 0",
        ).execute(db).await?;
        let counts: (i64, i64, i64, i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM sessions), (SELECT count(*) FROM messages),
            (SELECT count(*) FROM session_participants), (SELECT count(*) FROM session_tray),
            (SELECT count(*) FROM delegated_messages), (SELECT count(*) FROM control_events)",
        )
        .fetch_one(db)
        .await?;
        assert_eq!(counts.1, total);
        assert_eq!(counts.3, CARDS);
        let worker_rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM messages WHERE session_id = 'worker-a'")
                .fetch_one(db)
                .await?;
        println!("seed sessions/messages/participants/cards/directions/events={counts:?} db_bytes={} worker_a_rows={worker_rows} message_bytes={MESSAGE_BYTES} card_body_bytes=384/1024/8192/65536 prompt_center_bytes={PROMPT_BYTES} prompt_range_bytes=32768..65536 seconds={:.3}",
            self.file.metadata()?.len(), started.elapsed().as_secs_f64());
        Ok(())
    }

    fn wal_bytes(&self) -> u64 {
        let wal = self.file.with_file_name("classic.db-wal");
        wal.metadata().map_or(0, |metadata| metadata.len())
    }

    async fn checkpoint(&mut self, stage: &str, mode: &str) -> Result<(i64, i64, i64)> {
        let sql = match mode {
            "passive" => "PRAGMA wal_checkpoint(PASSIVE)",
            "truncate" => "PRAGMA wal_checkpoint(TRUNCATE)",
            _ => unreachable!("fixed checkpoint modes"),
        };
        let before = self.wal_bytes();
        let started = Instant::now();
        let result = sqlx::query_as(sql).fetch_one(&mut self.checkpoint).await?;
        println!("checkpoint {stage}/{mode} busy_log_checkpointed={result:?} bytes={before}->{} ms={:.2}", self.wal_bytes(), ms(started.elapsed()));
        Ok(result)
    }

    async fn snapshot(&self) -> Result<Transaction<'static, Sqlite>> {
        let mut reader = self.readers.begin().await?;
        // BEGIN alone does not establish a page snapshot.
        sqlx::query_scalar::<_, i64>("SELECT max(id) FROM messages")
            .fetch_one(&mut *reader)
            .await?;
        Ok(reader)
    }

    async fn batch(&self, start: usize, end: usize) -> Result<()> {
        let started = Instant::now();
        let body = "w".repeat(MESSAGE_BYTES as usize);
        let (channel, journal) = tokio::join!(
            async {
                for n in start..end {
                    self.storage
                        .post_to_channel(
                            WORKERS[n % 2],
                            "participant",
                            Some("agent-1"),
                            "text",
                            body.as_str(),
                            None,
                        )
                        .await?;
                }
                Ok::<_, anyhow::Error>(())
            },
            async {
                for n in start..end {
                    self.storage
                        .insert_control_event(&NewControlEvent {
                            session_id: WORKERS[n % 2].into(),
                            kind: "message".into(),
                            ref_id: Some(format!("rig-{n}")),
                            ..Default::default()
                        })
                        .await?;
                }
                Ok::<_, anyhow::Error>(())
            },
        );
        channel?;
        journal?;
        println!(
            "grow {start}..{end} each channel+journal wal_bytes={} elapsed_ms={:.2}",
            self.wal_bytes(),
            ms(started.elapsed())
        );
        Ok(())
    }

    async fn sample_snapshots(
        &self,
        stage: &str,
        snapshots: Vec<Transaction<'static, Sqlite>>,
    ) -> Result<Vec<Transaction<'static, Sqlite>>> {
        let mut tasks = JoinSet::new();
        for (reader_id, mut reader) in snapshots.into_iter().enumerate() {
            let read = self.read.clone();
            tasks.spawn(async move {
                let mut samples = Vec::new();
                for _ in 0..4 {
                    for &query in QUERIES {
                        let before = cache_counts(&mut reader).await?;
                        let start = Instant::now();
                        read.one(query, &mut reader, WORKERS[reader_id % 2], "card-1")
                            .await?;
                        let elapsed = start.elapsed();
                        let after = cache_counts(&mut reader).await?;
                        samples.push((query, elapsed, after.0 - before.0, after.1 - before.1));
                    }
                }
                Ok::<_, anyhow::Error>((reader_id, reader, samples))
            });
        }
        let mut new = Vec::new();
        let mut timing = BTreeMap::<Query, Vec<Duration>>::new();
        let mut cache = BTreeMap::<Query, (i64, i64)>::new();
        let mut oldest = BTreeMap::<Query, Vec<Duration>>::new();
        let mut rotated = BTreeMap::<Query, Vec<Duration>>::new();
        while let Some(joined) = tasks.join_next().await {
            let (index, reader, samples) = joined??;
            new.push((index, reader));
            for (query, elapsed, hits, misses) in samples {
                let entry = cache.entry(query).or_default();
                entry.0 += i64::from(hits);
                entry.1 += i64::from(misses);
                timing.entry(query).or_default().push(elapsed);
                let book = if index == 0 {
                    &mut oldest
                } else {
                    &mut rotated
                };
                book.entry(query).or_default().push(elapsed);
            }
        }
        new.sort_unstable_by_key(|(index, _)| *index);
        for (query, mut values) in timing {
            print_latency(stage, query.label(), &mut values);
            let (hits, misses) = cache[&query];
            println!(
                "pager {stage}/{} cache_hits={} cache_misses={} mean_references={:.2}",
                query.label(),
                hits,
                misses,
                (hits + misses) as f64 / values.len() as f64
            );
            if stage.starts_with("pinned-") {
                print_latency(
                    &format!("{stage}/oldest"),
                    query.label(),
                    oldest.get_mut(&query).unwrap(),
                );
                print_latency(
                    &format!("{stage}/rotated"),
                    query.label(),
                    rotated.get_mut(&query).unwrap(),
                );
            }
        }
        Ok(new.into_iter().map(|(_, reader)| reader).collect())
    }

    async fn staggered(&mut self, per_step: usize) -> Result<()> {
        let mut current = Vec::new();
        for _ in 0..8 {
            current.push(self.snapshot().await?);
        }
        let start = self.wal_bytes();
        let mut peak = start;
        for step in 0..24 {
            let oldest = current.remove(0);
            let (written, replacement) =
                tokio::join!(self.batch(step * per_step, (step + 1) * per_step), async {
                    oldest.commit().await?;
                    self.snapshot().await
                },);
            written?;
            current.push(replacement?);
            let stage = format!("staggered-{step}");
            peak = peak.max(self.wal_bytes());
            self.checkpoint(&stage, "passive").await?;
        }
        println!(
            "staggered wal_start_bytes={start} wal_end_bytes={} wal_peak_sample_bytes={peak}",
            self.wal_bytes()
        );
        for reader in current {
            reader.commit().await?;
        }
        assert_eq!(
            self.checkpoint("staggered-gap", "truncate").await?,
            (0, 0, 0)
        );
        Ok(())
    }

    async fn probe_clones(&self) -> Result<()> {
        for (number, label) in [
            "restart_notice",
            "keep_addresses",
            "controllers",
            "scheduled",
        ]
        .into_iter()
        .enumerate()
        {
            let path = self.file.with_file_name(format!("clone-{number}.db"));
            if let Err(error) = clone_file(&self.file, &path) {
                println!("first-read clone unavailable: {error}");
                return Ok(());
            }
            let mut conn = SqliteConnection::connect_with(
                &SqliteConnectOptions::new().filename(&path).read_only(true),
            )
            .await?;
            for pass in ["first", "repeat"] {
                let before = cache_counts(&mut conn).await?;
                let started = Instant::now();
                match label {
                    "restart_notice" => {
                        sqlx::query(RESTART_NOTICE)
                            .bind(WORKERS[0])
                            .bind("[absent]")
                            .bind("[absent]")
                            .fetch_optional(&mut conn)
                            .await?;
                    }
                    // The fixture has already retained every participant
                    // address, so the query should not write on the clone.
                    "keep_addresses" => Storage::keep_recorded_addresses(&mut conn).await?,
                    "controllers" => {
                        self.read
                            .one(Query::Controllers, &mut conn, WORKERS[0], "")
                            .await?
                    }
                    _ => {
                        self.read
                            .one(Query::DueGates, &mut conn, WORKERS[0], "")
                            .await?
                    }
                }
                let elapsed = started.elapsed();
                let after = cache_counts(&mut conn).await?;
                println!("clone-first-read {label}/{pass} ms={:.2} cache_hits={} cache_misses={} (OS cache not controlled)",
                    ms(elapsed), after.0 - before.0, after.1 - before.1);
            }
            conn.close().await?;
            std::fs::remove_file(path)?;
        }
        Ok(())
    }

    async fn writer_reads(&self, stage: &str) -> Result<()> {
        for label in [
            "restart_notice",
            "keep_addresses",
            "controllers",
            "newest_instruction",
        ] {
            let mut values = Vec::new();
            for _ in 0..4 {
                let mut tx = self.storage.pool().begin_with("BEGIN IMMEDIATE").await?;
                let start = Instant::now();
                match label {
                    "restart_notice" => {
                        let notice: Option<i64> = sqlx::query_scalar(RESTART_NOTICE)
                            .bind(WORKERS[0])
                            .bind("[synthetic absent restart]")
                            .bind("[synthetic absent restart]")
                            .fetch_optional(&mut *tx)
                            .await?;
                        assert!(notice.is_none());
                    }
                    "keep_addresses" => Storage::keep_recorded_addresses(&mut tx).await?,
                    "controllers" => {
                        Storage::session_drivers_open_on(&mut tx).await?;
                    }
                    _ => {
                        Storage::session_directed_by_on(&mut tx, WORKERS[0]).await?;
                    }
                }
                values.push(start.elapsed());
                tx.rollback().await?;
            }
            print_latency(&format!("writer/{stage}"), label, &mut values);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Query {
    Controllers,
    Tray,
    Pending,
    Standing,
    StandingAll,
    GateIds,
    QueuedIds,
    DueGates,
    AutoGates,
    Direction,
    Addresses,
}

const QUERIES: &[Query] = &[
    Query::Controllers,
    Query::Tray,
    Query::Pending,
    Query::Standing,
    Query::StandingAll,
    Query::GateIds,
    Query::QueuedIds,
    Query::DueGates,
    Query::AutoGates,
    Query::Direction,
    Query::Addresses,
];

impl Query {
    fn label(self) -> &'static str {
        match self {
            Self::Controllers => "controllers",
            Self::Tray => "tray_rows",
            Self::Pending => "pending_exists",
            Self::Standing => "standing_card",
            Self::StandingAll => "standing_cards_all",
            Self::GateIds => "gate_ids",
            Self::QueuedIds => "queued_gate_ids",
            Self::DueGates => "due_scheduled_gates",
            Self::AutoGates => "reviewed_auto_gates",
            Self::Direction => "newest_instruction",
            Self::Addresses => "addresses",
        }
    }
}

#[derive(Clone)]
struct ReadQueries {
    tray: Arc<str>,
    gate_ids: Arc<str>,
    standing: Arc<str>,
    due: Arc<str>,
    auto: Arc<str>,
}

impl ReadQueries {
    fn new() -> Self {
        let columns = include_str!("tray.rs")
            .split_once("const TRAY_COLUMNS: &str = \"")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap()
            .replace("\\\n", "");
        Self {
            tray: format!("SELECT {columns} FROM session_tray WHERE status = 'pending' AND session_id IN (SELECT id FROM sessions WHERE closed_at IS NULL) ORDER BY id ASC").into(),
            gate_ids: format!("SELECT choice_id FROM session_tray WHERE session_id = ? AND status = 'pending' AND (kind = 'approval' OR kind = 'close' OR options_json = '{GATE_OPTIONS_JSON}')").into(),
            standing: format!("{OPEN_CARDS} AND t.choice_id = ?").into(),
            due: format!("SELECT {columns} FROM session_tray WHERE status = 'answered' AND picked_option = 'Approve' AND command_text IS NOT NULL
                AND run_not_before IS NOT NULL AND run_not_before <= ? AND result_row_id IS NULL AND run_refusal IS NULL AND run_started_at IS NULL
                ORDER BY run_not_before ASC, id ASC").into(),
            auto: format!("SELECT {columns} FROM session_tray WHERE status = 'queued' AND kind = 'approval' AND approval_required = 0
                AND reviewed_at IS NOT NULL AND run_started_at IS NULL AND run_refusal IS NULL AND result_row_id IS NULL
                AND command_text IS NOT NULL AND exec_kind IS NULL AND urgent_reason IS NULL AND run_not_before IS NULL AND run_not_after IS NULL
                AND EXISTS (SELECT 1 FROM sessions s WHERE s.id = session_tray.session_id AND s.closed_at IS NULL) ORDER BY id").into(),
        }
    }

    async fn one(
        &self,
        query: Query,
        conn: &mut SqliteConnection,
        session: &str,
        choice: &str,
    ) -> Result<()> {
        match query {
            Query::Controllers => {
                Storage::session_drivers_open_on(conn).await?;
            }
            Query::Tray => {
                sqlx::query(&self.tray).fetch_all(conn).await?;
            }
            Query::Pending => {
                sqlx::query(GATE_EXISTS)
                    .bind(session)
                    .bind("[]")
                    .fetch_one(conn)
                    .await?;
            }
            Query::Standing => {
                sqlx::query(&self.standing)
                    .bind(choice)
                    .fetch_all(conn)
                    .await?;
            }
            Query::StandingAll => {
                sqlx::query(OPEN_CARDS).fetch_all(conn).await?;
            }
            Query::QueuedIds => {
                sqlx::query("SELECT choice_id FROM session_tray WHERE status = 'queued'")
                    .fetch_all(conn)
                    .await?;
            }
            Query::DueGates => {
                sqlx::query(&self.due).bind("9999").fetch_all(conn).await?;
            }
            Query::AutoGates => {
                sqlx::query(&self.auto).fetch_all(conn).await?;
            }
            Query::GateIds => {
                sqlx::query(&self.gate_ids)
                    .bind(session)
                    .fetch_all(conn)
                    .await?;
            }
            Query::Direction => {
                Storage::session_directed_by_on(conn, session).await?;
            }
            Query::Addresses => {
                sqlx::query(ADDRESSES).fetch_all(conn).await?;
            }
        }
        Ok(())
    }
}

async fn cache_counts(conn: &mut SqliteConnection) -> Result<(i32, i32, i32)> {
    use libsqlite3_sys as ffi;

    let mut handle = conn.lock_handle().await?;
    let raw = handle.as_raw_handle();
    let read = |op| -> Result<i32> {
        let mut current = 0;
        let mut high_water = 0;
        // SAFETY: SQLx exclusively locks the live SQLite connection. The
        // output pointers refer to local c_ints for the duration of the call.
        let rc =
            unsafe { ffi::sqlite3_db_status(raw.as_ptr(), op, &mut current, &mut high_water, 0) };
        anyhow::ensure!(rc == ffi::SQLITE_OK, "SQLite pager counter returned {rc}");
        Ok(current)
    };
    Ok((
        read(ffi::SQLITE_DBSTATUS_CACHE_HIT)?,
        read(ffi::SQLITE_DBSTATUS_CACHE_MISS)?,
        read(ffi::SQLITE_DBSTATUS_CACHE_USED)?,
    ))
}

#[cfg(target_os = "macos")]
fn clone_file(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both paths are valid C strings on this filesystem. clonefile
    // creates a separate inode, preserving the source as it is.
    if unsafe { libc::clonefile(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "macos"))]
fn clone_file(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

fn ms(elapsed: Duration) -> f64 {
    elapsed.as_secs_f64() * 1_000.0
}

fn print_latency(stage: &str, label: &str, values: &mut [Duration]) {
    values.sort_unstable();
    let last = values.len() - 1;
    println!(
        "read {stage}/{label} n={} p50_ms={:.3} p95_ms={:.3} max_ms={:.3}",
        values.len(),
        ms(values[last / 2]),
        ms(values[(values.len() * 95).div_ceil(100) - 1]),
        ms(values[last])
    );
}

type RequestCounts = Arc<Mutex<BTreeMap<(&'static str, &'static str), usize>>>;

fn count_request(counts: &RequestCounts, source: &'static str, query: &'static str) {
    *counts.lock().unwrap().entry((source, query)).or_default() += 1;
}

#[derive(Clone, Default)]
struct SqlCounts(Arc<Mutex<BTreeMap<&'static str, usize>>>);

#[derive(Default)]
struct SqlSummary {
    summary: String,
    statement: String,
}

impl Visit for SqlSummary {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "summary" => self.summary = format!("{value:?}"),
            "db.statement" => self.statement = format!("{value:?}"),
            _ => {}
        }
    }
}

impl<S: tracing::Subscriber> Layer<S> for SqlCounts {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() != "sqlx::query" {
            return;
        }
        let mut sql = SqlSummary::default();
        event.record(&mut sql);
        let summary = sql.summary.trim_start_matches('"');
        let statement = &sql.statement;
        let label = if summary.starts_with("WITH controllers AS") {
            "controllers"
        } else if summary.starts_with("SELECT s.*, substr(m.content,")
            && statement.contains("AS last_message")
        {
            "session_previews"
        } else if summary.starts_with("SELECT id, session_id, choice_id") {
            if statement.contains("run_not_before <=") {
                "due_scheduled_gates"
            } else if statement.contains("reviewed_at IS NOT NULL") {
                "reviewed_auto_gates"
            } else if statement.contains("body_row_id IS NOT NULL")
                && statement.contains("reviewed_at IS NULL")
            {
                "gates_waiting_for_read"
            } else if statement.contains("pinned_scripts IS NOT NULL") {
                "pending_gates_with_pins"
            } else {
                "other_tray_rows"
            }
        } else if summary.starts_with("SELECT EXISTS(SELECT 1 FROM") {
            if statement.contains("json_each(?2)") {
                "pending_tray_besides"
            } else {
                "other_exists"
            }
        } else if summary.starts_with("SELECT t.choice_id, t.session_id, t.asked_at") {
            "standing_card"
        } else if summary.starts_with("SELECT choice_id FROM session_tray") {
            if statement.contains("WHERE status = 'queued'") {
                "queued_gate_ids"
            } else {
                "pending_gate_ids"
            }
        } else if summary.starts_with("SELECT who, session FROM") {
            "newest_instruction"
        } else if summary.starts_with("SELECT account_email_at_spawn FROM") {
            if statement.contains("EXCEPT") {
                "keep_addresses"
            } else {
                "recorded_addresses"
            }
        } else {
            return;
        };
        *self.0.lock().unwrap().entry(label).or_default() += 1;
    }
}

async fn read_window(
    storage: Storage,
    counts: RequestCounts,
    in_flight: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
) -> Result<()> {
    let active = in_flight.fetch_add(1, Ordering::Relaxed) + 1;
    peak.fetch_max(active, Ordering::Relaxed);
    count_request(&counts, "window/desk", "controllers");
    count_request(&counts, "window/desk", "session_previews");
    let result = tokio::try_join!(
        storage.session_drivers_open(),
        storage.list_active_sessions_with_preview()
    );
    in_flight.fetch_sub(1, Ordering::Relaxed);
    result?;
    Ok(())
}

async fn run_worker(
    storage: Storage,
    bridge: Arc<SignalingBridge>,
    read: ReadQueries,
    counts: RequestCounts,
    session: &'static str,
    until: Instant,
) -> Result<()> {
    let mut ticker = tokio::time::interval(Duration::from_millis(200));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut event = 0;
    loop {
        ticker.tick().await;
        if Instant::now() >= until {
            break;
        }
        let row = storage
            .post_to_channel(
                session,
                "participant",
                Some("agent-1"),
                "text",
                "two-session replay",
                None,
            )
            .await?;
        bridge.notify_message_persisted(Arc::from(session), row.message_id());
        event += 1;

        // One scripted clean turn per 25 messages. These are controlled
        // inputs, not a claim that real participants turn on a five-second clock.
        if event % 25 == 0 {
            count_request(&counts, "host/turn", "gate_ids");
            storage.pending_gate_ids(session).await?;
            count_request(&counts, "host/turn", "addresses");
            storage
                .clear_account_marks_before("synthetic", "", "synthetic", chrono::Utc::now())
                .await?;
        }
        if event % 30 == 0 {
            let choice = if session == WORKERS[0] {
                "card-1"
            } else {
                "card-2"
            };
            let mut conn = storage.pool().acquire().await?;
            count_request(&counts, "host/card", "standing_card");
            read.one(Query::Standing, &mut conn, session, choice)
                .await?;
            drop(conn);
            count_request(&counts, "window/card", "tray_rows");
            bridge.list_pending_tray_open().await?;
        }
        if event % 75 == 0 {
            count_request(&counts, "host/tell_driver", "controllers");
            storage
                .insert_line_for_driver(
                    &NewControlEvent {
                        session_id: session.into(),
                        kind: FOR_DRIVER_KIND.into(),
                        agent: Some("agent-1".into()),
                        detail: Some("synthetic update".into()),
                        ..Default::default()
                    },
                    chrono::Utc::now(),
                )
                .await?;
            let mut conn = storage.pool().acquire().await?;
            count_request(&counts, "host/direction", "newest_instruction");
            Storage::session_directed_by_on(&mut conn, session).await?;
        }
    }
    println!("replay {session} messages={event}");
    Ok(())
}

async fn replay(rig: &Rig, duration: Duration) -> Result<()> {
    let sql = SqlCounts::default();
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(sql.clone()))?;
    let bridge = SignalingBridge::new();
    assert!(rig.storage.due_scheduled_gates("9999").await?.is_empty());
    assert!(rig.storage.reviewed_auto_gates().await?.is_empty());
    bridge.set_storage(rig.storage.clone()).await;
    bridge.spawn_control_event_journal().await?;
    let sql_started = {
        let mut observed = sql.0.lock().unwrap();
        observed.clear();
        Instant::now()
    };
    // The production ten-second host loop drives scheduled/automatic gate
    // and review reads. Fixtures contain placeholder command text, but no
    // card is approved for a window or reviewed for automatic execution.
    bridge.spawn_scheduled_gate_runner();

    // Source pins make a cadence change fail this opt-in run instead of
    // silently comparing against an obsolete window.
    assert!(include_str!("../../frontend/src/relay/useRelayData.ts")
        .contains("PREVIEW_REFRESH_MS = 2500"));
    assert!(include_str!("../../frontend/src/hooks/useSessionHalts.ts")
        .contains("HALT_REFRESH_MS = 30_000"));
    let counts = RequestCounts::default();
    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let mut tasks = JoinSet::new();
    let started = Instant::now();
    let start_wal = rig.wal_bytes();
    let until = started + duration;
    for session in WORKERS {
        tasks.spawn(run_worker(
            rig.storage.clone(),
            bridge.clone(),
            rig.read.clone(),
            counts.clone(),
            session,
            until,
        ));
    }
    let periodic = {
        let storage = rig.storage.clone();
        let counts = counts.clone();
        let in_flight = in_flight.clone();
        let peak = peak.clone();
        async move {
            let at = started + Duration::from_secs(30);
            if at < until {
                tokio::time::sleep_until(at).await;
                count_request(&counts, "window/poll", "controllers");
                let active = in_flight.fetch_add(1, Ordering::Relaxed) + 1;
                peak.fetch_max(active, Ordering::Relaxed);
                let result = storage.session_drivers_open().await;
                in_flight.fetch_sub(1, Ordering::Relaxed);
                result?;
            }
            Ok::<_, anyhow::Error>(())
        }
    };
    tasks.spawn(periodic);

    // With continuous message batches the leading/trailing Desk throttle
    // emits one request every 2.5 s. Dispatch independently of prior reads.
    let mut desk = tokio::time::interval_at(started, Duration::from_millis(2_500));
    desk.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut wal_sample = tokio::time::interval(Duration::from_millis(250));
    let mut peak_wal = start_wal;
    loop {
        tokio::select! {
            biased;
            () = tokio::time::sleep_until(until) => break,
            _ = desk.tick() => {
                tasks.spawn(read_window(rig.storage.clone(), counts.clone(), in_flight.clone(), peak.clone()));
            }
            _ = wal_sample.tick() => peak_wal = peak_wal.max(rig.wal_bytes()),
        }
    }
    // SQL events describe statements that completed. Keep the observation
    // window and snapshot together, before waiting for in-flight requests.
    let (sql_in_window, observed_for) = {
        let mut observed = sql.0.lock().unwrap();
        (std::mem::take(&mut *observed), sql_started.elapsed())
    };
    while let Some(outcome) = tasks.join_next().await {
        outcome??;
    }
    // Wait until the last persisted channel row has passed through the
    // journal. Retention may purge old rows, but this marker is current.
    let marker = rig
        .storage
        .post_to_channel(
            WORKERS[0],
            "participant",
            Some("agent-1"),
            "text",
            "end of replay",
            None,
        )
        .await?
        .message_id();
    bridge.notify_message_persisted(Arc::from(WORKERS[0]), marker);
    let reference = marker.to_string();
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let recorded: Option<i64> = sqlx::query_scalar(
                "SELECT id FROM control_events WHERE session_id = ? AND kind = 'message' AND ref_id = ? LIMIT 1",
            ).bind(WORKERS[0]).bind(&reference).fetch_optional(rig.storage.pool()).await?;
            if recorded.is_some() { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    println!(
        "replay seconds={:.3} including_drain_seconds={:.3} peak_direction_requests={}",
        duration.as_secs_f64(),
        started.elapsed().as_secs_f64(),
        peak.load(Ordering::Relaxed)
    );
    let end_wal = rig.wal_bytes();
    println!("replay wal_start_bytes={start_wal} wal_end_bytes={end_wal} wal_peak_sample_bytes={} idle_watchdog_checks=0 (both workers active)", peak_wal.max(end_wal));
    println!("replay scripted: worker output every 200ms, turn every 25 rows, card every 30 rows, Driver note every 75 rows. Host scheduler uses its real timer.");
    for ((source, query), count) in counts.lock().unwrap().iter() {
        println!(
            "requests {source}/{query} n={count} per_s={:.3}",
            *count as f64 / duration.as_secs_f64()
        );
    }
    println!(
        "sql observation seconds={:.3} (excludes drain)",
        observed_for.as_secs_f64()
    );
    for (query, count) in sql_in_window {
        println!(
            "sql-replay {query} n={count} per_s={:.3}",
            count as f64 / observed_for.as_secs_f64()
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "generates a multi-GiB classic database and replays two working sessions"]
async fn classic_contention_rig() -> Result<()> {
    let smoke = std::env::var_os("BHQ_CONTENTION_RIG_SMOKE").is_some();
    let rig_size = if smoke { 12_000 } else { 1_600_000 };
    let mut rig = Rig::new().await?;
    rig.seed(rig_size).await?;

    let mut owned = Vec::new();
    for _ in 0..8 {
        owned.push(rig.storage.pool().acquire().await?);
    }
    let wait = Instant::now();
    let pending =
        tokio::time::timeout(Duration::from_millis(100), rig.storage.pool().acquire()).await;
    assert!(
        pending.is_err(),
        "the classic pool has only eight connections"
    );
    println!(
        "classic_pool slots=8 ninth_acquire_blocked_ms={:.2}",
        ms(wait.elapsed())
    );
    drop(owned);

    assert_eq!(rig.checkpoint("baseline", "truncate").await?, (0, 0, 0));
    let mut snapshots = Vec::new();
    for _ in 0..8 {
        snapshots.push(rig.snapshot().await?);
    }
    snapshots = rig.sample_snapshots("baseline", snapshots).await?;
    rig.writer_reads("baseline").await?;

    let mut start = 0;
    let stages = if smoke {
        [50, 200, 400]
    } else {
        [1_200, 5_000, 14_000]
    };
    for (index, end) in stages.into_iter().enumerate() {
        rig.batch(start, end).await?;
        start = end;
        let stage = format!("pinned-{index}");
        let passive = rig.checkpoint(&stage, "passive").await?;
        assert!(
            passive.1 > passive.2,
            "an old read snapshot must leave frames pinned"
        );
        assert_eq!(rig.checkpoint(&stage, "truncate").await?.0, 1);

        // Leave the original oldest snapshot pinned and rotate seven readers
        // to the new end mark before timing all eight against this WAL size.
        for reader in snapshots.drain(1..) {
            reader.commit().await?;
        }
        for _ in 1..8 {
            snapshots.push(rig.snapshot().await?);
        }
        snapshots = rig.sample_snapshots(&stage, snapshots).await?;
        rig.writer_reads(&stage).await?;
    }

    for reader in snapshots.drain(..) {
        reader.commit().await?;
    }
    assert_eq!(rig.checkpoint("gap", "truncate").await?, (0, 0, 0));
    assert_eq!(rig.wal_bytes(), 0);
    for _ in 0..8 {
        snapshots.push(rig.snapshot().await?);
    }
    for reader in rig.sample_snapshots("after-reset", snapshots).await? {
        reader.commit().await?;
    }
    rig.writer_reads("after-reset").await?;
    rig.probe_clones().await?;
    rig.staggered(if smoke { 15 } else { 200 }).await?;
    let started = Instant::now();
    let removed = rig
        .storage
        .purge_control_events("2027-01-01T00:00:00Z", CONTROL_EVENT_MAX_ROWS)
        .await?;
    println!(
        "maintenance journal_purge removed={removed} elapsed_ms={:.2}",
        ms(started.elapsed())
    );
    replay(&rig, Duration::from_secs(if smoke { 8 } else { 35 })).await?;
    let started = Instant::now();
    let tray = rig.storage.purge_resolved_tray(30).await?;
    println!(
        "maintenance tray_purge removed={} retained_old={} elapsed_ms={:.2}",
        tray.purged,
        tray.left.len(),
        ms(started.elapsed())
    );
    Ok(())
}

#[cfg(unix)]
fn process_rss_kib() -> Option<u64> {
    let output = crate::process::command("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse()
        .ok()
}

#[cfg(not(unix))]
fn process_rss_kib() -> Option<u64> {
    None
}

async fn cache_memory(width: usize, memory: &mut [Transaction<'static, Sqlite>]) -> Result<()> {
    assert_eq!(memory.len(), 8);
    let mut sqlite_bytes = 0i64;
    for conn in memory {
        sqlite_bytes += i64::from(cache_counts(conn).await?.2);
    }
    println!("cache-memory width={width} checked_out=8 sqlite_pager_bytes={sqlite_bytes} process_rss_kib={:?}",
        process_rss_kib());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "generates a multi-GiB database to compare classic-pool cache scaling"]
async fn classic_cache_scaling() -> Result<()> {
    let mut rig = Rig::new().await?;
    rig.seed(if std::env::var_os("BHQ_CONTENTION_RIG_SMOKE").is_some() {
        12_000
    } else {
        1_600_000
    })
    .await?;
    assert_eq!(
        rig.checkpoint("cache-scaling", "truncate").await?,
        (0, 0, 0)
    );
    let options: Vec<String> = sqlx::query_scalar("PRAGMA compile_options")
        .fetch_all(rig.storage.pool())
        .await?;
    let enabled = options
        .iter()
        .any(|option| option == "ENABLE_MEMORY_MANAGEMENT");
    println!("cache-build sqlite_memory_management={enabled}");

    // Hold all eight classic Storage connections throughout all widths. An
    // idle slot keeps its own cache, just as between requests in the app.
    let mut snapshots = Vec::new();
    for _ in 0..8 {
        snapshots.push(rig.storage.pool().begin().await?);
    }
    assert_eq!(rig.storage.pool().size(), 8);
    assert_eq!(rig.storage.pool().num_idle(), 0);
    cache_memory(0, &mut snapshots).await?;
    for width in [2, 4, 8] {
        let idle = snapshots.split_off(width);
        snapshots = rig
            .sample_snapshots(&format!("cache-{width}"), snapshots)
            .await?;
        snapshots.extend(idle);
        cache_memory(width, &mut snapshots).await?;
    }
    for reader in snapshots {
        reader.commit().await?;
    }
    Ok(())
}
