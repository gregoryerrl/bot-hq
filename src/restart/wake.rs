//! One durable wake obligation per named recipient. It survives a crash
//! between posting the notice, summoning the participant, and seeing delivery.
use super::record::{exclusive, private_file, read_json, unlock, write_json, Recipient, Record};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{DirBuilder, File};
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Debt {
    #[serde(default)]
    pub paused_after: Option<i64>,
    pub session: String,
    pub participant: i64,
    pub slug: String,
    pub effective_participant: i64,
    pub state: String,
    pub notice_message_id: Option<i64>,
    pub delivered_at: Option<String>,
    pub associated_halt: Option<String>,
    /// Whether this wake may release a plain halt was decided (feedback
    /// #257): once, just before the notice is posted, and never again.
    #[serde(default)]
    pub decided: bool,
    /// Why the recipient got the notice and its halt was left standing.
    #[serde(default)]
    pub no_turn: Option<String>,
    /// Whether that decision linked `associated_halt`, on the authority of the
    /// one that asked for the restart, and not the halt's own declarer: it is
    /// released only while that authority stands. `None`: not decided yet, or
    /// decided by a build that did not write it down.
    #[serde(default)]
    pub on_authority: Option<bool>,
}

/// A debt's lock while it is held. It is released here, not by the close: a
/// child forked meanwhile holds a copy of the descriptor until it execs, and a
/// flock belongs to the open file description, so the close alone would leave
/// the debt locked, and whether it names a halt could not be told meanwhile
/// (feedback #273). No process is ever handed this descriptor on purpose, so
/// the release takes the lock from nobody.
struct Held(File);

impl Held {
    /// `lock` was just taken.
    fn taken(lock: File) -> Self {
        #[cfg(test)]
        lock_tests::keep_a_fork_copy(&lock);
        Self(lock)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Err(error) = unlock(&self.0) {
            tracing::warn!(%error, "a restart wake's lock could not be released");
        }
    }
}

pub(crate) struct LockedDebt {
    _lock: Held,
    path: PathBuf,
    pub debt: Debt,
}

impl LockedDebt {
    pub(crate) async fn get(record: &Record, to: &Recipient) -> Result<Self> {
        let dir = record.dir.join("wake");
        let participant = to.participant;
        let (path, lock) = tokio::task::spawn_blocking(move || -> Result<_> {
            match DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => File::open(dir.parent().context("wake has no record")?)?.sync_all()?,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => ensure!(
                    dir.symlink_metadata()?.is_dir(),
                    "invalid restart wake directory"
                ),
                Err(e) => return Err(e.into()),
            }
            let lock = private_file(&dir.join(format!("{participant}.lock")), true)?;
            Ok((dir.join(format!("{participant}.json")), lock))
        })
        .await??;
        // This wait can be cancelled by the handover deadline. No detached
        // worker stays behind to acquire the lock or write a later receipt.
        while !exclusive(&lock, false)? {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let lock = Held::taken(lock);
        let debt: Debt = if path.try_exists()? {
            read_json(&path)?
        } else {
            let debt = Debt {
                paused_after: None,
                session: to.session.clone(),
                participant: to.participant,
                slug: to.slug.clone(),
                effective_participant: to.participant,
                state: "owed".into(),
                notice_message_id: None,
                delivered_at: None,
                associated_halt: None,
                decided: false,
                no_turn: None,
                on_authority: None,
            };
            write_json(&path, &debt, true)?;
            debt
        };
        ensure!(
            debt.session == to.session
                && debt.participant == to.participant
                && debt.slug == to.slug,
            "restart wake names a different recipient"
        );
        Ok(Self {
            _lock: lock,
            path,
            debt,
        })
    }

    pub(crate) fn save(&self) -> Result<()> {
        write_json(&self.path, &self.debt, false)
    }
}

