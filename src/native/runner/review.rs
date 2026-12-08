//! Review on call, as the runner offers it: a review asked of a saved Codex
//! row on the project's committed work ([`crate::native::review`]), read, and
//! delivered to a run as a follow-up.
use super::*;

use crate::native::review::life::{Accepted, Request, Reviews, Tell};
use crate::native::review::{self, Target};

/// What a caller asks a review for, before its model row is resolved.
#[derive(Debug, Clone)]
pub struct ReviewAsk {
    pub request_id: String,
    pub target: Target,
    pub model_id: String,
    pub effort: Option<String>,
    pub prior_review_id: Option<i64>,
    pub deadline_secs: Option<u32>,
}

impl Runner {
    /// Who is told of a review's end. Set once, before the first review.
    pub fn tell_reviews_with(&self, tell: Tell) {
        let _ = self.review_tell.set(tell);
    }

    /// The reviews, when this runner has the worker homes' daemons to run them on.
    pub fn reviews(&self) -> Option<Arc<Reviews>> {
        let codex = self.codex.clone()?;
        Some(Arc::clone(self.reviews.get_or_init(|| {
            Arc::new(Reviews { db: self.db.clone(), daemons: codex, root: self.places.native_dir.join("reviews"), every: Duration::from_secs(5), tell: self.review_tell.get().cloned() })
        })))
    }

    /// After a restart: see [`Reviews::recover`].
    pub async fn recover_reviews(&self) {
        if let Some(reviews) = self.reviews() {
            if let Err(e) = reviews.recover().await {
                tracing::warn!("the reviews could not be taken up again: {e:#}");
            }
        }
    }

    /// Accept a review and send it (in this call, so whoever asked is asked
    /// again before the thread and before the turn). The same request id
    /// again answers the review it made, as it stands, and sends nothing.
    pub async fn review_start(&self, project: &str, ask: ReviewAsk, by: Actor) -> Result<std::result::Result<Accepted, review::Refusal>> {
        let Some(reviews) = self.reviews() else {
            return Ok(Err(("review_unavailable", "this app holds no Codex worker daemons to review with (a Codex reviewer runs on macOS only)".into())));
        };
        let deadline = ask.deadline_secs.unwrap_or(review::DEFAULT_DEADLINE_SECS);
        if !(review::MIN_DEADLINE_SECS..=review::MAX_DEADLINE_SECS).contains(&deadline) {
            return Ok(Err(("review_bad_deadline", format!("`deadline_secs` is {}..={}", review::MIN_DEADLINE_SECS, review::MAX_DEADLINE_SECS))));
        }
        let selection = crate::native::claude_cli::TaskSelection { model: None, effort: ask.effort.clone(), model_id: Some(ask.model_id.clone()) };
        if let Err(why) = selection.validate() {
            return Ok(Err(("review_bad_model", why)));
        }
        let chosen = match Chosen::resolve(self.models.as_ref(), &selection).await {
            Ok(chosen) => chosen,
            Err(refused) => return Ok(Err(refused)),
        };
        let (Some("codex"), Some(home), Some(model)) = (chosen.runtime.as_deref(), chosen.account_dir.clone(), chosen.model.clone()) else {
            return Ok(Err(("review_not_codex", format!("`{}` is not a saved Codex row: a review runs on a Codex worker home", ask.model_id))));
        };
        let repo = checkout::dest_under(&self.places.native_dir, project)?;
        if !repo.join(".git").is_dir() {
            return Ok(Err(("review_no_clone", format!("{project} has no native clone yet: a review reads the project's committed work there"))));
        }
        let pinned = match review::pin(&self.db, &repo, project, &ask.target).await {
            Ok(pinned) => pinned,
            Err(refused) => return Ok(Err(refused)),
        };
        let prior = match reviews.prior(project, ask.prior_review_id).await {
            Ok(prior) => prior,
            Err(refused) => return Ok(Err(refused)),
        };
        let sha = review::request_sha256(project, &ask.target, &ask.model_id, chosen.effort.as_deref(), ask.prior_review_id, deadline);
        let request = Request {
            project: project.to_string(),
            request_id: ask.request_id,
            requested_by: by.word(),
            target: ask.target,
            model_row: ask.model_id,
            model,
            home: PathBuf::from(home),
            effort: chosen.effort,
            prior_review_id: ask.prior_review_id,
            deadline_secs: deadline,
        };
        let accepted = match reviews.accept(&request, &pinned, &sha).await {
            Ok(accepted) => accepted,
            Err(refused) => return Ok(Err(refused)),
        };
        if !accepted.again {
            reviews.dispatch(accepted.review, &repo, &prior).await?;
        }
        Ok(Ok(accepted))
    }

