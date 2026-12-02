//! Starts that wait for room: an explicit start of the user's or a
//! controller's (the planner's Start, the task tools' `task_start`:
//! `WhenBusy::Wait`)
//! that found its project at its limit or its checkout taken. Its rows are
//! `start_requests`, made by the one schema step `db.rs` names for them
//! (`UPGRADE_3_TO_4`).
//!
//! **What may wait.** Only a new start request that the runner turned away
//! for room: the project at its limit (`at_capacity`), another task's session
//! in the checkout itself (`checkout_in_use`), the checkout's setup open
//! (`checkout_setup_open`), or earlier requests of the project that still
//! wait (`queued_behind`). Nothing else ever becomes a request: no operation
//! that failed earlier, no task because it is agreed, no start that was
//! refused for any other reason.
//!
//! **States.** `pending` → `claimed` → `settled`, or `claimed` →
//! `uncertain` → `settled`; `pending` → `cancelled`; `pending` → `settled`
//! (no claim: the request went stale, or was superseded).
//!
//! - `pending`: nothing was launched for it. It can be cancelled by
//!   whoever has the user's powers (the user, a controller), and by another
//!   asker only when that asker asked for it. It waits
//!   for as long as it takes, across any downtime of the app: neither its
//!   age nor any number of looks that could not be made ends it.
//! - `claimed`: taken, in the one change that also wrote its start
//!   operation (`claim_op`), inside the project's activation turn and the
//!   task's own, after everything a start checks was checked again. What
//!   happens next is that operation's: it is settled as any start is. A
//!   claim is spent once: whatever comes of it, the request is never
//!   launched again. It cannot be cancelled: cancelling would not undo a
//!   launch that may be under way.
//! - `uncertain`: its operation's outcome is not known. It is not repeated;
//!   it follows the operation when the runner settles that (by the run's
//!   name in Claude Code's list, or the user's "give it up").
//! - `settled`: over. `outcome` is `started`, `not_started` (its claim's
//!   operation failed: nothing runs), `superseded` (never claimed: the task
//!   got a run otherwise), or `stale` (never claimed: the task's status,
//!   hold or problem, its project or the project's checkout changed, or its
//!   brief cannot be launched from; the code says which).
//! - `cancelled`: over before any claim; `cancelled_by` says by whom.
//!
//! **Fair and paced.** In a project the oldest pending request goes first,
//! and no newer one is claimed while an older one waits (the claim's own
//! statement asks). Room is project-wide, so a request that is not first
//! waits for nothing the first does not wait for; whatever is wrong with one
//! task alone settles that request and lets the next one up. What is bounded
//! is how often and how much is looked at, never how long a request waits:
//! one look per project per round, at its first request, and that one only
//! when due; after a look that finds no room, or that could not be made, the
//! next comes after a pause that doubles from [`FIRST_PAUSE`] to
//! [`LONGEST_PAUSE`]. Something that may have made room (a new limit, a stop,
//! a removal, a giving up) brings its project's next look forward
//! ([`nudge`]). Projects do not wait for each other.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use serde::Serialize;
use specta::Type;
use sqlx::Row;

use crate::native::db::{now, NativeDb};
use crate::native::runner::Actor;

/// The first pause before a waiting request is looked at again.
pub const FIRST_PAUSE: Duration = Duration::from_secs(5);
/// The longest pause between two looks at a waiting request.
pub const LONGEST_PAUSE: Duration = Duration::from_secs(30);
/// The most requests of one task its page shows: the newest.
pub const SHOWN: i64 = 20;

/// The condition, on a request named `o`, that it holds its project's line:
/// it waits. Whatever it waits for, a look that could not be made included:
/// such a fault is not known to be its own task's alone (the list, the
/// database, the project's files), so it keeps its place, and the line
/// keeps its order. Its reason is on view, and it can be cancelled.
pub(crate) const IN_LINE: &str = "o.state = 'pending'";

/// The codes a start turned away for room is refused with, and so the only
/// reasons a request waits for.
pub const ROOM: [&str; 4] = ["at_capacity", "checkout_in_use", "checkout_setup_open", "queued_behind"];

/// What sets a stop going that bot-hq makes by itself to make room for a
/// project's first waiting start (`Runner::make_room`): the `trigger` in its
/// operation's payload. Such a stop is a `stop` of the request's asker, and
/// its payload names the request (`request`), its task (`for_task`,
/// `for_number`) and its asker (`asked_by`); `sending_at` is written just
/// before the stop is sent.
pub const MAKE_ROOM: &str = "make_room";

