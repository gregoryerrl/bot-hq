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

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use serde_json::Value;

use crate::meeting::external::run_bounded;
use crate::native::claude_cli::task_env;

/// What a hook installed by bot-hq's policy layer carries.
const MANAGED_MARKER: &str = "managed-by: bot-hq policy-check";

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

/// Time limits: for a command that touches no network, for a fetch, for a clone.
const LOCAL: Duration = Duration::from_secs(30);
const FETCH: Duration = Duration::from_secs(180);
const CLONE: Duration = Duration::from_secs(900);

/// Whether two existing folders are one.
fn same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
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
    async fn own(&self, dest: &Path) -> tokio::sync::OwnedMutexGuard<()> {
        let owner = {
            let mut owners = self.owners.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            owners.entry(dest.to_path_buf()).or_default().clone()
        };
        owner.lock_owned().await
    }

    /// Run git in `cwd`: its exit code, its trimmed output, and the first
    /// line of what it said on failure. An error when it could not be run or
    /// did not finish in time.
    async fn run<I, S>(&self, cwd: &Path, args: I, limit: Duration) -> Result<(Option<i32>, String, String)>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut cmd = crate::process::tokio_command("git");
        cmd.current_dir(cwd).args(args).env_clear().envs(self.env.iter().map(|(name, value)| (name, value)));
        let out = run_bounded(cmd, 1024 * 1024, limit).await.context("git")?;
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

    /// The default follows the project's published branch. A project can opt
    /// into committed local main in its own Git config; its native clone then
    /// imports objects locally and disables pushes to origin before launch.
    pub async fn task_base(&self, user: &Path, checkout: &Path) -> Result<(Base, bool)> {
        match self.run(user, ["config","--local","--get-all","bothq.taskBase"], LOCAL).await? {
            (Some(1), _, _) => return Ok((self.refresh(checkout, None).await?, false)),
            (Some(0), value, _) if value == "local-main" => {}
            (Some(0), _, _) => bail!("unsupported bothq.taskBase in the registered project's local Git config"),
            (_, _, reason) => bail!("could not read the project's task base: {reason}"),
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
        let expected = self.git(&source, ["rev-parse", "--verify", "refs/heads/main^{commit}"], LOCAL).await
            .context("reading committed main from the registered local repository")?;
        self.git(checkout, [
            OsStr::new("fetch"), OsStr::new("--quiet"), OsStr::new("--no-tags"), OsStr::new("--no-recurse-submodules"),
            OsStr::new("--"), source.as_os_str(), OsStr::new("refs/heads/main"),
        ], FETCH).await.context("fetching committed main from the registered local repository")?;
        let commit = self.git(checkout, ["rev-parse","--verify","FETCH_HEAD^{commit}"], LOCAL).await?;
        ensure!(commit == expected, "local main changed or the fetched commit differs; retry the start");
        let before = self.git(checkout, ["rev-parse","--verify","HEAD"], LOCAL).await?;
        let tree = self.settle(checkout, "main", &commit, &commit, &before).await?;
        let head = self.git(checkout, ["rev-parse","--verify","HEAD"], LOCAL).await?;
        ensure!(matches!(tree, Tree::Left { .. }) || head == commit, "native checkout did not settle at the selected local commit");
        Ok((Base {branch:"main".into(),commit,head,tree},true))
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
}
