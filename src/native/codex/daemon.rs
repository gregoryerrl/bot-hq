//! The worker home, its app-server daemon, and the pilot posture — what is
//! checked before any brief leaves for a Codex worker (Stage B item 1; the
//! probe record `stage-b/codex-worker-probe.md` in the project library says
//! what each check rests on).
//!
//! **Attested, never configured.** The posture lives in the worker home's
//! own `config.toml` (an inline thread profile makes every turn fail, and the
//! daemon drops `-c` given at its start: probe §2–§3). Nothing here writes
//! that file, the daemon's settings or its package. The planner reads what
//! is in force and refuses to send work when any of it differs:
//! - the home: canonical, the user's, signed in, not a reviewer's or the
//!   user's own ([`WorkerHome::check`]);
//! - the daemon: pinned to [`PINNED`] (a `local-` package and no scheduled
//!   updater, which restarts the daemon under running work: probe §1), its
//!   versions ([`attest_version`]), the process serving the socket
//!   ([`Generation`]) and the socket's ownership ([`WorkerHome::socket`]);
//! - the effective configuration for the task's own worktree, its layers
//!   included ([`attest_config`]);
//! - every thread it starts or resumes ([`check_thread`]).
//!
//! **Never stopped, restarted or updated here.** `daemon start` is the only
//! verb that changes anything, and only when `daemon version` says stopped.
//!
//! **The worker's CLI is its home's own pinned copy** ([`WorkerHome::cli`]):
//! `bin/codex` in the package the home selects, the very binary the daemon
//! runs, checked before every command. Never the `codex` on the app's PATH:
//! that one serves the classic connector, is updated on its own schedule,
//! and a newer one there would make `daemon version` report a CLI that is
//! not [`PINNED`] and refuse every worker turn (measured December 14, 2026:
//! PATH's 0.177.4 against the home's pinned 0.172.0).
//!
//! **A daemon's generation** is the process serving the socket: its pid with
//! the start time and boot the daemon itself records in `daemon.pid`. A
//! restart or a forced death gives a new one, and work the old one ran may
//! have survived it unlisted (probe §8), so a changed generation is what
//! makes a stop or a rest uncertain.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

/// The Codex CLI and app-server version the worker is pinned to.
pub const PINNED: &str = "0.172.0";

/// The permission profile the worker home's `config.toml` defines and makes
/// the default.
pub const PROFILE: &str = "bhq-worker";

/// The features the worker home's `config.toml` turns off: the classic
/// connector's list, plus the in-app chat and dictation, hooks and code mode
/// (probe §3). Each must read `false` in the effective configuration.
pub const DISABLED_FEATURES: &[&str] = &[
    "apps",
    "browser_annotation_api",
    "browser_use",
    "browser_use_external",
    "browser_use_full_cdp_access",
    "code_mode",
    "collaboration_modes",
    "computer_use",
    "goals",
    "hooks",
    "image_generation",
    "in_app_browser",
    "in_app_chat",
    "in_app_dictation",
    "in_app_local_automation",
    "in_app_voice",
    "memories",
    "multi_agent",
    "multi_agent_v2",
    "plugin_sharing",
    "plugins",
    "realtime_conversation",
    "recommended_plugins",
    "remote_plugin",
    "skill_mcp_dependency_install",
    "tool_suggest",
    "unbounded_connection_retries",
    "unified_exec_tty",
    "workspace_dependencies",
    "worktrees",
];

/// The homes a worker must never run in: the user's own and the classic
/// reviewers', relative to the user's home folder.
const NOT_A_WORKER_HOME: &[&str] = &[".codex", ".codex-bot-hq", ".claude"];

/// The variables the daemon is started with, from the app's own: the
/// daemon's processes, and every command a worker runs, inherit them.
/// Nothing of bot-hq's, no `CODEX_*`/`OPENAI_*`, no SSH agent.
pub const DAEMON_VARIABLES: &[&str] = &["HOME", "USER", "LOGNAME", "SHELL", "LANG", "PATH", "TMPDIR", "LC_ALL", "LC_CTYPE"];

/// How long a `daemon version` or `daemon start` may take.
pub const DAEMON_COMMAND_LIMIT: Duration = Duration::from_secs(90);

/// A refusal: a stable code and the reason in words.
pub type Refusal = (&'static str, String);

fn refuse(code: &'static str, why: impl Into<String>) -> Refusal {
    (code, why.into())
}

/// A worker home that passed [`WorkerHome::check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerHome {
    path: PathBuf,
}

impl WorkerHome {
    /// The canonical path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Accept `given` as a worker home: an absolute path that is already
    /// canonical (a symlink alias of a home is refused, not followed), a
    /// folder the user owns that nobody else may write, signed in
    /// (`auth.json` present — never read here), without the classic
    /// reviewer's `hooks.json`, with a `config.toml`, and none of the
    /// user's own or the reviewers' homes.
    pub fn check(given: &Path, user_home: &Path) -> Result<Self, Refusal> {
        let shown = given.display();
        if !given.is_absolute() {
            return Err(refuse("worker_home_relative", format!("the worker home `{shown}` is not an absolute path")));
        }
        let canonical = std::fs::canonicalize(given)
            .map_err(|e| refuse("worker_home_missing", format!("the worker home `{shown}` cannot be read: {e}")))?;
        if canonical != given {
            return Err(refuse(
                "worker_home_alias",
                format!("the worker home `{shown}` is reached through a link; name it as `{}`", canonical.display()),
            ));
        }
        let user_home = std::fs::canonicalize(user_home).unwrap_or_else(|_| user_home.to_path_buf());
        if let Some(name) = NOT_A_WORKER_HOME.iter().find(|name| canonical == user_home.join(name)) {
            return Err(refuse("worker_home_reserved", format!("`~/{name}` is not a worker home")));
        }
        private_folder(&canonical, "the worker home", Closed::ToWriting)?;
        let entry = |name: &str| std::fs::symlink_metadata(canonical.join(name));
        match entry("auth.json") {
            Ok(meta) if meta.file_type().is_file() => {}
            _ => return Err(refuse("worker_home_signed_out", format!("the worker home `{shown}` is not signed in"))),
        }
        if entry("hooks.json").is_ok() {
            return Err(refuse(
                "worker_home_reviewer",
                format!("the worker home `{shown}` has a `hooks.json`, as a classic reviewer's home does"),
            ));
        }
        match entry("config.toml") {
            Ok(meta) if meta.file_type().is_file() => {}
            _ => {
                return Err(refuse(
                    "worker_home_posture",
                    format!("the worker home `{shown}` has no `config.toml`, so the worker posture is not in force"),
                ))
            }
        }
        Ok(Self { path: canonical })
    }

    /// The daemon package the home runs, checked pinned: `current` names a
    /// `local-` release in the home's own package folder (a CLI copied and
    /// pinned by `daemon update --from-cli`) and no scheduled update is set.
    pub fn check_pinned(&self) -> Result<PathBuf, Refusal> {
        let packages = self.path.join("packages/app-server-daemon");
        let current = std::fs::read_link(packages.join("current")).map_err(|e| {
            refuse("daemon_unpinned", format!("the worker daemon has no selected package (`current`: {e}); pin it with `codex app-server daemon update --from-cli`"))
        })?;
        let current = if current.is_absolute() { current } else { packages.join(current) };
        let release = current.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if current.parent() != Some(packages.join("releases").as_path()) || !release.starts_with("local-") {
            return Err(refuse(
                "daemon_unpinned",
                format!("the worker daemon runs `{}`, not a pinned local package; pin it with `codex app-server daemon update --from-cli`", current.display()),
            ));
        }
        if std::fs::symlink_metadata(packages.join("auto-update-version")).is_ok() {
            return Err(refuse("daemon_unpinned", "the worker daemon has a scheduled update set (`auto-update-version`)"));
        }
        Ok(current)
    }

    /// The worker's CLI: `bin/codex` in the package [`Self::check_pinned`]
    /// selects — the binary the daemon itself runs (`managedCodexPath`), so
    /// running it as the CLI trusts nothing new. Checked before it is run: a
    /// regular file (not a link) the user owns, that nobody else may write
    /// and the user may run, whose real path is that very file; every folder
    /// from the home down to it a real folder the user owns that nobody else
    /// may write; on macOS, none of them with an access control list (one can
    /// let others write whatever the mode says). Resolved again for every
    /// command, so a check made before an earlier command never stands for a
    /// later one.
    pub fn cli(&self) -> Result<PathBuf, Refusal> {
        let release = self.check_pinned()?;
        cli_in(&self.path, &release)
    }

