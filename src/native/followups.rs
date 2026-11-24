//! Follow-ups: messages for a running task. Each is claimed durably before
//! it leaves, and is never sent a second time on a guess. Whether it arrived
//! is not decided here: Claude Code's own record of the session says, and
//! when that cannot be told the user decides.
//!
//! A follow-up waits here until one of two routes can carry it: the task's
//! turn-end hook, or a wake of a session that has no process. Whichever route
//! takes it CLAIMS it first, durably, in one statement, before anything
//! leaves bot-hq. A claimed message is never offered again by either route.
//!
//! ```text
//! queued ─claim─▶ claimed ─▶ accepted    Claude Code's transcript shows it
//!    ▲               │
//!    │               ├─▶ uncertain       no record in time: the user decides
//!    └─ the hook said "not printed", once
//! queued, uncertain ─▶ cancelled         by the user
//! uncertain ─▶ cancelled, and a NEW message queued in its place
//!                                        by the user ("send again")
//! ```
//!
//! **Only proof that nothing left sends a claimed message back to the
//! queue, and only once per message** ([`FollowUps::not_delivered`]). For a
//! turn's end that is the hook's own report that it never began to write
//! it. For a wake it is the runner's word that the command was never run,
//! or that Claude Code refused the folder before anything started. A reply
//! that could not be written, a report that never came, a report of
//! `printed` or `unknown`, a wake that ran and ended with an error: none of
//! these proves the task did not get it, so the claim stands and the
//! transcript, or the user, settles it.
//!
//! **A late word about an earlier offer changes nothing.** Each claim has a
//! number, and "not delivered" and "uncertain" act only on the offer they
//! name.
//!
//! **Messages go out in the order they were written.** A message that is
//! sent again is a new message with a new tag, and waits in the place of the
//! one it replaces (`in_place_of`: the first message's row, however often it
//! is sent again), so that a later message does not go before it. That holds
//! among messages that still wait: one that has left already has left.
//!
//! **Nothing is claimed while the task is on hold or its session is open in a
//! task view.** Both are stored (`tasks.hold`, `runs.attached`) and read by
//! the claim's own statement, so a hold or a view that begins while a claim
//! is under way is either before that claim or after it. A message claimed
//! before has left and completes as usual.
//!
//! **A turn's end that nothing waits for may be held open a while.** When
//! the hook asks, nothing is taken, and a message queued now could be taken
//! ([`AtTurnEnd::Nothing`]), the server offers the turn's end to whoever was
//! set to answer it (the project's Driver, [`Moment`]) and keeps the hook's
//! question open: until a message is queued for the run, until they are
//! through, or until the offer's time is up ([`Offer`]), whichever is first.
//! Then it looks for a waiting message once more, with the same claim as
//! ever. Nothing is claimed during that wait, so a stop ends it at once.
//! The offer's time is set before anything is prepared, and the offer is
//! withdrawn when the wait ends: whoever was offered asks whether it still
//! stands at the moment they would act on it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{bail, ensure, Context, Result};
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;
use sqlx::Row;
use tokio::time::Instant;

use crate::native::db::{now, NativeDb};
use crate::native::hook::{is_prompt_id, FollowUp, LastMessage, Outcome, Sender, TurnEnd, MARK_OPENS, PROTOCOL};
use crate::native::rest::{Rests, Token};
use crate::native::transcript::Facts;

#[cfg(unix)]
pub use socket::{HookServer, Offered, StillServing};

/// The longest follow-up taken.
pub const MAX_TEXT_BYTES: usize = 20_000;

/// A message is offered at most this many times: once, and once more after
/// the hook said it never began to write it.
pub const MAX_OFFERS: i64 = 2;

/// How every follow-up's tag begins.
const TAG_OPENS: &str = "fu-";

/// A new message's tag: `fu-` and twelve hex digits.
fn new_tag() -> String {
    format!("{TAG_OPENS}{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
}

/// Whether `text` has the shape of a tag made here.
pub fn is_tag(text: &str) -> bool {
    text.strip_prefix(TAG_OPENS).is_some_and(|rest| rest.len() == 12 && rest.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// What [`FollowUps::set_attached`] runs: one statement on the run's row.
const SET_ATTACHED: &str = "UPDATE runs SET attached = ? WHERE id = ?";

/// Which way a claimed message goes out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    TurnEnd,
    Resume,
}

impl Route {
    fn as_str(self) -> &'static str {
        match self {
            Route::TurnEnd => "turn_end",
            Route::Resume => "resume",
        }
    }

    /// The route a stored word names ([`Stored::route`]).
    pub fn of(word: &str) -> Option<Self> {
        [Route::TurnEnd, Route::Resume].into_iter().find(|route| route.as_str() == word)
    }
}

/// A message taken by a route: what to send, and which offer of it this is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claimed {
    pub follow_up: FollowUp,
    pub offer: i64,
    /// Under whom what is done for this message is journaled: `user` or
    /// `driver`, the two an operation knows. For a message of bot-hq's own
    /// it is who asked for what led to it.
    pub by: String,
}

/// A message of bot-hq's own: why it is queued, and its fixed words. Nothing
/// a session or a user wrote is in one, but Claude Code's own word for an
/// error, which is one plain word ([`crate::native::transcript`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Own {
    /// The project was paused while the session was at work (`waited`: it
    /// was waiting for an answer), and has been resumed.
    ResumeAfterPause { waited: bool },
    /// The session's last turn was ended by an API error of a passing kind.
    ContinueAfterApiError { error: String },
}

impl Own {
    /// The stored word of a continue after an API error.
    pub const CONTINUE: &'static str = "continue_after_api_error";

    /// The word stored with the message (`follow_ups.by_bot_hq`).
    pub fn kind(&self) -> &'static str {
        match self {
            Self::ResumeAfterPause { .. } => "resume_after_pause",
            Self::ContinueAfterApiError { .. } => Self::CONTINUE,
        }
    }

    /// What the session reads.
    pub fn text(&self) -> String {
        const GO_ON: &str = "continue where you stopped; check what is already done before repeating anything.";
        match self {
            Self::ResumeAfterPause { waited: false } => format!("The user paused this project while you were working, and has resumed it. Your turn was interrupted: {GO_ON}"),
            Self::ResumeAfterPause { waited: true } => format!(
                "The user paused this project while you were waiting for an answer, and has resumed it. Your question was not answered, and this message is not an answer to it: \
                 ask it again if you still need the answer. Otherwise {GO_ON}"
            ),
            Self::ContinueAfterApiError { error } => format!("Your last turn was ended by an API error ({error}), not by you. If you were not finished, {GO_ON}"),
        }
    }
}

/// A follow-up as stored, for the planner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub tag: String,
    pub run_id: i64,
    pub text: String,
    pub from: Sender,
    /// `queued`, `claimed`, `accepted`, `uncertain` or `cancelled`.
    pub state: String,
    pub route: Option<String>,
    pub offers: i64,
    pub claimed_at: Option<String>,
}

/// The stored word for who queued a message: one of the schema's two. A
/// message of bot-hq's own is not queued this way ([`FollowUps::enqueue_own_within`]).
fn sender_word(from: Sender) -> Result<&'static str> {
    match from {
        Sender::Driver => Ok("driver"),
        Sender::User => Ok("user"),
        Sender::BotHq => bail!("a message of bot-hq's own is queued with its reason, not as somebody's"),
    }
}

/// Who a stored message is from, as its session and its readers are told:
/// bot-hq itself when it is marked as bot-hq's own, whoever it is stored
/// under otherwise.
fn sender_of(word: &str, by_bot_hq: Option<&str>) -> Result<Sender> {
    match (word, by_bot_hq) {
        ("driver" | "user", Some(_)) => Ok(Sender::BotHq),
        ("driver", None) => Ok(Sender::Driver),
        ("user", None) => Ok(Sender::User),
        (other, _) => bail!("a follow-up from {other:?}"),
    }
}

/// What became of sending a message again: see [`FollowUps::send_again_within`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Again {
    /// The old message is closed, and its text waits again under this tag,
    /// for the same run and in the old message's place in line.
    Queued { tag: String, run_id: i64 },
    /// The run the message was for is over. Nothing was changed. Its text,
    /// for a new message to whatever session the task has now.
    RunOver { text: String },
}

/// A turn of a run's own session has ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnEnded {
    pub run_id: i64,
}

/// What the hook's question at a turn's end found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtTurnEnd {
    /// It was not asked by the run's own session, or in another version of
    /// the words: it is told nothing.
    NotTheRuns,
    /// A waiting message was taken.
    Claimed(Claimed),
    /// Nothing was taken. `open`: a message that is queued now could be
    /// taken (what keeps a claim back keeps nothing back).
    Nothing { open: bool, count: i64 },
}

/// A turn's end, held open for whoever may answer it: until when, and
/// whether it still is. The server that holds the hook's question open makes
/// it before anything is prepared, and withdraws it when its wait ends, for
/// whatever reason. Whoever was offered asks [`Offer::stands`] at the moment
/// they would act on it, after everything they waited for.
#[derive(Debug, Clone)]
pub struct Offer {
    until: Instant,
    withdrawn: Arc<AtomicBool>,
}

impl Offer {
    pub fn until(until: Instant) -> Self {
        Self { until, withdrawn: Arc::default() }
    }

    /// Whether the turn's end is still held open: not withdrawn, and its
    /// time not up.
    pub fn stands(&self) -> bool {
        !self.withdrawn.load(Ordering::SeqCst) && Instant::now() < self.until
    }

    pub fn ends_at(&self) -> Instant {
        self.until
    }

    /// The turn's end is no longer held open.
    pub fn withdraw(&self) {
        self.withdrawn.store(true, Ordering::SeqCst);
    }
}

/// A turn's end that nothing waited for, as it is offered.
#[derive(Debug, Clone)]
pub struct Ended {
    pub count: i64,
    pub run: i64,
    /// What the session last said, as its hook passed it on.
    pub last_message: LastMessage,
    pub offer: Offer,
}

/// Whoever may answer a turn's end that nothing waited for. What it returns
/// is over when they are through with it, and at once when they do not take
/// it. It may be let go of before that: what was begun for the offer is then
/// its taker's own to finish, or not to make, by what [`Offer::stands`] says.
pub type Moment = Arc<dyn Fn(Ended) -> BoxFuture<'static, ()> + Send + Sync>;

/// Whoever is told that a turn's end of the run it names was counted
/// ([`FollowUps::heard`]): once the hook's question has its answer, whatever
/// became of the offer. It is a word that something may be there to be told,
/// and no more: what is there is on the run. It is short: the answer was
/// written, and only the hook's own last word waits behind it.
pub type Counted = Arc<dyn Fn(i64) -> BoxFuture<'static, ()> + Send + Sync>;

/// What keeps a run's waiting messages back, whichever way they would go
/// (`r`: the run, `t`: its task): a hold, an open view, a run that is over,
/// a project that is paused (nothing of it is handed anything, at a turn's
/// end or with a wake, until it is resumed: [`crate::native::runner`]),
/// and a task that was dropped. A dropped task is to do nothing more, and
/// dropping it puts no hold on: so it is asked here, in the statement that
/// takes the message, and a turn that ends while the session is being told
/// to stop for the drop (or after a stop that could not be made) is handed
/// nothing.
const NOT_KEPT_BACK: &str = "t.hold = 0 AND r.attached = 0 AND r.ended_at IS NULL AND t.status <> 'dropped' \
    AND NOT EXISTS (SELECT 1 FROM projects_native paused WHERE paused.project = t.project AND paused.paused_at IS NOT NULL)";

/// Nothing that was begun for the run's session is unsettled: asked at a
/// turn's end besides (`r`: the run). A wake whose message is accepted has
/// arrived, whatever its record says.
const NOTHING_UNSETTLED: &str = "NOT EXISTS (
                                    SELECT 1 FROM ops o
                                     WHERE o.run_id = r.id AND o.kind IN ('resume', 'stop', 'remove', 'deliver_now') AND o.state IN ('running', 'unknown')
                                       AND NOT (o.kind = 'resume' AND EXISTS (
                                                  SELECT 1 FROM follow_ups a WHERE a.state = 'accepted' AND a.tag = json_extract(o.payload, '$.tag'))))";

#[derive(Clone)]
pub struct FollowUps {
    db: NativeDb,
    turn_ends: tokio::sync::broadcast::Sender<TurnEnded>,
    /// The runs a message was queued for, as each is.
    queued: tokio::sync::broadcast::Sender<i64>,
    /// What each run's last turn end said of its session's rest, and whether
    /// that still holds ([`crate::native::rest`]).
    rests: Rests,
    /// The runs whose turn ends are held back from the Driver for a while,
    /// because they left work of the session's own in flight: see
    /// [`Self::hold_turn_end`]. In memory only: after a restart nothing is
    /// held, and what is untold is told at the next occasion.
    holds: Arc<std::sync::Mutex<std::collections::HashMap<i64, Hold>>>,
    /// How long such turn ends are held back at most ([`TURN_ENDS_HELD`]).
    held_for: std::time::Duration,
    /// For the tests: when set, a turn's end that found no waiting message
    /// says so on the first and waits at the second before it answers.
    #[cfg(test)]
    after_a_look: Arc<std::sync::Mutex<Option<(Arc<tokio::sync::Semaphore>, Arc<tokio::sync::Semaphore>)>>>,
    /// For the tests: when set, a turn-end question says so on the first
    /// and waits at the second before it is looked up whose question it is.
    #[cfg(test)]
    before_the_lookup: Arc<std::sync::Mutex<Option<(Arc<tokio::sync::Semaphore>, Arc<tokio::sync::Semaphore>)>>>,
}

impl FollowUps {
    pub fn new(db: NativeDb) -> Self {
        Self {
            db,
            turn_ends: tokio::sync::broadcast::channel(64).0,
            queued: tokio::sync::broadcast::channel(64).0,
            rests: Rests::default(),
            holds: Arc::default(),
            held_for: TURN_ENDS_HELD,
            #[cfg(test)]
            after_a_look: Arc::default(),
            #[cfg(test)]
            before_the_lookup: Arc::default(),
        }
    }

    /// How long turn ends that left work in flight are held back at most.
    pub fn holding_for(mut self, held_for: std::time::Duration) -> Self {
        self.held_for = held_for;
        self
    }

    /// A turn of `run` has ended with work of the session's own still in
    /// flight (a command in the background, a schedule that will wake it),
    /// and was counted as turn end `count`. Such a turn end is routine
    /// progress: the session goes on by itself. It is not told to the
    /// Driver at once, and is held back from the message of turn ends that
    /// were not told, until the run ends a turn with nothing in flight
    /// ([`Self::release_hold`]) or [`TURN_ENDS_HELD`] has passed.
    ///
    /// **The first deadline stands.** A hold begins only when everything
    /// before this turn end was told (`told_turn_ends`, or named in a
    /// message whose outcome is not known). While earlier turn ends of the
    /// run are untold, held or past their hold, nothing is changed: a turn
    /// end that comes just as the hold runs out does not push it out, and
    /// what was held stays to be told (EYES-2, 2026-11-24).
    pub async fn hold_turn_end(&self, run: i64, count: i64) -> Result<()> {
        let told: Option<i64> = sqlx::query_scalar("SELECT MAX(told_turn_ends, COALESCE(told_unsure, 0)) FROM runs WHERE id = ?").bind(run).fetch_optional(self.db.pool()).await?;
        if told.is_some_and(|told| count - 1 <= told) {
            let until = std::time::Instant::now() + self.held_for;
            self.holds.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(run, Hold { until, said: false });
        }
        Ok(())
    }

