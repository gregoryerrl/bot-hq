//! Filesystem operations performed after a verified handover.
use super::admission::Replacement;
use super::record::{file_hash, open_regular};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use sqlx::{sqlite::SqliteConnectOptions, ConnectOptions, Connection, SqliteConnection};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Pin both sides. An unexpected incumbent or a changed staged executable
/// leaves the installed file where it was. Readers see one complete binary.
pub(super) struct StagedBinary {
    file: tempfile::NamedTempFile,
    target: PathBuf,
}

impl StagedBinary {
    pub(super) fn restore_missing(self, admission: &Replacement) -> Result<()> {
        admission.verify_target(&self.target)?;
        let parent = self
            .target
            .parent()
            .context("missing installation directory")?;
        self.file
            .as_file()
            .set_permissions(fs::Permissions::from_mode(0o700))?;
        self.file.as_file().sync_all()?;
        self.file.persist_noclobber(&self.target)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    }

    pub(super) fn stage(source: &Path, target: &Path, source_sha: &str) -> Result<Self> {
        let parent = target
            .parent()
            .context("installed binary has no directory")?;
        let mut src = open_regular(source)?;
        ensure!(
            src.metadata()?.mode() & 0o111 != 0,
            "staged binary is not executable"
        );
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        let mut digest = Sha256::new();
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let n = src.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            digest.update(&buffer[..n]);
            temp.write_all(&buffer[..n])?;
        }
        ensure!(
            format!("{:x}", digest.finalize()) == source_sha,
            "staged binary differs from the handover digest"
        );
        temp.as_file().sync_all()?;
        Ok(Self {
            file: temp,
            target: target.to_owned(),
        })
    }

    pub(super) fn publish(self, admission: &Replacement, target_sha: &str) -> Result<()> {
        let target = &self.target;
        admission.verify_target(target)?;
        let parent = target
            .parent()
            .context("installed binary has no directory")?;
        let temp = self.file;
        let installed = open_regular(target)?.metadata()?;
        ensure!(
            file_hash(target)? == target_sha,
            "installed binary changed before replacement"
        );
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(installed.mode() & 0o777))?;
        temp.as_file().sync_all()?;
        let current = target.symlink_metadata()?;
        ensure!(
            current.dev() == installed.dev()
                && current.ino() == installed.ino()
                && current.len() == installed.len()
                && current.modified()? == installed.modified()?,
            "installed binary moved before replacement"
        );
        temp.persist(target)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    }
}

async fn read_only(path: &Path) -> Result<SqliteConnection> {
    Ok(SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .create_if_missing(false)
        .busy_timeout(Duration::from_secs(5))
        .connect()
        .await?)
}

pub(super) async fn schemas(local: &Path) -> Result<(i64, i64)> {
    schemas_at(&local.join("bot-hq.db"), &local.join("native/native.db")).await
}

/// The schemas of a classic and a planner database file, read-only.
pub(super) async fn schemas_at(classic: &Path, planner: &Path) -> Result<(i64, i64)> {
    let mut classic = read_only(classic).await?;
    let (version, failed): (Option<i64>, i64) = sqlx::query_as(
        "SELECT MAX(version), COUNT(CASE WHEN success <> 1 THEN 1 END) FROM _sqlx_migrations",
    )
    .fetch_one(&mut classic)
    .await?;
    classic.close().await?;
    ensure!(
        failed == 0,
        "classic database contains an unsuccessful migration"
    );
    let mut planner = read_only(planner).await?;
    let native: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut planner)
        .await?;
    planner.close().await?;
    Ok((
        version.context("classic database has no migration history")?,
        native,
    ))
}

