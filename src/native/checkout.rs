//! The native checkout: a clone of the project's remote that bot-hq keeps
//! under its own data folder, where native tasks start.
//!
//! **Why a second checkout.** The user's own checkout may carry the git hooks
//! bot-hq installs for its sessions, and those refuse a push that has no
//! session behind it. A native task has none. Rather than change a hook, each
//! project gets a checkout with no bot-hq hook in it, and the user's own is
//! not touched: nothing here writes into it.
//!
//! **What is never done to the native checkout.** No reset, no clean, no
//! checkout of another branch, no stash. `refresh` fetches, and moves the
//! default branch forward only when that is a plain fast-forward of a clean
//! tree that writes over no file of the checkout's own, ignored ones
//! included. Anything else is left exactly as it is and said: what is in the
//! tree is a task's work, or the user's.
//!
//! **One caller at a time per checkout.** A clone, a fetch and a
//! fast-forward of the same folder never overlap, and a clone is made in a
//! folder of its own beside the target, removed again if it fails or is
//! given up.
//!
//! **A checkout that would run a bot-hq hook is refused.** The hooks git
//! would run there are read through git itself (so `core.hooksPath` and a
//! template count), and one carrying the managed marker stops the checkout
//! from being used.
//!
//! **The clone commits as the user's checkout does.** The keys git makes an
//! author and a committer from (`user.*`, `author.*`, `committer.*`) are kept
//! in the clone's own configuration at what git resolves for the user's
//! checkout of the project ([`Checkouts::mirror_identity`]), and written
//! nowhere else: a clone left without them commits with whatever the user's
//! global configuration says, which for a repository with an identity of its
//! own is somebody else. Who a commit there is by is then asked of git
//! itself, and said as of that moment.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;

use crate::meeting::external::{clip_chars, run_bounded, Output};
use crate::native::claude_cli::task_env;
use crate::native::review::bring;

mod commit;
pub use commit::{added_lines, lock_identity, CommitPlace, Ident, IndexLock, Made, Refusal, Screens};

/// What a hook installed by bot-hq's policy layer carries.
const MANAGED_MARKER: &str = "managed-by: bot-hq policy-check";

/// What the native clone's own hooks carry ([`Checkouts::arm_hooks`]). It
/// does not contain [`MANAGED_MARKER`], so those hooks are never refused.
const NATIVE_MARKER: &str = "managed-by: bot-hq native-check";

/// The line a native check prints alone on stdout when the commit may go on
/// (`policy::hooks::NATIVE_PASSED`; the area does not read the policy layer,
/// so the words are kept here as well and a test holds the two together).
pub const NATIVE_PASSED: &str = "bot-hq native-check: passed";

/// The hooks the native clone carries, and the check each runs: git's
/// automatic merge runs `pre-merge-commit` instead of `pre-commit`, so it
/// runs the same screen. No `pre-push` (a task may push its own branch) and
/// no `post-commit`.
const NATIVE_HOOKS: [(&str, &str, bool); 3] =
    [("commit-msg", "native-commit-msg", true), ("pre-commit", "native-pre-commit", false), ("pre-merge-commit", "native-pre-commit", false)];

/// What the native clone's hooks run: this bot-hq program's `policy-check`
/// for the project, against the data folder its policy is read from.
#[derive(Debug, Clone)]
pub struct NativeHooks {
    pub exe: PathBuf,
    pub data_dir: PathBuf,
    pub project: String,
}

/// Quoted for `sh`: inside single quotes, a single quote closed, escaped and reopened.
fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// The script of the native hook `name` ([`NATIVE_HOOKS`]): the check's
/// stdout is taken, and the commit goes on only when the check exits 0 AND
/// says [`NATIVE_PASSED`] — an older bot-hq, a missing program or anything
/// else refuses it. What the check says on stderr reaches the committer.
pub fn native_hook_body(name: &str, hooks: &NativeHooks) -> Option<String> {
    let (_, check, takes_file) = NATIVE_HOOKS.iter().find(|(hook, _, _)| *hook == name)?;
    let file = if *takes_file { " \"$1\"" } else { "" };
    Some(format!(
        "#!/bin/sh\n\
         # {NATIVE_MARKER}\n\
         # Written by bot-hq for the native tasks of {project}; it rewrites this file. Do not edit it.\n\
         said=$({exe} policy-check {check} --data-dir {data} --project {project_q}{file}) || exit 1\n\
         [ \"$said\" = {passed} ] && exit 0\n\
         echo \"bot-hq native-check: BLOCKED — the check at \"{exe}\" did not confirm this commit (an older bot-hq?). Nothing was committed.\" >&2\n\
         exit 1\n",
        project = hooks.project.replace('\n', " "),
        exe = sh_quote(&hooks.exe.to_string_lossy()),
        data = sh_quote(&hooks.data_dir.to_string_lossy()),
        project_q = sh_quote(&hooks.project),
        passed = sh_quote(NATIVE_PASSED),
    ))
}

/// What [`Checkouts::arm_hooks`] did to each native hook.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Armed {
    pub written: Vec<String>,
    pub unchanged: Vec<String>,
}

/// The keys git makes a commit's author and committer from, beside its
/// environment: the general ones, and the ones for either of the two alone,
/// which win over them.
const IDENTITY_KEYS: [&str; 6] = ["user.name", "user.email", "author.name", "author.email", "committer.name", "committer.email"];

/// Those keys, as `git config --get-regexp` is asked for them.
const IDENTITY_PATTERN: &str = r"^(user|author|committer)\.(name|email)$";

/// Identity keys with their values, in the order git reads them.
type Settings = std::collections::HashMap<String, Vec<String>>;

/// The most of the user's local settings file that is read.
const MAX_SETTINGS_BYTES: u64 = 1_048_576;

/// A project's native checkout, ready to start tasks in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub path: PathBuf,
    /// The remote it was cloned from: the user's checkout's `origin`.
    pub remote_url: String,
    /// The remote's default branch, without `origin/`.
    pub default_branch: String,
}

/// What a refresh found, and what it did to the default branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tree {
    /// Clean, on the default branch, already at the remote's commit.
    Current,
    /// Clean, on the default branch, and moved forward to the remote's commit.
    FastForwarded { from: String },
    /// Left exactly as it was, and why.
    Left { why: String },
}

/// Where a task started now would branch from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base {
    /// The remote's default branch.
    pub branch: String,
    /// The commit `origin/<branch>` points at after the fetch.
    pub commit: String,
    /// The checkout's own `HEAD` after the refresh.
    pub head: String,
    pub tree: Tree,
}

/// Where git has one part of an identity (a name or an address) from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The user's checkout of the project sets it in its own configuration:
    /// the repository's own.
    Repository,
    /// The user's git configuration outside the repository gives it (global
    /// or system; a conditional include counted).
    User,
    /// No configuration sets it: git made it up from the system account.
    Nowhere,
}

/// Who git says a commit made in the native checkout is by: its author, or
/// its committer. The name and the address are git's own words for them
/// (`git var`), not a configuration value read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Who {
    pub name: String,
    pub email: String,
    pub name_from: Source,
    pub email_from: Source,
}

impl Who {
    fn shown(&self) -> String {
        format!("`{} <{}>`", self.name, self.email)
    }

    /// Where it comes from, in words that stand in a parenthesis.
    fn from(&self) -> &'static str {
        use Source::{Nowhere, Repository, User};
        match (self.name_from, self.email_from) {
            (Repository, Repository) => "the repository's own identity",
            (User, User) => "the user's git identity: the project's checkout sets none of its own",
            (Repository, User) => "the name is the repository's own; the address comes from the user's git configuration",
            (User, Repository) => "the address is the repository's own; the name comes from the user's git configuration",
            (Nowhere, Nowhere) => "configured nowhere: git made both up from the system account",
            (Nowhere, Repository) => "the address is the repository's own; no name is configured, and git made one up from the system account",
            (Nowhere, User) => "the address comes from the user's git configuration; no name is configured, and git made one up from the system account",
            (Repository, Nowhere) => "the name is the repository's own; no address is configured, and git made one up from the system account",
            (User, Nowhere) => "the name comes from the user's git configuration; no address is configured, and git made one up from the system account",
        }
    }
}

/// What git gives a commit made in the native checkout, once the identity
/// of the user's checkout is mirrored into it
/// ([`Checkouts::mirror_identity`]): the author and the committer, each as
/// git itself says it at that moment, or git's own words for why it would
/// not commit. True of the moment it was read: the clone's configuration is
/// shared by every task of the project and mirrored again before each start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub author: Result<Who, String>,
    pub committer: Result<Who, String>,
}

impl Identity {
    /// For whoever starts a task: who git says its commits are by as things
    /// stand, and where that comes from. One clause with no capital and no
    /// full stop: its caller says when it was read. The author and the
    /// committer are both said where they differ (`author.*` and
    /// `committer.*` settings win over `user.*` for one of them alone).
    pub fn words(&self) -> String {
        match (&self.author, &self.committer) {
            (Ok(author), Ok(committer)) if (&author.name, &author.email) == (&committer.name, &committer.email) => {
                format!("commits carry {} ({})", author.shown(), author.from())
            }
            (Ok(author), Ok(committer)) => format!("commits carry {} as author ({}) and {} as committer ({})", author.shown(), author.from(), committer.shown(), committer.from()),
            (Err(why), _) | (_, Err(why)) => format!("git would refuse to commit here: {why}"),
        }
    }
}

/// The user's untracked `.claude/settings.local.json`, as found.
#[derive(Debug, Clone, PartialEq)]
pub enum LocalSettings {
    /// There is no such file.
    None,
    /// The file's JSON object.
    Some(Value),
    /// A file is there and could not be used. Reported, not fatal.
    Broken(String),
}

/// Read the user's local Claude settings for a project. The file is only
/// read: nothing is written into the user's checkout.
pub fn local_settings(user_repo: &Path) -> LocalSettings {
    let file = user_repo.join(".claude").join("settings.local.json");
    let shown = file.display();
    let meta = match std::fs::metadata(&file) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return LocalSettings::None,
        Err(e) => return LocalSettings::Broken(format!("{shown} could not be looked at: {e}")),
    };
    if !meta.is_file() {
        return LocalSettings::Broken(format!("{shown} is not a file"));
    }
    if meta.len() > MAX_SETTINGS_BYTES {
        return LocalSettings::Broken(format!("{shown} is {} bytes, over the 1 MiB that is read", meta.len()));
    }
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) => return LocalSettings::Broken(format!("{shown} could not be read: {e}")),
    };
    // The reasons name the place of a fault, never the file's text: it can
    // hold the user's own values.
    match serde_json::from_str::<Value>(&text) {
        Ok(settings @ Value::Object(_)) => LocalSettings::Some(settings),
        Ok(_) => LocalSettings::Broken(format!("{shown} is not a JSON object")),
        Err(e) => LocalSettings::Broken(format!("{shown} is not JSON (line {}, column {})", e.line(), e.column())),
    }
}

/// Where a project's native checkout lives under the area's folder. A project
/// name that cannot be a folder name is refused, not altered.
pub fn dest_under(native_dir: &Path, project: &str) -> Result<PathBuf> {
    let plain = !project.is_empty()
        && project.len() <= 100
        && !project.starts_with('.')
        && project.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    ensure!(plain, "the project name {project:?} cannot be used as a folder name for its native checkout");
    Ok(checkouts_under(native_dir).join(project))
}

/// The one folder under the area's own that holds every project's native
/// checkout. It is bot-hq's own place: what is read for a task from a
/// checkout is reached by walking down from here.
pub fn checkouts_under(native_dir: &Path) -> PathBuf {
    native_dir.join("checkouts")
}

/// The one folder under the area's own that holds the worktrees bot-hq makes
/// for runs it starts itself (a Codex worker's): `<native>/worktrees`, one
/// folder per project, one per run. A Claude Code run's worktree is made by
/// Claude Code and is not here.
pub fn run_worktrees_under(native_dir: &Path) -> PathBuf {
    native_dir.join("worktrees")
}

/// Whether `name` can be one folder (a project's, a run's) as it stands.
pub(crate) fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with(['.', '-'])
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Where the worktree of the run named `run` of `project` lives. A name that
/// cannot be a folder name is refused, not altered.
pub fn run_worktree_under(native_dir: &Path, project: &str, run: &str) -> Result<PathBuf> {
    ensure!(plain_name(project), "the project name {project:?} cannot be used as a folder name for a run's worktree");
    ensure!(plain_name(run), "the run name {run:?} cannot be used as a folder name for its worktree");
    Ok(run_worktrees_under(native_dir).join(project).join(run))
}

/// A run's branch: `bhq/` and then one plain name (no further `/`, nothing
/// git would read as an option or a range).
pub fn run_branch_ok(branch: &str) -> bool {
    branch.strip_prefix("bhq/").is_some_and(|rest| plain_name(rest) && !rest.contains(".."))
}

/// The file a run's report is: kept when the run's worktree goes, and the one
/// untracked file whose presence alone does not keep a worktree.
pub const REPORT_FILE: &str = "REPORT.md";

/// A run's own linked worktree, as made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunWorktree {
    pub path: PathBuf,
    pub branch: String,
    /// The full commit it was made at; its `HEAD` was that commit after.
    pub base: String,
}

/// What became of a run's worktree when its removal was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removal {
    /// Removed by git, its branch kept. `report_removed`: the run's report,
    /// already kept elsewhere and the same bytes, was the one pending file
    /// and was deleted first.
    Removed { report_removed: bool },
    /// The folder was not there (removed before; a retry after a removal
    /// whose later steps were still owed).
    Gone,
    /// Left as it is, with every file in it, and why.
    Kept { why: String },
}

/// Settings for one git command bot-hq runs on the host in a run's
/// worktree: no hook and no file-system monitor runs for it. The rest of the
/// clone's configuration is left as it is.
fn host_only(root: &Path) -> Result<Vec<OsString>> {
    // A hooks folder that holds nothing and cannot be made to.
    #[cfg(unix)]
    let hooks = PathBuf::from("/dev/null");
    #[cfg(not(unix))]
    let hooks = {
        let none = root.join(".no-hooks");
        ensure!(std::fs::symlink_metadata(&none).is_err(), "{} exists; it must not", none.display());
        none
    };
    #[cfg(unix)]
    let _ = root;
    let mut set = OsString::from("core.hooksPath=");
    set.push(hooks.as_os_str());
    Ok(vec!["-c".into(), set, "-c".into(), "core.fsmonitor=false".into()])
}

/// Whether `git worktree list --porcelain -z` output registers a worktree
/// at `dest` (the same folder) on `refs/heads/<branch>`.
fn registered_on(listed: &str, dest: &Path, branch: &str) -> bool {
    let want = format!("refs/heads/{branch}");
    listed.split("\0\0").any(|entry| {
        let mut fields = entry.split('\0').filter(|f| !f.is_empty());
        let Some(path) = fields.next().and_then(|f| f.strip_prefix("worktree ")) else { return false };
        same_dir(Path::new(path), dest) && fields.any(|f| f.strip_prefix("branch ") == Some(want.as_str()))
    })
}

/// Whether `dest` lies strictly under `root`, named by plain steps only.
fn under_by_plain_steps(root: &Path, dest: &Path) -> Result<()> {
    ensure!(dest.is_absolute() && root.is_absolute(), "a run's worktree is named by an absolute path");
    let rest = dest.strip_prefix(root).with_context(|| format!("{} is not under {}", dest.display(), root.display()))?;
    ensure!(
        rest.components().next().is_some() && rest.components().all(|c| matches!(c, std::path::Component::Normal(_))),
        "{} is not under {} by plain folder names",
        dest.display(),
        root.display()
    );
    Ok(())
}

