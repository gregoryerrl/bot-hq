//! What the planner's screens read: the projects, one project's tasks as
//! they stand, and one task with its runs, its messages and what was begun
//! for it.
//!
//! Each is read from the area's database in one read of its own, so that a
//! screen never shows two moments at once. Nothing here changes anything,
//! and nothing here asks Claude Code: what a session is doing is what the
//! watcher last wrote down, with the time it was seen.
//!
//! The words kept in the database are passed on as they are (`sight`, a
//! task's `status`, a message's `state`, an operation's `kind` and `state`):
//! what each is called on a screen is the screen's own business.

use anyhow::Result;
use serde::Serialize;
use specta::Type;
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqliteConnection};

use crate::native::archive::{self, ArchiveEventView};
use crate::native::db::NativeDb;
use crate::native::deferred::{self, StartRequestView};
use crate::native::runner::refused_on;

/// The most operations of one task that are passed on with it: the newest.
/// Every one that is not settled is on the task itself, whatever its age.
pub const OPS_SHOWN: i64 = 100;

/// A project that is enabled for native tasks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct NativeProjectView {
    pub project: String,
    pub user_repo: String,
    pub checkout_path: String,
    pub remote_url: String,
    /// What its tasks are told about git. `null`: nothing.
    pub git_rule: Option<String>,
    pub max_running: i64,
    /// How many tasks it has, archived ones included.
    pub tasks: i64,
    /// How many of its tasks have a run that is not over, archived ones
    /// included: an archive changes nothing of a session or of the limit.
    pub running: i64,
    /// How many of its tasks are archived.
    pub archived: i64,
    /// Since when the project is paused, and by whom (`user`, `driver`, or
    /// `user:all` when it was paused with every project). While it is,
    /// nothing in it is started, woken or handed a message, and its
    /// sessions were told to stop. `null`: it is not paused.
    pub paused_at: Option<String>,
    pub paused_by: Option<String>,
    /// How many of its tasks' sessions the last look saw alive, and how
    /// many it could not tell of (not known, or no longer listed): what a
    /// pause still has to confirm. Of the native tasks of this project
    /// only, as bot-hq's last look at Claude Code's list wrote them.
    pub alive: i64,
    pub untold: i64,
    /// How many runs a pause interrupted that are still to be continued.
    pub to_continue: i64,
}

/// What a pause of a project came to, for whoever asked for it
/// ([`crate::native::runner::Runner::pause`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ProjectPauseView {
    pub project: String,
    pub paused_at: Option<String>,
    pub paused_by: Option<String>,
    /// Whether this call paused it (it was not paused before).
    pub newly: bool,
    /// Whether every session of the project's tasks was seen with no
    /// process when this pause was made: of the native tasks of this
    /// project only, not classic sessions.
    pub quiet: bool,
    pub sessions: Vec<PausedSessionView>,
}

/// One task's session at a pause.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct PausedSessionView {
    pub task: i64,
    pub number: i64,
    /// `stopped`, `no_process`, `not_confirmed`, `not_known` or `not_stopped`.
    pub outcome: String,
    /// Whether it is continued with a message of bot-hq's own at resume.
    pub resumes: bool,
    pub text: String,
}

/// What a resume of a project came to
/// ([`crate::native::runner::Runner::resume`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ProjectResumeView {
    pub project: String,
    pub resumed: bool,
    /// Why not, when it was not: `not_paused`, or `paused_by_itself` (asked
    /// with every project, and this one was paused by itself).
    pub why: Option<String>,
    /// The task numbers whose sessions were interrupted and are continued
    /// with a message of bot-hq's own.
    pub continued: Vec<i64>,
    /// The task numbers that were interrupted and could not be continued
    /// yet, each with why: bot-hq asks again by itself.
    pub kept: Vec<KeptView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct KeptView {
    pub number: i64,
    pub why: String,
}

/// Something that was begun for a task and is not settled: under way
/// (`running`), or with an outcome that is not known (`unknown`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct UnsettledView {
    pub op: i64,
    /// `start`, `resume`, `deliver_now`, `stop`, `remove`, `release` or `attach`.
    pub kind: String,
    pub state: String,
    /// The run it was begun for, once it has one.
    pub run: Option<i64>,
    pub started_at: Option<String>,
    /// A stop bot-hq sent to settle a session Claude Code's service retired:
    /// a Deliver now gives it up when its outcome is not known, and says so
    /// before it is asked for (#185).
    pub settles_retired: bool,
}

/// One task of a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct TaskView {
    pub id: i64,
    pub number: i64,
    pub title: String,
    pub file_path: String,
    /// `idea`, `agreed`, `running`, `done` or `dropped`: somebody's word about
    /// the task, never what its session is doing.
    pub status: String,
    pub status_by: Option<String>,
    pub status_at: Option<String>,
    pub hold: bool,
    /// What is wrong with the task's file, when something is.
    pub problem: Option<String>,
    /// Messages of any run of the task, also of one that is over, that left
    /// and were never seen to arrive: the user's to send again or to drop.
    pub undecided: i64,
    /// What was begun for the task and is not settled, oldest first.
    pub unsettled: Vec<UnsettledView>,
    /// Its run that is not over, when it has one.
    pub run: Option<RunView>,
    // Latest start operation if it ended at the checkout trust prompt.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trust_failure: Option<i64>,
    /// When the task was archived, and by whom (`user` or `driver`): `null`
    /// while it is not. Only a done task is archived; the planner lists an
    /// archived task apart from the others (`src/native/archive.rs`).
    pub archived_at: Option<String>,
    pub archived_by: Option<String>,
    /// Its start request that is not over (`pending`, `claimed` or
    /// `uncertain`), when it has one: a start that waits for room.
    pub start_request: Option<StartRequestView>,
}

/// A run of a task: its session, as bot-hq last saw it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct RunView {
    pub id: i64,
    pub name: String,
    pub session: Option<String>,
    pub short: Option<String>,
    /// `working`, `idle`, `waiting`, `no_process`, `gone` or `unknown`: what
    /// Claude Code's list showed of the session when it was last read. It
    /// is never an earlier look's: a look that could not tell writes
    /// `unknown`, with why (`unknown_because`).
    pub sight: String,
    pub waiting_for: Option<String>,
    /// When the list last said something certain of the session (alive,
    /// no process, or gone): the time of `sight`, unless that is `unknown`.
    pub last_seen_at: Option<String>,
    /// Why what the list shows of the session is not known, as
    /// `<code>: <words>` (`registry_unreadable`, `row_unclear` or
    /// `row_in_doubt`): only while `sight` is `unknown`. `null` then for a
    /// run no look of this build has written one for.
    pub unknown_because: Option<String>,
    /// What puts in doubt the session a command taking the short id alone
    /// would reach (`claude stop`, `claude rm`, `claude attach`), as
    /// `<code>: <words>`: `short_id_in_doubt`, or `attach_in_doubt` for
    /// `claude attach` alone. Written by the same look as `sight`, and kept
    /// apart from it: a session seen alive is alive beside it. Passed on only
    /// beside a sight it can be beside (alive, `no_process`, or `unknown`
    /// for `row_unclear`). `null`: no doubt, as far as the last look saw.
    pub identity_doubt: Option<String>,
    /// The last time the list showed the session alive, and how
    /// (`working`, `idle` or `waiting`): history, kept apart from `sight`,
    /// and never a sign that the session runs now. `null`: never seen alive
    /// by a look of this build.
    pub last_alive_sight: Option<String>,
    pub last_alive_at: Option<String>,
    /// What the runner refuses, whoever asks, on the evidence the last look
    /// recorded (`sight`, `unknown_because`, `identity_doubt`):
    /// `deliver_now`, `stop`, `open` (a new terminal), `remove`
    /// ([`crate::native::runner::refused_on`]). The planner and the task
    /// tools leave these out.
    pub refused: Vec<String>,
    /// Whether the session is open in a task view.
    pub attached: bool,
    /// The end of what the session last said.
    pub last_line: Option<String>,
    /// What the session asks its user, as it was read from its record (JSON).
    pub asking: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    pub base_commit: Option<String>,
    /// Messages that wait to go.
    pub waiting: i64,
    /// Why the first of them has not gone. Only while one waits.
    pub waits_because: Option<String>,
    /// Messages that have left and may yet be seen to arrive.
    pub on_their_way: i64,
    /// Messages that left and were never seen to arrive.
    pub uncertain: i64,
    /// Sessions that were found beside the run's own.
    pub copies: i64,
    /// How many turns of its session have ended with no message handed
    /// over: counted when each turn's end asked.
    pub turn_ends: i64,
    /// Up to which of them were said to whoever is told of counted turn
    /// ends: the app's journal for controllers. (In earlier builds it was
    /// the project Driver's count.) A hold begins over said ones.
    pub told_turn_ends: i64,
    /// Up to which of them a message to that Driver named them, when what
    /// became of that message is not known. `null`: no such message.
    pub told_unsure: Option<i64>,
    /// The session's last turn was ended by an API error, and its record
    /// shows nothing said to it or by it since: read from the session's own
    /// record at bot-hq's last look that read it to its end. Claude Code
    /// runs no turn-end hook for such a turn, and bot-hq does not stop the
    /// session for a message: one waits until Claude Code retires the idle
    /// worker by itself (about an hour later; it is then settled and woken),
    /// until work of the session's own brings another turn, or until the
    /// user's Deliver now. `null`: its record does not end so, as far as
    /// that look read.
    pub failed_turn: Option<FailedTurnView>,
    // Launch settings recorded when the run was reserved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_row: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_asked: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort_asked: Option<String>,
    // What the session's own record says it runs on: the model and the
    // effort of its newest reply that the API answered, and that reply's
    // time. Written by the watcher; absent until the record showed one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_seen: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort_seen: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_seen_at: Option<String>,
    /// What the run is: `claude_code`, a Claude Code session, or `codex`, a
    /// Codex worker's thread in a worktree bot-hq made for it.
    pub runtime: String,
    /// A Codex run's thread as bot-hq last recorded it; absent for a Claude
    /// Code run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex: Option<CodexRunView>,
}

