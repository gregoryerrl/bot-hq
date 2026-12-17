//! The native area as the app runs it: one database, one runner, one set of
//! task views, one watcher, one server for the sessions' turn-end hook, and
//! one task list. This file is where they are put together, started in a
//! fixed order, and ended in a fixed order.
//!
//! **One of each, for the whole app.** The runner's locks, the views' record
//! of which terminal is a task's newest, and the task list's hold of a
//! project all live in memory: a second runner, or a second task list,
//! would not see them.
//!
//! **Started in this order** ([`Native::bring_up`]): the database; the runner;
//! the views (a stop or a removal ends a task's view through them, so they
//! are there before anything can ask for one); then what the last run of
//! the app left behind is put right (no view is open any more, and every
//! operation that was under way is looked at again); then the hook's server
//! listens; then the worker that passes on what nobody asked for (what the
//! watcher finds, a view's own end, and a push of the library that has
//! ended); then the watcher looks. The start asks whether the area is still
//! wanted after everything it has waited for: before it puts anything right
//! (that can take a while, it may read Claude Code's list), before the
//! server is made, and before the watcher is set to look. When the app is
//! closing it stops there, and what it has built so far is handed over as
//! it is.
//!
//! **Ended in this order** ([`Ends::end`]): what tries the starts that wait
//! for room, and the watcher (each sets the runner to work); the worker
//! that passes changes on (it reads the database, and is
//! seen to have ended); the hook's server; the views, whose clients are
//! seen out and written down; and only then the database. Each waits for
//! its own work that is under way, within the one deadline. The first that
//! has not ended in time stops the ending there, before the database is
//! closed: something may still read it or write to it. (That is this file's
//! part. Whoever set the deadline can run out of time during the close
//! itself, so an ending it calls incomplete is no proof that the database
//! is open: see [`crate::native::handle::Ended`].)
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
use crate::native::followups::{Counted, HookServer};
use crate::native::handle::{Ends, Handle, Wanted};
use crate::native::library::{Library, PushSeen};
use crate::native::report::{self, Report as RunReport};
use crate::native::archive::{self, ShelvedView};
use crate::native::deferred::{self, Cancelled};
use crate::native::runner::{Actor, Places, Report, Runner, SentAgain, State, Waits, WhenBusy};
use crate::native::board::{self, Board, KeptView, NativeProjectView, ProjectPauseView, PausedSessionView, ProjectResumeView, TaskDetail};
use crate::native::tasks::{AtLaunch, Created, FileRead, Files, Logged, Marked, Revised, Revision, Synced, Tasks};
use crate::native::transcript;
use crate::native::view::{self, Opened, Views};
use crate::native::watch::{self, Watcher, Watching};

/// The owner of the app's one native area.
pub type NativeHandle = Handle<Native>;

/// How long a start that failed part way gives what it had built to end.
const GIVING_UP: Duration = Duration::from_secs(2);

/// Reads what the library's last push came to: see [`Library::last_push`].
pub type PushRead = Arc<dyn Fn() -> Option<PushSeen> + Send + Sync>;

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
    /// What the library's last push came to.
    pub last_push: PushRead,
    /// How often that is looked at for a change (not zero). A push ends
    /// after the write it follows has returned, so nobody who asked for the
    /// write hears of it.
    pub library_pace: Duration,
    /// The app's terminals: a task's view is one of them, under a key of
    /// its own.
    pub terminals: Arc<TerminalRegistry>,
    pub claude: Arc<dyn ClaudeCli>,
    pub models: crate::native::models::Catalog,
    /// What runs as a view's client.
    pub client: view::Client,
    /// How the projects' checkouts are kept: with which environment `git`
    /// is run.
    pub checkouts: Checkouts,
    pub waits: Waits,
    pub watch_pace: watch::Pace,
    pub view_pace: view::Pace,
    /// Who is told of a turn's end that was counted on a run: the app's own
    /// journal for controllers. `None`: nobody, and no turn end is held back.
    pub turn_ends: Option<TurnEnds>,
    /// The journal a Codex worker's counted turn ends are said through and
    /// acknowledged by (the outbox, [`replay_outbox`]). `None`: they are said
    /// to [`Self::turn_ends`] as a Claude run's are, unacknowledged.
    pub journal: Option<Journal>,
    /// Who is told of a pass of the API check bot-hq may not act on (#189):
    /// the app's own journal for controllers (`native_api_answers`).
    /// `None`: nobody.
    pub api_answers: Option<crate::native::followups::ApiAnswersTold>,
    /// The Codex worker homes' daemons a saved Codex row starts a run with
    /// ([`crate::native::codex`]). `None`: a Codex row is refused
    /// (`model_codex`), as before.
    pub codex: Option<Arc<dyn crate::native::codex::workers::Daemons>>,
    /// Where a project's registered Context Library folder is, for the
    /// policy that decides its Claude runs' sandbox (#217 C2b-4). `None`: the
    /// default folder.
    pub policy_roots: Option<crate::native::runner::PolicyRoots>,
}

/// The API answers again after a turn a passing API error ended, and bot-hq
/// does not stop the session to deliver what waits (#189): said outside the
/// area once for the failure. `failed_at` is the failure's time; `checked_at`
/// and `model` say the check; `because` why bot-hq does not act on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiAnswersSeen {
    pub project: String,
    pub task: i64,
    pub number: i64,
    pub run: i64,
    pub failed_at: String,
    pub checked_at: String,
    pub model: String,
    pub because: String,
}

/// A turn's end that was counted on a run, as it is said outside the area:
/// read from the area's own records when the count was said. `count` is how
/// many turn ends the run has by then; `failed` is the API error that ended
/// the run's last turn, when the run's record has one; `first_check`, when
/// bot-hq is to check whether the API answers again after that error
/// ([`crate::native::followups::ApiChecks`]): only when the run is one to
/// check as it stands then (an error that passes, the task running and not
/// held, its project not paused, no view open, a message waiting).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnEndSeen {
    pub project: String,
    pub task: i64,
    pub number: i64,
    pub run: i64,
    pub count: i64,
    /// The first turn end this saying covers: the run's turn ends `from`
    /// to `count` are said by it (one turn end when the two are equal).
    pub from: i64,
    pub failed: Option<String>,
    pub first_check: Option<String>,
    /// What else the saying must carry: a Codex run's lost daemon, while the
    /// turn it ran is counted on its provisional receipt
    /// ([`crate::native::codex::runs::lose`]).
    pub note: Option<String>,
}

/// A Codex run's daemon found dead while the run was not at rest
/// ([`crate::native::codex::runs::lose`]), as it is said outside the area
/// (`native_run_lost`, whether or not a turn was counted): `lost_at` names
/// the loss, `because` its reason; the census is the run's to show
/// (`task_read`'s `daemon_lost`), whole, as a journal row's detail is cut.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunLostSeen {
    pub project: String,
    pub task: i64,
    pub number: i64,
    pub run: i64,
    pub lost_at: String,
    pub because: String,
}

/// What a Codex run's journal is asked to hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    TurnEnd(TurnEndSeen),
    RunLost(RunLostSeen),
    /// A review on call ended ([`crate::native::review::life`]): `native_review_done`.
    ReviewDone(crate::native::review::life::DoneSeen),
}

/// Whoever is told of a turn's end outside the area. It is called from the
/// hook's server and from the watcher, and must not wait.
pub type TurnEnds = Arc<dyn Fn(TurnEndSeen) + Send + Sync>;

/// The journal a Codex run's counted turn ends and its lost daemon are said
/// through, answered: the id of the journal row that holds the event
/// (written durably with the run's delivery receipt), or why it was not
/// written. It may wait.
pub type Journal = Arc<dyn Fn(Said) -> BoxFuture<'static, anyhow::Result<i64>> + Send + Sync>;

impl Config {
    /// The area as the app runs it: the real `claude`, and the usual waits.
    /// `wanted`: the app's word that it is closing, which ends the `claude`
    /// commands that only read ([`RealClaude::closing_on`]); `None` ends none.
    pub fn real(local_dir: PathBuf, exe: PathBuf, home: PathBuf, library: Library, terminals: Arc<TerminalRegistry>, wanted: Option<&Wanted>) -> Self {
        let claude = RealClaude::new(native_dir(&local_dir).join(NEUTRAL));
        let claude = Arc::new(match wanted {
            Some(wanted) => claude.closing_on(wanted.clone()),
            None => claude,
        });
        let library = Arc::new(library);
        let reads = Arc::clone(&library);
        Self {
            local_dir,
            exe,
            home,
            files: library,
            last_push: Arc::new(move || reads.last_push()),
            library_pace: Duration::from_secs(5),
            terminals,
            client: view::real_client(Arc::clone(&claude)),
            claude,
            models: Arc::new(crate::native::models::NoModels),
            checkouts: Checkouts::new(),
            waits: Waits::default(),
            watch_pace: watch::Pace::default(),
            view_pace: view::Pace::default(),
            turn_ends: None,
            journal: None,
            api_answers: None,
            // The app's own: `codex` on its PATH and its user's home (macOS only, as the pilot).
            codex: if cfg!(target_os = "macos") { crate::native::codex::workers::Workers::of_the_app().map(|workers| Arc::new(workers) as Arc<dyn crate::native::codex::workers::Daemons>) } else { None },
            policy_roots: None,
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

/// What a task of a newly enabled project is told about git, until the user
/// says otherwise: the rule the plan proposed. A session that is told
/// nothing commits and pushes its own branch by itself.
pub const DEFAULT_GIT_RULE: &str =
    "Follow this repository's own instructions. Push only this task's own branch. Open a pull request only when this brief says so. Never merge.";

/// How many of a project's tasks may run at once: what its user can set the
/// limit to ([`Native::set_max_running`]). A project that is new here runs
/// three at a time (the table's own default).
pub const MOST_AT_ONCE: std::ops::RangeInclusive<i64> = 1..=12;

/// A limit that was not set, where it is known that nothing was written:
/// the number is not one a project can have, or the project is not enabled
/// here. Its words say which. A write that failed is not this: what became
/// of it is its error's to say, and whoever asked is not told that nothing
/// changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LimitRefused(pub String);

/// One task as its page shows it: what the area's database holds of it, and
/// its file as it is at that moment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskPage {
    pub detail: TaskDetail,
    pub file: Option<FileRead>,
    /// Why the file is not shown, when it is not.
    pub file_problem: Option<String>,
}

/// What became of a start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Started {
    /// The runner's word. Or, when the task could not be started from its
    /// file, the task list's refusal: no operation was written down then.
    pub report: Report,
    /// What became of the line for the task's log. `None` when no start
    /// was made.
    pub logged: Option<Logged>,
    /// A client in the view of the task's last session that has still not
    /// ended, in words.
    pub left_over: Option<String>,
    /// The start request it waits as, when it waits for room.
    pub request: Option<i64>,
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
    pub(crate) runner: Arc<Runner>,
    tasks: Arc<Tasks>,
    /// What tries the starts that wait for room, once the watcher looks.
    /// `None` before that.
    serving: Option<deferred::Serving>,
    /// How often the starts that wait are looked at.
    waiting_tick: Duration,
    views: Arc<Views>,
    watcher: Arc<Watcher>,
    /// Who is told of a counted turn end ([`Config::turn_ends`]).
    turn_ends: Option<TurnEnds>,
    /// The journal a Codex run's turn ends are said through ([`Config::journal`]).
    journal: Option<Journal>,
    /// `None` when the start stopped before the watcher was set to look.
    watching: Option<Watching>,
    /// `None` when the start stopped before the server listened.
    #[cfg(unix)]
    hooks: Option<tokio::sync::Mutex<HookServer>>,
    changes: broadcast::Sender<Changed>,
    last_push: PushRead,
    library_pace: Duration,
    /// The worker that passes on what nobody asked for: what the watcher
    /// finds, and a view's own end. It reads the database, so it is the
    /// area's until it has been seen to end.
    passing_on: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// The worker that settles, beside the open planner, the starts the last
    /// run of the app left unsettled whose sessions are looked for in Claude
    /// Code's list ([`Runner::reconcile_starts`]): the planner does not wait
    /// on `claude` to open (#197). It writes to the database, so it is the
    /// area's until it has been seen to end.
    reconciling: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Called by that worker before it reads whose project a view's end is,
    /// when set.
    #[cfg(test)]
    before_a_view_end_is_passed_on: Arc<std::sync::Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
}

impl Native {
    /// Start the area: see the order at the top of this file. An error says
    /// why the area is not available in this run of the app; what had been
    /// built by then has been ended. When `wanted` says the app is closing,
    /// what has been built so far is returned as it is, with nothing more
    /// started, for the closing to end.
    #[cfg(unix)]
    pub async fn bring_up(config: Config, wanted: Wanted) -> Result<Self, String> {
        let said = |failed: anyhow::Error| format!("{failed:#}");
        let dir = native_dir(&config.local_dir);
        let db = NativeDb::open(&NativeDb::file_under(&config.local_dir)).await.map_err(said)?;
        let follow_ups = FollowUps::new(db.clone()).holding_for(config.watch_pace.turn_ends_held);
        if let Some(told) = config.api_answers.clone() {
            follow_ups.api_checks().tell_with(told);
        }
        let data_dir = config.local_dir.parent().map(Path::to_path_buf).unwrap_or_else(|| config.local_dir.clone());
        let places = Places { native_dir: dir.clone(), exe: config.exe, data_dir: Some(data_dir), socket: dir.join("hook.sock") };
        let socket = places.socket.clone();
        let mut runner = Runner::new(db.clone(), Arc::clone(&config.claude), config.checkouts, follow_ups.clone(), places).with_models(config.models).with_waits(config.waits);
        if let Some(codex) = config.codex {
            runner = runner.with_codex(codex);
        }
        if let Some(roots) = config.policy_roots {
            runner = runner.with_policy_roots(roots);
        }
        let runner = Arc::new(runner);
        // Every known project's clone carries its commit hooks before anything of a task runs.
        runner.arm_all_hooks().await;
        // A review's end is said through the same journal as a Codex run's; the reviews a
        // stopped app left are taken up again (ended, watched or said).
        if let Some(journal) = config.journal.clone() {
            runner.tell_reviews_with(review_tell(journal));
        }
        runner.recover_reviews().await;
        // The views before anything else of the runner's is used: they give it the way to end a task's view.
        let views = Views::pacing(Arc::clone(&runner), config.terminals, config.client, config.view_pace);
        // A turn's end the watcher counts from a session's record is said as one the hook's
        // server counted is, and so is a run whose hold has run out.
        let told = counted_by(db.clone(), config.turn_ends.clone(), config.journal.clone(), follow_ups.api_checks().clone());
        // And what a Codex run's journal did not acknowledge is asked again at every look.
        let replay = replay_by(db.clone(), config.journal.clone(), follow_ups.api_checks().clone());
        let watcher = Arc::new(
            Watcher::new(db.clone(), config.claude, Arc::clone(&runner), follow_ups.clone(), transcript::projects_dir(&config.home))
                .with_pace(config.watch_pace)
                .telling(told)
                .replaying(replay),
        );
        let tasks = Arc::new(Tasks::new(db.clone(), config.files));
        let waiting_tick = config.watch_pace.look;
        let (last_push, library_pace) = (config.last_push, config.library_pace);
        let (turn_ends, journal) = (config.turn_ends, config.journal);
        let mut area = Self { db, follow_ups, runner, tasks, serving: None, waiting_tick, views, watcher, turn_ends, journal, watching: None,
            hooks: None,
            changes: broadcast::channel(64).0,
            last_push,
            library_pace,
            passing_on: tokio::sync::Mutex::new(None),
            reconciling: tokio::sync::Mutex::new(None),
            #[cfg(test)]
            before_a_view_end_is_passed_on: Arc::default(),
        };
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
        // What was under way when the app went: looked at again, never run again. What can be
        // settled without asking `claude` is settled now; a start whose session is looked for in
        // Claude Code's list is settled beside the open planner, on one reading of each folder's
        // list (#197): a `claude` that hangs holds no first read of the planner.
        let (_, starts) = self.runner.reconcile_at_boot().await?;
        // The word may have come meanwhile: what is left is asked again at the next start.
        if !wanted.still() {
            return Ok(());
        }
        if !starts.is_empty() {
            let (runner, changes) = (Arc::clone(&self.runner), self.changes.clone());
            let worker = tokio::spawn(async move {
                // Whose project the task is would be one more read of the database, beside its
                // closing: every project is read again instead (nobody listening is no failure).
                let told = |_task: i64| {
                    let _ = changes.send(Changed { project: None });
                };
                match runner.reconcile_starts(starts, told).await {
                    Ok(settled) => tracing::info!(target: "native", settled = settled.len(), "the starts the last run of the app left were settled"),
                    Err(failed) => tracing::warn!(target: "native", "the starts the last run of the app left could not all be settled; they are asked again at the next start: {failed:#}"),
                }
            });
            *self.reconciling.get_mut() = Some(worker);
        }
        if !wanted.still() {
            return Ok(());
        }
        // Every turn's end the hook's server counts is said to whoever the app named
        // ([`Config::turn_ends`]), once its question is answered.
        let counted = counted_by(self.db.clone(), self.turn_ends.clone(), self.journal.clone(), self.follow_ups.api_checks().clone());
        self.hooks = Some(tokio::sync::Mutex::new(HookServer::bind_with(socket, self.follow_ups.clone(), counted).await?));
        // Making the server waited: the word may have come meanwhile. Asked again, so that
        // nothing is set to look for an app that is closing.
        #[cfg(test)]
        wanted.pause();
        if !wanted.still() {
            return Ok(());
        }
        // What nobody asked for is passed on from here: what the watcher finds, a view whose
        // client ended by itself, and a push of the library that has ended (it ends after the
        // write it follows has returned, so it is looked for at a steady pace). This worker
        // reads the database, and is ended with the area, before the database is closed.
        let (mut heard, mut view_ends, changes, db) = (self.watcher.changes(), self.views.ends(), self.changes.clone(), self.db.clone());
        let last_push = Arc::clone(&self.last_push);
        let mut looks_at_the_library = tokio::time::interval(self.library_pace);
        looks_at_the_library.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        #[cfg(test)]
        let pause = Arc::clone(&self.before_a_view_end_is_passed_on);
        let passing_on = tokio::spawn(async move {
            use broadcast::error::RecvError;
            // What the library's last push came to when this worker began: said when it is another.
            let mut pushed = last_push();
            loop {
                let changed = tokio::select! {
                    _ = looks_at_the_library.tick() => {
                        let now = last_push();
                        if now == pushed {
                            continue;
                        }
                        pushed = now;
                        // The push is the whole library's: of no project in particular.
                        Changed { project: None }
                    }
                    heard = heard.recv() => match heard {
                        Ok(watch::Change::Run { project, what, .. }) => {
                            // A session seen with no process, or gone from the list, may have made
                            // room: the project's starts that wait are looked at sooner. Nothing else
                            // the watcher sees brings a look forward, so their pace holds.
                            if deferred::may_make_room(&what) {
                                if let Err(failed) = deferred::nudge(&db, &project).await {
                                    tracing::warn!("the starts that wait in a project could not be looked at sooner: {failed:#}");
                                }
                            }
                            Changed { project: Some(project) }
                        }
                        // The list as a whole, or more changes than were kept: read everything again.
                        Ok(watch::Change::List { .. }) | Err(RecvError::Lagged(_)) => Changed { project: None },
                        Err(RecvError::Closed) => break,
                    },
                    ended = view_ends.recv() => match ended {
                        Ok(task) => {
                            #[cfg(test)]
                            {
                                let pause = pause.lock().unwrap().clone();
                                if let Some(pause) = pause {
                                    pause();
                                }
                            }
                            Changed { project: project_of(&db, task).await }
                        }
                        Err(RecvError::Lagged(_)) => Changed { project: None },
                        Err(RecvError::Closed) => break,
                    },
                };
                let _ = changes.send(changed);
            }
        });
        *self.passing_on.get_mut() = Some(passing_on);
        self.watching = Some(Arc::clone(&self.watcher).run());
        // The starts that wait for room: tried once everything they could meet is up, and
        // after what the last run of the app left was put right (a claim whose launch was cut
        // short follows its operation as that was settled, and is never made again).
        let serve = Arc::new(Waiters { runner: Arc::clone(&self.runner), tasks: Arc::clone(&self.tasks), changes: self.changes.clone() });
        self.serving = Some(deferred::serve(self.db.clone(), serve, self.waiting_tick));
        Ok(())
    }