/// Whether the folders from `root` (which must exist) down to `path` are
/// real folders: no link anywhere on the way.
pub(crate) fn no_link_on_the_way(root: &Path, path: &Path) -> Result<()> {
    let rest = path.strip_prefix(root).with_context(|| format!("{} is not under {}", path.display(), root.display()))?;
    let mut at = root.to_path_buf();
    let meta = std::fs::symlink_metadata(&at).with_context(|| format!("reading {}", at.display()))?;
    ensure!(meta.file_type().is_dir(), "{} is not a folder", at.display());
    for part in rest.components() {
        at.push(part);
        let meta = std::fs::symlink_metadata(&at).with_context(|| format!("reading {}", at.display()))?;
        ensure!(meta.file_type().is_dir(), "{} is a link or not a folder; nothing is made through it", at.display());
    }
    Ok(())
}

/// Make the folders from `root` down to `dir` that are missing, each for this
/// user only, and check every one on the way is a real folder: a link is
/// never followed, made through or made private (that would change the
/// folder it points at). `root`'s own parent must exist.
fn private_dirs_down(root: &Path, dir: &Path) -> Result<()> {
    let rest = dir.strip_prefix(root).with_context(|| format!("{} is not under {}", dir.display(), root.display()))?;
    let mut at = root.to_path_buf();
    let step = |at: &Path| -> Result<()> {
        match std::fs::symlink_metadata(at) {
            Ok(meta) => ensure!(meta.file_type().is_dir(), "{} is a link or not a folder; nothing is made through it", at.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let mut make = std::fs::DirBuilder::new();
                #[cfg(unix)]
                std::os::unix::fs::DirBuilderExt::mode(&mut make, 0o700);
                make.create(at).with_context(|| format!("creating {}", at.display()))?;
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", at.display())),
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o700)).with_context(|| format!("making {} private", at.display()))?;
        }
        Ok(())
    };
    step(&at)?;
    for part in rest.components() {
        ensure!(matches!(part, std::path::Component::Normal(_)), "{} names a folder by a relative step", dir.display());
        at.push(part);
        step(&at)?;
    }
    Ok(())
}

/// Time limits: for a command that touches no network, for a fetch, for a clone.
const LOCAL: Duration = Duration::from_secs(30);
const FETCH: Duration = Duration::from_secs(180);
const CLONE: Duration = Duration::from_secs(900);

/// Whether two existing folders are one.
pub(crate) fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Make `path` executable by everyone who may read it (0755), unless it is already.
fn executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path).with_context(|| format!("reading the mode of {}", path.display()))?.permissions().mode();
        if mode & 0o777 != 0o755 {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).with_context(|| format!("making {} executable", path.display()))?;
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// A folder a clone is being made in. It is removed again unless the clone
/// was put in place: when the clone fails, and when the caller gives up
/// waiting (the future is dropped, which also stops git).
struct Staging {
    path: PathBuf,
    placed: bool,
}

impl Drop for Staging {
    fn drop(&mut self) {
        if self.placed {
            return;
        }
        // git has been told to stop by now, but may be part way through
        // making a file: a first sweep can find the folder filled again.
        for _ in 0..5 {
            let _ = std::fs::remove_dir_all(&self.path);
            if std::fs::symlink_metadata(&self.path).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Runs git for the native checkouts.
pub struct Checkouts {
    env: Vec<(OsString, OsString)>,
    /// One owner at a time per checkout: a clone, a fetch and a fast-forward
    /// of the same folder never overlap, whoever asks.
    owners: std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<tokio::sync::Mutex<()>>>>,
}

impl Default for Checkouts {
    fn default() -> Self {
        Self::new()
    }
}

impl Checkouts {
    /// git with the same short list of the app's variables a `claude` command
    /// gets, and no prompt on a terminal: a remote that wants a password
    /// fails instead of waiting for one.
    pub fn new() -> Self {
        Self::with_env(task_env(std::env::vars_os()))
    }

    pub fn with_env(env: impl IntoIterator<Item = (OsString, OsString)>) -> Self {
        let mut env: Vec<(OsString, OsString)> = env.into_iter().collect();
        env.push(("GIT_TERMINAL_PROMPT".into(), "0".into()));
        Self { env, owners: Default::default() }
    }

    /// Wait to be the one caller working on the checkout at `dest`.
    pub(crate) async fn own(&self, dest: &Path) -> tokio::sync::OwnedMutexGuard<()> {
        let owner = {
            let mut owners = self.owners.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            owners.entry(dest.to_path_buf()).or_default().clone()
        };
        owner.lock_owned().await
    }

    /// Run git in `cwd`: everything it came to. An error when it could not
    /// be run or did not finish in time.
    async fn out<I, S>(&self, cwd: &Path, args: I, limit: Duration) -> Result<Output>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut cmd = crate::process::tokio_command("git");
        cmd.current_dir(cwd).args(args).env_clear().envs(self.env.iter().map(|(name, value)| (name, value)));
        run_bounded(cmd, 1024 * 1024, limit).await.context("git")
    }

    /// Run git in `cwd`: its exit code, its trimmed output, and the first
    /// line of what it said on failure. An error when it could not be run or
    /// did not finish in time.
    async fn run<I, S>(&self, cwd: &Path, args: I, limit: Duration) -> Result<(Option<i32>, String, String)>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let out = self.out(cwd, args, limit).await?;
        let reason = out.reason();
        Ok((out.code, String::from_utf8_lossy(&out.stdout).trim().to_string(), reason))
    }

    /// Run git in `cwd`; its trimmed output when it exits with 0.
    async fn git<I, S>(&self, cwd: &Path, args: I, limit: Duration) -> Result<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        match self.run(cwd, args, limit).await? {
            (Some(0), out, _) => Ok(out),
            (_, _, reason) => bail!("git: {reason}"),
        }
    }

    /// Clone `remote_url` to `dest`: into a folder beside it first, so `dest`
    /// is either absent or a whole clone.
    async fn clone_into(&self, remote_url: &str, dest: &Path) -> Result<()> {
        let (Some(parent), Some(name)) = (dest.parent(), dest.file_name()) else {
            bail!("{} cannot hold a checkout", dest.display());
        };
        crate::native::db::private_dir(parent)?;
        // A folder no other attempt has, so this one removes only its own.
        let mut beside = name.to_os_string();
        beside.push(format!(".cloning-{}", uuid::Uuid::new_v4().simple()));
        let mut staging = Staging { path: parent.join(beside), placed: false };
        let args =
            [OsStr::new("clone"), OsStr::new("--quiet"), OsStr::new("--"), OsStr::new(remote_url), staging.path.as_os_str()];
        self.git(parent, args, CLONE).await.with_context(|| format!("cloning {remote_url}"))?;
        std::fs::rename(&staging.path, dest).with_context(|| format!("placing the clone of {remote_url} at {}", dest.display()))?;
        staging.placed = true;
        Ok(())
    }

    /// The remote's default branch, as the checkout has it.
    async fn default_branch(&self, checkout: &Path) -> Result<String> {
        let head = self
            .git(checkout, ["symbolic-ref", "--short", "refs/remotes/origin/HEAD"], LOCAL)
            .await
            .context("the remote names no default branch (is it empty?)")?;
        match head.strip_prefix("origin/") {
            Some(branch) if !branch.is_empty() => Ok(branch.to_string()),
            _ => bail!("the remote's default branch reads as {head:?}"),
        }
    }

    async fn refuse_managed_hooks(&self, checkout: &Path) -> Result<()> {
        let hooks = self.managed_hooks(checkout).await?;
        let listed: Vec<String> = hooks.iter().map(|hook| hook.display().to_string()).collect();
        ensure!(
            hooks.is_empty(),
            "git would run bot-hq's own hooks in {} ({}). They refuse what a native task does, so no task is started there",
            checkout.display(),
            listed.join(", ")
        );
        Ok(())
    }

    /// The project's native checkout at `dest`, cloned from the `origin` of
    /// the user's checkout when it is not there yet. Refused when the folder
    /// is something else, when its remote is another one, or when git would
    /// run a bot-hq hook in it.
    pub async fn ensure(&self, user_repo: &Path, dest: &Path) -> Result<Checkout> {
        let _owner = self.own(dest).await;
        let remote_url = self.git(user_repo, ["remote", "get-url", "origin"], LOCAL).await.with_context(|| {
            format!("the project's checkout at {} has no `origin` remote to clone from", user_repo.display())
        })?;
        ensure!(!remote_url.is_empty(), "the `origin` remote of {} has no address", user_repo.display());
        if std::fs::symlink_metadata(dest).is_err() {
            self.clone_into(&remote_url, dest).await?;
        }
        // Whatever is at `dest` must be this project's checkout, and nothing else.
        let top = self
            .git(dest, ["rev-parse", "--show-toplevel"], LOCAL)
            .await
            .with_context(|| format!("{} is not a git checkout; it is left as it is", dest.display()))?;
        ensure!(same_dir(Path::new(&top), dest), "{} is not a checkout of its own; it is left as it is", dest.display());
        let its_remote = self.git(dest, ["remote", "get-url", "origin"], LOCAL).await.unwrap_or_default();
        ensure!(
            its_remote == remote_url,
            "the checkout at {} is of {its_remote:?}, and the project's remote is {remote_url:?}; it is left as it is",
            dest.display()
        );
        self.refuse_managed_hooks(dest).await?;
        let default_branch = self.default_branch(dest).await?;
        Ok(Checkout { path: dest.to_path_buf(), remote_url, default_branch })
    }

