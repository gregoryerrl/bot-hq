//! Review on call: a reviewer model reads a project's committed work and
//! answers with findings in a fixed shape (Stage B item 4, v1: a Codex
//! reviewer on a worker home's daemon).
//!
//! **What it reads.** The work is pinned once, when the review is accepted
//! ([`Target`] → [`Pinned`]: commits, never a branch that moves), and copied
//! out of the project's native clone into a folder of the review's own
//! (`<native>/reviews/<id>/`): `src/` is the head tree, `base/` the base
//! versions of the changed files, `input/` the patch and the manifest. Only
//! regular files are written (symlinks and submodules are listed as omitted),
//! every path is checked before it is made, nothing is followed, and the whole
//! input is bounded before any model is asked. A task's worktree is never
//! read: what a run has not committed is not reviewed.
//!
//! **Where it runs.** On the worker home's daemon, in the worker's attested
//! posture ([`crate::native::codex::daemon::check_thread`]): reads outside the
//! review folder, writes outside it and the network are denied (measured on
//! 0.172.0, December 8). The folder itself is writable to the reviewer, so its
//! files are made read-only and the whole folder is hashed before the turn and
//! again after it: a review whose folder changed ends `snapshot_altered`, kept
//! to be read and never delivered.
//!
//! **What it answers.** The turn's `outputSchema` ([`output_schema`]) and the
//! host's own check ([`validate`]): a finding names a file of the snapshot, a
//! side and lines inside that file, or the whole answer is `invalid_output`
//! (its raw text kept). A finding off every changed hunk is kept, marked
//! `anchored: false`. A review carries no merge or publication authority.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// At most this many findings are kept of one answer; the rest are cut, and said to be.
pub const MAX_FINDINGS: usize = 50;
/// The patch a review is given, at most.
pub const MAX_PATCH_BYTES: usize = 2 * 1024 * 1024;
/// What the snapshot may hold in all (head tree, base files, patch).
pub const MAX_SNAPSHOT_BYTES: u64 = 400 * 1024 * 1024;
/// How many files the snapshot may hold.
pub const MAX_FILES: usize = 100_000;
/// The raw answer kept, at most.
pub const MAX_RAW_BYTES: usize = 256 * 1024;
/// A review's deadline: the default, and the bounds a caller may name.
pub const DEFAULT_DEADLINE_SECS: u32 = 600;
pub const MIN_DEADLINE_SECS: u32 = 60;
pub const MAX_DEADLINE_SECS: u32 = 1200;
/// What every result says.
pub const NO_AUTHORITY: &str = "A review carries no merge or publication authority.";

/// What a review is asked to read, as the caller names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Target {
    /// The commits from `base` (excluded) to `head`, found in the project's
    /// native clone or brought into it from the project's checkout ([`bring`]).
    Range { base: String, head: String },
    /// What a task's run has committed on its branch since it branched.
    Run { task: i64, run: i64 },
    /// One file of the tree at `rev` (the clone's `HEAD` when none), read whole.
    File { path: String, rev: Option<String> },
}

/// A target pinned to commits, once, when the review is accepted: the
/// commits, their trees, and the SHA-256 of the exact patch between the
/// trees. The snapshot is made from the trees, and its patch must have that
/// digest, or no review is sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pinned {
    pub target: Target,
    /// `None` for a file read whole.
    pub base: Option<String>,
    pub head: String,
    /// The file a `file` review is about.
    pub focus: Option<String>,
    pub head_tree: String,
    pub base_tree: Option<String>,
    /// The digest of the patch from `base_tree` to `head_tree` (`None` for a file read whole).
    pub patch_sha256: Option<String>,
}

/// One file of the snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blob {
    pub oid: String,
    pub size: u64,
    pub lines: u64,
}

/// A changed path, and the line ranges its hunks cover on each side (with their context).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub status: String,
    pub head_hunks: Vec<(u64, u64)>,
    pub base_hunks: Vec<(u64, u64)>,
}

/// What the snapshot holds, as the host checks an answer against it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub head: String,
    pub base: Option<String>,
    pub focus: Option<String>,
    pub head_files: BTreeMap<String, Blob>,
    pub base_files: BTreeMap<String, Blob>,
    pub changed: BTreeMap<String, Change>,
    /// Paths left out, and why (`symlink`, `submodule`, `mode <m>`).
    pub omitted: Vec<(String, String)>,
    pub patch_bytes: usize,
}