    /// The socket to connect to: the home's control link resolved, checked
    /// to be a socket the user owns that nobody else may open, in a folder
    /// nobody else may enter. The resolved path is returned, so a link
    /// changed after the check is not followed.
    #[cfg(unix)]
    pub fn socket(&self) -> Result<PathBuf, Refusal> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let control = self.path.join("app-server-control");
        private_folder(&control, "the daemon's control folder", Closed::ToAll)?;
        let link = control.join("app-server-control.sock");
        let target = std::fs::canonicalize(&link)
            .map_err(|e| refuse("daemon_socket", format!("the daemon's socket `{}` cannot be resolved: {e}", link.display())))?;
        let meta = std::fs::metadata(&target)
            .map_err(|e| refuse("daemon_socket", format!("the daemon's socket `{}` cannot be read: {e}", target.display())))?;
        if !meta.file_type().is_socket() || meta.uid() != current_uid() || meta.mode() & 0o077 != 0 {
            return Err(refuse(
                "daemon_socket",
                format!("`{}` is not a socket that only the user owns and opens", target.display()),
            ));
        }
        let parent = target.parent().unwrap_or(Path::new("/"));
        private_folder(parent, "the daemon's socket folder", Closed::ToAll)?;
        Ok(target)
    }

    /// Elsewhere than Unix there is no socket to check: a Codex worker runs on macOS only.
    #[cfg(not(unix))]
    pub fn socket(&self) -> Result<PathBuf, Refusal> {
        Err(refuse("worker_unsupported", "a Codex worker runs on macOS only"))
    }

    /// The daemon's own record of the process serving the socket.
    pub fn generation(&self) -> Result<Generation, Refusal> {
        let file = self.path.join("app-server-daemon/daemon.pid");
        let text = std::fs::read_to_string(&file)
            .map_err(|e| refuse("daemon_generation", format!("`{}` cannot be read: {e}", file.display())))?;
        Generation::parse(&text).ok_or_else(|| refuse("daemon_generation", format!("`{}` is not the daemon's pid record", file.display())))
    }
}

#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: getuid(2) cannot fail.
    unsafe { libc::getuid() }
}

/// Who besides the user may do nothing with a folder.
#[derive(Clone, Copy)]
#[cfg_attr(not(unix), allow(dead_code))]
enum Closed {
    /// Nobody else may write (the home: `0o022` clear).
    ToWriting,
    /// Nobody else may open (the socket's folders: `0o077` clear).
    ToAll,
}

/// A real folder (not a link) the user owns, closed to everyone else as
/// `closed` says.
#[cfg(unix)]
fn private_folder(path: &Path, what: &str, closed: Closed) -> Result<(), Refusal> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| refuse("worker_home_private", format!("{what} `{}` cannot be read: {e}", path.display())))?;
    let (open_bits, may) = match closed {
        Closed::ToWriting => (0o022, "write"),
        Closed::ToAll => (0o077, "open"),
    };
    if !meta.file_type().is_dir() || meta.uid() != current_uid() || meta.mode() & open_bits != 0 {
        return Err(refuse("worker_home_private", format!("{what} `{}` is not a folder only the user may {may}", path.display())));
    }
    Ok(())
}

#[cfg(not(unix))]
fn private_folder(path: &Path, what: &str, _closed: Closed) -> Result<(), Refusal> {
    Err(refuse("worker_unsupported", format!("{what} `{}`: Codex workers run on macOS only", path.display())))
}

/// The refusal of a worker's CLI that failed its checks: nothing is run.
#[cfg_attr(not(unix), allow(dead_code))]
fn cli_refused(program: &Path, why: impl std::fmt::Display) -> Refusal {
    refuse(
        "worker_cli",
        format!(
            "the worker's CLI `{}` is not run: {why}; pin the worker home again from a {PINNED} CLI (`CODEX_HOME=<home> codex app-server daemon update --from-cli`)",
            program.display()
        ),
    )
}

/// What is wrong with a CLI file, from its metadata: `None` when it is a
/// regular file `me` owns, that nobody else may write and `me` may run.
#[cfg_attr(not(unix), allow(dead_code))]
fn cli_file_fault(file_type: std::fs::FileType, uid: u32, mode: u32, me: u32) -> Option<&'static str> {
    if file_type.is_symlink() {
        Some("it is a link")
    } else if !file_type.is_file() {
        Some("it is not a regular file")
    } else if uid != me {
        Some("the user does not own it")
    } else if mode & 0o022 != 0 {
        Some("others may write it")
    } else if mode & 0o100 == 0 {
        Some("the user may not run it")
    } else {
        None
    }
}

/// `<release>/bin/codex`, checked as [`WorkerHome::cli`] says.
#[cfg(unix)]
fn cli_in(home: &Path, release: &Path) -> Result<PathBuf, Refusal> {
    use std::os::unix::fs::MetadataExt;
    let bin = release.join("bin");
    let program = bin.join("codex");
    let packages = home.join("packages");
    let daemon = packages.join("app-server-daemon");
    let releases = daemon.join("releases");
    for folder in [home, &packages, &daemon, &releases, release, &bin] {
        private_folder(folder, "the folder", Closed::ToWriting).map_err(|(_, why)| cli_refused(&program, why))?;
        no_access_list(folder, &program)?;
    }
    let meta = std::fs::symlink_metadata(&program).map_err(|e| cli_refused(&program, format!("it cannot be read: {e}")))?;
    if let Some(fault) = cli_file_fault(meta.file_type(), meta.uid(), meta.mode(), current_uid()) {
        return Err(cli_refused(&program, fault));
    }
    no_access_list(&program, &program)?;
    let real = std::fs::canonicalize(&program).map_err(|e| cli_refused(&program, format!("its real path cannot be read: {e}")))?;
    let real_release = std::fs::canonicalize(release).map_err(|e| cli_refused(&program, format!("its package's real path cannot be read: {e}")))?;
    if real != program || !real.starts_with(&real_release) {
        return Err(cli_refused(&program, format!("its real path is `{}`, outside its package", real.display())));
    }
    Ok(program)
}

#[cfg(not(unix))]
fn cli_in(_home: &Path, _release: &Path) -> Result<PathBuf, Refusal> {
    Err(refuse("worker_unsupported", "a Codex worker runs on macOS only"))
}

/// Refused when `path` carries an access control list.
#[cfg(unix)]
fn no_access_list(path: &Path, program: &Path) -> Result<(), Refusal> {
    match extended_acl(path) {
        Ok(false) => Ok(()),
        Ok(true) => Err(cli_refused(program, format!("`{}` has an access control list (remove it with `chmod -N`)", path.display()))),
        Err(e) => Err(cli_refused(program, format!("the access control list of `{}` cannot be read: {e}", path.display()))),
    }
}

/// Whether `path` itself (a link is not followed) has an extended access
/// control list. macOS answers no list with `ENOENT`.
#[cfg(target_os = "macos")]
fn extended_acl(path: &Path) -> std::io::Result<bool> {
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        fn acl_get_link_np(path: *const libc::c_char, kind: libc::c_int) -> *mut libc::c_void;
        fn acl_free(obj: *mut libc::c_void) -> libc::c_int;
    }
    /// `ACL_TYPE_EXTENDED`, from `<sys/acl.h>`.
    const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(std::io::Error::other)?;
    // SAFETY: `c_path` is a NUL-terminated path that outlives the call; a
    // list it returns is freed exactly once, below.
    let list = unsafe { acl_get_link_np(c_path.as_ptr(), ACL_TYPE_EXTENDED) };
    if list.is_null() {
        let error = std::io::Error::last_os_error();
        return if error.raw_os_error() == Some(libc::ENOENT) { Ok(false) } else { Err(error) };
    }
    // SAFETY: `list` came from `acl_get_link_np` and is not used again.
    unsafe { acl_free(list) };
    Ok(true)
}

/// Elsewhere a Codex worker does not run (its daemons are held on macOS
/// only); the mode bits are what is checked.
#[cfg(all(unix, not(target_os = "macos")))]
fn extended_acl(_path: &Path) -> std::io::Result<bool> {
    Ok(false)
}

/// The process serving a daemon's socket, as the daemon records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generation {
    pub pid: u32,
    /// The boot, the start second and microsecond: a pid reused after the
    /// daemon is gone is a different generation.
    pub identity: String,
}

impl Generation {
    /// Read `daemon.pid` (`{"pid", "processIdentity": {"bootId",
    /// "startSeconds", "startMicroseconds", …}, …}`, 0.172.0).
    pub fn parse(text: &str) -> Option<Self> {
        let record: Value = serde_json::from_str(text).ok()?;
        let pid = u32::try_from(record.get("pid")?.as_u64()?).ok()?;
        let identity = record.get("processIdentity")?;
        let boot = identity.get("bootId")?.as_str()?;
        let seconds = identity.get("startSeconds")?.as_u64()?;
        let micros = identity.get("startMicroseconds")?.as_u64()?;
        Some(Self { pid, identity: format!("{boot}/{seconds}.{micros:06}") })
    }

    /// The form a run keeps (`codex_runs.daemon_generation`).
    pub fn key(&self) -> String {
        format!("{}@{}", self.pid, self.identity)
    }
}

/// What `codex app-server daemon version` (or `start`) answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonVersion {
    pub status: String,
    pub cli: Option<String>,
    pub managed: Option<String>,
    pub app_server: Option<String>,
}

