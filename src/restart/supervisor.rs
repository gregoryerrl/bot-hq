//! The detached process from the kept executable. The supervisor never sends
//! an alarm. All application launches use the original in-memory environment.
use super::admission::{ReadyState, Replacement};
use super::handover::{Attempt, Verdict};
use super::install::{
    backup_classic, backup_planner, rehearsal_migrator, rehearse_classic, schemas, StagedBinary,
};
use super::procs::{installed_apps, retire_legacy, Process};
use super::record::{file_hash, read_json, write_json, Owner, Record, Request};
use anyhow::{bail, ensure, Context, Result};
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::Duration;
use tokio::time::{sleep, Instant};

#[derive(Clone, Copy)]
struct Timing {
    poll: Duration,
    handover: Duration,
    slow_stop: Duration,
    stop: Duration,
    legacy: Duration,
    window: Duration,
    /// How long a kept build whose signaling serves may take to open its
    /// planner before it is recorded as running without it.
    late: Duration,
    monitor: Duration,
    /// How long a passing process of the installed executable may delay a
    /// launch before it counts as a running application.
    absent: Duration,
}

const TIMING: Timing = Timing {
    poll: Duration::from_millis(200),
    handover: Duration::from_secs(3600),
    slow_stop: Duration::from_secs(60),
    stop: Duration::from_secs(600),
    legacy: Duration::from_secs(20),
    window: Duration::from_secs(60),
    late: Duration::from_secs(300),
    monitor: Duration::from_secs(1800),
    absent: Duration::from_secs(15),
};

struct Supervisor<'a> {
    record: &'a Record,
    attempt: &'a Attempt,
    request: Request,
    local: PathBuf,
    binary: PathBuf,
    env: &'a [(OsString, OsString)],
    timing: Timing,
    expected: (i64, i64),
    owner: Option<Owner>,
    candidate_started: bool,
    /// What the candidate's receipt showed of its admission point (the
    /// second protocol): the statement a kept-for-decision record carries.
    admission: Admission,
    /// The data home's lock, held exclusively from before a schema change's
    /// copies (or a restore) until the next launch, which receives it.
    instance: Option<std::fs::File>,
    /// Run by a person (`restart-recover`): nothing is replaced while a
    /// build or `./start` runs in the checkout.
    manual: bool,
    /// The person chose `restore-copies`: both databases are put back from
    /// this record's copies before the kept build starts on them.
    restore: bool,
}

/// How far a second-protocol candidate got, by its own receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Admission {
    /// No receipt from this launch was ever found.
    Never,
    /// A valid receipt from this launch, first seen at this time (UTC).
    Reached(String),
    /// A receipt was there, but never readable as this launch's.
    Unconfirmed,
}

impl Admission {
    fn statement(&self) -> String {
        match self {
            Self::Never => "the new build never reached the admission point (no receipt)".into(),
            Self::Reached(at) => {
                format!("the new build reached the admission point by {at}; writers may have run")
            }
            Self::Unconfirmed => {
                "admission could not be confirmed (receipt unreadable or malformed)".into()
            }
        }
    }
}

enum Instruction {
    Abort,
    Install,
    LaunchUnchanged,
}

