//! The one module that runs the `claude` command.
//!
//! bot-hq starts no coding agent of its own in this area. A task is a Claude
//! Code background session, and everything bot-hq does to one is a `claude`
//! command a person could type: `claude --bg …` to start or wake it,
//! `claude agents --json --all` to see it, `claude stop` and `claude rm`.
//! The feature is a research preview, so the commands and what they print can
//! change; that is why they are all here and nowhere else.
//!
//! **What a command is given.**
//! - The prompt goes after a `--` and is the last argument. Without the `--`
//!   an option that takes several values swallowed it, and the session
//!   started with nothing to do (measured).
//! - Its environment is a short list of the app's own variables
//!   ([`KEPT_VARIABLES`]). Nothing bot-hq sets for its own participants can
//!   reach a native session.
//!
//! **What a command is never subjected to.** The first `claude --bg` starts
//! Claude Code's background service, which owns every background session on
//! the machine, the user's own included. So:
//! - the command runs in a process group of its own, and a signal aimed at
//!   bot-hq's group (Ctrl+C in the terminal that started the app) does not
//!   reach it or what it starts;
//! - when a command overruns its time limit, that one process is killed and
//!   nothing else: never its group;
//! - its output goes to files, not pipes, so a service that inherited them
//!   can neither hold a call open nor be killed by a closed pipe. The command
//!   writes through a handle that only appends; the reply is read through a
//!   separate one, so what stays running can write at any moment without
//!   writing over, or moving, what is read. What is read back is capped; what
//!   a surviving service goes on writing to the (by then deleted) file is not.
//!
//! **What comes back is evidence, not truth.** A reply is the text a human
//! would have seen. [`read_reply`] recognises the few shapes recorded on
//! Claude Code 2.1.322; anything else, a timeout included, is `Other`, and
//! the caller asks the registry what actually happened.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::future::BoxFuture;

/// The app's variables a `claude` command is started with. The first seven
/// are the environment the commands were measured in. The rest cannot come
/// from the user's shell files and change nothing about Claude Code itself:
/// the SSH agent's socket (git over SSH), the per-user temporary directory
/// (so the command computes the same paths as one typed in the user's own
/// terminal), and the locale.
pub const KEPT_VARIABLES: &[&str] =
    &["HOME", "USER", "LOGNAME", "SHELL", "TERM", "LANG", "PATH", "SSH_AUTH_SOCK", "TMPDIR", "LC_ALL", "LC_CTYPE"];

/// The variable that names the config folder a `claude` command runs under:
/// the account it is signed in as, and with it the background service, the
/// list of sessions, the sessions' records and the trusted checkouts of that
/// folder (measured on 2.1.334: each is kept per folder, and a command under
/// one folder reaches no session of another). It is never kept from the
/// app's own environment ([`KEPT_VARIABLES`]): a run is given it only when
/// the run was started on a saved model row that names a folder, and then
/// every command of that run is given the same value, for the run's life.
pub const ACCOUNT_VARIABLE: &str = "CLAUDE_CONFIG_DIR";

/// How a run of the command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ran {
    /// It exited: with this code, or `None` when a signal ended it.
    Finished { code: Option<i32> },
    /// It was still running at its time limit and was killed. What it did
    /// before that is not known.
    TimedOut,
    /// It was never started: the program is missing, or an argument was
    /// refused here. `stderr` says which.
    NotStarted,
}

/// What one run of the command gave back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliReply {
    pub ran: Ran,
    pub stdout: String,
    pub stderr: String,
}

impl CliReply {
    fn not_started(why: impl Into<String>) -> Self {
        Self { ran: Ran::NotStarted, stdout: String::new(), stderr: why.into() }
    }

    /// The command ran to its end and exited with 0.
    pub fn succeeded(&self) -> bool {
        self.ran == Ran::Finished { code: Some(0) }
    }
}

/// What a start or a wake said, as far as it is recognised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// `backgrounded · <short> · <name>`: a session runs under this short id.
    /// `waiting_for_prompt` is the "idle — send a prompt to start" form: it
    /// started with nothing to do.
    Backgrounded { short: String, name: Option<String>, waiting_for_prompt: bool },
    /// `note: woke session <short> with its saved options (…)`: the same
    /// session, resumed with what it was started with.
    Woke { short: String, saved_options: String },
    /// `note: session <of> is already running in the background, so this
    /// started a copy as <new>.` The original was alive; `new` is another
    /// session.
    Copy { of: String, new: String },
    /// `Workspace not trusted. Run `claude` in <dir> once …`.
    NotTrusted { dir: String },
    /// Anything else. Not a failure and not a success: unknown.
    Other,
}

fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A short id as Claude Code prints it: eight lower-case hex digits.
fn is_short_id(text: &str) -> bool {
    is_hex(text, 8)
}

/// A full session id: lower-case hex in groups of 8-4-4-4-12.
fn is_session_id(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.len() == 5 && groups.iter().zip([8, 4, 4, 4, 12]).all(|(group, len)| is_hex(group, len))
}

/// `<short> …`: the short id a piece of a reply starts with.
fn leading_short_id(text: &str) -> Option<&str> {
    let id = text.get(..8).filter(|id| is_short_id(id))?;
    // Eight hex digits of something longer are not a short id.
    let next = text[8..].chars().next();
    (!next.is_some_and(|c| c.is_ascii_alphanumeric())).then_some(id)
}

/// What a stop's or a removal's run says about the command itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    /// It ran to its end and exited with 0.
    Done,
    /// Claude Code refused, in words that are recognised: nothing was done,
    /// and nothing is still on its way.
    Refused,
    /// It was never run: nothing left bot-hq.
    NotRun,
    /// Anything else: it was killed at its time limit, a signal ended it,
    /// its end was not seen, or it exited with an error that is no
    /// recognised refusal. What it did, or will still do, is not known.
    Unknown,
}

/// Read a stop's run. No refusal of a stop has been recorded, so an error
/// exit says nothing about whether the stop was handed on.
pub fn read_stop(reply: &CliReply) -> Told {
    match reply.ran {
        Ran::NotStarted => Told::NotRun,
        Ran::Finished { code: Some(0) } => Told::Done,
        Ran::Finished { .. } | Ran::TimedOut => Told::Unknown,
    }
}

/// What `claude daemon status` says of Claude Code's background service,
/// which owns every background session's worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Service {
    /// It runs.
    Running,
    /// It is not running, and its roster holds no worker. The service runs on
    /// demand and, in its own help's words, "exits once no client is
    /// connected and no background session is running" (2.1.331): so no
    /// background session has a process, a `claude stop` reaches nobody, and
    /// none is on its way. (Its `daemon stop --keep-workers` leaves workers
    /// running without it: those are in the roster, and then this is not
    /// said.)
    DownWithNoWorkers,
    /// Anything else: the command did not run, or said something that was
    /// not recorded.
    NotKnown,
}

/// Read a run of `claude daemon status`, as recorded on 2.1.331 and 2.1.340.
///
/// Running: it exits with 0 and prints, on stdout, lines that open `pid:`
/// and, under `bg sessions:`, `bg workers:   3 running (control.sock), 3 in
/// roster.json`. Not running: it exits with 1 and prints `not running` as its
/// first line, and `bg workers:   0 in roster.json (control unreachable)`:
/// on stderr in 2.1.331, on stdout in 2.1.340 (feedback #211), with the other
/// stream empty. Only those shapes are read; a "not running" whose roster
/// holds workers, or names no count, is not known.
pub fn read_service(reply: &CliReply) -> Service {
    let Ran::Finished { code: Some(code) } = reply.ran else {
        return Service::NotKnown;
    };
    let said = |text: &str, opens: &str| text.lines().map(str::trim).find_map(|line| line.strip_prefix(opens).map(|rest| rest.trim().to_string()));
    match code {
        0 if said(&reply.stdout, "pid:").is_some_and(|pid| pid.parse::<u32>().is_ok_and(|pid| pid > 0)) => Service::Running,
        1 => {
            let words = match (reply.stdout.trim().is_empty(), reply.stderr.trim().is_empty()) {
                (true, false) => &reply.stderr,
                (false, true) => &reply.stdout,
                _ => return Service::NotKnown,
            };
            let first = words.lines().map(str::trim).find(|line| !line.is_empty());
            let no_workers = said(words, "bg workers:").is_some_and(|workers| workers == "0 in roster.json" || workers.starts_with("0 in roster.json "));
            if first == Some("not running") && no_workers {
                Service::DownWithNoWorkers
            } else {
                Service::NotKnown
            }
        }
        _ => Service::NotKnown,
    }
}

/// Read the removal of the session `short_id`. A refusal, as recorded, opens
/// with a line `kept <short id> — its worktree is still at …` (the session
/// has unpushed commits, or uncommitted changes). Only that line, naming
/// this very session, is a refusal: an error that merely quotes the command
/// is not. And a reply that says the session was kept is never a removal,
/// whatever its exit code.
pub fn read_removal(reply: &CliReply, short_id: &str) -> Told {
    let Ran::Finished { code: Some(code) } = reply.ran else {
        return if reply.ran == Ran::NotStarted { Told::NotRun } else { Told::Unknown };
    };
    let kept = reply.stdout.lines().chain(reply.stderr.lines()).any(|line| line.strip_prefix("kept ").and_then(leading_short_id).is_some_and(|kept| is_short_id(short_id) && kept == short_id));
    match (kept, code) {
        (true, _) => Told::Refused,
        (false, 0) => Told::Done,
        (false, _) => Told::Unknown,
    }
}

