//! The window's doors into the native area: one command for each thing the
//! user can do with a project's tasks, and the views of what they return.
//!
//! **Every command is let in by the area's owner, and stays let in until it
//! returns** ([`NativeHandle::admit`]): the area's end waits for a command
//! that is under way, and a command never finds the area half ended. One
//! that is not let in says why: the area is still starting, is not
//! available in this run of the app, or the app is closing.
//!
//! **Who is asking is bound here.** What comes in through the window is the
//! user's: every command passes [`Actor::User`], and nothing in a request
//! can say otherwise. The Driver's requests come in elsewhere and are bound
//! to the Driver there; a task's view is not reachable from there at all.
//!
//! **Nothing is decided here.** A command asks the area and passes its
//! answer on in a shape the window reads. An answer that carries a warning
//! keeps the outcome and the warning apart: a file that was saved is told
//! as saved, with what did not follow beside it.
//!
//! A task's view is typed into, resized and read through the session
//! terminal's own commands and events, under the key the opening returns:
//! a view is one of the app's terminals.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use serde::Serialize;
use specta::Type;
use tokio::sync::broadcast;

use crate::core::AppState as CoreAppState;
use crate::native::archive::ShelvedView;
use crate::native::area::{Changed, Config, LimitRefused, Native, NativeHandle, Started, TaskPage};
use crate::native::board::{Board, NativeProjectView, ProjectPauseView, ProjectResumeView, TaskDetail};
use crate::native::handle::{Admitted, Ended, Ends, ExitWord, Handle, Standing};
use crate::native::library::{self, Library, PushKind, PushSeen};
use crate::native::deferred::Cancelled;
use crate::native::runner::{Actor, Report, SentAgain, State};
use crate::native::tasks::{Created, FileRead, Logged, Marked, Synced};
use crate::native::view::Opened;
use crate::native::watch::Health;
use crate::meeting::web::SearchFn;
use crate::tauri_cmd::error::AppError;
use crate::tauri_cmd::native_driver::forward_driver_changes;
use crate::tauri_events::{NativeChanged, NativeDriverChanged};

/// What an operation did.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct ReportView {
    /// The operation's row, when one was written.
    pub op: Option<i64>,
    pub run: Option<i64>,
    /// `succeeded`; `failed` (it did not do what was asked); `unknown` (what
    /// became of it is not known, and it is not repeated by itself); or
    /// `nothing` (there was nothing to do). The word alone promises nothing
    /// more: a stop that failed may have put the task on hold or closed its
    /// view, and something that was given up may still arrive. What was
    /// left, and whether asking again makes sense, is in `code` and `text`.
    pub state: String,
    /// One fixed word for the outcome.
    pub code: String,
    /// The outcome in words. Shown as it is.
    pub text: String,
}

/// What became of a line for a task's log.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct LogLineView {
    /// Whether the line is in the task's file.
    pub written: bool,
    /// The library's own account of the write, whole, when the line was
    /// written: what was changed, whether it was versioned and under which
    /// snapshot, and what did not follow.
    pub account: Option<String>,
    /// Why it is not, when it is not. It is not tried again by itself: a
    /// write that broke off may have landed.
    pub why_not: Option<String>,
    /// Set when the file was saved and the library's index did not take it
    /// up: what to do about it.
    pub warning: Option<String>,
}

/// A task that was made.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct CreatedView {
    pub task: i64,
    pub number: i64,
    pub path: String,
    /// The library's own account of the write, whole: what was written,
    /// whether it was versioned and under which snapshot, and what did not
    /// follow. The last push of the library says nothing about this file;
    /// this does.
    pub account: String,
    /// Set when the task's file was saved and the library's index did not
    /// take it up: what to do about it.
    pub warning: Option<String>,
}

/// A task's status after it was said, and what became of the line for it.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct MarkedView {
    pub status: String,
    /// `null` when the task had the status already: nothing was noted.
    pub log: Option<LogLineView>,
    /// The task was archived, and this change of its status took it out of
    /// the archive.
    pub unarchived: bool,
    /// What became of the task's session when this change dropped the task
    /// (it is told to stop then), in words. `null` when nothing was asked of
    /// a session.
    pub session: Option<String>,
}

/// What became of a start.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct TaskStartedView {
    pub report: ReportView,
    /// `null` when no start was made.
    pub log: Option<LogLineView>,
    /// A client in the view of the task's last session that has still not
    /// ended, in words.
    pub left_over: Option<String>,
    /// The start request it waits as, when the start waits for room
    /// (`report.state` is `waiting`).
    pub request: Option<i64>,
}

/// A message that was saved for a task's session, and what became of
/// sending it on. The message is saved whatever `report` says.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct FollowUpView {
    pub tag: String,
    pub report: ReportView,
}

/// What became of sending a message again.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SentAgainView {
    /// The old message is closed, and its text waits again under `tag`, in
    /// the old message's place. It is saved whatever `report` says.
    Queued { tag: String, report: ReportView },
    /// The run the message was for is over: nothing was queued. Its text,
    /// for a new message to the session the task has now.
    RunOver { text: String },
}

/// A file under `tasks/` that is no usable task file, or could not be read.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct FileProblemView {
    pub path: String,
    pub why: String,
}

/// What a look at a project's task files found.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct LookView {
    pub problems: Vec<FileProblemView>,
    /// Whether every file under `tasks/` was read. After a look that was not
    /// whole, nothing is said to be gone and no problem is cleared.
    pub complete: bool,
}

/// A task's file as it is now.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct TaskFileView {
    pub path: String,
    pub source: Option<String>,
    pub brief: String,
    pub decisions: String,
    pub log: String,
}

/// One task for its page: what the area's database holds of it, and its
/// file as it is at this moment. The two are read one after the other; the
/// file can be newer.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct TaskPageView {
    pub detail: TaskDetail,
    pub file: Option<TaskFileView>,
    /// Why the file is not shown, when it is not.
    pub file_problem: Option<String>,
}

/// What became of opening a task's session in a terminal.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ViewOpenView {
    Opened {
        /// The terminal's key: what the terminal commands and events name.
        key: String,
        run: i64,
        /// This opening's number: what closing it names.
        view: u64,
        /// Base64 of what the terminal has printed so far.
        snapshot_b64: String,
        /// Where the snapshot ends in the terminal's output: the count of
        /// bytes a `terminal:output` event's `start` is given in.
        end: u64,
        /// Which terminal this is, among all the app has made in this run:
        /// what a `terminal:output` event's `terminal` names.
        terminal: u64,
        cols: u16,
        rows: u16,
        /// The session had no process: opening it has woken it.
        wakes: bool,
    },
    /// The runner's refusal, or what it wrote for a terminal that could not
    /// be made.
    Refused { report: ReportView },
}

/// How the watcher is doing.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct WatcherView {
    pub looked_at: Option<String>,
    /// Whether its last look could read Claude Code's list. `null` when it
    /// had no reason to read it.
    pub list_readable: Option<bool>,
    pub trouble: Option<String>,
}