/// A refusal that says what was asked wrongly, as `(code, text)`.
pub type Refusal = (&'static str, String);

fn refuse(code: &'static str, text: impl Into<String>) -> Refusal {
    (code, text.into())
}

/// git, run in `repo` and nowhere else: every `GIT_*` variable bot-hq was
/// started with is dropped (none can name another repository, object store,
/// index or configuration), the system's and the user's configuration are
/// not read, replace objects are not honoured, nothing is fetched for a
/// missing object, and no hook, monitor or pager runs.
fn git_command(repo: &Path) -> Command {
    let mut command = crate::process::command("git");
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("GIT_") {
            command.env_remove(name);
        }
    }
    command
        .current_dir(repo)
        .args(["--no-replace-objects", "-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null", "-c", "core.quotePath=false", "--no-pager", "--no-optional-locks"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1");
    command
}

/// Run git in `repo` ([`git_command`]: no external diff, no text conversion,
/// no pager); its stdout, bounded, when it exits with 0.
fn git(repo: &Path, args: &[&str], most: usize) -> Result<Vec<u8>> {
    let mut child = git_command(repo)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("running git")?;
    let mut out = Vec::new();
    child.stdout.take().unwrap().take(most as u64 + 1).read_to_end(&mut out)?;
    let mut err = String::new();
    let _ = child.stderr.take().unwrap().take(4096).read_to_string(&mut err);
    if out.len() > most {
        let _ = child.kill();
        let _ = child.wait();
        bail!("git {} said more than {most} bytes", args.first().unwrap_or(&""));
    }
    let status = child.wait()?;
    ensure!(status.success(), "git {}: {}", args.first().unwrap_or(&""), err.lines().next().unwrap_or("failed"));
    Ok(out)
}

/// The commit `rev` names in `repo`, or a refusal.
pub fn commit_of(repo: &Path, rev: &str) -> std::result::Result<String, Refusal> {
    if rev.is_empty() || rev.len() > 256 || rev.starts_with('-') || rev.chars().any(|c| c.is_control()) {
        return Err(refuse("review_bad_rev", format!("{rev:?} is not a revision a review can name")));
    }
    let asked = format!("{rev}^{{commit}}");
    match git(repo, &["rev-parse", "--verify", "--quiet", "--end-of-options", &asked], 256) {
        Ok(out) => {
            let oid = String::from_utf8_lossy(&out).trim().to_string();
            if oid.len() >= 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()) {
                Ok(oid)
            } else {
                Err(refuse("review_bad_rev", format!("{rev:?} resolves to {oid:?}")))
            }
        }
        Err(_) => Err(refuse("review_unknown_rev", format!("the project's native clone has no commit {rev:?}"))),
    }
}

/// The tree of `commit` in `repo`.
fn tree_of(repo: &Path, commit: &str) -> std::result::Result<String, Refusal> {
    let asked = format!("{commit}^{{tree}}");
    let out = git(repo, &["rev-parse", "--verify", "--quiet", "--end-of-options", &asked], 256).map_err(|e| refuse("review_unknown_rev", format!("{commit} has no tree: {e:#}")))?;
    let tree = String::from_utf8_lossy(&out).trim().to_string();
    if tree.len() >= 40 && tree.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(tree)
    } else {
        Err(refuse("review_bad_rev", format!("{commit} names the tree {tree:?}")))
    }
}

/// Pin resolved commits: their trees and, for a change, the digest of the
/// exact patch between the trees (refused past its bound here, before
/// anything is accepted).
pub fn pinned(repo: &Path, target: Target, base: Option<String>, head: String, focus: Option<String>) -> std::result::Result<Pinned, Refusal> {
    let head_tree = tree_of(repo, &head)?;
    let base_tree = base.as_deref().map(|base| tree_of(repo, base)).transpose()?;
    let patch_sha256 = match &base_tree {
        Some(base_tree) => Some(format!("{:x}", Sha256::digest(patch(repo, base_tree, &head_tree)?))),
        None => None,
    };
    Ok(Pinned { target, base, head, focus, head_tree, base_tree, patch_sha256 })
}

/// Whether `repo` is the project's own native clone under `native_dir`, as
/// a hook is written only for one (Part A's proof): reached from
/// `native_dir` through real folders only, with a `.git` folder of its own
/// (not a file or a link) that git takes as its repository, its top and its
/// common folder, and no object store borrowed from elsewhere (alternates)
/// or history grafted in. Refused before anything of it is read for a model.
pub fn own_clone(native_dir: &Path, repo: &Path) -> std::result::Result<(), Refusal> {
    let not = |why: String| refuse("review_no_clone", format!("{} is not the project's own native clone: {why}; nothing of it is reviewed", repo.display()));
    crate::native::checkout::no_link_on_the_way(native_dir, repo).map_err(|e| not(format!("{e:#}")))?;
    let own_git = repo.join(".git");
    let real_dir = std::fs::symlink_metadata(&own_git).map(|meta| meta.is_dir()).unwrap_or(false);
    if !real_dir {
        return Err(not("`.git` is missing, a file or a link".into()));
    }
    let ask = |args: &[&str]| -> std::result::Result<PathBuf, Refusal> {
        let out = git(repo, args, 4096).map_err(|e| not(format!("{e:#}")))?;
        let said = PathBuf::from(String::from_utf8_lossy(&out).trim());
        let said = if said.is_absolute() { said } else { repo.join(said) };
        said.canonicalize().map_err(|e| not(format!("git names {}: {e}", said.display())))
    };
    let (repo_real, git_real) = (repo.canonicalize().map_err(|e| not(e.to_string()))?, own_git.canonicalize().map_err(|e| not(e.to_string()))?);
    if ask(&["rev-parse", "--show-toplevel"])? != repo_real {
        return Err(not("git takes another folder as the top of its checkout".into()));
    }
    for (asked, what) in [("--absolute-git-dir", "repository"), ("--git-common-dir", "common folder")] {
        let found = ask(&["rev-parse", asked])?;
        if found != git_real {
            return Err(not(format!("git keeps its {what} at {}, not in its own `.git`", found.display())));
        }
    }
    for borrowed in ["objects/info/alternates", "objects/info/http-alternates", "info/grafts"] {
        if std::fs::symlink_metadata(own_git.join(borrowed)).is_ok() {
            return Err(not(format!("its `.git/{borrowed}` would read history from somewhere else")));
        }
    }
    local_store(&own_git.join("objects")).map_err(not)?;
    Ok(())
}

