//! The watcher: one look at Claude Code's list of sessions, for all runs at
//! once.
//!
//! What a session is doing is observed here, never decided: a look writes
//! down what the list shows of every run's session (`runs.sight`, what it
//! waits for, where it works), and says so once when that has changed.
//!
//! - **What cannot be read changes nothing.** A list that cannot be read, or
//!   one that does not say what a session is doing, leaves what was last
//!   seen of it, and when (`runs.last_seen_at`).
//! - **A run is read before the list is.** What the list then shows is
//!   newer than what the look knows of the run, so the one thing a look
//!   takes off a run, the mark of a session set going a moment ago
//!   (`runs.set_going_at`), is taken off only if it is still the mark that
//!   was read: one written since belongs to a later wake.
//! - **A session seen alive settles nothing.** It says the list has caught
//!   up with whatever set the session going, and no more.

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use sqlx::Row;
use tokio::sync::broadcast;

use crate::native::claude_cli::ClaudeCli;
use crate::native::db::{now, NativeDb};
use crate::native::registry::{self, AgentRow, Registry, Sight};
use crate::native::runner::{list_caught_up, same_place};

/// Something a look found changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Something of a run changed.
    Run { project: String, task: i64, run: i64, what: What },
    /// Claude Code's list of sessions cannot be read, or can be again.
    List { readable: bool },
}

/// What changed of a run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    /// What the list shows of its session: the state (as `runs.sight` now
    /// has it), what it waits for, or where it works.
    Sight(&'static str),
}

/// A run as a look reads it, before it reads the list.
struct Watched {
    id: i64,
    task: i64,
    project: String,
    session: Option<String>,
    sight: String,
    waiting_for: Option<String>,
    worktree_path: Option<String>,
    set_going_at: Option<String>,
    checkout: Option<String>,
}

/// What is kept from one look to the next.
#[derive(Default)]
struct Kept {
    /// Whether the last look could read the list. `None` before the first.
    list_readable: Option<bool>,
}

pub struct Watcher {
    db: NativeDb,
    claude: Arc<dyn ClaudeCli>,
    changes: broadcast::Sender<Change>,
    /// Held for the whole of a look: looks do not overlap.
    kept: tokio::sync::Mutex<Kept>,
}

impl Watcher {
    pub fn new(db: NativeDb, claude: Arc<dyn ClaudeCli>) -> Self {
        let (changes, _) = broadcast::channel(256);
        Self { db, claude, changes, kept: Default::default() }
    }

    /// Every change, as it is found.
    pub fn changes(&self) -> broadcast::Receiver<Change> {
        self.changes.subscribe()
    }

    /// One look: what the list shows of every run that has not ended, written
    /// down where it differs from what was last seen. Returns what changed.
    pub async fn tick(&self) -> Result<Vec<Change>> {
        let mut kept = self.kept.lock().await;
        let mut changes = Vec::new();
        // The runs first, then the list: see the module's words on the order.
        let runs = self.runs().await?;
        if runs.is_empty() {
            return Ok(changes);
        }
        let listed = registry::read(&self.claude.agents().await);
        let readable = listed.is_some();
        if readable != kept.list_readable.unwrap_or(true) {
            self.say(&mut changes, Change::List { readable });
        }
        kept.list_readable = Some(readable);
        let Some(listed) = listed else {
            return Ok(changes);
        };
        let mut seen = Vec::new();
        for run in &runs {
            if self.see(run, &listed, &mut changes).await? {
                seen.push(run.id);
            }
        }
        // One statement for all of them: when the list last said something of each.
        sqlx::query("UPDATE runs SET last_seen_at = ? WHERE ended_at IS NULL AND id IN (SELECT value FROM json_each(?))")
            .bind(now())
            .bind(serde_json::to_string(&seen)?)
            .execute(self.db.pool())
            .await?;
        Ok(changes)
    }

