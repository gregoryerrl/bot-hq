//! Pushing the Context Library to its private remote — scan first (rc3 **P6**).
//!
//! The library is a git repo with a private remote that **nothing
//! pushed to**. Agents commit as they work, so it drifts from the first session
//! onward: a snapshot, not a backup.
//!
//! **The order in this module is the point.** The scan runs before the push,
//! always, and a hit refuses the push naming the file — because the push is the
//! step that makes a mistake irreversible, and the library already carried a
//! production credential file for 153 commits. See [`crate::policy::secret_scan`]
//! for what counts as credential-shaped and why the patterns are narrow.
//!
//! Everything here is **fail-open with respect to CL writes**: a library that
//! cannot push is a library that is merely un-backed-up, and refusing to save an
//! agent's knowledge because a network call failed would be the worse trade. The
//! caller logs; it never propagates.

use crate::policy::secret_scan::{self, SecretHit};
use std::path::Path;

/// What a push attempt did. Every arm is a fact the caller can log or show;
/// none of them is an error the CL write path should propagate.
#[derive(Debug, Clone, PartialEq)]
pub enum PushOutcome {
    /// Pushed `n` commits.
    Pushed { commits: usize },
    /// Local is level with the remote — nothing to send.
    UpToDate,
    /// No `origin` remote configured; the library is local-only.
    NoRemote,
    /// **Refused by the scan.** Carries the hits so the message can name files.
    RefusedSecrets(Vec<SecretHit>),
    /// git itself failed (offline, auth, non-fast-forward). The string is
    /// git's own stderr, trimmed — a rejected push in a concurrent-session race
    /// lands here rather than being papered over with an automatic pull, which
    /// would merge a knowledge base behind the user's back.
    Failed(String),
}

impl PushOutcome {
    /// One line for the log / the UI.
    pub fn summary(&self) -> String {
        match self {
            Self::Pushed { commits } => format!("pushed {commits} commit(s) to the library remote"),
            Self::UpToDate => "library remote is already up to date".to_string(),
            Self::NoRemote => "library has no remote configured; nothing to push".to_string(),
            Self::RefusedSecrets(hits) => secret_scan::refusal_message(hits),
            Self::Failed(err) => format!("library push failed: {err}"),
        }
    }
}

/// The most characters of a push's one line that are kept for showing.
pub const LIBRARY_PUSH_SUMMARY_MAX: usize = 300;

/// Which way a push of the library went, for whoever shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryPushKind {
    Pushed,
    /// The remote had everything already.
    UpToDate,
    /// The library has no remote: it is kept on this machine only.
    NoRemote,
    /// The scan found a credential-shaped file, and nothing was pushed.
    RefusedSecrets,
    /// git failed: offline, not allowed, or the remote has moved on.
    Failed,
    /// The push's own task broke off: what became of it is not known.
    Broke,
}

/// What the last attempt to push the WHOLE library came to, and when it
/// ended: for whoever shows whether the library reaches its remote.
///
/// It is of whichever write pushed last, by any session and in any
/// project, so it says nothing about one write in particular. None of it
/// is an error for a write: a library that cannot push is saved all the
/// same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryPushSeen {
    /// When the attempt ended: UTC, RFC 3339.
    pub at: String,
    pub kind: LibraryPushKind,
    /// One line about it, at most [`LIBRARY_PUSH_SUMMARY_MAX`] characters,
    /// with nothing of a credential's shape: of git's own words the first
    /// line, an address without the name and password in front of it.
    pub summary: String,
}

impl LibraryPushSeen {
    /// What `outcome` is shown as, at this moment.
    pub fn of(outcome: &PushOutcome) -> Self {
        let kind = match outcome {
            PushOutcome::Pushed { .. } => LibraryPushKind::Pushed,
            PushOutcome::UpToDate => LibraryPushKind::UpToDate,
            PushOutcome::NoRemote => LibraryPushKind::NoRemote,
            PushOutcome::RefusedSecrets(_) => LibraryPushKind::RefusedSecrets,
            PushOutcome::Failed(_) => LibraryPushKind::Failed,
        };
        Self::now(kind, &outcome.summary())
    }

