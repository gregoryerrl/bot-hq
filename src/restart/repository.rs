//! Read-only checks shared by restart preflight and local integration.
use crate::core::build_info::BuildManifest;
use crate::meeting::external::run_bounded;
use crate::policy::{hooks::lines_new_to_every_side, secret_scan, Policy};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

/// A controller accepts a particular commit, with its local branch as a cross-check.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Revision {
    pub commit: String,
    pub branch: String,
    pub review: String,
}

impl Revision {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.commit.len() == 40 && self.commit.bytes().all(|c| c.is_ascii_hexdigit()),
            "commit must be a full 40-hex object id"
        );
        ensure!(
            !self.branch.is_empty() && !self.branch.starts_with('-'),
            "name a local branch"
        );
        ensure!(
            !self.review.trim().is_empty()
                && self.review.chars().count() <= 500
                && self
                    .review
                    .chars()
                    .all(|c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}')),
            "review must be one printable line of at most 500 characters"
        );
        ensure!(
            secret_scan::find_secrets(&self.review).is_empty(),
            "review contains a credential-shaped value"
        );
        Ok(())
    }
}

/// Everything needed for a subsequent compare with the main checkout.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct CheckedRange {
    pub(crate) main_head: String,
    pub(crate) commit: String,
    pub(crate) commits: usize,
    /// For a restart: what the candidate changes in the database schemas.
    pub(crate) schema_change: Option<SchemaChange>,
}

/// What a candidate of the second restart protocol changes in the database
/// schemas: classic migrations it adds after the installed one, and the
/// planner schema it raises. Read from the candidate's source; its own
/// `build-info` must report the same before it is installed.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SchemaChange {
    pub classic_from: i64,
    pub classic_to: i64,
    /// The added files under `migrations/`, in version order.
    pub added: Vec<AddedMigration>,
    pub planner_from: i64,
    pub planner_to: i64,
}

/// One added migration file, pinned by its blob: the restart reads its text
/// from the object database, where the id is the content's hash.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AddedMigration {
    /// The file name under `migrations/`.
    pub name: String,
    /// The blob id at the candidate commit.
    pub blob: String,
}

impl SchemaChange {
    /// The schemas a candidate leaves the databases at.
    pub fn after(&self) -> (i64, i64) {
        (self.classic_to, self.planner_to)
    }
}

impl std::fmt::Display for SchemaChange {
    /// One line for the Driver's review: `classic 119 → 120 (adds
    /// 0120_x.sql); planner 9 → 10`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.added.is_empty() {
            write!(f, "classic {} (unchanged)", self.classic_from)?;
        } else {
            write!(
                f,
                "classic {} → {} (adds {})",
                self.classic_from,
                self.classic_to,
                self.added
                    .iter()
                    .map(|m| m.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )?;
        }
        if self.planner_to == self.planner_from {
            write!(f, "; planner {} (unchanged)", self.planner_from)
        } else {
            write!(f, "; planner {} → {}", self.planner_from, self.planner_to)
        }
    }
}

/// The one line `dry_run`, `scheduled` and `restart_status` carry.
pub fn schema_change_line(change: Option<&SchemaChange>) -> String {
    change.map_or_else(|| "no schema change".to_owned(), ToString::to_string)
}

/// The version of a migration file name sqlx would run: `<digits>_<name>.sql`,
/// a plain forward migration. A reversible pair (`.up.sql`, `.down.sql`) or
/// any other shape is not a version.
pub(super) fn migration_version(name: &str) -> Option<i64> {
    let stem = name.strip_suffix(".sql")?;
    if stem.ends_with(".up") || stem.ends_with(".down") {
        return None;
    }
    let (digits, rest) = stem.split_once('_')?;
    (!digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && !rest.is_empty()
        && !name.contains(['/', '\\']))
    .then(|| digits.parse().ok())
    .flatten()
}