    /// A change is said when it is found: what was written down before a
    /// later step failed has been said.
    fn say(&self, changes: &mut Vec<Change>, change: Change) {
        // Nobody listening is not a failure.
        let _ = self.changes.send(change.clone());
        changes.push(change);
    }

    /// Every run that has not ended, as it is now.
    async fn runs(&self) -> Result<Vec<Watched>> {
        let rows = sqlx::query(
            "SELECT r.id, r.task_id, t.project, r.claude_session_id, r.sight, r.waiting_for, r.worktree_path, r.set_going_at, p.checkout_path
               FROM runs r JOIN tasks t ON t.id = r.task_id LEFT JOIN projects_native p ON p.project = t.project
              WHERE r.ended_at IS NULL ORDER BY r.id",
        )
        .fetch_all(self.db.pool())
        .await?;
        let mut runs = Vec::with_capacity(rows.len());
        for row in rows {
            runs.push(Watched {
                id: row.try_get("id")?,
                task: row.try_get("task_id")?,
                project: row.try_get("project")?,
                session: row.try_get("claude_session_id")?,
                sight: row.try_get("sight")?,
                waiting_for: row.try_get("waiting_for")?,
                worktree_path: row.try_get("worktree_path")?,
                set_going_at: row.try_get("set_going_at")?,
                checkout: row.try_get("checkout_path")?,
            });
        }
        Ok(runs)
    }

    /// Write down what `listed` shows of one run's session, where that is
    /// not what the run has. Returns whether the list said anything of it.
    async fn see(&self, run: &Watched, listed: &Registry, changes: &mut Vec<Change>) -> Result<bool> {
        let Some(session) = run.session.as_deref() else {
            return Ok(false);
        };
        let sight = registry::sight(Some(listed), session);
        if sight == Sight::Unknown {
            // The list does not say. What was last seen stands.
            return Ok(false);
        }
        if sight.is_alive() {
            if let Some(read) = &run.set_going_at {
                list_caught_up(&self.db, run.id, read).await?;
            }
        }
        let waiting_for = sight.waiting_for().map(str::to_string);
        let place = place(registry::row_of(listed, session), run);
        if sight.as_str() == run.sight && waiting_for == run.waiting_for && place == run.worktree_path {
            return Ok(true);
        }
        // A run that ended since it was read keeps what was last seen of it.
        let written = sqlx::query("UPDATE runs SET sight = ?, waiting_for = ?, worktree_path = ? WHERE id = ? AND ended_at IS NULL")
            .bind(sight.as_str())
            .bind(&waiting_for)
            .bind(&place)
            .bind(run.id)
            .execute(self.db.pool())
            .await?;
        if written.rows_affected() == 1 {
            self.say(changes, Change::Run { project: run.project.clone(), task: run.task, run: run.id, what: What::Sight(sight.as_str()) });
        }
        Ok(true)
    }
}