    /// The push's own task broke off, with `why`.
    pub fn broke(why: &str) -> Self {
        Self::now(LibraryPushKind::Broke, &format!("the push's own task broke off, and what became of the push is not known: {why}"))
    }

    fn now(kind: LibraryPushKind, said: &str) -> Self {
        Self { at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true), kind, summary: one_line(said) }
    }
}

/// `said` as it may be shown: its first line, every address without what
/// stands before its `@`, nothing of a secret's shape, and no longer than
/// [`LIBRARY_PUSH_SUMMARY_MAX`] characters.
fn one_line(said: &str) -> String {
    let first = said.lines().next().unwrap_or_default();
    let shown = secret_scan::redact(&without_userinfo(first)).into_owned();
    if shown.chars().count() <= LIBRARY_PUSH_SUMMARY_MAX {
        return shown;
    }
    let mut cut: String = shown.chars().take(LIBRARY_PUSH_SUMMARY_MAX - 1).collect();
    cut.push('…');
    cut
}

/// `line` with the name and password taken out of every address in it:
/// `scheme://name:password@host/…` becomes `scheme://…@host/…`.
fn without_userinfo(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find("://") {
        let (before, after) = rest.split_at(at + 3);
        out.push_str(before);
        // Where the address's host part ends: at the first `/`, blank or quote.
        let end = after.find(|c: char| c == '/' || c.is_whitespace() || c == '\'' || c == '"').unwrap_or(after.len());
        rest = match after[..end].rfind('@') {
            Some(name_ends) => {
                out.push('…');
                &after[name_ends..]
            }
            None => after,
        };
    }
    out.push_str(rest);
    out
}

/// Run `git` in the library, returning trimmed stdout on success.
fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = crate::process::command("git");
    // This git reaches the NETWORK: under an AppImage launch the payload's
    // libcurl chain makes `git-remote-https` abort with a symbol lookup error
    // before the transport opens, so the library push fails for a reason that
    // has nothing to do with git. A no-op off a payload. See `appimage_env`.
    crate::appimage_env::scrub_std(&mut cmd);
    let out = cmd
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Every TRACKED file that is credential-shaped, by name or by content.
///
/// **Tracked, not staged, and not just the outgoing diff.** A secret committed
/// three commits ago is still a secret this push would carry, and scanning only
/// what changed would wave it through on the second attempt. The library is
/// markdown and a few KB of config, so reading it all is cheap; a file that
/// does not decode as UTF-8 is skipped by the name check alone (its bytes
/// cannot match a text pattern anyway).
pub fn scan_tracked(root: &Path) -> Result<Vec<SecretHit>, String> {
    let listing = git(root, &["ls-files", "-z"])?;
    let mut hits = Vec::new();
    for rel in listing.split('\0').filter(|p| !p.is_empty()) {
        let body = std::fs::read_to_string(root.join(rel)).unwrap_or_default();
        if let Some(hit) = secret_scan::scan_file(rel, &body) {
            hits.push(hit);
        }
    }
    Ok(hits)
}