impl Supervisor<'_> {
    async fn instruction(&self, exited: &impl Fn() -> Result<bool>) -> Result<Instruction> {
        let began = Instant::now();
        let mut invalid_reported = false;
        loop {
            let decision = self.attempt.decision();
            match decision {
                Ok(Some(Verdict::Abort)) => return Ok(Instruction::Abort),
                Ok(Some(Verdict::Go)) => return Ok(Instruction::Install),
                Err(_) if !invalid_reported => {
                    self.record.mark("go-invalid", &self.attempt.id)?;
                    invalid_reported = true;
                }
                _ => (),
            }
            if exited()? {
                // The app could have published its decision and then exited
                // between the two reads above. Its final decision is visible now.
                return Ok(match self.attempt.decision() {
                    Ok(Some(Verdict::Go)) => Instruction::Install,
                    Ok(Some(Verdict::Abort)) => Instruction::Abort,
                    _ => Instruction::LaunchUnchanged,
                });
            }
            ensure!(
                began.elapsed() < self.timing.handover,
                "handover deadline expired with the incumbent alive"
            );
            sleep(self.timing.poll).await;
        }
    }

    async fn wait_for_stop(&self, exited: &impl Fn() -> Result<bool>) -> Result<()> {
        let began = Instant::now();
        let mut slow = false;
        while !exited()? {
            if !slow && began.elapsed() >= self.timing.slow_stop {
                self.record.mark("stop-slow", "")?;
                slow = true;
            }
            if began.elapsed() >= self.timing.stop {
                self.record.mark("stop-failed", "")?;
                bail!("incumbent stayed alive through the stop deadline");
            }
            sleep(self.timing.poll).await;
        }
        for process in &self.attempt.handover.legacy_supervisors {
            let began = Instant::now();
            let mut signalled = false;
            while !process.has_exited()? {
                if !signalled && began.elapsed() >= self.timing.legacy {
                    retire_legacy(&self.request.main_repo, process)?;
                    signalled = true;
                }
                ensure!(
                    began.elapsed() < self.timing.legacy * 2,
                    "legacy supervisor did not exit"
                );
                sleep(self.timing.poll).await;
            }
        }
        Ok(())
    }

    async fn reserve_startup(&self) -> Result<Replacement> {
        let admission = Replacement::reserve(&self.request.main_repo)?;
        self.require_absent().await?;
        // LockGuard at normal startup already replaces a dead PID. Clearing
        // its own stale PID also handles the case where that number was reused.
        let lock = self.local.join("lock");
        match fs::read_to_string(&lock) {
            Ok(s) if s.trim().parse::<u32>().ok() == Some(self.attempt.handover.old_app.pid) => {
                fs::remove_file(&lock)?;
            }
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        Ok(admission)
    }

    async fn require_absent(&self) -> Result<()> {
        let repo = &self.request.main_repo;
        wait_absent(
            || installed_apps(repo),
            self.timing.absent,
            self.timing.poll,
        )
        .await
    }

    /// Called only after `require_absent` has waited out passing processes.
    fn launch(
        &self,
        sha: &str,
        admission: Replacement,
        ready: &Path,
        candidate: bool,
        instance: Option<std::fs::File>,
    ) -> Result<Child> {
        // Counted by the app from its own process start, this clock's spawn.
        // A candidate's ends a margin before the window, so its degraded
        // receipt comes before the stop. A kept build's is the whole late
        // bound: a slow planner is not reported degraded before it.
        let patience = if candidate {
            self.timing
                .window
                .saturating_sub(Duration::from_secs(5))
                .as_secs()
                .max(1)
        } else {
            self.timing.late.max(self.timing.window).as_secs().max(1)
        };
        ensure!(
            file_hash(&self.binary)? == sha,
            "installed executable changed before launch"
        );
        let log = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.local.join("bot-hq.log"))?;
        let data = self
            .local
            .parent()
            .context("restart has no data directory")?;
        let mut launch = crate::process::command(&self.binary);
        launch
            .current_dir(&self.request.main_repo)
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k, v)))
            .env("BOT_HQ_DATA_DIR", data)
            .env("BOT_HQ_RESTART_ID", &self.record.id)
            .env(super::admission::READY_ENV, ready)
            .env(super::admission::PATIENCE_ENV, patience.to_string())
            .env("BOT_HQ_NO_STARTUP_DIALOG", "1")
            // A supervised build passes its own environment on to the next
            // restart: only this launch decides the protocol key.
            .env_remove(super::admission::PROTOCOL_ENV)
            .envs(
                (candidate && self.request.schema_change.is_some())
                    .then_some((super::admission::PROTOCOL_ENV, "2")),
            )
            .stdin(admission.into_child_input())
            .stdout(log.try_clone()?)
            .stderr(log)
            .process_group(0);
        // The launch keeps the data home's lock; this copy closes on return.
        super::instance::pass_to(&mut launch, instance.as_ref());
        Ok(launch.spawn()?)
    }

    async fn startup_window(
        &mut self,
        sha: &str,
        candidate: bool,
        admission: Replacement,
    ) -> Result<Child> {
        let kind = if candidate { "candidate" } else { "old" };
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let receipt = self.attempt.dir.join(format!("ready-{kind}-{nonce}.json"));
        self.require_absent().await?;
        let launched = Instant::now();
        let instance = self.instance.take();
        let mut child = self.launch(sha, admission, &receipt, candidate, instance)?;
        self.candidate_started |= candidate;
        self.record.mark(
            if candidate {
                "candidate-launched"
            } else {
                "launched-old"
            },
            &child.id().to_string(),
        )?;
        // A candidate must be ready inside the window. A kept build whose
        // signaling serves is kept running: it may still become ready (late)
        // until `late`, or it reports, or is found, without its planner.
        let window_end = launched + self.timing.window;
        let late_end = launched + self.timing.late.max(self.timing.window);
        let mut ready = false;
        let mut late = false;
        let mut said = None;
        loop {
            if candidate {
                self.note_admission(&receipt, &child);
            }
            said = self.receipt(&receipt, &child)?.or(said);
            if !ready && matches!(&said, Some((ReadyState::Ready, _))) {
                ready = true;
                late = Instant::now() > window_end;
                self.record
                    .mark(&format!("{kind}-ready"), &child.id().to_string())?;
            }
            if let Some(status) = child.try_wait()? {
                if candidate {
                    self.note_admission(&receipt, &child);
                }
                self.record.mark(
                    if candidate {
                        "candidate-gone"
                    } else {
                        "old-gone"
                    },
                    &status.to_string(),
                )?;
                bail!("application exited inside the startup window ({status})");
            }
            let now = Instant::now();
            let degraded = matches!(&said, Some((ReadyState::Degraded, _)));
            let end = match &said {
                _ if ready || candidate => window_end,
                Some((ReadyState::Serving, _)) => late_end,
                _ => window_end,
            };
            if (!candidate && degraded) || (ready && now >= window_end) || now >= end {
                break;
            }
            sleep(self.timing.poll.min(end.saturating_duration_since(now))).await;
        }
        if candidate {
            self.note_admission(&receipt, &child);
        }
        // A receipt is read once; at the end the same child must still run,
        // from the very file this supervisor verified and started.
        if let Some(status) = child.try_wait()? {
            if candidate {
                self.note_admission(&receipt, &child);
            }
            self.record.mark(
                if candidate {
                    "candidate-gone"
                } else {
                    "old-gone"
                },
                &status.to_string(),
            )?;
            bail!("application exited at the end of the startup window ({status})");
        }
        let outcome = match (&said, ready) {
            (_, true) => Ok(if candidate {
                "window-passed"
            } else if late {
                "old-ready-late"
            } else {
                "old-window-passed"
            }),
            (Some((ReadyState::Degraded, why)), false) if !candidate => Err(why
                .clone()
                .unwrap_or_else(|| "the planner did not open".into())),
            (Some((ReadyState::Serving, _)), false) if !candidate => Err(format!(
                "the planner did not open within {} s of the launch",
                self.timing.late.as_secs()
            )),
            _ => {
                return Err(self
                    .failed_start(
                        &mut child,
                        kind,
                        "unready",
                        "did not report ready inside the startup window".into(),
                        &receipt,
                    )
                    .await)
            }
        };
        match file_hash(&self.binary) {
            Ok(now) if now == sha => (),
            found => {
                let why = format!(
                    "installed executable changed inside the startup window (now {})",
                    found.unwrap_or_else(|e| format!("unreadable: {e:#}"))
                );
                return Err(self
                    .failed_start(&mut child, kind, "replaced", why, &receipt)
                    .await);
            }
        }
        // A schema change passes only at the schemas it declared, read while
        // the installation is still held; a failed read is unexpected too.
        let outcome = match (outcome, &self.request.schema_change) {
            (Ok("window-passed"), Some(change)) => match schemas(&self.local).await {
                // The read took time: the candidate must still run.
                _ if child.try_wait()?.is_some() => {
                    let status = child.try_wait()?.map(|s| s.to_string());
                    let status = status.unwrap_or_default();
                    self.note_admission(&receipt, &child);
                    self.record.mark("candidate-gone", &status)?;
                    bail!("application exited at the end of the startup window ({status})");
                }
                Ok(found) if found == change.after() => Ok("window-passed"),
                found => {
                    let found = found.map_or_else(
                        |e| format!("unreadable: {e:#}"),
                        |(c, p)| format!("classic {c} planner {p}"),
                    );
                    self.record.mark(
                        "schemas-unexpected",
                        &format!(
                            "pid {}: the new build serves, but the live schemas are {found}, not classic {} planner {}",
                            child.id(),
                            change.classic_to,
                            change.planner_to
                        ),
                    )?;
                    if let Some(owner) = self.owner.take() {
                        owner.release()?;
                    }
                    return Ok(child);
                }
            },
            (outcome, _) => outcome,
        };
        match outcome {
            Ok(step) => {
                let detail = match (&self.request.schema_change, step) {
                    (Some(change), "window-passed") => format!(
                        "{} classic {} planner {}",
                        child.id(),
                        change.classic_to,
                        change.planner_to
                    ),
                    _ => child.id().to_string(),
                };
                self.record.mark(step, &detail)?
            }
            Err(why) => {
                // The alarm may go while exactly this process runs.
                let process = super::procs::observe(child.id())?
                    .context("the kept build ended while it was recorded")?
                    .0;
                write_json(&self.attempt.dir.join("degraded.json"), &process, true)?;
                self.record.mark("old-degraded", &why)?;
            }
        }
        if let Some(owner) = self.owner.take() {
            owner.release()?;
        }
        Ok(child)
    }

    /// Stop a start that did not qualify, then record why. The file is
    /// left as found: recovery restores only this handover's own builds.
    async fn failed_start(
        &mut self,
        child: &mut Child,
        kind: &str,
        step: &str,
        why: String,
        receipt: &Path,
    ) -> anyhow::Error {
        let status = match stop_group(child, self.timing.poll).await {
            Ok(status) => {
                if kind == "candidate" {
                    self.note_admission(receipt, child);
                }
                status
            }
            Err(error) => {
                if let Err(e) = self
                    .record
                    .mark(&format!("{kind}-stop-unconfirmed"), &format!("{error:#}"))
                {
                    return e;
                }
                return error.context(StopUnconfirmed);
            }
        };
        if let Err(e) = self
            .record
            .mark(&format!("{kind}-{step}"), &format!("{why}; {status}"))
        {
            return e;
        }
        anyhow::anyhow!("application {why} ({status})")
    }

    /// Note how far the candidate got: a valid receipt of this launch (any
    /// state) once, else whether any receipt file was there at all.
    /// A read that fails is not evidence either way: unconfirmed. Called
    /// while the candidate runs and again once its exit is confirmed, so a
    /// receipt written just before it ended is still seen.
    fn note_admission(&mut self, receipt: &Path, child: &Child) {
        if matches!(self.admission, Admission::Reached(_)) {
            return;
        }
        match receipt.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return,
            Err(_) => (),
            Ok(_) => {
                if let Ok(Some(_)) = self.receipt(receipt, child) {
                    self.admission = Admission::Reached(crate::storage::now_utc());
                    return;
                }
            }
        }
        self.admission = Admission::Unconfirmed;
    }

    /// What the launched process itself reported, from the executable this
    /// supervisor verified and started; `None` without a valid receipt.
    fn receipt(
        &self,
        receipt: &Path,
        child: &Child,
    ) -> Result<Option<(ReadyState, Option<String>)>> {
        match receipt.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
            Ok(_) => (),
        }
        let Ok(said) = read_json::<super::admission::ReadyReceipt>(receipt) else {
            return Ok(None);
        };
        Ok((said.pid == child.id()
            && said.image.canonicalize().ok() == self.binary.canonicalize().ok())
        .then(|| (said.state(), said.why.clone())))
    }

    async fn install(&mut self) -> Result<Child> {
        let new = self.attempt.handover.candidate_sha256.clone();
        let staged = StagedBinary::stage(&self.record.dir.join("candidate"), &self.binary, &new)?;
        let admission = self.reserve_startup().await?;
        let head = super::repository::clean_main_head(&self.request.main_repo).await?;
        ensure!(
            head.eq_ignore_ascii_case(&self.request.revision.commit),
            "main moved since the handover"
        );
        if self.request.schema_change.is_some() {
            // No GUI of this build or later may start between the copies and
            // the candidate, which receives this hold.
            let file = super::instance::open(&self.local)?;
            ensure!(
                super::instance::try_lock(&file, libc::LOCK_EX)?,
                "another bot-hq holds this data home"
            );
            self.instance = Some(file);
        }
        ensure!(
            schemas(&self.local).await? == self.expected,
            "live database schemas changed before install"
        );
        let hash = backup_planner(
            &self.local,
            &self.record.dir.join("planner-before.db"),
            self.expected.1,
        )
        .await?;
        self.record.mark("planner-backed-up", &hash)?;
        if let Some(change) = self.request.schema_change.clone() {
            self.copy_and_rehearse(&change).await?;
        }
        let before = self.record.dir.join("bot-hq.log.before");
        if self.local.join("bot-hq.log").try_exists()? {
            ensure!(!before.try_exists()?, "previous log was already retained");
            fs::rename(self.local.join("bot-hq.log"), before)?;
        }
        self.require_absent().await?;
        staged.publish(&admission, &self.attempt.handover.kept_sha256)?;
        self.record.mark("swapped", &new)?;
        self.startup_window(&new, true, admission).await
    }

    /// The second protocol, with the app stopped and nothing swapped: keep
    /// a verified copy of the classic database beside the planner's, then
    /// run the candidate's migrations on a clone of that copy. A failure
    /// fails the install before the swap, so the kept build relaunches on
    /// the untouched databases.
    async fn copy_and_rehearse(&self, change: &super::repository::SchemaChange) -> Result<()> {
        // The added texts, by their pinned blob ids, before any copy.
        let texts = super::repository::added_texts(&self.request.main_repo, change).await?;
        let migrator = rehearsal_migrator(change, &texts)?;
        let started = Instant::now();
        let copy = backup_classic(
            &self.local,
            &self.record.dir.join("classic-before.db"),
            self.expected.0,
        )
        .await?;
        self.record.mark(
            "classic-backed-up",
            &format!(
                "{} copy {} bytes, source {} bytes, {} ms",
                copy.sha256,
                copy.bytes,
                copy.source_bytes,
                started.elapsed().as_millis()
            ),
        )?;
        if change.added.is_empty() {
            return Ok(()); // Only the planner rises: nothing to rehearse.
        }
        let started = Instant::now();
        match rehearse_classic(
            &self.record.dir.join("classic-before.db"),
            &self.record.dir,
            &migrator,
            change.classic_to,
        )
        .await
        {
            Ok(()) => self.record.mark(
                "rehearsed",
                &format!(
                    "classic {} → {} in {} ms",
                    change.classic_from,
                    change.classic_to,
                    started.elapsed().as_millis()
                ),
            ),
            Err(error) => {
                self.record.mark("rehearsal-failed", &format!("{error:#}"))?;
                Err(error)
            }
        }
    }

    async fn recover(&mut self, may_restore: bool) -> Result<Child> {
        self.require_absent().await?;
        let old = self.attempt.handover.kept_sha256.clone();
        let there = match self.binary.symlink_metadata() {
            Ok(_) => Some(file_hash(&self.binary)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let staged = if there.as_ref() != Some(&old) {
            ensure!(
                may_restore
                    && there
                        .as_ref()
                        .is_none_or(|sha| sha == &self.attempt.handover.candidate_sha256),
                "installed binary is outside this handover; retained for decision"
            );
            Some(StagedBinary::stage(
                &self.record.dir.join("bot-hq"),
                &self.binary,
                &old,
            )?)
        } else {
            None
        };
        let admission = self.reserve_startup().await?;
        if self.manual {
            // Again, now that no app can start: a census, not a lock.
            let builds = super::procs::checkout_builds(&self.request.main_repo)?;
            if !builds.is_empty() {
                return Err(anyhow::anyhow!(
                    "a build or ./start runs in {} ({})",
                    self.request.main_repo.display(),
                    builds.join(", ")
                )
                .context(BuildsRunning));
            }
        }
        if self.restore {
            // Its lock passes to the kept build: nothing starts between.
            let lock =
                super::restore::restore(self.record, self.attempt, &self.local, self.expected)
                    .await
                    .context(RestoreNotDone)?;
            self.instance = Some(lock);
        }
        if let Some(staged) = staged {
            match there {
                Some(hash) => staged.publish(&admission, &hash)?,
                None => staged.restore_missing(&admission)?,
            }
            self.record.mark("restored", &old)?;
        }
        if self.candidate_started && schemas(&self.local).await.ok() != Some(self.expected) {
            let mut detail = "database schemas differ from the kept build".to_owned();
            if self.request.schema_change.is_some() && !self.manual {
                detail = format!("{detail}; {}", self.admission.statement());
            }
            self.record.mark("db-kept-for-decision", &detail)?;
            bail!("kept build cannot open the current databases");
        }
        self.startup_window(&old, false, admission).await
    }

    async fn run(&mut self, exited: impl Fn() -> Result<bool>) -> Result<()> {
        let instruction = self.instruction(&exited).await?;
        if matches!(instruction, Instruction::Abort) {
            self.record.mark("handover-aborted", &self.attempt.id)?;
            return Ok(()); // The incumbent retains its copy of the lock.
        }
        self.wait_for_stop(&exited).await?;
        let mut child = match instruction {
            Instruction::Install => match self.install().await {
                Ok(child) => child,
                // Nothing is started beside a start that may still run.
                Err(e) if e.downcast_ref::<StopUnconfirmed>().is_some() => return Err(e),
                Err(e) => {
                    self.record.mark("install-failed", &format!("{e:#}"))?;
                    // The kept build takes the data home's lock itself.
                    self.instance = None;
                    self.recover(true).await?
                }
            },
            Instruction::LaunchUnchanged => {
                self.record.mark("app-gone-without-go", &self.attempt.id)?;
                self.recover(false).await?
            }
            Instruction::Abort => unreachable!(),
        };
        let end = Instant::now() + self.timing.monitor;
        while Instant::now() < end {
            if let Some(status) = child.try_wait()? {
                self.record.mark(
                    if status.success() {
                        "ended-deliberately"
                    } else {
                        "crashed-after-window"
                    },
                    &status.to_string(),
                )?;
                break;
            }
            sleep(self.timing.poll).await;
        }
        Ok(())
    }
}

/// Processes of the installed executable that only pass through (a hook, a
/// policy check) end on their own: wait a bounded time before refusing. A
/// look that fails (a process unreadable at that instant, such as one that
/// dies in exec) is not an answer either: look again, and fail with its
/// error only when the bound ends without a successful empty look.
async fn wait_absent(
    probe: impl Fn() -> Result<Vec<Process>>,
    limit: Duration,
    poll: Duration,
) -> Result<()> {
    let end = Instant::now() + limit;
    loop {
        let running = match probe() {
            Ok(running) => running,
            Err(error) if Instant::now() >= end => return Err(error),
            Err(_) => {
                sleep(poll).await;
                continue;
            }
        };
        if running.is_empty() {
            return Ok(());
        }
        if Instant::now() >= end {
            let pids = running
                .iter()
                .map(|p| format!("pid {}", p.pid))
                .collect::<Vec<_>>();
            bail!(
                "an installed application is running ({}) after {} ms",
                pids.join(", "),
                limit.as_millis()
            );
        }
        sleep(poll).await;
    }
}

/// A person's recovery found a build or launcher in the checkout under
/// startup admission, before anything was put back.
#[derive(Debug)]
struct BuildsRunning;

impl std::fmt::Display for BuildsRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("nothing was replaced")
    }
}

