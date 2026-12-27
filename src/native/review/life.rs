//! A review's life: accepted, prepared, dispatched to the worker daemon,
//! watched to its end, said through the outbox. Every state is written
//! before what it names is done, so a restart finds each review where it
//! stood ([`Reviews::recover`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use futures::future::BoxFuture;
use serde_json::{json, Value};

use super::{Manifest, Pinned, Prior, Refusal, Target, Validated};
use crate::native::codex::protocol::{self, TurnStatus};
use crate::native::codex::rpc::Failure;
use crate::native::codex::workers::{Daemon, Daemons};
use crate::native::db::{now, NativeDb};

/// A review's end, as it is said outside the area (`native_review_done`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoneSeen {
    pub project: String,
    pub review: i64,
    pub request_id: String,
    pub state: String,
    pub because: Option<String>,
    pub findings: Option<i64>,
}

/// Whoever is told of a review's end: answered with the journal row that holds it.
pub type Tell = Arc<dyn Fn(DoneSeen) -> BoxFuture<'static, Result<i64>> + Send + Sync>;

/// What a caller asks, once the model row is resolved.
#[derive(Debug, Clone)]
pub struct Request {
    pub project: String,
    pub request_id: String,
    pub requested_by: &'static str,
    pub target: Target,
    pub model_row: String,
    pub model: String,
    pub home: PathBuf,
    pub effort: Option<String>,
    pub prior_review_id: Option<i64>,
    pub deadline_secs: u32,
}

/// What `start` answers: the review, and whether this request had made it before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Accepted {
    pub review: i64,
    pub again: bool,
}

/// An accepted review as [`Reviews::accept`] hands it over: with the guard
/// that settles a new one ([`Reviews::settle`]) if it is dropped before
/// [`Reviews::dispatch`] takes it, whatever drops it (a caller cancelled
/// while the row was being written, or the answer never read).
pub struct Taken {
    pub review: i64,
    pub again: bool,
    settle: Settle,
}

impl std::fmt::Debug for Taken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Taken").field("review", &self.review).field("again", &self.again).finish()
    }
}

impl Taken {
    fn again(review: i64) -> Self {
        Self { review, again: true, settle: Settle { reviews: None, review } }
    }

    pub fn accepted(&self) -> Accepted {
        Accepted { review: self.review, again: self.again }
    }
}

pub struct Reviews {
    pub db: NativeDb,
    pub daemons: Arc<dyn Daemons>,
    /// `<native>/reviews`: one folder per review.
    pub root: PathBuf,
    /// How often a running review is looked at.
    pub every: Duration,
    pub tell: Option<Tell>,
}

pub(crate) const OPEN: &str = "state IN ('queued','preparing','dispatching','running','stopping')";

/// How long a stop is waited for before it is said to be unconfirmed (the review stays open).
const STOP_GRACE_SECS: i64 = 60;
/// How long after the deadline a review that cannot be looked at is ended.
const UNSEEN_GRACE_SECS: i64 = 300;

fn secs_since(at: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(at).map(|t| (chrono::Utc::now() - t.with_timezone(&chrono::Utc)).num_seconds()).unwrap_or(i64::MAX)
}