/// Where the run's session works, when that is not the project's checkout
/// itself: the folder its row names. A row that names none, and no row,
/// leave the place last seen.
fn place(row: Option<&AgentRow>, run: &Watched) -> Option<String> {
    let Some(cwd) = row.and_then(|row| row.cwd.as_deref()).filter(|cwd| !cwd.is_empty()) else {
        return run.worktree_path.clone();
    };
    if run.worktree_path.as_deref() == Some(cwd) {
        return run.worktree_path.clone();
    }
    match run.checkout.as_deref() {
        Some(checkout) if cwd == checkout || same_place(Path::new(cwd), Path::new(checkout)) => None,
        Some(_) => Some(cwd.to_string()),
        // Which folder is the checkout is not known, so neither is whether this is another.
        None => run.worktree_path.clone(),
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::native::claude_cli::{CliReply, Ran};
    use futures::future::BoxFuture;
    use serde_json::{json, Value};
    use std::sync::Mutex;

    const SESSIONS: [&str; 2] = ["2db186c2-7d3d-43d9-9ecd-d75125f27323", "56898fcb-79be-4d7b-a1b3-0aa0273a2fab"];
    const CHECKOUT: &str = "/x/native/pilot/checkout";

    /// A stand-in for `claude` that has only a list: the rows the test set,
    /// or nothing that can be read.
    #[derive(Default)]
    struct Listing {
        rows: Mutex<Option<Vec<Value>>>,
        reads: Mutex<usize>,
        /// What happens to the database while the list is being read.
        meanwhile: Mutex<Option<(NativeDb, &'static str)>>,
    }

    impl Listing {
        fn shows(&self, rows: Vec<Value>) {
            *self.rows.lock().unwrap() = Some(rows);
        }

        fn cannot_be_read(&self) {
            *self.rows.lock().unwrap() = None;
        }

        fn reads(&self) -> usize {
            *self.reads.lock().unwrap()
        }
    }

    fn never() -> CliReply {
        CliReply { ran: Ran::NotStarted, stdout: String::new(), stderr: "not in this test".into() }
    }

    impl ClaudeCli for Listing {
        fn launch<'a>(&'a self, _: &'a Path, _: &'a str, _: &'a Path, _: &'a str) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }
        fn resume<'a>(&'a self, _: &'a Path, _: &'a str, _: &'a str) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }
        fn agents(&self) -> BoxFuture<'_, CliReply> {
            Box::pin(async move {
                *self.reads.lock().unwrap() += 1;
                let meanwhile = self.meanwhile.lock().unwrap().take();
                if let Some((db, sql)) = meanwhile {
                    sqlx::query(sql).execute(db.pool()).await.unwrap();
                }
                let rows = self.rows.lock().unwrap().clone();
                match rows {
                    Some(rows) => CliReply { ran: Ran::Finished { code: Some(0) }, stdout: Value::Array(rows).to_string(), stderr: String::new() },
                    None => CliReply { ran: Ran::Finished { code: Some(1) }, stdout: String::new(), stderr: "error: the service could not be reached\n".into() },
                }
            })
        }
        fn stop<'a>(&'a self, _: &'a str) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }
        fn remove<'a>(&'a self, _: &'a str, _: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }
    }

    struct World {
        db: NativeDb,
        list: Arc<Listing>,
        watcher: Watcher,
    }

    impl World {
        /// The project `pilot` and its task 1, whose run 1 has the session `SESSIONS[0]`.
        async fn new() -> Self {
            let db = NativeDb::memory().await.unwrap();
            sqlx::query("INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES ('pilot', '/x/user/pilot', ?, 'git@example.invalid:pilot.git', 'then')")
                .bind(CHECKOUT)
                .execute(db.pool())
                .await
                .unwrap();
            let list = Arc::new(Listing::default());
            let watcher = Watcher::new(db.clone(), list.clone());
            let world = Self { db, list, watcher };
            world.a_run(1, Some(SESSIONS[0])).await;
            world
        }

        /// Task `number` of the project, with a run of the same number.
        async fn a_run(&self, number: i64, session: Option<&str>) {
            sqlx::query("INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (?1, 'pilot', ?1, 'tasks/' || ?1 || '.md', 't', 'running', 'then', 'then')")
                .bind(number)
                .execute(self.db.pool())
                .await
                .unwrap();
            sqlx::query("INSERT INTO runs (id, task_id, name_tag, claude_session_id, short_id) VALUES (?1, ?1, 'bhq-pilot-t' || ?1 || '-r1-a1b2', ?2, ?3)")
                .bind(number)
                .bind(session)
                .bind(session.map(|session| &session[..8]))
                .execute(self.db.pool())
                .await
                .unwrap();
        }

        async fn run(&self, sql: &str) {
            sqlx::query(sql).execute(self.db.pool()).await.unwrap();
        }

        /// One column of a run, as text.
        async fn of_run(&self, run: i64, column: &str) -> Option<String> {
            sqlx::query_scalar(&format!("SELECT {column} FROM runs WHERE id = ?")).bind(run).fetch_one(self.db.pool()).await.unwrap()
        }

        async fn tick(&self) -> Vec<Change> {
            self.watcher.tick().await.unwrap()
        }
    }

    fn sight(run: i64, word: &'static str) -> Change {
        Change::Run { project: "pilot".into(), task: run, run, what: What::Sight(word) }
    }

    /// A session's row as the list shows it while it has a process.
    fn alive(session: &str, status: &str, cwd: &str) -> Value {
        let state = if status == "busy" { "working" } else { "done" };
        json!({"id": &session[..8], "sessionId": session, "kind": "background", "pid": 4242, "cwd": cwd, "status": status, "state": state, "startedAt": 1})
    }

    fn working(session: &str) -> Value {
        alive(session, "busy", CHECKOUT)
    }

    fn waiting(session: &str, what: &str) -> Value {
        let mut row = alive(session, "waiting", CHECKOUT);
        row["state"] = json!("blocked");
        row["waitingFor"] = json!(what);
        row
    }

    /// A session's row once it has no process, as it was recorded.
    fn stopped(session: &str) -> Value {
        json!({"id": &session[..8], "sessionId": session, "kind": "background", "cwd": CHECKOUT, "state": "done", "startedAt": 1})
    }

    #[tokio::test]
    async fn a_change_of_what_the_list_shows_is_written_and_said_once() {
        let w = World::new().await;
        let mut heard = w.watcher.changes();
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("unknown"));
        // The session runs: written down, and said.
        w.list.shows(vec![working(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("working"));
        assert_eq!(heard.try_recv().unwrap(), sight(1, "working"));
        assert!(w.of_run(1, "last_seen_at").await.is_some());
        // The same list again: read once more, nothing new, nothing said.
        assert_eq!(w.tick().await, []);
        assert!(heard.try_recv().is_err());
        assert_eq!(w.list.reads(), 2, "a look reads the list once, for all runs");
        // Its turn has ended; then it has no process; then it is not listed.
        w.list.shows(vec![alive(SESSIONS[0], "idle", CHECKOUT)]);
        assert_eq!(w.tick().await, [sight(1, "idle")]);
        w.list.shows(vec![stopped(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "no_process")]);
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("no_process"));
        w.list.shows(vec![]);
        assert_eq!(w.tick().await, [sight(1, "gone")]);
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("gone"));
        assert_eq!(heard.try_recv().unwrap(), sight(1, "idle"));
        assert_eq!(heard.try_recv().unwrap(), sight(1, "no_process"));
        assert_eq!(heard.try_recv().unwrap(), sight(1, "gone"));
        assert!(heard.try_recv().is_err());
    }

    #[tokio::test]
    async fn every_run_that_has_not_ended_is_seen_in_the_one_look() {
        let w = World::new().await;
        w.a_run(2, Some(SESSIONS[1])).await;
        // A run with no session yet, and one that has ended: neither is looked for.
        w.a_run(3, None).await;
        w.a_run(4, Some("9fd2128a-c57b-4bb8-8c7c-fa10421260d2")).await;
        w.run("UPDATE runs SET ended_at = 'then' WHERE id = 4").await;
        w.list.shows(vec![working(SESSIONS[0]), stopped(SESSIONS[1]), working("9fd2128a-c57b-4bb8-8c7c-fa10421260d2")]);
        assert_eq!(w.tick().await, [sight(1, "working"), sight(2, "no_process")]);
        assert_eq!(w.list.reads(), 1);
        assert_eq!(w.of_run(3, "sight").await.as_deref(), Some("unknown"));
        assert_eq!(w.of_run(4, "sight").await.as_deref(), Some("unknown"));
        assert_eq!(w.of_run(4, "last_seen_at").await, None);
    }

    #[tokio::test]
    async fn a_run_that_ends_while_the_list_is_read_keeps_what_was_last_seen_of_it() {
        let w = World::new().await;
        w.list.shows(vec![working(SESSIONS[0])]);
        *w.list.meanwhile.lock().unwrap() = Some((w.db.clone(), "UPDATE runs SET ended_at = 'now' WHERE id = 1"));
        assert_eq!(w.tick().await, []);
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("unknown"));
        assert_eq!(w.of_run(1, "last_seen_at").await, None);
    }

    #[tokio::test]
    async fn with_no_run_to_watch_the_list_is_not_read() {
        let w = World::new().await;
        w.run("UPDATE runs SET ended_at = 'then'").await;
        w.list.shows(vec![working(SESSIONS[0])]);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.list.reads(), 0);
    }

    #[tokio::test]
    async fn a_list_that_cannot_be_read_changes_nothing_and_is_said_once() {
        let w = World::new().await;
        w.list.shows(vec![working(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        w.run("UPDATE runs SET last_seen_at = 'when it was read' WHERE id = 1").await;

        w.list.cannot_be_read();
        assert_eq!(w.tick().await, [Change::List { readable: false }]);
        assert_eq!(w.tick().await, [], "said once, not at every look");
        // What was last seen stands, and so does when.
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("working"));
        assert_eq!(w.of_run(1, "last_seen_at").await.as_deref(), Some("when it was read"));

        w.list.shows(vec![stopped(SESSIONS[0])]);
        assert_eq!(w.tick().await, [Change::List { readable: true }, sight(1, "no_process")]);
        assert_ne!(w.of_run(1, "last_seen_at").await.as_deref(), Some("when it was read"));

        // A watcher whose first look cannot read the list says so; one whose first look can says nothing of it.
        let fresh = Watcher::new(w.db.clone(), w.list.clone());
        assert_eq!(fresh.tick().await.unwrap(), []);
        w.list.cannot_be_read();
        let fresh = Watcher::new(w.db.clone(), w.list.clone());
        assert_eq!(fresh.tick().await.unwrap(), [Change::List { readable: false }]);
    }

    #[tokio::test]
    async fn what_the_list_does_not_say_of_a_session_leaves_what_was_last_seen_of_it() {
        let w = World::new().await;
        w.a_run(2, Some(SESSIONS[1])).await;
        w.list.shows(vec![working(SESSIONS[0]), stopped(SESSIONS[1])]);
        assert_eq!(w.tick().await, [sight(1, "working"), sight(2, "no_process")]);
        w.run("UPDATE runs SET last_seen_at = 'when it was read'").await;
        // The first session's entry cannot be read as a row; the second's can.
        w.list.shows(vec![json!({"sessionId": SESSIONS[0], "pid": "not a number"}), alive(SESSIONS[1], "busy", CHECKOUT)]);
        assert_eq!(w.tick().await, [sight(2, "working")]);
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("working"));
        assert_eq!(w.of_run(1, "last_seen_at").await.as_deref(), Some("when it was read"));
        assert_ne!(w.of_run(2, "last_seen_at").await.as_deref(), Some("when it was read"));
        // An entry that names no session could be about any: "no process" and "gone" are not said beside it.
        w.list.shows(vec![json!({"kind": "background", "state": "done"}), stopped(SESSIONS[1])]);
        assert_eq!(w.tick().await, []);
        assert_eq!(w.of_run(1, "sight").await.as_deref(), Some("working"));
        assert_eq!(w.of_run(2, "sight").await.as_deref(), Some("working"));
    }

    #[tokio::test]
    async fn what_a_session_waits_for_and_where_it_works_are_kept_with_its_sight() {
        let w = World::new().await;
        w.list.shows(vec![waiting(SESSIONS[0], "input needed")]);
        assert_eq!(w.tick().await, [sight(1, "waiting")]);
        assert_eq!(w.of_run(1, "waiting_for").await.as_deref(), Some("input needed"));
        // In the checkout itself it has no place of its own.
        assert_eq!(w.of_run(1, "worktree_path").await, None);
        // It waits for something else: a change, though the word for its state is the same.
        w.list.shows(vec![waiting(SESSIONS[0], "permission prompt")]);
        assert_eq!(w.tick().await, [sight(1, "waiting")]);
        assert_eq!(w.of_run(1, "waiting_for").await.as_deref(), Some("permission prompt"));
        // It works again, in a worktree of its own.
        let own = format!("{CHECKOUT}/.claude/worktrees/bg-one");
        w.list.shows(vec![alive(SESSIONS[0], "busy", &own)]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        assert_eq!(w.of_run(1, "waiting_for").await, None);
        assert_eq!(w.of_run(1, "worktree_path").await.as_deref(), Some(own.as_str()));
        // Moving alone is a change too.
        let other = format!("{CHECKOUT}/.claude/worktrees/bg-two");
        w.list.shows(vec![alive(SESSIONS[0], "busy", &other)]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        assert_eq!(w.of_run(1, "worktree_path").await.as_deref(), Some(other.as_str()));
        // A row that does not say where keeps the place last seen.
        let mut nowhere = stopped(SESSIONS[0]);
        nowhere.as_object_mut().unwrap().remove("cwd");
        w.list.shows(vec![nowhere]);
        assert_eq!(w.tick().await, [sight(1, "no_process")]);
        assert_eq!(w.of_run(1, "worktree_path").await.as_deref(), Some(other.as_str()));
        // Back in the checkout itself.
        w.list.shows(vec![stopped(SESSIONS[0])]);
        assert_eq!(w.tick().await, [sight(1, "no_process")]);
        assert_eq!(w.of_run(1, "worktree_path").await, None);
    }

    #[tokio::test]
    async fn a_place_is_the_checkout_whatever_way_its_path_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let checkout = dir.path().join("checkout");
        std::fs::create_dir_all(checkout.join("sub")).unwrap();
        let w = World::new().await;
        sqlx::query("UPDATE projects_native SET checkout_path = ?").bind(checkout.to_str().unwrap()).execute(w.db.pool()).await.unwrap();
        // The same folder, written another way.
        let roundabout = checkout.join("sub").join("..");
        w.list.shows(vec![alive(SESSIONS[0], "busy", roundabout.to_str().unwrap())]);
        assert_eq!(w.tick().await, [sight(1, "working")]);
        assert_eq!(w.of_run(1, "worktree_path").await, None);
    }

    #[tokio::test]
    async fn a_session_seen_alive_takes_off_only_the_mark_the_look_read() {
        // The mark of a session set going a moment ago: the list has caught up once it shows the session alive.
        let w = World::new().await;
        w.run("UPDATE runs SET set_going_at = '2026-11-11T03:00:00.000Z' WHERE id = 1").await;
        // With no process shown, the mark stays: the list may be behind.
        w.list.shows(vec![stopped(SESSIONS[0])]);
        w.tick().await;
        assert_eq!(w.of_run(1, "set_going_at").await.as_deref(), Some("2026-11-11T03:00:00.000Z"));
        w.list.shows(vec![working(SESSIONS[0])]);
        w.tick().await;
        assert_eq!(w.of_run(1, "set_going_at").await, None);

        // The session is woken again while the list is being read: the mark of
        // that wake is newer than the look, and what the look shows is not about it.
        w.run("UPDATE runs SET set_going_at = '2026-11-11T03:00:00.000Z' WHERE id = 1").await;
        *w.list.meanwhile.lock().unwrap() = Some((w.db.clone(), "UPDATE runs SET set_going_at = '2026-11-11T03:00:07.000Z' WHERE id = 1"));
        w.tick().await;
        assert_eq!(w.of_run(1, "set_going_at").await.as_deref(), Some("2026-11-11T03:00:07.000Z"));
        // A mark that cannot be read as a time is a mark all the same.
        w.run("UPDATE runs SET set_going_at = 'not a time' WHERE id = 1").await;
        w.tick().await;
        assert_eq!(w.of_run(1, "set_going_at").await, None);
    }
}
