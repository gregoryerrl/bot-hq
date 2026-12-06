//! The runner: every `claude` command that starts, wakes, stops or removes a
//! task's session goes through here.
//!
//! **One operation on a task at a time, each written down before it runs**
//! (`ops`). A command whose outcome is not known is never repeated on a
//! guess: the operation is recorded as unknown, and [`Runner::reconcile`]
//! settles it later by looking at Claude Code's own list of sessions.
//!
//! **A start that was made keeps its run until it is seen.** That no session
//! is listed under the run's name proves nothing: the command, or the
//! service it talked to, may still be at work, and ending the run would let
//! a second start make a duplicate. Only a start that provably never left
//! (the command was never run, Claude Code refused the folder, or the app
//! went away before the launch) frees the task by itself. Otherwise the run
//! waits to be found by its name, or for the user's word that it did not
//! start ([`Runner::release`]).
//!
//! **A session is woken only when that list shows exactly "no process".**
//! Waking a session that is alive starts a copy of it. Anything else the
//! list shows, or a list that cannot be read, leaves a follow-up waiting for
//! the session's next turn end.
//!
//! **A follow-up is claimed before the wake that carries it**, and the wake's
//! prompt is the same marked text the turn-end hook would have printed, so
//! Claude Code's own record of the prompt is its receipt. Only a wake that
//! never began sends the message back to the queue, once: the command was
//! never run, or Claude Code refused the folder before anything started. A
//! wake that ran and ended with an error proves nothing of the kind, for the
//! session may have taken the prompt first; the claim stands, and the
//! session's transcript says what happened.
//!
//! **Only the user stops a session, removes one, has a message delivered
//! now, or gives an unsettled start or wake up.** The Driver's requests for these
//! are refused here, in code, and written down. Putting a task on hold and
//! taking it off are the user's too; that refusal is an error to the caller
//! and no operation, so whoever passes the Driver's requests on keeps it.
//! bot-hq makes three stops of its own, asked for by nobody, and none holds
//! the task: of a session at rest, to wake it with the message that waits
//! ([`Runner::pump`]); of a session Claude Code's service retired, to settle
//! its row before it is woken, stopped or opened ([`Runner::settle_retired`]);
//! and of the session of a task that was dropped ([`Runner::stop_dropped`]).
//! Nothing is stopped to make room for a start: a project's limit is on
//! tasks in progress, and a finished task's session that is not at work
//! holds no place ([`Runner::others_in`]).
//!
//! **A stop the user asks for holds the task first.** Nothing more is sent
//! to the session by itself from that moment, whether the session then
//! stops, does not stop, or could not be told to. Only the user takes the
//! hold off.
//!
//! **A start waits for a checkout that is clean, current, and not sat in.**
//! A new session is started from the project's native checkout, in a
//! worktree of its run's own: Claude Code is asked to make one under the
//! run's name ([`own_worktree`]), and whatever is at that place already is
//! in the way of the start. That the worktree is the run's own is written
//! down (`runs.own_worktree`) only once Claude Code's list shows the run's
//! session exactly there ([`own_worktree_seen`]).
//!
//! A session that is in the checkout itself keeps other tasks out of it:
//! until the list shows it in a place of its own, no other task is started
//! there. That holds for a session of an earlier build, which began in the
//! checkout and moved when it first wrote, and for one whose place the list
//! does not say. A start is made only from a checkout that could be brought
//! to the remote's commit. The commit the checkout then has is what the run
//! records.
//!
//! **A wake is an activation like a start.** Both happen one at a time in a
//! project, both keep to the project's limit of running sessions, and
//! neither puts a session into the checkout itself while another task's
//! session is there. A session that stopped in a worktree of its own wakes
//! there whatever the checkout holds; one that stopped in the checkout
//! itself, or whose place is not known, waits until the checkout is free.
//!
//! The limit is the project's user's to change at any moment. It is read
//! inside the project's turn, where it is decided by: whatever waited for
//! its turn decides by the limit as it is then. Lowering it stops nothing:
//! the limit is asked only when a session is to be set going.
//!
//! **A wake that was begun and is not settled is not made again.** Its
//! operation is written down before the command is run. Until that
//! operation is settled the command may still be on its way, however long
//! ago it was begun: the session is not woken again and keeps its place in
//! the project, also after a restart of the app. Only what belongs to that
//! wake settles it: its own answer, its message in the session's own
//! record ([`FollowUps::accept`] settles the wake that carried it), or the
//! user's word ([`Runner::release`]). Time does not, and neither does
//! anything the list shows: a session that is alive may have been attached
//! to by its user, and a row that is missing does not say that the command
//! can no longer arrive. Meanwhile no later message is given to the session
//! at a turn's end either: it would arrive before the one the wake carries.
//!
//! **A stop or a removal that was begun and is not settled keeps messages
//! from the session.** Its command may still be on its way too. Until it is
//! settled nothing is sent to the session by itself: it is not woken, and a
//! turn of it that ends is given no waiting message (the claim's own
//! statement sees to that). A removal that arrived late would otherwise take
//! the work of a session that had just been set going. The same holds for a
//! "deliver now" that was cut short while it was stopping the session. Such
//! an operation is settled by its own answer, or by the user's word. An
//! answer is: it was never run, it ran and exited with 0, or Claude Code
//! refused in words that are known. A command that was killed at its time
//! limit, whose end was not seen, or that ended with any other error has
//! given no answer, whatever the list shows at that moment. And while a
//! removal is not settled, no other task is put into the checkout its
//! session was in, if that is the checkout itself or cannot be told.
//!
//! **The list is given a moment to catch up.** After a start, or a wake
//! that was run, a list that shows the session with no process is not
//! believed until the list has shown it alive, or a set time has passed
//! ([`Waits::settle`]): the session keeps its place in the project, and is
//! not woken a second time. When that was is written on the run. How long
//! Claude Code's list really lags is not measured, so the set time is a
//! guess.
//!
//! **A client started for a session's terminal may wake the session.** The
//! user's view of a task is `claude attach` in a terminal
//! ([`Runner::open_view`]). Attaching to a session with no process wakes it;
//! and a session the list shows alive may have stopped by the time its new
//! client reaches it, which then wakes it too. So every opening that starts
//! a client is an activation like a start or a wake: one at a time in the
//! project, within its limit, not into a checkout another task is in, with
//! the settings file written anew, and not while a wake of the session is
//! unsettled. It is written down before its client is started, and stays
//! open until that client has ended. Only the client's own end settles it,
//! and only when the client ended by itself and without an error: it is
//! then taken to have attached and left, with nothing of it pending. (That
//! `claude attach` ends with an error whenever it could not attach is not
//! measured.) A client that was ended, that failed, or that the app went
//! away under leaves the opening not known: what it asked for may still
//! happen. Nothing the list shows settles an opening: a session
//! that is seen running may have been running already, with the client
//! still on its way. While an opening is not settled the session is not
//! woken with a message (a second wake would start a copy), keeps its place
//! in the project, and is given no second client, until the user gives the
//! opening up ([`Runner::release`]). A session that is open in a view keeps
//! its place too, for as long as the view is open: whoever types there
//! wakes it. And when a view has ended, the list is given its moment before
//! a "no process" of the session is believed again: what the client last
//! asked of the session may not show yet. Showing again a terminal whose
//! client still runs starts nothing: nothing is asked of Claude Code for it,
//! and none of a wake's checks is made. (It is written down like any view,
//! so it still needs the area's database.)
//!
//! The locks above are kept in memory by this runner: an app has one
//! `Runner`, shared by all callers.
//!
//! **Only what is the run's own is acted on.** A session is the run's by its
//! full id in Claude Code's list, with the short id the run recorded. A
//! session that merely carries the run's name is never stopped or adopted,
//! with one exception that has to exist: a start whose reply was lost is
//! found again by the name bot-hq gave it, which no other session can have.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{ensure, Context, Result};
use futures::future::BoxFuture;
use serde_json::json;
use sqlx::Row;

use crate::native::checkout::{self, Checkouts, Identity, LocalSettings, Tree};
use crate::native::claude_cli::{read_removal, read_reply, read_service, read_stop, ClaudeCli, CliReply, Ran, Reply, Service, Told};
use crate::native::db::{now, NativeDb};
use crate::native::deferred;
use crate::native::followups::{Again, Claimed, FollowUps, Route};
use crate::native::hook::{block_reason, Sender};
use crate::native::launch;
use crate::native::models::{Chosen, Models};
use crate::native::registry::{self, IdentityDoubt, Lists, Sight, Unclear};
use crate::native::report as run_report;
use crate::native::rest::{self, Standing, Word};

/// Who asked for an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    User,
    Driver,
    /// A classic session's controller, under the user's application-control
    /// grant (`app_control`, action `native`). It may ask what only the user
    /// may ask ([`Self::users_powers`]), and it is written down, and named
    /// to a task, as a Driver: never as the user. The area's own records
    /// therefore do not tell it from the project Driver of earlier builds;
    /// which controller it was is in the classic application-control audit,
    /// beside the id of what it asked for.
    Controller,
}

impl Actor {
    pub(in crate::native) fn word(self) -> &'static str {
        match self {
            Actor::User => "user",
            Actor::Driver | Actor::Controller => "driver",
        }
    }

    fn sender(self) -> Sender {
        match self {
            Actor::User => Sender::User,
            Actor::Driver | Actor::Controller => Sender::Driver,
        }
    }

    /// Whether what is the user's alone to ask (a stop, a hold, a removal,
    /// a message sent again or dropped, anybody's start request cancelled)
    /// is this one's to ask: the user, and whoever the user gave the whole
    /// application to.
    pub(in crate::native) fn users_powers(self) -> bool {
        matches!(self, Actor::User | Actor::Controller)
    }
}

/// Where the runner's files are.
#[derive(Debug, Clone)]
pub struct Places {
    /// `<data>/.local/native`: checkouts and runs live under it.
    pub native_dir: PathBuf,
    /// The bot-hq program, for the turn-end hook's command.
    pub exe: PathBuf,
    /// The turn-end hook's socket.
    pub socket: PathBuf,
}

impl Places {
    fn runs_dir(&self) -> PathBuf {
        self.native_dir.join("runs")
    }
}

/// How long the runner waits for what it has to see for itself.
#[derive(Debug, Clone, Copy)]
pub struct Waits {
    /// For a session that was told to stop to show no process.
    pub stopped: Duration,
    /// For a session that was started to appear in the list.
    pub listed: Duration,
    /// Between two looks at the list.
    pub poll: Duration,
    /// For the list to show the process of a session that was just started
    /// or woken. Until the list has shown that session alive, or this time
    /// has passed, a list that shows it with no process is not believed.
    /// How long Claude Code really takes is not measured yet; this is a
    /// guess with room.
    pub settle: Duration,
    /// For the list to show a session that was just started in its own
    /// worktree. Claude Code's list names the checkout for it at first, and
    /// the worktree a moment later (about 0.4 seconds later in three starts
    /// measured on 2.1.328). A start keeps the project's turn for this long
    /// at most: see [`Runner::until_placed`].
    pub placed: Duration,
    /// The unit of the schedules that settle a session Claude Code's service
    /// retired ([`Runner::settle_retired`]): the first wait after a try that
    /// did not settle it ([`SETTLE_STEPS`] times this between tries), and of
    /// the looks for what became of a stop whose answer is not known
    /// ([`SETTLE_LOOKS`] times this after it). A stop that cannot be run (the
    /// service is down) is not asked for again at every look.
    pub settle_again: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        Self {
            stopped: Duration::from_secs(20),
            listed: Duration::from_secs(5),
            poll: Duration::from_millis(500),
            settle: Duration::from_secs(15),
            placed: Duration::from_secs(10),
            settle_again: Duration::from_secs(60),
        }
    }
}

/// How many stops bot-hq sends by itself to settle a session Claude Code's
/// service retired, since the last one that settled it or the last that
/// Deliver now asked for (#185). Then it stops trying; Deliver now tries at
/// once, whenever it is asked.
pub const SETTLE_TRIES: usize = 7;

/// The waits between those tries, in [`Waits::settle_again`]: after the
/// first try one, after the second two, and so on; the last stands for every
/// later one.
const SETTLE_STEPS: [u32; 6] = [1, 2, 4, 8, 15, 30];

/// When bot-hq looks at Claude Code's list again for what became of a stop
/// sent to settle a retired session whose answer is not known, in
/// [`Waits::settle_again`] after that stop ended: seven looks, then none.
const SETTLE_LOOKS: [u32; 7] = [1, 2, 4, 8, 15, 30, 60];

/// What shows that bot-hq may act on a pass of the API check
/// ([`Runner::may_act_on_pass`]): the prompt of the turn end before the
/// failure, and the error row's time and id.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PassProof {
    prompt: String,
    error_at: chrono::DateTime<chrono::Utc>,
    error_uuid: Option<String>,
}

/// A pass of the API check that bot-hq acts on ([`Runner::deliver_on_pass`]).
struct Pass {
    /// What was found, as the words begin.
    said: String,
    /// The failure that was checked (`runs.failed_turn_at`).
    failed_at: String,
    /// Where the watcher read the session's record.
    record: Option<PathBuf>,
    /// What the record showed.
    proof: PassProof,
    /// The run's generation before anything was proven.
    generation: u64,
}

/// Why bot-hq does not act on a pass of the API check
/// ([`Runner::may_act_on_pass`]).
enum Hold {
    /// What waits is held back as it is for any message: its words.
    Guard(Report),
    /// What lets bot-hq stop the session is not shown: why.
    Proof(String),
}

/// What a settle stop's outcome code says of it: whether `claude stop` was
/// sent. The others were refused before it was (the row was no longer the
/// one a retirement leaves, the short id was in doubt, the program could not
/// be run): they pace the next try, and are not counted as one.
fn settle_sent(code: &str) -> bool {
    !matches!(code, "not_attempted" | "not_run" | "registry_unreadable" | "not_the_runs_own")
}

/// What is said wherever a Deliver now gives up a settle stop whose answer is
/// not known ([`Runner::deliver_now_of`]): in its answer, in the board's
/// confirmation and in the tools' help.
pub const GIVEN_UP_STOP: &str = "if it still arrives, it stops the session again";

/// A time as the words say it: `HH:MM:SS UTC`.
fn at_utc(at: chrono::DateTime<chrono::Utc>) -> String {
    at.format("%H:%M:%S UTC").to_string()
}

/// A stop sent to settle a retired session whose answer is not known, as
/// the one operation of its run that is not settled
/// ([`Runner::lone_settle_unknown`]).
#[derive(Debug, Clone)]
struct UnknownSettle {
    id: i64,
    /// Its outcome as written down (`outcome_unknown: <words>`).
    outcome: String,
    /// When its command ended: the schedule of looks is anchored there.
    ended: chrono::DateTime<chrono::Utc>,
}

/// Where the looks into an [`UnknownSettle`] stand ([`Runner::settle_look`]).
#[derive(Debug, Clone, Copy)]
struct Look {
    /// A look is due now.
    due: bool,
    /// How many of [`SETTLE_LOOKS`] are behind it, the one due now included
    /// once it is made.
    done: usize,
    /// When the last look was made, if one was.
    last: Option<chrono::DateTime<chrono::Utc>>,
}

/// What the list shows that settles an [`UnknownSettle`]
/// ([`Runner::settle_evidence`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Evidence {
    /// The session's row is the stopped row, its short id the run's own
    /// beyond doubt: it has no process now.
    Stopped,
    /// Claude Code's service is not running, with no worker in its roster,
    /// and the row is still the one a retirement leaves: the stop reached
    /// nobody, and the session can be woken as it is.
    Down,
    /// Nothing that settles it.
    Nothing,
}

/// A settle stop as [`Runner::settle_tries`] reads it: its state, outcome,
/// end, beginning, and whether Deliver now asked for it.
type SettleRow = (String, Option<String>, Option<String>, Option<String>, bool);

/// An unsettled operation as [`Runner::lone_settle_unknown`] reads it: its
/// id, kind, state, whether it settles a retired session, outcome, end and
/// beginning.
type OpenOp = (i64, String, String, bool, Option<String>, Option<String>, Option<String>);

/// The settle tries of a run that count ([`SETTLE_TRIES`]): how many were
/// sent, when the last of them (sent or not) ended, and what it came to.
#[derive(Debug, Default)]
struct SettleTries {
    sent: usize,
    last: Option<(chrono::DateTime<chrono::Utc>, String)>,
}

/// How an operation ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// It did what was asked.
    Succeeded,
    /// It did not, and left nothing half done. It can be asked for again.
    Failed,
    /// What became of it is not known. It is not repeated;
    /// [`Runner::reconcile`] looks again.
    Unknown,
    /// There was nothing to do, and nothing was written down.
    Nothing,
    /// Nothing was launched now: the start waits for room in its project,
    /// as a start request (`deferred.rs`) that is written down.
    Waiting,
}

/// What a start asks for when its project has no room for it right now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WhenBusy {
    /// It is refused, as it always was.
    #[default]
    Refuse,
    /// It waits, written down as a start request, and is launched when
    /// there is room, unless it is cancelled first ([`Runner::try_waiting`]).
    Wait,
}

/// What an operation did, for whoever asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    /// The operation's row, when one was written.
    pub op: Option<i64>,
    pub run: Option<i64>,
    pub state: State,
    /// One fixed word for the outcome.
    pub code: &'static str,
    /// The outcome in words, for the user.
    pub text: String,
}

impl Report {
    fn nothing(code: &'static str, text: impl Into<String>) -> Self {
        Self { op: None, run: None, state: State::Nothing, code, text: text.into() }
    }
}

/// What became of the user's word to send a message again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SentAgain {
    /// The old message is closed and its text waits again under `tag`, in
    /// the old message's place in line; and what became of sending it on.
    Queued { tag: String, report: Report },
    /// The run the message was for is over, so nothing was queued: nobody
    /// would send it on. Its text, for a new message to the task's session.
    RunOver { text: String },
}

/// How the view of a run stood when [`Detach::see_out`] was through with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    /// The run has no view: no terminal of it is there.
    NoView,
    /// Its client has ended: by itself and without an error, or not.
    Ended { left_by_itself: bool },
    /// Its client was asked to leave, and told to end, and has not ended.
    StillRuns,
}

/// How a run's view stood once a stop or a removal had asked for its end
/// ([`Runner::detach`]).
#[derive(Debug, PartialEq, Eq)]
enum Detached {
    /// There was none.
    NoView,
    /// Its client has ended, that is written down, and the view is given up.
    Ended,
    /// Its client has not ended. Nothing is written, nothing is given up.
    StillRuns,
    /// Its client has ended, and that could not be written down: why.
    NotWritten(String),
}

impl Detached {
    /// What an answer says beside its own words when the view's client is
    /// still there.
    fn note(&self) -> &'static str {
        match self {
            Detached::StillRuns => {
                " The client in the task's view was asked to leave, and told to end, and has not ended: the view stays open on record, and what became of its opening is written down when that client ends."
            }
            _ => "",
        }
    }
}

/// What a stop finds of a run's session in Claude Code's list.
enum ToStop {
    /// It has no process: there is nothing to tell it.
    NoProcess,
    /// It runs, under this short id, which is the run's own beyond doubt.
    Runs(String),
    /// It cannot be told to stop: the answer's code, and why.
    Cannot(&'static str, String),
}

/// What became of settling a session Claude Code's service retired: see
/// [`Runner::settle_retired`].
enum Settled {
    /// It was told to stop, and its row is the stopped row now: it has no
    /// process, as the list says.
    NoProcess,
    /// The stop reached nobody, because Claude Code's background service is
    /// not running and its roster holds no worker: no background session has
    /// a process ([`Service::DownWithNoWorkers`]). The row is as it was; the
    /// session can be woken from it on this word, and a wake starts the
    /// service again.
    ServiceDown,
    /// It was not settled: what it came to instead.
    Not(Report),
}

/// What ends a run's view for the runner, before the runner stops or removes
/// the run's session ([`Runner::set_detach`]). It is the views'
/// (`src/native/view.rs`). Both are asked while the runner holds the run's
/// task, so neither may ask anything of the runner.
pub trait Detach: Send + Sync {
    /// Make sure the client of the run's view has ended, if the run has a
    /// view, and say how that went. Nothing is given up yet.
    fn see_out(&self, task: i64, run: i64) -> BoxFuture<'_, Seen>;
    /// Let go of the run's view. Asked only once its end is written down.
    fn give_up(&self, task: i64, run: i64) -> BoxFuture<'_, ()>;
}

/// What [`Runner::open_view`] gave: the run whose session is open in the
/// caller's terminal.
#[derive(Debug)]
pub struct Viewed<T> {
    pub run: i64,
    pub terminal: T,
    /// The operation written down for it: for every opening that started a
    /// client, which may wake the session. `None` for a terminal that was
    /// there already and is shown again.
    pub op: Option<i64>,
    /// The session had no process when it was opened: its client wakes it.
    pub wakes: bool,
}

struct Task {
    id: i64,
    project: String,
    number: i64,
    status: String,
    hold: bool,
    problem: Option<String>,
}

/// What a pause came to ([`Runner::pause`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paused {
    pub project: String,
    /// Since when the project is paused, and by whom (`user`, `driver`, or
    /// either with `:all`).
    pub since: Option<String>,
    pub by: Option<String>,
    /// Whether this call wrote the pause (it was not paused before).
    pub newly: bool,
    /// Every task of the project with a run that has not ended.
    pub sessions: Vec<PausedSession>,
}

impl Paused {
    /// Whether every session of the project's tasks is seen with no
    /// process: of the native tasks of this project only, and only as this
    /// pause saw them.
    pub fn quiet(&self) -> bool {
        self.since.is_some() && self.sessions.iter().all(|session| matches!(session.outcome, "stopped" | "no_process"))
    }
}

/// One task's session at a pause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PausedSession {
    pub task: i64,
    pub number: i64,
    pub run: Option<i64>,
    /// `stopped` (told to stop and seen with no process), `no_process` (it
    /// had none), `not_confirmed` (told, or something else under way, and
    /// not seen stopped), `not_known` (the list does not tell; nothing was
    /// told to it), `not_stopped` (the stop could not be made).
    pub outcome: &'static str,
    /// Whether it is continued with a message of bot-hq's own at resume: it
    /// was working, or waiting for an answer.
    pub resumes: bool,
    pub text: String,
}

/// What a resume came to ([`Runner::resume`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resumed {
    pub project: String,
    pub resumed: bool,
    /// Why not, when it was not: `not_paused`, `paused_by_itself` (asked as
    /// part of "resume all", and it was not paused by "pause all"),
    /// `registry_unreadable`.
    pub why: Option<&'static str>,
    /// The sessions that were interrupted and get bot-hq's message.
    pub continued: Vec<Continued>,
    /// The sessions the pause marked as interrupted that could not be
    /// continued yet, with why: each is asked about again by itself.
    pub kept: Vec<KeptOwed>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptOwed {
    pub task: i64,
    pub number: i64,
    pub run: i64,
    pub why: String,
}

/// What became of a run's mark that a pause interrupted it
/// ([`Runner::continue_owed`]).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Owed {
    /// It has none.
    None,
    /// bot-hq's own message was queued for it, and the mark is cleared.
    Queued(String),
    /// It cannot be told yet: the mark stays, and why.
    Kept(String),
    /// It was not interrupted after all, or is not to be continued: cleared.
    Cleared(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Continued {
    pub task: i64,
    pub number: i64,
    pub run: i64,
    pub tag: String,
}

/// Where a project is. How many of its tasks may run at once is not kept
/// with it: see [`Runner::limit_of`].
struct Project {
    user_repo: PathBuf,
    checkout_path: PathBuf,
}

/// Whether a run's session was set going a moment ago: see [`Runner::going`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Going {
    /// It was not, or long enough ago, or the list has shown it alive since.
    No,
    Just,
    /// A time was written for it that could not be read; it now counts from this moment.
    SinceNobodyKnowsWhen,
}

/// Why a session with no process is not set going now: see
/// [`Runner::not_set_going`]. `text` is the reason alone; whoever asked adds
/// what that means for what they asked.
struct NotNow {
    code: &'static str,
    text: String,
}

/// What the list last showed of a session that was told to stop, when it
/// did not show it with no process in time: see [`Runner::until_stopped`].
/// Only a live process that is plainly seen is a sighting of one; a list
/// that cannot be read, a row that is not there and a row that cannot be
/// told say nothing either way.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Unseen {
    /// A live process: working, idle or waiting.
    Alive(Sight),
    /// The list could not be read.
    Unreadable,
    /// The list was read whole and has no row for the session.
    Missing,
    /// The list has a row, or an entry that might be its, that cannot be told.
    Unclear,
}

impl Unseen {
    /// Its code on the stop's record: a sighting of a live process is
    /// `still_running`; anything else leaves the stop `unconfirmed`.
    fn code(&self) -> &'static str {
        match self {
            Unseen::Alive(_) => "still_running",
            _ => "stop_unconfirmed",
        }
    }

    /// What was seen instead of "no process", in words.
    fn words(&self) -> String {
        match self {
            Unseen::Alive(sight) => format!("the list still shows it with a process ({})", sight.as_str()),
            Unseen::Unreadable => "its stopped state could not be confirmed: Claude Code's list of sessions could not be read".into(),
            Unseen::Missing => "its stopped state could not be confirmed: the list no longer shows the session at all".into(),
            Unseen::Unclear => "its stopped state could not be confirmed: what the list shows of the session cannot be told".into(),
        }
    }
}

/// What else of a project holds a place: see [`Runner::others_in`].
struct Others {
    running: i64,
    in_checkout: Option<i64>,
    /// Who holds the places that are counted: task number and what the
    /// list shows of its session, for saying why there is no room.
    holders: Vec<(i64, &'static str)>,
    /// The tasks counted, and taken to be in the checkout, without being
    /// seen: the list of the config folder their session is listed under
    /// could not be read (`f560e60a`). Task number and folder.
    unseen: Vec<(i64, Option<String>)>,
}

impl Others {
    /// The folder whose list could not be read, when `task` is counted without being seen.
    fn unseen_under(&self, task: i64) -> Option<Option<&str>> {
        self.unseen.iter().find(|(number, _)| *number == task).map(|(_, folder)| folder.as_deref())
    }

    /// Why each task counted without being seen is counted so, a sentence each, without a
    /// last full stop; empty when every task was seen.
    fn unseen_words(&self) -> String {
        self.unseen
            .iter()
            .map(|(task, folder)| format!("Task {task} is counted without being seen: Claude Code's list of sessions under {} could not be read", folder_words(folder.as_deref())))
            .collect::<Vec<_>>()
            .join(". ")
    }
}

#[derive(Debug, Clone)]
struct Run {
    id: i64,
    name: String,
    session: Option<String>,
    short: Option<String>,
    attached: bool,
    task_number: i64,
    /// Set just before the launch is made: a run without it never left.
    settings: Option<String>,
    /// When its session was last started or woken, until the list has shown
    /// it alive since: see [`Waits::settle`].
    set_going_at: Option<String>,
    /// The run's own worktree, once the list has shown its session there:
    /// see [`own_worktree_seen`].
    own_worktree: Option<String>,
    /// What its task is said to be now (`tasks.status`): a task marked done
    /// or dropped is finished with, and its session holds a place only
    /// while it is at work ([`Runner::others_in`]).
    task_status: String,
    /// Claude Code's word for the API error that ended the session's last
    /// turn, while its record ends so (`runs.failed_turn_error`, written by
    /// the watcher's last look that read the record to its end).
    failed_turn: Option<String>,
    /// A pause interrupted its session, and that is still to be continued
    /// (`runs.resume_owed`: 1 it was working, 2 it was waiting for an answer).
    resume_owed: i64,
    /// The config folder its session runs under (`runs.account_dir`), as the
    /// saved model row stored it; `None` for Claude Code's default folder.
    /// Every `claude` command of the run is given it, and its session is
    /// looked for in that folder's list alone ([`Lists::in_folder`]).
    account_dir: Option<String>,
    /// A Codex worker's run (`runs.runtime = 'codex'`): it has no Claude
    /// session, is in no list, and is followed through its daemon
    /// ([`crate::native::codex`]).
    codex: bool,
}

impl Run {
    /// The folder the run's commands run under, and its list is read from.
    fn folder(&self) -> Option<&str> {
        self.account_dir.as_deref()
    }

    /// Whether the run's task is finished with: marked done, or dropped.
    fn finished(&self) -> bool {
        matches!(self.task_status.as_str(), "done" | "dropped")
    }
}

/// The name bot-hq gives a run's session: which project, task and run it is,
/// and four digits no other run has.
fn name_for(project: &str, number: i64, nth: i64) -> String {
    let mut slug = String::new();
    for c in project.chars().map(|c| c.to_ascii_lowercase()) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.truncate(40);
    let slug = slug.trim_end_matches('-');
    let slug = if slug.is_empty() { "p" } else { slug };
    format!("{NAME_OPENS}{slug}-t{number}-r{nth}-{}", &uuid::Uuid::new_v4().simple().to_string()[..4])
}

/// How the name of every run's session begins. Nothing else in Claude Code's
/// list is looked at by name.
pub(crate) const NAME_OPENS: &str = "bhq-";

/// Whether two paths are one place.
pub(crate) fn same_place(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// A config folder in words (`None`: Claude Code's default folder).
fn folder_words(folder: Option<&str>) -> String {
    folder.map_or_else(|| "the default config folder".to_owned(), |folder| format!("the config folder {folder}"))
}

/// Whether a run's session is in a place of its own, and not in the
/// project's checkout itself: what the rules about the checkout ask.
///
/// A live process's listed folder takes precedence. For a verified stopped
/// row, the observed startup row, or the row a retirement leaves
/// ([`retired_row`]: no process is listed for it, and the list names the
/// checkout for every session without one), use the run's recorded worktree
/// if available. Any other ambiguous listing keeps the shared checkout
/// reserved.
fn in_a_place_of_its_own(listed: &Lists, run: &Run, sight: &Sight, checkout: &Path) -> bool {
    let Some(session) = run.session.as_deref() else { return false };
    // In the run's own folder's list; a folder that was not read keeps the checkout reserved.
    let Some(local) = listed.in_folder(run.folder()) else { return false };
    let row = registry::row_of(local, session);
    let elsewhere = row.and_then(|r| r.cwd.as_deref()).is_some_and(|cwd| !same_place(Path::new(cwd), checkout));
    if sight.is_alive() {
        return elsewhere;
    }
    let starting = local.nameless == 0 && row.is_some_and(|r| {
        r.kind.as_deref() == Some("background") && r.name.as_deref() == Some(run.name.as_str())
            && r.state.as_deref() == Some("working") && r.status.is_none() && r.waiting_for.is_none()
            && r.id.as_deref().is_some_and(|id| id.len() == 8 && session.starts_with(id))
            && r.cwd.is_some() && r.pid.is_none_or(|pid| pid > 0)
    });
    (matches!(sight, Sight::NoProcess) || starting || retired_row(listed, run, session)) && (run.own_worktree.is_some() || elsewhere)
}

/// Whether the list shows the run's session as the row Claude Code's service
/// leaves of a worker it retired ([`registry::retired`]: the session's one
/// row, by its full id, read whole), under a short id that is the run's own
/// beyond doubt ([`own_short`]: the one it recorded, carried by no other
/// row). That row is what [`Runner::settle_retired`] acts on, and nothing
/// wider. It is found by the session's id, as every row of a run is; the
/// name it carries is not asked, as it is not asked by the user's Stop.
fn retired_row(listed: &Lists, run: &Run, session: &str) -> bool {
    listed.in_folder(run.folder()).is_some_and(|list| registry::retired(list, session)) && own_short(Some(listed), run).is_ok()
}

/// Where a run's own worktree is: under the project's checkout, in the
/// folder Claude Code keeps its worktrees in, under the name of the run's
/// session ([`name_for`]), which no other run has. Claude Code makes it,
/// because the session is started with `-w <that name>`
/// ([`crate::native::claude_cli::argv_launch`]).
pub(crate) fn own_worktree(checkout: &Path, name: &str) -> PathBuf {
    checkout.join(".claude").join("worktrees").join(name)
}

/// What is in the way of a worktree that is to be made at `own`, in words;
/// `None` when nothing is there. Anything at that place is in the way, a
/// link that leads nowhere included: it is not the run's, and a session is
/// never started into something that was there before it. Not being able to
/// tell what is there is in the way too.
fn in_the_way(own: &Path) -> Option<String> {
    let found = match std::fs::symlink_metadata(own) {
        Ok(found) => found,
        Err(nothing) if nothing.kind() == std::io::ErrorKind::NotFound => return None,
        Err(failed) => return Some(format!("what is at {} cannot be told ({failed}), so no session is started into it", own.display())),
    };
    let kind = found.file_type();
    let what = if kind.is_symlink() {
        "a link"
    } else if kind.is_dir() {
        "a folder"
    } else if kind.is_file() {
        "a file"
    } else {
        "something"
    };
    Some(format!("there is {what} at {} already, where this run's own worktree would be made. It is not this run's, and no session is started into it", own.display()))
}

/// Write down that a run's worktree is its own, when `cwd`, the folder
/// Claude Code's list shows the run's session in, is exactly the place the
/// run's own worktree has ([`own_worktree`]). Returns whether it was written
/// now.
///
/// **Exactly** means: the folder the list names, with every link in its
/// path followed, is the project's real checkout followed by `.claude`,
/// `worktrees` and the run's name. A folder reached through a link at any of
/// those three is another place, whichever of the two the list names. A
/// folder that is not there is no place.
///
/// **What is written** is the path as the project's checkout and the run's
/// name give it, not the list's spelling of it.
///
/// **Once.** A run that has one keeps it, wherever its session is seen
/// later: this says which worktree was made for the run, not where the
/// session is (`runs.worktree_path` is that). A session that is never seen
/// there has none: one that Claude Code started somewhere else, or a run of
/// a build that did not ask for a worktree.
///
/// One function for the runner (a start, when the list shows the session
/// that soon) and the watcher (every look, until it is written).
pub(crate) async fn own_worktree_seen(db: &NativeDb, run: i64, checkout: &Path, name: &str, cwd: Option<&str>) -> Result<bool> {
    let Some(cwd) = cwd.filter(|cwd| !cwd.is_empty()) else {
        return Ok(false);
    };
    let (Ok(seen), Ok(real_checkout)) = (Path::new(cwd).canonicalize(), checkout.canonicalize()) else {
        return Ok(false);
    };
    if seen != own_worktree(&real_checkout, name) {
        return Ok(false);
    }
    let own = own_worktree(checkout, name);
    let written = sqlx::query("UPDATE runs SET own_worktree = ? WHERE id = ? AND own_worktree IS NULL").bind(own.to_string_lossy().as_ref()).bind(run).execute(db.pool()).await?;
    Ok(written.rows_affected() == 1)
}

/// Take the mark `read` off a run whose session the list has shown alive:
/// see [`Runner::caught_up`]. `read` is the mark as whoever looked read it
/// with the run, before reading the list; if the run carries another by
/// now, that one stays. One statement, for the runner and the watcher alike.
///
/// It settles nothing else. In particular it does not settle an opening in
/// a terminal ([`Runner::open_view`]): that the session runs does not say
/// that the opening's client arrived. The session may have been running
/// already, with the client still on its way.
pub(crate) async fn list_caught_up(db: &NativeDb, run: i64, read: &str) -> Result<()> {
    sqlx::query("UPDATE runs SET set_going_at = NULL WHERE id = ? AND set_going_at = ?").bind(run).bind(read).execute(db.pool()).await?;
    Ok(())
}

/// What a command said, short enough to show.
fn said(reply: &CliReply) -> String {
    let text = format!("{}\n{}", reply.stderr.trim(), reply.stdout.trim());
    let text = text.trim();
    let mut end = text.len().min(1000);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// Background sessions with this name in the run's own list.
fn background_named<'a>(list: &'a registry::Registry, name: &str) -> Vec<&'a registry::AgentRow> {
    registry::named(list, name).into_iter().filter(|row| row.kind.as_deref() == Some("background")).collect()
}

/// The short id to act on, or why there is none: the code and the words of
/// the refusal. It is the run's own session's, as the list shows it now and
/// as the run recorded it, and it can mean no other session: `claude stop`
/// and `claude rm` take the short id alone. One judgment
/// ([`registry::own_short_id`]) for this and for what a run is kept with
/// (`runs.identity_doubt`), so that what the planner and the Driver leave
/// out is what is refused here ([`refused_on`]).
fn own_short(listed: Option<&Lists>, run: &Run) -> Result<String, (&'static str, String)> {
    // The run's own folder's list, and no other: a short id under another folder is not this session's and cannot be reached by its commands.
    let Some(listed) = listed.and_then(|listed| listed.in_folder(run.folder())) else {
        return Err(("registry_unreadable", "Claude Code's list of sessions could not be read, so which session the run's short id names cannot be told".into()));
    };
    let Some(session) = run.session.as_deref() else {
        return Err(("registry_unreadable", "the run has no session yet, so it has no short id to act on".into()));
    };
    registry::own_short_id(listed, session, run.short.as_deref()).map_err(|doubt| {
        let code = if doubt.unreadable { "registry_unreadable" } else { "not_the_runs_own" };
        (code, format!("which session the run's short id names is in doubt: {}", doubt.words))
    })
}

/// What puts in doubt the session a command taking the run's short id alone
/// would reach, beside what `listed` shows of it ([`registry::identity_doubt`]):
/// as a look writes it down on the run, and as this asks it of a list read
/// anew. `None` for a list that could not be read (its reason says that).
fn identity_doubt_of(listed: Option<&Lists>, run: &Run, session: &str, sight: &Sight, why: Option<&Unclear>) -> Option<IdentityDoubt> {
    registry::identity_doubt(listed?.in_folder(run.folder())?, session, run.short.as_deref(), sight, why)
}

/// The remedies the runner refuses, whoever asks, on the evidence a run's
/// look records: `runs.sight`; for `unknown` its reason
/// (`runs.unknown_because`, `<code>: <words>`); and what puts in doubt the
/// session a command taking the short id alone would reach
/// (`runs.identity_doubt`, `<code>: <words>`). The planner and the task
/// tools leave these out, so that nothing is offered that would be refused on the
/// same evidence. They are named as the planner names them: `deliver_now`,
/// `stop`, `open` (a new terminal) and `remove`.
///
/// By the sight:
///
/// - Alive (`working`, `idle`, `waiting`) or `no_process`: none. What holds
///   a wake back besides (a hold, a view, the project's limit) is asked when
///   the remedy is, and said then.
/// - `gone`: Deliver now, Stop and the terminal: there is no session to
///   reach. A removal is made, and ends the run (`already_gone`): it goes by
///   no short id, and no doubt of one takes it away.
/// - `unknown`: Deliver now, Stop and the terminal, whatever the reason:
///   nothing is set going, stopped or attached on a guess. A removal too,
///   unless the reason is the session's own row (`row_unclear`): which row
///   is the session's is then beyond doubt, and the removal goes by it.
///   But for the row a retirement leaves (`session_retired`): none. Each
///   remedy settles that session first, with Claude Code's own stop
///   ([`Runner::settle_retired`]), and goes on from what the list shows
///   then.
/// - `unknown` with no reason written (no look of this build has been
///   made), and a word this build does not know: all four.
///
/// And beside it, whatever the session is seen doing, what goes by a short
/// id in doubt ([`own_short`]; a session seen alive is reported as alive
/// beside such a doubt, and one seen with no process as that):
///
/// - `short_id_in_doubt`: of a session seen alive, and of one whose row is
///   what a retirement leaves, all four (Deliver now and Stop stop it by its
///   short id, and so does what settles a retired one); of one with no
///   process, the terminal
///   and a removal (a wake goes by the full id, and a stop finds nothing to
///   stop); beside its own row that does not say, a removal too. A wake's
///   answer, which names a short id, is still read as ever: a session is
///   seen with no process only by its own row under its own short id, the
///   full id's first eight characters, and that is what the run recorded,
///   with the full id, at its start (the one place it is written). So the
///   doubts that can stand beside "no process" are an entry that cannot be
///   read and another session's row with the same short id.
/// - `attach_in_doubt`: the terminal (`claude attach` takes part of a
///   session's name as well).
/// - A word this build does not know: all four.
///
/// A terminal whose client still runs is shown again whatever any of this
/// says ([`Runner::open_view`]): only a new one is refused.
pub fn refused_on(sight: &str, unknown_because: Option<&str>, identity_doubt: Option<&str>) -> Vec<&'static str> {
    const ALL: [&str; 4] = ["deliver_now", "stop", "open", "remove"];
    fn code(kept: Option<&str>) -> Option<&str> {
        kept.and_then(|kept| kept.split(':').next())
    }
    let by_the_sight: &[&str] = match sight {
        "working" | "idle" | "waiting" | "no_process" => &[],
        "gone" => return ALL[..3].to_vec(),
        // The row a retirement leaves: each of them settles it first (`Runner::settle_retired`).
        "unknown" if code(unknown_because) == Some(registry::RETIRED) => &[],
        "unknown" if code(unknown_because) == Some("row_unclear") => &ALL[..3],
        _ => return ALL.to_vec(),
    };
    let alive = matches!(sight, "working" | "idle" | "waiting");
    // What a retirement leaves is settled by its short id, whatever is asked of it.
    let retired = sight == "unknown" && code(unknown_because) == Some(registry::RETIRED);
    let by_the_doubt: &[&str] = match code(identity_doubt) {
        None => &[],
        Some("short_id_in_doubt") if alive || retired => &ALL,
        Some("short_id_in_doubt") => &["open", "remove"],
        Some("attach_in_doubt") => &["open"],
        Some(_) => &ALL,
    };
    ALL.into_iter().filter(|remedy| by_the_sight.contains(remedy) || by_the_doubt.contains(remedy)).collect()
}

/// What a pump's answer says, in parentheses after its own words, when why
/// the message waits could not be written down: what was stored before
/// stands. The watcher reads it back, so as not to take that for words
/// another wrote.
pub(crate) const NOT_WRITTEN_DOWN: &str = "Why the message waits, or that it no longer does, could not be written down for the task's page";

/// How why a message waits for a session seen idle ends when it offers
/// Deliver now (`Runner::waits_alive`): the watcher reads it back, to ask
/// again about words that offer it beside a doubt of the short id.
pub(crate) const OR_WITH_DELIVER_NOW: &str = ", or with Deliver now";

/// What [`refused_on`] names, in words: "Deliver now, Stop and a new
/// terminal". A terminal whose client still runs is shown again whatever
/// the list shows, so only a new one is refused.
pub(crate) fn refused_words<S: AsRef<str>>(refused: &[S]) -> String {
    let words: Vec<&str> = refused
        .iter()
        .map(|remedy| match remedy.as_ref() {
            "deliver_now" => "Deliver now",
            "stop" => "Stop",
            "open" => "a new terminal",
            "remove" => "a removal",
            other => other,
        })
        .collect();
    match words.as_slice() {
        [] => String::new(),
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

pub struct Runner {
    db: NativeDb,
    claude: Arc<dyn ClaudeCli>,
    checkouts: Checkouts,
    follow_ups: FollowUps,
    places: Places,
    waits: Waits,
    setups: std::sync::Mutex<HashMap<String,(Arc<crate::core::terminal::SessionTerminal>,Instant)>>,
    tasks: std::sync::Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
    projects: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// One pause or resume of a project at a time, from its first word to
    /// its last: a resume asked while a pause is still stopping comes after
    /// it, whole.
    pauses: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// See [`Self::set_detach`].
    detach: std::sync::OnceLock<std::sync::Weak<dyn Detach>>,
    /// The Codex worker homes' daemons, for a start on a saved Codex row
    /// ([`Self::with_codex`]). Without them such a start is refused.
    codex: Option<Arc<dyn crate::native::codex::workers::Daemons>>,
    /// The copies bot-hq keeps of the runs' reports, and the one way a
    /// report is read to be shown ([`run_report::Store`]).
    reports: Arc<run_report::Store>,
    /// The app's saved model rows, as far as a start may name one
    /// ([`crate::native::models::Models`]). No rows until it is given the app's.
    models: Arc<dyn Models>,
    /// The looks for what became of a settle stop whose answer is not known
    /// ([`SETTLE_LOOKS`]), by its operation: how many of the schedule's
    /// looks are done, and when the last was made. In memory: after a
    /// restart the look that is due is made once, and none is caught up.
    settle_looks: std::sync::Mutex<HashMap<i64, (usize, chrono::DateTime<chrono::Utc>)>>,
    /// For the tests: when set, a delivery at rest says so on the first once
    /// its try is written down, and waits at the second before it asks its
    /// last question and stops anything.
    #[cfg(test)]
    after_the_journal: std::sync::Mutex<Option<(Arc<tokio::sync::Semaphore>, Arc<tokio::sync::Semaphore>)>>,
    /// For the tests: when set, a claim of a waiting start says so on the
    /// first once it is written down, and waits at the second before its
    /// launch.
    #[cfg(test)]
    after_the_claim: std::sync::Mutex<Option<(Arc<tokio::sync::Semaphore>, Arc<tokio::sync::Semaphore>)>>,
}

impl Runner {
    pub fn new(db: NativeDb, claude: Arc<dyn ClaudeCli>, checkouts: Checkouts, follow_ups: FollowUps, places: Places) -> Self {
        let reports = Arc::new(run_report::Store::new(checkout::checkouts_under(&places.native_dir), places.runs_dir()));
        Self {
            db,
            claude,
            checkouts,
            follow_ups,
            places,
            waits: Waits::default(),
            tasks: Default::default(),
            projects: Default::default(),
            pauses: Default::default(),
            setups: Default::default(),
            detach: Default::default(),
            codex: None,
            reports,
            models: Arc::new(crate::native::models::NoModels),
            settle_looks: Default::default(),
            #[cfg(test)]
            after_the_journal: Default::default(),
            #[cfg(test)]
            after_the_claim: Default::default(),
        }
    }

    /// A delivery at rest, or the settling of a retired session, has written
    /// its try down: held here when the test says so.
    #[cfg(test)]
    async fn journaled(&self) {
        let gate = self.after_the_journal.lock().unwrap().clone();
        if let Some((reached, go_on)) = gate {
            reached.add_permits(1);
            go_on.acquire().await.expect("the test's gate").forget();
        }
    }

    #[cfg(not(test))]
    async fn journaled(&self) {}

    /// Whoever ends a run's view before its session is stopped or removed.
    /// Set once, before anybody can ask for a stop or a removal. Kept
    /// weakly: the views hold the runner, not the other way round. Without
    /// it, a stop and a removal take no view to be there.
    pub fn set_detach(&self, views: std::sync::Weak<dyn Detach>) {
        let _ = self.detach.set(views);
    }

    /// The copies bot-hq keeps of the runs' reports: what a report is read
    /// through to be shown ([`run_report::Store::read`]).
    pub fn reports(&self) -> &Arc<run_report::Store> {
        &self.reports
    }

    /// Keep the report of `run` as it stands in the run's worktree now
    /// ([`run_report::Store::keep`]). Asked at a turn's end of the run, when
    /// its task is marked done or dropped, before its session is removed,
    /// and of every run once the app has come up.
    ///
    /// The place looked at is the one the run's worktree has under its
    /// project's checkout, whatever is on record of that worktree: what a
    /// removal takes away does not depend on what was written down. Never an
    /// error: what could not be done is the answer, and whoever asked
    /// decides what follows from it.
    pub async fn keep_report(&self, run: i64) -> run_report::Keep {
        use run_report::Keep;
        let not_read = |failed: sqlx::Error| Keep::Failed(format!("what is on record of run {run} could not be read ({failed})"));
        let row = sqlx::query("SELECT r.name_tag, p.checkout_path FROM runs r JOIN tasks t ON t.id = r.task_id LEFT JOIN projects_native p ON p.project = t.project WHERE r.id = ?")
            .bind(run)
            .fetch_optional(self.db.pool())
            .await;
        let (name, checkout) = match row {
            Err(failed) => return not_read(failed),
            Ok(None) => return Keep::Failed(format!("there is no run {run}")),
            Ok(Some(row)) => match (row.try_get::<String, _>("name_tag"), row.try_get::<Option<String>, _>("checkout_path")) {
                (Err(failed), _) | (_, Err(failed)) => return not_read(failed),
                (Ok(_), Ok(None)) => return Keep::Failed("the task's project has no native checkout on record, so there is no place to look at for this run's report".into()),
                (Ok(name), Ok(Some(checkout))) => (name, PathBuf::from(checkout)),
            },
        };
        let store = self.reports.clone();
        match tokio::task::spawn_blocking(move || store.keep(run, &checkout, &name)).await {
            Ok(keep) => keep,
            Err(broke) => Keep::Failed(format!("the keeping broke off ({broke})")),
        }
    }

    /// Keep the report of every run of the task, the ones that are over too:
    /// a worktree stands until its session is removed, whatever became of
    /// the run. Asked when a task is marked done or dropped. Each run with
    /// what its keeping came to; none when the task's runs could not be read
    /// (that is in the log).
    pub async fn keep_reports_of(&self, task_id: i64) -> Vec<(i64, run_report::Keep)> {
        let runs: Vec<i64> = match sqlx::query_scalar("SELECT id FROM runs WHERE task_id = ? ORDER BY id").bind(task_id).fetch_all(self.db.pool()).await {
            Ok(runs) => runs,
            Err(failed) => {
                tracing::warn!(target: "native", task = task_id, error = %failed, "the task's runs could not be read to keep their reports");
                return Vec::new();
            }
        };
        let mut kept = Vec::with_capacity(runs.len());
        for run in runs {
            kept.push((run, self.keep_report(run).await));
        }
        kept
    }

    /// What a removal's answer says of the run's report, which its worktree
    /// takes with it: what the keeping just before came to, and the copy of
    /// an earlier reading where this one left none. It opens with a space,
    /// as a sentence that follows another.
    async fn kept_note(&self, run: i64, keep: &run_report::Keep) -> String {
        use run_report::{Keep, FILE};
        let not_kept = match keep {
            Keep::Kept(text) => return format!(" bot-hq holds a copy of its {FILE} ({} bytes, read just now): task_report reads it once the worktree is gone.", text.bytes),
            Keep::NoReport => format!("bot-hq found no {FILE} in the root of its worktree to keep."),
            Keep::NotRead(report) => format!("bot-hq did not keep its {FILE}: {}.", report.why().unwrap_or_else(|| "it was not read".into())),
            Keep::Failed(why) => format!("bot-hq could not keep its {FILE}: {why}."),
        };
        let store = self.reports.clone();
        let earlier = tokio::task::spawn_blocking(move || match store.read(run, None) {
            run_report::Report::Read(text) => text.source.kept_at().map(str::to_string),
            _ => None,
        });
        match earlier.await.ok().flatten() {
            Some(at) => format!(" {not_kept} The copy it kept at {at} stays, and task_report reads it once the worktree is gone."),
            None => format!(" {not_kept}"),
        }
    }

    /// The run's session was set going just now, or may have been. Written
    /// on the run, so that a restart of the app forgets nothing.
    async fn set_going(&self, run: i64) -> Result<()> {
        sqlx::query("UPDATE runs SET set_going_at = ? WHERE id = ?").bind(now()).bind(run).execute(self.db.pool()).await?;
        Ok(())
    }

    /// The list has shown the run's session alive: it has caught up with
    /// whatever set the session going, and is believed from here on.
    ///
    /// That is all an alive session says. It does not say that a wake which
    /// was begun and not settled has arrived: the session may be running
    /// because its user attached to it, with that wake's command still on
    /// its way. So nothing is settled here.
    ///
    /// Only the mark this look read with the run is taken off: one written
    /// since belongs to a later wake.
    async fn caught_up(&self, run: &Run) -> Result<()> {
        if let Some(read) = &run.set_going_at {
            list_caught_up(&self.db, run.id, read).await?;
        }
        Ok(())
    }

    /// Whether the message a wake carried is in the session's own record:
    /// whoever reads that record has accepted it.
    async fn wake_arrived(&self, op: i64) -> Result<bool> {
        let payload: Option<String> = sqlx::query_scalar("SELECT payload FROM ops WHERE id = ?").bind(op).fetch_optional(self.db.pool()).await?.flatten();
        let tag = payload.as_deref().and_then(|payload| serde_json::from_str::<serde_json::Value>(payload).ok()).and_then(|payload| payload["tag"].as_str().map(str::to_string));
        let Some(tag) = tag else {
            return Ok(false);
        };
        let state: Option<String> = sqlx::query_scalar("SELECT state FROM follow_ups WHERE tag = ?").bind(tag).fetch_optional(self.db.pool()).await?;
        Ok(state.as_deref() == Some("accepted"))
    }

    /// Whether a wake of the run's session was begun and has not been
    /// settled. Its command may still be on its way, whatever the list shows
    /// meanwhile (no process, alive, or no row at all) and however long ago
    /// it was begun: neither time nor the list settles anything here. What
    /// does is what belongs to that wake: its own answer (when it is still
    /// awaited), its message in the session's own record (settled when the
    /// message is accepted, and here for one that was written over since),
    /// or the user's word ([`Self::release`]).
    async fn wake_unsettled(&self, run: i64) -> Result<bool> {
        let open: Vec<i64> = sqlx::query_scalar("SELECT id FROM ops WHERE run_id = ? AND kind = 'resume' AND state IN ('running', 'unknown') ORDER BY id").bind(run).fetch_all(self.db.pool()).await?;
        let mut unsettled = false;
        for op in open {
            if self.wake_arrived(op).await? {
                self.finish(op, Some(run), State::Succeeded, "woke", "its message is in the session's own record").await?;
            } else {
                unsettled = true;
            }
        }
        Ok(unsettled)
    }

    /// A stop, a removal or a "deliver now" of the run's session that was
    /// begun and is not settled, other than `within` (the caller's own
    /// operation): which of the three. Its command may still be on its way.
    /// Until it is settled nothing is sent to the session by itself: it is
    /// not woken, and [`FollowUps::claim`] gives a turn's end no message. A
    /// removal that arrived late would take the work of a session that had
    /// been set going meanwhile. It is settled by its own answer (a refusal
    /// included), or by the user's word ([`Self::release`]).
    async fn lifecycle_unsettled(&self, run: i64, within: Option<i64>) -> Result<Option<&'static str>> {
        let kind: Option<String> = sqlx::query_scalar(
            "SELECT kind FROM ops WHERE run_id = ?1 AND kind IN ('stop', 'remove', 'deliver_now') AND state IN ('running', 'unknown') AND (?2 IS NULL OR id != ?2) ORDER BY id LIMIT 1",
        )
        .bind(run)
        .bind(within)
        .fetch_optional(self.db.pool())
        .await?;
        Ok(kind.map(|kind| match kind.as_str() {
            "remove" => "a removal",
            "stop" => "a stop",
            _ => "a \"deliver now\"",
        }))
    }

    /// The words for a stop whose command's own answer is not known.
    fn stop_not_known(short: &str, stopped: &CliReply) -> String {
        let how = match stopped.ran {
            Ran::TimedOut => "it did not answer in time".to_string(),
            Ran::Finished { code: None } => "its end was not seen".to_string(),
            _ => format!("it ended with an error ({})", said(stopped).lines().next().unwrap_or("it said nothing")),
        };
        format!("whether session {short} was told to stop is not known: {how}. The stop may still arrive. The session is not woken, and nothing is sent to it, until this is settled or you give it up.")
    }

    fn not_settled(what: &str) -> String {
        format!("{what} of this session was begun and is not settled: it may still be on its way. Nothing is sent to the session until it is settled, or until you give it up")
    }

    /// Whether the run's session was set going so recently, and has not been
    /// seen alive since, that the list may not show its process yet.
    ///
    /// A time that is written and cannot be read is not "no time": when the
    /// session was set going is then not known, so it is taken to be now,
    /// and written down as now. The doubt lasts its full time, and ends.
    async fn going(&self, run: &Run) -> Result<Going> {
        let Some(at) = run.set_going_at.as_deref() else {
            return Ok(Going::No);
        };
        let Ok(at) = chrono::DateTime::parse_from_rfc3339(at) else {
            self.set_going(run.id).await?;
            return Ok(Going::SinceNobodyKnowsWhen);
        };
        // A time ahead of the clock (the clock was set back) is as good as now.
        let just = chrono::Utc::now().signed_duration_since(at).to_std().map_or(true, |since| since < self.waits.settle);
        Ok(if just { Going::Just } else { Going::No })
    }

    /// The area's database, as this runner writes it.
    pub(crate) fn db(&self) -> &NativeDb {
        &self.db
    }

    pub fn with_waits(mut self, waits: Waits) -> Self {
        self.waits = waits;
        self
    }

    /// With the Codex worker homes' daemons, for a start on a saved Codex row.
    pub fn with_codex(mut self, workers: Arc<dyn crate::native::codex::workers::Daemons>) -> Self {
        self.codex = Some(workers);
        self
    }

    /// The Codex worker homes' daemons, when the runner has them.
    pub fn codex(&self) -> Option<&Arc<dyn crate::native::codex::workers::Daemons>> {
        self.codex.as_ref()
    }

    /// With the app's saved model rows, for a start that names one.
    pub fn with_models(mut self, models: Arc<dyn Models>) -> Self {
        self.models = models;
        self
    }

    /// Wait to be the one operation on `task_id`.
    async fn one_at_a_time(&self, task_id: i64) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self.tasks.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).entry(task_id).or_default().clone();
        lock.lock_owned().await
    }

    /// Wait to be the one start or wake in `project`, from the look at what
    /// else runs there to the session's showing in the list.
    pub(crate) async fn one_activation_in(&self, project: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self.projects.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).entry(project.to_string()).or_default().clone();
        lock.lock_owned().await
    }

    /// Wait to be the one pause or resume of `project`. Taken before any
    /// task and before the project's turn, by nothing else.
    async fn one_pause_of(&self, project: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = self.pauses.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).entry(project.to_string()).or_default().clone();
        lock.lock_owned().await
    }

    pub(crate) fn setup_live(&self, project:&str) -> bool {
        let mut setups=self.setups.lock().unwrap_or_else(|p|p.into_inner());
        setups.retain(|_,(term,_)|!term.is_dead());
        setups.contains_key(project)
    }

    /// Called while holding the project's activation lock. An existing
    /// session whose location is unknown may still occupy the checkout.
    pub(crate) async fn check_setup_location(&self, project: &str) -> Result<()> {
        if self.live_runs_in(project).await?.is_empty() { return Ok(()); }
        let record = self.project(project).await?.context("project unavailable")?;
        let listed = self.listed_for(project, &[]).await.context("cannot confirm whether the shared checkout is free")?;
        let others = self.others_in(project, &record, &listed, None).await?;
        if let Some(task) = others.in_checkout {
            if let Some(folder) = others.unseen_under(task) {
                anyhow::bail!(
                    "Task {task} may be using the shared checkout: Claude Code's list of sessions under {} could not be read, so it is not known where its session is. \
                     Open setup once that list can be read and shows it elsewhere.",
                    folder_words(folder)
                );
            }
            anyhow::bail!("Task {task} may be using the shared checkout. Close its session there before opening setup.");
        }
        Ok(())
    }

    /// The caller has checked the failed operation against the task's current trust prompt.
    pub(crate) async fn setup_account(&self, failure: Option<i64>, model_id: Option<&str>) -> Result<Option<String>> {
        if let Some(op) = failure {
            anyhow::ensure!(model_id.is_none(), "a failed start already identifies its config folder");
            let folder: Option<String> = sqlx::query_scalar("SELECT json_extract(payload, '$.chosen.account_dir') FROM ops WHERE id = ?")
                .bind(op).fetch_one(self.db.pool()).await?;
            crate::native::models::validate_account_folder(folder.as_deref()).map_err(|(code, why)| anyhow::anyhow!("{code}: {why}"))?;
            return Ok(folder);
        }
        let selection = crate::native::claude_cli::TaskSelection { model_id: model_id.map(str::to_owned), ..Default::default() };
        let chosen = Chosen::resolve(self.models.as_ref(), &selection).await.map_err(|(code, why)| anyhow::anyhow!("{code}: {why}"))?;
        // A Codex row's folder is a worker home, never a Claude Code config folder to set up.
        anyhow::ensure!(chosen.runtime.is_none(), "model_codex: a Codex row has no Claude Code checkout setup");
        Ok(chosen.account_dir)
    }

    /// [`Chosen::resolve`] for a start: a Codex row is refused as it always
    /// was unless this runner has the worker homes' daemons to start it with.
    async fn resolve_for_start(&self, selection: &crate::native::claude_cli::TaskSelection) -> Result<Chosen, crate::native::models::Refusal> {
        let chosen = Chosen::resolve(self.models.as_ref(), selection).await?;
        if chosen.runtime.as_deref() == Some("codex") && self.codex.is_none() {
            let label = chosen.label.as_deref().unwrap_or("the row");
            return Err(("model_codex", format!("`{label}` uses Codex. Native tasks currently require a Claude Code model row.")));
        }
        Ok(chosen)
    }

    pub(crate) fn remember_setup(&self, project:&str, term:Arc<crate::core::terminal::SessionTerminal>) {
        self.setups.lock().unwrap_or_else(|p|p.into_inner()).insert(project.into(),(term,Instant::now()));
    }

    pub(crate) fn setup_ping(&self, project:&str, terminal:u64) -> bool {
        let mut setups=self.setups.lock().unwrap_or_else(|p|p.into_inner());
        let Some((term,last))=setups.get_mut(project) else {return false};
        if term.id()!=terminal || term.is_dead(){return false}
        *last=Instant::now();
        true
    }

    pub(crate) fn forget_setup(&self, project:&str, terminal:u64) {
        let mut setups=self.setups.lock().unwrap_or_else(|p|p.into_inner());
        if setups.get(project).is_some_and(|(t,_)|t.id()==terminal && t.is_dead()) {
            setups.remove(project);
        }
    }

    pub(crate) fn expire_setup(&self, project:&str, terminal:u64) {
        if let Some((term,last))=self.setups.lock().unwrap_or_else(|p|p.into_inner()).get(project) {
            if term.id()==terminal && last.elapsed() >= Duration::from_secs(30) && !term.is_dead(){term.kill();}
        }
    }

    pub(crate) fn close_setups(&self) {
        for (term,_) in self.setups.lock().unwrap_or_else(|p|p.into_inner()).values() {
            if !term.is_dead(){term.kill();}
        }
    }

    /// Claude Code's list of sessions under the one config folder `folder`
    /// (`None`: the default folder), or `None` when it cannot be read: what a
    /// run's own operations read. A run's session is listed under its own
    /// folder and under no other ([`Lists::in_folder`]), so another folder's
    /// list is no evidence about it; and one that is slow to answer takes
    /// none of the time a stop, a start or a placing is given to show
    /// ([`Waits`]).
    async fn listed_in(&self, folder: Option<&str>) -> Option<Lists> {
        let lists = Lists::of(self.claude.as_ref(), [folder.map(str::to_owned)]).await;
        lists.complete().then_some(lists)
    }

    /// The lists a look at the room of `project` reads: the folder of every
    /// run of the project that has not ended (its room is counted across
    /// folders), and `also` (the folder a start would launch under, the
    /// folder of the run that would be woken). A folder that no run of the
    /// project uses tells nothing of its room, and is not read.
    ///
    /// A folder whose list cannot be read is kept as one
    /// ([`Lists::in_folder`]), and stops only what depends on it
    /// (`f560e60a`): each run under it holds its place in the project, and
    /// is taken to be in the checkout ([`Self::others_in`]); nothing is
    /// launched or woken under it, for what it would make could not be seen
    /// there. And what the others show is read again once it is given up on
    /// ([`Lists::of_fresh`]): nothing is woken, or let into the project's
    /// room, on what they showed before.
    async fn listed_for(&self, project: &str, also: &[Option<&str>]) -> Result<Lists> {
        // A Codex run's folder is its worker home: never read as a Claude Code folder.
        let folders: Vec<Option<String>> = sqlx::query_scalar("SELECT DISTINCT r.account_dir FROM runs r JOIN tasks t ON t.id = r.task_id WHERE t.project = ? AND r.ended_at IS NULL AND r.runtime = 'claude_code' ORDER BY r.account_dir")
            .bind(project)
            .fetch_all(self.db.pool())
            .await?;
        Ok(Lists::of_fresh(self.claude.as_ref(), folders.into_iter().chain(also.iter().map(|folder| folder.map(str::to_owned)))).await)
    }

    async fn task(&self, task_id: i64) -> Result<Task> {
        let row = sqlx::query("SELECT id, project, number, status, hold, problem FROM tasks WHERE id = ?")
            .bind(task_id)
            .fetch_optional(self.db.pool())
            .await?
            .with_context(|| format!("there is no task {task_id}"))?;
        Ok(Task {
            id: row.try_get("id")?,
            project: row.try_get("project")?,
            number: row.try_get("number")?,
            status: row.try_get("status")?,
            hold: row.try_get::<i64, _>("hold")? != 0,
            problem: row.try_get("problem")?,
        })
    }

    /// Since when the project is paused, if it is (`projects_native.paused_at`).
    /// Asked by whatever would set a session going or hand it a message,
    /// inside the project's turn ([`Self::one_activation_in`]).
    async fn paused(&self, project: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar::<_, Option<String>>("SELECT paused_at FROM projects_native WHERE project = ?").bind(project).fetch_optional(self.db.pool()).await?.flatten())
    }

    async fn project(&self, project: &str) -> Result<Option<Project>> {
        let row = sqlx::query("SELECT user_repo, checkout_path FROM projects_native WHERE project = ?").bind(project).fetch_optional(self.db.pool()).await?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(Project {
            user_repo: PathBuf::from(row.try_get::<String, _>("user_repo")?),
            checkout_path: PathBuf::from(row.try_get::<String, _>("checkout_path")?),
        }))
    }

    /// How many of the project's tasks may run at once, as it is set now.
    ///
    /// Its user can change it at any moment ([`crate::native::area::Native::set_max_running`]),
    /// so it is read where it is decided by and nowhere earlier: inside the
    /// project's turn ([`Self::one_activation_in`]). A start or a wake that
    /// waited for its turn decides by the limit as it is when the turn comes.
    async fn limit_of(&self, project: &str) -> Result<i64> {
        let limit = sqlx::query_scalar("SELECT max_running FROM projects_native WHERE project = ?").bind(project).fetch_optional(self.db.pool()).await?;
        limit.with_context(|| format!("the project `{project}` is not known"))
    }

    fn run_of(row: &sqlx::sqlite::SqliteRow) -> Result<Run> {
        Ok(Run {
            id: row.try_get("id")?,
            name: row.try_get("name_tag")?,
            session: row.try_get("claude_session_id")?,
            short: row.try_get("short_id")?,
            attached: row.try_get::<i64, _>("attached")? != 0,
            task_number: row.try_get("number")?,
            settings: row.try_get("launch_settings_path")?,
            set_going_at: row.try_get("set_going_at")?,
            own_worktree: row.try_get("own_worktree")?,
            task_status: row.try_get("task_status")?,
            failed_turn: row.try_get::<Option<String>, _>("failed_turn_at")?.map(|_| row.try_get::<Option<String>, _>("failed_turn_error").ok().flatten().unwrap_or_else(|| "unknown".into())),
            resume_owed: row.try_get("resume_owed")?,
            account_dir: row.try_get("account_dir")?,
            codex: row.try_get::<String, _>("runtime")? == "codex",
        })
    }

    const RUNS: &'static str = "SELECT r.id, r.name_tag, r.claude_session_id, r.short_id, r.attached, r.launch_settings_path, r.set_going_at, r.own_worktree, r.failed_turn_at, r.failed_turn_error, r.resume_owed, r.account_dir, r.runtime, t.number, t.status AS task_status \
        FROM runs r JOIN tasks t ON t.id = r.task_id";

    /// The task's run that has not ended, if it has one.
    async fn live_run(&self, task_id: i64) -> Result<Option<Run>> {
        let sql = format!("{} WHERE r.task_id = ? AND r.ended_at IS NULL ORDER BY r.id DESC LIMIT 1", Self::RUNS);
        sqlx::query(&sql).bind(task_id).fetch_optional(self.db.pool()).await?.as_ref().map(Self::run_of).transpose()
    }

    /// Every run of the project that has not ended.
    async fn live_runs_in(&self, project: &str) -> Result<Vec<Run>> {
        let sql = format!("{} WHERE t.project = ? AND r.ended_at IS NULL ORDER BY r.id", Self::RUNS);
        sqlx::query(&sql).bind(project).fetch_all(self.db.pool()).await?.iter().map(Self::run_of).collect()
    }

    /// What else of the project holds a place right now, as the list shows
    /// it: how many sessions other than `except`'s count against the
    /// project's limit, and the task, if any, whose session is in the
    /// checkout itself.
    ///
    /// **The limit is on tasks in progress.** A session counts when its
    /// task is not finished with (not marked done or dropped), whatever the
    /// session is doing; and a finished task's session counts only while it
    /// is at work: working or waiting for a person, about to be set going
    /// by bot-hq itself (a wake that is not settled, a start or wake made a
    /// moment ago), or in a state the list does not tell. A finished task's
    /// session that is idle, asleep, or retired by Claude Code's service
    /// holds no place, with its terminal open or not, unless a wake or an
    /// opening that is not settled may still launch its worker (asked of a
    /// retired row as of a stopped one): the limit is on what
    /// bot-hq starts and wakes, and a session its user types into counts
    /// from the next look on, while it works. (It is counted again by the
    /// wake that would set it going: a wake asks the same of the others.)
    ///
    /// A session with no process, or gone from the list, holds no place;
    /// but one with a wake that is not settled, one that was set going a
    /// moment ago, one that is open in a view (whoever types there wakes
    /// it), or one an opening may still wake, holds its place whatever the
    /// list shows. Of a finished task's sleeping session only what may
    /// still launch its worker does: a wake or a start of bot-hq's own, and
    /// an opening in a terminal that is not settled, through to its end
    /// (EYES-2 `229653ae`); a view that is merely on record as open does
    /// not. One whose state or place cannot be told counts as running, and
    /// as in the checkout: but the row a retirement leaves is told
    /// ([`retired_row`]), and such a session is where its run recorded it.
    /// And one that is not counted still keeps others out of the checkout it
    /// was in while a removal of it is not settled.
    async fn others_in(&self, name: &str, project: &Project, listed: &Lists, except: Option<i64>) -> Result<Others> {
        let mut others = Others { running: 0, in_checkout: None, holders: Vec::new(), unseen: Vec::new() };
        for other in self.live_runs_in(name).await? {
            if Some(other.id) == except {
                continue;
            }
            if other.codex {
                // A Codex run is in no list and never in the checkout: it is in a worktree bot-hq
                // made for it. It holds its place while its task is not finished with, and a
                // finished task's run holds it until it is proven at rest (one rule for both
                // runtimes: what may still be at work counts).
                let at_rest: bool = sqlx::query_scalar(
                    "SELECT rested_at IS NOT NULL AND cleanup_doubt IS NULL AND dispatch_state IN ('none', 'accepted') FROM codex_runs WHERE run_id = ?",
                )
                .bind(other.id)
                .fetch_optional(self.db.pool())
                .await?
                .unwrap_or(false);
                if !other.finished() || !at_rest {
                    others.running += 1;
                    others.holders.push((other.task_number, if at_rest { "idle" } else { "working" }));
                }
                continue;
            }
            // Each run's session in that run's own folder's list: a project's room is counted across folders.
            let sight = other.session.as_deref().map_or(Sight::Unknown, |session| registry::sight_in(Some(listed), other.folder(), session));
            if sight.is_alive() {
                self.caught_up(&other).await?;
            }
            // No process, or no row at all: no place is held, unless something may still set the
            // session going. A wake that is not settled may still arrive; a missing row does not
            // say it cannot. And a start or a wake that answered a moment ago may not show yet.
            let asleep = matches!(sight, Sight::Gone | Sight::NoProcess);
            // The row a retirement leaves is asked the same as a sleeping one: with Claude Code's
            // service not running such a session is woken, and its terminal opened, from that very
            // row, and the row stays as it is until the worker shows (EYES-2 `928a02fb`).
            let retired = sight == Sight::Unknown && other.session.as_deref().is_some_and(|session| retired_row(listed, &other, session));
            // What may still set a sleeping session going: bot-hq's own wake or start; an opening
            // in a terminal that is not settled (its client may still launch the worker); and a
            // view that is on record as open, with no such opening.
            let (set_going_by_us, opening, viewed) = if asleep || retired {
                (self.wake_unsettled(other.id).await? || self.going(&other).await? != Going::No, self.attach_unsettled(other.id).await?, other.attached)
            } else {
                (false, false, false)
            };
            let holds_no_place = asleep && !set_going_by_us && !opening && !viewed;
            // In a place of its own only when the list says where it is, and that is not the checkout.
            let in_a_place_of_its_own = in_a_place_of_its_own(listed, &other, &sight, &project.checkout_path);
            if holds_no_place {
                // It is not counted. But a removal of it that is not settled
                // may still reach the place it was in, and what a removal
                // takes away there is not known: if that place is the
                // checkout itself, or cannot be told, nobody else is put
                // there meanwhile.
                if !in_a_place_of_its_own && self.removal_unsettled(other.id).await? {
                    others.in_checkout.get_or_insert(other.task_number);
                }
                continue;
            }
            // A finished task's session counts only while it is at work, or may be.
            let counted = !other.finished()
                || match &sight {
                    Sight::Working | Sight::Waiting(_) => true,
                    Sight::Idle => false,
                    // Asleep, or retired: only what may still launch its worker holds its place,
                    // through to its end, whichever of the two its row spells. A view on record
                    // with no opening under way launches nothing. Any other row that does not say
                    // counts.
                    Sight::Unknown => !retired || set_going_by_us || opening,
                    Sight::NoProcess | Sight::Gone => set_going_by_us || opening,
                };
            if counted {
                others.running += 1;
                others.holders.push((other.task_number, sight.as_str()));
            }
            if !in_a_place_of_its_own {
                others.in_checkout.get_or_insert(other.task_number);
            }
            // Counted, and in the checkout, for its folder's list could not be read: said so, with that folder.
            if listed.in_folder(other.folder()).is_none() {
                others.unseen.push((other.task_number, other.folder().map(str::to_owned)));
            }
        }
        Ok(others)
    }

    /// Whether an opening of the run's session in a terminal
    /// ([`Self::open_view`]) was begun and is not settled: its client still
    /// runs, or what became of it is not known. That client may still wake
    /// the session, or the request of a client that is gone may still be
    /// served. Until it is settled the session is not woken by a message (a
    /// second wake would start a copy), keeps its place in the project, and
    /// is given no second client. It is settled by its own client's end,
    /// when that client left by itself ([`Self::close_view`]), or by the
    /// user's word ([`Self::release`]). By nothing the list shows, and not
    /// by another opening.
    /// What keeps a session from being woken, or settled to be, while
    /// something begun for it may still set it going: an opening or a wake
    /// that is not settled, or a start or wake made a moment ago. The same
    /// guards as [`Self::settle_retired`] (EYES aa3e7da9): asked too before a
    /// wake on the word that the service is down, and before Deliver now
    /// gives up a settle stop. Its code and words.
    async fn wake_held_back(&self, run: &Run) -> Result<Option<(&'static str, &'static str)>> {
        if self.attach_unsettled(run.id).await? {
            return Ok(Some(("operation_unsettled", "an opening of this session in a terminal is not settled: its client may still wake the session")));
        }
        if self.wake_unsettled(run.id).await? {
            return Ok(Some(("wake_unsettled", "an earlier wake of this session was begun and is not settled: it may still be on its way")));
        }
        if self.going(run).await? != Going::No {
            return Ok(Some(("just_set_going", "the session was started or woken a moment ago, and Claude Code's list may not show its process yet")));
        }
        Ok(None)
    }

    async fn attach_unsettled(&self, run: i64) -> Result<bool> {
        let open: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ops WHERE run_id = ? AND kind = 'attach' AND state IN ('running', 'unknown')").bind(run).fetch_one(self.db.pool()).await?;
        Ok(open > 0)
    }

    /// What became of an opening is not known: its client could not be
    /// given its terminal, or went with the app. Written only over an
    /// opening that is still written down as under way, in the one statement
    /// that looks: what is settled, or given up, stays as it is.
    async fn attach_not_known<'e>(within: impl sqlx::SqliteExecutor<'e>, op: i64, text: &str) -> Result<()> {
        sqlx::query("UPDATE ops SET state = 'unknown', outcome = ?, finished_at = ? WHERE id = ? AND kind = 'attach' AND state = 'running'")
            .bind(format!("outcome_unknown: {text}"))
            .bind(now())
            .bind(op)
            .execute(within)
            .await?;
        Ok(())
    }

    /// Whether a removal of the run's session was begun and is not settled.
    async fn removal_unsettled(&self, run: i64) -> Result<bool> {
        let open: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ops WHERE run_id = ? AND kind = 'remove' AND state IN ('running', 'unknown')").bind(run).fetch_one(self.db.pool()).await?;
        Ok(open > 0)
    }

    /// The run is over. Written as one change with what that means for its
    /// messages ([`FollowUps::run_ended_within`]): the watcher reads no
    /// record of a run that is over, so a message that had left for it
    /// would be looked for by nobody, and count as on its way for good.
    /// Asked only where the end is beyond doubt: never for a removal that
    /// was refused, or whose answer is not known.
    async fn end_run(&self, run: i64) -> Result<()> {
        let mut ending = self.db.begin_writing().await?;
        sqlx::query("UPDATE runs SET ended_at = ? WHERE id = ? AND ended_at IS NULL").bind(now()).bind(run).execute(&mut *ending).await?;
        FollowUps::run_ended_within(&mut ending, run).await?;
        ending.commit().await?;
        Ok(())
    }

    /// Write an operation down as under way, before anything is run for it.
    async fn begin(&self, task_id: i64, run: Option<i64>, kind: &str, by: &str, payload: serde_json::Value) -> Result<i64> {
        let done = sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (?, ?, ?, ?, ?, 'running', ?)")
            .bind(task_id)
            .bind(run)
            .bind(kind)
            .bind(by)
            .bind(payload.to_string())
            .bind(now())
            .execute(self.db.pool())
            .await
            .with_context(|| format!("writing down the {kind} of task {task_id}"))?;
        Ok(done.last_insert_rowid())
    }

    /// Write down how an operation ended.
    async fn finish(&self, op: i64, run: Option<i64>, state: State, code: &'static str, text: impl Into<String>) -> Result<Report> {
        let text = text.into();
        let word = match state {
            State::Succeeded => "succeeded",
            State::Failed => "failed",
            State::Unknown | State::Nothing | State::Waiting => "unknown",
        };
        sqlx::query("UPDATE ops SET state = ?, outcome = ?, finished_at = ?, run_id = COALESCE(?, run_id) WHERE id = ?")
            .bind(word)
            .bind(format!("{code}: {text}"))
            .bind(now())
            .bind(run)
            .bind(op)
            .execute(self.db.pool())
            .await?;
        Ok(Report { op: Some(op), run, state, code, text })
    }

    /// Make the project known: its native checkout is made if it is not
    /// there, and where the user's own checkout is is kept.
    ///
    /// `rule_when_new` is what the project's tasks are told about git, and
    /// only a project that is new here takes it: it goes in with the row, in
    /// the one statement that makes it. A project that is known keeps what
    /// it has, a rule or none, whoever else is making it known at the same
    /// moment.
    pub async fn register(&self, project: &str, user_repo: &Path, rule_when_new: Option<&str>) -> Result<()> {
        let dest = checkout::dest_under(&self.places.native_dir, project)?;
        let made = self.checkouts.ensure(user_repo, &dest).await?;
        // The clone commits as the repository does, from its first task on (feedback #188).
        self.checkouts.mirror_identity(user_repo, &made.path).await?;
        sqlx::query(
            "INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, git_rule, created_at) VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT (project) DO UPDATE SET user_repo = excluded.user_repo, checkout_path = excluded.checkout_path, remote_url = excluded.remote_url",
        )
        .bind(project)
        .bind(user_repo.to_string_lossy().as_ref())
        .bind(made.path.to_string_lossy().as_ref())
        .bind(&made.remote_url)
        .bind(rule_when_new)
        .bind(now())
        .execute(self.db.pool())
        .await?;
        Ok(())
    }

    /// Start a session for the task, with `prompt` as its brief.
    pub async fn start(&self, task_id: i64, prompt: &str, by: Actor) -> Result<Report> {
        self.start_selected(task_id,prompt,by,Default::default(),None).await
    }

    pub async fn start_selected(&self, task_id:i64, prompt:&str, by:Actor, selection:crate::native::claude_cli::TaskSelection, expected_failure:Option<i64>)->Result<Report> {
        self.start_when(task_id, prompt, by, selection, expected_failure, WhenBusy::Refuse).await
    }

    /// [`Self::start_selected`], saying what is to become of a start that
    /// finds no room in its project. With [`WhenBusy::Wait`], and only for
    /// a lack of room (`deferred::ROOM`), the start is written down as a
    /// request that waits, in the one change that writes down why it was
    /// refused now. Every other refusal is as it was. A task that has a
    /// request open already gets that request's word, and nothing new.
    pub async fn start_when(&self, task_id:i64, prompt:&str, by:Actor, selection:crate::native::claude_cli::TaskSelection, expected_failure:Option<i64>, when_busy: WhenBusy)->Result<Report> {
        let mut left_over = None;
        self.start_inner(task_id, prompt, by, selection, expected_failure, when_busy, &mut left_over).await
    }

    /// [`Self::start_when`], with what is left of the view of the task's last
    /// run ([`Self::end_last_view`]). That view is ended only by a start that
    /// is about to launch, inside its turns: a start that waits for room, or
    /// is refused, leaves it as it is.
    pub async fn start_when_viewed(&self, task_id:i64, prompt:&str, by:Actor, selection:crate::native::claude_cli::TaskSelection, expected_failure:Option<i64>, when_busy: WhenBusy)->Result<(Report, Option<String>)> {
        let mut left_over = None;
        let report = self.start_inner(task_id, prompt, by, selection, expected_failure, when_busy, &mut left_over).await?;
        Ok((report, left_over))
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_inner(&self, task_id:i64, prompt:&str, by:Actor, mut selection:crate::native::claude_cli::TaskSelection, expected_failure:Option<i64>, when_busy: WhenBusy, left_over: &mut Option<String>)->Result<Report> {
        let _one = self.one_at_a_time(task_id).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        let task = self.task(task_id).await?;
        if when_busy == WhenBusy::Wait {
            if let Some((id, state)) = deferred::open_of(self.db.pool(), task_id).await? {
                let text = format!("task {} has start request {id} already ({state}); nothing new was asked for", task.number);
                return Ok(Report { op: None, run: None, state: State::Waiting, code: "already_waiting", text });
            }
        }
        let mut trusted_folder = None;
        if selection == Default::default() || expected_failure.is_some() {
            let previous: Option<(i64, String, Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT id, state, outcome, payload FROM ops WHERE task_id = ? AND kind = 'start' ORDER BY id DESC LIMIT 1"
            ).bind(task_id).fetch_optional(self.db.pool()).await?;
            let blocked = previous.filter(|(_, state, outcome, _)| state == "failed" && outcome.as_deref().is_some_and(|reason| reason.starts_with("needs_trust:")));
            if expected_failure.is_some() && blocked.as_ref().map(|row| row.0) != expected_failure {
                return Ok(Report { op: None, run: None, state: State::Failed, code: "start_changed", text: "This task has had another start attempt. Refresh its status before retrying.".into() });
            }
            if let Some((_, _, _, payload)) = blocked {
                let payload: serde_json::Value = serde_json::from_str(payload.as_deref().unwrap_or("{}"))?;
                if let Some(saved) = payload.get("selection") {
                    selection = serde_json::from_value(saved.clone())?;
                }
                // Older starts always launched under the default folder.
                trusted_folder = Some(payload.pointer("/chosen/account_dir").and_then(|dir| dir.as_str()).map(str::to_owned));
            }
        }
        let chosen = self.resolve_for_start(&selection).await.and_then(|chosen| {
            if trusted_folder.as_ref().is_some_and(|trusted| trusted != &chosen.account_dir) {
                Err(("account_changed", "The saved row now uses another config folder. The trust prompt was for the original folder. Ask for a new start with model_id to use the current folder.".to_owned()))
            } else {
                Ok(chosen)
            }
        });
        crate::native::asked::still().await?;
        let chosen = match chosen {
            Err(("selection_unreadable", why)) => return Err(anyhow::anyhow!(why)),
            Ok(chosen) => chosen,
            Err((code, text)) => {
                let op = self.begin(task_id, None, "start", by.word(), json!({"selection": selection})).await?;
                return self.finish(op, None, State::Failed, code, text).await;
            }
        };
        let refusal = if let Some(problem) = &task.problem {
            Some(("task_problem", problem.clone()))
        } else if !matches!(task.status.as_str(), "agreed" | "running") {
            Some(("not_agreed", format!("task {} is `{}`; a task is started once it is agreed", task.number, task.status)))
        } else if prompt.trim().is_empty() {
            Some(("no_brief", "a session cannot be started with nothing to do".into()))
        } else { None };
        if let Some((code, text)) = refusal {
            let op = self.begin(task_id, None, "start", by.word(), json!({"selection":selection, "chosen":chosen})).await?;
            return self.finish(op, None, State::Failed, code, text).await;
        }
        let _activating = self.one_activation_in(&task.project).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        // Asked inside the project's turn: a pause that came while this start waited for its turn
        // is seen here, and a pause that comes now waits for this start to show before it stops
        // what runs ([`Self::pause`]).
        if let Some(since) = self.paused(&task.project).await? {
            let text = format!("The project is paused (since {since}): nothing is started in it until it is resumed");
            if when_busy == WhenBusy::Wait && self.live_run(task_id).await?.is_none() {
                if let Some(project) = self.project(&task.project).await? {
                    return self.defer(None, &task, &project, by, &selection, &chosen, "project_paused", &text).await;
                }
            }
            return Ok(Report::nothing("project_paused", text));
        }
        if self.setup_live(&task.project) {
            let text = "Checkout setup is open in this project. Finish or close setup before starting a task.";
            if when_busy == WhenBusy::Wait && self.live_run(task_id).await?.is_none() {
                if let Some(project) = self.project(&task.project).await? {
                    return self.defer(None, &task, &project, by, &selection, &chosen, "checkout_setup_open", text).await;
                }
            }
            return Ok(Report::nothing("checkout_setup_open", text));
        }
        let op = self.begin(task_id, None, "start", by.word(), json!({"selection":selection, "chosen":chosen})).await?;
        if let Some(run) = self.live_run(task_id).await? {
            let text = format!("task {} already has a run that has not ended ({})", task.number, run.name);
            return self.finish(op, Some(run.id), State::Failed, "already_started", text).await;
        }
        let Some(project) = self.project(&task.project).await? else {
            return self.finish(op, None, State::Failed, "no_project", format!("the project `{}` has no native checkout yet", task.project)).await;
        };
        // Fair: a start that may wait goes behind the starts that already wait in the project. A held
        // task's start cannot wait (`defer`), so it is not put behind them: it starts if there is
        // room, as it did before starts could wait, and is refused for room otherwise.
        if when_busy == WhenBusy::Wait && !task.hold {
            let before = deferred::waiting_before(self.db.pool(), &task.project, task_id).await?;
            if before > 0 {
                let text = format!("{before} earlier start request(s) of `{}` wait for room", task.project);
                return self.defer(Some(op), &task, &project, by, &selection, &chosen, "queued_behind", &text).await;
            }
        }

        // From the look at the checkout to the new session's listing, one activation in the project at a time.

        // A Codex worker's run is in no Claude list: its own folder is not read. The project's
        // other runs still are, for room.
        let codex = chosen.runtime.as_deref() == Some("codex");
        // The project's folders, and the one the start launches under: its session is to be seen there.
        let launch_folder = [chosen.account_dir.as_deref()];
        let listed = self.listed_for(&task.project, if codex { &[] } else { &launch_folder }).await?;
        // Launched only under a folder whose list was read: the session it makes is listed there and nowhere else.
        if !codex && listed.in_folder(chosen.account_dir.as_deref()).is_none() {
            let text = format!(
                "Claude Code's list of sessions under {} cannot be read, so the session a start would make there could not be seen. Nothing was launched",
                folder_words(chosen.account_dir.as_deref())
            );
            return self.finish(op, None, State::Failed, "registry_unreadable", text).await;
        }
        if let Some((code, text)) = self.no_room(&task.project, &project, &listed).await? {
            if when_busy == WhenBusy::Wait {
                return self.defer(Some(op), &task, &project, by, &selection, &chosen, code, &text).await;
            }
            return self.finish(op, None, State::Failed, code, text).await;
        }
        // About to launch: only now is what is left of the last run's view ended.
        match self.end_last_view_held(task_id).await {
            Ok(left) => *left_over = left,
            Err(failed) => return self.finish(op, None, State::Failed, "view_not_ended", format!("{failed:#}")).await,
        }
        if codex {
            return self.launch_codex(op, &task, &project, chosen, prompt).await;
        }
        self.launch_from(op, &task, &project, chosen, prompt, by).await
    }

    /// [`Self::launch_from`] for a Codex worker: the run is reserved with its
    /// Codex row, given a worktree of its own made from the task's base,
    /// its worker home's daemon is attested for that worktree, its thread is
    /// started and checked, and the brief is sent as the thread's first
    /// turn. Each step is written down before the next is asked; an answer
    /// that is lost leaves the start `unknown`, never succeeded or failed.
    async fn launch_codex(&self, op: i64, task: &Task, project: &Project, chosen: Chosen, prompt: &str) -> Result<Report> {
        use crate::native::codex::runs::{Dispatched, Started};
        let task_id = task.id;
        let Some(workers) = self.codex.clone() else {
            return self.finish(op, None, State::Failed, "codex_unavailable", "this build has no Codex worker daemons to start a run with").await;
        };
        let Some(home) = chosen.account_dir.clone().map(PathBuf::from) else {
            return self.finish(op, None, State::Failed, "codex_no_home", "a Codex row names no worker home").await;
        };
        let Some(model) = chosen.model.clone() else {
            return self.finish(op, None, State::Failed, "codex_no_model", "a Codex row names no model").await;
        };
        let checkout = match self.checkouts.ensure(&project.user_repo, &project.checkout_path).await {
            Ok(checkout) => checkout,
            Err(failed) => return self.finish(op, None, State::Failed, "checkout_failed", format!("{failed:#}")).await,
        };
        let (base, local_main) = match self.checkouts.task_base(&project.user_repo, &checkout.path).await {
            Ok(base) => base,
            Err(failed) => return self.finish(op, None, State::Failed, "checkout_failed", format!("{failed:#}")).await,
        };
        if let Tree::Left { why } = &base.tree {
            return self.finish(op, None, State::Failed, "checkout_not_current", why.clone()).await;
        }
        if let Err(failed) = self.checkouts.mirror_identity(&project.user_repo, &checkout.path).await {
            return self.finish(op, None, State::Failed, "identity_failed", format!("{failed:#}")).await;
        }
        let root = checkout::run_worktrees_under(&self.places.native_dir);

        // The run, its Codex row and the operation's link to it are one change.
        let mut reserving = self.db.begin_writing().await?;
        let now_idea: bool = sqlx::query_scalar("SELECT status = 'idea' FROM tasks WHERE id = ?").bind(task_id).fetch_one(&mut *reserving).await?;
        if now_idea {
            drop(reserving);
            let text = format!("task {} went back to an idea while its start waited; a task is started once it is agreed", task.number);
            return self.finish(op, None, State::Failed, "not_agreed", text).await;
        }
        let nth: i64 = sqlx::query_scalar("SELECT COUNT(*) + 1 FROM runs WHERE task_id = ?").bind(task_id).fetch_one(&mut *reserving).await?;
        let name = name_for(&task.project, task.number, nth);
        let dest = match checkout::run_worktree_under(&self.places.native_dir, &task.project, &name) {
            Ok(dest) => dest,
            Err(failed) => {
                drop(reserving);
                return self.finish(op, None, State::Failed, "worktree_failed", format!("{failed:#}")).await;
            }
        };
        let run = sqlx::query(
            "INSERT INTO runs (task_id, name_tag, base_commit, started_at, recovered_to, account_dir, model_row, model_label, model_asked, effort_asked, worktree_path, runtime)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'codex')",
        )
        .bind(task_id)
        .bind(&name)
        .bind(&base.head)
        .bind(now())
        .bind(&chosen.account_dir)
        .bind(&chosen.row)
        .bind(&chosen.label)
        .bind(&chosen.model)
        .bind(&chosen.effort)
        .bind(dest.to_string_lossy().as_ref())
        .execute(&mut *reserving)
        .await?
        .last_insert_rowid();
        crate::native::codex::runs::record(&mut reserving, run, &home, None, None).await?;
        sqlx::query("UPDATE ops SET run_id = ?, payload = json_set(payload, '$.name', ?) WHERE id = ?").bind(run).bind(&name).bind(op).execute(&mut *reserving).await?;
        sqlx::query("UPDATE start_requests SET state = 'settled', outcome = 'superseded', outcome_text = ?, ended_at = ? WHERE task_id = ? AND state = 'pending'")
            .bind(format!("already_started: start operation {op} reserved run {name} for the task"))
            .bind(now())
            .bind(task_id)
            .execute(&mut *reserving)
            .await?;
        reserving.commit().await?;

        let branch = format!("bhq/{name}");
        if let Err(failed) = self.checkouts.add_run_worktree(&checkout.path, &root, &dest, &branch, &base.head).await {
            self.end_run(run).await?;
            return self.finish(op, Some(run), State::Failed, "worktree_failed", format!("{failed:#}")).await;
        }
        let worktree = match dest.canonicalize() {
            Ok(worktree) => worktree,
            Err(failed) => {
                self.end_run(run).await?;
                return self.finish(op, Some(run), State::Failed, "worktree_failed", format!("{failed:#}")).await;
            }
        };
        let conn = match workers.ready(&home, &worktree).await {
            Ok(conn) => conn,
            Err((code, text)) => {
                // Nothing was started: the worktree bot-hq made goes again (never forced; the branch stays).
                let _ = self.checkouts.remove_run_worktree(&checkout.path, &root, &dest, &branch, None).await;
                self.end_run(run).await?;
                return self.finish(op, Some(run), State::Failed, code, text).await;
            }
        };
        let (cli, server) = conn.versions();
        sqlx::query("UPDATE codex_runs SET cli_version = ?, server_version = ? WHERE run_id = ?").bind(&cli).bind(&server).bind(run).execute(self.db.pool()).await?;
        let generation = || conn.generation_now();
        let worker = crate::native::codex::runs::Worker { db: &self.db, call: conn.call(), generation: &generation, fences: workers.fences() };
        let thread = match worker.start_thread(run, &worktree, &model).await? {
            Started::Thread(thread) => thread,
            Started::Failed { code, text } => {
                self.end_run(run).await?;
                return self.finish(op, Some(run), State::Failed, code, text).await;
            }
            Started::Uncertain { text } => {
                // No turn was sent: nothing of the task is at work. The run ends; the doubt stays on it.
                self.end_run(run).await?;
                return self.finish(op, Some(run), State::Unknown, "thread_uncertain", text).await;
            }
        };
        let brief = if local_main {
            format!("{prompt}\n\nLocal-only task base: committed local main at {}. Keep all commits local. Do not push, publish a branch or open a pull request. This overrides any publication instruction above.", base.head)
        } else {
            prompt.to_string()
        };
        sqlx::query("UPDATE runs SET set_going_at = ? WHERE id = ?").bind(now()).bind(run).execute(self.db.pool()).await?;
        match worker.dispatch(run, &thread, &format!("brief-{name}"), &brief, chosen.effort.as_deref()).await? {
            Dispatched::Accepted { .. } => Ok(self.settle_codex_start(run).await?.unwrap_or(Report { op: Some(op), run: Some(run), state: State::Succeeded, code: "started", text: format!("run {name} started") })),
            Dispatched::Refused { code, text } => {
                self.end_run(run).await?;
                self.finish(op, Some(run), State::Failed, code, text).await
            }
            Dispatched::Uncertain { text } => self.finish(op, Some(run), State::Unknown, "dispatch_uncertain", text).await,
        }
    }

    /// Whether the project has no room for one more session now, as the
    /// list shows it: its limit is reached, or another task's session is in
    /// the checkout itself. Asked inside the project's turn.
    async fn no_room(&self, name: &str, project: &Project, listed: &Lists) -> Result<Option<(&'static str, String)>> {
        let others = self.others_in(name, project, listed, None).await?;
        let limit = self.limit_of(name).await?;
        if others.running >= limit {
            // Which sessions hold the places, as the list shows them: the session of a task in
            // progress holds its place as long as its process lives, idle or not. Nothing stops it.
            let holders = others.holders.iter().map(|(number, sight)| format!("task {number} ({sight})")).collect::<Vec<_>>().join(", ");
            let mut text = format!("{} tasks of `{name}` are running; its limit is {limit}. Holding places: {holders}", others.running);
            if others.holders.iter().any(|(_, sight)| *sight == "idle") {
                text.push_str(". A task that is not marked done or dropped holds its place while its session lives, idle or not");
            }
            if !others.unseen.is_empty() {
                text.push_str(". ");
                text.push_str(&others.unseen_words());
            }
            return Ok(Some(("at_capacity", text)));
        }
        if let Some(number) = others.in_checkout {
            let text = match others.unseen_under(number) {
                Some(folder) => format!(
                    "task {number} may be in the project's checkout itself: Claude Code's list of sessions under {} could not be read, so it is not known where its session is; \
                     another task is started once that list can be read and shows it elsewhere",
                    folder_words(folder)
                ),
                None => format!("task {number} is still in the project's checkout itself, not in a worktree of its own; another task is started once it has moved, or stopped"),
            };
            return Ok(Some(("checkout_in_use", text)));
        }
        Ok(None)
    }

    /// A start that may wait and found no room: written down as a pending
    /// request, in one change with the refusal of its operation (when one
    /// was written), so that neither is there without the other. Nothing is
    /// launched.
    #[allow(clippy::too_many_arguments)]
    async fn defer(&self, op: Option<i64>, task: &Task, project: &Project, by: Actor, selection: &crate::native::claude_cli::TaskSelection, chosen: &Chosen, code: &'static str, text: &str) -> Result<Report> {
        // A hold is the user's brake on what bot-hq does by itself: a start
        // that would be launched later, by itself, is not taken while it holds.
        if task.hold {
            let text = format!("{text}. Task {} is on hold, so its start does not wait for room: take the hold off and start it again.", task.number);
            return match op {
                Some(op) => self.finish(op, None, State::Failed, code, text).await,
                None => Ok(Report::nothing(code, text)),
            };
        }
        let mut requested = json!(selection);
        if selection.model_id.is_some() {
            requested["chosen"] = json!(chosen);
        }
        let mut writing = self.db.begin_writing().await?;
        let made = sqlx::query(
            "INSERT OR IGNORE INTO start_requests (project, task_id, requested_by, selection, checkout_path, request_op, state, waits_because, wait_text, next_check_at, created_at)
             VALUES (?, ?, ?, ?, ?, ?, 'pending', ?, ?, ?, ?)",
        )
        .bind(&task.project)
        .bind(task.id)
        .bind(by.word())
        .bind(requested.to_string())
        .bind(project.checkout_path.to_string_lossy().as_ref())
        .bind(op)
        .bind(code)
        .bind(text)
        .bind(deferred::at(deferred::FIRST_PAUSE))
        .bind(now())
        .execute(&mut *writing)
        .await?;
        let (id, state) = deferred::open_of(&mut *writing, task.id).await?.context("the start request was neither made nor found")?;
        if let Some(op) = op {
            // Refused now, and on record as such: the history says which request waits instead.
            let said = if made.rows_affected() == 0 { format!("{code}: {text}. Start request {id} was open already.") } else { format!("{code}: {text}. The start waits for room as start request {id}.") };
            sqlx::query("UPDATE ops SET state = 'failed', outcome = ?, finished_at = ? WHERE id = ?").bind(said).bind(now()).bind(op).execute(&mut *writing).await?;
        }
        writing.commit().await?;
        if made.rows_affected() == 0 {
            let text = format!("task {} has start request {id} already ({state}); nothing new was asked for", task.number);
            return Ok(Report { op, run: None, state: State::Waiting, code: "already_waiting", text });
        }
        if code == "queued_behind" {
            // The line may have room by now: its first request is looked at without waiting for its pace.
            deferred::nudge(&self.db, &task.project).await?;
        }
        let text = format!("{text}. Nothing was launched: the start waits for room as start request {id}, and is launched when the project has room, unless it is cancelled first.");
        Ok(Report { op, run: None, state: State::Waiting, code: "waiting_for_room", text })
    }

    /// Try a request that waits for room, when its turn has come: everything
    /// a start checks is checked again, now, inside the task's turn and the
    /// project's; and only then is it claimed, in one change with its start
    /// operation, before anything is launched. `brief` reads the task's
    /// brief as it is at that moment, once it is known that there is room.
    ///
    /// A request that no longer waits, or that is not the project's first,
    /// is left alone. One whose task, run, hold, project or checkout is no
    /// longer what a start needs is settled without a claim. One that still
    /// finds no room waits on, paced. A claim is spent once: it is never
    /// made again for the same request, whatever its launch comes to.
    ///
    /// **Nothing is stopped to make room.** A project's limit is on tasks in
    /// progress ([`Self::others_in`]): a finished task's session that is
    /// idle, asleep or retired holds no place, so every place that is held
    /// belongs to a task that is not finished with, or to a session at
    /// work. A start that finds no room waits until one of those ends, is
    /// marked done, or is dropped.
    pub(crate) async fn try_waiting<B, BF>(&self, request: i64, brief: B) -> Result<deferred::Tried>
    where
        B: FnOnce(i64) -> BF,
        BF: std::future::Future<Output = Result<crate::native::tasks::AtLaunch>>,
    {
        use deferred::Tried;
        let Some(first) = deferred::waiting(self.db.pool(), request).await? else {
            return Ok(Tried::Nothing);
        };
        let _one = self.one_at_a_time(first.task).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        // Read again once the task is this try's own: a cancel or a claim may have come first.
        let Some(asked) = deferred::waiting(self.db.pool(), request).await?.filter(|asked| asked.state == "pending") else {
            return Ok(Tried::Nothing);
        };
        let _activating = self.one_activation_in(&asked.project).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        let first_in_line: bool = sqlx::query_scalar(&format!("SELECT NOT EXISTS (SELECT 1 FROM start_requests o WHERE o.project = ? AND {} AND o.id < ?)", deferred::IN_LINE))
            .bind(&asked.project)
            .bind(asked.id)
            .fetch_one(self.db.pool())
            .await?;
        if !first_in_line {
            return Ok(Tried::Nothing);
        }
        if let Some((code, text)) = self.stale(&asked).await? {
            return self.settle_stale(request, code, &text).await;
        }
        let Some(selection) = asked.selection.clone() else {
            return self.settle_stale(request, "selection_unreadable", "the model and effort it asked for cannot be read, so it cannot be launched as it was asked").await;
        };
        let (task, project) = (self.task(asked.task).await?, self.project(&asked.project).await?.context("the project went away")?);
        let waits = |code: &'static str, text: String, fault: bool| async move {
            deferred::still_waits(&self.db, request, code, &text, fault).await?;
            Ok::<_, anyhow::Error>(Tried::Waits { code: code.to_string(), faulted: fault })
        };
        if let Some(since) = self.paused(&asked.project).await? {
            return waits("project_paused", format!("the project is paused (since {since}); the start waits until it is resumed"), false).await;
        }
        if self.setup_live(&asked.project) {
            return waits("checkout_setup_open", "Checkout setup is open in this project".into(), false).await;
        }
        // The folder the start was asked under (`None`: the default folder, as for every request
        // before saved models), read with the project's: its session is to be seen there.
        let own = asked.chosen.as_ref().and_then(|chosen| chosen.account_dir.clone());
        // A Codex worker's start is in no Claude list: its folder is not read.
        let codex_asked = asked.chosen.as_ref().and_then(|chosen| chosen.runtime.clone());
        let own_folder = [own.as_deref()];
        let listed = self.listed_for(&asked.project, if codex_asked.is_some() { &[] } else { &own_folder }).await?;
        if codex_asked.is_none() && listed.in_folder(own.as_deref()).is_none() {
            let text = format!("Claude Code's list of sessions under {} cannot be read, so the session the start would make there could not be seen", folder_words(own.as_deref()));
            return waits("registry_unreadable", text, true).await;
        }
        // No room, by the limit or by the checkout: the start waits, and is looked at again in time.
        // Nothing is stopped for it: a finished task's session that is not at work holds no place
        // ([`Self::others_in`]), so every place that is held is held by a task in progress.
        if let Some((code, text)) = self.no_room(&asked.project, &project, &listed).await? {
            return waits(code, text, false).await;
        }
        let chosen = match self.resolve_for_start(&selection).await {
            Ok(chosen) => chosen,
            Err(("model_catalog_unreadable", text)) => return waits("model_catalog_unreadable", text, true).await,
            Err((code, text)) => return self.settle_stale(request, code, &text).await,
        };
        if chosen.runtime != codex_asked {
            return self.settle_stale(request, "model_changed", "The saved model row now uses another runtime. Ask for a new start to use it.").await;
        }
        // Launched only under the folder whose list was read for it.
        if chosen.account_dir != own {
            return self.settle_stale(request, "account_changed", "The saved model row now uses another config folder. Ask for a new start to use it.").await;
        }
        if let Some(original) = &asked.chosen {
            if chosen.model != original.model {
                return self.settle_stale(request, "model_changed", "The saved model row now requests a different model. Ask for a new start to use it.").await;
            }
        }
        let prompt = match self.brief_for(request, task.id, brief).await? {
            Ok(prompt) => prompt,
            Err(tried) => return Ok(tried),
        };
        // The claim: its start operation and the request's new state in one change, which asks
        // once more, in its own statement, everything that may have changed outside the task's
        // turn (a cancel, a status, a hold, a run, the line). All of it lands, or none of it.
        let mut claiming = self.db.begin_writing().await?;
        let op = sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (?, NULL, 'start', ?, ?, 'running', ?)")
            .bind(task.id)
            .bind(asked.by.word())
            .bind(json!({"selection": selection, "chosen": chosen, "request": asked.id}).to_string())
            .bind(now())
            .execute(&mut *claiming)
            .await?
            .last_insert_rowid();
        let claimed = sqlx::query(&format!(
            "UPDATE start_requests SET state = 'claimed', claim_op = ?1, claimed_at = ?2, waits_because = NULL, wait_text = NULL
              WHERE id = ?3 AND state = 'pending' AND project = ?4 AND checkout_path = ?6
                AND NOT EXISTS (SELECT 1 FROM start_requests o WHERE o.project = ?4 AND {} AND o.id < ?3)
                AND EXISTS (SELECT 1 FROM tasks t WHERE t.id = ?5 AND t.project = ?4 AND t.status IN ('agreed','running') AND t.hold = 0 AND t.problem IS NULL)
                AND EXISTS (SELECT 1 FROM projects_native p WHERE p.project = ?4 AND p.checkout_path = ?6)
                AND NOT EXISTS (SELECT 1 FROM runs r WHERE r.task_id = ?5 AND r.ended_at IS NULL)",
            deferred::IN_LINE
        ))
        .bind(op)
        .bind(now())
        .bind(asked.id)
        .bind(&asked.project)
        .bind(task.id)
        .bind(&asked.checkout_path)
        .execute(&mut *claiming)
        .await?;
        if claimed.rows_affected() != 1 {
            // Nothing of it is kept: no operation, no claim. Something changed between the checks
            // and the claim; the next look, on the request's own pace, says what.
            drop(claiming);
            deferred::still_waits(&self.db, request, "rechecking", "something it needs changed as it was about to be claimed; it is looked at again", false).await?;
            return Ok(Tried::Nothing);
        }
        claiming.commit().await?;
        #[cfg(test)]
        self.claimed_gate().await;
        let launching = async {
            if chosen.runtime.as_deref() == Some("codex") {
                self.launch_codex(op, &task, &project, chosen, &prompt).await
            } else {
                self.launch_from(op, &task, &project, chosen, &prompt, asked.by).await
            }
        };
        let launched = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(launching))
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the launch of start request {} broke off", asked.id)));
        match launched {
            Ok(report) => Ok(Tried::Launched(report)),
            Err(failed) => {
                // The launch broke off in bot-hq. Its operation is settled now from its own
                // evidence, as `reconcile` would after a restart, so that the claim follows it
                // and does not stay claimed until then. Nothing is launched again.
                if let Err(also) = self.cut_short(op).await {
                    tracing::warn!(op, "a claimed start that broke off could not be settled: {also:#}");
                }
                Err(failed)
            }
        }
    }

    /// The brief a waiting request is launched with, read from its task's
    /// file now. `Err` is what the try comes to instead: a brief that cannot
    /// be launched from settles the request (`stale`); files or a brief that
    /// cannot be read are a look that could not be made, and it waits.
    async fn brief_for<B, BF>(&self, request: i64, task: i64, brief: B) -> Result<Result<String, deferred::Tried>>
    where
        B: FnOnce(i64) -> BF,
        BF: std::future::Future<Output = Result<crate::native::tasks::AtLaunch>>,
    {
        use crate::native::tasks::AtLaunch;
        use deferred::Tried;
        let fault = |code: &'static str, text: String| async move {
            deferred::still_waits(&self.db, request, code, &text, true).await?;
            Ok::<_, anyhow::Error>(Err(Tried::Waits { code: code.to_string(), faulted: true }))
        };
        match brief(task).await {
            Ok(AtLaunch::Brief(prompt)) if !prompt.trim().is_empty() => Ok(Ok(prompt)),
            Ok(AtLaunch::Brief(_)) => Ok(Err(self.settle_stale(request, "no_brief", "a session cannot be started with nothing to do").await?)),
            Ok(AtLaunch::Refused("task_files_unread", text)) => fault("task_files_unread", text).await,
            Ok(AtLaunch::Refused(code, text)) => Ok(Err(self.settle_stale(request, code, &text).await?)),
            Err(failed) => fault("brief_unread", format!("{failed:#}")).await,
        }
    }

    /// Settle a start operation whose own launch broke off in bot-hq (an
    /// error, not an answer), by what is on record of it, as [`Self::reconcile`]
    /// does for one the app went away under: no run reserved, or a run with
    /// no launch written, never left (failed); a run with its session
    /// recorded started; anything else may have left (unknown, never
    /// repeated). Asked while the task is the caller's.
    async fn cut_short(&self, op: i64) -> Result<()> {
        let row: Option<(Option<i64>, String)> = sqlx::query_as("SELECT run_id, state FROM ops WHERE id = ?").bind(op).fetch_optional(self.db.pool()).await?;
        let Some((run_id, _)) = row.filter(|(_, state)| state == "running") else {
            return Ok(());
        };
        let run = match run_id {
            Some(run_id) => sqlx::query(&format!("{} WHERE r.id = ?", Self::RUNS)).bind(run_id).fetch_optional(self.db.pool()).await?.as_ref().map(Self::run_of).transpose()?,
            None => None,
        };
        match run {
            None => self.finish(op, None, State::Failed, "not_started", "the start broke off in bot-hq before its run was written down").await?,
            Some(run) if run.session.is_some() => self.finish(op, Some(run.id), State::Succeeded, "started", "the session was recorded").await?,
            Some(run) if run.settings.is_none() => {
                self.end_run(run.id).await?;
                self.finish(op, Some(run.id), State::Failed, "not_started", "the start broke off in bot-hq before its launch was made").await?
            }
            Some(run) => self.finish(op, Some(run.id), State::Unknown, "outcome_unknown", "the start broke off in bot-hq after its launch may have been made: it is looked for by its name, and not made again").await?,
        };
        Ok(())
    }

    /// A waiting request is over, with no claim: the task got a run
    /// otherwise (`superseded`), or something else it needs changed (`stale`).
    async fn settle_stale(&self, request: i64, code: &'static str, text: &str) -> Result<deferred::Tried> {
        let outcome = if code == "already_started" { "superseded" } else { "stale" };
        let settled = deferred::settle_pending(&self.db, request, outcome, &format!("{code}: {text}")).await?;
        Ok(if settled { deferred::Tried::Settled { outcome, code: code.to_string() } } else { deferred::Tried::Nothing })
    }

    /// Held here in the tests, once a claim is written down and before its
    /// launch: see `after_the_claim`.
    #[cfg(test)]
    async fn claimed_gate(&self) {
        let gate = self.after_the_claim.lock().unwrap().clone();
        if let Some((reached, go_on)) = gate {
            reached.add_permits(1);
            go_on.acquire().await.expect("the test's gate").forget();
        }
    }

    /// Why a waiting request can no longer be started as it was asked, if
    /// it cannot: its task, its project, its checkout, or the task's
    /// status, hold or run changed. Asked inside the task's turn.
    async fn stale(&self, asked: &deferred::Waiting) -> Result<Option<(&'static str, String)>> {
        // Only a row that is not there means no task: a read that failed is a look that could not be made.
        let there: Option<i64> = sqlx::query_scalar("SELECT id FROM tasks WHERE id = ?").bind(asked.task).fetch_optional(self.db.pool()).await?;
        if there.is_none() {
            return Ok(Some(("no_task", format!("there is no task {} any more", asked.task))));
        }
        let task = self.task(asked.task).await?;
        if task.project != asked.project {
            return Ok(Some(("project_changed", format!("task {} is of `{}` now, not of `{}`", task.number, task.project, asked.project))));
        }
        if let Some(problem) = &task.problem {
            return Ok(Some(("task_problem", problem.clone())));
        }
        if !matches!(task.status.as_str(), "agreed" | "running") {
            return Ok(Some(("not_agreed", format!("task {} is `{}` now; a task is started once it is agreed", task.number, task.status))));
        }
        if task.hold {
            return Ok(Some(("on_hold", format!("task {} was put on hold while its start waited", task.number))));
        }
        if let Some(run) = self.live_run(task.id).await? {
            return Ok(Some(("already_started", format!("task {} has a run that has not ended ({})", task.number, run.name))));
        }
        let Some(project) = self.project(&asked.project).await? else {
            return Ok(Some(("no_project", format!("the project `{}` has no native checkout any more", asked.project))));
        };
        if project.checkout_path.to_string_lossy() != asked.checkout_path {
            let text = format!("the project's checkout is {} now, not {} as when the start was asked for", project.checkout_path.display(), asked.checkout_path);
            return Ok(Some(("checkout_changed", text)));
        }
        Ok(None)
    }

    /// The launch of a start whose operation is written down, inside the
    /// task's turn and the project's, once there is room: from the checkout
    /// to the session's place in its own worktree.
    async fn launch_from(&self, op: i64, task: &Task, project: &Project, chosen: Chosen, prompt: &str, by: Actor) -> Result<Report> {
        let task_id = task.id;
        let checkout = match self.checkouts.ensure(&project.user_repo, &project.checkout_path).await {
            Ok(checkout) => checkout,
            Err(failed) => return self.finish(op, None, State::Failed, "checkout_failed", format!("{failed:#}")).await,
        };
        let (base, local_main) = match self.checkouts.task_base(&project.user_repo, &checkout.path).await {
            Ok(base) => base,
            Err(failed) => return self.finish(op, None, State::Failed, "checkout_failed", format!("{failed:#}")).await,
        };
        // Any reason for the tree being left as it was is a reason not to start from it.
        if let Tree::Left { why } = &base.tree {
            return self.finish(op, None, State::Failed, "checkout_not_current", why.clone()).await;
        }
        // The clone is given the identity the user's checkout commits with now; who git says a
        // commit there is by at this moment is said with the start (feedback #188).
        let identity = match self.checkouts.mirror_identity(&project.user_repo, &checkout.path).await {
            Ok(identity) => identity,
            Err(failed) => return self.finish(op, None, State::Failed, "identity_failed", format!("{failed:#}")).await,
        };
        let local = match checkout::local_settings(&project.user_repo) {
            LocalSettings::None => None,
            LocalSettings::Some(settings) => Some(settings),
            LocalSettings::Broken(why) => return self.finish(op, None, State::Failed, "local_settings_broken", why).await,
        };

        // The run is written down before anything is started, so that a
        // start whose reply is lost can be found again by its name. The run
        // and its operation's link to it are one change: neither without
        // the other.
        let mut reserving = self.db.begin_writing().await?;
        // Whether the task went back to an idea since its status was read above, asked in the one change
        // that reserves the run: either that mark comes first and is seen here, or this run does and the
        // mark sees it (`Tasks::set_status`). Only the idea: every other status goes on as before.
        let now_idea: bool = sqlx::query_scalar("SELECT status = 'idea' FROM tasks WHERE id = ?").bind(task_id).fetch_one(&mut *reserving).await?;
        if now_idea {
            // Nothing was written in it: dropping it rolls it back.
            drop(reserving);
            let text = format!("task {} went back to an idea while its start waited; a task is started once it is agreed", task.number);
            return self.finish(op, None, State::Failed, "not_agreed", text).await;
        }
        let nth: i64 = sqlx::query_scalar("SELECT COUNT(*) + 1 FROM runs WHERE task_id = ?").bind(task_id).fetch_one(&mut *reserving).await?;
        let name = name_for(&task.project, task.number, nth);
        // With its cursor over its session's record from its first moment: every turn end of
        // the run is later, and is judged against what its hooks report
        // ([`FollowUps::judge_turn_ends`]).
        let run = sqlx::query("INSERT INTO runs (task_id, name_tag, base_commit, started_at, recovered_to, account_dir, model_row, model_label, model_asked, effort_asked) VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7, ?8, ?9)")
            .bind(task_id)
            .bind(&name)
            .bind(&base.head)
            .bind(now())
            .bind(&chosen.account_dir)
            .bind(&chosen.row)
            .bind(&chosen.label)
            .bind(&chosen.model)
            .bind(&chosen.effort)
            .execute(&mut *reserving)
            .await?
            .last_insert_rowid();
        sqlx::query("UPDATE ops SET run_id = ?, payload = json_set(payload, '$.name', ?) WHERE id = ?")
            .bind(run).bind(&name).bind(op).execute(&mut *reserving).await?;
        // A request of the task's that still waits is superseded by this run, in the change that
        // reserves it: it is never launched for the task later. (A claimed request, this start's
        // own, is not pending and is left alone.)
        sqlx::query("UPDATE start_requests SET state = 'settled', outcome = 'superseded', outcome_text = ?, ended_at = ? WHERE task_id = ? AND state = 'pending'")
            .bind(format!("already_started: start operation {op} reserved run {name} for the task"))
            .bind(now())
            .bind(task_id)
            .execute(&mut *reserving)
            .await?;
        reserving.commit().await?;
        // The session is started in a worktree of the run's own, which Claude
        // Code makes under the run's name. Whatever is at that place already
        // is not the run's: nothing is started into it.
        if let Some(what) = in_the_way(&own_worktree(&checkout.path, &name)) {
            self.end_run(run).await?;
            return self.finish(op, Some(run), State::Failed, "worktree_in_the_way", what).await;
        }
        let settings = match launch::write_settings_for_start(&self.places.runs_dir(), run, local.as_ref(), &self.places.exe, &self.places.socket, local_main, chosen.effort.as_deref()) {
            Ok(settings) => settings,
            Err(failed) => {
                self.end_run(run).await?;
                return self.finish(op, Some(run), State::Failed, "settings_failed", format!("{failed:#}")).await;
            }
        };
        // The last thing written before the launch: a run that has it may have left.
        sqlx::query("UPDATE runs SET launch_settings_path = ? WHERE id = ?").bind(settings.to_string_lossy().as_ref()).bind(run).execute(self.db.pool()).await?;

        self.follow_ups.rests().moved(run);
        let local_brief;
        let prompt = if local_main {
            local_brief = format!("{prompt}\n\nLocal-only task base: committed local main at {}. Keep all commits local. Do not push, publish a branch or open a pull request. This overrides any publication instruction above.", base.head);
            &local_brief
        } else { prompt };
        let reply = self.claude.launch_selected(&checkout.path, &name, &settings, prompt, &chosen.arguments(), chosen.account_dir.as_deref()).await;
        let mut report = self.settle_start(op, task, run, &name, by.word(), Some(&reply), Some(&identity)).await?;
        if report.state == State::Succeeded {
            match tokio::time::timeout(self.waits.placed, self.until_placed(run, chosen.account_dir.as_deref(), &project.checkout_path, &name)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => report.text.push_str(&format!(" Worktree placement could not be confirmed: {error}.")),
                Err(_) => report.text.push_str(" Worktree placement observation timed out."),
            }
        }
        Ok(report)
    }

    /// Keep the project's turn until Claude Code's list shows the session
    /// that was just started in its own worktree, and write that down; for
    /// [`Waits::placed`] at most.
    ///
    /// The list names the checkout for a new session at first, and its own
    /// worktree a moment later. Until it does, the session counts as being
    /// in the checkout, and the next task would be kept out of it. And the
    /// next start brings the checkout to the remote's commit: that is not
    /// done while Claude Code may still be making this session's worktree
    /// from it.
    ///
    /// A session the list does not show there in time is started all the
    /// same. It counts as being where the list shows it, and a later look of
    /// the watcher writes its worktree down if the list comes to show it.
    async fn until_placed(&self, run: i64, folder: Option<&str>, checkout: &Path, name: &str) -> Result<()> {
        loop {
            let (session, own): (Option<String>, Option<String>) = sqlx::query_as("SELECT claude_session_id, own_worktree FROM runs WHERE id = ?").bind(run).fetch_one(self.db.pool()).await?;
            if own.is_some() {
                return Ok(());
            }
            tokio::time::sleep(self.waits.poll).await;
            let (Some(session), Some(listed)) = (session, self.listed_in(folder).await) else {
                continue;
            };
            let cwd = listed.in_folder(folder).and_then(|local| registry::row_of(local, &session)).and_then(|row| row.cwd.as_deref());
            own_worktree_seen(&self.db, run, checkout, name, cwd).await?;
        }
    }

    /// Say how a start ended, from its reply (when there is one) and from
    /// Claude Code's list, where the session is looked for by the run's name.
    async fn settle_start(&self, op: i64, task: &Task, run: i64, name: &str, by: &str, reply: Option<&CliReply>, identity: Option<&Identity>) -> Result<Report> {
        self.settle_start_on(op, task, run, name, by, reply, identity, None).await
    }

    /// [`Self::settle_start`], on `listed` when it is given: lists read once
    /// for several starts whose reply is not known ([`Self::reconcile_starts`]),
    /// looked at once and not read again.
    #[allow(clippy::too_many_arguments)]
    async fn settle_start_on(&self, op: i64, task: &Task, run: i64, name: &str, by: &str, reply: Option<&CliReply>, identity: Option<&Identity>, listed: Option<&Lists>) -> Result<Report> {
        // A start recovered across the schema-8 upgrade can still have its request in its
        // operation alone. Older runs always used the default config folder.
        let chosen: Chosen = sqlx::query_as(
            "SELECT r.account_dir, r.model_row AS row, r.model_label AS label,
                    COALESCE(r.model_asked, CASE WHEN json_valid(o.payload) THEN json_extract(o.payload, '$.selection.model') END) AS model,
                    COALESCE(r.effort_asked, CASE WHEN json_valid(o.payload) THEN json_extract(o.payload, '$.selection.effort') END) AS effort
             FROM runs r JOIN ops o ON o.id = ?2 AND o.run_id = r.id WHERE r.id = ?1",
        ).bind(run).bind(op).fetch_one(self.db.pool()).await?;
        let folder = chosen.account_dir.as_deref();
        let read = reply.map(read_reply);
        if let Some(Reply::NotTrusted { dir }) = &read {
            self.end_run(run).await?;
            let under = folder.map(|dir| format!(" under the config folder {dir} of model row `{}`", chosen.label.as_deref().unwrap_or("unknown"))).unwrap_or_default();
            let text = format!("Claude Code needs your approval for {dir}{under}. Choose Trust checkout on this task in the project planner, answer the prompt there, then choose Retry task.");
            return self.finish(op, Some(run), State::Failed, "needs_trust", text).await;
        }
        let never_ran = matches!(reply.map(|reply| &reply.ran), Some(Ran::NotStarted));
        let deadline = Instant::now() + if never_ran || reply.is_none() { Duration::ZERO } else { self.waits.listed };
        let pre_read = listed;
        let listed = match pre_read {
            Some(lists) => lists.in_folder(folder).is_some().then(|| lists.clone()),
            None => loop {
                let listed = self.listed_in(folder).await;
                let found = listed.as_ref().and_then(|lists| lists.in_folder(folder)).is_some_and(|local| !background_named(local, name).is_empty());
                if found || Instant::now() >= deadline {
                    break listed;
                }
                tokio::time::sleep(self.waits.poll).await;
            },
        };
        let Some(local) = listed.as_ref().and_then(|lists| lists.in_folder(folder)) else {
            return self.finish(op, Some(run), State::Unknown, "outcome_unknown", "Claude Code's list of sessions cannot be read, so whether the session started is not known").await;
        };
        let rows = background_named(local, name);
        match rows.as_slice() {
            [row] => {
                let ids = row.session_id.as_deref().zip(row.id.as_deref()).filter(|(session, short)| short.len() == 8 && session.starts_with(short));
                let Some((session, short)) = ids else {
                    return self.finish(op, Some(run), State::Unknown, "outcome_unknown", format!("a session named {name} is listed without ids that can be used")).await;
                };
                if let Some(Reply::Backgrounded { short: told, .. }) = &read {
                    if told != short {
                        let text = format!("the start said {told} and the list shows {short} under the name {name}");
                        return self.finish(op, Some(run), State::Unknown, "outcome_unknown", text).await;
                    }
                }
                // The list may show the session in its own worktree this soon; if not, the watcher's looks will.
                if let Some(project) = self.project(&task.project).await? {
                    own_worktree_seen(&self.db, run, &project.checkout_path, name, row.cwd.as_deref()).await?;
                }
                let idle = matches!(read, Some(Reply::Backgrounded { waiting_for_prompt: true, .. }));
                let mut text = if idle { format!("session {short} started with nothing to do: its brief did not reach it") } else { format!("session {short} started as {name}") };
                // What its commits carry as things stand at this start, on record with it (feedback
                // #188). The clone's configuration is the project's, shared by its tasks and
                // mirrored again before the next start: nothing is promised beyond this moment.
                if let Some(identity) = identity {
                    text.push_str(&format!(". As of this start, {}.", identity.words()));
                }
                if reply.is_some() || chosen.model.is_some() || chosen.effort.is_some() {
                    if !text.ends_with('.') {
                        text.push('.');
                    }
                    text.push(' ');
                    text.push_str(&chosen.description());
                }
                // The session, the task's word, the mark of a session set going a moment ago and the
                // start's outcome, in one change: a start found later than its launch (at the app's
                // next start, beside the open planner) is never left half written down (EYES
                // `43977e28`). A task marked done or dropped while its start was looked for keeps
                // that mark (EYES `bc3714a0`): the session is the run's all the same.
                let mut change = self.db.begin_writing().await?;
                sqlx::query("UPDATE runs SET claude_session_id = ?, short_id = ?, set_going_at = ? WHERE id = ?").bind(session).bind(short).bind(now()).bind(run).execute(&mut *change).await?;
                let marked = sqlx::query("UPDATE tasks SET status = 'running', status_by = ?, status_at = ?, updated_at = ? WHERE id = ? AND status NOT IN ('done', 'dropped')")
                    .bind(by)
                    .bind(now())
                    .bind(now())
                    .bind(task.id)
                    .execute(&mut *change)
                    .await?;
                if marked.rows_affected() == 0 {
                    let kept: Option<String> = sqlx::query_scalar("SELECT status FROM tasks WHERE id = ?").bind(task.id).fetch_optional(&mut *change).await?;
                    if !text.ends_with('.') {
                        text.push('.');
                    }
                    text.push_str(&format!(" The task stays {}, as it was marked while its start was looked for", kept.as_deref().unwrap_or("as it is")));
                }
                sqlx::query("UPDATE ops SET state = 'succeeded', outcome = ?, finished_at = ?, run_id = COALESCE(?, run_id) WHERE id = ?")
                    .bind(format!("started: {text}"))
                    .bind(now())
                    .bind(run)
                    .bind(op)
                    .execute(&mut *change)
                    .await?;
                change.commit().await?;
                Ok(Report { op: Some(op), run: Some(run), state: State::Succeeded, code: "started", text })
            }
            [] => {
                // Nothing is listed under the run's name. That frees the run
                // only when the command was never run at all. A command that
                // ran, however it ended, may have handed the start on.
                let first_line = |reply: &CliReply| said(reply).lines().next().unwrap_or("it said nothing").to_string();
                match reply.map(|reply| (&reply.ran, reply)) {
                    Some((Ran::NotStarted, reply)) => {
                        self.end_run(run).await?;
                        self.finish(op, Some(run), State::Failed, "not_started", said(reply)).await
                    }
                    waited => {
                        let how = match waited {
                            Some((Ran::Finished { code }, reply)) if *code != Some(0) => format!("the start ended with an error ({})", first_line(reply)),
                            Some((Ran::Finished { .. }, _)) => "the start ended without an error".to_string(),
                            Some((Ran::TimedOut, _)) => "the start did not answer in time".to_string(),
                            _ => "looked at again".to_string(),
                        };
                        let text = format!("{how}, and no session named {name} is listed. Whether one will appear is not known: the run keeps its place until it is seen, or until you say it did not start.");
                        self.finish(op, Some(run), State::Unknown, "outcome_unknown", text).await
                    }
                }
            }
            _ => self.finish(op, Some(run), State::Unknown, "outcome_unknown", format!("more than one session is listed under the name {name}")).await,
        }
    }

    /// Queue a message for the task's session, and wake the session with it
    /// if it has no process. Returns the message's tag and what was done.
    pub async fn follow_up(&self, task_id: i64, text: &str, from: Actor) -> Result<(String, Report)> {
        self.follow_up_of(task_id, None, text, from).await
    }

    /// [`Self::follow_up`], written for the run `of` when it names one. A
    /// message is for the session its writer was shown: when the task has
    /// another run by the time the task is this caller's own, the message is
    /// not saved, and the error says so. (Nothing is on record for it: no
    /// operation was begun.)
    pub async fn follow_up_of(&self, task_id: i64, of: Option<i64>, text: &str, from: Actor) -> Result<(String, Report)> {
        let _one = self.one_at_a_time(task_id).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        // A Codex run has no Claude Code session: its thread is its own, and messages go to it.
        let run = self.live_run(task_id).await?.filter(|run| run.session.is_some() || run.codex);
        let run = run.with_context(|| format!("task {task_id} has no session to send a follow-up to"))?;
        if let Some(asked) = of.filter(|asked| *asked != run.id) {
            anyhow::bail!("this message was written for run {asked}, and the task has another run now (run {}). It was not saved", run.id);
        }
        let tag = self.follow_ups.enqueue(run.id, text, from.sender()).await?;
        let report = self.pump_saved(task_id, run.id, &tag).await;
        Ok((tag, report))
    }

    /// Try to send on the message that was just saved under `tag`. From its
    /// saving on the message is saved, and that is what whoever saved it is
    /// told, with its tag, whatever becomes of this try. An error here would
    /// be taken for "not sent", and the message would be sent a second time.
    async fn pump_saved(&self, task_id: i64, run: i64, tag: &str) -> Report {
        match self.pump_one(task_id, None).await {
            Ok(report) => report,
            Err(failed) => {
                let text = format!("the message is saved as {tag}. Whether it was sent on is not known here: {failed:#}. It is not to be sent a second time; the task shows what becomes of it");
                Report { op: None, run: Some(run), state: State::Unknown, code: "saved_not_sent_on", text }
            }
        }
    }

    /// The user sends a message again whose arrival was never seen: see
    /// [`FollowUps::send_again_within`]. The user's alone: anyone else gets
    /// an error, and nothing is written down here for it.
    ///
    /// If a wake carried the message and is not settled, that wake is given
    /// up with it, and nothing else that was begun for the session is. The
    /// user has said what is to become of the wake's message, and until the
    /// wake is given up nothing more is sent to the session. Closing the old
    /// message, giving up its wake and queueing the new one are one change.
    /// A wake that was given up and arrives after all still wakes the
    /// session, with the old message.
    ///
    /// Then the new message is sent on if it can be, like any new message.
    pub async fn send_again(&self, tag: &str, by: Actor) -> Result<SentAgain> {
        ensure!(by.users_powers(), "only you can send a message again");
        // Whose message it is never changes: its task is read here to know whose turn to wait
        // for. What decides is read by the change itself, once it is this caller's turn.
        let task_id: Option<i64> = sqlx::query_scalar("SELECT runs.task_id FROM follow_ups JOIN runs ON runs.id = follow_ups.run_id WHERE follow_ups.tag = ?")
            .bind(tag)
            .fetch_optional(self.db.pool())
            .await?;
        let task_id = task_id.with_context(|| format!("{tag} is not a message waiting for that decision"))?;
        let _one = self.one_at_a_time(task_id).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        // One change: the old message is closed, its text waits again, and the wake that
        // carried it is given up; or none of the three.
        let mut again = self.db.begin_writing().await?;
        let (new_tag, run) = match FollowUps::send_again_within(&mut again, tag).await? {
            Again::Queued { tag, run_id } => (tag, run_id),
            Again::RunOver { text } => return Ok(SentAgain::RunOver { text }),
        };
        // The wake of the message's own run that carried this very message, and nothing else.
        sqlx::query(
            "UPDATE ops SET state = 'failed', outcome = 'released: given up by the user, who sent its message again', finished_at = ?
              WHERE run_id = ? AND kind = 'resume' AND state IN ('running', 'unknown') AND json_extract(payload, '$.tag') = ?",
        )
        .bind(now())
        .bind(run)
        .bind(tag)
        .execute(&mut *again)
        .await?;
        again.commit().await?;
        let report = self.pump_saved(task_id, run, &new_tag).await;
        Ok(SentAgain::Queued { tag: new_tag, report })
    }

    /// The user drops a message that still waits, or one whose arrival was
    /// never seen: see [`FollowUps::cancel`]. The user's alone. `false`:
    /// nothing was dropped. The message has left and may yet arrive, or has
    /// arrived, or was dropped before, or was never there.
    pub async fn cancel(&self, tag: &str, by: Actor) -> Result<bool> {
        ensure!(by.users_powers(), "only you can drop a message");
        self.follow_ups.cancel(tag).await
    }

    /// Wake the task's session with its oldest waiting message, if it has one
    /// and the session has no process. The watcher calls this when a session
    /// is seen to have stopped.
    pub async fn pump(&self, task_id: i64) -> Result<Report> {
        let _one = self.one_at_a_time(task_id).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        self.pump_one(task_id, None).await
    }

    /// `within` is the operation this wake is a part of, if it is one ("deliver now").
    ///
    /// What kept a waiting message from going is kept on the run
    /// (`runs.waits_because`), for whoever shows the task: a wake that is
    /// held back writes no operation, and its reason would be lost with this
    /// call's answer. It is written while the task is this caller's own, so
    /// it is always the last try's word; a try that sent a message, or found
    /// none waiting, leaves none.
    async fn pump_one(&self, task_id: i64, within: Option<i64>) -> Result<Report> {
        let mut report = self.pump_once(task_id, within).await?;
        let why = (report.state == State::Nothing && !matches!(report.code, "nothing_waiting" | "no_session")).then(|| format!("{}: {}", report.code, report.text));
        // What was done is done, whatever becomes of this note: its failure is said beside the
        // answer, and does not take the answer's place.
        if let Err(failed) = sqlx::query("UPDATE runs SET waits_because = ? WHERE task_id = ? AND ended_at IS NULL").bind(why).bind(task_id).execute(self.db.pool()).await {
            report.text.push_str(&format!(" ({NOT_WRITTEN_DOWN}: {failed})"));
        }
        Ok(report)
    }

    async fn pump_once(&self, task_id: i64, within: Option<i64>) -> Result<Report> {
        let task = self.task(task_id).await?;
        let Some(run) = self.live_run(task_id).await? else {
            return Ok(Report::nothing("no_session", "the task has no run"));
        };
        if run.codex {
            return self.pump_codex(&task, &run, within).await;
        }
        let Some(session) = run.session.clone() else {
            return Ok(Report::nothing("no_session", "the task's run has no session yet"));
        };
        // A session that a pause interrupted is continued here, once that can be told: its
        // message is queued before what waits is counted, and goes with this very pump.
        let owed = self.continue_owed(&task, &run, &session).await?;
        let waiting: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM follow_ups WHERE run_id = ? AND state = 'queued'").bind(run.id).fetch_one(self.db.pool()).await?;
        if waiting == 0 {
            return Ok(match owed {
                Owed::Kept(why) => Report::nothing("resume_owed", format!("a pause interrupted this session, and it is not continued yet: {why}")),
                _ => Report::nothing("nothing_waiting", "no message is waiting"),
            });
        }
        // A stop sent to settle a retired session whose answer is not known is the one unsettled
        // operation that bot-hq looks into by itself (#185): what the list shows may settle it.
        let mut unknown_settle = None;
        if let Some(what) = self.lifecycle_unsettled(run.id, within).await? {
            match self.lone_settle_unknown(run.id, within).await? {
                Some(stop) => unknown_settle = Some(stop),
                None => return Ok(Report::nothing("operation_unsettled", Self::not_settled(what))),
            }
        }
        if task.hold {
            return Ok(Report::nothing("held", "the task is on hold"));
        }
        // A task that was dropped is sent nothing: its session is not woken, and not stopped to be.
        if task.status == "dropped" {
            return Ok(Report::nothing("task_dropped", "the task is dropped: nothing is sent to its session. The message is kept, and goes if the task is agreed again"));
        }
        if run.attached {
            return Ok(Report::nothing("open_in_a_view", "the task's session is open in a task view"));
        }
        let project = self.project(&task.project).await?.with_context(|| format!("the project `{}` is not known", task.project))?;
        // A wake is an activation in the project, like a start: one at a
        // time, from this look at the list to the session's showing in it.
        let _activating = self.one_activation_in(&task.project).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        // A paused project: nothing is woken, stopped for a message, or settled. Asked inside the
        // project's turn, as a start asks it.
        if let Some(since) = self.paused(&task.project).await? {
            return Ok(Report::nothing("project_paused", format!("the project is paused (since {since}): nothing is sent to its sessions until it is resumed. The message is kept")));
        }
        // What a session at rest was stopped for, once it was: whatever the
        // pump comes to after that is that try's own outcome.
        let mut at_rest: Option<i64> = None;
        // A session Claude Code's service retired is settled once in a pump, and the list read anew.
        let mut settled = false;
        loop {
            // Exactly "no process", and nothing else, lets a session be woken;
            // and not even that while the list may not have caught up with a
            // start or a wake made a moment ago. Waking a session that is alive
            // starts a copy of it.
            //
            // The list is as old as the beginning of its reading: what it
            // shows is said for the run's generation as it stood then.
            let began = self.follow_ups.rests().generation(run.id);
            let listed = self.listed_for(&task.project, &[run.folder()]).await?;
            let (sight, unclear) = registry::sight_and_why_in(Some(&listed), run.folder(), &session);
            let doubt = identity_doubt_of(Some(&listed), &run, &session, &sight, unclear.as_ref());
            self.saw(run.id, began, &sight);
            if sight.is_alive() {
                self.caught_up(&run).await?;
            }
            // A settle stop whose answer is not known: looked into when its look is due, and
            // settled only on what the list shows now. Nothing is sent to the session meanwhile.
            if let Some(stop) = unknown_settle.take() {
                let look = self.settle_look(&stop);
                if !look.due {
                    return Ok(self.settle_unknown_waits(&stop, &look));
                }
                match self.settle_evidence(stop.id, &run, &session, &listed).await? {
                    // The list read above shows it with no process: what is done now is decided on it.
                    Evidence::Stopped => settled = true,
                    Evidence::Down => {
                        // The stop is settled; the session is woken only as any retired one would be.
                        if let Some((code, why)) = self.wake_held_back(&run).await? {
                            return Ok(Report::nothing(code, format!("{why}. The message waits")));
                        }
                        if let Some(not_now) = self.not_set_going(&task, &run, &session, &project, &listed).await? {
                            let waits = if not_now.code == "checkout_in_use" { "The message waits until the checkout is free." } else { "The message waits." };
                            return Ok(Report::nothing(not_now.code, format!("{} {waits}", not_now.text)));
                        }
                        let fresh = self.listed_for(&task.project, &[run.folder()]).await?;
                        let woke = self.wake(task_id, &task, &run, &session, &project, &fresh, true).await?;
                        return self.came_to(at_rest, &run, woke).await;
                    }
                    Evidence::Nothing => {
                        let look = self.looked(&stop, look);
                        return Ok(self.settle_unknown_waits(&stop, &look));
                    }
                }
            }
            // The row a retirement leaves says nothing a wake could be made on. It is settled
            // first, with Claude Code's own stop; what the list shows then decides the rest.
            if !settled && retired_row(&listed, &run, &session) {
                settled = true;
                // What keeps a wake back is asked before the session is told anything, as before a
                // delivery at rest: a session settled for a message that could not go was told for nothing.
                if let Some(not_now) = self.not_set_going(&task, &run, &session, &project, &listed).await? {
                    let waits = if not_now.code == "checkout_in_use" { "The message waits until the checkout is free." } else { "The message waits." };
                    return Ok(Report::nothing(not_now.code, format!("{} {waits}", not_now.text)));
                }
                let by = self.first_waiting_from(run.id).await?;
                // Deliver now (`within`) settles at once; a pump by itself keeps to the schedule.
                match self.settle_retired(task_id, &run, &session, &by, json!({"message": true}), within.is_some()).await? {
                    Settled::NoProcess => continue,
                    Settled::ServiceDown => {
                        let fresh = self.listed_for(&task.project, &[run.folder()]).await?;
                        let woke = self.wake(task_id, &task, &run, &session, &project, &fresh, true).await?;
                        return self.came_to(at_rest, &run, woke).await;
                    }
                    Settled::Not(kept) => return self.came_to(at_rest, &run, kept).await,
                }
            }
            // A session that is idle and was said to be at rest is stopped
            // and woken with the message ([`Self::stop_at_rest`]): once in a
            // pump. What stands for the run is read here; it is taken away,
            // and asked about again, before anything is stopped. Not while
            // the short id it would be stopped by is in doubt: the word is
            // then left as it is, for when it is not.
            let stands = if sight == Sight::Idle && at_rest.is_none() { self.follow_ups.rests().standing(run.id) } else { Standing::default() };
            // And not a session whose record ends in a turn an API error ended: that turn came
            // after whatever its last turn-end question said, and named nothing of its own work.
            let resting = stands.word == Some(Word::AtRest) && run.failed_turn.is_none() && !matches!(doubt, Some(IdentityDoubt::ShortId(_)));
            // What keeps a wake back keeps a delivery at rest back, and is
            // asked before the session is stopped: one that was stopped for a
            // message which then could not go would be left stopped for
            // nothing.
            let to_be_woken = sight == Sight::NoProcess || resting;
            let waits = if to_be_woken && self.wake_unsettled(run.id).await? {
                let text = "an earlier wake of this session was begun and is not settled: it may still be on its way. The message waits until the session is seen running, \
                            until its record shows that wake's message, or until you give that wake up";
                Some(Report::nothing("wake_unsettled", text))
            } else if to_be_woken && self.attach_unsettled(run.id).await? {
                let text = "an opening of this session in a terminal is not settled: its client may still wake the session. It is not woken a second time, which would start a copy. \
                            The message waits until the session runs, or until you give that opening up";
                Some(Report::nothing("operation_unsettled", text))
            } else {
                let going = if sight == Sight::NoProcess { self.going(&run).await? } else { Going::No };
                match &sight {
                    Sight::NoProcess if going == Going::Just => {
                        let text = "the session was started or woken a moment ago, and Claude Code's list may not show its process yet; the message waits";
                        Some(Report::nothing("just_set_going", text))
                    }
                    Sight::NoProcess if going == Going::SinceNobodyKnowsWhen => {
                        let text = "when the session was last started or woken could not be read from its run, so it is taken to be now: Claude Code's list may not show its process yet, and the message waits";
                        Some(Report::nothing("just_set_going", text))
                    }
                    Sight::NoProcess => None,
                    Sight::Idle if resting => None,
                    Sight::Working | Sight::Idle | Sight::Waiting(_) => {
                        let (code, mut text) = Self::waits_alive(&sight, stands.word, doubt.as_ref(), run.failed_turn.as_deref());
                        // Where bot-hq's checks of whether the API answers again stand (#189).
                        if let Some(checks) = self.api_check_words(run.id, run.failed_turn.as_deref()).await? {
                            text = format!("{text}. {checks}");
                        }
                        Some(Report::nothing(code, text))
                    }
                    Sight::Gone => Some(Report::nothing("session_gone", "Claude Code no longer lists the session")),
                    Sight::Unknown => Some(Self::kept_unclear(unclear.as_ref(), doubt.as_ref())),
                }
            };
            if let Some(waits) = waits {
                return self.came_to(at_rest, &run, waits).await;
            }
            if sight == Sight::NoProcess {
                // By the list that showed it so, and by no other.
                let woke = self.wake(task_id, &task, &run, &session, &project, &listed, false).await?;
                return self.came_to(at_rest, &run, woke).await;
            }
            // Idle, and said to be at rest. What a wake asks last is asked
            // before the session is stopped too (the wake asks it again, of
            // the list as it is then).
            if let Some(not_now) = self.not_set_going(&task, &run, &session, &project, &listed).await? {
                let waits = if not_now.code == "checkout_in_use" { "The message waits until the checkout is free." } else { "The message waits." };
                return Ok(Report::nothing(not_now.code, format!("{} {waits}", not_now.text)));
            }
            match self.stop_at_rest(task_id, &run, &session, stands.generation).await? {
                // Stopped. What is done now is decided anew, by a list read
                // anew: only one that shows the session with no process
                // lets it be woken.
                Ok(op) => at_rest = Some(op),
                Err(ended) => return Ok(ended),
            }
        }
    }

    /// [`Self::pump_once`] for a Codex run: its oldest waiting message is
    /// sent once the run is proven at rest (its rest written by an
    /// observation, no doubt about it, its last dispatch settled), the task is
    /// not on hold or dropped, its session not open in a view, the project
    /// not paused, whoever asked may still ask, and a finished task's run
    /// finds a place under the project's limit. The worker home's daemon is
    /// checked from the start; only then is the message claimed, and
    /// delivered on the run's own thread ([`crate::native::codex::runs::Worker::deliver`]).
    /// Nothing is retried, and no new thread is made: a message refused
    /// before it left waits again (or becomes yours to decide once offered
    /// twice); one whose answer was lost is uncertain until the thread shows
    /// it.
    async fn pump_codex(&self, task: &Task, run: &Run, within: Option<i64>) -> Result<Report> {
        use crate::native::codex::runs::{Dispatched, Worker, NO_LONGER_ASKED};
        // A claim an earlier delivery left open (the app stopped in it) is settled first: no
        // later message is claimed over it, and no dispatch is made over its tag.
        if let Some(open) = self.reconcile_codex_claims(run.id).await? {
            return Ok(open);
        }
        let waiting: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM follow_ups WHERE run_id = ? AND state = 'queued'").bind(run.id).fetch_one(self.db.pool()).await?;
        if waiting == 0 {
            return Ok(Report::nothing("nothing_waiting", "no message is waiting"));
        }
        if task.hold {
            return Ok(Report::nothing("held", "the task is on hold"));
        }
        if task.status == "dropped" {
            return Ok(Report::nothing("task_dropped", "the task is dropped: nothing is sent to its run. The message is kept, and goes if the task is agreed again"));
        }
        if run.attached {
            return Ok(Report::nothing("open_in_a_view", "the task's run is open in a task view"));
        }
        let project = self.project(&task.project).await?.with_context(|| format!("the project `{}` is not known", task.project))?;
        let _activating = self.one_activation_in(&task.project).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        if let Some(since) = self.paused(&task.project).await? {
            return Ok(Report::nothing("project_paused", format!("the project is paused (since {since}): nothing is sent to its runs until it is resumed. The message is kept")));
        }
        type Rest = (Option<String>, Option<String>, String, Option<String>, Option<String>);
        let rest: Option<Rest> =
            sqlx::query_as("SELECT c.rested_at, c.cleanup_doubt, c.dispatch_state, c.active_turn, r.worktree_path FROM codex_runs c JOIN runs r ON r.id = c.run_id WHERE c.run_id = ?")
                .bind(run.id)
                .fetch_optional(self.db.pool())
                .await?;
        let Some((rested, doubt, dispatch, active, saved)) = rest else {
            return Ok(Report::nothing("codex_unrecorded", "the Codex run has no record of its thread. The message waits"));
        };
        if let Some(doubt) = doubt {
            return Ok(Report::nothing("codex_doubt", format!("a doubt about the run stands, and nothing is sent to it until you settle it: {doubt}. The message waits")));
        }
        if rested.is_none() || !matches!(dispatch.as_str(), "none" | "accepted") || active.is_some() {
            return Ok(Report::nothing("not_at_rest", "the run is not proven at rest: a turn may be at work, a terminal of its own listed, or its last message not known to have arrived. The message waits"));
        }
        // A finished task's run at rest holds no place: it takes one to be set to work again.
        if run.finished() {
            let listed = self.listed_for(&task.project, &[]).await?;
            let others = self.others_in(&task.project, &project, &listed, Some(run.id)).await?;
            let limit = self.limit_of(&task.project).await?;
            if others.running >= limit {
                return Ok(Report::nothing("at_capacity", format!("{} tasks of `{}` are running; its limit is {limit}. The message waits", others.running, task.project)));
            }
        }
        let Some(workers) = self.codex.clone() else {
            return Ok(Report::nothing("model_codex", "this app holds no Codex worker daemons. The message waits"));
        };
        let Some(home) = run.account_dir.clone() else {
            return Ok(Report::nothing("codex_unrecorded", "the Codex run names no worker home. The message waits"));
        };
        // The run's worktree is where bot-hq made it, by its name, and proven still the run's own
        // (registered on its branch, reached through real folders) before anything works in it.
        let root = checkout::run_worktrees_under(&self.places.native_dir);
        let made = checkout::run_worktree_under(&self.places.native_dir, &task.project, &run.name)?;
        if saved.as_deref().map(Path::new) != Some(made.as_path()) {
            return Ok(Report::nothing("worktree_not_owned", format!("the run's saved worktree is not {}, where its worktree was made. The message waits", made.display())));
        }
        let worktree = match self.checkouts.prove_run_worktree(&project.checkout_path, &root, &made, &format!("bhq/{}", run.name)).await {
            Ok(worktree) => worktree,
            Err(failed) => return Ok(Report::nothing("worktree_not_owned", format!("{failed:#}. The message waits"))),
        };
        let conn = match workers.ready(Path::new(&home), &worktree).await {
            Ok(conn) => conn,
            Err((code, why)) => return Ok(Report::nothing(code, format!("{why}. The message waits"))),
        };
        // Whoever asked may have lost the word to while the worker was checked.
        crate::native::asked::still().await?;
        let Some(claimed) = self.follow_ups.claim(run.id, Route::Resume).await? else {
            return Ok(Report::nothing("nothing_waiting", "no message is waiting"));
        };
        let tag = claimed.follow_up.tag.clone();
        let effort: Option<String> = sqlx::query_scalar("SELECT CASE WHEN json_valid(payload) THEN COALESCE(json_extract(payload,'$.chosen.effort'), json_extract(payload,'$.selection.effort')) END FROM ops WHERE run_id=? AND kind='start' ORDER BY id DESC LIMIT 1")
            .bind(run.id)
            .fetch_optional(self.db.pool())
            .await?
            .flatten();
        let generation = || conn.generation_now();
        let worker = Worker { db: &self.db, call: conn.call(), generation: &generation, fences: workers.fences() };
        let report = |state, code, text| Report { op: within, run: Some(run.id), state, code, text };
        Ok(match worker.deliver(run.id, &worktree, &tag, &block_reason(&claimed.follow_up), effort.as_deref()).await? {
            Dispatched::Accepted { turn } => {
                self.follow_ups.accept(&tag).await?;
                report(State::Succeeded, "delivered", format!("{tag} was sent to run {} and taken as turn {turn}", run.name))
            }
            Dispatched::Refused { code, text } if code == NO_LONGER_ASKED => {
                // Nothing was sent: the message waits in its place, the offer not counted.
                self.follow_ups.put_back(&tag, claimed.offer).await?;
                report(State::Failed, code, format!("{tag} was not sent: {text}. It waits"))
            }
            Dispatched::Refused { code, text } => {
                let now_is = self.follow_ups.not_delivered(&tag, claimed.offer).await?;
                let then = match now_is.as_deref() {
                    Some("queued") => "it waits to be sent again",
                    Some("uncertain") => "it was not sent twice; what becomes of it is yours to decide",
                    _ => "its claim had changed meanwhile",
                };
                report(State::Failed, code, format!("{tag} was not sent: {text}; {then}"))
            }
            Dispatched::Uncertain { text } => {
                self.follow_ups.mark_uncertain(&tag, claimed.offer).await?;
                report(State::Unknown, "delivery_uncertain", format!("{tag} may have been sent: {text}. It is not sent again; the run's thread will show it, or it is yours to decide"))
            }
        })
    }

    /// The run's follow-ups a delivery claimed and did not settle (the app
    /// stopped in it), settled from what the run's record says: one whose
    /// tag the last dispatch carries and that was taken is accepted; one
    /// whose dispatch is not settled is uncertain (it may have left), and the
    /// message waiting behind it is held back with a report; one no dispatch
    /// carries never left, and goes back to its place in the queue.
    /// `Some(report)` when something keeps the next message back.
    async fn reconcile_codex_claims(&self, run: i64) -> Result<Option<Report>> {
        let open: Vec<(String, i64)> = sqlx::query_as("SELECT tag, offers FROM follow_ups WHERE run_id = ? AND state = 'claimed' ORDER BY id").bind(run).fetch_all(self.db.pool()).await?;
        if open.is_empty() {
            return Ok(None);
        }
        let (tag_sent, dispatch): (Option<String>, String) =
            sqlx::query_as("SELECT dispatch_tag, dispatch_state FROM codex_runs WHERE run_id = ?").bind(run).fetch_one(self.db.pool()).await?;
        let mut kept = None;
        for (tag, offer) in open {
            if tag_sent.as_deref() != Some(tag.as_str()) || dispatch == "none" {
                // No dispatch was ever fenced for it, or its `turn/start` was refused: never sent.
                self.follow_ups.put_back(&tag, offer).await?;
            } else if dispatch == "accepted" {
                self.follow_ups.accept(&tag).await?;
            } else {
                self.follow_ups.mark_uncertain(&tag, offer).await?;
                let text = format!("{tag} may have been sent when the app stopped, and its thread does not show it yet; nothing more is sent until it does, or until you decide about it");
                kept = Some(Report::nothing("delivery_unsettled", text));
            }
        }
        Ok(kept)
    }

    /// A Codex run's last follow-up whose answer was lost, now seen taken by
    /// its thread (`dispatch_state = 'accepted'` under its tag): the message
    /// has arrived. Asked after every observation; `false` when there was
    /// nothing to settle.
    pub(crate) async fn settle_codex_follow_up(&self, run: i64) -> Result<bool> {
        let tag: Option<String> = sqlx::query_scalar("SELECT dispatch_tag FROM codex_runs WHERE run_id = ? AND dispatch_state = 'accepted' AND dispatch_tag LIKE 'fu-%'")
            .bind(run)
            .fetch_optional(self.db.pool())
            .await?
            .flatten();
        match tag {
            Some(tag) => self.follow_ups.accept(&tag).await,
            None => Ok(false),
        }
    }

    /// Who sent the message of the run that would go first: `user` or
    /// `driver`, as the schema names an operation's asker. What bot-hq does
    /// by itself for a waiting message is on record under its sender.
    async fn first_waiting_from(&self, run: i64) -> Result<String> {
        let from: Option<String> = sqlx::query_scalar("SELECT from_actor FROM follow_ups WHERE run_id = ? AND state = 'queued' ORDER BY COALESCE(in_place_of, id), id LIMIT 1").bind(run).fetch_optional(self.db.pool()).await?;
        Ok(from.unwrap_or_else(|| "user".to_string()))
    }

    /// Settle a session that Claude Code's service retired: tell it to stop,
    /// with Claude Code's own `claude stop`, and see its row become the
    /// stopped row ([`Settled::NoProcess`]: whoever asked goes on from a list
    /// read anew), or find that there was nobody to tell
    /// ([`Settled::ServiceDown`]: the session can be woken as it is).
    /// Otherwise what it came to instead.
    ///
    /// The service retires a worker that sat at a prompt for about an hour
    /// (its log: `bg retire <short>: idle-prompt`) and leaves the row
    /// `blocked` with no process id. That row does not say that there is no
    /// process, and nothing is woken from it: waking a session that is alive
    /// starts a copy. A stop needs no such certainty. On a session with no
    /// process it only marks the row stopped (measured by hand on five
    /// sessions, 2.1.330 and 2.1.331, November 22 to 24); on one that is
    /// alive at a prompt it ends the process; either way the conversation
    /// and the worktree are kept, and when the service is down it refuses
    /// and nothing is done. What is left to chance is a terminal attached to
    /// the session from outside bot-hq at that moment, which is cut off.
    ///
    /// Asked only of [`retired_row`], by the caller and again here of a list
    /// read anew right before the stop; and not while anything that may set
    /// the session going is under way (a view, an opening, a wake, a start
    /// or wake made a moment ago). The caller holds the run's task and has
    /// asked [`Self::lifecycle_unsettled`]. On record as a `stop` under `by`
    /// (`user` or `driver`: whoever's request it serves), told apart by its
    /// payload, `{"trigger": "settle_retired", "for": …}`. It puts no hold
    /// on the task.
    ///
    /// One that did not settle the session is tried again on a schedule
    /// ([`SETTLE_STEPS`] after each), and bot-hq stops trying by itself after
    /// [`SETTLE_TRIES`] stops sent ([`Self::settle_tries`]); the words say
    /// when the next try is. `forced` (Deliver now): at once, whatever the
    /// schedule says, and on record as such (`"forced": true`): the schedule
    /// begins again from it.
    async fn settle_retired(&self, task_id: i64, run: &Run, session: &str, by: &str, for_what: serde_json::Value, forced: bool) -> Result<Settled> {
        const KEPT: &str = "The session is left as it is, and what waits for it waits";
        let not = |code: &'static str, text: String| Ok(Settled::Not(Report::nothing(code, text)));
        if run.attached {
            return not("open_in_a_view", format!("the task's session is open in a task view. {KEPT}"));
        }
        if let Some((code, why)) = self.wake_held_back(run).await? {
            return not(code, format!("{why}. {KEPT}"));
        }
        // Not again so soon after a try that did not settle it, and not by itself after the last try.
        if !forced {
            let tries = self.settle_tries(run.id).await?;
            if let Some((at, outcome)) = &tries.last {
                let did_not = format!("Claude Code's service retired this session, and a try to settle it with a stop did not ({outcome})");
                if tries.sent >= SETTLE_TRIES {
                    let text = format!("{did_not}. bot-hq stopped trying after {SETTLE_TRIES} tries, the last ending at {}. Deliver now tries again at once. {KEPT}", at_utc(*at));
                    return not(registry::RETIRED, text);
                }
                let step = SETTLE_STEPS[tries.sent.saturating_sub(1).min(SETTLE_STEPS.len() - 1)];
                let next = *at + chrono::Duration::from_std(self.waits.settle_again * step).unwrap_or_else(|_| chrono::Duration::zero());
                if chrono::Utc::now() < next {
                    let text = format!("{did_not}. bot-hq tries again at {} (try {} of {SETTLE_TRIES}). Deliver now tries at once. {KEPT}", at_utc(next), tries.sent + 1);
                    return not(registry::RETIRED, text);
                }
            }
        }
        let mut payload = json!({"trigger": "settle_retired", "for": for_what});
        if forced {
            payload["forced"] = json!(true);
        }
        let op = self.begin(task_id, Some(run.id), "stop", by, payload).await?;
        self.journaled().await;
        // Read anew, right before the stop: everything above took its time.
        let listed = self.listed_in(run.folder()).await;
        if !listed.as_ref().is_some_and(|listed| retired_row(listed, run, session)) {
            let shown = registry::sight_in(listed.as_ref(), run.folder(), session);
            let text = format!("the list no longer shows the session's row as the one a retirement leaves (what it shows of it now: {}). Nothing was told to the session", shown.as_str());
            return Ok(Settled::Not(self.finish(op, Some(run.id), State::Failed, "not_attempted", text).await?));
        }
        let short = match own_short(listed.as_ref(), run) {
            Ok(short) => short,
            Err((code, why)) => return Ok(Settled::Not(self.finish(op, Some(run.id), State::Failed, code, format!("{why}. Nothing was told to the session")).await?)),
        };
        self.follow_ups.rests().moved(run.id);
        let stopped = self.claude.stop(&short, run.folder()).await;
        let told = read_stop(&stopped);
        if told == Told::NotRun {
            let text = format!("the stop could not be run: {}. Nothing was told to the session", said(&stopped));
            return Ok(Settled::Not(self.finish(op, Some(run.id), State::Failed, "not_run", text).await?));
        }
        // A stop whose own answer is not known is not waited on: the list is not asked what such a stop did.
        let unseen = match told {
            Told::Unknown => None,
            _ => match self.until_stopped(run, session).await {
                Ok(()) => {
                    let text = format!("session {short}, which Claude Code's service had retired at a prompt, was told to stop and shows no process now. Its run, its worktree and its conversation are kept: it can be woken");
                    self.finish(op, Some(run.id), State::Succeeded, "settled", text).await?;
                    return Ok(Settled::NoProcess);
                }
                Err(unseen) => Some(unseen),
            },
        };
        // The stop did not settle it. Was there anybody to tell? Claude Code's service runs on demand
        // and exits once no background session is running: when it is not running, and its roster
        // holds no worker, the stop reached nobody, none is on its way, and the session has no
        // process. Said only of the row as it still is, read once more.
        if self.service_is_down(run.folder()).await && self.listed_in(run.folder()).await.as_ref().is_some_and(|listed| retired_row(listed, run, session)) {
            let text = format!("{} Its run, its worktree and its conversation are kept: it can be woken, and a wake starts the service again", Self::nobody_to_stop(&short, &stopped));
            self.finish(op, Some(run.id), State::Succeeded, "service_down", text).await?;
            return Ok(Settled::ServiceDown);
        }
        Ok(Settled::Not(match unseen {
            None => self.finish(op, Some(run.id), State::Unknown, "outcome_unknown", Self::stop_not_known(&short, &stopped)).await?,
            Some(unseen) => {
                let text = format!("session {short}, which Claude Code's service had retired, was told to stop; {}. Nothing more was done", unseen.words());
                self.finish(op, Some(run.id), State::Failed, unseen.code(), text).await?
            }
        }))
    }

    /// The tries to settle the run's retired session that count toward
    /// [`SETTLE_TRIES`]: those since the last that settled it, or since the
    /// last that Deliver now asked for (which counts itself). Every settled
    /// try paces the next ([`SETTLE_STEPS`] after it); only those that sent a
    /// stop ([`settle_sent`]) are counted. A time that cannot be read is taken
    /// as long ago. Read from the operations, so the count and the time hold
    /// across a restart of the app.
    async fn settle_tries(&self, run: i64) -> Result<SettleTries> {
        let rows: Vec<SettleRow> = sqlx::query_as(
            "SELECT state, outcome, finished_at, started_at, COALESCE(json_extract(payload, '$.forced'), 0) = 1 FROM ops
              WHERE run_id = ? AND kind = 'stop' AND state IN ('succeeded', 'failed') AND json_valid(payload) AND json_extract(payload, '$.trigger') = 'settle_retired' ORDER BY id",
        )
        .bind(run)
        .fetch_all(self.db.pool())
        .await?;
        let mut tries = SettleTries::default();
        for (state, outcome, finished, started, forced) in rows {
            if state == "succeeded" {
                tries = SettleTries::default();
                continue;
            }
            if forced {
                tries = SettleTries::default();
            }
            let outcome = outcome.unwrap_or_default();
            let code = outcome.split(':').next().unwrap_or_default().trim().to_string();
            if settle_sent(&code) {
                tries.sent += 1;
            }
            let at = finished.or(started).and_then(|at| chrono::DateTime::parse_from_rfc3339(&at).ok()).map_or(chrono::DateTime::<chrono::Utc>::MIN_UTC, |at| at.with_timezone(&chrono::Utc));
            let said = outcome.lines().next().filter(|line| !line.is_empty()).unwrap_or("its outcome was not written").to_string();
            tries.last = Some((at, said));
        }
        Ok(tries)
    }

    /// The run's one unsettled operation, when it is a stop sent to settle
    /// its retired session whose answer is not known (other than `within`,
    /// the caller's own). With any other operation unsettled beside it, or
    /// instead of it, `None`: those fence the session as they always have.
    async fn lone_settle_unknown(&self, run: i64, within: Option<i64>) -> Result<Option<UnknownSettle>> {
        let open: Vec<OpenOp> = sqlx::query_as(
            "SELECT id, kind, state, COALESCE(json_valid(payload) AND json_extract(payload, '$.trigger') = 'settle_retired', 0), outcome, finished_at, started_at FROM ops
              WHERE run_id = ?1 AND kind IN ('stop', 'remove', 'deliver_now') AND state IN ('running', 'unknown') AND (?2 IS NULL OR id != ?2)",
        )
        .bind(run)
        .bind(within)
        .fetch_all(self.db.pool())
        .await?;
        let [(id, kind, state, settles, outcome, finished, started)] = open.as_slice() else {
            return Ok(None);
        };
        if kind != "stop" || state != "unknown" || !settles {
            return Ok(None);
        }
        // A time that cannot be read is taken as long ago: the look that is due then is the last.
        let ended = finished.as_deref().or(started.as_deref()).and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok()).map_or(chrono::DateTime::<chrono::Utc>::MIN_UTC, |at| at.with_timezone(&chrono::Utc));
        Ok(Some(UnknownSettle { id: *id, outcome: outcome.clone().unwrap_or_default(), ended }))
    }

    /// Whether a look into `stop` is due ([`SETTLE_LOOKS`], from when its
    /// command ended): one is, when a time of the schedule has passed since
    /// the last look this app made. After a restart the one that is due is
    /// made once; none is caught up.
    fn settle_look(&self, stop: &UnknownSettle) -> Look {
        let since = chrono::Utc::now().signed_duration_since(stop.ended).to_std().unwrap_or_default();
        let passed = SETTLE_LOOKS.iter().filter(|times| self.waits.settle_again * **times <= since).count();
        let (done, last) = self.settle_looks.lock().unwrap().get(&stop.id).map_or((0, None), |(done, at)| (*done, Some(*at)));
        if passed > done {
            Look { due: true, done: passed, last }
        } else {
            Look { due: false, done, last }
        }
    }

    /// A look that settled nothing is behind `stop`: kept, and said.
    fn looked(&self, stop: &UnknownSettle, look: Look) -> Look {
        let now = chrono::Utc::now();
        self.settle_looks.lock().unwrap().insert(stop.id, (look.done, now));
        Look { due: false, done: look.done, last: Some(now) }
    }

    /// Why a message waits behind a settle stop whose answer is not known,
    /// and when bot-hq looks again: `settle_unknown`, asked again at every
    /// look of the watcher (the schedule is the pump's); once the looks are
    /// behind it, `operation_unsettled`, which only a change to the run asks
    /// about again.
    fn settle_unknown_waits(&self, stop: &UnknownSettle, look: &Look) -> Report {
        let how = stop.outcome.split_once("is not known: ").map(|(_, how)| how.split(". ").next().unwrap_or(how)).unwrap_or("its answer is not known");
        let opening = format!("a stop sent to settle this retired session has no known outcome ({how}). It may still arrive, so the session is not woken and nothing is sent to it.");
        let remedies = "Deliver now gives that stop up and settles the session again at once; Give it up only gives it up";
        if look.done >= SETTLE_LOOKS.len() {
            let last = look.last.map(|at| format!(", the last at {}", at_utc(at))).unwrap_or_default();
            return Report::nothing("operation_unsettled", format!("{opening} bot-hq has stopped looking at the list for it ({} looks{last}). {remedies}", SETTLE_LOOKS.len()));
        }
        let next = stop.ended + chrono::Duration::from_std(self.waits.settle_again * SETTLE_LOOKS[look.done]).unwrap_or_else(|_| chrono::Duration::zero());
        Report::nothing("settle_unknown", format!("{opening} bot-hq looks at the list again at {} (look {} of {}). {remedies}", at_utc(next), look.done + 1, SETTLE_LOOKS.len()))
    }

    /// Settle the stop `op`, whose answer is not known, on what `listed`
    /// shows now ([`Evidence`]); anything else leaves it as it is. A row
    /// that is still retired, or alive, and the time that has passed prove
    /// nothing about a stop a running service may still hold. The stopped
    /// row proves that the session is stopped now, not that this stop did
    /// it: the words say so.
    async fn settle_evidence(&self, op: i64, run: &Run, session: &str, listed: &Lists) -> Result<Evidence> {
        if registry::sight_in(Some(listed), run.folder(), session) == Sight::NoProcess && own_short(Some(listed), run).is_ok() {
            let text = "the list shows the session stopped now; whether this stop did it, or something else did, is not known, and if it is still on its way it would stop the session again. \
                        Its run, its worktree and its conversation are kept: it can be woken";
            self.finish(op, Some(run.id), State::Succeeded, "stopped_since", text).await?;
            self.settle_looks.lock().unwrap().remove(&op);
            return Ok(Evidence::Stopped);
        }
        if retired_row(listed, run, session) && self.service_is_down(run.folder()).await && self.listed_in(run.folder()).await.as_ref().is_some_and(|listed| retired_row(listed, run, session)) {
            let text = "Claude Code's background service is not running, and its roster holds no worker: the stop reached nobody, none is on its way, and no background session has a process. \
                        Its run, its worktree and its conversation are kept: it can be woken, and a wake starts the service again";
            self.finish(op, Some(run.id), State::Succeeded, "service_down", text).await?;
            self.settle_looks.lock().unwrap().remove(&op);
            return Ok(Evidence::Down);
        }
        Ok(Evidence::Nothing)
    }

    /// Where bot-hq's checks of whether the API answers again stand, for a
    /// run whose last turn a passing API error ended (`error`): said with
    /// why its message waits. `None` for any other run.
    async fn api_check_words(&self, run: i64, error: Option<&str>) -> Result<Option<String>> {
        if !error.is_some_and(|error| crate::native::followups::PASSING_ERRORS.contains(&error)) {
            return Ok(None);
        }
        let Some(failed_at) = sqlx::query_scalar::<_, Option<String>>("SELECT failed_turn_at FROM runs WHERE id = ?").bind(run).fetch_one(self.db.pool()).await? else {
            return Ok(None);
        };
        let view = self.follow_ups.api_checks().view(run, &failed_at);
        let all = crate::native::followups::API_CHECKS.len();
        let last = view.last.as_ref().map(|(at, result)| format!("The last check, at {at}, {}", if result == "answers" { "was answered".to_string() } else { format!("came to `{result}`") }));
        Ok(Some(match (view.passed, view.next_at) {
            (true, _) => {
                let why = view.not_acted.as_deref().map(|because| format!("; bot-hq did not stop the session because {because}")).unwrap_or_default();
                format!("{}{why}; Deliver now delivers", last.unwrap_or_else(|| "The API answered bot-hq's check".into()))
            }
            (false, Some(next)) => format!("bot-hq checks whether the API answers again at {next} (check {} of {all}){}", view.done + 1, last.map(|last| format!(". {last}")).unwrap_or_default()),
            (false, None) => format!(
                "the {all} times at which bot-hq checks whether the API answers again have passed (this app made {} of the checks){}; Deliver now delivers",
                view.made,
                last.map(|last| format!(". {last}")).unwrap_or_default()
            ),
        }))
    }

    /// Check whether the API answers again after the turn a passing API
    /// error ended (#189), when a check is due ([`crate::native::followups::ApiChecks`]),
    /// and deliver what waits when it does and the record proves that bot-hq
    /// may ([`Self::deliver_on_pass`]). `None`: nothing was due, or the run
    /// is not one to check now (no such failure stands, its task is not
    /// running or is held, its project is paused, its view is open, or no
    /// message waits). `record`: where the watcher found the session's record.
    ///
    /// The check is a request of the run's own account
    /// ([`crate::native::claude_cli::argv_probe`]), on the model the
    /// session's record last reported, else the one its start asked, else
    /// the account's default: it never writes to the session.
    pub async fn api_check(&self, task_id: i64, record: Option<PathBuf>) -> Result<Option<Report>> {
        let Some(run) = self.live_run(task_id).await? else {
            return Ok(None);
        };
        let eligible: Option<(String, Option<String>, Option<String>)> = sqlx::query_as(
            "SELECT r.failed_turn_at, r.model_seen, r.model_asked FROM runs r JOIN tasks t ON t.id = r.task_id LEFT JOIN projects_native p ON p.project = t.project
              WHERE r.id = ? AND r.claude_session_id IS NOT NULL AND r.failed_turn_at IS NOT NULL AND r.attached = 0
                AND t.status = 'running' AND t.hold = 0 AND p.paused_at IS NULL
                AND EXISTS (SELECT 1 FROM follow_ups f WHERE f.run_id = r.id AND f.state = 'queued')",
        )
        .bind(run.id)
        .fetch_optional(self.db.pool())
        .await?;
        let Some((failed_at, seen, asked)) = eligible.filter(|_| run.failed_turn.as_deref().is_some_and(|error| crate::native::followups::PASSING_ERRORS.contains(&error))) else {
            return Ok(None);
        };
        let checks = self.follow_ups.api_checks();
        if !checks.take(run.id, &failed_at) {
            return Ok(None);
        }
        let (model, on) = match (seen, asked) {
            (Some(model), _) => (Some(model), "as its record last reported"),
            (None, Some(model)) => (Some(model), "as its start asked"),
            (None, None) => (None, "the account's default model"),
        };
        let model_words = match &model {
            Some(model) => format!("on {model}, {on}"),
            None => format!("on {on}"),
        };
        let probe = crate::native::claude_cli::read_probe(&self.claude.probe(run.folder(), model.as_deref()).await);
        let at = at_utc(chrono::Utc::now());
        let passed = probe == crate::native::claude_cli::Probe::Answers;
        checks.made(run.id, &failed_at, probe.words(), passed);
        if !passed {
            let view = checks.view(run.id, &failed_at);
            let next = match view.next_at {
                Some(next) => format!("bot-hq checks again at {next}"),
                None => "that was bot-hq's last check for this failure".to_string(),
            };
            return Ok(Some(Report::nothing("api_still_fails", format!("the API did not answer bot-hq's check at {at} ({model_words}: {}). {next}. Deliver now delivers", probe.words()))));
        }
        let _one = self.one_at_a_time(task_id).await;
        crate::native::asked::still().await?;
        // Read before anything is proven: whatever happens to the run after this keeps the act back.
        let generation = self.follow_ups.rests().generation(run.id);
        let report = match self.may_act_on_pass(task_id, run.id, &failed_at, record.as_deref(), None).await? {
            Ok(proof) => {
                let pass = Pass { said: format!("the API answers again (checked at {at} {model_words})"), failed_at: failed_at.clone(), record: record.clone(), proof, generation };
                self.deliver_on_pass(task_id, &pass).await?
            }
            Err(Hold::Guard(waits)) => waits,
            Err(Hold::Proof(because)) => {
                let task = self.task(task_id).await?;
                checks.tell_once(crate::native::area::ApiAnswersSeen {
                    project: task.project.clone(),
                    task: task_id,
                    number: task.number,
                    run: run.id,
                    failed_at: failed_at.clone(),
                    checked_at: at.clone(),
                    model: model_words.clone(),
                    because: because.clone(),
                });
                Report::nothing("api_answers", format!("the API answers again (checked at {at} {model_words}); bot-hq does not stop the session because {because}. Deliver now delivers"))
            }
        };
        Ok(Some(report))
    }

    /// Whether bot-hq may stop the session and wake it with what waits, now
    /// that the API answers again (the DRIVER's decision of December 5,
    /// within the user's rule of November 14 that a session is stopped for
    /// a message only at rest with no background work of its own). Asked
    /// under the task's turn, right before the act:
    ///
    /// 1. the last ordinary turn end before the failure said "at rest" (both
    ///    of the Stop hook's lists empty, nothing handed over), as this app
    ///    heard it ([`crate::native::rest::Rests::rested`]), bound to that
    ///    turn by its prompt;
    /// 2. the failed turn used no tool: the record, read strictly
    ///    ([`crate::native::transcript::failed_turn_stretch`]), holds nothing
    ///    from that turn end to the error row but prompts, hook reasons and
    ///    retry notes, and still ends at the error that was checked;
    /// 3. nothing else holds the message back: the same failure stands, the
    ///    task runs and is not held, the project is not paused, no view is
    ///    open, nothing is unsettled, and a message waits.
    ///
    /// 1 or 2 not shown: [`Hold::Proof`]; 3: [`Hold::Guard`]. Shown: what
    /// shows it, the turn end's prompt and the error row's identity. Asked
    /// again right before the stop with `same` (EYES b7d979d5): the record
    /// must then show exactly that again.
    async fn may_act_on_pass(&self, task_id: i64, run_id: i64, failed_at: &str, record: Option<&Path>, same: Option<(&PassProof, i64)>) -> Result<Result<PassProof, Hold>> {
        let task = self.task(task_id).await?;
        let guard = |code: &'static str, text: &str| Ok(Err(Hold::Guard(Report::nothing(code, format!("the API answers again, and {text}. The message waits")))));
        let Some(run) = self.live_run(task_id).await?.filter(|run| run.id == run_id) else {
            return guard("run_changed", "the task has another run now");
        };
        let stands: Option<String> = sqlx::query_scalar("SELECT failed_turn_at FROM runs WHERE id = ?").bind(run.id).fetch_one(self.db.pool()).await?;
        if stands.as_deref() != Some(failed_at) {
            return guard("turn_moved_on", "the failure that was checked no longer ends the session's record");
        }
        if task.status != "running" || task.hold {
            return guard("held", "the task is not running, or is on hold");
        }
        if self.paused(&task.project).await?.is_some() {
            return guard("project_paused", "the project is paused");
        }
        if run.attached {
            return guard("open_in_a_view", "the task's session is open in a view");
        }
        // Asked again under its own try (`same`): that try is no other's unsettled operation.
        if self.lifecycle_unsettled(run.id, same.map(|(_, op)| op)).await?.is_some() || self.wake_unsettled(run.id).await? || self.attach_unsettled(run.id).await? {
            return guard("operation_unsettled", "something begun for the session is not settled");
        }
        let waiting: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM follow_ups WHERE run_id = ? AND state = 'queued'").bind(run.id).fetch_one(self.db.pool()).await?;
        if waiting == 0 {
            return guard("nothing_waiting", "no message waits any more");
        }
        let Some(rested) = self.follow_ups.rests().rested(run.id) else {
            return Ok(Err(Hold::Proof("what the turn end before the failure said of the session's rest is not known here (it did not say \"at rest\", or bot-hq did not hear it, or bot-hq was started again since)".into())));
        };
        let (Some(path), Some(session)) = (record.map(Path::to_path_buf), run.session.clone()) else {
            return Ok(Err(Hold::Proof("the session's record was not found, so whether the failed turn used a tool is not known".into())));
        };
        let stretch = tokio::task::spawn_blocking(move || crate::native::transcript::failed_turn_stretch(&path, &session)).await?;
        // As the watcher writes the failure's time (`runs.failed_turn_at`): the record row's own, to the millisecond.
        let same_failure = |error_at: &chrono::DateTime<chrono::Utc>| error_at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true) == failed_at;
        Ok(match stretch {
            crate::native::transcript::Stretch::Unknown(why) => Err(Hold::Proof(format!("whether the failed turn used a tool is not known: {why}"))),
            crate::native::transcript::Stretch::Clean { error_at, .. } if !same_failure(&error_at) => Err(Hold::Proof("the session's record no longer ends in the failure that was checked".into())),
            crate::native::transcript::Stretch::Clean { prompt, .. } if prompt != rested => {
                Err(Hold::Proof("the turn end before the failure is not the one bot-hq heard say \"at rest\"".into()))
            }
            crate::native::transcript::Stretch::Clean { prompt, error_at, error_uuid } => {
                let proof = PassProof { prompt, error_at, error_uuid };
                match same {
                    Some((same, _)) if *same != proof => Err(Hold::Proof("the session's record changed after the check".into())),
                    _ => Ok(proof),
                }
            }
        })
    }

    /// Stop the session and wake it with what waits, once
    /// [`Self::may_act_on_pass`] allowed it: on record as a `deliver_now`
    /// under the sender of the message that would go first, told apart by
    /// its payload (`"trigger": "api_answers"`). The session is stopped only
    /// if the list read anew shows it idle under the run's own short id, and
    /// nothing has happened to the run since that list was asked for; it is
    /// woken only on a list read after the stop that shows it with no
    /// process. The caller holds the task.
    ///
    /// Right before the stop, once the list has been read and the try written
    /// down, [`Self::may_act_on_pass`] is asked again (EYES b7d979d5): the
    /// same failure, the same eligibility, and the record showing exactly what
    /// it showed; and nothing may have happened to the run since before the
    /// first proof (`pass.generation`).
    async fn deliver_on_pass(&self, task_id: i64, pass: &Pass) -> Result<Report> {
        let passed = pass.said.as_str();
        let task = self.task(task_id).await?;
        let (run, session) = self.session_of(task_id).await?;
        let project = self.project(&task.project).await?.with_context(|| format!("the project `{}` is not known", task.project))?;
        let first = sqlx::query("SELECT tag, from_actor FROM follow_ups WHERE run_id = ? AND state = 'queued' ORDER BY COALESCE(in_place_of, id), id LIMIT 1").bind(run.id).fetch_optional(self.db.pool()).await?;
        let Some(first) = first else {
            return Ok(Report::nothing("nothing_waiting", "no message is waiting"));
        };
        let (tag, by): (String, String) = (first.try_get("tag")?, first.try_get("from_actor")?);
        let _activating = self.one_activation_in(&task.project).await;
        crate::native::asked::still().await?;
        let listed = self.listed_for(&task.project, &[run.folder()]).await?;
        let sight = registry::sight_in(Some(&listed), run.folder(), &session);
        if sight != Sight::Idle {
            return Ok(Report::nothing("not_idle", format!("{passed}; the session is not shown idle (what the list shows of it: {}), so it is not stopped. The message waits", sight.as_str())));
        }
        let short = match own_short(Some(&listed), &run) {
            Ok(short) => short,
            Err((code, why)) => return Ok(Report::nothing(code, format!("{passed}; {why}. Nothing was stopped; the message waits"))),
        };
        if let Some(not_now) = self.not_set_going(&task, &run, &session, &project, &listed).await? {
            return Ok(Report::nothing(not_now.code, format!("{passed}; {} The message waits.", not_now.text)));
        }
        let op = self.begin(task_id, Some(run.id), "deliver_now", &by, json!({"trigger": "api_answers", "message": tag})).await?;
        self.journaled().await;
        // Everything that allowed it, asked again now that the list and the journal were waited for.
        match self.may_act_on_pass(task_id, run.id, &pass.failed_at, pass.record.as_deref(), Some((&pass.proof, op))).await? {
            Ok(_) => {}
            Err(Hold::Guard(waits)) => return self.finish(op, Some(run.id), State::Failed, waits.code, format!("{} Nothing was stopped", waits.text)).await,
            Err(Hold::Proof(because)) => {
                let text = format!("{passed}; bot-hq does not stop the session because {because}. Nothing was stopped; the message waits, and Deliver now delivers");
                return self.finish(op, Some(run.id), State::Failed, "not_shown", text).await;
            }
        }
        // The last asking, and the run's moving on, in one step: nothing is waited for between it and the stop.
        if !self.follow_ups.rests().move_if(run.id, pass.generation) {
            let text = format!("{passed}; something happened to the session while this was being prepared. Nothing was stopped; the message waits");
            return self.finish(op, Some(run.id), State::Failed, "not_attempted", text).await;
        }
        if let Some(ended) = self.stop_and_see(op, &run, &session, &short).await? {
            return Ok(ended);
        }
        drop(_activating);
        let woke = self.pump_one(task_id, Some(op)).await?;
        let text = format!("{passed}; the session was idle after a turn that used no tool and after a turn end at rest, and it was stopped to be woken with its message; then: {}", woke.text);
        if woke.state == State::Unknown && woke.op.is_some_and(|other| other != op) {
            return self.finish(op, Some(run.id), State::Failed, woke.code, format!("{text} The wake it sent is what is not settled")).await;
        }
        self.finish(op, Some(run.id), if woke.state == State::Nothing { State::Failed } else { woke.state }, woke.code, text).await
    }

    /// The words for a stop that reached nobody because Claude Code's
    /// background service is not running.
    fn nobody_to_stop(short: &str, stopped: &CliReply) -> String {
        format!(
            "Claude Code's background service is not running, and its roster holds no worker: the stop of session {short} reached nobody ({}), none is on its way, and no background session has a process.",
            said(stopped).lines().next().unwrap_or("it said nothing")
        )
    }

    /// Whether Claude Code's background service is not running, with no
    /// worker in its roster ([`Service::DownWithNoWorkers`]): asked only
    /// after a stop that settled nothing, to tell a stop that reached nobody
    /// from one that may still arrive.
    async fn service_is_down(&self, folder: Option<&str>) -> bool {
        read_service(&self.claude.service(folder).await) == Service::DownWithNoWorkers
    }

    /// What a look at the list showed of a run's session, said for what is
    /// kept of its rest ([`crate::native::rest`]). `began`: the run's
    /// generation before the list was read.
    fn saw(&self, run: i64, began: u64, sight: &Sight) {
        let seen = match sight {
            Sight::Idle => rest::Seen::Idle,
            Sight::Working | Sight::Waiting(_) => rest::Seen::Active,
            Sight::NoProcess | Sight::Gone | Sight::Unknown => return,
        };
        self.follow_ups.rests().observed(run, began, seen);
    }

    /// What a pump came to: as it is, or, when a session at rest was
    /// stopped for it, as the outcome of that try. A try that woke nothing
    /// is a failed one, and says that the session was stopped.
    async fn came_to(&self, at_rest: Option<i64>, run: &Run, report: Report) -> Result<Report> {
        let Some(op) = at_rest else {
            return Ok(report);
        };
        let state = if report.state == State::Nothing { State::Failed } else { report.state };
        let text = format!("the session was seen idle, its last turn end had named nothing still to come, and it was stopped to be woken with its message; then: {}", report.text);
        self.finish(op, Some(run.id), state, report.code, text).await
    }

    /// What is missing, and what it means: whether the session has a process
    /// cannot be told. `None` is read as a list that could not be read: the
    /// list's judgment gives a reason with every `Unknown`.
    fn cannot_tell(unclear: Option<&Unclear>) -> (&'static str, String) {
        let why = unclear.cloned().unwrap_or(Unclear::Unread);
        (why.code(), format!("{}, so whether the session has a process cannot be told", why.words()))
    }

    /// Why a message for a session the list says nothing certain of waits:
    /// what is missing, that it is kept, what lets it go, that bot-hq does
    /// not wake or stop the session by itself on this evidence, and what is
    /// refused meanwhile ([`refused_on`], with what puts the short id in
    /// doubt beside it, which is then said too).
    fn kept_unclear(unclear: Option<&Unclear>, doubt: Option<&IdentityDoubt>) -> Report {
        let why = unclear.cloned().unwrap_or(Unclear::Unread);
        let (code, missing) = Self::cannot_tell(Some(&why));
        let refused = refused_words(&refused_on("unknown", Some(&why.stored()), doubt.map(IdentityDoubt::stored).as_deref()));
        // A turn end's claim does not look at the list: a session that is alive after all takes the
        // message at its next turn end, whatever its row says.
        let mut text = format!(
            "{missing}. The message is kept: it goes at the session's next turn end, if the session is alive and has one, or with a wake once the list shows it stopped. \
             bot-hq does not wake or stop the session by itself on this evidence, and refuses {refused}"
        );
        if let Some(doubt) = doubt {
            text.push_str(&format!(" (which session the run's short id names is in doubt too: {})", doubt.words()));
        }
        Report::nothing(code, text)
    }

    /// Why a message for a session that is alive waits: its word and its
    /// words. `doubt`: what puts the session's short id in doubt
    /// ([`registry::identity_doubt`]). Deliver now and a delivery at rest stop
    /// the session by it, so neither is said to be there while it is in
    /// doubt, and what is in doubt is said; such a wait has a word of its
    /// own, `short_id_in_doubt`, which is asked about again in time (the
    /// doubt may go by itself). Every other wait for a session that is alive
    /// is `waits_for_the_turn_end`.
    fn waits_alive(sight: &Sight, word: Option<Word>, doubt: Option<&IdentityDoubt>, failed: Option<&str>) -> (&'static str, String) {
        const TURN_END: &str = "waits_for_the_turn_end";
        let Sight::Idle = sight else {
            return (TURN_END, "the session is alive; the message goes at its next turn end".into());
        };
        // A turn that an API error ended has no turn-end question, so nothing is known of the
        // session's rest (a word from before that turn says nothing of it), and no turn end is
        // coming unless work of its own brings another turn. It is
        // not stopped for the message by bot-hq itself: Claude Code names no background work
        // for such a turn, so there is nothing to say that a stop would end none (EYES-2,
        // 2026-11-24). What lets the message go is said.
        if let Some(error) = failed {
            // For an error that passes, bot-hq checks whether the API answers again (#189), and may then.
            let except = if crate::native::followups::PASSING_ERRORS.contains(&error) {
                ", except once its check finds that the API answers again and the session's record shows that nothing of its own is left running \
                 (the turn before the error ended at rest, and the failed turn used no tool). Else it"
            } else {
                ". It"
            };
            let goes = format!(
                "bot-hq does not stop the session for the message{except} goes with a wake once Claude Code retires the idle session by itself, about an hour after the error \
                 (a Stop holds the task: the message then goes after the hold is released)"
            );
            return match doubt {
                Some(IdentityDoubt::ShortId(words)) => (
                    "short_id_in_doubt",
                    format!("the session is idle: an API error ({error}) ended its last turn, and no turn end comes by itself unless work of its own is still running. {goes}. Deliver now stops the session by its short id, and is refused while that is in doubt: {words}"),
                ),
                _ => (
                    TURN_END,
                    format!("the session is idle: an API error ({error}) ended its last turn, and no turn end comes by itself unless work of its own is still running. {goes}; or at once with Deliver now, which ends any work the session still has running"),
                ),
            };
        }
        let rest = match word {
            Some(Word::OwnWork) => {
                return (TURN_END, "the session is idle, and its last turn end named work or a schedule of its own that is still to come; the message goes at its next turn end".into());
            }
            Some(Word::AtRest) => "its last turn end named nothing still to come",
            Some(Word::NotKnown) => "its last turn end did not say whether anything is still to come",
            None => "nothing is known of its rest since something last happened to it",
        };
        match (word, doubt) {
            (Some(Word::AtRest), Some(IdentityDoubt::ShortId(words))) => (
                "short_id_in_doubt",
                format!(
                    "the session is idle, and {rest}. It would be stopped and woken with the message, but it is stopped by its short id, and that is in doubt: {words}. \
                     The message goes at its next turn end, or once the short id is beyond doubt"
                ),
            ),
            (_, Some(IdentityDoubt::ShortId(words))) => (
                "short_id_in_doubt",
                format!("the session is idle, and {rest}; the message goes at its next turn end. Deliver now stops the session by its short id, and is refused while that is in doubt: {words}"),
            ),
            _ => (TURN_END, format!("the session is idle, and {rest}; the message goes at its next turn end{OR_WITH_DELIVER_NOW}")),
        }
    }

    /// Stop a session that is idle and was said to be at rest, so that it
    /// can be woken with the message that waits: bot-hq's own try, asked for
    /// by nobody. `Ok` is the operation it is on record as, with the session
    /// seen to have no process; `Err` is what it came to instead, and then
    /// nothing is to be woken.
    ///
    /// The caller has asked everything a wake asks, holds the task and its
    /// project's activations, and read `seen` as the run's generation with
    /// the word "at rest". In this order, so that nothing is waited for
    /// between the last asking and the stop:
    ///
    /// 1. the word is taken away, so that nobody else acts on it and
    ///    nothing that began before can say it again
    ///    ([`crate::native::rest`]);
    /// 2. the try is written down;
    /// 3. the list is read anew, and has to show the session idle, and the
    ///    session to be the run's own beyond doubt: everything before this
    ///    took its time, and the list the caller read is as old as that;
    /// 4. the run is asked about once more and moved on, in one step
    ///    ([`crate::native::rest::Rests::advance_if`]): a turn end that
    ///    came in since the word was taken leaves the session alone;
    /// 5. the stop.
    ///
    /// A try that is not made is on record as that (`not_attempted`).
    ///
    /// On record as a `deliver_now` of the waiting message's own sender (the
    /// kinds and the two actors are the schema's), told apart from one that
    /// was asked for by its payload: `{"trigger": "at_rest"}`.
    async fn stop_at_rest(&self, task_id: i64, run: &Run, session: &str, seen: u64) -> Result<Result<i64, Report>> {
        // Whose message it is: the one that would go first.
        let first = sqlx::query("SELECT tag, from_actor FROM follow_ups WHERE run_id = ? AND state = 'queued' ORDER BY COALESCE(in_place_of, id), id LIMIT 1").bind(run.id).fetch_optional(self.db.pool()).await?;
        let Some(first) = first else {
            return Ok(Err(Report::nothing("nothing_waiting", "no message is waiting")));
        };
        let (tag, by): (String, String) = (first.try_get("tag")?, first.try_get("from_actor")?);
        let Some(taken) = self.follow_ups.rests().consume(run.id, seen) else {
            let text = "what was known of the session's rest no longer holds: something has happened to it since. Nothing was stopped; the message goes at its next turn end";
            return Ok(Err(Report::nothing("waits_for_the_turn_end", text)));
        };
        let op = self.begin(task_id, Some(run.id), "deliver_now", &by, json!({"trigger": "at_rest", "message": tag})).await?;
        self.journaled().await;
        let listed = self.listed_in(run.folder()).await;
        let sight = registry::sight_in(listed.as_ref(), run.folder(), session);
        if sight != Sight::Idle {
            let text = format!("the session is not shown idle any more (what the list shows of it now: {}). Nothing was stopped; the message waits", sight.as_str());
            return Ok(Err(self.finish(op, Some(run.id), State::Failed, "not_attempted", text).await?));
        }
        let short = match own_short(listed.as_ref(), run) {
            Ok(short) => short,
            Err((code, why)) => return Ok(Err(self.finish(op, Some(run.id), State::Failed, code, format!("{why}. Nothing was stopped; the message waits")).await?)),
        };
        // The last asking, and the run's moving on, in one step. Nothing is
        // waited for between it and the stop.
        if !self.follow_ups.rests().advance_if(run.id, taken) {
            let text = "a turn end of the session came in while this was being prepared, or its record showed a turn that an API error ended: what was known of its rest no longer holds. Nothing was stopped; the message waits";
            return Ok(Err(self.finish(op, Some(run.id), State::Failed, "not_attempted", text).await?));
        }
        Ok(match self.stop_and_see(op, run, session, &short).await? {
            None => Ok(op),
            Some(ended) => Err(ended),
        })
    }

    /// Tell a session that is alive to stop, for a delivery that is on
    /// record as `op` (Deliver now's, and a delivery at rest's), and see it
    /// stopped. `None`: it was told, and is seen to have no process.
    /// Otherwise what it came to, written on `op`: the stop was not run;
    /// what became of it is not known, and `op` owns that until it is
    /// settled; or the session still shows a process.
    ///
    /// Whoever calls has said that the run moves on
    /// ([`crate::native::rest`]), and waits for nothing between that and
    /// this.
    async fn stop_and_see(&self, op: i64, run: &Run, session: &str, short: &str) -> Result<Option<Report>> {
        let stopped = self.claude.stop(short, run.folder()).await;
        match read_stop(&stopped) {
            Told::NotRun => {
                let text = format!("the stop could not be run: {}. Nothing was sent to the session; the message goes at its next turn end", said(&stopped));
                return Ok(Some(self.finish(op, Some(run.id), State::Failed, "not_run", text).await?));
            }
            // Whatever the list shows of the session now: a stop that
            // is not known to have gone out may still arrive, and
            // would then stop the session this is about to wake.
            Told::Unknown => return Ok(Some(self.finish(op, Some(run.id), State::Unknown, "outcome_unknown", Self::stop_not_known(short, &stopped)).await?)),
            Told::Done | Told::Refused => {}
        }
        if !self.shows_no_process(run, session).await {
            let text = format!("session {short} was told to stop; its stopped state could not be confirmed, so nothing more was done");
            return Ok(Some(self.finish(op, Some(run.id), State::Failed, "still_running", text).await?));
        }
        Ok(None)
    }

    /// Wake a session that has no process with the message that waits for
    /// it: the end of every pump that sends something. Asked last, by the
    /// list as it is now: the project's limit, the checkout, the run's
    /// settings file.
    ///
    /// `listed` holds the list that showed the session with no process: the
    /// caller's reason to wake it. Without the run's own folder's list in it
    /// nothing is asked, and nothing is woken.
    ///
    /// `service_down`: the caller has it from [`Self::settle_retired`] that
    /// Claude Code's background service is not running and holds no worker
    /// ([`Settled::ServiceDown`]). On that word, and on no other, a session
    /// whose row is what a retirement leaves ([`retired_row`]) is woken as
    /// one with no process is; the wake starts the service again.
    #[allow(clippy::too_many_arguments)]
    async fn wake(&self, task_id: i64, task: &Task, run: &Run, session: &str, project: &Project, listed: &Lists, service_down: bool) -> Result<Report> {
        if listed.in_folder(run.folder()).is_none() {
            return Ok(Report::nothing("registry_unreadable", "what Claude Code's list shows of the session cannot be told"));
        }
        let asleep = registry::sight_in(Some(listed), run.folder(), session) == Sight::NoProcess || (service_down && retired_row(listed, run, session));
        if !asleep {
            return Ok(Report::nothing("waits_for_the_turn_end", "the list does not show the session with no process; the message waits"));
        }
        if let Some(not_now) = self.not_set_going(task, run, session, project, listed).await? {
            let waits = if not_now.code == "checkout_in_use" { "The message waits until the checkout is free." } else { "The message waits." };
            return Ok(Report::nothing(not_now.code, format!("{} {waits}", not_now.text)));
        }
        let local = listed.in_folder(run.folder()).context("the waking session was not listed under its account")?;
        // Claimed before anything leaves; the turn-end hook cannot take it now.
        let Some(claimed) = self.follow_ups.claim(run.id, Route::Resume).await? else {
            return Ok(Report::nothing("nothing_waiting", "no message could be taken"));
        };
        let tag = claimed.follow_up.tag.clone();
        // Under whom the message is on record: for one of bot-hq's own, who asked for what led to it.
        let op = self.begin(task_id, Some(run.id), "resume", &claimed.by, json!({"tag": tag, "offer": claimed.offer})).await?;
        // Every session the list named before the wake, whether or not its
        // entry could be read: a copy is one that was not there. (An entry
        // that names no session cannot be beside this: no session is woken
        // while the list holds one.)
        let before: Vec<String> = local.rows.iter().filter_map(|row| row.session_id.clone()).chain(local.garbled.iter().cloned()).collect();
        self.follow_ups.rests().moved(run.id);
        let reply = self.claude.resume(&project.checkout_path, session, &block_reason(&claimed.follow_up), run.folder()).await;
        self.settle_wake(op, task_id, run, &claimed, &reply, &before).await
    }

    /// What keeps a session that has no process from being set going now, if
    /// anything does: the project's limit, the checkout, or the run's
    /// settings file. One function for a wake and for an opening in a
    /// terminal that wakes ([`Self::open_view`]): whatever sets a sleeping
    /// session going is held to the same.
    ///
    /// The run's settings file is written again here, last: a session that
    /// is set going reads it anew, and the hook's program or its socket may
    /// have moved since the start, or the user's local settings have
    /// changed. If it cannot be written as it should be now, the session is
    /// not set going with the old one.
    async fn not_set_going(&self, task: &Task, run: &Run, session: &str, project: &Project, listed: &Lists) -> Result<Option<NotNow>> {
        if self.setup_live(&task.project) {
            return Ok(Some(NotNow {code:"checkout_setup_open",text:"Checkout setup is open in this project.".into()}));
        }
        let others = self.others_in(&task.project, project, listed, Some(run.id)).await?;
        let limit = self.limit_of(&task.project).await?;
        if others.running >= limit {
            let mut text = format!("{} tasks of `{}` are running; its limit is {limit}.", others.running, task.project);
            if !others.unseen.is_empty() {
                text.push_str(&format!(" {}.", others.unseen_words()));
            }
            return Ok(Some(NotNow { code: "at_capacity", text }));
        }
        // Where the session would wake: where it stopped. In a worktree
        // of its own it disturbs nobody. In the checkout itself, or
        // somewhere the list does not say, only if nobody else is there.
        let sight = registry::sight_in(Some(listed), run.folder(), session);
        let in_its_own_place = in_a_place_of_its_own(listed, run, &sight, &project.checkout_path);
        if let Some(number) = others.in_checkout.filter(|_| !in_its_own_place) {
            let text = match others.unseen_under(number) {
                Some(folder) => format!(
                    "the session stopped in the project's checkout itself, and task {number} may be there: Claude Code's list of sessions under {} could not be read.",
                    folder_words(folder)
                ),
                None => format!("the session stopped in the project's checkout itself, and task {number} is working there now."),
            };
            return Ok(Some(NotNow { code: "checkout_in_use", text }));
        }
        let local = match checkout::local_settings(&project.user_repo) {
            LocalSettings::None => None,
            LocalSettings::Some(local) => Some(local),
            LocalSettings::Broken(why) => return Ok(Some(NotNow { code: "local_settings_broken", text: format!("{why}.") })),
        };
        let effort: Option<String> = sqlx::query_scalar("SELECT CASE WHEN json_valid(payload) THEN COALESCE(json_extract(payload,'$.chosen.effort'), json_extract(payload,'$.selection.effort')) END FROM ops WHERE run_id=? AND kind='start' ORDER BY id DESC LIMIT 1")
            .bind(run.id).fetch_optional(self.db.pool()).await?.flatten();
        if let Err(failed) = launch::write_settings_for_start(&self.places.runs_dir(), run.id, local.as_ref(), &self.places.exe, &self.places.socket, false, effort.as_deref()) {
            return Ok(Some(NotNow { code: "settings_failed", text: format!("the run's settings file could not be written: {failed:#}.") }));
        }
        Ok(None)
    }

    /// Say how a wake ended, and what that means for the message it carried.
    async fn settle_wake(&self, op: i64, task_id: i64, run: &Run, claimed: &Claimed, reply: &CliReply, before: &[String]) -> Result<Report> {
        let tag = claimed.follow_up.tag.as_str();
        let back = |state: Option<String>| match state.as_deref() {
            Some("queued") => "it waits to be sent again",
            Some("uncertain") => "it was not sent twice; what becomes of it is yours to decide",
            _ => "its claim had changed meanwhile",
        };
        let read = read_reply(reply);
        // A wake that was run may have set the session going, whatever it
        // said afterwards. One that was never run, or that Claude Code
        // refused before anything began, did not.
        if reply.ran != Ran::NotStarted && !matches!(read, Reply::NotTrusted { .. }) {
            self.set_going(run.id).await?;
        }
        match read {
            Reply::Woke { short, .. } if run.short.as_deref() == Some(short.as_str()) => self.finish(op, Some(run.id), State::Succeeded, "woke", format!("session {short} was woken with {tag}")).await,
            Reply::Woke { short, .. } => {
                sqlx::query("UPDATE tasks SET hold = 1 WHERE id = ?").bind(task_id).execute(self.db.pool()).await?;
                let text = format!("the wake said it woke {short}, which is not the task's session; {tag} may have gone there. The task is on hold.");
                self.wake_not_known(op, run.id, text).await
            }
            Reply::Copy { of, new } => self.copy_started(op, task_id, run, claimed, &of, &new, before).await,
            Reply::NotTrusted { dir } => {
                // Refused before anything began.
                let state = self.follow_ups.not_delivered(tag, claimed.offer).await?;
                let text = format!("Claude Code does not trust {dir} yet. Run `claude` there once. {tag}: {}.", back(state));
                self.finish(op, Some(run.id), State::Failed, "needs_trust", text).await
            }
            Reply::Backgrounded { .. } | Reply::Other if reply.ran == Ran::NotStarted => {
                // The command was never run: nothing left bot-hq.
                let state = self.follow_ups.not_delivered(tag, claimed.offer).await?;
                let text = format!("the wake could not be made: {}. {tag}: {}.", said(reply), back(state));
                self.finish(op, Some(run.id), State::Failed, "wake_failed", text).await
            }
            Reply::Backgrounded { .. } | Reply::Other => {
                // It ran. That it ended with an error, or said nothing that
                // can be read, does not say the session did not take the
                // prompt first: a session can take it, act on it and be gone
                // again before anybody looks.
                let text = format!("what became of the wake is not known ({}); {tag} is not sent again until Claude Code's own record shows whether it arrived", said(reply).lines().next().unwrap_or("it said nothing"));
                self.wake_not_known(op, run.id, text).await
            }
        }
    }

    /// A wake's own answer does not say what became of it. If its message
    /// has been accepted from the session's record meanwhile, that has
    /// settled it, and it stays settled.
    ///
    /// One statement, so that nothing comes between the looking and the
    /// writing: "not known" is written only while the wake's message is not
    /// accepted. An acceptance that was written before it stands; one that
    /// is written after it settles the wake itself ([`FollowUps::accept`]).
    async fn wake_not_known(&self, op: i64, run: i64, text: String) -> Result<Report> {
        let written = sqlx::query(
            "UPDATE ops SET state = 'unknown', outcome = ?, finished_at = ?, run_id = COALESCE(?, run_id)
              WHERE id = ? AND NOT EXISTS (SELECT 1 FROM follow_ups a WHERE a.state = 'accepted' AND a.tag = json_extract(ops.payload, '$.tag'))",
        )
        .bind(format!("outcome_unknown: {text}"))
        .bind(now())
        .bind(run)
        .bind(op)
        .execute(self.db.pool())
        .await?;
        if written.rows_affected() == 1 {
            return Ok(Report { op: Some(op), run: Some(run), state: State::Unknown, code: "outcome_unknown", text });
        }
        self.finish(op, Some(run), State::Succeeded, "woke", "its message is in the session's own record").await
    }

    /// The session was alive after all, and Claude Code started a copy of it
    /// that got the message.
    ///
    /// What protects the user is written first: the message is theirs to
    /// decide, the task is held, and the copy is on record. Only then is the
    /// copy told to stop, and only if the list shows it beyond doubt: under
    /// the short id the reply gave, that id meaning one session only, a
    /// background session that was not listed before the wake. "Stopped" is
    /// what the list shows afterwards, not what the stop command said.
    /// Nothing of a copy is ever removed.
    async fn copy_started(&self, op: i64, task_id: i64, run: &Run, claimed: &Claimed, of: &str, new: &str, before: &[String]) -> Result<Report> {
        let tag = claimed.follow_up.tag.as_str();
        self.follow_ups.mark_uncertain(tag, claimed.offer).await?;
        let mut recording = self.db.begin_writing().await?;
        sqlx::query("UPDATE tasks SET hold = 1 WHERE id = ?").bind(task_id).execute(&mut *recording).await?;
        let record = sqlx::query("INSERT INTO copies (run_id, claude_session_id, first_seen_at, note) VALUES (?, ?, ?, ?)")
            .bind(run.id)
            .bind(new)
            .bind(now())
            .bind(format!("a wake of {of} said it started this copy, which got {tag}. It was not stopped."))
            .execute(&mut *recording)
            .await?
            .last_insert_rowid();
        recording.commit().await?;

        let listed = self.listed_in(run.folder()).await;
        let copy = listed
            .as_ref()
            .and_then(|lists| lists.in_folder(run.folder()))
            .filter(|listed| listed.unreadable() == 0 && run.short.as_deref() == Some(of))
            .and_then(|listed| registry::by_short_id(listed, new))
            .filter(|row| row.kind.as_deref() == Some("background"))
            .and_then(|row| Some((row.session_id.clone()?, row.cwd.clone())))
            .filter(|(session, _)| session.starts_with(new) && Some(session) != run.session.as_ref() && !before.contains(session));
        let (stopped, what) = match &copy {
            None => (false, "It could not be found in Claude Code's list beyond doubt, and was not stopped."),
            Some((session, cwd)) => {
                sqlx::query("UPDATE copies SET claude_session_id = ?, cwd = ? WHERE id = ?").bind(session).bind(cwd).bind(record).execute(self.db.pool()).await?;
                self.claude.stop(new, run.folder()).await;
                match self.shows_no_process(run, session).await {
                    true => (true, "It was stopped, and nothing of it was removed."),
                    false => (false, "It was told to stop and still shows a process."),
                }
            }
        };
        sqlx::query("UPDATE copies SET stopped_at = ?, note = ? WHERE id = ?")
            .bind(stopped.then(now))
            .bind(format!("a wake of {of} started this copy, which got {tag}. {what}"))
            .bind(record)
            .execute(self.db.pool())
            .await?;
        let text = format!("the task's session was alive, so Claude Code started a copy ({new}) that got {tag}. {what} The task is on hold; what becomes of {tag} is yours to decide.");
        self.finish(op, Some(run.id), State::Failed, "copy_started", text).await
    }

    /// Wait for the session to show no process, after it was told to stop,
    /// as [`Self::shows_no_process`] does; `Err` is what the list showed of
    /// it at the last look instead. A list that could not be read, a row
    /// that is not there and one that cannot be told are told apart from a
    /// live process that is plainly seen: none of them is a sighting of a
    /// process, and none of them is "no process" either.
    async fn until_stopped(&self, run: &Run, session: &str) -> Result<(), Unseen> {
        let deadline = Instant::now() + self.waits.stopped;
        loop {
            let listed = self.listed_in(run.folder()).await;
            let sight = registry::sight_in(listed.as_ref(), run.folder(), session);
            if sight == Sight::NoProcess {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(match (listed.is_some(), sight) {
                    (false, _) => Unseen::Unreadable,
                    (true, Sight::Gone) => Unseen::Missing,
                    (true, sight) if sight.is_alive() => Unseen::Alive(sight),
                    (true, _) => Unseen::Unclear,
                });
            }
            tokio::time::sleep(self.waits.poll).await;
        }
    }

    /// Wait for the session to show no process, after it was told to stop.
    async fn shows_no_process(&self, run: &Run, session: &str) -> bool {
        self.until_stopped(run, session).await.is_ok()
    }

    /// What only the user may ask for: written down, and refused for anyone else.
    ///
    /// `of` is the run the request was made about: the one its asker was
    /// shown when they confirmed it. It is compared with the task's run here,
    /// while the task is this caller's own and before anything else is
    /// looked at or done. A request can wait for the task while its session
    /// is removed and another is started: it is then about a session that is
    /// gone, and nothing of the new one is its to hold, close, stop, remove
    /// or give up. Such a request is on record as refused, under no run.
    /// `None` asks for whichever run the task has.
    async fn users_only(&self, task_id: i64, kind: &'static str, by: Actor, of: Option<i64>) -> Result<Result<i64, Report>> {
        let run = self.live_run(task_id).await?.map(|run| run.id);
        let another = of.filter(|asked| run != Some(*asked));
        let (on, payload) = match another {
            Some(asked) => (None, json!({ "of_run": asked })),
            None => (run, json!({})),
        };
        let op = self.begin(task_id, on, kind, by.word(), payload).await?;
        if !by.users_powers() {
            return Ok(Err(self.finish(op, on, State::Failed, "users_only", "only you can ask for this").await?));
        }
        if let Some(asked) = another {
            return Ok(Err(self.finish(op, None, State::Failed, "run_changed", format!("this was asked of run {asked}, and {}. Nothing was done", Self::instead_of_it(run))).await?));
        }
        Ok(Ok(op))
    }

    /// What a task has in place of a run that something was asked of: `run`
    /// is the one that is not over, when there is one.
    fn instead_of_it(run: Option<i64>) -> String {
        match run {
            Some(now) => format!("the task has another run now (run {now})"),
            None => "the task has no run that is not over".to_string(),
        }
    }

    /// The task's run and its session, for an operation on the session itself.
    async fn session_of(&self, task_id: i64) -> Result<(Run, String)> {
        let run = self.live_run(task_id).await?.with_context(|| format!("task {task_id} has no run"))?;
        let session = run.session.clone().with_context(|| format!("the run of task {task_id} has no session yet"))?;
        Ok((run, session))
    }

    /// Stop the task's session at once, so that its waiting message can be
    /// delivered now. The user's alone. Not while the task is on hold or its
    /// view is open: nothing is stopped then.
    pub async fn deliver_now(&self, task_id: i64, by: Actor) -> Result<Report> {
        self.deliver_now_of(task_id, None, by).await
    }

    /// [`Self::deliver_now`], asked of the run `of` when it names one: see
    /// [`Self::users_only`].
    pub async fn deliver_now_of(&self, task_id: i64, of: Option<i64>, by: Actor) -> Result<Report> {
        let _one = self.one_at_a_time(task_id).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        let task = self.task(task_id).await?;
        let op = match self.users_only(task_id, "deliver_now", by, of).await? {
            Ok(op) => op,
            Err(refused) => return Ok(refused),
        };
        let (run, session) = match self.session_of(task_id).await {
            Ok(found) => found,
            Err(none) => return self.finish(op, None, State::Failed, "no_session", format!("{none:#}")).await,
        };
        let waiting: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM follow_ups WHERE run_id = ? AND state = 'queued'").bind(run.id).fetch_one(self.db.pool()).await?;
        if waiting == 0 {
            return self.finish(op, Some(run.id), State::Failed, "nothing_waiting", "no message is waiting to be delivered").await;
        }
        // A task on hold is sent nothing with a wake, and neither is one
        // whose view is open. So both are asked before the session is
        // stopped, not only before it would be woken: a session that was
        // stopped for a message which then could not go would be left
        // stopped for nothing. And asking for a delivery is not the word
        // that takes a hold off.
        if task.hold {
            let text = "the task is on hold, and nothing is sent to its session meanwhile. Nothing was stopped. Take the hold off first";
            return self.finish(op, Some(run.id), State::Failed, "held", text).await;
        }
        if let Some(since) = self.paused(&task.project).await? {
            let text = format!("the project is paused (since {since}), and nothing is sent to its sessions meanwhile. Nothing was stopped. Resume the project first");
            return self.finish(op, Some(run.id), State::Failed, "project_paused", text).await;
        }
        if run.attached {
            let text = "the task's session is open in a view, and no message is sent to it with a wake meanwhile. Nothing was stopped. Close the view first, or say it in the view";
            return self.finish(op, Some(run.id), State::Failed, "open_in_a_view", text).await;
        }
        // Not while something else that was begun for the session is not
        // settled: asked before the session is stopped, not only before it
        // is woken. One stop sent to settle the retired session, whose answer
        // is not known, is the exception (#185): settled on what the list
        // shows now, or else given up on this word, as Give it up gives it
        // up, and the session is settled again at once.
        let mut gave_up = false;
        if let Some(what) = self.lifecycle_unsettled(run.id, Some(op)).await? {
            let Some(stop) = self.lone_settle_unknown(run.id, Some(op)).await? else {
                let text = format!("{}. Give it up gives up everything that is not settled; Deliver now then settles the session at once", Self::not_settled(what));
                return self.finish(op, Some(run.id), State::Failed, "operation_unsettled", text).await;
            };
            // Not while an opening or a wake may still set the session going: the stop is kept, and nothing is sent.
            if let Some((code, why)) = self.wake_held_back(&run).await? {
                let text = format!("{why}. The earlier stop that has no known outcome is kept, and nothing was stopped or woken");
                return self.finish(op, Some(run.id), State::Failed, code, text).await;
            }
            let listed = self.listed_in(run.folder()).await;
            let found = match &listed {
                Some(listed) => self.settle_evidence(stop.id, &run, &session, listed).await?,
                None => Evidence::Nothing,
            };
            if found == Evidence::Nothing {
                let given_up = sqlx::query("UPDATE ops SET state = 'failed', outcome = ?, finished_at = ? WHERE id = ? AND state = 'unknown'")
                    .bind(format!("released: given up by Deliver now ({})", by.word()))
                    .bind(now())
                    .bind(stop.id)
                    .execute(self.db.pool())
                    .await?;
                self.settle_looks.lock().unwrap().remove(&stop.id);
                gave_up = given_up.rows_affected() == 1;
            }
        }
        let report = self.deliver_now_on(op, task_id, &run, &session).await?;
        if !gave_up {
            return Ok(report);
        }
        // What it gave up is said with whatever it came to.
        let told = format!(" It gave up an earlier stop that had no known outcome: {GIVEN_UP_STOP}");
        sqlx::query("UPDATE ops SET outcome = outcome || ? WHERE id = ? AND outcome IS NOT NULL").bind(&told).bind(op).execute(self.db.pool()).await?;
        Ok(Report { text: format!("{}{told}", report.text), ..report })
    }

    /// The rest of [`Self::deliver_now_of`], once nothing unsettled stands in its way.
    async fn deliver_now_on(&self, op: i64, task_id: i64, run: &Run, session: &str) -> Result<Report> {
        if self.wake_unsettled(run.id).await? {
            let text = "an earlier wake of this session was begun and is not settled: it may still be on its way";
            return self.finish(op, Some(run.id), State::Failed, "wake_unsettled", text).await;
        }
        let listed = self.listed_in(run.folder()).await;
        let (sight, unclear) = registry::sight_and_why_in(listed.as_ref(), run.folder(), session);
        match sight {
            Sight::NoProcess => {}
            Sight::Working | Sight::Idle | Sight::Waiting(_) => {
                self.caught_up(run).await?;
                let short = match own_short(listed.as_ref(), run) {
                    Ok(short) => short,
                    Err((code, why)) => {
                        // Alive, and so not woken: the message goes as for any session that is alive.
                        let text = format!("{why}. Nothing was stopped. The message is kept: it goes at the session's next turn end, or with Deliver now once the short id is beyond doubt");
                        return self.finish(op, Some(run.id), State::Failed, code, text).await;
                    }
                };
                self.follow_ups.rests().moved(run.id);
                if let Some(ended) = self.stop_and_see(op, run, session, &short).await? {
                    return Ok(ended);
                }
            }
            Sight::Gone => return self.finish(op, Some(run.id), State::Failed, "session_gone", "Claude Code no longer lists the session").await,
            // The row a retirement leaves: the pump below settles it first, and wakes it then.
            Sight::Unknown if listed.as_ref().is_some_and(|listed| retired_row(listed, run, session)) => {}
            Sight::Unknown => {
                let (code, why) = Self::cannot_tell(unclear.as_ref());
                // As for the message the pump keeps (`kept_unclear`): a turn end's claim does not look at the list.
                let text = format!(
                    "{why}. Nothing was stopped. The message is kept: it goes at the session's next turn end, if the session is alive and has one, or with a wake once the list shows it stopped"
                );
                return self.finish(op, Some(run.id), State::Failed, code, text).await;
            }
        }
        let woke = self.pump_one(task_id, Some(op)).await?;
        // A stop or a wake it sent, whose answer is not known, is that operation's own to settle:
        // this one ends failed, so that one command is not fenced twice.
        if woke.state == State::Unknown {
            if let Some(other) = woke.op.filter(|other| *other != op) {
                let kind: Option<String> = sqlx::query_scalar("SELECT kind FROM ops WHERE id = ?").bind(other).fetch_optional(self.db.pool()).await?;
                let what = if kind.as_deref() == Some("resume") { "wake" } else { "stop" };
                let text = format!("{} The {what} it sent is what is not settled", woke.text);
                return self.finish(op, Some(run.id), State::Failed, woke.code, text).await;
            }
        }
        self.finish(op, Some(run.id), if woke.state == State::Nothing { State::Failed } else { woke.state }, woke.code, woke.text).await
    }

    /// Stop the task's session. It can be woken again. The user's alone.
    ///
    /// Asking for a stop means that nothing more is to be sent to the
    /// session by itself, whatever becomes of the stop. So the task is put
    /// on hold first, before the session is told anything: a turn that ends
    /// while the stop is on its way is given no waiting message, and a stop
    /// that could not be made, or did not work, leaves the task held. Only
    /// the user takes the hold off.
    ///
    /// The task's view is ended first, by this stop itself and only once
    /// the hold is on ([`Self::detach`]): a client whose session is stopped
    /// under it may end with an error, and a stopped task is not to be
    /// woken by a key typed into a view that was forgotten. If the view's
    /// end cannot be written down, the session is told nothing. A client
    /// that has not ended does not keep the session from being stopped; the
    /// answer then says both. What the list shows of the session is read
    /// again once the view has ended, and only that reading decides what is
    /// done: ending a view takes its time, and a session can be set going
    /// meanwhile. (What cannot be stopped anyway is found before, and leaves
    /// the view as it is.)
    pub async fn stop(&self, task_id: i64, by: Actor) -> Result<Report> {
        self.stop_of(task_id, None, by).await
    }

    /// [`Self::stop`], asked of the run `of` when it names one: a stop that
    /// was confirmed for a run that is not the task's any more holds
    /// nothing, closes no view and stops nothing ([`Self::users_only`]).
    pub async fn stop_of(&self, task_id: i64, of: Option<i64>, by: Actor) -> Result<Report> {
        let _one = self.one_at_a_time(task_id).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        self.task(task_id).await?;
        let op = match self.users_only(task_id, "stop", by, of).await? {
            Ok(op) => op,
            Err(refused) => return Ok(refused),
        };
        let (run, session) = match self.session_of(task_id).await {
            Ok(found) => found,
            Err(none) => return self.finish(op, None, State::Failed, "no_session", format!("{none:#}")).await,
        };
        self.set_hold(task_id, true).await?;
        self.follow_ups.rests().moved(run.id);
        const HELD: &str = "The task is on hold: nothing is sent to it until you take the hold off.";
        // What cannot be stopped anyway leaves the task's view as it is.
        if let ToStop::Cannot(code, why) = Self::to_stop(self.listed_in(run.folder()).await.as_ref(), &run, &session) {
            return self.finish(op, Some(run.id), State::Failed, code, format!("{why}. {HELD}")).await;
        }
        // The hold is on and the stop is on record: now the view.
        let view = self.detach(task_id, run.id).await;
        if let Detached::NotWritten(why) = &view {
            let text = format!("the task's view could not be closed: its end could not be written down ({why}). Nothing was told to the session. {HELD}");
            return self.finish(op, Some(run.id), State::Failed, "view_not_closed", text).await;
        }
        let note = view.note();
        // And the list is read again. Seeing the view's client out takes
        // its time, and the session can be set going meanwhile: a line typed
        // into the view just before it ended wakes a session that sleeps.
        // What the list showed before the view was touched decides nothing.
        let listed = self.listed_in(run.folder()).await;
        // The row a retirement leaves: when its stop reaches nobody because Claude Code's service
        // is not running, the session has no process, and that is what the user asked for.
        let retired = listed.as_ref().is_some_and(|listed| retired_row(listed, &run, &session));
        match Self::to_stop(listed.as_ref(), &run, &session) {
            ToStop::Cannot(code, why) => self.finish(op, Some(run.id), State::Failed, code, format!("{why}. {HELD}{note}")).await,
            ToStop::NoProcess => self.finish(op, Some(run.id), State::Succeeded, "no_process", format!("the session has no process. {HELD}{note}")).await,
            ToStop::Runs(short) => {
                self.caught_up(&run).await?;
                let stopped = self.claude.stop(&short, run.folder()).await;
                let told = read_stop(&stopped);
                if told == Told::NotRun {
                    let text = format!("the stop could not be run: {}. Nothing was sent to the session. {HELD}{note}", said(&stopped));
                    return self.finish(op, Some(run.id), State::Failed, "not_run", text).await;
                }
                if told != Told::Unknown && self.shows_no_process(&run, &session).await {
                    return self.finish(op, Some(run.id), State::Succeeded, "stopped", format!("session {short} was stopped. {HELD}{note}")).await;
                }
                if retired && self.service_is_down(run.folder()).await && self.listed_in(run.folder()).await.as_ref().is_some_and(|listed| retired_row(listed, &run, &session)) {
                    return self.finish(op, Some(run.id), State::Succeeded, "no_process", format!("{} {HELD}{note}", Self::nobody_to_stop(&short, &stopped))).await;
                }
                if told == Told::Unknown {
                    let text = format!("{} {HELD}{note}", Self::stop_not_known(&short, &stopped));
                    return self.finish(op, Some(run.id), State::Unknown, "outcome_unknown", text).await;
                }
                self.finish(op, Some(run.id), State::Failed, "still_running", format!("session {short} was told to stop; its stopped state could not be confirmed. {HELD}{note}")).await
            }
        }
    }

    /// The task was dropped: stop its session, if it has one that runs, or
    /// one Claude Code's service retired. A dropped task is to do nothing
    /// more, and the task tools, which may drop a task, have no stop of
    /// their own.
    /// `None` when there was nothing to stop, or nothing that could be told.
    ///
    /// Unlike the user's Stop it puts no hold on the task: a dropped task is
    /// sent nothing anyway ([`Self::pump_once`]), and one that is agreed
    /// again is to go on. Its view is ended first, as a stop ends it. The
    /// run, its worktree and its conversation are kept. On record as a
    /// `stop` under whoever dropped the task, payload `{"trigger":
    /// "dropped"}`. Nothing is stopped while something else begun for the
    /// session is not settled, or while what the list shows of it cannot be
    /// told: the answer says so, and the session then holds its place as
    /// any session in that state does.
    pub async fn stop_dropped(&self, task_id: i64, by: Actor) -> Result<Option<Report>> {
        let _one = self.one_at_a_time(task_id).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        let task = self.task(task_id).await?;
        if task.status != "dropped" {
            return Ok(None);
        }
        let Some(run) = self.live_run(task_id).await? else {
            return Ok(None);
        };
        let Some(session) = run.session.clone() else {
            return Ok(None);
        };
        if let Some(what) = self.lifecycle_unsettled(run.id, None).await? {
            return Ok(Some(Report::nothing("operation_unsettled", format!("{}. The dropped task's session was not told to stop", Self::not_settled(what)))));
        }
        let short = match Self::to_stop(self.listed_in(run.folder()).await.as_ref(), &run, &session) {
            ToStop::NoProcess => return Ok(None),
            ToStop::Cannot("session_gone", _) => return Ok(None),
            ToStop::Cannot(code, why) => return Ok(Some(Report::nothing(code, format!("{why}. The dropped task's session was not told to stop")))),
            ToStop::Runs(short) => short,
        };
        let op = self.begin(task_id, Some(run.id), "stop", by.word(), json!({"trigger": "dropped", "short": short})).await?;
        self.follow_ups.rests().moved(run.id);
        let view = self.detach(task_id, run.id).await;
        if let Detached::NotWritten(why) = &view {
            let text = format!("the task's view could not be closed: its end could not be written down ({why}). Nothing was told to the session");
            return Ok(Some(self.finish(op, Some(run.id), State::Failed, "view_not_closed", text).await?));
        }
        let note = view.note();
        // Read again: seeing the view's client out takes its time.
        let listed = self.listed_in(run.folder()).await;
        let retired = listed.as_ref().is_some_and(|listed| retired_row(listed, &run, &session));
        let short = match Self::to_stop(listed.as_ref(), &run, &session) {
            ToStop::NoProcess => return Ok(Some(self.finish(op, Some(run.id), State::Succeeded, "no_process", format!("the dropped task's session has no process.{note}")).await?)),
            ToStop::Cannot(code, why) => return Ok(Some(self.finish(op, Some(run.id), State::Failed, code, format!("{why}.{note}")).await?)),
            ToStop::Runs(short) => short,
        };
        self.caught_up(&run).await?;
        let stopped = self.claude.stop(&short, run.folder()).await;
        let told = read_stop(&stopped);
        if told == Told::NotRun {
            let text = format!("the stop could not be run: {}. Nothing was sent to the session.{note}", said(&stopped));
            return Ok(Some(self.finish(op, Some(run.id), State::Failed, "not_run", text).await?));
        }
        let unseen = match told {
            Told::Unknown => None,
            _ => match self.until_stopped(&run, &session).await {
                Ok(()) => {
                    let text = format!("session {short} was stopped because its task was dropped. Its run, its worktree and its conversation are kept.{note}");
                    return Ok(Some(self.finish(op, Some(run.id), State::Succeeded, "stopped", text).await?));
                }
                Err(unseen) => Some(unseen),
            },
        };
        // A retired session whose stop reached nobody, Claude Code's service not running: it has no process.
        if retired && self.service_is_down(run.folder()).await && self.listed_in(run.folder()).await.as_ref().is_some_and(|listed| retired_row(listed, &run, &session)) {
            return Ok(Some(self.finish(op, Some(run.id), State::Succeeded, "no_process", format!("{}{note}", Self::nobody_to_stop(&short, &stopped))).await?));
        }
        Ok(Some(match unseen {
            None => self.finish(op, Some(run.id), State::Unknown, "outcome_unknown", format!("{}{note}", Self::stop_not_known(&short, &stopped))).await?,
            Some(unseen) => self.finish(op, Some(run.id), State::Failed, unseen.code(), format!("session {short} was told to stop because its task was dropped; {}.{note}", unseen.words())).await?,
        }))
    }

    /// Pause a project: from now on nothing in it is started, woken, handed a
    /// message or settled, and every session of its tasks that is alive is
    /// told to stop. The user's, and a controller's (the task tools'
    /// `tasks_pause` for one project, `pause_all` for every one). It is
    /// undone by [`Self::resume`].
    ///
    /// **The pause is written first** (`projects_native.paused_at`). Then
    /// this takes every live task of the project for its own, and the
    /// project's turn ([`Self::one_activation_in`]), and keeps them to its
    /// end. A start, a wake or a terminal that had passed its own look at the
    /// pause before it was written holds that turn until its session shows:
    /// so it is through, and its session is among those stopped here; and
    /// whatever comes after asks about the pause inside the turn, and finds
    /// it. (A task that got a run meanwhile is taken too, and the look is
    /// made again.)
    ///
    /// **Each session that is alive is stopped as Stop does it** (its view
    /// ended first, `claude stop` by a short id beyond doubt, seen with no
    /// process), but with no hold put on its task: the pause is the hold.
    /// On record as a `stop` under whoever paused, payload `{"trigger":
    /// "pause", "was": …}`. **What has to be continued is written before the
    /// stop is sent** (`runs.resume_owed`: 1 it was working, 2 it was waiting
    /// for an answer, 0 it was idle), so that an app that goes away between
    /// the stop and its outcome loses nothing; a stop that is known not to
    /// have run takes the mark off again. A session that has no process, one
    /// Claude Code retired, and one the list does not tell are left as they
    /// are, and said so.
    ///
    /// The answer names every session of the project and what became of it.
    /// Asked again while the project is paused, it stops what is still alive
    /// (after an app that went away in the middle of a pause, for one).
    ///
    /// It stops background commands the sessions have running, also an idle
    /// session's: that is what makes the project quiet. `all`: asked as part
    /// of "pause all", which is remembered so that "resume all" resumes what
    /// it paused and leaves a project that was paused by itself as it is.
    pub async fn pause(&self, project: &str, by: Actor, all: bool) -> Result<Paused> {
        self.project(project).await?.with_context(|| format!("the project `{project}` is not known"))?;
        // One pause or resume of the project at a time, whole: a resume asked while this one
        // still stops sessions comes after it.
        let _pausing = self.one_pause_of(project).await;
        // Asked again here and no later: a pause that has written its mark runs whole.
        crate::native::asked::still().await?;
        let who = if all { format!("{}:all", by.word()) } else { by.word().to_string() };
        let newly = sqlx::query("UPDATE projects_native SET paused_at = ?1, paused_by = ?2 WHERE project = ?3 AND paused_at IS NULL").bind(now()).bind(&who).bind(project).execute(self.db.pool()).await?.rows_affected() == 1;
        // Every live task of the project, and the project's turn: in that order, as everything
        // else here takes them. Looked at again once they are held: a start that was in flight
        // has made its run by then.
        let live = "SELECT r.task_id FROM runs r JOIN tasks t ON t.id = r.task_id WHERE t.project = ? AND r.ended_at IS NULL GROUP BY r.task_id ORDER BY r.task_id";
        let (tasks, _own, _turn) = loop {
            let tasks: Vec<i64> = sqlx::query_scalar(live).bind(project).fetch_all(self.db.pool()).await?;
            let mut own = Vec::with_capacity(tasks.len());
            for task in &tasks {
                own.push(self.one_at_a_time(*task).await);
            }
            let turn = self.one_activation_in(project).await;
            let now_live: Vec<i64> = sqlx::query_scalar(live).bind(project).fetch_all(self.db.pool()).await?;
            if now_live.iter().all(|task| tasks.contains(task)) {
                break (tasks, own, turn);
            }
        };
        let (since, by_whom): (Option<String>, Option<String>) = sqlx::query_as("SELECT paused_at, paused_by FROM projects_native WHERE project = ?").bind(project).fetch_one(self.db.pool()).await?;
        let since = since.context("the project's pause was taken off under a pause that was being made")?;
        let mut sessions = Vec::with_capacity(tasks.len());
        for task in tasks {
            sessions.push(self.stop_for_pause(task, by).await?);
        }
        Ok(Paused { project: project.to_string(), since: Some(since), by: by_whom, newly, sessions })
    }

    /// One task's session, at a pause: see [`Self::pause`]. The caller holds
    /// the task and the project's turn.
    async fn stop_for_pause(&self, task_id: i64, by: Actor) -> Result<PausedSession> {
        let task = self.task(task_id).await?;
        let came_to = |run: Option<i64>, outcome: &'static str, resumes: bool, text: String| PausedSession { task: task_id, number: task.number, run, outcome, resumes, text };
        let Some(run) = self.live_run(task_id).await? else {
            return Ok(came_to(None, "no_process", false, "its run is over".into()));
        };
        let Some(session) = run.session.clone() else {
            return Ok(came_to(Some(run.id), "not_confirmed", false, "its start is not settled: whether a session was launched for it is not known yet".into()));
        };
        // Something begun for the session that is not settled may still set it going, or stop it:
        // nothing is added to that, and nothing is confirmed of it.
        let not_settled = |what: &str| format!("{what} of this session was begun and is not settled, so whether it runs is not confirmed; pause again once that is settled, or given up");
        let unsettled = match self.lifecycle_unsettled(run.id, None).await? {
            Some(what) => Some(what),
            None if self.wake_unsettled(run.id).await? => Some("a wake"),
            None => None,
        };
        if let Some(what) = unsettled {
            return Ok(came_to(Some(run.id), "not_confirmed", false, not_settled(what)));
        }
        // Its terminal first, whatever the list shows of the session: a client that is still
        // there wakes a sleeping session at the next key. The pause is on record, so no new one
        // is opened meanwhile. A client that does not end leaves nothing confirmed.
        self.follow_ups.rests().moved(run.id);
        let view = self.detach(task_id, run.id).await;
        if let Detached::NotWritten(why) = &view {
            let text = format!("the task's terminal could not be closed: its end could not be written down ({why}). Nothing was told to the session");
            return Ok(came_to(Some(run.id), "not_confirmed", false, text));
        }
        let client_left = matches!(view, Detached::StillRuns);
        let note = view.note();
        // An opening that is still not settled once its view was seen out (its client could not
        // be made, or its end is not known) may yet wake the session.
        if !client_left && self.attach_unsettled(run.id).await? {
            return Ok(came_to(Some(run.id), "not_confirmed", false, not_settled("an opening in a terminal")));
        }
        // The run as it is now: its view's end is written on it.
        let Some(run) = self.live_run(task_id).await? else {
            return Ok(came_to(None, "no_process", false, "its run is over".into()));
        };
        // What is confirmed of a session is said once nothing can still wake it behind this.
        let confirmed = |outcome: &'static str, resumes: bool, text: String| {
            if client_left {
                came_to(Some(run.id), "not_confirmed", resumes, format!("{text} But its terminal's client has not ended, and can still wake it.{note}"))
            } else {
                came_to(Some(run.id), outcome, resumes, text)
            }
        };
        // The list, read once the terminal is out of the way: only this reading decides.
        let listed = self.listed_in(run.folder()).await;
        let (sight, unclear) = registry::sight_and_why_in(listed.as_ref(), run.folder(), &session);
        // A session that was started or woken a moment ago may not show its process yet.
        if !sight.is_alive() && self.going(&run).await? != Going::No {
            let text = "it was started or woken a moment ago, and Claude Code's list may not show its process yet: nothing is confirmed of it. Pause again in a moment";
            return Ok(came_to(Some(run.id), "not_confirmed", false, text.into()));
        }
        // What a retirement leaves says neither that a worker runs nor that none does. It is
        // settled as a message would have it settled: Claude Code's own stop, and its row seen
        // stopped, or its service's own word that it is down with no worker left.
        if listed.as_ref().is_some_and(|listed| retired_row(listed, &run, &session)) {
            return Ok(match self.settle_retired(task_id, &run, &session, by.word(), json!({"pause": true}), false).await? {
                Settled::NoProcess => confirmed("no_process", false, "Claude Code had retired its worker; it was settled with Claude Code's own stop, and has no process".into()),
                Settled::ServiceDown => confirmed("no_process", false, "Claude Code had retired its worker, and its background service is not running: no worker is there".into()),
                Settled::Not(kept) => came_to(Some(run.id), "not_confirmed", false, format!("Claude Code had retired its worker, and that could not be settled: {}", kept.text)),
            });
        }
        let short = match sight {
            Sight::NoProcess => return Ok(confirmed("no_process", false, "Claude Code's list shows it stopped: it has no process".into())),
            // No row is no evidence of a worker, and none that there is no worker.
            Sight::Gone => return Ok(came_to(Some(run.id), "not_confirmed", false, "Claude Code no longer lists it, which does not say whether a worker of it runs. Nothing was told to it".into())),
            Sight::Unknown => {
                let (_, why) = Self::cannot_tell(unclear.as_ref());
                return Ok(came_to(Some(run.id), "not_known", false, format!("{why}. Nothing was told to it")));
            }
            Sight::Working | Sight::Idle | Sight::Waiting(_) => match own_short(listed.as_ref(), &run) {
                Ok(short) => short,
                Err((_, why)) => return Ok(came_to(Some(run.id), "not_known", false, format!("{why}, and it is not stopped by a short id that could reach another session. Nothing was told to it"))),
            },
        };
        // What it is doing at this last look before it is told to stop, and the stop itself, are
        // written down in ONE change, and nothing is waited for between that and the stop: so the
        // mark is there exactly when a stop was sent or is about to be (EYES-2 edac263c).
        let (was, owed) = match sight {
            Sight::Working => ("working", 1),
            Sight::Waiting(_) => ("waiting", 2),
            _ => ("idle", 0),
        };
        let resumes = owed > 0;
        self.caught_up(&run).await?;
        let op = {
            let mut change = self.db.begin_writing().await?;
            sqlx::query("UPDATE runs SET resume_owed = ? WHERE id = ?").bind(owed).bind(run.id).execute(&mut *change).await?;
            let op = sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (?, ?, 'stop', ?, ?, 'running', ?)")
                .bind(task_id)
                .bind(run.id)
                .bind(by.word())
                .bind(json!({"trigger": "pause", "short": short, "was": was}).to_string())
                .bind(now())
                .execute(&mut *change)
                .await?
                .last_insert_rowid();
            change.commit().await?;
            op
        };
        let stopped = self.claude.stop(&short, run.folder()).await;
        let told = read_stop(&stopped);
        if told == Told::NotRun {
            // Known not to have run: nothing was interrupted. The mark goes with the stop's
            // outcome, in one change.
            let text = format!("the stop could not be run: {}. Nothing was sent to the session.{note}", said(&stopped));
            let mut change = self.db.begin_writing().await?;
            sqlx::query("UPDATE runs SET resume_owed = 0 WHERE id = ?").bind(run.id).execute(&mut *change).await?;
            sqlx::query("UPDATE ops SET state = 'failed', outcome = ?, finished_at = ? WHERE id = ?").bind(format!("not_run: {text}")).bind(now()).bind(op).execute(&mut *change).await?;
            change.commit().await?;
            return Ok(came_to(Some(run.id), "not_stopped", false, text));
        }
        if told == Told::Unknown {
            let text = format!("{}{note}", Self::stop_not_known(&short, &stopped));
            self.finish(op, Some(run.id), State::Unknown, "outcome_unknown", text.clone()).await?;
            return Ok(came_to(Some(run.id), "not_confirmed", resumes, text));
        }
        match self.until_stopped(&run, &session).await {
            Ok(()) => {
                let text = format!("session {short} was stopped for the project's pause (it was {was}). Its run, its worktree and its conversation are kept.{note}");
                self.finish(op, Some(run.id), State::Succeeded, "stopped", text).await?;
                let after = if resumes { "it is continued when the project is resumed" } else { "it was idle, and stays asleep until something is sent to it" };
                Ok(confirmed("stopped", resumes, format!("stopped (it was {was}); {after}.")))
            }
            Err(unseen) => {
                let text = format!("session {short} was told to stop for the project's pause; {}.{note}", unseen.words());
                self.finish(op, Some(run.id), State::Failed, unseen.code(), text.clone()).await?;
                Ok(came_to(Some(run.id), "not_confirmed", resumes, text))
            }
        }
    }

    /// Continue a run that a pause interrupted, once it can be told that it
    /// was (`runs.resume_owed`): asked by every pump of its task, so by the
    /// resume itself and then by the watcher for as long as the mark is
    /// there. The caller holds the task.
    ///
    /// - Its project is paused, its task is on hold, the stop the pause sent
    ///   is not settled, or what the list shows of its session cannot be
    ///   told (not read, no row, a row that says neither): the mark is KEPT,
    ///   and asked about again. Nothing is forgotten on a gap (EYES-2
    ///   33fab4ca).
    /// - Its session is seen with no process, and its task goes on: bot-hq's
    ///   own message is queued and the mark cleared, in one change that
    ///   asks for the mark again. Once.
    /// - Its session is seen alive, or is what a retirement leaves: the stop
    ///   never reached it, or it went on by itself since. The mark is
    ///   cleared and nothing is queued: it was not interrupted.
    /// - Somebody's own message for it is queued, on its way, or not known
    ///   to have arrived: that message sets it going. The mark is cleared
    ///   and nothing of bot-hq's own is queued beside it.
    /// - Its task is done, dropped or no longer running: cleared.
    async fn continue_owed(&self, task: &Task, run: &Run, session: &str) -> Result<Owed> {
        if run.resume_owed == 0 {
            return Ok(Owed::None);
        }
        if self.paused(&task.project).await?.is_some() {
            return Ok(Owed::Kept("the project is paused".into()));
        }
        let clear = |why: &'static str| async move {
            sqlx::query("UPDATE runs SET resume_owed = 0 WHERE id = ?").bind(run.id).execute(self.db.pool()).await?;
            Ok::<_, anyhow::Error>(Owed::Cleared(why))
        };
        if !matches!(task.status.as_str(), "running" | "agreed") {
            return clear("its task is no longer in progress").await;
        }
        let unsettled: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ops WHERE run_id = ? AND kind = 'stop' AND state IN ('running', 'unknown') AND json_extract(payload, '$.trigger') = 'pause'")
            .bind(run.id)
            .fetch_one(self.db.pool())
            .await?;
        if unsettled > 0 {
            return Ok(Owed::Kept("the stop that the pause sent to it is not settled: whether it was interrupted is not known yet. It is continued once that is settled, or given up".into()));
        }
        if task.hold {
            return Ok(Owed::Kept("the task is on hold: it is continued when the hold is taken off".into()));
        }
        let listed = self.listed_in(run.folder()).await;
        if listed.as_ref().is_some_and(|listed| retired_row(listed, run, session)) {
            return clear("Claude Code retired its worker at a prompt: it had gone on by itself").await;
        }
        let (sight, unclear) = registry::sight_and_why_in(listed.as_ref(), run.folder(), session);
        match sight {
            Sight::Working | Sight::Idle | Sight::Waiting(_) => clear("its session is alive: the pause's stop did not reach it, or it went on by itself").await,
            Sight::Gone => Ok(Owed::Kept("Claude Code does not list its session now; it is continued once the list shows it stopped".into())),
            Sight::Unknown => {
                let (_, why) = Self::cannot_tell(unclear.as_ref());
                Ok(Owed::Kept(format!("{why}; it is continued once the list shows it stopped")))
            }
            Sight::NoProcess => {
                // Under whoever paused: the pause's own stop says who.
                let by: Option<String> = sqlx::query_scalar("SELECT requested_by FROM ops WHERE run_id = ? AND kind = 'stop' AND json_extract(payload, '$.trigger') = 'pause' ORDER BY id DESC LIMIT 1")
                    .bind(run.id)
                    .fetch_optional(self.db.pool())
                    .await?;
                let by = by.filter(|by| matches!(by.as_str(), "user" | "driver")).unwrap_or_else(|| "user".to_string());
                let mut change = self.db.begin_writing().await?;
                // Asked again from the writer's place: only one asker finds the mark.
                let owed: i64 = sqlx::query_scalar("SELECT resume_owed FROM runs WHERE id = ? AND ended_at IS NULL").bind(run.id).fetch_optional(&mut *change).await?.unwrap_or(0);
                if owed == 0 {
                    return Ok(Owed::None);
                }
                // A message somebody sent it meanwhile sets it going, with what they want of it:
                // that is what continues it. bot-hq adds no "continue" of its own beside it, which
                // would spur another turn after theirs (EYES-2 f6769e20). Asked in the change that
                // clears the mark.
                if FollowUps::somebodys_message_within(&mut change, run.id).await? {
                    sqlx::query("UPDATE runs SET resume_owed = 0 WHERE id = ?").bind(run.id).execute(&mut *change).await?;
                    change.commit().await?;
                    return Ok(Owed::Cleared("a message that was sent to it sets it going"));
                }
                let own = crate::native::followups::Own::ResumeAfterPause { waited: owed == 2 };
                let tag = FollowUps::enqueue_own_within(&mut change, run.id, &own, &by).await?;
                sqlx::query("UPDATE runs SET resume_owed = 0 WHERE id = ?").bind(run.id).execute(&mut *change).await?;
                change.commit().await?;
                Ok(Owed::Queued(tag))
            }
        }
    }

    /// Take a project's pause off, and continue what it interrupted.
    ///
    /// The pause is taken off, and then each task of the project that the
    /// pause interrupted (`resume_owed`), or that has a message waiting, is
    /// tried, each on its own: what a marked run comes to is decided there
    /// ([`Self::continue_owed`]: bot-hq's own message queued and the mark
    /// cleared in one change when its session is seen stopped; the mark kept
    /// while that cannot be told, and asked about again by the watcher; the
    /// mark cleared with no message for a session that was not interrupted
    /// after all). So a second resume, and every later look, continues
    /// nothing a second time. The project's waiting starts are looked at.
    /// `all`: only a project that "pause all" paused is resumed.
    pub async fn resume(&self, project: &str, by: Actor, all: bool) -> Result<Resumed> {
        let none = |why: &'static str| Resumed { project: project.to_string(), resumed: false, why: Some(why), continued: Vec::new(), kept: Vec::new() };
        let before: i64 = {
            // After a pause that is still stopping, whole; then the project's turn, as whatever
            // sets a session going holds it.
            let _pausing = self.one_pause_of(project).await;
            let _turn = self.one_activation_in(project).await;
            // Whoever asked may have lost the word to while this waited.
            crate::native::asked::still().await?;
            let paused: Option<(Option<String>, Option<String>)> = sqlx::query_as("SELECT paused_at, paused_by FROM projects_native WHERE project = ?").bind(project).fetch_optional(self.db.pool()).await?;
            let Some((Some(_), paused_by)) = paused else {
                return Ok(none("not_paused"));
            };
            if all && !paused_by.as_deref().is_some_and(|who| who.ends_with(":all")) {
                return Ok(none("paused_by_itself"));
            }
            let before = sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM follow_ups").fetch_one(self.db.pool()).await?;
            sqlx::query("UPDATE projects_native SET paused_at = NULL, paused_by = NULL WHERE project = ?").bind(project).execute(self.db.pool()).await?;
            before
        };
        // `by` is who took the pause off; what is continued is on record under who paused.
        let _ = by;
        // What waited through the pause is tried now, each task on its own: what the pause
        // interrupted, its waiting messages, and the project's waiting starts.
        if let Err(failed) = deferred::nudge(&self.db, project).await {
            tracing::warn!("the starts that wait in a resumed project could not be looked at sooner: {failed:#}");
        }
        let to_try: Vec<i64> = sqlx::query_scalar(
            "SELECT DISTINCT r.task_id FROM runs r JOIN tasks t ON t.id = r.task_id
              WHERE t.project = ? AND r.ended_at IS NULL
                AND (r.resume_owed <> 0 OR EXISTS (SELECT 1 FROM follow_ups f WHERE f.run_id = r.id AND f.state = 'queued'))
              ORDER BY r.task_id",
        )
        .bind(project)
        .fetch_all(self.db.pool())
        .await?;
        for task in to_try {
            if let Err(failed) = self.pump(task).await {
                tracing::warn!(task, "what waited for a task could not be tried after its project was resumed: {failed:#}");
            }
        }
        let continued = sqlx::query_as::<_, (i64, i64, i64, String)>(
            "SELECT r.task_id, t.number, r.id, f.tag FROM follow_ups f JOIN runs r ON r.id = f.run_id JOIN tasks t ON t.id = r.task_id
              WHERE t.project = ? AND f.id > ? AND f.by_bot_hq = 'resume_after_pause' ORDER BY f.id",
        )
        .bind(project)
        .bind(before)
        .fetch_all(self.db.pool())
        .await?
        .into_iter()
        .map(|(task, number, run, tag)| Continued { task, number, run, tag })
        .collect();
        // What the pause interrupted and could not be continued yet: the watcher asks again.
        let kept = sqlx::query_as::<_, (i64, i64, i64, Option<String>)>(
            "SELECT r.task_id, t.number, r.id, r.waits_because FROM runs r JOIN tasks t ON t.id = r.task_id WHERE t.project = ? AND r.ended_at IS NULL AND r.resume_owed <> 0 ORDER BY r.id",
        )
        .bind(project)
        .fetch_all(self.db.pool())
        .await?
        .into_iter()
        .map(|(task, number, run, why)| KeptOwed { task, number, run, why: why.unwrap_or_else(|| "it is asked about again shortly".into()) })
        .collect();
        Ok(Resumed { project: project.to_string(), resumed: true, why: None, continued, kept })
    }

    /// What a stop finds of the run's session in the list as it is read.
    fn to_stop(listed: Option<&Lists>, run: &Run, session: &str) -> ToStop {
        let (sight, unclear) = registry::sight_and_why_in(listed, run.folder(), session);
        match sight {
            Sight::NoProcess => ToStop::NoProcess,
            Sight::Working | Sight::Idle | Sight::Waiting(_) => match own_short(listed, run) {
                Ok(short) => ToStop::Runs(short),
                Err((code, why)) => {
                    ToStop::Cannot(code, format!("{why}, and it is not stopped by a short id that could reach another session; Stop can be asked for again once the short id is beyond doubt"))
                }
            },
            Sight::Gone => ToStop::Cannot("session_gone", "Claude Code no longer lists the session".to_string()),
            // The row a retirement leaves: a stop settles it, whether or not a process is behind it
            // ([`Self::settle_retired`]); the short id is the run's own beyond doubt, or it is not that row.
            Sight::Unknown if listed.is_some_and(|listed| retired_row(listed, run, session)) => match own_short(listed, run) {
                Ok(short) => ToStop::Runs(short),
                Err((code, why)) => ToStop::Cannot(code, why),
            },
            // Whose the short id is comes first; then what the list does not say.
            Sight::Unknown => match own_short(listed, run) {
                Err((code, why)) => ToStop::Cannot(code, format!("{why}. Stop can be asked for again once the list shows the session alive or stopped, under a short id beyond doubt")),
                Ok(_) => {
                    let (code, why) = Self::cannot_tell(unclear.as_ref());
                    ToStop::Cannot(code, format!("{why}, and it is not stopped on a guess. Stop can be asked for again once the list shows the session alive or stopped"))
                }
            },
        }
    }

    /// Remove the task's session from Claude Code, with its worktree. Claude
    /// Code's own refusal is passed on as it is; `discard` is the word it
    /// asks for before it throws work away, given only by the user. The
    /// user's alone.
    ///
    /// The task's view is ended first, by this removal itself and only once
    /// the removal is on record ([`Self::detach`]): while a removal is not
    /// settled nothing is sent to the session, and that is what keeps a
    /// message back once the open view no longer does. No hold is put on
    /// for it. If the view's end cannot be written down, nothing is
    /// removed. A client that has not ended does not keep the session from
    /// being removed; the answer then says both. What the list shows of the
    /// session is read again once the view has ended, and only that reading
    /// decides what is done. (A session whose short id is not the run's own
    /// beyond doubt is refused before, and its view is left as it is.)
    ///
    /// The worktree goes with the session, and the report in it was never
    /// committed. So the last thing before Claude Code is asked is to keep
    /// the run's report ([`Self::keep_report`]): a keeping that failed
    /// refuses the removal (`report_not_kept`), with nothing removed, and
    /// the removal can be asked again. What is no report (none there, too
    /// large, no text) holds nothing back. Every answer says what became of
    /// the report; where Claude Code refused, after its own words, on a line
    /// of its own. A session that is already gone has its report kept all
    /// the same, as far as its worktree is still there.
    pub async fn remove(&self, task_id: i64, by: Actor, discard: Option<&str>) -> Result<Report> {
        self.remove_of(task_id, None, by, discard).await
    }

    /// [`Self::remove`], asked of the run `of` when it names one. The word
    /// for throwing work away is Claude Code's about one session; given for
    /// another, it is given to nothing ([`Self::users_only`]).
    pub async fn remove_of(&self, task_id: i64, of: Option<i64>, by: Actor, discard: Option<&str>) -> Result<Report> {
        let _one = self.one_at_a_time(task_id).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        self.task(task_id).await?;
        let op = match self.users_only(task_id, "remove", by, of).await? {
            Ok(op) => op,
            Err(refused) => return Ok(refused),
        };
        let (run, session) = match self.session_of(task_id).await {
            Ok(found) => found,
            Err(none) => return self.finish(op, None, State::Failed, "no_session", format!("{none:#}")).await,
        };
        // Whose session it is has to be beyond doubt before its view is
        // touched: a removal that is refused for that leaves the view as it
        // is. (A session that is no longer listed has nobody to confuse it
        // with.)
        const AGAIN: &str = "A removal goes by the short id, and can be asked for again once the short id is beyond doubt";
        // A list that could not be read at all: what has to change first is that it can be.
        let again = |listed: &Option<Lists>| if listed.is_none() { "A removal can be asked for again once Claude Code's list can be read" } else { AGAIN };
        let listed = self.listed_in(run.folder()).await;
        if registry::sight_in(listed.as_ref(), run.folder(), &session) != Sight::Gone {
            if let Err((code, why)) = own_short(listed.as_ref(), &run) {
                return self.finish(op, Some(run.id), State::Failed, code, format!("{why}. {}", again(&listed))).await;
            }
        }
        // The removal is on record: now the view.
        let view = self.detach(task_id, run.id).await;
        if let Detached::NotWritten(why) = &view {
            let text = format!("the task's view could not be closed: its end could not be written down ({why}). Nothing was removed");
            return self.finish(op, Some(run.id), State::Failed, "view_not_closed", text).await;
        }
        let note = view.note();
        // And the list is read again: seeing the view's client out takes
        // its time, and what the list showed before decides nothing. A
        // session that was not listed may be listed now, and is then not
        // written off as gone.
        let listed = self.listed_in(run.folder()).await;
        if registry::sight_in(listed.as_ref(), run.folder(), &session) == Sight::Gone {
            // Its worktree may stand all the same, and nothing here takes it away: what is in it
            // is kept, and a keeping that fails holds nothing back.
            let keep = self.keep_report(run.id).await;
            if let run_report::Keep::Failed(why) = &keep {
                tracing::warn!(target: "native", run = run.id, why = %why, "the report of a run whose session is gone could not be kept");
            }
            let kept = self.kept_note(run.id, &keep).await;
            self.end_run(run.id).await?;
            return self.finish(op, Some(run.id), State::Succeeded, "already_gone", format!("Claude Code no longer lists the session.{kept}{note}")).await;
        }
        let short = match own_short(listed.as_ref(), &run) {
            Ok(short) => short,
            Err((code, why)) => return self.finish(op, Some(run.id), State::Failed, code, format!("{why}. {}.{note}", again(&listed))).await,
        };
        // The worktree goes with the session, and the report in it was never committed: it is
        // kept first, as the last thing before Claude Code is asked. A keeping that failed is no
        // "there is no report", and nothing is removed on it.
        let keep = self.keep_report(run.id).await;
        if let run_report::Keep::Failed(why) = &keep {
            let text = format!(
                "the run's {} could not be kept, and its worktree would go with the session: {why}. Nothing was removed. A removal can be asked for again once that is put right.{note}",
                run_report::FILE
            );
            return self.finish(op, Some(run.id), State::Failed, "report_not_kept", text).await;
        }
        let kept = self.kept_note(run.id, &keep).await;
        self.follow_ups.rests().moved(run.id);
        let reply = self.claude.remove(&short, discard, run.folder()).await;
        match read_removal(&reply, &short) {
            Told::Done => {
                self.end_run(run.id).await?;
                self.finish(op, Some(run.id), State::Succeeded, "removed", format!("session {short} was removed.{kept}{note}")).await
            }
            // Claude Code's own refusal, passed on word for word; what became of the report after it, on a line of its own.
            Told::Refused => self.finish(op, Some(run.id), State::Failed, "refused_by_claude", format!("{}\n{}{note}", said(&reply), kept.trim_start())).await,
            Told::NotRun => self.finish(op, Some(run.id), State::Failed, "not_run", format!("the removal could not be run: {}.{kept}{note}", said(&reply))).await,
            Told::Unknown => {
                let how = match reply.ran {
                    Ran::TimedOut => "it did not answer in time".to_string(),
                    Ran::Finished { code: None } => "its end was not seen".to_string(),
                    _ => format!("it ended with an error that is no refusal known here ({})", said(&reply).lines().next().unwrap_or("it said nothing")),
                };
                let text = format!("whether session {short} was removed is not known: {how}. The removal may still happen. Nothing is sent to the session until this is settled, or until you give it up.{kept}{note}");
                self.finish(op, Some(run.id), State::Unknown, "outcome_unknown", text).await
            }
        }
    }

    /// The user's word that a start, or a wake, whose outcome is not known
    /// did not happen. The user's alone. It is their word and no proof: the
    /// command that was given up may still arrive afterwards.
    ///
    /// A start: its run is ended, so that the task can be started again. Not
    /// while a session is listed under the run's name (looking again takes
    /// that one), and not while the list cannot be read whole.
    ///
    /// A wake: it is given up, and its message becomes the user's to decide,
    /// in one change; the run and its session stay the task's, and the next
    /// message may wake the session. What the list shows does not matter
    /// here: a session that is running does not say that the wake arrived.
    ///
    /// A stop, a removal, a "deliver now" or an opening in a terminal that
    /// is not settled is given up with it.
    pub async fn release(&self, task_id: i64, by: Actor) -> Result<Report> {
        self.release_of(task_id, None, by).await
    }

    /// [`Self::release`], asked of the run `of` when it names one: what was
    /// given up on the user's word about one run is never another run's
    /// ([`Self::users_only`]).
    pub async fn release_of(&self, task_id: i64, of: Option<i64>, by: Actor) -> Result<Report> {
        let _one = self.one_at_a_time(task_id).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        self.task(task_id).await?;
        let op = match self.users_only(task_id, "release", by, of).await? {
            Ok(op) => op,
            Err(refused) => return Ok(refused),
        };
        let Some(run) = self.live_run(task_id).await? else {
            return self.finish(op, None, State::Failed, "nothing_to_release", "the task has no start or wake that is unsettled").await;
        };
        if run.session.is_some() {
            return self.release_unsettled(op, &run).await;
        }
        let lists = self.listed_in(run.folder()).await;
        let Some(listed) = lists.as_ref().and_then(|lists| lists.in_folder(run.folder())).filter(|listed| listed.unreadable() == 0) else {
            let text = "Claude Code's list of sessions cannot be read whole, so whether the run's session is there cannot be told";
            return self.finish(op, Some(run.id), State::Failed, "registry_unreadable", text).await;
        };
        if !registry::named(listed, &run.name).is_empty() {
            let text = format!("a session named {} is listed; looking again takes it as the task's", run.name);
            return self.finish(op, Some(run.id), State::Failed, "session_listed", text).await;
        }
        self.end_run(run.id).await?;
        // The start it settles: it did not happen, on the user's word.
        sqlx::query("UPDATE ops SET state = 'failed', outcome = 'released: given up by the user', finished_at = ? WHERE run_id = ? AND kind = 'start' AND state IN ('running', 'unknown')")
            .bind(now())
            .bind(run.id)
            .execute(self.db.pool())
            .await?;
        self.finish(op, Some(run.id), State::Succeeded, "released", format!("the run {} was given up; the task can be started again", run.name)).await
    }

    /// The half of [`Self::release`] for a run that has its session: every
    /// wake, stop, removal, "deliver now" and opening in a terminal of it
    /// that was begun and is not settled is given up. The user's word needs nothing from the list:
    /// whether the session is running now says nothing about a command that
    /// may still be on its way.
    async fn release_unsettled(&self, op: i64, run: &Run) -> Result<Report> {
        let a_wake = self.wake_unsettled(run.id).await?;
        if !a_wake && self.lifecycle_unsettled(run.id, None).await?.is_none() && !self.attach_unsettled(run.id).await? {
            return self.finish(op, Some(run.id), State::Failed, "nothing_to_release", "the task has nothing that was begun and is not settled").await;
        }
        // One change: they are given up and what each wake among them
        // carried becomes the user's to decide, or neither.
        let mut giving_up = self.db.begin_writing().await?;
        let given_up = sqlx::query(
            "UPDATE ops SET state = 'failed', outcome = 'released: given up by the user', finished_at = ? WHERE run_id = ? AND kind IN ('resume', 'stop', 'remove', 'deliver_now', 'attach') AND state IN ('running', 'unknown') RETURNING payload",
        )
        .bind(now())
        .bind(run.id)
        .fetch_all(&mut *giving_up)
        .await?;
        for row in given_up {
            let payload: Option<String> = row.try_get("payload")?;
            let payload = payload.as_deref().and_then(|payload| serde_json::from_str::<serde_json::Value>(payload).ok());
            if let Some((tag, offer)) = payload.as_ref().and_then(|payload| payload["tag"].as_str().zip(payload["offer"].as_i64())) {
                FollowUps::mark_uncertain_within(&mut giving_up, tag, offer).await?;
            }
        }
        giving_up.commit().await?;
        let text = "what was begun for this session and not settled was given up. What becomes of a message a wake carried is yours to decide. \
                    If a command that was given up arrives after all, it still does what it was sent to do";
        self.finish(op, Some(run.id), State::Succeeded, "released", text).await
    }

    /// Put the task on hold, or take it off: while it is on hold none of its
    /// messages is delivered. The user's alone: a hold is how a session its
    /// user stopped stays stopped. Anyone else gets an error, and nothing is
    /// written down here for it.
    pub async fn hold(&self, task_id: i64, on: bool, by: Actor) -> Result<()> {
        ensure!(by.users_powers(), "only you can put a task on hold or take it off");
        self.set_hold(task_id, on).await
    }

    async fn set_hold(&self, task_id: i64, on: bool) -> Result<()> {
        let done = sqlx::query("UPDATE tasks SET hold = ?, updated_at = ? WHERE id = ?").bind(on).bind(now()).bind(task_id).execute(self.db.pool()).await?;
        ensure!(done.rows_affected() == 1, "there is no task {task_id}");
        Ok(())
    }

    /// Open the task's session in a terminal of the user's: `claude attach`
    /// run as a client of that session. The terminal is the caller's
    /// (`src/native/view.rs`); whose session it is, whether it may be opened
    /// now, and what is written down for it are decided here, while the
    /// task is this call's own.
    ///
    /// `live` is asked for the run's terminal if it has one whose client
    /// still runs. That one is shown again: nothing is started, so nothing
    /// is asked of Claude Code and none of a wake's checks is made. (That it
    /// is shown is written down, so the database has to take the write.)
    ///
    /// Otherwise `attach` is to start a client, with the run, the short id
    /// to attach to, and the folder to start it in. **A client that is
    /// newly started may wake the session:** it wakes one that has no
    /// process, and one that the list shows alive may have stopped by the
    /// time the client reaches it. `claude attach` has no way of being told
    /// to leave a stopped session as it is. So every opening that starts a
    /// client is an activation, whatever the list shows of the session:
    ///
    /// - it is held to what a wake is held to ([`Self::not_set_going`]: the
    ///   project's limit, the checkout, the settings file written anew), and
    ///   is not made while a wake of the session is unsettled, whose command
    ///   would start a copy of a session the client had woken;
    /// - it is written down in one change before the client is started: an
    ///   operation, and the run as open in a view;
    /// - that operation stays open until its client has ended, and only a
    ///   client that left by itself settles it: see [`Self::close_view`]
    ///   and the module's words on an opening;
    /// - and it is not made while an earlier opening of the session is not
    ///   settled: that one's client may still arrive, and a second client's
    ///   end would say nothing of it. An ordinary opening is no word of the
    ///   user's about the earlier one; [`Self::release`] is.
    ///
    /// Nothing is opened when the list does not show the session alive or
    /// with no process (no row, a state that cannot be told, a list that
    /// cannot be read), when the session is not the run's own beyond doubt,
    /// or while a stop, a removal or a "deliver now" of it is not settled.
    /// A hold keeps no terminal shut: the hold is on what is sent by itself,
    /// and a terminal is its user's own.
    ///
    /// `publish` is asked last, once all that had to be written is written:
    /// it makes the terminal known as the task's newest view, and what it
    /// gives is what the caller gets. A view that could not be written down
    /// is never made known, so the view that was open before stays the one.
    ///
    /// `of` is the run the opening was asked for of: the one its asker was
    /// shown at the click. An opening can wait for the task while its
    /// session is removed and another is started, and would then show, or
    /// wake, a session nobody asked to see. So the task's run is compared
    /// with it once the task is this opening's own, before a terminal that
    /// is there is shown again and before a client is started; for another
    /// run nothing is opened, read from Claude Code or written (the refusal
    /// is `run_changed`, like any other refusal of an opening on no
    /// record). `None` asks for whichever run the task has.
    ///
    /// `Ok(Err(report))` is a refusal, or a terminal that could not be made.
    pub async fn open_view<M, T, L, LF, A, AF, P>(&self, task_id: i64, of: Option<i64>, live: L, attach: A, publish: P) -> Result<Result<Viewed<T>, Report>>
    where
        L: FnOnce(i64) -> LF,
        LF: std::future::Future<Output = Option<M>>,
        A: FnOnce(i64, String, PathBuf, Option<String>) -> AF,
        AF: std::future::Future<Output = Result<M>>,
        P: FnOnce(i64, M) -> T,
    {
        let _one = self.one_at_a_time(task_id).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        let task = self.task(task_id).await?;
        let refused = |code: &'static str, text: String| Ok(Err(Report::nothing(code, text)));
        let run = self.live_run(task_id).await?;
        // Asked for of one run, it opens nothing of another: looked at here,
        // with the task this opening's own, and before either way is taken.
        if let Some(asked) = of.filter(|asked| run.as_ref().map(|run| run.id) != Some(*asked)) {
            let instead = Self::instead_of_it(run.map(|run| run.id));
            return refused("run_changed", format!("this terminal was asked for of run {asked}, and {instead}. Nothing was opened"));
        }
        let Some(run) = run else {
            return refused("no_session", "the task has no run".into());
        };
        let Some(session) = run.session.clone() else {
            return refused("no_session", "the task's run has no session yet".into());
        };
        if let Some(found) = live(run.id).await {
            self.follow_ups.set_attached(run.id, true).await?;
            return Ok(Ok(Viewed { run: run.id, terminal: publish(run.id, found), op: None, wakes: false }));
        }
        let Some(project) = self.project(&task.project).await? else {
            return refused("no_project", format!("the project `{}` is not known", task.project));
        };
        // The client is started in the project's checkout, or not at all:
        // whoever makes the terminal would otherwise start it wherever the
        // app itself happens to be.
        if !project.checkout_path.is_dir() {
            return refused("checkout_missing", format!("the project's checkout is not at {}; the session is not opened anywhere else", project.checkout_path.display()));
        }
        if let Some(what) = self.lifecycle_unsettled(run.id, None).await? {
            return refused("operation_unsettled", format!("{}. Its terminal is not opened meanwhile", Self::not_settled(what)));
        }
        // One client at a time, each with its own end. The earlier one may
        // still arrive, whatever the list shows, and nothing a second
        // client does would say what became of it.
        if self.attach_unsettled(run.id).await? {
            let text = "an earlier opening of this session in a terminal is not settled: its client may still wake the session, or its end is only now being written down. \
                        No second client is started beside it. If this stays so, give that opening up, and open the session again";
            return refused("operation_unsettled", text.into());
        }
        // An opening that starts a client is an activation in the project,
        // like a start or a wake: one at a time, from this look at the list
        // on.
        let _activating = self.one_activation_in(&task.project).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        // A paused project's sessions are stopped, and a terminal would wake this one behind the
        // pause's back: refused, so that what the pause said of the project stays so.
        if let Some(since) = self.paused(&task.project).await? {
            return refused("project_paused", format!("the project is paused (since {since}): its sessions are stopped, and a terminal would wake this one. Resume the project first"));
        }
        let mut listed = self.listed_for(&task.project, &[run.folder()]).await?;
        // A session Claude Code's service retired is settled first: its terminal then wakes it,
        // as it wakes any session that has no process.
        let mut service_down = false;
        if retired_row(&listed, &run, &session) {
            match self.settle_retired(task_id, &run, &session, "user", json!({"terminal": true}), false).await? {
                Settled::NoProcess => {}
                Settled::ServiceDown => service_down = true,
                Settled::Not(kept) => return Ok(Err(Report { text: format!("{} Its terminal was not opened", kept.text), ..kept })),
            }
            listed = self.listed_for(&task.project, &[run.folder()]).await?;
        }
        let (sight, unclear) = registry::sight_and_why_in(Some(&listed), run.folder(), &session);
        let wakes = match sight {
            Sight::Working | Sight::Idle | Sight::Waiting(_) => {
                self.caught_up(&run).await?;
                false
            }
            Sight::NoProcess => true,
            // Claude Code's service is not running: the session has no process, and its terminal wakes it.
            Sight::Unknown if service_down && retired_row(&listed, &run, &session) => true,
            Sight::Gone => return refused("session_gone", "Claude Code no longer lists the session".into()),
            Sight::Unknown => {
                // Refused before anything of an opening is written down, and with when it can be.
                let (code, why) = Self::cannot_tell(unclear.as_ref());
                return refused(
                    code,
                    format!(
                        "{why}; its terminal is not opened on a guess. It can be asked for again once the list shows the session alive or stopped \
                         (opening a stopped session wakes it, within the limits any wake keeps to)"
                    ),
                );
            }
        };
        // Refused with when it can be asked for again, as on the planner, which leaves a new
        // terminal out on the same doubt ([`refused_on`], `runs.identity_doubt`).
        let short = match own_short(Some(&listed), &run) {
            Ok(short) => short,
            Err((code, why)) => {
                let text = format!("{why}. A new terminal is not opened by a short id that could reach another session. It can be asked for again once the short id is beyond doubt");
                return refused(code, text);
            }
        };
        // `claude attach` takes part of a session's name in place of an id.
        // How it reads ids is not recorded, so a session whose id holds the
        // short id anywhere is minded too.
        if let Some(also_meant) = listed.in_folder(run.folder()).and_then(|local| registry::attach_could_mean(local, &session, &short)) {
            // The short id is the session's own beyond doubt here: what keeps the terminal back is another session's name or id.
            let text = format!("{also_meant}. A new terminal is not opened while it could. It can be asked for again once no other session's name or id holds the short id");
            return refused("not_the_runs_own", text);
        }
        // From here on a client is to be started, and that client may wake
        // the session, whatever the list showed just now.
        if self.wake_unsettled(run.id).await? {
            let text = "an earlier wake of this session was begun and is not settled: it may still be on its way, and would start a copy of a session its terminal had woken. \
                        The session is not opened until its record shows that wake's message, or until you give that wake up";
            return refused("wake_unsettled", text.into());
        }
        if let Some(not_now) = self.not_set_going(&task, &run, &session, &project, &listed).await? {
            let so = if wakes {
                "Opening the session in a terminal wakes it, so it is not opened now."
            } else {
                "A terminal's client that is newly started wakes the session if it stops meanwhile, so it is held to the same, and is not started now."
            };
            return refused(not_now.code, format!("{} {so}", not_now.text));
        }
        // On record before the client is started, as one change: the
        // operation, and the run as open in a view.
        let mut writing = self.db.begin_writing().await?;
        let op = sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, state, started_at) VALUES (?, ?, 'attach', 'user', 'running', ?)")
            .bind(task_id)
            .bind(run.id)
            .bind(now())
            .execute(&mut *writing)
            .await?
            .last_insert_rowid();
        FollowUps::set_attached_within(&mut writing, run.id, true).await?;
        writing.commit().await?;
        // Whoever is in the view may give the session something: what was
        // said of its rest before this holds no longer.
        self.follow_ups.rests().moved(run.id);
        match attach(run.id, short, project.checkout_path.clone(), run.account_dir.clone()).await {
            Ok(made) => Ok(Ok(Viewed { run: run.id, terminal: publish(run.id, made), op: Some(op), wakes })),
            Err(failed) => {
                // The client is started before the last of its terminal is
                // set up: a terminal that could not be made does not say
                // that no client ran.
                let text = format!(
                    "the terminal could not be made ({failed:#}). Whether its client ran first, and may still wake the session, is not known. \
                     The session is not woken a second time, keeps its place in the project, and is not opened again, until you give this up"
                );
                // One change: no view, and an opening that is not known. If
                // it cannot be written, what was written for the opening
                // stands whole (a view, an opening under way), which holds
                // everything back until the user gives that opening up, or
                // the app is started again.
                let mut undoing = self.db.begin_writing().await?;
                FollowUps::set_attached_within(&mut undoing, run.id, false).await?;
                Self::attach_not_known(&mut *undoing, op, &text).await?;
                undoing.commit().await?;
                Ok(Err(Report { op: Some(op), run: Some(run.id), state: State::Unknown, code: "outcome_unknown", text }))
            }
        }
    }

    /// A view of `run`'s session has ended, or is to be: its close was asked
    /// for, or its client is gone. `the_end` is asked once the run's task is
    /// this call's own. It says `None` when there is no end to write down:
    /// that view (that terminal) is no longer the one this call is about (a
    /// newer view has taken its place, or it was given up already), or its
    /// client has not ended. Then nothing is changed. Otherwise it has made
    /// sure the client has ended, and says how: `Some(true)` only for a
    /// client that left by itself, without an error and without having been
    /// told to end (`SessionTerminal::exited_cleanly`).
    ///
    /// What that end means is then written down, whole: the run is no
    /// longer open in a view; the opening that client belonged to, if it is
    /// still under way, is settled when the client left by itself (it is
    /// taken to have attached and left, with nothing of it pending), and
    /// otherwise what became of it is not known (a client that was ended,
    /// or failed, may have asked for something that still happens); and
    /// with no opening left open, the list is given its moment before a "no
    /// process" of the session is believed again. Nothing the list shows
    /// settles an opening.
    ///
    /// Only then is `give_up` asked to let go of the view. If the writing
    /// failed, `give_up` is not asked, and this returns the error: the view
    /// is as it was, and the same call writes its end once the writing
    /// works.
    pub async fn close_view<S, SF, E, EF>(&self, run: i64, the_end: S, give_up: E) -> Result<bool>
    where
        S: FnOnce() -> SF,
        SF: std::future::Future<Output = Option<bool>>,
        E: FnOnce() -> EF,
        EF: std::future::Future<Output = ()>,
    {
        let task_id: Option<i64> = sqlx::query_scalar("SELECT task_id FROM runs WHERE id = ?").bind(run).fetch_optional(self.db.pool()).await?;
        let task_id = task_id.with_context(|| format!("there is no run {run}"))?;
        let _one = self.one_at_a_time(task_id).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        let Some(left_by_itself) = the_end().await else {
            return Ok(false);
        };
        self.write_view_end(run, left_by_itself).await?;
        give_up().await;
        Ok(true)
    }

    /// Write down the end of the view of `run`'s session, whole: see
    /// [`Self::close_view`]. For whoever holds the run's task.
    async fn write_view_end(&self, run: i64, left_by_itself: bool) -> Result<()> {
        let at = now();
        let mut writing = self.db.begin_writing().await?;
        FollowUps::set_attached_within(&mut writing, run, false).await?;
        let (state, outcome) = if left_by_itself {
            ("succeeded", "left: its client ended by itself, without an error")
        } else {
            (
                "unknown",
                "outcome_unknown: its client was ended, or ended with an error. What it had asked for may still happen: \
                 the session is not woken a second time, and keeps its place in the project, until you give this up",
            )
        };
        sqlx::query("UPDATE ops SET state = ?, outcome = ?, finished_at = ? WHERE run_id = ? AND kind = 'attach' AND state = 'running'")
            .bind(state)
            .bind(outcome)
            .bind(&at)
            .bind(run)
            .execute(&mut *writing)
            .await?;
        // The client was there a moment ago, and what it last asked of the
        // session may not show in the list yet: a line typed just before
        // the view was closed wakes a session that sleeps. So the list is
        // given its moment, as after a wake ([`Waits::settle`]). Not while
        // an opening is open on record: that holds the session by itself.
        sqlx::query("UPDATE runs SET set_going_at = ?1 WHERE id = ?2 AND NOT EXISTS (SELECT 1 FROM ops WHERE run_id = ?2 AND kind = 'attach' AND state IN ('running', 'unknown'))")
            .bind(&at)
            .bind(run)
            .execute(&mut *writing)
            .await?;
        writing.commit().await?;
        Ok(())
    }

    /// End the view of `run`'s session, for a stop or a removal of that
    /// session: asked only once that operation's own barrier is on record
    /// (the hold, or the removal as under way), because an open view keeps
    /// messages from the session and its end must not let one through.
    /// The task is the caller's own all the while.
    ///
    /// A client that has ended has its end written down, as
    /// [`Self::close_view`] writes it, and its view is then given up. A
    /// client that has not ended is left as it is, with everything that is
    /// on record of it: the caller goes on, and says so.
    async fn detach(&self, task_id: i64, run: i64) -> Detached {
        let Some(views) = self.detach.get().and_then(std::sync::Weak::upgrade) else {
            return Detached::NoView;
        };
        match views.see_out(task_id, run).await {
            Seen::NoView => Detached::NoView,
            Seen::StillRuns => Detached::StillRuns,
            Seen::Ended { left_by_itself } => match self.write_view_end(run, left_by_itself).await {
                Ok(()) => {
                    views.give_up(task_id, run).await;
                    Detached::Ended
                }
                Err(failed) => Detached::NotWritten(format!("{failed:#}")),
            },
        }
    }

    /// Before a task is started again: end what is left of the view of its
    /// last run. A run ends only through a removal, which ends its view
    /// itself; what can be left is a client that would not end then. It is
    /// seen out once more. `Some` names a client that still has not ended:
    /// the start goes on, and its new run gets a view of its own. An error
    /// when its end could not be written down. A task whose run has not
    /// ended is not touched: its start refuses by itself.
    pub async fn end_last_view(&self, task_id: i64) -> Result<Option<String>> {
        let _one = self.one_at_a_time(task_id).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        self.end_last_view_held(task_id).await
    }

    /// [`Self::end_last_view`], while the task is the caller's already: a
    /// start asks it only once it is about to launch, so a start that waits
    /// for room, or is refused, ends no view.
    async fn end_last_view_held(&self, task_id: i64) -> Result<Option<String>> {
        if self.live_run(task_id).await?.is_some() {
            return Ok(None);
        }
        let last: Option<i64> = sqlx::query_scalar("SELECT id FROM runs WHERE task_id = ? ORDER BY id DESC LIMIT 1").bind(task_id).fetch_optional(self.db.pool()).await?;
        let Some(last) = last else {
            return Ok(None);
        };
        match self.detach(task_id, last).await {
            Detached::NoView | Detached::Ended => Ok(None),
            Detached::StillRuns => Ok(Some(
                "The client in the view of the task's last session was asked to leave, and told to end, and has not ended. It is left as it is: its end is written down when it comes.".to_string(),
            )),
            Detached::NotWritten(why) => anyhow::bail!("the end of the view of the task's last session could not be written down: {why}"),
        }
    }

    /// Look again for the session of the task's start, if that start is not
    /// settled: see [`Self::settle_start`]. The watcher asks this when the
    /// list shows a session under the run's name. Nothing is run, and
    /// nothing else of the task is touched: an operation of another kind
    /// that is not settled stays as it is. `None` when the task has no start
    /// to look for.
    ///
    /// A start that is under way holds its task, so this waits for it and
    /// then finds it settled.
    pub async fn look_again(&self, task_id: i64) -> Result<Option<Report>> {
        let found = self.look_again_once(task_id).await?;
        if found.as_ref().is_some_and(|report| report.code == "started") {
            self.stop_if_dropped_late(task_id).await?;
        }
        Ok(found)
    }

    /// A start found after its task was dropped (marked while the start was
    /// looked for): its session is told to stop, as the drop would have told
    /// it had it been known then (EYES `bc3714a0`), under whoever dropped the
    /// task. Asked once the task's turn is let go.
    async fn stop_if_dropped_late(&self, task_id: i64) -> Result<Option<Report>> {
        let dropped_by = sqlx::query_scalar::<_, Option<String>>("SELECT status_by FROM tasks WHERE id = ? AND status = 'dropped'").bind(task_id).fetch_optional(self.db.pool()).await?;
        let Some(by) = dropped_by else {
            return Ok(None);
        };
        self.stop_dropped(task_id, if by.as_deref() == Some("driver") { Actor::Driver } else { Actor::User }).await
    }

    async fn look_again_once(&self, task_id: i64) -> Result<Option<Report>> {
        let _one = self.one_at_a_time(task_id).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        // Read once the task is this look's own.
        let Some(run) = self.live_run(task_id).await? else {
            return Ok(None);
        };
        if run.session.is_some() || run.settings.is_none() {
            // Its session is recorded. Or its launch was never made, which
            // is for `reconcile` to say.
            return Ok(None);
        }
        let open = sqlx::query("SELECT id, requested_by FROM ops WHERE run_id = ? AND kind = 'start' AND state IN ('running', 'unknown') ORDER BY id DESC LIMIT 1")
            .bind(run.id)
            .fetch_optional(self.db.pool())
            .await?;
        let Some(open) = open else {
            return Ok(None);
        };
        let (op, by): (i64, String) = (open.try_get("id")?, open.try_get("requested_by")?);
        let task = self.task(task_id).await?;
        let by = if by == "driver" { "driver" } else { "user" };
        Ok(Some(self.settle_start(op, &task, run.id, &run.name, by, None, None).await?))
    }

    /// Settle every operation that is still written down as under way, or as
    /// unknown, by looking at Claude Code's list. Nothing is run again.
    pub async fn reconcile(&self) -> Result<Vec<Report>> {
        let open = Self::open_ops(&self.db).await?;
        let mut settled = Vec::new();
        for (op, task_id) in open {
            if let Some(report) = self.settle_open(op, task_id, Defer::Nothing, None).await? {
                settled.push(report);
            }
        }
        Ok(settled)
    }

    /// [`Self::reconcile`] at the app's start, in two halves, so that the
    /// planner does not wait on `claude` (#197). This half settles, at once,
    /// every operation that needs no `claude` command to settle, and gives
    /// back the starts that do (a start whose launch was made and whose
    /// session is not recorded: it is looked for in Claude Code's list), for
    /// [`Self::reconcile_starts`] to settle beside the open planner.
    ///
    /// Which operations are looked at is read here, once, before the area
    /// opens: an operation begun by this run of the app is never taken for
    /// one the last run left.
    pub async fn reconcile_at_boot(&self) -> Result<(Vec<Report>, Vec<(i64, i64)>)> {
        let open = Self::open_ops(&self.db).await?;
        let (mut settled, mut later) = (self.reconcile_codex_at_boot().await?, Vec::new());
        for (op, task_id) in open {
            match self.settle_open(op, task_id, Defer::ListedStarts, None).await? {
                Some(report) => settled.push(report),
                None => later.push((op, task_id)),
            }
        }
        // What was put off is asked again when it is settled: one that was settled meanwhile is passed over there.
        let later = {
            let mut kept = Vec::new();
            for (op, task_id) in later {
                let still: Option<i64> = sqlx::query_scalar("SELECT id FROM ops WHERE id = ? AND state IN ('running', 'unknown')").bind(op).fetch_optional(self.db.pool()).await?;
                if still.is_some() {
                    kept.push((op, task_id));
                }
            }
            kept
        };
        Ok((settled, later))
    }

    /// The starts [`Self::reconcile_at_boot`] put off: each folder's list is
    /// read once, for all of them, and each start is settled on that one
    /// reading, as [`Self::settle_start`] settles a start whose reply is not
    /// known. Each start is still settled under its task's turn, and read
    /// again there: one that was settled meanwhile (a look again, a release)
    /// is passed over. `told` is told of each task once its start is settled.
    pub async fn reconcile_starts(&self, starts: Vec<(i64, i64)>, told: impl Fn(i64)) -> Result<Vec<Report>> {
        if starts.is_empty() {
            return Ok(Vec::new());
        }
        let ops: Vec<i64> = starts.iter().map(|(op, _)| *op).collect();
        let mut folders: Vec<Option<String>> = sqlx::query_scalar(
            "SELECT DISTINCT r.account_dir FROM ops o JOIN runs r ON r.id = o.run_id WHERE o.id IN (SELECT value FROM json_each(?)) ORDER BY r.account_dir",
        )
        .bind(serde_json::to_string(&ops)?)
        .fetch_all(self.db.pool())
        .await?;
        folders.dedup();
        let lists = Lists::of(self.claude.as_ref(), folders).await;
        let mut settled = Vec::new();
        for (op, task_id) in starts {
            if let Some(report) = self.settle_open(op, task_id, Defer::Nothing, Some(&lists)).await? {
                if report.code == "started" {
                    if let Some(stopped) = self.stop_if_dropped_late(task_id).await? {
                        tracing::info!(target: "native", task = task_id, code = stopped.code, "a start found after its task was dropped: {}", stopped.text);
                    }
                }
                settled.push(report);
                told(task_id);
            }
        }
        Ok(settled)
    }

    /// The operations that are written down as under way, or as unknown:
    /// `(op, task)`, oldest first.
    /// Settle the open start operation of Codex run `run` once its brief is
    /// known to have been taken (`dispatch_state = 'accepted'`, from the
    /// start's own answer or a later observation): the operation succeeds
    /// and the task is running (unless it was marked done or dropped
    /// meanwhile), in one change. `None` when there is no such operation or
    /// the brief is not known to be taken.
    pub(crate) async fn settle_codex_start(&self, run: i64) -> Result<Option<Report>> {
        let open: Option<(i64, i64, String, String, Option<String>)> = sqlx::query_as(
            "SELECT o.id, o.task_id, o.requested_by, r.name_tag, c.thread_id FROM ops o JOIN runs r ON r.id = o.run_id JOIN codex_runs c ON c.run_id = r.id
              WHERE o.run_id = ? AND o.kind = 'start' AND o.state IN ('running', 'unknown') AND c.dispatch_state = 'accepted' ORDER BY o.id DESC LIMIT 1",
        )
        .bind(run)
        .fetch_optional(self.db.pool())
        .await?;
        let Some((op, task, by, name, thread)) = open else { return Ok(None) };
        let text = format!("run {name} started as Codex thread {}; its brief was taken", thread.as_deref().unwrap_or("unknown"));
        let mut change = self.db.begin_writing().await?;
        sqlx::query("UPDATE tasks SET status = 'running', status_by = ?, status_at = ?, updated_at = ? WHERE id = ? AND status NOT IN ('done', 'dropped')")
            .bind(&by)
            .bind(now())
            .bind(now())
            .bind(task)
            .execute(&mut *change)
            .await?;
        let settled = sqlx::query("UPDATE ops SET state = 'succeeded', outcome = ?, finished_at = ?, run_id = ? WHERE id = ? AND state IN ('running', 'unknown')")
            .bind(format!("started: {text}"))
            .bind(now())
            .bind(run)
            .bind(op)
            .execute(&mut *change)
            .await?
            .rows_affected();
        change.commit().await?;
        Ok((settled == 1).then_some(Report { op: Some(op), run: Some(run), state: State::Succeeded, code: "started", text }))
    }

    /// At the app's start: the start operations of Codex runs that the last
    /// run of the app left open. A brief known to be taken is settled as
    /// started; one whose answer was lost stays `unknown` for the watcher's
    /// observations to settle; a start that broke off before its brief left
    /// ends its run, with a doubt kept on it when a thread may exist.
    async fn reconcile_codex_at_boot(&self) -> Result<Vec<Report>> {
        let open: Vec<(i64, i64, String, Option<String>)> = sqlx::query_as(
            "SELECT o.id, r.id, c.dispatch_state, c.thread_id FROM ops o JOIN runs r ON r.id = o.run_id JOIN codex_runs c ON c.run_id = r.id
              WHERE o.kind = 'start' AND r.runtime = 'codex' AND (o.state = 'running' OR (o.state = 'unknown' AND c.dispatch_state = 'accepted')) ORDER BY o.id",
        )
        .fetch_all(self.db.pool())
        .await?;
        let mut settled = Vec::new();
        for (op, run, dispatch, thread) in open {
            match dispatch.as_str() {
                "accepted" => settled.extend(self.settle_codex_start(run).await?),
                "sending" | "sent" | "uncertain" => {
                    sqlx::query("UPDATE ops SET state = 'unknown', outcome = 'dispatch_uncertain: the app stopped before the brief was known to be taken' WHERE id = ? AND state = 'running'").bind(op).execute(self.db.pool()).await?;
                }
                _ => {
                    self.end_run(run).await?;
                    let doubt = "a start that broke off before its brief was sent: a thread may exist that bot-hq could not check";
                    sqlx::query("UPDATE codex_runs SET cleanup_doubt = COALESCE(cleanup_doubt, ?) WHERE run_id = ? AND thread_id IS NULL").bind(doubt).bind(run).execute(self.db.pool()).await?;
                    let (state, code) = if thread.is_some() { (State::Failed, "not_started") } else { (State::Unknown, "thread_uncertain") };
                    settled.push(self.finish(op, Some(run), state, code, "the app stopped before the start's brief was sent; nothing was sent to the run's thread").await?);
                }
            }
        }
        Ok(settled)
    }

    /// The operations left open, but a Codex run's: a Codex run is not
    /// settled by Claude Code's lists, and its observations settle it.
    async fn open_ops(db: &NativeDb) -> Result<Vec<(i64, i64)>> {
        Ok(sqlx::query_as(
            "SELECT id, task_id FROM ops WHERE state IN ('running', 'unknown')
                AND NOT EXISTS (SELECT 1 FROM runs r WHERE r.id = ops.run_id AND r.runtime = 'codex') ORDER BY id",
        )
        .fetch_all(db.pool())
        .await?)
    }

    /// Settle one operation [`Self::reconcile`] found open, under its task's
    /// turn. `None`: it was settled meanwhile, or it is a start `defer` puts
    /// off. `listed`: the lists to settle a start on, read once for several
    /// (`None`: the start reads its folder's list itself).
    async fn settle_open(&self, op: i64, task_id: i64, defer: Defer, listed: Option<&Lists>) -> Result<Option<Report>> {
        // Only which operations to look at is taken from the first reading.
        // An operation that is under way goes on while its turn is waited
        // for: a start gets its run, and may end. So everything about an
        // operation is read once the task is this look's own.
        let _one = self.one_at_a_time(task_id).await;
        // Whoever asked may have lost the word to while this waited.
        crate::native::asked::still().await?;
        let now_open = sqlx::query("SELECT run_id, kind, requested_by, state, payload, outcome FROM ops WHERE id = ? AND state IN ('running', 'unknown')").bind(op).fetch_optional(self.db.pool()).await?;
        let Some(row) = now_open else {
            // Settled while this waited its turn.
            return Ok(None);
        };
        let (state, outcome): (String, Option<String>) = (row.try_get("state")?, row.try_get("outcome")?);
        let (run_id, kind, by): (Option<i64>, String, String) = (row.try_get("run_id")?, row.try_get("kind")?, row.try_get("requested_by")?);
        let run = match run_id {
            Some(run_id) => {
                let sql = format!("{} WHERE r.id = ?", Self::RUNS);
                sqlx::query(&sql).bind(run_id).fetch_optional(self.db.pool()).await?.as_ref().map(Self::run_of).transpose()?
            }
            None => None,
        };
        let report = match (kind.as_str(), run) {
            ("start", None) => self.finish(op, None, State::Failed, "not_started", "the start was written down and never made").await?,
            ("start", Some(run)) if run.session.is_some() => {
                // Written down by a build that recorded the session apart from the task's word: the
                // word is put right here, unless the task was marked done or dropped since.
                sqlx::query("UPDATE tasks SET status = 'running', status_at = ?1, updated_at = ?1 WHERE id = ?2 AND status = 'agreed'").bind(now()).bind(task_id).execute(self.db.pool()).await?;
                self.finish(op, Some(run.id), State::Succeeded, "started", "the session was recorded").await?
            }
            ("start", Some(run)) if run.settings.is_none() => {
                // The app went away before the launch was made.
                self.end_run(run.id).await?;
                self.finish(op, Some(run.id), State::Failed, "not_started", "the run was written down and the launch never made").await?
            }
            // Looked for in Claude Code's list: put off, when the caller says so.
            ("start", Some(_)) if defer == Defer::ListedStarts => return Ok(None),
            ("start", Some(run)) => {
                let task = self.task(task_id).await?;
                let by = if by == "driver" { "driver" } else { "user" };
                self.settle_start_on(op, &task, run.id, &run.name, by, None, None, listed).await?
            }
            ("resume", Some(run)) => {
                // That the session is alive now would not say that this wake arrived.
                // Its message in the session's record does: see `wake_not_known`.
                let text = "whether the wake went out is not known. Its message is not sent again on a guess, and the session is not woken again until this is settled";
                self.wake_not_known(op, run.id, text.to_string()).await?
            }
            ("attach", Some(run)) => {
                // Its client was this app's own, and went with the app:
                // nobody saw it leave. Nothing the list shows now says
                // what it had asked for.
                let text = "the app went away while this opening was under way: what became of its client is not known. \
                            The session is not woken a second time, keeps its place in the project, and is not opened again, until you give this up";
                Self::attach_not_known(self.db.pool(), op, text).await?;
                Report { op: Some(op), run: Some(run.id), state: State::Unknown, code: "outcome_unknown", text: text.into() }
            }
            // Not known already: its words and its time are kept as they are (EYES 93d43bc8). The time
            // is what a settle stop's looks are counted from, and the words say why it is not known.
            (_, run) if state == "unknown" => Report {
                op: Some(op),
                run: run.map(|run| run.id),
                state: State::Unknown,
                code: "outcome_unknown",
                text: outcome.unwrap_or_default(),
            },
            (_, run) => self.finish(op, run.map(|run| run.id), State::Unknown, "outcome_unknown", "the operation was cut short; look at the task").await?,
        };
        Ok(Some(report))
    }
}

/// What [`Runner::settle_open`] puts off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Defer {
    /// Nothing: every operation is settled now.
    Nothing,
    /// A start that is looked for in Claude Code's list.
    ListedStarts,
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::native::followups::is_tag;
    use crate::native::rest::Word;
    use futures::future::BoxFuture;
    use serde_json::Value;
    use std::collections::VecDeque;
    use std::ffi::OsString;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex as Kept;

    const SESSIONS: [&str; 4] = [
        "2db186c2-7d3d-43d9-9ecd-d75125f27323",
        "56898fcb-79be-4d7b-a1b3-0aa0273a2fab",
        "9fd2128a-c57b-4bb8-8c7c-fa10421260d2",
        "d71676b4-ebaf-429e-9f61-a718444ff370",
    ];
    const COPY: &str = "c93875f1-e91b-4476-a419-b57c595bd69a";
    /// The session of a run of another project, under another config folder ([`World::elsewhere`]).
    const ELSEWHERE: &str = "e5e1a3c0-6b1d-4c4e-9a52-3f0d2b7c8e11";

    fn short(session: &str) -> &str {
        &session[..8]
    }

    /// What a launch does in the stand-in.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Launch {
        Runs,
        /// The session starts, and the command is killed at its time limit before it says so.
        RunsWithItsReplyLost,
        /// The command is killed at its time limit and nothing was started.
        IsLostAndNothingRuns,
        NotTrusted,
        ExitsWithAnError,
        /// The command was never run: the program is not there.
        NeverRuns,
        /// It says it started a session, and none is listed.
        SaysItRanAndNothingIsListed,
        /// It names one session, and the list shows another under the run's name.
        NamesAnotherSessionThanTheList,
        /// The session runs, and the list shows it only at the third look.
        RunsAndIsListedAtTheThirdLook,
        /// The session runs in a worktree under the checkout, as Claude
        /// Code makes one for a session it is given `-w` for.
        RunsInAWorktree(Place),
        /// The launch panics in bot-hq, after the command may have been run.
        Panics,
    }

    /// Where the stand-in makes the worktree of a session it starts, and
    /// where the list then shows the session.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Place {
        /// The folder the run's own name gives: the run's own worktree.
        Own,
        /// A folder of another name.
        Another,
        /// The run's own folder is a link to a folder somewhere else, and the list names the link.
        OwnThroughALink,
        /// The same, and the list names the folder the link leads to.
        WhereALinkLeads,
        /// The run's own worktree, as Claude Code's list really comes to
        /// show it: the checkout at the first two looks, the worktree from
        /// the third on.
        OwnAfterTwoLooks,
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Wake {
        Wakes,
        /// It wakes the session, and the list goes on showing it with no process.
        WakesAndTheListDoesNotShowItYet,
        /// The command does not answer while anybody waits for it, and goes
        /// on by itself: it wakes the session when the test says so
        /// (`Fake::arrive`).
        IsStillOnItsWayWhenItsCallerGoesAway,
        /// The session takes the message, and whoever reads its record has
        /// accepted it before the command answers, with an error.
        IsAcceptedBeforeItAnswersWithAnError,
        /// It says it woke a session that is not the run's.
        SaysItWokeAnotherSession,
        /// The session was alive after all: Claude Code starts a copy.
        StartsACopy,
        /// It says it started a copy, and the list does not show one.
        SaysItStartedACopyAndNoneIsListed,
        /// It exits with an error, and nothing else can be seen of it.
        ExitsWithAnError,
        /// The session takes the prompt and acts on it, is gone again before
        /// anybody looks, and the command exits with an error.
        TakesTheMessageThenExitsWithAnError,
        /// It exits with an error, and the session is alive afterwards.
        ExitsWithAnErrorAndTheSessionIsAlive,
        /// The command was never run: the program is not there.
        NeverRuns,
        TimesOut,
        NotTrusted,
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Stop {
        Stops,
        ChangesNothing,
        /// The command is killed at its time limit, and the session goes on.
        TimesOutAndTheSessionGoesOn,
        /// The command is killed at its time limit, and the session has no process afterwards.
        TimesOutAndTheSessionStops,
        /// The command's end is not seen, and the session has no process afterwards.
        IsLostAndTheSessionStops,
        /// It exits with an error that is no refusal anybody recorded.
        ExitsWithAnError,
        /// The command was never run: the program is not there.
        NeverRuns,
        /// It answers that it stopped, and the list cannot be read from then on.
        AndTheListCannotBeRead,
        /// It answers that it stopped, and the list has no row for the session from then on.
        AndTheRowIsGone,
        /// It answers that it stopped, the row shows no process, and an entry that names no
        /// session is listed beside it from then on.
        AndAnEntryNobodyCanReadIsListed,
    }

    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Remove {
        Removes,
        Refuses(&'static str),
        /// The command does not answer while anybody waits for it, and goes
        /// on by itself: it removes the session when the test says so
        /// (`Fake::removal_arrives`).
        IsStillOnItsWayWhenItsCallerGoesAway,
        /// The command's end is not seen. The session is still listed.
        IsLost,
        /// The command was never run.
        NeverRuns,
    }

    /// How the stand-in's list shows a session.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Shown {
        /// As Claude Code's list shows a session for a moment after it was
        /// started or woken (seen on 2.1.328): at work by its state, and
        /// with no status yet. Whether it has a process id then was not
        /// recorded; the list is read the same either way.
        JustSetGoing,
        Working,
        Idle,
        Waiting,
        NoProcess,
        Absent,
    }

    /// A stand-in for `claude`: it says what the test tells it to, keeps a
    /// list of sessions like Claude Code's own, and notes what it was asked
    /// and what the database held at that moment.
    struct Fake {
        db: NativeDb,
        calls: Kept<Vec<String>>,
        /// At each launch and wake: the operations (`kind state`), the
        /// follow-ups (`state route`) and the runs' names as the database
        /// had them.
        seen: Kept<Vec<(Vec<String>, Vec<String>, Vec<String>)>>,
        rows: Kept<Vec<Value>>,
        unreadable: AtomicBool,
        launches: Kept<VecDeque<Launch>>,
        wakes: Kept<VecDeque<Wake>>,
        stops: Kept<VecDeque<Stop>>,
        removes: Kept<VecDeque<Remove>>,
        started: Kept<usize>,
        /// When set, a launch waits here until the test lets it go on.
        gate: Kept<Option<Arc<tokio::sync::Semaphore>>>,
        /// When set, a read of the list waits here.
        list_gate: Kept<Option<Arc<tokio::sync::Semaphore>>>,
        /// When set, a stop waits here.
        stop_gate: Kept<Option<Arc<tokio::sync::Semaphore>>>,
        /// When set, a removal waits here.
        remove_gate: Kept<Option<Arc<tokio::sync::Semaphore>>>,
        /// A row the list will show after so many more looks.
        late: Kept<Option<(usize, Value)>>,
        /// Sessions the list will show somewhere else after so many more
        /// looks: the looks left, the session, and where it is then.
        moves: Kept<Vec<(usize, String, PathBuf)>>,
        /// Every prompt a session took.
        taken: Kept<Vec<String>>,
        /// When set, what the list shows after the next wake that starts a
        /// copy, instead of the copy's usual row.
        copy_rows: Kept<Option<Vec<Value>>>,
        /// When set, the session the next such wake says its copy is of.
        copy_of: Kept<Option<&'static str>>,
        /// When set, the whole list as it is once the next wake has been made.
        list_after_wake: Kept<Option<Vec<Value>>>,
        /// At each stop: whether each task was on hold at that moment.
        held_at_stop: Kept<Vec<Vec<i64>>>,
        /// Wakes that are still on their way: the session and its prompt.
        on_its_way: Kept<Vec<(String, String)>>,
        /// Removals that are still on their way: the short id each was given.
        removals_on_their_way: Kept<Vec<String>>,
        /// What `claude daemon status` says: `None` for a service that runs.
        service: Kept<Option<ServiceSays>>,
        /// Folders whose list cannot be read, beside `unreadable` for every folder.
        unreadable_in: Kept<Vec<String>>,
        /// Folders whose list answers only after so long (and then as it would have).
        stalls_in: Kept<Vec<(String, Duration)>>,
        /// Folders whose list is cut off at `claude`'s time limit.
        timed_out_in: Kept<Vec<String>>,
        /// The default folder's list alone cannot be read.
        default_unreadable: AtomicBool,
        /// What the checks of whether the API answers come to, in turn; an answer when none is left.
        probes: Kept<VecDeque<CliReply>>,
        /// A change made to the database while a check is under way.
        probe_then: Kept<Option<&'static str>>,
    }

    /// The stand-in's own mark of the folder a row is listed under: absent for
    /// the default folder, and taken off before the list is printed.
    const FOLDER_KEY: &str = "bhqFolder";

    /// A call's note, with the folder it was made under when that is not the default.
    fn under(call: String, account: Option<&str>) -> String {
        match account {
            Some(folder) => format!("{call} @{folder}"),
            None => call,
        }
    }

    /// The folder a row of the stand-in's list is under.
    fn folder_of(row: &Value) -> Option<&str> {
        row[FOLDER_KEY].as_str()
    }

    /// What the stand-in's `claude daemon status` says of a service that does not run as usual.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum ServiceSays {
        /// Not running, with no worker in its roster: as recorded.
        DownWithNoWorkers,
        /// Not running, with a worker left in its roster.
        DownWithAWorkerLeft,
        /// The command does not answer in time.
        Nothing,
    }

    fn ok(stdout: String) -> CliReply {
        CliReply { ran: Ran::Finished { code: Some(0) }, stdout, stderr: String::new() }
    }

    fn failed(stderr: &str) -> CliReply {
        CliReply { ran: Ran::Finished { code: Some(1) }, stdout: String::new(), stderr: stderr.to_string() }
    }

    fn timed_out() -> CliReply {
        CliReply { ran: Ran::TimedOut, stdout: String::new(), stderr: String::new() }
    }

    impl Fake {
        fn new(db: NativeDb) -> Self {
            Self {
                db,
                calls: Default::default(),
                seen: Default::default(),
                rows: Default::default(),
                unreadable: AtomicBool::new(false),
                launches: Default::default(),
                wakes: Default::default(),
                stops: Default::default(),
                removes: Default::default(),
                started: Default::default(),
                gate: Default::default(),
                list_gate: Default::default(),
                stop_gate: Default::default(),
                remove_gate: Default::default(),
                late: Default::default(),
                moves: Default::default(),
                taken: Default::default(),
                copy_rows: Default::default(),
                copy_of: Default::default(),
                list_after_wake: Default::default(),
                held_at_stop: Default::default(),
                on_its_way: Default::default(),
                removals_on_their_way: Default::default(),
                service: Default::default(),
                unreadable_in: Default::default(),
                stalls_in: Default::default(),
                timed_out_in: Default::default(),
                default_unreadable: AtomicBool::new(false),
                probes: Default::default(),
                probe_then: Default::default(),
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }

        /// The calls that are not reads of the list, nor of the service's status.
        fn commands(&self) -> Vec<String> {
            self.calls().into_iter().filter(|call| !call.starts_with("agents") && !call.starts_with("service")).collect()
        }

        async fn note(&self, call: String, with_database: bool) {
            self.calls.lock().unwrap().push(call);
            if with_database {
                let ops: Vec<String> = sqlx::query_scalar("SELECT kind || ' ' || state FROM ops ORDER BY id").fetch_all(self.db.pool()).await.unwrap();
                let follow_ups: Vec<String> =
                    sqlx::query_scalar("SELECT state || ' ' || COALESCE(claim_route, '-') FROM follow_ups ORDER BY id").fetch_all(self.db.pool()).await.unwrap();
                let runs: Vec<String> = sqlx::query_scalar("SELECT name_tag FROM runs ORDER BY id").fetch_all(self.db.pool()).await.unwrap();
                self.seen.lock().unwrap().push((ops, follow_ups, runs));
            }
        }

        /// Show a session in the list as `how`, in `cwd`, under the folder its
        /// row is under already (the default folder for a new row).
        fn show(&self, session: &str, name: Option<&str>, how: Shown, cwd: &Path) {
            let folder = self.rows.lock().unwrap().iter().find(|row| row["sessionId"] == session).and_then(|row| folder_of(row).map(str::to_string));
            self.show_in(folder.as_deref(), session, name, how, cwd);
        }

        /// Show a session in the list of the folder `account` as `how`, in `cwd`.
        fn show_in(&self, account: Option<&str>, session: &str, name: Option<&str>, how: Shown, cwd: &Path) {
            let mut rows = self.rows.lock().unwrap();
            let name = name.map(str::to_string).or_else(|| {
                rows.iter().find(|row| row["sessionId"] == session && folder_of(row) == account).and_then(|row| row["name"].as_str().map(str::to_string))
            });
            rows.retain(|row| row["sessionId"] != session || folder_of(row) != account);
            let mut row = json!({"id": short(session), "sessionId": session, "kind": "background", "cwd": cwd.display().to_string(), "startedAt": 1});
            if let Some(name) = name {
                row["name"] = json!(name);
            }
            if let Some(folder) = account {
                row[FOLDER_KEY] = json!(folder);
            }
            match how {
                Shown::Absent => return,
                Shown::JustSetGoing => row["state"] = json!("working"),
                Shown::NoProcess => row["state"] = json!("done"),
                Shown::Working => (row["pid"], row["status"], row["state"]) = (json!(4242), json!("busy"), json!("working")),
                Shown::Idle => (row["pid"], row["status"], row["state"]) = (json!(4242), json!("idle"), json!("done")),
                Shown::Waiting => {
                    (row["pid"], row["status"], row["state"]) = (json!(4242), json!("waiting"), json!("blocked"));
                    row["waitingFor"] = json!("input needed");
                }
            }
            rows.push(row);
        }

        /// The wakes that were still on their way arrive: each session takes its prompt and runs.
        fn arrive(&self) {
            let arriving: Vec<(String, String)> = self.on_its_way.lock().unwrap().drain(..).collect();
            for (session, prompt) in arriving {
                self.taken.lock().unwrap().push(prompt);
                let at = self.cwd_of(&session);
                self.show(&session, None, Shown::Working, &at);
            }
        }

        /// The removals that were still on their way arrive: each session goes from the list.
        fn removal_arrives(&self) {
            let arriving: Vec<String> = self.removals_on_their_way.lock().unwrap().drain(..).collect();
            self.rows.lock().unwrap().retain(|row| !arriving.iter().any(|short_id| row["id"] == short_id.as_str()));
        }

        fn cwd_of(&self, session: &str) -> PathBuf {
            let rows = self.rows.lock().unwrap();
            let row = rows.iter().find(|row| row["sessionId"] == session).expect("the session is listed");
            PathBuf::from(row["cwd"].as_str().unwrap())
        }
    }

    impl ClaudeCli for Fake {
        fn launch_selected<'a>(&'a self, cwd: &'a Path, name: &'a str, settings: &'a Path, prompt: &'a str, selection: &'a crate::native::claude_cli::TaskSelection, account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            if account.is_some() {
                assert_eq!(selection, &crate::native::claude_cli::TaskSelection { model: Some("opus".into()), effort: Some("low".into()), model_id: None });
            } else if selection != &Default::default() {
                return Box::pin(async { CliReply { ran: Ran::NotStarted, stdout: String::new(), stderr: "this test connector does not select a model on the default account".into() } });
            }
            self.launch(cwd, name, settings, prompt, account)
        }

        fn launch<'a>(&'a self, cwd: &'a Path, name: &'a str, settings: &'a Path, prompt: &'a str, account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                self.note(under(format!("launch {name} in {} with {}: {prompt}", cwd.display(), settings.display()), account), true).await;
                let gate = self.gate.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                let how = self.launches.lock().unwrap().pop_front().unwrap_or(Launch::Runs);
                let session = {
                    let mut started = self.started.lock().unwrap();
                    *started += 1;
                    SESSIONS[*started - 1]
                };
                match how {
                    Launch::Runs => {
                        self.show_in(account, session, Some(name), Shown::Working, cwd);
                        ok(format!("backgrounded · {} · {name}\n", short(session)))
                    }
                    Launch::RunsWithItsReplyLost => {
                        self.show_in(account, session, Some(name), Shown::Working, cwd);
                        timed_out()
                    }
                    Launch::IsLostAndNothingRuns => timed_out(),
                    Launch::NotTrusted => failed(&format!("Workspace not trusted. Run `claude` in {} once to trust it, then retry.\n", cwd.display())),
                    Launch::ExitsWithAnError => failed("error: the service could not be reached\n"),
                    Launch::NeverRuns => CliReply { ran: Ran::NotStarted, stdout: String::new(), stderr: "`claude` was not found\n".to_string() },
                    Launch::SaysItRanAndNothingIsListed => ok(format!("backgrounded · {} · {name}\n", short(session))),
                    Launch::NamesAnotherSessionThanTheList => {
                        self.show_in(account, session, Some(name), Shown::Working, cwd);
                        ok(format!("backgrounded · 0badc0de · {name}\n"))
                    }
                    Launch::RunsAndIsListedAtTheThirdLook => {
                        let mut row = json!({"id": short(session), "sessionId": session, "name": name, "kind": "background", "pid": 4242,
                            "cwd": cwd.display().to_string(), "status": "busy", "state": "working", "startedAt": 1});
                        if let Some(folder) = account { row[FOLDER_KEY] = json!(folder); }
                        *self.late.lock().unwrap() = Some((2, row));
                        ok(format!("backgrounded · {} · {name}\n", short(session)))
                    }
                    Launch::Panics => panic!("a launch that broke off in bot-hq"),
                    Launch::RunsInAWorktree(place) => {
                        let worktrees = cwd.join(".claude/worktrees");
                        let own = worktrees.join(name);
                        let elsewhere = cwd.parent().unwrap().join(format!("elsewhere-{name}"));
                        let listed_in = match place {
                            Place::Own | Place::OwnAfterTwoLooks => own.clone(),
                            Place::Another => worktrees.join("another"),
                            Place::OwnThroughALink | Place::WhereALinkLeads => elsewhere.clone(),
                        };
                        std::fs::create_dir_all(&listed_in).unwrap();
                        if matches!(place, Place::OwnThroughALink | Place::WhereALinkLeads) {
                            std::fs::create_dir_all(&worktrees).unwrap();
                            std::os::unix::fs::symlink(&elsewhere, &own).unwrap();
                        }
                        let (shown_as, how) = match place {
                            Place::OwnThroughALink => (own.as_path(), Shown::Working),
                            Place::OwnAfterTwoLooks => {
                                self.moves.lock().unwrap().push((2, session.to_string(), own.clone()));
                                (cwd, Shown::JustSetGoing)
                            }
                            _ => (listed_in.as_path(), Shown::Working),
                        };
                        self.show_in(account, session, Some(name), how, shown_as);
                        ok(format!("backgrounded · {} · {name}\n", short(session)))
                    }
                }
            })
        }

        fn resume<'a>(&'a self, cwd: &'a Path, session_id: &'a str, prompt: &'a str, account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                self.note(under(format!("resume {session_id} in {}: {prompt}", cwd.display()), account), true).await;
                if let Some(rows) = self.list_after_wake.lock().unwrap().take() {
                    *self.rows.lock().unwrap() = rows;
                }
                let how = self.wakes.lock().unwrap().pop_front().unwrap_or(Wake::Wakes);
                match how {
                    Wake::Wakes => {
                        self.taken.lock().unwrap().push(prompt.to_string());
                        let at = self.cwd_of(session_id);
                        self.show(session_id, None, Shown::Working, &at);
                        ok(format!("note: woke session {} with its saved options (--settings /x/settings.json)\n", short(session_id)))
                    }
                    Wake::WakesAndTheListDoesNotShowItYet => {
                        self.taken.lock().unwrap().push(prompt.to_string());
                        ok(format!("note: woke session {} with its saved options (--settings /x/settings.json)\n", short(session_id)))
                    }
                    Wake::IsStillOnItsWayWhenItsCallerGoesAway => {
                        self.on_its_way.lock().unwrap().push((session_id.to_string(), prompt.to_string()));
                        std::future::pending::<CliReply>().await
                    }
                    Wake::IsAcceptedBeforeItAnswersWithAnError => {
                        self.taken.lock().unwrap().push(prompt.to_string());
                        let tag = prompt.strip_prefix("[follow-up ").and_then(|rest| rest.split(' ').next()).expect("a wake's prompt opens with its mark").to_string();
                        assert!(FollowUps::new(self.db.clone()).accept(&tag).await.unwrap());
                        failed("error: the connection was lost\n")
                    }
                    Wake::SaysItWokeAnotherSession => ok("note: woke session 0badc0de with its saved options (--settings /x/settings.json)\n".to_string()),
                    Wake::StartsACopy | Wake::SaysItStartedACopyAndNoneIsListed => {
                        if how == Wake::StartsACopy {
                            // A copy carries no name of its own.
                            let at = self.cwd_of(session_id);
                            let mut usual = json!({"id": short(COPY), "sessionId": COPY, "kind": "background", "pid": 4343,
                                "cwd": at.display().to_string(), "status": "busy", "state": "working", "startedAt": 2});
                            if let Some(folder) = account {
                                usual[FOLDER_KEY] = json!(folder);
                            }
                            let shown = self.copy_rows.lock().unwrap().take().unwrap_or_else(|| vec![usual]);
                            self.rows.lock().unwrap().extend(shown);
                        }
                        let of = self.copy_of.lock().unwrap().take().unwrap_or(short(session_id)).to_string();
                        CliReply {
                            ran: Ran::Finished { code: Some(0) },
                            stdout: format!("backgrounded · {}\n", short(COPY)),
                            stderr: format!("note: session {of} is already running in the background, so this started a copy as {}.\n", short(COPY)),
                        }
                    }
                    Wake::ExitsWithAnError => failed("error: the service could not be reached\n"),
                    Wake::TakesTheMessageThenExitsWithAnError => {
                        // The list shows what it showed before: the same row, with no process.
                        self.taken.lock().unwrap().push(prompt.to_string());
                        failed("error: the connection was lost\n")
                    }
                    Wake::ExitsWithAnErrorAndTheSessionIsAlive => {
                        let at = self.cwd_of(session_id);
                        self.show(session_id, None, Shown::Working, &at);
                        failed("error: the service could not be reached\n")
                    }
                    Wake::NeverRuns => CliReply { ran: Ran::NotStarted, stdout: String::new(), stderr: "`claude` was not found\n".to_string() },
                    Wake::TimesOut => timed_out(),
                    Wake::NotTrusted => failed(&format!("Workspace not trusted. Run `claude` in {} once to trust it, then retry.\n", cwd.display())),
                }
            })
        }

        fn agents<'a>(&'a self, account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                self.note(under("agents".to_string(), account), false).await;
                let gate = self.list_gate.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                let stall = account.and_then(|folder| self.stalls_in.lock().unwrap().iter().find(|(there, _)| there == folder).map(|(_, stall)| *stall));
                if let Some(stall) = stall {
                    tokio::time::sleep(stall).await;
                }
                if account.is_some_and(|folder| self.timed_out_in.lock().unwrap().iter().any(|f| f == folder)) {
                    return timed_out();
                }
                if self.unreadable.load(Ordering::SeqCst)
                    || (account.is_none() && self.default_unreadable.load(Ordering::SeqCst))
                    || account.is_some_and(|folder| self.unreadable_in.lock().unwrap().iter().any(|f| f == folder))
                {
                    return ok("the list, in a form nobody recorded".to_string());
                }
                let mut late = self.late.lock().unwrap();
                match late.take() {
                    Some((looks, row)) if folder_of(&row) != account => *late = Some((looks, row)),
                    Some((0, row)) => self.rows.lock().unwrap().push(row),
                    Some((looks, row)) => *late = Some((looks - 1, row)),
                    None => {}
                }
                drop(late);
                let arrived: Vec<(String, PathBuf)> = {
                    let mut moves = self.moves.lock().unwrap();
                    let now: Vec<_> = moves.iter().filter(|(looks, _, _)| *looks == 0).map(|(_, session, to)| (session.clone(), to.clone())).collect();
                    moves.retain(|(looks, _, _)| *looks > 0);
                    moves.iter_mut().for_each(|(looks, _, _)| *looks -= 1);
                    now
                };
                for (session, to) in arrived {
                    self.show(&session, None, Shown::Working, &to);
                }
                // The folder's rows alone, without the stand-in's own mark.
                let rows: Vec<Value> = self
                    .rows
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|row| folder_of(row) == account)
                    .map(|row| {
                        let mut row = row.clone();
                        if let Some(object) = row.as_object_mut() {
                            object.remove(FOLDER_KEY);
                        }
                        row
                    })
                    .collect();
                ok(Value::Array(rows).to_string())
            })
        }

        fn stop<'a>(&'a self, short_id: &'a str, account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                self.note(under(format!("stop {short_id}"), account), false).await;
                let held: Vec<i64> = sqlx::query_scalar("SELECT hold FROM tasks ORDER BY id").fetch_all(self.db.pool()).await.unwrap();
                self.held_at_stop.lock().unwrap().push(held);
                let gate = self.stop_gate.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                let how = self.stops.lock().unwrap().pop_front().unwrap_or(Stop::Stops);
                if matches!(how, Stop::Stops | Stop::TimesOutAndTheSessionStops | Stop::IsLostAndTheSessionStops | Stop::AndAnEntryNobodyCanReadIsListed) {
                    // A command under a folder reaches that folder's sessions and no other's.
                    let session = self.rows.lock().unwrap().iter().find(|row| row["id"] == short_id && folder_of(row) == account).map(|row| row["sessionId"].as_str().unwrap().to_string());
                    if let Some(session) = session {
                        let at = self.cwd_of(&session);
                        self.show(&session, None, Shown::NoProcess, &at);
                    }
                }
                match how {
                    Stop::AndTheListCannotBeRead => self.unreadable.store(true, Ordering::SeqCst),
                    Stop::AndTheRowIsGone => self.rows.lock().unwrap().retain(|row| !(row["id"] == short_id && folder_of(row) == account)),
                    Stop::AndAnEntryNobodyCanReadIsListed => self.rows.lock().unwrap().push(json!({})),
                    _ => {}
                }
                match how {
                    Stop::Stops | Stop::ChangesNothing | Stop::AndTheListCannotBeRead | Stop::AndTheRowIsGone | Stop::AndAnEntryNobodyCanReadIsListed => ok(format!("stopped {short_id}\n")),
                    Stop::TimesOutAndTheSessionGoesOn | Stop::TimesOutAndTheSessionStops => timed_out(),
                    Stop::IsLostAndTheSessionStops => CliReply { ran: Ran::Finished { code: None }, stdout: String::new(), stderr: String::new() },
                    Stop::ExitsWithAnError => failed("error: the service could not be reached\n"),
                    Stop::NeverRuns => CliReply { ran: Ran::NotStarted, stdout: String::new(), stderr: "`claude` was not found\n".to_string() },
                }
            })
        }

        fn probe<'a>(&'a self, account: Option<&'a str>, model: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                self.note(under(format!("probe {}", model.unwrap_or("default")), account), false).await;
                let then = self.probe_then.lock().unwrap().take();
                if let Some(change) = then {
                    sqlx::query(change).execute(self.db.pool()).await.unwrap();
                }
                let reply = self.probes.lock().unwrap().pop_front();
                reply.unwrap_or_else(|| ok(r#"{"type":"result","subtype":"success","is_error":false,"result":"ok"}"#.to_string()))
            })
        }

        fn service<'a>(&'a self, account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                self.note(under("service".to_string(), account), false).await;
                const DOWN: &str = "not running\n\nbg sessions:\n  sock dir:     /tmp/cc-daemon-501/04dc0471\n  control.sock: unreachable (connect ENOENT /tmp/cc-daemon-501/04dc0471/control.sock)\n  bg workers:   0 in roster.json (control unreachable)\n  roster.json:  absent\n";
                let says = *self.service.lock().unwrap();
                match says {
                    None => ok("pid:     11979\nversion: 2.1.331\n\nbg sessions:\n  control.sock: reachable\n  bg workers:   1 running (control.sock), 1 in roster.json\n".to_string()),
                    Some(ServiceSays::DownWithNoWorkers) => failed(DOWN),
                    Some(ServiceSays::DownWithAWorkerLeft) => failed(&DOWN.replace("0 in roster.json", "1 in roster.json")),
                    Some(ServiceSays::Nothing) => timed_out(),
                }
            })
        }

        fn remove<'a>(&'a self, short_id: &'a str, discard: Option<&'a str>, account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                self.note(under(format!("remove {short_id} {}", discard.unwrap_or("-")), account), false).await;
                let gate = self.remove_gate.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                let how = self.removes.lock().unwrap().pop_front().unwrap_or(Remove::Removes);
                match how {
                    Remove::Removes => {
                        // As `claude rm` does: a session's worktree goes with it, and what was never committed in it.
                        let at = self.rows.lock().unwrap().iter().find(|row| row["id"] == short_id && folder_of(row) == account).and_then(|row| row["cwd"].as_str().map(PathBuf::from));
                        if let Some(worktree) = at.filter(|at| at.parent().and_then(Path::file_name).is_some_and(|folder| folder == "worktrees")) {
                            let _ = std::fs::remove_dir_all(worktree);
                        }
                        self.rows.lock().unwrap().retain(|row| !(row["id"] == short_id && folder_of(row) == account));
                        ok(format!("removed {short_id}\n"))
                    }
                    Remove::Refuses(why) => failed(why),
                    Remove::IsStillOnItsWayWhenItsCallerGoesAway => {
                        self.removals_on_their_way.lock().unwrap().push(short_id.to_string());
                        std::future::pending::<CliReply>().await
                    }
                    Remove::IsLost => CliReply { ran: Ran::Finished { code: None }, stdout: String::new(), stderr: String::new() },
                    Remove::NeverRuns => CliReply { ran: Ran::NotStarted, stdout: String::new(), stderr: "\"x y\" is not a discard token as `claude rm` prints it\n".to_string() },
                }
            })
        }
    }

    /// git for the tests' own setup, apart from the user's configuration.
    fn git(cwd: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git runs");
        assert!(out.status.success(), "git {args:?} in {}: {}", cwd.display(), String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A project with a remote, the user's own checkout, one agreed task, and
    /// a runner whose `claude` is the stand-in.
    struct World {
        dir: tempfile::TempDir,
        db: NativeDb,
        fake: Arc<Fake>,
        runner: Arc<Runner>,
        queue: FollowUps,
        task: i64,
        /// What git is run with here: apart from the developer's own configuration.
        env: Vec<(OsString, OsString)>,
    }

    impl World {
        /// A world whose runner believes the list at once.
        async fn new() -> Self {
            Self::settling(Duration::ZERO).await
        }

        /// A world whose runner gives the list `settle` to show the process
        /// of a session that was just started or woken.
        async fn settling(settle: Duration) -> Self {
            Self::waiting(settle, Duration::ZERO).await
        }

        /// A world whose runner gives the list `placed` to show a session
        /// that was just started in its own worktree.
        async fn placing(placed: Duration) -> Self {
            Self::waiting(Duration::ZERO, placed).await
        }

        async fn waiting(settle: Duration, placed: Duration) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().to_path_buf();
            std::fs::create_dir_all(root.join("seed")).unwrap();
            git(&root, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
            git(&root.join("seed"), &["init", "-q", "-b", "main"]);
            std::fs::write(root.join("seed/README.md"), "one\n").unwrap();
            git(&root.join("seed"), &["add", "."]);
            git(&root.join("seed"), &["commit", "-q", "-m", "one"]);
            git(&root.join("seed"), &["remote", "add", "origin", root.join("remote.git").to_str().unwrap()]);
            git(&root.join("seed"), &["push", "-q", "origin", "main"]);
            git(&root, &["clone", "-q", root.join("remote.git").to_str().unwrap(), "user"]);
            std::fs::create_dir_all(root.join("home")).unwrap();
            let env: Vec<(OsString, OsString)> = [("PATH", std::env::var("PATH").unwrap()), ("HOME", root.join("home").display().to_string())]
                .into_iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v)))
                .chain([(OsString::from("GIT_CONFIG_GLOBAL"), OsString::from("/dev/null")), (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1"))])
                .collect();

            let db = NativeDb::open(&NativeDb::file_under(&root.join("data"))).await.unwrap();
            let fake = Arc::new(Fake::new(db.clone()));
            let queue = FollowUps::new(db.clone());
            let places = Places { native_dir: root.join("data/native"), exe: PathBuf::from("/Applications/bot-hq"), socket: root.join("data/native/hook.sock") };
            let waits = Waits { stopped: Duration::from_millis(300), listed: Duration::from_millis(300), poll: Duration::from_millis(10), settle, placed, settle_again: Duration::ZERO };
            let runner = Arc::new(Runner::new(db.clone(), fake.clone(), Checkouts::with_env(env.clone()), queue.clone(), places).with_waits(waits));
            runner.register("pilot", &root.join("user"), None).await.unwrap();
            let mut world = Self { dir, db, fake, runner, queue, task: 0, env };
            world.task = world.new_task(1, "agreed").await;
            world
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn checkout(&self) -> PathBuf {
            self.path("data/native/checkouts/pilot")
        }

        /// git as this world runs it, for another runner over the same folders: a start reads
        /// the identity git resolves, and the developer's own is not a test's to read.
        fn checkouts(&self) -> Checkouts {
            Checkouts::with_env(self.env.clone())
        }

        async fn new_task(&self, number: i64, status: &str) -> i64 {
            sqlx::query("INSERT INTO tasks (project, number, file_path, title, status, created_at, updated_at) VALUES ('pilot', ?, ?, ?, ?, 'now', 'now')")
                .bind(number)
                .bind(format!("tasks/{number:03}.md"))
                .bind(format!("Task {number}"))
                .bind(status)
                .execute(self.db.pool())
                .await
                .unwrap()
                .last_insert_rowid()
        }

        /// Every operation written down: `kind by state code`.
        async fn ops(&self) -> Vec<String> {
            let rows = sqlx::query("SELECT kind, requested_by, state, COALESCE(outcome, '') AS outcome FROM ops ORDER BY id").fetch_all(self.db.pool()).await.unwrap();
            rows.iter()
                .map(|row| {
                    let outcome: String = row.get("outcome");
                    format!("{} {} {} {}", row.get::<String, _>("kind"), row.get::<String, _>("requested_by"), row.get::<String, _>("state"), outcome.split(':').next().unwrap())
                })
                .collect()
        }

        async fn one<T: Send + Unpin + for<'r> sqlx::Decode<'r, sqlx::Sqlite> + sqlx::Type<sqlx::Sqlite>>(&self, sql: &str) -> T {
            sqlx::query_scalar(sql).fetch_one(self.db.pool()).await.unwrap()
        }

        /// The task's session is listed as `how`, in a worktree of its own.
        fn show(&self, session: &str, how: Shown) {
            let worktree = self.checkout().join(".claude/worktrees/a-task");
            self.fake.show(session, None, how, &worktree);
        }

        async fn states(&self) -> Vec<String> {
            let run: i64 = self.one("SELECT id FROM runs ORDER BY id LIMIT 1").await;
            self.queue.for_run(run).await.unwrap().iter().map(|m| format!("{} {}", m.state, m.offers)).collect()
        }

        /// Wait until something waits for its turn in the project, behind
        /// whoever holds it: the project's lock is then held three times, by
        /// the runner's own table, by the one whose turn it is, and by the
        /// one that waits.
        async fn waits_for_its_turn(&self) {
            let held = || self.runner.projects.lock().unwrap().get("pilot").map_or(0, Arc::strong_count);
            let limit = Instant::now() + Duration::from_secs(20);
            while held() < 3 {
                assert!(Instant::now() < limit, "nothing came to wait for its turn in the project");
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }

        /// As if every session that was set going had been set going long ago.
        async fn long_ago(&self) {
            sqlx::query("UPDATE runs SET set_going_at = '2020-01-01T00:00:00.000Z' WHERE set_going_at IS NOT NULL").execute(self.db.pool()).await.unwrap();
        }

        /// Another runner over the same database and the same stand-in, with other waits.
        fn with_waits(&self, waits: Waits) -> Runner {
            let places = Places { native_dir: self.path("data/native"), exe: PathBuf::from("/Applications/bot-hq"), socket: self.path("data/native/hook.sock") };
            Runner::new(self.db.clone(), self.fake.clone(), self.checkouts(), self.queue.clone(), places).with_waits(waits)
        }

        /// A runner as an app that was restarted has it: a new one, over the same database.
        fn restarted(&self, settle: Duration) -> Runner {
            let places = Places { native_dir: self.path("data/native"), exe: PathBuf::from("/Applications/bot-hq"), socket: self.path("data/native/hook.sock") };
            let waits = Waits { stopped: Duration::from_millis(300), listed: Duration::from_millis(300), poll: Duration::from_millis(10), settle, placed: Duration::ZERO, settle_again: Duration::ZERO };
            Runner::new(self.db.clone(), self.fake.clone(), self.checkouts(), self.queue.clone(), places).with_waits(waits)
        }

        /// A run of another project's task that has not ended, under the config folder
        /// `folder`, and listed there at work: what shares Claude Code with this world's project.
        async fn elsewhere(&self, folder: &str) -> i64 {
            self.run_under("other", 1, folder).await
        }

        /// Task `number` of `project`, in progress, with a run that has not ended under the
        /// config folder `folder`, its session ([`ELSEWHERE`]) listed there at work, in a
        /// place the run did not record.
        async fn run_under(&self, project: &str, number: i64, folder: &str) -> i64 {
            self.run_in(project, number, folder, ELSEWHERE).await
        }

        /// [`Self::run_under`], with the session `session`.
        async fn run_in(&self, project: &str, number: i64, folder: &str, session: &str) -> i64 {
            let task = sqlx::query("INSERT INTO tasks (project, number, file_path, title, status, created_at, updated_at) VALUES (?, ?, ?, 'Task', 'running', 'now', 'now')")
                .bind(project)
                .bind(number)
                .bind(format!("tasks/{number:03}-x.md"))
                .execute(self.db.pool())
                .await
                .unwrap()
                .last_insert_rowid();
            let name = format!("bhq-{project}-t{number}-r1-0e0e");
            sqlx::query("INSERT INTO runs (task_id, name_tag, claude_session_id, short_id, started_at, recovered_to, account_dir) VALUES (?, ?, ?, ?, 'then', 'then', ?)")
                .bind(task)
                .bind(&name)
                .bind(session)
                .bind(short(session))
                .bind(folder)
                .execute(self.db.pool())
                .await
                .unwrap();
            self.fake.show_in(Some(folder), session, Some(&name), Shown::Working, &self.path("other"));
            task
        }

        /// Wait until `claude` was asked for the list of `folder` (`None`: the default folder).
        async fn asked_for_the_list_of(&self, folder: Option<&str>) {
            let call = under("agents".to_string(), folder);
            let limit = Instant::now() + Duration::from_secs(20);
            while !self.fake.calls().contains(&call) {
                assert!(Instant::now() < limit, "never asked: {call}");
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        }

        /// Whether `claude` was asked anything under `folder`.
        fn asked_under(&self, folder: &str) -> Vec<String> {
            let mark = format!("@{folder}");
            self.fake.calls().into_iter().filter(|call| call.ends_with(&mark)).collect()
        }
    }

    fn word(report: &Report) -> (State, &'static str) {
        (report.state, report.code)
    }

    #[tokio::test]
    async fn a_start_is_written_down_first_then_launched_in_the_checkout_and_its_session_recorded() {
        let w = World::new().await;
        let report = w.runner.start(w.task, "Fix the export button.\nReport when done.", Actor::Driver).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "started"), "{report:?}");

        // One launch, in the native checkout, with the run's own settings file and the brief as given.
        let commands = w.fake.commands();
        assert_eq!(commands.len(), 1, "{commands:?}");
        let name: String = w.one("SELECT name_tag FROM runs").await;
        let settings = w.path("data/native/runs/1/settings.json");
        assert_eq!(commands[0], format!("launch {name} in {} with {}: Fix the export button.\nReport when done.", w.checkout().display(), settings.display()));
        // The name is one Claude Code takes, and says which run it is.
        let (stem, tail) = name.split_at(name.len() - 4);
        assert_eq!(stem, "bhq-pilot-t1-r1-");
        assert!(tail.bytes().all(|b| b.is_ascii_hexdigit()) && name.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-')));
        // The settings file holds the turn-end hook for this run.
        let written: Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
        let hook = written["hooks"]["Stop"][0]["hooks"][0]["command"].as_str().unwrap();
        assert!(hook.starts_with("/Applications/bot-hq native-hook turn-end --socket ") && hook.ends_with(" --run 1"), "{hook}");

        // When the launch was made, the operation and the run were already written down.
        let seen = w.fake.seen.lock().unwrap().clone();
        assert_eq!((&seen[0].0, &seen[0].2), (&vec!["start running".to_string()], &vec![name.clone()]));
        // Afterwards: the session as Claude Code's list has it, the commit it branches from, the task running.
        let run = sqlx::query("SELECT claude_session_id, short_id, base_commit, launch_settings_path, ended_at FROM runs").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(run.get::<Option<String>, _>("claude_session_id").as_deref(), Some(SESSIONS[0]));
        assert_eq!(run.get::<Option<String>, _>("short_id").as_deref(), Some(short(SESSIONS[0])));
        assert_eq!(run.get::<Option<String>, _>("base_commit"), Some(git(&w.path("user"), &["rev-parse", "HEAD"])));
        assert_eq!(run.get::<Option<String>, _>("launch_settings_path"), Some(settings.display().to_string()));
        assert_eq!(run.get::<Option<String>, _>("ended_at"), None);
        assert_eq!(w.ops().await, ["start driver succeeded started"]);
        let status: (String, Option<String>) = sqlx::query_as("SELECT status, status_by FROM tasks WHERE id = ?").bind(w.task).fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(status, ("running".to_string(), Some("driver".to_string())));
        assert_eq!((report.run, report.op), (Some(1), Some(1)));
        // The run has its cursor over its session's record from its first moment: its first
        // turn end, like every later one, is judged against what its hooks report.
        let (started, cursor): (String, Option<String>) = sqlx::query_as("SELECT started_at, recovered_to FROM runs").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(cursor.as_deref(), Some(started.as_str()));
        assert!(chrono::DateTime::parse_from_rfc3339(&started).is_ok(), "{started}");
    }

    /// Feedback #188: the native clone had no identity of its own, so a
    /// task's commits carried the user's global one. The clone takes the
    /// repository's own identity when the project is made known and before
    /// each start, and the start's answer says who git reports a commit
    /// there to be by at that moment.
    #[tokio::test]
    async fn a_start_gives_the_clone_the_repositorys_identity_and_says_what_commits_carry() {
        let w = World::new().await;
        let local = |key: &str| -> Option<String> {
            let out = std::process::Command::new("git").current_dir(w.checkout()).args(["config", "--local", "--get", key]).output().unwrap();
            out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        };
        // The user's checkout set none when the project was made known: the clone has none.
        assert_eq!((local("user.name"), local("user.email")), (None, None));

        // Made known again once the user's checkout has one: the clone gets it before any start.
        git(&w.path("user"), &["config", "--local", "user.name", "Repo Owner"]);
        git(&w.path("user"), &["config", "--local", "user.email", "owner@example.invalid"]);
        w.runner.register("pilot", &w.path("user"), None).await.unwrap();
        assert_eq!((local("user.name").as_deref(), local("user.email").as_deref()), (Some("Repo Owner"), Some("owner@example.invalid")));

        // A start follows a change, and its answer says what commits carry.
        git(&w.path("user"), &["config", "--local", "user.email", "owner2@example.invalid"]);
        let report = w.runner.start(w.task, "brief", Actor::Driver).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "started"), "{report:?}");
        assert!(report.text.contains(". As of this start, commits carry `Repo Owner <owner2@example.invalid>` (the repository's own identity)."), "{}", report.text);
        assert_eq!(local("user.email").as_deref(), Some("owner2@example.invalid"));
        // What was said is on record with the operation.
        let outcome: String = w.one("SELECT outcome FROM ops WHERE kind = 'start'").await;
        assert!(outcome.contains("As of this start, commits carry `Repo Owner <owner2@example.invalid>`"), "{outcome}");
    }

    /// A clone that cannot be given the identity is not started from: a
    /// session there would commit as somebody else. Nothing is reserved and
    /// nothing launched, and the start goes through once git can write.
    #[tokio::test]
    async fn a_clone_that_cannot_be_given_the_identity_is_not_started_from() {
        let w = World::new().await;
        git(&w.path("user"), &["config", "--local", "user.name", "Repo Owner"]);
        git(&w.path("user"), &["config", "--local", "user.email", "owner@example.invalid"]);
        // git cannot write the clone's configuration: another writer's lock stands in its place.
        let lock = w.checkout().join(".git/config.lock");
        std::fs::write(&lock, "").unwrap();
        let report = w.runner.start(w.task, "brief", Actor::Driver).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "identity_failed"), "{report:?}");
        assert!(report.text.contains("setting user.name in the native checkout"), "{}", report.text);
        assert_eq!((w.fake.commands().len(), w.one::<i64>("SELECT COUNT(*) FROM runs").await), (0, 0));
        assert_eq!(w.one::<String>("SELECT status FROM tasks").await, "agreed");

        std::fs::remove_file(&lock).unwrap();
        let report = w.runner.start(w.task, "brief", Actor::Driver).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "started"), "{report:?}");
        assert!(report.text.contains(". As of this start, commits carry `Repo Owner <owner@example.invalid>` (the repository's own identity)."), "{}", report.text);
    }

    #[tokio::test]
    async fn a_start_whose_reply_is_lost_is_settled_by_its_name_in_the_list_and_never_repeated() {
        // The session runs; the command was killed before it said so. It is found by its name at once.
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::RunsWithItsReplyLost);
        let report = w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "started"), "{report:?}");
        assert_eq!(w.one::<Option<String>>("SELECT claude_session_id FROM runs").await.as_deref(), Some(SESSIONS[0]));

        // The list shows a new session a moment after the launch says it runs: it is looked for, for a while.
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::RunsAndIsListedAtTheThirdLook);
        let report = w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "started"), "{report:?}");

        // Nothing runs and the command said nothing: unknown, and not tried again.
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::IsLostAndNothingRuns);
        let report = w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Unknown, "outcome_unknown"), "{report:?}");
        assert_eq!(w.ops().await, ["start user unknown outcome_unknown"]);
        assert_eq!(w.fake.commands().len(), 1, "the launch was repeated");
        // A run with no session yet takes no follow-up.
        assert!(w.runner.follow_up(w.task, "too early", Actor::User).await.is_err());
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM follow_ups").await, 0);
        // A second start is refused while the first is unsettled: its run is still open.
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Failed, "already_started"));
        assert_eq!(w.fake.commands().len(), 1);

        // Looked at again, with the session now in the list under the run's name: taken as the run's.
        let name: String = w.one("SELECT name_tag FROM runs").await;
        w.fake.show(SESSIONS[3], Some(&name), Shown::Working, &w.checkout());
        let settled = w.runner.reconcile().await.unwrap();
        assert_eq!(settled.iter().map(word).collect::<Vec<_>>(), [(State::Succeeded, "started")]);
        assert_eq!(w.one::<Option<String>>("SELECT claude_session_id FROM runs").await.as_deref(), Some(SESSIONS[3]));
        assert_eq!(w.one::<String>("SELECT status FROM tasks").await, "running");
        assert_eq!(w.fake.commands().len(), 1, "settling it ran a command");

        // Finding 5bc9ce7f: looked at again with nothing under that name yet. That is not proof that it
        // did not start: the command may still be at work. The run keeps its place.
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::IsLostAndNothingRuns);
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        let settled = w.runner.reconcile().await.unwrap();
        assert_eq!(settled.iter().map(word).collect::<Vec<_>>(), [(State::Unknown, "outcome_unknown")]);
        assert_eq!(w.one::<Option<String>>("SELECT ended_at FROM runs").await, None, "a run whose start is not settled was ended");
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Failed, "already_started"));
        // The session shows up after that first look: it is the run's, and nothing was launched twice.
        let name: String = w.one("SELECT name_tag FROM runs").await;
        w.fake.show(SESSIONS[3], Some(&name), Shown::Working, &w.checkout());
        let settled = w.runner.reconcile().await.unwrap();
        assert!(settled.iter().any(|report| word(report) == (State::Succeeded, "started")), "{settled:?}");
        assert_eq!(w.one::<Option<String>>("SELECT claude_session_id FROM runs").await.as_deref(), Some(SESSIONS[3]));
        assert_eq!(w.fake.commands().len(), 1, "the task was launched twice");

        // A list with an entry that cannot be read may be hiding the session: nothing is concluded,
        // and the run cannot be given up either.
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::IsLostAndNothingRuns);
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.fake.rows.lock().unwrap().push(json!({"sessionId": SESSIONS[3], "pid": "not a number"}));
        assert!(w.runner.reconcile().await.unwrap().iter().all(|report| report.state == State::Unknown));
        assert_eq!(word(&w.runner.release(w.task, Actor::User).await.unwrap()), (State::Failed, "registry_unreadable"));
        assert_eq!(w.one::<Option<String>>("SELECT ended_at FROM runs").await, None);

        // Two sessions under the run's name: neither is taken for the run's.
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::IsLostAndNothingRuns);
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        let name: String = w.one("SELECT name_tag FROM runs").await;
        w.fake.show(SESSIONS[2], Some(&name), Shown::Working, &w.checkout());
        w.fake.show(SESSIONS[3], Some(&name), Shown::Working, &w.checkout());
        let settled = w.runner.reconcile().await.unwrap();
        assert_eq!(settled.iter().map(word).collect::<Vec<_>>(), [(State::Unknown, "outcome_unknown")]);
        assert_eq!(w.one::<Option<String>>("SELECT claude_session_id FROM runs").await, None);

        // While the list cannot be read, nothing is concluded.
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::IsLostAndNothingRuns);
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.fake.unreadable.store(true, Ordering::SeqCst);
        assert!(w.runner.reconcile().await.unwrap().iter().all(|report| report.state == State::Unknown));
        assert_eq!(w.ops().await, ["start user unknown outcome_unknown"]);
    }

    fn saved_row(folder: &Path) -> crate::native::models::ModelRow {
        crate::native::models::ModelRow {
            id: "builder".into(), label: "Builder".into(), runtime: "claude_code".into(),
            model_name: "opus".into(), config_dir: Some(folder.to_str().unwrap().into()),
            has_endpoint: false, has_token: false, has_cli_settings: false,
        }
    }

    fn saved_selection() -> crate::native::claude_cli::TaskSelection {
        crate::native::claude_cli::TaskSelection { model_id: Some("builder".into()), effort: Some("low".into()), model: None }
    }

    #[tokio::test]
    async fn saved_model_start_pins_the_account_for_its_lifetime() {
        let w = World::new().await;
        let folder = w.path("home");
        let account = folder.to_str().unwrap();
        let runner = w.restarted(Duration::ZERO).with_models(Arc::new(crate::native::models::FixedModels(vec![saved_row(&folder)])));
        w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::Own));
        let report = runner.start_selected(w.task, "brief", Actor::Controller, saved_selection(), None).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "started"), "{report:?}");
        for expected in ["Builder", "builder", "opus", "low", account] {
            assert!(report.text.contains(expected), "{}", report.text);
        }
        let kept: (String, String, String, String, String) = sqlx::query_as("SELECT account_dir, model_row, model_label, model_asked, effort_asked FROM runs")
            .fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(kept, (account.into(), "builder".into(), "Builder".into(), "opus".into(), "low".into()));
        let asked: String = w.one("SELECT payload FROM ops WHERE kind = 'start'").await;
        let asked: Value = serde_json::from_str(&asked).unwrap();
        assert_eq!(asked["selection"]["model_id"], "builder");
        assert_eq!(asked["chosen"]["account_dir"], account);
        assert!(w.fake.calls().iter().any(|call| call.starts_with("launch ") && call.ends_with(&format!("@{account}"))));

        // A new runner with an empty model catalog still operates the existing run.
        let runner = w.restarted(Duration::ZERO);
        w.fake.calls.lock().unwrap().clear();
        sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
        let second = w.new_task(2, "agreed").await;
        // The first run's folder cannot be read: that run holds its place all the same (`f560e60a`).
        w.fake.unreadable_in.lock().unwrap().push(account.into());
        assert_eq!(runner.start(second, "brief", Actor::User).await.unwrap().code, "at_capacity");
        w.fake.unreadable_in.lock().unwrap().clear();
        assert_eq!(runner.start(second, "brief", Actor::User).await.unwrap().code, "at_capacity");

        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        w.fake.rows.lock().unwrap()[0][FOLDER_KEY] = json!(account);
        // Another account's short id collides. A command under this run's folder cannot reach it.
        let mut other = w.fake.rows.lock().unwrap()[0].clone();
        other["sessionId"] = json!(format!("{}-another", short(SESSIONS[0])));
        other.as_object_mut().unwrap().remove(FOLDER_KEY);
        w.fake.rows.lock().unwrap().push(other);
        *w.fake.service.lock().unwrap() = Some(ServiceSays::DownWithNoWorkers);
        w.fake.stops.lock().unwrap().push_back(Stop::ExitsWithAnError);
        let (_, wake) = runner.follow_up(w.task, "Continue.", Actor::User).await.unwrap();
        assert_eq!(wake.code, "woke", "{wake:?}");
        assert_eq!(runner.stop(w.task, Actor::User).await.unwrap().state, State::Succeeded);
        assert_eq!(runner.remove(w.task, Actor::User, None).await.unwrap().state, State::Succeeded);
        let calls = w.fake.calls();
        for verb in ["resume ", "stop ", "remove ", "service"] {
            let relevant: Vec<_> = calls.iter().filter(|call| call.starts_with(verb)).collect();
            assert!(!relevant.is_empty() && relevant.iter().all(|call| call.ends_with(&format!("@{account}"))), "{verb}: {calls:?}");
        }
        assert_eq!(w.fake.rows.lock().unwrap().len(), 1, "the other account's session must survive");
    }

    fn codex_row(home: &Path) -> crate::native::models::ModelRow {
        crate::native::models::ModelRow { runtime: "codex".into(), model_name: "gpt-6.2-sol".into(), ..saved_row(home) }
    }

    fn codex_runner(w: &World, daemons: &Arc<crate::native::codex::fake::FakeDaemons>) -> Runner {
        w.restarted(Duration::ZERO)
            .with_models(Arc::new(crate::native::models::FixedModels(vec![codex_row(&w.path("home"))])))
            .with_codex(daemons.clone() as Arc<dyn crate::native::codex::workers::Daemons>)
    }

    #[tokio::test]
    async fn a_codex_start_makes_its_own_worktree_starts_a_checked_thread_and_sends_the_brief() {
        let w = World::new().await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let runner = codex_runner(&w, &daemons);
        let started = runner.start_selected(w.task, "Do the thing.", Actor::Controller, saved_selection(), None).await.unwrap();
        assert_eq!((started.code, started.state), ("started", State::Succeeded), "{started:?}");
        let run = started.run.unwrap();
        let (name, runtime, worktree, base): (String, String, String, String) =
            sqlx::query_as("SELECT name_tag, runtime, worktree_path, base_commit FROM runs WHERE id = ?").bind(run).fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(runtime, "codex");
        let dest = w.path("data/native/worktrees/pilot").join(&name);
        assert_eq!(PathBuf::from(&worktree), dest);
        assert_eq!(git(&dest, &["rev-parse", "HEAD"]), base);
        assert_eq!(git(&dest, &["rev-parse", "--abbrev-ref", "HEAD"]), format!("bhq/{name}"));
        // The daemon was attested for the worktree, the thread started there, and the brief sent as its first turn.
        let canonical = dest.canonicalize().unwrap();
        assert_eq!(daemons.attested.lock().unwrap().as_slice(), std::slice::from_ref(&canonical));
        let calls = daemons.daemon.with(|s| s.calls.clone());
        assert_eq!(calls[0], ("thread/start".to_string(), json!({"cwd": canonical, "model": "gpt-6.2-sol"})));
        assert_eq!(calls[1].0, "turn/start");
        assert_eq!(calls[1].1["clientUserMessageId"], json!(format!("brief-{name}")));
        assert!(calls[1].1["input"][0]["text"].as_str().unwrap().starts_with("Do the thing."));
        assert_eq!(calls[1].1["effort"], "low");
        let (state, versions): (String, Option<String>) = sqlx::query_as("SELECT dispatch_state, cli_version FROM codex_runs WHERE run_id = ?").bind(run).fetch_one(w.db.pool()).await.unwrap();
        assert_eq!((state.as_str(), versions.as_deref()), ("accepted", Some("0.172.0")));
        // No Claude Code command was run for it.
        assert!(w.fake.commands().is_empty(), "{:?}", w.fake.commands());
        // The user's checkout is untouched.
        assert_eq!(git(&w.path("user"), &["status", "--porcelain"]), "");
    }

    #[tokio::test]
    async fn a_codex_start_that_cannot_attest_its_daemon_leaves_no_worktree_and_no_run() {
        let w = World::new().await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        *daemons.refuse_ready.lock().unwrap() = Some(("worker_posture", "the worker home's posture drifted".into()));
        let runner = codex_runner(&w, &daemons);
        let started = runner.start_selected(w.task, "Do it.", Actor::Controller, saved_selection(), None).await.unwrap();
        assert_eq!((started.code, started.state), ("worker_posture", State::Failed), "{started:?}");
        let name: String = w.one("SELECT name_tag FROM runs").await;
        assert!(!w.path("data/native/worktrees/pilot").join(&name).exists(), "the worktree bot-hq made was left");
        assert_eq!(w.one::<i64>("SELECT count(*) FROM runs WHERE ended_at IS NULL").await, 0);
        assert_eq!(daemons.daemon.calls_of("thread/start"), 0);
        // A lost answer to the brief: the start is unknown, never succeeded, and nothing more is sent.
        let w = World::new().await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        daemons.daemon.with(|s| {
            s.lose.insert("turn/start");
            s.stale_turns = 1;
        });
        let started = codex_runner(&w, &daemons).start_selected(w.task, "Do it.", Actor::Controller, saved_selection(), None).await.unwrap();
        assert_eq!((started.code, started.state), ("dispatch_uncertain", State::Unknown), "{started:?}");
        assert_eq!(w.one::<String>("SELECT dispatch_state FROM codex_runs").await, "uncertain");
        assert_eq!(w.one::<i64>("SELECT count(*) FROM runs WHERE ended_at IS NULL").await, 1, "a run that may be at work was ended");
    }

    /// A Codex start whose brief was taken sets its task running, with the
    /// start's author, and settles its operation; one whose answer was lost
    /// is settled by the watcher once the daemon shows the brief taken; a
    /// task marked done meanwhile stays done.
    #[tokio::test]
    async fn a_codex_start_sets_its_task_running_and_a_lost_answer_is_settled_by_the_watcher() {
        let w = World::new().await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let started = codex_runner(&w, &daemons).start_selected(w.task, "Do it.", Actor::Controller, saved_selection(), None).await.unwrap();
        assert_eq!((started.code, started.state), ("started", State::Succeeded), "{started:?}");
        let (status, by): (String, Option<String>) = sqlx::query_as("SELECT status, status_by FROM tasks WHERE id = ?").bind(w.task).fetch_one(w.db.pool()).await.unwrap();
        let requested_by: String = w.one("SELECT requested_by FROM ops WHERE kind = 'start'").await;
        assert_eq!((status.as_str(), by.as_deref()), ("running", Some(requested_by.as_str())));
        let (state, outcome): (String, String) = sqlx::query_as("SELECT state, outcome FROM ops WHERE kind = 'start'").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(state, "succeeded");
        assert!(outcome.starts_with("started: "), "{outcome}");

        for done_meanwhile in [false, true] {
            let w = World::new().await;
            let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
            daemons.daemon.with(|s| {
                s.lose.insert("turn/start");
                s.stale_turns = 1;
            });
            let runner = Arc::new(codex_runner(&w, &daemons));
            let started = runner.start_selected(w.task, "Do it.", Actor::Controller, saved_selection(), None).await.unwrap();
            assert_eq!(started.code, "dispatch_uncertain", "{started:?}");
            assert_eq!(w.one::<String>("SELECT status FROM tasks").await, "agreed");
            assert_eq!(w.one::<String>("SELECT state FROM ops WHERE kind = 'start'").await, "unknown");
            if done_meanwhile {
                sqlx::query("UPDATE tasks SET status = 'done' WHERE id = ?").bind(w.task).execute(w.db.pool()).await.unwrap();
            }
            // The daemon's turn list catches up: the brief was taken.
            daemons.daemon.with(|s| s.stale_turns = 0);
            let watcher = crate::native::watch::Watcher::new(w.db.clone(), w.fake.clone(), runner, w.queue.clone(), w.path("records"));
            watcher.tick().await.unwrap();
            assert_eq!(w.one::<String>("SELECT dispatch_state FROM codex_runs").await, "accepted");
            assert_eq!(w.one::<String>("SELECT state FROM ops WHERE kind = 'start'").await, "succeeded");
            assert_eq!(w.one::<String>("SELECT status FROM tasks").await, if done_meanwhile { "done" } else { "running" });
        }
    }

    /// The app stopped in the middle of a Codex start: at the next start of
    /// the app, a start cut off before its thread was known ends its run
    /// with a doubt kept on it; one cut off while its brief was being sent
    /// keeps its run and stays unknown; one whose brief was taken is
    /// settled as started.
    #[tokio::test]
    async fn a_codex_start_the_app_stopped_in_is_settled_at_the_next_start_from_what_was_written() {
        for cut_at in ["thread/start", "turn/start"] {
            let w = World::new().await;
            let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
            let (reached, release) = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
            daemons.daemon.with(|s| s.pause = Some((cut_at, reached.clone(), release.clone())));
            let runner = Arc::new(codex_runner(&w, &daemons));
            let task = w.task;
            let starting = tokio::spawn({
                let runner = runner.clone();
                async move { runner.start_selected(task, "Do it.", Actor::Controller, saved_selection(), None).await }
            });
            reached.notified().await;
            starting.abort();
            let _ = starting.await;
            assert_eq!(w.one::<String>("SELECT state FROM ops WHERE kind = 'start'").await, "running");
            let (settled, _) = codex_runner(&w, &daemons).reconcile_at_boot().await.unwrap();
            let op: (String, String) = sqlx::query_as("SELECT state, outcome FROM ops WHERE kind = 'start'").fetch_one(w.db.pool()).await.unwrap();
            let ended = w.one::<i64>("SELECT count(*) FROM runs WHERE ended_at IS NOT NULL").await;
            let doubt = w.one::<Option<String>>("SELECT cleanup_doubt FROM codex_runs").await;
            if cut_at == "thread/start" {
                assert_eq!(settled.iter().map(|r| r.code).collect::<Vec<_>>(), ["thread_uncertain"]);
                assert_eq!((op.0.as_str(), ended), ("unknown", 1));
                assert!(doubt.is_some(), "a thread that may exist was forgotten");
            } else {
                assert!(op.1.starts_with("dispatch_uncertain"), "{op:?}");
                assert_eq!((op.0.as_str(), ended), ("unknown", 0), "a run that may be at work was ended");
                assert_eq!(w.one::<String>("SELECT dispatch_state FROM codex_runs").await, "sending");
            }
            assert_eq!(w.one::<String>("SELECT status FROM tasks").await, "agreed");
        }
        // Taken, then the app stopped before the start was settled.
        let w = World::new().await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        codex_runner(&w, &daemons).start_selected(w.task, "Do it.", Actor::Controller, saved_selection(), None).await.unwrap();
        sqlx::query("UPDATE ops SET state = 'running', outcome = NULL, finished_at = NULL WHERE kind = 'start'").execute(w.db.pool()).await.unwrap();
        sqlx::query("UPDATE tasks SET status = 'agreed'").execute(w.db.pool()).await.unwrap();
        let (settled, _) = codex_runner(&w, &daemons).reconcile_at_boot().await.unwrap();
        assert_eq!(settled.iter().map(|r| r.code).collect::<Vec<_>>(), ["started"]);
        assert_eq!(w.one::<String>("SELECT state FROM ops WHERE kind = 'start'").await, "succeeded");
        assert_eq!(w.one::<String>("SELECT status FROM tasks").await, "running");
        // Asked again, nothing is settled twice.
        assert!(codex_runner(&w, &daemons).reconcile_at_boot().await.unwrap().0.is_empty());
    }

    /// A project with a Codex run and Claude runs: a Claude start (and a look
    /// at the project's room) reads no Claude Code list under the Codex
    /// run's worker home, and a Codex start reads no Claude Code list at all.
    #[tokio::test]
    async fn neither_start_in_a_mixed_project_reads_a_codex_worker_home_as_a_claude_folder() {
        let w = World::new().await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let home = w.path("home").display().to_string();
        let codex_task = w.new_task(2, "agreed").await;
        let started = codex_runner(&w, &daemons).start_selected(codex_task, "Do it.", Actor::Controller, saved_selection(), None).await.unwrap();
        assert_eq!(started.code, "started", "{started:?}");
        assert_eq!(w.one::<String>("SELECT account_dir FROM runs WHERE runtime = 'codex'").await, home);
        assert!(w.fake.commands().is_empty(), "a Codex start asked Claude Code: {:?}", w.fake.commands());
        // A Claude start of another task of the same project, with the Codex run live beside it.
        w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::Own));
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.runner.check_setup_location("pilot").await.unwrap();
        assert_eq!(w.asked_under(&home), [] as [String; 0]);
        // And a second Codex start with the Claude run live: still no Claude Code list.
        let before = w.fake.commands().len();
        let third = w.new_task(3, "agreed").await;
        assert_eq!(codex_runner(&w, &daemons).start_selected(third, "Do it.", Actor::Controller, saved_selection(), None).await.unwrap().code, "started");
        assert_eq!(w.fake.commands().len(), before, "a Codex start asked Claude Code: {:?}", &w.fake.commands()[before..]);
        assert_eq!(w.asked_under(&home), [] as [String; 0]);
    }

    /// A follow-up to a Codex run waits while its turn is at work, and goes
    /// when the watcher proves the run at rest: on the run's own thread,
    /// resumed and checked, as one turn under the message's tag, and the
    /// message is accepted. A message whose answer is lost is uncertain
    /// until the watcher sees its turn, and is then accepted; nothing is
    /// sent twice.
    #[tokio::test]
    async fn a_follow_up_to_a_codex_run_goes_at_rest_on_its_own_thread() {
        let w = World::new().await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let runner = Arc::new(codex_runner(&w, &daemons));
        let started = runner.start_selected(w.task, "Do it.", Actor::Controller, saved_selection(), None).await.unwrap();
        assert_eq!(started.code, "started", "{started:?}");
        let thread = w.one::<String>("SELECT thread_id FROM codex_runs").await;
        let (tag, waits) = runner.follow_up(w.task, "And the README.", Actor::User).await.unwrap();
        assert_eq!((waits.state, waits.code), (State::Nothing, "not_at_rest"), "{waits:?}");
        assert_eq!(daemons.daemon.calls_of("thread/resume"), 0);
        let state = |tag: String| {
            let db = w.db.clone();
            async move { sqlx::query_scalar::<_, String>("SELECT state FROM follow_ups WHERE tag = ?").bind(tag).fetch_one(db.pool()).await.unwrap() }
        };
        assert_eq!(state(tag.clone()).await, "queued");
        let watcher = crate::native::watch::Watcher::new(w.db.clone(), w.fake.clone(), runner.clone(), w.queue.clone(), w.path("records"));
        watcher.tick().await.unwrap();
        assert_eq!(daemons.daemon.calls_of("thread/resume"), 0, "sent while the brief's turn was at work");
        daemons.daemon.end_turn(&thread, "completed");
        watcher.tick().await.unwrap();
        assert_eq!(state(tag.clone()).await, "accepted");
        assert_eq!((daemons.daemon.calls_of("thread/start"), daemons.daemon.calls_of("thread/resume"), daemons.daemon.calls_of("turn/start")), (1, 1, 2));
        let sent = daemons.daemon.with(|s| s.calls.iter().rev().find(|(m, _)| m == "turn/start").unwrap().1.clone());
        assert_eq!(sent["clientUserMessageId"], json!(tag));
        assert_eq!(sent["input"][0]["text"], json!(format!("[follow-up {tag} from the user, through bot-hq] And the README.")));
        assert_eq!(sent["effort"], "low");
        assert!(w.fake.commands().is_empty(), "Claude Code was asked: {:?}", w.fake.commands());

        // At rest again, a message goes at once; its answer lost and not yet shown: uncertain, then seen.
        daemons.daemon.end_turn(&thread, "completed");
        watcher.tick().await.unwrap();
        daemons.daemon.with(|s| {
            s.lose.insert("turn/start");
            s.stale_turns = 1;
        });
        let (lost, sent) = runner.follow_up(w.task, "One more.", Actor::User).await.unwrap();
        assert_eq!((sent.state, sent.code), (State::Unknown, "delivery_uncertain"), "{sent:?}");
        assert_eq!(state(lost.clone()).await, "uncertain");
        daemons.daemon.with(|s| {
            s.lose.clear();
            s.stale_turns = 0;
        });
        watcher.tick().await.unwrap();
        assert_eq!(state(lost).await, "accepted");
        assert_eq!(daemons.daemon.calls_of("turn/start"), 3, "a message was sent twice");
    }

    /// A Codex run at rest after its brief, under `w`: the runner, the fake
    /// daemons, the watcher and the run's thread.
    async fn codex_at_rest(w: &World) -> (Arc<Runner>, Arc<crate::native::codex::fake::FakeDaemons>, crate::native::watch::Watcher, String) {
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let runner = Arc::new(codex_runner(w, &daemons));
        assert_eq!(runner.start_selected(w.task, "Do it.", Actor::Controller, saved_selection(), None).await.unwrap().code, "started");
        let thread = w.one::<String>("SELECT thread_id FROM codex_runs").await;
        daemons.daemon.end_turn(&thread, "completed");
        let watcher = crate::native::watch::Watcher::new(w.db.clone(), w.fake.clone(), runner.clone(), w.queue.clone(), w.path("records"));
        watcher.tick().await.unwrap();
        assert!(w.one::<Option<String>>("SELECT rested_at FROM codex_runs").await.is_some());
        (runner, daemons, watcher, thread)
    }

    /// The text of the newest turn sent to the fake daemon.
    fn last_sent(daemons: &crate::native::codex::fake::FakeDaemons) -> String {
        daemons.daemon.with(|s| s.calls.iter().rev().find(|(m, _)| m == "turn/start").unwrap().1["input"][0]["text"].as_str().unwrap().to_string())
    }

    /// The app stopped in a delivery: after the claim and before anything
    /// was sent, the message goes back to its place and goes first; after
    /// its turn was taken and before the message was accepted, it is
    /// accepted before the next one is sent; while its sending was not
    /// settled, it is uncertain and nothing is sent after it.
    #[tokio::test]
    async fn a_codex_delivery_the_app_stopped_in_is_settled_before_the_next_message() {
        let w = World::new().await;
        let (runner, daemons, watcher, thread) = codex_at_rest(&w).await;
        let state = |tag: String| {
            let db = w.db.clone();
            async move { sqlx::query_scalar::<_, String>("SELECT state FROM follow_ups WHERE tag = ?").bind(tag).fetch_one(db.pool()).await.unwrap() }
        };
        let run: i64 = w.one("SELECT run_id FROM codex_runs").await;
        // Two messages wait; the first is claimed by a delivery the app stopped in before it sent anything.
        sqlx::query("UPDATE codex_runs SET rested_at = NULL").execute(w.db.pool()).await.unwrap();
        let (first, _) = runner.follow_up(w.task, "First.", Actor::User).await.unwrap();
        let (second, _) = runner.follow_up(w.task, "Second.", Actor::User).await.unwrap();
        assert_eq!(w.queue.claim(run, Route::Resume).await.unwrap().unwrap().follow_up.tag, first);
        watcher.tick().await.unwrap();
        assert_eq!((state(first.clone()).await, state(second.clone()).await), ("accepted".to_string(), "queued".to_string()));
        assert!(last_sent(&daemons).contains(&first), "the later message went first");
        // Its turn taken, and the app stopped before the message was accepted: accepted first, then the next goes.
        sqlx::query("UPDATE follow_ups SET state = 'claimed' WHERE tag = ?").bind(&first).execute(w.db.pool()).await.unwrap();
        daemons.daemon.end_turn(&thread, "completed");
        watcher.tick().await.unwrap();
        assert_eq!((state(first.clone()).await, state(second.clone()).await), ("accepted".to_string(), "accepted".to_string()));
        assert!(last_sent(&daemons).contains(&second));
        assert_eq!(daemons.daemon.calls_of("turn/start"), 3);
        // Its sending not settled when the app stopped: uncertain, and nothing more is sent.
        daemons.daemon.end_turn(&thread, "completed");
        watcher.tick().await.unwrap();
        sqlx::query("UPDATE follow_ups SET state = 'claimed' WHERE tag = ?").bind(&second).execute(w.db.pool()).await.unwrap();
        sqlx::query("UPDATE codex_runs SET dispatch_state = 'sending'").execute(w.db.pool()).await.unwrap();
        let (third, kept) = runner.follow_up(w.task, "Third.", Actor::User).await.unwrap();
        assert_eq!(kept.code, "delivery_unsettled", "{kept:?}");
        assert_eq!((state(second).await, state(third).await), ("uncertain".to_string(), "queued".to_string()));
        assert_eq!(daemons.daemon.calls_of("turn/start"), 3);
    }

    /// The app stopped after claiming the only waiting message and before
    /// anything was sent: the watcher settles that claim by itself, with
    /// nothing else queued, and the message goes. One whose sending was not
    /// settled becomes uncertain at the watcher's next look, with the run
    /// not at rest.
    #[tokio::test]
    async fn a_lone_codex_claim_the_app_stopped_in_is_settled_by_the_watcher() {
        let w = World::new().await;
        let (runner, daemons, watcher, _thread) = codex_at_rest(&w).await;
        let run: i64 = w.one("SELECT run_id FROM codex_runs").await;
        sqlx::query("UPDATE codex_runs SET rested_at = NULL").execute(w.db.pool()).await.unwrap();
        let (only, _) = runner.follow_up(w.task, "Only.", Actor::User).await.unwrap();
        assert_eq!(w.queue.claim(run, Route::Resume).await.unwrap().unwrap().follow_up.tag, only);
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM follow_ups WHERE state = 'queued'").await, 0);
        watcher.tick().await.unwrap();
        assert_eq!(w.one::<String>("SELECT state FROM follow_ups").await, "accepted");
        assert!(last_sent(&daemons).contains(&only));
        // Its sending unsettled when the app stopped, and the run at work: uncertain at the next look.
        let w = World::new().await;
        let (runner, daemons, watcher, _thread) = codex_at_rest(&w).await;
        let run: i64 = w.one("SELECT run_id FROM codex_runs").await;
        sqlx::query("UPDATE codex_runs SET rested_at = NULL").execute(w.db.pool()).await.unwrap();
        let (only, _) = runner.follow_up(w.task, "Only.", Actor::User).await.unwrap();
        w.queue.claim(run, Route::Resume).await.unwrap().unwrap();
        sqlx::query("UPDATE codex_runs SET dispatch_tag = ?, dispatch_state = 'sending'").bind(&only).execute(w.db.pool()).await.unwrap();
        watcher.tick().await.unwrap();
        assert_eq!(w.one::<String>("SELECT state FROM follow_ups").await, "uncertain");
        assert_eq!(daemons.daemon.calls_of("turn/start"), 1);
    }

    /// A Codex run's worktree is proven its own before a message sets it to
    /// work: a path saved elsewhere, or a folder replaced at the run's path,
    /// sends nothing.
    #[tokio::test]
    async fn a_codex_follow_up_is_not_sent_into_a_worktree_that_is_no_longer_the_runs() {
        let w = World::new().await;
        let (runner, daemons, _watcher, _) = codex_at_rest(&w).await;
        let saved: String = w.one("SELECT worktree_path FROM runs").await;
        sqlx::query("UPDATE runs SET worktree_path = '/elsewhere'").execute(w.db.pool()).await.unwrap();
        assert_eq!(runner.follow_up(w.task, "x", Actor::User).await.unwrap().1.code, "worktree_not_owned");
        sqlx::query("UPDATE runs SET worktree_path = ?").bind(&saved).execute(w.db.pool()).await.unwrap();
        // The folder at the run's path replaced by a link to another folder.
        let other = w.path("other-folder");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::rename(&saved, w.path("moved-away")).unwrap();
        std::os::unix::fs::symlink(&other, &saved).unwrap();
        assert_eq!(runner.pump(w.task).await.unwrap().code, "worktree_not_owned");
        // Or by a plain folder.
        std::fs::remove_file(&saved).unwrap();
        std::fs::create_dir(&saved).unwrap();
        assert_eq!(runner.pump(w.task).await.unwrap().code, "worktree_not_owned");
        assert_eq!((daemons.daemon.calls_of("thread/resume"), daemons.daemon.calls_of("turn/start")), (0, 1));
        assert!(daemons.attested.lock().unwrap().len() == 1, "a replaced folder was attested");
    }

    /// Whoever asked loses the word while the delivery waits on the
    /// daemon: nothing is sent, and the message waits in its place.
    #[tokio::test]
    async fn a_codex_follow_up_whose_asker_loses_the_word_mid_delivery_is_not_sent() {
        let w = World::new().await;
        let (runner, daemons, _watcher, _) = codex_at_rest(&w).await;
        let (reached, release) = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
        daemons.daemon.with(|s| s.pause = Some(("thread/resume", reached.clone(), release.clone())));
        let revoked = Arc::new(AtomicBool::new(false));
        let may: crate::native::asked::StillMay = {
            let revoked = revoked.clone();
            Arc::new(move || {
                let revoked = revoked.load(Ordering::SeqCst);
                Box::pin(async move { if revoked { anyhow::bail!("the controller lost its grant") } else { Ok(()) } })
            })
        };
        let task = w.task;
        let sending = tokio::spawn({
            let runner = runner.clone();
            crate::native::asked::under(may, async move { runner.follow_up(task, "x", Actor::Controller).await })
        });
        reached.notified().await;
        revoked.store(true, Ordering::SeqCst);
        release.notify_one();
        let (tag, report) = sending.await.unwrap().unwrap();
        assert_eq!((report.state, report.code), (State::Failed, "no_longer_asked"), "{report:?}");
        assert_eq!(daemons.daemon.calls_of("turn/start"), 1, "sent after the asker lost the word");
        let (state, offers): (String, i64) = sqlx::query_as("SELECT state, offers FROM follow_ups WHERE tag = ?").bind(&tag).fetch_one(w.db.pool()).await.unwrap();
        assert_eq!((state.as_str(), offers), ("queued", 0));
    }

    /// What keeps a Claude wake back keeps a Codex delivery back: a paused
    /// project, a task on hold, and a finished task's run with no place left.
    #[tokio::test]
    async fn a_follow_up_to_a_codex_run_waits_for_a_pause_a_hold_and_the_limit() {
        let w = World::new().await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let runner = Arc::new(codex_runner(&w, &daemons));
        runner.start_selected(w.task, "Do it.", Actor::Controller, saved_selection(), None).await.unwrap();
        let thread = w.one::<String>("SELECT thread_id FROM codex_runs").await;
        daemons.daemon.end_turn(&thread, "completed");
        let watcher = crate::native::watch::Watcher::new(w.db.clone(), w.fake.clone(), runner.clone(), w.queue.clone(), w.path("records"));
        watcher.tick().await.unwrap();
        assert!(w.one::<Option<String>>("SELECT rested_at FROM codex_runs").await.is_some());
        sqlx::query("UPDATE projects_native SET paused_at = 'then'").execute(w.db.pool()).await.unwrap();
        assert_eq!(runner.follow_up(w.task, "x", Actor::User).await.unwrap().1.code, "project_paused");
        sqlx::query("UPDATE projects_native SET paused_at = NULL").execute(w.db.pool()).await.unwrap();
        sqlx::query("UPDATE tasks SET hold = 1").execute(w.db.pool()).await.unwrap();
        assert_eq!(runner.pump(w.task).await.unwrap().code, "held");
        sqlx::query("UPDATE tasks SET hold = 0, status = 'done'").execute(w.db.pool()).await.unwrap();
        sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
        // Another task of the project at work under its own folder: the one place is taken.
        w.run_under("pilot", 5, &w.path("claude").display().to_string()).await;
        assert_eq!(runner.pump(w.task).await.unwrap().code, "at_capacity");
        assert_eq!(daemons.daemon.calls_of("thread/resume"), 0);
    }

    #[tokio::test]
    async fn a_codex_row_is_refused_by_a_runner_without_worker_daemons() {
        let w = World::new().await;
        let runner = w.restarted(Duration::ZERO).with_models(Arc::new(crate::native::models::FixedModels(vec![codex_row(&w.path("home"))])));
        let refused = runner.start_selected(w.task, "Do it.", Actor::Controller, saved_selection(), None).await.unwrap();
        assert_eq!((refused.code, refused.state, refused.run), ("model_codex", State::Failed, None));
        assert!(runner.setup_account(None, Some("builder")).await.unwrap_err().to_string().contains("model_codex"));
    }

    #[tokio::test]
    async fn one_limit_holds_for_claude_and_codex_runs_alike() {
        // A Codex run holds the project's one place: a Claude start finds no room.
        let w = World::new().await;
        sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let runner = codex_runner(&w, &daemons);
        assert_eq!(runner.start_selected(w.task, "Do it.", Actor::Controller, saved_selection(), None).await.unwrap().code, "started");
        let second = w.new_task(2, "agreed").await;
        assert_eq!(runner.start(second, "brief", Actor::User).await.unwrap().code, "at_capacity");
        // A waiting Codex start waits like any other.
        let third = w.new_task(3, "agreed").await;
        let waits = runner.start_when(third, "brief", Actor::Controller, saved_selection(), None, WhenBusy::Wait).await.unwrap();
        assert_eq!(waits.code, "waiting_for_room", "{waits:?}");
        // A finished task's Codex run holds its place until it is proven at rest.
        sqlx::query("UPDATE tasks SET status = 'done' WHERE id = ?").bind(w.task).execute(w.db.pool()).await.unwrap();
        assert_eq!(runner.start(second, "brief", Actor::User).await.unwrap().code, "at_capacity");
        sqlx::query("UPDATE codex_runs SET rested_at = 'now', active_turn = NULL").execute(w.db.pool()).await.unwrap();
        w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::Own));
        assert_ne!(runner.start(second, "brief", Actor::User).await.unwrap().code, "at_capacity");

        // A Claude run holds the one place: a Codex start finds no room.
        let w = World::new().await;
        sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
        w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::Own));
        assert_eq!(w.runner.start(w.task, "brief", Actor::User).await.unwrap().state, State::Succeeded);
        let second = w.new_task(2, "agreed").await;
        let daemons = Arc::new(crate::native::codex::fake::FakeDaemons::new());
        let refused = codex_runner(&w, &daemons).start_selected(second, "Do it.", Actor::Controller, saved_selection(), None).await.unwrap();
        assert_eq!(refused.code, "at_capacity", "{refused:?}");
        assert_eq!(daemons.daemon.calls_of("thread/start"), 0);
    }

    #[tokio::test]
    async fn saved_model_refusals_reserve_no_run() {
        let w = World::new().await;
        let row = saved_row(&w.path("home"));
        for (why, change) in [("model_unknown", "missing"), ("model_codex", "codex"), ("model_gateway", "endpoint"),
            ("model_gateway", "token"), ("model_cli_settings", "settings"), ("model_name_unusable", "name"),
            ("account_folder_missing", "relative"), ("account_folder_missing", "absent")] {
            let mut model = row.clone();
            match change {
                "codex" => model.runtime = "codex".into(),
                "endpoint" => model.has_endpoint = true,
                "token" => model.has_token = true,
                "settings" => model.has_cli_settings = true,
                "name" => model.model_name = "--help".into(),
                "relative" => model.config_dir = Some("relative".into()),
                "absent" => model.config_dir = Some(w.path("missing").display().to_string()),
                _ => model.id = "other".into(),
            }
            let runner = w.restarted(Duration::ZERO).with_models(Arc::new(crate::native::models::FixedModels(vec![model])));
            let result = runner.start_selected(w.task, "brief", Actor::Controller, saved_selection(), None).await.unwrap();
            assert_eq!((result.code, result.state, result.run), (why, State::Failed, None), "{change}: {result:?}");
            assert!(result.op.is_some());
        }
        assert_eq!(w.one::<i64>("SELECT count(*) FROM runs").await, 0);
        assert!(w.fake.commands().is_empty());
    }

    #[tokio::test]
    async fn saved_model_waiting_start_resolves_again_when_room_opens() {
        for outcome in ["model_unknown", "account_changed", "model_changed", "started"] {
            let w = World::full().await;
            let task = w.new_task(2, "agreed").await;
            let row = saved_row(&w.path("home"));
            let runner = w.restarted(Duration::ZERO).with_models(Arc::new(crate::native::models::FixedModels(vec![row.clone()])));
            let wait = runner.start_when(task, "brief", Actor::Controller, saved_selection(), None, WhenBusy::Wait).await.unwrap();
            assert_eq!(wait.code, "waiting_for_room");
            let request: i64 = w.one("SELECT id FROM start_requests").await;
            let pending = deferred::waiting(w.db.pool(), request).await.unwrap().unwrap();
            assert_eq!(pending.selection, Some(saved_selection()));
            w.room();
            let rows = match outcome {
                "model_unknown" => vec![],
                "account_changed" => vec![saved_row(&w.path("seed"))],
                "model_changed" => vec![crate::native::models::ModelRow { model_name: "haiku".into(), ..row }],
                _ => vec![row],
            };
            let runner = w.restarted(Duration::ZERO).with_models(Arc::new(crate::native::models::FixedModels(rows)));
            runner.try_waiting(request, brief).await.unwrap();
            if outcome == "started" {
                assert_eq!(w.launches(), 2);
                let folder: String = w.one("SELECT account_dir FROM runs WHERE task_id = 2").await;
                assert_eq!(folder, w.path("home").to_str().unwrap());
            } else {
                let why: String = w.one("SELECT outcome_text FROM start_requests").await;
                assert!(why.contains(outcome), "{why}");
                assert_eq!(w.launches(), 1);
            }
        }
    }

    #[tokio::test]
    async fn saved_model_recovery_keeps_a_schema_7_starts_requested_model() {
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::IsLostAndNothingRuns);
        let launch = w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        let name: String = w.one("SELECT name_tag FROM runs").await;
        // Before schema 8 the start operation alone carried the request.
        sqlx::query("UPDATE ops SET payload = ? WHERE id = ?")
            .bind(json!({"name": name, "selection": {"model": "opus", "effort":"low"}}).to_string())
            .bind(launch.op).execute(w.db.pool()).await.unwrap();
        w.fake.show(SESSIONS[0], Some(&name), Shown::Working, &w.checkout());
        let reports = w.restarted(Duration::ZERO).reconcile().await.unwrap();
        let report = reports.iter().find(|report| report.code == "started").unwrap();
        assert!(report.text.contains("model opus") && report.text.contains("effort low"), "{}", report.text);
    }

    #[tokio::test]
    async fn saved_model_trust_retry_refuses_a_changed_account() {
        let w = World::new().await;
        let original = saved_row(&w.path("home"));
        let changed = saved_row(&w.path("seed"));
        let runner = w.restarted(Duration::ZERO).with_models(Arc::new(crate::native::models::FixedModels(vec![original])));
        w.fake.launches.lock().unwrap().push_back(Launch::NotTrusted);
        let blocked = runner.start_selected(w.task, "brief", Actor::Controller, saved_selection(), None).await.unwrap();
        assert_eq!(blocked.code, "needs_trust");
        assert!(blocked.text.contains("Builder"));
        let runner = w.restarted(Duration::ZERO).with_models(Arc::new(crate::native::models::FixedModels(vec![changed])));
        let retry = runner.start_selected(w.task, "brief", Actor::User, Default::default(), blocked.op).await.unwrap();
        assert_eq!((retry.code, retry.run), ("account_changed", None));
        assert_eq!(w.one::<i64>("SELECT count(*) FROM runs").await, 1);
        assert_eq!(w.launches(), 1);
    }

    /// One config folder whose list does not answer holds up only what depends on it
    /// (`f560e60a`). A run's own operations read its own folder's list and no other; a look at a
    /// project's room reads the folders of that project's runs, and the one a start would run
    /// under. Here another project's folder does not answer: this project's checkout is looked
    /// at, two tasks are started, the project is paused and resumed, and a session is stopped and
    /// removed, and that folder is never asked.
    #[tokio::test]
    async fn a_folder_that_does_not_answer_holds_up_nothing_of_another_projects_runs() {
        let w = World::new().await;
        let folder = w.path("elsewhere").display().to_string();
        w.elsewhere(&folder).await;
        w.fake.stalls_in.lock().unwrap().push((folder.clone(), Duration::from_secs(60)));
        let second = w.new_task(2, "agreed").await;
        w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::Own));
        tokio::time::timeout(Duration::from_secs(20), async {
            assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
            w.runner.check_setup_location("pilot").await.unwrap();
            assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
            let paused = w.runner.pause("pilot", Actor::User, false).await.unwrap();
            assert_eq!(paused.sessions.iter().map(|one| one.outcome).collect::<Vec<_>>(), ["stopped", "stopped"], "{paused:?}");
            let resumed = w.runner.resume("pilot", Actor::User, false).await.unwrap();
            assert_eq!(resumed.continued.iter().map(|one| one.number).collect::<Vec<_>>(), [1, 2], "{resumed:?}");
            assert_eq!(word(&w.runner.stop(w.task, Actor::User).await.unwrap()), (State::Succeeded, "stopped"));
            assert_eq!(w.runner.remove(w.task, Actor::User, None).await.unwrap().state, State::Succeeded);
        })
        .await
        .expect("nothing waited for the folder that does not answer");
        assert_eq!(w.asked_under(&folder), [] as [String; 0]);
    }

    /// A start is confirmed in its own folder's list, read again and again for the time a new
    /// session is given to show there (`Waits::listed`). Another folder whose list answers only
    /// after that time takes none of it (EYES, plan review of `f560e60a`).
    #[tokio::test]
    async fn a_start_is_seen_in_its_own_folder_while_another_folder_is_slow_to_answer() {
        let w = World::new().await;
        let folder = w.path("elsewhere").display().to_string();
        w.elsewhere(&folder).await;
        w.fake.stalls_in.lock().unwrap().push((folder.clone(), Duration::from_secs(1)));
        w.fake.launches.lock().unwrap().push_back(Launch::RunsAndIsListedAtTheThirdLook);
        let report = w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "started"), "{report:?}");
        assert_eq!(w.asked_under(&folder), [] as [String; 0]);
    }

    /// A start under a config folder whose list cannot be read launches nothing: the session it
    /// would make is to be seen in that list and in no other. (Before, such a start was launched
    /// when no run of that folder was left, and was then said not to be known.)
    #[tokio::test]
    async fn a_start_under_a_folder_whose_list_cannot_be_read_launches_nothing() {
        let w = World::new().await;
        let folder = w.path("home");
        let account = folder.to_str().unwrap();
        let runner = w.restarted(Duration::ZERO).with_models(Arc::new(crate::native::models::FixedModels(vec![saved_row(&folder)])));
        w.fake.unreadable_in.lock().unwrap().push(account.into());
        let refused = runner.start_selected(w.task, "brief", Actor::Controller, saved_selection(), None).await.unwrap();
        assert_eq!((refused.state, refused.code, refused.run), (State::Failed, "registry_unreadable", None), "{refused:?}");
        assert_eq!(w.one::<i64>("SELECT count(*) FROM runs").await, 0);
        assert_eq!(w.fake.commands(), [] as [String; 0]);
        // Once it can be read, the same start goes, under that folder.
        w.fake.unreadable_in.lock().unwrap().clear();
        let started = runner.start_selected(w.task, "brief", Actor::Controller, saved_selection(), None).await.unwrap();
        assert_eq!(word(&started), (State::Succeeded, "started"), "{started:?}");
        assert_eq!(w.one::<String>("SELECT account_dir FROM runs").await, account);
    }

    /// The same for a start that waits for room: while its folder's list cannot be read it
    /// waits, as on a fault, and it is launched once the list can be read.
    #[tokio::test]
    async fn a_waiting_start_under_a_folder_whose_list_cannot_be_read_waits() {
        let w = World::full().await;
        let task = w.new_task(2, "agreed").await;
        let folder = w.path("home");
        let runner = w.restarted(Duration::ZERO).with_models(Arc::new(crate::native::models::FixedModels(vec![saved_row(&folder)])));
        let wait = runner.start_when(task, "brief", Actor::Controller, saved_selection(), None, WhenBusy::Wait).await.unwrap();
        assert_eq!(wait.code, "waiting_for_room");
        let request: i64 = w.one("SELECT id FROM start_requests").await;
        w.room();
        w.fake.unreadable_in.lock().unwrap().push(folder.display().to_string());
        let tried = runner.try_waiting(request, brief).await.unwrap();
        assert!(matches!(&tried, Tried::Waits { code, faulted: true } if code == "registry_unreadable"), "{tried:?}");
        assert_eq!(w.launches(), 1);
        w.fake.unreadable_in.lock().unwrap().clear();
        let tried = runner.try_waiting(request, brief).await.unwrap();
        assert!(matches!(&tried, Tried::Launched(report) if report.code == "started"), "{tried:?}");
    }

    /// Within a project, a run whose folder's list cannot be read is counted, not refused
    /// (`f560e60a`): it holds a place, and is taken to be in the checkout, for nothing is
    /// known of where it is. The project's other sessions go on: one under another folder is
    /// paused and resumed, delivered to now (its stop in its own folder, its wake held to the
    /// project's room), dropped, and woken as that room allows; a start and the setup terminal
    /// are held to the same room; and the run that cannot be seen answers "not known" as before,
    /// with nothing told to it.
    #[tokio::test]
    async fn a_run_whose_folder_cannot_be_read_holds_its_place_while_the_projects_others_go_on() {
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::Own));
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.long_ago().await;
        let folder = w.path("second").display().to_string();
        let unseen = w.run_under("pilot", 2, &folder).await;
        w.fake.unreadable_in.lock().unwrap().push(folder.clone());

        let paused = w.runner.pause("pilot", Actor::User, false).await.unwrap();
        assert_eq!(paused.sessions.iter().map(|one| (one.number, one.outcome)).collect::<Vec<_>>(), [(1, "stopped"), (2, "not_known")], "{paused:?}");
        w.fake.calls.lock().unwrap().clear();
        let resumed = w.runner.resume("pilot", Actor::User, false).await.unwrap();
        assert_eq!(resumed.continued.iter().map(|one| one.number).collect::<Vec<_>>(), [1], "{resumed:?}");
        assert!(w.fake.commands().iter().any(|command| command.starts_with(&format!("resume {} ", SESSIONS[0]))), "not continued: {:?}", w.fake.commands());

        w.runner.follow_up(w.task, "Also this.", Actor::User).await.unwrap();
        w.fake.calls.lock().unwrap().clear();
        let delivered = w.runner.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&delivered), (State::Succeeded, "woke"), "{delivered:?}");
        let commands = w.fake.commands();
        assert!(commands.len() == 2 && commands[0] == format!("stop {}", short(SESSIONS[0])) && commands[1].starts_with(&format!("resume {} ", SESSIONS[0])), "{commands:?}");

        sqlx::query("UPDATE tasks SET status = 'dropped' WHERE id = ?").bind(w.task).execute(w.db.pool()).await.unwrap();
        let dropped = w.runner.stop_dropped(w.task, Actor::User).await.unwrap().expect("the dropped task's session runs");
        assert_eq!(word(&dropped), (State::Succeeded, "stopped"), "{dropped:?}");

        // Agreed again, with the project's limit at one: the run that cannot be seen holds that place.
        sqlx::query("UPDATE tasks SET status = 'running' WHERE id = ?").bind(w.task).execute(w.db.pool()).await.unwrap();
        sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
        w.fake.calls.lock().unwrap().clear();
        let (_, kept) = w.runner.follow_up(w.task, "And this.", Actor::User).await.unwrap();
        assert_eq!(word(&kept), (State::Nothing, "at_capacity"), "{kept:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0]);
        let third = w.new_task(3, "agreed").await;
        assert_eq!(word(&w.runner.start(third, "brief", Actor::User).await.unwrap()), (State::Failed, "at_capacity"));
        // With room, a start is still kept out of the checkout the run may be in, and so is setup;
        // the session in its own worktree is woken beside it.
        sqlx::query("UPDATE projects_native SET max_running = 3").execute(w.db.pool()).await.unwrap();
        assert_eq!(word(&w.runner.start(third, "brief", Actor::User).await.unwrap()), (State::Failed, "checkout_in_use"));
        let setup = w.runner.check_setup_location("pilot").await.unwrap_err().to_string();
        assert!(setup.contains("Task 2 may be using the shared checkout"), "{setup}");
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));
        assert_eq!(w.launches(), 0, "nothing was launched beside the session that was woken");

        assert_eq!(word(&w.runner.stop(unseen, Actor::User).await.unwrap()), (State::Failed, "registry_unreadable"));
        let removal = w.runner.remove(unseen, Actor::User, None).await.unwrap();
        assert_eq!(word(&removal), (State::Failed, "registry_unreadable"), "{removal:?}");
        assert!(removal.text.contains("once Claude Code's list can be read"), "{}", removal.text);
        assert!(w.asked_under(&folder).iter().all(|call| call.starts_with("agents ")), "{:?}", w.asked_under(&folder));
    }

    /// A start that may wait, in a project with a run whose folder's list is cut off at
    /// `claude`'s time limit, waits for the place that run holds, and is launched once the
    /// list shows that run stopped.
    #[tokio::test]
    async fn a_start_waits_for_the_place_of_a_run_whose_folder_cannot_be_read() {
        let w = World::new().await;
        sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
        let folder = w.path("second").display().to_string();
        w.run_under("pilot", 2, &folder).await;
        w.fake.timed_out_in.lock().unwrap().push(folder.clone());
        let wait = w.start_waiting(w.task, Actor::User).await;
        assert_eq!(word(&wait), (State::Waiting, "waiting_for_room"), "{wait:?}");
        let request: i64 = w.one("SELECT id FROM start_requests").await;
        let tried = w.runner.try_waiting(request, brief).await.unwrap();
        assert!(matches!(&tried, Tried::Waits { code, faulted: false } if code == "at_capacity"), "{tried:?}");
        assert_eq!(w.launches(), 0);
        w.fake.timed_out_in.lock().unwrap().clear();
        w.fake.show(ELSEWHERE, None, Shown::NoProcess, &w.path("other"));
        let tried = w.runner.try_waiting(request, brief).await.unwrap();
        assert!(matches!(&tried, Tried::Launched(report) if report.code == "started"), "{tried:?}");
    }

    /// The same the other way round: with the default folder's list the one that cannot be
    /// read, a start under another folder is held to the room the default folder's run may hold.
    #[tokio::test]
    async fn a_start_under_an_account_is_held_to_the_room_of_a_default_run_that_cannot_be_seen() {
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::Own));
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        let folder = w.path("home");
        let runner = w.restarted(Duration::ZERO).with_models(Arc::new(crate::native::models::FixedModels(vec![saved_row(&folder)])));
        let second = w.new_task(2, "agreed").await;
        w.fake.default_unreadable.store(true, Ordering::SeqCst);
        let held = runner.start_selected(second, "brief", Actor::Controller, saved_selection(), None).await.unwrap();
        assert_eq!(word(&held), (State::Failed, "checkout_in_use"), "{held:?}");
        assert!(held.text.contains("the default config folder could not be read"), "{}", held.text);
        assert_eq!(w.launches(), 1);
        w.fake.default_unreadable.store(false, Ordering::SeqCst);
        let started = runner.start_selected(second, "brief", Actor::Controller, saved_selection(), None).await.unwrap();
        assert_eq!(word(&started), (State::Succeeded, "started"), "{started:?}");
    }

    /// A session its list showed with no process while another folder of its project was held
    /// up to `claude`'s time limit is not woken on that showing: it may have been set going in
    /// the meantime, and a wake would start a copy of it (EYES `6d6aa4f4`). Once the folder that
    /// did not answer is given up on, the folders that answered are read again, and the session
    /// is seen at work: its message waits for the turn's end.
    #[tokio::test]
    async fn a_session_is_not_woken_on_what_its_list_showed_before_another_folder_was_given_up_on() {
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        let folder = w.path("second").display().to_string();
        w.run_under("pilot", 2, &folder).await;
        w.fake.stalls_in.lock().unwrap().push((folder.clone(), Duration::from_secs(1)));
        w.fake.timed_out_in.lock().unwrap().push(folder.clone());
        w.fake.calls.lock().unwrap().clear();
        let (runner, task) = (w.runner.clone(), w.task);
        let sending = tokio::spawn(async move { runner.follow_up(task, "Also update the README.", Actor::User).await.unwrap() });
        // The session's own folder has answered "no process", and the other folder's list is held.
        w.asked_for_the_list_of(Some(&folder)).await;
        assert!(w.fake.calls().contains(&"agents".to_string()), "{:?}", w.fake.calls());
        // Meanwhile the session is set going by somebody else.
        w.show(SESSIONS[0], Shown::Working);
        let (_, report) = sending.await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "waits_for_the_turn_end"), "{report:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0], "a session set going meanwhile was woken: a copy of it");
    }

    /// The same for the room a wake is held to: a session of the project under a third folder,
    /// with no process as its list first showed it, is set going while the folder that does not
    /// answer is held; read again, it takes the last place, and nothing is woken.
    #[tokio::test]
    async fn the_room_a_wake_is_held_to_is_read_again_once_a_folder_that_did_not_answer_was_given_up_on() {
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        sqlx::query("UPDATE projects_native SET max_running = 2").execute(w.db.pool()).await.unwrap();
        let (held, third) = (w.path("second").display().to_string(), w.path("third").display().to_string());
        w.run_under("pilot", 2, &held).await;
        w.run_in("pilot", 3, &third, SESSIONS[1]).await;
        w.fake.show_in(Some(&third), SESSIONS[1], None, Shown::NoProcess, &w.path("other"));
        w.fake.stalls_in.lock().unwrap().push((held.clone(), Duration::from_secs(1)));
        w.fake.timed_out_in.lock().unwrap().push(held.clone());
        w.fake.calls.lock().unwrap().clear();
        let (runner, task) = (w.runner.clone(), w.task);
        let sending = tokio::spawn(async move { runner.follow_up(task, "Also update the README.", Actor::User).await.unwrap() });
        w.asked_for_the_list_of(Some(&held)).await;
        w.asked_for_the_list_of(Some(&third)).await;
        w.fake.show_in(Some(&third), SESSIONS[1], None, Shown::Working, &w.path("other"));
        let (_, report) = sending.await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "at_capacity"), "{report:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0]);
        // The held folder is asked once a look, and the folders that answered twice.
        assert_eq!(w.asked_under(&held).len(), 1, "{:?}", w.fake.calls());
        assert_eq!(w.asked_under(&third).len(), 2, "{:?}", w.fake.calls());
    }

    /// A refusal for room that a run whose folder cannot be read takes part in names that
    /// folder: the run is counted, or kept in the checkout, without being seen, and the words
    /// say so and why, for a start, a wake and the setup terminal alike. The codes are those
    /// of any lack of room.
    #[tokio::test]
    async fn a_refusal_for_room_names_the_folder_whose_list_could_not_be_read() {
        let w = World::new().await;
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.long_ago().await;
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        let folder = w.path("second").display().to_string();
        w.run_under("pilot", 2, &folder).await;
        w.fake.unreadable_in.lock().unwrap().push(folder.clone());
        let unseen = format!("Task 2 is counted without being seen: Claude Code's list of sessions under the config folder {folder} could not be read");
        let third = w.new_task(3, "agreed").await;

        sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
        let full = w.runner.start(third, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&full), (State::Failed, "at_capacity"), "{full:?}");
        assert!(full.text.contains(&unseen), "{}", full.text);
        let (_, kept) = w.runner.follow_up(w.task, "Also this.", Actor::User).await.unwrap();
        assert_eq!(word(&kept), (State::Nothing, "at_capacity"), "{kept:?}");
        assert!(kept.text.contains(&unseen) && kept.text.ends_with("The message waits."), "{}", kept.text);

        sqlx::query("UPDATE projects_native SET max_running = 3").execute(w.db.pool()).await.unwrap();
        let where_it_is = format!("Claude Code's list of sessions under the config folder {folder} could not be read");
        let in_use = w.runner.start(third, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&in_use), (State::Failed, "checkout_in_use"), "{in_use:?}");
        assert!(in_use.text.starts_with("task 2 may be in the project's checkout itself") && in_use.text.contains(&where_it_is), "{}", in_use.text);
        let waits = w.runner.pump(w.task).await.unwrap();
        assert_eq!(word(&waits), (State::Nothing, "checkout_in_use"), "{waits:?}");
        assert!(waits.text.contains("task 2 may be there") && waits.text.contains(&where_it_is), "{}", waits.text);
        let setup = w.runner.check_setup_location("pilot").await.unwrap_err().to_string();
        assert!(setup.starts_with("Task 2 may be using the shared checkout") && setup.contains(&where_it_is), "{setup}");
        assert_eq!(w.launches(), 1, "only the first start was launched");
        assert!(!w.fake.commands().iter().any(|command| command.starts_with("resume ")), "{:?}", w.fake.commands());
    }

    #[tokio::test]
    async fn trust_retry_checks_the_start_it_was_shown_and_keeps_the_selected_settings() {
        let w=World::new().await;
        let op=sqlx::query("INSERT INTO ops(task_id,kind,requested_by,state,outcome,payload) VALUES (?,'start','driver','failed','needs_trust: checkout',?)")
            .bind(w.task).bind(json!({"selection":{"model":"opus","effort":"low"}}).to_string()).execute(w.db.pool()).await.unwrap().last_insert_rowid();
        let stale=w.runner.start_selected(w.task,"brief",Actor::User,Default::default(),Some(op+1)).await.unwrap();
        assert_eq!(stale.code,"start_changed");
        assert!(w.fake.commands().is_empty());
        // The stand-in has no selected launcher. The real CLI test verifies
        // that wire; here the saved request must survive the trust retry.
        let retried=w.runner.start_selected(w.task,"brief",Actor::User,Default::default(),Some(op)).await.unwrap();
        assert_eq!(retried.code,"not_started");
        let recorded:String=sqlx::query_scalar("SELECT payload FROM ops WHERE id=?").bind(retried.op).fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(serde_json::from_str::<Value>(&recorded).unwrap()["selection"],json!({"model":"opus","effort":"low"}));
        let again=w.runner.start_selected(w.task,"brief",Actor::User,Default::default(),Some(op)).await.unwrap();
        assert_eq!(again.code,"start_changed");
    }

    /// What a start saves is what the task's page reads back for the run it
    /// reserved: a partial selection stays partial, a start with none says
    /// none was asked for, and a start refused because a run goes on does
    /// not stand in for that run's own.
    #[tokio::test]
    async fn the_task_page_reads_back_what_each_runs_own_start_requested() {
        use crate::native::board::{detail, RequestedView};
        use crate::native::claude_cli::TaskSelection;
        let w = World::new().await;
        // The stand-in cannot launch with a selection, but the run is reserved, with what was asked, first.
        let first = w.runner.start_selected(w.task, "brief", Actor::Driver, TaskSelection { model: Some("opus".into()), effort: None, model_id: None }, None).await.unwrap();
        assert_eq!(first.code, "not_started", "{first:?}");
        let second = w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(second.state, State::Succeeded, "{second:?}");
        let refused = w.runner.start_selected(w.task, "brief", Actor::Driver, TaskSelection { model: Some("haiku".into()), effort: Some("max".into()), model_id: None }, None).await.unwrap();
        assert_eq!((refused.code, refused.run), ("already_started", second.run));

        let runs = detail(&w.db, w.task).await.unwrap().unwrap().runs;
        let read: Vec<_> = runs.iter().map(|r| (r.run.id, r.requested.clone())).collect();
        assert_eq!(read, [
            (second.run.unwrap(), Some(RequestedView { model: None, effort: None })),
            (first.run.unwrap(), Some(RequestedView { model: Some("opus".into()), effort: None })),
        ]);
    }

    #[tokio::test]
    async fn a_start_that_fails_or_is_refused_by_claude_code_leaves_nothing_running() {
        // A folder Claude Code does not trust yet: said so, and bot-hq does not trust it for the user.
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::NotTrusted);
        let report = w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "needs_trust"), "{report:?}");
        assert!(report.text.contains(&w.checkout().display().to_string()), "{}", report.text);
        assert!(w.one::<Option<String>>("SELECT ended_at FROM runs").await.is_some());
        assert_eq!(w.one::<String>("SELECT status FROM tasks").await, "agreed");

        // The command was never run: nothing was started, and the task is free again.
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::NeverRuns);
        let report = w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "not_started"), "{report:?}");
        assert!(report.text.contains("was not found"), "{}", report.text);
        assert!(w.one::<Option<String>>("SELECT ended_at FROM runs").await.is_some());
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));

        // The command ran and exited with an error, and nothing is listed. The service it talks to may
        // have taken the request all the same: unknown, and the run keeps its place.
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::ExitsWithAnError);
        let report = w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Unknown, "outcome_unknown"), "{report:?}");
        assert!(report.text.contains("the service could not be reached"), "{}", report.text);
        assert_eq!(w.one::<Option<String>>("SELECT ended_at FROM runs").await, None);
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Failed, "already_started"));
        // Only you can say that it did not start. Then the task can be started anew.
        assert_eq!(word(&w.runner.release(w.task, Actor::Driver).await.unwrap()), (State::Failed, "users_only"));
        assert_eq!(w.one::<Option<String>>("SELECT ended_at FROM runs").await, None);
        let report = w.runner.release(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "released"), "{report:?}");
        assert!(w.one::<Option<String>>("SELECT ended_at FROM runs").await.is_some());
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM ops WHERE state IN ('running', 'unknown')").await, 0, "the start it settles was left open");
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        assert_eq!(w.one::<String>("SELECT name_tag FROM runs WHERE ended_at IS NULL").await.split('-').nth(3), Some("r2"));
        // A run whose session is known is not given up this way.
        assert_eq!(word(&w.runner.release(w.task, Actor::User).await.unwrap()), (State::Failed, "nothing_to_release"));

        // A run is not given up while a session is listed under its name: that one is taken by looking again.
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::IsLostAndNothingRuns);
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        let name: String = w.one("SELECT name_tag FROM runs").await;
        w.fake.show(SESSIONS[3], Some(&name), Shown::Working, &w.checkout());
        assert_eq!(word(&w.runner.release(w.task, Actor::User).await.unwrap()), (State::Failed, "session_listed"));
        assert_eq!(w.one::<Option<String>>("SELECT ended_at FROM runs").await, None);

        // It names one session and the list shows another under the run's name: not taken on either's word.
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::NamesAnotherSessionThanTheList);
        let report = w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Unknown, "outcome_unknown"), "{report:?}");
        assert_eq!(w.one::<Option<String>>("SELECT claude_session_id FROM runs").await, None);

        // It says it started a session and none is listed: unknown, not a success.
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::SaysItRanAndNothingIsListed);
        let report = w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Unknown, "outcome_unknown"), "{report:?}");
        assert_eq!(w.one::<Option<String>>("SELECT claude_session_id FROM runs").await, None);
        assert_eq!(w.one::<String>("SELECT status FROM tasks").await, "agreed");
    }

    #[tokio::test]
    async fn a_start_is_refused_when_the_task_or_the_project_is_not_ready_for_one() {
        let w = World::new().await;
        // A number two files carry: which file is the task is the user's call.
        sqlx::query("UPDATE tasks SET problem = 'two files carry task 1: tasks/001-a.md and tasks/001-b.md'").execute(w.db.pool()).await.unwrap();
        let report = w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "task_problem"));
        assert!(report.text.contains("tasks/001-b.md"));
        sqlx::query("UPDATE tasks SET problem = NULL").execute(w.db.pool()).await.unwrap();

        // Not agreed yet, done, or dropped.
        for (number, status) in [(2, "idea"), (3, "done"), (4, "dropped")] {
            let task = w.new_task(number, status).await;
            assert_eq!(word(&w.runner.start(task, "brief", Actor::Driver).await.unwrap()), (State::Failed, "not_agreed"), "{status}");
        }
        // No brief.
        assert_eq!(word(&w.runner.start(w.task, "  \n", Actor::User).await.unwrap()), (State::Failed, "no_brief"));
        // A task nobody knows is an error, not an operation.
        assert!(w.runner.start(999, "brief", Actor::User).await.is_err());
        // The list cannot be read: what else runs in the project is not known.
        w.fake.unreadable.store(true, Ordering::SeqCst);
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Failed, "registry_unreadable"));
        w.fake.unreadable.store(false, Ordering::SeqCst);
        assert_eq!(w.fake.commands(), [] as [String; 0], "a refused start ran a command");

        // Started once: not twice.
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Failed, "already_started"));
        assert_eq!(w.fake.commands().len(), 1);
        // Every request was written down, refused or not.
        assert_eq!(w.ops().await.len(), 8);
    }

    #[tokio::test]
    async fn no_more_tasks_run_in_a_project_than_its_limit() {
        let w = World::new().await;
        sqlx::query("UPDATE projects_native SET max_running = 2").execute(w.db.pool()).await.unwrap();
        let (second, third) = (w.new_task(2, "agreed").await, w.new_task(3, "agreed").await);
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.show(SESSIONS[0], Shown::Working);
        assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.fake.show(SESSIONS[1], None, Shown::Idle, &w.checkout().join(".claude/worktrees/b-task"));
        let report = w.runner.start(third, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "at_capacity"), "{report:?}");
        // A session with no process holds no place.
        w.show(SESSIONS[0], Shown::NoProcess);
        assert_eq!(word(&w.runner.start(third, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));

        // Nor does a session Claude Code no longer lists: neither in the project's count, nor in the checkout.
        let w = World::new().await;
        sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
        let second = w.new_task(2, "agreed").await;
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.show(SESSIONS[0], Shown::Absent);
        let report = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "started"), "a session that is gone held a place: {report:?}");
    }

    /// The project's limit is its user's to change at any moment. A start
    /// that waited for its turn in the project decides by the limit as it is
    /// when its turn comes, not as it was when the start was asked for.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_that_waited_for_its_turn_decides_by_the_limit_as_it_is_then() {
        for (before, after, comes_to) in [(2, 1, (State::Failed, "at_capacity")), (1, 2, (State::Succeeded, "started"))] {
            let w = World::new().await;
            sqlx::query("UPDATE projects_native SET max_running = ?").bind(before).execute(w.db.pool()).await.unwrap();
            let second = w.new_task(2, "agreed").await;
            assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
            w.show(SESSIONS[0], Shown::Working);
            // Something else is being set going in the project: the start waits for its turn.
            let turn = w.runner.one_activation_in("pilot").await;
            let starting = tokio::spawn({
                let runner = w.runner.clone();
                async move { runner.start(second, "brief", Actor::User).await.unwrap() }
            });
            w.waits_for_its_turn().await;
            sqlx::query("UPDATE projects_native SET max_running = ?").bind(after).execute(w.db.pool()).await.unwrap();
            drop(turn);
            let report = tokio::time::timeout(Duration::from_secs(20), starting).await.expect("the start never ended").unwrap();
            assert_eq!(word(&report), comes_to, "the limit went from {before} to {after} while the start waited: {report:?}");
        }
    }

    /// The task files of the world's first task, as the library would keep
    /// them: for the task list's own marks.
    struct OneTaskFile(Kept<String>);

    impl crate::native::tasks::Files for OneTaskFile {
        fn list<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<Vec<String>>> {
            Box::pin(async { Ok(vec!["tasks/001.md".to_string()]) })
        }
        fn read<'a>(&'a self, _: &'a str, rel: &'a str) -> BoxFuture<'a, Result<Option<String>>> {
            Box::pin(async move { Ok((rel == "tasks/001.md").then(|| self.0.lock().unwrap().clone())) })
        }
        fn write<'a>(&'a self, _: &'a str, _: &'a str, content: &'a str, _: crate::native::library::Seen<'a>, _: crate::native::library::Writer) -> BoxFuture<'a, Result<String>> {
            Box::pin(async move {
                *self.0.lock().unwrap() = content.to_string();
                Ok("written".to_string())
            })
        }
    }

    /// A start reads the task's status before it waits for its turn in the
    /// project. A task put back to an idea while it waits (the mark found no
    /// run that has not ended: none was reserved yet) is not started from
    /// that stale read: the status is read again in the change that reserves
    /// the run, and no run is left unended under an idea. Once the run is
    /// reserved, the mark is the one refused. Either order, never both.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_task_put_back_to_an_idea_while_its_start_waits_is_not_started_and_a_reserved_run_keeps_it_from_going_back() {
        use crate::native::tasks::Tasks;
        let w = World::new().await;
        let file = "---\ntask: 1\ntitle: Task 1\n---\n\n## Brief\n\nbrief\n";
        let tasks = Tasks::new(w.db.clone(), Arc::new(OneTaskFile(Kept::new(file.to_string()))));
        let runs = || async { sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM runs").fetch_one(w.db.pool()).await.unwrap() };

        // The mark comes while the start waits for its turn: the start is refused, and nothing is reserved or launched.
        let turn = w.runner.one_activation_in("pilot").await;
        let starting = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move { runner.start(task, "brief", Actor::User).await.unwrap() }
        });
        w.waits_for_its_turn().await;
        assert_eq!(tasks.set_status(w.task, "idea", Actor::User).await.unwrap().status, "idea");
        drop(turn);
        let report = tokio::time::timeout(Duration::from_secs(20), starting).await.expect("the start never ended").unwrap();
        assert_eq!((word(&report), report.run), ((State::Failed, "not_agreed"), None), "{report:?}");
        assert_eq!((runs().await, w.fake.commands()), (0, Vec::<String>::new()), "a run was reserved, or a session launched, for an idea");
        assert_eq!(w.ops().await, ["start user failed not_agreed"]);
        assert_eq!(w.one::<String>("SELECT status FROM tasks").await, "idea");

        // The other order: the run is reserved, and the launch is held before the session is taken
        // and the status written. The mark comes in that gap, while the task is still `agreed`, and is
        // refused with nothing changed; the start then goes on.
        assert_eq!(tasks.set_status(w.task, "agreed", Actor::User).await.unwrap().status, "agreed");
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.fake.gate.lock().unwrap() = Some(gate.clone());
        let starting = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move { runner.start(task, "brief", Actor::User).await.unwrap() }
        });
        let limit = Instant::now() + Duration::from_secs(20);
        while runs().await == 0 {
            assert!(Instant::now() < limit, "the start never reserved its run");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let row = || async { sqlx::query_as::<_, (String, Option<String>, Option<String>)>("SELECT status, status_by, status_at FROM tasks WHERE id = ?").bind(w.task).fetch_one(w.db.pool()).await.unwrap() };
        let before = row().await;
        assert_eq!(before.0, "agreed", "the start went past its launch");
        assert!(tasks.set_status(w.task, "idea", Actor::Driver).await.is_err(), "a task whose run was reserved went back to an idea");
        assert_eq!((row().await, w.one::<Option<String>>("SELECT ended_at FROM runs").await), (before, None));
        gate.add_permits(1);
        let report = tokio::time::timeout(Duration::from_secs(20), starting).await.expect("the start never ended").unwrap();
        assert_eq!(word(&report), (State::Succeeded, "started"), "{report:?}");
        assert_eq!((runs().await, w.one::<String>("SELECT status FROM tasks").await), (1, "running".to_string()));
    }

    /// A session is started in a worktree of its run's own, which Claude
    /// Code makes. That the worktree is the run's own is written down from
    /// one thing only: the list showing the run's session exactly there. Not
    /// from where the session was told to start; not for a session the list
    /// shows in the checkout, in another worktree, or behind a link. And once
    /// written, it stays.
    #[tokio::test]
    async fn a_runs_own_worktree_is_written_down_only_when_the_list_shows_its_session_there() {
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::Own));
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        let name: String = w.one("SELECT name_tag FROM runs WHERE id = 1").await;
        let own = w.checkout().join(".claude/worktrees").join(&name);
        assert_eq!(w.one::<Option<String>>("SELECT own_worktree FROM runs WHERE id = 1").await.as_deref(), own.to_str());
        // Where the session is shown later does not take it back, and a second start's look at the list writes nothing over it.
        w.fake.show(SESSIONS[0], None, Shown::Working, &w.checkout().join(".claude/worktrees/another"));
        let second = w.new_task(2, "agreed").await;
        assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        assert_eq!(w.one::<Option<String>>("SELECT own_worktree FROM runs WHERE id = 1").await.as_deref(), own.to_str());
        // The second was listed in the checkout itself (a Claude Code that made no worktree): nothing is written for it.
        assert_eq!(w.one::<Option<String>>("SELECT own_worktree FROM runs WHERE id = 2").await, None);

        for elsewhere in [Place::Another, Place::OwnThroughALink, Place::WhereALinkLeads] {
            let w = World::new().await;
            w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(elsewhere));
            assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"), "{elsewhere:?}");
            assert_eq!(w.one::<Option<String>>("SELECT own_worktree FROM runs WHERE id = 1").await, None, "{elsewhere:?}: a worktree was written down as the run's own");
        }
    }

    /// Tasks start side by side: a session that is in a worktree of its own
    /// from its start keeps nobody out of the checkout.
    #[tokio::test]
    async fn a_second_task_starts_beside_one_that_began_in_a_worktree_of_its_own() {
        let w = World::new().await;
        let (second, third) = (w.new_task(2, "agreed").await, w.new_task(3, "agreed").await);
        for task in [w.task, second, third] {
            w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::Own));
            let report = w.runner.start(task, "brief", Actor::User).await.unwrap();
            assert_eq!(word(&report), (State::Succeeded, "started"), "task {task}: {report:?}");
        }
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM runs WHERE own_worktree IS NOT NULL AND ended_at IS NULL").await, 3);
        assert_eq!(w.one::<i64>("SELECT COUNT(DISTINCT own_worktree) FROM runs").await, 3, "two runs were given one worktree");
    }

    /// Claude Code's list names the checkout for a session it has only just
    /// started, and the session's own worktree a moment later (measured on
    /// 2.1.328: about 0.4 seconds later). A start keeps the project's turn
    /// until the list shows its session in its own worktree, and writes that
    /// down itself. So whatever is set going next in the project finds the
    /// session where it is: a second task starts right behind the first.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_start_keeps_the_projects_turn_until_its_session_shows_in_its_own_worktree() {
        let w = World::placing(Duration::from_secs(20)).await;
        let second = w.new_task(2, "agreed").await;
        for _ in 0..2 {
            w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::OwnAfterTwoLooks));
        }
        let one = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move { runner.start(task, "brief", Actor::User).await.unwrap() }
        });
        // The first start is under way; the second waits for its turn in the project.
        while w.fake.commands().is_empty() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let two = tokio::spawn({
            let runner = w.runner.clone();
            async move { runner.start(second, "brief", Actor::User).await.unwrap() }
        });
        let in_time = |handle| tokio::time::timeout(Duration::from_secs(20), handle);
        let (first, next) = (in_time(one).await.expect("the first start never ended").unwrap(), in_time(two).await.expect("the second start never ended").unwrap());
        assert_eq!((word(&first), word(&next)), ((State::Succeeded, "started"), (State::Succeeded, "started")), "{first:?} {next:?}");
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM runs WHERE own_worktree IS NOT NULL").await, 2, "a start came back before its session's own worktree was written down");

        // The time for it is bounded. A session the list never shows in its own worktree is started
        // all the same; it counts as being where the list shows it, and keeps the next one out.
        let w = World::placing(Duration::from_millis(150)).await;
        let second = w.new_task(2, "agreed").await;
        let began = Instant::now();
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        assert!(began.elapsed() >= Duration::from_millis(150) && began.elapsed() < Duration::from_secs(10), "{:?}", began.elapsed());
        assert_eq!(w.one::<Option<String>>("SELECT own_worktree FROM runs WHERE id = 1").await, None);
        assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Failed, "checkout_in_use"));
    }

    #[tokio::test]
    async fn a_placement_write_failure_preserves_the_recorded_start() {
        let w = World::placing(Duration::from_secs(5)).await;
        w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::OwnAfterTwoLooks));
        sqlx::query("CREATE TRIGGER fail_placement BEFORE UPDATE OF own_worktree ON runs BEGIN SELECT RAISE(FAIL, 'placement write failed'); END")
            .execute(w.db.pool()).await.unwrap();
        let report = w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "started"));
        assert!(report.text.contains("placement write failed"), "{}", report.text);
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM runs WHERE claude_session_id IS NOT NULL AND ended_at IS NULL").await, 1);
    }

    /// Claude Code's list names the checkout for a session that has no
    /// process, also for one that was started in a worktree of its own and
    /// whose worktree is still there (measured on 2.1.328). A run that has a
    /// worktree of its own on record is taken to be there, whatever folder
    /// the list names for it: its wake is not held to the checkout.
    #[tokio::test]
    async fn a_run_with_a_worktree_of_its_own_is_not_held_to_the_checkout_the_list_names_for_it() {
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        // A is started in its own worktree and stops: the list names the checkout for it now.
        w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::Own));
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        // B is started, and works in the checkout itself.
        assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        // A message for A wakes it: it has its own place, whoever is in the checkout.
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");

        // A run with no worktree of its own on record is held to what the list names, as before.
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "checkout_in_use"), "{report:?}");
    }

    #[tokio::test]
    async fn recorded_placement_only_supplements_a_stopped_or_starting_row() {
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::Own));
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        let mut run = w.runner.live_run(w.task).await.unwrap().unwrap();
        let checkout = w.checkout();
        let elsewhere = own_worktree(&checkout, &run.name);
        let own = run.own_worktree.clone();
        for recorded in [false, true] {
            run.own_worktree = if recorded { own.clone() } else { None };
            for place in [None, Some(&checkout), Some(&elsewhere)] {
                for how in [Shown::Working, Shown::JustSetGoing, Shown::NoProcess] {
                    w.fake.show(SESSIONS[0], None, how, place.unwrap_or(&checkout));
                    let mut listed = registry::read(&w.fake.agents(None).await).unwrap();
                    if place.is_none() {
                        listed.rows[0].cwd = None;
                    }
                    let sight = registry::sight(Some(&listed), SESSIONS[0]);
                    let expected = place == Some(&elsewhere) || recorded && match how {
                        Shown::NoProcess => true,
                        Shown::JustSetGoing => place.is_some(),
                        _ => false,
                    };
                    assert_eq!(in_a_place_of_its_own(&Lists::of_the_default(listed), &run, &sight, &checkout), expected, "{how:?} {place:?} {recorded}");
                }
            }
        }
    }

    #[tokio::test]
    async fn an_ambiguous_registry_keeps_the_shared_checkout_reserved() {
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::Own));
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        {
            let mut rows = w.fake.rows.lock().unwrap();
            let duplicate = rows[0].clone();
            rows.push(duplicate);
        }
        assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Failed, "checkout_in_use"));
        for how in [Shown::JustSetGoing, Shown::NoProcess, Shown::Absent] {
            w.fake.show(SESSIONS[0], None, how, &w.checkout());
            w.fake.rows.lock().unwrap().retain(|row| row["sessionId"].is_string());
            w.fake.rows.lock().unwrap().push(json!({"kind": "background"}));
            assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Failed, "checkout_in_use"), "{how:?}");
        }
    }

    /// A session can leave the worktree that was made for it. One that the
    /// list shows at work in the checkout itself is in the checkout,
    /// whatever worktree is on record for its run: the next task is kept
    /// out, as for any session there.
    #[tokio::test]
    async fn a_session_at_work_in_the_checkout_is_there_whatever_worktree_was_made_for_it() {
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::Own));
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        assert!(w.one::<Option<String>>("SELECT own_worktree FROM runs WHERE id = 1").await.is_some());
        for at_work in [Shown::Working, Shown::Idle, Shown::Waiting] {
            w.fake.show(SESSIONS[0], None, at_work, &w.checkout());
            let report = w.runner.start(second, "brief", Actor::User).await.unwrap();
            assert_eq!(word(&report), (State::Failed, "checkout_in_use"), "{at_work:?}: {report:?}");
        }
        // With no process the list names the checkout for it anyway, and says nothing by that.
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
    }

    /// Whatever is already at the place of a run's own worktree is not the
    /// run's: nothing is started there, and the run that was reserved is
    /// over. Not being able to tell what is there is the same.
    #[tokio::test]
    async fn a_start_is_refused_when_something_is_in_the_way_of_the_runs_own_worktree() {
        let w = World::new().await;
        // The checkout is there once a first task was started.
        w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::Own));
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        // Where Claude Code keeps its worktrees is now a file: what is at the next run's place cannot be told.
        let worktrees = w.checkout().join(".claude/worktrees");
        std::fs::rename(&worktrees, w.checkout().join(".claude/kept")).unwrap();
        std::fs::write(&worktrees, "not a folder").unwrap();
        let second = w.new_task(2, "agreed").await;
        let report = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "worktree_in_the_way"), "{report:?}");
        assert!(report.text.contains(".claude/worktrees/bhq-pilot-t2-r1-"), "{}", report.text);
        assert_eq!(w.fake.commands().len(), 1, "a session was started with something in the way of its worktree");
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM runs WHERE task_id = 2 AND ended_at IS NULL").await, 0, "the run that was reserved was not ended");
        assert_eq!(w.one::<String>("SELECT status FROM tasks WHERE id = 2").await, "agreed");
        // With the way free the task is started, as another run.
        std::fs::remove_file(&worktrees).unwrap();
        w.fake.launches.lock().unwrap().push_back(Launch::RunsInAWorktree(Place::Own));
        let report = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "started"), "{report:?}");
        assert!(w.one::<String>("SELECT own_worktree FROM runs WHERE task_id = 2 AND ended_at IS NULL").await.contains("bhq-pilot-t2-r2-"));
    }

    /// What is in the way of a worktree that is to be made: anything at its
    /// place, a link that leads nowhere included, and a place that cannot be
    /// looked at. Only a place with nothing at it is free.
    #[test]
    fn anything_at_the_place_of_a_worktree_is_in_its_way() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(".claude/worktrees").join(name);
        // Nothing is there, and the folders above it are not there either.
        assert_eq!(in_the_way(&at("free")), None);
        std::fs::create_dir_all(at("a-folder")).unwrap();
        std::fs::write(at("a-file"), "x").unwrap();
        std::os::unix::fs::symlink(at("a-folder"), at("a-link")).unwrap();
        std::os::unix::fs::symlink(at("nowhere"), at("a-link-to-nothing")).unwrap();
        assert_eq!(in_the_way(&at("free")), None);
        for (name, what) in [("a-folder", "a folder"), ("a-file", "a file"), ("a-link", "a link"), ("a-link-to-nothing", "a link")] {
            let said = in_the_way(&at(name)).unwrap_or_else(|| panic!("{name} was not in the way"));
            assert!(said.contains(what) && said.contains(name), "{name}: {said}");
        }
        // Under a file nothing can be looked at.
        let said = in_the_way(&at("a-file").join("below")).expect("a place that cannot be looked at was taken to be free");
        assert!(said.contains("cannot be told"), "{said}");
    }

    #[tokio::test]
    async fn a_start_waits_while_another_task_still_sits_in_the_checkout_itself() {
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        // The first session is alive and has not moved to a worktree of its own.
        let report = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "checkout_in_use"), "{report:?}");
        assert!(report.text.contains("task 1"), "{}", report.text);
        assert_eq!(w.fake.commands().len(), 1);
        // Moved to its own worktree: the checkout is free.
        w.show(SESSIONS[0], Shown::Working);
        assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));

        // A start whose outcome is unknown may be sitting there too.
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        w.fake.launches.lock().unwrap().push_back(Launch::IsLostAndNothingRuns);
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Failed, "checkout_in_use"));
    }

    #[tokio::test]
    async fn local_main_tasks_start_at_committed_main_and_keep_their_origin_unpublished() {
        let w = World::new().await;
        let user = w.path("user");
        let remote = w.path("remote.git");
        let published = git(&remote, &["rev-parse", "refs/heads/main"]);
        git(&user, &["commit", "--allow-empty", "-qm", "local main only"]);
        let main = git(&user, &["rev-parse", "refs/heads/main"]);
        git(&user, &["checkout", "-qb", "other"]);
        git(&user, &["commit", "--allow-empty", "-qm", "other branch"]);
        std::fs::write(user.join("uncommitted"), "stay here").unwrap();
        git(&user, &["config", "--local", "bothq.taskBase", "local-main"]);
        let report = w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded,"started"), "{report:?}");
        assert_eq!(w.one::<String>("SELECT base_commit FROM runs").await, main);
        assert_eq!(git(&w.checkout(), &["rev-parse","HEAD"]), main);
        let settings = w.one::<String>("SELECT launch_settings_path FROM runs").await;
        let settings: Value = serde_json::from_slice(&std::fs::read(settings).unwrap()).unwrap();
        assert_eq!(settings["worktree"]["baseRef"], "head");
        assert!(w.fake.commands().iter().any(|command| command.contains("Do not push")));
        assert!(!w.checkout().join("uncommitted").exists());
        assert_eq!(git(&user,&["branch","--show-current"]), "other");
        let attempted = std::process::Command::new("git").current_dir(w.checkout())
            .args(["push","origin","HEAD:refs/heads/fixture-task"]).output().unwrap();
        assert!(!attempted.status.success());
        assert_eq!(git(&remote,&["rev-parse","refs/heads/main"]),published);
        assert!(git(&remote,&["for-each-ref","refs/heads/fixture-task"]).is_empty());
    }

    #[tokio::test]
    async fn a_start_waits_for_a_checkout_that_is_clean_and_current_and_records_what_it_branched_from() {
        let w = World::new().await;
        // Somebody's uncommitted change to a tracked file in the native checkout.
        std::fs::write(w.checkout().join("README.md"), "changed here\n").unwrap();
        let report = w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "checkout_not_current"), "{report:?}");
        assert!(report.text.contains("uncommitted"), "{}", report.text);
        assert_eq!((w.fake.commands().len(), w.one::<i64>("SELECT COUNT(*) FROM runs").await), (0, 0));
        assert_eq!(std::fs::read_to_string(w.checkout().join("README.md")).unwrap(), "changed here\n", "the change was thrown away");
        git(&w.checkout(), &["checkout", "-q", "--", "README.md"]);

        // The remote has moved on: the checkout is brought forward, and the run records the commit it has.
        std::fs::write(w.path("seed/two.txt"), "two\n").unwrap();
        git(&w.path("seed"), &["add", "."]);
        git(&w.path("seed"), &["commit", "-q", "-m", "two"]);
        git(&w.path("seed"), &["push", "-q", "origin", "main"]);
        let newest = git(&w.path("seed"), &["rev-parse", "HEAD"]);
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        assert_eq!(w.one::<Option<String>>("SELECT base_commit FROM runs").await, Some(newest.clone()));
        assert_eq!(git(&w.checkout(), &["rev-parse", "HEAD"]), newest);

        // The user's local settings for the project come along; a broken file stops the start.
        let w = World::new().await;
        std::fs::create_dir_all(w.path("user/.claude")).unwrap();
        std::fs::write(w.path("user/.claude/settings.local.json"), "{ not json").unwrap();
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Failed, "local_settings_broken"));
        std::fs::write(w.path("user/.claude/settings.local.json"), r#"{"enabledPlugins": {"a@b": true}}"#).unwrap();
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        let written: Value = serde_json::from_str(&std::fs::read_to_string(w.path("data/native/runs/1/settings.json")).unwrap()).unwrap();
        assert_eq!(written["enabledPlugins"]["a@b"], true);
    }

    /// A world whose first task has been started, with its session in a worktree of its own.
    async fn started() -> World {
        let w = World::new().await;
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.show(SESSIONS[0], Shown::Working);
        w.fake.calls.lock().unwrap().clear();
        w.fake.seen.lock().unwrap().clear();
        w
    }

    #[tokio::test]
    async fn only_the_user_stops_removes_or_delivers_now() {
        let w = started().await;
        for report in [
            w.runner.stop(w.task, Actor::Driver).await.unwrap(),
            w.runner.remove(w.task, Actor::Driver, None).await.unwrap(),
            w.runner.remove(w.task, Actor::Driver, Some("abc1234@a-task")).await.unwrap(),
            w.runner.deliver_now(w.task, Actor::Driver).await.unwrap(),
        ] {
            assert_eq!(word(&report), (State::Failed, "users_only"), "{report:?}");
        }
        assert_eq!(w.fake.calls(), [] as [String; 0], "a refused request reached Claude Code");
        // What the Driver asked for is on record.
        assert_eq!(w.ops().await[1..], ["stop driver failed users_only", "remove driver failed users_only", "remove driver failed users_only", "deliver_now driver failed users_only"]);
        // The Driver may send a follow-up. A hold is yours: it is how a session you stopped stays stopped.
        let (tag, _) = w.runner.follow_up(w.task, "Also update the README.", Actor::Driver).await.unwrap();
        assert!(is_tag(&tag));
        assert!(w.runner.hold(w.task, true, Actor::Driver).await.is_err());
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 0);
        w.runner.hold(w.task, true, Actor::User).await.unwrap();
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 1);
        assert!(w.runner.hold(w.task, false, Actor::Driver).await.is_err());
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 1, "the Driver took a hold off");
    }

    /// A classic session's controller asks what is the user's alone to ask,
    /// and is written down as a Driver: never as the user.
    #[tokio::test]
    async fn a_controller_asks_what_only_the_user_may_and_is_written_down_as_a_driver() {
        let w = started().await;
        w.runner.hold(w.task, true, Actor::Controller).await.unwrap();
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 1);
        w.runner.hold(w.task, false, Actor::Controller).await.unwrap();
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 0);
        let (tag, _) = w.runner.follow_up(w.task, "Also update the README.", Actor::Controller).await.unwrap();
        assert_eq!(w.one::<String>("SELECT from_actor FROM follow_ups").await, "driver", "a controller's message was written down as another's");
        assert!(w.runner.cancel(&tag, Actor::Driver).await.is_err(), "the project's Driver dropped a message");
        assert!(w.runner.cancel(&tag, Actor::Controller).await.unwrap(), "a controller could not drop a waiting message");
        for report in [w.runner.deliver_now(w.task, Actor::Controller).await.unwrap(), w.runner.stop(w.task, Actor::Controller).await.unwrap()] {
            assert_ne!(report.code, "users_only", "{report:?}");
        }
        let ops = w.ops().await;
        assert!(ops[1..].iter().all(|op| op.contains(" driver ") && !op.contains("users_only")) && ops.len() == 3, "{ops:?}");
    }

    #[tokio::test]
    async fn a_follow_up_for_a_session_that_is_alive_waits_for_its_turn_end() {
        let w = started().await;
        for how in [Shown::Working, Shown::Idle, Shown::Waiting] {
            w.show(SESSIONS[0], how);
            let (tag, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
            assert!(is_tag(&tag));
            assert_eq!(word(&report), (State::Nothing, "waits_for_the_turn_end"), "{how:?}: {report:?}");
        }
        assert_eq!(w.states().await, ["queued 0", "queued 0", "queued 0"]);
        assert_eq!(w.fake.commands(), [] as [String; 0], "a session that is alive was woken");
        assert_eq!(w.ops().await.len(), 1, "a follow-up that only waits is not an operation");
        // A follow-up needs a session to go to.
        let other = w.new_task(2, "agreed").await;
        assert!(w.runner.follow_up(other, "too early", Actor::User).await.is_err());
        assert!(w.runner.follow_up(w.task, "  ", Actor::User).await.is_err());
    }

    #[tokio::test]
    async fn a_follow_up_for_a_session_with_no_process_wakes_it_with_the_claim_made_first() {
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        let (tag, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::Driver).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");

        // One wake, of the run's own session, in the checkout, and its prompt is the marked text the hook would have printed.
        let commands = w.fake.commands();
        assert_eq!(commands, [format!("resume {} in {}: [follow-up {tag} from the Driver] Also update the README.", SESSIONS[0], w.checkout().display())]);
        // When the wake was made, the message was already claimed for that route and the operation written down.
        let seen = w.fake.seen.lock().unwrap().clone();
        assert_eq!((&seen[0].0, &seen[0].1), (&vec!["start succeeded".to_string(), "resume running".to_string()], &vec!["claimed resume".to_string()]));
        // A wake is not a receipt: the message stays claimed until Claude Code's record shows it.
        assert_eq!(w.states().await, ["claimed 1"]);
        assert_eq!(w.ops().await[1], "resume driver succeeded woke");

        // The run's settings file was written again for the wake, by the app as it is now: here, one
        // whose program has moved since the start.
        let moved = Places { native_dir: w.path("data/native"), exe: PathBuf::from("/Applications/bot-hq 2/bot-hq"), socket: w.path("data/native/hook.sock") };
        let later = Runner::new(w.db.clone(), w.fake.clone(), w.checkouts(), w.queue.clone(), moved);
        w.show(SESSIONS[0], Shown::NoProcess);
        w.long_ago().await; // the first wake was long ago, by the later app's clock
        let (_, report) = later.follow_up(w.task, "And the changelog.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");
        let written: Value = serde_json::from_str(&std::fs::read_to_string(w.path("data/native/runs/1/settings.json")).unwrap()).unwrap();
        let hook = written["hooks"]["Stop"][0]["hooks"][0]["command"].as_str().unwrap();
        assert!(hook.starts_with("'/Applications/bot-hq 2/bot-hq' native-hook turn-end ") && hook.ends_with(" --run 1"), "{hook}");
        assert_eq!(written["hooks"]["Stop"].as_array().unwrap().len(), 1, "the hook was added a second time");

        // The user's local settings file is broken now: the session is not woken with the old file.
        w.show(SESSIONS[0], Shown::NoProcess);
        std::fs::create_dir_all(w.path("user/.claude")).unwrap();
        std::fs::write(w.path("user/.claude/settings.local.json"), "{ not json").unwrap();
        let (_, report) = w.runner.follow_up(w.task, "And the licence.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "local_settings_broken"), "{report:?}");
        assert_eq!((w.fake.commands().len(), w.states().await.last().cloned()), (2, Some("queued 0".to_string())));
        std::fs::remove_file(w.path("user/.claude/settings.local.json")).unwrap();
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));

        // One message per wake: a second one waits for the turn's end, like any other.
        let (_, report) = w.runner.follow_up(w.task, "And the tests.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "waits_for_the_turn_end"));
        assert_eq!(w.fake.commands().len(), 3);
    }

    #[tokio::test]
    async fn nothing_is_woken_unless_the_list_shows_exactly_no_process() {
        let w = started().await;
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(report.state, State::Nothing);

        // Not listed at all.
        w.show(SESSIONS[0], Shown::Absent);
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "session_gone"));
        // The list cannot be read.
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.unreadable.store(true, Ordering::SeqCst);
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "registry_unreadable"));
        w.fake.unreadable.store(false, Ordering::SeqCst);
        // The stopped row beside an entry that could be about any session: which is its own is in doubt.
        w.fake.rows.lock().unwrap().push(json!({}));
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "row_in_doubt"));
        w.fake.rows.lock().unwrap().retain(|row| row.get("sessionId").is_some());
        // A row without a process that is not the stopped row as recorded (an interactive session's): unclear.
        w.fake.rows.lock().unwrap()[0]["kind"] = json!("interactive");
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "row_unclear"));
        assert_eq!((w.fake.commands(), w.states().await), (vec![], vec!["queued 0".to_string()]), "something was woken or claimed");

        // On hold, or open in a task view: not even looked up.
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.calls.lock().unwrap().clear();
        w.runner.hold(w.task, true, Actor::User).await.unwrap();
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "held"));
        w.runner.hold(w.task, false, Actor::User).await.unwrap();
        w.queue.set_attached(1, true).await.unwrap();
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "open_in_a_view"));
        assert_eq!(w.fake.calls(), [] as [String; 0]);
        // And with nothing waiting there is nothing to look up either.
        w.queue.set_attached(1, false).await.unwrap();
        let tag = w.queue.for_run(1).await.unwrap()[0].tag.clone();
        assert!(w.queue.cancel(&tag).await.unwrap());
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "nothing_waiting"));
        assert_eq!(w.fake.calls(), [] as [String; 0]);
    }

    impl World {
        /// The task's session is listed as Claude Code 2.1.330 lists one whose worker sat idle at its
        /// prompt and was retired: its own row, `blocked`, with no process id and no status.
        fn show_retired(&self, session: &str) {
            let mut rows = self.fake.rows.lock().unwrap();
            let name = rows.iter().find(|row| row["sessionId"] == session).and_then(|row| row["name"].as_str().map(str::to_string));
            rows.retain(|row| row["sessionId"] != session);
            let cwd = self.checkout().join(".claude/worktrees/a-task");
            let mut row = json!({"id": short(session), "sessionId": session, "kind": "background", "cwd": cwd.display().to_string(), "state": "blocked", "startedAt": 1});
            if let Some(name) = name {
                row["name"] = json!(name);
            }
            rows.push(row);
        }

        /// The task's session is listed with a row that says neither "alive" nor "stopped", and is
        /// not the one a retirement leaves: no process id, and a state nobody recorded.
        fn show_unsaid(&self, session: &str) {
            self.show_retired(session);
            for row in self.fake.rows.lock().unwrap().iter_mut().filter(|row| row["sessionId"] == session) {
                row["state"] = json!("suspended");
            }
        }
    }

    /// The unknown-only branch, in the runner. A message for a session whose
    /// row says neither "alive" nor "stopped" is kept, and why it waits
    /// names what is missing; Deliver now, Stop and opening its terminal are
    /// refused on that same evidence, in the same words, and nothing is
    /// stopped, claimed or opened. A list that cannot be read is said as
    /// that, and nothing more.
    #[tokio::test]
    async fn a_message_for_a_session_whose_row_does_not_say_is_kept_with_what_is_missing() {
        let w = started().await;
        w.show_unsaid(SESSIONS[0]);
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "row_unclear"), "{report:?}");
        assert_eq!(
            report.text,
            "Claude Code's list shows this session's row with no process id, and not as the stopped row bot-hq wakes a session from: its state is `suspended`, not `done` or `stopped`, \
             so whether the session has a process cannot be told. The message is kept: it goes at the session's next turn end, if the session is alive and has one, \
             or with a wake once the list shows it stopped. bot-hq does not wake or stop the session by itself on this evidence, and refuses Deliver now, Stop and a new terminal"
        );
        assert_eq!(w.one::<String>("SELECT waits_because FROM runs WHERE id = 1").await, format!("row_unclear: {}", report.text));

        let delivered = w.runner.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&delivered), (State::Failed, "row_unclear"), "{delivered:?}");
        assert!(delivered.text.starts_with("Claude Code's list shows this session's row with no process id"), "{}", delivered.text);
        assert!(
            delivered.text.ends_with(
                "Nothing was stopped. The message is kept: it goes at the session's next turn end, if the session is alive and has one, or with a wake once the list shows it stopped"
            ),
            "{}",
            delivered.text
        );
        let ops_before = w.ops().await;
        let opened = refusal(w.open(w.task).await);
        assert_eq!(word(&opened), (State::Nothing, "row_unclear"), "{opened:?}");
        assert!(
            opened.text.ends_with(
                "so whether the session has a process cannot be told; its terminal is not opened on a guess. It can be asked for again once the list shows the session alive or stopped \
                 (opening a stopped session wakes it, within the limits any wake keeps to)"
            ),
            "{}",
            opened.text
        );
        // Refused before anything of an opening was written down: no attach, no view.
        assert_eq!((w.ops().await, w.attached().await), (ops_before, 0));
        assert_eq!((w.fake.commands(), w.states().await), (vec![], vec!["queued 0".to_string()]), "something was stopped, woken, opened or claimed");

        // The list cannot be read at all: said as that, with a removal refused too.
        w.fake.unreadable.store(true, Ordering::SeqCst);
        let report = w.runner.pump(w.task).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "registry_unreadable"));
        assert!(report.text.starts_with("Claude Code's list of sessions could not be read, so whether the session has a process cannot be told. The message is kept"), "{}", report.text);
        assert!(report.text.ends_with("and refuses Deliver now, Stop, a new terminal and a removal"), "{}", report.text);
        // A removal is refused too, until the list can be read.
        let removed = w.runner.remove(w.task, Actor::User, None).await.unwrap();
        assert_eq!(word(&removed), (State::Failed, "registry_unreadable"), "{removed:?}");
        assert!(removed.text.ends_with("A removal can be asked for again once Claude Code's list can be read"), "{}", removed.text);
        w.fake.unreadable.store(false, Ordering::SeqCst);

        // Stop is refused on the row too (its hold is put on all the same, as for any stop), with when it comes back.
        let stopped = w.runner.stop(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&stopped), (State::Failed, "row_unclear"), "{stopped:?}");
        assert!(stopped.text.contains("it is not stopped on a guess. Stop can be asked for again once the list shows the session alive or stopped"), "{}", stopped.text);
        assert_eq!((w.fake.commands(), w.states().await), (vec![], vec!["queued 0".to_string()]));
    }

    /// How the list shows the task's session, for each kind of evidence a
    /// run's sight can record.
    #[derive(Debug, Clone, Copy)]
    enum Evidence {
        Alive(Shown),
        NoProcess,
        Gone,
        /// Its own row, read, that is neither alive nor stopped, nor what a retirement leaves.
        Unclear,
        /// Its own row as Claude Code's service leaves it of a worker it retired.
        Retired,
        /// Its own row with a process id and a status nobody recorded.
        UnclearWithAProcess,
        /// The stopped row beside an entry that names no session.
        InDoubt,
        /// The retired worker's row without its short id.
        WithoutItsShortId,
        /// The row with a process id and a status nobody recorded, beside an entry that names no session.
        UnclearBesideAnUnreadableEntry,
        /// The retired worker's row, beside another session's row with the same short id.
        UnclearWithASharedShortId,
        Unread,
        /// Seen idle, beside an entry that names no session.
        IdleBesideAnEntryThatNamesNoSession,
        /// Seen working, beside another session's entry that cannot be read as a row.
        WorkingBesideAnotherUnreadableEntry,
        /// Seen waiting, beside another session's row with the same short id.
        WaitingWithASharedShortId,
        /// Seen idle, under a short id other than the one the run recorded.
        IdleUnderAnotherShortId,
        /// Seen idle, with another session's name holding its short id.
        IdleWithItsShortIdInAName,
        /// Seen with no process, beside another session's entry that cannot be read as a row.
        NoProcessBesideAnotherUnreadableEntry,
        /// Seen with no process, beside another session's row with the same short id.
        NoProcessWithASharedShortId,
        /// Seen with no process, with another session's name holding its short id.
        NoProcessWithItsShortIdInAName,
        /// The retired worker's row, under a short id other than the one the run recorded.
        UnclearUnderAnotherShortId,
    }

    impl Evidence {
        /// The sight, the reason's word, and the word of what puts the short id in doubt, that
        /// the list's judgment gives this evidence: so that no two kinds of it are the same one
        /// by accident.
        fn judged(self) -> (&'static str, Option<&'static str>, Option<&'static str>) {
            const SHORT_ID: Option<&str> = Some("short_id_in_doubt");
            const ATTACH: Option<&str> = Some("attach_in_doubt");
            match self {
                Evidence::Alive(Shown::Working) => ("working", None, None),
                Evidence::Alive(Shown::Idle) => ("idle", None, None),
                Evidence::Alive(_) => ("waiting", None, None),
                Evidence::NoProcess => ("no_process", None, None),
                Evidence::Gone => ("gone", None, None),
                Evidence::Unclear | Evidence::UnclearWithAProcess => ("unknown", Some("row_unclear"), None),
                Evidence::Retired => ("unknown", Some("session_retired"), None),
                Evidence::InDoubt | Evidence::WithoutItsShortId | Evidence::UnclearBesideAnUnreadableEntry | Evidence::UnclearWithASharedShortId => ("unknown", Some("row_in_doubt"), None),
                Evidence::Unread => ("unknown", Some("registry_unreadable"), None),
                Evidence::IdleBesideAnEntryThatNamesNoSession | Evidence::IdleUnderAnotherShortId => ("idle", None, SHORT_ID),
                Evidence::WorkingBesideAnotherUnreadableEntry => ("working", None, SHORT_ID),
                Evidence::WaitingWithASharedShortId => ("waiting", None, SHORT_ID),
                Evidence::IdleWithItsShortIdInAName => ("idle", None, ATTACH),
                Evidence::NoProcessBesideAnotherUnreadableEntry | Evidence::NoProcessWithASharedShortId => ("no_process", None, SHORT_ID),
                Evidence::NoProcessWithItsShortIdInAName => ("no_process", None, ATTACH),
                Evidence::UnclearUnderAnotherShortId => ("unknown", Some("session_retired"), SHORT_ID),
            }
        }

        /// Whether the run is to have recorded a short id other than its session's.
        fn under_another_short_id(self) -> bool {
            matches!(self, Evidence::IdleUnderAnotherShortId | Evidence::UnclearUnderAnotherShortId)
        }
    }

    impl World {
        fn shows(&self, evidence: Evidence) {
            match evidence {
                Evidence::Alive(how) => self.show(SESSIONS[0], how),
                Evidence::NoProcess => self.show(SESSIONS[0], Shown::NoProcess),
                Evidence::Gone => self.show(SESSIONS[0], Shown::Absent),
                Evidence::Unclear => self.show_unsaid(SESSIONS[0]),
                Evidence::Retired => self.show_retired(SESSIONS[0]),
                Evidence::UnclearWithAProcess | Evidence::UnclearBesideAnUnreadableEntry => {
                    self.show(SESSIONS[0], Shown::Working);
                    let mut rows = self.fake.rows.lock().unwrap();
                    for row in rows.iter_mut().filter(|row| row["sessionId"] == SESSIONS[0]) {
                        row["status"] = json!("compacting");
                    }
                    if matches!(evidence, Evidence::UnclearBesideAnUnreadableEntry) {
                        rows.push(json!({}));
                    }
                }
                Evidence::InDoubt => {
                    self.show(SESSIONS[0], Shown::NoProcess);
                    self.fake.rows.lock().unwrap().push(json!({}));
                }
                Evidence::WithoutItsShortId => {
                    self.show_retired(SESSIONS[0]);
                    for row in self.fake.rows.lock().unwrap().iter_mut().filter(|row| row["sessionId"] == SESSIONS[0]) {
                        row.as_object_mut().unwrap().remove("id");
                    }
                }
                Evidence::UnclearWithASharedShortId => {
                    self.show_retired(SESSIONS[0]);
                    let twin = "2db186c2-0000-4000-8000-000000000000";
                    self.fake.show(twin, None, Shown::Working, &self.checkout());
                }
                Evidence::Unread => self.fake.unreadable.store(true, Ordering::SeqCst),
                Evidence::IdleBesideAnEntryThatNamesNoSession => {
                    self.show(SESSIONS[0], Shown::Idle);
                    self.fake.rows.lock().unwrap().push(json!({}));
                }
                Evidence::WorkingBesideAnotherUnreadableEntry | Evidence::NoProcessBesideAnotherUnreadableEntry => {
                    let how = if matches!(evidence, Evidence::WorkingBesideAnotherUnreadableEntry) { Shown::Working } else { Shown::NoProcess };
                    self.show(SESSIONS[0], how);
                    self.fake.rows.lock().unwrap().push(json!({"sessionId": "aaaaaaaa-0000-4000-8000-000000000000", "pid": "not a number"}));
                }
                Evidence::WaitingWithASharedShortId | Evidence::NoProcessWithASharedShortId => {
                    let how = if matches!(evidence, Evidence::WaitingWithASharedShortId) { Shown::Waiting } else { Shown::NoProcess };
                    self.show(SESSIONS[0], how);
                    self.fake.show("2db186c2-0000-4000-8000-000000000000", None, Shown::Working, &self.path("user"));
                }
                Evidence::IdleUnderAnotherShortId => self.show(SESSIONS[0], Shown::Idle),
                Evidence::IdleWithItsShortIdInAName | Evidence::NoProcessWithItsShortIdInAName => {
                    let how = if matches!(evidence, Evidence::IdleWithItsShortIdInAName) { Shown::Idle } else { Shown::NoProcess };
                    self.show(SESSIONS[0], how);
                    self.fake.show(SESSIONS[2], Some(&format!("notes-on-{}", short(SESSIONS[0]))), Shown::Idle, &self.path("user"));
                }
                Evidence::UnclearUnderAnotherShortId => self.show_retired(SESSIONS[0]),
            }
        }
    }

    /// What the planner and the Driver leave out on the evidence a run's
    /// sight records is exactly what the runner refuses on it: for each
    /// kind of evidence, each remedy is asked of a task whose list shows
    /// that, and is refused exactly when [`refused_on`] names it, for the
    /// sight and the reason the watcher writes down from the same list.
    #[tokio::test]
    async fn what_is_left_out_on_a_sight_is_what_the_runner_refuses_on_it() {
        let every = [
            Evidence::Alive(Shown::Working),
            Evidence::Alive(Shown::Idle),
            Evidence::Alive(Shown::Waiting),
            Evidence::NoProcess,
            Evidence::Gone,
            Evidence::Unclear,
            Evidence::Retired,
            Evidence::UnclearWithAProcess,
            Evidence::InDoubt,
            Evidence::WithoutItsShortId,
            Evidence::UnclearBesideAnUnreadableEntry,
            Evidence::UnclearWithASharedShortId,
            Evidence::Unread,
            Evidence::IdleBesideAnEntryThatNamesNoSession,
            Evidence::WorkingBesideAnotherUnreadableEntry,
            Evidence::WaitingWithASharedShortId,
            Evidence::IdleUnderAnotherShortId,
            Evidence::IdleWithItsShortIdInAName,
            Evidence::NoProcessBesideAnotherUnreadableEntry,
            Evidence::NoProcessWithASharedShortId,
            Evidence::NoProcessWithItsShortIdInAName,
            Evidence::UnclearUnderAnotherShortId,
        ];
        for evidence in every {
            for remedy in ["deliver_now", "stop", "open", "remove"] {
                let w = started().await;
                w.long_ago().await;
                w.queue.enqueue(1, "Also update the README.", Sender::User).await.unwrap();
                w.shows(evidence);
                if evidence.under_another_short_id() {
                    sqlx::query("UPDATE runs SET short_id = 'aaaaaaaa' WHERE id = 1").execute(w.db.pool()).await.unwrap();
                }
                let recorded: Option<String> = w.one("SELECT short_id FROM runs WHERE id = 1").await;
                let listed = registry::read(&w.fake.agents(None).await);
                let (sight, why) = registry::sight_and_why(listed.as_ref(), SESSIONS[0]);
                let doubt = listed.as_ref().and_then(|listed| registry::identity_doubt(listed, SESSIONS[0], recorded.as_deref(), &sight, why.as_ref()));
                assert_eq!(
                    (sight.as_str(), why.as_ref().map(Unclear::code), doubt.as_ref().map(IdentityDoubt::code)),
                    evidence.judged(),
                    "{evidence:?} is not the evidence it is meant to be: {why:?} / {doubt:?}"
                );
                let left_out = refused_on(sight.as_str(), why.map(|why| why.stored()).as_deref(), doubt.map(|doubt| doubt.stored()).as_deref());
                let (refused, said) = match remedy {
                    "deliver_now" => {
                        let report = w.runner.deliver_now(w.task, Actor::User).await.unwrap();
                        (report.state != State::Succeeded, format!("{report:?}"))
                    }
                    "stop" => {
                        let report = w.runner.stop(w.task, Actor::User).await.unwrap();
                        (report.state != State::Succeeded, format!("{report:?}"))
                    }
                    "open" => {
                        let (opened, _) = w.open(w.task).await;
                        (opened.is_err(), format!("{:?}", opened.err()))
                    }
                    _ => {
                        let report = w.runner.remove(w.task, Actor::User, None).await.unwrap();
                        (report.state != State::Succeeded, format!("{report:?}"))
                    }
                };
                assert_eq!(refused, left_out.contains(&remedy), "{evidence:?}, {remedy}: left out {left_out:?}; the runner said {said}");
            }
        }
    }

    /// The words a run's sight is kept in, as the planner and the Driver
    /// read them back: what is left out of each.
    #[test]
    fn what_is_left_out_is_read_from_the_stored_words() {
        const ALL: [&str; 4] = ["deliver_now", "stop", "open", "remove"];
        for alive in ["working", "idle", "waiting", "no_process"] {
            assert_eq!(refused_on(alive, None, None), [] as [&str; 0], "{alive}");
        }
        assert_eq!(refused_on("gone", None, None), ["deliver_now", "stop", "open"]);
        assert_eq!(refused_on("unknown", Some("row_unclear: its state is `blocked`"), None), ["deliver_now", "stop", "open"]);
        // What a retirement leaves is settled first by each remedy: none is left out, unless the short id it goes by is in doubt.
        assert_eq!(refused_on("unknown", Some("session_retired: Claude Code's list shows this session's row as `blocked`"), None), [] as [&str; 0]);
        assert_eq!(refused_on("unknown", Some("session_retired: …"), Some("short_id_in_doubt: its row's short id is not the one the run recorded")), ALL);
        assert_eq!(refused_on("unknown", Some("session_retired: …"), Some("attach_in_doubt: another session's name holds it")), ["open"]);
        for doubt in ["row_in_doubt: two rows", "registry_unreadable: Claude Code's list of sessions could not be read"] {
            assert_eq!(refused_on("unknown", Some(doubt), None), ALL, "{doubt}");
        }
        // A run no look of this build has written a reason for, and a word this build does not know: nothing is offered on a guess.
        assert_eq!(refused_on("unknown", None, None), ALL);
        assert_eq!(refused_on("asleep", None, None), ALL);
        // What puts the short id in doubt takes away what goes by it, whatever the session is seen
        // doing: of a session seen alive, all four; of one with no process, a new terminal and a
        // removal (a wake goes by the full id, and a stop finds nothing to stop); beside its own row
        // that does not say, a removal too.
        let short_id = Some("short_id_in_doubt: another session's row in Claude Code's list has the same short id `2db186c2`");
        for alive in ["working", "idle", "waiting"] {
            assert_eq!(refused_on(alive, None, short_id), ALL, "{alive}");
        }
        assert_eq!(refused_on("no_process", None, short_id), ["open", "remove"]);
        assert_eq!(refused_on("unknown", Some("row_unclear: its state is `blocked`"), short_id), ALL);
        // `claude attach`'s alone: a new terminal.
        let attach = Some("attach_in_doubt: another session's name or id holds the short id `2db186c2`");
        for sight in ["working", "idle", "waiting", "no_process"] {
            assert_eq!(refused_on(sight, None, attach), ["open"], "{sight}");
        }
        // A session that is gone is removed by no short id; one not known for any other reason has
        // everything refused already.
        assert_eq!(refused_on("gone", None, short_id), ["deliver_now", "stop", "open"]);
        assert_eq!(refused_on("unknown", Some("row_in_doubt: two rows"), attach), ALL);
        // A word of doubt this build does not know: nothing is offered on a guess.
        assert_eq!(refused_on("idle", None, Some("asleep: x")), ALL);
    }

    #[tokio::test]
    async fn a_wake_that_starts_a_copy_stops_the_copy_and_holds_the_task() {
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.wakes.lock().unwrap().push_back(Wake::StartsACopy);
        let (tag, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "copy_started"), "{report:?}");

        // The copy, named by Claude Code's own reply and found in its list, is stopped. The run's own session is not touched.
        let commands = w.fake.commands();
        assert_eq!(commands[1..], [format!("stop {}", short(COPY))], "{commands:?}");
        let copy = sqlx::query("SELECT run_id, claude_session_id, stopped_at, note FROM copies").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!((copy.get::<i64, _>("run_id"), copy.get::<String, _>("claude_session_id").as_str()), (1, COPY));
        assert!(copy.get::<Option<String>, _>("stopped_at").is_some());
        // Nothing is removed: the copy's work, if it did any, is still there.
        assert!(commands.iter().all(|call| !call.starts_with("remove")));
        // The message went to the copy, not to the task: the user decides what becomes of it.
        assert_eq!(w.states().await, ["uncertain 1"]);
        assert!(report.text.contains(&tag));
        // The task is held, so nothing more is sent on its own.
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 1);
        assert_eq!(w.ops().await[1], "resume user failed copy_started");

        // A copy the list does not show under the id the reply gave is recorded, and nothing is stopped.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.wakes.lock().unwrap().push_back(Wake::SaysItStartedACopyAndNoneIsListed);
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "copy_started"), "{report:?}");
        assert!(w.fake.commands().iter().all(|call| !call.starts_with("stop")), "something was stopped that the list does not show");
        let copy = sqlx::query("SELECT claude_session_id, stopped_at, note FROM copies").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!((copy.get::<String, _>("claude_session_id").as_str(), copy.get::<Option<String>, _>("stopped_at")), (short(COPY), None));
        assert!(copy.get::<String, _>("note").contains("not stopped"));
        assert_eq!((w.states().await, w.one::<i64>("SELECT hold FROM tasks").await), (vec!["uncertain 1".to_string()], 1));
    }

    /// Finding 24654add: a copy is written down, and the task protected,
    /// before the copy is told to stop; and "stopped" is what the list shows
    /// afterwards, not what the stop command said.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_copy_is_recorded_before_it_is_stopped_and_stopped_only_when_seen_to_be() {
        // The stop says it worked, and the copy is still alive.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.wakes.lock().unwrap().push_back(Wake::StartsACopy);
        w.fake.stops.lock().unwrap().push_back(Stop::ChangesNothing);
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "copy_started"), "{report:?}");
        assert_eq!(w.fake.commands()[1..], [format!("stop {}", short(COPY))]);
        let copy = sqlx::query("SELECT claude_session_id, stopped_at, note FROM copies").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!((copy.get::<String, _>("claude_session_id").as_str(), copy.get::<Option<String>, _>("stopped_at")), (COPY, None), "a copy that is still alive was recorded as stopped");
        assert!(copy.get::<String, _>("note").contains("still shows a process"), "{}", copy.get::<String, _>("note"));
        assert!(report.text.contains("still shows a process"), "{}", report.text);

        // Whoever asked goes away while the copy is being stopped. What protects the user is already written.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.wakes.lock().unwrap().push_back(Wake::StartsACopy);
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.fake.stop_gate.lock().unwrap() = Some(gate.clone());
        let cut = tokio::time::timeout(Duration::from_millis(400), w.runner.follow_up(w.task, "Also update the README.", Actor::User)).await;
        assert!(cut.is_err(), "the stop did not wait at its gate");
        assert_eq!(w.fake.commands()[1..], [format!("stop {}", short(COPY))]);
        let copy = sqlx::query("SELECT claude_session_id, stopped_at FROM copies").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!((copy.get::<String, _>("claude_session_id").as_str(), copy.get::<Option<String>, _>("stopped_at")), (COPY, None));
        assert_eq!((w.states().await, w.one::<i64>("SELECT hold FROM tasks").await), (vec!["uncertain 1".to_string()], 1));
        // The app comes back: the wake is unsettled, and nothing is sent or stopped again.
        *w.fake.stop_gate.lock().unwrap() = None;
        gate.add_permits(8);
        let settled = w.runner.reconcile().await.unwrap();
        assert!(settled.iter().all(|report| report.state != State::Failed || report.code != "not_started"), "{settled:?}");
        assert_eq!((w.states().await, w.fake.commands().len()), (vec!["uncertain 1".to_string()], 2));
    }

    /// Advisory 9ce382c1: a short id is acted on only when it can mean one
    /// session, and that one is the right one.
    #[tokio::test]
    async fn a_short_id_that_could_mean_two_sessions_is_not_acted_on() {
        // Another session whose id begins like the run's.
        let twin = "2db186c2-0000-4000-8000-000000000000";
        let w = started().await;
        w.fake.show(twin, None, Shown::Working, &w.checkout());
        for report in [w.runner.stop(w.task, Actor::User).await.unwrap(), w.runner.remove(w.task, Actor::User, None).await.unwrap()] {
            assert_eq!(word(&report), (State::Failed, "not_the_runs_own"), "{report:?}");
        }
        // The stop that was asked for holds the task, though it could not be
        // made; and a "deliver now" of a task on hold is refused for that
        // alone. The hold is taken off, so that the short id is what refuses.
        w.runner.hold(w.task, false, Actor::User).await.unwrap();
        w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
        assert_eq!(word(&w.runner.deliver_now(w.task, Actor::User).await.unwrap()), (State::Failed, "not_the_runs_own"));
        assert_eq!(w.fake.commands(), [] as [String; 0]);

        // An entry of the list that cannot be read could be such a session.
        let w = started().await;
        w.fake.rows.lock().unwrap().push(json!({"sessionId": twin, "pid": "not a number"}));
        for report in [w.runner.stop(w.task, Actor::User).await.unwrap(), w.runner.remove(w.task, Actor::User, None).await.unwrap()] {
            assert_eq!(word(&report), (State::Failed, "registry_unreadable"), "{report:?}");
        }
        assert_eq!(w.fake.commands(), [] as [String; 0]);

        // A wake's reply names a copy by a short id that a session listed BEFORE the wake carries,
        // and the copy itself is not listed yet: that earlier session is not the copy.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.show(COPY, None, Shown::Working, &w.path("user"));
        w.fake.wakes.lock().unwrap().push_back(Wake::SaysItStartedACopyAndNoneIsListed);
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "copy_started"), "{report:?}");
        assert!(w.fake.commands().iter().all(|call| !call.starts_with("stop")), "a session that was there before the wake was stopped as its copy");
        assert_eq!(w.one::<Option<String>>("SELECT stopped_at FROM copies").await, None);

        // Finding ae5a44d8: the same, when that earlier session's entry could not be read before the
        // wake and can be read after it. The list named the session before the wake: it is not the copy.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.rows.lock().unwrap().push(json!({"sessionId": COPY, "pid": "not a number"}));
        let mut after = w.fake.rows.lock().unwrap().clone();
        after[1] = json!({"id": short(COPY), "sessionId": COPY, "kind": "background", "pid": 4343, "cwd": w.path("user").display().to_string(),
            "status": "busy", "state": "working", "startedAt": 1});
        *w.fake.list_after_wake.lock().unwrap() = Some(after);
        w.fake.wakes.lock().unwrap().push_back(Wake::SaysItStartedACopyAndNoneIsListed);
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "copy_started"), "{report:?}");
        assert!(w.fake.commands().iter().all(|call| !call.starts_with("stop")), "a session the list named before the wake, in an entry that could not be read then, was stopped as the copy");
        assert_eq!(w.one::<Option<String>>("SELECT stopped_at FROM copies").await, None);
    }

    /// Finding 24654add: a copy is told to stop only when the list shows it
    /// beyond doubt. Each doubt on its own: the copy is put on record, the
    /// task is held, the message is the user's to decide, and no session is
    /// told to stop.
    #[tokio::test]
    async fn a_copy_the_list_does_not_show_beyond_doubt_is_recorded_and_left_alone() {
        type Doubt = (&'static str, fn(Value) -> Vec<Value>, Option<&'static str>);
        let doubts: [Doubt; 4] = [
            ("an entry of the list cannot be read, and could be a session under the same short id", |copy| vec![copy, json!({"sessionId": SESSIONS[3], "pid": "not a number"})], None),
            ("the reply says the copy is of a session that is not the run's", |copy| vec![copy], Some("0badc0de")),
            (
                "the row under the copy's short id is not a background session",
                |mut copy| {
                    copy["kind"] = json!("interactive");
                    vec![copy]
                },
                None,
            ),
            (
                "the row under the copy's short id carries a session id that does not begin with it",
                |mut copy| {
                    copy["sessionId"] = json!(SESSIONS[3]);
                    vec![copy]
                },
                None,
            ),
        ];
        for (doubt, shown_as, of) in doubts {
            let w = started().await;
            w.show(SESSIONS[0], Shown::NoProcess);
            w.fake.wakes.lock().unwrap().push_back(Wake::StartsACopy);
            let usual = json!({"id": short(COPY), "sessionId": COPY, "kind": "background", "pid": 4343,
                "cwd": w.checkout().display().to_string(), "status": "busy", "state": "working", "startedAt": 2});
            *w.fake.copy_rows.lock().unwrap() = Some(shown_as(usual));
            *w.fake.copy_of.lock().unwrap() = of;
            let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
            assert_eq!(word(&report), (State::Failed, "copy_started"), "{doubt}: {report:?}");
            assert!(w.fake.commands().iter().all(|call| !call.starts_with("stop")), "{doubt}: a session was told to stop as the copy");
            let copy = sqlx::query("SELECT claude_session_id, stopped_at, note FROM copies").fetch_one(w.db.pool()).await.unwrap();
            assert_eq!((copy.get::<String, _>("claude_session_id").as_str(), copy.get::<Option<String>, _>("stopped_at")), (short(COPY), None), "{doubt}");
            assert!(copy.get::<String, _>("note").contains("not stopped"), "{doubt}: {}", copy.get::<String, _>("note"));
            assert_eq!((w.states().await, w.one::<i64>("SELECT hold FROM tasks").await), (vec!["uncertain 1".to_string()], 1), "{doubt}");
        }
    }

    /// A run's settings file that cannot be written: a start is refused and
    /// its run ended, and a session is not woken with the old file.
    #[tokio::test]
    async fn a_settings_file_that_cannot_be_written_refuses_the_start_or_the_wake() {
        // A folder sits where the first run's settings file goes.
        let w = World::new().await;
        std::fs::create_dir_all(w.path("data/native/runs/1/settings.json/kept")).unwrap();
        let report = w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "settings_failed"), "{report:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0], "a session was launched without its settings file");
        assert!(w.one::<Option<String>>("SELECT ended_at FROM runs").await.is_some(), "the run of a start that was never made kept its place");
        assert_eq!(w.ops().await, ["start user failed settings_failed"]);
        // The task is free again: the next start is a new run, with a file of its own.
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));

        // The same before a wake: the session is not woken, and its message is neither claimed nor lost.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        let file = w.path("data/native/runs/1/settings.json");
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir_all(file.join("kept")).unwrap();
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "settings_failed"), "{report:?}");
        assert_eq!((w.fake.commands(), w.states().await), (vec![], vec!["queued 0".to_string()]), "a session was woken, or its message claimed, without its settings file");
        // Once the file can be written, the message goes.
        std::fs::remove_dir_all(&file).unwrap();
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));
    }

    /// Finding cbac2dd4: a wake that ended with an error may still have
    /// delivered its message. Only one that never ran, or that Claude Code
    /// itself refused before it began, sends the message back.
    #[tokio::test]
    async fn only_a_wake_that_never_began_sends_its_message_back() {
        // The session took the prompt and acted on it, was gone again before anybody looked, and the
        // command exited with an error. The list shows exactly what it showed before.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.wakes.lock().unwrap().push_back(Wake::TakesTheMessageThenExitsWithAnError);
        let (tag, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Unknown, "outcome_unknown"), "{report:?}");
        assert_eq!(w.states().await, ["claimed 1"]);
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "nothing_waiting"));
        let taken = w.fake.taken.lock().unwrap().clone();
        assert_eq!(taken, [format!("[follow-up {tag} from the user, through bot-hq] Also update the README.")], "the message was delivered twice");
        assert_eq!(w.fake.commands().len(), 1);

        // The same error with nothing else to see: it cannot be told from the case above.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.wakes.lock().unwrap().push_back(Wake::ExitsWithAnError);
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!((word(&report), w.states().await), ((State::Unknown, "outcome_unknown"), vec!["claimed 1".to_string()]), "{report:?}");
        // And with the session alive afterwards.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.wakes.lock().unwrap().push_back(Wake::ExitsWithAnErrorAndTheSessionIsAlive);
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!((word(&report), w.states().await), ((State::Unknown, "outcome_unknown"), vec!["claimed 1".to_string()]), "{report:?}");
        // Killed at its time limit: whether it went out is not known either.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.wakes.lock().unwrap().push_back(Wake::TimesOut);
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!((word(&report), w.states().await), ((State::Unknown, "outcome_unknown"), vec!["claimed 1".to_string()]), "{report:?}");
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "nothing_waiting"));
        assert_eq!(w.fake.commands().len(), 1, "an unknown wake was repeated");

        // The command was never run: nothing left bot-hq. The message goes back, once.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.wakes.lock().unwrap().extend([Wake::NeverRuns, Wake::NeverRuns]);
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "wake_failed"), "{report:?}");
        assert!(report.text.contains("was not found"), "{}", report.text);
        assert_eq!(w.states().await, ["queued 1"]);
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Failed, "wake_failed"));
        assert_eq!(w.states().await, ["uncertain 2"]);
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "nothing_waiting"));
        assert_eq!(w.fake.commands().len(), 2);

        // Claude Code refuses the folder before anything begins: the same, in its own words.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.wakes.lock().unwrap().push_back(Wake::NotTrusted);
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "needs_trust"));
        assert_eq!(w.states().await, ["queued 1"]);

        // It says it woke a session that is not the task's: nothing is concluded, and the task is held.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.wakes.lock().unwrap().push_back(Wake::SaysItWokeAnotherSession);
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Unknown, "outcome_unknown"), "{report:?}");
        assert_eq!((w.states().await, w.one::<i64>("SELECT hold FROM tasks").await), (vec!["claimed 1".to_string()], 1));
    }

    #[tokio::test]
    async fn deliver_now_stops_the_session_waits_for_it_and_wakes_it() {
        let w = started().await;
        let (tag, _) = w.runner.follow_up(w.task, "Stop what you are doing and read this.", Actor::User).await.unwrap();
        let report = w.runner.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");
        assert_eq!(
            w.fake.commands(),
            [format!("stop {}", short(SESSIONS[0])), format!("resume {} in {}: [follow-up {tag} from the user, through bot-hq] Stop what you are doing and read this.", SESSIONS[0], w.checkout().display())]
        );
        assert_eq!(w.ops().await[1..], ["deliver_now user succeeded woke", "resume user succeeded woke"]);

        // The session does not stop in time: nothing more is done, and the message still waits.
        let w = started().await;
        w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
        w.fake.stops.lock().unwrap().push_back(Stop::ChangesNothing);
        let report = w.runner.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "still_running"), "{report:?}");
        assert_eq!((w.fake.commands(), w.states().await), (vec![format!("stop {}", short(SESSIONS[0]))], vec!["queued 0".to_string()]));
        // Unlike a stop you ask for, this holds nothing: the message goes at the session's next turn end.
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 0, "a delivery that could not be made at once put the task on hold");

        // Nothing to deliver: the session is left alone.
        let w = started().await;
        assert_eq!(word(&w.runner.deliver_now(w.task, Actor::User).await.unwrap()), (State::Failed, "nothing_waiting"));
        assert_eq!(w.fake.commands(), [] as [String; 0]);
        assert_eq!(w.ops().await[1], "deliver_now user failed nothing_waiting", "what you asked for is not on record");
    }

    impl World {
        async fn run(&self) -> i64 {
            self.one("SELECT id FROM runs ORDER BY id LIMIT 1").await
        }

        /// As if the run's last turn end had named this, and its exchange
        /// had gone through.
        async fn told(&self, word: Word) -> i64 {
            let run = self.run().await;
            let place = self.queue.rests().asking(run);
            assert!(self.queue.rests().publish(place, word));
            run
        }

        /// How often the list has been read since the calls were last cleared.
        fn list_reads(&self) -> usize {
            self.fake.calls().iter().filter(|call| call.as_str() == "agents").count()
        }

        /// Wait until the list is being read for the `n`th time.
        async fn reading_the_list(&self, n: usize) {
            for _ in 0..500 {
                if self.list_reads() >= n {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("the list was read {} times, not {n}", self.list_reads());
        }

        /// Let the list be read `first` times, and hold every read after
        /// those until the gate that is returned is given permits.
        fn hold_the_list_after(&self, first: usize) -> Arc<tokio::sync::Semaphore> {
            let gate = Arc::new(tokio::sync::Semaphore::new(first));
            *self.fake.list_gate.lock().unwrap() = Some(Arc::clone(&gate));
            gate
        }
    }

    /// A task whose session is idle, and whose last turn end said that
    /// nothing is in flight and nothing is scheduled.
    async fn at_rest() -> (World, i64) {
        let w = started().await;
        w.show(SESSIONS[0], Shown::Idle);
        let run = w.told(Word::AtRest).await;
        (w, run)
    }

    #[tokio::test]
    async fn a_message_for_a_session_at_rest_is_delivered_by_stopping_and_waking_it() {
        let (w, run) = at_rest().await;
        let (tag, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");
        assert_eq!(
            w.fake.commands(),
            [format!("stop {}", short(SESSIONS[0])), format!("resume {} in {}: [follow-up {tag} from the user, through bot-hq] Also update the README.", SESSIONS[0], w.checkout().display())]
        );
        // On record as a try of bot-hq's own, for whoever's message it was, and never as anybody's Deliver now.
        assert_eq!(w.ops().await[1..], ["deliver_now user succeeded woke", "resume user succeeded woke"]);
        let payload: String = w.one("SELECT payload FROM ops WHERE kind = 'deliver_now'").await;
        assert_eq!(serde_json::from_str::<Value>(&payload).unwrap(), json!({"trigger": "at_rest", "message": tag}));
        // Unlike a stop that is asked for, it holds nothing.
        assert_eq!(*w.fake.held_at_stop.lock().unwrap(), [vec![0]]);
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 0);
        // A wake is not a receipt.
        assert_eq!(w.states().await, ["claimed 1"]);
        // The word went with the try: nothing stands for the run now.
        assert_eq!(w.queue.rests().standing(run).word, None);

        // The Driver's message goes the same way, and is on record as the Driver's.
        let (w, _) = at_rest().await;
        let (_, report) = w.runner.follow_up(w.task, "Go on with step two.", Actor::Driver).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");
        assert_eq!(w.ops().await[1..], ["deliver_now driver succeeded woke", "resume driver succeeded woke"]);
        // The Driver still cannot ask for a delivery itself.
        assert_eq!(word(&w.runner.deliver_now(w.task, Actor::Driver).await.unwrap()), (State::Failed, "users_only"));
    }

    #[tokio::test]
    async fn nothing_is_stopped_for_a_message_without_a_word_of_rest_that_stands() {
        // Idle, and its last turn end named work of its own, or did not say, or nothing is known: the message waits, and the answer says which.
        for (told, why) in [(Some(Word::OwnWork), "of its own"), (Some(Word::NotKnown), "did not say"), (None, "nothing is known")] {
            let w = started().await;
            w.show(SESSIONS[0], Shown::Idle);
            if let Some(word) = told {
                w.told(word).await;
            }
            let (_, report) = w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
            assert_eq!(word(&report), (State::Nothing, "waits_for_the_turn_end"), "{told:?}: {report:?}");
            assert!(report.text.contains(why), "{told:?}: {}", report.text);
            assert_eq!((w.fake.commands(), w.ops().await.len()), (vec![], 1), "{told:?}");
        }
    }

    /// What puts the session's short id in doubt keeps back everything that
    /// would stop the session by it, and is said where the message's wait
    /// is: a session at rest is not stopped to be woken (its word is kept,
    /// and serves once the short id is beyond doubt), Deliver now is refused
    /// in words that say what is in doubt, and a message for an idle session
    /// waits for its turn end without Deliver now said to be there. Nothing
    /// is stopped, tried or claimed meanwhile. A doubt of `claude attach`
    /// alone takes nothing from a delivery.
    #[tokio::test]
    async fn a_short_id_in_doubt_keeps_back_what_stops_a_session_by_it_and_says_so() {
        let twin = "2db186c2-0000-4000-8000-000000000000";
        // At rest, beside another session's row with the same short id.
        let (w, run) = at_rest().await;
        w.fake.show(twin, None, Shown::Working, &w.path("user"));
        let (_, report) = w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
        // Its own word: the wait may end by itself (the other session's row goes), and is asked about again in time.
        assert_eq!(word(&report), (State::Nothing, "short_id_in_doubt"), "{report:?}");
        assert_eq!(
            report.text,
            "the session is idle, and its last turn end named nothing still to come. It would be stopped and woken with the message, but it is stopped by its short id, \
             and that is in doubt: another session's row in Claude Code's list has the same short id `2db186c2`. The message goes at its next turn end, or once the short id is beyond doubt"
        );
        assert_eq!((w.fake.commands(), w.ops().await.len()), (vec![], 1), "something was stopped, or tried, by a short id in doubt");
        assert_eq!(w.queue.rests().standing(run).word, Some(Word::AtRest), "a try that was not made used the word up");
        // Deliver now is refused, saying what is in doubt; nothing is stopped or claimed.
        let delivered = w.runner.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&delivered), (State::Failed, "not_the_runs_own"), "{delivered:?}");
        assert_eq!(
            delivered.text,
            "which session the run's short id names is in doubt: another session's row in Claude Code's list has the same short id `2db186c2`. \
             Nothing was stopped. The message is kept: it goes at the session's next turn end, or with Deliver now once the short id is beyond doubt"
        );
        assert_eq!((w.fake.commands(), w.states().await), (vec![], vec!["queued 0".to_string()]));
        assert_eq!(w.queue.rests().standing(run).word, Some(Word::AtRest));
        // The other session goes from the list: the same word serves, and the message goes.
        w.fake.show(twin, None, Shown::Absent, &w.path("user"));
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));
        assert_eq!(w.fake.commands()[0], format!("stop {}", short(SESSIONS[0])));

        // Idle, nothing known of its rest, beside an entry that names no session.
        let w = started().await;
        w.show(SESSIONS[0], Shown::Idle);
        w.fake.rows.lock().unwrap().push(json!({}));
        let (_, report) = w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "short_id_in_doubt"), "{report:?}");
        assert_eq!(
            report.text,
            "the session is idle, and nothing is known of its rest since something last happened to it; the message goes at its next turn end. \
             Deliver now stops the session by its short id, and is refused while that is in doubt: Claude Code's list has an entry that names no session, which could carry this session's short id"
        );
        assert_eq!(w.one::<String>("SELECT waits_because FROM runs WHERE id = 1").await, format!("short_id_in_doubt: {}", report.text));
        let delivered = w.runner.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&delivered), (State::Failed, "registry_unreadable"), "{delivered:?}");
        assert_eq!((w.fake.commands(), w.states().await), (vec![], vec!["queued 0".to_string()]));
        // A removal and a stop are refused too, each saying what is in doubt and when it can be asked for again.
        let removed = w.runner.remove(w.task, Actor::User, None).await.unwrap();
        assert_eq!(word(&removed), (State::Failed, "registry_unreadable"), "{removed:?}");
        assert!(removed.text.contains("which could carry this session's short id"), "{}", removed.text);
        assert!(removed.text.ends_with("A removal goes by the short id, and can be asked for again once the short id is beyond doubt"), "{}", removed.text);
        let stopped = w.runner.stop(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&stopped), (State::Failed, "registry_unreadable"), "{stopped:?}");
        assert!(
            stopped.text.contains("and it is not stopped by a short id that could reach another session; Stop can be asked for again once the short id is beyond doubt"),
            "{}",
            stopped.text
        );
        assert_eq!(w.fake.commands(), [] as [String; 0], "something was stopped or removed by a short id in doubt");

        // Idle, its last turn end naming work of its own: the message waits for that turn end whatever
        // is in doubt, said without the doubt and under the word of any such wait.
        let w = started().await;
        w.show(SESSIONS[0], Shown::Idle);
        w.told(Word::OwnWork).await;
        w.fake.show(twin, None, Shown::Working, &w.path("user"));
        let (_, report) = w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "waits_for_the_turn_end"), "{report:?}");
        assert!(!report.text.contains("doubt"), "{}", report.text);

        // `claude attach`'s doubt alone: the session at rest is stopped and woken as ever.
        let (w, _) = at_rest().await;
        w.fake.show(SESSIONS[2], Some(&format!("notes-on-{}", short(SESSIONS[0]))), Shown::Idle, &w.path("user"));
        let (_, report) = w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");
    }

    /// A message for a session whose own row does not say, under a short id
    /// the run did not record: a removal is refused too, and the doubt is
    /// said beside what is missing.
    #[tokio::test]
    async fn a_message_for_a_row_that_does_not_say_under_a_short_id_in_doubt_says_both() {
        let w = started().await;
        w.show_retired(SESSIONS[0]);
        sqlx::query("UPDATE runs SET short_id = 'aaaaaaaa' WHERE id = 1").execute(w.db.pool()).await.unwrap();
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "session_retired"), "{report:?}");
        assert!(
            report.text.ends_with(
                "and refuses Deliver now, Stop, a new terminal and a removal (which session the run's short id names is in doubt too: its row's short id `2db186c2` is not the one the run recorded)"
            ),
            "{}",
            report.text
        );
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Failed, "not_the_runs_own"));
        assert_eq!(w.fake.commands(), [] as [String; 0]);
    }

    /// The tasks of November 22 to 24 that stalled for good: Claude Code's
    /// service retires a worker that sat at a prompt, and leaves its row
    /// `blocked` with no process id. A message for such a session is not
    /// kept for a turn end that cannot come: the session is settled with
    /// Claude Code's own stop, which the row then shows, and woken with the
    /// message by the ordinary wake. On record as a stop of the message's
    /// sender, told apart by its payload; and no hold is put on the task.
    #[tokio::test]
    async fn a_message_for_a_session_claude_code_retired_goes_once_the_session_is_settled() {
        let w = started().await;
        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        let (tag, report) = w.runner.follow_up(w.task, "Continue where you stopped.", Actor::Driver).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");
        let commands = w.fake.commands();
        assert_eq!(commands.len(), 2, "{commands:?}");
        assert_eq!(commands[0], format!("stop {}", short(SESSIONS[0])));
        assert!(commands[1].starts_with(&format!("resume {} in ", SESSIONS[0])) && commands[1].contains(&tag), "{commands:?}");
        assert_eq!(w.ops().await[1..], ["stop driver succeeded settled", "resume driver succeeded woke"]);
        let payload: String = w.one("SELECT payload FROM ops WHERE kind = 'stop'").await;
        assert_eq!(serde_json::from_str::<Value>(&payload).unwrap(), json!({"trigger": "settle_retired", "for": {"message": true}}));
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks WHERE id = 1").await, 0, "settling a retired session put the task on hold");
        assert_eq!(w.states().await, ["claimed 1"]);
        // The user's Deliver now on such a session does the same, where it was refused before.
        let w = started().await;
        w.long_ago().await;
        w.queue.enqueue(1, "Read this.", Sender::User).await.unwrap();
        w.show_retired(SESSIONS[0]);
        let delivered = w.runner.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&delivered), (State::Succeeded, "woke"), "{delivered:?}");
        assert_eq!(w.ops().await[1..], ["deliver_now user succeeded woke", "stop user succeeded settled", "resume user succeeded woke"]);
    }

    /// The row a retirement leaves is acted on only as that row, and never
    /// while something may be setting the session going: an open view, an
    /// opening or a wake that is not settled, a start or wake made a moment
    /// ago, a hold. Then nothing is told to the session, and the message
    /// waits with the reason.
    #[tokio::test]
    async fn a_retired_session_is_left_alone_while_something_may_set_it_going() {
        // Just set going: the list may not have caught up.
        let w = World::settling(Duration::from_secs(60)).await;
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.fake.calls.lock().unwrap().clear();
        w.show_retired(SESSIONS[0]);
        let (_, report) = w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "just_set_going"), "{report:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0]);

        // A wake that is not settled.
        let w = started().await;
        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        w.queue.enqueue(1, "Read this.", Sender::User).await.unwrap();
        sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (1, 1, 'resume', 'user', '{\"tag\":\"fu-000000000000\"}', 'unknown', 'then')").execute(w.db.pool()).await.unwrap();
        let report = w.runner.pump(w.task).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "wake_unsettled"), "{report:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0]);

        // An opening that is not settled.
        let w = started().await;
        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        w.queue.enqueue(1, "Read this.", Sender::User).await.unwrap();
        sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, state, started_at) VALUES (1, 1, 'attach', 'user', 'unknown', 'then')").execute(w.db.pool()).await.unwrap();
        let report = w.runner.pump(w.task).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "operation_unsettled"), "{report:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0]);

        // On hold, or open in a view: the pump says so before it looks at the list.
        let w = started().await;
        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        w.queue.enqueue(1, "Read this.", Sender::User).await.unwrap();
        w.runner.hold(w.task, true, Actor::User).await.unwrap();
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "held"));
        w.runner.hold(w.task, false, Actor::User).await.unwrap();
        w.queue.set_attached(1, true).await.unwrap();
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "open_in_a_view"));
        assert_eq!(w.fake.commands(), [] as [String; 0]);

        // The short id is not the one the run recorded: not a row to act on by it.
        let w = started().await;
        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        sqlx::query("UPDATE runs SET short_id = 'aaaaaaaa' WHERE id = 1").execute(w.db.pool()).await.unwrap();
        w.queue.enqueue(1, "Read this.", Sender::User).await.unwrap();
        let report = w.runner.pump(w.task).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "session_retired"), "{report:?}");
        assert_eq!((w.fake.commands(), w.states().await), (vec![], vec!["queued 0".to_string()]));
    }

    /// What a stop that settles a retired session comes to, each way it can
    /// end: never run, its answer not known, answered and the row unchanged.
    /// None of them wakes the session; one that was not run is not tried
    /// again at every look; one whose answer is not known holds everything
    /// back until it is settled, as any stop does.
    #[tokio::test]
    async fn a_stop_that_does_not_settle_a_retired_session_wakes_nothing() {
        // Never run (the service is not there): on record, and not tried again before its time.
        let w = started().await;
        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        w.queue.enqueue(1, "Read this.", Sender::User).await.unwrap();
        let patient = w.with_waits(Waits { stopped: Duration::from_millis(100), listed: Duration::from_millis(100), poll: Duration::from_millis(10), settle: Duration::ZERO, placed: Duration::ZERO, settle_again: Duration::from_secs(3600) });
        w.fake.stops.lock().unwrap().push_back(Stop::NeverRuns);
        let report = patient.pump(w.task).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "not_run"), "{report:?}");
        let again = patient.pump(w.task).await.unwrap();
        assert_eq!(word(&again), (State::Nothing, "session_retired"), "{again:?}");
        assert!(again.text.contains("did not (not_run") && again.text.contains("bot-hq tries again at ") && again.text.contains("(try 1 of 7). Deliver now tries at once"), "{}", again.text);
        assert_eq!(w.fake.commands(), [format!("stop {}", short(SESSIONS[0]))], "it was tried again at once");
        assert_eq!(w.states().await, ["queued 0"]);
        // Once its time has passed it is tried again, and settles.
        let report = w.runner.pump(w.task).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");

        // Its answer is not known: nothing more is done, and nothing is sent until that is settled.
        let w = started().await;
        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        w.queue.enqueue(1, "Read this.", Sender::User).await.unwrap();
        w.fake.stops.lock().unwrap().push_back(Stop::ExitsWithAnError);
        let report = w.runner.pump(w.task).await.unwrap();
        assert_eq!(word(&report), (State::Unknown, "outcome_unknown"), "{report:?}");
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "operation_unsettled"));
        assert_eq!(w.fake.commands(), [format!("stop {}", short(SESSIONS[0]))]);

        // It answered, and the list does not show the session with no process: not settled, said as
        // it ended, nothing woken. The row as it was; a list that cannot be read; no row at all; and
        // the stopped row beside an entry nobody can read.
        for (stop, seen) in [
            (Stop::ChangesNothing, "what the list shows of the session cannot be told"),
            (Stop::AndTheListCannotBeRead, "Claude Code's list of sessions could not be read"),
            (Stop::AndTheRowIsGone, "the list no longer shows the session at all"),
            (Stop::AndAnEntryNobodyCanReadIsListed, "what the list shows of the session cannot be told"),
        ] {
            let w = started().await;
            w.long_ago().await;
            w.show_retired(SESSIONS[0]);
            w.queue.enqueue(1, "Read this.", Sender::User).await.unwrap();
            w.fake.stops.lock().unwrap().push_back(stop);
            let report = w.runner.pump(w.task).await.unwrap();
            assert_eq!(word(&report), (State::Failed, "stop_unconfirmed"), "{stop:?}: {report:?}");
            assert!(report.text.contains(seen), "{stop:?}: {}", report.text);
            assert_eq!((w.fake.commands(), w.states().await), (vec![format!("stop {}", short(SESSIONS[0]))], vec!["queued 0".to_string()]), "{stop:?}");
        }
    }

    impl World {
        /// A runner over this world whose settle schedules count in hours: nothing is due
        /// before the test says that its time has passed ([`World::stops_ended_ago`]).
        fn hourly(&self) -> Runner {
            self.with_waits(Waits { stopped: Duration::from_millis(100), listed: Duration::from_millis(100), poll: Duration::from_millis(10), settle: Duration::ZERO, placed: Duration::ZERO, settle_again: Duration::from_secs(3600) })
        }

        /// As if every stop had ended `hours` hours and a second ago.
        async fn stops_ended_ago(&self, hours: u32) {
            let at = chrono::Utc::now() - chrono::Duration::hours(i64::from(hours)) - chrono::Duration::seconds(1);
            sqlx::query("UPDATE ops SET finished_at = ? WHERE kind = 'stop'").bind(at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)).execute(self.db.pool()).await.unwrap();
        }

        /// A retired session with a message waiting for it.
        async fn retired_with_a_message() -> World {
            let w = started().await;
            w.long_ago().await;
            w.show_retired(SESSIONS[0]);
            w.queue.enqueue(1, "Read this.", Sender::User).await.unwrap();
            w
        }
    }

    /// #185: a stop sent to settle a retired session whose answer is not
    /// known holds the message back, and bot-hq looks at the list for what
    /// became of it on a schedule it names: the stopped row settles it, and
    /// the message goes; so does a service that is not running. Otherwise it
    /// looks seven times, never sends a second stop and never wakes the
    /// session, and then says that it has stopped looking.
    #[tokio::test]
    async fn a_settle_stop_whose_answer_is_not_known_is_looked_into_on_a_schedule_and_never_sent_again() {
        let stop = format!("stop {}", short(SESSIONS[0]));
        // The list comes to show the session stopped.
        let w = World::retired_with_a_message().await;
        let hourly = w.hourly();
        w.fake.stops.lock().unwrap().push_back(Stop::ExitsWithAnError);
        assert_eq!(word(&hourly.pump(w.task).await.unwrap()), (State::Unknown, "outcome_unknown"));
        let waits = hourly.pump(w.task).await.unwrap();
        assert_eq!(word(&waits), (State::Nothing, "settle_unknown"), "{waits:?}");
        assert!(
            waits.text.contains("has no known outcome (it ended with an error") && waits.text.contains("bot-hq looks at the list again at ") && waits.text.contains(" UTC (look 1 of 7)"),
            "{}",
            waits.text
        );
        assert!(waits.text.ends_with("Deliver now gives that stop up and settles the session again at once; Give it up only gives it up"), "{}", waits.text);
        assert_eq!(w.fake.commands(), std::slice::from_ref(&stop), "something was sent before the look was due");
        w.show(SESSIONS[0], Shown::NoProcess);
        w.stops_ended_ago(1).await;
        let woke = hourly.pump(w.task).await.unwrap();
        assert_eq!(word(&woke), (State::Succeeded, "woke"), "{woke:?}");
        let commands = w.fake.commands();
        assert!(commands.len() == 2 && commands[0] == stop && commands[1].starts_with(&format!("resume {} in ", SESSIONS[0])), "{commands:?}");
        assert_eq!(w.ops().await[1..], ["stop user succeeded stopped_since", "resume user succeeded woke"]);
        let outcome: String = w.one("SELECT outcome FROM ops WHERE kind = 'stop'").await;
        assert!(outcome.contains("whether this stop did it, or something else did, is not known"), "{outcome}");

        // The list goes on showing the row a retirement leaves, and the service runs: seven looks, and nothing more.
        let w = World::retired_with_a_message().await;
        let hourly = w.hourly();
        w.fake.stops.lock().unwrap().push_back(Stop::ExitsWithAnError);
        assert_eq!(word(&hourly.pump(w.task).await.unwrap()), (State::Unknown, "outcome_unknown"));
        for (look, hours) in SETTLE_LOOKS.into_iter().enumerate() {
            w.stops_ended_ago(hours).await;
            let services = w.fake.calls().iter().filter(|call| call.starts_with("service")).count();
            let waits = hourly.pump(w.task).await.unwrap();
            assert_eq!(w.fake.calls().iter().filter(|call| call.starts_with("service")).count(), services + 1, "look {}: the service was not asked", look + 1);
            if look + 1 < SETTLE_LOOKS.len() {
                assert_eq!(word(&waits), (State::Nothing, "settle_unknown"), "{waits:?}");
                assert!(waits.text.contains(&format!("(look {} of 7)", look + 2)), "{}", waits.text);
            } else {
                assert_eq!(word(&waits), (State::Nothing, "operation_unsettled"), "{waits:?}");
                assert!(waits.text.contains("bot-hq has stopped looking at the list for it (7 looks, the last at "), "{}", waits.text);
            }
            // Asked again before the next look is due: nothing is looked at.
            let again = hourly.pump(w.task).await.unwrap();
            assert_eq!(w.fake.calls().iter().filter(|call| call.starts_with("service")).count(), services + 1, "look {} was made twice", look + 1);
            assert_eq!(again.code, waits.code);
        }
        assert_eq!(w.fake.commands(), std::slice::from_ref(&stop), "a second stop or a wake was sent");
        assert_eq!((w.ops().await[1..].to_vec(), w.states().await), (vec!["stop user unknown outcome_unknown".to_string()], vec!["queued 0".to_string()]));
        // An app started again makes the look that is due once, and catches none up.
        let restarted = w.hourly();
        let services = w.fake.calls().iter().filter(|call| call.starts_with("service")).count();
        assert_eq!(restarted.pump(w.task).await.unwrap().code, "operation_unsettled");
        assert_eq!(restarted.pump(w.task).await.unwrap().code, "operation_unsettled");
        assert_eq!(w.fake.calls().iter().filter(|call| call.starts_with("service")).count(), services + 1);
        assert_eq!(w.fake.commands(), std::slice::from_ref(&stop));

        // The service is not running, and its roster holds no worker: the stop reached nobody, and the message goes.
        let w = World::retired_with_a_message().await;
        let hourly = w.hourly();
        w.fake.stops.lock().unwrap().push_back(Stop::ExitsWithAnError);
        assert_eq!(word(&hourly.pump(w.task).await.unwrap()), (State::Unknown, "outcome_unknown"));
        *w.fake.service.lock().unwrap() = Some(ServiceSays::DownWithNoWorkers);
        w.stops_ended_ago(1).await;
        let woke = hourly.pump(w.task).await.unwrap();
        assert_eq!(word(&woke), (State::Succeeded, "woke"), "{woke:?}");
        assert_eq!(w.ops().await[1..], ["stop user succeeded service_down", "resume user succeeded woke"]);
        assert_eq!(w.fake.commands().len(), 2);
    }

    /// #185: a settle stop that was sent and did not settle the session is
    /// tried again on a schedule the words name, seven times, and then no
    /// more by itself; Deliver now tries at once, whenever it is asked. A
    /// try refused before its stop was sent paces the next, and is not
    /// counted.
    #[tokio::test]
    async fn a_settle_stop_that_did_not_settle_is_tried_again_seven_times_and_deliver_now_tries_at_once() {
        // Three that did not, and the fourth settles it: the message goes.
        let w = World::retired_with_a_message().await;
        let hourly = w.hourly();
        for try_ in 1..=3 {
            w.fake.stops.lock().unwrap().push_back(Stop::ChangesNothing);
            assert_eq!(word(&hourly.pump(w.task).await.unwrap()), (State::Failed, "stop_unconfirmed"), "try {try_}");
            let waits = hourly.pump(w.task).await.unwrap();
            assert_eq!(word(&waits), (State::Nothing, "session_retired"), "{waits:?}");
            assert!(waits.text.contains(&format!(" UTC (try {} of 7). Deliver now tries at once.", try_ + 1)) && waits.text.contains("did not (stop_unconfirmed"), "{}", waits.text);
            assert_eq!(w.fake.commands().len(), try_, "tried again before its time");
            w.stops_ended_ago(SETTLE_STEPS[try_ - 1]).await;
        }
        assert_eq!(word(&hourly.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));
        assert_eq!(w.fake.commands().len(), 5);
        assert_eq!(w.states().await, ["claimed 1"]);

        // Seven that did not: bot-hq stops trying, and Deliver now tries at once and is honoured.
        let w = World::retired_with_a_message().await;
        let hourly = w.hourly();
        for _ in 0..7 {
            w.fake.stops.lock().unwrap().push_back(Stop::ChangesNothing);
            assert_eq!(word(&hourly.pump(w.task).await.unwrap()), (State::Failed, "stop_unconfirmed"));
            w.stops_ended_ago(30).await;
        }
        let waits = hourly.pump(w.task).await.unwrap();
        assert_eq!(word(&waits), (State::Nothing, "session_retired"), "{waits:?}");
        assert!(waits.text.contains("bot-hq stopped trying after 7 tries, the last ending at ") && waits.text.contains("Deliver now tries again at once"), "{}", waits.text);
        assert_eq!(w.fake.commands().len(), 7);
        let delivered = hourly.deliver_now(w.task, Actor::Controller).await.unwrap();
        assert_eq!(word(&delivered), (State::Succeeded, "woke"), "{delivered:?}");
        let payload: String = w.one("SELECT payload FROM ops WHERE kind = 'stop' ORDER BY id DESC LIMIT 1").await;
        assert_eq!(serde_json::from_str::<Value>(&payload).unwrap()["forced"], json!(true));
        assert_eq!(w.fake.commands().len(), 9);

        // A forced try begins the schedule again: one that did not settle is tried by itself after its step.
        let w = World::retired_with_a_message().await;
        let hourly = w.hourly();
        for _ in 0..7 {
            w.fake.stops.lock().unwrap().push_back(Stop::ChangesNothing);
            hourly.pump(w.task).await.unwrap();
            w.stops_ended_ago(30).await;
        }
        w.fake.stops.lock().unwrap().push_back(Stop::ChangesNothing);
        assert_eq!(word(&hourly.deliver_now(w.task, Actor::User).await.unwrap()), (State::Failed, "stop_unconfirmed"));
        let waits = hourly.pump(w.task).await.unwrap();
        assert!(waits.text.contains("(try 2 of 7)"), "{}", waits.text);
        w.stops_ended_ago(1).await;
        assert_eq!(word(&hourly.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));

        // Refused before the stop was sent: paced, never counted.
        let w = World::retired_with_a_message().await;
        let hourly = w.hourly();
        for _ in 0..9 {
            w.fake.stops.lock().unwrap().push_back(Stop::NeverRuns);
            assert_eq!(word(&hourly.pump(w.task).await.unwrap()), (State::Failed, "not_run"));
            let waits = hourly.pump(w.task).await.unwrap();
            assert!(waits.text.contains("(try 1 of 7)"), "{}", waits.text);
            w.stops_ended_ago(1).await;
        }
        assert_eq!(word(&hourly.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));
    }

    /// #185: Deliver now on a session whose settle stop has no known answer
    /// looks at the list first; then gives that stop up, as Give it up
    /// does, says so, and settles the session again at once. A stop it sends
    /// whose answer is lost is that stop's alone to settle: the Deliver now
    /// ends failed, and the next one gives that stop up in turn, so a
    /// controller always has its move. A session that is alive is stopped
    /// and woken, as Deliver now does for any. Everything else that is not
    /// settled still refuses it, and the words name Give it up.
    #[tokio::test]
    async fn deliver_now_gives_up_a_settle_stop_with_no_known_answer_and_settles_at_once() {
        let gave_up = format!("It gave up an earlier stop that had no known outcome: {GIVEN_UP_STOP}");
        // The settle stop of a Deliver now loses its answer: that stop alone is not settled.
        let w = World::retired_with_a_message().await;
        let hourly = w.hourly();
        w.fake.stops.lock().unwrap().push_back(Stop::ExitsWithAnError);
        let lost = hourly.deliver_now(w.task, Actor::Controller).await.unwrap();
        assert_eq!(word(&lost), (State::Failed, "outcome_unknown"), "{lost:?}");
        assert!(lost.text.ends_with("The stop it sent is what is not settled"), "{}", lost.text);
        assert_eq!(w.ops().await[1..], ["deliver_now driver failed outcome_unknown", "stop user unknown outcome_unknown"]);
        // Its answer lost again, twice: each Deliver now gives the last up and tries once more.
        for _ in 0..2 {
            w.fake.stops.lock().unwrap().push_back(Stop::TimesOutAndTheSessionGoesOn);
            let again = hourly.deliver_now(w.task, Actor::Controller).await.unwrap();
            assert_eq!(word(&again), (State::Failed, "outcome_unknown"), "{again:?}");
            assert!(again.text.ends_with(&gave_up), "{}", again.text);
        }
        let delivered = hourly.deliver_now(w.task, Actor::Controller).await.unwrap();
        assert_eq!(word(&delivered), (State::Succeeded, "woke"), "{delivered:?}");
        assert!(delivered.text.ends_with(&gave_up), "{}", delivered.text);
        let outcome: String = w.one("SELECT outcome FROM ops WHERE kind = 'deliver_now' ORDER BY id DESC LIMIT 1").await;
        assert!(outcome.ends_with(&gave_up), "{outcome}");
        let given_up: Vec<String> = sqlx::query_scalar("SELECT outcome FROM ops WHERE kind = 'stop' AND outcome LIKE 'released:%' ORDER BY id").fetch_all(w.db.pool()).await.unwrap();
        assert_eq!(given_up, ["released: given up by Deliver now (driver)"; 3]);
        let commands = w.fake.commands();
        assert!(commands.len() == 5 && commands[..4].iter().all(|c| c.starts_with("stop ")) && commands[4].starts_with("resume "), "{commands:?}");

        // The list shows the stopped row: the stop is settled by it, nothing is given up, and the message goes.
        let w = World::retired_with_a_message().await;
        let hourly = w.hourly();
        w.fake.stops.lock().unwrap().push_back(Stop::ExitsWithAnError);
        hourly.pump(w.task).await.unwrap();
        w.show(SESSIONS[0], Shown::NoProcess);
        let delivered = hourly.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&delivered), (State::Succeeded, "woke"), "{delivered:?}");
        assert!(!delivered.text.contains("It gave up"), "{}", delivered.text);
        assert_eq!(w.ops().await[1..], ["stop user succeeded stopped_since", "deliver_now user succeeded woke", "resume user succeeded woke"]);

        // Alive once it is given up: stopped and woken, as Deliver now does for any session that is alive.
        let w = World::retired_with_a_message().await;
        let hourly = w.hourly();
        w.fake.stops.lock().unwrap().push_back(Stop::ExitsWithAnError);
        hourly.pump(w.task).await.unwrap();
        w.show(SESSIONS[0], Shown::Idle);
        let delivered = hourly.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&delivered), (State::Succeeded, "woke"), "{delivered:?}");
        assert!(delivered.text.ends_with(&gave_up), "{}", delivered.text);
        let commands = w.fake.commands();
        assert!(commands.len() == 3 && commands[1].starts_with("stop ") && commands[2].starts_with("resume "), "{commands:?}");

        // Anything else that is not settled still refuses it, and the words name the way past it.
        for (kind, payload) in [("stop", "{}"), ("remove", "{}"), ("deliver_now", "{}")] {
            let w = World::retired_with_a_message().await;
            sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (1, 1, ?, 'user', ?, 'unknown', 'then')").bind(kind).bind(payload).execute(w.db.pool()).await.unwrap();
            let refused = w.runner.deliver_now(w.task, Actor::User).await.unwrap();
            assert_eq!(word(&refused), (State::Failed, "operation_unsettled"), "{kind}: {refused:?}");
            assert!(refused.text.ends_with("Give it up gives up everything that is not settled; Deliver now then settles the session at once"), "{}", refused.text);
            assert_eq!(w.fake.commands(), [] as [String; 0], "{kind}");
        }
        // As written down by an earlier build: a Deliver now left not known beside its settle stop. Both
        // fence the session until they are given up; then Deliver now settles it at once.
        let w = World::retired_with_a_message().await;
        sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (1, 1, 'deliver_now', 'user', '{}', 'unknown', 'then')").execute(w.db.pool()).await.unwrap();
        sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at, finished_at) VALUES (1, 1, 'stop', 'user', '{\"trigger\":\"settle_retired\",\"for\":{\"message\":true}}', 'unknown', 'then', 'then')")
            .execute(w.db.pool())
            .await
            .unwrap();
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "operation_unsettled"));
        assert_eq!(word(&w.runner.deliver_now(w.task, Actor::User).await.unwrap()), (State::Failed, "operation_unsettled"));
        assert_eq!(w.fake.commands(), [] as [String; 0]);
        assert_eq!(word(&w.runner.release(w.task, Actor::User).await.unwrap()), (State::Succeeded, "released"));
        assert_eq!(word(&w.runner.deliver_now(w.task, Actor::User).await.unwrap()), (State::Succeeded, "woke"));
        // A wake or an opening that is not settled refuses it as before.
        let w = World::retired_with_a_message().await;
        sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (1, 1, 'resume', 'user', '{\"tag\":\"fu-000000000000\"}', 'unknown', 'then')").execute(w.db.pool()).await.unwrap();
        assert_eq!(word(&w.runner.deliver_now(w.task, Actor::User).await.unwrap()), (State::Failed, "wake_unsettled"));
        assert_eq!(w.fake.commands(), [] as [String; 0]);
    }

    /// The user's Stop and a terminal on a session Claude Code retired:
    /// both were refused on that row, and left the user with nothing to do.
    /// A Stop stops it (the task on hold, as for any stop of the user's); a
    /// terminal settles it first, and then wakes it as it wakes any session
    /// that has no process.
    #[tokio::test]
    async fn the_users_stop_and_terminal_reach_a_session_claude_code_retired() {
        let w = started().await;
        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        let stopped = w.runner.stop(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&stopped), (State::Succeeded, "stopped"), "{stopped:?}");
        assert_eq!(w.fake.commands(), [format!("stop {}", short(SESSIONS[0]))]);
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks WHERE id = 1").await, 1);
        assert_eq!(registry::sight(registry::read(&w.fake.agents(None).await).as_ref(), SESSIONS[0]), Sight::NoProcess);

        let w = started().await;
        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        let (opened, asked) = w.open(w.task).await;
        let viewed = opened.expect("its terminal was refused");
        assert!(viewed.wakes && asked.is_some(), "a terminal on a settled session wakes it");
        assert_eq!(w.ops().await[1..], ["stop user succeeded settled", "attach user running "]);
        assert_eq!(w.fake.commands(), [format!("stop {}", short(SESSIONS[0]))]);
        // And one that could not be settled opens nothing.
        let w = started().await;
        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        w.fake.stops.lock().unwrap().push_back(Stop::NeverRuns);
        let refused = refusal(w.open(w.task).await);
        assert_eq!(word(&refused), (State::Failed, "not_run"), "{refused:?}");
        assert!(refused.text.ends_with("Its terminal was not opened"), "{}", refused.text);
        assert_eq!(w.attached().await, 0);
    }

    /// A session whose last turn an API error ended is alive and idle, with
    /// whatever work of its own that turn left running: Claude Code names
    /// none for such a turn. A message for it is kept and the session is NOT
    /// stopped for it by bot-hq itself, also when an older turn end had said
    /// that it was at rest (EYES-2, 2026-11-24: a command it left running
    /// must survive). The wait says the error and what lets the message go.
    /// It goes with a wake once Claude Code has retired the session, by the
    /// same settling as any retired session's; and at once with the user's
    /// Deliver now.
    #[tokio::test]
    async fn a_message_for_a_session_whose_last_turn_failed_waits_and_does_not_stop_it() {
        let (w, run) = at_rest().await;
        sqlx::query("UPDATE runs SET failed_turn_at = '2026-11-24T12:02:27.164Z', failed_turn_error = 'server_error' WHERE id = ?").bind(run).execute(w.db.pool()).await.unwrap();
        let (tag, report) = w.runner.follow_up(w.task, "The connection is back: go on.", Actor::Driver).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "waits_for_the_turn_end"), "{report:?}");
        for said in [
            "an API error (server_error) ended its last turn",
            "bot-hq does not stop the session for the message, except once its check finds that the API answers again and the session's record shows that nothing of its own is left running",
            "Else it goes with a wake once Claude Code retires the idle session by itself",
            // A failure from before this app began: its check times are passed over.
            "the 7 times at which bot-hq checks whether the API answers again have passed (this app made 0 of the checks)",
            "a Stop holds the task: the message then goes after the hold is released",
            "Deliver now, which ends any work the session still has running",
        ] {
            assert!(report.text.contains(said), "{}", report.text);
        }
        // Nothing was told to the session, at this pump or the next; the word of its rest is left as it was.
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "waits_for_the_turn_end"));
        assert!(w.fake.commands().is_empty(), "{:?}", w.fake.commands());
        assert_eq!((w.states().await, w.ops().await.len()), (vec!["queued 0".to_string()], 1));
        let why: Option<String> = w.one("SELECT waits_because FROM runs WHERE ended_at IS NULL").await;
        assert!(why.is_some_and(|why| why.starts_with("waits_for_the_turn_end: the session is idle: an API error (server_error)")));

        // Claude Code retires it, about an hour on: settled, and woken with the message.
        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        let report = w.runner.pump(w.task).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");
        assert_eq!(
            w.fake.commands(),
            [format!("stop {}", short(SESSIONS[0])), format!("resume {} in {}: [follow-up {tag} from the Driver] The connection is back: go on.", SESSIONS[0], w.checkout().display())]
        );

        // The user's Deliver now reaches it while it is alive, as it reaches any idle session.
        let (w, run) = at_rest().await;
        sqlx::query("UPDATE runs SET failed_turn_at = '2026-11-24T12:02:27.164Z', failed_turn_error = 'server_error' WHERE id = ?").bind(run).execute(w.db.pool()).await.unwrap();
        w.runner.follow_up(w.task, "Go on.", Actor::User).await.unwrap();
        let report = w.runner.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");

        // EYES-2 6f5d2f46. The look that reads the error takes the older word away
        // (`Rests::turn_failed`, as the watcher says it). When the session's record no longer
        // ends in the error, nothing of that word is back: the message still waits, with nothing
        // stopped, until a turn end heard after the error says "at rest" again.
        let (w, run) = at_rest().await;
        let later = chrono::Utc::now() + chrono::Duration::seconds(1);
        assert!(w.queue.rests().turn_failed(run, later));
        sqlx::query("UPDATE runs SET failed_turn_at = 't', failed_turn_error = 'server_error' WHERE id = ?").bind(run).execute(w.db.pool()).await.unwrap();
        assert_eq!(word(&w.runner.follow_up(w.task, "Go on.", Actor::User).await.unwrap().1), (State::Nothing, "waits_for_the_turn_end"));
        sqlx::query("UPDATE runs SET failed_turn_at = NULL, failed_turn_error = NULL WHERE id = ?").bind(run).execute(w.db.pool()).await.unwrap();
        let report = w.runner.pump(w.task).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "waits_for_the_turn_end"), "{report:?}");
        assert!(report.text.contains("nothing is known of its rest since something last happened to it"), "{}", report.text);
        assert!(w.fake.commands().is_empty(), "{:?}", w.fake.commands());
        w.told(Word::AtRest).await;
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));

        // The interleaving: a pump read the run before the error was on record, took the word and
        // wrote its try down; then the look reads the error. Nothing is stopped.
        let (w, run) = at_rest().await;
        let (reached, go_on) = (Arc::new(tokio::sync::Semaphore::new(0)), Arc::new(tokio::sync::Semaphore::new(0)));
        *w.runner.after_the_journal.lock().unwrap() = Some((Arc::clone(&reached), Arc::clone(&go_on)));
        let sending = tokio::spawn({
            let (runner, task) = (Arc::clone(&w.runner), w.task);
            async move { runner.follow_up(task, "Read this.", Actor::User).await.unwrap() }
        });
        reached.acquire().await.unwrap().forget();
        assert_eq!(w.ops().await[1..], ["deliver_now user running "]);
        assert!(w.queue.rests().turn_failed(run, chrono::Utc::now() + chrono::Duration::seconds(1)));
        sqlx::query("UPDATE runs SET failed_turn_at = 't', failed_turn_error = 'server_error' WHERE id = ?").bind(run).execute(w.db.pool()).await.unwrap();
        go_on.add_permits(1);
        let (_, report) = sending.await.unwrap();
        assert_eq!(word(&report), (State::Failed, "not_attempted"), "{report:?}");
        assert!(report.text.contains("its record showed a turn that an API error ended"), "{}", report.text);
        assert_eq!(w.fake.commands(), [] as [String; 0], "a session whose last turn failed was stopped on a word from before it");
        assert_eq!((w.ops().await[1..].to_vec(), w.states().await), (vec!["deliver_now user failed not_attempted".to_string()], vec!["queued 0".to_string()]));
    }

    /// EYES 93d43bc8. A settle stop whose answer was not known when the app
    /// went away is kept as it is at the next start: its time, which its
    /// looks are counted from, and its words.
    #[tokio::test]
    async fn a_start_of_the_app_keeps_a_settle_stop_that_is_not_known_as_it_was() {
        let w = World::retired_with_a_message().await;
        let hourly = w.hourly();
        w.fake.stops.lock().unwrap().push_back(Stop::ExitsWithAnError);
        assert_eq!(word(&hourly.pump(w.task).await.unwrap()), (State::Unknown, "outcome_unknown"));
        w.stops_ended_ago(2).await;
        let row = || async { sqlx::query_as::<_, (String, String, Option<String>)>("SELECT state, outcome, finished_at FROM ops WHERE kind = 'stop'").fetch_one(w.db.pool()).await.unwrap() };
        let before = row().await;
        let restarted = w.hourly();
        let (settled, later) = restarted.reconcile_at_boot().await.unwrap();
        assert!(later.is_empty());
        assert_eq!(row().await, before, "{settled:?}");
        assert!(before.1.contains("it ended with an error"), "{}", before.1);
        // Its looks go on from its own time: two hours after it ended, the second look is due.
        let waits = restarted.pump(w.task).await.unwrap();
        assert_eq!(word(&waits), (State::Nothing, "settle_unknown"), "{waits:?}");
        assert!(waits.text.contains("(look 3 of 7)"), "{}", waits.text);
    }

    /// EYES aa3e7da9. A wake or an opening that is not settled keeps a
    /// retired session from being woken on the word that the service is
    /// down, and keeps Deliver now from giving up a settle stop.
    #[tokio::test]
    async fn an_unsettled_wake_or_opening_keeps_a_settled_retired_session_from_a_second_wake() {
        for (kind, code) in [("resume", "wake_unsettled"), ("attach", "operation_unsettled")] {
            let w = World::retired_with_a_message().await;
            let hourly = w.hourly();
            w.fake.stops.lock().unwrap().push_back(Stop::ExitsWithAnError);
            assert_eq!(word(&hourly.pump(w.task).await.unwrap()), (State::Unknown, "outcome_unknown"));
            let run = w.run().await;
            sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, state, started_at) VALUES (?, ?, ?, 'user', 'unknown', ?)")
                .bind(w.task)
                .bind(run)
                .bind(kind)
                .bind(now())
                .execute(w.db.pool())
                .await
                .unwrap();
            // Deliver now keeps the earlier stop, and sends nothing.
            let refused = hourly.deliver_now(w.task, Actor::User).await.unwrap();
            assert_eq!(word(&refused), (State::Failed, code), "{kind}: {refused:?}");
            assert!(refused.text.contains("The earlier stop that has no known outcome is kept"), "{}", refused.text);
            let stop: String = w.one("SELECT state FROM ops WHERE kind = 'stop'").await;
            assert_eq!(stop, "unknown", "{kind}");
            // The service is down: the stop is settled by it, and nothing is woken.
            *w.fake.service.lock().unwrap() = Some(ServiceSays::DownWithNoWorkers);
            w.stops_ended_ago(1).await;
            let waits = hourly.pump(w.task).await.unwrap();
            assert_eq!(word(&waits), (State::Nothing, code), "{kind}: {waits:?}");
            assert_eq!(w.fake.commands(), [format!("stop {}", short(SESSIONS[0]))], "{kind}: a wake was sent");
        }
    }

    /// The prompt the recorded rows name ([`crate::native::transcript::recorded`]).
    const RECORDED_PROMPT: &str = "33333333-0000-4000-8000-000000000000";

    /// #189: a session whose last turn an API error (server_error) ended
    /// 1000 seconds ago, whose turn end before that said "at rest" for the
    /// prompt `rested` names, with a message waiting, and its record, whose
    /// failed turn holds `middle` between its prompt and the error. Returns
    /// the world, the run, the record's path and the failure's time.
    async fn failed_after_rest(rested: Option<&str>, middle: Vec<String>) -> (World, i64, PathBuf, String) {
        use crate::native::transcript::recorded::*;
        let w = started().await;
        w.show(SESSIONS[0], Shown::Idle);
        let run = w.run().await;
        let place = w.queue.rests().asking(run);
        assert!(w.queue.rests().publish_for(place, Word::AtRest, rested));
        let failed = chrono::Utc::now() - chrono::Duration::seconds(1000);
        let failed_at = failed.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        // The app was running when the turn failed: none of its check times is passed over.
        w.queue.api_checks().began_at(failed - chrono::Duration::seconds(1));
        sqlx::query("UPDATE runs SET failed_turn_at = ?, failed_turn_error = 'server_error' WHERE id = ?").bind(&failed_at).bind(run).execute(w.db.pool()).await.unwrap();
        let (_, report) = w.runner.follow_up(w.task, "Go on.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "waits_for_the_turn_end"), "{report:?}");
        let session = SESSIONS[0];
        let rows = [
            vec![prompt_row(session, "2026-11-24T11:00:00.000Z", "Do the task."), said_row(session, "2026-11-24T11:30:00.000Z", "Done."), turn_end_row(session, "2026-11-24T11:30:01.000Z")],
            vec![prompt_row(session, "2026-11-24T12:00:00.000Z", "Go on.")],
            middle,
            vec![api_error_row(session, &failed_at, json!("server_error"))],
        ]
        .concat();
        let record = w.path("record.jsonl");
        std::fs::write(&record, format!("{}\n", rows.join("\n"))).unwrap();
        w.fake.calls.lock().unwrap().clear();
        (w, run, record, failed_at)
    }

    /// Set the checks' schedule so that, for a failure 1000 seconds ago,
    /// exactly `n` of its times have passed.
    fn checks_passed(w: &World, n: usize) {
        let unit = 1000.0 / f64::from(crate::native::followups::API_CHECKS[n - 1]) * 0.98;
        w.queue.api_checks().set_unit(Duration::from_secs_f64(unit));
    }

    fn probe_fails() -> CliReply {
        CliReply { ran: Ran::Finished { code: Some(1) }, stdout: r#"{"type":"result","is_error":true,"api_error_status":529}"#.into(), stderr: String::new() }
    }

    fn probes(w: &World) -> Vec<String> {
        w.fake.calls().into_iter().filter(|call| call.starts_with("probe")).collect()
    }

    /// #189, the DRIVER's B (December 5). The API is checked on a schedule;
    /// while it fails, nothing is sent and the words say when it is checked
    /// again. Once it answers, a session whose turn before the error ended
    /// at rest and whose failed turn used no tool is stopped and woken with
    /// its message, once, on record as a delivery of bot-hq's own for the
    /// message's sender; no check follows a pass.
    #[tokio::test]
    async fn a_session_is_woken_once_the_api_answers_again_after_a_turn_that_used_no_tool() {
        let (w, run, record, failed_at) = failed_after_rest(Some(RECORDED_PROMPT), Vec::new()).await;
        // No time of the schedule has passed: nothing is checked.
        w.queue.api_checks().set_unit(Duration::from_secs(3600));
        assert!(w.runner.api_check(w.task, Some(record.clone())).await.unwrap().is_none());
        assert!(probes(&w).is_empty());

        checks_passed(&w, 1);
        w.fake.probes.lock().unwrap().push_back(probe_fails());
        let report = w.runner.api_check(w.task, Some(record.clone())).await.unwrap().expect("a check was due");
        assert_eq!(word(&report), (State::Nothing, "api_still_fails"), "{report:?}");
        assert!(report.text.contains("fails: 529") && report.text.contains("bot-hq checks again at") && report.text.contains("Deliver now delivers"), "{}", report.text);
        assert_eq!(w.fake.commands(), ["probe default"]);
        // Not due again until the next time of the schedule.
        assert!(w.runner.api_check(w.task, Some(record.clone())).await.unwrap().is_none());
        // Why the message waits says where the checks stand.
        let waits = w.runner.pump(w.task).await.unwrap();
        assert!(waits.text.contains("(check 2 of 7). The last check, at") && waits.text.contains("came to `fails: 529`"), "{}", waits.text);

        checks_passed(&w, 2);
        let report = w.runner.api_check(w.task, Some(record.clone())).await.unwrap().expect("a check was due");
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");
        assert!(report.text.starts_with("the API answers again (checked at") && report.text.contains("used no tool"), "{}", report.text);
        let tag: String = w.one("SELECT tag FROM follow_ups").await;
        assert_eq!(
            w.fake.commands()[1..],
            ["probe default".to_string(), format!("stop {}", short(SESSIONS[0])), format!("resume {} in {}: [follow-up {tag} from the user, through bot-hq] Go on.", SESSIONS[0], w.checkout().display())]
        );
        let payload: String = w.one("SELECT payload FROM ops WHERE kind = 'deliver_now'").await;
        assert_eq!(serde_json::from_str::<Value>(&payload).unwrap()["trigger"], "api_answers");
        assert_eq!(w.ops().await[1..], ["deliver_now user succeeded woke", "resume user succeeded woke"]);
        assert!(w.queue.api_checks().view(run, &failed_at).passed);
        // Nothing more is checked for this failure.
        checks_passed(&w, 7);
        assert!(w.runner.api_check(w.task, Some(record)).await.unwrap().is_none());
        assert_eq!(probes(&w).len(), 2);
    }

    /// #189. A failed turn is checked 7 times at most, whatever the checks
    /// come to; the last says it was the last.
    #[tokio::test]
    async fn the_api_is_checked_seven_times_for_a_failed_turn_and_no_more() {
        let (w, run, record, failed_at) = failed_after_rest(Some(RECORDED_PROMPT), Vec::new()).await;
        for n in 1..=7 {
            checks_passed(&w, n);
            w.fake.probes.lock().unwrap().push_back(if n == 4 { CliReply { ran: Ran::TimedOut, stdout: String::new(), stderr: String::new() } } else { probe_fails() });
            let report = w.runner.api_check(w.task, Some(record.clone())).await.unwrap().expect("a check was due");
            assert_eq!(word(&report), (State::Nothing, "api_still_fails"), "{report:?}");
            assert_eq!(report.text.contains("that was bot-hq's last check for this failure"), n == 7, "{}", report.text);
            if n == 4 {
                assert!(report.text.contains("fails: no answer in time"), "{}", report.text);
            }
        }
        assert!(w.runner.api_check(w.task, Some(record)).await.unwrap().is_none());
        assert_eq!(probes(&w).len(), 7);
        assert_eq!(w.queue.api_checks().view(run, &failed_at).next_at, None);
        let waits = w.runner.pump(w.task).await.unwrap();
        assert!(waits.text.contains("the 7 times at which bot-hq checks whether the API answers again have passed (this app made 7 of the checks)"), "{}", waits.text);
        assert!(w.fake.commands().iter().all(|call| call.starts_with("probe")), "{:?}", w.fake.commands());
    }

    /// #189, the DRIVER's two conditions. A pass bot-hq may not act on stops
    /// nothing, is said with why, and is told once to the app's journal: the
    /// failed turn used a tool; no turn end before it is known to have said
    /// "at rest" (as after a restart of the app); the one that did is not the
    /// turn end before the failure.
    #[tokio::test]
    async fn a_pass_stops_nothing_when_the_failed_turn_used_a_tool_or_its_rest_is_not_shown() {
        use crate::native::transcript::recorded::*;
        let tool = vec![
            ask_row(SESSIONS[0], "2026-11-24T12:00:10.000Z", "toolu_1", "Which?", &["A", "B"]),
            result_row(SESSIONS[0], "2026-11-24T12:00:20.000Z", "toolu_1", "A"),
        ];
        for (rested, middle, because) in [
            (Some(RECORDED_PROMPT), tool, "whether the failed turn used a tool is not known"),
            (None, Vec::new(), "what the turn end before the failure said of the session's rest is not known here"),
            (Some("44444444-0000-4000-8000-000000000000"), Vec::new(), "the turn end before the failure is not the one bot-hq heard say \"at rest\""),
        ] {
            let (w, run, record, failed_at) = failed_after_rest(rested, middle).await;
            let told: Arc<std::sync::Mutex<Vec<crate::native::area::ApiAnswersSeen>>> = Arc::default();
            w.queue.api_checks().tell_with(Arc::new({
                let told = Arc::clone(&told);
                move |seen| told.lock().unwrap().push(seen)
            }));
            checks_passed(&w, 1);
            let report = w.runner.api_check(w.task, Some(record.clone())).await.unwrap().expect("a check was due");
            assert_eq!(word(&report), (State::Nothing, "api_answers"), "{report:?}");
            assert!(report.text.contains(because) && report.text.ends_with("Deliver now delivers"), "{}", report.text);
            assert_eq!(w.fake.commands(), ["probe default"]);
            let seen = told.lock().unwrap().clone();
            assert_eq!(seen.len(), 1);
            assert_eq!((seen[0].run, seen[0].task, seen[0].failed_at.as_str(), seen[0].project.as_str()), (run, w.task, failed_at.as_str(), "pilot"));
            assert!(seen[0].because.contains(because), "{}", seen[0].because);
            // The words say it; the user's Deliver now delivers.
            let waits = w.runner.pump(w.task).await.unwrap();
            assert!(waits.text.contains("The last check, at") && waits.text.contains(&format!("was answered; bot-hq did not stop the session because {because}")), "{}", waits.text);
            assert!(waits.text.ends_with("; Deliver now delivers"), "{}", waits.text);
            assert!(w.queue.api_checks().view(run, &failed_at).not_acted.is_some_and(|why| why.contains(because)));
            assert_eq!(word(&w.runner.deliver_now(w.task, Actor::User).await.unwrap()), (State::Succeeded, "woke"));
        }
        // With no record found, nothing is stopped either.
        let (w, _, _, _) = failed_after_rest(Some(RECORDED_PROMPT), Vec::new()).await;
        checks_passed(&w, 1);
        let report = w.runner.api_check(w.task, None).await.unwrap().expect("a check was due");
        assert_eq!(word(&report), (State::Nothing, "api_answers"), "{report:?}");
        assert!(report.text.contains("the session's record was not found"), "{}", report.text);
        assert_eq!(w.fake.commands(), ["probe default"]);
    }

    /// EYES b7d979d5. The pass is asked again once the list has been read
    /// and the try written down, right before the stop: a turn that went on
    /// in the record, a hold or a pause meanwhile stops nothing, with the
    /// session still shown idle and the failure still on the run.
    #[tokio::test]
    async fn a_pass_is_asked_again_right_before_the_stop() {
        use crate::native::transcript::recorded::*;
        for (change, code) in [("record", "not_shown"), ("hold", "held"), ("pause", "project_paused")] {
            let (w, run, record, failed_at) = failed_after_rest(Some(RECORDED_PROMPT), Vec::new()).await;
            checks_passed(&w, 1);
            let (reached, go_on) = (Arc::new(tokio::sync::Semaphore::new(0)), Arc::new(tokio::sync::Semaphore::new(0)));
            *w.runner.after_the_journal.lock().unwrap() = Some((Arc::clone(&reached), Arc::clone(&go_on)));
            let checking = tokio::spawn({
                let (runner, task, record) = (Arc::clone(&w.runner), w.task, record.clone());
                async move { runner.api_check(task, Some(record)).await.unwrap() }
            });
            reached.acquire().await.unwrap().forget();
            match change {
                "record" => {
                    let rows = [prompt_row(SESSIONS[0], "2026-11-24T13:00:00.000Z", "Go on."), ask_row(SESSIONS[0], "2026-11-24T13:00:10.000Z", "toolu_2", "Which?", &["A", "B"])];
                    let mut file = std::fs::OpenOptions::new().append(true).open(&record).unwrap();
                    std::io::Write::write_all(&mut file, format!("{}\n", rows.join("\n")).as_bytes()).unwrap();
                }
                "hold" => {
                    sqlx::query("UPDATE tasks SET hold = 1").execute(w.db.pool()).await.unwrap();
                }
                _ => {
                    sqlx::query("UPDATE projects_native SET paused_at = '2026-12-05T16:00:00.000Z', paused_by = 'user'").execute(w.db.pool()).await.unwrap();
                }
            }
            go_on.add_permits(1);
            let report = checking.await.unwrap().expect("a check was due");
            assert_eq!(word(&report), (State::Failed, code), "{change}: {report:?}");
            assert!(report.text.contains("Nothing was stopped"), "{}", report.text);
            assert_eq!(w.fake.commands(), ["probe default"], "{change}: the session was stopped");
            let stands: String = w.one(&format!("SELECT failed_turn_at FROM runs WHERE id = {run}")).await;
            assert_eq!(stands, failed_at);
            assert_eq!(w.ops().await.last().unwrap(), &format!("deliver_now user failed {code}"));
        }
    }

    /// #189. What holds a message back is asked again after the check, right
    /// before the act: a hold, an open view, another failure, a session no
    /// longer idle. And a run that is not one to check now is not checked:
    /// on hold, or with no message waiting. The check asks the model the
    /// session last reported, else the one its start asked for.
    #[tokio::test]
    async fn a_pass_is_acted_on_only_as_things_stand_right_before_the_act() {
        for (change, code) in [
            ("UPDATE tasks SET hold = 1", "held"),
            ("UPDATE runs SET attached = 1", "open_in_a_view"),
            ("UPDATE runs SET failed_turn_at = '2026-11-24T13:00:00.000Z'", "turn_moved_on"),
            ("UPDATE follow_ups SET state = 'cancelled'", "nothing_waiting"),
        ] {
            let (w, _, record, _) = failed_after_rest(Some(RECORDED_PROMPT), Vec::new()).await;
            checks_passed(&w, 1);
            *w.fake.probe_then.lock().unwrap() = Some(change);
            let report = w.runner.api_check(w.task, Some(record)).await.unwrap().expect("a check was due");
            assert_eq!(word(&report), (State::Nothing, code), "{change}: {report:?}");
            assert_eq!(w.fake.commands(), ["probe default"], "{change}");
        }
        let (w, _, record, _) = failed_after_rest(Some(RECORDED_PROMPT), Vec::new()).await;
        checks_passed(&w, 1);
        w.show(SESSIONS[0], Shown::Working);
        let report = w.runner.api_check(w.task, Some(record)).await.unwrap().expect("a check was due");
        assert_eq!(word(&report), (State::Nothing, "not_idle"), "{report:?}");
        assert_eq!(w.fake.commands(), ["probe default"]);

        // Not one to check now.
        for change in ["UPDATE tasks SET hold = 1", "UPDATE follow_ups SET state = 'cancelled'", "UPDATE runs SET failed_turn_error = 'billing_error'"] {
            let (w, _, record, _) = failed_after_rest(Some(RECORDED_PROMPT), Vec::new()).await;
            checks_passed(&w, 1);
            sqlx::query(change).execute(w.db.pool()).await.unwrap();
            assert!(w.runner.api_check(w.task, Some(record)).await.unwrap().is_none(), "{change}");
            assert!(probes(&w).is_empty(), "{change}");
        }

        // The model the check asks.
        let (w, run, record, failed_at) = failed_after_rest(Some(RECORDED_PROMPT), Vec::new()).await;
        sqlx::query("UPDATE runs SET model_asked = 'opus' WHERE id = ?").bind(run).execute(w.db.pool()).await.unwrap();
        for (n, seen) in [(1, None), (2, Some("claude-opus-5-5"))] {
            if let Some(seen) = seen {
                sqlx::query("UPDATE runs SET model_seen = ? WHERE id = ?").bind(seen).bind(run).execute(w.db.pool()).await.unwrap();
            }
            checks_passed(&w, n);
            w.fake.probes.lock().unwrap().push_back(probe_fails());
            let report = w.runner.api_check(w.task, Some(record.clone())).await.unwrap().expect("a check was due");
            assert!(report.text.contains(if seen.is_some() { "on claude-opus-5-5, as its record last reported" } else { "on opus, as its start asked" }), "{}", report.text);
        }
        assert_eq!(probes(&w), ["probe opus", "probe claude-opus-5-5"]);
        assert_eq!(w.queue.api_checks().view(run, &failed_at).done, 2);
    }

    /// A world with three tasks whose sessions are working, idle and waiting
    /// for an answer, and a fourth whose session has no process.
    async fn four_sessions() -> (World, [i64; 4]) {
        let w = started().await;
        sqlx::query("UPDATE projects_native SET max_running = 8").execute(w.db.pool()).await.unwrap();
        let mut tasks = [w.task, 0, 0, 0];
        for (nth, how) in [(1, Shown::Idle), (2, Shown::Waiting), (3, Shown::NoProcess)] {
            tasks[nth] = w.new_task(nth as i64 + 1, "agreed").await;
            let report = w.runner.start(tasks[nth], "brief", Actor::Driver).await.unwrap();
            assert_eq!(word(&report), (State::Succeeded, "started"), "{report:?}");
            w.show(SESSIONS[nth], how);
        }
        w.long_ago().await;
        w.fake.calls.lock().unwrap().clear();
        (w, tasks)
    }

    async fn pause_of(w: &World) -> (Option<String>, Option<String>) {
        sqlx::query_as("SELECT paused_at, paused_by FROM projects_native WHERE project = 'pilot'").fetch_one(w.db.pool()).await.unwrap()
    }

    async fn owed(w: &World) -> Vec<i64> {
        sqlx::query_scalar("SELECT resume_owed FROM runs ORDER BY id").fetch_all(w.db.pool()).await.unwrap()
    }

    /// The user's pause of a project, for a change of network: every session
    /// of its tasks that is alive is stopped, the idle one too (it may have
    /// a command running), with no hold put on any task; what was at work
    /// is marked to be continued, BEFORE its stop is sent. While the project
    /// is paused nothing in it is started, woken, delivered or opened in a
    /// terminal. Resume takes the pause off and continues, once, exactly
    /// the sessions that were interrupted, each told so by bot-hq itself: a
    /// session that waited for an answer is told that it got none.
    #[tokio::test]
    async fn a_pause_stops_every_live_session_and_a_resume_continues_what_was_interrupted() {
        let (w, tasks) = four_sessions().await;
        // What is on the runs when each stop is sent: the mark is there before the session is told.
        let paused = w.runner.pause("pilot", Actor::User, false).await.unwrap();
        assert!(paused.newly && paused.since.is_some() && paused.by.as_deref() == Some("user"), "{paused:?}");
        assert_eq!(
            paused.sessions.iter().map(|one| (one.number, one.outcome, one.resumes)).collect::<Vec<_>>(),
            [(1, "stopped", true), (2, "stopped", false), (3, "stopped", true), (4, "no_process", false)],
            "{paused:?}"
        );
        assert!(paused.quiet());
        assert!(paused.sessions[1].text.contains("it was idle, and stays asleep until something is sent to it"), "{}", paused.sessions[1].text);
        assert_eq!(w.fake.commands(), [0, 1, 2].map(|nth| format!("stop {}", short(SESSIONS[nth]))));
        assert_eq!(owed(&w).await, [1, 0, 2, 0]);
        assert_eq!(pause_of(&w).await.1.as_deref(), Some("user"));
        // On record as stops under whoever paused, told apart by their payload; and no task is on hold.
        let stops: Vec<(String, String, String)> = sqlx::query_as("SELECT requested_by, state, payload FROM ops WHERE kind = 'stop' ORDER BY id").fetch_all(w.db.pool()).await.unwrap();
        assert_eq!(stops.len(), 3);
        for ((by, state, payload), was) in stops.iter().zip(["working", "idle", "waiting"]) {
            let payload: Value = serde_json::from_str(payload).unwrap();
            assert_eq!((by.as_str(), state.as_str(), payload["trigger"].as_str(), payload["was"].as_str()), ("user", "succeeded", Some("pause"), Some(was)));
        }
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM tasks WHERE hold = 1").await, 0);
        for nth in 0..3 {
            assert_eq!(registry::sight(registry::read(&w.fake.agents(None).await).as_ref(), SESSIONS[nth]), Sight::NoProcess);
        }

        // While it is paused: a message is kept, and wakes nothing.
        w.fake.calls.lock().unwrap().clear();
        let (kept, report) = w.runner.follow_up(tasks[1], "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "project_paused"), "{report:?}");
        assert!(report.text.contains("The message is kept"), "{}", report.text);
        // Deliver now is refused, and stops nothing; a terminal is refused; a start is refused.
        let refused = w.runner.deliver_now(tasks[1], Actor::User).await.unwrap();
        assert_eq!(word(&refused), (State::Failed, "project_paused"), "{refused:?}");
        assert_eq!(word(&refusal(w.open(tasks[0]).await)), (State::Nothing, "project_paused"));
        let fifth = w.new_task(5, "agreed").await;
        let report = w.runner.start(fifth, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "project_paused"), "{report:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0]);
        // Paused again: nothing more to stop, and the marks stay as they were.
        let again = w.runner.pause("pilot", Actor::Driver, false).await.unwrap();
        assert!(!again.newly && again.by.as_deref() == Some("user") && again.quiet(), "{again:?}");
        assert_eq!(again.sessions.iter().map(|one| one.outcome).collect::<Vec<_>>(), ["no_process"; 4]);
        assert_eq!((w.fake.commands(), owed(&w).await), (vec![], vec![1, 0, 2, 0]));

        // Resume: the pause off, the two that were interrupted continued, each once, by bot-hq's own word.
        let resumed = w.runner.resume("pilot", Actor::User, false).await.unwrap();
        assert!(resumed.resumed && resumed.why.is_none(), "{resumed:?}");
        assert_eq!(resumed.continued.iter().map(|one| one.number).collect::<Vec<_>>(), [1, 3]);
        assert_eq!((pause_of(&w).await, owed(&w).await), ((None, None), vec![0, 0, 0, 0]));
        let commands = w.fake.commands();
        let woke = |nth: usize| commands.iter().find(|command| command.starts_with(&format!("resume {} ", SESSIONS[nth]))).cloned().unwrap_or_else(|| panic!("session {nth} was not woken: {commands:?}"));
        assert!(woke(0).contains(&format!("[follow-up {} from bot-hq itself, not the user] The user paused this project while you were working, and has resumed it.", resumed.continued[0].tag)), "{}", woke(0));
        assert!(woke(2).contains("while you were waiting for an answer, and has resumed it. Your question was not answered"), "{}", woke(2));
        // The message that waited through the pause goes too, to the session that was idle; nothing else is woken.
        assert!(woke(1).contains(&format!("[follow-up {kept} from the user, through bot-hq] Also update the README.")), "{}", woke(1));
        assert_eq!(commands.len(), 3, "{commands:?}");
        // On record under who resumed.
        let by: Vec<String> = sqlx::query_scalar("SELECT from_actor FROM follow_ups WHERE by_bot_hq = 'resume_after_pause' ORDER BY id").fetch_all(w.db.pool()).await.unwrap();
        assert_eq!(by, ["user", "user"]);
        // Asked again: it is not paused, and nothing is continued a second time.
        w.fake.calls.lock().unwrap().clear();
        let again = w.runner.resume("pilot", Actor::User, false).await.unwrap();
        assert_eq!((again.resumed, again.why, again.continued.len()), (false, Some("not_paused"), 0));
        assert_eq!(w.fake.commands(), [] as [String; 0]);
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM follow_ups WHERE by_bot_hq = 'resume_after_pause'").await, 2);
    }

    /// What a pause does not confirm (EYES-2 2c8abfb2): a session with
    /// something unsettled; one the list does not tell, or does not list;
    /// one that was set going a moment ago and may not show yet; one whose
    /// terminal's client would not end. What a retirement leaves is settled
    /// with Claude Code's own stop before it is called stopped. A stop that
    /// could not be run interrupted nothing, and leaves no mark; one whose
    /// outcome is not known keeps it.
    #[tokio::test]
    async fn a_pause_confirms_only_what_it_has_evidence_for() {
        // Something unsettled for the session: nothing is told to it, and it is not confirmed.
        let w = started().await;
        w.long_ago().await;
        sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (1, 1, 'resume', 'user', '{\"tag\":\"fu-000000000001\",\"offer\":1}', 'unknown', 'then')").execute(w.db.pool()).await.unwrap();
        let paused = w.runner.pause("pilot", Actor::User, false).await.unwrap();
        assert_eq!((paused.sessions[0].outcome, paused.quiet(), w.fake.commands().len()), ("not_confirmed", false, 0), "{paused:?}");
        assert!(paused.sessions[0].text.starts_with("a wake of this session was begun and is not settled"), "{}", paused.sessions[0].text);

        // The list does not tell, or has no row for it: nothing is told to it, and nothing is confirmed.
        let w = started().await;
        w.long_ago().await;
        w.show_unsaid(SESSIONS[0]);
        let paused = w.runner.pause("pilot", Actor::User, false).await.unwrap();
        assert_eq!((paused.sessions[0].outcome, paused.quiet(), w.fake.commands().len(), owed(&w).await), ("not_known", false, 0, vec![0]), "{paused:?}");
        w.show(SESSIONS[0], Shown::Absent);
        let paused = w.runner.pause("pilot", Actor::User, false).await.unwrap();
        assert_eq!((paused.sessions[0].outcome, paused.quiet(), w.fake.commands().len()), ("not_confirmed", false, 0), "{paused:?}");
        assert!(paused.sessions[0].text.contains("does not say whether a worker of it runs"), "{}", paused.sessions[0].text);

        // Shown stopped, but started or woken a moment ago: its process may not show yet.
        let w = World::settling(Duration::from_secs(3600)).await;
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.fake.calls.lock().unwrap().clear();
        w.show(SESSIONS[0], Shown::NoProcess);
        let paused = w.runner.pause("pilot", Actor::User, false).await.unwrap();
        assert_eq!((paused.sessions[0].outcome, paused.quiet(), w.fake.commands().len()), ("not_confirmed", false, 0), "{paused:?}");
        assert!(paused.sessions[0].text.contains("may not show its process yet"), "{}", paused.sessions[0].text);
        // Long enough ago, the same row is evidence.
        w.long_ago().await;
        let paused = w.runner.pause("pilot", Actor::User, false).await.unwrap();
        assert_eq!((paused.sessions[0].outcome, paused.quiet()), ("no_process", true), "{paused:?}");

        // What a retirement leaves: settled with Claude Code's own stop, and then seen stopped.
        let w = started().await;
        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        let paused = w.runner.pause("pilot", Actor::User, false).await.unwrap();
        assert_eq!((paused.sessions[0].outcome, paused.quiet(), owed(&w).await), ("no_process", true, vec![0]), "{paused:?}");
        assert_eq!(w.fake.commands(), [format!("stop {}", short(SESSIONS[0]))]);
        assert_eq!(registry::sight(registry::read(&w.fake.agents(None).await).as_ref(), SESSIONS[0]), Sight::NoProcess);
        // One that could not be settled is not confirmed.
        let w = started().await;
        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        w.fake.stops.lock().unwrap().push_back(Stop::NeverRuns);
        let paused = w.runner.pause("pilot", Actor::User, false).await.unwrap();
        assert_eq!((paused.sessions[0].outcome, paused.quiet()), ("not_confirmed", false), "{paused:?}");

        // Its terminal is closed first, whatever the list shows of it; a client that does not end
        // can still wake it, so nothing is confirmed, stopped or not.
        for stopped_row in [false, true] {
            let w = started().await;
            w.long_ago().await;
            let views = w.views(Seen::StillRuns);
            assert!(w.open(w.task).await.0.is_ok());
            if stopped_row {
                w.show(SESSIONS[0], Shown::NoProcess);
                w.long_ago().await;
            }
            let paused = w.runner.pause("pilot", Actor::User, false).await.unwrap();
            assert_eq!((paused.sessions[0].outcome, paused.quiet()), ("not_confirmed", false), "{stopped_row}: {paused:?}");
            assert!(paused.sessions[0].text.contains("its terminal's client has not ended, and can still wake it"), "{}", paused.sessions[0].text);
            assert_eq!(views.asked(), ["see out 1 1"], "{stopped_row}");
        }
        // A client that ends: its view's end is written, and what the list shows then is confirmed.
        let w = started().await;
        w.long_ago().await;
        let views = w.views(Seen::Ended { left_by_itself: true });
        assert!(w.open(w.task).await.0.is_ok());
        let paused = w.runner.pause("pilot", Actor::User, false).await.unwrap();
        assert_eq!((paused.sessions[0].outcome, paused.quiet(), w.attached().await), ("stopped", true, 0), "{paused:?}");
        assert_eq!(views.asked(), ["see out 1 1", "give up 1 1"]);
        // One that had to be ended by force leaves its opening not settled, as it does for a Stop:
        // nothing is told to the session, and nothing is confirmed, until that is given up.
        let w = started().await;
        w.long_ago().await;
        w.views(Seen::Ended { left_by_itself: false });
        assert!(w.open(w.task).await.0.is_ok());
        let paused = w.runner.pause("pilot", Actor::User, false).await.unwrap();
        assert_eq!((paused.sessions[0].outcome, paused.quiet(), w.fake.commands().len()), ("not_confirmed", false, 0), "{paused:?}");
        assert!(paused.sessions[0].text.starts_with("an opening in a terminal of this session was begun and is not settled"), "{}", paused.sessions[0].text);

        // A stop that could not be run interrupted nothing: no mark. One whose outcome is not known keeps it.
        for (stop, outcome, mark) in [(Stop::NeverRuns, "not_stopped", 0), (Stop::TimesOutAndTheSessionGoesOn, "not_confirmed", 1), (Stop::ChangesNothing, "not_confirmed", 1)] {
            let w = started().await;
            w.long_ago().await;
            w.fake.stops.lock().unwrap().push_back(stop);
            let paused = w.runner.pause("pilot", Actor::User, false).await.unwrap();
            assert_eq!((paused.sessions[0].outcome, paused.quiet(), owed(&w).await), (outcome, false, vec![mark]), "{paused:?}");
        }
        // The mark and the stop's journal are one change, written at the last look before the
        // stop: a session seen idle at that look has none (EYES-2 edac263c).
        let w = started().await;
        w.long_ago().await;
        w.show(SESSIONS[0], Shown::Idle);
        sqlx::query("UPDATE runs SET resume_owed = 1").execute(w.db.pool()).await.unwrap();
        let paused = w.runner.pause("pilot", Actor::User, false).await.unwrap();
        assert_eq!((paused.sessions[0].outcome, paused.sessions[0].resumes, owed(&w).await), ("stopped", false, vec![0]), "{paused:?}");

        // "Resume all" resumes what "pause all" paused, and leaves a project paused by itself as it is.
        let w = started().await;
        w.long_ago().await;
        w.runner.pause("pilot", Actor::User, false).await.unwrap();
        let left = w.runner.resume("pilot", Actor::User, true).await.unwrap();
        assert_eq!((left.resumed, left.why, pause_of(&w).await.1.as_deref()), (false, Some("paused_by_itself"), Some("user")));
        w.runner.resume("pilot", Actor::User, false).await.unwrap();
        let all = w.runner.pause("pilot", Actor::User, true).await.unwrap();
        assert_eq!(all.by.as_deref(), Some("user:all"));
        assert!(w.runner.resume("pilot", Actor::User, true).await.unwrap().resumed);
        // A project that is not known is an error, not a pause.
        assert!(w.runner.pause("nowhere", Actor::User, false).await.is_err());
    }

    /// EYES-2 f6769e20. "Answer this question and stop", sent while the
    /// project is paused: at the resume that message is what sets the
    /// interrupted session going, and bot-hq queues no "continue" of its own
    /// beside it, so the session's turn end hands nothing over and no second
    /// turn is spurred. Sent right after a resume whose continue still waits
    /// (the project was at its limit), it takes that continue's place.
    #[tokio::test]
    async fn a_message_sent_during_a_pause_is_what_continues_the_session_and_no_continue_is_added() {
        let w = started().await;
        w.long_ago().await;
        let paused = w.runner.pause("pilot", Actor::User, false).await.unwrap();
        assert_eq!((paused.sessions[0].outcome, paused.sessions[0].resumes, owed(&w).await), ("stopped", true, vec![1]));
        let (mine, kept) = w.runner.follow_up(w.task, "Answer this question and stop: which file was it?", Actor::User).await.unwrap();
        assert_eq!(word(&kept), (State::Nothing, "project_paused"));
        w.fake.calls.lock().unwrap().clear();
        let resumed = w.runner.resume("pilot", Actor::User, false).await.unwrap();
        assert!(resumed.resumed && resumed.continued.is_empty() && resumed.kept.is_empty(), "{resumed:?}");
        assert_eq!(w.fake.commands(), [format!("resume {} in {}: [follow-up {mine} from the user, through bot-hq] Answer this question and stop: which file was it?", SESSIONS[0], w.checkout().display())]);
        assert_eq!(owed(&w).await, [0]);
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM follow_ups").await, 1, "a continue of bot-hq's own was queued beside the user's message");
        // The session answers, and its turn ends: nothing more is handed to it.
        w.show(SESSIONS[0], Shown::Idle);
        assert!(!w.a_turn_end_is_given().await, "the session was told to continue after it was asked to stop");
        // Asked again, by the watcher's later looks: nothing is queued.
        w.runner.pump(w.task).await.unwrap();
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM follow_ups").await, 1);

        // A continue that could not go at the resume (the project is at its limit) still waits;
        // the user's message then takes its place.
        let w = started().await;
        w.long_ago().await;
        w.runner.pause("pilot", Actor::User, false).await.unwrap();
        sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
        let other = w.new_task(2, "running").await;
        sqlx::query("INSERT INTO runs (task_id, name_tag, claude_session_id, short_id, started_at, recovered_to) VALUES (?, 'bhq-pilot-t2-r1-0b0b', ?, ?, 'then', 'then')").bind(other).bind(SESSIONS[1]).bind(short(SESSIONS[1])).execute(w.db.pool()).await.unwrap();
        w.fake.show(SESSIONS[1], Some("bhq-pilot-t2-r1-0b0b"), Shown::Working, &w.checkout().join(".claude/worktrees/b-task"));
        w.fake.calls.lock().unwrap().clear();
        sqlx::query("UPDATE projects_native SET paused_at = NULL, paused_by = NULL").execute(w.db.pool()).await.unwrap();
        let report = w.runner.pump(w.task).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "at_capacity"), "{report:?}");
        let own: Vec<(String, String)> = sqlx::query_as("SELECT tag, state FROM follow_ups WHERE by_bot_hq = 'resume_after_pause'").fetch_all(w.db.pool()).await.unwrap();
        assert_eq!(own.iter().map(|(_, state)| state.as_str()).collect::<Vec<_>>(), ["queued"]);
        let (mine, _) = w.runner.follow_up(w.task, "Answer this question and stop.", Actor::Driver).await.unwrap();
        let states: Vec<(String, String)> = sqlx::query_as("SELECT tag, state FROM follow_ups ORDER BY id").fetch_all(w.db.pool()).await.unwrap();
        assert_eq!(states, [(own[0].0.clone(), "cancelled".to_string()), (mine, "queued".to_string())]);
        assert!(w.fake.commands().is_empty(), "{:?}", w.fake.commands());
    }

    /// EYES-2 33fab4ca. A resume forgets nothing it cannot tell: a marked
    /// session whose state the list does not say, or whose stop is not
    /// settled, keeps its mark, says why, and is continued by a later look,
    /// exactly once. One that is alive after all was not interrupted: its
    /// mark goes, with no message. A held task keeps its mark until the hold
    /// is taken off; a task that is finished with loses it.
    #[tokio::test]
    async fn a_resume_keeps_what_it_cannot_tell_and_continues_it_once_it_can() {
        async fn marked(mark: i64) -> World {
            let w = started().await;
            w.long_ago().await;
            sqlx::query("UPDATE projects_native SET paused_at = 'then', paused_by = 'driver'").execute(w.db.pool()).await.unwrap();
            sqlx::query("UPDATE runs SET resume_owed = ?").bind(mark).execute(w.db.pool()).await.unwrap();
            sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (1, 1, 'stop', 'driver', '{\"trigger\":\"pause\",\"was\":\"working\"}', 'succeeded', 'then')").execute(w.db.pool()).await.unwrap();
            w.fake.calls.lock().unwrap().clear();
            w
        }
        let wakes = |w: &World| w.fake.commands().iter().filter(|command| command.starts_with("resume ")).count();
        let own = |w: &World| {
            let db = w.db.clone();
            async move { sqlx::query_as::<_, (String, String)>("SELECT from_actor, state FROM follow_ups WHERE by_bot_hq = 'resume_after_pause' ORDER BY id").fetch_all(db.pool()).await.unwrap() }
        };

        // Not told by the list at the resume (a gap while the network changes): kept, with why.
        for gap in [Evidence::Unread, Evidence::Unclear, Evidence::Gone] {
            let w = marked(1).await;
            w.shows(gap);
            let resumed = w.runner.resume("pilot", Actor::User, false).await.unwrap();
            assert!(resumed.resumed && resumed.continued.is_empty(), "{gap:?}: {resumed:?}");
            assert_eq!((resumed.kept.iter().map(|one| one.number).collect::<Vec<_>>(), owed(&w).await, wakes(&w), pause_of(&w).await.0), (vec![1], vec![1], 0, None), "{gap:?}");
            assert!(resumed.kept[0].why.starts_with("resume_owed: a pause interrupted this session, and it is not continued yet: "), "{}", resumed.kept[0].why);
            // Asked about again, as the watcher asks: still kept; then the list shows it stopped, and it is continued, once.
            assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "resume_owed"), "{gap:?}");
            w.fake.unreadable.store(false, Ordering::SeqCst);
            w.show(SESSIONS[0], Shown::NoProcess);
            assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"), "{gap:?}");
            assert_eq!((owed(&w).await, wakes(&w)), (vec![0], 1), "{gap:?}");
            assert_eq!(own(&w).await, [("driver".to_string(), "claimed".to_string())], "{gap:?}: on record under who paused");
            assert_eq!(word(&w.runner.pump(w.task).await.unwrap()).1, "nothing_waiting", "{gap:?}");
            assert_eq!((own(&w).await.len(), wakes(&w)), (1, 1), "{gap:?}");
        }

        // The app went away while the pause's stop was under way: the stop is not settled when the
        // next app resumes. Kept; and once the stop is settled (it had stopped the session), continued once.
        let w = marked(2).await;
        sqlx::query("UPDATE ops SET state = 'running' WHERE kind = 'stop'").execute(w.db.pool()).await.unwrap();
        w.show(SESSIONS[0], Shown::NoProcess);
        let reborn = w.restarted(Duration::ZERO);
        reborn.reconcile().await.unwrap();
        let resumed = reborn.resume("pilot", Actor::User, false).await.unwrap();
        assert_eq!((resumed.continued.len(), resumed.kept.len(), owed(&w).await, wakes(&w)), (0, 1, vec![2], 0), "{resumed:?}");
        assert!(resumed.kept[0].why.contains("the stop that the pause sent to it is not settled"), "{}", resumed.kept[0].why);
        sqlx::query("UPDATE ops SET state = 'succeeded' WHERE kind = 'stop'").execute(w.db.pool()).await.unwrap();
        assert_eq!(word(&reborn.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));
        assert!(w.fake.commands().iter().any(|command| command.contains("while you were waiting for an answer")), "{:?}", w.fake.commands());
        reborn.pump(w.task).await.unwrap();
        assert_eq!((owed(&w).await, wakes(&w), own(&w).await.len()), (vec![0], 1, 1));

        // Alive after all (the stop never reached it), or retired at a prompt since (it had gone on
        // by itself): not interrupted. The mark goes, and nothing is queued.
        for alive in [Evidence::Alive(Shown::Working), Evidence::Alive(Shown::Idle), Evidence::Retired] {
            let w = marked(1).await;
            w.shows(alive);
            let resumed = w.runner.resume("pilot", Actor::User, false).await.unwrap();
            assert_eq!((resumed.resumed, resumed.continued.len(), resumed.kept.len(), owed(&w).await, w.fake.commands().len(), own(&w).await.len()), (true, 0, 0, vec![0], 0, 0), "{alive:?}");
        }
        // On hold: kept until the hold is taken off, then continued. Finished with: the mark goes.
        let w = marked(1).await;
        w.show(SESSIONS[0], Shown::NoProcess);
        sqlx::query("UPDATE tasks SET hold = 1").execute(w.db.pool()).await.unwrap();
        let resumed = w.runner.resume("pilot", Actor::User, false).await.unwrap();
        assert_eq!((resumed.kept.len(), owed(&w).await, wakes(&w)), (1, vec![1], 0), "{resumed:?}");
        sqlx::query("UPDATE tasks SET hold = 0").execute(w.db.pool()).await.unwrap();
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));
        assert_eq!((owed(&w).await, wakes(&w)), (vec![0], 1));
        for finished in ["done", "dropped"] {
            let w = marked(1).await;
            w.show(SESSIONS[0], Shown::NoProcess);
            sqlx::query("UPDATE tasks SET status = ?").bind(finished).execute(w.db.pool()).await.unwrap();
            let resumed = w.runner.resume("pilot", Actor::User, false).await.unwrap();
            assert_eq!((resumed.continued.len(), resumed.kept.len(), owed(&w).await, w.fake.commands().len()), (0, 0, vec![0], 0), "{finished}");
        }
        // While the project is paused a mark is only kept, whoever asks.
        let w = marked(1).await;
        w.show(SESSIONS[0], Shown::NoProcess);
        let report = w.runner.pump(w.task).await.unwrap();
        assert_eq!((word(&report), owed(&w).await, wakes(&w)), ((State::Nothing, "resume_owed"), vec![1], 0), "{report:?}");
        assert!(report.text.ends_with("the project is paused"), "{}", report.text);
    }

    /// A start that may wait, asked while its project is paused, waits as a
    /// request and is not launched by a try, however much room there is;
    /// the try after the resume launches it.
    #[tokio::test]
    async fn a_start_that_may_wait_waits_through_a_pause_and_is_launched_after_the_resume() {
        use deferred::Tried;
        let brief = |_task: i64| async { Ok(crate::native::tasks::AtLaunch::Brief("brief".into())) };
        let w = World::new().await;
        w.runner.pause("pilot", Actor::User, false).await.unwrap();
        let waits = w.runner.start_when(w.task, "brief", Actor::Driver, Default::default(), None, WhenBusy::Wait).await.unwrap();
        assert_eq!(waits.state, State::Waiting, "{waits:?}");
        assert!(waits.text.contains("The project is paused"), "{}", waits.text);
        let why: String = w.one("SELECT waits_because FROM start_requests").await;
        assert_eq!(why, "project_paused");
        let tried = w.runner.try_waiting(1, brief).await.unwrap();
        assert!(matches!(&tried, Tried::Waits { code, .. } if code == "project_paused"), "{tried:?}");
        assert!(w.fake.commands().is_empty(), "{:?}", w.fake.commands());
        assert!(w.runner.resume("pilot", Actor::User, false).await.unwrap().resumed);
        let Tried::Launched(report) = w.runner.try_waiting(1, brief).await.unwrap() else { panic!("not launched after the resume") };
        assert_eq!(word(&report), (State::Succeeded, "started"), "{report:?}");
    }

    /// EYES-2, 2026-11-24: a start, a wake or a terminal that had passed its
    /// own look at the pause holds the project's turn until its session
    /// shows. A pause asked meanwhile is on record at once, waits for that
    /// turn, and then stops that session too: nothing launches behind a
    /// pause that said the project was quiet. And a resume asked while the
    /// pause is still stopping comes after it, and continues what it
    /// interrupted.
    #[tokio::test]
    async fn a_pause_waits_for_a_launch_that_is_in_flight_and_a_resume_comes_after_the_pause() {
        let w = started().await;
        w.long_ago().await;
        // A start of another task is in flight: it has the project's turn, and its run is not written yet.
        let turn = w.runner.one_activation_in("pilot").await;
        let pausing = tokio::spawn({
            let runner = Arc::clone(&w.runner);
            async move { runner.pause("pilot", Actor::User, false).await.unwrap() }
        });
        // The pause is on record at once, though nothing is stopped yet.
        for _ in 0..200 {
            if pause_of(&w).await.0.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(pause_of(&w).await.0.is_some(), "the pause was not written before it waited for the project's turn");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!pausing.is_finished() && w.fake.commands().is_empty(), "a pause went on beside a launch that was in flight");
        // A resume is asked while the pause still waits.
        let resuming = tokio::spawn({
            let runner = Arc::clone(&w.runner);
            async move { runner.resume("pilot", Actor::User, false).await.unwrap() }
        });
        // The start that was in flight comes through: its run, and its session at work.
        let second = w.new_task(2, "running").await;
        sqlx::query("INSERT INTO runs (task_id, name_tag, claude_session_id, short_id, started_at, recovered_to) VALUES (?, 'bhq-pilot-t2-r1-0b0b', ?, ?, 'then', 'then')")
            .bind(second)
            .bind(SESSIONS[1])
            .bind(short(SESSIONS[1]))
            .execute(w.db.pool())
            .await
            .unwrap();
        w.fake.show(SESSIONS[1], Some("bhq-pilot-t2-r1-0b0b"), Shown::Working, &w.checkout().join(".claude/worktrees/b-task"));
        drop(turn);
        let paused = pausing.await.unwrap();
        assert_eq!(paused.sessions.iter().map(|one| (one.number, one.outcome, one.resumes)).collect::<Vec<_>>(), [(1, "stopped", true), (2, "stopped", true)], "{paused:?}");
        // And the resume came after it: both are continued, once.
        let resumed = resuming.await.unwrap();
        assert!(resumed.resumed, "{resumed:?}");
        assert_eq!(resumed.continued.iter().map(|one| one.number).collect::<Vec<_>>(), [1, 2]);
        assert_eq!((pause_of(&w).await.0, owed(&w).await), (None, vec![0, 0]));
        let commands = w.fake.commands();
        assert_eq!(commands.iter().filter(|command| command.starts_with("stop ")).count(), 2, "{commands:?}");
        assert_eq!(commands.iter().filter(|command| command.starts_with("resume ")).count(), 2, "{commands:?}");
        let first_wake = commands.iter().position(|command| command.starts_with("resume ")).unwrap();
        assert!(commands[..first_wake].iter().all(|command| command.starts_with("stop ")), "a session was woken before the pause had stopped the other: {commands:?}");
    }

    /// Claude Code's service runs on demand and exits once no background
    /// session is running: the morning after, every session is retired and
    /// there is no service for a stop to reach. A stop that errors is then
    /// not a stop that may still arrive: `claude daemon status` says the
    /// service is not running and holds no worker, and on that word the
    /// retired session is woken as one with no process is (the wake starts
    /// the service again). With a worker left in the roster, or a status
    /// that does not answer, the stop stays not known, as any stop does.
    #[tokio::test]
    async fn with_the_service_not_running_a_retired_session_is_woken_as_it_is() {
        for stop in [Stop::ExitsWithAnError, Stop::ChangesNothing] {
            let w = started().await;
            w.long_ago().await;
            w.show_retired(SESSIONS[0]);
            *w.fake.service.lock().unwrap() = Some(ServiceSays::DownWithNoWorkers);
            w.fake.stops.lock().unwrap().push_back(stop);
            let (tag, report) = w.runner.follow_up(w.task, "Continue where you stopped.", Actor::Driver).await.unwrap();
            assert_eq!(word(&report), (State::Succeeded, "woke"), "{stop:?}: {report:?}");
            let commands = w.fake.commands();
            assert_eq!(commands.len(), 2, "{stop:?}: {commands:?}");
            assert!(commands[0] == format!("stop {}", short(SESSIONS[0])) && commands[1].starts_with(&format!("resume {} in ", SESSIONS[0])) && commands[1].contains(&tag), "{commands:?}");
            assert_eq!(w.ops().await[1..], ["stop driver succeeded service_down", "resume driver succeeded woke"], "{stop:?}");
            let outcome: String = w.one("SELECT outcome FROM ops WHERE kind = 'stop'").await;
            assert!(outcome.contains("reached nobody") && outcome.contains("a wake starts the service again"), "{outcome}");
        }

        // Not that word: a worker left in the roster, a status that does not answer, a service that runs.
        for says in [Some(ServiceSays::DownWithAWorkerLeft), Some(ServiceSays::Nothing), None] {
            let w = started().await;
            w.long_ago().await;
            w.show_retired(SESSIONS[0]);
            *w.fake.service.lock().unwrap() = says;
            w.fake.stops.lock().unwrap().push_back(Stop::ExitsWithAnError);
            let (_, report) = w.runner.follow_up(w.task, "Continue where you stopped.", Actor::Driver).await.unwrap();
            assert_eq!(word(&report), (State::Unknown, "outcome_unknown"), "{says:?}: {report:?}");
            assert_eq!((w.fake.commands(), w.states().await), (vec![format!("stop {}", short(SESSIONS[0]))], vec!["queued 0".to_string()]), "{says:?}");
        }

        // The word is about the row a retirement leaves, and about nothing else: a session that
        // is alive, whose stop errors while the status says "not running", is not woken on it.
        let w = started().await;
        w.long_ago().await;
        w.show(SESSIONS[0], Shown::Idle);
        w.queue.enqueue(1, "Read this.", Sender::User).await.unwrap();
        *w.fake.service.lock().unwrap() = Some(ServiceSays::DownWithNoWorkers);
        w.fake.stops.lock().unwrap().push_back(Stop::ExitsWithAnError);
        let report = w.runner.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Unknown, "outcome_unknown"), "{report:?}");
        assert!(w.fake.commands().iter().all(|call| !call.starts_with("resume ")), "{:?}", w.fake.commands());

        // The user's Stop, and a drop, of a retired session with the service not running: it has no process.
        let w = started().await;
        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        *w.fake.service.lock().unwrap() = Some(ServiceSays::DownWithNoWorkers);
        w.fake.stops.lock().unwrap().push_back(Stop::ExitsWithAnError);
        let stopped = w.runner.stop(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&stopped), (State::Succeeded, "no_process"), "{stopped:?}");
        assert!(stopped.text.contains("reached nobody"), "{}", stopped.text);
        let w = started().await;
        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        sqlx::query("UPDATE tasks SET status = 'dropped' WHERE id = 1").execute(w.db.pool()).await.unwrap();
        *w.fake.service.lock().unwrap() = Some(ServiceSays::DownWithNoWorkers);
        w.fake.stops.lock().unwrap().push_back(Stop::ExitsWithAnError);
        let dropped = w.runner.stop_dropped(w.task, Actor::Driver).await.unwrap().unwrap();
        assert_eq!(word(&dropped), (State::Succeeded, "no_process"), "{dropped:?}");

        // And a terminal on it: opened, and it wakes the session.
        let w = started().await;
        w.long_ago().await;
        w.show_retired(SESSIONS[0]);
        *w.fake.service.lock().unwrap() = Some(ServiceSays::DownWithNoWorkers);
        w.fake.stops.lock().unwrap().push_back(Stop::ExitsWithAnError);
        let (opened, asked) = w.open(w.task).await;
        assert!(opened.expect("its terminal was refused").wakes && asked.is_some());
        assert_eq!(w.ops().await[1..], ["stop user succeeded service_down", "attach user running "]);
    }

    /// A project's limit is on tasks in progress. A task that is marked
    /// done, or dropped, holds no place with a session that is idle, asleep
    /// or retired, whether or not its terminal is open; it holds one while
    /// its session is at work, or in a state the list does not tell. A task
    /// that is not finished with holds its place whatever its session does.
    #[tokio::test]
    async fn a_finished_tasks_session_holds_a_place_only_while_it_is_at_work() {
        #[derive(Debug, Clone, Copy)]
        enum Its {
            Shown(Shown),
            Retired,
            Unsaid,
            /// Asleep, with a view on record as open and no opening under way.
            AsleepWithItsTerminalOpen,
            /// Asleep, with an opening in a terminal that is not settled: its client may still launch the worker.
            AsleepWithAnOpeningNotSettled(&'static str),
            /// Retired, with an opening in a terminal that is not settled: with Claude Code's
            /// service not running, a terminal is opened on that very row and wakes it.
            RetiredWithAnOpeningNotSettled(&'static str),
            /// Retired, with a wake that is not settled: with the service not running, it is
            /// woken from that very row.
            RetiredWithAWakeNotSettled(&'static str),
            /// Retired, and set going a moment ago: the list may not show its process yet.
            RetiredAndJustSetGoing,
        }
        for (status, its, room) in [
            ("done", Its::Shown(Shown::Idle), true),
            ("dropped", Its::Shown(Shown::Idle), true),
            ("done", Its::Retired, true),
            ("dropped", Its::Retired, true),
            ("done", Its::AsleepWithItsTerminalOpen, true),
            ("done", Its::AsleepWithAnOpeningNotSettled("running"), false),
            ("done", Its::AsleepWithAnOpeningNotSettled("unknown"), false),
            ("dropped", Its::AsleepWithAnOpeningNotSettled("running"), false),
            ("done", Its::AsleepWithAnOpeningNotSettled("succeeded"), true),
            // EYES-2 `928a02fb`: the same of a retired row, whose worker a service-down wake or
            // terminal may still launch while the row still reads retired.
            ("done", Its::RetiredWithAnOpeningNotSettled("running"), false),
            ("done", Its::RetiredWithAnOpeningNotSettled("unknown"), false),
            ("dropped", Its::RetiredWithAnOpeningNotSettled("running"), false),
            ("done", Its::RetiredWithAnOpeningNotSettled("succeeded"), true),
            ("done", Its::RetiredWithAWakeNotSettled("running"), false),
            ("done", Its::RetiredWithAWakeNotSettled("unknown"), false),
            ("done", Its::RetiredWithAWakeNotSettled("failed"), true),
            ("done", Its::RetiredAndJustSetGoing, false),
            ("done", Its::Shown(Shown::NoProcess), true),
            ("done", Its::Shown(Shown::Working), false),
            ("done", Its::Shown(Shown::Waiting), false),
            ("dropped", Its::Shown(Shown::Working), false),
            ("done", Its::Unsaid, false),
            // Not finished with: a task in progress, whatever its session does.
            ("running", Its::Shown(Shown::Idle), false),
            ("running", Its::Retired, false),
            ("running", Its::AsleepWithItsTerminalOpen, false),
            ("running", Its::Shown(Shown::NoProcess), true),
        ] {
            let w = started().await;
            w.long_ago().await;
            sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
            sqlx::query("UPDATE tasks SET status = ? WHERE id = 1").bind(status).execute(w.db.pool()).await.unwrap();
            match its {
                Its::Shown(how) => w.show(SESSIONS[0], how),
                Its::Retired => w.show_retired(SESSIONS[0]),
                Its::Unsaid => w.show_unsaid(SESSIONS[0]),
                Its::AsleepWithItsTerminalOpen => {
                    w.show(SESSIONS[0], Shown::NoProcess);
                    w.queue.set_attached(1, true).await.unwrap();
                }
                Its::AsleepWithAnOpeningNotSettled(state) => {
                    w.show(SESSIONS[0], Shown::NoProcess);
                    sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, state, started_at) VALUES (1, 1, 'attach', 'user', ?, 'then')").bind(state).execute(w.db.pool()).await.unwrap();
                }
                Its::RetiredWithAnOpeningNotSettled(state) => {
                    w.show_retired(SESSIONS[0]);
                    sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, state, started_at) VALUES (1, 1, 'attach', 'user', ?, 'then')").bind(state).execute(w.db.pool()).await.unwrap();
                }
                Its::RetiredWithAWakeNotSettled(state) => {
                    w.show_retired(SESSIONS[0]);
                    sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (1, 1, 'resume', 'driver', '{\"tag\":\"fu-000000000000\"}', ?, 'then')")
                        .bind(state)
                        .execute(w.db.pool())
                        .await
                        .unwrap();
                }
                Its::RetiredAndJustSetGoing => {
                    w.show_retired(SESSIONS[0]);
                    sqlx::query("UPDATE runs SET set_going_at = ? WHERE id = 1").bind(now()).execute(w.db.pool()).await.unwrap();
                }
            }
            let second = w.new_task(2, "agreed").await;
            // A runner that gives the list a minute to show a session that was just set going, where that is the case.
            let patient = w.with_waits(Waits { stopped: Duration::from_millis(300), listed: Duration::from_millis(300), poll: Duration::from_millis(10), settle: Duration::from_secs(60), placed: Duration::ZERO, settle_again: Duration::ZERO });
            let runner = if matches!(its, Its::RetiredAndJustSetGoing) { &patient } else { &*w.runner };
            let report = runner.start(second, "brief", Actor::User).await.unwrap();
            let expected = if room { (State::Succeeded, "started") } else { (State::Failed, "at_capacity") };
            assert_eq!(word(&report), expected, "{status}, {its:?}: {report:?}");
        }
    }

    /// A session Claude Code retired is where its run recorded it: the list
    /// names the checkout for every session that has no process, and that
    /// kept every later start of the project out (`checkout_in_use`) for as
    /// long as the retired row stood. Without a record of a worktree of its
    /// own the checkout stays reserved, as for any row that does not say
    /// where its session is.
    #[tokio::test]
    async fn a_retired_session_with_a_worktree_on_record_keeps_nobody_out_of_the_checkout() {
        for recorded in [true, false] {
            let w = started().await;
            w.long_ago().await;
            // Listed in the checkout itself, as the list names it for a session with no process.
            w.show_retired(SESSIONS[0]);
            let checkout = w.checkout();
            for row in w.fake.rows.lock().unwrap().iter_mut() {
                row["cwd"] = json!(checkout.display().to_string());
            }
            if recorded {
                let name: String = w.one("SELECT name_tag FROM runs WHERE id = 1").await;
                sqlx::query("UPDATE runs SET own_worktree = ? WHERE id = 1").bind(own_worktree(&checkout, &name).display().to_string()).execute(w.db.pool()).await.unwrap();
            }
            let second = w.new_task(2, "agreed").await;
            let report = w.runner.start(second, "brief", Actor::User).await.unwrap();
            let expected = if recorded { (State::Succeeded, "started") } else { (State::Failed, "checkout_in_use") };
            assert_eq!(word(&report), expected, "worktree on record: {recorded}: {report:?}");
        }
    }

    /// The checkout's own rule is apart from the limit (EYES-2, 2026-11-24).
    /// A finished task's session that is alive in the checkout itself holds
    /// no place in the count, and still keeps every other task out of the
    /// checkout: nothing is stopped for it, and a start waits with that
    /// reason, with room to spare, until the session has moved or stopped.
    #[tokio::test]
    async fn a_finished_tasks_live_session_in_the_checkout_itself_still_keeps_others_out_of_it() {
        for status in ["done", "dropped"] {
            let w = started().await;
            w.long_ago().await;
            sqlx::query("UPDATE tasks SET status = ? WHERE id = 1").bind(status).execute(w.db.pool()).await.unwrap();
            w.fake.show(SESSIONS[0], None, Shown::Idle, &w.checkout());
            let second = w.new_task(2, "agreed").await;
            let waits = w.runner.start_when(second, "brief", Actor::Driver, Default::default(), None, WhenBusy::Wait).await.unwrap();
            assert_eq!(word(&waits), (State::Waiting, "waiting_for_room"), "{status}: {waits:?}");
            let because: String = w.one("SELECT waits_because FROM start_requests WHERE id = 1").await;
            assert_eq!(because, "checkout_in_use", "{status}");
            assert!(w.fake.commands().iter().all(|call| !call.starts_with("stop ")), "{status}: {:?}", w.fake.commands());
            // Once it has stopped, the start that waits is launched.
            w.show(SESSIONS[0], Shown::NoProcess);
            let launched = w.runner.try_waiting(1, |_task: i64| async { Ok(crate::native::tasks::AtLaunch::Brief("brief".into())) }).await.unwrap();
            assert!(matches!(&launched, deferred::Tried::Launched(report) if word(report) == (State::Succeeded, "started")), "{status}: {launched:?}");
        }
    }

    /// A dropped task is to do nothing more. Nothing is sent to its session
    /// (the message is kept, and says why); and dropping it tells its
    /// session to stop, when it has one that runs or one Claude Code
    /// retired: with no hold, its run and conversation kept. Where there is
    /// nothing to stop, or the list does not say, nothing is told.
    #[tokio::test]
    async fn a_dropped_task_is_sent_nothing_and_its_session_is_told_to_stop() {
        // Nothing is sent, whatever the session does: not at rest, not asleep, not retired.
        for retired in [false, true] {
            let w = started().await;
            w.long_ago().await;
            if retired {
                w.show_retired(SESSIONS[0]);
            } else {
                w.show(SESSIONS[0], Shown::NoProcess);
            }
            sqlx::query("UPDATE tasks SET status = 'dropped' WHERE id = 1").execute(w.db.pool()).await.unwrap();
            let (_, report) = w.runner.follow_up(w.task, "Continue.", Actor::Driver).await.unwrap();
            assert_eq!(word(&report), (State::Nothing, "task_dropped"), "{report:?}");
            assert_eq!((w.fake.commands(), w.states().await), (vec![], vec!["queued 0".to_string()]));
        }

        // Dropping it stops a session that runs, and one that was retired.
        for (how, by) in [(Some(Shown::Working), Actor::User), (Some(Shown::Idle), Actor::Driver), (None, Actor::Driver)] {
            let w = started().await;
            w.long_ago().await;
            match how {
                Some(how) => w.show(SESSIONS[0], how),
                None => w.show_retired(SESSIONS[0]),
            }
            // Not dropped: nothing is done.
            assert!(w.runner.stop_dropped(w.task, by).await.unwrap().is_none());
            sqlx::query("UPDATE tasks SET status = 'dropped' WHERE id = 1").execute(w.db.pool()).await.unwrap();
            let report = w.runner.stop_dropped(w.task, by).await.unwrap().expect("nothing was done for a session that runs");
            assert_eq!(word(&report), (State::Succeeded, "stopped"), "{how:?}: {report:?}");
            assert!(report.text.contains("was stopped because its task was dropped"), "{}", report.text);
            assert_eq!(w.fake.commands(), [format!("stop {}", short(SESSIONS[0]))], "{how:?}");
            assert_eq!(w.ops().await[1..], [format!("stop {} succeeded stopped", by.word())]);
            assert_eq!(w.one::<i64>("SELECT hold FROM tasks WHERE id = 1").await, 0, "dropping a task put it on hold");
            assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM runs WHERE ended_at IS NULL").await, 1, "its run was ended");
        }

        // EYES-2 `189a3b47`: a drop whose stop could not be made, or is still on its way, with a
        // message waiting. A turn of the session that ends then is handed nothing by its hook.
        for stop in [Stop::NeverRuns, Stop::ExitsWithAnError, Stop::ChangesNothing] {
            let w = started().await;
            w.long_ago().await;
            w.show(SESSIONS[0], Shown::Working);
            w.queue.enqueue(1, "Continue where you stopped.", Sender::Driver).await.unwrap();
            sqlx::query("UPDATE tasks SET status = 'dropped' WHERE id = 1").execute(w.db.pool()).await.unwrap();
            w.fake.stops.lock().unwrap().push_back(stop);
            let report = w.runner.stop_dropped(w.task, Actor::Driver).await.unwrap().expect("nothing was said of a stop that did not stop it");
            assert_ne!(report.state, State::Succeeded, "{stop:?}: {report:?}");
            assert_eq!(w.one::<i64>("SELECT hold FROM tasks WHERE id = 1").await, 0);
            let asked = crate::native::hook::TurnEnd {
                v: crate::native::hook::PROTOCOL,
                run: 1,
                session_id: SESSIONS[0].into(),
                stop_hook_active: false,
                transcript_path: None,
                last_message: Default::default(),
                in_flight: None,
                scheduled: None, prompt: None
            };
            let answered = w.queue.at_turn_end(&asked).await.unwrap();
            assert!(matches!(answered, crate::native::followups::AtTurnEnd::Nothing { .. }), "{stop:?}: a dropped task's session was handed its message: {answered:?}");
            assert_eq!(w.states().await, ["queued 0"], "{stop:?}");
        }

        // Nothing to stop, or nothing that can be told: nothing is told to the session.
        for how in [Some(Shown::NoProcess), Some(Shown::Absent), None] {
            let w = started().await;
            w.long_ago().await;
            match how {
                Some(how) => w.show(SESSIONS[0], how),
                None => w.show_unsaid(SESSIONS[0]),
            }
            sqlx::query("UPDATE tasks SET status = 'dropped' WHERE id = 1").execute(w.db.pool()).await.unwrap();
            let report = w.runner.stop_dropped(w.task, Actor::User).await.unwrap();
            match how {
                Some(_) => assert!(report.is_none(), "{how:?}: {report:?}"),
                None => assert_eq!(word(&report.expect("a row that does not say was passed over in silence")), (State::Nothing, "row_unclear")),
            }
            assert_eq!((w.fake.commands(), w.ops().await.len()), (vec![], 1), "{how:?}");
        }
    }

    /// EYES-2 23273209, 99d4b9ad. A session that was said to be at rest and
    /// is then seen working or waiting may have been given something bot-hq
    /// does not know of: that turn need not end with a turn-end question (an
    /// interruption, an error), and may have left work behind. The word is
    /// gone when that is seen, whether the session was seen idle in between
    /// or is seen at work straight after its word (nothing tells a turn's
    /// last moments from a turn that was set going again). Its coming back
    /// to idle does not bring the word back: nothing is stopped until a turn
    /// end says so anew.
    #[tokio::test]
    async fn a_session_seen_at_work_after_its_word_is_not_stopped_when_it_is_idle_again() {
        for (how, seen_idle_first) in [(Shown::Working, true), (Shown::Waiting, true), (Shown::Working, false), (Shown::Waiting, false)] {
            let (w, run) = at_rest().await;
            if seen_idle_first {
                // A look shows it idle, as the watcher's would.
                w.queue.rests().observed(run, w.queue.rests().generation(run), rest::Seen::Idle);
            }
            w.show(SESSIONS[0], how);
            let (_, report) = w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
            assert_eq!(word(&report), (State::Nothing, "waits_for_the_turn_end"), "{how:?}: {report:?}");
            assert_eq!(w.queue.rests().standing(run).word, None, "{how:?}: the word outlived the activity that was seen");
            // Idle again, with no turn end heard in between.
            w.show(SESSIONS[0], Shown::Idle);
            let report = w.runner.pump(w.task).await.unwrap();
            assert_eq!(word(&report), (State::Nothing, "waits_for_the_turn_end"), "{how:?}: {report:?}");
            assert!(report.text.contains("nothing is known"), "{how:?}: {}", report.text);
            assert_eq!((w.fake.commands(), w.ops().await.len()), (vec![], 1), "{how:?}: a session was stopped on a word from before it was seen at work");
            // A turn end that says so anew lets the message go.
            w.told(Word::AtRest).await;
            assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"), "{how:?}");
        }
    }

    /// EYES-2 99d4b9ad. The word is taken and the try written down; while
    /// the list is read for the stop, a look of the watcher's shows the
    /// session at work. The list this read brings back is older than that
    /// and still shows it idle: it does not let the stop through.
    #[tokio::test]
    async fn activity_that_a_look_shows_while_the_list_is_read_for_the_stop_leaves_the_session_alone() {
        let (w, run) = at_rest().await;
        let gate = w.hold_the_list_after(1);
        let sending = tokio::spawn({
            let (runner, task) = (Arc::clone(&w.runner), w.task);
            async move { runner.follow_up(task, "Read this.", Actor::User).await.unwrap() }
        });
        w.reading_the_list(2).await;
        assert_eq!(w.ops().await[1..], ["deliver_now user running "]);
        // The watcher's look, begun after the word was taken, shows the session working.
        w.queue.rests().observed(run, w.queue.rests().generation(run), rest::Seen::Active);
        gate.add_permits(10);
        let (_, report) = sending.await.unwrap();
        assert_eq!(word(&report), (State::Failed, "not_attempted"), "{report:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0], "a session that was seen at work was stopped on an older list that showed it idle");
        assert_eq!(w.states().await, ["queued 0"]);
    }

    #[tokio::test]
    async fn what_keeps_a_wake_back_keeps_a_session_at_rest_from_being_stopped() {
        // On hold.
        let (w, run) = at_rest().await;
        w.runner.hold(w.task, true, Actor::User).await.unwrap();
        let (_, report) = w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "held"), "{report:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0]);
        assert_eq!(w.queue.rests().standing(run).word, Some(Word::AtRest), "a try that was not made used the word up");

        // Open in a view.
        let (w, _) = at_rest().await;
        sqlx::query("UPDATE runs SET attached = 1").execute(w.db.pool()).await.unwrap();
        let (_, report) = w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "open_in_a_view"), "{report:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0]);

        // Something that was begun for the session is not settled: a stop whose answer is not known, an earlier wake.
        for kind in ["stop", "resume"] {
            let (w, run) = at_rest().await;
            sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, state, started_at) VALUES (?, ?, ?, 'user', 'unknown', 'now')").bind(w.task).bind(run).bind(kind).execute(w.db.pool()).await.unwrap();
            let (_, report) = w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
            assert_eq!(report.state, State::Nothing, "{kind}: {report:?}");
            assert!(matches!(report.code, "operation_unsettled" | "wake_unsettled"), "{kind}: {report:?}");
            assert_eq!(w.fake.commands(), [] as [String; 0], "{kind}");
            assert_eq!(w.queue.rests().standing(run).word, Some(Word::AtRest), "{kind}");
        }

        // The run's settings file cannot be written: asked before the stop, so that no session is stopped for a wake that cannot be made.
        let (w, run) = at_rest().await;
        let file = w.path("data/native/runs/1/settings.json");
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir_all(file.join("kept")).unwrap();
        let (_, report) = w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "settings_failed"), "{report:?}");
        assert_eq!((w.fake.commands(), w.states().await), (vec![], vec!["queued 0".to_string()]));
        assert_eq!(w.queue.rests().standing(run).word, Some(Word::AtRest));
        // Once it can be written, the same word serves.
        std::fs::remove_dir_all(&file).unwrap();
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));
    }

    #[tokio::test]
    async fn a_delivery_at_rest_that_does_not_end_well_is_said_as_it_ended_and_not_tried_again() {
        // The session does not stop in time: nothing is woken, the message waits, and the try is on record as failed.
        let (w, run) = at_rest().await;
        w.fake.stops.lock().unwrap().push_back(Stop::ChangesNothing);
        let (_, report) = w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "still_running"), "{report:?}");
        assert_eq!((w.fake.commands(), w.states().await), (vec![format!("stop {}", short(SESSIONS[0]))], vec!["queued 0".to_string()]));
        assert_eq!(w.ops().await[1..], ["deliver_now user failed still_running"]);
        // The word was taken before the stop: the next asking stops nothing, and nothing new is on record.
        assert_eq!(w.queue.rests().standing(run).word, None);
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "waits_for_the_turn_end"));
        assert_eq!((w.fake.commands().len(), w.ops().await.len()), (1, 2));

        // The stop was never run.
        let (w, _) = at_rest().await;
        w.fake.stops.lock().unwrap().push_back(Stop::NeverRuns);
        let (_, report) = w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "not_run"), "{report:?}");
        assert_eq!(w.states().await, ["queued 0"]);

        // What became of the stop is not known: the try owns that, and keeps everything else from the session until it is settled.
        let (w, _) = at_rest().await;
        w.fake.stops.lock().unwrap().push_back(Stop::TimesOutAndTheSessionGoesOn);
        let (_, report) = w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Unknown, "outcome_unknown"), "{report:?}");
        assert_eq!(w.ops().await[1..], ["deliver_now user unknown outcome_unknown"]);
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "operation_unsettled"));
        assert_eq!(w.fake.commands().len(), 1, "a second stop was sent after one whose answer is not known");
    }

    /// The message is gone, or kept back, by the time the session has
    /// stopped: nothing is woken, and the try is on record as failed with
    /// the session stopped. (Nothing of the runner's can come in between,
    /// the task being this try's own; a hold is put on from outside it.)
    #[tokio::test]
    async fn a_message_that_cannot_be_taken_after_the_stop_leaves_the_try_failed() {
        let (w, run) = at_rest().await;
        let tag = w.queue.enqueue(run, "Read this.", Sender::User).await.unwrap();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.fake.stop_gate.lock().unwrap() = Some(Arc::clone(&gate));
        let pumping = tokio::spawn({
            let (runner, task) = (Arc::clone(&w.runner), w.task);
            async move { runner.pump(task).await.unwrap() }
        });
        // The stop is on its way: the try is on record, and the message still waits.
        for _ in 0..300 {
            if w.fake.commands().len() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(w.fake.commands(), [format!("stop {}", short(SESSIONS[0]))]);
        assert_eq!(w.ops().await[1..], ["deliver_now user running "]);
        assert!(w.queue.cancel(&tag).await.unwrap());
        gate.add_permits(1);
        let report = pumping.await.unwrap();
        assert_eq!(word(&report), (State::Failed, "nothing_waiting"), "{report:?}");
        assert!(report.text.contains("was stopped"), "{}", report.text);
        assert_eq!(w.fake.commands().len(), 1, "a session was woken with no message");
        assert_eq!(w.ops().await[1..], ["deliver_now user failed nothing_waiting"]);
    }

    /// EYES-2, on e9db1dc7: taking the word away is not the last asking. A
    /// turn end that comes in while the try is being written down has
    /// moved the run on: the try is settled as not made, and the session is
    /// left alone.
    #[tokio::test]
    async fn a_turn_end_that_comes_in_while_the_try_is_written_down_leaves_the_session_alone() {
        for newer in [Word::OwnWork, Word::NotKnown] {
            let (w, run) = at_rest().await;
            let (reached, go_on) = (Arc::new(tokio::sync::Semaphore::new(0)), Arc::new(tokio::sync::Semaphore::new(0)));
            *w.runner.after_the_journal.lock().unwrap() = Some((Arc::clone(&reached), Arc::clone(&go_on)));
            let sending = tokio::spawn({
                let (runner, task) = (Arc::clone(&w.runner), w.task);
                async move { runner.follow_up(task, "Read this.", Actor::User).await.unwrap() }
            });
            reached.acquire().await.unwrap().forget();
            // Written down, the word taken, nothing stopped yet.
            assert_eq!(w.ops().await[1..], ["deliver_now user running "]);
            assert_eq!(w.fake.commands(), [] as [String; 0]);
            // The session's next turn end comes in: it went on by itself, and has more to come, or does not say.
            let place = w.queue.rests().asking(run);
            assert!(w.queue.rests().publish(place, newer));
            go_on.add_permits(1);
            let (_, report) = sending.await.unwrap();
            assert_eq!(word(&report), (State::Failed, "not_attempted"), "{newer:?}: {report:?}");
            assert_eq!(w.fake.commands(), [] as [String; 0], "{newer:?}: a session was stopped on a word that a newer turn end had taken away");
            assert_eq!(w.ops().await[1..], ["deliver_now user failed not_attempted"], "{newer:?}");
            assert_eq!(w.states().await, ["queued 0"], "{newer:?}");
            assert_eq!(w.queue.rests().standing(run).word, Some(newer), "{newer:?}: what the newer turn end said was lost");
        }
    }

    /// EYES-2 a49e5d31. The last asking is after everything that is
    /// waited for: here the list's own reading before the stop, during
    /// which a turn end comes in. The session is left alone.
    #[tokio::test]
    async fn a_turn_end_that_comes_in_while_the_list_is_read_for_the_stop_leaves_the_session_alone() {
        let (w, run) = at_rest().await;
        // The pump's own read goes through; the read before the stop is held.
        let gate = w.hold_the_list_after(1);
        let sending = tokio::spawn({
            let (runner, task) = (Arc::clone(&w.runner), w.task);
            async move { runner.follow_up(task, "Read this.", Actor::User).await.unwrap() }
        });
        w.reading_the_list(2).await;
        assert_eq!(w.ops().await[1..], ["deliver_now user running "], "the list was read for the stop before the try was written down");
        let place = w.queue.rests().asking(run);
        assert!(w.queue.rests().publish(place, Word::OwnWork));
        gate.add_permits(10);
        let (_, report) = sending.await.unwrap();
        assert_eq!(word(&report), (State::Failed, "not_attempted"), "{report:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0], "a session was stopped on a word that a newer turn end had taken away");
        assert_eq!(w.states().await, ["queued 0"]);
        assert_eq!(w.queue.rests().standing(run).word, Some(Word::OwnWork), "what the newer turn end said was lost");
    }

    /// EYES-2 a49e5d31. The list the pump read is as old as everything that
    /// was done since: what the session is shown as right before the stop
    /// decides. Not idle any more, or not the run's own beyond doubt: it is
    /// left alone, and the try says so.
    #[tokio::test]
    async fn a_session_that_is_not_idle_any_more_when_the_stop_would_be_made_is_left_alone() {
        for how in [Shown::Working, Shown::Waiting, Shown::NoProcess, Shown::Absent] {
            let (w, _) = at_rest().await;
            let (reached, go_on) = (Arc::new(tokio::sync::Semaphore::new(0)), Arc::new(tokio::sync::Semaphore::new(0)));
            *w.runner.after_the_journal.lock().unwrap() = Some((Arc::clone(&reached), Arc::clone(&go_on)));
            let sending = tokio::spawn({
                let (runner, task) = (Arc::clone(&w.runner), w.task);
                async move { runner.follow_up(task, "Read this.", Actor::User).await.unwrap() }
            });
            reached.acquire().await.unwrap().forget();
            w.show(SESSIONS[0], how);
            go_on.add_permits(1);
            let (_, report) = sending.await.unwrap();
            assert_eq!(word(&report), (State::Failed, "not_attempted"), "{how:?}: {report:?}");
            assert_eq!(w.fake.commands(), [] as [String; 0], "{how:?}: a session that was not idle any more was stopped");
            assert_eq!(w.ops().await[1..], ["deliver_now user failed not_attempted"], "{how:?}");
            assert_eq!(w.states().await, ["queued 0"], "{how:?}");
        }
        // A list that cannot be read is no list that shows the session idle.
        let (w, _) = at_rest().await;
        let gate = w.hold_the_list_after(1);
        let sending = tokio::spawn({
            let (runner, task) = (Arc::clone(&w.runner), w.task);
            async move { runner.follow_up(task, "Read this.", Actor::User).await.unwrap() }
        });
        w.reading_the_list(2).await;
        w.fake.unreadable.store(true, Ordering::SeqCst);
        gate.add_permits(10);
        let (_, report) = sending.await.unwrap();
        assert_eq!(word(&report), (State::Failed, "not_attempted"), "{report:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0]);
    }

    /// EYES-2 d2fb8d51. After the stop, what is done is decided anew by a
    /// list read anew: only one that shows the session with no process lets
    /// it be woken. A list that cannot be read, or shows the session alive
    /// again or gone, wakes nothing and takes no message; the try says what
    /// it came to.
    #[tokio::test]
    async fn after_the_stop_only_a_list_that_shows_no_process_lets_the_session_be_woken() {
        for (then, code) in [
            (None, "registry_unreadable"),
            (Some(Shown::Working), "waits_for_the_turn_end"),
            (Some(Shown::Idle), "waits_for_the_turn_end"),
            (Some(Shown::Waiting), "waits_for_the_turn_end"),
            (Some(Shown::Absent), "session_gone"),
        ] {
            let (w, _) = at_rest().await;
            // Read by the pump, read before the stop, read to see the session stopped: then held.
            let gate = w.hold_the_list_after(3);
            let sending = tokio::spawn({
                let (runner, task) = (Arc::clone(&w.runner), w.task);
                async move { runner.follow_up(task, "Read this.", Actor::User).await.unwrap() }
            });
            w.reading_the_list(4).await;
            assert_eq!(w.fake.commands(), [format!("stop {}", short(SESSIONS[0]))], "{then:?}");
            match then {
                None => w.fake.unreadable.store(true, Ordering::SeqCst),
                Some(how) => w.show(SESSIONS[0], how),
            }
            gate.add_permits(100);
            let (_, report) = sending.await.unwrap();
            assert_eq!(word(&report), (State::Failed, code), "{then:?}: {report:?}");
            assert!(report.text.contains("was stopped"), "{then:?}: {}", report.text);
            assert_eq!(w.fake.commands().len(), 1, "{then:?}: a session was woken by a list that did not show it with no process");
            assert_eq!(w.states().await, ["queued 0"], "{then:?}: a message was taken for a wake that was not made");
            assert_eq!(w.ops().await[1..], [format!("deliver_now user failed {code}")], "{then:?}");
        }
    }

    /// Whatever bot-hq does to a session moves its run on, before the
    /// effect: no word that was said before it holds afterwards.
    #[tokio::test]
    async fn whatever_is_done_to_a_session_takes_its_word_of_rest_away() {
        // A wake.
        let (w, run) = at_rest().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        let before = w.queue.rests().standing(run).generation;
        assert_eq!(word(&w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap().1), (State::Succeeded, "woke"));
        let after = w.queue.rests().standing(run);
        assert!(after.generation > before && after.word.is_none(), "{after:?}");

        // Deliver now, asked for by the user.
        let w = started().await;
        w.runner.follow_up(w.task, "Read this.", Actor::User).await.unwrap();
        let run = w.told(Word::AtRest).await;
        assert_eq!(word(&w.runner.deliver_now(w.task, Actor::User).await.unwrap()), (State::Succeeded, "woke"));
        assert_eq!(w.queue.rests().standing(run).word, None);
        assert_eq!(w.ops().await[1..], ["deliver_now user succeeded woke", "resume user succeeded woke"]);
        let payload: Option<String> = w.one("SELECT payload FROM ops WHERE kind = 'deliver_now'").await;
        assert!(!payload.unwrap_or_default().contains("at_rest"), "a Deliver now that was asked for is on record as bot-hq's own try");

        // A stop.
        let (w, run) = at_rest().await;
        assert_eq!(word(&w.runner.stop(w.task, Actor::User).await.unwrap()), (State::Succeeded, "stopped"));
        assert_eq!(w.queue.rests().standing(run).word, None);

        // A start: a new run has no word, and gets none from being started.
        let w = started().await;
        assert_eq!(w.queue.rests().standing(w.run().await).word, None);
    }

    #[tokio::test]
    async fn stop_and_remove_act_on_the_runs_own_row_and_on_nothing_else() {
        let w = started().await;
        // A session that carries the run's name and is not the run's (a copy), and one whose short id begins the same.
        let name: String = w.one("SELECT name_tag FROM runs").await;
        w.fake.show(COPY, Some(&name), Shown::Working, &w.checkout());
        assert_eq!(word(&w.runner.stop(w.task, Actor::User).await.unwrap()), (State::Succeeded, "stopped"));
        assert_eq!(w.fake.commands(), [format!("stop {}", short(SESSIONS[0]))], "something other than the run's own session was stopped");
        // Stopped is not ended: the run can be woken.
        assert_eq!(w.one::<Option<String>>("SELECT ended_at FROM runs").await, None);
        // A session you stopped stays stopped: a message that waits for it does not wake it again.
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 1);
        // The task was held before the session was told to stop: a turn that ends while the stop is
        // on its way is given no waiting message.
        assert_eq!(*w.fake.held_at_stop.lock().unwrap(), [vec![1]], "the session was told to stop while messages could still go to it");
        w.queue.enqueue(1, "for later", Sender::User).await.unwrap();
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "held"));
        assert_eq!(word(&w.runner.stop(w.task, Actor::User).await.unwrap()), (State::Succeeded, "no_process"));
        // Until you take the hold off.
        w.runner.hold(w.task, false, Actor::User).await.unwrap();
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));

        // A session that was told to stop and still shows a process was not stopped, and is said not
        // to be. You asked for it to stop all the same: the task is held, and the report says so.
        let w = started().await;
        w.fake.stops.lock().unwrap().push_back(Stop::ChangesNothing);
        let report = w.runner.stop(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "still_running"), "{report:?}");
        assert!(report.text.contains("on hold"), "{}", report.text);
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 1, "a task you asked to stop could still be sent messages");

        // A session that had already stopped by itself, and that you then stop: nothing is sent to
        // Claude Code, and the task is held all the same, so that a message does not wake it.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        assert_eq!(word(&w.runner.stop(w.task, Actor::User).await.unwrap()), (State::Succeeded, "no_process"));
        assert_eq!((w.fake.commands(), w.one::<i64>("SELECT hold FROM tasks").await), (vec![], 1));

        // The list shows the run's session under another short id than the run recorded: not acted on.
        // The stop you asked for could not be made; the task is held all the same.
        let w = started().await;
        w.fake.rows.lock().unwrap()[0]["id"] = json!("0badc0de");
        for report in [w.runner.stop(w.task, Actor::User).await.unwrap(), w.runner.remove(w.task, Actor::User, None).await.unwrap()] {
            assert_eq!(word(&report), (State::Failed, "not_the_runs_own"), "{report:?}");
        }
        assert_eq!(w.fake.commands(), [] as [String; 0]);
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 1, "a task you asked to stop could still be sent messages");
        // A removal that is refused holds nothing.
        let w = started().await;
        w.fake.rows.lock().unwrap()[0]["id"] = json!("0badc0de");
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Failed, "not_the_runs_own"));
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 0);

        // Remove: Claude Code's own refusal is passed on, word for word.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        let refusal = "kept 2db186c2 — its worktree is still at “/x/a-task”\n  1 unpushed commit on “a-task”. It exists on no remote, so deleting the worktree would lose it.\n  push it and run 'claude rm 2db186c2' again, or discard the worktree and its commits: claude rm 2db186c2 --discard-unpushed abc1234@a-task\n";
        w.fake.removes.lock().unwrap().push_back(Remove::Refuses(refusal));
        let report = w.runner.remove(w.task, Actor::User, None).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "refused_by_claude"), "{report:?}");
        assert!(report.text.contains(refusal.trim()), "{}", report.text);
        assert_eq!(w.one::<Option<String>>("SELECT ended_at FROM runs").await, None);
        // The discard word goes out only when the user gives it.
        assert_eq!(w.fake.commands(), [format!("remove {} -", short(SESSIONS[0]))]);
        let report = w.runner.remove(w.task, Actor::User, Some("abc1234@a-task")).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "removed"), "{report:?}");
        assert_eq!(w.fake.commands()[1], format!("remove {} abc1234@a-task", short(SESSIONS[0])));
        assert!(w.one::<Option<String>>("SELECT ended_at FROM runs").await.is_some());
        // The run is over; the task's status is the user's word and stays.
        assert_eq!(w.one::<String>("SELECT status FROM tasks").await, "running");
        // With no run left, a request finds nothing to act on, and stays on record.
        assert_eq!(word(&w.runner.stop(w.task, Actor::User).await.unwrap()), (State::Failed, "no_session"));
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Failed, "no_session"));
        assert_eq!(word(&w.runner.deliver_now(w.task, Actor::User).await.unwrap()), (State::Failed, "no_session"));
        let ops = w.ops().await;
        assert_eq!(ops[ops.len() - 3..], ["stop user failed no_session", "remove user failed no_session", "deliver_now user failed no_session"]);

        // A session Claude Code no longer lists is gone already.
        let w = started().await;
        w.show(SESSIONS[0], Shown::Absent);
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Succeeded, "already_gone"));
        assert_eq!(w.fake.commands(), [] as [String; 0]);
        assert!(w.one::<Option<String>>("SELECT ended_at FROM runs").await.is_some());
    }

    /// The first run's own worktree, made where it would be in the checkout, with `report` as its
    /// `REPORT.md`, and the run's session listed there with no process. What is on record of the
    /// run, for a reading, comes back with it.
    async fn with_a_report(w: &World, report: &[u8]) -> (PathBuf, run_report::Of) {
        let name: String = w.one("SELECT name_tag FROM runs ORDER BY id LIMIT 1").await;
        let own = own_worktree(&w.checkout(), &name);
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join(run_report::FILE), report).unwrap();
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &own);
        (own.clone(), run_report::Of { checkout: w.checkout(), name, own_worktree: Some(own.display().to_string()) })
    }

    /// The first run's report as it is shown now.
    fn shown(w: &World, of: &run_report::Of) -> run_report::Text {
        match w.runner.reports().read(1, Some(of)) {
            run_report::Report::Read(text) => text,
            other => panic!("no report is shown: {other:?}"),
        }
    }

    /// Where the copy of the first run's report is kept.
    fn copy_of_the_report(w: &World) -> PathBuf {
        w.path("data/native/runs/1").join(run_report::KEPT_FILE)
    }

    #[tokio::test]
    async fn a_removal_keeps_the_runs_report_before_claude_code_takes_its_worktree() {
        const REPORT: &str = "# Found\n\nAll of it.\n";
        let said = format!("bot-hq holds a copy of its {} ({} bytes, read just now)", run_report::FILE, REPORT.len());
        // Claude Code refuses first, as it does for a worktree with work that was not committed (a
        // report never is): the report is kept by then, and the answer says so beside Claude Code's
        // own words, so that whoever gives the word to discard knows what that loses.
        let w = started().await;
        let (own, of) = with_a_report(&w, REPORT.as_bytes()).await;
        let refusal = "kept 2db186c2 — its worktree is still at “/x/a-task”\n  The worktree has uncommitted changes. Deleting it would lose them.\n  commit or stash them and run 'claude rm 2db186c2' again, or discard the worktree: claude rm 2db186c2 --discard-unpushed abc1234@a-task\n";
        w.fake.removes.lock().unwrap().push_back(Remove::Refuses(refusal));
        let report = w.runner.remove(w.task, Actor::User, None).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "refused_by_claude"), "{report:?}");
        assert!(report.text.contains(refusal.trim()) && report.text.contains(&said), "{}", report.text);
        assert!(copy_of_the_report(&w).is_file(), "no copy was written before Claude Code was asked to remove the worktree");
        // While the worktree stands, its own file is what is shown.
        assert_eq!(shown(&w, &of).source, run_report::Source::Worktree);

        // The removal that goes through takes the worktree with it. The copy is what is read from then on.
        let report = w.runner.remove(w.task, Actor::User, Some("abc1234@a-task")).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "removed"), "{report:?}");
        assert!(report.text.contains(&said), "{}", report.text);
        assert!(!own.exists(), "the stand-in left the worktree where it was");
        let kept = shown(&w, &of);
        assert_eq!((kept.text.as_str(), kept.source.word()), (REPORT, "kept"));

        // A session Claude Code no longer lists: its worktree may stand all the same, and what is
        // in it is kept before the run is written off.
        let w = started().await;
        let (own, _) = with_a_report(&w, REPORT.as_bytes()).await;
        w.fake.show(SESSIONS[0], None, Shown::Absent, &own);
        let report = w.runner.remove(w.task, Actor::User, None).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "already_gone"), "{report:?}");
        assert!(report.text.contains(&said), "{}", report.text);
        assert!(copy_of_the_report(&w).is_file());
    }

    #[tokio::test]
    async fn a_removal_whose_report_cannot_be_kept_removes_nothing() {
        let w = started().await;
        let (own, of) = with_a_report(&w, b"# Found\n").await;
        // Something stands where the copy belongs, and does not give way.
        std::fs::create_dir_all(copy_of_the_report(&w).join("in the way")).unwrap();
        let report = w.runner.remove(w.task, Actor::User, None).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "report_not_kept"), "{report:?}");
        assert!(report.text.contains("Nothing was removed"), "{}", report.text);
        assert_eq!(w.fake.commands(), [] as [String; 0], "Claude Code was asked to remove a worktree whose report bot-hq holds no copy of");
        assert_eq!(w.one::<Option<String>>("SELECT ended_at FROM runs").await, None);
        assert!(own.join(run_report::FILE).is_file());
        assert_eq!(w.ops().await.last().unwrap(), "remove user failed report_not_kept");

        // Asked again once that is put right, the removal goes through, and the report is kept.
        std::fs::remove_dir_all(copy_of_the_report(&w)).unwrap();
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Succeeded, "removed"));
        assert_eq!((shown(&w, &of).text.as_str(), shown(&w, &of).source.word()), ("# Found\n", "kept"));
    }

    #[tokio::test]
    async fn what_is_no_report_holds_no_removal_back_and_the_answer_says_what_became_of_it() {
        // Nothing stands at the report's place.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        let report = w.runner.remove(w.task, Actor::User, None).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "removed"), "{report:?}");
        assert!(report.text.contains("bot-hq found no REPORT.md in the root of its worktree to keep."), "{}", report.text);
        assert!(!copy_of_the_report(&w).exists());

        // A file larger than a report is read: it is not kept, the answer says why, and the removal
        // goes on. The copy of an earlier reading stays, and the answer names it.
        let w = started().await;
        let (own, of) = with_a_report(&w, b"# Early\n").await;
        let early = match w.runner.keep_report(1).await {
            run_report::Keep::Kept(text) => text,
            other => panic!("the report was not kept: {other:?}"),
        };
        std::fs::write(own.join(run_report::FILE), vec![b'a'; run_report::MOST_BYTES + 1]).unwrap();
        let report = w.runner.remove(w.task, Actor::User, None).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "removed"), "{report:?}");
        assert!(report.text.contains("bot-hq did not keep its REPORT.md: the report is larger than is read"), "{}", report.text);
        assert!(report.text.contains(&format!("The copy it kept at {} stays", early.source.kept_at().unwrap())), "{}", report.text);
        assert_eq!(shown(&w, &of), early);
    }

    #[tokio::test]
    async fn a_keep_that_finds_no_run_or_no_checkout_on_record_says_so_and_breaks_nothing() {
        let w = started().await;
        let keep = w.runner.keep_report(99).await;
        assert!(matches!(&keep, run_report::Keep::Failed(why) if why.contains("no run 99")), "{keep:?}");
        sqlx::query("DELETE FROM projects_native").execute(w.db.pool()).await.unwrap();
        let keep = w.runner.keep_report(1).await;
        assert!(matches!(&keep, run_report::Keep::Failed(why) if why.contains("no native checkout on record")), "{keep:?}");
        // Every run of a task is kept in one asking: here the one it has.
        let w = started().await;
        with_a_report(&w, b"# Found\n").await;
        let kept = w.runner.keep_reports_of(w.task).await;
        assert!(matches!(kept.as_slice(), [(1, run_report::Keep::Kept(_))]), "{kept:?}");
        assert!(copy_of_the_report(&w).is_file());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_operations_on_one_task_never_overlap_and_two_tasks_do_not_wait_for_each_other() {
        let w = World::new().await;
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.fake.gate.lock().unwrap() = Some(gate.clone());
        let starting = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move { runner.start(task, "brief", Actor::User).await.unwrap() }
        });
        // The launch is under way and waits.
        while w.fake.commands().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // A second request for the same task waits for the first.
        let second = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move { runner.start(task, "brief", Actor::User).await.unwrap() }
        });
        // A request for another task is answered meanwhile.
        let other = w.new_task(2, "idea").await;
        let answered = tokio::time::timeout(Duration::from_secs(20), w.runner.start(other, "brief", Actor::User)).await;
        assert_eq!(word(&answered.expect("a request for another task waited for the first task's").unwrap()), (State::Failed, "not_agreed"));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!second.is_finished(), "a second operation on the task ran while the first was under way");
        assert_eq!(w.ops().await.iter().filter(|op| op.starts_with("start user")).count(), 2, "the waiting request was written down early");

        gate.add_permits(1);
        let in_time = |handle| tokio::time::timeout(Duration::from_secs(20), handle);
        assert_eq!(word(&in_time(starting).await.expect("the first start never ended").unwrap()), (State::Succeeded, "started"));
        assert_eq!(word(&in_time(second).await.expect("the second start never ended").unwrap()), (State::Failed, "already_started"));
        assert_eq!(w.fake.commands().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_starts_in_one_project_do_not_pass_each_other() {
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        // Both starts get as far as their look at Claude Code's list, if they can.
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.fake.list_gate.lock().unwrap() = Some(gate.clone());
        let one = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move { runner.start(task, "brief", Actor::User).await.unwrap() }
        });
        while w.fake.calls().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let two = tokio::spawn({
            let runner = w.runner.clone();
            async move { runner.start(second, "brief", Actor::User).await.unwrap() }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(w.fake.calls().len(), 1, "a second start in the project looked at the checkout while the first was under way");
        *w.fake.list_gate.lock().unwrap() = None;
        gate.add_permits(8);

        // The first runs, in the checkout itself for now; the second finds it there.
        let in_time = |handle| tokio::time::timeout(Duration::from_secs(20), handle);
        assert_eq!(word(&in_time(one).await.expect("the first start never ended").unwrap()), (State::Succeeded, "started"));
        assert_eq!(word(&in_time(two).await.expect("the second start never ended").unwrap()), (State::Failed, "checkout_in_use"));
        assert_eq!(w.fake.commands().len(), 1, "two sessions were started in one checkout");
    }

    /// Finding 5454e6a0: a wake is an activation like a start. It keeps to
    /// the project's limit and does not put a session into the checkout
    /// another task is working in.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_wake_keeps_to_the_projects_limit_and_to_a_checkout_nobody_else_is_in() {
        // A stops while still in the checkout itself; B is started there; a message for A waits.
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "checkout_in_use"), "{report:?}");
        assert!(report.text.contains("task 2"), "{}", report.text);
        assert_eq!(w.states().await, ["queued 0"]);
        assert!(w.fake.commands().iter().all(|call| !call.starts_with("resume")), "a session was woken into a checkout another task is working in");
        // B has moved to a worktree of its own: A may wake where it was.
        w.fake.show(SESSIONS[1], None, Shown::Working, &w.checkout().join(".claude/worktrees/b-task"));
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));

        // A session in a worktree of its own wakes whoever is in the checkout.
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.show(SESSIONS[0], Shown::NoProcess);
        w.runner.start(second, "brief", Actor::User).await.unwrap();
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");

        // Two stopped sessions, each in its own worktree, one place left in the project, a message for each.
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.show(SESSIONS[0], Shown::NoProcess);
        w.runner.start(second, "brief", Actor::User).await.unwrap();
        w.fake.show(SESSIONS[1], None, Shown::NoProcess, &w.checkout().join(".claude/worktrees/b-task"));
        sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
        w.queue.enqueue(1, "for the first", Sender::User).await.unwrap();
        w.queue.enqueue(2, "for the second", Sender::User).await.unwrap();
        w.fake.calls.lock().unwrap().clear();
        let (one, two) = (w.runner.clone(), w.runner.clone());
        let (first_task, second_task) = (w.task, second);
        let (a, b) = tokio::join!(tokio::spawn(async move { one.pump(first_task).await.unwrap() }), tokio::spawn(async move { two.pump(second_task).await.unwrap() }));
        let mut words = [word(&a.unwrap()), word(&b.unwrap())];
        words.sort_by_key(|(_, code)| *code);
        assert_eq!(words, [(State::Nothing, "at_capacity"), (State::Succeeded, "woke")]);
        assert_eq!(w.fake.commands().iter().filter(|call| call.starts_with("resume")).count(), 1, "two sessions were woken into one place");
        let states: Vec<String> = sqlx::query_scalar("SELECT state FROM follow_ups ORDER BY state").fetch_all(w.db.pool()).await.unwrap();
        assert_eq!(states, ["claimed", "queued"]);
    }

    /// And a wake that waited for its turn in the project decides by the
    /// limit as it is when its turn comes, like a start.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_wake_that_waited_for_its_turn_decides_by_the_limit_as_it_is_then() {
        for (before, after, comes_to) in [(2, 1, (State::Nothing, "at_capacity")), (1, 2, (State::Succeeded, "woke"))] {
            // A has stopped in a worktree of its own, and a message waits for it; B works in its own.
            let w = World::new().await;
            let second = w.new_task(2, "agreed").await;
            w.runner.start(w.task, "brief", Actor::User).await.unwrap();
            w.show(SESSIONS[0], Shown::NoProcess);
            w.runner.start(second, "brief", Actor::User).await.unwrap();
            w.fake.show(SESSIONS[1], None, Shown::Working, &w.checkout().join(".claude/worktrees/b-task"));
            sqlx::query("UPDATE projects_native SET max_running = ?").bind(before).execute(w.db.pool()).await.unwrap();
            w.queue.enqueue(1, "for the first", Sender::User).await.unwrap();
            // Something else is being set going in the project: the wake waits for its turn.
            let turn = w.runner.one_activation_in("pilot").await;
            let pumping = tokio::spawn({
                let (runner, task) = (w.runner.clone(), w.task);
                async move { runner.pump(task).await.unwrap() }
            });
            w.waits_for_its_turn().await;
            sqlx::query("UPDATE projects_native SET max_running = ?").bind(after).execute(w.db.pool()).await.unwrap();
            drop(turn);
            let report = tokio::time::timeout(Duration::from_secs(20), pumping).await.expect("the pump never ended").unwrap();
            assert_eq!(word(&report), comes_to, "the limit went from {before} to {after} while the wake waited: {report:?}");
            assert_eq!(w.fake.commands().iter().filter(|call| call.starts_with("resume")).count(), usize::from(comes_to.1 == "woke"), "{before} to {after}");
        }
    }

    /// Advisories 74b2e5c5 and f81e2474: Claude Code's list may go on showing
    /// a session that was just started or woken with no process for a
    /// moment. Until the list has shown the session alive, or that moment
    /// has passed, its "no process" is not believed: the session holds its
    /// place in the project, and is not woken a second time. A restart of
    /// the app changes nothing about that.
    #[tokio::test]
    async fn a_session_just_set_going_holds_its_place_until_the_list_can_be_believed() {
        let settle = Duration::from_millis(500);
        let past = settle + Duration::from_millis(60);

        // Started a moment ago, and the list shows it with no process, in the checkout itself.
        let w = World::settling(settle).await;
        let second = w.new_task(2, "agreed").await;
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        w.fake.calls.lock().unwrap().clear();
        // It is not woken on that showing, and no other task is started into the checkout it may be in.
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "just_set_going"), "{report:?}");
        let other = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "checkout_in_use"), "another task was started where a session had just been started: {other:?}");
        assert_eq!((w.fake.commands(), w.states().await), (vec![], vec!["queued 0".to_string()]));
        // When the list has had its time, what it shows is believed: no process, so the session is woken.
        tokio::time::sleep(past).await;
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"), "the list was still not believed when its moment had passed");

        // Woken a moment ago, and the list still shows it with no process.
        let w = World::settling(settle).await;
        let second = w.new_task(2, "agreed").await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.long_ago().await;
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        w.fake.wakes.lock().unwrap().push_back(Wake::WakesAndTheListDoesNotShowItYet);
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");
        // A second message does not wake it a second time: that would start a copy of a session that is alive.
        let (_, report) = w.runner.follow_up(w.task, "And the changelog.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "just_set_going"), "{report:?}");
        assert_eq!(w.fake.commands().iter().filter(|call| call.starts_with("resume")).count(), 1, "a session was woken twice");
        // It keeps its place in the checkout, and in the project's count.
        let other = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "checkout_in_use"), "another task was started where a session had just been woken: {other:?}");
        sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
        let other = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "at_capacity"), "a session that had just been woken was not counted: {other:?}");
        // The app is restarted meanwhile: a new runner over the same database does not believe the list either.
        let restarted = w.restarted(settle);
        let again = restarted.pump(w.task).await.unwrap();
        assert_eq!(word(&again), (State::Nothing, "just_set_going"), "after a restart, a session that had just been woken was woken again: {again:?}");
        let other = restarted.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "at_capacity"), "after a restart, a session that had just been woken was not counted: {other:?}");
        // Later the list is believed again: the session has stopped, and the other task is started.
        tokio::time::sleep(past).await;
        assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));

        // A wake that was never made, or that Claude Code refused, set nothing going: the next goes at once.
        let w = World::settling(settle).await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.long_ago().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.wakes.lock().unwrap().extend([Wake::NeverRuns, Wake::NotTrusted]);
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "wake_failed"), "{report:?}");
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Failed, "needs_trust"), "a wake that was never made kept the next one back");
        let (_, report) = w.runner.follow_up(w.task, "And the changelog.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "a wake Claude Code refused kept the next one back: {report:?}");

        // The same when the list shows no row at all for a session that was started a moment ago.
        let w = World::settling(Duration::from_secs(60)).await;
        let second = w.new_task(2, "agreed").await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.show(SESSIONS[0], Shown::Absent);
        let other = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "checkout_in_use"), "another task was started where a session had just been started, its row not being listed: {other:?}");
        w.long_ago().await;
        assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));

        // Once the list has shown the session alive, it has caught up: "no process" after that is believed
        // at once, long before the moment is over. Each of the four that look at the list sees it for itself.
        let long = Duration::from_secs(60);
        // A message for it finds it alive, and later finds it stopped.
        let w = World::settling(long).await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "waits_for_the_turn_end"), "{report:?}");
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"), "a session that had been seen alive was not believed to have stopped");
        // Another task's start finds it alive.
        let w = World::settling(long).await;
        let second = w.new_task(2, "agreed").await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Failed, "checkout_in_use"));
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        w.queue.enqueue(1, "Also update the README.", Sender::User).await.unwrap();
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"), "a session another task's start had seen alive was not believed to have stopped");
        // Deliver-now finds it alive, stops it, and wakes it with the message.
        let w = World::settling(long).await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.queue.enqueue(1, "Stop what you are doing and read this.", Sender::User).await.unwrap();
        assert_eq!(word(&w.runner.deliver_now(w.task, Actor::User).await.unwrap()), (State::Succeeded, "woke"), "a session that deliver-now had seen alive and stopped was not woken");
        // A stop you ask for finds it alive: once you take the hold off, a waiting message wakes it.
        let w = World::settling(long).await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.queue.enqueue(1, "Read this when you are back.", Sender::User).await.unwrap();
        assert_eq!(word(&w.runner.stop(w.task, Actor::User).await.unwrap()), (State::Succeeded, "stopped"));
        w.runner.hold(w.task, false, Actor::User).await.unwrap();
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"), "a session that your stop had seen alive was not believed to have stopped");

        // Advisory 2e892a2b: a time that cannot be read is not "no time". When the session was set going
        // is then not known, so it is taken to be now and written down as now: the doubt lasts its full
        // time, and ends like any other.
        let w = World::settling(long).await;
        let second = w.new_task(2, "agreed").await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        sqlx::query("UPDATE runs SET set_going_at = 'not a time'").execute(w.db.pool()).await.unwrap();
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        w.queue.enqueue(1, "Also update the README.", Sender::User).await.unwrap();
        let report = w.runner.pump(w.task).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "just_set_going"), "a time that could not be read let a session be woken: {report:?}");
        assert!(report.text.contains("could not be read"), "{}", report.text);
        let written: String = w.one("SELECT set_going_at FROM runs WHERE id = 1").await;
        assert!(chrono::DateTime::parse_from_rfc3339(&written).is_ok(), "what was written in its place is no time either: {written}");
        sqlx::query("UPDATE runs SET set_going_at = 'not a time'").execute(w.db.pool()).await.unwrap();
        let other = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "checkout_in_use"), "a time that could not be read gave a session's place away: {other:?}");
        w.long_ago().await;
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));
        // A look takes off only the mark it read with the run. One written since belongs to a later wake.
        let read_earlier = w.runner.live_run(w.task).await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        w.runner.set_going(read_earlier.id).await.unwrap();
        w.runner.caught_up(&read_earlier).await.unwrap();
        assert!(w.one::<Option<String>>("SELECT set_going_at FROM runs WHERE id = 1").await.is_some(), "a look made before a wake took that wake's mark off");
        // A time ahead of the clock (the clock was set back since) is as good as now.
        sqlx::query("UPDATE runs SET set_going_at = '2999-01-01T00:00:00.000Z'").execute(w.db.pool()).await.unwrap();
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        w.queue.enqueue(1, "And the changelog.", Sender::User).await.unwrap();
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "just_set_going"), "a time ahead of the clock was taken for long ago");
    }

    /// Findings 4b13119a, c7d0f18d, 84942cb1: a wake that was begun and has
    /// not been settled may still be on its way, whatever the list shows
    /// meanwhile (no process, alive, or no row at all) and however long ago
    /// it was. Until it is settled the session is not woken again and keeps
    /// its place; a restart of the app changes nothing about that. Only what
    /// belongs to that wake settles it: its own answer, its message in the
    /// session's record, or the user's word.
    #[tokio::test]
    async fn a_wake_that_was_begun_and_is_not_settled_is_not_made_a_second_time() {
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        w.fake.calls.lock().unwrap().clear();
        // The wake is made, and whoever asked for it goes away before it answers. The command goes on by itself.
        w.fake.wakes.lock().unwrap().push_back(Wake::IsStillOnItsWayWhenItsCallerGoesAway);
        let cut = tokio::time::timeout(Duration::from_millis(300), w.runner.follow_up(w.task, "Also update the README.", Actor::User)).await;
        assert!(cut.is_err(), "the wake answered");
        assert_eq!(w.states().await, ["claimed 1"]);
        // The app comes back: a new runner over the same database looks again. The list shows what it showed before.
        let again = w.restarted(Duration::ZERO);
        let settled = again.reconcile().await.unwrap();
        assert_eq!(settled.iter().map(word).collect::<Vec<_>>(), [(State::Unknown, "outcome_unknown")]);
        // A second message does not wake the session a second time,
        let (_, report) = again.follow_up(w.task, "And the changelog.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "wake_unsettled"), "a session whose wake may still be on its way was woken again: {report:?}");
        // and no other task is started into the checkout that wake may still reach.
        let other = again.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "checkout_in_use"), "another task was started where a wake may still arrive: {other:?}");
        let made = w.fake.commands().into_iter().filter(|call| call.starts_with("resume") || call.starts_with("launch")).count();
        assert_eq!(made, 1, "a second session was set going while the first wake was not settled");

        // Finding c7d0f18d: the session is seen running, and not by this wake's doing: its user has
        // attached to it. That a session is alive says nothing about a command that is still on its way.
        w.fake.show(SESSIONS[0], None, Shown::Working, &w.checkout());
        let looked = again.reconcile().await.unwrap();
        assert_eq!(looked.iter().map(word).collect::<Vec<_>>(), [(State::Unknown, "outcome_unknown")], "a wake was settled because its session was alive");
        assert_eq!(word(&again.pump(w.task).await.unwrap()), (State::Nothing, "waits_for_the_turn_end"));
        // Advisory 8eda978f: nor is the second message given to the session when that turn of theirs
        // ends. It would reach the session before the first, whose wake is still on its way.
        assert!(w.queue.claim(1, Route::TurnEnd).await.unwrap().is_none(), "a later message was given at a turn's end while an earlier wake was not settled");
        // "Deliver now" does not stop the running session for a wake that cannot be made.
        let report = again.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "wake_unsettled"), "{report:?}");
        assert!(w.fake.commands().iter().all(|call| !call.starts_with("stop")), "a session was stopped for a delivery that could not be made");
        // Their turn ends and the session stops. The first wake is still on its way: nothing has changed for it.
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        let report = again.pump(w.task).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "wake_unsettled"), "a session was woken again because it had been seen alive meanwhile: {report:?}");
        let other = again.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "checkout_in_use"), "another task was started where a wake may still arrive: {other:?}");
        let made = w.fake.commands().into_iter().filter(|call| call.starts_with("resume") || call.starts_with("launch")).count();
        assert_eq!(made, 1, "a second session was set going while the first wake was not settled");

        // The first wake arrives after all, and the session takes its message, once. Being alive again
        // still settles nothing; its message in the session's own record does (whoever reads that
        // record accepts the message).
        w.fake.arrive();
        assert_eq!(w.fake.taken.lock().unwrap().len(), 1);
        assert_eq!(again.reconcile().await.unwrap().iter().map(word).collect::<Vec<_>>(), [(State::Unknown, "outcome_unknown")]);
        let first = w.queue.for_run(1).await.unwrap()[0].tag.clone();
        assert!(w.queue.accept(&first).await.unwrap());
        // That acceptance is what settles the wake, there and then: nobody has to look again first.
        assert_eq!(w.ops().await[1], "resume user succeeded woke");
        assert_eq!(again.reconcile().await.unwrap().len(), 0);
        // The second message goes to the session when its turn ends,
        let given = w.queue.claim(1, Route::TurnEnd).await.unwrap().expect("the second message, at the turn's end");
        assert_eq!(given.follow_up.text, "And the changelog.");
        // and a third one wakes it once it has stopped.
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        let (_, report) = again.follow_up(w.task, "And the licence.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");
        assert_eq!(w.fake.taken.lock().unwrap().len(), 2);

        // Finding 84942cb1: the same wake, and the session's row is gone from the list meanwhile. A row
        // that is missing does not say that the command can no longer arrive: the session's place is kept.
        let (w, again) = a_wake_cut_short().await;
        let second = w.new_task(2, "agreed").await;
        w.show(SESSIONS[0], Shown::Absent);
        let other = again.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "checkout_in_use"), "another task was started where a wake may still arrive, its session's row being gone: {other:?}");
        sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
        let other = again.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "at_capacity"), "a session whose wake may still arrive was not counted, its row being gone: {other:?}");
        assert!(w.fake.commands().iter().all(|call| !call.starts_with("launch")));

        // The same wake, never seen running: but the session's own record shows its message (whoever
        // reads that record has accepted it). The wake arrived, the session did its turn and stopped.
        let (w, again) = a_wake_cut_short().await;
        let first = w.queue.for_run(1).await.unwrap()[0].tag.clone();
        assert!(w.queue.accept(&first).await.unwrap());
        assert_eq!(word(&again.pump(w.task).await.unwrap()), (State::Succeeded, "woke"), "a wake whose message had arrived still held the session back");
        assert_eq!(w.ops().await[1], "resume user succeeded woke");

        // The same wake, and nothing is ever seen of it. Only you can say that it did not arrive.
        let (w, again) = a_wake_cut_short().await;
        assert_eq!(word(&again.release(w.task, Actor::Driver).await.unwrap()), (State::Failed, "users_only"));
        assert_eq!(word(&again.pump(w.task).await.unwrap()), (State::Nothing, "wake_unsettled"));
        // Advisory 1d1fbc54: giving the wake up and making its message yours to decide are one change.
        // If the second cannot be written, the first is not written either.
        sqlx::query("CREATE TRIGGER no_decision BEFORE UPDATE OF state ON follow_ups WHEN NEW.state = 'uncertain' BEGIN SELECT RAISE(ABORT, 'the message could not be written'); END")
            .execute(w.db.pool())
            .await
            .unwrap();
        assert!(again.release(w.task, Actor::User).await.is_err());
        let left = (w.ops().await[1].clone(), w.states().await);
        assert_eq!(left, ("resume user unknown outcome_unknown".to_string(), vec!["claimed 1".to_string(), "queued 0".to_string()]), "a wake was given up and its message left as it was");
        sqlx::query("DROP TRIGGER no_decision").execute(w.db.pool()).await.unwrap();
        // Your word needs nothing from the list, which may not even be readable.
        w.fake.unreadable.store(true, Ordering::SeqCst);
        let report = again.release(w.task, Actor::User).await.unwrap();
        w.fake.unreadable.store(false, Ordering::SeqCst);
        assert_eq!(word(&report), (State::Succeeded, "released"), "{report:?}");
        // The wake is given up; its message is yours to decide; the run and its session stay the task's.
        assert_eq!(w.ops().await[1], "resume user failed released");
        assert_eq!(w.states().await, ["uncertain 1", "queued 0"]);
        assert_eq!(w.one::<Option<String>>("SELECT ended_at FROM runs").await, None);
        // The next message wakes the session.
        assert_eq!(word(&again.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));
        assert_eq!(word(&again.release(w.task, Actor::User).await.unwrap()), (State::Failed, "nothing_to_release"));
        // Nor is there anything to give up once it has stopped again with no wake unsettled.
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        let report = again.release(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "nothing_to_release"), "a wake was given up where none was unsettled: {report:?}");

        // The same wake, and the session is running when you give the wake up, whatever set it going.
        // That it runs does not say the wake arrived: it is yours to give up all the same.
        let (w, again) = a_wake_cut_short().await;
        w.fake.show(SESSIONS[0], None, Shown::Working, &w.checkout());
        let report = again.release(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "released"), "{report:?}");
        assert_eq!((w.ops().await[1].as_str(), w.states().await), ("resume user failed released", vec!["uncertain 1".to_string(), "queued 0".to_string()]));

        // A wake whose own answer says nothing, and whose message was accepted from the session's record
        // before that answer came: it is settled, and stays settled. The next message goes at the turn's end.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.wakes.lock().unwrap().push_back(Wake::IsAcceptedBeforeItAnswersWithAnError);
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "a wake whose message had arrived was written down as not known: {report:?}");
        assert_eq!((w.states().await, w.ops().await[1].clone()), (vec!["accepted 1".to_string()], "resume user succeeded woke".to_string()));
        w.queue.enqueue(1, "And the changelog.", Sender::User).await.unwrap();
        assert!(w.queue.claim(1, Route::TurnEnd).await.unwrap().is_some(), "a wake that had arrived kept the next message from the turn's end");
        // Finding fd98cabb: an acceptance is not written over. Should "not known" ever stand on a wake
        // whose message is accepted, the next message is not kept from a turn's end by it,
        sqlx::query("UPDATE ops SET state = 'unknown' WHERE kind = 'resume'").execute(w.db.pool()).await.unwrap();
        w.queue.enqueue(1, "And the licence.", Sender::User).await.unwrap();
        assert!(w.queue.claim(1, Route::TurnEnd).await.unwrap().is_some(), "a wake whose message is accepted kept the next message back");
        // writing "not known" for that wake changes nothing: its message is accepted,
        let wake: i64 = w.one("SELECT id FROM ops WHERE kind = 'resume'").await;
        sqlx::query("UPDATE ops SET state = 'succeeded' WHERE kind = 'resume'").execute(w.db.pool()).await.unwrap();
        let report = w.runner.wake_not_known(wake, 1, "a late answer that says nothing".to_string()).await.unwrap();
        assert_eq!((word(&report), w.ops().await[1].clone()), ((State::Succeeded, "woke"), "resume user succeeded woke".to_string()), "an accepted wake was written down as not known");
        // and a look puts such a record right.
        sqlx::query("UPDATE ops SET state = 'unknown' WHERE kind = 'resume'").execute(w.db.pool()).await.unwrap();
        assert_eq!(w.runner.reconcile().await.unwrap().iter().map(word).collect::<Vec<_>>(), [(State::Succeeded, "woke")]);
        assert_eq!(w.ops().await[1], "resume user succeeded woke");

        // No restart and no second look: whoever asked went away, the wake is still written down as under
        // way, and that holds the session back just the same.
        let w = World::new().await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        w.fake.wakes.lock().unwrap().push_back(Wake::IsStillOnItsWayWhenItsCallerGoesAway);
        let cut = tokio::time::timeout(Duration::from_millis(300), w.runner.follow_up(w.task, "Also update the README.", Actor::User)).await;
        assert!(cut.is_err(), "the wake answered");
        assert_eq!(w.ops().await[1], "resume user running ");
        w.queue.enqueue(1, "And the changelog.", Sender::User).await.unwrap();
        let report = w.runner.pump(w.task).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "wake_unsettled"), "a wake still written down as under way did not hold the session back: {report:?}");
    }

    /// Finding 93cb5521: a stop or a removal that was begun and is not
    /// settled may still be on its way. Until it is settled nothing is sent
    /// to the session by itself: it is not woken, and a turn of it that ends
    /// is given no waiting message. A removal that arrives late would
    /// otherwise take the work of a session that had just been set going.
    #[tokio::test]
    async fn a_stop_or_a_removal_that_is_not_settled_keeps_messages_from_the_session() {
        // A removal was asked for, and whoever asked went away before Claude Code answered. The command
        // goes on by itself. The app has come back and looked again. A message for the session does not wake it,
        let (w, again) = a_removal_cut_short().await;
        let (_, report) = again.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "operation_unsettled"), "a session whose removal may still be on its way was woken: {report:?}");
        // a turn of it that ends is given nothing,
        assert!(w.queue.claim(1, Route::TurnEnd).await.unwrap().is_none(), "a message was given to a session whose removal may still be on its way");
        // and "deliver now" neither stops it nor wakes it.
        let report = again.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "operation_unsettled"), "{report:?}");
        assert_eq!((w.fake.commands(), w.states().await), (vec![format!("remove {} -", short(SESSIONS[0]))], vec!["queued 0".to_string()]), "something was sent to the session");
        // Nor when the session is running meanwhile: it is not stopped for a delivery that cannot be made.
        w.show(SESSIONS[0], Shown::Working);
        let report = again.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "operation_unsettled"), "{report:?}");
        assert!(w.fake.commands().iter().all(|call| !call.starts_with("stop")), "a session was stopped for a delivery that could not be made");
        // The removal arrives: the session is gone, and asking for it again ends the run.
        w.fake.removal_arrives();
        assert_eq!(word(&again.remove(w.task, Actor::User, None).await.unwrap()), (State::Succeeded, "already_gone"));
        assert!(w.one::<Option<String>>("SELECT ended_at FROM runs").await.is_some());

        // The same removal, and nothing is ever seen of it. Only you can say that it did not happen;
        // then the message wakes the session.
        let (w, again) = a_removal_cut_short().await;
        let (_, report) = again.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "operation_unsettled"), "{report:?}");
        assert_eq!(word(&again.release(w.task, Actor::Driver).await.unwrap()), (State::Failed, "users_only"));
        let report = again.release(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "released"), "{report:?}");
        assert_eq!(w.ops().await[1], "remove user failed released");
        assert_eq!(word(&again.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));

        // A removal that Claude Code refuses is settled by that answer: nothing is held back.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.removes.lock().unwrap().push_back(Remove::Refuses("kept 2db186c2 — its worktree is still at “/x/a-task”\n  1 unpushed commit on “a-task”. It exists on no remote, so deleting the worktree would lose it.\n  push it and run 'claude rm 2db186c2' again, or discard the worktree and its commits: claude rm 2db186c2 --discard-unpushed abc1234@a-task\n"));
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Failed, "refused_by_claude"));
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "a removal that was refused held the session back: {report:?}");

        // "Deliver now", cut short while it was stopping the session: its stop may still be on its way.
        let w = started().await;
        w.runner.follow_up(w.task, "Stop what you are doing and read this.", Actor::User).await.unwrap();
        *w.fake.stop_gate.lock().unwrap() = Some(Arc::new(tokio::sync::Semaphore::new(0)));
        let cut = tokio::time::timeout(Duration::from_millis(300), w.runner.deliver_now(w.task, Actor::User)).await;
        assert!(cut.is_err(), "the stop answered");
        *w.fake.stop_gate.lock().unwrap() = None;
        w.show(SESSIONS[0], Shown::NoProcess);
        let report = w.runner.pump(w.task).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "operation_unsettled"), "a session was woken while a stop of it may still be on its way: {report:?}");
        assert!(w.queue.claim(1, Route::TurnEnd).await.unwrap().is_none());
        assert_eq!(word(&w.runner.release(w.task, Actor::User).await.unwrap()), (State::Succeeded, "released"));
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));

        // A stop you asked for, cut short. The task is on hold already; taking the hold off sends nothing
        // while that stop is not settled.
        let w = started().await;
        w.queue.enqueue(1, "Read this when you are back.", Sender::User).await.unwrap();
        *w.fake.stop_gate.lock().unwrap() = Some(Arc::new(tokio::sync::Semaphore::new(0)));
        let cut = tokio::time::timeout(Duration::from_millis(300), w.runner.stop(w.task, Actor::User)).await;
        assert!(cut.is_err(), "the stop answered");
        *w.fake.stop_gate.lock().unwrap() = None;
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 1);
        w.runner.hold(w.task, false, Actor::User).await.unwrap();
        assert!(w.queue.claim(1, Route::TurnEnd).await.unwrap().is_none(), "a turn's end was given a message while a stop of the session may still be on its way");
        w.show(SESSIONS[0], Shown::NoProcess);
        let report = w.runner.pump(w.task).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "operation_unsettled"), "{report:?}");
        assert_eq!(word(&w.runner.release(w.task, Actor::User).await.unwrap()), (State::Succeeded, "released"));
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));
    }

    /// Finding b1e4930a: the same when nobody went away, and the command's
    /// own answer is what is not known: it was killed at its time limit, its
    /// end was not seen, or it ended with an error that is no refusal anybody
    /// recorded. What the list shows at that moment settles nothing.
    #[tokio::test]
    async fn a_stop_or_a_removal_whose_answer_is_not_known_keeps_messages_from_the_session() {
        let unknown = [Stop::TimesOutAndTheSessionGoesOn, Stop::TimesOutAndTheSessionStops, Stop::IsLostAndTheSessionStops, Stop::ExitsWithAnError];

        // "Deliver now": its stop is not known to have gone out. The session is not woken, whatever the
        // list shows of it, and a turn of it that ends is given nothing.
        for how in unknown {
            let w = started().await;
            w.runner.follow_up(w.task, "Stop what you are doing and read this.", Actor::User).await.unwrap();
            w.fake.stops.lock().unwrap().push_back(how);
            let report = w.runner.deliver_now(w.task, Actor::User).await.unwrap();
            assert_eq!(word(&report), (State::Unknown, "outcome_unknown"), "{how:?}: {report:?}");
            assert_eq!(w.fake.commands(), [format!("stop {}", short(SESSIONS[0]))], "{how:?}: a session was woken after a stop that is not known to have gone out");
            assert!(w.queue.claim(1, Route::TurnEnd).await.unwrap().is_none(), "{how:?}: a turn's end was given a message");
            w.show(SESSIONS[0], Shown::NoProcess);
            assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "operation_unsettled"), "{how:?}");
            assert_eq!(w.states().await, ["queued 0"], "{how:?}");
            // Your word settles it.
            assert_eq!(word(&w.runner.release(w.task, Actor::User).await.unwrap()), (State::Succeeded, "released"), "{how:?}");
            assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"), "{how:?}");
        }
        // A stop that was never run sent nothing: the message goes at the session's next turn end, as before.
        let w = started().await;
        w.runner.follow_up(w.task, "Stop what you are doing and read this.", Actor::User).await.unwrap();
        w.fake.stops.lock().unwrap().push_back(Stop::NeverRuns);
        let report = w.runner.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "not_run"), "{report:?}");
        assert!(report.text.contains("was not found"), "{}", report.text);
        assert!(w.queue.claim(1, Route::TurnEnd).await.unwrap().is_some(), "a stop that was never run held a message back");

        // A stop you ask for: the same. The task is on hold; taking the hold off sends nothing while the
        // stop is not settled.
        for how in unknown {
            let w = started().await;
            w.queue.enqueue(1, "Read this when you are back.", Sender::User).await.unwrap();
            w.fake.stops.lock().unwrap().push_back(how);
            let report = w.runner.stop(w.task, Actor::User).await.unwrap();
            assert_eq!(word(&report), (State::Unknown, "outcome_unknown"), "{how:?}: {report:?}");
            assert!(report.text.contains("on hold"), "{how:?}: {}", report.text);
            assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 1, "{how:?}");
            w.runner.hold(w.task, false, Actor::User).await.unwrap();
            assert!(w.queue.claim(1, Route::TurnEnd).await.unwrap().is_none(), "{how:?}: a turn's end was given a message");
            w.show(SESSIONS[0], Shown::NoProcess);
            assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "operation_unsettled"), "{how:?}");
            assert_eq!(word(&w.runner.release(w.task, Actor::User).await.unwrap()), (State::Succeeded, "released"), "{how:?}");
            assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"), "{how:?}");
        }
        let w = started().await;
        w.fake.stops.lock().unwrap().push_back(Stop::NeverRuns);
        let report = w.runner.stop(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "not_run"), "{report:?}");
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 1, "you asked for a stop: the task is held all the same");

        // A removal whose end was not seen, or that ended with an error that is no refusal: not known.
        for how in [Remove::IsLost, Remove::Refuses("error: the service could not be reached\n")] {
            let w = started().await;
            w.show(SESSIONS[0], Shown::NoProcess);
            w.fake.removes.lock().unwrap().push_back(how);
            let report = w.runner.remove(w.task, Actor::User, None).await.unwrap();
            assert_eq!(word(&report), (State::Unknown, "outcome_unknown"), "{how:?}: {report:?}");
            assert_eq!(w.one::<Option<String>>("SELECT ended_at FROM runs").await, None, "{how:?}");
            let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
            assert_eq!(word(&report), (State::Nothing, "operation_unsettled"), "{how:?}: a session whose removal is not known to have failed was woken: {report:?}");
            assert!(w.queue.claim(1, Route::TurnEnd).await.unwrap().is_none(), "{how:?}");
        }
        // One that was never run sent nothing, and holds nothing back.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.removes.lock().unwrap().push_back(Remove::NeverRuns);
        let report = w.runner.remove(w.task, Actor::User, Some("x y")).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "not_run"), "{report:?}");
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");
    }

    /// Advisory c160f10e: a removal that is not settled may still reach the
    /// place its session was in. If that is the checkout itself, or cannot be
    /// told, no other task is put there meanwhile. A session in a worktree of
    /// its own keeps nobody out, and takes no place in the project's count.
    #[tokio::test]
    async fn a_removal_that_is_not_settled_keeps_others_out_of_the_checkout_its_session_was_in() {
        // The session stopped in the checkout itself, and its removal is not known to have failed.
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        w.fake.removes.lock().unwrap().push_back(Remove::IsLost);
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Unknown, "outcome_unknown"));
        let other = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "checkout_in_use"), "another task was started where a removal may still arrive: {other:?}");
        assert!(other.text.contains("task 1"), "{}", other.text);
        // Where it was cannot be told any more: its row is gone. The same.
        w.show(SESSIONS[0], Shown::Absent);
        let other = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "checkout_in_use"), "{other:?}");
        // Asking for the removal again finds the session gone, and ends the run: the checkout is free.
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Succeeded, "already_gone"));
        assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));

        // A session in a worktree of its own: its unsettled removal keeps nobody out, and is not counted.
        let w = World::new().await;
        sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
        let second = w.new_task(2, "agreed").await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.removes.lock().unwrap().push_back(Remove::IsLost);
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Unknown, "outcome_unknown"));
        let other = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Succeeded, "started"), "a removal in a worktree of its own kept another task out: {other:?}");
    }

    /// A session with no process; its removal was asked for, and whoever
    /// asked went away before Claude Code answered; the app came back (a new
    /// runner that has looked again).
    async fn a_removal_cut_short() -> (World, Runner) {
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.fake.removes.lock().unwrap().push_back(Remove::IsStillOnItsWayWhenItsCallerGoesAway);
        let cut = tokio::time::timeout(Duration::from_millis(300), w.runner.remove(w.task, Actor::User, None)).await;
        assert!(cut.is_err(), "the removal answered");
        let again = w.restarted(Duration::ZERO);
        let settled = again.reconcile().await.unwrap();
        assert_eq!(settled.iter().map(word).collect::<Vec<_>>(), [(State::Unknown, "outcome_unknown")]);
        (w, again)
    }

    /// A session stopped in the checkout itself; a wake of it was made, and
    /// whoever asked went away before it answered; the app came back (a new
    /// runner that has looked again); and a second message waits.
    async fn a_wake_cut_short() -> (World, Runner) {
        let w = World::new().await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        w.fake.calls.lock().unwrap().clear();
        w.fake.wakes.lock().unwrap().push_back(Wake::IsStillOnItsWayWhenItsCallerGoesAway);
        let cut = tokio::time::timeout(Duration::from_millis(300), w.runner.follow_up(w.task, "Also update the README.", Actor::User)).await;
        assert!(cut.is_err(), "the wake answered");
        let again = w.restarted(Duration::ZERO);
        again.reconcile().await.unwrap();
        let (_, report) = again.follow_up(w.task, "And the changelog.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "wake_unsettled"), "{report:?}");
        (w, again)
    }

    #[tokio::test]
    async fn why_a_message_waits_is_kept_on_its_run_until_it_goes_or_nothing_waits() {
        let w = started().await;
        let why = "SELECT waits_because FROM runs";
        assert_eq!(w.one::<Option<String>>(why).await, None);
        // Alive: the message goes at the turn's end, and the run says so.
        w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(w.one::<Option<String>>(why).await.as_deref(), Some("waits_for_the_turn_end: the session is alive; the message goes at its next turn end"));
        // On hold: the next try says that instead.
        w.runner.hold(w.task, true, Actor::User).await.unwrap();
        w.show(SESSIONS[0], Shown::NoProcess);
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "held"));
        assert_eq!(w.one::<Option<String>>(why).await.as_deref(), Some("held: the task is on hold"));
        // Off hold, with no process: it is sent, and nothing is said to wait.
        w.runner.hold(w.task, false, Actor::User).await.unwrap();
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));
        assert_eq!(w.one::<Option<String>>(why).await, None);
        // Nothing waits: nothing is said to, whatever was said before.
        sqlx::query("UPDATE runs SET waits_because = 'held: said earlier'").execute(w.db.pool()).await.unwrap();
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "nothing_waiting"));
        assert_eq!(w.one::<Option<String>>(why).await, None);
        // "Deliver now" says why its message waits, too, when its wake is held back.
        w.show(SESSIONS[0], Shown::Working);
        w.runner.follow_up(w.task, "And the changelog.", Actor::User).await.unwrap();
        sqlx::query("UPDATE projects_native SET max_running = 0").execute(w.db.pool()).await.unwrap();
        w.runner.deliver_now(w.task, Actor::User).await.unwrap();
        assert!(w.one::<Option<String>>(why).await.unwrap().starts_with("at_capacity: "), "{:?}", w.one::<Option<String>>(why).await);
    }

    #[tokio::test]
    async fn a_start_that_is_not_settled_is_looked_for_again_by_its_name() {
        let w = World::new().await;
        // No run at all: nothing to look for.
        assert_eq!(w.runner.look_again(w.task).await.unwrap(), None);
        w.fake.launches.lock().unwrap().push_back(Launch::IsLostAndNothingRuns);
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Unknown, "outcome_unknown"));
        // Nothing under its name: looked for, not found, and the run keeps its place.
        let again = w.runner.look_again(w.task).await.unwrap().unwrap();
        assert_eq!(word(&again), (State::Unknown, "outcome_unknown"), "{again:?}");
        assert_eq!(w.one::<Option<String>>("SELECT ended_at FROM runs").await, None);
        // The session shows under the run's name: it is the run's. Nothing is run for it.
        let name: String = w.one("SELECT name_tag FROM runs").await;
        w.fake.show(SESSIONS[3], Some(&name), Shown::Working, &w.checkout());
        let again = w.runner.look_again(w.task).await.unwrap().unwrap();
        assert_eq!(word(&again), (State::Succeeded, "started"), "{again:?}");
        assert_eq!(w.one::<Option<String>>("SELECT claude_session_id FROM runs").await.as_deref(), Some(SESSIONS[3]));
        assert_eq!(w.one::<String>("SELECT status FROM tasks").await, "running");
        assert_eq!(w.ops().await, ["start user succeeded started"]);
        assert_eq!(w.fake.commands().len(), 1, "looking again ran a command");
        // Settled: there is nothing more to look for.
        assert_eq!(w.runner.look_again(w.task).await.unwrap(), None);

        // An operation of another kind that is not settled is not this look's: it stays as it is.
        let (w, again) = a_wake_cut_short().await;
        let before = w.ops().await;
        assert_eq!(again.look_again(w.task).await.unwrap(), None);
        assert_eq!(w.ops().await, before);
    }

    #[tokio::test]
    async fn looking_again_touches_nothing_but_a_start_that_is_not_settled() {
        // A start whose session is on record, and whose operation was never
        // closed (the app went away between the two writes): there is
        // nothing to look for. Closing it is for `reconcile`.
        let w = started().await;
        sqlx::query("UPDATE ops SET state = 'running', outcome = NULL WHERE kind = 'start'").execute(w.db.pool()).await.unwrap();
        assert_eq!(w.runner.look_again(w.task).await.unwrap(), None);
        assert_eq!(w.ops().await, ["start user running "]);
        assert_eq!(w.fake.calls(), [] as [String; 0], "the list was read for a run whose session is known");

        // A start that is not settled, and after it an operation of another
        // kind that was left open: the start is looked for, and the other is
        // not judged.
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::IsLostAndNothingRuns);
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Unknown, "outcome_unknown"));
        sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) SELECT task_id, run_id, 'release', 'user', '{}', 'running', 'then' FROM ops WHERE kind = 'start'")
            .execute(w.db.pool())
            .await
            .unwrap();
        let name: String = w.one("SELECT name_tag FROM runs").await;
        w.fake.show(SESSIONS[3], Some(&name), Shown::Working, &w.checkout());
        let again = w.runner.look_again(w.task).await.unwrap().unwrap();
        assert_eq!(word(&again), (State::Succeeded, "started"), "{again:?}");
        assert_eq!(w.ops().await, ["start user succeeded started", "release user running "]);

        // A start that is written down as failed, on a run that was left
        // open: no state this code leaves, made by hand. It is settled, so
        // it is not looked for.
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::IsLostAndNothingRuns);
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        sqlx::query("UPDATE ops SET state = 'failed', outcome = 'not_started: by hand'").execute(w.db.pool()).await.unwrap();
        let name: String = w.one("SELECT name_tag FROM runs").await;
        w.fake.show(SESSIONS[3], Some(&name), Shown::Working, &w.checkout());
        assert_eq!(w.runner.look_again(w.task).await.unwrap(), None);
        assert_eq!(w.ops().await, ["start user failed not_started"]);
        assert_eq!(w.one::<Option<String>>("SELECT claude_session_id FROM runs").await, None);
    }

    #[tokio::test]
    async fn looking_again_waits_for_a_start_that_is_under_way() {
        let w = World::new().await;
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.fake.gate.lock().unwrap() = Some(gate.clone());
        let starting = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move { runner.start(task, "brief", Actor::User).await.unwrap() }
        });
        while w.fake.commands().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // The start is written down as under way, and its launch has not answered.
        let looking = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move { runner.look_again(task).await.unwrap() }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!looking.is_finished(), "a start that is under way was judged by somebody else");
        gate.add_permits(1);
        let in_time = |handle| tokio::time::timeout(Duration::from_secs(20), handle);
        assert_eq!(word(&in_time(starting).await.expect("the start never ended").unwrap()), (State::Succeeded, "started"));
        assert_eq!(tokio::time::timeout(Duration::from_secs(20), looking).await.expect("the look never ended").unwrap(), None);
        assert_eq!(w.ops().await, ["start user succeeded started"]);
    }

    /// Advisory fa1fdd99: a run and its operation are written down together, or neither is.
    #[tokio::test]
    async fn a_run_and_its_operation_are_written_down_together_or_not_at_all() {
        let w = World::new().await;
        sqlx::query("CREATE TRIGGER no_link BEFORE UPDATE OF run_id ON ops BEGIN SELECT RAISE(ABORT, 'the link could not be written'); END").execute(w.db.pool()).await.unwrap();
        assert!(w.runner.start(w.task, "brief", Actor::User).await.is_err());
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM runs").await, 0, "a run was left behind without its operation");
        assert_eq!(w.fake.commands(), [] as [String; 0]);
        sqlx::query("DROP TRIGGER no_link").execute(w.db.pool()).await.unwrap();
        // The operation that never got its run is known not to have started, and the task is free.
        assert_eq!(w.runner.reconcile().await.unwrap().iter().map(word).collect::<Vec<_>>(), [(State::Failed, "not_started")]);
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
    }

    #[tokio::test]
    async fn operations_left_open_when_the_app_went_away_are_settled_by_looking() {
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        // As a crash leaves them: a start with no run yet, and a wake under way.
        let second = w.new_task(2, "agreed").await;
        sqlx::query("INSERT INTO ops (task_id, kind, requested_by, state, started_at) VALUES (?, 'start', 'user', 'running', 'then')").bind(second).execute(w.db.pool()).await.unwrap();
        let tag = w.queue.enqueue(1, "in flight", Sender::User).await.unwrap();
        let out = w.queue.claim(1, Route::Resume).await.unwrap().unwrap();
        sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (?, 1, 'resume', 'user', ?, 'running', 'then')")
            .bind(w.task)
            .bind(json!({"tag": tag, "offer": out.offer}).to_string())
            .execute(w.db.pool())
            .await
            .unwrap();
        sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, state, started_at) VALUES (?, 1, 'stop', 'user', 'running', 'then')").bind(w.task).execute(w.db.pool()).await.unwrap();

        // And a start that had written its run down and went away before the launch was made.
        let third = w.new_task(3, "agreed").await;
        sqlx::query("INSERT INTO runs (task_id, name_tag, started_at) VALUES (?, 'bhq-pilot-t3-r1-0000', 'then')").bind(third).execute(w.db.pool()).await.unwrap();
        sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, state, started_at) VALUES (?, 2, 'start', 'user', 'running', 'then')").bind(third).execute(w.db.pool()).await.unwrap();

        let settled = w.runner.reconcile().await.unwrap();
        assert_eq!(
            settled.iter().map(word).collect::<Vec<_>>(),
            [(State::Failed, "not_started"), (State::Unknown, "outcome_unknown"), (State::Unknown, "outcome_unknown"), (State::Failed, "not_started")]
        );
        assert!(w.one::<Option<String>>("SELECT ended_at FROM runs WHERE id = 2").await.is_some(), "a run that was never launched kept its place");
        // Nothing was run to find out, and the message that may have gone out is not sent again.
        assert_eq!(w.fake.commands(), [] as [String; 0]);
        assert_eq!(w.states().await, ["claimed 1"]);
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM ops WHERE state = 'running'").await, 0);
        // The wake's session is alive when looked at again. That alone does not say the wake arrived.
        w.show(SESSIONS[0], Shown::Working);
        let again = w.runner.reconcile().await.unwrap();
        assert!(again.iter().all(|report| report.state == State::Unknown), "a wake was settled because its session was alive: {again:?}");
        assert_eq!(w.states().await, ["claimed 1"]);
        // Its message in the session's own record does, there and then.
        assert!(w.queue.accept(&tag).await.unwrap());
        assert!(w.ops().await.contains(&"resume user succeeded woke".to_string()), "{:?}", w.ops().await);
        // The stop that was cut short is not settled by that: it is another operation.
        let again = w.runner.reconcile().await.unwrap();
        assert_eq!(again.iter().map(word).collect::<Vec<_>>(), [(State::Unknown, "outcome_unknown")], "{again:?}");
    }

    /// Finding c02cc2c1: looking again acts on an operation as it is once
    /// its task's turn has come, not as it was when the open operations were
    /// listed. A start that is under way gets its run while the look waits.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn looking_again_reads_an_operation_anew_once_its_turn_has_come() {
        let w = World::new().await;
        w.fake.launches.lock().unwrap().push_back(Launch::IsLostAndNothingRuns);
        // A start is under way: written down, its run not yet. It waits at its look at the list.
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.fake.list_gate.lock().unwrap() = Some(gate.clone());
        let starting = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move { runner.start(task, "brief", Actor::User).await.unwrap() }
        });
        while w.fake.calls().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(w.one::<Option<i64>>("SELECT run_id FROM ops").await, None);
        // Looking again begins now: it finds the operation without a run, and waits for the task.
        let looking = tokio::spawn({
            let runner = w.runner.clone();
            async move { runner.reconcile().await.unwrap() }
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!looking.is_finished(), "looking again did not wait for the start that was under way");
        // The start goes on: it writes its run down, launches, and ends unknown with nothing listed.
        *w.fake.list_gate.lock().unwrap() = None;
        gate.add_permits(8);
        let limit = Duration::from_secs(20);
        assert_eq!(word(&tokio::time::timeout(limit, starting).await.expect("the start never ended").unwrap()), (State::Unknown, "outcome_unknown"));
        let settled = tokio::time::timeout(limit, looking).await.expect("looking again never ended").unwrap();
        assert_eq!(settled.iter().map(word).collect::<Vec<_>>(), [(State::Unknown, "outcome_unknown")], "a start that was made was settled as one never made");
        assert_eq!(w.one::<Option<String>>("SELECT ended_at FROM runs").await, None);
        // Its session shows up later: it is taken as the run's, and nothing was launched twice.
        let name: String = w.one("SELECT name_tag FROM runs").await;
        w.fake.show(SESSIONS[3], Some(&name), Shown::Working, &w.checkout());
        let settled = w.runner.reconcile().await.unwrap();
        assert_eq!(settled.iter().map(word).collect::<Vec<_>>(), [(State::Succeeded, "started")], "the session of a start that was made could not be taken any more");
        assert_eq!(w.one::<Option<String>>("SELECT claude_session_id FROM runs").await.as_deref(), Some(SESSIONS[3]));
        assert_eq!(w.fake.commands().len(), 1, "the task was launched twice");
    }

    /// What whoever makes a view's terminal was asked for, and what the
    /// database held at that moment.
    #[derive(Debug, Clone, PartialEq)]
    struct Asked {
        run: i64,
        short: String,
        cwd: PathBuf,
        attached: i64,
        /// The operations, each as `kind state`.
        ops: Vec<String>,
        /// What was said of the session's rest, as it stood then.
        word: Option<Word>,
    }

    type Opened = Result<Viewed<&'static str>, Report>;

    impl World {
        /// Open the task's session in a terminal, as `runner` does it.
        /// `there` is the run's terminal when it has one whose client still
        /// runs; `made` is what becomes of making one. Returned with it:
        /// what whoever makes the terminal was asked for, if it was asked.
        async fn open_as(&self, runner: &Runner, task: i64, there: Option<&'static str>, made: Result<&'static str, &'static str>) -> (Opened, Option<Asked>) {
            self.open_of(runner, task, None, there, made).await
        }

        /// The same, asked for of the run `of`, when that is said.
        async fn open_of(&self, runner: &Runner, task: i64, of: Option<i64>, there: Option<&'static str>, made: Result<&'static str, &'static str>) -> (Opened, Option<Asked>) {
            let asked = Kept::new(None);
            let (noted, db, queue) = (&asked, &self.db, &self.queue);
            let opened = runner
                .open_view(
                    task,
                    of,
                    |_| async move { there },
                    |run, short, cwd, _folder| async move {
                        let attached: i64 = sqlx::query_scalar("SELECT attached FROM runs WHERE id = ?").bind(run).fetch_one(db.pool()).await.unwrap();
                        let ops: Vec<String> = sqlx::query_scalar("SELECT kind || ' ' || state FROM ops ORDER BY id").fetch_all(db.pool()).await.unwrap();
                        let word = queue.rests().standing(run).word;
                        *noted.lock().unwrap() = Some(Asked { run, short, cwd, attached, ops, word });
                        made.map_err(|why| anyhow::anyhow!(why))
                    },
                    |_, terminal| terminal,
                )
                .await
                .unwrap();
            (opened, asked.into_inner().unwrap())
        }

        /// Open it with this world's runner, in a terminal that can be made.
        async fn open(&self, task: i64) -> (Opened, Option<Asked>) {
            self.open_as(&self.runner, task, None, Ok("a terminal")).await
        }

        /// The view of run 1 has ended: its client left by itself.
        async fn client_left(&self) {
            assert!(self.runner.close_view(1, || async { Some(true) }, || async {}).await.unwrap());
        }

        /// The view of run 1 has ended: its client was ended, or ended with an error.
        async fn client_was_ended(&self) {
            assert!(self.runner.close_view(1, || async { Some(false) }, || async {}).await.unwrap());
        }

        async fn attached(&self) -> i64 {
            self.one("SELECT attached FROM runs WHERE id = 1").await
        }
    }

    /// Why an opening was refused; and its client was not started.
    fn refusal(opened: (Opened, Option<Asked>)) -> Report {
        let (opened, asked) = opened;
        assert_eq!(asked, None, "its client was started");
        opened.expect_err("it was opened")
    }

    /// Findings 4b52cf2d and 1260d8f8. A client that is newly started may
    /// wake the session it is opened on: it wakes one that has no process,
    /// and one that the list shows alive may have stopped by the time the
    /// client reaches it. So every opening that starts a client is on record
    /// before the client is started, whatever the list showed: the
    /// operation as under way, and the run as open in a view.
    #[tokio::test]
    async fn every_opening_that_starts_a_client_is_written_down_before_the_client_is_started() {
        for how in [Shown::Working, Shown::Idle, Shown::Waiting, Shown::NoProcess] {
            let w = started().await;
            w.fake.show(SESSIONS[0], None, how, &w.checkout());
            w.told(Word::AtRest).await;
            let (opened, asked) = w.open(w.task).await;
            let opened = opened.unwrap_or_else(|refused| panic!("{how:?}: {refused:?}"));
            let asked = asked.expect("no client was started");
            // Whoever is in the view may give the session something: nothing said of its rest before holds from here on.
            assert_eq!(asked.word, None, "{how:?}: the client was started while the session was still said to be at rest");
            assert_eq!((asked.run, asked.short.as_str(), &asked.cwd), (1, short(SESSIONS[0]), &w.checkout()), "{how:?}");
            assert_eq!(asked.ops, ["start succeeded", "attach running"], "{how:?}: the opening was not on record when its client was started");
            assert_eq!(asked.attached, 1, "{how:?}: the client was started before the run was marked as open in a view");
            assert_eq!((opened.run, opened.terminal, opened.op), (1, "a terminal", Some(w.one::<i64>("SELECT id FROM ops WHERE kind = 'attach'").await)), "{how:?}");
            // Only a session that had no process is said to be woken by its opening.
            assert_eq!(opened.wakes, how == Shown::NoProcess, "{how:?}");
            // The list was read once, and nothing else was asked of Claude Code: the client is the caller's to start.
            assert_eq!(w.fake.calls(), ["agents"], "{how:?}");
            // It stays under way for as long as its client runs.
            assert_eq!(w.ops().await[1], "attach user running ", "{how:?}");
        }
    }

    /// The run's settings file is written anew before a client is started,
    /// as before any wake: here by an app whose program has moved since the
    /// start. Also for a session the list shows alive: its client wakes it
    /// if it stops meanwhile.
    #[tokio::test]
    async fn the_settings_file_is_written_anew_before_a_client_is_started() {
        for how in [Shown::NoProcess, Shown::Working] {
            let w = started().await;
            w.show(SESSIONS[0], how);
            let moved = Places { native_dir: w.path("data/native"), exe: PathBuf::from("/Applications/bot-hq 2/bot-hq"), socket: w.path("data/native/hook.sock") };
            let later = Runner::new(w.db.clone(), w.fake.clone(), w.checkouts(), w.queue.clone(), moved);
            assert!(w.open_as(&later, w.task, None, Ok("a terminal")).await.0.is_ok(), "{how:?}");
            let written: Value = serde_json::from_str(&std::fs::read_to_string(w.path("data/native/runs/1/settings.json")).unwrap()).unwrap();
            let hook = written["hooks"]["Stop"][0]["hooks"][0]["command"].as_str().unwrap();
            assert!(hook.starts_with("'/Applications/bot-hq 2/bot-hq' native-hook turn-end "), "{how:?}: the settings file was not written anew: {hook}");
        }
    }

    /// Findings 4b52cf2d and 1260d8f8. An opening that starts a client is
    /// held to what a wake is held to: the project's limit, and a checkout
    /// nobody else is in. Whatever the list shows of the session: one that
    /// sleeps is woken by its client, and one that is alive may stop before
    /// the client reaches it.
    #[tokio::test]
    async fn no_client_is_started_over_the_projects_limit_or_into_a_checkout_in_use() {
        for how in [Shown::NoProcess, Shown::Working] {
            // A stopped in the checkout itself; B was started there since. (And A is running there
            // again, for the second round: its user woke it from a terminal of their own.)
            let w = World::new().await;
            let second = w.new_task(2, "agreed").await;
            w.runner.start(w.task, "brief", Actor::User).await.unwrap();
            w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
            assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
            w.fake.show(SESSIONS[0], None, how, &w.checkout());
            let refused = refusal(w.open(w.task).await);
            assert_eq!(word(&refused), (State::Nothing, "checkout_in_use"), "{how:?}: {refused:?}");
            assert!(refused.text.contains("task 2"), "{}", refused.text);
            assert_eq!((w.attached().await, w.ops().await.len()), (0, 2), "{how:?}: something was written for an opening that was refused");
            // B has moved to a worktree of its own: A is opened where it is.
            w.fake.show(SESSIONS[1], None, Shown::Working, &w.checkout().join(".claude/worktrees/b-task"));
            assert!(w.open(w.task).await.0.is_ok(), "{how:?}");

            // A in a worktree of its own: whoever is in the checkout does not keep it shut.
            let w = World::new().await;
            let second = w.new_task(2, "agreed").await;
            w.runner.start(w.task, "brief", Actor::User).await.unwrap();
            w.show(SESSIONS[0], Shown::NoProcess);
            w.runner.start(second, "brief", Actor::User).await.unwrap();
            w.show(SESSIONS[0], how);
            // The project's one place is B's.
            sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
            let refused = refusal(w.open(w.task).await);
            assert_eq!(word(&refused), (State::Nothing, "at_capacity"), "{how:?}: {refused:?}");
            assert_eq!((w.attached().await, w.ops().await.len()), (0, 2), "{how:?}");
            sqlx::query("UPDATE projects_native SET max_running = 2").execute(w.db.pool()).await.unwrap();
            let (opened, _) = w.open(w.task).await;
            assert!(opened.expect("refused").op.is_some(), "{how:?}");
        }
    }

    /// Finding 21189fae. An opening that is not settled is not passed by
    /// with a second client: the first one may still arrive, whatever the
    /// list shows, and nothing the second one does would say what became of
    /// it. An ordinary opening is no word of the user's about the earlier
    /// one. So the session is not opened again until the user gives that
    /// opening up.
    #[tokio::test]
    async fn no_second_client_is_started_while_an_earlier_opening_is_not_settled() {
        // Its client was ended: what became of the opening is not known.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        assert!(w.open(w.task).await.0.is_ok());
        w.client_was_ended().await;
        assert_eq!(w.ops().await[1..], ["attach user unknown outcome_unknown"]);
        for how in [Shown::NoProcess, Shown::Working] {
            w.show(SESSIONS[0], how);
            let refused = refusal(w.open(w.task).await);
            assert_eq!(word(&refused), (State::Nothing, "operation_unsettled"), "{how:?}: {refused:?}");
            assert!(refused.text.contains("an earlier opening"), "{}", refused.text);
        }
        assert_eq!((w.attached().await, w.ops().await.len()), (0, 2), "something was written for an opening that was refused");
        // The user's word gives it up: the session is opened again, as a new operation.
        assert_eq!(word(&w.runner.release(w.task, Actor::User).await.unwrap()), (State::Succeeded, "released"));
        assert!(w.open(w.task).await.0.is_ok());
        assert_eq!(w.ops().await[1..], ["attach user failed released", "release user succeeded released", "attach user running "]);

        // Under way on record, and no terminal of the run's has a client that runs: its end is
        // being written down this moment, or could not be written. The same.
        let w = started().await;
        assert!(w.open(w.task).await.0.is_ok());
        let refused = refusal(w.open(w.task).await);
        assert_eq!(word(&refused), (State::Nothing, "operation_unsettled"), "{refused:?}");
        assert_eq!(w.ops().await[1..], ["attach user running "], "something was written for an opening that was refused");
    }

    /// Finding 4b52cf2d. A removal, a stop or a wake of the session that was
    /// begun and is not settled is not passed by with a terminal.
    #[tokio::test]
    async fn a_session_is_not_opened_while_something_begun_for_it_is_not_settled() {
        // A removal whose answer is not known: whether the session sleeps or runs, it is not opened.
        let (w, again) = a_removal_cut_short().await;
        for how in [Shown::NoProcess, Shown::Working] {
            w.show(SESSIONS[0], how);
            let refused = refusal(w.open_as(&again, w.task, None, Ok("a terminal")).await);
            assert_eq!(word(&refused), (State::Nothing, "operation_unsettled"), "{how:?}: {refused:?}");
            assert!(refused.text.contains("a removal"), "{}", refused.text);
        }
        assert_eq!(w.attached().await, 0);
        // Given up by the user: it is opened.
        assert_eq!(word(&again.release(w.task, Actor::User).await.unwrap()), (State::Succeeded, "released"));
        assert!(w.open_as(&again, w.task, None, Ok("a terminal")).await.0.is_ok());

        // A stop whose answer is not known. The task is on hold from it; a hold keeps no terminal shut.
        let w = started().await;
        w.fake.stops.lock().unwrap().push_back(Stop::TimesOutAndTheSessionGoesOn);
        assert_eq!(word(&w.runner.stop(w.task, Actor::User).await.unwrap()), (State::Unknown, "outcome_unknown"));
        let refused = refusal(w.open(w.task).await);
        assert_eq!(word(&refused), (State::Nothing, "operation_unsettled"), "{refused:?}");
        assert!(refused.text.contains("a stop"), "{}", refused.text);
        assert_eq!(word(&w.runner.release(w.task, Actor::User).await.unwrap()), (State::Succeeded, "released"));
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 1);
        assert!(w.open(w.task).await.0.is_ok(), "a task on hold could not be looked at");

        // A wake that is not settled: its command may still arrive, and would start a copy of a
        // session a terminal had woken meanwhile. The sleeping session is not opened.
        let (w, again) = a_wake_cut_short().await;
        let refused = refusal(w.open_as(&again, w.task, None, Ok("a terminal")).await);
        assert_eq!(word(&refused), (State::Nothing, "wake_unsettled"), "{refused:?}");
        assert_eq!(w.attached().await, 0);
        // Alive (its user attached to it from a terminal of their own, say): the same. A client of
        // the app's, newly started, wakes it again if it stops, right into that wake's path.
        w.fake.show(SESSIONS[0], None, Shown::Working, &w.checkout());
        let refused = refusal(w.open_as(&again, w.task, None, Ok("a terminal")).await);
        assert_eq!(word(&refused), (State::Nothing, "wake_unsettled"), "{refused:?}");
        // Given up by the user: it is opened.
        assert_eq!(word(&again.release(w.task, Actor::User).await.unwrap()), (State::Succeeded, "released"));
        assert!(w.open_as(&again, w.task, None, Ok("a terminal")).await.0.is_ok());
    }

    /// Findings 4b52cf2d and 1260d8f8. If the run's settings file cannot be
    /// written as it should be now, no client is started: it would wake the
    /// session, at once or after a stop, with the old one.
    #[tokio::test]
    async fn no_client_is_started_with_settings_that_are_broken_or_cannot_be_written() {
        for how in [Shown::NoProcess, Shown::Working] {
            let w = started().await;
            w.show(SESSIONS[0], how);
            // The user's local settings file is broken.
            std::fs::create_dir_all(w.path("user/.claude")).unwrap();
            std::fs::write(w.path("user/.claude/settings.local.json"), "{ not json").unwrap();
            let refused = refusal(w.open(w.task).await);
            assert_eq!(word(&refused), (State::Nothing, "local_settings_broken"), "{how:?}: {refused:?}");
            std::fs::remove_file(w.path("user/.claude/settings.local.json")).unwrap();
            // A folder sits where the run's settings file goes.
            let file = w.path("data/native/runs/1/settings.json");
            std::fs::remove_file(&file).unwrap();
            std::fs::create_dir_all(file.join("kept")).unwrap();
            let refused = refusal(w.open(w.task).await);
            assert_eq!(word(&refused), (State::Nothing, "settings_failed"), "{how:?}: {refused:?}");
            assert_eq!((w.attached().await, w.ops().await.len()), (0, 1), "{how:?}: something was written for an opening that was refused");
            // Once it can be written it is, and the session is opened.
            std::fs::remove_dir_all(&file).unwrap();
            assert!(w.open(w.task).await.0.is_ok(), "{how:?}");
            assert!(file.is_file(), "{how:?}: the settings file was not written anew");
        }
    }

    /// Findings 4b52cf2d and 21189fae. An opening stays on record when its
    /// client was ended, or the app went away under it: what the client had
    /// asked for may still happen. Until the user gives the opening up, the
    /// session is not woken (that would start a copy of one the client had
    /// woken after all) and keeps its place in the project. Nothing the
    /// list shows changes that, and neither does a restart of the app.
    #[tokio::test]
    async fn an_opening_whose_client_was_ended_is_not_followed_by_a_wake() {
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        w.fake.calls.lock().unwrap().clear();
        let (opened, _) = w.open(w.task).await;
        assert!(opened.expect("refused").op.is_some());
        // Its client is ended at once. The list still shows the session with no process.
        w.client_was_ended().await;
        assert_eq!(w.attached().await, 0);
        assert_eq!(w.ops().await[1], "attach user unknown outcome_unknown");
        // A message waits, and the runner is asked as the watcher asks it: no wake.
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "operation_unsettled"), "{report:?}");
        assert!(w.one::<Option<String>>("SELECT waits_because FROM runs WHERE id = 1").await.unwrap().starts_with("operation_unsettled: "));
        // Nobody else is started into the checkout it may wake in, and it counts in the project.
        let other = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "checkout_in_use"), "another task was started where a session may still be woken: {other:?}");
        sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
        let other = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "at_capacity"), "a session that may still be woken was not counted: {other:?}");
        // The app is restarted: the same.
        let again = w.restarted(Duration::ZERO);
        w.queue.clear_attached().await.unwrap();
        again.reconcile().await.unwrap();
        assert_eq!(word(&again.pump(w.task).await.unwrap()), (State::Nothing, "operation_unsettled"));
        assert_eq!(w.fake.commands(), [] as [String; 0]);
        // The list shows the session running. That says nothing of the client: the message goes
        // at the session's next turn end like any other, and the opening stays as it is.
        w.fake.show(SESSIONS[0], None, Shown::Working, &w.checkout());
        assert_eq!(word(&again.pump(w.task).await.unwrap()), (State::Nothing, "waits_for_the_turn_end"));
        assert_eq!(w.ops().await[1], "attach user unknown outcome_unknown", "a sighting of the session running settled an opening");
        // Later it has stopped: still no wake.
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        assert_eq!(word(&again.pump(w.task).await.unwrap()), (State::Nothing, "operation_unsettled"));
        assert_eq!(w.fake.commands(), [] as [String; 0]);
        // Only the user's word ends that. Then it is an ordinary wake.
        assert_eq!(word(&again.release(w.task, Actor::User).await.unwrap()), (State::Succeeded, "released"));
        assert_eq!(word(&again.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));

        // The app goes away while a client runs: when it is back, what became of the opening is
        // not known either.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        assert!(w.open(w.task).await.0.is_ok());
        assert_eq!(w.ops().await[1], "attach user running ");
        let again = w.restarted(Duration::ZERO);
        w.queue.clear_attached().await.unwrap();
        w.queue.enqueue(1, "Also update the README.", Sender::User).await.unwrap();
        // No view is open any more, and the opening is still written down as under way: no wake.
        assert_eq!(word(&again.pump(w.task).await.unwrap()), (State::Nothing, "operation_unsettled"));
        let settled = again.reconcile().await.unwrap();
        assert_eq!(settled.iter().map(word).collect::<Vec<_>>(), [(State::Unknown, "outcome_unknown")]);
        assert_eq!(w.ops().await[1], "attach user unknown outcome_unknown", "an opening the app went away under is still written down as under way");
        assert_eq!(word(&again.pump(w.task).await.unwrap()), (State::Nothing, "operation_unsettled"));
        // Seen running when the app looks again: that settles nothing either.
        w.show(SESSIONS[0], Shown::Working);
        let settled = again.reconcile().await.unwrap();
        assert_eq!(settled.iter().map(word).collect::<Vec<_>>(), [(State::Unknown, "outcome_unknown")]);
        assert_eq!(w.ops().await[1], "attach user unknown outcome_unknown");
        assert_eq!(w.fake.commands(), [] as [String; 0]);
    }

    /// Finding 4b52cf2d. A terminal that could not be made is no proof that
    /// its client never ran: the client is started before the last of the
    /// terminal is set up. What became of the opening is then not known,
    /// and stays so until the user gives it up, whether the list shows the
    /// session asleep or running.
    #[tokio::test]
    async fn a_terminal_that_could_not_be_made_leaves_its_opening_not_known() {
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        let (opened, asked) = w.open_as(&w.runner, w.task, None, Err("its output could not be read")).await;
        let report = opened.expect_err("opened");
        assert_eq!(word(&report), (State::Unknown, "outcome_unknown"), "{report:?}");
        assert!(report.text.contains("its output could not be read"), "{}", report.text);
        assert!(asked.is_some());
        assert_eq!((w.attached().await, w.ops().await[1].as_str()), (0, "attach user unknown outcome_unknown"));
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "operation_unsettled"), "{report:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0]);
        // The user's word that it did not happen: the message may wake the session.
        assert_eq!(word(&w.runner.release(w.task, Actor::User).await.unwrap()), (State::Succeeded, "released"));
        assert_eq!(w.ops().await[1], "attach user failed released");
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));

        // Beside a session the list shows alive it is the same: the client may be there, and wakes
        // the session if it stops. That the session goes on running settles nothing.
        let w = started().await;
        let (opened, _) = w.open_as(&w.runner, w.task, None, Err("its output could not be read")).await;
        let report = opened.expect_err("opened");
        assert_eq!(word(&report), (State::Unknown, "outcome_unknown"), "{report:?}");
        assert_eq!((w.attached().await, w.ops().await[1].as_str()), (0, "attach user unknown outcome_unknown"));
        let (_, report) = w.runner.follow_up(w.task, "Also update the README.", Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "waits_for_the_turn_end"), "{report:?}");
        assert_eq!(w.ops().await[1], "attach user unknown outcome_unknown", "a sighting of the session running settled an opening");
    }

    /// Finding 4b52cf2d. While a client that may wake the session is being
    /// started, nothing else is decided for the task or set going in the
    /// project: the watcher's asking for a wake waits, and so does another
    /// task's start. Once it has answered, the message waits for the view to
    /// close, and the checkout is taken.
    #[tokio::test]
    async fn an_opening_under_way_holds_its_task_and_its_projects_activations() {
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        w.queue.enqueue(1, "Also update the README.", Sender::User).await.unwrap();
        w.fake.calls.lock().unwrap().clear();
        let (entered, opening_held) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        let opening = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move {
                let slow = move |_, _, _, _| async move {
                    entered.send(()).unwrap();
                    released.await.unwrap();
                    Ok("a terminal")
                };
                runner.open_view(task, None, |_| async { None }, slow, |_, terminal| terminal).await.unwrap()
            }
        });
        opening_held.await.unwrap();

        let pumping = w.runner.pump(w.task);
        let starting = w.runner.start(second, "brief", Actor::User);
        tokio::pin!(pumping, starting);
        // Poll all three operations while the client is held. Cancel this close before releasing
        // the opening, so it cannot take the pump's lock or free the checkout ahead of the start.
        tokio::select! {
            biased;
            _ = &mut pumping => panic!("a wake was decided while the client was starting"),
            _ = &mut starting => panic!("another start was decided while the client was starting"),
            _ = w.runner.close_view(1, || async { panic!("the end of the view was asked for while the client was starting") }, || async {}) =>
                panic!("the close returned while the client was starting"),
            _ = tokio::time::sleep(Duration::from_millis(150)) => {}
        }

        release.send(()).unwrap();
        assert!(opening.await.unwrap().expect("refused").op.is_some());
        let (pumped, started) = tokio::join!(pumping, starting);
        assert_eq!(word(&pumped.unwrap()), (State::Nothing, "open_in_a_view"));
        assert_eq!(word(&started.unwrap()), (State::Failed, "checkout_in_use"));
        assert!(w.runner.close_view(1, || async { Some(true) }, || async {}).await.unwrap());
        assert_eq!(w.attached().await, 0);
        assert_eq!(w.fake.commands(), [] as [String; 0], "something was set going beside an opening");
    }

    /// Finding 1260d8f8. The list showed the session alive; it stops before
    /// its new client reaches it; and the client's terminal cannot be made,
    /// when the client itself may be running already. That client may still
    /// wake the session. So the opening stays on record, as not known: a
    /// waiting message does not wake the session a second time, and nobody
    /// else is given its place, until the user gives the opening up.
    #[tokio::test]
    async fn a_session_that_stops_under_a_new_client_is_still_held_by_its_opening() {
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.queue.enqueue(1, "Also update the README.", Sender::User).await.unwrap();
        w.fake.calls.lock().unwrap().clear();
        let fails = |_, _, _, _| async {
            w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
            Err::<&'static str, _>(anyhow::anyhow!("its output could not be read"))
        };
        let report = w.runner.open_view(w.task, None, |_| async { None }, fails, |_, terminal| terminal).await.unwrap().expect_err("opened");
        assert_eq!(word(&report), (State::Unknown, "outcome_unknown"), "{report:?}");
        assert_eq!((w.attached().await, w.ops().await[1].as_str()), (0, "attach user unknown outcome_unknown"));
        // The watcher's asking: no wake. Another task: not into its place.
        let asked = w.runner.pump(w.task).await.unwrap();
        assert_eq!(word(&asked), (State::Nothing, "operation_unsettled"), "a session its new client may still wake was woken with a message: {asked:?}");
        let other = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "checkout_in_use"), "another task was started where a new client may still wake a session: {other:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0]);
        // It is seen running again: its client woke it after all, or its user did, from a terminal
        // of their own. Nobody can tell which, so the opening stays as it is.
        w.fake.show(SESSIONS[0], None, Shown::Working, &w.checkout());
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "waits_for_the_turn_end"));
        assert_eq!(w.ops().await[1], "attach user unknown outcome_unknown", "a sighting of the session running settled an opening");

        // The same when its terminal was made, and its client was ended before anybody saw the session again.
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        w.queue.enqueue(1, "Also update the README.", Sender::User).await.unwrap();
        w.fake.calls.lock().unwrap().clear();
        let made = |_, _, _, _| async {
            w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
            Ok("a terminal")
        };
        assert!(w.runner.open_view(w.task, None, |_| async { None }, made, |_, terminal| terminal).await.unwrap().is_ok());
        w.client_was_ended().await;
        assert_eq!(w.ops().await[1], "attach user unknown outcome_unknown");
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "operation_unsettled"));
        let other = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "checkout_in_use"), "{other:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0]);
    }

    /// Finding 21189fae. That the session is seen running says nothing of a
    /// client that was started for it: the session may have been running
    /// already, and the client may still be on its way. So no sighting
    /// settles an opening. Here the session runs on its own, a look sees it
    /// while the client is held back, and then the client's terminal fails,
    /// or its client is ended: the opening is not known, and stays so when
    /// the session stops and when it is gone from the list. Nothing wakes
    /// it, and nobody else is given its place, until the user gives the
    /// opening up.
    #[tokio::test]
    async fn a_session_seen_running_does_not_settle_an_opening() {
        for terminal_fails in [true, false] {
            let w = World::new().await;
            let second = w.new_task(2, "agreed").await;
            w.runner.start(w.task, "brief", Actor::User).await.unwrap();
            w.queue.enqueue(1, "Also update the README.", Sender::User).await.unwrap();
            w.fake.calls.lock().unwrap().clear();
            // A look that sees the session running, as the watcher makes it: the mark read with the
            // run, then the list. The run carries a mark at that moment (something else of the
            // session set it: here it is put on by hand), and the look takes that off.
            let seen_running = || async {
                w.runner.set_going(1).await.unwrap();
                let read = w.runner.live_run(w.task).await.unwrap().unwrap();
                w.runner.caught_up(&read).await.unwrap();
                assert_eq!(w.one::<Option<String>>("SELECT set_going_at FROM runs WHERE id = 1").await, None, "the look was no sighting of the session");
            };
            let held_back = |_, _, _, _| async {
                seen_running().await;
                if terminal_fails {
                    anyhow::bail!("its output could not be read")
                }
                Ok("a terminal")
            };
            let opened = w.runner.open_view(w.task, None, |_| async { None }, held_back, |_, terminal| terminal).await.unwrap();
            assert_eq!(w.ops().await[1], if terminal_fails { "attach user unknown outcome_unknown" } else { "attach user running " }, "a sighting of a session that was running already settled an opening");
            match opened {
                Err(report) => assert_eq!((terminal_fails, word(&report)), (true, (State::Unknown, "outcome_unknown")), "{report:?}"),
                Ok(_) => {
                    // More looks see it running while its client is there: the watcher's, and that of
                    // another task's start. Then the client is ended, and it is seen running once more.
                    seen_running().await;
                    w.runner.set_going(1).await.unwrap();
                    assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Failed, "checkout_in_use"));
                    assert_eq!(w.one::<Option<String>>("SELECT set_going_at FROM runs WHERE id = 1").await, None, "another task's start was no sighting of the session");
                    assert_eq!(w.ops().await[1], "attach user running ", "a sighting of the session running settled an opening");
                    w.client_was_ended().await;
                    assert_eq!(w.ops().await[1], "attach user unknown outcome_unknown");
                    seen_running().await;
                    assert_eq!(w.ops().await[1], "attach user unknown outcome_unknown", "a sighting of the session running settled an opening that was not known");
                }
            }
            for how in [Shown::NoProcess, Shown::Absent] {
                w.fake.show(SESSIONS[0], None, how, &w.checkout());
                let asked = w.runner.pump(w.task).await.unwrap();
                assert_ne!(asked.state, State::Succeeded, "{how:?}: a session its client may still wake was woken: {asked:?}");
                let other = w.runner.start(second, "brief", Actor::User).await.unwrap();
                assert_eq!(word(&other), (State::Failed, "checkout_in_use"), "{how:?}: another task was started where a client may still wake a session: {other:?}");
            }
            assert_eq!(w.fake.commands(), [] as [String; 0]);
            // Only the user's word gives it up.
            assert_eq!(word(&w.runner.release(w.task, Actor::User).await.unwrap()), (State::Succeeded, "released"));
            assert_eq!(w.ops().await[1], "attach user failed released");
        }
    }

    /// Whoever types into a view wakes a session that has stopped meanwhile,
    /// where it stopped. So a session that is open in a view keeps its place
    /// in the project while it has no process: nobody else is started into
    /// the checkout it is in, and it counts. Also once the user has given
    /// its opening up: the view is still there to type into.
    #[tokio::test]
    async fn a_session_open_in_a_view_keeps_its_place_while_it_has_no_process() {
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        // Alive, in the checkout itself, and opened. It stops while its view is open.
        assert!(w.open(w.task).await.0.is_ok());
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        for given_up in [false, true] {
            if given_up {
                assert_eq!(word(&w.runner.release(w.task, Actor::User).await.unwrap()), (State::Succeeded, "released"));
                assert_eq!((w.attached().await, w.ops().await[1].as_str()), (1, "attach user failed released"));
            }
            sqlx::query("UPDATE projects_native SET max_running = 2").execute(w.db.pool()).await.unwrap();
            let other = w.runner.start(second, "brief", Actor::User).await.unwrap();
            assert_eq!(word(&other), (State::Failed, "checkout_in_use"), "{given_up}: another task was started where an open view may wake a session: {other:?}");
            sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
            let other = w.runner.start(second, "brief", Actor::User).await.unwrap();
            assert_eq!(word(&other), (State::Failed, "at_capacity"), "{given_up}: a session an open view may wake was not counted: {other:?}");
        }
        // Its client leaves, and the view with it: nothing can wake it there now, and its place is free.
        w.client_left().await;
        assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
    }

    /// Whoever types a line into the view of a session that sleeps wakes it,
    /// and may leave the view the next moment; and the client's own
    /// attaching may not show in the list yet when the view is gone. So once
    /// a client has left, the list is given its moment, as after a wake: the
    /// session is not woken with a message on a "no process" from that
    /// moment, and keeps its place. (A client that was ended leaves its
    /// opening not known instead, which holds the session until it is given
    /// up.)
    #[tokio::test]
    async fn a_view_that_has_just_ended_gives_the_list_its_moment() {
        let settle = Duration::from_millis(500);
        let w = World::settling(settle).await;
        let second = w.new_task(2, "agreed").await;
        w.runner.start(w.task, "brief", Actor::User).await.unwrap();
        assert!(w.open(w.task).await.0.is_ok());
        // It stopped while its view was open. A line is typed into the view, and its client leaves.
        w.fake.show(SESSIONS[0], None, Shown::NoProcess, &w.checkout());
        w.queue.enqueue(1, "Also update the README.", Sender::User).await.unwrap();
        w.client_left().await;
        assert_eq!(w.ops().await[1], "attach user succeeded left");
        let report = w.runner.pump(w.task).await.unwrap();
        assert_eq!(word(&report), (State::Nothing, "just_set_going"), "a session was woken the moment its view had ended: {report:?}");
        let other = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&other), (State::Failed, "checkout_in_use"), "another task was started where a view had just ended: {other:?}");
        // When the list has had its moment, what it shows is believed.
        tokio::time::sleep(settle + Duration::from_millis(60)).await;
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));
    }

    /// Only the run's own session is opened, by a short id that can mean no
    /// other: `claude attach` takes part of a session's name in place of an
    /// id. And it is opened in the project's checkout or not at all.
    #[tokio::test]
    async fn a_session_is_opened_only_when_it_is_the_runs_own_beyond_doubt() {
        // A task that was never started, and one whose start has no session yet.
        let w = World::new().await;
        assert_eq!(word(&refusal(w.open(w.task).await)), (State::Nothing, "no_session"));
        w.fake.launches.lock().unwrap().push_back(Launch::IsLostAndNothingRuns);
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Unknown, "outcome_unknown"));
        assert_eq!(word(&refusal(w.open(w.task).await)), (State::Nothing, "no_session"));

        let w = started().await;
        let twin = "2db186c2-0000-4000-8000-000000000000";
        // The list cannot be read; an entry of it cannot be read; the session is no longer listed.
        w.fake.unreadable.store(true, Ordering::SeqCst);
        assert_eq!(word(&refusal(w.open(w.task).await)), (State::Nothing, "registry_unreadable"));
        w.fake.unreadable.store(false, Ordering::SeqCst);
        w.fake.rows.lock().unwrap().push(json!({"sessionId": twin, "pid": "not a number"}));
        assert_eq!(word(&refusal(w.open(w.task).await)), (State::Nothing, "registry_unreadable"));
        w.fake.rows.lock().unwrap().pop();
        w.show(SESSIONS[0], Shown::Absent);
        assert_eq!(word(&refusal(w.open(w.task).await)), (State::Nothing, "session_gone"));
        // Its row is there, with a process, in a state nobody recorded: that is not "alive", and
        // what cannot be told is not taken for a look.
        let odd = json!({"id": short(SESSIONS[0]), "sessionId": SESSIONS[0], "kind": "background", "pid": 4242, "cwd": w.checkout().display().to_string(), "status": "suspended", "state": "working", "startedAt": 1});
        w.fake.rows.lock().unwrap().push(odd);
        let odd = refusal(w.open(w.task).await);
        assert_eq!(word(&odd), (State::Nothing, "row_unclear"), "the list was read: its row is what does not say");
        assert!(odd.text.contains("a status bot-hq does not know (`suspended`)"), "{}", odd.text);
        w.fake.rows.lock().unwrap().pop();
        w.show(SESSIONS[0], Shown::Working);
        assert_eq!((w.attached().await, w.ops().await.len()), (0, 1), "something was written for an opening that was refused");
        // Another session whose id begins like the run's.
        w.fake.show(twin, None, Shown::Working, &w.path("user"));
        assert_eq!(word(&refusal(w.open(w.task).await)), (State::Nothing, "not_the_runs_own"));
        w.fake.show(twin, None, Shown::Absent, &w.path("user"));
        // Another session whose name holds the run's short id.
        let name = format!("notes-on-{}", short(SESSIONS[0]));
        w.fake.show(SESSIONS[2], Some(&name), Shown::Idle, &w.path("user"));
        let refused = refusal(w.open(w.task).await);
        assert_eq!(word(&refused), (State::Nothing, "not_the_runs_own"), "{refused:?}");
        assert!(refused.text.contains(&name), "{}", refused.text);
        w.fake.show(SESSIONS[2], None, Shown::Absent, &w.path("user"));
        // Another session whose id holds the run's short id further in.
        let holds_it = "0badc0de-0000-4000-8000-00002db186c2";
        w.fake.show(holds_it, None, Shown::Idle, &w.path("user"));
        assert_eq!(word(&refusal(w.open(w.task).await)), (State::Nothing, "not_the_runs_own"));
        w.fake.show(holds_it, None, Shown::Absent, &w.path("user"));
        // The run's own session under such a name is still the one meant.
        w.fake.show(SESSIONS[0], Some(&name), Shown::Working, &w.checkout());
        assert!(w.open(w.task).await.0.is_ok(), "a session was kept shut by its own name");
        w.client_left().await;
        // The project's checkout is not there: the client is not started anywhere else.
        let written = w.ops().await.len();
        std::fs::rename(w.checkout(), w.path("moved-away")).unwrap();
        assert_eq!(word(&refusal(w.open(w.task).await)), (State::Nothing, "checkout_missing"));
        assert_eq!((w.attached().await, w.ops().await.len()), (0, written), "something was written for an opening that was refused");
        // Back where it was, and nothing in the way: opened.
        std::fs::rename(w.path("moved-away"), w.checkout()).unwrap();
        assert!(w.open(w.task).await.0.is_ok());
        w.client_left().await;
        // A project nobody registered has no checkout to open it in.
        sqlx::query("DELETE FROM projects_native").execute(w.db.pool()).await.unwrap();
        assert_eq!(word(&refusal(w.open(w.task).await)), (State::Nothing, "no_project"));
    }

    /// A terminal of the run whose client still runs is shown again. Nothing
    /// is started, so nothing is asked of Claude Code and none of a wake's
    /// checks is made: not the project's limit, and not the one for the
    /// opening that client belongs to, which is under way for as long as
    /// the client runs.
    #[tokio::test]
    async fn a_terminal_that_is_still_there_is_shown_again_and_nothing_is_started() {
        let w = started().await;
        assert!(w.open(w.task).await.0.is_ok());
        w.show(SESSIONS[0], Shown::NoProcess);
        sqlx::query("UPDATE projects_native SET max_running = 0").execute(w.db.pool()).await.unwrap();
        w.fake.calls.lock().unwrap().clear();
        // (Were the record to say that no view is open, showing it again puts that right.)
        w.queue.set_attached(1, false).await.unwrap();
        let (opened, asked) = w.open_as(&w.runner, w.task, Some("the one that is there"), Ok("a new one")).await;
        let opened = opened.expect("refused");
        assert_eq!((opened.terminal, opened.op, asked), ("the one that is there", None, None));
        assert_eq!(w.attached().await, 1);
        assert_eq!(w.fake.calls(), [] as [String; 0]);
        assert_eq!(w.ops().await[1..], ["attach user running "]);
    }

    /// Finding 21189fae. What settles an opening is its own client's end,
    /// when that client left by itself: it attached, and left, and nothing
    /// of it is pending. Then the session can be opened again, as a new
    /// operation. A client that was ended, or that ended with an error,
    /// settles nothing: what became of its opening is not known. And an end
    /// settles the opening that was under way, never one that is not known:
    /// that one's client is not the one that left.
    #[tokio::test]
    async fn only_a_client_that_left_by_itself_settles_its_opening() {
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        let (opened, _) = w.open(w.task).await;
        let first = opened.expect("refused").op;
        w.client_left().await;
        assert_eq!(w.attached().await, 0);
        assert_eq!(w.ops().await[1..], ["attach user succeeded left"]);
        assert!(w.one::<Option<String>>("SELECT finished_at FROM ops WHERE kind = 'attach'").await.is_some());
        let (opened, _) = w.open(w.task).await;
        let second = opened.expect("an opening whose client had left kept the session shut").op;
        assert!(first.is_some() && second.is_some() && first != second);
        assert_eq!(w.ops().await[1..], ["attach user succeeded left", "attach user running "]);
        w.client_was_ended().await;
        assert_eq!(w.attached().await, 0);
        assert_eq!(w.ops().await[1..], ["attach user succeeded left", "attach user unknown outcome_unknown"]);
        // An end that is written once more, as a clean one, changes nothing of either.
        w.client_left().await;
        assert_eq!(w.ops().await[1..], ["attach user succeeded left", "attach user unknown outcome_unknown"], "an opening that was not known was settled by a client's leaving");
    }

    /// "Not known" is written only over an opening that is still under way:
    /// one that is settled, or that the user has given up, stays as it is.
    /// (Nothing in the runner asks for that today; the statement holds it
    /// all the same.)
    #[tokio::test]
    async fn an_opening_that_is_settled_or_given_up_is_not_written_over_as_not_known() {
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        let (opened, _) = w.open(w.task).await;
        let settled = opened.expect("refused").op.unwrap();
        w.client_left().await;
        let (opened, _) = w.open(w.task).await;
        let given_up = opened.expect("refused").op.unwrap();
        assert_eq!(word(&w.runner.release(w.task, Actor::User).await.unwrap()), (State::Succeeded, "released"));
        let (opened, _) = w.open(w.task).await;
        let under_way = opened.expect("refused").op.unwrap();
        for op in [settled, given_up, under_way] {
            Runner::attach_not_known(w.db.pool(), op, "its client is gone").await.unwrap();
        }
        assert_eq!(w.ops().await[1..], ["attach user succeeded left", "attach user failed released", "release user succeeded released", "attach user unknown outcome_unknown"]);
    }

    /// What is on record of an opening is one change: the operation, and the
    /// run as open in a view. If a part of it cannot be written none of it
    /// is, and no client is started.
    #[tokio::test]
    async fn what_is_written_for_an_opening_is_written_whole_or_not_at_all() {
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        sqlx::query(NO_VIEW_WRITTEN).execute(w.db.pool()).await.unwrap();
        let asked = Kept::new(false);
        let made = |_, _, _, _| async {
            *asked.lock().unwrap() = true;
            Ok("a terminal")
        };
        assert!(w.runner.open_view(w.task, None, |_| async { None }, made, |_, terminal| terminal).await.is_err(), "an opening that could not be written down was made");
        assert!(!*asked.lock().unwrap(), "the client was started");
        assert_eq!((w.attached().await, w.ops().await.len()), (0, 1), "a part of an opening was left behind");
        sqlx::query("DROP TRIGGER no_view").execute(w.db.pool()).await.unwrap();
        assert!(w.open(w.task).await.0.is_ok());
    }

    /// What makes a write of whether a run is open in a view fail: every such write, or only the taking off.
    const NO_VIEW_WRITTEN: &str = "CREATE TRIGGER no_view BEFORE UPDATE OF attached ON runs BEGIN SELECT RAISE(ABORT, 'whether it is open in a view could not be written'); END";
    const NO_END_WRITTEN: &str = "CREATE TRIGGER no_view BEFORE UPDATE OF attached ON runs WHEN NEW.attached = 0 BEGIN SELECT RAISE(ABORT, 'the end of the view could not be written'); END";

    /// Finding f5106cb6. A terminal that is shown again is made known as the
    /// task's newest view only once that is written down. If it could not be
    /// written, nothing is made known: the view that was open before is
    /// still the one, and can still be closed.
    #[tokio::test]
    async fn a_view_is_made_known_only_once_it_is_written_down() {
        let w = started().await;
        sqlx::query(NO_VIEW_WRITTEN).execute(w.db.pool()).await.unwrap();
        let made_known = Kept::new(false);
        let publish = |_, terminal| {
            *made_known.lock().unwrap() = true;
            terminal
        };
        let shown_again = w.runner.open_view(w.task, None, |_| async { Some("the one that is there") }, |_, _, _, _| async { Ok("a new one") }, publish).await;
        assert!(shown_again.is_err(), "a view that could not be written down was opened");
        assert!(!*made_known.lock().unwrap(), "a view that could not be written down was made known");
    }

    /// Finding f5106cb6. A view is given up only once its end is written
    /// down, whole. If that cannot be written, nothing of the view is given
    /// up, and the same end can be written again.
    #[tokio::test]
    async fn a_view_is_given_up_only_once_its_end_is_written_down() {
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        assert!(w.open(w.task).await.0.is_ok());
        sqlx::query(NO_VIEW_WRITTEN).execute(w.db.pool()).await.unwrap();
        let given_up = Kept::new(false);
        let closing = w.runner.close_view(1, || async { Some(false) }, || async { *given_up.lock().unwrap() = true }).await;
        assert!(closing.is_err(), "the end of a view that could not be written down was taken as written");
        assert!(!*given_up.lock().unwrap(), "a view whose end could not be written down was given up");
        assert_eq!((w.attached().await, w.ops().await[1].as_str()), (1, "attach user running "), "a part of a view's end was written");
        // Once it can be written, the same end is written, and the view given up.
        sqlx::query("DROP TRIGGER no_view").execute(w.db.pool()).await.unwrap();
        assert!(w.runner.close_view(1, || async { Some(false) }, || async { *given_up.lock().unwrap() = true }).await.unwrap());
        assert!(*given_up.lock().unwrap());
        assert_eq!((w.attached().await, w.ops().await[1].as_str()), (0, "attach user unknown outcome_unknown"));

        // The same when the last part of it is what cannot be written: here the mark that gives the
        // list its moment, after a client that left by itself.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        assert!(w.open(w.task).await.0.is_ok());
        sqlx::query("UPDATE runs SET set_going_at = NULL").execute(w.db.pool()).await.unwrap();
        sqlx::query("CREATE TRIGGER no_mark BEFORE UPDATE OF set_going_at ON runs BEGIN SELECT RAISE(ABORT, 'the mark could not be written'); END").execute(w.db.pool()).await.unwrap();
        let given_up = Kept::new(false);
        assert!(w.runner.close_view(1, || async { Some(true) }, || async { *given_up.lock().unwrap() = true }).await.is_err());
        assert!(!*given_up.lock().unwrap(), "a view whose end could not be written down was given up");
        assert_eq!((w.attached().await, w.ops().await[1].as_str()), (1, "attach user running "), "a part of a view's end was written");
        sqlx::query("DROP TRIGGER no_mark").execute(w.db.pool()).await.unwrap();
        assert!(w.runner.close_view(1, || async { Some(true) }, || async { *given_up.lock().unwrap() = true }).await.unwrap());
        assert_eq!((w.attached().await, w.ops().await[1].as_str()), (0, "attach user succeeded left"));
        assert!(w.one::<Option<String>>("SELECT set_going_at FROM runs WHERE id = 1").await.is_some(), "the list was not given its moment after a client had left");

        // A client that was ended leaves its opening not known, which holds the session by itself:
        // the list is given no moment then, and no mark is left to run out.
        let w = started().await;
        assert!(w.open(w.task).await.0.is_ok());
        w.client_was_ended().await;
        assert_eq!(w.one::<Option<String>>("SELECT set_going_at FROM runs WHERE id = 1").await, None);
    }

    /// A terminal could not be made, and that could not be written down
    /// either. What was written for the opening then stands as it was,
    /// whole: the run counts as open in a view, with its opening under way,
    /// and that holds a waiting message back. No second client is started
    /// over it. The user's giving the opening up, and a view opened and left
    /// after that, mend it without the app being started again.
    #[tokio::test]
    async fn a_failed_terminal_that_could_not_be_written_down_holds_until_it_is_given_up() {
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        w.queue.enqueue(1, "Also update the README.", Sender::User).await.unwrap();
        sqlx::query(NO_END_WRITTEN).execute(w.db.pool()).await.unwrap();
        let fails = |_, _, _, _| async { Err::<&'static str, _>(anyhow::anyhow!("its output could not be read")) };
        assert!(w.runner.open_view(w.task, None, |_| async { None }, fails, |_, terminal| terminal).await.is_err());
        assert_eq!((w.attached().await, w.ops().await[1].as_str()), (1, "attach user running "), "a part of the failure was written");
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Nothing, "open_in_a_view"));
        sqlx::query("DROP TRIGGER no_view").execute(w.db.pool()).await.unwrap();
        assert_eq!(word(&refusal(w.open(w.task).await)), (State::Nothing, "operation_unsettled"));
        assert_eq!(word(&w.runner.release(w.task, Actor::User).await.unwrap()), (State::Succeeded, "released"));
        assert!(w.open(w.task).await.0.is_ok());
        assert_eq!(w.ops().await[1..], ["attach user failed released", "release user succeeded released", "attach user running "]);
        w.client_left().await;
        assert_eq!(w.attached().await, 0);
        assert_eq!(word(&w.runner.pump(w.task).await.unwrap()), (State::Succeeded, "woke"));
    }

    /// The end of a view that is no longer the one changes nothing; and
    /// neither does that of a client that has not ended yet.
    #[tokio::test]
    async fn an_end_that_is_not_there_to_write_down_changes_nothing() {
        let w = started().await;
        assert!(w.open(w.task).await.0.is_ok());
        assert!(!w.runner.close_view(1, || async { None }, || async { panic!("a view with no end to write down was given up") }).await.unwrap());
        assert_eq!((w.attached().await, w.ops().await[1].as_str()), (1, "attach user running "));
        assert_eq!(w.one::<Option<String>>("SELECT set_going_at FROM runs WHERE id = 1").await, None);
        // A run that is not there is an error, not a silent nothing.
        assert!(w.runner.close_view(99, || async { Some(true) }, || async {}).await.is_err());
    }

    /// Advisory e1a8eeef. A message that has left for a session, and is not
    /// yet known to have arrived, is looked for in that session's record
    /// for as long as its run lives. When the run is over nobody looks any
    /// more: so at a run's end that is beyond doubt, such a message is
    /// written down as uncertain, in the same change as the end itself. One
    /// that was accepted stays accepted, and one that never left stays
    /// where it was.
    #[tokio::test]
    async fn a_run_that_ends_makes_its_messages_that_had_left_uncertain() {
        let states = |w: &World| {
            let db = w.db.clone();
            async move { sqlx::query_scalar::<_, String>("SELECT state FROM follow_ups ORDER BY id").fetch_all(db.pool()).await.unwrap() }
        };
        let with_three = || async {
            let w = started().await;
            // One arrived, one has left and is not confirmed, one still waits.
            let arrived = w.queue.enqueue(1, "First.", Sender::User).await.unwrap();
            assert!(w.queue.claim(1, Route::TurnEnd).await.unwrap().is_some());
            assert!(w.queue.accept(&arrived).await.unwrap());
            w.queue.enqueue(1, "Second.", Sender::User).await.unwrap();
            assert!(w.queue.claim(1, Route::TurnEnd).await.unwrap().is_some());
            w.queue.enqueue(1, "Third.", Sender::User).await.unwrap();
            w
        };
        let w = with_three().await;
        assert_eq!(states(&w).await, ["accepted", "claimed", "queued"]);
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Succeeded, "removed"));
        assert!(w.one::<Option<String>>("SELECT ended_at FROM runs WHERE id = 1").await.is_some());
        assert_eq!(states(&w).await, ["accepted", "uncertain", "queued"], "a message that had left for a run that is over is still looked for by nobody");
        // A turn's end that comes late, after the run is over, is given nothing (finding c9e8cb89).
        assert!(!w.a_turn_end_is_given().await, "a message was given to a turn's end of a run that is over");
        assert_eq!(states(&w).await, ["accepted", "uncertain", "queued"]);

        // The session is no longer listed: the run is over in the same way.
        let w = with_three().await;
        w.show(SESSIONS[0], Shown::Absent);
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Succeeded, "already_gone"));
        assert_eq!(states(&w).await, ["accepted", "uncertain", "queued"]);

        // A removal that was refused, or whose answer is not known, ends no run.
        for how in [Remove::Refuses("kept 2db186c2 — its worktree is still at “/x/a-task”\n  1 unpushed commit on “a-task”. It exists on no remote, so deleting the worktree would lose it.\n  push it and run 'claude rm 2db186c2' again, or discard the worktree and its commits: claude rm 2db186c2 --discard-unpushed abc1234@a-task\n"), Remove::IsLost] {
            let w = with_three().await;
            w.fake.removes.lock().unwrap().push_back(how);
            let report = w.runner.remove(w.task, Actor::User, None).await.unwrap();
            assert_ne!(report.state, State::Succeeded, "{report:?}");
            assert_eq!(w.one::<Option<String>>("SELECT ended_at FROM runs WHERE id = 1").await, None);
            assert_eq!(states(&w).await, ["accepted", "claimed", "queued"], "{report:?}");
        }

        // Another task's message that has left is none of this run's.
        let w = with_three().await;
        let second = w.new_task(2, "agreed").await;
        assert_eq!(word(&w.runner.start(second, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.queue.enqueue(2, "For the other task.", Sender::User).await.unwrap();
        assert!(w.queue.claim(2, Route::TurnEnd).await.unwrap().is_some());
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Succeeded, "removed"));
        assert_eq!(states(&w).await, ["accepted", "uncertain", "queued", "claimed"], "a message of a run that goes on was made uncertain by another run's end");

        // The end and what it means for the messages are one change: if the second cannot be
        // written, the run is not written down as over.
        let w = with_three().await;
        sqlx::query("CREATE TRIGGER no_doubt BEFORE UPDATE OF state ON follow_ups WHEN NEW.state = 'uncertain' BEGIN SELECT RAISE(ABORT, 'it could not be written'); END").execute(w.db.pool()).await.unwrap();
        assert!(w.runner.remove(w.task, Actor::User, None).await.is_err(), "a run's end that could not be written whole was taken as written");
        assert_eq!(w.one::<Option<String>>("SELECT ended_at FROM runs WHERE id = 1").await, None, "a run was written down as over, and its messages left as they were");
        assert_eq!(states(&w).await, ["accepted", "claimed", "queued"]);
    }

    /// "Deliver now" stops the session and wakes it with the waiting message.
    /// While the task's view is open no message is sent with a wake, so the
    /// stop would leave the session stopped and nothing delivered. It is
    /// refused before anything is stopped.
    #[tokio::test]
    async fn deliver_now_stops_nothing_while_the_tasks_view_is_open() {
        let w = started().await;
        assert!(w.open(w.task).await.0.is_ok());
        w.queue.enqueue(1, "Also update the README.", Sender::User).await.unwrap();
        w.fake.calls.lock().unwrap().clear();
        let report = w.runner.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "open_in_a_view"), "{report:?}");
        assert_eq!(w.fake.calls(), [] as [String; 0], "the session was stopped for a message that could not be delivered");
        // The view's client leaves: now it is delivered.
        w.client_left().await;
        assert_eq!(word(&w.runner.deliver_now(w.task, Actor::User).await.unwrap()), (State::Succeeded, "woke"));
    }

    /// The same holds for a task that is on hold: nothing is sent to it by
    /// itself, so the stop would leave its session stopped and nothing
    /// delivered. It is refused before anything is stopped, and asking for a
    /// delivery takes no hold off.
    #[tokio::test]
    async fn deliver_now_stops_nothing_while_the_task_is_on_hold() {
        let w = started().await;
        w.queue.enqueue(1, "Also update the README.", Sender::User).await.unwrap();
        w.runner.hold(w.task, true, Actor::User).await.unwrap();
        w.fake.calls.lock().unwrap().clear();
        let report = w.runner.deliver_now(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&report), (State::Failed, "held"), "{report:?}");
        assert_eq!(w.fake.calls(), [] as [String; 0], "the session was stopped for a message that could not be delivered");
        assert_eq!(w.one::<i64>("SELECT hold FROM tasks").await, 1, "asking for a delivery took the hold off");
        assert_eq!(w.states().await, ["queued 0"], "the message no longer waits");
        // The hold is taken off: now it is delivered.
        w.runner.hold(w.task, false, Actor::User).await.unwrap();
        assert_eq!(word(&w.runner.deliver_now(w.task, Actor::User).await.unwrap()), (State::Succeeded, "woke"));
    }

    /// Stand-in views: they say of a run's view what the test tells them to,
    /// and note what they were asked.
    struct SomeViews {
        seen: Kept<Seen>,
        /// When set, seeing a client out waits here.
        gate: Kept<Option<Arc<tokio::sync::Semaphore>>>,
        /// What happens in the world while a client is being seen out.
        meanwhile: Kept<Option<Box<dyn Fn() + Send>>>,
        asked: Kept<Vec<String>>,
    }

    impl SomeViews {
        fn asked(&self) -> Vec<String> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl Detach for SomeViews {
        fn see_out(&self, task: i64, run: i64) -> BoxFuture<'_, Seen> {
            Box::pin(async move {
                self.asked.lock().unwrap().push(format!("see out {task} {run}"));
                let gate = self.gate.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                if let Some(happens) = &*self.meanwhile.lock().unwrap() {
                    happens();
                }
                *self.seen.lock().unwrap()
            })
        }

        fn give_up(&self, task: i64, run: i64) -> BoxFuture<'_, ()> {
            Box::pin(async move { self.asked.lock().unwrap().push(format!("give up {task} {run}")) })
        }
    }

    impl World {
        /// Give `runner` views that say `seen` of every run's view.
        fn views_for(runner: &Runner, seen: Seen) -> Arc<SomeViews> {
            let views = Arc::new(SomeViews { seen: Kept::new(seen), gate: Default::default(), meanwhile: Default::default(), asked: Default::default() });
            let weak: std::sync::Weak<dyn Detach> = Arc::downgrade(&(views.clone() as Arc<dyn Detach>));
            runner.set_detach(weak);
            views
        }

        /// The same for this world's own runner.
        fn views(&self, seen: Seen) -> Arc<SomeViews> {
            Self::views_for(&self.runner, seen)
        }

        /// What a turn's end would be given now: a claim, as the hook server makes it, with no
        /// lock of the runner's. (If one is given, the message is taken.)
        async fn a_turn_end_is_given(&self) -> bool {
            self.queue.claim(1, Route::TurnEnd).await.unwrap().is_some()
        }

        async fn hold(&self) -> i64 {
            self.one("SELECT hold FROM tasks WHERE id = 1").await
        }
    }

    /// Wait, at most five seconds, for `$ok` to hold.
    macro_rules! eventually {
        ($ok:expr, $($why:tt)+) => {{
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !$ok {
                assert!(std::time::Instant::now() < deadline, $($why)+);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }};
    }

    /// Finding 4ad4b7fa. A stop ends the task's view itself, and only once
    /// the task is on hold and the stop is on record: an open view keeps
    /// messages from the session, and ending it must not let one through
    /// before the hold does the same. Here the view's end, and then the stop
    /// itself, are held back: at neither moment is a turn's end given the
    /// waiting message, and the watcher's asking waits its turn.
    #[tokio::test]
    async fn a_stop_ends_the_tasks_view_only_once_the_task_is_on_hold() {
        let w = started().await;
        let views = w.views(Seen::Ended { left_by_itself: true });
        assert!(w.open(w.task).await.0.is_ok());
        w.queue.enqueue(1, "Also update the README.", Sender::User).await.unwrap();
        let (at_the_view, at_the_stop) = (Arc::new(tokio::sync::Semaphore::new(0)), Arc::new(tokio::sync::Semaphore::new(0)));
        *views.gate.lock().unwrap() = Some(at_the_view.clone());
        *w.fake.stop_gate.lock().unwrap() = Some(at_the_stop.clone());
        let stopping = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move { runner.stop(task, Actor::User).await.unwrap() }
        });
        eventually!(views.asked() == ["see out 1 1"], "the view was not asked to end: {:?}", views.asked());
        // The view is being ended: the task is on hold already, and its stop is on record.
        assert_eq!((w.hold().await, w.attached().await, w.ops().await.last().unwrap().as_str()), (1, 1, "stop user running "));
        assert!(!w.a_turn_end_is_given().await, "a message went out while the view of a task that is being stopped was ended");
        assert_eq!(w.fake.commands(), [] as [String; 0], "the session was told to stop before its view was ended");
        at_the_view.add_permits(1);
        // The view has ended, and its end is written down; the stop itself has not answered yet.
        eventually!(w.fake.commands().len() == 1, "the session was not told to stop");
        assert_eq!(views.asked(), ["see out 1 1", "give up 1 1"]);
        assert_eq!((w.hold().await, w.attached().await, w.ops().await[1].as_str()), (1, 0, "attach user succeeded left"));
        assert!(!w.a_turn_end_is_given().await, "a message went out between the end of the view and the stop");
        let pumping = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move { runner.pump(task).await.unwrap() }
        });
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!pumping.is_finished(), "a wake was decided while the task was being stopped");
        at_the_stop.add_permits(1);
        assert_eq!(word(&stopping.await.unwrap()), (State::Succeeded, "stopped"));
        assert_eq!(word(&pumping.await.unwrap()), (State::Nothing, "held"));
        assert!(!w.a_turn_end_is_given().await);

        // A session that has no process is not told anything; its view is ended all the same,
        // so that no key typed into a forgotten view wakes a task that was stopped.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        let views = w.views(Seen::Ended { left_by_itself: true });
        assert!(w.open(w.task).await.0.is_ok());
        assert_eq!(word(&w.runner.stop(w.task, Actor::User).await.unwrap()), (State::Succeeded, "no_process"));
        assert_eq!(views.asked(), ["see out 1 1", "give up 1 1"]);
        assert_eq!((w.hold().await, w.attached().await, w.ops().await[1].as_str()), (1, 0, "attach user succeeded left"));

        // No view: nothing to end, and nothing given up.
        let w = started().await;
        let views = w.views(Seen::NoView);
        assert_eq!(word(&w.runner.stop(w.task, Actor::User).await.unwrap()), (State::Succeeded, "stopped"));
        assert_eq!(views.asked(), ["see out 1 1"]);
    }

    /// Finding 4ad4b7fa. A removal ends the task's view itself, once the
    /// removal is on record: while a removal is not settled nothing is sent
    /// to the session, so the record is what keeps a message back when the
    /// open view no longer does. No hold is put on for it.
    #[tokio::test]
    async fn a_removal_ends_the_tasks_view_only_once_it_is_on_record() {
        let w = started().await;
        let views = w.views(Seen::Ended { left_by_itself: true });
        assert!(w.open(w.task).await.0.is_ok());
        w.queue.enqueue(1, "Also update the README.", Sender::User).await.unwrap();
        let (at_the_view, at_the_removal) = (Arc::new(tokio::sync::Semaphore::new(0)), Arc::new(tokio::sync::Semaphore::new(0)));
        *views.gate.lock().unwrap() = Some(at_the_view.clone());
        *w.fake.remove_gate.lock().unwrap() = Some(at_the_removal.clone());
        let removing = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move { runner.remove(task, Actor::User, None).await.unwrap() }
        });
        eventually!(views.asked() == ["see out 1 1"], "the view was not asked to end: {:?}", views.asked());
        assert_eq!((w.hold().await, w.attached().await, w.ops().await.last().unwrap().as_str()), (0, 1, "remove user running "));
        assert!(!w.a_turn_end_is_given().await, "a message went out while the view of a task that is being removed was ended");
        assert_eq!(w.fake.commands(), [] as [String; 0], "the session was removed before its view was ended");
        at_the_view.add_permits(1);
        eventually!(w.fake.commands().len() == 1, "the session was not removed");
        assert_eq!(views.asked(), ["see out 1 1", "give up 1 1"]);
        assert_eq!((w.attached().await, w.ops().await[1].as_str()), (0, "attach user succeeded left"));
        assert!(!w.a_turn_end_is_given().await, "a message went out between the end of the view and the removal");
        // Claude Code refuses: the session stays, with no view and no hold. Its message goes at its next turn end.
        let kept = "kept 2db186c2 — its worktree is still at “/x/a-task”\n  1 unpushed commit on “a-task”. It exists on no remote, so deleting the worktree would lose it.\n  push it and run 'claude rm 2db186c2' again, or discard the worktree and its commits: claude rm 2db186c2 --discard-unpushed abc1234@a-task\n";
        w.fake.removes.lock().unwrap().push_back(Remove::Refuses(kept));
        at_the_removal.add_permits(1);
        assert_eq!(word(&removing.await.unwrap()), (State::Failed, "refused_by_claude"));
        assert_eq!((w.hold().await, w.attached().await), (0, 0), "a removal that was refused left a hold, or a view");
        assert!(w.a_turn_end_is_given().await, "a removal that was refused went on keeping messages from the session");

        // A session that is no longer listed: its run is ended, and its view first.
        let w = started().await;
        let views = w.views(Seen::Ended { left_by_itself: false });
        assert!(w.open(w.task).await.0.is_ok());
        w.show(SESSIONS[0], Shown::Absent);
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Succeeded, "already_gone"));
        assert_eq!(views.asked(), ["see out 1 1", "give up 1 1"]);
        assert_eq!((w.attached().await, w.ops().await[1].as_str()), (0, "attach user unknown outcome_unknown"));
    }

    /// Finding 3129c9dd. What the user confirms, they confirm about the
    /// session they were shown. A request that names its run is refused when
    /// that run is not the task's any more: before the hold, before the
    /// view, before anything is run or given up.
    #[tokio::test]
    async fn what_was_asked_of_one_run_touches_nothing_of_another() {
        let w = started().await;
        // Run 1 is removed and the task started again: run 2, with a message that waits for it.
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Succeeded, "removed"));
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.show(SESSIONS[1], Shown::Working);
        w.queue.enqueue(2, "Also update the README.", Sender::User).await.unwrap();
        w.fake.calls.lock().unwrap().clear();
        let as_it_stands = || async {
            let messages: Vec<String> = w.queue.for_run(2).await.unwrap().iter().map(|m| format!("{} {}", m.state, m.offers)).collect();
            (messages, w.hold().await, w.one::<i64>("SELECT id FROM runs WHERE ended_at IS NULL").await, w.attached().await)
        };
        let (before, written) = (as_it_stands().await, w.ops().await.len());
        assert_eq!(before, (vec!["queued 0".to_string()], 0, 2, 0));

        let asked_of_the_old_run = [
            w.runner.stop_of(w.task, Some(1), Actor::User).await.unwrap(),
            w.runner.deliver_now_of(w.task, Some(1), Actor::User).await.unwrap(),
            w.runner.remove_of(w.task, Some(1), Actor::User, None).await.unwrap(),
            w.runner.release_of(w.task, Some(1), Actor::User).await.unwrap(),
        ];
        for report in &asked_of_the_old_run {
            assert_eq!(word(report), (State::Failed, "run_changed"), "{report:?}");
            assert!(report.text.contains("run 1") && report.text.contains("run 2") && report.text.contains("Nothing was done"), "{}", report.text);
            assert_eq!(report.run, None, "a refusal about a run that is over was put on the task's new run");
        }
        assert_eq!(w.fake.calls(), [] as [String; 0], "something was asked of Claude Code for a run that is not the task's any more");
        assert_eq!(as_it_stands().await, before, "something of the task's new run was changed");
        // Each request is on record as refused.
        assert_eq!(w.ops().await[written..], ["stop user failed run_changed", "deliver_now user failed run_changed", "remove user failed run_changed", "release user failed run_changed"]);
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM ops WHERE outcome LIKE 'run_changed%' AND run_id IS NOT NULL").await, 0);

        // A message that was written for the old run is not saved for the new one.
        let refused = w.runner.follow_up_of(w.task, Some(1), "For the session I saw.", Actor::User).await;
        assert!(refused.as_ref().is_err_and(|why| format!("{why:#}").contains("another run") && format!("{why:#}").contains("not saved")), "{refused:?}");
        assert_eq!(as_it_stands().await, before);

        // Who may ask is still asked first: the Driver is told that, whatever run it names.
        let driver = w.runner.stop_of(w.task, Some(1), Actor::Driver).await.unwrap();
        assert_eq!(word(&driver), (State::Failed, "users_only"), "{driver:?}");

        // Asked of the run the task has now, each does what it does.
        let (_, sent) = w.runner.follow_up_of(w.task, Some(2), "For this one.", Actor::User).await.unwrap();
        assert_eq!(sent.state, State::Nothing, "{sent:?}");
        assert_eq!(word(&w.runner.stop_of(w.task, Some(2), Actor::User).await.unwrap()), (State::Succeeded, "stopped"));
        assert_eq!(word(&w.runner.remove_of(w.task, Some(2), Actor::User, None).await.unwrap()), (State::Succeeded, "removed"));
        // And a task with no run that is not over has no run to ask of.
        let none = w.runner.release_of(w.task, Some(2), Actor::User).await.unwrap();
        assert_eq!(word(&none), (State::Failed, "run_changed"), "{none:?}");
        assert!(none.text.contains("no run that is not over"), "{}", none.text);
    }

    /// The same, when the run changes while the request waits for the task.
    /// A removal is under way and holds the task; a start waits behind it;
    /// and one of each thing that is asked of a run waits behind both, each
    /// asked of the old run: a stop, a giving up, a "deliver now", a removal
    /// and a message. When their turn comes the task has its new run, and
    /// nothing of that is touched. What the asker saw before the wait proves
    /// nothing: the run is asked for once the task is the request's own.
    #[tokio::test]
    async fn a_request_that_waited_while_the_run_changed_touches_nothing_of_the_new_run() {
        let w = started().await;
        let at_the_removal = Arc::new(tokio::sync::Semaphore::new(0));
        *w.fake.remove_gate.lock().unwrap() = Some(at_the_removal.clone());
        let removing = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move { runner.remove(task, Actor::User, None).await.unwrap() }
        });
        eventually!(w.ops().await.last().is_some_and(|op| op.starts_with("remove user running")), "the removal did not begin: {:?}", w.ops().await);
        let starting = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move { runner.start(task, "brief", Actor::User).await.unwrap() }
        });
        tokio::time::sleep(Duration::from_millis(60)).await;
        let (runner, task) = (w.runner.clone(), w.task);
        let asked_of_the_old_run = [
            tokio::spawn({
                let runner = runner.clone();
                async move { runner.stop_of(task, Some(1), Actor::User).await.unwrap() }
            }),
            tokio::spawn({
                let runner = runner.clone();
                async move { runner.release_of(task, Some(1), Actor::User).await.unwrap() }
            }),
            tokio::spawn({
                let runner = runner.clone();
                async move { runner.deliver_now_of(task, Some(1), Actor::User).await.unwrap() }
            }),
            tokio::spawn({
                let runner = runner.clone();
                async move { runner.remove_of(task, Some(1), Actor::User, None).await.unwrap() }
            }),
        ];
        let writing = tokio::spawn(async move { runner.follow_up_of(task, Some(1), "For the session I saw.", Actor::User).await });
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!starting.is_finished() && !writing.is_finished() && asked_of_the_old_run.iter().all(|one| !one.is_finished()), "something did not wait for the removal");
        // The removal that is under way goes on; a removal that came after it, were one made, would not wait here.
        *w.fake.remove_gate.lock().unwrap() = None;
        at_the_removal.add_permits(1);
        assert_eq!(word(&removing.await.unwrap()), (State::Succeeded, "removed"));
        assert_eq!(word(&starting.await.unwrap()), (State::Succeeded, "started"));
        for one in asked_of_the_old_run {
            let report = one.await.unwrap();
            assert_eq!(word(&report), (State::Failed, "run_changed"), "{report:?}");
        }
        let unsaved = writing.await.unwrap();
        assert!(unsaved.as_ref().is_err_and(|why| format!("{why:#}").contains("not saved")), "{unsaved:?}");
        assert!(w.fake.commands().iter().all(|call| !call.starts_with("stop") && !call.starts_with("remove") || call.contains(short(SESSIONS[0]))), "something was asked of the new run's session: {:?}", w.fake.commands());
        assert_eq!(w.hold().await, 0, "the task was put on hold for a stop that was asked of a run that is over");
        assert_eq!(w.one::<i64>("SELECT id FROM runs WHERE ended_at IS NULL").await, 2, "the new run did not stay the task's");
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM ops WHERE run_id = 2 AND kind IN ('stop', 'release', 'deliver_now', 'remove')").await, 0);
        assert!(w.queue.for_run(2).await.unwrap().is_empty(), "a message that was written for the old run was saved for the new one");
    }

    /// Advisory 0a721892. A terminal is opened for the run its asker saw. An
    /// opening can wake a session, so one that was asked for of a run that
    /// is over opens nothing of the run the task has by then, in neither of
    /// the two ways an opening goes: a terminal of the task's run that is
    /// there is not shown (that would make it the task's newest view, and
    /// mark the run as open in one), and no client is started (which may
    /// wake the run's session).
    #[tokio::test]
    async fn a_terminal_that_was_asked_for_of_one_run_opens_nothing_of_another() {
        let w = started().await;
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Succeeded, "removed"));
        // The task has no run now: the one that was asked of is over, and that is said.
        let over = refusal(w.open_of(&w.runner, w.task, Some(1), Some("the one that is there"), Ok("a new one")).await);
        assert_eq!(word(&over), (State::Nothing, "run_changed"), "{over:?}");
        assert!(over.text.contains("run 1") && over.text.contains("no run that is not over"), "{}", over.text);
        // Started again: run 2, whose session sleeps, so that a client would wake it.
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.show(SESSIONS[1], Shown::NoProcess);
        w.fake.calls.lock().unwrap().clear();
        let as_it_stands = || async { (w.one::<i64>("SELECT attached FROM runs WHERE id = 2").await, w.ops().await) };
        let before = as_it_stands().await;
        assert_eq!(before.0, 0);

        // Asked of run 1: with a terminal of the task's run there, and with none.
        for there in [Some("the one that is there"), None] {
            let refused = refusal(w.open_of(&w.runner, w.task, Some(1), there, Ok("a new one")).await);
            assert_eq!(word(&refused), (State::Nothing, "run_changed"), "{there:?}: {refused:?}");
            assert!(refused.text.contains("run 1") && refused.text.contains("run 2") && refused.text.contains("Nothing was opened"), "{}", refused.text);
            assert_eq!(refused.run, None, "{there:?}: a refusal about a run that is over was put on the task's new run");
            assert_eq!(as_it_stands().await, before, "{there:?}: something of the task's new run was changed");
            assert_eq!(w.fake.calls(), [] as [String; 0], "{there:?}: something was asked of Claude Code");
        }

        // Asked of the run the task has, each way opens. The terminal that is there is shown, ...
        let (shown, asked) = w.open_of(&w.runner, w.task, Some(2), Some("the one that is there"), Ok("a new one")).await;
        let shown = shown.expect("refused");
        assert_eq!((shown.run, shown.terminal, shown.op, asked), (2, "the one that is there", None, None));
        assert_eq!(as_it_stands().await, (1, before.1.clone()));
        w.queue.set_attached(2, false).await.unwrap();
        // ... and with none there a client is started, which wakes the session.
        let (made, asked) = w.open_of(&w.runner, w.task, Some(2), None, Ok("a new one")).await;
        let made = made.expect("refused");
        assert_eq!((made.run, made.terminal, made.wakes, asked.map(|asked| asked.run)), (2, "a new one", true, Some(2)));
        assert_eq!(w.ops().await[before.1.len()..], ["attach user running "]);
    }

    /// The same, when the run changes while the opening waits for the task.
    /// A removal is under way and holds the task; a start waits behind it;
    /// and two openings that were asked for of the old run wait behind
    /// both. One would find a terminal of the task's run there, the other
    /// would start a client. When their turn comes the task has its new
    /// run, and neither opens anything: which run the task has is asked once
    /// the task is the opening's own, and before either way is taken.
    #[tokio::test]
    async fn an_opening_that_waited_while_the_run_changed_opens_nothing_of_the_new_run() {
        let w = started().await;
        let at_the_removal = Arc::new(tokio::sync::Semaphore::new(0));
        *w.fake.remove_gate.lock().unwrap() = Some(at_the_removal.clone());
        let removing = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move { runner.remove(task, Actor::User, None).await.unwrap() }
        });
        eventually!(w.ops().await.last().is_some_and(|op| op.starts_with("remove user running")), "the removal did not begin: {:?}", w.ops().await);
        let starting = tokio::spawn({
            let (runner, task) = (w.runner.clone(), w.task);
            async move { runner.start(task, "brief", Actor::User).await.unwrap() }
        });
        tokio::time::sleep(Duration::from_millis(60)).await;
        let clients = Arc::new(AtomicUsize::new(0));
        let opening = |there: Option<&'static str>| {
            let (runner, task, clients) = (w.runner.clone(), w.task, clients.clone());
            tokio::spawn(async move {
                let made = move |_, _, _, _| async move {
                    clients.fetch_add(1, Ordering::SeqCst);
                    Ok("a new one")
                };
                runner.open_view(task, Some(1), move |_| async move { there }, made, |_, terminal| terminal).await.unwrap()
            })
        };
        let (showing, making) = (opening(Some("the one that is there")), opening(None));
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!starting.is_finished() && !showing.is_finished() && !making.is_finished(), "something did not wait for the removal");
        at_the_removal.add_permits(1);
        assert_eq!(word(&removing.await.unwrap()), (State::Succeeded, "removed"));
        assert_eq!(word(&starting.await.unwrap()), (State::Succeeded, "started"));
        for opened in [showing.await.unwrap(), making.await.unwrap()] {
            let refused = opened.expect_err("a terminal of the new run was opened for an asking of the old one");
            assert_eq!(word(&refused), (State::Nothing, "run_changed"), "{refused:?}");
        }
        assert_eq!(clients.load(Ordering::SeqCst), 0, "a client was started for the new run");
        assert_eq!(w.one::<i64>("SELECT id FROM runs WHERE ended_at IS NULL").await, 2, "the new run did not stay the task's");
        assert_eq!(w.one::<i64>("SELECT attached FROM runs WHERE id = 2").await, 0, "the new run was marked as open in a view");
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM ops WHERE kind = 'attach'").await, 0);
    }

    /// Finding 4ad4b7fa. The end of the view could not be written down: the
    /// session is told nothing, and the view is not given up. A stop leaves
    /// its hold on all the same; a removal is settled as not made.
    #[tokio::test]
    async fn a_stop_or_a_removal_whose_view_could_not_be_closed_tells_the_session_nothing() {
        let w = started().await;
        let views = w.views(Seen::Ended { left_by_itself: true });
        assert!(w.open(w.task).await.0.is_ok());
        sqlx::query(NO_END_WRITTEN).execute(w.db.pool()).await.unwrap();
        let stopped = w.runner.stop(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&stopped), (State::Failed, "view_not_closed"), "{stopped:?}");
        assert!(stopped.text.contains("on hold"), "{}", stopped.text);
        assert_eq!((w.hold().await, w.attached().await, w.ops().await[1].as_str()), (1, 1, "attach user running "));
        let removed = w.runner.remove(w.task, Actor::User, None).await.unwrap();
        assert_eq!(word(&removed), (State::Failed, "view_not_closed"), "{removed:?}");
        assert_eq!(w.fake.commands(), [] as [String; 0], "the session was told something although its view could not be closed");
        assert_eq!(views.asked(), ["see out 1 1", "see out 1 1"], "a view whose end could not be written down was given up");
        assert_eq!(w.one::<Option<String>>("SELECT ended_at FROM runs WHERE id = 1").await, None);
        // Once it can be written, the removal is made.
        sqlx::query("DROP TRIGGER no_view").execute(w.db.pool()).await.unwrap();
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Succeeded, "removed"));
    }

    /// Finding 16320cf8. A message that was saved is told as saved, with its
    /// tag, whatever becomes of the try to send it on: a caller that got an
    /// error would send it again, and the session would be told twice. Here
    /// what follows the saving fails in three ways: why a held message waits
    /// cannot be written down; a wake was made and its last note cannot be
    /// written down; and the wake's own record cannot be written at all.
    #[tokio::test]
    async fn a_message_that_was_saved_is_told_as_saved_whatever_follows() {
        const NO_WHY: &str = "CREATE TRIGGER no_why BEFORE UPDATE OF waits_because ON runs BEGIN SELECT RAISE(ABORT, 'test: why it waits cannot be written'); END";
        // Held: nothing is sent, and the reason cannot be written down.
        let w = started().await;
        w.runner.hold(w.task, true, Actor::User).await.unwrap();
        sqlx::query(NO_WHY).execute(w.db.pool()).await.unwrap();
        let (tag, report) = w.runner.follow_up(w.task, "Use tabs.", Actor::User).await.expect("a message that was saved was reported as not sent");
        assert_eq!((report.state, report.code), (State::Nothing, "held"), "{report:?}");
        assert!(report.text.contains("could not be written down"), "{}", report.text);
        assert_eq!(w.one::<String>("SELECT group_concat(tag || ' ' || state) FROM follow_ups").await, format!("{tag} queued"));

        // Asleep: the wake is made, and its last note cannot be written down.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        sqlx::query(NO_WHY).execute(w.db.pool()).await.unwrap();
        let (tag, report) = w.runner.follow_up(w.task, "Use tabs.", Actor::User).await.expect("a message that was sent on was reported as not sent");
        assert_eq!((report.state, report.code), (State::Succeeded, "woke"), "{report:?}");
        assert_eq!(w.one::<String>("SELECT group_concat(tag || ' ' || state) FROM follow_ups").await, format!("{tag} claimed"));
        assert_eq!(w.fake.commands().iter().filter(|command| command.starts_with("resume")).count(), 1);

        // Asleep, and the wake's own record cannot be written: what became of the message is not known here.
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        sqlx::query("CREATE TRIGGER no_wake BEFORE INSERT ON ops WHEN NEW.kind = 'resume' BEGIN SELECT RAISE(ABORT, 'test: no wake can be written down'); END").execute(w.db.pool()).await.unwrap();
        let (tag, report) = w.runner.follow_up(w.task, "Use tabs.", Actor::User).await.expect("a message that was saved was reported as not sent");
        assert_eq!((report.state, report.code), (State::Unknown, "saved_not_sent_on"), "{report:?}");
        assert!(report.text.contains(&tag) && report.text.contains("no wake can be written down"), "{}", report.text);
        assert_eq!(w.one::<String>("SELECT group_concat(tag) FROM follow_ups").await, tag, "the message was not saved once");
        assert!(w.runner.follow_up(999, "x", Actor::User).await.is_err(), "a message for a task that is not there was saved");
    }

    /// The user sends a message again whose wake was never settled. That
    /// wake is given up with it, the old message is closed and its text
    /// waits again in its place, and then it is sent on: before a message
    /// that came later. Only the user can say so, and only of a message
    /// whose arrival is not known.
    #[tokio::test]
    async fn a_message_is_sent_again_past_the_wake_that_carried_it() {
        let (w, again) = a_wake_cut_short().await;
        let first = w.queue.for_run(1).await.unwrap()[0].tag.clone();
        // It has left, and may yet be seen to arrive: that is not for sending again.
        assert!(again.send_again(&first, Actor::User).await.is_err(), "a message that may yet arrive was sent again");
        assert!(w.queue.mark_uncertain(&first, 1).await.unwrap());
        assert!(again.send_again(&first, Actor::Driver).await.is_err(), "the Driver sent a message again");
        assert!(again.send_again("fu-nonesuch000", Actor::User).await.is_err(), "a message nobody has was sent again");
        assert_eq!(w.states().await, ["uncertain 1", "queued 0"]);
        assert_eq!(word(&again.pump(w.task).await.unwrap()), (State::Nothing, "wake_unsettled"));

        let sent = again.send_again(&first, Actor::User).await.unwrap();
        let SentAgain::Queued { tag, report } = sent else { panic!("not queued again: {sent:?}") };
        assert_eq!(word(&report), (State::Succeeded, "woke"), "{report:?}");
        // The wake that carried it is given up, and one is made for the message that was sent again.
        assert_eq!(w.ops().await[1..], ["resume user failed released", "resume user succeeded woke"]);
        let line: Vec<String> = w.queue.for_run(1).await.unwrap().iter().map(|m| format!("{} {}", m.text, m.state)).collect();
        assert_eq!(line, ["Also update the README. cancelled", "Also update the README. claimed", "And the changelog. queued"], "the message that was sent again did not go before the later one");
        assert_eq!(w.queue.for_run(1).await.unwrap()[1].tag, tag);
        let woken_with = w.fake.taken.lock().unwrap().last().cloned().unwrap_or_default();
        assert!(woken_with.contains(&tag) && woken_with.contains("Also update the README."), "the session was not woken with the message that was sent again: {woken_with}");
    }

    /// Sending again gives up the wake that carried the message, and nothing
    /// else that was begun for the session: a stop that is not settled still
    /// keeps every message back. And all of it is one change: when the wake
    /// cannot be given up, the message stays as it was.
    #[tokio::test]
    async fn sending_again_gives_up_nothing_but_the_wake_that_carried_the_message() {
        // A message given at a turn's end and never seen to arrive; then a stop whose answer is not known.
        let w = started().await;
        let (tag, _) = w.runner.follow_up(w.task, "Use tabs.", Actor::User).await.unwrap();
        let out = w.queue.claim(1, Route::TurnEnd).await.unwrap().unwrap();
        assert!(w.queue.mark_uncertain(&tag, out.offer).await.unwrap());
        w.fake.stops.lock().unwrap().push_back(Stop::TimesOutAndTheSessionStops);
        assert_eq!(word(&w.runner.stop(w.task, Actor::User).await.unwrap()), (State::Unknown, "outcome_unknown"));
        w.runner.hold(w.task, false, Actor::User).await.unwrap();
        let sent = w.runner.send_again(&tag, Actor::User).await.unwrap();
        let SentAgain::Queued { tag: anew, report } = sent else { panic!("not queued again: {sent:?}") };
        assert_eq!(word(&report), (State::Nothing, "operation_unsettled"), "a stop that is not settled was given up with the message: {report:?}");
        assert_eq!(w.ops().await.last().map(String::as_str), Some("stop user unknown outcome_unknown"));
        assert_eq!(w.states().await, ["cancelled 1", "queued 0"]);
        assert_eq!(w.queue.for_run(1).await.unwrap()[1].tag, anew);

        // The wake that is given up is the one of the message's own run that carried this very
        // message. Beside it stand a wake of the same run that carried another message, and one
        // on record for another run under this message's tag: neither is touched.
        let (w, again) = a_wake_cut_short().await;
        let first = w.queue.for_run(1).await.unwrap()[0].tag.clone();
        assert!(w.queue.mark_uncertain(&first, 1).await.unwrap());
        for (run, tag) in [(1, "fu-0123456789ab"), (7, first.as_str())] {
            sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (?, ?, 'resume', 'driver', ?, 'unknown', 'then')")
                .bind(w.task)
                .bind(run)
                .bind(json!({"tag": tag, "offer": 1}).to_string())
                .execute(w.db.pool())
                .await
                .unwrap();
        }
        let sent = again.send_again(&first, Actor::User).await.unwrap();
        let SentAgain::Queued { report, .. } = sent else { panic!("not queued again: {sent:?}") };
        assert_eq!(w.ops().await[1..], ["resume user failed released", "resume driver unknown ", "resume driver unknown "], "another wake was given up with the message's own");
        assert_eq!(word(&report), (State::Nothing, "wake_unsettled"), "{report:?}");

        // The wake that carried a message cannot be given up: nothing is changed.
        let (w, again) = a_wake_cut_short().await;
        let first = w.queue.for_run(1).await.unwrap()[0].tag.clone();
        assert!(w.queue.mark_uncertain(&first, 1).await.unwrap());
        sqlx::query("CREATE TRIGGER no_giving_up BEFORE UPDATE OF state ON ops WHEN NEW.state = 'failed' BEGIN SELECT RAISE(ABORT, 'test: the wake cannot be given up'); END").execute(w.db.pool()).await.unwrap();
        let failed = again.send_again(&first, Actor::User).await.expect_err("a message was sent again past a wake that could not be given up");
        assert!(format!("{failed:#}").contains("the wake cannot be given up"), "{failed:#}");
        assert_eq!(w.states().await, ["uncertain 1", "queued 0"], "the message was closed, or queued again, although its wake was not given up");
        assert_eq!(word(&again.pump(w.task).await.unwrap()), (State::Nothing, "wake_unsettled"));
    }

    /// A message of a run that is over is not queued again: its text is
    /// handed back, and nothing is changed. It can still be dropped. And a
    /// message that was queued again is told as saved, with its new name,
    /// whatever becomes of sending it on.
    #[tokio::test]
    async fn a_message_of_a_run_that_is_over_is_handed_back_and_one_that_was_saved_is_told_as_saved() {
        let w = started().await;
        let (tag, _) = w.runner.follow_up(w.task, "Use tabs.", Actor::User).await.unwrap();
        w.queue.claim(1, Route::TurnEnd).await.unwrap().unwrap();
        // The session is removed: what had left and was never seen to arrive is the user's to decide.
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Succeeded, "removed"));
        assert_eq!(w.states().await, ["uncertain 1"]);
        assert_eq!(w.runner.send_again(&tag, Actor::User).await.unwrap(), SentAgain::RunOver { text: "Use tabs.".into() });
        assert_eq!(w.states().await, ["uncertain 1"], "something was changed for a run that is over");
        // The task is started again, and a wake of its new session is cut short. That wake is
        // the new run's own: the old run's message is still handed back, and nothing of the
        // new run is given up or queued for it.
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        w.fake.show(SESSIONS[1], None, Shown::NoProcess, &w.checkout());
        w.fake.wakes.lock().unwrap().push_back(Wake::IsStillOnItsWayWhenItsCallerGoesAway);
        let cut = tokio::time::timeout(Duration::from_millis(300), w.runner.follow_up(w.task, "For the new session.", Actor::User)).await;
        assert!(cut.is_err(), "the wake answered");
        let all = || async { (w.ops().await, w.one::<String>("SELECT group_concat(run_id || ' ' || state || ' ' || text, '; ') FROM follow_ups").await) };
        let before = all().await;
        assert!(before.0.last().is_some_and(|op| op.starts_with("resume user running")) && before.1.ends_with("2 claimed For the new session."), "{before:?}");
        assert_eq!(w.runner.send_again(&tag, Actor::User).await.unwrap(), SentAgain::RunOver { text: "Use tabs.".into() });
        assert_eq!(all().await, before, "something of the task's new run was changed for a message of its old one");
        assert!(w.runner.cancel(&tag, Actor::User).await.unwrap());
        assert_eq!(w.states().await, ["cancelled 1"]);

        // Queued again, and the wake's own record cannot be written.
        let (w, again) = a_wake_cut_short().await;
        let first = w.queue.for_run(1).await.unwrap()[0].tag.clone();
        assert!(w.queue.mark_uncertain(&first, 1).await.unwrap());
        sqlx::query("CREATE TRIGGER no_wake BEFORE INSERT ON ops WHEN NEW.kind = 'resume' BEGIN SELECT RAISE(ABORT, 'test: no wake can be written down'); END").execute(w.db.pool()).await.unwrap();
        let sent = again.send_again(&first, Actor::User).await.expect("a message that was queued again was reported as not sent again");
        let SentAgain::Queued { tag, report } = sent else { panic!("not queued again: {sent:?}") };
        assert_eq!(word(&report), (State::Unknown, "saved_not_sent_on"), "{report:?}");
        assert!(report.text.contains(&tag) && report.text.contains("no wake can be written down"), "{}", report.text);
        assert_eq!(w.queue.for_run(1).await.unwrap().iter().filter(|m| m.tag == tag).count(), 1, "the message was not queued again once");
    }

    /// A message is seen to arrive while it is being sent again. One of the
    /// two happens, whole, and the other finds nothing to do: a message that
    /// arrived is not sent again, and one that was sent again is not
    /// accepted under its old name. Seeing a message arrive does not wait
    /// for the task's turn, so the change itself has to decide.
    #[tokio::test]
    async fn a_message_that_arrives_while_it_is_sent_again_is_one_or_the_other() {
        let (mut arrived, mut sent_again) = (0, 0);
        // The first round lets the arrival go first, the second the sending again; the rest race.
        for (wait_to_accept, wait_to_send) in [(0, 40), (40, 0), (0, 0), (0, 0), (0, 1), (1, 0)] {
            let (w, again) = a_wake_cut_short().await;
            let first = w.queue.for_run(1).await.unwrap()[0].tag.clone();
            assert!(w.queue.mark_uncertain(&first, 1).await.unwrap());
            let accept = async {
                tokio::time::sleep(Duration::from_millis(wait_to_accept)).await;
                w.queue.accept(&first).await.unwrap()
            };
            let send = async {
                tokio::time::sleep(Duration::from_millis(wait_to_send)).await;
                again.send_again(&first, Actor::User).await
            };
            let (accepted, sent) = tokio::join!(accept, send);
            let line: Vec<String> = w.queue.for_run(1).await.unwrap().iter().map(|m| format!("{} {}", m.text, m.state)).collect();
            let wakes = w.ops().await[1..].to_vec();
            match (accepted, &sent) {
                (true, Err(_)) => {
                    arrived += 1;
                    assert_eq!(line, ["Also update the README. accepted", "And the changelog. queued"], "{sent:?}");
                    assert_eq!(wakes, ["resume user succeeded woke"]);
                }
                (false, Ok(SentAgain::Queued { .. })) => {
                    sent_again += 1;
                    assert_eq!(line, ["Also update the README. cancelled", "Also update the README. claimed", "And the changelog. queued"]);
                    assert_eq!(wakes, ["resume user failed released", "resume user succeeded woke"]);
                }
                both_or_neither => panic!("the message was seen to arrive: {}; and it was sent again: {:?}", both_or_neither.0, both_or_neither.1),
            }
        }
        assert!(arrived > 0 && sent_again > 0, "the rounds did not reach both ends: {arrived} / {sent_again}");
    }

    /// Only the user drops a message, and only one that still waits or whose
    /// arrival was never seen. Dropping a message gives up nothing: a wake
    /// that carried it and is not settled may still arrive, and goes on
    /// keeping other messages back until the user gives it up.
    #[tokio::test]
    async fn only_the_user_drops_a_message_and_only_one_that_has_not_left() {
        let w = started().await;
        let (waiting, _) = w.runner.follow_up(w.task, "Use tabs.", Actor::Driver).await.unwrap();
        assert!(w.runner.cancel(&waiting, Actor::Driver).await.is_err(), "the Driver dropped a message");
        assert_eq!(w.states().await, ["queued 0"]);
        assert!(w.runner.cancel(&waiting, Actor::User).await.unwrap());
        assert!(!w.runner.cancel(&waiting, Actor::User).await.unwrap(), "a message was dropped twice");
        assert!(!w.runner.cancel("fu-nonesuch000", Actor::User).await.unwrap());
        let (left, _) = w.runner.follow_up(w.task, "Use spaces.", Actor::User).await.unwrap();
        w.queue.claim(1, Route::TurnEnd).await.unwrap().unwrap();
        assert!(!w.runner.cancel(&left, Actor::User).await.unwrap(), "a message that has left was called back");
        assert_eq!(w.states().await, ["cancelled 0", "claimed 1"]);
        // Seen to arrive: there is nothing to drop.
        assert!(w.queue.accept(&left).await.unwrap());
        assert!(!w.runner.cancel(&left, Actor::User).await.unwrap(), "a message that had arrived was dropped");
        assert_eq!(w.states().await, ["cancelled 0", "accepted 1"]);

        // Never seen to arrive, and the wake that carried it is not settled: the message is
        // dropped, and the wake stays as it is.
        let (w, again) = a_wake_cut_short().await;
        let first = w.queue.for_run(1).await.unwrap()[0].tag.clone();
        assert!(w.queue.mark_uncertain(&first, 1).await.unwrap());
        let wake_before = w.ops().await[1].clone();
        assert!(again.cancel(&first, Actor::User).await.unwrap());
        assert_eq!(w.states().await, ["cancelled 1", "queued 0"]);
        assert_eq!((w.ops().await[1].clone(), wake_before.starts_with("resume user unknown")), (wake_before, true), "dropping a message gave up the wake that carried it");
        assert_eq!(word(&again.pump(w.task).await.unwrap()), (State::Nothing, "wake_unsettled"));
    }

    /// Before a task is started again, what is left of the view of its last
    /// run is ended: a client that would not end when its session was
    /// removed is seen out once more, and its end is written down. One that
    /// still has not ended does not keep the task from being started, and
    /// is named. A task whose run has not ended is left alone (its start
    /// refuses by itself). And an end that cannot be written down is an
    /// error: the view is as it was.
    #[tokio::test]
    async fn before_a_task_is_started_again_what_is_left_of_its_last_view_is_ended() {
        let w = started().await;
        let views = w.views(Seen::StillRuns);
        assert!(w.open(w.task).await.0.is_ok());
        assert_eq!(w.runner.end_last_view(w.task).await.unwrap(), None);
        assert_eq!(views.asked(), [] as [String; 0], "the view of a run that has not ended was touched");
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Succeeded, "removed"));
        assert_eq!(views.asked(), ["see out 1 1"]);

        // Its client had not ended at the removal, and has not now.
        let left = w.runner.end_last_view(w.task).await.unwrap().expect("a client that still runs was not named");
        assert!(left.contains("has not ended"), "{left}");
        assert_eq!((w.attached().await, w.ops().await[1].as_str()), (1, "attach user running "), "something was written down for a client that has not ended");

        // It has ended, and that cannot be written down.
        *views.seen.lock().unwrap() = Seen::Ended { left_by_itself: false };
        sqlx::query(NO_END_WRITTEN).execute(w.db.pool()).await.unwrap();
        let failed = w.runner.end_last_view(w.task).await.expect_err("an end that was not written down was passed over");
        assert!(format!("{failed:#}").contains("could not be written down"), "{failed:#}");
        assert_eq!((w.attached().await, views.asked().len()), (1, 3), "a view whose end could not be written down was given up");

        // Once it can be, it is, and the view is given up.
        sqlx::query("DROP TRIGGER no_view").execute(w.db.pool()).await.unwrap();
        assert_eq!(w.runner.end_last_view(w.task).await.unwrap(), None);
        assert_eq!((w.attached().await, w.ops().await[1].as_str()), (0, "attach user unknown outcome_unknown"));
        assert_eq!(views.asked()[3..], ["see out 1 1", "give up 1 1"]);

        // A second run, removed with its client still there: it is that run's view, the last one's.
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        // The start itself saw the last run's view out, just before its launch.
        assert_eq!(views.asked()[5..], ["see out 1 1", "give up 1 1"]);
        w.show(SESSIONS[1], Shown::Working);
        *views.seen.lock().unwrap() = Seen::StillRuns;
        assert!(w.open(w.task).await.0.is_ok());
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Succeeded, "removed"));
        assert!(w.runner.end_last_view(w.task).await.unwrap().is_some());
        assert_eq!(views.asked()[7..], ["see out 1 2", "see out 1 2"], "the view of an earlier run was taken for the last one's");
    }

    /// The reviewer's condition on finding 4ad4b7fa. A client that was asked
    /// to leave, and told to end, and has not ended, does not keep a task
    /// from being stopped or removed. But the answer says both things: what
    /// became of the session, and that the client is still there. Nothing is
    /// written down for that client: the run stays open in a view on record,
    /// with its opening under way, until the client's end is seen.
    #[tokio::test]
    async fn a_client_that_has_not_ended_does_not_keep_a_task_from_being_stopped_or_removed() {
        let w = started().await;
        let views = w.views(Seen::StillRuns);
        assert!(w.open(w.task).await.0.is_ok());
        let stopped = w.runner.stop(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&stopped), (State::Succeeded, "stopped"), "{stopped:?}");
        assert!(stopped.text.contains("has not ended") && stopped.text.contains("on hold"), "{}", stopped.text);
        assert_eq!((w.hold().await, w.attached().await, w.ops().await[1].as_str()), (1, 1, "attach user running "), "something was written down for a client that has not ended");
        assert_eq!(views.asked(), ["see out 1 1"], "the view of a client that has not ended was given up");

        let removed = w.runner.remove(w.task, Actor::User, None).await.unwrap();
        assert_eq!(word(&removed), (State::Succeeded, "removed"), "{removed:?}");
        assert!(removed.text.contains("has not ended"), "{}", removed.text);
        assert!(w.one::<Option<String>>("SELECT ended_at FROM runs WHERE id = 1").await.is_some());
        assert_eq!((w.attached().await, w.ops().await[1].as_str()), (1, "attach user running "), "something was written down for a client that has not ended");
        // When that client ends at last, its end is written down as any other, for the run that is over.
        w.client_was_ended().await;
        assert_eq!((w.attached().await, w.ops().await[1].as_str()), (0, "attach user unknown outcome_unknown"));
    }

    /// Finding 324fcf0b. Seeing a view's client out takes its time, and the
    /// session can be set going meanwhile: a line typed into the view just
    /// before it ends wakes a session that sleeps. So what the list showed
    /// before the view was ended decides nothing. Here the session had no
    /// process when the stop began, and runs when its view has ended: it is
    /// told to stop, and the answer is not the one for a session that had
    /// nothing to stop. The same for a removal of a session that was not
    /// listed and is listed when its view has ended: it is removed, and its
    /// run is not written off as already gone.
    #[tokio::test]
    async fn a_stop_and_a_removal_look_at_the_list_again_once_the_view_has_ended() {
        let w = started().await;
        w.show(SESSIONS[0], Shown::NoProcess);
        let views = w.views(Seen::Ended { left_by_itself: true });
        assert!(w.open(w.task).await.0.is_ok());
        w.fake.calls.lock().unwrap().clear();
        *views.meanwhile.lock().unwrap() = Some(Box::new({
            let (fake, at) = (w.fake.clone(), w.checkout().join(".claude/worktrees/a-task"));
            move || fake.show(SESSIONS[0], None, Shown::Working, &at)
        }));
        let stopped = w.runner.stop(w.task, Actor::User).await.unwrap();
        assert_eq!(word(&stopped), (State::Succeeded, "stopped"), "a session that was set going while its view was ended was not stopped: {stopped:?}");
        assert_eq!(w.fake.commands(), ["stop 2db186c2"]);

        let w = started().await;
        let views = w.views(Seen::Ended { left_by_itself: true });
        assert!(w.open(w.task).await.0.is_ok());
        w.show(SESSIONS[0], Shown::Absent);
        w.fake.calls.lock().unwrap().clear();
        *views.meanwhile.lock().unwrap() = Some(Box::new({
            let (fake, at) = (w.fake.clone(), w.checkout().join(".claude/worktrees/a-task"));
            move || fake.show(SESSIONS[0], None, Shown::Working, &at)
        }));
        let removed = w.runner.remove(w.task, Actor::User, None).await.unwrap();
        assert_eq!(word(&removed), (State::Succeeded, "removed"), "a session that is listed again was written off as gone: {removed:?}");
        assert_eq!(w.fake.commands(), ["remove 2db186c2 -"]);
        assert!(w.one::<Option<String>>("SELECT ended_at FROM runs WHERE id = 1").await.is_some());
    }

    /// The second look can also say that nothing may be done. Here another
    /// session whose id begins like the run's is listed by the time the view
    /// has ended: which of the two a short id means cannot be told any more.
    /// The stop and the removal are refused then, and the session is told
    /// nothing. Its view has ended by that time, and a stop's hold is on.
    #[tokio::test]
    async fn a_stop_and_a_removal_are_refused_by_what_the_second_look_shows() {
        for removal in [false, true] {
            let w = started().await;
            let views = w.views(Seen::Ended { left_by_itself: true });
            assert!(w.open(w.task).await.0.is_ok());
            w.fake.calls.lock().unwrap().clear();
            *views.meanwhile.lock().unwrap() = Some(Box::new({
                let (fake, at) = (w.fake.clone(), w.path("user"));
                move || fake.show("2db186c2-0000-4000-8000-000000000000", None, Shown::Working, &at)
            }));
            let report = if removal { w.runner.remove(w.task, Actor::User, None).await.unwrap() } else { w.runner.stop(w.task, Actor::User).await.unwrap() };
            assert_eq!(word(&report), (State::Failed, "not_the_runs_own"), "{removal}: {report:?}");
            assert_eq!(w.fake.commands(), [] as [String; 0], "{removal}: a session that could not be told apart was told something");
            assert_eq!((views.asked(), w.attached().await, w.hold().await), (vec!["see out 1 1".to_string(), "give up 1 1".to_string()], 0, i64::from(!removal)), "{removal}");
            assert_eq!(w.one::<Option<String>>("SELECT ended_at FROM runs WHERE id = 1").await, None, "{removal}");
        }
    }

    /// A stop that cannot be made anyway, and a removal of a session whose
    /// short id is not the run's own beyond doubt, leave the task's view as
    /// it is: nobody is asked to end it. (A stop still puts its hold on.)
    #[tokio::test]
    async fn a_stop_or_a_removal_that_cannot_be_made_leaves_the_view_as_it_is() {
        // The session is no longer listed: there is nothing to stop.
        let w = started().await;
        let views = w.views(Seen::Ended { left_by_itself: true });
        assert!(w.open(w.task).await.0.is_ok());
        w.show(SESSIONS[0], Shown::Absent);
        assert_eq!(word(&w.runner.stop(w.task, Actor::User).await.unwrap()), (State::Failed, "session_gone"));
        assert_eq!((views.asked(), w.hold().await, w.attached().await), (vec![], 1, 1), "the view of a session that could not be stopped was ended");
        // The list cannot be read.
        let w = started().await;
        let views = w.views(Seen::Ended { left_by_itself: true });
        assert!(w.open(w.task).await.0.is_ok());
        w.fake.unreadable.store(true, Ordering::SeqCst);
        assert_eq!(word(&w.runner.stop(w.task, Actor::User).await.unwrap()), (State::Failed, "registry_unreadable"));
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Failed, "registry_unreadable"));
        assert_eq!((views.asked(), w.attached().await), (vec![], 1), "the view of a session that could not be told apart was ended");
        // Another session's id begins like the run's: which one a short id means cannot be told.
        let w = started().await;
        let views = w.views(Seen::Ended { left_by_itself: true });
        assert!(w.open(w.task).await.0.is_ok());
        w.fake.show("2db186c2-0000-4000-8000-000000000000", None, Shown::Working, &w.path("user"));
        assert_eq!(word(&w.runner.stop(w.task, Actor::User).await.unwrap()), (State::Failed, "not_the_runs_own"));
        assert_eq!(word(&w.runner.remove(w.task, Actor::User, None).await.unwrap()), (State::Failed, "not_the_runs_own"));
        assert_eq!((views.asked(), w.attached().await), (vec![], 1));
        assert_eq!(w.fake.commands(), [] as [String; 0]);
    }

    /// Finding 4ad4b7fa. Whoever asked for the stop goes away while the
    /// view is being ended. What was put on record first stands: the hold,
    /// and the stop as under way. Nothing is sent to the session until the
    /// user has said what is to become of that stop.
    #[tokio::test]
    async fn a_stop_that_is_cut_short_while_its_view_is_ended_keeps_messages_back() {
        let w = started().await;
        let views = w.views(Seen::Ended { left_by_itself: true });
        assert!(w.open(w.task).await.0.is_ok());
        w.queue.enqueue(1, "Also update the README.", Sender::User).await.unwrap();
        *views.gate.lock().unwrap() = Some(Arc::new(tokio::sync::Semaphore::new(0)));
        let cut = tokio::time::timeout(Duration::from_millis(300), w.runner.stop(w.task, Actor::User)).await;
        assert!(cut.is_err(), "the stop answered");
        assert_eq!((w.hold().await, w.attached().await, w.ops().await.last().unwrap().as_str()), (1, 1, "stop user running "));
        assert!(!w.a_turn_end_is_given().await);
        // The app is started again: no view is open any more. The stop is not known, and the hold is still on.
        let again = w.restarted(Duration::ZERO);
        w.queue.clear_attached().await.unwrap();
        again.reconcile().await.unwrap();
        assert!(!w.a_turn_end_is_given().await, "a message went out after a stop that was cut short");
        assert_eq!(word(&again.pump(w.task).await.unwrap()), (State::Nothing, "operation_unsettled"));
        assert_eq!(w.hold().await, 1);
    }

    #[test]
    fn a_runs_name_is_one_claude_code_takes_whatever_the_project_is_called() {
        for (project, stem) in [("pilot", "bhq-pilot-t12-r3-"), ("My_App.Name", "bhq-my-app-name-t12-r3-"), ("--x--", "bhq-x-t12-r3-"), ("ÅÄÖ", "bhq-p-t12-r3-")] {
            let name = name_for(project, 12, 3);
            assert!(name.starts_with(stem) && name.len() == stem.len() + 4, "{project}: {name}");
            assert!(name.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-')), "{name}");
        }
        assert!(name_for(&"x".repeat(300), 1, 1).len() <= 100);
        assert_ne!(name_for("pilot", 1, 1), name_for("pilot", 1, 1), "two runs got one name");
    }

    // ------------------------------------------------------------------
    // Starts that wait for room (`deferred.rs`).
    // ------------------------------------------------------------------

    use crate::native::deferred::{self as waiting, Cancelled, Tried};
    use crate::native::tasks::AtLaunch;

    /// A brief as a task's file gives it.
    async fn brief(_task: i64) -> Result<AtLaunch> {
        Ok(AtLaunch::Brief("The brief, as its file has it now.".to_string()))
    }

    impl World {
        /// A world whose project runs one task at a time, with the first
        /// task's session at work in a worktree of its own: no room.
        async fn full() -> Self {
            let w = World::new().await;
            sqlx::query("UPDATE projects_native SET max_running = 1").execute(w.db.pool()).await.unwrap();
            assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
            w.show(SESSIONS[0], Shown::Working);
            w
        }

        /// The first task's session stops: there is room.
        fn room(&self) {
            self.show(SESSIONS[0], Shown::NoProcess);
        }

        /// A start of `task` that may wait.
        async fn start_waiting(&self, task: i64, by: Actor) -> Report {
            self.runner.start_when(task, "brief", by, Default::default(), None, WhenBusy::Wait).await.unwrap()
        }

        /// Every start request: `id state outcome-code`.
        async fn requests(&self) -> Vec<String> {
            let rows: Vec<(i64, String, Option<String>)> = sqlx::query_as("SELECT id, state, outcome FROM start_requests ORDER BY id").fetch_all(self.db.pool()).await.unwrap();
            rows.into_iter().map(|(id, state, outcome)| format!("{id} {state} {}", outcome.unwrap_or_else(|| "-".into()))).collect()
        }

        /// Every request's next look is due now.
        async fn due_now(&self) {
            sqlx::query("UPDATE start_requests SET next_check_at = '2000-01-01T00:00:00.000Z' WHERE state = 'pending'").execute(self.db.pool()).await.unwrap();
        }

        fn launches(&self) -> usize {
            self.fake.commands().iter().filter(|call| call.starts_with("launch ")).count()
        }

        /// A runner as an app that was restarted has it, with git kept apart
        /// from the user's configuration as the first one had it.
        fn reborn(&self) -> Arc<Runner> {
            let env = [("PATH", std::env::var("PATH").unwrap()), ("HOME", self.path("home").display().to_string()), ("GIT_CONFIG_GLOBAL", "/dev/null".to_string()), ("GIT_CONFIG_NOSYSTEM", "1".to_string())]
                .into_iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v)));
            let places = Places { native_dir: self.path("data/native"), exe: PathBuf::from("/Applications/bot-hq"), socket: self.path("data/native/hook.sock") };
            let waits = Waits { stopped: Duration::from_millis(300), listed: Duration::from_millis(300), poll: Duration::from_millis(10), settle: Duration::ZERO, placed: Duration::ZERO, settle_again: Duration::ZERO };
            Arc::new(Runner::new(self.db.clone(), self.fake.clone(), Checkouts::with_env(env), self.queue.clone(), places).with_waits(waits))
        }
    }

    /// What a round of the server is asked, over the runner alone.
    struct Bare(Arc<Runner>);

    impl waiting::Serve for Bare {
        fn try_one(&self, request: i64) -> BoxFuture<'_, Result<Tried>> {
            Box::pin(async move { self.0.try_waiting(request, brief).await })
        }
        fn changed(&self, _: &str) {}
    }

    /// A start that may wait, and finds the project full or its checkout
    /// taken, waits as a request written down with its refusal, its asker
    /// and its settings; nothing is launched for it. A start that may not
    /// wait is refused as before and leaves no request.
    #[tokio::test]
    async fn a_start_that_may_wait_and_finds_no_room_waits_and_launches_nothing() {
        use crate::native::claude_cli::TaskSelection;
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        let refused = w.runner.start(second, "brief", Actor::User).await.unwrap();
        assert_eq!(word(&refused), (State::Failed, "at_capacity"));
        assert!(w.requests().await.is_empty(), "a refusal that may not wait became a request");

        let selection = TaskSelection { model: Some("opus".into()), effort: Some("high".into()), model_id: None };
        let waits = w.runner.start_when(second, "brief", Actor::Driver, selection.clone(), None, WhenBusy::Wait).await.unwrap();
        assert_eq!(word(&waits), (State::Waiting, "waiting_for_room"), "{waits:?}");
        assert!(waits.text.contains("start request 1") && waits.text.contains("Nothing was launched"), "{}", waits.text);
        assert_eq!(w.launches(), 1);
        assert_eq!(w.ops().await, ["start user succeeded started", "start user failed at_capacity", "start driver failed at_capacity"]);
        let row: (String, String, String, i64, String, String) =
            sqlx::query_as("SELECT project, requested_by, selection, request_op, state, waits_because FROM start_requests").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(row, ("pilot".into(), "driver".into(), json!(selection).to_string(), waits.op.unwrap(), "pending".into(), "at_capacity".into()));
        // Asked again: the one request stands, and nothing new is written.
        let again = w.start_waiting(second, Actor::User).await;
        assert_eq!(word(&again), (State::Waiting, "already_waiting"));
        assert_eq!((w.requests().await, w.ops().await.len()), (vec!["1 pending -".to_string()], 3));

        // The checkout taken by another task's session is room too.
        let w = World::new().await;
        let second = w.new_task(2, "agreed").await;
        assert_eq!(word(&w.runner.start(w.task, "brief", Actor::User).await.unwrap()), (State::Succeeded, "started"));
        let waits = w.start_waiting(second, Actor::User).await;
        assert_eq!(word(&waits), (State::Waiting, "waiting_for_room"));
        assert_eq!(w.one::<String>("SELECT waits_because FROM start_requests").await, "checkout_in_use");
    }

    /// Only a lack of room makes a start wait. A task that is not agreed,
    /// has a problem or a run, or a list that cannot be read, refuses as
    /// ever, with no request. Operations that failed for room before, and
    /// tasks that are merely agreed, are never taken up by themselves.
    #[tokio::test]
    async fn nothing_but_a_new_start_that_finds_no_room_ever_waits() {
        let w = World::full().await;
        let idea = w.new_task(2, "idea").await;
        assert_eq!(word(&w.start_waiting(idea, Actor::User).await), (State::Failed, "not_agreed"));
        let troubled = w.new_task(3, "agreed").await;
        sqlx::query("UPDATE tasks SET problem = 'its file is gone' WHERE id = ?").bind(troubled).execute(w.db.pool()).await.unwrap();
        assert_eq!(word(&w.start_waiting(troubled, Actor::User).await), (State::Failed, "task_problem"));
        assert_eq!(word(&w.start_waiting(w.task, Actor::User).await), (State::Failed, "already_started"));
        let unread = w.new_task(4, "agreed").await;
        w.fake.unreadable.store(true, Ordering::SeqCst);
        assert_eq!(word(&w.start_waiting(unread, Actor::User).await), (State::Failed, "registry_unreadable"));
        w.fake.unreadable.store(false, Ordering::SeqCst);
        // An earlier start that was refused for room, and an agreed task nobody started.
        assert_eq!(word(&w.runner.start(unread, "brief", Actor::User).await.unwrap()), (State::Failed, "at_capacity"));
        w.new_task(5, "agreed").await;
        assert!(w.requests().await.is_empty());
        // Room, and a round of the server: nothing is started that was not asked to wait.
        w.room();
        assert_eq!(waiting::round(&w.db, &Bare(w.runner.clone())).await.unwrap(), 0);
        assert_eq!((w.launches(), w.requests().await.len()), (1, 0));
    }

    /// Once there is room the request is tried again inside the task's turn
    /// and the project's, claimed with its start operation in one change,
    /// and launched once, as its asker, with the settings it asked for.
    #[tokio::test]
    async fn a_waiting_start_is_claimed_then_launched_once_there_is_room() {
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        assert_eq!(word(&w.start_waiting(second, Actor::Driver).await), (State::Waiting, "waiting_for_room"));
        // No room yet: it waits on, paced, and nothing is claimed.
        let tried = w.runner.try_waiting(1, brief).await.unwrap();
        assert_eq!(tried, Tried::Waits { code: "at_capacity".into(), faulted: false });
        let (checks, next): (i64, String) = sqlx::query_as("SELECT checks, next_check_at FROM start_requests").fetch_one(w.db.pool()).await.unwrap();
        assert!(checks == 1 && next > now(), "{checks} {next}");
        assert!(waiting::due(&w.db).await.unwrap().is_empty(), "a request that was just looked at is due again at once");

        w.room();
        let Tried::Launched(report) = w.runner.try_waiting(1, brief).await.unwrap() else { panic!("not launched") };
        assert_eq!(word(&report), (State::Succeeded, "started"), "{report:?}");
        assert_eq!(w.launches(), 2);
        let launch = w.fake.commands().into_iter().filter(|call| call.starts_with("launch ")).last().unwrap();
        assert!(launch.ends_with(": The brief, as its file has it now."), "{launch}");
        // When the launch was made, the claim and its operation were written down.
        let seen = w.fake.seen.lock().unwrap().last().cloned().unwrap();
        assert_eq!(seen.0.last().map(String::as_str), Some("start running"));
        let (state, op, by): (String, i64, String) = sqlx::query_as("SELECT r.state, r.claim_op, o.requested_by FROM start_requests r JOIN ops o ON o.id = r.claim_op").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!((state.as_str(), Some(op), by.as_str()), ("claimed", report.op, "driver"));
        let payload: String = w.one(&format!("SELECT payload FROM ops WHERE id = {op}")).await;
        assert_eq!(serde_json::from_str::<Value>(&payload).unwrap()["request"], json!(1));
        // The claim follows its operation: started.
        waiting::follow_claims(&w.db).await.unwrap();
        assert_eq!(w.requests().await, ["1 settled started"]);
        let status: (String, String) = sqlx::query_as("SELECT status, status_by FROM tasks WHERE id = ?").bind(second).fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(status, ("running".into(), "driver".into()));
        // A claim is spent once.
        assert_eq!(w.runner.try_waiting(1, brief).await.unwrap(), Tried::Nothing);
        assert_eq!(w.launches(), 2);
    }

    /// The settings a start asked for are what its claim launches with, and
    /// what its run's page reads back. (The stand-in has no selected
    /// launcher: a launch with settings is turned away by it, which shows
    /// that they were passed on.)
    #[tokio::test]
    async fn a_waiting_start_keeps_the_settings_it_asked_for() {
        use crate::native::board::{detail, RequestedView};
        use crate::native::claude_cli::TaskSelection;
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        let selection = TaskSelection { model: Some("opus".into()), effort: Some("low".into()), model_id: None };
        assert_eq!(w.runner.start_when(second, "brief", Actor::User, selection, None, WhenBusy::Wait).await.unwrap().state, State::Waiting);
        w.room();
        let Tried::Launched(report) = w.runner.try_waiting(1, brief).await.unwrap() else { panic!("not launched") };
        assert_eq!(report.code, "not_started", "{report:?}");
        let page = detail(&w.db, second).await.unwrap().unwrap();
        assert_eq!(page.runs[0].requested, Some(RequestedView { model: Some("opus".into()), effort: Some("low".into()) }));
        waiting::follow_claims(&w.db).await.unwrap();
        assert_eq!(w.requests().await, ["1 settled not_started"]);
        assert_eq!(page.start_requests[0].model.as_deref(), Some("opus"));
    }

    /// Two tries at one request, at once: one claim, one launch. Two
    /// requests in a project: the older first, and a newer one is never
    /// claimed past it, nor a new start that may wait past them both.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn competing_tries_claim_a_request_once_and_the_oldest_goes_first() {
        let w = World::full().await;
        let (second, third, fourth) = (w.new_task(2, "agreed").await, w.new_task(3, "agreed").await, w.new_task(4, "agreed").await);
        assert_eq!(word(&w.start_waiting(second, Actor::User).await), (State::Waiting, "waiting_for_room"));
        assert_eq!(word(&w.start_waiting(third, Actor::User).await), (State::Waiting, "waiting_for_room"));
        assert_eq!(w.one::<String>("SELECT waits_because FROM start_requests WHERE id = 2").await, "queued_behind");
        w.room();
        // The newer is not first: left alone.
        assert_eq!(w.runner.try_waiting(2, brief).await.unwrap(), Tried::Nothing);
        // Room for one, and a start that may wait comes along: it goes behind the two.
        assert_eq!(word(&w.start_waiting(fourth, Actor::User).await), (State::Waiting, "waiting_for_room"));
        assert_eq!(w.one::<String>("SELECT waits_because FROM start_requests WHERE id = 3").await, "queued_behind");
        assert_eq!(w.launches(), 1);

        let (a, b) = (w.runner.clone(), w.runner.clone());
        let (one, two) = tokio::join!(tokio::spawn(async move { a.try_waiting(1, brief).await.unwrap() }), tokio::spawn(async move { b.try_waiting(1, brief).await.unwrap() }));
        let (one, two) = (one.unwrap(), two.unwrap());
        assert!(matches!((&one, &two), (Tried::Launched(_), Tried::Nothing) | (Tried::Nothing, Tried::Launched(_))), "{one:?} {two:?}");
        assert_eq!(w.launches(), 2);
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM ops WHERE kind = 'start' AND payload LIKE '%\"request\":1%'").await, 1);
        // The next is first now, and finds the project full again.
        w.due_now().await;
        assert_eq!(waiting::due(&w.db).await.unwrap(), [2]);
        w.fake.show(SESSIONS[1], None, Shown::Working, &w.checkout().join(".claude/worktrees/b-task"));
        assert_eq!(w.runner.try_waiting(2, brief).await.unwrap(), Tried::Waits { code: "at_capacity".into(), faulted: false });
        assert_eq!(w.requests().await[1..], ["2 pending -".to_string(), "3 pending -".to_string()]);
    }

    /// Rounds of the server, side by side: a waiting request is launched by
    /// the round that finds room, and never by a second round.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn rounds_at_once_launch_a_waiting_start_once() {
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        w.room();
        w.due_now().await;
        let serve = Arc::new(Bare(w.runner.clone()));
        let rounds: Vec<_> = (0..4).map(|_| {
            let (db, serve) = (w.db.clone(), serve.clone());
            tokio::spawn(async move { waiting::round(&db, serve.as_ref()).await.unwrap() })
        }).collect();
        for round in rounds {
            round.await.unwrap();
        }
        assert_eq!(w.launches(), 2);
        assert_eq!(w.requests().await, ["1 settled started"]);
    }

    /// A cancel and a claim: whichever lands first is the one. A request
    /// that was cancelled is never launched; one that was claimed is not
    /// cancelled, and its launch goes on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_cancel_and_a_claim_never_both_land() {
        // Cancelled while it waits.
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::Driver).await;
        assert_eq!(waiting::cancel(&w.db, "other", 1, Actor::User).await.unwrap(), Cancelled::NotFound, "a request of another project was found");
        assert_eq!(waiting::cancel(&w.db, "pilot", 1, Actor::User).await.unwrap(), Cancelled::Done);
        assert_eq!(waiting::cancel(&w.db, "pilot", 1, Actor::User).await.unwrap(), Cancelled::NotWaiting("cancelled".into()));
        w.room();
        assert_eq!(w.runner.try_waiting(1, brief).await.unwrap(), Tried::Nothing);
        assert_eq!((w.launches(), w.requests().await), (1, vec!["1 cancelled -".to_string()]));
        // The run, the worktree and the first task's session are as they were.
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM runs").await, 1);

        // Cancelled while its try reads the list, inside the task's turn: the claim finds it gone.
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        w.room();
        let before = w.list_reads();
        let gate = w.hold_the_list_after(0);
        let runner = w.runner.clone();
        let trying = tokio::spawn(async move { runner.try_waiting(1, brief).await.unwrap() });
        w.reading_the_list(before + 1).await;
        assert_eq!(waiting::cancel(&w.db, "pilot", 1, Actor::User).await.unwrap(), Cancelled::Done);
        gate.add_permits(100);
        assert_eq!(trying.await.unwrap(), Tried::Nothing);
        assert_eq!((w.launches(), w.ops().await.len()), (1, 2), "a cancelled request was claimed");

        // Claimed first: the cancel is too late, and the launch goes on.
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::Driver).await;
        w.room();
        let (reached, go_on) = (Arc::new(tokio::sync::Semaphore::new(0)), Arc::new(tokio::sync::Semaphore::new(0)));
        *w.runner.after_the_claim.lock().unwrap() = Some((reached.clone(), go_on.clone()));
        let runner = w.runner.clone();
        let trying = tokio::spawn(async move { runner.try_waiting(1, brief).await.unwrap() });
        reached.acquire().await.unwrap().forget();
        assert_eq!(waiting::cancel(&w.db, "pilot", 1, Actor::Driver).await.unwrap(), Cancelled::NotWaiting("claimed".into()));
        go_on.add_permits(1);
        assert!(matches!(trying.await.unwrap(), Tried::Launched(ref report) if report.code == "started"));
        waiting::follow_claims(&w.db).await.unwrap();
        assert_eq!((w.launches(), w.requests().await), (2, vec!["1 settled started".to_string()]));
    }

    /// The Driver withdraws only what it asked for; the user cancels any.
    #[tokio::test]
    async fn the_driver_cancels_only_its_own_requests() {
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        assert_eq!(waiting::cancel(&w.db, "pilot", 1, Actor::Driver).await.unwrap(), Cancelled::NotTheDrivers);
        assert_eq!(w.requests().await, ["1 pending -"]);
        assert_eq!(waiting::cancel(&w.db, "pilot", 1, Actor::User).await.unwrap(), Cancelled::Done);
        assert_eq!(w.one::<String>("SELECT cancelled_by FROM start_requests").await, "user");
    }

    /// A controller cancels the user's request too, and that is written
    /// down as a Driver's.
    #[tokio::test]
    async fn a_controller_cancels_anybodys_request() {
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        assert_eq!(waiting::cancel(&w.db, "pilot", 1, Actor::Controller).await.unwrap(), Cancelled::Done);
        assert_eq!(w.one::<String>("SELECT cancelled_by FROM start_requests").await, "driver");
    }

    /// A request whose task, run, hold, project or checkout changed while it
    /// waited is settled without a claim when its turn comes: nothing is
    /// launched, nothing is written for a start, and why is kept.
    #[tokio::test]
    async fn a_request_that_went_stale_is_settled_and_launches_nothing() {
        let changes: [(&str, &str); 9] = [
            ("UPDATE tasks SET status = 'dropped' WHERE number = 2", "not_agreed"),
            ("UPDATE tasks SET status = 'idea' WHERE number = 2", "not_agreed"),
            ("UPDATE tasks SET hold = 1 WHERE number = 2", "on_hold"),
            ("UPDATE tasks SET problem = 'its file is gone' WHERE number = 2", "task_problem"),
            ("UPDATE projects_native SET checkout_path = '/somewhere/else'", "checkout_changed"),
            ("UPDATE tasks SET project = 'other' WHERE number = 2", "project_changed"),
            ("INSERT INTO runs (task_id, name_tag, started_at) SELECT id, 'bhq-pilot-t2-r9-0000', 'now' FROM tasks WHERE number = 2", "already_started"),
            ("DELETE FROM tasks WHERE number = 2", "no_task"),
            ("UPDATE start_requests SET selection = 'not json'", "selection_unreadable"),
        ];
        for (change, code) in changes {
            let w = World::full().await;
            let second = w.new_task(2, "agreed").await;
            w.start_waiting(second, Actor::User).await;
            let ops = w.ops().await.len();
            sqlx::query(change).execute(w.db.pool()).await.unwrap();
            w.room();
            let tried = w.runner.try_waiting(1, brief).await.unwrap();
            let outcome = if code == "already_started" { "superseded" } else { "stale" };
            assert_eq!(tried, Tried::Settled { outcome, code: code.into() }, "{change}");
            assert_eq!((w.launches(), w.ops().await.len()), (1, ops), "{change}");
            let text: String = w.one("SELECT outcome_text FROM start_requests").await;
            assert!(text.starts_with(&format!("{code}: ")), "{change}: {text}");
            assert_eq!(w.requests().await, [format!("1 settled {outcome}")], "{change}");
        }
        // A brief that cannot be launched from is stale too; files that cannot be read are a fault.
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        w.room();
        let unread = w.runner.try_waiting(1, |_| async { Ok(AtLaunch::Refused("task_files_unread", "a file cannot be read".into())) }).await.unwrap();
        assert_eq!(unread, Tried::Waits { code: "task_files_unread".into(), faulted: true });
        let none = w.runner.try_waiting(1, |_| async { Ok(AtLaunch::Refused("no_brief", "nothing under ## Brief".into())) }).await.unwrap();
        assert_eq!(none, Tried::Settled { outcome: "stale", code: "no_brief".into() });
        assert_eq!(w.launches(), 1);
    }

    /// A launch whose outcome is not known is never made again: its request
    /// is uncertain, follows its operation, and is settled by the session's
    /// name in the list or by the user's word.
    #[tokio::test]
    async fn a_claim_whose_launch_is_not_known_is_never_repeated() {
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        w.room();
        w.fake.launches.lock().unwrap().push_back(Launch::IsLostAndNothingRuns);
        let Tried::Launched(report) = w.runner.try_waiting(1, brief).await.unwrap() else { panic!("not launched") };
        assert_eq!(word(&report), (State::Unknown, "outcome_unknown"));
        waiting::follow_claims(&w.db).await.unwrap();
        assert_eq!(w.requests().await, ["1 uncertain -"]);
        // Rounds and tries change nothing of it.
        w.due_now().await;
        for _ in 0..3 {
            waiting::round(&w.db, &Bare(w.runner.clone())).await.unwrap();
            assert_eq!(w.runner.try_waiting(1, brief).await.unwrap(), Tried::Nothing);
        }
        assert_eq!(w.launches(), 2);
        // A cancel does not undo it.
        assert_eq!(waiting::cancel(&w.db, "pilot", 1, Actor::User).await.unwrap(), Cancelled::NotWaiting("uncertain".into()));
        // The user gives it up: settled, not started; still nothing launched again.
        assert_eq!(w.runner.release(second, Actor::User).await.unwrap().code, "released");
        waiting::follow_claims(&w.db).await.unwrap();
        assert_eq!(w.requests().await, ["1 settled not_started"]);
        waiting::round(&w.db, &Bare(w.runner.clone())).await.unwrap();
        assert_eq!(w.launches(), 2);

        // Its session turns up by its name: the start is found, and the request settled as started.
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        w.room();
        w.fake.launches.lock().unwrap().push_back(Launch::IsLostAndNothingRuns);
        w.runner.try_waiting(1, brief).await.unwrap();
        let name: String = w.one("SELECT name_tag FROM runs WHERE task_id = 2").await;
        w.fake.show(SESSIONS[2], Some(&name), Shown::Working, &w.checkout().join(".claude/worktrees").join(&name));
        assert_eq!(w.runner.look_again(second).await.unwrap().map(|report| report.code), Some("started"));
        waiting::follow_claims(&w.db).await.unwrap();
        assert_eq!(w.requests().await, ["1 settled started"]);
        assert_eq!(w.launches(), 2);
    }

    /// What survives a restart of the app: a request that was not claimed
    /// waits on, and is launched once by the new app; one whose claim was
    /// written down and whose launch never left is settled as not started
    /// and never launched; one whose launch may have left is uncertain until
    /// its session's name settles it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn waiting_starts_survive_a_restart_on_either_side_of_their_claim_and_launch() {
        // Before the claim: it is on file, and the new app launches it once.
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::Driver).await;
        let reopened = NativeDb::open(&NativeDb::file_under(&w.path("data"))).await.unwrap();
        let (state, by): (String, String) = sqlx::query_as("SELECT state, requested_by FROM start_requests").fetch_one(reopened.pool()).await.unwrap();
        assert_eq!((state.as_str(), by.as_str()), ("pending", "driver"));
        w.room();
        let after = w.reborn();
        after.reconcile().await.unwrap();
        assert!(matches!(after.try_waiting(1, brief).await.unwrap(), Tried::Launched(ref report) if report.code == "started"));
        waiting::follow_claims(&w.db).await.unwrap();
        assert_eq!((w.launches(), w.requests().await), (2, vec!["1 settled started".to_string()]));

        // After the claim, before the launch: the app goes away at that moment.
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        w.room();
        let (reached, go_on) = (Arc::new(tokio::sync::Semaphore::new(0)), Arc::new(tokio::sync::Semaphore::new(0)));
        *w.runner.after_the_claim.lock().unwrap() = Some((reached.clone(), go_on));
        let runner = w.runner.clone();
        let cut = tokio::spawn(async move { runner.try_waiting(1, brief).await });
        reached.acquire().await.unwrap().forget();
        cut.abort();
        let _ = cut.await;
        assert_eq!(w.requests().await, ["1 claimed -"]);
        let after = w.reborn();
        after.reconcile().await.unwrap();
        waiting::follow_claims(&w.db).await.unwrap();
        assert_eq!(w.requests().await, ["1 settled not_started"]);
        waiting::round(&w.db, &Bare(after.clone())).await.unwrap();
        assert_eq!(after.try_waiting(1, brief).await.unwrap(), Tried::Nothing);
        assert_eq!(w.launches(), 1, "a claim that never launched was launched after the restart");

        // After the launch left, before its answer: uncertain, and never launched again.
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        w.room();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.fake.gate.lock().unwrap() = Some(gate.clone());
        let runner = w.runner.clone();
        let cut = tokio::spawn(async move { runner.try_waiting(1, brief).await });
        let limit = Instant::now() + Duration::from_secs(10);
        while w.launches() < 2 {
            assert!(Instant::now() < limit, "the launch was never made");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        cut.abort();
        let _ = cut.await;
        *w.fake.gate.lock().unwrap() = None;
        let after = w.reborn();
        after.reconcile().await.unwrap();
        waiting::follow_claims(&w.db).await.unwrap();
        assert_eq!(w.requests().await, ["1 uncertain -"]);
        w.due_now().await;
        waiting::round(&w.db, &Bare(after.clone())).await.unwrap();
        assert_eq!(w.launches(), 2);
        // The launch had been handed on: its session shows under its name.
        let name: String = w.one("SELECT name_tag FROM runs WHERE task_id = 2").await;
        w.fake.show(SESSIONS[2], Some(&name), Shown::Working, &w.checkout().join(".claude/worktrees").join(&name));
        after.reconcile().await.unwrap();
        waiting::follow_claims(&w.db).await.unwrap();
        assert_eq!((w.launches(), w.requests().await), (2, vec!["1 settled started".to_string()]));
    }

    /// What is bounded is how often a request is looked at, never how long
    /// it waits. Looks are paced, up to the longest pause; any number of
    /// looks that cannot be made leaves it pending, its reason on view and
    /// its pause no longer than the longest; and a request older than any
    /// downtime is launched once there is room.
    #[tokio::test]
    async fn waiting_is_paced_and_never_abandoned() {
        assert_eq!((waiting::pause_after(0), waiting::pause_after(1), waiting::pause_after(2)), (waiting::FIRST_PAUSE, waiting::FIRST_PAUSE * 2, waiting::FIRST_PAUSE * 4));
        assert_eq!((waiting::pause_after(6), waiting::pause_after(60), waiting::pause_after(i64::MAX)), (waiting::LONGEST_PAUSE, waiting::LONGEST_PAUSE, waiting::LONGEST_PAUSE));

        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        w.fake.unreadable.store(true, Ordering::SeqCst);
        for n in 1..=40 {
            assert_eq!(w.runner.try_waiting(1, brief).await.unwrap(), Tried::Waits { code: "registry_unreadable".into(), faulted: true }, "{n}");
        }
        let (state, because, faults, checks, next): (String, String, i64, i64, String) =
            sqlx::query_as("SELECT state, waits_because, faults, checks, next_check_at FROM start_requests").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!((state.as_str(), because.as_str(), faults, checks), ("pending", "registry_unreadable", 40, 40));
        assert!(next <= deferred::at(waiting::LONGEST_PAUSE + Duration::from_secs(1)), "the pause grew past the longest: {next}");
        // Many rounds in a row while the list cannot be read: the request is looked at only when due.
        let reads = w.list_reads();
        for _ in 0..10 {
            waiting::round(&w.db, &Bare(w.runner.clone())).await.unwrap();
        }
        assert_eq!(w.list_reads(), reads, "a request that is not due was looked at");
        // A look that was made clears the count; the room comes, and it is launched.
        w.fake.unreadable.store(false, Ordering::SeqCst);
        assert_eq!(w.runner.try_waiting(1, brief).await.unwrap(), Tried::Waits { code: "at_capacity".into(), faulted: false });
        assert_eq!(w.one::<i64>("SELECT faults FROM start_requests").await, 0);
        w.room();
        assert!(matches!(w.runner.try_waiting(1, brief).await.unwrap(), Tried::Launched(ref report) if report.code == "started"));
        assert_eq!(w.launches(), 2);

        // Asked for days ago, with the app away for all of it: still pending, and launched once there is room.
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        sqlx::query("UPDATE start_requests SET created_at = '2020-01-01T00:00:00.000Z', next_check_at = '2020-01-01T00:00:05.000Z', checks = 900")
            .execute(w.db.pool()).await.unwrap();
        let after = w.reborn();
        after.reconcile().await.unwrap();
        assert_eq!(waiting::due(&w.db).await.unwrap(), [1]);
        assert_eq!(after.try_waiting(1, brief).await.unwrap(), Tried::Waits { code: "at_capacity".into(), faulted: false });
        assert_eq!(w.requests().await, ["1 pending -"]);
        w.room();
        assert!(matches!(after.try_waiting(1, brief).await.unwrap(), Tried::Launched(ref report) if report.code == "started"));
        assert_eq!(w.launches(), 2);

        // A nudge brings the next look forward and touches only its own project.
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        sqlx::query("INSERT INTO start_requests (project, task_id, requested_by, selection, checkout_path, state, next_check_at, created_at) VALUES ('other', 99, 'user', '{}', '/n/other', 'pending', '2999-01-01T00:00:00.000Z', 'now')")
            .execute(w.db.pool()).await.unwrap();
        sqlx::query("UPDATE start_requests SET next_check_at = '2999-01-01T00:00:00.000Z'").execute(w.db.pool()).await.unwrap();
        assert!(waiting::due(&w.db).await.unwrap().is_empty());
        waiting::nudge(&w.db, "pilot").await.unwrap();
        assert_eq!(waiting::due(&w.db).await.unwrap(), [1]);
    }

    /// Projects do not wait for each other: each one's first request is due
    /// on its own, a cancel names its project, and a claim in one project
    /// is not held back by requests of another.
    #[tokio::test]
    async fn projects_keep_their_waiting_starts_to_themselves() {
        let w = World::full().await;
        // Another project's requests: older than this project's, and pending.
        sqlx::query("INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES ('other', '/u/other', '/n/other', 'x', 'now')").execute(w.db.pool()).await.unwrap();
        let theirs = sqlx::query("INSERT INTO tasks (project, number, file_path, title, status, created_at, updated_at) VALUES ('other', 1, 'tasks/001.md', 'X', 'agreed', 'now', 'now')").execute(w.db.pool()).await.unwrap().last_insert_rowid();
        sqlx::query("INSERT INTO start_requests (project, task_id, requested_by, selection, checkout_path, state, next_check_at, created_at) VALUES ('other', ?, 'user', '{}', '/n/other', 'pending', '2000-01-01T00:00:00.000Z', 'now')")
            .bind(theirs).execute(w.db.pool()).await.unwrap();
        let second = w.new_task(2, "agreed").await;
        assert_eq!(word(&w.start_waiting(second, Actor::User).await), (State::Waiting, "waiting_for_room"));
        assert_eq!(w.one::<String>("SELECT waits_because FROM start_requests WHERE id = 2").await, "at_capacity", "a request of another project put this one in line behind it");
        w.due_now().await;
        assert_eq!(waiting::due(&w.db).await.unwrap(), [1, 2]);
        assert_eq!(waiting::cancel(&w.db, "pilot", 1, Actor::User).await.unwrap(), Cancelled::NotFound);
        w.room();
        assert!(matches!(w.runner.try_waiting(2, brief).await.unwrap(), Tried::Launched(ref report) if report.code == "started"));
        assert_eq!(w.one::<String>("SELECT state FROM start_requests WHERE id = 1").await, "pending");
    }

    /// A start made otherwise while a request of the task waits supersedes
    /// that request in the change that reserves its run: the task is never
    /// given a second session from it, also once that run is over and the
    /// request would pass every other check.
    #[tokio::test]
    async fn a_start_made_otherwise_supersedes_the_tasks_waiting_request() {
        let w = World::full().await;
        let (second, third) = (w.new_task(2, "agreed").await, w.new_task(3, "agreed").await);
        w.start_waiting(second, Actor::User).await;
        w.start_waiting(third, Actor::User).await;
        w.room();
        // Task 3 is started now, past the line, by a start that does not wait.
        assert_eq!(word(&w.runner.start(third, "brief", Actor::Driver).await.unwrap()), (State::Succeeded, "started"));
        assert_eq!(w.requests().await, ["1 pending -", "2 settled superseded"]);
        let text: String = w.one("SELECT outcome_text FROM start_requests WHERE id = 2").await;
        assert!(text.starts_with("already_started: start operation"), "{text}");
        // Its session is removed, its status stays `running`, and it is not held: nothing of request 2 comes back.
        assert_eq!(w.runner.remove(third, Actor::User, None).await.unwrap().code, "removed");
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM runs WHERE task_id = 3 AND ended_at IS NULL").await, 0);
        w.fake.show(SESSIONS[1], None, Shown::NoProcess, &w.checkout().join(".claude/worktrees/c-task"));
        w.due_now().await;
        for _ in 0..3 {
            waiting::round(&w.db, &Bare(w.runner.clone())).await.unwrap();
            w.due_now().await;
        }
        let launched_for_third = w.fake.commands().iter().filter(|call| call.starts_with("launch bhq-pilot-t3-")).count();
        assert_eq!(launched_for_third, 1, "the superseded request launched task 3 again");
        assert_eq!(w.one::<String>("SELECT state FROM start_requests WHERE id = 2").await, "settled");
    }

    /// Stand-in evidence (a fake list, not a real Claude Code worker) of what
    /// holds a project's place. A session the list shows idle and done with
    /// a process (`pid`) is alive, and counts toward the limit (`others_in`).
    /// Whose task is not marked done, it keeps its place: a start that waits
    /// behind it stays pending, looked at on its pace, and nothing is stopped
    /// for it, even when its last turn end said that nothing is in flight or
    /// scheduled (`Word::AtRest`). The request's words say which session
    /// holds the place and why it was not stopped. Only the process going
    /// away (here: shown with no process, as a stop, an exit or a removal
    /// leaves it) makes room then. (A session whose task IS marked done is
    /// another matter: idle, it holds no place at all.)
    #[tokio::test]
    async fn an_idle_worker_whose_task_is_not_marked_done_keeps_its_place_and_nothing_stops_it() {
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.show(SESSIONS[0], Shown::Idle);
        w.told(Word::AtRest).await;
        assert_eq!(word(&w.start_waiting(second, Actor::User).await), (State::Waiting, "waiting_for_room"));
        for _ in 0..5 {
            w.due_now().await;
            waiting::round(&w.db, &Bare(w.runner.clone())).await.unwrap();
        }
        let (state, because, checks, said): (String, String, i64, String) = sqlx::query_as("SELECT state, waits_because, checks, wait_text FROM start_requests").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!((state.as_str(), because.as_str()), ("pending", "at_capacity"));
        assert!(checks >= 5, "{checks}");
        // Why it waits names what holds the place, and why an idle session does.
        assert!(said.contains("Holding places: task 1 (idle)") && said.contains("A task that is not marked done or dropped holds its place while its session lives, idle or not"), "{said}");
        assert!(w.fake.commands().iter().all(|call| call.starts_with("launch bhq-pilot-t1-")), "something was done to a session for a waiting start: {:?}", w.fake.commands());
        let row = w.fake.rows.lock().unwrap()[0].clone();
        assert_eq!((row["pid"].as_i64(), row["status"].as_str(), row["state"].as_str()), (Some(4242), Some("idle"), Some("done")));
        // The process goes away: the next look finds room, and the start is made.
        w.room();
        w.due_now().await;
        waiting::round(&w.db, &Bare(w.runner.clone())).await.unwrap();
        assert_eq!(w.requests().await, ["1 settled started"]);
        assert_eq!(w.launches(), 2);
    }

    /// A hold is the user's brake on what bot-hq does by itself: a start of a
    /// held task that finds no room does not wait, and says why; a start of
    /// it when there is room is as before.
    #[tokio::test]
    async fn a_held_tasks_start_does_not_wait_for_room() {
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        sqlx::query("UPDATE tasks SET hold = 1 WHERE id = ?").bind(second).execute(w.db.pool()).await.unwrap();
        let refused = w.start_waiting(second, Actor::User).await;
        assert_eq!(word(&refused), (State::Failed, "at_capacity"), "{refused:?}");
        assert!(refused.text.contains("on hold, so its start does not wait"), "{}", refused.text);
        assert!(w.requests().await.is_empty());
        w.room();
        assert_eq!(word(&w.start_waiting(second, Actor::User).await), (State::Succeeded, "started"));
    }

    /// A launch that breaks off in bot-hq after its claim (an error, not an
    /// answer) settles its operation at once from what is on record, and the
    /// request follows: it does not stay claimed until a restart, and it is
    /// not launched again.
    #[tokio::test]
    async fn a_claim_whose_launch_breaks_off_in_bot_hq_is_settled_at_once() {
        for (trigger, expect) in [
            ("CREATE TRIGGER no_run BEFORE INSERT ON runs BEGIN SELECT RAISE(ABORT, 'the run could not be written'); END", "settled not_started"),
            ("CREATE TRIGGER no_launch BEFORE UPDATE OF launch_settings_path ON runs BEGIN SELECT RAISE(ABORT, 'the launch could not be written'); END", "settled not_started"),
        ] {
            let w = World::full().await;
            let second = w.new_task(2, "agreed").await;
            w.start_waiting(second, Actor::User).await;
            w.room();
            sqlx::query(trigger).execute(w.db.pool()).await.unwrap();
            assert!(w.runner.try_waiting(1, brief).await.is_err(), "{trigger}");
            assert_eq!(w.one::<String>("SELECT state FROM ops WHERE kind = 'start' ORDER BY id DESC LIMIT 1").await, "failed", "{trigger}");
            waiting::follow_claims(&w.db).await.unwrap();
            assert_eq!(w.requests().await, [expect.replace("settled", "1 settled")], "{trigger}");
            assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM runs WHERE task_id = 2 AND ended_at IS NULL").await, 0, "{trigger}");
            assert_eq!(w.launches(), 1, "{trigger}");
            assert_eq!(w.runner.try_waiting(1, brief).await.unwrap(), Tried::Nothing);
        }
    }

    /// The claim's own statement asks everything again: a change that comes
    /// after the checks and before the claim (here: while the brief is read)
    /// lands no claim and writes no operation; the request is looked at
    /// again on its pace, and that look settles it.
    #[tokio::test]
    async fn the_claim_itself_turns_away_what_changed_after_the_checks() {
        let changes: [(&str, &str, &str); 5] = [
            ("UPDATE tasks SET hold = 1 WHERE number = 2", "stale", "on_hold"),
            ("UPDATE tasks SET status = 'done' WHERE number = 2", "stale", "not_agreed"),
            ("UPDATE tasks SET problem = 'gone' WHERE number = 2", "stale", "task_problem"),
            ("UPDATE projects_native SET checkout_path = '/somewhere/else'", "stale", "checkout_changed"),
            ("INSERT INTO runs (task_id, name_tag, started_at) SELECT id, 'bhq-pilot-t2-r9-0000', 'now' FROM tasks WHERE number = 2", "superseded", "already_started"),
        ];
        for (change, outcome, code) in changes {
            let w = World::full().await;
            let second = w.new_task(2, "agreed").await;
            w.start_waiting(second, Actor::User).await;
            w.room();
            let ops = w.ops().await.len();
            let db = w.db.clone();
            let meanwhile = move |_task: i64| {
                let db = db.clone();
                async move {
                    sqlx::query(change).execute(db.pool()).await.unwrap();
                    Ok(AtLaunch::Brief("brief".to_string()))
                }
            };
            assert_eq!(w.runner.try_waiting(1, meanwhile).await.unwrap(), Tried::Nothing, "{change}");
            assert_eq!((w.ops().await.len(), w.launches()), (ops, 1), "{change}: a claim or a launch was made");
            let (state, because): (String, String) = sqlx::query_as("SELECT state, waits_because FROM start_requests").fetch_one(w.db.pool()).await.unwrap();
            assert_eq!((state.as_str(), because.as_str()), ("pending", "rechecking"), "{change}");
            assert_eq!(w.runner.try_waiting(1, brief).await.unwrap(), Tried::Settled { outcome, code: code.into() }, "{change}");
        }
        // A cancel in the same moment: no claim either, and the request stays cancelled.
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        w.room();
        let db = w.db.clone();
        let cancelling = move |_task: i64| {
            let db = db.clone();
            async move {
                assert_eq!(waiting::cancel(&db, "pilot", 1, Actor::User).await.unwrap(), Cancelled::Done);
                Ok(AtLaunch::Brief("brief".to_string()))
            }
        };
        assert_eq!(w.runner.try_waiting(1, cancelling).await.unwrap(), Tried::Nothing);
        assert_eq!((w.requests().await, w.launches()), (vec!["1 cancelled -".to_string()], 1));
    }

    /// A launch that breaks off in bot-hq after it may have left is not known,
    /// never made again, and settled by the session's name. One whose task's
    /// word could not be written is written down as nothing at all, its
    /// session included, and is settled the same way.
    #[tokio::test]
    async fn a_launch_that_breaks_off_after_it_left_is_never_made_again() {
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        w.room();
        sqlx::query("CREATE TRIGGER no_session BEFORE UPDATE OF claude_session_id ON runs BEGIN SELECT RAISE(ABORT, 'the session could not be written'); END").execute(w.db.pool()).await.unwrap();
        assert!(w.runner.try_waiting(1, brief).await.is_err());
        assert_eq!(w.one::<String>("SELECT state FROM ops WHERE kind = 'start' ORDER BY id DESC LIMIT 1").await, "unknown");
        waiting::follow_claims(&w.db).await.unwrap();
        assert_eq!(w.requests().await, ["1 uncertain -"]);
        w.due_now().await;
        waiting::round(&w.db, &Bare(w.runner.clone())).await.unwrap();
        assert_eq!(w.launches(), 2, "a launch that may have left was made again");
        sqlx::query("DROP TRIGGER no_session").execute(w.db.pool()).await.unwrap();
        assert_eq!(w.runner.look_again(second).await.unwrap().map(|report| report.code), Some("started"));
        waiting::follow_claims(&w.db).await.unwrap();
        assert_eq!((w.requests().await, w.launches()), (vec!["1 settled started".to_string()], 2));

        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        w.room();
        sqlx::query("CREATE TRIGGER no_status BEFORE UPDATE OF status ON tasks WHEN NEW.status = 'running' BEGIN SELECT RAISE(ABORT, 'the status could not be written'); END").execute(w.db.pool()).await.unwrap();
        assert!(w.runner.try_waiting(1, brief).await.is_err());
        assert_eq!(w.one::<Option<String>>("SELECT claude_session_id FROM runs ORDER BY id DESC LIMIT 1").await, None, "the session was written down without its task's word");
        waiting::follow_claims(&w.db).await.unwrap();
        assert_eq!((w.requests().await, w.launches()), (vec!["1 uncertain -".to_string()], 2));
        sqlx::query("DROP TRIGGER no_status").execute(w.db.pool()).await.unwrap();
        assert_eq!(w.runner.look_again(second).await.unwrap().map(|report| report.code), Some("started"));
        waiting::follow_claims(&w.db).await.unwrap();
        assert_eq!((w.requests().await, w.launches()), (vec!["1 settled started".to_string()], 2));
        assert_eq!(w.one::<String>(&format!("SELECT status FROM tasks WHERE id = {second}")).await, "running");
    }

    /// A start that waits for room, or is refused, ends no view: the client
    /// left in the view of the task's last run stays as it is. Only a start
    /// that launches sees it out, just before its launch.
    #[tokio::test]
    async fn only_a_start_that_launches_ends_the_last_runs_view() {
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        sqlx::query("INSERT INTO runs (task_id, name_tag, claude_session_id, short_id, started_at, ended_at) VALUES (?, 'bhq-pilot-t2-r1-0000', 'old-session', 'old-sess', 'then', 'then')")
            .bind(second).execute(w.db.pool()).await.unwrap();
        let views = w.views(Seen::Ended { left_by_itself: true });
        let (report, left) = w.runner.start_when_viewed(second, "brief", Actor::User, Default::default(), None, WhenBusy::Wait).await.unwrap();
        assert_eq!((word(&report), left), ((State::Waiting, "waiting_for_room"), None));
        assert_eq!(w.runner.start_when_viewed(second, "brief", Actor::Driver, Default::default(), None, WhenBusy::Wait).await.unwrap().0.code, "already_waiting");
        assert!(views.asked().is_empty(), "a start that waits ended a view: {:?}", views.asked());
        waiting::cancel(&w.db, "pilot", 1, Actor::User).await.unwrap();
        w.room();
        let (report, _) = w.runner.start_when_viewed(second, "brief", Actor::User, Default::default(), None, WhenBusy::Wait).await.unwrap();
        assert_eq!(word(&report), (State::Succeeded, "started"));
        assert!(!views.asked().is_empty(), "a start that launched did not see the last run's view out");
    }

    /// A look that could not be made keeps the line's order: the request
    /// keeps its place, a newer start waits behind it (`queued_behind`) even
    /// with room, no round and no try passes it, and once its look can be
    /// made again it is the one launched.
    #[tokio::test]
    async fn a_fault_at_the_head_keeps_the_lines_order() {
        let w = World::full().await;
        let (second, third) = (w.new_task(2, "agreed").await, w.new_task(3, "agreed").await);
        w.start_waiting(second, Actor::User).await;
        w.room();
        let unread = w.runner.try_waiting(1, |_| async { anyhow::bail!("the library could not be read") }).await.unwrap();
        assert_eq!(unread, Tried::Waits { code: "brief_unread".into(), faulted: true });
        assert_eq!(word(&w.start_waiting(third, Actor::User).await), (State::Waiting, "waiting_for_room"));
        assert_eq!(w.one::<String>("SELECT waits_because FROM start_requests WHERE id = 2").await, "queued_behind");
        // The newer one is neither due nor claimable while the older waits.
        w.due_now().await;
        assert_eq!(waiting::due(&w.db).await.unwrap(), [1]);
        assert_eq!(w.runner.try_waiting(2, brief).await.unwrap(), Tried::Nothing);
        assert_eq!(w.launches(), 1);
        // Its look can be made again: the older one is launched, and the newer waits for room.
        waiting::round(&w.db, &Bare(w.runner.clone())).await.unwrap();
        assert_eq!(w.requests().await, ["1 settled started", "2 pending -"]);
        let launched: Vec<String> = w.fake.commands().into_iter().filter(|call| call.starts_with("launch ")).collect();
        assert!(launched[1].starts_with("launch bhq-pilot-t2-"), "{launched:?}");
    }

    /// A launch that panics in bot-hq after its claim is caught, and its
    /// operation is settled from what is on record: its run and launch were
    /// written down, so it may have left; it is not known, never made again.
    #[tokio::test]
    async fn a_launch_that_panics_after_its_claim_is_settled_and_never_made_again() {
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        w.room();
        w.fake.launches.lock().unwrap().push_back(Launch::Panics);
        let failed = w.runner.try_waiting(1, brief).await.expect_err("a launch that panicked was told as made");
        assert!(format!("{failed:#}").contains("broke off"), "{failed:#}");
        assert_eq!(w.one::<String>("SELECT state FROM ops WHERE kind = 'start' ORDER BY id DESC LIMIT 1").await, "unknown");
        waiting::follow_claims(&w.db).await.unwrap();
        assert_eq!(w.requests().await, ["1 uncertain -"]);
        w.due_now().await;
        for _ in 0..3 {
            waiting::round(&w.db, &Bare(w.runner.clone())).await.unwrap();
        }
        assert_eq!(w.launches(), 2, "a launch that may have left was made again");
    }

    /// A try that panics is a look that failed: the round goes on, and the
    /// request keeps its place, paced, with why.
    #[tokio::test]
    async fn a_try_that_panics_leaves_the_round_and_the_request_standing() {
        struct Panicky;
        impl waiting::Serve for Panicky {
            fn try_one(&self, _: i64) -> BoxFuture<'_, Result<Tried>> {
                Box::pin(async { panic!("a try that broke off") })
            }
            fn changed(&self, _: &str) {}
        }
        let w = World::full().await;
        let second = w.new_task(2, "agreed").await;
        w.start_waiting(second, Actor::User).await;
        w.due_now().await;
        assert_eq!(waiting::round(&w.db, &Panicky).await.unwrap(), 1);
        let (state, because, faults): (String, String, i64) = sqlx::query_as("SELECT state, waits_because, faults FROM start_requests").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!((state.as_str(), because.as_str(), faults), ("pending", "check_failed", 1));
        assert!(waiting::due(&w.db).await.unwrap().is_empty(), "a look that failed was not paced");
    }

    /// Two runners with no lock in common (as two app processes over one
    /// database would be): the claim's own statement lets one of them claim,
    /// and the other launches nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn runners_with_no_lock_in_common_claim_a_request_once() {
        for _ in 0..3 {
            let w = World::full().await;
            let second = w.new_task(2, "agreed").await;
            w.start_waiting(second, Actor::User).await;
            w.room();
            let (a, b) = (w.runner.clone(), w.reborn());
            // Both are past every check before either claims: the brief is read last before the claim.
            let both = Arc::new(tokio::sync::Barrier::new(2));
            let at_the_claim = |both: Arc<tokio::sync::Barrier>| {
                move |_task: i64| async move {
                    both.wait().await;
                    Ok(AtLaunch::Brief("brief".to_string()))
                }
            };
            let (brief_a, brief_b) = (at_the_claim(both.clone()), at_the_claim(both));
            let (one, two) = tokio::join!(tokio::spawn(async move { a.try_waiting(1, brief_a).await.unwrap() }), tokio::spawn(async move { b.try_waiting(1, brief_b).await.unwrap() }));
            let tried = [one.unwrap(), two.unwrap()];
            assert_eq!(tried.iter().filter(|tried| matches!(tried, Tried::Launched(_))).count(), 1, "{tried:?}");
            assert_eq!(w.launches(), 2);
            assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM ops WHERE kind = 'start' AND payload LIKE '%\"request\":1%'").await, 1);
        }
    }

    /// The claim's own statement keeps the line: an older request that waits
    /// at the moment of the claim (here put back by hand, as nothing in
    /// bot-hq does) turns the newer one's claim away.
    #[tokio::test]
    async fn the_claims_own_statement_keeps_the_line() {
        let w = World::full().await;
        let (second, third) = (w.new_task(2, "agreed").await, w.new_task(3, "agreed").await);
        w.start_waiting(second, Actor::User).await;
        w.start_waiting(third, Actor::User).await;
        assert_eq!(waiting::cancel(&w.db, "pilot", 1, Actor::User).await.unwrap(), Cancelled::Done);
        w.room();
        let ops = w.ops().await.len();
        let db = w.db.clone();
        let older_waits_again = move |_task: i64| {
            let db = db.clone();
            async move {
                sqlx::query("UPDATE start_requests SET state = 'pending', cancelled_by = NULL, ended_at = NULL WHERE id = 1").execute(db.pool()).await.unwrap();
                Ok(AtLaunch::Brief("brief".to_string()))
            }
        };
        assert_eq!(w.runner.try_waiting(2, older_waits_again).await.unwrap(), Tried::Nothing);
        assert_eq!((w.ops().await.len(), w.launches()), (ops, 1), "a newer request was claimed past an older one");
        assert_eq!(w.one::<String>("SELECT waits_because FROM start_requests WHERE id = 2").await, "rechecking");
    }

    /// Only a session seen with no process, or gone, brings a project's
    /// waiting starts forward; nothing else the watcher sees does.
    #[test]
    fn only_a_session_seen_ending_brings_waiting_starts_forward() {
        use crate::native::watch::What;
        for (what, makes_room) in [
            (What::Sight("no_process"), true),
            (What::Sight("gone"), true),
            // A finished task's session that goes idle, or is retired, holds no place any more.
            (What::Sight("idle"), true),
            (What::Sight("unknown"), true),
            (What::Sight("working"), false),
            (What::Sight("waiting"), false),
            (What::Said, false),
            (What::Waits, false),
            (What::Wake("woke"), false),
            (What::Start("started"), false),
            (What::Message { tag: "fu-000000000001".into(), state: "accepted" }, false),
            (What::Stray { session: "x".into() }, false),
        ] {
            assert_eq!(waiting::may_make_room(&what), makes_room, "{what:?}");
        }
        // The words it matches are the list's own.
        assert_eq!((Sight::NoProcess.as_str(), Sight::Gone.as_str(), Sight::Idle.as_str(), Sight::Unknown.as_str()), ("no_process", "gone", "idle", "unknown"));
    }

    /// A held task's start cannot wait, so it is not put behind the starts
    /// that wait: with room it starts, as it did before starts could wait.
    #[tokio::test]
    async fn a_held_tasks_start_is_not_put_behind_waiting_starts() {
        let w = World::full().await;
        let (second, third) = (w.new_task(2, "agreed").await, w.new_task(3, "agreed").await);
        w.start_waiting(second, Actor::User).await;
        sqlx::query("UPDATE projects_native SET max_running = 2").execute(w.db.pool()).await.unwrap();
        sqlx::query("UPDATE tasks SET hold = 1 WHERE id = ?").bind(third).execute(w.db.pool()).await.unwrap();
        assert_eq!(word(&w.start_waiting(third, Actor::User).await), (State::Succeeded, "started"));
        assert_eq!(w.requests().await, ["1 pending -"]);
    }

    // ------------------------------------------------------------------
    // A start that waits at the limit. (Nothing is stopped to make room for
    // it any more: a finished task's session that is not at work holds no
    // place, so every place that is held is a task in progress.)
    // ------------------------------------------------------------------

    impl World {
        /// Task `number`, agreed, whose start waits for room, asked for by `by`. Its id.
        async fn waits_for_room(&self, number: i64, by: Actor) -> i64 {
            let task = self.new_task(number, "agreed").await;
            let report = self.start_waiting(task, by).await;
            assert_eq!(word(&report), (State::Waiting, "waiting_for_room"), "{report:?}");
            task
        }

        /// What request 1 says of why it waits.
        async fn wait_text(&self) -> String {
            self.one("SELECT COALESCE(wait_text, '') FROM start_requests WHERE id = 1").await
        }

    }

    /// The answer of a try that found no room and stopped nothing that made it.
    fn no_room_yet() -> Tried {
        Tried::Waits { code: "at_capacity".into(), faulted: false }
    }

    /// A start at the limit waits as it did, and its brief is not read for
    /// it: a brief that is wrong for a moment does not settle a request
    /// that has no room anyway. And nothing is stopped for it, however idle
    /// the session of a task in progress is, and whatever its last turn end
    /// said of its rest.
    #[tokio::test]
    async fn a_start_that_waits_at_the_limit_reads_no_brief_and_stops_nothing() {
        let w = World::full().await;
        w.show(SESSIONS[0], Shown::Idle);
        w.told(Word::AtRest).await;
        w.waits_for_room(2, Actor::User).await;
        let read = Arc::new(AtomicBool::new(false));
        let refusing = {
            let read = read.clone();
            move |_task: i64| {
                read.store(true, Ordering::SeqCst);
                async { Ok(AtLaunch::Refused("no_brief", "nothing under ## Brief".into())) }
            }
        };
        w.fake.calls.lock().unwrap().clear();
        assert_eq!(w.runner.try_waiting(1, refusing).await.unwrap(), no_room_yet());
        assert!(!read.load(Ordering::SeqCst), "the brief was read for a start that has no room");
        assert_eq!(w.requests().await, ["1 pending -"]);
        assert!(w.wait_text().await.contains("Holding places: task 1 (idle)"), "{}", w.wait_text().await);
        assert_eq!(w.fake.commands(), [] as [String; 0], "something was stopped to make room");
        // The task is marked done: its idle session holds no place any more, and the start is
        // claimed and launched at the next try, with nothing stopped for it.
        sqlx::query("UPDATE tasks SET status = 'done' WHERE number = 1").execute(w.db.pool()).await.unwrap();
        let launched = w.runner.try_waiting(1, |_task: i64| async { Ok(AtLaunch::Brief("brief".into())) }).await.unwrap();
        assert!(matches!(&launched, Tried::Launched(report) if word(report) == (State::Succeeded, "started")), "{launched:?}");
        assert!(w.fake.commands().iter().all(|call| !call.starts_with("stop ")), "{:?}", w.fake.commands());
    }

    /// #197: at the app's start, a start whose session is looked for in
    /// Claude Code's list is put off, and settled beside the open planner;
    /// everything else is settled at once, with no `claude` command. The
    /// starts put off are settled on one reading of their folder's list,
    /// however many there are, each under its task's turn, and each task is
    /// told of; one settled meanwhile is passed over.
    #[tokio::test]
    async fn the_starts_the_last_app_left_are_settled_beside_the_planner_on_one_reading_of_the_list() {
        let w = World::new().await;
        let mut started = Vec::new();
        for n in 0..4 {
            let task = if n == 0 { w.task } else { w.new_task(10 + n, "agreed").await };
            let name = format!("bhq-pilot-t{task}-r1-boot");
            let run = sqlx::query("INSERT INTO runs (task_id, name_tag, launch_settings_path, started_at) VALUES (?, ?, '/x/settings.json', 'then')")
                .bind(task).bind(&name).execute(w.db.pool()).await.unwrap().last_insert_rowid();
            sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, state, started_at) VALUES (?, ?, 'start', 'user', 'running', 'then')")
                .bind(task).bind(run).execute(w.db.pool()).await.unwrap();
            started.push((task, name));
        }
        // A stop the last run left under way: settled at once, as before, with nothing asked of `claude`.
        sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, state, started_at) VALUES (?, 1, 'stop', 'user', 'running', 'then')").bind(w.task).execute(w.db.pool()).await.unwrap();
        let (settled, later) = w.runner.reconcile_at_boot().await.unwrap();
        assert_eq!(settled.iter().map(word).collect::<Vec<_>>(), [(State::Unknown, "outcome_unknown")], "{settled:?}");
        assert_eq!(later.len(), 4, "{later:?}");
        assert!(w.fake.calls().is_empty(), "the planner's start asked `claude`: {:?}", w.fake.calls());
        // The fourth is settled meanwhile (the user gave it up): passed over.
        sqlx::query("UPDATE ops SET state = 'failed' WHERE task_id = ? AND kind = 'start'").bind(started[3].0).execute(w.db.pool()).await.unwrap();
        for (n, (_, name)) in started.iter().take(3).enumerate() {
            w.fake.show(SESSIONS[n], Some(name), Shown::Working, &w.checkout());
        }
        let told = Kept::new(Vec::new());
        let settled = w.runner.reconcile_starts(later, |task| told.lock().unwrap().push(task)).await.unwrap();
        assert_eq!(settled.iter().map(word).collect::<Vec<_>>(), [(State::Succeeded, "started"); 3], "{settled:?}");
        assert_eq!(*told.lock().unwrap(), started.iter().take(3).map(|(task, _)| *task).collect::<Vec<_>>());
        assert_eq!(w.fake.calls().iter().filter(|call| call.starts_with("agents")).count(), 1, "{:?}", w.fake.calls());
        assert!(w.fake.commands().is_empty(), "{:?}", w.fake.commands());
        let sessions: Vec<Option<String>> = sqlx::query_scalar("SELECT claude_session_id FROM runs ORDER BY id").fetch_all(w.db.pool()).await.unwrap();
        assert_eq!(sessions, [Some(SESSIONS[0].to_string()), Some(SESSIONS[1].to_string()), Some(SESSIONS[2].to_string()), None]);
    }

    /// EYES `bc3714a0`, `43977e28`: a start the last run left, found beside
    /// the open planner, keeps a mark the task was given meanwhile (a
    /// dropped task's late session is told to stop, as the drop would have
    /// told it), and is written down whole or not at all: a failure between
    /// its writes leaves the start as it was, to be settled again.
    #[tokio::test]
    async fn a_start_found_late_keeps_a_newer_mark_and_is_written_down_whole_or_not_at_all() {
        let w = World::new().await;
        let mut started = Vec::new();
        for n in 0..3 {
            let task = if n == 0 { w.task } else { w.new_task(20 + n, "agreed").await };
            let name = format!("bhq-pilot-t{task}-r1-late");
            let run = sqlx::query("INSERT INTO runs (task_id, name_tag, launch_settings_path, started_at) VALUES (?, ?, '/x/settings.json', 'then')")
                .bind(task).bind(&name).execute(w.db.pool()).await.unwrap().last_insert_rowid();
            sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, state, started_at) VALUES (?, ?, 'start', 'user', 'running', 'then')")
                .bind(task).bind(run).execute(w.db.pool()).await.unwrap();
            started.push((task, name));
        }
        let (_, later) = w.runner.reconcile_at_boot().await.unwrap();
        assert_eq!(later.len(), 3);
        // While the list was looked at, the first task was marked done and the second dropped.
        sqlx::query("UPDATE tasks SET status = 'done', status_by = 'user' WHERE id = ?").bind(started[0].0).execute(w.db.pool()).await.unwrap();
        sqlx::query("UPDATE tasks SET status = 'dropped', status_by = 'driver' WHERE id = ?").bind(started[1].0).execute(w.db.pool()).await.unwrap();
        for (n, (_, name)) in started.iter().enumerate() {
            w.fake.show(SESSIONS[n], Some(name), Shown::Working, &w.checkout());
        }
        // The first write of the outcome fails: nothing of that start is written down.
        sqlx::query("CREATE TRIGGER broken BEFORE UPDATE OF state ON ops WHEN NEW.state = 'succeeded' BEGIN SELECT RAISE(ABORT, 'injected'); END")
            .execute(w.db.pool()).await.unwrap();
        let failed = w.runner.reconcile_starts(later.clone(), |_| {}).await.unwrap_err();
        assert!(format!("{failed:#}").contains("injected"), "{failed:#}");
        let sessions: Vec<Option<String>> = sqlx::query_scalar("SELECT claude_session_id FROM runs ORDER BY id").fetch_all(w.db.pool()).await.unwrap();
        assert_eq!(sessions, [None, None, None], "a start was written down in part");
        assert_eq!(w.one::<Option<String>>("SELECT set_going_at FROM runs WHERE id = 1").await, None);
        assert_eq!(w.one::<i64>("SELECT COUNT(*) FROM ops WHERE kind = 'start' AND state = 'running'").await, 3);
        sqlx::query("DROP TRIGGER broken").execute(w.db.pool()).await.unwrap();

        // Settled again: each found, each task's mark as it was given.
        let settled = w.runner.reconcile_starts(later, |_| {}).await.unwrap();
        assert_eq!(settled.iter().map(word).collect::<Vec<_>>(), [(State::Succeeded, "started"); 3], "{settled:?}");
        assert!(settled[0].text.contains("The task stays done"), "{}", settled[0].text);
        let statuses: Vec<String> = sqlx::query_scalar("SELECT status FROM tasks WHERE id IN (?, ?, ?) ORDER BY id").bind(started[0].0).bind(started[1].0).bind(started[2].0).fetch_all(w.db.pool()).await.unwrap();
        assert_eq!(statuses, ["done", "dropped", "running"]);
        assert!(w.one::<Option<String>>("SELECT set_going_at FROM runs WHERE id = 3").await.is_some(), "the mark of a session set going a moment ago was not written");
        // The dropped task's session, found late, is told to stop under whoever dropped it; the others are not.
        assert_eq!(w.fake.commands(), [format!("stop {}", short(SESSIONS[1]))], "{:?}", w.fake.commands());
        let stop: (String, String) = sqlx::query_as("SELECT requested_by, json_extract(payload, '$.trigger') FROM ops WHERE kind = 'stop'").fetch_one(w.db.pool()).await.unwrap();
        assert_eq!(stop, ("driver".to_string(), "dropped".to_string()));
    }

}