/// What the last attempt to push the WHOLE library to its remote came to,
/// in this run of the app. It is the library's: of any project's write, and
/// of the classic sessions' too. It says nothing about one file.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct LibraryPushView {
    pub at: String,
    /// `pushed`, `up_to_date`, `no_remote` (the library is kept on this
    /// computer only), `refused` (a credential-shaped file is tracked in
    /// it), `failed`, or `broke` (what became of the attempt is not known).
    pub kind: String,
    pub summary: String,
}

/// Where the native area stands, for whoever shows that it is at work.
#[derive(Debug, Clone, Serialize, Type, PartialEq, Eq)]
pub struct NativeHealthView {
    /// `starting`, `ready`, `unavailable`, `closing` or `closed`.
    pub standing: String,
    /// Why the area is unavailable; or, once it is closed, how its end went.
    pub note: Option<String>,
    /// `null` unless the area is ready.
    pub watcher: Option<WatcherView>,
    /// `null` when no push has been tried in this run of the app (which is
    /// not "everything is pushed"), and when the area is not ready.
    pub library_push: Option<LibraryPushView>,
    /// What came of an end that was finished after the app had stopped
    /// waiting for it, when there was one.
    pub late_end: Option<String>,
}

impl From<Report> for ReportView {
    fn from(report: Report) -> Self {
        let state = match report.state {
            State::Succeeded => "succeeded",
            State::Failed => "failed",
            State::Unknown => "unknown",
            State::Nothing => "nothing",
            State::Waiting => "waiting",
        };
        Self { op: report.op, run: report.run, state: state.to_string(), code: report.code.to_string(), text: report.text }
    }
}

/// The warning for a write whose account says the index did not follow.
fn index_warning(said: &str) -> Option<String> {
    library::not_indexed(said).then(|| library::NOT_INDEXED_ADVICE.to_string())
}

fn log_line(logged: Logged) -> LogLineView {
    match logged {
        Logged::Written(said) => LogLineView { written: true, warning: index_warning(&said), account: Some(said), why_not: None },
        Logged::NotWritten(why) => LogLineView { written: false, account: None, why_not: Some(why), warning: None },
    }
}

impl From<Created> for CreatedView {
    fn from(made: Created) -> Self {
        Self { task: made.task, number: made.number, path: made.path, warning: index_warning(&made.said), account: made.said }
    }
}

impl From<Marked> for MarkedView {
    fn from(marked: Marked) -> Self {
        Self { status: marked.status, log: marked.logged.map(log_line), unarchived: marked.unarchived, session: marked.session }
    }
}

impl From<Started> for TaskStartedView {
    fn from(started: Started) -> Self {
        Self { report: started.report.into(), log: started.logged.map(log_line), left_over: started.left_over, request: started.request }
    }
}

impl From<SentAgain> for SentAgainView {
    fn from(sent: SentAgain) -> Self {
        match sent {
            SentAgain::Queued { tag, report } => Self::Queued { tag, report: report.into() },
            SentAgain::RunOver { text } => Self::RunOver { text },
        }
    }
}

impl From<Synced> for LookView {
    fn from(found: Synced) -> Self {
        Self { problems: found.problems.into_iter().map(|(path, why)| FileProblemView { path, why }).collect(), complete: found.complete }
    }
}

impl From<FileRead> for TaskFileView {
    fn from(file: FileRead) -> Self {
        Self { path: file.path, source: file.source, brief: file.brief, decisions: file.decisions, log: file.log }
    }
}

impl From<TaskPage> for TaskPageView {
    fn from(page: TaskPage) -> Self {
        Self { detail: page.detail, file: page.file.map(Into::into), file_problem: page.file_problem }
    }
}

impl From<Result<Opened, Report>> for ViewOpenView {
    fn from(opened: Result<Opened, Report>) -> Self {
        match opened {
            Ok(opened) => Self::Opened {
                key: opened.key,
                run: opened.run,
                view: opened.view,
                snapshot_b64: base64::engine::general_purpose::STANDARD.encode(opened.snapshot),
                end: opened.end,
                terminal: opened.terminal,
                cols: opened.cols,
                rows: opened.rows,
                wakes: opened.wakes,
            },
            Err(report) => Self::Refused { report: report.into() },
        }
    }
}

/// How an end went, in words. `None` when it ended whole and left nothing
/// to say.
fn ended_note(ended: Ended) -> Option<String> {
    match ended {
        Ended::Clean(left) if left.is_empty() => None,
        Ended::Clean(left) => Some(format!("it ended, and left as it was: {}", left.join("; "))),
        Ended::Incomplete(why) => Some(format!("not all of it is known to have ended: {why}")),
    }
}

/// Where the area stands, in the window's words.
fn health_view(standing: Standing, late_end: Option<Ended>, watcher: Option<Health>, push: Option<PushSeen>) -> NativeHealthView {
    let (standing, note) = match standing {
        Standing::Starting => ("starting", None),
        Standing::Ready => ("ready", None),
        Standing::Unavailable(why) => ("unavailable", Some(why)),
        Standing::Closing => ("closing", None),
        Standing::Closed(ended) => ("closed", ended_note(ended)),
    };
    let library_push = push.map(|push| {
        let kind = match push.kind {
            PushKind::Pushed => "pushed",
            PushKind::UpToDate => "up_to_date",
            PushKind::NoRemote => "no_remote",
            PushKind::Refused => "refused",
            PushKind::Failed => "failed",
            PushKind::Broke => "broke",
        };
        LibraryPushView { at: push.at, kind: kind.to_string(), summary: push.summary }
    });
    NativeHealthView {
        standing: standing.to_string(),
        note,
        watcher: watcher.map(|watcher| WatcherView { looked_at: watcher.looked_at, list_readable: watcher.list_readable, trouble: watcher.trouble }),
        library_push,
        // A late end that left nothing to say is still said: that it came is the news.
        late_end: late_end.map(|ended| ended_note(ended).unwrap_or_else(|| "it ended whole, after the app had stopped waiting for it".to_string())),
    }
}

/// Pass what the area says has changed on to the window, until the area is
/// gone: `emit` is called once for each change. When more changes came than
/// were kept, one "of any project" is passed on in their place.
pub fn forward_changes(mut changes: broadcast::Receiver<Changed>, emit: impl Fn(NativeChanged) + Send + 'static) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            match changes.recv().await {
                Ok(change) => emit(NativeChanged { project: change.project }),
                Err(broadcast::error::RecvError::Lagged(_)) => emit(NativeChanged { project: None }),
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    })
}

/// Pass each change of where the area stands on to the window, as a change
/// "of any project": the window reads the area's health again. This is how
/// a start that failed reaches the window, which has no area to hear from.
/// It holds the receiver only, and ends when the area's owner is gone.
pub fn forward_standing(mut changes: tokio::sync::watch::Receiver<u64>, emit: impl Fn(NativeChanged) + Send + 'static) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while changes.changed().await.is_ok() {
            emit(NativeChanged { project: None });
        }
    })
}

