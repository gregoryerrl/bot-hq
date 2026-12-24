//! Build an accepted commit while the current application continues to serve.
use super::record::{file_hash, open_regular, read_json, write_json, Owner, Record};
use crate::core::build_info::BuildManifest;
use crate::meeting::external::run_bounded;
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::future::Future;
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::{process::Command, sync::watch};

#[derive(Debug, Serialize, Deserialize)]
pub struct Artifact {
    pub sha256: String,
    pub manifest: BuildManifest,
}

struct Environment(Vec<(OsString, OsString)>);

impl Environment {
    fn collect(vars: impl IntoIterator<Item = (OsString, OsString)>) -> Self {
        Self(
            vars.into_iter()
                .filter(|(key, _)| {
                    key.to_str().is_some_and(|name| {
                        matches!(
                            name,
                            "PATH"
                                | "HOME"
                                | "USER"
                                | "LOGNAME"
                                | "SHELL"
                                | "TMPDIR"
                                | "LANG"
                                | "LC_ALL"
                                | "LC_CTYPE"
                                | "LC_COLLATE"
                                | "LC_MESSAGES"
                                | "LC_MONETARY"
                                | "LC_NUMERIC"
                                | "LC_TIME"
                                | "TERM"
                                | "CARGO_HOME"
                                | "RUSTUP_HOME"
                                | "RUSTUP_TOOLCHAIN"
                                | "NVM_DIR"
                                | "SDKROOT"
                                | "DEVELOPER_DIR"
                        )
                    })
                })
                .collect(),
        )
    }

    fn apply(&self, cmd: &mut Command) {
        cmd.env_clear().envs(self.0.iter().map(|(k, v)| (k, v)));
    }
}

struct BuildTree<'a> {
    env: Environment,
    repo: PathBuf,
    tree: PathBuf,
    target: PathBuf,
    commit: String,
    record: &'a Record,
}

/// A qualified build returns its cache for reuse, and so does a cancelled,
/// failed or refused one once its commands are confirmed gone
/// (`settle_unfinished`). An interrupted app, unconfirmed process cleanup or
/// a cache that shares the installed target leaves a uniquely named target
/// with its original record; subsequent builds cannot write into it.
struct CargoCache {
    root: PathBuf,
    name: String,
}

impl CargoCache {
    fn borrow(root: PathBuf, record: &Record) -> Result<Self> {
        private_dir(&root)?;
        let receipt = record.dir.join("cargo-cache.json");
        let (name, returned): (String, bool) = match fs::rename(root.join("ready.json"), &receipt) {
            Ok(()) => {
                File::open(&root)?.sync_all()?;
                File::open(&record.dir)?.sync_all()?;
                (read_json(&receipt)?, true)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let name = format!("target-{}", record.id);
                write_json(&receipt, &name, true)?;
                (name, false)
            }
            Err(e) => return Err(e.into()),
        };
        ensure!(
            name.starts_with("target-r")
                && name.len() < 110
                && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
            "invalid build cache record"
        );
        if returned {
            private_dir(&root.join(&name))?;
        } else {
            DirBuilder::new()
                .mode(0o700)
                .create(root.join(&name))
                .context("new build cache path is unavailable")?;
        }
        Ok(Self { root, name })
    }

    fn return_ready(&self) -> Result<()> {
        write_json(&self.root.join("ready.json"), &self.name, true)
    }
}

fn private_dir(path: &Path) -> Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            let m = path.symlink_metadata()?;
            ensure!(
                m.is_dir() && m.mode() & 0o022 == 0,
                "expected a private build directory"
            );
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

fn isolated_target(target: &Path, repo: &Path) -> Result<()> {
    for rel in ["", "release", "release/bot-hq"] {
        let path = if rel.is_empty() {
            target.to_owned()
        } else {
            target.join(rel)
        };
        let actual = match path.symlink_metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        ensure!(!actual.is_symlink(), "build output path is a symbolic link");
        match fs::metadata(repo.join("target").join(rel)) {
            Ok(m) => ensure!(
                m.dev() != actual.dev() || m.ino() != actual.ino(),
                "build output shares the installed target"
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

impl BuildTree<'_> {
    fn program(&self, program: impl AsRef<OsStr>, dir: &Path) -> Command {
        let mut cmd = crate::process::tokio_command(program);
        self.env.apply(&mut cmd);
        cmd.current_dir(dir)
            .env("CARGO_TARGET_DIR", &self.target)
            .env("CARGO_INCREMENTAL", "0");
        cmd
    }

    async fn git(
        &self,
        dir: &Path,
        args: &[&str],
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Vec<u8>> {
        let mut cmd = crate::meeting::history::git(dir);
        self.env.apply(&mut cmd);
        cmd.env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .arg("--no-replace-objects")
            .args(args);
        let out = tokio::select! {
            biased;
            _ = cancel.wait_for(|stop| *stop) => bail!("build cancelled"),
            out = run_bounded(cmd, 8 * 1024 * 1024, Duration::from_secs(90)) => out?,
        };
        ensure!(
            out.code == Some(0) && !out.truncated,
            "git {} failed while preparing the build (status {:?})",
            args[0],
            out.code
        );
        Ok(out.stdout)
    }

    async fn check_tree(&self, cancel: &mut watch::Receiver<bool>) -> Result<()> {
        let head = self
            .git(
                &self.tree,
                &["rev-parse", "--verify", "HEAD^{commit}"],
                cancel,
            )
            .await?;
        ensure!(
            std::str::from_utf8(&head)?.trim_end() == self.commit,
            "build tree moved from the accepted commit"
        );
        let status = self
            .git(
                &self.tree,
                &[
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                ],
                cancel,
            )
            .await?;
        ensure!(status.is_empty(), "build tree has changes");
        Ok(())
    }

    /// Run one build command, `name` in what is recorded if it fails.
    async fn logged(
        &self,
        name: &str,
        mut cmd: Command,
        log: &File,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<()> {
        ensure!(!*cancel.borrow(), "build cancelled");
        isolated_target(&self.target, &self.repo)?;
        // The group outlives an app that exits: announce it before it can
        // exist, then name it, so a later cleanup never mistakes a group it
        // cannot see for one that has ended.
        let marker = self.record.dir.join("build-group.json");
        write_json(&marker, &None::<super::procs::Process>, false)?;
        let child = match cmd
            .process_group(0)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?)
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                fs::remove_file(&marker)?;
                return Err(anyhow::Error::from(error).context(format!("start {name}")));
            }
        };
        if let Some(Ok(Some((leader, _)))) = child.id().map(super::procs::observe) {
            write_json(&marker, &Some(leader), false)?;
        }
        let status =
            crate::policy::command_run::wait_for_build(child, cancel, Duration::from_secs(7200))
                .await;
        // Only a confirmed drain unnames the group. After an error (a
        // cancellation, a deadline, cleanup unconfirmed) it stays named, and
        // a later cleanup reclaims nothing until a probe finds it gone.
        if status.is_ok() {
            fs::remove_file(&marker)?;
        }
        let status = status?;
        ensure!(
            status.success(),
            "{}{status}); see build.log",
            super::failure::failed(name)
        );
        Ok(())
    }

    async fn qualify<F, Fut>(
        &self,
        installed: &BuildManifest,
        cancel: &mut watch::Receiver<bool>,
        authorize: &F,
    ) -> Result<Artifact>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let output = self.target.join("release/bot-hq");
        let candidate = self.record.dir.join("candidate");
        let dest = candidate.clone();
        let sha256 = tokio::task::spawn_blocking(move || copy_executable(&output, &dest)).await??;
        let scratch = tempfile::tempdir_in(&self.record.dir)?;
        authorize().await?;
        let bytes = probe(
            &candidate,
            scratch.path(),
            &["build-info", "--json"],
            cancel,
        )
        .await?;
        let manifest: BuildManifest =
            serde_json::from_slice(&bytes).context("invalid candidate build information")?;
        ensure!(
            manifest.profile == "release" && manifest.commit.as_deref() == Some(&self.commit),
            "candidate did not report the exact accepted clean release commit"
        );
        // The schemas the candidate's source declared (the repository
        // check): the installed ones, or what its schema change leaves.
        let change = self.record.request()?.schema_change;
        let declared = change.as_ref().map_or(
            (installed.classic_migration, installed.planner_schema),
            super::repository::SchemaChange::after,
        );
        ensure!(
            (manifest.classic_migration, manifest.planner_schema) == declared,
            "candidate database schemas ({}, {}) differ from those its source declares ({}, {})",
            manifest.classic_migration,
            manifest.planner_schema,
            declared.0,
            declared.1
        );
        ensure!(
            change.is_none() || manifest.restart_protocol >= 2,
            "candidate changes a database schema but supports only restart protocol {}",
            manifest.restart_protocol
        );
        authorize().await?;
        probe(
            &candidate,
            scratch.path(),
            &["export-bindings", "bindings.ts"],
            cancel,
        )
        .await?;
        let expected = self
            .git(
                &self.tree,
                &[
                    "show",
                    "--no-textconv",
                    &format!("{}:frontend/src/lib/bindings.ts", self.commit),
                ],
                cancel,
            )
            .await?;
        let mut actual = Vec::new();
        open_regular(&scratch.path().join("bindings.ts"))?
            .take(expected.len() as u64 + 1)
            .read_to_end(&mut actual)?;
        ensure!(
            actual == expected,
            "candidate bindings differ from the accepted commit"
        );
        Ok(Artifact { sha256, manifest })
    }
}

pub(super) async fn probe(
    exe: &Path,
    scratch: &Path,
    args: &[&str],
    cancel: &mut watch::Receiver<bool>,
) -> Result<Vec<u8>> {
    // A candidate missing a CLI arm could fall through to GUI startup.
    // Give both probes disposable homes, including when they fail.
    use tokio::io::AsyncReadExt;
    const LIMIT: Duration = Duration::from_secs(30);
    ensure!(!*cancel.borrow(), "build cancelled");
    let mut cmd = crate::process::tokio_command(exe);
    cmd.env_clear()
        .current_dir(scratch)
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", scratch)
        .env("TMPDIR", scratch)
        .env("BOT_HQ_DATA_DIR", scratch.join("data"))
        .env("BOT_HQ_NO_STARTUP_DIALOG", "1")
        .args(args);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true);
    let mut child = spawn_unless_busy(|| cmd.spawn(), cancel).await?;
    let stdout = child
        .stdout
        .take()
        .context("candidate probe has no output pipe")?;
    let read = async move {
        let mut bytes = Vec::new();
        tokio::time::timeout(LIMIT, stdout.take(16385).read_to_end(&mut bytes)).await??;
        ensure!(
            bytes.len() <= 16384,
            "candidate probe exceeded its output budget"
        );
        Ok::<_, anyhow::Error>(bytes)
    };
    let (status, bytes) = tokio::join!(
        crate::policy::command_run::wait_for_build(child, cancel, LIMIT),
        read
    );
    ensure!(status?.success(), "candidate {} failed", args[0]);
    bytes
}

