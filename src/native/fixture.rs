//! (tests) The git world the planner's tests start from: a bare remote with
//! one commit on `main`, the seed it came from, and the user's own clone of
//! it. git makes it once per test process, and each test gets a copy.
//!
//! What the tests are about stays git's own work in each of them: the clone
//! bot-hq makes, its worktrees, fetches and commits.

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::process::command;

/// The `PATH` the tests give git: the process's own, with the folder of the
/// git it finds in front. On a Mac `/usr/bin/git` is Apple's shim, which looks
/// for the real git and starts it, at every call; this is that same git. The
/// process's own `PATH` is not changed.
pub(crate) fn path() -> OsString {
    static PATH: OnceLock<OsString> = OnceLock::new();
    PATH.get_or_init(|| {
        let own = std::env::var_os("PATH").expect("a PATH");
        let said = command("git").arg("--exec-path").output().expect("git runs");
        let folder = PathBuf::from(String::from_utf8(said.stdout).unwrap().trim());
        if !folder.join("git").is_file() {
            return own;
        }
        std::env::join_paths(std::iter::once(folder).chain(std::env::split_paths(&own))).unwrap()
    })
    .clone()
}

/// git for a test's own setup, apart from the user's configuration.
pub(crate) fn git(cwd: &Path, args: &[&str]) -> String {
    let out = command("git")
        .current_dir(cwd)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .env("PATH", path())
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?} in {}: {}", cwd.display(), String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// One folder or file of the world, by its place under the root.
struct Entry {
    at: PathBuf,
    mode: u32,
    /// What a file holds; none for a folder.
    body: Option<Vec<u8>>,
}

struct Made {
    /// Where git made it. git writes this into the clone's and the seed's
    /// configuration and into the clone's log.
    root: String,
    /// Each folder before what is in it.
    entries: Vec<Entry>,
}

/// `remote.git`, `seed` and `user` under `root`, as git makes them.
fn make(root: &Path) {
    let (seed, remote) = (root.join("seed"), root.join("remote.git"));
    fs::create_dir_all(&seed).unwrap();
    git(root, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
    git(&seed, &["init", "-q", "-b", "main"]);
    fs::write(seed.join("README.md"), "one\n").unwrap();
    git(&seed, &["add", "."]);
    git(&seed, &["commit", "-q", "-m", "one"]);
    git(&seed, &["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&seed, &["push", "-q", "origin", "main"]);
    git(root, &["clone", "-q", remote.to_str().unwrap(), "user"]);
}

/// Everything under `root`, each folder before what is in it.
fn read(root: &Path) -> Vec<Entry> {
    fn walk(root: &Path, folder: &Path, into: &mut Vec<Entry>) {
        let mut names: Vec<PathBuf> = fs::read_dir(folder).unwrap().map(|e| e.unwrap().path()).collect();
        names.sort();
        for path in names {
            let kind = path.symlink_metadata().unwrap();
            assert!(kind.is_dir() || kind.is_file(), "{} is neither a folder nor a file", path.display());
            let (at, mode) = (path.strip_prefix(root).unwrap().to_path_buf(), kind.permissions().mode() & 0o777);
            into.push(Entry { at, mode, body: kind.is_file().then(|| fs::read(&path).unwrap()) });
            if kind.is_dir() {
                walk(root, &path, into);
            }
        }
    }
    let mut entries = Vec::new();
    walk(root, root, &mut entries);
    entries
}

fn made() -> &'static Made {
    static MADE: OnceLock<Made> = OnceLock::new();
    MADE.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        make(dir.path());
        Made { root: dir.path().to_str().unwrap().to_string(), entries: read(dir.path()) }
    })
}

/// `body` with every `from` in it made `to`.
fn moved(body: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    let mut rest = body;
    while let Some(at) = rest.windows(from.len()).position(|w| w == from) {
        out.extend_from_slice(&rest[..at]);
        out.extend_from_slice(to);
        rest = &rest[at + from.len()..];
    }
    out.extend_from_slice(rest);
    out
}

/// A world of the test's own under `root`, which exists: a bare remote with
/// one commit on `main` (`remote.git`), a clone that pushes to it (`seed`),
/// and the user's own checkout (`user`). The files are new, so git's index in
/// `seed` and `user` knows other times than theirs: `git status` looks again by
/// itself, while `diff-files` names unchanged files until something has.
pub(crate) fn lay_out(root: &Path) {
    let made = made();
    let to = root.to_str().unwrap().as_bytes();
    for Entry { at, mode, body } in &made.entries {
        let path = root.join(at);
        match body {
            None => fs::DirBuilder::new().mode(*mode).create(&path).unwrap(),
            Some(body) => {
                let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(*mode).open(&path).unwrap();
                file.write_all(&moved(body, made.root.as_bytes(), to)).unwrap();
            }
        }
    }
}

