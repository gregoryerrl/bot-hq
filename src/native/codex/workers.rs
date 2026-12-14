//! The worker homes' daemons as the planner holds them: one connection per
//! worker home, which carries every call of the runs there (and so their
//! threads' subscriptions) for as long as it is open and its daemon is the
//! generation it was opened to. Before every dispatch the home and its
//! daemon are checked from the start on a connection of their own, opened
//! for that and closed after; the held connection carries the dispatch only
//! when the daemon checked is the one it is connected to.

use super::census;
use super::daemon::{self, Refusal, WorkerHome};
use super::rpc::{Client, Incoming};
use super::runs::{Call, Fences};
use futures::future::BoxFuture;
use serde_json::json;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A worker home's daemon as a run's calls reach it.
pub trait Daemon: Send + Sync {
    fn call(&self) -> &dyn Call;
    /// The daemon's generation now.
    fn generation_now(&self) -> Result<String, Refusal>;
    /// The CLI's and the daemon's versions, as attested.
    fn versions(&self) -> (Option<String>, Option<String>);
    /// The newest context readings this connection heard of `thread`
    /// (`thread/tokenUsage/updated`), one per turn, oldest first, at most
    /// [`USAGE_TURNS`]: never another thread's.
    fn usage(&self, _thread: &str) -> Vec<Usage> {
        Vec::new()
    }
}

/// One context reading of a thread's turn, as the daemon sent it: the
/// window Codex runs the thread with (`modelContextWindow`: its own share of
/// the model's window), the last model call's input, the thread's running
/// total, and when it was heard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    pub turn: String,
    pub window: Option<i64>,
    pub last_input: Option<i64>,
    pub total: Option<i64>,
    pub seen_at: String,
}

/// How many turns' readings are kept per thread: a reading of a counted turn
/// is still there when a newer turn has begun before the next look.
pub const USAGE_TURNS: usize = 4;

/// The readings a connection heard, by thread.
type Usages = Arc<std::sync::Mutex<HashMap<String, std::collections::VecDeque<Usage>>>>;

/// Keep a `thread/tokenUsage/updated` notification's reading under its own
/// thread and turn (a later one of the same turn replaces it). One without a
/// thread or a turn is not kept.
fn heard_usage(usages: &Usages, params: &serde_json::Value) {
    let (Some(thread), Some(turn)) = (params["threadId"].as_str(), params["turnId"].as_str()) else {
        return;
    };
    let usage = &params["tokenUsage"];
    let reading = Usage {
        turn: turn.to_string(),
        window: usage["modelContextWindow"].as_i64(),
        last_input: usage["last"]["inputTokens"].as_i64(),
        total: usage["total"]["totalTokens"].as_i64(),
        seen_at: crate::native::db::now(),
    };
    let mut usages = usages.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let kept = usages.entry(thread.to_string()).or_default();
    kept.retain(|one| one.turn != reading.turn);
    kept.push_back(reading);
    while kept.len() > USAGE_TURNS {
        kept.pop_front();
    }
}

/// The worker homes' daemons as the planner holds them: [`Workers`], or the
/// tests' fake.
pub trait Daemons: Send + Sync {
    /// The daemon of `home`, attested for a run in `worktree` (asked before
    /// every dispatch).
    fn ready<'a>(&'a self, home: &'a Path, worktree: &'a Path) -> BoxFuture<'a, Result<Arc<dyn Daemon>, Refusal>>;
    /// The daemon of `home` for an observation, a stop or a removal: the
    /// open connection, or a new one, opened and checked as at first. Only
    /// a daemon that is serving: nothing but `start` (a removal's archive)
    /// starts one that is not, so an observation never hides a daemon's
    /// death by starting another (refused `daemon_down`).
    fn open_conn<'a>(&'a self, home: &'a Path, start: bool) -> BoxFuture<'a, Result<Arc<dyn Daemon>, Refusal>>;
    /// The runs' fences ([`Fences`]).
    fn fences(&self) -> &Fences;
    /// Whether the daemon process a generation names is alive ([`census::alive`]).
    fn alive(&self, generation: &str) -> census::Alive {
        census::alive(generation)
    }
    /// What may still run of what a dead daemon started ([`census::census`]).
    fn census(&self, session: u32, worktree: &Path) -> Result<Vec<census::Survivor>, String> {
        census::census(session, worktree)
    }
}