/// The text of each added migration, read by its pinned blob id from the
/// main checkout's object database (the id is the content's hash, and
/// replacement objects are ignored), in the request's order.
#[cfg(unix)]
pub(super) async fn added_texts(repo: &Path, change: &SchemaChange) -> Result<Vec<String>> {
    let mut texts = Vec::with_capacity(change.added.len());
    for added in &change.added {
        ensure!(
            added.blob.len() >= 40 && added.blob.bytes().all(|b| b.is_ascii_hexdigit()),
            "added migration {} has no blob id",
            added.name
        );
        let bytes = read_git(repo, &["cat-file", "blob", &added.blob])
            .await
            .with_context(|| format!("reading added migration {}", added.name))?;
        texts.push(
            String::from_utf8(bytes)
                .with_context(|| format!("added migration {} is not UTF-8", added.name))?,
        );
    }
    Ok(texts)
}

/// A truncated or failed git read cannot establish that a range passes policy.
async fn read_git(repo: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut cmd = crate::meeting::history::git(repo);
    cmd.arg("--no-replace-objects")
        .env("GIT_NO_LAZY_FETCH", "1")
        .args(args);
    let out = run_bounded(cmd, 16 * 1024 * 1024, Duration::from_secs(30)).await?;
    ensure!(
        !out.truncated,
        "git {} output exceeded the inspection budget",
        args[0]
    );
    ensure!(
        out.code == Some(0),
        "git {} refused the read (status {:?})",
        args[0],
        out.code
    );
    Ok(out.stdout)
}

async fn line(repo: &Path, args: &[&str]) -> Result<String> {
    let bytes = read_git(repo, args).await?;
    let text = std::str::from_utf8(&bytes)?;
    let text = text.strip_suffix('\n').unwrap_or(text);
    ensure!(
        !text.is_empty() && !text.contains(['\r', '\n', '\0']),
        "git {} returned no single value",
        args[0]
    );
    Ok(text.to_owned())
}

/// Verify each commit the fast-forward would bring in, including intermediate
/// changes that a later commit undoes. The hook's content policy for a merge
/// screens lines introduced relative to every parent.
async fn check_commit(repo: &Path, commit: &str, email: &str, policy: &Policy) -> Result<()> {
    let fields = read_git(
        repo,
        &[
            "show",
            "-s",
            "--no-notes",
            "--format=%ae%x00%ce%x00%P%x00%B",
            commit,
            "--",
        ],
    )
    .await?;
    let mut fields = fields.splitn(4, |b| *b == 0);
    let author = fields.next();
    let committer = fields.next();
    ensure!(
        author == Some(email.as_bytes()) && committer == author,
        "commit {commit} has an author or committer outside the repository's configured identity"
    );
    let parents = std::str::from_utf8(fields.next().context("missing commit parents")?)?;
    let message = String::from_utf8_lossy(fields.next().context("missing commit message")?);
    ensure!(
        policy.first_forbidden_word(&message).is_none(),
        "commit {commit} contains a forbidden word in its message"
    );
    if policy.content_forbidden_words().is_empty() {
        return Ok(());
    }

    let mut diffs = Vec::new();
    for parent in parents.split_whitespace() {
        let bytes = read_git(
            repo,
            &[
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--find-renames",
                "--unified=0",
                parent,
                commit,
                "--",
            ],
        )
        .await?;
        diffs.push(String::from_utf8_lossy(&bytes).into_owned());
    }
    if diffs.is_empty() {
        let bytes = read_git(
            repo,
            &[
                "diff-tree",
                "--root",
                "--no-commit-id",
                "-p",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--unified=0",
                commit,
                "--",
            ],
        )
        .await?;
        diffs.push(String::from_utf8_lossy(&bytes).into_owned());
    }
    ensure!(
        policy
            .first_forbidden_word_in_content(&lines_new_to_every_side(&diffs))
            .is_none(),
        "commit {commit} adds a forbidden word to a file"
    );
    Ok(())
}

pub enum Operation<'a> {
    Integrate,
    Restart(&'a BuildManifest),
}

pub(crate) async fn clean_main_head(repo: &Path) -> Result<String> {
    ensure!(
        line(repo, &["symbolic-ref", "HEAD"]).await? == "refs/heads/main",
        "the installed checkout must be on main"
    );
    ensure!(
        read_git(
            repo,
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=all",
                "--ignore-submodules=none"
            ]
        )
        .await?
        .is_empty(),
        "the main checkout has changes"
    );
    line(repo, &["rev-parse", "--verify", "HEAD^{commit}"]).await
}