/// A Codex worker's run as bot-hq recorded it ([`RunView::codex`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct CodexRunView {
    /// The thread's id, once it was started and checked.
    pub thread: Option<String>,
    /// The thread's status at the last observation (`idle`, `active`,
    /// `notLoaded`, `systemError`).
    pub thread_status: Option<String>,
    /// Where the last turn sent stands: `none`, `sending`, `sent`,
    /// `accepted` or `uncertain`.
    pub dispatch: String,
    /// When the run was last proven at rest; `null` while it is not.
    pub rested_at: Option<String>,
    /// Why the run's commands cannot be shown stopped: while it stands, no
    /// turn is sent and no stop sees the run quiet.
    pub cleanup_doubt: Option<String>,
    /// Why the last observation could not tell how the thread stands.
    pub observe_error: Option<String>,
    /// How far a removal got that did not finish (`worktree_removing`,
    /// `worktree_removed`): nothing is sent to the run meanwhile.
    pub removal: Option<String>,
    /// Its worker daemon found gone while the run was not at rest: when,
    /// why, and the census of what that daemon may have left (pid and
    /// command line), in `daemon_lost` words. Nothing is sent and nothing is
    /// removed until a Deliver now continues it.
    pub daemon_lost: Option<String>,
    /// The newest host-run commit of the run's worktree (`task_commit`), in
    /// words: its number, how it stands (`running (unreconciled…)` until the
    /// next commit of the run settles one a stop of the app left), the
    /// commit, the branch, its code, and an index left behind its branch.
    pub last_commit: Option<String>,
    /// The newest context reading of one of its counted turns, as the
    /// daemon sent it; `null` when there is none for this run's turns.
    pub context: Option<CodexContextView>,
}

/// A Codex run's context reading ([`CodexRunView::context`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct CodexContextView {
    /// The window Codex runs the thread with (`modelContextWindow`: its own
    /// share of the model's window, not the model's published size).
    pub window: Option<i64>,
    /// The last model call's input tokens: how full the context was then.
    pub last_input: Option<i64>,
    /// The thread's running total of tokens.
    pub total: Option<i64>,
    /// The turn it is a reading of, and when it was heard.
    pub turn: String,
    pub seen_at: String,
    /// Whether that turn is the run's newest counted turn.
    pub of_newest_turn: bool,
}

/// A turn that an API error ended ([`RunView::failed_turn`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct FailedTurnView {
    /// When Claude Code wrote the error into the session's record.
    pub at: String,
    /// Claude Code's word for the error (`server_error`, `overloaded`,
    /// `rate_limit`, `authentication_failed`, `billing_error`, …), or
    /// `unknown` where it gave none.
    pub error: String,
    /// Whether the error is of a kind that waiting can cure, for which
    /// bot-hq queues a continue of its own
    /// ([`crate::native::followups::PASSING_ERRORS`]).
    pub passing: bool,
    /// Whether bot-hq has queued its own continue for this failure. It
    /// stops nothing: the message goes as any message for such a session.
    pub continue_queued: bool,
    /// How many continues bot-hq has queued in a row since the run's last
    /// turn end of the ordinary kind; at
    /// [`crate::native::followups::CONTINUES_IN_A_ROW`] it queues no more.
    pub continues: i64,
    /// Where bot-hq's checks of whether the API answers again stand (#189),
    /// when the area filled it in: kept in memory, not in the database. Not
    /// sent to the planner's window.
    #[serde(skip)]
    pub api_checks: Option<crate::native::followups::ApiChecksView>,
}

/// A project with its tasks, by number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct Board {
    pub project: NativeProjectView,
    pub tasks: Vec<TaskView>,
}

/// A message for a run's session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct MessageView {
    /// Its place among the run's messages by when it was queued: a message
    /// that was sent again stands in its old place in line, and has the
    /// newest of these.
    pub id: i64,
    pub tag: String,
    pub text: String,
    /// `user`, `driver`, or `bot-hq` for a message of bot-hq's own (queued
    /// by nobody's hand: a project resumed after a pause, a turn an API
    /// error ended).
    pub from: String,
    /// `queued`, `claimed`, `accepted`, `uncertain` or `cancelled`.
    pub state: String,
    /// `turn_end` or `resume`: which way it last left.
    pub route: Option<String>,
    pub offers: i64,
    pub created_at: String,
    pub claimed_at: Option<String>,
    pub accepted_at: Option<String>,
    /// Whether this is an earlier message sent again (it stands right after
    /// the one it replaces).
    pub sent_again: bool,
}

/// A session that was found beside a run's own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct CopyView {
    pub session: String,
    pub cwd: Option<String>,
    pub first_seen_at: Option<String>,
    pub stopped_at: Option<String>,
    pub note: Option<String>,
}

/// An operation: something that was asked for a task, and what became of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct OpView {
    pub id: i64,
    pub kind: String,
    /// `user` or `driver`.
    pub by: String,
    /// `queued`, `running`, `succeeded`, `failed` or `unknown`.
    pub state: String,
    pub outcome: Option<String>,
    /// What set it going, when that was not its asker's asking: `at_rest`
    /// for a delivery that bot-hq tried by itself for a message that waited
    /// (the asker named beside it is then the message's sender). Whether
    /// the try was made, and what it came to, is its state and outcome.
    pub trigger: Option<String>,
    pub run: Option<i64>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

/// The Claude model and effort a run's start ASKED Claude Code for, as that
/// start saved them. Only what was requested: nothing here says what the
/// session runs with, which bot-hq does not read back. `null` in a field:
/// the start asked for none (the session's own settings or Claude Code's
/// default decide, and bot-hq does not know which).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct RequestedView {
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// A run with its messages, as they stand in line, and its copies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct RunDetail {
    pub run: RunView,
    pub messages: Vec<MessageView>,
    pub copies: Vec<CopyView>,
    /// What the run's own start requested. `null`: its start saved no
    /// selection that can be read (a run started before bot-hq saved one).
    pub requested: Option<RequestedView>,
}

/// The selection a run's start saved, from that start's payload: `None`
/// when there is none, or when what is there is no selection. A field that
/// is neither text nor `null` makes the whole unreadable, so that nothing
/// is shown as asked for that was not.
fn requested_of(payload: &str) -> Option<RequestedView> {
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    let selection = value.get("selection")?.as_object()?;
    let field = |name: &str| match selection.get(name) {
        None | Some(serde_json::Value::Null) => Some(None),
        Some(serde_json::Value::String(text)) => Some(Some(text.clone())),
        Some(_) => None,
    };
    let model = field("model")?.or_else(|| value.pointer("/chosen/model").and_then(|name| name.as_str()).map(str::to_owned));
    Some(RequestedView { model, effort: field("effort")? })
}

/// One task, whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct TaskDetail {
    pub project: String,
    pub task: TaskView,
    /// Every run of the task, the newest first.
    pub runs: Vec<RunDetail>,
    /// The newest operations of the task, the newest first: at most
    /// [`OPS_SHOWN`].
    pub ops: Vec<OpView>,
    /// The archive's history of the task, the oldest first: each archiving,
    /// restoring and reopening, with who and when.
    pub archive: Vec<ArchiveEventView>,
    /// Its start requests, the newest first: at most [`deferred::SHOWN`].
    pub start_requests: Vec<StartRequestView>,
}

const PROJECTS: &str = "SELECT p.project, p.user_repo, p.checkout_path, p.remote_url, p.git_rule, p.max_running, p.paused_at, p.paused_by,
        (SELECT COUNT(*) FROM runs r JOIN tasks t ON t.id = r.task_id WHERE t.project = p.project AND r.ended_at IS NULL AND r.sight IN ('working', 'idle', 'waiting')) AS alive,
        (SELECT COUNT(*) FROM runs r JOIN tasks t ON t.id = r.task_id WHERE t.project = p.project AND r.ended_at IS NULL AND r.sight IN ('unknown', 'gone')) AS untold,
        (SELECT COUNT(*) FROM runs r JOIN tasks t ON t.id = r.task_id WHERE t.project = p.project AND r.ended_at IS NULL AND r.resume_owed <> 0) AS to_continue,
        (SELECT COUNT(*) FROM tasks t WHERE t.project = p.project) AS tasks,
        (SELECT COUNT(DISTINCT r.task_id) FROM runs r JOIN tasks t ON t.id = r.task_id WHERE t.project = p.project AND r.ended_at IS NULL) AS running,
        (SELECT COUNT(*) FROM tasks t WHERE t.project = p.project AND t.archived_at IS NOT NULL) AS archived
   FROM projects_native p";