/// Whether the object store at `objects` is the clone's own: a real folder
/// with no link anywhere in it (a linked fan-out or pack folder, or a
/// linked object or pack, would have git read another repository's store).
fn local_store(objects: &Path) -> std::result::Result<(), String> {
    let mut folders = vec![objects.to_path_buf()];
    let mut seen = 0usize;
    while let Some(folder) = folders.pop() {
        let meta = std::fs::symlink_metadata(&folder).map_err(|e| format!("reading {}: {e}", folder.display()))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(format!("its object store has {} as a link or not a folder", folder.display()));
        }
        for entry in std::fs::read_dir(&folder).map_err(|e| format!("reading {}: {e}", folder.display()))? {
            let entry = entry.map_err(|e| format!("reading {}: {e}", folder.display()))?;
            seen += 1;
            if seen > 4 * MAX_FILES {
                return Err("its object store holds more entries than a review reads through".into());
            }
            let kind = entry.file_type().map_err(|e| format!("reading {}: {e}", entry.path().display()))?;
            if kind.is_symlink() {
                return Err(format!("its object store links {} elsewhere", entry.path().display()));
            }
            if kind.is_dir() {
                folders.push(entry.path());
            }
        }
    }
    Ok(())
}

/// The branch a run's commits are on: the one recorded for it; a Codex
/// run's `bhq/<name>`; a Claude Code run's, the branch git lists for the
/// run's own worktree when one is recorded, else `worktree-<name>` (the
/// branch Claude Code makes for `-w <name>`).
fn run_branch(repo: &Path, recorded: Option<String>, runtime: &str, name: &str, own_worktree: Option<&str>) -> String {
    if let Some(branch) = recorded {
        return branch;
    }
    if runtime == "codex" {
        return format!("bhq/{name}");
    }
    own_worktree.and_then(|own| listed_branch(repo, Path::new(own))).unwrap_or_else(|| format!("worktree-{name}"))
}

/// The branch `git worktree list` names for the worktree at `own` (its
/// administrative record in the clone, never the worktree's files).
fn listed_branch(repo: &Path, own: &Path) -> Option<String> {
    let own = own.canonicalize().ok()?;
    let out = git(repo, &["worktree", "list", "--porcelain", "-z"], 4 * 1024 * 1024).ok()?;
    let mut at: Option<PathBuf> = None;
    for field in out.split(|b| *b == 0) {
        let field = String::from_utf8_lossy(field);
        if let Some(path) = field.strip_prefix("worktree ") {
            at = PathBuf::from(path).canonicalize().ok();
        } else if let Some(branch) = field.strip_prefix("branch refs/heads/") {
            if at.as_deref() == Some(own.as_path()) {
                return Some(branch.to_string());
            }
        }
    }
    None
}

/// Pin a target to commits in the project's native clone `repo`. A run is
/// read from the planner: its task must be the one named and of `project`,
/// and what it is reviewed on is its branch's commit now against the commit
/// it branched from.
pub async fn pin(db: &crate::native::db::NativeDb, repo: &Path, project: &str, target: &Target) -> std::result::Result<Pinned, Refusal> {
    let (base, head, focus) = match target {
        Target::Range { base, head } => (Some(base.clone()), head.clone(), None),
        Target::File { path, rev } => {
            if !path_ok(path) {
                return Err(refuse("review_bad_path", format!("{path:?} is not a path in the tree")));
            }
            (None, rev.clone().unwrap_or_else(|| "HEAD".into()), Some(path.clone()))
        }
        Target::Run { task, run } => {
            type Found = (Option<String>, Option<String>, String, String, Option<String>);
            let found: Option<Found> = sqlx::query_as(
                "SELECT r.base_commit, r.branch, r.name_tag, r.runtime, r.own_worktree FROM runs r JOIN tasks t ON t.id = r.task_id WHERE r.id = ? AND r.task_id = ? AND t.project = ?",
            )
            .bind(run)
            .bind(task)
            .bind(project)
            .fetch_optional(db.pool())
            .await
            .map_err(|e| refuse("review_failed", format!("{e:#}")))?;
            let Some((base, branch, name, runtime, own)) = found else {
                return Err(refuse("review_no_run", format!("run {run} is not a run of task {task} of {project}")));
            };
            let Some(base) = base else {
                return Err(refuse("review_no_base", format!("run {run} has no recorded commit it branched from")));
            };
            let repo = repo.to_path_buf();
            let branch = tokio::task::spawn_blocking(move || run_branch(&repo, branch, &runtime, &name, own.as_deref())).await.map_err(|e| refuse("review_failed", format!("{e:#}")))?;
            (Some(base), format!("refs/heads/{branch}"), None)
        }
    };
    let (repo, target) = (repo.to_path_buf(), target.clone());
    tokio::task::spawn_blocking(move || {
        let base = base.map(|base| commit_of(&repo, &base)).transpose()?;
        let head = commit_of(&repo, &head)?;
        pinned(&repo, target, base, head, focus)
    })
    .await
    .map_err(|e| refuse("review_failed", format!("{e:#}")))?
}

