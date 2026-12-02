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
    let mut classic = read_only(&local.join("bot-hq.db")).await?;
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
    let mut planner = read_only(&local.join("native/native.db")).await?;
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