/// Start the native area with the app, on the runtime this is called in.
/// The area's own start runs by itself and is counted by its owner; what
/// the area says has changed, and each change of where it stands, are
/// passed on through `emit`, and what changes of the projects' Drivers
/// through `emit_driver`. No passing on holds the area: each holds a
/// receiver, and ends with what it listens to.
///
/// `search` is the app's own web search, for the Drivers' `web_search`
/// tool: without it that tool says that it is not to be had.
pub fn start(
    native: &Arc<NativeHandle>,
    core: &Arc<CoreAppState>,
    search: Option<SearchFn>,
    emit: impl Fn(NativeChanged) + Send + Sync + 'static,
    emit_driver: impl Fn(NativeDriverChanged) + Send + Sync + 'static,
) {
    let emit = Arc::new(emit);
    forward_standing(native.standing_changes(), {
        let emit = Arc::clone(&emit);
        move |change| emit(change)
    });
    let (local_dir, bridge, terminals) = (core.paths.local_dir.clone(), Arc::clone(&core.bridge), Arc::clone(&core.terminals));
    // The area is told who owns it: what a Driver's tools ask of the area goes in through
    // this owner, like a command of the window's. Held weakly, for the area is the owner's.
    let owner = Arc::downgrade(native);
    native.begin(move |wanted| async move {
        let exe = std::env::current_exe().map_err(|failed| format!("where the bot-hq program is could not be told: {failed}"))?;
        let home = crate::paths::home_dir().map_err(|failed| format!("the home folder could not be told: {failed:#}"))?;
        // A turn's end the planner tells of is said to the bridge too, for controllers' watches.
        let journal = Arc::clone(&bridge);
        let mut config = Config::real(local_dir, exe, home, Library::new(bridge), terminals, owner, search);
        config.turn_ends = Some(Arc::new(move |seen| journal.native_turn_end(seen)));
        let area = Native::bring_up(config, wanted.clone()).await?;
        // Not for an app that is closing meanwhile: what was built is then the closing's to end.
        if wanted.still() {
            forward_changes(area.changes(), move |change| emit(change));
            if let Some(changes) = area.driver_changes() {
                forward_driver_changes(changes, emit_driver);
            }
        }
        Ok(area)
    });
}

/// How long the app's exit gives the native area to end.
pub const EXIT_BUDGET: Duration = Duration::from_secs(6);

/// What the app's event loop does with the area at one of its events: at
/// `Exit`, and at nothing else, the area is seen out within `budget`, and
/// how that went is put in the app's log. `None`: it was no exit, and
/// nothing was done.
///
/// For the synchronous callback of the app's run only. It blocks on `rt`,
/// which a task of the runtime itself must never do: whoever ends the app
/// from such a task (a signal) awaits [`see_out_on_signal`].
pub fn see_out_at_exit<A: Ends>(rt: &tokio::runtime::Handle, native: &Arc<Handle<A>>, event: &tauri::RunEvent, budget: Duration) -> Option<ExitWord> {
    if !matches!(event, tauri::RunEvent::Exit) {
        return None;
    }
    let word = rt.block_on(native.see_out(budget));
    log_exit(&word);
    Some(word)
}

/// The same, for a task of the runtime that ends the app on a signal:
/// awaited there, on the same owner.
pub async fn see_out_on_signal<A: Ends>(native: &Arc<Handle<A>>, budget: Duration) -> ExitWord {
    let word = native.see_out(budget).await;
    log_exit(&word);
    word
}

/// How the area's end went, in the app's log: a warning unless all of it is
/// known to have ended.
fn log_exit(word: &ExitWord) {
    if word.whole {
        tracing::info!("{}", word.text);
    } else {
        tracing::warn!("{}", word.text);
    }
}

/// What the menu bar's line needs of the area at this moment: where it
/// stands, and what `checked` reads of it when it is ready (the watcher's
/// last look).
///
/// Nothing of the area is held once this has returned. Whoever shows the
/// line may then wait for the app's main thread, and at the app's exit that
/// thread waits for the area's end, which waits for every command that is
/// still let in. So the reading is let in, reads, and is counted out again
/// before anything is shown.
pub fn tasks_now<A: Ends>(native: &Handle<A>, checked: impl FnOnce(&A) -> Health, drivers: impl FnOnce(&A) -> Option<crate::menu_bar::DriversNow>) -> crate::menu_bar::Tasks {
    use crate::menu_bar::{Checked, Standing as Stands, Tasks};
    let standing = match native.standing() {
        Standing::Starting => Stands::Starting,
        Standing::Ready => Stands::Ready,
        Standing::Unavailable(why) => Stands::Unavailable(why),
        Standing::Closing | Standing::Closed(_) => Stands::Closing,
    };
    // One letting in for both readings: neither waits, and neither keeps anything.
    let read = native.admit().ok().map(|area| (checked(&area), drivers(&area)));
    let (health, drivers) = match read {
        Some((health, drivers)) => (Some(health), drivers),
        None => (None, None),
    };
    Tasks { standing, checked: health.map(|health| Checked { at: health.looked_at, list_readable: health.list_readable, trouble: health.trouble }), drivers }
}

/// Let a command in, or say why not.
fn admitted(handle: &NativeHandle) -> Result<Admitted<Native>, AppError> {
    handle.admit().map_err(|not_now| AppError::Internal(not_now.to_string()))
}

/// Where the native area stands: whether it is there, how its watcher is
/// doing, and what the library's last push came to. Always answered, also
/// while the area is starting, unavailable or closing.
#[tauri::command]
#[specta::specta]
pub async fn native_health(native: tauri::State<'_, Arc<NativeHandle>>) -> Result<NativeHealthView, AppError> {
    Ok(health_now(&native))
}

/// [`native_health`]'s answer, for whoever holds the area's owner.
pub(crate) fn health_now(native: &NativeHandle) -> NativeHealthView {
    let (watcher, push) = match native.admit() {
        Ok(area) => (Some(area.health()), area.library_push()),
        Err(_) => (None, None),
    };
    health_view(native.standing(), native.late_end(), watcher, push)
}

/// The projects that are enabled for native tasks.
#[tauri::command]
#[specta::specta]
pub async fn native_projects(native: tauri::State<'_, Arc<NativeHandle>>) -> Result<Vec<NativeProjectView>, AppError> {
    let area = admitted(&native)?;
    Ok(area.projects().await?)
}

/// Enable a project for native tasks: its native checkout is made from the
/// remote of the repository bot-hq keeps for the project. The repository is
/// read from the project's own row, never taken from the request.
#[tauri::command]
#[specta::specta]
pub async fn native_project_enable(core: tauri::State<'_, Arc<CoreAppState>>, native: tauri::State<'_, Arc<NativeHandle>>, project: String) -> Result<(), AppError> {
    let row = core.storage.get_project(&project).await?.ok_or_else(|| AppError::NotFound(format!("project {project}")))?;
    let repo = row.working_repo_path.filter(|path| !path.trim().is_empty()).ok_or_else(|| AppError::Validation(format!("the project `{project}` has no repository set")))?;
    let area = admitted(&native)?;
    Ok(area.enable(&project, Path::new(&repo)).await?)
}

/// Say what a project's tasks are told about git. Nothing, when `rule` is
/// blank.
#[tauri::command]
#[specta::specta]
pub async fn native_project_set_git_rule(native: tauri::State<'_, Arc<NativeHandle>>, project: String, rule: String) -> Result<(), AppError> {
    let area = admitted(&native)?;
    Ok(area.set_git_rule(&project, &rule).await?)
}