/// The condition, on an operation named `x`, that it is a stop to make room.
/// A payload is whatever its writer wrote: only JSON that names the trigger
/// counts.
pub(crate) const IS_ROOM_STOP: &str = "x.kind = 'stop' AND CASE WHEN json_valid(x.payload) THEN json_extract(x.payload, '$.trigger') END = 'make_room'";

/// A stop that bot-hq made to make room for a start request, as the request
/// is shown with it: the stop's own operation, on the history of the task
/// whose session it was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct RoomStopView {
    /// The stop's operation.
    pub op: i64,
    /// The task whose session was to be stopped, and its number.
    pub task: i64,
    pub number: i64,
    pub run: Option<i64>,
    /// The operation's state: `running`, `succeeded` (stopped, and seen
    /// with no process; or, as `no_process_later`, seen with no process by
    /// a later look that cannot tell what ended it), `unknown` (whether the
    /// session was stopped is not known), or `failed`: nothing was sent
    /// (`not_attempted`, `not_run`),
    /// or the user gave it up (`released`: their word, and no proof of
    /// whether the session was stopped; the outcome keeps what the stop had
    /// come to before).
    pub state: String,
    pub outcome: Option<String>,
    /// Whether the stop was about to be sent: written just before it was.
    /// An operation that is under way without it has sent nothing.
    pub sending: bool,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

/// The stops made to make room for the requests in `views`, put on each,
/// the oldest first. Read in the caller's reading, so the requests and their
/// stops are of one moment.
pub(crate) async fn with_room_stops(read: &mut sqlx::SqliteConnection, views: &mut [StartRequestView]) -> Result<()> {
    if views.is_empty() {
        return Ok(());
    }
    let wanted = vec!["?"; views.len()].join(", ");
    let request = "CAST(CASE WHEN json_valid(x.payload) THEN json_extract(x.payload, '$.request') END AS INTEGER)";
    let sql = format!(
        "SELECT x.id, x.task_id, t.number, x.run_id, x.state, x.outcome, x.started_at, x.finished_at, {request} AS request,
                (CASE WHEN json_valid(x.payload) THEN json_extract(x.payload, '$.sending_at') END) IS NOT NULL AS sending
           FROM ops x JOIN tasks t ON t.id = x.task_id
          WHERE {IS_ROOM_STOP} AND {request} IN ({wanted})
          ORDER BY x.id"
    );
    let mut query = sqlx::query(&sql);
    for view in views.iter() {
        query = query.bind(view.id);
    }
    for row in query.fetch_all(&mut *read).await? {
        let request: i64 = row.try_get("request")?;
        let stop = RoomStopView {
            op: row.try_get("id")?,
            task: row.try_get("task_id")?,
            number: row.try_get("number")?,
            run: row.try_get("run_id")?,
            state: row.try_get("state")?,
            outcome: row.try_get("outcome")?,
            sending: row.try_get("sending")?,
            started_at: row.try_get("started_at")?,
            finished_at: row.try_get("finished_at")?,
        };
        if let Some(view) = views.iter_mut().find(|view| view.id == request) {
            view.room_stops.push(stop);
        }
    }
    Ok(())
}

/// A start request, as the screens and the task tools show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct StartRequestView {
    pub id: i64,
    pub task: i64,
    /// `user` or `driver`: who asked for the start.
    pub by: String,
    /// `pending`, `claimed`, `uncertain`, `settled` or `cancelled`.
    pub state: String,
    /// What the start asked for: the model and effort, `null` for none.
    pub model: Option<String>,
    pub effort: Option<String>,
    /// While it waits: why (`at_capacity`, `checkout_in_use`,
    /// `checkout_setup_open`, `queued_behind`, or a check that could not be
    /// made), in a code and in words.
    pub waits_because: Option<String>,
    pub wait_text: Option<String>,
    /// How many times it was looked at again.
    pub checks: i64,
    /// When it is looked at next, while it waits.
    pub next_check_at: Option<String>,
    /// The operation that was refused for room when it was asked for.
    pub request_op: Option<i64>,
    /// The start operation of its claim.
    pub claim_op: Option<i64>,
    /// Once it is over: `started`, `not_started`, `superseded` or `stale`.
    pub outcome: Option<String>,
    pub outcome_text: Option<String>,
    pub cancelled_by: Option<String>,
    pub created_at: String,
    pub claimed_at: Option<String>,
    pub ended_at: Option<String>,
    /// The stops bot-hq made by itself to make room for it, the oldest
    /// first, with what each came to. A stop stands whatever became of the
    /// request: a cancel that came after it was written down does not undo
    /// it.
    pub room_stops: Vec<RoomStopView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
}

