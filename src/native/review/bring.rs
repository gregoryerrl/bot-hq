//! Where a review finds the commits it is asked about: the project's native
//! clone, and beside it the project's own checkout, whose newest commits the
//! clone does not hold until something brings them in.
//!
//! **What is read of the checkout.** A revision the clone cannot answer
//! alone is resolved in the checkout; a commit only the checkout has is
//! fetched into the clone by its full id, and only when a branch, a tag or a
//! remote branch of the checkout reaches it. Nothing is written there and
//! nothing is pushed. Every git call is the review's own
//! ([`super::git_command`]), and the serving half of the fetch is started
//! with settings of its own ([`SERVE`]), so no program the checkout's
//! configuration names runs, and nothing is asked of any remote.
//!
//! A task that starts from the checkout's own `main` is brought in the same
//! way ([`Checkouts::task_base`]).
//!
//! **What the clone gets.** Objects, and nothing else: no ref, no tag, no
//! `FETCH_HEAD`. Its branches, its `HEAD` and what a task starts from stay.
//!
//! **Which commit a word names.** A full id names one commit wherever it is.
//! Anything else (a branch, a tag, a short id) is looked up in both places,
//! and refused when the two disagree: a clone that stands behind would
//! otherwise answer for a commit the caller does not mean. `HEAD` is the
//! clone's, always.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{git_command, path_ok, refuse, Refusal, Target};
use crate::meeting::external::{run_bounded, Output};
use crate::native::checkout::{same_dir, Checkouts};

/// Time limits: for a question git answers from the disk, for bringing a commit in.
const LOOK: Duration = Duration::from_secs(30);
const FETCH: Duration = Duration::from_secs(180);

/// How the fetch starts the half of git that reads the checkout. git hands
/// none of the caller's `-c` settings to it, so it is given them here; the
/// caller's environment ([`super::git_command`]) it does get.
const SERVE: &str = "--upload-pack=git --no-replace-objects -c core.fsmonitor=false -c core.hooksPath=/dev/null upload-pack";

/// Where a revision was found, or why it was not.
enum Found {
    At(String),
    /// More than one thing there goes by the word.
    Ambiguous,
    Absent,
}

/// The project's two repositories, as a review looks through them.
struct Places<'a> {
    checkouts: &'a Checkouts,
    clone: &'a Path,
    /// The project's own checkout: `None` when the planner has none on record.
    user: Option<&'a Path>,
}

fn failed(why: impl std::fmt::Display) -> Refusal {
    refuse("review_failed", format!("{why:#}"))
}

/// git in `repo`, hardened as every call of a review is, within `limit`.
pub(crate) async fn git(repo: &Path, args: &[&OsStr], limit: Duration) -> anyhow::Result<Output> {
    let mut command = git_command(repo);
    // Its words are read below: in English, whatever the app was started with.
    command.args(args).env("LC_ALL", "C").env("LANGUAGE", "");
    run_bounded(tokio::process::Command::from(command), 64 * 1024, limit).await
}

/// Fetch the commit `id` from the checkout at `top` into `clone`: objects
/// alone, no ref and no `FETCH_HEAD`, and no program either repository's
/// configuration names. What git came to; that the clone holds the commit
/// afterwards is the caller's to check.
pub(crate) async fn fetch_commit(clone: &Path, top: &Path, id: &str) -> anyhow::Result<Output> {
    let mut args: Vec<&OsStr> = [
        // One commit by its id is served from protocol 2 on; and no maintenance starts behind the fetch.
        "-c", "protocol.version=2", "-c", "gc.auto=0", "-c", "maintenance.auto=false",
        "fetch", "--quiet", "--no-tags", "--no-recurse-submodules", "--no-write-fetch-head", SERVE, "--",
    ]
    .map(OsStr::new)
    .to_vec();
    args.extend([top.as_os_str(), OsStr::new(id)]);
    git(clone, &args, FETCH).await
}

fn is_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `HEAD`, or a commit counted from it (`HEAD~2`, `@^`, `HEAD@{1}`).
fn from_head(rev: &str) -> bool {
    let rest = rev.strip_prefix("HEAD").or_else(|| rev.strip_prefix('@'));
    rest.is_some_and(|rest| rest.is_empty() || rest.starts_with(['~', '^', '@', '{']))
}

