//! A host-run commit of a Codex run's worktree (`task_commit`): git's part.
//! The runner ([`crate::native::runner`]) holds the run's fence around it,
//! records each step in `codex_commits`, and answers.
//!
//! **No program the worker could have named runs.** Every git call here is
//! made with no global or system configuration (`GIT_CONFIG_GLOBAL=/dev/null`,
//! `GIT_CONFIG_NOSYSTEM=1`) and with hooks, the file-system monitor, an
//! attributes file and signing switched off on its command line
//! ([`ISOLATED`]). What the clone's own configuration (and the worktree's)
//! still says is screened first ([`Checkouts::commit_screen`]): a filter, a
//! diff or merge driver, a pager, an editor, an ssh command, a signing
//! program, or a setting read from a file outside the clone refuses the
//! commit. A `.gitattributes` in the tree that names a filter then names one
//! with no program.
//!
//! **The user's index is never written but by git's own protocol.** The
//! worktree's `index.lock` is created (`O_EXCL`) and held empty while the
//! commit is made on a private copy of the index ([`IndexLock`]); a `git add`
//! of the user's fails on it meanwhile. Once the branch is moved, the copy's
//! bytes are written into the lock and the lock renamed onto the index.
use super::*;

use std::io::Write as _;

/// The command line every git call of a commit carries.
const ISOLATED: [&str; 10] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.attributesFile=/dev/null",
    "-c",
    "commit.gpgSign=false",
    "-c",
    "core.splitIndex=false",
];

/// How long one step of a commit may take (`add -A` of a large tree included).
const STEP: Duration = Duration::from_secs(120);

/// The most of a diff that is read for the screens: one larger is refused, never read in part.
const DIFF_BYTES: usize = 16 * 1024 * 1024;

/// Settings whose value is a program git may run, or a driver of one: any of
/// them in the clone's configuration refuses a commit. Keys are as git lists
/// them (lower case, the subsection as written). An include is screened by
/// where what it brings in comes from ([`Checkouts::commit_screen`]).
fn runs_a_program(key: &str) -> bool {
    ["filter.", "diff.", "merge.", "gpg.", "pager."].iter().any(|prefix| key.starts_with(prefix))
        || matches!(key, "core.sshcommand" | "core.pager" | "core.editor" | "core.askpass" | "core.gitproxy" | "sequence.editor")
}

/// What the policy screens a commit by, as the classic side resolved it for
/// the project (the area does not read the policy layer itself): the first
/// forbidden word of a message, the first forbidden word of the lines the
/// commit adds, and the committed append-only files the commit's name-status
/// lines (`S<TAB>path`) would change.
pub struct Screens {
    pub message: Box<dyn Fn(&str) -> Option<String> + Send + Sync>,
    pub content: Box<dyn Fn(&str) -> Option<String> + Send + Sync>,
    pub immutable: Box<dyn Fn(&str) -> Vec<String> + Send + Sync>,
}

/// A name and an address, as git makes a commit's author or committer of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ident {
    pub name: String,
    pub email: String,
}

impl Ident {
    pub fn shown(&self) -> String {
        format!("{} <{}>", self.name, self.email)
    }
}

/// `Name <address> <seconds> <zone>` (or without the date): the name and the address.
fn ident_of(said: &str) -> Option<Ident> {
    let (who, _) = said.trim_end().rsplit_once('>')?;
    let (name, email) = who.rsplit_once(" <")?;
    Some(Ident { name: name.to_string(), email: email.to_string() })
}

/// Where a worktree's git keeps its own files and the clone's shared ones.
#[derive(Debug, Clone)]
pub struct CommitPlace {
    pub gitdir: PathBuf,
    pub common: PathBuf,
}

impl CommitPlace {
    pub fn index(&self) -> PathBuf {
        self.gitdir.join("index")
    }
}

/// What a commit made, before the branch is moved to it.
#[derive(Debug, Clone)]
pub struct Made {
    pub parent: String,
    pub tree: String,
    pub commit: String,
}