/// The columns [`view_of`] reads, of `start_requests` named `r`.
pub(crate) const COLUMNS: &str = "r.id, r.task_id, r.requested_by, r.state, r.selection, r.waits_because, r.wait_text, r.checks, r.next_check_at, r.request_op, r.claim_op, r.outcome, r.outcome_text, r.cancelled_by, r.created_at, r.claimed_at, r.ended_at";

pub(crate) fn view_of(row: &sqlx::sqlite::SqliteRow) -> Result<StartRequestView> {
    let selection: String = row.try_get("selection")?;
    let selection: serde_json::Value = serde_json::from_str(&selection).unwrap_or_default();
    let field = |name: &str| selection.get(name).and_then(|value| value.as_str()).map(str::to_string);
    let state: String = row.try_get("state")?;
    let pending = state == "pending";
    Ok(StartRequestView {
        id: row.try_get("id")?,
        task: row.try_get("task_id")?,
        by: row.try_get("requested_by")?,
        model_id: field("model_id"),
        model: field("model"),
        effort: field("effort"),
        waits_because: row.try_get::<Option<String>, _>("waits_because")?.filter(|_| pending),
        wait_text: row.try_get::<Option<String>, _>("wait_text")?.filter(|_| pending),
        checks: row.try_get("checks")?,
        next_check_at: row.try_get::<Option<String>, _>("next_check_at")?.filter(|_| pending),
        request_op: row.try_get("request_op")?,
        claim_op: row.try_get("claim_op")?,
        outcome: row.try_get("outcome")?,
        outcome_text: row.try_get("outcome_text")?,
        cancelled_by: row.try_get("cancelled_by")?,
        created_at: row.try_get("created_at")?,
        claimed_at: row.try_get("claimed_at")?,
        ended_at: row.try_get("ended_at")?,
        state,
        // Read beside it, by whoever reads the request: see [`with_room_stops`].
        room_stops: Vec::new(),
    })
}

/// A time as the database stores it, `after` from now.
pub(crate) fn at(after: Duration) -> String {
    let after = chrono::Duration::from_std(after).unwrap_or(chrono::Duration::zero());
    (chrono::Utc::now() + after).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// The pause after a request's `checks`-th look.
pub fn pause_after(checks: i64) -> Duration {
    let doubled = FIRST_PAUSE.saturating_mul(1u32 << checks.clamp(0, 16) as u32);
    doubled.min(LONGEST_PAUSE)
}

/// The task's open request (`pending`, `claimed` or `uncertain`): its id
/// and state.
pub(crate) async fn open_of<'e>(within: impl sqlx::SqliteExecutor<'e>, task: i64) -> Result<Option<(i64, String)>> {
    Ok(sqlx::query_as("SELECT id, state FROM start_requests WHERE task_id = ? AND state IN ('pending','claimed','uncertain')").bind(task).fetch_optional(within).await?)
}

/// How many requests of the project wait, other than the task's own.
pub(crate) async fn waiting_before<'e>(within: impl sqlx::SqliteExecutor<'e>, project: &str, task: i64) -> Result<i64> {
    Ok(sqlx::query_scalar(&format!("SELECT COUNT(*) FROM start_requests o WHERE o.project = ? AND {IN_LINE} AND o.task_id != ?")).bind(project).bind(task).fetch_one(within).await?)
}

/// What was asked of a waiting request, as the runner reads it when its
/// turn comes.
#[derive(Debug, Clone)]
pub(crate) struct Waiting {
    pub id: i64,
    pub project: String,
    pub task: i64,
    pub by: Actor,
    /// `None`: what it asked for cannot be read, so it cannot be launched as
    /// it was asked.
    pub selection: Option<crate::native::claude_cli::TaskSelection>,
    pub chosen: Option<crate::native::models::Chosen>,
    pub checkout_path: String,
    pub state: String,
}

