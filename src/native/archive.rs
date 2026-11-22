//! The archive of done tasks: where a project's finished work is put away so
//! that its planner stays readable.
//!
//! **Organization only.** Archiving writes two columns of the task's row
//! (`archived_at`, `archived_by`) and one line of history
//! (`task_archive_events`), and nothing else: not the task's file, not its
//! runs, not its operations or messages. A session of the task goes on as it
//! was, its terminal stays open, its worktree stays where it is, and it
//! counts against the project's limit exactly as before. The watcher, the
//! runner and the menu bar never read the archive.
//!
//! **An explicit word, about a done task only.** Nothing archives a task by
//! itself: not an upgrade, not a status. A task is archived when the user or
//! the project's Driver asks, and only while it is `done`. That is decided
//! where it is written, in one statement inside the writer's place
//! (`BEGIN IMMEDIATE`), so a window that still shows an older status, or a
//! mark that lands in the same instant, cannot archive a task that is not
//! done. The database holds the same rule for every other writer
//! (`db.rs`, `archive_objects!`): no row is archived unless it is done, and a
//! status that leaves `done` leaves the archive in the same statement, with
//! its line in the history (`reopened`).
//!
//! **Asked twice is done once.** Archiving an archived task, or restoring one
//! that is not archived, changes nothing and writes no history, and says so
//! (`already_archived`, `not_archived`). A restore gives back the same task:
//! the same id and number, file, runs and history; only the archive's two
//! columns are cleared.
//!
//! **One project at a time.** Each call names the project it acts for, and
//! a task of another project is answered exactly as a task that is not there
//! (`no_such_task`): nothing of it is read out or changed.

use anyhow::{bail, Result};
use serde::Serialize;
use specta::Type;

use crate::native::db::{now, NativeDb};
use crate::native::runner::Actor;

/// What an archiving or a restoring came to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ShelvedView {
    /// The task the call named.
    pub task: i64,
    /// One fixed word: `archived` and `restored` (this call changed it),
    /// `already_archived` and `not_archived` (it was so already: nothing was
    /// changed), `not_done` and `no_such_task` (refused: nothing was
    /// changed).
    pub code: String,
    /// Whether this call changed the task.
    pub changed: bool,
    /// The task's number as the planner shows it. `null` for `no_such_task`.
    pub number: Option<i64>,
    /// The task's status as the call left it. `null` for `no_such_task`.
    pub status: Option<String>,
    /// When the task was archived and by whom, as the call left it: `null`
    /// when it is not archived.
    pub archived_at: Option<String>,
    pub archived_by: Option<String>,
    /// The outcome in words.
    pub text: String,
}

impl ShelvedView {
    /// Whether the call was refused: nothing was changed, and asking the same
    /// again changes nothing either until the task itself changes.
    pub fn refused(&self) -> bool {
        matches!(self.code.as_str(), "not_done" | "no_such_task")
    }
}

/// What the archive's history keeps of one change, for a task's page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct ArchiveEventView {
    pub id: i64,
    /// `archived`, `restored`, or `reopened` (a change of the task's status
    /// away from done took the archive away).
    pub action: String,
    /// Who: `user` or `driver`; for `reopened`, whoever the status change
    /// names.
    pub by: Option<String>,
    /// The task's status at that change.
    pub status: Option<String>,
    pub at: String,
}

/// The task as one read inside the writer's place found it.
struct Row {
    number: i64,
    status: String,
    archived_at: Option<String>,
    archived_by: Option<String>,
}

async fn row_of(read: &mut sqlx::SqliteConnection, project: &str, task: i64) -> Result<Option<Row>> {
    let row: Option<(i64, String, Option<String>, Option<String>)> =
        sqlx::query_as("SELECT number, status, archived_at, archived_by FROM tasks WHERE id = ? AND project = ?").bind(task).bind(project).fetch_optional(&mut *read).await?;
    Ok(row.map(|(number, status, archived_at, archived_by)| Row { number, status, archived_at, archived_by }))
}

fn shelved(task: i64, code: &str, changed: bool, row: Option<&Row>, text: String) -> ShelvedView {
    ShelvedView {
        task,
        code: code.to_string(),
        changed,
        number: row.map(|row| row.number),
        status: row.map(|row| row.status.clone()),
        archived_at: row.and_then(|row| row.archived_at.clone()),
        archived_by: row.and_then(|row| row.archived_by.clone()),
        text,
    }
}

fn no_such_task(project: &str, task: i64) -> ShelvedView {
    shelved(task, "no_such_task", false, None, format!("there is no task {task} in the project `{project}`: nothing was changed"))
}

