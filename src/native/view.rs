//! A task's view: its session's own terminal client, `claude attach`, run in
//! a terminal of the app's.
//!
//! **Whose session it is, and whether it may be opened now, is the runner's
//! to say** ([`Runner::open_view`]). Attaching to a session that has no
//! process wakes it, and that is held to what a wake is held to. This file
//! makes the terminal the runner allows, and ends it.
//!
//! **A view's terminal is kept under a key no session can have** ([`key`]).
//! Sessions' shells and these terminals share one registry; input, resizing
//! and output all go by that key.
//!
//! **Only the newest view of a task closes its terminal.** Each opening gets
//! a number. A close that names an older number, or comes late, changes
//! nothing: a second window on the same terminal, or a click that arrives
//! after the task was opened again, never takes the terminal from under the
//! view that is open now.
//!
//! **A client that ends by itself closes its view.** Leaving the client ends
//! its process; the terminal's end is waited for, and the run is then no
//! longer open in a view. The end of a terminal that has been replaced
//! meanwhile changes nothing.
//!
//! **The client gets the environment every other `claude` command of the
//! area gets, and nothing else of the app's** ([`real_client`]).
//!
//! Which view is the newest, which terminal is the run's, and whether the
//! run is open in a view are only ever changed while the runner holds the
//! task: inside the calls it makes back into this file. So the three never
//! disagree. This file's own lock is taken inside those calls, never around
//! one.
//!
//! **What is written down comes first.** A view is made known as the task's
//! newest only once the runner has written it down, and it is ended only
//! once its end is written down. If the writing fails, the view is as it
//! was: its number still closes it, its terminal is still the run's. The
//! end of a client that could not be written down is tried again, by
//! itself, until it is written or another terminal has taken its place.
//!
//! **Before the area's database is closed, [`Views::shut_down`]** ends the
//! clients and waits until nothing is being written for a view any more.
//!
//! On Windows a terminal never reports its client's end (`core::terminal`),
//! so a client that ends by itself leaves its view open there until it is
//! closed.

use std::collections::HashMap;
use std::ffi::OsString;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use portable_pty::CommandBuilder;

use crate::core::terminal::{SessionTerminal, TerminalRegistry};
use crate::native::claude_cli::RealClaude;
use crate::native::runner::{Report, Runner};

/// The key of the terminal that shows `run`'s session: what its output is
/// sent under, and what input and resizing name. A session's id is made of
/// letters, digits, `-` and `_` only, so no session's shell is ever kept
/// under it, and the registry refuses to keep a view under anything a
/// session could be called.
pub fn key(run: i64) -> String {
    format!("native:run:{run}")
}

/// Makes the command of a session's terminal client from the short id to
/// attach to.
pub type Client = Arc<dyn Fn(&str) -> Result<CommandBuilder, String> + Send + Sync>;

/// The real client: `claude attach <short id>`.
pub fn real_client(claude: Arc<RealClaude>) -> Client {
    Arc::new(move |short| {
        let (program, args, env) = claude.attach(short)?;
        Ok(pty_command(program, args, env))
    })
}

/// A terminal's command that is given `env` and nothing else. A
/// [`CommandBuilder`] starts out with the whole environment of the app.
fn pty_command(program: OsString, args: Vec<OsString>, env: Vec<(OsString, OsString)>) -> CommandBuilder {
    let mut cmd = CommandBuilder::new(program);
    cmd.args(args);
    cmd.env_clear();
    for (name, value) in env {
        cmd.env(name, value);
    }
    cmd
}

/// Wait for the word that the app is going away. (Nothing of the word is
/// kept: holding on to it would hold the place it is kept in.)
async fn told_to_close(closing: &mut tokio::sync::watch::Receiver<bool>) {
    let _ = closing.wait_for(|closing| *closing).await;
}

/// A task's newest view.
struct Newest {
    run: i64,
    view: u64,
    terminal: Arc<SessionTerminal>,
}

/// What [`Views::open`] gave.
#[derive(Debug)]
pub struct Opened {
    /// See [`key`].
    pub key: String,
    pub run: i64,
    /// This opening's number: what [`Views::close`] is told.
    pub view: u64,
    /// What the terminal has printed so far, and its size.
    pub snapshot: Vec<u8>,
    pub cols: u16,
    pub rows: u16,
    /// The session had no process: opening it wakes it.
    pub wakes: bool,
}

/// [`Views::shut_down`]'s wait ran out while the end of a client was still
/// being written down. That goes on, so the area's database has to stay
/// open for it; the shutting down is asked for again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StillEnding;

pub struct Views {
    runner: Arc<Runner>,
    terminals: Arc<TerminalRegistry>,
    client: Client,
    newest: Mutex<HashMap<i64, Newest>>,
    last: AtomicU64,
    retry: Duration,
    /// `true` once the app is going away: see [`Views::shut_down`].
    closing: tokio::sync::watch::Sender<bool>,
    /// Held, shared, by whoever waits for a client's end, until that end is
    /// written down or given over to the next start of the app.
    waiting: Arc<tokio::sync::RwLock<()>>,
}