/// Whether a session's standing halt is held for a restart (#190).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HaltLink {
    /// A restart's wake debt names this halt and is not settled: only the
    /// restart's own wake (or the halt's countdown) releases it.
    Held,
    /// No unsettled debt names it.
    Free,
    /// Someone holds the lock of a debt that may name it, and no other debt
    /// does: it cannot be told at this moment (feedback #275). It is no answer
    /// to decide on or to pass on as [`HaltLink::Held`]; look again.
    Busy,
    /// The link could not be checked; why.
    Unknown(String),
}

/// [`HaltLink::Busy`] as the error of a caller that cannot go on without the
/// answer.
#[derive(Debug)]
pub(crate) struct LinkBusy;

impl std::fmt::Display for LinkBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a restart's record for this session is in use at this moment; try again")
    }
}

impl std::error::Error for LinkBusy {}

/// Is `halt_id` — the session's standing halt — the `associated_halt` of a
/// restart wake debt that is not yet `delivered` or `dropped`? Read by a
/// watch's admission, so it never blocks: for each recipient of each restart
/// that is in `session`, it tries the debt's existing lock WITHOUT waiting and
/// reads the debt while holding it. One held by someone (a halt being linked
/// or replaced, the receipt worker, a Resume, another restart's snapshot) is
/// passed over, and is `Busy` when no other debt names the halt. Never creates
/// a lock or a debt. History it cannot attribute (a record or a request it
/// cannot read) is skipped; a debt of a recipient in this session that cannot
/// be read is `Unknown` — it may be the link that names this halt.
pub(crate) fn halt_awaits_restart(local: &Path, session: &str, halt_id: &str) -> HaltLink {
    let root = local.join("restarts");
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return HaltLink::Free,
        Err(e) => return HaltLink::Unknown(format!("restart history unreadable: {e}")),
    };
    let mut busy = false;
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => return HaltLink::Unknown(format!("restart history unreadable: {e}")),
        };
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else { continue };
        if !id.starts_with('r') || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let request = match Record::open(local, &id).and_then(|r| Ok((r.request()?, r))) {
            Ok(found) => found,
            Err(e) => {
                tracing::warn!(restart = %id, error = %e, "a restart record could not be read; skipped for the watch's halt check");
                continue;
            }
        };
        let (request, record) = request;
        for to in std::iter::once(&request.requested_by)
            .chain(request.also_wake.iter())
            .filter(|to| to.session == session)
        {
            let dir = record.dir.join("wake");
            let lock = match private_file(&dir.join(format!("{}.lock", to.participant)), false) {
                Ok(lock) => Some(lock),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return HaltLink::Unknown(format!("restart {id}: wake lock unreadable: {e}")),
            };
            let lock = match lock {
                Some(lock) => match exclusive(&lock, false) {
                    Ok(true) => Some(Held::taken(lock)),
                    Ok(false) => {
                        busy = true;
                        continue;
                    }
                    Err(e) => return HaltLink::Unknown(format!("restart {id}: wake lock failed: {e}")),
                },
                None => None,
            };
            let path = dir.join(format!("{}.json", to.participant));
            // Read while the lock is held (EYES, Apply note): a debt being
            // rewritten is never read half-way through its change.
            let debt: Debt = match read_json(&path) {
                Ok(debt) => debt,
                Err(e) if e.downcast_ref::<io::Error>().is_some_and(|e| e.kind() == io::ErrorKind::NotFound) => continue,
                Err(e) => return HaltLink::Unknown(format!("restart {id}: wake debt unreadable: {e}")),
            };
            drop(lock);
            if debt.associated_halt.as_deref() == Some(halt_id)
                && !matches!(debt.state.as_str(), "delivered" | "dropped")
            {
                return HaltLink::Held;
            }
        }
    }
    if busy {
        HaltLink::Busy
    } else {
        HaltLink::Free
    }
}

