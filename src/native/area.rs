//! The native area as the app runs it: one database, one runner, one set of
//! task views, one watcher, one server for the sessions' turn-end hook and
//! one task list. This file is where they are put together, started in a
//! fixed order, and ended in a fixed order.
//!
//! **One of each, for the whole app.** The runner's locks, the views' record
//! of which terminal is a task's newest, and the task list's hold of a
//! project all live in memory: a second runner, or a second task list,
//! would not see them.
//!
//! **Started in this order** ([`Native::start`]): the database; the runner;
//! the views (a stop or a removal ends a task's view through them, so they
//! are there before anything can ask for one); then what the last run of
//! the app left behind is put right (no view is open any more, and every
//! operation that was under way is looked at again); then the hook's server
//! listens; then the watcher looks. The start asks whether the area is still
//! wanted after everything it has waited for: before it puts anything right
//! (that can take a while, it may read Claude Code's list), before the
//! server is made, and before the watcher is set to look. When the app is
//! closing it stops there, and what it has built so far is handed over as
//! it is.
//!
//! **Ended in this order** ([`Ends::end`]): the watcher (it sets the runner
//! to work); the hook's server; the views, whose clients are seen out and
//! written down; and only then the database. Each waits for its own work
//! that is under way, within the one deadline. The first that has not ended
//! in time stops the ending there, and the database stays open: something
//! may still write to it.
//!
//! Who may call in, and when, is not this file's business: see
//! [`crate::native::handle`].

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::sync::broadcast;
use tokio::time::Instant;

use crate::core::terminal::TerminalRegistry;
use crate::native::checkout::Checkouts;
use crate::native::claude_cli::{ClaudeCli, RealClaude};
use crate::native::db::NativeDb;
use crate::native::followups::FollowUps;
#[cfg(unix)]
use crate::native::followups::HookServer;
use crate::native::handle::{Ends, Handle, Wanted};
use crate::native::library::Library;
use crate::native::runner::{Places, Runner, Waits};
use crate::native::tasks::{Files, Tasks};
use crate::native::transcript;
use crate::native::view::{self, Views};
use crate::native::watch::{self, Watcher, Watching};

/// The owner of the app's one native area.
pub type NativeHandle = Handle<Native>;

/// How long a start that failed part way gives what it had built to end.
const GIVING_UP: Duration = Duration::from_secs(2);

/// What the area is started with.
pub struct Config {
    /// The app's `.local` folder: the area's own files are under `native/`
    /// in it.
    pub local_dir: PathBuf,
    /// The bot-hq program, for the turn-end hook's command.
    pub exe: PathBuf,
    /// The user's home folder: Claude Code keeps its sessions' records
    /// under it.
    pub home: PathBuf,
    /// The projects' library.
    pub files: Arc<dyn Files>,
    /// The app's terminals: a task's view is one of them, under a key of
    /// its own.
    pub terminals: Arc<TerminalRegistry>,
    pub claude: Arc<dyn ClaudeCli>,
    /// What runs as a view's client.
    pub client: view::Client,
    pub waits: Waits,
    pub watch_pace: watch::Pace,
    pub view_pace: view::Pace,
}

impl Config {
    /// The area as the app runs it: the real `claude`, and the usual waits.
    pub fn real(local_dir: PathBuf, exe: PathBuf, home: PathBuf, library: Library, terminals: Arc<TerminalRegistry>) -> Self {
        let claude = Arc::new(RealClaude::new(native_dir(&local_dir).join(NEUTRAL)));
        Self {
            local_dir,
            exe,
            home,
            files: Arc::new(library),
            terminals,
            client: view::real_client(Arc::clone(&claude)),
            claude,
            waits: Waits::default(),
            watch_pace: watch::Pace::default(),
            view_pace: view::Pace::default(),
        }
    }
}

/// The folder, under the area's own, where `claude` is run for what belongs
/// to no project.
const NEUTRAL: &str = "neutral";

/// The area's own folder under the app's `.local`.
fn native_dir(local_dir: &Path) -> PathBuf {
    local_dir.join("native")
}

/// Something of the area has changed: whoever shows it reads again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    /// The project it was in, when that is known.
    pub project: Option<String>,
}

