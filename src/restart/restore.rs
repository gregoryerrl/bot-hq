//! The journaled restore a person chooses (`restart-recover <attempt>
//! <hash> restore-copies`): both databases put back from the copies a
//! schema-changing install kept in its record.
//!
//! Nothing is restored automatically. The restorer holds the data home's
//! lock exclusively from before it validates anything until the kept build
//! it launches inherits it. Before the first move it writes a journal of
//! every file's identity and then the marker that makes every GUI of this
//! build or later refuse to start. Each database's live files (its `-wal`,
//! `-shm` and `-journal`, then its main file) move into
//! `displaced-<attempt>/<name>/` in the record, and a verified clone of its
//! copy takes the live name. A replay continues only where every file is
//! where the journal says, as the journal recorded it; anything else is
//! refused with every byte kept. The marker goes only after the published
//! files' hashes and schemas are verified.
use super::handover::Attempt;
use super::install::{schemas, schemas_at};
use super::record::{file_hash, read_json, write_json, Record};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// The command-line word that chooses the restore.
pub(super) const WORD: &str = "restore-copies";

/// The sidecars SQLite may leave beside a database, moved before its main
/// file (the empty suffix).
const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

/// A file as the journal knows it: a regular file with this inode, size
/// and modification time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Identity {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: i64,
    mtime_nsec: i64,
}

impl Identity {
    fn at(path: &Path) -> Result<Option<Self>> {
        let md = match path.symlink_metadata() {
            Ok(md) => md,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        ensure!(md.is_file(), "{} is not a regular file", path.display());
        Ok(Some(Self {
            dev: md.dev(),
            ino: md.ino(),
            size: md.len(),
            mtime: md.mtime(),
            mtime_nsec: md.mtime_nsec(),
        }))
    }
}

/// One database's part of the journal. Every path is derived again from
/// the data home and the record, never read from the journal.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Entry {
    /// `classic` or `planner`.
    name: String,
    /// The copy's hash, from this record's backup milestone.
    sha256: String,
    /// The clone beside the live file, already given the live file's mode.
    staged: Identity,
    /// The live files to displace, by suffix, sidecars first.
    displaced: Vec<(String, Identity)>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Journal {
    record: String,
    attempt: String,
    entries: Vec<Entry>,
}

/// One database: where it lives and where its copy is.
struct Database {
    name: &'static str,
    live: PathBuf,
    copy: PathBuf,
    milestone: &'static str,
}

impl Database {
    fn both(record: &Record, local: &Path) -> [Self; 2] {
        [
            Self {
                name: "classic",
                live: local.join("bot-hq.db"),
                copy: record.dir.join("classic-before.db"),
                milestone: "classic-backed-up",
            },
            Self {
                name: "planner",
                live: local.join("native/native.db"),
                copy: record.dir.join("planner-before.db"),
                milestone: "planner-backed-up",
            },
        ]
    }

    fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
        let mut name = path.file_name().unwrap_or_default().to_owned();
        name.push(suffix);
        path.with_file_name(name)
    }

    fn staged(&self, attempt: &Attempt) -> PathBuf {
        Self::with_suffix(&self.live, &format!(".restore-{}", attempt.id))
    }

    fn displaced_dir(&self, record: &Record, attempt: &Attempt) -> PathBuf {
        displaced_root(record, attempt).join(self.name)
    }

    fn displaced(&self, record: &Record, attempt: &Attempt, suffix: &str) -> PathBuf {
        let live = Self::with_suffix(&self.live, suffix);
        self.displaced_dir(record, attempt)
            .join(live.file_name().unwrap_or_default())
    }
}

fn displaced_root(record: &Record, attempt: &Attempt) -> PathBuf {
    record.dir.join(format!("displaced-{}", attempt.id))
}

fn journal_path(attempt: &Attempt) -> PathBuf {
    attempt.dir.join("restore.json")
}

/// The exact command that chooses the restore for this record and attempt.
/// Shown on this machine (a refusal, the marker, `restart_status`), so it
/// names the kept executable by its absolute path, quoted for the shell: a
/// custom data home is not in a fresh Terminal's environment. Only the
/// outbound alarm keeps its generic path.
pub(super) fn command(record: &Record, attempt: &Attempt) -> String {
    format!(
        "{} restart-recover {} {} {WORD}",
        shell_quote(&record.dir.join("bot-hq")),
        attempt.id,
        attempt.sha256
    )
}