/// A replacement participant gets its own notice even if its starting
/// cursor was seeded past an earlier participant's pending notice.
/// What the requester is told beyond the outcome: after a fallback, that the
/// kept build (the one running before the request) runs, not the requested
/// commit, and whether its planner opened late or not at all; or that the
/// candidate settled the restart itself after its supervisor ended. Nothing
/// is added on time. The sentence after this one says where main was observed.
fn kept_build(outcome: &str, steps: &[super::record::Milestone], running: &str) -> String {
    let said = kept_build_only(outcome, steps, running);
    let restored = steps.iter().any(|s| s.step == "db-restored-by-choice");
    if restored && outcome.starts_with("old-") {
        return format!(
            "{said} Both databases were put back from the copies taken before the install, by a \
             person's choice (restore-copies); the files they replaced are kept in the restart record."
        );
    }
    said
}

fn kept_build_only(outcome: &str, steps: &[super::record::Milestone], running: &str) -> String {
    let kept = format!(" The kept build {running} runs");
    match outcome {
        "schemas-unexpected" => {
            let why: String = steps
                .iter()
                .rev()
                .find(|s| s.step == "schemas-unexpected")
                .map(|s| s.detail.chars().take(300).collect())
                .unwrap_or_default();
            format!(
                " The new build runs, but its databases are not at the schemas the change \
                 declared ({why}). Look at restart_status before working on."
            )
        }
        "old-window-passed" => format!("{kept}; the requested commit is not installed."),
        "old-ready-late" => format!(
            "{kept}; the requested commit is not installed. Its planner opened after the startup window."
        ),
        "candidate-serving-unsupervised" => " The new build runs and serves; its supervisor ended \
             before the startup window was observed, so the new build settled this restart itself."
            .to_owned(),
        "old-degraded" => {
            let why: String = steps
                .iter()
                .rev()
                .find(|s| s.step == "old-degraded")
                .map(|s| s.detail.chars().take(300).collect())
                .unwrap_or_default();
            format!(
                "{kept} without its planner ({why}): sessions work, native tasks do not. \
                 The requested commit is not installed."
            )
        }
        _ => String::new(),
    }
}

fn background_notice(requester: bool, steps: &[super::record::Milestone]) -> String {
    if !requester { return String::new(); }
    steps.iter()
        .filter(|s| matches!(s.step.as_str(), "background-survivor" | "background-unconfirmed"))
        .map(|s| format!(" {}", s.detail))
        .collect()
}

pub(crate) async fn post_once(
    storage: &crate::storage::Storage,
    record: &Record,
    to: &Recipient,
    effective: i64,
    outcome: &str,
    others: &[String],
) -> Result<i64> {
    let key = format!(
        "[System: restart {} wake {}/{}] ",
        record.id, to.participant, effective
    );
    let request = record.request()?;
    let steps = record.milestones()?;
    let main = steps
        .iter()
        .rev()
        .find(|s| s.step == "main-moved")
        .map(|s| s.detail.as_str())
        .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()));
    let source = if let Some(head) = main {
        format!("Main was observed at {head}.")
    } else if steps.iter().any(|s| s.step == "main-moving") {
        "The fast-forward was claimed. Its result is unconfirmed. Check main_now in restart_status."
            .into()
    } else {
        "Use restart_status for the current main head.".into()
    };
    let kept = kept_build(outcome, &steps, &request.running_build);
    // Why a build failed is the requester's alone: another woken session may
    // belong to another project.
    let failure = (*to == request.requested_by)
        .then(|| super::failure::of(record, &steps))
        .flatten()
        .map_or_else(String::new, |f| f.notice());
    // The sessions it asked to wake that got no turn, for the requester
    // (feedback #257).
    let others = if others.is_empty() {
        String::new()
    } else {
        format!(" No turn was dealt in: {}. send with deliver \"now\" wakes a session that may be woken.", others.join("; "))
    };
    // Claude Code resumes a conversation with the definitions it already
    // holds, until a compaction; bot-hq serves the new ones (feedback #259).
    let tools = if matches!(outcome, "window-passed" | "candidate-serving-unsupervised" | "schemas-unexpected") {
        " Definitions of bot-hq's tools you loaded before the restart may still be the old build's until your \
         context is compacted. New fields work all the same: bot-hq's CHANGELOG.md and \
         src/signaling/protocol.rs at this commit name them."
    } else {
        ""
    };
    let background = background_notice(*to == request.requested_by, &steps);
    let body = format!(
        "{key}Restart outcome {outcome} for commit {}.{kept} {source}{tools}{others}{failure}{background}",
        request.revision.commit
    );
    let mut tx = storage.pool().begin_with("BEGIN IMMEDIATE").await?;
    let existing="SELECT id FROM messages WHERE session_id=? AND participant_id IS NULL AND origin='system' AND kind='system_notice' AND substr(content,1,length(?))=? ORDER BY id LIMIT 1";
    let found: Option<i64> = sqlx::query_scalar(existing)
        .bind(&to.session)
        .bind(&key)
        .bind(&key)
        .fetch_optional(&mut *tx)
        .await?;
    let id=match found {
        Some(id)=>id,
        None=>sqlx::query("INSERT INTO messages(session_id,participant_id,origin,kind,content,envelope,author,created_at)
            SELECT ?,NULL,'system','system_notice',?,NULL,'user',? WHERE EXISTS(SELECT 1 FROM sessions WHERE id=? AND closed_at IS NULL AND archived=0)
            RETURNING id").bind(&to.session).bind(body).bind(crate::storage::now_utc()).bind(&to.session)
            .fetch_one(&mut *tx).await?.try_get("id")?,
    };
    tx.commit().await?;
    Ok(id)
}
use sqlx::Row as _;