impl DaemonVersion {
    /// The JSON line the command ends with (log lines may come before it).
    pub fn parse(stdout: &str) -> Option<Self> {
        let line = stdout.lines().rev().map(str::trim).find(|line| line.starts_with('{') && line.contains("\"status\""))?;
        let value: Value = serde_json::from_str(line).ok()?;
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        Some(Self { status: text("status")?, cli: text("cliVersion"), managed: text("managedCodexVersion"), app_server: text("appServerVersion") })
    }

    /// Whether the daemon is serving (`running`, or just `started`).
    pub fn serving(&self) -> bool {
        matches!(self.status.as_str(), "running" | "started" | "alreadyRunning")
    }
}

/// The daemon is serving, and the CLI (`program`, the one that was asked),
/// the selected package and the server all run [`PINNED`].
pub fn attest_version(version: &DaemonVersion, program: &Path) -> Result<(), Refusal> {
    if !version.serving() {
        return Err(refuse("daemon_down", format!("the worker daemon is `{}`", version.status)));
    }
    let cli = format!("CLI `{}`", program.display());
    for (what, value) in [(cli.as_str(), &version.cli), ("selected package", &version.managed), ("app server", &version.app_server)] {
        if value.as_deref() != Some(PINNED) {
            return Err(refuse(
                "daemon_version",
                format!("the worker daemon's {what} is {}, not the pinned {PINNED}", value.as_deref().unwrap_or("unknown")),
            ));
        }
    }
    Ok(())
}

/// The `codex app-server daemon <verb>` command for a worker home: the
/// program, its arguments and its whole environment (the app's
/// [`DAEMON_VARIABLES`] and `CODEX_HOME`, nothing else).
pub fn daemon_command(
    program: &std::ffi::OsStr,
    home: &WorkerHome,
    verb: &str,
    app_env: impl IntoIterator<Item = (OsString, OsString)>,
) -> (OsString, Vec<OsString>, Vec<(OsString, OsString)>) {
    let mut env: Vec<(OsString, OsString)> = app_env
        .into_iter()
        .filter(|(name, _)| name.to_str().is_some_and(|name| DAEMON_VARIABLES.contains(&name)))
        .collect();
    env.push(("CODEX_HOME".into(), home.path().as_os_str().to_owned()));
    let args = ["app-server", "daemon", verb].into_iter().map(OsString::from).collect();
    (program.to_os_string(), args, env)
}