/// A path as one shell word: bare when it is plain, single-quoted otherwise.
pub(super) fn shell_quote(path: &Path) -> String {
    let text = path.display().to_string();
    if !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
    {
        text
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// What every refusal and the printout before the restore say about builds
/// older than the data home's lock, which honour neither it nor the marker.
pub(super) fn closed_warning() -> &'static str {
    "Every bot-hq that shares this data home (any checkout, bundle or older build) must be \
     closed, and stay closed until this command reports that it is done."
}

/// The copies this attempt kept, by their milestones: those after its own
/// `handover-prepared` and before another attempt's. Present only for a
/// schema-changing install that copied both databases.
fn copy_hashes(record: &Record, attempt: &Attempt) -> Result<Option<(String, String)>> {
    let steps = record.milestones()?;
    let Some(start) = steps
        .iter()
        .position(|m| m.step == "handover-prepared" && m.detail == attempt.id)
    else {
        return Ok(None);
    };
    let own = &steps[start + 1..];
    let own = &own[..own
        .iter()
        .position(|m| m.step == "handover-prepared")
        .unwrap_or(own.len())];
    let first = |step: &str| {
        own.iter()
            .find(|m| m.step == step)
            .and_then(|m| m.detail.split_whitespace().next())
            .map(str::to_owned)
    };
    Ok(first("classic-backed-up").zip(first("planner-backed-up")))
}

/// Whether this attempt kept copies a restore could put back.
pub(super) fn has_copies(record: &Record, attempt: &Attempt) -> bool {
    matches!(copy_hashes(record, attempt), Ok(Some(_)))
}

/// Create the displaced folders, each entry made durable up to the record:
/// a moved file must never be reachable only through an unsynced entry.
fn displaced_dirs(record: &Record, attempt: &Attempt, databases: &[Database; 2]) -> Result<()> {
    let root = displaced_root(record, attempt);
    for db in databases {
        fs::create_dir_all(db.displaced_dir(record, attempt))?;
    }
    sync_dir(&root)?;
    sync_dir(&record.dir)?;
    Ok(())
}

fn sync_dir(dir: &Path) -> Result<()> {
    File::open(dir)?.sync_all()?;
    Ok(())
}

/// Put both copies back and return the data home's lock, held exclusively,
/// for the launch of the kept build. `expected` are the kept build's
/// schemas. A failure is marked `restore-failed`; the marker, once written,
/// stays, and nothing is launched.
pub(super) async fn restore(
    record: &Record,
    attempt: &Attempt,
    local: &Path,
    expected: (i64, i64),
) -> Result<File> {
    restore_with(record, attempt, local, expected, &|_| Ok(())).await
}

/// A checkpoint a test stops the restorer at, as a kill would.
#[cfg(test)]
#[derive(Debug)]
pub(super) struct Killed;

#[cfg(test)]
impl std::fmt::Display for Killed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("killed at a test checkpoint")
    }
}

#[cfg(test)]
impl std::error::Error for Killed {}

pub(super) async fn restore_with(
    record: &Record,
    attempt: &Attempt,
    local: &Path,
    expected: (i64, i64),
    checkpoint: &dyn Fn(&str) -> Result<()>,
) -> Result<File> {
    // Before any path is looked at: no GUI of this build or later starts
    // until the kept build this hands the lock to has claimed the data home.
    let lock = super::instance::open(local)?;
    ensure!(
        super::instance::try_lock(&lock, libc::LOCK_EX)?,
        "a bot-hq of this build or later holds this data home ({}): close it first",
        super::instance::lock_path(local).display()
    );
    match run(record, attempt, local, expected, checkpoint).await {
        Ok(()) => Ok(lock),
        Err(error) => {
            #[cfg(test)]
            if error.is::<Killed>() {
                // A kill ends the process and its lock with it. Dropping the
                // file is not that here: a child another test forks in the
                // same moment holds a copy of the descriptor until it execs,
                // and the lock with it (#226). The simulated death lets go
                // of the lock itself.
                // SAFETY: an advisory unlock of a descriptor this call owns.
                unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_UN) };
                return Err(error);
            }
            let _ = record.try_mark("restore-failed", &format!("{error:#}"));
            Err(error)
        }
    }
}

