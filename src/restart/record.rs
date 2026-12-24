//! Durable restart state. The app and supervisor share an open-file lock.
//! The observer never owns that lock and can still record its alarm outcome.
use super::repository::{Revision, SchemaChange};
use anyhow::{ensure, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

const MAX_PINNED_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Recipient {
    pub session: String,
    pub participant: i64,
    pub slug: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub revision: Revision,
    pub main_repo: PathBuf,
    pub main_from: String,
    pub running_build: String,
    pub requested_by: Recipient,
    pub also_wake: Vec<Recipient>,
    pub request_id: Option<String>,
    pub max_wait_secs: u64,
    pub alarm_env: Option<PathBuf>,
    /// Set only when the candidate changes a database schema (the second
    /// restart protocol). Absent, the request's bytes are a first-protocol
    /// request's, whose digest older records pin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_change: Option<SchemaChange>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Milestone {
    pub step: String,
    pub at: String,
    pub detail: String,
}

pub(super) fn private_file(path: &Path, create: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a regular restart file",
        ));
    }
    Ok(file)
}

pub(super) fn exclusive(file: &File, wait: bool) -> io::Result<bool> {
    let flags = if wait {
        libc::LOCK_EX
    } else {
        libc::LOCK_EX | libc::LOCK_NB
    };
    loop {
        // SAFETY: the descriptor remains open for the full system call.
        if unsafe { libc::flock(file.as_raw_fd(), flags) } == 0 {
            return Ok(true);
        }
        let err = io::Error::last_os_error();
        match err.kind() {
            io::ErrorKind::WouldBlock => return Ok(false),
            io::ErrorKind::Interrupted => continue,
            _ => return Err(err),
        }
    }
}