    /// The run's turn ends are held back no longer: it ended a turn with
    /// nothing in flight, a turn of it failed, or a turn end of it was
    /// found that no hook had reported.
    pub fn release_hold(&self, run: i64) {
        self.holds.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).remove(&run);
    }

    /// The runs whose turn ends are held back from the Driver right now.
    pub fn held_runs(&self) -> Vec<i64> {
        let now = std::time::Instant::now();
        let mut held: Vec<i64> = self.holds.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).iter().filter(|(_, hold)| now < hold.until).map(|(run, _)| *run).collect();
        held.sort_unstable();
        held
    }

    /// The runs whose hold has run out since this was last asked: each is
    /// given once, for whoever says to the Drivers that something may be
    /// untold. The hold's entry stays, run out, until the run is released
    /// or a new hold begins: so that nothing begins a new one over turn
    /// ends that are still untold.
    pub fn holds_run_out(&self) -> Vec<i64> {
        let now = std::time::Instant::now();
        let mut out = Vec::new();
        for (run, hold) in self.holds.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).iter_mut() {
            if now >= hold.until && !hold.said {
                hold.said = true;
                out.push(*run);
            }
        }
        out.sort_unstable();
        out
    }

    /// A turn's end has looked for a waiting message and found none: held
    /// here when the test says so.
    #[cfg(test)]
    async fn looked(&self) {
        let gate = self.after_a_look.lock().unwrap().clone();
        if let Some((reached, go_on)) = gate {
            reached.add_permits(1);
            go_on.acquire().await.expect("the test's gate").forget();
        }
    }

    #[cfg(not(test))]
    async fn looked(&self) {}

    /// A turn-end question is about to be looked up: held here when the
    /// test says so.
    #[cfg(test)]
    async fn looking_up(&self) {
        let gate = self.before_the_lookup.lock().unwrap().clone();
        if let Some((reached, go_on)) = gate {
            reached.add_permits(1);
            go_on.acquire().await.expect("the test's gate").forget();
        }
    }

    #[cfg(not(test))]
    async fn looking_up(&self) {}

    /// Hear of each message that is queued, by its run. A wake-up and no
    /// more: what waits is read from the database by whoever claims it.
    pub fn queued(&self) -> tokio::sync::broadcast::Receiver<i64> {
        self.queued.subscribe()
    }

    /// Say that a message was queued for `run_id`: for whoever queues one in
    /// a change of their own, once that change is committed.
    pub fn tell_queued(&self, run_id: i64) {
        let _ = self.queued.send(run_id);
    }

    /// What is known of each run's rest: read by whoever would deliver a
    /// message to a session at rest, and told by whoever does something to
    /// a session.
    pub fn rests(&self) -> &Rests {
        &self.rests
    }

    /// Hear of each turn end the hook reports for a run's own session.
    pub fn turn_ends(&self) -> tokio::sync::broadcast::Receiver<TurnEnded> {
        self.turn_ends.subscribe()
    }

    /// Queue a message of bot-hq's own for a run, as a part of the caller's
    /// change: whatever is the reason for it (a pause taken off, a failed
    /// turn written down) is saved with it or not at all. `asked_by` is who
    /// what is done for it is journaled under (`user` or `driver`). Returns
    /// its tag; the caller says [`Self::tell_queued`] once its change is
    /// saved.
    pub async fn enqueue_own_within(within: &mut sqlx::SqliteConnection, run_id: i64, own: &Own, asked_by: &str) -> Result<String> {
        ensure!(matches!(asked_by, "user" | "driver"), "a message of bot-hq's own is journaled under the user or the Driver, not under {asked_by:?}");
        let tag = new_tag();
        sqlx::query("INSERT INTO follow_ups (run_id, tag, text, from_actor, by_bot_hq, state, created_at) VALUES (?, ?, ?, ?, ?, 'queued', ?)")
            .bind(run_id)
            .bind(&tag)
            .bind(own.text())
            .bind(asked_by)
            .bind(own.kind())
            .bind(now())
            .execute(&mut *within)
            .await
            .with_context(|| format!("queueing a message of bot-hq's own for run {run_id}"))?;
        Ok(tag)
    }

    /// Queue bot-hq's own "continue" for a run whose last turn an API error
    /// ended, when all of this holds, asked in the one change that queues
    /// it: the failed turn stands on the run; the error is of a kind that
    /// passes ([`PASSING_ERRORS`]); the task is running and not on hold; its
    /// project is not paused; no message of the run is queued, claimed or
    /// uncertain (a message somebody sent sets the session going by itself,
    /// and no second instruction is put beside it); no continue was queued
    /// for THIS failure yet (`runs.retry_at` is the failure's own time); and
    /// fewer than [`CONTINUES_IN_A_ROW`] were queued since the run's last
    /// turn end of the ordinary kind (`runs.retries`).
    ///
    /// Asked at every look for a run with a failed turn, not once: a failure
    /// first seen while the task was held, its project paused, or under an
    /// earlier build gets its message when that no longer holds.
    ///
    /// It queues, and stops nothing: the message goes as any message for
    /// such a session goes ([`crate::native::runner`]). Returns its tag.
    pub async fn continue_after_failure(&self, run: i64) -> Result<Option<String>> {
        const ELIGIBLE: &str = "SELECT r.failed_turn_at, r.failed_turn_error,
                (SELECT o.requested_by FROM ops o WHERE o.run_id = r.id AND o.kind = 'start' ORDER BY o.id LIMIT 1) AS asked_by
           FROM runs r JOIN tasks t ON t.id = r.task_id LEFT JOIN projects_native p ON p.project = t.project
          WHERE r.id = ?1 AND r.ended_at IS NULL AND r.failed_turn_at IS NOT NULL
            AND t.status = 'running' AND t.hold = 0 AND p.paused_at IS NULL
            AND r.retries < ?2 AND (r.retry_at IS NULL OR r.retry_at <> r.failed_turn_at)
            AND NOT EXISTS (SELECT 1 FROM follow_ups f WHERE f.run_id = r.id AND f.state IN ('queued', 'claimed', 'uncertain'))";
        let passing = |error: &Option<String>| error.as_deref().is_some_and(|error| PASSING_ERRORS.contains(&error));
        // Looked at first without taking the writer's place: most looks find nothing to do.
        let seen: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(ELIGIBLE).bind(run).bind(CONTINUES_IN_A_ROW).fetch_optional(self.db.pool()).await?;
        if !seen.is_some_and(|(_, error, _)| passing(&error)) {
            return Ok(None);
        }
        let mut change = self.db.begin_writing().await?;
        let found: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(ELIGIBLE).bind(run).bind(CONTINUES_IN_A_ROW).fetch_optional(&mut *change).await?;
        let Some((failed_at, error, asked_by)) = found.filter(|(_, error, _)| passing(error)) else {
            return Ok(None);
        };
        let asked_by = asked_by.filter(|by| matches!(by.as_str(), "user" | "driver")).unwrap_or_else(|| "user".to_string());
        let own = Own::ContinueAfterApiError { error: error.unwrap_or_default() };
        let tag = Self::enqueue_own_within(&mut change, run, &own, &asked_by).await?;
        sqlx::query("UPDATE runs SET retries = retries + 1, retry_at = ?1 WHERE id = ?2").bind(&failed_at).bind(run).execute(&mut *change).await?;
        change.commit().await?;
        self.tell_queued(run);
        Ok(Some(tag))
    }

    /// Queue a message for a run. Returns its tag.
    pub async fn enqueue(&self, run_id: i64, text: &str, from: Sender) -> Result<String> {
        ensure!(!text.trim().is_empty(), "a follow-up needs some text");
        ensure!(!text.contains('\0'), "a follow-up cannot hold a NUL character");
        ensure!(text.len() <= MAX_TEXT_BYTES, "a follow-up is at most {MAX_TEXT_BYTES} bytes; this one is {}", text.len());
        // Whether a message arrived is read from its mark in Claude Code's
        // own record. A text holding a mark could vouch for another message.
        ensure!(!text.contains(&format!("{MARK_OPENS}{TAG_OPENS}")), "a follow-up cannot hold the mark of a follow-up (\"{MARK_OPENS}{TAG_OPENS}…\")");
        let tag = new_tag();
        let from = sender_word(from)?;
        let mut change = self.db.begin_writing().await?;
        // Somebody's own word for the session comes instead of bot-hq's "continue", not behind
        // or before it: a message of bot-hq's own that still waits (after an API error, after a
        // pause) is taken back in the change that queues this.
        Self::withdraw_own_within(&mut change, run_id).await?;
        sqlx::query("INSERT INTO follow_ups (run_id, tag, text, from_actor, state, created_at) VALUES (?, ?, ?, ?, 'queued', ?)")
            .bind(run_id)
            .bind(&tag)
            .bind(text)
            .bind(from)
            .bind(now())
            .execute(&mut *change)
            .await
            .with_context(|| format!("queueing a follow-up for run {run_id}"))?;
        change.commit().await?;
        self.tell_queued(run_id);
        Ok(tag)
    }

    /// Take back bot-hq's own continue for `run_id` where it still waits:
    /// closed, never sent. One that has left (claimed, or not known to have
    /// arrived) keeps its record as it is. Called when the continue is no
    /// longer what the session is to be told: the session went on by itself
    /// (its turn-end hook asks; its record no longer ends in the error), or
    /// somebody sent it a message of their own. As a part of the caller's
    /// change. Returns how many were taken back.
    pub async fn withdraw_continues_within(within: &mut sqlx::SqliteConnection, run_id: i64) -> Result<u64> {
        let taken = sqlx::query("UPDATE follow_ups SET state = 'cancelled' WHERE run_id = ?1 AND state = 'queued' AND by_bot_hq = ?2")
            .bind(run_id)
            .bind(Own::CONTINUE)
            .execute(&mut *within)
            .await
            .context("taking back bot-hq's own continue")?;
        Ok(taken.rows_affected())
    }

    /// Take back every message of bot-hq's own for `run_id` that still
    /// waits, whatever its reason: closed, never sent; one that has left
    /// keeps its record. bot-hq's own messages only tell a session to go on,
    /// so they are for a session that nothing else has set going: taken
    /// back when the session ends a turn (it went on), and when somebody
    /// sends it a message of their own (that message is what it is told,
    /// and no "continue" comes after it). As a part of the caller's change.
    pub async fn withdraw_own_within(within: &mut sqlx::SqliteConnection, run_id: i64) -> Result<u64> {
        let taken = sqlx::query("UPDATE follow_ups SET state = 'cancelled' WHERE run_id = ? AND state = 'queued' AND by_bot_hq IS NOT NULL")
            .bind(run_id)
            .execute(&mut *within)
            .await
            .context("taking back bot-hq's own messages")?;
        Ok(taken.rows_affected())
    }

    /// [`Self::withdraw_own_within`], as a change of its own.
    pub async fn withdraw_own(&self, run_id: i64) -> Result<u64> {
        let mut alone = self.db.pool().acquire().await?;
        Self::withdraw_own_within(&mut alone, run_id).await
    }

    /// Whether a message somebody sent the run's session is on its way or
    /// may have arrived: queued, claimed, or not known to have arrived, and
    /// not one of bot-hq's own. Such a message sets the session going by
    /// itself, with what its sender wants of it.
    pub async fn somebodys_message_within(within: &mut sqlx::SqliteConnection, run_id: i64) -> Result<bool> {
        Ok(sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM follow_ups WHERE run_id = ? AND by_bot_hq IS NULL AND state IN ('queued', 'claimed', 'uncertain'))").bind(run_id).fetch_one(&mut *within).await?)
    }

    /// Say that the run's session is open in a task view, or no longer is.
    /// While it is, nothing is claimed for it. Stored on the run, so that a
    /// claim reads it in its own statement: a view opened a moment earlier
    /// or later is either before the claim or after it, never in between.
    ///
    /// A view is the user's only once this has returned `Ok`: until then a
    /// claim may still be on its way out.
    pub async fn set_attached(&self, run_id: i64, attached: bool) -> Result<()> {
        let done = sqlx::query(SET_ATTACHED).bind(attached).bind(run_id).execute(self.db.pool()).await?;
        ensure!(done.rows_affected() == 1, "run {run_id} is not known, so no view of it is recorded");
        Ok(())
    }

    /// [`Self::set_attached`] as one part of a change that its caller
    /// commits whole, or not at all. The view is the user's once that
    /// change is committed.
    pub async fn set_attached_within(within: &mut sqlx::SqliteConnection, run_id: i64, attached: bool) -> Result<()> {
        let done = sqlx::query(SET_ATTACHED).bind(attached).bind(run_id).execute(within).await?;
        ensure!(done.rows_affected() == 1, "run {run_id} is not known, so no view of it is recorded");
        Ok(())
    }

    /// No view outlives the app: at start, none is open.
    pub async fn clear_attached(&self) -> Result<()> {
        sqlx::query("UPDATE runs SET attached = 0 WHERE attached != 0").execute(self.db.pool()).await?;
        Ok(())
    }

    /// Take the run's oldest waiting message for `route`. One statement: of
    /// two routes asking at once, one gets it, and nothing is taken while the
    /// task is on hold, was dropped, or its session is open in a task view,
    /// nor for a run that is over (a turn's end can come late, when its session has been
    /// removed: what it were given would leave for nobody). Nor is
    /// anything taken at a turn's end while a wake, a stop, a removal or a
    /// "deliver now" of the session is under way or was begun and not
    /// settled: its command may still be on its way. A message would set the
    /// session to work that a late removal takes away; and a later message
    /// would reach the session before the one an unsettled wake carries.
    /// A wake whose message is accepted has arrived, whatever its record
    /// says, and keeps nothing back.
    /// (A wake's own claim does not ask this here: whoever wakes has asked
    /// it, leaving out the operation the wake is part of.) All of it is read
    /// by the statement itself.
    pub async fn claim(&self, run_id: i64, route: Route) -> Result<Option<Claimed>> {
        let taking = format!(
            "UPDATE follow_ups
                SET state = 'claimed', claim_route = ?1, claimed_at = ?2, offers = offers + 1
              WHERE id = (SELECT f.id FROM follow_ups f
                            JOIN runs r ON r.id = f.run_id
                            JOIN tasks t ON t.id = r.task_id
                           WHERE f.run_id = ?3 AND f.state = 'queued' AND {NOT_KEPT_BACK}
                             AND (?1 != 'turn_end' OR {NOTHING_UNSETTLED})
                             AND {CONTINUE_STILL_MEANT}
                           ORDER BY COALESCE(f.in_place_of, f.id), f.id LIMIT 1)
                AND state = 'queued'
          RETURNING tag, text, from_actor, by_bot_hq, offers"
        );
        let row = sqlx::query(&taking)
        .bind(route.as_str())
        .bind(now())
        .bind(run_id)
        .fetch_optional(self.db.pool())
        .await
        .context("claiming a follow-up")?;
        let Some(row) = row else {
            return Ok(None);
        };
        let by: String = row.try_get("from_actor")?;
        let from = sender_of(&by, row.try_get::<Option<String>, _>("by_bot_hq")?.as_deref())?;
        let follow_up = FollowUp { tag: row.try_get("tag")?, from, text: row.try_get("text")? };
        Ok(Some(Claimed { follow_up, offer: row.try_get("offers")?, by }))
    }

    /// The route that claimed offer `offer` of `tag` proved it did not leave:
    /// back to the queue the first time, uncertain after that. Returns the new
    /// state, or `None` when that offer is no longer the open claim.
    pub async fn not_delivered(&self, tag: &str, offer: i64) -> Result<Option<String>> {
        let now_is: Option<(String, i64)> = sqlx::query_as(
            "UPDATE follow_ups
                SET state = CASE WHEN offers < ?1 THEN 'queued' ELSE 'uncertain' END,
                    claim_route = CASE WHEN offers < ?1 THEN NULL ELSE claim_route END,
                    claimed_at = CASE WHEN offers < ?1 THEN NULL ELSE claimed_at END
              WHERE tag = ?2 AND state = 'claimed' AND offers = ?3
          RETURNING state, run_id",
        )
        .bind(MAX_OFFERS)
        .bind(tag)
        .bind(offer)
        .fetch_optional(self.db.pool())
        .await?;
        Ok(now_is.map(|(state, run_id)| {
            if state == "queued" {
                self.tell_queued(run_id);
            }
            state
        }))
    }

    /// Claude Code's own transcript shows the message: it arrived.
    ///
    /// If a wake carried it, that wake has arrived with it, and is settled
    /// here in the same change: the wake's operation is the one whose record
    /// names this message. Nothing else settles a wake whose own answer was
    /// not had, short of the user's word.
    pub async fn accept(&self, tag: &str) -> Result<bool> {
        let mut accepting = self.db.begin_writing().await?;
        let done = sqlx::query("UPDATE follow_ups SET state = 'accepted', accepted_at = ? WHERE tag = ? AND state IN ('claimed', 'uncertain')")
            .bind(now())
            .bind(tag)
            .execute(&mut *accepting)
            .await?;
        if done.rows_affected() != 1 {
            return Ok(false);
        }
        sqlx::query(
            "UPDATE ops SET state = 'succeeded', outcome = 'woke: its message is in the session''s own record', finished_at = ?
              WHERE kind = 'resume' AND state IN ('running', 'unknown') AND json_extract(payload, '$.tag') = ?",
        )
        .bind(now())
        .bind(tag)
        .execute(&mut *accepting)
        .await?;
        accepting.commit().await?;
        Ok(true)
    }

    /// Offer `offer` of `tag` has no record in the transcript in time, or
    /// none that can be read: nothing more is done with it without the user.
    pub async fn mark_uncertain(&self, tag: &str, offer: i64) -> Result<bool> {
        let mut alone = self.db.pool().acquire().await?;
        Self::mark_uncertain_within(&mut alone, tag, offer).await
    }

    /// [`Self::mark_uncertain`] as one part of a change that its caller
    /// commits whole, or not at all.
    pub async fn mark_uncertain_within(within: &mut sqlx::SqliteConnection, tag: &str, offer: i64) -> Result<bool> {
        let done = sqlx::query("UPDATE follow_ups SET state = 'uncertain' WHERE tag = ? AND state = 'claimed' AND offers = ?")
            .bind(tag)
            .bind(offer)
            .execute(within)
            .await?;
        Ok(done.rows_affected() == 1)
    }

    /// The run is over, beyond doubt: every message of it that has left and
    /// is not known to have arrived becomes uncertain. Nobody reads the
    /// record of a run that is over, so no receipt would ever settle it.
    /// One that was accepted stays accepted; one that never left stays as
    /// it is. A part of the change that writes the run's end: its caller
    /// commits both, or neither.
    pub async fn run_ended_within(within: &mut sqlx::SqliteConnection, run_id: i64) -> Result<u64> {
        let done = sqlx::query("UPDATE follow_ups SET state = 'uncertain' WHERE run_id = ? AND state = 'claimed'").bind(run_id).execute(within).await?;
        Ok(done.rows_affected())
    }

    /// The user drops a message that is waiting or uncertain. One that is
    /// claimed has left and cannot be called back.
    pub async fn cancel(&self, tag: &str) -> Result<bool> {
        let done = sqlx::query("UPDATE follow_ups SET state = 'cancelled' WHERE tag = ? AND state IN ('queued', 'uncertain')")
            .bind(tag)
            .execute(self.db.pool())
            .await?;
        Ok(done.rows_affected() == 1)
    }

    /// The user sends an uncertain message again: the old one is closed and a
    /// NEW message, with a new tag, waits in its place. Both are parts of the
    /// change `within`, which the caller commits whole or not at all: a
    /// failure cannot lose the message, and whatever else the caller gives up
    /// for it stands or falls with it.
    ///
    /// Only a message that is uncertain at that moment: the statement that
    /// closes it reads its state, so a message whose arrival was seen a
    /// moment before ([`Self::accept`]) is not sent again, and one that is
    /// sent again first is not accepted under its old tag after.
    ///
    /// And only while the message's own run is not over. Nobody sends on
    /// what waits for a run that has ended, so nothing is changed then, and
    /// the message's text is handed back.
    pub async fn send_again_within(within: &mut sqlx::SqliteConnection, tag: &str) -> Result<Again> {
        Self::send_again_as(within, tag, &new_tag()).await
    }

    async fn send_again_as(within: &mut sqlx::SqliteConnection, tag: &str, new_tag: &str) -> Result<Again> {
        let closed = sqlx::query(
            "UPDATE follow_ups SET state = 'cancelled'
              WHERE tag = ? AND state = 'uncertain'
                AND EXISTS (SELECT 1 FROM runs WHERE runs.id = follow_ups.run_id AND runs.ended_at IS NULL)
          RETURNING id, run_id, text, from_actor, by_bot_hq, in_place_of",
        )
        .bind(tag)
        .fetch_optional(&mut *within)
        .await?;
        let Some(row) = closed else {
            // Nothing was closed. Why not is read by the same change, after its own statement.
            let found: Option<(String, String)> = sqlx::query_as("SELECT state, text FROM follow_ups WHERE tag = ?").bind(tag).fetch_optional(&mut *within).await?;
            return match found {
                Some((state, text)) if state == "uncertain" => Ok(Again::RunOver { text }),
                _ => bail!("{tag} is not a message waiting for that decision"),
            };
        };
        let run_id: i64 = row.try_get("run_id")?;
        // The place in line is the first message's, however often it is sent again.
        let place: i64 = match row.try_get::<Option<i64>, _>("in_place_of")? {
            Some(first) => first,
            None => row.try_get("id")?,
        };
        // Sent again as whose it was: a message of bot-hq's own stays bot-hq's own.
        sqlx::query("INSERT INTO follow_ups (run_id, tag, text, from_actor, by_bot_hq, state, in_place_of, created_at) VALUES (?, ?, ?, ?, ?, 'queued', ?, ?)")
            .bind(run_id)
            .bind(new_tag)
            .bind(row.try_get::<String, _>("text")?)
            .bind(row.try_get::<String, _>("from_actor")?)
            .bind(row.try_get::<Option<String>, _>("by_bot_hq")?)
            .bind(place)
            .bind(now())
            .execute(&mut *within)
            .await
            .context("queueing the message again")?;
        Ok(Again::Queued { tag: new_tag.to_string(), run_id })
    }

    async fn stored(&self, filter: &str, id: Option<i64>) -> Result<Vec<Stored>> {
        let sql = format!(
            "SELECT tag, run_id, text, from_actor, by_bot_hq, state, claim_route, offers, claimed_at FROM follow_ups {filter} ORDER BY COALESCE(in_place_of, id), id"
        );
        let mut query = sqlx::query(&sql);
        if let Some(id) = id {
            query = query.bind(id);
        }
        let mut out = Vec::new();
        for row in query.fetch_all(self.db.pool()).await? {
            out.push(Stored {
                tag: row.try_get("tag")?,
                run_id: row.try_get("run_id")?,
                text: row.try_get("text")?,
                from: sender_of(row.try_get::<String, _>("from_actor")?.as_str(), row.try_get::<Option<String>, _>("by_bot_hq")?.as_deref())?,
                state: row.try_get("state")?,
                route: row.try_get("claim_route")?,
                offers: row.try_get("offers")?,
                claimed_at: row.try_get("claimed_at")?,
            });
        }
        Ok(out)
    }

    /// Every follow-up of a run, as they stand in line: oldest first, and a
    /// message that was sent again right after the one it replaces.
    pub async fn for_run(&self, run_id: i64) -> Result<Vec<Stored>> {
        self.stored("WHERE run_id = ?", Some(run_id)).await
    }

    /// Every claim that is still open, across runs: after a restart, and for
    /// the watcher that looks for each one's record.
    pub async fn open_claims(&self) -> Result<Vec<Stored>> {
        self.stored("WHERE state = 'claimed'", None).await
    }

    /// Every message that has left and is not known to have arrived, across
    /// runs: claimed, or uncertain. The session's own record of it settles
    /// either one.
    pub async fn awaiting_receipt(&self) -> Result<Vec<Stored>> {
        self.stored("WHERE state IN ('claimed', 'uncertain')", None).await
    }

    /// The hook's question at the end of a turn: the message that was taken
    /// for it, if one was. See [`Self::at_turn_end`].
    pub async fn turn_end(&self, asked: &TurnEnd) -> Result<Option<Claimed>> {
        Ok(match self.at_turn_end(asked).await? {
            AtTurnEnd::Claimed(claimed) => Some(claimed),
            AtTurnEnd::NotTheRuns | AtTurnEnd::Nothing { .. } => None,
        })
    }

    /// Whether a message that is queued for the run now could be taken at a
    /// turn's end: what [`Self::claim`] asks, without the message. Read in a
    /// statement of its own, so it is a look and no promise: the claim asks
    /// again.
    async fn open_at_turn_end(&self, run_id: i64) -> Result<bool> {
        let open = format!("SELECT EXISTS (SELECT 1 FROM runs r JOIN tasks t ON t.id = r.task_id WHERE r.id = ? AND {NOT_KEPT_BACK} AND {NOTHING_UNSETTLED})");
        Ok(sqlx::query_scalar(&open).bind(run_id).fetch_one(self.db.pool()).await?)
    }

    /// The hook's question at the end of a turn. A follow-up is handed over
    /// only to the run's own session, speaking this version of the words.
    pub async fn at_turn_end(&self, asked: &TurnEnd) -> Result<AtTurnEnd> {
        Ok(self.heard(asked).await?.0)
    }

    /// [`Self::at_turn_end`], with the question's place among what happened
    /// to its run. The place is the order the question came in: it is taken
    /// first of all, before anything is waited for and before it is known
    /// whose question it is, so that nothing found out later can move the
    /// question past what happened meanwhile ([`Rests::asking`]). Whatever
    /// was said of the run's rest before is gone with it. The place is
    /// given back only for a question of the run's own session; what that
    /// question says of the session's rest is for whoever sees its exchange
    /// through ([`Rests::publish`]). A question that is refused says
    /// nothing.
    pub async fn heard(&self, asked: &TurnEnd) -> Result<(AtTurnEnd, Option<Token>)> {
        let place = self.rests.asking(asked.run);
        if asked.v != PROTOCOL {
            tracing::warn!(run = asked.run, v = asked.v, "a turn-end hook speaks another version; it is told nothing");
            return Ok((AtTurnEnd::NotTheRuns, None));
        }
        self.looking_up().await;
        let own: Option<Option<String>> =
            sqlx::query_scalar("SELECT claude_session_id FROM runs WHERE id = ?").bind(asked.run).fetch_optional(self.db.pool()).await?;
        if own.flatten().as_deref() != Some(asked.session_id.as_str()) {
            // Another session is running with this run's settings: a copy, or
            // a file used by hand. It is told nothing, and nothing is claimed.
            tracing::warn!(run = asked.run, "a turn-end hook asked from a session that is not the run's own");
            return Ok((AtTurnEnd::NotTheRuns, None));
        }
        if let Some(path) = &asked.transcript_path {
            sqlx::query("UPDATE runs SET transcript_path = ? WHERE id = ?").bind(path).bind(asked.run).execute(self.db.pool()).await?;
        }
        let _ = self.turn_ends.send(TurnEnded { run_id: asked.run });
        // A turn-end question comes only from a turn that ended as turns do: the session has
        // gone on since any turn an API error ended, whether or not its record has been read
        // since. A continue of bot-hq's own that still waits is for a failure that is behind it:
        // taken back before anything is looked for, so that it is never this question's answer
        // and nothing somebody sent stands behind it (EYES-2 becabf8d). The same of bot-hq's
        // continue after a pause: a session that ended a turn was set going by something else,
        // and is not told to continue after it (EYES-2 f6769e20).
        self.withdraw_own(asked.run).await?;
        let found = match self.claim(asked.run, Route::TurnEnd).await? {
            Some(claimed) => AtTurnEnd::Claimed(claimed),
            None => {
                // No message is handed over at this look: the session's turn has ended, and
                // whoever follows the task for its user is to hear of it. It is counted here, on
                // the run, before the turn's end is offered to anybody, so that an offer nobody
                // takes loses nothing; and whatever keeps a message back (a hold, an open view)
                // keeps no count back. A look that hands a message over is not counted: that
                // session goes on. What the question is answered with later does not change this.
                // Counted with its receipt, in one change: the prompt the hook named, by which the
                // turn's own row in the session's record is later known to have been heard, and
                // is not counted a second time from the record. Checked here too: what comes
                // over the socket is whatever was written to it. A hook that named no prompt (an
                // earlier build's), or what is no id, leaves a receipt all the same, with no
                // prompt: one per counted hook, so that two of them between two readings of the
                // record are two, and each is matched to a row by its time (EYES-2, 2026-11-24).
                let mut counting = self.db.begin_writing().await?;
                let at = now();
                // A turn that ended as turns do: what bot-hq queued by itself after failed ones starts from none again.
                let count = sqlx::query_scalar("UPDATE runs SET turn_ends = turn_ends + 1, turn_end_at = ?, retries = 0 WHERE id = ? RETURNING turn_ends").bind(&at).bind(asked.run).fetch_one(&mut *counting).await?;
                let prompt = asked.prompt.as_deref().filter(|prompt| is_prompt_id(prompt));
                sqlx::query("INSERT INTO turn_end_receipts (run_id, prompt_id, heard_at) VALUES (?, ?, ?)").bind(asked.run).bind(prompt).bind(&at).execute(&mut *counting).await?;
                counting.commit().await?;
                self.looked().await;
                AtTurnEnd::Nothing { open: self.open_at_turn_end(asked.run).await?, count }
            }
        };
        Ok((found, Some(place)))
    }

    /// Hold the turn ends in a reading of run `run`'s record against the
    /// turn ends its hooks reported, and count those no hook reported.
    ///
    /// A hook can fail to reach bot-hq: the app is not running (a restart),
    /// or its socket is not there. Claude Code writes a turn's own row
    /// (`turn_duration`) all the same, and writes it AFTER the turn's `Stop`
    /// hooks are through. So when such a row can be read, a hook of its turn
    /// that did reach bot-hq has been counted already, and left its receipt
    /// (`turn_end_receipts`): no question can still come for a row that is
    /// there. Each row later than the run's cursor (`runs.recovered_to`, the
    /// time of the newest row judged, kept as exact as the record wrote it)
    /// is judged once, in the record's order:
    ///
    /// - **Heard**, when a receipt of the run vouches for it: one written at
    ///   most [`RECEIPT_STANDS_SECS`] before the row and not after it, whose
    ///   prompt is the row's (or either names none), with nothing between
    ///   the two that shows the turn went on after that hook: no row of a
    ///   hook's reason in the record, and no message claimed at a turn's end.
    ///   Bounded by the row, so a later turn's claim takes nothing from an
    ///   earlier turn's receipt.
    /// - **Counted** otherwise, as a hook's is (`turn_ends`, `turn_end_at`
    ///   where it is later): whoever follows the task is told of it as of
    ///   any turn end they were not told of.
    ///
    /// Either way every receipt written up to that row has had its turn and
    /// is removed, and the cursor moves to the row, in the one change that
    /// counts: a second judging, or one after a restart, counts nothing
    /// again. A run with no cursor is one an earlier build began: its cursor
    /// is set to now, and nothing before it is judged (what its hooks
    /// reported then left no receipts to judge by).
    ///
    /// **What the record cannot tell apart.** A hook that was counted and
    /// whose message, claimed while its question was open, is not known to
    /// have arrived: a turn's end that follows within the time is counted,
    /// though it may be the one the hook reported. Counted twice in doubt,
    /// never lost.
    pub async fn judge_turn_ends(&self, run: i64, facts: &Facts) -> Result<Judged> {
        let read = |text: &str| DateTime::parse_from_rfc3339(text).ok().map(|at| at.with_timezone(&Utc));
        let cursor: Option<Option<String>> = sqlx::query_scalar("SELECT recovered_to FROM runs WHERE id = ? AND ended_at IS NULL").bind(run).fetch_optional(self.db.pool()).await?;
        let Some(cursor) = cursor else {
            return Ok(Judged::default());
        };
        let Some(read_to) = cursor.as_deref().and_then(read) else {
            // No cursor: an earlier build's run. (Or one that cannot be read, which is put right
            // the same way.) From now on its rows are judged.
            if cursor.is_some() {
                tracing::warn!(run, "a run's record cursor could not be read; it is set to now");
            }
            sqlx::query("UPDATE runs SET recovered_to = ?1 WHERE id = ?2 AND recovered_to IS ?3").bind(now()).bind(run).bind(&cursor).execute(self.db.pool()).await?;
            return Ok(Judged::default());
        };
        if !facts.turn_ends().any(|(at, _)| at > read_to) {
            return Ok(Judged::default());
        }
        let mut change = self.db.begin_writing().await?;
        // Asked again from the writer's place: another judging may have come first.
        let cursor: Option<String> = sqlx::query_scalar("SELECT recovered_to FROM runs WHERE id = ? AND ended_at IS NULL").bind(run).fetch_optional(&mut *change).await?.flatten();
        let Some(mut read_to) = cursor.as_deref().and_then(read) else {
            return Ok(Judged::default());
        };
        // Every time is compared as a time, never as text: a row of the record may be written
        // finer than to the millisecond, and what bot-hq writes is not. A receipt whose time
        // cannot be read vouches for nothing and goes with the first row judged.
        let receipts: Vec<(i64, Option<String>, Option<DateTime<Utc>>)> = sqlx::query_as::<_, (i64, Option<String>, String)>("SELECT id, prompt_id, heard_at FROM turn_end_receipts WHERE run_id = ? ORDER BY id")
            .bind(run)
            .fetch_all(&mut *change)
            .await?
            .into_iter()
            .map(|(id, prompt, heard)| (id, prompt, read(&heard)))
            .collect();
        let mut went_on: Vec<DateTime<Utc>> = sqlx::query_scalar::<_, String>("SELECT claimed_at FROM follow_ups WHERE run_id = ? AND claim_route = 'turn_end' AND claimed_at IS NOT NULL")
            .bind(run)
            .fetch_all(&mut *change)
            .await?
            .iter()
            .filter_map(|claimed| read(claimed))
            .collect();
        went_on.extend_from_slice(facts.went_on());
        let stands = chrono::Duration::seconds(RECEIPT_STANDS_SECS);
        let (mut judged, mut newest_counted) = (Judged::default(), None);
        // The row judged before the one at hand, in this judging: the receipts written up to it
        // have had their turn.
        let mut spent_to: Option<DateTime<Utc>> = None;
        for (at, prompt) in facts.turn_ends() {
            if at <= read_to {
                continue;
            }
            let vouched = receipts.iter().filter_map(|(_, named, heard)| Some((named, (*heard)?))).any(|(named, heard)| {
                spent_to.is_none_or(|spent| heard > spent)
                    && heard <= at
                    && at - heard <= stands
                    && (named.is_none() || prompt.is_none() || named.as_deref() == prompt)
                    && !went_on.iter().any(|then| *then > heard && *then <= at)
            });
            if vouched {
                judged.heard += 1;
            } else {
                judged.counted += 1;
                newest_counted = Some(at);
            }
            (read_to, spent_to) = (at, Some(at));
        }
        if let Some(at) = newest_counted {
            // When the last turn ended, as every time of this database is written: to the
            // millisecond. Moved only forward: a hook may have counted a later one already.
            let last: Option<String> = sqlx::query_scalar("SELECT turn_end_at FROM runs WHERE id = ?").bind(run).fetch_one(&mut *change).await?;
            let later = last.as_deref().and_then(read).is_none_or(|last| last < at);
            let at = at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
            sqlx::query("UPDATE runs SET turn_ends = turn_ends + ?1, turn_end_at = CASE WHEN ?2 THEN ?3 ELSE turn_end_at END WHERE id = ?4")
                .bind(i64::from(judged.counted))
                .bind(later)
                .bind(at)
                .bind(run)
                .execute(&mut *change)
                .await?;
        }
        for (id, _, heard) in &receipts {
            if heard.is_none_or(|heard| heard <= read_to) {
                sqlx::query("DELETE FROM turn_end_receipts WHERE id = ?").bind(id).execute(&mut *change).await?;
            }
        }
        // The cursor is the row's own time, as exact as the record has it (EYES-2 56ff3a75): cut
        // to the millisecond, a row written finer than that would be later than its own cursor
        // at every reading, and be counted again and again.
        // Each row judged is a turn that ended as turns do: the continues bot-hq queued by itself start from none again.
        sqlx::query("UPDATE runs SET recovered_to = ?1, retries = 0 WHERE id = ?2").bind(read_to.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)).bind(run).execute(&mut *change).await?;
        change.commit().await?;
        Ok(judged)
    }
}

