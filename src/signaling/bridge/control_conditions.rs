//! Condition watches (Stage B item 3, B3.1): a watch on a condition the host
//! checks itself, so a controller waiting on a CI run, a ref, a path, a
//! process or a time is woken when it holds instead of guessing a countdown.
//!
//! **What a condition is.** `app_control watch {request_id, condition,
//! deadline, every_secs?, wake?}` with one of `ci_run {repo_path, run_id,
//! job?, until?, after_attempt?}` (what of a run meets it is `control_ci`),
//! `git_ref {repo_path, ref, from?}`, `path {path, until}`, `process {pid}`,
//! `time {at}`. The host reads it with commands it builds itself from typed
//! fields (`gh run view <u64> --repo <owner/name resolved from origin>`,
//! `git rev-parse --verify --quiet <ref>^{commit}` on a ref that cannot be an
//! option, a stat, the kernel's start time of a pid): nothing the controller
//! passes runs as a command. A registration reads what it needs once (the
//! repository, the ref's commit, the path's stat, the pid's start) and a
//! read that fails refuses it, so nothing is created.
//!
//! **How it ends.** The scheduler tick (`spawn_scheduled_gate_runner`) starts
//! a pass when none runs; a pass checks every due watch in turn, `time` first
//! (no subprocess). Each check reads the clock afresh. A `time` watch is met
//! once `at` has come — whenever that is observed, `at` being at or before the
//! deadline. Any other kind past its deadline ends `expired` without a probe:
//! a late probe cannot tell when its condition became true. A probe that
//! errs is retried at `every_secs`; three in a row end the watch `failed`,
//! and a probe that answers resets the count. A `ci_run` watch on a job the
//! run ended without is `failed` too. The end is ONE control event
//! (`condition_met` / `condition_expired` / `condition_failed`) under
//! `condition:<request_id>`, written in one transaction with the watch's
//! `ended` mark, then handed to the wake engine, which wakes the controller
//! exactly as an event watch does (`control_watches`). Its `ref_id` is
//! `<watch id>:<owner participant id>`; only that watch matches it, and only
//! its owner reads it through `events` and `audit`.
//!
//! **A dormant controller.** A condition can end while its controller's
//! session has no ring (after a restart, or a session that went dormant).
//! The boot respawn counts pending `condition_*` events as attention; after
//! boot each pass starts the session of a waking watch whose ending is not
//! delivered and that has no ring — rechecking its grant and Pause at that
//! moment, at most once a minute per watch and for 30 minutes after the
//! ending (then the next boot's scan).

use super::control_ci::{self, Ask, CiRun, CiUntil, JobNames, Look};
use super::*;
use crate::storage::{condition_event_ref, condition_event_session, ControlActor, ControlWatch, NewConditionWatch, NewControlEvent};
use anyhow::Context;
use futures::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;

/// The least check interval, in seconds; `ci_run` has its own.
pub const MIN_EVERY_SECS: u64 = 30;
/// The least check interval of a `ci_run` watch (one `gh` call each).
pub const MIN_CI_EVERY_SECS: u64 = 60;
/// The greatest check interval.
pub const MAX_EVERY_SECS: u64 = 3600;
/// The interval when none is asked.
pub const DEFAULT_EVERY_SECS: u64 = 60;
/// How far ahead a deadline may be.
pub const MAX_DEADLINE_HOURS: i64 = 48;
/// Consecutive probe errors that end a watch `failed` — of the kind that does
/// not pass by itself. One that can ([`can_heal`]) never ends a watch before its
/// deadline (feedback #269: an outage of a few minutes ended two CI watches).
pub const PROBE_ERRORS_TO_FAIL: i64 = 3;
/// How much of an ending's detail is journaled.
const DETAIL_BYTES: usize = 1000;
/// A dormant controller's start is tried at most this often per session…
const START_RETRY: Duration = Duration::from_secs(60);
/// …and for at most this long after the ending.
const START_GIVE_UP_MINUTES: i64 = 30;
const GH_TIMEOUT: Duration = Duration::from_secs(30);
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
/// When to look again after the first, the second and every later error in a
/// row that can heal; never sooner than the watch's own interval.
const BLIND_PACE_SECS: [i64; 3] = [60, 120, 300];
/// GitHub's reasons for an ending are read side by side within this.
const REASON_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathUntil {
    Exists,
    Gone,
    Changed,
}

/// A condition as asked, with its paths made canonical. Stored as JSON on
/// the watch; a retry is compared against it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Condition {
    /// Without the optional fields, met when the whole run is completed; one
    /// that was not given stays out of the JSON.
    CiRun {
        repo_path: String,
        run_id: u64,
        /// A part of a job's name, any case: that job alone decides.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        job: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<CiUntil>,
        /// Met only by an attempt after this one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_attempt: Option<u64>,
    },
    GitRef {
        repo_path: String,
        #[serde(rename = "ref")]
        reference: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<String>,
    },
    Path {
        path: String,
        until: PathUntil,
    },
    Process {
        pid: u32,
    },
    Time {
        at: String,
    },
    /// Met when the volume that holds `path` has less free than this.
    Disk {
        path: String,
        below_gib: u64,
    },
}

const GIB: u64 = 1024 * 1024 * 1024;

/// Free space as a watch says it.
fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / GIB as f64)
}

impl Condition {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::CiRun { .. } => "ci_run",
            Self::GitRef { .. } => "git_ref",
            Self::Path { .. } => "path",
            Self::Process { .. } => "process",
            Self::Time { .. } => "time",
            Self::Disk { .. } => "disk",
        }
    }
}

/// A path's state as a probe sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stat {
    pub exists: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime_ns: Option<u64>,
}

/// What the host read at registration, and the commands it runs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Baseline {
    /// A `ci_run`'s `owner/name`, from the repository's `origin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stat: Option<Stat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// A job watch: the run's jobs that match, or the ones there are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jobs: Option<JobNames>,
    /// A `ci_run`'s newest look that ended nothing: what an expiry says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<LastLook>,
    /// Set from the first probe error to the next answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blind: Option<Blind>,
    /// Met by the first reading already, with this: stored with the watch, so
    /// whoever ends it says so and looks at nothing again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub met: Option<String>,
    /// The exact reads, as the audit records them.
    #[serde(default)]
    pub commands: Vec<String>,
}

/// A watch whose probes fail: since when, with what, and how many errors in a
/// row could heal (0 after one that cannot).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Blind {
    pub since: String,
    pub error: String,
    #[serde(default)]
    pub healing: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LastLook {
    pub at: String,
    pub saw: String,
}

/// What reads a condition's world. The host's own is [`HostProbe`]; a test
/// puts a fake on the bridge.
pub trait ConditionProbe: Send + Sync {
    /// `owner/name` of the repository's GitHub `origin`, with `gh` present.
    fn github_repo<'a>(&'a self, repo_dir: &'a Path) -> BoxFuture<'a, Result<String>>;
    fn ci_run<'a>(&'a self, repo_dir: &'a Path, repo: &'a str, run_id: u64) -> BoxFuture<'a, Result<CiRun>>;
    /// GitHub's own words on why a job ended, if it left any.
    fn ci_reason<'a>(&'a self, repo_dir: &'a Path, repo: &'a str, job_id: u64) -> BoxFuture<'a, Result<Option<String>>>;
    fn rev_parse<'a>(&'a self, repo_dir: &'a Path, reference: &'a str) -> BoxFuture<'a, Result<String>>;
    fn stat<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<Stat>>;
    /// The process's start time, `None` when the pid runs nothing.
    fn process_start(&self, pid: u32) -> BoxFuture<'_, Result<Option<String>>>;
    /// Free bytes on the volume that holds `path`.
    fn free_disk<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<u64>> {
        Box::pin(async move {
            let at = path.to_path_buf();
            tokio::task::spawn_blocking(move || crate::paths::free_bytes(&at))
                .await
                .context("the disk read did not finish")?
                .with_context(|| format!("the free space at {} could not be read", path.display()))
        })
    }
}

/// The host's reads.
pub struct HostProbe;

/// The GET that says why a job ended: a job's id is its check run's.
fn annotations_path(repo: &str, job_id: &str) -> String {
    format!("repos/{repo}/check-runs/{job_id}/annotations")
}

/// GitHub could not be asked: the network, its servers or its rate limit. The
/// same read may succeed later.
#[derive(Debug)]
struct Unreachable(String);

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unreachable {}

/// `gh` ended with an error: its first line, as the kind it is.
fn gh_failure(what: &str, stderr: &str) -> anyhow::Error {
    let line = first_line(stderr);
    let said = format!("{what} failed: {line}");
    if says_unreachable(&line) {
        Unreachable(said).into()
    } else {
        anyhow::anyhow!(said)
    }
}

/// Whether a line of `gh` says that GitHub was out of reach. A line it does not
/// know is no: such a watch ends after three, aloud, instead of staying silent
/// until its deadline.
fn says_unreachable(line: &str) -> bool {
    const SAYS: [&str; 21] = [
        "error connecting to",
        "no such host",
        "server misbehaving",
        "temporary failure in name resolution",
        "connection refused",
        "connection reset",
        "connection timed out",
        "operation timed out",
        "no connection could be made",
        "a connection attempt failed",
        "network is unreachable",
        "network is down",
        "no route to host",
        "i/o timeout",
        "tls handshake timeout",
        "timeout awaiting response",
        "context deadline exceeded",
        "client.timeout exceeded",
        "unexpected eof",
        "rate limit",
        "http 429",
    ];
    let line = line.to_lowercase();
    let server_error = line.split("http 5").skip(1).any(|rest| {
        let mut after = rest.chars();
        let digits = after.by_ref().take(2).filter(char::is_ascii_digit).count() == 2;
        digits && !after.next().is_some_and(|c| c.is_ascii_digit())
    });
    server_error || line.ends_with(": eof") || SAYS.iter().any(|s| line.contains(s))
}

/// Whether the read that ended with `e` may succeed later by itself.
fn can_heal(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Unreachable>().is_some() || e.downcast_ref::<crate::meeting::external::TimedOut>().is_some()
}

fn first_line(text: &str) -> String {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string()
}

impl ConditionProbe for HostProbe {
    fn github_repo<'a>(&'a self, repo_dir: &'a Path) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let github = crate::meeting::github::resolve(repo_dir)
                .await
                .context("the repository's origin is not a GitHub repository, or gh is not installed")?;
            Ok(format!("{}/{}", github.owner, github.name))
        })
    }

    fn ci_run<'a>(&'a self, repo_dir: &'a Path, repo: &'a str, run_id: u64) -> BoxFuture<'a, Result<CiRun>> {
        Box::pin(async move {
            let gh = crate::meeting::github::find_gh().context("gh is not installed")?;
            let view = |fields: &str| {
                let mut cmd = crate::process::tokio_command(&gh);
                cmd.current_dir(repo_dir).args(["run", "view", &run_id.to_string(), "--repo", repo, "--json", fields]);
                crate::meeting::external::run_bounded(cmd, 1024 * 1024, GH_TIMEOUT)
            };
            let mut out = view(control_ci::FIELDS).await.context("gh run view")?;
            if out.code != Some(0) && control_ci::knows_no_attempt(&out.stderr) {
                out = view(control_ci::OLD_FIELDS).await.context("gh run view")?;
            }
            if out.code != Some(0) {
                return Err(gh_failure("gh run view", &out.stderr));
            }
            CiRun::parse(&serde_json::from_slice(&out.stdout).context("gh run view answered no JSON")?)
        })
    }

    fn ci_reason<'a>(&'a self, repo_dir: &'a Path, repo: &'a str, job_id: u64) -> BoxFuture<'a, Result<Option<String>>> {
        Box::pin(async move {
            let gh = crate::meeting::github::find_gh().context("gh is not installed")?;
            let mut cmd = crate::process::tokio_command(&gh);
            cmd.current_dir(repo_dir).args(["api", &annotations_path(repo, &job_id.to_string())]);
            let out = crate::meeting::external::run_bounded(cmd, 64 * 1024, REASON_TIMEOUT).await.context("gh api")?;
            anyhow::ensure!(out.code == Some(0), "gh api failed: {}", first_line(&out.stderr));
            Ok(control_ci::reason(&serde_json::from_slice(&out.stdout).context("gh api answered no JSON")?))
        })
    }

    fn rev_parse<'a>(&'a self, repo_dir: &'a Path, reference: &'a str) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            let mut cmd = crate::meeting::history::git(repo_dir);
            cmd.args(["rev-parse", "--verify", "--quiet", &format!("{reference}^{{commit}}")]);
            let out = crate::meeting::external::run_bounded(cmd, 4096, GIT_TIMEOUT).await.context("git rev-parse")?;
            anyhow::ensure!(out.code == Some(0), "{reference} does not resolve to a commit in {}", repo_dir.display());
            let rev = String::from_utf8_lossy(&out.stdout).trim().to_string();
            anyhow::ensure!(!rev.is_empty(), "git rev-parse answered nothing for {reference}");
            Ok(rev)
        })
    }

    fn stat<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<Stat>> {
        Box::pin(async move {
            match tokio::fs::metadata(path).await {
                Ok(meta) => Ok(Stat {
                    exists: true,
                    size: Some(meta.len()),
                    mtime_ns: meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_nanos().min(u64::MAX as u128) as u64),
                }),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Stat { exists: false, size: None, mtime_ns: None }),
                Err(e) => Err(anyhow::Error::new(e).context(format!("{} could not be read", path.display()))),
            }
        })
    }

    fn process_start(&self, pid: u32) -> BoxFuture<'_, Result<Option<String>>> {
        Box::pin(async move {
            #[cfg(unix)]
            {
                tokio::task::spawn_blocking(move || crate::restart::procs::observe(pid))
                    .await
                    .context("the process read did not finish")?
                    .map(|seen| seen.map(|(process, _)| process.start))
            }
            #[cfg(not(unix))]
            {
                let _ = pid;
                anyhow::bail!("process conditions are unavailable on this platform")
            }
        })
    }
}

/// An RFC 3339 instant, in UTC with milliseconds.
fn stamp(at: chrono::DateTime<chrono::Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn parse_instant(field: &str, text: &str) -> Result<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(text)
        .map(|t| t.with_timezone(&chrono::Utc))
        .with_context(|| format!("{field} must be an RFC 3339 instant such as 2026-12-06T01:30:00Z"))
}

/// A ref the host may pass to `git rev-parse`: never an option, no space or
/// control character.
fn valid_reference(reference: &str) -> bool {
    !reference.is_empty()
        && reference.len() <= 200
        && !reference.starts_with('-')
        && !reference.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// What a disk watch is met with, when less than its figure is free.
fn too_little_free(path: &str, below_gib: u64, free: u64) -> Option<String> {
    (free < below_gib.saturating_mul(GIB)).then(|| format!("{} free on the volume of {path}, below {below_gib} GiB", gib(free)))
}

fn cut(text: &str) -> String {
    cut_to(text, DETAIL_BYTES)
}

fn cut_to(text: &str, bytes: usize) -> String {
    let redacted = crate::policy::secret_scan::redact(text);
    let end = crate::text::floor_char_boundary(&redacted, bytes.min(redacted.len()));
    redacted[..end].to_string()
}

/// What one check found.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Met(String),
    /// With what was seen, for a kind whose expiry says it.
    NotMet(Option<String>),
    /// It can no longer be met.
    Failed(String),
    Expired,
    /// Nothing could be read. `heals`: the same read may succeed later.
    ProbeError { line: String, heals: bool },
}