/// How many times a program refused as busy is started again, and the
/// pause before each: 2 s in all, beside the probe's own 30 s.
const BUSY_TRIES: u32 = 100;
const BUSY_PAUSE: Duration = Duration::from_millis(20);

/// Start a program the restart tool has just written. On Linux a child that
/// another thread of this process forked while the file was open for writing
/// holds a copy of that descriptor until it execs, and the file cannot be run
/// meanwhile (`ExecutableFileBusy`; feedback #207). Only that refusal is tried
/// again, at most [`BUSY_TRIES`] times, [`BUSY_PAUSE`] apart, and not once
/// the build is cancelled; every other answer is returned as it is. macOS
/// never gives that refusal.
async fn spawn_unless_busy<C>(
    mut spawn: impl FnMut() -> io::Result<C>,
    cancel: &watch::Receiver<bool>,
) -> Result<C> {
    let mut tries = 0;
    loop {
        match spawn() {
            Err(busy) if busy.kind() == io::ErrorKind::ExecutableFileBusy && tries < BUSY_TRIES => {
                tries += 1;
                tokio::time::sleep(BUSY_PAUSE).await;
                ensure!(!*cancel.borrow(), "build cancelled");
            }
            spawned => return Ok(spawned?),
        }
    }
}

/// Copy to a private file before executing or installing it. Shells and other
/// builds may reuse the original pathname after its build returns.
pub(super) fn copy_executable(src: &Path, dest: &Path) -> Result<String> {
    let parent = dest.parent().context("candidate has no directory")?;
    let mut input = open_regular(src)?;
    ensure!(
        input.metadata()?.mode() & 0o111 != 0,
        "build output is not executable"
    );
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    io::copy(&mut input, &mut tmp)?;
    tmp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o700))?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(dest)?;
    File::open(parent)?.sync_all()?;
    file_hash(dest)
}

pub async fn candidate<F, Fut>(
    owner: &Owner,
    record: &Record,
    installed: &BuildManifest,
    cancel: &mut watch::Receiver<bool>,
    authorize: F,
) -> Result<Artifact>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<()>>,
{
    build_with(
        owner,
        record,
        installed,
        cancel,
        &authorize,
        Environment::collect(std::env::vars_os()),
    )
    .await
}

async fn build_with<F, Fut>(
    owner: &Owner,
    record: &Record,
    installed: &BuildManifest,
    cancel: &mut watch::Receiver<bool>,
    authorize: &F,
    env: Environment,
) -> Result<Artifact>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<()>>,
{
    owner.verify_record(record)?;
    let request = record.request()?;
    let log = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(record.dir.join("build.log"))?;
    let cache_root = record
        .dir
        .ancestors()
        .nth(2)
        .context("restart has no data home")?
        .join("restart-build");
    let cache = CargoCache::borrow(cache_root, record)?;
    let target = cache.root.join(&cache.name);
    isolated_target(&target, &request.main_repo)?;
    let tree = BuildTree {
        repo: request.main_repo,
        tree: record.dir.join("tree"),
        target,
        commit: request.revision.commit.to_ascii_lowercase(),
        record,
        env,
    };
    let built = run_build(&tree, &cache, installed, cancel, authorize, &log).await;
    if built.is_err() {
        let cancelled = *cancel.borrow();
        if let Err(error) = settle_unfinished(&tree, &cache, cancelled, GROUP_PATIENCE).await {
            tracing::warn!(restart = %record.id, error = %format!("{error:#}"), "the unfinished build's checkout or cache was not handed back");
        }
    }
    built
}

/// How long a cancelled or failed build waits for its command group to be
/// confirmed gone before it leaves its checkout and cache to a later cleanup.
const GROUP_PATIENCE: Duration = Duration::from_secs(15);