/// Read a start's or a wake's reply.
pub fn read_reply(reply: &CliReply) -> Reply {
    let Ran::Finished { code } = reply.ran else {
        return Reply::Other;
    };
    let lines = || reply.stdout.lines().chain(reply.stderr.lines()).map(str::trim);

    if let Some(rest) = lines().find_map(|line| line.strip_prefix("Workspace not trusted.")) {
        let dir = rest
            .split_once("Run `claude` in ")
            .and_then(|(_, after)| after.split_once(" once"))
            .map(|(dir, _)| dir.trim().to_string())
            .unwrap_or_default();
        return Reply::NotTrusted { dir };
    }
    if code != Some(0) {
        return Reply::Other;
    }
    // A note decides before the "backgrounded" line does: a copy prints both.
    // A note that is there but does not read as recorded is unknown.
    if let Some(note) = lines().find(|line| line.starts_with("note: session ") && line.contains("started a copy")) {
        let of = note.strip_prefix("note: session ").and_then(leading_short_id);
        let new = note.split_once("started a copy as ").and_then(|(_, after)| leading_short_id(after));
        return match (of, new) {
            (Some(of), Some(new)) => Reply::Copy { of: of.to_string(), new: new.to_string() },
            _ => Reply::Other,
        };
    }
    if let Some(note) = lines().find_map(|line| line.strip_prefix("note: woke session ")) {
        let Some(short) = leading_short_id(note) else {
            return Reply::Other;
        };
        let saved_options = note
            .split_once('(')
            .and_then(|(_, after)| after.split_once(')'))
            .map(|(options, _)| options.trim().to_string())
            .unwrap_or_default();
        return Reply::Woke { short: short.to_string(), saved_options };
    }
    if let Some(rest) = lines().find_map(|line| line.strip_prefix("backgrounded")) {
        let mut parts = rest.split('·').map(str::trim).filter(|part| !part.is_empty());
        let (Some(first), second) = (parts.next(), parts.next()) else {
            return Reply::Other;
        };
        let Some(short) = leading_short_id(first) else {
            return Reply::Other;
        };
        let waiting_for_prompt = rest.contains("send a prompt to start");
        let name = second
            .map(|name| name.split_once(" (").map_or(name, |(name, _)| name).trim().to_string())
            .filter(|name| !name.is_empty());
        return Reply::Backgrounded { short: short.to_string(), name, waiting_for_prompt };
    }
    Reply::Other
}

/// The environment a `claude` command gets, from the app's own.
pub fn task_env(app: impl IntoIterator<Item = (OsString, OsString)>) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> =
        app.into_iter().filter(|(name, _)| name.to_str().is_some_and(|name| KEPT_VARIABLES.contains(&name))).collect();
    // A terminal program expects these two; the app may have been started
    // without them.
    for (name, value) in [("TERM", "xterm-256color"), ("LANG", "en_US.UTF-8")] {
        if !env.iter().any(|(kept, _)| kept == name) {
            env.push((name.into(), value.into()));
        }
    }
    env
}

/// The longest prompt passed on a command line. Far under the system's limit
/// for arguments, far over any brief.
const MAX_PROMPT_BYTES: usize = 200_000;

fn checked_prompt(prompt: &str) -> Result<&str, String> {
    if prompt.trim().is_empty() {
        return Err("the prompt is empty: the session would start with nothing to do".into());
    }
    if prompt.contains('\0') {
        return Err("the prompt holds a NUL character".into());
    }
    if prompt.len() > MAX_PROMPT_BYTES {
        return Err(format!("the prompt is {} bytes; the most passed on a command line is {MAX_PROMPT_BYTES}", prompt.len()));
    }
    Ok(prompt)
}

fn checked_short_id(short_id: &str) -> Result<&str, String> {
    if is_short_id(short_id) {
        Ok(short_id)
    } else {
        Err(format!("{short_id:?} is not a session's short id (eight hex digits)"))
    }
}

/// `claude --bg -n <name> --settings <file> -w <name> -- <prompt>`.
///
/// `-w <name>` has Claude Code make a git worktree for the session, under
/// the checkout the command runs in, in `.claude/worktrees/<name>`, on a
/// branch `worktree-<name>`. The session works there from its start, so it
/// keeps no other task out of the checkout. The worktree is named as the
/// session is: one name, which no other run has.
#[derive(Default,Debug,Clone,PartialEq,Eq,serde::Serialize,serde::Deserialize)]
pub struct TaskSelection {
    pub model: Option<String>,
    pub effort: Option<String>,
    /// A saved model row's id, in place of a model name: the row's model name
    /// is what the command line is given, and the row's config folder is
    /// what the run runs under. Resolved by the runner before a start is
    /// written down; never given to `claude` itself. Selections written
    /// before it existed read as none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
}

impl TaskSelection {
    /// Whether a model name is one `--model` can be given.
    pub fn model_name_usable(name: &str) -> bool {
        !name.is_empty() && name.len() <= 128 && name.as_bytes()[0].is_ascii_alphanumeric() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.[]".contains(&b))
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.model_id.is_some() && self.model.is_some() {
            return Err("`model_id` names a saved model row and `model` a Claude model name: give one or the other".into());
        }
        if self.model_id.as_deref().is_some_and(|id| id.trim().is_empty() || id.len() > 128) {
            return Err("invalid saved model row id".into());
        }
        if self.model.as_deref().is_some_and(|model| !Self::model_name_usable(model)) {
            return Err("invalid Claude model name or alias".into());
        }
        // A saved row's effort is held to its runtime's own list once the row is read (a Codex
        // model's efforts are the daemon's); here it need only be one plain word.
        let effort_ok = |effort: &str| match self.model_id {
            None => Self::claude_effort(effort),
            Some(_) => !effort.is_empty() && effort.len() <= 32 && effort.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_".contains(&b)),
        };
        if self.effort.as_deref().is_some_and(|effort| !effort_ok(effort)) {
            return Err(if self.model_id.is_some() { "invalid effort level".into() } else { "invalid Claude effort level".into() });
        }
        Ok(())
    }

    /// Whether `effort` is one of Claude Code's `--effort` levels.
    pub fn claude_effort(effort: &str) -> bool {
        matches!(effort, "low" | "medium" | "high" | "xhigh" | "max")
    }
}

pub fn argv_launch(name: &str, settings: &Path, prompt: &str) -> Result<Vec<OsString>, String> {
    argv_launch_selected(name,settings,prompt,&TaskSelection::default())
}

fn argv_launch_selected(name:&str,settings:&Path,prompt:&str,selection:&TaskSelection)->Result<Vec<OsString>,String> {
    selection.validate()?;
    if selection.model_id.is_some() {
        return Err("a saved model row is resolved to its model name and folder before a launch; this selection was not".into());
    }
    let plain = !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('-')
        && name.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'-'));
    if !plain {
        return Err(format!("{name:?} is not a session name bot-hq gives (lower-case letters, digits and dashes)"));
    }
    if !settings.is_absolute() {
        return Err(format!("the settings file's path is not absolute: {}", settings.display()));
    }
    let prompt = checked_prompt(prompt)?;
    let mut args=vec!["--bg".into(), "-n".into(), name.into(), "--settings".into(), settings.into(), "-w".into(), name.into()];
    if let Some(model)=&selection.model {args.extend(["--model".into(),model.into()]);}
    if let Some(effort)=&selection.effort {args.extend(["--effort".into(),effort.into()]);}
    args.extend(["--".into(),prompt.into()]);
    Ok(args)
}

/// `claude --bg --resume <session id> -- <prompt>`.
pub fn argv_resume(session_id: &str, prompt: &str) -> Result<Vec<OsString>, String> {
    if !is_session_id(session_id) {
        return Err(format!("{session_id:?} is not a session id"));
    }
    let prompt = checked_prompt(prompt)?;
    Ok(vec!["--bg".into(), "--resume".into(), session_id.into(), "--".into(), prompt.into()])
}

/// `claude agents --json --all`: every session, the finished ones included.
pub fn argv_agents() -> Vec<OsString> {
    vec!["agents".into(), "--json".into(), "--all".into()]
}

/// `claude stop <short id>`.
pub fn argv_stop(short_id: &str) -> Result<Vec<OsString>, String> {
    Ok(vec!["stop".into(), checked_short_id(short_id)?.into()])
}

/// `claude rm <short id>`, with `--discard-unpushed <token>` only when the
/// caller passes the token Claude Code itself printed.
pub fn argv_remove(short_id: &str, discard: Option<&str>) -> Result<Vec<OsString>, String> {
    let mut args: Vec<OsString> = vec!["rm".into(), checked_short_id(short_id)?.into()];
    if let Some(token) = discard {
        // `<commit>@<worktree id>`, as in Claude Code's own refusal.
        let shaped = token.split_once('@').is_some_and(|(commit, worktree)| is_hex(commit, 40) && is_hex(worktree, 32));
        if !shaped {
            return Err(format!("{token:?} is not a discard token as `claude rm` prints it"));
        }
        args.extend(["--discard-unpushed".into(), token.into()]);
    }
    Ok(args)
}

/// `claude attach <short id>`: the session opened in the terminal the command
/// runs in. Not run through [`ClaudeCli`]: it is a program for a person at a
/// terminal, and is given one (`src/native/view.rs`).
///
/// As recorded on 2.1.322: it also takes part of a session's NAME in place
/// of the id, so whoever calls this makes sure no other session's name
/// holds the short id; it wakes a session that has no process; and leaving
/// it (Ctrl+Z) does not stop the session.
/// `claude daemon status`: whether Claude Code's background service runs.
pub fn argv_service() -> Vec<OsString> {
    vec!["daemon".into(), "status".into()]
}