pub(super) fn unlock(file: &File) -> io::Result<()> {
    loop {
        // SAFETY: the caller still owns the same open file description.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Never unlink owner.lock. Unlinking it would let two processes claim
/// different inodes for the same restart installation.
#[derive(Debug)]
pub struct Owner {
    root: PathBuf,
    file: File,
}

impl Owner {
    /// Release at a confirmed terminal outcome. A concurrent fork can hold a
    /// close-on-exec duplicate until it execs. Closing only our descriptor
    /// leaves the lock busy in that interval. During handover, drop our copy
    /// instead: explicitly unlocking there would also unlock the other owner.
    pub fn release(self) -> Result<()> {
        Ok(unlock(&self.file)?)
    }
    pub(super) fn named_record(&self) -> Result<String> {
        let len = self.file.metadata()?.len();
        ensure!(len <= 96, "invalid installation lock label");
        let mut bytes = vec![0; len as usize];
        self.file.read_exact_at(&mut bytes, 0)?;
        Ok(String::from_utf8(bytes)?)
    }

    pub(super) fn verify_record(&self, record: &Record) -> Result<()> {
        let actual = self.file.metadata()?;
        let probe = private_file(&self.root.join("owner.lock"), false)?;
        let named = probe.metadata()?;
        ensure!(
            record.dir.parent() == Some(self.root.as_path())
                && named.dev() == actual.dev()
                && named.ino() == actual.ino(),
            "restart no longer owns this installation"
        );
        if exclusive(&probe, false)? {
            unlock(&probe)?;
            anyhow::bail!("restart descriptor does not hold the installation lock");
        }
        ensure!(
            exclusive(&self.file, false)?,
            "restart descriptor does not hold the installation lock"
        );
        let mut label = vec![0; record.id.len()];
        ensure!(
            actual.len() == label.len() as u64
                && self.file.read_exact_at(&mut label, 0).is_ok()
                && label == record.id.as_bytes(),
            "installation lock belongs to a different restart"
        );
        Ok(())
    }
    pub fn take(local_dir: &Path) -> Result<Self> {
        let root = local_dir.join("restarts");
        match DirBuilder::new().mode(0o700).create(&root) {
            Ok(()) => File::open(local_dir)?.sync_all()?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                ensure!(
                    root.symlink_metadata()?.is_dir(),
                    "restart directory is not a directory"
                );
            }
            Err(e) => return Err(e.into()),
        }
        let file = private_file(&root.join("owner.lock"), true)?;
        ensure!(
            exclusive(&file, false)?,
            "another restart owns the installation"
        );
        // Legacy installers claim their directory before probing this flock.
        // Checking their claim after taking ours closes the preview-to-claim
        // race in either direction, including for manual recovery.
        match fs::symlink_metadata(local_dir.join("restart38.owner")) {
            Ok(_) => {
                unlock(&file)?;
                anyhow::bail!("the legacy restart owner is present");
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
        Ok(Self { root, file })
    }

    /// A dry run leaves an installation with no restart history untouched.
    pub fn is_held(local_dir: &Path) -> Result<bool> {
        let file = match private_file(&local_dir.join("restarts/owner.lock"), false) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        if exclusive(&file, false)? {
            unlock(&file)?;
            Ok(false)
        } else {
            Ok(true)
        }
    }

    /// Give the supervisor a duplicate of the SAME open file description.
    /// Rust creates this duplicate close-on-exec. Stdio passes just this
    /// descriptor to the designated child during spawn.
    pub fn supervisor_input(&self) -> io::Result<std::process::Stdio> {
        Ok(self.file.try_clone()?.into())
    }

    /// Called once in the headless supervisor. At spawn, stdin was reserved
    /// for this transfer; restore /dev/null before launching any children.
    pub fn from_supervisor_input(record: &Record) -> Result<Self> {
        let root = record
            .dir
            .parent()
            .context("restart directory has no parent")?;
        let file = File::from(io::stdin().as_fd().try_clone_to_owned()?);
        let owner = Self {
            root: root.to_path_buf(),
            file,
        };
        owner.verify_record(record)?;
        let null = File::open("/dev/null")?;
        // SAFETY: stdin in this CLI process is exclusively the descriptor
        // inherited for handover. The close-on-exec duplicate above owns it now.
        if unsafe { libc::dup2(null.as_raw_fd(), libc::STDIN_FILENO) } < 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(owner)
    }

    pub fn schedule(&self, request: &Request) -> Result<Record> {
        request.revision.validate()?;
        let id = format!(
            "r{}-{}-{}",
            chrono::Utc::now().format("%Y%m%dT%H%M%S%3fZ"),
            &request.revision.commit[..7].to_ascii_lowercase(),
            uuid::Uuid::new_v4().simple()
        );
        let record = Record {
            dir: self.root.join(&id),
            id,
        };
        // Publish the whole schedule at once. An interrupted preparation has
        // a hidden temporary name and was never handed to a caller.
        let temp = tempfile::Builder::new()
            .prefix(".scheduling-")
            .tempdir_in(&self.root)?;
        write_json(&temp.path().join("request.json"), request, true)?;
        ensure!(
            temp.path().join("request.json").metadata()?.len() <= MAX_PINNED_BYTES,
            "restart request exceeds the record budget"
        );
        let state = [Milestone {
            step: "scheduled".into(),
            at: crate::storage::now_utc(),
            detail: format!("request {}", file_hash(&temp.path().join("request.json"))?),
        }];
        write_json(&temp.path().join("state"), &state, true)?;
        ensure!(!record.dir.try_exists()?, "restart id already exists");
        self.file.set_len(0)?;
        self.file.write_all_at(record.id.as_bytes(), 0)?;
        self.file.sync_all()?;
        fs::rename(temp.path(), &record.dir)?;
        let _old_name = temp.keep();
        File::open(&self.root)?.sync_all().with_context(|| format!(
            "restart {} was published but directory sync failed; inspect this restart before retrying", record.id))?;
        Ok(record)
    }
}

#[derive(Debug, Clone)]
pub struct Record {
    pub id: String,
    pub(crate) dir: PathBuf,
}

impl Record {
    pub fn open(local_dir: &Path, id: &str) -> Result<Self> {
        ensure!(
            id.starts_with('r')
                && id.len() <= 96
                && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "invalid restart id"
        );
        let dir = local_dir.join("restarts").join(id);
        ensure!(
            dir.symlink_metadata()?.is_dir(),
            "restart record is not a directory"
        );
        Ok(Self { id: id.into(), dir })
    }

    pub fn request(&self) -> Result<Request> {
        pinned_json(&self.dir.join("request.json"), &self.request_digest()?)
    }

    pub(super) fn request_digest(&self) -> Result<String> {
        let state = self.milestones()?;
        let hash = state
            .first()
            .filter(|event| event.step == "scheduled")
            .and_then(|event| event.detail.strip_prefix("request "))
            .context("restart has no scheduled request digest")?;
        Ok(hash.to_owned())
    }

    pub fn milestones(&self) -> Result<Vec<Milestone>> {
        read_json(&self.dir.join("state"))
    }

    /// Serialize writers on a separate stable inode. A complete replacement
    /// makes every append visible together, even if a writer dies mid-write.
    pub fn mark(&self, step: &str, detail: &str) -> Result<()> {
        self.append_milestone(step, detail, true)
    }

    pub(crate) fn try_mark(&self, step: &str, detail: &str) -> Result<()> {
        self.append_milestone(step, detail, false)
    }

    fn append_milestone(&self, step: &str, detail: &str, wait: bool) -> Result<()> {
        ensure!(
            !step.is_empty() && step.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'),
            "invalid restart milestone"
        );
        let guard = private_file(&self.dir.join("state.lock"), true)?;
        ensure!(
            exclusive(&guard, wait)?,
            "could not lock restart milestones"
        );
        #[cfg(test)]
        tests::keep_a_fork_copy(&guard);
        let appended = (|| {
            let mut state = self.milestones()?;
            let detail = crate::policy::secret_scan::redact(detail);
            state.push(Milestone {
                step: step.into(),
                at: crate::storage::now_utc(),
                detail: detail.chars().take(1024).collect(),
            });
            write_json(&self.dir.join("state"), &state, false)
        })();
        // Released here, not by the close: a child forked meanwhile holds a
        // copy of this descriptor until it execs, and a flock belongs to the
        // open file description, so the close alone would leave it locked
        // and the next non-blocking `try_mark` would fail.
        let released = unlock(&guard);
        appended?;
        Ok(released?)
    }
}

pub(super) fn write_json(path: &Path, value: &impl Serialize, once: bool) -> Result<()> {
    let parent = path.parent().context("restart record has no directory")?;
    let mut temp = NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut temp, value)?;
    temp.write_all(b"\n")?;
    temp.as_file().sync_all()?;
    if once {
        temp.persist_noclobber(path)?;
    } else {
        temp.persist(path)?;
    }
    File::open(parent)?.sync_all()?;
    Ok(())
}

pub(super) fn open_regular(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "expected a regular restart record"
    );
    Ok(file)
}

pub(super) fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_reader(io::BufReader::new(open_regular(
        path,
    )?))?)
}