async fn run_build<F, Fut>(
    tree: &BuildTree<'_>,
    cache: &CargoCache,
    installed: &BuildManifest,
    cancel: &mut watch::Receiver<bool>,
    authorize: &F,
    log: &File,
) -> Result<Artifact>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<()>>,
{
    let record = tree.record;
    ensure!(
        matches!(fs::symlink_metadata(&tree.tree), Err(ref e) if e.kind() == io::ErrorKind::NotFound),
        "build checkout already exists or cannot be inspected"
    );
    authorize().await?;
    record.mark("build-begun", "")?;
    let path = tree
        .tree
        .to_str()
        .context("build checkout path is not UTF-8")?;
    // The add runs to its own bounded end even when a cancel arrives: a
    // registration it made is then known (`checkout-created`) and removed by
    // the cleanup, instead of being cut off at an unknown point.
    let (_keep, mut adding) = watch::channel(false);
    tree.git(
        &tree.repo,
        &["worktree", "add", "--detach", "--", path, &tree.commit],
        &mut adding,
    )
    .await?;
    // Evidence that Git's registration is through: only a checkout created
    // this far is ever removed by force.
    record.mark("checkout-created", "")?;
    ensure!(!*cancel.borrow(), "build cancelled");
    tree.check_tree(cancel).await?;
    authorize().await?;
    let mut npm = tree.program("npm", &tree.tree.join("frontend"));
    npm.args(["ci", "--prefer-offline", "--no-audit", "--no-fund"]);
    tree.logged(super::failure::INSTALL, npm, log, cancel).await?;
    tree.check_tree(cancel).await?;
    authorize().await?;
    tree.logged(
        super::failure::SCRIPT,
        tree.program(tree.tree.join(super::failure::SCRIPT), &tree.tree),
        log,
        cancel,
    )
    .await?;
    tree.check_tree(cancel).await?;
    authorize().await?;
    record.mark("checking-candidate", "")?;
    let built = tree.qualify(installed, cancel, authorize).await?;
    record.mark("build-finished", &built.sha256)?;
    // This checkout was created just for this record. Normal git removal
    // preserves unexpected work. A retained checkout is recorded for cleanup.
    // A cancel arriving now must not interrupt the removal: it runs to its
    // own bounded end, and the cancel is honoured just below.
    let (pending, repo, at) = (record.clone(), tree.repo.clone(), tree.tree.clone());
    // The build is qualified: a removal that fails or does not finish keeps
    // the checkout for a person and the restart goes on, as before.
    match tokio::task::spawn_blocking(move || remove_checkout(&pending, &repo, &at, false)).await? {
        Ok(true) => record.mark("checkout-removed", "")?,
        Ok(false) => record.mark("build-tree-kept", "git did not remove the build checkout")?,
        Err(error) => record.mark("build-tree-kept", &format!("{error:#}"))?,
    }
    ensure!(!*cancel.borrow(), "build cancelled");
    cache.return_ready()?;
    record.mark("cache-returned", &cache.name)?;
    Ok(built)
}

