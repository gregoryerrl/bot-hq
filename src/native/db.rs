//! The native area's own database: `<data>/.local/native/native.db`.
//!
//! Kept apart from the app's main database on purpose. This area adds no
//! migration there, so a build without the area still boots on the same data.
//!
//! The schema is created in place and stamped with `PRAGMA user_version`. A
//! file stamped by a newer build is refused, not guessed at: the caller shows
//! the area as unavailable and the rest of the app is unaffected.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};

/// The schema this build reads and writes.
pub const SCHEMA_VERSION: i64 = 1;

/// Schema 1. Every statement is safe to run again on a database that has it.
///
/// Stored task status is the user's (or the Driver's) word about a task:
/// `idea`, `agreed`, `running`, `done`, `dropped`. What a session is doing
/// right now is observed, kept on its run (`sight`), and never a status.
const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS projects_native (
    project       TEXT PRIMARY KEY,
    checkout_path TEXT NOT NULL,
    remote_url    TEXT NOT NULL,
    git_rule      TEXT,
    max_running   INTEGER NOT NULL DEFAULT 3,
    created_at    TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tasks (
    id         INTEGER PRIMARY KEY,
    project    TEXT NOT NULL,
    number     INTEGER NOT NULL,
    file_path  TEXT NOT NULL,
    title      TEXT NOT NULL,
    status     TEXT NOT NULL CHECK (status IN ('idea','agreed','running','done','dropped')),
    status_by  TEXT,
    status_at  TEXT,
    hold       INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (project, number)
);

CREATE TABLE IF NOT EXISTS runs (
    id                   INTEGER PRIMARY KEY,
    task_id              INTEGER NOT NULL REFERENCES tasks(id),
    name_tag             TEXT NOT NULL UNIQUE,
    claude_session_id    TEXT UNIQUE,
    short_id             TEXT,
    base_commit          TEXT,
    launch_settings_path TEXT,
    transcript_path      TEXT,
    worktree_path        TEXT,
    branch               TEXT,
    sight                TEXT NOT NULL DEFAULT 'unknown'
                         CHECK (sight IN ('working','idle','waiting','no_process','gone','unknown')),
    waiting_for          TEXT,
    last_line            TEXT,
    last_seen_at         TEXT,
    started_at           TEXT,
    ended_at             TEXT
);

CREATE TABLE IF NOT EXISTS ops (
    id           INTEGER PRIMARY KEY,
    task_id      INTEGER NOT NULL,
    run_id       INTEGER,
    kind         TEXT NOT NULL CHECK (kind IN ('start','resume','deliver_now','stop','remove')),
    requested_by TEXT NOT NULL CHECK (requested_by IN ('user','driver')),
    payload      TEXT,
    state        TEXT NOT NULL CHECK (state IN ('queued','running','succeeded','failed','unknown')),
    outcome      TEXT,
    started_at   TEXT,
    finished_at  TEXT
);

CREATE TABLE IF NOT EXISTS follow_ups (
    id          INTEGER PRIMARY KEY,
    run_id      INTEGER NOT NULL REFERENCES runs(id),
    tag         TEXT NOT NULL UNIQUE,
    text        TEXT NOT NULL,
    from_actor  TEXT NOT NULL CHECK (from_actor IN ('user','driver')),
    state       TEXT NOT NULL CHECK (state IN ('queued','claimed','accepted','uncertain','cancelled')),
    claim_route TEXT CHECK (claim_route IN ('turn_end','resume')),
    claimed_at  TEXT,
    accepted_at TEXT,
    created_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS copies (
    id                INTEGER PRIMARY KEY,
    run_id            INTEGER NOT NULL,
    claude_session_id TEXT NOT NULL,
    cwd               TEXT,
    first_seen_at     TEXT,
    stopped_at        TEXT,
    note              TEXT
);

CREATE TABLE IF NOT EXISTS driver_turns (
    id         INTEGER PRIMARY KEY,
    project    TEXT NOT NULL,
    channel    TEXT NOT NULL,
    role       TEXT NOT NULL,
    text       TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS driver_requests (
    id          INTEGER PRIMARY KEY,
    project     TEXT NOT NULL,
    method      TEXT NOT NULL,
    body        TEXT NOT NULL,
    state       TEXT NOT NULL
                CHECK (state IN ('pending','answered_by_user','refused_unattended','unsupported')),
    answer      TEXT,
    created_at  TEXT NOT NULL,
    answered_at TEXT
);
"#;

/// The time as this database stores it: UTC, RFC 3339, to the millisecond.
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Create `dir` (and any missing parent) for this user only. The area keeps its
/// database, its launch files and its socket in such directories.
pub(crate) fn private_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
        // An existing directory keeps its mode through `create`; make it ours.
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("making {} private", dir.display()))?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(())
}

#[derive(Clone)]
pub struct NativeDb {
    pool: SqlitePool,
}

impl NativeDb {
    /// Where the database lives under the app's `.local` directory.
    pub fn file_under(local_dir: &Path) -> PathBuf {
        local_dir.join("native").join("native.db")
    }

    /// Open the database at `path`, creating its directory, the file and the
    /// schema when missing.
    pub async fn open(path: &Path) -> Result<Self> {
        let dir = path.parent().context("the native database path has no directory")?;
        private_dir(dir)?;
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(opts)
            .await
            .with_context(|| format!("opening the native database at {}", path.display()))?;
        Self::prepare(pool).await
    }

    /// An in-memory database with the schema, for tests.
    pub async fn memory() -> Result<Self> {
        let opts = SqliteConnectOptions::from_str("sqlite::memory:")?.foreign_keys(true);
        // One connection, never retired: the database lives in it.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await?;
        Self::prepare(pool).await
    }

    /// Create the schema on a new file, leave a current one alone, and refuse
    /// anything else.
    async fn prepare(pool: SqlitePool) -> Result<Self> {
        let found: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&pool)
            .await
            .context("reading the native schema version")?;
        if found == SCHEMA_VERSION {
            return Ok(Self { pool });
        }
        if found != 0 {
            pool.close().await;
            bail!(
                "the native database is at schema {found}; this build reads schema {SCHEMA_VERSION}. \
                 It was written by another build and is left untouched."
            );
        }
        // The stamp is written with the tables, so a stamped file is whole and
        // an unstamped one (a crash part way) is simply finished here.
        let mut tx = pool.begin().await.context("starting the native schema")?;
        sqlx::raw_sql(SCHEMA).execute(&mut *tx).await.context("creating the native schema")?;
        sqlx::query(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))
            .execute(&mut *tx)
            .await
            .context("stamping the native schema")?;
        tx.commit().await.context("saving the native schema")?;
        Ok(Self { pool })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Close every connection, so the file can be reopened or removed.
    pub async fn close(&self) {
        self.pool.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn version(db: &NativeDb) -> i64 {
        sqlx::query_scalar("PRAGMA user_version").fetch_one(db.pool()).await.unwrap()
    }

    /// The whole schema as SQLite holds it, in a stable order.
    async fn schema_text(db: &NativeDb) -> String {
        let rows: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT name, sql FROM sqlite_master ORDER BY type, name")
                .fetch_all(db.pool())
                .await
                .unwrap();
        rows.into_iter()
            .map(|(name, sql)| format!("{name}: {}", sql.unwrap_or_default()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    async fn task(db: &NativeDb, project: &str, number: i64, status: &str) -> Result<i64, sqlx::Error> {
        sqlx::query(
            "INSERT INTO tasks (project, number, file_path, title, status, created_at, updated_at)
             VALUES (?, ?, ?, 'a title', ?, ?, ?)",
        )
        .bind(project)
        .bind(number)
        .bind(format!("tasks/{number:03}-a-title.md"))
        .bind(status)
        .bind(now())
        .bind(now())
        .execute(db.pool())
        .await
        .map(|done| done.last_insert_rowid())
    }

    async fn run(db: &NativeDb, task_id: i64, name_tag: &str) -> Result<i64, sqlx::Error> {
        sqlx::query("INSERT INTO runs (task_id, name_tag) VALUES (?, ?)")
            .bind(task_id)
            .bind(name_tag)
            .execute(db.pool())
            .await
            .map(|done| done.last_insert_rowid())
    }

    #[tokio::test]
    async fn opens_twice_without_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        assert_eq!(path, dir.path().join("native").join("native.db"));

        let first = NativeDb::open(&path).await.expect("first open");
        assert_eq!(version(&first).await, SCHEMA_VERSION);
        let schema = schema_text(&first).await;
        for table in
            ["projects_native", "tasks", "runs", "ops", "follow_ups", "copies", "driver_turns", "driver_requests"]
        {
            assert!(schema.contains(&format!("{table}: CREATE TABLE")), "missing table {table}");
        }
        let id = task(&first, "pilot", 1, "idea").await.unwrap();
        first.close().await;

        let second = NativeDb::open(&path).await.expect("second open");
        assert_eq!(version(&second).await, SCHEMA_VERSION);
        assert_eq!(schema_text(&second).await, schema, "a second open changed the schema");
        let kept: i64 = sqlx::query_scalar("SELECT id FROM tasks WHERE project = 'pilot' AND number = 1")
            .fetch_one(second.pool())
            .await
            .unwrap();
        assert_eq!(kept, id);
        second.close().await;
    }

    #[tokio::test]
    async fn a_half_made_database_is_finished_at_the_next_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        let db = NativeDb::open(&path).await.unwrap();
        let whole = schema_text(&db).await;
        // As after a crash between the first table and the stamp.
        sqlx::query("DROP TABLE driver_requests").execute(db.pool()).await.unwrap();
        sqlx::query("PRAGMA user_version = 0").execute(db.pool()).await.unwrap();
        db.close().await;

        let db = NativeDb::open(&path).await.unwrap();
        assert_eq!(version(&db).await, SCHEMA_VERSION);
        assert_eq!(schema_text(&db).await, whole);
        db.close().await;
    }

    #[tokio::test]
    async fn a_file_from_a_newer_build_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        let db = NativeDb::open(&path).await.unwrap();
        sqlx::query("PRAGMA user_version = 2").execute(db.pool()).await.unwrap();
        db.close().await;

        let refused = NativeDb::open(&path).await.err().expect("a newer schema must be refused");
        let text = format!("{refused:#}");
        assert!(text.contains("schema 2") && text.contains("schema 1"), "unclear refusal: {text}");

        // Left as found: still stamped 2, nothing rewritten.
        let raw = SqlitePoolOptions::new()
            .connect_with(SqliteConnectOptions::new().filename(&path))
            .await
            .unwrap();
        let stamp: i64 = sqlx::query_scalar("PRAGMA user_version").fetch_one(&raw).await.unwrap();
        assert_eq!(stamp, 2);
        raw.close().await;
    }

    #[tokio::test]
    async fn the_stamp_is_undone_with_its_transaction() {
        // `prepare` relies on this: a stamped file has every table.
        let db = NativeDb::memory().await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        sqlx::query("PRAGMA user_version = 7").execute(&mut *tx).await.unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(version(&db).await, SCHEMA_VERSION, "a stamp outlived its rolled-back transaction");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn its_directory_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        let db = NativeDb::open(&path).await.unwrap();
        let mode = std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        db.close().await;
    }

    #[tokio::test]
    async fn a_task_number_is_unique_within_its_project() {
        let db = NativeDb::memory().await.unwrap();
        task(&db, "pilot", 1, "idea").await.unwrap();
        assert!(task(&db, "pilot", 1, "agreed").await.is_err(), "a second task 1 in one project");
        task(&db, "pilot", 2, "idea").await.unwrap();
        task(&db, "other", 1, "idea").await.expect("the same number in another project");
    }

    #[tokio::test]
    async fn a_task_can_exist_with_no_run_and_a_run_needs_its_task() {
        let db = NativeDb::memory().await.unwrap();
        let id = task(&db, "pilot", 1, "agreed").await.unwrap();
        let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runs WHERE task_id = ?")
            .bind(id)
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(runs, 0);

        assert!(run(&db, id + 100, "bhq-pilot-t9-r1-0000").await.is_err(), "a run for a task that is not there");
        let run_id = run(&db, id, "bhq-pilot-t1-r1-a1b2").await.unwrap();
        let sight: String =
            sqlx::query_scalar("SELECT sight FROM runs WHERE id = ?").bind(run_id).fetch_one(db.pool()).await.unwrap();
        assert_eq!(sight, "unknown", "a run nobody has observed yet is unknown, not idle");
        assert!(run(&db, id, "bhq-pilot-t1-r1-a1b2").await.is_err(), "a name tag is used once");
    }

    #[tokio::test]
    async fn states_refuse_unknown_values() {
        let db = NativeDb::memory().await.unwrap();
        for (n, status) in ["idea", "agreed", "running", "done", "dropped"].into_iter().enumerate() {
            task(&db, "pilot", n as i64 + 1, status).await.unwrap_or_else(|e| panic!("status {status}: {e}"));
        }
        for status in ["needs_you", "blocked", "waiting", "Idea", ""] {
            assert!(task(&db, "pilot", 99, status).await.is_err(), "task status {status:?} was stored");
        }
        let task_id: i64 = sqlx::query_scalar("SELECT id FROM tasks LIMIT 1").fetch_one(db.pool()).await.unwrap();
        let run_id = run(&db, task_id, "bhq-pilot-t1-r1-a1b2").await.unwrap();

        // (statement with one `?` for the value under test, good values, bad values)
        let cases: [(&str, &[&str], &[&str]); 7] = [
            (
                "UPDATE runs SET sight = ? WHERE id = 1",
                &["working", "idle", "waiting", "no_process", "gone", "unknown"],
                &["asleep", "failed", "needs_you"],
            ),
            (
                "INSERT INTO ops (task_id, kind, requested_by, state) VALUES (1, ?, 'user', 'queued')",
                &["start", "resume", "deliver_now", "stop", "remove"],
                &["kill", "type"],
            ),
            (
                "INSERT INTO ops (task_id, kind, requested_by, state) VALUES (1, 'start', ?, 'queued')",
                &["user", "driver"],
                &["watcher", "bot-hq"],
            ),
            (
                "INSERT INTO ops (task_id, kind, requested_by, state) VALUES (1, 'start', 'user', ?)",
                &["queued", "running", "succeeded", "failed", "unknown"],
                &["done", "lost"],
            ),
            (
                "INSERT INTO follow_ups (run_id, tag, text, from_actor, state, created_at)
                 VALUES (1, hex(randomblob(8)), 't', 'user', ?, 'now')",
                &["queued", "claimed", "accepted", "uncertain", "cancelled"],
                &["seen", "requeued", "delivered"],
            ),
            (
                "INSERT INTO follow_ups (run_id, tag, text, from_actor, state, claim_route, created_at)
                 VALUES (1, hex(randomblob(8)), 't', 'driver', 'claimed', ?, 'now')",
                &["turn_end", "resume"],
                &["typed", "stop"],
            ),
            (
                "INSERT INTO driver_requests (project, method, body, state, created_at)
                 VALUES ('pilot', 'm', '{}', ?, 'now')",
                &["pending", "answered_by_user", "refused_unattended", "unsupported"],
                &["answered", "approved", "auto"],
            ),
        ];
        assert_eq!(run_id, 1);
        for (sql, good, bad) in cases {
            for value in good {
                sqlx::query(sql).bind(value).execute(db.pool()).await.unwrap_or_else(|e| panic!("{value}: {e}"));
            }
            for value in bad {
                assert!(sqlx::query(sql).bind(value).execute(db.pool()).await.is_err(), "{value:?} was stored by: {sql}");
            }
        }
        assert!(
            sqlx::query(
                "INSERT INTO follow_ups (run_id, tag, text, from_actor, state, created_at)
                 VALUES (1, 'x', 't', 'watcher', 'queued', 'now')"
            )
            .execute(db.pool())
            .await
            .is_err(),
            "a follow-up from neither the user nor the Driver"
        );
    }

    #[test]
    fn the_stored_time_is_utc_to_the_millisecond() {
        let t = now();
        assert_eq!(t.len(), "2026-11-10T11:00:32.123Z".len(), "{t}");
        assert!(t.ends_with('Z'), "{t}");
        assert!(chrono::DateTime::parse_from_rfc3339(&t).is_ok(), "{t}");
    }
}