/// One open, attested connection to a worker home's daemon.
pub struct Conn {
    pub client: Client,
    pub home: WorkerHome,
    /// The daemon's generation when the connection was opened.
    pub generation: String,
    pub cli: Option<String>,
    pub server: Option<String>,
    usages: Usages,
}

impl Daemon for Conn {
    fn call(&self) -> &dyn Call {
        &self.client
    }

    /// The daemon's generation now, read from its own record: refused when
    /// it is no longer the generation this connection was opened to, so
    /// nothing read on it is said to be another daemon's.
    fn generation_now(&self) -> Result<String, Refusal> {
        let now = self.home.generation()?.key();
        if now != self.generation {
            return Err(("daemon_replaced", format!("the worker daemon is {now}, not {} this connection was opened to", self.generation)));
        }
        Ok(now)
    }

    fn versions(&self) -> (Option<String>, Option<String>) {
        (self.cli.clone(), self.server.clone())
    }

    fn usage(&self, thread: &str) -> Vec<Usage> {
        self.usages.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(thread).map(|kept| kept.iter().cloned().collect()).unwrap_or_default()
    }
}

impl Daemons for Workers {
    fn ready<'a>(&'a self, home: &'a Path, worktree: &'a Path) -> BoxFuture<'a, Result<Arc<dyn Daemon>, Refusal>> {
        Box::pin(async move { self.ready_conn(home, worktree).await.map(|conn| conn as Arc<dyn Daemon>) })
    }

    fn open_conn<'a>(&'a self, home: &'a Path, start: bool) -> BoxFuture<'a, Result<Arc<dyn Daemon>, Refusal>> {
        Box::pin(async move { self.conn_of(home, start).await.map(|conn| conn as Arc<dyn Daemon>) })
    }

    fn fences(&self) -> &Fences {
        &self.fences
    }
}

pub struct Workers {
    /// The app's environment, from which a daemon command takes only what
    /// it names ([`daemon::daemon_command`]).
    app_env: Vec<(OsString, OsString)>,
    /// The user's home, against which a worker home is checked.
    user_home: PathBuf,
    conns: tokio::sync::Mutex<HashMap<PathBuf, Arc<Conn>>>,
    pub fences: Fences,
    /// How many connections were opened (for the tests).
    opened: std::sync::atomic::AtomicUsize,
}

impl Workers {
    pub fn new(app_env: Vec<(OsString, OsString)>, user_home: PathBuf) -> Self {
        Self { app_env, user_home, conns: Default::default(), fences: Fences::default(), opened: Default::default() }
    }

    /// The app's own: its environment and its user's home. A worker home's
    /// daemon commands run that home's own pinned CLI
    /// ([`WorkerHome::cli`](super::daemon::WorkerHome::cli)), never the
    /// `codex` on the app's PATH.
    pub fn of_the_app() -> Option<Self> {
        let user_home = crate::paths::home_dir().ok()?;
        Some(Self::new(std::env::vars_os().collect(), user_home))
    }

    /// The connection to `home`'s daemon, attested for a run in `worktree`:
    /// the home and its pin, the daemon serving the pinned version, the
    /// account, the effective configuration for that worktree, the daemon's
    /// own settings, no remote control, no MCP server, no requirements, and
    /// the same daemon generation from the first check to the last. Asked
    /// before every dispatch, and checked on a NEW connection, opened and
    /// checked from the start: nothing a check found before is trusted (a
    /// home that gained a hook file or lost its sign-in since is refused
    /// now). What is answered is the connection held for the home when it is
    /// still open and connected to the very daemon just checked (the same
    /// generation, read again after the check): it carries the subscriptions
    /// of the home's other runs, and dropping it could end them before their
    /// own rest. Otherwise the checked connection is held from now on (the
    /// one before, if any, was to a daemon that is gone, or had closed).
    pub async fn ready_conn(&self, home: &Path, worktree: &Path) -> Result<Arc<Conn>, Refusal> {
        let mut conns = self.conns.lock().await;
        let checked = self.open(home, true).await?;
        Self::attest(&checked, worktree).await?;
        if let Some(held) = conns.get(home) {
            if !held.client.is_closed() && held.generation == checked.generation && held.generation_now().is_ok() {
                return Ok(held.clone());
            }
        }
        let checked = Arc::new(checked);
        conns.insert(home.to_path_buf(), checked.clone());
        Ok(checked)
    }

