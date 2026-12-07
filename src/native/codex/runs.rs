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
    /// When its daemon was found dead while the run was not at rest
    /// ([`lose`]); until a Deliver now continues it, nothing is sent and no
    /// rest or quiet is proven.
    lost_at: Option<String>,
    lost_because: Option<String>,
    lost_survivors: Option<String>,
    /// When a Deliver now continued the lost run ([`Worker::recover`]): the
    /// loss is kept on record (its notice may still be owed), and fences
    /// nothing any more.
    lost_continued_at: Option<String>,
}

impl Row {
    /// What a lost run's refusals and its sight say, while it is lost (not
    /// continued).
    fn lost(&self) -> Option<String> {
        self.lost_at.as_ref().filter(|_| self.lost_continued_at.is_none()).map(|at| lost_text(at, self.lost_because.as_deref(), self.lost_survivors.as_deref()))
    }
}

/// The SQL of a run that is not lost: never lost, or continued since.
pub const NOT_LOST: &str = "(lost_at IS NULL OR lost_continued_at IS NOT NULL)";

/// The words of a lost run (`daemon_lost`), with the census's pids and
/// command lines as recorded, for a controller to relay as they are.
pub fn lost_text(at: &str, because: Option<&str>, survivors: Option<&str>) -> String {
    format!(
        "daemon_lost: the worker daemon was found gone at {at} ({}) while the run was not at rest; what it ran may still run (census: {}); Deliver now restarts the daemon and resumes the thread",
        because.unwrap_or("no reason recorded"),
        survivors.unwrap_or("not made")
    )
}

/// Why a census made to continue a lost run refuses it
/// ([`Worker::recover`]): a process it found (each named by pid and
/// command line), or a census that could not be made. `None`: none found.
pub fn census_refuses(session: u32, made: std::result::Result<Vec<super::census::Survivor>, String>) -> Option<(&'static str, String)> {
    match made {
        Err(why) => Some(("daemon_lost", format!("the census of what the lost daemon (pid {session}) may have left could not be made ({why}); nothing was continued"))),
        Ok(found) if !found.is_empty() => Some((
            "daemon_survivors",
            format!(
                "what the lost daemon (pid {session}) started may still run — census now: {}; nothing was continued. Deliver now continues the run once the census finds none",
                super::census::named(&found)
            ),
        )),
        Ok(_) => None,
    }
}

/// Keep the newest context reading of one of the run's COUNTED turns: of
/// `readings` (the connection's for the run's thread, in the order heard),
/// the one whose turn has the newest receipt on the run (the later heard of
/// two of the same turn), written when that receipt is not older than the
/// one of the reading kept, so an earlier turn's never replaces a later
/// turn's and a later reading of the same turn does. A reading of a turn
/// not counted yet waits for a look after its count; one of another thread
/// never reaches here. Asked at every look, so a reading that raced its
/// turn's count lands at the next; two readings of one turn heard in the
/// same millisecond are told apart by their figures. True when it wrote.
pub async fn keep_context(db: &NativeDb, run: i64, readings: &[super::workers::Usage]) -> Result<bool> {
    let mut newest: Option<(i64, &super::workers::Usage)> = None;
    for reading in readings {
        let receipt: Option<i64> = sqlx::query_scalar(
            "SELECT k.id FROM codex_turns k JOIN codex_runs c ON c.run_id = k.run_id AND c.thread_id = k.thread_id WHERE k.run_id = ? AND k.turn_id = ? ORDER BY k.id DESC LIMIT 1",
        )
        .bind(run)
        .bind(&reading.turn)
        .fetch_optional(db.pool())
        .await?;
        if let Some(receipt) = receipt {
            if newest.is_none_or(|(kept, _)| receipt >= kept) {
                newest = Some((receipt, reading));
            }
        }
    }
    let Some((receipt, reading)) = newest else { return Ok(false) };
    let written = sqlx::query(
        "UPDATE codex_runs SET context_window = ?, context_last_input = ?, context_total = ?, context_turn = ?, context_seen_at = ?
          WHERE run_id = ? AND (context_turn IS NULL
             OR COALESCE((SELECT MAX(k.id) FROM codex_turns k WHERE k.run_id = codex_runs.run_id AND k.turn_id = codex_runs.context_turn), 0) <= ?)
            AND (context_turn IS NOT ? OR context_seen_at IS NOT ? OR context_window IS NOT ? OR context_last_input IS NOT ? OR context_total IS NOT ?)",
    )
    .bind(reading.window)
    .bind(reading.last_input)
    .bind(reading.total)
    .bind(&reading.turn)
    .bind(&reading.seen_at)
    .bind(run)
    .bind(receipt)
    .bind(&reading.turn)
    .bind(&reading.seen_at)
    .bind(reading.window)
    .bind(reading.last_input)
    .bind(reading.total)
    .execute(db.pool())
    .await?;
    Ok(written.rows_affected() == 1)
}

/// The lost daemon's pid of a run (its session, for a census), from the generation it recorded.
pub async fn lost_session(db: &NativeDb, run: i64) -> Result<u32> {
    let generation: Option<String> = sqlx::query_scalar("SELECT lost_generation FROM codex_runs WHERE run_id = ?").bind(run).fetch_optional(db.pool()).await?.flatten();
    Ok(generation.as_deref().and_then(super::census::parse_generation).map_or(0, |(pid, _)| pid))
}

/// What [`lose`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lost {
    pub at: String,
    /// The turn that was at work, counted `interrupted` and provisional.
    pub counted: Option<CountedTurn>,
}