/// A person's chosen restore stopped before the kept build could start.
#[derive(Debug)]
struct RestoreNotDone;

impl std::fmt::Display for RestoreNotDone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the database restore stopped")
    }
}

/// A start whose processes could not be confirmed stopped: no rollback may
/// launch another copy beside it.
#[derive(Debug)]
struct StopUnconfirmed;

impl std::fmt::Display for StopUnconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the unready start's processes were not confirmed stopped")
    }
}

/// Stop a launched application and everything in its process group: a
/// polite signal first, then a forced one, then reap it.
///
/// The leader stays unreaped until the group has been killed: while it is a
/// zombie its id, and so the group's id, cannot be reused. Each wait is
/// bounded, and an end that cannot be confirmed is an error, never a rollback.
async fn stop_group(child: &mut Child, poll: Duration) -> Result<std::process::ExitStatus> {
    let group = i32::try_from(child.id())?;
    let leader_exited = |limit: Duration| async move {
        let end = Instant::now() + limit;
        loop {
            if exited_unreaped(group)? {
                return Ok::<_, anyhow::Error>(true);
            }
            if Instant::now() >= end {
                return Ok(false);
            }
            sleep(poll).await;
        }
    };
    // SAFETY: the child was spawned as the leader of its own process group
    // and is not reaped before the last signal below.
    unsafe { libc::killpg(group, libc::SIGTERM) };
    if !leader_exited(Duration::from_secs(10)).await? {
        unsafe { libc::killpg(group, libc::SIGKILL) };
        ensure!(
            leader_exited(Duration::from_secs(10)).await?,
            "the unready application did not exit after SIGKILL"
        );
    }
    // Its helpers share the group; none may outlive the start.
    unsafe { libc::killpg(group, libc::SIGKILL) };
    let status = child.wait()?;
    let end = Instant::now() + Duration::from_secs(10);
    // Until the group is gone: macOS answers EPERM while a member is a zombie.
    loop {
        // SAFETY: signal 0 only probes whether any member of the group remains.
        if unsafe { libc::killpg(group, 0) } != 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                break;
            }
            ensure!(
                error.raw_os_error() == Some(libc::EPERM),
                "cannot confirm the unready application's processes ended: {error}"
            );
        }
        ensure!(
            Instant::now() < end,
            "processes of the unready application are still running"
        );
        sleep(poll).await;
    }
    Ok(status)
}

/// Whether the process has exited, leaving it a zombie (`WNOWAIT`).
fn exited_unreaped(pid: i32) -> Result<bool> {
    // SAFETY: a zeroed siginfo_t is a valid out-parameter for waitid.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    loop {
        // SAFETY: waits on our own child without reaping it.
        let r = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if r == 0 {
            #[cfg(target_os = "linux")]
            // SAFETY: waitid filled the record for a child state change.
            let found = unsafe { info.si_pid() };
            #[cfg(not(target_os = "linux"))]
            let found = info.si_pid;
            return Ok(found != 0);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error.into());
        }
    }
}

pub(super) async fn supervise(
    record: &Record,
    attempt: &Attempt,
    owner: Owner,
    local: &Path,
    env: &[(OsString, OsString)],
) -> Result<()> {
    let request = record.request()?;
    let binary = request.main_repo.join("target/release/bot-hq");
    let kept = record.dir.join("bot-hq");
    let me = Process::current()?;
    ensure!(
        attempt.handover.old_app.program.canonicalize()? == binary.canonicalize()?,
        "handover incumbent was not the installed release executable"
    );
    ensure!(
        me.program.canonicalize()? == kept.canonicalize()?
            && file_hash(&kept)? == attempt.handover.kept_sha256,
        "restart supervisor must run from the verified kept executable"
    );
    write_json(&attempt.dir.join("supervisor.ready"), &me, true)?;
    record.mark("supervisor-ready", &me.pid.to_string())?;
    let build = crate::core::build_info::BuildManifest::current();
    let mut job = Supervisor {
        record,
        attempt,
        owner: Some(owner),
        local: local.to_owned(),
        binary,
        request,
        env,
        expected: (build.classic_migration, build.planner_schema),
        timing: TIMING,
        candidate_started: false,
        admission: Admission::Never,
        instance: None,
        manual: false,
        restore: false,
    };
    let result = job.run(|| attempt.handover.old_app.has_exited()).await;
    if let Err(error) = &result {
        record.mark("supervisor-failed", &format!("{error:#}"))?;
    }
    // Nothing restarts a watch that died: through the half hour the watch
    // would cover, alarm in its place when bot-hq is down.
    if let Err(alarm) = super::watch::after_supervision(
        record,
        attempt,
        result.is_err(),
        super::alarm::Pushover::new,
    )
    .await
    {
        let _ = record.try_mark("alarm-failed", &format!("stand-in: {alarm:#}"));
    }
    result
}

/// The refusal for a `restart38.owner` a legacy installer or recovery left.
/// It shows the removal by hand only when `procs::legacy_owner` confirmed the
/// owner and every launcher or build gone; otherwise the wait stands.
fn legacy_owner_refusal(
    local: &Path,
    record: &Record,
    error: &anyhow::Error,
    help: &str,
) -> Option<anyhow::Error> {
    use super::procs::{legacy_owner, LegacyOwner};
    let wait = format!(
        "Wait 10 minutes and run this command again. If it still refuses after 30 minutes, \
         leave everything as it is and {help}."
    );
    let state = match record.request() {
        Ok(request) => legacy_owner(local, &request.main_repo),
        Err(e) => LegacyOwner::Held(format!("the restart request is unreadable: {e:#}")),
    };
    let dir = local.join("restart38.owner");
    let shell = super::restore::shell_quote;
    let (cause, next) = match state {
        LegacyOwner::Absent => return None,
        LegacyOwner::Held(why) => (format!("{error:#}: {why}."), wait),
        LegacyOwner::Left { pid, started } => (
            format!(
                "{error:#}: {} was left by pid {pid} (started {started}), which has ended, and no \
                 legacy restart script or wrapper, bot-hq, build or ./start runs now: a killed restart or \
                 recovery left it behind.",
                dir.display()
            ),
            format!(
                "Remove it by hand, then run this command again:\n  rm {} && rmdir {}\n\
                 If anything here is unclear, leave everything as it is and {help}.",
                shell(&dir.join("owner")),
                shell(&dir)
            ),
        ),
    };
    Some(anyhow::anyhow!(
        "NOT DONE, nothing changed: {cause}\n{next}"
    ))
}

