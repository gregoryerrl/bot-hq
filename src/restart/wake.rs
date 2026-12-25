//! One durable wake obligation per named recipient. It survives a crash
//! between posting the notice, summoning the participant, and seeing delivery.
use super::record::{exclusive, private_file, read_json, write_json, Recipient, Record};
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
}

pub(crate) struct LockedDebt {
    _lock: File,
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
    /// The link could not be checked; why.
    Unknown(String),
}

/// Is `halt_id` — the session's standing halt — the `associated_halt` of a
/// restart wake debt that is not yet `delivered` or `dropped`? Read by a
/// watch's admission, so it never blocks: for each recipient of each restart
/// that is in `session`, it tries the debt's existing lock WITHOUT waiting —
/// held by someone (a halt being linked or replaced, the receipt worker) is
/// `Held` — and reads the debt while holding it. Never creates a lock or a
/// debt. History it cannot attribute (a record or a request it cannot read)
/// is skipped; a debt of a recipient in this session that cannot be read is
/// `Unknown` — it may be the link that names this halt.
pub(crate) fn halt_awaits_restart(local: &Path, session: &str, halt_id: &str) -> HaltLink {
    let root = local.join("restarts");
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return HaltLink::Free,
        Err(e) => return HaltLink::Unknown(format!("restart history unreadable: {e}")),
    };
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
            if let Some(lock) = &lock {
                match exclusive(lock, false) {
                    Ok(true) => {}
                    Ok(false) => return HaltLink::Held,
                    Err(e) => return HaltLink::Unknown(format!("restart {id}: wake lock failed: {e}")),
                }
            }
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
    HaltLink::Free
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
    let body = format!(
        "{key}Restart outcome {outcome} for commit {}.{kept} {source}{tools}{others}{failure}",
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
mod kept_build_tests {
    use super::*;
    use crate::restart::record::Milestone;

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