/// The lines a patch adds: every `+` line inside a hunk, its content
/// whatever it begins with (an added `++x` is `+++x` in the patch). A file's
/// header lines (`+++ b/path`) stand between its `diff --git` and its first
/// `@@`, and are never taken for content.
pub fn added_lines(patch: &str) -> String {
    let mut in_header = false;
    let mut out = Vec::new();
    for line in patch.lines() {
        if line.starts_with("diff --git ") {
            in_header = true;
        } else if line.starts_with("@@") {
            in_header = false;
        } else if !in_header {
            if let Some(added) = line.strip_prefix('+') {
                out.push(added);
            }
        }
    }
    out.join("\n")
}

/// Arguments as git is given them.
fn os<'a>(args: &[&'a str]) -> Vec<&'a OsStr> {
    args.iter().map(|arg| OsStr::new(*arg)).collect()
}

/// A refusal: its code and its words.
pub type Refusal = (&'static str, String);

/// The worktree's `index.lock`, created by this commit and held while it is made.
pub struct IndexLock {
    pub path: PathBuf,
    index: PathBuf,
    file: std::fs::File,
    /// What the lock was as created: see [`lock_identity`].
    pub identity: String,
}

/// A lock that is dropped (an error, a cancelled call) is taken back when it
/// is still this commit's file; one renamed onto the index is not there.
impl Drop for IndexLock {
    fn drop(&mut self) {
        self.release();
    }
}

/// A lock file's identity as recorded: its inode (where there is one) and
/// its change time. A reconcile removes a recorded lock only when it is
/// still this very file and still empty.
pub fn lock_identity(meta: &std::fs::Metadata) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        format!("{}:{}:{}.{:09}", meta.dev(), meta.ino(), meta.mtime(), meta.mtime_nsec())
    }
    #[cfg(not(unix))]
    {
        let at = meta.modified().ok().and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default();
        format!("{}.{:09}", at.as_secs(), at.subsec_nanos())
    }
}

/// Whether `path` is now the very file `file` is open on.
fn is_this_file(path: &Path, file: &std::fs::File) -> bool {
    let (Ok(there), Ok(ours)) = (std::fs::symlink_metadata(path), file.metadata()) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        there.file_type().is_file() && (there.dev(), there.ino()) == (ours.dev(), ours.ino())
    }
    #[cfg(not(unix))]
    {
        there.file_type().is_file() && there.len() == ours.len() && there.modified().ok() == ours.modified().ok()
    }
}

impl IndexLock {
    /// Create the worktree's `index.lock`; `None` when one is there already
    /// (git, or the user, holds the index), and nothing is done then.
    pub fn take(place: &CommitPlace) -> Result<Option<IndexLock>> {
        let path = place.gitdir.join("index.lock");
        let file = match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(None),
            Err(e) => return Err(e).with_context(|| format!("creating {}", path.display())),
        };
        let identity = lock_identity(&file.metadata().with_context(|| format!("reading {}", path.display()))?);
        Ok(Some(IndexLock { path, index: place.index(), file, identity }))
    }

    /// Remove the lock, when it is still the file this commit made.
    pub fn release(&self) {
        if is_this_file(&self.path, &self.file) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    /// Put the index made in `staging` in place, by git's own protocol: its
    /// bytes written into the lock and made durable, then the lock renamed
    /// onto the index. An error says what was not done; the lock is left to
    /// [`Self::release`].
    pub fn install(&mut self, staging: &Path) -> std::result::Result<(), String> {
        let bytes = std::fs::read(staging).map_err(|e| format!("the new index could not be read ({e})"))?;
        if !is_this_file(&self.path, &self.file) {
            return Err(format!("{} is no longer the lock this commit made", self.path.display()));
        }
        self.file.write_all(&bytes).map_err(|e| format!("the new index could not be written into {} ({e})", self.path.display()))?;
        self.file.sync_all().map_err(|e| format!("the new index could not be made durable ({e})"))?;
        std::fs::rename(&self.path, &self.index).map_err(|e| format!("{} could not be renamed onto the index ({e})", self.path.display()))
    }
}

