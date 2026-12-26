//! The native area's own database: `<data>/.local/native/native.db`.
//!
//! Kept apart from the app's main database on purpose. This area adds no
//! migration there, so a build without the area still boots on the same data.
//!
//! The schema is created in place and stamped with `PRAGMA user_version`. A
//! file stamped by a newer build is refused, not guessed at: the caller shows
//! the area as unavailable and the rest of the app is unaffected.

use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};

/// The schema this build reads and writes.
pub const SCHEMA_VERSION: i64 = 11;

/// What schema 3 makes beside the two columns of `tasks`: a new file and an
/// upgraded one get the same text.
///
/// - `task_archive_events` is the archive's history, never rewritten: each
///   archiving (`archived`) and each restoring (`restored`) with who asked
///   (`user` or `driver`) and when, and each archive that a change of the
///   task's status took away (`reopened`, with the status's own `status_by`,
///   the status it was given and its time). Its id is never an earlier
///   row's (`AUTOINCREMENT`).
/// - **Archived implies done**, held by the database whatever writes the
///   row: a task cannot be made or marked archived unless it is `done`
///   (`archived_requires_done`), and a change of a task's status away from
///   `done` takes its archive away in the same statement, with its line in
///   the history. So a start, a mark of the user's or the Driver's, and an
///   archiving that race are ordered by SQLite's one writer, and whichever
///   comes second sees what the first left.
macro_rules! archive_objects {
    () => {
        r#"
CREATE TABLE IF NOT EXISTS task_archive_events (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id INTEGER NOT NULL REFERENCES tasks(id),
    action  TEXT NOT NULL CHECK (action IN ('archived','restored','reopened')),
    actor   TEXT,
    status  TEXT,
    at      TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS task_archive_events_of_task ON task_archive_events (task_id, id);

CREATE TRIGGER IF NOT EXISTS tasks_archived_requires_done_insert
BEFORE INSERT ON tasks
WHEN NEW.archived_at IS NOT NULL AND NEW.status <> 'done'
BEGIN
    SELECT RAISE(ABORT, 'archived_requires_done');
END;

CREATE TRIGGER IF NOT EXISTS tasks_archived_requires_done
BEFORE UPDATE OF archived_at ON tasks
WHEN NEW.archived_at IS NOT NULL AND NEW.status <> 'done'
BEGIN
    SELECT RAISE(ABORT, 'archived_requires_done');
END;

CREATE TRIGGER IF NOT EXISTS tasks_reopen_leaves_the_archive
AFTER UPDATE OF status ON tasks
WHEN NEW.status <> 'done' AND OLD.archived_at IS NOT NULL
BEGIN
    UPDATE tasks SET archived_at = NULL, archived_by = NULL WHERE id = NEW.id;
    INSERT INTO task_archive_events (task_id, action, actor, status, at)
    VALUES (NEW.id, 'reopened', NEW.status_by, NEW.status, COALESCE(NEW.status_at, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')));
END;
"#
    };
}

/// The core tables of a new file, followed by schema 4’s start requests. Every statement is safe to
/// run again on a database that has it.
///
/// Schema 6 (2026-11-24) adds one column last in `runs` ([`UPGRADE_5_TO_6`]):
/// what puts in doubt the session a command taking the short id alone would
/// reach (`identity_doubt`, `<code>: <words>`), written by each look beside
/// what it shows of the session. Whether a session is alive and what may be
/// done to it by its short id are kept apart. A file at schema 5 or older
/// takes that step with the others it lacks, in one transaction.
///
/// Schema 5 (2026-11-23) adds three columns last in `runs` ([`UPGRADE_4_TO_5`]):
/// why what Claude Code's list shows of the session now is not known
/// (`unknown_because`, beside `sight` = `unknown`), and the last time the
/// session was seen alive and how (`last_alive_sight`, `last_alive_at`),
/// kept apart from `sight` as history. A file at schema 4 or older takes
/// that step with the others it lacks, in one transaction.
///
/// Schema 3 (2026-11-22) adds the archive of done tasks: on a task, when it
/// was archived and by whom (`archived_at`, `archived_by`, last in `tasks`),
/// the history of its archiving (`task_archive_events`), and the triggers
/// that hold "archived implies done" in the database itself
/// ([`archive_objects!`]). A file at schema 2 is brought to it by
/// [`UPGRADE_2_TO_3`], and one at schema 1 by both steps, in one
/// transaction.
///
/// Schema 2 (2026-11-19) adds columns only, and a file at schema 1 is brought
/// to it by [`UPGRADE_1_TO_2`] in one transaction. On a run: the worktree its
/// session was started in (`own_worktree`, written once, when Claude Code's
/// list has shown the session there), how many of its turn ends found no
/// message to hand over (`turn_ends`, and when the last was: `turn_end_at`),
/// and how many of those the project's Driver was told of (`told_turn_ends`
/// for sure; `told_unsure` is the count named in a message whose hand-over is
/// not known). On a `driver_turns` row of bot-hq's own: which runs' turn ends
/// it names (`carries`, as `[[run, count], …]`). A new file has these columns
/// in the place an upgraded one has them: last in their table.
///
/// Until a build with this area has run on real data, schema 1 itself is
/// still changed in place (last: what a `driver_turns` row is known by and
/// what became of handing it over; no data folder had a native database
/// then, looked for on 2026-11-12). From then on a change is a new version,
/// with its own step from the one before.
///
/// `driver_turns` and `driver_requests` are the records of the project
/// Driver (slice 2), which was removed on 2026-12-02. They stay in the
/// schema with whatever rows they hold, and nothing reads or writes them:
/// the schema stays 7, so every build that reads 7 still opens the file. A
/// `driver_requests` row was named by its id from the window, so its id is
/// never an earlier row's (`AUTOINCREMENT`): not after a deletion either.
/// The same holds for a `driver_turns` row. A `driver_turns` row was one
/// turn of a conversation with a project's Driver: a message of the user's
/// known by the id the window gave it (`request`), once in a project; a
/// message of the Driver's known by Codex's own id for it (`item_id`), once
/// in a conversation; `conversation` the keeper's own id of one
/// conversation, `opened` the message that began it, and `delivery` what
/// became of handing a message of the user's to Codex.
///
/// Stored task status is the user's (or the Driver's) word about a task:
/// `idea`, `agreed`, `running`, `done`, `dropped`. What a session is doing
/// right now is observed, kept on its run (`sight`), and never a status.
const SCHEMA: &str = concat!(r#"
CREATE TABLE IF NOT EXISTS projects_native (
    project       TEXT PRIMARY KEY,
    user_repo     TEXT NOT NULL,
    checkout_path TEXT NOT NULL,
    remote_url    TEXT NOT NULL,
    git_rule      TEXT,
    max_running   INTEGER NOT NULL DEFAULT 3,
    created_at    TEXT NOT NULL,
    paused_at     TEXT,
    paused_by     TEXT
);

CREATE TABLE IF NOT EXISTS tasks (
    id         INTEGER PRIMARY KEY,
    project    TEXT NOT NULL,
    number     INTEGER NOT NULL,
    file_path  TEXT NOT NULL,
    title      TEXT NOT NULL,
    status     TEXT NOT NULL CHECK (status IN ('idea','agreed','running','done','dropped')),
    status_by  TEXT,
    status_at  TEXT,
    hold       INTEGER NOT NULL DEFAULT 0,
    problem    TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    archived_at TEXT,
    archived_by TEXT,
    UNIQUE (project, number)
);

CREATE TABLE IF NOT EXISTS runs (
    id                   INTEGER PRIMARY KEY,
    task_id              INTEGER NOT NULL REFERENCES tasks(id),
    name_tag             TEXT NOT NULL UNIQUE,
    claude_session_id    TEXT UNIQUE,
    short_id             TEXT,
    base_commit          TEXT,
    launch_settings_path TEXT,
    transcript_path      TEXT,
    worktree_path        TEXT,
    branch               TEXT,
    sight                TEXT NOT NULL DEFAULT 'unknown'
                         CHECK (sight IN ('working','idle','waiting','no_process','gone','unknown')),
    waiting_for          TEXT,
    attached             INTEGER NOT NULL DEFAULT 0,
    last_line            TEXT,
    asking               TEXT,
    waits_because        TEXT,
    last_seen_at         TEXT,
    started_at           TEXT,
    set_going_at         TEXT,
    ended_at             TEXT,
    own_worktree         TEXT,
    turn_ends            INTEGER NOT NULL DEFAULT 0,
    turn_end_at          TEXT,
    told_turn_ends       INTEGER NOT NULL DEFAULT 0,
    told_unsure          INTEGER,
    unknown_because      TEXT,
    last_alive_sight     TEXT CHECK (last_alive_sight IN ('working','idle','waiting')),
    last_alive_at        TEXT,
    identity_doubt       TEXT,
    failed_turn_at       TEXT,
    failed_turn_error    TEXT,
    retries              INTEGER NOT NULL DEFAULT 0,
    retry_at             TEXT,
    recovered_to         TEXT,
    resume_owed          INTEGER NOT NULL DEFAULT 0,
    account_dir          TEXT,
    model_row            TEXT,
    model_label          TEXT,
    model_asked          TEXT,
    effort_asked         TEXT,
    model_seen           TEXT,
    effort_seen          TEXT,
    model_seen_at        TEXT,
    runtime              TEXT NOT NULL DEFAULT 'claude_code' CHECK (runtime IN ('claude_code','codex'))
);

CREATE TABLE IF NOT EXISTS ops (
    id           INTEGER PRIMARY KEY,
    task_id      INTEGER NOT NULL,
    run_id       INTEGER,
    kind         TEXT NOT NULL CHECK (kind IN ('start','resume','deliver_now','stop','remove','release','attach')),
    requested_by TEXT NOT NULL CHECK (requested_by IN ('user','driver')),
    payload      TEXT,
    state        TEXT NOT NULL CHECK (state IN ('queued','running','succeeded','failed','unknown')),
    outcome      TEXT,
    started_at   TEXT,
    finished_at  TEXT
);

CREATE TABLE IF NOT EXISTS follow_ups (
    id          INTEGER PRIMARY KEY,
    run_id      INTEGER NOT NULL REFERENCES runs(id),
    tag         TEXT NOT NULL UNIQUE,
    text        TEXT NOT NULL,
    from_actor  TEXT NOT NULL CHECK (from_actor IN ('user','driver')),
    state       TEXT NOT NULL CHECK (state IN ('queued','claimed','accepted','uncertain','cancelled')),
    claim_route TEXT CHECK (claim_route IN ('turn_end','resume')),
    claimed_at  TEXT,
    accepted_at TEXT,
    offers      INTEGER NOT NULL DEFAULT 0,
    in_place_of INTEGER REFERENCES follow_ups(id),
    created_at  TEXT NOT NULL,
    by_bot_hq   TEXT
);

CREATE TABLE IF NOT EXISTS copies (
    id                INTEGER PRIMARY KEY,
    run_id            INTEGER NOT NULL,
    claude_session_id TEXT NOT NULL,
    cwd               TEXT,
    first_seen_at     TEXT,
    stopped_at        TEXT,
    note              TEXT
);

CREATE TABLE IF NOT EXISTS driver_turns (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    project       TEXT NOT NULL,
    channel       TEXT NOT NULL,
    role          TEXT NOT NULL,
    text          TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    request       TEXT,
    conversation  TEXT,
    opened        INTEGER NOT NULL DEFAULT 0,
    item_id       TEXT,
    turn_id       TEXT,
    phase         TEXT,
    delivery      TEXT CHECK (delivery IN ('waiting','handing','submitted','not_sent','unknown')),
    delivery_note TEXT,
    carries       TEXT,
    UNIQUE (project, request),
    UNIQUE (project, conversation, item_id)
);

CREATE TABLE IF NOT EXISTS driver_requests (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    project     TEXT NOT NULL,
    host        TEXT NOT NULL,
    native_id   TEXT NOT NULL,
    thread_id   TEXT,
    turn_id     TEXT,
    item_id     TEXT,
    method      TEXT NOT NULL,
    body        TEXT NOT NULL,
    state       TEXT NOT NULL
                CHECK (state IN ('pending','answered_by_user','refused_unattended','unsupported','withdrawn')),
    answer      TEXT,
    sent        TEXT,
    created_at  TEXT NOT NULL,
    shown_at    TEXT,
    answered_at TEXT
);
"#, archive_objects!());

/// The step from schema 1 to schema 2: columns only, each added last in its
/// table. Run in one transaction with the new stamp, so a file is at schema 1
/// as it was or at schema 2 whole.
const UPGRADE_1_TO_2: &str = "
ALTER TABLE runs ADD COLUMN own_worktree TEXT;
ALTER TABLE runs ADD COLUMN turn_ends INTEGER NOT NULL DEFAULT 0;
ALTER TABLE runs ADD COLUMN turn_end_at TEXT;
ALTER TABLE runs ADD COLUMN told_turn_ends INTEGER NOT NULL DEFAULT 0;
ALTER TABLE runs ADD COLUMN told_unsure INTEGER;
ALTER TABLE driver_turns ADD COLUMN carries TEXT;
";

/// The step from schema 2 to schema 3: two columns added last in `tasks`,
/// then [`archive_objects!`]. Run in one transaction with the new stamp. No
/// task is archived by it: an archive is somebody's explicit word.
const UPGRADE_2_TO_3: &str = concat!(
    "
ALTER TABLE tasks ADD COLUMN archived_at TEXT;
ALTER TABLE tasks ADD COLUMN archived_by TEXT;
",
    archive_objects!()
);
/// Schema 4 adds durable launch requests and their indexes.
const UPGRADE_3_TO_4: &str = r#"
CREATE TABLE IF NOT EXISTS start_requests (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    project        TEXT NOT NULL,
    task_id        INTEGER NOT NULL,
    requested_by   TEXT NOT NULL CHECK (requested_by IN ('user','driver')),
    selection      TEXT NOT NULL,
    checkout_path  TEXT NOT NULL,
    request_op     INTEGER,
    state          TEXT NOT NULL CHECK (state IN ('pending','claimed','uncertain','settled','cancelled')),
    waits_because  TEXT,
    wait_text      TEXT,
    checks         INTEGER NOT NULL DEFAULT 0,
    faults         INTEGER NOT NULL DEFAULT 0,
    next_check_at  TEXT NOT NULL,
    claim_op       INTEGER,
    outcome        TEXT,
    outcome_text   TEXT,
    cancelled_by   TEXT CHECK (cancelled_by IN ('user','driver')),
    created_at     TEXT NOT NULL,
    claimed_at     TEXT,
    ended_at       TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS start_requests_open ON start_requests (task_id) WHERE state IN ('pending','claimed','uncertain');
CREATE UNIQUE INDEX IF NOT EXISTS start_requests_claim ON start_requests (claim_op) WHERE claim_op IS NOT NULL;
CREATE INDEX IF NOT EXISTS start_requests_line ON start_requests (project, state, id);
"#;

/// The step from schema 4 to schema 5: three columns added last in `runs`,
/// in one transaction with the new stamp. What a look shows of a session
/// now stays `runs.sight`; beside it, why that is not known when it is not
/// (`unknown_because`), and the last time the session was seen alive and
/// how (`last_alive_sight`, `last_alive_at`): history, kept apart. A new
/// file has them in the same place, in [`SCHEMA`].
///
/// Up to schema 4 a run's `sight` and `last_seen_at` were the last look
/// that said something certain of its session, and when (a look that could
/// not tell wrote neither). So a run whose word is one of a session with a
/// process was last seen alive exactly then, as that: the step writes it so,
/// and the sighting a stuck run had is not lost with the upgrade. Of any
/// other run no sighting alive is on record, and none is made up.
const UPGRADE_4_TO_5: &str = "
ALTER TABLE runs ADD COLUMN unknown_because TEXT;
ALTER TABLE runs ADD COLUMN last_alive_sight TEXT CHECK (last_alive_sight IN ('working','idle','waiting'));
ALTER TABLE runs ADD COLUMN last_alive_at TEXT;
UPDATE runs SET last_alive_sight = sight, last_alive_at = last_seen_at
 WHERE sight IN ('working','idle','waiting') AND last_seen_at IS NOT NULL;
";

/// The step from schema 5 to schema 6: one column added last in `runs`, in
/// one transaction with the new stamp. Beside what a look shows of a
/// session (`sight`, `unknown_because`), what puts in doubt the session a
/// command taking the short id alone would reach (`identity_doubt`). A new
/// file has it in the same place, in [`SCHEMA`].
///
/// No run is given one by the step: none was written before, and none is
/// made up. The next look writes it for each run whose session it sees, as
/// it writes what it shows of the session; until then a run's sight is the
/// last look's too, and the runner reads the list anew whenever a remedy is
/// asked for.
const UPGRADE_5_TO_6: &str = "
ALTER TABLE runs ADD COLUMN identity_doubt TEXT;
";

/// Schema 7 (2026-11-24), all columns added, nothing rewritten.
///
/// On a run:
/// - **A turn that an API error ended** (`failed_turn_at`, bot-hq's clock or
///   the record row's own time; `failed_turn_error`, the kind Claude Code
///   names: `server_error`, `rate_limit`, …). Claude Code fires no `Stop`
///   hook for such a turn, so it is no turn end; it is known from the
///   `StopFailure` hook and from the session's own record. Taken off when
///   the session is set going again. `retries` counts bot-hq's own tries to
///   continue the session since a turn of it last ended well, and
///   `retry_at` is when the next may be made.
/// - **How far the session's own record has been judged for turn ends**
///   (`recovered_to`: the time of the newest `turn_duration` row that was
///   judged, a cursor). A turn end no hook reported (the app was down, or
///   the hook failed) is counted from the record, once. A run is written
///   down with its cursor; a run from before this schema has none, and is
///   given its record's newest row as its cursor with nothing counted.
/// - **Whether a resume owes the session a word to go on** (`resume_owed`):
///   it was stopped in the middle of a turn by a pause of its project.
///
/// On a message: **that bot-hq wrote it itself** (`by_bot_hq`, the reason:
/// `retry_after_api_error`, `resume_after_pause`). `from_actor` keeps the
/// two senders the schema knows; whoever shows a sender shows bot-hq for
/// such a message.
///
/// On a project: **its pause** (`paused_at`, `paused_by`): while it is set
/// nothing of the project is started, woken or delivered.
///
/// And a table, `turn_end_receipts`: **one row for each turn end a hook
/// reported and that was counted** (the run, the prompt id the hook named,
/// bot-hq's time). The prompt id is `NULL` for a hook that named none (an
/// earlier build's) or named what is no id: such a receipt is matched to a
/// row of the record by its time alone. It is what tells a `turn_duration` row of the record
/// that was heard from one that was not, and it is taken away when its row
/// is judged. One per counted hook, so that two hooks between two readings
/// of the record leave two.
const UPGRADE_6_TO_7: &str = "
ALTER TABLE runs ADD COLUMN failed_turn_at TEXT;
ALTER TABLE runs ADD COLUMN failed_turn_error TEXT;
ALTER TABLE runs ADD COLUMN retries INTEGER NOT NULL DEFAULT 0;
ALTER TABLE runs ADD COLUMN retry_at TEXT;
ALTER TABLE runs ADD COLUMN recovered_to TEXT;
ALTER TABLE runs ADD COLUMN resume_owed INTEGER NOT NULL DEFAULT 0;
ALTER TABLE follow_ups ADD COLUMN by_bot_hq TEXT;
ALTER TABLE projects_native ADD COLUMN paused_at TEXT;
ALTER TABLE projects_native ADD COLUMN paused_by TEXT;
";

/// Schema 7's table: a new file and one brought from schema 6 get the same text.
const TURN_END_RECEIPTS: &str = "
CREATE TABLE IF NOT EXISTS turn_end_receipts (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id    INTEGER NOT NULL REFERENCES runs(id),
    prompt_id TEXT,
    heard_at  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS turn_end_receipts_of_run ON turn_end_receipts (run_id, id);
";

/// What a file brought from schema 6 is given for the runs that have not
/// ended and have a turn end counted: the cursor over the session's record
/// at that last counted turn end, and one receipt for it, with no prompt (an
/// earlier build kept none). From there on the record is judged as a run of
/// this build's is ([`crate::native::followups::FollowUps::judge_turn_ends`]):
/// the row of that last counted turn end, written a few seconds after its
/// hook, is known as heard by the receipt, and a turn that ended after it
/// with no hook (while the app was stopped for the very restart that brings
/// this schema, or for an earlier one) is counted. A run with no turn end
/// counted has nothing to judge from: it gets its cursor at its first
/// judging, and nothing before that is counted.
///
/// Measured read-only on the installed schema 6 file on 2026-11-24 (39
/// runs that had not ended, 35 of them with a turn end counted): for 34 the
/// record held exactly one turn's row after the last counted turn end,
/// between 0.006 and 20.03 seconds after it (20: a question kept open to
/// its end); the other held that row, 6.2 seconds after, and one more, 27
/// minutes later, which was the turn end lost to a restart that day.
const SEED_6_TO_7: &str = "
UPDATE runs SET recovered_to = turn_end_at WHERE turn_end_at IS NOT NULL AND ended_at IS NULL;
INSERT INTO turn_end_receipts (run_id, prompt_id, heard_at) SELECT id, NULL, turn_end_at FROM runs WHERE turn_end_at IS NOT NULL AND ended_at IS NULL ORDER BY id;
";

/// Schema 8 (2026-12-02): eight columns added last in `runs`, nothing
/// rewritten, in one transaction with the new stamp. A new file has them in
/// the same place, in [`SCHEMA`].
///
/// On a run, the account and the model its session was started on:
/// - **The config folder** (`account_dir`): `CLAUDE_CONFIG_DIR` as the saved
///   model row stores it, which every `claude` command of the run is given
///   for the whole life of the run (Claude Code keeps its background
///   service, its list of sessions, its records and a checkout's trust per
///   folder). `NULL` is Claude Code's default folder. A run from before this
///   schema is `NULL`, which is true of it: the launcher dropped the variable.
/// - **The saved model row** the start named (`model_row`, its id;
///   `model_label`, its display name at the start, since the row can be
///   renamed or deleted later), `NULL` when the start named none.
/// - **What was asked** of the command line (`model_asked`, `effort_asked`):
///   the row's model name, or the `model` argument; the effort either way.
/// - **What the session's own record shows it runs on** (`model_seen`,
///   `effort_seen`, `model_seen_at`): written by the watcher from the newest
///   real assistant row; `NULL` until the record showed one.
const UPGRADE_7_TO_8: &str = "
ALTER TABLE runs ADD COLUMN account_dir TEXT;
ALTER TABLE runs ADD COLUMN model_row TEXT;
ALTER TABLE runs ADD COLUMN model_label TEXT;
ALTER TABLE runs ADD COLUMN model_asked TEXT;
ALTER TABLE runs ADD COLUMN effort_asked TEXT;
ALTER TABLE runs ADD COLUMN model_seen TEXT;
ALTER TABLE runs ADD COLUMN effort_seen TEXT;
ALTER TABLE runs ADD COLUMN model_seen_at TEXT;
";

/// Schema 9 (2026-12-06): a run's runtime, last in `runs`, and the records
/// of a Codex run ([`CODEX_RUNS`]), in one transaction with the new stamp. A
/// new file has the column in the same place, in [`SCHEMA`]. Every run of an
/// earlier schema is a Claude Code run (`claude_code`), which is true of it.
///
/// **The rollback boundary.** A build that reads schema 8 refuses a file at
/// 9 (as every build refuses a newer stamp): going back to such a build
/// means the database copy taken before the install, and the Codex runs
/// recorded since are not in it.
const UPGRADE_8_TO_9: &str = "
ALTER TABLE runs ADD COLUMN runtime TEXT NOT NULL DEFAULT 'claude_code' CHECK (runtime IN ('claude_code','codex'));
";

/// What a Codex run keeps beside its `runs` row (schema 9). A new file and an
/// upgraded one get the same text.
///
/// - `codex_runs`, one row per Codex run, made in the change that reserves
///   the run: the worker home, the versions the daemon was attested at
///   (`cli_version`, `server_version`), the **generation** of the daemon the
///   last observation was made through (`daemon_generation`, the pid with
///   its boot and start time; a different one means work the old daemon ran
///   may have survived it unlisted), the thread (`thread_id`, persisted
///   before any turn is asked for) and what was last seen of it
///   (`thread_status`, `active_turn`, `observed_at`, `observe_error`), the
///   message being handed over (`dispatch_tag`, its `dispatch_state` and
///   `dispatch_at`: `sending` before the request, `sent` once written,
///   `accepted` on the reply that names its turn, `uncertain` when neither
///   the reply nor the thread's record settles it), when the run came to
///   rest and its subscription was dropped (`rested_at`, `unsubscribed_at`),
///   why its commands cannot be shown stopped (`cleanup_doubt`, `NULL`
///   when they can), and how far its removal got (`removal`:
///   `worktree_removing` once the run was seen quiet and before its worktree
///   is touched, `worktree_removed` once its worktree is gone and its thread
///   is still to be archived; the run ends only once that is confirmed).
/// - `codex_turns`, the receipts of the turns that ended: one row per turn
///   of the thread, so a turn end is counted once whatever reports it twice
///   (`UNIQUE (run_id, thread_id, turn_id)`), with the generation it was
///   seen through.
/// - A run's runtime is fixed when it is made (`runtime_is_fixed`), a
///   `codex_runs` row belongs to a Codex run only (`codex_run_of_codex`), and
///   no two Codex runs share a worktree (`runs_codex_worktree`).
const CODEX_RUNS: &str = r#"
CREATE TABLE IF NOT EXISTS codex_runs (
    run_id            INTEGER PRIMARY KEY REFERENCES runs(id),
    home              TEXT NOT NULL,
    cli_version       TEXT,
    server_version    TEXT,
    daemon_generation TEXT,
    thread_id         TEXT UNIQUE,
    thread_status     TEXT,
    active_turn       TEXT,
    dispatch_tag      TEXT,
    dispatch_state    TEXT NOT NULL DEFAULT 'none'
                      CHECK (dispatch_state IN ('none','sending','sent','accepted','uncertain')),
    dispatch_at       TEXT,
    rested_at         TEXT,
    unsubscribed_at   TEXT,
    observed_at       TEXT,
    observe_error     TEXT,
    cleanup_doubt     TEXT,
    removal           TEXT CHECK (removal IN ('worktree_removing', 'worktree_removed')),
    created_at        TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS codex_turns (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id            INTEGER NOT NULL REFERENCES runs(id),
    thread_id         TEXT NOT NULL,
    turn_id           TEXT NOT NULL,
    status            TEXT NOT NULL CHECK (status IN ('completed','failed','interrupted')),
    client_message_id TEXT,
    error             TEXT,
    daemon_generation TEXT,
    seen_at           TEXT NOT NULL,
    UNIQUE (run_id, thread_id, turn_id)
);

CREATE INDEX IF NOT EXISTS codex_turns_of_run ON codex_turns (run_id, id);
"#;

/// The guards of schema 9 that read a run's `runtime` ([`CODEX_RUNS`]'s last
/// point). Apart from the tables so that an unstamped file is judged by its
/// columns before anything names `runs.runtime`.
const CODEX_GUARDS: &str = r#"
CREATE UNIQUE INDEX IF NOT EXISTS runs_codex_worktree ON runs (worktree_path) WHERE runtime = 'codex';

CREATE TRIGGER IF NOT EXISTS runs_runtime_is_fixed
BEFORE UPDATE OF runtime ON runs
WHEN NEW.runtime IS NOT OLD.runtime
BEGIN
    SELECT RAISE(ABORT, 'runtime_is_fixed');
END;

CREATE TRIGGER IF NOT EXISTS codex_run_of_codex
BEFORE INSERT ON codex_runs
WHEN (SELECT runtime FROM runs WHERE id = NEW.run_id) IS NOT 'codex'
BEGIN
    SELECT RAISE(ABORT, 'codex_run_of_codex');
END;
"#;


/// Schema 10 (2026-12-07): what a Codex worker's turn ends, a daemon's death
/// and a host-run commit leave on record, in one transaction with the new
/// stamp ([`CODEX_10_TABLES`], [`CODEX_10_COLUMNS`], [`BACKFILL_9_TO_10`]).
/// A new file runs the same text after [`CODEX_RUNS`], so the two layouts are
/// the same.
///
/// - `codex_turn_outbox`, one row per counted Codex turn end, made in the
///   transaction that counts it: the event that covers it (`said_count`, its
///   journal key `run-<run>-turn-<said_count>`, and `said_at`), and, once the
///   control journal answered that it holds that key, the journal row's id
///   and `acknowledged_at`. A said row with no acknowledgement is journaled
///   again; an unsaid one is said. `note`: what the event that covers it
///   must also say of this very turn end (the daemon that ran it was lost),
///   kept as written whatever the turn's receipt becomes.
/// - `codex_turns.provisional`: a turn end inferred from the death of the
///   daemon that ran the turn (`interrupted`, `error` naming the death),
///   until the thread's saved history shows that turn; never a checkpoint of
///   that history.
/// - On `codex_runs`: the death of its daemon while it was not at rest
///   (`lost_at`, `lost_because`, `lost_generation`, what the census of what
///   that daemon may have left found, `lost_survivors`; who continued it
///   with Deliver now, and when), and
///   the newest context reading of one of its counted turns (`context_*`,
///   with that turn's id and when it was seen).
/// - `codex_run_losses`, one row per loss of a run's daemon, made in the
///   transaction that records it: when, why, the generation and the census;
///   once the control journal answered that it holds that loss's event, the
///   journal row's id and `told_at`. A loss not told is told again, whatever
///   later losses of the run (the run's `lost_*` hold only the newest).
/// - `codex_commits`, one row per host-run commit of a run's worktree: the
///   message, the branch, the parent, tree and commit it made (written before
///   the branch is moved, so a lost answer can be found again), whether the
///   branch moved, an index left to finalize, and how it ended.
///
/// **The backfill.** A Codex run of schema 9 has one `codex_turns` receipt
/// per counted turn end, so a receipt's rank by id is its count. Those
/// above `told_turn_ends` were counted and never said: each gets an unsaid
/// outbox row, an ended run's included. Those at or below it were said by a
/// build that kept no acknowledgement; they are history, and get none.
const CODEX_10_TABLES: &str = r#"
CREATE TABLE IF NOT EXISTS codex_turn_outbox (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id          INTEGER NOT NULL REFERENCES runs(id),
    thread_id       TEXT NOT NULL,
    turn_id         TEXT NOT NULL,
    count           INTEGER NOT NULL CHECK (count > 0),
    created_at      TEXT NOT NULL,
    said_count      INTEGER CHECK (said_count IS NULL OR said_count >= count),
    said_at         TEXT,
    journal_id      INTEGER,
    acknowledged_at TEXT,
    note            TEXT,
    CHECK ((said_count IS NULL) = (said_at IS NULL)),
    CHECK (acknowledged_at IS NULL OR (said_count IS NOT NULL AND journal_id IS NOT NULL)),
    UNIQUE (run_id, thread_id, turn_id)
);

CREATE INDEX IF NOT EXISTS codex_turn_outbox_open ON codex_turn_outbox (acknowledged_at, run_id, said_count);

CREATE TABLE IF NOT EXISTS codex_commits (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id        INTEGER NOT NULL REFERENCES runs(id),
    requested_by  TEXT NOT NULL CHECK (requested_by IN ('user','driver')),
    message       TEXT NOT NULL,
    branch        TEXT NOT NULL,
    parent        TEXT,
    tree          TEXT,
    commit_hash   TEXT,
    state         TEXT NOT NULL CHECK (state IN ('running','succeeded','failed','unknown')),
    branch_moved  INTEGER NOT NULL DEFAULT 0 CHECK (branch_moved IN (0, 1)),
    index_pending TEXT,
    lock_path     TEXT,
    lock_identity TEXT,
    code          TEXT,
    text          TEXT,
    started_at    TEXT NOT NULL,
    finished_at   TEXT
);

CREATE INDEX IF NOT EXISTS codex_commits_of_run ON codex_commits (run_id, id);

CREATE TABLE IF NOT EXISTS codex_run_losses (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id      INTEGER NOT NULL REFERENCES runs(id),
    lost_at     TEXT NOT NULL,
    because     TEXT NOT NULL,
    generation  TEXT NOT NULL,
    survivors   TEXT NOT NULL,
    journal_id  INTEGER,
    told_at     TEXT,
    CHECK ((journal_id IS NULL) = (told_at IS NULL)),
    UNIQUE (run_id, lost_at)
);
"#;

/// Schema 10's columns, last in `codex_turns` and `codex_runs` ([`CODEX_10_TABLES`]).
const CODEX_10_COLUMNS: &str = r#"
ALTER TABLE codex_turns ADD COLUMN provisional INTEGER NOT NULL DEFAULT 0 CHECK (provisional IN (0, 1));

ALTER TABLE codex_runs ADD COLUMN lost_at TEXT;
ALTER TABLE codex_runs ADD COLUMN lost_because TEXT;
ALTER TABLE codex_runs ADD COLUMN lost_generation TEXT;
ALTER TABLE codex_runs ADD COLUMN lost_survivors TEXT;
ALTER TABLE codex_runs ADD COLUMN lost_continued_by TEXT CHECK (lost_continued_by IN ('user','driver'));
ALTER TABLE codex_runs ADD COLUMN lost_continued_at TEXT;
ALTER TABLE codex_runs ADD COLUMN context_window INTEGER;
ALTER TABLE codex_runs ADD COLUMN context_last_input INTEGER;
ALTER TABLE codex_runs ADD COLUMN context_total INTEGER;
ALTER TABLE codex_runs ADD COLUMN context_turn TEXT;
ALTER TABLE codex_runs ADD COLUMN context_seen_at TEXT;
"#;

/// Schema 10's backfill ([`CODEX_10_TABLES`]): a turn end said again by nothing is never duplicated.
const BACKFILL_9_TO_10: &str = r#"
INSERT OR IGNORE INTO codex_turn_outbox (run_id, thread_id, turn_id, count, created_at)
SELECT ranked.run_id, ranked.thread_id, ranked.turn_id, ranked.rank, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')
  FROM (SELECT run_id, thread_id, turn_id, ROW_NUMBER() OVER (PARTITION BY run_id ORDER BY id) AS rank FROM codex_turns) AS ranked
  JOIN runs r ON r.id = ranked.run_id
 WHERE r.runtime = 'codex' AND ranked.rank > r.told_turn_ends AND ranked.rank <= r.turn_ends;
"#;

/// How many columns schema 11's `reviews` and `review_outbox` have.
const REVIEW_COLUMNS: i64 = 36;
const REVIEW_OUTBOX_COLUMNS: i64 = 5;

/// Schema 11: reviews on call, and the outbox that says each one's end.
///
/// - `reviews` is one review of a project's work by a reviewer model on the
///   worker daemon. `request_id` is the caller's, unique within the project,
///   with the hash of the request it named (`request_sha256`): the same id with
///   another request is refused, and a retry gets the first review back with
///   the pins it was given then (`target`, JSON: what was asked and the
///   commits and blobs it was pinned to). Its state goes `queued` →
///   `preparing` (the snapshot) → `dispatching` (the thread is written before
///   its turn is asked for) → `running` (the turn) → `stopping` (an interrupt
///   was sent) → one ending, and an ending is final (`reviews_end_is_final`).
///   Only a `completed` review has findings, and only a `completed` one can be
///   delivered to a run.
/// - `review_outbox` holds each ending until the app's journal has it: written
///   in the transaction that ends the review, said, then acknowledged with the
///   journal row that holds it.
const REVIEWS_11: &str = r#"
CREATE TABLE IF NOT EXISTS reviews (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    project            TEXT NOT NULL,
    request_id         TEXT NOT NULL,
    request_sha256     TEXT NOT NULL,
    requested_by       TEXT NOT NULL CHECK (requested_by IN ('user','driver')),
    target             TEXT NOT NULL,
    model_row          TEXT NOT NULL,
    model              TEXT NOT NULL,
    home               TEXT NOT NULL,
    effort             TEXT,
    prior_review_id    INTEGER REFERENCES reviews(id),
    state              TEXT NOT NULL CHECK (state IN ('queued','preparing','dispatching','running','stopping','completed','invalid_output','snapshot_altered','failed','timed_out','interrupted','cancelled')),
    because            TEXT,
    deadline_secs      INTEGER NOT NULL CHECK (deadline_secs BETWEEN 60 AND 1200),
    snapshot_path      TEXT,
    snapshot_sha256    TEXT,
    daemon_generation  TEXT,
    thread_id          TEXT,
    turn_id            TEXT,
    created_at         TEXT NOT NULL,
    dispatched_at      TEXT,
    deadline_at        TEXT,
    stop_asked_at      TEXT,
    ended_at           TEXT,
    summary            TEXT,
    coverage           TEXT,
    findings           TEXT,
    prior_findings     TEXT,
    cut                INTEGER NOT NULL DEFAULT 0 CHECK (cut IN (0, 1)),
    raw                TEXT,
    error              TEXT,
    delivered_task     INTEGER,
    delivered_run      INTEGER,
    delivered_by       TEXT CHECK (delivered_by IN ('user','driver')),
    delivered_at       TEXT,
    delivery_follow_up TEXT,
    CHECK ((ended_at IS NULL) = (state IN ('queued','preparing','dispatching','running','stopping'))),
    CHECK (state <> 'completed' OR findings IS NOT NULL),
    CHECK (findings IS NULL OR state = 'completed'),
    CHECK (turn_id IS NULL OR thread_id IS NOT NULL),
    CHECK ((delivered_at IS NULL) = (delivered_run IS NULL)),
    CHECK (delivered_at IS NULL OR state = 'completed'),
    UNIQUE (project, request_id)
);

CREATE INDEX IF NOT EXISTS reviews_open ON reviews (state) WHERE ended_at IS NULL;

CREATE TRIGGER IF NOT EXISTS reviews_end_is_final
BEFORE UPDATE OF state ON reviews
WHEN OLD.ended_at IS NOT NULL AND NEW.state IS NOT OLD.state
BEGIN
    SELECT RAISE(ABORT, 'a review that ended is not started again');
END;

CREATE TABLE IF NOT EXISTS review_outbox (
    review_id       INTEGER PRIMARY KEY REFERENCES reviews(id),
    state           TEXT NOT NULL,
    created_at      TEXT NOT NULL,
    journal_id      INTEGER,
    acknowledged_at TEXT,
    CHECK ((journal_id IS NULL) = (acknowledged_at IS NULL))
);
"#;

/// The time as this database stores it: UTC, RFC 3339, to the millisecond.
pub fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Create `dir` (and any missing parent) for this user only. The area keeps its
/// database, its launch files and its socket in such directories.
pub(crate) fn private_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
        // An existing directory keeps its mode through `create`; make it ours.
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("making {} private", dir.display()))?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(())
}

/// How [`stamp_of`] reads an existing file.
#[derive(Clone, Copy)]
enum Look {
    /// The file alone: no lock is taken and nothing is created beside it.
    FileOnly,
    /// As a reader would see it, with what a journal beside it still holds.
    /// The connection can write neither the database nor the journal; for a
    /// write-ahead log SQLite may create its index file (`-shm`).
    ThroughJournal,
}

/// The schema stamp of an existing file, read through a connection that
/// cannot write to it.
async fn stamp_of(path: &Path, look: Look) -> Result<i64> {
    use sqlx::{ConnectOptions, Connection};
    let mut conn = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .immutable(matches!(look, Look::FileOnly))
        .connect()
        .await
        .with_context(|| format!("opening {} to read its schema version", path.display()))?;
    let found = sqlx::query_scalar("PRAGMA user_version").fetch_one(&mut conn).await.with_context(|| {
        let how = match look {
            Look::FileOnly => "from the file alone",
            Look::ThroughJournal => "through the journal beside it",
        };
        format!("reading the schema version of {} {how}", path.display())
    });
    conn.close().await.ok();
    found
}

/// Whether a write-ahead log or a rollback journal sits beside `path`: changes
/// a writer has not yet folded into the file itself.
fn journal_beside(path: &Path) -> bool {
    ["-wal", "-journal"].iter().any(|suffix| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        Path::new(&name).exists()
    })
}

/// A new file (0), this build's schema, and every older schema (1 to 9,
/// which this build brings to its own) pass; anything else was written by
/// another build.
fn refuse_unless_supported(found: i64) -> Result<()> {
    if (0..=SCHEMA_VERSION).contains(&found) {
        return Ok(());
    }
    bail!(
        "the native database is at schema {found}; this build reads schema {SCHEMA_VERSION}. \
         It was written by another build and is left as it is."
    )
}

#[derive(Clone)]
pub struct NativeDb {
    pool: SqlitePool,
    /// Held by whoever is closing the database, so there is one closer at a time.
    closing: std::sync::Arc<tokio::sync::Mutex<()>>,
}

impl NativeDb {
    /// Where the database lives under the app's `.local` directory.
    pub fn file_under(local_dir: &Path) -> PathBuf {
        local_dir.join("native").join("native.db")
    }

    /// Open the database at `path`, creating its directory, the file and the
    /// schema when missing.
    pub async fn open(path: &Path) -> Result<Self> {
        Self::open_with(path, |pool| pool).await
    }

    /// [`Self::open`], where `watched` may add to the pool what the app watches
    /// it by: this area does not know of it.
    pub async fn open_with(path: &Path, watched: impl FnOnce(SqlitePoolOptions) -> SqlitePoolOptions) -> Result<Self> {
        let dir = path.parent().context("the native database path has no directory")?;
        private_dir(dir)?;
        // An existing file is judged through a connection that cannot write,
        // before the one below can change its journal mode. With nothing
        // beside it the file alone is the whole truth and is read untouched.
        // With a journal beside it the file alone may be part way through a
        // checkpoint, so it is read as a reader sees it.
        let exists = path.try_exists().with_context(|| format!("looking for {}", path.display()))?;
        if exists {
            let look = if journal_beside(path) { Look::ThroughJournal } else { Look::FileOnly };
            refuse_unless_supported(stamp_of(path, look).await?)?;
        }
        let opts = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));
        let pool = watched(SqlitePoolOptions::new().max_connections(4))
            .connect_with(opts)
            .await
            .with_context(|| format!("opening the native database at {}", path.display()))?;
        Self::prepare(pool).await
    }

    /// An in-memory database with the schema, for tests.
    pub async fn memory() -> Result<Self> {
        let opts = SqliteConnectOptions::from_str("sqlite::memory:")?.foreign_keys(true);
        // One connection, never retired: the database lives in it.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(opts)
            .await?;
        Self::prepare(pool).await
    }

    /// Open or upgrade the versioned planner database.
    async fn prepare(pool: SqlitePool) -> Result<Self> {
        let found: i64 = sqlx::query_scalar("PRAGMA user_version")
            .fetch_one(&pool)
            .await
            .context("reading the native schema version")?;
        if found == SCHEMA_VERSION {
            return Ok(Self { pool, closing: Default::default() });
        }
        // `open` has already judged an existing file; this second look covers
        // an in-memory database and a file that changed in between.
        if let Err(refusal) = refuse_unless_supported(found) {
            pool.close().await;
            return Err(refusal);
        }
        // A file at schema 1 to 10 takes every step up to this schema and the new stamp in one
        // transaction: it stays at the schema it had, as it was, or is at this schema whole.
        if (1..=10).contains(&found) {
            let mut tx = pool.begin().await.context("starting the step to native schema 11")?;
            if found == 1 {
                sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(UPGRADE_1_TO_2)).await.context("adding native schema 2's columns")?;
            }
            if found <= 2 {
                sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(UPGRADE_2_TO_3)).await.context("adding native schema 3's archive")?;
            }
            if found <= 3 {
                sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(UPGRADE_3_TO_4)).await.context("adding native schema 4's start requests")?;
            }
            if found <= 4 {
                sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(UPGRADE_4_TO_5)).await.context("adding native schema 5's columns of a run")?;
            }
            if found <= 5 {
                sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(UPGRADE_5_TO_6)).await.context("adding native schema 6's column of a run")?;
            }
            if found <= 6 {
                sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(UPGRADE_6_TO_7)).await.context("adding native schema 7's columns")?;
                sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(TURN_END_RECEIPTS)).await.context("adding native schema 7's receipts of turn ends")?;
                sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(SEED_6_TO_7)).await.context("giving the runs of native schema 6 their cursors and receipts")?;
            }
            if found <= 7 {
                sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(UPGRADE_7_TO_8)).await.context("adding native schema 8's columns of a run")?;
            }
            if found <= 8 {
                sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(UPGRADE_8_TO_9)).await.context("adding native schema 9's runtime of a run")?;
                sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(CODEX_RUNS)).await.context("adding native schema 9's records of Codex runs")?;
                sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(CODEX_GUARDS)).await.context("adding native schema 9's guards of Codex runs")?;
            }
            if found <= 9 {
                sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(CODEX_10_TABLES)).await.context("adding native schema 10's outbox and commits of Codex runs")?;
                sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(CODEX_10_COLUMNS)).await.context("adding native schema 10's losses and context of Codex runs")?;
                sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(BACKFILL_9_TO_10)).await.context("putting native schema 9's unsaid turn ends in the outbox for schema 10")?;
            }
            // `CREATE … IF NOT EXISTS` would keep a `reviews` no build of this area made: the step
            // is refused instead, whole.
            let theirs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE name IN ('reviews', 'review_outbox', 'reviews_open', 'reviews_end_is_final')")
                .fetch_one(&mut *tx)
                .await
                .context("looking for native schema 11's reviews")?;
            if theirs != 0 {
                bail!("the native database at schema {found} already has a table or trigger of schema 11's reviews: the step to schema 11 is not taken");
            }
            sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(REVIEWS_11)).await.context("adding native schema 11's reviews")?;
            sqlx::query(&format!("PRAGMA user_version = {SCHEMA_VERSION}")).execute(&mut *tx).await.context("stamping native schema 11")?;
            tx.commit().await.context("saving the step to native schema 11")?;
            return Ok(Self { pool, closing: Default::default() });
        }
        // The stamp is written with the tables, so a stamped file is whole. An
        // unstamped file that already has some of them is not a state this
        // code leaves behind; if one turns up it is simply finished here.
        let mut tx = pool.begin().await.context("starting the native schema")?;
        // Through the executor's own method, which hands back a future that is `Send` as it
        // stands. `raw_sql(..).execute(..)` is an `async fn` over any executor, and its future
        // is not found `Send` by whoever opens the database from a task of its own.
        sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(SCHEMA)).await.context("creating the native schema")?;
        sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(UPGRADE_3_TO_4)).await.context("creating native start requests")?;
        sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(TURN_END_RECEIPTS)).await.context("creating native receipts of turn ends")?;
        sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(CODEX_RUNS)).await.context("creating native records of Codex runs")?;
        // `CREATE TABLE IF NOT EXISTS` leaves a table that is there as it is. An unstamped file
        // whose tables have an older layout would be stamped as this schema without its
        // columns: it is refused instead, and nothing of this transaction is kept.
        let there: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM pragma_table_info('runs') WHERE name IN ('own_worktree', 'turn_ends', 'turn_end_at', 'told_turn_ends', 'told_unsure', 'unknown_because', 'last_alive_sight', 'last_alive_at', 'identity_doubt', 'failed_turn_at', 'failed_turn_error', 'retries', 'retry_at', 'recovered_to', 'resume_owed', 'account_dir', 'model_row', 'model_label', 'model_asked', 'effort_asked', 'model_seen', 'effort_seen', 'model_seen_at', 'runtime'))
                  + (SELECT COUNT(*) FROM pragma_table_info('turn_end_receipts') WHERE name IN ('id', 'run_id', 'prompt_id', 'heard_at'))
                  + (SELECT COUNT(*) FROM pragma_table_info('follow_ups') WHERE name = 'by_bot_hq')
                  + (SELECT COUNT(*) FROM pragma_table_info('projects_native') WHERE name IN ('paused_at', 'paused_by'))
                  + (SELECT COUNT(*) FROM pragma_table_info('driver_turns') WHERE name = 'carries')
                  + (SELECT COUNT(*) FROM pragma_table_info('tasks') WHERE name IN ('archived_at', 'archived_by'))
                  + (SELECT COUNT(*) FROM pragma_table_info('codex_runs') WHERE name IN ('run_id', 'home', 'cli_version', 'server_version', 'daemon_generation', 'thread_id', 'thread_status', 'active_turn', 'dispatch_tag', 'dispatch_state', 'dispatch_at', 'rested_at', 'unsubscribed_at', 'observed_at', 'observe_error', 'cleanup_doubt', 'removal', 'created_at'))
                  + (SELECT COUNT(*) FROM pragma_table_info('codex_turns') WHERE name IN ('id', 'run_id', 'thread_id', 'turn_id', 'status', 'client_message_id', 'error', 'daemon_generation', 'seen_at'))
                  + (SELECT COUNT(*) FROM pragma_table_info('start_requests') WHERE name IN ('id', 'project', 'task_id', 'requested_by', 'selection', 'checkout_path', 'request_op', 'state', 'waits_because', 'wait_text', 'checks', 'faults', 'next_check_at', 'claim_op', 'outcome', 'outcome_text', 'cancelled_by', 'created_at', 'claimed_at', 'ended_at'))",
        )
        .fetch_one(&mut *tx)
        .await
        .context("looking at the native schema's columns")?;
        if there != 81 {
            drop(tx);
            pool.close().await;
            bail!("the native database has no schema stamp and tables of an older layout than schema {SCHEMA_VERSION}: it is left as it is");
        }
        sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(CODEX_GUARDS)).await.context("creating native guards of Codex runs")?;
        // Schema 10's columns are added once: a file that has none of them takes them, one that
        // has every one of them keeps them, and one with some of them is refused as above.
        let tenth: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM pragma_table_info('codex_turns') WHERE name = 'provisional')
                  + (SELECT COUNT(*) FROM pragma_table_info('codex_runs') WHERE name IN ('lost_at', 'lost_because', 'lost_generation', 'lost_survivors', 'lost_continued_by', 'lost_continued_at', 'context_window', 'context_last_input', 'context_total', 'context_turn', 'context_seen_at'))",
        )
        .fetch_one(&mut *tx)
        .await
        .context("looking at native schema 10's columns")?;
        match tenth {
            0 => {
                sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(CODEX_10_COLUMNS)).await.context("creating native schema 10's columns of Codex runs")?;
            }
            12 => {}
            _ => {
                drop(tx);
                pool.close().await;
                bail!("the native database has no schema stamp and some of schema {SCHEMA_VERSION}'s columns: it is left as it is");
            }
        }
        sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(CODEX_10_TABLES)).await.context("creating native records of Codex outboxes and commits")?;
        sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(BACKFILL_9_TO_10)).await.context("putting unsaid turn ends in the outbox")?;
        // Schema 11's reviews: none, or all of the columns a new file has.
        let eleventh: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM pragma_table_info('reviews')) * 100 + (SELECT COUNT(*) FROM pragma_table_info('review_outbox'))",
        )
        .fetch_one(&mut *tx)
        .await
        .context("looking at native schema 11's reviews")?;
        if eleventh != 0 && eleventh != REVIEW_COLUMNS * 100 + REVIEW_OUTBOX_COLUMNS {
            drop(tx);
            pool.close().await;
            bail!("the native database has no schema stamp and reviews of another layout than schema {SCHEMA_VERSION}'s: it is left as it is");
        }
        sqlx::Executor::execute(&mut *tx, sqlx::raw_sql(REVIEWS_11)).await.context("creating native reviews")?;
        sqlx::query(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))
            .execute(&mut *tx)
            .await
            .context("stamping the native schema")?;
        tx.commit().await.context("saving the native schema")?;
        Ok(Self { pool, closing: Default::default() })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Begin a change: a transaction that is going to write.
    ///
    /// It takes the database's one writer's place as it begins, and waits for
    /// that place as long as a connection waits for a lock at all. A plain
    /// transaction (`pool().begin()`) takes the place at its first write, and
    /// one that has read by then is not let wait: SQLite turns it away at
    /// once when another connection is writing, or has written since that
    /// read ("database is locked"). With several connections that happens to
    /// any change that reads before it writes, now and then.
    ///
    /// What only reads begins plainly: it never asks for the writer's place.
    pub async fn begin_writing(&self) -> sqlx::Result<sqlx::Transaction<'static, sqlx::Sqlite>> {
        self.pool.begin_with("BEGIN IMMEDIATE").await
    }

    /// Close the database for every holder of it: each connection in turn, so
    /// the last one folds the write-ahead log into the file and removes it.
    ///
    /// Safe to call from several places at once (one closes, the others wait
    /// and find it done) and while the database is in use: work in flight is
    /// waited for, and whoever asks for a connection after that is refused
    /// with sqlx's `PoolClosed`. Callers should still stop their own work
    /// first; a query refused mid-way is theirs to handle.
    ///
    /// `Pool::close` alone does not leave the file whole (sqlx 0.8.6, measured
    /// here): a connection on its way back to the pool when the close starts
    /// can be left open in the idle queue. So every connection is taken first,
    /// and the pool is marked closed while all of them are held.
    pub async fn close(&self) {
        let _one_closer = self.closing.lock().await;
        if self.pool.is_closed() {
            return;
        }
        let mut held = Vec::new();
        for _ in 0..self.pool.options().get_max_connections() {
            match self.pool.acquire().await {
                Ok(conn) => held.push(conn),
                // Someone kept a connection past the pool's own wait. Close
                // what there is; `Pool::close` below waits for the rest.
                Err(_) => break,
            }
        }
        // `Pool::close` marks the pool closed when called, before it is
        // awaited: from here nobody else is given a connection.
        let rest = self.pool.close();
        for conn in held {
            let _ = conn.close().await;
        }
        rest.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Schema 1 as the builds up to 2026-11-19 made it: what an upgrade starts from.
    const SCHEMA_1: &str = r#"
CREATE TABLE IF NOT EXISTS projects_native (
    project       TEXT PRIMARY KEY,
    user_repo     TEXT NOT NULL,
    checkout_path TEXT NOT NULL,
    remote_url    TEXT NOT NULL,
    git_rule      TEXT,
    max_running   INTEGER NOT NULL DEFAULT 3,
    created_at    TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tasks (
    id         INTEGER PRIMARY KEY,
    project    TEXT NOT NULL,
    number     INTEGER NOT NULL,
    file_path  TEXT NOT NULL,
    title      TEXT NOT NULL,
    status     TEXT NOT NULL CHECK (status IN ('idea','agreed','running','done','dropped')),
    status_by  TEXT,
    status_at  TEXT,
    hold       INTEGER NOT NULL DEFAULT 0,
    problem    TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (project, number)
);

CREATE TABLE IF NOT EXISTS runs (
    id                   INTEGER PRIMARY KEY,
    task_id              INTEGER NOT NULL REFERENCES tasks(id),
    name_tag             TEXT NOT NULL UNIQUE,
    claude_session_id    TEXT UNIQUE,
    short_id             TEXT,
    base_commit          TEXT,
    launch_settings_path TEXT,
    transcript_path      TEXT,
    worktree_path        TEXT,
    branch               TEXT,
    sight                TEXT NOT NULL DEFAULT 'unknown'
                         CHECK (sight IN ('working','idle','waiting','no_process','gone','unknown')),
    waiting_for          TEXT,
    attached             INTEGER NOT NULL DEFAULT 0,
    last_line            TEXT,
    asking               TEXT,
    waits_because        TEXT,
    last_seen_at         TEXT,
    started_at           TEXT,
    set_going_at         TEXT,
    ended_at             TEXT
);

CREATE TABLE IF NOT EXISTS ops (
    id           INTEGER PRIMARY KEY,
    task_id      INTEGER NOT NULL,
    run_id       INTEGER,
    kind         TEXT NOT NULL CHECK (kind IN ('start','resume','deliver_now','stop','remove','release','attach')),
    requested_by TEXT NOT NULL CHECK (requested_by IN ('user','driver')),
    payload      TEXT,
    state        TEXT NOT NULL CHECK (state IN ('queued','running','succeeded','failed','unknown')),
    outcome      TEXT,
    started_at   TEXT,
    finished_at  TEXT
);

CREATE TABLE IF NOT EXISTS follow_ups (
    id          INTEGER PRIMARY KEY,
    run_id      INTEGER NOT NULL REFERENCES runs(id),
    tag         TEXT NOT NULL UNIQUE,
    text        TEXT NOT NULL,
    from_actor  TEXT NOT NULL CHECK (from_actor IN ('user','driver')),
    state       TEXT NOT NULL CHECK (state IN ('queued','claimed','accepted','uncertain','cancelled')),
    claim_route TEXT CHECK (claim_route IN ('turn_end','resume')),
    claimed_at  TEXT,
    accepted_at TEXT,
    offers      INTEGER NOT NULL DEFAULT 0,
    in_place_of INTEGER REFERENCES follow_ups(id),
    created_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS copies (
    id                INTEGER PRIMARY KEY,
    run_id            INTEGER NOT NULL,
    claude_session_id TEXT NOT NULL,
    cwd               TEXT,
    first_seen_at     TEXT,
    stopped_at        TEXT,
    note              TEXT
);

CREATE TABLE IF NOT EXISTS driver_turns (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    project       TEXT NOT NULL,
    channel       TEXT NOT NULL,
    role          TEXT NOT NULL,
    text          TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    request       TEXT,
    conversation  TEXT,
    opened        INTEGER NOT NULL DEFAULT 0,
    item_id       TEXT,
    turn_id       TEXT,
    phase         TEXT,
    delivery      TEXT CHECK (delivery IN ('waiting','handing','submitted','not_sent','unknown')),
    delivery_note TEXT,
    UNIQUE (project, request),
    UNIQUE (project, conversation, item_id)
);

CREATE TABLE IF NOT EXISTS driver_requests (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    project     TEXT NOT NULL,
    host        TEXT NOT NULL,
    native_id   TEXT NOT NULL,
    thread_id   TEXT,
    turn_id     TEXT,
    item_id     TEXT,
    method      TEXT NOT NULL,
    body        TEXT NOT NULL,
    state       TEXT NOT NULL
                CHECK (state IN ('pending','answered_by_user','refused_unattended','unsupported','withdrawn')),
    answer      TEXT,
    sent        TEXT,
    created_at  TEXT NOT NULL,
    shown_at    TEXT,
    answered_at TEXT
);
"#;

    async fn version(db: &NativeDb) -> i64 {
        sqlx::query_scalar("PRAGMA user_version").fetch_one(db.pool()).await.unwrap()
    }

    /// The whole schema as SQLite holds it, in a stable order.
    async fn schema_text(db: &NativeDb) -> String {
        let rows: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT name, sql FROM sqlite_master ORDER BY type, name")
                .fetch_all(db.pool())
                .await
                .unwrap();
        rows.into_iter()
            .map(|(name, sql)| format!("{name}: {}", sql.unwrap_or_default()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    async fn task(db: &NativeDb, project: &str, number: i64, status: &str) -> Result<i64, sqlx::Error> {
        sqlx::query(
            "INSERT INTO tasks (project, number, file_path, title, status, created_at, updated_at)
             VALUES (?, ?, ?, 'a title', ?, ?, ?)",
        )
        .bind(project)
        .bind(number)
        .bind(format!("tasks/{number:03}-a-title.md"))
        .bind(status)
        .bind(now())
        .bind(now())
        .execute(db.pool())
        .await
        .map(|done| done.last_insert_rowid())
    }

    async fn run(db: &NativeDb, task_id: i64, name_tag: &str) -> Result<i64, sqlx::Error> {
        sqlx::query("INSERT INTO runs (task_id, name_tag) VALUES (?, ?)")
            .bind(task_id)
            .bind(name_tag)
            .execute(db.pool())
            .await
            .map(|done| done.last_insert_rowid())
    }

    /// A change that reads before it writes is not turned away because
    /// another connection wrote in the meantime: it holds the writer's place
    /// from its beginning, and the other write waits until it is done. What it
    /// is for is shown first, on the same file: a plain transaction that has
    /// read is turned away at once.
    #[tokio::test]
    async fn a_change_that_reads_first_is_not_turned_away_by_a_write_in_between() {
        const A_PROJECT: &str = "INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES (?, '/u/p', '/n/p', 'git@example.invalid:p.git', 'then')";
        const HOW_MANY: &str = "SELECT COUNT(*) FROM projects_native";
        let dir = tempfile::tempdir().unwrap();
        let db = NativeDb::open(&NativeDb::file_under(dir.path())).await.unwrap();

        // A plain transaction has read; another connection writes; its own write is refused, and not after a wait.
        let mut plain = db.pool().begin().await.unwrap();
        let _: i64 = sqlx::query_scalar(HOW_MANY).fetch_one(&mut *plain).await.unwrap();
        sqlx::query(A_PROJECT).bind("one").execute(db.pool()).await.unwrap();
        let asked = std::time::Instant::now();
        let refused = sqlx::query(A_PROJECT).bind("two").execute(&mut *plain).await.expect_err("a plain transaction that had read wrote after another connection's write");
        assert!(refused.to_string().contains("database is locked"), "{refused}");
        assert!(asked.elapsed() < Duration::from_secs(2), "it was refused only after {:?}", asked.elapsed());
        plain.rollback().await.unwrap();

        // A change has read; another connection's write waits for it; the change's own write lands, and then the other.
        let mut change = db.begin_writing().await.unwrap();
        let before: i64 = sqlx::query_scalar(HOW_MANY).fetch_one(&mut *change).await.unwrap();
        let other = {
            let db = db.clone();
            tokio::spawn(async move { sqlx::query(A_PROJECT).bind("three").execute(db.pool()).await })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!other.is_finished(), "another connection wrote while a change that had read was under way");
        sqlx::query(A_PROJECT).bind("four").execute(&mut *change).await.expect("the change's own write");
        change.commit().await.unwrap();
        other.await.unwrap().expect("the write that waited");
        let after: i64 = sqlx::query_scalar(HOW_MANY).fetch_one(db.pool()).await.unwrap();
        assert_eq!((before, after), (1, 3));
    }

    #[tokio::test]
    async fn opens_twice_without_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        assert_eq!(path, dir.path().join("native").join("native.db"));

        let first = NativeDb::open(&path).await.expect("first open");
        assert_eq!(version(&first).await, SCHEMA_VERSION);
        let schema = schema_text(&first).await;
        for table in
            ["projects_native", "tasks", "runs", "ops", "follow_ups", "copies", "driver_turns", "driver_requests"]
        {
            assert!(schema.contains(&format!("{table}: CREATE TABLE")), "missing table {table}");
        }
        let id = task(&first, "pilot", 1, "idea").await.unwrap();
        first.close().await;

        let second = NativeDb::open(&path).await.expect("second open");
        assert_eq!(version(&second).await, SCHEMA_VERSION);
        assert_eq!(schema_text(&second).await, schema, "a second open changed the schema");
        let kept: i64 = sqlx::query_scalar("SELECT id FROM tasks WHERE project = 'pilot' AND number = 1")
            .fetch_one(second.pool())
            .await
            .unwrap();
        assert_eq!(kept, id);
        second.close().await;
    }

    #[tokio::test]
    async fn a_half_made_database_is_finished_at_the_next_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        let db = NativeDb::open(&path).await.unwrap();
        let whole = schema_text(&db).await;
        // Not a state this code leaves (tables and stamp share one
        // transaction); made by hand to prove the fallback.
        sqlx::query("DROP TABLE driver_requests").execute(db.pool()).await.unwrap();
        sqlx::query("PRAGMA user_version = 0").execute(db.pool()).await.unwrap();
        db.close().await;

        let db = NativeDb::open(&path).await.unwrap();
        assert_eq!(version(&db).await, SCHEMA_VERSION);
        assert_eq!(schema_text(&db).await, whole);
        db.close().await;
    }

    #[tokio::test]
    async fn a_file_from_a_newer_build_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        let db = NativeDb::open(&path).await.unwrap();
        let newer = SCHEMA_VERSION + 1;
        sqlx::query(&format!("PRAGMA user_version = {newer}")).execute(db.pool()).await.unwrap();
        db.close().await;

        let refused = NativeDb::open(&path).await.err().expect("a newer schema must be refused");
        let text = format!("{refused:#}");
        assert!(text.contains(&format!("schema {newer}")) && text.contains(&format!("schema {SCHEMA_VERSION}")), "unclear refusal: {text}");

        // Left as found: still stamped as the newer build left it, nothing rewritten.
        let raw = SqlitePoolOptions::new()
            .connect_with(SqliteConnectOptions::new().filename(&path))
            .await
            .unwrap();
        let stamp: i64 = sqlx::query_scalar("PRAGMA user_version").fetch_one(&raw).await.unwrap();
        assert_eq!(stamp, newer);
        raw.close().await;
    }

    /// A database some other build made: one table with a row, stamped `stamp`,
    /// in the given journal mode, closed cleanly.
    async fn foreign_file(path: &Path, mode: SqliteJournalMode, stamp: i64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(path).create_if_missing(true).journal_mode(mode))
            .await
            .unwrap();
        sqlx::query("CREATE TABLE theirs (x INTEGER)").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO theirs VALUES (1)").execute(&pool).await.unwrap();
        sqlx::query(&format!("PRAGMA user_version = {stamp}")).execute(&pool).await.unwrap();
        pool.close().await;
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn a_refused_file_is_left_byte_for_byte() {
        // Header bytes 18 and 19 are the file format versions: 1 for a
        // rollback journal, 2 for WAL. A refusal must not turn one into the other.
        for (mode, format) in [(SqliteJournalMode::Delete, 1u8), (SqliteJournalMode::Wal, 2u8)] {
            let dir = tempfile::tempdir().unwrap();
            let path = NativeDb::file_under(dir.path());
            foreign_file(&path, mode, SCHEMA_VERSION + 1).await;
            let before = std::fs::read(&path).unwrap();
            assert_eq!(&before[18..20], &[format, format], "{mode:?}: the fixture is not in that journal mode");
            let beside = names_in(path.parent().unwrap());
            assert_eq!(beside, ["native.db"], "{mode:?}: the fixture was not closed cleanly");

            let refused = NativeDb::open(&path).await.err().expect("a file of a newer schema must be refused");
            assert!(format!("{refused:#}").contains(&format!("schema {}", SCHEMA_VERSION + 1)), "{mode:?}: {refused:#}");

            assert!(std::fs::read(&path).unwrap() == before, "{mode:?}: the refused file's bytes changed");
            assert_eq!(names_in(path.parent().unwrap()), beside, "{mode:?}: files appeared beside the refused file");
        }
    }

    #[tokio::test]
    async fn a_refused_file_with_a_log_beside_it_is_read_through_the_log_and_not_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Another build's database, still open: its table, its row and its
        // stamp are in the write-ahead log and not yet in the file.
        let theirs = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new().filename(&path).create_if_missing(true).journal_mode(SqliteJournalMode::Wal),
            )
            .await
            .unwrap();
        sqlx::query("CREATE TABLE theirs (x INTEGER)").execute(&theirs).await.unwrap();
        sqlx::query("INSERT INTO theirs VALUES (1)").execute(&theirs).await.unwrap();
        sqlx::query(&format!("PRAGMA user_version = {}", SCHEMA_VERSION + 1)).execute(&theirs).await.unwrap();

        let log = path.with_file_name("native.db-wal");
        let file_before = std::fs::read(&path).unwrap();
        let log_before = std::fs::read(&log).unwrap();
        assert!(!log_before.is_empty(), "the fixture has nothing in its log");
        // Header bytes 60..64 are the stamp. The file alone still says 0: only
        // a reader that honours the log sees 2.
        assert_eq!(&file_before[60..64], &[0, 0, 0, 0]);

        let refused = NativeDb::open(&path).await.err().expect("a file of a newer schema in its log must be refused");
        assert!(format!("{refused:#}").contains(&format!("schema {}", SCHEMA_VERSION + 1)), "{refused:#}");
        assert!(std::fs::read(&path).unwrap() == file_before, "the refused file was written");
        assert!(std::fs::read(&log).unwrap() == log_before, "the refused file's log was written");

        // Its owner still finds what it wrote.
        let row: i64 = sqlx::query_scalar("SELECT x FROM theirs").fetch_one(&theirs).await.unwrap();
        let stamp: i64 = sqlx::query_scalar("PRAGMA user_version").fetch_one(&theirs).await.unwrap();
        assert_eq!((row, stamp), (1, SCHEMA_VERSION + 1));
        theirs.close().await;
    }

    #[tokio::test]
    async fn close_leaves_one_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        let db = NativeDb::open(&path).await.unwrap();
        task(&db, "pilot", 1, "idea").await.unwrap();
        db.close().await;

        assert_eq!(db.pool().size(), 0, "a connection outlived close");
        assert_eq!(names_in(path.parent().unwrap()), ["native.db"], "the log was not folded into the file");
        // The file alone now holds everything: read with the log ignored.
        assert_eq!(stamp_of(&path, Look::FileOnly).await.unwrap(), SCHEMA_VERSION);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn closing_from_several_places_at_once_still_ends_with_one_whole_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        let db = NativeDb::open(&path).await.unwrap();
        task(&db, "pilot", 1, "idea").await.unwrap();

        // Something still using the database while it is being closed.
        let user = db.clone();
        let busy = tokio::spawn(async move {
            let mut refused = 0;
            for _ in 0..300 {
                if sqlx::query("SELECT COUNT(*) FROM tasks").fetch_one(user.pool()).await.is_err() {
                    refused += 1;
                }
            }
            refused
        });
        let (first, second, third) = (db.clone(), db.clone(), db.clone());
        let closers = async { tokio::join!(first.close(), second.close(), third.close()) };
        tokio::time::timeout(Duration::from_secs(10), closers)
            .await
            .expect("closers waited on each other for connections");
        let refused = tokio::time::timeout(Duration::from_secs(10), busy).await.expect("the user hung").unwrap();

        assert!(db.pool().is_closed());
        assert_eq!(db.pool().size(), 0, "a connection outlived close");
        assert_eq!(names_in(path.parent().unwrap()), ["native.db"], "the log was not folded into the file");
        // Whoever arrives after the close began is told so, and is not left waiting.
        assert!(refused > 0, "the user was never turned away, so the close was not exercised under use");
        assert!(sqlx::query("SELECT 1").fetch_one(db.pool()).await.is_err(), "a closed database answered");
    }

    /// Why `NativeDb::close` does not simply call `Pool::close`. Kept so the
    /// workaround can be re-measured when sqlx is upgraded.
    #[tokio::test]
    #[ignore = "a measurement, not a check: run with --ignored --nocapture"]
    async fn measure_what_pool_close_alone_leaves_open() {
        let rounds = 200;
        let (mut still_open, mut log_left) = (0, 0);
        for _ in 0..rounds {
            let dir = tempfile::tempdir().unwrap();
            let path = NativeDb::file_under(dir.path());
            let db = NativeDb::open(&path).await.unwrap();
            task(&db, "pilot", 1, "idea").await.unwrap();
            db.pool().close().await; // sqlx's close, not ours
            if db.pool().size() > 0 || db.pool().num_idle() > 0 {
                still_open += 1;
            }
            if names_in(path.parent().unwrap()).len() > 1 {
                log_left += 1;
            }
        }
        println!(
            "Pool::close alone, {rounds} rounds of open, one insert, close: a connection still counted by the pool \
             in {still_open}; the log still beside the file in {log_left}"
        );
    }

    #[tokio::test]
    async fn a_file_that_is_not_a_database_is_refused_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let junk = b"this is not a database, and it is somebody's file".repeat(40);
        std::fs::write(&path, &junk).unwrap();

        assert!(NativeDb::open(&path).await.is_err(), "junk was opened as a database");
        assert!(std::fs::read(&path).unwrap() == junk, "the file was rewritten");
    }

    #[tokio::test]
    async fn the_stamp_is_undone_with_its_transaction() {
        // `prepare` relies on this: a stamped file has every table.
        let db = NativeDb::memory().await.unwrap();
        let mut tx = db.pool().begin().await.unwrap();
        // A stamp that is not this build's, so that a stamp left behind would show.
        sqlx::query(&format!("PRAGMA user_version = {}", SCHEMA_VERSION + 5)).execute(&mut *tx).await.unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(version(&db).await, SCHEMA_VERSION, "a stamp outlived its rolled-back transaction");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn its_directory_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        let db = NativeDb::open(&path).await.unwrap();
        let mode = std::fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        db.close().await;

        // A directory that was already there, open to others, is closed too.
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        let native = path.parent().unwrap();
        std::fs::create_dir_all(native).unwrap();
        std::fs::set_permissions(native, std::fs::Permissions::from_mode(0o755)).unwrap();
        let db = NativeDb::open(&path).await.unwrap();
        assert_eq!(std::fs::metadata(native).unwrap().permissions().mode() & 0o777, 0o700);
        db.close().await;
    }

    #[tokio::test]
    async fn a_task_number_is_unique_within_its_project() {
        let db = NativeDb::memory().await.unwrap();
        task(&db, "pilot", 1, "idea").await.unwrap();
        assert!(task(&db, "pilot", 1, "agreed").await.is_err(), "a second task 1 in one project");
        task(&db, "pilot", 2, "idea").await.unwrap();
        task(&db, "other", 1, "idea").await.expect("the same number in another project");
    }

    #[tokio::test]
    async fn a_task_can_exist_with_no_run_and_a_run_needs_its_task() {
        let db = NativeDb::memory().await.unwrap();
        let id = task(&db, "pilot", 1, "agreed").await.unwrap();
        let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runs WHERE task_id = ?")
            .bind(id)
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(runs, 0);

        assert!(run(&db, id + 100, "bhq-pilot-t9-r1-0000").await.is_err(), "a run for a task that is not there");
        let run_id = run(&db, id, "bhq-pilot-t1-r1-a1b2").await.unwrap();
        let sight: String =
            sqlx::query_scalar("SELECT sight FROM runs WHERE id = ?").bind(run_id).fetch_one(db.pool()).await.unwrap();
        assert_eq!(sight, "unknown", "a run nobody has observed yet is unknown, not idle");
        assert!(run(&db, id, "bhq-pilot-t1-r1-a1b2").await.is_err(), "a name tag is used once");
    }

    #[tokio::test]
    async fn states_refuse_unknown_values() {
        let db = NativeDb::memory().await.unwrap();
        for (n, status) in ["idea", "agreed", "running", "done", "dropped"].into_iter().enumerate() {
            task(&db, "pilot", n as i64 + 1, status).await.unwrap_or_else(|e| panic!("status {status}: {e}"));
        }
        for status in ["needs_you", "blocked", "waiting", "Idea", ""] {
            assert!(task(&db, "pilot", 99, status).await.is_err(), "task status {status:?} was stored");
        }
        let task_id: i64 = sqlx::query_scalar("SELECT id FROM tasks LIMIT 1").fetch_one(db.pool()).await.unwrap();
        let run_id = run(&db, task_id, "bhq-pilot-t1-r1-a1b2").await.unwrap();

        // (statement with one `?` for the value under test, good values, bad values)
        let cases: [(&str, &[&str], &[&str]); 7] = [
            (
                "UPDATE runs SET sight = ? WHERE id = 1",
                &["working", "idle", "waiting", "no_process", "gone", "unknown"],
                &["asleep", "failed", "needs_you"],
            ),
            (
                "INSERT INTO ops (task_id, kind, requested_by, state) VALUES (1, ?, 'user', 'queued')",
                &["start", "resume", "deliver_now", "stop", "remove", "release", "attach"],
                &["kill", "type"],
            ),
            (
                "INSERT INTO ops (task_id, kind, requested_by, state) VALUES (1, 'start', ?, 'queued')",
                &["user", "driver"],
                &["watcher", "bot-hq"],
            ),
            (
                "INSERT INTO ops (task_id, kind, requested_by, state) VALUES (1, 'start', 'user', ?)",
                &["queued", "running", "succeeded", "failed", "unknown"],
                &["done", "lost"],
            ),
            (
                "INSERT INTO follow_ups (run_id, tag, text, from_actor, state, created_at)
                 VALUES (1, hex(randomblob(8)), 't', 'user', ?, 'now')",
                &["queued", "claimed", "accepted", "uncertain", "cancelled"],
                &["seen", "requeued", "delivered"],
            ),
            (
                "INSERT INTO follow_ups (run_id, tag, text, from_actor, state, claim_route, created_at)
                 VALUES (1, hex(randomblob(8)), 't', 'driver', 'claimed', ?, 'now')",
                &["turn_end", "resume"],
                &["typed", "stop"],
            ),
            (
                "INSERT INTO driver_requests (project, host, native_id, method, body, state, created_at)
                 VALUES ('pilot', 'h1', '7', 'm', '{}', ?, 'now')",
                &["pending", "answered_by_user", "refused_unattended", "unsupported", "withdrawn"],
                &["answered", "approved", "auto", "cleared"],
            ),
        ];
        assert_eq!(run_id, 1);
        for (sql, good, bad) in cases {
            for value in good {
                sqlx::query(sql).bind(value).execute(db.pool()).await.unwrap_or_else(|e| panic!("{value}: {e}"));
            }
            for value in bad {
                assert!(sqlx::query(sql).bind(value).execute(db.pool()).await.is_err(), "{value:?} was stored by: {sql}");
            }
        }
        assert!(
            sqlx::query(
                "INSERT INTO follow_ups (run_id, tag, text, from_actor, state, created_at)
                 VALUES (1, 'x', 't', 'watcher', 'queued', 'now')"
            )
            .execute(db.pool())
            .await
            .is_err(),
            "a follow-up from neither the user nor the Driver"
        );
        // A Driver's request says which host it came to, and under which id of the wire.
        for without in [
            "INSERT INTO driver_requests (project, native_id, method, body, state, created_at) VALUES ('pilot', '7', 'm', '{}', 'pending', 'now')",
            "INSERT INTO driver_requests (project, host, method, body, state, created_at) VALUES ('pilot', 'h1', 'm', '{}', 'pending', 'now')",
        ] {
            assert!(sqlx::query(without).execute(db.pool()).await.is_err(), "stored: {without}");
        }
    }

    /// A request's row id is what the window names it by, so no row may ever
    /// take the id of one that was there before: not after a deletion either.
    #[tokio::test]
    async fn a_drivers_request_never_takes_an_earlier_rows_id() {
        let db = NativeDb::memory().await.unwrap();
        let put = "INSERT INTO driver_requests (project, host, native_id, method, body, state, created_at) VALUES ('pilot', 'h1', '7', 'm', '{}', 'pending', 'now')";
        let first = sqlx::query(put).execute(db.pool()).await.unwrap().last_insert_rowid();
        let second = sqlx::query(put).execute(db.pool()).await.unwrap().last_insert_rowid();
        sqlx::query("DELETE FROM driver_requests").execute(db.pool()).await.unwrap();
        let third = sqlx::query(put).execute(db.pool()).await.unwrap().last_insert_rowid();
        assert!(first < second && second < third, "{first} {second} {third}");
    }

    /// A saved turn of a Driver's conversation: what a message of the
    /// user's is known by, and what a message of the Driver's is known by,
    /// are each there once.
    #[tokio::test]
    async fn a_drivers_turn_is_there_once_for_its_message() {
        let db = NativeDb::memory().await.unwrap();
        // A message of the user's: its id from the window, once in a project.
        let said = "INSERT INTO driver_turns (project, channel, role, text, created_at, request, conversation, opened, delivery)
                    VALUES (?, 'chat', 'user', 'go on', 'now', ?, 'c1', 1, 'waiting')";
        sqlx::query(said).bind("pilot").bind("r-1").execute(db.pool()).await.unwrap();
        assert!(sqlx::query(said).bind("pilot").bind("r-1").execute(db.pool()).await.is_err(), "one message id was saved twice in a project");
        sqlx::query(said).bind("other").bind("r-1").execute(db.pool()).await.expect("another project's ids are its own");
        sqlx::query(said).bind("pilot").bind("r-2").execute(db.pool()).await.unwrap();
        // A message of the Driver's: Codex's own id for it, once in a conversation.
        let answered = "INSERT INTO driver_turns (project, channel, role, text, created_at, conversation, item_id, turn_id, phase)
                        VALUES ('pilot', 'chat', 'driver', 'done', 'now', ?, ?, 't1', 'final_answer')";
        sqlx::query(answered).bind("c1").bind("item-1").execute(db.pool()).await.unwrap();
        assert!(sqlx::query(answered).bind("c1").bind("item-1").execute(db.pool()).await.is_err(), "one message of Codex's was saved twice in a conversation");
        sqlx::query(answered).bind("c2").bind("item-1").execute(db.pool()).await.expect("another conversation's items are its own");
        // Rows without either id are as many as there are.
        let plain = "INSERT INTO driver_turns (project, channel, role, text, created_at) VALUES ('pilot', 'automated', 'automated', 'x', 'now')";
        sqlx::query(plain).execute(db.pool()).await.unwrap();
        sqlx::query(plain).execute(db.pool()).await.unwrap();
        // What became of handing a message over is one of five words, or nothing.
        let delivery = "INSERT INTO driver_turns (project, channel, role, text, created_at, delivery) VALUES ('pilot', 'chat', 'user', 'x', 'now', ?)";
        for word in ["waiting", "handing", "submitted", "not_sent", "unknown"] {
            sqlx::query(delivery).bind(word).execute(db.pool()).await.unwrap_or_else(|e| panic!("{word}: {e}"));
        }
        for word in ["sent", "accepted", "delivered", ""] {
            assert!(sqlx::query(delivery).bind(word).execute(db.pool()).await.is_err(), "{word:?} was stored");
        }
        // A row is named by its id from the window, and by the digest: no row takes an earlier row's.
        let newest: i64 = sqlx::query_scalar("SELECT MAX(id) FROM driver_turns").fetch_one(db.pool()).await.unwrap();
        sqlx::query("DELETE FROM driver_turns").execute(db.pool()).await.unwrap();
        let next = sqlx::query(plain).execute(db.pool()).await.unwrap().last_insert_rowid();
        assert!(next > newest, "{next} after {newest}");
    }

    #[test]
    fn the_stored_time_is_utc_to_the_millisecond() {
        let t = now();
        assert_eq!(t.len(), "2026-11-10T11:00:32.123Z".len(), "{t}");
        assert!(t.ends_with('Z'), "{t}");
        assert!(chrono::DateTime::parse_from_rfc3339(&t).is_ok(), "{t}");
    }

    /// Opening the database is something a task of its own can do: the
    /// future is `Send`. The compiler is this test: when that does not hold,
    /// the line that hands the opening to a task does not build.
    #[tokio::test]
    async fn the_database_can_be_opened_from_a_task_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        let db = tokio::spawn(async move { NativeDb::open(&path).await }).await.unwrap().unwrap();
        db.close().await;
    }

    /// A file as a build of schema 1 left it, with a row in each table.
    async fn schema_1_file(path: &Path) {
        private_dir(path.parent().unwrap()).unwrap();
        let opts = SqliteConnectOptions::new().filename(path).create_if_missing(true).foreign_keys(true);
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(opts).await.unwrap();
        sqlx::Executor::execute(&pool, sqlx::raw_sql(SCHEMA_1)).await.unwrap();
        for row in [
            "INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES ('pilot', '/u/pilot', '/n/pilot', 'git@example.invalid:x/y.git', 'then')",
            "INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (7, 'pilot', 3, 'tasks/003-x.md', 'X', 'running', 'then', 'then')",
            "INSERT INTO runs (id, task_id, name_tag, claude_session_id, sight, worktree_path, started_at) VALUES (11, 7, 'bhq-pilot-t3-r1-ab12', '2db186c2-7d3d-43d9-9ecd-d75125f27323', 'idle', '/n/pilot/.claude/worktrees/x', 'then')",
            "INSERT INTO ops (id, task_id, run_id, kind, requested_by, payload, state, started_at) VALUES (5, 7, 11, 'start', 'user', '{}', 'succeeded', 'then')",
            "INSERT INTO follow_ups (id, run_id, tag, text, from_actor, state, created_at) VALUES (9, 11, 'fu-000000000001', 'Go on.', 'user', 'queued', 'then')",
            "INSERT INTO driver_turns (id, project, channel, role, text, created_at, request, delivery) VALUES (21, 'pilot', 'chat', 'user', 'Hello.', 'then', 'r-1', 'submitted')",
        ] {
            sqlx::query(row).execute(&pool).await.unwrap_or_else(|failed| panic!("{row}: {failed}"));
        }
        sqlx::query("PRAGMA user_version = 1").execute(&pool).await.unwrap();
        pool.close().await;
    }

    /// The names of a table's columns, in their order.
    async fn columns(pool: &SqlitePool, table: &str) -> Vec<String> {
        sqlx::query_scalar(&format!("SELECT name FROM pragma_table_info('{table}') ORDER BY cid")).fetch_all(pool).await.unwrap()
    }

    /// What a raw look at the file finds: its stamp and a table's columns.
    async fn raw(path: &Path, table: &str) -> (i64, Vec<String>) {
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(path).read_only(true)).await.unwrap();
        let stamp: i64 = sqlx::query_scalar("PRAGMA user_version").fetch_one(&pool).await.unwrap();
        let found = columns(&pool, table).await;
        pool.close().await;
        (stamp, found)
    }

    #[tokio::test]
    async fn a_schema_1_file_is_brought_to_schema_2_with_everything_it_held() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_1_file(&path).await;

        let db = NativeDb::open(&path).await.expect("a schema 1 file was not opened");
        let stamp: i64 = sqlx::query_scalar("PRAGMA user_version").fetch_one(db.pool()).await.unwrap();
        assert_eq!(stamp, SCHEMA_VERSION);
        // Every row is there under the id it had.
        let ids: (i64, i64, i64, i64, i64) = sqlx::query_as("SELECT (SELECT id FROM tasks), (SELECT id FROM runs), (SELECT id FROM ops), (SELECT id FROM follow_ups), (SELECT id FROM driver_turns)").fetch_one(db.pool()).await.unwrap();
        assert_eq!(ids, (7, 11, 5, 9, 21));
        let kept: (String, String, String, String) = sqlx::query_as("SELECT name_tag, claude_session_id, sight, worktree_path FROM runs WHERE id = 11").fetch_one(db.pool()).await.unwrap();
        assert_eq!(kept, ("bhq-pilot-t3-r1-ab12".to_string(), "2db186c2-7d3d-43d9-9ecd-d75125f27323".to_string(), "idle".to_string(), "/n/pilot/.claude/worktrees/x".to_string()));
        let said: (String, String) = sqlx::query_as("SELECT text, delivery FROM driver_turns WHERE id = 21").fetch_one(db.pool()).await.unwrap();
        assert_eq!(said, ("Hello.".to_string(), "submitted".to_string()));
        // What schema 2 adds says nothing yet: no worktree of its own, no turn end counted or told.
        let added: (Option<String>, i64, Option<String>, i64, Option<i64>) = sqlx::query_as("SELECT own_worktree, turn_ends, turn_end_at, told_turn_ends, told_unsure FROM runs WHERE id = 11").fetch_one(db.pool()).await.unwrap();
        assert_eq!(added, (None, 0, None, 0, None));
        let carries: Option<String> = sqlx::query_scalar("SELECT carries FROM driver_turns WHERE id = 21").fetch_one(db.pool()).await.unwrap();
        assert_eq!(carries, None);
        db.close().await;
    }

    #[tokio::test]
    async fn a_file_brought_to_schema_2_opens_again_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_1_file(&path).await;
        let db = NativeDb::open(&path).await.unwrap();
        sqlx::query("UPDATE runs SET turn_ends = 4, told_turn_ends = 3, own_worktree = '/n/pilot/.claude/worktrees/bhq-pilot-t3-r1-ab12' WHERE id = 11").execute(db.pool()).await.unwrap();
        db.close().await;

        // A second opening takes no step: the stamp and what was written since are as they were.
        let db = NativeDb::open(&path).await.expect("an upgraded file was not opened again");
        let now: (i64, i64, Option<String>) = sqlx::query_as("SELECT turn_ends, told_turn_ends, own_worktree FROM runs WHERE id = 11").fetch_one(db.pool()).await.unwrap();
        assert_eq!(now, (4, 3, Some("/n/pilot/.claude/worktrees/bhq-pilot-t3-r1-ab12".to_string())));
        db.close().await;
        assert_eq!(raw(&path, "runs").await.0, SCHEMA_VERSION);
    }

    #[tokio::test]
    async fn a_step_to_schema_2_that_fails_leaves_the_file_at_schema_1() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_1_file(&path).await;
        // A schema 1 file that already has a column of one of the names: the step's second
        // statement fails, after its first has run.
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();
        sqlx::query("ALTER TABLE runs ADD COLUMN turn_ends INTEGER").execute(&pool).await.unwrap();
        pool.close().await;
        let before = raw(&path, "runs").await;
        assert_eq!(before.0, 1);

        let failed = NativeDb::open(&path).await.err().expect("a step that cannot be taken whole was taken");
        assert!(format!("{failed:#}").contains("schema 2's columns"), "{failed:#}");
        // Nothing of the step stayed: the stamp is 1 and the first statement's column is not there.
        let after = raw(&path, "runs").await;
        assert_eq!(after, before);
        assert!(!after.1.iter().any(|column| column == "own_worktree"), "{:?}", after.1);
        assert_eq!(raw(&path, "driver_turns").await.1.iter().filter(|column| *column == "carries").count(), 0);
    }

    #[tokio::test]
    async fn an_unstamped_file_with_tables_of_schema_1_is_refused_and_left() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_1_file(&path).await;
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();
        sqlx::query("PRAGMA user_version = 0").execute(&pool).await.unwrap();
        pool.close().await;
        let before = (raw(&path, "runs").await, raw(&path, "driver_turns").await);
        assert_eq!(before.0 .0, 0);

        let refused = NativeDb::open(&path).await.err().expect("an unstamped file of an older layout was stamped as this schema");
        assert!(format!("{refused:#}").contains("older layout"), "{refused:#}");
        // Left as found: no stamp, and none of schema 2's columns.
        assert_eq!((raw(&path, "runs").await, raw(&path, "driver_turns").await), before);
        assert!(!before.0 .1.iter().any(|column| column == "own_worktree"));

        // A part of it: only some of schema 1's tables are there. The missing one would be made
        // with schema 2's columns, the old one would stay as it is: refused all the same.
        let part = NativeDb::file_under(&dir.path().join("part"));
        schema_1_file(&part).await;
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&part)).await.unwrap();
        sqlx::query("DROP TABLE driver_turns").execute(&pool).await.unwrap();
        sqlx::query("PRAGMA user_version = 0").execute(&pool).await.unwrap();
        pool.close().await;
        let refused = NativeDb::open(&part).await.err().expect("a part of an older layout was stamped as this schema");
        assert!(format!("{refused:#}").contains("older layout"), "{refused:#}");
        let after = raw(&part, "runs").await;
        assert_eq!(after.0, 0);
        assert!(!after.1.iter().any(|column| column == "own_worktree"));
        assert!(raw(&part, "driver_turns").await.1.is_empty(), "a table of the refused step was kept");
    }

    #[tokio::test]
    async fn a_new_file_and_one_brought_from_schema_1_have_the_same_columns() {
        let dir = tempfile::tempdir().unwrap();
        let (new, old) = (NativeDb::file_under(&dir.path().join("new")), NativeDb::file_under(&dir.path().join("old")));
        schema_1_file(&old).await;
        let (made, brought) = (NativeDb::open(&new).await.unwrap(), NativeDb::open(&old).await.unwrap());
        for table in ["projects_native", "tasks", "runs", "ops", "follow_ups", "copies", "driver_turns", "driver_requests", "task_archive_events"] {
            assert_eq!(columns(made.pool(), table).await, columns(brought.pool(), table).await, "{table}");
        }
        let last = [
            "own_worktree", "turn_ends", "turn_end_at", "told_turn_ends", "told_unsure", "unknown_because", "last_alive_sight", "last_alive_at", "identity_doubt",
            "failed_turn_at", "failed_turn_error", "retries", "retry_at", "recovered_to", "resume_owed",
            "account_dir", "model_row", "model_label", "model_asked", "effort_asked", "model_seen", "effort_seen", "model_seen_at",
            "runtime",
        ]
        .map(String::from);
        assert!(columns(made.pool(), "runs").await.ends_with(&last));
        assert!(columns(made.pool(), "follow_ups").await.ends_with(&["created_at".to_string(), "by_bot_hq".to_string()]));
        assert!(columns(made.pool(), "projects_native").await.ends_with(&["created_at".to_string(), "paused_at".to_string(), "paused_by".to_string()]));
        assert_eq!(columns(made.pool(), "start_requests").await, columns(brought.pool(), "start_requests").await);
        made.close().await;
        brought.close().await;
    }

    /// A file as a build of schema 2 left it: schema 1's file taken one step,
    /// with a task of every status beside the one schema 1's file has.
    async fn schema_2_file(path: &Path) {
        schema_1_file(path).await;
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(path).foreign_keys(true)).await.unwrap();
        sqlx::Executor::execute(&pool, sqlx::raw_sql(UPGRADE_1_TO_2)).await.unwrap();
        for (id, number, status) in [(8, 4, "done"), (9, 5, "idea"), (10, 6, "agreed"), (12, 7, "dropped"), (13, 8, "done")] {
            sqlx::query("INSERT INTO tasks (id, project, number, file_path, title, status, status_by, status_at, created_at, updated_at) VALUES (?, 'pilot', ?, ?, 'T', ?, 'user', 'then', 'then', 'then')")
                .bind(id)
                .bind(number)
                .bind(format!("tasks/{number:03}-t.md"))
                .bind(status)
                .execute(&pool)
                .await
                .unwrap();
        }
        sqlx::query("UPDATE runs SET turn_ends = 2, own_worktree = '/n/pilot/.claude/worktrees/bhq-pilot-t3-r1-ab12' WHERE id = 11").execute(&pool).await.unwrap();
        sqlx::query("PRAGMA user_version = 2").execute(&pool).await.unwrap();
        pool.close().await;
    }

    /// The archive's objects as SQLite holds them: its table, its index and its triggers.
    async fn archive_objects_of(pool: &SqlitePool) -> Vec<(String, String, String)> {
        sqlx::query_as("SELECT type, name, sql FROM sqlite_master WHERE name = 'task_archive_events' OR type IN ('trigger', 'index') AND sql IS NOT NULL ORDER BY type, name")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    /// A schema 2 file is brought to schema 3 with every row as it was, and
    /// no task archived: an archive is somebody's word, never the upgrade's,
    /// done tasks included. What is archived afterwards outlives a restart.
    #[tokio::test]
    async fn a_schema_2_file_is_brought_to_schema_3_with_nothing_archived_and_an_archive_outlives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_2_file(&path).await;
        assert_eq!(raw(&path, "tasks").await.0, 2);

        let db = NativeDb::open(&path).await.expect("a schema 2 file was not opened");
        assert_eq!(version(&db).await, SCHEMA_VERSION);
        let rows: Vec<(i64, String, Option<String>, Option<String>)> = sqlx::query_as("SELECT id, status, archived_at, archived_by FROM tasks ORDER BY id").fetch_all(db.pool()).await.unwrap();
        assert_eq!(rows.iter().map(|row| (row.0, row.1.as_str())).collect::<Vec<_>>(), [(7, "running"), (8, "done"), (9, "idea"), (10, "agreed"), (12, "dropped"), (13, "done")]);
        assert!(rows.iter().all(|row| row.2.is_none() && row.3.is_none()), "the upgrade archived a task: {rows:?}");
        let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM task_archive_events").fetch_one(db.pool()).await.unwrap();
        assert_eq!(events, 0);
        // What schema 2 held is as it was.
        let run: (i64, Option<String>) = sqlx::query_as("SELECT turn_ends, own_worktree FROM runs WHERE id = 11").fetch_one(db.pool()).await.unwrap();
        assert_eq!(run, (2, Some("/n/pilot/.claude/worktrees/bhq-pilot-t3-r1-ab12".to_string())));
        assert!(columns(db.pool(), "tasks").await.ends_with(&["archived_at".to_string(), "archived_by".to_string()]));

        // An archive written now is there after the file is closed and opened again: a restart.
        sqlx::query("UPDATE tasks SET archived_at = 't1', archived_by = 'user' WHERE id = 8").execute(db.pool()).await.unwrap();
        sqlx::query("INSERT INTO task_archive_events (task_id, action, actor, status, at) VALUES (8, 'archived', 'user', 'done', 't1')").execute(db.pool()).await.unwrap();
        db.close().await;
        let db = NativeDb::open(&path).await.expect("the upgraded file was not opened again");
        assert_eq!(version(&db).await, SCHEMA_VERSION);
        let kept: (Option<String>, Option<String>) = sqlx::query_as("SELECT archived_at, archived_by FROM tasks WHERE id = 8").fetch_one(db.pool()).await.unwrap();
        assert_eq!(kept, (Some("t1".to_string()), Some("user".to_string())));
        let other: Option<String> = sqlx::query_scalar("SELECT archived_at FROM tasks WHERE id = 13").fetch_one(db.pool()).await.unwrap();
        assert_eq!(other, None, "a done task nobody archived is archived after a restart");
        db.close().await;
    }

    /// A new file, one brought from schema 1 and one brought from schema 2
    /// have the same archive: the same columns, table, index and triggers.
    #[tokio::test]
    async fn a_new_file_and_files_brought_from_schemas_1_and_2_have_the_same_archive() {
        let dir = tempfile::tempdir().unwrap();
        let (new, one, two) = (NativeDb::file_under(&dir.path().join("new")), NativeDb::file_under(&dir.path().join("one")), NativeDb::file_under(&dir.path().join("two")));
        schema_1_file(&one).await;
        schema_2_file(&two).await;
        let (made, from_1, from_2) = (NativeDb::open(&new).await.unwrap(), NativeDb::open(&one).await.unwrap(), NativeDb::open(&two).await.unwrap());
        let objects = archive_objects_of(made.pool()).await;
        assert_eq!(objects.iter().map(|(kind, name, _)| format!("{kind} {name}")).collect::<Vec<_>>(), [
            "index codex_commits_of_run",
            "index codex_turn_outbox_open",
            "index codex_turns_of_run",
            "index reviews_open",
            "index runs_codex_worktree",
            "index start_requests_claim",
            "index start_requests_line",
            "index start_requests_open",
            "index task_archive_events_of_task",
            "index turn_end_receipts_of_run",
            "table task_archive_events",
            "trigger codex_run_of_codex",
            "trigger reviews_end_is_final",
            "trigger runs_runtime_is_fixed",
            "trigger tasks_archived_requires_done",
            "trigger tasks_archived_requires_done_insert",
            "trigger tasks_reopen_leaves_the_archive",
        ]);
        for brought in [&from_1, &from_2] {
            assert_eq!(archive_objects_of(brought.pool()).await, objects);
            for table in ["tasks", "task_archive_events", "start_requests"] {
                assert_eq!(columns(made.pool(), table).await, columns(brought.pool(), table).await, "{table}");
            }
        }
        for db in [made, from_1, from_2] {
            db.close().await;
        }
    }

    /// A step to schema 3 that cannot be taken whole leaves the file at
    /// schema 2, as it was: no column, table or trigger of the step stays.
    #[tokio::test]
    async fn a_step_to_schema_3_that_fails_leaves_the_file_at_schema_2() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_2_file(&path).await;
        // The step's second statement fails, after its first has run.
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();
        sqlx::query("ALTER TABLE tasks ADD COLUMN archived_by TEXT").execute(&pool).await.unwrap();
        pool.close().await;
        let before = raw(&path, "tasks").await;
        assert_eq!(before.0, 2);

        let failed = NativeDb::open(&path).await.err().expect("a step that cannot be taken whole was taken");
        assert!(format!("{failed:#}").contains("schema 3's archive"), "{failed:#}");
        assert_eq!(raw(&path, "tasks").await, before);
        assert!(raw(&path, "task_archive_events").await.1.is_empty(), "the step's table was kept");
    }

    /// Archived implies done, whatever writes the row: a task is neither made
    /// nor marked archived unless it is done, and a change of its status
    /// away from done takes the archive away in the same statement, with
    /// who and when in the history. A change that keeps it done keeps it.
    #[tokio::test]
    async fn the_database_holds_that_an_archived_task_is_done() {
        let db = NativeDb::memory().await.unwrap();
        let (done, agreed) = (task(&db, "pilot", 1, "done").await.unwrap(), task(&db, "pilot", 2, "agreed").await.unwrap());

        let refused = sqlx::query("INSERT INTO tasks (project, number, file_path, title, status, created_at, updated_at, archived_at, archived_by) VALUES ('pilot', 3, 'f', 't', 'idea', 'now', 'now', 't', 'user')")
            .execute(db.pool())
            .await
            .expect_err("an idea was made archived");
        assert!(refused.to_string().contains("archived_requires_done"), "{refused}");
        let refused = sqlx::query("UPDATE tasks SET archived_at = 't', archived_by = 'user' WHERE id = ?").bind(agreed).execute(db.pool()).await.expect_err("an agreed task was archived");
        assert!(refused.to_string().contains("archived_requires_done"), "{refused}");
        // A status and an archive written together are held to the same rule.
        let refused = sqlx::query("UPDATE tasks SET status = 'idea', archived_at = 't' WHERE id = ?").bind(done).execute(db.pool()).await.expect_err("an idea was archived");
        assert!(refused.to_string().contains("archived_requires_done"), "{refused}");

        sqlx::query("UPDATE tasks SET archived_at = 't1', archived_by = 'driver' WHERE id = ?").bind(done).execute(db.pool()).await.unwrap();
        // Done again keeps it.
        sqlx::query("UPDATE tasks SET status = 'done', status_by = 'user', status_at = 't2' WHERE id = ?").bind(done).execute(db.pool()).await.unwrap();
        let kept: Option<String> = sqlx::query_scalar("SELECT archived_at FROM tasks WHERE id = ?").bind(done).fetch_one(db.pool()).await.unwrap();
        assert_eq!(kept.as_deref(), Some("t1"));
        // Any other status takes it away, in the same statement, and says who and when.
        sqlx::query("UPDATE tasks SET status = 'running', status_by = 'user', status_at = 't3' WHERE id = ?").bind(done).execute(db.pool()).await.unwrap();
        let row: (String, Option<String>, Option<String>) = sqlx::query_as("SELECT status, archived_at, archived_by FROM tasks WHERE id = ?").bind(done).fetch_one(db.pool()).await.unwrap();
        assert_eq!(row, ("running".to_string(), None, None));
        let events: Vec<(String, Option<String>, Option<String>, String)> = sqlx::query_as("SELECT action, actor, status, at FROM task_archive_events WHERE task_id = ? ORDER BY id").bind(done).fetch_all(db.pool()).await.unwrap();
        assert_eq!(events, [("reopened".to_string(), Some("user".to_string()), Some("running".to_string()), "t3".to_string())]);
        // A change of a task that was not archived writes no history.
        sqlx::query("UPDATE tasks SET status = 'dropped' WHERE id = ?").bind(agreed).execute(db.pool()).await.unwrap();
        let all: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM task_archive_events").fetch_one(db.pool()).await.unwrap();
        assert_eq!(all, 1);
        let wrong: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE archived_at IS NOT NULL AND status <> 'done'").fetch_one(db.pool()).await.unwrap();
        assert_eq!(wrong, 0);
    }

    /// Construct schema 3 with real archive history before upgrading.
    async fn schema_3_file(path: &Path) {
        schema_1_file(path).await;
        let pool = SqlitePoolOptions::new().connect_with(SqliteConnectOptions::new().filename(path)).await.unwrap();
        for step in [UPGRADE_1_TO_2, UPGRADE_2_TO_3] {
            sqlx::raw_sql(step).execute(&pool).await.unwrap();
        }
        sqlx::query("UPDATE tasks SET status='done', archived_at='then', archived_by='driver' WHERE id=7").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO task_archive_events(task_id,action,actor,status,at) VALUES (7,'archived','driver','done','then')").execute(&pool).await.unwrap();
        sqlx::query("PRAGMA user_version=3").execute(&pool).await.unwrap();
        pool.close().await;
    }

    #[tokio::test]
    async fn an_unsuccessful_start_request_upgrade_preserves_schema_3_archive_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_3_file(&path).await;
        let connect = || SqliteConnectOptions::new().filename(&path);
        let pool = SqlitePoolOptions::new().connect_with(connect()).await.unwrap();
        sqlx::query("CREATE TABLE start_requests_line (existing INTEGER)").execute(&pool).await.unwrap();
        pool.close().await;
        let error = NativeDb::open(&path).await.err().expect("an index collided with a table");
        assert!(format!("{error:#}").contains("schema 4's start requests"));
        let pool = SqlitePoolOptions::new().connect_with(connect()).await.unwrap();
        assert_eq!(sqlx::query_scalar::<_, i64>("PRAGMA user_version").fetch_one(&pool).await.unwrap(), 3);
        assert_eq!(sqlx::query_scalar::<_, String>("SELECT actor FROM task_archive_events WHERE task_id = 7").fetch_one(&pool).await.unwrap(), "driver");
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sqlite_master WHERE name = 'start_requests'").fetch_one(&pool).await.unwrap(), 0);
        pool.close().await;
    }

    /// `start_requests` is added to a file of this schema that lacks it,
    /// to a file brought from schema 1, and to a new file, without moving
    /// the stamp and without changing a row of the versioned tables. Opened
    /// again, a file keeps the requests it holds.
    #[tokio::test]
    async fn schema_4_keeps_an_archived_task_and_its_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_3_file(&path).await;
        let before = raw(&path, "start_requests").await;
        assert_eq!((before.0, before.1.is_empty()), (3, true), "the fixture is not a schema 3 file without start_requests");
        let rows = |db: NativeDb| async move {
            let kept: (i64, i64, i64, i64, i64, String) = sqlx::query_as("SELECT (SELECT id FROM tasks), (SELECT id FROM runs), (SELECT id FROM ops), (SELECT id FROM follow_ups), (SELECT id FROM driver_turns), (SELECT name_tag FROM runs)").fetch_one(db.pool()).await.unwrap();
            kept
        };

        let db = NativeDb::open(&path).await.expect("a schema 2 file without start_requests was not opened");
        assert_eq!(sqlx::query_scalar::<_,String>("SELECT actor FROM task_archive_events WHERE task_id=7").fetch_one(db.pool()).await.unwrap(), "driver");
        assert_eq!(rows(db.clone()).await, (7, 11, 5, 9, 21, "bhq-pilot-t3-r1-ab12".to_string()));
        sqlx::query("INSERT INTO start_requests (project, task_id, requested_by, selection, checkout_path, state, next_check_at, created_at) VALUES ('pilot', 7, 'driver', '{\"model\":\"opus\",\"effort\":null}', '/n/pilot', 'pending', 'then', 'then')")
            .execute(db.pool())
            .await
            .unwrap();
        db.close().await;
        let after = raw(&path, "start_requests").await;
        assert_eq!(after.0, SCHEMA_VERSION);
        assert!(after.1.iter().any(|column| column == "claim_op"), "{:?}", after.1);

        // Opened again: nothing is made twice, and the request is there as it was.
        let db = NativeDb::open(&path).await.unwrap();
        let kept: (String, String, String) = sqlx::query_as("SELECT state, requested_by, selection FROM start_requests").fetch_one(db.pool()).await.unwrap();
        assert_eq!(kept, ("pending".to_string(), "driver".to_string(), "{\"model\":\"opus\",\"effort\":null}".to_string()));
        // A task has one open request at most, and a start operation claims one request at most.
        let second = sqlx::query("INSERT INTO start_requests (project, task_id, requested_by, selection, checkout_path, state, next_check_at, created_at) VALUES ('pilot', 7, 'user', '{}', '/n/pilot', 'pending', 'then', 'then')").execute(db.pool()).await;
        assert!(second.is_err(), "a second open request of one task was taken");
        let states = sqlx::query("INSERT INTO start_requests (project, task_id, requested_by, selection, checkout_path, state, next_check_at, created_at) VALUES ('pilot', 8, 'user', '{}', '/n/pilot', 'waiting', 'then', 'then')").execute(db.pool()).await;
        assert!(states.is_err(), "a state that is none of the five was taken");
        sqlx::query("UPDATE start_requests SET state = 'claimed', claim_op = 5").execute(db.pool()).await.unwrap();
        let twice = sqlx::query("INSERT INTO start_requests (project, task_id, requested_by, selection, checkout_path, state, claim_op, next_check_at, created_at) VALUES ('pilot', 9, 'user', '{}', '/n/pilot', 'settled', 5, 'then', 'then')").execute(db.pool()).await;
        assert!(twice.is_err(), "one start operation claimed two requests");
        db.close().await;

        // A file from schema 1 gets them with its step, and a new file with its tables.
        let old = NativeDb::file_under(&dir.path().join("old"));
        schema_1_file(&old).await;
        let brought = NativeDb::open(&old).await.unwrap();
        let made = NativeDb::open(&NativeDb::file_under(&dir.path().join("new"))).await.unwrap();
        for db in [&brought, &made] {
            assert_eq!(version(db).await, SCHEMA_VERSION);
            assert!(!columns(db.pool(), "start_requests").await.is_empty());
        }
        brought.close().await;
        made.close().await;
    }

    /// A file as a build of schema 4 left it: schema 3's file with its start
    /// requests, and a run that was last seen idle, an hour before.
    async fn schema_4_file(path: &Path) {
        schema_3_file(path).await;
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(path)).await.unwrap();
        sqlx::raw_sql(UPGRADE_3_TO_4).execute(&pool).await.unwrap();
        sqlx::query("UPDATE runs SET sight = 'idle', last_seen_at = '2026-11-23T10:00:00.000Z' WHERE id = 11").execute(&pool).await.unwrap();
        sqlx::query("PRAGMA user_version = 4").execute(&pool).await.unwrap();
        pool.close().await;
    }

    /// Schema 5 adds, on a run, what is kept apart from what the list shows
    /// now: why that is not known (`unknown_because`), and when the session
    /// was last seen alive, and how (`last_alive_sight`, `last_alive_at`).
    /// Brought from schema 4, a run keeps all it had. Up to schema 4 a run's
    /// `sight` and `last_seen_at` were the last look that said something
    /// certain, and when: of a run whose word is one of a session that has a
    /// process, that is its last sighting alive, and the step writes it so,
    /// exactly. Of any other run nothing is known of it yet.
    #[tokio::test]
    async fn a_schema_4_file_is_brought_through_schema_5_with_its_runs_as_they_were() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_4_file(&path).await;
        // Beside the run last seen idle: one last seen with no process, and one never seen.
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();
        for sql in [
            "INSERT INTO runs (id, task_id, name_tag, sight, last_seen_at, started_at) VALUES (12, 7, 'bhq-pilot-t3-r2-cd34', 'no_process', '2026-11-23T09:00:00.000Z', 'then')",
            "INSERT INTO runs (id, task_id, name_tag, sight, started_at) VALUES (13, 7, 'bhq-pilot-t3-r3-ef56', 'unknown', 'then')",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        pool.close().await;
        assert_eq!(raw(&path, "runs").await.0, 4);

        let db = NativeDb::open(&path).await.expect("a schema 4 file was not opened");
        assert_eq!((version(&db).await, SCHEMA_VERSION), (11, 11));
        let kept: (String, String, String, Option<String>, Option<String>, Option<String>) =
            sqlx::query_as("SELECT name_tag, sight, last_seen_at, unknown_because, last_alive_sight, last_alive_at FROM runs WHERE id = 11").fetch_one(db.pool()).await.unwrap();
        assert_eq!(kept, ("bhq-pilot-t3-r1-ab12".into(), "idle".into(), "2026-11-23T10:00:00.000Z".into(), None, Some("idle".into()), Some("2026-11-23T10:00:00.000Z".into())));
        let others: Vec<(i64, Option<String>, Option<String>)> = sqlx::query_as("SELECT id, last_alive_sight, last_alive_at FROM runs WHERE id IN (12, 13) ORDER BY id").fetch_all(db.pool()).await.unwrap();
        assert_eq!(others, [(12, None, None), (13, None, None)], "a sighting alive was made up for a run never seen alive on record");
        assert_eq!(sqlx::query_scalar::<_, String>("SELECT actor FROM task_archive_events WHERE task_id = 7").fetch_one(db.pool()).await.unwrap(), "driver");
        db.close().await;

        // Opened again: no step is taken twice.
        let db = NativeDb::open(&path).await.expect("a file brought to schema 6 was not opened again");
        assert_eq!(version(&db).await, SCHEMA_VERSION);
        db.close().await;
    }

    /// A file as a build of schema 5 left it: schema 4's file brought to
    /// schema 5, with a run seen alive beside its reason and its last
    /// sighting alive.
    async fn schema_5_file(path: &Path) {
        schema_4_file(path).await;
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(path)).await.unwrap();
        sqlx::raw_sql(UPGRADE_4_TO_5).execute(&pool).await.unwrap();
        sqlx::query("UPDATE runs SET sight = 'unknown', unknown_because = 'row_unclear: its state is `blocked`' WHERE id = 11").execute(&pool).await.unwrap();
        sqlx::query("PRAGMA user_version = 5").execute(&pool).await.unwrap();
        pool.close().await;
    }

    /// Schema 6 adds, on a run, what puts in doubt the session a command
    /// taking its short id alone would reach (`identity_doubt`). Brought from
    /// schema 5, a run keeps all it had, and is given no doubt: none was
    /// written before, and the next look writes it.
    #[tokio::test]
    async fn a_schema_5_file_is_brought_to_schema_6_with_its_runs_as_they_were() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_5_file(&path).await;
        assert_eq!(raw(&path, "runs").await.0, 5);

        let db = NativeDb::open(&path).await.expect("a schema 5 file was not opened");
        assert_eq!((version(&db).await, SCHEMA_VERSION), (11, 11));
        let kept: (String, String, Option<String>, Option<String>, Option<String>, Option<String>) =
            sqlx::query_as("SELECT name_tag, sight, unknown_because, last_alive_sight, last_alive_at, identity_doubt FROM runs WHERE id = 11").fetch_one(db.pool()).await.unwrap();
        assert_eq!(
            kept,
            (
                "bhq-pilot-t3-r1-ab12".into(),
                "unknown".into(),
                Some("row_unclear: its state is `blocked`".into()),
                Some("idle".into()),
                Some("2026-11-23T10:00:00.000Z".into()),
                None
            )
        );
        assert_eq!(sqlx::query_scalar::<_, String>("SELECT actor FROM task_archive_events WHERE task_id = 7").fetch_one(db.pool()).await.unwrap(), "driver");
        db.close().await;

        // Opened again: no step is taken twice.
        let db = NativeDb::open(&path).await.expect("a file brought to schema 6 was not opened again");
        assert_eq!(version(&db).await, SCHEMA_VERSION);
        db.close().await;
    }

    /// A file as a build of schema 6 left it: schema 5's file taken one step,
    /// with a message and a project as they were then.
    async fn schema_6_file(path: &Path) {
        schema_5_file(path).await;
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(path)).await.unwrap();
        sqlx::raw_sql(UPGRADE_5_TO_6).execute(&pool).await.unwrap();
        sqlx::query("UPDATE runs SET identity_doubt = 'short_id_in_doubt: its row has no short id', turn_ends = 4, turn_end_at = '2026-11-24T14:35:11.548Z' WHERE id = 11").execute(&pool).await.unwrap();
        // A run that ended with turn ends counted, and one that has counted none.
        sqlx::query("INSERT INTO runs (id, task_id, name_tag, sight, turn_ends, turn_end_at, started_at, ended_at) VALUES (21, 7, 'bhq-pilot-t3-r4-0a0a', 'gone', 2, '2026-11-23T10:00:00.000Z', 'then', 'then')").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO runs (id, task_id, name_tag, sight, started_at) VALUES (22, 7, 'bhq-pilot-t3-r5-0b0b', 'idle', 'then')").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO follow_ups (run_id, tag, text, from_actor, state, created_at) VALUES (11, 'fu-0123456789ab', 'Continue.', 'driver', 'queued', '2026-11-24T13:19:15.000Z')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("PRAGMA user_version = 6").execute(&pool).await.unwrap();
        pool.close().await;
    }

    /// Schema 7 adds, on a run, what is known of a turn an API error ended,
    /// of the turn ends heard and counted from the record, and of a pause;
    /// on a message, that bot-hq wrote it; on a project, its pause. Brought
    /// from schema 6, every row keeps all it had, and is given none of it:
    /// no failed turn, no tries, nothing heard or recovered, no pause, and
    /// every message is somebody's own.
    #[tokio::test]
    async fn a_schema_6_file_is_brought_to_schema_7_with_its_rows_as_they_were() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_6_file(&path).await;
        let before = raw(&path, "runs").await;
        assert_eq!(before.0, 6);

        let db = NativeDb::open(&path).await.expect("a schema 6 file was not opened");
        assert_eq!((version(&db).await, SCHEMA_VERSION), (11, 11));
        let kept: (String, String, Option<String>, i64, Option<String>) =
            sqlx::query_as("SELECT name_tag, sight, identity_doubt, turn_ends, turn_end_at FROM runs WHERE id = 11").fetch_one(db.pool()).await.unwrap();
        assert_eq!(
            kept,
            ("bhq-pilot-t3-r1-ab12".into(), "unknown".into(), Some("short_id_in_doubt: its row has no short id".into()), 4, Some("2026-11-24T14:35:11.548Z".into()))
        );
        let added: (Option<String>, Option<String>, i64, Option<String>, Option<String>, i64) =
            sqlx::query_as("SELECT failed_turn_at, failed_turn_error, retries, retry_at, recovered_to, resume_owed FROM runs WHERE id = 11").fetch_one(db.pool()).await.unwrap();
        // Its cursor over its session's record is at its last counted turn end, with that turn
        // end's receipt: what its record holds after it is judged like a new run's.
        assert_eq!(added, (None, None, 0, None, Some("2026-11-24T14:35:11.548Z".into()), 0));
        let receipts: Vec<(i64, Option<String>, String)> = sqlx::query_as("SELECT run_id, prompt_id, heard_at FROM turn_end_receipts ORDER BY id").fetch_all(db.pool()).await.unwrap();
        assert_eq!(receipts, [(11, None, "2026-11-24T14:35:11.548Z".to_string())]);
        // A run that ended, and one with no turn end counted, are given neither: the first is
        // judged no more, the second gets its cursor at its first judging.
        let others: Vec<(i64, Option<String>)> = sqlx::query_as("SELECT id, recovered_to FROM runs WHERE id <> 11 ORDER BY id").fetch_all(db.pool()).await.unwrap();
        assert!(others.len() >= 2 && others.iter().all(|(_, cursor)| cursor.is_none()), "{others:?}");
        let message: (String, String, String, Option<String>) = sqlx::query_as("SELECT tag, from_actor, state, by_bot_hq FROM follow_ups WHERE tag = 'fu-0123456789ab'").fetch_one(db.pool()).await.unwrap();
        assert_eq!(message, ("fu-0123456789ab".into(), "driver".into(), "queued".into(), None));
        let paused: Vec<(Option<String>, Option<String>)> = sqlx::query_as("SELECT paused_at, paused_by FROM projects_native").fetch_all(db.pool()).await.unwrap();
        assert!(paused.iter().all(|row| *row == (None, None)), "{paused:?}");
        assert_eq!(columns(db.pool(), "turn_end_receipts").await, ["id", "run_id", "prompt_id", "heard_at"].map(String::from));
        // The rows of every table are as many as before.
        let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runs").fetch_one(db.pool()).await.unwrap();
        assert!(runs >= 1);
        db.close().await;

        // Opened again: no step is taken twice.
        let db = NativeDb::open(&path).await.expect("a file upgraded from schema 6 was not opened again");
        assert_eq!(version(&db).await, SCHEMA_VERSION);
        db.close().await;
    }

    /// A step to schema 7 that cannot be taken whole is not taken at all.
    #[tokio::test]
    async fn a_step_to_schema_7_that_fails_leaves_the_file_at_schema_6() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_6_file(&path).await;
        // One of the step's columns is there already, as no build of this area left it.
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();
        sqlx::query("ALTER TABLE follow_ups ADD COLUMN by_bot_hq TEXT").execute(&pool).await.unwrap();
        pool.close().await;
        let before = raw(&path, "runs").await;
        assert_eq!(before.0, 6);

        let failed = NativeDb::open(&path).await.err().expect("a step that cannot be taken whole was taken");
        assert!(format!("{failed:#}").contains("schema 7"), "{failed:#}");
        assert_eq!(raw(&path, "runs").await, before, "the runs' columns added before the one that failed were kept");
    }

    async fn schema_7_file(path: &Path) {
        schema_6_file(path).await;
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(path)).await.unwrap();
        sqlx::raw_sql(UPGRADE_6_TO_7).execute(&pool).await.unwrap();
        sqlx::raw_sql(TURN_END_RECEIPTS).execute(&pool).await.unwrap();
        sqlx::raw_sql(SEED_6_TO_7).execute(&pool).await.unwrap();
        sqlx::query("UPDATE runs SET failed_turn_at = '2026-11-30T09:00:00.000Z', failed_turn_error = 'rate_limit', retries = 2 WHERE id = 11").execute(&pool).await.unwrap();
        sqlx::query("PRAGMA user_version = 7").execute(&pool).await.unwrap();
        pool.close().await;
    }

    /// Schema 8 adds, on a run, the config folder its session runs under and
    /// the saved model row it was started on: what was asked, and what its
    /// record shows. Brought from schema 7, every row keeps all it had and is
    /// given none of it: a run from before this schema ran under Claude
    /// Code's default folder (the launcher dropped the variable), named no
    /// row, and nothing of its record has been read for a model.
    #[tokio::test]
    async fn a_schema_7_file_is_brought_to_schema_8_with_its_rows_as_they_were() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_7_file(&path).await;
        let before = raw(&path, "runs").await;
        assert_eq!(before.0, 7);

        let db = NativeDb::open(&path).await.expect("a schema 7 file was not opened");
        assert_eq!((version(&db).await, SCHEMA_VERSION), (11, 11));
        let kept: (String, String, Option<String>, i64, Option<String>, Option<String>, Option<String>, i64) =
            sqlx::query_as("SELECT name_tag, sight, identity_doubt, turn_ends, recovered_to, failed_turn_at, failed_turn_error, retries FROM runs WHERE id = 11").fetch_one(db.pool()).await.unwrap();
        assert_eq!(
            kept,
            (
                "bhq-pilot-t3-r1-ab12".into(),
                "unknown".into(),
                Some("short_id_in_doubt: its row has no short id".into()),
                4,
                Some("2026-11-24T14:35:11.548Z".into()),
                Some("2026-11-30T09:00:00.000Z".into()),
                Some("rate_limit".into()),
                2
            )
        );
        let added: Vec<(Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>, Option<String>)> =
            sqlx::query_as("SELECT account_dir, model_row, model_label, model_asked, effort_asked, model_seen, effort_seen, model_seen_at FROM runs ORDER BY id").fetch_all(db.pool()).await.unwrap();
        assert!(added.len() >= 3 && added.iter().all(|row| *row == (None, None, None, None, None, None, None, None)), "{added:?}");
        let receipts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM turn_end_receipts").fetch_one(db.pool()).await.unwrap();
        assert_eq!(receipts, 1, "schema 7's receipts were kept");
        assert_eq!(columns(db.pool(), "runs").await, columns(NativeDb::memory().await.unwrap().pool(), "runs").await, "a file brought to schema 8 has a new file's columns");
        db.close().await;

        // Opened again: no step is taken twice.
        let db = NativeDb::open(&path).await.expect("a file brought to schema 8 was not opened again");
        assert_eq!(version(&db).await, SCHEMA_VERSION);
        db.close().await;
    }

    /// A step to schema 8 that cannot be taken whole is not taken at all.
    #[tokio::test]
    async fn a_step_to_schema_8_that_fails_leaves_the_file_at_schema_7() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_7_file(&path).await;
        // The step's last column is there already, as no build of this area left it.
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();
        sqlx::query("ALTER TABLE runs ADD COLUMN model_seen_at TEXT").execute(&pool).await.unwrap();
        pool.close().await;
        let before = raw(&path, "runs").await;
        assert_eq!(before.0, 7);

        let failed = NativeDb::open(&path).await.err().expect("a step that cannot be taken whole was taken");
        assert!(format!("{failed:#}").contains("schema 8"), "{failed:#}");
        assert_eq!(raw(&path, "runs").await, before, "the columns added before the one that failed were kept");
    }

    async fn schema_8_file(path: &Path) {
        schema_7_file(path).await;
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(path)).await.unwrap();
        sqlx::raw_sql(UPGRADE_7_TO_8).execute(&pool).await.unwrap();
        sqlx::query("UPDATE runs SET account_dir = '/Users/u/.claude-acct-2', model_row = 'row-1', model_label = 'Opus', model_asked = 'opus', effort_asked = 'high' WHERE id = 11")
            .execute(&pool)
            .await
            .unwrap();
        // A start still waiting and one claimed, and a copy of a session.
        sqlx::query("INSERT INTO start_requests (project, task_id, requested_by, selection, checkout_path, state, next_check_at, created_at) VALUES ('pilot', 7, 'driver', '{\"model_id\":\"row-1\"}', '/n/pilot', 'pending', 'then', 'then')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO copies (run_id, claude_session_id, cwd, first_seen_at) VALUES (11, 'abc', '/w/copy', 'then')").execute(&pool).await.unwrap();
        sqlx::query("PRAGMA user_version = 8").execute(&pool).await.unwrap();
        pool.close().await;
    }

    /// Every row of `table`, each value of each named column `quote`d (its
    /// type and its value), for a before-and-after comparison.
    /// (`json_array(*)` is no help here: SQLite reads it as no arguments.)
    async fn rows_of(pool: &SqlitePool, table: &str, columns: &[String]) -> Vec<String> {
        let values = columns.iter().map(|c| format!("quote(\"{c}\")")).collect::<Vec<_>>().join(" || '|' || ");
        sqlx::query_scalar(&format!("SELECT {values} FROM \"{table}\" ORDER BY rowid")).fetch_all(pool).await.unwrap()
    }

    /// Every row of every table, with all of its columns.
    async fn every_row(pool: &SqlitePool, tables: &[&str]) -> Vec<(String, Vec<String>)> {
        let mut all = Vec::new();
        for table in tables {
            let named = columns(pool, table).await;
            all.push((table.to_string(), rows_of(pool, table, &named).await));
        }
        all
    }

    /// Schema 9 adds a run's runtime and the records of a Codex run. Brought
    /// from schema 8, every row of every table keeps all it had, every run is
    /// a Claude Code run (which is true of it), and no Codex record is made.
    #[tokio::test]
    async fn a_schema_8_file_is_brought_to_schema_9_with_its_rows_as_they_were() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_8_file(&path).await;
        let tables = ["projects_native", "tasks", "task_archive_events", "ops", "follow_ups", "start_requests", "turn_end_receipts", "copies"];
        let before = {
            let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();
            let rows = every_row(&pool, &tables).await;
            let named = columns(&pool, "runs").await;
            let runs = rows_of(&pool, "runs", &named).await;
            pool.close().await;
            (rows, runs, named)
        };
        assert_eq!(raw(&path, "runs").await.0, 8);
        assert!(before.1.len() >= 3, "{before:?}");
        assert!(before.0.iter().all(|(table, rows)| !rows.is_empty() || *table == "projects_native"), "every table of the fixture has rows to keep: {before:?}");

        let db = NativeDb::open(&path).await.expect("a schema 8 file was not opened");
        assert_eq!((version(&db).await, SCHEMA_VERSION), (11, 11));
        assert_eq!(every_row(db.pool(), &tables).await, before.0, "a table's rows changed");
        // A run's row is what it was in each of schema 8's columns, with `runtime` added last.
        assert_eq!(rows_of(db.pool(), "runs", &before.2).await, before.1, "a run's values changed");
        assert_eq!(columns(db.pool(), "runs").await, [before.2.clone(), vec!["runtime".to_string()]].concat());
        let runtimes: Vec<(String,)> = sqlx::query_as("SELECT DISTINCT runtime FROM runs").fetch_all(db.pool()).await.unwrap();
        assert_eq!(runtimes, [("claude_code".to_string(),)]);
        let codex: (i64, i64) = sqlx::query_as("SELECT (SELECT COUNT(*) FROM codex_runs), (SELECT COUNT(*) FROM codex_turns)").fetch_one(db.pool()).await.unwrap();
        assert_eq!(codex, (0, 0));
        let fresh = NativeDb::memory().await.unwrap();
        for table in ["runs", "codex_runs", "codex_turns"] {
            assert_eq!(columns(db.pool(), table).await, columns(fresh.pool(), table).await, "{table}: a file brought to schema 9 has a new file's columns");
        }
        assert_eq!(archive_objects_of(db.pool()).await, archive_objects_of(fresh.pool()).await, "the same indexes and triggers");

        // The comparison sees a value: one changed in place, the count of
        // rows the same, is caught.
        sqlx::query("UPDATE runs SET model_label = 'Sonnet' WHERE id = 11").execute(db.pool()).await.unwrap();
        assert_ne!(rows_of(db.pool(), "runs", &before.2).await, before.1, "a changed run value went unseen");
        sqlx::query("UPDATE follow_ups SET text = 'Stop.' WHERE id = (SELECT MIN(id) FROM follow_ups)").execute(db.pool()).await.unwrap();
        assert_ne!(every_row(db.pool(), &tables).await, before.0, "a changed follow-up went unseen");
        db.close().await;
        db.close().await;

        let db = NativeDb::open(&path).await.expect("a file brought to schema 9 was not opened again");
        assert_eq!(version(&db).await, SCHEMA_VERSION);
        db.close().await;
    }

    /// A step to schema 9 that cannot be taken whole is not taken at all.
    #[tokio::test]
    async fn a_step_to_schema_9_that_fails_leaves_the_file_at_schema_8() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_8_file(&path).await;
        // The step's guards name a table that is there already in another shape.
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();
        sqlx::query("CREATE TABLE codex_turns (id INTEGER PRIMARY KEY)").execute(&pool).await.unwrap();
        pool.close().await;
        let before = raw(&path, "runs").await;
        assert_eq!(before.0, 8);

        let failed = NativeDb::open(&path).await.err().expect("a step that cannot be taken whole was taken");
        assert!(format!("{failed:#}").contains("schema 9"), "{failed:#}");
        assert_eq!(raw(&path, "runs").await, before, "the runtime column was kept from a step not taken");
        assert!(raw(&path, "codex_runs").await.1.is_empty(), "a table of the step was kept");
    }

    /// The database holds a Codex run's shape whatever writes it.
    #[tokio::test]
    async fn a_codex_runs_records_are_held_in_shape() {
        let db = NativeDb::memory().await.unwrap();
        let task = task(&db, "pilot", 1, "running").await.unwrap();
        let claude = run(&db, task, "bhq-pilot-t1-r1-a1b2").await.unwrap();
        let codex = |tag: &'static str, worktree: &'static str| {
            sqlx::query("INSERT INTO runs (task_id, name_tag, worktree_path, runtime) VALUES (?, ?, ?, 'codex')").bind(task).bind(tag).bind(worktree)
        };
        let first = codex("bhq-pilot-t1-r2-c0de", "/w/r2").execute(db.pool()).await.unwrap().last_insert_rowid();
        assert!(codex("bhq-pilot-t1-r3-c0de", "/w/r2").execute(db.pool()).await.is_err(), "two Codex runs in one worktree");
        sqlx::query("UPDATE runs SET worktree_path = '/w/r2' WHERE id = ?").bind(claude).execute(db.pool()).await.expect("a Claude run's worktree is not a Codex run's concern");
        let runtime_change = sqlx::query("UPDATE runs SET runtime = 'codex' WHERE id = ?").bind(claude).execute(db.pool()).await.unwrap_err();
        assert!(runtime_change.to_string().contains("runtime_is_fixed"), "{runtime_change}");
        assert!(sqlx::query("INSERT INTO runs (task_id, name_tag, runtime) VALUES (?, 'bhq-x', 'other')").bind(task).execute(db.pool()).await.is_err());

        let record = |run: i64| sqlx::query("INSERT INTO codex_runs (run_id, home, created_at) VALUES (?, '/h', 'now')").bind(run);
        let wrong = record(claude).execute(db.pool()).await.unwrap_err();
        assert!(wrong.to_string().contains("codex_run_of_codex"), "{wrong}");
        record(first).execute(db.pool()).await.unwrap();
        let state: String = sqlx::query_scalar("SELECT dispatch_state FROM codex_runs WHERE run_id = ?").bind(first).fetch_one(db.pool()).await.unwrap();
        assert_eq!(state, "none");
        assert!(sqlx::query("UPDATE codex_runs SET dispatch_state = 'maybe' WHERE run_id = ?").bind(first).execute(db.pool()).await.is_err());

        let receipt = |turn: &'static str, status: &'static str| {
            sqlx::query("INSERT INTO codex_turns (run_id, thread_id, turn_id, status, seen_at) VALUES (?, 't', ?, ?, 'now')").bind(first).bind(turn).bind(status)
        };
        receipt("u1", "completed").execute(db.pool()).await.unwrap();
        assert!(receipt("u1", "completed").execute(db.pool()).await.is_err(), "a turn end counted twice");
        assert!(receipt("u2", "inProgress").execute(db.pool()).await.is_err(), "a turn that has not ended");
    }

    /// A schema 9 file with three Codex runs: run 31 alive, three turn ends
    /// counted and one said; run 32 ended, both said; run 33 ended, two
    /// counted and none said.
    async fn schema_9_file(path: &Path) {
        schema_8_file(path).await;
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(path)).await.unwrap();
        for step in [UPGRADE_8_TO_9, CODEX_RUNS, CODEX_GUARDS] {
            sqlx::raw_sql(step).execute(&pool).await.unwrap();
        }
        sqlx::query("INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (40, 'pilot', 40, 'tasks/040-x.md', 'x', 'running', 'then', 'then')")
            .execute(&pool)
            .await
            .unwrap();
        for (run, ended, counted, told) in [(31, None, 3, 1), (32, Some("then"), 2, 2), (33, Some("then"), 2, 0)] {
            sqlx::query("INSERT INTO runs (id, task_id, name_tag, worktree_path, runtime, turn_ends, told_turn_ends, ended_at) VALUES (?, 40, ?, ?, 'codex', ?, ?, ?)")
                .bind(run)
                .bind(format!("bhq-pilot-t40-r{run}"))
                .bind(format!("/w/{run}"))
                .bind(counted)
                .bind(told)
                .bind(ended)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO codex_runs (run_id, home, thread_id, created_at) VALUES (?, '/h', ?, 'then')").bind(run).bind(format!("th-{run}")).execute(&pool).await.unwrap();
            for turn in 1..=counted {
                sqlx::query("INSERT INTO codex_turns (run_id, thread_id, turn_id, status, seen_at) VALUES (?, ?, ?, 'completed', 'then')")
                    .bind(run)
                    .bind(format!("th-{run}"))
                    .bind(format!("tu-{run}-{turn}"))
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        }
        sqlx::query("PRAGMA user_version = 9").execute(&pool).await.unwrap();
        pool.close().await;
    }

    /// Schema 10 adds the outbox, the losses, the context readings and the
    /// commits of Codex runs. Brought from schema 9, every row keeps all it
    /// had, and each turn end counted and never said gets an unsaid outbox
    /// row, an ended run's too; those said before are history and get none.
    #[tokio::test]
    async fn a_schema_9_file_is_brought_to_schema_10_with_its_unsaid_turn_ends_in_the_outbox() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_9_file(&path).await;
        let tables = ["projects_native", "tasks", "task_archive_events", "ops", "follow_ups", "start_requests", "turn_end_receipts", "copies", "runs", "codex_runs", "codex_turns"];
        let before = {
            let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();
            let mut kept = Vec::new();
            for table in tables {
                let named = columns(&pool, table).await;
                kept.push((table, named.clone(), rows_of(&pool, table, &named).await));
            }
            pool.close().await;
            kept
        };
        assert_eq!(raw(&path, "runs").await.0, 9);

        let db = NativeDb::open(&path).await.expect("a schema 9 file was not opened");
        assert_eq!((version(&db).await, SCHEMA_VERSION), (11, 11));
        for (table, named, rows) in &before {
            assert_eq!(&rows_of(db.pool(), table, named).await, rows, "{table}: a row changed");
        }
        let outbox: Vec<(i64, String, i64, Option<i64>, Option<String>)> =
            sqlx::query_as("SELECT run_id, turn_id, count, said_count, acknowledged_at FROM codex_turn_outbox ORDER BY run_id, count").fetch_all(db.pool()).await.unwrap();
        assert_eq!(
            outbox,
            [(31, "tu-31-2".to_string(), 2, None, None), (31, "tu-31-3".to_string(), 3, None, None), (33, "tu-33-1".to_string(), 1, None, None), (33, "tu-33-2".to_string(), 2, None, None)]
        );
        let provisional: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM codex_turns WHERE provisional <> 0").fetch_one(db.pool()).await.unwrap();
        assert_eq!(provisional, 0);
        let fresh = NativeDb::memory().await.unwrap();
        for table in ["runs", "codex_runs", "codex_turns", "codex_turn_outbox", "codex_commits", "codex_run_losses"] {
            assert_eq!(columns(db.pool(), table).await, columns(fresh.pool(), table).await, "{table}: a file brought to schema 10 has a new file's columns");
        }
        assert_eq!(archive_objects_of(db.pool()).await, archive_objects_of(fresh.pool()).await, "the same indexes and triggers");
        db.close().await;

        let db = NativeDb::open(&path).await.expect("a file brought to schema 10 was not opened again");
        let again: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM codex_turn_outbox").fetch_one(db.pool()).await.unwrap();
        assert_eq!(again, 4, "a second open backfilled again");
        db.close().await;
    }

    /// A step to schema 10 that cannot be taken whole is not taken at all.
    #[tokio::test]
    async fn a_step_to_schema_10_that_fails_leaves_the_file_at_schema_9() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_9_file(&path).await;
        // The step's last column of a Codex run is there already: the columns before it, the
        // outbox and its backfill would otherwise be kept.
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();
        sqlx::query("ALTER TABLE codex_runs ADD COLUMN context_seen_at TEXT").execute(&pool).await.unwrap();
        pool.close().await;
        let before = (raw(&path, "codex_runs").await, raw(&path, "codex_turns").await);
        assert_eq!(before.0 .0, 9);

        let failed = NativeDb::open(&path).await.err().expect("a step that cannot be taken whole was taken");
        assert!(format!("{failed:#}").contains("schema 10"), "{failed:#}");
        assert_eq!((raw(&path, "codex_runs").await, raw(&path, "codex_turns").await), before, "a column of the step was kept");
        assert!(raw(&path, "codex_turn_outbox").await.1.is_empty(), "the outbox of a step not taken was kept");
        assert!(raw(&path, "codex_commits").await.1.is_empty(), "the commits of a step not taken were kept");
    }

    /// The database holds the outbox's and the commits' shape whatever writes them.
    #[tokio::test]
    async fn the_outbox_and_the_commits_are_held_in_shape() {
        let db = NativeDb::memory().await.unwrap();
        let task = task(&db, "pilot", 1, "running").await.unwrap();
        let run = sqlx::query("INSERT INTO runs (task_id, name_tag, worktree_path, runtime) VALUES (?, 'bhq-pilot-t1-r1-c0de', '/w/r1', 'codex')")
            .bind(task)
            .execute(db.pool())
            .await
            .unwrap()
            .last_insert_rowid();
        let row = |turn: &'static str, count: i64, said: Option<i64>, said_at: Option<&'static str>, acked: Option<&'static str>| {
            sqlx::query("INSERT INTO codex_turn_outbox (run_id, thread_id, turn_id, count, created_at, said_count, said_at, journal_id, acknowledged_at) VALUES (?, 't', ?, ?, 'now', ?, ?, ?, ?)")
                .bind(run)
                .bind(turn)
                .bind(count)
                .bind(said)
                .bind(said_at)
                .bind(acked.map(|_| 41_i64))
                .bind(acked)
        };
        row("u1", 1, None, None, None).execute(db.pool()).await.unwrap();
        assert!(row("u1", 2, None, None, None).execute(db.pool()).await.is_err(), "one turn twice in the outbox");
        assert!(row("u2", 0, None, None, None).execute(db.pool()).await.is_err(), "a count of nothing");
        assert!(row("u3", 3, Some(2), Some("now"), None).execute(db.pool()).await.is_err(), "said under an event that does not cover it");
        assert!(row("u4", 4, Some(4), None, None).execute(db.pool()).await.is_err(), "said with no time");
        assert!(row("u5", 5, None, None, Some("now")).execute(db.pool()).await.is_err(), "acknowledged unsaid");
        row("u6", 6, Some(7), Some("now"), Some("now")).execute(db.pool()).await.unwrap();
        // An acknowledgement names the journal row that holds it: one without would drop the turn end from every replay.
        let unnamed = sqlx::query("INSERT INTO codex_turn_outbox (run_id, thread_id, turn_id, count, created_at, said_count, said_at, acknowledged_at) VALUES (?, 't', 'u7', 7, 'now', 7, 'now', 'now')");
        assert!(unnamed.bind(run).execute(db.pool()).await.is_err(), "acknowledged with no journal row");

        let commit = |state: &'static str, by: &'static str| {
            sqlx::query("INSERT INTO codex_commits (run_id, requested_by, message, branch, state, started_at) VALUES (?, ?, 'm', 'bhq/x', ?, 'now')").bind(run).bind(by).bind(state)
        };
        commit("running", "driver").execute(db.pool()).await.unwrap();
        assert!(commit("pushed", "driver").execute(db.pool()).await.is_err());
        assert!(commit("running", "codex").execute(db.pool()).await.is_err());
        sqlx::query("INSERT INTO codex_runs (run_id, home, created_at) VALUES (?, '/h', 'now')").bind(run).execute(db.pool()).await.unwrap();
        assert!(sqlx::query("UPDATE codex_runs SET lost_continued_by = 'worker' WHERE run_id = ?").bind(run).execute(db.pool()).await.is_err());
        sqlx::query("INSERT INTO codex_turns (run_id, thread_id, turn_id, status, seen_at) VALUES (?, 't', 'u1', 'interrupted', 'now')").bind(run).execute(db.pool()).await.unwrap();
        assert!(sqlx::query("UPDATE codex_turns SET provisional = 2").execute(db.pool()).await.is_err());
    }

    #[tokio::test]
    async fn a_new_file_and_files_brought_from_schemas_1_3_4_and_5_have_the_same_runs() {
        let dir = tempfile::tempdir().unwrap();
        let new = NativeDb::open(&NativeDb::file_under(&dir.path().join("new"))).await.unwrap();
        let made = columns(new.pool(), "runs").await;
        let last = [
            "unknown_because", "last_alive_sight", "last_alive_at", "identity_doubt", "failed_turn_at", "failed_turn_error", "retries", "retry_at", "recovered_to", "resume_owed",
            "account_dir", "model_row", "model_label", "model_asked", "effort_asked", "model_seen", "effort_seen", "model_seen_at",
            "runtime",
        ]
        .map(String::from);
        assert!(made.ends_with(&last), "{made:?}");
        for which in ["one", "three", "four", "five"] {
            let path = NativeDb::file_under(&dir.path().join(which));
            match which {
                "one" => schema_1_file(&path).await,
                "three" => schema_3_file(&path).await,
                "four" => schema_4_file(&path).await,
                _ => schema_5_file(&path).await,
            }
            let brought = NativeDb::open(&path).await.unwrap();
            assert_eq!(columns(brought.pool(), "runs").await, made, "brought from schema {which}");
            assert_eq!(version(&brought).await, SCHEMA_VERSION);
            brought.close().await;
        }
        new.close().await;
    }

    /// What a run was last seen alive as is one of the three words a session
    /// that has a process is seen with, and no other.
    #[tokio::test]
    async fn a_run_was_last_seen_alive_only_as_working_idle_or_waiting() {
        let db = NativeDb::memory().await.unwrap();
        let task = task(&db, "pilot", 1, "running").await.unwrap();
        let run = run(&db, task, "bhq-pilot-t1-r1-a1b2").await.unwrap();
        for alive in ["working", "idle", "waiting"] {
            sqlx::query("UPDATE runs SET last_alive_sight = ?, last_alive_at = 'then' WHERE id = ?").bind(alive).bind(run).execute(db.pool()).await.unwrap_or_else(|e| panic!("{alive}: {e}"));
        }
        for not_alive in ["no_process", "gone", "unknown", "asleep"] {
            assert!(sqlx::query("UPDATE runs SET last_alive_sight = ? WHERE id = ?").bind(not_alive).bind(run).execute(db.pool()).await.is_err(), "{not_alive} was taken");
        }
    }

    /// A step to schema 5 that cannot be taken whole is not taken at all.
    #[tokio::test]
    async fn a_step_to_schema_5_that_fails_leaves_the_file_at_schema_4() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_4_file(&path).await;
        // One of the step's columns is there already: its last statement fails after the others ran.
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();
        sqlx::query("ALTER TABLE runs ADD COLUMN last_alive_at TEXT").execute(&pool).await.unwrap();
        pool.close().await;
        let before = raw(&path, "runs").await;

        let failed = NativeDb::open(&path).await.err().expect("a step that cannot be taken whole was taken");
        assert!(format!("{failed:#}").contains("schema 5"), "{failed:#}");
        let after = raw(&path, "runs").await;
        assert_eq!(after, before);
        assert!(!after.1.iter().any(|column| column == "unknown_because"), "{:?}", after.1);
    }

    /// A step to schema 6 that cannot be taken whole is not taken at all.
    #[tokio::test]
    async fn a_step_to_schema_6_that_fails_leaves_the_file_at_schema_5() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_5_file(&path).await;
        // The step's column is there already, as a table no build of this area made.
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();
        sqlx::query("ALTER TABLE runs ADD COLUMN identity_doubt TEXT").execute(&pool).await.unwrap();
        pool.close().await;
        let before = raw(&path, "runs").await;
        assert_eq!(before.0, 5);

        let failed = NativeDb::open(&path).await.err().expect("a step that cannot be taken whole was taken");
        assert!(format!("{failed:#}").contains("schema 6"), "{failed:#}");
        assert_eq!(raw(&path, "runs").await, before);
    }

    /// A file of a schema this build does not read is refused before
    /// anything of `start_requests` is written to it.
    #[tokio::test]
    async fn prepare_refuses_a_newer_stamp_before_it_takes_the_start_requests_step() {
        // Past `open`'s own look: straight into `prepare`, as a file that changed in between would.
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        foreign_file(&path, SqliteJournalMode::Delete, SCHEMA_VERSION + 1).await;
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();
        assert!(NativeDb::prepare(pool).await.is_err(), "a file of a newer schema was prepared");
        let (stamp, columns) = raw(&path, "start_requests").await;
        assert_eq!((stamp, columns.is_empty()), (SCHEMA_VERSION + 1, true), "the step was taken on a file that is refused");
    }

    #[tokio::test]
    async fn a_refused_file_gets_no_start_requests() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        foreign_file(&path, SqliteJournalMode::Delete, SCHEMA_VERSION + 1).await;
        let before = std::fs::read(&path).unwrap();
        assert!(NativeDb::open(&path).await.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(raw(&path, "start_requests").await.1.is_empty());
    }

    async fn schema_10_file(path: &Path) {
        schema_9_file(path).await;
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(path)).await.unwrap();
        for step in [CODEX_10_TABLES, CODEX_10_COLUMNS, BACKFILL_9_TO_10] {
            sqlx::raw_sql(step).execute(&pool).await.unwrap();
        }
        sqlx::query("INSERT INTO codex_commits (run_id, requested_by, message, branch, state, started_at) VALUES (31, 'driver', 'm', 'bhq/x', 'succeeded', 'then')").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO codex_run_losses (run_id, lost_at, because, generation, survivors) VALUES (32, 'then', 'gone', 'g1', '[]')").execute(&pool).await.unwrap();
        sqlx::query("UPDATE codex_runs SET context_window = 475000 WHERE run_id = 31").execute(&pool).await.unwrap();
        sqlx::query("PRAGMA user_version = 10").execute(&pool).await.unwrap();
        pool.close().await;
    }

    /// Schema 11 adds the reviews and their outbox. Brought from schema 10,
    /// every row of every table keeps all it had, and the file has a new
    /// file's tables, indexes and triggers.
    #[tokio::test]
    async fn a_schema_10_file_is_brought_to_schema_11_with_its_rows_as_they_were() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_10_file(&path).await;
        let tables = [
            "projects_native", "tasks", "task_archive_events", "ops", "follow_ups", "start_requests", "turn_end_receipts", "copies", "runs", "codex_runs", "codex_turns",
            "codex_turn_outbox", "codex_commits", "codex_run_losses", "driver_turns", "driver_requests",
        ];
        let before = {
            let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();
            let kept = every_row(&pool, &tables).await;
            pool.close().await;
            kept
        };
        assert!(before.iter().filter(|(_, rows)| !rows.is_empty()).count() >= 6, "the fixture holds rows: {before:?}");
        assert_eq!(raw(&path, "reviews").await, (10, Vec::new()));

        let db = NativeDb::open(&path).await.expect("a schema 10 file was not opened");
        assert_eq!((version(&db).await, SCHEMA_VERSION), (11, 11));
        assert_eq!(every_row(db.pool(), &tables).await, before, "a row changed");
        let fresh = NativeDb::memory().await.unwrap();
        for table in ["reviews", "review_outbox"] {
            assert_eq!(columns(db.pool(), table).await, columns(fresh.pool(), table).await, "{table}");
        }
        assert_eq!(columns(fresh.pool(), "reviews").await.len() as i64, REVIEW_COLUMNS);
        assert_eq!(columns(fresh.pool(), "review_outbox").await.len() as i64, REVIEW_OUTBOX_COLUMNS);
        assert_eq!(archive_objects_of(db.pool()).await, archive_objects_of(fresh.pool()).await, "the same indexes and triggers");
        db.close().await;
        let db = NativeDb::open(&path).await.expect("a file brought to schema 11 was not opened again");
        assert_eq!(version(&db).await, 11);
        db.close().await;
    }

    /// A step to schema 11 that cannot be taken whole is not taken at all,
    /// and a `reviews` no build of this area made is not adopted.
    #[tokio::test]
    async fn a_step_to_schema_11_that_fails_leaves_the_file_at_schema_10() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        schema_10_file(&path).await;
        let pool = SqlitePoolOptions::new().max_connections(1).connect_with(SqliteConnectOptions::new().filename(&path)).await.unwrap();
        sqlx::query("CREATE TABLE reviews (x INTEGER)").execute(&pool).await.unwrap();
        pool.close().await;
        let before = (raw(&path, "reviews").await, std::fs::read(&path).unwrap());
        assert_eq!(before.0 .0, 10);

        let failed = NativeDb::open(&path).await.err().expect("a step onto someone else's reviews was taken");
        assert!(format!("{failed:#}").contains("schema 11"), "{failed:#}");
        assert_eq!(raw(&path, "reviews").await, before.0);
        assert!(raw(&path, "review_outbox").await.1.is_empty(), "the outbox of a step not taken was kept");
    }

    /// The database holds a review's shape whatever writes it.
    #[tokio::test]
    async fn a_review_is_held_in_shape() {
        let db = NativeDb::memory().await.unwrap();
        let insert = |request: &'static str, state: &'static str, ended: Option<&'static str>, findings: Option<&'static str>| {
            sqlx::query(
                "INSERT INTO reviews (project, request_id, request_sha256, requested_by, target, model_row, model, home, state, deadline_secs, created_at, ended_at, findings)
                 VALUES ('pilot', ?, 'h', 'driver', '{}', 'row', 'm', '/h', ?, 600, 'now', ?, ?)",
            )
            .bind(request)
            .bind(state)
            .bind(ended)
            .bind(findings)
        };
        let id = insert("a", "queued", None, None).execute(db.pool()).await.unwrap().last_insert_rowid();
        assert!(insert("a", "queued", None, None).execute(db.pool()).await.is_err(), "one request id twice in a project");
        assert!(insert("b", "reviewing", None, None).execute(db.pool()).await.is_err(), "an unknown state");
        assert!(insert("c", "completed", None, Some("[]")).execute(db.pool()).await.is_err(), "ended with no time");
        assert!(insert("d", "running", Some("now"), None).execute(db.pool()).await.is_err(), "open with an end time");
        assert!(insert("e", "completed", Some("now"), None).execute(db.pool()).await.is_err(), "completed with no findings");
        assert!(insert("f", "failed", Some("now"), Some("[]")).execute(db.pool()).await.is_err(), "findings of a review that failed");
        assert!(sqlx::query("UPDATE reviews SET deadline_secs = 5000 WHERE id = ?").bind(id).execute(db.pool()).await.is_err(), "a deadline past twenty minutes");
        assert!(sqlx::query("UPDATE reviews SET turn_id = 't' WHERE id = ?").bind(id).execute(db.pool()).await.is_err(), "a turn with no thread");
        sqlx::query("UPDATE reviews SET state = 'completed', ended_at = 'now', findings = '[]' WHERE id = ?").bind(id).execute(db.pool()).await.unwrap();
        assert!(sqlx::query("UPDATE reviews SET state = 'running', ended_at = NULL, findings = NULL WHERE id = ?").bind(id).execute(db.pool()).await.is_err(), "an ending undone");
        assert!(sqlx::query("UPDATE reviews SET delivered_at = 'now' WHERE id = ?").bind(id).execute(db.pool()).await.is_err(), "delivered to no run");
        sqlx::query("UPDATE reviews SET delivered_at = 'now', delivered_run = 3, delivered_task = 1, delivered_by = 'driver' WHERE id = ?").bind(id).execute(db.pool()).await.unwrap();
        let other = insert("g", "failed", Some("now"), None).execute(db.pool()).await.unwrap().last_insert_rowid();
        assert!(sqlx::query("UPDATE reviews SET delivered_at = 'now', delivered_run = 3 WHERE id = ?").bind(other).execute(db.pool()).await.is_err(), "a review that failed delivered");
        sqlx::query("INSERT INTO review_outbox (review_id, state, created_at) VALUES (?, 'completed', 'now')").bind(id).execute(db.pool()).await.unwrap();
        assert!(sqlx::query("INSERT INTO review_outbox (review_id, state, created_at) VALUES (?, 'failed', 'now')").bind(id).execute(db.pool()).await.is_err(), "one review said twice");
        assert!(sqlx::query("UPDATE review_outbox SET acknowledged_at = 'now' WHERE review_id = ?").bind(id).execute(db.pool()).await.is_err(), "acknowledged with no journal row");
        sqlx::query("UPDATE review_outbox SET acknowledged_at = 'now', journal_id = 7 WHERE review_id = ?").bind(id).execute(db.pool()).await.unwrap();
        assert!(sqlx::query("INSERT INTO review_outbox (review_id, state, created_at) VALUES (999, 'failed', 'now')").execute(db.pool()).await.is_err(), "the outbox of no review");
    }
}