    /// The connection already open to `home`'s daemon while it is still
    /// open and the daemon is still the generation it was opened to, for an
    /// observation; otherwise a new one, opened and checked from the start
    /// (the daemon started first only when `start`).
    pub async fn conn_of(&self, home: &Path, start: bool) -> Result<Arc<Conn>, Refusal> {
        let mut conns = self.conns.lock().await;
        if let Some(conn) = conns.get(home).filter(|conn| !conn.client.is_closed() && conn.generation_now().is_ok()) {
            return Ok(conn.clone());
        }
        conns.remove(home);
        let conn = Arc::new(self.open(home, start).await?);
        conns.insert(home.to_path_buf(), conn.clone());
        Ok(conn)
    }

    async fn open(&self, given: &Path, start: bool) -> Result<Conn, Refusal> {
        self.opened.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let home = WorkerHome::check(given, &self.user_home)?;
        let version = if start { daemon::ensure_serving(&home, &self.app_env).await? } else { daemon::serving(&home, &self.app_env).await? };
        let socket = home.socket()?;
        // The generation that answers on this socket: read before the connection and again
        // after its opening; the same both times, or nothing is said to be that daemon's.
        let generation = home.generation()?.key();
        let (client, incoming) = connect(&socket).await?;
        let usages = Usages::default();
        drain(incoming, usages.clone());
        let init = client.initialize(env!("CARGO_PKG_VERSION")).await.map_err(failure)?;
        let account = client.request("account/read", json!({})).await.map_err(failure)?;
        daemon::attest_opening(&init, &account, &home)?;
        let after = home.generation()?.key();
        if after != generation || home.socket()? != socket {
            return Err(("daemon_replaced", format!("the worker daemon was replaced while it was connected to ({generation} → {after})")));
        }
        Ok(Conn { client, home, generation, cli: version.cli.clone(), server: version.app_server.clone(), usages })
    }

    async fn attest(conn: &Conn, worktree: &Path) -> Result<(), Refusal> {
        conn.home.check_pinned()?;
        let client = &conn.client;
        let config = client.request("config/read", json!({"cwd": worktree, "includeLayers": true})).await.map_err(failure)?;
        daemon::attest_config(&config, &conn.home)?;
        conn.home.check_daemon_settings()?;
        let remote = client.request("remoteControl/status/read", json!({})).await.map_err(failure)?;
        let mcp = client.request("mcpServerStatus/list", json!({})).await.map_err(failure)?;
        daemon::attest_live(&remote, &mcp)?;
        daemon::attest_requirements(&client.request("configRequirements/read", json!({})).await.map_err(failure)?)?;
        let now = conn.generation_now()?;
        if now != conn.generation {
            return Err(("daemon_replaced", format!("the worker daemon was replaced while it was attested ({} → {now})", conn.generation)));
        }
        Ok(())
    }
}

#[cfg(unix)]
async fn connect(socket: &Path) -> Result<(Client, tokio::sync::mpsc::UnboundedReceiver<Incoming>), Refusal> {
    Client::connect(socket).await.map_err(|failed| ("daemon_down", format!("{failed:#}")))
}

#[cfg(not(unix))]
async fn connect(_: &Path) -> Result<(Client, tokio::sync::mpsc::UnboundedReceiver<Incoming>), Refusal> {
    Err(("worker_unsupported", "a Codex worker runs on macOS only".into()))
}

fn failure(failed: super::rpc::Failure) -> Refusal {
    ("daemon_call", failed.to_string())
}

