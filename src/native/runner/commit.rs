//! `task_commit`: a commit of a Codex run's worktree, made by bot-hq on the
//! host, on the run's own branch, never pushed. The worker cannot commit
//! under its posture (its git cannot write the clone's shared files), so a
//! controller or the user asks bot-hq to.
//!
//! **Under the run's fence, at rest.** Nothing is sent to the run, resumed
//! or removed while the commit is made, and only a run proven at rest (no
//! doubt, not lost, its last message settled, no removal under way) is
//! committed. git's own part is [`crate::native::checkout`]'s
//! ([`Checkouts::commit_make`] and its neighbours).
//!
//! **One row per commit** (`codex_commits`), written before git is asked
//! anything that changes something, then with the commit made before the
//! branch is moved: a commit whose answer was lost is found again. A crash
//! leaves the row `running`; the next `task_commit` of the run reconciles it
//! before it does anything else ([`Runner::reconcile_commits`]). A read
//! (`task_read`) never does.
use super::*;

use crate::native::checkout::{lock_identity, IndexLock, Screens};

/// The most a commit message may hold, in bytes.
pub const MESSAGE_BYTES: usize = 4096;

/// What a `task_commit` came to.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CommitAnswer {
    /// `committed`, `refused` (nothing was changed), `failed` (nothing was
    /// changed, after git was asked) or `unknown` (whether the branch moved
    /// is not known; the next `task_commit` of the run settles it).
    pub state: &'static str,
    pub code: &'static str,
    pub text: String,
    /// The row of `codex_commits`, once one was written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// As the new commit carries them: `Name <address>`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub committer: Option<String>,
    /// The branch moved and the index could not be put in place: what to do.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_pending: Option<String>,
    /// What earlier commits of the run, left `running` by a stop of the
    /// app, came to when this one reconciled them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reconciled: Vec<String>,
}

impl CommitAnswer {
    fn refused(code: &'static str, text: impl Into<String>) -> Self {
        Self { state: "refused", code, text: text.into(), commit: None, hash: None, branch: None, author: None, committer: None, index_pending: None, reconciled: Vec::new() }
    }

    fn with(mut self, commit: Option<i64>, branch: &str, reconciled: &[String]) -> Self {
        self.commit = commit;
        self.branch = Some(branch.to_string());
        self.reconciled = reconciled.to_vec();
        self
    }
}

/// The words for an index that does not hold the commit's tree once the
/// branch is at it. Nothing is reset: what the index holds may be the
/// entries from before the commit, or what was staged since, and aligning it
/// is the user's.
fn index_pending_words(hash: &str, worktree: &Path, why: &str) -> String {
    let at = worktree.display();
    format!(
        "the branch is at {hash}, and the index does not hold its tree ({why}); nothing was reset. `git -C {at} diff --cached HEAD` shows how the index differs (the commit's own changes appear there undone); `git -C {at} read-tree HEAD` makes it the commit's tree, and drops anything staged since"
    )
}

/// Files of one commit's own (its copy of the index and its message),
/// removed however the commit ends.
struct OwnFiles(Vec<PathBuf>);

impl Drop for OwnFiles {
    fn drop(&mut self) {
        for file in &self.0 {
            let _ = std::fs::remove_file(file);
        }
    }
}