pub(crate) async fn waiting<'e>(within: impl sqlx::SqliteExecutor<'e>, id: i64) -> Result<Option<Waiting>> {
    let row = sqlx::query("SELECT id, project, task_id, requested_by, selection, checkout_path, state FROM start_requests WHERE id = ?")
        .bind(id)
        .fetch_optional(within)
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let by: String = row.try_get("requested_by")?;
    let selection: String = row.try_get("selection")?;
    #[derive(serde::Deserialize)]
    struct Saved {
        #[serde(flatten)]
        selection: crate::native::claude_cli::TaskSelection,
        chosen: Option<crate::native::models::Chosen>,
    }
    let saved = serde_json::from_str::<Saved>(&selection).ok().filter(|saved| {
        saved.selection.model_id.as_ref() == saved.chosen.as_ref().and_then(|chosen| chosen.row.as_ref())
    });
    let (selection, chosen) = saved.map(|s| (Some(s.selection), s.chosen)).unwrap_or_default();
    Ok(Some(Waiting {
        id: row.try_get("id")?,
        project: row.try_get("project")?,
        task: row.try_get("task_id")?,
        by: if by == "driver" { Actor::Driver } else { Actor::User },
        // A selection that cannot be read is no selection: nothing is launched with settings that were not asked for.
        selection,
        chosen,
        checkout_path: row.try_get("checkout_path")?,
        state: row.try_get("state")?,
    }))
}

/// A pending request still waits: why, and when it is looked at next. A
/// `fault` is a look that could not be made (`faults` counts them in a row,
/// for whoever looks at the request; a look that was made clears it). Faults
/// end nothing: the request stays pending, and only the pace of its looks
/// grows, to [`LONGEST_PAUSE`] at most.
pub(crate) async fn still_waits(db: &NativeDb, id: i64, code: &str, text: &str, fault: bool) -> Result<bool> {
    let mut tx = db.begin_writing().await?;
    let row: Option<(i64, i64)> = sqlx::query_as("SELECT checks, faults FROM start_requests WHERE id = ? AND state = 'pending'").bind(id).fetch_optional(&mut *tx).await?;
    let Some((checks, faults)) = row else {
        return Ok(false);
    };
    let faults = if fault { faults + 1 } else { 0 };
    sqlx::query("UPDATE start_requests SET waits_because = ?, wait_text = ?, checks = ?, faults = ?, next_check_at = ? WHERE id = ? AND state = 'pending'")
        .bind(code)
        .bind(text)
        .bind(checks + 1)
        .bind(faults)
        .bind(at(pause_after(checks + 1)))
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

async fn settle_pending_within(tx: &mut sqlx::SqliteConnection, id: i64, outcome: &str, text: &str) -> Result<bool> {
    let done = sqlx::query("UPDATE start_requests SET state = 'settled', outcome = ?, outcome_text = ?, ended_at = ? WHERE id = ? AND state = 'pending'")
        .bind(outcome)
        .bind(text)
        .bind(now())
        .bind(id)
        .execute(tx)
        .await?;
    Ok(done.rows_affected() == 1)
}

/// A pending request is over without a claim: nothing was launched for it.
/// `false` when it no longer waited.
pub(crate) async fn settle_pending(db: &NativeDb, id: i64, outcome: &str, text: &str) -> Result<bool> {
    let mut tx = db.begin_writing().await?;
    let done = settle_pending_within(&mut *tx, id, outcome, text).await?;
    tx.commit().await?;
    Ok(done)
}

/// What became of a word to cancel a start request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cancelled {
    /// It waited, and is cancelled: nothing was or will be launched for it.
    Done,
    /// It no longer waits: its state now. A claim is not undone.
    NotWaiting(String),
    /// There is no such request in this project.
    NotFound,
    /// An asker without the user's powers asked to cancel a request it did
    /// not make.
    NotTheDrivers,
}

/// Cancel a request that waits, in one statement: whichever of a cancel and
/// a claim comes first is the one that lands, and the other finds the
/// request no longer pending. Only a request of `project`.
pub async fn cancel(db: &NativeDb, project: &str, id: i64, by: Actor) -> Result<Cancelled> {
    let mut tx = db.begin_writing().await?;
    let row: Option<(String, String)> = sqlx::query_as("SELECT state, requested_by FROM start_requests WHERE id = ? AND project = ?").bind(id).bind(project).fetch_optional(&mut *tx).await?;
    let Some((state, asked_by)) = row else {
        return Ok(Cancelled::NotFound);
    };
    if !by.users_powers() && asked_by != "driver" {
        return Ok(Cancelled::NotTheDrivers);
    }
    let done = sqlx::query("UPDATE start_requests SET state = 'cancelled', cancelled_by = ?, ended_at = ? WHERE id = ? AND project = ? AND state = 'pending'")
        .bind(by.word())
        .bind(now())
        .bind(id)
        .bind(project)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(if done.rows_affected() == 1 { Cancelled::Done } else { Cancelled::NotWaiting(state) })
}