impl Views {
    pub fn new(runner: Arc<Runner>, terminals: Arc<TerminalRegistry>, client: Client) -> Arc<Self> {
        Self::pacing(runner, terminals, client, Duration::from_secs(3))
    }

    /// `retry` is how long the end of a client that could not be written
    /// down waits before it is written again.
    pub fn pacing(runner: Arc<Runner>, terminals: Arc<TerminalRegistry>, client: Client, retry: Duration) -> Arc<Self> {
        let (closing, _) = tokio::sync::watch::channel(false);
        Arc::new(Self { runner, terminals, client, newest: Mutex::default(), last: AtomicU64::new(0), retry, closing, waiting: Arc::default() })
    }

    /// Open the task's session in a terminal. A terminal of it whose client
    /// still runs is shown again; otherwise the client is started, if the
    /// runner allows it now. `Ok(Err(report))` is the runner's refusal, or a
    /// terminal that could not be made.
    pub async fn open(self: &Arc<Self>, task: i64, app: Option<tauri::AppHandle>) -> Result<Result<Opened, Report>> {
        // Counted before anything is asked of the runner. It counts this
        // opening for as long as it is under way, and goes on to whoever
        // waits for its client's end. A shutting down that has begun gets
        // none; one that begins meanwhile waits for it.
        let Some(for_the_client) = self.counted() else {
            anyhow::bail!("the app is closing; no view is opened");
        };
        let there = |run: i64| async move { self.terminals.get_live(&key(run)).await };
        let attach = |run: i64, short: String, cwd| async move {
            let cmd = (self.client)(&short).map_err(anyhow::Error::msg)?;
            let (terminal, made) = self.terminals.ensure_command(&key(run), cmd, Some(cwd), app).await?;
            if made {
                // Its end is waited for from the moment it is there.
                tokio::spawn(Arc::clone(self).until_ended(task, run, Arc::clone(&terminal), for_the_client));
            }
            Ok(terminal)
        };
        let viewed = self.runner.open_view(task, there, attach, |run, terminal| self.shown(task, run, terminal)).await?;
        Ok(viewed.map(|viewed| {
            let (view, terminal) = viewed.terminal;
            let (snapshot, cols, rows) = terminal.open_view();
            Opened { key: key(viewed.run), run: viewed.run, view, snapshot, cols, rows, wakes: viewed.wakes }
        }))
    }

    /// To be held by whatever writes for a view, for as long as it may:
    /// [`Self::shut_down`] waits until nobody holds one. `None` once the
    /// shutting down has begun.
    fn counted(&self) -> Option<tokio::sync::OwnedRwLockReadGuard<()>> {
        if *self.closing.borrow() {
            return None;
        }
        Arc::clone(&self.waiting).try_read_owned().ok()
    }

    /// Wait for the end of `terminal`'s client, and write it down
    /// ([`Self::ended`]). Written, or no longer the run's terminal: done.
    /// Not written: the terminal is kept as the run's, and the same is tried
    /// again, for as long as it takes: after [`Views::pacing`]'s pause, then
    /// after twice that, up to twenty times that.
    ///
    /// When the app is going away instead ([`Self::shut_down`]), the client
    /// is ended here and nothing is written for it: the next start of the
    /// app finds no view open, and an opening still under way not known.
    async fn until_ended(self: Arc<Self>, task: i64, run: i64, terminal: Arc<SessionTerminal>, _counted: tokio::sync::OwnedRwLockReadGuard<()>) {
        let mut closing = self.closing.subscribe();
        tokio::select! {
            _ = terminal.wait_dead() => {}
            _ = told_to_close(&mut closing) => {
                self.terminals.end_same(&key(run), &terminal).await;
                return;
            }
        }
        let mut pause = self.retry;
        while let Err(failed) = self.ended(task, run, &terminal).await {
            tracing::warn!(task, run, "the end of a view's terminal could not be written down, and is tried again in {pause:?}: {failed:#}");
            tokio::select! {
                _ = tokio::time::sleep(pause) => {}
                _ = told_to_close(&mut closing) => return,
            }
            pause = (pause * 2).min(self.retry * 20);
        }
    }

    /// The app is going away. No view is opened or closed from here on;
    /// every client the views started is ended (the sessions they showed run
    /// on); and this waits, at most `wait`, until nothing is being written
    /// for a view any more: no opening, no close, no client's end. Only
    /// after `Ok` may the area's database be closed: until then such a
    /// writing may still be under way.
    pub async fn shut_down(&self, wait: Duration) -> Result<(), StillEnding> {
        self.closing.send_replace(true);
        // Alone with the lock: nobody waits for a client's end any more.
        match tokio::time::timeout(wait, self.waiting.write()).await {
            Ok(_alone) => Ok(()),
            Err(_) => Err(StillEnding),
        }
    }