async fn run(
    record: &Record,
    attempt: &Attempt,
    local: &Path,
    expected: (i64, i64),
    checkpoint: &dyn Fn(&str) -> Result<()>,
) -> Result<()> {
    let databases = Database::both(record, local);
    let journal = match read_json::<Journal>(&journal_path(attempt)) {
        Ok(journal) => {
            ensure!(
                journal.record == record.id
                    && journal.attempt == attempt.id
                    && journal.entries.len() == 2
                    && journal
                        .entries
                        .iter()
                        .zip(&databases)
                        .all(|(e, db)| e.name == db.name),
                "the restore journal {} is not this restart's",
                journal_path(attempt).display()
            );
            println!(
                "Resuming the restore journaled in {}.",
                journal_path(attempt).display()
            );
            journal
        }
        Err(_) if !journal_path(attempt).try_exists()? => {
            prepare(record, attempt, local, expected, &databases).await?
        }
        Err(error) => {
            return Err(error.context(format!(
                "the restore journal {} is unreadable",
                journal_path(attempt).display()
            )))
        }
    };
    for (_, entry) in databases.iter().zip(&journal.entries) {
        ensure!(
            entry
                .displaced
                .iter()
                .all(|(suffix, _)| suffix.is_empty() || SIDECARS.contains(&suffix.as_str())),
            "the restore journal names an unknown file"
        );
    }
    // Every move checked before the first is made (again): a replay finds
    // a file replaced since the journal before it moves anything.
    rehearse_moves(record, attempt, &databases, &journal)?;
    // And every file that will be (or already is) live holds its copy.
    for (db, entry) in databases.iter().zip(&journal.entries) {
        let published = Identity::at(&db.live)?.as_ref() == Some(&entry.staged);
        let file = if published { db.live.clone() } else { db.staged(attempt) };
        ensure!(
            file_hash(&file)? == entry.sha256,
            "{} differs from its copy",
            file.display()
        );
    }
    displaced_dirs(record, attempt, &databases)?;
    write_marker(record, attempt, local)?;
    for (db, entry) in databases.iter().zip(&journal.entries) {
        let dir = db.displaced_dir(record, attempt);
        for (suffix, identity) in &entry.displaced {
            step(
                &Database::with_suffix(&db.live, suffix),
                &db.displaced(record, attempt, suffix),
                identity,
            )?;
            checkpoint(&format!("displaced {}{suffix}", db.name))?;
        }
        sync_dir(&dir)?;
        let parent = db.live.parent().context("database has no directory")?;
        sync_dir(parent)?;
        no_sidecar(db)?;
        step(&db.staged(attempt), &db.live, &entry.staged)?;
        sync_dir(parent)?;
        checkpoint(&format!("published {}", db.name))?;
    }
    // Verified before anything may open them, and not by opening them: the
    // bytes are those of copies whose schemas were checked before the
    // journal, and an open could leave a sidecar a replay must refuse.
    for (db, entry) in databases.iter().zip(&journal.entries) {
        no_sidecar(db)?;
        ensure!(
            file_hash(&db.live)? == entry.sha256,
            "{} differs from its copy after the restore",
            db.live.display()
        );
    }
    record.mark(
        "db-restored-by-choice",
        &format!(
            "classic {} planner {}; the files they replaced are in {}",
            journal.entries[0].sha256,
            journal.entries[1].sha256,
            displaced_root(record, attempt).display()
        ),
    )?;
    let marker = super::instance::marker_path(local);
    fs::remove_file(&marker)?;
    sync_dir(local)?;
    Ok(())
}

/// Every file the live name had is moved before its copy is published: a
/// sidecar there was made since the journal, by something this cannot vouch
/// for, and would be read with the restored file.
fn no_sidecar(db: &Database) -> Result<()> {
    for suffix in SIDECARS {
        let there = Database::with_suffix(&db.live, suffix);
        ensure!(
            Identity::at(&there)?.is_none(),
            "{} appeared after the restore was journaled",
            there.display()
        );
    }
    Ok(())
}