    /// The area cannot run here yet.
    #[cfg(not(unix))]
    pub async fn bring_up(config: Config, wanted: Wanted) -> Result<Self, String> {
        let _ = (config, wanted);
        Err("native tasks need a Unix system for now: a task's turn-end hook reaches the app over a Unix socket".to_string())
    }

    /// How the watcher is doing.
    pub fn health(&self) -> watch::Health {
        self.watcher.health()
    }

    /// What the last try to push the whole library to its remote came to, in
    /// this run of the app: see [`PushSeen`]. It is the library's, of any
    /// project's write and of the classic sessions' too, and says nothing
    /// about one file. `None`: no push has been tried yet, which is not
    /// "all is pushed". A try that ends is said to whoever shows the area
    /// ([`Self::changes`], for no project in particular).
    pub fn library_push(&self) -> Option<PushSeen> {
        (self.last_push)()
    }

    /// What changes, as it changes.
    pub fn changes(&self) -> broadcast::Receiver<Changed> {
        self.changes.subscribe()
    }
}

/// What can be asked of the area. Whoever asks says who it is asking for:
/// the user, or a controller under the user's grant. That word is bound by
/// whoever takes the request in (the window's commands are the user's),
/// never taken from the request itself.
impl Native {
    /// The projects that are enabled: see [`board::projects`].
    pub async fn projects(&self) -> anyhow::Result<Vec<NativeProjectView>> {
        board::projects(&self.db).await
    }

    /// A project's tasks as they stand: see [`board::board`]. `None`: the
    /// project is not enabled.
    pub async fn board(&self, project: &str) -> anyhow::Result<Option<Board>> {
        board::board(&self.db, project).await
    }

    /// One task for its page: see [`board::detail`], with the task's file as
    /// it is now ([`Tasks::read`]). `None`: there is no such task.
    pub async fn page(&self, task: i64) -> anyhow::Result<Option<TaskPage>> {
        Ok(self.page_with_text(task).await?.map(|(page, _)| page))
    }

    /// [`Self::page`], with the file's own text beside it, from the one
    /// read: for whoever may revise the task, and has to say what it saw of
    /// the file ([`Self::revise`]). No text when the file is not shown.
    pub async fn page_with_text(&self, task: i64) -> anyhow::Result<Option<(TaskPage, Option<String>)>> {
        let Some(mut detail) = board::detail(&self.db, task).await? else {
            return Ok(None);
        };
        // Where the checks of whether the API answers again stand: the area's own, in memory.
        if let Some(run) = detail.task.run.as_mut() {
            if let Some(failed) = run.failed_turn.as_mut() {
                failed.api_checks = Some(self.follow_ups.api_checks().view(run.id, &failed.at));
            }
        }
        // A file that cannot be shown does not take the rest of the page with it.
        let (file, file_problem, text) = match self.tasks.read_with_text(task).await? {
            Ok((file, text)) => (Some(file), None, Some(text)),
            Err(why) => (None, Some(why), None),
        };
        Ok(Some((TaskPage { detail, file, file_problem }, text)))
    }

    /// The report of one run of a task, as [`report::Store::read`] reads
    /// it: `REPORT.md` in the root of that run's own worktree while anything
    /// is at its place, and the copy bot-hq keeps with the run once the
    /// worktree, or the file in it, is gone. What was read says which
    /// ([`report::Text::source`]). `None`: the task has no such run. The run
    /// is named, and never taken to be "the one the task has now": an older
    /// run's report is read by naming that run.
    ///
    /// Whether the task may be shown to an agent is not asked here: whoever
    /// reads for one asks that first.
    pub async fn report(&self, task: i64, run: i64) -> anyhow::Result<Option<RunReport>> {
        use anyhow::Context;
        #[derive(sqlx::FromRow)]
        struct Row {
            name_tag: String,
            own_worktree: Option<String>,
            checkout_path: Option<String>,
            runtime: String,
            project: String,
            worktree_path: Option<String>,
        }
        let row: Option<Row> = sqlx::query_as(
            "SELECT r.name_tag, r.own_worktree, p.checkout_path, r.runtime, t.project, r.worktree_path
               FROM runs r JOIN tasks t ON t.id = r.task_id LEFT JOIN projects_native p ON p.project = t.project
              WHERE r.id = ? AND r.task_id = ?",
        )
        .bind(run)
        .bind(task)
        .fetch_optional(self.db.pool())
        .await?;
        let Some(Row { name_tag: name, own_worktree, checkout_path: checkout, runtime, project, worktree_path }) = row else {
            return Ok(None);
        };
        let store = Arc::clone(self.runner.reports());
        let of = if runtime == "codex" {
            // A Codex worker's worktree is bot-hq's own: the one it made, as it is on record. Its
            // file is read only when what is there was just proven that worktree; otherwise the
            // copy kept before is all that is read (nothing at the place is never looked at again:
            // a folder made since is no proven one).
            use crate::native::runner::CodexPlace;
            match self.runner.codex_worktree(&project, &name).await {
                CodexPlace::Proven => Some(report::Of { checkout: PathBuf::new(), name, own_worktree: worktree_path, codex: Some(project) }),
                CodexPlace::Absent => return Ok(Some(tokio::task::spawn_blocking(move || store.read_kept(run)).await.context("the read of the report did not finish")?)),
                CodexPlace::NotProven(_) => Some(report::Of { checkout: PathBuf::new(), name, own_worktree: None, codex: Some(project) }),
            }
        } else {
            // A project with no checkout on record has no worktree to name: a copy kept before is read all the same.
            checkout.map(|checkout| report::Of { checkout: PathBuf::from(checkout), name, own_worktree, codex: None })
        };
        Ok(Some(tokio::task::spawn_blocking(move || store.read(run, of.as_ref())).await.context("the read of the report did not finish")?))
    }

    /// The project a task is of. `None`: there is no such task. Nothing of
    /// the task is read for it but that: whoever acts for one project asks
    /// this before it reads or changes anything of a task.
    pub async fn whose(&self, task: i64) -> anyhow::Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT project FROM tasks WHERE id = ?").bind(task).fetch_optional(self.db.pool()).await?)
    }

    /// Replace whole sections of a task's file over the text its reviser
    /// read: see [`Tasks::revise`].
    pub async fn revise(&self, task: i64, seen_path: &str, seen: &str, change: Revision<'_>, by: Actor) -> anyhow::Result<Revised> {
        crate::native::asked::still().await?;
        let revised = self.tasks.revise(task, seen_path, seen, change, by).await;
        // Also after a refusal: the look a revision makes may have changed the task's row.
        self.changed_task(task).await;
        revised
    }

    /// Make a project known to the area: its native checkout is made, and
    /// a project that is new here gets the usual rule for git.
    pub async fn enable(&self, project: &str, user_repo: &Path) -> anyhow::Result<()> {
        crate::native::asked::still().await?;
        // The rule goes in with the project's row and at no other time. No rule is a choice its
        // user can have made since: enabling the project again, or twice at once, does not undo it.
        self.runner.register(project, user_repo, Some(DEFAULT_GIT_RULE)).await?;
        self.changed(Some(project));
        Ok(())
    }

    /// Say what a project's tasks are told about git. Nothing, when `rule`
    /// is blank.
    pub async fn set_git_rule(&self, project: &str, rule: &str) -> anyhow::Result<()> {
        crate::native::asked::still().await?;
        let rule = Some(rule.trim()).filter(|rule| !rule.is_empty());
        let done = sqlx::query("UPDATE projects_native SET git_rule = ? WHERE project = ?").bind(rule).bind(project).execute(self.db.pool()).await?;
        anyhow::ensure!(done.rows_affected() == 1, "the project `{project}` is not enabled for native tasks");
        self.changed(Some(project));
        Ok(())
    }

    /// Say how many of a project's tasks may run at once: from 1 to 12
    /// ([`MOST_AT_ONCE`]). A number outside that, and a project that is not
    /// enabled here, are refused ([`LimitRefused`]): nothing was written
    /// then. An error says only that the write failed.
    ///
    /// Lowering it stops nothing. The runner asks for the limit only when a
    /// session is to be set going, a start or a wake, and reads it then.
    pub async fn set_max_running(&self, project: &str, most: i64) -> anyhow::Result<Result<(), LimitRefused>> {
        crate::native::asked::still().await?;
        if !MOST_AT_ONCE.contains(&most) {
            let (least, largest) = (*MOST_AT_ONCE.start(), *MOST_AT_ONCE.end());
            return Ok(Err(LimitRefused(format!("a project runs {least} to {largest} tasks at a time; {most} is not taken"))));
        }
        let done = sqlx::query("UPDATE projects_native SET max_running = ? WHERE project = ?").bind(most).bind(project).execute(self.db.pool()).await?;
        if done.rows_affected() != 1 {
            return Ok(Err(LimitRefused(format!("the project `{project}` is not enabled for native tasks"))));
        }
        // A new limit may have made room for a start that waits.
        self.nudge_project(project).await;
        self.changed(Some(project));
        Ok(Ok(()))
    }

    /// Pause a project: nothing in it is started, woken or handed a message
    /// from now on, and every session of its tasks that is alive is told to
    /// stop ([`Runner::pause`]). The user's, and the Driver's for its own
    /// project. It interrupts turns and ends commands the sessions have
    /// running. The answer says, for each task with a run that goes on,
    /// what became of its session; `quiet` only when every one of them was
    /// seen with no process.
    pub async fn pause_project(&self, project: &str, by: Actor) -> anyhow::Result<ProjectPauseView> {
        self.pause_one(project, by, false).await
    }

    async fn pause_one(&self, project: &str, by: Actor, all: bool) -> anyhow::Result<ProjectPauseView> {
        crate::native::asked::still().await?;
        let paused = self.runner.pause(project, by, all).await;
        // Said whatever it came to: the pause is written before anything is stopped.
        self.changed(Some(project));
        let paused = paused?;
        Ok(ProjectPauseView {
            project: paused.project.clone(),
            quiet: paused.quiet(),
            paused_at: paused.since,
            paused_by: paused.by,
            newly: paused.newly,
            sessions: paused.sessions.into_iter().map(|one| PausedSessionView { task: one.task, number: one.number, outcome: one.outcome.to_string(), resumes: one.resumes, text: one.text }).collect(),
        })
    }

    /// Take a project's pause off and continue what it interrupted
    /// ([`Runner::resume`]): each session that was at work is woken with a
    /// message of bot-hq's own once it is seen stopped, unless somebody's
    /// own message for it does that; a session that was idle stays asleep.
    pub async fn resume_project(&self, project: &str, by: Actor) -> anyhow::Result<ProjectResumeView> {
        self.resume_one(project, by, false).await
    }

    async fn resume_one(&self, project: &str, by: Actor, all: bool) -> anyhow::Result<ProjectResumeView> {
        crate::native::asked::still().await?;
        let resumed = self.runner.resume(project, by, all).await;
        self.changed(Some(project));
        let resumed = resumed?;
        Ok(ProjectResumeView {
            project: resumed.project,
            resumed: resumed.resumed,
            why: resumed.why.map(str::to_string),
            continued: resumed.continued.into_iter().map(|one| one.number).collect(),
            kept: resumed.kept.into_iter().map(|one| KeptView { number: one.number, why: one.why }).collect(),
        })
    }

    /// Pause every enabled project, one after another: one that is not
    /// paused is paused and remembered as paused together; one that is
    /// paused already keeps its own pause (and so stays paused at "resume
    /// all"), and is paused AGAIN all the same, which stops what is still
    /// alive in it and says what it sees now. So the answer is of every
    /// enabled project, as this call saw it: "every session seen stopped"
    /// is never said over a project that was not looked at (EYES-2
    /// e09c8d73). The user's alone.
    pub async fn pause_all(&self) -> anyhow::Result<Vec<ProjectPauseView>> {
        self.pause_all_as(Actor::User).await
    }

    /// [`Self::pause_all`], for whoever has the user's powers: the user, or
    /// a controller the user gave the application to (written down as a
    /// Driver's, `driver:all`).
    pub async fn pause_all_as(&self, by: Actor) -> anyhow::Result<Vec<ProjectPauseView>> {
        anyhow::ensure!(by.users_powers(), "only you can pause every project");
        let mut all = Vec::new();
        for project in self.projects().await? {
            all.push(self.pause_one(&project.project, by, true).await?);
        }
        Ok(all)
    }

    /// Resume every project that "pause all" paused; a project that was
    /// paused by itself stays paused. The user's alone.
    pub async fn resume_all(&self) -> anyhow::Result<Vec<ProjectResumeView>> {
        self.resume_all_as(Actor::User).await
    }

    /// [`Self::resume_all`], for whoever has the user's powers.
    pub async fn resume_all_as(&self, by: Actor) -> anyhow::Result<Vec<ProjectResumeView>> {
        anyhow::ensure!(by.users_powers(), "only you can resume every project");
        let mut all = Vec::new();
        for project in self.projects().await? {
            if project.paused_by.as_deref().is_some_and(|who| who.ends_with(":all")) {
                all.push(self.resume_one(&project.project, by, true).await?);
            }
        }
        Ok(all)
    }

    /// Look at the project's task files: see [`Tasks::sync`].
    ///
    /// Said to whoever shows the project only when the look changed
    /// something: a screen that looks again on every notice would otherwise
    /// never come to rest. For the same reason nothing is said when the rows
    /// can be read neither before the look nor after it: nothing is known to
    /// have changed then, and the look's own answer says what is wrong.
    pub async fn look(&self, project: &str) -> anyhow::Result<Synced> {
        crate::native::asked::still().await?;
        let before = self.rows_of(project).await.ok();
        let found = self.tasks.sync(project).await;
        if self.rows_of(project).await.ok() != before {
            self.changed(Some(project));
        }
        found
    }

    /// Of the project's task rows, what a look can change, and so what is
    /// compared: which tasks there are, the file each is, its title, and
    /// what is wrong with it.
    async fn rows_of(&self, project: &str) -> anyhow::Result<Vec<(i64, String, String, Option<String>)>> {
        Ok(sqlx::query_as("SELECT number, file_path, title, problem FROM tasks WHERE project = ? ORDER BY number").bind(project).fetch_all(self.db.pool()).await?)
    }

    /// Make a new task: see [`Tasks::create`].
    pub async fn create(&self, project: &str, title: &str, source: Option<&str>, brief: &str, by: Actor) -> anyhow::Result<Created> {
        crate::native::asked::still().await?;
        let made = self.tasks.create(project, title, source, brief, by).await;
        // Also after a failure: the task's file may have been saved.
        self.changed(Some(project));
        made
    }

    /// Say what a task is now: see [`Tasks::set_status`].
    ///
    /// A task that this change drops has its session told to stop
    /// ([`Runner::stop_dropped`]): what became of that is said beside the
    /// mark, and a stop that failed takes nothing back of it.
    ///
    /// A task that this change marks done or dropped is finished with, and
    /// its worktrees are what somebody tidies up next: the report of each
    /// of its runs is kept as it stands now ([`Runner::keep_reports_of`]).
    /// A keeping that fails takes nothing back of the mark; it is in the
    /// log, and a removal through bot-hq asks again and waits for it.
    pub async fn mark(&self, task: i64, status: &str, by: Actor) -> anyhow::Result<Marked> {
        crate::native::asked::still().await?;
        let mut marked = self.tasks.set_status(task, status, by).await;
        if let Ok(done) = &mut marked {
            let changed = done.logged.is_some();
            if changed && done.status == "dropped" {
                done.session = match self.runner.stop_dropped(task, by).await {
                    Ok(report) => report.map(|report| report.text),
                    Err(failed) => Some(format!("its session could not be told to stop: {failed:#}")),
                };
            }
            if changed && matches!(done.status.as_str(), "done" | "dropped") {
                for (run, kept) in self.runner.keep_reports_of(task).await {
                    match kept {
                        report::Keep::Kept(_) | report::Keep::NoReport => {}
                        report::Keep::NotRead(not_one) => tracing::info!(target: "native", task, run, state = not_one.state(), "a run's report was not kept when its task was marked: it is not read as one"),
                        report::Keep::Failed(why) => tracing::warn!(target: "native", task, run, why = %why, "a run's report could not be kept when its task was marked"),
                    }
                }
                // A task that is finished with holds no place while its session is idle or asleep
                // (`Runner::others_in`): a start that waits for room is looked at now, not at its pace.
                self.nudge_task(task).await;
            }
        }
        self.changed_task(task).await;
        marked
    }

    /// Archive a done task of `project`: see [`archive::archive`]. A task of
    /// another project is answered as one that is not there. Organization
    /// only: nothing of the task's sessions, terminal, worktree or runs is
    /// touched, and the runner and the watcher go on as before.
    pub async fn archive(&self, project: &str, task: i64, by: Actor) -> anyhow::Result<ShelvedView> {
        crate::native::asked::still().await?;
        let shelved = archive::archive(&self.db, project, task, by).await?;
        if shelved.changed {
            self.changed(Some(project));
        }
        Ok(shelved)
    }

    /// Restore an archived task of `project`: see [`archive::restore`].
    pub async fn restore(&self, project: &str, task: i64, by: Actor) -> anyhow::Result<ShelvedView> {
        crate::native::asked::still().await?;
        let shelved = archive::restore(&self.db, project, task, by).await?;
        if shelved.changed {
            self.changed(Some(project));
        }
        Ok(shelved)
    }

    /// Start the task's session.
    ///
    /// The task's file is read, as it is at that moment, and the session is
    /// started with what it holds; a task that cannot be started from its
    /// file is refused here, with nothing written down. What is left of the
    /// view of the task's last session is ended by the runner just before
    /// the launch, and only by a start that launches. A start
    /// that was made is noted in the task's log. The task's status is the
    /// runner's to write, and is not written here.
    pub async fn start(&self, task: i64, by: Actor) -> anyhow::Result<Started> {
        self.start_selected(task,by,Default::default(),None).await
    }

    pub async fn start_selected(&self,task:i64,by:Actor,selection:crate::native::claude_cli::TaskSelection,expected_failure:Option<i64>)->anyhow::Result<Started> {
        self.start_when(task, by, selection, expected_failure, WhenBusy::Refuse).await
    }

    /// A start the user or a controller asks for: the planner's Start (and
    /// its Retry after checkout trust) and the task tools' `task_start`. When the
    /// project has no room for it now, it waits for room as a start request
    /// ([`WhenBusy::Wait`]), with no further word asked of anybody; every
    /// other refusal is as it was.
    pub async fn start_asked(&self, task: i64, by: Actor, selection: crate::native::claude_cli::TaskSelection, expected_failure: Option<i64>) -> anyhow::Result<Started> {
        self.start_when(task, by, selection, expected_failure, WhenBusy::Wait).await
    }

    /// [`Self::start_selected`], saying whether a start that finds no room
    /// in the project may wait for it: see [`Runner::start_when`].
    pub async fn start_when(&self,task:i64,by:Actor,selection:crate::native::claude_cli::TaskSelection,expected_failure:Option<i64>,when_busy:WhenBusy)->anyhow::Result<Started> {
        crate::native::asked::still().await?;
        let started = self.start_in_order(task, by,selection,expected_failure,when_busy).await;
        // Said last, after everything a start writes, and whatever became of it: its look at the
        // task's file may have written a problem down even when nothing was started.
        self.changed_task(task).await;
        started
    }

    /// Cancel a start request that waits for room: see [`deferred::cancel`].
    /// Only a request of `project`: whoever asks names the project it acts
    /// for, and a request of another project is not found. The Driver
    /// cancels only what it asked for. A request that was claimed is not
    /// cancelled: its launch may be under way, and nothing of it is undone.
    pub async fn cancel_start(&self, project: &str, request: i64, by: Actor) -> anyhow::Result<Cancelled> {
        crate::native::asked::still().await?;
        let cancelled = deferred::cancel(&self.db, project, request, by).await;
        self.changed(Some(project));
        cancelled
    }