    /// Wait up to `ms` for a review to end.
    pub async fn review_wait(&self, review: i64, ms: u64) -> Result<()> {
        match self.reviews() {
            Some(reviews) => reviews.wait(review, ms).await,
            None => Ok(()),
        }
    }

    /// A review of `project` as it stands, for a reader.
    pub async fn review_read(&self, project: &str, review: i64) -> Result<Option<serde_json::Value>> {
        type Read = (
            i64, String, String, String, String, Option<String>, Option<i64>, String, Option<String>, i64,
            Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>,
        );
        type Ended = (Option<String>, Option<String>, Option<String>, Option<String>, i64, Option<String>, Option<String>, Option<i64>, Option<i64>, Option<String>, Option<String>);
        let found: Option<Read> = sqlx::query_as(
            "SELECT id, request_id, requested_by, target, model, effort, prior_review_id, state, because, deadline_secs, snapshot_path, thread_id, turn_id, created_at, deadline_at, ended_at
               FROM reviews WHERE id = ? AND project = ?",
        )
        .bind(review)
        .bind(project)
        .fetch_optional(self.db.pool())
        .await?;
        let Some((id, request_id, requested_by, target, model, effort, prior, state, because, deadline_secs, snapshot, thread, turn, created_at, deadline_at, ended_at)) = found else {
            return Ok(None);
        };
        let (summary, coverage, findings, prior_findings, cut, raw, error, delivered_task, delivered_run, delivered_at, delivery_tag): Ended = sqlx::query_as(
            "SELECT summary, coverage, findings, prior_findings, cut, raw, error, delivered_task, delivered_run, delivered_at, delivery_follow_up FROM reviews WHERE id = ?",
        )
        .bind(review)
        .fetch_one(self.db.pool())
        .await?;
        let parse = |text: Option<String>| text.and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
        let pinned = parse(Some(target)).unwrap_or(serde_json::Value::Null);
        Ok(Some(json!({
            "review": id,
            "project": project,
            "request_id": request_id,
            "requested_by": requested_by,
            "target": pinned["target"],
            "pinned": {"base": pinned["base"], "head": pinned["head"], "focus": pinned["focus"]},
            "reviewer": {"model": model, "effort": effort},
            "prior_review_id": prior,
            "state": state,
            "because": because,
            "error": error,
            "deadline_secs": deadline_secs,
            "created_at": created_at,
            "deadline_at": deadline_at,
            "ended_at": ended_at,
            "thread_id": thread,
            "turn_id": turn,
            "snapshot_kept": snapshot,
            "summary": summary,
            "coverage": coverage,
            "findings": parse(findings),
            "findings_cut": cut != 0,
            "prior_findings": parse(prior_findings),
            "raw": if state == "completed" { None } else { raw },
            "delivered": delivered_at.as_ref().map(|at| json!({"task": delivered_task, "run": delivered_run, "at": at, "follow_up": delivery_tag})),
            "authority": review::NO_AUTHORITY,
        })))
    }