/// SQLite makes the consistent copy, including committed WAL pages. Only
/// publish the snapshot after reading and checking the snapshot itself.
pub(super) async fn backup_planner(
    local: &Path,
    destination: &Path,
    expected: i64,
) -> Result<String> {
    let parent = destination
        .parent()
        .context("backup path has no directory")?;
    let temp = tempfile::NamedTempFile::new_in(parent)?;
    let mut source = read_only(&local.join("native/native.db")).await?;
    sqlx::query("VACUUM INTO ?")
        .bind(temp.path().to_str().context("backup path is not UTF-8")?)
        .execute(&mut source)
        .await
        .context("copying planner database")?;
    source.close().await?;
    let mut copy = read_only(temp.path()).await?;
    let version: i64 = sqlx::query_scalar("PRAGMA user_version")
        .fetch_one(&mut copy)
        .await?;
    let check: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_all(&mut copy)
        .await?;
    copy.close().await?;
    ensure!(
        version == expected && check == ["ok"],
        "planner copy failed its schema or integrity check"
    );
    temp.as_file().sync_all()?;
    temp.persist_noclobber(destination)?;
    File::open(parent)?.sync_all()?;
    file_hash(destination)
}

/// The classic copy a second-protocol install keeps, with the sizes its
/// milestone records.
pub(super) struct ClassicCopy {
    pub sha256: String,
    pub bytes: u64,
    /// The live database's main file and its `-wal`, when one is left.
    pub source_bytes: u64,
}

/// The classic database copied as `backup_planner` copies the planner:
/// `VACUUM INTO` from a read-only connection, then the copy itself checked
/// (its migration history ends at `expected` with no failed row, and
/// `integrity_check` passes) before it is published under its final name.
/// `VACUUM INTO` writes a compacted rollback-journal file, so the copy can
/// be smaller than the source.
pub(super) async fn backup_classic(
    local: &Path,
    destination: &Path,
    expected: i64,
) -> Result<ClassicCopy> {
    let parent = destination
        .parent()
        .context("backup path has no directory")?;
    let live = local.join("bot-hq.db");
    let source_bytes = live.metadata()?.len()
        + match local.join("bot-hq.db-wal").metadata() {
            Ok(wal) => wal.len(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e.into()),
        };
    let temp = tempfile::NamedTempFile::new_in(parent)?;
    let mut source = read_only(&live).await?;
    sqlx::query("VACUUM INTO ?")
        .bind(temp.path().to_str().context("backup path is not UTF-8")?)
        .execute(&mut source)
        .await
        .context("copying classic database")?;
    source.close().await?;
    let mut copy = read_only(temp.path()).await?;
    let (version, failed): (Option<i64>, i64) = sqlx::query_as(
        "SELECT MAX(version), COUNT(CASE WHEN success <> 1 THEN 1 END) FROM _sqlx_migrations",
    )
    .fetch_one(&mut copy)
    .await?;
    let check: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_all(&mut copy)
        .await?;
    copy.close().await?;
    ensure!(
        version == Some(expected) && failed == 0 && check == ["ok"],
        "classic copy failed its schema or integrity check"
    );
    temp.as_file().sync_all()?;
    temp.persist_noclobber(destination)?;
    File::open(parent)?.sync_all()?;
    Ok(ClassicCopy {
        sha256: file_hash(destination)?,
        bytes: destination.metadata()?.len(),
        source_bytes,
    })
}

/// The migrator a candidate that adds `texts` runs: this build's own set
/// (`storage::MIGRATOR`, line endings normalised) followed by the added
/// files, parsed as `sqlx::migrate!` parses a migration directory.
pub(super) fn rehearsal_migrator(
    change: &super::repository::SchemaChange,
    texts: &[String],
) -> Result<sqlx::migrate::Migrator> {
    use sqlx::migrate::{Migration, MigrationType, Migrator};
    use std::borrow::Cow;
    ensure!(
        change.added.len() == texts.len(),
        "added migrations and their texts differ in number"
    );
    let base = &*crate::storage::MIGRATOR;
    let mut migrations: Vec<Migration> = base.iter().cloned().collect();
    for (added, sql) in change.added.iter().zip(texts) {
        let version = super::repository::migration_version(&added.name)
            .with_context(|| format!("{} is not a forward migration", added.name))?;
        let (_, rest) = added.name.split_once('_').context("migration name")?;
        migrations.push(Migration::new(
            version,
            Cow::Owned(rest.trim_end_matches(".sql").replace('_', " ")),
            MigrationType::Simple,
            Cow::Owned(sql.replace("\r\n", "\n")),
            sql.starts_with("-- no-transaction"),
        ));
    }
    Ok(Migrator {
        migrations: Cow::Owned(migrations),
        ignore_missing: base.ignore_missing,
        locking: base.locking,
        no_tx: base.no_tx,
    })
}