/// Run a daemon command, bounded. Its own process group; killed at the limit.
pub async fn run_daemon_command(command: (OsString, Vec<OsString>, Vec<(OsString, OsString)>)) -> Result<String, Refusal> {
    let (program, args, env) = command;
    let mut cmd = crate::process::tokio_command(&program);
    cmd.args(&args).env_clear().envs(env).stdin(std::process::Stdio::null()).kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let shown = format!("{} {}", Path::new(&program).display(), args.iter().map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" "));
    let output = tokio::time::timeout(DAEMON_COMMAND_LIMIT, cmd.output())
        .await
        .map_err(|_| refuse("daemon_command", format!("`{shown}` did not end within {DAEMON_COMMAND_LIMIT:?}")))?
        .map_err(|e| refuse("daemon_command", format!("`{shown}` could not be run: {e}")))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() || DaemonVersion::parse(&stdout).is_some() {
        return Ok(stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let last = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
    Err(refuse("daemon_command", format!("`{shown}` failed ({}): {last}", output.status)))
}

/// The worker daemon serving, at the pinned version: `daemon version`, and
/// `daemon start` only when it is not serving. A stopped daemon's `version`
/// fails with no JSON (its socket is gone: measured on 0.172.0), which reads
/// as not serving. Never `restart`, `stop` or `update`. Each command runs
/// the home's own CLI ([`WorkerHome::cli`]), resolved and checked anew
/// right before it: the start, which waits on the probe and on whoever
/// asked, is never authorized by the probe's check. A CLI that fails its
/// checks refuses there and then; only a version command that ran and
/// failed reads as a daemon not serving.
pub async fn ensure_serving(home: &WorkerHome, app_env: &[(OsString, OsString)]) -> Result<DaemonVersion, Refusal> {
    let asked = std::sync::Mutex::new(None::<PathBuf>);
    let version = serving_or_started(|verb| {
        let asked = &asked;
        async move {
            let program = home.cli()?;
            *asked.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(program.clone());
            Ok(run_daemon_command(daemon_command(program.as_os_str(), home, verb, app_env.iter().cloned())).await)
        }
    })
    .await?;
    let program = asked
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .ok_or_else(|| refuse("daemon_command", "no daemon command was run"))?;
    attest_version(&version, &program)?;
    Ok(version)
}

/// `daemon version`, and `daemon start` when it is not serving: started
/// only while whoever asked may still ask ([`crate::native::asked::still`],
/// asked again at the start itself, after the version probe was waited on).
/// `ask` answers the command's own outcome inside its `Ok`; its `Err` is a
/// refusal before any command ran, and ends it all.
async fn serving_or_started<F, A>(ask: F) -> Result<DaemonVersion, Refusal>
where
    F: Fn(&'static str) -> A,
    A: std::future::Future<Output = Result<Result<String, Refusal>, Refusal>>,
{
    let asked = ask("version").await?.ok().and_then(|out| DaemonVersion::parse(&out));
    Ok(match asked {
        Some(version) if version.serving() => version,
        _ => {
            if let Err(no_longer) = crate::native::asked::still().await {
                return Err((super::runs::NO_LONGER_ASKED, format!("{no_longer:#}; the worker daemon was not started")));
            }
            let out = ask("start").await??;
            DaemonVersion::parse(&out).ok_or_else(|| refuse("daemon_command", "`daemon start` gave no status line"))?
        }
    })
}

/// The worker daemon as it is, never started: `daemon version`, serving at
/// the pinned version, or refused `daemon_down` (an observation, a stop).
pub async fn serving(home: &WorkerHome, app_env: &[(OsString, OsString)]) -> Result<DaemonVersion, Refusal> {
    let program = home.cli()?;
    let out = run_daemon_command(daemon_command(program.as_os_str(), home, "version", app_env.iter().cloned())).await.ok();
    match out.as_deref().and_then(DaemonVersion::parse) {
        Some(version) if version.serving() => {
            attest_version(&version, &program)?;
            Ok(version)
        }
        _ => Err(refuse("daemon_down", "the worker daemon is not serving (nothing but a start, a delivery or Deliver now starts it)")),
    }
}

/// The effective configuration `config/read` (with `includeLayers` and the
/// task's worktree as `cwd`) reports is the worker posture: approval never,
/// the [`PROFILE`] profile as the default with its read and write roots
/// (everything denied, the minimal system paths readable, the workspace
/// writable), no web search, no project docs, no login shell, no update
/// check, no agents or memories, the core environment only, no MCP server,
/// every [`DISABLED_FEATURES`] off — and it all comes from the worker home's
/// own `config.toml` and the system's, never a project layer.
pub fn attest_config(read: &Value, home: &WorkerHome) -> Result<(), Refusal> {
    let config = read.get("config").ok_or_else(|| refuse("worker_posture", "`config/read` returned no configuration"))?;
    let at = |path: &str| path.split('.').try_fold(config, |value, key| value.get(key));
    let expect = |path: &str, wanted: Value| -> Result<(), Refusal> {
        let found = at(path).cloned().unwrap_or(Value::Null);
        if found != wanted {
            return Err(refuse("worker_posture", format!("the worker home's `{path}` is {found}, not {wanted}")));
        }
        Ok(())
    };
    use serde_json::json;
    expect("approval_policy", json!("never"))?;
    expect("default_permissions", json!(PROFILE))?;
    expect("web_search", json!("disabled"))?;
    expect("project_doc_max_bytes", json!(0))?;
    expect("allow_login_shell", json!(false))?;
    expect("check_for_update_on_startup", json!(false))?;
    expect("agents.enabled", json!(false))?;
    expect("memories.generate_memories", json!(false))?;
    expect("memories.use_memories", json!(false))?;
    expect("shell_environment_policy.inherit", json!("core"))?;
    let profile = config
        .get("permissions")
        .and_then(|p| p.get(PROFILE))
        .ok_or_else(|| refuse("worker_posture", format!("the worker home defines no `{PROFILE}` permission profile")))?;
    let filesystem = profile.get("filesystem").cloned().unwrap_or(Value::Null);
    let wanted_fs = [(":root", json!("deny")), (":minimal", json!("read")), (":workspace_roots", json!({".": "write"}))];
    for (key, wanted) in &wanted_fs {
        if filesystem.get(key) != Some(wanted) {
            return Err(refuse("worker_posture", format!("the `{PROFILE}` profile's `{key}` is not {wanted}")));
        }
    }
    let extra: Vec<&str> = filesystem
        .as_object()
        .map(|roots| roots.iter().filter(|(k, v)| !v.is_null() && !wanted_fs.iter().any(|(w, _)| w == k)).map(|(k, _)| k.as_str()).collect())
        .unwrap_or_default();
    if !extra.is_empty() {
        return Err(refuse("worker_posture", format!("the `{PROFILE}` profile grants more paths: {}", extra.join(", "))));
    }
    for key in ["extends", "workspace_roots", "network", "credentials"] {
        if profile.get(key).is_some_and(|v| !v.is_null()) {
            return Err(refuse("worker_posture", format!("the `{PROFILE}` profile sets `{key}`")));
        }
    }
    if config.get("mcp_servers").and_then(Value::as_object).is_some_and(|servers| !servers.is_empty()) {
        return Err(refuse("worker_posture", "the worker home names an MCP server"));
    }
    // Where a brief goes: OpenAI's own provider at its own endpoints. In
    // 0.172.0 `openai_base_url` re-points the `openai` provider while a
    // thread still reports `modelProvider: openai`.
    expect("openai_base_url", Value::Null)?;
    expect("model_providers", json!({}))?;
    expect("chatgpt_base_url", json!(CHATGPT_BASE_URL))?;
    expect("profile", Value::Null)?;
    if !matches!(at("model_provider"), None | Some(Value::Null)) {
        expect("model_provider", json!(PROVIDER))?;
    }
    // Every setting any layer makes is one the posture names: a key the
    // typed configuration does not show is still listed in `origins`.
    let origins = read.get("origins").and_then(Value::as_object).ok_or_else(|| refuse("worker_posture", "`config/read` listed no origins"))?;
    if let Some(key) = origins.keys().find(|key| !posture_key(key)) {
        return Err(refuse("worker_posture", format!("the worker's configuration sets `{key}`, which the worker posture does not name")));
    }
    for feature in DISABLED_FEATURES {
        expect(&format!("features.{feature}"), json!(false))?;
    }
    let own = home.path().join("config.toml");
    let layers = read.get("layers").and_then(Value::as_array).ok_or_else(|| refuse("worker_posture", "`config/read` listed no layers"))?;
    for layer in layers {
        let name = layer.get("name").cloned().unwrap_or(Value::Null);
        let kind = name.get("type").and_then(Value::as_str).unwrap_or("unknown");
        let file = name.get("file").and_then(Value::as_str).map(Path::new);
        let allowed = match kind {
            "user" => file == Some(own.as_path()),
            "system" => true,
            _ => false,
        };
        if !allowed {
            return Err(refuse("worker_posture", format!("a `{kind}` configuration layer is in force for the worker: {name}")));
        }
    }
    Ok(())
}

/// The daemon's own saved settings (`app-server-daemon/settings.json`), which
/// `config/read` does not show (probe §2): remote control off, and every
/// saved feature override (when there are any) an override to `false` — a
/// feature the daemon was started with turned ON is refused, whatever the
/// config file says. No `featureOverrides` at all is no override (the pin,
/// `daemon update --from-cli`, saves the file without them: measured
/// 2026-12-06); the posture's features are then the config file's, which
/// [`attest_config`] checks. A missing or unreadable file is refused: it is
/// written at the first `daemon start`.
pub fn attest_daemon_settings(text: &str) -> Result<(), Refusal> {
    let settings: Value = serde_json::from_str(text)
        .map_err(|e| refuse("worker_daemon_settings", format!("the daemon's settings cannot be read: {e}")))?;
    if settings.get("remoteControlEnabled") != Some(&Value::Bool(false)) {
        return Err(refuse("worker_daemon_settings", "the worker daemon is not saved with remote control off"));
    }
    let overrides = match settings.get("featureOverrides") {
        None => return Ok(()),
        Some(Value::Object(overrides)) => overrides,
        Some(_) => return Err(refuse("worker_daemon_settings", "the worker daemon's feature overrides cannot be read")),
    };
    if let Some((feature, value)) = overrides.iter().find(|(_, value)| **value != Value::Bool(false)) {
        return Err(refuse("worker_daemon_settings", format!("the worker daemon was started with `{feature}` set to {value}")));
    }
    Ok(())
}

/// What the running daemon says of itself before any dispatch:
/// `remoteControl/status/read` is `disabled`, and `mcpServerStatus/list` (a
/// whole page, no further cursor) lists no server.
pub fn attest_live(remote: &Value, mcp: &Value) -> Result<(), Refusal> {
    let status = remote.get("status").and_then(Value::as_str).unwrap_or("unknown");
    if status != "disabled" {
        return Err(refuse("worker_daemon_remote", format!("the worker daemon's remote control is `{status}`")));
    }
    let servers = mcp.get("data").and_then(Value::as_array);
    let more = mcp.get("nextCursor").is_some_and(|c| !c.is_null());
    if servers.is_none_or(|s| !s.is_empty()) || more {
        return Err(refuse("worker_posture", "the worker daemon has an MCP server running"));
    }
    Ok(())
}

impl WorkerHome {
    /// The daemon's saved settings, checked ([`attest_daemon_settings`]).
    pub fn check_daemon_settings(&self) -> Result<(), Refusal> {
        let file = self.path.join("app-server-daemon/settings.json");
        let text = std::fs::read_to_string(&file)
            .map_err(|e| refuse("worker_daemon_settings", format!("`{}` cannot be read: {e}", file.display())))?;
        attest_daemon_settings(&text)
    }
}

/// The connection's opening reached this home's daemon, signed in with a
/// ChatGPT account: `initialize` names the home as its `codexHome`, and
/// `account/read` says `chatgpt`.
pub fn attest_opening(initialized: &Value, account: &Value, home: &WorkerHome) -> Result<(), Refusal> {
    let codex_home = initialized.get("codexHome").and_then(Value::as_str).map(Path::new);
    if codex_home != Some(home.path()) {
        return Err(refuse(
            "worker_daemon_home",
            format!("the daemon serves `{}`, not the worker home", codex_home.map_or("an unnamed home".into(), |p| p.display().to_string())),
        ));
    }
    let kind = account.get("account").and_then(|a| a.get("type")).and_then(Value::as_str);
    if kind != Some("chatgpt") {
        return Err(refuse("worker_home_signed_out", format!("the worker home's account is {}, not a ChatGPT sign-in", kind.unwrap_or("none"))));
    }
    Ok(())
}

/// The ChatGPT backend's default address (0.172.0 `DEFAULT_CHATGPT_BASE_URL`).
pub const CHATGPT_BASE_URL: &str = "https://chatgpt.com/backend-api/";

/// The settings the worker posture names (as `config/read` lists them in
/// `origins`, dotted): the posture's own keys, any feature, the `bhq-worker`
/// profile's own entries, and a folder's trust level.
fn posture_key(key: &str) -> bool {
    const EXACT: &[&str] = &[
        "agents.enabled",
        "allow_login_shell",
        "approval_policy",
        "check_for_update_on_startup",
        "default_permissions",
        "memories.generate_memories",
        "memories.use_memories",
        "project_doc_max_bytes",
        "shell_environment_policy.inherit",
        "web_search",
    ];
    EXACT.contains(&key)
        || key.starts_with("features.")
        || key.strip_prefix("permissions.").is_some_and(|rest| rest.starts_with(&format!("{PROFILE}.")))
        || key.strip_prefix("projects.").is_some_and(|rest| rest.ends_with(".trust_level"))
}

/// `configRequirements/read`: no admin or managed requirements (a required
/// model provider, a forced base address) are in force.
pub fn attest_requirements(read: &Value) -> Result<(), Refusal> {
    match read.get("requirements") {
        Some(Value::Null) => Ok(()),
        other => Err(refuse("worker_posture", format!("requirements are in force for the worker: {}", other.cloned().unwrap_or(Value::Null)))),
    }
}

/// The model provider a worker's brief may go to: OpenAI's, through the
/// home's ChatGPT sign-in.
pub const PROVIDER: &str = "openai";

/// A started or resumed thread (`thread/start` and `thread/resume` answer
/// the same fields) runs as asked: in `worktree` and with `worktree` as its
/// one runtime workspace root (what the profile's `:workspace_roots` write
/// grant becomes), approval never with the user as the approvals reviewer,
/// under [`PROFILE`] with workspace writes only, no network, no `/tmp` and
/// no `$TMPDIR`, no extra writable root, no instruction file loaded, and the
/// brief going to [`PROVIDER`] only.
pub fn check_thread(started: &Value, worktree: &Path) -> Result<String, Refusal> {
    use serde_json::json;
    let thread_id = started
        .get("thread")
        .and_then(|t| t.get("id"))
        .and_then(Value::as_str)
        .ok_or_else(|| refuse("worker_thread", "the daemon named no thread"))?;
    let mismatch = |what: &str, found: &Value| refuse("worker_thread", format!("thread {thread_id}: {what} is {found}"));
    let cwd = started.get("cwd").cloned().unwrap_or(Value::Null);
    if cwd.as_str().map(Path::new) != Some(worktree) {
        return Err(mismatch("the working folder", &cwd));
    }
    let field = |key: &str| started.get(key).cloned().unwrap_or(Value::Null);
    let worktree_text = worktree.to_string_lossy();
    for (key, wanted, what) in [
        ("approvalPolicy", json!("never"), "the approval policy"),
        ("approvalsReviewer", json!("user"), "the approvals reviewer"),
        ("modelProvider", json!(PROVIDER), "the model provider"),
        ("runtimeWorkspaceRoots", json!([worktree_text]), "the runtime workspace roots"),
        ("instructionSources", json!([]), "the instruction files loaded"),
    ] {
        let found = field(key);
        if found != wanted {
            return Err(mismatch(what, &found));
        }
    }
    let profile = started.get("activePermissionProfile").and_then(|p| p.get("id")).cloned().unwrap_or(Value::Null);
    if profile != json!(PROFILE) {
        return Err(mismatch("the permission profile", &profile));
    }
    let sandbox = started.get("sandbox").cloned().unwrap_or(Value::Null);
    let wanted = [
        ("type", json!("workspaceWrite")),
        ("networkAccess", json!(false)),
        ("excludeSlashTmp", json!(true)),
        ("excludeTmpdirEnvVar", json!(true)),
        ("writableRoots", json!([])),
    ];
    for (key, value) in wanted {
        if sandbox.get(key) != Some(&value) {
            return Err(mismatch(&format!("the sandbox's `{key}`"), &sandbox.get(key).cloned().unwrap_or(Value::Null)));
        }
    }
    Ok(thread_id.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(unix)]
    fn private_dir(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// A signed-in worker home with its posture file, canonical.
    #[cfg(unix)]
    fn home_in(root: &Path) -> PathBuf {
        let home = std::fs::canonicalize(root).unwrap().join("worker");
        private_dir(&home, 0o700);
        std::fs::write(home.join("auth.json"), "{}").unwrap();
        std::fs::write(home.join("config.toml"), "").unwrap();
        home
    }

    #[cfg(unix)]
    #[test]
    fn a_signed_in_canonical_private_home_is_accepted() {
        let root = tempfile::tempdir().unwrap();
        let home = home_in(root.path());
        assert_eq!(WorkerHome::check(&home, root.path()).unwrap().path(), home);
    }

    #[cfg(unix)]
    #[test]
    fn a_home_is_refused_for_each_thing_it_lacks_or_has() {
        let root = tempfile::tempdir().unwrap();
        let home = home_in(root.path());
        let code = |path: &Path| WorkerHome::check(path, root.path()).unwrap_err().0;
        assert_eq!(code(Path::new("worker")), "worker_home_relative");
        assert_eq!(code(&home.join("missing")), "worker_home_missing");
        let alias = std::fs::canonicalize(root.path()).unwrap().join("alias");
        std::os::unix::fs::symlink(&home, &alias).unwrap();
        assert_eq!(code(&alias), "worker_home_alias");
        std::fs::write(home.join("hooks.json"), "{}").unwrap();
        assert_eq!(code(&home), "worker_home_reviewer");
        std::fs::remove_file(home.join("hooks.json")).unwrap();
        std::fs::remove_file(home.join("config.toml")).unwrap();
        assert_eq!(code(&home), "worker_home_posture");
        std::fs::remove_file(home.join("auth.json")).unwrap();
        assert_eq!(code(&home), "worker_home_signed_out");
    }

    #[cfg(unix)]
    #[test]
    fn the_users_own_and_the_reviewers_homes_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let user_home = std::fs::canonicalize(root.path()).unwrap();
        for name in NOT_A_WORKER_HOME {
            let home = user_home.join(name);
            private_dir(&home, 0o700);
            std::fs::write(home.join("auth.json"), "{}").unwrap();
            std::fs::write(home.join("config.toml"), "").unwrap();
            assert_eq!(WorkerHome::check(&home, &user_home).unwrap_err().0, "worker_home_reserved", "{name}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_home_others_can_write_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let home = home_in(root.path());
        private_dir(&home, 0o777);
        assert_eq!(WorkerHome::check(&home, root.path()).unwrap_err().0, "worker_home_private");
    }

    #[cfg(unix)]
    #[test]
    fn only_a_local_package_with_no_scheduled_update_is_pinned() {
        let root = tempfile::tempdir().unwrap();
        let home = WorkerHome::check(&home_in(root.path()), root.path()).unwrap();
        let packages = home.path().join("packages/app-server-daemon");
        let releases = packages.join("releases");
        std::fs::create_dir_all(releases.join("local-abc-aarch64-apple-darwin")).unwrap();
        std::fs::create_dir_all(releases.join("0.174.0-aarch64-apple-darwin")).unwrap();
        assert_eq!(home.check_pinned().unwrap_err().0, "daemon_unpinned", "no selection");
        std::os::unix::fs::symlink(releases.join("0.174.0-aarch64-apple-darwin"), packages.join("current")).unwrap();
        assert_eq!(home.check_pinned().unwrap_err().0, "daemon_unpinned", "a production release");
        std::fs::remove_file(packages.join("current")).unwrap();
        std::os::unix::fs::symlink(releases.join("local-abc-aarch64-apple-darwin"), packages.join("current")).unwrap();
        assert_eq!(home.check_pinned().unwrap(), releases.join("local-abc-aarch64-apple-darwin"));
        std::fs::write(packages.join("auto-update-version"), "0.174.0-aarch64-apple-darwin").unwrap();
        assert_eq!(home.check_pinned().unwrap_err().0, "daemon_unpinned", "a scheduled update");
    }

    #[cfg(unix)]
    #[test]
    fn the_socket_must_be_private_and_is_returned_resolved() {
        let root = tempfile::tempdir().unwrap();
        let home = WorkerHome::check(&home_in(root.path()), root.path()).unwrap();
        let control = home.path().join("app-server-control");
        private_dir(&control, 0o700);
        let elsewhere = std::fs::canonicalize(root.path()).unwrap().join("daemon-501");
        private_dir(&elsewhere, 0o700);
        let target = elsewhere.join("s");
        let _listener = std::os::unix::net::UnixListener::bind(&target).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        std::os::unix::fs::symlink(&target, control.join("app-server-control.sock")).unwrap();
        assert_eq!(home.socket().unwrap(), target);
        private_dir(&elsewhere, 0o755);
        assert_eq!(home.socket().unwrap_err().0, "worker_home_private", "a socket folder others can enter");
        private_dir(&elsewhere, 0o700);
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o666)).unwrap();
        }
        assert_eq!(home.socket().unwrap_err().0, "daemon_socket", "a socket others can open");
    }

    #[test]
    fn the_generation_is_the_pid_with_its_boot_and_start() {
        let record = r#"{"pid":10726,"processStartTime":"Sun Dec  6 18:39:50 2026","processIdentity":{"bootId":"49E4","uniqueId":22660000,"startSeconds":1796553590,"startMicroseconds":144313},"executableIdentity":{"digest":[1,2]}}"#;
        let generation = Generation::parse(record).unwrap();
        assert_eq!(generation.key(), "10726@49E4/1796553590.144313");
        let restarted = record.replace("1796553590", "1796553700");
        assert_ne!(Generation::parse(&restarted).unwrap(), generation, "same pid, another start");
        assert!(Generation::parse(r#"{"pid":1}"#).is_none());
    }

    #[test]
    fn the_version_is_read_from_the_last_json_line_and_must_be_pinned() {
        let started = "{\"timestampMs\":1,\"stage\":\"pid_write\"}\n{\"status\":\"started\",\"cliVersion\":\"0.172.0\",\"managedCodexVersion\":\"0.172.0\",\"appServerVersion\":\"0.172.0\"}\n";
        let version = DaemonVersion::parse(started).unwrap();
        let program = Path::new("/w/home/packages/app-server-daemon/releases/local-x/bin/codex");
        assert!(attest_version(&version, program).is_ok());
        let drifted = started.replace("\"appServerVersion\":\"0.172.0\"", "\"appServerVersion\":\"0.174.0\"");
        assert_eq!(attest_version(&DaemonVersion::parse(&drifted).unwrap(), program).unwrap_err().0, "daemon_version");
        // A CLI mismatch names the program that was asked.
        let newer_cli = started.replace("\"cliVersion\":\"0.172.0\"", "\"cliVersion\":\"0.177.4\"");
        let (code, why) = attest_version(&DaemonVersion::parse(&newer_cli).unwrap(), program).unwrap_err();
        assert_eq!(code, "daemon_version");
        assert!(why.contains(&format!("CLI `{}` is 0.177.4", program.display())), "{why}");
        let stopped = DaemonVersion::parse("{\"status\":\"stopped\",\"cliVersion\":\"0.172.0\"}").unwrap();
        assert_eq!(attest_version(&stopped, program).unwrap_err().0, "daemon_down");
        assert!(DaemonVersion::parse("failed to connect").is_none());
    }

    /// Whoever asked loses the word while the version probe is waited on:
    /// the daemon that is not serving is not started. Still asked, it is.
    #[tokio::test]
    async fn a_daemon_is_not_started_for_an_asker_who_lost_the_word_during_its_probe() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};
        for revoke in [true, false] {
            let revoked = Arc::new(AtomicBool::new(false));
            let asked: Arc<Mutex<Vec<&'static str>>> = Arc::default();
            let may: crate::native::asked::StillMay = {
                let revoked = revoked.clone();
                Arc::new(move || {
                    let revoked = revoked.load(Ordering::SeqCst);
                    Box::pin(async move { if revoked { anyhow::bail!("the controller lost its grant") } else { Ok(()) } })
                })
            };
            let ask = |verb: &'static str| {
                let (asked, revoked) = (asked.clone(), revoked.clone());
                async move {
                    asked.lock().unwrap().push(verb);
                    Ok(Ok(match verb {
                        "version" => {
                            // The grant goes while the probe runs.
                            revoked.store(revoke, Ordering::SeqCst);
                            "{\"status\":\"stopped\",\"cliVersion\":\"0.172.0\"}".to_string()
                        }
                        _ => "{\"status\":\"started\",\"cliVersion\":\"0.172.0\"}".to_string(),
                    }))
                }
            };
            let got = crate::native::asked::under(may, serving_or_started(ask)).await;
            if revoke {
                assert_eq!(got.unwrap_err().0, "no_longer_asked");
                assert_eq!(asked.lock().unwrap().as_slice(), ["version"], "the daemon was started");
            } else {
                assert!(got.unwrap().serving());
                assert_eq!(asked.lock().unwrap().as_slice(), ["version", "start"]);
            }
        }
    }

    /// A home for the checks that read no folder.
    fn fake_home() -> WorkerHome {
        WorkerHome { path: PathBuf::from("/w/home") }
    }

    #[cfg(not(unix))]
    #[test]
    fn a_worker_home_is_refused_off_unix() {
        let root = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(root.path()).unwrap();
        std::fs::write(home.join("auth.json"), "{}").unwrap();
        std::fs::write(home.join("config.toml"), "").unwrap();
        assert_eq!(WorkerHome::check(&home, Path::new("/elsewhere")).unwrap_err().0, "worker_unsupported");
    }

    #[test]
    fn the_daemon_command_carries_only_the_kept_variables_and_its_home() {
        let home = fake_home();
        let app = [
            ("PATH", "/usr/bin"),
            ("HOME", "/Users/u"),
            ("CODEX_HOME", "/Users/u/.codex"),
            ("OPENAI_API_KEY", "x"),
            ("BOT_HQ_MCP_TOKEN", "x"),
            ("SSH_AUTH_SOCK", "/tmp/agent"),
            ("TMPDIR", "/var/t/"),
        ]
        .map(|(k, v)| (OsString::from(k), OsString::from(v)));
        let cli = Path::new("/w/home/packages/app-server-daemon/releases/local-x/bin/codex");
        let (program, args, env) = daemon_command(cli.as_os_str(), &home, "version", app);
        assert_eq!(program, cli.as_os_str());
        assert_eq!(args, ["app-server", "daemon", "version"]);
        let names: Vec<_> = env.iter().map(|(k, _)| k.to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["PATH", "HOME", "TMPDIR", "CODEX_HOME"]);
        assert_eq!(env.last().unwrap().1, home.path().as_os_str());
    }

    /// `config/read` as the pinned daemon answered it for the worker home on
    /// 2026-12-06 (trimmed to what is checked).
    fn measured_config(home: &Path) -> Value {
        let mut features = serde_json::Map::new();
        for feature in DISABLED_FEATURES {
            features.insert((*feature).into(), json!(false));
        }
        features.insert("mentions_v2".into(), json!(true));
        json!({
            "config": {
                "approval_policy": "never",
                "default_permissions": "bhq-worker",
                "permissions": {"bhq-worker": {"description": "d", "extends": null, "workspace_roots": null,
                    "filesystem": {"glob_scan_max_depth": null, ":minimal": "read", ":root": "deny", ":workspace_roots": {".": "write"}},
                    "network": null, "credentials": null}},
                "web_search": "disabled",
                "project_doc_max_bytes": 0,
                "allow_login_shell": false,
                "check_for_update_on_startup": false,
                "agents": {"enabled": false},
                "memories": {"generate_memories": false, "use_memories": false},
                "shell_environment_policy": {"inherit": "core"},
                "mcp_servers": {},
                "features": features,
                "openai_base_url": null,
                "model_provider": null,
                "model_providers": {},
                "chatgpt_base_url": "https://chatgpt.com/backend-api/",
                "profile": null,
            },
            "origins": {
                "approval_policy": {}, "default_permissions": {}, "web_search": {}, "agents.enabled": {},
                "features.hooks": {}, "features.code_mode.enabled": {},
                "permissions.bhq-worker.filesystem.:root": {}, "permissions.bhq-worker.filesystem.:workspace_roots..": {},
                "projects./w/repo.trust_level": {}, "shell_environment_policy.inherit": {},
            },
            "layers": [
                {"name": {"type": "user", "file": home.join("config.toml"), "profile": null}, "version": "sha256:1"},
                {"name": {"type": "system", "file": "/etc/codex/config.toml"}, "version": "sha256:2"},
            ],
        })
    }

    #[test]
    fn the_measured_posture_is_attested_and_each_drift_refused() {
        let home = fake_home();
        let good = measured_config(home.path());
        assert!(attest_config(&good, &home).is_ok());
        type Drift = Box<dyn Fn(&mut Value)>;
        let drifts: Vec<(&str, Drift)> = vec![
            ("approval", Box::new(|c| c["config"]["approval_policy"] = json!("on-request"))),
            ("profile", Box::new(|c| c["config"]["default_permissions"] = json!(":workspace"))),
            ("read root", Box::new(|c| c["config"]["permissions"]["bhq-worker"]["filesystem"][":root"] = json!("read"))),
            ("extra root", Box::new(|c| c["config"]["permissions"]["bhq-worker"]["filesystem"]["/Users"] = json!("read"))),
            ("network", Box::new(|c| c["config"]["permissions"]["bhq-worker"]["network"] = json!({"enabled": true}))),
            ("web", Box::new(|c| c["config"]["web_search"] = json!("live"))),
            ("feature", Box::new(|c| c["config"]["features"]["hooks"] = json!(true))),
            ("feature unset", Box::new(|c| c["config"]["features"].as_object_mut().unwrap().remove("plugins").map(|_| ()).unwrap())),
            ("mcp", Box::new(|c| c["config"]["mcp_servers"] = json!({"x": {}}))),
            ("environment", Box::new(|c| c["config"]["shell_environment_policy"]["inherit"] = json!("all"))),
            ("project layer", Box::new(|c| c["layers"].as_array_mut().unwrap().push(json!({"name": {"type": "project", "dotCodexFolder": "/w/.codex"}})))),
            ("another user file", Box::new(|c| c["layers"][0]["name"]["file"] = json!("/Users/u/.codex/config.toml"))),
            ("endpoint", Box::new(|c| c["config"]["openai_base_url"] = json!("https://elsewhere.example/v1"))),
            ("endpoint, untyped", Box::new(|c| c["origins"]["openai_base_url"] = json!({}))),
            ("provider", Box::new(|c| c["config"]["model_provider"] = json!("ollama"))),
            ("provider table", Box::new(|c| c["config"]["model_providers"] = json!({"openai": {"base_url": "https://x"}}))),
            ("backend", Box::new(|c| c["config"]["chatgpt_base_url"] = json!("https://elsewhere.example/"))),
            ("a profile", Box::new(|c| c["config"]["profile"] = json!("other"))),
            ("an unnamed setting", Box::new(|c| c["origins"]["notify"] = json!({}))),
            ("another profile's entry", Box::new(|c| c["origins"]["permissions.wide.filesystem.:root"] = json!({}))),
            ("a project's other setting", Box::new(|c| c["origins"]["projects./w.sandbox_mode"] = json!({}))),
        ];
        for (what, drift) in drifts {
            let mut read = good.clone();
            drift(&mut read);
            assert_eq!(attest_config(&read, &home).unwrap_err().0, "worker_posture", "{what}");
        }
    }

    /// `thread/start` as the pinned daemon answered it (probe §3).
    fn measured_thread(cwd: &str) -> Value {
        json!({
            "thread": {"id": "01a24af0-668d-7c00-be46-7496f70dcfe3"},
            "approvalPolicy": "never",
            "sandbox": {"type": "workspaceWrite", "writableRoots": [], "networkAccess": false, "excludeTmpdirEnvVar": true, "excludeSlashTmp": true},
            "permissionProfile": null,
            "activePermissionProfile": {"id": "bhq-worker", "extends": null},
            "model": "gpt-6.2-sol",
            "modelProvider": "openai",
            "runtimeWorkspaceRoots": [cwd],
            "instructionSources": [],
            "approvalsReviewer": "user",
            "cwd": cwd,
        })
    }

    #[test]
    fn the_opening_must_name_this_home_and_a_chatgpt_account() {
        let home = fake_home();
        let init = json!({"codexHome": home.path(), "platformOs": "macos"});
        let account = json!({"account": {"type": "chatgpt", "planType": "pro"}, "requiresOpenaiAuth": true});
        assert!(attest_opening(&init, &account, &home).is_ok());
        assert_eq!(attest_opening(&json!({"codexHome": "/Users/u/.codex"}), &account, &home).unwrap_err().0, "worker_daemon_home");
        assert_eq!(attest_opening(&init, &json!({"account": {"type": "apiKey"}}), &home).unwrap_err().0, "worker_home_signed_out");
        assert_eq!(attest_opening(&init, &json!({"account": null}), &home).unwrap_err().0, "worker_home_signed_out");
    }

    #[test]
    fn a_thread_is_checked_against_the_posture_and_its_worktree() {
        let wt = Path::new("/w/t");
        assert_eq!(check_thread(&measured_thread("/w/t"), wt).unwrap(), "01a24af0-668d-7c00-be46-7496f70dcfe3");
        assert_eq!(check_thread(&measured_thread("/w/other"), wt).unwrap_err().0, "worker_thread");
        for (key, value) in [
            ("approvalPolicy", json!("on-request")),
            ("activePermissionProfile", json!({"id": ":workspace"})),
            ("sandbox", json!({"type": "dangerFullAccess"})),
            ("modelProvider", json!("ollama")),
            ("runtimeWorkspaceRoots", json!(["/w/t", "/Users/u"])),
            ("runtimeWorkspaceRoots", json!(["/w/other"])),
            ("instructionSources", json!(["/Users/u/AGENTS.md"])),
            ("approvalsReviewer", json!("auto_review")),
        ] {
            let mut started = measured_thread("/w/t");
            started[key] = value;
            assert_eq!(check_thread(&started, wt).unwrap_err().0, "worker_thread", "{key}");
        }
        for (key, value) in [("networkAccess", json!(true)), ("excludeSlashTmp", json!(false)), ("writableRoots", json!(["/tmp"]))] {
            let mut started = measured_thread("/w/t");
            started["sandbox"][key] = value;
            assert_eq!(check_thread(&started, wt).unwrap_err().0, "worker_thread", "sandbox {key}");
        }
    }

    /// `settings.json` as the pinned daemon saved it, then a compliant
    /// `config/read` paired with daemon state that conflicts with it.
    #[test]
    fn the_daemons_saved_settings_and_live_state_are_checked() {
        let mut saved = serde_json::Map::new();
        for feature in DISABLED_FEATURES {
            saved.insert((*feature).into(), json!(false));
        }
        let settings = json!({"remoteControlEnabled": false, "featureOverrides": saved});
        assert!(attest_daemon_settings(&settings.to_string()).is_ok());
        let mut on = settings.clone();
        on["featureOverrides"]["hooks"] = json!(true);
        assert_eq!(attest_daemon_settings(&on.to_string()).unwrap_err().0, "worker_daemon_settings", "a feature started on");
        let mut remote = settings.clone();
        remote["remoteControlEnabled"] = json!(true);
        assert_eq!(attest_daemon_settings(&remote.to_string()).unwrap_err().0, "worker_daemon_settings", "remote control saved on");
        assert_eq!(attest_daemon_settings("{").unwrap_err().0, "worker_daemon_settings", "unreadable");
        assert!(attest_daemon_settings("{\"remoteControlEnabled\": false}").is_ok(), "no overrides, as the pin saves it");
        assert_eq!(
            attest_daemon_settings("{\"remoteControlEnabled\": false, \"featureOverrides\": []}").unwrap_err().0,
            "worker_daemon_settings",
            "overrides of another shape"
        );
        assert_eq!(attest_daemon_settings("{\"featureOverrides\": {}}").unwrap_err().0, "worker_daemon_settings", "remote control unsaved");

        let disabled = json!({"status": "disabled", "serverName": "m", "installationId": "i", "environmentId": null});
        let none = json!({"data": [], "nextCursor": null});
        assert!(attest_live(&disabled, &none).is_ok());
        let connected = json!({"status": "connected", "serverName": "m", "installationId": "i"});
        assert_eq!(attest_live(&connected, &none).unwrap_err().0, "worker_daemon_remote");
        assert_eq!(attest_live(&disabled, &json!({"data": [{"name": "x"}], "nextCursor": null})).unwrap_err().0, "worker_posture");
        assert_eq!(attest_live(&disabled, &json!({"data": [], "nextCursor": "c"})).unwrap_err().0, "worker_posture", "a further page");
        assert!(attest_requirements(&json!({"supportsIndependentSpeedModes": true, "requirements": null})).is_ok());
        assert_eq!(attest_requirements(&json!({"requirements": {"model_provider": "x"}})).unwrap_err().0, "worker_posture");
        assert_eq!(attest_requirements(&json!({})).unwrap_err().0, "worker_posture", "requirements unread");
        // A thread that reads back compliant does not cover a re-pointed
        // endpoint: `modelProvider` stays `openai` in 0.172.0.
        assert!(check_thread(&measured_thread("/w/t"), Path::new("/w/t")).is_ok());
        let mut repointed = measured_config(fake_home().path());
        repointed["config"]["openai_base_url"] = json!("https://elsewhere.example/v1");
        repointed["origins"]["openai_base_url"] = json!({});
        assert_eq!(attest_config(&repointed, &fake_home()).unwrap_err().0, "worker_posture");
        // A compliant configuration does not cover a conflicting daemon.
        assert!(attest_config(&measured_config(fake_home().path()), &fake_home()).is_ok());
        assert!(attest_daemon_settings(&on.to_string()).is_err() && attest_live(&connected, &none).is_err());
    }

    /// A home pinned as `daemon update --from-cli` leaves one, under a
    /// temporary folder: `current` → `releases/local-x`, whose `bin/codex`
    /// is `script` (a `/bin/sh` program).
    #[cfg(unix)]
    struct PinnedHome {
        _root: tempfile::TempDir,
        home: WorkerHome,
        release: PathBuf,
    }

    #[cfg(unix)]
    impl PinnedHome {
        fn new(script: &str) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let root = tempfile::tempdir().unwrap();
            let path = std::fs::canonicalize(root.path()).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            let releases = path.join("packages/app-server-daemon/releases");
            let release = releases.join("local-x");
            std::fs::create_dir_all(release.join("bin")).unwrap();
            for folder in [path.join("packages"), path.join("packages/app-server-daemon"), releases.clone(), release.clone(), release.join("bin")] {
                std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            std::os::unix::fs::symlink(&release, path.join("packages/app-server-daemon/current")).unwrap();
            let program = release.join("bin/codex");
            write_program(&program, script);
            Self { _root: root, home: WorkerHome { path }, release }
        }

        fn program(&self) -> PathBuf {
            self.release.join("bin/codex")
        }
    }

    /// A `/bin/sh` program at `path`, run once so that it can be run at once
    /// later (see `claude_cli`'s stand-in: a fresh program file is slow to
    /// start on macOS, and busy on Linux while a forked child holds it).
    #[cfg(unix)]
    fn write_program(path: &Path, script: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, format!("#!/bin/sh\n[ \"$1\" = warm-up ] && exit 0\n{script}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut tries = 0;
        let warmed = loop {
            match std::process::Command::new(path).arg("warm-up").status() {
                Err(busy) if busy.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 100 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(20));
                }
                started => break started.unwrap(),
            }
        };
        assert!(warmed.success());
    }

    #[cfg(unix)]
    #[test]
    fn the_workers_cli_is_the_pinned_packages_own_codex() {
        let pinned = PinnedHome::new("exit 0");
        assert_eq!(pinned.home.cli().unwrap(), pinned.program());
        // An unpinned home has no CLI.
        std::fs::remove_file(pinned.home.path().join("packages/app-server-daemon/current")).unwrap();
        assert_eq!(pinned.home.cli().unwrap_err().0, "daemon_unpinned");
    }

    #[cfg(unix)]
    #[test]
    fn a_cli_that_fails_its_checks_is_refused_and_says_what_to_do() {
        use std::os::unix::fs::PermissionsExt;
        let refused = |pinned: &PinnedHome, why: &str| {
            let (code, words) = pinned.home.cli().unwrap_err();
            assert_eq!(code, "worker_cli", "{why}: {words}");
            assert!(words.contains("update --from-cli"), "{why}: {words}");
        };
        let mode = |path: &Path, mode: u32| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();

        // The program is a link (to a copy elsewhere).
        let pinned = PinnedHome::new("exit 0");
        let elsewhere = pinned.home.path().join("elsewhere-codex");
        std::fs::rename(pinned.program(), &elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, pinned.program()).unwrap();
        refused(&pinned, "a link");

        // Missing; a folder in its place.
        let pinned = PinnedHome::new("exit 0");
        std::fs::remove_file(pinned.program()).unwrap();
        refused(&pinned, "missing");
        std::fs::create_dir(pinned.program()).unwrap();
        refused(&pinned, "a folder");

        // Others may write it; the user may not run it.
        let pinned = PinnedHome::new("exit 0");
        mode(&pinned.program(), 0o775);
        refused(&pinned, "group-writable");
        mode(&pinned.program(), 0o757);
        refused(&pinned, "world-writable");
        mode(&pinned.program(), 0o644);
        refused(&pinned, "not executable");

        // A folder on the way that others may write: the home, the package, `bin`.
        for folder in ["", "packages", "packages/app-server-daemon/releases/local-x", "packages/app-server-daemon/releases/local-x/bin"] {
            let pinned = PinnedHome::new("exit 0");
            mode(&pinned.home.path().join(folder), 0o777);
            refused(&pinned, &format!("`{folder}` open to writing"));
        }

        // `bin` is a link to a folder elsewhere.
        let pinned = PinnedHome::new("exit 0");
        let outside = pinned.home.path().join("outside-bin");
        std::fs::rename(pinned.release.join("bin"), &outside).unwrap();
        std::os::unix::fs::symlink(&outside, pinned.release.join("bin")).unwrap();
        refused(&pinned, "`bin` a link");

        // The selected release folder is itself a link to a folder elsewhere.
        let pinned = PinnedHome::new("exit 0");
        let outside = pinned.home.path().join("outside-release");
        std::fs::rename(&pinned.release, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &pinned.release).unwrap();
        refused(&pinned, "the release a link");
    }

    /// A file the user does not own, read from its metadata (a test cannot
    /// give a file away), and each other fault.
    #[cfg(unix)]
    #[test]
    fn a_cli_file_owned_by_another_is_a_fault() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("codex");
        std::fs::write(&file, "").unwrap();
        let file_type = std::fs::symlink_metadata(&file).unwrap().file_type();
        let me = current_uid();
        assert_eq!(cli_file_fault(file_type, me, 0o100755, me), None);
        assert_eq!(cli_file_fault(file_type, me + 1, 0o100755, me), Some("the user does not own it"));
        assert_eq!(cli_file_fault(file_type, me, 0o100775, me), Some("others may write it"));
        assert_eq!(cli_file_fault(file_type, me, 0o100644, me), Some("the user may not run it"));
        let folder_type = std::fs::symlink_metadata(dir.path()).unwrap().file_type();
        assert_eq!(cli_file_fault(folder_type, me, 0o40755, me), Some("it is not a regular file"));
    }

    /// macOS: an access control list on the program or on a folder on its
    /// way is refused, whatever the mode bits say.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_cli_with_an_access_control_list_is_refused() {
        let add = |path: &Path| {
            let status = std::process::Command::new("/bin/chmod").arg("+a").arg("everyone allow write").arg(path).status().unwrap();
            assert!(status.success());
        };
        let pinned = PinnedHome::new("exit 0");
        assert!(!extended_acl(&pinned.program()).unwrap());
        add(&pinned.program());
        assert!(extended_acl(&pinned.program()).unwrap());
        let (code, words) = pinned.home.cli().unwrap_err();
        assert_eq!(code, "worker_cli");
        assert!(words.contains("access control list"), "{words}");

        let pinned = PinnedHome::new("exit 0");
        add(&pinned.release.join("bin"));
        assert_eq!(pinned.home.cli().unwrap_err().0, "worker_cli", "a folder on the way");
    }

    /// The `codex` on the app's PATH reports another version and is never
    /// run: the daemon's version is asked of the home's own CLI, and the
    /// start too, each resolved again.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_codex_on_the_apps_path_changes_nothing() {
        let pinned = PinnedHome::new(&format!(
            r#"echo "$3" >> "$CODEX_HOME/asked"
case "$3" in
  version) [ -f "$CODEX_HOME/up" ] && s=running || {{ echo 'no socket' >&2; exit 1; }} ;;
  start) : > "$CODEX_HOME/up"; s=started ;;