/// Whether `path` is one the snapshot may make: relative, plain components,
/// no `.git` anywhere, nothing that could climb out.
pub fn path_ok(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4096
        && !path.starts_with('/')
        && !path.contains('\0')
        && !path.contains('\\')
        && path.split('/').all(|part| !part.is_empty() && part != "." && part != ".." && !part.eq_ignore_ascii_case(".git"))
}

/// One entry of `git ls-tree -r -z -l`.
struct Entry {
    mode: String,
    kind: String,
    oid: String,
    size: Option<u64>,
    path: String,
}

fn ls_tree(repo: &Path, commit: &str) -> Result<Vec<Entry>> {
    let out = git(repo, &["ls-tree", "-r", "-z", "-l", "--full-tree", commit], 64 * 1024 * 1024)?;
    let mut entries = Vec::new();
    for record in out.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let record = std::str::from_utf8(record).context("a path in the tree is not UTF-8")?;
        let (meta, path) = record.split_once('\t').context("a tree entry without a path")?;
        let mut parts = meta.split_whitespace();
        let (Some(mode), Some(kind), Some(oid), Some(size)) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
            bail!("a tree entry reads {meta:?}");
        };
        entries.push(Entry { mode: mode.into(), kind: kind.into(), oid: oid.into(), size: size.parse().ok(), path: path.into() });
    }
    ensure!(entries.len() <= 4 * MAX_FILES, "the tree has more than {} entries", 4 * MAX_FILES);
    Ok(entries)
}

/// The changed paths from `base` to `head`, each with its status letter.
fn changed_paths(repo: &Path, base: &str, head: &str) -> Result<BTreeMap<String, String>> {
    let out = git(repo, &["diff", "--name-status", "-z", "--no-renames", "--no-ext-diff", "--no-textconv", base, head, "--"], 16 * 1024 * 1024)?;
    let mut fields = out.split(|b| *b == 0).filter(|f| !f.is_empty());
    let mut changed = BTreeMap::new();
    while let Some(status) = fields.next() {
        let path = fields.next().context("a status without its path")?;
        changed.insert(String::from_utf8(path.to_vec()).context("a changed path is not UTF-8")?, String::from_utf8_lossy(status).into_owned());
    }
    Ok(changed)
}

/// The patch from `base` to `head` with three lines of context, refused past [`MAX_PATCH_BYTES`].
fn patch(repo: &Path, base: &str, head: &str) -> std::result::Result<Vec<u8>, Refusal> {
    git(repo, &["diff", "--no-ext-diff", "--no-textconv", "--no-color", "--no-renames", "--text", "--src-prefix=a/", "--dst-prefix=b/", "-U3", base, head, "--"], MAX_PATCH_BYTES)
        .map_err(|e| refuse("review_too_large", format!("the patch could not be taken whole within {MAX_PATCH_BYTES} bytes: {e:#}")))
}

/// The line ranges each file's hunks cover on each side, from a unified patch.
pub fn hunks(patch: &[u8]) -> BTreeMap<String, Change> {
    let mut changes: BTreeMap<String, Change> = BTreeMap::new();
    let (mut old_path, mut new_path): (Option<String>, Option<String>) = (None, None);
    let strip = |text: &str, prefix: &str| -> Option<String> {
        let text = text.trim_end_matches('\t');
        (text != "/dev/null").then(|| text.strip_prefix(prefix).unwrap_or(text).to_string())
    };
    for line in patch.split(|b| *b == b'\n') {
        let line = String::from_utf8_lossy(line);
        if line.starts_with("diff --git ") {
            (old_path, new_path) = (None, None);
        } else if let Some(rest) = line.strip_prefix("--- ") {
            old_path = strip(rest, "a/");
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            new_path = strip(rest, "b/");
        } else if let Some(rest) = line.strip_prefix("@@ -") {
            let range = |text: &str| -> Option<(u64, u64)> {
                let (start, count) = text.split_once(',').map(|(s, c)| (s, c.parse::<u64>().ok())).unwrap_or((text, Some(1)));
                let (start, count) = (start.parse::<u64>().ok()?, count?);
                (count > 0).then(|| (start.max(1), start.max(1) + count - 1))
            };
            let mut parts = rest.split(' ');
            let (Some(old), Some(new)) = (parts.next(), parts.next().and_then(|n| n.strip_prefix('+'))) else { continue };
            if let (Some(path), Some(range)) = (old_path.as_ref(), range(old)) {
                changes.entry(path.clone()).or_default().base_hunks.push(range);
            }
            if let (Some(path), Some(range)) = (new_path.as_ref(), range(new)) {
                changes.entry(path.clone()).or_default().head_hunks.push(range);
            }
        }
    }
    changes
}