#[cfg_attr(not(unix), allow(dead_code))]
pub struct Native {
    db: NativeDb,
    follow_ups: FollowUps,
    runner: Arc<Runner>,
    tasks: Tasks,
    views: Arc<Views>,
    watcher: Arc<Watcher>,
    /// `None` when the start stopped before the watcher was set to look.
    watching: Option<Watching>,
    /// `None` when the start stopped before the server listened.
    #[cfg(unix)]
    hooks: Option<tokio::sync::Mutex<HookServer>>,
    changes: broadcast::Sender<Changed>,
    /// What passes the watcher's changes on.
    passing_on: Option<tokio::task::AbortHandle>,
}

impl Native {
    /// Start the area: see the order at the top of this file. An error says
    /// why the area is not available in this run of the app; what had been
    /// built by then has been ended. When `wanted` says the app is closing,
    /// what has been built so far is returned as it is, with nothing more
    /// started, for the closing to end.
    #[cfg(unix)]
    pub async fn start(config: Config, wanted: Wanted) -> Result<Self, String> {
        let said = |failed: anyhow::Error| format!("{failed:#}");
        let dir = native_dir(&config.local_dir);
        let db = NativeDb::open(&NativeDb::file_under(&config.local_dir)).await.map_err(said)?;
        let follow_ups = FollowUps::new(db.clone());
        let places = Places { native_dir: dir.clone(), exe: config.exe, socket: dir.join("hook.sock") };
        let socket = places.socket.clone();
        let runner = Arc::new(Runner::new(db.clone(), Arc::clone(&config.claude), Checkouts::new(), follow_ups.clone(), places).with_waits(config.waits));
        // The views before anything else of the runner's is used: they give it the way to end a task's view.
        let views = Views::pacing(Arc::clone(&runner), config.terminals, config.client, config.view_pace);
        let watcher = Arc::new(Watcher::new(db.clone(), config.claude, Arc::clone(&runner), follow_ups.clone(), transcript::projects_dir(&config.home)).with_pace(config.watch_pace));
        let tasks = Tasks::new(db.clone(), config.files);
        let mut area = Self { db, follow_ups, runner, tasks, views, watcher, watching: None, hooks: None, changes: broadcast::channel(64).0, passing_on: None };
        // From here on what was built is `area`'s: a failure ends it before it is told.
        match area.set_going(&dir, &socket, &wanted).await {
            Ok(()) => Ok(area),
            Err(failed) => {
                let _ = area.end(Instant::now() + GIVING_UP).await;
                Err(said(failed))
            }
        }
    }

    /// What a start does once the area's parts are there: put right what the
    /// last run of the app left, then let the server listen and the watcher
    /// look. It stops, with no error, when the area is no longer wanted:
    /// asked before each of the three.
    #[cfg(unix)]
    async fn set_going(&mut self, dir: &Path, socket: &Path, wanted: &Wanted) -> anyhow::Result<()> {
        use anyhow::Context;
        if !wanted.still() {
            return Ok(());
        }
        std::fs::create_dir_all(dir.join(NEUTRAL)).with_context(|| format!("making {}", dir.join(NEUTRAL).display()))?;
        // The app that had the views open is gone, and so are its terminals. Put right while
        // nothing can open a view and nothing yet asks whether one is open.
        self.follow_ups.clear_attached().await?;
        // What was under way when the app went: looked at again, never run again.
        self.runner.reconcile().await?;
        if !wanted.still() {
            return Ok(());
        }
        self.hooks = Some(tokio::sync::Mutex::new(HookServer::bind(socket, self.follow_ups.clone()).await?));
        // Making the server waited: the word may have come meanwhile. Asked again, so that
        // nothing is set to look for an app that is closing.
        #[cfg(test)]
        wanted.pause();
        if !wanted.still() {
            return Ok(());
        }
        let (mut heard, changes) = (self.watcher.changes(), self.changes.clone());
        let passing_on = tokio::spawn(async move {
            loop {
                let changed = match heard.recv().await {
                    Ok(watch::Change::Run { project, .. }) => Changed { project: Some(project) },
                    // The list as a whole, or more changes than were kept: read everything again.
                    Ok(watch::Change::List { .. }) | Err(broadcast::error::RecvError::Lagged(_)) => Changed { project: None },
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                let _ = changes.send(changed);
            }
        });
        self.passing_on = Some(passing_on.abort_handle());
        self.watching = Some(Arc::clone(&self.watcher).run());
        Ok(())
    }

    /// The area cannot run here yet.
    #[cfg(not(unix))]
    pub async fn start(config: Config, wanted: Wanted) -> Result<Self, String> {
        let _ = (config, wanted);
        Err("native tasks need a Unix system for now: a task's turn-end hook reaches the app over a Unix socket".to_string())
    }

    /// How the watcher is doing.
    pub fn health(&self) -> watch::Health {
        self.watcher.health()
    }

    /// The projects' tasks.
    pub fn tasks(&self) -> &Tasks {
        &self.tasks
    }

    /// What changes, as it changes.
    pub fn changes(&self) -> broadcast::Receiver<Changed> {
        self.changes.subscribe()
    }
}

impl Ends for Native {
    fn end(&self, deadline: Instant) -> BoxFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async move {
            let left = || deadline.saturating_duration_since(Instant::now());
            // The watcher first: it sets the runner to work.
            if let Some(watching) = &self.watching {
                watching.stop(left()).await.map_err(|_| "the watcher was still at work when the time for ending was up".to_string())?;
            }
            if let Some(passing_on) = &self.passing_on {
                passing_on.abort();
            }
            #[cfg(unix)]
            if let Some(hooks) = &self.hooks {
                let stopped = hooks.lock().await.shut_down(left()).await;
                stopped.map_err(|still| format!("{} of the sessions' turn-end questions were still being answered when the time for ending was up", still.0))?;
            }
            let quiet = self.views.shut_down(left()).await.map_err(|_| "a task's view was still being ended when the time for ending was up".to_string())?;
            // Nothing of the area is at work any more: now its database.
            self.db.close().await;
            Ok(left_as_they_were(&quiet))
        })
    }
}