/// A run's daemon was found dead (its process gone: `generation` is the one
/// the run recorded) while the run was not at rest: in ONE transaction, the
/// turn that was at work (the one on record) gets a provisional receipt,
/// `interrupted` with the error `daemon_lost: …`, counted with its outbox
/// row (its saved history settles it later, the count unchanged); a
/// dispatch whose taking is not known stays `uncertain` and no turn is
/// invented for it; the loss, its reason and the census are written, and
/// the run's turn and daemon cleared. Nothing is done when the run is at
/// rest, already lost, or recorded under another daemon by now. Under the
/// run's fence.
pub async fn lose(db: &NativeDb, fences: &Fences, run: i64, generation: &str, because: &str, survivors: &str) -> Result<Option<Lost>> {
    let _fence = fences.of(run).await;
    let row: Row = sqlx::query_as(
        "SELECT thread_id, daemon_generation, dispatch_tag, dispatch_state, active_turn, rested_at, cleanup_doubt, lost_at, lost_because, lost_survivors, lost_continued_at FROM codex_runs WHERE run_id = ?",
    )
    .bind(run)
    .fetch_one(db.pool())
    .await
    .context("reading the Codex run")?;
    if row.lost().is_some() || row.rested_at.is_some() || row.daemon_generation.as_deref() != Some(generation) {
        return Ok(None);
    }
    let at = now();
    let mut losing = db.begin_writing().await?;
    let mut counted = None;
    if let (Some(thread), Some(turn)) = (&row.thread_id, &row.active_turn) {
        let added = sqlx::query(
            "INSERT OR IGNORE INTO codex_turns (run_id, thread_id, turn_id, status, error, daemon_generation, seen_at, provisional) VALUES (?, ?, ?, 'interrupted', ?, ?, ?, 1)",
        )
        .bind(run)
        .bind(thread)
        .bind(turn)
        .bind(format!("daemon_lost: {because}"))
        .bind(generation)
        .bind(&at)
        .execute(&mut *losing)
        .await?
        .rows_affected();
        if added == 1 {
            let count: i64 = sqlx::query_scalar("UPDATE runs SET turn_ends = turn_ends + 1, turn_end_at = ? WHERE id = ? RETURNING turn_ends").bind(&at).bind(run).fetch_one(&mut *losing).await?;
            // What its event says of this very turn end, kept with it whatever its receipt becomes.
            let note = format!("its worker daemon was found gone at {at}; counted interrupted");
            sqlx::query("INSERT INTO codex_turn_outbox (run_id, thread_id, turn_id, count, created_at, note) VALUES (?, ?, ?, ?, ?, ?)")
                .bind(run)
                .bind(thread)
                .bind(turn)
                .bind(count)
                .bind(&at)
                .bind(&note)
                .execute(&mut *losing)
                .await?;
            counted = Some(CountedTurn { turn: turn.clone(), status: "interrupted", count });
        }
    }
    let written = sqlx::query(
        "UPDATE codex_runs SET lost_at = ?, lost_because = ?, lost_generation = ?, lost_survivors = ?, lost_continued_by = NULL, lost_continued_at = NULL,
                active_turn = NULL, daemon_generation = NULL,
                dispatch_state = CASE WHEN dispatch_state IN ('sending', 'sent') THEN 'uncertain' ELSE dispatch_state END
          WHERE run_id = ? AND (lost_at IS NULL OR lost_continued_at IS NOT NULL) AND rested_at IS NULL AND daemon_generation = ?",
    )
    .bind(&at)
    .bind(because)
    .bind(generation)
    .bind(survivors)
    .bind(run)
    .bind(generation)
    .execute(&mut *losing)
    .await?
    .rows_affected();
    if written != 1 {
        losing.rollback().await?;
        return Ok(None);
    }
    // Its notice, owed until the journal answers for this very loss, whatever later losses of the run.
    sqlx::query("INSERT INTO codex_run_losses (run_id, lost_at, because, generation, survivors) VALUES (?, ?, ?, ?, ?)")
        .bind(run)
        .bind(&at)
        .bind(because)
        .bind(generation)
        .bind(survivors)
        .execute(&mut *losing)
        .await?;
    losing.commit().await?;
    Ok(Some(Lost { at, counted }))
}

/// How many times a stop reads the run afresh before it says it was not
/// seen quiet, and how long it waits between two reads.
pub const HALT_READS: usize = if cfg!(test) { 3 } else { 20 };
pub const HALT_PAUSE: std::time::Duration = std::time::Duration::from_millis(if cfg!(test) { 1 } else { 250 });

/// What [`Worker::prove_quiet`] found.
enum Quiet {
    Proven,
    /// Not now: it may be, at a later read.
    NotYet(String),
    /// Never by itself: a doubt stands.
    Never(String),
}