/// What is left as it was by an archiving or a restoring, in words.
const LEFT_AS_IT_WAS: &str = "Its file, its runs, any session of it, its terminal and its worktree are left as they were.";

/// Archive a done task of `project`, in `by`'s name. See the top of this file.
pub async fn archive(db: &NativeDb, project: &str, task: i64, by: Actor) -> Result<ShelvedView> {
    let at = now();
    let mut writing = db.begin_writing().await?;
    // Decided where it is written: done and not archived, at this moment, in this project.
    let written = sqlx::query("UPDATE tasks SET archived_at = ?1, archived_by = ?2, updated_at = ?1 WHERE id = ?3 AND project = ?4 AND status = 'done' AND archived_at IS NULL")
        .bind(&at)
        .bind(by.word())
        .bind(task)
        .bind(project)
        .execute(&mut *writing)
        .await?
        .rows_affected();
    let row = row_of(&mut writing, project, task).await?;
    if written == 1 {
        sqlx::query("INSERT INTO task_archive_events (task_id, action, actor, status, at) VALUES (?, 'archived', ?, 'done', ?)").bind(task).bind(by.word()).bind(&at).execute(&mut *writing).await?;
        writing.commit().await?;
        let row = row.as_ref();
        let number = row.map_or(task, |row| row.number);
        return Ok(shelved(task, "archived", true, row, format!("task {number} is archived: the planner lists it under Archived. {LEFT_AS_IT_WAS}")));
    }
    writing.rollback().await?;
    let Some(row) = row else {
        return Ok(no_such_task(project, task));
    };
    if row.archived_at.is_some() {
        let (when, who) = (row.archived_at.clone().unwrap_or_default(), row.archived_by.clone().unwrap_or_else(|| "nobody on record".into()));
        let text = format!("task {} was archived already, at {when} by {who}: nothing was changed", row.number);
        return Ok(shelved(task, "already_archived", false, Some(&row), text));
    }
    if row.status != "done" {
        let text = format!("task {} is {}, and only a done task is archived: nothing was changed", row.number, row.status);
        return Ok(shelved(task, "not_done", false, Some(&row), text));
    }
    // Done and not archived, read in the writer's place where the write found it otherwise.
    bail!("task {} could not be archived, for no reason that was found: nothing was changed", row.number)
}

/// Restore an archived task of `project`, in `by`'s name: it is the same
/// task, done as it was, back among the planner's tasks.
pub async fn restore(db: &NativeDb, project: &str, task: i64, by: Actor) -> Result<ShelvedView> {
    let at = now();
    let mut writing = db.begin_writing().await?;
    let written = sqlx::query("UPDATE tasks SET archived_at = NULL, archived_by = NULL, updated_at = ?1 WHERE id = ?2 AND project = ?3 AND archived_at IS NOT NULL")
        .bind(&at)
        .bind(task)
        .bind(project)
        .execute(&mut *writing)
        .await?
        .rows_affected();
    let row = row_of(&mut writing, project, task).await?;
    if written == 1 {
        let status = row.as_ref().map(|row| row.status.clone());
        sqlx::query("INSERT INTO task_archive_events (task_id, action, actor, status, at) VALUES (?, 'restored', ?, ?, ?)").bind(task).bind(by.word()).bind(status).bind(&at).execute(&mut *writing).await?;
        writing.commit().await?;
        let row = row.as_ref();
        let number = row.map_or(task, |row| row.number);
        return Ok(shelved(task, "restored", true, row, format!("task {number} is restored: it is among the planner's tasks again, as it was. {LEFT_AS_IT_WAS}")));
    }
    writing.rollback().await?;
    match row {
        None => Ok(no_such_task(project, task)),
        Some(row) => {
            let text = format!("task {} is not archived: nothing was changed", row.number);
            Ok(shelved(task, "not_archived", false, Some(&row), text))
        }
    }
}