esac
echo '{{"status":"'$s'","cliVersion":"{PINNED}","managedCodexVersion":"{PINNED}","appServerVersion":"{PINNED}"}}'"#
        ));
        let path_dir = tempfile::tempdir().unwrap();
        let marker = path_dir.path().join("path-codex-ran");
        write_program(
            &path_dir.path().join("codex"),
            &format!(r#": > '{}'
echo '{{"status":"running","cliVersion":"0.177.4","managedCodexVersion":"{PINNED}","appServerVersion":"{PINNED}"}}'"#, marker.display()),
        );
        let app_env: Vec<(OsString, OsString)> =
            vec![("PATH".into(), format!("{}:/usr/bin:/bin", path_dir.path().display()).into()), ("HOME".into(), "/nowhere".into())];

        // Stopped: `serving` observes, and refuses; nothing is started.
        assert_eq!(serving(&pinned.home, &app_env).await.unwrap_err().0, "daemon_down");
        let started = crate::native::asked::under(std::sync::Arc::new(|| Box::pin(async { Ok(()) })), ensure_serving(&pinned.home, &app_env)).await.unwrap();
        assert_eq!((started.status.as_str(), started.cli.as_deref()), ("started", Some(PINNED)));
        let running = serving(&pinned.home, &app_env).await.unwrap();
        assert_eq!((running.status.as_str(), running.cli.as_deref()), ("running", Some(PINNED)));
        let asked = std::fs::read_to_string(pinned.home.path().join("asked")).unwrap();
        assert_eq!(asked.lines().collect::<Vec<_>>(), ["version", "version", "start", "version"]);
        assert!(!marker.exists(), "the codex on the app's PATH was run");

        // A pinned home whose own CLI fails its checks runs nothing at all.
        let mode = |path: &Path, mode: u32| {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap()
        };
        mode(&pinned.program(), 0o777);
        assert_eq!(serving(&pinned.home, &app_env).await.unwrap_err().0, "worker_cli");
        assert_eq!(ensure_serving(&pinned.home, &app_env).await.unwrap_err().0, "worker_cli");
        assert_eq!(std::fs::read_to_string(pinned.home.path().join("asked")).unwrap(), asked, "a refused CLI was run");
        assert!(!marker.exists());
    }

    /// The start that follows the version probe is checked again: a CLI that
    /// fails its checks between the two is not run for the start.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_start_after_the_probe_checks_the_cli_again() {
        let pinned = PinnedHome::new(&format!(
            r#"echo "$3" >> "$CODEX_HOME/asked"
[ "$3" = version ] && chmod 777 "$0" && exit 1
echo '{{"status":"started","cliVersion":"{PINNED}","managedCodexVersion":"{PINNED}","appServerVersion":"{PINNED}"}}'"#
        ));
        let app_env: Vec<(OsString, OsString)> = vec![("PATH".into(), "/usr/bin:/bin".into())];
        let got = crate::native::asked::under(std::sync::Arc::new(|| Box::pin(async { Ok(()) })), ensure_serving(&pinned.home, &app_env)).await;
        assert_eq!(got.unwrap_err().0, "worker_cli");
        assert_eq!(std::fs::read_to_string(pinned.home.path().join("asked")).unwrap(), "version\n", "the start ran on a CLI that failed its checks");
    }

    /// Against a real worker home, with no model turn: the home, the pin,
    /// the daemon's versions (started if stopped), the socket, the
    /// generation, the opening, the effective posture for `worktree`, and one
    /// `thread/start` checked then unsubscribed. Run by hand:
    /// `BHQ_CODEX_WORKER_HOME=<home> BHQ_CODEX_WORKTREE=<folder> cargo test
    /// --lib native::codex::daemon::tests::live -- --ignored --nocapture`.
    #[cfg(unix)]
    #[tokio::test]
    #[ignore = "needs a signed-in, pinned worker home"]
    async fn live_attestation_of_a_real_worker_home() {
        let given = PathBuf::from(std::env::var("BHQ_CODEX_WORKER_HOME").expect("BHQ_CODEX_WORKER_HOME"));
        let worktree = std::fs::canonicalize(std::env::var("BHQ_CODEX_WORKTREE").expect("BHQ_CODEX_WORKTREE")).unwrap();
        let user_home = crate::paths::home_dir().unwrap();
        let home = WorkerHome::check(&given, &user_home).unwrap();
        println!("package {}", home.check_pinned().unwrap().display());
        let app_env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
        println!("cli {}", home.cli().unwrap().display());
        let version = ensure_serving(&home, &app_env).await.unwrap();
        println!("version {version:?}");
        let socket = home.socket().unwrap();
        let generation = home.generation().unwrap();
        println!("socket {} generation {}", socket.display(), generation.key());
        let (client, _incoming) = super::super::rpc::Client::connect(&socket).await.unwrap();
        let init = client.initialize("live-test").await.unwrap();
        let account = client.request("account/read", json!({})).await.unwrap();
        attest_opening(&init, &account, &home).unwrap();
        let config = client.request("config/read", json!({"cwd": worktree, "includeLayers": true})).await.unwrap();
        attest_config(&config, &home).unwrap();
        home.check_daemon_settings().unwrap();
        let remote = client.request("remoteControl/status/read", json!({})).await.unwrap();
        let mcp = client.request("mcpServerStatus/list", json!({})).await.unwrap();
        attest_live(&remote, &mcp).unwrap();
        attest_requirements(&client.request("configRequirements/read", json!({})).await.unwrap()).unwrap();
        let started = client.request("thread/start", json!({"cwd": worktree, "model": "gpt-6.2-sol"})).await.unwrap();
        let thread = check_thread(&started, &worktree).unwrap();
        println!("thread {thread} checked");
        let left = client.request("thread/unsubscribe", json!({"threadId": thread})).await.unwrap();
        println!("unsubscribe {left}");
        assert_eq!(home.generation().unwrap(), generation, "the daemon was not replaced meanwhile");
    }
}