pub(crate) async fn received(
    storage: &crate::storage::Storage,
    participant: i64,
    message: i64,
) -> Result<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM participant_deliveries WHERE participant_id=? AND message_id=? AND delivered_at IS NOT NULL AND withheld_reason IS NULL)")
        .bind(participant).bind(message).fetch_one(storage.pool()).await?)
}

#[cfg(test)]
mod lock_tests {
    use super::*;

    thread_local! {
        static FORK_COPY: std::cell::RefCell<Option<Option<File>>> = const { std::cell::RefCell::new(None) };
    }

    /// When a test asked for it: a copy of the next lock's descriptor, as a
    /// child forked while the lock is held has one until it execs.
    pub(super) fn keep_a_fork_copy(lock: &File) {
        FORK_COPY.with(|copy| {
            if let Some(slot @ None) = copy.borrow_mut().as_mut() {
                *slot = Some(lock.try_clone().unwrap());
            }
        });
    }

    fn ask_for_a_copy() {
        FORK_COPY.with(|copy| *copy.borrow_mut() = Some(None));
    }

    fn the_copy() -> File {
        FORK_COPY.with(|copy| copy.borrow_mut().take()).flatten().expect("no copy was taken")
    }

    /// While a child still holds a copy, a debt that was let go is free, both
    /// after a wake let it go and after a look at it did.
    #[tokio::test]
    async fn a_forked_copy_of_a_debts_lock_does_not_keep_it_locked() {
        let local = tempfile::tempdir().unwrap();
        let owner = crate::restart::record::Owner::take(local.path()).unwrap();
        let record = owner.schedule(&crate::restart::record::tests::request()).unwrap();
        let to = record.request().unwrap().requested_by;
        let look = || halt_awaits_restart(local.path(), &to.session, "a-halt");

        ask_for_a_copy();
        let debt = LockedDebt::get(&record, &to).await.unwrap();
        assert_eq!(look(), HaltLink::Busy, "the debt is locked");
        drop(debt);
        let child = the_copy();
        ask_for_a_copy();
        assert_eq!(look(), HaltLink::Free, "a copy kept the debt of a wake locked");
        drop(child);

        let child = the_copy();
        let path = record.dir.join("wake").join(format!("{}.lock", to.participant));
        let next = private_file(&path, false).unwrap();
        assert!(exclusive(&next, false).unwrap(), "a copy kept the debt locked after a look at it");
        drop(child);
    }