/// The journal's moves played on a view of the files, nothing moved: each
/// is done (its destination holds the journaled file) or still to make
/// (its source holds it, its destination is free), in the journal's order.
fn rehearse_moves(
    record: &Record,
    attempt: &Attempt,
    databases: &[Database; 2],
    journal: &Journal,
) -> Result<()> {
    use std::collections::HashMap;
    let mut view: HashMap<PathBuf, Option<Identity>> = HashMap::new();
    let at = |view: &mut HashMap<PathBuf, Option<Identity>>, path: &Path| -> Result<_> {
        if !view.contains_key(path) {
            view.insert(path.to_owned(), Identity::at(path)?);
        }
        Ok(view[path])
    };
    for (db, entry) in databases.iter().zip(&journal.entries) {
        let mut moves: Vec<(PathBuf, PathBuf, Identity)> = entry
            .displaced
            .iter()
            .map(|(suffix, identity)| {
                (
                    Database::with_suffix(&db.live, suffix),
                    db.displaced(record, attempt, suffix),
                    *identity,
                )
            })
            .collect();
        moves.push((db.staged(attempt), db.live.clone(), entry.staged));
        let last = moves.len() - 1;
        for (n, (from, to, identity)) in moves.into_iter().enumerate() {
            if n == last {
                // Published or not, the live name has no sidecar by now.
                for suffix in SIDECARS {
                    let there = Database::with_suffix(&db.live, suffix);
                    ensure!(
                        at(&mut view, &there)?.is_none(),
                        "{} appeared after the restore was journaled",
                        there.display()
                    );
                }
            }
            if at(&mut view, &to)? == Some(identity) {
                continue;
            }
            ensure!(
                at(&mut view, &to)?.is_none(),
                "{} holds a file the restore journal does not name",
                to.display()
            );
            match at(&mut view, &from)? {
                Some(found) if found == identity => {
                    view.insert(from, None);
                    view.insert(to, Some(identity));
                }
                Some(_) => bail!(
                    "{} was replaced since the restore was journaled",
                    from.display()
                ),
                None => bail!(
                    "{} is missing, and {} does not hold it",
                    from.display(),
                    to.display()
                ),
            }
        }
    }
    Ok(())
}

/// One move of the journal, done or redone: finished when `to` holds the
/// journaled file, made when `from` still does, refused otherwise.
fn step(from: &Path, to: &Path, identity: &Identity) -> Result<()> {
    if Identity::at(to)?.as_ref() == Some(identity) {
        return Ok(());
    }
    ensure!(
        Identity::at(to)?.is_none(),
        "{} holds a file the restore journal does not name",
        to.display()
    );
    match Identity::at(from)? {
        Some(found) if found == *identity => {
            fs::rename(from, to)
                .with_context(|| format!("moving {} to {}", from.display(), to.display()))?;
            Ok(())
        }
        Some(_) => bail!(
            "{} was replaced since the restore was journaled",
            from.display()
        ),
        None => bail!(
            "{} is missing, and {} does not hold it",
            from.display(),
            to.display()
        ),
    }
}