/// What a probe that answered in time saw.
enum Seen {
    Met(String),
    Nothing,
    /// Not met, with what was seen: an expiry says it.
    Not(String),
    Run(CiRun),
}

/// A condition's absolute path, as the host reads it.
async fn canonical_repo(field: &str, repo_path: &str) -> Result<PathBuf> {
    let path = Path::new(repo_path);
    anyhow::ensure!(path.is_absolute(), "{field} must be an absolute path");
    tokio::fs::canonicalize(path).await.with_context(|| format!("{field} {repo_path} cannot be read"))
}

impl SignalingBridge {
    /// The condition clock: now, shifted by a test.
    pub(crate) fn condition_now(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now() + chrono::Duration::seconds(self.condition_clock_offset_secs.load(Ordering::Relaxed))
    }

    pub(crate) fn condition_probe(&self) -> Arc<dyn ConditionProbe> {
        Arc::clone(self.condition_probe.get_or_init(|| Arc::new(HostProbe)))
    }

    /// `app_control watch` with a `condition`: validate, read what the
    /// condition needs once, recheck the caller's claim (`recheck`) right
    /// before the write, and save it — or answer a retry. `audit` is the
    /// call's audit row: its detail records the exact reads beside the
    /// request id.
    pub(crate) async fn control_condition_watch_upsert(
        &self,
        storage: &Storage,
        actor: &ControlActor,
        request_id: &str,
        condition: Condition,
        deadline: Option<String>,
        every_secs: Option<u64>,
        wake: bool,
        claim: Option<&crate::signaling::ControlClaim>,
        audit: Option<i64>,
    ) -> Result<ControlWatch> {
        // The audit row is a condition watch's before anything is read: a
        // refusal's words (a path, a ref, a probe's error) are its owner's
        // alone, like the reads a success records (`audit_rows_shown`).
        if let Some(audit) = audit {
            let marked = json!({"request_id": request_id, "condition": {"kind": condition.kind()}});
            sqlx::query("UPDATE application_control_audit SET detail = ? WHERE id = ? AND outcome = 'started'")
                .bind(marked.to_string())
                .bind(audit)
                .execute(storage.pool())
                .await
                .context("the registration could not be audited; nothing was read or saved")?;
        }
        anyhow::ensure!(!request_id.trim().is_empty() && request_id.len() <= 120, "request_id must be 1–120 characters");
        let now = self.condition_now();
        let deadline = parse_instant("deadline", deadline.as_deref().context("a condition watch needs a deadline (RFC 3339 UTC, at most 48 hours ahead)")?)?;
        anyhow::ensure!(deadline > now, "the deadline {} has passed", stamp(deadline));
        anyhow::ensure!(deadline <= now + chrono::Duration::hours(MAX_DEADLINE_HOURS), "the deadline is more than {MAX_DEADLINE_HOURS} hours ahead");
        let least = if matches!(condition, Condition::CiRun { .. }) { MIN_CI_EVERY_SECS } else { MIN_EVERY_SECS };
        let every = every_secs.unwrap_or(DEFAULT_EVERY_SECS.max(least));
        anyhow::ensure!((least..=MAX_EVERY_SECS).contains(&every), "every_secs must be {least}–{MAX_EVERY_SECS} for a {} condition", condition.kind());
        let probe = self.condition_probe();
        let mut base = Baseline::default();
        let (condition, next) = match condition {
            Condition::CiRun { repo_path, run_id, job, until, after_attempt } => {
                anyhow::ensure!(run_id > 0, "run_id must be a positive whole number");
                anyhow::ensure!(after_attempt != Some(0), "after_attempt must be a positive whole number");
                anyhow::ensure!(job.is_some() || !matches!(until, Some(CiUntil::Started)), "only until: started needs a job");
                // A whole-run retry compares equal with or without explicit ended.
                let until = until.filter(|_| job.is_some());
                if let Some(job) = &job {
                    anyhow::ensure!(
                        !job.trim().is_empty() && job.chars().count() <= control_ci::MAX_JOB_CHARS && !job.chars().any(char::is_control),
                        "job must be a part of a job's name, 1–{} characters",
                        control_ci::MAX_JOB_CHARS
                    );
                }
                let repo_dir = canonical_repo("repo_path", &repo_path).await?;
                let repo = probe.github_repo(&repo_dir).await?;
                if job.is_some() || after_attempt.is_some() {
                    let run = probe.ci_run(&repo_dir, &repo, run_id).await?;
                    anyhow::ensure!(
                        after_attempt.is_none() || run.attempt.is_some(),
                        "after_attempt needs gh 2.50 or later: the gh on this machine does not say which attempt a run is"
                    );
                    if let Some(job) = &job {
                        let names = run.names(job);
                        anyhow::ensure!(
                            !names.matching.is_empty() || !run.over() || run.too_early(after_attempt),
                            "CI run {run_id} is over and no job of it matches \"{job}\"; its jobs: {}",
                            if names.listed.is_empty() { "none".into() } else { names.listed.join(", ") }
                        );
                        base.jobs = Some(names);
                    }
                }
                base.commands.push(format!("gh run view {run_id} --repo {repo} --json {} (in {})", control_ci::FIELDS, repo_dir.display()));
                base.commands.push(format!("gh api {} (once it is met, for at most {} jobs that ran no step)", annotations_path(&repo, "<job>"), control_ci::REASONS));
                base.repo = Some(repo);
                (Condition::CiRun { repo_path: repo_dir.display().to_string(), run_id, job, until, after_attempt }, now)
            }
            Condition::GitRef { repo_path, reference, from } => {
                anyhow::ensure!(valid_reference(&reference), "ref must be 1–200 characters, not start with '-', and hold no space or control character");
                if let Some(from) = &from {
                    anyhow::ensure!(!from.trim().is_empty() && from.len() <= 200, "from must be 1–200 characters");
                }
                let repo_dir = canonical_repo("repo_path", &repo_path).await?;
                let rev = probe.rev_parse(&repo_dir, &reference).await?;
                base.commands.push(format!("git -C {} rev-parse --verify --quiet {reference}^{{commit}}", repo_dir.display()));
                base.rev = Some(rev);
                (Condition::GitRef { repo_path: repo_dir.display().to_string(), reference, from }, now)
            }
            Condition::Path { path, until } => {
                anyhow::ensure!(Path::new(&path).is_absolute(), "path must be an absolute path");
                base.stat = Some(probe.stat(Path::new(&path)).await?);
                base.commands.push(format!("stat {path}"));
                (Condition::Path { path, until }, now)
            }
            Condition::Process { pid } => {
                anyhow::ensure!(cfg!(unix), "process conditions are unavailable on this platform");
                anyhow::ensure!(pid > 0 && pid <= i32::MAX as u32, "pid must be a positive process id");
                let start = probe.process_start(pid).await?.with_context(|| format!("process {pid} is not running"))?;
                base.commands.push(format!("the start time of process {pid} (proc_pidinfo)"));
                base.start = Some(start);
                (Condition::Process { pid }, (now + chrono::Duration::seconds(every as i64)).min(deadline))
            }
            Condition::Time { at } => {
                let at = parse_instant("at", &at)?;
                anyhow::ensure!(at > now, "at {} has passed", stamp(at));
                anyhow::ensure!(at <= deadline, "at must be at or before the deadline");
                (Condition::Time { at: stamp(at) }, at)
            }
            Condition::Disk { path, below_gib } => {
                anyhow::ensure!(Path::new(&path).is_absolute(), "path must be an absolute path");
                anyhow::ensure!((1..=1_000_000).contains(&below_gib), "below_gib must be a whole number of GiB, 1–1000000");
                let free = probe.free_disk(Path::new(&path)).await?;
                base.last = Some(LastLook { at: stamp(now), saw: format!("{} free", gib(free)) });
                base.commands.push(format!("the free space of the volume of {path} (statvfs)"));
                base.met = too_little_free(&path, below_gib, free);
                (Condition::Disk { path, below_gib }, now)
            }
        };
        let condition_json = serde_json::to_value(&condition)?;
        let base_json = serde_json::to_value(&base)?;
        // The claim may have changed while the reads above ran: a Pause, a
        // replaced runtime or a revoked grant wins over this write. The grant
        // is reread on the write's own connection, under the writer lock.
        let mut tx = storage.pool().begin_with("BEGIN IMMEDIATE").await?;
        if let Some(claim) = claim {
            claim.reverify_on(&mut tx).await?;
            claim.check(self)?;
        }
        let initial_cursor = Storage::max_control_event_id_on(&mut tx).await?;
        let watch = Storage::upsert_condition_watch_on(
                &mut tx,
                &NewConditionWatch {
                session_id: &actor.session_id,
                participant_id: actor.participant_id,
                slug: &actor.slug,
                request_id,
                condition: &condition_json,
                base: &base_json,
                every_secs: every as i64,
                deadline: &stamp(deadline),
                next_check_at: &stamp(next),
                wake,
                initial_cursor,
            },
        )
        .await?;
        tx.commit().await?;
        if let Some(audit) = audit {
            let detail = json!({"request_id": request_id, "condition": condition_json, "deadline": watch.deadline, "every_secs": every, "commands": base.commands});
            let _ = sqlx::query("UPDATE application_control_audit SET detail = ? WHERE id = ? AND outcome = 'started'")
                .bind(detail.to_string())
                .bind(audit)
                .execute(storage.pool())
                .await;
        }
        // By what the watch was stored with: a repeat keeps the first reading,
        // and the pass goes by it too. A pass that is running may have ended
        // it first, with the same words.
        let stored: Baseline = serde_json::from_value(watch.condition_base.clone().unwrap_or_default()).context("the stored baseline cannot be read")?;
        if let Some(detail) = &stored.met {
            self.end_condition(storage, &watch, actor, &stored, "met", detail).await;
            return storage.control_watch_by_id(watch.id).await?.context("the watch vanished");
        }
        Ok(watch)
    }

    /// The scheduler tick's half: start a condition pass unless one runs.
    pub fn spawn_condition_pass(self: &Arc<Self>) {
        self.spawn_one_pass(|b| &b.conditions_running, |b| Box::pin(async move { b.run_condition_pass().await }));
    }

    /// One pass: every due condition watch checked in turn, then the
    /// dormant controllers of undelivered endings started.
    pub(crate) async fn run_condition_pass(&self) {
        let Some(storage) = self.storage_handle().await else { return };
        match storage.due_condition_watches(&stamp(self.condition_now())).await {
            Ok(due) => {
                let is_time = |w: &ControlWatch| w.condition.as_ref().and_then(|c| c.get("kind")).and_then(|k| k.as_str()) == Some("time");
                for watch in due {
                    let probed = !is_time(&watch);
                    self.check_condition(&storage, watch).await;
                    // A probe may have waited on `gh`: a time watch that came
                    // due meanwhile is checked now, not a pass later.
                    if probed {
                        if let Ok(now_due) = storage.due_condition_watches(&stamp(self.condition_now())).await {
                            for time in now_due.into_iter().filter(|w| is_time(w)) {
                                self.check_condition(&storage, time).await;
                            }
                        }
                    }
                }
            }
            Err(e) => tracing::warn!(?e, "could not list the due condition watches"),
        }
        self.start_dormant_condition_controllers(&storage).await;
    }

    async fn check_condition(&self, storage: &Storage, watch: ControlWatch) {
        let actor = match storage.controller_actor(&watch.session_id, &watch.slug).await {
            Ok(actor) => actor,
            Err(e) => {
                let text = e.to_string();
                if super::control_watches::confirmed_loss(&text) {
                    super::control_watches::WatchEngine::new().drop_watch(storage, &watch, &text).await;
                }
                return;
            }
        };
        let parsed = watch
            .condition
            .clone()
            .context("no condition")
            .and_then(|c| serde_json::from_value::<Condition>(c).context("the stored condition cannot be read"))
            .and_then(|c| {
                let base = serde_json::from_value::<Baseline>(watch.condition_base.clone().unwrap_or_default()).context("the stored baseline cannot be read")?;
                let deadline = parse_instant("deadline", watch.deadline.as_deref().unwrap_or(""))?;
                Ok((c, base, deadline))
            });
        let (condition, base, deadline) = match parsed {
            Ok(parsed) => parsed,
            Err(e) => {
                self.end_condition(storage, &watch, &actor, &Baseline::default(), "failed", &format!("{e:#}")).await;
                return;
            }
        };
        // A fresh clock for each row: the rows before it may have waited on `gh`.
        let now = self.condition_now();
        let verdict = self.evaluate(&condition, &base, deadline, now).await;
        let every = chrono::Duration::seconds(watch.every_secs.unwrap_or(DEFAULT_EVERY_SECS as i64).max(1));
        let next = match &condition {
            Condition::Time { at } => parse_instant("at", at).unwrap_or(now + every),
            _ => (now + every).min(deadline),
        };
        match verdict {
            Verdict::Met(detail) => self.end_condition(storage, &watch, &actor, &base, "met", &detail).await,
            Verdict::Failed(detail) => self.end_condition(storage, &watch, &actor, &base, "failed", &detail).await,
            Verdict::Expired => {
                let mut detail = match &base.last {
                    Some(last) => format!("the deadline {} passed without the condition; at the check of {}: {}", stamp(deadline), last.at, last.saw),
                    None => format!("the deadline {} passed without the condition (last look {})", stamp(deadline), stamp(now)),
                };
                // Long words of the last look must not push this out of the event.
                if let Some(blind) = &base.blind {
                    let error = cut_to(&blind.error, DETAIL_BYTES / 2);
                    let notice = format!("; nothing could be read since {}, so whether it came is not known; the last error: {error}", blind.since);
                    detail = cut_to(&detail, DETAIL_BYTES.saturating_sub(notice.len())) + &notice;
                }
                self.end_condition(storage, &watch, &actor, &base, "expired", &detail).await
            }
            Verdict::NotMet(saw) => {
                // Written when there is something to keep, or a blind time that is over.
                let was_blind = base.blind.is_some();
                let seen = match saw {
                    Some(saw) => Some(Baseline { last: Some(LastLook { at: stamp(now), saw: cut(&saw) }), blind: None, ..base }),
                    None => was_blind.then_some(Baseline { blind: None, ..base }),
                };
                let seen = seen.and_then(|base| serde_json::to_string(&base).ok());
                if let Err(e) = storage.reschedule_condition_watch(watch.id, &stamp(next), 0, seen.as_deref()).await {
                    tracing::warn!(?e, watch = watch.id, "could not reschedule a condition watch");
                }
            }
            Verdict::ProbeError { line, heals } => {
                // Each kind counts its own errors in a row; the time since the
                // last answer runs over both.
                let errors = if heals { 0 } else { watch.probe_errors + 1 };
                let healing = if heals { base.blind.as_ref().map_or(0, |b| b.healing) + 1 } else { 0 };
                let since = base.blind.as_ref().map_or_else(|| stamp(now), |b| b.since.clone());
                let next = match usize::try_from(healing) {
                    Ok(n) if n > 0 => {
                        let pace = chrono::Duration::seconds(BLIND_PACE_SECS[(n - 1).min(BLIND_PACE_SECS.len() - 1)]);
                        (now + pace.max(every)).min(deadline)
                    }
                    _ => next,
                };
                if errors >= PROBE_ERRORS_TO_FAIL {
                    let detail = format!("{errors} consecutive probe errors; last: {line}");
                    self.end_condition(storage, &watch, &actor, &base, "failed", &detail).await;
                } else {
                    tracing::info!(watch = watch.id, errors, %line, "a condition probe failed; retried at the next check");
                    let kept = serde_json::to_string(&Baseline { blind: Some(Blind { since, error: cut(&line), healing }), ..base }).ok();
                    if let Err(e) = storage.reschedule_condition_watch(watch.id, &stamp(next), errors, kept.as_deref()).await {
                        tracing::warn!(?e, watch = watch.id, "could not reschedule a condition watch");
                    }
                }
            }
        }
    }