/// Whether the API answers (#189): one print-mode request that writes no
/// session, reads no settings, hooks, MCP servers or CLAUDE.md
/// (`--safe-mode`), offers no tools, and asks for one word. Measured by hand
/// on Claude Code 2.1.334, December 5: about 3.6 s, about $0.0075 on Opus
/// 5.5. `model`: the model to ask, a plain model id or alias; `None` is the
/// account's default.
pub fn argv_probe(model: Option<&str>) -> Result<Vec<OsString>, String> {
    let mut args: Vec<OsString> = ["-p", "--safe-mode", "--no-session-persistence", "--tools", "", "--system-prompt", "Answer with the single word ok.", "--output-format", "json"]
        .iter()
        .map(OsString::from)
        .collect();
    if let Some(model) = model {
        let plain = (1..=100).contains(&model.len()) && !model.starts_with('-') && model.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-:@/[]".contains(&b));
        if !plain {
            return Err(format!("`{model}` is no model id the check can name"));
        }
        args.push("--model".into());
        args.push(model.into());
    }
    args.push("--".into());
    args.push("ok".into());
    Ok(args)
}

/// What a check of whether the API answers came to ([`read_probe`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// It answered: `claude` ended well, and its JSON says no error.
    Answers,
    /// It did not: the error's word as Claude Code's JSON names it, or that
    /// it did not answer in time.
    Fails(String),
    /// Nothing that says either: why.
    NotKnown(String),
}

impl Probe {
    /// As task_read and the words show it.
    pub fn words(&self) -> String {
        match self {
            Probe::Answers => "answers".into(),
            Probe::Fails(word) => format!("fails: {word}"),
            Probe::NotKnown(why) => format!("not_known: {why}"),
        }
    }
}

/// Read a check's reply ([`argv_probe`]). Only `is_error`, `subtype` and
/// `api_error_status` are read: none of the reply's text is kept.
pub fn read_probe(reply: &CliReply) -> Probe {
    let word = |value: &serde_json::Value| value.as_str().filter(|w| (1..=64).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))).map(str::to_string);
    match reply.ran {
        Ran::NotStarted => return Probe::NotKnown("the check could not be run".into()),
        Ran::TimedOut => return Probe::Fails("no answer in time".into()),
        Ran::Finished { .. } => {}
    }
    let Ok(said) = serde_json::from_str::<serde_json::Value>(reply.stdout.trim()) else {
        return match &reply.ran {
            Ran::Finished { code: Some(0) } => Probe::NotKnown("its answer could not be read".into()),
            _ => Probe::NotKnown("it ended with an error and no answer that could be read".into()),
        };
    };
    match (said["is_error"].as_bool(), &reply.ran) {
        (Some(false), Ran::Finished { code: Some(0) }) => Probe::Answers,
        (Some(true), _) => {
            let status = said["api_error_status"].as_u64().map(|status| status.to_string());
            Probe::Fails(status.or_else(|| word(&said["subtype"])).unwrap_or_else(|| "error".into()))
        }
        _ => Probe::NotKnown("its answer says neither".into()),
    }
}

pub fn argv_attach(short_id: &str) -> Result<Vec<OsString>, String> {
    Ok(vec!["attach".into(), checked_short_id(short_id)?.into()])
}

/// The `claude` commands the area uses. One implementation runs the real
/// program; tests use a stand-in.
///
/// Every command takes the config folder it runs under (`account`:
/// [`ACCOUNT_VARIABLE`]), `None` for Claude Code's default folder. A
/// command for a run is given the run's own folder, always: under another
/// folder it would reach another account's sessions, or none.
pub trait ClaudeCli: Send + Sync {
    /// Start a new background session from the checkout `cwd`, in a
    /// worktree of its own that is named as the session is.
    fn launch<'a>(&'a self, cwd: &'a Path, name: &'a str, settings: &'a Path, prompt: &'a str, account: Option<&'a str>) -> BoxFuture<'a, CliReply>;
    fn launch_selected<'a>(&'a self,cwd:&'a Path,name:&'a str,settings:&'a Path,prompt:&'a str,selection:&'a TaskSelection,account:Option<&'a str>)->BoxFuture<'a,CliReply> {
        if selection == &TaskSelection::default() {return self.launch(cwd,name,settings,prompt,account)}
        Box::pin(async {CliReply::not_started("this Claude connector cannot select model/effort")})
    }
    /// Wake a session that has no process, with a prompt.
    fn resume<'a>(&'a self, cwd: &'a Path, session_id: &'a str, prompt: &'a str, account: Option<&'a str>) -> BoxFuture<'a, CliReply>;
    /// The registry of one folder, as JSON on stdout.
    fn agents<'a>(&'a self, account: Option<&'a str>) -> BoxFuture<'a, CliReply>;
    fn stop<'a>(&'a self, short_id: &'a str, account: Option<&'a str>) -> BoxFuture<'a, CliReply>;
    fn remove<'a>(&'a self, short_id: &'a str, discard: Option<&'a str>, account: Option<&'a str>) -> BoxFuture<'a, CliReply>;
    /// Whether Claude Code's background service of the folder runs, as
    /// `claude daemon status` says it ([`read_service`]). A connector that
    /// does not ask says nothing, which is read as not known.
    fn service<'a>(&'a self, _account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
        Box::pin(async { CliReply::not_started("this Claude connector does not ask after the background service") })
    }
    /// Check whether the API answers, under the folder's account, on `model`
    /// ([`argv_probe`]). A connector that cannot check says nothing.
    fn probe<'a>(&'a self, _account: Option<&'a str>, _model: Option<&'a str>) -> BoxFuture<'a, CliReply> {
        Box::pin(async { CliReply::not_started("this Claude connector does not check the API") })
    }
}

/// How long each command may run before it is killed.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub start: Duration,
    pub agents: Duration,
    pub stop: Duration,
    pub remove: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            start: Duration::from_secs(90),
            agents: Duration::from_secs(20),
            stop: Duration::from_secs(60),
            remove: Duration::from_secs(120),
        }
    }
}

/// The real `claude` program.
pub struct RealClaude {
    program: OsString,
    env: Vec<(OsString, OsString)>,
    /// Where the commands that belong to no project are run: a folder with no
    /// Claude Code settings of its own.
    neutral_dir: PathBuf,
    limits: Limits,
    /// The app's word that it is closing ([`crate::native::handle::Wanted`]),
    /// when the commands are to hear it: a command that only reads (the
    /// list, the service's status) is ended at that word, so that none
    /// outlives the app (#197). `None`: nothing is ended for it.
    closing: Option<crate::native::handle::Wanted>,
}

/// What a command that is ended because the app is closing says, beside
/// [`Ran::TimedOut`]: what it would have shown is not known.
pub const ENDED_AT_CLOSE: &str = "ended: bot-hq is closing";

/// Whether a command is ended when the app closes ([`RealClaude::closing_on`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AtClose {
    /// It only reads: ended, and not begun once the app is closing.
    Ends,
    /// It hands something on to Claude Code's service (a start, a wake, a
    /// stop, a removal): it runs to its end as a process of its own. Ended
    /// midway, what it had handed on would be left unknown; run to its end,
    /// the next start of the app settles it from Claude Code's list (the
    /// DRIVER's word, 2026-12-05). While the app runs, bot-hq's time limit
    /// bounds it; once the app has gone, nothing of bot-hq does: it ends when
    /// `claude` ends it, as each of these does once its hand-over is answered.
    RunsOn,
}

impl RealClaude {
    /// `claude` as found on the app's `PATH`, with the app's environment.
    pub fn new(neutral_dir: PathBuf) -> Self {
        Self::with("claude", std::env::vars_os(), neutral_dir, Limits::default())
    }

    pub fn with(
        program: impl AsRef<OsStr>,
        app_env: impl IntoIterator<Item = (OsString, OsString)>,
        neutral_dir: PathBuf,
        limits: Limits,
    ) -> Self {
        Self { program: program.as_ref().to_os_string(), env: task_env(app_env), neutral_dir, limits, closing: None }
    }

    /// The same, with the commands that only read ended when `wanted` says
    /// the app is closing. That word is said before the app waits for
    /// anything to end, so a command that holds the area's end up is ended
    /// at its beginning.
    pub fn closing_on(mut self, wanted: crate::native::handle::Wanted) -> Self {
        self.closing = Some(wanted);
        self
    }

    /// What a terminal is given to run `claude attach <short id>`: the
    /// program, its arguments, and the same environment every other `claude`
    /// command of the area gets, with the run's folder when it has one.
    pub fn attach(&self, short_id: &str, account: Option<&str>) -> Result<(OsString, Vec<OsString>, Vec<(OsString, OsString)>), String> {
        Ok((self.program.clone(), argv_attach(short_id)?, self.env_under(account)))
    }

    /// The commands' environment, under the folder `account` when there is
    /// one: the app's own value of the variable is never among them
    /// ([`task_env`]), so a run on the default folder gets none.
    fn env_under(&self, account: Option<&str>) -> Vec<(OsString, OsString)> {
        let mut env = self.env.clone();
        if let Some(account) = account {
            env.push((ACCOUNT_VARIABLE.into(), account.into()));
        }
        env
    }