fn line_count(bytes: &[u8]) -> u64 {
    let newlines = bytes.iter().filter(|b| **b == b'\n').count() as u64;
    newlines + u64::from(bytes.last().is_some_and(|b| *b != b'\n'))
}

/// Make `dir` (under `root`, which bot-hq made) one component at a time,
/// never through a link.
fn make_dirs(root: &Path, dir: &Path) -> Result<()> {
    let rest = dir.strip_prefix(root).context("a folder outside the snapshot")?;
    let mut at = root.to_path_buf();
    for part in rest.components() {
        at.push(part);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
            Ok(_) => bail!("{} is not a folder bot-hq made", at.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir(&at).with_context(|| format!("making {}", at.display()))?,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Write each `(oid, path)` blob of `repo` under `root`, new files only; their line counts.
fn write_blobs(repo: &Path, root: &Path, blobs: &[(String, String)]) -> Result<Vec<u64>> {
    let mut child = git_command(repo)
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("running git cat-file")?;
    let mut stdin = child.stdin.take().unwrap();
    let asked: Vec<String> = blobs.iter().map(|(oid, _)| oid.clone()).collect();
    let feeder = std::thread::spawn(move || -> std::io::Result<()> {
        for oid in asked {
            writeln!(stdin, "{oid}")?;
        }
        Ok(())
    });
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut lines = Vec::with_capacity(blobs.len());
    for (oid, path) in blobs {
        let mut header = String::new();
        out.read_line(&mut header)?;
        let mut parts = header.split_whitespace();
        ensure!(parts.next() == Some(oid.as_str()) && parts.next() == Some("blob"), "git cat-file answered {header:?} for {oid}");
        let size: u64 = parts.next().and_then(|s| s.parse().ok()).context("a blob without its size")?;
        ensure!(size <= MAX_SNAPSHOT_BYTES, "{path} is larger than a snapshot may be");
        let mut bytes = vec![0; size as usize];
        out.read_exact(&mut bytes)?;
        let mut newline = [0u8; 1];
        out.read_exact(&mut newline)?;
        let file = root.join(path);
        make_dirs(root, file.parent().context("a file with no folder")?)?;
        let mut made = std::fs::OpenOptions::new().write(true).create_new(true).open(&file).with_context(|| format!("making {}", file.display()))?;
        made.write_all(&bytes)?;
        lines.push(line_count(&bytes));
    }
    drop(out);
    let _ = child.kill();
    let _ = child.wait();
    feeder.join().map_err(|_| anyhow::anyhow!("the blob list could not be written"))??;
    Ok(lines)
}

/// Copy the pinned work out of `repo` into `dir` (which must not exist yet):
/// `src/`, `base/`, `input/patch.diff`, `input/manifest.json`. Refused past
/// the bounds before anything is written.
pub fn snapshot(repo: &Path, pinned: &Pinned, dir: &Path) -> std::result::Result<Manifest, Refusal> {
    let failed = |e: anyhow::Error| refuse("review_snapshot_failed", format!("{e:#}"));
    let head_entries = ls_tree(repo, &pinned.head_tree).map_err(failed)?;
    let mut manifest = Manifest { head: pinned.head.clone(), base: pinned.base.clone(), focus: pinned.focus.clone(), ..Default::default() };
    let (mut head_blobs, mut total) = (Vec::new(), 0u64);
    for entry in head_entries {
        if !path_ok(&entry.path) {
            return Err(refuse("review_bad_path", format!("the tree holds a path a snapshot cannot make: {:?}", entry.path)));
        }
        match (entry.mode.as_str(), entry.kind.as_str()) {
            ("100644" | "100755", "blob") => {
                total += entry.size.unwrap_or(0);
                head_blobs.push((entry.oid, entry.path));
            }
            ("120000", _) => manifest.omitted.push((entry.path, "symlink".into())),
            ("160000", _) => manifest.omitted.push((entry.path, "submodule".into())),
            (mode, _) => manifest.omitted.push((entry.path, format!("mode {mode}"))),
        }
    }
    if let Some(focus) = &pinned.focus {
        if !head_blobs.iter().any(|(_, path)| path == focus) {
            return Err(refuse("review_no_file", format!("{focus} is not a regular file at {}", pinned.head)));
        }
    }
    let mut patch_bytes = Vec::new();
    let mut base_blobs = Vec::new();
    if let Some(base) = &pinned.base_tree {
        let changed = changed_paths(repo, base, &pinned.head_tree).map_err(failed)?;
        patch_bytes = patch(repo, base, &pinned.head_tree)?;
        let digest = format!("{:x}", Sha256::digest(&patch_bytes));
        if pinned.patch_sha256.as_deref() != Some(digest.as_str()) {
            return Err(refuse("review_pin_changed", format!("the patch between the pinned trees has the digest {digest}, not the pinned {}", pinned.patch_sha256.as_deref().unwrap_or("none"))));
        }
        let mut ranges = hunks(&patch_bytes);
        for entry in ls_tree(repo, base).map_err(failed)? {
            if changed.contains_key(&entry.path) && matches!(entry.mode.as_str(), "100644" | "100755") && entry.kind == "blob" {
                if !path_ok(&entry.path) {
                    return Err(refuse("review_bad_path", format!("the base holds a path a snapshot cannot make: {:?}", entry.path)));
                }
                total += entry.size.unwrap_or(0);
                base_blobs.push((entry.oid, entry.path));
            }
        }
        for (path, status) in changed {
            let mut change = ranges.remove(&path).unwrap_or_default();
            change.status = status;
            manifest.changed.insert(path, change);
        }
    }
    total += patch_bytes.len() as u64;
    if head_blobs.len() + base_blobs.len() > MAX_FILES || total > MAX_SNAPSHOT_BYTES {
        return Err(refuse(
            "review_too_large",
            format!("the snapshot would hold {} files and {total} bytes; a review holds at most {MAX_FILES} files and {MAX_SNAPSHOT_BYTES} bytes", head_blobs.len() + base_blobs.len()),
        ));
    }
    manifest.patch_bytes = patch_bytes.len();
    let mut write = || -> Result<()> {
        std::fs::create_dir(dir).with_context(|| format!("making {}", dir.display()))?;
        for part in ["src", "base", "input"] {
            std::fs::create_dir(dir.join(part))?;
        }
        let lines = write_blobs(repo, &dir.join("src"), &head_blobs)?;
        for ((oid, path), lines) in head_blobs.iter().zip(lines) {
            let size = std::fs::metadata(dir.join("src").join(path))?.len();
            manifest.head_files.insert(path.clone(), Blob { oid: oid.clone(), size, lines });
        }
        let lines = write_blobs(repo, &dir.join("base"), &base_blobs)?;
        for ((oid, path), lines) in base_blobs.iter().zip(lines) {
            let size = std::fs::metadata(dir.join("base").join(path))?.len();
            manifest.base_files.insert(path.clone(), Blob { oid: oid.clone(), size, lines });
        }
        std::fs::OpenOptions::new().write(true).create_new(true).open(dir.join("input/patch.diff"))?.write_all(&patch_bytes)?;
        let listed = serde_json::to_vec_pretty(&manifest)?;
        std::fs::OpenOptions::new().write(true).create_new(true).open(dir.join("input/manifest.json"))?.write_all(&listed)?;
        Ok(())
    };
    write().map_err(failed)?;
    Ok(manifest)
}

/// Make the snapshot read-only: files 0444, folders 0555 (the folder itself last).
#[cfg(unix)]
pub fn seal(dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut folders = Vec::new();
    for (path, is_dir) in walk(dir)? {
        if is_dir {
            folders.push(path);
        } else {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444))?;
        }
    }
    for folder in folders.into_iter().rev() {
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555))?;
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555))?;
    Ok(())
}

