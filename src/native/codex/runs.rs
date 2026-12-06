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

/// The mark a follow-up's text carries ([`crate::native::hook`]), by which
/// its turn is known when the daemon kept no `clientId`; a brief has none.
pub fn mark_of(tag: &str) -> String {
    if tag.starts_with("fu-") {
        format!("{}{tag} ", crate::native::hook::MARK_OPENS)
    } else {
        String::new()
    }
}

pub struct Worker<'a> {
    pub db: &'a NativeDb,
    pub call: &'a dyn Call,
    pub generation: GenerationNow<'a>,
}

impl Worker<'_> {
    /// Start the run's thread in `worktree` with `model`, check it is held
    /// to the worker's posture, and keep it on the run before anything is
    /// sent to it.
    pub async fn start_thread(&self, run: i64, worktree: &Path, model: &str) -> Result<Started> {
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
        if row.rested_at.is_none() && doubt.is_none() && complete && settled && sight == Sight::Idle && self.no_terminals(&thread).await? {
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
        for _ in 0..protocol::MAX_PAGES {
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
            Self { db, daemon: FakeDaemon::new(), generation, gen_fn: Box::new(move || shared.lock().unwrap().clone()) }
        }

        fn worker(&self) -> Worker<'_> {
            Worker { db: &self.db, call: &self.daemon, generation: &*self.gen_fn }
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
        for i in 0..25 {
            w.daemon.push_turn(&thread, "completed", &format!("t-{i}"));
        }
        let seen = w.worker().observe(11).await.unwrap();
        assert_eq!(seen.counted.len(), 25);
        assert_eq!(seen.counted.last().unwrap().count, 25);
        assert!(w.daemon.calls_of("thread/turns/list") >= 3);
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
}