/// Part of a claim's own statement (aliases `f`, `r`, `?1` the route): a
/// message of bot-hq's own is taken only for a wake, never at a turn's end
/// (a session that ends a turn has gone on by other means); and its
/// continue after an API error only
/// while the failure it was queued for is the one that stands on its run.
/// Whatever takes a stale one back does so first; this is what holds when
/// that has not happened yet.
const CONTINUE_STILL_MEANT: &str = "(f.by_bot_hq IS NULL OR (?1 = 'resume' AND (f.by_bot_hq <> 'continue_after_api_error' OR (r.failed_turn_at IS NOT NULL AND r.retry_at = r.failed_turn_at))))";

/// How long the turn ends of a session that keeps work of its own in flight
/// are held back from its project's Driver at most: a session that waits for
/// its own background commands ends a turn each time one reports (twenty in
/// 46 minutes on 2026-11-24, thirteen of them in 80 seconds), and each was a
/// Driver turn of nothing new.
pub const TURN_ENDS_HELD: std::time::Duration = std::time::Duration::from_secs(600);

/// A run's hold: until when, and whether its running out was said.
#[derive(Debug, Clone, Copy)]
struct Hold {
    until: std::time::Instant,
    said: bool,
}

/// Claude Code's words for an API error that waiting can cure: bot-hq
/// queues its own continue for these and for no other. `server_error` was
/// seen (the API host could not be reached, 2026-11-24, 2.1.331); the other
/// two were read in that program, not seen.
pub const PASSING_ERRORS: [&str; 3] = ["server_error", "overloaded", "rate_limit"];

/// How many continues bot-hq queues for a run in a row, between two turn
/// ends of the ordinary kind. They go about an hour apart at the soonest
/// (Claude Code's retirement of the idle session), so this is hours.
pub const CONTINUES_IN_A_ROW: i64 = 8;

/// How long after a hook's turn end was counted the turn's own row in the
/// session's record may be written and still be taken for that hook's: the
/// hook's question may be kept open ([`crate::native::hook::TURN_END_WAIT`]),
/// and the user's own `Stop` hooks run beside ours before Claude Code writes
/// the row.
pub const RECEIPT_STANDS_SECS: i64 = 120;

/// What a judging of a record's turn ends came to
/// ([`FollowUps::judge_turn_ends`]).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Judged {
    /// Turn ends a hook had reported.
    pub heard: u32,
    /// Turn ends no hook had reported: counted now.
    pub counted: u32,
}

/// Whether what the hook said after an answer sends the message back to the
/// queue. Only its own word that it never began to write does.
#[cfg_attr(not(unix), allow(dead_code))] // asked by the socket server, which is built on Unix
fn sends_back(report: Option<Outcome>) -> bool {
    report == Some(Outcome::NotPrinted)
}

/// The app's side of the turn-end hook: a Unix socket in the area's folder.
#[cfg(unix)]
mod socket {
    use std::io::ErrorKind;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use anyhow::{bail, ensure, Context, Result};
    use tokio::time::Instant;

    use super::{sends_back, AtTurnEnd, Counted, Ended, FollowUps, Moment, Offer, Route};
    use crate::native::hook::{Answer, Report, TurnEnd};
    use crate::native::rest::Word;

    /// Who is offered a turn's end that nothing waited for, and how long the
    /// hook's question is kept open for them at most.
    #[derive(Clone)]
    pub struct Offered {
        pub moment: Moment,
        pub wait: Duration,
        /// Told of every turn's end that was counted, after its answer.
        pub counted: Option<Counted>,
    }

    /// The longest path a Unix socket can be bound to on macOS, with room to spare.
    const MAX_SOCKET_PATH_BYTES: usize = 100;

    /// How many callers are served at once.
    const SLOTS: u32 = 64;

    /// How long an exchange still listens for the hook's report once the
    /// server is stopping.
    const LAST_WORD: Duration = Duration::from_secs(1);

    /// A stop's wait ran out with this many exchanges still under way. They
    /// go on, so the area's database has to stay open for them.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct StillServing(pub usize);