/// Make the snapshot writable again, so it can be removed.
#[cfg(unix)]
pub fn unseal(dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if std::fs::symlink_metadata(dir).map(|m| !m.is_dir()).unwrap_or(true) {
        return Ok(());
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))?;
    for (path, is_dir) in walk(dir)? {
        if is_dir {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}

/// Every entry below `dir`, folders before what they hold, sorted; a link is
/// an entry, never followed.
fn walk(dir: &Path) -> Result<Vec<(PathBuf, bool)>> {
    let mut found = Vec::new();
    let mut names: Vec<_> = std::fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    names.sort_by_key(|e| e.file_name());
    for entry in names {
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            found.push((path.clone(), true));
            found.extend(walk(&path)?);
        } else {
            found.push((path, false));
        }
    }
    Ok(found)
}

/// The snapshot's fingerprint: every entry below `dir` by its relative path,
/// its kind and, for a file, its content's hash. A file added, removed or
/// changed, or a link made, changes it.
pub fn fingerprint(dir: &Path) -> Result<String> {
    let mut all = Sha256::new();
    for (path, is_dir) in walk(dir)? {
        let relative = path.strip_prefix(dir).unwrap_or(&path).to_string_lossy().into_owned();
        let meta = std::fs::symlink_metadata(&path)?;
        let kind = if is_dir {
            "dir".to_string()
        } else if meta.file_type().is_symlink() {
            format!("link {}", std::fs::read_link(&path)?.display())
        } else if meta.is_file() {
            let mut hasher = Sha256::new();
            std::io::copy(&mut std::fs::File::open(&path)?, &mut hasher)?;
            format!("file {:x}", hasher.finalize())
        } else {
            "other".to_string()
        };
        all.update(relative.as_bytes());
        all.update([0]);
        all.update(kind.as_bytes());
        all.update([b'\n']);
    }
    Ok(format!("{:x}", all.finalize()))
}

/// A prior review's finding, as the next review is asked about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prior {
    pub id: String,
    pub priority: String,
    pub title: String,
    pub path: String,
    pub side: String,
    pub line_start: u64,
    pub line_end: u64,
}