pub(crate) async fn checkout_status(repo: &Path) -> Result<serde_json::Value> {
    let head = line(repo, &["rev-parse", "--verify", "HEAD^{commit}"]).await?;
    let branch = line(repo, &["symbolic-ref", "--short", "HEAD"]).await.ok();
    let clean = read_git(
        repo,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )
    .await?
    .is_empty();
    Ok(serde_json::json!({"observed":true,"head":head,"branch":branch,"clean":clean}))
}

/// Recheck the named base immediately before the local fast-forward. Keep
/// the checkout’s normal Git hooks on mutating commands.
pub(crate) async fn fast_forward<F, Fut>(
    repo: &Path,
    from: &str,
    revision: &Revision,
    data: &Path,
    actor: &crate::storage::ControlActor,
    claim: F,
) -> Result<()>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    revision.validate()?;
    let to = revision.commit.as_str();
    ensure!(
        clean_main_head(repo).await? == from,
        "local main changed before fast-forward"
    );
    let branch = format!("refs/heads/{}", revision.branch);
    ensure!(
        line(repo, &["show-ref", "--verify", "--hash", &branch]).await? == to,
        "the named branch changed before fast-forward"
    );
    if from == to {
        return Ok(());
    }
    read_git(repo, &["merge-base", "--is-ancestor", from, to]).await?;
    let mut git = crate::process::tokio_command("git");
    git.env_clear();
    for key in [
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "TMPDIR",
        "LANG",
        "SSH_AUTH_SOCK",
    ] {
        if let Some(value) = std::env::var_os(key) {
            git.env(key, value);
        }
    }
    git.current_dir(repo)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("BOT_HQ_DATA_DIR", data)
        .env("BOT_HQ_SESSION_ID", &actor.session_id)
        .env("BOT_HQ_AGENT", &actor.slug)
        .args([
            "--no-replace-objects",
            "merge",
            "--ff-only",
            "--no-edit",
            "--",
            to,
        ]);
    // Repository reads can wait. Claim the mutation after their last await.
    claim().await?;
    let output = run_bounded(git, 128 * 1024, Duration::from_secs(60))
        .await
        .context("fast-forward outcome requires checking local main")?;
    ensure!(
        output.code == Some(0) && !output.truncated,
        "git refused the fast-forward; inspect local main"
    );
    ensure!(
        clean_main_head(repo).await? == to,
        "local main did not settle at the accepted commit"
    );
    Ok(())
}

pub async fn inspect(
    repo: &Path,
    revision: &Revision,
    policy: &Policy,
    operation: Operation<'_>,
) -> Result<CheckedRange> {
    revision.validate()?;
    let branch = format!("refs/heads/{}", revision.branch);
    read_git(repo, &["check-ref-format", &branch])
        .await
        .context("invalid local branch name")?;
    let main_head = clean_main_head(repo).await?;
    let tip = line(repo, &["show-ref", "--verify", "--hash", &branch])
        .await
        .context("local branch not found")?;
    ensure!(
        tip.eq_ignore_ascii_case(&revision.commit),
        "the named branch no longer points to the accepted commit"
    );
    read_git(repo, &["merge-base", "--is-ancestor", &main_head, &tip])
        .await
        .context("the move must fast-forward main")?;
    let email = line(repo, &["config", "--local", "--get", "user.email"])
        .await
        .context("main needs a repository-local user.email")?;
    let (from, schema_change) = match operation {
        Operation::Integrate => (main_head.clone(), None),
        Operation::Restart(installed) => installed_base(repo, &main_head, &tip, installed).await?,
    };
    let range = format!("{from}..{tip}");
    let commits = read_git(repo, &["rev-list", &range, "--"]).await?;
    let commits = std::str::from_utf8(&commits)?;
    for commit in commits.lines() {
        check_commit(repo, commit, &email, policy).await?;
    }
    Ok(CheckedRange {
        main_head,
        commit: tip,
        commits: commits.lines().count(),
        schema_change,
    })
}