    /// Run the program once, in `cwd`, within `limit`, under the folder
    /// `account` when there is one.
    async fn run(&self, cwd: &Path, args: Result<Vec<OsString>, String>, limit: Duration, account: Option<&str>, at_close: AtClose) -> CliReply {
        let args = match args {
            Ok(args) => args,
            Err(why) => return CliReply::not_started(why),
        };
        let closing = self.closing.as_ref().filter(|_| at_close == AtClose::Ends);
        if closing.is_some_and(|wanted| !wanted.still()) {
            return CliReply::not_started(format!("{ENDED_AT_CLOSE}: the command was not begun"));
        }
        let env = self.env_under(account);
        // Files, not pipes: see the module's notes. The command's handle is
        // opened on its own and appends; a clone of the reader's handle would
        // share one position with it.
        let files = || -> std::io::Result<(std::fs::File, tempfile::NamedTempFile)> {
            let kept = tempfile::NamedTempFile::new()?;
            let for_command = std::fs::OpenOptions::new().append(true).open(kept.path())?;
            Ok((for_command, kept))
        };
        let ((child_out, out), (child_err, err)) = match (files(), files()) {
            (Ok(out), Ok(err)) => (out, err),
            (Err(e), _) | (_, Err(e)) => {
                return CliReply::not_started(format!("no file for the command's output: {e}"));
            }
        };
        let mut cmd = crate::process::tokio_command(&self.program);
        cmd.args(&args)
            .current_dir(cwd)
            .env_clear()
            .envs(env.iter().map(|(name, value)| (name, value)))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::from(child_out))
            .stderr(std::process::Stdio::from(child_err));
        #[cfg(unix)]
        cmd.process_group(0);
        // A command that only reads is this process and no other: dropped unfinished (its caller
        // was ended), it is killed, never its group, which can hold Claude Code's service.
        cmd.kill_on_drop(at_close == AtClose::Ends);
        let mut child = match cmd.spawn() {
            Ok(child) => child,
            Err(e) => {
                let program = Path::new(&self.program).display();
                return CliReply::not_started(format!("{program} could not be started in {}: {e}", cwd.display()));
            }
        };
        let closed = match closing {
            Some(wanted) => wanted.no_longer(),
            None => Box::pin(std::future::pending()),
        };
        let waited = tokio::select! {
            waited = tokio::time::timeout(limit, child.wait()) => Some(waited),
            () = closed => None,
        };
        let ran = match waited {
            Some(Ok(Ok(status))) => Ran::Finished { code: status.code() },
            // The wait itself failed: the command's end was not seen.
            Some(Ok(Err(_))) => Ran::Finished { code: None },
            // At its time limit, or at the app's closing: this process and no other, never its group.
            Some(Err(_)) | None => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                Ran::TimedOut
            }
        };
        let mut stderr = read_back(err.path(), 256 * 1024);
        if waited.is_none() {
            stderr = if stderr.is_empty() { ENDED_AT_CLOSE.to_string() } else { format!("{ENDED_AT_CLOSE}\n{stderr}") };
        }
        CliReply { ran, stdout: read_back(out.path(), 4 * 1024 * 1024), stderr }
    }
}