/// The reviewer's brief: host-authored, nothing of the project's own instructions.
pub fn prompt(pinned: &Pinned, manifest: &Manifest, prior: &[Prior]) -> String {
    let what = match (&pinned.target, &pinned.base) {
        (Target::File { path, .. }, _) => format!("the file `{path}` as it stands at commit {}, read whole", pinned.head),
        (_, Some(base)) => format!("the change from commit {base} (excluded) to commit {}: {} changed paths", pinned.head, manifest.changed.len()),
        (_, None) => format!("the tree at commit {}", pinned.head),
    };
    let mut text = format!(
        "You are a code reviewer. Review {what}.\n\n\
         The folder you are in is a read-only snapshot made for this review. Do not change, create or delete anything in it, \
         do not build, install or run the project, and do not use the network: read only.\n\
         - `src/` is the tree at the head commit.\n\
         - `base/` holds the base versions of the changed files (absent for a file added).\n\
         - `input/patch.diff` is the change as a unified diff; `input/manifest.json` lists every file with its line count, \
         the changed paths and their hunks, and what was left out (symlinks, submodules).\n\n\
         Find real defects in this work: wrong behaviour, crashes, data loss, security holes, broken error handling, races, \
         regressions against what the code did before. Not style, not naming, not taste. Prefer a few findings you are sure of \
         to many you are not; say nothing you cannot show from the files.\n\n\
         Priorities: P0 breaks the product or loses data for everyone and must stop the release; P1 a serious defect to fix before \
         merging; P2 a real defect of narrower reach; P3 minor, but still a defect.\n\n\
         Each finding names one place: `path` relative to the repository root (as in `src/`, without the `src/` prefix), `side` \
         `head` for the head version or `base` for the base version (a line that was removed), and `line_start`..`line_end` \
         (1-based, inclusive) inside that version of that file. Point at the change where you can; a defect elsewhere that the \
         change exposes may point there instead. `evidence` quotes or describes what in the code shows the defect.\n\n\
         `summary` is two or three sentences on the work as a whole; `coverage` says what you read and what you did not.\n"
    );
    if prior.is_empty() {
        text.push_str("\n`prior_findings` is an empty list.\n");
    } else {
        text.push_str("\nAn earlier review of this work found the following. For each, answer in `prior_findings` with its id and `fixed`, `still_open` or `cannot_verify`, and a short note:\n");
        for p in prior {
            text.push_str(&format!("- {} [{}] {} — {} {} lines {}–{}\n", p.id, p.priority, p.title, p.path, p.side, p.line_start, p.line_end));
        }
    }
    text.push_str("\nAnswer only with the JSON object the output schema describes.\n");
    text
}

/// The shape the turn's answer must have (strict: every field required, nothing else).
pub fn output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["summary", "coverage", "findings", "prior_findings"],
        "properties": {
            "summary": {"type": "string"},
            "coverage": {"type": "string"},
            "findings": {"type": "array", "items": {
                "type": "object",
                "additionalProperties": false,
                "required": ["priority", "title", "impact", "evidence", "path", "side", "line_start", "line_end"],
                "properties": {
                    "priority": {"type": "string", "enum": ["P0", "P1", "P2", "P3"]},
                    "title": {"type": "string"},
                    "impact": {"type": "string"},
                    "evidence": {"type": "string"},
                    "path": {"type": "string"},
                    "side": {"type": "string", "enum": ["head", "base"]},
                    "line_start": {"type": "integer"},
                    "line_end": {"type": "integer"}
                }
            }},
            "prior_findings": {"type": "array", "items": {
                "type": "object",
                "additionalProperties": false,
                "required": ["id", "status", "note"],
                "properties": {
                    "id": {"type": "string"},
                    "status": {"type": "string", "enum": ["fixed", "still_open", "cannot_verify"]},
                    "note": {"type": "string"}
                }
            }}
        }
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    summary: String,
    coverage: String,
    findings: Vec<AnsweredFinding>,
    prior_findings: Vec<AnsweredPrior>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnsweredFinding {
    priority: String,
    title: String,
    impact: String,
    evidence: String,
    path: String,
    side: String,
    line_start: i64,
    line_end: i64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnsweredPrior {
    id: String,
    status: String,
    note: String,
}

/// A finding as bot-hq keeps it: its id is bot-hq's, its place checked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    pub id: String,
    pub priority: String,
    pub title: String,
    pub impact: String,
    pub evidence: String,
    pub path: String,
    pub side: String,
    pub line_start: u64,
    pub line_end: u64,
    /// Inside a hunk of the change (for a file read whole: in that file).
    pub anchored: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriorStatus {
    pub id: String,
    pub status: String,
    pub note: String,
}

/// A checked answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Validated {
    pub summary: String,
    pub coverage: String,
    pub findings: Vec<Finding>,
    pub prior_findings: Vec<PriorStatus>,
    /// More than [`MAX_FINDINGS`] were answered; the first ones are kept.
    pub cut: bool,
}

const TEXT_MOST: usize = 8 * 1024;

