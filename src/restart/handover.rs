//! A failed quiet check can be retried. Each attempt therefore gets a new
//! immutable plan and exactly one decision, bound to that plan and process.
use super::procs::{legacy_ancestors, observe, Process};
use super::record::{file_hash, pinned_json, read_json, write_json, Owner, Record};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, DirBuilder, File};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Child;
use std::time::Duration;
use tokio::time::{sleep, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Handover {
    pub request_sha256: String,
    pub old_app: Process,
    pub legacy_supervisors: Vec<Process>,
    pub kept_sha256: String,
    pub candidate_sha256: String,
}

#[derive(Debug, Clone)]
pub struct Attempt {
    pub id: String,
    pub sha256: String,
    pub(crate) dir: PathBuf,
    pub handover: Handover,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Go,
    Abort,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Worker {
    Supervisor,
    Watch,
}

pub(crate) struct Helpers {
    pub(crate) supervisor: Child,
    pub(crate) watch: Option<Child>,
}

impl Helpers {
    pub(crate) fn ready(&mut self, attempt: &Attempt) -> Result<bool> {
        let watch = self
            .watch
            .as_mut()
            .context("restart watch was not started")?;
        ensure!(
            self.supervisor.try_wait()?.is_none() && watch.try_wait()?.is_none(),
            "a handover helper ended before readiness"
        );
        Ok(attempt.ready(Worker::Supervisor, &self.supervisor)?
            && attempt.ready(Worker::Watch, watch)?)
    }
    pub(crate) async fn reap(&mut self) -> Result<()> {
        // Children are owned and unreaped until try_wait returns a status.
        for child in std::iter::once(&mut self.supervisor).chain(self.watch.iter_mut()) {
            let began = Instant::now();
            let mut signalled = false;
            while child.try_wait()?.is_none() {
                if !signalled && began.elapsed() >= Duration::from_secs(5) {
                    if let Err(error) = child.kill() {
                        if child.try_wait()?.is_none() {
                            return Err(error.into());
                        }
                    }
                    signalled = true;
                }
                ensure!(
                    began.elapsed() < Duration::from_secs(8),
                    "restart helper cleanup unconfirmed"
                );
                sleep(Duration::from_millis(50)).await;
            }
        }
        Ok(())
    }
}

impl Worker {
    fn mode(self) -> &'static str {
        match self {
            Self::Supervisor => "restart-supervisor",
            Self::Watch => "restart-watch",
        }
    }
    fn ready(self) -> &'static str {
        match self {
            Self::Supervisor => "supervisor.ready",
            Self::Watch => "watch.ready",
        }
    }
    fn log(self) -> &'static str {
        match self {
            Self::Supervisor => "supervisor.log",
            Self::Watch => "watch.log",
        }
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Decision {
    verdict: Verdict,
    attempt: String,
    handover_sha256: String,
    old_pid: u32,
    old_start: String,
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

impl Attempt {
    pub(crate) async fn confirm_serving_incumbent(
        &self,
        owner: &Owner,
        record: &Record,
    ) -> Result<()> {
        owner.verify_record(record)?;
        ensure!(
            Process::current()? == self.handover.old_app,
            "this process is not the handover incumbent"
        );
        let target = record.request()?.main_repo.join("target/release/bot-hq");
        let sha = tokio::task::spawn_blocking(move || file_hash(&target)).await??;
        ensure!(
            sha == self.handover.kept_sha256,
            "the installed executable differs from the incumbent"
        );
        Ok(())
    }

    pub(crate) fn seal(
        owner: &Owner,
        record: &Record,
        old_app: Process,
        legacy_supervisors: Vec<Process>,
        kept_sha256: String,
        candidate_sha256: String,
    ) -> Result<Self> {
        owner.verify_record(record)?;
        let request_sha256 = record.request_digest()?;
        let _: super::record::Request =
            pinned_json(&record.dir.join("request.json"), &request_sha256)?;
        ensure!(
            digest(&kept_sha256) && digest(&candidate_sha256),
            "missing executable digest"
        );
        let handover = Handover {
            request_sha256,
            old_app,
            legacy_supervisors,
            kept_sha256,
            candidate_sha256,
        };
        let id = uuid::Uuid::new_v4().simple().to_string();
        let dir = record.dir.join(format!("attempt-{id}"));
        DirBuilder::new().mode(0o700).create(&dir)?;
        let path = dir.join("handover.json");
        write_json(&path, &handover, true)?;
        let sha256 = file_hash(&path)?;
        File::open(&record.dir)?.sync_all()?;
        record.mark("handover-prepared", &id)?;
        Ok(Self {
            id,
            sha256,
            dir,
            handover,
        })
    }

    pub fn open(record: &Record, id: &str, sha256: &str) -> Result<Self> {
        ensure!(
            id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) && digest(sha256),
            "invalid restart attempt or digest"
        );
        let dir = record.dir.join(format!("attempt-{id}"));
        ensure!(
            dir.symlink_metadata()?.is_dir(),
            "restart attempt directory is unavailable"
        );
        let handover: Handover = pinned_json(&dir.join("handover.json"), sha256)?;
        let _: super::record::Request =
            pinned_json(&record.dir.join("request.json"), &handover.request_sha256)?;
        Ok(Self {
            id: id.into(),
            sha256: sha256.into(),
            dir,
            handover,
        })
    }

    fn expected(&self, verdict: Verdict) -> Decision {
        Decision {
            verdict,
            attempt: self.id.clone(),
            handover_sha256: self.sha256.clone(),
            old_pid: self.handover.old_app.pid,
            old_start: self.handover.old_app.start.clone(),
        }
    }

    /// An identical retry is harmless. Go and abort can never both win.
    pub fn decide(&self, owner: &Owner, record: &Record, verdict: Verdict) -> Result<()> {
        owner.verify_record(record)?;
        ensure!(
            self.dir.parent() == Some(record.dir.as_path())
                && self.handover.old_app == Process::current()?,
            "only the scheduling process can decide its own restart handover"
        );
        let path = self.dir.join("decision.json");
        let result = write_json(&path, &self.expected(verdict), true);
        if result.is_err() && self.decision()? == Some(verdict) {
            // A previous persist may have reached rename but failed to sync.
            File::open(&self.dir)?.sync_all()?;
            return Ok(());
        }
        result
    }

    pub fn decision(&self) -> Result<Option<Verdict>> {
        let path = self.dir.join("decision.json");
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => {
                other.context("reading restart decision")?;
            }
        }
        let decision: Decision = read_json(&path)?;
        ensure!(
            decision == self.expected(decision.verdict),
            "restart decision does not match its handover"
        );
        Ok(Some(decision.verdict))
    }

    pub fn ready(&self, worker: Worker, child: &Child) -> Result<bool> {
        let path = self.dir.join(worker.ready());
        if !path.try_exists()? {
            return Ok(false);
        }
        let acknowledged: Process = read_json(&path)?;
        ensure!(
            acknowledged.pid == child.id()
                && observe(child.id())?.is_some_and(|(p, _)| p == acknowledged),
            "restart readiness belongs to another process"
        );
        Ok(true)
    }
}