impl Runner {
    /// Commit everything in the worktree of the Codex run `of` of the task,
    /// with `message`, as the user's checkout of the project commits, on the
    /// run's branch; screened by `screens` (the project's policy) first.
    /// The user's, and a controller's under the user's grant. Never pushes.
    pub async fn commit_codex(&self, task_id: i64, of: i64, message: &str, by: Actor, screens: &Screens) -> Result<CommitAnswer> {
        let _one = self.one_at_a_time(task_id).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        let task = self.task(task_id).await?;
        if !by.users_powers() {
            return Ok(CommitAnswer::refused("users_only", "only you can ask for this"));
        }
        let live = self.live_run(task_id).await?;
        let Some(run) = live.as_ref().filter(|run| run.id == of) else {
            return Ok(CommitAnswer::refused("run_changed", format!("this was asked of run {of}, and {}. Nothing was committed", Self::instead_of_it(live.as_ref().map(|run| run.id)))));
        };
        if !run.codex {
            return Ok(CommitAnswer::refused("not_codex", "bot-hq commits a Codex run's worktree only; a Claude Code task commits in its own session. Nothing was committed"));
        }
        if message.trim().is_empty() || message.len() > MESSAGE_BYTES || message.contains('\0') {
            return Ok(CommitAnswer::refused("message_refused", format!("a commit message is text that is not empty, holds no NUL and is at most {MESSAGE_BYTES} bytes. Nothing was committed")));
        }
        if let Some(word) = (screens.message)(message) {
            return Ok(CommitAnswer::refused("forbidden_word", format!("the message carries `{word}`, which the project's policy keeps out of commit messages. Nothing was committed")));
        }
        let Some(project) = self.project(&task.project).await? else {
            return Ok(CommitAnswer::refused("no_project", format!("the project `{}` is not known", task.project)));
        };
        let Some(workers) = self.codex.clone() else {
            return Ok(CommitAnswer::refused("model_codex", "this app holds no Codex worker daemons, and so no fence of the run's. Nothing was committed"));
        };
        let branch = format!("bhq/{}", run.name);
        let made = checkout::run_worktree_under(&self.places.native_dir, &task.project, &run.name)?;
        let saved: Option<String> = sqlx::query_scalar("SELECT worktree_path FROM runs WHERE id = ?").bind(run.id).fetch_one(self.db.pool()).await?;
        if saved.as_deref().map(Path::new) != Some(made.as_path()) {
            return Ok(CommitAnswer::refused("worktree_not_owned", format!("the run's saved worktree is not {}, where its worktree was made. Nothing was committed", made.display())));
        }
        let Some(worktree) = self.codex_proven_worktree(&task.project, &run.name).await else {
            return Ok(CommitAnswer::refused("worktree_not_owned", "the run's worktree is not proven its own. Nothing was committed"));
        };

        // Nothing is sent to the run, resumed or removed from here to the answer.
        let _fence = workers.fences().of(run.id).await;
        if let Err(no_longer) = crate::native::asked::still().await {
            return Ok(CommitAnswer::refused(crate::native::codex::runs::NO_LONGER_ASKED, format!("{no_longer:#}; nothing was committed")));
        }
        let reconciled = self.reconcile_commits(run.id, &worktree).await?;
        if let Some((code, why)) = self.commit_rest(run.id).await? {
            return Ok(CommitAnswer::refused(code, format!("{why}. Nothing was committed")).with(None, &branch, &reconciled));
        }
        let place = self.checkouts.commit_place(&worktree).await?;
        if let Err((code, why)) = self.checkouts.commit_screen(&worktree, &place).await? {
            return Ok(CommitAnswer::refused(code, why).with(None, &branch, &reconciled));
        }
        let who = match self.checkouts.commit_identity(&project.user_repo).await? {
            Ok(who) => who,
            Err((code, why)) => return Ok(CommitAnswer::refused(code, format!("{why}. Nothing was committed")).with(None, &branch, &reconciled)),
        };

        let row = sqlx::query("INSERT INTO codex_commits (run_id, requested_by, message, branch, state, started_at) VALUES (?, ?, ?, ?, 'running', ?)")
            .bind(run.id)
            .bind(by.word())
            .bind(message)
            .bind(&branch)
            .bind(now())
            .execute(self.db.pool())
            .await?
            .last_insert_rowid();
        let Some(mut lock) = IndexLock::take(&place)? else {
            let why = format!("{} is there: git, or someone, holds the run's index. Nothing was committed; ask again once it is gone", place.gitdir.join("index.lock").display());
            self.commit_ended(row, "failed", "index_locked", &why, None).await?;
            return Ok(CommitAnswer { state: "failed", ..CommitAnswer::refused("index_locked", why) }.with(Some(row), &branch, &reconciled));
        };
        sqlx::query("UPDATE codex_commits SET lock_path = ?, lock_identity = ? WHERE id = ?")
            .bind(lock.path.to_string_lossy().to_string())
            .bind(&lock.identity)
            .bind(row)
            .execute(self.db.pool())
            .await?;
        let dir = self.places.native_dir.join("commits");
        let (staging, message_file) = (dir.join(format!("{row}.index")), dir.join(format!("{row}.message")));
        let own = OwnFiles(vec![staging.clone(), message_file.clone()]);
        let tidy = || drop(OwnFiles(own.0.clone()));
        // What follows up to the branch's move changes nothing of the user's: any failure takes the lock back.
        let made = async {
            crate::native::db::private_dir(&dir)?;
            let mut text = message.to_string();
            if !text.ends_with('\n') {
                text.push('\n');
            }
            std::fs::write(&message_file, text).with_context(|| format!("writing {}", message_file.display()))?;
            self.checkouts.commit_make(&worktree, &place, &branch, &staging, &message_file, &who, screens).await
        }
        .await;
        let made = match made {
            Ok(Ok(made)) => made,
            Ok(Err((code, why))) => {
                lock.release();
                tidy();
                self.commit_ended(row, "failed", code, &why, None).await?;
                return Ok(CommitAnswer { state: "failed", ..CommitAnswer::refused(code, why) }.with(Some(row), &branch, &reconciled));
            }
            Err(failed) => {
                lock.release();
                tidy();
                let why = format!("{failed:#}. Nothing was committed: the branch and the index are as they were");
                self.commit_ended(row, "failed", "git_failed", &why, None).await?;
                return Ok(CommitAnswer { state: "failed", ..CommitAnswer::refused("git_failed", why) }.with(Some(row), &branch, &reconciled));
            }
        };
        sqlx::query("UPDATE codex_commits SET parent = ?, tree = ?, commit_hash = ? WHERE id = ?")
            .bind(&made.parent)
            .bind(&made.tree)
            .bind(&made.commit)
            .bind(row)
            .execute(self.db.pool())
            .await?;

        // Asked again just before the branch moves: the asker's word, and the run's rest.
        let again = match crate::native::asked::still().await {
            Err(no_longer) => Some((crate::native::codex::runs::NO_LONGER_ASKED, format!("{no_longer:#}"))),
            Ok(()) => self.commit_rest(run.id).await?,
        };
        if let Some((code, why)) = again {
            lock.release();
            tidy();
            let why = format!("{why}. Nothing was committed: the branch and the index are as they were");
            self.commit_ended(row, "failed", code, &why, None).await?;
            return Ok(CommitAnswer { state: "failed", ..CommitAnswer::refused(code, why) }.with(Some(row), &branch, &reconciled));
        }
        self.at_commit_step("move");
        match self.checkouts.commit_move(&worktree, &branch, &made.commit, &made.parent).await {
            Ok(true) => {}
            Ok(false) => {
                lock.release();
                tidy();
                let why = format!("the branch {branch} moved from {} meanwhile, so it was not moved; nothing was committed (the commit {} made is on no branch)", made.parent, made.commit);
                self.commit_ended(row, "failed", "branch_moved", &why, None).await?;
                return Ok(CommitAnswer { state: "failed", ..CommitAnswer::refused("branch_moved", why) }.with(Some(row), &branch, &reconciled));
            }
            Err(failed) => {
                // The row stays `running`: the next commit of the run reads the branch and settles it.
                lock.release();
                tidy();
                let why = format!("whether the branch {branch} moved to {} is not known ({failed:#}); the next task_commit of the run settles it", made.commit);
                return Ok(CommitAnswer { state: "unknown", ..CommitAnswer::refused("outcome_unknown", why) }.with(Some(row), &branch, &reconciled));
            }
        }
        // From here the commit is made: what is not recorded of it is said beside its hash, never a failure.
        let mut unrecorded = Vec::new();
        if let Err(failed) = sqlx::query("UPDATE codex_commits SET branch_moved = 1 WHERE id = ?").bind(row).execute(self.db.pool()).await {
            unrecorded.push(format!("{failed}"));
        }
        self.at_commit_step("index");
        let index_pending = match lock.install(&staging) {
            Ok(()) => None,
            Err(why) => {
                lock.release();
                Some(index_pending_words(&made.commit, &worktree, &why))
            }
        };
        tidy();
        let (author, committer) = match self.checkouts.commit_people(&worktree, &made.commit).await {
            Ok((author, committer)) => (Some(author), Some(committer)),
            Err(failed) => {
                tracing::warn!(target: "native", run = run.id, error = %format!("{failed:#}"), "the people of a commit just made could not be read back");
                (None, None)
            }
        };
        let mut text = format!("committed {} on {branch} (not pushed){}", made.commit, if index_pending.is_some() { "; the index is not in place" } else { "" });
        if let Err(failed) = self.commit_ended(row, "succeeded", "committed", &text, index_pending.as_deref()).await {
            unrecorded.push(format!("{failed:#}"));
        }
        if !unrecorded.is_empty() {
            tracing::warn!(target: "native", run = run.id, row, errors = %unrecorded.join("; "), "a commit made was not recorded whole");
            text.push_str(&format!("; its record (commit {row}) could not be finished ({}), and stays running until the next task_commit of the run settles it", unrecorded.join("; ")));
        }
        Ok(CommitAnswer { state: "committed", code: "committed", text, commit: Some(row), hash: Some(made.commit), branch: Some(branch), author, committer, index_pending, reconciled })
    }