/// Check an answer against the snapshot it was about. Anything wrong in it
/// makes the whole answer invalid, said with why: nothing is cleaned quietly.
pub fn validate(review: i64, raw: &str, manifest: &Manifest, prior: &[Prior]) -> std::result::Result<Validated, String> {
    // Decoded first, then redacted by key and as text (#217 Part B), before
    // anything of it is kept or read: a syntax error names a line and column,
    // never the text, and a shape error can quote only the redacted value.
    let value: serde_json::Value =
        serde_json::from_str(raw.trim()).map_err(|e| format!("the answer is not the object asked for: {e}"))?;
    let value = crate::meeting::external::redact_json(&value).into_owned();
    let answer: Answer = serde_json::from_value(value).map_err(|e| format!("the answer is not the object asked for: {e}"))?;
    for (what, text) in [("summary", &answer.summary), ("coverage", &answer.coverage)] {
        if text.len() > TEXT_MOST {
            return Err(format!("`{what}` is longer than {TEXT_MOST} bytes"));
        }
    }
    let cut = answer.findings.len() > MAX_FINDINGS;
    let mut findings = Vec::new();
    for (n, f) in answer.findings.into_iter().take(MAX_FINDINGS).enumerate() {
        let at = format!("finding {}", n + 1);
        if !["P0", "P1", "P2", "P3"].contains(&f.priority.as_str()) {
            return Err(format!("{at}: priority {:?}", f.priority));
        }
        for (what, text) in [("title", &f.title), ("impact", &f.impact), ("evidence", &f.evidence)] {
            if text.trim().is_empty() || text.len() > TEXT_MOST {
                return Err(format!("{at}: `{what}` is empty or longer than {TEXT_MOST} bytes"));
            }
        }
        let path = f.path.strip_prefix("src/").filter(|_| !manifest.head_files.contains_key(&f.path)).unwrap_or(&f.path).to_string();
        let blob = match f.side.as_str() {
            "head" => manifest.head_files.get(&path),
            "base" => manifest.base_files.get(&path),
            other => return Err(format!("{at}: side {other:?}")),
        };
        let Some(blob) = blob else {
            return Err(format!("{at}: {path} has no {} version in the snapshot", f.side));
        };
        if f.line_start < 1 || f.line_end < f.line_start || f.line_end as u64 > blob.lines {
            return Err(format!("{at}: lines {}–{} are not inside {path} ({} side, {} lines)", f.line_start, f.line_end, f.side, blob.lines));
        }
        let (start, end) = (f.line_start as u64, f.line_end as u64);
        let anchored = match &manifest.focus {
            Some(focus) => *focus == path,
            None => manifest.changed.get(&path).is_some_and(|change| {
                let ranges = if f.side == "head" { &change.head_hunks } else { &change.base_hunks };
                ranges.iter().any(|(a, b)| start <= *b && end >= *a)
            }),
        };
        findings.push(Finding {
            id: format!("R{review}-F{}", n + 1),
            priority: f.priority,
            title: f.title,
            impact: f.impact,
            evidence: f.evidence,
            path,
            side: f.side,
            line_start: start,
            line_end: end,
            anchored,
        });
    }
    let known: BTreeSet<&str> = prior.iter().map(|p| p.id.as_str()).collect();
    let mut answered = BTreeSet::new();
    let mut prior_findings = Vec::new();
    for p in answer.prior_findings {
        if !known.contains(p.id.as_str()) {
            return Err(format!("prior finding {:?} is not one of the earlier review's", p.id));
        }
        if !answered.insert(p.id.clone()) {
            return Err(format!("prior finding {:?} is answered twice", p.id));
        }
        if !["fixed", "still_open", "cannot_verify"].contains(&p.status.as_str()) || p.note.len() > TEXT_MOST {
            return Err(format!("prior finding {:?}: status {:?}", p.id, p.status));
        }
        prior_findings.push(PriorStatus { id: p.id, status: p.status, note: p.note });
    }
    for p in prior {
        if !answered.contains(p.id.as_str()) {
            prior_findings.push(PriorStatus { id: p.id.clone(), status: "cannot_verify".into(), note: "not answered by the reviewer; bot-hq marked it".into() });
        }
    }
    Ok(Validated { summary: answer.summary, coverage: answer.coverage, findings, prior_findings, cut })
}

/// The hash a request is known by: what it asked, without how long the caller waits.
pub fn request_sha256(project: &str, target: &Target, model_id: &str, effort: Option<&str>, prior: Option<i64>, deadline_secs: u32) -> String {
    let asked = json!({"project": project, "target": target, "model_id": model_id, "effort": effort, "prior_review_id": prior, "deadline_secs": deadline_secs});
    format!("{:x}", Sha256::digest(asked.to_string().as_bytes()))
}

/// A reply made safe to keep (#217 Part B): valid JSON is decoded, redacted by
/// key at any depth and as text, and serialized again — byte for byte the
/// reply when nothing was taken out; anything else is redacted as text.
fn safe_reply(raw: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(raw.trim()) {
        Ok(value) => match crate::meeting::external::redact_json(&value) {
            std::borrow::Cow::Borrowed(_) => raw.to_string(),
            std::borrow::Cow::Owned(redacted) => redacted.to_string(),
        },
        Err(_) => crate::meeting::external::clip_chars(raw, usize::MAX),
    }
}

/// The raw answer as it is kept: made safe as a run's report is, bounded, on a character boundary.
pub fn bounded(raw: &str) -> String {
    let raw = &safe_reply(raw);
    if raw.len() <= MAX_RAW_BYTES {
        return raw.to_string();
    }
    let mut end = MAX_RAW_BYTES;
    while !raw.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[cut at {MAX_RAW_BYTES} bytes]", &raw[..end])
}

pub mod bring;
pub mod life;

#[cfg(test)]
mod tests;