    /// Look at the project's starts that wait sooner: something may have
    /// made room. A failure only delays them to their own next look.
    async fn nudge_project(&self, project: &str) {
        if let Err(failed) = deferred::nudge(&self.db, project).await {
            tracing::warn!("the starts that wait in a project could not be looked at sooner: {failed:#}");
        }
    }

    /// The same, for the task's project.
    async fn nudge_task(&self, task: i64) {
        if let Some(project) = project_of(&self.db, task).await {
            self.nudge_project(&project).await;
        }
    }

    async fn start_in_order(&self, task: i64, by: Actor, selection:crate::native::claude_cli::TaskSelection, expected_failure:Option<i64>, when_busy: WhenBusy) -> anyhow::Result<Started> {
        // What is left of the view of the task's last run is ended by the runner, and only by a
        // start that is about to launch: one that waits for room, or is refused, leaves it be.
        let brief = match self.tasks.brief_at_launch(task).await? {
            AtLaunch::Brief(brief) => brief,
            AtLaunch::Refused(code, text) => {
                let report = Report { op: None, run: None, state: State::Failed, code, text };
                return Ok(Started { report, logged: None, left_over: None, request: None });
            }
        };
        let (report, left_over) = self.runner.start_when_viewed(task, &brief, by,selection,expected_failure,when_busy).await?;
        // Only a start that was made is noted. One whose outcome is not known is not: the
        // task's status says what is known of it.
        let logged = match report.code {
            "started" => {
                // The session runs from here on: said at once, because the note can take a while.
                self.changed_task(task).await;
                // The start was made, whatever becomes of its note: the report is not lost with it.
                Some(self.tasks.log(task, by, "started").await.unwrap_or_else(|failed| Logged::NotWritten(format!("{failed:#}"))))
            }
            _ => None,
        };
        // A start that waits says which request it waits as.
        let request = if report.state == State::Waiting { deferred::open_of(self.db.pool(), task).await?.map(|(id, _)| id) } else { None };
        Ok(Started { report, logged, left_over, request })
    }

    /// Send the task's session a message: see [`Runner::follow_up_of`].
    ///
    /// `of`, here and in the four operations below: the run the request was
    /// made about, when its asker named one. It is passed on as it is, and
    /// the runner compares it with the task's run once the task is the
    /// request's own. A window passes the run it showed; `None` asks for
    /// whichever run the task has.
    pub async fn follow_up(&self, task: i64, of: Option<i64>, text: &str, by: Actor) -> anyhow::Result<(String, Report)> {
        crate::native::asked::still().await?;
        let sent = self.runner.follow_up_of(task, of, text, by).await;
        self.changed_task(task).await;
        sent
    }

    /// Send again a message whose arrival was never seen: see
    /// [`Runner::send_again`]. The user's alone.
    pub async fn send_again(&self, tag: &str, by: Actor) -> anyhow::Result<SentAgain> {
        crate::native::asked::still().await?;
        let sent = self.runner.send_again(tag, by).await;
        self.changed_message(tag).await;
        sent
    }

    /// Drop a message that still waits, or whose arrival was never seen:
    /// see [`Runner::cancel`]. The user's alone.
    pub async fn cancel(&self, tag: &str, by: Actor) -> anyhow::Result<bool> {
        crate::native::asked::still().await?;
        let dropped = self.runner.cancel(tag, by).await;
        self.changed_message(tag).await;
        dropped
    }

    /// Put the task on hold, or take it off: see [`Runner::hold`].
    pub async fn hold(&self, task: i64, on: bool, by: Actor) -> anyhow::Result<()> {
        crate::native::asked::still().await?;
        let held = self.runner.hold(task, on, by).await;
        self.changed_task(task).await;
        held
    }

    /// See [`Runner::deliver_now_of`].
    pub async fn deliver_now(&self, task: i64, of: Option<i64>, by: Actor) -> anyhow::Result<Report> {
        crate::native::asked::still().await?;
        let report = self.runner.deliver_now_of(task, of, by).await;
        self.changed_task(task).await;
        report
    }

    /// See [`Runner::stop_of`].
    pub async fn stop(&self, task: i64, of: Option<i64>, by: Actor) -> anyhow::Result<Report> {
        crate::native::asked::still().await?;
        let report = self.runner.stop_of(task, of, by).await;
        self.nudge_task(task).await;
        self.changed_task(task).await;
        report
    }

    /// See [`Runner::remove_of`].
    pub async fn remove(&self, task: i64, of: Option<i64>, by: Actor, discard: Option<&str>) -> anyhow::Result<Report> {
        crate::native::asked::still().await?;
        let report = self.runner.remove_of(task, of, by, discard).await;
        self.nudge_task(task).await;
        self.changed_task(task).await;
        report
    }

    /// See [`Runner::commit_codex`]: the run's worktree committed on its
    /// branch, screened by the project's policy as the caller resolved it.
    pub async fn commit(&self, task: i64, run: i64, message: &str, by: Actor, screens: &crate::native::checkout::Screens) -> anyhow::Result<crate::native::runner::CommitAnswer> {
        crate::native::asked::still().await?;
        let answer = self.runner.commit_codex(task, run, message, by, screens).await;
        self.changed_task(task).await;
        answer
    }

    /// See [`Runner::review_start`]; waits up to `wait_ms` for the review to end.
    pub async fn review_start(&self, project: &str, ask: crate::native::runner::ReviewAsk, wait_ms: u64, by: Actor) -> anyhow::Result<std::result::Result<serde_json::Value, (&'static str, String)>> {
        crate::native::asked::still().await?;
        let accepted = match self.runner.review_start(project, ask, by).await? {
            Ok(accepted) => accepted,
            Err(refused) => return Ok(Err(refused)),
        };
        self.runner.review_wait(accepted.review, wait_ms).await?;
        // The first page, bounded as any read is.
        let mut read = self.runner.review_read(project, accepted.review, crate::native::runner::ReviewPage::default()).await?.unwrap_or(serde_json::Value::Null);
        read["again"] = serde_json::json!(accepted.again);
        Ok(Ok(read))
    }

    /// See [`Runner::review_read`]; waits up to `wait_ms` for the review to
    /// end, once it is known to be a review of `project`.
    pub async fn review_read(&self, project: &str, review: i64, page: crate::native::runner::ReviewPage, wait_ms: u64) -> anyhow::Result<Option<serde_json::Value>> {
        if !self.runner.review_of(project, review).await? {
            return Ok(None);
        }
        self.runner.review_wait(review, wait_ms).await?;
        self.runner.review_read(project, review, page).await
    }

    /// See [`Runner::review_deliver`].
    pub async fn review_deliver(&self, project: &str, review: i64, task: i64, run: i64, by: Actor) -> anyhow::Result<std::result::Result<(String, Report), (&'static str, String)>> {
        crate::native::asked::still().await?;
        let delivered = self.runner.review_deliver(project, review, task, run, by).await?;
        self.nudge_task(task).await;
        Ok(delivered)
    }

    /// See [`Runner::release_of`].
    pub async fn release(&self, task: i64, of: Option<i64>, by: Actor) -> anyhow::Result<Report> {
        crate::native::asked::still().await?;
        let report = self.runner.release_of(task, of, by).await;
        self.nudge_task(task).await;
        self.changed_task(task).await;
        report
    }

    /// Open the task's session in a terminal: see [`Views::open`]. `of` is
    /// the run it was asked for of, passed on as it is. The user's, and a
    /// controller's under the user's grant.
    pub async fn view_open(&self, task: i64, of: Option<i64>, app: Option<tauri::AppHandle>) -> anyhow::Result<Result<Opened, Report>> {
        crate::native::asked::still().await?;
        let opened = self.views.open(task, of, app).await;
        self.changed_task(task).await;
        opened
    }

    /// Close a view of the task: see [`Views::close`]. The user's alone.
    pub async fn view_close(&self, task: i64, view: u64) -> anyhow::Result<bool> {
        let closed = self.views.close(task, view).await;
        self.changed_task(task).await;
        closed
    }

    /// Tell whoever shows the area that something of `project` may have
    /// changed (of any project, when it is not known which).
    fn changed(&self, project: Option<&str>) {
        let _ = self.changes.send(Changed { project: project.map(str::to_string) });
    }

    /// The same, for the task's project.
    async fn changed_task(&self, task: i64) {
        self.changed(project_of(&self.db, task).await.as_deref());
    }

    /// The same, for the project of the task a message is for.
    async fn changed_message(&self, tag: &str) {
        let project: Option<String> =
            sqlx::query_scalar("SELECT tasks.project FROM follow_ups JOIN runs ON runs.id = follow_ups.run_id JOIN tasks ON tasks.id = runs.task_id WHERE follow_ups.tag = ?")
                .bind(tag)
                .fetch_optional(self.db.pool())
                .await
                .ok()
                .flatten();
        self.changed(project.as_deref());
    }
}

impl Ends for Native {
    fn end(&self, deadline: Instant) -> BoxFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async move {
            self.runner.close_setups();
            let left = || deadline.saturating_duration_since(Instant::now());
            // First the starts the last run left, settled beside the open planner: written to the
            // database, so ended before it is closed, and ended at once, before anything waited
            // for. One cut short here (a change of its records is written whole or not at all)
            // stays open on record and is settled at the next start, as before.
            {
                let mut reconciling = self.reconciling.lock().await;
                if let Some(worker) = reconciling.as_mut() {
                    worker.abort();
                    let _ended = tokio::time::timeout(left(), &mut *worker).await.map_err(|_| "the starts the last run of the app left were still being settled when the time for ending was up".to_string())?;
                    *reconciling = None;
                }
            }
            // Then what tries the starts that wait: it sets the runner to work. A launch it has
            // under way is waited for; a request it has not claimed stays pending on record.
            if let Some(serving) = &self.serving {
                serving.stop(left()).await.map_err(|_| "a start that waited for room was still being tried when the time for ending was up".to_string())?;
            }
            // Then the watcher: it sets the runner to work.
            if let Some(watching) = &self.watching {
                watching.stop(left()).await.map_err(|_| "the watcher was still at work when the time for ending was up".to_string())?;
            }
            // The worker that passes changes on reads the database. It is told to end and seen
            // to have ended before the database is closed. Until it has, it stays the area's: an
            // end that is asked for again waits for it again.
            {
                let mut passing_on = self.passing_on.lock().await;
                if let Some(worker) = passing_on.as_mut() {
                    worker.abort();
                    // Ended whichever way (told to, by itself, or broken off): it is at work no more.
                    let _ended = tokio::time::timeout(left(), &mut *worker).await.map_err(|_| "the worker that passes changes on was still at work when the time for ending was up".to_string())?;
                    *passing_on = None;
                }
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

/// Who is told that a turn's end was counted on a run: whoever the app named
/// ([`Config::turn_ends`]), which is told the run's task and its newest
/// count as the area's records have them at that moment. The statement
/// that reads that count also puts it on record as said
/// (`runs.told_turn_ends`): the boundary a hold begins over
/// (`FollowUps::hold_turn_end`) moves with what is said, and a turn end
/// counted after that statement is never taken as said. The same count can
/// be said more than once: whoever is told keeps what it has by the run and
/// the count. A Codex worker's run, when the app named a journal
/// ([`Config::journal`]), is said through it instead, acknowledged
/// ([`say_codex`]). `None` when there is nobody to tell.
#[cfg(unix)]
pub(crate) fn counted_by(db: NativeDb, also: Option<TurnEnds>, journal: Option<Journal>, checks: crate::native::followups::ApiChecks) -> Option<Counted> {
    if also.is_none() && journal.is_none() {
        return None;
    }
    Some(Arc::new(move |run: i64| {
        let (db, also, journal, checks) = (db.clone(), also.clone(), journal.clone(), checks.clone());
        Box::pin(async move {
            if let Some(journal) = &journal {
                match sqlx::query_scalar::<_, String>("SELECT runtime FROM runs WHERE id = ?").bind(run).fetch_optional(db.pool()).await {
                    Ok(Some(runtime)) if runtime == "codex" => return say_codex(&db, journal, &checks, run).await,
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(run, "a counted turn end's run could not be read, and it is not said: {error:#}");
                        return;
                    }
                }
            }
            let Some(also) = also else { return };
            let said = say_count(&db, run).await;
            let (task, count, from, failed) = match said {
                Ok(Some(said)) => said,
                Ok(None) => return,
                Err(error) => {
                    tracing::warn!(run, "a counted turn end could not be put on record as said, and is not said: {error:#}");
                    return;
                }
            };
            if let Some(seen) = seen_of(&db, &checks, run, task, count, from, failed, None).await {
                also(seen);
            }
        })
    }))
}

/// What is said of a run's turn ends `from` to `count`: its task's project
/// and number, the error its last turn failed with, and the first check of
/// whether the API answers again, where the run is one to check now. `None`
/// (and a warning) when its task cannot be read.
#[cfg(unix)]
async fn seen_of(db: &NativeDb, checks: &crate::native::followups::ApiChecks, run: i64, task: i64, count: i64, from: i64, failed: Option<String>, note: Option<String>) -> Option<TurnEndSeen> {
    let named: Result<Option<(String, i64)>, _> = sqlx::query_as("SELECT project, number FROM tasks WHERE id = ?").bind(task).fetch_optional(db.pool()).await;
    let first_check = match failed.as_deref().filter(|error| crate::native::followups::PASSING_ERRORS.contains(error)) {
        None => None,
        Some(_) => sqlx::query_scalar::<_, String>(
            "SELECT r.failed_turn_at FROM runs r JOIN tasks t ON t.id = r.task_id LEFT JOIN projects_native p ON p.project = t.project
              WHERE r.id = ? AND r.ended_at IS NULL AND r.failed_turn_at IS NOT NULL AND r.attached = 0
                AND t.status = 'running' AND t.hold = 0 AND p.paused_at IS NULL
                AND EXISTS (SELECT 1 FROM follow_ups f WHERE f.run_id = r.id AND f.state = 'queued')",
        )
        .bind(run)
        .fetch_optional(db.pool())
        .await
        .ok()
        .flatten()
        .and_then(|failed_at| checks.next_at(run, &failed_at)),
    };
    match named {
        Ok(Some((project, number))) => Some(TurnEndSeen { project, task, number, run, count, from, failed, first_check, note }),
        Ok(None) => {
            tracing::warn!(run, task, "a counted turn end's task is not on record, and it is not said");
            None
        }
        Err(error) => {
            tracing::warn!(run, task, "a counted turn end's task could not be read, and it is not said: {error:#}");
            None
        }
    }
}

/// Put the run's counted turn ends on record as said, in one transaction
/// that reads what was said before: the run's task, its newest count, the
/// first turn end not said before (the newest one when all were), and the
/// error its last turn failed with. `None` when nothing is counted.
#[cfg(unix)]
async fn say_count(db: &NativeDb, run: i64) -> anyhow::Result<Option<(i64, i64, i64, Option<String>)>> {
    let mut saying = db.begin_writing().await?;
    let Some(told): Option<i64> = sqlx::query_scalar("SELECT told_turn_ends FROM runs WHERE id = ?").bind(run).fetch_optional(&mut *saying).await? else {
        return Ok(None);
    };
    let said: Option<(i64, i64, Option<String>)> = sqlx::query_as(
        "UPDATE runs SET told_turn_ends = MAX(told_turn_ends, turn_ends) WHERE id = ? AND turn_ends > 0
         RETURNING task_id, turn_ends, CASE WHEN failed_turn_at IS NOT NULL THEN COALESCE(failed_turn_error, 'unknown') END",
    )
    .bind(run)
    .fetch_optional(&mut *saying)
    .await?;
    saying.commit().await?;
    Ok(said.map(|(task, count, failed)| (task, count, (told + 1).min(count), failed)))
}

/// Say a Codex run's counted turn ends through the journal, acknowledged:
/// one transaction advances `runs.told_turn_ends` and marks every outbox row
/// of the run not said yet as said under the run's newest count (the key of
/// the event that covers it, `run-<run>-turn-<count>`); then the journal is
/// asked ([`journal_codex`]). Whatever fails is left for the next look's
/// replay ([`replay_outbox`]).
#[cfg(unix)]
async fn say_codex(db: &NativeDb, journal: &Journal, checks: &crate::native::followups::ApiChecks, run: i64) {
    let said = async {
        let mut saying = db.begin_writing().await?;
        let said: Option<(i64, i64, Option<String>)> = sqlx::query_as(
            "UPDATE runs SET told_turn_ends = MAX(told_turn_ends, turn_ends) WHERE id = ? AND turn_ends > 0
             RETURNING task_id, turn_ends, CASE WHEN failed_turn_at IS NOT NULL THEN COALESCE(failed_turn_error, 'unknown') END",
        )
        .bind(run)
        .fetch_optional(&mut *saying)
        .await?;
        if let Some((_, count, _)) = &said {
            sqlx::query("UPDATE codex_turn_outbox SET said_count = ?, said_at = ? WHERE run_id = ? AND said_count IS NULL AND count <= ?")
                .bind(count)
                .bind(crate::native::db::now())
                .bind(run)
                .bind(count)
                .execute(&mut *saying)
                .await?;
        }
        saying.commit().await?;
        anyhow::Ok(said)
    }
    .await;
    match said {
        Ok(Some((task, count, failed))) => journal_codex(db, journal, checks, run, task, count, failed).await,
        Ok(None) => {}
        Err(error) => tracing::warn!(run, "a counted Codex turn end could not be put on record as said; it is said at a later look: {error:#}"),
    }
}

/// Ask the journal for the event of key `run-<run>-turn-<key>`: it covers
/// every turn end of the run not acknowledged and said under `key` or an
/// earlier one (`from` is the lowest of their counts), so an event names
/// the turn ends an earlier failed saying left out. Only the journal's
/// answer (the id of the row that holds the event, written durably with the
/// run's delivery receipt) acknowledges those rows; an error leaves them
/// for the replay.
#[cfg(unix)]
async fn journal_codex(db: &NativeDb, journal: &Journal, checks: &crate::native::followups::ApiChecks, run: i64, task: i64, key: i64, failed: Option<String>) {
    let covered: Result<Vec<(i64, Option<String>)>, _> =
        sqlx::query_as("SELECT count, note FROM codex_turn_outbox WHERE run_id = ? AND acknowledged_at IS NULL AND said_count <= ? ORDER BY count").bind(run).bind(key).fetch_all(db.pool()).await;
    let covered = match covered {
        Ok(covered) => covered,
        Err(error) => return tracing::warn!(run, "the Codex outbox could not be read; the turn end is said at a later look: {error:#}"),
    };
    let from = covered.first().map_or(key, |(count, _)| *count).min(key);
    // What the covered turn ends' own rows say of them (a lost daemon's), each by its count: never another's.
    let notes: Vec<String> = covered.iter().filter_map(|(count, note)| note.as_ref().map(|note| format!("turn end {count}: {note}"))).collect();
    let note = (!notes.is_empty()).then(|| format!("{}; task_read shows daemon_lost while it stands", notes.join("; ")));
    let Some(seen) = seen_of(db, checks, run, task, key, from, failed, note).await else { return };
    match journal(Said::TurnEnd(seen)).await {
        Ok(journal_id) => {
            let acknowledged = sqlx::query("UPDATE codex_turn_outbox SET journal_id = ?, acknowledged_at = ? WHERE run_id = ? AND said_count <= ? AND acknowledged_at IS NULL")
                .bind(journal_id)
                .bind(crate::native::db::now())
                .bind(run)
                .bind(key)
                .execute(db.pool())
                .await;
            if let Err(error) = acknowledged {
                tracing::warn!(run, key, "a journaled Codex turn end could not be acknowledged; the replay finds it covered: {error:#}");
            }
        }
        Err(error) => tracing::warn!(run, key, "a Codex turn end could not be journaled; it is replayed at the next look: {error:#}"),
    }
}

/// What the watcher replays at each look ([`Watcher::replaying`]): the
/// Codex outbox and the losses not told ([`replay_outbox`]). `None` when
/// the app named no journal.
#[cfg(unix)]
pub(crate) fn replay_by(db: NativeDb, journal: Option<Journal>, checks: crate::native::followups::ApiChecks) -> Option<crate::native::watch::Replay> {
    let journal = journal?;
    Some(Arc::new(move || {
        let (db, journal, checks) = (db.clone(), journal.clone(), checks.clone());
        Box::pin(async move { replay_outbox(&db, &journal, &checks).await })
    }))
}

/// Replay the Codex outbox, over every run, ended ones included: the turn
/// ends of a run that has ended and were never said are said now (no hold
/// waits on it); every key said and not acknowledged is asked of the journal
/// again, oldest first (a delivery receipt that already covers it answers
/// at once, with no new row). Those of a live run not said yet stay with
/// the telling and its hold.
#[cfg(unix)]
pub(crate) async fn replay_outbox(db: &NativeDb, journal: &Journal, checks: &crate::native::followups::ApiChecks) {
    let ended: Result<Vec<i64>, _> = sqlx::query_scalar(
        "SELECT DISTINCT o.run_id FROM codex_turn_outbox o JOIN runs r ON r.id = o.run_id WHERE o.said_count IS NULL AND r.ended_at IS NOT NULL ORDER BY o.run_id",
    )
    .fetch_all(db.pool())
    .await;
    for run in ended.unwrap_or_else(|error| {
        tracing::warn!("the Codex outbox could not be read: {error:#}");
        vec![]
    }) {
        say_codex(db, journal, checks, run).await;
    }
    type Open = (i64, i64, i64, Option<String>);
    let open: Result<Vec<Open>, _> = sqlx::query_as(
        "SELECT o.run_id, r.task_id, o.said_count, CASE WHEN r.failed_turn_at IS NOT NULL THEN COALESCE(r.failed_turn_error, 'unknown') END
           FROM codex_turn_outbox o JOIN runs r ON r.id = o.run_id
          WHERE o.acknowledged_at IS NULL AND o.said_count IS NOT NULL
          GROUP BY o.run_id, o.said_count ORDER BY o.run_id, o.said_count",
    )
    .fetch_all(db.pool())
    .await;
    for (run, task, key, failed) in open.unwrap_or_else(|error| {
        tracing::warn!("the Codex outbox could not be read: {error:#}");
        vec![]
    }) {
        journal_codex(db, journal, checks, run, task, key, failed).await;
    }
    // A lost daemon is told after the turn end that counted what it ran, ended runs' too.
    // Each loss on its own row: one told never covers another, and a later loss never replaces an untold one.
    type Lost = (i64, i64, i64, String, i64, String, String);
    let lost: Result<Vec<Lost>, _> = sqlx::query_as(
        "SELECT l.id, l.run_id, r.task_id, t.project, t.number, l.lost_at, l.because
           FROM codex_run_losses l JOIN runs r ON r.id = l.run_id JOIN tasks t ON t.id = r.task_id
          WHERE l.told_at IS NULL ORDER BY l.id",
    )
    .fetch_all(db.pool())
    .await;
    for (loss, run, task, project, number, lost_at, because) in lost.unwrap_or_else(|error| {
        tracing::warn!("the lost Codex runs could not be read: {error:#}");
        vec![]
    }) {
        match journal(Said::RunLost(RunLostSeen { project, task, number, run, lost_at, because })).await {
            Ok(journal_id) => {
                let told = sqlx::query("UPDATE codex_run_losses SET journal_id = ?, told_at = ? WHERE id = ? AND told_at IS NULL")
                    .bind(journal_id)
                    .bind(crate::native::db::now())
                    .bind(loss)
                    .execute(db.pool())
                    .await;
                if let Err(error) = told {
                    tracing::warn!(run, "a journaled loss of a Codex run's daemon could not be put on record; the replay finds it covered: {error:#}");
                }
            }
            Err(error) => tracing::warn!(run, "the loss of a Codex run's daemon could not be journaled; it is replayed at the next look: {error:#}"),
        }
    }
    // A review's end that was not acknowledged is said again.
    crate::native::review::life::say_with(db, &review_tell(journal.clone())).await;
}

/// What a review's end is said through: the journal a Codex run's events are.
pub(crate) fn review_tell(journal: Journal) -> crate::native::review::life::Tell {
    Arc::new(move |seen| journal(Said::ReviewDone(seen)))
}

/// The project a task belongs to. `None` when that cannot be told: whoever
/// is told then reads every project again.
async fn project_of(db: &NativeDb, task: i64) -> Option<String> {
    sqlx::query_scalar("SELECT project FROM tasks WHERE id = ?").bind(task).fetch_optional(db.pool()).await.ok().flatten()
}

/// What tries the starts that wait for room, for [`deferred::serve`]: the
/// runner decides and launches ([`Runner::try_waiting`]), with the task's
/// brief read from its file once there is room, as a start reads it. A
/// start that was made is noted in the task's log, as a start is. Unlike
/// a start that is asked for now, nothing of a view is ended here: a client
/// left in the view of the task's last run stays as it is, and the new run
/// gets a view of its own (a launch that comes from a claim never sees a
/// view out).
struct Waiters {
    runner: Arc<Runner>,
    tasks: Arc<Tasks>,
    changes: broadcast::Sender<Changed>,
}

impl deferred::Serve for Waiters {
    fn try_one(&self, request: i64) -> BoxFuture<'_, anyhow::Result<deferred::Tried>> {
        Box::pin(async move {
            let tasks = Arc::clone(&self.tasks);
            let tried = self.runner.try_waiting(request, move |task| async move { tasks.brief_at_launch(task).await }).await?;
            if let deferred::Tried::Launched(report) = &tried {
                if report.code == "started" {
                    if let Some(op) = report.op {
                        let asked: Option<(i64, String)> = sqlx::query_as("SELECT task_id, requested_by FROM ops WHERE id = ?").bind(op).fetch_optional(self.runner.db().pool()).await?;
                        if let Some((task, by)) = asked {
                            let by = if by == "driver" { Actor::Driver } else { Actor::User };
                            // The start was made, whatever becomes of its note.
                            if let Err(failed) = self.tasks.log(task, by, "started (a start that had waited for room)").await {
                                tracing::warn!(task, "the start of a task that waited for room was not noted in its log: {failed:#}");
                            }
                        }
                    }
                }
            }
            Ok(tried)
        })
    }

    fn changed(&self, project: &str) {
        let _ = self.changes.send(Changed { project: Some(project.to_string()) });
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
    use crate::native::library::{PushKind, Seen, Writer};
    use crate::native::runner::State;
    use serde_json::{json, Value};
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    const SESSION: &str = "2db186c2-5dc1-4c3f-9a0e-0d6f3a1b7c11";
    /// The session of a second launch.
    const SECOND: &str = "56898fcb-79be-4d7b-a1b3-0aa0273a2fab";
    /// And of a third.
    const THIRD: &str = "8c1f0e7a-3b52-4d69-9e14-6a7d2c0b5f33";

    /// A stand-in client that minds neither its key for leaving nor being
    /// told to end. It writes its process id to `../pid`, and ends by itself
    /// after a quarter of a minute, so that nothing is left of it whatever
    /// becomes of a test.
    const UNMOVED: &str = "trap '' HUP; echo $$ > ../pid; echo ready; i=0; while [ $i -lt 150 ]; do sleep 0.1; i=$((i+1)); done";

    /// A stand-in for `claude`: a list (the rows the test set, and the
    /// session of every launch it took), and what each launch was given. A
    /// read of the list can be made to wait.
    #[derive(Default)]
    struct Listing {
        rows: Mutex<Vec<Value>>,
        reads: AtomicUsize,
        gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
        /// When set, a read that waits at the gate is ended at the app's
        /// closing word, as a real one is ([`crate::native::claude_cli`]).
        closing: Mutex<Option<Wanted>>,
        launched: Mutex<Vec<String>>,
    }

    impl Listing {
        /// What each session was started with.
        fn launched(&self) -> Vec<String> {
            self.launched.lock().unwrap().clone()
        }
    }

    fn never() -> CliReply {
        CliReply { ran: Ran::NotStarted, stdout: String::new(), stderr: "not in this test".into() }
    }

    impl ClaudeCli for Listing {
        /// The session starts and works: it is listed under its name, and
        /// the answer is Claude Code's for a session sent to the background.
        fn launch<'a>(&'a self, cwd: &'a Path, name: &'a str, _: &'a Path, prompt: &'a str, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                let session = {
                    let mut launched = self.launched.lock().unwrap();
                    launched.push(prompt.to_string());
                    [SESSION, SECOND, THIRD][launched.len() - 1]
                };
                self.rows.lock().unwrap().push(json!({"id": &session[..8], "sessionId": session, "name": name, "kind": "background", "pid": 4242,
                    "cwd": cwd.display().to_string(), "status": "busy", "state": "working", "startedAt": 1}));
                CliReply { ran: Ran::Finished { code: Some(0) }, stdout: format!("backgrounded · {} · {name}\n", &session[..8]), stderr: String::new() }
            })
        }