/// Confine a rehearsal connection to its own file before any migration
/// runs on it. A migration's SQL could otherwise reach another database:
/// `ATTACH` (and `VACUUM INTO`, which attaches its target) is refused by the
/// authorizer, which also refuses `DETACH`, the directory pragmas and
/// `load_extension`, and an attached-database limit of zero stands behind it.
async fn confine(conn: &mut sqlx::SqliteConnection) -> Result<(), sqlx::Error> {
    use libsqlite3_sys as ffi;
    use std::ffi::{c_char, c_int, c_void, CStr};
    unsafe extern "C" fn authorize(
        _: *mut c_void,
        action: c_int,
        first: *const c_char,
        second: *const c_char,
        _: *const c_char,
        _: *const c_char,
    ) -> c_int {
        // SAFETY: SQLite passes a NUL-terminated string or null.
        let text = |s: *const c_char| unsafe { (!s.is_null()).then(|| CStr::from_ptr(s)) };
        let denied = match action {
            ffi::SQLITE_ATTACH | ffi::SQLITE_DETACH => true,
            // A pragma's name is the first string; a function's, the second.
            ffi::SQLITE_PRAGMA => text(first).is_some_and(|n| {
                n.to_bytes().eq_ignore_ascii_case(b"temp_store_directory")
                    || n.to_bytes().eq_ignore_ascii_case(b"data_store_directory")
            }),
            ffi::SQLITE_FUNCTION => {
                text(second).is_some_and(|n| n.to_bytes().eq_ignore_ascii_case(b"load_extension"))
            }
            _ => false,
        };
        if denied {
            ffi::SQLITE_DENY
        } else {
            ffi::SQLITE_OK
        }
    }
    let mut handle = conn.lock_handle().await?;
    let db = handle.as_raw_handle().as_ptr();
    // SAFETY: `db` is this connection's open handle, locked for the calls;
    // the authorizer is a plain function with no user data.
    let set = unsafe {
        ffi::sqlite3_limit(db, ffi::SQLITE_LIMIT_ATTACHED, 0);
        (
            ffi::sqlite3_limit(db, ffi::SQLITE_LIMIT_ATTACHED, -1),
            ffi::sqlite3_set_authorizer(db, Some(authorize), std::ptr::null_mut()),
        )
    };
    if set != (0, ffi::SQLITE_OK) {
        return Err(sqlx::Error::Configuration(
            format!("rehearsal connection not confined: {set:?}").into(),
        ));
    }
    Ok(())
}