/// The archive's history of a task, the oldest first.
pub async fn history(read: &mut sqlx::SqliteConnection, task: i64) -> Result<Vec<ArchiveEventView>> {
    let rows: Vec<(i64, String, Option<String>, Option<String>, String)> =
        sqlx::query_as("SELECT id, action, actor, status, at FROM task_archive_events WHERE task_id = ? ORDER BY id").bind(task).fetch_all(&mut *read).await?;
    Ok(rows.into_iter().map(|(id, action, by, status, at)| ArchiveEventView { id, action, by, status, at }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two projects. In `pilot`: task 1 done with a run that is not over,
    /// its terminal open, a message waiting and an operation of its own;
    /// task 2 of every other status by number. In `other`: task 1, done.
    async fn world(db: &NativeDb) {
        for sql in [
            "INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES ('pilot', '/u/pilot', '/n/pilot', 'git@example.invalid:pilot.git', 'then')",
            "INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES ('other', '/u/other', '/n/other', 'git@example.invalid:other.git', 'then')",
            "INSERT INTO tasks (id, project, number, file_path, title, status, status_by, status_at, created_at, updated_at) VALUES (1, 'pilot', 1, 'tasks/001-a.md', 'A', 'done', 'driver', 't0', 'then', 'then')",
            "INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (2, 'pilot', 2, 'tasks/002-b.md', 'B', 'idea', 'then', 'then')",
            "INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (3, 'pilot', 3, 'tasks/003-c.md', 'C', 'agreed', 'then', 'then')",
            "INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (4, 'pilot', 4, 'tasks/004-d.md', 'D', 'running', 'then', 'then')",
            "INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (5, 'pilot', 5, 'tasks/005-e.md', 'E', 'dropped', 'then', 'then')",
            "INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (6, 'other', 1, 'tasks/001-x.md', 'X', 'done', 'then', 'then')",
            "INSERT INTO runs (id, task_id, name_tag, claude_session_id, short_id, sight, attached, worktree_path, own_worktree, started_at) VALUES (1, 1, 'bhq-pilot-t1-r1-a1b2', '2db186c2-7d3d-43d9-9ecd-d75125f27323', '2db186c2', 'idle', 1, '/n/pilot/.claude/worktrees/bhq-pilot-t1-r1-a1b2', '/n/pilot/.claude/worktrees/bhq-pilot-t1-r1-a1b2', 't1')",
            "INSERT INTO follow_ups (id, run_id, tag, text, from_actor, state, created_at) VALUES (1, 1, 'fu-000000000001', 'Go on.', 'user', 'queued', 't2')",
            "INSERT INTO ops (id, task_id, run_id, kind, requested_by, payload, state, outcome, started_at, finished_at) VALUES (1, 1, 1, 'attach', 'user', '{}', 'succeeded', 'opened', 't3', 't3')",
        ] {
            sqlx::query(sql).execute(db.pool()).await.unwrap_or_else(|failed| panic!("{sql}: {failed}"));
        }
    }

    /// Everything of the area's database but the archive's own columns and
    /// history: what archiving and restoring must leave as it was.
    async fn all_but_the_archive(db: &NativeDb) -> String {
        let mut said = Vec::new();
        for (table, columns) in [
            ("projects_native", "*"),
            ("tasks", "id, project, number, file_path, title, status, status_by, status_at, hold, problem, created_at"),
            ("runs", "*"),
            ("ops", "*"),
            ("follow_ups", "*"),
            ("copies", "*"),
        ] {
            let rows = sqlx::query(&format!("SELECT {columns} FROM {table} ORDER BY 1")).fetch_all(db.pool()).await.unwrap();
            for row in rows {
                use sqlx::{Column, Row, ValueRef};
                let mut cells = Vec::new();
                for (i, column) in row.columns().iter().enumerate() {
                    let raw = row.try_get_raw(i).unwrap();
                    let cell = if raw.is_null() { "NULL".to_string() } else { row.try_get::<String, _>(i).or_else(|_| row.try_get::<i64, _>(i).map(|n| n.to_string())).unwrap() };
                    cells.push(format!("{}={cell}", column.name()));
                }
                said.push(format!("{table}: {}", cells.join(", ")));
            }
        }
        said.join("\n")
    }

    async fn events(db: &NativeDb, task: i64) -> Vec<(String, Option<String>, Option<String>)> {
        let mut read = db.pool().acquire().await.unwrap();
        history(&mut read, task).await.unwrap().into_iter().map(|event| (event.action, event.by, event.status)).collect()
    }

    /// Archive and restore, each asked twice: done once each, the second
    /// time says so and writes nothing. Who and when are kept on the row
    /// while it is archived and in the history for good. The task restored
    /// is the same task, and nothing else of the area was touched.
    #[tokio::test]
    async fn archive_and_restore_are_done_once_and_keep_who_and_when() {
        let db = NativeDb::memory().await.unwrap();
        world(&db).await;
        let before = all_but_the_archive(&db).await;

        let archived = archive(&db, "pilot", 1, Actor::User).await.unwrap();
        assert_eq!((archived.code.as_str(), archived.changed, archived.number, archived.status.as_deref(), archived.archived_by.as_deref()), ("archived", true, Some(1), Some("done"), Some("user")), "{archived:?}");
        let at = archived.archived_at.clone().expect("when it was archived");
        assert!(!archived.refused() && archived.text.contains("left as they were"), "{archived:?}");

        let again = archive(&db, "pilot", 1, Actor::Driver).await.unwrap();
        assert_eq!((again.code.as_str(), again.changed, again.archived_at.as_deref(), again.archived_by.as_deref()), ("already_archived", false, Some(at.as_str()), Some("user")), "{again:?}");
        assert!(!again.refused() && again.text.contains("nothing was changed"));
        assert_eq!(events(&db, 1).await, [("archived".to_string(), Some("user".to_string()), Some("done".to_string()))]);

        let restored = restore(&db, "pilot", 1, Actor::Driver).await.unwrap();
        assert_eq!((restored.code.as_str(), restored.changed, restored.status.as_deref(), restored.archived_at.as_deref()), ("restored", true, Some("done"), None), "{restored:?}");
        let again = restore(&db, "pilot", 1, Actor::User).await.unwrap();
        assert_eq!((again.code.as_str(), again.changed), ("not_archived", false), "{again:?}");
        assert_eq!(
            events(&db, 1).await,
            [("archived".to_string(), Some("user".to_string()), Some("done".to_string())), ("restored".to_string(), Some("driver".to_string()), Some("done".to_string()))]
        );
        let mut read = db.pool().acquire().await.unwrap();
        let kept = history(&mut read, 1).await.unwrap();
        assert_eq!(kept[0].at, at);
        assert!(kept[1].at >= kept[0].at && kept[1].id > kept[0].id, "{kept:?}");
        drop(read);

        // The same task, with its file, its run, its message and its operation as they were.
        assert_eq!(all_but_the_archive(&db).await, before, "archiving or restoring changed more than the archive");
    }

    /// Only a done task is archived. Every other status is refused with
    /// nothing changed, and so is a task of another project or none at all,
    /// in the same words as a task that is not there.
    #[tokio::test]
    async fn a_task_that_is_not_done_or_not_the_projects_is_refused_with_nothing_changed() {
        let db = NativeDb::memory().await.unwrap();
        world(&db).await;
        let before = all_but_the_archive(&db).await;
        for (task, status) in [(2, "idea"), (3, "agreed"), (4, "running"), (5, "dropped")] {
            for by in [Actor::User, Actor::Driver] {
                let refused = archive(&db, "pilot", task, by).await.unwrap();
                assert_eq!((refused.code.as_str(), refused.changed, refused.status.as_deref(), refused.archived_at.as_deref()), ("not_done", false, Some(status), None), "{refused:?}");
                assert!(refused.refused() && refused.text.contains(status) && refused.text.contains("nothing was changed"), "{refused:?}");
            }
        }
        // Task 6 is `other`'s; task 99 is nobody's. Both answered alike, and `other`'s task is left alone.
        for (project, task) in [("pilot", 6), ("pilot", 99), ("other", 1)] {
            for refused in [archive(&db, project, task, Actor::Driver).await.unwrap(), restore(&db, project, task, Actor::Driver).await.unwrap()] {
                assert_eq!((refused.code.as_str(), refused.number, refused.status.as_deref()), ("no_such_task", None, None), "{refused:?}");
                assert!(refused.refused() && !refused.text.contains("X"), "{refused:?}");
            }
        }
        assert_eq!(archive(&db, "other", 6, Actor::User).await.unwrap().code, "archived");
        // A task of `other` that is archived is not restored from `pilot`.
        assert_eq!(restore(&db, "pilot", 6, Actor::Driver).await.unwrap().code, "no_such_task");
        let archived: Option<String> = sqlx::query_scalar("SELECT archived_by FROM tasks WHERE id = 6").fetch_one(db.pool()).await.unwrap();
        assert_eq!(archived.as_deref(), Some("user"));
        let pilots: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE project = 'pilot' AND archived_at IS NOT NULL").fetch_one(db.pool()).await.unwrap();
        assert_eq!(pilots, 0);
        assert!(events(&db, 2).await.is_empty() && events(&db, 4).await.is_empty());
        assert_eq!(all_but_the_archive(&db).await, before);
    }

    /// Archivings, restorings and changes of status away from done and back,
    /// made at once from several connections of one file, in every order
    /// the writer's place lets them land: an archived task is done at every
    /// moment, and the history says what happened in the order it happened.
    /// A window that shows the task as done while it was reopened (a stale
    /// one) is refused by the same rule.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn racing_archives_and_reopens_never_leave_an_archived_task_that_is_not_done() {
        let dir = tempfile::tempdir().unwrap();
        let db = NativeDb::open(&NativeDb::file_under(dir.path())).await.unwrap();
        world(&db).await;
        let mut jobs = Vec::new();
        for round in 0..40 {
            let racer = db.clone();
            jobs.push(tokio::spawn(async move {
                match round % 4 {
                    0 => archive(&racer, "pilot", 1, Actor::User).await.map(|done| done.code),
                    1 => restore(&racer, "pilot", 1, Actor::Driver).await.map(|done| done.code),
                    // A mark as `set_status` writes it: back to agreed, then done again.
                    2 => {
                        let mut writing = racer.begin_writing().await?;
                        sqlx::query("UPDATE tasks SET status = 'agreed', status_by = 'driver', status_at = ? WHERE id = 1").bind(now()).execute(&mut *writing).await?;
                        writing.commit().await?;
                        Ok("reopened".to_string())
                    }
                    _ => {
                        let mut writing = racer.begin_writing().await?;
                        sqlx::query("UPDATE tasks SET status = 'done', status_by = 'user', status_at = ? WHERE id = 1").bind(now()).execute(&mut *writing).await?;
                        writing.commit().await?;
                        Ok("done".to_string())
                    }
                }
            }));
            let wrong: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE archived_at IS NOT NULL AND status <> 'done'").fetch_one(db.pool()).await.unwrap();
            assert_eq!(wrong, 0, "an archived task was not done");
        }
        let mut codes = Vec::new();
        for job in jobs {
            codes.push(job.await.unwrap().unwrap());
        }
        assert!(codes.iter().all(|code| ["archived", "already_archived", "not_done", "restored", "not_archived", "reopened", "done"].contains(&code.as_str())), "{codes:?}");
        let wrong: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE archived_at IS NOT NULL AND status <> 'done'").fetch_one(db.pool()).await.unwrap();
        assert_eq!(wrong, 0);
        // The history alternates: each archive is followed by its restore or its reopening, never by a second archive.
        let said: Vec<String> = events(&db, 1).await.into_iter().map(|(action, _, _)| action).collect();
        for pair in said.windows(2) {
            assert!(pair[0] != pair[1] || pair[0] != "archived", "two archives with nothing between: {said:?}");
            assert!(!(pair[0] != "archived" && pair[1] != "archived"), "an archive taken away twice: {said:?}");
        }
        let archived = codes.iter().filter(|code| *code == "archived").count();
        assert_eq!(said.iter().filter(|action| *action == "archived").count(), archived);
        // Where the task stands agrees with the history's last line.
        let now_archived: Option<String> = sqlx::query_scalar("SELECT archived_at FROM tasks WHERE id = 1").fetch_one(db.pool()).await.unwrap();
        assert_eq!(now_archived.is_some(), said.last().is_some_and(|last| last == "archived"));

        // A stale window: it saw the task done, the task was reopened since. Refused, nothing changed.
        sqlx::query("UPDATE tasks SET status = 'agreed' WHERE id = 1").execute(db.pool()).await.unwrap();
        let stale = archive(&db, "pilot", 1, Actor::User).await.unwrap();
        assert_eq!((stale.code.as_str(), stale.archived_at.as_deref()), ("not_done", None));
        db.close().await;
    }

    /// The archive is in the file: it is there after the area's database is
    /// closed and opened again, as after a restart of the app.
    #[tokio::test]
    async fn an_archive_outlives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = NativeDb::file_under(dir.path());
        let db = NativeDb::open(&path).await.unwrap();
        world(&db).await;
        let archived = archive(&db, "pilot", 1, Actor::Driver).await.unwrap();
        db.close().await;

        let db = NativeDb::open(&path).await.unwrap();
        let row: (Option<String>, Option<String>) = sqlx::query_as("SELECT archived_at, archived_by FROM tasks WHERE id = 1").fetch_one(db.pool()).await.unwrap();
        assert_eq!(row, (archived.archived_at.clone(), Some("driver".to_string())));
        assert_eq!(archive(&db, "pilot", 1, Actor::User).await.unwrap().code, "already_archived");
        assert_eq!(restore(&db, "pilot", 1, Actor::User).await.unwrap().code, "restored");
        db.close().await;
        let db = NativeDb::open(&path).await.unwrap();
        let row: Option<String> = sqlx::query_scalar("SELECT archived_at FROM tasks WHERE id = 1").fetch_one(db.pool()).await.unwrap();
        assert_eq!(row, None);
        assert_eq!(events(&db, 1).await.len(), 2);
        db.close().await;
    }
}