/// What a person's recovery may do with the databases, decided before
/// anything changes: `Err((cause, next))` is a refusal. Without the word, a
/// recovery starts the kept build only on databases it can open and with no
/// restore unfinished; where this restart kept copies, the refusal gives the
/// exact command that puts them back. With it, there must be copies, and
/// something to put back.
async fn database_choice(
    record: &Record,
    attempt: &Attempt,
    local: &Path,
    expected: (i64, i64),
    restore: bool,
    help: &str,
) -> std::result::Result<(), (String, String)> {
    let marker = super::instance::marker_path(local);
    let unfinished = match fs::read_to_string(&marker) {
        Ok(text) => Some(text.trim().to_owned()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => Some(format!("its marker is unreadable: {e}")),
    };
    let live = schemas(local).await.ok();
    let line = super::restore::command(record, attempt);
    let closed = super::restore::closed_warning();
    if restore {
        if !super::restore::has_copies(record, attempt) {
            return Err((
                "this restart kept no copies of both databases to put back".into(),
                format!("Leave everything as it is and {help}."),
            ));
        }
        if unfinished.is_none() && live == Some(expected) {
            return Err((
                "the live databases already have the kept build's schemas: nothing needs putting \
                 back"
                    .into(),
                "Run the same command without restore-copies to start the kept build.".into(),
            ));
        }
        return Ok(());
    }
    if let Some(text) = unfinished {
        return Err((
            format!(
                "a database restore is unfinished ({}): {text}",
                marker.display()
            ),
            format!(
                "{closed} Then finish it with the command its marker names. If that refuses, \
                 leave everything as it is and {help}."
            ),
        ));
    }
    if live == Some(expected) {
        return Ok(());
    }
    let cause = "the live database schemas are unconfirmed or incompatible with the kept build; \
                 the live files and verified backup are preserved"
        .to_owned();
    if !super::restore::has_copies(record, attempt) {
        return Err((cause, format!("Leave everything as it is and {help}.")));
    }
    Err((
        cause,
        format!(
            "This restart kept copies of both databases from before its install. Putting them \
             back discards every change made to the databases since then; the files it replaces \
             are kept in the restart record {}. {closed} Then run:\n  {line}\n\
             Or leave everything as it is and {help}.",
            record.dir.display()
        ),
    ))
}

/// Invoked by the user from the kept executable named in the alert. The
/// recorded request must still be the latest owner and both databases must
/// remain readable by this build, unless the person chose `restore-copies`:
/// then both are put back from this record's copies first (`restore.rs`).
///
/// A person runs this at a terminal while bot-hq is down, so every refusal
/// says whether anything changed and what to do next.
pub(super) async fn manual_recovery(
    record: &Record,
    attempt: &Attempt,
    local: &Path,
    env: &[(OsString, OsString)],
    restore: bool,
) -> Result<()> {
    let help = format!(
        "get help outside bot-hq (its Driver cannot answer while bot-hq is down): \
         for example, run claude in a Terminal and give it this output and the restart record {}",
        record.dir.display()
    );
    let wait = format!(
        "Wait 10 minutes and run this command again. If it still refuses after 30 minutes, \
         leave everything as it is and {help}."
    );
    let leave = format!("Leave everything as it is and {help}.");
    let refuse =
        |cause: String, next: &str| anyhow::anyhow!("NOT DONE, nothing changed: {cause}\n{next}");
    let owner = match Owner::take(local) {
        Ok(owner) => owner,
        Err(error) => {
            let supervisor = read_json::<Process>(&attempt.dir.join("supervisor.ready"))
                .ok()
                .filter(|p| matches!(p.has_exited(), Ok(false)))
                .map(|p| {
                    format!(
                        " The restart's supervisor (pid {}) still runs: it may still put the kept build back and start bot-hq by itself.",
                        p.pid
                    )
                })
                .unwrap_or_default();
            // Only when no product restart or recovery holds the lock.
            if supervisor.is_empty() && matches!(Owner::is_held(local), Ok(false)) {
                if let Some(refusal) = legacy_owner_refusal(local, record, &error, &help) {
                    return Err(refusal);
                }
            }
            return Err(refuse(format!("{error:#}.{supervisor}"), &wait));
        }
    };
    // Every refusal from here on gives the lock back at once: dropping the
    // owner alone leaves it held while a concurrently forked child keeps a
    // duplicate. Nothing here is a handover, which must not unlock.
    let released = |owner: Owner, refusal: anyhow::Error| {
        let _ = owner.release();
        refusal
    };
    if let Err(error) = owner.verify_record(record) {
        return Err(released(owner, refuse(format!("{error:#}"), &leave)));
    }
    let request = match record.request() {
        Ok(request) => request,
        Err(error) => return Err(released(owner, refuse(format!("{error:#}"), &leave))),
    };
    // A running bot-hq first: the `./start` that launched it is its parent.
    let binary = request.main_repo.join("target/release/bot-hq");
    let repo = request.main_repo.clone();
    if let Err(error) = wait_absent(|| installed_apps(&repo), TIMING.absent, TIMING.poll).await {
        return Err(released(
            owner,
            refuse(
                format!("{error:#}: bot-hq may already be running"),
                &format!(
                    "Look for its window. If there is none, wait 10 minutes and run this command \
                     again; if it still refuses after 30 minutes, leave everything as it is and {help}."
                ),
            ),
        ));
    }
    // A build or launcher in the checkout can write the executable this
    // would put back, or start bot-hq itself: wait for it to end.
    match super::procs::checkout_builds(&request.main_repo) {
        Ok(builds) if builds.is_empty() => (),
        Ok(builds) => return Err(released(
            owner,
            refuse(
                format!(
                    "a build or ./start still runs in {} ({}): it may still be starting bot-hq.",
                    request.main_repo.display(),
                    builds.join(", ")
                ),
                &wait,
            ),
        )),
        Err(error) => return Err(released(owner, refuse(format!("{error:#}"), &wait))),
    }
    let kept = record.dir.join("bot-hq");
    let me = std::env::current_exe().and_then(|p| p.canonicalize()).ok();
    let from_kept = me.is_some()
        && me == kept.canonicalize().ok()
        && file_hash(&kept).ok().as_ref() == Some(&attempt.handover.kept_sha256);
    if !from_kept {
        return Err(released(
            owner,
            refuse(
                "this command must run from the verified kept executable of this restart".into(),
                "Run it exactly as the alert gives it, in a Terminal.",
            ),
        ));
    }
    let build = crate::core::build_info::BuildManifest::current();
    let expected = (build.classic_migration, build.planner_schema);
    if let Err((cause, next)) = database_choice(record, attempt, local, expected, restore, &help).await
    {
        return Err(released(owner, refuse(cause, &next)));
    }
    let mut job = Supervisor {
        record,
        attempt,
        request,
        local: local.to_owned(),
        binary,
        env,
        timing: TIMING,
        expected,
        owner: Some(owner),
        candidate_started: true,
        admission: Admission::Never,
        instance: None,
        manual: true,
        restore,
    };
    let child = match job.recover(true).await {
        Ok(child) => child,
        Err(error) => {
            if let Some(owner) = job.owner.take() {
                let _ = owner.release();
            }
            if error.downcast_ref::<BuildsRunning>().is_some() {
                return Err(refuse(format!("{:#}", error.root_cause()), &wait));
            }
            if error.downcast_ref::<RestoreNotDone>().is_some() {
                let unfinished = super::instance::marker_path(local);
                let state = if unfinished.try_exists().unwrap_or(true) {
                    format!(
                        "The restore is unfinished and bot-hq will not start ({} stays). Every \
                         original file is kept: the copies in the restart record {}, and the files \
                         already moved under its displaced-{} folder.",
                        unfinished.display(),
                        record.dir.display(),
                        attempt.id
                    )
                } else {
                    "Nothing was moved.".into()
                };
                return Err(anyhow::anyhow!("NOT DONE: {error:#}\n{state}\n{leave}"));
            }
            return Err(anyhow::anyhow!(
                "NOT DONE: {error:#}\nThe restart record {} lists each step taken (its state file). {leave}",
                record.dir.display()
            ));
        }
    };
    let steps = record.milestones().unwrap_or_default();
    match super::status::outcome(&steps).map(|m| (m.step.as_str(), m.detail.as_str())) {
        Some(("old-degraded", why)) => println!(
            "Kept build runs without its planner (pid {}): {why}. Sessions work, native tasks do not.",
            child.id()
        ),
        Some(("old-ready-late", _)) => println!(
            "Kept build passed its startup window late (pid {}): its planner opened after the window.",
            child.id()
        ),
        _ => println!("Kept build passed its startup window (pid {}).", child.id()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restart::{record::Recipient, repository::Revision};
    use sqlx::{sqlite::SqliteConnectOptions, ConnectOptions, Connection, Executor};
    use std::process::Command;

    static BINARIES: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();

    fn fixture_binary(name: &str) -> PathBuf {
        BINARIES
            .get_or_init(|| {
                let dir = tempfile::tempdir().unwrap();
                for (name, tag) in [("old", "OLD"), ("new", "NEW")] {
                    let out = Command::new("cc")
                        .arg(format!("-DBUILD_NAME=\"{name}\""))
                        .args(
                            [
                                "FAIL", "HANG", "REPLACE", "DEGRADE", "LATE", "SERVE", "MIGRATE",
                                "ADMIT", "LATE_ADMIT",
                            ]
                                .map(|key| format!("-D{key}_KEY=\"{key}_{tag}\"")),
                        )
                        .arg(
                            Path::new(env!("CARGO_MANIFEST_DIR"))
                                .join("tests/fixtures/restart-application.c"),
                        )
                        .arg("-o")
                        .arg(dir.path().join(name))
                        .output()
                        .unwrap();
                    assert!(
                        out.status.success(),
                        "{}",
                        String::from_utf8_lossy(&out.stderr)
                    );
                }
                dir
            })
            .path()
            .join(name)
    }

    /// One fixture at a time: their apps' receipts race a 5-second window,
    /// which a full suite's load beside them can exceed.
    static FIXTURES: std::sync::LazyLock<std::sync::Arc<tokio::sync::Mutex<()>>> =
        std::sync::LazyLock::new(Default::default);

    struct Fixture {
        root: tempfile::TempDir,
        local: PathBuf,
        binary: PathBuf,
        record: Record,
        attempt: Attempt,
        owner: Option<Owner>,
        /// The kept build's schemas.
        expected: (i64, i64),
        /// A `./start` launched in its own process group.
        launcher: Option<u32>,
        /// Dropped last: after the apps are reaped and the folder is gone.
        _turn: tokio::sync::OwnedMutexGuard<()>,
    }

    /// Nothing a fixture launched outlives it: an app whose folder is
    /// deleted while it runs has no readable executable.
    impl Drop for Fixture {
        fn drop(&mut self) {
            if let Some(group) = self.launcher.take() {
                // SAFETY: the process group of the launcher this fixture started.
                unsafe { libc::killpg(group as i32, libc::SIGKILL) };
            }
            let Ok(root) = self.root.path().canonicalize() else {
                return;
            };
            let pids = fs::read_to_string(root.join("pids")).unwrap_or_default();
            for pid in pids
                .lines()
                .filter_map(|l| l.split(' ').nth(1)?.parse::<u32>().ok())
            {
                // Only a process still running one of this fixture's files.
                if !crate::restart::procs::observe(pid)
                    .ok()
                    .flatten()
                    .is_some_and(|(p, _)| p.program.starts_with(&root))
                {
                    continue;
                }
                // SAFETY: a fixture app of this test, identified above.
                unsafe { libc::kill(pid as i32, libc::SIGKILL) };
                let until = std::time::Instant::now() + Duration::from_secs(5);
                // SAFETY: WNOHANG reaps this child if it has ended, else returns.
                while unsafe { libc::waitpid(pid as i32, std::ptr::null_mut(), libc::WNOHANG) } == 0
                    && std::time::Instant::now() < until
                {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    impl Fixture {
        async fn new() -> Self {
            Self::adding(None).await
        }

        /// With `sql`, the request carries a second-protocol schema change
        /// that adds it as the next migration, its blob written to the
        /// checkout's object database (main itself does not move). The
        /// classic database is then a real one at this build's migrations,
        /// and `bot-hq.db.next` beside it is that database upgraded, for the
        /// fixture's `MIGRATE` to rename into place.
        async fn adding(sql: Option<&str>) -> Self {
            let turn = FIXTURES.clone().lock_owned().await;
            let root = tempfile::tempdir().unwrap();
            let local = root.path().join(".local");
            let repo = root.path().join("checkout");
            let binary = repo.join("target/release/bot-hq");
            fs::create_dir_all(binary.parent().unwrap()).unwrap();
            fs::create_dir_all(local.join("native")).unwrap();
            fs::copy(fixture_binary("old"), &binary).unwrap();
            let git = |args: &[&str]| {
                let out = Command::new("git")
                    .current_dir(&repo)
                    .env("GIT_CONFIG_GLOBAL", root.path().join("no-config"))
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .args(args)
                    .output()
                    .unwrap();
                assert!(
                    out.status.success(),
                    "{}",
                    String::from_utf8_lossy(&out.stderr)
                );
                String::from_utf8(out.stdout).unwrap().trim().to_owned()
            };
            git(&["init", "-q", "--template=", "-b", "main"]);
            fs::write(repo.join(".gitignore"), "/target/\n").unwrap();
            git(&["add", ".gitignore"]);
            git(&[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.test",
                "commit",
                "-qm",
                "fixture",
            ]);
            let head = git(&["rev-parse", "HEAD"]);
            let classic = if sql.is_some() {
                crate::storage::MIGRATOR.iter().map(|m| m.version).max().unwrap()
            } else {
                118
            };
            let schema_change = sql.map(|sql| {
                let name = format!("{:04}_rehearsal.sql", classic + 1);
                let file = root.path().join(&name);
                fs::write(&file, sql).unwrap();
                let blob = git(&["hash-object", "-w", file.to_str().unwrap()]);
                crate::restart::repository::SchemaChange {
                    classic_from: classic,
                    classic_to: classic + 1,
                    added: vec![crate::restart::repository::AddedMigration { name, blob }],
                    planner_from: 7,
                    planner_to: 7,
                }
            });
            for (path,sql) in [("bot-hq.db","CREATE TABLE _sqlx_migrations(version INTEGER, success INTEGER); INSERT INTO _sqlx_migrations VALUES(118,1)"),
                ("native/native.db","PRAGMA user_version=7; CREATE TABLE sample(value); INSERT INTO sample VALUES(1)")] {
                let mut db = SqliteConnectOptions::new().filename(local.join(path)).create_if_missing(true).connect().await.unwrap();
                db.execute(sql).await.unwrap();
                db.close().await.unwrap();
            }
            if let (Some(change), Some(sql)) = (&schema_change, sql) {
                let live = local.join("bot-hq.db");
                fs::remove_file(&live).unwrap();
                let open = |path: PathBuf| async move {
                    sqlx::sqlite::SqlitePoolOptions::new()
                        .max_connections(1)
                        .connect_with(
                            SqliteConnectOptions::new()
                                .filename(path)
                                .create_if_missing(true),
                        )
                        .await
                        .unwrap()
                };
                let pool = open(live.clone()).await;
                crate::storage::MIGRATOR.run(&pool).await.unwrap();
                pool.close().await;
                // A migration that fails leaves no upgraded file to rename.
                let next = local.join("bot-hq.db.next");
                fs::copy(&live, &next).unwrap();
                let pool = open(next.clone()).await;
                let upgraded = super::super::install::rehearsal_migrator(change, &[sql.to_owned()])
                    .unwrap()
                    .run(&pool)
                    .await;
                pool.close().await;
                if upgraded.is_err() {
                    fs::remove_file(&next).unwrap();
                }
            }
            let owner = Owner::take(&local).unwrap();
            let record = owner
                .schedule(&Request {
                    revision: Revision {
                        commit: head.clone(),
                        branch: "main".into(),
                        review: "Test fixture".into(),
                    },
                    main_repo: repo,
                    main_from: head.clone(),
                    running_build: head,
                    requested_by: Recipient {
                        session: "s-fixture".into(),
                        participant: 1,
                        slug: "driver".into(),
                    },
                    also_wake: vec![],
                    request_id: None,
                    max_wait_secs: 60,
                    alarm_env: None,
                    schema_change,
                })
                .unwrap();
            fs::copy(&binary, record.dir.join("bot-hq")).unwrap();
            fs::copy(fixture_binary("new"), record.dir.join("candidate")).unwrap();
            let attempt = Attempt::seal(
                &owner,
                &record,
                Process::current().unwrap(),
                vec![],
                file_hash(&binary).unwrap(),
                file_hash(&record.dir.join("candidate")).unwrap(),
            )
            .unwrap();
            Self {
                root,
                local,
                binary,
                record,
                attempt,
                owner: Some(owner),
                expected: (classic, 7),
                launcher: None,
                _turn: turn,
            }
        }

        async fn run(
            &mut self,
            verdict: Option<Verdict>,
            exited: bool,
            flags: &[&str],
        ) -> Result<()> {
            if let Some(v) = verdict {
                self.attempt
                    .decide(self.owner.as_ref().unwrap(), &self.record, v)?;
            }
            let env = flags
                .iter()
                .map(|&key| (key.into(), "1".into()))
                .collect::<Vec<_>>();
            let timing = Timing {
                poll: Duration::from_millis(10),
                handover: Duration::from_secs(1),
                slow_stop: Duration::from_millis(20),
                stop: Duration::from_millis(60),
                legacy: Duration::from_millis(50),
                window: Duration::from_secs(5),
                late: Duration::from_millis(7500),
                monitor: Duration::from_secs(4),
                absent: Duration::from_millis(200),
            };
            let mut job = Supervisor {
                record: &self.record,
                attempt: &self.attempt,
                request: self.record.request()?,
                local: self.local.clone(),
                binary: self.binary.clone(),
                env: &env,
                timing,
                expected: self.expected,
                owner: self.owner.take(),
                candidate_started: false,
                admission: Admission::Never,
                instance: None,
                manual: false,
                restore: false,
            };
            job.run(|| Ok(exited)).await
        }

        fn launches(&self) -> String {
            match fs::read_to_string(self.root.path().join("launches")) {
                Ok(s) => s,
                Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
                Err(e) => panic!("{e}"),
            }
        }
        fn marked(&self, word: &str) -> bool {
            self.record
                .milestones()
                .unwrap()
                .iter()
                .any(|m| m.step == word)
        }

        /// Every fixture process of this kind (`new`, `old`) has ended:
        /// the ones the supervisor stopped. One that passed may run on.
        fn none_left(&self, kind: &str) -> bool {
            let pids = fs::read_to_string(self.root.path().join("pids")).unwrap_or_default();
            pids.lines()
                .filter(|l| l.split(' ').next() == Some(kind))
                .all(|line| {
                    let pid: i32 = line.split(' ').nth(1).unwrap().parse().unwrap();
                    // SAFETY: signal 0 only probes for existence.
                    (unsafe { libc::kill(pid, 0) }) != 0
                })
        }
    }

    #[tokio::test]
    async fn manual_recovery_refusals_say_what_to_do_next() {
        let mut f = Fixture::new().await;
        let me = Process::current().unwrap();
        write_json(&f.attempt.dir.join("supervisor.ready"), &me, true).unwrap();
        // The restart still holds the installation lock.
        let held = format!(
            "{:#}",
            manual_recovery(&f.record, &f.attempt, &f.local, &[], false)
                .await
                .unwrap_err()
        );
        assert!(held.starts_with("NOT DONE, nothing changed:"), "{held}");
        assert!(held.contains(&format!("pid {}", me.pid)), "{held}");
        assert!(
            held.contains("Wait 10 minutes and run this command again"),
            "{held}"
        );
        assert!(held.contains("Driver cannot answer"), "{held}");
        assert!(held.contains(&f.record.dir.display().to_string()), "{held}");
        f.owner.take().unwrap().release().unwrap();
        // Run from anything but the kept executable.
        let elsewhere = format!(
            "{:#}",
            manual_recovery(&f.record, &f.attempt, &f.local, &[], false)
                .await
                .unwrap_err()
        );
        assert!(
            elsewhere.starts_with("NOT DONE, nothing changed:"),
            "{elsewhere}"
        );
        assert!(
            elsewhere.contains("exactly as the alert gives it"),
            "{elsewhere}"
        );
        assert!(!crate::restart::record::Owner::is_held(&f.local).unwrap());
    }

    #[tokio::test]
    async fn a_left_legacy_owner_is_shown_for_removal_by_hand_only_once_its_owner_is_gone() {
        let mut f = Fixture::new().await;
        f.owner.take().unwrap().release().unwrap();
        let marker = f.local.join("restart38.owner");
        fs::create_dir(&marker).unwrap();
        async fn refusal(f: &Fixture) -> String {
            format!(
                "{:#}",
                manual_recovery(&f.record, &f.attempt, &f.local, &[], false)
                    .await
                    .unwrap_err()
            )
        }
        let removal = format!(
            "rm {}/owner && rmdir {}",
            marker.display(),
            marker.display()
        );
        // Its owner still runs: wait, and nothing to remove.
        let me = std::process::id();
        let started = super::super::procs::start_text(me).unwrap().unwrap();
        fs::write(marker.join("owner"), format!("{me} {started}\n")).unwrap();
        let held = refusal(&f).await;
        assert!(held.starts_with("NOT DONE, nothing changed:"), "{held}");
        assert!(held.contains("still runs"), "{held}");
        assert!(held.contains("Wait 10 minutes"), "{held}");
        assert!(!held.contains("rmdir"), "{held}");
        // Its owner ended, and nothing of the restart runs.
        let mut ended = Command::new("/bin/sleep").arg("30").spawn().unwrap();
        let (pid, at) = (
            ended.id(),
            super::super::procs::start_text(ended.id())
                .unwrap()
                .unwrap(),
        );
        ended.kill().unwrap();
        ended.wait().unwrap();
        fs::write(marker.join("owner"), format!("{pid} {at}\n")).unwrap();
        let left = refusal(&f).await;
        assert!(left.starts_with("NOT DONE, nothing changed:"), "{left}");
        assert!(left.contains(&format!("pid {pid}")), "{left}");
        assert!(left.contains("has ended"), "{left}");
        assert!(left.contains(&removal), "{left}");
        assert!(left.contains("then run this command again"), "{left}");
        assert!(!left.contains("Wait 10 minutes"), "{left}");
        assert!(left.contains("Driver cannot answer"), "{left}");
        // ... but not while a start wrapper of the dead owner runs.
        let script = f.local.join("start-or-restore-abc1234.sh");
        fs::write(&script, "read -r -t 30 line\n").unwrap();
        let mut wrapper = Command::new("/bin/bash")
            .arg(&script)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let wrapped = refusal(&f).await;
        let _ = wrapper.kill();
        let _ = wrapper.wait();
        assert!(wrapped.contains("wrapper still runs"), "{wrapped}");
        assert!(wrapped.contains("Wait 10 minutes"), "{wrapped}");
        assert!(!wrapped.contains("rmdir"), "{wrapped}");
        // ... nor while a build runs in the checkout.
        let build = Build::in_dir(f.root.path(), &f.record.request().unwrap().main_repo);
        let building = refusal(&f).await;
        assert!(
            building.contains("a build or ./start still runs"),
            "{building}"
        );
        assert!(!building.contains("rmdir"), "{building}");
        drop(build);
        assert!(marker.join("owner").exists());
        assert!(f.launches().is_empty());
    }

    /// A `cargo` (a link to sleep) working in `dir`, ended when dropped.
    struct Build(std::process::Child);
    impl Build {
        fn in_dir(root: &Path, dir: &Path) -> Self {
            let link = root.join("cargo");
            if !link.exists() {
                std::os::unix::fs::symlink("/bin/sleep", &link).unwrap();
            }
            let child = Command::new(link)
                .arg("30")
                .current_dir(dir)
                .spawn()
                .unwrap();
            std::thread::sleep(Duration::from_millis(100));
            Self(child)
        }
    }
    impl Drop for Build {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[tokio::test]
    async fn manual_recovery_waits_while_a_build_runs_in_the_checkout() {
        let mut f = Fixture::new().await;
        f.owner.take().unwrap().release().unwrap();
        let repo = f.record.request().unwrap().main_repo;
        let build = Build::in_dir(f.root.path(), &repo);
        let refused = format!(
            "{:#}",
            manual_recovery(&f.record, &f.attempt, &f.local, &[], false)
                .await
                .unwrap_err()
        );
        assert!(
            refused.starts_with("NOT DONE, nothing changed:"),
            "{refused}"
        );
        assert!(
            refused.contains(&format!("pid {}", build.0.id())),
            "{refused}"
        );
        assert!(refused.contains("Wait 10 minutes"), "{refused}");
        // The refusal gave the lock back at once, whatever another thread
        // forked meanwhile: the next attempt can take it.
        assert!(!crate::restart::record::Owner::is_held(&f.local).unwrap());
        drop(build);
        let next = format!(
            "{:#}",
            manual_recovery(&f.record, &f.attempt, &f.local, &[], false)
                .await
                .unwrap_err()
        );
        assert!(next.contains("exactly as the alert gives it"), "{next}");
        assert!(!crate::restart::record::Owner::is_held(&f.local).unwrap());
    }

    #[tokio::test]
    async fn manual_recovery_beside_a_running_app_says_to_look_for_its_window() {
        let mut f = Fixture::new().await;
        f.owner.take().unwrap().release().unwrap();
        let repo = f.record.request().unwrap().main_repo;
        // A running app of the installed executable, launched by `./start`.
        // A link, not a copy: macOS refuses to run a copied system binary.
        fs::remove_file(&f.binary).unwrap();
        std::os::unix::fs::symlink("/bin/sleep", &f.binary).unwrap();
        fs::write(repo.join("start"), "target/release/bot-hq 30\n").unwrap();
        let mut launcher = Command::new("/bin/bash")
            .arg("./start")
            .current_dir(&repo)
            .process_group(0)
            .spawn()
            .unwrap();
        f.launcher = Some(launcher.id());
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while installed_apps(&repo).unwrap().is_empty() {
            assert!(
                std::time::Instant::now() < until,
                "the fixture app did not start"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let refused = format!(
            "{:#}",
            manual_recovery(&f.record, &f.attempt, &f.local, &[], false)
                .await
                .unwrap_err()
        );
        for app in installed_apps(&repo).unwrap() {
            // SAFETY: the fixture app this test started, by its observed pid.
            unsafe { libc::kill(app.pid as i32, libc::SIGKILL) };
        }
        // Reaped here: its group id may be reused, so Drop must not signal it.
        f.launcher = None;
        launcher.wait().unwrap();
        assert!(
            refused.contains("bot-hq may already be running"),
            "{refused}"
        );
        assert!(refused.contains("Look for its window"), "{refused}");
        assert!(!refused.contains("a build or ./start"), "{refused}");
    }

    #[tokio::test]
    async fn a_person_s_recovery_replaces_nothing_while_a_build_runs_in_the_checkout() {
        let mut f = Fixture::new().await;
        // The installed file is the candidate; recovery would put the kept build back.
        fs::copy(f.record.dir.join("candidate"), &f.binary).unwrap();
        let before = file_hash(&f.binary).unwrap();
        let repo = f.record.request().unwrap().main_repo;
        let _build = Build::in_dir(f.root.path(), &repo.clone());
        let mut job = Supervisor {
            record: &f.record,
            attempt: &f.attempt,
            request: f.record.request().unwrap(),
            local: f.local.clone(),
            binary: f.binary.clone(),
            env: &[],
            timing: Timing {
                poll: Duration::from_millis(10),
                handover: Duration::from_secs(1),
                slow_stop: Duration::from_millis(20),
                stop: Duration::from_millis(60),
                legacy: Duration::from_millis(50),
                window: Duration::from_secs(5),
                late: Duration::from_millis(7500),
                monitor: Duration::from_secs(4),
                absent: Duration::from_millis(200),
            },
            expected: (118, 7),
            owner: f.owner.take(),
            candidate_started: true,
            admission: Admission::Never,
            instance: None,
            manual: true,
            restore: false,
        };
        let error = job.recover(true).await.unwrap_err();
        assert!(error.downcast_ref::<BuildsRunning>().is_some(), "{error:#}");
        assert!(
            format!("{error:#}").contains("nothing was replaced"),
            "{error:#}"
        );
        assert_eq!(file_hash(&f.binary).unwrap(), before);
        assert!(f.launches().is_empty());
        assert!(!f.marked("restored"));
    }

    #[tokio::test]
    async fn a_passing_process_of_the_installed_image_is_waited_out() {
        let me = Process::current().unwrap();
        let seen = std::cell::Cell::new(0);
        let probe = || {
            seen.set(seen.get() + 1);
            Ok(if seen.get() < 3 {
                vec![me.clone()]
            } else {
                vec![]
            })
        };
        wait_absent(probe, Duration::from_secs(2), Duration::from_millis(10))
            .await
            .unwrap();
        assert_eq!(seen.get(), 3);
        let stays = || Ok(vec![me.clone()]);
        let began = std::time::Instant::now();
        let error = wait_absent(stays, Duration::from_millis(100), Duration::from_millis(10))
            .await
            .unwrap_err();
        assert!(began.elapsed() >= Duration::from_millis(100));
        assert!(
            format!("{error:#}").contains(&format!("pid {}", me.pid)),
            "{error:#}"
        );
    }

    #[tokio::test]
    async fn a_look_that_fails_is_retried_within_the_bound() {
        // One process unreadable at the instant of a look must not fail it.
        let seen = std::cell::Cell::new(0);
        let flaky = || {
            seen.set(seen.get() + 1);
            if seen.get() < 3 {
                bail!("could not read process 1's birth and parent")
            }
            Ok(vec![])
        };
        wait_absent(flaky, Duration::from_secs(2), Duration::from_millis(10))
            .await
            .unwrap();
        assert_eq!(seen.get(), 3);
        // A look that keeps failing fails at the bound, with its own error.
        let broken =
            || -> Result<Vec<Process>> { bail!("cannot check running application processes") };
        let began = std::time::Instant::now();
        let error = wait_absent(
            broken,
            Duration::from_millis(100),
            Duration::from_millis(10),
        )
        .await
        .unwrap_err();
        assert!(began.elapsed() >= Duration::from_millis(100));
        assert!(
            format!("{error:#}").contains("cannot check running application processes"),
            "{error:#}"
        );
    }

    #[tokio::test]
    async fn stopping_an_unready_start_leaves_no_member_of_its_group() {
        let tmp = tempfile::tempdir().unwrap();
        let helper = tmp.path().join("helper");
        // The leader dies on SIGTERM; its helper ignores it.
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg("(trap '' TERM; exec sleep 60) & echo $! > \"$1\"; wait")
            .arg("sh")
            .arg(&helper)
            .process_group(0)
            .spawn()
            .unwrap();
        let group = i32::try_from(child.id()).unwrap();
        let end = std::time::Instant::now() + Duration::from_secs(5);
        while fs::read_to_string(&helper).map_or(true, |s| s.trim().is_empty()) {
            assert!(std::time::Instant::now() < end, "helper never started");
            std::thread::sleep(Duration::from_millis(20));
        }
        stop_group(&mut child, Duration::from_millis(20))
            .await
            .unwrap();
        // SAFETY: signal 0 only probes for a remaining group member.
        assert_eq!(unsafe { libc::killpg(group, 0) }, -1);
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    }

    #[tokio::test]
    async fn a_candidate_that_never_reports_ready_is_stopped_and_the_kept_build_recovers() {
        let mut f = Fixture::new().await;
        f.run(Some(Verdict::Go), true, &["HANG_NEW"]).await.unwrap();
        assert_eq!(f.launches(), "new\nold\n");
        assert!(f.marked("candidate-unready") && !f.marked("window-passed"));
        assert!(f.marked("restored") && f.marked("old-ready") && f.marked("old-window-passed"));
        assert_eq!(
            file_hash(&f.binary).unwrap(),
            f.attempt.handover.kept_sha256
        );
        assert!(f.none_left("new"), "the hung candidate was stopped");
    }

    /// The program opens its window for no argument and refuses a word it does
    /// not know. What this launch really passes, to the new build and to the
    /// kept one, has to be the window's: refused, neither would start.
    #[tokio::test]
    async fn both_builds_are_launched_as_the_window() {
        let mut f = Fixture::new().await;
        f.run(Some(Verdict::Go), true, &["FAIL_NEW"]).await.unwrap();
        let given = fs::read_to_string(f.root.path().join("arguments")).unwrap();
        let starts: Vec<Vec<String>> = given
            .lines()
            .map(|l| l.split('\t').map(String::from).collect())
            .collect();
        let builds: Vec<&str> = starts.iter().map(|s| s[0].as_str()).collect();
        assert_eq!(builds, ["new", "old"]);
        for args in &starts {
            let asked = crate::cli_args::first(args);
            assert!(
                matches!(asked, crate::cli_args::First::Window),
                "{args:?} asks for {asked:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_executable_replaced_inside_the_window_never_passes_it() {
        let mut f = Fixture::new().await;
        // The candidate reports ready, then a rebuild replaces the file.
        let outcome = f.run(Some(Verdict::Go), true, &["REPLACE_NEW"]).await;
        assert!(outcome.is_err(), "nothing qualified is installed");
        assert_eq!(f.launches(), "new\n");
        assert!(f.marked("candidate-ready") && f.marked("candidate-replaced"));
        assert!(!f.marked("window-passed") && !f.marked("old-window-passed"));
        // The rebuilt file is kept for a person to decide, not overwritten.
        assert_eq!(fs::read_to_string(&f.binary).unwrap(), "rebuilt\n");
        assert!(!f.marked("restored"));
        assert!(
            f.none_left("new"),
            "the start beside a replaced file was stopped"
        );
    }

    fn detail(f: &Fixture, word: &str) -> String {
        f.record
            .milestones()
            .unwrap()
            .into_iter()
            .find(|m| m.step == word)
            .map(|m| m.detail)
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn a_kept_build_whose_planner_opens_after_the_window_passes_late() {
        let mut f = Fixture::new().await;
        f.run(Some(Verdict::Go), true, &["FAIL_NEW", "LATE_OLD"])
            .await
            .unwrap();
        assert_eq!(f.launches(), "new\nold\n");
        assert!(f.marked("old-ready") && f.marked("old-ready-late"));
        assert!(!f.marked("old-window-passed") && !f.marked("old-unready"));
        assert!(!f.marked("old-degraded"));
        let steps = f.record.milestones().unwrap();
        assert_eq!(
            crate::restart::status::outcome(&steps).unwrap().step,
            "old-ready-late"
        );
        assert!(!Owner::is_held(&f.local).unwrap());
    }

    #[tokio::test]
    async fn a_kept_build_without_its_planner_stays_up_and_is_recorded_degraded() {
        let mut f = Fixture::new().await;
        f.run(Some(Verdict::Go), true, &["FAIL_NEW", "DEGRADE_OLD"])
            .await
            .unwrap();
        assert_eq!(f.launches(), "new\nold\n");
        assert!(f.marked("old-degraded") && !f.marked("old-unready"));
        assert!(detail(&f, "old-degraded").contains("fixture planner unavailable"));
        assert!(!f.marked("old-window-passed"));
        // Its process is kept for the alarm, which may go while it runs.
        let kept: Process = read_json(&f.attempt.dir.join("degraded.json")).unwrap();
        let pid = fs::read_to_string(f.root.path().join("pids"))
            .unwrap()
            .lines()
            .find_map(|l| l.strip_prefix("old ").map(|p| p.parse::<u32>().unwrap()))
            .unwrap();
        assert_eq!(kept.pid, pid);
        // It still runs after supervision ended: nothing stopped it.
        let alive = matches!(kept.has_exited(), Ok(false));
        // SAFETY: the fixture's kept build, by the pid this test recorded.
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        assert!(alive, "the kept build was left running");
        let steps = f.record.milestones().unwrap();
        assert_eq!(
            crate::restart::status::outcome(&steps).unwrap().step,
            "old-degraded"
        );
        // Recorded at once, not at the window's end.
        let at = |word: &str| {
            let m = steps.iter().find(|m| m.step == word).unwrap();
            chrono::DateTime::parse_from_rfc3339(&m.at).unwrap()
        };
        assert!((at("old-degraded") - at("launched-old")).num_milliseconds() < 4000);
        assert!(!Owner::is_held(&f.local).unwrap());
        // Killed above; unreaped (its handle was dropped), so a zombie.
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while !matches!(kept.has_exited(), Ok(true)) && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(matches!(kept.has_exited(), Ok(true)));
    }

    #[tokio::test]
    async fn a_kept_build_whose_planner_never_opens_is_degraded_at_the_late_bound() {
        let mut f = Fixture::new().await;
        f.run(Some(Verdict::Go), true, &["FAIL_NEW", "SERVE_OLD"])
            .await
            .unwrap();
        assert!(f.marked("old-degraded") && !f.marked("old-ready"));
        assert!(
            detail(&f, "old-degraded").contains("did not open"),
            "{}",
            detail(&f, "old-degraded")
        );
    }

    #[tokio::test]
    async fn the_planner_patience_ends_before_a_candidate_s_window_and_at_a_kept_build_s_bound() {
        let mut f = Fixture::new().await;
        f.run(Some(Verdict::Go), true, &["FAIL_NEW"]).await.unwrap();
        // Test timing: window 5 s, late 7.5 s. A candidate's patience ends a
        // margin (5 s, at least 1 s) before the window; the kept build's is
        // the whole late bound, so a slow planner is not called degraded early.
        assert_eq!(
            fs::read_to_string(f.root.path().join("patience")).unwrap(),
            "new 1\nold 7\n"
        );
    }

    #[tokio::test]
    async fn a_candidate_without_its_planner_is_still_a_failed_start() {
        let mut f = Fixture::new().await;
        f.run(Some(Verdict::Go), true, &["DEGRADE_NEW"])
            .await
            .unwrap();
        assert_eq!(f.launches(), "new\nold\n");
        assert!(f.marked("candidate-unready") && !f.marked("window-passed"));
        assert!(f.marked("restored") && f.marked("old-window-passed"));
        assert!(f.none_left("new"), "the candidate was stopped");
    }

    #[tokio::test]
    async fn a_kept_build_that_never_reports_ready_fails_the_supervision() {
        let mut f = Fixture::new().await;
        assert!(f
            .run(Some(Verdict::Go), true, &["HANG_NEW", "HANG_OLD"])
            .await
            .is_err());
        assert_eq!(f.launches(), "new\nold\n");
        assert!(f.marked("candidate-unready") && f.marked("old-unready"));
        assert!(!f.marked("window-passed") && !f.marked("old-window-passed"));
        assert!(
            f.none_left("new") && f.none_left("old"),
            "no hung build is left running"
        );
    }

    #[tokio::test]
    async fn approved_and_stopped_installs_the_exact_candidate_and_observes_its_window() {
        let mut f = Fixture::new().await;
        // A key the supervising build inherited is not passed on.
        f.run(Some(Verdict::Go), true, &["BOT_HQ_RESTART_PROTOCOL"])
            .await
            .unwrap();
        assert_eq!(f.launches(), "new\n");
        assert_eq!(
            file_hash(&f.binary).unwrap(),
            f.attempt.handover.candidate_sha256
        );
        assert!(
            f.marked("planner-backed-up")
                && f.marked("candidate-ready")
                && f.marked("window-passed")
        );
        assert!(!Owner::is_held(&f.local).unwrap());
        // (f) The first protocol: no classic copy, no protocol key, and the
        // window's detail the pid alone.
        assert!(!f.marked("classic-backed-up") && !f.record.dir.join("classic-before.db").exists());
        assert_eq!(protocol(&f), "");
        assert!(detail(&f, "window-passed").parse::<u32>().is_ok());
        // Nor the data home's lock: the new build takes it itself.
        assert_eq!(
            fs::read_to_string(f.root.path().join("instance")).unwrap(),
            "new - 0\n"
        );
    }

    /// A migration that fails on the copy's clone fails the install after
    /// the copy, before anything is swapped.
    #[tokio::test]
    async fn a_failed_rehearsal_fails_the_install_before_the_swap() {
        let mut f = Fixture::adding(Some("CREATE TABLE broken(")).await;
        let live = f.local.join("bot-hq.db");
        let before = file_hash(&live).unwrap();
        f.run(Some(Verdict::Go), true, &[]).await.unwrap();
        assert_eq!(f.launches(), "old\n");
        assert!(
            f.marked("planner-backed-up")
                && f.marked("classic-backed-up")
                && f.marked("rehearsal-failed")
                && f.marked("install-failed")
                && f.marked("old-window-passed")
        );
        assert!(!f.marked("swapped") && !f.marked("rehearsed"));
        assert_eq!(file_hash(&live).unwrap(), before);
        assert_eq!(
            file_hash(&f.binary).unwrap(),
            f.attempt.handover.kept_sha256
        );
        let copied = detail(&f, "classic-backed-up");
        let sha = copied.split(' ').next().unwrap();
        assert_eq!(file_hash(&f.record.dir.join("classic-before.db")).unwrap(), sha);
        assert!(copied.contains(" bytes, source ") && copied.ends_with(" ms"), "{copied}");
        // The clone went with its scratch directory.
        let left: Vec<_> = fs::read_dir(&f.record.dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.starts_with(".tmp"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    const ADDED: &str = "CREATE TABLE rehearsed(value);";

    fn protocol(f: &Fixture) -> String {
        fs::read_to_string(f.root.path().join("protocol")).unwrap_or_default()
    }

    /// (a) The candidate migrates and is ready: the window passes, at the
    /// schemas the change declared, after the copy and the rehearsal.
    #[tokio::test]
    async fn a_schema_change_passes_its_window_at_the_declared_schemas() {
        let mut f = Fixture::adding(Some(ADDED)).await;
        let to = f.expected.0 + 1;
        // An inherited key is replaced, not passed on.
        f.run(Some(Verdict::Go), true, &["MIGRATE_NEW", "BOT_HQ_RESTART_PROTOCOL"])
            .await
            .unwrap();
        assert_eq!(f.launches(), "new\n");
        assert_eq!(protocol(&f), "new 2\n");
        // The candidate received the data home's lock as descriptor 3.
        assert_eq!(
            fs::read_to_string(f.root.path().join("instance")).unwrap(),
            "new inherited 1\n"
        );
        assert!(f.marked("classic-backed-up") && f.marked("rehearsed"));
        assert_eq!(
            detail(&f, "window-passed").split_once(' ').unwrap().1,
            format!("classic {to} planner 7")
        );
        assert_eq!(schemas(&f.local).await.unwrap(), (to, 7));
        assert!(!f.marked("schemas-unexpected") && !Owner::is_held(&f.local).unwrap());
    }

    /// A GUI of this build or later holding the data home refuses a schema
    /// change before its copies; the kept build relaunches without the hold.
    #[tokio::test]
    async fn a_schema_change_waits_for_no_gui_holding_the_data_home() {
        let mut f = Fixture::adding(Some(ADDED)).await;
        let gui = crate::restart::instance::open(&f.local).unwrap();
        assert!(crate::restart::instance::try_lock(&gui, libc::LOCK_SH).unwrap());
        f.run(Some(Verdict::Go), true, &[]).await.unwrap();
        assert!(detail(&f, "install-failed").contains("another bot-hq holds this data home"));
        assert!(!f.marked("planner-backed-up") && !f.marked("swapped"));
        assert_eq!(f.launches(), "old\n");
        assert_eq!(
            fs::read_to_string(f.root.path().join("instance")).unwrap(),
            "old - 0\n"
        );
    }

    /// (d) Ready, but the databases were never upgraded: the outcome says
    /// so, and the window is never recorded as passed.
    #[tokio::test]
    async fn a_ready_candidate_at_the_old_schemas_is_recorded_unexpected() {
        let mut f = Fixture::adding(Some(ADDED)).await;
        f.run(Some(Verdict::Go), true, &[]).await.unwrap();
        assert_eq!(f.launches(), "new\n");
        assert!(f.marked("schemas-unexpected") && !f.marked("window-passed"));
        let why = detail(&f, "schemas-unexpected");
        assert!(
            why.contains(&format!(
                "live schemas are classic {} planner 7, not classic {} planner 7",
                f.expected.0,
                f.expected.0 + 1
            )),
            "{why}"
        );
        assert_eq!(
            super::super::status::outcome(&f.record.milestones().unwrap())
                .unwrap()
                .step,
            "schemas-unexpected"
        );
    }

    /// (b) Upgraded, then gone before any receipt; (c) upgraded, admitting,
    /// then gone. Either way the databases are kept for a person, with the
    /// statement of how far the candidate got, the copies and the live files
    /// untouched, and nothing launched on them.
    #[tokio::test]
    async fn a_failed_schema_change_keeps_the_databases_and_says_how_far_it_got() {
        for (flag, said) in [
            ("FAIL_NEW", "the new build never reached the admission point (no receipt)"),
            ("ADMIT_NEW", "the new build reached the admission point by "),
            // Its receipt lands only as it is stopped: read after the exit.
            ("LATE_ADMIT_NEW", "the new build reached the admission point by "),
        ] {
            let mut f = Fixture::adding(Some(ADDED)).await;
            let upgraded = file_hash(&f.local.join("bot-hq.db.next")).unwrap();
            f.run(Some(Verdict::Go), true, &["MIGRATE_NEW", flag])
                .await
                .unwrap_err();
            assert_eq!(f.launches(), "new\n", "{flag}");
            assert!(
                (f.marked("candidate-gone") || f.marked("candidate-unready"))
                    && f.marked("install-failed"),
                "{flag}"
            );
            let kept = detail(&f, "db-kept-for-decision");
            assert!(
                kept.starts_with("database schemas differ from the kept build; ")
                    && kept.contains(said),
                "{flag}: {kept}"
            );
            assert!(flag == "FAIL_NEW" || kept.ends_with("; writers may have run"));
            assert_eq!(file_hash(&f.local.join("bot-hq.db")).unwrap(), upgraded);
            let copied = detail(&f, "classic-backed-up");
            assert_eq!(
                file_hash(&f.record.dir.join("classic-before.db")).unwrap(),
                copied.split(' ').next().unwrap()
            );
            drop(f); // one fixture at a time
        }
    }

    #[tokio::test]
    async fn failed_candidate_restores_the_kept_binary_and_observes_its_window() {
        let mut f = Fixture::new().await;
        f.run(Some(Verdict::Go), true, &["FAIL_NEW"]).await.unwrap();
        assert_eq!(f.launches(), "new\nold\n");
        assert_eq!(
            file_hash(&f.binary).unwrap(),
            f.attempt.handover.kept_sha256
        );
        assert!(
            f.marked("candidate-gone") && f.marked("restored") && f.marked("old-window-passed")
        );
    }

    #[tokio::test]
    async fn losing_the_incumbent_without_go_launches_only_the_unchanged_binary() {
        let mut f = Fixture::new().await;
        f.run(None, true, &[]).await.unwrap();
        assert_eq!(f.launches(), "old\n");
        assert!(f.marked("app-gone-without-go") && !f.marked("swapped"));
    }

    #[tokio::test]
    async fn abort_or_an_incumbent_still_alive_never_swaps_or_launches() {
        let mut f = Fixture::new().await;
        f.run(Some(Verdict::Abort), false, &[]).await.unwrap();
        assert_eq!(f.launches(), "");
        assert!(f.marked("handover-aborted") && !f.marked("swapped"));
        drop(f); // one fixture at a time
        let mut f = Fixture::new().await;
        assert!(f.run(Some(Verdict::Go), false, &[]).await.is_err());
        assert_eq!(f.launches(), "");
        assert_eq!(
            file_hash(&f.binary).unwrap(),
            f.attempt.handover.kept_sha256
        );
        assert!(f.marked("stop-failed") && !f.marked("swapped"));
    }

    /// The state a failed schema change leaves for a person, made directly:
    /// both copies kept and marked, the live classic database upgraded.
    async fn kept_for_decision(f: &Fixture) {
        let planner = backup_planner(
            &f.local,
            &f.record.dir.join("planner-before.db"),
            f.expected.1,
        )
        .await
        .unwrap();
        f.record.mark("planner-backed-up", &planner).unwrap();
        let copy = backup_classic(
            &f.local,
            &f.record.dir.join("classic-before.db"),
            f.expected.0,
        )
        .await
        .unwrap();
        f.record
            .mark("classic-backed-up", &format!("{} copy", copy.sha256))
            .unwrap();
        fs::rename(f.local.join("bot-hq.db.next"), f.local.join("bot-hq.db")).unwrap();
        f.record
            .mark("db-kept-for-decision", "database schemas differ from the kept build")
            .unwrap();
    }

    fn copy_hash(f: &Fixture, name: &str) -> String {
        file_hash(&f.record.dir.join(name)).unwrap()
    }

    fn displaced(f: &Fixture, name: &str, file: &str) -> PathBuf {
        f.record
            .dir
            .join(format!("displaced-{}", f.attempt.id))
            .join(name)
            .join(file)
    }

    async fn restore_killed_at(f: &Fixture, at: &'static str) {
        let error = super::super::restore::restore_with(
            &f.record,
            &f.attempt,
            &f.local,
            f.expected,
            &move |step| {
                if step == at {
                    return Err(super::super::restore::Killed.into());
                }
                Ok(())
            },
        )
        .await
        .unwrap_err();
        assert!(error.is::<super::super::restore::Killed>(), "{at}: {error:#}");
    }

    /// (e) Without the word, a recovery refuses and gives the exact command
    /// that chooses the restore; with it, both copies go back, the files they
    /// replace are kept, and the kept build starts holding the data home's
    /// lock it inherited from the restorer.
    #[tokio::test]
    async fn a_chosen_restore_puts_both_copies_back_and_the_kept_build_inherits_the_lock() {
        let mut f = Fixture::adding(Some(ADDED)).await;
        let upgraded = file_hash(&f.local.join("bot-hq.db.next")).unwrap();
        f.run(Some(Verdict::Go), true, &["MIGRATE_NEW", "FAIL_NEW"])
            .await
            .unwrap_err();
        assert!(f.marked("db-kept-for-decision"));
        let line = super::super::restore::command(&f.record, &f.attempt);
        assert_eq!(
            line,
            format!(
                "{} restart-recover {} {} restore-copies",
                super::super::restore::shell_quote(&f.record.dir.join("bot-hq")),
                f.attempt.id,
                f.attempt.sha256
            )
        );
        assert!(line.starts_with(&format!("{}/", f.local.display())) || line.starts_with('\''));
        assert_eq!(
            super::super::restore::shell_quote(Path::new("/a b/it's")),
            r"'/a b/it'\''s'"
        );
        let (cause, next) =
            database_choice(&f.record, &f.attempt, &f.local, f.expected, false, "help")
                .await
                .unwrap_err();
        assert!(cause.contains("incompatible with the kept build"), "{cause}");
        assert!(
            next.contains(&format!("Then run:\n  {line}\n")) && next.contains("must be closed"),
            "{next}"
        );
        database_choice(&f.record, &f.attempt, &f.local, f.expected, true, "help")
            .await
            .unwrap();
        let mut job = Supervisor {
            record: &f.record,
            attempt: &f.attempt,
            request: f.record.request().unwrap(),
            local: f.local.clone(),
            binary: f.binary.clone(),
            env: &[],
            timing: Timing {
                poll: Duration::from_millis(10),
                handover: Duration::from_secs(1),
                slow_stop: Duration::from_millis(20),
                stop: Duration::from_millis(60),
                legacy: Duration::from_millis(50),
                window: Duration::from_secs(5),
                late: Duration::from_millis(7500),
                monitor: Duration::from_secs(4),
                absent: Duration::from_millis(200),
            },
            expected: f.expected,
            owner: Some(Owner::take(&f.local).unwrap()),
            candidate_started: true,
            admission: Admission::Never,
            instance: None,
            manual: true,
            restore: true,
        };
        let mut child = job.recover(true).await.unwrap();
        assert!(f.marked("db-restored-by-choice") && f.marked("old-ready"));
        assert_eq!(f.launches(), "new\nold\n");
        assert_eq!(
            fs::read_to_string(f.root.path().join("instance")).unwrap(),
            "new inherited 1\nold inherited 1\n"
        );
        assert_eq!(schemas(&f.local).await.unwrap(), f.expected);
        assert_eq!(
            file_hash(&f.local.join("bot-hq.db")).unwrap(),
            copy_hash(&f, "classic-before.db")
        );
        assert_eq!(
            file_hash(&displaced(&f, "classic", "bot-hq.db")).unwrap(),
            upgraded
        );
        assert!(displaced(&f, "planner", "native.db").exists());
        assert!(!crate::restart::instance::marker_path(&f.local).exists());
        // Done: a second choice finds nothing to put back.
        child.kill().unwrap();
        child.wait().unwrap();
        let (cause, _) = database_choice(&f.record, &f.attempt, &f.local, f.expected, true, "help")
            .await
            .unwrap_err();
        assert!(cause.contains("nothing needs putting back"), "{cause}");
    }

    /// A restorer killed after its first move, or after its first
    /// publication, leaves the marker: every launch of this build refuses,
    /// a recovery without the word names it, and a replay finishes the job.
    #[tokio::test]
    async fn an_interrupted_restore_refuses_every_launch_and_a_replay_finishes_it() {
        for at in ["displaced classic", "published classic", "displaced planner"] {
            let f = Fixture::adding(Some(ADDED)).await;
            kept_for_decision(&f).await;
            let upgraded = file_hash(&f.local.join("bot-hq.db")).unwrap();
            restore_killed_at(&f, at).await;
            let refused = crate::restart::instance::refuse_during_restore(&f.local).unwrap_err();
            assert!(
                format!("{refused:#}").contains("a database restore is unfinished"),
                "{at}: {refused:#}"
            );
            let (cause, _) =
                database_choice(&f.record, &f.attempt, &f.local, f.expected, false, "help")
                    .await
                    .unwrap_err();
            assert!(
                cause.contains(&super::super::restore::command(&f.record, &f.attempt)),
                "{at}: {cause}"
            );
            let lock = super::super::restore::restore(&f.record, &f.attempt, &f.local, f.expected)
                .await
                .unwrap();
            assert!(!crate::restart::instance::try_lock(
                &crate::restart::instance::open(&f.local).unwrap(),
                libc::LOCK_SH
            )
            .unwrap());
            drop(lock);
            crate::restart::instance::refuse_during_restore(&f.local).unwrap();
            assert_eq!(
                file_hash(&f.local.join("bot-hq.db")).unwrap(),
                copy_hash(&f, "classic-before.db"),
                "{at}"
            );
            assert_eq!(
                file_hash(&f.local.join("native/native.db")).unwrap(),
                copy_hash(&f, "planner-before.db"),
                "{at}"
            );
            assert_eq!(
                file_hash(&displaced(&f, "classic", "bot-hq.db")).unwrap(),
                upgraded
            );
            assert!(f.marked("db-restored-by-choice") && !f.marked("restore-failed"));
            for suffix in ["-wal", "-shm", "-journal"] {
                assert!(!f.local.join(format!("bot-hq.db{suffix}")).exists(), "{at}");
                assert!(!f.local.join(format!("native/native.db{suffix}")).exists(), "{at}");
            }
            drop(f);
        }
    }

    /// A file replaced since the journal, where it was moved to or where it
    /// still waits, stops the replay: nothing more moves, the marker stays,
    /// and every file is kept.
    #[tokio::test]
    async fn a_replay_refuses_a_file_replaced_since_the_journal() {
        for swapped in ["destination", "source"] {
            let f = Fixture::adding(Some(ADDED)).await;
            kept_for_decision(&f).await;
            restore_killed_at(&f, "displaced classic").await;
            let path = if swapped == "destination" {
                displaced(&f, "classic", "bot-hq.db")
            } else {
                f.local.join("native/native.db")
            };
            let original = fs::read(&path).unwrap();
            fs::remove_file(&path).unwrap();
            fs::write(&path, &original).unwrap();
            let error = super::super::restore::restore(&f.record, &f.attempt, &f.local, f.expected)
                .await
                .unwrap_err();
            let said = format!("{error:#}");
            assert!(
                said.contains("does not name") || said.contains("was replaced since"),
                "{swapped}: {said}"
            );
            assert!(f.marked("restore-failed") && !f.marked("db-restored-by-choice"));
            assert!(crate::restart::instance::marker_path(&f.local).exists());
            assert_eq!(fs::read(&path).unwrap(), original);
            let staged = f
                .local
                .join(format!("bot-hq.db.restore-{}", f.attempt.id));
            assert!(staged.exists() && !f.local.join("bot-hq.db").exists());
            drop(f);
        }
    }

    /// A copy that differs from its recorded hash is never staged: nothing
    /// moves and no marker is written. A GUI holding the data home stops the
    /// restore before it looks at anything.
    #[tokio::test]
    async fn a_tampered_copy_or_a_running_gui_stops_the_restore_before_anything_moves() {
        let f = Fixture::adding(Some(ADDED)).await;
        kept_for_decision(&f).await;
        let live = file_hash(&f.local.join("bot-hq.db")).unwrap();
        let gui = crate::restart::instance::open(&f.local).unwrap();
        assert!(crate::restart::instance::try_lock(&gui, libc::LOCK_SH).unwrap());
        let error = super::super::restore::restore(&f.record, &f.attempt, &f.local, f.expected)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("close it first"), "{error:#}");
        drop(gui);
        let copy = f.record.dir.join("classic-before.db");
        let mut bytes = fs::read(&copy).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        fs::write(&copy, bytes).unwrap();
        let error = super::super::restore::restore(&f.record, &f.attempt, &f.local, f.expected)
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("differs from the hash its restart recorded"),
            "{error:#}"
        );
        assert_eq!(file_hash(&f.local.join("bot-hq.db")).unwrap(), live);
        assert!(!crate::restart::instance::marker_path(&f.local).exists());
        assert!(!f.attempt.dir.join("restore.json").exists());
        assert!(f.marked("restore-failed"));
    }

    /// A record without both copies offers no restore, and refuses one.
    #[tokio::test]
    async fn a_record_without_copies_offers_no_restore() {
        let f = Fixture::adding(Some(ADDED)).await;
        fs::rename(f.local.join("bot-hq.db.next"), f.local.join("bot-hq.db")).unwrap();
        let (_, next) = database_choice(&f.record, &f.attempt, &f.local, f.expected, false, "help")
            .await
            .unwrap_err();
        assert!(!next.contains("restore-copies"), "{next}");
        let (cause, _) = database_choice(&f.record, &f.attempt, &f.local, f.expected, true, "help")
            .await
            .unwrap_err();
        assert!(cause.contains("kept no copies"), "{cause}");
    }

    /// A sidecar made beside a database already put back (by a build older
    /// than the marker) stops the replay before the other database moves.
    #[tokio::test]
    async fn a_replay_refuses_a_sidecar_made_beside_a_published_database() {
        let f = Fixture::adding(Some(ADDED)).await;
        kept_for_decision(&f).await;
        let planner = file_hash(&f.local.join("native/native.db")).unwrap();
        restore_killed_at(&f, "published classic").await;
        fs::write(f.local.join("bot-hq.db-wal"), b"not journaled").unwrap();
        let error = super::super::restore::restore(&f.record, &f.attempt, &f.local, f.expected)
            .await
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("bot-hq.db-wal appeared after the restore was journaled"),
            "{error:#}"
        );
        assert_eq!(file_hash(&f.local.join("native/native.db")).unwrap(), planner);
        assert!(crate::restart::instance::marker_path(&f.local).exists());
        assert!(f.marked("restore-failed") && !f.marked("db-restored-by-choice"));
    }

    /// The copies belong to the attempt that made them: another attempt of
    /// the same record has none to put back.
    #[tokio::test]
    async fn the_copies_belong_to_the_attempt_that_made_them() {
        let f = Fixture::adding(Some(ADDED)).await;
        kept_for_decision(&f).await;
        assert!(super::super::restore::has_copies(&f.record, &f.attempt));
        let other = Attempt::seal(
            f.owner.as_ref().unwrap(),
            &f.record,
            Process::current().unwrap(),
            vec![],
            f.attempt.handover.kept_sha256.clone(),
            f.attempt.handover.candidate_sha256.clone(),
        )
        .unwrap();
        assert!(!super::super::restore::has_copies(&f.record, &other));
        let error = super::super::restore::restore(&f.record, &other, &f.local, f.expected)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("kept no copies"), "{error:#}");
        // The first attempt's copies still count after the second began.
        assert!(super::super::restore::has_copies(&f.record, &f.attempt));
    }

    /// A staged copy changed in place (its size and time kept, so its
    /// identity still matches) is found by its hash before anything moves.
    #[tokio::test]
    async fn a_replay_checks_the_staged_bytes_before_any_move() {
        let f = Fixture::adding(Some(ADDED)).await;
        kept_for_decision(&f).await;
        let live = file_hash(&f.local.join("native/native.db")).unwrap();
        restore_killed_at(&f, "displaced classic").await;
        let staged = f
            .local
            .join(format!("native/native.db.restore-{}", f.attempt.id));
        let modified = staged.metadata().unwrap().modified().unwrap();
        let mut bytes = fs::read(&staged).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        let file = OpenOptions::new().write(true).open(&staged).unwrap();
        std::os::unix::fs::FileExt::write_all_at(&file, &bytes, 0).unwrap();
        file.set_modified(modified).unwrap();
        drop(file);
        let error = super::super::restore::restore(&f.record, &f.attempt, &f.local, f.expected)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("differs from its copy"), "{error:#}");
        assert_eq!(file_hash(&f.local.join("native/native.db")).unwrap(), live);
        assert!(!f.local.join("bot-hq.db").exists());
        assert!(f.marked("restore-failed"));
    }

    /// `restart_status` offers the exact command while the databases are
    /// kept for a decision, and says what a chosen restore did.
    #[tokio::test]
    async fn restart_status_gives_the_restore_command_and_then_its_result() {
        let f = Fixture::adding(Some(ADDED)).await;
        kept_for_decision(&f).await;
        let local = f.local.clone();
        let id = f.record.id.clone();
        let read = move || {
            let (local, id) = (local.clone(), id.clone());
            std::thread::spawn(move || {
                super::super::status::report(&local, Some(&id), None).unwrap()
            })
            .join()
            .unwrap()
        };
        let report = read();
        assert_eq!(report["restore"]["state"], "offered");
        assert_eq!(
            report["restore"]["command"],
            super::super::restore::command(&f.record, &f.attempt)
        );
        drop(
            super::super::restore::restore(&f.record, &f.attempt, &f.local, f.expected)
                .await
                .unwrap(),
        );
        let report = read();
        assert_eq!(report["restore"]["state"], "restored");
        assert!(report["restore"].get("command").is_none());
        // A newer failure (the marker back, say) offers the command again.
        f.record.mark("restore-failed", "a later run").unwrap();
        f.record.mark("old-window-passed", "").unwrap();
        let report = read();
        assert_eq!(report["restore"]["state"], "offered");
        assert_eq!(
            report["restore"]["command"],
            super::super::restore::command(&f.record, &f.attempt)
        );
    }
}