/// A build that was cancelled, failed or refused gives back what it took once
/// nothing of it runs. Its checkout leaves the main checkout's worktree list
/// (`checkout-removed`; `build-tree-kept` if Git refuses). Its Cargo cache goes
/// back to the next build (`cache-returned`) when the build was cancelled or
/// its commands ended by themselves, and only while the cache is still apart
/// from the installed target; a build command whose wait failed otherwise (a
/// deadline, a worker left behind) keeps its group named, so the record's
/// later cleanup reclaims that cache. A group that may still run (named and
/// not confirmed gone within `patience`, or announced and never named) leaves
/// both as they are, for that same later cleanup.
async fn settle_unfinished(
    tree: &BuildTree<'_>,
    cache: &CargoCache,
    cancelled: bool,
    patience: Duration,
) -> Result<()> {
    let record = tree.record;
    let marker = record.dir.join("build-group.json");
    let named = match fs::symlink_metadata(&marker) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
        Ok(_) => match read_json::<Option<super::procs::Process>>(&marker)? {
            Some(leader) => Some(leader),
            None => return Ok(()),
        },
    };
    if let Some(leader) = &named {
        let end = std::time::Instant::now() + patience;
        while !group_gone(leader)? {
            if std::time::Instant::now() >= end {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    let pending = record.clone();
    tokio::task::spawn_blocking(move || remove_tree(&pending)).await??;
    // Not cancelled: every Git command of this build ran to its end, so a
    // checkout that was never created is known not to exist.
    let steps = record.milestones()?;
    if !cancelled
        && steps.iter().any(|s| s.step == "build-begun")
        && !steps.iter().any(|s| {
            matches!(
                s.step.as_str(),
                "checkout-created" | "checkout-removed" | "build-tree-kept"
            )
        })
        && matches!(fs::symlink_metadata(&tree.tree), Err(ref e) if e.kind() == io::ErrorKind::NotFound)
    {
        record.mark("checkout-removed", "no checkout was created")?;
    }
    let returned = record
        .milestones()?
        .iter()
        .any(|s| s.step == "cache-returned" && s.detail == cache.name);
    if !returned
        && (cancelled || named.is_none())
        && isolated_target(&tree.target, &tree.repo).is_ok()
    {
        hand_back(record, &cache.root, &cache.name)?;
    }
    Ok(())
}

/// Take a build's private checkout off the main checkout's worktree list once
/// nothing of the build runs and Git's registration of it is known to be
/// through (`checkout-created`). A checkout whose `git worktree add` may still
/// run, or ended with an unknown outcome, stays for inspection. A checkout
/// already removed, or kept because Git refused to remove it
/// (`build-tree-kept`, left for a person), is left alone. The removal is
/// bounded and its process reaped; one that does not finish is tried again.
fn remove_tree(record: &Record) -> Result<()> {
    let steps = record.milestones()?;
    let has = |name: &str| steps.iter().any(|s| s.step == name);
    if !has("checkout-created") || has("checkout-removed") || has("build-tree-kept") {
        return Ok(());
    }
    // A removal that began before (an app that ended during it) may still
    // run: only one whose Git process is named and confirmed ended is retried.
    if let Some(at) = steps.iter().rposition(|s| s.step == "checkout-removing") {
        let named: Option<super::procs::Process> = serde_json::from_str(&steps[at].detail).ok();
        if !named.map(|p| p.has_exited()).transpose()?.unwrap_or(false) {
            return Ok(());
        }
    }
    let tree = record.dir.join("tree");
    match fs::symlink_metadata(&tree) {
        Ok(_) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return record.mark("checkout-removed", "no checkout was left");
        }
        Err(e) => return Err(e.into()),
    }
    let repo = record.request()?.main_repo;
    if remove_checkout(record, &repo, &tree, true)? {
        record.mark("checkout-removed", "")
    } else {
        record.mark("build-tree-kept", "git did not remove the build checkout")
    }
}

/// Run one `git worktree remove` of a build checkout, recorded before it can
/// act: `checkout-removing` with no detail before the spawn, then again naming
/// the Git process. A later cleanup retries only once that process is
/// confirmed ended. Bounded at 90 s, then killed and reaped (an error: the
/// next pass may try again). True when Git removed it.
fn remove_checkout(record: &Record, repo: &Path, tree: &Path, force: bool) -> Result<bool> {
    let path = tree.to_str().context("build checkout path is not UTF-8")?;
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.extend(["--", path]);
    record.mark("checkout-removing", "")?;
    let mut git = crate::core::git::hardened(repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if let Ok(Some((named, _))) = super::procs::observe(git.id()) {
        if let Ok(detail) = serde_json::to_string(&named) {
            let _ = record.mark("checkout-removing", &detail);
        }
    }
    let end = std::time::Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(status) = git.try_wait()? {
            return Ok(status.success());
        }
        if std::time::Instant::now() >= end {
            let _ = git.kill();
            git.wait()?;
            bail!("git did not finish removing the build checkout");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Hand a borrowed cache back to the next build. The record first gives up
/// its own claim to reclaim it (`cache-returned`, then its group marker); only
/// then is the cache published. A failure in between leaves it unpublished,
/// so no later borrower can hold a cache this record may still delete.
fn hand_back(record: &Record, root: &Path, name: &str) -> Result<()> {
    record.mark("cache-returned", name)?;
    match fs::remove_file(record.dir.join("build-group.json")) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    write_json(&root.join("ready.json"), &name, true)
}

/// For a record whose app ended during its build: once the build command's
/// process group (which outlives an app that exits) has ended by itself,
/// remove the Cargo cache it borrowed and never returned. Nothing is
/// signalled: the group's leader is no longer this app's child, so its id
/// cannot be bound to it. False: the group still runs; try again later.
pub(crate) fn reclaim_abandoned(record: &Record) -> Result<bool> {
    let marker = record.dir.join("build-group.json");
    let marked = match fs::symlink_metadata(&marker) {
        Ok(_) => {
            // None: a start was announced and its group never named.
            let leader: Option<super::procs::Process> = read_json(&marker)?;
            if !leader
                .as_ref()
                .map(group_gone)
                .transpose()?
                .unwrap_or(false)
            {
                return Ok(false);
            }
            true
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    // Nothing of the build runs any more: its checkout leaves the main
    // checkout, and a cancelled build's cache goes back to the next build
    // when no other cache was returned meanwhile; any other is reclaimed.
    remove_tree(record)?;
    let cancelled =
        super::status::outcome(&record.milestones()?).is_some_and(|o| o.step == "cancelled");
    match cancelled.then(|| returnable(record)).transpose()?.flatten() {
        Some((root, name)) => hand_back(record, &root, &name)?,
        None => reclaim_cache(record)?,
    }
    // Last: a failure above leaves the marker for the next pass.
    if marked && marker.try_exists()? {
        fs::remove_file(&marker)?;
    }
    Ok(true)
}

/// The cache a cancelled build borrowed, if it can still go back: neither
/// returned nor reclaimed, no other cache waiting for the next build, and
/// still apart from the installed target.
fn returnable(record: &Record) -> Result<Option<(PathBuf, String)>> {
    let receipt = record.dir.join("cargo-cache.json");
    if !receipt.try_exists()? {
        return Ok(None);
    }
    let name: String = read_json(&receipt)?;
    ensure!(
        name.starts_with("target-r")
            && name.len() < 110
            && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
        "invalid build cache record"
    );
    if record.milestones()?.iter().any(|s| {
        matches!(s.step.as_str(), "cache-returned" | "cache-reclaimed") && s.detail == name
    }) {
        return Ok(None);
    }
    let root = record
        .dir
        .ancestors()
        .nth(2)
        .context("restart has no data home")?
        .join("restart-build");
    let cache = root.join(&name);
    let usable = matches!(root.join("ready.json").symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
        && cache.symlink_metadata().is_ok_and(|m| m.is_dir())
        && isolated_target(&cache, &record.request()?.main_repo).is_ok();
    Ok(usable.then_some((root, name)))
}

fn reclaim_cache(record: &Record) -> Result<()> {
    let receipt = record.dir.join("cargo-cache.json");
    if !receipt.try_exists()? {
        return Ok(());
    }
    let name: String = read_json(&receipt)?;
    ensure!(
        name.starts_with("target-r")
            && name.len() < 110
            && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
        "invalid build cache record"
    );
    let steps = record.milestones()?;
    if steps.iter().any(|s| {
        matches!(s.step.as_str(), "cache-returned" | "cache-reclaimed") && s.detail == name
    }) {
        return Ok(());
    }
    let root = record
        .dir
        .ancestors()
        .nth(2)
        .context("restart has no data home")?
        .join("restart-build");
    if read_json::<String>(&root.join("ready.json")).is_ok_and(|ready| ready == name) {
        return Ok(()); // returned, though its milestone was not written
    }
    let cache = root.join(&name);
    match fs::symlink_metadata(&cache) {
        Ok(md) if md.is_dir() => {
            fs::remove_dir_all(&cache)?;
            record.mark("cache-reclaimed", &name)?;
        }
        Ok(_) => bail!("build cache is not a directory"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// Reclaim the caches of ended records whose abandoned build group has
/// since ended by itself. Returns the records reclaimed.
pub(crate) fn reclaim_pending(local: &Path) -> Result<Vec<String>> {
    let mut reclaimed = Vec::new();
    // Only between restarts: a running job owns the installation, and its
    // build may be borrowing or about to return a cache.
    let Ok(owner) = Owner::take(local) else {
        return Ok(reclaimed);
    };
    for record in super::status::records(local)? {
        if !record.dir.join("build-group.json").try_exists()? {
            continue;
        }
        let ended = record
            .milestones()
            .is_ok_and(|steps| super::status::outcome(&steps).is_some());
        if !ended {
            continue; // its owner, or its settlement, handles it
        }
        match reclaim_abandoned(&record) {
            Ok(true) => reclaimed.push(record.id.clone()),
            Ok(false) => (),
            Err(error) => {
                tracing::warn!(restart=%record.id, %error, "build cache reclaim will retry")
            }
        }
    }
    owner.release()?;
    Ok(reclaimed)
}

/// Whether no member of the recorded build command's group remains. A probe
/// only: a group id taken over by an unrelated group reads as live.
fn group_gone(leader: &super::procs::Process) -> Result<bool> {
    let group = i32::try_from(leader.pid)?;
    // SAFETY: signal 0 delivers nothing; it only probes for a member.
    if unsafe { libc::killpg(group, 0) } == 0 {
        return Ok(false);
    }
    Ok(io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restart::{
        record::{Recipient, Request},
        repository::Revision,
    };
    use std::process::Command as StdCommand;

    const SCRIPT: &str = r#"#!/bin/sh
set -eu
test "$CARGO_INCREMENTAL" = 0
test -z "${UNRELATED_TOKEN+x}${BOT_HQ_DATA_DIR+x}"
commit=$(git rev-parse HEAD)
mkdir -p "$CARGO_TARGET_DIR/release"
file="$CARGO_TARGET_DIR/release/bot-hq"
cat > "$file" <<EOF
#!/bin/sh
set -eu
test -n "\$BOT_HQ_DATA_DIR"
case "\$1" in
  build-info) echo '{"commit":"$commit","profile":"release","classic_migration":118,"planner_schema":7}' ;;
  export-bindings) echo 'fixture bindings' > "\$2" ;;
  *) exit 99 ;;
esac
EOF
chmod 700 "$file"
echo 'built fixture'
"#;

    struct Fixture {
        root: tempfile::TempDir,
        owner: Owner,
        record: Record,
        installed: BuildManifest,
    }

    impl Fixture {
        fn new(script: &str) -> Self {
            Self::with_change(script, None)
        }

        fn with_change(
            script: &str,
            schema_change: Option<crate::restart::repository::SchemaChange>,
        ) -> Self {
            let root = tempfile::tempdir().unwrap();
            let repo = root.path().join("main checkout");
            let local = root.path().join("local");
            for dir in [
                repo.join("scripts"),
                repo.join("frontend/src/lib"),
                repo.join("target/release"),
                local.clone(),
                root.path().join("tools"),
            ] {
                fs::create_dir_all(dir).unwrap();
            }
            let git = |args: &[&str]| {
                let out = StdCommand::new("git")
                    .current_dir(&repo)
                    .env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("GIT_CONFIG_GLOBAL", root.path().join("empty-global"))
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
            git(&["config", "user.name", "Build fixture"]);
            git(&["config", "user.email", "fixture@example.test"]);
            fs::write(repo.join(".gitignore"), "/target/\n").unwrap();
            fs::write(repo.join("target/release/bot-hq"), "installed sentinel").unwrap();
            fs::write(
                repo.join("frontend/src/lib/bindings.ts"),
                "fixture bindings\n",
            )
            .unwrap();
            fs::write(repo.join("scripts/build-release.sh"), script).unwrap();
            fs::set_permissions(
                repo.join("scripts/build-release.sh"),
                fs::Permissions::from_mode(0o700),
            )
            .unwrap();
            git(&["add", "."]);
            git(&["commit", "-qm", "create fixture"]);
            let sha = git(&["rev-parse", "HEAD"]);
            let npm = root.path().join("tools/npm");
            fs::write(
                &npm,
                r#"#!/bin/sh
set -eu
test "$*" = 'ci --prefer-offline --no-audit --no-fund'
test -z "${UNRELATED_TOKEN+x}${BOT_HQ_DATA_DIR+x}"
echo 'npm fixture'
"#,
            )
            .unwrap();
            fs::set_permissions(npm, fs::Permissions::from_mode(0o700)).unwrap();
            let installed = BuildManifest {
                commit: Some(sha.clone()),
                profile: "release".into(),
                classic_migration: 118,
                planner_schema: 7,
                restart_protocol: 1,
            };
            let owner = Owner::take(&local).unwrap();
            let record = owner
                .schedule(&Request {
                    revision: Revision {
                        commit: sha.clone(),
                        branch: "main".into(),
                        review: "Accepted fixture".into(),
                    },
                    main_repo: repo,
                    main_from: sha.clone(),
                    running_build: sha,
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
            Self {
                root,
                owner,
                record,
                installed,
            }
        }

        fn env(&self) -> Environment {
            let path = std::env::join_paths(
                std::iter::once(self.root.path().join("tools"))
                    .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
            )
            .unwrap();
            Environment::collect([
                ("PATH".into(), path),
                ("HOME".into(), self.root.path().as_os_str().into()),
                ("UNRELATED_TOKEN".into(), "fixture".into()),
                ("BOT_HQ_DATA_DIR".into(), "fixture".into()),
            ])
        }

        fn unchanged(&self) {
            assert_eq!(
                fs::read_to_string(self.root.path().join("main checkout/target/release/bot-hq"))
                    .unwrap(),
                "installed sentinel"
            );
        }

        fn first_target(&self) -> PathBuf {
            self.root
                .path()
                .join("local/restart-build")
                .join(format!("target-{}", self.record.id))
        }

        fn no_build_checkout(&self) {
            no_build_checkout(self.root.path(), &self.record);
        }

        fn cache_returned(&self) {
            cache_returned(self.root.path(), &self.record);
        }

        fn steps(&self) -> Vec<String> {
            steps(&self.record)
        }
    }

    /// The main checkout lists no worktree but itself, and the record's
    /// private checkout is gone.
    fn no_build_checkout(root: &Path, record: &Record) {
        let out = StdCommand::new("git")
            .current_dir(root.join("main checkout"))
            .args(["worktree", "list", "--porcelain"])
            .output()
            .unwrap();
        let listed = String::from_utf8(out.stdout).unwrap();
        assert_eq!(listed.matches("worktree ").count(), 1, "{listed}");
        assert!(!record.dir.join("tree").exists());
        assert!(steps(record).iter().any(|s| s == "checkout-removed"));
    }

    /// The next build borrows this build's cache: it was handed back.
    fn cache_returned(root: &Path, record: &Record) {
        let name = format!("target-{}", record.id);
        let ready: String = read_json(&root.join("local/restart-build/ready.json")).unwrap();
        assert_eq!(ready, name);
        assert!(root.join("local/restart-build").join(&name).is_dir());
        assert!(record
            .milestones()
            .unwrap()
            .iter()
            .any(|m| m.step == "cache-returned" && m.detail == name));
    }

    fn steps(record: &Record) -> Vec<String> {
        record
            .milestones()
            .unwrap()
            .into_iter()
            .map(|m| m.step)
            .collect()
    }

    #[tokio::test]
    async fn builds_the_selected_commit_and_pins_the_checked_executable() {
        let f = Fixture::new(SCRIPT);
        let (_tx, mut cancel) = watch::channel(false);
        let artifact = build_with(
            &f.owner,
            &f.record,
            &f.installed,
            &mut cancel,
            &|| async { Ok(()) },
            f.env(),
        )
        .await
        .unwrap();
        assert_eq!(artifact.manifest, f.installed);
        assert_eq!(
            artifact.sha256,
            file_hash(&f.record.dir.join("candidate")).unwrap()
        );
        assert!(
            !f.record.dir.join("tree").exists(),
            "clean checkout was removed"
        );
        assert!(fs::read_to_string(f.record.dir.join("build.log"))
            .unwrap()
            .contains("npm fixture"));
        // Every command's group drained: nothing is left for a cleanup.
        assert!(!f.record.dir.join("build-group.json").exists());
        f.unchanged();
    }

    /// A schema change is qualified against what the source declared, and
    /// only a candidate of the second restart protocol may carry one.
    #[tokio::test]
    async fn a_schema_change_needs_the_declared_schemas_and_the_second_protocol() {
        let change = crate::restart::repository::SchemaChange {
            classic_from: 118,
            classic_to: 119,
            added: vec![crate::restart::repository::AddedMigration {
                name: "0119_example.sql".into(),
                blob: "0".repeat(40),
            }],
            planner_from: 7,
            planner_to: 7,
        };
        for (old, new, refusal) in [
            ("\"planner_schema\":7}", "\"planner_schema\":7}", Some("schemas (118, 7) differ")),
            (
                "classic_migration\":118,\"planner_schema\":7}",
                "classic_migration\":119,\"planner_schema\":7}",
                Some("supports only restart protocol 1"),
            ),
            (
                "classic_migration\":118,\"planner_schema\":7}",
                "classic_migration\":119,\"planner_schema\":7,\"restart_protocol\":2}",
                None,
            ),
        ] {
            let f = Fixture::with_change(&SCRIPT.replace(old, new), Some(change.clone()));
            let (_tx, mut cancel) = watch::channel(false);
            let built = build_with(
                &f.owner,
                &f.record,
                &f.installed,
                &mut cancel,
                &|| async { Ok(()) },
                f.env(),
            )
            .await;
            match refusal {
                Some(why) => {
                    let err = built.unwrap_err();
                    assert!(format!("{err:#}").contains(why), "{why}: {err:#}");
                }
                None => assert_eq!(built.unwrap().manifest.classic_migration, 119),
            }
        }
    }

    #[tokio::test]
    async fn refuses_stale_commit_schema_or_bindings_before_publication() {
        for (old, new, reason) in [
            ("fixture bindings", "different bindings", "bindings differ"),
            (
                "classic_migration\":118",
                "classic_migration\":119",
                "differ from those its source declares",
            ),
            (
                "commit=$(git rev-parse HEAD)",
                "commit=wrong",
                "exact accepted",
            ),
        ] {
            let fixture = SCRIPT.replace(old, new);
            assert_ne!(fixture, SCRIPT);
            let f = Fixture::new(&fixture);
            let (_tx, mut cancel) = watch::channel(false);
            let err = build_with(
                &f.owner,
                &f.record,
                &f.installed,
                &mut cancel,
                &|| async { Ok(()) },
                f.env(),
            )
            .await
            .unwrap_err();
            assert!(err.to_string().contains(reason), "{err:#}");
            assert!(f
                .record
                .milestones()
                .unwrap()
                .iter()
                .all(|m| m.step != "build-finished"));
            // A refused candidate leaves nothing in the main checkout and
            // hands its warm cache to the next build.
            f.no_build_checkout();
            f.cache_returned();
            f.unchanged();
        }
    }

    #[tokio::test]
    async fn a_failed_build_leaves_no_checkout_and_keeps_its_cache_warm() {
        let f = Fixture::new("#!/bin/sh\necho 'compile error' >&2\nexit 3\n");
        let (_tx, mut cancel) = watch::channel(false);
        let err = build_with(
            &f.owner,
            &f.record,
            &f.installed,
            &mut cancel,
            &|| async { Ok(()) },
            f.env(),
        )
        .await
        .unwrap_err();
        // The recorded error names the command; what was asked afterwards is
        // answered from the log.
        let said = format!("{err:#}");
        assert!(said.starts_with("scripts/build-release.sh failed (exit status: 3)"), "{said}");
        f.record.mark("build-failed", &said).unwrap();
        let steps = f.record.milestones().unwrap();
        let failure = super::super::failure::of(&f.record, &steps).unwrap();
        assert!(failure.step.contains("scripts/build-release.sh"), "{failure:?}");
        assert!(failure.last_lines.unwrap().ends_with("compile error"));
        f.no_build_checkout();
        f.cache_returned();
        assert!(!f.record.dir.join("build-group.json").exists());
        f.unchanged();
    }

    #[tokio::test]
    async fn a_shared_installed_artifact_refuses_even_the_dependency_install() {
        let f = Fixture::new(SCRIPT);
        let output = f.first_target().join("release");
        fs::create_dir_all(&output).unwrap();
        let cache_root = f.root.path().join("local/restart-build");
        write_json(
            &cache_root.join("ready.json"),
            &format!("target-{}", f.record.id),
            true,
        )
        .unwrap();
        fs::hard_link(
            f.root.path().join("main checkout/target/release/bot-hq"),
            output.join("bot-hq"),
        )
        .unwrap();
        let (_tx, mut cancel) = watch::channel(false);
        let err = build_with(
            &f.owner,
            &f.record,
            &f.installed,
            &mut cancel,
            &|| async { Ok(()) },
            f.env(),
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("shares the installed target"),
            "{err:#}"
        );
        assert!(!f.record.dir.join("tree").exists());
        // A cache that shares the installed target is never handed back.
        assert!(!cache_root.join("ready.json").exists());
        assert!(!f.steps().iter().any(|s| s == "cache-returned"));
        f.unchanged();
    }

    #[tokio::test]
    async fn revoked_authority_stops_before_the_dependency_install() {
        let f = Fixture::new(SCRIPT);
        let (_tx, mut cancel) = watch::channel(false);
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let authorize = || async {
            ensure!(
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0,
                "test revocation"
            );
            Ok(())
        };
        let err = build_with(
            &f.owner,
            &f.record,
            &f.installed,
            &mut cancel,
            &authorize,
            f.env(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("test revocation"));
        assert_eq!(
            fs::metadata(f.record.dir.join("build.log")).unwrap().len(),
            0
        );
        f.unchanged();
    }

    #[tokio::test]
    async fn cancellation_reaps_the_build_before_returning() {
        let f = Fixture::new(
            "#!/bin/sh\nset -eu\necho $$ > \"$CARGO_TARGET_DIR/build-pid\"\nsleep 45\n",
        );
        let (tx, mut cancel) = watch::channel(false);
        let marker = f.first_target().join("build-pid");
        let stop = async {
            tokio::time::timeout(Duration::from_secs(10), async {
                // The shell creates the file before `echo` writes the pid.
                while !fs::read_to_string(&marker).is_ok_and(|s| s.ends_with('\n')) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            tx.send(true).unwrap();
        };
        let run = build_with(
            &f.owner,
            &f.record,
            &f.installed,
            &mut cancel,
            &|| async { Ok(()) },
            f.env(),
        );
        let (result, ()) = tokio::join!(run, stop);
        assert!(result.unwrap_err().to_string().contains("cancelled"));
        let pid = fs::read_to_string(marker)
            .unwrap()
            .trim()
            .parse::<u32>()
            .unwrap();
        assert!(crate::process::is_gone(pid));
        assert!(!f.record.dir.join("candidate").exists());
        // Its group confirmed gone, a cancelled build removes its checkout
        // from the main checkout and hands its warm cache to the next build;
        // nothing is left for a later cleanup.
        f.no_build_checkout();
        f.cache_returned();
        assert!(!f.record.dir.join("build-group.json").exists());
        f.unchanged();
    }

    #[tokio::test]
    async fn a_launcher_that_leaves_a_persistent_worker_cannot_qualify_or_return_the_cache() {
        let f = Fixture::new(&format!("{SCRIPT}\nsleep 45 </dev/null >/dev/null 2>&1 &\necho $! > \"$CARGO_TARGET_DIR/worker-pid\"\n"));
        let (_tx, mut cancel) = watch::channel(false);
        let result = build_with(
            &f.owner,
            &f.record,
            &f.installed,
            &mut cancel,
            &|| async { Ok(()) },
            f.env(),
        )
        .await;
        let why = result.unwrap_err().to_string();
        assert!(why.contains("workers still running"), "{why}");
        let pid = fs::read_to_string(f.first_target().join("worker-pid"))
            .unwrap()
            .trim()
            .parse::<u32>()
            .unwrap();
        assert!(crate::process::is_gone(pid));
        assert!(!f.record.dir.join("candidate").exists());
        assert!(!f
            .root
            .path()
            .join("local/restart-build/ready.json")
            .exists());
        // The checkout goes all the same; the group stays named so that a
        // later cleanup reclaims the cache once it finds the group gone.
        f.no_build_checkout();
        assert!(f.record.dir.join("build-group.json").exists());
        f.unchanged();
    }

    #[tokio::test]
    async fn a_build_group_still_running_keeps_the_checkout_and_cache_until_it_ends() {
        use std::os::unix::process::CommandExt;
        let f = Fixture::new(SCRIPT);
        let request = f.record.request().unwrap();
        let cache =
            CargoCache::borrow(f.root.path().join("local/restart-build"), &f.record).unwrap();
        let tree = BuildTree {
            env: f.env(),
            repo: request.main_repo.clone(),
            tree: f.record.dir.join("tree"),
            target: cache.root.join(&cache.name),
            commit: request.revision.commit.clone(),
            record: &f.record,
        };
        f.record.mark("build-begun", "").unwrap();
        let (_tx, mut cancel) = watch::channel(false);
        let path = tree.tree.to_str().unwrap().to_owned();
        tree.git(
            &tree.repo,
            &["worktree", "add", "--detach", "--", &path, &tree.commit],
            &mut cancel,
        )
        .await
        .unwrap();
        f.record.mark("checkout-created", "").unwrap();
        // A member of the build's group still runs: nothing is touched.
        let mut live = StdCommand::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let leader = crate::restart::procs::observe(live.id())
            .unwrap()
            .unwrap()
            .0;
        let marker = f.record.dir.join("build-group.json");
        write_json(&marker, &Some(leader), false).unwrap();
        settle_unfinished(&tree, &cache, true, Duration::from_millis(300))
            .await
            .unwrap();
        assert!(tree.tree.exists());
        assert!(!f
            .root
            .path()
            .join("local/restart-build/ready.json")
            .exists());
        assert!(marker.exists());
        assert!(!f
            .steps()
            .iter()
            .any(|s| s == "checkout-removed" || s == "cache-returned"));
        // The build settles as cancelled. Once its group has ended, the
        // app's housekeeping pass removes the checkout and hands the cache
        // back, since no other cache was returned meanwhile.
        f.record.mark("cancelled", "build cancelled").unwrap();
        let local = f.root.path().join("local");
        let ready = local.join("restart-build/ready.json");
        // Its job has ended.
        f.owner.release().unwrap();
        assert!(reclaim_pending(&local).unwrap().is_empty());
        assert!(tree.tree.exists());
        live.kill().unwrap();
        live.wait().unwrap();
        // A newer restart owns the installation: its build may be borrowing,
        // so nothing is removed or published under it.
        let newer = Owner::take(&local).unwrap();
        assert!(reclaim_pending(&local).unwrap().is_empty());
        assert!(tree.tree.exists() && marker.exists() && !ready.exists());
        newer.release().unwrap();
        assert_eq!(reclaim_pending(&local).unwrap(), vec![f.record.id.clone()]);
        no_build_checkout(f.root.path(), &f.record);
        cache_returned(f.root.path(), &f.record);
        assert!(!marker.exists());
        assert!(!steps(&f.record).iter().any(|s| s == "cache-reclaimed"));
    }

    #[test]
    fn a_checkout_whose_registration_may_still_run_is_kept_for_inspection() {
        use crate::restart::record::tests::request;
        let local = tempfile::tempdir().unwrap();
        let owner = Owner::take(local.path()).unwrap();
        let record = owner.schedule(&request()).unwrap();
        // The app ended while `git worktree add` ran: no group marker, no
        // evidence that the registration is through.
        record.mark("build-begun", "").unwrap();
        fs::create_dir_all(record.dir.join("tree/half")).unwrap();
        owner.release().unwrap();
        settle(local.path(), &record);
        assert!(reclaim_abandoned(&record).unwrap());
        assert!(reclaim_pending(local.path()).unwrap().is_empty());
        assert!(record.dir.join("tree/half").is_dir());
        assert!(!steps(&record)
            .iter()
            .any(|s| s == "checkout-removed" || s == "build-tree-kept"));
    }

    #[tokio::test]
    async fn a_cancel_during_the_checkout_add_still_removes_the_registration() {
        let f = Fixture::new(SCRIPT);
        let (tx, mut cancel) = watch::channel(false);
        // The cancel arrives just before the add starts: the add runs to its
        // end, and the cleanup removes what it registered.
        let authorize = || {
            let _ = tx.send(true);
            async { Ok(()) }
        };
        let err = build_with(
            &f.owner,
            &f.record,
            &f.installed,
            &mut cancel,
            &authorize,
            f.env(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("cancelled"), "{err:#}");
        assert!(f.steps().iter().any(|s| s == "checkout-created"));
        f.no_build_checkout();
        f.cache_returned();
        f.unchanged();
    }

    #[tokio::test]
    async fn a_removal_that_may_still_run_is_not_started_again() {
        use std::os::unix::process::CommandExt;
        let f = Fixture::new(SCRIPT);
        let request = f.record.request().unwrap();
        let tree = f.record.dir.join("tree");
        let path = tree.to_str().unwrap().to_owned();
        let out = StdCommand::new("git")
            .current_dir(&request.main_repo)
            .args([
                "worktree",
                "add",
                "--detach",
                "--",
                &path,
                &request.revision.commit,
            ])
            .output()
            .unwrap();
        assert!(out.status.success());
        f.record.mark("build-begun", "").unwrap();
        f.record.mark("checkout-created", "").unwrap();
        f.owner.release().unwrap(); // the app ended during a removal
        let kept = |record: &Record| {
            assert!(tree.is_dir());
            assert!(!steps(record)
                .iter()
                .any(|s| s == "checkout-removed" || s == "build-tree-kept"));
        };
        // Begun, its Git process never named: left for inspection.
        f.record.mark("checkout-removing", "").unwrap();
        reclaim_abandoned(&f.record).unwrap();
        kept(&f.record);
        // Named and still running: not started a second time.
        let mut git = StdCommand::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let named = crate::restart::procs::observe(git.id()).unwrap().unwrap().0;
        f.record
            .mark("checkout-removing", &serde_json::to_string(&named).unwrap())
            .unwrap();
        reclaim_abandoned(&f.record).unwrap();
        kept(&f.record);
        // Confirmed ended: the next pass removes the checkout.
        git.kill().unwrap();
        git.wait().unwrap();
        reclaim_abandoned(&f.record).unwrap();
        no_build_checkout(f.root.path(), &f.record);
    }

    #[test]
    fn a_hand_back_that_cannot_be_recorded_publishes_nothing() {
        use std::os::unix::process::CommandExt;
        let f = Fixture::new(SCRIPT);
        let root = f.root.path().join("local/restart-build");
        let cache = CargoCache::borrow(root.clone(), &f.record).unwrap();
        let mut ended = StdCommand::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let leader = crate::restart::procs::observe(ended.id())
            .unwrap()
            .unwrap()
            .0;
        ended.kill().unwrap();
        ended.wait().unwrap();
        let marker = f.record.dir.join("build-group.json");
        write_json(&marker, &Some(leader), false).unwrap();
        // The record cannot be written: the hand-back must not publish a
        // cache that this record's cleanup could still delete.
        fs::set_permissions(&f.record.dir, fs::Permissions::from_mode(0o500)).unwrap();
        let result = hand_back(&f.record, &cache.root, &cache.name);
        fs::set_permissions(&f.record.dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(result.is_err());
        assert!(!root.join("ready.json").exists());
        assert!(marker.exists());
    }

    #[tokio::test]
    async fn a_short_lived_worker_can_finish_after_its_launcher() {
        let dir = tempfile::tempdir().unwrap();
        let child = crate::process::tokio_command("/bin/sh")
            .current_dir(dir.path())
            .args([
                "-c",
                "(sleep 0.4; echo ready > finished) </dev/null >/dev/null 2>&1 &",
            ])
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (_tx, mut cancel) = watch::channel(false);
        let status =
            crate::policy::command_run::wait_for_build(child, &mut cancel, Duration::from_secs(10))
                .await
                .unwrap();
        assert!(status.success());
        assert_eq!(
            fs::read_to_string(dir.path().join("finished")).unwrap(),
            "ready\n"
        );
    }

    #[test]
    fn only_a_returned_cache_can_be_borrowed_again_after_a_restart() {
        let f = Fixture::new(SCRIPT);
        let cache_root = f.root.path().join("local/restart-build");
        let old = CargoCache::borrow(cache_root.clone(), &f.record).unwrap();
        let request = f.record.request().unwrap();
        f.owner.release().unwrap();
        let owner = Owner::take(&f.root.path().join("local")).unwrap();
        let second = owner.schedule(&request).unwrap();
        let clean = CargoCache::borrow(cache_root.clone(), &second).unwrap();
        assert_ne!(clean.name, old.name, "unfinished cache was reused");
        clean.return_ready().unwrap();
        let third = owner.schedule(&request).unwrap();
        assert_eq!(
            CargoCache::borrow(cache_root, &third).unwrap().name,
            clean.name
        );
    }

    /// As the reconciler does every 3 s: its milestone lock does not wait,
    /// and a fork elsewhere in the test process can hold it for a moment.
    fn settle(local: &Path, record: &Record) {
        for _ in 0..50 {
            if crate::restart::status::settle_orphan(local, record).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        crate::restart::status::settle_orphan(local, record).unwrap();
    }

    #[test]
    fn an_abandoned_build_cache_is_reclaimed_once_its_group_is_gone() {
        use crate::restart::{procs, record::tests::request, status};
        use std::os::unix::process::CommandExt;
        let local = tempfile::tempdir().unwrap();
        let owner = Owner::take(local.path()).unwrap();
        let record = owner.schedule(&request()).unwrap();
        record.mark("build-begun", "").unwrap();
        let name = format!("target-{}", record.id);
        write_json(&record.dir.join("cargo-cache.json"), &name, true).unwrap();
        let cache = local.path().join("restart-build").join(&name);
        fs::create_dir_all(cache.join("release")).unwrap();
        fs::write(cache.join("release/partial"), "half a build").unwrap();
        // The build command, in its own group, outlives the app.
        let mut build = std::process::Command::new("/bin/sleep")
            .arg("60")
            .process_group(0)
            .spawn()
            .unwrap();
        // A failing run must not leave the process behind.
        struct Stop(u32);
        impl Drop for Stop {
            fn drop(&mut self) {
                // SAFETY: our own child, not yet reaped while this guard lives.
                unsafe { libc::kill(self.0 as i32, libc::SIGKILL) };
            }
        }
        let stop = Stop(build.id());
        let group = procs::observe(build.id()).unwrap().unwrap().0;
        let marker = record.dir.join("build-group.json");
        write_json(&marker, &group, false).unwrap();
        owner.release().unwrap(); // the app exited

        // Settlement neither signals the live group nor touches its cache.
        settle(local.path(), &record);
        assert!(build.try_wait().unwrap().is_none(), "nothing was signalled");
        assert!(cache.is_dir() && marker.exists());
        let steps = record.milestones().unwrap();
        assert_eq!(status::outcome(&steps).unwrap().step, "ended-unfinished");
        assert!(steps.iter().any(|s| s.step == "build-still-running"));
        assert!(reclaim_pending(local.path()).unwrap().is_empty());
        assert!(cache.is_dir());

        // The build ends by itself; a later housekeeping pass reclaims.
        build.kill().unwrap();
        build.wait().unwrap();
        std::mem::forget(stop); // reaped: nothing left to stop
        assert_eq!(
            reclaim_pending(local.path()).unwrap(),
            vec![record.id.clone()]
        );
        assert!(!cache.exists() && !marker.exists());
        let steps = record.milestones().unwrap();
        let shown =
            serde_json::to_value(crate::restart::retention::assets(&record, &steps).unwrap())
                .unwrap();
        assert_eq!(shown["cargo_cache"]["reclaimed"], true);
        assert!(record
            .milestones()
            .unwrap()
            .iter()
            .any(|s| s.step == "cache-reclaimed" && s.detail == name));
        assert!(reclaim_pending(local.path()).unwrap().is_empty());
    }

    #[test]
    fn a_build_whose_leader_was_never_recorded_keeps_its_cache() {
        use crate::restart::{record::tests::request, status};
        let local = tempfile::tempdir().unwrap();
        let owner = Owner::take(local.path()).unwrap();
        let record = owner.schedule(&request()).unwrap();
        let name = format!("target-{}", record.id);
        write_json(&record.dir.join("cargo-cache.json"), &name, true).unwrap();
        let cache = local.path().join("restart-build").join(&name);
        fs::create_dir_all(&cache).unwrap();
        // The app ended after announcing a start and before naming its group.
        write_json(
            &record.dir.join("build-group.json"),
            &None::<crate::restart::procs::Process>,
            false,
        )
        .unwrap();
        owner.release().unwrap();
        settle(local.path(), &record);
        assert!(reclaim_pending(local.path()).unwrap().is_empty());
        assert!(cache.is_dir());
        assert_eq!(
            status::outcome(&record.milestones().unwrap()).unwrap().step,
            "ended-unfinished"
        );
    }

    #[test]
    fn a_reclaim_that_fails_after_the_group_ended_is_retried() {
        use crate::restart::{procs, record::tests::request};
        let local = tempfile::tempdir().unwrap();
        let owner = Owner::take(local.path()).unwrap();
        let record = owner.schedule(&request()).unwrap();
        let name = format!("target-{}", record.id);
        write_json(&record.dir.join("cargo-cache.json"), &name, true).unwrap();
        let root = local.path().join("restart-build");
        fs::create_dir_all(&root).unwrap();
        // Not a directory: the removal fails after the group is known gone.
        fs::write(root.join(&name), "in the way").unwrap();
        // Observed while it surely runs, then ended: a `true` may already be
        // a zombie at the look, which `observe` reports as gone.
        let mut ended = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let leader = procs::observe(ended.id()).unwrap().unwrap().0;
        ended.kill().unwrap();
        ended.wait().unwrap();
        let marker = record.dir.join("build-group.json");
        write_json(&marker, &Some(leader), false).unwrap();
        owner.release().unwrap();
        settle(local.path(), &record);
        assert!(record
            .milestones()
            .unwrap()
            .iter()
            .any(|s| s.step == "reclaim-failed"));
        assert!(marker.exists(), "kept for the next pass");
        fs::remove_file(root.join(&name)).unwrap();
        fs::create_dir(root.join(&name)).unwrap();
        assert_eq!(
            reclaim_pending(local.path()).unwrap(),
            vec![record.id.clone()]
        );
        assert!(!root.join(&name).exists() && !marker.exists());
    }

    #[test]
    fn a_failed_reclaim_still_settles_the_record() {
        use crate::restart::{record::tests::request, status};
        let local = tempfile::tempdir().unwrap();
        let owner = Owner::take(local.path()).unwrap();
        let record = owner.schedule(&request()).unwrap();
        write_json(&record.dir.join("cargo-cache.json"), &"../elsewhere", true).unwrap();
        owner.release().unwrap();
        settle(local.path(), &record);
        let steps = record.milestones().unwrap();
        assert_eq!(status::outcome(&steps).unwrap().step, "ended-unfinished");
        assert!(steps.iter().any(|s| s.step == "reclaim-failed"));
    }

    #[test]
    fn a_returned_cache_is_not_reclaimed() {
        use crate::restart::record::tests::request;
        let local = tempfile::tempdir().unwrap();
        let owner = Owner::take(local.path()).unwrap();
        let record = owner.schedule(&request()).unwrap();
        let name = format!("target-{}", record.id);
        write_json(&record.dir.join("cargo-cache.json"), &name, true).unwrap();
        let cache = local.path().join("restart-build").join(&name);
        fs::create_dir_all(&cache).unwrap();
        record.mark("cache-returned", &name).unwrap();
        owner.release().unwrap();
        reclaim_abandoned(&record).unwrap();
        assert!(cache.is_dir());
    }

    /// Feedback #207: a start refused as busy is tried again, and nothing else is.
    #[tokio::test]
    async fn a_probe_refused_as_busy_is_started_again_within_its_bound() {
        use std::cell::Cell;
        let busy = || io::Error::from(io::ErrorKind::ExecutableFileBusy);
        let (cancelling, cancel) = watch::channel(false);

        let tries = Cell::new(0);
        let started = spawn_unless_busy(
            || {
                tries.set(tries.get() + 1);
                if tries.get() <= 3 {
                    Err(busy())
                } else {
                    Ok("started")
                }
            },
            &cancel,
        )
        .await
        .unwrap();
        assert_eq!((started, tries.get()), ("started", 4));

        let tries = Cell::new(0);
        let refused = spawn_unless_busy(
            || -> io::Result<()> {
                tries.set(tries.get() + 1);
                Err(busy())
            },
            &cancel,
        )
        .await
        .unwrap_err();
        assert_eq!(tries.get(), BUSY_TRIES + 1);
        assert_eq!(
            refused.downcast_ref::<io::Error>().map(io::Error::kind),
            Some(io::ErrorKind::ExecutableFileBusy),
            "{refused:#}"
        );

        let tries = Cell::new(0);
        let refused = spawn_unless_busy(
            || -> io::Result<()> {
                tries.set(tries.get() + 1);
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            },
            &cancel,
        )
        .await
        .unwrap_err();
        assert_eq!(tries.get(), 1, "another refusal was tried again");
        assert_eq!(
            refused.downcast_ref::<io::Error>().map(io::Error::kind),
            Some(io::ErrorKind::PermissionDenied)
        );

        let tries = Cell::new(0);
        let refused = spawn_unless_busy(
            || -> io::Result<()> {
                tries.set(tries.get() + 1);
                cancelling.send(true).unwrap();
                Err(busy())
            },
            &cancel,
        )
        .await
        .unwrap_err();
        assert_eq!(tries.get(), 1, "a cancelled build was started again");
        assert!(
            format!("{refused:#}").contains("build cancelled"),
            "{refused:#}"
        );
    }
}
