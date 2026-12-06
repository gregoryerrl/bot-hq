//! The worker homes' daemons as the planner holds them: before every
//! dispatch a new connection to the worker home's daemon, opened and checked
//! from the start; for observations the newest such connection, while it is
//! open and its daemon is the generation it was opened to, or else a new one.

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
}

/// The worker homes' daemons as the planner holds them: [`Workers`], or the
/// tests' fake.
pub trait Daemons: Send + Sync {
    /// The daemon of `home`, attested for a run in `worktree` (asked before
    /// every dispatch).
    fn ready<'a>(&'a self, home: &'a Path, worktree: &'a Path) -> BoxFuture<'a, Result<Arc<dyn Daemon>, Refusal>>;
    /// The daemon of `home` for an observation: the open connection, or a
    /// new one, opened and checked as at first.
    fn open_conn<'a>(&'a self, home: &'a Path) -> BoxFuture<'a, Result<Arc<dyn Daemon>, Refusal>>;
    /// The runs' fences ([`Fences`]).
    fn fences(&self) -> &Fences;
}

/// One open, attested connection to a worker home's daemon.
pub struct Conn {
    pub client: Client,
    pub home: WorkerHome,
    /// The daemon's generation when the connection was opened.
    pub generation: String,
    pub cli: Option<String>,
    pub server: Option<String>,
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
}

impl Daemons for Workers {
    fn ready<'a>(&'a self, home: &'a Path, worktree: &'a Path) -> BoxFuture<'a, Result<Arc<dyn Daemon>, Refusal>> {
        Box::pin(async move { self.ready_conn(home, worktree).await.map(|conn| conn as Arc<dyn Daemon>) })
    }

    fn open_conn<'a>(&'a self, home: &'a Path) -> BoxFuture<'a, Result<Arc<dyn Daemon>, Refusal>> {
        Box::pin(async move { self.conn_of(home).await.map(|conn| conn as Arc<dyn Daemon>) })
    }

    fn fences(&self) -> &Fences {
        &self.fences
    }
}

pub struct Workers {
    /// The `codex` program, found on the app's PATH.
    program: OsString,
    /// The app's environment, from which a daemon command takes only what
    /// it names ([`daemon::daemon_command`]).
    app_env: Vec<(OsString, OsString)>,
    /// The user's home, against which a worker home is checked.
    user_home: PathBuf,
    conns: tokio::sync::Mutex<HashMap<PathBuf, Arc<Conn>>>,
    pub fences: Fences,
}

impl Workers {
    pub fn new(program: OsString, app_env: Vec<(OsString, OsString)>, user_home: PathBuf) -> Self {
        Self { program, app_env, user_home, conns: Default::default(), fences: Fences::default() }
    }

    /// The app's own: `codex` on its PATH, its environment, its user's home.
    pub fn of_the_app() -> Option<Self> {
        let user_home = std::env::var_os("HOME").map(PathBuf::from)?;
        Some(Self::new("codex".into(), std::env::vars_os().collect(), user_home))
    }

    /// The connection to `home`'s daemon, attested for a run in `worktree`:
    /// the home and its pin, the daemon serving the pinned version, the
    /// account, the effective configuration for that worktree, the daemon's
    /// own settings, no remote control, no MCP server, no requirements, and
    /// the same daemon generation from the first check to the last. Asked
    /// before every dispatch, and answered on a NEW connection, opened and
    /// checked from the start: nothing a check found before is trusted (a
    /// home that gained a hook file or lost its sign-in since is refused
    /// now). The new connection replaces the one observations use.
    pub async fn ready_conn(&self, home: &Path, worktree: &Path) -> Result<Arc<Conn>, Refusal> {
        let mut conns = self.conns.lock().await;
        conns.remove(home);
        let conn = Arc::new(self.open(home).await?);
        Self::attest(&conn, worktree).await?;
        conns.insert(home.to_path_buf(), conn.clone());
        Ok(conn)
    }

    /// The connection already open to `home`'s daemon while it is still
    /// open and the daemon is still the generation it was opened to, for an
    /// observation; otherwise a new one, opened and checked from the start.
    pub async fn conn_of(&self, home: &Path) -> Result<Arc<Conn>, Refusal> {
        let mut conns = self.conns.lock().await;
        if let Some(conn) = conns.get(home).filter(|conn| !conn.client.is_closed() && conn.generation_now().is_ok()) {
            return Ok(conn.clone());
        }
        conns.remove(home);
        let conn = Arc::new(self.open(home).await?);
        conns.insert(home.to_path_buf(), conn.clone());
        Ok(conn)
    }

    async fn open(&self, given: &Path) -> Result<Conn, Refusal> {
        let home = WorkerHome::check(given, &self.user_home)?;
        let version = daemon::ensure_serving(&self.program, &home, &self.app_env).await?;
        let socket = home.socket()?;
        // The generation that answers on this socket: read before the connection and again
        // after its opening; the same both times, or nothing is said to be that daemon's.
        let generation = home.generation()?.key();
        let (client, incoming) = connect(&socket).await?;
        drain(incoming);
        let init = client.initialize(env!("CARGO_PKG_VERSION")).await.map_err(failure)?;
        let account = client.request("account/read", json!({})).await.map_err(failure)?;
        daemon::attest_opening(&init, &account, &home)?;
        let after = home.generation()?.key();
        if after != generation || home.socket()? != socket {
            return Err(("daemon_replaced", format!("the worker daemon was replaced while it was connected to ({generation} → {after})")));
        }
        Ok(Conn { client, home, generation, cli: version.cli.clone(), server: version.app_server.clone() })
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
    Err(("worker_unsupported", "a Codex worker runs on macOS and Linux only".into()))
}

fn failure(failed: super::rpc::Failure) -> Refusal {
    ("daemon_call", failed.to_string())
}

/// What the daemon sends unasked is read and dropped: what a run did is read
/// from its thread's own record. A request of the daemon's is answered by
/// the client itself ([`super::rpc::answer_server_request`]) and logged here.
fn drain(mut incoming: tokio::sync::mpsc::UnboundedReceiver<Incoming>) {
    tokio::spawn(async move {
        while let Some(heard) = incoming.recv().await {
            match heard {
                Incoming::Answered(asked) => tracing::info!(method = %asked.method, "a Codex worker's daemon asked something; it was refused"),
                Incoming::Closed => break,
                Incoming::Notification(_) => {}
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against a real worker home (no model turn): every dispatch's check is
    /// answered on a connection opened and checked anew — never the one a
    /// check before used — and an observation then uses that newest one
    /// while its daemon is still the generation it was opened to.
    #[tokio::test]
    #[ignore = "needs a signed-in, pinned worker home"]
    async fn live_every_dispatch_is_checked_on_a_new_connection() {
        let home = PathBuf::from(std::env::var("BHQ_CODEX_WORKER_HOME").expect("BHQ_CODEX_WORKER_HOME"));
        let worktree = std::fs::canonicalize(std::env::var("BHQ_CODEX_WORKTREE").expect("BHQ_CODEX_WORKTREE")).unwrap();
        let workers = Workers::of_the_app().unwrap();
        let first = workers.ready_conn(&home, &worktree).await.unwrap();
        let second = workers.ready_conn(&home, &worktree).await.unwrap();
        assert!(!Arc::ptr_eq(&first, &second), "a dispatch was checked on a connection opened before");
        assert_eq!(first.generation, second.generation);
        let observed = workers.conn_of(&home).await.unwrap();
        assert!(Arc::ptr_eq(&observed, &second));
        assert_eq!(observed.generation_now().unwrap(), observed.generation);
        println!("generation {}", observed.generation);
    }
}