/// Say how many of a project's tasks may run at once: from 1 to 12.
/// Lowering it stops nothing.
///
/// A number outside that, and a project that is not enabled, are answered
/// with a refusal ([`limit_refused`]). Any other failure says nothing of
/// what was written.
#[tauri::command]
#[specta::specta]
pub async fn native_project_set_max_running(native: tauri::State<'_, Arc<NativeHandle>>, project: String, most: i64) -> Result<(), AppError> {
    let area = admitted(&native)?;
    area.set_max_running(&project, most).await?.map_err(limit_refused)
}

/// Pause a project: nothing in it is started, woken or handed a message
/// until it is resumed, and every session of its tasks that is alive is
/// told to stop. It interrupts turns and ends commands those sessions have
/// running. The answer names each task's session and what became of it.
#[tauri::command]
#[specta::specta]
pub async fn native_project_pause(native: tauri::State<'_, Arc<NativeHandle>>, project: String) -> Result<ProjectPauseView, AppError> {
    let area = admitted(&native)?;
    Ok(area.pause_project(&project, Actor::User).await?)
}

/// Take a project's pause off and continue the sessions it interrupted.
#[tauri::command]
#[specta::specta]
pub async fn native_project_resume(native: tauri::State<'_, Arc<NativeHandle>>, project: String) -> Result<ProjectResumeView, AppError> {
    let area = admitted(&native)?;
    Ok(area.resume_project(&project, Actor::User).await?)
}

/// Pause every enabled project. One that is paused already keeps its own
/// pause and is looked at again: the answer is of every enabled project.
#[tauri::command]
#[specta::specta]
pub async fn native_pause_all(native: tauri::State<'_, Arc<NativeHandle>>) -> Result<Vec<ProjectPauseView>, AppError> {
    let area = admitted(&native)?;
    Ok(area.pause_all().await?)
}

/// Resume every project that was paused with "pause all".
#[tauri::command]
#[specta::specta]
pub async fn native_resume_all(native: tauri::State<'_, Arc<NativeHandle>>) -> Result<Vec<ProjectResumeView>, AppError> {
    let area = admitted(&native)?;
    Ok(area.resume_all().await?)
}

/// A limit that was refused, as the window is told it: nothing was changed.
/// The window reads that from the error's kind, and takes every other kind
/// as "not known whether it was saved".
fn limit_refused(refused: LimitRefused) -> AppError {
    AppError::Validation(format!("{}. Nothing was changed.", refused.0))
}

/// Look at the project's task files again: a file under `tasks/` is a task
/// by being there.
#[tauri::command]
#[specta::specta]
pub async fn native_project_look(native: tauri::State<'_, Arc<NativeHandle>>, project: String) -> Result<LookView, AppError> {
    let area = admitted(&native)?;
    Ok(area.look(&project).await?.into())
}

/// A project's tasks as they stand.
#[tauri::command]
#[specta::specta]
pub async fn native_tasks(native: tauri::State<'_, Arc<NativeHandle>>, project: String) -> Result<Board, AppError> {
    let area = admitted(&native)?;
    area.board(&project).await?.ok_or_else(|| AppError::NotFound(format!("the project `{project}` is not enabled for native tasks")))
}

/// Make a new task in the project: its file, and its row as an idea.
#[tauri::command]
#[specta::specta]
pub async fn native_task_create(native: tauri::State<'_, Arc<NativeHandle>>, project: String, title: String, source: Option<String>, brief: String) -> Result<CreatedView, AppError> {
    let area = admitted(&native)?;
    Ok(area.create(&project, &title, source.as_deref(), &brief, Actor::User).await?.into())
}

/// One task for its page.
#[tauri::command]
#[specta::specta]
pub async fn native_task_detail(native: tauri::State<'_, Arc<NativeHandle>>, task: i64) -> Result<TaskPageView, AppError> {
    let area = admitted(&native)?;
    Ok(area.page(task).await?.ok_or_else(|| AppError::NotFound(format!("task {task}")))?.into())
}

/// Say what a task is now: an `idea`, `agreed`, `done` or `dropped`.
#[tauri::command]
#[specta::specta]
pub async fn native_task_set_status(native: tauri::State<'_, Arc<NativeHandle>>, task: i64, status: String) -> Result<MarkedView, AppError> {
    let area = admitted(&native)?;
    Ok(area.mark(task, &status, Actor::User).await?.into())
}

/// Archive a done task of the project: organization only. The task is named
/// with the project the window shows it under, and a task of another project
/// is answered as one that is not there. A task that is not done is refused
/// (`not_done`), and one that is archived already is left as it is
/// (`already_archived`): in both, nothing was changed.
#[tauri::command]
#[specta::specta]
pub async fn native_task_archive(native: tauri::State<'_, Arc<NativeHandle>>, project: String, task: i64) -> Result<ShelvedView, AppError> {
    let area = admitted(&native)?;
    Ok(area.archive(&project, task, Actor::User).await?)
}

/// Restore an archived task of the project: the same task, done, among the
/// planner's tasks again. One that is not archived is left as it is
/// (`not_archived`).
#[tauri::command]
#[specta::specta]
pub async fn native_task_restore(native: tauri::State<'_, Arc<NativeHandle>>, project: String, task: i64) -> Result<ShelvedView, AppError> {
    let area = admitted(&native)?;
    Ok(area.restore(&project, task, Actor::User).await?)
}

/// Start the task's session, from its file as it is now. When the project
/// has no room for it now (its limit is reached, or its checkout is taken),
/// the start waits for room as a start request instead of being refused,
/// and is launched when there is room unless it is cancelled first
/// ([`Native::start_asked`]).
#[tauri::command]
#[specta::specta]
pub async fn native_task_start(native: tauri::State<'_, Arc<NativeHandle>>, task: i64, failure: Option<i64>) -> Result<TaskStartedView, AppError> {
    let area = admitted(&native)?;
    Ok(area.start_asked(task, Actor::User, Default::default(), failure).await?.into())
}

/// What became of the word to cancel a start that waits for room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
pub struct StartCancelView {
    /// Whether it was cancelled now: nothing was or will be launched for it.
    pub cancelled: bool,
    /// When it was not: the request's state now (`claimed`, `uncertain`,
    /// `settled` or `cancelled`). A claimed start is not undone.
    pub state: Option<String>,
    pub text: String,
}

/// Cancel a start request of `project` that waits for room. A request of
/// another project is not found.
#[tauri::command]
#[specta::specta]
pub async fn native_start_request_cancel(native: tauri::State<'_, Arc<NativeHandle>>, project: String, request: i64) -> Result<StartCancelView, AppError> {
    let area = admitted(&native)?;
    let view = match area.cancel_start(&project, request, Actor::User).await? {
        Cancelled::Done => StartCancelView { cancelled: true, state: Some("cancelled".into()), text: format!("Start request {request} is cancelled: nothing was launched for it, and nothing will be.") },
        Cancelled::NotWaiting(state) => {
            let text = match state.as_str() {
                "claimed" | "uncertain" => format!("Start request {request} was already claimed: its launch may be under way and is not undone. The task shows what came of it."),
                _ => format!("Start request {request} no longer waits ({state}): nothing was changed."),
            };
            StartCancelView { cancelled: false, state: Some(state), text }
        }
        Cancelled::NotFound => return Err(AppError::NotFound(format!("start request {request} of `{project}`"))),
        Cancelled::NotTheDrivers => return Err(AppError::Unauthorized("only the Driver's own start requests are the Driver's to cancel".into())),
    };
    Ok(view)
}