/// The commit `rev` names in `repo`, which is known to be a repository.
async fn look(repo: &Path, rev: &str) -> Result<Found, Refusal> {
    let asked = format!("{rev}^{{commit}}");
    // Not `--quiet`: that hides that a word names two things.
    let args = ["-c", "core.warnAmbiguousRefs=true", "rev-parse", "--verify", "--end-of-options", &asked].map(OsStr::new);
    let out = git(repo, &args, LOOK).await.map_err(|e| failed(format_args!("looking for {rev:?} in {}: {e:#}", repo.display())))?;
    if !is_id(rev) && out.stderr.contains("is ambiguous") {
        return Ok(Found::Ambiguous);
    }
    let said = String::from_utf8_lossy(&out.stdout).trim().to_string();
    match out.code {
        Some(0) if is_id(&said) => Ok(Found::At(said)),
        _ => Ok(Found::Absent),
    }
}

impl Places<'_> {
    /// The top of the project's own checkout as git names it, and whether its history is shallow.
    async fn checkout(&self) -> Result<Option<(PathBuf, bool)>, Refusal> {
        let Some(user) = self.user else { return Ok(None) };
        let unread = |why: String| {
            refuse(
                "review_checkout_unread",
                format!("the project's checkout at {} could not be read: {why}. A full commit id the native clone holds needs no look there", user.display()),
            )
        };
        let out = git(user, &["rev-parse", "--is-shallow-repository", "--show-toplevel"].map(OsStr::new), LOOK).await.map_err(|e| unread(format!("{e:#}")))?;
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        match (out.code, said.split_once('\n')) {
            (Some(0), Some((shallow, top))) => {
                let top = PathBuf::from(top.trim_end_matches(['\n', '\r']));
                // git answers from a repository around the folder too, which is not the project's.
                if !same_dir(&top, user) {
                    return Err(unread(format!("it is not the top of a repository; git finds one at {}", top.display())));
                }
                Ok(Some((top, shallow.trim() != "false")))
            }
            _ => Err(unread(out.reason())),
        }
    }

    fn nowhere(&self, rev: &str) -> Refusal {
        let looked = match self.user {
            Some(user) => format!("neither the project's native clone ({}) nor its checkout ({}) has a commit {rev:?}", self.clone.display(), user.display()),
            None => format!("the project's native clone ({}) has no commit {rev:?}, and no checkout of the project is on record to look in", self.clone.display()),
        };
        refuse("review_unknown_rev", looked)
    }

    /// The full id of the commit `rev` names, which the clone holds when this returns.
    async fn settle(&self, rev: &str) -> Result<String, Refusal> {
        if rev.is_empty() || rev.len() > 256 || rev.starts_with('-') || rev.chars().any(|c| c.is_control()) {
            return Err(refuse("review_bad_rev", format!("{rev:?} is not a revision a review can name")));
        }
        let twice = |place: &str| refuse("review_ambiguous_rev", format!("{rev:?} names more than one thing in {place}; name the full commit id"));
        let here = match look(self.clone, rev).await? {
            Found::At(id) => Some(id),
            Found::Ambiguous => return Err(twice("the project's native clone")),
            Found::Absent => None,
        };
        // A full id is the same commit everywhere, and `HEAD` is the clone's.
        if let (Some(id), true) = (&here, is_id(rev) || from_head(rev)) {
            return Ok(id.clone());
        }
        if from_head(rev) {
            return Err(refuse("review_unknown_rev", format!("{rev:?} is read in the project's native clone, never in its checkout, and the clone ({}) has no such commit", self.clone.display())));
        }
        let Some((top, shallow)) = self.checkout().await? else {
            return here.ok_or_else(|| self.nowhere(rev));
        };
        let there = match look(&top, rev).await? {
            Found::At(id) => Some(id),
            Found::Ambiguous => return Err(twice("the project's checkout")),
            Found::Absent => None,
        };
        match (here, there) {
            (Some(here), Some(there)) if here != there => Err(refuse(
                "review_ambiguous_rev",
                format!("{rev:?} is {here} in the project's native clone and {there} in its checkout; name the full id of the one you mean"),
            )),
            (Some(id), _) => Ok(id),
            (None, None) => Err(self.nowhere(rev)),
            (None, Some(id)) => {
                self.bring_in(&top, shallow, &id).await?;
                Ok(id)
            }
        }
    }

    /// Bring the commit `id`, resolved in the checkout at `top`, into the clone.
    async fn bring_in(&self, top: &Path, shallow: bool, id: &str) -> Result<(), Refusal> {
        // A word can name a commit the clone holds under no such word.
        if matches!(look(self.clone, id).await?, Found::At(held) if held == id) {
            return Ok(());
        }
        let not = |why: String| refuse("review_not_brought_in", format!("the commit {id} is only in the project's checkout ({}), and {why}", top.display()));
        if shallow {
            return Err(not("that checkout's history is shallow: a clone cannot take a whole history from it".into()));
        }
        let contains = format!("--contains={id}");
        let args = ["for-each-ref", "--count=1", "--format=%(refname)", contains.as_str(), "refs/heads", "refs/tags", "refs/remotes"].map(OsStr::new);
        let reached = git(top, &args, LOOK).await.map_err(|e| not(format!("whether a branch reaches it could not be told: {e:#}")))?;
        if reached.code != Some(0) {
            return Err(not(format!("whether a branch reaches it could not be told: {}", reached.reason())));
        }
        if reached.stdout.is_empty() {
            return Err(not(
                "no branch, tag or remote branch there reaches it: it was amended or dropped, or only a worktree's detached HEAD stands on it. Put a branch on it to have it reviewed".into(),
            ));
        }

        let _owner = self.checkouts.own(self.clone).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await.map_err(failed)?;
        let fetched = fetch_commit(self.clone, top, id).await.map_err(|e| not(format!("it could not be brought into the native clone: {e:#}")))?;
        let holds = matches!(look(self.clone, id).await?, Found::At(held) if held == id);
        if fetched.code != Some(0) || !holds {
            return Err(not(format!("it could not be brought into the native clone: {}", fetched.reason())));
        }
        Ok(())
    }
}