/// The clients of task views that the area's end left running, in words.
fn left_as_they_were(quiet: &view::Quiet) -> Vec<String> {
    let asked = quiet.still_running.iter().map(|run| format!("the client of run {run}'s view was asked to leave, and then told to end, and had not ended"));
    let never_asked = quiet.untouched.iter().map(|run| format!("the client of run {run}'s view still ran and was never asked to leave: nothing of the run could be read or written"));
    asked.chain(never_asked).collect()
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::native::claude_cli::{CliReply, Ran};
    use crate::native::library::{Seen, Writer};
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    const SESSION: &str = "2db186c2-5dc1-4c3f-9a0e-0d6f3a1b7c11";

    /// A stand-in for `claude` that has only a list: the rows the test set.
    /// A read of the list can be made to wait.
    #[derive(Default)]
    struct Listing {
        rows: Mutex<Vec<Value>>,
        reads: AtomicUsize,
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
                self.reads.fetch_add(1, Ordering::SeqCst);
                let gate = self.gate.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                let rows = self.rows.lock().unwrap().clone();
                CliReply { ran: Ran::Finished { code: Some(0) }, stdout: Value::Array(rows).to_string(), stderr: String::new() }
            })
        }

        fn stop<'a>(&'a self, _: &'a str) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }

        fn remove<'a>(&'a self, _: &'a str, _: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }
    }

    /// A library with nothing in it.
    struct NoLibrary;

    impl Files for NoLibrary {
        fn list<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, anyhow::Result<Vec<String>>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn read<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, anyhow::Result<Option<String>>> {
            Box::pin(async { Ok(None) })
        }

        fn write<'a>(&'a self, _: &'a str, _: &'a str, _: &'a str, _: Seen<'a>, _: Writer) -> BoxFuture<'a, anyhow::Result<String>> {
            Box::pin(async { anyhow::bail!("this library takes nothing") })
        }
    }

    struct World {
        dir: tempfile::TempDir,
        list: Arc<Listing>,
    }

    impl World {
        fn new() -> Self {
            Self { dir: tempfile::tempdir().unwrap(), list: Arc::default() }
        }

        fn local(&self) -> PathBuf {
            self.dir.path().join("local")
        }

        fn socket(&self) -> PathBuf {
            native_dir(&self.local()).join("hook.sock")
        }

        /// What the area is started with here: the stand-ins, and no waiting.
        fn config(&self) -> Config {
            Config {
                local_dir: self.local(),
                exe: PathBuf::from("/Applications/bot-hq"),
                home: self.dir.path().join("home"),
                files: Arc::new(NoLibrary),
                terminals: Arc::new(TerminalRegistry::new()),
                claude: self.list.clone(),
                client: Arc::new(|_: &str| -> Result<portable_pty::CommandBuilder, String> { Err("no client in this test".to_string()) }),
                waits: Waits { stopped: Duration::from_millis(300), listed: Duration::from_millis(300), poll: Duration::from_millis(10), settle: Duration::ZERO },
                watch_pace: watch::Pace { look: Duration::from_millis(5), quiet: Duration::from_millis(5), ..watch::Pace::default() },
                view_pace: view::Pace::default(),
            }
        }

        async fn up(&self) -> Native {
            Native::start(self.config(), Wanted::told(false)).await.expect("the area starts")
        }

        /// A task with a run whose session the list shows working: something
        /// for the watcher to look at.
        async fn a_running_task(&self, area: &Native) {
            let pool = area.db.pool();
            sqlx::query("INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES ('pilot', '/x/user/pilot', '/x/native/pilot', 'git@example.invalid:pilot.git', 'then')").execute(pool).await.unwrap();
            sqlx::query("INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (1, 'pilot', 1, 'tasks/001-a.md', 'A', 'running', 'then', 'then')").execute(pool).await.unwrap();
            sqlx::query("INSERT INTO runs (id, task_id, name_tag, claude_session_id, short_id, started_at) VALUES (1, 1, 'bhq-pilot-t1-r1-abcd', ?, ?, 'then')").bind(SESSION).bind(&SESSION[..8]).execute(pool).await.unwrap();
            *self.list.rows.lock().unwrap() = vec![json!({"id": &SESSION[..8], "sessionId": SESSION, "name": "bhq-pilot-t1-r1-abcd", "kind": "background", "pid": 4242,
                "cwd": "/x/native/pilot/.claude/worktrees/t1", "status": "busy", "state": "working", "startedAt": 1})];
        }
    }

    impl World {
        /// A start that the app wrote down and went away before making.
        async fn a_start_that_was_never_made(&self, area: &Native) {
            sqlx::query("INSERT INTO ops (task_id, kind, requested_by, state, started_at) VALUES (1, 'start', 'user', 'running', 'then')").execute(area.db.pool()).await.unwrap();
        }

        /// How that start stands on record.
        async fn the_start(&self, area: &Native) -> String {
            sqlx::query_scalar("SELECT state FROM ops WHERE kind = 'start'").fetch_one(area.db.pool()).await.unwrap()
        }
    }

    /// What the area's end left running is said run by run, and how far
    /// each client was taken.
    #[test]
    fn the_clients_an_end_left_running_are_named() {
        assert_eq!(left_as_they_were(&view::Quiet::default()), Vec::<String>::new());
        let said = left_as_they_were(&view::Quiet { still_running: vec![3, 5], untouched: vec![8] });
        assert_eq!(said.len(), 3);
        assert!(said[0].contains("run 3") && said[1].contains("run 5") && said[0].contains("told to end"), "{said:?}");
        assert!(said[2].contains("run 8") && said[2].contains("never asked to leave"), "{said:?}");
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(2)
    }

    async fn eventually(what: &str, holds: impl Fn() -> bool) {
        let limit = Instant::now() + Duration::from_secs(2);
        while !holds() {
            assert!(Instant::now() < limit, "never came about: {what}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// The area comes up whole: its database is in its own folder, the
    /// hook's server listens, the watcher looks, and what the watcher finds
    /// is passed on. And it ends whole: nothing listens, nothing looks, and
    /// the database is closed. Asked again, the end has nothing left to do.
    #[tokio::test]
    async fn the_area_comes_up_whole_and_ends_whole() {
        let w = World::new();
        let area = w.up().await;
        assert!(NativeDb::file_under(&w.local()).is_file() && w.socket().exists() && native_dir(&w.local()).join(NEUTRAL).is_dir());
        let mut changes = area.changes();
        w.a_running_task(&area).await;
        let heard = tokio::time::timeout(Duration::from_secs(2), changes.recv()).await.expect("nothing of what the watcher found was passed on").unwrap();
        assert_eq!(heard, Changed { project: Some("pilot".into()) });
        eventually("the watcher has read the list", || area.health().list_readable == Some(true)).await;
        assert!(area.health().looked_at.is_some());

        assert_eq!(area.end(soon()).await, Ok(vec![]));
        assert!(area.db.pool().is_closed() && !w.socket().exists(), "the area was called ended with its database open, or its server listening");
        let reads = w.list.reads.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(w.list.reads.load(Ordering::SeqCst), reads, "the watcher went on looking after the area's end");
        let refused = area.views.open(1, None).await.err().expect("a view was opened after the area's end");
        assert!(format!("{refused:#}").contains("closing"), "{refused:#}");
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// What the last run of the app left behind is put right before
    /// anything listens or looks: no view is open any more, and an
    /// operation that was under way is looked at again.
    #[tokio::test]
    async fn what_the_last_run_of_the_app_left_is_put_right_at_the_start() {
        let w = World::new();
        let area = w.up().await;
        w.a_running_task(&area).await;
        sqlx::query("UPDATE runs SET attached = 1").execute(area.db.pool()).await.unwrap();
        w.a_start_that_was_never_made(&area).await;
        assert_eq!(area.end(soon()).await, Ok(vec![]));
        drop(area);
        let area = w.up().await;
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT attached FROM runs").fetch_one(area.db.pool()).await.unwrap(), 0, "a view of the last run of the app still counts as open");
        assert_eq!(w.the_start(&area).await, "failed", "a start the last run of the app wrote down and never made was not looked at again");
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// An area whose database cannot be opened is not started at all: the
    /// reason is given, and nothing of it listens.
    #[tokio::test]
    async fn an_area_whose_database_cannot_be_opened_is_not_started() {
        let w = World::new();
        std::fs::create_dir_all(NativeDb::file_under(&w.local())).unwrap();
        let refused = Native::start(w.config(), Wanted::told(false)).await.err().expect("an area was started without a database");
        assert!(refused.contains("native.db"), "{refused}");
        assert!(!w.socket().exists());
    }

    /// A start that fails part way ends what it had built: the server whose
    /// socket cannot be made leaves no database open behind it.
    #[tokio::test]
    async fn a_start_that_fails_part_way_ends_what_it_had_built() {
        let w = World::new();
        std::fs::create_dir_all(w.socket()).unwrap();
        let refused = Native::start(w.config(), Wanted::told(false)).await.err().expect("an area was started although its server could not listen");
        assert!(refused.contains("hook.sock"), "{refused}");
        // Its database was closed, whole: the log beside it is folded in and gone.
        let mut log = NativeDb::file_under(&w.local()).into_os_string();
        log.push("-wal");
        assert!(NativeDb::file_under(&w.local()).is_file() && !Path::new(&log).exists(), "the database of a start that failed was left open");
        // A new start opens it, once the way is clear.
        std::fs::remove_dir(w.socket()).unwrap();
        let area = w.up().await;
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// A start that is told the app is closing sets nothing going, and puts
    /// nothing right either: no server listens, no watcher looks, and what
    /// the last run of the app left is as it was. What it had built is given
    /// back to be ended, and its end closes the database.
    #[tokio::test]
    async fn a_start_that_is_told_the_app_is_closing_sets_nothing_going() {
        let w = World::new();
        let area = w.up().await;
        w.a_running_task(&area).await;
        w.a_start_that_was_never_made(&area).await;
        assert_eq!(area.end(soon()).await, Ok(vec![]));
        drop(area);
        let reads = w.list.reads.load(Ordering::SeqCst);

        let area = Native::start(w.config(), Wanted::told(true)).await.expect("what was built is handed over, not thrown away");
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(!w.socket().exists(), "a server was set to listen while the app was closing");
        assert_eq!((w.list.reads.load(Ordering::SeqCst), area.health().looked_at), (reads, None), "a watcher was set to look while the app was closing");
        assert_eq!(w.the_start(&area).await, "running", "the start took its time over what the last run left, while the app was closing");
        assert!(!area.db.pool().is_closed());
        assert_eq!(area.end(soon()).await, Ok(vec![]));
        assert!(area.db.pool().is_closed());
    }

    /// The same when the word comes while the start is putting right what
    /// the last run of the app left: it finishes that, and sets nothing
    /// going after it.
    #[tokio::test]
    async fn a_start_that_hears_the_app_closing_meanwhile_sets_nothing_going_after_it() {
        let w = World::new();
        let area = w.up().await;
        w.a_running_task(&area).await;
        // A start whose launch may have been made: looking at it again reads the list.
        sqlx::query("INSERT INTO runs (id, task_id, name_tag, launch_settings_path, started_at) VALUES (2, 1, 'bhq-pilot-t1-r2-abcd', '/x/settings.json', 'then')").execute(area.db.pool()).await.unwrap();
        sqlx::query("UPDATE runs SET ended_at = 'then' WHERE id = 1").execute(area.db.pool()).await.unwrap();
        sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, state, started_at) VALUES (1, 2, 'start', 'user', 'running', 'then')").execute(area.db.pool()).await.unwrap();
        assert_eq!(area.end(soon()).await, Ok(vec![]));
        drop(area);

        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.list.gate.lock().unwrap() = Some(gate.clone());
        let reads = w.list.reads.load(Ordering::SeqCst);
        let (word, wanted) = Wanted::to_be_told();
        let config = w.config();
        let starting = tokio::spawn(async move { Native::start(config, wanted).await });
        eventually("the start is looking at what was left", || w.list.reads.load(Ordering::SeqCst) > reads).await;
        word.send_replace(true);
        gate.add_permits(100);
        let area = starting.await.unwrap().expect("what was built is handed over, not thrown away");
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(!w.socket().exists() && area.health().looked_at.is_none(), "a server or a watcher was set going after the app had begun to close");
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// And the same when the word comes while the hook's server is being
    /// made: the server that was made is ended with the area, and no watcher
    /// is set to look after the word.
    #[tokio::test]
    async fn a_closing_word_that_comes_while_the_server_is_made_starts_no_watcher() {
        let w = World::new();
        let (word, wanted) = Wanted::to_be_told();
        // The start's one pause is where the server has just been made.
        let wanted = wanted.with_a_pause(Arc::new(move || {
            word.send_replace(true);
        }));
        let area = Native::start(w.config(), wanted).await.expect("what was built is handed over, not thrown away");
        w.a_running_task(&area).await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(w.socket().exists(), "the test's word came before the server was made");
        assert_eq!((w.list.reads.load(Ordering::SeqCst), area.health().looked_at), (0, None), "a watcher was set to look after the app had begun to close");
        assert_eq!(area.end(soon()).await, Ok(vec![]));
        assert!(area.db.pool().is_closed() && !w.socket().exists());
    }

    /// The area is not called ended while one of its parts is still at
    /// work: the database stays open for it, and the end can be asked for
    /// again.
    #[tokio::test]
    async fn the_database_stays_open_while_a_part_of_the_area_is_still_at_work() {
        let w = World::new();
        let area = w.up().await;
        w.a_running_task(&area).await;
        eventually("the watcher has looked", || area.health().looked_at.is_some()).await;
        // The next read of the list does not come back.
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.list.gate.lock().unwrap() = Some(gate.clone());
        let reads = w.list.reads.load(Ordering::SeqCst);
        eventually("the watcher is reading the list", || w.list.reads.load(Ordering::SeqCst) > reads).await;
        let refused = area.end(Instant::now() + Duration::from_millis(80)).await.expect_err("the area was called ended while its watcher was at work");
        assert!(refused.contains("watcher"), "{refused}");
        assert!(!area.db.pool().is_closed() && w.socket().exists(), "the database was closed, or the server stopped, under a watcher that was still at work");
        gate.add_permits(100);
        assert_eq!(area.end(soon()).await, Ok(vec![]));
        assert!(area.db.pool().is_closed());
    }

    /// The owner starts the area and ends it: a command is let in while it
    /// is up, and after the ending its database is closed.
    #[tokio::test]
    async fn the_owner_starts_the_area_and_ends_it() {
        use crate::native::handle::{Ended, NotNow, Standing};
        let w = World::new();
        let handle = NativeHandle::new();
        let config = w.config();
        handle.begin(move |wanted| Native::start(config, wanted));
        eventually("the area is up", || handle.standing() == Standing::Ready).await;
        let db = {
            let area = handle.admit().expect("the area is up");
            assert!(w.socket().exists());
            area.db.clone()
        };
        assert_eq!(handle.shut_down(Duration::from_secs(2)).await, Ok(Ended::Clean(vec![])));
        assert!(db.pool().is_closed() && !w.socket().exists());
        assert_eq!(handle.admit().err(), Some(NotNow::Closing));
    }
}