fn after(secs: u32) -> String {
    (chrono::Utc::now() + chrono::Duration::seconds(i64::from(secs))).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn tag_of(review: i64) -> String {
    format!("review:{review}")
}

#[derive(sqlx::FromRow, Debug, Clone)]
struct Row {
    id: i64,
    target: String,
    model: String,
    home: String,
    effort: Option<String>,
    state: String,
    snapshot_path: Option<String>,
    snapshot_sha256: Option<String>,
    daemon_generation: Option<String>,
    thread_id: Option<String>,
    turn_id: Option<String>,
    created_at: String,
    deadline_at: Option<String>,
    stop_asked_at: Option<String>,
    because: Option<String>,
}

/// Whether a review's thread was seen at rest ([`Reviews::quiet`]).
enum Rest {
    Quiet,
    NotYet(String),
}

/// Settles a review when dropped still armed: see [`Reviews::dispatch`].
struct Settle {
    reviews: Option<Arc<Reviews>>,
    review: i64,
}

impl Drop for Settle {
    fn drop(&mut self) {
        if let Some(reviews) = self.reviews.take() {
            reviews.settle(self.review);
        }
    }
}

impl Reviews {
    async fn row(&self, review: i64) -> Result<Row> {
        sqlx::query_as(
            "SELECT id, target, model, home, effort, state, snapshot_path, snapshot_sha256, daemon_generation, thread_id, turn_id, created_at, deadline_at, stop_asked_at, because
               FROM reviews WHERE id = ?",
        )
        .bind(review)
        .fetch_one(self.db.pool())
        .await
        .context("reading a review")
    }

    /// The prior review's findings, for a review that asks about them: the
    /// same project's, and completed.
    pub async fn prior(&self, project: &str, prior: Option<i64>) -> std::result::Result<Vec<Prior>, Refusal> {
        let Some(prior) = prior else { return Ok(vec![]) };
        let found: Option<(String, String, Option<String>)> = sqlx::query_as("SELECT project, state, findings FROM reviews WHERE id = ?")
            .bind(prior)
            .fetch_optional(self.db.pool())
            .await
            .map_err(|e| ("review_failed", format!("{e:#}")))?;
        match found {
            Some((of, state, Some(findings))) if of == project && state == "completed" => {
                let findings: Vec<super::Finding> = serde_json::from_str(&findings).map_err(|e| ("review_failed", format!("{e:#}")))?;
                Ok(findings
                    .into_iter()
                    .map(|f| Prior { id: f.id, priority: f.priority, title: f.title, path: f.path, side: f.side, line_start: f.line_start, line_end: f.line_end })
                    .collect())
            }
            _ => Err(("review_no_prior", format!("review {prior} is not a completed review of {project}"))),
        }
    }

    /// The review `request_id` made before in `project`, when it made one:
    /// answered again when `sha` is the request it was made for, refused
    /// when it asked for something else. Read before anything the request
    /// names is resolved again, so a retry answers the review it made even
    /// when a branch or a saved row it named is gone since.
    pub async fn known(&self, project: &str, request_id: &str, sha: &str) -> std::result::Result<Option<Accepted>, Refusal> {
        let found: Option<(i64, String)> = sqlx::query_as("SELECT id, request_sha256 FROM reviews WHERE project = ? AND request_id = ?")
            .bind(project)
            .bind(request_id)
            .fetch_optional(self.db.pool())
            .await
            .map_err(|e| ("review_failed", format!("{e:#}")))?;
        match found {
            None => Ok(None),
            Some((review, had)) if had == sha => Ok(Some(Accepted { review, again: true })),
            Some((review, _)) => Err(("request_id_reused", format!("request id {request_id} named review {review}, which asked for something else"))),
        }
    }

    /// Accept a request: the review it made before when this request id
    /// has one (the same request, or refused), else a new review, pinned
    /// now. Nothing is sent to a model here.
    ///
    /// A new row is written in a task of its own, which hands it back
    /// holding its settling guard: dropped with that answer, the guard
    /// settles the review, so a caller cancelled at any point after the
    /// write (the row committed and its id not yet read included) leaves no
    /// review queued until a restart.
    pub async fn accept(self: &Arc<Self>, request: &Request, pinned: &Pinned, sha: &str) -> std::result::Result<Taken, Refusal> {
        if let Some(found) = self.known(&request.project, &request.request_id, sha).await? {
            return Ok(Taken::again(found.review));
        }
        let (reviews, request, target, sha) = (Arc::clone(self), request.clone(), serde_json::to_string(pinned).unwrap_or_default(), sha.to_string());
        let written = tokio::spawn(async move {
            let inserted = sqlx::query(
                "INSERT INTO reviews (project, request_id, request_sha256, requested_by, target, model_row, model, home, effort, prior_review_id, state, deadline_secs, created_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'queued', ?, ?)",
            )
            .bind(&request.project)
            .bind(&request.request_id)
            .bind(&sha)
            .bind(request.requested_by)
            .bind(&target)
            .bind(&request.model_row)
            .bind(&request.model)
            .bind(request.home.to_string_lossy().as_ref())
            .bind(&request.effort)
            .bind(request.prior_review_id)
            .bind(i64::from(request.deadline_secs))
            .bind(now())
            .execute(reviews.db.pool())
            .await;
            match inserted {
                Ok(done) => {
                    let review = done.last_insert_rowid();
                    Ok(Taken { review, again: false, settle: Settle { reviews: Some(reviews), review } })
                }
                // A request with the same id that came in between.
                Err(e) if e.as_database_error().is_some_and(|d| d.is_unique_violation()) => reviews
                    .known(&request.project, &request.request_id, &sha)
                    .await?
                    .map(|found| Taken::again(found.review))
                    .ok_or_else(|| ("review_failed", "a request id was taken and then not found".into())),
                Err(e) => Err(("review_failed", format!("{e:#}"))),
            }
        });
        written.await.map_err(|e| ("review_failed", format!("{e:#}")))?
    }

    /// Prepare and dispatch an accepted review, in the caller's task (so the
    /// caller's word is asked again before the thread and before the turn),
    /// then watch it in a task of its own. A review that cannot go on is
    /// ended here, with why.
    ///
    /// It takes over [`Self::accept`]'s guard, so a review is settled ([`Self::settle`]) whatever becomes of
    /// this call: an error after acceptance, or a caller that is dropped
    /// part way (an `app_control` call cancelled), leaves no review stranded
    /// until a restart.
    pub async fn dispatch(self: &Arc<Self>, taken: Taken, repo: &Path, prior: &[Prior]) -> Result<()> {
        let Taken { review, again, mut settle } = taken;
        if again {
            return Ok(());
        }
        let sent = self.send(review, repo, prior).await;
        if sent.is_ok() {
            settle.reviews = None;
        }
        sent
    }

    /// Settle a review whose dispatch did not finish: one that was not sent
    /// ends `interrupted` (its snapshot kept); one with a thread is watched,
    /// its turn found by its tag (never sent again); one that ended is left.
    pub fn settle(self: &Arc<Self>, review: i64) {
        let reviews = Arc::clone(self);
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        runtime.spawn(async move {
            let state: Result<String> = sqlx::query_scalar("SELECT state FROM reviews WHERE id = ?").bind(review).fetch_one(reviews.db.pool()).await.map_err(Into::into);
            match state.as_deref() {
                Ok("queued" | "preparing") => {
                    if let Err(e) = reviews.end(review, "interrupted", Some("dispatch_lost"), Some("the call that was sending the review ended before it was sent"), None, None).await {
                        tracing::warn!(review, "a review whose dispatch ended could not be settled: {e:#}");
                    }
                }
                Ok("dispatching" | "running" | "stopping") => reviews.watch(review),
                Ok(_) => {}
                Err(e) => tracing::warn!(review, "a review whose dispatch ended could not be read: {e:#}"),
            }
        });
    }

    async fn send(self: &Arc<Self>, review: i64, repo: &Path, prior: &[Prior]) -> Result<()> {
        let row = self.row(review).await?;
        if row.state != "queued" {
            return Ok(());
        }
        let pinned: Pinned = serde_json::from_str(&row.target).context("a review's pins")?;
        self.set(review, "preparing").await?;
        let dir = self.root.join(review.to_string());
        crate::native::db::private_dir(&self.root)?;
        let (repo_owned, pinned_owned, dir_owned) = (repo.to_path_buf(), pinned.clone(), dir.clone());
        let made = tokio::task::spawn_blocking(move || -> std::result::Result<(Manifest, String), Refusal> {
            let manifest = super::snapshot(&repo_owned, &pinned_owned, &dir_owned)?;
            #[cfg(unix)]
            super::seal(&dir_owned).map_err(|e| ("review_snapshot_failed", format!("{e:#}")))?;
            let print = super::fingerprint(&dir_owned).map_err(|e| ("review_snapshot_failed", format!("{e:#}")))?;
            Ok((manifest, print))
        })
        .await?;
        let (manifest, print) = match made {
            Ok(made) => made,
            Err((code, text)) => return self.end(review, "failed", Some(code), Some(&text), None, None).await,
        };
        let dir = dir.canonicalize()?;
        sqlx::query("UPDATE reviews SET snapshot_path = ?, snapshot_sha256 = ? WHERE id = ?")
            .bind(dir.to_string_lossy().as_ref())
            .bind(&print)
            .bind(review)
            .execute(self.db.pool())
            .await?;
        if let Err(no) = crate::native::asked::still().await {
            return self.end(review, "cancelled", Some("no_longer_asked"), Some(&format!("{no:#}")), None, None).await;
        }
        let conn = match self.daemons.ready(Path::new(&row.home), &dir).await {
            Ok(conn) => conn,
            Err((code, text)) => return self.end(review, "failed", Some(code), Some(&text), None, None).await,
        };
        let generation = match conn.generation_now() {
            Ok(generation) => generation,
            Err((code, text)) => return self.end(review, "failed", Some(code), Some(&text), None, None).await,
        };
        if let Err(no) = crate::native::asked::still().await {
            return self.end(review, "cancelled", Some("no_longer_asked"), Some(&format!("{no:#}")), None, None).await;
        }
        let started = match conn.call().call("thread/start", protocol::thread_start(&dir, &row.model)).await {
            Ok(started) => started,
            Err(e) => return self.end(review, "failed", Some("thread_failed"), Some(&e.to_string()), None, None).await,
        };
        let thread = match crate::native::codex::daemon::check_thread(&started, &dir) {
            Ok(thread) => thread,
            Err((code, text)) => {
                if let Some(id) = started.pointer("/thread/id").and_then(Value::as_str) {
                    let _ = conn.call().call("thread/archive", json!({"threadId": id})).await;
                }
                return self.end(review, "failed", Some(code), Some(&text), None, None).await;
            }
        };
        let deadline = after(row_deadline(&self.db, review).await?);
        sqlx::query("UPDATE reviews SET state = 'dispatching', thread_id = ?, daemon_generation = ?, dispatched_at = ?, deadline_at = ? WHERE id = ? AND state = 'preparing'")
            .bind(&thread)
            .bind(&generation)
            .bind(now())
            .bind(deadline)
            .bind(review)
            .execute(self.db.pool())
            .await?;
        if let Err(no) = crate::native::asked::still().await {
            let _ = conn.call().call("thread/archive", json!({"threadId": thread})).await;
            return self.end(review, "cancelled", Some("no_longer_asked"), Some(&format!("{no:#}")), None, None).await;
        }
        let mut params = protocol::turn_start(&thread, &super::prompt(&pinned, &manifest, prior), &tag_of(review), row.effort.as_deref());
        params["outputSchema"] = super::output_schema();
        match conn.call().call("turn/start", params).await {
            Ok(answer) => match protocol::started_turn(&answer) {
                Ok(turn) => {
                    sqlx::query("UPDATE reviews SET state = 'running', turn_id = ? WHERE id = ? AND state = 'dispatching'").bind(&turn).bind(review).execute(self.db.pool()).await?;
                }
                // Taken, by an answer that does not say which turn: the watch finds it by its tag.
                Err(e) => tracing::warn!(review, "a review's turn was answered without its id: {e:#}"),
            },
            // Sent, and not known to have been taken: the watch finds the turn by its tag, or ends the review.
            Err(e) if e.outcome_unknown() => tracing::warn!(review, "a review's turn may or may not have been taken: {e}"),
            Err(e) => {
                let _ = conn.call().call("thread/archive", json!({"threadId": thread})).await;
                return self.end(review, "failed", Some("turn_failed"), Some(&e.to_string()), None, None).await;
            }
        }
        self.watch(review);
        Ok(())
    }

    /// Watch a review to its end in a task of its own.
    pub fn watch(self: &Arc<Self>, review: i64) {
        let reviews = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                match reviews.look(review).await {
                    Ok(true) => break,
                    Ok(false) => {}
                    Err(e) => tracing::warn!(review, "a review could not be looked at: {e:#}"),
                }
                tokio::time::sleep(reviews.every).await;
            }
        });
    }

    /// Look at a review once; `true` when it has ended.
    pub async fn look(&self, review: i64) -> Result<bool> {
        let row = self.row(review).await?;
        if !["dispatching", "running", "stopping"].contains(&row.state.as_str()) {
            return Ok(!["queued", "preparing"].contains(&row.state.as_str()));
        }
        let unseen_too_long = row.deadline_at.as_deref().is_some_and(|at| secs_since(at) > UNSEEN_GRACE_SECS);
        let conn = match self.daemons.open_conn(Path::new(&row.home), false).await {
            Ok(conn) => conn,
            Err((code, text)) if matches!(code, "daemon_down" | "daemon_replaced") => {
                self.end(review, "interrupted", Some("daemon_lost"), Some(&text), None, None).await?;
                return Ok(true);
            }
            Err((code, text)) => {
                if unseen_too_long {
                    self.end(review, "interrupted", Some("unobservable"), Some(&format!("{code}: {text}")), None, None).await?;
                    return Ok(true);
                }
                anyhow::bail!("{code}: {text}");
            }
        };
        match conn.generation_now() {
            Ok(now) if Some(&now) == row.daemon_generation.as_ref() => {}
            Ok(now) => {
                let text = format!("the worker daemon is {now}, not {} the review ran on", row.daemon_generation.as_deref().unwrap_or("?"));
                self.end(review, "interrupted", Some("daemon_lost"), Some(&text), None, None).await?;
                return Ok(true);
            }
            Err((_, text)) => {
                self.end(review, "interrupted", Some("daemon_lost"), Some(&text), None, None).await?;
                return Ok(true);
            }
        }
        let thread = row.thread_id.clone().context("a dispatched review with no thread")?;
        let page = match conn.call().call("thread/turns/list", protocol::turns_list(&thread, None)).await {
            Ok(page) => page,
            // The daemon has no turn of the thread on record yet.
            Err(Failure::Rpc { error, .. }) if error.code == -32601 => json!({"data": []}),
            Err(e) => {
                if unseen_too_long {
                    self.end(review, "interrupted", Some("unobservable"), Some(&e.to_string()), None, None).await?;
                    return Ok(true);
                }
                return Err(e.into());
            }
        };
        let (turns, _) = protocol::read_turns(&page)?;
        let tag = tag_of(review);
        let turn = match &row.turn_id {
            Some(id) => turns.iter().find(|t| &t.id == id),
            None => turns.iter().find(|t| t.client_id.as_deref() == Some(tag.as_str())),
        };
        let late = row.deadline_at.as_deref().is_some_and(|at| secs_since(at) >= 0);
        let Some(turn) = turn else {
            // A turn on record that the listing does not show: stopped by its recorded id at the
            // deadline, and past the deadline's grace ended unobserved (its folder kept, never
            // delivered, its thread not archived on the assumption that it stopped).
            if let Some(recorded) = row.turn_id.as_deref() {
                if !late {
                    return Ok(false);
                }
                if unseen_too_long {
                    self.end(review, "interrupted", Some("unobservable"), Some(&format!("turn {recorded} was not listed by the daemon past the deadline")), None, None).await?;
                    return Ok(true);
                }
                self.stop_for_deadline(&row).await?;
                if let Err(e) = conn.call().call("turn/interrupt", protocol::turn_interrupt(&thread, recorded)).await {
                    tracing::warn!(review, "a late review's turn could not be asked to stop: {e}");
                }
                if let Rest::NotYet(why) = self.quiet(&conn, &row, &thread, &turns).await {
                    self.unquiet(&row, &why).await?;
                }
                return Ok(false);
            }
            // Never taken: after a minute with nothing of it on the thread, it is not coming.
            if secs_since(&row.created_at) > 60 {
                if let Rest::NotYet(why) = self.quiet(&conn, &row, &thread, &turns).await {
                    self.unquiet(&row, &why).await?;
                    return Ok(false);
                }
                self.end_on(&conn, &row, "interrupted", Some("not_admitted"), Some("the daemon has no turn of this review"), None, None).await?;
                return Ok(true);
            }
            return Ok(false);
        };
        if row.turn_id.is_none() {
            sqlx::query("UPDATE reviews SET state = 'running', turn_id = ? WHERE id = ? AND state = 'dispatching'").bind(&turn.id).bind(review).execute(self.db.pool()).await?;
        }
        if turn.status == TurnStatus::InProgress {
            if row.state == "stopping" || late {
                // Asked at every look, and so again after a restart: the exact turn to stop, and
                // every command the thread lists to end. A stop not seen is said, never assumed.
                if late {
                    self.stop_for_deadline(&row).await?;
                }
                if let Rest::NotYet(why) = self.quiet(&conn, &row, &thread, &turns).await {
                    self.unquiet(&row, &why).await?;
                }
            }
            return Ok(false);
        }
        // The turn is over. Nothing of the review may still be at work (a background command
        // could still change its folder) before the folder is read, judged or removed.
        if let Rest::NotYet(why) = self.quiet(&conn, &row, &thread, &turns).await {
            self.unquiet(&row, &why).await?;
            return Ok(false);
        }
        // A turn that was at work when the deadline stopped it is timed out, whatever it ended
        // as since: an answer that came after the stop is kept to read, never judged or delivered.
        let stopped_for_deadline = row.because.as_deref().is_some_and(|because| because.starts_with("deadline"));
        match turn.status {
            TurnStatus::InProgress => Ok(false),
            _ if stopped_for_deadline => {
                let raw = protocol::agent_text(&page, &turn.id).map(|raw| super::bounded(&raw));
                self.end_on(&conn, &row, "timed_out", Some("deadline"), turn.error.as_deref(), None, raw.as_deref()).await?;
                Ok(true)
            }
            TurnStatus::Failed => {
                self.end_on(&conn, &row, "failed", Some("turn_failed"), turn.error.as_deref(), None, None).await?;
                Ok(true)
            }
            TurnStatus::Interrupted => {
                self.end_on(&conn, &row, "interrupted", Some("turn_interrupted"), turn.error.as_deref(), None, None).await?;
                Ok(true)
            }
            TurnStatus::Completed => {
                let raw = protocol::agent_text(&page, &turn.id).unwrap_or_default();
                let kept = super::bounded(&raw);
                let dir = row.snapshot_path.clone().map(PathBuf::from);
                let print = match &dir {
                    Some(dir) => {
                        let dir = dir.clone();
                        tokio::task::spawn_blocking(move || super::fingerprint(&dir)).await?.ok()
                    }
                    None => None,
                };
                if print.is_none() || print != row.snapshot_sha256 {
                    self.end_on(&conn, &row, "snapshot_altered", Some("snapshot_altered"), Some("the review's folder changed while it ran: its answer is kept to read and is never delivered"), None, Some(&kept)).await?;
                    return Ok(true);
                }
                let manifest: Manifest = match &dir {
                    Some(dir) => serde_json::from_slice(&std::fs::read(dir.join("input/manifest.json"))?)?,
                    None => Manifest::default(),
                };
                let prior = self.prior_of(review).await?;
                match super::validate(review, &raw, &manifest, &prior) {
                    Ok(valid) => self.end_on(&conn, &row, "completed", None, None, Some(&valid), Some(&kept)).await?,
                    Err(why) => self.end_on(&conn, &row, "invalid_output", Some("invalid_output"), Some(&why), None, Some(&kept)).await?,
                }
                Ok(true)
            }
        }
    }

    /// Bring the review's thread to rest, as far as this look can: every
    /// turn of it that is not over is asked to stop by its exact id, every
    /// command its background list shows is ended, and the list, read to its
    /// end, is then empty. Only that is [`Rest::Quiet`].
    async fn quiet(&self, conn: &Arc<dyn Daemon>, row: &Row, thread: &str, turns: &[protocol::Turn]) -> Rest {
        for open in turns.iter().filter(|t| t.status.ended().is_none()) {
            if let Err(e) = conn.call().call("turn/interrupt", protocol::turn_interrupt(thread, &open.id)).await {
                tracing::warn!(review = row.id, "a review's turn could not be asked to stop: {e}");
            }
        }
        let listed = match self.terminals(conn, row, thread).await {
            Ok(listed) => listed,
            Err(why) => return Rest::NotYet(why),
        };
        for process in &listed {
            if let Err(e) = conn.call().call("thread/backgroundTerminals/terminate", protocol::terminal_terminate(thread, process)).await {
                tracing::warn!(review = row.id, "a review's command could not be ended: {e}");
            }
        }
        if let Some(open) = turns.iter().find(|t| t.status.ended().is_none()) {
            return Rest::NotYet(format!("turn {} is still at work", open.id));
        }
        if listed.is_empty() {
            return Rest::Quiet;
        }
        match self.terminals(conn, row, thread).await {
            Ok(left) if left.is_empty() => Rest::Quiet,
            Ok(left) => Rest::NotYet(format!("{} background command(s) of the review are still listed", left.len())),
            Err(why) => Rest::NotYet(why),
        }
    }

    /// Every background command the review's thread lists, read to the end
    /// of the list. A thread the daemon let go of is taken up again in the
    /// review's own folder (in the worker's posture) to have its list read.
    async fn terminals(&self, conn: &Arc<dyn Daemon>, row: &Row, thread: &str) -> std::result::Result<Vec<String>, String> {
        let (mut all, mut cursor, mut resumed) = (Vec::new(), None::<String>, false);
        for _ in 0..protocol::MAX_PAGES {
            match conn.call().call("thread/backgroundTerminals/list", protocol::terminals_list(thread, cursor.as_deref())).await {
                Ok(page) => {
                    let (listed, next) = protocol::read_terminals(&page).map_err(|e| format!("{e:#}"))?;
                    all.extend(listed.into_iter().map(|t| t.process_id));
                    match next {
                        None => return Ok(all),
                        Some(next) => cursor = Some(next),
                    }
                }
                Err(Failure::Rpc { error, .. }) if protocol::not_loaded(&error) && !resumed => {
                    let dir = row.snapshot_path.as_deref().ok_or("the thread is not loaded, and the review has no folder to take it up again in")?;
                    let answer = conn.call().call("thread/resume", protocol::thread_resume(thread, Path::new(dir))).await.map_err(|e| format!("the thread could not be taken up again to list its commands: {e}"))?;
                    match crate::native::codex::daemon::check_thread(&answer, Path::new(dir)) {
                        Ok(named) if named == thread => {}
                        Ok(named) => return Err(format!("taking up {thread} again answered for {named}")),
                        Err((_, text)) => return Err(text),
                    }
                    (all, cursor, resumed) = (Vec::new(), None, true);
                }
                Err(e) => return Err(format!("the review's commands could not be listed: {e}")),
            }
        }
        Err("the review's command list did not end".into())
    }

    /// The deadline passed with the turn at work (or unseen): the review is
    /// `stopping` for that reason (`because: deadline`), once, kept through
    /// every later look and a restart.
    async fn stop_for_deadline(&self, row: &Row) -> Result<()> {
        sqlx::query(
            "UPDATE reviews SET state = 'stopping', stop_asked_at = COALESCE(stop_asked_at, ?), because = COALESCE(because, 'deadline')
              WHERE id = ? AND state IN ('dispatching','running','stopping')",
        )
        .bind(now())
        .bind(row.id)
        .execute(self.db.pool())
        .await?;
        Ok(())
    }

    /// A review whose thread is not yet at rest stays open, `stopping`, and
    /// is looked at again; past [`STOP_GRACE_SECS`] it says so
    /// (`stop_unconfirmed`, with why) and stays open: its folder is neither
    /// read nor removed, and its thread is not archived, on the assumption.
    async fn unquiet(&self, row: &Row, why: &str) -> Result<()> {
        let asked = row.stop_asked_at.clone().unwrap_or_else(now);
        let unconfirmed = secs_since(&asked) > STOP_GRACE_SECS;
        sqlx::query(
            "UPDATE reviews SET state = 'stopping', stop_asked_at = COALESCE(stop_asked_at, ?),
                    because = CASE WHEN NOT ? THEN because WHEN because LIKE 'deadline%' THEN 'deadline_stop_unconfirmed' ELSE 'stop_unconfirmed' END,
                    error = CASE WHEN ? THEN ? ELSE error END
              WHERE id = ? AND state IN ('dispatching','running','stopping')",
        )
        .bind(&asked)
        .bind(unconfirmed)
        .bind(unconfirmed)
        .bind(super::bounded(why))
        .bind(row.id)
        .execute(self.db.pool())
        .await?;
        Ok(())
    }

    async fn prior_of(&self, review: i64) -> Result<Vec<Prior>> {
        let (project, prior): (String, Option<i64>) = sqlx::query_as("SELECT project, prior_review_id FROM reviews WHERE id = ?").bind(review).fetch_one(self.db.pool()).await?;
        self.prior(&project, prior).await.map_err(|(code, text)| anyhow::anyhow!("{code}: {text}"))
    }

    async fn set(&self, review: i64, state: &str) -> Result<()> {
        sqlx::query(&format!("UPDATE reviews SET state = ? WHERE id = ? AND {OPEN}")).bind(state).bind(review).execute(self.db.pool()).await?;
        Ok(())
    }

    /// End a review on its daemon: the thread archived, then the ending written.
    #[allow(clippy::too_many_arguments)]
    async fn end_on(&self, conn: &Arc<dyn Daemon>, row: &Row, state: &str, because: Option<&str>, error: Option<&str>, valid: Option<&Validated>, raw: Option<&str>) -> Result<()> {
        if let Some(thread) = &row.thread_id {
            if let Err(e) = conn.call().call("thread/archive", json!({"threadId": thread})).await {
                tracing::warn!(review = row.id, "a review's thread could not be archived: {e}");
            }
        }
        self.end(row.id, state, because, error, valid, raw).await
    }

    /// Write a review's ending and its outbox row in one change, then say it.
    /// The snapshot goes with an answer that was read (completed or not
    /// valid); it stays with every other ending, to be looked at.
    pub async fn end(&self, review: i64, state: &str, because: Option<&str>, error: Option<&str>, valid: Option<&Validated>, raw: Option<&str>) -> Result<()> {
        let mut tx = self.db.begin_writing().await?;
        let ended = sqlx::query(&format!(
            "UPDATE reviews SET state = ?, because = ?, error = ?, ended_at = ?, summary = ?, coverage = ?, findings = ?, prior_findings = ?, cut = ?, raw = ?
              WHERE id = ? AND {OPEN}"
        ))
        .bind(state)
        .bind(because)
        .bind(error.map(super::bounded))
        .bind(now())
        .bind(valid.map(|v| v.summary.clone()))
        .bind(valid.map(|v| v.coverage.clone()))
        .bind(valid.map(|v| serde_json::to_string(&v.findings).unwrap_or_default()))
        .bind(valid.map(|v| serde_json::to_string(&v.prior_findings).unwrap_or_default()))
        .bind(valid.is_some_and(|v| v.cut))
        .bind(raw)
        .bind(review)
        .execute(&mut *tx)
        .await?;
        if ended.rows_affected() == 1 {
            sqlx::query("INSERT INTO review_outbox (review_id, state, created_at) VALUES (?, ?, ?)").bind(review).bind(state).bind(now()).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        if ended.rows_affected() == 1 && matches!(state, "completed" | "invalid_output") {
            let dir: Option<String> = sqlx::query_scalar("SELECT snapshot_path FROM reviews WHERE id = ?").bind(review).fetch_one(self.db.pool()).await?;
            if let Some(dir) = dir.map(PathBuf::from) {
                let removed = tokio::task::spawn_blocking(move || -> Result<()> {
                    #[cfg(unix)]
                    super::unseal(&dir)?;
                    std::fs::remove_dir_all(&dir)?;
                    Ok(())
                })
                .await?;
                match removed {
                    Ok(()) => {
                        sqlx::query("UPDATE reviews SET snapshot_path = NULL WHERE id = ?").bind(review).execute(self.db.pool()).await?;
                    }
                    Err(e) => tracing::warn!(review, "a review's snapshot could not be removed: {e:#}"),
                }
            }
        }
        self.say().await;
        Ok(())
    }

    /// Say every ending the journal has not acknowledged, oldest first.
    pub async fn say(&self) {
        let Some(tell) = &self.tell else { return };
        say_with(&self.db, tell).await;
    }

    /// After a restart: what had not started is ended (its snapshot kept),
    /// what was dispatched is watched again, and what was never said is said.
    pub async fn recover(self: &Arc<Self>) -> Result<()> {
        let open: Vec<(i64, String)> = sqlx::query_as(&format!("SELECT id, state FROM reviews WHERE {OPEN} ORDER BY id")).fetch_all(self.db.pool()).await?;
        for (review, state) in open {
            if matches!(state.as_str(), "queued" | "preparing") {
                self.end(review, "interrupted", Some("not_started"), Some("bot-hq stopped before the review was sent"), None, None).await?;
            } else {
                self.watch(review);
            }
        }
        self.say().await;
        Ok(())
    }

    /// Wait up to `ms` for a review to end.
    pub async fn wait(&self, review: i64, ms: u64) -> Result<()> {
        let until = tokio::time::Instant::now() + Duration::from_millis(ms);
        loop {
            let ended: bool = sqlx::query_scalar("SELECT ended_at IS NOT NULL FROM reviews WHERE id = ?").bind(review).fetch_one(self.db.pool()).await?;
            if ended || tokio::time::Instant::now() >= until {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(250).min(until - tokio::time::Instant::now())).await;
        }
    }
}