/// What the daemon sends unasked is read and dropped, but a context reading
/// (`thread/tokenUsage/updated`, kept by thread and turn: [`heard_usage`]):
/// what a run did is read from its thread's own record. A request of the
/// daemon's is answered by the client itself
/// ([`super::rpc::answer_server_request`]) and logged here.
fn drain(mut incoming: tokio::sync::mpsc::UnboundedReceiver<Incoming>, usages: Usages) {
    tokio::spawn(async move {
        while let Some(heard) = incoming.recv().await {
            match heard {
                Incoming::Answered(asked) => tracing::info!(method = %asked.method, "a Codex worker's daemon asked something; it was refused"),
                Incoming::Closed => break,
                Incoming::Notification(note) if note.method == "thread/tokenUsage/updated" => heard_usage(&usages, &note.params),
                Incoming::Notification(_) => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Readings are kept by thread and turn: a later reading of a turn
    /// replaces its earlier one, another thread's never mixes in, at most
    /// [`USAGE_TURNS`] turns are kept, and a reading naming no turn is not.
    #[test]
    fn context_readings_are_kept_by_thread_and_turn() {
        let usages = Usages::default();
        let note = |thread: &str, turn: &str, last: i64| json!({"threadId": thread, "turnId": turn, "tokenUsage": {"total": {"totalTokens": last * 2}, "last": {"inputTokens": last}, "modelContextWindow": 475_000}});
        heard_usage(&usages, &note("a", "t1", 10));
        heard_usage(&usages, &note("a", "t1", 20));
        heard_usage(&usages, &note("b", "t9", 99));
        heard_usage(&usages, &json!({"threadId": "a", "tokenUsage": {}}));
        let a: Vec<_> = usages.lock().unwrap()["a"].iter().cloned().collect();
        assert_eq!(a.len(), 1);
        assert_eq!((a[0].turn.as_str(), a[0].window, a[0].last_input, a[0].total), ("t1", Some(475_000), Some(20), Some(40)));
        for turn in ["t2", "t3", "t4", "t5"] {
            heard_usage(&usages, &note("a", turn, 1));
        }
        let turns: Vec<String> = usages.lock().unwrap()["a"].iter().map(|one| one.turn.clone()).collect();
        assert_eq!(turns, ["t2", "t3", "t4", "t5"]);
        assert_eq!(usages.lock().unwrap()["b"][0].last_input, Some(99));
    }

    /// Against a real worker home (no model turn), two runs on one home:
    /// every dispatch's check opens a connection of its own, and the
    /// connection that carries the first run's thread (and its subscription)
    /// is the one the second run's dispatch and every observation use; it is
    /// never dropped while its daemon stands.
    #[tokio::test]
    #[ignore = "needs a signed-in, pinned worker home"]
    async fn live_two_runs_on_one_home_share_the_held_connection_and_each_dispatch_is_checked_anew() {
        use std::sync::atomic::Ordering;
        let home = PathBuf::from(std::env::var("BHQ_CODEX_WORKER_HOME").expect("BHQ_CODEX_WORKER_HOME"));
        let worktree = std::fs::canonicalize(std::env::var("BHQ_CODEX_WORKTREE").expect("BHQ_CODEX_WORKTREE")).unwrap();
        let workers = Workers::of_the_app().unwrap();
        let first = workers.ready_conn(&home, &worktree).await.unwrap();
        assert_eq!(workers.opened.load(Ordering::Relaxed), 1);
        // The first run's thread, started (and so subscribed) on the held connection.
        let started = first.client.request("thread/start", json!({"cwd": worktree, "model": "gpt-6.2-sol"})).await.unwrap();
        let thread = daemon::check_thread(&started, &worktree).unwrap();
        let second = workers.ready_conn(&home, &worktree).await.unwrap();
        assert_eq!(workers.opened.load(Ordering::Relaxed), 2, "the second dispatch was not checked on a connection of its own");
        assert!(Arc::ptr_eq(&first, &second), "the connection carrying the first run's thread was replaced");
        assert!(!first.client.is_closed());
        let observed = workers.conn_of(&home, false).await.unwrap();
        assert!(Arc::ptr_eq(&observed, &first));
        assert_eq!(workers.opened.load(Ordering::Relaxed), 2);
        assert_eq!(observed.generation_now().unwrap(), observed.generation);
        first.client.request("thread/unsubscribe", json!({"threadId": thread})).await.unwrap();
        println!("generation {} thread {thread}", observed.generation);
    }
}