impl Checkouts {
    /// git with no configuration outside the clone, and [`ISOLATED`].
    async fn isolated(&self, cwd: &Path, args: &[&OsStr], extra: &[(&str, &OsStr)], cap: usize) -> Result<Output> {
        let mut cmd = crate::process::tokio_command("git");
        cmd.current_dir(cwd)
            .env_clear()
            .envs(self.env.iter().map(|(name, value)| (name, value)))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        for (name, value) in extra {
            cmd.env(name, value);
        }
        cmd.args(ISOLATED).args(args);
        run_bounded(cmd, cap, STEP).await.context("git")
    }

    /// [`Self::isolated`], its trimmed output when it exits with 0.
    async fn isolated_ok(&self, cwd: &Path, args: &[&str], extra: &[(&str, &OsStr)]) -> Result<String> {
        let args = os(args);
        let out = self.isolated(cwd, &args, extra, 1024 * 1024).await?;
        ensure!(out.code == Some(0) && !out.truncated, "git {}: {}", args.first().and_then(|a| a.to_str()).unwrap_or(""), out.reason());
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Who a commit is by as git resolves it in the user's checkout of the
    /// project (`git var`, its own configuration and the user's): the
    /// author and the committer, names and addresses (no date).
    pub async fn commit_identity(&self, user_repo: &Path) -> Result<std::result::Result<(Ident, Ident), Refusal>> {
        let mut found = Vec::new();
        for role in ["AUTHOR", "COMMITTER"] {
            let var = format!("GIT_{role}_IDENT");
            let out = self.out(user_repo, ["var", var.as_str()], LOCAL).await?;
            if out.code != Some(0) {
                let why = out.stderr.lines().rev().find_map(|line| line.trim().strip_prefix("fatal: ")).map(str::to_string).unwrap_or_else(|| out.reason());
                return Ok(Err(("no_identity", format!("git gives no {} in the project's checkout ({}): {}", role.to_ascii_lowercase(), user_repo.display(), clip_chars(&why, 300)))));
            }
            let said = String::from_utf8_lossy(&out.stdout).to_string();
            let Some(ident) = ident_of(&said) else {
                bail!("git var {var} in the project's checkout gave what is no identity");
            };
            found.push(ident);
        }
        let committer = found.pop().unwrap_or_else(|| Ident { name: String::new(), email: String::new() });
        let author = found.pop().unwrap_or_else(|| committer.clone());
        Ok(Ok((author, committer)))
    }

    /// The worktree's own git folder and the clone's shared one.
    pub async fn commit_place(&self, worktree: &Path) -> Result<CommitPlace> {
        let said = self.isolated_ok(worktree, &["rev-parse", "--path-format=absolute", "--git-dir", "--git-common-dir"], &[]).await?;
        let mut lines = said.lines();
        let (Some(gitdir), Some(common)) = (lines.next(), lines.next()) else {
            bail!("git named no git folder for {}", worktree.display());
        };
        Ok(CommitPlace { gitdir: PathBuf::from(gitdir), common: PathBuf::from(common) })
    }

    /// Refuse a commit that git would hand to a program (`git_drivers`), or
    /// that would land in the middle of another operation (`git_busy`).
    pub async fn commit_screen(&self, worktree: &Path, place: &CommitPlace) -> Result<std::result::Result<(), Refusal>> {
        let args = os(&["config", "--list", "--show-origin", "--show-scope", "-z"]);
        let out = self.isolated(worktree, &args, &[], 1024 * 1024).await?;
        ensure!(out.code == Some(0) && !out.truncated, "git config: {}", out.reason());
        let common = place.common.canonicalize().with_context(|| format!("reading {}", place.common.display()))?;
        let listed = String::from_utf8_lossy(&out.stdout).to_string();
        let mut fields = listed.split('\0');
        let mut worktree_config = false;
        while let (Some(scope), Some(origin), Some(entry)) = (fields.next(), fields.next(), fields.next()) {
            if scope.is_empty() && origin.is_empty() {
                break;
            }
            // The settings of this very command line ([`ISOLATED`]).
            if scope == "command" {
                continue;
            }
            let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
            let key = key.to_ascii_lowercase();
            let inside = origin.strip_prefix("file:").is_some_and(|file| {
                let file = Path::new(file);
                let file = if file.is_absolute() { file.to_path_buf() } else { worktree.join(file) };
                file.canonicalize().is_ok_and(|file| file.starts_with(&common))
            });
            if !inside {
                return Ok(Err(("git_drivers", format!("git reads `{key}` from {origin}, outside the clone; nothing is committed while the run's git reads settings from elsewhere"))));
            }
            if runs_a_program(&key) {
                return Ok(Err(("git_drivers", format!("the clone's configuration sets `{key}` ({origin}): git could run a program of it, so nothing is committed by bot-hq here. Remove the setting, or commit in the worktree yourself"))));
            }
            if key == "extensions.worktreeconfig" && matches!(value.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1") {
                worktree_config = true;
            }
        }
        if worktree_config && std::fs::symlink_metadata(place.gitdir.join("config.worktree")).is_ok() {
            return Ok(Err(("git_drivers", "the run's worktree has a configuration of its own (`config.worktree`); nothing is committed by bot-hq here".into())));
        }
        for busy in ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-merge", "rebase-apply", "BISECT_LOG"] {
            if std::fs::symlink_metadata(place.gitdir.join(busy)).is_ok() {
                return Ok(Err(("git_busy", format!("an operation is in progress in the run's worktree ({busy} is there); nothing is committed until it is finished or given up"))));
            }
        }
        let unmerged = self.isolated_ok(worktree, &["ls-files", "-u", "-z"], &[]).await?;
        if !unmerged.is_empty() {
            return Ok(Err(("git_busy", "the run's index holds unmerged entries; nothing is committed until they are resolved".into())));
        }
        Ok(Ok(()))
    }