    /// The hooks git would run in `checkout` that bot-hq's policy layer
    /// installed.
    pub async fn managed_hooks(&self, checkout: &Path) -> Result<Vec<PathBuf>> {
        // Asked of git, so a hooks path set in any configuration is the one read.
        let dir = self.git(checkout, ["rev-parse", "--git-path", "hooks"], LOCAL).await?;
        let dir = checkout.join(dir);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e).with_context(|| format!("reading the hooks in {}", dir.display())),
        };
        let mut managed = Vec::new();
        for entry in entries.flatten() {
            use std::io::Read;
            let path = entry.path();
            let mut start = Vec::new();
            // A hook may be a link to a script elsewhere: what it leads to is what runs.
            if let Ok(file) = std::fs::File::open(&path) {
                let _ = file.take(64 * 1024).read_to_end(&mut start);
            }
            if String::from_utf8_lossy(&start).contains(MANAGED_MARKER) {
                managed.push(path);
            }
        }
        managed.sort();
        Ok(managed)
    }

    /// Put the native hooks ([`NATIVE_HOOKS`]) in the folder git reads the
    /// checkout's hooks from, which every worktree of it shares, so a commit
    /// a task makes there itself is screened by the project's policy as
    /// `task_commit` screens one. A hook of its own that is not what this
    /// build writes is rewritten (in a file beside it, then put in place, so
    /// a commit under way reads one whole script); one that is is left, and
    /// made executable again if it lost that. Refused, with nothing written:
    /// a hooks folder git reads from somewhere else than the checkout's own
    /// git folder (a `core.hooksPath` other repositories may read), a hooks
    /// folder that is a link, and a file at a hook's name that bot-hq's
    /// native hooks did not write (it is kept as it is).
    pub async fn arm_hooks(&self, checkout: &Path, hooks: &NativeHooks) -> Result<Armed> {
        let _owner = self.own(checkout).await;
        // The folder named is itself a folder, not a link that leads to another checkout (the
        // user's own, say: EYES b907ed37).
        let a_folder = std::fs::symlink_metadata(checkout).map(|meta| meta.is_dir()).unwrap_or(false);
        ensure!(a_folder, "{} is not a folder of its own (missing, or a link); bot-hq writes no hook for it, so no task is started", checkout.display());
        // The folder named is the clone itself, with a git folder of its own in it: a path read
        // from the planner's records is not taken on git's word, which would find a repository
        // above it or a `.git` file leading anywhere (EYES 07f7fdab).
        let own_git = checkout.join(".git");
        let real_dir = std::fs::symlink_metadata(&own_git).map(|meta| meta.is_dir()).unwrap_or(false);
        ensure!(real_dir, "{} has no git folder of its own (`.git` is missing, a file or a link); bot-hq writes no hook for it, so no task is started", checkout.display());
        let top = self.git(checkout, ["rev-parse", "--show-toplevel"], LOCAL).await?;
        ensure!(same_dir(Path::new(&top), checkout), "{} is not the top of its checkout; bot-hq writes no hook for it, so no task is started", checkout.display());
        let common = checkout.join(self.git(checkout, ["rev-parse", "--git-common-dir"], LOCAL).await?);
        let common = common.canonicalize().with_context(|| format!("finding the git folder of {}", checkout.display()))?;
        ensure!(
            own_git.canonicalize().ok().as_deref() == Some(common.as_path()),
            "git keeps the repository of {} at {}, not in its own `.git`; bot-hq writes no hook for it, so no task is started",
            checkout.display(),
            common.display()
        );
        // Any hooks path set: a relative one is read from wherever git runs, so a worktree of
        // the clone would look in a folder of its own and run nothing (EYES 8af49cf1).
        let set = self.run(checkout, ["config", "--get-all", "core.hooksPath"], LOCAL).await?;
        match set {
            (Some(1), _, _) => {}
            (Some(0), paths, _) => bail!(
                "git is set to read the hooks of {} from {paths:?} (`core.hooksPath`), not the clone's own folder that every worktree of it shares; bot-hq writes no hook there, so no task is started until the setting is gone",
                checkout.display()
            ),
            (_, _, reason) => bail!("git: {reason}"),
        }
        self.refuse_managed_hooks(checkout).await?;
        let dir = checkout.join(self.git(checkout, ["rev-parse", "--git-path", "hooks"], LOCAL).await?);
        match std::fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                bail!("git reads the hooks of {} from {}, which is not a folder of its own; bot-hq writes no hook there, so no task is started", checkout.display(), dir.display())
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("reading {}", dir.display())),
        }
        let parent_ok = dir.parent().and_then(|parent| parent.canonicalize().ok()).is_some_and(|parent| parent == common);
        ensure!(
            parent_ok && dir.file_name() == Some(OsStr::new("hooks")),
            "git reads the hooks of {} from {}, outside its own git folder {}; bot-hq writes no hook there (other repositories may read it), so no task is started",
            checkout.display(),
            dir.display(),
            common.display()
        );
        let mut found = Vec::new();
        for (name, _, _) in NATIVE_HOOKS {
            let path = dir.join(name);
            let body = native_hook_body(name, hooks).expect("a native hook");
            let held = match std::fs::symlink_metadata(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
                Ok(meta) if !meta.is_file() => bail!("{} is not a file bot-hq wrote; it is kept, and no task is started until it is gone", path.display()),
                Ok(_) => Some(std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?),
            };
            if let Some(held) = &held {
                ensure!(
                    String::from_utf8_lossy(held).contains(NATIVE_MARKER),
                    "{} is a hook bot-hq did not write; a task's commits there could not be screened by the project's policy, so it is kept as it is and no task is started until it is gone",
                    path.display()
                );
            }
            found.push((name, path, body, held));
        }
        std::fs::create_dir_all(&dir).with_context(|| format!("making {}", dir.display()))?;
        let mut armed = Armed::default();
        for (name, path, body, held) in found {
            if held.as_deref() == Some(body.as_bytes()) {
                executable(&path)?;
                armed.unchanged.push(name.to_string());
                continue;
            }
            let beside = dir.join(format!(".{name}.bot-hq-{}", uuid::Uuid::new_v4().simple()));
            let placed = std::fs::write(&beside, &body).with_context(|| format!("writing {}", beside.display())).and_then(|()| executable(&beside)).and_then(|()| {
                std::fs::rename(&beside, &path).with_context(|| format!("placing {}", path.display()))
            });
            if placed.is_err() {
                let _ = std::fs::remove_file(&beside);
            }
            placed?;
            armed.written.push(name.to_string());
        }
        Ok(armed)
    }

    /// Give the native checkout the identity the user's checkout of the
    /// project commits with, and say who git then makes a commit there by.
    ///
    /// For each of the keys git makes an author and a committer from
    /// ([`IDENTITY_KEYS`]: `user.*`, and `author.*` and `committer.*`, which
    /// win over it for one of the two alone), what git resolves in the
    /// user's checkout (its own configuration first, then the user's global
    /// and system configuration, conditional includes counted) is set in the
    /// clone's own configuration (`--local`) as its one value, changed there
    /// when it differs, and unset there when the user's checkout resolves
    /// none. So the clone commits as the project's checkout does, whatever
    /// configuration outside the repository a session's own environment
    /// reads, and whatever the user's configuration gives the project's
    /// folder alone. Nothing else is written: no global configuration,
    /// nothing in the user's checkout (which is only read), no other key (no
    /// signing key). A worktree made under the clone shares its
    /// configuration, so a task's commits carry what is mirrored here: the
    /// commits of every task of the project, also of one that was started
    /// before a later mirroring changed something.
    ///
    /// Then git itself is asked who a commit made in the clone is by, its
    /// author and its committer (`git var`), and that is what is said
    /// ([`Identity`]): never a value of one key read back, which says
    /// nothing of a key that wins over it (EYES 72ccccb5). git is run with
    /// the short list of variables a `claude` command gets
    /// ([`Checkouts::new`]): what a session's own shell exports on top of
    /// that (`GIT_AUTHOR_NAME`, …) is not seen here, and wins over any
    /// configuration, as it does for every commit.
    pub async fn mirror_identity(&self, user_repo: &Path, checkout: &Path) -> Result<Identity> {
        let _owner = self.own(checkout).await;
        // What the user's checkout sets itself (a file its own configuration includes counts),
        // what git resolves there from wherever, and what the clone has of its own.
        let own = self.identity_keys(user_repo, &["--local", "--includes"]).await.context("reading the identity the project's checkout sets itself")?;
        let wanted = self.identity_keys(user_repo, &[]).await.context("reading the identity git resolves in the project's checkout")?;
        let has = self.identity_keys(checkout, &["--local"]).await.context("reading the identity in the native checkout")?;
        for key in IDENTITY_KEYS {
            // Of several values git uses the last; the clone is left with that one alone.
            let (wanted, has) = (wanted.get(key).and_then(|values| values.last()), has.get(key).map(Vec::as_slice).unwrap_or_default());
            match wanted {
                Some(wanted) if has == std::slice::from_ref(wanted) => {}
                Some(wanted) => {
                    self.git(checkout, ["config", "--local", "--replace-all", key, wanted], LOCAL).await.with_context(|| format!("setting {key} in the native checkout"))?;
                }
                None if has.is_empty() => {}
                None => {
                    self.git(checkout, ["config", "--local", "--unset-all", key], LOCAL).await.with_context(|| format!("unsetting {key} in the native checkout"))?;
                }
            }
        }
        // What git resolves in the clone now: where each part of what it says comes from.
        let carried = self.identity_keys(checkout, &[]).await.context("reading the identity git resolves in the native checkout")?;
        Ok(Identity { author: self.who(checkout, "author", &carried, &own).await?, committer: self.who(checkout, "committer", &carried, &own).await? })
    }

    /// The identity keys as `git config <scope>` gives them in `repo`: each
    /// with its values in the order git reads them, the last being the one
    /// git uses. No scope: as git resolves them there, from every
    /// configuration it reads. A key nothing sets is not in what is returned.
    async fn identity_keys(&self, repo: &Path, scope: &[&str]) -> Result<Settings> {
        let args: Vec<&str> = ["config"].into_iter().chain(scope.iter().copied()).chain(["--null", "--get-regexp", IDENTITY_PATTERN]).collect();
        let out = self.out(repo, args, LOCAL).await?;
        match out.code {
            Some(0) => {}
            // Nothing read there sets any of them.
            Some(1) => return Ok(Settings::new()),
            _ => bail!("git: {}", out.reason()),
        }
        let mut found = Settings::new();
        // One record for each value: the key, a line break, the value, a NUL. (A key written with no
        // value has no line break; git refuses it for an identity, and it is taken as empty here.)
        for record in String::from_utf8_lossy(&out.stdout).split('\0').filter(|record| !record.is_empty()) {
            let (key, value) = record.split_once('\n').unwrap_or((record, ""));
            found.entry(key.to_string()).or_default().push(value.to_string());
        }
        Ok(found)
    }

    /// Who git says a commit made in `checkout` now is by, for one of the
    /// two (`role`: `author` or `committer`): asked of git itself, which
    /// knows which setting wins over which, and what it makes up from the
    /// system account where nothing is set. `Err`: its last word on why it
    /// would not commit. Where each part comes from is read off `carried`
    /// (what git resolves in the clone) and `own` (what the user's checkout
    /// sets itself).
    async fn who(&self, checkout: &Path, role: &str, carried: &Settings, own: &Settings) -> Result<Result<Who, String>> {
        let var = format!("GIT_{}_IDENT", role.to_ascii_uppercase());
        let out = self.out(checkout, ["var", var.as_str()], LOCAL).await?;
        if out.code != Some(0) {
            // Its last line that begins `fatal:` is the reason; what stands before it is advice.
            let why = out.stderr.lines().rev().find_map(|line| line.trim().strip_prefix("fatal: ")).map(str::to_string).unwrap_or_else(|| out.reason());
            return Ok(Err(clip_chars(&why, 300)));
        }
        let said = String::from_utf8_lossy(&out.stdout);
        // `Name <address> <seconds> <zone>`: git leaves no `<` and no `>` in a name or an address.
        let Some((name, email)) = said.rsplit_once('>').and_then(|(who, _)| who.rsplit_once(" <")) else {
            bail!("git var {var} gave what is no identity");
        };
        // The value git uses of a key: the last, and an empty one counts as none.
        let used = |settings: &Settings, key: &str| settings.get(key).and_then(|values| values.last()).filter(|value| !value.is_empty()).cloned();
        // The key git has a part from: the one for this role alone where it is set, the general one otherwise.
        let from = |part: &str| match [format!("{role}.{part}"), format!("user.{part}")].into_iter().find_map(|key| used(carried, &key).map(|value| (key, value))) {
            None => Source::Nowhere,
            Some((key, value)) if used(own, &key).as_ref() == Some(&value) => Source::Repository,
            Some(_) => Source::User,
        };
        Ok(Ok(Who { name: name.to_string(), email: email.to_string(), name_from: from("name"), email_from: from("email") }))
    }

    /// The default follows the project's published branch. A project can opt
    /// into committed local main in its own Git config; its native clone then
    /// imports objects locally and disables pushes to origin before launch.
    ///
    /// The project's checkout is read and served with a review's settings
    /// ([`bring`]): no hook, no file-system monitor and no other program its
    /// configuration names runs for it, and neither the user's nor the
    /// system's git configuration is read. The opt-in key is the
    /// repository's own, so it is found as before.
    pub async fn task_base(&self, user: &Path, checkout: &Path) -> Result<(Base, bool)> {
        let asked = bring::git(user, &["config", "--local", "--get-all", "bothq.taskBase"].map(OsStr::new), LOCAL).await.context("reading the project's task base")?;
        match (asked.code, String::from_utf8_lossy(&asked.stdout).trim()) {
            (Some(1), _) => return Ok((self.refresh(checkout, None).await?, false)),
            (Some(0), "local-main") => {}
            (Some(0), _) => bail!("unsupported bothq.taskBase in the registered project's local Git config"),
            _ => bail!("could not read the project's task base: {}", asked.reason()),
        }

        let _owner = self.own(checkout).await;
        self.refuse_managed_hooks(checkout).await?;
        ensure!(self.git(checkout, ["remote"], LOCAL).await? == "origin",
            "local-main expects only origin in the native checkout; its remotes were left intact");
        match self.run(checkout, ["config","--get-all","remote.origin.pushurl"], LOCAL).await? {
            (Some(1), _, _) => {
                self.git(checkout, ["config","--local","remote.origin.pushurl","/dev/null"], LOCAL).await?;
            }
            (Some(0), value, _) if value == "/dev/null" => {}
            _ => bail!("local-main requires origin pushes disabled in the native checkout; its existing push configuration was preserved"),
        }
        ensure!(self.git(checkout, ["remote","get-url","--push","--all","origin"], LOCAL).await? == "/dev/null",
            "origin's effective push URL must be disabled for a local-main task");

        let source = user.canonicalize().context("locating the registered checkout")?;
        let main = bring::git(&source, &["rev-parse", "--verify", "refs/heads/main^{commit}"].map(OsStr::new), LOCAL).await
            .context("reading committed main from the registered local repository")?;
        ensure!(main.code == Some(0), "reading committed main from the registered local repository: {}", main.reason());
        let commit = String::from_utf8_lossy(&main.stdout).trim().to_string();
        // The commit just read, by its id: a commit made there meanwhile changes nothing.
        let fetched = bring::fetch_commit(checkout, &source, &commit).await.context("fetching committed main from the registered local repository")?;
        ensure!(fetched.code == Some(0), "fetching committed main from the registered local repository: {}", fetched.reason());
        let held = self.git(checkout, ["rev-parse", "--verify", &format!("{commit}^{{commit}}")], LOCAL).await?;
        ensure!(held == commit, "the native checkout does not hold local main's commit {commit}");
        let before = self.git(checkout, ["rev-parse","--verify","HEAD"], LOCAL).await?;
        let tree = self.settle(checkout, "main", &commit, &commit, &before).await?;
        let head = self.git(checkout, ["rev-parse","--verify","HEAD"], LOCAL).await?;
        ensure!(matches!(tree, Tree::Left { .. }) || head == commit, "native checkout did not settle at the selected local commit");
        Ok((Base {branch:"main".into(),commit,head,tree},true))
    }

    /// Make a run's own linked worktree of `checkout` at `dest`, on a new
    /// branch `branch` at the full commit `base`. `dest` must not exist and
    /// must lie under `root` (the area's [`run_worktrees_under`]), reached
    /// through real folders only; its folders are made private. After the
    /// add, the worktree is checked: its top is `dest`, its `HEAD` is
    /// `base`, git would run no bot-hq hook in it, and its commit identity
    /// is the checkout's (a linked worktree shares the clone's configuration,
    /// which [`Self::mirror_identity`] keeps at the user's). A worktree made
    /// and then found wrong is removed again; a branch is never reused.
    pub async fn add_run_worktree(&self, checkout: &Path, root: &Path, dest: &Path, branch: &str, base: &str) -> Result<RunWorktree> {
        ensure!(run_branch_ok(branch), "{branch:?} is not a run's branch (`bhq/<name>`)");
        ensure!(base.len() == 40 && base.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()), "{base:?} is not a full commit id");
        under_by_plain_steps(root, dest)?;
        let _owner = self.own(checkout).await;
        // Read only now, as the one caller working on the checkout: nothing
        // at `dest` and no such branch, so what the add makes is this call's.
        match std::fs::symlink_metadata(dest) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => bail!("{} is there already; it is left as it is", dest.display()),
            Err(e) => return Err(e).with_context(|| format!("reading {}", dest.display())),
        }
        let taken = self.run(checkout, ["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")], LOCAL).await?;
        ensure!(taken.0 == Some(1) && taken.1.is_empty(), "the branch {branch} is there already; a run's branch is never reused");
        self.refuse_managed_hooks(checkout).await?;
        let found = self.git(checkout, ["rev-parse", "--verify", "--quiet", &format!("{base}^{{commit}}")], LOCAL).await;
        ensure!(found.as_deref().ok() == Some(base), "the native checkout has no commit {base}");
        let parent = dest.parent().context("a run's worktree has no folder above it")?;
        private_dirs_down(root, parent)?;
        // The checkout is made here, on the host, before any worker sandbox
        // exists: no hook of the clone's (its own or a configured hooks
        // folder) and no file-system monitor runs for it. The clone's other
        // configuration stands; a checkout filter it names is the user's
        // own (`.gitattributes` in a tree only names a driver, which the
        // configuration must define), run as for the user's own checkout.
        let mut args = host_only(root)?;
        args.extend(["worktree", "add", "--quiet", "-b", branch, "--"].map(OsString::from));
        args.push(dest.as_os_str().to_owned());
        args.push(OsString::from(base));
        let added = self.git(checkout, &args, LOCAL).await.with_context(|| format!("making the run's worktree at {}", dest.display()));
        let made = RunWorktree { path: dest.to_path_buf(), branch: branch.to_string(), base: base.to_string() };
        let checked = match added {
            Ok(_) => self.check_run_worktree(checkout, &made).await,
            Err(failed) => Err(failed),
        };
        if let Err(wrong) = checked {
            // `dest` and the branch were absent when this call took the
            // checkout, and it still holds it: a worktree there on the branch
            // is this call's. It goes only as any run's worktree goes —
            // registered there on the branch, nothing pending, ignored files
            // included, never forced; the branch is kept.
            let _ = self.remove_owned(checkout, root, dest, branch, None).await;
            return Err(wrong);
        }
        Ok(made)
    }

    async fn check_run_worktree(&self, checkout: &Path, made: &RunWorktree) -> Result<()> {
        let dest = &made.path;
        let top = self.git(dest, ["rev-parse", "--show-toplevel"], LOCAL).await?;
        ensure!(same_dir(Path::new(&top), dest), "the worktree made at {} is not its own top", dest.display());
        let head = self.git(dest, ["rev-parse", "--verify", "HEAD"], LOCAL).await?;
        ensure!(head == made.base, "the worktree made at {} is at {head}, not {}", dest.display(), made.base);
        let on = self.git(dest, ["rev-parse", "--abbrev-ref", "HEAD"], LOCAL).await?;
        ensure!(on == made.branch, "the worktree made at {} is on {on:?}, not {:?}", dest.display(), made.branch);
        self.refuse_managed_hooks(dest).await?;
        let theirs = self.run(checkout, ["config", "--get-regexp", IDENTITY_PATTERN], LOCAL).await?;
        let ours = self.run(dest, ["config", "--get-regexp", IDENTITY_PATTERN], LOCAL).await?;
        ensure!(theirs.1 == ours.1, "the worktree made at {} would commit as another identity than its checkout", dest.display());
        Ok(())
    }

    /// Remove the run's worktree at `dest` (under `root`) on the run's
    /// `branch`, never with `--force` and never the branch. Only the
    /// worktree the checkout itself registers at `dest` on `branch` is a
    /// candidate; anything else there is refused and left. A worktree with
    /// nothing pending — no change, no untracked file, no file git ignores
    /// (build output and local settings are kept like any other file) — is
    /// removed. One whose only pending file is its [`REPORT_FILE`], when
    /// `kept_report` is that file's exact bytes as kept elsewhere, has that
    /// file deleted and is then removed. Anything else pending keeps it,
    /// every file in it, and says what. [`Removal::Gone`] only when nothing
    /// at all is at `dest`.
    pub async fn remove_run_worktree(&self, checkout: &Path, root: &Path, dest: &Path, branch: &str, kept_report: Option<&[u8]>) -> Result<Removal> {
        under_by_plain_steps(root, dest)?;
        ensure!(run_branch_ok(branch), "{branch:?} is not a run's branch (`bhq/<name>`)");
        let _owner = self.own(checkout).await;
        self.remove_owned(checkout, root, dest, branch, kept_report).await
    }

    /// Prove that `dest` (under `root`) is still the run's own worktree on
    /// its `branch` before anything is set to work in it: reached through
    /// real folders only, its own top, a linked worktree of `checkout`
    /// registered there on `branch`, `HEAD` on that branch, and no bot-hq
    /// hook that git would run in it. Answers the path as the file system
    /// names it (canonical), to be given to the worker.
    pub async fn prove_run_worktree(&self, checkout: &Path, root: &Path, dest: &Path, branch: &str) -> Result<PathBuf> {
        under_by_plain_steps(root, dest)?;
        ensure!(run_branch_ok(branch), "{branch:?} is not a run's branch (`bhq/<name>`)");
        let _owner = self.own(checkout).await;
        std::fs::symlink_metadata(dest).with_context(|| format!("reading {}", dest.display()))?;
        self.owned(checkout, root, dest, branch).await?;
        self.refuse_managed_hooks(dest).await?;
        let canonical = dest.canonicalize().with_context(|| format!("reading {}", dest.display()))?;
        // The same folder as the one proven, named without a link: a link swapped in since is refused.
        no_link_on_the_way(root, dest)?;
        Ok(canonical)
    }

    /// What makes `dest` the run's own worktree of `checkout` on `branch`
    /// ([`Self::prove_run_worktree`], [`Self::remove_run_worktree`]), for a
    /// caller that owns the checkout and found something at `dest`.
    async fn owned(&self, checkout: &Path, root: &Path, dest: &Path, branch: &str) -> Result<()> {
        no_link_on_the_way(root, dest)?;
        let top = self.git(dest, ["rev-parse", "--show-toplevel"], LOCAL).await?;
        ensure!(same_dir(Path::new(&top), dest), "{} is not a worktree of its own; it is left as it is", dest.display());
        let common = self.git(dest, ["rev-parse", "--path-format=absolute", "--git-common-dir"], LOCAL).await?;
        let checkout_git = self.git(checkout, ["rev-parse", "--path-format=absolute", "--git-common-dir"], LOCAL).await?;
        ensure!(same_dir(Path::new(&common), Path::new(&checkout_git)), "{} is not a worktree of the native checkout; it is left as it is", dest.display());
        let on = self.git(dest, ["symbolic-ref", "--quiet", "HEAD"], LOCAL).await.unwrap_or_default();
        ensure!(on == format!("refs/heads/{branch}"), "{} is not on the run's branch {branch} ({on:?}); it is left as it is", dest.display());
        let listed = self.git(checkout, ["worktree", "list", "--porcelain", "-z"], LOCAL).await?;
        ensure!(
            registered_on(&listed, dest, branch),
            "the native checkout registers no worktree at {} on {branch}; what is there is left as it is",
            dest.display()
        );
        Ok(())
    }

    /// [`Self::remove_run_worktree`] for a caller that already owns the checkout.
    async fn remove_owned(&self, checkout: &Path, root: &Path, dest: &Path, branch: &str, kept_report: Option<&[u8]>) -> Result<Removal> {
        match std::fs::symlink_metadata(dest) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Removal::Gone),
            Err(e) => return Err(e).with_context(|| format!("reading {}", dest.display())),
        }
        self.owned(checkout, root, dest, branch).await?;
        let mut status = host_only(root)?;
        status.extend(["status", "--porcelain", "--untracked-files=all", "--ignored=traditional"].map(OsString::from));
        let pending = self.git(dest, &status, LOCAL).await?;
        let lines: Vec<&str> = pending.lines().filter(|l| !l.is_empty()).collect();
        let mut report_removed = false;
        match lines.as_slice() {
            [] => {}
            [only] if *only == format!("?? {REPORT_FILE}") => {
                let Some(kept) = kept_report else {
                    return Ok(Removal::Kept { why: format!("its {REPORT_FILE} is not kept anywhere else yet") });
                };
                let file = dest.join(REPORT_FILE);
                let meta = std::fs::symlink_metadata(&file).with_context(|| format!("reading {}", file.display()))?;
                if !meta.file_type().is_file() || std::fs::read(&file)? != kept {
                    return Ok(Removal::Kept { why: format!("its {REPORT_FILE} changed since it was kept") });
                }
                std::fs::remove_file(&file).with_context(|| format!("removing {}", file.display()))?;
                report_removed = true;
            }
            _ => {
                let shown: Vec<&str> = lines.iter().take(5).copied().collect();
                return Ok(Removal::Kept {
                    why: format!("{} pending change(s) in it ({}{})", lines.len(), shown.join(", "), if lines.len() > 5 { ", …" } else { "" }),
                });
            }
        }
        match self.run(checkout, [OsStr::new("worktree"), OsStr::new("remove"), OsStr::new("--"), dest.as_os_str()], LOCAL).await? {
            (Some(0), _, _) => Ok(Removal::Removed { report_removed }),
            (_, _, reason) => {
                ensure!(!report_removed, "git would not remove {} after its report was deleted: {reason}", dest.display());
                Ok(Removal::Kept { why: format!("git would not remove it: {reason}") })
            }
        }
    }

    /// Fetch the remote and say where a task would branch from. The default
    /// branch is moved forward only as a fast-forward of a clean tree, and not
    /// at all when the caller gives a reason to `keep` the tree as it is: a
    /// session at work in the checkout itself must not have its files change
    /// under it.
    pub async fn refresh(&self, checkout: &Path, keep: Option<&str>) -> Result<Base> {
        let _owner = self.own(checkout).await;
        self.refuse_managed_hooks(checkout).await?;
        self.git(checkout, ["fetch", "--quiet", "origin"], FETCH).await.context("fetching the project's remote")?;
        // The remote may have renamed its default branch. When it does not
        // say, what the checkout already knows stands.
        let _ = self.run(checkout, ["remote", "set-head", "origin", "--auto"], FETCH).await;
        let branch = self.default_branch(checkout).await?;
        let remote = format!("origin/{branch}");
        let commit = self.git(checkout, ["rev-parse", "--verify", &format!("{remote}^{{commit}}")], LOCAL).await?;
        let before = self.git(checkout, ["rev-parse", "--verify", "HEAD"], LOCAL).await?;
        let tree = match keep {
            Some(why) => Tree::Left { why: why.to_string() },
            None => self.settle(checkout, &branch, &remote, &commit, &before).await?,
        };
        let head = self.git(checkout, ["rev-parse", "--verify", "HEAD"], LOCAL).await?;
        Ok(Base { branch, commit, head, tree })
    }

    /// Bring the default branch to the remote's commit when that is a plain
    /// fast-forward of a clean tree; otherwise leave everything and say why.
    async fn settle(&self, checkout: &Path, branch: &str, remote: &str, commit: &str, head: &str) -> Result<Tree> {
        let left = |why: String| Ok(Tree::Left { why });
        let on = self.git(checkout, ["rev-parse", "--abbrev-ref", "HEAD"], LOCAL).await?;
        if on != branch {
            let place = if on == "HEAD" { "not on a branch".to_string() } else { format!("on `{on}`") };
            return left(format!("the checkout is {place}, not on `{branch}`"));
        }
        // Changes to files git tracks. An untracked file is not a reason to
        // stay behind; if one is in the way, the fast-forward itself says so.
        let changed = self.git(checkout, ["status", "--porcelain", "--untracked-files=no"], LOCAL).await?;
        if !changed.is_empty() {
            return left(format!("the checkout has uncommitted changes in {} tracked file(s)", changed.lines().count()));
        }
        if head == commit {
            return Ok(Tree::Current);
        }
        match self.run(checkout, ["merge-base", "--is-ancestor", "HEAD", remote], LOCAL).await? {
            (Some(0), _, _) => {}
            (Some(1), _, _) => return left(format!("`{branch}` here has commits the remote does not have")),
            (_, _, reason) => bail!("git: {reason}"),
        }
        // git's default lets a fast-forward write over a file the checkout
        // ignores when the incoming commit tracks that path. Not here: such a
        // file is somebody's, and the refusal is reported like any other.
        match self.git(checkout, ["merge", "--ff-only", "--no-overwrite-ignore", "--quiet", remote], LOCAL).await {
            Ok(_) => Ok(Tree::FastForwarded { from: head.to_string() }),
            Err(e) => left(format!("git would not fast-forward `{branch}`: {e:#}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// git for the tests' own setup, apart from the user's configuration.
    #[cfg(unix)]
    fn git(cwd: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git runs");
        assert!(out.status.success(), "git {args:?} in {}: {}", cwd.display(), String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[cfg(unix)]
    struct World {
        dir: tempfile::TempDir,
        checkouts: Checkouts,
    }

    #[cfg(unix)]
    impl World {
        /// A bare remote with one commit on `main`, and the user's own clone of it.
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            fs::create_dir_all(root.join("seed")).unwrap();
            git(root, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
            git(&root.join("seed"), &["init", "-q", "-b", "main"]);
            fs::write(root.join("seed/README.md"), "one\n").unwrap();
            git(&root.join("seed"), &["add", "."]);
            git(&root.join("seed"), &["commit", "-q", "-m", "one"]);
            git(&root.join("seed"), &["remote", "add", "origin", root.join("remote.git").to_str().unwrap()]);
            git(&root.join("seed"), &["push", "-q", "origin", "main"]);
            git(root, &["clone", "-q", root.join("remote.git").to_str().unwrap(), "user"]);
            // Apart from the developer's own git configuration, as the tests' setup is.
            let env = [("PATH", std::env::var("PATH").unwrap()), ("HOME", root.join("home").display().to_string())]
                .into_iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v)))
                .chain([
                    (OsString::from("GIT_CONFIG_GLOBAL"), OsString::from("/dev/null")),
                    (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
                ]);
            fs::create_dir_all(root.join("home")).unwrap();
            Self { checkouts: Checkouts::with_env(env), dir }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn remote_url(&self) -> String {
            self.path("remote.git").display().to_string()
        }

        /// Someone pushes a new commit to the remote's `main`.
        fn remote_gains(&self, file: &str, body: &str) -> String {
            let seed = self.path("seed");
            fs::write(seed.join(file), body).unwrap();
            git(&seed, &["add", "."]);
            git(&seed, &["commit", "-q", "-m", file]);
            git(&seed, &["push", "-q", "origin", "main"]);
            git(&seed, &["rev-parse", "HEAD"])
        }

        fn head(&self, repo: &str) -> String {
            git(&self.path(repo), &["rev-parse", "HEAD"])
        }

        /// The refs of the user's own checkout, read without its monitor or hooks.
        fn user_refs(&self) -> String {
            git(&self.path("user"), &["-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null", "--no-pager", "for-each-ref"])
        }

        /// Everything about the user's own checkout that must not change.
        fn user_state(&self) -> (String, String, Vec<String>) {
            let user = self.path("user");
            let mut hooks: Vec<String> =
                fs::read_dir(user.join(".git/hooks")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            hooks.sort();
            (git(&user, &["rev-parse", "HEAD"]), git(&user, &["status", "--porcelain", "--untracked-files=all"]), hooks)
        }
    }

    // The tests below build real repositories with the `git` on PATH, kept
    // apart from the developer's configuration through `/dev/null`. They are
    // Unix-only for that reason; nothing in the module itself is.
    /// Every setting and hook that names a program in the project's checkout
    /// is one that leaves a mark, as is one in the user's own configuration;
    /// a task's base is read and brought in, and nothing has run. The one git
    /// did run before this read was the review's is the user's own
    /// `uploadpack.packObjectsHook`; the others hold the rest shut.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_local_main_base_is_brought_in_with_no_program_of_the_checkouts_run() {
        use std::os::unix::fs::PermissionsExt;
        let w = World::new();
        let (user, dest) = (w.path("user"), w.path("native/checkouts/pilot"));
        w.checkouts.ensure(&user, &dest).await.expect("cloned");
        git(&user, &["config", "--local", "bothq.taskBase", "local-main"]);
        fs::write(user.join("README.md"), "two\n").unwrap();
        git(&user, &["commit", "-qam", "two, only here"]);
        let main = w.head("user");

        let (programs, mark) = (w.path("programs"), w.path("programs/ran"));
        fs::create_dir(&programs).unwrap();
        let program = |name: &str| {
            let at = programs.join(name);
            fs::write(&at, format!("#!/bin/sh\necho {name} >> '{}'\nexit 1\n", mark.display())).unwrap();
            fs::set_permissions(&at, fs::Permissions::from_mode(0o755)).unwrap();
            at.to_string_lossy().into_owned()
        };
        for hook in ["pre-auto-gc", "post-checkout", "reference-transaction", "post-index-change"] {
            program(hook);
        }
        for key in ["core.pager", "core.sshCommand", "core.alternateRefsCommand", "uploadpack.packObjectsHook", "credential.helper", "pager.config", "pager.rev-parse"] {
            git(&user, &["config", key, &program(key)]);
        }
        git(&user, &["config", "core.hooksPath", programs.to_str().unwrap()]);
        git(&user, &["config", "core.fsmonitor", &program("core.fsmonitor")]);
        // They do run for git as anybody calls it there.
        git(&user, &["status"]);
        assert!(mark.exists(), "the file monitor did not run even for a plain status");
        fs::remove_file(&mark).unwrap();
        // git runs this one only where the user's own configuration names it.
        let global = w.path("global-config");
        git(&user, &["config", "--file", global.to_str().unwrap(), "uploadpack.packObjectsHook", &program("user.packObjectsHook")]);
        let mut settings = w.checkouts.env.clone();
        settings.push(("GIT_CONFIG_GLOBAL".into(), global.into()));
        let checkouts = Checkouts::with_env(settings);

        let before = w.user_refs();
        let read = checkouts.task_base(&user, &dest).await;
        assert_eq!(fs::read_to_string(&mark).unwrap_or_default(), "", "{read:?}");
        let (base, local_main) = read.expect("a base");
        assert!(local_main);
        assert_eq!((base.commit.as_str(), base.head.as_str()), (main.as_str(), main.as_str()));
        assert_eq!(w.head("native/checkouts/pilot"), main);
        assert_eq!(fs::read_to_string(dest.join("README.md")).unwrap(), "two\n");
        assert!(!dest.join(".git/FETCH_HEAD").exists());
        assert_eq!(w.user_refs(), before);
        // Asked again with nothing new there: the same base.
        assert_eq!(checkouts.task_base(&user, &dest).await.expect("again").0.head, main);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_checkout_is_cloned_from_the_projects_remote_and_the_users_is_untouched() {
        let w = World::new();
        let before = w.user_state();
        let dest = w.path("native/checkouts/pilot");

        let made = w.checkouts.ensure(&w.path("user"), &dest).await.expect("cloned");
        assert_eq!(made, Checkout { path: dest.clone(), remote_url: w.remote_url(), default_branch: "main".into() });
        assert_eq!(w.head("native/checkouts/pilot"), w.head("seed"));
        assert_eq!(fs::read_to_string(dest.join("README.md")).unwrap(), "one\n");
        assert!(w.checkouts.managed_hooks(&dest).await.unwrap().is_empty());
        assert_eq!(w.user_state(), before, "the user's own checkout changed");

        // A second time it is the same checkout: nothing is cloned again.
        fs::write(dest.join("a-task-left-this.txt"), "work\n").unwrap();
        assert_eq!(w.checkouts.ensure(&w.path("user"), &dest).await.unwrap(), made);
        assert!(dest.join("a-task-left-this.txt").exists());
        assert_eq!(w.user_state(), before);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_clone_that_fails_leaves_nothing_behind() {
        let w = World::new();
        let dest = w.path("native/checkouts/pilot");
        // The user's checkout names a remote that is not there.
        git(&w.path("user"), &["remote", "set-url", "origin", w.path("no-such-remote.git").to_str().unwrap()]);
        let refused = w.checkouts.ensure(&w.path("user"), &dest).await.unwrap_err();
        assert!(format!("{refused:#}").contains("clon"), "{refused:#}");
        assert!(!dest.exists());
        let left: Vec<_> = fs::read_dir(dest.parent().unwrap()).map(|d| d.flatten().collect()).unwrap_or_default();
        assert!(left.is_empty(), "left behind: {left:?}");

        // No remote at all.
        git(&w.path("user"), &["remote", "remove", "origin"]);
        let refused = w.checkouts.ensure(&w.path("user"), &dest).await.unwrap_err();
        assert!(format!("{refused:#}").contains("origin"), "{refused:#}");
        assert!(!dest.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_folder_that_is_not_the_projects_checkout_is_refused_and_kept() {
        let w = World::new();
        // Something else is at the path.
        let dest = w.path("native/checkouts/pilot");
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("someones-file.txt"), "keep\n").unwrap();
        assert!(w.checkouts.ensure(&w.path("user"), &dest).await.is_err());
        assert_eq!(fs::read_to_string(dest.join("someones-file.txt")).unwrap(), "keep\n");

        // A checkout of another remote is at the path.
        let other = w.path("native/checkouts/other");
        git(w.dir.path(), &["init", "-q", "--bare", "-b", "main", "elsewhere.git"]);
        git(w.dir.path(), &["clone", "-q", w.path("elsewhere.git").to_str().unwrap(), other.to_str().unwrap()]);
        let refused = w.checkouts.ensure(&w.path("user"), &other).await.unwrap_err();
        let why = format!("{refused:#}");
        assert!(why.contains("elsewhere.git") && why.contains("remote.git"), "{why}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_checkout_that_would_run_a_bot_hq_hook_is_refused() {
        let w = World::new();
        let dest = w.path("native/checkouts/pilot");
        w.checkouts.ensure(&w.path("user"), &dest).await.unwrap();

        // An ordinary hook of the user's is no reason to refuse.
        fs::write(dest.join(".git/hooks/pre-commit"), "#!/bin/sh\nexit 0\n").unwrap();
        assert!(w.checkouts.managed_hooks(&dest).await.unwrap().is_empty());
        w.checkouts.ensure(&w.path("user"), &dest).await.expect("an ordinary hook");

        // A hook bot-hq's policy layer installed is.
        let hook = dest.join(".git/hooks/pre-push");
        fs::write(&hook, "#!/bin/sh\n# managed-by: bot-hq policy-check\nexec bot-hq policy-check pre-push \"$@\"\n").unwrap();
        let found = w.checkouts.managed_hooks(&dest).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].file_name().unwrap(), "pre-push");
        let refused = w.checkouts.ensure(&w.path("user"), &dest).await.unwrap_err();
        assert!(format!("{refused:#}").contains("pre-push"), "{refused:#}");
        assert!(w.checkouts.refresh(&dest, None).await.is_err(), "a refused checkout was refreshed");
        assert!(w.checkouts.refresh(&dest, Some("kept")).await.is_err(), "a refused checkout was fetched");
        fs::remove_file(&hook).unwrap();

        // The hooks git would run, wherever they are: a hooks path set in the
        // checkout's configuration counts.
        let elsewhere = w.path("shared-hooks");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join("commit-msg"), "#!/bin/sh\n# managed-by: bot-hq policy-check\n").unwrap();
        git(&dest, &["config", "core.hooksPath", elsewhere.to_str().unwrap()]);
        let found = w.checkouts.managed_hooks(&dest).await.unwrap();
        assert_eq!(found, [elsewhere.join("commit-msg")]);
        assert!(w.checkouts.ensure(&w.path("user"), &dest).await.is_err());
    }

    /// git as a task runs it, hooks and all: whether it succeeded, and what it said on stderr.
    #[cfg(unix)]
    fn git_as_a_task(cwd: &Path, args: &[&str]) -> (bool, String) {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git runs");
        (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    /// A stand-in for the bot-hq program: it writes its arguments to `log`,
    /// and passes, refuses (a `deny` file beside it) or exits 0 saying
    /// nothing (a `silent` file).
    #[cfg(unix)]
    fn stand_in(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(dir).unwrap();
        let exe = dir.join("bot hq's");
        let d = dir.display();
        fs::write(
            &exe,
            format!("#!/bin/sh\nprintf '%s|' \"$@\" >> '{d}/log'; echo >> '{d}/log'\n[ -f '{d}/deny' ] && {{ echo 'refused by the stand-in' >&2; exit 1; }}\n[ -f '{d}/silent' ] && exit 0\necho '{NATIVE_PASSED}'\n"),
        )
        .unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        exe
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_native_hooks_screen_every_commit_in_the_clone_and_its_worktrees() {
        let w = World::new();
        let dest = w.path("native/checkouts/pilot");
        w.checkouts.ensure(&w.path("user"), &dest).await.unwrap();
        let bin = w.path("bin");
        let hooks = NativeHooks { exe: stand_in(&bin), data_dir: w.path("data dir"), project: "pi'lot".into() };

        let armed = w.checkouts.arm_hooks(&dest, &hooks).await.unwrap();
        assert_eq!(armed.written, ["commit-msg", "pre-commit", "pre-merge-commit"]);
        for name in ["commit-msg", "pre-commit", "pre-merge-commit"] {
            let path = dest.join(".git/hooks").join(name);
            assert_eq!(fs::read_to_string(&path).unwrap(), native_hook_body(name, &hooks).unwrap());
            assert_eq!(mode(&path), 0o755, "{name}");
        }
        assert!(w.checkouts.managed_hooks(&dest).await.unwrap().is_empty(), "the native hooks are not the classic ones");
        w.checkouts.ensure(&w.path("user"), &dest).await.expect("an armed clone is still used");
        assert!(native_hook_body("pre-push", &hooks).is_none());

        // Armed again: nothing to write; a hook that lost its mode gets it back.
        fs::set_permissions(dest.join(".git/hooks/pre-commit"), std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        let again = w.checkouts.arm_hooks(&dest, &hooks).await.unwrap();
        assert!(again.written.is_empty() && again.unchanged.len() == 3, "{again:?}");
        assert_eq!(mode(&dest.join(".git/hooks/pre-commit")), 0o755);

        // A commit in the clone runs both checks with the project and the data folder, quoted whole.
        fs::write(dest.join("a.txt"), "a\n").unwrap();
        git(&dest, &["add", "a.txt"]);
        let (ok, said) = git_as_a_task(&dest, &["commit", "-q", "-m", "add a"]);
        assert!(ok, "{said}");
        let log = fs::read_to_string(bin.join("log")).unwrap();
        let data = w.path("data dir").display().to_string();
        assert!(log.contains(&format!("policy-check|native-pre-commit|--data-dir|{data}|--project|pi'lot|\n")), "{log}");
        assert!(log.contains(&format!("policy-check|native-commit-msg|--data-dir|{data}|--project|pi'lot|.git/COMMIT_EDITMSG|\n")), "{log}");

        // The same in a worktree made from the clone: one install covers it.
        let tree = w.path("native/runs/one");
        git(&dest, &["worktree", "add", "-q", "-b", "task-one", tree.to_str().unwrap()]);
        assert_eq!(fs::canonicalize(tree.join(git(&tree, &["rev-parse", "--git-path", "hooks"]))).unwrap(), fs::canonicalize(dest.join(".git/hooks")).unwrap());
        fs::write(bin.join("log"), "").unwrap();
        fs::write(tree.join("b.txt"), "b\n").unwrap();
        git(&tree, &["add", "b.txt"]);
        let (ok, said) = git_as_a_task(&tree, &["commit", "-q", "-m", "add b"]);
        assert!(ok, "{said}");
        assert!(fs::read_to_string(bin.join("log")).unwrap().contains("native-pre-commit"));

        // A refusal stops the commit, and its words reach the committer.
        fs::write(tree.join("c.txt"), "c\n").unwrap();
        git(&tree, &["add", "c.txt"]);
        fs::write(bin.join("deny"), "").unwrap();
        let (ok, said) = git_as_a_task(&tree, &["commit", "-q", "-m", "add c"]);
        assert!(!ok && said.contains("refused by the stand-in"), "{said}");
        fs::remove_file(bin.join("deny")).unwrap();

        // A program that exits 0 without confirming (an older bot-hq) is a refusal.
        fs::write(bin.join("silent"), "").unwrap();
        let (ok, said) = git_as_a_task(&tree, &["commit", "-q", "-m", "add c"]);
        assert!(!ok && said.contains("did not confirm"), "{said}");
        fs::remove_file(bin.join("silent")).unwrap();

        // An automatic merge runs the screen too.
        git(&dest, &["checkout", "-q", "-b", "side"]);
        fs::write(dest.join("d.txt"), "d\n").unwrap();
        git(&dest, &["add", "d.txt"]);
        git_as_a_task(&dest, &["commit", "-q", "-m", "add d"]);
        git(&dest, &["checkout", "-q", "main"]);
        fs::write(dest.join("e.txt"), "e\n").unwrap();
        git(&dest, &["add", "e.txt"]);
        git_as_a_task(&dest, &["commit", "-q", "-m", "add e"]);
        fs::write(bin.join("deny"), "").unwrap();
        let (ok, said) = git_as_a_task(&dest, &["merge", "-q", "--no-edit", "side"]);
        assert!(!ok && said.contains("refused by the stand-in"), "{said}");
        assert!(fs::read_to_string(bin.join("log")).unwrap().lines().last().unwrap().contains("native-pre-commit"));
        fs::remove_file(bin.join("deny")).unwrap();
        // The merge a refusal left is concluded by a commit, screened as any other.
        let (ok, said) = git_as_a_task(&dest, &["commit", "-q", "--no-edit"]);
        assert!(ok, "{said}");

        // A program that is not there refuses.
        let gone = NativeHooks { exe: w.path("no-such-bot-hq"), ..hooks.clone() };
        let rewritten = w.checkouts.arm_hooks(&dest, &gone).await.unwrap();
        assert_eq!(rewritten.written.len(), 3, "a hook of its own that differs is rewritten");
        fs::write(tree.join("f.txt"), "f\n").unwrap();
        git(&tree, &["add", "f.txt"]);
        let (ok, _) = git_as_a_task(&tree, &["commit", "-q", "-m", "add f"]);
        assert!(!ok, "a missing program let a commit through");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_native_hooks_are_not_written_over_what_bot_hq_did_not_write_or_outside_the_clone() {
        let w = World::new();
        let dest = w.path("native/checkouts/pilot");
        w.checkouts.ensure(&w.path("user"), &dest).await.unwrap();
        let hooks = NativeHooks { exe: stand_in(&w.path("bin")), data_dir: w.path("data"), project: "pilot".into() };

        // A hook of somebody else's is kept, and nothing is written.
        let theirs = dest.join(".git/hooks/pre-commit");
        fs::write(&theirs, "#!/bin/sh\nexit 0\n").unwrap();
        let refused = w.checkouts.arm_hooks(&dest, &hooks).await.unwrap_err();
        assert!(format!("{refused:#}").contains("did not write"), "{refused:#}");
        assert_eq!(fs::read_to_string(&theirs).unwrap(), "#!/bin/sh\nexit 0\n");
        assert!(!dest.join(".git/hooks/commit-msg").exists(), "a hook was written beside a refusal");
        fs::remove_file(&theirs).unwrap();

        // The classic hooks are still refused.
        fs::write(dest.join(".git/hooks/pre-push"), "#!/bin/sh\n# managed-by: bot-hq policy-check\n").unwrap();
        assert!(w.checkouts.arm_hooks(&dest, &hooks).await.is_err());
        fs::remove_file(dest.join(".git/hooks/pre-push")).unwrap();

        // A hooks folder other repositories may read is not written to.
        let shared = w.path("shared-hooks");
        fs::create_dir_all(&shared).unwrap();
        git(&dest, &["config", "core.hooksPath", shared.to_str().unwrap()]);
        let refused = w.checkouts.arm_hooks(&dest, &hooks).await.unwrap_err();
        assert!(format!("{refused:#}").contains("core.hooksPath"), "{refused:#}");
        assert_eq!(fs::read_dir(&shared).unwrap().count(), 0);
        // Nor any hooks path at all: a relative one that names the clone's own folder is read
        // from a worktree's own top there, where no hook is.
        git(&dest, &["config", "core.hooksPath", ".git/hooks"]);
        assert!(w.checkouts.arm_hooks(&dest, &hooks).await.is_err(), "a relative hooks path was taken");
        assert!(!dest.join(".git/hooks/commit-msg").exists());
        git(&dest, &["config", "--unset", "core.hooksPath"]);

        // A folder of the planner's records that is not the clone's top: a folder inside it.
        fs::create_dir_all(dest.join("sub")).unwrap();
        let refused = w.checkouts.arm_hooks(&dest.join("sub"), &hooks).await.unwrap_err();
        assert!(format!("{refused:#}").contains("git folder of its own"), "{refused:#}");
        // A checkout whose `.git` is a file leading to a repository elsewhere.
        let other = w.path("elsewhere");
        git(w.dir.path(), &["init", "-q", "-b", "main", "--separate-git-dir", w.path("elsewhere.git").to_str().unwrap(), other.to_str().unwrap()]);
        let refused = w.checkouts.arm_hooks(&other, &hooks).await.unwrap_err();
        assert!(format!("{refused:#}").contains("git folder of its own"), "{refused:#}");
        assert!(!w.path("elsewhere.git/hooks/commit-msg").exists());
        // A `.git` that is a link to a repository elsewhere.
        let linked = w.path("linked");
        fs::create_dir_all(&linked).unwrap();
        std::os::unix::fs::symlink(w.path("elsewhere.git"), linked.join(".git")).unwrap();
        assert!(w.checkouts.arm_hooks(&linked, &hooks).await.is_err());
        assert!(!w.path("elsewhere.git/hooks/commit-msg").exists());

        // A link in the clone's place, leading to another checkout (the user's own): refused,
        // and nothing is written there.
        let link = w.path("native/checkouts/linked");
        std::os::unix::fs::symlink(w.path("user"), &link).unwrap();
        let refused = w.checkouts.arm_hooks(&link, &hooks).await.unwrap_err();
        assert!(format!("{refused:#}").contains("a link"), "{refused:#}");
        assert!(!w.path("user/.git/hooks/commit-msg").exists());

        // Nor is a hooks folder that is a link to one.
        fs::remove_dir_all(dest.join(".git/hooks")).unwrap();
        std::os::unix::fs::symlink(&shared, dest.join(".git/hooks")).unwrap();
        assert!(w.checkouts.arm_hooks(&dest, &hooks).await.is_err());
        assert_eq!(fs::read_dir(&shared).unwrap().count(), 0);
        fs::remove_file(dest.join(".git/hooks")).unwrap();

        // A link at a hook's name is not followed.
        fs::create_dir_all(dest.join(".git/hooks")).unwrap();
        std::os::unix::fs::symlink(shared.join("target"), dest.join(".git/hooks/commit-msg")).unwrap();
        assert!(w.checkouts.arm_hooks(&dest, &hooks).await.is_err());
        assert!(!shared.join("target").exists());
        fs::remove_file(dest.join(".git/hooks/commit-msg")).unwrap();

        // With the folder gone entirely, it is made.
        fs::remove_dir_all(dest.join(".git/hooks")).unwrap();
        assert_eq!(w.checkouts.arm_hooks(&dest, &hooks).await.unwrap().written.len(), 3);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_base_is_the_remotes_commit_and_a_clean_tree_moves_forward() {
        let w = World::new();
        let dest = w.path("native/checkouts/pilot");
        w.checkouts.ensure(&w.path("user"), &dest).await.unwrap();
        let first = w.head("seed");

        let base = w.checkouts.refresh(&dest, None).await.unwrap();
        assert_eq!(base, Base { branch: "main".into(), commit: first.clone(), head: first.clone(), tree: Tree::Current });

        let second = w.remote_gains("two.txt", "two\n");
        // A file git does not track (a task's worktree folder, say) is not a
        // reason to stay behind.
        fs::create_dir_all(dest.join(".claude/worktrees/a-task")).unwrap();
        fs::write(dest.join(".claude/worktrees/a-task/file.txt"), "x\n").unwrap();
        let base = w.checkouts.refresh(&dest, None).await.unwrap();
        assert_eq!(
            base,
            Base { branch: "main".into(), commit: second.clone(), head: second.clone(), tree: Tree::FastForwarded { from: first.clone() } }
        );
        assert_eq!(fs::read_to_string(dest.join("two.txt")).unwrap(), "two\n");
        assert!(dest.join(".claude/worktrees/a-task/file.txt").exists());
        assert_eq!(w.head("user"), first, "the user's own checkout was fetched or moved");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_tree_with_work_in_it_is_left_exactly_as_it_is() {
        let w = World::new();
        let dest = w.path("native/checkouts/pilot");
        w.checkouts.ensure(&w.path("user"), &dest).await.unwrap();
        let first = w.head("seed");

        // Uncommitted work: a changed file and a new one.
        fs::write(dest.join("README.md"), "one, edited by a task\n").unwrap();
        fs::write(dest.join("new.txt"), "new\n").unwrap();
        let second = w.remote_gains("two.txt", "two\n");
        let base = w.checkouts.refresh(&dest, None).await.unwrap();
        assert_eq!((base.commit.as_str(), base.head.as_str()), (second.as_str(), first.as_str()), "the base is still the remote's commit");
        let Tree::Left { why } = &base.tree else { panic!("a dirty tree was moved: {base:?}") };
        assert!(why.contains("uncommitted"), "{why}");
        assert_eq!(fs::read_to_string(dest.join("README.md")).unwrap(), "one, edited by a task\n");
        assert_eq!(fs::read_to_string(dest.join("new.txt")).unwrap(), "new\n");
        assert!(!dest.join("two.txt").exists());

        // Clean again, but on another branch.
        git(&dest, &["checkout", "-q", "--", "README.md"]);
        fs::remove_file(dest.join("new.txt")).unwrap();
        git(&dest, &["checkout", "-q", "-b", "a-tasks-branch"]);
        let base = w.checkouts.refresh(&dest, None).await.unwrap();
        let Tree::Left { why } = &base.tree else { panic!("another branch was moved: {base:?}") };
        assert!(why.contains("a-tasks-branch"), "{why}");
        assert_eq!(git(&dest, &["rev-parse", "--abbrev-ref", "HEAD"]), "a-tasks-branch");

        // On the default branch with a commit the remote does not have: never reset.
        git(&dest, &["checkout", "-q", "main"]);
        fs::write(dest.join("local.txt"), "local\n").unwrap();
        git(&dest, &["add", "."]);
        git(&dest, &["commit", "-q", "-m", "local"]);
        let local = w.head("native/checkouts/pilot");
        let base = w.checkouts.refresh(&dest, None).await.unwrap();
        let Tree::Left { why } = &base.tree else { panic!("a branch with its own commit was moved: {base:?}") };
        assert!(why.contains("does not have"), "{why}");
        assert_eq!((base.commit.as_str(), base.head.as_str()), (second.as_str(), local.as_str()));
        assert_eq!(fs::read_to_string(dest.join("local.txt")).unwrap(), "local\n");
    }

    /// Finding 15efe86d: git's fast-forward overwrites a file the checkout
    /// ignores when the incoming commit starts to track it, unless told not to.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_local_file_git_ignores_is_not_overwritten_by_a_fast_forward() {
        let w = World::new();
        // The project ignores a local file.
        let seed = w.path("seed");
        fs::write(seed.join(".gitignore"), "local.cfg\nresults/\n").unwrap();
        git(&seed, &["add", "."]);
        git(&seed, &["commit", "-q", "-m", "ignore local files"]);
        git(&seed, &["push", "-q", "origin", "main"]);
        git(&w.path("user"), &["pull", "-q"]);
        let dest = w.path("native/checkouts/pilot");
        w.checkouts.ensure(&w.path("user"), &dest).await.unwrap();
        let before = w.head("native/checkouts/pilot");

        // A task leaves one in the checkout, and an untracked folder of its own.
        fs::write(dest.join("local.cfg"), "the task's own values\n").unwrap();
        fs::create_dir_all(dest.join(".claude/worktrees/a-task")).unwrap();
        fs::write(dest.join(".claude/worktrees/a-task/file.txt"), "x\n").unwrap();

        // The remote starts to track that very path.
        fs::write(seed.join("local.cfg"), "the remote's values\n").unwrap();
        git(&seed, &["add", "-f", "local.cfg"]);
        git(&seed, &["commit", "-q", "-m", "track local.cfg"]);
        git(&seed, &["push", "-q", "origin", "main"]);
        let remote = w.head("seed");

        let base = w.checkouts.refresh(&dest, None).await.unwrap();
        assert_eq!(fs::read_to_string(dest.join("local.cfg")).unwrap(), "the task's own values\n", "an ignored local file was overwritten");
        let Tree::Left { why } = &base.tree else { panic!("the tree was moved over an ignored local file: {base:?}") };
        assert!(why.contains("fast-forward"), "{why}");
        assert_eq!((base.commit.as_str(), base.head.as_str()), (remote.as_str(), before.as_str()));

        // With the file out of the way the same refresh moves the tree, and
        // the untracked folder is no obstacle.
        fs::rename(dest.join("local.cfg"), w.path("local.cfg.kept")).unwrap();
        let base = w.checkouts.refresh(&dest, None).await.unwrap();
        assert_eq!(base.tree, Tree::FastForwarded { from: before });
        assert_eq!(fs::read_to_string(dest.join("local.cfg")).unwrap(), "the remote's values\n");
        assert!(dest.join(".claude/worktrees/a-task/file.txt").exists());
    }

    /// Advisory 3d0f2472: two first uses of one project's checkout at once,
    /// and one that is given up part way.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_first_uses_at_once_make_one_checkout_and_leave_nothing_else() {
        let w = World::new();
        let dest = w.path("native/checkouts/pilot");
        let user = w.path("user");
        let (a, b, c) = tokio::join!(
            w.checkouts.ensure(&user, &dest),
            w.checkouts.ensure(&user, &dest),
            w.checkouts.ensure(&user, &dest),
        );
        let made = a.expect("the first use");
        assert_eq!(b.expect("a second use at the same time"), made);
        assert_eq!(c.expect("a third use at the same time"), made);
        assert_eq!(w.head("native/checkouts/pilot"), w.head("seed"));
        let beside: Vec<String> =
            fs::read_dir(dest.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(beside, ["pilot"], "something was left beside the checkout");

        // A first use given up part way leaves nothing, and the next one works.
        for give_up_after in [0, 1, 5, 20] {
            let dest = w.path(&format!("native/checkouts/gave-up-{give_up_after}"));
            let cut = tokio::time::timeout(Duration::from_millis(give_up_after), w.checkouts.ensure(&user, &dest)).await;
            let beside: Vec<String> = fs::read_dir(dest.parent().unwrap())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|name| name.contains("cloning"))
                .collect();
            assert!(beside.is_empty(), "given up after {give_up_after} ms: left {beside:?}");
            if cut.is_err() {
                assert!(!dest.exists() || dest.join(".git").exists(), "a half-made checkout is at the path");
            }
            w.checkouts.ensure(&user, &dest).await.expect("the next use after one that was given up");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_tree_a_task_is_working_in_is_not_moved_under_it() {
        let w = World::new();
        let dest = w.path("native/checkouts/pilot");
        w.checkouts.ensure(&w.path("user"), &dest).await.unwrap();
        let first = w.head("seed");
        let second = w.remote_gains("two.txt", "two\n");

        // Clean, on the default branch, behind the remote: it would be moved.
        // The caller knows a session is at work in it.
        let reason = "task 3 is working in the checkout itself";
        let base = w.checkouts.refresh(&dest, Some(reason)).await.unwrap();
        assert_eq!(base, Base { branch: "main".into(), commit: second.clone(), head: first.clone(), tree: Tree::Left { why: reason.into() } });
        assert!(!dest.join("two.txt").exists(), "the tree was moved under a working task");

        // Once nothing is at work in it, the same refresh moves it.
        let base = w.checkouts.refresh(&dest, None).await.unwrap();
        assert_eq!(base.tree, Tree::FastForwarded { from: first });
        assert_eq!(base.head, second);
    }

    /// git without the setup helper's identity: what a commit made in `cwd`
    /// is given comes from the configuration git finds there (the
    /// repository's own, and `global` as the user's), as a task's commits do.
    #[cfg(unix)]
    fn git_as_configured(cwd: &Path, global: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", global)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_AUTHOR_NAME")
            .env_remove("GIT_AUTHOR_EMAIL")
            .env_remove("GIT_COMMITTER_NAME")
            .env_remove("GIT_COMMITTER_EMAIL")
            .env_remove("EMAIL")
            .output()
            .expect("git runs");
        assert!(out.status.success(), "git {args:?} in {}: {}", cwd.display(), String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// What a repository's own configuration file sets for `key`, if it sets it.
    #[cfg(unix)]
    fn own_setting(repo: &Path, key: &str) -> Option<String> {
        let out = std::process::Command::new("git").current_dir(repo).args(["config", "--local", "--get", key]).output().unwrap();
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// A `Checkouts` whose git reads `global` as the user's global
    /// configuration: the World's own reads none.
    #[cfg(unix)]
    fn reading(w: &World, global: &Path) -> Checkouts {
        let env = [("PATH", std::env::var("PATH").unwrap()), ("HOME", w.path("home").display().to_string())]
            .into_iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .chain([(OsString::from("GIT_CONFIG_GLOBAL"), global.as_os_str().to_os_string()), (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1"))]);
        Checkouts::with_env(env)
    }

    /// Every value a repository's own configuration file has for `key`.
    #[cfg(unix)]
    fn own_settings(repo: &Path, key: &str) -> Vec<String> {
        let out = std::process::Command::new("git").current_dir(repo).args(["config", "--local", "--get-all", key]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect()
    }

    /// Who a commit is by, as git says it for both of them.
    #[cfg(unix)]
    fn by(name: &str, email: &str, name_from: Source, email_from: Source) -> Result<Who, String> {
        Ok(Who { name: name.into(), email: email.into(), name_from, email_from })
    }

    /// An author and a committer that are one and the same, from one place.
    #[cfg(unix)]
    fn both(name: &str, email: &str, from: Source) -> Identity {
        Identity { author: by(name, email, from, from), committer: by(name, email, from, from) }
    }

    /// The author and the committer of the newest commit in `repo`, as git
    /// finds its configuration there with `global` as the user's.
    #[cfg(unix)]
    fn newest_commit_by(repo: &Path, global: &Path) -> String {
        git_as_configured(repo, global, &["log", "-1", "--format=%an <%ae> | %cn <%ce>"])
    }

    /// Feedback #188: a native task committed with the user's global identity
    /// because the native clone had none of its own. The clone's own
    /// `user.name` and `user.email` follow what the user's checkout commits
    /// with, and a worktree made under the clone (as Claude Code makes one
    /// for a task) commits with them. Nothing is written anywhere else.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_users_checkouts_identity_is_mirrored_into_the_clone_and_reaches_its_worktrees() {
        let w = World::new();
        let (user, dest) = (w.path("user"), w.path("native/checkouts/pilot"));
        w.checkouts.ensure(&user, &dest).await.unwrap();
        let before = w.user_state();
        let nowhere = Path::new("/dev/null");

        // The user's checkout has no identity to commit with (it sets none, and the global
        // configuration is empty here): nothing is written. What git then makes of it is the
        // machine's: a guess from the system account, said as configured nowhere, or a refusal.
        let none = w.checkouts.mirror_identity(&user, &dest).await.unwrap();
        for who in [&none.author, &none.committer] {
            if let Ok(who) = who {
                assert_eq!((who.name_from, who.email_from), (Source::Nowhere, Source::Nowhere), "{who:?}");
            }
        }
        assert_eq!((own_setting(&dest, "user.name"), own_setting(&dest, "user.email")), (None, None));

        // The user's checkout has one of its own: the clone gets the same.
        git(&user, &["config", "--local", "user.name", "Repo Owner"]);
        git(&user, &["config", "--local", "user.email", "owner@example.invalid"]);
        let mirrored = w.checkouts.mirror_identity(&user, &dest).await.unwrap();
        assert_eq!(mirrored, both("Repo Owner", "owner@example.invalid", Source::Repository));
        assert_eq!((own_setting(&dest, "user.name").as_deref(), own_setting(&dest, "user.email").as_deref()), (Some("Repo Owner"), Some("owner@example.invalid")));
        assert_eq!(mirrored.words(), "commits carry `Repo Owner <owner@example.invalid>` (the repository's own identity)");
        // A worktree made under the clone, as Claude Code makes one for a task, commits with it.
        let worktree = dest.join(".claude/worktrees/bhq-pilot-t1-r1-a1b2");
        git(&dest, &["worktree", "add", "-q", "-b", "worktree-bhq-pilot-t1-r1-a1b2", worktree.to_str().unwrap()]);
        fs::write(worktree.join("REPORT.md"), "found\n").unwrap();
        git_as_configured(&worktree, nowhere, &["add", "REPORT.md"]);
        git_as_configured(&worktree, nowhere, &["commit", "-q", "-m", "report"]);
        assert_eq!(newest_commit_by(&worktree, nowhere), "Repo Owner <owner@example.invalid> | Repo Owner <owner@example.invalid>");

        // A change in the user's checkout is followed; what already matches is left as it is.
        git(&user, &["config", "--local", "user.email", "other@example.invalid"]);
        let changed = w.checkouts.mirror_identity(&user, &dest).await.unwrap();
        assert_eq!(changed, both("Repo Owner", "other@example.invalid", Source::Repository));
        assert_eq!(own_setting(&dest, "user.email").as_deref(), Some("other@example.invalid"));
        let config_before = fs::read(dest.join(".git/config")).unwrap();
        w.checkouts.mirror_identity(&user, &dest).await.unwrap();
        assert_eq!(fs::read(dest.join(".git/config")).unwrap(), config_before, "an identity that matched was written again");

        // The user's checkout drops a key: the clone's goes with it, and that part is said as
        // configured nowhere where git makes one up.
        git(&user, &["config", "--local", "--unset", "user.name"]);
        let half = w.checkouts.mirror_identity(&user, &dest).await.unwrap();
        assert_eq!(own_setting(&dest, "user.name"), None);
        if let Ok(author) = &half.author {
            assert_eq!((author.email.as_str(), author.name_from, author.email_from), ("other@example.invalid", Source::Nowhere, Source::Repository));
        }
        git(&user, &["config", "--local", "user.name", "Repo Owner"]);
        git(&user, &["config", "--local", "--unset", "user.email"]);
        let other_half = w.checkouts.mirror_identity(&user, &dest).await.unwrap();
        assert_eq!((own_setting(&dest, "user.name").as_deref(), own_setting(&dest, "user.email")), (Some("Repo Owner"), None));
        if let Ok(author) = &other_half.author {
            assert_eq!((author.name.as_str(), author.name_from, author.email_from), ("Repo Owner", Source::Repository, Source::Nowhere));
        }

        // The user's own checkout kept its tree and hooks, and no global configuration was written.
        assert_eq!(w.user_state(), before);
        assert!(!w.path("home/.gitconfig").exists() && !w.path("home/.config").exists(), "a global configuration was written");
    }

    /// Where no identity is configured and git will not make one up (the
    /// user's `user.useConfigOnly`), nothing says "commits carry": git's own
    /// refusal is passed on.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_identity_git_would_not_commit_with_is_said_in_gits_own_words() {
        let w = World::new();
        let (user, dest) = (w.path("user"), w.path("native/checkouts/pilot"));
        w.checkouts.ensure(&user, &dest).await.unwrap();
        let global = w.path("home/.gitconfig");
        fs::write(&global, "[user]\n\tuseConfigOnly = true\n").unwrap();
        let strict = reading(&w, &global);

        let none = strict.mirror_identity(&user, &dest).await.unwrap();
        for who in [&none.author, &none.committer] {
            assert!(matches!(who, Err(why) if why.contains("auto-detection is disabled") && !why.contains("fatal:")), "{who:?}");
        }
        assert!(none.words().starts_with("git would refuse to commit here: no ") && none.words().ends_with("auto-detection is disabled"), "{}", none.words());
        // A name alone is no identity either.
        git(&user, &["config", "--local", "user.name", "Repo Owner"]);
        let half = strict.mirror_identity(&user, &dest).await.unwrap();
        assert_eq!(half.words(), "git would refuse to commit here: no email was given and auto-detection is disabled");
        assert_eq!(own_setting(&dest, "user.name").as_deref(), Some("Repo Owner"), "what the user's checkout does set is mirrored all the same");
        // With both it is an identity again.
        git(&user, &["config", "--local", "user.email", "owner@example.invalid"]);
        assert_eq!(strict.mirror_identity(&user, &dest).await.unwrap(), both("Repo Owner", "owner@example.invalid", Source::Repository));
    }

    /// The user's checkout sets no identity of its own and commits with the
    /// user's global one: the clone is given that, written into its own
    /// configuration, and it is said to come from the user's configuration.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_identity_from_the_users_global_configuration_is_given_to_the_clone_and_said_to_be_from_there() {
        let w = World::new();
        let (user, dest) = (w.path("user"), w.path("native/checkouts/pilot"));
        w.checkouts.ensure(&user, &dest).await.unwrap();
        // The World's git reads no global file; this one does, through a Checkouts of its own.
        let global = w.path("home/.gitconfig");
        let written = "[user]\n\tname = Global Person\n\temail = global@example.invalid\n";
        fs::write(&global, written).unwrap();
        let reading_global = reading(&w, &global);

        let elsewhere = reading_global.mirror_identity(&user, &dest).await.unwrap();
        assert_eq!(elsewhere, both("Global Person", "global@example.invalid", Source::User));
        assert_eq!(elsewhere.words(), "commits carry `Global Person <global@example.invalid>` (the user's git identity: the project's checkout sets none of its own)");
        // In the clone's own configuration, so a session commits with it whatever global
        // configuration its own environment reads.
        assert_eq!((own_setting(&dest, "user.name").as_deref(), own_setting(&dest, "user.email").as_deref()), (Some("Global Person"), Some("global@example.invalid")));

        // Half and half: the repository names the author, the address comes from elsewhere.
        git(&user, &["config", "--local", "user.name", "Repo Owner"]);
        let mixed = reading_global.mirror_identity(&user, &dest).await.unwrap();
        let half = by("Repo Owner", "global@example.invalid", Source::Repository, Source::User);
        assert_eq!(mixed, Identity { author: half.clone(), committer: half });
        assert_eq!(mixed.words(), "commits carry `Repo Owner <global@example.invalid>` (the name is the repository's own; the address comes from the user's git configuration)");
        assert_eq!(fs::read_to_string(&global).unwrap(), written, "the global configuration was written");
        assert_eq!((own_setting(&user, "user.name").as_deref(), own_setting(&user, "user.email")), (Some("Repo Owner"), None), "the user's checkout was written");
    }

    /// The user's git configuration can give one project's folder an identity
    /// of its own (a conditional include on that folder). The clone is
    /// another folder, so left to itself it would commit with the general
    /// one: it is given what git resolves for the user's checkout.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_identity_the_users_configuration_gives_the_projects_folder_alone_reaches_the_clone() {
        let w = World::new();
        let (user, dest) = (w.path("user"), w.path("native/checkouts/pilot"));
        w.checkouts.ensure(&user, &dest).await.unwrap();
        let (global, for_the_project) = (w.path("home/.gitconfig"), w.path("home/for-the-project.gitconfig"));
        fs::write(&for_the_project, "[user]\n\tname = Project Person\n\temail = project@example.invalid\n").unwrap();
        let general = format!(
            "[user]\n\tname = Global Person\n\temail = global@example.invalid\n[includeIf \"gitdir:{}/\"]\n\tpath = {}\n",
            user.canonicalize().unwrap().display(),
            for_the_project.display()
        );
        fs::write(&global, &general).unwrap();
        // As git resolves it before anything is mirrored: the project's folder has its own, the clone the general one.
        assert_eq!(git_as_configured(&user, &global, &["config", "--get", "user.email"]), "project@example.invalid");
        assert_eq!(git_as_configured(&dest, &global, &["config", "--get", "user.email"]), "global@example.invalid");

        let given = reading(&w, &global).mirror_identity(&user, &dest).await.unwrap();
        assert_eq!(given, both("Project Person", "project@example.invalid", Source::User));
        assert_eq!(given.words(), "commits carry `Project Person <project@example.invalid>` (the user's git identity: the project's checkout sets none of its own)");
        // A commit in a worktree of the clone carries it, under that global configuration and under none.
        let worktree = dest.join(".claude/worktrees/bhq-pilot-t1-r1-a1b2");
        git(&dest, &["worktree", "add", "-q", "-b", "worktree-bhq-pilot-t1-r1-a1b2", worktree.to_str().unwrap()]);
        for (nth, configuration) in [global.as_path(), Path::new("/dev/null")].into_iter().enumerate() {
            git_as_configured(&worktree, configuration, &["commit", "-q", "--allow-empty", "-m", &format!("commit {nth}")]);
            assert_eq!(newest_commit_by(&worktree, configuration), "Project Person <project@example.invalid> | Project Person <project@example.invalid>");
        }
        assert_eq!(fs::read_to_string(&global).unwrap(), general, "the global configuration was written");
        assert_eq!((own_setting(&user, "user.name"), own_setting(&user, "user.email")), (None, None), "the user's checkout was written");
    }

    /// EYES 72ccccb5: `author.*` and `committer.*` win over `user.*` for one
    /// of the two alone, so a personal `author.email` in the user's global
    /// configuration makes the author of a commit somebody the mirrored
    /// `user.email` does not name. What is said is what git says of the
    /// author and of the committer, never a `user.*` value read back; and
    /// the more specific keys are mirrored like the general ones, so the
    /// clone still commits as the user's checkout does.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_setting_for_the_author_or_the_committer_alone_is_mirrored_and_said_as_git_says_it() {
        let w = World::new();
        let (user, dest) = (w.path("user"), w.path("native/checkouts/pilot"));
        w.checkouts.ensure(&user, &dest).await.unwrap();
        let global = w.path("home/.gitconfig");
        let general = "[user]\n\tname = Global Person\n\temail = global@example.invalid\n[author]\n\temail = personal@example.invalid\n";
        fs::write(&global, general).unwrap();
        git(&user, &["config", "--local", "user.name", "Repo Owner"]);
        git(&user, &["config", "--local", "user.email", "owner@example.invalid"]);
        let reading_global = reading(&w, &global);

        // The author's address is the personal one, whatever `user.email` says: both are said.
        let said = reading_global.mirror_identity(&user, &dest).await.unwrap();
        assert_eq!(
            said,
            Identity {
                author: by("Repo Owner", "personal@example.invalid", Source::Repository, Source::User),
                committer: by("Repo Owner", "owner@example.invalid", Source::Repository, Source::Repository),
            }
        );
        assert_eq!(
            said.words(),
            "commits carry `Repo Owner <personal@example.invalid>` as author (the name is the repository's own; the address comes from the user's git configuration) and `Repo Owner <owner@example.invalid>` as committer (the repository's own identity)"
        );
        // And that is what a commit in a worktree of the clone carries: as the user's checkout
        // commits, under that global configuration and under none.
        let in_the_users = git_as_configured(&user, &global, &["var", "GIT_AUTHOR_IDENT"]);
        assert!(in_the_users.starts_with("Repo Owner <personal@example.invalid> "), "{in_the_users}");
        assert_eq!(own_setting(&dest, "author.email").as_deref(), Some("personal@example.invalid"));
        let worktree = dest.join(".claude/worktrees/bhq-pilot-t1-r1-a1b2");
        git(&dest, &["worktree", "add", "-q", "-b", "worktree-bhq-pilot-t1-r1-a1b2", worktree.to_str().unwrap()]);
        for (nth, configuration) in [global.as_path(), Path::new("/dev/null")].into_iter().enumerate() {
            git_as_configured(&worktree, configuration, &["commit", "-q", "--allow-empty", "-m", &format!("commit {nth}")]);
            assert_eq!(newest_commit_by(&worktree, configuration), "Repo Owner <personal@example.invalid> | Repo Owner <owner@example.invalid>");
        }

        // The user's checkout sets its own for the author and names its committer: followed, and
        // said as the repository's own.
        git(&user, &["config", "--local", "author.email", "owner@example.invalid"]);
        git(&user, &["config", "--local", "committer.name", "Repo Robot"]);
        let own = reading_global.mirror_identity(&user, &dest).await.unwrap();
        assert_eq!(
            own,
            Identity {
                author: by("Repo Owner", "owner@example.invalid", Source::Repository, Source::Repository),
                committer: by("Repo Robot", "owner@example.invalid", Source::Repository, Source::Repository),
            }
        );
        assert_eq!((own_setting(&dest, "author.email").as_deref(), own_setting(&dest, "committer.name").as_deref()), (Some("owner@example.invalid"), Some("Repo Robot")));
        git_as_configured(&worktree, Path::new("/dev/null"), &["commit", "-q", "--allow-empty", "-m", "as the repository says"]);
        assert_eq!(newest_commit_by(&worktree, Path::new("/dev/null")), "Repo Owner <owner@example.invalid> | Repo Robot <owner@example.invalid>");

        // Dropped everywhere: the clone's go too, and one identity is said again.
        git(&user, &["config", "--local", "--unset", "author.email"]);
        git(&user, &["config", "--local", "--unset", "committer.name"]);
        fs::write(&global, "[user]\n\tname = Global Person\n\temail = global@example.invalid\n").unwrap();
        let plain = reading_global.mirror_identity(&user, &dest).await.unwrap();
        assert_eq!(plain, both("Repo Owner", "owner@example.invalid", Source::Repository));
        assert_eq!((own_setting(&dest, "author.email"), own_setting(&dest, "committer.name")), (None, None));
        assert_eq!((own_setting(&user, "user.name").as_deref(), own_setting(&user, "user.email").as_deref()), (Some("Repo Owner"), Some("owner@example.invalid")), "the user's checkout was written");
    }

    /// A key can have several values in a configuration file; git uses the
    /// last. The clone gets that one, as its only value, and loses every
    /// value of a key the user's checkout no longer resolves.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_key_with_several_values_is_mirrored_as_the_one_git_uses() {
        let w = World::new();
        let (user, dest) = (w.path("user"), w.path("native/checkouts/pilot"));
        w.checkouts.ensure(&user, &dest).await.unwrap();
        git(&user, &["config", "--local", "--add", "user.name", "First Name"]);
        git(&user, &["config", "--local", "--add", "user.name", "Second Name"]);
        git(&user, &["config", "--local", "user.email", "owner@example.invalid"]);
        // The clone has two of its own for the address, written by another hand.
        git(&dest, &["config", "--local", "--add", "user.email", "stale@example.invalid"]);
        git(&dest, &["config", "--local", "--add", "user.email", "staler@example.invalid"]);

        let mirrored = w.checkouts.mirror_identity(&user, &dest).await.unwrap();
        assert_eq!(mirrored, both("Second Name", "owner@example.invalid", Source::Repository));
        assert_eq!((own_settings(&dest, "user.name"), own_settings(&dest, "user.email")), (vec!["Second Name".to_string()], vec!["owner@example.invalid".to_string()]));

        // Several values of a key that is to go: all go.
        git(&dest, &["config", "--local", "--add", "user.name", "Third Name"]);
        git(&user, &["config", "--local", "--unset-all", "user.name"]);
        w.checkouts.mirror_identity(&user, &dest).await.unwrap();
        assert_eq!(own_settings(&dest, "user.name"), Vec::<String>::new());
        assert_eq!(own_settings(&user, "user.email"), vec!["owner@example.invalid".to_string()], "the user's checkout was written");
    }

    /// What is said of an identity, case by case: one identity with where it
    /// comes from, the author and the committer where they differ, a part
    /// that no configuration sets, and git's refusal.
    #[test]
    fn what_commits_carry_is_said_with_where_it_comes_from() {
        use Source::{Nowhere, Repository, User};
        let who = |name: &str, email: &str, name_from, email_from| Who { name: name.into(), email: email.into(), name_from, email_from };
        let one = |who: Who| Identity { author: Ok(who.clone()), committer: Ok(who) }.words();
        assert_eq!(one(who("A", "a@example.invalid", Repository, Repository)), "commits carry `A <a@example.invalid>` (the repository's own identity)");
        assert_eq!(one(who("A", "a@example.invalid", User, User)), "commits carry `A <a@example.invalid>` (the user's git identity: the project's checkout sets none of its own)");
        assert_eq!(one(who("A", "a@example.invalid", User, Repository)), "commits carry `A <a@example.invalid>` (the address is the repository's own; the name comes from the user's git configuration)");
        assert_eq!(one(who("acct", "acct@host", Nowhere, Nowhere)), "commits carry `acct <acct@host>` (configured nowhere: git made both up from the system account)");
        assert_eq!(
            one(who("acct", "a@example.invalid", Nowhere, Repository)),
            "commits carry `acct <a@example.invalid>` (the address is the repository's own; no name is configured, and git made one up from the system account)"
        );
        assert_eq!(
            one(who("A", "acct@host", User, Nowhere)),
            "commits carry `A <acct@host>` (the name comes from the user's git configuration; no address is configured, and git made one up from the system account)"
        );
        // The same name and address from two places is one identity, said once.
        let same = Identity { author: Ok(who("A", "a@example.invalid", User, User)), committer: Ok(who("A", "a@example.invalid", Repository, Repository)) };
        assert_eq!(same.words(), "commits carry `A <a@example.invalid>` (the user's git identity: the project's checkout sets none of its own)");
        let two = Identity { author: Ok(who("A", "p@example.invalid", Repository, User)), committer: Ok(who("B", "a@example.invalid", Repository, Repository)) };
        assert_eq!(
            two.words(),
            "commits carry `A <p@example.invalid>` as author (the name is the repository's own; the address comes from the user's git configuration) and `B <a@example.invalid>` as committer (the repository's own identity)"
        );
        // A refusal of either is a refusal to commit.
        let refused = Identity { author: Ok(who("A", "a@example.invalid", Repository, Repository)), committer: Err("no email was given and auto-detection is disabled".into()) };
        assert_eq!(refused.words(), "git would refuse to commit here: no email was given and auto-detection is disabled");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_remote_that_cannot_be_reached_is_an_error_not_a_base() {
        let w = World::new();
        let dest = w.path("native/checkouts/pilot");
        w.checkouts.ensure(&w.path("user"), &dest).await.unwrap();
        fs::rename(w.path("remote.git"), w.path("remote-moved.git")).unwrap();
        let failed = w.checkouts.refresh(&dest, None).await.unwrap_err();
        assert!(format!("{failed:#}").contains("fetch"), "{failed:#}");
    }

    #[test]
    fn the_users_local_settings_are_read_and_a_broken_file_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        assert_eq!(local_settings(repo), LocalSettings::None);

        fs::create_dir_all(repo.join(".claude")).unwrap();
        let file = repo.join(".claude/settings.local.json");
        fs::write(&file, r#"{"enabledPlugins": {"a@b": true}, "hooks": {"Stop": []}}"#).unwrap();
        let before = fs::read(&file).unwrap();
        let LocalSettings::Some(settings) = local_settings(repo) else { panic!("not read") };
        assert_eq!(settings["enabledPlugins"]["a@b"], true);
        assert_eq!(fs::read(&file).unwrap(), before, "the user's file was rewritten");

        for (broken, word) in [("{not json", "JSON"), ("[1, 2]", "object"), ("\"text\"", "object"), ("", "JSON")] {
            fs::write(&file, broken).unwrap();
            let LocalSettings::Broken(why) = local_settings(repo) else { panic!("{broken:?} was accepted") };
            assert!(why.contains(word), "{broken:?}: {why}");
        }
        fs::write(&file, vec![b' '; MAX_SETTINGS_BYTES as usize + 1]).unwrap();
        assert!(matches!(local_settings(repo), LocalSettings::Broken(_)), "a file over the cap");
        fs::remove_file(&file).unwrap();
        fs::create_dir_all(&file).unwrap();
        assert!(matches!(local_settings(repo), LocalSettings::Broken(_)), "a folder where the file should be");
    }

    #[test]
    fn a_project_gets_a_folder_of_its_own_name_or_none() {
        let native = Path::new("/data/.local/native");
        assert_eq!(dest_under(native, "pilot-app").unwrap(), native.join("checkouts").join("pilot-app"));
        assert_eq!(dest_under(native, "app_2.0").unwrap(), native.join("checkouts").join("app_2.0"));
        for bad in ["", ".", "..", ".hidden", "a/b", "a\\b", "with space", "_globals/x", "név", "a\0b", &"x".repeat(101)] {
            assert!(dest_under(native, bad).is_err(), "{bad:?} became a folder");
        }
    }

    /// The native checkout of the World's remote, and the area's folder for
    /// run worktrees.
    #[cfg(unix)]
    async fn run_area(w: &World) -> (PathBuf, PathBuf) {
        let checkout = w.path("native/checkouts/pilot");
        w.checkouts.ensure(&w.path("user"), &checkout).await.expect("cloned");
        (checkout, run_worktrees_under(&w.path("native")))
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_gets_its_own_worktree_at_its_base_on_its_own_branch() {
        use std::os::unix::fs::PermissionsExt;
        let w = World::new();
        let (checkout, root) = run_area(&w).await;
        let base = w.head("native/checkouts/pilot");
        let dest = run_worktree_under(&w.path("native"), "pilot", "pilot-t1-r1-ab12").unwrap();
        // A newer commit in the checkout: the worktree is still made at the base given.
        fs::write(checkout.join("later.txt"), "later\n").unwrap();
        git(&checkout, &["add", "later.txt"]);
        git(&checkout, &["commit", "-q", "-m", "later"]);
        let later = git(&checkout, &["rev-parse", "HEAD"]);

        let made = w.checkouts.add_run_worktree(&checkout, &root, &dest, "bhq/pilot-t1-r1-ab12", &base).await.expect("made");
        assert_eq!(made, RunWorktree { path: dest.clone(), branch: "bhq/pilot-t1-r1-ab12".into(), base: base.clone() });
        assert_eq!(git(&dest, &["rev-parse", "HEAD"]), base);
        assert_ne!(base, later);
        assert_eq!(git(&dest, &["rev-parse", "--abbrev-ref", "HEAD"]), "bhq/pilot-t1-r1-ab12");
        for dir in [&root, &root.join("pilot")] {
            assert_eq!(fs::metadata(dir).unwrap().permissions().mode() & 0o777, 0o700, "{} is not private", dir.display());
        }

        // A second run of the same name is refused, and the first is untouched.
        let again = w.checkouts.add_run_worktree(&checkout, &root, &dest, "bhq/pilot-t1-r1-cd34", &base).await;
        assert!(again.unwrap_err().to_string().contains("is there already"));
        // A branch is never reused.
        let other = root.join("pilot/pilot-t1-r2-cd34");
        assert!(w.checkouts.add_run_worktree(&checkout, &root, &other, "bhq/pilot-t1-r1-ab12", &base).await.is_err());
        assert!(!other.exists(), "a refused add left a folder");
        assert_eq!(git(&dest, &["rev-parse", "HEAD"]), base);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_worktree_is_refused_for_a_bad_name_base_or_place() {
        let w = World::new();
        let (checkout, root) = run_area(&w).await;
        let base = w.head("native/checkouts/pilot");
        let dest = root.join("pilot/run-1");
        let add = |dest: PathBuf, branch: &'static str, base: String| {
            let (w, checkout, root) = (&w, checkout.clone(), root.clone());
            async move { w.checkouts.add_run_worktree(&checkout, &root, &dest, branch, &base).await }
        };
        for branch in ["main", "bhq/", "bhq/a/b", "bhq/-x", "bhq/a..b", "bhq/.a", "feature/x"] {
            assert!(add(dest.clone(), branch, base.clone()).await.is_err(), "{branch:?} was taken");
        }
        for bad in [base[..12].to_string(), base.to_uppercase(), "HEAD".into(), "f".repeat(40)] {
            assert!(add(dest.clone(), "bhq/run-1", bad.clone()).await.is_err(), "{bad:?} was taken as a base");
        }
        // Not under the area's folder, or under it only by a relative step.
        assert!(add(w.path("elsewhere/run-1"), "bhq/run-1", base.clone()).await.is_err());
        assert!(add(root.join("pilot/../../escape"), "bhq/run-1", base.clone()).await.is_err());
        assert!(add(root.clone(), "bhq/run-1", base.clone()).await.is_err());
        assert!(!w.path("escape").exists() && !w.path("elsewhere").exists());
        for (project, run) in [("a/b", "r"), ("p", ".."), ("", "r"), ("p", "with space")] {
            assert!(run_worktree_under(&w.path("native"), project, run).is_err(), "{project:?}/{run:?} became a folder");
        }
        assert!(!dest.exists(), "a refused add left a worktree");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_worktree_is_not_made_through_a_link() {
        let w = World::new();
        let (checkout, root) = run_area(&w).await;
        let base = w.head("native/checkouts/pilot");
        let outside = w.path("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("pilot")).unwrap();
        let before = fs::metadata(&outside).unwrap().permissions();

        let made = w.checkouts.add_run_worktree(&checkout, &root, &root.join("pilot/run-1"), "bhq/run-1", &base).await;
        assert!(made.unwrap_err().to_string().contains("link"));
        assert!(fs::read_dir(&outside).unwrap().next().is_none(), "something was made through the link");
        assert_eq!(fs::metadata(&outside).unwrap().permissions(), before, "the link's target was made private");

        // The area's folder itself as a link is refused too.
        let w2 = World::new();
        let (checkout2, root2) = run_area(&w2).await;
        fs::create_dir_all(root2.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(w2.path("seed"), &root2).unwrap();
        let base2 = w2.head("native/checkouts/pilot");
        assert!(w2.checkouts.add_run_worktree(&checkout2, &root2, &root2.join("pilot/r"), "bhq/r", &base2).await.is_err());
        assert!(!w2.path("seed/pilot").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_clean_run_worktree_is_removed_and_its_branch_kept() {
        let w = World::new();
        let (checkout, root) = run_area(&w).await;
        let base = w.head("native/checkouts/pilot");
        let dest = root.join("pilot/run-1");
        w.checkouts.add_run_worktree(&checkout, &root, &dest, "bhq/run-1", &base).await.unwrap();
        // Work the run committed, and build output git ignores.
        fs::write(dest.join("done.txt"), "done\n").unwrap();
        git(&dest, &["add", "done.txt"]);
        git(&dest, &["commit", "-q", "-m", "done"]);
        let tip = git(&dest, &["rev-parse", "HEAD"]);

        assert_eq!(w.checkouts.remove_run_worktree(&checkout, &root, &dest, "bhq/run-1", None).await.unwrap(), Removal::Removed { report_removed: false });
        assert!(!dest.exists());
        assert_eq!(git(&checkout, &["rev-parse", "refs/heads/bhq/run-1"]), tip, "the run's branch went with its worktree");
        // Asked again: gone, not an error.
        assert_eq!(w.checkouts.remove_run_worktree(&checkout, &root, &dest, "bhq/run-1", None).await.unwrap(), Removal::Gone);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_worktree_with_only_its_kept_report_pending_is_removed() {
        let w = World::new();
        let (checkout, root) = run_area(&w).await;
        let base = w.head("native/checkouts/pilot");
        let dest = root.join("pilot/run-1");
        w.checkouts.add_run_worktree(&checkout, &root, &dest, "bhq/run-1", &base).await.unwrap();
        fs::write(dest.join(REPORT_FILE), "# Report\nall done\n").unwrap();

        // The report not kept yet, or kept with other bytes: the worktree stays, report and all.
        assert!(matches!(w.checkouts.remove_run_worktree(&checkout, &root, &dest, "bhq/run-1", None).await.unwrap(), Removal::Kept { .. }));
        let changed = w.checkouts.remove_run_worktree(&checkout, &root, &dest, "bhq/run-1", Some(b"# Report\nan older copy\n")).await.unwrap();
        assert!(matches!(changed, Removal::Kept { ref why } if why.contains("changed")), "{changed:?}");
        assert!(dest.join(REPORT_FILE).exists());

        let removed = w.checkouts.remove_run_worktree(&checkout, &root, &dest, "bhq/run-1", Some(b"# Report\nall done\n")).await.unwrap();
        assert_eq!(removed, Removal::Removed { report_removed: true });
        assert!(!dest.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_worktree_with_other_work_pending_is_kept_whole() {
        let w = World::new();
        let (checkout, root) = run_area(&w).await;
        let base = w.head("native/checkouts/pilot");
        let report = b"# Report\n";
        for (i, (file, body)) in [("README.md", "changed\n"), ("new.txt", "new\n")].into_iter().enumerate() {
            let dest = root.join(format!("pilot/run-{i}"));
            w.checkouts.add_run_worktree(&checkout, &root, &dest, &format!("bhq/run-{i}"), &base).await.unwrap();
            fs::write(dest.join(REPORT_FILE), report).unwrap();
            fs::write(dest.join(file), body).unwrap();
            let kept = w.checkouts.remove_run_worktree(&checkout, &root, &dest, &format!("bhq/run-{i}"), Some(report)).await.unwrap();
            assert!(matches!(kept, Removal::Kept { ref why } if why.contains("2 pending")), "{kept:?}");
            assert_eq!(fs::read(dest.join(REPORT_FILE)).unwrap(), report, "the report went from a kept worktree");
            assert_eq!(fs::read_to_string(dest.join(file)).unwrap(), body);
        }
        // A report committed by the run is not the pending file: a clean tree goes.
        let dest = root.join("pilot/run-committed");
        w.checkouts.add_run_worktree(&checkout, &root, &dest, "bhq/run-committed", &base).await.unwrap();
        fs::write(dest.join(REPORT_FILE), report).unwrap();
        git(&dest, &["add", REPORT_FILE]);
        git(&dest, &["commit", "-q", "-m", "report"]);
        assert_eq!(w.checkouts.remove_run_worktree(&checkout, &root, &dest, "bhq/run-committed", None).await.unwrap(), Removal::Removed { report_removed: false });
        // Something that is not a worktree of the checkout is left alone.
        let stray = root.join("pilot/stray");
        fs::create_dir_all(&stray).unwrap();
        fs::write(stray.join("keep.txt"), "keep\n").unwrap();
        assert!(w.checkouts.remove_run_worktree(&checkout, &root, &stray, "bhq/stray", None).await.is_err());
        assert!(stray.join("keep.txt").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_worktree_with_an_ignored_file_is_kept() {
        let w = World::new();
        let (checkout, root) = run_area(&w).await;
        let base = w.head("native/checkouts/pilot");
        let dest = root.join("pilot/run-1");
        w.checkouts.add_run_worktree(&checkout, &root, &dest, "bhq/run-1", &base).await.unwrap();
        fs::write(dest.join(".gitignore"), "out/\n.env.local\n").unwrap();
        git(&dest, &["add", ".gitignore"]);
        git(&dest, &["commit", "-q", "-m", "ignore"]);
        fs::create_dir_all(dest.join("out")).unwrap();
        fs::write(dest.join("out/deliverable.bin"), "made\n").unwrap();
        fs::write(dest.join(".env.local"), "setting\n").unwrap();
        assert_eq!(git(&dest, &["status", "--porcelain", "--untracked-files=all"]), "", "the files are not ignored");

        let kept = w.checkouts.remove_run_worktree(&checkout, &root, &dest, "bhq/run-1", None).await.unwrap();
        assert!(matches!(kept, Removal::Kept { ref why } if why.contains("!!")), "{kept:?}");
        assert_eq!(fs::read_to_string(dest.join("out/deliverable.bin")).unwrap(), "made\n");
        assert_eq!(fs::read_to_string(dest.join(".env.local")).unwrap(), "setting\n");

        // With its report kept, an ignored file still keeps it.
        fs::remove_file(dest.join(".env.local")).unwrap();
        fs::write(dest.join(REPORT_FILE), "r\n").unwrap();
        let kept = w.checkouts.remove_run_worktree(&checkout, &root, &dest, "bhq/run-1", Some(b"r\n")).await.unwrap();
        assert!(matches!(kept, Removal::Kept { .. }), "{kept:?}");
        assert!(dest.join(REPORT_FILE).exists() && dest.join("out/deliverable.bin").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn another_worktree_of_the_same_clone_at_a_runs_path_is_not_removed() {
        let w = World::new();
        let (checkout, root) = run_area(&w).await;
        let base = w.head("native/checkouts/pilot");
        let (a, b) = (root.join("pilot/run-a"), root.join("pilot/run-b"));
        w.checkouts.add_run_worktree(&checkout, &root, &a, "bhq/run-a", &base).await.unwrap();
        w.checkouts.add_run_worktree(&checkout, &root, &b, "bhq/run-b", &base).await.unwrap();
        assert_eq!(w.checkouts.remove_run_worktree(&checkout, &root, &a, "bhq/run-a", None).await.unwrap(), Removal::Removed { report_removed: false });
        // Run b's worktree is moved, by hand, into run a's place.
        fs::rename(&b, &a).unwrap();

        // Asked as run a: another branch is there.
        let as_a = w.checkouts.remove_run_worktree(&checkout, &root, &a, "bhq/run-a", None).await;
        assert!(as_a.unwrap_err().to_string().contains("not on the run's branch"));
        // Asked as run b at a's path: git registers run b elsewhere.
        let as_b = w.checkouts.remove_run_worktree(&checkout, &root, &a, "bhq/run-b", None).await;
        assert!(as_b.unwrap_err().to_string().contains("registers no worktree"));
        assert!(a.join("README.md").exists(), "the moved worktree was removed");
        assert!(a.join(".git").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn no_hook_of_the_clones_runs_when_a_run_worktree_is_made() {
        use std::os::unix::fs::PermissionsExt;
        let w = World::new();
        let (checkout, root) = run_area(&w).await;
        let base = w.head("native/checkouts/pilot");
        let ran = w.path("hook-ran");
        let hook = format!("#!/bin/sh\necho \"$0\" >> '{}'\n", ran.display());
        // The clone's own hooks folder, and a configured one.
        let own = checkout.join(".git/hooks/post-checkout");
        fs::write(&own, &hook).unwrap();
        fs::set_permissions(&own, fs::Permissions::from_mode(0o755)).unwrap();
        // The hook works when git runs it.
        git(&checkout, &["checkout", "-q", "--detach"]);
        assert!(ran.exists(), "the test's hook does not run at all");
        fs::remove_file(&ran).unwrap();
        git(&checkout, &["checkout", "-q", "main"]);
        fs::remove_file(&ran).unwrap();

        let dest = root.join("pilot/run-1");
        w.checkouts.add_run_worktree(&checkout, &root, &dest, "bhq/run-1", &base).await.unwrap();
        assert!(!ran.exists(), "a checkout hook ran on the host: {:?}", fs::read_to_string(&ran));

        let configured = w.path("configured-hooks");
        fs::create_dir_all(&configured).unwrap();
        fs::write(configured.join("post-checkout"), &hook).unwrap();
        fs::set_permissions(configured.join("post-checkout"), fs::Permissions::from_mode(0o755)).unwrap();
        git(&checkout, &["config", "core.hooksPath", configured.to_str().unwrap()]);
        w.checkouts.add_run_worktree(&checkout, &root, &root.join("pilot/run-2"), "bhq/run-2", &base).await.unwrap();
        assert!(!ran.exists(), "a configured checkout hook ran on the host");
        // The clone's configuration itself is as it was.
        assert_eq!(git(&checkout, &["config", "core.hooksPath"]), configured.to_str().unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn two_adds_at_one_place_at_once_make_one_worktree_and_the_loser_removes_nothing() {
        let w = World::new();
        let (checkout, root) = run_area(&w).await;
        let base = w.head("native/checkouts/pilot");
        let dest = root.join("pilot/run-1");
        let (one, two) = tokio::join!(
            w.checkouts.add_run_worktree(&checkout, &root, &dest, "bhq/run-1", &base),
            w.checkouts.add_run_worktree(&checkout, &root, &dest, "bhq/run-1b", &base),
        );
        let (won, lost) = match (one, two) {
            (Ok(made), Err(e)) | (Err(e), Ok(made)) => (made, e),
            other => panic!("not one of each: {other:?}"),
        };
        assert!(lost.to_string().contains("is there already"), "{lost:#}");
        assert_eq!(git(&dest, &["rev-parse", "--abbrev-ref", "HEAD"]), won.branch);
        assert!(dest.join("README.md").exists(), "the loser removed the winner's worktree");

        // A branch already there is refused before anything is made.
        let other = root.join("pilot/run-2");
        let again = w.checkouts.add_run_worktree(&checkout, &root, &other, &won.branch, &base).await;
        assert!(again.unwrap_err().to_string().contains("never reused"));
        assert!(!other.exists());
        assert!(dest.join("README.md").exists());
    }
}