const TASKS: &str = "SELECT t.id, t.project, t.number, t.title, t.file_path, t.status, t.status_by, t.status_at, t.hold, t.problem, t.archived_at, t.archived_by,
        (SELECT CASE WHEN o.state='failed' AND o.outcome GLOB 'needs_trust:*' THEN o.id END
         FROM ops o WHERE o.task_id=t.id AND o.kind='start' ORDER BY o.id DESC LIMIT 1) AS trust_failure,
        (SELECT COUNT(*) FROM follow_ups f JOIN runs r ON r.id = f.run_id WHERE r.task_id = t.id AND f.state = 'uncertain') AS undecided
   FROM tasks t";

const RUNS: &str = "SELECT r.account_dir, r.model_row, r.model_label, r.model_asked, r.effort_asked, r.model_seen, r.effort_seen, r.model_seen_at, r.id, r.task_id, r.name_tag, r.claude_session_id, r.short_id, r.sight, r.unknown_because, r.identity_doubt, r.last_alive_sight, r.last_alive_at, r.waiting_for, r.last_seen_at, r.attached, r.last_line, r.asking,
        r.started_at, r.ended_at, r.worktree_path, r.branch, r.base_commit, r.waits_because, r.turn_ends, r.told_turn_ends, r.told_unsure, r.failed_turn_at, r.failed_turn_error, r.retries, r.retry_at, r.runtime,
        c.run_id AS codex_run, c.thread_id AS codex_thread, c.thread_status AS codex_status, c.dispatch_state AS codex_dispatch, c.rested_at AS codex_rested_at, c.cleanup_doubt AS codex_doubt, c.observe_error AS codex_observe_error, c.removal AS codex_removal,
        CASE WHEN c.lost_continued_at IS NULL THEN c.lost_at END AS codex_lost_at, c.lost_because AS codex_lost_because, c.lost_survivors AS codex_lost_survivors,
        (SELECT 'commit ' || k.id || ': ' || CASE k.state WHEN 'running' THEN 'running (unreconciled, or under way now)' ELSE k.state END || COALESCE(' ' || k.commit_hash, '') || ' on ' || k.branch || COALESCE(' (' || k.code || ')', '') || COALESCE('; index_pending: ' || k.index_pending, '')
         FROM codex_commits k WHERE k.run_id = r.id ORDER BY k.id DESC LIMIT 1) AS codex_last_commit,
        c.context_window AS codex_context_window, c.context_last_input AS codex_context_last_input, c.context_total AS codex_context_total, c.context_turn AS codex_context_turn, c.context_seen_at AS codex_context_seen_at,
        (SELECT k.turn_id FROM codex_turns k WHERE k.run_id = r.id ORDER BY k.id DESC LIMIT 1) AS codex_newest_turn,
        (SELECT COUNT(*) FROM follow_ups f WHERE f.run_id = r.id AND f.state = 'queued') AS waiting,
        (SELECT COUNT(*) FROM follow_ups f WHERE f.run_id = r.id AND f.state = 'claimed') AS on_their_way,
        (SELECT COUNT(*) FROM follow_ups f WHERE f.run_id = r.id AND f.state = 'uncertain') AS uncertain,
        (SELECT COUNT(*) FROM copies k WHERE k.run_id = r.id) AS copies
   FROM runs r JOIN tasks t ON t.id = r.task_id LEFT JOIN codex_runs c ON c.run_id = r.id";

const UNSETTLED: &str = "SELECT o.id, o.task_id, o.kind, o.state, o.run_id, o.started_at,
    COALESCE(o.kind = 'stop' AND json_valid(o.payload) AND json_extract(o.payload, '$.trigger') = 'settle_retired', 0) AS settles_retired
    FROM ops o JOIN tasks t ON t.id = o.task_id WHERE o.state IN ('running', 'unknown')";

/// Which tasks a read is for.
#[derive(Clone, Copy)]
enum Which<'a> {
    Project(&'a str),
    Task(i64),
}

impl Which<'_> {
    /// The condition on `t` that picks them, with one value to give it.
    fn condition(self) -> &'static str {
        match self {
            Which::Project(_) => "t.project = ?",
            Which::Task(_) => "t.id = ?",
        }
    }

    /// `sql` with that value given.
    fn given<'q>(self, sql: &'q str) -> sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>> {
        match self {
            Which::Project(project) => sqlx::query(sql).bind(project.to_string()),
            Which::Task(task) => sqlx::query(sql).bind(task),
        }
    }
}

fn project_of(row: &SqliteRow) -> Result<NativeProjectView> {
    Ok(NativeProjectView {
        project: row.try_get("project")?,
        user_repo: row.try_get("user_repo")?,
        checkout_path: row.try_get("checkout_path")?,
        remote_url: row.try_get("remote_url")?,
        git_rule: row.try_get("git_rule")?,
        max_running: row.try_get("max_running")?,
        tasks: row.try_get("tasks")?,
        running: row.try_get("running")?,
        archived: row.try_get("archived")?,
        paused_at: row.try_get("paused_at")?,
        paused_by: row.try_get("paused_by")?,
        alive: row.try_get("alive")?,
        untold: row.try_get("untold")?,
        to_continue: row.try_get("to_continue")?,
    })
}

fn task_of(row: &SqliteRow) -> Result<TaskView> {
    Ok(TaskView {
        trust_failure: row.try_get("trust_failure")?,
        id: row.try_get("id")?,
        number: row.try_get("number")?,
        title: row.try_get("title")?,
        file_path: row.try_get("file_path")?,
        status: row.try_get("status")?,
        status_by: row.try_get("status_by")?,
        status_at: row.try_get("status_at")?,
        hold: row.try_get("hold")?,
        problem: row.try_get("problem")?,
        undecided: row.try_get("undecided")?,
        unsettled: Vec::new(),
        run: None,
        archived_at: row.try_get("archived_at")?,
        archived_by: row.try_get("archived_by")?,
        start_request: None,
    })
}

fn run_of(row: &SqliteRow) -> Result<RunView> {
    let waiting: i64 = row.try_get("waiting")?;
    let ended_at: Option<String> = row.try_get("ended_at")?;
    let no_end = ended_at.is_none();
    let waits_because: Option<String> = row.try_get("waits_because")?;
    let sight: String = row.try_get("sight")?;
    // A reason is passed on only with the word it is the reason for; a doubt of the short id,
    // only beside a sight it can be beside ([`crate::native::registry::identity_doubt`]).
    let unknown_because: Option<String> = row.try_get::<Option<String>, _>("unknown_because")?.filter(|_| sight == "unknown");
    let identity_doubt: Option<String> = row.try_get::<Option<String>, _>("identity_doubt")?.filter(|_| match sight.as_str() {
        "working" | "idle" | "waiting" | "no_process" => true,
        "unknown" => unknown_because.as_deref().is_some_and(|why| why.starts_with("row_unclear:")),
        _ => false,
    });
    // A Codex worker's run is refused by its own proofs, not by Claude Code's list: only a terminal, which it has none of.
    let refused = if row.try_get::<String, _>("runtime")? == "codex" {
        vec!["open".to_string()]
    } else {
        refused_on(&sight, unknown_because.as_deref(), identity_doubt.as_deref()).into_iter().map(String::from).collect()
    };
    let codex = match row.try_get::<Option<i64>, _>("codex_run")? {
        None => None,
        Some(_) => Some(CodexRunView {
            thread: row.try_get("codex_thread")?,
            thread_status: row.try_get("codex_status")?,
            dispatch: row.try_get("codex_dispatch")?,
            rested_at: row.try_get("codex_rested_at")?,
            cleanup_doubt: row.try_get("codex_doubt")?,
            observe_error: row.try_get("codex_observe_error")?,
            removal: row.try_get("codex_removal")?,
            daemon_lost: row
                .try_get::<Option<String>, _>("codex_lost_at")?
                .map(|at| -> Result<String> {
                    Ok(crate::native::codex::runs::lost_text(&at, row.try_get::<Option<String>, _>("codex_lost_because")?.as_deref(), row.try_get::<Option<String>, _>("codex_lost_survivors")?.as_deref()))
                })
                .transpose()?,
            last_commit: row.try_get("codex_last_commit")?,
            context: match (row.try_get::<Option<String>, _>("codex_context_turn")?, row.try_get::<Option<String>, _>("codex_context_seen_at")?) {
                (Some(turn), Some(seen_at)) => Some(CodexContextView {
                    window: row.try_get("codex_context_window")?,
                    last_input: row.try_get("codex_context_last_input")?,
                    total: row.try_get("codex_context_total")?,
                    of_newest_turn: row.try_get::<Option<String>, _>("codex_newest_turn")?.as_deref() == Some(turn.as_str()),
                    turn,
                    seen_at,
                }),
                _ => None,
            },
        }),
    };
    Ok(RunView {
        runtime: row.try_get("runtime")?,
        codex,
        account_dir: row.try_get("account_dir")?,
        model_row: row.try_get("model_row")?,
        model_label: row.try_get("model_label")?,
        model_asked: row.try_get("model_asked")?,
        effort_asked: row.try_get("effort_asked")?,
        model_seen: row.try_get("model_seen")?,
        effort_seen: row.try_get("effort_seen")?,
        model_seen_at: row.try_get("model_seen_at")?,
        id: row.try_get("id")?,
        name: row.try_get("name_tag")?,
        session: row.try_get("claude_session_id")?,
        short: row.try_get("short_id")?,
        waiting_for: row.try_get("waiting_for")?,
        last_seen_at: row.try_get("last_seen_at")?,
        unknown_because,
        identity_doubt,
        last_alive_sight: row.try_get("last_alive_sight")?,
        last_alive_at: row.try_get("last_alive_at")?,
        refused,
        sight,
        attached: row.try_get("attached")?,
        last_line: row.try_get("last_line")?,
        asking: row.try_get("asking")?,
        started_at: row.try_get("started_at")?,
        worktree_path: row.try_get("worktree_path")?,
        branch: row.try_get("branch")?,
        base_commit: row.try_get("base_commit")?,
        waiting,
        // The reason is kept on the run until the next try to send. It says something only
        // while a message waits for a run that goes on: nobody sends for one that is over.
        waits_because: waits_because.filter(|_| waiting > 0 && ended_at.is_none()),
        ended_at,
        on_their_way: row.try_get("on_their_way")?,
        uncertain: row.try_get("uncertain")?,
        copies: row.try_get("copies")?,
        turn_ends: row.try_get("turn_ends")?,
        told_turn_ends: row.try_get("told_turn_ends")?,
        told_unsure: row.try_get("told_unsure")?,
        // Of a run that goes on: a run that is over has no session to say it of.
        failed_turn: match (row.try_get::<Option<String>, _>("failed_turn_at")?, row.try_get::<Option<String>, _>("failed_turn_error")?) {
            (Some(at), error) if no_end => {
                let error = error.unwrap_or_else(|| "unknown".into());
                Some(FailedTurnView {
                    passing: crate::native::followups::PASSING_ERRORS.contains(&error.as_str()),
                    continue_queued: row.try_get::<Option<String>, _>("retry_at")?.as_deref() == Some(at.as_str()),
                    continues: row.try_get("retries")?,
                    at,
                    error,
                    api_checks: None,
                })
            }
            _ => None,
        },
    })
}