    /// One look at a condition. One that its first reading met stays met. A
    /// `time` watch is met once `at` has come, whenever that is seen; any
    /// other kind past its deadline is expired without a probe.
    async fn evaluate(&self, condition: &Condition, base: &Baseline, deadline: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>) -> Verdict {
        if let Some(detail) = &base.met {
            return Verdict::Met(detail.clone());
        }
        if let Condition::Time { at } = condition {
            return match parse_instant("at", at) {
                Ok(at) if now >= at => Verdict::Met(format!("the time {} came (seen {})", stamp(at), stamp(now))),
                Ok(_) => Verdict::NotMet(None),
                Err(e) => Verdict::ProbeError { line: first_line(&format!("{e:#}")), heals: false },
            };
        }
        if now > deadline {
            return Verdict::Expired;
        }
        let probe = self.condition_probe();
        // The observation is bounded by the deadline too: a probe still
        // running when it passes, or one that answers after it, proves
        // nothing about WHEN the condition became true — expired.
        let remaining = (deadline - now).to_std().unwrap_or_default();
        let looking = async {
            Ok(match condition {
                Condition::CiRun { repo_path, run_id, .. } => {
                    let repo = base.repo.as_deref().context("the run's repository was not recorded")?;
                    return Ok(Seen::Run(probe.ci_run(Path::new(repo_path), repo, *run_id).await?));
                }
                Condition::GitRef { repo_path, reference, from } => {
                    let old = from.clone().or_else(|| base.rev.clone()).context("the ref's first commit was not recorded")?;
                    let new = probe.rev_parse(Path::new(repo_path), reference).await?;
                    (new != old).then(|| format!("{reference} in {repo_path} moved: {old} -> {new}"))
                }
                Condition::Path { path, until } => {
                    let seen = probe.stat(Path::new(path)).await?;
                    match until {
                        PathUntil::Exists => seen.exists.then(|| format!("{path} exists")),
                        PathUntil::Gone => (!seen.exists).then(|| format!("{path} is gone")),
                        PathUntil::Changed => (Some(&seen) != base.stat.as_ref()).then(|| match (base.stat.as_ref().is_some_and(|s| s.exists), seen.exists) {
                            (false, true) => format!("{path} appeared"),
                            (true, false) => format!("{path} is gone"),
                            _ => format!("{path} changed (size {} bytes)", seen.size.unwrap_or(0)),
                        }),
                    }
                }
                Condition::Process { pid } => match probe.process_start(*pid).await? {
                    None => Some(format!("process {pid} has ended")),
                    Some(start) if Some(&start) != base.start.as_ref() => Some(format!("process {pid} has ended; the pid now runs another process")),
                    Some(_) => None,
                },
                Condition::Time { .. } => None,
                Condition::Disk { path, below_gib } => {
                    let free = probe.free_disk(Path::new(path)).await?;
                    match too_little_free(path, *below_gib, free) {
                        None => return Ok(Seen::Not(format!("{} free", gib(free)))),
                        met => met,
                    }
                }
            }
            .map_or(Seen::Nothing, Seen::Met))
        };
        let looked: Result<Seen> = match tokio::time::timeout(remaining, looking).await {
            Ok(looked) => looked,
            Err(_) => return Verdict::Expired,
        };
        if self.condition_now() > deadline {
            return Verdict::Expired;
        }
        match looked {
            Ok(Seen::Met(detail)) => Verdict::Met(detail),
            Ok(Seen::Nothing) => Verdict::NotMet(None),
            Ok(Seen::Not(saw)) => Verdict::NotMet(Some(saw)),
            Ok(Seen::Run(run)) => self.judge_run(condition, base, &run).await,
            Err(e) => Verdict::ProbeError { heals: can_heal(&e), line: first_line(&format!("{e:#}")) },
        }
    }

    /// What a CI run read in time means for its watch. Met, GitHub's reasons
    /// for the jobs that never started are asked for: past the deadline's
    /// checks and bounded on their own, so that one left unread costs its
    /// words and never the ending.
    async fn judge_run(&self, condition: &Condition, base: &Baseline, run: &CiRun) -> Verdict {
        let (Condition::CiRun { repo_path, run_id, job, until, after_attempt }, Some(repo)) = (condition, base.repo.as_deref()) else {
            return Verdict::NotMet(None);
        };
        let ask = Ask { job: job.as_deref(), until: until.unwrap_or_default(), after_attempt: *after_attempt };
        let title = format!("CI run {run_id} of {repo}");
        let jobs = match run.look(ask, base.jobs.as_ref().map_or(&[], |names| &names.matching)) {
            Look::NotMet => return Verdict::NotMet(Some(run.standing(ask))),
            Look::NoJob(why) => return Verdict::Failed(format!("{title}{}, has ended and {why}", run.numbered())),
            Look::Met(jobs) => jobs,
        };
        let probe = self.condition_probe();
        let reads = jobs.iter().filter(|j| j.never_started() && j.id > 0).take(control_ci::REASONS).map(|j| {
            let read = tokio::time::timeout(REASON_TIMEOUT, probe.ci_reason(Path::new(repo_path), repo, j.id));
            async move {
                match read.await {
                    Ok(Ok(why)) => why.map(|why| (j.id, why)),
                    Ok(Err(e)) => {
                        tracing::info!(run_id, job = j.id, error = %format!("{e:#}"), "GitHub's reason for a job's end was not read");
                        None
                    }
                    Err(_) => None,
                }
            }
        });
        let reasons: Vec<(u64, String)> = futures::future::join_all(reads).await.into_iter().flatten().collect();
        Verdict::Met(run.told(&title, ask, jobs, &reasons))
    }

    /// Write the ending's one event (with the watch's `ended` mark), record
    /// it in the audit, and hand it to the wake engine.
    async fn end_condition(&self, storage: &Storage, watch: &ControlWatch, actor: &ControlActor, base: &Baseline, outcome: &str, detail: &str) {
        let event = NewControlEvent {
            session_id: condition_event_session(&watch.request_id),
            kind: format!("condition_{outcome}"),
            agent: Some(watch.slug.clone()),
            ref_id: Some(condition_event_ref(watch.id, watch.participant_id)),
            detail: Some(cut(detail)),
            source_session: Some(watch.session_id.clone()),
            source_slug: None,
        };
        let written = match storage.end_condition_watch(watch.id, outcome, &event).await {
            Ok(Some(written)) => written,
            Ok(None) => return,
            Err(e) => {
                tracing::warn!(?e, watch = watch.id, "a condition's end could not be written; the next pass looks again");
                return;
            }
        };
        tracing::info!(watch = watch.id, session = %watch.session_id, request_id = %watch.request_id, outcome, "condition watch ended");
        if let Ok(audit) = storage.start_control_audit(actor, None, &event.kind).await {
            let detail = json!({"request_id": watch.request_id, "event": written.id, "commands": base.commands, "detail": event.detail});
            let _ = sqlx::query("UPDATE application_control_audit SET detail = ? WHERE id = ? AND outcome = 'started'")
                .bind(detail.to_string())
                .bind(audit)
                .execute(storage.pool())
                .await;
            let _ = storage.finish_control_audit(audit, None).await;
        }
        super::control_watches::WatchEngine::new().on_event(self, storage, &written).await;
    }

    /// Start the dormant controller of a waking condition watch whose ending
    /// is not delivered, as the boot respawn does — at most once a minute PER
    /// SESSION (however many of its watches ended) and for 30 minutes after
    /// the newest such ending; then the boot scan. Rechecked twice: before
    /// the start is asked (the grant, no Pause) and again once the start
    /// holds its locks (`dormant_start_owed`), so an unwatch, an ack or a
    /// revoked grant while it queued wins. A refusal (the restart barrier, a
    /// close under way) is tried again at a later pass.
    async fn start_dormant_condition_controllers(&self, storage: &Storage) {
        let rows = match storage.ended_undelivered_condition_watches().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(?e, "could not list the undelivered condition endings");
                return;
            }
        };
        if let Ok(mut starts) = self.condition_starts.lock() {
            starts.retain(|session, _| rows.iter().any(|w| w.session_id == *session));
        }
        if rows.is_empty() {
            return;
        }
        let Some(core) = self.app_state.get().and_then(Weak::upgrade) else { return };
        for (session, watches) in self.starts_within_bound(storage, rows).await {
            if self.session_sequencer.lock().await.contains_key(&session) {
                continue;
            }
            {
                let Ok(mut starts) = self.condition_starts.lock() else { continue };
                if starts.get(&session).is_some_and(|tried| tried.elapsed() < START_RETRY) {
                    continue;
                }
                starts.insert(session.clone(), std::time::Instant::now());
            }
            if self.dormant_start_still_owed(storage, &session, &watches).await.is_err() {
                continue;
            }
            let recheck = self.dormant_start_recheck(storage, &session, &watches);
            match core.ensure_session_started_rechecked(&session, &recheck).await {
                Ok(()) => tracing::info!(session_id = %session, watches = watches.len(), "started a dormant controller for its conditions' endings"),
                Err(e) => tracing::warn!(session_id = %session, ?e, "a dormant controller did not start for its conditions' endings; tried again later"),
            }
        }
    }
}

impl SignalingBridge {
    /// Each session `rows` (ended, undelivered) would start, with the watches
    /// (id, owner slug) it would be started for: only endings of the last
    /// [`START_GIVE_UP_MINUTES`].
    async fn starts_within_bound(&self, storage: &Storage, rows: Vec<ControlWatch>) -> Vec<(String, Vec<(i64, String)>)> {
        let now = self.condition_now();
        let mut owed: Vec<(String, Vec<(i64, String)>)> = Vec::new();
        for watch in rows {
            let Some(ended) = watch.ended_event else { continue };
            let ended_at = match storage.control_event_by_id(ended).await {
                Ok(Some(event)) => event.at,
                _ => continue,
            };
            if parse_instant("at", &ended_at).is_ok_and(|at| now - at > chrono::Duration::minutes(START_GIVE_UP_MINUTES)) {
                continue;
            }
            match owed.iter_mut().find(|(session, _)| *session == watch.session_id) {
                Some((_, watches)) => watches.push((watch.id, watch.slug.clone())),
                None => owed.push((watch.session_id.clone(), vec![(watch.id, watch.slug.clone())])),
            }
        }
        owed
    }

    /// Whether the condition pass gives this dormant controller its start by
    /// itself: a waking condition watch of its is still checked, or one ended
    /// and the start is still owed. Never under a stored Pause.
    pub(super) async fn conditions_start_it(&self, storage: &Storage, session: &str, slug: &str) -> Result<bool> {
        if storage.pause_of(session).await?.is_some() {
            return Ok(false);
        }
        let actor = storage.controller_actor(session, slug).await?;
        let watches = storage.control_watches_for(actor.participant_id).await?;
        if watches.iter().any(|w| w.wake && w.condition.is_some() && w.ended.is_none()) {
            return Ok(true);
        }
        let rows = storage.ended_undelivered_condition_watches().await?;
        let rows = rows.into_iter().filter(|w| w.participant_id == actor.participant_id).collect();
        for (session, watches) in self.starts_within_bound(storage, rows).await {
            if self.dormant_start_still_owed(storage, &session, &watches).await.is_ok() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// [`dormant_start_owed`] and no Pause (or other wake hold) on the
    /// session — read at the decision and again under the start's locks.
    pub(crate) async fn dormant_start_still_owed(&self, storage: &Storage, session: &str, watches: &[(i64, String)]) -> Result<()> {
        let held = self.session_activity.lock().await.get(session).and_then(Weak::upgrade).is_some_and(|t| t.holds_wakes());
        anyhow::ensure!(!held, "session {session} is paused; a condition's ending does not start it");
        anyhow::ensure!(storage.pause_of(session).await?.is_none(), "session {session} is paused (stored); a condition's ending does not start it");
        dormant_start_owed(storage, session, watches).await
    }

    /// The recheck a dormant start runs once it holds the spawn gate and the
    /// session's lifecycle lock (the pass's and the boot scan's alike).
    pub(crate) fn dormant_start_recheck(&self, storage: &Storage, session: &str, watches: &[(i64, String)]) -> impl Fn() -> BoxFuture<'static, Result<()>> + Send + Sync + 'static {
        let (me, store, sid, ids) = (self.me.clone(), storage.clone(), session.to_string(), watches.to_vec());
        move || -> BoxFuture<'static, Result<()>> {
            let (me, store, sid, ids) = (me.clone(), store.clone(), sid.clone(), ids.clone());
            Box::pin(async move {
                let bridge = me.upgrade().context("the bridge is gone")?;
                bridge.dormant_start_still_owed(&store, &sid, &ids).await
            })
        }
    }
}

/// Whether a dormant start is still owed for `session`: one of `watches`
/// (id, owner slug) still holds an undelivered waking ending, and its owner
/// still holds the grant. Read at the decision and again under the start's
/// locks.
pub(crate) async fn dormant_start_owed(storage: &Storage, session: &str, watches: &[(i64, String)]) -> Result<()> {
    for (id, slug) in watches {
        let Some(w) = storage.control_watch_by_id(*id).await? else { continue };
        let undelivered = w.wake
            && w.ended_event.is_some()
            && w.pending_since == w.ended_event
            && !(w.woke_for == w.pending_since && w.wake_delivered_at.is_some());
        if undelivered && w.session_id == session && storage.controller_actor(session, slug).await.is_ok_and(|a| a.participant_id == w.participant_id) {
            return Ok(());
        }
    }
    anyhow::bail!("no condition ending of session {session} still owes its controller a start")
}

#[cfg(test)]
impl SignalingBridge {
    /// A waking time watch `secs` ahead with its deadline an hour on, for
    /// tests outside this module (the condition types are the bridge's own).
    pub(crate) async fn time_watch_for_tests(&self, storage: &Storage, actor: &ControlActor, request_id: &str, secs: i64) -> Result<ControlWatch> {
        let now = self.condition_now();
        let at = stamp(now + chrono::Duration::seconds(secs));
        let deadline = stamp(now + chrono::Duration::seconds(3600));
        self.control_condition_watch_upsert(storage, actor, request_id, Condition::Time { at }, Some(deadline), None, true, None, None).await
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::core::sequencer::SequencerCommand;
    use std::collections::{HashMap, VecDeque};
    use std::sync::Mutex as StdMutex;

    /// A stand-in for the host's reads: each answers what the test set, and
    /// a queued error answers the next probe of any kind.
    #[derive(Default)]
    pub(crate) struct FakeProbe {
        pub(crate) errors: StdMutex<VecDeque<String>>,
        /// While set, every read fails with it, as one that can heal.
        pub(crate) away: StdMutex<Option<String>>,
        pub(crate) ci: StdMutex<Option<CiRun>>,
        /// GitHub's reason per job id; one that is not here cannot be read.
        pub(crate) reasons: StdMutex<HashMap<u64, String>>,
        pub(crate) revs: StdMutex<HashMap<String, String>>,
        pub(crate) stats: StdMutex<HashMap<String, Stat>>,
        pub(crate) procs: StdMutex<HashMap<u32, Option<String>>>,
        pub(crate) free: StdMutex<Option<u64>>,
        pub(crate) calls: std::sync::atomic::AtomicUsize,
        /// Runs inside every probe, before it answers: the world changing
        /// while a read is in flight.
        pub(crate) during: StdMutex<Option<Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>>>,
    }

    impl FakeProbe {
        async fn next_error(&self) -> Result<()> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let during = self.during.lock().unwrap().clone();
            if let Some(during) = during {
                during().await;
            }
            if let Some(why) = self.away.lock().unwrap().clone() {
                return Err(Unreachable(why).into());
            }
            match self.errors.lock().unwrap().pop_front() {
                Some(e) => Err(anyhow::anyhow!(e)),
                None => Ok(()),
            }
        }
    }