    /// For the tests: what was set to happen at this step of a commit.
    fn at_commit_step(&self, _step: &'static str) {
        #[cfg(test)]
        {
            let then = self.commit_steps.lock().unwrap().remove(_step);
            if let Some(then) = then {
                then();
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn at_the_commit_step(&self, step: &'static str, then: Box<dyn FnOnce() + Send>) {
        self.commit_steps.lock().unwrap().insert(step, then);
    }

    /// Why the run is not to be committed now, read under its fence: not at
    /// rest, in doubt, lost, being removed, or over.
    async fn commit_rest(&self, run: i64) -> Result<Option<(&'static str, String)>> {
        type Rest = (Option<String>, Option<String>, String, Option<String>, Option<String>, bool, Option<String>);
        let rest: Option<Rest> = sqlx::query_as(&format!(
            "SELECT c.rested_at, c.cleanup_doubt, c.dispatch_state, c.active_turn, c.removal, NOT {}, r.ended_at FROM codex_runs c JOIN runs r ON r.id = c.run_id WHERE c.run_id = ?",
            crate::native::codex::runs::NOT_LOST
        ))
        .bind(run)
        .fetch_optional(self.db.pool())
        .await?;
        let Some((rested, doubt, dispatch, active, removal, lost, ended)) = rest else {
            return Ok(Some(("codex_unrecorded", "the Codex run has no record of its thread".into())));
        };
        Ok(if ended.is_some() {
            Some(("run_ended", "the run is over".into()))
        } else if lost {
            Some(("daemon_lost", self.codex_lost(run).await?.unwrap_or_else(|| "its worker daemon was lost".into())))
        } else if let Some(removal) = removal {
            Some(("removal_under_way", format!("the run's removal is under way ({removal})")))
        } else if let Some(doubt) = doubt {
            Some(("codex_doubt", format!("a doubt about the run stands: {doubt}")))
        } else if rested.is_none() || !matches!(dispatch.as_str(), "none" | "accepted") || active.is_some() {
            Some(("not_at_rest", "the run is not proven at rest: a turn may be at work, a terminal of its own listed, or its last message not known to have arrived; stop it first".into()))
        } else {
            None
        })
    }

    async fn commit_ended(&self, row: i64, state: &str, code: &str, text: &str, index_pending: Option<&str>) -> Result<()> {
        sqlx::query("UPDATE codex_commits SET state = ?, code = ?, text = ?, index_pending = ?, finished_at = ? WHERE id = ?")
            .bind(state)
            .bind(code)
            .bind(text)
            .bind(index_pending)
            .bind(now())
            .bind(row)
            .execute(self.db.pool())
            .await?;
        Ok(())
    }

    /// Settle the commits of `run` that a stop of the app left `running`,
    /// by where the branch is now: at the commit made, it was committed
    /// (and an index that still holds the parent's tree is said, with its
    /// repair, never repaired); at the parent, or no commit made yet,
    /// nothing was. A lock the row recorded is removed when it is still that
    /// very empty file; anything else there is named and left. Under the
    /// run's fence. Its words, one per row.
    pub(super) async fn reconcile_commits(&self, run: i64, worktree: &Path) -> Result<Vec<String>> {
        type Open = (i64, String, Option<String>, Option<String>, Option<String>, Option<String>);
        let open: Vec<Open> = sqlx::query_as("SELECT id, branch, parent, commit_hash, lock_path, lock_identity FROM codex_commits WHERE run_id = ? AND state = 'running' ORDER BY id")
            .bind(run)
            .fetch_all(self.db.pool())
            .await?;
        let mut said = Vec::new();
        for (row, branch, parent, hash, lock_path, identity) in open {
            let mut lock_note = String::new();
            if let (Some(path), Some(identity)) = (lock_path.as_deref(), identity.as_deref()) {
                let path = Path::new(path);
                match std::fs::symlink_metadata(path) {
                    Ok(meta) if meta.file_type().is_file() && meta.len() == 0 && lock_identity(&meta) == identity => {
                        std::fs::remove_file(path).with_context(|| format!("removing {}", path.display()))?;
                        lock_note = format!("; its index lock {} was removed", path.display());
                    }
                    Ok(_) => lock_note = format!("; {} is there and is not the empty lock it made, so it is left as it is", path.display()),
                    Err(_) => {}
                }
            }
            let at = self.checkouts.commit_branch_at(worktree, &branch).await?;
            let (state, code, mut text, pending) = match (&hash, &at) {
                (Some(hash), Some(at)) if hash == at => {
                    // Whether the index was put in place is read off the index itself: does it hold the commit's tree?
                    let pending = match self.checkouts.commit_index_holds(worktree, hash).await {
                        Ok(true) => None,
                        Ok(false) => Some(index_pending_words(hash, worktree, "the app stopped around putting it in place, or something was staged since")),
                        Err(failed) => Some(index_pending_words(hash, worktree, &format!("the index could not be read: {failed:#}"))),
                    };
                    ("succeeded", "committed", format!("commit {row}: committed {hash} on {branch}, found at its next commit"), pending)
                }
                (None, _) => ("failed", "interrupted", format!("commit {row}: stopped before a commit was made; nothing was committed"), None),
                (Some(_), Some(at)) if parent.as_deref() == Some(at.as_str()) => ("failed", "interrupted", format!("commit {row}: stopped before the branch moved; nothing was committed"), None),
                (Some(hash), at) => ("unknown", "outcome_unknown", format!("commit {row}: made {hash}, and the branch {branch} is at {} now, neither it nor its parent", at.as_deref().unwrap_or("no commit")), None),
            };
            text.push_str(&lock_note);
            if state == "succeeded" {
                sqlx::query("UPDATE codex_commits SET branch_moved = 1 WHERE id = ?").bind(row).execute(self.db.pool()).await?;
            }
            self.commit_ended(row, state, code, &text, pending.as_deref()).await?;
            if let Some(pending) = pending {
                text.push_str(&format!("; {pending}"));
            }
            said.push(text);
        }
        Ok(said)
    }
}
