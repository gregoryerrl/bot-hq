//! A Codex run with its daemon: its thread started and checked, its brief or
//! a message sent as one turn, and its turns observed and counted.
//!
//! What is written down comes before what is asked whenever the answer could
//! be lost: the thread is kept before any turn is sent, and a dispatch is
//! `sending` before its `turn/start` leaves. An answer that is lost is never
//! taken for a refusal or for a success: the run says `uncertain`, and only
//! a later reading that shows the turn settles it.
//!
//! Each turn end is counted once, with its receipt (`codex_turns`), in the
//! change that adds it to the run's `turn_ends`. An observation is taken
//! between two readings of the daemon's generation, and counts nothing when
//! the daemon was replaced in between.

use super::daemon::Refusal;
use super::protocol::{self, ThreadStatus, Turn};
use super::rpc::Failure;
use crate::native::db::{now, NativeDb};
use anyhow::{Context, Result};
use futures::future::BoxFuture;
use serde_json::Value;
use std::path::Path;

/// One call to a daemon: [`super::rpc::Client`], or the tests' fake.
pub trait Call: Send + Sync {
    fn call<'a>(&'a self, method: &'a str, params: Value) -> BoxFuture<'a, Result<Value, Failure>>;
}

impl Call for super::rpc::Client {
    fn call<'a>(&'a self, method: &'a str, params: Value) -> BoxFuture<'a, Result<Value, Failure>> {
        Box::pin(self.request(method, params))
    }
}

/// The daemon's generation as it stands now ([`super::daemon::Generation::key`]).
pub type GenerationNow<'a> = &'a (dyn Fn() -> Result<String, Refusal> + Send + Sync);

/// Write down a Codex run's own row, in the caller's change that reserves
/// the run (`runs.runtime = 'codex'`).
pub async fn record(within: &mut sqlx::SqliteConnection, run: i64, home: &Path, cli: Option<&str>, server: Option<&str>) -> Result<()> {
    sqlx::query("INSERT INTO codex_runs (run_id, home, cli_version, server_version, created_at) VALUES (?, ?, ?, ?, ?)")
        .bind(run)
        .bind(home.to_string_lossy().as_ref())
        .bind(cli)
        .bind(server)
        .bind(now())
        .execute(within)
        .await?;
    Ok(())
}

/// How a thread's start ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Started {
    /// Started, checked and kept on the run.
    Thread(String),
    /// Known not to have started a thread the run can use: nothing is sent.
    Failed { code: &'static str, text: String },
    /// A thread may exist that bot-hq could not check: nothing is sent to it.
    Uncertain { text: String },
}

/// How a dispatch ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dispatched {
    /// The daemon took it as this turn.
    Accepted { turn: String },
    /// Known not to have been taken.
    Refused { code: &'static str, text: String },
    /// It may have been taken; a later observation settles it.
    Uncertain { text: String },
}

/// What one observation saw of a run's thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sight {
    Working,
    /// At work and waiting on an approval or an input that bot-hq refuses.
    Waiting,
    Idle,
    NotLoaded,
    Unknown(String),
}

/// One turn end counted by an observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CountedTurn {
    pub turn: String,
    pub status: &'static str,
    /// The run's `turn_ends` with it.
    pub count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    pub sight: Sight,
    pub counted: Vec<CountedTurn>,
    /// The run is at rest: its last turn is over, nothing is at work in its
    /// thread and none of its terminals is listed, and nothing since the
    /// last proof makes that doubtful. Its thread was let go of.
    pub at_rest: bool,
}

/// The run's row as an observation needs it.
#[derive(sqlx::FromRow)]
struct Row {
    thread_id: Option<String>,
    daemon_generation: Option<String>,
    dispatch_tag: Option<String>,
    dispatch_state: String,
    active_turn: Option<String>,
    rested_at: Option<String>,
    cleanup_doubt: Option<String>,
}

/// The refusal of a delivery whose asker may no longer ask
/// ([`crate::native::asked::still`]): nothing was sent.
pub const NO_LONGER_ASKED: &str = "no_longer_asked";

/// The mark a follow-up's text carries ([`crate::native::hook`]), by which
/// its turn is known when the daemon kept no `clientId`; a brief has none.
pub fn mark_of(tag: &str) -> String {
    if tag.starts_with("fu-") {
        format!("{}{tag} ", crate::native::hook::MARK_OPENS)
    } else {
        String::new()
    }
}

/// One fence per run: a start, a dispatch, an observation (and later a
/// stop) of a run each hold it from their first read of the run's row to
/// their last write, so none of them writes over what another did while it
/// waited on the daemon.
#[derive(Default)]
pub struct Fences(std::sync::Mutex<std::collections::HashMap<i64, std::sync::Arc<tokio::sync::Mutex<()>>>>);

impl Fences {
    pub async fn of(&self, run: i64) -> tokio::sync::OwnedMutexGuard<()> {
        let fence = self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).entry(run).or_default().clone();
        fence.lock_owned().await
    }
}

pub struct Worker<'a> {
    pub db: &'a NativeDb,
    pub call: &'a dyn Call,
    pub generation: GenerationNow<'a>,
    pub fences: &'a Fences,
}