mod tests {
    use super::*;

    /// What a world is, whoever made it and when: every folder and file with
    /// its mode and what is in it, and what git says of the three. A commit's
    /// id and the times are each making's own.
    fn told(root: &Path) -> Vec<String> {
        let commit = git(&root.join("seed"), &["rev-parse", "HEAD"]);
        let plain = |text: String| text.replace(&commit, "<commit>").replace(root.to_str().unwrap(), "<root>");
        let mut told = Vec::new();
        for Entry { at, mode, body } in read(root) {
            let at = at.display().to_string();
            // git's own store: its names follow the times, and git answers for it below.
            if at.contains("/objects/") && !at.contains("/objects/info") && !at.contains("/objects/pack") {
                continue;
            }
            let holds = match body {
                None => "a folder".to_string(),
                // The index knows each file's own times; `status` answers for it below.
                Some(_) if at.ends_with("/index") => "an index".to_string(),
                // `<old> <new> <who> <seconds> <zone>\t<what>`
                Some(body) if at.contains("/logs/") => String::from_utf8(body)
                    .unwrap()
                    .lines()
                    .map(|line| {
                        let (who, what) = line.split_once('\t').unwrap();
                        format!("{}> {what};", who.split('>').next().unwrap())
                    })
                    .collect(),
                Some(body) => String::from_utf8(body).unwrap(),
            };
            told.push(plain(format!("{at} {mode:o} {holds}")));
        }
        for repo in ["remote.git", "seed", "user"] {
            let at = root.join(repo);
            for args in [
                &["fsck", "--full", "--strict"][..],
                &["for-each-ref"],
                &["config", "--local", "--list"],
                &["worktree", "list", "--porcelain"],
                &["log", "--all", "--format=%s %an %ae"],
            ] {
                told.push(plain(format!("{repo} {args:?}: {}", git(&at, args))));
            }
            let stored = git(&at, &["count-objects", "-v"]);
            told.push(format!("{repo} stores {:?}", stored.lines().filter(|l| !l.starts_with("size")).collect::<Vec<_>>()));
        }
        for repo in ["seed", "user"] {
            told.push(plain(format!("{repo} status: {}", git(&root.join(repo), &["status", "--porcelain=v2", "--branch"]))));
        }
        told
    }

    /// The copy a test gets is the world git makes: file for file, mode for
    /// mode, and in all git says of it, its remotes, its worktrees and what
    /// its store holds included. Nothing in it names the place it was copied
    /// from, and two copies share nothing.
    #[test]
    fn a_copied_world_is_the_one_git_makes() {
        let [built, copied, other] = [(); 3].map(|()| tempfile::tempdir().unwrap());
        make(built.path());
        lay_out(copied.path());
        lay_out(other.path());
        let (by_git, by_copy) = (told(built.path()), told(copied.path()));
        for (made, copy) in by_git.iter().zip(&by_copy) {
            assert_eq!(copy, made);
        }
        assert_eq!(by_copy.len(), by_git.len());
        let from = made().root.as_bytes();
        for Entry { at, body, .. } in read(copied.path()) {
            assert!(!body.unwrap_or_default().windows(from.len()).any(|w| w == from), "{} names where it was copied from", at.display());
        }
        // A push to one copy's remote reaches no other.
        let seed = copied.path().join("seed");
        git(&seed, &["commit", "-q", "--allow-empty", "-m", "two"]);
        git(&seed, &["push", "-q", "origin", "main"]);
        git(&copied.path().join("user"), &["fetch", "-q"]);
        let main = |root: &Path| git(&root.join("remote.git"), &["log", "--format=%s", "main"]);
        assert_eq!((main(copied.path()), main(other.path())), ("two\none".to_string(), "one".to_string()));
    }

    /// The git the tests run is the one the process's own `PATH` finds.
    #[test]
    fn the_tests_git_is_the_one_on_the_path() {
        let says = |path: OsString| command("git").env("PATH", path).args(["version", "--build-options"]).output().unwrap().stdout;
        let own = says(std::env::var_os("PATH").unwrap());
        assert!(!own.is_empty());
        assert_eq!(says(path()), own);
    }
}