/// The tasks `which` picks, by project and number: each with what is not
/// settled for it, and with its run that is not over.
async fn tasks_of(read: &mut SqliteConnection, which: Which<'_>) -> Result<Vec<(String, TaskView)>> {
    let condition = which.condition();
    let mut tasks = Vec::new();
    for row in which.given(&format!("{TASKS} WHERE {condition} ORDER BY t.project, t.number")).fetch_all(&mut *read).await? {
        tasks.push((row.try_get::<String, _>("project")?, task_of(&row)?));
    }
    for row in which.given(&format!("{UNSETTLED} AND {condition} ORDER BY o.id")).fetch_all(&mut *read).await? {
        let task: i64 = row.try_get("task_id")?;
        if let Some((_, of)) = tasks.iter_mut().find(|(_, of)| of.id == task) {
            of.unsettled.push(UnsettledView {
                op: row.try_get("id")?,
                kind: row.try_get("kind")?,
                state: row.try_get("state")?,
                run: row.try_get("run_id")?,
                started_at: row.try_get("started_at")?,
                settles_retired: row.try_get("settles_retired")?,
            });
        }
    }
    let mut open = which
        .given(&format!("SELECT {} FROM start_requests r JOIN tasks t ON t.id = r.task_id AND t.project = r.project WHERE r.state IN ('pending','claimed','uncertain') AND {condition} ORDER BY r.id", deferred::COLUMNS))
        .fetch_all(&mut *read)
        .await?
        .iter()
        .map(deferred::view_of)
        .collect::<Result<Vec<_>>>()?;
    deferred::with_room_stops(&mut *read, &mut open).await?;
    for request in open {
        if let Some((_, of)) = tasks.iter_mut().find(|(_, of)| of.id == request.task) {
            of.start_request = Some(request);
        }
    }
    // Oldest first: should a task ever have two runs that are not over, the newest is the one shown.
    for row in which.given(&format!("{RUNS} WHERE r.ended_at IS NULL AND {condition} ORDER BY r.id")).fetch_all(&mut *read).await? {
        let task: i64 = row.try_get("task_id")?;
        if let Some((_, of)) = tasks.iter_mut().find(|(_, of)| of.id == task) {
            of.run = Some(run_of(&row)?);
        }
    }
    Ok(tasks)
}

/// Every project that is enabled, by name.
pub async fn projects(db: &NativeDb) -> Result<Vec<NativeProjectView>> {
    sqlx::query(&format!("{PROJECTS} ORDER BY p.project")).fetch_all(db.pool()).await?.iter().map(project_of).collect()
}

/// A project with its tasks, archived ones included (each says so): which
/// are shown where is the reader's. `None`: the project is not enabled.
pub async fn board(db: &NativeDb, project: &str) -> Result<Option<Board>> {
    let mut read = db.pool().begin().await?;
    let Some(row) = sqlx::query(&format!("{PROJECTS} WHERE p.project = ?")).bind(project).fetch_optional(&mut *read).await? else {
        return Ok(None);
    };
    let tasks = tasks_of(&mut read, Which::Project(project)).await?;
    Ok(Some(Board { project: project_of(&row)?, tasks: tasks.into_iter().map(|(_, task)| task).collect() }))
}