    /// Each task's newest view. Never held across a wait.
    fn newest(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Newest>> {
        self.newest.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `terminal` is shown in a new view of the task, which is its newest
    /// from here on. Called from inside the runner's call, while it holds
    /// the task.
    fn shown(&self, task: i64, run: i64, terminal: Arc<SessionTerminal>) -> (u64, Arc<SessionTerminal>) {
        let view = self.last.fetch_add(1, Ordering::Relaxed) + 1;
        self.newest().insert(task, Newest { run, view, terminal: Arc::clone(&terminal) });
        (view, terminal)
    }

    /// Close the view `view` of the task. `false`, and nothing is changed,
    /// when that is not the task's newest view any more.
    pub async fn close(&self, task: i64, view: u64) -> Result<bool> {
        let Some(_counted) = self.counted() else {
            anyhow::bail!("the app is closing; its views are ended with it");
        };
        // Only whom to ask is taken from this reading; whether it is still
        // the newest is asked again once the runner holds the task.
        let Some(run) = self.newest().get(&task).filter(|newest| newest.view == view).map(|newest| newest.run) else {
            return Ok(false);
        };
        let still_newest = || async { self.newest().get(&task).is_some_and(|newest| newest.view == view) };
        let end = || async {
            // Still the newest: the runner holds the task from the asking
            // above to here, and nothing of the task's views changes without.
            let mine = self.newest().remove(&task);
            if let Some(mine) = mine {
                self.terminals.end_same(&key(mine.run), &mine.terminal).await;
            }
        };
        self.runner.close_view(run, still_newest, end).await
    }

    /// The client of `terminal` is gone. If that terminal is still the
    /// run's, it is taken out, and the view it was shown in is closed. If
    /// another has taken its place, nothing is changed.
    async fn ended(&self, task: i64, run: i64, terminal: &Arc<SessionTerminal>) -> Result<bool> {
        let still_the_runs = || async { self.terminals.get_any(&key(run)).await.is_some_and(|there| Arc::ptr_eq(&there, terminal)) };
        let end = || async {
            self.terminals.end_same(&key(run), terminal).await;
            let mut newest = self.newest();
            if newest.get(&task).is_some_and(|newest| Arc::ptr_eq(&newest.terminal, terminal)) {
                newest.remove(&task);
            }
        };
        self.runner.close_view(run, still_the_runs, end).await
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::native::checkout::Checkouts;
    use crate::native::claude_cli::{ClaudeCli, CliReply, Limits, Ran, KEPT_VARIABLES};
    use crate::native::db::NativeDb;
    use crate::native::followups::FollowUps;
    use crate::native::runner::{Places, Waits};
    use futures::future::BoxFuture;
    use serde_json::{json, Value};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    const SESSION: &str = "2db186c2-7d3d-43d9-9ecd-d75125f27323";

    /// A stand-in for `claude` that has only a list.
    #[derive(Default)]
    struct Listing {
        rows: Mutex<Vec<Value>>,
        /// When set, a read of the list waits here.
        gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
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
                let gate = self.gate.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                CliReply { ran: Ran::Finished { code: Some(0) }, stdout: Value::Array(self.rows.lock().unwrap().clone()).to_string(), stderr: String::new() }
            })
        }
        fn stop<'a>(&'a self, _: &'a str) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }
        fn remove<'a>(&'a self, _: &'a str, _: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }
    }