/// Send the task's session a message. It is saved first; the answer says
/// what became of sending it on.
///
/// `run` is the run whose session the message was written for: the one the
/// window showed. When the task has another run by then, the message is not
/// saved, and the answer is an error that says so.
#[tauri::command]
#[specta::specta]
pub async fn native_task_follow_up(native: tauri::State<'_, Arc<NativeHandle>>, task: i64, run: Option<i64>, text: String) -> Result<FollowUpView, AppError> {
    let area = admitted(&native)?;
    let (tag, report) = area.follow_up(task, run, &text, Actor::User).await?;
    Ok(FollowUpView { tag, report: report.into() })
}

/// Put the task on hold, or take it off: while it is on hold none of its
/// messages is delivered.
#[tauri::command]
#[specta::specta]
pub async fn native_task_hold(native: tauri::State<'_, Arc<NativeHandle>>, task: i64, on: bool) -> Result<(), AppError> {
    let area = admitted(&native)?;
    Ok(area.hold(task, on, Actor::User).await?)
}

/// Stop the task's session now, and wake it with its waiting message.
///
/// `run`, here and for a stop, a removal, a giving up and a terminal's
/// opening: the run the user asked this of, as the window showed it at the
/// click. It is compared with the task's run once the request has the task
/// to itself; when that is another run, or none, nothing is done and the
/// answer's code is `run_changed`.
#[tauri::command]
#[specta::specta]
pub async fn native_task_deliver_now(native: tauri::State<'_, Arc<NativeHandle>>, task: i64, run: Option<i64>) -> Result<ReportView, AppError> {
    let area = admitted(&native)?;
    Ok(area.deliver_now(task, run, Actor::User).await?.into())
}

/// Stop the task's session. The task is put on hold.
#[tauri::command]
#[specta::specta]
pub async fn native_task_stop(native: tauri::State<'_, Arc<NativeHandle>>, task: i64, run: Option<i64>) -> Result<ReportView, AppError> {
    let area = admitted(&native)?;
    Ok(area.stop(task, run, Actor::User).await?.into())
}

/// Remove the task's session. `discard` is Claude Code's own word for
/// throwing away work that was not pushed: given only on the user's second,
/// explicit asking.
#[tauri::command]
#[specta::specta]
pub async fn native_task_remove(native: tauri::State<'_, Arc<NativeHandle>>, task: i64, run: Option<i64>, discard: Option<String>) -> Result<ReportView, AppError> {
    let area = admitted(&native)?;
    Ok(area.remove(task, run, Actor::User, discard.as_deref()).await?.into())
}

/// Give up what was begun for the task and is not settled.
#[tauri::command]
#[specta::specta]
pub async fn native_task_release(native: tauri::State<'_, Arc<NativeHandle>>, task: i64, run: Option<i64>) -> Result<ReportView, AppError> {
    let area = admitted(&native)?;
    Ok(area.release(task, run, Actor::User).await?.into())
}

/// Send again a message whose arrival was never seen.
#[tauri::command]
#[specta::specta]
pub async fn native_follow_up_send_again(native: tauri::State<'_, Arc<NativeHandle>>, tag: String) -> Result<SentAgainView, AppError> {
    let area = admitted(&native)?;
    Ok(area.send_again(&tag, Actor::User).await?.into())
}

/// Drop a message that still waits, or whose arrival was never seen.
/// `false`: nothing was dropped (it has left, has arrived, or was dropped
/// before).
#[tauri::command]
#[specta::specta]
pub async fn native_follow_up_cancel(native: tauri::State<'_, Arc<NativeHandle>>, tag: String) -> Result<bool, AppError> {
    let area = admitted(&native)?;
    Ok(area.cancel(&tag, Actor::User).await?)
}

pub(crate) fn setup_terminal_key(attempt: &str) -> Result<String, AppError> {
    let id = uuid::Uuid::parse_str(attempt).map_err(|_| AppError::Validation("invalid setup attempt".into()))?;
    Ok(format!("native:checkout-trust:{id}"))
}

/// Open Claude's own interactive workspace trust prompt. The checkout and
/// executable come from the host, and only the user types in this terminal.
#[tauri::command]
#[specta::specta]
pub async fn native_checkout_trust_open(app: tauri::AppHandle, core: tauri::State<'_, Arc<CoreAppState>>,
    native: tauri::State<'_, Arc<NativeHandle>>, project: String, task: i64, failure: i64, attempt: String)
    -> Result<crate::tauri_cmd::terminal::TerminalOpenView, AppError> {
    checkout_trust_open(Arc::clone(&core.terminals),&native,Some(app),&project,Some((task,failure)),&attempt,std::env::vars_os().collect::<Vec<_>>()).await
}

/// Project preparation opens the native prompt without making a task.
#[tauri::command]
#[specta::specta]
pub async fn native_project_setup_open(app: tauri::AppHandle, core: tauri::State<'_, Arc<CoreAppState>>,
    native: tauri::State<'_, Arc<NativeHandle>>, project: String, attempt: String)
    -> Result<crate::tauri_cmd::terminal::TerminalOpenView, AppError> {
    checkout_trust_open(Arc::clone(&core.terminals), &native, Some(app), &project, None, &attempt,
        std::env::vars_os().collect::<Vec<_>>()).await
}

pub async fn checkout_trust_open(registry: Arc<crate::core::terminal::TerminalRegistry>, native: &NativeHandle,
    app: Option<tauri::AppHandle>, project: &str, blocked: Option<(i64,i64)>, attempt: &str,
    env: impl IntoIterator<Item=(std::ffi::OsString,std::ffi::OsString)>)
    -> Result<crate::tauri_cmd::terminal::TerminalOpenView, AppError> {
    let key = setup_terminal_key(&attempt)?;
    let area = admitted(&native)?;
    let _activation = area.runner.one_activation_in(project).await;
    // Whoever asked on a controller's behalf may have lost the word to while this waited.
    crate::native::asked::still().await.map_err(|refused| AppError::Unauthorized(format!("{refused:#}")))?;
    if area.runner.setup_live(project) {
        return Err(AppError::Conflict("Checkout setup is already open for this project.".into()));
    }
    let board = area.board(&project).await?.ok_or_else(|| AppError::NotFound("project unavailable".into()))?;
    if blocked.is_some_and(|(task,failure)| !board.tasks.iter().any(|t| t.id == task && t.trust_failure == Some(failure) && t.run.is_none())) {
        return Err(AppError::Conflict("this task no longer has that checkout trust failure".into()));
    }
    area.runner.check_setup_location(project).await?;
    let checkout = Path::new(&board.project.checkout_path);
    let metadata = std::fs::symlink_metadata(checkout).map_err(|_| AppError::Conflict("registered checkout is missing".into()))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(AppError::Conflict("registered checkout is no longer its original directory".into()));
    }
    let mut command = portable_pty::CommandBuilder::new("claude");
    command.env_clear();
    for (name,value) in crate::native::claude_cli::task_env(env) { command.env(name,value); }
    let (terminal, _) = registry.ensure_command(&key, command, Some(board.project.checkout_path.into()), app).await?;
    area.runner.remember_setup(project,Arc::clone(&terminal));
    let runner=Arc::downgrade(&area.runner);
    let project_name=project.to_owned();
    let owned=Arc::clone(&terminal);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _=owned.wait_dead()=>break,
                _=tokio::time::sleep(Duration::from_secs(5))=>{
                    match runner.upgrade() {
                        Some(r)=>r.expire_setup(&project_name,owned.id()),
                        None=>owned.kill(),
                    }
                }
            }
        }
        if let Some(r)=runner.upgrade() {r.forget_setup(&project_name,owned.id());}
        registry.end_same(&key,&owned).await;
    });
    Ok(terminal.shown().into())
}