async fn row_deadline(db: &NativeDb, review: i64) -> Result<u32> {
    let secs: i64 = sqlx::query_scalar("SELECT deadline_secs FROM reviews WHERE id = ?").bind(review).fetch_one(db.pool()).await?;
    Ok(u32::try_from(secs).unwrap_or(super::DEFAULT_DEADLINE_SECS))
}

/// Say every unacknowledged ending through `tell`, and acknowledge each with its journal row.
pub async fn say_with(db: &NativeDb, tell: &Tell) {
    type Open = (i64, String, String, String, Option<String>, Option<String>);
    let open: std::result::Result<Vec<Open>, _> = sqlx::query_as(
        "SELECT r.id, r.project, r.request_id, o.state, r.because, r.findings FROM review_outbox o JOIN reviews r ON r.id = o.review_id
          WHERE o.acknowledged_at IS NULL ORDER BY o.review_id",
    )
    .fetch_all(db.pool())
    .await;
    for (review, project, request_id, state, because, findings) in open.unwrap_or_else(|e| {
        tracing::warn!("the reviews' outbox could not be read: {e:#}");
        vec![]
    }) {
        let findings = findings.and_then(|f| serde_json::from_str::<Vec<Value>>(&f).ok()).map(|f| f.len() as i64);
        match tell(DoneSeen { project, review, request_id, state, because, findings }).await {
            Ok(journal) => {
                let acked = sqlx::query("UPDATE review_outbox SET journal_id = ?, acknowledged_at = ? WHERE review_id = ? AND acknowledged_at IS NULL")
                    .bind(journal)
                    .bind(now())
                    .bind(review)
                    .execute(db.pool())
                    .await;
                if let Err(e) = acked {
                    tracing::warn!(review, "a review's ending was journaled and not acknowledged; the replay finds it covered: {e:#}");
                }
            }
            Err(e) => tracing::warn!(review, "a review's ending could not be journaled; it is said again at the next look: {e:#}"),
        }
    }
}