/// Source-side admission. Compare with the installed revision even when
/// somebody has already advanced main. The first protocol takes a candidate
/// whose schemas are the installed ones; the second also takes one that
/// only ADDS classic migrations, numbered on from the installed one, and/or
/// raises the planner schema. `start` and `scripts/relaunch.sh` stay as
/// installed either way. The candidate executable reports both schema
/// versions again after its build, and must equal what is read here.
async fn installed_base(
    repo: &Path,
    main_head: &str,
    tip: &str,
    installed: &BuildManifest,
) -> Result<(String, Option<SchemaChange>)> {
    let stamp = installed
        .commit
        .as_deref()
        .context("the running build has no commit stamp")?;
    ensure!(
        installed.profile == "release"
            && (7..=40).contains(&stamp.len())
            && stamp
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "restart needs a clean stamped release executable"
    );
    let full = line(
        repo,
        &["rev-parse", "--verify", &format!("{stamp}^{{commit}}")],
    )
    .await?;
    ensure!(
        full.starts_with(stamp),
        "the installed stamp did not resolve to its own commit"
    );
    read_git(repo, &["merge-base", "--is-ancestor", &full, main_head])
        .await
        .context("main must descend from the running build")?;
    let changed = read_git(
        repo,
        &[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            // Configuration (`diff.ignoreSubmodules`) must not hide a gitlink.
            "--ignore-submodules=none",
            &full,
            tip,
            "--",
            "start",
            "scripts/relaunch.sh",
        ],
    )
    .await?;
    ensure!(
        changed.is_empty(),
        "a restart requires unchanged start and scripts/relaunch.sh"
    );
    let added = added_migrations(repo, &full, tip, installed.classic_migration).await?;
    let script = read_git(
        repo,
        &["ls-tree", "-z", tip, "--", "scripts/build-release.sh"],
    )
    .await?;
    ensure!(
        script.starts_with(b"100755 blob "),
        "candidate has no executable scripts/build-release.sh"
    );
    let db = read_git(
        repo,
        &["show", "--no-textconv", &format!("{tip}:src/native/db.rs")],
    )
    .await?;
    let source = std::str::from_utf8(&db)?;
    let mut declarations = source
        .lines()
        .filter_map(|l| l.trim().strip_prefix("pub const SCHEMA_VERSION: i64 ="));
    let version = declarations
        .next()
        .and_then(|s| s.split_once(';'))
        .and_then(|(literal, _)| literal.trim().parse::<i64>().ok());
    let planner = match (version, declarations.next()) {
        (Some(v), None) => v,
        _ => anyhow::bail!("candidate must declare one planner schema"),
    };
    ensure!(
        planner >= installed.planner_schema,
        "candidate declares planner schema {planner}, below the installed {}",
        installed.planner_schema
    );
    let change = (!added.is_empty() || planner != installed.planner_schema).then(|| SchemaChange {
        classic_from: installed.classic_migration,
        classic_to: installed.classic_migration + added.len() as i64,
        added,
        planner_from: installed.planner_schema,
        planner_to: planner,
    });
    Ok((full, change))
}

