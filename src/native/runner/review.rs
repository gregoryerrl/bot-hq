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
    /// again answers the review it made, as it stands, and sends nothing:
    /// that is looked up first, before the model row, the clone or the refs
    /// are resolved again, so a retry finds its review even when one of
    /// them is gone since.
    pub async fn review_start(&self, project: &str, ask: ReviewAsk, by: Actor) -> Result<std::result::Result<Accepted, review::Refusal>> {
        let Some(reviews) = self.reviews() else {
            return Ok(Err(("review_unavailable", "this app holds no Codex worker daemons to review with (a Codex reviewer runs on macOS only)".into())));
        };
        let deadline = ask.deadline_secs.unwrap_or(review::DEFAULT_DEADLINE_SECS);
        if !(review::MIN_DEADLINE_SECS..=review::MAX_DEADLINE_SECS).contains(&deadline) {
            return Ok(Err(("review_bad_deadline", format!("`deadline_secs` is {}..={}", review::MIN_DEADLINE_SECS, review::MAX_DEADLINE_SECS))));
        }
        // The request as the caller gave it: its effort as asked, not as a saved row resolves it.
        let sha = review::request_sha256(project, &ask.target, &ask.model_id, ask.effort.as_deref(), ask.prior_review_id, deadline);
        match reviews.known(project, &ask.request_id, &sha).await {
            Ok(Some(found)) => return Ok(Ok(found)),
            Ok(None) => {}
            Err(refused) => return Ok(Err(refused)),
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
        let native_dir = self.places.native_dir.clone();
        let repo = checkout::dest_under(&native_dir, project)?;
        let owned = {
            let (native_dir, repo) = (native_dir.clone(), repo.clone());
            tokio::task::spawn_blocking(move || review::own_clone(&native_dir, &repo)).await?
        };
        if let Err(refused) = owned {
            return Ok(Err(refused));
        }
        // A commit only the project's own checkout has is brought into the clone first.
        let user = self.project(project).await?.map(|known| known.user_repo);
        let settled = match review::bring::settle(&self.checkouts, &repo, user.as_deref(), &ask.target).await {
            Ok(settled) => settled,
            Err(refused) => return Ok(Err(refused)),
        };
        let mut pinned = match review::pin(&self.db, &repo, project, &settled).await {
            Ok(pinned) => pinned,
            Err(refused) => return Ok(Err(refused)),
        };
        // Kept as it was asked; the pins beside it say which commits it named.
        pinned.target = ask.target.clone();
        let prior = match reviews.prior(project, ask.prior_review_id).await {
            Ok(prior) => prior,
            Err(refused) => return Ok(Err(refused)),
        };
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
        let taken = match reviews.accept(&request, &pinned, &sha).await {
            Ok(taken) => taken,
            Err(refused) => return Ok(Err(refused)),
        };
        // The accepted review carries its settling guard into the dispatch.
        let accepted = taken.accepted();
        reviews.dispatch(taken, &repo, &prior).await?;
        Ok(Ok(accepted))
    }

    /// Wait up to `ms` for a review to end.
    pub async fn review_wait(&self, review: i64, ms: u64) -> Result<()> {
        match self.reviews() {
            Some(reviews) => reviews.wait(review, ms).await,
            None => Ok(()),
        }
    }

    /// Whether `review` is a review of `project`.
    pub async fn review_of(&self, project: &str, review: i64) -> Result<bool> {
        let found: Option<i64> = sqlx::query_scalar("SELECT id FROM reviews WHERE id = ? AND project = ?").bind(review).bind(project).fetch_optional(self.db.pool()).await?;
        Ok(found.is_some())
    }

    /// A review of `project` as it stands, for a reader, one bounded page
    /// at a time: the findings and then the answers about a prior review's
    /// findings, from `page.offset` on, as many as fit in
    /// [`READ_PAGE_BYTES`] (one at least); the raw answer kept for a review
    /// that did not complete, [`RAW_PAGE_BYTES`] from `page.raw_offset`.
    /// `next_offset` and `next_raw_offset` say where the rest begins. A
    /// review that has not ended is only how it stands: what it was asked its
    /// caller knows, and the rest is not there yet.
    pub async fn review_read(&self, project: &str, review: i64, page: ReviewPage) -> Result<Option<serde_json::Value>> {
        type Read = (
            i64, String, String, String, String, Option<String>, Option<i64>, String, Option<String>, i64,
            Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>,
        );
        type Ended = (Option<String>, Option<String>, Option<String>, Option<String>, i64, Option<String>, Option<String>, Option<i64>, Option<i64>, Option<String>, Option<String>, Option<String>);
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
        let (summary, coverage, findings, prior_findings, cut, raw, error, delivered_task, delivered_run, delivered_at, delivery_tag, fingerprint): Ended = sqlx::query_as(
            "SELECT summary, coverage, findings, prior_findings, cut, raw, error, delivered_task, delivered_run, delivered_at, delivery_follow_up, snapshot_sha256 FROM reviews WHERE id = ?",
        )
        .bind(review)
        .fetch_one(self.db.pool())
        .await?;
        if ended_at.is_none() {
            let mut open = json!({"review": id, "project": project, "request_id": request_id, "state": state, "created_at": created_at, "deadline_at": deadline_at});
            // A stop that could not be confirmed says so while the review is open.
            for (name, said) in [("because", because), ("error", error)] {
                if let Some(said) = said {
                    open[name] = json!(said);
                }
            }
            return Ok(Some(open));
        }
        let parse = |text: Option<String>| text.and_then(|t| serde_json::from_str::<Vec<serde_json::Value>>(&t).ok());
        let pinned: serde_json::Value = serde_json::from_str(&target).unwrap_or(serde_json::Value::Null);
        let (findings, prior_findings) = (parse(findings), parse(prior_findings));
        let (found_count, prior_count) = (findings.as_ref().map_or(0, Vec::len), prior_findings.as_ref().map_or(0, Vec::len));
        // One sequence to page: the findings, then the answers about the prior review's.
        let all: Vec<&serde_json::Value> = findings.iter().flatten().chain(prior_findings.iter().flatten()).collect();
        let (mut shown, mut used, mut at) = (Vec::new(), 0usize, page.offset.min(all.len()));
        while at < all.len() {
            let size = all[at].to_string().len();
            if !shown.is_empty() && used + size > READ_PAGE_BYTES {
                break;
            }
            shown.push((at, all[at].clone()));
            used += size;
            at += 1;
        }
        let page_findings: Vec<_> = shown.iter().filter(|(n, _)| *n < found_count).map(|(_, f)| f.clone()).collect();
        let page_prior: Vec<_> = shown.iter().filter(|(n, _)| *n >= found_count).map(|(_, f)| f.clone()).collect();
        let raw = if state == "completed" { None } else { raw };
        let raw_bytes = raw.as_ref().map_or(0, String::len);
        let raw_page = raw.as_deref().map(|raw| {
            let from = crate::text::floor_char_boundary(raw, page.raw_offset.min(raw.len()));
            let to = crate::text::floor_char_boundary(raw, (from + RAW_PAGE_BYTES).min(raw.len()));
            (from, to, raw[from..to].to_string())
        });
        Ok(Some(json!({
            "review": id,
            "project": project,
            "request_id": request_id,
            "requested_by": requested_by,
            "target": pinned["target"],
            "pinned": {
                "base": pinned["base"], "head": pinned["head"], "focus": pinned["focus"],
                "base_tree": pinned["base_tree"], "head_tree": pinned["head_tree"], "patch_sha256": pinned["patch_sha256"],
            },
            "snapshot_sha256": fingerprint,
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
            "findings_total": findings.as_ref().map(Vec::len),
            "prior_findings_total": prior_findings.as_ref().map(Vec::len),
            "offset": page.offset,
            "findings": findings.as_ref().map(|_| page_findings),
            "prior_findings": prior_findings.as_ref().map(|_| page_prior),
            "next_offset": (at < found_count + prior_count).then_some(at),
            "findings_cut": cut != 0,
            "raw": raw_page.as_ref().map(|(_, _, text)| text.clone()),
            "raw_bytes": raw.as_ref().map(|_| raw_bytes),
            "raw_offset": raw_page.as_ref().map(|(from, _, _)| *from),
            "next_raw_offset": raw_page.as_ref().and_then(|(_, to, _)| (*to < raw_bytes).then_some(*to)),
            "delivered": delivered_at.as_ref().map(|at| json!({"task": delivered_task, "run": delivered_run, "at": at, "follow_up": delivery_tag})),
            "authority": review::NO_AUTHORITY,
        })))
    }

    /// Deliver a completed review's findings to a run of a task of the same
    /// project, as a follow-up written for that run. Once: under the task's
    /// turn, for its live run only, the delivery is claimed and the
    /// follow-up queued in one change (both or neither), and only then sent
    /// on. A review that was delivered answers where it went.
    pub async fn review_deliver(&self, project: &str, review: i64, task: i64, run: i64, by: Actor) -> Result<std::result::Result<(String, Report), review::Refusal>> {
        let found: Option<(String, Option<String>, Option<String>, Option<String>, String)> =
            sqlx::query_as("SELECT state, findings, delivered_at, delivery_follow_up, target FROM reviews WHERE id = ? AND project = ?").bind(review).bind(project).fetch_optional(self.db.pool()).await?;
        let Some((state, findings, delivered, tag, target)) = found else {
            return Ok(Err(("review_unknown", format!("there is no review {review} of {project}"))));
        };
        let delivered_already = |at: String, tag: Option<String>| ("review_delivered", format!("review {review} was delivered at {at} as follow-up {}", tag.unwrap_or_default()));
        if let Some(at) = delivered {
            return Ok(Err(delivered_already(at, tag)));
        }
        if state != "completed" {
            return Ok(Err(("review_not_completed", format!("review {review} is {state}: only a completed review with its findings checked is delivered"))));
        }
        let findings: Vec<review::Finding> = serde_json::from_str(findings.as_deref().unwrap_or("[]"))?;
        if findings.is_empty() {
            return Ok(Err(("review_no_findings", format!("review {review} found nothing to deliver"))));
        }
        let of: Option<String> = sqlx::query_scalar("SELECT t.project FROM runs r JOIN tasks t ON t.id = r.task_id WHERE r.id = ? AND r.task_id = ?").bind(run).bind(task).fetch_optional(self.db.pool()).await?;
        if of.as_deref() != Some(project) {
            return Ok(Err(("review_no_run", format!("run {run} is not a run of task {task} of {project}"))));
        }
        let pinned: review::Pinned = serde_json::from_str(&target)?;
        // The reviewer's words, whoever delivers them: never the user's own
        // typing, so redacted even when the user sends them (#217 Part B).
        let text = crate::meeting::external::clip_chars(&delivery_text(review, &pinned, &findings), usize::MAX);
        let _one = self.one_at_a_time(task).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        // A Codex run has no Claude Code session: its thread is its own, and messages go to it.
        let live = self.live_run(task).await?.filter(|live| live.session.is_some() || live.codex);
        match live {
            Some(live) if live.id == run => {}
            Some(live) => return Ok(Err(("review_run_not_live", format!("run {run} is not task {task}'s run now (run {} is); nothing was delivered", live.id)))),
            None => return Ok(Err(("review_run_not_live", format!("task {task} has no session to send a follow-up to; nothing was delivered")))),
        }
        let mut change = self.db.begin_writing().await?;
        let tag = FollowUps::enqueue_within(&mut change, run, &text, by.sender()).await?;
        let claimed = sqlx::query("UPDATE reviews SET delivered_task = ?, delivered_run = ?, delivered_by = ?, delivered_at = ?, delivery_follow_up = ? WHERE id = ? AND state = 'completed' AND delivered_at IS NULL")
            .bind(task)
            .bind(run)
            .bind(by.word())
            .bind(now())
            .bind(&tag)
            .bind(review)
            .execute(&mut *change)
            .await?;
        if claimed.rows_affected() != 1 {
            drop(change);
            let (at, tag): (Option<String>, Option<String>) = sqlx::query_as("SELECT delivered_at, delivery_follow_up FROM reviews WHERE id = ?").bind(review).fetch_one(self.db.pool()).await?;
            return Ok(Err(delivered_already(at.unwrap_or_default(), tag)));
        }
        change.commit().await?;
        let report = self.pump_saved(task, run, &tag).await;
        Ok(Ok((tag, report)))
    }
}

/// How much of the findings a read gives at once (one at least).
pub const READ_PAGE_BYTES: usize = 24 * 1024;
/// How much of a raw answer a read gives at once.
pub const RAW_PAGE_BYTES: usize = 16 * 1024;

/// Where a read of a review begins: see [`Runner::review_read`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ReviewPage {
    pub offset: usize,
    pub raw_offset: usize,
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