    impl std::fmt::Display for StillServing {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{} exchange(s) with a turn-end hook are still under way", self.0)
        }
    }

    impl std::error::Error for StillServing {}

    /// Which file a socket is, by device and file number: enough to tell the
    /// one a server made from anything put in its place. Its limit: a file
    /// system may give a removed file's number to a later file. That is not
    /// expected while the server still listens, since its socket file is then
    /// still in use; it has not been measured.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct SocketFile {
        device: u64,
        inode: u64,
    }

    impl SocketFile {
        fn of(found: &std::fs::Metadata) -> Option<Self> {
            use std::os::unix::fs::{FileTypeExt, MetadataExt};
            found.file_type().is_socket().then(|| Self { device: found.dev(), inode: found.ino() })
        }

        /// The socket at `path`, when a socket is what is there. A link is
        /// not followed: a link is not a socket.
        fn at(path: &Path) -> Option<Self> {
            Self::of(&std::fs::symlink_metadata(path).ok()?)
        }
    }

    /// The listening socket and its accept loop. Dropping it stops the
    /// accepting and removes the socket file, if that is still its own.
    pub struct HookServer {
        path: PathBuf,
        /// The socket file this server made, until it has removed it.
        made: Option<SocketFile>,
        /// The accept loop, until a stop has ended it.
        accepting: Option<tokio::task::JoinHandle<()>>,
        /// One slot per exchange under way.
        slots: Arc<tokio::sync::Semaphore>,
        /// Tells the exchanges under way that the server is stopping. They
        /// are told the same when the server is dropped.
        stopping: tokio::sync::watch::Sender<bool>,
    }

    impl Drop for HookServer {
        fn drop(&mut self) {
            self.remove_own_socket();
            if let Some(accepting) = &self.accepting {
                accepting.abort();
            }
        }
    }

    impl HookServer {
        pub fn path(&self) -> &Path {
            &self.path
        }

        /// How many exchanges are under way right now.
        pub fn under_way(&self) -> usize {
            (SLOTS as usize).saturating_sub(self.slots.available_permits())
        }

        /// Only the socket this server made is its to remove. Whatever else
        /// is at the path by now, a newer server's socket or a file, is left
        /// alone. Looked at while this server still listens, and removed at
        /// once; between those two steps nothing is checked again.
        fn remove_own_socket(&mut self) {
            if let Some(made) = self.made.take() {
                if SocketFile::at(&self.path) == Some(made) {
                    let _ = std::fs::remove_file(&self.path);
                }
            }
        }

        /// Stop: no new caller is taken, and the exchanges under way get
        /// `wait` to end. `Ok` means none is under way and none can begin;
        /// only then may the area's database be closed. After `Err` the stop
        /// can be asked again; it then only waits.
        ///
        /// What a stop does to an exchange depends on where it is:
        /// - waiting for the hook's question: it ends at once. Nothing was
        ///   claimed, and the hook, unanswered, prints nothing;
        /// - keeping the question open for whoever was offered the turn's
        ///   end: it ends at once, the same way. Nothing was claimed, and
        ///   the offer is withdrawn;
        /// - looking for a waiting message, or between a claim and its
        ///   answer: it is left to finish. A stop never comes between a
        ///   claim and the sending of its answer;
        /// - waiting for the hook's report: it listens one second more
        ///   (`LAST_WORD`), then ends. The claim stands either way.
        ///
        /// A stop never sends a claimed message back to the queue. (Apart
        /// from a stop, an exchange as a whole has 60 seconds; one that is
        /// stuck that long is cut wherever it is, and a claim it made stands.)
        pub async fn shut_down(&mut self, wait: Duration) -> Result<(), StillServing> {
            self.remove_own_socket();
            if let Some(accepting) = self.accepting.take() {
                accepting.abort();
                let _ = accepting.await;
            }
            self.stopping.send_replace(true);
            if tokio::time::timeout(wait, self.slots.acquire_many(SLOTS)).await.is_ok() {
                return Ok(());
            }
            match self.under_way() {
                0 => Ok(()),
                still => Err(StillServing(still)),
            }
        }

        /// Listen at `path`. A socket left there by an earlier run, one that
        /// nothing answers on, is replaced. Anything else at the path stays
        /// and the server is refused: a file, a folder, a link, a socket that
        /// answers, a socket that cannot be asked.
        ///
        /// One app per data folder is what the app's own start-up lock
        /// ensures; this check is the second line, not the first.
        pub async fn bind(path: &Path, follow_ups: FollowUps) -> Result<Self> {
            Self::bind_with(path, follow_ups, None).await
        }

        /// [`Self::bind`], with who is offered a turn's end that nothing
        /// waited for.
        pub async fn bind_with(path: &Path, follow_ups: FollowUps, offered: Option<Offered>) -> Result<Self> {
            let bytes = path.as_os_str().len();
            ensure!(bytes <= MAX_SOCKET_PATH_BYTES, "the hook's socket path is {bytes} bytes; a socket path can be at most {MAX_SOCKET_PATH_BYTES}: {}", path.display());
            remove_dead_socket(path).await?;
            let listener = tokio::net::UnixListener::bind(path).with_context(|| format!("listening at {}", path.display()))?;
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            }
            let made = SocketFile::at(path).with_context(|| format!("the socket made at {} is no longer there", path.display()))?;
            let slots = Arc::new(tokio::sync::Semaphore::new(SLOTS as usize));
            let free = slots.clone();
            let (stopping, told) = tokio::sync::watch::channel(false);
            let accepting = tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    // With every slot taken the caller is hung up on: its hook prints nothing.
                    let Ok(slot) = free.clone().try_acquire_owned() else {
                        continue;
                    };
                    let (follow_ups, told, offered) = (follow_ups.clone(), told.clone(), offered.clone());
                    tokio::spawn(async move {
                        let _slot = slot;
                        let _ = tokio::time::timeout(Duration::from_secs(60), exchange(stream, &follow_ups, told, offered)).await;
                    });
                }
            });
            Ok(Self { path: path.to_path_buf(), made: Some(made), accepting: Some(accepting), slots, stopping })
        }
    }

    /// Make way for a new socket at `path` when what is there is a socket
    /// that nothing answers on. Nothing there is fine too. Anything else is
    /// an error, and it is not touched.
    async fn remove_dead_socket(path: &Path) -> Result<()> {
        let found = match std::fs::symlink_metadata(path) {
            Err(none) if none.kind() == ErrorKind::NotFound => return Ok(()),
            Err(other) => return Err(other).with_context(|| format!("looking at {}", path.display())),
            Ok(found) => found,
        };
        let Some(found) = SocketFile::of(&found) else {
            bail!("{} is not a socket; it is left as it is, and the hook's socket cannot be made in its place", path.display());
        };
        let cannot_tell = || format!("cannot tell whether anything still answers on {}; it is left as it is", path.display());
        match tokio::time::timeout(Duration::from_secs(2), tokio::net::UnixStream::connect(path)).await {
            Err(_) => bail!("{}", cannot_tell()),
            Ok(Ok(_)) => bail!("something already answers on {}", path.display()),
            // Nobody listens on it: an earlier run left it.
            Ok(Err(refused)) if refused.kind() == ErrorKind::ConnectionRefused => {}
            Ok(Err(gone)) if gone.kind() == ErrorKind::NotFound => return Ok(()),
            Ok(Err(other)) => return Err(other).with_context(cannot_tell),
        }
        // Removed only if it is still the socket that was just asked.
        ensure!(SocketFile::at(path) == Some(found), "{} changed while it was being looked at; it is left as it is", path.display());
        std::fs::remove_file(path).with_context(|| format!("removing the dead socket at {}", path.display()))
    }

    /// Returns once the server is stopping, or is gone.
    async fn stopping(told: &mut tokio::sync::watch::Receiver<bool>) {
        let _ = told.wait_for(|stopping| *stopping).await;
    }

    /// Returns when a message was queued for `run`, or when words of queued
    /// messages were missed: the claim that follows reads what is there.
    async fn queued_for(heard: &mut tokio::sync::broadcast::Receiver<i64>, run: i64) {
        use tokio::sync::broadcast::error::RecvError;
        loop {
            match heard.recv().await {
                Ok(of) if of == run => return,
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => return,
                Err(RecvError::Closed) => std::future::pending::<()>().await,
            }
        }
    }

    /// One question, one answer, and the hook's last word.
    async fn exchange(stream: tokio::net::UnixStream, follow_ups: &FollowUps, mut told: tokio::sync::watch::Receiver<bool>, offered: Option<Offered>) -> Option<()> {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
        let (from_hook, mut to_hook) = stream.into_split();
        let mut lines = tokio::io::BufReader::new(from_hook.take(64 * 1024)).lines();
        // Nothing is claimed before the question: a stop ends the wait for it.
        let asked = tokio::select! {
            biased;
            _ = stopping(&mut told) => return None,
            asked = tokio::time::timeout(Duration::from_secs(5), lines.next_line()) => asked.ok()?.ok()??,
        };
        let asked: TurnEnd = serde_json::from_str(&asked).ok()?;
        // One time limit for whatever is done for this turn's end before its
        // answer, set before any of it is prepared.
        let offer = offered.as_ref().map(|offered| Offer::until(Instant::now() + offered.wait));
        // Listened for from before the first look for a waiting message: one
        // that is queued just after that look is heard, and not waited out.
        let mut queued = follow_ups.queued();
        // In a look for a waiting message nothing cuts in, a stop included,
        // until its answer is written: a claim is made and its answer sent,
        // or neither.
        let (found, place) = follow_ups.heard(&asked).await.ok()?;
        // A turn that ended with work of the session's own still in flight is routine progress:
        // the session goes on by itself. It was counted like any; it is not offered to anybody,
        // its question is not kept open, and nobody is told that something may be untold, until
        // the run ends a turn with nothing in flight or the hold runs out
        // ([`FollowUps::hold_turn_end`]). A message that waited was handed over by the first look,
        // as at any turn's end. A turn end that names nothing in flight, or does not say, ends
        // the hold: it is offered as before, and its own message covers the ones before it.
        let mut own_work = Word::of(asked.in_flight, asked.scheduled) == Word::OwnWork;
        if let AtTurnEnd::Nothing { count, .. } = &found {
            if own_work && offered.is_some() {
                // A hold that could not be made (its lookup failed) would leave nobody to say when
                // it runs out: such a turn end is told as any other is (EYES-2, 2026-11-24).
                if let Err(failed) = follow_ups.hold_turn_end(asked.run, *count).await {
                    tracing::warn!(run = asked.run, "a turn end could not be held back, and is told as any: {failed:#}");
                    own_work = false;
                }
            } else {
                follow_ups.release_hold(asked.run);
            }
        }
        // A first look that handed nothing over counted the turn's end on its run.
        let counted = offered.as_ref().and_then(|offered| offered.counted.clone()).filter(|_| matches!(found, AtTurnEnd::Nothing { .. }) && !own_work);
        let claimed = match (found, offered, offer) {
            (AtTurnEnd::Claimed(claimed), ..) => Some(claimed),
            (AtTurnEnd::Nothing { open: true, count }, Some(offered), Some(offer)) if !own_work => {
                let through = (offered.moment)(Ended { count, run: asked.run, last_message: asked.last_message.clone(), offer: offer.clone() });
                // The question is kept open, and nothing is claimed meanwhile: a stop ends this wait at once.
                let stopped = tokio::select! {
                    biased;
                    _ = stopping(&mut told) => true,
                    _ = tokio::time::sleep_until(offer.ends_at()) => false,
                    _ = queued_for(&mut queued, asked.run) => false,
                    _ = through => false,
                };
                // Whatever ended the wait, the turn's end is no longer held open: what was
                // begun for the offer and has not left bot-hq is not to leave it now.
                offer.withdraw();
                if stopped {
                    return None;
                }
                follow_ups.claim(asked.run, Route::TurnEnd).await.ok()?
            }
            _ => None,
        };

        let mut answer = serde_json::to_string(&Answer { follow_up: claimed.as_ref().map(|c| c.follow_up.clone()) }).ok()?;
        answer.push('\n');
        // Whether or not this write succeeds, the claim stands: a failed write
        // does not prove the hook got nothing it could use.
        let written = to_hook.write_all(answer.as_bytes()).await.is_ok();
        // What the question said of the session's rest is kept only here: its
        // answer written, nothing handed over with it, and (by its place)
        // nothing newer known of the run. An exchange that was refused, cut
        // short by a stop, or lost its hook says nothing.
        if let (None, Some(place), true) = (&claimed, place, written) {
            follow_ups.rests().publish(place, Word::of(asked.in_flight, asked.scheduled));
        }
        // The turn's end is on its run, and its offer is over: whoever tells of what was not
        // told hears that something may be there. Whether the offer was taken is theirs to see.
        if let Some(counted) = counted {
            counted(asked.run).await;
        }
        let claimed = claimed?;
        // The claim stands whatever comes now. A stop shortens the wait for the report.
        let report = tokio::select! {
            report = tokio::time::timeout(Duration::from_secs(10), lines.next_line()) => report.ok().and_then(|line| line.ok().flatten()),
            _ = async { stopping(&mut told).await; tokio::time::sleep(LAST_WORD).await } => None,
        };
        let report = report.and_then(|line| serde_json::from_str::<Report>(&line).ok()).map(|report| report.outcome);
        if sends_back(report) {
            let _ = follow_ups.not_delivered(&claimed.follow_up.tag, claimed.offer).await;
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const SESSION: &str = "2db186c2-7d3d-43d9-9ecd-d75125f27323";
    /// A database with one task and one run of it, whose session is `SESSION`.
    async fn world(db: &NativeDb) -> (FollowUps, i64) {
        sqlx::query("INSERT INTO tasks (project, number, file_path, title, status, created_at, updated_at) VALUES ('pilot', 1, 'tasks/001.md', 't', 'running', 'now', 'now')")
            .execute(db.pool())
            .await
            .unwrap();
        let run = sqlx::query("INSERT INTO runs (task_id, name_tag, claude_session_id) VALUES (1, 'bhq-pilot-t1-r1-a1b2', ?)")
            .bind(SESSION)
            .execute(db.pool())
            .await
            .unwrap()
            .last_insert_rowid();
        (FollowUps::new(db.clone()), run)
    }

    async fn state(f: &FollowUps, tag: &str) -> String {
        sqlx::query_scalar("SELECT state FROM follow_ups WHERE tag = ?").bind(tag).fetch_one(f.db.pool()).await.unwrap()
    }

    /// [`FollowUps::send_again_within`] as a change of its own, under the
    /// tag `new` when one is given.
    async fn send_again_as(f: &FollowUps, tag: &str, new: Option<&str>) -> Result<Again> {
        let mut change = f.db.pool().begin().await?;
        let again = match new {
            Some(new) => FollowUps::send_again_as(&mut change, tag, new).await?,
            None => FollowUps::send_again_within(&mut change, tag).await?,
        };
        change.commit().await?;
        Ok(again)
    }

    /// The tag a message was queued again under. For a message of a run
    /// that goes on: any other answer than "queued again", or a refusal, is
    /// this test's failure, so that it cannot pass for a refusal.
    async fn send_again(f: &FollowUps, tag: &str) -> Result<String> {
        match send_again_as(f, tag, None).await? {
            Again::Queued { tag, .. } => Ok(tag),
            other => panic!("not queued again, and not refused: {other:?}"),
        }
    }

    fn question(run: i64, session: &str) -> TurnEnd {
        TurnEnd { v: PROTOCOL, run, session_id: session.into(), stop_hook_active: false, transcript_path: Some("/x/t.jsonl".into()), last_message: Default::default(), in_flight: None, scheduled: None, prompt: None }
    }

    /// A turn's end that hands no message over is counted on its run, at the
    /// question's own look, with the time. One that hands a message over is
    /// not: that session goes on. What keeps a message back (a hold, an open
    /// view) keeps no count back. And only the run's own session, in this
    /// version of the words, is counted for.
    #[tokio::test]
    async fn a_turn_end_that_hands_no_message_over_is_counted_on_its_run() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        let counted = || async { sqlx::query_as::<_, (i64, Option<String>)>("SELECT turn_ends, turn_end_at FROM runs WHERE id = ?").bind(run).fetch_one(db.pool()).await.unwrap() };
        assert_eq!(counted().await, (0, None));
        // Nothing waits for the session.
        assert_eq!(f.at_turn_end(&question(run, SESSION)).await.unwrap(), AtTurnEnd::Nothing { open: true, count: 1 });
        let (count, at) = counted().await;
        assert!(count == 1 && at.as_deref().is_some_and(|at| at.starts_with("20")), "{count} {at:?}");
        // A message is handed over at the look.
        f.enqueue(run, "Go on.", Sender::User).await.unwrap();
        assert!(matches!(f.at_turn_end(&question(run, SESSION)).await.unwrap(), AtTurnEnd::Claimed(_)));
        assert_eq!(counted().await.0, 1, "a turn's end that was answered with a message was counted");
        // A message waits and is kept back: the task is on hold, then its session is open in a view.
        f.enqueue(run, "And this.", Sender::User).await.unwrap();
        sqlx::query("UPDATE tasks SET hold = 1").execute(db.pool()).await.unwrap();
        assert_eq!(f.at_turn_end(&question(run, SESSION)).await.unwrap(), AtTurnEnd::Nothing { open: false, count: 2 });
        assert_eq!(counted().await.0, 2, "a turn's end of a task on hold was not counted");
        sqlx::query("UPDATE tasks SET hold = 0").execute(db.pool()).await.unwrap();
        sqlx::query("UPDATE runs SET attached = 1").execute(db.pool()).await.unwrap();
        assert_eq!(f.at_turn_end(&question(run, SESSION)).await.unwrap(), AtTurnEnd::Nothing { open: false, count: 3 });
        assert_eq!(counted().await.0, 3, "a turn's end of a session that is open in a view was not counted");
        // Another session with the run's settings, and another version of the words: told nothing, and counted for nothing.
        let mut other_version = question(run, SESSION);
        other_version.v = PROTOCOL + 1;
        for not_the_runs in [question(run, "another-session"), other_version] {
            assert_eq!(f.at_turn_end(&not_the_runs).await.unwrap(), AtTurnEnd::NotTheRuns);
        }
        assert_eq!(counted().await.0, 3);
    }

    /// A turn end that is counted leaves a receipt: its run, the prompt the
    /// hook named, and the time it was counted, written with the count in one
    /// change. One per counted hook: two under one prompt leave two. A turn
    /// end that is answered with a message is not counted and leaves none
    /// (that turn goes on); and nothing that could not be an id is kept,
    /// whatever came over the socket (EYES-2, 2026-11-24).
    #[tokio::test]
    async fn a_counted_turn_end_leaves_a_receipt_of_the_prompt_its_hook_named() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        let receipts = || async { sqlx::query_as::<_, (i64, Option<String>, String)>("SELECT run_id, prompt_id, heard_at FROM turn_end_receipts ORDER BY id").fetch_all(db.pool()).await.unwrap() };
        let asked = |prompt: Option<&str>| TurnEnd { prompt: prompt.map(str::to_string), ..question(run, SESSION) };
        const A: &str = "ad91f5c1-9b4f-42c4-893a-f26fcef90ab2";
        const B: &str = "1f2a11f3-577c-4c11-ae02-ff6921968287";

        assert!(matches!(f.at_turn_end(&asked(Some(A))).await.unwrap(), AtTurnEnd::Nothing { count: 1, .. }));
        let kept = receipts().await;
        assert_eq!(kept.iter().map(|(run, prompt, _)| (*run, prompt.as_deref())).collect::<Vec<_>>(), [(run, Some(A))]);
        let at: Option<String> = sqlx::query_scalar("SELECT turn_end_at FROM runs WHERE id = ?").bind(run).fetch_one(db.pool()).await.unwrap();
        assert_eq!(Some(&kept[0].2), at.as_ref(), "the receipt and the count were not written at one time");
        // A second end under the same prompt, and one under another: one receipt each.
        f.at_turn_end(&asked(Some(A))).await.unwrap();
        f.at_turn_end(&asked(Some(B))).await.unwrap();
        assert_eq!(receipts().await.iter().map(|(_, prompt, _)| prompt.as_deref()).collect::<Vec<_>>(), [Some(A), Some(A), Some(B)]);
        // Answered with a message: not counted, no receipt.
        f.enqueue(run, "Go on.", Sender::User).await.unwrap();
        assert!(matches!(f.at_turn_end(&asked(Some(B))).await.unwrap(), AtTurnEnd::Claimed(_)));
        assert_eq!(receipts().await.len(), 3);
        // No prompt named (an earlier build's hook), or what is no id: counted, and a receipt each,
        // with no prompt. One per counted hook: two between two readings of the record are two.
        for no_id in [None, Some(""), Some("short"), Some("has a space in it, and is long enough"), Some("'; DROP TABLE runs; --")] {
            f.at_turn_end(&asked(no_id)).await.unwrap();
        }
        let kept = receipts().await;
        assert_eq!(kept.len(), 8);
        assert!(kept[3..].iter().all(|(_, prompt, _)| prompt.is_none()), "{kept:?}");
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT turn_ends FROM runs WHERE id = ?").bind(run).fetch_one(db.pool()).await.unwrap(), 8);
        // Not the run's own session: nothing counted, nothing kept.
        assert_eq!(f.at_turn_end(&TurnEnd { prompt: Some(A.into()), ..question(run, "another-session") }).await.unwrap(), AtTurnEnd::NotTheRuns);
        assert_eq!(receipts().await.len(), 8);
    }

    /// A message of bot-hq's own is queued with its reason, as a part of the
    /// change that is the reason for it. Its session is told that bot-hq
    /// sent it, not the user; what is done for it is journaled under who
    /// asked for what led to it; sent again, it is still bot-hq's own. And
    /// nobody queues one as anybody's by the ordinary way.
    #[tokio::test]
    async fn a_message_of_bot_hqs_own_is_told_as_bot_hqs_and_journaled_under_who_asked() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        let mut change = db.begin_writing().await.unwrap();
        let tag = FollowUps::enqueue_own_within(&mut change, run, &Own::ResumeAfterPause { waited: false }, "driver").await.unwrap();
        change.commit().await.unwrap();
        let stored: (String, String, Option<String>, String) = sqlx::query_as("SELECT from_actor, state, by_bot_hq, text FROM follow_ups WHERE tag = ?").bind(&tag).fetch_one(db.pool()).await.unwrap();
        assert_eq!((stored.0.as_str(), stored.1.as_str(), stored.2.as_deref()), ("driver", "queued", Some("resume_after_pause")));
        assert_eq!(stored.3, "The user paused this project while you were working, and has resumed it. Your turn was interrupted: continue where you stopped; check what is already done before repeating anything.");

        let claimed = f.claim(run, Route::Resume).await.unwrap().expect("the message");
        assert_eq!((claimed.follow_up.from, claimed.by.as_str(), claimed.follow_up.tag.as_str()), (Sender::BotHq, "driver", tag.as_str()));
        assert!(crate::native::hook::block_reason(&claimed.follow_up).starts_with(&format!("[follow-up {tag} from bot-hq itself, not the user] The user paused this project")));
        assert_eq!(f.awaiting_receipt().await.unwrap()[0].from, Sender::BotHq);
        // Not known to have arrived, and sent again: the new one is bot-hq's own too.
        f.mark_uncertain(&tag, claimed.offer).await.unwrap();
        let Again::Queued { tag: again, .. } = send_again_as(&f, &tag, None).await.unwrap() else { panic!("not queued again") };
        let claimed = f.claim(run, Route::Resume).await.unwrap().expect("the message, again");
        assert_eq!((claimed.follow_up.from, claimed.by.as_str(), claimed.follow_up.tag == again), (Sender::BotHq, "driver", true));

        // The other wording of it, and the other reason; and who it may be journaled under.
        assert_eq!(
            Own::ContinueAfterApiError { error: "server_error".into() }.text(),
            "Your last turn was ended by an API error (server_error), not by you. If you were not finished, continue where you stopped; check what is already done before repeating anything."
        );
        let waited = Own::ResumeAfterPause { waited: true }.text();
        assert!(waited.contains("Your question was not answered, and this message is not an answer to it: ask it again") && !waited.contains("  "), "{waited}");
        assert_eq!((Own::ResumeAfterPause { waited: true }.kind(), Own::ContinueAfterApiError { error: "x".into() }.kind()), ("resume_after_pause", "continue_after_api_error"));
        let mut change = db.begin_writing().await.unwrap();
        assert!(FollowUps::enqueue_own_within(&mut change, run, &Own::ResumeAfterPause { waited: false }, "bot-hq").await.is_err());
        drop(change);
        // By the ordinary way a message is somebody's.
        assert!(f.enqueue(run, "Go on.", Sender::BotHq).await.is_err());
    }

    /// bot-hq's own continue after a turn that an API error ended: queued
    /// once for each failure, for an error that passes, when nothing keeps
    /// it back and nobody's own message is on its way; asked again and
    /// again, so that what kept it back lets it through when it is gone
    /// (EYES-2, 2026-11-24); eight in a row at most, counted from the run's
    /// last turn end of the ordinary kind.
    #[tokio::test]
    async fn bot_hqs_continue_is_queued_once_for_a_failure_that_passes_when_nothing_keeps_it_back() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        sqlx::query("INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES ('pilot', '/u/pilot', '/n/pilot', 'git@example.invalid:pilot.git', 'then')").execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, state, started_at) VALUES (1, ?, 'start', 'driver', 'succeeded', 'then')").bind(run).execute(db.pool()).await.unwrap();
        let set = |sql: &'static str| {
            let db = db.clone();
            async move {
                sqlx::query(sql).execute(db.pool()).await.unwrap();
            }
        };
        let own = || async { sqlx::query_as::<_, (String, String, String)>("SELECT tag, from_actor, state FROM follow_ups WHERE by_bot_hq = 'continue_after_api_error' ORDER BY id").fetch_all(db.pool()).await.unwrap() };
        let tries = || async { sqlx::query_as::<_, (i64, Option<String>)>("SELECT retries, retry_at FROM runs WHERE id = 1").fetch_one(db.pool()).await.unwrap() };

        // No failed turn: nothing.
        assert_eq!(f.continue_after_failure(run).await.unwrap(), None);
        set("UPDATE runs SET failed_turn_at = '2026-11-24T12:02:27.164Z', failed_turn_error = 'server_error' WHERE id = 1").await;
        // What keeps it back, one at a time: each is asked again once it is gone.
        for (keeps, lets) in [
            ("UPDATE tasks SET hold = 1", "UPDATE tasks SET hold = 0"),
            ("UPDATE tasks SET status = 'done'", "UPDATE tasks SET status = 'running'"),
            ("UPDATE tasks SET status = 'dropped'", "UPDATE tasks SET status = 'running'"),
            ("UPDATE projects_native SET paused_at = 'then', paused_by = 'user'", "UPDATE projects_native SET paused_at = NULL, paused_by = NULL"),
            ("UPDATE runs SET failed_turn_error = 'authentication_failed'", "UPDATE runs SET failed_turn_error = 'server_error'"),
            ("UPDATE runs SET failed_turn_error = 'unknown'", "UPDATE runs SET failed_turn_error = 'server_error'"),
            ("UPDATE runs SET failed_turn_error = NULL", "UPDATE runs SET failed_turn_error = 'server_error'"),
            ("UPDATE runs SET ended_at = 'then'", "UPDATE runs SET ended_at = NULL"),
            ("UPDATE runs SET retries = 8", "UPDATE runs SET retries = 0"),
            ("INSERT INTO follow_ups (run_id, tag, text, from_actor, state, created_at) VALUES (1, 'fu-00000000000a', 'Go on.', 'user', 'queued', 'then')", "UPDATE follow_ups SET state = 'accepted' WHERE tag = 'fu-00000000000a'"),
            ("UPDATE follow_ups SET state = 'claimed' WHERE tag = 'fu-00000000000a'", "UPDATE follow_ups SET state = 'cancelled' WHERE tag = 'fu-00000000000a'"),
            ("UPDATE follow_ups SET state = 'uncertain' WHERE tag = 'fu-00000000000a'", "UPDATE follow_ups SET state = 'accepted' WHERE tag = 'fu-00000000000a'"),
        ] {
            set(keeps).await;
            assert_eq!(f.continue_after_failure(run).await.unwrap(), None, "{keeps}");
            assert_eq!((own().await.len(), tries().await.1), (0, None), "{keeps}");
            set(lets).await;
        }

        // Nothing keeps it back: queued, once, under who asked for the run's start.
        let mut heard = f.queued();
        let tag = f.continue_after_failure(run).await.unwrap().expect("the continue");
        assert_eq!(heard.try_recv().ok(), Some(run), "nobody was told that a message was queued");
        assert_eq!((own().await, tries().await), (vec![(tag.clone(), "driver".to_string(), "queued".to_string())], (1, Some("2026-11-24T12:02:27.164Z".to_string()))));
        // Asked again while it waits, after it left, after it arrived, after the user dropped it: not for this failure again.
        for state in ["queued", "claimed", "uncertain", "accepted", "cancelled"] {
            sqlx::query("UPDATE follow_ups SET state = ? WHERE tag = ?").bind(state).bind(&tag).execute(db.pool()).await.unwrap();
            assert_eq!(f.continue_after_failure(run).await.unwrap(), None, "{state}");
        }
        // The session is woken, and fails again: another failure, another continue.
        set("UPDATE runs SET failed_turn_at = '2026-11-24T13:10:00.000Z'").await;
        let second = f.continue_after_failure(run).await.unwrap().expect("the second");
        assert_eq!((own().await.len(), tries().await), (2, (2, Some("2026-11-24T13:10:00.000Z".to_string()))));
        // Eight in a row and no more.
        set("UPDATE follow_ups SET state = 'accepted'").await;
        for nth in 3..=8 {
            sqlx::query("UPDATE runs SET failed_turn_at = ?").bind(format!("2026-11-24T14:0{nth}:00.000Z")).execute(db.pool()).await.unwrap();
            assert!(f.continue_after_failure(run).await.unwrap().is_some(), "{nth}");
            set("UPDATE follow_ups SET state = 'accepted'").await;
        }
        set("UPDATE runs SET failed_turn_at = '2026-11-24T15:00:00.000Z'").await;
        assert_eq!(f.continue_after_failure(run).await.unwrap(), None);
        assert_eq!((own().await.len(), tries().await.0), (8, 8));
        // A turn that ends as turns do starts the count from none: by its hook, or by its row in the record.
        assert!(matches!(f.at_turn_end(&question(run, SESSION)).await.unwrap(), AtTurnEnd::Nothing { .. }));
        assert_eq!(tries().await.0, 0);
        assert!(f.continue_after_failure(run).await.unwrap().is_some());
        set("UPDATE follow_ups SET state = 'accepted'").await;
        set("UPDATE runs SET retries = 5, recovered_to = '2026-11-24T09:00:00.000Z'").await;
        f.judge_turn_ends(run, &record::read(&[record::prompt("2026-11-24T16:00:00.000Z", None), record::end("2026-11-24T16:01:00.000Z")])).await.unwrap();
        assert_eq!(tries().await.0, 0);
        assert_ne!(tag, second);

        // With no start on record, it is journaled under the user.
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        sqlx::query("UPDATE runs SET failed_turn_at = 't', failed_turn_error = 'rate_limit' WHERE id = ?").bind(run).execute(db.pool()).await.unwrap();
        let tag = f.continue_after_failure(run).await.unwrap().expect("with no project row and no start on record");
        let by: String = sqlx::query_scalar("SELECT from_actor FROM follow_ups WHERE tag = ?").bind(&tag).fetch_one(db.pool()).await.unwrap();
        assert_eq!(by, "user");
    }

    /// EYES-2 becabf8d. bot-hq's continue can wait an hour for its session
    /// to be retired. A session that goes on by itself meanwhile ends its
    /// turn as turns do, and its hook asks: the continue is taken back
    /// before anything is looked for, whether or not the watcher has read
    /// the record since (here it has not: the failure still stands on the
    /// run), so the session is not told to continue once more. A message of
    /// somebody's own takes the continue's place, and is not behind it. One
    /// that has left keeps its record. And the claim itself takes a
    /// continue only for a wake, for the failure that still stands.
    #[tokio::test]
    async fn a_continue_that_still_waits_is_taken_back_when_the_session_goes_on_or_is_sent_a_message() {
        async fn failed(db: &NativeDb) -> (FollowUps, i64, String) {
            let (f, run) = world(db).await;
            sqlx::query("UPDATE runs SET failed_turn_at = '2026-11-24T12:02:27.164Z', failed_turn_error = 'server_error' WHERE id = ?").bind(run).execute(db.pool()).await.unwrap();
            let tag = f.continue_after_failure(run).await.unwrap().expect("the continue");
            (f, run, tag)
        }
        // The session went on and ended a turn; its hook asks before the watcher has read anything.
        let db = NativeDb::memory().await.unwrap();
        let (f, run, tag) = failed(&db).await;
        assert!(matches!(f.at_turn_end(&question(run, SESSION)).await.unwrap(), AtTurnEnd::Nothing { count: 1, .. }), "the stale continue was handed over at a turn's end");
        assert_eq!(state(&f, &tag).await, "cancelled");
        // Nothing is queued in its place for the same failure, which still stands on the run.
        assert_eq!(f.continue_after_failure(run).await.unwrap(), None);
        // Another session's question takes nothing back.
        let db = NativeDb::memory().await.unwrap();
        let (f, run, tag) = failed(&db).await;
        assert_eq!(f.at_turn_end(&question(run, "another-session")).await.unwrap(), AtTurnEnd::NotTheRuns);
        assert_eq!(state(&f, &tag).await, "queued");

        // Somebody's own message: the continue is taken back in the change that queues it, and the
        // session's next turn end is handed that message, not the continue.
        let mine = f.enqueue(run, "Stop what you were doing; fix the import first.", Sender::User).await.unwrap();
        assert_eq!((state(&f, &tag).await.as_str(), state(&f, &mine).await.as_str()), ("cancelled", "queued"));
        let AtTurnEnd::Claimed(claimed) = f.at_turn_end(&question(run, SESSION)).await.unwrap() else { panic!("the user's message was not handed over") };
        assert_eq!((claimed.follow_up.tag, claimed.follow_up.from), (mine, Sender::User));

        // A continue that has left keeps its record, whatever comes: claimed, and not known to have arrived.
        for left in ["claimed", "uncertain"] {
            let db = NativeDb::memory().await.unwrap();
            let (f, run, tag) = failed(&db).await;
            sqlx::query("UPDATE follow_ups SET state = ?, claim_route = 'resume', claimed_at = 'then', offers = 1 WHERE tag = ?").bind(left).bind(&tag).execute(db.pool()).await.unwrap();
            f.at_turn_end(&question(run, SESSION)).await.unwrap();
            f.enqueue(run, "Go on.", Sender::Driver).await.unwrap();
            assert_eq!(f.withdraw_own(run).await.unwrap(), 0);
            assert_eq!(state(&f, &tag).await, left);
        }

        // The claim's own statement, where nothing took the continue back first: never at a turn's
        // end; with a wake only while the failure it was queued for stands.
        let db = NativeDb::memory().await.unwrap();
        let (f, run, tag) = failed(&db).await;
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap(), None);
        for gone in ["UPDATE runs SET failed_turn_at = NULL, failed_turn_error = NULL", "UPDATE runs SET failed_turn_at = '2026-11-24T13:10:00.000Z', failed_turn_error = 'server_error'"] {
            sqlx::query(gone).execute(db.pool()).await.unwrap();
            assert_eq!(f.claim(run, Route::Resume).await.unwrap(), None, "{gone}");
        }
        assert_eq!(state(&f, &tag).await, "queued");
        sqlx::query("UPDATE runs SET failed_turn_at = '2026-11-24T12:02:27.164Z'").execute(db.pool()).await.unwrap();
        // And a message of somebody's own that waits behind a continue the claim does not take is taken.
        sqlx::query("INSERT INTO follow_ups (run_id, tag, text, from_actor, state, created_at) VALUES (?, 'fu-00000000000b', 'Go on.', 'user', 'queued', 'then')").bind(run).execute(db.pool()).await.unwrap();
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap().map(|claimed| claimed.follow_up.tag), Some("fu-00000000000b".to_string()));
        let woken_with = f.claim(run, Route::Resume).await.unwrap().expect("the continue, for the failure that stands");
        assert_eq!((woken_with.follow_up.tag, woken_with.follow_up.from), (tag, Sender::BotHq));
    }

    /// EYES-2 f6769e20. bot-hq's continue after a pause is for a session
    /// that nothing else sets going. It is the message of a wake, never the
    /// answer to a turn's end; a session that ends a turn was set going by
    /// something else, and the continue is taken back; a message somebody
    /// sends takes its place. One that has left keeps its record.
    #[tokio::test]
    async fn a_continue_after_a_pause_is_never_handed_over_at_a_turns_end_or_behind_somebodys_message() {
        async fn resumed(db: &NativeDb) -> (FollowUps, i64, String) {
            let (f, run) = world(db).await;
            let mut change = db.begin_writing().await.unwrap();
            let tag = FollowUps::enqueue_own_within(&mut change, run, &Own::ResumeAfterPause { waited: false }, "user").await.unwrap();
            change.commit().await.unwrap();
            (f, run, tag)
        }
        // The claim itself: for a wake, and not at a turn's end.
        let db = NativeDb::memory().await.unwrap();
        let (f, run, tag) = resumed(&db).await;
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap(), None);
        assert_eq!(state(&f, &tag).await, "queued");
        assert_eq!(f.claim(run, Route::Resume).await.unwrap().map(|claimed| (claimed.follow_up.tag, claimed.follow_up.from)), Some((tag, Sender::BotHq)));
        // The session ends a turn while it still waits (something else set it going): taken back, nothing handed over.
        let db = NativeDb::memory().await.unwrap();
        let (f, run, tag) = resumed(&db).await;
        assert!(matches!(f.at_turn_end(&question(run, SESSION)).await.unwrap(), AtTurnEnd::Nothing { .. }));
        assert_eq!(state(&f, &tag).await, "cancelled");
        // Somebody's message: it takes the continue's place, and is what the next turn end is handed.
        let db = NativeDb::memory().await.unwrap();
        let (f, run, tag) = resumed(&db).await;
        let mine = f.enqueue(run, "Answer this question and stop: which file was it?", Sender::User).await.unwrap();
        assert_eq!((state(&f, &tag).await.as_str(), state(&f, &mine).await.as_str()), ("cancelled", "queued"));
        let mut asking = db.pool().acquire().await.unwrap();
        assert!(FollowUps::somebodys_message_within(&mut asking, run).await.unwrap());
        drop(asking);
        // One that has left keeps its record, and is no message of somebody's.
        for left in ["claimed", "uncertain"] {
            let db = NativeDb::memory().await.unwrap();
            let (f, run, tag) = resumed(&db).await;
            sqlx::query("UPDATE follow_ups SET state = ?, claim_route = 'resume', claimed_at = 'then', offers = 1 WHERE tag = ?").bind(left).bind(&tag).execute(db.pool()).await.unwrap();
            let mut asking = db.pool().acquire().await.unwrap();
            assert!(!FollowUps::somebodys_message_within(&mut asking, run).await.unwrap());
            drop(asking);
            f.at_turn_end(&question(run, SESSION)).await.unwrap();
            f.enqueue(run, "Go on.", Sender::Driver).await.unwrap();
            assert_eq!(state(&f, &tag).await, left);
        }
    }

    /// The hold on a run's turn ends, in its three rules. It begins only
    /// when everything before was told. Its first deadline stands: a turn
    /// end that comes later, or just as it runs out, neither pushes it out
    /// nor begins a new one while earlier ones are untold, so what was held
    /// stays to be told. Its running out is given once, and a release ends
    /// it at once.
    #[tokio::test]
    async fn a_hold_begins_when_all_before_was_told_and_its_first_deadline_stands() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        let f = f.holding_for(Duration::from_millis(120));
        let told = |count: i64| {
            let db = db.clone();
            async move {
                sqlx::query("UPDATE runs SET told_turn_ends = ?").bind(count).execute(db.pool()).await.unwrap();
            }
        };
        assert!(f.held_runs().is_empty() && f.holds_run_out().is_empty());
        // Turn end 1, with nothing before it: held.
        f.hold_turn_end(run, 1).await.unwrap();
        assert_eq!((f.held_runs(), f.holds_run_out()), (vec![run], vec![]));
        // Turn ends 2 and 3 while 1 is untold: the first deadline stands.
        tokio::time::sleep(Duration::from_millis(70)).await;
        f.hold_turn_end(run, 2).await.unwrap();
        f.hold_turn_end(run, 3).await.unwrap();
        tokio::time::sleep(Duration::from_millis(70)).await;
        assert_eq!(f.held_runs(), [] as [i64; 0], "a later turn end pushed the hold out");
        assert_eq!(f.holds_run_out(), [run]);
        assert_eq!(f.holds_run_out(), [] as [i64; 0], "its running out was given twice");
        // Just as it has run out, turn end 4: the earlier ones are still untold, so nothing is held anew.
        f.hold_turn_end(run, 4).await.unwrap();
        assert_eq!((f.held_runs(), f.holds_run_out()), (vec![], vec![]));
        // The Driver was told of all four. Turn end 5 begins a hold of its own; told only through
        // a message whose outcome is not known counts as told for this.
        told(4).await;
        f.hold_turn_end(run, 5).await.unwrap();
        assert_eq!(f.held_runs(), [run]);
        f.release_hold(run);
        assert_eq!((f.held_runs(), f.holds_run_out()), (vec![], vec![]));
        sqlx::query("UPDATE runs SET told_unsure = 6").execute(db.pool()).await.unwrap();
        f.hold_turn_end(run, 7).await.unwrap();
        assert_eq!(f.held_runs(), [run]);
        // A run that is not there holds nothing.
        f.hold_turn_end(run + 50, 1).await.unwrap();
        assert_eq!(f.held_runs(), [run]);
    }

    /// What the judging tests read: rows as Claude Code writes them.
    mod record {
        use crate::native::transcript::recorded::{feedback_row, prompt_row, turn_end_row};
        use crate::native::transcript::Facts;

        pub const P1: &str = "f424e5bf-0000-4000-8000-000000000001";
        pub const P2: &str = "fe5787e4-0000-4000-8000-000000000002";
        pub const P3: &str = "5b9a9b1e-0000-4000-8000-000000000003";

        fn under(row: String, prompt: Option<&str>) -> String {
            let mut row: serde_json::Value = serde_json::from_str(&row).unwrap();
            match prompt {
                Some(prompt) => row["promptId"] = serde_json::json!(prompt),
                None => {
                    row.as_object_mut().unwrap().remove("promptId");
                }
            }
            row.to_string()
        }

        /// A prompt at `at` under `prompt` (none: a row that names no prompt).
        pub fn prompt(at: &str, prompt: Option<&str>) -> String {
            under(prompt_row(super::SESSION, at, "Go on."), prompt)
        }

        /// A turn's own row at `at`.
        pub fn end(at: &str) -> String {
            turn_end_row(super::SESSION, at)
        }

        /// The row of a hook's reason at `at`: the turn went on.
        pub fn went_on(at: &str, prompt: Option<&str>) -> String {
            under(feedback_row(super::SESSION, at, "Run the linter before you stop."), prompt)
        }

        pub fn read(lines: &[String]) -> Facts {
            let mut facts = Facts::default();
            for line in lines {
                facts.take_line(line, super::SESSION);
            }
            facts
        }
    }

    /// What a run has of turn ends: how many, when the last, the cursor, and the receipts left.
    /// The cursor is told to the millisecond where it has nothing finer, and whole otherwise.
    async fn turn_ends_of(db: &NativeDb, run: i64) -> (i64, Option<String>, Option<String>, i64) {
        use chrono::Timelike;
        let (count, at, cursor): (i64, Option<String>, Option<String>) = sqlx::query_as("SELECT turn_ends, turn_end_at, recovered_to FROM runs WHERE id = ?").bind(run).fetch_one(db.pool()).await.unwrap();
        let cursor = cursor.map(|text| match DateTime::parse_from_rfc3339(&text) {
            Ok(at) if at.nanosecond() % 1_000_000 == 0 => at.with_timezone(&Utc).to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            _ => text,
        });
        let receipts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM turn_end_receipts WHERE run_id = ?").bind(run).fetch_one(db.pool()).await.unwrap();
        (count, at, cursor, receipts)
    }

    /// A hook's turn end as it was counted at `at`: the count and its receipt.
    async fn counted_at(db: &NativeDb, run: i64, prompt: Option<&str>, at: &str) {
        sqlx::query("UPDATE runs SET turn_ends = turn_ends + 1, turn_end_at = ? WHERE id = ?").bind(at).bind(run).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO turn_end_receipts (run_id, prompt_id, heard_at) VALUES (?, ?, ?)").bind(run).bind(prompt).bind(at).execute(db.pool()).await.unwrap();
    }

    async fn cursor_at(db: &NativeDb, run: i64, at: &str) {
        sqlx::query("UPDATE runs SET recovered_to = ? WHERE id = ?").bind(at).bind(run).execute(db.pool()).await.unwrap();
    }

    /// A message claimed at a turn's end of `run` at `at`.
    async fn claimed_at_a_turn_end(db: &NativeDb, run: i64, tag: &str, at: &str, state: &str) {
        sqlx::query("INSERT INTO follow_ups (run_id, tag, text, from_actor, state, claim_route, claimed_at, offers, created_at) VALUES (?, ?, 'Go on.', 'driver', ?, 'turn_end', ?, 1, 'then')")
            .bind(run)
            .bind(tag)
            .bind(state)
            .bind(at)
            .execute(db.pool())
            .await
            .unwrap();
    }

    /// The shape that was lost on 2026-11-24: a turn's end the hook reported
    /// and that was counted, its own row six seconds later, and then a turn
    /// that ended while the app was not running. The first is known to have
    /// been heard; the second is counted, once, however often the record is
    /// read after that, by the same reading or by one begun anew (a restart).
    #[tokio::test]
    async fn a_turn_end_no_hook_reported_is_counted_once_from_the_sessions_record() {
        use record::*;
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        cursor_at(&db, run, "2026-11-24T13:30:00.000Z").await;
        // Two ends under one prompt at the hook (a message was handed over at the first, which is
        // not counted), one row for the turn.
        counted_at(&db, run, Some(P2), "2026-11-24T14:35:11.548Z").await;
        let mut lines = vec![
            prompt("2026-11-24T14:30:00.000Z", Some(P2)),
            went_on("2026-11-24T14:34:42.000Z", Some(P2)),
            end("2026-11-24T14:35:17.412Z"),
        ];
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged { heard: 1, counted: 0 });
        assert_eq!(turn_ends_of(&db, run).await, (1, Some("2026-11-24T14:35:11.548Z".into()), Some("2026-11-24T14:35:17.412Z".into()), 0));

        // The app is away; the session ends another turn.
        lines.extend([prompt("2026-11-24T14:50:00.000Z", Some(P3)), end("2026-11-24T15:02:47.103Z")]);
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged { heard: 0, counted: 1 });
        let counted = (2, Some("2026-11-24T15:02:47.103Z".into()), Some("2026-11-24T15:02:47.103Z".into()), 0);
        assert_eq!(turn_ends_of(&db, run).await, counted);
        // Read again, as often as it may be: nothing more.
        for _ in 0..3 {
            assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged::default());
            assert_eq!(FollowUps::new(db.clone()).judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged::default());
        }
        assert_eq!(turn_ends_of(&db, run).await, counted);
        // A run that has ended is judged no more.
        lines.extend([prompt("2026-11-24T15:10:00.000Z", Some(P1)), end("2026-11-24T15:11:00.000Z")]);
        sqlx::query("UPDATE runs SET ended_at = 'then' WHERE id = ?").bind(run).execute(db.pool()).await.unwrap();
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged::default());
        assert_eq!(turn_ends_of(&db, run).await, counted);
        assert_eq!(f.judge_turn_ends(run + 50, &read(&lines)).await.unwrap(), Judged::default());
    }

    /// Several ends that no hook reported, between two that one did: each is
    /// counted, in one change, and the hooks' own are not counted again.
    /// Seventeen in a row are seventeen (no list of what was seen is kept
    /// that could be outrun). The time of the last turn end is the latest
    /// there is, whichever way it came.
    #[tokio::test]
    async fn every_missed_turn_end_is_counted_and_the_hooks_own_are_not_counted_again() {
        use record::*;
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        cursor_at(&db, run, "2026-11-24T09:00:00.000Z").await;
        counted_at(&db, run, Some(P1), "2026-11-24T10:00:00.000Z").await;
        let mut lines = vec![prompt("2026-11-24T09:59:00.000Z", Some(P1)), end("2026-11-24T10:00:00.300Z")];
        // B and C: nobody heard.
        lines.extend([prompt("2026-11-24T10:01:00.000Z", Some(P2)), end("2026-11-24T10:01:30.000Z")]);
        lines.extend([prompt("2026-11-24T10:02:00.000Z", Some(P3)), end("2026-11-24T10:02:30.000Z")]);
        // D: reported, and counted, before any of this was read.
        const P4: &str = "0d0d0d0d-0000-4000-8000-000000000004";
        counted_at(&db, run, Some(P4), "2026-11-24T10:05:00.000Z").await;
        lines.extend([prompt("2026-11-24T10:04:00.000Z", Some(P4)), end("2026-11-24T10:05:03.000Z")]);
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged { heard: 2, counted: 2 });
        // Four in all; the last turn end is D's hook, which is later than C's row.
        assert_eq!(turn_ends_of(&db, run).await, (4, Some("2026-11-24T10:05:00.000Z".into()), Some("2026-11-24T10:05:03.000Z".into()), 0));
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged::default());

        // Seventeen more that nobody heard, read at once.
        for minute in 10..27 {
            lines.extend([prompt(&format!("2026-11-24T10:{minute}:00.000Z"), None), end(&format!("2026-11-24T10:{minute}:30.000Z"))]);
        }
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged { heard: 0, counted: 17 });
        assert_eq!(turn_ends_of(&db, run).await, (21, Some("2026-11-24T10:26:30.000Z".into()), Some("2026-11-24T10:26:30.000Z".into()), 0));
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged::default());
    }

    /// A receipt vouches for a row only while nothing shows that the turn
    /// went on after its hook, up to that row and no further: a message
    /// claimed at a turn's end while the question was open, or the row of a
    /// hook's reason in the record (ours, or one of the user's own hooks).
    /// What a LATER turn's hook claims takes nothing from an earlier turn's
    /// receipt (EYES-2, 2026-11-24).
    #[tokio::test]
    async fn a_receipt_does_not_vouch_for_the_end_of_a_turn_that_went_on_after_its_hook() {
        use record::*;
        // Counted at 10:00:00; a message is claimed at that turn's end at 10:00:10 (the question
        // was open); the turn goes on and really ends at 10:00:40, with no hook.
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        cursor_at(&db, run, "2026-11-24T09:00:00.000Z").await;
        counted_at(&db, run, Some(P1), "2026-11-24T10:00:00.000Z").await;
        claimed_at_a_turn_end(&db, run, "fu-aaaaaaaaaaaa", "2026-11-24T10:00:10.000Z", "accepted").await;
        let lines = [prompt("2026-11-24T09:59:00.000Z", Some(P1)), end("2026-11-24T10:00:40.000Z")];
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged { heard: 0, counted: 1 });
        assert_eq!(turn_ends_of(&db, run).await, (2, Some("2026-11-24T10:00:40.000Z".into()), Some("2026-11-24T10:00:40.000Z".into()), 0));

        // The same told by the record alone: a hook of the user's own gave a reason at 10:00:10.
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        cursor_at(&db, run, "2026-11-24T09:00:00.000Z").await;
        counted_at(&db, run, Some(P1), "2026-11-24T10:00:00.000Z").await;
        let lines = [prompt("2026-11-24T09:59:00.000Z", Some(P1)), went_on("2026-11-24T10:00:10.000Z", Some(P1)), end("2026-11-24T10:00:40.000Z")];
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged { heard: 0, counted: 1 });
        assert_eq!(turn_ends_of(&db, run).await.0, 2);

        // Hook A counted at 10:00:00, A's row at 10:00:05; then the next turn's hook B claims a
        // message at 10:00:10 and that turn goes on. Read at 10:00:20: A's row was heard.
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        cursor_at(&db, run, "2026-11-24T09:00:00.000Z").await;
        counted_at(&db, run, Some(P1), "2026-11-24T10:00:00.000Z").await;
        claimed_at_a_turn_end(&db, run, "fu-bbbbbbbbbbbb", "2026-11-24T10:00:10.000Z", "claimed").await;
        let lines = [
            prompt("2026-11-24T09:59:00.000Z", Some(P1)),
            end("2026-11-24T10:00:05.000Z"),
            prompt("2026-11-24T10:00:06.000Z", Some(P2)),
            went_on("2026-11-24T10:00:10.100Z", Some(P2)),
        ];
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged { heard: 1, counted: 0 });
        assert_eq!(turn_ends_of(&db, run).await, (1, Some("2026-11-24T10:00:00.000Z".into()), Some("2026-11-24T10:00:05.000Z".into()), 0));
    }

    /// One receipt per counted hook, each good for one row: two hooks that
    /// named no prompt and one end nobody reported, all between two readings
    /// of the record, are two heard and one counted, wherever the unheard
    /// one lies. And a receipt stands for a limited time, for a row of its
    /// own prompt where both name one.
    #[tokio::test]
    async fn each_receipt_vouches_for_one_row_of_its_own_time_and_prompt() {
        use record::*;
        for missed in 0..3 {
            let db = NativeDb::memory().await.unwrap();
            let (f, run) = world(&db).await;
            cursor_at(&db, run, "2026-11-24T09:00:00.000Z").await;
            let mut lines = Vec::new();
            for (nth, second) in ["00", "10", "20"].into_iter().enumerate() {
                if nth != missed {
                    counted_at(&db, run, None, &format!("2026-11-24T10:00:{second}.000Z")).await;
                }
                lines.extend([prompt(&format!("2026-11-24T10:00:{second}.000Z"), None), end(&format!("2026-11-24T10:00:{second}.500Z"))]);
            }
            assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged { heard: 2, counted: 1 }, "the unheard one was number {missed}");
            assert_eq!(turn_ends_of(&db, run).await.0, 3);
            assert_eq!(turn_ends_of(&db, run).await.3, 0);
        }

        // To the millisecond: a row at the end of the time is the hook's, one past it is not.
        for (row, judged) in [("2026-11-24T10:02:00.000Z", Judged { heard: 1, counted: 0 }), ("2026-11-24T10:02:00.001Z", Judged { heard: 0, counted: 1 })] {
            let db = NativeDb::memory().await.unwrap();
            let (f, run) = world(&db).await;
            cursor_at(&db, run, "2026-11-24T09:00:00.000Z").await;
            counted_at(&db, run, Some(P1), "2026-11-24T10:00:00.000Z").await;
            assert_eq!(f.judge_turn_ends(run, &read(&[prompt("2026-11-24T09:59:00.000Z", Some(P1)), end(row)])).await.unwrap(), judged, "{row}");
            // The receipt is gone either way: it has had its turn.
            assert_eq!(turn_ends_of(&db, run).await.3, 0);
        }
        // A receipt written after the row is not that row's (it stays, for its own).
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        cursor_at(&db, run, "2026-11-24T09:00:00.000Z").await;
        counted_at(&db, run, Some(P1), "2026-11-24T10:00:01.000Z").await;
        assert_eq!(f.judge_turn_ends(run, &read(&[prompt("2026-11-24T09:59:00.000Z", Some(P1)), end("2026-11-24T10:00:00.000Z")])).await.unwrap(), Judged { heard: 0, counted: 1 });
        assert_eq!(turn_ends_of(&db, run).await.3, 1);

        // Another prompt's receipt is not this row's; where the row names none, the time decides.
        for (named, judged) in [(Some(P2), Judged { heard: 0, counted: 1 }), (Some(P1), Judged { heard: 1, counted: 0 }), (None, Judged { heard: 1, counted: 0 })] {
            let db = NativeDb::memory().await.unwrap();
            let (f, run) = world(&db).await;
            cursor_at(&db, run, "2026-11-24T09:00:00.000Z").await;
            counted_at(&db, run, Some(P1), "2026-11-24T10:00:00.000Z").await;
            assert_eq!(f.judge_turn_ends(run, &read(&[prompt("2026-11-24T09:59:00.000Z", named), end("2026-11-24T10:00:05.000Z")])).await.unwrap(), judged, "{named:?}");
        }
    }

    /// A row of the record may be written finer than to the millisecond.
    /// The cursor is that row's own time, exactly: such a row is counted
    /// once, however often it is read after that and by whichever reading (a
    /// restart), and a row in the same millisecond after it is still judged
    /// (EYES-2 56ff3a75: cut to the millisecond, the row stayed later than
    /// its own cursor and was counted at every look). What the database
    /// shows as the time of the last turn end stays to the millisecond.
    #[tokio::test]
    async fn a_row_written_finer_than_to_the_millisecond_is_counted_once() {
        use record::*;
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        cursor_at(&db, run, "2026-11-24T09:00:00.000Z").await;
        let mut lines = vec![prompt("2026-11-24T09:59:00.000Z", Some(P1)), end("2026-11-24T10:00:00.123456Z")];
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged { heard: 0, counted: 1 });
        let counted = (1, Some("2026-11-24T10:00:00.123Z".into()), Some("2026-11-24T10:00:00.123456000Z".into()), 0);
        assert_eq!(turn_ends_of(&db, run).await, counted);
        for _ in 0..3 {
            assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged::default());
            assert_eq!(FollowUps::new(db.clone()).judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged::default());
        }
        assert_eq!(turn_ends_of(&db, run).await, counted);

        // A hook's turn end counted in that same millisecond, after the row, and its own row
        // later in it: heard by its receipt, which is not gone with the row before it.
        counted_at(&db, run, Some(P2), "2026-11-24T10:00:00.123Z").await;
        sqlx::query("UPDATE turn_end_receipts SET heard_at = '2026-11-24T10:00:00.123500Z' WHERE run_id = ?").bind(run).execute(db.pool()).await.unwrap();
        lines.extend([prompt("2026-11-24T10:00:00.123470Z", Some(P2)), end("2026-11-24T10:00:00.123999Z")]);
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged { heard: 1, counted: 0 });
        assert_eq!(turn_ends_of(&db, run).await, (2, Some("2026-11-24T10:00:00.123Z".into()), Some("2026-11-24T10:00:00.123999000Z".into()), 0));
        // And a row with no hook later in that millisecond still: counted, once; the time of the
        // last turn end does not go back to a hook's of the same millisecond.
        lines.extend([prompt("2026-11-24T10:00:00.123999100Z", Some(P3)), end("2026-11-24T10:00:00.123999900Z")]);
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged { heard: 0, counted: 1 });
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged::default());
        assert_eq!(turn_ends_of(&db, run).await, (3, Some("2026-11-24T10:00:00.123Z".into()), Some("2026-11-24T10:00:00.123999900Z".into()), 0));

        // A receipt whose time cannot be read vouches for nothing, and goes with the row judged.
        sqlx::query("INSERT INTO turn_end_receipts (run_id, prompt_id, heard_at) VALUES (?, NULL, 'then')").bind(run).execute(db.pool()).await.unwrap();
        lines.extend([prompt("2026-11-24T10:01:00.000Z", None), end("2026-11-24T10:01:30.000Z")]);
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged { heard: 0, counted: 1 });
        assert_eq!(turn_ends_of(&db, run).await, (4, Some("2026-11-24T10:01:30.000Z".into()), Some("2026-11-24T10:01:30.000Z".into()), 0));
    }

    /// A run begun by this build has its cursor from its first moment, so
    /// its first turn end is judged like every other: counted once when no
    /// hook reported it. A run of an earlier build has none: its cursor is
    /// set at its first judging, nothing before that is counted (what its
    /// hooks reported left no receipts), and what comes after is judged.
    #[tokio::test]
    async fn a_new_runs_first_missed_end_is_counted_and_an_earlier_builds_run_is_judged_from_now_on() {
        use record::*;
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        cursor_at(&db, run, "2026-11-24T10:00:00.000Z").await;
        let lines = [prompt("2026-11-24T10:00:01.000Z", Some(P1)), end("2026-11-24T10:03:00.000Z")];
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged { heard: 0, counted: 1 });
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged::default());
        assert_eq!(turn_ends_of(&db, run).await.0, 1);

        // An earlier build's run: four turn ends in its record, three of them counted then.
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        sqlx::query("UPDATE runs SET turn_ends = 3, turn_end_at = '2026-11-24T14:35:11.548Z' WHERE id = ?").bind(run).execute(db.pool()).await.unwrap();
        let mut lines: Vec<String> = ["13:46:31", "14:12:00", "14:35:17", "15:02:47"].into_iter().flat_map(|at| [prompt(&format!("2026-11-24T{at}.000Z"), None), end(&format!("2026-11-24T{at}.500Z"))]).collect();
        let before = now();
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged::default());
        let (count, _, cursor, _) = turn_ends_of(&db, run).await;
        assert_eq!(count, 3);
        let cursor = cursor.expect("a cursor");
        assert!(cursor >= before && cursor <= now(), "{cursor}");
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged::default());
        assert_eq!(turn_ends_of(&db, run).await, (3, Some("2026-11-24T14:35:11.548Z".into()), Some(cursor.clone()), 0));
        // What ends after that is judged: here, with no hook.
        let later = (chrono::Utc::now() + chrono::Duration::seconds(5)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        lines.extend([prompt(&later, None), end(&later)]);
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged { heard: 0, counted: 1 });
        assert_eq!(turn_ends_of(&db, run).await, (4, Some(later.clone()), Some(later), 0));

        // An earlier build's run as the step to this schema leaves it when it had a turn end
        // counted: its cursor at that turn end, and one receipt for it with no prompt. The row
        // of that turn end is heard; the one that ended while the app was stopped is counted.
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        sqlx::query("UPDATE runs SET turn_ends = 3, turn_end_at = '2026-11-24T14:35:11.548Z', recovered_to = '2026-11-24T14:35:11.548Z' WHERE id = ?").bind(run).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO turn_end_receipts (run_id, prompt_id, heard_at) VALUES (?, NULL, '2026-11-24T14:35:11.548Z')").bind(run).execute(db.pool()).await.unwrap();
        let lines: Vec<String> =
            [("13:46:25", "13:46:31"), ("14:11:00", "14:12:00"), ("14:30:00", "14:35:17"), ("14:50:00", "15:02:47")].into_iter().flat_map(|(asked, ended)| [prompt(&format!("2026-11-24T{asked}.000Z"), Some(P1)), end(&format!("2026-11-24T{ended}.000Z"))]).collect();
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged { heard: 1, counted: 1 });
        assert_eq!(turn_ends_of(&db, run).await, (4, Some("2026-11-24T15:02:47.000Z".into()), Some("2026-11-24T15:02:47.000Z".into()), 0));
        assert_eq!(f.judge_turn_ends(run, &read(&lines)).await.unwrap(), Judged::default());

        // A hook of this build that was counted before an earlier build's run got its cursor
        // still vouches for its own row, which comes after.
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        let heard = now();
        counted_at(&db, run, Some(P1), &heard).await;
        assert_eq!(f.judge_turn_ends(run, &read(&[])).await.unwrap(), Judged::default());
        let row = (chrono::Utc::now() + chrono::Duration::seconds(6)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        assert_eq!(f.judge_turn_ends(run, &read(&[prompt(&heard, Some(P1)), end(&row)])).await.unwrap(), Judged { heard: 1, counted: 0 });
        assert_eq!(turn_ends_of(&db, run).await, (1, Some(heard), Some(row), 0));
    }

    /// What a turn's end is given, and what an acceptance settles, also turn
    /// on the runner's record of what it has begun for the session (`ops`).
    #[tokio::test]
    async fn a_turn_end_is_given_nothing_while_something_begun_for_the_session_is_not_settled() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        // A second task and its run.
        sqlx::query("INSERT INTO tasks (project, number, file_path, title, status, created_at, updated_at) VALUES ('pilot', 2, 'tasks/002.md', 't', 'running', 'now', 'now')")
            .execute(db.pool())
            .await
            .unwrap();
        let other_run = sqlx::query("INSERT INTO runs (task_id, name_tag, claude_session_id) VALUES (2, 'bhq-pilot-t2-r1-c3d4', '56898fcb-79be-4d7b-a1b3-0aa0273a2fab')").execute(db.pool()).await.unwrap().last_insert_rowid();
        let begun = |task: i64, run: i64, kind: &'static str, state: &'static str, tag: Option<String>| {
            let db = db.clone();
            async move {
                let payload = tag.map(|tag| serde_json::json!({"tag": tag, "offer": 1}).to_string());
                sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (?, ?, ?, 'user', ?, ?, 'then')")
                    .bind(task)
                    .bind(run)
                    .bind(kind)
                    .bind(payload)
                    .bind(state)
                    .execute(db.pool())
                    .await
                    .unwrap()
                    .last_insert_rowid()
            }
        };
        let state_of = |op: i64| {
            let db = db.clone();
            async move { sqlx::query_scalar::<_, String>("SELECT state FROM ops WHERE id = ?").bind(op).fetch_one(db.pool()).await.unwrap() }
        };

        // Each run's first message went out with a wake that is not settled.
        let (first, other) = (f.enqueue(run, "first", Sender::User).await.unwrap(), f.enqueue(other_run, "other", Sender::User).await.unwrap());
        assert!(f.claim(run, Route::Resume).await.unwrap().is_some() && f.claim(other_run, Route::Resume).await.unwrap().is_some());
        let wake = begun(1, run, "resume", "unknown", Some(first.clone())).await;
        let other_wake = begun(2, other_run, "resume", "running", Some(other.clone())).await;
        // A later message is not given at a turn's end: it would arrive before the first.
        f.enqueue(run, "later", Sender::User).await.unwrap();
        assert!(f.claim(run, Route::TurnEnd).await.unwrap().is_none());
        // Accepting a message settles the wake that carried it, and no other.
        assert!(f.accept(&other).await.unwrap());
        assert_eq!((state_of(other_wake).await, state_of(wake).await), ("succeeded".to_string(), "unknown".to_string()), "an acceptance settled a wake that did not carry its message");
        assert!(f.claim(run, Route::TurnEnd).await.unwrap().is_none());
        assert!(f.accept(&first).await.unwrap());
        assert_eq!(state_of(wake).await, "succeeded");
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap().map(|claimed| claimed.follow_up.text), Some("later".to_string()));

        // A stop, a removal or a "deliver now", under way or not known: the same. One that is settled
        // keeps nothing back, and neither does one of another run.
        for kind in ["stop", "remove", "deliver_now"] {
            for state in ["running", "unknown"] {
                f.enqueue(run, kind, Sender::User).await.unwrap();
                let op = begun(1, run, kind, state, None).await;
                assert!(f.claim(run, Route::TurnEnd).await.unwrap().is_none(), "{kind} {state}: a turn's end was given a message");
                // The wake that is part of that very operation is not kept back here: whoever wakes has asked.
                assert!(f.claim(run, Route::Resume).await.unwrap().is_some(), "{kind} {state}: a wake's own claim was kept back");
                sqlx::query("DELETE FROM ops WHERE id = ?").bind(op).execute(db.pool()).await.unwrap();
            }
            for settled in ["succeeded", "failed"] {
                f.enqueue(run, kind, Sender::User).await.unwrap();
                begun(1, run, kind, settled, None).await;
                begun(2, other_run, kind, "unknown", None).await;
                assert!(f.claim(run, Route::TurnEnd).await.unwrap().is_some(), "{kind} {settled}: a settled operation, or another run's, kept a message back");
            }
        }
    }

    #[tokio::test]
    async fn messages_go_out_in_order_one_per_turn_end_each_once() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        let a = f.enqueue(run, "first", Sender::User).await.unwrap();
        let b = f.enqueue(run, "second", Sender::Driver).await.unwrap();
        assert!(a.starts_with("fu-") && a.len() == 15 && a != b);
        assert!(is_tag(&a) && is_tag(&b));
        for not_a_tag in ["", "fu-", "fu-0a1b2c3d4e5", "fu-0a1b2c3d4e5f0", "fu-0A1B2C3D4E5F", "fu-0a1b2c3d4e5g", "xx-0a1b2c3d4e5f"] {
            assert!(!is_tag(not_a_tag), "{not_a_tag:?}");
        }

        let one = f.turn_end(&question(run, SESSION)).await.unwrap().unwrap();
        assert_eq!((one.follow_up.text.as_str(), one.follow_up.from, one.offer), ("first", Sender::User, 1));
        // The turn that carries the first one out ends: the second goes then.
        let mut again = question(run, SESSION);
        again.stop_hook_active = true;
        let two = f.turn_end(&again).await.unwrap().unwrap();
        assert_eq!((two.follow_up.tag.as_str(), two.follow_up.from), (b.as_str(), Sender::Driver));
        assert_eq!(f.turn_end(&question(run, SESSION)).await.unwrap(), None);

        let all = f.for_run(run).await.unwrap();
        assert_eq!(all.iter().map(|m| (m.state.as_str(), m.route.as_deref(), m.offers)).collect::<Vec<_>>(), [("claimed", Some("turn_end"), 1); 2]);
        let path: Option<String> = sqlx::query_scalar("SELECT transcript_path FROM runs WHERE id = ?").bind(run).fetch_one(db.pool()).await.unwrap();
        assert_eq!(path.as_deref(), Some("/x/t.jsonl"), "the hook's transcript path is kept on the run");
    }

    #[tokio::test]
    async fn only_the_runs_own_session_is_handed_anything() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        let tag = f.enqueue(run, "for the task", Sender::User).await.unwrap();
        let mut heard = f.turn_ends();
        let mut old_words = question(run, SESSION);
        old_words.v = PROTOCOL + 1;
        for asked in [question(run, "c93875f1-e91b-4476-a419-b57c595bd69a"), question(run, ""), question(run + 99, SESSION), old_words] {
            assert_eq!(f.turn_end(&asked).await.unwrap(), None, "{asked:?}");
        }
        assert_eq!(state(&f, &tag).await, "queued");
        assert!(heard.try_recv().is_err(), "a stranger's question was announced as the run's turn end");
        assert!(f.turn_end(&question(run, SESSION)).await.unwrap().is_some());
        assert_eq!(heard.try_recv().unwrap(), TurnEnded { run_id: run });
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn of_two_routes_asking_at_once_one_gets_the_message() {
        let dir = tempfile::tempdir().unwrap();
        let db = NativeDb::open(&NativeDb::file_under(dir.path())).await.unwrap();
        let (f, run) = world(&db).await;
        for round in 0..20 {
            let tag = f.enqueue(run, &format!("message {round}"), Sender::Driver).await.unwrap();
            let (hook, wake) = tokio::join!(f.claim(run, Route::TurnEnd), f.claim(run, Route::Resume));
            let (hook, wake) = (hook.unwrap(), wake.unwrap());
            assert!(hook.is_some() != wake.is_some(), "round {round}: {hook:?} / {wake:?}");
            assert_eq!(hook.or(wake).unwrap().follow_up.tag, tag);
        }
        db.close().await;
    }

    /// Finding c9e8cb89. A run that is over is given nothing. A message that
    /// still waits for it is taken neither by a turn's end that comes late
    /// nor by a wake: it would leave for a session that is gone, and count
    /// as on its way for good. The claim's own statement asks it, so a run
    /// that ends a moment earlier or later is either before the claim or
    /// after it, never in between.
    #[tokio::test]
    async fn nothing_is_taken_for_a_run_that_is_over() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        // The claim comes first, then the end: that message has left, and is uncertain from the end on.
        let left = f.enqueue(run, "first", Sender::User).await.unwrap();
        let waits = f.enqueue(run, "second", Sender::User).await.unwrap();
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap().unwrap().follow_up.tag, left);
        let mut ending = db.pool().begin().await.unwrap();
        sqlx::query("UPDATE runs SET ended_at = 'now' WHERE id = ?").bind(run).execute(&mut *ending).await.unwrap();
        assert_eq!(FollowUps::run_ended_within(&mut ending, run).await.unwrap(), 1);
        ending.commit().await.unwrap();
        assert_eq!((state(&f, &left).await.as_str(), state(&f, &waits).await.as_str()), ("uncertain", "queued"));
        // The end comes first: nothing is taken, by either route, nor by the hook's own question.
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap(), None, "a message was given to a turn's end of a run that is over");
        assert_eq!(f.claim(run, Route::Resume).await.unwrap(), None, "a message was taken for a wake of a run that is over");
        assert_eq!(f.turn_end(&question(run, SESSION)).await.unwrap(), None);
        assert_eq!(state(&f, &waits).await, "queued");
        // What the session's own record shows of the first one still settles it: evidence is not thrown away with the run.
        assert!(f.accept(&left).await.unwrap());
        assert_eq!(state(&f, &left).await, "accepted");
        db.close().await;
    }

    #[tokio::test]
    async fn nothing_is_taken_while_the_task_is_held_or_open_in_a_view() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        let first = f.enqueue(run, "first", Sender::User).await.unwrap();
        f.enqueue(run, "second", Sender::User).await.unwrap();

        sqlx::query("UPDATE tasks SET hold = 1").execute(db.pool()).await.unwrap();
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap(), None);
        assert_eq!(f.claim(run, Route::Resume).await.unwrap(), None);
        sqlx::query("UPDATE tasks SET hold = 0").execute(db.pool()).await.unwrap();

        // Open in a task view: nothing is taken.
        f.set_attached(run, true).await.unwrap();
        assert_eq!(f.turn_end(&question(run, SESSION)).await.unwrap(), None);
        assert_eq!(f.claim(run, Route::Resume).await.unwrap(), None);
        assert_eq!(state(&f, &first).await, "queued");

        // A message claimed before the view was opened has left: it still
        // completes. The next one waits while the view is open.
        f.set_attached(run, false).await.unwrap();
        let out = f.claim(run, Route::TurnEnd).await.unwrap().unwrap();
        f.set_attached(run, true).await.unwrap();
        assert!(f.accept(&out.follow_up.tag).await.unwrap());
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap(), None);
        // The app starts again: no view is open any more.
        f.clear_attached().await.unwrap();
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap().unwrap().follow_up.text, "second");
        // A view of a run that does not exist is not recorded as open.
        assert!(f.set_attached(run + 99, true).await.is_err());
        // The same as one part of a larger change: nothing is taken once that change is committed,
        // and nothing was changed by one that is not.
        let mut change = db.pool().begin().await.unwrap();
        FollowUps::set_attached_within(&mut change, run, true).await.unwrap();
        assert!(FollowUps::set_attached_within(&mut change, run + 99, true).await.is_err());
        drop(change);
        f.enqueue(run, "third", Sender::User).await.unwrap();
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap().unwrap().follow_up.text, "third");
        f.enqueue(run, "fourth", Sender::User).await.unwrap();
        let mut change = db.pool().begin().await.unwrap();
        FollowUps::set_attached_within(&mut change, run, true).await.unwrap();
        change.commit().await.unwrap();
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap(), None);
    }

    /// EYES-2 `189a3b47`. A dropped task is to do nothing more, and dropping
    /// it puts no hold on. Its session may end a turn while it is being told
    /// to stop for the drop, or after a stop that could not be made: that
    /// turn end is handed nothing, by the statement that takes the message
    /// itself, and no wake's claim takes it either. The message is kept, and
    /// goes if the task is agreed again; the turn end is counted as any is.
    #[tokio::test]
    async fn nothing_is_taken_for_a_task_that_was_dropped() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        let kept = f.enqueue(run, "Continue where you stopped.", Sender::Driver).await.unwrap();
        sqlx::query("UPDATE tasks SET status = 'dropped'").execute(db.pool()).await.unwrap();
        // The hook's own question, as a turn that ends just then asks it.
        assert_eq!(f.at_turn_end(&question(run, SESSION)).await.unwrap(), AtTurnEnd::Nothing { open: false, count: 1 });
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap(), None);
        assert_eq!(f.claim(run, Route::Resume).await.unwrap(), None);
        assert_eq!(state(&f, &kept).await, "queued");
        // Agreed again (or running, or done): it goes as any message does.
        for status in ["agreed", "running", "done"] {
            sqlx::query("UPDATE tasks SET status = 'dropped'").execute(db.pool()).await.unwrap();
            assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap(), None, "{status}");
            sqlx::query("UPDATE tasks SET status = ?").bind(status).execute(db.pool()).await.unwrap();
            let out = f.claim(run, Route::TurnEnd).await.unwrap().unwrap_or_else(|| panic!("{status}: nothing was taken"));
            assert!(f.accept(&out.follow_up.tag).await.unwrap());
            f.enqueue(run, "another", Sender::Driver).await.unwrap();
        }
    }

    /// A paused project's sessions are handed nothing: a turn that ends
    /// while the pause is stopping them (or in a session a stop did not
    /// reach) gets no message, by the statement that takes one, and no
    /// wake's claim takes one either. The message is kept, and goes once
    /// the project is resumed; the turn end is counted as any is. Another
    /// project's pause keeps nothing back.
    #[tokio::test]
    async fn nothing_is_taken_while_the_project_is_paused() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        for project in ["pilot", "other"] {
            sqlx::query("INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES (?1, '/u/' || ?1, '/n/' || ?1, 'git@example.invalid:x.git', 'then')").bind(project).execute(db.pool()).await.unwrap();
        }
        let kept = f.enqueue(run, "Continue where you stopped.", Sender::Driver).await.unwrap();
        sqlx::query("UPDATE projects_native SET paused_at = 'then', paused_by = 'user' WHERE project = 'pilot'").execute(db.pool()).await.unwrap();
        assert_eq!(f.at_turn_end(&question(run, SESSION)).await.unwrap(), AtTurnEnd::Nothing { open: false, count: 1 });
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap(), None);
        assert_eq!(f.claim(run, Route::Resume).await.unwrap(), None);
        assert_eq!(state(&f, &kept).await, "queued");
        // Another project's pause is not this one's.
        sqlx::query("UPDATE projects_native SET paused_at = NULL, paused_by = NULL WHERE project = 'pilot'").execute(db.pool()).await.unwrap();
        sqlx::query("UPDATE projects_native SET paused_at = 'then', paused_by = 'user' WHERE project = 'other'").execute(db.pool()).await.unwrap();
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap().map(|claimed| claimed.follow_up.tag), Some(kept));
    }

    /// Finding 6548e725, in the order that went wrong: the claim is already
    /// under way, waiting for the database, when the view opens.
    #[tokio::test]
    async fn a_view_opened_while_a_claim_waits_for_the_database_holds_the_message() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        let tag = f.enqueue(run, "for the task", Sender::User).await.unwrap();

        // The database's one connection is in use, so a claim that starts now waits for it.
        let mut in_use = db.pool().acquire().await.unwrap();
        let waiting = tokio::spawn({
            let f = f.clone();
            async move { f.claim(run, Route::TurnEnd).await }
        });
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        assert!(!waiting.is_finished(), "the claim did not wait for the database");

        // The view opens, by the statement `set_attached` runs, and only then is the database free.
        sqlx::query(SET_ATTACHED).bind(true).bind(run).execute(&mut *in_use).await.unwrap();
        drop(in_use);

        assert_eq!(waiting.await.unwrap().unwrap(), None, "a message left for a session that was open in a view");
        assert_eq!(state(&f, &tag).await, "queued");
    }

    /// The same on a database file, where a claim and an opening view are two
    /// connections asking for the one write lock. The database notes which
    /// change it made first, and the claim's answer has to agree with that.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_view_opened_during_a_claim_is_before_it_or_after_it() {
        let dir = tempfile::tempdir().unwrap();
        let db = NativeDb::open(&NativeDb::file_under(dir.path())).await.unwrap();
        let (f, run) = world(&db).await;
        // For this test only: the order of the two changes, as the database made them.
        for sql in [
            "CREATE TABLE made (id INTEGER PRIMARY KEY AUTOINCREMENT, what TEXT NOT NULL)",
            "CREATE TRIGGER view_opened AFTER UPDATE OF attached ON runs WHEN NEW.attached = 1 AND OLD.attached = 0
               BEGIN INSERT INTO made (what) VALUES ('view'); END",
            "CREATE TRIGGER message_left AFTER UPDATE OF state ON follow_ups WHEN NEW.state = 'claimed'
               BEGIN INSERT INTO made (what) VALUES ('claim'); END",
        ] {
            sqlx::query(sql).execute(db.pool()).await.unwrap();
        }

        let (mut left_first, mut view_first) = (0, 0);
        for round in 0..40 {
            f.set_attached(run, false).await.unwrap();
            sqlx::query("DELETE FROM made").execute(db.pool()).await.unwrap();
            let tag = f.enqueue(run, &format!("message {round}"), Sender::User).await.unwrap();

            // A third connection holds the write lock while both begin, then lets go.
            let mut holder = db.pool().acquire().await.unwrap();
            sqlx::query("BEGIN IMMEDIATE").execute(&mut *holder).await.unwrap();
            let claim = {
                let f = f.clone();
                async move { f.claim(run, Route::TurnEnd).await }
            };
            let view = {
                let f = f.clone();
                async move { f.set_attached(run, true).await }
            };
            let (claim, view) = if round % 2 == 0 {
                let claim = tokio::spawn(claim);
                (claim, tokio::spawn(view))
            } else {
                let view = tokio::spawn(view);
                (tokio::spawn(claim), view)
            };
            tokio::time::sleep(Duration::from_millis(20)).await;
            sqlx::query("ROLLBACK").execute(&mut *holder).await.unwrap();
            drop(holder);
            let claimed = claim.await.unwrap().unwrap();
            view.await.unwrap().unwrap();

            let made: Vec<String> = sqlx::query_scalar("SELECT what FROM made ORDER BY id").fetch_all(db.pool()).await.unwrap();
            match claimed {
                // It left: then it left BEFORE the view opened.
                Some(out) => {
                    assert_eq!(made, ["claim", "view"], "round {round}: a message left after the view had opened");
                    assert_eq!((out.follow_up.tag.as_str(), state(&f, &tag).await.as_str()), (tag.as_str(), "claimed"));
                    left_first += 1;
                }
                // It did not: the view was open first, and the message still waits.
                None => {
                    assert_eq!(made, ["view"], "round {round}");
                    assert_eq!(state(&f, &tag).await, "queued");
                    assert!(f.cancel(&tag).await.unwrap());
                    view_first += 1;
                }
            }
            // Whatever the order was, with the view open nothing more leaves.
            assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap(), None, "round {round}: a claim after the view opened");
        }
        // Both orders happened, or the rounds proved less than they say.
        assert!(left_first > 0 && view_first > 0, "the message left first in {left_first} rounds; the view opened first in {view_first}");
        eprintln!("the message left first in {left_first} rounds; the view opened first in {view_first}");
        db.close().await;
    }

    #[tokio::test]
    async fn not_printed_sends_a_message_back_once_and_a_late_word_changes_nothing() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        let tag = f.enqueue(run, "again?", Sender::Driver).await.unwrap();

        let first = f.claim(run, Route::TurnEnd).await.unwrap().unwrap();
        assert_eq!(f.not_delivered(&tag, first.offer).await.unwrap().as_deref(), Some("queued"));
        let second = f.claim(run, Route::TurnEnd).await.unwrap().unwrap();
        assert_eq!((second.follow_up.tag.as_str(), second.offer), (tag.as_str(), 2));

        // A late word about the first offer does not undo the second claim.
        assert_eq!(f.not_delivered(&tag, first.offer).await.unwrap(), None);
        assert!(!f.mark_uncertain(&tag, first.offer).await.unwrap());
        assert_eq!(state(&f, &tag).await, "claimed");

        // The second offer was not printed either: no third offer. The user decides.
        assert_eq!(f.not_delivered(&tag, second.offer).await.unwrap().as_deref(), Some("uncertain"));
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap(), None);
        assert_eq!(f.not_delivered(&tag, second.offer).await.unwrap(), None, "said twice");

        // Only "not printed" sends back.
        assert!(sends_back(Some(Outcome::NotPrinted)));
        for other in [Some(Outcome::Printed), Some(Outcome::Unknown), None] {
            assert!(!sends_back(other), "{other:?}");
        }
    }

    #[tokio::test]
    async fn the_transcript_accepts_the_user_cancels_and_sends_again() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        let waiting = f.enqueue(run, "waiting", Sender::User).await.unwrap();
        assert!(!f.accept(&waiting).await.unwrap(), "a message that never left was accepted");
        assert!(f.cancel(&waiting).await.unwrap());
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap(), None, "a cancelled message went out");
        assert!(!f.cancel(&waiting).await.unwrap() && !f.cancel("fu-nonesuch000").await.unwrap());

        let tag = f.enqueue(run, "the real one", Sender::Driver).await.unwrap();
        let out = f.claim(run, Route::Resume).await.unwrap().unwrap();
        assert!(!f.cancel(&tag).await.unwrap(), "a message that has left was called back");
        assert!(f.mark_uncertain(&tag, out.offer).await.unwrap());
        assert!(send_again(&f, &waiting).await.is_err(), "a cancelled message was sent again");

        // Sent again: the old one is closed, a new one with a new tag waits.
        let anew = send_again(&f, &tag).await.unwrap();
        assert_ne!(anew, tag);
        assert_eq!((state(&f, &tag).await.as_str(), state(&f, &anew).await.as_str()), ("cancelled", "queued"));
        let again = f.claim(run, Route::TurnEnd).await.unwrap().unwrap();
        assert_eq!((again.follow_up.text.as_str(), again.follow_up.from, again.offer), ("the real one", Sender::Driver, 1));

        // The transcript shows it, even after it was called uncertain.
        assert!(f.mark_uncertain(&anew, again.offer).await.unwrap());
        assert!(f.accept(&anew).await.unwrap());
        assert_eq!(state(&f, &anew).await, "accepted");
        assert!(!f.accept(&anew).await.unwrap());
        assert!(f.open_claims().await.unwrap().is_empty());
    }

    /// Finding 34688f4d: closing the old message and queueing the new one are
    /// one change.
    #[tokio::test]
    async fn a_message_that_cannot_be_queued_again_stays_uncertain() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        let taken = f.enqueue(run, "another message", Sender::User).await.unwrap();
        let tag = f.enqueue(run, "the uncertain one", Sender::Driver).await.unwrap();
        assert!(f.cancel(&taken).await.unwrap());
        let out = f.claim(run, Route::TurnEnd).await.unwrap().unwrap();
        assert!(f.mark_uncertain(&tag, out.offer).await.unwrap());

        // The new message's tag is already in use: it cannot be stored.
        assert!(send_again_as(&f, &tag, Some(&taken)).await.is_err());
        assert_eq!(state(&f, &tag).await, "uncertain", "the old message was closed although its replacement was not stored");
        // And it can still be sent again, or dropped: one message closed, one new one.
        let before = f.for_run(run).await.unwrap().len();
        let anew = send_again(&f, &tag).await.unwrap();
        assert_eq!((state(&f, &tag).await.as_str(), state(&f, &anew).await.as_str()), ("cancelled", "queued"));
        let all = f.for_run(run).await.unwrap();
        assert_eq!(all.len(), before + 1);
        assert_eq!(all.iter().filter(|m| m.state == "queued").count(), 1);
    }

    /// A message that is sent again waits in the place of the one it
    /// replaces, so that a later message does not go before it; and it keeps
    /// that place when it is sent again a second time. They are listed in
    /// that order too.
    #[tokio::test]
    async fn a_message_sent_again_keeps_its_place_in_line() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        let first = f.enqueue(run, "first", Sender::User).await.unwrap();
        f.enqueue(run, "second", Sender::Driver).await.unwrap();
        let out = f.claim(run, Route::Resume).await.unwrap().unwrap();
        assert!(f.mark_uncertain(&first, out.offer).await.unwrap());
        let again = send_again(&f, &first).await.unwrap();
        let out = f.claim(run, Route::Resume).await.unwrap().unwrap();
        assert_eq!((out.follow_up.tag.as_str(), out.follow_up.text.as_str(), out.offer), (again.as_str(), "first", 1), "a later message went before the one that was sent again");
        // Never seen to arrive either, and sent again once more.
        assert!(f.mark_uncertain(&again, out.offer).await.unwrap());
        let once_more = send_again(&f, &again).await.unwrap();
        let out = f.claim(run, Route::TurnEnd).await.unwrap().unwrap();
        assert_eq!((out.follow_up.tag.as_str(), out.follow_up.text.as_str()), (once_more.as_str(), "first"), "a later message went before one that was sent again twice");
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap().unwrap().follow_up.text, "second");
        // Each time under a tag of its own; and a tag that was closed vouches for nothing.
        assert!(first != again && again != once_more && first != once_more);
        assert!(!f.accept(&first).await.unwrap() && !f.accept(&again).await.unwrap(), "a closed message's tag was taken for the arrival of the one that replaced it");
        let listed: Vec<(String, String)> = f.for_run(run).await.unwrap().into_iter().map(|m| (m.text, m.state)).collect();
        let listed: Vec<(&str, &str)> = listed.iter().map(|(text, state)| (text.as_str(), state.as_str())).collect();
        assert_eq!(listed, [("first", "cancelled"), ("first", "cancelled"), ("first", "claimed"), ("second", "claimed")]);
    }

    /// Seeing a message arrive and sending it again cannot both happen:
    /// whichever comes first decides, and the other finds nothing to do.
    #[tokio::test]
    async fn a_message_is_seen_to_arrive_or_sent_again_never_both() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        // Seen to arrive first: there is nothing to send again.
        let seen = f.enqueue(run, "seen", Sender::User).await.unwrap();
        let out = f.claim(run, Route::TurnEnd).await.unwrap().unwrap();
        assert!(f.mark_uncertain(&seen, out.offer).await.unwrap());
        assert!(f.accept(&seen).await.unwrap());
        assert!(send_again(&f, &seen).await.is_err(), "a message that was seen to arrive was sent again");
        assert_eq!(f.for_run(run).await.unwrap().len(), 1);
        // Sent again first: the old tag is closed, and is not accepted after.
        let old = f.enqueue(run, "sent again", Sender::User).await.unwrap();
        let out = f.claim(run, Route::TurnEnd).await.unwrap().unwrap();
        assert!(f.mark_uncertain(&old, out.offer).await.unwrap());
        let new = send_again(&f, &old).await.unwrap();
        assert!(!f.accept(&old).await.unwrap(), "a message that was closed was accepted after all");
        assert_eq!((state(&f, &old).await.as_str(), state(&f, &new).await.as_str()), ("cancelled", "queued"));
    }

    /// Nothing is queued again for a run that is over: nobody would send it
    /// on. The message stays as it is, and its text is handed back.
    #[tokio::test]
    async fn a_message_of_a_run_that_is_over_is_not_queued_again() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        let tag = f.enqueue(run, "the uncertain one", Sender::Driver).await.unwrap();
        let out = f.claim(run, Route::Resume).await.unwrap().unwrap();
        assert!(f.mark_uncertain(&tag, out.offer).await.unwrap());
        sqlx::query("UPDATE runs SET ended_at = 'then' WHERE id = ?").bind(run).execute(db.pool()).await.unwrap();
        assert_eq!(send_again_as(&f, &tag, None).await.unwrap(), Again::RunOver { text: "the uncertain one".into() });
        let all: Vec<(String, String)> = f.for_run(run).await.unwrap().into_iter().map(|m| (m.tag, m.state)).collect();
        assert_eq!(all, [(tag, "uncertain".to_string())], "something was changed for a run that is over");
        assert!(send_again_as(&f, "fu-nonesuch000", None).await.is_err(), "a message nobody has was sent again");
    }

    /// The same finding, when whoever is sending it again goes away part way.
    ///
    /// On a database file, as in the app. (Not the one-connection memory
    /// database: letting go of a query while the pool is still testing its
    /// connection closes that connection, and with it a memory database.)
    #[tokio::test]
    async fn a_send_again_that_is_given_up_part_way_has_done_both_or_neither() {
        let dir = tempfile::tempdir().unwrap();
        let db = NativeDb::open(&NativeDb::file_under(dir.path())).await.unwrap();
        let (f, run) = world(&db).await;
        let (mut neither, mut both) = (0, 0);
        for steps in 0..30 {
            let tag = f.enqueue(run, "the uncertain one", Sender::Driver).await.unwrap();
            let out = f.claim(run, Route::Resume).await.unwrap().unwrap();
            assert!(f.mark_uncertain(&tag, out.offer).await.unwrap());
            let anew = format!("fu-given-up-{steps:02}");
            {
                // Run it for so many steps, then let go of it, finished or not.
                let mut sending = Box::pin(send_again_as(&f, &tag, Some(&anew)));
                for _ in 0..steps {
                    if futures::poll!(sending.as_mut()).is_ready() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
            }
            // What it left on its connection has been undone or finished once
            // every connection is back in the pool.
            let began = std::time::Instant::now();
            while db.pool().num_idle() < db.pool().size() as usize {
                assert!(began.elapsed() < Duration::from_secs(10), "a connection never came back after {steps} steps");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            let new: Option<String> =
                sqlx::query_scalar("SELECT state FROM follow_ups WHERE tag = ?").bind(&anew).fetch_optional(db.pool()).await.unwrap();
            match (state(&f, &tag).await.as_str(), new.as_deref()) {
                ("uncertain", None) => {
                    neither += 1;
                    assert!(f.cancel(&tag).await.unwrap());
                }
                ("cancelled", Some("queued")) => {
                    both += 1;
                    assert!(f.cancel(&anew).await.unwrap());
                }
                (old, new) => panic!("given up after {steps} steps: the old message is {old:?} and the new one {new:?}"),
            }
        }
        assert!(neither > 0 && both > 0, "the steps did not reach both ends: {neither} / {both}");
        db.close().await;
    }

    #[test]
    fn a_route_is_read_back_from_the_word_it_is_stored_as() {
        for route in [Route::TurnEnd, Route::Resume] {
            assert_eq!(Route::of(route.as_str()), Some(route));
        }
        assert_eq!((Route::of("turn_end"), Route::of("resume")), (Some(Route::TurnEnd), Some(Route::Resume)));
        assert_eq!((Route::of(""), Route::of("Resume"), Route::of("resume ")), (None, None, None));
    }

    #[tokio::test]
    async fn the_messages_that_wait_for_their_record_are_the_claimed_and_the_uncertain() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        let mut tags = Vec::new();
        for state in ["queued", "claimed", "uncertain", "accepted", "cancelled", "claimed"] {
            let tag = f.enqueue(run, state, Sender::User).await.unwrap();
            sqlx::query("UPDATE follow_ups SET state = ? WHERE tag = ?").bind(state).bind(&tag).execute(db.pool()).await.unwrap();
            tags.push(tag);
        }
        let waiting = f.awaiting_receipt().await.unwrap();
        assert_eq!(waiting.iter().map(|m| (m.tag.as_str(), m.state.as_str())).collect::<Vec<_>>(), [(tags[1].as_str(), "claimed"), (tags[2].as_str(), "uncertain"), (tags[5].as_str(), "claimed")]);
    }

    #[tokio::test]
    async fn a_claim_outlives_the_app_and_is_never_offered_again() {
        let dir = tempfile::tempdir().unwrap();
        let file = NativeDb::file_under(dir.path());
        let db = NativeDb::open(&file).await.unwrap();
        let (f, run) = world(&db).await;
        let tag = f.enqueue(run, "in flight", Sender::User).await.unwrap();
        let out = f.claim(run, Route::TurnEnd).await.unwrap().unwrap();
        db.close().await; // the app goes away with the claim open

        let db = NativeDb::open(&file).await.unwrap();
        let f = FollowUps::new(db.clone());
        let open_claims = f.open_claims().await.unwrap();
        assert_eq!(open_claims.iter().map(|m| (m.tag.as_str(), m.offers)).collect::<Vec<_>>(), [(tag.as_str(), 1)]);
        assert!(open_claims[0].claimed_at.is_some());
        assert_eq!(f.claim(run, Route::TurnEnd).await.unwrap(), None, "a claim open at restart was offered again");
        assert_eq!(f.claim(run, Route::Resume).await.unwrap(), None);
        assert!(f.mark_uncertain(&tag, out.offer).await.unwrap());
        assert_eq!(f.claim(run, Route::Resume).await.unwrap(), None);
        db.close().await;
    }

    #[tokio::test]
    async fn a_follow_up_needs_text_a_size_and_a_run() {
        let db = NativeDb::memory().await.unwrap();
        let (f, run) = world(&db).await;
        for bad in ["", "  \n", "a\0b"] {
            assert!(f.enqueue(run, bad, Sender::User).await.is_err(), "{bad:?}");
        }
        assert!(f.enqueue(run, &"x".repeat(MAX_TEXT_BYTES + 1), Sender::User).await.is_err());
        // A text that holds a follow-up's mark could vouch for another message.
        let quoting = "as said in [follow-up fu-0a1b2c3d4e5f from the Driver] earlier";
        assert!(f.enqueue(run, quoting, Sender::User).await.is_err());
        assert!(f.enqueue(run, "see the [follow-up items] below", Sender::User).await.is_ok());
        assert!(f.enqueue(run, &"x".repeat(MAX_TEXT_BYTES), Sender::User).await.is_ok());
        assert!(f.enqueue(run + 99, "for no run", Sender::User).await.is_err());
    }

    /// The server against the real hook program logic and against raw clients.
    #[cfg(unix)]
    mod served {
        use super::*;
        use crate::native::rest::{Standing, Word};
        use std::io::{BufRead, BufReader, Write};
        use std::os::unix::net::UnixStream;
        use std::path::Path;

        async fn serving() -> (tempfile::TempDir, FollowUps, i64, HookServer) {
            let dir = tempfile::tempdir().unwrap();
            let db = NativeDb::open(&NativeDb::file_under(dir.path())).await.unwrap();
            let (f, run) = world(&db).await;
            let server = HookServer::bind(&dir.path().join("hook.sock"), f.clone()).await.unwrap();
            (dir, f, run, server)
        }

        /// The hook itself, as Claude Code would run it. Returns what it printed.
        async fn hook(socket: &Path, run: i64, session: &'static str) -> String {
            let socket = socket.to_path_buf();
            tokio::task::spawn_blocking(move || {
                let args = vec!["turn-end".to_string(), "--socket".into(), socket.display().to_string(), "--run".into(), run.to_string()];
                let input = serde_json::json!({"session_id": session, "stop_hook_active": false, "transcript_path": "/x/t.jsonl"}).to_string();
                let mut out = Vec::new();
                assert_eq!(crate::native::hook::run(&args, input.as_bytes(), &mut out), 0);
                String::from_utf8(out).unwrap()
            })
            .await
            .unwrap()
        }

        /// A raw client: sends `lines` one by one, reading one line after the first.
        async fn raw(socket: &Path, first: String, then: Option<&'static str>) -> String {
            let socket = socket.to_path_buf();
            tokio::task::spawn_blocking(move || {
                let mut stream = UnixStream::connect(&socket).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                writeln!(stream, "{first}").unwrap();
                let mut answer = String::new();
                let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut answer);
                if let Some(then) = then {
                    let _ = writeln!(stream, "{then}");
                }
                answer.trim().to_string()
            })
            .await
            .unwrap()
        }

        /// A caller driven step by step.
        struct Caller {
            to: tokio::net::unix::OwnedWriteHalf,
            from: tokio::io::Lines<tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>>,
        }

        impl Caller {
            async fn connect(socket: &Path) -> Self {
                use tokio::io::AsyncBufReadExt;
                let (from, to) = tokio::net::UnixStream::connect(socket).await.unwrap().into_split();
                Self { to, from: tokio::io::BufReader::new(from).lines() }
            }

            async fn say(&mut self, line: &str) {
                use tokio::io::AsyncWriteExt;
                let _ = self.to.write_all(format!("{line}\n").as_bytes()).await;
            }

            /// The server's next line; nothing when it has hung up, or says
            /// nothing for five seconds.
            async fn hear(&mut self) -> String {
                let line = tokio::time::timeout(Duration::from_secs(5), self.from.next_line()).await;
                line.ok().and_then(|line| line.ok().flatten()).unwrap_or_default()
            }
        }

        async fn serving_some(server: &HookServer, want: usize) {
            for _ in 0..300 {
                if server.under_way() == want {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("{} exchanges are under way, not {want}", server.under_way());
        }

        async fn settled(f: &FollowUps, tag: &str, want: &str) {
            for _ in 0..200 {
                if state(f, tag).await == want {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("{tag} is {}, not {want}", state(f, tag).await);
        }

        /// Whoever is offered a turn's end, for the tests: what it was
        /// offered is told on `offered`, and it is through when `through`
        /// is given a permit.
        fn moment(offered: tokio::sync::mpsc::UnboundedSender<Ended>, through: Arc<tokio::sync::Semaphore>) -> Moment {
            Arc::new(move |ended: Ended| {
                let (offered, through) = (offered.clone(), Arc::clone(&through));
                Box::pin(async move {
                    let _ = offered.send(ended);
                    if let Ok(permit) = through.acquire().await {
                        permit.forget();
                    }
                })
            })
        }

        struct Held {
            _dir: tempfile::TempDir,
            f: FollowUps,
            run: i64,
            server: HookServer,
            offered: tokio::sync::mpsc::UnboundedReceiver<Ended>,
            through: Arc<tokio::sync::Semaphore>,
        }

        /// A server that offers a turn's end and keeps its question open for `wait`.
        async fn holding(wait: Duration) -> Held {
            let dir = tempfile::tempdir().unwrap();
            let db = NativeDb::open(&NativeDb::file_under(dir.path())).await.unwrap();
            let (f, run) = world(&db).await;
            let (told, offered) = tokio::sync::mpsc::unbounded_channel();
            let through = Arc::new(tokio::sync::Semaphore::new(0));
            let offer = Offered { moment: moment(told, Arc::clone(&through)), wait, counted: None };
            let server = HookServer::bind_with(&dir.path().join("hook.sock"), f.clone(), Some(offer)).await.unwrap();
            Held { _dir: dir, f, run, server, offered, through }
        }

        impl Held {
            /// What the server offers next: it must come soon.
            async fn next_offer(&mut self) -> Ended {
                tokio::time::timeout(Duration::from_secs(5), self.offered.recv()).await.expect("the turn's end was not offered").unwrap()
            }
        }

        impl Caller {
            /// The server's next line, when one comes within `within`.
            async fn hear_within(&mut self, within: Duration) -> Option<String> {
                tokio::time::timeout(within, self.from.next_line()).await.ok().map(|line| line.ok().flatten().unwrap_or_default())
            }

            /// A caller that has asked `question`.
            async fn asking(socket: &Path, question: &TurnEnd) -> Self {
                let mut caller = Self::connect(socket).await;
                caller.say(&serde_json::to_string(question).unwrap()).await;
                caller
            }
        }

        const NOTHING: &str = r#"{"follow_up":null}"#;
        /// Longer than any of these tests takes: a wait that only what the test does can end.
        const LONG: Duration = Duration::from_secs(40);

        /// The word that stands for `run`, waited for until it is `want`
        /// (what stands after a second, otherwise).
        async fn word_of(f: &FollowUps, run: i64, want: Option<Word>) -> Option<Word> {
            for _ in 0..100 {
                if f.rests().standing(run).word == want {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            f.rests().standing(run).word
        }

        /// The run's own question, naming this much as still to come.
        fn naming(run: i64, in_flight: Option<u32>, scheduled: Option<u32>) -> TurnEnd {
            TurnEnd { in_flight, scheduled, ..question(run, SESSION) }
        }

        /// A turn's end that is answered with nothing says what Claude Code
        /// named of the session's rest, and each question takes the place of
        /// the one before it.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_turn_end_answered_with_nothing_says_what_it_named_of_the_sessions_rest() {
            let dir = tempfile::tempdir().unwrap();
            let db = NativeDb::open(&NativeDb::file_under(dir.path())).await.unwrap();
            let (f, run) = world(&db).await;
            let server = HookServer::bind(&dir.path().join("hook.sock"), f.clone()).await.unwrap();
            assert_eq!(f.rests().standing(run), Standing::default());
            for (in_flight, scheduled, word) in [(Some(0), Some(0), Word::AtRest), (Some(1), Some(0), Word::OwnWork), (None, None, Word::NotKnown), (Some(0), Some(0), Word::AtRest)] {
                let before = f.rests().standing(run).generation;
                let mut caller = Caller::asking(server.path(), &naming(run, in_flight, scheduled)).await;
                assert_eq!(caller.hear().await, NOTHING);
                assert_eq!(word_of(&f, run, Some(word)).await, Some(word), "{in_flight:?} {scheduled:?}");
                assert!(f.rests().standing(run).generation > before, "a question did not move its run on");
            }
        }

        /// A message handed over at a turn's end: the session goes on, so
        /// nothing is said of its rest, and what was said before is gone.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_turn_end_that_hands_a_message_over_says_nothing_of_rest() {
            let dir = tempfile::tempdir().unwrap();
            let db = NativeDb::open(&NativeDb::file_under(dir.path())).await.unwrap();
            let (f, run) = world(&db).await;
            let server = HookServer::bind(&dir.path().join("hook.sock"), f.clone()).await.unwrap();
            let mut caller = Caller::asking(server.path(), &naming(run, Some(0), Some(0))).await;
            assert_eq!(caller.hear().await, NOTHING);
            assert_eq!(word_of(&f, run, Some(Word::AtRest)).await, Some(Word::AtRest));

            let tag = f.enqueue(run, "Go on.", Sender::User).await.unwrap();
            let mut caller = Caller::asking(server.path(), &naming(run, Some(0), Some(0))).await;
            assert!(caller.hear().await.contains(&tag));
            caller.say(r#"{"outcome":"printed"}"#).await;
            serving_some(&server, 0).await;
            assert_eq!(f.rests().standing(run).word, None, "a session that was handed a message was said to be at rest");
        }

        /// A question that is refused (another version of the words, a
        /// session that is not the run's own) says nothing of the run's
        /// rest, whatever it names. It has named the run, though: what was
        /// said before it does not stand any more, which leaves a session
        /// alone and never the reverse.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_refused_question_says_nothing_and_leaves_no_word_standing() {
            let dir = tempfile::tempdir().unwrap();
            let db = NativeDb::open(&NativeDb::file_under(dir.path())).await.unwrap();
            let (f, run) = world(&db).await;
            let server = HookServer::bind(&dir.path().join("hook.sock"), f.clone()).await.unwrap();
            for refused in [TurnEnd { v: PROTOCOL + 1, ..naming(run, Some(0), Some(0)) }, TurnEnd { session_id: "another-session".into(), ..naming(run, Some(0), Some(0)) }] {
                let mut caller = Caller::asking(server.path(), &naming(run, Some(0), Some(0))).await;
                assert_eq!(caller.hear().await, NOTHING);
                assert_eq!(word_of(&f, run, Some(Word::AtRest)).await, Some(Word::AtRest));

                let mut caller = Caller::asking(server.path(), &refused).await;
                assert_eq!(caller.hear().await, NOTHING);
                serving_some(&server, 0).await;
                assert_eq!(f.rests().standing(run).word, None, "{refused:?}");
            }
        }

        /// EYES-2 4a2325d7. A question's place is the order it came in,
        /// not the moment it was found out whose question it is. One that
        /// is held at that looking-up while something is done to the
        /// session, or while a newer question is heard through, says
        /// nothing when it is heard through itself, and takes nothing away.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_question_held_where_its_asker_is_looked_up_keeps_the_place_it_came_in_at() {
            for newer in [None, Some((Some(2), Some(0), Word::OwnWork)), Some((None, None, Word::NotKnown))] {
                let dir = tempfile::tempdir().unwrap();
                let db = NativeDb::open(&NativeDb::file_under(dir.path())).await.unwrap();
                let (f, run) = world(&db).await;
                let server = HookServer::bind(&dir.path().join("hook.sock"), f.clone()).await.unwrap();
                let (reached, go_on) = (Arc::new(tokio::sync::Semaphore::new(0)), Arc::new(tokio::sync::Semaphore::new(0)));
                *f.before_the_lookup.lock().unwrap() = Some((Arc::clone(&reached), Arc::clone(&go_on)));
                let mut older = Caller::asking(server.path(), &naming(run, Some(0), Some(0))).await;
                reached.acquire().await.unwrap().forget();
                *f.before_the_lookup.lock().unwrap() = None;
                match newer {
                    // A wake, a view: said before its effect.
                    None => f.rests().moved(run),
                    // The session went on, and its next turn end is heard through first.
                    Some((in_flight, scheduled, word)) => {
                        let mut caller = Caller::asking(server.path(), &naming(run, in_flight, scheduled)).await;
                        assert_eq!(caller.hear().await, NOTHING);
                        assert_eq!(word_of(&f, run, Some(word)).await, Some(word));
                    }
                }
                let stood = f.rests().standing(run);
                go_on.add_permits(1);
                assert_eq!(older.hear().await, NOTHING);
                serving_some(&server, 0).await;
                assert_eq!(f.rests().standing(run), stood, "{newer:?}: a question that came in before it was given a place after it");
            }
        }

        /// EYES-2 e9db1dc7. An exchange that is held open while something
        /// happens to its run's session (a view is opened, a wake is made:
        /// each says so before its effect) says nothing when it ends.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn an_exchange_held_open_across_something_newer_says_nothing_of_rest() {
            let mut h = holding(LONG).await;
            let mut caller = Caller::asking(h.server.path(), &naming(h.run, Some(0), Some(0))).await;
            h.next_offer().await;
            h.f.rests().moved(h.run);
            h.through.add_permits(1);
            assert_eq!(caller.hear().await, NOTHING);
            serving_some(&h.server, 0).await;
            assert_eq!(h.f.rests().standing(h.run).word, None, "an exchange that began before it said the session is at rest after it");
        }

        /// EYES-2 e9db1dc7. A newer question takes the older one's place as
        /// it comes in. The older exchange, ending later, says nothing, and
        /// what the newer one said stands: here that the session has work of
        /// its own, or that nothing is known.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn an_older_exchange_that_ends_after_a_newer_question_says_nothing() {
            use std::sync::atomic::AtomicUsize;
            for (in_flight, scheduled, newer_word) in [(Some(2), Some(0), Word::OwnWork), (None, None, Word::NotKnown)] {
                let dir = tempfile::tempdir().unwrap();
                let db = NativeDb::open(&NativeDb::file_under(dir.path())).await.unwrap();
                let (f, run) = world(&db).await;
                // Whoever is offered the first turn's end keeps it until told; the second is let go of at once.
                let first = Arc::new(tokio::sync::Semaphore::new(0));
                let offers = Arc::new(AtomicUsize::new(0));
                let moment: Moment = {
                    let (first, offers) = (Arc::clone(&first), Arc::clone(&offers));
                    Arc::new(move |_ended: Ended| {
                        let (first, offers) = (Arc::clone(&first), Arc::clone(&offers));
                        Box::pin(async move {
                            if offers.fetch_add(1, Ordering::SeqCst) == 0 {
                                if let Ok(permit) = first.acquire().await {
                                    permit.forget();
                                }
                            }
                        })
                    })
                };
                let server = HookServer::bind_with(&dir.path().join("hook.sock"), f.clone(), Some(Offered { moment, wait: LONG, counted: None })).await.unwrap();

                let mut older = Caller::asking(server.path(), &naming(run, Some(0), Some(0))).await;
                for _ in 0..300 {
                    if offers.load(Ordering::SeqCst) == 1 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                assert_eq!(offers.load(Ordering::SeqCst), 1, "the first turn's end was not offered");
                // The session went on meanwhile (another hook kept its turn going), and its next turn end says otherwise.
                let mut newer = Caller::asking(server.path(), &naming(run, in_flight, scheduled)).await;
                assert_eq!(newer.hear().await, NOTHING);
                assert_eq!(word_of(&f, run, Some(newer_word)).await, Some(newer_word));

                first.add_permits(1);
                assert_eq!(older.hear().await, NOTHING);
                serving_some(&server, 0).await;
                assert_eq!(f.rests().standing(run).word, Some(newer_word), "the older exchange said the session is at rest after a newer question");
            }
        }

        /// A hook that is gone before its answer: the exchange did not go
        /// through, and says nothing.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn an_exchange_whose_hook_is_gone_says_nothing_of_rest() {
            let mut h = holding(LONG).await;
            let caller = Caller::asking(h.server.path(), &naming(h.run, Some(0), Some(0))).await;
            h.next_offer().await;
            drop(caller);
            tokio::time::sleep(Duration::from_millis(100)).await;
            h.through.add_permits(1);
            serving_some(&h.server, 0).await;
            assert_eq!(h.f.rests().standing(h.run).word, None, "an answer that could not be written was taken for an exchange that went through");
        }

        /// A server that is told to stop while it holds a question open:
        /// the exchange is cut short, and says nothing.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn an_exchange_cut_short_by_a_stop_says_nothing_of_rest() {
            let mut h = holding(LONG).await;
            let mut caller = Caller::asking(h.server.path(), &naming(h.run, Some(0), Some(0))).await;
            h.next_offer().await;
            h.server.shut_down(Duration::from_secs(5)).await.expect("the held exchange ended with the server");
            assert_eq!(caller.hear().await, "");
            assert_eq!(h.f.rests().standing(h.run).word, None);
        }

        /// The turn's end is counted at its question's first look, and what
        /// the question is answered with in the end changes nothing of that:
        /// a message that is queued while the question is held open is its
        /// answer, and the turn's end stays counted, once. Whoever is told
        /// of counted turn ends is told of this one once, after the answer
        /// was written. A question whose first look hands a message over
        /// counts nothing, and nobody is told.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_turn_end_is_counted_at_its_first_look_whatever_it_is_answered_with() {
            let dir = tempfile::tempdir().unwrap();
            let db = NativeDb::open(&NativeDb::file_under(dir.path())).await.unwrap();
            let (f, run) = world(&db).await;
            let (told, mut offered) = tokio::sync::mpsc::unbounded_channel();
            let through = Arc::new(tokio::sync::Semaphore::new(0));
            let (said, mut heard) = tokio::sync::mpsc::unbounded_channel::<i64>();
            let counted: Counted = Arc::new(move |run| {
                let said = said.clone();
                Box::pin(async move {
                    let _ = said.send(run);
                })
            });
            let offer = Offered { moment: moment(told, Arc::clone(&through)), wait: LONG, counted: Some(counted) };
            let server = HookServer::bind_with(&dir.path().join("hook.sock"), f.clone(), Some(offer)).await.unwrap();
            let count = || async { sqlx::query_scalar::<_, i64>("SELECT turn_ends FROM runs WHERE id = ?").bind(run).fetch_one(db.pool()).await.unwrap() };

            let mut caller = Caller::asking(server.path(), &question(run, SESSION)).await;
            tokio::time::timeout(Duration::from_secs(5), offered.recv()).await.expect("the turn's end was not offered").unwrap();
            // Counted before it was offered; and nobody is told while the question is still open.
            assert_eq!(count().await, 1);
            assert!(heard.try_recv().is_err(), "a counted turn end was said before its question was answered");
            let tag = f.enqueue(run, "Go on.", Sender::Driver).await.unwrap();
            assert!(caller.hear().await.contains(&tag), "the message that came meanwhile was not the answer");
            assert_eq!(tokio::time::timeout(Duration::from_secs(5), heard.recv()).await.expect("nobody was told of the counted turn end"), Some(run));
            assert_eq!(count().await, 1, "the answer changed the count that was made at the first look");
            // The hook hangs up: its exchange is over.
            drop(caller);
            serving_some(&server, 0).await;

            // A message waits when the next question comes: it is the answer at once, nothing is counted, nobody is told.
            let tag = f.enqueue(run, "And again.", Sender::Driver).await.unwrap();
            let mut caller = Caller::asking(server.path(), &question(run, SESSION)).await;
            assert!(caller.hear().await.contains(&tag));
            drop(caller);
            serving_some(&server, 0).await;
            assert!(count().await == 1 && heard.try_recv().is_err(), "a turn's end that was answered at its first look was counted, or said");
            assert!(offered.try_recv().is_err(), "it was offered");
        }

        /// A turn that ends with work of the session's own in flight
        /// (2026-11-24: thirteen such ends in 80 seconds, each a Driver turn
        /// of nothing new). It is counted like any; it is not offered to
        /// anybody, its question is answered at once, and nobody is told
        /// that something may be untold: the run is held back. A message
        /// that waits is handed over by that very question, once, as at
        /// any turn's end (EYES-2, 2026-11-24). The next turn end that names
        /// nothing in flight is offered as before, and ends the hold.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_turn_end_that_leaves_work_in_flight_is_counted_and_held_back_and_a_waiting_message_goes_at_once() {
            let dir = tempfile::tempdir().unwrap();
            let db = NativeDb::open(&NativeDb::file_under(dir.path())).await.unwrap();
            let (f, run) = world(&db).await;
            let (told, mut offered) = tokio::sync::mpsc::unbounded_channel();
            let through = Arc::new(tokio::sync::Semaphore::new(0));
            let (said, mut heard) = tokio::sync::mpsc::unbounded_channel::<i64>();
            let counted: Counted = Arc::new(move |run| {
                let said = said.clone();
                Box::pin(async move {
                    let _ = said.send(run);
                })
            });
            let offer = Offered { moment: moment(told, Arc::clone(&through)), wait: LONG, counted: Some(counted) };
            let server = HookServer::bind_with(&dir.path().join("hook.sock"), f.clone(), Some(offer)).await.unwrap();
            let count = || async { sqlx::query_scalar::<_, i64>("SELECT turn_ends FROM runs WHERE id = ?").bind(run).fetch_one(db.pool()).await.unwrap() };
            let with_work = |in_flight: Option<u32>, scheduled: Option<u32>| TurnEnd { in_flight, scheduled, ..question(run, SESSION) };

            // A command of its own is still running: answered at once with nothing, though the offer would hold the question open.
            for (nth, asked) in [with_work(Some(2), Some(0)), with_work(Some(0), Some(1))].into_iter().enumerate() {
                let began = std::time::Instant::now();
                let mut caller = Caller::asking(server.path(), &asked).await;
                assert_eq!(caller.hear().await, r#"{"follow_up":null}"#);
                assert!(began.elapsed() < Duration::from_secs(3), "its question was kept open: {:?}", began.elapsed());
                drop(caller);
                serving_some(&server, 0).await;
                assert_eq!(count().await, nth as i64 + 1);
            }
            assert!(offered.try_recv().is_err(), "a turn end that left work in flight was offered");
            assert!(heard.try_recv().is_err(), "somebody was told that a turn end may be untold");
            assert_eq!(f.held_runs(), [run]);
            assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM turn_end_receipts").fetch_one(db.pool()).await.unwrap(), 2, "a held turn end left no receipt");

            // A message of the user's waits when the next such turn ends: it is that question's answer, once.
            let tag = f.enqueue(run, "Stop after the tests.", Sender::User).await.unwrap();
            let mut caller = Caller::asking(server.path(), &with_work(Some(1), Some(0))).await;
            let answer = caller.hear().await;
            assert!(answer.contains(&tag) && answer.contains("Stop after the tests."), "{answer}");
            caller.say(r#"{"outcome":"printed"}"#).await;
            drop(caller);
            serving_some(&server, 0).await;
            assert_eq!((state(&f, &tag).await.as_str(), count().await), ("claimed", 2));
            let mut caller = Caller::asking(server.path(), &with_work(Some(1), Some(0))).await;
            assert_eq!(caller.hear().await, r#"{"follow_up":null}"#, "the message was handed over a second time");
            drop(caller);
            serving_some(&server, 0).await;
            assert!(offered.try_recv().is_err() && heard.try_recv().is_err());

            // Its work is done: this turn end names nothing in flight. Offered as any, and the hold is over.
            let mut caller = Caller::asking(server.path(), &with_work(Some(0), Some(0))).await;
            let ended = tokio::time::timeout(Duration::from_secs(5), offered.recv()).await.expect("the turn's end was not offered").unwrap();
            assert_eq!((ended.run, ended.count), (run, 4));
            assert_eq!(f.held_runs(), [] as [i64; 0]);
            through.add_permits(1);
            assert_eq!(caller.hear().await, r#"{"follow_up":null}"#);
            assert_eq!(tokio::time::timeout(Duration::from_secs(5), heard.recv()).await.expect("nobody was told of the counted turn end"), Some(run));
            drop(caller);
            serving_some(&server, 0).await;
            // One that does not say what is in flight (an older Claude Code) is told as before, too.
            let mut caller = Caller::asking(server.path(), &with_work(None, None)).await;
            assert_eq!(tokio::time::timeout(Duration::from_secs(5), offered.recv()).await.expect("not offered").unwrap().count, 5);
            through.add_permits(1);
            caller.hear().await;
        }

        /// In time: a message that is queued while the turn's end is held
        /// open is answered with at once. Whoever was offered the turn's end
        /// is not waited for, and the offer no longer stands.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_message_queued_while_a_turn_end_is_held_open_is_its_answer_at_once() {
            let mut h = holding(LONG).await;
            let mut asked = question(h.run, SESSION);
            asked.last_message = LastMessage::Given { text: "Shall I go on?".into(), cut: false };
            let mut caller = Caller::asking(h.server.path(), &asked).await;
            // Offered: this run's turn end, with what its session last said, and an offer that stands.
            let ended = h.next_offer().await;
            assert_eq!((ended.run, &ended.last_message), (h.run, &asked.last_message));
            assert!(ended.offer.stands());
            assert_eq!(caller.hear_within(Duration::from_millis(200)).await, None, "it was answered while its turn end was held open");

            let began = std::time::Instant::now();
            let tag = h.f.enqueue(h.run, "Go on with step two.", Sender::Driver).await.unwrap();
            let answer = caller.hear().await;
            assert!(answer.contains(&tag) && answer.contains("Go on with step two."), "{answer:?}");
            assert!(began.elapsed() < Duration::from_secs(4), "{:?}", began.elapsed());
            assert_eq!(state(&h.f, &tag).await, "claimed");
            assert!(!ended.offer.stands(), "the offer outlived the wait it was made for");
            let route: String = sqlx::query_scalar("SELECT claim_route FROM follow_ups WHERE tag = ?").bind(&tag).fetch_one(h.f.db.pool()).await.unwrap();
            assert_eq!(route, "turn_end");
        }

        /// A message that is queued for another run ends nobody's wait.
        /// Each of two runs whose turns end together gets its own answer.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn two_runs_whose_turns_end_together_each_get_their_own_answer() {
            const OTHER: &str = "56898fcb-79be-4d7b-a1b3-0aa0273a2fab";
            let mut h = holding(LONG).await;
            let db = h.f.db.clone();
            sqlx::query("INSERT INTO tasks (project, number, file_path, title, status, created_at, updated_at) VALUES ('pilot', 2, 'tasks/002.md', 't', 'running', 'now', 'now')").execute(db.pool()).await.unwrap();
            let other = sqlx::query("INSERT INTO runs (task_id, name_tag, claude_session_id) VALUES (2, 'bhq-pilot-t2-r1-c3d4', ?)").bind(OTHER).execute(db.pool()).await.unwrap().last_insert_rowid();

            let mut first = Caller::asking(h.server.path(), &question(h.run, SESSION)).await;
            let mut second = Caller::asking(h.server.path(), &question(other, OTHER)).await;
            let mut runs = vec![h.next_offer().await.run, h.next_offer().await.run];
            runs.sort();
            assert_eq!(runs, vec![h.run, other]);

            // A message for the second run: the second is answered with it, and the first still waits.
            let tag = h.f.enqueue(other, "For the second task only.", Sender::Driver).await.unwrap();
            assert!(second.hear().await.contains(&tag));
            assert_eq!(first.hear_within(Duration::from_millis(300)).await, None, "a message for another run ended this run's wait");
            // Whoever was offered the first is through: the first is answered that nothing waits.
            h.through.add_permits(1);
            assert_eq!(first.hear().await, NOTHING);
            assert_eq!(state(&h.f, &tag).await, "claimed");
        }

        /// Whoever was offered a turn's end is through with it, or did not
        /// take it: the hook is answered then, and not at the wait's end.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_turn_end_is_answered_when_whoever_was_offered_it_is_through() {
            let mut h = holding(LONG).await;
            // Not taken: through at once.
            h.through.add_permits(1);
            let began = std::time::Instant::now();
            let mut caller = Caller::asking(h.server.path(), &question(h.run, SESSION)).await;
            assert_eq!(caller.hear().await, NOTHING);
            assert!(began.elapsed() < Duration::from_secs(4), "{:?}", began.elapsed());
            let ended = h.next_offer().await;
            assert!(!ended.offer.stands());

            // Through after a while, with a message queued meanwhile for nobody's eyes but the claim's.
            let mut caller = Caller::asking(h.server.path(), &question(h.run, SESSION)).await;
            h.next_offer().await;
            assert_eq!(caller.hear_within(Duration::from_millis(200)).await, None);
            h.through.add_permits(1);
            assert_eq!(caller.hear().await, NOTHING);
        }

        /// Late: when the offer's time is up the hook is answered that
        /// nothing waits, and the offer stands no longer. A message that is
        /// queued after that stays queued.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_message_that_comes_after_the_wait_stays_queued() {
            let mut h = holding(Duration::from_millis(300)).await;
            let began = std::time::Instant::now();
            let mut caller = Caller::asking(h.server.path(), &question(h.run, SESSION)).await;
            let ended = h.next_offer().await;
            assert_eq!(caller.hear().await, NOTHING);
            let took = began.elapsed();
            assert!(took >= Duration::from_millis(300) && took < Duration::from_secs(4), "{took:?}");
            assert!(!ended.offer.stands());
            let late = h.f.enqueue(h.run, "Too late for that turn's end.", Sender::Driver).await.unwrap();
            assert_eq!(caller.hear_within(Duration::from_millis(200)).await.unwrap_or_default(), "", "something more was said after the answer");
            assert_eq!(state(&h.f, &late).await, "queued");
        }

        /// The offer's time is counted from before anything is prepared for
        /// it: it is there, and running, when whoever is offered is asked.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn the_offers_time_runs_from_the_question_and_not_from_its_taking() {
            let mut h = holding(Duration::from_secs(20)).await;
            let before = Instant::now();
            let _caller = Caller::asking(h.server.path(), &question(h.run, SESSION)).await;
            let ended = h.next_offer().await;
            let after = Instant::now();
            assert!(ended.offer.ends_at() >= before + Duration::from_secs(20) && ended.offer.ends_at() <= after + Duration::from_secs(20));
            // An offer whose time is up stands no longer, withdrawn or not.
            let short = Offer::until(Instant::now() + Duration::from_millis(30));
            assert!(short.stands());
            tokio::time::sleep(Duration::from_millis(60)).await;
            assert!(!short.stands());
            let withdrawn = Offer::until(Instant::now() + Duration::from_secs(60));
            withdrawn.clone().withdraw();
            assert!(!withdrawn.stands());
        }

        /// A message that is queued just after the first look for one is not
        /// waited out: the server listens from before that look. So is one
        /// that is queued when whoever is offered the turn's end is called.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_message_queued_just_after_the_first_look_is_not_waited_out() {
            // Whoever is offered is never through: only a queued message, heard, ends the wait in time.
            let never: Moment = Arc::new(|_| Box::pin(std::future::pending()));
            let dir = tempfile::tempdir().unwrap();
            let db = NativeDb::open(&NativeDb::file_under(dir.path())).await.unwrap();
            let (f, run) = world(&db).await;
            let server = HookServer::bind_with(&dir.path().join("hook.sock"), f.clone(), Some(Offered { moment: never, wait: LONG, counted: None })).await.unwrap();
            // The look has found nothing and has not answered yet: a message is queued now.
            let (reached, go_on) = (Arc::new(tokio::sync::Semaphore::new(0)), Arc::new(tokio::sync::Semaphore::new(0)));
            *f.after_a_look.lock().unwrap() = Some((Arc::clone(&reached), Arc::clone(&go_on)));
            let began = std::time::Instant::now();
            let mut caller = Caller::asking(server.path(), &question(run, SESSION)).await;
            tokio::time::timeout(Duration::from_secs(5), reached.acquire()).await.expect("the look was not made").unwrap().forget();
            let tag = f.enqueue(run, "Queued just after the look.", Sender::User).await.unwrap();
            *f.after_a_look.lock().unwrap() = None;
            go_on.add_permits(1);
            assert!(caller.hear().await.contains(&tag));
            assert!(began.elapsed() < Duration::from_secs(4), "{:?}", began.elapsed());

            // Queued while whoever is offered is being called, before the wait begins.
            let dir = tempfile::tempdir().unwrap();
            let db = NativeDb::open(&NativeDb::file_under(dir.path())).await.unwrap();
            let (f, run) = world(&db).await;
            let queues = f.clone();
            let moment: Moment = Arc::new(move |ended: Ended| {
                let queues = queues.clone();
                tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(async { queues.enqueue(ended.run, "Queued in the gap.", Sender::User).await.unwrap() }));
                Box::pin(std::future::pending())
            });
            let server = HookServer::bind_with(&dir.path().join("hook.sock"), f.clone(), Some(Offered { moment, wait: LONG, counted: None })).await.unwrap();
            let began = std::time::Instant::now();
            let mut caller = Caller::asking(server.path(), &question(run, SESSION)).await;
            assert!(caller.hear().await.contains("Queued in the gap."));
            assert!(began.elapsed() < Duration::from_secs(4), "{:?}", began.elapsed());
        }

        /// Nothing is offered where nothing could be taken: a task on hold,
        /// a session open in a view, a run that is over, something begun for
        /// the session that is not settled. The hook is answered at once.
        /// And a message that waits is the answer, with nobody offered.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_turn_end_is_offered_only_where_a_message_could_be_taken() {
            for (what, keep_back, undo) in [
                ("the task is on hold", "UPDATE tasks SET hold = 1", "UPDATE tasks SET hold = 0"),
                ("the session is open in a view", "UPDATE runs SET attached = 1", "UPDATE runs SET attached = 0"),
                ("a stop of the session is not settled", "INSERT INTO ops (task_id, run_id, kind, requested_by, state, started_at) VALUES (1, 1, 'stop', 'user', 'running', 'then')", "DELETE FROM ops"),
                ("the run is over", "UPDATE runs SET ended_at = 'then'", "UPDATE runs SET ended_at = NULL"),
            ] {
                let mut h = holding(LONG).await;
                sqlx::query(keep_back).execute(h.f.db.pool()).await.unwrap();
                let began = std::time::Instant::now();
                let mut caller = Caller::asking(h.server.path(), &question(h.run, SESSION)).await;
                assert_eq!(caller.hear().await, NOTHING, "{what}");
                assert!(began.elapsed() < Duration::from_secs(4), "{what}: {:?}", began.elapsed());
                assert!(h.offered.try_recv().is_err(), "{what}: the turn's end was offered");
                assert_eq!(h.f.at_turn_end(&question(h.run, SESSION)).await.unwrap(), AtTurnEnd::Nothing { open: false, count: 2 }, "{what}");
                // Without it, the same turn's end is offered.
                sqlx::query(undo).execute(h.f.db.pool()).await.unwrap();
                assert_eq!(h.f.at_turn_end(&question(h.run, SESSION)).await.unwrap(), AtTurnEnd::Nothing { open: true, count: 3 }, "{what}");
            }

            // A message waits: it is the answer, and nobody is offered the turn's end.
            let mut h = holding(LONG).await;
            let tag = h.f.enqueue(h.run, "Waiting already.", Sender::User).await.unwrap();
            let mut caller = Caller::asking(h.server.path(), &question(h.run, SESSION)).await;
            assert!(caller.hear().await.contains(&tag));
            assert!(h.offered.try_recv().is_err(), "the turn's end was offered though a message was taken for it");
            // Another session with the run's settings is told nothing, and nobody is offered anything.
            let mut caller = Caller::asking(h.server.path(), &question(h.run, "c93875f1-e91b-4476-a419-b57c595bd69a")).await;
            assert_eq!(caller.hear().await, NOTHING);
            assert!(h.offered.try_recv().is_err());
            assert_eq!(h.f.at_turn_end(&question(h.run, "c93875f1-e91b-4476-a419-b57c595bd69a")).await.unwrap(), AtTurnEnd::NotTheRuns);
        }

        /// A stop ends the wait for whoever was offered a turn's end, at
        /// once: nothing was claimed, the hook is told nothing, and the
        /// offer stands no longer. A message queued after it stays queued.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_stop_ends_a_turn_end_that_is_held_open_and_claims_nothing() {
            let mut h = holding(LONG).await;
            let mut caller = Caller::asking(h.server.path(), &question(h.run, SESSION)).await;
            let ended = h.next_offer().await;
            serving_some(&h.server, 1).await;
            let began = std::time::Instant::now();
            assert_eq!(h.server.shut_down(Duration::from_secs(5)).await, Ok(()));
            assert!(began.elapsed() < Duration::from_secs(2), "{:?}", began.elapsed());
            assert!(!ended.offer.stands());
            assert_eq!(caller.hear().await, "", "the hook was told something by a server that had stopped");
            let tag = h.f.enqueue(h.run, "After the stop.", Sender::User).await.unwrap();
            assert_eq!(state(&h.f, &tag).await, "queued");
        }

        /// A message that goes back to the queue is told like one that is
        /// queued anew, for its own run.
        #[tokio::test]
        async fn a_message_that_waits_again_is_told_as_queued() {
            let db = NativeDb::memory().await.unwrap();
            let (f, run) = world(&db).await;
            let mut queued = f.queued();
            let tag = f.enqueue(run, "one", Sender::User).await.unwrap();
            assert_eq!(queued.try_recv().unwrap(), run);
            let claimed = f.claim(run, Route::TurnEnd).await.unwrap().unwrap();
            assert!(queued.try_recv().is_err(), "a claim was told as a queueing");
            assert_eq!(f.not_delivered(&tag, claimed.offer).await.unwrap().as_deref(), Some("queued"));
            assert_eq!(queued.try_recv().unwrap(), run);
            // Offered a second time and not delivered again: it does not wait again, and nothing is told.
            let again = f.claim(run, Route::TurnEnd).await.unwrap().unwrap();
            assert_eq!(f.not_delivered(&tag, again.offer).await.unwrap().as_deref(), Some("uncertain"));
            assert!(queued.try_recv().is_err());
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn the_hook_is_handed_a_follow_up_and_its_report_is_heard() {
            let (_dir, f, run, server) = serving().await;
            let tag = f.enqueue(run, "Also update the README.", Sender::User).await.unwrap();

            let printed = hook(server.path(), run, SESSION).await;
            let said: serde_json::Value = serde_json::from_str(&printed).unwrap();
            assert_eq!(said["reason"], format!("[follow-up {tag} from the user, through bot-hq] Also update the README."));
            // Printed is not accepted: the transcript decides that.
            settled(&f, &tag, "claimed").await;

            // Nothing more waits; another session with the run's settings gets nothing.
            assert_eq!(hook(server.path(), run, SESSION).await, "");
            let other = f.enqueue(run, "next", Sender::Driver).await.unwrap();
            assert_eq!(hook(server.path(), run, "c93875f1-e91b-4476-a419-b57c595bd69a").await, "");
            assert_eq!(state(&f, &other).await, "queued");
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn only_the_hooks_own_not_printed_sends_a_message_back() {
            let (_dir, f, run, server) = serving().await;
            let ask = || serde_json::to_string(&question(run, SESSION)).unwrap();

            // It says it never began to write: back to the queue.
            let tag = f.enqueue(run, "one", Sender::User).await.unwrap();
            let answer = raw(server.path(), ask(), Some(r#"{"outcome":"not_printed"}"#)).await;
            assert!(answer.contains(&tag), "{answer}");
            settled(&f, &tag, "queued").await;
            // Waiting again, so the user can drop it; the cases below start clean.
            assert!(f.cancel(&tag).await.unwrap());

            // It says nothing after a whole answer, says "unknown", says
            // "printed", or says something else: the claim stands each time.
            for last_word in [None, Some(r#"{"outcome":"unknown"}"#), Some(r#"{"outcome":"printed"}"#), Some("not json")] {
                let tag = f.enqueue(run, "another", Sender::User).await.unwrap();
                let answer = raw(server.path(), ask(), last_word).await;
                assert!(answer.contains(&tag), "{last_word:?}: {answer}");
                tokio::time::sleep(Duration::from_millis(150)).await;
                assert_eq!(state(&f, &tag).await, "claimed", "after {last_word:?}");
                assert!(f.accept(&tag).await.unwrap());
            }
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_caller_that_hangs_up_before_the_answer_does_not_get_it_offered_again() {
            let (_dir, f, run, server) = serving().await;
            let tag = f.enqueue(run, "in flight", Sender::Driver).await.unwrap();
            // Asks, and is gone before any byte of the answer can reach it.
            let socket = server.path().to_path_buf();
            let asked = serde_json::to_string(&question(run, SESSION)).unwrap();
            tokio::task::spawn_blocking(move || {
                let mut stream = UnixStream::connect(&socket).unwrap();
                writeln!(stream, "{asked}").unwrap();
                let _ = stream.shutdown(std::net::Shutdown::Both);
            })
            .await
            .unwrap();
            settled(&f, &tag, "claimed").await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(state(&f, &tag).await, "claimed", "a failed write was taken as proof of non-delivery");
            assert_eq!(hook(server.path(), run, SESSION).await, "", "it was offered again");
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_silent_or_garbled_caller_is_dropped_and_blocks_nobody() {
            let (_dir, f, run, server) = serving().await;
            let tag = f.enqueue(run, "for the task", Sender::User).await.unwrap();
            // One caller connects and says nothing; another talks nonsense.
            let silent = UnixStream::connect(server.path()).unwrap();
            assert_eq!(raw(server.path(), "not json".into(), None).await, "");
            assert_eq!(state(&f, &tag).await, "queued");
            // The task's own hook is served meanwhile.
            assert!(hook(server.path(), run, SESSION).await.contains(&tag));
            drop(silent);
        }

        #[tokio::test]
        async fn the_socket_is_private_replaces_a_dead_one_and_goes_with_the_server() {
            let dir = tempfile::tempdir().unwrap();
            let db = NativeDb::memory().await.unwrap();
            let (f, _run) = world(&db).await;
            let path = dir.path().join("hook.sock");
            // Left by an earlier run: a socket nobody listens on.
            drop(std::os::unix::net::UnixListener::bind(&path).unwrap());

            let server = HookServer::bind(&path, f.clone()).await.unwrap();
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            }
            // A second server on a live socket is refused, and the first keeps working.
            assert!(HookServer::bind(&path, f.clone()).await.is_err());
            assert!(UnixStream::connect(&path).is_ok());
            drop(server);
            assert!(!path.exists(), "the socket file outlived the server");

            let long = dir.path().join("x".repeat(120)).join("hook.sock");
            let refused = HookServer::bind(&long, f).await.err().expect("a path too long for a socket");
            assert!(format!("{refused:#}").contains("at most"), "{refused:#}");
        }

        /// Advisory a2bc1451: the only thing replaced is a socket that nothing
        /// answers on. Anything else in the socket's place is refused and kept.
        #[tokio::test]
        async fn whatever_else_is_in_the_sockets_place_is_refused_and_kept() {
            use std::os::unix::fs::PermissionsExt;
            use std::os::unix::net::UnixListener;
            let dir = tempfile::tempdir().unwrap();
            let db = NativeDb::memory().await.unwrap();
            let (f, _run) = world(&db).await;

            // A file.
            let file = dir.path().join("file.sock");
            std::fs::write(&file, "someone's file").unwrap();
            let refused = HookServer::bind(&file, f.clone()).await.err().expect("a file is in the socket's place");
            assert!(format!("{refused:#}").contains("not a socket"), "{refused:#}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "someone's file");

            // A folder.
            let folder = dir.path().join("folder.sock");
            std::fs::create_dir(&folder).unwrap();
            assert!(HookServer::bind(&folder, f.clone()).await.is_err());
            assert!(folder.is_dir());

            // A link, even to a socket nobody listens on: it is not followed,
            // and neither the link nor what it names is removed.
            let dead = dir.path().join("dead.sock");
            drop(UnixListener::bind(&dead).unwrap());
            let link = dir.path().join("link.sock");
            std::os::unix::fs::symlink(&dead, &link).unwrap();
            assert!(HookServer::bind(&link, f.clone()).await.is_err());
            assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
            assert!(std::fs::symlink_metadata(&dead).is_ok(), "what the link names was removed");

            // A socket that cannot be asked whether anything answers: it is
            // not known to be dead, so it stays. (An administrator can ask any
            // socket; then there is nothing to check here.)
            let shut = dir.path().join("shut.sock");
            drop(UnixListener::bind(&shut).unwrap());
            std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000)).unwrap();
            let asked = UnixStream::connect(&shut);
            if asked.as_ref().err().map(|e| e.kind()) == Some(std::io::ErrorKind::PermissionDenied) {
                let refused = HookServer::bind(&shut, f.clone()).await.err().expect("a socket that cannot be asked");
                assert!(format!("{refused:#}").contains("cannot tell"), "{refused:#}");
                assert!(std::fs::symlink_metadata(&shut).is_ok());
            }
        }

        /// The same advisory: a server's end removes the socket it made, and
        /// nothing that has taken its place since.
        #[tokio::test]
        async fn a_servers_end_removes_only_the_socket_it_made() {
            use std::os::unix::net::UnixListener;
            let dir = tempfile::tempdir().unwrap();
            let db = NativeDb::memory().await.unwrap();
            let (f, _run) = world(&db).await;

            // A newer socket in its place.
            let path = dir.path().join("hook.sock");
            let older = HookServer::bind(&path, f.clone()).await.unwrap();
            std::fs::remove_file(&path).unwrap();
            let newer = UnixListener::bind(&path).unwrap();
            drop(older);
            assert!(path.exists(), "an older server's end removed a newer socket");
            assert!(UnixStream::connect(&path).is_ok(), "the newer socket no longer answers");
            drop(newer);

            // A file in its place.
            let path = dir.path().join("other.sock");
            let older = HookServer::bind(&path, f.clone()).await.unwrap();
            std::fs::remove_file(&path).unwrap();
            std::fs::write(&path, "someone's file").unwrap();
            drop(older);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "someone's file");
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_stop_with_nothing_under_way_is_quiet_at_once_and_can_be_asked_again() {
            let (_dir, f, run, mut server) = serving().await;
            let path = server.path().to_path_buf();
            // An exchange that has ended holds nothing back.
            assert_eq!(hook(&path, run, SESSION).await, "");
            serving_some(&server, 0).await;

            let began = std::time::Instant::now();
            assert_eq!(server.shut_down(Duration::from_secs(5)).await, Ok(()));
            assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
            assert!(!path.exists(), "the socket file outlived the stop");
            assert!(tokio::net::UnixStream::connect(&path).await.is_err());
            assert_eq!(server.shut_down(Duration::from_millis(50)).await, Ok(()), "asked again");

            // The task's hook now finds no app, and nothing is claimed.
            let tag = f.enqueue(run, "after the stop", Sender::User).await.unwrap();
            assert_eq!(hook(&path, run, SESSION).await, "");
            assert_eq!(state(&f, &tag).await, "queued");
        }

        /// A caller that has connected and not asked holds nothing: a stop
        /// ends it at once, and a question that comes after is not answered.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_stop_ends_a_caller_that_has_not_asked_and_takes_no_late_question() {
            let (_dir, f, run, mut server) = serving().await;
            let path = server.path().to_path_buf();
            let tag = f.enqueue(run, "for the task", Sender::User).await.unwrap();
            let mut silent = Caller::connect(&path).await;
            serving_some(&server, 1).await;

            let began = std::time::Instant::now();
            assert_eq!(server.shut_down(Duration::from_secs(4)).await, Ok(()));
            assert!(began.elapsed() < Duration::from_secs(2), "the stop waited a silent caller out: {:?}", began.elapsed());
            assert_eq!(server.under_way(), 0);

            // Its question now, on the old connection or a new one: no answer, nothing claimed.
            silent.say(&serde_json::to_string(&question(run, SESSION)).unwrap()).await;
            assert_eq!(silent.hear().await, "");
            assert!(tokio::net::UnixStream::connect(&path).await.is_err());
            assert_eq!(state(&f, &tag).await, "queued");
        }

        /// Between a question and its answer nothing cuts in: the claim is
        /// made and its answer is sent, or neither. A stop waits for that.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_stop_does_not_cut_in_between_a_question_and_its_answer() {
            let (_dir, f, run, mut server) = serving().await;
            let tag = f.enqueue(run, "in flight", Sender::User).await.unwrap();
            let mut turn_ends = f.turn_ends();

            // The database's write lock is taken, so the exchange waits inside its claim.
            let mut holder = f.db.pool().acquire().await.unwrap();
            sqlx::query("BEGIN IMMEDIATE").execute(&mut *holder).await.unwrap();
            let mut caller = Caller::connect(server.path()).await;
            let mut asked = question(run, SESSION);
            asked.transcript_path = None; // nothing to store before the claim
            caller.say(&serde_json::to_string(&asked).unwrap()).await;
            // The turn end is announced just before the claim: the exchange is there now.
            tokio::time::timeout(Duration::from_secs(5), turn_ends.recv()).await.expect("the exchange reached its claim").unwrap();

            assert_eq!(server.shut_down(Duration::from_millis(300)).await, Err(StillServing(1)));
            assert_eq!(state(&f, &tag).await, "queued");

            // The database is free again: the exchange finishes what it began.
            sqlx::query("ROLLBACK").execute(&mut *holder).await.unwrap();
            drop(holder);
            let answer = caller.hear().await;
            assert!(answer.contains(&tag), "the claim was made and its answer never sent: {answer:?}");
            caller.say(r#"{"outcome":"printed"}"#).await;
            assert_eq!(server.shut_down(Duration::from_secs(5)).await, Ok(()));
            assert_eq!(state(&f, &tag).await, "claimed");
        }

        /// After its answer an exchange waits for the hook's report. A stop
        /// still hears a report that comes at once, and waits a second, not
        /// ten, for one that does not come.
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn a_stop_hears_the_hooks_last_word_for_a_moment_only() {
            let ask = |run: i64| serde_json::to_string(&question(run, SESSION)).unwrap();

            // The report comes just after the stop began: heard, so the message goes back.
            let (_dir, f, run, mut server) = serving().await;
            let path = server.path().to_path_buf();
            let tag = f.enqueue(run, "one", Sender::User).await.unwrap();
            let mut caller = Caller::connect(&path).await;
            caller.say(&ask(run)).await;
            assert!(caller.hear().await.contains(&tag));
            let stopping = tokio::spawn(async move { server.shut_down(Duration::from_secs(5)).await });
            // The stop's first step is to remove the socket file.
            for _ in 0..500 {
                if !path.exists() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            caller.say(r#"{"outcome":"not_printed"}"#).await;
            assert_eq!(stopping.await.unwrap(), Ok(()));
            assert_eq!(state(&f, &tag).await, "queued");

            // No report at all: the stop is quiet after about a second, and the claim stands.
            let (_dir, f, run, mut server) = serving().await;
            let tag = f.enqueue(run, "two", Sender::User).await.unwrap();
            let mut caller = Caller::connect(server.path()).await;
            caller.say(&ask(run)).await;
            assert!(caller.hear().await.contains(&tag));
            let began = std::time::Instant::now();
            assert_eq!(server.shut_down(Duration::from_secs(5)).await, Ok(()));
            assert!(began.elapsed() < Duration::from_secs(4), "{:?}", began.elapsed());
            assert_eq!(state(&f, &tag).await, "claimed");
            drop(caller);
        }
    }
}