    /// The commit `branch` is at, as git reads it in `worktree` (`None`: it names none).
    pub async fn commit_branch_at(&self, worktree: &Path, branch: &str) -> Result<Option<String>> {
        let refname = format!("refs/heads/{branch}");
        let args = os(&["rev-parse", "--verify", "--quiet", "--end-of-options", refname.as_str()]);
        let out = self.isolated(worktree, &args, &[], 4096).await?;
        Ok(match out.code {
            Some(0) => Some(String::from_utf8_lossy(&out.stdout).trim().to_string()),
            Some(1) => None,
            _ => bail!("git rev-parse: {}", out.reason()),
        })
    }

    /// Whether the user's index of `worktree` holds the tree of `commit`.
    pub async fn commit_index_holds(&self, worktree: &Path, commit: &str) -> Result<bool> {
        let args = os(&["diff-index", "--cached", "--quiet", "--end-of-options", commit]);
        let out = self.isolated(worktree, &args, &[], 4096).await?;
        Ok(match out.code {
            Some(0) => true,
            Some(1) => false,
            _ => bail!("git diff-index: {}", out.reason()),
        })
    }

    /// Make the commit on a copy of the index (`staging`), and screen what it
    /// adds: everything in the worktree (`add -A`), the tree written, the
    /// commit made on the branch's commit with `message_file` and `who`. The
    /// branch is not moved here, and the user's index is not touched.
    #[allow(clippy::too_many_arguments)]
    pub async fn commit_make(&self, worktree: &Path, place: &CommitPlace, branch: &str, staging: &Path, message_file: &Path, who: &(Ident, Ident), screens: &Screens) -> Result<std::result::Result<Made, Refusal>> {
        let on = self.isolated_ok(worktree, &["symbolic-ref", "--quiet", "HEAD"], &[]).await.unwrap_or_default();
        if on != format!("refs/heads/{branch}") {
            return Ok(Err(("worktree_not_owned", format!("the run's worktree is not on its branch {branch} ({on:?}); nothing was committed"))));
        }
        let Some(parent) = self.commit_branch_at(worktree, branch).await? else {
            return Ok(Err(("worktree_not_owned", format!("the run's branch {branch} names no commit; nothing was committed"))));
        };
        match std::fs::copy(place.index(), staging) {
            // Every entry of the copy made racy: its index's time is set to the first second after
            // the epoch (git reads 0 as no time), so `add` compares each tracked file's content
            // rather than trusting its cached stat — a same-size edit inside the second the index
            // recorded it (git keeps whole seconds unless built otherwise) is still read.
            Ok(_) => std::fs::File::options()
                .write(true)
                .open(staging)
                .and_then(|file| file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)))
                .with_context(|| format!("dating {} back", staging.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let _ = std::fs::remove_file(staging);
            }
            Err(e) => return Err(e).with_context(|| format!("copying {}", place.index().display())),
        }
        let index = [("GIT_INDEX_FILE", staging.as_os_str())];
        self.isolated_ok(worktree, &["add", "-A", "--", "."], &index).await.context("staging the worktree")?;
        let tree = self.isolated_ok(worktree, &["write-tree"], &index).await.context("writing the tree")?;
        let parent_tree = self.isolated_ok(worktree, &["rev-parse", "--verify", "--end-of-options", &format!("{parent}^{{tree}}")], &[]).await?;
        if tree == parent_tree {
            return Ok(Err(("nothing_to_commit", "the run's worktree holds nothing its branch does not have; nothing was committed".into())));
        }
        // The lines the commit adds, read whole, or no commit.
        // `--text`: an attribute (`binary`, `-diff`) cannot turn a file's hunks into "Binary files differ".
        let args = os(&["diff-tree", "-p", "--text", "--no-ext-diff", "--no-textconv", "--no-color", "-U0", "-r", "--end-of-options", parent.as_str(), tree.as_str()]);
        let diff = self.isolated(worktree, &args, &[], DIFF_BYTES).await?;
        if diff.code != Some(0) || diff.truncated {
            let why = if diff.truncated { format!("the diff is larger than {} MiB", DIFF_BYTES / (1024 * 1024)) } else { diff.reason() };
            return Ok(Err(("diff_unread", format!("what the commit adds could not be read whole ({why}), so it is not screened and nothing was committed"))));
        }
        let added = added_lines(&String::from_utf8_lossy(&diff.stdout));
        if let Some(word) = (screens.content)(&added) {
            return Ok(Err(("forbidden_word", format!("a line the commit adds carries `{word}`, which the project's policy keeps out of commits; nothing was committed"))));
        }
        let args = os(&["diff-tree", "-r", "--name-status", "-z", "--end-of-options", parent.as_str(), tree.as_str()]);
        let status = self.isolated(worktree, &args, &[], DIFF_BYTES).await?;
        if status.code != Some(0) || status.truncated {
            return Ok(Err(("diff_unread", format!("which files the commit changes could not be read ({}); nothing was committed", status.reason()))));
        }
        let fields: Vec<String> = String::from_utf8_lossy(&status.stdout).split('\0').map(str::to_string).collect();
        let mut lines = Vec::new();
        let mut at = 0;
        while at < fields.len() && !fields[at].is_empty() {
            let code = fields[at].clone();
            // A rename or a copy names two paths, everything else one.
            let paths = if code.starts_with('R') || code.starts_with('C') { 2 } else { 1 };
            if at + paths >= fields.len() {
                return Ok(Err(("diff_unread", "which files the commit changes could not be read; nothing was committed".into())));
            }
            let named: Vec<&str> = fields[at + 1..=at + paths].iter().map(String::as_str).collect();
            lines.push(format!("{code}\t{}", named.join("\t")));
            at += paths + 1;
        }
        let hits = (screens.immutable)(&lines.join("\n"));
        if !hits.is_empty() {
            return Ok(Err(("immutable_file", format!("the commit would change committed append-only files ({}): a committed migration is never edited, a new one is added. Nothing was committed", hits.join(", ")))));
        }
        let (author, committer) = who;
        let people = [
            ("GIT_AUTHOR_NAME", OsStr::new(&author.name)),
            ("GIT_AUTHOR_EMAIL", OsStr::new(&author.email)),
            ("GIT_COMMITTER_NAME", OsStr::new(&committer.name)),
            ("GIT_COMMITTER_EMAIL", OsStr::new(&committer.email)),
        ];
        let message = message_file.to_string_lossy().to_string();
        let commit = self.isolated_ok(worktree, &["commit-tree", tree.as_str(), "-p", parent.as_str(), "-F", message.as_str()], &people).await.context("making the commit")?;
        Ok(Ok(Made { parent, tree, commit }))
    }

    /// Move `branch` from `parent` to `commit`, and only from there
    /// (compare-and-swap). `false`: the branch is not at `parent`, and was not moved.
    pub async fn commit_move(&self, worktree: &Path, branch: &str, commit: &str, parent: &str) -> Result<bool> {
        let refname = format!("refs/heads/{branch}");
        let args = os(&["update-ref", "-m", "bot-hq task_commit", refname.as_str(), commit, parent]);
        let out = self.isolated(worktree, &args, &[], 4096).await?;
        if out.code == Some(0) {
            return Ok(true);
        }
        match self.commit_branch_at(worktree, branch).await? {
            Some(at) if at == commit => Ok(true),
            Some(at) if at != parent => Ok(false),
            _ => bail!("git update-ref: {}", out.reason()),
        }
    }

    /// The author and the committer the commit `hash` carries, as `Name <address>`.
    pub async fn commit_people(&self, worktree: &Path, hash: &str) -> Result<(String, String)> {
        let object = self.isolated_ok(worktree, &["cat-file", "commit", hash], &[]).await?;
        let mut found = (None, None);
        for line in object.lines().take_while(|line| !line.is_empty()) {
            if let Some(rest) = line.strip_prefix("author ") {
                found.0 = ident_of(rest).map(|who| who.shown());
            } else if let Some(rest) = line.strip_prefix("committer ") {
                found.1 = ident_of(rest).map(|who| who.shown());
            }
        }
        match found {
            (Some(author), Some(committer)) => Ok((author, committer)),
            _ => bail!("the commit {hash} names no author or committer"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_identity_is_read_without_its_date() {
        assert_eq!(ident_of("A Person <a@example.invalid> 1700000000 +0100"), Some(Ident { name: "A Person".into(), email: "a@example.invalid".into() }));
        assert_eq!(ident_of("nobody"), None);
    }

    #[test]
    fn every_line_a_hunk_adds_is_read_and_no_header() {
        let patch = "diff --git a/x b/x\nindex 1..2 100644\n--- a/x\n+++ b/x\n@@ -0,0 +1,2 @@\n+plain\n+++starts with two pluses\ndiff --git a/y b/y\n--- a/y\n+++ b/y\n@@ -1 +1 @@\n-old\n+new\n";
        assert_eq!(added_lines(patch), "plain\n++starts with two pluses\nnew");
    }

    #[test]
    fn settings_that_name_a_program_are_found() {
        for key in ["filter.lfs.clean", "diff.x.textconv", "merge.y.driver", "gpg.program", "core.sshcommand", "core.pager", "core.editor", "pager.log"] {
            assert!(runs_a_program(key), "{key}");
        }
        for key in ["user.name", "core.bare", "remote.origin.url", "bothq.taskbase", "include.path"] {
            assert!(!runs_a_program(key), "{key}");
        }
    }
}