    /// A debt in use elsewhere is not read as a link and hides none in another
    /// debt, whichever of the two the look comes to first.
    #[tokio::test]
    async fn a_busy_debt_is_told_apart_from_a_linked_halt() {
        let local = tempfile::tempdir().unwrap();
        let owner = crate::restart::record::Owner::take(local.path()).unwrap();
        let request = crate::restart::record::tests::request();
        let (a, b) = (owner.schedule(&request).unwrap(), owner.schedule(&request).unwrap());
        let to = request.requested_by;
        let look = |halt: &str| halt_awaits_restart(local.path(), &to.session, halt);
        for (linked, busy) in [(&a, &b), (&b, &a)] {
            let mut debt = LockedDebt::get(linked, &to).await.unwrap();
            debt.debt.associated_halt = Some("the-halt".into());
            debt.save().unwrap();
            drop(debt);
            let mut held = LockedDebt::get(busy, &to).await.unwrap();
            held.debt.associated_halt = None;
            held.save().unwrap();
            assert_eq!(look("the-halt"), HaltLink::Held, "a busy debt hid the link");
            assert_eq!(look("another-halt"), HaltLink::Busy);
            drop(held);
            assert_eq!(look("the-halt"), HaltLink::Held);
            assert_eq!(look("another-halt"), HaltLink::Free);
        }
    }
}

#[cfg(test)]
mod kept_build_tests {
    use super::*;
    use crate::restart::record::Milestone;

    #[test]
    fn background_details_go_only_to_the_restart_requester() {
        let rows = ["background-survivor", "background-unconfirmed", "waiting-for-quiet"]
            .map(|s| Milestone { step: s.into(), at: String::new(), detail: s.into() });
        assert_eq!(background_notice(false, &rows), "");
        assert_eq!(background_notice(true, &rows), " background-survivor background-unconfirmed");
    }

    #[test]
    fn the_notice_says_whether_the_kept_build_was_late_or_runs_without_its_planner() {
        let step = |step: &str, detail: &str| Milestone {
            step: step.into(),
            at: "2026-12-03T03:00:00Z".into(),
            detail: detail.into(),
        };
        let kept = |outcome: &str, steps: &[Milestone]| kept_build(outcome, steps, "28cb14e");
        assert_eq!(kept("window-passed", &[]), "");
        // A fallback says in words that the old build runs, not the commit.
        let back = kept("old-window-passed", &[]);
        assert!(back.contains("The kept build 28cb14e runs"), "{back}");
        assert!(back.contains("not installed"), "{back}");
        let late = kept("old-ready-late", &[]);
        assert!(late.contains("The kept build 28cb14e runs"), "{late}");
        assert!(late.contains("opened after the startup window"));
        assert!(kept("candidate-serving-unsupervised", &[]).contains("settled this restart itself"));
        let slow = [step(
            "old-degraded",
            "the planner did not open within 300 s of the launch",
        )];
        let said = kept("old-degraded", &slow);
        assert!(said.contains("The kept build 28cb14e runs"), "{said}");
        assert!(said.contains("without its planner (the planner did not open within 300 s"));
        let failed = [step(
            "old-degraded",
            "the planner did not open: Unavailable(\"db\")",
        )];
        assert!(kept("old-degraded", &failed).contains("Unavailable"));
        let unexpected = [step(
            "schemas-unexpected",
            "live schemas are classic 119 planner 9, not classic 120 planner 9",
        )];
        let said = kept("schemas-unexpected", &unexpected);
        assert!(said.contains("not at the schemas the change declared (live schemas"), "{said}");
        let restored = [
            step("db-kept-for-decision", "database schemas differ from the kept build"),
            step("db-restored-by-choice", "classic a planner b"),
        ];
        let said = kept("old-window-passed", &restored);
        assert!(
            said.contains("not installed") && said.contains("Both databases were put back"),
            "{said}"
        );
        assert!(!kept("old-window-passed", &[]).contains("put back"));
    }
}
