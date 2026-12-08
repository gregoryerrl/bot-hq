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
//! **A view is closed by its client's own key for leaving** ([`LEAVE_KEY`]),
//! written to its terminal like a key that is typed. A client that leaves
//! on it has ended by itself, and that is the one end that settles its
//! opening: see the runner's words on an opening. A client that does not
//! leave in time is told to end, which leaves its opening not known. One
//! that has still not ended is not written down as ended: its view stays
//! open, and its end is written down when it comes.
//!
//! **A client that ends by itself closes its view.** The terminal's end is
//! waited for, and written down with how the client ended. The end of a
//! terminal that has been replaced meanwhile changes nothing.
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
//! newest only once the runner has written it down. And a view is given up
//! only once its end is written down: its client has ended by then, but its
//! terminal stays the run's, with how the client ended, and its number
//! still closes it. The end of a client that could not be written down is
//! written again, by itself, until it is written or another terminal has
//! taken its place; and the next opening of the task writes it first.
//!
//! **Before the area's database is closed, [`Views::shut_down`]** sees every
//! client out, as a close does, and waits until nothing is being written
//! for a view any more. A client that has not ended by then is let go of,
//! and named in what the shutting down says.
//!
//! **A stop or a removal of a task's session ends the task's view first.**
//! The runner asks for that itself, once its own stop or removal is on
//! record ([`Detach`]): the client is seen out as a close sees it out, and
//! the runner writes its end down before the view is given up.
//!
//! On Windows a terminal never reports its client's end (`core::terminal`).
//! A client that ends by itself leaves its view open there until it is
//! closed, and a close ends its client without waiting for it to leave, so
//! every opening that is closed there is left not known.

use std::collections::HashMap;
use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use portable_pty::CommandBuilder;

use crate::core::terminal::{SessionTerminal, TerminalRegistry};
use crate::native::claude_cli::RealClaude;
use crate::native::runner::{Detach, Report, Runner, Seen};
use futures::future::BoxFuture;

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
pub type Client = Arc<dyn Fn(&str, Option<&str>) -> Result<CommandBuilder, String> + Send + Sync>;