/// One task, whole. `None`: there is no such task.
pub async fn detail(db: &NativeDb, task: i64) -> Result<Option<TaskDetail>> {
    let mut read = db.pool().begin().await?;
    let Some((project, view)) = tasks_of(&mut read, Which::Task(task)).await?.pop() else {
        return Ok(None);
    };
    let mut runs = Vec::new();
    for row in sqlx::query(&format!("{RUNS} WHERE r.task_id = ? ORDER BY r.id DESC")).bind(task).fetch_all(&mut *read).await? {
        let run = run_of(&row)?;
        let messages = sqlx::query(
            "SELECT id, tag, text, CASE WHEN by_bot_hq IS NOT NULL THEN 'bot-hq' ELSE from_actor END AS from_actor, state, claim_route, offers, created_at, claimed_at, accepted_at, in_place_of
               FROM follow_ups WHERE run_id = ? ORDER BY COALESCE(in_place_of, id), id",
        )
        .bind(run.id)
        .fetch_all(&mut *read)
        .await?
        .iter()
        .map(|row| {
            Ok(MessageView {
                id: row.try_get("id")?,
                tag: row.try_get("tag")?,
                text: row.try_get("text")?,
                from: row.try_get("from_actor")?,
                state: row.try_get("state")?,
                route: row.try_get("claim_route")?,
                offers: row.try_get("offers")?,
                created_at: row.try_get("created_at")?,
                claimed_at: row.try_get("claimed_at")?,
                accepted_at: row.try_get("accepted_at")?,
                sent_again: row.try_get::<Option<i64>, _>("in_place_of")?.is_some(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
        let copies = sqlx::query("SELECT claude_session_id, cwd, first_seen_at, stopped_at, note FROM copies WHERE run_id = ? ORDER BY id")
            .bind(run.id)
            .fetch_all(&mut *read)
            .await?
            .iter()
            .map(|row| Ok(CopyView { session: row.try_get("claude_session_id")?, cwd: row.try_get("cwd")?, first_seen_at: row.try_get("first_seen_at")?, stopped_at: row.try_get("stopped_at")?, note: row.try_get("note")? }))
            .collect::<Result<Vec<_>>>()?;
        // The start that made the run wrote the run's name into its payload when it reserved the run. A
        // later start that was refused because this run went on is linked to the run too, and names none.
        let started: Option<String> = sqlx::query_scalar(
            "SELECT payload FROM ops WHERE run_id = ? AND kind = 'start' AND CASE WHEN json_valid(payload) THEN json_extract(payload, '$.name') END = ? ORDER BY id LIMIT 1",
        )
        .bind(run.id)
        .bind(&run.name)
        .fetch_optional(&mut *read)
        .await?
        .flatten();
        let requested = started.as_deref().and_then(requested_of);
        runs.push(RunDetail { run, messages, copies, requested });
    }
    // What set an operation going is read from its payload when that is JSON which names it: a payload is whatever its writer wrote.
    let ops = sqlx::query(
        "SELECT id, kind, requested_by, state, outcome, run_id, started_at, finished_at,
                CASE WHEN json_valid(payload) THEN json_extract(payload, '$.trigger') END AS trigger
           FROM ops WHERE task_id = ? ORDER BY id DESC LIMIT ?",
    )
        .bind(task)
        .bind(OPS_SHOWN)
        .fetch_all(&mut *read)
        .await?
        .iter()
        .map(|row| {
            Ok(OpView {
                id: row.try_get("id")?,
                kind: row.try_get("kind")?,
                by: row.try_get("requested_by")?,
                state: row.try_get("state")?,
                outcome: row.try_get("outcome")?,
                // Only a text names a trigger: a number or a list under that name is not one.
                trigger: row.try_get::<Option<String>, _>("trigger").unwrap_or(None),
                run: row.try_get("run_id")?,
                started_at: row.try_get("started_at")?,
                finished_at: row.try_get("finished_at")?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let archive = archive::history(&mut read, task).await?;
    let start_requests = deferred::of_task(&mut *read, task).await?;
    Ok(Some(TaskDetail { project, task: view, runs, ops, archive, start_requests }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Two projects. In `pilot`: task 1 runs for the second time, is on hold
    /// and has messages of every kind; task 2 is an idea whose file is gone;
    /// task 3 is done, and its one run is over. In `other`: task 1, whose
    /// start is under way and has no run yet.
    async fn world() -> NativeDb {
        let db = NativeDb::memory().await.unwrap();
        for sql in [
            "INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, git_rule, max_running, created_at) VALUES ('pilot', '/u/pilot', '/n/pilot', 'git@example.invalid:pilot.git', 'Never merge.', 2, 'then')",
            "INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES ('other', '/u/other', '/n/other', 'git@example.invalid:other.git', 'then')",
            "INSERT INTO tasks (id, project, number, file_path, title, status, status_by, status_at, hold, created_at, updated_at) VALUES (1, 'pilot', 1, 'tasks/001-a.md', 'A', 'running', 'driver', 't2', 1, 'then', 'then')",
            "INSERT INTO tasks (id, project, number, file_path, title, status, problem, created_at, updated_at) VALUES (2, 'pilot', 2, 'tasks/002-b.md', 'B', 'idea', 'its file is gone: it was tasks/002-b.md', 'then', 'then')",
            "INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (3, 'pilot', 3, 'tasks/003-c.md', 'C', 'done', 'then', 'then')",
            "INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (4, 'other', 1, 'tasks/001-x.md', 'X', 'agreed', 'then', 'then')",
            // Task 1: an earlier run that is over, and the one that goes on.
            "INSERT INTO runs (id, task_id, name_tag, claude_session_id, short_id, sight, started_at, ended_at) VALUES (1, 1, 'bhq-pilot-t1-r1-aaaa', 'session-1', 'sess1', 'gone', 't0', 't1')",
            "INSERT INTO runs (id, task_id, name_tag, claude_session_id, short_id, sight, waiting_for, attached, last_line, asking, waits_because, last_seen_at, started_at, worktree_path, branch, base_commit, turn_ends, told_turn_ends, told_unsure, last_alive_sight, last_alive_at)
             VALUES (2, 1, 'bhq-pilot-t1-r2-bbbb', 'session-2', 'sess2', 'waiting', 'permission', 1, 'May I?', '{\"at\":\"t3\"}', 'held: the task is on hold', 't3', 't2', '/n/pilot/.claude/worktrees/t1', 'task-1', 'abc123', 5, 2, 3, 'waiting', 't3')",
            "UPDATE runs SET failed_turn_at = '2026-11-24T12:02:27.164Z', failed_turn_error = 'server_error', retries = 2, retry_at = '2026-11-24T12:02:27.164Z' WHERE id = 2",
            // Task 3: its run is over, with a message that never left, and a reason that is stale (as is its failed turn).
            "INSERT INTO runs (id, task_id, name_tag, claude_session_id, sight, waits_because, started_at, ended_at, failed_turn_at, failed_turn_error) VALUES (3, 3, 'bhq-pilot-t3-r1-cccc', 'session-3', 'gone', 'held: the task is on hold', 't0', 't1', 't1', 'server_error')",
            // Run 1: one arrived, one never seen to arrive.
            "INSERT INTO follow_ups (id, run_id, tag, text, from_actor, state, claim_route, claimed_at, accepted_at, offers, created_at) VALUES (1, 1, 'fu-000000000001', 'old, arrived', 'user', 'accepted', 'turn_end', 'c1', 'a1', 1, 'm1')",
            "INSERT INTO follow_ups (id, run_id, tag, text, from_actor, state, claim_route, claimed_at, offers, created_at) VALUES (2, 1, 'fu-000000000002', 'old, not known', 'driver', 'uncertain', 'resume', 'c2', 1, 'm2')",
            // Run 2: A was sent again as A2 (which waits in its place), B waits, C has left, D was never seen to arrive.
            "INSERT INTO follow_ups (id, run_id, tag, text, from_actor, state, claim_route, claimed_at, offers, created_at) VALUES (3, 2, 'fu-00000000000a', 'A', 'user', 'cancelled', 'resume', 'c3', 1, 'm3')",
            "INSERT INTO follow_ups (id, run_id, tag, text, from_actor, state, created_at) VALUES (4, 2, 'fu-00000000000b', 'B', 'driver', 'queued', 'm4')",
            "INSERT INTO follow_ups (id, run_id, tag, text, from_actor, state, claim_route, claimed_at, offers, created_at) VALUES (5, 2, 'fu-00000000000c', 'C', 'user', 'claimed', 'turn_end', 'c5', 1, 'm5')",
            "INSERT INTO follow_ups (id, run_id, tag, text, from_actor, state, claim_route, claimed_at, offers, created_at) VALUES (6, 2, 'fu-00000000000d', 'D', 'user', 'uncertain', 'turn_end', 'c6', 2, 'm6')",
            "INSERT INTO follow_ups (id, run_id, tag, text, from_actor, state, in_place_of, created_at) VALUES (7, 2, 'fu-0000000000a2', 'A', 'user', 'queued', 3, 'm7')",
            "INSERT INTO follow_ups (id, run_id, tag, text, from_actor, state, created_at) VALUES (8, 3, 'fu-00000000000e', 'never left', 'user', 'queued', 'm8')",
            // What was asked for task 1, and for the task of the other project.
            "INSERT INTO ops (id, task_id, run_id, kind, requested_by, payload, state, outcome, started_at, finished_at) VALUES (1, 1, 2, 'start', 'user', '{}', 'succeeded', 'started: ok', 's1', 'f1')",
            "INSERT INTO ops (id, task_id, run_id, kind, requested_by, payload, state, outcome, started_at) VALUES (2, 1, 2, 'resume', 'driver', '{\"tag\":\"fu-00000000000a\",\"offer\":1}', 'unknown', 'outcome_unknown: it did not answer in time', 's2')",
            "INSERT INTO ops (id, task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (3, 1, 2, 'attach', 'user', '{}', 'running', 's3')",
            "INSERT INTO ops (id, task_id, kind, requested_by, payload, state, started_at) VALUES (4, 4, 'start', 'user', '{}', 'running', 's4')",
            "INSERT INTO copies (run_id, claude_session_id, cwd, first_seen_at, note) VALUES (2, 'session-9', '/elsewhere', 'k1', 'bot-hq did nothing to it')",
        ] {
            sqlx::query(sql).execute(db.pool()).await.unwrap_or_else(|failed| panic!("{sql}: {failed}"));
        }
        db
    }

    /// A task's start request that is not over is on its row, with why it
    /// waits; one that is over is only on its page, newest first, with what
    /// came of it. A request's words are passed on as they are.
    #[tokio::test]
    async fn a_start_that_waits_is_on_its_tasks_row_and_every_request_on_its_page() {
        let db = world().await;
        for sql in [
            "INSERT INTO start_requests (id, project, task_id, requested_by, selection, checkout_path, request_op, state, outcome, outcome_text, claim_op, next_check_at, created_at, ended_at) VALUES (1, 'other', 4, 'user', '{}', '/n/other', NULL, 'settled', 'stale', 'on_hold: held', NULL, 'n0', 'c0', 'e0')",
            "INSERT INTO start_requests (id, project, task_id, requested_by, selection, checkout_path, request_op, state, waits_because, wait_text, checks, next_check_at, created_at) VALUES (2, 'other', 4, 'driver', '{\"model\":\"opus\",\"effort\":\"high\"}', '/n/other', 4, 'pending', 'at_capacity', '2 tasks of `other` are running; its limit is 2', 3, 'n1', 'c1')",
        ] {
            sqlx::query(sql).execute(db.pool()).await.unwrap();
        }
        let task = board(&db, "other").await.unwrap().unwrap().tasks.remove(0);
        let waiting = task.start_request.expect("the waiting start is not on its row");
        assert_eq!((waiting.id, waiting.state.as_str(), waiting.by.as_str(), waiting.waits_because.as_deref(), waiting.checks, waiting.next_check_at.as_deref()), (2, "pending", "driver", Some("at_capacity"), 3, Some("n1")));
        assert_eq!((waiting.model.as_deref(), waiting.effort.as_deref(), waiting.request_op), (Some("opus"), Some("high"), Some(4)));
        assert!(board(&db, "pilot").await.unwrap().unwrap().tasks.iter().all(|task| task.start_request.is_none()), "a request was shown under another project");

        sqlx::query("UPDATE start_requests SET state = 'cancelled', cancelled_by = 'user', ended_at = 'e1' WHERE id = 2").execute(db.pool()).await.unwrap();
        assert!(board(&db, "other").await.unwrap().unwrap().tasks[0].start_request.is_none(), "a request that is over is shown as waiting");
        let page = detail(&db, 4).await.unwrap().unwrap();
        let said: Vec<_> = page.start_requests.iter().map(|one| (one.id, one.state.as_str(), one.outcome.as_deref(), one.cancelled_by.as_deref(), one.waits_because.as_deref())).collect();
        assert_eq!(said, [(2, "cancelled", None, Some("user"), None), (1, "settled", Some("stale"), None, None)]);
        assert!(detail(&db, 1).await.unwrap().unwrap().start_requests.is_empty());
    }

    #[tokio::test]
    async fn the_planner_retains_a_driver_start_trust_failure_until_a_later_attempt() {
        let db = world().await;
        sqlx::query("UPDATE ops SET state='failed', outcome='needs_trust: not trusted' WHERE id=4").execute(db.pool()).await.unwrap();
        let task = board(&db,"other").await.unwrap().unwrap().tasks.remove(0);
        assert_eq!(task.trust_failure,Some(4));
        assert!(task.run.is_none());
        sqlx::query("INSERT INTO ops (task_id,kind,requested_by,state,outcome) VALUES (4,'start','user','succeeded','started: verified')").execute(db.pool()).await.unwrap();
        assert!(board(&db,"other").await.unwrap().unwrap().tasks[0].trust_failure.is_none());
    }

    #[tokio::test]
    async fn the_projects_are_listed_with_how_much_of_each_runs() {
        let db = world().await;
        let listed = projects(&db).await.unwrap();
        let short: Vec<_> = listed.iter().map(|p| (p.project.as_str(), p.git_rule.as_deref(), p.max_running, p.tasks, p.running)).collect();
        assert_eq!(short, [("other", None, 3, 1, 0), ("pilot", Some("Never merge."), 2, 3, 1)]);
        assert_eq!((listed[1].user_repo.as_str(), listed[1].checkout_path.as_str(), listed[1].remote_url.as_str()), ("/u/pilot", "/n/pilot", "git@example.invalid:pilot.git"));
    }

    /// A project's tasks, by number, each with its run that goes on, what
    /// waits and what is not known of its messages, and what is not settled.
    #[tokio::test]
    async fn a_projects_tasks_are_read_as_they_stand() {
        let db = world().await;
        assert_eq!(board(&db, "nowhere").await.unwrap(), None);
        let pilot = board(&db, "pilot").await.unwrap().expect("the project is enabled");
        assert_eq!((pilot.project.project.as_str(), pilot.project.tasks, pilot.project.running), ("pilot", 3, 1));
        let rows: Vec<_> = pilot.tasks.iter().map(|t| (t.number, t.title.as_str(), t.status.as_str(), t.hold, t.undecided, t.run.as_ref().map(|run| run.id))).collect();
        assert_eq!(rows, [(1, "A", "running", true, 2, Some(2)), (2, "B", "idea", false, 0, None), (3, "C", "done", false, 0, None)]);

        let first = &pilot.tasks[0];
        assert_eq!((first.id, first.file_path.as_str(), first.status_by.as_deref(), first.status_at.as_deref(), first.problem.as_deref()), (1, "tasks/001-a.md", Some("driver"), Some("t2"), None));
        let unsettled: Vec<_> = first.unsettled.iter().map(|u| (u.op, u.kind.as_str(), u.state.as_str(), u.run, u.started_at.as_deref())).collect();
        assert_eq!(unsettled, [(2, "resume", "unknown", Some(2), Some("s2")), (3, "attach", "running", Some(2), Some("s3"))]);
        let run = first.run.clone().unwrap();
        assert_eq!(
            run,
            RunView {
                account_dir: None,
                model_row: None,
                model_label: None,
                model_asked: None,
                effort_asked: None,
                model_seen: None,
                effort_seen: None,
                model_seen_at: None,
                id: 2,
                name: "bhq-pilot-t1-r2-bbbb".into(),
                session: Some("session-2".into()),
                short: Some("sess2".into()),
                sight: "waiting".into(),
                waiting_for: Some("permission".into()),
                last_seen_at: Some("t3".into()),
                unknown_because: None,
                identity_doubt: None,
                last_alive_sight: Some("waiting".into()),
                last_alive_at: Some("t3".into()),
                refused: vec![],
                attached: true,
                last_line: Some("May I?".into()),
                asking: Some("{\"at\":\"t3\"}".into()),
                started_at: Some("t2".into()),
                ended_at: None,
                worktree_path: Some("/n/pilot/.claude/worktrees/t1".into()),
                branch: Some("task-1".into()),
                base_commit: Some("abc123".into()),
                waiting: 2,
                waits_because: Some("held: the task is on hold".into()),
                on_their_way: 1,
                uncertain: 1,
                copies: 1,
                turn_ends: 5,
                told_turn_ends: 2,
                told_unsure: Some(3),
                failed_turn: Some(FailedTurnView { at: "2026-11-24T12:02:27.164Z".into(), error: "server_error".into(), passing: true, continue_queued: true, continues: 2, api_checks: None }),
                runtime: "claude_code".into(),
                codex: None,
            }
        );
        assert_eq!(pilot.tasks[1].problem.as_deref(), Some("its file is gone: it was tasks/002-b.md"));

        // A start that is under way and has no run yet stands with its task.
        let other = board(&db, "other").await.unwrap().unwrap();
        let unsettled: Vec<_> = other.tasks[0].unsettled.iter().map(|u| (u.op, u.kind.as_str(), u.state.as_str(), u.run)).collect();
        assert_eq!((other.tasks.len(), unsettled, other.tasks[0].run.is_none()), (1, vec![(4, "start", "running", None)], true));

        // Should a task ever have two runs that are not over, it is shown with the newest, the one
        // the runner takes for it; and it is still one task that runs.
        sqlx::query("INSERT INTO runs (id, task_id, name_tag, sight, started_at) VALUES (9, 1, 'bhq-pilot-t1-r3-dddd', 'unknown', 't9')").execute(db.pool()).await.unwrap();
        let twice = board(&db, "pilot").await.unwrap().unwrap();
        assert_eq!((twice.tasks[0].run.as_ref().map(|run| run.id), twice.project.running, projects(&db).await.unwrap()[1].running), (Some(9), 1, 1));
        sqlx::query("DELETE FROM runs WHERE id = 9").execute(db.pool()).await.unwrap();

        // A Codex worker's run: what runs it, and its thread as bot-hq recorded it.
        sqlx::query("INSERT INTO runs (id, task_id, name_tag, sight, started_at, runtime) VALUES (9, 1, 'bhq-pilot-t1-r3-dddd', 'idle', 't9', 'codex')").execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO codex_runs (run_id, home, thread_id, thread_status, dispatch_state, rested_at, removal, created_at) VALUES (9, '/h', 'thread-9', 'idle', 'accepted', 't10', 'worktree_removing', 't9')")
            .execute(db.pool())
            .await
            .unwrap();
        let codex = board(&db, "pilot").await.unwrap().unwrap().tasks[0].run.clone().unwrap();
        assert_eq!((codex.runtime.as_str(), codex.refused.as_slice()), ("codex", ["open".to_string()].as_slice()));
        assert_eq!(
            codex.codex,
            Some(CodexRunView {
                thread: Some("thread-9".into()),
                thread_status: Some("idle".into()),
                dispatch: "accepted".into(),
                rested_at: Some("t10".into()),
                cleanup_doubt: None,
                observe_error: None,
                removal: Some("worktree_removing".into()),
                daemon_lost: None,
                last_commit: None,
                context: None,
            })
        );
        let shown = serde_json::to_value(&codex).unwrap();
        assert_eq!((shown["runtime"].as_str(), shown["codex"]["thread"].as_str()), (Some("codex"), Some("thread-9")));
        assert!(serde_json::to_value(&run).unwrap().get("codex").is_none(), "a Claude Code run shows a Codex thread");
        sqlx::query("DELETE FROM codex_runs WHERE run_id = 9").execute(db.pool()).await.unwrap();
        sqlx::query("DELETE FROM runs WHERE id = 9").execute(db.pool()).await.unwrap();

        // Why a message waits is said only while one waits.
        sqlx::query("UPDATE follow_ups SET state = 'cancelled' WHERE run_id = 2 AND state = 'queued'").execute(db.pool()).await.unwrap();
        let run = board(&db, "pilot").await.unwrap().unwrap().tasks[0].run.clone().unwrap();
        assert_eq!((run.waiting, run.waits_because), (0, None));
    }

    /// What the list shows of a run's session now, and when it was last seen
    /// alive, are read apart: a run whose session is not known now says why,
    /// keeps its last sighting alive as history, and carries what the runner
    /// refuses on that evidence. Why it is not known is passed on only
    /// while it is not known.
    #[tokio::test]
    async fn what_is_seen_now_is_read_apart_from_when_the_session_was_last_seen_alive() {
        let db = world().await;
        let run_of = |db: NativeDb| async move { board(&db, "pilot").await.unwrap().unwrap().tasks[0].run.clone().unwrap() };
        let why = "row_unclear: Claude Code's list shows this session's row with no process id, and not as the stopped row bot-hq wakes a session from: its state is `blocked`, not `done` or `stopped`";
        sqlx::query("UPDATE runs SET sight = 'unknown', unknown_because = ?, waiting_for = NULL, last_alive_sight = 'idle', last_alive_at = 't2a' WHERE id = 2").bind(why).execute(db.pool()).await.unwrap();
        let run = run_of(db.clone()).await;
        assert_eq!((run.sight.as_str(), run.unknown_because.as_deref()), ("unknown", Some(why)));
        assert_eq!((run.last_alive_sight.as_deref(), run.last_alive_at.as_deref(), run.last_seen_at.as_deref()), (Some("idle"), Some("t2a"), Some("t3")));
        assert_eq!(run.refused, ["deliver_now", "stop", "open"]);

        // The list could not be read: nothing is offered that reaches the session.
        sqlx::query("UPDATE runs SET unknown_because = 'registry_unreadable: Claude Code''s list of sessions could not be read' WHERE id = 2").execute(db.pool()).await.unwrap();
        assert_eq!(run_of(db.clone()).await.refused, ["deliver_now", "stop", "open", "remove"]);
        // Gone: a removal ends the run, and nothing else reaches it.
        sqlx::query("UPDATE runs SET sight = 'gone', unknown_because = NULL WHERE id = 2").execute(db.pool()).await.unwrap();
        assert_eq!(run_of(db.clone()).await.refused, ["deliver_now", "stop", "open"]);
        // Seen alive now: nothing is left out, and a reason of an earlier look is not passed on.
        sqlx::query("UPDATE runs SET sight = 'idle', unknown_because = 'row_unclear: of an earlier look' WHERE id = 2").execute(db.pool()).await.unwrap();
        let run = run_of(db.clone()).await;
        assert_eq!((run.refused.len(), run.unknown_because, run.identity_doubt), (0, None, None));
    }

    /// Whether a session is alive and what may be done to it by its short id
    /// are read apart: a session seen alive beside a doubt of its short id is
    /// shown alive, with the doubt, and with every remedy that goes by the
    /// short id left out; one with no process, with a new terminal and a
    /// removal left out; and a doubt of `claude attach` alone takes a new
    /// terminal. A doubt is passed on only beside a sight it can be beside.
    #[tokio::test]
    async fn a_session_seen_alive_with_its_short_id_in_doubt_is_alive_with_what_goes_by_it_left_out() {
        let db = world().await;
        let run_of = |db: NativeDb| async move { board(&db, "pilot").await.unwrap().unwrap().tasks[0].run.clone().unwrap() };
        let shared = "short_id_in_doubt: another session's row in Claude Code's list has the same short id `sess2`";
        sqlx::query("UPDATE runs SET sight = 'idle', waiting_for = NULL, identity_doubt = ? WHERE id = 2").bind(shared).execute(db.pool()).await.unwrap();
        let run = run_of(db.clone()).await;
        assert_eq!((run.sight.as_str(), run.identity_doubt.as_deref()), ("idle", Some(shared)));
        assert_eq!(run.refused, ["deliver_now", "stop", "open", "remove"]);
        sqlx::query("UPDATE runs SET sight = 'no_process' WHERE id = 2").execute(db.pool()).await.unwrap();
        assert_eq!(run_of(db.clone()).await.refused, ["open", "remove"]);
        let attach = "attach_in_doubt: another session's name or id holds the short id `sess2` (`notes`), and `claude attach sess2` could mean that one";
        sqlx::query("UPDATE runs SET sight = 'working', identity_doubt = ? WHERE id = 2").bind(attach).execute(db.pool()).await.unwrap();
        let run = run_of(db.clone()).await;
        assert_eq!((run.refused, run.identity_doubt.as_deref()), (vec!["open".to_string()], Some(attach)));
        // Its own row that does not say, under a short id in doubt: a removal too.
        let why = "row_unclear: its state is `blocked`, not `done` or `stopped`";
        sqlx::query("UPDATE runs SET sight = 'unknown', unknown_because = ?, identity_doubt = ? WHERE id = 2").bind(why).bind(shared).execute(db.pool()).await.unwrap();
        let run = run_of(db.clone()).await;
        assert_eq!((run.refused.len(), run.identity_doubt.as_deref()), (4, Some(shared)));
        // Not beside a session that is gone, nor beside another reason for not knowing.
        sqlx::query("UPDATE runs SET sight = 'gone', unknown_because = NULL WHERE id = 2").execute(db.pool()).await.unwrap();
        let run = run_of(db.clone()).await;
        assert_eq!((run.refused, run.identity_doubt), (vec!["deliver_now".to_string(), "stop".into(), "open".into()], None));
        sqlx::query("UPDATE runs SET sight = 'unknown', unknown_because = 'row_in_doubt: two rows' WHERE id = 2").execute(db.pool()).await.unwrap();
        assert_eq!(run_of(db.clone()).await.identity_doubt, None);
    }

    /// One task, whole: every run, the newest first, each with its messages
    /// as they stand in line and its copies; and what was asked for the
    /// task, the newest first.
    #[tokio::test]
    async fn a_task_is_read_whole() {
        let db = world().await;
        assert_eq!(detail(&db, 99).await.unwrap(), None);
        let read = detail(&db, 1).await.unwrap().expect("the task is there");
        assert_eq!((read.project.as_str(), read.task.number, read.task.undecided, read.task.unsettled.len(), read.task.run.as_ref().map(|run| run.id)), ("pilot", 1, 2, 2, Some(2)));
        assert_eq!(read.runs.iter().map(|r| (r.run.id, r.run.ended_at.as_deref())).collect::<Vec<_>>(), [(2, None), (1, Some("t1"))]);
        assert_eq!(read.runs[0].run, read.task.run.clone().unwrap());
        let line: Vec<_> = read.runs[0].messages.iter().map(|m| (m.tag.as_str(), m.text.as_str(), m.from.as_str(), m.state.as_str(), m.sent_again)).collect();
        assert_eq!(
            line,
            [
                ("fu-00000000000a", "A", "user", "cancelled", false),
                ("fu-0000000000a2", "A", "user", "queued", true),
                ("fu-00000000000b", "B", "driver", "queued", false),
                ("fu-00000000000c", "C", "user", "claimed", false),
                ("fu-00000000000d", "D", "user", "uncertain", false),
            ]
        );
        let left = &read.runs[0].messages[4];
        assert_eq!((left.route.as_deref(), left.offers, left.created_at.as_str(), left.claimed_at.as_deref(), left.accepted_at.as_deref()), (Some("turn_end"), 2, "m6", Some("c6"), None));
        assert_eq!(read.runs[0].copies, [CopyView { session: "session-9".into(), cwd: Some("/elsewhere".into()), first_seen_at: Some("k1".into()), stopped_at: None, note: Some("bot-hq did nothing to it".into()) }]);
        let old: Vec<_> = read.runs[1].messages.iter().map(|m| (m.text.as_str(), m.state.as_str(), m.accepted_at.as_deref())).collect();
        assert_eq!((old, read.runs[1].copies.len()), (vec![("old, arrived", "accepted", Some("a1")), ("old, not known", "uncertain", None)], 0));
        let asked: Vec<_> = read.ops.iter().map(|o| (o.id, o.kind.as_str(), o.by.as_str(), o.state.as_str(), o.outcome.as_deref(), o.run, o.started_at.as_deref(), o.finished_at.as_deref())).collect();
        assert_eq!(
            asked,
            [
                (3, "attach", "user", "running", None, Some(2), Some("s3"), None),
                (2, "resume", "driver", "unknown", Some("outcome_unknown: it did not answer in time"), Some(2), Some("s2"), None),
                (1, "start", "user", "succeeded", Some("started: ok"), Some(2), Some("s1"), Some("f1")),
            ]
        );

        // A run that is over: what never left is still counted, and nothing says why it waits.
        let done = detail(&db, 3).await.unwrap().unwrap();
        assert_eq!((done.task.run.is_none(), done.runs.len(), done.runs[0].run.waiting, done.runs[0].run.waits_because.clone()), (true, 1, 1, None));
    }

    /// Only the newest operations of a task are passed on with it; one that
    /// is not settled stands with the task however old it is.
    /// A message says in which order it was queued (a message that was
    /// sent again stands in its old place in line, and is the newest all
    /// the same), and an operation says what set it going when that was not
    /// somebody's asking.
    #[tokio::test]
    async fn a_message_says_when_it_was_queued_and_an_operation_what_set_it_going() {
        let db = world().await;
        sqlx::query("INSERT INTO ops (id, task_id, run_id, kind, requested_by, payload, state, outcome, started_at, finished_at) VALUES (9, 1, 2, 'deliver_now', 'driver', '{\"trigger\":\"at_rest\",\"message\":\"fu-00000000000b\"}', 'failed', 'not_attempted: left alone', 's9', 'f9')")
            .execute(db.pool())
            .await
            .unwrap();
        let read = detail(&db, 1).await.unwrap().unwrap();
        let live = read.runs.iter().find(|run| run.run.id == 2).unwrap();
        // In line: A, A again in A's place, B, C, D. By queueing: A, B, C, D, A again.
        assert_eq!(live.messages.iter().map(|m| (m.id, m.tag.as_str())).collect::<Vec<_>>(), [(3, "fu-00000000000a"), (7, "fu-0000000000a2"), (4, "fu-00000000000b"), (5, "fu-00000000000c"), (6, "fu-00000000000d")]);
        let triggers: Vec<(i64, Option<&str>)> = read.ops.iter().map(|op| (op.id, op.trigger.as_deref())).collect();
        assert_eq!(triggers, [(9, Some("at_rest")), (3, None), (2, None), (1, None)]);
        // A payload that is no JSON, or names no trigger, names none.
        sqlx::query("UPDATE ops SET payload = 'not json' WHERE id = 9").execute(db.pool()).await.unwrap();
        assert_eq!(detail(&db, 1).await.unwrap().unwrap().ops[0].trigger, None);
    }

    #[tokio::test]
    async fn a_task_with_many_operations_shows_the_newest_and_all_that_is_not_settled() {
        let db = world().await;
        for n in 0..OPS_SHOWN + 5 {
            sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (1, 2, 'resume', 'user', '{}', 'succeeded', ?)").bind(format!("later {n}")).execute(db.pool()).await.unwrap();
        }
        let read = detail(&db, 1).await.unwrap().unwrap();
        let newest: i64 = sqlx::query_scalar("SELECT MAX(id) FROM ops").fetch_one(db.pool()).await.unwrap();
        assert_eq!((read.ops.len() as i64, read.ops[0].id, read.ops.last().unwrap().id), (OPS_SHOWN, newest, newest - OPS_SHOWN + 1));
        assert_eq!(read.task.unsettled.iter().map(|u| u.op).collect::<Vec<_>>(), [2, 3], "an old operation that is not settled was lost with the old ones");
    }

    /// What a screen is sent, as it is sent.
    #[tokio::test]
    async fn what_is_read_is_passed_on_under_its_own_names() {
        let db = world().await;
        let sent = serde_json::to_value(board(&db, "pilot").await.unwrap().unwrap()).unwrap();
        assert_eq!(sent["project"], json!({"project": "pilot", "user_repo": "/u/pilot", "checkout_path": "/n/pilot", "remote_url": "git@example.invalid:pilot.git", "git_rule": "Never merge.", "max_running": 2, "tasks": 3, "running": 1, "archived": 0,
            "paused_at": null, "paused_by": null, "alive": 1, "untold": 0, "to_continue": 0}));
        // A paused project: since when, by whom, and what is still to be confirmed and continued.
        sqlx::query("UPDATE projects_native SET paused_at = '2026-11-24T13:40:00.000Z', paused_by = 'user:all' WHERE project = 'pilot'").execute(db.pool()).await.unwrap();
        sqlx::query("UPDATE runs SET sight = 'unknown', resume_owed = 2 WHERE id = 2").execute(db.pool()).await.unwrap();
        let paused = serde_json::to_value(board(&db, "pilot").await.unwrap().unwrap()).unwrap();
        assert_eq!(
            (&paused["project"]["paused_at"], &paused["project"]["paused_by"], &paused["project"]["alive"], &paused["project"]["untold"], &paused["project"]["to_continue"]),
            (&json!("2026-11-24T13:40:00.000Z"), &json!("user:all"), &json!(0), &json!(1), &json!(1))
        );
        sqlx::query("UPDATE projects_native SET paused_at = NULL, paused_by = NULL").execute(db.pool()).await.unwrap();
        sqlx::query("UPDATE runs SET sight = 'waiting', resume_owed = 0 WHERE id = 2").execute(db.pool()).await.unwrap();
        assert_eq!(sent["tasks"][0]["unsettled"][0], json!({"op": 2, "kind": "resume", "state": "unknown", "run": 2, "started_at": "s2", "settles_retired": false}));
        assert_eq!((&sent["tasks"][0]["run"]["on_their_way"], &sent["tasks"][0]["run"]["waits_because"], &sent["tasks"][1]["run"]), (&json!(1), &json!("held: the task is on hold"), &json!(null)));
        let whole = serde_json::to_value(detail(&db, 1).await.unwrap().unwrap()).unwrap();
        assert_eq!(whole["runs"][0]["messages"][1], json!({"id": 7, "tag": "fu-0000000000a2", "text": "A", "from": "user", "state": "queued", "route": null, "offers": 0, "created_at": "m7", "claimed_at": null, "accepted_at": null, "sent_again": true}));
        assert_eq!(whole["ops"][2], json!({"id": 1, "kind": "start", "by": "user", "state": "succeeded", "outcome": "started: ok", "trigger": null, "run": 2, "started_at": "s1", "finished_at": "f1"}));
    }

    /// What each run's own start asked Claude Code for: read from the start
    /// operation that reserved the run (its payload names the run), never
    /// from a later start that was refused because the run went on.
    #[tokio::test]
    async fn each_run_shows_the_model_and_effort_its_own_start_requested() {
        let db = world().await;
        // Run 2: its start asked for both. A later start, refused because run 2 went on, asked for others and is linked to run 2 too.
        sqlx::query("UPDATE ops SET payload = ? WHERE id = 1").bind(json!({"name": "bhq-pilot-t1-r2-bbbb", "selection": {"model": "opus", "effort": "high"}}).to_string()).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state, outcome) VALUES (1, 2, 'start', 'driver', ?, 'failed', 'already_started: it goes on')")
            .bind(json!({"selection": {"model": "haiku", "effort": "max"}}).to_string()).execute(db.pool()).await.unwrap();
        // Run 1: a start that names no run is linked to it with a lower id than its own, so that
        // neither order nor link alone picks the right one. Its own start asked for an effort and no model.
        sqlx::query("INSERT INTO ops (id, task_id, run_id, kind, requested_by, payload, state, outcome) VALUES (0, 1, 1, 'start', 'driver', ?, 'failed', 'already_started: it goes on')")
            .bind(json!({"selection": {"model": "sonnet", "effort": "medium"}}).to_string()).execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state) VALUES (1, 1, 'start', 'user', ?, 'succeeded')")
            .bind(json!({"name": "bhq-pilot-t1-r1-aaaa", "selection": {"model": null, "effort": "low"}}).to_string()).execute(db.pool()).await.unwrap();
        let runs = detail(&db, 1).await.unwrap().unwrap().runs;
        let requested: Vec<_> = runs.iter().map(|r| (r.run.id, r.requested.clone())).collect();
        assert_eq!(requested, [
            (2, Some(RequestedView { model: Some("opus".into()), effort: Some("high".into()) })),
            (1, Some(RequestedView { model: None, effort: Some("low".into()) })),
        ]);
        let sent = serde_json::to_value(detail(&db, 1).await.unwrap().unwrap()).unwrap();
        assert_eq!((&sent["runs"][0]["requested"], &sent["runs"][1]["requested"]), (&json!({"model": "opus", "effort": "high"}), &json!({"model": null, "effort": "low"})));
    }

    /// A run started before bot-hq saved a selection has none: nothing is
    /// made up for it. A start that saved one with neither field asked for
    /// says so, which is not the same as having saved nothing.
    #[tokio::test]
    async fn a_run_whose_start_saved_no_selection_shows_none() {
        let db = world().await;
        // Run 3's start, from before selections were saved: it names the run and nothing more.
        sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, payload, state) VALUES (3, 3, 'start', 'user', ?, 'succeeded')")
            .bind(json!({"name": "bhq-pilot-t3-r1-cccc"}).to_string()).execute(db.pool()).await.unwrap();
        let read = detail(&db, 3).await.unwrap().unwrap();
        assert_eq!(read.runs[0].requested, None);
        assert_eq!(serde_json::to_value(&read).unwrap()["runs"][0]["requested"], json!(null));
        // Run 2's start in the world has an empty payload; run 1 has no start at all.
        let read = detail(&db, 1).await.unwrap().unwrap();
        assert_eq!(read.runs.iter().map(|r| r.requested.clone()).collect::<Vec<_>>(), [None, None]);

        // Saved, with nothing asked for: both fields are absent, and that is said.
        sqlx::query("UPDATE ops SET payload = ? WHERE run_id = 3").bind(json!({"name": "bhq-pilot-t3-r1-cccc", "selection": {"model": null, "effort": null}}).to_string()).execute(db.pool()).await.unwrap();
        assert_eq!(detail(&db, 3).await.unwrap().unwrap().runs[0].requested, Some(RequestedView { model: None, effort: None }));

        // What cannot be read as a selection is not shown as one.
        for payload in [
            "not json".to_string(),
            json!({"name": "bhq-pilot-t3-r1-cccc", "selection": "opus"}).to_string(),
            json!({"name": "bhq-pilot-t3-r1-cccc", "selection": {"model": 4, "effort": "high"}}).to_string(),
        ] {
            sqlx::query("UPDATE ops SET payload = ? WHERE run_id = 3").bind(&payload).execute(db.pool()).await.unwrap();
            assert_eq!(detail(&db, 3).await.unwrap().unwrap().runs[0].requested, None, "{payload}");
        }
    }

    /// An archived task is on the board as it was, saying when it was
    /// archived and by whom; the project counts it apart and its sessions as
    /// before; its page keeps every run and operation and adds the archive's
    /// history. Another project's tasks are not counted.
    #[tokio::test]
    async fn an_archived_task_is_read_whole_with_its_archive() {
        use crate::native::runner::Actor;
        let db = world().await;
        let before = board(&db, "pilot").await.unwrap().unwrap();
        let page_before = detail(&db, 3).await.unwrap().unwrap();
        assert!(page_before.archive.is_empty() && before.tasks.iter().all(|task| task.archived_at.is_none()));
        assert_eq!(before.project.archived, 0);

        assert_eq!(archive::archive(&db, "pilot", 3, Actor::Driver).await.unwrap().code, "archived");
        let after = board(&db, "pilot").await.unwrap().unwrap();
        assert_eq!((after.project.tasks, after.project.running, after.project.archived), (3, 1, 1));
        let archived = after.tasks.iter().find(|task| task.id == 3).unwrap();
        assert_eq!((archived.status.as_str(), archived.archived_by.as_deref(), archived.archived_at.is_some()), ("done", Some("driver"), true));
        // Everything else of every task reads as before.
        let unarchived = |tasks: &[TaskView]| tasks.iter().cloned().map(|task| TaskView { archived_at: None, archived_by: None, ..task }).collect::<Vec<_>>();
        assert_eq!(unarchived(&after.tasks), unarchived(&before.tasks));
        assert_eq!(projects(&db).await.unwrap().iter().map(|p| (p.project.as_str(), p.archived)).collect::<Vec<_>>(), [("other", 0), ("pilot", 1)]);

        let page = detail(&db, 3).await.unwrap().unwrap();
        assert_eq!((page.runs.len(), page.ops.len()), (page_before.runs.len(), page_before.ops.len()));
        assert_eq!(page.archive.iter().map(|event| (event.action.as_str(), event.by.as_deref(), event.status.as_deref())).collect::<Vec<_>>(), [("archived", Some("driver"), Some("done"))]);
        assert_eq!(serde_json::to_value(&page).unwrap()["archive"][0]["action"], json!("archived"));
    }
}