/// A ready worker's birth identity also covers a renamed image. The path
/// census includes a worker that has started but has yet to acknowledge.
pub(crate) fn helpers_running(record: &Record) -> Result<bool> {
    for entry in fs::read_dir(&record.dir)? {
        let entry = entry?;
        if !entry
            .file_name()
            .as_encoded_bytes()
            .starts_with(b"attempt-")
        {
            continue;
        }
        ensure!(
            entry.file_type()?.is_dir(),
            "invalid restart attempt directory"
        );
        for worker in [Worker::Supervisor, Worker::Watch] {
            let path = entry.path().join(worker.ready());
            if path.try_exists()? && !read_json::<Process>(&path)?.has_exited()? {
                return Ok(true);
            }
        }
    }
    let image = record.dir.canonicalize()?.join("bot-hq");
    Ok(!super::procs::running_images(&[image])?.is_empty())
}

/// Keep the executable that is actually serving. A rebuild at the same
/// path while the app was running invalidates this handover.
pub async fn prepare(
    owner: &Owner,
    record: &Record,
    artifact: &super::build::Artifact,
    cancel: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<Attempt> {
    use crate::core::build_info::{exe_state, launch_stamp, BuildManifest, ExeState};
    owner.verify_record(record)?;
    let request = record.request()?;
    let incumbent = Process::current()?;
    let exe = request
        .main_repo
        .join("target/release/bot-hq")
        .canonicalize()?;
    let launch = launch_stamp().context("incumbent has no recorded executable")?;
    ensure!(
        launch.path.canonicalize()? == exe
            && incumbent.program.canonicalize()? == exe
            && exe_state(Some(launch)) == ExeState::Current,
        "incumbent executable has changed since launch"
    );
    let kept = record.dir.join("bot-hq");
    let dir = record.dir.clone();
    let copy = kept.clone();
    let candidate_sha = artifact.sha256.clone();
    let kept_sha = tokio::task::spawn_blocking(move || -> Result<String> {
        let kept_sha = if copy.try_exists()? {
            file_hash(&copy)?
        } else {
            super::build::copy_executable(&exe, &copy)?
        };
        ensure!(
            file_hash(&exe)? == kept_sha && file_hash(&dir.join("candidate"))? == candidate_sha,
            "an executable changed before handover"
        );
        Ok(kept_sha)
    })
    .await??;
    let scratch = tempfile::tempdir_in(&record.dir)?;
    let bytes =
        super::build::probe(&kept, scratch.path(), &["build-info", "--json"], cancel).await?;
    let manifest: BuildManifest = serde_json::from_slice(&bytes)?;
    ensure!(
        manifest == BuildManifest::current() && exe_state(Some(launch)) == ExeState::Current,
        "kept executable differs from the running build"
    );
    let legacy = legacy_ancestors(&request.main_repo, &incumbent)?;
    Attempt::seal(
        owner,
        record,
        incumbent,
        legacy,
        kept_sha,
        artifact.sha256.clone(),
    )
}

pub fn spawn_worker(
    worker: Worker,
    owner: &Owner,
    record: &Record,
    attempt: &Attempt,
) -> Result<Child> {
    owner.verify_record(record)?;
    let local = record
        .dir
        .ancestors()
        .nth(2)
        .context("restart has no local directory")?;
    let log = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(record.dir.join(worker.log()))?;
    let mut cmd = crate::process::command(record.dir.join("bot-hq"));
    cmd.arg(worker.mode())
        .arg(local)
        .arg(&record.id)
        .arg(&attempt.id)
        .arg(&attempt.sha256)
        .env_clear()
        .stdout(log.try_clone()?)
        .stderr(log);
    match worker {
        Worker::Supervisor => {
            let env = super::LAUNCH_ENV
                .get()
                .context("original launch environment unavailable")?;
            cmd.envs(env.iter().map(|(k, v)| (k, v)))
                .stdin(owner.supervisor_input()?);
        }
        Worker::Watch => {
            cmd.env("PATH", "/usr/bin:/bin")
                .env("LANG", "C")
                .stdin(std::process::Stdio::null());
        }
    }
    // SAFETY: setsid is the only operation in the child before exec.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
    Ok(cmd.spawn()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restart::{
        record::{Recipient, Request},
        repository::Revision,
    };

    /// The program refuses a first word that is no command of its own, so a
    /// helper started under an unknown name would never run.
    #[test]
    fn each_helper_is_started_by_a_command_the_program_knows() {
        for worker in [Worker::Supervisor, Worker::Watch] {
            let args = ["bot-hq".to_string(), worker.mode().to_string()];
            let asked = crate::cli_args::first(&args);
            assert!(
                matches!(asked, crate::cli_args::First::Command(c) if c.name == worker.mode()),
                "{asked:?}"
            );
        }
    }

    #[test]
    fn retry_has_its_own_decision_and_only_the_scheduling_process_can_give_go() {
        let local = tempfile::tempdir().unwrap();
        let owner = Owner::take(local.path()).unwrap();
        let record = owner
            .schedule(&Request {
                revision: Revision {
                    commit: "a".repeat(40),
                    branch: "candidate".into(),
                    review: "Accepted fixture".into(),
                },
                main_repo: "/fixture".into(),
                main_from: "b".repeat(40),
                running_build: "bbbbbbb".into(),
                requested_by: Recipient {
                    session: "s-app".into(),
                    participant: 1,
                    slug: "driver".into(),
                },
                also_wake: vec![],
                request_id: None,
                max_wait_secs: 60,
                alarm_env: None,
                schema_change: None,
            })
            .unwrap();
        let old = Process::current().unwrap();
        let seal =
            |p| Attempt::seal(&owner, &record, p, vec![], "b".repeat(64), "a".repeat(64)).unwrap();
        let first = seal(old.clone());
        first.decide(&owner, &record, Verdict::Abort).unwrap();
        assert!(first.decide(&owner, &record, Verdict::Go).is_err());
        let next = seal(old.clone());
        let reader = Attempt::open(&record, &next.id, &next.sha256).unwrap();
        assert_eq!(reader.decision().unwrap(), None);
        next.decide(&owner, &record, Verdict::Go).unwrap();
        next.decide(&owner, &record, Verdict::Go).unwrap();
        assert_eq!(reader.decision().unwrap(), Some(Verdict::Go));
        assert!(Attempt::open(&record, &next.id, &"f".repeat(64)).is_err());
        let wrong_process = seal(Process {
            start: "another incarnation".into(),
            ..old
        });
        assert!(wrong_process.decide(&owner, &record, Verdict::Go).is_err());
        assert_eq!(wrong_process.decision().unwrap(), None);
        // A decision for another attempt cannot authorize this one.
        fs::copy(
            first.dir.join("decision.json"),
            next.dir.join("decision.json"),
        )
        .unwrap();
        assert!(reader.decision().is_err());
    }
}