#[tauri::command]
#[specta::specta]
pub async fn native_checkout_trust_ping(native:tauri::State<'_,Arc<NativeHandle>>, project:String, terminal:u64)->Result<bool,AppError> {
    Ok(admitted(&native)?.runner.setup_ping(&project,terminal))
}

#[tauri::command]
#[specta::specta]
pub async fn native_checkout_trust_close(core: tauri::State<'_, Arc<CoreAppState>>, attempt: String, terminal: u64) -> Result<(), AppError> {
    let key = setup_terminal_key(&attempt)?;
    if let Some(found) = core.terminals.get_any(&key).await {
        if found.id() == terminal {
            if !found.is_dead() { found.kill(); }
            tokio::time::timeout(Duration::from_secs(5),found.wait_dead()).await
                .map_err(|_| AppError::Conflict("checkout setup has not exited yet; retry closing it".into()))?;
            core.terminals.end_same(&key,&found).await;
        }
    }
    Ok(())
}

/// Open the task's session in a terminal: the session of `run`, and of no
/// other run the task may have by then (an opening can wake a session). The
/// window always says which run: a click that names none opens nothing.
#[tauri::command]
#[specta::specta]
pub async fn native_task_view_open(app: tauri::AppHandle, native: tauri::State<'_, Arc<NativeHandle>>, task: i64, run: i64) -> Result<ViewOpenView, AppError> {
    let area = admitted(&native)?;
    Ok(area.view_open(task, Some(run), Some(app)).await?.into())
}