/// Check the very bytes we deserialize, including after a recovery boot.
pub(super) fn pinned_json<T: DeserializeOwned>(path: &Path, hash: &str) -> Result<T> {
    let mut bytes = Vec::new();
    open_regular(path)?
        .take(MAX_PINNED_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_PINNED_BYTES
            && crate::core::telemetry::sha256_hex(&bytes) == hash,
        "restart record differs from its recorded digest"
    );
    Ok(serde_json::from_slice(&bytes)?)
}

pub(super) fn file_hash(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    let mut file = open_regular(path)?;
    let mut block = [0; 64 * 1024];
    loop {
        let n = file.read(&mut block)?;
        if n == 0 {
            break;
        }
        digest.update(&block[..n]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

/// Holds the milestone lock of `record` until dropped, as another process
/// would: a `try_mark` fails meanwhile.
#[cfg(test)]
pub(crate) fn hold_state_lock(record: &Record) -> File {
    let guard = private_file(&record.dir.join("state.lock"), true).unwrap();
    assert!(exclusive(&guard, false).unwrap());
    guard
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Stdio;

    pub(in crate::restart) fn request() -> Request {
        Request {
            revision: Revision {
                commit: "a".repeat(40),
                branch: "change".into(),
                review: "Reviewed this commit".into(),
            },
            main_repo: "/fixture/checkout".into(),
            main_from: "b".repeat(40),
            running_build: "bbbbbbb".into(),
            requested_by: Recipient {
                session: "s-sample".into(),
                participant: 1,
                slug: "driver".into(),
            },
            also_wake: vec![],
            request_id: Some("restart-one".into()),
            max_wait_secs: 3600,
            alarm_env: None,
            schema_change: None,
        }
    }

    #[test]
    fn a_legacy_claim_after_preview_refuses_the_product_and_releases_its_flock() {
        let local = tempfile::tempdir().unwrap();
        assert!(!Owner::is_held(local.path()).unwrap());
        let marker = local.path().join("restart38.owner");
        fs::create_dir(&marker).unwrap();
        assert!(Owner::take(local.path())
            .unwrap_err()
            .to_string()
            .contains("legacy restart owner"));
        assert!(!Owner::is_held(local.path()).unwrap());
        fs::remove_dir(marker).unwrap();
        Owner::take(local.path()).unwrap().release().unwrap();
    }

    #[test]
    fn a_dry_lock_check_creates_nothing_and_release_keeps_the_lock_inode() {
        let local = tempfile::tempdir().unwrap();
        assert!(!Owner::is_held(local.path()).unwrap());
        assert!(!local.path().join("restarts").exists());
        let owner = Owner::take(local.path()).unwrap();
        let inode = owner.file.metadata().unwrap().ino();
        assert!(Owner::is_held(local.path()).unwrap());
        assert!(Owner::take(local.path()).is_err());
        let fork_copy = owner.file.try_clone().unwrap();
        owner.release().unwrap();
        let successor = Owner::take(local.path()).unwrap();
        assert_eq!(successor.file.metadata().unwrap().ino(), inode);
        drop(fork_copy);
        assert!(Owner::is_held(local.path()).unwrap());
    }

    thread_local! {
        static FORK_COPY: std::cell::RefCell<Option<Option<File>>> = const { std::cell::RefCell::new(None) };
    }

    /// When a test asked for it: a copy of the milestones lock's descriptor,
    /// as a child forked while it is held has one until it execs.
    pub(super) fn keep_a_fork_copy(guard: &File) {
        FORK_COPY.with(|copy| {
            if let Some(slot @ None) = copy.borrow_mut().as_mut() {
                *slot = Some(guard.try_clone().unwrap());
            }
        });
    }

    #[test]
    fn a_forked_copy_of_the_milestones_lock_does_not_keep_it_locked() {
        let local = tempfile::tempdir().unwrap();
        let owner = Owner::take(local.path()).unwrap();
        let record = owner.schedule(&request()).unwrap();
        FORK_COPY.with(|copy| *copy.borrow_mut() = Some(None));
        record.try_mark("first", "while a child holds a copy").unwrap();
        let child = FORK_COPY.with(|copy| copy.borrow_mut().take()).flatten();
        assert!(child.is_some(), "no copy was taken");
        // The copy is still open: the next writer is not kept out by it.
        record.try_mark("second", "the copy is still open").unwrap();
        drop(child);
        let steps: Vec<_> = record.milestones().unwrap().into_iter().map(|m| m.step).collect();
        assert_eq!(steps[steps.len() - 2..], ["first", "second"]);
    }

    #[test]
    fn request_is_published_once_and_parallel_milestones_survive() {
        let local = tempfile::tempdir().unwrap();
        let owner = Owner::take(local.path()).unwrap();
        let record = owner.schedule(&request()).unwrap();
        assert!(Record::open(local.path(), "../other").is_err());
        let reopened = Record::open(local.path(), &record.id).unwrap();
        assert_eq!(reopened.request().unwrap().main_from, "b".repeat(40));
        let plan = record.dir.join("request.json");
        assert_eq!(plan.metadata().unwrap().permissions().mode() & 0o077, 0);
        let hash = file_hash(&plan).unwrap();
        assert!(write_json(&plan, &"replacement", true).is_err());
        assert_eq!(file_hash(&plan).unwrap(), hash);
        let original = fs::read(&plan).unwrap();
        fs::write(&plan, b"{}").unwrap();
        assert!(record.request().unwrap_err().to_string().contains("digest"));
        fs::write(&plan, original).unwrap();
        std::thread::scope(|scope| {
            for i in 0..12 {
                let r = &reopened;
                scope.spawn(move || r.mark("observed", &i.to_string()).unwrap());
            }
        });
        let events = record.milestones().unwrap();
        assert_eq!(events[0].detail, format!("request {hash}"));
        let observed: std::collections::BTreeSet<_> = events[1..]
            .iter()
            .map(|m| m.detail.parse::<i32>().unwrap())
            .collect();
        assert_eq!(observed, (0..12).collect());
        assert_eq!(events.len(), 13);
    }

    #[test]
    fn supervisor_receives_the_same_lock_across_exec_and_releases_it_while_alive() {
        let local = tempfile::tempdir().unwrap();
        let owner = Owner::take(local.path()).unwrap();
        let record = owner.schedule(&request()).unwrap();
        let mut child = crate::process::command(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "restart::record::tests::receive_test_lock",
                "--ignored",
            ])
            .env("BOT_HQ_TEST_RESTART_LOCAL", local.path())
            .env("BOT_HQ_TEST_RESTART_ID", &record.id)
            .stdin(owner.supervisor_input().unwrap())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drop(owner);
        fs::write(local.path().join("parent-released"), "").unwrap();
        let began = std::time::Instant::now();
        while child.try_wait().unwrap().is_none() {
            if began.elapsed() > std::time::Duration::from_secs(12) {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("lock handover did not finish");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(local.path().join("child-released").exists());
        assert!(!Owner::is_held(local.path()).unwrap());
    }

    #[test]
    #[ignore = "invoked by the lock handover test with its inherited descriptor"]
    fn receive_test_lock() {
        let root = PathBuf::from(std::env::var_os("BOT_HQ_TEST_RESTART_LOCAL").unwrap());
        let record =
            Record::open(&root, &std::env::var("BOT_HQ_TEST_RESTART_ID").unwrap()).unwrap();
        let owner = Owner::from_supervisor_input(&record).unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !root.join("parent-released").exists() {
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(Owner::is_held(&root).unwrap());
        let stdin = File::from(io::stdin().as_fd().try_clone_to_owned().unwrap())
            .metadata()
            .unwrap();
        let null = File::open("/dev/null").unwrap().metadata().unwrap();
        assert_eq!((stdin.dev(), stdin.ino()), (null.dev(), null.ino()));
        owner.release().unwrap();
        assert!(
            !Owner::is_held(&root).unwrap(),
            "stdin or a spare descriptor still holds the lock"
        );
        fs::write(root.join("child-released"), "").unwrap();
    }
}