    impl ConditionProbe for FakeProbe {
        fn github_repo<'a>(&'a self, _: &'a Path) -> BoxFuture<'a, Result<String>> {
            Box::pin(async { Ok("owner/repo".to_string()) })
        }
        fn ci_run<'a>(&'a self, _: &'a Path, _: &'a str, _: u64) -> BoxFuture<'a, Result<CiRun>> {
            Box::pin(async move {
                self.next_error().await?;
                Ok(self.ci.lock().unwrap().clone().unwrap_or(CiRun { status: "in_progress".into(), attempt: Some(1), ..CiRun::default() }))
            })
        }
        fn ci_reason<'a>(&'a self, _: &'a Path, _: &'a str, job_id: u64) -> BoxFuture<'a, Result<Option<String>>> {
            Box::pin(async move { self.reasons.lock().unwrap().get(&job_id).cloned().map(Some).context("no answer") })
        }
        fn rev_parse<'a>(&'a self, _: &'a Path, reference: &'a str) -> BoxFuture<'a, Result<String>> {
            Box::pin(async move {
                self.next_error().await?;
                self.revs.lock().unwrap().get(reference).cloned().with_context(|| format!("{reference} does not resolve"))
            })
        }
        fn stat<'a>(&'a self, path: &'a Path) -> BoxFuture<'a, Result<Stat>> {
            Box::pin(async move {
                self.next_error().await?;
                Ok(self.stats.lock().unwrap().get(&path.display().to_string()).cloned().unwrap_or(Stat { exists: false, size: None, mtime_ns: None }))
            })
        }
        fn process_start(&self, pid: u32) -> BoxFuture<'_, Result<Option<String>>> {
            Box::pin(async move {
                self.next_error().await?;
                Ok(self.procs.lock().unwrap().get(&pid).cloned().flatten())
            })
        }
        fn free_disk<'a>(&'a self, _: &'a Path) -> BoxFuture<'a, Result<u64>> {
            Box::pin(async move {
                self.next_error().await?;
                self.free.lock().unwrap().context("the free space could not be read")
            })
        }
    }

    pub(crate) struct Rig {
        pub(crate) bridge: Arc<SignalingBridge>,
        pub(crate) storage: Storage,
        pub(crate) rx: tokio::sync::mpsc::Receiver<SequencerCommand>,
        #[allow(dead_code)]
        pub(crate) tracker: Arc<crate::core::activity::ActivityTracker>,
        pub(crate) probe: Arc<FakeProbe>,
        pub(crate) actor: ControlActor,
        pub(crate) repo: String,
        /// The controller's MCP credential, for calls through `app_control`.
        pub(crate) proof: Option<McpTokenProof>,
    }

    /// Controller session `c` (hands granted, ring registered, tracker idle)
    /// beside a target session `t`, over `storage`; the probe is a fake.
    pub(crate) async fn rig_on(storage: Storage, fresh: bool) -> Rig {
        let bridge = SignalingBridge::new();
        bridge.set_storage(storage.clone()).await;
        if fresh {
            for (id, title) in [("c", "controller"), ("t", "target"), ("d", "other controller")] {
                storage.create_session(id, title, None).await.unwrap();
                storage.ensure_session_roster(id, 2).await.unwrap();
            }
            sqlx::query("UPDATE roles SET capabilities = '[\"control_bot_hq\"]' WHERE slug = 'hands'").execute(storage.pool()).await.unwrap();
            sqlx::query("UPDATE session_participants SET capabilities = '[\"control_bot_hq\"]' WHERE session_id IN ('c', 'd') AND slug = 'hands'")
                .execute(storage.pool())
                .await
                .unwrap();
        }
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        bridge.register_session_sequencer("c".into(), tx).await;
        let awaiting = Arc::new(AtomicBool::new(false));
        bridge.register_session_awaiting("c".into(), Arc::clone(&awaiting)).await;
        let tracker = crate::core::activity::ActivityTracker::new("c", awaiting, bridge.clone(), vec!["hands".into(), "eyes".into()]);
        bridge.register_session_activity("c".into(), Arc::downgrade(&tracker)).await;
        bridge.watch_min_gap_secs.store(0, Ordering::Relaxed);
        let probe = Arc::new(FakeProbe::default());
        let _ = bridge.condition_probe.set(probe.clone());
        let actor = storage.controller_actor("c", "hands").await.unwrap();
        let repo = std::env::temp_dir().canonicalize().unwrap().display().to_string();
        bridge.register_mcp_token("c", "hands", "rig-token");
        let proof = bridge.mcp_token_proof("c", "hands", Some("rig-token"));
        Rig { bridge, storage, rx, tracker, probe, actor, repo, proof }
    }

    /// An absolute path under the fixture's root, on every platform.
    pub(crate) fn under(r: &Rig, rel: &str) -> String {
        Path::new(&r.repo).join(rel).display().to_string()
    }

    pub(crate) async fn rig() -> Rig {
        rig_on(Storage::memory().await.unwrap(), true).await
    }

    pub(crate) fn ahead(r: &Rig, secs: i64) -> String {
        stamp(r.bridge.condition_now() + chrono::Duration::seconds(secs))
    }

    pub(crate) fn shift(r: &Rig, secs: i64) {
        r.bridge.condition_clock_offset_secs.fetch_add(secs, Ordering::SeqCst);
    }

    pub(crate) async fn register(r: &Rig, request_id: &str, condition: serde_json::Value, deadline: &str, every: Option<u64>, wake: bool) -> Result<ControlWatch> {
        let condition: Condition = serde_json::from_value(condition)?;
        r.bridge
            .control_condition_watch_upsert(&r.storage, &r.actor, request_id, condition, Some(deadline.to_string()), every, wake, None, None)
            .await
    }

    pub(crate) async fn watch(r: &Rig, request_id: &str) -> Option<ControlWatch> {
        r.storage.control_watch(r.actor.participant_id, request_id).await.unwrap()
    }

    /// The condition rows the journal holds.
    pub(crate) async fn endings(r: &Rig) -> Vec<crate::storage::ControlEvent> {
        r.storage
            .control_events_page(0, None, None, 100)
            .await
            .unwrap()
            .events
            .into_iter()
            .filter(|e| e.session_id.starts_with(crate::storage::CONDITION_EVENT_PREFIX))
            .collect()
    }

    pub(crate) fn host_wakes(rx: &mut tokio::sync::mpsc::Receiver<SequencerCommand>) -> Vec<(i64, i64)> {
        let mut out = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let SequencerCommand::HostWake { watch_id, pending, .. } = cmd {
                out.push((watch_id, pending));
            }
        }
        out
    }

    fn ci_job(id: u64, name: &str, conclusion: &str, steps: usize) -> control_ci::CiJob {
        let status = if conclusion.is_empty() { "queued" } else { "completed" };
        let conclusion = (!conclusion.is_empty()).then(|| conclusion.to_string());
        control_ci::CiJob { id, name: name.into(), status: status.into(), conclusion, steps, ..Default::default() }
    }

    /// Run attempt 1, completed well, with `jobs`.
    fn ci_over(jobs: Vec<control_ci::CiJob>) -> CiRun {
        CiRun { status: "completed".into(), conclusion: Some("success".into()), attempt: Some(1), jobs }
    }

    fn ci_running(attempt: u64, jobs: Vec<control_ci::CiJob>) -> CiRun {
        CiRun { status: "in_progress".into(), conclusion: None, attempt: Some(attempt), jobs }
    }

    /// A job watch ends on its job while the run goes on; the detail says
    /// why GitHub gave the job up, or that this is not known.
    #[tokio::test]
    async fn a_job_watch_ends_with_its_job_and_says_why_it_never_started() {
        let mut r = rig().await;
        let deadline = ahead(&r, 3600);
        let job = |id: &str, until: &str| (id.to_string(), json!({"kind": "ci_run", "repo_path": r.repo, "run_id": 47, "job": "MACOS", "until": until}));
        *r.probe.ci.lock().unwrap() = Some(ci_running(2, vec![ci_job(1, "ubuntu", "", 0), ci_job(2, "macos-latest", "", 0)]));
        for (id, condition) in [job("start", "started"), job("end", "ended")] {
            let w = register(&r, &id, condition, &deadline, None, true).await.unwrap();
            assert_eq!(w.condition_base.unwrap()["jobs"]["matching"], json!(["macos-latest"]), "the answer names what matches");
        }
        r.bridge.run_condition_pass().await;
        assert!(endings(&r).await.is_empty(), "still queued");
        // It gets a runner: the one that waits for the start is met.
        let mut running = ci_job(2, "macos-latest", "", 3);
        running.status = "in_progress".into();
        *r.probe.ci.lock().unwrap() = Some(ci_running(2, vec![ci_job(1, "ubuntu", "", 0), running]));
        shift(&r, 61);
        r.bridge.run_condition_pass().await;
        let ended = endings(&r).await;
        assert_eq!(ended.len(), 1, "{ended:#?}");
        assert_eq!((ended[0].session_id.as_str(), ended[0].kind.as_str()), ("condition:start", "condition_met"));
        assert_eq!(ended[0].detail.as_deref(), Some("CI run 47 of owner/repo, attempt 2: macos-latest running"));
        assert_eq!(host_wakes(&mut r.rx).len(), 1);

        // GitHub gives the job up in its queue, in attempt 3: with its reason,
        // and without one when that cannot be read.
        for (id, reason, told) in [
            ("end", Some("The job was not acquired"), "The job was not acquired"),
            ("unread", None, "who cancelled it is not known"),
        ] {
            r.probe.reasons.lock().unwrap().clear();
            if let Some(reason) = reason {
                r.probe.reasons.lock().unwrap().insert(2, reason.into());
            }
            if id == "unread" {
                register(&r, id, job(id, "ended").1, &deadline, None, true).await.unwrap();
            }
            *r.probe.ci.lock().unwrap() = Some(ci_running(3, vec![ci_job(1, "ubuntu", "", 0), ci_job(2, "macos-latest", "cancelled", 0)]));
            shift(&r, 61);
            r.bridge.run_condition_pass().await;
            let ending = endings(&r).await.pop().unwrap();
            assert_eq!((ending.session_id, ending.kind.as_str()), (format!("condition:{id}"), "condition_met"));
            assert_eq!(ending.detail, Some(format!("CI run 47 of owner/repo, attempt 3: macos-latest cancelled in the queue, no step run: {told}")));
        }
    }

    /// GitHub's reason is read after the deadline's checks: a watch met in its
    /// last second stays met when that read passes the deadline.
    #[tokio::test]
    async fn a_job_watch_met_in_time_stays_met_while_its_reason_is_read() {
        struct Slow(Arc<FakeProbe>, Arc<std::sync::OnceLock<Weak<SignalingBridge>>>);
        impl ConditionProbe for Slow {
            fn github_repo<'a>(&'a self, p: &'a Path) -> BoxFuture<'a, Result<String>> {
                self.0.github_repo(p)
            }
            fn ci_run<'a>(&'a self, p: &'a Path, repo: &'a str, id: u64) -> BoxFuture<'a, Result<CiRun>> {
                self.0.ci_run(p, repo, id)
            }
            fn ci_reason<'a>(&'a self, _: &'a Path, _: &'a str, _: u64) -> BoxFuture<'a, Result<Option<String>>> {
                let bridge = self.1.get().and_then(Weak::upgrade).unwrap();
                Box::pin(async move {
                    bridge.condition_clock_offset_secs.fetch_add(3600, Ordering::SeqCst);
                    Ok(Some("read late".into()))
                })
            }
            fn rev_parse<'a>(&'a self, p: &'a Path, reference: &'a str) -> BoxFuture<'a, Result<String>> {
                self.0.rev_parse(p, reference)
            }
            fn stat<'a>(&'a self, p: &'a Path) -> BoxFuture<'a, Result<Stat>> {
                self.0.stat(p)
            }
            fn process_start(&self, pid: u32) -> BoxFuture<'_, Result<Option<String>>> {
                self.0.process_start(pid)
            }
        }
        let r = rig().await;
        let bridge = SignalingBridge::new();
        bridge.set_storage(r.storage.clone()).await;
        let me = Arc::new(std::sync::OnceLock::new());
        let _ = me.set(Arc::downgrade(&bridge));
        let _ = bridge.condition_probe.set(Arc::new(Slow(r.probe.clone(), me)));
        *r.probe.ci.lock().unwrap() = Some(ci_running(1, vec![ci_job(2, "macos", "cancelled", 0)]));
        let condition = serde_json::from_value(json!({"kind": "ci_run", "repo_path": r.repo, "run_id": 47, "job": "macos"})).unwrap();
        bridge
            .control_condition_watch_upsert(&r.storage, &r.actor, "late", condition, Some(ahead(&r, 60)), None, true, None, None)
            .await
            .unwrap();
        bridge.run_condition_pass().await;
        let ended = endings(&r).await;
        assert_eq!((ended.len(), ended[0].kind.as_str()), (1, "condition_met"), "{ended:#?}");
        assert!(ended[0].detail.as_deref().unwrap().ends_with("no step run: read late"));
    }

    /// An expiry says where the job stood, which attempt that was and when;
    /// what a run ended without fails its watch.
    #[tokio::test]
    async fn an_expired_job_watch_says_where_its_job_stood_and_a_missing_job_fails_it() {
        let r = rig().await;
        let ci = |job: &str| json!({"kind": "ci_run", "repo_path": r.repo, "run_id": 47, "job": job, "until": "started"});
        *r.probe.ci.lock().unwrap() = Some(ci_running(3, vec![ci_job(2, "macos-latest", "", 0)]));
        let deadline = ahead(&r, 90);
        register(&r, "queued", ci("macos"), &deadline, None, true).await.unwrap();
        let none = register(&r, "typo", ci("macso"), &ahead(&r, 3600), None, true).await.unwrap();
        assert_eq!(none.condition_base.unwrap()["jobs"], json!({"matching": [], "listed": ["macos-latest"]}), "what there is, when nothing matches");
        r.bridge.run_condition_pass().await;
        let last = watch(&r, "queued").await.unwrap().condition_base.unwrap()["last"].clone();
        assert_eq!(last["saw"], "macos-latest still queued, attempt 3");
        // An error keeps what the last answer saw.
        r.probe.errors.lock().unwrap().extend(["blip".to_string(), "blip".to_string()]);
        shift(&r, 61);
        r.bridge.run_condition_pass().await;
        let since = blind(&r, "queued").await.unwrap().since;
        shift(&r, 61);
        r.bridge.run_condition_pass().await;
        let ended = endings(&r).await;
        assert_eq!((ended.len(), ended[0].kind.as_str()), (1, "condition_expired"), "{ended:#?}");
        assert_eq!(
            ended[0].detail,
            Some(format!("the deadline {deadline} passed without the condition; at the check of {}: macos-latest still queued, attempt 3; nothing could be read since {since}, so whether it came is not known; the last error: blip", last["at"].as_str().unwrap()))
        );

        *r.probe.ci.lock().unwrap() = Some(ci_over(vec![ci_job(2, "macos-latest", "success", 9)]));
        shift(&r, 61);
        r.bridge.run_condition_pass().await;
        let failed = endings(&r).await.pop().unwrap();
        assert_eq!((failed.session_id.as_str(), failed.kind.as_str()), ("condition:typo", "condition_failed"));
        assert_eq!(failed.detail.as_deref(), Some("CI run 47 of owner/repo, attempt 1, has ended and no job matches \"macso\"; its jobs: macos-latest"));
        // Over at registration: refused with the names, nothing saved.
        let err = register(&r, "late", ci("macso"), &ahead(&r, 3600), None, true).await.unwrap_err().to_string();
        assert!(err.contains("no job of it matches \"macso\"; its jobs: macos-latest"), "{err}");
        assert!(watch(&r, "late").await.is_none());
        // Unless a later attempt is what it waits for.
        let mut later = ci("macso");
        later["after_attempt"] = json!(1);
        register(&r, "late", later, &ahead(&r, 3600), None, true).await.unwrap();
    }

    #[tokio::test]
    async fn whole_run_ended_retries_as_the_same_ci_watch() {
        let r = rig().await;
        let deadline = ahead(&r, 3600);
        let run = json!({"kind": "ci_run", "repo_path": r.repo, "run_id": 47});
        let mut ended = run.clone();
        ended["until"] = json!("ended");
        let first = register(&r, "run", run.clone(), &deadline, None, true).await.unwrap();
        assert_eq!(register(&r, "run", ended.clone(), &deadline, None, true).await.unwrap().id, first.id);

        *r.probe.ci.lock().unwrap() = Some(ci_over(vec![]));
        ended["after_attempt"] = json!(1);
        let later = register(&r, "later", ended, &deadline, None, true).await.unwrap();
        let mut next = run;
        next["after_attempt"] = json!(1);
        assert_eq!(register(&r, "later", next, &deadline, None, true).await.unwrap().id, later.id);
        let saved = later.condition.unwrap();
        assert!(saved.get("until").is_none());
        assert_eq!(saved["after_attempt"], 1);
    }

    /// The optional fields: what is not given is not stored, so that a watch
    /// an older build saved reads and retries as before; what cannot be meant
    /// is refused.
    #[tokio::test]
    async fn a_ci_conditions_optional_fields_stay_out_of_what_is_stored() {
        let r = rig().await;
        let old = json!({"kind": "ci_run", "repo_path": r.repo, "run_id": 47});
        let parsed: Condition = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(serde_json::to_string(&parsed).unwrap(), format!("{{\"kind\":\"ci_run\",\"repo_path\":{},\"run_id\":47}}", json!(r.repo)));
        let deadline = ahead(&r, 3600);
        let first = register(&r, "ci", old.clone(), &deadline, None, true).await.unwrap();
        assert_eq!(register(&r, "ci", old.clone(), &deadline, None, true).await.unwrap().id, first.id);
        for (field, value, why) in [
            ("until", json!("started"), "only until: started needs a job"),
            ("until", json!("exists"), "unknown variant"),
            ("job", json!("  "), "part of a job's name"),
            ("job", json!("x".repeat(101)), "1–100 characters"),
            ("after_attempt", json!(0), "after_attempt must be"),
        ] {
            let mut bad = old.clone();
            bad[field] = value;
            let err = register(&r, "bad", bad, &deadline, None, true).await.unwrap_err().to_string();
            assert!(err.contains(why), "{field}: {err}");
        }
        // An older gh does not say the attempt: only what needs it is refused.
        *r.probe.ci.lock().unwrap() = Some(CiRun { attempt: None, ..ci_running(1, vec![ci_job(2, "macos", "", 0)]) });
        let mut needs = old.clone();
        needs["after_attempt"] = json!(1);
        let err = register(&r, "bad", needs, &deadline, None, true).await.unwrap_err().to_string();
        assert!(err.contains("needs gh 2.50 or later"), "{err}");
        let mut job = old.clone();
        job["job"] = json!("macos");
        register(&r, "job", job, &deadline, None, true).await.unwrap();
        r.storage.delete_control_watch(r.actor.participant_id, "job").await.unwrap();
        // A whole run waits for the attempt it names, too.
        *r.probe.ci.lock().unwrap() = Some(ci_over(vec![]));
        let mut second = old;
        second["after_attempt"] = json!(1);
        register(&r, "second", second, &deadline, None, true).await.unwrap();
        r.bridge.run_condition_pass().await;
        assert_eq!(endings(&r).await.iter().map(|e| e.session_id.as_str()).collect::<Vec<_>>(), ["condition:ci"]);
    }

    /// Each kind is met by what it names, the ending is ONE event under
    /// `condition:<request_id>` that wakes the controller, and the detail says
    /// what happened.
    #[tokio::test]
    async fn every_kind_is_met_by_what_it_names_and_wakes_its_controller_once() {
        let mut r = rig().await;
        let deadline = ahead(&r, 3600);
        // ci_run: in progress, then completed with its jobs.
        let ci = register(&r, "ci", json!({"kind": "ci_run", "repo_path": r.repo, "run_id": 47}), &deadline, None, true).await.unwrap();
        assert_eq!(ci.every_secs, Some(60));
        r.bridge.run_condition_pass().await;
        assert!(endings(&r).await.is_empty(), "in progress: not met");
        assert!(watch(&r, "ci").await.unwrap().next_check_at > ci.next_check_at, "rescheduled");
        *r.probe.ci.lock().unwrap() = Some(ci_over(vec![ci_job(1, "ubuntu", "success", 9), ci_job(2, "macos", "success", 9)]));
        shift(&r, 61);
        r.bridge.run_condition_pass().await;
        let ended = endings(&r).await;
        assert_eq!(ended.len(), 1, "{ended:#?}");
        assert_eq!((ended[0].session_id.as_str(), ended[0].kind.as_str()), ("condition:ci", "condition_met"));
        assert_eq!(ended[0].detail.as_deref(), Some("CI run 47 of owner/repo, attempt 1, completed: success; jobs: ubuntu success, macos success"));
        assert_eq!(ended[0].ref_id, Some(format!("{}:{}", ci.id, r.actor.participant_id)));
        let w = watch(&r, "ci").await.unwrap();
        assert_eq!((w.ended.as_deref(), w.ended_event, w.pending_since), (Some("met"), Some(ended[0].id), Some(ended[0].id)));
        assert_eq!(host_wakes(&mut r.rx), vec![(ci.id, ended[0].id)], "one wake for the ending");
        let rows = r.storage.messages_for_session("c", None).await.unwrap();
        assert!(rows.iter().any(|m| m.content.contains("watch ci woke hands") && m.content.contains("condition_met in condition:ci")), "the notice");
        // A second pass writes nothing more.
        shift(&r, 61);
        r.bridge.run_condition_pass().await;
        assert_eq!(endings(&r).await.len(), 1);

        // git_ref from its first commit, and from an explicit `from`.
        r.probe.revs.lock().unwrap().insert("main".into(), "aaa".into());
        register(&r, "ref", json!({"kind": "git_ref", "repo_path": r.repo, "ref": "main"}), &deadline, Some(30), true).await.unwrap();
        register(&r, "from", json!({"kind": "git_ref", "repo_path": r.repo, "ref": "main", "from": "zzz"}), &deadline, Some(30), true).await.unwrap();
        r.bridge.run_condition_pass().await;
        let ended = endings(&r).await;
        assert_eq!(ended.iter().map(|e| e.session_id.as_str()).collect::<Vec<_>>(), ["condition:ci", "condition:from"], "an explicit from differs at once");
        assert!(ended[1].detail.as_deref().unwrap().ends_with("moved: zzz -> aaa"));
        r.probe.revs.lock().unwrap().insert("main".into(), "bbb".into());
        shift(&r, 31);
        r.bridge.run_condition_pass().await;
        let moved = endings(&r).await.into_iter().find(|e| e.session_id == "condition:ref").expect("moved");
        assert!(moved.detail.as_deref().unwrap().ends_with("moved: aaa -> bbb"), "{moved:?}");

        // path: exists / gone / changed.
        let (file, kept) = (under(&r, "nowhere/report.md"), under(&r, "nowhere/kept"));
        register(&r, "exists", json!({"kind": "path", "path": &file, "until": "exists"}), &deadline, Some(30), true).await.unwrap();
        r.probe.stats.lock().unwrap().insert(kept.clone(), Stat { exists: true, size: Some(4), mtime_ns: Some(1) });
        register(&r, "gone", json!({"kind": "path", "path": &kept, "until": "gone"}), &deadline, Some(30), true).await.unwrap();
        register(&r, "changed", json!({"kind": "path", "path": &kept, "until": "changed"}), &deadline, Some(30), true).await.unwrap();
        shift(&r, 31);
        r.bridge.run_condition_pass().await;
        assert!(!endings(&r).await.iter().any(|e| ["condition:exists", "condition:gone", "condition:changed"].contains(&e.session_id.as_str())));
        r.probe.stats.lock().unwrap().insert(file.clone(), Stat { exists: true, size: Some(10), mtime_ns: Some(2) });
        r.probe.stats.lock().unwrap().insert(kept.clone(), Stat { exists: true, size: Some(5), mtime_ns: Some(3) });
        shift(&r, 31);
        r.bridge.run_condition_pass().await;
        let ended = endings(&r).await;
        let detail = |s: &str| ended.iter().find(|e| e.session_id == s).and_then(|e| e.detail.clone());
        assert_eq!(detail("condition:exists").as_deref(), Some(format!("{file} exists").as_str()));
        assert_eq!(detail("condition:changed").as_deref(), Some(format!("{kept} changed (size 5 bytes)").as_str()));
        assert_eq!(detail("condition:gone"), None, "still there");
        r.probe.stats.lock().unwrap().remove(&kept);
        shift(&r, 31);
        r.bridge.run_condition_pass().await;
        assert_eq!(endings(&r).await.iter().find(|e| e.session_id == "condition:gone").and_then(|e| e.detail.clone()).as_deref(), Some(format!("{kept} is gone").as_str()));
    }

    /// A disk watch is met once less than its figure is free, waits while just
    /// that much is, and an expiry says what was free at the last look.
    #[tokio::test]
    async fn a_disk_watch_is_met_when_the_free_space_falls_under_its_figure() {
        let r = rig().await;
        let disk = |gib: u64| json!({"kind": "disk", "path": r.repo, "below_gib": gib});
        assert!(register(&r, "disk", disk(25), &ahead(&r, 3600), None, true).await.unwrap_err().to_string().contains("could not be read"));
        *r.probe.free.lock().unwrap() = Some(25 * GIB);
        assert!(register(&r, "disk", disk(0), &ahead(&r, 3600), None, true).await.unwrap_err().to_string().contains("below_gib"));
        register(&r, "disk", disk(25), &ahead(&r, 3600), Some(30), true).await.unwrap();
        register(&r, "short", disk(10), &ahead(&r, 60), Some(30), true).await.unwrap();
        r.bridge.run_condition_pass().await;
        assert!(endings(&r).await.is_empty(), "25 GiB free is not under 25");
        *r.probe.free.lock().unwrap() = Some(25 * GIB - GIB / 5);
        shift(&r, 31);
        r.bridge.run_condition_pass().await;
        let ended = endings(&r).await;
        assert_eq!(ended.len(), 1, "{ended:#?}");
        assert_eq!(ended[0].detail.as_deref(), Some(format!("24.8 GiB free on the volume of {}, below 25 GiB", r.repo).as_str()));
        shift(&r, 31);
        r.bridge.run_condition_pass().await;
        let expired = endings(&r).await.into_iter().find(|e| e.session_id == "condition:short").expect("expired");
        assert_eq!(expired.kind, "condition_expired");
        assert!(expired.detail.as_deref().unwrap().ends_with("24.8 GiB free"), "{expired:?}");
        // The host's own read answers for a folder that is there.
        assert!(HostProbe.free_disk(Path::new(&r.repo)).await.unwrap() > 0);
        assert!(HostProbe.free_disk(Path::new(&under(&r, "nowhere"))).await.is_err());
    }

    /// Less than its figure is free when a disk watch is made: it ends there,
    /// with its one event, also when its deadline comes before the next check.
    #[tokio::test]
    async fn a_disk_watch_that_starts_under_its_figure_ends_at_once() {
        let r = rig().await;
        *r.probe.free.lock().unwrap() = Some(20 * GIB);
        let disk = json!({"kind": "disk", "path": r.repo, "below_gib": 25});
        let made = register(&r, "disk", disk, &ahead(&r, 5), None, true).await.unwrap();
        assert_eq!(made.ended.as_deref(), Some("met"));
        assert_eq!(made.pending_since, made.ended_event, "its wake is owed");
        let first = made.ended_event.unwrap();
        *r.probe.free.lock().unwrap() = Some(90 * GIB);
        shift(&r, 6);
        r.bridge.run_condition_pass().await;
        let ended = endings(&r).await;
        assert_eq!(ended.iter().map(|e| (e.kind.as_str(), Some(e.id))).collect::<Vec<_>>(), [("condition_met", Some(first))]);
        let words = format!("20.0 GiB free on the volume of {}, below 25 GiB", r.repo);
        assert_eq!(ended[0].detail.as_deref(), Some(words.as_str()));
        // A repeat goes by the first reading, not by its own.
        let deadline = ahead(&r, 600);
        let ask = || register(&r, "enough", json!({"kind": "disk", "path": r.repo, "below_gib": 25}), &deadline, None, true);
        assert!(ask().await.unwrap().ended.is_none());
        *r.probe.free.lock().unwrap() = Some(20 * GIB);
        assert!(ask().await.unwrap().ended.is_none(), "the next check ends it");
        *r.probe.free.lock().unwrap() = Some(90 * GIB);
        r.storage.delete_control_watch(r.actor.participant_id, "enough").await.unwrap();
        // The pass finds it as it was stored, before its end was written: the
        // space is back and the deadline over, and it was met all the same.
        sqlx::query("UPDATE control_watches SET next_check_at = deadline, ended = NULL, ended_event = NULL, pending_since = NULL, pending_kind = NULL, woke_for = NULL, wake_delivered_at = NULL")
            .execute(r.storage.pool()).await.unwrap();
        r.bridge.run_condition_pass().await;
        let again = endings(&r).await;
        assert_eq!(again.len(), 2);
        assert!(again.iter().all(|e| e.kind == "condition_met" && e.detail.as_deref() == Some(words.as_str())), "{again:?}");
    }

    /// A process watch is met when its pid is gone or runs another process;
    /// a time watch when its instant comes.
    #[tokio::test]
    async fn a_process_ends_by_exit_or_pid_reuse_and_a_time_by_its_instant() {
        let r = rig().await;
        let deadline = ahead(&r, 3600);
        let at = ahead(&r, 120);
        let t = register(&r, "t", json!({"kind": "time", "at": at}), &deadline, None, true).await.unwrap();
        assert_eq!(t.next_check_at.as_deref(), Some(at.as_str()), "a time watch looks at its instant");
        r.probe.procs.lock().unwrap().insert(41, Some("100.1".into()));
        r.probe.procs.lock().unwrap().insert(42, Some("200.2".into()));
        if !cfg!(unix) {
            assert!(register(&r, "p41", json!({"kind": "process", "pid": 41}), &deadline, Some(30), true).await.unwrap_err().to_string().contains("unavailable on this platform"));
            shift(&r, 31);
        } else {
            let p = register(&r, "p41", json!({"kind": "process", "pid": 41}), &deadline, Some(30), true).await.unwrap();
            assert!(p.next_check_at.unwrap() > stamp(r.bridge.condition_now()), "alive now: the first look is one interval away");
            register(&r, "p42", json!({"kind": "process", "pid": 42}), &deadline, Some(30), true).await.unwrap();
            assert!(register(&r, "dead", json!({"kind": "process", "pid": 43}), &deadline, Some(30), true).await.unwrap_err().to_string().contains("not running"));
            r.probe.procs.lock().unwrap().insert(41, None);
            r.probe.procs.lock().unwrap().insert(42, Some("300.3".into()));
            shift(&r, 31);
            r.bridge.run_condition_pass().await;
            let ended = endings(&r).await;
            assert_eq!(ended.iter().map(|e| (e.session_id.clone(), e.detail.clone().unwrap())).collect::<Vec<_>>(), [
                ("condition:p41".to_string(), "process 41 has ended".to_string()),
                ("condition:p42".to_string(), "process 42 has ended; the pid now runs another process".to_string()),
            ]);
        }
        shift(&r, 90);
        r.bridge.run_condition_pass().await;
        let time = endings(&r).await.into_iter().find(|e| e.session_id == "condition:t").expect("the time came");
        assert_eq!(time.kind, "condition_met");
        assert!(time.detail.unwrap().starts_with(&format!("the time {at} came")));
    }

    /// The deadline: a time watch whose instant IS the deadline, seen late
    /// (after a restart), is met; another kind past its deadline is expired
    /// without a probe; a check never waits past the deadline.
    #[tokio::test]
    async fn a_late_time_is_met_and_a_late_probe_is_expired_without_running() {
        let r = rig().await;
        let deadline = ahead(&r, 600);
        register(&r, "t", json!({"kind": "time", "at": deadline}), &deadline, None, true).await.unwrap();
        *r.probe.ci.lock().unwrap() = Some(ci_over(vec![]));
        let ci = register(&r, "ci", json!({"kind": "ci_run", "repo_path": r.repo, "run_id": 9}), &deadline, Some(3600), true).await.unwrap();
        assert_eq!(ci.every_secs, Some(3600));
        // The first look is due now, then never later than the deadline.
        *r.probe.ci.lock().unwrap() = None;
        r.bridge.run_condition_pass().await;
        assert_eq!(watch(&r, "ci").await.unwrap().next_check_at.as_deref(), Some(deadline.as_str()), "rescheduled to the deadline, not an hour on");
        *r.probe.ci.lock().unwrap() = Some(ci_over(vec![]));
        shift(&r, 900);
        let calls = r.probe.calls.load(Ordering::SeqCst);
        r.bridge.run_condition_pass().await;
        assert_eq!(r.probe.calls.load(Ordering::SeqCst), calls, "no probe after the deadline");
        let ended = endings(&r).await;
        let kind = |s: &str| ended.iter().find(|e| e.session_id == s).map(|e| e.kind.clone());
        assert_eq!(kind("condition:t").as_deref(), Some("condition_met"), "at == deadline, seen late: met");
        assert_eq!(kind("condition:ci").as_deref(), Some("condition_expired"), "a late positive probe proves nothing: expired");
        assert!(ended.iter().find(|e| e.session_id == "condition:ci").unwrap().detail.as_deref().unwrap().starts_with(&format!("the deadline {deadline} passed")));
    }

    /// Probe errors: retried at every_secs; three in a row end the watch
    /// `failed` with the count and the last line; an answering probe resets
    /// the count; an error streak that reaches the deadline is expired.
    #[tokio::test]
    async fn three_probe_errors_in_a_row_fail_a_watch_and_an_answer_resets_the_count() {
        let r = rig().await;
        let deadline = ahead(&r, 3600);
        r.probe.revs.lock().unwrap().insert("main".into(), "aaa".into());
        // Two errors, then met → met.
        register(&r, "two", json!({"kind": "git_ref", "repo_path": r.repo, "ref": "main"}), &deadline, Some(30), true).await.unwrap();
        for n in 1..=2 {
            r.probe.errors.lock().unwrap().push_back(format!("network blip {n}\nmore"));
            r.bridge.run_condition_pass().await;
            assert_eq!(watch(&r, "two").await.unwrap().probe_errors, n);
            shift(&r, 31);
        }
        r.probe.revs.lock().unwrap().insert("main".into(), "bbb".into());
        r.bridge.run_condition_pass().await;
        assert_eq!(endings(&r).await.last().map(|e| e.kind.clone()).as_deref(), Some("condition_met"));
        // Two errors, an answer that leaves it pending, two more errors → still pending, count 2.
        register(&r, "reset", json!({"kind": "git_ref", "repo_path": r.repo, "ref": "main"}), &deadline, Some(30), true).await.unwrap();
        let pass = |errs: usize| {
            let r = &r;
            async move {
                for _ in 0..errs {
                    r.probe.errors.lock().unwrap().push_back("blip".into());
                }
                r.bridge.run_condition_pass().await;
                shift(r, 31);
            }
        };
        pass(1).await;
        pass(1).await;
        assert_eq!(watch(&r, "reset").await.unwrap().probe_errors, 2);
        pass(0).await;
        assert_eq!(watch(&r, "reset").await.unwrap().probe_errors, 0, "an answer resets the count");
        pass(1).await;
        pass(1).await;
        let w = watch(&r, "reset").await.unwrap();
        assert_eq!((w.probe_errors, w.ended), (2, None), "two since the reset: still pending");
        // A third in a row → failed, with the count and the last line.
        r.probe.errors.lock().unwrap().push_back("gh: HTTP 502\nbody".into());
        r.bridge.run_condition_pass().await;
        let failed = endings(&r).await.into_iter().find(|e| e.session_id == "condition:reset").unwrap();
        assert_eq!((failed.kind.as_str(), failed.detail.as_deref()), ("condition_failed", Some("3 consecutive probe errors; last: gh: HTTP 502")));
        // An error streak that reaches the deadline is expired.
        let near = ahead(&r, 60);
        register(&r, "streak", json!({"kind": "git_ref", "repo_path": r.repo, "ref": "main"}), &near, Some(30), true).await.unwrap();
        r.probe.errors.lock().unwrap().push_back("blip".into());
        r.bridge.run_condition_pass().await;
        r.probe.errors.lock().unwrap().push_back("blip".into());
        shift(&r, 31);
        r.bridge.run_condition_pass().await;
        shift(&r, 60);
        r.bridge.run_condition_pass().await;
        assert_eq!(endings(&r).await.into_iter().find(|e| e.session_id == "condition:streak").map(|e| e.kind).as_deref(), Some("condition_expired"));
    }

    /// How long until the host looks at a watch again, in seconds.
    async fn next_look(r: &Rig, request_id: &str) -> i64 {
        let next = watch(r, request_id).await.unwrap().next_check_at.unwrap();
        let next = chrono::DateTime::parse_from_rfc3339(&next).unwrap().with_timezone(&chrono::Utc);
        // The stamp was cut to the millisecond a moment ago.
        (next - r.bridge.condition_now()).num_milliseconds().saturating_add(900) / 1000
    }

    async fn blind(r: &Rig, request_id: &str) -> Option<Blind> {
        let base = watch(r, request_id).await.unwrap().condition_base.unwrap();
        serde_json::from_value::<Baseline>(base).unwrap().blind
    }

    /// Feedback #269: an outage does not end a watch. It looks less often
    /// meanwhile, says since when it reads nothing, and is met by the first
    /// answer that shows the condition; after an answer that does not, it is
    /// back at its own pace.
    #[tokio::test]
    async fn a_watch_outlives_an_outage_and_is_met_after_it() {
        let r = rig().await;
        r.probe.revs.lock().unwrap().insert("main".into(), "aaa".into());
        register(&r, "ref", json!({"kind": "git_ref", "repo_path": r.repo, "ref": "main"}), &ahead(&r, 6 * 3600), Some(30), true).await.unwrap();
        *r.probe.away.lock().unwrap() = Some("gh run view failed: error connecting to api.github.com".into());
        let mut since = None;
        for (n, pace) in [60, 120, 300, 300, 300, 300, 300, 300, 300, 300].into_iter().enumerate() {
            r.bridge.run_condition_pass().await;
            let w = watch(&r, "ref").await.unwrap();
            assert_eq!((w.ended.as_deref(), w.probe_errors), (None, 0), "error {}", n + 1);
            assert_eq!(next_look(&r, "ref").await, pace, "after error {}", n + 1);
            let now = blind(&r, "ref").await.unwrap();
            assert_eq!((now.error.as_str(), now.healing), ("gh run view failed: error connecting to api.github.com", n as i64 + 1));
            assert_eq!(since.get_or_insert_with(|| now.since.clone()), &now.since, "since the first of them");
            shift(&r, pace + 1);
        }
        // An answer that ends nothing: its own pace again, and no longer blind.
        *r.probe.away.lock().unwrap() = None;
        r.bridge.run_condition_pass().await;
        assert_eq!((next_look(&r, "ref").await, blind(&r, "ref").await), (30, None));
        // Another outage starts at the first step; the condition came meanwhile.
        *r.probe.away.lock().unwrap() = Some("no network".into());
        shift(&r, 31);
        r.bridge.run_condition_pass().await;
        assert_eq!(next_look(&r, "ref").await, 60);
        *r.probe.away.lock().unwrap() = None;
        r.probe.revs.lock().unwrap().insert("main".into(), "bbb".into());
        shift(&r, 61);
        r.bridge.run_condition_pass().await;
        assert_eq!(endings(&r).await.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), ["condition_met"]);
    }

    /// The deadline ends a blind watch, once, and its event says that nothing
    /// is known. The watch's own interval is kept when it is the longer one.
    #[tokio::test]
    async fn an_outage_until_the_deadline_expires_a_watch_and_says_it_was_blind() {
        let r = rig().await;
        r.probe.revs.lock().unwrap().insert("main".into(), "aaa".into());
        register(&r, "ref", json!({"kind": "git_ref", "repo_path": r.repo, "ref": "main"}), &ahead(&r, 1500), Some(600), true).await.unwrap();
        *r.probe.away.lock().unwrap() = Some("gh run view failed: HTTP 503: down".into());
        r.bridge.run_condition_pass().await;
        assert_eq!(next_look(&r, "ref").await, 600);
        let since = blind(&r, "ref").await.unwrap().since;
        for _ in 0..4 {
            shift(&r, 601);
            r.bridge.run_condition_pass().await;
        }
        let ended = endings(&r).await;
        assert_eq!(ended.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), ["condition_expired"]);
        let detail = ended[0].detail.as_deref().unwrap();
        assert!(detail.ends_with(&format!("; nothing could be read since {since}, so whether it came is not known; the last error: gh run view failed: HTTP 503: down")), "{detail}");
    }

    /// However long the last look's words and the error are, the event of a
    /// watch that expired blind says that nothing is known.
    #[tokio::test]
    async fn an_expiry_keeps_room_to_say_that_it_was_blind() {
        for (saw, error) in [("word ".repeat(400), "down".to_string()), ("not yet".to_string(), "down ".repeat(400)), ("word ".repeat(400), "down ".repeat(400))] {
            let r = rig().await;
            r.probe.revs.lock().unwrap().insert("main".into(), "aaa".into());
            register(&r, "ref", json!({"kind": "git_ref", "repo_path": r.repo, "ref": "main"}), &ahead(&r, 300), None, true).await.unwrap();
            let stored = watch(&r, "ref").await.unwrap();
            let mut base: Baseline = serde_json::from_value(stored.condition_base.unwrap()).unwrap();
            base.last = Some(LastLook { at: stamp(r.bridge.condition_now()), saw: cut(&saw) });
            r.storage.reschedule_condition_watch(stored.id, &stored.next_check_at.unwrap(), 0, Some(&serde_json::to_string(&base).unwrap())).await.unwrap();
            *r.probe.away.lock().unwrap() = Some(format!("gh run view failed: HTTP 503: {error}"));
            r.bridge.run_condition_pass().await;
            let since = blind(&r, "ref").await.unwrap().since;
            shift(&r, 301);
            r.bridge.run_condition_pass().await;
            let ended = endings(&r).await;
            let detail = ended[0].detail.as_deref().unwrap();
            assert!(detail.len() <= DETAIL_BYTES, "{} bytes", detail.len());
            assert!(detail.starts_with("the deadline ") && detail.contains(&format!("; nothing could be read since {since}, so whether it came is not known; the last error: gh run view failed: HTTP 503: down")), "{detail}");
        }
    }

    /// Three errors in a row that cannot heal still end a watch, and one that
    /// can between them starts their count anew.
    #[tokio::test]
    async fn an_error_that_can_heal_does_not_count_toward_the_three() {
        let r = rig().await;
        r.probe.revs.lock().unwrap().insert("main".into(), "aaa".into());
        register(&r, "ref", json!({"kind": "git_ref", "repo_path": r.repo, "ref": "main"}), &ahead(&r, 3600), Some(30), true).await.unwrap();
        let gone = |r: &Rig| r.probe.errors.lock().unwrap().push_back("HTTP 404: Not Found".into());
        for n in 1..=2 {
            gone(&r);
            r.bridge.run_condition_pass().await;
            assert_eq!((watch(&r, "ref").await.unwrap().probe_errors, next_look(&r, "ref").await), (n, 30));
            shift(&r, 31);
        }
        *r.probe.away.lock().unwrap() = Some("no network".into());
        r.bridge.run_condition_pass().await;
        assert_eq!(watch(&r, "ref").await.unwrap().probe_errors, 0);
        *r.probe.away.lock().unwrap() = None;
        for n in 1..=3 {
            shift(&r, 61);
            gone(&r);
            r.bridge.run_condition_pass().await;
            assert_eq!(endings(&r).await.len(), usize::from(n == 3), "error {n} of its kind");
        }
        let ended = endings(&r).await;
        assert_eq!((ended[0].kind.as_str(), ended[0].detail.as_deref()), ("condition_failed", Some("3 consecutive probe errors; last: HTTP 404: Not Found")));
    }

    #[test]
    fn ghs_words_say_whether_github_was_out_of_reach() {
        for line in [
            // Read from gh with nothing to connect to, December 25, 2026.
            r#"failed to get run: Get "https://api.github.com/repos/o/r/actions/runs/1?exclude_pull_requests=true": proxyconnect tcp: dial tcp 127.0.0.1:9: connect: connection refused"#,
            "error connecting to api.github.com",
            r#"Get "https://api.github.com/repos/o/r": dial tcp: lookup api.github.com: no such host"#,
            r#"Get "https://api.github.com/repos/o/r": dial tcp 140.82.121.6:443: i/o timeout"#,
            r#"Get "https://api.github.com/repos/o/r": dial tcp 140.82.121.6:443: connect: network is unreachable"#,
            r#"Get "https://api.github.com/repos/o/r": net/http: TLS handshake timeout"#,
            r#"Get "https://api.github.com/repos/o/r": read tcp 10.0.0.2:5->140.82.121.6:443: read: connection reset by peer"#,
            r#"Get "https://api.github.com/repos/o/r": EOF"#,
            "failed to get run: HTTP 502: Bad Gateway (https://api.github.com/repos/o/r)",
            "failed to get run: HTTP 503",
            "HTTP 403: API rate limit exceeded for user ID 1. (https://api.github.com/repos/o/r)",
            "HTTP 429: Too Many Requests",
        ] {
            let e = gh_failure("gh run view", &format!("{line}\nmore")).context("around it");
            assert!(can_heal(&e), "{line}");
            assert_eq!(format!("{e:#}"), format!("around it: gh run view failed: {line}"));
        }
        for line in [
            "failed to get run: HTTP 404: Not Found (https://api.github.com/repos/o/r/actions/runs/1)",
            "HTTP 401: Bad credentials (https://api.github.com/repos/o/r)",
            "HTTP 403: Resource not accessible by personal access token",
            "To get started with GitHub CLI, please run:  gh auth login",
            "failed to get run: HTTP 404: Not Found (https://api.github.com/repos/o/http 5000)",
            "something nobody has seen",
            "",
        ] {
            assert!(!can_heal(&gh_failure("gh run view", line)), "{line}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_that_outlives_its_limit_can_heal() {
        let mut slow = crate::process::tokio_command("/bin/sleep");
        slow.arg("20");
        let e = crate::meeting::external::run_bounded(slow, 16, Duration::from_millis(50)).await.err().unwrap().context("gh run view");
        assert!(can_heal(&e));
        assert_eq!(format!("{e:#}"), "gh run view: it did not finish within 0 seconds");
        let missing = crate::process::tokio_command("/nowhere/to/be/found");
        let e = crate::meeting::external::run_bounded(missing, 16, Duration::from_secs(5)).await.err().unwrap();
        assert!(!can_heal(&e), "a program that is not there does not come back by itself");
    }

    /// One-shot: the ack that covers the ending removes the watch; unwatch
    /// removes one before its end and nothing is journaled; an ended watch
    /// writes nothing twice even when its end is attempted again.
    #[tokio::test]
    async fn an_ack_covering_the_end_removes_the_watch_and_unwatch_writes_nothing() {
        let mut r = rig().await;
        let deadline = ahead(&r, 3600);
        let at = ahead(&r, 60);
        let w = register(&r, "t", json!({"kind": "time", "at": at}), &deadline, None, true).await.unwrap();
        register(&r, "gone", json!({"kind": "time", "at": at}), &deadline, None, true).await.unwrap();
        assert!(r.bridge.control_watch_remove(&r.storage, &r.actor, "gone").await.unwrap());
        shift(&r, 61);
        r.bridge.run_condition_pass().await;
        let ended = endings(&r).await;
        assert_eq!(ended.len(), 1, "the unwatched one wrote nothing: {ended:#?}");
        // A second end of the same watch writes nothing.
        let again = NewControlEvent { session_id: "condition:t".into(), kind: "condition_met".into(), ..Default::default() };
        assert!(r.storage.end_condition_watch(w.id, "met", &again).await.unwrap().is_none());
        assert_eq!(endings(&r).await.len(), 1);
        host_wakes(&mut r.rx);
        let before = r.bridge.control_watch_ack(&r.storage, &r.actor, "t", ended[0].id - 1).await.unwrap();
        assert!(watch(&r, "t").await.is_some(), "an ack short of the end keeps it: {before:?}");
        let acked = r.bridge.control_watch_ack(&r.storage, &r.actor, "t", ended[0].id).await.unwrap();
        assert_eq!((acked.cursor, acked.ended_event), (ended[0].id, Some(ended[0].id)));
        assert!(watch(&r, "t").await.is_none(), "removed by the ack that covers its end");
        assert_eq!(endings(&r).await.len(), 1, "the journal row stays");
    }

    /// Registration refuses what it cannot check, and the cap counts event
    /// and condition watches together on new rows only.
    #[tokio::test]
    async fn registration_refusals_and_the_shared_cap() {
        let r = rig().await;
        let deadline = ahead(&r, 3600);
        let refused = |c: serde_json::Value, deadline: String, every: Option<u64>| {
            let r = &r;
            async move { register(r, "x", c, &deadline, every, true).await.unwrap_err().to_string() }
        };
        let ci = json!({"kind": "ci_run", "repo_path": r.repo, "run_id": 1});
        assert!(refused(ci.clone(), deadline.clone(), Some(30)).await.contains("every_secs must be 60–3600"));
        assert!(refused(json!({"kind": "path", "path": "/a", "until": "exists"}), deadline.clone(), Some(29)).await.contains("every_secs must be 30–3600"));
        assert!(refused(ci.clone(), ahead(&r, -1), None).await.contains("has passed"));
        assert!(refused(ci.clone(), ahead(&r, 48 * 3600 + 60), None).await.contains("more than 48 hours"));
        assert!(refused(json!({"kind": "path", "path": "relative/x", "until": "gone"}), deadline.clone(), None).await.contains("absolute"));
        assert!(refused(json!({"kind": "ci_run", "repo_path": "relative", "run_id": 1}), deadline.clone(), None).await.contains("absolute"));
        assert!(refused(json!({"kind": "git_ref", "repo_path": r.repo, "ref": "--output=/tmp/x"}), deadline.clone(), None).await.contains("not start with '-'"));
        assert!(refused(json!({"kind": "git_ref", "repo_path": r.repo, "ref": "nope"}), deadline.clone(), None).await.contains("does not resolve"));
        assert!(refused(json!({"kind": "time", "at": ahead(&r, 7200)}), deadline.clone(), None).await.contains("at or before the deadline"));
        assert!(refused(json!({"kind": "time", "at": ahead(&r, -5)}), deadline.clone(), None).await.contains("has passed"));
        assert!(serde_json::from_value::<Condition>(json!({"kind": "time", "at": deadline, "command": "rm"})).is_err(), "no unknown field");
        assert!(r.storage.control_watches_for(r.actor.participant_id).await.unwrap().is_empty(), "nothing created by a refusal");
        // A retry is answered; a changed condition under the id is refused.
        let at = ahead(&r, 60);
        let first = register(&r, "t", json!({"kind": "time", "at": at}), &deadline, None, true).await.unwrap();
        let retry = register(&r, "t", json!({"kind": "time", "at": at}), &deadline, None, false).await.unwrap();
        assert_eq!((retry.id, retry.wake), (first.id, false), "a retry, its wake following it");
        assert!(register(&r, "t", json!({"kind": "time", "at": ahead(&r, 90)}), &deadline, None, true).await.unwrap_err().to_string().contains("another condition"));
        assert!(r.bridge.control_watch_upsert(&r.storage, &r.actor, "t", None, None, true).await.unwrap_err().to_string().contains("is a condition watch"));
        r.bridge.control_watch_upsert(&r.storage, &r.actor, "e", Some(vec!["t".into()]), None, true).await.unwrap();
        assert!(register(&r, "e", json!({"kind": "time", "at": at}), &deadline, None, true).await.unwrap_err().to_string().contains("is an event watch"));
        // Fill to eight: two above, six more of both kinds.
        for n in 0..3 {
            register(&r, &format!("c{n}"), json!({"kind": "time", "at": at}), &deadline, None, true).await.unwrap();
            r.bridge.control_watch_upsert(&r.storage, &r.actor, &format!("e{n}"), Some(vec!["t".into()]), None, false).await.unwrap();
        }
        assert_eq!(r.storage.control_watches_for(r.actor.participant_id).await.unwrap().len(), 8);
        assert!(register(&r, "ninth", json!({"kind": "time", "at": at}), &deadline, None, true).await.unwrap_err().to_string().contains("at most 8"));
        assert!(r.bridge.control_watch_upsert(&r.storage, &r.actor, "ninth", None, None, true).await.unwrap_err().to_string().contains("at most 8"));
        // At capacity, a retry or an update of one of the eight passes.
        register(&r, "c0", json!({"kind": "time", "at": at}), &deadline, None, true).await.unwrap();
        r.bridge.control_watch_upsert(&r.storage, &r.actor, "e0", Some(vec!["t".into()]), Some(vec!["message".into()]), true).await.unwrap();
    }

    /// Two controllers sharing a request id never cross; an event watch never
    /// matches a condition's end; only the owner reads it through `events`
    /// and `audit`.
    #[tokio::test]
    async fn a_conditions_end_is_its_owners_alone() {
        let mut r = rig().await;
        let deadline = ahead(&r, 3600);
        let other = r.storage.controller_actor("d", "hands").await.unwrap();
        let at = ahead(&r, 60);
        let mine = register(&r, "same", json!({"kind": "time", "at": at}), &deadline, None, true).await.unwrap();
        let theirs = r
            .bridge
            .control_condition_watch_upsert(&r.storage, &other, "same", Condition::Time { at: ahead(&r, 600) }, Some(deadline.clone()), None, true, None, None)
            .await
            .unwrap();
        // An every-session watch of the other controller with every kind it may name.
        let kinds: Vec<String> = crate::storage::WATCHABLE_KINDS.iter().map(|k| k.to_string()).collect();
        r.bridge.control_watch_upsert(&r.storage, &other, "all", None, Some(kinds), false).await.unwrap();
        shift(&r, 61);
        r.bridge.run_condition_pass().await;
        let ended = endings(&r).await;
        assert_eq!(ended.len(), 1);
        assert_eq!(watch(&r, "same").await.unwrap().pending_since, Some(ended[0].id));
        let theirs = r.storage.control_watch_by_id(theirs.id).await.unwrap().unwrap();
        assert_eq!((theirs.pending_since, theirs.ended), (None, None), "the other controller's same id is not armed by it");
        assert_eq!(r.storage.control_watch(other.participant_id, "all").await.unwrap().unwrap().pending_since, None, "no event watch matches it");
        assert!(!host_wakes(&mut r.rx).is_empty());
        assert!(super::super::application_control::condition_row_visible(&ended[0], &r.actor));
        assert!(!super::super::application_control::condition_row_visible(&ended[0], &other), "events hides it from another controller");
        let _ = mine;
        // The audit: the ending's row is withheld from another controller.
        let audit = r.storage.control_audit_page(None, None).await.unwrap();
        let row = audit.iter().find(|a| a.operation == "condition_met").expect("the ending's audit row");
        assert!(row.detail.as_deref().unwrap().contains("\"request_id\":\"same\""));
        let shown = super::super::application_control::audit_rows_shown(audit, &other);
        let row = shown.iter().find(|a| a["operation"] == "condition_met").unwrap();
        assert_eq!((row["detail"].clone(), row["detail_withheld"].is_string()), (serde_json::Value::Null, true));
        let shown = super::super::application_control::audit_rows_shown(r.storage.control_audit_page(None, None).await.unwrap(), &r.actor);
        assert!(shown.iter().find(|a| a["operation"] == "condition_met").unwrap()["detail"].is_string(), "the owner reads it");
    }

    /// The wake gap does not hold a condition watch's one wake: it has never
    /// woken.
    #[tokio::test]
    async fn the_wake_gap_does_not_delay_a_conditions_one_wake() {
        let mut r = rig().await;
        r.bridge.watch_min_gap_secs.store(60, Ordering::Relaxed);
        let deadline = ahead(&r, 3600);
        register(&r, "t", json!({"kind": "time", "at": ahead(&r, 60)}), &deadline, None, true).await.unwrap();
        shift(&r, 61);
        r.bridge.run_condition_pass().await;
        assert_eq!(host_wakes(&mut r.rx).len(), 1);
    }

    /// `hold_for` (B3.2): the halt is its watch's alone to release while that
    /// watch can wake; another watch's event waits, pending and unclaimed. A
    /// newer halt held for the same watch keeps the hold; a plain newer halt,
    /// an unwatch of the holder or its `wake: false` ends it. The declaration
    /// refuses an unknown id (listing the caller's), a passive watch, and a
    /// holder that has delivered a wake it has not acknowledged — until the
    /// ack.
    #[tokio::test]
    async fn a_halt_held_for_one_watch_defers_every_other_until_the_hold_ends() {
        use super::super::control_watches::{FireOutcome, WatchEngine};
        let mut r = rig().await;
        let mut rx = std::mem::replace(&mut r.rx, tokio::sync::mpsc::channel(1).1);
        let r = r;
        let deadline = ahead(&r, 3600);
        let cond = register(&r, "ci", json!({"kind": "time", "at": ahead(&r, 600)}), &deadline, None, true).await.unwrap();
        let e = r.bridge.control_watch_upsert(&r.storage, &r.actor, "e", Some(vec!["t".into()]), Some(vec!["health".into()]), true).await.unwrap();
        r.bridge.control_watch_upsert(&r.storage, &r.actor, "quiet", Some(vec!["t".into()]), None, false).await.unwrap();
        let hold = |id: &'static str| {
            let r = &r;
            async move { r.bridge.halt_for_watch("c", "hands", format!("waiting on {id}"), id, None).await }
        };
        let err = hold("nope").await.unwrap_err().to_string();
        assert!(err.contains("no watch of yours is named nope") && err.contains("Your watches: ") && err.contains("ci") && err.contains("quiet"), "{err}");
        assert!(hold("quiet").await.unwrap_err().to_string().contains("wake false"));
        assert!(r.storage.session_halt_id("c").await.unwrap().is_none(), "a refusal declares nothing");
        let dead = || {
            let r = &r;
            async move {
                r.storage
                    .insert_control_event(&NewControlEvent { session_id: "t".into(), kind: "health".into(), agent: Some("eyes".into()), detail: Some("dead".into()), ..Default::default() })
                    .await
                    .unwrap()
            }
        };
        let woke = |id: i64| {
            let r = &r;
            async move { r.storage.control_watch_by_id(id).await.unwrap().unwrap().woke_for }
        };
        // Held: the event waits, pending and unclaimed; the halt stands.
        hold("ci").await.unwrap();
        let h1 = r.storage.session_halt_id("c").await.unwrap().expect("declared");
        assert_eq!(r.storage.session_halt_hold("c").await.unwrap(), Some((h1.clone(), cond.id)));
        let first = dead().await;
        r.bridge.retry_all_watches().await;
        let w = r.storage.control_watch_by_id(e.id).await.unwrap().unwrap();
        assert_eq!((w.pending_since, w.woke_for), (Some(first), None), "{w:?}");
        assert_eq!(WatchEngine::new().try_fire(&r.bridge, &r.storage, e.id).await, FireOutcome::Deferred("held for a watch"));
        assert_eq!(r.storage.session_halt_id("c").await.unwrap().as_deref(), Some(h1.as_str()));
        assert!(!r.storage.messages_for_session("c", None).await.unwrap().iter().any(|m| m.content.contains("watch e woke")), "no notice");
        // A newer halt held for the same watch: still held.
        hold("ci").await.unwrap();
        let h2 = r.storage.session_halt_id("c").await.unwrap().unwrap();
        assert_ne!(h1, h2);
        r.bridge.retry_all_watches().await;
        assert_eq!(woke(e.id).await, None, "held again");
        // A plain newer halt voids the hold: the event wakes.
        r.bridge.mark_awaiting_user("c".into(), "hands".into(), "AFK".into()).await;
        r.bridge.retry_all_watches().await;
        assert_eq!(woke(e.id).await, Some(first), "a plain halt is any watch's");
        host_wakes(&mut rx);
        let end = r.storage.max_control_event_id().await.unwrap();
        r.bridge.control_watch_ack(&r.storage, &r.actor, "e", end).await.unwrap();
        // The holder unwatched: the hold ends with it.
        hold("ci").await.unwrap();
        let second = dead().await;
        r.bridge.retry_all_watches().await;
        assert_ne!(woke(e.id).await, Some(second));
        assert!(r.bridge.control_watch_remove(&r.storage, &r.actor, "ci").await.unwrap());
        r.bridge.retry_all_watches().await;
        assert_eq!(woke(e.id).await, Some(second), "a gone holder holds nothing");
        host_wakes(&mut rx);
        let end = r.storage.max_control_event_id().await.unwrap();
        r.bridge.control_watch_ack(&r.storage, &r.actor, "e", end).await.unwrap();
        // The holder set to wake false: the hold ends.
        let at = ahead(&r, 600);
        register(&r, "ci2", json!({"kind": "time", "at": at}), &deadline, None, true).await.unwrap();
        hold("ci2").await.unwrap();
        let third = dead().await;
        r.bridge.retry_all_watches().await;
        assert_ne!(woke(e.id).await, Some(third));
        register(&r, "ci2", json!({"kind": "time", "at": at}), &deadline, None, false).await.unwrap();
        r.bridge.retry_all_watches().await;
        assert_eq!(woke(e.id).await, Some(third), "a holder that never wakes holds nothing");
        // A holder whose delivered wake is unacknowledged cannot hold: it
        // could never wake again. After its ack it can.
        let pending = host_wakes(&mut rx).into_iter().find(|(w, _)| *w == e.id).map(|(_, p)| p).expect("the wake");
        let w = r.storage.control_watch_by_id(e.id).await.unwrap().unwrap();
        let notice = r.storage.wake_notice_message_id(&w, pending).await.unwrap().expect("its notice");
        r.storage.commit_delivery(r.actor.participant_id, &[(notice, None)]).await.unwrap();
        r.bridge.watch_wake_consumed("c", e.id, pending).await;
        assert!(r.storage.control_watch_by_id(e.id).await.unwrap().unwrap().wake_delivered_at.is_some());
        let before = r.storage.session_halt_id("c").await.unwrap();
        assert!(hold("e").await.unwrap_err().to_string().contains("until you ack it"));
        assert_eq!(r.storage.session_halt_id("c").await.unwrap(), before, "the refusal left the slot as it was");
        let end = r.storage.max_control_event_id().await.unwrap();
        r.bridge.control_watch_ack(&r.storage, &r.actor, "e", end).await.unwrap();
        hold("e").await.unwrap();
        assert_eq!(r.storage.session_halt_hold("c").await.unwrap().map(|(_, w)| w), Some(e.id));
    }

    async fn control(r: &Rig, session: &str, request: serde_json::Value, proof: Option<&McpTokenProof>) -> Result<serde_json::Value> {
        let request: super::super::application_control::AppControlRequest = serde_json::from_value(request)?;
        r.bridge.app_control(session, "hands", request, proof).await.map(|reply| reply["result"].clone())
    }

    #[tokio::test]
    async fn inbox_marks_stay_private_after_the_condition_watch_is_gone() {
        let r = rig().await;
        let key = "private-condition";
        let w = register(&r, key, json!({"kind":"time","at":ahead(&r, 60)}), &ahead(&r, 3600), None, false).await.unwrap();
        let event = crate::storage::NewControlEvent {
            session_id: crate::storage::condition_event_session(key),
            ref_id: Some(crate::storage::condition_event_ref(w.id, w.participant_id)),
            kind: "condition_met".into(),
            source_session: Some("c".into()),
            source_slug: Some("hands".into()),
            ..Default::default()
        };
        let id = r.storage.end_condition_watch(w.id, "met", &event).await.unwrap().unwrap().id;
        let page = control(&r, "c", json!({"action":"inbox","ack":true}), r.proof.as_ref()).await.unwrap();
        assert_eq!(page["marks"][key], id);
        assert!(r.storage.control_watch_by_id(w.id).await.unwrap().is_none());
        for owner in ["c","d"] {
            let audit = control(&r, owner, json!({"action":"audit"}), None).await.unwrap();
            let row = audit["rows"].as_array().unwrap().iter().find(|a| a["operation"] == "inbox").unwrap();
            if owner == "c" {
                let detail: serde_json::Value = serde_json::from_str(row["detail"].as_str().unwrap()).unwrap();
                assert_eq!(detail["before"][key], w.cursor);
                assert_eq!(detail["after"][key], id);
            } else {
                assert!(row["detail"].is_null() && row["detail_withheld"].is_string(), "{row}");
                assert!(!audit.to_string().contains(key));
            }
        }
    }

    /// EYES `0b7789d9`: a registration refused before anything is saved
    /// keeps its words (a path, a ref, a probe's error) to its owner: the
    /// audit row is a condition watch's from its start, through the real
    /// facade, read by two controllers.
    #[tokio::test]
    async fn a_refused_registrations_audit_is_its_owners_alone() {
        let r = rig().await;
        let deadline = ahead(&r, 3600);
        let refused = control(&r, "c", json!({"action": "watch", "request_id": "secret", "deadline": deadline,
            "condition": {"kind": "git_ref", "repo_path": under(&r, "nowhere/client-repo"), "ref": "main"}}), r.proof.as_ref()).await;
        assert!(format!("{:#}", refused.unwrap_err()).contains("client-repo"), "the owner is told");
        let row = |rows: &serde_json::Value| rows["rows"].as_array().unwrap().iter().find(|a| a["operation"] == "watch").cloned().expect("the watch's audit row");
        let theirs = row(&control(&r, "d", json!({"action": "audit"}), None).await.unwrap());
        assert_eq!((theirs["outcome"].clone(), theirs["detail"].clone()), (json!("failed"), serde_json::Value::Null), "{theirs}");
        assert!(theirs["detail_withheld"].is_string());
        let mine = row(&control(&r, "c", json!({"action": "audit"}), None).await.unwrap());
        assert!(mine["detail"].as_str().unwrap().contains("client-repo"), "{mine}");
    }

    /// EYES `ad83fac4`: a grant revoked while the registration's read is in
    /// flight wins over the write — reread on the write's own connection.
    #[tokio::test]
    async fn a_grant_revoked_during_the_registrations_read_saves_nothing() {
        let r = rig().await;
        r.probe.revs.lock().unwrap().insert("main".into(), "aaa".into());
        let pool = r.storage.pool().clone();
        *r.probe.during.lock().unwrap() = Some(Arc::new(move || {
            let pool = pool.clone();
            Box::pin(async move {
                sqlx::query("UPDATE session_participants SET capabilities = '[]' WHERE session_id = 'c' AND slug = 'hands'").execute(&pool).await.unwrap();
            })
        }));
        let refused = control(&r, "c", json!({"action": "watch", "request_id": "ref", "deadline": ahead(&r, 3600),
            "condition": {"kind": "git_ref", "repo_path": r.repo, "ref": "main"}}), r.proof.as_ref()).await;
        assert!(refused.is_err(), "{refused:?}");
        assert!(watch(&r, "ref").await.is_none(), "nothing saved");
    }

    /// A `during` hook that moves the condition clock past any deadline
    /// while the probe is in flight.
    fn jump_during_probe(r: &Rig) {
        let bridge = Arc::downgrade(&r.bridge);
        *r.probe.during.lock().unwrap() = Some(Arc::new(move || {
            if let Some(b) = bridge.upgrade() {
                b.condition_clock_offset_secs.fetch_add(600, Ordering::SeqCst);
            }
            Box::pin(async {})
        }));
    }

    /// EYES `42a7f3b0`: the deadline bounds the observation, not only its
    /// start — a probe admitted before the deadline that answers met after
    /// it is expired.
    #[tokio::test]
    async fn a_met_read_after_the_deadline_is_expired() {
        let r = rig().await;
        r.probe.revs.lock().unwrap().insert("main".into(), "aaa".into());
        register(&r, "late", json!({"kind": "git_ref", "repo_path": r.repo, "ref": "main"}), &ahead(&r, 120), Some(30), true).await.unwrap();
        r.probe.revs.lock().unwrap().insert("main".into(), "bbb".into());
        shift(&r, 31);
        jump_during_probe(&r);
        let calls = r.probe.calls.load(Ordering::SeqCst);
        r.bridge.run_condition_pass().await;
        assert_eq!(r.probe.calls.load(Ordering::SeqCst), calls + 1, "the probe ran, admitted before the deadline");
        let ended = endings(&r).await;
        assert_eq!(ended.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), ["condition_expired"], "a met seen after the deadline proves nothing");
    }

    /// …and a third consecutive error read after the deadline is expired,
    /// not failed.
    #[tokio::test]
    async fn a_third_error_read_after_the_deadline_is_expired() {
        let r = rig().await;
        r.probe.revs.lock().unwrap().insert("main".into(), "aaa".into());
        register(&r, "errs", json!({"kind": "git_ref", "repo_path": r.repo, "ref": "main"}), &ahead(&r, 120), Some(30), true).await.unwrap();
        for _ in 0..2 {
            shift(&r, 31);
            r.probe.errors.lock().unwrap().push_back("blip".into());
            r.bridge.run_condition_pass().await;
        }
        assert_eq!(watch(&r, "errs").await.unwrap().probe_errors, 2, "two errors inside the deadline");
        shift(&r, 31);
        jump_during_probe(&r);
        r.probe.errors.lock().unwrap().push_back("blip".into());
        let calls = r.probe.calls.load(Ordering::SeqCst);
        r.bridge.run_condition_pass().await;
        assert_eq!(r.probe.calls.load(Ordering::SeqCst), calls + 1, "the third probe ran");
        let ended = endings(&r).await;
        assert_eq!(ended.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), ["condition_expired"]);
    }

    /// …and a probe still running when the deadline comes is cut there.
    #[tokio::test]
    async fn a_probe_still_running_at_the_deadline_is_expired() {
        let r = rig().await;
        r.probe.revs.lock().unwrap().insert("main".into(), "aaa".into());
        register(&r, "slow", json!({"kind": "git_ref", "repo_path": r.repo, "ref": "main"}), &ahead(&r, 120), Some(30), true).await.unwrap();
        r.probe.revs.lock().unwrap().insert("main".into(), "bbb".into());
        shift(&r, 118);
        *r.probe.during.lock().unwrap() = Some(Arc::new(|| Box::pin(tokio::time::sleep(std::time::Duration::from_secs(30)))));
        let began = std::time::Instant::now();
        r.bridge.run_condition_pass().await;
        assert!(began.elapsed() < std::time::Duration::from_secs(15), "cut at the deadline, not at the probe's end: {:?}", began.elapsed());
        let ended = endings(&r).await;
        assert_eq!(ended.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(), ["condition_expired"]);
    }

    /// A process watch whose deadline is nearer than `every_secs` looks
    /// first at the deadline (where process conditions are unavailable, the
    /// registration is refused).
    #[tokio::test]
    async fn a_process_watchs_first_look_keeps_to_its_deadline() {
        let r = rig().await;
        r.probe.procs.lock().unwrap().insert(7, Some("1.0".into()));
        let soon = ahead(&r, 60);
        let registered = register(&r, "p", json!({"kind": "process", "pid": 7}), &soon, Some(600), true).await;
        if cfg!(unix) {
            assert_eq!(registered.unwrap().next_check_at.as_deref(), Some(soon.as_str()));
        } else {
            assert!(registered.unwrap_err().to_string().contains("unavailable on this platform"));
        }
    }

    /// EYES `93f7ecb0` and the digest's hold: `since`'s default mark is a
    /// watch's cursor only for a session that watch covers — a wildcard
    /// watch skips controller sessions — and `held_for` is said only while
    /// the holder can still wake.
    #[tokio::test]
    async fn since_marks_only_what_a_watch_covers_and_names_a_live_hold() {
        use super::super::control_since::SinceFrom;
        let r = rig().await;
        for _ in 0..3 {
            r.storage.insert_control_event(&NewControlEvent { session_id: "d".into(), kind: "activity".into(), ..Default::default() }).await.unwrap();
        }
        // A wildcard watch registered after them: its cursor is past them.
        r.bridge.control_watch_upsert(&r.storage, &r.actor, "all", None, None, false).await.unwrap();
        let read = r.bridge.control_since(&r.storage, &r.actor, "d", SinceFrom::Default).await.unwrap();
        assert_eq!((read["mark"]["source"].clone(), read["events"]["activity"].clone()), (json!("last_100"), json!(3)), "d holds a controller: not the wildcard's");
        let read = r.bridge.control_since(&r.storage, &r.actor, "t", SinceFrom::Default).await.unwrap();
        assert_eq!(read["mark"]["source"], json!("watch:all"), "t is covered");
        let (at, deadline) = (ahead(&r, 600), ahead(&r, 3600));
        register(&r, "ci", json!({"kind": "time", "at": at}), &deadline, None, true).await.unwrap();
        r.bridge.halt_for_watch("c", "hands", "CI".into(), "ci", None).await.unwrap();
        let held_for = || async { r.bridge.control_since(&r.storage, &r.actor, "c", SinceFrom::Id(0)).await.unwrap()["halt"]["held_for"].clone() };
        assert_eq!(held_for().await, json!("ci"));
        // The holder stops waking (a retry of the same condition with wake
        // false): admission no longer honours the hold, and neither does since.
        assert!(!register(&r, "ci", json!({"kind": "time", "at": at}), &deadline, None, false).await.unwrap().wake);
        assert!(r.storage.session_halt("c").await.unwrap().is_some(), "the halt itself stands");
        assert_eq!(held_for().await, serde_json::Value::Null);
    }

    /// A pending condition watch survives a restart: a new bridge on the same
    /// database finds it at its first pass and checks it.
    #[tokio::test]
    async fn a_pending_condition_survives_a_restart_and_the_first_pass_checks_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("bot-hq.db");
        let storage = Storage::open(&db).await.unwrap();
        // The example pair, as the in-memory test database installs it.
        storage.install_role_preset().await.unwrap();
        sqlx::query("UPDATE roles SET archived = 1 WHERE slug = 'agent'").execute(storage.pool()).await.unwrap();
        let r = rig_on(storage, true).await;
        let deadline = ahead(&r, 3600);
        let at = ahead(&r, 60);
        let w = register(&r, "t", json!({"kind": "time", "at": at}), &deadline, None, true).await.unwrap();
        let offset = r.bridge.condition_clock_offset_secs.load(Ordering::SeqCst);
        drop(r);
        let mut r = rig_on(Storage::open(&db).await.unwrap(), false).await;
        r.bridge.condition_clock_offset_secs.store(offset + 61, Ordering::SeqCst);
        assert_eq!(watch(&r, "t").await.unwrap().id, w.id, "the row survived");
        r.bridge.run_condition_pass().await;
        assert_eq!(endings(&r).await.len(), 1, "checked at the first pass");
        assert_eq!(host_wakes(&mut r.rx).len(), 1);
        // Not yet delivered: the boot respawn counts a condition's pending end
        // as attention, so a dormant controller is started for it.
        assert_eq!(r.storage.sessions_with_pending_attention_watch().await.unwrap(), vec!["c".to_string()]);
    }
}