/// `target` with every revision of it as the full id of a commit the native
/// clone at `clone` holds, brought in from the project's own checkout at
/// `user` where only that has it. A run is read from the planner and stays
/// as it is. `clone` is proven the project's own before this is called
/// ([`super::own_clone`]).
pub async fn settle(checkouts: &Checkouts, clone: &Path, user: Option<&Path>, target: &Target) -> Result<Target, Refusal> {
    let places = Places { checkouts, clone, user };
    match target {
        Target::Range { base, head } => Ok(Target::Range { base: places.settle(base).await?, head: places.settle(head).await? }),
        // A path no tree can hold is refused as before, with nothing fetched for it.
        Target::File { path, rev: Some(rev) } if path_ok(path) => Ok(Target::File { path: path.clone(), rev: Some(places.settle(rev).await?) }),
        Target::File { .. } | Target::Run { .. } => Ok(target.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{git_in, repo};
    use super::*;

    /// A native clone, and the project's checkout one commit ahead of it on `next`.
    struct Pair {
        dir: tempfile::TempDir,
        /// The clone's own commits, and the one only the checkout has.
        base: String,
        head: String,
        only: String,
    }

    impl Pair {
        fn new() -> Self {
            let (dir, base, head) = repo();
            git_in(dir.path(), &["clone", "-q", "--no-local", ".", "native-clone"]);
            git_in(dir.path(), &["checkout", "-qb", "next"]);
            let only = commit(dir.path(), "only here");
            Self { dir, base, head, only }
        }

        fn user(&self) -> &Path {
            self.dir.path()
        }

        fn clone(&self) -> PathBuf {
            self.dir.path().join("native-clone")
        }

        async fn settle(&self, rev: &str) -> Result<String, Refusal> {
            self.settle_from(rev, Some(self.user())).await
        }

        async fn settle_from(&self, rev: &str, user: Option<&Path>) -> Result<String, Refusal> {
            let asked = Target::File { path: "a.txt".into(), rev: Some(rev.into()) };
            match settle(&Checkouts::new(), &self.clone(), user, &asked).await? {
                Target::File { rev: Some(rev), .. } => Ok(rev),
                other => panic!("{other:?}"),
            }
        }

        fn clone_has(&self, id: &str) -> bool {
            git_command(&self.clone()).args(["cat-file", "-e", id]).output().unwrap().status.success()
        }
    }

    fn commit(repo: &Path, message: &str) -> String {
        git_in(repo, &["commit", "-q", "--allow-empty", "-m", message]);
        git_in(repo, &["rev-parse", "HEAD"])
    }

    /// Every file under `dir` but the clone's, with its bytes: what a read must not change.
    fn listing(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let (mut folders, mut files) = (vec![dir.to_path_buf()], Vec::new());
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).unwrap().map(Result::unwrap) {
                let path = entry.path();
                if path.ends_with("native-clone") {
                    continue;
                }
                match entry.file_type().unwrap() {
                    kind if kind.is_dir() => folders.push(path),
                    kind if kind.is_file() => files.push((path.clone(), std::fs::read(&path).unwrap())),
                    _ => files.push((path, Vec::new())),
                }
            }
        }
        files.sort();
        files
    }

    #[tokio::test]
    async fn a_commit_only_the_checkout_has_is_brought_in_and_nothing_else_changes() {
        let pair = Pair::new();
        // Behind the branch's tip: what a review of an earlier commit names.
        commit(pair.user(), "a later one");
        let refs = git_in(&pair.clone(), &["for-each-ref"]);
        let before = listing(pair.user());
        assert!(!pair.clone_has(&pair.only));
        let asked = Target::Range { base: pair.head.clone(), head: pair.only.clone() };
        let settled = settle(&Checkouts::new(), &pair.clone(), Some(pair.user()), &asked).await.unwrap();
        assert_eq!(settled, asked);
        assert!(pair.clone_has(&pair.only));
        assert_eq!(git_in(&pair.clone(), &["for-each-ref"]), refs, "a ref of the clone moved");
        assert!(!pair.clone().join(".git/FETCH_HEAD").exists() && !pair.clone().join(".git/shallow").exists());
        assert_eq!(listing(pair.user()), before, "the checkout was written to");
    }

    #[tokio::test]
    async fn a_word_is_looked_up_in_both_places_and_refused_when_they_differ() {
        let pair = Pair::new();
        // Only the checkout has the branch; a short id of its commit does as well.
        assert_eq!(pair.settle("next").await.unwrap(), pair.only);
        assert_eq!(pair.settle(&pair.only[..12]).await.unwrap(), pair.only);
        // Both have `main`, at one commit: that one. Then the checkout's moves on.
        assert_eq!(pair.settle("main").await.unwrap(), pair.head);
        git_in(pair.user(), &["branch", "-f", "main", "next"]);
        let (code, why) = pair.settle("main").await.unwrap_err();
        assert!(code == "review_ambiguous_rev" && why.contains(&pair.head) && why.contains(&pair.only), "{code}: {why}");
        // Only the clone has it.
        git_in(&pair.clone(), &["branch", "bhq/run", &pair.base]);
        assert_eq!(pair.settle("bhq/run").await.unwrap(), pair.base);
        // `HEAD` is the clone's, however it is written; the checkout stands elsewhere.
        for (rev, id) in [("HEAD", &pair.head), ("@", &pair.head), ("HEAD~1", &pair.base), ("@^", &pair.base)] {
            assert_eq!(&pair.settle(rev).await.unwrap(), id, "{rev}");
        }
        assert_eq!(pair.settle("HEAD~9").await.unwrap_err().0, "review_unknown_rev");
        // One word for a branch and a tag, in either place.
        git_in(pair.user(), &["tag", "next", &pair.base]);
        assert_eq!(pair.settle("next").await.unwrap_err().0, "review_ambiguous_rev");
        git_in(&pair.clone(), &["tag", "bhq/run", &pair.head]);
        assert_eq!(pair.settle("bhq/run").await.unwrap_err().0, "review_ambiguous_rev");
    }

    #[tokio::test]
    async fn a_commit_in_neither_place_is_refused_with_both_named() {
        let pair = Pair::new();
        for rev in ["nope", &"0".repeat(40)] {
            let (code, why) = pair.settle(rev).await.unwrap_err();
            assert_eq!(code, "review_unknown_rev");
            assert!(why.contains(&*pair.clone().to_string_lossy()) && why.contains(&*pair.user().to_string_lossy()), "{why}");
        }
        // Nothing the caller writes reaches git as an option or a refspec.
        for rev in ["", "--all", "a\nb"] {
            assert_eq!(pair.settle(rev).await.unwrap_err().0, "review_bad_rev", "{rev:?}");
        }
        let refs = git_in(&pair.clone(), &["for-each-ref"]);
        for rev in ["+refs/heads/*:refs/heads/*", "next:refs/heads/taken"] {
            assert_eq!(pair.settle(rev).await.unwrap_err().0, "review_unknown_rev", "{rev:?}");
        }
        assert_eq!(git_in(&pair.clone(), &["for-each-ref"]), refs);
    }

    #[tokio::test]
    async fn only_what_a_branch_of_the_checkout_reaches_is_brought_in() {
        let pair = Pair::new();
        git_in(pair.user(), &["commit", "-q", "--amend", "--allow-empty", "-m", "amended"]);
        let refused = |out: Result<String, Refusal>| {
            let (code, why) = out.unwrap_err();
            assert!(code == "review_not_brought_in" && why.contains("no branch"), "{code}: {why}");
        };
        refused(pair.settle(&pair.only).await);
        // What was set aside is a ref, and nobody's branch.
        std::fs::write(pair.user().join("a.txt"), "not committed\n").unwrap();
        git_in(pair.user(), &["stash", "-q"]);
        refused(pair.settle("stash").await);
        // A linked worktree's detached HEAD is no branch either; a branch there is.
        let linked = pair.user().join("linked");
        git_in(pair.user(), &["worktree", "add", "-q", "--detach", linked.to_str().unwrap()]);
        let detached = commit(&linked, "detached");
        refused(pair.settle(&detached).await);
        assert!(!pair.clone_has(&pair.only) && !pair.clone_has(&detached));
        git_in(&linked, &["checkout", "-qb", "linked-work"]);
        assert_eq!(pair.settle(&detached).await.unwrap(), detached);
        assert!(pair.clone_has(&detached));
    }

    #[tokio::test]
    async fn a_shallow_checkout_gives_nothing_and_the_clones_own_commits_are_still_found() {
        let pair = Pair::new();
        let shallow = pair.dir.path().join("shallow");
        git_in(pair.user(), &["clone", "-q", "--no-local", "--depth", "1", "--branch", "next", ".", "shallow"]);
        let (code, why) = pair.settle_from(&pair.only, Some(&shallow)).await.unwrap_err();
        assert!(code == "review_not_brought_in" && why.contains("shallow"), "{code}: {why}");
        assert!(!pair.clone_has(&pair.only) && !pair.clone().join(".git/shallow").exists());
        assert_eq!(pair.settle_from("main", Some(&shallow)).await.unwrap(), pair.head);
    }

    #[tokio::test]
    async fn a_checkout_that_cannot_be_read_stops_only_what_needs_it() {
        let pair = Pair::new();
        let gone = pair.dir.path().join("gone");
        assert_eq!(pair.settle_from(&pair.head, Some(&gone)).await.unwrap(), pair.head);
        assert_eq!(pair.settle_from("HEAD", Some(&gone)).await.unwrap(), pair.head);
        assert_eq!(pair.settle_from("main", Some(&gone)).await.unwrap_err().0, "review_checkout_unread");
        // A folder inside another repository is not that repository.
        let inside = pair.dir.path().join("inside");
        std::fs::create_dir(&inside).unwrap();
        let (code, why) = pair.settle_from("next", Some(&inside)).await.unwrap_err();
        assert!(code == "review_checkout_unread" && why.contains("not the top"), "{code}: {why}");
        assert!(!pair.clone_has(&pair.only));
        // A project with no checkout on record is read as the clone alone.
        assert_eq!(pair.settle_from("main", None).await.unwrap(), pair.head);
        assert_eq!(pair.settle_from("next", None).await.unwrap_err().0, "review_unknown_rev");
    }

    /// Every setting of the checkout that names a program git could run on
    /// the way, each leaving a mark if it does.
    #[cfg(unix)]
    #[tokio::test]
    async fn no_program_the_checkouts_configuration_names_is_run() {
        use std::os::unix::fs::PermissionsExt;
        let pair = Pair::new();
        let (hooks, mark) = (pair.dir.path().join("programs"), pair.dir.path().join("programs/ran"));
        std::fs::create_dir(&hooks).unwrap();
        let program = |name: &str| {
            let at = hooks.join(name);
            std::fs::write(&at, format!("#!/bin/sh\necho {name} >> '{}'\nexit 1\n", mark.display())).unwrap();
            std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).unwrap();
            at.to_string_lossy().into_owned()
        };
        for hook in ["pre-auto-gc", "post-checkout", "reference-transaction", "post-index-change"] {
            program(hook);
        }
        let any = program("any");
        for key in [
            "core.fsmonitor", "core.pager", "core.sshCommand", "core.gitProxy", "core.askPass", "core.editor", "core.alternateRefsCommand",
            "uploadpack.packObjectsHook", "diff.external", "credential.helper", "gpg.program", "remote.origin.uploadpack", "pager.rev-parse", "pager.for-each-ref",
        ] {
            git_in(pair.user(), &["config", key, &any]);
        }
        git_in(pair.user(), &["config", "core.hooksPath", hooks.to_str().unwrap()]);
        // Setting them may have run one; what counts is what runs from here on.
        let _ = std::fs::remove_file(&mark);
        assert_eq!(pair.settle("next").await.unwrap(), pair.only);
        assert_eq!(std::fs::read_to_string(&mark).unwrap_or_default(), "");
        assert!(pair.clone_has(&pair.only));
    }
}