impl Worker<'_> {
    /// Start the run's thread in `worktree` with `model`, check it is held
    /// to the worker's posture, and keep it on the run before anything is
    /// sent to it.
    pub async fn start_thread(&self, run: i64, worktree: &Path, model: &str) -> Result<Started> {
        let _fence = self.fences.of(run).await;
        let before = match (self.generation)() {
            Ok(generation) => generation,
            Err((code, text)) => return Ok(Started::Failed { code, text }),
        };
        let answer = match self.call.call("thread/start", protocol::thread_start(worktree, model)).await {
            Ok(answer) => answer,
            Err(failure) if failure.outcome_unknown() => {
                // A stored-thread list cannot prove that a start whose answer was lost took no
                // effect: whatever it shows, the start stays uncertain (EYES, C5 protocol read).
                let text = format!("{failure}; a thread may have been started in {} that bot-hq could not check, and nothing was sent to it", worktree.display());
                self.doubt(run, &text).await?;
                return Ok(Started::Uncertain { text });
            }
            Err(failure) => return Ok(Started::Failed { code: "thread_start_refused", text: failure.to_string() }),
        };
        let named = answer.pointer("/thread/id").and_then(Value::as_str).map(str::to_owned);
        let checked = super::daemon::check_thread(&answer, worktree);
        let after = (self.generation)();
        // Kept whatever the check says: a thread that exists is the run's to clean up.
        if let Some(thread) = &named {
            sqlx::query("UPDATE codex_runs SET thread_id = ?, thread_status = 'idle', daemon_generation = ?, observed_at = ? WHERE run_id = ?")
                .bind(thread)
                .bind(&before)
                .bind(now())
                .bind(run)
                .execute(self.db.pool())
                .await?;
        }
        match checked {
            Err((code, text)) => {
                self.doubt(run, &format!("the thread's posture was refused: {text}")).await?;
                Ok(Started::Failed { code, text })
            }
            Ok(_) if after.as_ref().ok() != Some(&before) => {
                let text = format!("the daemon was replaced while the thread was started (it was {before}, now {after:?}); nothing was sent to it");
                self.doubt(run, &text).await?;
                Ok(Started::Uncertain { text })
            }
            Ok(thread) => Ok(Started::Thread(thread)),
        }
    }

    /// Send `text` to the run's `thread` as one turn, marked with `tag`.
    /// Refused unless the run's last dispatch is settled and its turn was
    /// seen to end.
    pub async fn dispatch(&self, run: i64, thread: &str, tag: &str, text: &str, effort: Option<&str>) -> Result<Dispatched> {
        let _fence = self.fences.of(run).await;
        self.send_turn(run, thread, tag, text, effort).await
    }

    /// Deliver a follow-up to a run at rest: `text` (the message as marked,
    /// [`crate::native::hook::block_reason`]) under its `tag`. Under the
    /// run's fence from the first read to the last write: the run must be
    /// proven at rest (its rest written, no doubt, its last dispatch settled
    /// and its turn ended); its own thread is resumed in `worktree` (never a
    /// new one) and held to the worker's posture; read afresh, it is idle and
    /// lists no terminal, all under one daemon generation; only then is the
    /// turn sent ([`Self::dispatch`]'s sending, lost answer included).
    /// Anything refused before `turn/start` sent nothing.
    pub async fn deliver(&self, run: i64, worktree: &Path, tag: &str, text: &str, effort: Option<&str>) -> Result<Dispatched> {
        let _fence = self.fences.of(run).await;
        // Whoever asked may have lost the word to while the fence was waited for.
        if let Err(refused) = crate::native::asked::still().await {
            return Ok(Dispatched::Refused { code: NO_LONGER_ASKED, text: format!("{refused:#}") });
        }
        let row: Row = sqlx::query_as(
            "SELECT thread_id, daemon_generation, dispatch_tag, dispatch_state, active_turn, rested_at, cleanup_doubt FROM codex_runs WHERE run_id = ?",
        )
        .bind(run)
        .fetch_one(self.db.pool())
        .await
        .context("reading the Codex run")?;
        let refused = |code: &'static str, text: String| Ok(Dispatched::Refused { code, text });
        let Some(thread) = row.thread_id.clone() else { return refused("no_thread", "the run has no thread".into()) };
        if let Some(doubt) = &row.cleanup_doubt {
            return refused("codex_doubt", format!("a doubt about the run stands: {doubt}"));
        }
        let settled = matches!(row.dispatch_state.as_str(), "none" | "accepted") && row.active_turn.is_none();
        if row.rested_at.is_none() || !settled {
            return refused("not_at_rest", "the run is not proven at rest".into());
        }
        let before = match (self.generation)() {
            Ok(generation) => generation,
            Err((code, text)) => return refused(code, text),
        };
        let resumed = match self.call.call("thread/resume", protocol::thread_resume(&thread, worktree)).await {
            Ok(answer) => answer,
            Err(failure) => return refused("thread_resume_failed", failure.to_string()),
        };
        match super::daemon::check_thread(&resumed, worktree) {
            Ok(named) if named == thread => {}
            Ok(named) => return refused("worker_thread", format!("resuming {thread} answered for thread {named}")),
            Err((code, text)) => {
                self.doubt(run, &format!("the resumed thread's posture was refused: {text}")).await?;
                return refused(code, text);
            }
        }
        let status = match self.call.call("thread/read", protocol::thread_read(&thread)).await.map_err(anyhow::Error::from).and_then(|read| protocol::read_status(&read, &thread)) {
            Ok(status) => status,
            Err(failed) => return refused("thread_unread", format!("{failed:#}")),
        };
        if status != ThreadStatus::Idle {
            return refused("not_at_rest", format!("the resumed thread is {}, not idle", status.word()));
        }
        if !self.no_terminals(&thread).await? {
            return refused("not_at_rest", "the resumed thread lists a background terminal, or its list could not be read to its end".into());
        }
        let after = (self.generation)();
        if after.as_ref().ok() != Some(&before) {
            return refused("daemon_replaced", format!("the daemon changed from {before} to {after:?} while the run was checked; nothing was sent"));
        }
        // And asked again at the last moment: the resume and the reads were waited on.
        if let Err(no_longer) = crate::native::asked::still().await {
            return refused(NO_LONGER_ASKED, format!("{no_longer:#}"));
        }
        self.send_turn(run, &thread, tag, text, effort).await
    }

    /// The sending of [`Self::dispatch`] and [`Self::deliver`], under the
    /// fence its caller holds.
    async fn send_turn(&self, run: i64, thread: &str, tag: &str, text: &str, effort: Option<&str>) -> Result<Dispatched> {
        let fenced = sqlx::query(
            "UPDATE codex_runs SET dispatch_tag = ?, dispatch_state = 'sending', dispatch_at = ?, active_turn = NULL, rested_at = NULL, unsubscribed_at = NULL
              WHERE run_id = ? AND thread_id = ? AND cleanup_doubt IS NULL
                AND (dispatch_state = 'none' OR (dispatch_state = 'accepted' AND active_turn IS NULL))",
        )
        .bind(tag)
        .bind(now())
        .bind(run)
        .bind(thread)
        .execute(self.db.pool())
        .await?
        .rows_affected();
        if fenced != 1 {
            let text = "the run's thread is not its own, its last dispatch is not settled, or a doubt about it stands".to_string();
            return Ok(Dispatched::Refused { code: "dispatch_fenced", text });
        }
        let answer = self.call.call("turn/start", protocol::turn_start(thread, text, tag, effort)).await;
        let state = |state: &'static str, turn: Option<String>| async move {
            sqlx::query("UPDATE codex_runs SET dispatch_state = ?, active_turn = COALESCE(?, active_turn) WHERE run_id = ? AND dispatch_tag = ?")
                .bind(state)
                .bind(turn)
                .bind(run)
                .bind(tag)
                .execute(self.db.pool())
                .await
        };
        match answer {
            Ok(answer) => match protocol::started_turn(&answer) {
                Ok(turn) => {
                    state("accepted", Some(turn.clone())).await?;
                    Ok(Dispatched::Accepted { turn })
                }
                Err(unreadable) => {
                    // An answer came: the turn may well have started.
                    state("uncertain", None).await?;
                    Ok(Dispatched::Uncertain { text: format!("{unreadable:#}") })
                }
            },
            Err(failure) if !failure.outcome_unknown() => {
                state("none", None).await?;
                Ok(Dispatched::Refused { code: "turn_start_refused", text: failure.to_string() })
            }
            Err(failure) => {
                state("sent", None).await?;
                // The newest turns are asked for once: the turn found there is the one sent.
                let found = match self.call.call("thread/turns/list", protocol::turns_list(thread, None)).await {
                    Ok(page) => protocol::read_turns(&page).ok().and_then(|(turns, _)| turns.into_iter().find(|turn| turn.sent_as(tag, &mark_of(tag)))),
                    Err(_) => None,
                };
                match found {
                    Some(turn) => {
                        state("accepted", Some(turn.id.clone())).await?;
                        Ok(Dispatched::Accepted { turn: turn.id })
                    }
                    None => {
                        state("uncertain", None).await?;
                        Ok(Dispatched::Uncertain { text: format!("{failure}; the thread's newest turns do not show it yet") })
                    }
                }
            }
        }
    }

    /// Observe the run's thread once: count each turn end not counted yet,
    /// settle a dispatch whose turn now shows, say how it stands, and let go
    /// of its thread when it is at rest.
    pub async fn observe(&self, run: i64) -> Result<Observed> {
        let _fence = self.fences.of(run).await;
        let row: Row = sqlx::query_as(
            "SELECT thread_id, daemon_generation, dispatch_tag, dispatch_state, active_turn, rested_at, cleanup_doubt FROM codex_runs WHERE run_id = ?",
        )
        .bind(run)
        .fetch_one(self.db.pool())
        .await
        .context("reading the Codex run")?;
        let Some(thread) = row.thread_id.clone() else {
            return self.unknown(run, "the run has no thread").await;
        };
        let before = match (self.generation)() {
            Ok(generation) => generation,
            Err((_, why)) => return self.unknown(run, &why).await,
        };
        let status = match self.call.call("thread/read", protocol::thread_read(&thread)).await.map_err(anyhow::Error::from).and_then(|read| protocol::read_status(&read, &thread)) {
            Ok(status) => status,
            Err(failed) => return self.unknown(run, &format!("{failed:#}")).await,
        };
        let known: Vec<String> = sqlx::query_scalar("SELECT turn_id FROM codex_turns WHERE run_id = ? AND thread_id = ?").bind(run).bind(&thread).fetch_all(self.db.pool()).await?;
        let (turns, complete) = match self.turns_since(&thread, &known).await {
            Ok(read) => read,
            Err(failed) => return self.unknown(run, &format!("{failed:#}")).await,
        };
        if !complete {
            // Counted only once every turn since the last counted one is read: a part counted
            // now would hide the older turns from the next read, which stops at it.
            let why = format!("more than {} turns were read since the last one counted, and the read stopped; nothing was counted", protocol::MAX_TURN_PAGES * protocol::TURNS_PAGE as usize);
            return self.unknown(run, &why).await;
        }
        let after = (self.generation)();
        if after.as_ref().ok() != Some(&before) {
            return self.unknown(run, &format!("the daemon was replaced during the observation (it was {before}, now {after:?}); nothing was counted")).await;
        }
        // A daemon replaced since the last observation of a run not at rest: what its old
        // process started is not listed by the new one (probe P1b). Not proven gone.
        let mut doubt = row.cleanup_doubt.clone();
        if doubt.is_none() && row.rested_at.is_none() && row.daemon_generation.as_ref().is_some_and(|was| *was != before) {
            doubt = Some(format!("the daemon changed from {} to {before} while the run was not at rest; what the old one started is not listed", row.daemon_generation.as_deref().unwrap_or_default()));
        }
        let active = turns.iter().find(|turn| turn.status.ended().is_none()).map(|turn| turn.id.clone());
        let at = now();
        let mut counting = self.db.begin_writing().await?;
        let mut counted = Vec::new();
        // Oldest first: the counts follow the order the turns ended in.
        for turn in turns.iter().rev() {
            let Some(status) = turn.status.ended() else { continue };
            let added = sqlx::query(
                "INSERT OR IGNORE INTO codex_turns (run_id, thread_id, turn_id, status, client_message_id, error, daemon_generation, seen_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(run)
            .bind(&thread)
            .bind(&turn.id)
            .bind(status)
            .bind(&turn.client_id)
            .bind(&turn.error)
            .bind(&before)
            .bind(&at)
            .execute(&mut *counting)
            .await?
            .rows_affected();
            if added == 1 {
                let count: i64 = sqlx::query_scalar("UPDATE runs SET turn_ends = turn_ends + 1, turn_end_at = ? WHERE id = ? RETURNING turn_ends")
                    .bind(&at)
                    .bind(run)
                    .fetch_one(&mut *counting)
                    .await?;
                counted.push(CountedTurn { turn: turn.id.clone(), status, count });
            }
        }
        // A dispatch whose answer was lost is settled by its turn showing.
        let mut dispatch_state = row.dispatch_state.clone();
        // The turn the last dispatch became, while it is not known to have ended.
        let mut dispatched_turn = row.active_turn.clone().filter(|_| dispatch_state == "accepted");
        if let (Some(tag), true) = (&row.dispatch_tag, matches!(dispatch_state.as_str(), "sending" | "sent" | "uncertain")) {
            if let Some(turn) = turns.iter().find(|turn| turn.sent_as(tag, &mark_of(tag))) {
                dispatch_state = "accepted".into();
                dispatched_turn = Some(turn.id.clone());
            }
        }
        let ended = |id: &String| known.contains(id) || turns.iter().any(|t| &t.id == id && t.status.ended().is_some());
        let dispatched_open = dispatched_turn.filter(|turn| !ended(turn));
        sqlx::query(
            "UPDATE codex_runs SET thread_status = ?, active_turn = ?, observed_at = ?, observe_error = NULL, daemon_generation = ?, cleanup_doubt = ?, dispatch_state = ?
              WHERE run_id = ?",
        )
        .bind(status.word())
        .bind(active.clone().or(dispatched_open.clone()))
        .bind(&at)
        .bind(&before)
        .bind(&doubt)
        .bind(&dispatch_state)
        .bind(run)
        .execute(&mut *counting)
        .await?;
        counting.commit().await?;

        let sight = match (&status, &active) {
            (_, Some(_)) | (ThreadStatus::Active { waiting: false }, None) => Sight::Working,
            (ThreadStatus::Active { waiting: true }, None) => Sight::Waiting,
            (ThreadStatus::Idle, None) => Sight::Idle,
            (ThreadStatus::NotLoaded, None) => Sight::NotLoaded,
            (ThreadStatus::SystemError, None) => Sight::Unknown("the daemon says the thread had a system error".into()),
        };
        // At rest: everything sent was taken and has ended, nothing is at work, and the
        // terminal list, read to its end, is empty. A thread that is not loaded cannot show
        // its terminals, so it is not proven at rest by this observation.
        let settled = matches!(dispatch_state.as_str(), "none" | "accepted") && dispatched_open.is_none();
        let mut at_rest = false;
        if row.rested_at.is_none() && doubt.is_none() && settled && sight == Sight::Idle && self.no_terminals(&thread).await? {
            // The empty list is the generation's that was read before it: a daemon replaced
            // while it was read does not list what its old process started.
            let after = (self.generation)();
            if after.as_ref().ok() != Some(&before) {
                let why = format!("the daemon changed from {before} to {after:?} while the run's terminals were listed; what the old one started is not listed");
                sqlx::query("UPDATE codex_runs SET cleanup_doubt = COALESCE(cleanup_doubt, ?) WHERE run_id = ?").bind(&why).bind(run).execute(self.db.pool()).await?;
                return Ok(Observed { sight: Sight::Unknown(why), counted, at_rest: false });
            }
            let let_go = self.call.call("thread/unsubscribe", protocol::thread_unsubscribe(&thread)).await.is_ok();
            sqlx::query("UPDATE codex_runs SET rested_at = ?, unsubscribed_at = CASE WHEN ? THEN ? END WHERE run_id = ?")
                .bind(&at)
                .bind(let_go)
                .bind(&at)
                .bind(run)
                .execute(self.db.pool())
                .await?;
            at_rest = true;
        }
        Ok(Observed { sight, counted, at_rest })
    }

    /// The thread's turns, newest first, down to the first one already
    /// counted; and whether the read reached that turn or the start.
    async fn turns_since(&self, thread: &str, known: &[String]) -> Result<(Vec<Turn>, bool)> {
        let (mut all, mut cursor) = (Vec::new(), None::<String>);
        for _ in 0..protocol::MAX_TURN_PAGES {
            let page = self.call.call("thread/turns/list", protocol::turns_list(thread, cursor.as_deref())).await?;
            let (turns, next) = protocol::read_turns(&page)?;
            let mut reached = false;
            for turn in turns {
                // A known turn that is still not over is read again; one that has ended is where this stops.
                if known.contains(&turn.id) {
                    reached = true;
                    break;
                }
                all.push(turn);
            }
            if reached || next.is_none() {
                return Ok((all, true));
            }
            cursor = next;
        }
        Ok((all, false))
    }

    /// Whether the thread's terminal list, read to its end, is empty. A
    /// thread that is not loaded, or a list that cannot be read, is not.
    async fn no_terminals(&self, thread: &str) -> Result<bool> {
        let mut cursor = None::<String>;
        for _ in 0..protocol::MAX_PAGES {
            let page = match self.call.call("thread/backgroundTerminals/list", protocol::terminals_list(thread, cursor.as_deref())).await {
                Ok(page) => page,
                Err(_) => return Ok(false),
            };
            let Ok((terminals, next)) = protocol::read_terminals(&page) else { return Ok(false) };
            if !terminals.is_empty() {
                return Ok(false);
            }
            match next {
                None => return Ok(true),
                Some(next) => cursor = Some(next),
            }
        }
        Ok(false)
    }

    async fn unknown(&self, run: i64, why: &str) -> Result<Observed> {
        sqlx::query("UPDATE codex_runs SET observe_error = ?, observed_at = ? WHERE run_id = ?").bind(why).bind(now()).bind(run).execute(self.db.pool()).await?;
        Ok(Observed { sight: Sight::Unknown(why.to_owned()), counted: vec![], at_rest: false })
    }

    async fn doubt(&self, run: i64, why: &str) -> Result<()> {
        sqlx::query("UPDATE codex_runs SET cleanup_doubt = COALESCE(cleanup_doubt, ?) WHERE run_id = ?").bind(why).bind(run).execute(self.db.pool()).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::FakeDaemon;
    use super::*;
    use std::sync::{Arc, Mutex};

    const WT: &str = "/w/pilot/run-1";

    struct World {
        db: NativeDb,
        daemon: FakeDaemon,
        generation: Arc<Mutex<Result<String, Refusal>>>,
        gen_fn: Box<dyn Fn() -> Result<String, Refusal> + Send + Sync>,
        fences: Fences,
    }

    impl World {
        async fn new() -> Self {
            let db = NativeDb::memory().await.unwrap();
            for row in [
                "INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES ('pilot', '/u/pilot', '/n/pilot', 'git@example.invalid:x/y.git', 'then')",
                "INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (7, 'pilot', 3, 'tasks/003-x.md', 'X', 'running', 'then', 'then')",
                "INSERT INTO runs (id, task_id, name_tag, worktree_path, started_at, runtime) VALUES (11, 7, 'run-1', '/w/pilot/run-1', 'then', 'codex')",
            ] {
                sqlx::query(row).execute(db.pool()).await.unwrap();
            }
            let mut tx = db.begin_writing().await.unwrap();
            record(&mut tx, 11, Path::new("/h/worker"), Some("0.172.0"), Some("0.172.0")).await.unwrap();
            tx.commit().await.unwrap();
            let generation = Arc::new(Mutex::new(Ok("100@boot/1.0".to_string())));
            let shared = generation.clone();
            Self { db, daemon: FakeDaemon::new(), generation, gen_fn: Box::new(move || shared.lock().unwrap().clone()), fences: Fences::default() }
        }

        fn worker(&self) -> Worker<'_> {
            Worker { db: &self.db, call: &self.daemon, generation: &*self.gen_fn, fences: &self.fences }
        }

        fn replace_daemon(&self, to: &str) {
            *self.generation.lock().unwrap() = Ok(to.to_string());
        }

        async fn turn_ends(&self) -> i64 {
            sqlx::query_scalar("SELECT turn_ends FROM runs WHERE id = 11").fetch_one(self.db.pool()).await.unwrap()
        }

        async fn field(&self, column: &str) -> Option<String> {
            sqlx::query_scalar(&format!("SELECT {column} FROM codex_runs WHERE run_id = 11")).fetch_one(self.db.pool()).await.unwrap()
        }

        async fn started(&self) -> String {
            match self.worker().start_thread(11, Path::new(WT), "gpt-6.2-sol").await.unwrap() {
                Started::Thread(thread) => thread,
                other => panic!("{other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn a_started_thread_is_checked_and_kept_before_anything_is_sent() {
        let w = World::new().await;
        let thread = w.started().await;
        assert_eq!(w.field("thread_id").await.as_deref(), Some(thread.as_str()));
        assert_eq!(w.field("daemon_generation").await.as_deref(), Some("100@boot/1.0"));
        assert_eq!(w.daemon.calls_of("turn/start"), 0);
        assert_eq!(w.daemon.with(|s| s.calls[0].1.clone()), serde_json::json!({"cwd": WT, "model": "gpt-6.2-sol"}));
    }

    #[tokio::test]
    async fn a_thread_held_to_another_posture_is_kept_for_clean_up_and_refused() {
        let w = World::new().await;
        w.daemon.with(|s| s.wrong_posture = true);
        let started = w.worker().start_thread(11, Path::new(WT), "m").await.unwrap();
        assert!(matches!(started, Started::Failed { code: "worker_thread", .. }), "{started:?}");
        assert!(w.field("thread_id").await.is_some(), "the thread that exists was not kept");
        assert!(w.field("cleanup_doubt").await.unwrap().contains("posture"));
        // Nothing is ever sent to it.
        let thread = w.field("thread_id").await.unwrap();
        assert!(matches!(w.worker().dispatch(11, &thread, "brief-1", "go", None).await.unwrap(), Dispatched::Refused { code: "dispatch_fenced", .. }));
        assert_eq!(w.daemon.calls_of("turn/start"), 0);
    }

    #[tokio::test]
    async fn a_lost_thread_start_answer_is_uncertain_even_with_nothing_listed() {
        let w = World::new().await;
        w.daemon.with(|s| s.lose.insert("thread/start"));
        let started = w.worker().start_thread(11, Path::new(WT), "m").await.unwrap();
        assert!(matches!(started, Started::Uncertain { .. }), "{started:?}");
        assert!(w.field("thread_id").await.is_none(), "a thread was adopted");
        assert!(w.field("cleanup_doubt").await.is_some());
        // A refusal is known: nothing started.
        let w = World::new().await;
        w.daemon.with(|s| s.refuse.insert("thread/start"));
        assert!(matches!(w.worker().start_thread(11, Path::new(WT), "m").await.unwrap(), Started::Failed { code: "thread_start_refused", .. }));
        // A daemon replaced during the start: nothing is sent to the thread.
        let w = World::new().await;
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let generation = move || Ok(if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 { "100@boot/1.0" } else { "200@boot/2.0" }.to_string());
        let started = Worker { generation: &generation, ..w.worker() }.start_thread(11, Path::new(WT), "m").await.unwrap();
        assert!(matches!(started, Started::Uncertain { .. }), "{started:?}");
        assert!(w.field("cleanup_doubt").await.unwrap().contains("replaced"));
    }

    #[tokio::test]
    async fn a_dispatch_is_sending_before_it_leaves_and_accepted_with_its_turn() {
        let w = World::new().await;
        let thread = w.started().await;
        let sent = w.worker().dispatch(11, &thread, "brief-1", "do it", Some("low")).await.unwrap();
        let Dispatched::Accepted { turn } = sent else { panic!("{sent:?}") };
        assert_eq!(w.field("dispatch_state").await.as_deref(), Some("accepted"));
        assert_eq!(w.field("active_turn").await.as_deref(), Some(turn.as_str()));
        let params = w.daemon.with(|s| s.calls.iter().find(|(m, _)| m == "turn/start").unwrap().1.clone());
        assert_eq!(params["clientUserMessageId"], "brief-1");
        assert_eq!(params["effort"], "low");
        // Nothing else is sent while its turn has not been seen to end.
        assert!(matches!(w.worker().dispatch(11, &thread, "fu-000000000001", "more", None).await.unwrap(), Dispatched::Refused { code: "dispatch_fenced", .. }));
        w.daemon.end_turn(&thread, "completed");
        w.worker().observe(11).await.unwrap();
        // A refusal is known: the dispatch is undone.
        w.daemon.with(|s| s.refuse.insert("turn/start"));
        assert!(matches!(w.worker().dispatch(11, &thread, "fu-000000000001", "more", None).await.unwrap(), Dispatched::Refused { code: "turn_start_refused", .. }));
        assert_eq!(w.field("dispatch_state").await.as_deref(), Some("none"));
    }

    #[tokio::test]
    async fn a_lost_turn_start_answer_is_settled_by_the_turn_showing_late() {
        let w = World::new().await;
        let thread = w.started().await;
        // Lost, and the list lags behind it: uncertain.
        w.daemon.with(|s| {
            s.lose.insert("turn/start");
            s.stale_turns = 1;
        });
        let sent = w.worker().dispatch(11, &thread, "brief-1", "do it", None).await.unwrap();
        assert!(matches!(sent, Dispatched::Uncertain { .. }), "{sent:?}");
        assert_eq!(w.field("dispatch_state").await.as_deref(), Some("uncertain"));
        // Nothing else is sent while it is not settled.
        assert!(matches!(w.worker().dispatch(11, &thread, "fu-000000000001", "x", None).await.unwrap(), Dispatched::Refused { code: "dispatch_fenced", .. }));
        // The list catches up: the observation settles it, and the turn ending is counted once.
        w.daemon.with(|s| s.stale_turns = 0);
        let seen = w.worker().observe(11).await.unwrap();
        assert_eq!(seen.sight, Sight::Working);
        assert_eq!(w.field("dispatch_state").await.as_deref(), Some("accepted"));
        w.daemon.end_turn(&thread, "completed");
        let seen = w.worker().observe(11).await.unwrap();
        assert_eq!(seen.counted.len(), 1);
        assert_eq!(w.turn_ends().await, 1);
        assert!(seen.at_rest);
        // A lost answer whose turn shows at once is accepted at once, by its mark when the daemon kept no clientId.
        let w = World::new().await;
        let thread = w.started().await;
        w.daemon.with(|s| s.lose.insert("turn/start"));
        let sent = w.worker().dispatch(11, &thread, "brief-1", "do it", None).await.unwrap();
        assert!(matches!(sent, Dispatched::Accepted { .. }), "{sent:?}");
    }

    #[tokio::test]
    async fn turn_ends_are_counted_once_in_order_whatever_the_reads_repeat() {
        let w = World::new().await;
        let thread = w.started().await;
        for (i, status) in ["completed", "failed", "interrupted"].into_iter().enumerate() {
            w.daemon.push_turn(&thread, status, &format!("fu-00000000000{i}"));
        }
        let seen = w.worker().observe(11).await.unwrap();
        let order: Vec<(&str, i64)> = seen.counted.iter().map(|c| (c.status, c.count)).collect();
        assert_eq!(order, [("completed", 1), ("failed", 2), ("interrupted", 3)]);
        // Read again, and again with a duplicate of what was seen: nothing more.
        assert!(w.worker().observe(11).await.unwrap().counted.is_empty());
        assert!(w.worker().observe(11).await.unwrap().counted.is_empty());
        assert_eq!(w.turn_ends().await, 3);
        let receipts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM codex_turns WHERE run_id = 11").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(receipts, 3);
    }

    #[tokio::test]
    async fn many_turns_since_the_last_look_are_read_across_pages() {
        let w = World::new().await;
        let thread = w.started().await;
        // More than the old page limit, in one look.
        for i in 0..250 {
            w.daemon.push_turn(&thread, "completed", &format!("t-{i}"));
        }
        let seen = w.worker().observe(11).await.unwrap();
        assert_eq!(seen.counted.len(), 250);
        assert_eq!(seen.counted.last().unwrap().count, 250);
        assert!(w.daemon.calls_of("thread/turns/list") >= 25);
        // More than a look reads: nothing is counted, and nothing is skipped later.
        let limit = protocol::MAX_TURN_PAGES * protocol::TURNS_PAGE as usize;
        for i in 0..limit + 5 {
            w.daemon.push_turn(&thread, "completed", &format!("u-{i}"));
        }
        let seen = w.worker().observe(11).await.unwrap();
        assert!(matches!(seen.sight, Sight::Unknown(ref why) if why.contains("nothing was counted")), "{seen:?}");
        assert_eq!(w.turn_ends().await, 250);
        // Just within what a look reads: every one is counted, oldest first.
        let w2 = World::new().await;
        let thread2 = w2.started().await;
        for i in 0..limit - 5 {
            w2.daemon.push_turn(&thread2, "completed", &format!("v-{i}"));
        }
        assert_eq!(w2.worker().observe(11).await.unwrap().counted.len(), limit - 5);
        let first: String = sqlx::query_scalar("SELECT client_message_id FROM codex_turns WHERE run_id = 11 ORDER BY id LIMIT 1").fetch_one(w2.db.pool()).await.unwrap();
        assert_eq!(first, "v-0");
    }

    #[tokio::test]
    async fn a_dark_or_replaced_daemon_counts_nothing_and_is_unknown() {
        let w = World::new().await;
        let thread = w.started().await;
        w.worker().dispatch(11, &thread, "brief-1", "x", None).await.unwrap();
        w.daemon.end_turn(&thread, "completed");
        w.daemon.with(|s| s.dark = true);
        let seen = w.worker().observe(11).await.unwrap();
        assert!(matches!(seen.sight, Sight::Unknown(_)), "{seen:?}");
        assert!(seen.counted.is_empty());
        assert!(w.field("observe_error").await.is_some());
        // Replaced during the observation: nothing counted.
        w.daemon.with(|s| s.dark = false);
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let generation = move || Ok(if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 { "100@boot/1.0" } else { "200@boot/2.0" }.to_string());
        let seen = Worker { generation: &generation, ..w.worker() }.observe(11).await.unwrap();
        assert!(matches!(seen.sight, Sight::Unknown(ref why) if why.contains("replaced")), "{seen:?}");
        assert_eq!(w.turn_ends().await, 0);
        // Replaced between observations, with the run not at rest: counted, but never proven at rest.
        w.replace_daemon("300@boot/3.0");
        let seen = w.worker().observe(11).await.unwrap();
        assert_eq!(seen.counted.len(), 1);
        assert!(!seen.at_rest);
        assert!(w.field("cleanup_doubt").await.unwrap().contains("not listed"));
        assert!(!w.worker().observe(11).await.unwrap().at_rest);
        assert!(w.field("rested_at").await.is_none());
    }

    #[tokio::test]
    async fn rest_needs_every_listed_terminal_gone_across_pages() {
        let w = World::new().await;
        let thread = w.started().await;
        w.worker().dispatch(11, &thread, "brief-1", "x", None).await.unwrap();
        w.daemon.end_turn(&thread, "completed");
        // Two empty pages come first; the one terminal is on the third.
        w.daemon.with(|s| {
            s.empty_terminal_pages = 2;
            s.threads.get_mut(&thread).unwrap().terminals = vec!["p1".into()];
        });
        let seen = w.worker().observe(11).await.unwrap();
        assert_eq!(seen.sight, Sight::Idle);
        assert!(!seen.at_rest, "a terminal listed on a later page was overlooked");
        assert_eq!(w.daemon.calls_of("thread/backgroundTerminals/list"), 3);
        w.daemon.with(|s| s.threads.get_mut(&thread).unwrap().terminals.clear());
        let seen = w.worker().observe(11).await.unwrap();
        assert!(seen.at_rest);
        assert!(w.field("rested_at").await.is_some() && w.field("unsubscribed_at").await.is_some());
        assert_eq!(w.daemon.calls_of("thread/unsubscribe"), 1);
        // A thread that is not loaded cannot show its terminals: not proven at rest by that look.
        let w = World::new().await;
        let thread = w.started().await;
        w.worker().dispatch(11, &thread, "brief-1", "x", None).await.unwrap();
        w.daemon.end_turn(&thread, "completed");
        w.daemon.with(|s| s.threads.get_mut(&thread).unwrap().status = "notLoaded");
        let seen = w.worker().observe(11).await.unwrap();
        assert_eq!((seen.sight, seen.at_rest, seen.counted.len()), (Sight::NotLoaded, false, 1));
    }

    #[tokio::test]
    async fn a_turn_still_in_progress_is_working_and_not_counted() {
        let w = World::new().await;
        let thread = w.started().await;
        w.worker().dispatch(11, &thread, "brief-1", "x", None).await.unwrap();
        let seen = w.worker().observe(11).await.unwrap();
        assert_eq!((seen.sight, seen.counted.len(), seen.at_rest), (Sight::Working, 0, false));
        // The thread says idle but its newest turn is not over (a stale status): still working.
        w.daemon.with(|s| s.threads.get_mut(&thread).unwrap().status = "idle");
        assert_eq!(w.worker().observe(11).await.unwrap().sight, Sight::Working);
    }

    /// A run whose brief was taken and ended, observed at rest: its thread.
    async fn rested(w: &World) -> String {
        let thread = w.started().await;
        w.worker().dispatch(11, &thread, "brief-1", "x", None).await.unwrap();
        w.daemon.end_turn(&thread, "completed");
        assert!(w.worker().observe(11).await.unwrap().at_rest);
        thread
    }

    const FU: &str = "fu-0a1b2c3d4e5f";

    #[tokio::test]
    async fn a_follow_up_resumes_the_runs_own_thread_checks_it_idle_and_sends_one_turn() {
        let w = World::new().await;
        let thread = rested(&w).await;
        w.daemon.with(|s| s.threads.get_mut(&thread).unwrap().status = "notLoaded");
        let text = format!("[follow-up {FU} from the user, through bot-hq] More.");
        let sent = w.worker().deliver(11, Path::new(WT), FU, &text, Some("low")).await.unwrap();
        let Dispatched::Accepted { turn } = sent else { panic!("{sent:?}") };
        let calls: Vec<(String, Value)> = w.daemon.with(|s| s.calls.clone());
        let after: Vec<&str> = calls.iter().map(|(m, _)| m.as_str()).skip_while(|m| *m != "thread/resume").collect();
        assert_eq!(after, ["thread/resume", "thread/read", "thread/backgroundTerminals/list", "turn/start"]);
        let resume = &calls.iter().find(|(m, _)| m == "thread/resume").unwrap().1;
        assert_eq!(resume, &serde_json::json!({"threadId": thread, "cwd": WT, "excludeTurns": true}));
        let start = &calls.iter().rev().find(|(m, _)| m == "turn/start").unwrap().1;
        assert_eq!((start["clientUserMessageId"].as_str(), start["input"][0]["text"].as_str(), start["effort"].as_str()), (Some(FU), Some(text.as_str()), Some("low")));
        assert_eq!(w.daemon.calls_of("thread/start"), 1, "a new thread was made");
        assert_eq!((w.field("dispatch_state").await.as_deref(), w.field("active_turn").await, w.field("rested_at").await), (Some("accepted"), Some(turn), None));
        // A second message while that turn is at work: refused, nothing resumed or sent.
        let resumes = w.daemon.calls_of("thread/resume");
        assert!(matches!(w.worker().deliver(11, Path::new(WT), "fu-111111111111", "x", None).await.unwrap(), Dispatched::Refused { code: "not_at_rest", .. }));
        assert_eq!((w.daemon.calls_of("thread/resume"), w.daemon.calls_of("turn/start")), (resumes, 2));
    }

    #[tokio::test]
    async fn a_follow_up_is_refused_unsent_when_the_fresh_read_is_not_at_rest() {
        // A terminal listed after the resume.
        let w = World::new().await;
        let thread = rested(&w).await;
        w.daemon.with(|s| s.threads.get_mut(&thread).unwrap().terminals = vec!["pid-1".into()]);
        assert!(matches!(w.worker().deliver(11, Path::new(WT), FU, "x", None).await.unwrap(), Dispatched::Refused { code: "not_at_rest", .. }));
        assert_eq!(w.daemon.calls_of("turn/start"), 1);
        assert_eq!(w.field("dispatch_state").await.as_deref(), Some("accepted"));
        // The thread at work.
        let w = World::new().await;
        let thread = rested(&w).await;
        w.daemon.with(|s| s.threads.get_mut(&thread).unwrap().status = "active");
        assert!(matches!(w.worker().deliver(11, Path::new(WT), FU, "x", None).await.unwrap(), Dispatched::Refused { code: "not_at_rest", .. }));
        assert_eq!(w.daemon.calls_of("turn/start"), 1);
        // The daemon replaced while it was checked.
        let w = World::new().await;
        rested(&w).await;
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let generation = move || Ok(if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 { "100@boot/1.0" } else { "200@boot/2.0" }.to_string());
        let sent = Worker { generation: &generation, ..w.worker() }.deliver(11, Path::new(WT), FU, "x", None).await.unwrap();
        assert!(matches!(sent, Dispatched::Refused { code: "daemon_replaced", .. }), "{sent:?}");
        assert_eq!(w.daemon.calls_of("turn/start"), 1);
        // A resume held to another posture: refused, and a doubt kept.
        let w = World::new().await;
        rested(&w).await;
        w.daemon.with(|s| s.wrong_posture = true);
        assert!(matches!(w.worker().deliver(11, Path::new(WT), FU, "x", None).await.unwrap(), Dispatched::Refused { code: "worker_thread", .. }));
        assert!(w.field("cleanup_doubt").await.unwrap().contains("posture"));
        assert_eq!(w.daemon.calls_of("turn/start"), 1);
        // Never proven at rest: nothing resumed.
        let w = World::new().await;
        let thread = w.started().await;
        w.worker().dispatch(11, &thread, "brief-1", "x", None).await.unwrap();
        w.daemon.end_turn(&thread, "completed");
        assert!(matches!(w.worker().deliver(11, Path::new(WT), FU, "x", None).await.unwrap(), Dispatched::Refused { code: "not_at_rest", .. }));
        assert_eq!(w.daemon.calls_of("thread/resume"), 0);
    }

    #[tokio::test]
    async fn a_follow_up_whose_answer_was_lost_is_found_by_its_tag_or_left_uncertain() {
        let w = World::new().await;
        let thread = rested(&w).await;
        w.daemon.with(|s| s.lose.insert("turn/start"));
        assert!(matches!(w.worker().deliver(11, Path::new(WT), FU, "x", None).await.unwrap(), Dispatched::Accepted { .. }));
        // Not shown yet: uncertain, and settled by the turn showing at the next observation.
        let w = World::new().await;
        let thread2 = rested(&w).await;
        w.daemon.with(|s| {
            s.lose.insert("turn/start");
            s.stale_turns = 1;
        });
        assert!(matches!(w.worker().deliver(11, Path::new(WT), FU, "x", None).await.unwrap(), Dispatched::Uncertain { .. }));
        assert_eq!(w.field("dispatch_state").await.as_deref(), Some("uncertain"));
        w.daemon.with(|s| s.stale_turns = 0);
        w.worker().observe(11).await.unwrap();
        assert_eq!((w.field("dispatch_state").await.as_deref(), w.field("dispatch_tag").await.as_deref()), (Some("accepted"), Some(FU)));
        let _ = (thread, thread2);
    }
}

#[cfg(test)]
mod fence_tests {
    use super::super::fake::FakeDaemon;
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::sync::Notify;

    async fn world() -> (NativeDb, FakeDaemon, Fences) {
        let db = NativeDb::memory().await.unwrap();
        for row in [
            "INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES ('pilot', '/u/pilot', '/n/pilot', 'git@example.invalid:x/y.git', 'then')",
            "INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (7, 'pilot', 3, 'tasks/003-x.md', 'X', 'running', 'then', 'then')",
            "INSERT INTO runs (id, task_id, name_tag, worktree_path, started_at, runtime) VALUES (11, 7, 'run-1', '/w/pilot/run-1', 'then', 'codex')",
        ] {
            sqlx::query(row).execute(db.pool()).await.unwrap();
        }
        let mut tx = db.begin_writing().await.unwrap();
        record(&mut tx, 11, Path::new("/h/worker"), None, None).await.unwrap();
        tx.commit().await.unwrap();
        (db, FakeDaemon::new(), Fences::default())
    }

    fn steady() -> Result<String, Refusal> {
        Ok("100@boot/1.0".into())
    }

    #[tokio::test]
    async fn a_daemon_replaced_while_the_terminals_are_listed_proves_no_rest() {
        let (db, daemon, fences) = world().await;
        let w = Worker { db: &db, call: &daemon, generation: &steady, fences: &fences };
        let Started::Thread(thread) = w.start_thread(11, Path::new("/w/pilot/run-1"), "m").await.unwrap() else { panic!() };
        w.dispatch(11, &thread, "brief-1", "x", None).await.unwrap();
        daemon.end_turn(&thread, "completed");
        // Before and after the turns read: the same daemon. After the terminal list: another.
        let reads = AtomicUsize::new(0);
        let flips = move || Ok(if reads.fetch_add(1, Ordering::SeqCst) < 2 { "100@boot/1.0" } else { "200@boot/2.0" }.to_string());
        let seen = Worker { generation: &flips, ..w }.observe(11).await.unwrap();
        assert!(!seen.at_rest);
        assert_eq!(seen.counted.len(), 1, "the turn end read under one daemon is counted");
        let (rested, doubt): (Option<String>, Option<String>) = sqlx::query_as("SELECT rested_at, cleanup_doubt FROM codex_runs WHERE run_id = 11").fetch_one(db.pool()).await.unwrap();
        assert!(rested.is_none());
        assert!(doubt.unwrap().contains("terminals"));
        assert_eq!(daemon.calls_of("thread/unsubscribe"), 0);
        // And no later look proves it either.
        let w = Worker { db: &db, call: &daemon, generation: &steady, fences: &fences };
        assert!(!w.observe(11).await.unwrap().at_rest);
    }

    #[tokio::test]
    async fn a_dispatch_waits_for_an_observation_held_up_by_the_daemon() {
        let (db, daemon, fences) = world().await;
        let w = Worker { db: &db, call: &daemon, generation: &steady, fences: &fences };
        let Started::Thread(thread) = w.start_thread(11, Path::new("/w/pilot/run-1"), "m").await.unwrap() else { panic!() };
        let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        daemon.with(|s| s.pause = Some(("thread/read", reached.clone(), release.clone())));
        let observing = w.observe(11);
        let dispatching = async {
            reached.notified().await;
            // The observation waits on the daemon with the run's row read: the dispatch waits for it.
            let held = tokio::time::timeout(std::time::Duration::from_millis(100), w.dispatch(11, &thread, "brief-1", "x", None)).await;
            assert!(held.is_err(), "a dispatch went ahead while an observation of the run was under way");
            release.notify_one();
            w.dispatch(11, &thread, "brief-1", "x", None).await.unwrap()
        };
        let (seen, sent) = tokio::join!(observing, dispatching);
        let seen = seen.unwrap();
        assert!(seen.at_rest, "the observation, with nothing sent yet, ended first");
        assert!(matches!(sent, Dispatched::Accepted { .. }), "{sent:?}");
        // The dispatch's state stands: the observation did not write over it.
        let (state, active): (String, Option<String>) = sqlx::query_as("SELECT dispatch_state, active_turn FROM codex_runs WHERE run_id = 11").fetch_one(db.pool()).await.unwrap();
        assert_eq!(state, "accepted");
        assert!(active.is_some());
        let (rested,): (Option<String>,) = sqlx::query_as("SELECT rested_at FROM codex_runs WHERE run_id = 11").fetch_one(db.pool()).await.unwrap();
        assert!(rested.is_none(), "the dispatch that came after it did not take its rest back");
    }
}