/// Scan, then push the library's current branch to `origin`.
///
/// Blocking (it shells out to git and talks to the network) — call it from a
/// blocking task, never on an async executor thread.
pub fn scan_then_push(root: &Path) -> PushOutcome {
    if !root.join(".git").exists() {
        return PushOutcome::NoRemote;
    }
    match git(root, &["remote", "get-url", "origin"]) {
        Ok(url) if !url.is_empty() => url,
        _ => return PushOutcome::NoRemote,
    };

    // THE GATE. Before any bytes leave: a hit refuses, and the refusal names
    // the files rather than saying "a secret was found" and leaving the user to
    // grep for it.
    match scan_tracked(root) {
        Ok(hits) if !hits.is_empty() => return PushOutcome::RefusedSecrets(hits),
        Ok(_) => {}
        // A scan that cannot run is not a scan that passed.
        Err(e) => return PushOutcome::Failed(format!("secret scan failed, not pushing: {e}")),
    }

    let branch = match git(root, &["rev-parse", "--abbrev-ref", "HEAD"]) {
        Ok(b) if !b.is_empty() && b != "HEAD" => b,
        Ok(_) => return PushOutcome::Failed("library is in a detached HEAD".into()),
        Err(e) => return PushOutcome::Failed(e),
    };
    // How many commits this push would carry. Best-effort: a branch with no
    // upstream yet has no `@{u}`, and that is a first push, not a failure.
    let ahead = git(root, &["rev-list", "--count", "@{u}..HEAD"])
        .ok()
        .and_then(|n| n.parse::<usize>().ok());
    if ahead == Some(0) {
        return PushOutcome::UpToDate;
    }

    match git(root, &["push", "origin", &branch]) {
        Ok(_) => PushOutcome::Pushed {
            commits: ahead.unwrap_or(0),
        },
        Err(e) => PushOutcome::Failed(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// A library repo with one commit and a bare `origin` it is level with.
    fn library_with_remote() -> (TempDir, std::path::PathBuf) {
        let dir = TempDir::new().unwrap();
        let remote = dir.path().join("remote.git");
        let root = dir.path().join("library");
        std::fs::create_dir_all(&root).unwrap();
        crate::process::command("git")
            .args(["init", "--bare", "-q"])
            .arg(&remote)
            .output()
            .unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.name", "bot-hq"],
            vec!["config", "user.email", "bot-hq@local"],
        ] {
            git(&root, &args).unwrap();
        }
        std::fs::write(root.join("notes.md"), "# notes\n").unwrap();
        git(&root, &["add", "-A"]).unwrap();
        git(&root, &["commit", "-q", "-m", "seed"]).unwrap();
        git(&root, &["remote", "add", "origin", remote.to_str().unwrap()]).unwrap();
        git(&root, &["push", "-q", "-u", "origin", "main"]).unwrap();
        (dir, root)
    }

    /// What whoever shows the library's backup is given of a push: which
    /// way it went, when, and one line that is bounded and carries nothing
    /// of a credential's shape.
    #[test]
    fn what_is_shown_of_a_push_is_its_kind_and_one_bounded_line_without_credentials() {
        let seen = LibraryPushSeen::of(&PushOutcome::Pushed { commits: 2 });
        assert_eq!((seen.kind, seen.summary.as_str()), (LibraryPushKind::Pushed, "pushed 2 commit(s) to the library remote"));
        assert!(chrono::DateTime::parse_from_rfc3339(&seen.at).is_ok_and(|at| at.timezone().local_minus_utc() == 0), "{}", seen.at);
        // Three ways of "nothing was sent" that are not the same thing.
        assert_eq!(LibraryPushSeen::of(&PushOutcome::UpToDate).kind, LibraryPushKind::UpToDate);
        assert_eq!(LibraryPushSeen::of(&PushOutcome::NoRemote).kind, LibraryPushKind::NoRemote);
        let refused = LibraryPushSeen::of(&PushOutcome::RefusedSecrets(vec![SecretHit { path: "env/prod.env".into(), reason: "an environment file" }]));
        assert_eq!(refused.kind, LibraryPushKind::RefusedSecrets);
        assert!(refused.summary.contains("env/prod.env") && refused.summary.contains("refusing to push"), "{}", refused.summary);

        // git's own words: the first line, without what stands before the `@` of an address,
        // without a token wherever it stands, and no longer than the bound.
        let token = format!("{}{}", "ghp_", "0123456789abcdefghijklmnopqrstuvwxyzAB");
        let stderr = format!("fatal: unable to access 'https://someone:{token}@example.invalid/library.git/': The requested URL returned error: 403 for {token} {}\nhint: {}", crate::policy::secret_scan::CANARY_ASSIGNMENT, "x".repeat(900));
        let failed = LibraryPushSeen::of(&PushOutcome::Failed(stderr));
        assert_eq!(failed.kind, LibraryPushKind::Failed);
        assert!(failed.summary.starts_with("library push failed: fatal: unable to access 'https://…@example.invalid/library.git/'"), "{}", failed.summary);
        assert!(!failed.summary.contains(&token) && !failed.summary.contains("someone") && !failed.summary.contains("hint"), "{}", failed.summary);
        // B4: an assignment in git's words is redacted by its key alone.
        assert!(!failed.summary.contains(crate::policy::secret_scan::CANARY_VALUE), "{}", failed.summary);
        let long = LibraryPushSeen::of(&PushOutcome::Failed("y".repeat(2000)));
        assert_eq!((long.summary.chars().count(), long.summary.ends_with('…')), (LIBRARY_PUSH_SUMMARY_MAX, true));

        let broke = LibraryPushSeen::broke("task 7 panicked");
        assert_eq!(broke.kind, LibraryPushKind::Broke);
        assert!(broke.summary.contains("task 7 panicked") && broke.summary.contains("not known"), "{}", broke.summary);
    }

    /// rc3 **P6**: the refusal is the half worth testing.
    ///
    /// A push path that works is easy; the reason this one is gated is that a
    /// production credential file lived in this repo for 153 commits and was
    /// caught by a human looking. The test therefore asserts that a
    /// credential-shaped file BLOCKS the push and that the remote did not move
    /// — a refusal that still pushed would be worse than no scan at all,
    /// because it would read as protection.
    #[test]
    fn a_push_carrying_a_credential_is_refused_and_names_the_file() {
        let (_dir, root) = library_with_remote();
        let before = git(&root, &["rev-parse", "origin/main"]).unwrap();

        // `git add -f`: exactly the case .gitignore cannot stop.
        std::fs::write(root.join("prod.env"), "DB_PASSWORD=hunter2\n").unwrap();
        git(&root, &["add", "-f", "prod.env"]).unwrap();
        git(&root, &["commit", "-q", "-m", "oops"]).unwrap();

        match scan_then_push(&root) {
            PushOutcome::RefusedSecrets(hits) => {
                assert_eq!(hits.len(), 1);
                assert_eq!(hits[0].path, "prod.env");
                let msg = PushOutcome::RefusedSecrets(hits).summary();
                assert!(msg.contains("prod.env"), "the refusal must name the file: {msg}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(
            git(&root, &["rev-parse", "origin/main"]).unwrap(),
            before,
            "a refused push must not have moved the remote"
        );
    }

    /// A secret committed EARLIER still blocks: the scan reads tracked files,
    /// not the outgoing diff, so a second attempt cannot walk it through.
    #[test]
    fn an_older_committed_secret_still_blocks_a_later_push() {
        let (_dir, root) = library_with_remote();
        std::fs::write(root.join("id_rsa"), "ssh-key-bytes\n").unwrap();
        git(&root, &["add", "-f", "id_rsa"]).unwrap();
        git(&root, &["commit", "-q", "-m", "key"]).unwrap();
        assert!(matches!(
            scan_then_push(&root),
            PushOutcome::RefusedSecrets(_)
        ));

        // An unrelated commit on top does not clear it.
        std::fs::write(root.join("notes.md"), "# notes\nmore\n").unwrap();
        git(&root, &["add", "-A"]).unwrap();
        git(&root, &["commit", "-q", "-m", "notes"]).unwrap();
        assert!(
            matches!(scan_then_push(&root), PushOutcome::RefusedSecrets(_)),
            "the scan must not be scoped to what changed since the last attempt"
        );
    }

    #[test]
    fn a_clean_library_pushes_and_then_reports_up_to_date() {
        let (_dir, root) = library_with_remote();
        assert_eq!(scan_then_push(&root), PushOutcome::UpToDate);

        std::fs::write(root.join("notes.md"), "# notes\nlearned a thing\n").unwrap();
        git(&root, &["add", "-A"]).unwrap();
        git(&root, &["commit", "-q", "-m", "cl: a learning"]).unwrap();
        assert_eq!(scan_then_push(&root), PushOutcome::Pushed { commits: 1 });
        assert_eq!(
            git(&root, &["rev-parse", "origin/main"]).unwrap(),
            git(&root, &["rev-parse", "HEAD"]).unwrap()
        );
        assert_eq!(scan_then_push(&root), PushOutcome::UpToDate);
    }

    #[test]
    fn a_library_without_a_remote_is_not_a_failure() {
        let dir = TempDir::new().unwrap();
        let root = dir.path().to_path_buf();
        git(&root, &["init", "-q"]).unwrap();
        assert_eq!(scan_then_push(&root), PushOutcome::NoRemote);
    }
}