/// What has been written to the file at `path` so far, from its start, up to
/// `cap` bytes, through a handle of its own.
fn read_back(path: &Path, cap: u64) -> String {
    use std::io::Read;
    let mut bytes = Vec::new();
    if let Ok(file) = std::fs::File::open(path) {
        let _ = file.take(cap).read_to_end(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

impl ClaudeCli for RealClaude {
    fn launch_selected<'a>(&'a self,cwd:&'a Path,name:&'a str,settings:&'a Path,prompt:&'a str,selection:&'a TaskSelection,account:Option<&'a str>)->BoxFuture<'a,CliReply> {
        Box::pin(self.run(cwd,argv_launch_selected(name,settings,prompt,selection),self.limits.start,account,AtClose::RunsOn))
    }

    fn launch<'a>(&'a self, cwd: &'a Path, name: &'a str, settings: &'a Path, prompt: &'a str, account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
        Box::pin(self.run(cwd, argv_launch(name, settings, prompt), self.limits.start, account, AtClose::RunsOn))
    }

    fn resume<'a>(&'a self, cwd: &'a Path, session_id: &'a str, prompt: &'a str, account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
        Box::pin(self.run(cwd, argv_resume(session_id, prompt), self.limits.start, account, AtClose::RunsOn))
    }

    fn agents<'a>(&'a self, account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
        Box::pin(self.run(&self.neutral_dir, Ok(argv_agents()), self.limits.agents, account, AtClose::Ends))
    }

    fn stop<'a>(&'a self, short_id: &'a str, account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
        Box::pin(self.run(&self.neutral_dir, argv_stop(short_id), self.limits.stop, account, AtClose::RunsOn))
    }

    fn service<'a>(&'a self, account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
        Box::pin(self.run(&self.neutral_dir, Ok(argv_service()), self.limits.agents, account, AtClose::Ends))
    }

    /// A read like the list: ended when the app closes.
    fn probe<'a>(&'a self, account: Option<&'a str>, model: Option<&'a str>) -> BoxFuture<'a, CliReply> {
        Box::pin(self.run(&self.neutral_dir, argv_probe(model), self.limits.stop, account, AtClose::Ends))
    }

    fn remove<'a>(&'a self, short_id: &'a str, discard: Option<&'a str>, account: Option<&'a str>) -> BoxFuture<'a, CliReply> {
        Box::pin(self.run(&self.neutral_dir, argv_remove(short_id, discard), self.limits.remove, account, AtClose::RunsOn))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    /// A full path on the system the tests run on: `/…` is not absolute on Windows.
    fn full(unix: &str) -> PathBuf {
        PathBuf::from(if cfg!(windows) { format!("C:{unix}") } else { unix.to_string() })
    }

    #[test]
    fn selected_model_and_effort_precede_the_literal_prompt() {
        let selection=TaskSelection {model:Some("opus".into()),effort:Some("high".into()),model_id:None};
        let argv=argv_launch_selected("task",&full("/settings"),"--user supplied", &selection).unwrap();
        assert_eq!(strings(&argv)[7..],["--model","opus","--effort","high","--","--user supplied"]);
        for invalid in ["--help","x y","x\nmore",""] {
            assert!(TaskSelection{model:Some(invalid.into()),effort:None,model_id:None}.validate().is_err());
        }
        assert!(TaskSelection{model:None,effort:Some("unknown".into()),model_id:None}.validate().is_err());
        // A saved row's effort is held to its runtime's list later: here one plain word passes.
        assert!(TaskSelection{model:None,effort:Some("ultra".into()),model_id:None}.validate().is_err());
        assert_eq!(TaskSelection{model:None,effort:Some("ultra".into()),model_id:Some("row".into())}.validate(), Ok(()));
        for bad in ["", "Ultra", "two words", "x;y"] {
            assert!(TaskSelection{model:None,effort:Some(bad.into()),model_id:Some("row".into())}.validate().is_err(), "{bad:?}");
        }
    }

    /// A saved model row's id stands in for a model name, never beside one,
    /// and is resolved before any launch: a selection that still carries one
    /// starts nothing. Selections written before the field existed read as
    /// none, and are written as before.
    #[test]
    fn a_saved_model_row_excludes_a_model_name_and_is_resolved_before_a_launch() {
        let row = TaskSelection { model: None, effort: Some("low".into()), model_id: Some("m-1".into()) };
        assert_eq!(row.validate(), Ok(()));
        let both = TaskSelection { model: Some("opus".into()), effort: None, model_id: Some("m-1".into()) };
        assert!(both.validate().unwrap_err().contains("one or the other"));
        for bad in ["", "  ", &"x".repeat(129)] {
            assert!(TaskSelection { model: None, effort: None, model_id: Some(bad.into()) }.validate().is_err(), "{bad:?}");
        }
        assert!(argv_launch_selected("task", &full("/settings"), "do", &row).unwrap_err().contains("resolved"));
        let old: TaskSelection = serde_json::from_str(r#"{"model":"opus","effort":null}"#).unwrap();
        assert_eq!(old, TaskSelection { model: Some("opus".into()), effort: None, model_id: None });
        assert_eq!(serde_json::to_string(&TaskSelection::default()).unwrap(), r#"{"model":null,"effort":null}"#);
        assert_eq!(serde_json::to_string(&row).unwrap(), r#"{"model":null,"effort":"low","model_id":"m-1"}"#);
        assert!(TaskSelection::model_name_usable("claude-opus-4-5[1m]") && !TaskSelection::model_name_usable("--model"));
    }

    #[test]
    fn attach_is_given_a_short_id_and_nothing_else() {
        assert_eq!(strings(&argv_attach("2db186c2").unwrap()), ["attach", "2db186c2"]);
        // Not a name, an option, a full id or a part of one: `claude attach` would take a name's part for an id.
        for not_one in ["", "bhq-pilot-t1-r1-a1b2", "--help", "2db186c2-7d3d-43d9-9ecd-d75125f27323", "2db186c", "2DB186C2", "2db186c2 x"] {
            assert!(argv_attach(not_one).is_err(), "{not_one:?}");
        }
        let real = RealClaude::with(
            "claude",
            [("PATH".into(), "/usr/bin".into()), ("BOT_HQ_SESSION_ID".into(), "s-1".into()), (ACCOUNT_VARIABLE.into(), "/the/apps/own".into())],
            PathBuf::from("/x"),
            Limits::default(),
        );
        let (program, args, env) = real.attach("2db186c2", None).unwrap();
        assert_eq!((program.to_str(), strings(&args)), (Some("claude"), vec!["attach".to_string(), "2db186c2".to_string()]));
        assert!(env.iter().any(|(name, _)| name == "PATH") && !env.iter().any(|(name, _)| name == "BOT_HQ_SESSION_ID"));
        // The app's own folder never reaches a run on the default folder; a run on an account's folder is given exactly that one.
        assert!(!env.iter().any(|(name, _)| name == ACCOUNT_VARIABLE));
        let (_, _, env) = real.attach("2db186c2", Some("/accounts/second")).unwrap();
        assert_eq!(env.iter().filter(|(name, _)| name == ACCOUNT_VARIABLE).map(|(_, value)| value.to_str().unwrap()).collect::<Vec<_>>(), ["/accounts/second"]);
        assert!(real.attach("pilot", None).is_err());
    }

    fn finished(code: i32, stdout: &str, stderr: &str) -> CliReply {
        CliReply { ran: Ran::Finished { code: Some(code) }, stdout: stdout.into(), stderr: stderr.into() }
    }

    const SESSION: &str = "2db186c2-7d3d-43d9-9ecd-d75125f27323";
    const HELP: &str = "  claude agents             list sessions\n  claude attach 2db186c2    open in this terminal\n  claude logs 2db186c2      show recent output\n  claude stop 2db186c2      stop this session\n";

    #[test]
    fn the_prompt_is_the_last_argument_after_a_double_dash() {
        let settings = &full("/data/.local/native/runs/7/settings.json");
        let args = argv_launch("bhq-pilot-t12-r1-a1b2", settings, "Fix the export button.\n\nDone means: a CSV downloads.").unwrap();
        assert_eq!(
            strings(&args),
            [
                "--bg",
                "-n",
                "bhq-pilot-t12-r1-a1b2",
                "--settings",
                settings.to_str().unwrap(),
                // The session's worktree is named as the session is.
                "-w",
                "bhq-pilot-t12-r1-a1b2",
                "--",
                "Fix the export button.\n\nDone means: a CSV downloads.",
            ]
        );
        let args = argv_resume(SESSION, "A follow-up.").unwrap();
        assert_eq!(strings(&args), ["--bg", "--resume", SESSION, "--", "A follow-up."]);

        // Whatever the prompt looks like, it is one argument, the last, and
        // the one before it is the `--`.
        for prompt in ["--dangerously-skip-permissions", "-n other-name", "--", "--add-dir /etc please", "  leading blanks", "a\nb\n--settings x"] {
            for args in [argv_launch("bhq-a-t1-r1-0000", settings, prompt).unwrap(), argv_resume(SESSION, prompt).unwrap()] {
                let args = strings(&args);
                assert_eq!(args.last().map(String::as_str), Some(prompt));
                assert_eq!(args[args.len() - 2], "--");
                assert_eq!(args.iter().filter(|a| *a == "--").count(), if prompt == "--" { 2 } else { 1 }, "{args:?}");
            }
        }
    }

    /// #189. The check of whether the API answers: one prompt, no tools, no
    /// session written, the model named only when it is a plain id; and its
    /// reading keeps only the error's word.
    #[test]
    fn the_api_check_writes_no_session_and_reads_only_whether_it_was_answered() {
        let plain = ["-p", "--safe-mode", "--no-session-persistence", "--tools", "", "--system-prompt", "Answer with the single word ok.", "--output-format", "json"];
        assert_eq!(strings(&argv_probe(None).unwrap()), [&plain[..], &["--", "ok"]].concat());
        assert_eq!(strings(&argv_probe(Some("claude-opus-5-5[1m]")).unwrap()), [&plain[..], &["--model", "claude-opus-5-5[1m]", "--", "ok"]].concat());
        for model in ["", "-p", "opus; rm", "a b", &"m".repeat(101)] {
            assert!(argv_probe(Some(model)).is_err(), "{model:?}");
        }
        let reply = |ran: Ran, stdout: &str| CliReply { ran, stdout: stdout.into(), stderr: String::new() };
        let done = Ran::Finished { code: Some(0) };
        assert_eq!(read_probe(&reply(done.clone(), r#"{"type":"result","subtype":"success","is_error":false,"result":"ok"}"#)), Probe::Answers);
        let failed = read_probe(&reply(Ran::Finished { code: Some(1) }, r#"{"type":"result","subtype":"error_during_execution","is_error":true,"api_error_status":529,"result":"Overloaded"}"#));
        assert_eq!((failed.clone(), failed.words()), (Probe::Fails("529".into()), "fails: 529".to_string()));
        assert_eq!(read_probe(&reply(Ran::Finished { code: Some(1) }, r#"{"is_error":true,"subtype":"error_during_execution"}"#)), Probe::Fails("error_during_execution".into()));
        assert_eq!(read_probe(&reply(Ran::Finished { code: Some(1) }, r#"{"is_error":true,"subtype":"no word here!"}"#)), Probe::Fails("error".into()));
        assert_eq!(read_probe(&reply(Ran::TimedOut, "")), Probe::Fails("no answer in time".into()));
        assert!(matches!(read_probe(&reply(Ran::NotStarted, "")), Probe::NotKnown(_)));
        assert!(matches!(read_probe(&reply(done.clone(), "not json")), Probe::NotKnown(_)));
        assert!(matches!(read_probe(&reply(Ran::Finished { code: Some(2) }, "")), Probe::NotKnown(_)));
        // No error said, but no clean exit either: not taken as an answer.
        assert!(matches!(read_probe(&reply(Ran::Finished { code: Some(1) }, r#"{"is_error":false}"#)), Probe::NotKnown(_)));
        assert!(matches!(read_probe(&reply(done, r#"{"result":"ok"}"#)), Probe::NotKnown(_)));
    }

    #[test]
    fn the_other_commands_are_the_ones_a_person_would_type() {
        assert_eq!(strings(&argv_agents()), ["agents", "--json", "--all"]);
        assert_eq!(strings(&argv_stop("2db186c2").unwrap()), ["stop", "2db186c2"]);
        assert_eq!(strings(&argv_remove("2db186c2", None).unwrap()), ["rm", "2db186c2"]);
        let token = "1f39baa78ad5c148c48a6ce2db3f0dc444f21b31@8ec36f9933e31900b5f93eface72af21";
        assert_eq!(
            strings(&argv_remove("2db186c2", Some(token)).unwrap()),
            ["rm", "2db186c2", "--discard-unpushed", token]
        );
    }

    #[test]
    fn an_argument_that_could_be_read_as_something_else_is_refused_here() {
        let settings = Path::new("/abs/settings.json");
        // A name is ours: lower-case letters, digits and dashes, not starting with a dash.
        for name in ["", "-n", "--bg", "has space", "UPPER", "semi;colon", "new\nline", "a/b"] {
            assert!(argv_launch(name, settings, "p").is_err(), "name {name:?}");
        }
        // A prompt that is empty starts a session with nothing to do.
        for prompt in ["", "   ", "\n"] {
            assert!(argv_launch("bhq-a-t1-r1-0000", settings, prompt).is_err(), "prompt {prompt:?}");
            assert!(argv_resume(SESSION, prompt).is_err(), "prompt {prompt:?}");
        }
        assert!(argv_launch("bhq-a-t1-r1-0000", settings, "a\0b").is_err(), "a NUL in the prompt");
        assert!(argv_launch("bhq-a-t1-r1-0000", settings, &"x".repeat(200_001)).is_err(), "a prompt over the cap");
        assert!(argv_launch("bhq-a-t1-r1-0000", Path::new("relative/settings.json"), "p").is_err(), "a relative settings path");
        // Ids are exactly the shapes Claude Code prints.
        for id in ["", "2db186c2", "--resume", "2db186c2-7d3d-43d9-9ecd-d75125f2732", "2DB186C2-7D3D-43D9-9ECD-D75125F27323", "2db186c2-7d3d-43d9-9ecd-d75125f27323 x"] {
            assert!(argv_resume(id, "p").is_err(), "session id {id:?}");
        }
        for short in ["", "2db186c", "2db186c2x", "--any", "2DB186C2", "pivot-bg"] {
            assert!(argv_stop(short).is_err(), "short id {short:?}");
            assert!(argv_remove(short, None).is_err(), "short id {short:?}");
        }
        for token in ["", "--force-remove-worktree", "1f39baa@8ec36f99", "1f39baa78ad5c148c48a6ce2db3f0dc444f21b31", "1f39baa78ad5c148c48a6ce2db3f0dc444f21b31@8ec36f9933e31900b5f93eface72af21 x"] {
            assert!(argv_remove("2db186c2", Some(token)).is_err(), "discard token {token:?}");
        }
    }

    #[test]
    fn the_recorded_replies_are_recognised() {
        // A start (evidence §4, B1), the first one of the day.
        let started = finished(0, &format!("backgrounded · 2db186c2 · pivot-bg-1\n{HELP}"), "Starting background service…\n");
        assert_eq!(
            read_reply(&started),
            Reply::Backgrounded { short: "2db186c2".into(), name: Some("pivot-bg-1".into()), waiting_for_prompt: false }
        );

        // A wake of a session with no process (§4 B5b, §22).
        let woke = finished(
            0,
            &format!("note: woke session 2db186c2 with its saved options (-n, --settings, --model).\nbackgrounded · 2db186c2 · pivot-bg-1\n{HELP}"),
            "",
        );
        assert_eq!(read_reply(&woke), Reply::Woke { short: "2db186c2".into(), saved_options: "-n, --settings, --model".into() });

        // A "wake" of a session that was still alive: a copy (§4 B5, §21).
        let copy = finished(
            0,
            &format!("backgrounded · c93875f1\n{}note: session 2db186c2 is already running in the background, so this started a copy as c93875f1. `claude attach 2db186c2` opens the original.\n", HELP.replace("2db186c2", "c93875f1")),
            "",
        );
        assert_eq!(read_reply(&copy), Reply::Copy { of: "2db186c2".into(), new: "c93875f1".into() });

        // A folder Claude Code has not been told to trust (§4, and again on 2026-11-10 13:24Z).
        let untrusted = finished(1, "", "Workspace not trusted. Run `claude` in /private/tmp/pivot-probe/repo once and accept the trust prompt, then retry.\n");
        assert_eq!(read_reply(&untrusted), Reply::NotTrusted { dir: "/private/tmp/pivot-probe/repo".into() });

        // A start whose prompt was swallowed by an option (§28).
        let idle = finished(
            0,
            "backgrounded · 8752e199 · pivot-bg-sid (idle — send a prompt to start)\nwarning: --bg manages the session id; ignoring --session-id (use --resume <id> to continue an existing session)\n",
            "",
        );
        assert_eq!(
            read_reply(&idle),
            Reply::Backgrounded { short: "8752e199".into(), name: Some("pivot-bg-sid".into()), waiting_for_prompt: true }
        );
    }

    #[test]
    fn the_notes_are_found_on_either_stream_and_in_any_order() {
        let woke = finished(0, "backgrounded · 2db186c2 · pivot-bg-1\n", "note: woke session 2db186c2 with its saved options (-n, --model).\n");
        assert_eq!(read_reply(&woke), Reply::Woke { short: "2db186c2".into(), saved_options: "-n, --model".into() });
        let copy = finished(0, "", "note: session 43f7d4f6 is already running in the background, so this started a copy as 2bdbf7dd. `claude attach 43f7d4f6` opens the original.\n");
        assert_eq!(read_reply(&copy), Reply::Copy { of: "43f7d4f6".into(), new: "2bdbf7dd".into() });
        // A copy is a copy even when the text also says "backgrounded".
        let both = finished(0, "backgrounded · 2bdbf7dd\n", "note: session 43f7d4f6 is already running in the background, so this started a copy as 2bdbf7dd.\n");
        assert_eq!(read_reply(&both), Reply::Copy { of: "43f7d4f6".into(), new: "2bdbf7dd".into() });
    }

    /// `claude rm` as recorded on 2.1.322 when it keeps a session: with
    /// unpushed commits, and with uncommitted changes.
    const KEPT_UNPUSHED: &str = "kept 2db186c2 — its worktree is still at “/private/tmp/pivot-probe/repo/.claude/worktrees/bg-one-notes”\n  4 unpushed commits on “worktree-bg-one-notes”: 1f39baa “Append driver follow-up line to notes.txt” and 3 more. They exist on no remote, so deleting the worktree would lose them.\n  push them and run 'claude rm 2db186c2' again, or discard the worktree and its commits: claude rm 2db186c2 --discard-unpushed 1f39baa78ad5c148c48a6ce2db3f0dc444f21b31@8ec36f9933e31900b5f93eface72af21\n";
    const KEPT_UNCOMMITTED: &str = "kept 56898fcb — its worktree is still at “/private/tmp/pivot-probe/repo/.claude/worktrees/kept-local”\n  The worktree has uncommitted changes. Deleting it would lose them.\n  commit or stash them and run 'claude rm 56898fcb' again, or delete the session from 'claude agents' (ctrl+x twice) to discard them\n";

    /// `claude daemon status`, word for word as 2.1.331 printed it on
    /// 2026-11-24: with the service running (stdout, status 0), and in a
    /// config folder whose service had never run (stderr, status 1).
    const SERVICE_RUNS: &str = "pid:     11979\nversion: 2.1.331\nuptime:  51129s\norigin:  transient — started on-demand by `claude` (pid 11973) in /x/checkouts/throwaway\n\
config:  /Users/x/.claude/daemon.json\nlog:     /Users/x/.claude/daemon.log\n\nbg sessions:\n  sock dir:     /tmp/cc-daemon-501/7caec286\n  control.sock: reachable\n\
  bg workers:   3 running (control.sock), 3 in roster.json\n  roster.json:  updated 304s ago\n  daemon.log:   49.7KB at /Users/x/.claude/daemon.log\n";
    const SERVICE_DOWN: &str = "not running\n\nbg sessions:\n  sock dir:     /tmp/cc-daemon-501/04dc0471\n  control.sock: unreachable (connect ENOENT /tmp/cc-daemon-501/04dc0471/control.sock)\n\
  bg workers:   0 in roster.json (control unreachable)\n  roster.json:  absent\n  daemon.log:   absent\n";

    /// The same, as 2.1.340 printed it on 2026-12-09: on stdout, status 1.
    const SERVICE_DOWN_ON_STDOUT: &str = "not running\n\nbg sessions:\n  sock dir:     /tmp/cc-daemon-501/58a358e4\n  control.sock: unreachable (connect ENOENT /tmp/cc-daemon-501/58a358e4/control.sock)\n\
  bg workers:   0 in roster.json (control unreachable)\n  roster.json:  updated 9426s ago\n  daemon.log:   29.4KB at /Users/x/.claude/daemon.log\n";

    /// The service is said to be down with no worker only by the recorded
    /// words, on one stream alone, with the recorded status: a wake is
    /// made on that word. Everything else is not known.
    #[test]
    fn the_service_is_down_with_no_workers_only_as_it_was_recorded() {
        assert_eq!(read_service(&finished(0, SERVICE_RUNS, "")), Service::Running);
        assert_eq!(read_service(&finished(1, "", SERVICE_DOWN)), Service::DownWithNoWorkers);
        assert_eq!(read_service(&finished(1, "", "not running\n\nbg sessions:\n  bg workers:   0 in roster.json\n")), Service::DownWithNoWorkers);
        assert_eq!(read_service(&finished(1, SERVICE_DOWN_ON_STDOUT, "")), Service::DownWithNoWorkers);
        for (reply, what) in [
            (finished(1, &SERVICE_DOWN_ON_STDOUT.replace("0 in roster.json", "2 in roster.json"), ""), "workers left in the roster, on stdout"),
            (finished(1, "", &SERVICE_DOWN.replace("0 in roster.json", "2 in roster.json")), "workers left in the roster"),
            (finished(1, "", &SERVICE_DOWN.replace("0 in roster.json", "10 in roster.json")), "ten workers, which opens with a nought nowhere"),
            (finished(1, "", &SERVICE_DOWN.replace("bg workers:   0 in roster.json (control unreachable)\n", "")), "no count of workers"),
            (finished(1, "", &SERVICE_DOWN.replace("not running", "not responding")), "other first words"),
            (finished(1, "", &format!("warning: something\n{SERVICE_DOWN}")), "another first line"),
            (finished(0, "", SERVICE_DOWN), "the words with another status"),
            (finished(1, SERVICE_DOWN_ON_STDOUT, "warning: something"), "words on both streams"),
            (finished(1, "pid: 4", SERVICE_DOWN), "both at once"),
            (finished(2, "", SERVICE_DOWN), "another status"),
            (finished(0, &SERVICE_RUNS.replace("pid:     11979", "pid:     none"), ""), "no process id"),
            (finished(0, "", ""), "nothing said"),
            (finished(1, "", ""), "nothing said, with an error"),
            (CliReply { ran: Ran::TimedOut, stdout: String::new(), stderr: SERVICE_DOWN.into() }, "killed at its time limit"),
            (CliReply { ran: Ran::Finished { code: None }, stdout: String::new(), stderr: SERVICE_DOWN.into() }, "its end not seen"),
            (CliReply::not_started("`claude` was not found"), "never run"),
        ] {
            assert_eq!(read_service(&reply), Service::NotKnown, "{what}");
        }
        assert!(SERVICE_DOWN.contains("bg workers:   0 in roster.json (control unreachable)\n") && SERVICE_RUNS.contains("3 in roster.json"), "the recorded words are not what the cases above change");
        assert_eq!(argv_service(), ["daemon", "status"].map(OsString::from));
    }

    #[test]
    fn a_stop_or_a_removal_is_done_refused_never_run_or_not_known() {
        let stopped = finished(0, "stopped 2db186c2\n  worktree retained at /x\n  run 'claude rm 2db186c2' to remove worktree and job state\n", "");
        let removed = finished(0, "removed 2db186c2\n", "");
        assert_eq!((read_stop(&stopped), read_removal(&removed, "2db186c2")), (Told::Done, Told::Done));
        // The two refusals on record: Claude Code says it kept the session. On either stream, and
        // whatever the exit code: a reply that says "kept" is never a removal.
        for (kept, short) in [(KEPT_UNPUSHED, "2db186c2"), (KEPT_UNCOMMITTED, "56898fcb")] {
            for code in [1, 0] {
                assert_eq!(read_removal(&finished(code, kept, ""), short), Told::Refused, "{short} exit {code}");
                assert_eq!(read_removal(&finished(code, "", kept), short), Told::Refused, "{short} exit {code}");
            }
            // It kept another session than the one asked about: that is no answer about this one.
            assert_eq!(read_removal(&finished(1, kept, ""), "0badc0de"), Told::Unknown);
        }
        // An error that merely quotes the command or its flag is no refusal: what was handed on is not known.
        let quoting = finished(1, "", "error: could not reach the service while running: claude rm 2db186c2 --discard-unpushed abc@def\n");
        assert_eq!(read_removal(&quoting, "2db186c2"), Told::Unknown);
        let error = finished(1, "", "error: the service could not be reached\n");
        assert_eq!((read_stop(&error), read_removal(&error, "2db186c2")), (Told::Unknown, Told::Unknown));
        // "kept" somewhere in a line, or before something that is not this short id, is not the refusal.
        assert_eq!(read_removal(&finished(1, "", "error: nothing was kept 2db186c2\n"), "2db186c2"), Told::Unknown);
        assert_eq!(read_removal(&finished(1, "", "kept 2db186c2f — its worktree is still at /x\n"), "2db186c2"), Told::Unknown);
        // A stop has no refusal on record.
        assert_eq!(read_stop(&finished(1, "", KEPT_UNPUSHED)), Told::Unknown);
        // Killed at its time limit, ended by a signal, or its end not seen: not known.
        for ran in [Ran::TimedOut, Ran::Finished { code: None }] {
            let reply = CliReply { ran, stdout: "removed 2db186c2\n".into(), stderr: String::new() };
            assert_eq!((read_stop(&reply), read_removal(&reply, "2db186c2")), (Told::Unknown, Told::Unknown), "{reply:?}");
        }
        let never = CliReply::not_started("`claude` was not found");
        assert_eq!((read_stop(&never), read_removal(&never, "2db186c2")), (Told::NotRun, Told::NotRun));
    }

    #[test]
    fn anything_else_is_unknown_and_never_guessed() {
        let others = [
            finished(0, "stopped 2db186c2\n  worktree retained at /x\n  run 'claude rm 2db186c2' to remove worktree and job state\n", ""),
            finished(0, "removed 2db186c2\n", ""),
            finished(1, "", "error: unknown option '--bg'\n"),
            finished(0, "", ""),
            // A changed separator, a short id that is not one, a name with nothing before it.
            finished(0, "backgrounded - 2db186c2 - pivot-bg-1\n", ""),
            finished(0, "backgrounded · not-an-id · pivot-bg-1\n", ""),
            finished(0, "backgrounded ·  · pivot-bg-1\n", ""),
            finished(0, "note: woke session everything with its saved options (-n).\n", ""),
            finished(0, "note: session 2db186c2 is already running in the background, so this started a copy as somewhere.\n", ""),
            // The text is there but the command did not end by itself.
            CliReply { ran: Ran::TimedOut, stdout: "backgrounded · 2db186c2 · pivot-bg-1\n".into(), stderr: String::new() },
            CliReply { ran: Ran::NotStarted, stdout: String::new(), stderr: "no such program".into() },
            CliReply { ran: Ran::Finished { code: None }, stdout: "backgrounded · 2db186c2 · pivot-bg-1\n".into(), stderr: String::new() },
        ];
        for reply in others {
            assert_eq!(read_reply(&reply), Reply::Other, "{reply:?}");
        }
        // A start that printed its line and then exited with an error is not
        // a start to rely on either.
        assert_eq!(read_reply(&finished(1, "backgrounded · 2db186c2 · pivot-bg-1\n", "")), Reply::Other);
    }

    #[test]
    fn a_command_gets_a_short_list_of_the_apps_variables_and_nothing_else() {
        let app: Vec<(OsString, OsString)> = [
            ("HOME", "/Users/someone"),
            ("USER", "someone"),
            ("LOGNAME", "someone"),
            ("SHELL", "/bin/zsh"),
            ("PATH", "/usr/local/bin:/usr/bin"),
            ("SSH_AUTH_SOCK", "/private/tmp/agent.sock"),
            ("TMPDIR", "/var/folders/xx/T/"),
            // What bot-hq sets for its own participants, and what a parent
            // Claude Code leaves in a shell.
            ("BOT_HQ_SESSION_ID", "s-12345678"),
            ("BOT_HQ_AGENT", "hands"),
            ("CLAUDE_CONFIG_DIR", "/Users/someone/.claude-acct-2"),
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_ENTRYPOINT", "sdk"),
            ("CLAUDE_CODE_EFFORT_LEVEL", "max"),
            ("ANTHROPIC_MODEL", "some-model"),
            ("ANTHROPIC_BASE_URL", "http://127.0.0.1:1"),
            ("ANTHROPIC_AUTH_TOKEN", "secret"),
            ("AI_AGENT", "1"),
            ("CODEX_HOME", "/Users/someone/.codex-bot-hq"),
            ("RUST_LOG", "debug"),
            ("NVM_DIR", "/Users/someone/.nvm"),
        ]
        .into_iter()
        .map(|(k, v)| (OsString::from(k), OsString::from(v)))
        .collect();

        let env = task_env(app);
        let names: Vec<String> = env.iter().map(|(k, _)| k.to_string_lossy().into_owned()).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(sorted, ["HOME", "LANG", "LOGNAME", "PATH", "SHELL", "SSH_AUTH_SOCK", "TERM", "TMPDIR", "USER"]);
        for (name, _) in &env {
            assert!(KEPT_VARIABLES.contains(&name.to_string_lossy().as_ref()), "{name:?} is not on the list");
        }
        // The two a terminal program expects are given when the app has none.
        let value = |name: &str| env.iter().find(|(k, _)| k == name).map(|(_, v)| v.to_string_lossy().into_owned());
        assert_eq!(value("TERM").as_deref(), Some("xterm-256color"));
        assert_eq!(value("LANG").as_deref(), Some("en_US.UTF-8"));
        assert_eq!(value("PATH").as_deref(), Some("/usr/local/bin:/usr/bin"));
        // And the app's own are kept when it has them.
        let env = task_env([(OsString::from("TERM"), OsString::from("xterm-ghostty")), (OsString::from("LANG"), OsString::from("en_GB.UTF-8"))]);
        assert_eq!(env.len(), 2);
        assert!(env.contains(&(OsString::from("TERM"), OsString::from("xterm-ghostty"))));
    }

    /// A stand-in for `claude`: a shell script, so these run on Unix only.
    #[cfg(unix)]
    mod with_a_stand_in {
        use super::*;
        use std::os::unix::fs::PermissionsExt;
        use std::time::Instant;

        struct StandIn {
            dir: tempfile::TempDir,
            claude: RealClaude,
        }

        impl StandIn {
            /// `script` is the body of a `/bin/sh` program run in place of `claude`.
            fn new(script: &str, limit: Duration) -> Self {
                let dir = tempfile::tempdir().unwrap();
                let program = dir.path().join("claude");
                let body = format!("#!/bin/sh\n[ \"$1\" = warm-up ] && exit 0\nHERE='{}'\n{script}\n", dir.path().display());
                std::fs::write(&program, body).unwrap();
                std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
                // macOS takes about 200 ms, and far longer under load, to
                // start a program file it has not seen before (measured). Paid
                // here once, so a test's time limit measures the command.
                //
                // On Linux a child another test forked while the file was
                // being written holds a copy of its write descriptor until it
                // execs, and the file cannot be run meanwhile (`ExecutableFileBusy`).
                // Once one start succeeds no such copy is left, so only this
                // first start waits for it.
                let mut tries = 0;
                let warmed = loop {
                    match std::process::Command::new(&program).arg("warm-up").status() {
                        Err(busy) if busy.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 100 => {
                            tries += 1;
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        started => break started.unwrap(),
                    }
                };
                assert!(warmed.success());
                let app_env = [
                    ("HOME", dir.path().to_str().unwrap()),
                    ("PATH", "/usr/bin:/bin"),
                    ("BOT_HQ_SESSION_ID", "s-12345678"),
                    ("CLAUDE_CONFIG_DIR", "/elsewhere"),
                    ("ANTHROPIC_MODEL", "some-model"),
                ]
                .into_iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v)));
                let limits = Limits { start: limit, agents: limit, stop: limit, remove: limit };
                let claude = RealClaude::with(&program, app_env, dir.path().join("neutral"), limits);
                std::fs::create_dir_all(dir.path().join("neutral")).unwrap();
                Self { dir, claude }
            }

            fn file(&self, name: &str) -> String {
                std::fs::read_to_string(self.dir.path().join(name)).unwrap_or_default()
            }

            fn pid(&self, name: &str) -> String {
                self.file(name).trim().to_string()
            }
        }

        fn alive(pid: &str) -> bool {
            !pid.is_empty()
                && std::process::Command::new("kill").args(["-0", pid]).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success())
        }

        fn stop(pid: &str) {
            let _ = std::process::Command::new("kill").args(["-9", pid]).stderr(std::process::Stdio::null()).status();
        }

        #[tokio::test]
        async fn the_program_gets_the_arguments_the_folder_and_only_the_kept_variables() {
            let s = StandIn::new(
                r#"printf '%s\n' "$@" > "$HERE/args"; pwd > "$HERE/cwd"; env | cut -d= -f1 | sort > "$HERE/env"
echo "backgrounded · 2db186c2 · bhq-pilot-t1-r1-a1b2"; echo "Starting background service…" >&2"#,
                Duration::from_secs(20),
            );
            let cwd = s.dir.path().join("checkout");
            std::fs::create_dir_all(&cwd).unwrap();
            let settings = s.dir.path().join("settings.json");

            let reply = s.claude.launch(&cwd, "bhq-pilot-t1-r1-a1b2", &settings, "Do the task.\nSecond line.", None).await;
            assert!(reply.succeeded(), "{reply:?}");
            assert_eq!(reply.stderr, "Starting background service…\n");
            assert_eq!(
                read_reply(&reply),
                Reply::Backgrounded { short: "2db186c2".into(), name: Some("bhq-pilot-t1-r1-a1b2".into()), waiting_for_prompt: false }
            );
            assert_eq!(
                s.file("args"),
                format!("--bg\n-n\nbhq-pilot-t1-r1-a1b2\n--settings\n{}\n-w\nbhq-pilot-t1-r1-a1b2\n--\nDo the task.\nSecond line.\n", settings.display())
            );
            assert_eq!(std::fs::canonicalize(s.file("cwd").trim()).unwrap(), std::fs::canonicalize(&cwd).unwrap());
            let env: Vec<String> = s.file("env").lines().map(str::to_string).collect();
            for name in &env {
                // `sh` adds a few of its own (PWD, SHLVL, _, OLDPWD); nothing else may be there.
                assert!(KEPT_VARIABLES.contains(&name.as_str()) || ["PWD", "SHLVL", "_", "OLDPWD"].contains(&name.as_str()), "{name} reached the program");
            }
            assert!(env.iter().any(|n| n == "HOME") && env.iter().any(|n| n == "PATH"));

            // The commands of no project run in the neutral folder.
            let reply = s.claude.agents(None).await;
            assert!(reply.succeeded());
            assert_eq!(s.file("args"), "agents\n--json\n--all\n");
            assert_eq!(
                std::fs::canonicalize(s.file("cwd").trim()).unwrap(),
                std::fs::canonicalize(s.dir.path().join("neutral")).unwrap()
            );
        }

        /// A command for a run on an account's folder is given the folder's
        /// variable, with the run's value; one for a run on the default folder
        /// is given none, whatever the app's own environment holds.
        #[tokio::test]
        async fn a_command_runs_under_the_runs_folder_and_under_no_other() {
            let s = StandIn::new(r#"env | sort > "$HERE/env.$1""#, Duration::from_secs(20));
            let variable = |name: &str| -> Vec<String> {
                s.file(name).lines().filter(|line| line.starts_with(&format!("{ACCOUNT_VARIABLE}="))).map(str::to_string).collect()
            };
            assert!(s.claude.agents(Some("/accounts/second")).await.succeeded());
            assert_eq!(variable("env.agents"), [format!("{ACCOUNT_VARIABLE}=/accounts/second")]);
            // The app's own value (`/elsewhere`, set by the stand-in) is dropped with the rest of its environment.
            assert!(s.claude.agents(None).await.succeeded());
            assert_eq!(variable("env.agents"), [] as [String; 0]);
            assert!(s.claude.stop("2db186c2", Some("/accounts/second")).await.succeeded());
            assert_eq!(variable("env.stop"), [format!("{ACCOUNT_VARIABLE}=/accounts/second")]);
            assert!(s.claude.service(None).await.succeeded());
            assert_eq!(variable("env.daemon"), [] as [String; 0]);
            assert!(s.claude.remove("2db186c2", None, Some("/accounts/third")).await.succeeded());
            assert_eq!(variable("env.rm"), [format!("{ACCOUNT_VARIABLE}=/accounts/third")]);
            assert!(s.claude.resume(s.dir.path(), SESSION, "Go on.", Some("/accounts/second")).await.succeeded());
            assert_eq!(variable("env.--bg"), [format!("{ACCOUNT_VARIABLE}=/accounts/second")]);
            assert!(s.claude.launch(s.dir.path(), "bhq-a-t1-r1-0000", &s.dir.path().join("s.json"), "p", None).await.succeeded());
            assert_eq!(variable("env.--bg"), [] as [String; 0]);
        }

        #[tokio::test]
        async fn an_argument_refused_here_starts_nothing() {
            let s = StandIn::new(r#"echo ran > "$HERE/ran""#, Duration::from_secs(20));
            let reply = s.claude.stop("--any", None).await;
            assert_eq!(reply.ran, Ran::NotStarted);
            assert!(!reply.stderr.is_empty());
            let reply = s.claude.launch(s.dir.path(), "bhq-a-t1-r1-0000", &s.dir.path().join("s.json"), "  ", None).await;
            assert_eq!(reply.ran, Ran::NotStarted);
            assert_eq!(s.file("ran"), "", "the program was run");
        }

        #[tokio::test]
        async fn a_missing_program_is_reported_not_guessed() {
            let dir = tempfile::tempdir().unwrap();
            let claude = RealClaude::with(dir.path().join("no-such-claude"), [], dir.path().to_path_buf(), Limits::default());
            let reply = claude.agents(None).await;
            assert_eq!(reply.ran, Ran::NotStarted);
            assert!(reply.stderr.contains("no-such-claude"), "{reply:?}");
            assert_eq!(read_reply(&reply), Reply::Other);
        }

        /// The stand-in starts something that outlives it, as `claude --bg`
        /// starts the background service: in its group, holding its output.
        #[tokio::test]
        async fn what_the_command_leaves_running_neither_holds_the_call_nor_is_touched() {
            let s = StandIn::new(
                r#"sleep 300 &
echo $! > "$HERE/service"
echo "backgrounded · 2db186c2 · bhq-pilot-t1-r1-a1b2""#,
                Duration::from_secs(20),
            );
            let began = Instant::now();
            let reply = s.claude.resume(s.dir.path(), SESSION, "A follow-up.", None).await;
            let service = s.pid("service");
            assert!(began.elapsed() < Duration::from_secs(10), "the call waited for what the command left running");
            assert!(reply.succeeded(), "{reply:?}");
            assert!(reply.stdout.starts_with("backgrounded"), "{reply:?}");
            assert!(alive(&service), "what the command left running was stopped");
            stop(&service);
        }

        /// Advisory 25861689: what the command leaves running may go on
        /// writing to the command's output while the reply is read.
        #[tokio::test]
        async fn what_stays_running_cannot_write_over_the_reply() {
            for round in 0..12 {
                let s = StandIn::new(
                    r#"echo "backgrounded · 2db186c2 · bhq-pilot-t1-r1-a1b2"
echo "Starting background service…" >&2
( while :; do echo "service noise"; echo "service noise" >&2; done ) &
echo $! > "$HERE/service""#,
                    Duration::from_secs(20),
                );
                let reply = s.claude.resume(s.dir.path(), SESSION, "A follow-up.", None).await;
                let service = s.pid("service");
                // Read a little later than the command's end, as a slower machine would.
                assert!(alive(&service), "round {round}: the writer is gone");
                stop(&service);

                assert!(reply.succeeded(), "round {round}: {:?}", reply.ran);
                for (stream, first) in [(&reply.stdout, "backgrounded · 2db186c2 · bhq-pilot-t1-r1-a1b2"), (&reply.stderr, "Starting background service…")] {
                    let mut lines: Vec<&str> = stream.lines().collect();
                    assert_eq!(lines.first().copied(), Some(first), "round {round}: the command's own line was written over");
                    // The last line may have been caught half written.
                    let last = lines.pop().unwrap();
                    assert!(lines.len() <= 1 || "service noise".starts_with(last), "round {round}: {last:?}");
                    assert!(lines.iter().skip(1).all(|line| *line == "service noise"), "round {round}: lines ran into each other");
                }
                assert_eq!(
                    read_reply(&reply),
                    Reply::Backgrounded { short: "2db186c2".into(), name: Some("bhq-pilot-t1-r1-a1b2".into()), waiting_for_prompt: false }
                );
            }
        }

        #[tokio::test]
        async fn a_command_past_its_limit_is_killed_alone() {
            let s = StandIn::new(
                r#"sleep 300 &
echo $! > "$HERE/service"
echo $$ > "$HERE/self"
echo "backgrounded · 2db186c2 · half-done"
exec sleep 300"#,
                Duration::from_millis(1500),
            );
            let began = Instant::now();
            let reply = s.claude.launch(s.dir.path(), "bhq-a-t1-r1-0000", &s.dir.path().join("s.json"), "p", None).await;
            let (own, service) = (s.pid("self"), s.pid("service"));
            assert_eq!(reply.ran, Ran::TimedOut, "{reply:?}");
            assert!(began.elapsed() < Duration::from_secs(10));
            // What it printed before is kept as evidence, and read as unknown.
            assert!(reply.stdout.starts_with("backgrounded"), "{reply:?}");
            assert_eq!(read_reply(&reply), Reply::Other);
            assert!(!alive(&own), "the command is still running");
            assert!(alive(&service), "killing the command took what it had started with it");
            stop(&service);
        }

        #[tokio::test]
        async fn the_command_is_not_in_the_apps_process_group() {
            let s = StandIn::new(r#"ps -o pgid= -p $$ | tr -d ' ' > "$HERE/group""#, Duration::from_secs(20));
            assert!(s.claude.agents(None).await.succeeded());
            let ours = std::process::Command::new("ps").args(["-o", "pgid=", "-p", &std::process::id().to_string()]).output().unwrap();
            let ours = String::from_utf8_lossy(&ours.stdout).trim().to_string();
            let theirs = s.pid("group");
            assert!(!theirs.is_empty() && !ours.is_empty());
            assert_ne!(theirs, ours, "the command shares the app's process group");
        }

        /// Whether the process `pid` is gone (or only waits to be reaped).
        fn gone(pid: &str) -> bool {
            let shown = std::process::Command::new("ps").args(["-o", "stat=", "-p", pid]).output().unwrap();
            let stat = String::from_utf8_lossy(&shown.stdout).trim().to_string();
            stat.is_empty() || stat.starts_with('Z')
        }

        /// #197: at the app's closing word, a command that only reads is
        /// ended at once (its own process, nothing else), one asked after
        /// it is not begun, and one that hands something on to Claude
        /// Code's service runs to its end. A read whose caller goes away
        /// takes its process with it.
        #[tokio::test]
        async fn a_read_is_ended_when_the_app_closes_and_a_stop_runs_to_its_end() {
            let script = r#"case "$1" in
  stop) sleep 1; echo "stopped $2"; exit 0;;
  *) echo $$ > "$HERE/pid"; exec sleep 30;;
esac"#;
            let StandIn { dir, claude } = StandIn::new(script, Duration::from_secs(60));
            let (word, wanted) = crate::native::handle::Wanted::to_be_told();
            let claude = std::sync::Arc::new(claude.closing_on(wanted));
            let pid_file = dir.path().join("pid");
            let pid = || async {
                let limit = Instant::now() + Duration::from_secs(5);
                loop {
                    if let Some(pid) = std::fs::read_to_string(&pid_file).ok().filter(|pid| pid.ends_with('\n')) {
                        return pid.trim().to_string();
                    }
                    assert!(Instant::now() < limit, "the stand-in never began");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };

            // A read whose caller goes away: its process goes with it.
            assert!(tokio::time::timeout(Duration::from_millis(500), claude.agents(None)).await.is_err());
            let dropped = pid().await;
            let limit = Instant::now() + Duration::from_secs(5);
            while !gone(&dropped) {
                assert!(Instant::now() < limit, "the read's process outlived its caller");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            std::fs::remove_file(&pid_file).unwrap();

            // A read under way, and a stop under way, when the app closes.
            let reading = tokio::spawn({
                let claude = std::sync::Arc::clone(&claude);
                async move { claude.agents(None).await }
            });
            let read_pid = pid().await;
            let stopping = tokio::spawn({
                let claude = std::sync::Arc::clone(&claude);
                async move { claude.stop("2db186c2", None).await }
            });
            tokio::time::sleep(Duration::from_millis(100)).await;
            let began = Instant::now();
            word.send_replace(true);
            let read = reading.await.unwrap();
            assert!(began.elapsed() < Duration::from_secs(2), "the read took {:?} to end", began.elapsed());
            assert_eq!(read.ran, Ran::TimedOut);
            assert!(read.stderr.starts_with(ENDED_AT_CLOSE), "{read:?}");
            assert!(gone(&read_pid), "the read's process outlived the app's closing");
            let stopped = stopping.await.unwrap();
            assert!(stopped.succeeded() && stopped.stdout.contains("stopped 2db186c2"), "a stop under way was ended at the closing: {stopped:?}");

            // Asked after the word: not begun.
            std::fs::remove_file(&pid_file).unwrap();
            let late = claude.service(None).await;
            assert_eq!(late.ran, Ran::NotStarted);
            assert!(late.stderr.starts_with(ENDED_AT_CLOSE), "{late:?}");
            assert!(!pid_file.exists(), "a read was begun after the app's closing");
        }
    }
}