/// A fresh restore: check the copies, describe the change, stage verified
/// clones, then journal every identity. Nothing live moves here.
async fn prepare(
    record: &Record,
    attempt: &Attempt,
    local: &Path,
    expected: (i64, i64),
    databases: &[Database; 2],
) -> Result<Journal> {
    let (classic_sha, planner_sha) =
        copy_hashes(record, attempt)?.context("this restart kept no copies of both databases")?;
    for (db, sha) in databases.iter().zip([&classic_sha, &planner_sha]) {
        ensure!(
            file_hash(&db.copy)? == *sha,
            "the copy {} differs from the hash its restart recorded",
            db.copy.display()
        );
    }
    let copied = schemas_at(&databases[0].copy, &databases[1].copy).await?;
    ensure!(
        copied == expected,
        "the copies have schemas classic {} planner {}, not the kept build's classic {} planner {}",
        copied.0,
        copied.1,
        expected.0,
        expected.1
    );
    let device = record.dir.metadata()?.dev();
    for db in databases {
        let parent = db.live.parent().context("database has no directory")?;
        ensure!(
            parent.metadata()?.dev() == device,
            "{} and the restart record {} are on different volumes",
            parent.display(),
            record.dir.display()
        );
    }
    describe(record, local, databases, copied).await;
    displaced_dirs(record, attempt, databases)?;
    let mut entries = Vec::new();
    for (db, sha) in databases.iter().zip([classic_sha, planner_sha]) {
        let dir = db.displaced_dir(record, attempt);
        ensure!(
            fs::read_dir(&dir)?.next().is_none(),
            "{} is not empty",
            dir.display()
        );
        let mut displaced = Vec::new();
        for suffix in SIDECARS.iter().chain([&""]) {
            if let Some(identity) = Identity::at(&Database::with_suffix(&db.live, suffix))? {
                displaced.push((suffix.to_string(), identity));
            }
        }
        let mode = match db.live.symlink_metadata() {
            Ok(md) => md.permissions().mode() & 0o7777,
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0o600,
            Err(e) => return Err(e.into()),
        };
        let staged = db.staged(attempt);
        // Only an earlier run of this command, killed before its journal,
        // leaves this name: what it holds was never used.
        if Identity::at(&staged)?.is_some() {
            fs::remove_file(&staged)?;
        }
        // A clone where the volume can make one; the hash below is the check.
        fs::copy(&db.copy, &staged)?;
        let target = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&staged)?;
        target.set_permissions(fs::Permissions::from_mode(mode))?;
        target.sync_all()?;
        drop(target);
        ensure!(
            file_hash(&staged)? == sha,
            "the staged copy {} differs from its source",
            staged.display()
        );
        let staged = Identity::at(&staged)?.context("the staged copy vanished")?;
        entries.push(Entry {
            name: db.name.into(),
            sha256: sha,
            staged,
            displaced,
        });
    }
    for db in databases {
        sync_dir(db.live.parent().context("database has no directory")?)?;
    }
    let journal = Journal {
        record: record.id.clone(),
        attempt: attempt.id.clone(),
        entries,
    };
    write_json(&journal_path(attempt), &journal, true)?;
    Ok(journal)
}

/// Printed before anything moves: what goes, what comes back, and where
/// the displaced files are kept.
async fn describe(record: &Record, local: &Path, databases: &[Database; 2], copied: (i64, i64)) {
    let steps = record.milestones().unwrap_or_default();
    let mut text = String::from("This restore puts back both databases from the restart's copies.\n");
    text.push_str(&format!("{}\n", closed_warning()));
    let live = match schemas(local).await {
        Ok((c, p)) => format!("classic {c} planner {p}"),
        Err(error) => format!("unreadable ({error:#})"),
    };
    text.push_str(&format!("Live schemas now: {live}.\n"));
    for db in databases {
        for suffix in SIDECARS.iter().chain([&""]) {
            let path = Database::with_suffix(&db.live, suffix);
            if let Ok(md) = path.symlink_metadata() {
                let modified = md
                    .modified()
                    .ok()
                    .map(|t| chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339())
                    .unwrap_or_else(|| "unknown".into());
                text.push_str(&format!(
                    "  displaced: {} ({} bytes, modified {modified})\n",
                    path.display(),
                    md.len()
                ));
            }
        }
        let taken = steps
            .iter()
            .find(|m| m.step == db.milestone)
            .map(|m| m.at.as_str())
            .unwrap_or("unknown");
        text.push_str(&format!(
            "  put back: {} (copied {taken})\n",
            db.copy.display()
        ));
    }
    text.push_str(&format!(
        "Copies' schemas: classic {} planner {}. The displaced files are kept under {}.\n",
        copied.0,
        copied.1,
        record.dir.display()
    ));
    print!("{text}");
}

/// Written and synced before the first move; removed only after the
/// restored files are verified.
fn write_marker(record: &Record, attempt: &Attempt, local: &Path) -> Result<()> {
    let marker = super::instance::marker_path(local);
    let text = format!(
        "restart {} attempt {}: finish it with: {}\n",
        record.id,
        attempt.id,
        command(record, attempt)
    );
    match fs::read_to_string(&marker) {
        Ok(there) if there == text => return Ok(()),
        Ok(there) => bail!(
            "another database restore is unfinished ({}): {}",
            marker.display(),
            there.trim()
        ),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    let mut temp = tempfile::NamedTempFile::new_in(local)?;
    temp.write_all(text.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(&marker)?;
    sync_dir(local)?;
    Ok(())
}