/// Close a view of the task. `false`: that view was not the task's newest,
/// and nothing was closed.
#[tauri::command]
#[specta::specta]
pub async fn native_task_view_close(native: tauri::State<'_, Arc<NativeHandle>>, task: i64, view: u64) -> Result<bool, AppError> {
    let area = admitted(&native)?;
    Ok(area.view_close(task, view).await?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::board::TaskView;
    use serde_json::json;

    fn report(state: State, code: &'static str) -> Report {
        Report { op: Some(4), run: Some(2), state, code, text: "in words".into() }
    }

    /// An operation's answer, in the words the window reads.
    #[test]
    fn a_report_is_passed_on_with_its_state_in_a_word() {
        for (state, word) in [(State::Succeeded, "succeeded"), (State::Failed, "failed"), (State::Unknown, "unknown"), (State::Nothing, "nothing")] {
            let view = ReportView::from(report(state, "started"));
            assert_eq!(serde_json::to_value(&view).unwrap(), json!({"op": 4, "run": 2, "state": word, "code": "started", "text": "in words"}));
        }
    }

    /// A file that was saved is told as saved. What did not follow (the
    /// library's index) stands beside it as a warning, with what to do; a
    /// line that was not written is told with why, and is not a warning.
    #[test]
    fn a_saved_file_the_index_missed_is_saved_with_a_warning_beside_it() {
        let mark = "written but NOT indexed";
        // The library's own account of a write says more than whether the index followed: here,
        // that the write could not be versioned. It is passed on whole.
        let plain = "created 'tasks/001-a.md' (12 lines) — NO SNAPSHOT TAKEN (git is not there): the write is on disk but unversioned".to_string();
        let missed = format!("{mark}: created 'tasks/001-a.md' — snapshot 1a2b3c4. Indexing failed: the index is locked.");
        assert_eq!(index_warning(&plain), None);
        assert_eq!(index_warning(&missed).as_deref(), Some(library::NOT_INDEXED_ADVICE));

        let made = CreatedView::from(Created { task: 7, number: 3, path: "tasks/003-a.md".into(), said: missed.clone() });
        assert_eq!(serde_json::to_value(&made).unwrap(), json!({"task": 7, "number": 3, "path": "tasks/003-a.md", "account": missed, "warning": library::NOT_INDEXED_ADVICE}));
        let unversioned = CreatedView::from(Created { task: 7, number: 3, path: "tasks/003-a.md".into(), said: plain.clone() });
        assert_eq!((unversioned.account.as_str(), unversioned.warning), (plain.as_str(), None));

        assert_eq!(log_line(Logged::Written(plain.clone())), LogLineView { written: true, account: Some(plain), why_not: None, warning: None });
        assert_eq!(log_line(Logged::Written(missed.clone())), LogLineView { written: true, account: Some(missed), why_not: None, warning: Some(library::NOT_INDEXED_ADVICE.into()) });
        assert_eq!(log_line(Logged::NotWritten("the file has changed".into())), LogLineView { written: false, account: None, why_not: Some("the file has changed".into()), warning: None });

        let marked = MarkedView::from(Marked { status: "agreed".into(), logged: Some(Logged::NotWritten("no".into())), unarchived: false, session: None });
        assert_eq!(serde_json::to_value(&marked).unwrap(), json!({"status": "agreed", "log": {"written": false, "account": null, "why_not": "no", "warning": null}, "unarchived": false, "session": null}));
        // A drop says what became of the task's session beside it.
        let dropped = MarkedView::from(Marked { status: "dropped".into(), logged: Some(Logged::Written("ok".into())), unarchived: false, session: Some("session 2db186c2 was stopped because its task was dropped.".into()) });
        assert_eq!(dropped.session.as_deref(), Some("session 2db186c2 was stopped because its task was dropped."));
        assert_eq!(MarkedView::from(Marked { status: "agreed".into(), logged: None, unarchived: false, session: None }).log, None);

        let started = TaskStartedView::from(Started { report: report(State::Succeeded, "started"), logged: Some(Logged::Written("ok".into())), left_over: Some("a client has not ended".into()), request: None });
        assert_eq!((started.report.code.as_str(), started.log.map(|log| log.written), started.left_over.as_deref()), ("started", Some(true), Some("a client has not ended")));
    }

    /// A limit that was refused reaches the window as a refusal, which says
    /// that nothing was changed: the window tells it from a failure that
    /// says nothing of what was written by its kind.
    #[test]
    fn a_limit_that_was_refused_is_told_as_a_refusal_with_nothing_changed() {
        let told = limit_refused(LimitRefused("a project runs 1 to 12 tasks at a time; 13 is not taken".into()));
        assert!(matches!(&told, AppError::Validation(said) if said == "a project runs 1 to 12 tasks at a time; 13 is not taken. Nothing was changed."), "{told:?}");
    }

    /// The two answers of sending again, and of opening a view, each under
    /// a word of its own.
    #[test]
    fn an_answer_with_two_shapes_says_which_it_is() {
        let queued = SentAgainView::from(SentAgain::Queued { tag: "fu-0123456789ab".into(), report: report(State::Nothing, "held") });
        assert_eq!(serde_json::to_value(&queued).unwrap()["outcome"], json!("queued"));
        assert_eq!(serde_json::to_value(&queued).unwrap()["report"]["code"], json!("held"));
        let over = SentAgainView::from(SentAgain::RunOver { text: "Use tabs.".into() });
        assert_eq!(serde_json::to_value(&over).unwrap(), json!({"outcome": "run_over", "text": "Use tabs."}));

        // An opening passes on where its snapshot ends and which terminal it is of: the window
        // needs both to join the snapshot with the output that follows it.
        let opened = ViewOpenView::from(Ok(Opened { key: "native-run-2".into(), run: 2, view: 5, snapshot: b"ready\n".to_vec(), end: 4102, terminal: 9, cols: 80, rows: 24, wakes: true }));
        assert_eq!(
            serde_json::to_value(&opened).unwrap(),
            json!({"outcome": "opened", "key": "native-run-2", "run": 2, "view": 5, "snapshot_b64": "cmVhZHkK", "end": 4102, "terminal": 9, "cols": 80, "rows": 24, "wakes": true})
        );
        let refused = ViewOpenView::from(Err(report(State::Failed, "at_capacity")));
        assert_eq!(serde_json::to_value(&refused).unwrap()["outcome"], json!("refused"));
        assert_eq!(serde_json::to_value(&refused).unwrap()["report"]["state"], json!("failed"));
    }

    /// A look's problems by name, and a task's page with its file or with
    /// why the file is not shown.
    #[test]
    fn a_look_and_a_page_are_passed_on_whole() {
        let look = LookView::from(Synced { problems: vec![("tasks/notes.md".into(), "it has no front matter".into())], complete: false });
        assert_eq!(serde_json::to_value(&look).unwrap(), json!({"problems": [{"path": "tasks/notes.md", "why": "it has no front matter"}], "complete": false}));

        let task = TaskView { trust_failure: None, start_request: None, archived_at: None, archived_by: None, id: 1, number: 1, title: "A".into(), file_path: "tasks/001-a.md".into(), status: "idea".into(), status_by: None, status_at: None, hold: false, problem: None, undecided: 0, unsettled: vec![], run: None };
        let detail = TaskDetail { project: "pilot".into(), task, runs: vec![], ops: vec![], archive: vec![], start_requests: vec![] };
        let file = FileRead { path: "tasks/001-a.md".into(), source: Some("https://example.invalid/1".into()), brief: "Do it.".into(), decisions: String::new(), log: "- a line".into() };
        let page = TaskPageView::from(TaskPage { detail: detail.clone(), file: Some(file), file_problem: None });
        assert_eq!(serde_json::to_value(&page).unwrap()["file"], json!({"path": "tasks/001-a.md", "source": "https://example.invalid/1", "brief": "Do it.", "decisions": "", "log": "- a line"}));
        assert_eq!(serde_json::to_value(&page).unwrap()["detail"]["project"], json!("pilot"));
        let gone = TaskPageView::from(TaskPage { detail, file: None, file_problem: Some("the task's file is gone".into()) });
        assert_eq!((gone.file, gone.file_problem.as_deref()), (None, Some("the task's file is gone")));
    }

    /// Where the area stands, each way in a word of its own; what its
    /// watcher and the library's last push say only while it is there.
    #[test]
    fn where_the_area_stands_is_said_in_one_word_with_what_goes_with_it() {
        let watcher = Health { looked_at: Some("t1".into()), list_readable: Some(false), trouble: Some("the list could not be read".into()) };
        let push = PushSeen { at: "t2".into(), kind: PushKind::Refused, summary: "refusing to push".into() };
        let ready = health_view(Standing::Ready, None, Some(watcher), Some(push));
        assert_eq!(
            serde_json::to_value(&ready).unwrap(),
            json!({
                "standing": "ready",
                "note": null,
                "watcher": {"looked_at": "t1", "list_readable": false, "trouble": "the list could not be read"},
                "library_push": {"at": "t2", "kind": "refused", "summary": "refusing to push"},
                "late_end": null,
            })
        );
        for (kind, word) in [(PushKind::Pushed, "pushed"), (PushKind::UpToDate, "up_to_date"), (PushKind::NoRemote, "no_remote"), (PushKind::Refused, "refused"), (PushKind::Failed, "failed"), (PushKind::Broke, "broke")] {
            let seen = health_view(Standing::Ready, None, None, Some(PushSeen { at: "t".into(), kind, summary: "s".into() }));
            assert_eq!(seen.library_push.map(|push| push.kind).as_deref(), Some(word));
        }
        let short = |standing: Standing, late: Option<Ended>| {
            let view = health_view(standing, late, None, None);
            (view.standing, view.note, view.late_end)
        };
        assert_eq!(short(Standing::Starting, None), ("starting".to_string(), None, None));
        assert_eq!(short(Standing::Unavailable("its database is newer than this build".into()), None), ("unavailable".to_string(), Some("its database is newer than this build".to_string()), None));
        assert_eq!(short(Standing::Closing, None), ("closing".to_string(), None, None));
        let (standing, note, _) = short(Standing::Closed(Ended::Clean(vec!["the client of run 2's view had not ended".into()])), None);
        assert!(standing == "closed" && note.as_deref().is_some_and(|note| note.contains("run 2")), "{note:?}");
        let (standing, note, late) = short(Standing::Closed(Ended::Incomplete("the watcher was still at work".into())), Some(Ended::Clean(vec![])));
        assert!(standing == "closed" && note.as_deref().is_some_and(|note| note.contains("the watcher was still at work")) && late.is_some(), "{note:?} {late:?}");
        assert_eq!(short(Standing::Closed(Ended::Clean(vec![])), None).1, None);
    }

    /// Each change the area says is passed on to the window once; more
    /// changes than were kept become one "of any project"; and the passing
    /// on ends when the area is gone.
    #[tokio::test]
    async fn what_the_area_says_has_changed_is_passed_on_to_the_window() {
        let (said, changes) = broadcast::channel::<Changed>(2);
        let heard = Arc::new(std::sync::Mutex::new(Vec::new()));
        let passing_on = forward_changes(changes, {
            let heard = Arc::clone(&heard);
            move |change| heard.lock().unwrap().push(change)
        });
        let settled = |want: usize| {
            let heard = Arc::clone(&heard);
            async move {
                let began = std::time::Instant::now();
                while heard.lock().unwrap().len() < want {
                    assert!(began.elapsed() < std::time::Duration::from_secs(5), "only {:?} was passed on", heard.lock().unwrap());
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            }
        };
        said.send(Changed { project: Some("pilot".into()) }).unwrap();
        said.send(Changed { project: None }).unwrap();
        settled(2).await;
        assert_eq!(*heard.lock().unwrap(), [NativeChanged { project: Some("pilot".into()) }, NativeChanged { project: None }]);
        assert_eq!(NativeChanged::EVENT_NAME, "native:changed");

        // Three are said before the passing on gets its turn, and only two are kept: what was
        // lost is passed on as one "of any project", and then what was kept.
        heard.lock().unwrap().clear();
        for project in ["a", "b", "c"] {
            said.send(Changed { project: Some(project.into()) }).unwrap();
        }
        settled(3).await;
        let passed: Vec<Option<String>> = heard.lock().unwrap().iter().map(|change| change.project.clone()).collect();
        assert_eq!(passed, [None, Some("b".to_string()), Some("c".to_string())]);

        drop(said);
        tokio::time::timeout(std::time::Duration::from_secs(5), passing_on).await.expect("the passing on went on after the area was gone").unwrap();
    }

    /// An area that counts how often it was ended.
    struct Counted(Arc<std::sync::atomic::AtomicUsize>);

    impl Ends for Counted {
        fn end(&self, _deadline: tokio::time::Instant) -> futures::future::BoxFuture<'_, Result<Vec<String>, String>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    /// The app's exit, and no other event of its loop, sees the area out:
    /// on the loop's own thread, through the runtime, within the budget. A
    /// signal that ends the app awaits the same owner on the runtime, and
    /// ends nothing a second time. (Here the loop's thread is this test's:
    /// it is no task of the runtime.)
    #[test]
    fn the_apps_exit_and_no_other_event_sees_the_area_out() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let ended = Arc::new(AtomicUsize::new(0));
        let native = Handle::<Counted>::new();
        {
            let _in_the_runtime = rt.enter();
            let ended = Arc::clone(&ended);
            native.begin(move |_| async move { Ok(Counted(ended)) });
        }
        rt.block_on(async {
            let began = std::time::Instant::now();
            while native.standing() != Standing::Ready {
                assert!(began.elapsed() < Duration::from_secs(5), "the area never came up");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        for event in [tauri::RunEvent::Ready, tauri::RunEvent::Resumed, tauri::RunEvent::MainEventsCleared] {
            assert_eq!(see_out_at_exit(rt.handle(), &native, &event, Duration::from_secs(2)), None);
        }
        assert_eq!((ended.load(Ordering::SeqCst), native.standing()), (0, Standing::Ready), "something other than the exit ended the area");

        let word = see_out_at_exit(rt.handle(), &native, &tauri::RunEvent::Exit, Duration::from_secs(2)).expect("the exit did not see the area out");
        assert!(word.whole && word.text.contains("has ended"), "{word:?}");
        assert_eq!((ended.load(Ordering::SeqCst), native.standing()), (1, Standing::Closed(Ended::Clean(vec![]))));

        let on_signal = rt.block_on(see_out_on_signal(&native, Duration::from_secs(2)));
        assert_eq!((on_signal, ended.load(Ordering::SeqCst)), (word, 1), "a signal after the exit ended the area a second time, or said something else");
        assert_eq!(EXIT_BUDGET, Duration::from_secs(6));
    }

    /// What the menu bar's line is given of the area: where it stands, and
    /// the watcher's last look once it is ready. And the reading keeps no
    /// command let in: an end of the area right after it waits for nothing.
    #[test]
    fn the_menu_bars_line_reads_the_area_and_keeps_nothing_of_it() {
        use crate::menu_bar::{Checked, DriversNow, Standing as Stands, Tasks};
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        // What the area says of its Drivers is passed on as it is, and only when the area is read.
        let asks = || Some(DriversNow { talking: 1, asking: 2 });
        let looked = || Health { looked_at: Some("2026-11-12T05:00:00.000Z".into()), list_readable: Some(false), trouble: Some("the list could not be read".into()) };
        let native = Handle::<Counted>::new();
        assert_eq!(tasks_now(&native, |_| looked(), |_| asks()), Tasks { standing: Stands::Starting, checked: None, drivers: None }, "an area that is not there was read");
        {
            let _in_the_runtime = rt.enter();
            native.begin(move |_| async move { Ok(Counted(Arc::default())) });
        }
        rt.block_on(async {
            let began = std::time::Instant::now();
            while native.standing() != Standing::Ready {
                assert!(began.elapsed() < Duration::from_secs(5), "the area never came up");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        let checked = Checked { at: Some("2026-11-12T05:00:00.000Z".into()), list_readable: Some(false), trouble: Some("the list could not be read".into()) };
        for _ in 0..3 {
            assert_eq!(tasks_now(&native, |_| looked(), |_| asks()), Tasks { standing: Stands::Ready, checked: Some(checked.clone()), drivers: asks() });
            assert_eq!(tasks_now(&native, |_| looked(), |_| None).drivers, None, "an area that keeps no Drivers was said to keep some");
        }
        // Nothing is still let in: the area's end has nothing to wait for.
        let began = std::time::Instant::now();
        let word = rt.block_on(native.see_out(Duration::from_secs(3)));
        assert!(word.whole && began.elapsed() < Duration::from_secs(1), "the end waited for a reading that was over: {word:?} after {:?}", began.elapsed());
        assert_eq!(tasks_now(&native, |_| looked(), |_| asks()), Tasks { standing: Stands::Closing, checked: None, drivers: None });

        let unavailable = Handle::<Counted>::new();
        {
            let _in_the_runtime = rt.enter();
            unavailable.begin(move |_| async move { Err("this platform has no Unix sockets".to_string()) });
        }
        rt.block_on(async {
            let began = std::time::Instant::now();
            while unavailable.standing() == Standing::Starting {
                assert!(began.elapsed() < Duration::from_secs(5), "the start never ended");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        assert_eq!(tasks_now(&unavailable, |_| looked(), |_| asks()), Tasks { standing: Stands::Unavailable("this platform has no Unix sockets".into()), checked: None, drivers: None });
    }

    /// Each change of where the area stands is passed on to the window as a
    /// change of no project in particular, and the passing on ends when the
    /// area's owner is gone.
    #[tokio::test]
    async fn each_change_of_where_the_area_stands_is_passed_on_to_the_window() {
        let (stood, changes) = tokio::sync::watch::channel(0u64);
        let heard = Arc::new(std::sync::Mutex::new(Vec::new()));
        let passing_on = forward_standing(changes, {
            let heard = Arc::clone(&heard);
            move |change| heard.lock().unwrap().push(change)
        });
        for count in 1..=2u64 {
            stood.send_modify(|changes| *changes += 1);
            let began = std::time::Instant::now();
            while heard.lock().unwrap().len() < count as usize {
                assert!(began.elapsed() < Duration::from_secs(5), "a change of where the area stands was not passed on");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        assert_eq!(*heard.lock().unwrap(), [NativeChanged { project: None }, NativeChanged { project: None }]);
        drop(stood);
        tokio::time::timeout(Duration::from_secs(5), passing_on).await.expect("the passing on went on after the owner was gone").unwrap();
    }
}