/// Run `migrator` on a clone of the verified classic copy, opened as
/// `Storage::open` opens the live file (checksums repaired first), and
/// require it to end at `expected` with no failed row and a passing
/// `quick_check`. The clone is deleted with its scratch directory; the copy
/// and the live database are never written.
pub(super) async fn rehearse_classic(
    copy: &Path,
    scratch_in: &Path,
    migrator: &sqlx::migrate::Migrator,
    expected: i64,
) -> Result<()> {
    use sqlx::sqlite::{SqliteJournalMode, SqlitePoolOptions};
    let scratch = tempfile::tempdir_in(scratch_in)?;
    let clone = scratch.path().join("rehearsal.db");
    fs::copy(copy, &clone).context("cloning the classic copy")?;
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .after_connect(|conn, _| Box::pin(async move { confine(conn).await }))
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&clone)
                .create_if_missing(false)
                .foreign_keys(true)
                .journal_mode(SqliteJournalMode::Wal),
        )
        .await
        .context("opening the rehearsal clone")?;
    let result = async {
        crate::storage::repair_migration_checksums(&pool).await?;
        migrator
            .run(&pool)
            .await
            .context("running the migrations on the rehearsal clone")?;
        let (version, failed): (Option<i64>, i64) = sqlx::query_as(
            "SELECT MAX(version), COUNT(CASE WHEN success <> 1 THEN 1 END) FROM _sqlx_migrations",
        )
        .fetch_one(&pool)
        .await?;
        let check: Vec<String> = sqlx::query_scalar("PRAGMA quick_check")
            .fetch_all(&pool)
            .await?;
        ensure!(
            version == Some(expected) && failed == 0 && check == ["ok"],
            "rehearsal ended at classic {version:?} with {failed} failed row(s), quick_check {check:?}; expected {expected}"
        );
        Ok(())
    }
    .await;
    pool.close().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Executor;

    #[test]
    fn replacement_requires_both_hashes_and_preserves_the_executable_mode() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("target/release/bot-hq");
        fs::create_dir_all(old.parent().unwrap()).unwrap();
        let new = dir.path().join("candidate");
        for (p, body) in [(&old, "old"), (&new, "new")] {
            fs::write(p, body).unwrap();
            fs::set_permissions(p, fs::Permissions::from_mode(0o750)).unwrap();
        }
        let old_sha = file_hash(&old).unwrap();
        let new_sha = file_hash(&new).unwrap();
        assert!(StagedBinary::stage(&new, &old, &old_sha).is_err());
        let lease = Replacement::reserve(dir.path()).unwrap();
        assert!(StagedBinary::stage(&new, &old, &new_sha)
            .unwrap()
            .publish(&lease, &new_sha)
            .is_err());
        assert_eq!(fs::read(&old).unwrap(), b"old");
        StagedBinary::stage(&new, &old, &new_sha)
            .unwrap()
            .publish(&lease, &old_sha)
            .unwrap();
        assert_eq!(fs::read(&old).unwrap(), b"new");
        assert_eq!(old.metadata().unwrap().mode() & 0o777, 0o750);
        let recovery = StagedBinary::stage(&new, &old, &new_sha).unwrap();
        assert!(recovery.restore_missing(&lease).is_err());
        fs::remove_file(&old).unwrap();
        StagedBinary::stage(&new, &old, &new_sha)
            .unwrap()
            .restore_missing(&lease)
            .unwrap();
        assert_eq!(file_hash(&old).unwrap(), new_sha);
    }

    /// A real classic database, copied and rehearsed as a second-protocol
    /// install does: the copy is checked and sized, the rehearsal runs only
    /// on a clone, and a failing or misnumbered migration is refused.
    #[tokio::test]
    async fn the_classic_copy_is_checked_and_the_rehearsal_runs_only_on_a_clone() {
        use crate::restart::repository::{AddedMigration, SchemaChange};
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().join(".local");
        let record = dir.path().join("record");
        fs::create_dir_all(&local).unwrap();
        fs::create_dir_all(&record).unwrap();
        let storage = crate::storage::Storage::open(&local.join("bot-hq.db"))
            .await
            .unwrap();
        let installed = crate::storage::MIGRATOR
            .iter()
            .map(|m| m.version)
            .max()
            .unwrap();
        let copy = record.join("classic-before.db");
        assert!(backup_classic(&local, &copy, installed - 1).await.is_err());
        assert!(!copy.exists());
        // Taken while the live database is still open, its WAL included.
        let saved = backup_classic(&local, &copy, installed).await.unwrap();
        storage.pool().close().await;
        assert_eq!(saved.sha256, file_hash(&copy).unwrap());
        assert_eq!(saved.bytes, copy.metadata().unwrap().len());
        assert!(saved.source_bytes >= local.join("bot-hq.db").metadata().unwrap().len());
        let live = file_hash(&local.join("bot-hq.db")).unwrap();
        let change = |sql: &str, version: i64| {
            let name = format!("{version:04}_rehearsal_check.sql");
            (
                SchemaChange {
                    classic_from: installed,
                    classic_to: version,
                    added: vec![AddedMigration {
                        name,
                        blob: "0".repeat(40),
                    }],
                    planner_from: 9,
                    planner_to: 9,
                },
                vec![sql.to_owned()],
            )
        };
        let (good, texts) = change(
            "CREATE TABLE rehearsal_check(value);\r\nINSERT INTO rehearsal_check VALUES (1);",
            installed + 1,
        );
        let migrator = rehearsal_migrator(&good, &texts).unwrap();
        assert_eq!(migrator.iter().last().unwrap().description, "rehearsal check");
        rehearse_classic(&copy, &record, &migrator, installed + 1)
            .await
            .unwrap();
        // A wrong end, and a migration that fails, are both refused.
        assert!(rehearse_classic(&copy, &record, &migrator, installed + 2)
            .await
            .is_err());
        let (bad, texts) = change("CREATE TABLE broken(", installed + 1);
        let failed = rehearse_classic(
            &copy,
            &record,
            &rehearsal_migrator(&bad, &texts).unwrap(),
            installed + 1,
        )
        .await
        .unwrap_err();
        assert!(format!("{failed:#}").contains("running the migrations"), "{failed:#}");
        // A migration cannot reach another database: a disposable sibling
        // stays byte-for-byte unchanged, and nothing new is written beside it.
        let other = tempfile::tempdir().unwrap();
        let sibling = other.path().join("sibling.db");
        {
            let mut db = SqliteConnectOptions::new()
                .filename(&sibling)
                .create_if_missing(true)
                .connect()
                .await
                .unwrap();
            db.execute("CREATE TABLE t(value); INSERT INTO t VALUES (1)")
                .await
                .unwrap();
            db.close().await.unwrap();
        }
        let untouched = file_hash(&sibling).unwrap();
        let vacuumed = other.path().join("vacuumed.db");
        for (sql, why) in [
            (
                format!(
                    "ATTACH DATABASE '{}' AS s; INSERT INTO s.t VALUES (2);",
                    sibling.display()
                ),
                "not authorized",
            ),
            // sqlx 0.8.6 runs every SQLite migration in a transaction, its
            // `-- no-transaction` marker notwithstanding, so no migration can
            // VACUUM at all; the limit refuses it outside one (below).
            (
                format!("-- no-transaction\nVACUUM INTO '{}';", vacuumed.display()),
                "cannot VACUUM from within a transaction",
            ),
            (
                format!("-- no-transaction\nATTACH '{}' AS s;", sibling.display()),
                "not authorized",
            ),
            // The authorizer's own refusal, at preparation: extension
            // loading switched off says only "not authorized", at run time.
            (
                "SELECT load_extension('absent');".to_owned(),
                "not authorized to use function: load_extension",
            ),
            (
                "PRAGMA temp_store_directory = '/tmp';".to_owned(),
                "not authorized",
            ),
        ] {
            let (reach, texts) = change(&sql, installed + 1);
            let refused = rehearse_classic(
                &copy,
                &record,
                &rehearsal_migrator(&reach, &texts).unwrap(),
                installed + 1,
            )
            .await
            .unwrap_err();
            let refused = format!("{refused:#}");
            assert!(
                refused.contains("running the migrations") && refused.contains(why),
                "{sql}: {refused}"
            );
            assert_eq!(file_hash(&sibling).unwrap(), untouched, "{sql}");
        }
        // Outside a transaction, a confined connection still cannot write
        // another file: VACUUM INTO attaches its target, and that attach is
        // put to the authorizer.
        let mut conn = SqliteConnectOptions::new()
            .filename(&copy)
            .read_only(true)
            .connect()
            .await
            .unwrap();
        confine(&mut conn).await.unwrap();
        let target = vacuumed.to_str().unwrap();
        let refused = sqlx::query("VACUUM INTO ?")
            .bind(target)
            .execute(&mut conn)
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains("authorization denied"),
            "{refused}"
        );
        conn.close().await.unwrap();
        assert!(!vacuumed.exists());
        assert_eq!(
            fs::read_dir(other.path()).unwrap().count(),
            1,
            "only the sibling, with no journal beside it"
        );
        // Neither the copy nor the live file was written, and every clone
        // went with its scratch directory.
        assert_eq!(file_hash(&copy).unwrap(), saved.sha256);
        assert_eq!(file_hash(&local.join("bot-hq.db")).unwrap(), live);
        let names: Vec<_> = fs::read_dir(&record)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["classic-before.db"]);
        assert!(rehearsal_migrator(&good, &[]).is_err());
    }

    /// The window cost of a second-protocol install, measured through this
    /// code on a real database. Point `BOT_HQ_MEASURE_LOCAL` at a scratch
    /// directory holding a COPY of a classic database as `bot-hq.db` (never
    /// a live data directory) and run with `--ignored --nocapture`.
    #[tokio::test]
    #[ignore = "measurement on a copied database; see the doc comment"]
    async fn measure_the_classic_copy_and_rehearsal() {
        use crate::restart::repository::{AddedMigration, SchemaChange};
        let local = PathBuf::from(std::env::var_os("BOT_HQ_MEASURE_LOCAL").unwrap());
        let record = tempfile::tempdir_in(&local).unwrap();
        let installed = crate::storage::MIGRATOR
            .iter()
            .map(|m| m.version)
            .max()
            .unwrap();
        let copy = record.path().join("classic-before.db");
        let started = std::time::Instant::now();
        let saved = backup_classic(&local, &copy, installed).await.unwrap();
        let copied = started.elapsed();
        let change = SchemaChange {
            classic_from: installed,
            classic_to: installed + 1,
            added: vec![AddedMigration {
                name: format!("{:04}_measure.sql", installed + 1),
                blob: "0".repeat(40),
            }],
            planner_from: 9,
            planner_to: 9,
        };
        let migrator = rehearsal_migrator(
            &change,
            &["ALTER TABLE messages ADD COLUMN measured INTEGER;\n\
               CREATE INDEX messages_measured ON messages(measured);"
                .to_owned()],
        )
        .unwrap();
        let started = std::time::Instant::now();
        rehearse_classic(&copy, record.path(), &migrator, installed + 1)
            .await
            .unwrap();
        println!(
            "source {} bytes, copy {} bytes, copy {} ms, rehearsal {} ms",
            saved.source_bytes,
            saved.bytes,
            copied.as_millis(),
            started.elapsed().as_millis()
        );
    }

    #[tokio::test]
    async fn backup_contains_committed_wal_rows_and_refuses_the_wrong_schema() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path();
        fs::create_dir(local.join("native")).unwrap();
        let path = local.join("native/native.db");
        let mut db = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .connect()
            .await
            .unwrap();
        db.execute(
            "PRAGMA user_version=7; CREATE TABLE example(value); INSERT INTO example VALUES (42)",
        )
        .await
        .unwrap();
        let copy = local.join("copy.db");
        assert!(backup_planner(local, &copy, 8).await.is_err());
        assert!(!copy.exists());
        let hash = backup_planner(local, &copy, 7).await.unwrap();
        let mut saved = read_only(&copy).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT value FROM example")
                .fetch_one(&mut saved)
                .await
                .unwrap(),
            42
        );
        saved.close().await.unwrap();
        assert!(backup_planner(local, &copy, 7).await.is_err());
        assert_eq!(file_hash(&copy).unwrap(), hash);
        db.close().await.unwrap();
    }
}