    /// Wait, at most five seconds, for `$ok` to hold.
    macro_rules! eventually {
        ($ok:expr, $($why:tt)+) => {{
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !$ok {
                assert!(std::time::Instant::now() < deadline, $($why)+);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }};
    }

    /// The project `pilot` with a checkout that is there, its task 1, and
    /// run 1 with the session `SESSION`. The client is a stand-in: a
    /// `/bin/sh` script, whose `$1` is the short id it was to attach to.
    struct World {
        dir: tempfile::TempDir,
        db: NativeDb,
        list: Arc<Listing>,
        runner: Arc<Runner>,
        follow_ups: FollowUps,
        terminals: Arc<TerminalRegistry>,
        views: Arc<Views>,
        /// What the stand-in client runs.
        script: Arc<Mutex<&'static str>>,
    }

    impl World {
        async fn new(script: &'static str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let checkout = dir.path().join("checkout");
            std::fs::create_dir_all(&checkout).unwrap();
            std::fs::create_dir_all(dir.path().join("user")).unwrap();
            let db = NativeDb::open(&NativeDb::file_under(&dir.path().join("data"))).await.unwrap();
            sqlx::query("INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES ('pilot', ?, ?, 'git@example.invalid:pilot.git', 'then')")
                .bind(dir.path().join("user").to_string_lossy().as_ref())
                .bind(checkout.to_string_lossy().as_ref())
                .execute(db.pool())
                .await
                .unwrap();
            sqlx::query("INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (1, 'pilot', 1, 'tasks/1.md', 't', 'running', 'then', 'then')")
                .execute(db.pool())
                .await
                .unwrap();
            sqlx::query("INSERT INTO runs (id, task_id, name_tag, claude_session_id, short_id) VALUES (1, 1, 'bhq-pilot-t1-r1-a1b2', ?, ?)")
                .bind(SESSION)
                .bind(&SESSION[..8])
                .execute(db.pool())
                .await
                .unwrap();
            let list = Arc::new(Listing::default());
            let native = dir.path().join("native");
            let places = Places { native_dir: native.clone(), exe: PathBuf::from("/Applications/bot-hq"), socket: native.join("hook.sock") };
            let waits = Waits { stopped: Duration::from_millis(300), listed: Duration::from_millis(300), poll: Duration::from_millis(10), settle: Duration::ZERO };
            let follow_ups = FollowUps::new(db.clone());
            let runner = Arc::new(Runner::new(db.clone(), list.clone(), Checkouts::with_env(std::iter::empty()), follow_ups.clone(), places).with_waits(waits));
            let terminals = Arc::new(TerminalRegistry::new());
            let script = Arc::new(Mutex::new(script));
            let client: Client = Arc::new({
                let script = script.clone();
                move |short: &str| {
                    let mut cmd = CommandBuilder::new("/bin/sh");
                    cmd.args(["-c", *script.lock().unwrap(), "client", short]);
                    Ok(cmd)
                }
            });
            let views = Views::pacing(runner.clone(), terminals.clone(), client, Duration::from_millis(50));
            Self { dir, db, list, runner, follow_ups, terminals, views, script }
        }

        fn checkout(&self) -> PathBuf {
            self.dir.path().join("checkout")
        }

        /// The list shows the session: with a process, or with none.
        fn shows(&self, alive: bool) {
            self.shows_session(SESSION, alive);
        }

        /// The list shows `session`, and nothing else.
        fn shows_session(&self, session: &str, alive: bool) {
            let mut row = json!({"id": &session[..8], "sessionId": session, "kind": "background", "cwd": self.checkout().display().to_string(), "state": "done", "startedAt": 1});
            if alive {
                (row["pid"], row["status"], row["state"]) = (json!(4242), json!("busy"), json!("working"));
            }
            *self.list.rows.lock().unwrap() = vec![row];
        }

        async fn attached(&self) -> i64 {
            sqlx::query_scalar("SELECT attached FROM runs WHERE id = 1").fetch_one(self.db.pool()).await.unwrap()
        }

        /// The operations, each as `kind state`.
        async fn ops(&self) -> Vec<String> {
            sqlx::query_scalar("SELECT kind || ' ' || state FROM ops ORDER BY id").fetch_all(self.db.pool()).await.unwrap()
        }

        /// How often the stand-in client was started, when its script says so in `../starts`.
        fn starts(&self) -> usize {
            std::fs::read_to_string(self.dir.path().join("starts")).map_or(0, |said| said.lines().count())
        }

        async fn open(&self) -> Opened {
            self.views.open(1, None).await.unwrap().expect("refused")
        }
    }

    /// What a terminal has printed so far.
    fn printed(term: &SessionTerminal) -> String {
        String::from_utf8_lossy(&term.open_view().0).into_owned()
    }

    /// A program that prints back what is typed into its terminal.
    fn echoing() -> CommandBuilder {
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.args(["-c", "cat"]);
        cmd
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_view_runs_the_sessions_client_in_the_checkout_under_a_key_of_its_own() {
        let w = World::new("echo \"client of $1 in $(pwd -P)\"; sleep 30").await;
        w.shows(true);
        let opened = w.open().await;
        assert_eq!((opened.key.as_str(), opened.run, opened.view, opened.wakes), ("native:run:1", 1, 1, false));
        assert_eq!((opened.cols, opened.rows), (120, 30));
        let term = w.terminals.get_live("native:run:1").await.expect("no terminal under the view's key");
        assert_eq!(term.session_id, "native:run:1", "its output is not sent under its key");
        assert_eq!(w.attached().await, 1);
        let wanted = format!("client of 2db186c2 in {}", w.checkout().canonicalize().unwrap().display());
        eventually!(printed(&term).contains(&wanted), "the client did not run as it should: {:?}", printed(&term));
        // What it has printed by then is what the next view of it starts from.
        assert!(String::from_utf8_lossy(&w.open().await.snapshot).contains(&wanted));
        assert!(w.views.close(1, 2).await.unwrap());
    }

    /// A second view of a task shows the terminal that is there: its client
    /// is not started a second time. And only the newest view's close ends
    /// the terminal; an older view's, or a late one, changes nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn only_the_newest_view_of_a_task_closes_its_terminal() {
        let w = World::new("echo started >> ../starts; sleep 30").await;
        w.shows(true);
        let (first, second) = (w.open().await, w.open().await);
        assert_eq!((first.view, second.view), (1, 2));
        let term = w.terminals.get_live(&key(1)).await.unwrap();
        eventually!(w.starts() == 1, "the client was not started");
        // An older view's close, and the close of a task that has no view.
        assert!(!w.views.close(1, first.view).await.unwrap());
        assert!(!w.views.close(2, second.view).await.unwrap());
        assert!(!term.is_dead() && w.attached().await == 1, "a close that was not the newest view's changed something");
        // The newest view's close ends the terminal, and the run is no longer open in a view.
        assert!(w.views.close(1, second.view).await.unwrap());
        eventually!(term.is_dead(), "the terminal was not ended");
        assert!(w.terminals.get_any(&key(1)).await.is_none());
        assert_eq!(w.attached().await, 0);
        // Closed already: nothing is left to close.
        assert!(!w.views.close(1, second.view).await.unwrap());
        assert_eq!(w.starts(), 1, "the client was started more than once");

        // A session with no process, opened; the list goes on showing it so. A second view of
        // its terminal is the same look again: nothing new is written down for it.
        let w = World::new("sleep 30").await;
        w.shows(false);
        let (first, second) = (w.open().await, w.open().await);
        assert!(first.wakes && !second.wakes);
        assert_eq!(w.ops().await, ["attach running"], "a terminal that was only shown again was written down as a new opening");
        assert!(w.views.close(1, second.view).await.unwrap());
    }

    /// A close that names the view which was the newest when it was asked
    /// for, and is not any more when its turn comes, changes nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_close_that_is_overtaken_by_a_newer_view_changes_nothing() {
        let w = World::new("sleep 30").await;
        w.shows(true);
        let first = w.open().await;
        let term = w.terminals.get_live(&key(1)).await.unwrap();
        // Something of the task is under way and holds it: a message's wake, waiting for the list.
        w.follow_ups.enqueue(1, "Also update the README.", crate::native::hook::Sender::User).await.unwrap();
        w.follow_ups.set_attached(1, false).await.unwrap();
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.list.gate.lock().unwrap() = Some(gate.clone());
        let pumping = tokio::spawn({
            let runner = w.runner.clone();
            async move { runner.pump(1).await.unwrap() }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        // Behind it, in this order: the task is opened again, and the first view's close arrives.
        let opening = tokio::spawn({
            let views = w.views.clone();
            async move { views.open(1, None).await.unwrap().expect("refused") }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let closing = tokio::spawn({
            let (views, view) = (w.views.clone(), first.view);
            async move { views.close(1, view).await.unwrap() }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!opening.is_finished() && !closing.is_finished());
        *w.list.gate.lock().unwrap() = None;
        gate.add_permits(8);
        pumping.await.unwrap();
        let second = opening.await.unwrap();
        assert!(!closing.await.unwrap(), "a close that a newer view had overtaken closed something");
        assert!(!term.is_dead(), "the terminal of the newer view was ended");
        assert_eq!(w.attached().await, 1, "the newer view was closed");
        assert!(w.views.close(1, second.view).await.unwrap());
    }

    /// A task's earlier run may still have a terminal when the task has a
    /// new run, and a view of that. The end of the earlier one closes the
    /// earlier run's view on record, and leaves the task's newest view.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_end_of_an_earlier_runs_terminal_leaves_the_tasks_newest_view() {
        const LATER: &str = "56898fcb-79be-4d7b-a1b3-0aa0273a2fab";
        let w = World::new("sleep 30").await;
        w.shows(true);
        w.open().await;
        let earlier = w.terminals.get_live(&key(1)).await.unwrap();
        // The task's session was removed and it was started again: a new run, with its own session.
        sqlx::query("UPDATE runs SET ended_at = 'then' WHERE id = 1").execute(w.db.pool()).await.unwrap();
        sqlx::query("INSERT INTO runs (id, task_id, name_tag, claude_session_id, short_id) VALUES (2, 1, 'bhq-pilot-t1-r2-c3d4', ?, ?)").bind(LATER).bind(&LATER[..8]).execute(w.db.pool()).await.unwrap();
        w.shows_session(LATER, true);
        let newest = w.open().await;
        assert_eq!((newest.run, newest.key.as_str()), (2, "native:run:2"));
        // The earlier run's client ends.
        earlier.kill();
        eventually!(w.attached().await == 0, "the earlier run stayed open in a view after its client had ended");
        let later = w.terminals.get_live(&key(2)).await.expect("the newer run's terminal was ended");
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT attached FROM runs WHERE id = 2").fetch_one(w.db.pool()).await.unwrap(), 1);
        // The task's newest view is still the one to close.
        assert!(w.views.close(1, newest.view).await.unwrap(), "the end of an earlier run's terminal took the task's newest view");
        eventually!(later.is_dead(), "the terminal was not ended");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_client_that_ends_by_itself_closes_its_view() {
        // Beside a session that is alive.
        let w = World::new("echo bye").await;
        w.shows(true);
        let opened = w.open().await;
        eventually!(w.attached().await == 0, "the run stayed open in a view after its client had ended");
        eventually!(w.terminals.get_any(&key(1)).await.is_none(), "the terminal of a client that had ended was kept");
        assert!(!w.views.close(1, opened.view).await.unwrap(), "a view that had ended was closed a second time");
        // Its opening is settled where the view ends: the list shows the session running.
        assert_eq!(w.ops().await, ["attach succeeded"]);

        // An opening that was to wake the session: its client ends, and the list never showed
        // the session running. What became of that opening is then not known.
        let w = World::new("echo bye").await;
        w.shows(false);
        assert!(w.open().await.wakes);
        eventually!(w.attached().await == 0, "the run stayed open in a view after its client had ended");
        eventually!(w.ops().await == ["attach unknown"], "{:?}", w.ops().await);
    }

    /// Finding from the design review (EYES-2, check c): the end of a
    /// terminal that has been replaced must not end, or close, what replaced
    /// it.
    #[tokio::test]
    async fn the_end_of_an_old_terminal_leaves_a_newer_view_as_it_is() {
        let w = World::new("sleep 30").await;
        w.shows(true);
        let first = w.open().await;
        let old = w.terminals.get_live(&key(1)).await.unwrap();
        // The client dies. Nothing here lets go of the thread until the task is opened again,
        // so whoever waits for that end has not acted on it when the opening takes the task.
        old.kill();
        while !old.is_dead() {
            std::thread::sleep(Duration::from_millis(5));
        }
        let second = w.open().await;
        assert_eq!(second.view, first.view + 1);
        let new = w.terminals.get_live(&key(1)).await.expect("no new terminal");
        assert!(!Arc::ptr_eq(&old, &new), "a terminal whose client had ended was shown again");
        // Now the old terminal's end is acted on. It is not the run's terminal any more.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!new.is_dead(), "the old terminal's end took the new one");
        assert!(w.terminals.get_live(&key(1)).await.is_some_and(|there| Arc::ptr_eq(&there, &new)));
        assert_eq!(w.attached().await, 1, "the old terminal's end closed the newer view");
        assert!(w.views.close(1, second.view).await.unwrap());
    }

    /// What makes a write of whether a run is open in a view fail: every such write, or only the taking off.
    const NO_VIEW_WRITTEN: &str = "CREATE TRIGGER no_view BEFORE UPDATE OF attached ON runs BEGIN SELECT RAISE(ABORT, 'whether it is open in a view could not be written'); END";
    const NO_END_WRITTEN: &str = "CREATE TRIGGER no_view BEFORE UPDATE OF attached ON runs WHEN NEW.attached = 0 BEGIN SELECT RAISE(ABORT, 'the end of the view could not be written'); END";

    /// Finding f5106cb6. A terminal is shown again, and that could not be
    /// written down. The view that was open before is still the task's
    /// newest: its close is still the one that closes.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_view_that_could_not_be_shown_again_leaves_the_older_view_the_one_to_close() {
        let w = World::new("sleep 30").await;
        w.shows(true);
        let first = w.open().await;
        let term = w.terminals.get_live(&key(1)).await.unwrap();
        sqlx::query(NO_VIEW_WRITTEN).execute(w.db.pool()).await.unwrap();
        assert!(w.views.open(1, None).await.is_err(), "a view that could not be written down was opened");
        sqlx::query("DROP TRIGGER no_view").execute(w.db.pool()).await.unwrap();
        assert!(w.views.close(1, first.view).await.unwrap(), "the view that was open could no longer be closed");
        eventually!(term.is_dead(), "the terminal was not ended");
        assert_eq!(w.attached().await, 0);
    }

    /// Finding f5106cb6. A view's close could not be written down. Nothing
    /// of the view is given up: its terminal runs on, it is still the task's
    /// newest, and the same close, asked for again, closes it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_close_that_could_not_be_written_down_can_be_asked_for_again() {
        let w = World::new("sleep 30").await;
        w.shows(true);
        let opened = w.open().await;
        let term = w.terminals.get_live(&key(1)).await.unwrap();
        sqlx::query(NO_VIEW_WRITTEN).execute(w.db.pool()).await.unwrap();
        assert!(w.views.close(1, opened.view).await.is_err(), "a close that could not be written down was taken as made");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!term.is_dead(), "the terminal of a view whose close could not be written down was ended");
        assert_eq!(w.attached().await, 1);
        sqlx::query("DROP TRIGGER no_view").execute(w.db.pool()).await.unwrap();
        assert!(w.views.close(1, opened.view).await.unwrap(), "a view whose close had failed could not be closed any more");
        eventually!(term.is_dead(), "the terminal was not ended");
        assert_eq!(w.attached().await, 0);
    }

    /// Finding f5106cb6. A client ends by itself while that cannot be
    /// written down. Its terminal is kept as the run's, so that the end can
    /// be written once it can be: without the app being started again, and
    /// without anybody asking.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_end_of_a_client_is_written_down_once_it_can_be() {
        let w = World::new("echo bye").await;
        sqlx::query(NO_END_WRITTEN).execute(w.db.pool()).await.unwrap();
        w.shows(true);
        w.open().await;
        let term = w.terminals.get_any(&key(1)).await.unwrap();
        eventually!(term.is_dead(), "the stand-in client did not end");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(w.attached().await, 1);
        assert!(w.terminals.get_any(&key(1)).await.is_some_and(|there| Arc::ptr_eq(&there, &term)), "the terminal whose end is not written down yet was given up");
        sqlx::query("DROP TRIGGER no_view").execute(w.db.pool()).await.unwrap();
        eventually!(w.attached().await == 0, "the end of a client was never written down");
        eventually!(w.terminals.get_any(&key(1)).await.is_none(), "the terminal of a client that had ended was kept");

        // Meanwhile the task is opened again: the old terminal's end is not the newer view's.
        let w = World::new("sleep 0.2").await;
        sqlx::query(NO_END_WRITTEN).execute(w.db.pool()).await.unwrap();
        w.shows(true);
        w.open().await;
        let old = w.terminals.get_any(&key(1)).await.unwrap();
        eventually!(old.is_dead(), "the stand-in client did not end");
        *w.script.lock().unwrap() = "sleep 30";
        let second = w.open().await;
        let new = w.terminals.get_live(&key(1)).await.expect("no new terminal");
        assert!(!Arc::ptr_eq(&old, &new));
        sqlx::query("DROP TRIGGER no_view").execute(w.db.pool()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!new.is_dead(), "the old terminal's end took the new one");
        assert_eq!(w.attached().await, 1, "the old terminal's end closed the newer view");
        assert!(w.views.close(1, second.view).await.unwrap());
    }

    /// Advisory 3e003e85. Before the area's database is closed, nobody may be
    /// about to write down a client's end any more. `shut_down` ends every
    /// client the views started (the sessions they showed run on), opens no
    /// view afterwards, and says `Ok` only when no such writing is left.
    /// For the views it ends itself nothing is written: the next start of
    /// the app finds no view open.
    #[tokio::test(flavor = "multi_thread")]
    async fn shutting_down_ends_the_clients_and_waits_for_an_end_that_is_being_written_down() {
        let w = World::new("sleep 30").await;
        w.shows(true);
        w.open().await;
        let term = w.terminals.get_live(&key(1)).await.unwrap();
        assert_eq!(w.views.shut_down(Duration::from_secs(5)).await, Ok(()));
        eventually!(term.is_dead(), "a client was left running");
        assert!(w.terminals.get_any(&key(1)).await.is_none(), "a terminal was kept");
        assert_eq!(w.attached().await, 1, "something was written for a view the shutting down ended");
        assert!(w.views.open(1, None).await.is_err(), "a view was opened by an app that is going away");

        // An end that cannot be written down is tried again and again: the shutting down ends that.
        let w = World::new("echo bye").await;
        sqlx::query(NO_END_WRITTEN).execute(w.db.pool()).await.unwrap();
        w.shows(true);
        w.open().await;
        let term = w.terminals.get_any(&key(1)).await.unwrap();
        eventually!(term.is_dead(), "the stand-in client did not end");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(w.views.shut_down(Duration::from_secs(5)).await, Ok(()));

        // An end that is being written down at that moment is waited for. Here it waits for the
        // list: its opening is still under way, and the look that settles it does not come back.
        let w = World::new("sleep 0.3").await;
        w.shows(false);
        w.open().await;
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.list.gate.lock().unwrap() = Some(gate.clone());
        let term = w.terminals.get_any(&key(1)).await.unwrap();
        eventually!(term.is_dead(), "the stand-in client did not end");
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(w.views.shut_down(Duration::from_millis(200)).await, Err(StillEnding), "the shutting down did not wait for an end that was being written down");
        *w.list.gate.lock().unwrap() = None;
        gate.add_permits(8);
        assert_eq!(w.views.shut_down(Duration::from_secs(5)).await, Ok(()));
        assert_eq!((w.attached().await, w.ops().await), (0, vec!["attach unknown".to_string()]), "an end that was being written down was cut short");
        assert!(w.views.close(1, 1).await.is_err(), "a view was closed by an app that had shut its views down");

        // An opening that is under way is waited for as well. Its client is started, and ended at once.
        let w = World::new("sleep 30").await;
        w.shows(false);
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.list.gate.lock().unwrap() = Some(gate.clone());
        let opening = tokio::spawn({
            let views = w.views.clone();
            async move { views.open(1, None).await.unwrap() }
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(w.views.shut_down(Duration::from_millis(200)).await, Err(StillEnding), "the shutting down did not wait for an opening that was under way");
        *w.list.gate.lock().unwrap() = None;
        gate.add_permits(8);
        assert!(opening.await.unwrap().is_ok());
        assert_eq!(w.views.shut_down(Duration::from_secs(5)).await, Ok(()));
        assert!(w.terminals.get_any(&key(1)).await.is_none(), "the client of an opening that was under way was left running");
    }

    /// Finding 715d7ff2. `native-run-1` is an id a session may have. Its
    /// shell and the view of run 1 are two terminals, whichever is there
    /// first: what is typed into one arrives in that one, and closing one
    /// leaves the other.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_view_and_a_session_with_a_like_name_never_share_a_terminal() {
        // The session's shell is there first.
        let w = World::new("cat").await;
        w.shows(true);
        let shell = w.terminals.put_shell_for_tests("native-run-1", echoing()).await;
        let opened = w.open().await;
        let view = w.terminals.get_live(&opened.key).await.unwrap();
        assert!(!Arc::ptr_eq(&shell, &view), "the view was given the session's shell");
        assert!(w.terminals.get_live("native-run-1").await.is_some_and(|there| Arc::ptr_eq(&there, &shell)), "the view took the session's place");
        view.write_input(b"for-the-view\n").unwrap();
        shell.write_input(b"for-the-shell\n").unwrap();
        eventually!(printed(&view).contains("for-the-view") && printed(&shell).contains("for-the-shell"), "{:?} {:?}", printed(&view), printed(&shell));
        assert!(!printed(&view).contains("for-the-shell") && !printed(&shell).contains("for-the-view"));
        // The view is closed: the session's shell goes on.
        assert!(w.views.close(1, opened.view).await.unwrap());
        eventually!(view.is_dead(), "the view's terminal was not ended");
        assert!(!shell.is_dead() && w.terminals.get_live("native-run-1").await.is_some(), "closing the view ended the session's shell");
        w.terminals.kill_and_remove("native-run-1").await;

        // The view is there first; then the session's shell comes, and is closed with its session.
        let w = World::new("cat").await;
        w.shows(true);
        let opened = w.open().await;
        let view = w.terminals.get_live(&opened.key).await.unwrap();
        let shell = w.terminals.put_shell_for_tests("native-run-1", echoing()).await;
        assert!(w.terminals.get_live(&opened.key).await.is_some_and(|there| Arc::ptr_eq(&there, &view)), "the session's shell took the view's place");
        w.terminals.kill_and_remove("native-run-1").await;
        eventually!(shell.is_dead(), "the session's shell was not ended");
        assert!(!view.is_dead(), "closing the session ended the task's view");
        assert_eq!(w.attached().await, 1);
        assert!(w.views.close(1, opened.view).await.unwrap());
    }

    /// Check (a) of the design review: a terminal's command starts out with
    /// the app's whole environment, and the client is to get the kept
    /// variables alone.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_real_clients_terminal_is_given_the_kept_variables_and_no_others() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("claude");
        std::fs::write(&program, format!("#!/bin/sh\nenv > '{0}/env'\necho \"$@\" > '{0}/args'\n", dir.path().display())).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let app_env = [("PATH", std::env::var_os("PATH").unwrap()), ("HOME", dir.path().into()), ("BOT_HQ_SESSION_ID", "s-0a3813c2".into())];
        let claude = Arc::new(RealClaude::with(&program, app_env.map(|(name, value)| (OsString::from(name), value)), dir.path().join("neutral"), Limits::default()));
        let client = real_client(claude);
        let term = SessionTerminal::spawn_command(&key(1), client("2db186c2").unwrap(), Some(dir.path().to_path_buf()), None).unwrap();
        tokio::time::timeout(Duration::from_secs(10), term.wait_dead()).await.expect("the stand-in client did not end");
        assert_eq!(std::fs::read_to_string(dir.path().join("args")).unwrap(), "attach 2db186c2\n", "{}", printed(&term));
        let env = std::fs::read_to_string(dir.path().join("env")).unwrap();
        for name in env.lines().map(|line| line.split('=').next().unwrap()) {
            assert!(KEPT_VARIABLES.contains(&name) || ["PWD", "SHLVL", "_", "OLDPWD"].contains(&name), "{name} reached the client");
        }
        assert!(env.lines().any(|line| line.starts_with("PATH=")), "{env}");
        // A short id that is none makes no command.
        assert!(client("not-a-short-id").is_err());
    }
}