/// What making a run quiet came to ([`Worker::halt`]).
#[derive(Debug, PartialEq, Eq)]
pub enum Halted {
    /// Seen quiet: the turns interrupted and the terminals terminated on the way.
    Quiet { interrupted: Vec<String>, terminated: usize },
    /// Not seen quiet, or what it is cannot be told: never success.
    Unknown { text: String },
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
        // Asked again at the last moment: the thread's start and the fence were waited on.
        if let Err(no_longer) = crate::native::asked::still().await {
            return Ok(Dispatched::Refused { code: NO_LONGER_ASKED, text: format!("{no_longer:#}") });
        }
        let generation = match (self.generation)() {
            Ok(generation) => generation,
            Err((code, text)) => return Ok(Dispatched::Refused { code, text }),
        };
        self.send_turn(run, thread, &generation, tag, text, effort).await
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
            "SELECT thread_id, daemon_generation, dispatch_tag, dispatch_state, active_turn, rested_at, cleanup_doubt, lost_at, lost_because, lost_survivors, lost_continued_at FROM codex_runs WHERE run_id = ?",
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
        self.send_turn(run, &thread, &before, tag, text, effort).await
    }

    /// The sending of [`Self::dispatch`] and [`Self::deliver`], under the
    /// fence its caller holds. `generation` is the daemon generation the
    /// caller verified for this send: it is recorded with the sending, so the
    /// observations after it compare against the daemon the turn went to. It
    /// may differ from the one recorded only when the run's rest is proven (a
    /// daemon replaced while the run was at rest left nothing of it running);
    /// otherwise the send is refused, and the observation's doubt stands.
    async fn send_turn(&self, run: i64, thread: &str, generation: &str, tag: &str, text: &str, effort: Option<&str>) -> Result<Dispatched> {
        let fenced = sqlx::query(
            "UPDATE codex_runs SET dispatch_tag = ?, dispatch_state = 'sending', dispatch_at = ?, active_turn = NULL, rested_at = NULL, unsubscribed_at = NULL,
                    daemon_generation = ?
              WHERE run_id = ? AND thread_id = ? AND cleanup_doubt IS NULL
                AND (dispatch_state = 'none' OR (dispatch_state = 'accepted' AND active_turn IS NULL))
                AND (rested_at IS NOT NULL OR daemon_generation IS ?) AND removal IS NULL AND (lost_at IS NULL OR lost_continued_at IS NOT NULL)",
        )
        .bind(tag)
        .bind(now())
        .bind(generation)
        .bind(run)
        .bind(thread)
        .bind(generation)
        .execute(self.db.pool())
        .await?
        .rows_affected();
        if fenced != 1 {
            let text = "the run's thread is not its own, its last dispatch is not settled, a doubt about it stands, its daemon was replaced while it was not at rest or was lost, or its removal is under way".to_string();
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
            "SELECT thread_id, daemon_generation, dispatch_tag, dispatch_state, active_turn, rested_at, cleanup_doubt, lost_at, lost_because, lost_survivors, lost_continued_at FROM codex_runs WHERE run_id = ?",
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
        // A provisional receipt (a turn a lost daemon was running) is no checkpoint: the read goes past it.
        let known: Vec<String> =
            sqlx::query_scalar("SELECT turn_id FROM codex_turns WHERE run_id = ? AND thread_id = ? AND provisional = 0").bind(run).bind(&thread).fetch_all(self.db.pool()).await?;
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
        // A lost daemon's run: what its saved history shows not over is no turn at work (its daemon is
        // gone); nothing of it is at work until a Deliver now continues it.
        let lost = row.lost();
        let active = turns.iter().find(|turn| turn.status.ended().is_none()).map(|turn| turn.id.clone()).filter(|_| lost.is_none());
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
            if added == 0 {
                // Counted before as a lost daemon's provisional turn: its saved history settles it, the count unchanged.
                sqlx::query(
                    "UPDATE codex_turns SET status = ?, error = ?, client_message_id = COALESCE(client_message_id, ?), daemon_generation = ?, seen_at = ?, provisional = 0
                      WHERE run_id = ? AND thread_id = ? AND turn_id = ? AND provisional = 1",
                )
                .bind(status)
                .bind(&turn.error)
                .bind(&turn.client_id)
                .bind(&before)
                .bind(&at)
                .bind(run)
                .bind(&thread)
                .bind(&turn.id)
                .execute(&mut *counting)
                .await?;
            }
            if added == 1 {
                let count: i64 = sqlx::query_scalar("UPDATE runs SET turn_ends = turn_ends + 1, turn_end_at = ? WHERE id = ? RETURNING turn_ends")
                    .bind(&at)
                    .bind(run)
                    .fetch_one(&mut *counting)
                    .await?;
                // And in the outbox, in the same transaction: said and acknowledged through the journal.
                sqlx::query("INSERT INTO codex_turn_outbox (run_id, thread_id, turn_id, count, created_at) VALUES (?, ?, ?, ?, ?)")
                    .bind(run)
                    .bind(&thread)
                    .bind(&turn.id)
                    .bind(count)
                    .bind(&at)
                    .execute(&mut *counting)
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
        let dispatched_open = dispatched_turn.filter(|turn| !ended(turn)).filter(|_| lost.is_none());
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

        if let Some(lost) = lost {
            return Ok(Observed { sight: Sight::Unknown(lost), counted, at_rest: false });
        }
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

    /// Prove the rest of a run whose thread its daemon no longer holds
    /// loaded (its turns ended while no client was connected, and the daemon
    /// let the thread go): an observation cannot list a thread's terminals
    /// unless it is loaded, so the thread is resumed in `worktree` (the
    /// run's own, proven by the caller; held to the worker's posture), then
    /// read idle with no turn of the newest at work and its terminal list,
    /// read to its end, empty, all under the daemon generation that last
    /// observed it; only then is its rest written and the thread let go of
    /// again. Under the run's fence; refused (with why, nothing written but
    /// a posture doubt) when the run is not one whose rest is owed: its rest
    /// already proven, a doubt, a dispatch not settled, a turn on record not
    /// ended, or a daemon replaced since it was observed.
    pub async fn prove_unloaded_rest(&self, run: i64, worktree: &Path) -> Result<std::result::Result<(), String>> {
        let _fence = self.fences.of(run).await;
        let row: Row = sqlx::query_as(
            "SELECT thread_id, daemon_generation, dispatch_tag, dispatch_state, active_turn, rested_at, cleanup_doubt, lost_at, lost_because, lost_survivors, lost_continued_at FROM codex_runs WHERE run_id = ?",
        )
        .bind(run)
        .fetch_one(self.db.pool())
        .await
        .context("reading the Codex run")?;
        let Some(thread) = row.thread_id.clone() else { return Ok(Err("the run has no thread".into())) };
        if row.rested_at.is_some() {
            return Ok(Ok(()));
        }
        // A removal under way, or a run ended: the worktree the caller proved may be going.
        let (removal, ended): (Option<String>, bool) =
            sqlx::query_as("SELECT c.removal, r.ended_at IS NOT NULL FROM codex_runs c JOIN runs r ON r.id = c.run_id WHERE c.run_id = ?").bind(run).fetch_one(self.db.pool()).await?;
        if removal.is_some() || ended {
            return Ok(Err("the run has ended, or its removal is under way".into()));
        }
        if let Some(doubt) = &row.cleanup_doubt {
            return Ok(Err(format!("a doubt about the run stands: {doubt}")));
        }
        if let Some(lost) = row.lost() {
            return Ok(Err(lost));
        }
        if !matches!(row.dispatch_state.as_str(), "none" | "accepted") || row.active_turn.is_some() {
            return Ok(Err("the run's last dispatch is not settled, or a turn of it is not seen ended".into()));
        }
        let before = match (self.generation)() {
            Ok(generation) => generation,
            Err((_, why)) => return Ok(Err(why)),
        };
        if row.daemon_generation.as_deref() != Some(before.as_str()) {
            return Ok(Err(format!("the daemon is {before}, not the one that last observed the run ({:?})", row.daemon_generation)));
        }
        match self.status(&thread).await {
            Ok(ThreadStatus::NotLoaded) => {}
            Ok(other) => return Ok(Err(format!("the thread is {}, not unloaded", other.word()))),
            Err(failed) => return Ok(Err(format!("{failed:#}"))),
        }
        match self.call.call("thread/resume", protocol::thread_resume(&thread, worktree)).await {
            Ok(answer) => match super::daemon::check_thread(&answer, worktree) {
                Ok(named) if named == thread => {}
                Ok(named) => return Ok(Err(format!("resuming {thread} answered for thread {named}"))),
                Err((_, text)) => {
                    self.doubt(run, &format!("the resumed thread's posture was refused: {text}")).await?;
                    return Ok(Err(text));
                }
            },
            Err(failure) => return Ok(Err(format!("the thread could not be resumed to list its terminals: {failure}"))),
        }
        match self.status(&thread).await {
            Ok(ThreadStatus::Idle) => {}
            Ok(other) => return Ok(Err(format!("the resumed thread is {}, not idle", other.word()))),
            Err(failed) => return Ok(Err(format!("{failed:#}"))),
        }
        let newest = match self.call.call("thread/turns/list", protocol::turns_list(&thread, None)).await.map_err(anyhow::Error::from).and_then(|page| protocol::read_turns(&page)) {
            Ok((turns, _)) => turns,
            Err(failed) => return Ok(Err(format!("{failed:#}"))),
        };
        if let Some(open) = newest.iter().find(|turn| turn.status.ended().is_none()) {
            return Ok(Err(format!("turn {} of the resumed thread is not over", open.id)));
        }
        if !self.no_terminals(&thread).await? {
            return Ok(Err("the resumed thread lists a background terminal, or its list could not be read to its end".into()));
        }
        let after = (self.generation)();
        if after.as_ref().ok() != Some(&before) {
            let why = format!("the daemon changed from {before} to {after:?} while the run's terminals were listed; what the old one started is not listed");
            self.doubt(run, &why).await?;
            return Ok(Err(why));
        }
        let let_go = self.call.call("thread/unsubscribe", protocol::thread_unsubscribe(&thread)).await.is_ok();
        let at = now();
        let written = sqlx::query(
            "UPDATE codex_runs SET rested_at = ?, unsubscribed_at = CASE WHEN ? THEN ? END
              WHERE run_id = ? AND rested_at IS NULL AND cleanup_doubt IS NULL AND active_turn IS NULL AND dispatch_state IN ('none', 'accepted') AND daemon_generation = ?
                AND removal IS NULL AND (lost_at IS NULL OR lost_continued_at IS NOT NULL) AND run_id IN (SELECT id FROM runs WHERE ended_at IS NULL)",
        )
        .bind(&at)
        .bind(let_go)
        .bind(&at)
        .bind(run)
        .bind(&before)
        .execute(self.db.pool())
        .await?
        .rows_affected();
        Ok(if written == 1 { Ok(()) } else { Err("the run changed while its rest was proven".into()) })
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

    /// Make the run quiet (stop, Deliver now, a pause): under its fence,
    /// every turn of its thread that is not over (the one on record, and any
    /// the newest turns show) is interrupted by its exact id, and every
    /// listed background terminal terminated; then, read afresh (for up to
    /// [`HALT_READS`] reads, [`HALT_PAUSE`] apart), the thread is idle or not
    /// loaded, no turn of the newest is at work, and its terminal list,
    /// read to its end, is empty, under one daemon generation. Only that is
    /// [`Halted::Quiet`]; anything else is [`Halted::Unknown`], never quiet.
    /// A thread that is not loaded is resumed in `worktree` (the run's
    /// own, proven by the caller) to have its terminals listed, unless its
    /// rest was proven under this very daemon and nothing was sent since.
    pub async fn halt(&self, run: i64, worktree: Option<&Path>) -> Result<Halted> {
        let _fence = self.fences.of(run).await;
        let row: Row = sqlx::query_as(
            "SELECT thread_id, daemon_generation, dispatch_tag, dispatch_state, active_turn, rested_at, cleanup_doubt, lost_at, lost_because, lost_survivors, lost_continued_at FROM codex_runs WHERE run_id = ?",
        )
        .bind(run)
        .fetch_one(self.db.pool())
        .await
        .context("reading the Codex run")?;
        let unknown = |text: String| Ok(Halted::Unknown { text });
        // A lost daemon's run: nothing of the dead daemon's can be stopped through a daemon.
        if let Some(lost) = row.lost() {
            return unknown(lost);
        }
        let Some(thread) = row.thread_id.clone() else {
            return match (&row.cleanup_doubt, row.dispatch_state.as_str()) {
                (None, "none") => Ok(Halted::Quiet { interrupted: vec![], terminated: 0 }),
                (doubt, _) => unknown(format!("the run has no thread on record, and one may exist: {}", doubt.as_deref().unwrap_or("its start is not settled"))),
            };
        };
        let before = match (self.generation)() {
            Ok(generation) => generation,
            Err((_, why)) => return unknown(why),
        };
        let status = match self.status(&thread).await {
            Ok(status) => status,
            Err(failed) => return unknown(format!("{failed:#}")),
        };
        if status == ThreadStatus::NotLoaded {
            let proven_rest = row.rested_at.is_some() && row.cleanup_doubt.is_none() && row.daemon_generation.as_deref() == Some(before.as_str());
            if proven_rest {
                return match self.prove_quiet(run, worktree).await? {
                    Quiet::Proven => Ok(Halted::Quiet { interrupted: vec![], terminated: 0 }),
                    Quiet::Never(why) | Quiet::NotYet(why) => unknown(why),
                };
            }
            let Some(worktree) = worktree else {
                return unknown("the thread is not loaded and the run's worktree is not proven, so its terminals cannot be listed".into());
            };
            match self.call.call("thread/resume", protocol::thread_resume(&thread, worktree)).await {
                Ok(answer) => match super::daemon::check_thread(&answer, worktree) {
                    Ok(named) if named == thread => {}
                    Ok(named) => return unknown(format!("resuming {thread} answered for {named}")),
                    Err((_, text)) => {
                        self.doubt(run, &format!("the resumed thread's posture was refused: {text}")).await?;
                        return unknown(text);
                    }
                },
                Err(failure) => return unknown(format!("the thread could not be resumed to list its terminals: {failure}")),
            }
        }
        // Every turn not over: the one on record, and any of the newest.
        let mut open: Vec<String> = row.active_turn.iter().cloned().collect();
        if let Ok(page) = self.call.call("thread/turns/list", protocol::turns_list(&thread, None)).await {
            if let Ok((turns, _)) = protocol::read_turns(&page) {
                open.extend(turns.into_iter().filter(|turn| turn.status.ended().is_none()).map(|turn| turn.id));
            }
        }
        open.sort();
        open.dedup();
        let mut interrupted = Vec::new();
        for turn in &open {
            if self.call.call("turn/interrupt", protocol::turn_interrupt(&thread, turn)).await.is_ok() {
                interrupted.push(turn.clone());
            }
        }
        let mut terminated = 0;
        let mut cursor = None::<String>;
        for _ in 0..protocol::MAX_PAGES {
            let Ok(page) = self.call.call("thread/backgroundTerminals/list", protocol::terminals_list(&thread, cursor.as_deref())).await else { break };
            let Ok((terminals, next)) = protocol::read_terminals(&page) else { break };
            for terminal in terminals {
                if self.call.call("thread/backgroundTerminals/terminate", protocol::terminal_terminate(&thread, &terminal.process_id)).await.is_ok() {
                    terminated += 1;
                }
            }
            match next {
                None => break,
                Some(next) => cursor = Some(next),
            }
        }
        // Read afresh until it is quiet, or for as long as a stop is given to settle.
        let mut last = String::new();
        for read in 0..HALT_READS {
            if read > 0 {
                tokio::time::sleep(HALT_PAUSE).await;
            }
            match self.prove_quiet(run, worktree).await? {
                Quiet::Proven => return Ok(Halted::Quiet { interrupted, terminated }),
                Quiet::Never(why) => return unknown(why),
                Quiet::NotYet(why) => last = why,
            }
        }
        unknown(format!("it was told to stop, and was not seen quiet: {last}"))
    }

    /// Whether the run is quiet now, read afresh (a removal, a release ask
    /// it): `None` when it is proven ([`Self::prove_quiet`]), else why not.
    pub async fn quiet_now(&self, run: i64, worktree: Option<&Path>) -> Result<Option<String>> {
        let _fence = self.fences.of(run).await;
        Ok(match self.prove_quiet(run, worktree).await? {
            Quiet::Proven => None,
            Quiet::Never(why) | Quiet::NotYet(why) => Some(why),
        })
    }

    /// Claim the run's removal (`removal = 'worktree_removing'`) in the
    /// same hold of its fence as the proof that it is quiet, so that no
    /// dispatch or resume comes between the proof and the claim: `None`
    /// when it is claimed, else why not (nothing written but a doubt the
    /// proof may keep). A lost run is never quiet, so never claimed.
    pub async fn claim_removal(&self, run: i64, worktree: Option<&Path>) -> Result<Option<String>> {
        let _fence = self.fences.of(run).await;
        if let Quiet::Never(why) | Quiet::NotYet(why) = self.prove_quiet(run, worktree).await? {
            return Ok(Some(why));
        }
        let claimed = sqlx::query("UPDATE codex_runs SET removal = 'worktree_removing' WHERE run_id = ? AND removal IS NULL AND (lost_at IS NULL OR lost_continued_at IS NOT NULL)")
            .bind(run)
            .execute(self.db.pool())
            .await?
            .rows_affected();
        Ok(if claimed == 1 { None } else { Some("the run's removal is under way already, or the run was lost meanwhile".into()) })
    }

    /// Continue a lost run (Deliver now; the daemon this worker reaches was
    /// started for it): under the run's fence, a census made now
    /// (`census(session)`, the lost daemon's pid as the session) finds
    /// nothing of what the lost daemon may have left, or nothing is
    /// continued (a census that cannot be made refuses too); the run's own
    /// thread is resumed in `worktree` (the run's, proven by the caller;
    /// held to the worker's posture) under one daemon generation, never a
    /// new thread; then the loss is marked continued by `by` (kept on
    /// record, its notice still owed if it is) and the run recorded under
    /// this daemon, not at rest: its rest is the next observation's to prove.
    /// `Ok(Ok(()))` too when the run is not lost.
    pub async fn recover(
        &self,
        run: i64,
        worktree: &Path,
        by: &str,
        census: &(dyn Fn(u32) -> std::result::Result<Vec<super::census::Survivor>, String> + Sync),
    ) -> Result<std::result::Result<(), (&'static str, String)>> {
        let _fence = self.fences.of(run).await;
        let row: Row = sqlx::query_as(
            "SELECT thread_id, daemon_generation, dispatch_tag, dispatch_state, active_turn, rested_at, cleanup_doubt, lost_at, lost_because, lost_survivors, lost_continued_at FROM codex_runs WHERE run_id = ?",
        )
        .bind(run)
        .fetch_one(self.db.pool())
        .await
        .context("reading the Codex run")?;
        if row.lost().is_none() {
            return Ok(Ok(()));
        }
        let lost_at = row.lost_at.clone().unwrap_or_default();
        let Some(thread) = row.thread_id.clone() else {
            return Ok(Err(("daemon_lost", "the lost run has no thread on record to resume; nothing was continued".into())));
        };
        let session = lost_session(self.db, run).await?;
        if let Some(refused) = census_refuses(session, census(session)) {
            return Ok(Err(refused));
        }
        let before = match (self.generation)() {
            Ok(generation) => generation,
            Err((code, why)) => return Ok(Err((code, format!("{why}; nothing was continued")))),
        };
        // Whoever asked may have lost the word while the daemon was started, the fence waited on
        // and the census made: asked at the resume itself, with nothing awaited after it.
        if let Err(no_longer) = crate::native::asked::still().await {
            return Ok(Err((NO_LONGER_ASKED, format!("{no_longer:#}; nothing was continued"))));
        }
        match self.call.call("thread/resume", protocol::thread_resume(&thread, worktree)).await {
            Ok(answer) => match super::daemon::check_thread(&answer, worktree) {
                Ok(named) if named == thread => {}
                Ok(named) => return Ok(Err(("thread_not_resumed", format!("resuming {thread} answered for thread {named}; nothing was continued, and no new thread is made")))),
                Err((_, text)) => {
                    self.doubt(run, &format!("the resumed thread's posture was refused: {text}")).await?;
                    return Ok(Err(("thread_not_resumed", format!("{text}; nothing was continued"))));
                }
            },
            Err(failure) => {
                let text = format!("the run's thread {thread} could not be resumed ({failure}); nothing was continued, and no new thread is made");
                return Ok(Err(("thread_not_resumed", text)));
            }
        }
        let after = (self.generation)();
        if after.as_ref().ok() != Some(&before) {
            return Ok(Err(("daemon_replaced", format!("the daemon changed from {before} to {after:?} while the thread was resumed; nothing was continued"))));
        }
        // And while the thread was resumed: the loss is not lifted for whoever may no longer ask.
        if let Err(no_longer) = crate::native::asked::still().await {
            return Ok(Err((NO_LONGER_ASKED, format!("{no_longer:#}; the thread was resumed, and the run was not continued: it stays lost"))));
        }
        let written = sqlx::query(
            "UPDATE codex_runs SET lost_continued_by = ?, lost_continued_at = ?, daemon_generation = ?, active_turn = NULL, rested_at = NULL
              WHERE run_id = ? AND lost_at = ? AND lost_continued_at IS NULL",
        )
        .bind(by)
        .bind(now())
        .bind(&before)
        .bind(run)
        .bind(&lost_at)
        .execute(self.db.pool())
        .await?
        .rows_affected();
        Ok(if written == 1 { Ok(()) } else { Err(("daemon_lost", "the run changed while it was continued; nothing was continued".into())) })
    }

    /// The one proof that a run is quiet (a stop, a removal, a release),
    /// under the fence its caller holds; fail-closed:
    /// - no doubt stands on the run (a doubt is never read past);
    /// - its last dispatch is settled, or its turn is found by its tag among
    ///   the newest and has ended (then it is settled here);
    /// - the daemon is the one that last observed it, unless it was proven
    ///   at rest under that one (a daemon replaced while it was not at rest
    ///   does not list what the old one started: a doubt is kept, and it is
    ///   never quiet);
    /// - its thread is idle with no turn of the newest at work, and its
    ///   terminal list, read to its end, empty; or not loaded, with its rest
    ///   proven under this very daemon and nothing sent since, or resumed in
    ///   the proven `worktree` and then read so;
    /// - the daemon's generation the same from the first read to the last.
    async fn prove_quiet(&self, run: i64, worktree: Option<&Path>) -> Result<Quiet> {
        let row: Row = sqlx::query_as(
            "SELECT thread_id, daemon_generation, dispatch_tag, dispatch_state, active_turn, rested_at, cleanup_doubt, lost_at, lost_because, lost_survivors, lost_continued_at FROM codex_runs WHERE run_id = ?",
        )
        .bind(run)
        .fetch_one(self.db.pool())
        .await
        .context("reading the Codex run")?;
        if let Some(doubt) = &row.cleanup_doubt {
            return Ok(Quiet::Never(format!("a doubt about the run stands: {doubt}")));
        }
        if let Some(lost) = row.lost() {
            return Ok(Quiet::Never(lost));
        }
        let Some(thread) = row.thread_id.clone() else {
            return Ok(if row.dispatch_state == "none" { Quiet::Proven } else { Quiet::Never("the run has no thread on record, and one may exist".into()) });
        };
        let before = match (self.generation)() {
            Ok(generation) => generation,
            Err((_, why)) => return Ok(Quiet::NotYet(why)),
        };
        if row.daemon_generation.as_deref().is_some_and(|was| was != before) && row.rested_at.is_none() {
            let why = format!("the daemon changed from {} to {before} while the run was not at rest; what the old one started is not listed", row.daemon_generation.as_deref().unwrap_or_default());
            self.doubt(run, &why).await?;
            return Ok(Quiet::Never(why));
        }
        let mut status = match self.status(&thread).await {
            Ok(status) => status,
            Err(failed) => return Ok(Quiet::NotYet(format!("{failed:#}"))),
        };
        if status == ThreadStatus::NotLoaded {
            let proven_rest = row.rested_at.is_some() && row.daemon_generation.as_deref() == Some(before.as_str()) && matches!(row.dispatch_state.as_str(), "none" | "accepted");
            if proven_rest {
                return Ok(Quiet::Proven);
            }
            let Some(worktree) = worktree else {
                return Ok(Quiet::NotYet("its thread is not loaded and its rest is not proven, and its worktree is not proven to resume it in".into()));
            };
            match self.call.call("thread/resume", protocol::thread_resume(&thread, worktree)).await {
                Ok(answer) => match super::daemon::check_thread(&answer, worktree) {
                    Ok(named) if named == thread => {}
                    Ok(named) => return Ok(Quiet::Never(format!("resuming {thread} answered for {named}"))),
                    Err((_, text)) => {
                        self.doubt(run, &format!("the resumed thread's posture was refused: {text}")).await?;
                        return Ok(Quiet::Never(text));
                    }
                },
                Err(failure) => return Ok(Quiet::NotYet(format!("the thread could not be resumed to be read: {failure}"))),
            }
            status = match self.status(&thread).await {
                Ok(status) => status,
                Err(failed) => return Ok(Quiet::NotYet(format!("{failed:#}"))),
            };
        }
        let turns = match self.call.call("thread/turns/list", protocol::turns_list(&thread, None)).await.map_err(anyhow::Error::from).and_then(|page| protocol::read_turns(&page)) {
            Ok((turns, _)) => turns,
            Err(failed) => return Ok(Quiet::NotYet(format!("{failed:#}"))),
        };
        if let Some(turn) = turns.iter().find(|turn| turn.status.ended().is_none()) {
            return Ok(Quiet::NotYet(format!("turn {} is at work", turn.id)));
        }
        if let Some(active) = &row.active_turn {
            if !turns.iter().any(|turn| &turn.id == active) {
                return Ok(Quiet::NotYet(format!("turn {active}, the one on record, is not among the newest turns to be seen ended")));
            }
        }
        if !matches!(row.dispatch_state.as_str(), "none" | "accepted") {
            let tag = row.dispatch_tag.clone().unwrap_or_default();
            match turns.iter().find(|turn| turn.sent_as(&tag, &mark_of(&tag))) {
                Some(turn) => {
                    sqlx::query("UPDATE codex_runs SET dispatch_state = 'accepted', active_turn = NULL WHERE run_id = ? AND dispatch_tag = ?").bind(run).bind(&tag).execute(self.db.pool()).await?;
                    tracing::info!(run, turn = %turn.id, "a Codex dispatch whose answer was lost was found, ended, at a stop");
                }
                None => return Ok(Quiet::NotYet(format!("its last message ({tag}) is not known to have been taken or not; it may yet start a turn"))),
            }
        }
        if status != ThreadStatus::Idle {
            return Ok(Quiet::NotYet(format!("its thread is {}", status.word())));
        }
        if !self.no_terminals(&thread).await? {
            return Ok(Quiet::NotYet("a background terminal is still listed, or the list could not be read to its end".into()));
        }
        let after = (self.generation)();
        if after.as_ref().ok() != Some(&before) {
            let why = format!("the daemon changed from {before} to {after:?} while the run was read; what the old one started is not listed");
            self.doubt(run, &why).await?;
            return Ok(Quiet::Never(why));
        }
        Ok(Quiet::Proven)
    }

    /// Archive the run's thread (its removal's last step with the daemon).
    /// A thread the daemon already lists as archived (an archive before
    /// whose answer was lost) is not archived again; one whose archive is
    /// refused or unanswered is looked for among the archived once more.
    /// `Err((true, why))` when it is not known whether it was archived,
    /// `Err((false, why))` when the archive was refused and it is not listed
    /// archived.
    pub async fn archive(&self, run: i64) -> Result<std::result::Result<(), (bool, String)>> {
        let _fence = self.fences.of(run).await;
        let thread: Option<String> = sqlx::query_scalar("SELECT thread_id FROM codex_runs WHERE run_id = ?").bind(run).fetch_one(self.db.pool()).await?;
        let Some(thread) = thread else { return Ok(Ok(())) };
        if let Ok(true) = self.archived(&thread).await {
            return Ok(Ok(()));
        }
        let failure = match self.call.call("thread/archive", protocol::thread_archive(&thread)).await {
            Ok(_) => return Ok(Ok(())),
            Err(failure) => failure,
        };
        Ok(match self.archived(&thread).await {
            Ok(true) => Ok(()),
            Ok(false) => Err((failure.outcome_unknown(), failure.to_string())),
            Err(unread) => Err((true, format!("{failure}; the archived threads could not be read: {unread:#}"))),
        })
    }

    /// Whether the daemon offers `model` (`model/list`, every page, hidden
    /// models included): `thread/start` takes a model it does not list
    /// without a word, and the turn fails later. `Err` is what refuses the
    /// start: the model is not listed, or the list could not be read.
    pub async fn model_listed(&self, model: &str, effort: Option<&str>) -> std::result::Result<(), Refusal> {
        let mut cursor: Option<String> = None;
        for _ in 0..protocol::MAX_TURN_PAGES {
            let page = self.call.call("model/list", protocol::model_list(cursor.as_deref())).await.map_err(|failed| ("model_list_failed", format!("the worker daemon's models could not be read: {failed}")))?;
            let (listed, next) = protocol::read_models(&page).map_err(|failed| ("model_list_failed", format!("{failed:#}")))?;
            if let Some(found) = listed.iter().find(|listed| listed.names.iter().any(|name| name == model)) {
                // The effort asked must be one the daemon lists for this model: Claude's words are not Codex's.
                let Some(effort) = effort else { return Ok(()) };
                return match &found.efforts {
                    Some(efforts) if efforts.iter().any(|offered| offered == effort) => Ok(()),
                    Some(efforts) => Err(("effort_not_offered", format!("the worker daemon offers `{model}` at {}, not at `{effort}`", efforts.join(", ")))),
                    None => Err(("model_list_failed", format!("the worker daemon lists no efforts for `{model}`, so `{effort}` cannot be checked"))),
                };
            }
            match next {
                Some(next) => cursor = Some(next),
                None => return Err(("model_not_listed", format!("the worker daemon does not offer the model `{model}`"))),
            }
        }
        Err(("model_list_failed", "the worker daemon's model list did not end".into()))
    }

    /// Whether the daemon lists `thread` among its archived threads.
    async fn archived(&self, thread: &str) -> Result<bool> {
        let answer = self.call.call("thread/list", protocol::archived_list(thread)).await?;
        protocol::lists_thread(&answer, thread)
    }

    async fn status(&self, thread: &str) -> Result<ThreadStatus> {
        let read = self.call.call("thread/read", protocol::thread_read(thread)).await?;
        protocol::read_status(&read, thread)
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

    /// The rest of a run whose thread was let go while no client was
    /// connected is proven only by a resume in its worktree, read idle with
    /// nothing listed under the daemon that observed it; never past a
    /// terminal, a replaced daemon, a turn on record not ended or a posture
    /// refused (which leaves a doubt).
    #[tokio::test]
    async fn an_unloaded_threads_rest_is_proven_only_by_a_resume_that_finds_nothing_at_work() {
        let unloaded = |w: &World, thread: &str| w.daemon.with(|s| s.threads.get_mut(thread).unwrap().status = "notLoaded");
        // The turn ends while nobody is connected, and the thread is let go.
        let w = World::new().await;
        let thread = w.started().await;
        w.worker().dispatch(11, &thread, "brief-1", "x", None).await.unwrap();
        w.daemon.end_turn(&thread, "completed");
        unloaded(&w, &thread);
        let seen = w.worker().observe(11).await.unwrap();
        assert_eq!((seen.sight, seen.counted.len(), seen.at_rest), (Sight::NotLoaded, 1, false));
        // A terminal listed once it is resumed: not proven; nothing written.
        w.daemon.with(|s| s.threads.get_mut(&thread).unwrap().terminals = vec!["pid-1".into()]);
        assert!(w.worker().prove_unloaded_rest(11, Path::new(WT)).await.unwrap().is_err());
        assert_eq!(w.field("rested_at").await, None);
        // Under another daemon than the one that observed it: not even resumed.
        w.daemon.with(|s| s.threads.get_mut(&thread).unwrap().terminals.clear());
        unloaded(&w, &thread);
        let resumes = w.daemon.calls_of("thread/resume");
        w.replace_daemon("200@boot/2.0");
        assert!(w.worker().prove_unloaded_rest(11, Path::new(WT)).await.unwrap().unwrap_err().contains("not the one that last observed"));
        assert_eq!(w.daemon.calls_of("thread/resume"), resumes);
        w.replace_daemon("100@boot/1.0");
        // Proven: resumed in the worktree, idle, nothing listed; let go of again.
        w.worker().prove_unloaded_rest(11, Path::new(WT)).await.unwrap().unwrap();
        assert!(w.field("rested_at").await.is_some());
        assert_eq!(w.daemon.calls_of("thread/resume"), resumes + 1);
        assert_eq!(w.daemon.with(|s| s.calls.last().unwrap().0.clone()), "thread/unsubscribe");
        // Proven already: nothing more is asked of the daemon.
        let calls = w.daemon.with(|s| s.calls.len());
        w.worker().prove_unloaded_rest(11, Path::new(WT)).await.unwrap().unwrap();
        assert_eq!(w.daemon.with(|s| s.calls.len()), calls);

        // A removal under way: refused before any resume, its worktree may be going.
        let w = World::new().await;
        let thread = w.started().await;
        w.worker().dispatch(11, &thread, "brief-1", "x", None).await.unwrap();
        w.daemon.end_turn(&thread, "completed");
        unloaded(&w, &thread);
        w.worker().observe(11).await.unwrap();
        sqlx::query("UPDATE codex_runs SET removal = 'worktree_removing' WHERE run_id = 11").execute(w.db.pool()).await.unwrap();
        assert!(w.worker().prove_unloaded_rest(11, Path::new(WT)).await.unwrap().unwrap_err().contains("removal"));
        assert_eq!((w.daemon.calls_of("thread/resume"), w.field("rested_at").await), (0, None));

        // A turn on record not seen ended: refused before any resume.
        let w = World::new().await;
        let thread = w.started().await;
        w.worker().dispatch(11, &thread, "brief-1", "x", None).await.unwrap();
        unloaded(&w, &thread);
        assert!(w.worker().prove_unloaded_rest(11, Path::new(WT)).await.unwrap().is_err());
        assert_eq!(w.daemon.calls_of("thread/resume"), 0);

        // The resumed thread held to another posture: a doubt, never a rest.
        let w = World::new().await;
        let thread = w.started().await;
        w.worker().dispatch(11, &thread, "brief-1", "x", None).await.unwrap();
        w.daemon.end_turn(&thread, "completed");
        unloaded(&w, &thread);
        w.worker().observe(11).await.unwrap();
        w.daemon.with(|s| s.wrong_posture = true);
        assert!(w.worker().prove_unloaded_rest(11, Path::new(WT)).await.unwrap().is_err());
        assert!(w.field("cleanup_doubt").await.is_some());
        assert_eq!(w.field("rested_at").await, None);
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
    async fn a_stop_interrupts_the_exact_turn_terminates_listed_terminals_and_sees_the_run_quiet() {
        let w = World::new().await;
        let thread = w.started().await;
        let Dispatched::Accepted { turn } = w.worker().dispatch(11, &thread, "brief-1", "x", None).await.unwrap() else { panic!() };
        w.daemon.with(|s| s.threads.get_mut(&thread).unwrap().terminals = vec!["pid-1".into(), "pid-2".into()]);
        let halted = w.worker().halt(11, Some(Path::new(WT))).await.unwrap();
        assert_eq!(halted, Halted::Quiet { interrupted: vec![turn.clone()], terminated: 2 });
        let interrupt = w.daemon.with(|s| s.calls.iter().find(|(m, _)| m == "turn/interrupt").unwrap().1.clone());
        assert_eq!(interrupt, serde_json::json!({"threadId": thread, "turnId": turn}));
        assert!(w.worker().quiet_now(11, Some(Path::new(WT))).await.unwrap().is_none());
        // The interrupted turn is counted as any turn end, and the run comes to rest.
        let seen = w.worker().observe(11).await.unwrap();
        assert_eq!((seen.counted.len(), seen.at_rest), (1, true));
    }

    #[tokio::test]
    async fn a_stop_that_is_not_seen_to_take_is_unknown_never_quiet() {
        let w = World::new().await;
        let thread = w.started().await;
        w.worker().dispatch(11, &thread, "brief-1", "x", None).await.unwrap();
        w.daemon.with(|s| s.stubborn = true);
        assert!(matches!(w.worker().halt(11, Some(Path::new(WT))).await.unwrap(), Halted::Unknown { .. }));
        assert!(w.worker().quiet_now(11, Some(Path::new(WT))).await.unwrap().is_some());
        // A terminal that will not go.
        let w = World::new().await;
        let thread = rested(&w).await;
        w.daemon.with(|s| {
            s.threads.get_mut(&thread).unwrap().terminals = vec!["pid-1".into()];
            s.stubborn = true;
        });
        assert!(matches!(w.worker().halt(11, Some(Path::new(WT))).await.unwrap(), Halted::Unknown { .. }));
        // A daemon replaced meanwhile: unknown, and a doubt kept.
        let w = World::new().await;
        let thread = w.started().await;
        w.worker().dispatch(11, &thread, "brief-1", "x", None).await.unwrap();
        let calls = std::sync::atomic::AtomicUsize::new(0);
        let generation = move || Ok(if calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 { "100@boot/1.0" } else { "200@boot/2.0" }.to_string());
        assert!(matches!(Worker { generation: &generation, ..w.worker() }.halt(11, Some(Path::new(WT))).await.unwrap(), Halted::Unknown { .. }));
        assert!(w.field("cleanup_doubt").await.is_some());
    }

    /// Quiet is never proven past a doubt, an unsettled dispatch, or a
    /// daemon replaced while the run was not at rest (its orphans are not
    /// listed by the new one); nor for a thread that is not loaded with no
    /// rest proven and no worktree to resume it in.
    #[tokio::test]
    async fn quiet_is_never_proven_past_a_doubt_an_unsettled_dispatch_or_a_replaced_daemon() {
        // At work under one daemon; another one now shows the thread idle with nothing listed.
        let w = World::new().await;
        let thread = w.started().await;
        w.worker().dispatch(11, &thread, "brief-1", "x", None).await.unwrap();
        assert_eq!(w.worker().observe(11).await.unwrap().sight, Sight::Working);
        w.replace_daemon("200@boot/2.0");
        w.daemon.end_turn(&thread, "interrupted");
        assert!(w.worker().quiet_now(11, Some(Path::new(WT))).await.unwrap().is_some());
        assert!(w.field("cleanup_doubt").await.unwrap().contains("not listed"));
        assert!(matches!(w.worker().halt(11, Some(Path::new(WT))).await.unwrap(), Halted::Unknown { .. }));
        // A lost dispatch not seen among the turns.
        let w = World::new().await;
        let thread = rested(&w).await;
        w.daemon.with(|s| {
            s.lose.insert("turn/start");
            s.stale_turns = 1;
        });
        w.worker().dispatch(11, &thread, "fu-0a1b2c3d4e5f", "x", None).await.ok();
        // The thread says idle, and the turn is not shown yet: the message may still start one.
        w.daemon.with(|s| s.threads.get_mut(&thread).unwrap().status = "idle");
        assert_eq!(w.field("dispatch_state").await.as_deref(), Some("uncertain"));
        assert!(w.worker().quiet_now(11, Some(Path::new(WT))).await.unwrap().is_some());
        // Not loaded, never rested, and no worktree proven.
        let w = World::new().await;
        let thread = w.started().await;
        w.daemon.with(|s| s.threads.get_mut(&thread).unwrap().status = "notLoaded");
        assert!(w.worker().quiet_now(11, None).await.unwrap().is_some());
        assert!(w.worker().quiet_now(11, Some(Path::new(WT))).await.unwrap().is_none(), "resumed and read, it is quiet");
    }

    #[tokio::test]
    async fn a_resting_thread_that_is_not_loaded_is_quiet_under_its_own_daemon_and_resumed_to_be_listed_under_another() {
        let w = World::new().await;
        let thread = rested(&w).await;
        w.daemon.with(|s| s.threads.get_mut(&thread).unwrap().status = "notLoaded");
        assert!(matches!(w.worker().halt(11, None).await.unwrap(), Halted::Quiet { .. }));
        assert_eq!(w.daemon.calls_of("thread/resume"), 0);
        w.replace_daemon("200@boot/2.0");
        assert!(matches!(w.worker().halt(11, None).await.unwrap(), Halted::Unknown { .. }), "a not-loaded thread under another daemon was said quiet unlisted");
        assert!(matches!(w.worker().halt(11, Some(Path::new(WT))).await.unwrap(), Halted::Quiet { .. }));
        assert_eq!(w.daemon.calls_of("thread/resume"), 1);
        w.worker().archive(11).await.unwrap().unwrap();
        assert_eq!(w.daemon.with(|s| s.archived.clone()), [thread]);
    }

    /// A daemon replaced while the run was at rest: the follow-up sent to
    /// the new one records it with its sending, so the turn's end is read as
    /// that daemon's (no doubt; the run comes to rest and is seen quiet). A
    /// daemon replaced while the run was not at rest keeps any send back.
    #[tokio::test]
    async fn a_send_records_the_daemon_it_was_checked_on_and_a_replacement_off_rest_sends_nothing() {
        let w = World::new().await;
        let thread = rested(&w).await;
        w.replace_daemon("200@boot/2.0");
        let sent = w.worker().deliver(11, Path::new(WT), FU, "x", None).await.unwrap();
        assert!(matches!(sent, Dispatched::Accepted { .. }), "{sent:?}");
        assert_eq!(w.field("daemon_generation").await.as_deref(), Some("200@boot/2.0"));
        w.daemon.end_turn(&thread, "completed");
        assert!(w.worker().observe(11).await.unwrap().at_rest);
        assert!(w.field("cleanup_doubt").await.is_none(), "a valid send to the new daemon was taken for an orphan");
        assert!(matches!(w.worker().halt(11, None).await.unwrap(), Halted::Quiet { .. }));
        // A start whose daemon is replaced before its brief leaves: nothing is sent.
        let w = World::new().await;
        let thread = w.started().await;
        w.replace_daemon("300@boot/3.0");
        assert!(matches!(w.worker().dispatch(11, &thread, "brief-1", "x", None).await.unwrap(), Dispatched::Refused { code: "dispatch_fenced", .. }));
        assert_eq!((w.daemon.calls_of("turn/start"), w.field("daemon_generation").await.as_deref()), (0, Some("100@boot/1.0")));
        // A run whose removal is under way: nothing is sent.
        let w = World::new().await;
        rested(&w).await;
        sqlx::query("UPDATE codex_runs SET removal = 'worktree_removing' WHERE run_id = 11").execute(w.db.pool()).await.unwrap();
        assert!(matches!(w.worker().deliver(11, Path::new(WT), FU, "x", None).await.unwrap(), Dispatched::Refused { code: "dispatch_fenced", .. }));
        assert_eq!(w.daemon.calls_of("turn/start"), 1);
    }

    /// An archive whose answer was lost after it took: asked again, the
    /// thread is found among the archived and not archived twice.
    #[tokio::test]
    async fn an_archive_taken_with_its_answer_lost_is_found_archived_when_asked_again() {
        let w = World::new().await;
        let thread = rested(&w).await;
        w.daemon.with(|s| s.lose.insert("thread/archive"));
        assert!(w.worker().archive(11).await.unwrap().is_ok(), "the archive that took was not found after its lost answer");
        w.daemon.with(|s| s.lose.clear());
        w.worker().archive(11).await.unwrap().unwrap();
        assert_eq!((w.daemon.calls_of("thread/archive"), w.daemon.with(|s| s.archived.clone())), (1, vec![thread]));
        // Refused and not listed: refused, and known not to have taken.
        let w = World::new().await;
        rested(&w).await;
        w.daemon.with(|s| s.refuse.insert("thread/archive"));
        assert!(matches!(w.worker().archive(11).await.unwrap(), Err((false, _))));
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