/// Look at the project's waiting requests sooner: something may have made
/// room. Their pace is kept: a nudge only brings the next look forward.
pub async fn nudge(db: &NativeDb, project: &str) -> Result<()> {
    let at = now();
    // Read first: a nudge with nothing to bring forward takes no writer's place.
    let later: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM start_requests WHERE project = ? AND state = 'pending' AND next_check_at > ?)").bind(project).bind(&at).fetch_one(db.pool()).await?;
    if later {
        sqlx::query("UPDATE start_requests SET next_check_at = ? WHERE project = ? AND state = 'pending' AND next_check_at > ?").bind(&at).bind(project).bind(&at).execute(db.pool()).await?;
    }
    Ok(())
}

/// A claim's request follows its start operation once that has settled:
/// `succeeded` → settled, `started`; `failed` → settled, `not_started`;
/// `unknown` → `uncertain`. An operation still under way is left alone.
/// Returns the projects whose requests changed.
pub(crate) async fn follow_claims(db: &NativeDb) -> Result<Vec<String>> {
    // A round that has nothing to follow only reads: the writer's place is taken only for a change.
    let to_follow: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM start_requests r JOIN ops o ON o.id = r.claim_op
                         WHERE (r.state = 'claimed' AND o.state IN ('succeeded','failed','unknown'))
                            OR (r.state = 'uncertain' AND o.state IN ('succeeded','failed')))",
    )
    .fetch_one(db.pool())
    .await?;
    if !to_follow {
        return Ok(Vec::new());
    }
    let mut tx = db.begin_writing().await?;
    let rows = sqlx::query(
        "SELECT r.id, r.project, r.state, o.state AS op_state, o.outcome FROM start_requests r JOIN ops o ON o.id = r.claim_op
          WHERE r.state IN ('claimed','uncertain') AND o.state IN ('succeeded','failed','unknown')",
    )
    .fetch_all(&mut *tx)
    .await?;
    let mut changed = Vec::new();
    for row in rows {
        let (id, project, state, op_state, outcome): (i64, String, String, String, Option<String>) =
            (row.try_get("id")?, row.try_get("project")?, row.try_get("state")?, row.try_get("op_state")?, row.try_get("outcome")?);
        let done = match op_state.as_str() {
            "unknown" if state == "uncertain" => continue,
            "unknown" => sqlx::query("UPDATE start_requests SET state = 'uncertain', outcome_text = ? WHERE id = ? AND state = 'claimed'").bind(&outcome).bind(id).execute(&mut *tx).await?,
            settled => {
                let word = if settled == "succeeded" { "started" } else { "not_started" };
                sqlx::query("UPDATE start_requests SET state = 'settled', outcome = ?, outcome_text = ?, ended_at = ? WHERE id = ? AND state IN ('claimed','uncertain')")
                    .bind(word)
                    .bind(&outcome)
                    .bind(now())
                    .bind(id)
                    .execute(&mut *tx)
                    .await?
            }
        };
        if done.rows_affected() == 1 && !changed.contains(&project) {
            changed.push(project);
        }
    }
    tx.commit().await?;
    Ok(changed)
}

/// The first pending request of each project, when its look is due: the
/// one to try now. A project whose first request is not due waits as a
/// whole: no later request passes it.
pub(crate) async fn due(db: &NativeDb) -> Result<Vec<i64>> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT r.id FROM start_requests r
          WHERE r.state = 'pending' AND r.next_check_at <= ?
            AND NOT EXISTS (SELECT 1 FROM start_requests o WHERE o.project = r.project AND {IN_LINE} AND o.id < r.id)
          ORDER BY r.id",
    ))
    .bind(now())
    .fetch_all(db.pool())
    .await?)
}

/// What became of one try of a waiting request ([`crate::native::runner::Runner::try_waiting`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tried {
    /// Nothing was done: the request no longer waits, or is not first.
    Nothing,
    /// It still waits: why.
    Waits { code: String, faulted: bool },
    /// It is over with no claim: why.
    Settled { outcome: &'static str, code: String },
    /// It was claimed and launched: what the start came to.
    Launched(crate::native::runner::Report),
}

/// A way to stop [`serve`]: like the watcher's ([`crate::native::watch::Watching`]).
pub struct Serving {
    stop: tokio::sync::watch::Sender<bool>,
    working: Arc<tokio::sync::RwLock<()>>,
}