    /// Deliver a completed review's findings to a run of a task of the same
    /// project, as a follow-up written for that run. Once: a review that was
    /// delivered answers where it went.
    pub async fn review_deliver(&self, project: &str, review: i64, task: i64, run: i64, by: Actor) -> Result<std::result::Result<(String, Report), review::Refusal>> {
        let found: Option<(String, Option<String>, Option<String>, Option<String>, String)> =
            sqlx::query_as("SELECT state, findings, delivered_at, delivery_follow_up, target FROM reviews WHERE id = ? AND project = ?").bind(review).bind(project).fetch_optional(self.db.pool()).await?;
        let Some((state, findings, delivered, tag, target)) = found else {
            return Ok(Err(("review_unknown", format!("there is no review {review} of {project}"))));
        };
        if let Some(at) = delivered {
            return Ok(Err(("review_delivered", format!("review {review} was delivered at {at} as follow-up {}", tag.unwrap_or_default()))));
        }
        if state != "completed" {
            return Ok(Err(("review_not_completed", format!("review {review} is {state}: only a completed review with its findings checked is delivered"))));
        }
        let findings: Vec<review::Finding> = serde_json::from_str(findings.as_deref().unwrap_or("[]"))?;
        if findings.is_empty() {
            return Ok(Err(("review_no_findings", format!("review {review} found nothing to deliver"))));
        }
        let of: Option<(String, Option<String>)> = sqlx::query_as("SELECT t.project, r.ended_at FROM runs r JOIN tasks t ON t.id = r.task_id WHERE r.id = ? AND r.task_id = ?").bind(run).bind(task).fetch_optional(self.db.pool()).await?;
        match of {
            Some((of, _)) if of == project => {}
            _ => return Ok(Err(("review_no_run", format!("run {run} is not a run of task {task} of {project}")))),
        }
        let pinned: review::Pinned = serde_json::from_str(&target)?;
        let text = delivery_text(review, &pinned, &findings);
        let (tag, report) = self.follow_up_of(task, Some(run), &text, by).await?;
        sqlx::query("UPDATE reviews SET delivered_task = ?, delivered_run = ?, delivered_by = ?, delivered_at = ?, delivery_follow_up = ? WHERE id = ? AND delivered_at IS NULL")
            .bind(task)
            .bind(run)
            .bind(by.word())
            .bind(now())
            .bind(&tag)
            .bind(review)
            .execute(self.db.pool())
            .await?;
        Ok(Ok((tag, report)))
    }
}

/// The follow-up a review is delivered as: its findings, each with its
/// place, bounded to what a follow-up may hold.
pub fn delivery_text(review: i64, pinned: &review::Pinned, findings: &[review::Finding]) -> String {
    let what = match &pinned.base {
        Some(base) => format!("{}..{}", &base[..base.len().min(12)], &pinned.head[..pinned.head.len().min(12)]),
        None => format!("{} at {}", pinned.focus.as_deref().unwrap_or("the tree"), &pinned.head[..pinned.head.len().min(12)]),
    };
    let mut text = format!(
        "Review R{review} of {what} found {} issue(s). {} Check each against the code; fix what is real, and say in your report which you fixed and which you dispute, and why.\n",
        findings.len(),
        review::NO_AUTHORITY
    );
    let most = crate::native::followups::MAX_TEXT_BYTES - 200;
    for (n, f) in findings.iter().enumerate() {
        let place = if f.anchored { String::new() } else { " (outside the change)".to_string() };
        let clip = |text: &str| -> String {
            let end = crate::text::floor_char_boundary(text, 2_000);
            if end < text.len() { format!("{}…", &text[..end]) } else { text.to_string() }
        };
        let one = format!("\n{} [{}] {} — {} ({} side) lines {}–{}{place}\nImpact: {}\nEvidence: {}\n", f.id, f.priority, clip(&f.title), f.path, f.side, f.line_start, f.line_end, clip(&f.impact), clip(&f.evidence));
        if text.len() + one.len() > most {
            text.push_str(&format!("\n[{} more finding(s) not shown here: read review R{review}]\n", findings.len() - n));
            break;
        }
        text.push_str(&one);
    }
    text
}