/// The migration files the candidate adds after the installed commit, in
/// version order. Every entry under `migrations/` must be an ADDED regular
/// file (`100644`) named as a plain forward migration whose versions run on
/// from the installed one without a gap; an existing file modified, removed
/// or retyped, a symlink, a submodule, a nested path, a reversible pair or
/// a number out of sequence refuses the candidate.
async fn added_migrations(
    repo: &Path,
    installed_commit: &str,
    tip: &str,
    installed: i64,
) -> Result<Vec<AddedMigration>> {
    let diff = read_git(
        repo,
        &[
            "diff",
            "--name-status",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            // Configuration (`diff.ignoreSubmodules`) must not hide a gitlink.
            "--ignore-submodules=none",
            installed_commit,
            tip,
            "--",
            "migrations",
        ],
    )
    .await?;
    let mut fields = diff.split(|b| *b == 0).filter(|f| !f.is_empty());
    let mut added = Vec::new();
    while let Some(status) = fields.next() {
        let path = fields
            .next()
            .context("git diff --name-status gave a status without a path")?;
        let path = std::str::from_utf8(path)?;
        ensure!(
            status == b"A",
            "a restart may only add migrations: {path} is {}",
            String::from_utf8_lossy(status)
        );
        let name = path
            .strip_prefix("migrations/")
            .filter(|n| !n.contains('/'))
            .with_context(|| format!("added migration {path} is not directly under migrations/"))?;
        let version = migration_version(name).with_context(|| {
            format!("added file {path} is not a forward migration <version>_<name>.sql")
        })?;
        let entry = read_git(repo, &["ls-tree", "-z", tip, "--", path]).await?;
        let blob = entry
            .strip_prefix(b"100644 blob ")
            .and_then(|rest| rest.split(|b| *b == b'\t').next())
            .and_then(|oid| std::str::from_utf8(oid).ok())
            .filter(|oid| oid.len() >= 40 && oid.bytes().all(|b| b.is_ascii_hexdigit()))
            .with_context(|| format!("added migration {path} is not a regular file"))?;
        added.push((
            version,
            AddedMigration {
                name: name.to_owned(),
                blob: blob.to_owned(),
            },
        ));
    }
    added.sort_by_key(|(version, _)| *version);
    if added.is_empty() {
        return Ok(Vec::new());
    }
    // The numbering is anchored on the installed commit's own files: the
    // running build reports the highest of them as its classic schema.
    let names = read_git(
        repo,
        &[
            "ls-tree",
            "-z",
            "--name-only",
            installed_commit,
            "--",
            "migrations/",
        ],
    )
    .await?;
    let highest = names
        .split(|b| *b == 0)
        .filter_map(|n| std::str::from_utf8(n).ok())
        .filter_map(|n| n.strip_prefix("migrations/"))
        .filter_map(migration_version)
        .max()
        .unwrap_or(0);
    ensure!(
        highest == installed,
        "the installed commit's migrations end at {highest}, not at the running build's {installed}"
    );
    for (i, (version, AddedMigration { name, .. })) in added.iter().enumerate() {
        ensure!(
            *version == installed + 1 + i as i64,
            "added migration {name} is out of sequence: the next after {} is {}",
            installed + i as i64,
            installed + 1 + i as i64
        );
    }
    Ok(added.into_iter().map(|(_, added)| added).collect())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

    pub(crate) struct Fixture {
        pub(crate) root: tempfile::TempDir,
    }

    impl Fixture {
        pub(crate) fn new() -> Self {
            let repo = Self {
                root: tempfile::tempdir().unwrap(),
            };
            repo.git(&["init", "-q", "--template=", "-b", "main"]);
            repo.git(&["config", "user.name", "Fixture"]);
            repo.git(&["config", "user.email", "public@example.test"]);
            repo.commit("base", "base");
            repo.git(&["switch", "-qc", "candidate"]);
            repo
        }

        pub(crate) fn git(&self, args: &[&str]) -> String {
            let out = crate::process::command("git")
                .current_dir(self.root.path())
                .env_remove("GIT_AUTHOR_EMAIL")
                .env_remove("GIT_COMMITTER_EMAIL")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env(
                    "GIT_CONFIG_GLOBAL",
                    self.root.path().join("absent-global-config"),
                )
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stdout).unwrap().trim().to_owned()
        }

        fn commit(&self, message: &str, text: &str) {
            fs::write(self.root.path().join("source"), text).unwrap();
            self.git(&["add", "source"]);
            self.git(&["commit", "-qm", message]);
        }

        pub(crate) fn commit_build_contract(&self) {
            let repo = self.root.path();
            fs::create_dir_all(repo.join("scripts")).unwrap();
            fs::create_dir_all(repo.join("src/native")).unwrap();
            fs::write(repo.join("scripts/build-release.sh"), "#!/bin/sh\nexit 0\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(
                    repo.join("scripts/build-release.sh"),
                    fs::Permissions::from_mode(0o755),
                )
                .unwrap();
            }
            fs::write(
                repo.join("src/native/db.rs"),
                "pub const SCHEMA_VERSION: i64 = 7;\n",
            )
            .unwrap();
            self.git(&["add", "scripts", "src"]);
            self.git(&["update-index", "--chmod=+x", "scripts/build-release.sh"]);
            self.git(&["commit", "-qm", "build contract"]);
        }

        pub(crate) fn review(&self) -> Revision {
            let commit = self.git(&["rev-parse", "candidate"]);
            self.git(&["switch", "-q", "main"]);
            Revision {
                commit,
                branch: "candidate".into(),
                review: "Reviewed this revision".into(),
            }
        }
    }

    #[tokio::test]
    async fn checks_the_exact_local_tip_and_a_clean_fast_forward() {
        let f = Fixture::new();
        f.commit("one", "one");
        f.commit("two", "two");
        let rev = f.review();
        let repo = f.root.path();
        let policy = Policy::default();
        let checked = inspect(repo, &rev, &policy, Operation::Integrate)
            .await
            .unwrap();
        assert_eq!(
            checked,
            CheckedRange {
                main_head: f.git(&["rev-parse", "main"]),
                commit: rev.commit.clone(),
                commits: 2,
                schema_change: None,
            }
        );
        let uppercase = Revision {
            commit: rev.commit.to_ascii_uppercase(),
            ..rev.clone()
        };
        assert_eq!(
            inspect(repo, &uppercase, &policy, Operation::Integrate)
                .await
                .unwrap(),
            checked
        );
        fs::write(repo.join("untracked"), "user work").unwrap();
        assert!(inspect(repo, &rev, &policy, Operation::Integrate)
            .await
            .unwrap_err()
            .to_string()
            .contains("checkout has changes"));
        fs::remove_file(repo.join("untracked")).unwrap();
        f.commit("independent work", "another change");
        assert!(inspect(repo, &rev, &policy, Operation::Integrate)
            .await
            .unwrap_err()
            .to_string()
            .contains("fast-forward"));
        f.git(&["switch", "-q", "candidate"]);
        f.commit("new candidate", "three");
        f.git(&["switch", "-q", "main"]);
        assert!(inspect(repo, &rev, &policy, Operation::Integrate)
            .await
            .unwrap_err()
            .to_string()
            .contains("no longer points"));
    }

    #[tokio::test]
    async fn checks_intermediate_commits_even_when_the_tip_removes_the_added_line() {
        let f = Fixture::new();
        f.commit("ordinary change", "++ fixtureword");
        f.commit("remove line", "clean");
        let rev = f.review();
        let policy = Policy {
            forbidden_in_content: vec!["fixtureword".into()],
            ..Policy::default()
        };
        let err = inspect(f.root.path(), &rev, &policy, Operation::Integrate)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("adds a forbidden word"));
    }

    #[tokio::test]
    async fn checks_both_identities_and_the_message_policy_separately_from_content() {
        let f = Fixture::new();
        f.commit("messageword", "messageword");
        let rev = f.review();
        let policy = Policy {
            forbidden_in_commits: vec!["messageword".into()],
            forbidden_in_content: vec!["otherword".into()],
            ..Policy::default()
        };
        assert!(inspect(f.root.path(), &rev, &policy, Operation::Integrate)
            .await
            .unwrap_err()
            .to_string()
            .contains("in its message"));
        f.git(&["switch", "-q", "candidate"]);
        f.git(&[
            "commit",
            "--allow-empty",
            "-qm",
            "other author",
            "--author=Other <other@example.test>",
        ]);
        let rev = f.review();
        assert!(inspect(
            f.root.path(),
            &rev,
            &Policy::default(),
            Operation::Integrate
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("identity"));
        f.git(&["config", "--unset", "user.email"]);
        assert!(inspect(
            f.root.path(),
            &rev,
            &Policy::default(),
            Operation::Integrate
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("repository-local"));
    }

    #[tokio::test]
    async fn restart_screens_changes_already_on_main_since_the_installed_commit() {
        let f = Fixture::new();
        let repo = f.root.path();
        let installed = BuildManifest {
            commit: Some(f.git(&["rev-parse", "main"])),
            profile: "release".into(),
            classic_migration: 118,
            planner_schema: 7,
            restart_protocol: 1,
        };
        f.commit_build_contract();
        f.commit("intermediate change", "fixtureword");
        let offending = f.git(&["rev-parse", "HEAD"]);
        f.commit("remove the line", "clean");
        let rev = f.review();
        f.git(&["merge", "--ff-only", "candidate"]);

        let policy = Policy {
            forbidden_in_content: vec!["fixtureword".into()],
            ..Policy::default()
        };
        assert_eq!(
            inspect(repo, &rev, &policy, Operation::Integrate)
                .await
                .unwrap()
                .commits,
            0
        );
        let err = inspect(repo, &rev, &policy, Operation::Restart(&installed))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(&offending) && err.contains("adds a forbidden word"),
            "{err}"
        );
        assert_eq!(
            inspect(
                repo,
                &rev,
                &Policy::default(),
                Operation::Restart(&installed)
            )
            .await
            .unwrap()
            .commits,
            3
        );
    }

    #[tokio::test]
    async fn accepts_only_the_installed_schema_and_launcher_contract() {
        let f = Fixture::new();
        let repo = f.root.path();
        f.commit_build_contract();
        let rev = f.review();
        let range = inspect(repo, &rev, &Policy::default(), Operation::Integrate)
            .await
            .unwrap();
        let mut installed = BuildManifest {
            commit: Some(range.main_head[..7].into()),
            profile: "release".into(),
            classic_migration: 118,
            planner_schema: 7,
            restart_protocol: 1,
        };
        inspect(
            repo,
            &rev,
            &Policy::default(),
            Operation::Restart(&installed),
        )
        .await
        .unwrap();
        installed.planner_schema = 8;
        assert!(inspect(
            repo,
            &rev,
            &Policy::default(),
            Operation::Restart(&installed)
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("planner schema"));
        installed.planner_schema = 7;
        f.git(&["switch", "-q", "candidate"]);
        fs::create_dir(repo.join("migrations")).unwrap();
        fs::write(repo.join("migrations/0119_example.sql"), "SELECT 1;").unwrap();
        f.git(&["add", "migrations"]);
        f.git(&["commit", "-qm", "next migration"]);
        let rev = f.review();
        // Local main was already advanced independently of the installed binary.
        f.git(&["merge", "--ff-only", "candidate"]);
        let range = inspect(repo, &rev, &Policy::default(), Operation::Integrate)
            .await
            .unwrap();
        assert_eq!(range.commits, 0);
        assert!(inspect(
            repo,
            &rev,
            &Policy::default(),
            Operation::Restart(&installed)
        )
        .await
        .unwrap_err()
        .to_string()
        // The installed commit has no migrations to number on from.
        .contains("migrations end at 0, not at the running build's 118"));
    }

    /// The second protocol: what a candidate may change in `migrations/`
    /// and the planner schema, read against the installed commit.
    #[tokio::test]
    async fn a_schema_change_may_only_add_migrations_in_sequence_and_raise_the_planner() {
        let f = Fixture::new();
        let repo = f.root.path();
        let write = |path: &str, text: &str| {
            let at = repo.join(path);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(at, text).unwrap();
            f.git(&["add", "--", path]);
        };
        f.commit_build_contract();
        write("migrations/0001_one.sql", "SELECT 1;");
        write("migrations/0002_two.sql", "SELECT 2;");
        f.git(&["commit", "-qm", "installed migrations"]);
        let base = f.git(&["rev-parse", "HEAD"]);
        f.git(&["branch", "-qf", "main", "HEAD"]);
        let installed = BuildManifest {
            commit: Some(base[..7].into()),
            profile: "release".into(),
            classic_migration: 2,
            planner_schema: 7,
            restart_protocol: 2,
        };
        // Each case starts from the installed commit on the candidate
        // branch; a change stages itself, so index-only entries survive.
        async fn check(
            f: &Fixture,
            installed: &BuildManifest,
            base: &str,
            change: impl FnOnce(),
        ) -> Result<Option<SchemaChange>> {
            f.git(&["switch", "-q", "candidate"]);
            f.git(&["reset", "-q", "--hard", base]);
            change();
            f.git(&["commit", "-q", "--allow-empty", "-m", "candidate change"]);
            let rev = f.review();
            Ok(inspect(
                f.root.path(),
                &rev,
                &Policy::default(),
                Operation::Restart(installed),
            )
            .await?
            .schema_change)
        }
        let planner = |v: i64| {
            write(
                "src/native/db.rs",
                &format!("pub const SCHEMA_VERSION: i64 = {v};\n"),
            )
        };
        let ok = |r: Result<Option<SchemaChange>>| r.unwrap();
        let refused = |r: Result<Option<SchemaChange>>| format!("{:#}", r.unwrap_err());

        assert_eq!(ok(check(&f, &installed, &base, || ()).await), None);
        let one = ok(check(&f, &installed, &base, || {
            write("migrations/0003_add_x.sql", "SELECT 3;")
        })
        .await)
        .unwrap();
        assert_eq!(one.after(), (3, 7));
        assert_eq!(
            schema_change_line(Some(&one)),
            "classic 2 → 3 (adds 0003_add_x.sql); planner 7 (unchanged)"
        );
        let two = ok(check(&f, &installed, &base, || {
            write("migrations/0004_y.sql", "SELECT 4;");
            write("migrations/0003_x.sql", "SELECT 3;");
        })
        .await)
        .unwrap();
        assert_eq!(
            two.added.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
            ["0003_x.sql", "0004_y.sql"]
        );
        let blob = f.git(&["rev-parse", "candidate:migrations/0003_x.sql"]);
        // The id `git hash-object` gives the text: what install reads back.
        assert_eq!(two.added[0].blob, blob.trim());
        let raised = ok(check(&f, &installed, &base, || planner(8)).await).unwrap();
        assert_eq!(
            schema_change_line(Some(&raised)),
            "classic 2 (unchanged); planner 7 → 8"
        );
        let both = ok(check(&f, &installed, &base, || {
            write("migrations/0003_x.sql", "SELECT 3;");
            planner(9);
        })
        .await)
        .unwrap();
        assert_eq!(both.after(), (3, 9));
        assert_eq!(schema_change_line(None), "no schema change");

        for (case, why) in [
            (
                refused(
                    check(&f, &installed, &base, || {
                        write("migrations/0002_two.sql", "SELECT 22;")
                    })
                    .await,
                ),
                "may only add migrations: migrations/0002_two.sql is M",
            ),
            (
                refused(
                    check(&f, &installed, &base, || {
                        f.git(&["rm", "-q", "migrations/0002_two.sql"]);
                    })
                    .await,
                ),
                "is D",
            ),
            (
                refused(
                    check(&f, &installed, &base, || {
                        write("migrations/0004_gap.sql", "SELECT 4;")
                    })
                    .await,
                ),
                "out of sequence",
            ),
            (
                refused(
                    check(&f, &installed, &base, || {
                        write("migrations/sub/0003_x.sql", "SELECT 3;")
                    })
                    .await,
                ),
                "not directly under migrations/",
            ),
            (
                refused(
                    check(&f, &installed, &base, || {
                        write("migrations/0003_x.up.sql", "SELECT 3;")
                    })
                    .await,
                ),
                "not a forward migration",
            ),
            (
                refused(check(&f, &installed, &base, || write("migrations/notes.txt", "x")).await),
                "not a forward migration",
            ),
            (
                refused(check(&f, &installed, &base, || planner(6)).await),
                "below the installed 7",
            ),
            (
                refused(check(&f, &installed, &base, || write("start", "#!/bin/sh\n")).await),
                "unchanged start and scripts/relaunch.sh",
            ),
        ] {
            assert!(case.contains(why), "{why}: {case}");
        }
        // A mode change, a symlink and a submodule entry are not added
        // regular files.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = refused(
                check(&f, &installed, &base, || {
                    let at = repo.join("migrations/0002_two.sql");
                    fs::set_permissions(&at, fs::Permissions::from_mode(0o755)).unwrap();
                    f.git(&["add", "migrations/0002_two.sql"]);
                })
                .await,
            );
            assert!(mode.contains("0002_two.sql is M"), "{mode}");
            let link = refused(
                check(&f, &installed, &base, || {
                    std::os::unix::fs::symlink(
                        "0002_two.sql",
                        repo.join("migrations/0003_link.sql"),
                    )
                    .unwrap();
                    f.git(&["add", "migrations/0003_link.sql"]);
                })
                .await,
            );
            assert!(link.contains("is not a regular file"), "{link}");
        }
        let gitlink = refused(
            check(&f, &installed, &base, || {
                f.git(&[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("160000,{base},migrations/0003_module.sql"),
                ]);
            })
            .await,
        );
        assert!(gitlink.contains("is not a regular file"), "{gitlink}");
        // Repository configuration cannot hide the gitlink from either diff.
        f.git(&["config", "diff.ignoreSubmodules", "all"]);
        let hidden = refused(
            check(&f, &installed, &base, || {
                f.git(&[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("160000,{base},migrations/0003_module.sql"),
                ]);
            })
            .await,
        );
        assert!(hidden.contains("is not a regular file"), "{hidden}");
        let launcher = refused(
            check(&f, &installed, &base, || {
                f.git(&[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("160000,{base},start"),
                ]);
            })
            .await,
        );
        assert!(
            launcher.contains("unchanged start and scripts/relaunch.sh"),
            "{launcher}"
        );
    }
}