        fn resume<'a>(&'a self, _: &'a Path, _: &'a str, _: &'a str, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }

        fn agents<'a>(&'a self, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                self.reads.fetch_add(1, Ordering::SeqCst);
                let gate = self.gate.lock().unwrap().clone();
                if let Some(gate) = gate {
                    let closing = self.closing.lock().unwrap().clone();
                    let word = async move {
                        match closing {
                            Some(wanted) => wanted.no_longer().await,
                            None => std::future::pending().await,
                        }
                    };
                    tokio::select! {
                        permit = gate.acquire() => permit.unwrap().forget(),
                        () = word => return CliReply { ran: Ran::TimedOut, stdout: String::new(), stderr: crate::native::claude_cli::ENDED_AT_CLOSE.into() },
                    }
                }
                let rows = self.rows.lock().unwrap().clone();
                CliReply { ran: Ran::Finished { code: Some(0) }, stdout: Value::Array(rows).to_string(), stderr: String::new() }
            })
        }

        fn stop<'a>(&'a self, _: &'a str, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }

        /// The session is gone from the list, and Claude Code says so.
        fn remove<'a>(&'a self, short: &'a str, _: Option<&'a str>, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                self.rows.lock().unwrap().retain(|row| row["id"] != short);
                CliReply { ran: Ran::Finished { code: Some(0) }, stdout: format!("removed {short}\n"), stderr: String::new() }
            })
        }
    }

    /// A library that holds what it is given, in memory. A write lands only
    /// over what its writer saw, as the real one's does.
    #[derive(Default)]
    struct Shelf {
        files: Mutex<BTreeMap<String, String>>,
        /// Under whose name each write was made, in order.
        writers: Mutex<Vec<Writer>>,
        /// Called when a write has landed.
        on_write: Mutex<Option<Box<dyn Fn() + Send>>>,
    }

    impl Shelf {
        fn put(&self, path: &str, text: &str) {
            self.files.lock().unwrap().insert(path.to_string(), text.to_string());
        }

        fn get(&self, path: &str) -> String {
            self.files.lock().unwrap().get(path).cloned().unwrap_or_else(|| panic!("no file {path}"))
        }
    }

    impl Files for Shelf {
        fn list<'a>(&'a self, _: &'a str, dir: &'a str) -> BoxFuture<'a, anyhow::Result<Vec<String>>> {
            Box::pin(async move { Ok(self.files.lock().unwrap().keys().filter(|path| path.starts_with(&format!("{dir}/"))).cloned().collect()) })
        }

        fn read<'a>(&'a self, _: &'a str, rel: &'a str) -> BoxFuture<'a, anyhow::Result<Option<String>>> {
            Box::pin(async move { Ok(self.files.lock().unwrap().get(rel).cloned()) })
        }

        fn write<'a>(&'a self, _: &'a str, rel: &'a str, content: &'a str, seen: Seen<'a>, by: Writer) -> BoxFuture<'a, anyhow::Result<String>> {
            Box::pin(async move {
                self.writers.lock().unwrap().push(by);
                let mut files = self.files.lock().unwrap();
                let as_seen = match (seen, files.get(rel)) {
                    (Seen::Nothing, None) => true,
                    (Seen::Text(seen), Some(there)) => seen == there,
                    _ => false,
                };
                anyhow::ensure!(as_seen, "write conflict: '{rel}' is not as its writer saw it");
                files.insert(rel.to_string(), content.to_string());
                if let Some(then) = &*self.on_write.lock().unwrap() {
                    then();
                }
                Ok(format!("saved '{rel}'"))
            })
        }
    }

    fn git(cwd: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .expect("git runs");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    struct World {
        dir: tempfile::TempDir,
        list: Arc<Listing>,
        shelf: Arc<Shelf>,
        /// What a view's client runs, as a `/bin/sh` script. None: no client
        /// can be made.
        client: Option<&'static str>,
        /// What the library's last push came to.
        pushed: Arc<Mutex<Option<PushSeen>>>,
    }

    impl World {
        fn new() -> Self {
            Self { dir: tempfile::tempdir().unwrap(), list: Arc::default(), shelf: Arc::default(), client: None, pushed: Arc::default() }
        }

        /// The user's own checkout of a project that has a remote: where it is.
        fn a_repository(&self) -> PathBuf {
            let root = self.dir.path();
            std::fs::create_dir_all(root.join("seed")).unwrap();
            git(root, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
            git(&root.join("seed"), &["init", "-q", "-b", "main"]);
            std::fs::write(root.join("seed/README.md"), "one\n").unwrap();
            git(&root.join("seed"), &["add", "."]);
            git(&root.join("seed"), &["commit", "-q", "-m", "one"]);
            git(&root.join("seed"), &["remote", "add", "origin", root.join("remote.git").to_str().unwrap()]);
            git(&root.join("seed"), &["push", "-q", "origin", "main"]);
            git(root, &["clone", "-q", root.join("remote.git").to_str().unwrap(), "user"]);
            root.join("user")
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
                files: self.shelf.clone(),
                last_push: {
                    let pushed = Arc::clone(&self.pushed);
                    Arc::new(move || pushed.lock().unwrap().clone())
                },
                library_pace: Duration::from_millis(20),
                terminals: Arc::new(TerminalRegistry::new()),
                models: Arc::new(crate::native::models::NoModels),
                claude: self.list.clone(),
                checkouts: Checkouts::with_env(
                    [("PATH", std::env::var("PATH").unwrap()), ("HOME", self.dir.path().join("home").display().to_string()), ("GIT_CONFIG_GLOBAL", "/dev/null".to_string()), ("GIT_CONFIG_NOSYSTEM", "1".to_string())]
                        .into_iter()
                        .map(|(name, value)| (OsString::from(name), OsString::from(value))),
                ),
                client: {
                    let script = self.client;
                    Arc::new(move |short: &str, _account: Option<&str>| -> Result<portable_pty::CommandBuilder, String> {
                        let script = script.ok_or("no client in this test")?;
                        let mut cmd = portable_pty::CommandBuilder::new("/bin/sh");
                        cmd.args(["-c", script, "client", short]);
                        Ok(cmd)
                    })
                },
                waits: Waits { stopped: Duration::from_millis(300), listed: Duration::from_millis(300), poll: Duration::from_millis(10), settle: Duration::ZERO, placed: Duration::ZERO, settle_again: Duration::ZERO },
                watch_pace: watch::Pace { look: Duration::from_millis(5), quiet: Duration::from_millis(5), ..watch::Pace::default() },
                // No long wait for a client that does not leave.
                view_pace: view::Pace { leave: Duration::from_millis(100), end: Duration::from_millis(200), retry: Duration::from_millis(50) },
                turn_ends: None,
                journal: None,
                api_answers: None,
                codex: None,
                policy_roots: None,
            }
        }

        async fn up(&self) -> Native {
            Native::bring_up(self.config(), Wanted::told(false)).await.expect("the area starts")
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

    /// How long [`eventually`] waits for what it waits for, and the area is
    /// given to end ([`soon`]). Each returns as soon as what it waits for is
    /// done, so only a failure waits it out; a loaded machine took more than
    /// the 2 s these were (notes.md).
    const EVENTUALLY: Duration = Duration::from_secs(30);

    fn soon() -> Instant {
        Instant::now() + EVENTUALLY
    }

    async fn eventually(what: &str, holds: impl Fn() -> bool) {
        let limit = Instant::now() + EVENTUALLY;
        while !holds() {
            assert!(Instant::now() < limit, "never came about: {what}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// [`eventually`], for what has to be read to be asked.
    async fn eventually_async<F: std::future::Future<Output = bool>>(what: &str, holds: impl Fn() -> F) {
        let limit = Instant::now() + EVENTUALLY;
        while !holds().await {
            assert!(Instant::now() < limit, "never came about: {what}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    /// What a sink of counted turn ends hears, kept in order.
    fn listening() -> (Arc<Mutex<Vec<TurnEndSeen>>>, TurnEnds) {
        let heard: Arc<Mutex<Vec<TurnEndSeen>>> = Arc::default();
        let sink: TurnEnds = {
            let heard = Arc::clone(&heard);
            Arc::new(move |seen| heard.lock().unwrap().push(seen))
        };
        (heard, sink)
    }

    /// A turn's end that the hook reports is counted and said outside the
    /// area once its question is answered, and the question is answered at
    /// once: nothing holds it open. A session that keeps work of its own in
    /// flight ends a turn each time a background command reports
    /// (2026-11-24: twenty turn ends in 46 minutes). Such a turn end is
    /// counted and answered at once too, and is not said: the run is held
    /// back. When the hold has run out the run is said once, by its newest
    /// count; and the turn end that names nothing in flight is said at once,
    /// as any. A later turn end that leaves work in flight again, after one
    /// that was said, is held again, and said once its own hold has run out:
    /// a watching controller is not left without word of it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn turn_ends_that_leave_work_in_flight_are_held_back_and_said_once_the_hold_runs_out() {
        let w = World::new();
        let held = Duration::from_millis(900);
        let (heard, sink) = listening();
        let config = Config { watch_pace: watch::Pace { turn_ends_held: held, ..w.config().watch_pace }, turn_ends: Some(sink), ..w.config() };
        let area = Native::bring_up(config, Wanted::told(false)).await.expect("the area starts");
        w.a_running_task(&area).await;
        // The hook, with what Claude Code names as in flight at that turn's end.
        let hook = |in_flight: usize| {
            let socket = w.socket();
            tokio::task::spawn_blocking(move || {
                let args: Vec<String> = ["turn-end", "--socket", &socket.display().to_string(), "--run", "1"].into_iter().map(str::to_string).collect();
                let work: Vec<Value> = (0..in_flight).map(|n| json!({"id": format!("bg-{n}")})).collect();
                let input = json!({"session_id": SESSION, "stop_hook_active": false, "last_assistant_message": "Waiting for the test run.", "background_tasks": work, "session_crons": []}).to_string();
                let (mut out, began) = (Vec::new(), std::time::Instant::now());
                assert_eq!(crate::native::hook::run(&args, input.as_bytes(), &mut out), 0);
                (String::from_utf8(out).unwrap(), began.elapsed())
            })
        };
        let counts = || async { sqlx::query_scalar::<_, i64>("SELECT turn_ends FROM runs WHERE id = 1").fetch_one(area.db.pool()).await.unwrap() };
        let seen = |count: i64| TurnEndSeen { project: "pilot".into(), task: 1, number: 1, run: 1, count, from: count, failed: None, first_check: None, note: None };
        // A saying names every turn end it covers: those a hold kept back, and the newest.
        let covering = |from: i64, count: i64| TurnEndSeen { from, ..seen(count) };

        // Three turn ends with a command still running: each answered at once, counted, and not said.
        let began = std::time::Instant::now();
        for _ in 0..3 {
            let (printed, took) = hook(1).await.unwrap();
            assert_eq!(printed, "");
            assert!(took < Duration::from_secs(3), "a turn end that left work in flight was held open: {took:?}");
        }
        assert_eq!(counts().await, 3);
        if began.elapsed() < held / 2 {
            assert_eq!(*heard.lock().unwrap(), [], "a held turn end was said outside the area");
        }
        // The hold runs out: said once, by the run's newest count.
        eventually("the run is said once its hold has run out", || !heard.lock().unwrap().is_empty()).await;
        assert!(began.elapsed() >= held, "it was said after {:?}, before its hold of {held:?} had run out", began.elapsed());
        assert_eq!(*heard.lock().unwrap(), [covering(1, 3)]);

        // Its work is done: this turn end names nothing in flight, is answered at once, and is said, as any.
        let (printed, took) = hook(0).await.unwrap();
        assert_eq!(printed, "");
        assert!(took < Duration::from_secs(3), "a turn end with nothing in flight was held open: {took:?}");
        eventually("the fourth is said", || heard.lock().unwrap().contains(&seen(4))).await;
        assert_eq!(counts().await, 4);
        // A count may be said more than once; no other count was.
        let mut said = heard.lock().unwrap().clone();
        said.dedup();
        assert_eq!(said, [covering(1, 3), seen(4)]);

        // A new command runs in the background, and nothing more happens in the session: the
        // turn end that leaves it in flight is held, and said once its own hold has run out.
        let began = std::time::Instant::now();
        let (printed, took) = hook(1).await.unwrap();
        assert_eq!(printed, "");
        assert!(took < Duration::from_secs(3), "a turn end that left work in flight was held open: {took:?}");
        assert_eq!(counts().await, 5);
        if began.elapsed() < held / 2 {
            assert!(!heard.lock().unwrap().contains(&seen(5)), "a held turn end was said outside the area");
        }
        eventually("the fifth is said once its own hold has run out", || heard.lock().unwrap().contains(&seen(5))).await;
        assert!(began.elapsed() >= held, "it was said after {:?}, before its hold of {held:?} had run out", began.elapsed());
        let mut said = heard.lock().unwrap().clone();
        said.dedup();
        assert_eq!(said, [covering(1, 3), seen(4), seen(5)]);
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// #197: the planner answers its first read while `claude` hangs and
    /// three starts the last run of the app left wait for its list; the
    /// starts are settled beside it once the list answers, and the area's
    /// end then ends with nothing left at work.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_planner_opens_while_the_list_hangs_and_its_unsettled_starts_settle_beside_it() {
        let w = World::new();
        let area = w.up().await;
        let pool = area.db.pool();
        sqlx::query("INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES ('pilot', '/x/user/pilot', '/x/native/pilot', 'git@example.invalid:pilot.git', 'then')").execute(pool).await.unwrap();
        let sessions = [SESSION, SECOND, THIRD];
        for n in 1..=3_i64 {
            sqlx::query("INSERT INTO tasks (id, project, number, file_path, title, status, created_at, updated_at) VALUES (?, 'pilot', ?, ?, 'A', 'agreed', 'then', 'then')")
                .bind(n).bind(n).bind(format!("tasks/{n:03}-a.md")).execute(pool).await.unwrap();
            sqlx::query("INSERT INTO runs (id, task_id, name_tag, launch_settings_path, started_at) VALUES (?, ?, ?, '/x/settings.json', 'then')")
                .bind(n).bind(n).bind(format!("bhq-pilot-t{n}-r1-boot")).execute(pool).await.unwrap();
            sqlx::query("INSERT INTO ops (task_id, run_id, kind, requested_by, state, started_at) VALUES (?, ?, 'start', 'user', 'running', 'then')").bind(n).bind(n).execute(pool).await.unwrap();
        }
        assert_eq!(area.end(soon()).await, Ok(vec![]));

        // `claude agents` does not answer: the planner opens and answers all the same.
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.list.gate.lock().unwrap() = Some(Arc::clone(&gate));
        let began = std::time::Instant::now();
        let area = tokio::time::timeout(Duration::from_secs(5), w.up()).await.expect("the planner opened while `claude` hung");
        assert_eq!(area.projects().await.unwrap().len(), 1);
        assert!(began.elapsed() < Duration::from_secs(2), "the planner took {:?} to open and answer", began.elapsed());
        let open = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ops WHERE kind = 'start' AND state = 'running'").fetch_one(area.db.pool()).await.unwrap()
        };
        assert_eq!(open().await, 3, "a start was settled without the list");

        // The list answers, and shows each start's session: each is settled, as the run's.
        *w.list.rows.lock().unwrap() = sessions
            .iter()
            .zip(1..=3)
            .map(|(session, n)| json!({"id": &session[..8], "sessionId": session, "name": format!("bhq-pilot-t{n}-r1-boot"), "kind": "background", "pid": 4242,
                "cwd": format!("/x/native/pilot/.claude/worktrees/t{n}"), "status": "busy", "state": "working", "startedAt": 1}))
            .collect();
        gate.add_permits(1000);
        eventually_async("the starts are settled", || async { open().await == 0 }).await;
        let found: Vec<Option<String>> = sqlx::query_scalar("SELECT claude_session_id FROM runs ORDER BY id").fetch_all(area.db.pool()).await.unwrap();
        assert_eq!(found, sessions.map(|session| Some(session.to_string())));
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// A hold lives in memory: an app that ends while a run's turn end is
    /// held has nothing left that would say it. When the app is back, the
    /// run's next turn end that leaves work in flight begins a hold all the
    /// same, and is said once that hold has run out: a watching controller is
    /// not left without word of a session whose work then hangs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_hold_lost_to_a_restart_leaves_the_next_turn_end_held_and_said() {
        let w = World::new();
        let (heard, sink) = listening();
        let config = |held: Duration| Config { watch_pace: watch::Pace { turn_ends_held: held, ..w.config().watch_pace }, turn_ends: Some(sink.clone()), ..w.config() };
        let hook = |in_flight: usize| {
            let socket = w.socket();
            tokio::task::spawn_blocking(move || {
                let args: Vec<String> = ["turn-end", "--socket", &socket.display().to_string(), "--run", "1"].into_iter().map(str::to_string).collect();
                let work: Vec<Value> = (0..in_flight).map(|n| json!({"id": format!("bg-{n}")})).collect();
                let input = json!({"session_id": SESSION, "stop_hook_active": false, "last_assistant_message": "Waiting for the build.", "background_tasks": work, "session_crons": []}).to_string();
                let mut out = Vec::new();
                assert_eq!(crate::native::hook::run(&args, input.as_bytes(), &mut out), 0);
                String::from_utf8(out).unwrap()
            })
        };
        let seen = |from: i64, count: i64| TurnEndSeen { project: "pilot".into(), task: 1, number: 1, run: 1, count, from, failed: None, first_check: None, note: None };

        // Turn end 1 leaves a build in flight: held, for longer than this app lives.
        let area = Native::bring_up(config(Duration::from_secs(60)), Wanted::told(false)).await.expect("the area starts");
        w.a_running_task(&area).await;
        assert_eq!(hook(1).await.unwrap(), "");
        assert_eq!(area.end(soon()).await, Ok(vec![]));
        assert_eq!(*heard.lock().unwrap(), [], "a held turn end was said");

        // The app is back. The session ends another turn with work in flight, and nothing more.
        let held = Duration::from_millis(900);
        let area = Native::bring_up(config(held), Wanted::told(false)).await.expect("the area starts again");
        let began = std::time::Instant::now();
        assert_eq!(hook(1).await.unwrap(), "");
        eventually("the run is said once its new hold has run out", || heard.lock().unwrap().contains(&seen(1, 2))).await;
        assert!(began.elapsed() >= held, "it was said after {:?}, before its hold of {held:?} had run out", began.elapsed());
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// A turn's end that no hook reported (the app was not running when the
    /// session ended its turn) is not lost to whoever is told of counted turn
    /// ends: the watcher counts it from the session's own record and says it,
    /// as the hook's server says one it counted.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_turn_end_no_hook_reported_is_counted_from_the_record_and_said_outside_the_area() {
        use crate::native::transcript::recorded::{prompt_row, turn_end_row};
        use std::io::Write;
        let w = World::new();
        let (heard, sink) = listening();
        let config = Config { turn_ends: Some(sink), ..w.config() };
        let area = Native::bring_up(config, Wanted::told(false)).await.expect("the area starts");
        w.a_running_task(&area).await;
        let from_now = |secs: i64| (chrono::Utc::now() + chrono::Duration::seconds(secs)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        sqlx::query("UPDATE runs SET recovered_to = ? WHERE id = 1").bind(from_now(-3600)).execute(area.db.pool()).await.unwrap();
        // The session's record, where Claude Code keeps it under the user's home.
        let record = w.dir.path().join("home/.claude/projects/-x-native-pilot--claude-worktrees-t1").join(format!("{SESSION}.jsonl"));
        std::fs::create_dir_all(record.parent().unwrap()).unwrap();
        let writes = |rows: &[String]| {
            let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&record).unwrap();
            for row in rows {
                writeln!(file, "{row}").unwrap();
            }
        };
        let counts = || async { sqlx::query_scalar::<_, i64>("SELECT turn_ends FROM runs WHERE id = 1").fetch_one(area.db.pool()).await.unwrap() };
        let seen = |count: i64| TurnEndSeen { project: "pilot".into(), task: 1, number: 1, run: 1, count, from: count, failed: None, first_check: None, note: None };

        // A turn ended ten minutes ago, and no hook reported it.
        writes(&[prompt_row(SESSION, &from_now(-1200), "Fix the export button."), turn_end_row(SESSION, &from_now(-600))]);
        eventually_async("the turn end is counted from the record", || async { counts().await == 1 }).await;
        eventually("the turn end is said", || heard.lock().unwrap().contains(&seen(1))).await;

        // Another turn ends with no hook: counted and said in its turn.
        writes(&[prompt_row(SESSION, &from_now(-300), "And the import button."), turn_end_row(SESSION, &from_now(-1))]);
        eventually_async("the second is counted from the record", || async { counts().await == 2 }).await;
        eventually("the second is said", || heard.lock().unwrap().contains(&seen(2))).await;
        let mut said = heard.lock().unwrap().clone();
        said.dedup();
        assert_eq!(said, [seen(1), seen(2)]);
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// Who is told of a counted turn end outside the area is told what the
    /// area's records hold of the run then: its task by both numbers, its
    /// count, and the API error on record for its last turn. A run with no
    /// turn end, and a run there is not, are said to nobody; with nobody to
    /// tell there is nothing to call.
    #[tokio::test]
    async fn a_counted_turn_end_is_said_outside_the_area_as_the_records_have_it() {
        let w = World::new();
        let area = w.up().await;
        w.a_running_task(&area).await;
        assert!(counted_by(area.db.clone(), None, None, area.follow_ups.api_checks().clone()).is_none());
        let (also, sink) = listening();
        let counted = counted_by(area.db.clone(), Some(sink), None, area.follow_ups.api_checks().clone()).expect("somebody is told");
        counted(1).await;
        counted(7).await;
        assert_eq!(*also.lock().unwrap(), [], "a run with no turn end, or no run at all, was said");
        sqlx::query("UPDATE tasks SET number = 11 WHERE id = 1").execute(area.db.pool()).await.unwrap();
        sqlx::query("UPDATE runs SET turn_ends = 4 WHERE id = 1").execute(area.db.pool()).await.unwrap();
        counted(1).await;
        sqlx::query("UPDATE runs SET turn_ends = 5, failed_turn_at = '2026-11-24T12:02:27.164Z', failed_turn_error = 'server_error' WHERE id = 1").execute(area.db.pool()).await.unwrap();
        counted(1).await;
        // With a message waiting, the first check of whether the API answers again is named; on hold, it is not.
        sqlx::query("INSERT INTO follow_ups (run_id, tag, text, from_actor, state, created_at) VALUES (1, 'm-1', 'go on', 'user', 'queued', 't')").execute(area.db.pool()).await.unwrap();
        // A failure while this app runs (one from before it began has its check times passed over).
        let failed = chrono::Utc::now();
        sqlx::query("UPDATE runs SET turn_ends = 6, failed_turn_at = ? WHERE id = 1").bind(failed.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)).execute(area.db.pool()).await.unwrap();
        counted(1).await;
        let first = (failed + chrono::Duration::seconds(60)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        sqlx::query("UPDATE tasks SET hold = 1 WHERE id = 1").execute(area.db.pool()).await.unwrap();
        sqlx::query("UPDATE runs SET turn_ends = 7 WHERE id = 1").execute(area.db.pool()).await.unwrap();
        counted(1).await;
        let seen = |count: i64, failed: Option<&str>, first_check: Option<&str>| TurnEndSeen {
            project: "pilot".into(),
            task: 1,
            number: 11,
            run: 1,
            count,
            from: count,
            failed: failed.map(str::to_string),
            first_check: first_check.map(str::to_string),
            note: None,
        };
        assert_eq!(
            *also.lock().unwrap(),
            [TurnEndSeen { from: 1, ..seen(4, None, None) }, seen(5, Some("server_error"), None), seen(6, Some("server_error"), Some(first.as_str())), seen(7, Some("server_error"), None)]
        );
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// EYES-2 e09c8d73. "Pause all" answers for every enabled project, as it
    /// sees each now: a project that was paused by itself, with a session
    /// that could not be stopped then, is looked at again and is in the
    /// answer as not quiet, so that nothing says every session is stopped
    /// over a project nobody looked at. It keeps its own pause: "resume all"
    /// resumes what was paused together, and leaves it paused.
    #[tokio::test]
    async fn pause_all_looks_again_at_a_project_that_is_paused_already_and_leaves_its_own_pause() {
        let w = World::new();
        let area = w.up().await;
        w.a_running_task(&area).await;
        sqlx::query("INSERT INTO projects_native (project, user_repo, checkout_path, remote_url, created_at) VALUES ('other', '/x/user/other', '/x/native/other', 'git@example.invalid:other.git', 'then')").execute(area.db.pool()).await.unwrap();
        let pauses = || async { sqlx::query_as::<_, (String, bool, Option<String>)>("SELECT project, paused_at IS NOT NULL, paused_by FROM projects_native ORDER BY project").fetch_all(area.db.pool()).await.unwrap() };
        // pilot is paused by itself; this world's `claude` cannot stop a session, so its one session stays alive.
        let own = area.pause_project("pilot", Actor::User).await.unwrap();
        assert!(own.newly && !own.quiet && own.sessions.len() == 1, "{own:?}");
        assert_eq!(pauses().await, [("other".to_string(), false, None), ("pilot".to_string(), true, Some("user".to_string()))]);

        let all = area.pause_all().await.unwrap();
        let said: Vec<(&str, bool, bool, usize)> = all.iter().map(|one| (one.project.as_str(), one.newly, one.quiet, one.sessions.len())).collect();
        assert_eq!(said, [("other", true, true, 0), ("pilot", false, false, 1)], "{all:?}");
        assert!(!all.iter().all(|one| one.quiet), "every session was said to be stopped over a project that was not looked at");
        assert_eq!(all[1].sessions[0].outcome, "not_stopped", "{all:?}");
        // pilot keeps its own pause; other is paused together.
        assert_eq!(pauses().await, [("other".to_string(), true, Some("user:all".to_string())), ("pilot".to_string(), true, Some("user".to_string()))]);

        let resumed = area.resume_all().await.unwrap();
        assert_eq!(resumed.iter().map(|one| (one.project.as_str(), one.resumed)).collect::<Vec<_>>(), [("other", true)]);
        assert_eq!(pauses().await, [("other".to_string(), false, None), ("pilot".to_string(), true, Some("user".to_string()))]);
        assert!(area.resume_project("pilot", Actor::User).await.unwrap().resumed);
        assert_eq!(area.end(soon()).await, Ok(vec![]));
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
        let refused = area.view_open(1, None, None).await.err().expect("a view was opened after the area's end");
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
        let refused = Native::bring_up(w.config(), Wanted::told(false)).await.err().expect("an area was started without a database");
        assert!(refused.contains("native.db"), "{refused}");
        assert!(!w.socket().exists());
    }

    /// A start that fails part way ends what it had built: the server whose
    /// socket cannot be made leaves no database open behind it.
    #[tokio::test]
    async fn a_start_that_fails_part_way_ends_what_it_had_built() {
        let w = World::new();
        std::fs::create_dir_all(w.socket()).unwrap();
        let refused = Native::bring_up(w.config(), Wanted::told(false)).await.err().expect("an area was started although its server could not listen");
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

        let area = Native::bring_up(w.config(), Wanted::told(true)).await.expect("what was built is handed over, not thrown away");
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(!w.socket().exists(), "a server was set to listen while the app was closing");
        assert_eq!((w.list.reads.load(Ordering::SeqCst), area.health().looked_at), (reads, None), "a watcher was set to look while the app was closing");
        assert_eq!(w.the_start(&area).await, "running", "the start took its time over what the last run left, while the app was closing");
        assert!(!area.db.pool().is_closed());
        assert_eq!(area.end(soon()).await, Ok(vec![]));
        assert!(area.db.pool().is_closed());
    }

    /// A start whose session is looked for in Claude Code's list is looked
    /// for beside the open planner (#197): when the word comes while the list
    /// is read, the area ends without waiting for the list, and the start is
    /// left unsettled (running, or not known), to be looked for at the app's
    /// next start.
    #[tokio::test]
    async fn a_start_that_hears_the_app_closing_while_the_list_is_read_leaves_it_for_the_next_start() {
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
        *w.list.closing.lock().unwrap() = Some(wanted.clone());
        let area = Native::bring_up(w.config(), wanted).await.expect("the planner opened while the list hung");
        eventually("the start is looked for in the list", || w.list.reads.load(Ordering::SeqCst) > reads).await;
        word.send_replace(true);
        assert_eq!(tokio::time::timeout(Duration::from_secs(5), area.end(soon())).await, Ok(Ok(vec![])), "the area's end waited for the list");
        drop(area);
        // At the next start the list hangs again, and nobody says the word.
        *w.list.closing.lock().unwrap() = None;
        let again = Arc::new(tokio::sync::Semaphore::new(0));
        *w.list.gate.lock().unwrap() = Some(Arc::clone(&again));
        let area = w.up().await;
        let open: String = sqlx::query_scalar("SELECT state FROM ops WHERE run_id = 2 AND kind = 'start'").fetch_one(area.db.pool()).await.unwrap();
        assert!(["running", "unknown"].contains(&open.as_str()), "the start was settled without the list: {open}");
        again.add_permits(1000);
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
        let area = Native::bring_up(w.config(), wanted).await.expect("what was built is handed over, not thrown away");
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
        handle.begin(move |wanted| Native::bring_up(config, wanted));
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

    const A_TASK: &str = "---\ntask: 1\ntitle: Fix the export button\n---\n\n## Brief\n\nMake it download a CSV.\n";

    impl World {
        /// An area with the project `pilot` enabled, and task 1 of it as its
        /// file under `tasks/` makes it: an idea.
        async fn with_a_task(&self) -> (Native, i64) {
            let user = self.a_repository();
            let area = self.up().await;
            area.enable("pilot", &user).await.unwrap();
            self.shelf.put("tasks/001-export.md", A_TASK);
            assert_eq!(area.look("pilot").await.unwrap(), Synced { problems: vec![], complete: true });
            let task = sqlx::query_scalar("SELECT id FROM tasks WHERE project = 'pilot' AND number = 1").fetch_one(area.db.pool()).await.unwrap();
            (area, task)
        }
    }

    async fn status(area: &Native, task: i64) -> (String, Option<String>) {
        sqlx::query_as("SELECT status, status_by FROM tasks WHERE id = ?").bind(task).fetch_one(area.db.pool()).await.unwrap()
    }

    /// Every change the area has said so far.
    fn said(changes: &mut broadcast::Receiver<Changed>) -> Vec<Changed> {
        std::iter::from_fn(|| changes.try_recv().ok()).collect()
    }

    /// A task is started from its file as it is at that moment, by whoever
    /// asks, and with the project's rule for git. The start is noted in the
    /// task's log; the status is the runner's own to write. A task that is
    /// running is not started twice, and nothing more is noted.
    #[tokio::test]
    async fn a_task_is_started_from_its_file_and_the_start_is_noted_in_it() {
        let w = World::new();
        let (area, task) = w.with_a_task().await;
        let mut changes = area.changes();

        // Not agreed yet: the runner's own refusal, and nothing is noted.
        let refused = area.start(task, Actor::User).await.unwrap();
        assert_eq!((refused.report.state, refused.report.code, &refused.logged), (State::Failed, "not_agreed", &None));
        let pilot = Changed { project: Some("pilot".into()) };
        assert_eq!(said(&mut changes), [pilot.clone()], "a start that was refused says once that something may have changed");
        assert_eq!(area.mark(task, "agreed", Actor::User).await.unwrap().status, "agreed");
        assert_eq!(said(&mut changes), [pilot.clone()], "nobody was told that the task was marked");

        // The file is changed after the last look: the start reads it now.
        let edited = w.shelf.get("tasks/001-export.md").replace("download a CSV", "download a CSV, with a header row");
        w.shelf.put("tasks/001-export.md", &edited);
        let started = area.start(task, Actor::Driver).await.unwrap();
        assert_eq!((started.report.state, started.report.code, &started.left_over), (State::Succeeded, "started", &None), "{started:?}");
        assert!(matches!(started.logged, Some(Logged::Written(_))), "{started:?}");
        assert_eq!(w.list.launched(), [format!("Task 1: Fix the export button\n\nMake it download a CSV, with a header row.\n\nGit rule for this project: {DEFAULT_GIT_RULE}")]);
        let noted = w.shelf.get("tasks/001-export.md");
        assert!(noted.contains(" · you · agreed\n") && noted.ends_with(" · driver · started\n") && noted.starts_with(edited.trim_end()), "{noted}");
        assert_eq!(status(&area, task).await, ("running".to_string(), Some("driver".to_string())));
        assert!(said(&mut changes).contains(&pilot), "nobody was told that the task was started");

        // It runs: a second start is the runner's to refuse, and is not noted.
        let again = area.start(task, Actor::User).await.unwrap();
        assert_eq!((again.report.code, &again.logged), ("already_started", &None));
        assert_eq!((w.shelf.get("tasks/001-export.md"), w.list.launched().len()), (noted, 1));
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// A task that cannot be started from its file is refused before the
    /// runner is asked: nothing is written down as an operation, and
    /// nothing is started.
    #[tokio::test]
    async fn a_task_that_cannot_be_started_from_its_file_is_not_started() {
        let w = World::new();
        let (area, task) = w.with_a_task().await;
        area.mark(task, "agreed", Actor::User).await.unwrap();
        let ops = || async { sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ops").fetch_one(area.db.pool()).await.unwrap() };
        let before = ops().await;

        // Nothing under its brief.
        w.shelf.put("tasks/001-export.md", "---\ntask: 1\ntitle: Fix the export button\n---\n\n## Brief\n");
        let refused = area.start(task, Actor::User).await.unwrap();
        assert_eq!((refused.report.op, refused.report.state, refused.report.code, &refused.logged), (None, State::Failed, "no_brief", &None), "{refused:?}");

        // A second file carries its number.
        w.shelf.put("tasks/001-export.md", A_TASK);
        w.shelf.put("tasks/001-copy.md", A_TASK);
        let refused = area.start(task, Actor::User).await.unwrap();
        assert_eq!((refused.report.op, refused.report.code), (None, "task_problem"), "{refused:?}");
        assert!(refused.report.text.contains("two files carry task 1"), "{}", refused.report.text);
        assert_eq!((ops().await, w.list.launched().len(), status(&area, task).await.0.as_str()), (before, 0, "agreed"));
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// What a refused mark must leave as it was: the task's row, its file
    /// (and so its log), and every run of it.
    async fn record_of(area: &Native, w: &World, task: i64) -> ((String, Option<String>, Option<String>, String), String, Vec<(i64, String, Option<String>, Option<String>)>) {
        let row = sqlx::query_as("SELECT status, status_by, status_at, updated_at FROM tasks WHERE id = ?").bind(task).fetch_one(area.db.pool()).await.unwrap();
        let runs = sqlx::query_as("SELECT id, name_tag, claude_session_id, ended_at FROM runs WHERE task_id = ? ORDER BY id").bind(task).fetch_all(area.db.pool()).await.unwrap();
        (row, w.shelf.get("tasks/001-export.md"), runs)
    }

    /// No task goes back to an idea while a run of it has not ended: not by
    /// the user's button, not by the Driver, and not whatever its session
    /// was last seen doing, or when it was never seen at all. The refusal
    /// changes nothing: not the status, not who said it or when, not the
    /// log, not the run. Every other status is said as before, and once
    /// the run has ended the task goes back to an idea as it always did.
    #[tokio::test]
    async fn a_task_does_not_go_back_to_an_idea_while_a_run_of_it_has_not_ended() {
        let w = World::new();
        let (area, task) = w.with_a_task().await;
        area.mark(task, "agreed", Actor::User).await.unwrap();
        let started = area.start(task, Actor::User).await.unwrap();
        assert_eq!(started.report.code, "started", "{started:?}");
        let run = started.report.run.unwrap();
        // What the session is seen doing is set by hand from here on.
        area.watching.as_ref().unwrap().stop(Duration::from_secs(2)).await.expect("the watcher stops");
        let pool = area.db.pool();

        let mut seen: Vec<(&str, Option<&str>)> = ["working", "idle", "waiting", "no_process", "gone", "unknown"].into_iter().map(|sight| (sight, Some(SESSION))).collect();
        // A start whose session was never seen to arrive: its run keeps its place all the same.
        seen.push(("unknown", None));
        for (sight, session) in seen {
            sqlx::query("UPDATE runs SET sight = ?, claude_session_id = ? WHERE id = ?").bind(sight).bind(session).bind(run).execute(pool).await.unwrap();
            for by in [Actor::User, Actor::Driver] {
                let before = record_of(&area, &w, task).await;
                let refused = area.mark(task, "idea", by).await.expect_err("a task with a run that has not ended went back to an idea");
                let words = format!("{refused:#}");
                assert!(words.contains("not put back to an idea") && words.contains("bhq-pilot-t1-r1-") && words.contains("nothing was changed"), "{words}");
                assert_eq!(record_of(&area, &w, task).await, before, "a refused mark changed something ({sight}, session {session:?})");
            }
        }

        // Every other status is said as before, and touches no run.
        let runs = record_of(&area, &w, task).await.2;
        for status in ["done", "dropped", "agreed"] {
            assert_eq!(area.mark(task, status, Actor::User).await.unwrap().status, status);
            assert_eq!(record_of(&area, &w, task).await.2, runs);
        }
        assert!(area.mark(task, "idea", Actor::Driver).await.is_err(), "an agreed task with a run that has not ended went back to an idea");

        // Once the run has ended, back to an idea as before: said, and noted in the log.
        sqlx::query("UPDATE runs SET ended_at = 'then' WHERE id = ?").bind(run).execute(pool).await.unwrap();
        let marked = area.mark(task, "idea", Actor::Driver).await.unwrap();
        assert!(marked.status == "idea" && matches!(marked.logged, Some(Logged::Written(_))), "{marked:?}");
        assert!(w.shelf.get("tasks/001-export.md").ends_with(" · driver · back to an idea\n"));
        assert_eq!(status(&area, task).await, ("idea".to_string(), Some("driver".to_string())));
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// A task that is an idea already while a run of it has not ended (it
    /// was put back before the rule): marking it an idea changes nothing, it
    /// is not started a second time, and it is put right by marking it
    /// agreed, done or dropped, which leaves its run as it was. Its run is
    /// neither stopped nor ended, and its log is not rewritten.
    #[tokio::test]
    async fn a_task_that_is_an_idea_with_a_run_that_has_not_ended_is_put_right_by_an_ordinary_mark() {
        let w = World::new();
        let (area, task) = w.with_a_task().await;
        area.watching.as_ref().unwrap().stop(Duration::from_secs(2)).await.expect("the watcher stops");
        let pool = area.db.pool();
        sqlx::query("INSERT INTO runs (task_id, name_tag, claude_session_id, short_id, sight, started_at) VALUES (?, 'bhq-pilot-t1-r1-0a0a', ?, ?, 'idle', 'then')")
            .bind(task)
            .bind(SESSION)
            .bind(&SESSION[..8])
            .execute(pool)
            .await
            .unwrap();
        let run_count = || async { sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM runs").fetch_one(area.db.pool()).await.unwrap() };
        let before = record_of(&area, &w, task).await;
        assert_eq!(before.0 .0, "idea");

        // Said again: nothing is written.
        assert_eq!(area.mark(task, "idea", Actor::User).await.unwrap(), Marked { status: "idea".into(), logged: None, unarchived: false, session: None });
        assert_eq!(record_of(&area, &w, task).await, before);
        // Not started from here: not a second run, not a second session.
        let refused = area.start(task, Actor::User).await.unwrap();
        assert_eq!((refused.report.code, refused.report.run), ("not_agreed", None), "{refused:?}");
        assert_eq!((run_count().await, w.list.launched().len()), (1, 0));
        assert_eq!(record_of(&area, &w, task).await.2, before.2);

        // Put right by an ordinary mark; the run is the task's still, and no second start is made.
        let agreed = area.mark(task, "agreed", Actor::User).await.unwrap();
        assert!(agreed.status == "agreed" && matches!(agreed.logged, Some(Logged::Written(_))), "{agreed:?}");
        let again = area.start(task, Actor::User).await.unwrap();
        assert_eq!(again.report.code, "already_started", "{again:?}");
        assert_eq!((run_count().await, w.list.launched().len()), (1, 0));
        assert_eq!(record_of(&area, &w, task).await.2, before.2, "the run was touched");
        // The log keeps what it had, with the new line after it.
        let log = w.shelf.get("tasks/001-export.md");
        assert!(log.starts_with(before.1.trim_end()) && log.ends_with(" · you · agreed\n"), "{log}");
        // And it does not go back.
        assert!(area.mark(task, "idea", Actor::User).await.is_err());
        assert_eq!(status(&area, task).await.0, "agreed");
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// Whoever asks is passed on with the asking: what is the user's alone
    /// is refused for the Driver, by the runner. And whoever shows the
    /// project is told that something may have changed: once for each thing
    /// that was asked, whatever became of it. With the watcher stopped, so
    /// that every notice here is the area's own.
    #[tokio::test]
    async fn what_is_asked_of_a_task_is_asked_in_the_askers_name() {
        let w = World::new();
        let (area, task) = w.with_a_task().await;
        area.mark(task, "agreed", Actor::User).await.unwrap();
        assert_eq!(area.start(task, Actor::User).await.unwrap().report.code, "started");
        area.watching.as_ref().unwrap().stop(Duration::from_secs(2)).await.expect("the watcher stops");
        let pilot = Changed { project: Some("pilot".into()) };
        let mut changes = area.changes();

        assert!(area.hold(task, true, Actor::Driver).await.is_err(), "the Driver put a task on hold");
        assert_eq!(said(&mut changes), [pilot.clone()], "nobody was told of the hold that was refused");
        area.hold(task, true, Actor::User).await.unwrap();
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT hold FROM tasks WHERE id = ?").bind(task).fetch_one(area.db.pool()).await.unwrap(), 1);
        assert_eq!(said(&mut changes), [pilot.clone()], "nobody was told of the hold");

        let (tag, report) = area.follow_up(task, None, "Use tabs.", Actor::Driver).await.unwrap();
        assert!(tag.starts_with("fu-") && report.code == "held", "{tag} {report:?}");
        assert_eq!(sqlx::query_scalar::<_, String>("SELECT from_actor FROM follow_ups WHERE tag = ?").bind(&tag).fetch_one(area.db.pool()).await.unwrap(), "driver");
        assert_eq!(said(&mut changes), [pilot.clone()], "nobody was told of the message");

        let refused = area.stop(task, None, Actor::Driver).await.unwrap();
        assert_eq!((refused.state, refused.code, said(&mut changes)), (State::Failed, "users_only", vec![pilot.clone()]), "a stop in the Driver's name: {refused:?}");
        let refused = area.remove(task, None, Actor::Driver, None).await.unwrap();
        assert_eq!((refused.state, refused.code, said(&mut changes)), (State::Failed, "users_only", vec![pilot.clone()]), "a removal in the Driver's name: {refused:?}");
        let refused = area.deliver_now(task, None, Actor::Driver).await.unwrap();
        assert_eq!((refused.state, refused.code, said(&mut changes)), (State::Failed, "users_only", vec![pilot.clone()]), "a deliver-now in the Driver's name: {refused:?}");
        let refused = area.release(task, None, Actor::Driver).await.unwrap();
        assert_eq!((refused.state, refused.code, said(&mut changes)), (State::Failed, "users_only", vec![pilot.clone()]), "a giving up in the Driver's name: {refused:?}");
        // The user's own word is the runner's to carry out: here, there is nothing unsettled to give up.
        assert_eq!(area.release(task, None, Actor::User).await.unwrap().code, "nothing_to_release");
        let the_run: i64 = sqlx::query_scalar("SELECT id FROM runs WHERE task_id = ? AND ended_at IS NULL").bind(task).fetch_one(area.db.pool()).await.unwrap();
        assert_eq!(area.release(task, Some(the_run), Actor::User).await.unwrap().code, "nothing_to_release");
        assert_eq!(said(&mut changes), [pilot.clone(), pilot.clone()]);
        // Which run a request was made about is passed on as it is, and the runner refuses one
        // that is not the task's any more. That is said like any other answer.
        let another = the_run + 7;
        let refused = area.stop(task, Some(another), Actor::User).await.unwrap();
        assert_eq!((refused.state, refused.code, said(&mut changes)), (State::Failed, "run_changed", vec![pilot.clone()]), "a stop: {refused:?}");
        let refused = area.remove(task, Some(another), Actor::User, None).await.unwrap();
        assert_eq!((refused.state, refused.code, said(&mut changes)), (State::Failed, "run_changed", vec![pilot.clone()]), "a removal: {refused:?}");
        let refused = area.deliver_now(task, Some(another), Actor::User).await.unwrap();
        assert_eq!((refused.state, refused.code, said(&mut changes)), (State::Failed, "run_changed", vec![pilot.clone()]), "a deliver-now: {refused:?}");
        let refused = area.release(task, Some(another), Actor::User).await.unwrap();
        assert_eq!((refused.state, refused.code, said(&mut changes)), (State::Failed, "run_changed", vec![pilot.clone()]), "a giving up: {refused:?}");
        let unopened = area.view_open(task, Some(another), None).await.unwrap().expect_err("a terminal was opened for an asking of another run");
        assert_eq!((unopened.state, unopened.code, said(&mut changes)), (State::Nothing, "run_changed", vec![pilot.clone()]), "an opening: {unopened:?}");
        let unsaved = area.follow_up(task, Some(another), "For the session I saw.", Actor::User).await;
        assert!(unsaved.as_ref().is_err_and(|why| format!("{why:#}").contains("not saved")), "{unsaved:?}");
        assert_eq!(said(&mut changes), [pilot.clone()], "nobody was told of the message that was not saved");
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM follow_ups WHERE text = 'For the session I saw.'").fetch_one(area.db.pool()).await.unwrap(), 0);

        // A task the Driver makes and marks is the Driver's, in the library and on the row.
        let made = area.create("pilot", "A second one", None, "Do it.", Actor::Driver).await.unwrap();
        assert_eq!((made.number, w.shelf.writers.lock().unwrap().last().copied()), (2, Some(Writer::Driver)));
        area.mark(made.task, "agreed", Actor::Driver).await.unwrap();
        assert_eq!(status(&area, made.task).await, ("agreed".to_string(), Some("driver".to_string())));
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// What the screens read is asked of the area: the projects, a project's
    /// tasks, and one task with its file as it is at that moment. Reading
    /// says nothing to anybody.
    #[tokio::test]
    async fn the_screens_read_the_projects_a_projects_tasks_and_one_task() {
        let w = World::new();
        let (area, task) = w.with_a_task().await;
        area.watching.as_ref().unwrap().stop(Duration::from_secs(2)).await.expect("the watcher stops");
        let mut changes = area.changes();

        let projects = area.projects().await.unwrap();
        assert_eq!(projects.iter().map(|p| (p.project.as_str(), p.git_rule.as_deref(), p.tasks, p.running)).collect::<Vec<_>>(), [("pilot", Some(DEFAULT_GIT_RULE), 1, 0)]);
        assert_eq!(area.board("nowhere").await.unwrap(), None);
        let board = area.board("pilot").await.unwrap().expect("the project is enabled");
        assert_eq!(board.tasks.iter().map(|t| (t.id, t.number, t.title.as_str(), t.status.as_str(), t.run.is_some())).collect::<Vec<_>>(), [(task, 1, "Fix the export button", "idea", false)]);

        assert_eq!(area.page(task + 99).await.unwrap(), None);
        let page = area.page(task).await.unwrap().expect("the task is there");
        assert_eq!((page.detail.task.clone(), page.detail.project.as_str()), (board.tasks[0].clone(), "pilot"));
        assert_eq!((page.file.as_ref().map(|file| (file.path.as_str(), file.brief.as_str())), page.file_problem.as_deref()), (Some(("tasks/001-export.md", "Make it download a CSV.")), None));
        // The file is gone: the page still shows what is known of the task, and says so.
        w.shelf.files.lock().unwrap().remove("tasks/001-export.md");
        let page = area.page(task).await.unwrap().expect("the task is there");
        assert!(page.file.is_none() && page.file_problem.as_deref().is_some_and(|why| why.contains("is gone")), "{page:?}");
        assert_eq!(page.detail.task.id, task);
        assert_eq!(said(&mut changes), [] as [Changed; 0], "reading said that something had changed");
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// Whoever may revise a task reads its page with the file's own text
    /// beside it, from the one read; a task's project is told without
    /// reading anything of the task; and a revision is said to whoever shows
    /// the project, whatever became of it.
    #[tokio::test]
    async fn a_task_is_read_for_its_reviser_and_a_revision_is_said() {
        let w = World::new();
        let (area, task) = w.with_a_task().await;
        area.watching.as_ref().unwrap().stop(Duration::from_secs(2)).await.expect("the watcher stops");
        let mut changes = area.changes();

        assert_eq!((area.whose(task).await.unwrap().as_deref(), area.whose(task + 99).await.unwrap()), (Some("pilot"), None));
        assert_eq!(area.page_with_text(task + 99).await.unwrap(), None);
        let (page, text) = area.page_with_text(task).await.unwrap().expect("the task is there");
        assert_eq!(Some(&page), area.page(task).await.unwrap().as_ref(), "the reviser's page is another than the screen's");
        assert_eq!(text.as_deref(), Some(w.shelf.get("tasks/001-export.md").as_str()));
        assert_eq!(said(&mut changes), [] as [Changed; 0], "reading said that something had changed");

        let change = crate::native::tasks::Revision { brief: Some("Make it download a CSV, with a header row."), decisions: None };
        let revised = area.revise(task, "tasks/001-export.md", text.as_deref().unwrap(), change, Actor::Driver).await.unwrap();
        assert!(matches!(revised, crate::native::tasks::Revised::Saved(_)), "{revised:?}");
        assert!(w.shelf.get("tasks/001-export.md").contains("with a header row.") && w.shelf.writers.lock().unwrap().last() == Some(&Writer::Driver));
        assert_eq!(said(&mut changes), [Changed { project: Some("pilot".into()) }]);
        // Written from the read before the revision: refused, and said all the same (the look it made may have changed a row).
        assert!(area.revise(task, "tasks/001-export.md", text.as_deref().unwrap(), change, Actor::Driver).await.is_err());
        assert_eq!(said(&mut changes).len(), 1);
        // The file is gone: the page is there, and there is no text to revise from.
        w.shelf.files.lock().unwrap().remove("tasks/001-export.md");
        let (page, text) = area.page_with_text(task).await.unwrap().expect("the task is there");
        assert!(page.file.is_none() && page.file_problem.is_some() && text.is_none(), "{page:?}");
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// A message is sent again, or dropped, in the user's name alone; and
    /// whoever shows the project is told once for each asking, whatever
    /// became of it. With the watcher stopped, so that every notice here is
    /// the area's own.
    #[tokio::test]
    async fn a_message_is_sent_again_or_dropped_in_the_users_name_alone() {
        let w = World::new();
        let (area, task) = w.with_a_task().await;
        area.mark(task, "agreed", Actor::User).await.unwrap();
        assert_eq!(area.start(task, Actor::User).await.unwrap().report.code, "started");
        area.watching.as_ref().unwrap().stop(Duration::from_secs(2)).await.expect("the watcher stops");
        area.hold(task, true, Actor::User).await.unwrap();
        let (tag, _) = area.follow_up(task, None, "Use tabs.", Actor::Driver).await.unwrap();
        // As if it had left at a turn's end and was never seen to arrive.
        sqlx::query("UPDATE follow_ups SET state = 'uncertain', offers = 1, claim_route = 'turn_end', claimed_at = 'then' WHERE tag = ?").bind(&tag).execute(area.db.pool()).await.unwrap();
        let messages = || async { sqlx::query_as::<_, (String, String, String)>("SELECT tag, state, from_actor FROM follow_ups ORDER BY id").fetch_all(area.db.pool()).await.unwrap() };
        let pilot = Changed { project: Some("pilot".into()) };
        let mut changes = area.changes();

        assert!(area.send_again(&tag, Actor::Driver).await.is_err(), "the Driver sent a message again");
        assert_eq!((messages().await.len(), said(&mut changes)), (1, vec![pilot.clone()]), "an asking that was refused is said once");
        let sent = area.send_again(&tag, Actor::User).await.unwrap();
        let SentAgain::Queued { tag: anew, report } = sent else { panic!("not queued again: {sent:?}") };
        assert_eq!(report.code, "held", "{report:?}");
        assert_eq!(messages().await, [(tag.clone(), "cancelled".to_string(), "driver".to_string()), (anew.clone(), "queued".to_string(), "driver".to_string())]);
        assert_eq!(said(&mut changes), [pilot.clone()], "nobody was told that a message was sent again");

        assert!(area.cancel(&anew, Actor::Driver).await.is_err(), "the Driver dropped a message");
        assert_eq!((messages().await[1].1.as_str(), said(&mut changes)), ("queued", vec![pilot.clone()]));
        assert!(area.cancel(&anew, Actor::User).await.unwrap());
        assert_eq!((messages().await[1].1.as_str(), said(&mut changes)), ("cancelled", vec![pilot.clone()]), "nobody was told that a message was dropped");

        // A message nobody has is in no project: said for none in particular.
        assert!(area.send_again("fu-0123456789ab", Actor::User).await.is_err());
        assert!(!area.cancel("fu-0123456789ab", Actor::User).await.unwrap());
        assert_eq!(said(&mut changes), [Changed { project: None }, Changed { project: None }]);
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// A project is enabled once with the usual rule for git, and keeps the
    /// rule it was given when it is enabled again. A blank rule is no rule.
    #[tokio::test]
    async fn a_project_gets_the_usual_rule_for_git_and_keeps_its_own() {
        let w = World::new();
        let (area, task) = w.with_a_task().await;
        let rule = || async { sqlx::query_scalar::<_, Option<String>>("SELECT git_rule FROM projects_native WHERE project = 'pilot'").fetch_one(area.db.pool()).await.unwrap() };
        assert_eq!(rule().await.as_deref(), Some(DEFAULT_GIT_RULE));
        // Nothing of the project runs, so nobody but the one who changes something says so.
        let mut changes = area.changes();
        let told = |changes: &mut broadcast::Receiver<Changed>| said(changes) == [Changed { project: Some("pilot".into()) }];
        area.set_git_rule("pilot", "  I handle git myself. \n").await.unwrap();
        assert!(told(&mut changes), "nobody was told of the new rule");
        area.create("pilot", "A second one", None, "Do it.", Actor::User).await.unwrap();
        assert!(told(&mut changes), "nobody was told of the new task");
        area.enable("pilot", &w.dir.path().join("user")).await.unwrap();
        assert!(told(&mut changes), "nobody was told that the project was enabled");
        assert_eq!(rule().await.as_deref(), Some("I handle git myself."), "enabling a project again took its own rule away");
        area.set_git_rule("pilot", " ").await.unwrap();
        assert_eq!(rule().await, None);
        // No rule is the user's choice too: enabling the project again does not undo it.
        area.enable("pilot", &w.dir.path().join("user")).await.unwrap();
        assert_eq!(rule().await, None, "enabling a project again gave it back a rule its user had taken away");
        area.mark(task, "agreed", Actor::User).await.unwrap();
        area.start(task, Actor::User).await.unwrap();
        assert_eq!(w.list.launched(), ["Task 1: Fix the export button\n\nMake it download a CSV."]);
        assert!(area.set_git_rule("nowhere", "x").await.is_err(), "a project that is not enabled was given a rule");
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// How many of a project's tasks run at a time is its user's to say,
    /// from 1 to 12. A number outside that is refused and changes nothing,
    /// and so is a project that is not enabled: each as a refusal, which
    /// says that nothing was written, and not as an error, which does not.
    /// Lowering the limit below what runs stops nothing: the sessions go on,
    /// and the next start is refused for as long as too many run.
    #[tokio::test]
    async fn a_projects_limit_is_its_users_to_set_and_lowering_it_stops_nothing() {
        let w = World::new();
        let (area, first) = w.with_a_task().await;
        let limit = || async { sqlx::query_scalar::<_, i64>("SELECT max_running FROM projects_native WHERE project = 'pilot'").fetch_one(area.db.pool()).await.unwrap() };
        assert_eq!(limit().await, 3, "a project that is new here runs three tasks at a time");
        // With the watcher stopped, every notice here is the area's own.
        area.watching.as_ref().unwrap().stop(Duration::from_secs(2)).await.expect("the watcher stops");
        let pilot = Changed { project: Some("pilot".into()) };
        let mut changes = area.changes();
        for most in [0, -1, 13, i64::MAX, i64::MIN] {
            let refused = area.set_max_running("pilot", most).await.unwrap().expect_err("a limit outside 1 to 12 was taken");
            assert!(refused.0.contains("1 to 12"), "{most}: {refused:?}");
        }
        assert_eq!((limit().await, said(&mut changes)), (3, vec![]), "a limit that was refused changed something, or was said to");
        let refused = area.set_max_running("nowhere", 2).await.unwrap().expect_err("a project that is not enabled was given a limit");
        assert!(refused.0.contains("`nowhere` is not enabled"), "{refused:?}");
        assert_eq!(said(&mut changes), vec![]);
        for most in [1, 12, 3] {
            assert_eq!(area.set_max_running("pilot", most).await.unwrap(), Ok(()));
            assert_eq!((limit().await, said(&mut changes)), (most, vec![pilot.clone()]), "{most}");
        }

        // Two of its tasks run: the first in a worktree of its own, the second in the checkout.
        let second = area.create("pilot", "A second one", None, "Do it.", Actor::User).await.unwrap().task;
        let third = area.create("pilot", "A third one", None, "Do it.", Actor::User).await.unwrap().task;
        for task in [first, second, third] {
            area.mark(task, "agreed", Actor::User).await.unwrap();
        }
        let checkout: String = sqlx::query_scalar("SELECT checkout_path FROM projects_native WHERE project = 'pilot'").fetch_one(area.db.pool()).await.unwrap();
        let moved_to = |name: &str| json!(Path::new(&checkout).join(".claude/worktrees").join(name).display().to_string());
        assert_eq!(area.start(first, Actor::User).await.unwrap().report.code, "started");
        w.list.rows.lock().unwrap()[0]["cwd"] = moved_to("first");
        assert_eq!(area.start(second, Actor::User).await.unwrap().report.code, "started");
        let stands = || async {
            let ops: Vec<String> = sqlx::query_scalar("SELECT kind FROM ops ORDER BY id").fetch_all(area.db.pool()).await.unwrap();
            let live: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM runs WHERE ended_at IS NULL").fetch_one(area.db.pool()).await.unwrap();
            (ops, live, w.list.rows.lock().unwrap().len())
        };
        let before = stands().await;
        assert_eq!(before, (vec!["start".to_string(), "start".to_string()], 2, 2));

        // The limit is lowered to one. Nothing is asked of either session, and the third is not started.
        assert_eq!(area.set_max_running("pilot", 1).await.unwrap(), Ok(()));
        assert_eq!(stands().await, before, "lowering the limit did something to a session that runs");
        let refused = area.start(third, Actor::User).await.unwrap();
        assert_eq!((refused.report.state, refused.report.code), (State::Failed, "at_capacity"), "{refused:?}");
        assert!(refused.report.text.contains("2 tasks of `pilot` are running; its limit is 1"), "{}", refused.report.text);
        assert_eq!(w.list.launched().len(), 2, "a third session was started over the limit");
        // Raised again, there is room for it. (The second has moved to a worktree of its own meanwhile.)
        w.list.rows.lock().unwrap()[1]["cwd"] = moved_to("second");
        assert_eq!(area.set_max_running("pilot", 3).await.unwrap(), Ok(()));
        assert_eq!(area.start(third, Actor::User).await.unwrap().report.code, "started");
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// A start that may wait, in a full project, waits as a request the
    /// planner shows. Nothing is launched while there is no room. When room
    /// is made (here: a higher limit, which brings its look forward), the
    /// area launches it by itself, once, as its asker, from the task's file
    /// as it is then, and notes the start in the task's log. A start that
    /// may not wait is refused as before. The area's end stops the server.
    #[tokio::test]
    async fn a_start_that_waits_is_launched_by_the_area_once_there_is_room() {
        let w = World::new();
        let (area, first) = w.with_a_task().await;
        let second = area.create("pilot", "A second one", None, "Do it.", Actor::User).await.unwrap().task;
        for task in [first, second] {
            area.mark(task, "agreed", Actor::User).await.unwrap();
        }
        assert_eq!(area.set_max_running("pilot", 1).await.unwrap(), Ok(()));
        let checkout: String = sqlx::query_scalar("SELECT checkout_path FROM projects_native WHERE project = 'pilot'").fetch_one(area.db.pool()).await.unwrap();
        assert_eq!(area.start(first, Actor::User).await.unwrap().report.code, "started");
        w.list.rows.lock().unwrap()[0]["cwd"] = json!(Path::new(&checkout).join(".claude/worktrees/first").display().to_string());

        // An earlier start that was refused for room is never taken up by itself.
        let refused = area.start(second, Actor::Driver).await.unwrap();
        assert_eq!((refused.report.state, refused.report.code, refused.request), (State::Failed, "at_capacity", None));
        sqlx::query("UPDATE projects_native SET max_running = 2").execute(area.db.pool()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(w.list.launched().len(), 1, "a refused start was launched once there was room");
        sqlx::query("UPDATE projects_native SET max_running = 1").execute(area.db.pool()).await.unwrap();
        // The ordinary start of the window and of the Driver waits, with nothing more asked.
        let waits = area.start_asked(second, Actor::Driver, Default::default(), None).await.unwrap();
        assert_eq!((waits.report.state, waits.report.code, waits.request, waits.logged.is_none()), (State::Waiting, "waiting_for_room", Some(1), true), "{waits:?}");
        let shown = area.board("pilot").await.unwrap().unwrap().tasks.into_iter().find(|task| task.id == second).unwrap().start_request.expect("the waiting start is not on the board");
        assert_eq!((shown.state.as_str(), shown.by.as_str(), shown.waits_because.as_deref()), ("pending", "driver", Some("at_capacity")));
        let state = || async { sqlx::query_as::<_, (String, Option<String>)>("SELECT state, outcome FROM start_requests WHERE id = 1").fetch_one(area.db.pool()).await.unwrap() };
        sqlx::query("UPDATE start_requests SET next_check_at = '2000-01-01T00:00:00.000Z'").execute(area.db.pool()).await.unwrap();
        // The server looks, finds no room, and leaves it pending with why.
        eventually_async("the server looks at the waiting start", || async {
            sqlx::query_scalar::<_, i64>("SELECT checks FROM start_requests WHERE id = 1").fetch_one(area.db.pool()).await.unwrap() >= 1
        })
        .await;
        let because: String = sqlx::query_scalar("SELECT waits_because FROM start_requests WHERE id = 1").fetch_one(area.db.pool()).await.unwrap();
        assert_eq!((w.list.launched().len(), state().await.0, because.as_str()), (1, "pending".to_string(), "at_capacity"), "a start was launched over the limit");

        // The file changes while it waits: the launch reads it as it is then.
        let path: String = sqlx::query_scalar("SELECT file_path FROM tasks WHERE id = ?").bind(second).fetch_one(area.db.pool()).await.unwrap();
        w.shelf.put(&path, &w.shelf.get(&path).replace("Do it.", "Do it, as it reads now."));
        assert_eq!(area.set_max_running("pilot", 2).await.unwrap(), Ok(()));
        eventually_async("the waiting start is launched and settled", || async { state().await == ("settled".to_string(), Some("started".to_string())) }).await;
        let launched = w.list.launched();
        assert_eq!(launched.len(), 2, "{launched:?}");
        assert!(launched[1].contains("Do it, as it reads now."), "{}", launched[1]);
        let status: (String, String) = sqlx::query_as("SELECT status, status_by FROM tasks WHERE id = ?").bind(second).fetch_one(area.db.pool()).await.unwrap();
        assert_eq!(status, ("running".to_string(), "driver".to_string()));
        eventually("the start is noted in the task's log", || w.shelf.get(&path).contains("started (a start that had waited for room)")).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(w.list.launched().len(), 2, "the waiting start was launched twice");
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// A session that the watcher sees end (no process) brings the project's
    /// waiting starts forward: a start whose next look was far off is
    /// launched at once, through the watcher and the worker that passes its
    /// changes on, with nobody asking.
    #[tokio::test]
    async fn a_session_seen_ending_brings_a_waiting_start_forward() {
        let w = World::new();
        let (area, first) = w.with_a_task().await;
        let second = area.create("pilot", "A second one", None, "Do it.", Actor::User).await.unwrap().task;
        for task in [first, second] {
            area.mark(task, "agreed", Actor::User).await.unwrap();
        }
        assert_eq!(area.set_max_running("pilot", 1).await.unwrap(), Ok(()));
        let checkout: String = sqlx::query_scalar("SELECT checkout_path FROM projects_native WHERE project = 'pilot'").fetch_one(area.db.pool()).await.unwrap();
        assert_eq!(area.start(first, Actor::User).await.unwrap().report.code, "started");
        w.list.rows.lock().unwrap()[0]["cwd"] = json!(Path::new(&checkout).join(".claude/worktrees/first").display().to_string());
        let waits = area.start_asked(second, Actor::User, Default::default(), None).await.unwrap();
        assert_eq!(waits.report.code, "waiting_for_room");
        // Its next look is far off: only a nudge can bring it forward.
        sqlx::query("UPDATE start_requests SET next_check_at = '2999-01-01T00:00:00.000Z'").execute(area.db.pool()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(w.list.launched().len(), 1);
        // The first session's process ends: the list shows it with no process.
        {
            let mut rows = w.list.rows.lock().unwrap();
            let row = rows[0].as_object_mut().unwrap();
            row.remove("pid");
            row.remove("status");
            row.insert("state".into(), json!("done"));
        }
        let state = || async { sqlx::query_as::<_, (String, Option<String>)>("SELECT state, outcome FROM start_requests WHERE id = 1").fetch_one(area.db.pool()).await.unwrap() };
        eventually_async("the waiting start is brought forward and launched", || async { state().await == ("settled".to_string(), Some("started".to_string())) }).await;
        assert_eq!(w.list.launched().len(), 2);
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// A task whose session was removed while the client in its view would
    /// not end is started again all the same, and the start says that the
    /// client is still there. And when the area ends, it says which clients
    /// it left running.
    #[tokio::test]
    async fn a_task_is_started_again_past_a_client_that_would_not_end() {
        let mut w = World::new();
        w.client = Some(UNMOVED);
        let (area, task) = w.with_a_task().await;
        area.mark(task, "agreed", Actor::User).await.unwrap();
        assert_eq!(area.start(task, Actor::User).await.unwrap().report.code, "started");
        // With the watcher stopped, every notice from here on is the area's own.
        area.watching.as_ref().unwrap().stop(Duration::from_secs(2)).await.expect("the watcher stops");
        let pilot = Changed { project: Some("pilot".into()) };
        let mut changes = area.changes();
        let opened = area.view_open(task, None, None).await.unwrap().expect("the task's view opens");
        assert_eq!(said(&mut changes), [pilot.clone()], "nobody was told that the task's view was opened");
        let pid_file = native_dir(&w.local()).join("checkouts/pid");
        eventually("the client is there", || pid_file.is_file()).await;
        // Closing it is asked of the views: another view's number changes nothing, and its own
        // finds a client that will not leave.
        assert_eq!(area.view_close(task, opened.view + 7).await.ok(), Some(false));
        let not_closed = area.view_close(task, opened.view).await.expect_err("a view whose client had not ended was called closed");
        assert!(format!("{not_closed:#}").contains("has not ended"), "{not_closed:#}");
        assert_eq!(said(&mut changes), [pilot.clone(), pilot.clone()], "each asking to close a view is said once");

        let removed = area.remove(task, None, Actor::User, None).await.unwrap();
        assert_eq!((removed.state, removed.code), (State::Succeeded, "removed"), "{removed:?}");
        assert!(removed.text.contains("has not ended"), "{}", removed.text);
        assert_eq!(said(&mut changes), [pilot.clone()], "nobody was told of the removal");
        let again = area.start(task, Actor::User).await.unwrap();
        assert_eq!((again.report.state, again.report.code), (State::Succeeded, "started"), "{again:?}");
        assert!(again.left_over.as_deref().is_some_and(|left| left.contains("has not ended")), "the client that is still there was not named: {again:?}");
        assert_eq!(w.list.launched().len(), 2);

        let left = area.end(soon()).await.expect("the area ends");
        assert!(left.iter().any(|note| note.contains(&format!("run {}", opened.run))), "the client that was left running was not named: {left:?}");
        let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        assert!(pid > 1);
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    }

    /// A run's report is a file in its worktree that was never committed:
    /// it goes when the worktree goes. Marking the task done or dropped
    /// keeps a copy of it with the run; and a report is read through the
    /// copies' store: the worktree's own file while it stands, the copy once
    /// it is gone, and the answer says which.
    #[tokio::test]
    async fn a_task_marked_done_or_dropped_has_its_report_kept_and_read_from_the_copy_once_the_worktree_is_gone() {
        for status in ["done", "dropped"] {
            let w = World::new();
            let (area, task) = w.with_a_task().await;
            area.mark(task, "agreed", Actor::User).await.unwrap();
            assert_eq!(area.start(task, Actor::User).await.unwrap().report.code, "started");
            // With the watcher stopped, what is kept here is kept by the mark.
            area.watching.as_ref().unwrap().stop(Duration::from_secs(2)).await.expect("the watcher stops");
            let (run, name): (i64, String) = sqlx::query_as("SELECT id, name_tag FROM runs").fetch_one(area.db.pool()).await.unwrap();
            // The run's own worktree, as Claude Code makes it and as the list showed its session there.
            let own = native_dir(&w.local()).join("checkouts/pilot/.claude/worktrees").join(&name);
            std::fs::create_dir_all(&own).unwrap();
            std::fs::write(own.join(report::FILE), "# Found\n").unwrap();
            sqlx::query("UPDATE runs SET own_worktree = ?").bind(own.to_string_lossy().as_ref()).execute(area.db.pool()).await.unwrap();
            let copy = native_dir(&w.local()).join("runs").join(run.to_string()).join(report::KEPT_FILE);
            let shown = || async {
                match area.report(task, run).await.unwrap() {
                    Some(RunReport::Read(text)) => (text.text, text.source.word()),
                    other => panic!("no report was read: {other:?}"),
                }
            };
            assert_eq!(shown().await, ("# Found\n".to_string(), "worktree"));
            assert!(!copy.exists(), "the fixture: nothing has kept the report yet");

            area.mark(task, status, Actor::User).await.unwrap();
            assert!(copy.is_file(), "marking the task {status} kept no copy of its run's report");
            assert_eq!(shown().await, ("# Found\n".to_string(), "worktree"), "the worktree's own file is shown while it stands");
            // The worktree goes, by whoever's hand: the copy is what there is, and is said to be that.
            std::fs::remove_dir_all(&own).unwrap();
            assert_eq!(shown().await, ("# Found\n".to_string(), "kept"));
            // A run the task does not have is none of its reports, kept or not.
            assert!(area.report(task + 1, run).await.unwrap().is_none());
            let _ = area.end(soon()).await;
        }
    }

    /// A Codex worker's run: a plain folder at the place of its worktree,
    /// with a report in it, is not the worktree Git lists for the run, and
    /// supplies no report.
    #[tokio::test]
    async fn a_codex_runs_report_is_not_read_from_a_folder_that_is_not_its_worktree() {
        let w = World::new();
        let (area, task) = w.with_a_task().await;
        area.mark(task, "agreed", Actor::User).await.unwrap();
        assert_eq!(area.start(task, Actor::User).await.unwrap().report.code, "started");
        area.watching.as_ref().unwrap().stop(Duration::from_secs(2)).await.expect("the watcher stops");
        // An earlier run of the task, a Codex worker's, over.
        let name = "bhq-pilot-t1-r9-c0de";
        let place = native_dir(&w.local()).join("worktrees/pilot").join(name);
        std::fs::create_dir_all(&place).unwrap();
        std::fs::write(place.join(report::FILE), "planted\n").unwrap();
        let run = sqlx::query("INSERT INTO runs (task_id, name_tag, worktree_path, started_at, ended_at, runtime) VALUES (?, ?, ?, 'then', 'then', 'codex')")
            .bind(task)
            .bind(name)
            .bind(place.to_string_lossy().as_ref())
            .execute(area.db.pool())
            .await
            .unwrap()
            .last_insert_rowid();
        match area.report(task, run).await.unwrap() {
            Some(RunReport::Unavailable(why)) => assert!(why.contains("not proven"), "{why}"),
            other => panic!("a folder that is not the run's worktree supplied its report: {other:?}"),
        }
        // Nothing at the place when it was looked at, and a folder made right after: never read.
        std::fs::remove_dir_all(&place).unwrap();
        let planted = place.clone();
        area.runner.after_the_codex_place(Box::new(move || {
            std::fs::create_dir_all(&planted).unwrap();
            std::fs::write(planted.join(report::FILE), "planted in the gap\n").unwrap();
        }));
        assert!(matches!(area.report(task, run).await.unwrap(), Some(RunReport::Missing)));
        let _ = area.end(soon()).await;
    }

    /// Archiving is organization only. A done task whose session goes on,
    /// with its terminal open, is archived and restored: its session (as
    /// Claude Code lists it), its run, its view, its operations, its file
    /// and the project's limit are as they were, and its session still
    /// counts against that limit. Each change is said once, and what changed
    /// nothing is not said. A mark that reopens it takes it out of the
    /// archive in the same write and says so; the history keeps who and when.
    #[tokio::test]
    async fn archiving_a_done_task_leaves_its_session_terminal_and_the_projects_limit_as_they_were() {
        let mut w = World::new();
        w.client = Some("echo ready; head -c 1 > /dev/null");
        let (area, first) = w.with_a_task().await;
        area.mark(first, "agreed", Actor::User).await.unwrap();
        assert_eq!(area.start(first, Actor::User).await.unwrap().report.code, "started");
        // With the watcher stopped, every notice here is the area's own.
        area.watching.as_ref().unwrap().stop(Duration::from_secs(2)).await.expect("the watcher stops");
        let opened = area.view_open(first, None, None).await.unwrap().expect("the task's view opens");
        area.mark(first, "done", Actor::User).await.unwrap();
        assert_eq!(area.set_max_running("pilot", 1).await.unwrap(), Ok(()));
        let second = area.create("pilot", "A second one", None, "Do it.", Actor::User).await.unwrap().task;
        area.mark(second, "agreed", Actor::User).await.unwrap();
        let pilot = Changed { project: Some("pilot".into()) };
        let mut changes = area.changes();

        // Everything of the task and the project but the archive's own columns and history.
        let stands = || async {
            let runs: Vec<(i64, String, Option<String>, String, i64, Option<String>, Option<String>)> =
                sqlx::query_as("SELECT id, name_tag, claude_session_id, sight, attached, worktree_path, ended_at FROM runs ORDER BY id").fetch_all(area.db.pool()).await.unwrap();
            let ops: Vec<(i64, String, String)> = sqlx::query_as("SELECT id, kind, state FROM ops ORDER BY id").fetch_all(area.db.pool()).await.unwrap();
            let task: (String, Option<String>, i64) = sqlx::query_as("SELECT status, status_by, hold FROM tasks WHERE id = ?").bind(first).fetch_one(area.db.pool()).await.unwrap();
            let project: (i64, i64) = {
                let board = area.board("pilot").await.unwrap().unwrap();
                (board.project.max_running, board.project.running)
            };
            (runs, ops, task, project, w.list.rows.lock().unwrap().clone(), w.shelf.get("tasks/001-export.md"), w.list.launched().len())
        };
        let before = stands().await;
        assert_eq!((before.0.len(), before.0[0].4, before.3), (1, 1, (1, 1)), "the fixture: one run, its view open, one of one running");

        let archived = area.archive("pilot", first, Actor::User).await.unwrap();
        assert_eq!((archived.code.as_str(), archived.changed), ("archived", true), "{archived:?}");
        assert_eq!(said(&mut changes), [pilot.clone()]);
        assert_eq!(stands().await, before, "archiving changed more than the archive");
        // Asked again, or of the wrong project, or of a task that is not done: nothing is changed or said.
        assert_eq!(area.archive("pilot", first, Actor::Driver).await.unwrap().code, "already_archived");
        assert_eq!(area.archive("other", first, Actor::User).await.unwrap().code, "no_such_task");
        assert_eq!(area.restore("other", first, Actor::User).await.unwrap().code, "no_such_task");
        assert_eq!(area.archive("pilot", second, Actor::User).await.unwrap().code, "not_done");
        assert_eq!(said(&mut changes), [] as [Changed; 0], "a call that changed nothing was said");
        let board = area.board("pilot").await.unwrap().unwrap();
        assert_eq!((board.project.running, board.project.archived), (1, 1));

        // The archived task's session still counts against the limit: the second is not started.
        let refused = area.start(second, Actor::User).await.unwrap();
        assert_eq!((refused.report.state, refused.report.code), (State::Failed, "at_capacity"), "{refused:?}");
        let _ = said(&mut changes);
        let with_refusal = stands().await;

        let restored = area.restore("pilot", first, Actor::Driver).await.unwrap();
        assert_eq!((restored.code.as_str(), restored.status.as_deref()), ("restored", Some("done")));
        assert_eq!(said(&mut changes), [pilot.clone()]);
        assert_eq!(stands().await, with_refusal, "restoring changed more than the archive");

        // Archived once more, then marked agreed by the Driver: out of the archive in the same write, and said so.
        assert_eq!(area.archive("pilot", first, Actor::User).await.unwrap().code, "archived");
        let marked = area.mark(first, "agreed", Actor::Driver).await.unwrap();
        assert_eq!((marked.status.as_str(), marked.unarchived), ("agreed", true), "{marked:?}");
        let row: (String, Option<String>) = sqlx::query_as("SELECT status, archived_at FROM tasks WHERE id = ?").bind(first).fetch_one(area.db.pool()).await.unwrap();
        assert_eq!(row, ("agreed".to_string(), None));
        // Marked again as it is: nothing changes, and nothing is taken out of an archive it is not in.
        assert!(!area.mark(first, "agreed", Actor::User).await.unwrap().unarchived);
        let page = area.page(first).await.unwrap().unwrap();
        let history: Vec<(&str, Option<&str>, Option<&str>)> = page.detail.archive.iter().map(|event| (event.action.as_str(), event.by.as_deref(), event.status.as_deref())).collect();
        assert_eq!(history, [
            ("archived", Some("user"), Some("done")),
            ("restored", Some("driver"), Some("done")),
            ("archived", Some("user"), Some("done")),
            ("reopened", Some("driver"), Some("agreed")),
        ]);
        // The view is the one that was opened, and closes as it always did.
        assert_eq!(area.view_close(first, opened.view).await.ok(), Some(true));
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// When the client in a task's view ends by itself, whoever shows the
    /// project is told, once that end is written down. Nobody asked for
    /// that end, so nothing else would say it. With the watcher stopped, so
    /// that every notice here is the area's own: one for the opening, and
    /// one for the end.
    #[tokio::test]
    async fn a_view_whose_client_ends_by_itself_is_said() {
        let mut w = World::new();
        w.client = Some("echo bye");
        let (area, task) = w.with_a_task().await;
        area.mark(task, "agreed", Actor::User).await.unwrap();
        assert_eq!(area.start(task, Actor::User).await.unwrap().report.code, "started");
        area.watching.as_ref().unwrap().stop(Duration::from_secs(2)).await.expect("the watcher stops");
        let pilot = Changed { project: Some("pilot".into()) };
        let mut changes = area.changes();
        area.view_open(task, None, None).await.unwrap().expect("the task's view opens");
        let mut told = Vec::new();
        while told.len() < 2 {
            match tokio::time::timeout(Duration::from_secs(5), changes.recv()).await {
                Ok(Ok(change)) => told.push(change),
                other => panic!("nobody was told that the view's client had ended: {other:?}, after {told:?}"),
            }
        }
        // Whichever of the two came last, the end is on record by now: it was written before it was said.
        let attached: i64 = sqlx::query_scalar("SELECT attached FROM runs WHERE task_id = ?").bind(task).fetch_one(area.db.pool()).await.unwrap();
        assert_eq!((told, attached), (vec![pilot.clone(), pilot.clone()], 0));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(said(&mut changes), [] as [Changed; 0], "the end of a view was said more than once");
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// What the library's last push came to is the area's to show. A push
    /// ends after the write it follows has returned, so whoever shows the
    /// area is told when one has ended, also while nothing else happens:
    /// once for each try, and for no project in particular (the push is the
    /// whole library's). With the watcher stopped, so that every notice
    /// here is the area's own.
    #[tokio::test]
    async fn a_push_of_the_library_that_ends_after_its_write_is_said() {
        let w = World::new();
        let (area, _task) = w.with_a_task().await;
        area.watching.as_ref().unwrap().stop(Duration::from_secs(2)).await.expect("the watcher stops");
        let nothing: [Changed; 0] = [];
        let mut changes = area.changes();
        assert_eq!(area.library_push(), None);
        // A task is made. Its file is saved and the asking has its answer; no push is known of yet.
        area.create("pilot", "A second one", None, "Do it.", Actor::User).await.unwrap();
        assert_eq!(said(&mut changes), [Changed { project: Some("pilot".into()) }]);
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!((said(&mut changes), area.library_push()), (nothing.to_vec(), None), "something was said of a push while none had ended");

        // The push that followed that write fails, a while after.
        let failed = PushSeen { at: "2026-11-11T23:00:00.000Z".into(), kind: PushKind::Failed, summary: "library push failed: could not resolve host".into() };
        *w.pushed.lock().unwrap() = Some(failed.clone());
        let heard = tokio::time::timeout(Duration::from_secs(2), changes.recv()).await.expect("nobody was told that the library's push had failed").unwrap();
        assert_eq!((heard, area.library_push()), (Changed { project: None }, Some(failed)));
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert_eq!(said(&mut changes), nothing, "the same push was said a second time");

        // A later try goes through: said again.
        *w.pushed.lock().unwrap() = Some(PushSeen { at: "2026-11-11T23:05:00.000Z".into(), kind: PushKind::Pushed, summary: "pushed 2 commit(s) to the library remote".into() });
        let heard = tokio::time::timeout(Duration::from_secs(2), changes.recv()).await.expect("nobody was told of the library's next push").unwrap();
        assert_eq!((heard, area.library_push().map(|seen| seen.kind)), (Changed { project: None }, Some(PushKind::Pushed)));
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// Advisory 7a0fa966. The worker that passes changes on reads the
    /// database. The area's end tells it to end and waits until it has: the
    /// database is closed only then. When the time is up first, the end says
    /// so, the worker is still the area's, and an end that is asked for
    /// again sees it out.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_areas_end_waits_for_the_worker_that_passes_changes_on() {
        let mut w = World::new();
        w.client = Some("echo bye");
        let (area, task) = w.with_a_task().await;
        area.mark(task, "agreed", Actor::User).await.unwrap();
        assert_eq!(area.start(task, Actor::User).await.unwrap().report.code, "started");
        area.watching.as_ref().unwrap().stop(Duration::from_secs(2)).await.expect("the watcher stops");
        // The worker is held where it is about to read whose project a view's end is.
        let (held, reached) = (Arc::new(Mutex::new(())), Arc::new(AtomicUsize::new(0)));
        let holding = held.lock().unwrap();
        let pause: Arc<dyn Fn() + Send + Sync> = Arc::new({
            let (held, reached) = (Arc::clone(&held), Arc::clone(&reached));
            move || {
                reached.fetch_add(1, Ordering::SeqCst);
                drop(held.lock().unwrap());
            }
        });
        *area.before_a_view_end_is_passed_on.lock().unwrap() = Some(pause);
        area.view_open(task, None, None).await.unwrap().expect("the task's view opens");
        eventually("the worker is passing the view's end on", || reached.load(Ordering::SeqCst) == 1).await;

        let not_yet = area.end(Instant::now() + Duration::from_millis(300)).await.expect_err("the area was called ended while its worker was still at work");
        assert!(not_yet.contains("passes changes on"), "{not_yet}");
        assert!(!area.db.pool().is_closed(), "the database was closed under a worker that reads it");
        // Asked for again while the worker is still held: it is still the area's to wait for.
        let still_not = area.end(Instant::now() + Duration::from_millis(300)).await.expect_err("an end that was asked for again had forgotten the worker");
        assert!(still_not.contains("passes changes on") && !area.db.pool().is_closed(), "{still_not}");
        drop(holding);
        assert_eq!(area.end(soon()).await, Ok(vec![]));
        assert!(area.db.pool().is_closed());
    }

    /// Whoever shows a project is told after the last thing was written,
    /// not before it: a screen that reads again on the notice must find what
    /// the notice was about. With the watcher stopped, so that every notice
    /// here is the area's own. A start is said after its line is in the
    /// task's log; a start that is refused from the task's file is said too
    /// (its look may have written a problem down); and a look says so only
    /// when it changed something.
    #[tokio::test]
    async fn a_change_is_said_after_it_is_written() {
        let w = World::new();
        let (area, task) = w.with_a_task().await;
        area.watching.as_ref().unwrap().stop(Duration::from_secs(2)).await.expect("the watcher stops");
        let pilot = Changed { project: Some("pilot".into()) };
        let mut changes = area.changes();

        // A look that finds everything as it was says nothing; one that finds a new file says so once.
        assert_eq!(area.look("pilot").await.unwrap().complete, true);
        assert_eq!(said(&mut changes), [] as [Changed; 0], "a look that changed nothing said that something had changed");
        w.shelf.put("tasks/002-login.md", "---\ntask: 2\ntitle: Speed up the login\n---\n\n## Brief\n\nDo it.\n");
        area.look("pilot").await.unwrap();
        assert_eq!(said(&mut changes), [pilot.clone()], "a look that found a new task did not say so");

        // A start that is refused from the task's file, after its look has written a problem down.
        area.mark(task, "agreed", Actor::User).await.unwrap();
        w.shelf.put("tasks/001-copy.md", A_TASK);
        said(&mut changes);
        assert_eq!(area.start(task, Actor::User).await.unwrap().report.code, "task_problem");
        assert_eq!(said(&mut changes), [pilot.clone()], "nobody was told of the problem a refused start found");
        w.shelf.files.lock().unwrap().remove("tasks/001-copy.md");

        // A start that is made: the last notice comes after the line is in the task's log.
        let counting = Mutex::new(area.changes());
        let said_before_the_line = Arc::new(AtomicUsize::new(usize::MAX));
        let at_the_write = Arc::clone(&said_before_the_line);
        *w.shelf.on_write.lock().unwrap() = Some(Box::new(move || at_the_write.store(counting.lock().unwrap().len(), Ordering::SeqCst)));
        said(&mut changes);
        assert_eq!(area.start(task, Actor::User).await.unwrap().report.code, "started");
        // Once at once (the session runs from then on, and the note can take a while), and once
        // more when the note is in the task's log.
        assert_eq!(
            (said_before_the_line.load(Ordering::SeqCst), said(&mut changes)),
            (1, vec![pilot.clone(), pilot.clone()]),
            "a start that was made is said at once, and again after its line is in the task's log (how much was said before the line was written, and all that was said)"
        );
        *w.shelf.on_write.lock().unwrap() = None;
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }

    /// A look says so when it changed anything of a task that is shown: its
    /// title, what is wrong with it, or the file it is. With the watcher
    /// stopped, so that every notice here is the area's own.
    #[tokio::test]
    async fn a_look_says_so_for_whatever_of_a_task_it_changed() {
        let w = World::new();
        let (area, _task) = w.with_a_task().await;
        area.watching.as_ref().unwrap().stop(Duration::from_secs(2)).await.expect("the watcher stops");
        let pilot = Changed { project: Some("pilot".into()) };
        let nothing: [Changed; 0] = [];
        let mut changes = area.changes();

        // Its title.
        w.shelf.put("tasks/001-export.md", &A_TASK.replace("Fix the export button", "Mend the export button"));
        area.look("pilot").await.unwrap();
        assert_eq!(said(&mut changes), [pilot.clone()], "a look that found a new title did not say so");

        // What is wrong with it: said when it is found, not again while it stands, and when it is gone.
        w.shelf.put("tasks/001-copy.md", A_TASK);
        area.look("pilot").await.unwrap();
        assert_eq!(said(&mut changes), [pilot.clone()], "a look that found a problem did not say so");
        area.look("pilot").await.unwrap();
        assert_eq!(said(&mut changes), nothing, "a look that found the same problem again said so again");
        w.shelf.files.lock().unwrap().remove("tasks/001-copy.md");
        area.look("pilot").await.unwrap();
        assert_eq!(said(&mut changes), [pilot.clone()], "a look that found the problem gone did not say so");

        // The file it is.
        let text = w.shelf.files.lock().unwrap().remove("tasks/001-export.md").unwrap();
        w.shelf.put("tasks/001-the-export.md", &text);
        area.look("pilot").await.unwrap();
        assert_eq!(said(&mut changes), [pilot.clone()], "a look that found the task's file under a new name did not say so");

        // Rows that cannot be read are not known to have changed. The look's own error says what
        // is wrong; a notice would send a screen that looks again on every notice round for ever.
        assert_eq!(area.end(soon()).await, Ok(vec![]));
        said(&mut changes);
        assert!(area.look("pilot").await.is_err(), "a look read the rows of a database that was closed");
        assert_eq!(said(&mut changes), nothing, "a look that could read no rows said that something had changed");
    }

    /// Advisory 1bffd1b8. Two first enablings of a project at once: the one
    /// that comes second must not give the project back a rule its user has
    /// taken away meanwhile. A project gets the usual rule in the statement
    /// that makes its row, and at no other time.
    #[tokio::test]
    async fn two_enablings_at_once_do_not_bring_back_a_rule_that_was_cleared() {
        let w = World::new();
        let user = w.a_repository();
        let area = w.up().await;
        let rule = || async { sqlx::query_scalar::<_, Option<String>>("SELECT git_rule FROM projects_native WHERE project = 'pilot'").fetch_optional(area.db.pool()).await.unwrap().flatten() };
        // As soon as the project has its rule, its user takes it away.
        let cleared = async {
            let limit = Instant::now() + Duration::from_secs(5);
            while rule().await.is_none() {
                assert!(Instant::now() < limit, "the project never got its rule");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            area.set_git_rule("pilot", "").await.unwrap();
        };
        let (first, second, ()) = tokio::join!(area.enable("pilot", &user), area.enable("pilot", &user), cleared);
        first.unwrap();
        second.unwrap();
        assert_eq!(rule().await, None, "an enabling that came second gave the project back the rule its user had taken away");
        assert_eq!(area.end(soon()).await, Ok(vec![]));
    }
}