impl Drop for Serving {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

/// A stop's wait ran out with a try still at work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StillWorking;

impl Serving {
    /// Stop, and wait up to `wait` for a try that is under way.
    pub async fn stop(&self, wait: Duration) -> Result<(), StillWorking> {
        let _ = self.stop.send(true);
        match tokio::time::timeout(wait, self.working.write()).await {
            Ok(_alone) => Ok(()),
            Err(_) => Err(StillWorking),
        }
    }
}

/// What a round of the server asks of the area: try one waiting request
/// (the runner's [`crate::native::runner::Runner::try_waiting`], with the
/// task's brief read at that moment), and say a project changed.
pub trait Serve: Send + Sync + 'static {
    fn try_one(&self, request: i64) -> futures::future::BoxFuture<'_, Result<Tried>>;
    fn changed(&self, project: &str);
}

/// One round: claims that settled are followed, and each project's first
/// due request is tried, the projects side by side. Returns how many
/// requests were tried.
pub async fn round(db: &NativeDb, serve: &dyn Serve) -> Result<usize> {
    for project in follow_claims(db).await? {
        serve.changed(&project);
    }
    let due = due(db).await?;
    let tried = due.len();
    let tries = due.into_iter().map(|id| async move {
        let project: Option<String> = sqlx::query_scalar("SELECT project FROM start_requests WHERE id = ?").bind(id).fetch_optional(db.pool()).await.ok().flatten();
        // A try that panics is a look that failed, and leaves the server serving.
        let tried = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(serve.try_one(id)))
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the try of start request {id} broke off")));
        match tried {
            Ok(Tried::Nothing) => {}
            Ok(_) => {
                if let Some(project) = &project {
                    serve.changed(project);
                }
            }
            Err(failed) => {
                tracing::warn!(request = id, "a waiting start could not be tried: {failed:#}");
                // A look that failed is a fault of the request's, and is paced like any other.
                if still_waits(db, id, "check_failed", &format!("{failed:#}"), true).await.unwrap_or(false) {
                    if let Some(project) = &project {
                        serve.changed(project);
                    }
                }
            }
        }
    });
    futures::future::join_all(tries).await;
    // A claim settled within this round is followed now, not a round later.
    for project in follow_claims(db).await? {
        serve.changed(&project);
    }
    Ok(tried)
}

/// Serve the waiting requests every `tick` until told to stop.
pub fn serve<S: Serve>(db: NativeDb, serving: Arc<S>, tick: Duration) -> Serving {
    let (stop, mut stopped) = tokio::sync::watch::channel(false);
    let working = Arc::new(tokio::sync::RwLock::new(()));
    let shared = working.clone();
    tokio::spawn(async move {
        while !*stopped.borrow() {
            {
                let _at_work = shared.read().await;
                if *stopped.borrow() {
                    break;
                }
                // A round that fails, or panics, is logged, and the next round comes at its tick.
                match futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(round(&db, serving.as_ref()))).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(failed)) => tracing::warn!("a round of the waiting starts failed: {failed:#}"),
                    Err(_) => tracing::warn!("a round of the waiting starts broke off"),
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(tick) => {}
                told = stopped.changed() => {
                    if told.is_err() {
                        break;
                    }
                }
            }
        }
    });
    Serving { stop, working }
}

/// Whether what the watcher saw change of a run may have made room in its
/// project: its session seen with no process, or gone from the list; or
/// seen idle, or in the row a retirement leaves (said as not known), which
/// frees the place of a task that is finished with (`Runner::others_in`:
/// whether the run's task is, is asked by the look this brings forward).
/// Only then are the project's waiting starts looked at sooner ([`nudge`]);
/// nothing else the watcher sees moves their pace.
pub fn may_make_room(what: &crate::native::watch::What) -> bool {
    matches!(what, crate::native::watch::What::Sight("no_process" | "gone" | "idle" | "unknown"))
}

/// Every request of a task, the newest first: at most [`SHOWN`], each with
/// the stops made to make room for it.
pub async fn of_task(read: &mut sqlx::SqliteConnection, task: i64) -> Result<Vec<StartRequestView>> {
    let mut views = sqlx::query(&format!("SELECT {COLUMNS} FROM start_requests r WHERE r.task_id = ? ORDER BY r.id DESC LIMIT ?"))
        .bind(task)
        .bind(SHOWN)
        .fetch_all(&mut *read)
        .await?
        .iter()
        .map(view_of)
        .collect::<Result<Vec<_>>>()?;
    with_room_stops(read, &mut views).await?;
    Ok(views)
}