/// The real client: `claude attach <short id>`.
pub fn real_client(claude: Arc<RealClaude>) -> Client {
    Arc::new(move |short, folder| {
        let (program, args, env) = claude.attach(short, folder)?;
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

/// The client's own key for leaving: Ctrl+Z. `claude attach` says of it:
/// "Ctrl+Z drops back to your shell. The session keeps running either way."
/// (Claude Code 2.1.322; there the client ended with 0 on it.)
pub const LEAVE_KEY: u8 = 0x1a;

/// How long the views wait.
#[derive(Debug, Clone, Copy)]
pub struct Pace {
    /// For a client to leave, once its key for leaving is written to it.
    pub leave: Duration,
    /// For the end of a client that was told to end.
    pub end: Duration,
    /// Before the end of a client that could not be written down is written
    /// again; then twice that, up to twenty times that.
    pub retry: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self { leave: Duration::from_secs(2), end: Duration::from_secs(2), retry: Duration::from_secs(3) }
    }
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
    /// Where `snapshot` ends in the terminal's output, and which terminal
    /// it is of: with these a window joins the snapshot and the output
    /// that follows it without showing a byte twice or missing one
    /// (`core::terminal::Shown`).
    pub end: u64,
    pub terminal: u64,
    pub cols: u16,
    pub rows: u16,
    /// The session had no process: opening it wakes it.
    pub wakes: bool,
}

/// What [`Views::shut_down`] says once nothing is being written for a view
/// any more.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Quiet {
    /// The runs whose clients were asked to leave, and then told to end, and
    /// had still not ended when whoever waited for them let go. Nothing was
    /// written down for them: their openings stand as under way, which the
    /// next start of the app takes as not known.
    pub still_running: Vec<i64>,
    /// The runs whose clients still ran and were never asked to leave:
    /// nothing of the run could be read or written when its turn came.
    pub untouched: Vec<i64>,
}

/// [`Views::shut_down`]'s wait ran out while something was still being
/// written for a view, or a client was still being seen out. That goes on,
/// so the area's database has to stay open for it; the shutting down is
/// asked for again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StillEnding;

pub struct Views {
    runner: Arc<Runner>,
    terminals: Arc<TerminalRegistry>,
    client: Client,
    newest: Mutex<HashMap<i64, Newest>>,
    last: AtomicU64,
    pace: Pace,
    /// `true` once the app is going away: see [`Views::shut_down`].
    closing: tokio::sync::watch::Sender<bool>,
    /// Held, shared, by whatever may write for a view, for as long as it
    /// may: see [`Views::counted`].
    waiting: Arc<tokio::sync::RwLock<()>>,
    /// What whoever waited for a client's end left behind when it let go
    /// with the client still running: see [`Quiet`].
    left_running: Mutex<Quiet>,
    /// The task of each view whose client ended by itself, said once that
    /// end is written down: see [`Views::ends`].
    ends: tokio::sync::broadcast::Sender<i64>,
    /// Called between the two steps of [`Views::counted`], when set.
    #[cfg(test)]
    between_the_steps: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Views {
    pub fn new(runner: Arc<Runner>, terminals: Arc<TerminalRegistry>, client: Client) -> Arc<Self> {
        Self::pacing(runner, terminals, client, Pace::default())
    }

    pub fn pacing(runner: Arc<Runner>, terminals: Arc<TerminalRegistry>, client: Client, pace: Pace) -> Arc<Self> {
        let (closing, _) = tokio::sync::watch::channel(false);
        let for_stops = Arc::clone(&runner);
        let views = Arc::new(Self {
            runner,
            terminals,
            client,
            newest: Mutex::default(),
            last: AtomicU64::new(0),
            pace,
            closing,
            waiting: Arc::default(),
            left_running: Mutex::default(),
            ends: tokio::sync::broadcast::channel(64).0,
            #[cfg(test)]
            between_the_steps: Mutex::default(),
        });
        // A stop or a removal of a run's session ends the run's view first.
        let detach: std::sync::Weak<dyn Detach> = Arc::downgrade(&(Arc::clone(&views) as Arc<dyn Detach>));
        for_stops.set_detach(detach);
        views
    }

    /// The task of each view that ends without anybody having asked for it:
    /// its client left by itself, or was ended from outside. Said once that
    /// end is written down, and only then: whoever reads the task on this
    /// word finds its view closed. An end that cannot be written yet is said
    /// when it has been; the end of a terminal that is no longer the run's
    /// changes nothing and is not said. (A close, a stop and a removal are
    /// said by whoever asked for them.)
    pub fn ends(&self) -> tokio::sync::broadcast::Receiver<i64> {
        self.ends.subscribe()
    }

    /// Open the task's session in a terminal. A terminal of it whose client
    /// still runs is shown again; otherwise the client is started, if the
    /// runner allows it now. `Ok(Err(report))` is the runner's refusal, or a
    /// terminal that could not be made.
    ///
    /// `of` is the run the opening was asked for of, passed on to the runner
    /// as it is ([`Runner::open_view`]): when the task has another run by
    /// then, nothing of that one is shown or started. (The end of the task's
    /// last client, when it is not written down yet, is written first all
    /// the same: that has happened, whatever is asked now.)
    pub async fn open(self: &Arc<Self>, task: i64, of: Option<i64>, app: Option<tauri::AppHandle>) -> Result<Result<Opened, Report>> {
        // Counted twice, before anything is asked of the runner, and neither
        // count is waited for. One is this call's, whole: what the runner
        // writes for a terminal that could not be made comes after the
        // making has failed. The other goes on to whoever waits for the
        // client's end. A shutting down that has begun gives neither; one
        // that begins meanwhile waits for both.
        let (Some(_this_call), Some(for_the_client)) = (self.counted(), self.counted()) else {
            anyhow::bail!("the app is closing; no view is opened");
        };
        // The task's last client may have ended with that not written down
        // yet: whoever waits for its end is on the way, or waits to try
        // again. It is written now. The runner starts no second client
        // while an earlier opening is under way on record, and this one is
        // in fact over.
        let over = self.newest().get(&task).filter(|newest| newest.terminal.is_dead()).map(|newest| (newest.run, Arc::clone(&newest.terminal)));
        if let Some((run, terminal)) = over {
            self.ended(task, run, &terminal).await.context("the end of the task's last view is not written down yet, and could not be written now; no view is opened")?;
        }
        let there = |run: i64| async move { self.terminals.get_live(&key(run)).await };
        let attach = |run: i64, short: String, cwd, folder: Option<String>| async move {
            let cmd = (self.client)(&short, folder.as_deref()).map_err(anyhow::Error::msg)?;
            let (terminal, made) = self.terminals.ensure_command(&key(run), cmd, Some(cwd), app).await?;
            if made {
                // Its end is waited for from the moment it is there.
                tokio::spawn(Arc::clone(self).until_ended(task, run, Arc::clone(&terminal), for_the_client));
            }
            Ok(terminal)
        };
        let viewed = self.runner.open_view(task, of, there, attach, |run, terminal| self.shown(task, run, terminal)).await?;
        Ok(viewed.map(|viewed| {
            let (view, terminal) = viewed.terminal;
            let shown = terminal.shown();
            Opened { key: key(viewed.run), run: viewed.run, view, snapshot: shown.snapshot, end: shown.end, terminal: shown.terminal, cols: shown.cols, rows: shown.rows, wakes: viewed.wakes }
        }))
    }

    /// To be held by whatever may write for a view, for as long as it may:
    /// [`Self::shut_down`] waits until nobody holds one. `None` once the
    /// shutting down has begun.
    ///
    /// The count is taken first, and the closing word looked at after: a
    /// shutting down that says its word after this has looked waits for
    /// this count, and one that said it before is seen here. The other way
    /// round, a shutting down could begin and be done between the look and
    /// the count. Never waited for: who holds one count and waited for a
    /// second would wait for good behind a shutting down that waits for the
    /// first.
    fn counted(&self) -> Option<tokio::sync::OwnedRwLockReadGuard<()>> {
        let counted = Arc::clone(&self.waiting).try_read_owned().ok()?;
        #[cfg(test)]
        {
            let pause = self.between_the_steps.lock().unwrap().clone();
            if let Some(pause) = pause {
                pause();
            }
        }
        (!*self.closing.borrow()).then_some(counted)
    }

    /// Make sure the client of `terminal` has ended, and say how: `true`
    /// when it left by itself ([`SessionTerminal::exited_cleanly`]), `None`
    /// when it has not ended.
    ///
    /// One that still runs is given its own key for leaving, and
    /// [`Pace::leave`] to leave on it. If it has not left by then it is told
    /// to end, which it may not do at once, or at all: [`Pace::end`] is
    /// waited for that. Whatever it does after it was told to end, it did
    /// not leave by itself.
    ///
    /// (The key written to a program that does not read its keys itself:
    /// the terminal takes Ctrl+Z for its own key for stopping the program.
    /// Measured on macOS on 2026-11-11, with a shell: that stopped nothing,
    /// and the shell went on reading. A client that is stopped all the same
    /// does not end when told to, and is then not written down as ended.)
    async fn seen_out(&self, terminal: &SessionTerminal) -> Option<bool> {
        if !terminal.is_dead() {
            if !cfg!(unix) {
                // Its end is never seen here: it is ended on this word.
                terminal.kill();
                return Some(false);
            }
            if terminal.write_input(&[LEAVE_KEY]).is_ok() {
                let _ = tokio::time::timeout(self.pace.leave, terminal.wait_dead()).await;
            }
            if !terminal.is_dead() {
                terminal.kill();
                tokio::time::timeout(self.pace.end, terminal.wait_dead()).await.ok()?;
            }
        }
        Some(terminal.exited_cleanly() == Some(true))
    }

    /// Wait for the end of `terminal`'s client, and write it down
    /// ([`Self::ended`]). Written, or no longer the run's terminal: done.
    /// Not written: the terminal is kept as the run's, and the same is tried
    /// again, for as long as it takes: after [`Pace::retry`], then after
    /// twice that, up to twenty times that.
    ///
    /// When the app is going away instead ([`Self::shut_down`]), the client
    /// is seen out here and its end written down, once. What that leaves
    /// undone (a client that does not end, an end that cannot be written)
    /// is found by the next start of the app as an opening under way, and
    /// taken as not known. A client that has not ended is let go of here,
    /// whichever way this ends, and said to be still running ([`Quiet`]).
    async fn until_ended(self: Arc<Self>, task: i64, run: i64, terminal: Arc<SessionTerminal>, _counted: tokio::sync::OwnedRwLockReadGuard<()>) {
        let mut closing = self.closing.subscribe();
        let going_away = tokio::select! {
            _ = terminal.wait_dead() => false,
            _ = told_to_close(&mut closing) => true,
        };
        let mut pause = self.pace.retry;
        let mut last_try = going_away;
        let written = loop {
            match self.ended(task, run, &terminal).await {
                Ok(written) => break written,
                Err(failed) if last_try => {
                    tracing::warn!(task, run, "the end of a view's terminal could not be written down before the app went away: {failed:#}");
                    break false;
                }
                Err(failed) => {
                    tracing::warn!(task, run, "the end of a view's terminal could not be written down, and is tried again in {pause:?}: {failed:#}");
                    tokio::select! {
                        _ = tokio::time::sleep(pause) => {}
                        _ = told_to_close(&mut closing) => last_try = true,
                    }
                    pause = (pause * 2).min(self.pace.retry * 20);
                }
            }
        };
        // Nobody asked for this end, so nobody else says it: whoever shows the task is told
        // here, now that the end is written down. (Not for a terminal that is no longer the
        // run's: nothing was written for it.)
        if written {
            let _ = self.ends.send(task);
        }
        // Only an app that is going away gets here with a client that still
        // runs, and nobody waits for that client's end from here on. Either
        // it was asked to leave, and told to end, and has not ended; or it
        // was never asked, because nothing of its run could be read.
        if !terminal.is_dead() {
            let mut left = self.left_running.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if terminal.told_to_end() {
                left.still_running.push(run);
            } else {
                left.untouched.push(run);
            }
        }
    }

    /// The app is going away. No view is opened or closed from here on;
    /// every client the views started is seen out as a close sees it out
    /// (the sessions they showed run on), with its end written down; and
    /// this waits, at most `wait`, until nothing is being written for a
    /// view any more: no opening, no close, no client's end. Only after
    /// `Ok` may the area's database be closed: until then such a writing
    /// may still be under way. `wait` should be longer than
    /// [`Pace::leave`] and [`Pace::end`] together.
    ///
    /// A client that was told to end, or whose end could not be written,
    /// leaves its opening not known, here as anywhere.
    ///
    /// `Ok` is not "every client has ended". A client that minds neither
    /// its key for leaving nor being told to end is still there, with
    /// nobody waiting for its end any more; so is one that was never asked
    /// to leave, because nothing of its run could be read. `Ok` says which
    /// runs' clients those are ([`Quiet`]). Nothing is written down for
    /// them, so their openings stand as under way, which the next start of
    /// the app takes as not known.
    pub async fn shut_down(&self, wait: Duration) -> Result<Quiet, StillEnding> {
        self.closing.send_replace(true);
        // Alone with the lock: nobody is counted any more.
        match tokio::time::timeout(wait, self.waiting.write()).await {
            Ok(_alone) => {
                let mut left = self.left_running.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
                left.still_running.sort_unstable();
                left.untouched.sort_unstable();
                Ok(left)
            }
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

    /// Close the view `view` of the task: its client is seen out
    /// ([`Self::seen_out`]), its end is written down, and it is given up.
    /// `false`, and nothing is changed, when that is not the task's newest
    /// view any more.
    ///
    /// An error when the end could not be written down, or when the client
    /// has not ended. Either way nothing of the view is given up, and the
    /// same close can be asked for again: it writes down the end that is on
    /// record by then, and types nothing into a client that has ended.
    pub async fn close(&self, task: i64, view: u64) -> Result<bool> {
        let Some(_counted) = self.counted() else {
            anyhow::bail!("the app is closing; its views are ended with it");
        };
        // Only whom to ask is taken from this reading: the run of the task's
        // newest view. Whether `view` is that one is asked once the runner
        // holds the task.
        let Some(run) = self.newest().get(&task).map(|newest| newest.run) else {
            return Ok(false);
        };
        let still_runs = AtomicBool::new(false);
        let the_end = || async {
            let terminal = self.newest().get(&task).filter(|newest| newest.view == view).map(|newest| Arc::clone(&newest.terminal))?;
            let how = self.seen_out(&terminal).await;
            still_runs.store(how.is_none(), Ordering::Relaxed);
            how
        };
        let give_up = || async {
            // Still the newest: the runner holds the task from the asking
            // above to here, and nothing of the task's views changes without.
            let mine = self.newest().remove(&task);
            if let Some(mine) = mine {
                self.terminals.end_same(&key(mine.run), &mine.terminal).await;
            }
        };
        let closed = self.runner.close_view(run, the_end, give_up).await?;
        anyhow::ensure!(
            !still_runs.load(Ordering::Relaxed),
            "the session's client was asked to leave, and then told to end, and has not ended. Its view stays open until it has; its end is then written down by itself"
        );
        Ok(closed)
    }

    /// The client of `terminal` has ended, or is to be seen out now. If that
    /// terminal is still the run's, its end is written down, and it is given
    /// up with the view it was shown in. If another has taken its place,
    /// nothing is changed; nor when its client has not ended.
    async fn ended(&self, task: i64, run: i64, terminal: &Arc<SessionTerminal>) -> Result<bool> {
        let the_end = || async {
            if !self.terminals.get_any(&key(run)).await.is_some_and(|there| Arc::ptr_eq(&there, terminal)) {
                return None;
            }
            self.seen_out(terminal).await
        };
        self.runner.close_view(run, the_end, || self.let_go(task, run, terminal)).await
    }

    /// Let go of `terminal`, whose end is written down: it is taken out if
    /// it is still the run's, and the view it was shown in is no longer the
    /// task's newest.
    async fn let_go(&self, task: i64, run: i64, terminal: &Arc<SessionTerminal>) {
        self.terminals.end_same(&key(run), terminal).await;
        let mut newest = self.newest();
        if newest.get(&task).is_some_and(|newest| Arc::ptr_eq(&newest.terminal, terminal)) {
            newest.remove(&task);
        }
    }
}

/// For the runner's stop and removal of a run's session: asked while the
/// runner holds the run's task, with the stop's hold or the removal already
/// on record. Nothing here asks anything of the runner.
///
/// These are not counted for [`Views::shut_down`]: whoever asks for a stop
/// or a removal is counted, and waited for, by the area's own owner before
/// the views are shut down.
impl Detach for Views {
    fn see_out(&self, _task: i64, run: i64) -> BoxFuture<'_, Seen> {
        Box::pin(async move {
            let Some(terminal) = self.terminals.get_any(&key(run)).await else {
                return Seen::NoView;
            };
            match self.seen_out(&terminal).await {
                Some(left_by_itself) => Seen::Ended { left_by_itself },
                None => Seen::StillRuns,
            }
        })
    }

    fn give_up(&self, task: i64, run: i64) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if let Some(terminal) = self.terminals.get_any(&key(run)).await {
                self.let_go(task, run, &terminal).await;
            }
        })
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
    use crate::native::runner::{Places, State, Waits};
    use futures::future::BoxFuture;
    use serde_json::{json, Value};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    const SESSION: &str = "2db186c2-7d3d-43d9-9ecd-d75125f27323";

    /// A stand-in client that reads its keys itself, as a program that draws
    /// the whole screen does. It leaves with 0 on the key for leaving, and
    /// with 9 on any other key. It says `ready` once it reads its keys.
    const LEAVES: &str = "stty -isig -icanon -echo min 1 time 0; echo ready; key=$(dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d ' \\n'); [ \"$key\" = 1a ] && exit 0; exit 9";

    /// How the tests wait: not long for a client to leave (most stand-ins
    /// never do), long for the end of one that was told to end (it comes at
    /// once), and soon again for an end that could not be written down.
    const PACE: Pace = Pace { leave: Duration::from_millis(150), end: Duration::from_secs(5), retry: Duration::from_millis(50) };
    /// For a stand-in that leaves on its key: as long as that takes.
    const PATIENT: Pace = Pace { leave: Duration::from_secs(5), ..PACE };

    /// A stand-in client that minds neither its key for leaving nor being
    /// told to end. It writes its process id to `../pid`, says `ready`, and
    /// ends by itself after a quarter of a minute, so that nothing is left
    /// of it whatever becomes of a test.
    const UNMOVED: &str = "trap '' HUP; echo $$ > ../pid; echo ready; i=0; while [ $i -lt 150 ]; do sleep 0.1; i=$((i+1)); done";
    /// For that stand-in: no long wait for what does not come.
    const IMPATIENT: Pace = Pace { leave: Duration::from_millis(100), end: Duration::from_millis(200), retry: Duration::from_millis(50) };

    /// A stand-in for `claude` that has only a list.
    #[derive(Default)]
    struct Listing {
        rows: Mutex<Vec<Value>>,
        /// When set, a read of the list waits here.
        gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
        /// What it was told, and whether the run's terminal had a client that ran at that moment.
        told: Mutex<Vec<(String, bool)>>,
        /// The terminals, to look at when it is told something.
        terminals: Mutex<Option<Arc<TerminalRegistry>>>,
        /// When set, the list cannot be read.
        unreadable: Mutex<bool>,
    }

    impl Listing {
        /// Note a command, with whether run 1's terminal has a client that runs right now.
        async fn note(&self, what: String) {
            let terminals = self.terminals.lock().unwrap().clone();
            let live = match terminals {
                Some(terminals) => terminals.get_live(&key(1)).await.is_some(),
                None => false,
            };
            self.told.lock().unwrap().push((what, live));
        }
    }

    fn never() -> CliReply {
        CliReply { ran: Ran::NotStarted, stdout: String::new(), stderr: "not in this test".into() }
    }

    impl ClaudeCli for Listing {
        fn launch<'a>(&'a self, _: &'a Path, _: &'a str, _: &'a Path, _: &'a str, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }
        fn resume<'a>(&'a self, _: &'a Path, _: &'a str, _: &'a str, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async { never() })
        }
        fn agents<'a>(&'a self, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                let gate = self.gate.lock().unwrap().clone();
                if let Some(gate) = gate {
                    gate.acquire().await.unwrap().forget();
                }
                if *self.unreadable.lock().unwrap() {
                    return CliReply { ran: Ran::Finished { code: Some(1) }, stdout: String::new(), stderr: "error: the service could not be reached\n".into() };
                }
                CliReply { ran: Ran::Finished { code: Some(0) }, stdout: Value::Array(self.rows.lock().unwrap().clone()).to_string(), stderr: String::new() }
            })
        }
        fn stop<'a>(&'a self, short: &'a str, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                self.note(format!("stop {short}")).await;
                for row in self.rows.lock().unwrap().iter_mut().filter(|row| row["id"] == short) {
                    let row = row.as_object_mut().unwrap();
                    row.remove("pid");
                    row.remove("status");
                    row.insert("state".into(), json!("done"));
                }
                CliReply { ran: Ran::Finished { code: Some(0) }, stdout: format!("stopped {short}\n"), stderr: String::new() }
            })
        }
        fn remove<'a>(&'a self, short: &'a str, _: Option<&'a str>, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
            Box::pin(async move {
                self.note(format!("remove {short}")).await;
                self.rows.lock().unwrap().retain(|row| row["id"] != short);
                CliReply { ran: Ran::Finished { code: Some(0) }, stdout: format!("removed {short}\n"), stderr: String::new() }
            })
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
        /// When set, no client can be made: this is called, and then the
        /// making fails.
        no_client: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>,
    }

    impl World {
        async fn new(script: &'static str) -> Self {
            Self::pacing(script, PACE).await
        }

        async fn pacing(script: &'static str, pace: Pace) -> Self {
            let dir = tempfile::tempdir().unwrap();
            // Where a project's checkout is: a folder of the area's own checkouts folder.
            let checkout = dir.path().join("native/checkouts/pilot");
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
            let places = Places { native_dir: native.clone(), exe: PathBuf::from("/Applications/bot-hq"), data_dir: None, socket: native.join("hook.sock") };
            let waits = Waits { stopped: Duration::from_millis(300), listed: Duration::from_millis(300), poll: Duration::from_millis(10), settle: Duration::ZERO, placed: Duration::ZERO, settle_again: Duration::ZERO };
            let follow_ups = FollowUps::new(db.clone());
            let runner = Arc::new(Runner::new(db.clone(), list.clone(), Checkouts::with_env(std::iter::empty()), follow_ups.clone(), places).with_waits(waits));
            let terminals = Arc::new(TerminalRegistry::new());
            *list.terminals.lock().unwrap() = Some(terminals.clone());
            let script = Arc::new(Mutex::new(script));
            let no_client: Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>> = Arc::default();
            let client: Client = Arc::new({
                let (script, no_client) = (script.clone(), no_client.clone());
                move |short: &str, account: Option<&str>| {
                    let fails = no_client.lock().unwrap().clone();
                    if let Some(fails) = fails {
                        fails();
                        return Err("the client could not be made".into());
                    }
                    let mut cmd = CommandBuilder::new("/bin/sh");
                    cmd.args(["-c", *script.lock().unwrap(), "client", short, account.unwrap_or("default")]);
                    Ok(cmd)
                }
            });
            let views = Views::pacing(runner.clone(), terminals.clone(), client, pace);
            Self { dir, db, list, runner, follow_ups, terminals, views, script, no_client }
        }

        fn checkout(&self) -> PathBuf {
            self.dir.path().join("native/checkouts/pilot")
        }

        /// What a stand-in client's script wrote beside the checkout it runs in (`../<name>`).
        fn beside_the_checkout(&self, name: &str) -> PathBuf {
            self.checkout().with_file_name(name)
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

        /// The list shows the session with a row that says neither "alive" nor "stopped", and is not
        /// what a retirement leaves: its own row, with no process id, in a state nobody recorded.
        fn shows_unsaid(&self) {
            let row = json!({"id": &SESSION[..8], "sessionId": SESSION, "kind": "background", "cwd": self.checkout().display().to_string(), "state": "suspended", "startedAt": 1});
            *self.list.rows.lock().unwrap() = vec![row];
        }

        /// The short id each start of the stand-in client was given, when its script writes it to `../starts`.
        fn started_for(&self) -> Vec<String> {
            std::fs::read_to_string(self.beside_the_checkout("starts")).map_or(Vec::new(), |said| said.lines().map(str::to_string).collect())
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
            std::fs::read_to_string(self.beside_the_checkout("starts")).map_or(0, |said| said.lines().count())
        }

        async fn open(&self) -> Opened {
            self.views.open(1, None, None).await.unwrap().expect("refused")
        }

        /// End the stand-in client [`UNMOVED`] from outside, by the process id it wrote down itself.
        fn end_the_unmoved_client(&self) {
            let pid: i32 = std::fs::read_to_string(self.beside_the_checkout("pid")).unwrap().trim().parse().unwrap();
            assert!(pid > 1);
            assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        }

        /// The run's terminal, whether its client runs or has ended.
        async fn terminal(&self) -> Arc<SessionTerminal> {
            self.terminals.get_any(&key(1)).await.expect("the run has no terminal")
        }

        /// Whether `term` is still kept as the run's terminal.
        async fn keeps(&self, term: &Arc<SessionTerminal>) -> bool {
            self.terminals.get_any(&key(1)).await.is_some_and(|there| Arc::ptr_eq(&there, term))
        }

        /// What is on record of run 1's view: whether it is open, and its openings.
        async fn record(&self) -> (i64, Vec<String>) {
            (self.attached().await, self.ops().await)
        }
    }

    /// What is on record, as [`World::record`] gives it.
    fn on_record(attached: i64, ops: &[&str]) -> (i64, Vec<String>) {
        (attached, ops.iter().map(|op| op.to_string()).collect())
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
    async fn saved_model_view_passes_the_runs_account_to_its_client() {
        let w = World::new("echo account=$2; sleep 30").await;
        sqlx::query("UPDATE runs SET account_dir = ? WHERE id = 1").bind(w.dir.path().to_str()).execute(w.db.pool()).await.unwrap();
        w.shows(true);
        let opened = w.open().await;
        let term = w.terminals.get_live(&opened.key).await.unwrap();
        eventually!(printed(&term).contains("account="), "the client did not print its account");
        let account = printed(&term);
        assert!(w.views.close(1, opened.view).await.unwrap());
        assert!(account.contains(&format!("account={}", w.dir.path().display())), "{account}");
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
        // The opening says which terminal it shows, and where what it shows of it ends: a new
        // terminal's output is counted from 0, so that is the length of the snapshot.
        assert_eq!((opened.terminal, opened.end), (term.id(), opened.snapshot.len() as u64));
        assert_eq!(w.attached().await, 1);
        let wanted = format!("client of 2db186c2 in {}", w.checkout().canonicalize().unwrap().display());
        eventually!(printed(&term).contains(&wanted), "the client did not run as it should: {:?}", printed(&term));
        // What it has printed by then is what the next view of it starts from, and that view
        // says where its snapshot ends: at the count of what the terminal has printed.
        let again = w.open().await;
        assert!(String::from_utf8_lossy(&again.snapshot).contains(&wanted));
        assert_eq!((again.terminal, again.end), (term.id(), again.snapshot.len() as u64));
        assert!(again.end > 0, "the terminal had printed nothing: where its snapshot ends was not tested");
        assert!(w.views.close(1, 2).await.unwrap());
    }

    /// A stand-in client that writes the short id it was given to `../starts`, then behaves as
    /// [`LEAVES`]: it leaves with 0 on the key for leaving.
    const RECORDS_AND_LEAVES: &str = "echo \"$1\" >> ../starts; stty -isig -icanon -echo min 1 time 0; echo ready; key=$(dd bs=1 count=1 2>/dev/null | od -An -tx1 | tr -d ' \\n'); [ \"$key\" = 1a ] && exit 0; exit 9";

    /// The terminal-access acceptance of 2026-11-23, on a real terminal with
    /// a stand-in client. While what the list shows of the session cannot be
    /// told (the row Claude Code 2.1.330 leaves for a retired worker,
    /// `blocked` with no process id and no status; or a list that cannot be
    /// read), no terminal is made and nothing is written down, and the
    /// refusal says what is missing and when it can be asked for again. Once the list
    /// shows the session again, its terminal opens for real, on the run's
    /// own session. A terminal that is open stays usable whatever the list
    /// shows meanwhile, and its client is not started twice; and a session
    /// that opening wakes is not woken a second time with a message beside it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_terminal_the_list_cannot_vouch_for_is_not_made_and_opens_for_real_once_it_can() {
        let w = World::pacing(RECORDS_AND_LEAVES, PATIENT).await;
        let refused_on = |w: &World| {
            let views = w.views.clone();
            async move { views.open(1, None, None).await.unwrap().expect_err("a terminal was opened that the list could not vouch for") }
        };
        // Not known: a row that does not say, then a list that cannot be read.
        w.shows_unsaid();
        let refused = refused_on(&w).await;
        assert_eq!((refused.state, refused.code), (State::Nothing, "row_unclear"), "{refused:?}");
        assert!(refused.text.contains("its state is `suspended`, not `done` or `stopped`"), "{}", refused.text);
        assert!(refused.text.contains("It can be asked for again once the list shows the session alive or stopped"), "{}", refused.text);
        *w.list.unreadable.lock().unwrap() = true;
        let refused = refused_on(&w).await;
        assert_eq!((refused.state, refused.code), (State::Nothing, "registry_unreadable"), "{refused:?}");
        assert!(refused.text.starts_with("Claude Code's list of sessions could not be read"), "{}", refused.text);
        *w.list.unreadable.lock().unwrap() = false;
        assert!(w.terminals.get_any(&key(1)).await.is_none(), "a terminal was made");
        assert_eq!((w.record().await, w.starts()), (on_record(0, &[]), 0), "something was written down or started for a refused opening");

        // Fresh and certain: alive. The terminal opens for real, its client given the run's own short id.
        w.shows(true);
        let opened = w.open().await;
        assert!(!opened.wakes);
        eventually!(w.starts() == 1, "the client was not started");
        // Its client reads its keys itself from `ready` on: a key for leaving written before that is lost.
        let term = w.terminal().await;
        eventually!(printed(&term).contains("ready"), "the client never became ready: {:?}", printed(&term));
        assert_eq!(w.started_for(), ["2db186c2"]);
        assert_eq!(w.record().await, on_record(1, &["attach running"]));
        // The list cannot say again: the terminal that is open is shown again, and nothing is started or written.
        w.shows_unsaid();
        let again = w.open().await;
        assert_eq!((again.terminal, again.wakes), (opened.terminal, false));
        assert_eq!((w.starts(), w.record().await), (1, on_record(1, &["attach running"])));
        // Its client leaves when its view is closed, which settles the opening. A new one is refused again.
        assert!(w.views.close(1, again.view).await.unwrap());
        assert_eq!(w.record().await, on_record(0, &["attach succeeded"]));
        assert_eq!(refused_on(&w).await.code, "row_unclear");

        // Fresh and certain: stopped as recorded. Opening it wakes it, on the run's own session, and the
        // message that waits is not sent with a second wake beside it.
        w.follow_ups.enqueue(1, "Also update the README.", crate::native::hook::Sender::User).await.unwrap();
        w.shows(false);
        let woke = w.open().await;
        assert!(woke.wakes);
        eventually!(w.starts() == 2, "the client was not started again");
        let term = w.terminal().await;
        eventually!(printed(&term).contains("ready"), "the client never became ready: {:?}", printed(&term));
        assert_eq!(w.started_for(), ["2db186c2", "2db186c2"]);
        let pumped = w.runner.pump(1).await.unwrap();
        assert_eq!((pumped.state, pumped.code), (State::Nothing, "open_in_a_view"), "{pumped:?}");
        assert_eq!(w.ops().await, ["attach succeeded", "attach running"], "a wake was made beside the opening");
        assert!(w.views.close(1, woke.view).await.unwrap());
    }

    /// The follow-up of 2026-11-24, on a real terminal with a stand-in
    /// client. A session seen alive whose short id is in doubt (beside an
    /// entry of the list that names no session, beside another session's
    /// row with the same short id, or beside a session whose name holds the
    /// short id) is alive, and still no new terminal is made by that short
    /// id: nothing is written down or started, and the refusal says what is
    /// in doubt and when it can be asked for again. A terminal that was
    /// opened while the short id was beyond doubt stays usable beside a
    /// doubt that comes later, and its client is not started twice. Once the
    /// doubt goes, a new terminal opens for real on the run's own short id.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_short_id_in_doubt_makes_no_new_terminal_keeps_an_open_one_and_opens_once_it_goes() {
        let w = World::pacing(RECORDS_AND_LEAVES, PATIENT).await;
        let refused_on = |w: &World| {
            let views = w.views.clone();
            async move { views.open(1, None, None).await.unwrap().expect_err("a terminal was opened by a short id in doubt") }
        };
        let elsewhere = w.dir.path().join("user").display().to_string();
        let twin = json!({"id": &SESSION[..8], "sessionId": "2db186c2-0000-4000-8000-000000000000", "kind": "background", "cwd": elsewhere, "pid": 1, "status": "busy", "state": "working", "startedAt": 1});
        let namesake = json!({"id": "aaaaaaaa", "sessionId": "aaaaaaaa-0000-4000-8000-000000000000", "name": format!("notes-on-{}", &SESSION[..8]), "kind": "background", "cwd": elsewhere, "pid": 1, "status": "idle", "state": "done", "startedAt": 1});
        const BEYOND_DOUBT: &str = "It can be asked for again once the short id is beyond doubt";
        for (beside, code, words, again) in [
            (json!({}), "registry_unreadable", "Claude Code's list has an entry that names no session, which could carry this session's short id", BEYOND_DOUBT),
            (twin.clone(), "not_the_runs_own", "another session's row in Claude Code's list has the same short id `2db186c2`", BEYOND_DOUBT),
            (
                namesake,
                "not_the_runs_own",
                "another session's name or id holds the short id `2db186c2` (`notes-on-2db186c2`)",
                // The short id is beyond doubt here: what keeps the terminal back is another session's name.
                "It can be asked for again once no other session's name or id holds the short id",
            ),
        ] {
            w.shows(true);
            w.list.rows.lock().unwrap().push(beside.clone());
            let listed = crate::native::registry::read(&w.list.agents(None).await).expect("the list is read");
            assert!(crate::native::registry::sight(Some(&listed), SESSION).is_alive(), "{beside}: the session is not seen alive");
            let refused = refused_on(&w).await;
            assert_eq!((refused.state, refused.code), (State::Nothing, code), "{beside}: {refused:?}");
            assert!(refused.text.contains(words), "{}", refused.text);
            assert!(refused.text.ends_with(again), "{}", refused.text);
        }
        assert!(w.terminals.get_any(&key(1)).await.is_none(), "a terminal was made");
        assert_eq!((w.record().await, w.starts()), (on_record(0, &[]), 0), "something was written down or started for a refused opening");

        // Beyond doubt: the terminal opens for real, its client given the run's own short id.
        w.shows(true);
        let opened = w.open().await;
        eventually!(w.starts() == 1, "the client was not started");
        let term = w.terminal().await;
        eventually!(printed(&term).contains("ready"), "the client never became ready: {:?}", printed(&term));
        assert_eq!(w.started_for(), ["2db186c2"]);
        // A doubt comes meanwhile: the terminal that is open is shown again and stays usable;
        // nothing is started or written down.
        w.list.rows.lock().unwrap().push(twin);
        let again = w.open().await;
        assert_eq!((again.terminal, again.wakes), (opened.terminal, false));
        assert_eq!((w.starts(), w.record().await), (1, on_record(1, &["attach running"])));
        assert!(!term.is_dead());
        // Its client takes the key for leaving when its view is closed, which settles the opening. A new
        // terminal is refused while the doubt stands...
        assert!(w.views.close(1, again.view).await.unwrap());
        assert_eq!(w.record().await, on_record(0, &["attach succeeded"]));
        assert_eq!(refused_on(&w).await.code, "not_the_runs_own");
        assert_eq!(w.starts(), 1);
        // ...and opens for real once it goes.
        w.shows(true);
        let reopened = w.open().await;
        eventually!(w.starts() == 2, "the client was not started again");
        let term = w.terminal().await;
        eventually!(printed(&term).contains("ready"), "the client never became ready: {:?}", printed(&term));
        assert_eq!(w.started_for(), ["2db186c2", "2db186c2"]);
        assert!(w.views.close(1, reopened.view).await.unwrap());
        assert_eq!(w.record().await, on_record(0, &["attach succeeded", "attach succeeded"]));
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

    /// Advisory 0a721892. The run a view was asked for of is passed on to
    /// the runner as it is, and the runner opens nothing of another run: no
    /// client is started, and a terminal that is there is not shown again
    /// as the task's newest view.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_view_that_was_asked_for_of_another_run_is_not_opened() {
        let w = World::new("echo started >> ../starts; sleep 30").await;
        w.shows(true);
        // With no terminal there, none is made.
        let refused = w.views.open(1, Some(8), None).await.unwrap().expect_err("a view was opened for an asking of another run");
        assert_eq!((refused.state, refused.code), (State::Nothing, "run_changed"), "{refused:?}");
        assert!(w.terminals.get_any(&key(1)).await.is_none(), "a terminal was made");
        assert_eq!(w.record().await, on_record(0, &[]));
        // Asked of the task's own run, it opens.
        let opened = w.views.open(1, Some(1), None).await.unwrap().expect("refused");
        assert_eq!((opened.run, opened.view), (1, 1));
        eventually!(w.starts() == 1, "the client was not started");
        // With that terminal there, an asking of another run does not show it as a newer view:
        // the view that was opened is still the one whose close ends the terminal.
        let refused = w.views.open(1, Some(8), None).await.unwrap().expect_err("a terminal was shown for an asking of another run");
        assert_eq!((refused.state, refused.code), (State::Nothing, "run_changed"), "{refused:?}");
        assert_eq!(w.record().await, on_record(1, &["attach running"]));
        assert!(w.views.close(1, opened.view).await.unwrap(), "the view that was opened was no longer the task's newest");
        assert_eq!(w.starts(), 1, "the client was started more than once");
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
            async move { views.open(1, None, None).await.unwrap().expect("refused") }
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

    /// A client that ends by itself closes its view, and how it ended is
    /// what settles its opening, whatever the list shows of the session
    /// (finding 21189fae): one that left without an error has attached and
    /// left; what became of the opening of one that ended with an error is
    /// not known.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_client_that_ends_by_itself_closes_its_view() {
        for (alive, script, settled) in [(true, "echo bye", "attach succeeded"), (false, "echo bye", "attach succeeded"), (true, "exit 3", "attach unknown"), (false, "exit 3", "attach unknown")] {
            let w = World::new(script).await;
            w.shows(alive);
            let opened = w.open().await;
            assert_eq!(opened.wakes, !alive);
            eventually!(w.attached().await == 0, "{alive} `{script}`: the run stayed open in a view after its client had ended");
            eventually!(w.terminals.get_any(&key(1)).await.is_none(), "{alive} `{script}`: the terminal of a client that had ended was kept");
            assert!(!w.views.close(1, opened.view).await.unwrap(), "a view that had ended was closed a second time");
            assert_eq!(w.ops().await, [settled], "{alive} `{script}`");
        }
    }

    /// Finding from the design review (EYES-2, check c): the end of a
    /// terminal that has been replaced must not end, or close, what replaced
    /// it.
    #[tokio::test]
    async fn the_end_of_an_old_terminal_leaves_a_newer_view_as_it_is() {
        let w = World::new("sleep 0.2").await;
        w.shows(true);
        let first = w.open().await;
        let old = w.terminal().await;
        // The client leaves. Nothing here lets go of the thread until the task is opened again,
        // so whoever waits for that end has not acted on it when the opening is asked for.
        while !old.is_dead() {
            std::thread::sleep(Duration::from_millis(5));
        }
        *w.script.lock().unwrap() = "sleep 30";
        let second = w.open().await;
        // Listened for from here on. While the opening waited (its write of the old end goes to
        // the database), the waiter may have written that end first, while the old terminal was
        // still the run's, and said so then: that is its due. Its word follows its write with no
        // wait between, so it cannot come after this.
        let mut ends = w.views.ends();
        assert_eq!(second.view, first.view + 1);
        let new = w.terminals.get_live(&key(1)).await.expect("no new terminal");
        assert!(!Arc::ptr_eq(&old, &new), "a terminal whose client had ended was shown again");
        assert_eq!(w.record().await, on_record(1, &["attach succeeded", "attach running"]));
        // Whoever waited for the old terminal's end comes to write it down as well, now or (when
        // the writing had failed) after a pause. It is not the run's terminal any more: nothing
        // is changed.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!w.views.ended(1, 1, &old).await.unwrap(), "the end of a terminal that is not the run's any more was written down");
        assert!(!new.is_dead(), "the old terminal's end took the new one");
        assert!(w.keeps(&new).await);
        assert_eq!(w.record().await, on_record(1, &["attach succeeded", "attach running"]), "the old terminal's end closed the newer view");
        // Nothing was written for it, so nothing is said: whoever opened the task again says so.
        assert!(ends.try_recv().is_err(), "the end of a terminal that is not the run's any more was said");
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
        assert!(w.views.open(1, None, None).await.is_err(), "a view that could not be written down was opened");
        sqlx::query("DROP TRIGGER no_view").execute(w.db.pool()).await.unwrap();
        assert!(w.views.close(1, first.view).await.unwrap(), "the view that was open could no longer be closed");
        eventually!(term.is_dead(), "the terminal was not ended");
        assert_eq!(w.attached().await, 0);
    }

    /// Findings f5106cb6 and 21189fae. A view's close could not be written
    /// down. Its client has ended by then; but nothing of the view is given
    /// up: its terminal is still the run's, with how its client ended, it is
    /// still the task's newest, and the same close, asked for again, writes
    /// that end down and closes it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_close_that_could_not_be_written_down_can_be_asked_for_again() {
        for (script, pace, settled) in [(LEAVES, PATIENT, "attach succeeded"), ("sleep 30", PACE, "attach unknown")] {
            // Whoever waits for the client's end tries once, and then not again in this test's time:
            // the close that is asked for again is what writes the end down.
            let w = World::pacing(script, Pace { retry: Duration::from_secs(3600), ..pace }).await;
            w.shows(true);
            let opened = w.open().await;
            let term = w.terminal().await;
            if script == LEAVES {
                eventually!(printed(&term).contains("ready"), "{:?}", printed(&term));
            }
            sqlx::query(NO_VIEW_WRITTEN).execute(w.db.pool()).await.unwrap();
            assert!(w.views.close(1, opened.view).await.is_err(), "`{script}`: a close that could not be written down was taken as made");
            assert!(term.is_dead(), "`{script}`: the client was not seen out");
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(w.keeps(&term).await, "`{script}`: the terminal of a view whose close could not be written down was given up");
            assert_eq!(w.record().await, on_record(1, &["attach running"]), "`{script}`");
            sqlx::query("DROP TRIGGER no_view").execute(w.db.pool()).await.unwrap();
            assert!(w.views.close(1, opened.view).await.unwrap(), "`{script}`: a view whose close had failed could not be closed any more");
            assert!(w.terminals.get_any(&key(1)).await.is_none(), "`{script}`: the terminal of a view that was closed was kept");
            assert_eq!(w.record().await, on_record(0, &[settled]), "`{script}`");
        }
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
        let term = w.terminal().await;
        eventually!(term.is_dead(), "the stand-in client did not end");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(w.record().await, on_record(1, &["attach running"]));
        assert!(w.keeps(&term).await, "the terminal whose end is not written down yet was given up");
        sqlx::query("DROP TRIGGER no_view").execute(w.db.pool()).await.unwrap();
        eventually!(w.attached().await == 0, "the end of a client was never written down");
        eventually!(w.terminals.get_any(&key(1)).await.is_none(), "the terminal of a client that had ended was kept");
        assert_eq!(w.ops().await, ["attach succeeded"]);
    }

    /// Whoever shows a task is told when its view's client has ended by
    /// itself: once that end is written down, and not before. An end that
    /// cannot be written yet is said when it has been written.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_end_of_a_client_is_said_once_it_is_written_down() {
        use tokio::sync::broadcast::error::TryRecvError;
        async fn told(ends: &mut tokio::sync::broadcast::Receiver<i64>) -> i64 {
            tokio::time::timeout(Duration::from_secs(5), ends.recv()).await.expect("nobody was told that the view had ended").expect("the views are gone")
        }
        // It ends, and that is written down: said, with the end already on record.
        let w = World::new("echo bye").await;
        w.shows(true);
        let mut ends = w.views.ends();
        w.open().await;
        assert_eq!((told(&mut ends).await, w.attached().await), (1, 0), "the end of a view was said before it was written down");

        // It ends while that cannot be written down: nothing is said until it has been, and
        // then it is said once.
        let w = World::new("echo bye").await;
        sqlx::query(NO_END_WRITTEN).execute(w.db.pool()).await.unwrap();
        w.shows(true);
        let mut ends = w.views.ends();
        w.open().await;
        let term = w.terminal().await;
        eventually!(term.is_dead(), "the stand-in client did not end");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(matches!(ends.try_recv(), Err(TryRecvError::Empty)), "the end of a view was said while it was not written down");
        sqlx::query("DROP TRIGGER no_view").execute(w.db.pool()).await.unwrap();
        assert_eq!((told(&mut ends).await, w.attached().await), (1, 0), "the end of a view was said before it was written down");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(matches!(ends.try_recv(), Err(TryRecvError::Empty)), "the end of a view was said more than once");
    }

    /// Finding 21189fae. The task is opened again after its client has
    /// ended, and before that end is written down. No second client is
    /// started over an opening that is under way on record: while the end
    /// cannot be written, nothing is opened. Once it can be, the opening
    /// writes it down first, by itself, and then starts its client.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_opening_first_writes_down_the_end_of_the_tasks_last_client() {
        // Whoever waits for the client's end tries once, and then not again in this test's time.
        let w = World::pacing("sleep 0.2", Pace { retry: Duration::from_secs(3600), ..PACE }).await;
        sqlx::query(NO_END_WRITTEN).execute(w.db.pool()).await.unwrap();
        w.shows(true);
        w.open().await;
        let old = w.terminal().await;
        eventually!(old.is_dead(), "the stand-in client did not end");
        tokio::time::sleep(Duration::from_millis(300)).await;
        *w.script.lock().unwrap() = "sleep 30";
        assert!(w.views.open(1, None, None).await.is_err(), "a view was opened while the end of the task's last client could not be written down");
        assert!(w.keeps(&old).await, "the terminal whose end is not written down yet was given up");
        assert_eq!(w.record().await, on_record(1, &["attach running"]));
        sqlx::query("DROP TRIGGER no_view").execute(w.db.pool()).await.unwrap();
        let second = w.open().await;
        let new = w.terminals.get_live(&key(1)).await.expect("no new terminal");
        assert!(!Arc::ptr_eq(&old, &new));
        assert_eq!(w.record().await, on_record(1, &["attach succeeded", "attach running"]));
        assert!(w.views.close(1, second.view).await.unwrap());
    }

    /// Finding 21189fae. A view is closed by its client's own key for
    /// leaving. A client that leaves on it has ended by itself, which
    /// settles its opening: the task can be opened again. One that does not
    /// leave is told to end, and what became of its opening is then not
    /// known: no second client is started until the user gives that up.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_view_is_closed_by_its_clients_own_key_for_leaving() {
        let w = World::pacing(LEAVES, PATIENT).await;
        w.shows(true);
        let opened = w.open().await;
        let term = w.terminal().await;
        eventually!(printed(&term).contains("ready"), "{:?}", printed(&term));
        assert!(w.views.close(1, opened.view).await.unwrap());
        assert_eq!(term.exited_cleanly(), Some(true), "the client did not leave on its key: {:?}", printed(&term));
        assert!(w.terminals.get_any(&key(1)).await.is_none());
        assert_eq!(w.record().await, on_record(0, &["attach succeeded"]));
        // Opened again: a new client, and a new opening.
        let again = w.open().await;
        assert_eq!(w.record().await, on_record(1, &["attach succeeded", "attach running"]));
        let second = w.terminal().await;
        eventually!(printed(&second).contains("ready"), "the second client did not start: {:?}", printed(&second));
        assert!(w.views.close(1, again.view).await.unwrap());
        assert_eq!(w.record().await, on_record(0, &["attach succeeded", "attach succeeded"]));

        // This one never reads the key.
        let w = World::new("sleep 30").await;
        w.shows(true);
        let opened = w.open().await;
        let term = w.terminal().await;
        assert!(w.views.close(1, opened.view).await.unwrap());
        assert!(term.is_dead(), "a client that did not leave was left running");
        assert_eq!(term.exited_cleanly(), Some(false));
        assert!(w.terminals.get_any(&key(1)).await.is_none());
        assert_eq!(w.record().await, on_record(0, &["attach unknown"]));
        let refused = w.views.open(1, None, None).await.unwrap().expect_err("a second client was started beside an opening that is not known");
        assert_eq!(refused.code, "operation_unsettled", "{refused:?}");
        assert_eq!(w.record().await, on_record(0, &["attach unknown"]));
    }

    /// A client that was told to end has not ended for that. One that still
    /// runs is not written down as ended: its view stays open, nothing of it
    /// is given up, and the close says so. Its end is written down when it
    /// comes.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_client_that_has_not_ended_is_not_written_down_as_ended() {
        let w = World::pacing(UNMOVED, IMPATIENT).await;
        w.shows(true);
        let opened = w.open().await;
        let term = w.terminal().await;
        eventually!(printed(&term).contains("ready"), "{:?}", printed(&term));
        for _ in 0..2 {
            let said = w.views.close(1, opened.view).await.expect_err("a client that still runs was taken as ended");
            assert!(format!("{said:#}").contains("has not ended"), "{said:#}");
            assert!(!term.is_dead() && w.keeps(&term).await, "the terminal of a client that still runs was given up");
            assert_eq!(w.record().await, on_record(1, &["attach running"]));
        }
        // It is ended from outside, by the id it wrote down itself.
        w.end_the_unmoved_client();
        eventually!(w.attached().await == 0, "the end of a client that ended at last was not written down");
        eventually!(w.terminals.get_any(&key(1)).await.is_none(), "the terminal of a client that had ended was kept");
        assert_eq!(w.ops().await, ["attach unknown"], "a client that was told to end was taken for one that left by itself");
    }

    /// What the key for leaving does to a program that does not read its
    /// keys itself. The terminal takes Ctrl+Z for its own key for stopping
    /// the program. For a shell in one of the app's terminals on this
    /// system that stops nothing: the shell goes on reading. (One case,
    /// pinned as it was measured. A client that is stopped all the same does
    /// not end when told to: see the test of a client that has not ended.)
    #[tokio::test(flavor = "multi_thread")]
    async fn a_key_for_leaving_that_the_client_does_not_read_stops_nothing() {
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.args(["-c", "echo ready; read line; echo \"got <$line>\""]);
        let term = SessionTerminal::spawn_command(&key(1), cmd, None, None).unwrap();
        eventually!(printed(&term).contains("ready"), "{:?}", printed(&term));
        term.write_input(&[LEAVE_KEY]).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        term.write_input(b"still here\n").unwrap();
        eventually!(printed(&term).contains("got <still here>"), "the program was stopped, or was given the key: {:?}", printed(&term));
        tokio::time::timeout(Duration::from_secs(5), term.wait_dead()).await.expect("the program did not end");
        assert_eq!(term.exited_cleanly(), Some(true));
    }

    /// Advisory 3e003e85, findings b0875e6f and 21189fae. Before the area's
    /// database is closed, nothing may be written for a view any more.
    /// `shut_down` sees every client out as a close does (the sessions they
    /// showed run on) and has its end written down; opens and closes no
    /// view afterwards; and says `Ok` only when no such writing is left.
    #[tokio::test(flavor = "multi_thread")]
    async fn shutting_down_sees_the_clients_out_and_waits_for_what_is_being_written_down() {
        // A client that leaves on its key: its opening is settled. One that has to be told to end:
        // what became of its opening is not known.
        for (script, pace, settled) in [(LEAVES, PATIENT, "attach succeeded"), ("sleep 30", PACE, "attach unknown")] {
            let w = World::pacing(script, pace).await;
            w.shows(true);
            w.open().await;
            let term = w.terminal().await;
            if script == LEAVES {
                eventually!(printed(&term).contains("ready"), "{:?}", printed(&term));
            }
            assert_eq!(w.views.shut_down(Duration::from_secs(10)).await, Ok(Quiet::default()), "`{script}`");
            assert!(term.is_dead(), "`{script}`: a client was left running");
            assert!(w.terminals.get_any(&key(1)).await.is_none(), "`{script}`: a terminal was kept");
            assert_eq!(w.record().await, on_record(0, &[settled]), "`{script}`");
            assert!(w.views.open(1, None, None).await.is_err(), "a view was opened by an app that is going away");
            assert!(w.views.close(1, 1).await.is_err(), "a view was closed by an app that had shut its views down");
        }

        // An end that cannot be written down is tried again and again: the shutting down ends that,
        // after one last try. What it leaves is for the next start of the app.
        let w = World::new("echo bye").await;
        sqlx::query(NO_END_WRITTEN).execute(w.db.pool()).await.unwrap();
        w.shows(true);
        w.open().await;
        let term = w.terminal().await;
        eventually!(term.is_dead(), "the stand-in client did not end");
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(w.views.shut_down(Duration::from_secs(5)).await, Ok(Quiet::default()));
        assert_eq!(w.record().await, on_record(1, &["attach running"]));

        // An end that is being written down at that moment is waited for. Here another writer
        // holds the database.
        let w = World::new("sleep 0.3").await;
        w.shows(true);
        w.open().await;
        let term = w.terminal().await;
        let mut held = w.db.pool().acquire().await.unwrap();
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *held).await.unwrap();
        eventually!(term.is_dead(), "the stand-in client did not end");
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(w.views.shut_down(Duration::from_millis(200)).await, Err(StillEnding), "the shutting down did not wait for an end that was being written down");
        sqlx::query("ROLLBACK").execute(&mut *held).await.unwrap();
        drop(held);
        assert_eq!(w.views.shut_down(Duration::from_secs(5)).await, Ok(Quiet::default()));
        assert_eq!(w.record().await, on_record(0, &["attach succeeded"]), "an end that was being written down was cut short");

        // An opening that is under way is waited for as well. Its client is started, and seen out at once.
        let w = World::new("sleep 30").await;
        w.shows(false);
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *w.list.gate.lock().unwrap() = Some(gate.clone());
        let opening = tokio::spawn({
            let views = w.views.clone();
            async move { views.open(1, None, None).await.unwrap() }
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(w.views.shut_down(Duration::from_millis(200)).await, Err(StillEnding), "the shutting down did not wait for an opening that was under way");
        *w.list.gate.lock().unwrap() = None;
        gate.add_permits(8);
        assert!(opening.await.unwrap().is_ok());
        assert_eq!(w.views.shut_down(Duration::from_secs(10)).await, Ok(Quiet::default()));
        assert!(w.terminals.get_any(&key(1)).await.is_none(), "the client of an opening that was under way was left running");
        assert_eq!(w.record().await, on_record(0, &["attach unknown"]));
    }

    /// Finding 4ad4b7fa, with a real terminal. A stop of the task's session,
    /// and a removal, end the task's view themselves: the client is seen out
    /// by its own key and its end is written down before the session is told
    /// anything, and the view is given up.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_and_a_removal_end_the_tasks_view_first() {
        use crate::native::runner::Actor;
        for removal in [false, true] {
            let w = World::pacing(LEAVES, PATIENT).await;
            w.shows(true);
            let opened = w.open().await;
            let term = w.terminal().await;
            eventually!(printed(&term).contains("ready"), "{:?}", printed(&term));
            let report = if removal { w.runner.remove(1, Actor::User, None).await.unwrap() } else { w.runner.stop(1, Actor::User).await.unwrap() };
            let (code, command, op) = if removal { ("removed", "remove 2db186c2", "remove succeeded") } else { ("stopped", "stop 2db186c2", "stop succeeded") };
            assert_eq!(report.code, code, "{report:?}");
            assert_eq!(*w.list.told.lock().unwrap(), [(command.to_string(), false)], "the session was told while the client of its view still ran");
            assert_eq!(term.exited_cleanly(), Some(true), "the client was not seen out by its own key: {:?}", printed(&term));
            assert!(w.terminals.get_any(&key(1)).await.is_none(), "the terminal of a view that was ended was kept");
            assert_eq!(w.record().await, on_record(0, &["attach succeeded", op]));
            assert!(!w.views.close(1, opened.view).await.unwrap(), "the view that was ended was still the task's newest");
        }

        // A client that has not ended does not keep the session from being stopped. Its view
        // stays open on record, and its end is written down when it comes.
        let w = World::pacing(UNMOVED, IMPATIENT).await;
        w.shows(true);
        w.open().await;
        let term = w.terminal().await;
        eventually!(printed(&term).contains("ready"), "{:?}", printed(&term));
        let report = w.runner.stop(1, Actor::User).await.unwrap();
        assert_eq!(report.code, "stopped", "{report:?}");
        assert!(report.text.contains("has not ended"), "{}", report.text);
        assert!(!term.is_dead() && w.keeps(&term).await, "the terminal of a client that still runs was given up");
        assert_eq!(w.record().await, on_record(1, &["attach running", "stop succeeded"]));
        w.end_the_unmoved_client();
        eventually!(w.attached().await == 0, "the end of a client that ended at last was not written down");
        assert_eq!(w.ops().await, ["attach unknown", "stop succeeded"]);
    }

    /// Advisory bee69f3d. A client that minds neither its key for leaving nor
    /// being told to end is still there when the shutting down is through
    /// with it. Nothing is being written for a view any more, so the
    /// database can be closed. But that is not "every client has ended":
    /// the shutting down says which runs' clients it left running. Nothing
    /// is written down for them, so their openings stand as under way, and
    /// the next start of the app takes them as not known.
    #[tokio::test(flavor = "multi_thread")]
    async fn shutting_down_says_which_clients_it_left_running() {
        let w = World::pacing(UNMOVED, IMPATIENT).await;
        w.shows(true);
        w.open().await;
        let term = w.terminal().await;
        eventually!(printed(&term).contains("ready"), "{:?}", printed(&term));
        assert_eq!(w.views.shut_down(Duration::from_secs(10)).await, Ok(Quiet { still_running: vec![1], untouched: vec![] }));
        assert!(!term.is_dead(), "the stand-in client ended after all");
        assert_eq!(w.record().await, on_record(1, &["attach running"]), "something was written down for a client that has not ended");
        // Asked again, it says the same.
        assert_eq!(w.views.shut_down(Duration::from_secs(5)).await, Ok(Quiet { still_running: vec![1], untouched: vec![] }));
        w.end_the_unmoved_client();
        // The next start of the app: no view is open, and what became of that opening is not known.
        w.follow_ups.clear_attached().await.unwrap();
        let found: Vec<_> = w.runner.reconcile().await.unwrap().into_iter().map(|report| report.code).collect();
        assert_eq!(found, ["outcome_unknown"]);
        assert_eq!(w.record().await, on_record(0, &["attach unknown"]));

        // A client that ended, with an end that could not be written down, is not among them: it
        // is not running. (Its opening is found by the next start in the same way.)
        let w = World::new("echo bye").await;
        sqlx::query(NO_END_WRITTEN).execute(w.db.pool()).await.unwrap();
        w.shows(true);
        w.open().await;
        let term = w.terminal().await;
        eventually!(term.is_dead(), "the stand-in client did not end");
        assert_eq!(w.views.shut_down(Duration::from_secs(5)).await, Ok(Quiet::default()));
    }

    /// The reviewer's follow-up to advisory bee69f3d. Nothing of a run can
    /// be read when the app goes away: its client is not asked to leave
    /// (what became of it could not be written down), and it is still
    /// running when the shutting down is through. It is named too, apart
    /// from the clients that were told to end and did not.
    #[tokio::test(flavor = "multi_thread")]
    async fn shutting_down_says_which_clients_it_never_asked_to_leave() {
        let w = World::new("sleep 30").await;
        w.shows(true);
        w.open().await;
        let term = w.terminal().await;
        w.db.close().await;
        assert_eq!(w.views.shut_down(Duration::from_secs(10)).await, Ok(Quiet { still_running: vec![], untouched: vec![1] }));
        assert!(!term.is_dead(), "a client was ended although nothing could be written down for it");
        assert!(!term.told_to_end());
        term.kill();
    }

    /// Finding b0875e6f. Whoever is to write for a view is counted before it
    /// looks for the closing word. Here a caller is held between the two: a
    /// shutting down that begins meanwhile is not done before that caller
    /// is, and the caller is then turned away.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_caller_that_is_counted_is_waited_for_and_then_turned_away() {
        let w = World::new("sleep 30").await;
        let (reached, at_the_gap) = std::sync::mpsc::channel();
        let (go_on, may_go_on) = std::sync::mpsc::channel::<()>();
        let may_go_on = Mutex::new(may_go_on);
        *w.views.between_the_steps.lock().unwrap() = Some(Arc::new(move || {
            reached.send(()).unwrap();
            may_go_on.lock().unwrap().recv().unwrap();
        }));
        let caller = std::thread::spawn({
            let views = w.views.clone();
            move || views.counted().is_some()
        });
        at_the_gap.recv_timeout(Duration::from_secs(5)).expect("the caller never got between its two steps");
        assert_eq!(w.views.shut_down(Duration::from_millis(200)).await, Err(StillEnding), "the shutting down was done while a caller was between its two steps");
        go_on.send(()).unwrap();
        assert!(!caller.join().unwrap(), "a caller was let in after the closing word");
        *w.views.between_the_steps.lock().unwrap() = None;
        assert_eq!(w.views.shut_down(Duration::from_secs(5)).await, Ok(Quiet::default()));
    }

    /// Finding b0875e6f. A terminal could not be made; what is written down
    /// for that comes after the making has failed. The shutting down waits
    /// for it too. Here another writer holds the database at that moment.
    #[tokio::test(flavor = "multi_thread")]
    async fn shutting_down_waits_for_what_is_written_after_a_terminal_could_not_be_made() {
        let w = World::new("sleep 30").await;
        w.shows(true);
        let (reached, at_the_client) = std::sync::mpsc::channel();
        let (go_on, may_go_on) = std::sync::mpsc::channel::<()>();
        let may_go_on = Mutex::new(may_go_on);
        *w.no_client.lock().unwrap() = Some(Arc::new(move || {
            reached.send(()).unwrap();
            may_go_on.lock().unwrap().recv().unwrap();
        }));
        let opening = tokio::spawn({
            let views = w.views.clone();
            async move { views.open(1, None, None).await.unwrap() }
        });
        // The opening is written down, and its client is being made. Now another writer takes
        // the database, and the making fails.
        at_the_client.recv_timeout(Duration::from_secs(5)).expect("no client was asked for");
        let mut held = w.db.pool().acquire().await.unwrap();
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *held).await.unwrap();
        go_on.send(()).unwrap();
        assert_eq!(w.views.shut_down(Duration::from_millis(300)).await, Err(StillEnding), "the shutting down was done before what a failed terminal leaves to write was written");
        assert_eq!(w.record().await, on_record(1, &["attach running"]));
        sqlx::query("ROLLBACK").execute(&mut *held).await.unwrap();
        drop(held);
        let report = opening.await.unwrap().expect_err("a view was opened with no client");
        assert_eq!(report.code, "outcome_unknown", "{report:?}");
        assert_eq!(w.views.shut_down(Duration::from_secs(5)).await, Ok(Quiet::default()));
        assert_eq!(w.record().await, on_record(0, &["attach unknown"]));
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
        let term = SessionTerminal::spawn_command(&key(1), client("2db186c2", None).unwrap(), Some(dir.path().to_path_buf()), None).unwrap();
        tokio::time::timeout(Duration::from_secs(10), term.wait_dead()).await.expect("the stand-in client did not end");
        assert_eq!(std::fs::read_to_string(dir.path().join("args")).unwrap(), "attach 2db186c2\n", "{}", printed(&term));
        let env = std::fs::read_to_string(dir.path().join("env")).unwrap();
        for name in env.lines().map(|line| line.split('=').next().unwrap()) {
            assert!(KEPT_VARIABLES.contains(&name) || ["PWD", "SHLVL", "_", "OLDPWD"].contains(&name), "{name} reached the client");
        }
        assert!(env.lines().any(|line| line.starts_with("PATH=")), "{env}");
        // A short id that is none makes no command.
        assert!(client("not-a-short-id", None).is_err());
    }
}
