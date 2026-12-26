//! What the meeting's external reads share (slice 1b H): a bounded child
//! process, the meeting's end as a cancellation, a line window over long
//! text, and metadata-only logging.
//!
//! **Logs carry no arguments.** A search query, a URL, an issue's text are
//! meeting content; the general log gets the tool's name, how long it took,
//! how many bytes came back and an outcome category — never what was asked
//! or answered (EYES-2, the meeting's metadata-only boundary).

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::future::Future;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

/// A child's output, bounded.
pub struct Output {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    /// The start of stderr (at most 4 KiB), for a refusal's reason.
    pub stderr: String,
    /// stdout passed the cap; the child was stopped there.
    pub truncated: bool,
}

impl Output {
    /// The first non-empty line of stderr, at most 300 characters, redacted.
    pub fn reason(&self) -> String {
        let line = self.stderr.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("no reason given");
        let line: String = line.chars().take(300).collect();
        crate::policy::secret_scan::redact(&line).into_owned()
    }
}

/// What a bounded run must not leave behind, however it ends (EYES-2
/// adac948b): the child's process group — a grandchild that inherited a pipe
/// — and the task draining stderr. Dropped last: on a timeout, a cut-off
/// output or the caller's cancellation, the group is killed while the child
/// is still unreaped (its id cannot have been reused), and the drainer is
/// aborted.
struct Running {
    child: tokio::process::Child,
    /// The child's process group (Unix), until the child is seen to exit.
    group: Option<i32>,
    drainer: Option<tokio::task::JoinHandle<Vec<u8>>>,
}

impl Running {
    fn kill_group(&mut self) {
        #[cfg(unix)]
        if let Some(pgid) = self.group {
            // SAFETY: kill(2) of the group our own, not yet reaped, child leads.
            unsafe {
                libc::kill(-pgid, libc::SIGKILL);
            }
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.kill_group();
        if let Some(drainer) = self.drainer.take() {
            drainer.abort();
        }
    }
}

/// What [`run_bounded`] ends a command with that outlived its limit: a type,
/// so that a caller can tell a slow answer from a wrong one.
#[derive(Debug)]
pub struct TimedOut(pub Duration);

impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "it did not finish within {} seconds", self.0.as_secs())
    }
}

impl std::error::Error for TimedOut {}

/// Run `cmd` with no stdin, keeping at most `max_stdout` bytes of its stdout,
/// within `limit`. The child's whole process group is killed when it overruns
/// the cap (after the cap is read), when the limit passes, and when this
/// future is dropped.
pub async fn run_bounded(mut cmd: tokio::process::Command, max_stdout: usize, limit: Duration) -> Result<Output> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().context("the command could not be started")?;
    let mut stdout = child.stdout.take().context("no stdout")?;
    let mut stderr = child.stderr.take().context("no stderr")?;
    let group = if cfg!(unix) { child.id().map(|pid| pid as i32) } else { None };
    // stderr is drained to its end (a child blocked on a full pipe never
    // exits); only its start is kept.
    let drainer = tokio::spawn(async move {
        let mut kept = Vec::new();
        let mut buf = [0u8; 8192];
        while let Ok(n) = stderr.read(&mut buf).await {
            if n == 0 {
                break;
            }
            let room = 4096usize.saturating_sub(kept.len());
            kept.extend_from_slice(&buf[..n.min(room)]);
        }
        kept
    });
    let mut running = Running { child, group, drainer: Some(drainer) };
    let run = async {
        let mut out = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        let mut truncated = false;
        loop {
            let n = stdout.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            let room = max_stdout - out.len();
            if n > room {
                out.extend_from_slice(&buf[..room]);
                truncated = true;
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        drop(stdout);
        if truncated {
            running.kill_group();
            let _ = running.child.start_kill();
        }
        let status = running.child.wait().await?;
        // Reaped: its id may be reused, so its group is never signalled now.
        running.group = None;
        Ok::<_, anyhow::Error>((status, out, truncated))
    };
    let done = match tokio::time::timeout(limit, run).await {
        Ok(done) => done?,
        Err(_) => return Err(TimedOut(limit).into()),
    };
    let (status, stdout, truncated) = done;
    // A grandchild still holding stderr open cannot hold the answer: two
    // seconds, then the drainer is aborted with `running`.
    let kept = match running.drainer.as_mut() {
        Some(drainer) => tokio::time::timeout(Duration::from_secs(2), drainer).await.ok().and_then(Result::ok).unwrap_or_default(),
        None => Vec::new(),
    };
    let stderr = String::from_utf8_lossy(&kept).into_owned();
    Ok(Output { code: status.code(), stdout, stderr, truncated })
}

/// Run `fut` unless the meeting ends first (its process stopped): an
/// external read then stops at once — a child killed on drop, a search window
/// closed by its guard — and its answer can reach no later meeting.
pub async fn unless_ended<T>(ended: &watch::Sender<bool>, fut: impl Future<Output = Result<T>>) -> Result<T> {
    let mut rx = ended.subscribe();
    if *rx.borrow() {
        bail!("the meeting has ended");
    }
    tokio::select! {
        out = fut => out,
        _ = rx.wait_for(|ended| *ended) => bail!("the meeting ended before the read finished"),
    }
}

/// Log one external read as metadata only.
pub fn log_read(session_id: &str, tool: &str, started: Instant, bytes: usize, outcome: &'static str) {
    tracing::info!(target: "meeting", session_id, tool, ms = started.elapsed().as_millis() as u64, bytes, outcome,
        "external read");
}

/// The longest line a window returns.
const MAX_LINE_CHARS: usize = 1000;

/// A window of `text`'s lines: from `start` (1-based), at most `count` lines
/// and `budget` bytes. Each line is clipped at [`MAX_LINE_CHARS`]. Says how
/// many lines there are and whether more follow.
pub fn line_window(text: &str, start: usize, count: usize, budget: usize) -> Value {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut used = 0;
    let mut last = start.saturating_sub(1);
    for (i, line) in lines.iter().enumerate().skip(start.saturating_sub(1)).take(count) {
        let shown: String = if line.chars().count() > MAX_LINE_CHARS {
            format!("{}… [line cut]", line.chars().take(MAX_LINE_CHARS).collect::<String>())
        } else {
            (*line).to_string()
        };
        used += shown.len() + 16;
        if used > budget && !out.is_empty() {
            break;
        }
        out.push(json!({"line": i + 1, "text": shown}));
        last = i + 1;
    }
    json!({"total_lines": lines.len(), "lines": out, "more_lines_after": last < lines.len()})
}

/// The widest part [`wrap_long_lines`] makes: under [`line_window`]'s clip,
/// so prose wrapped by it is never cut.
pub const WRAP_CHARS: usize = 800;

/// Prose with every line longer than `width` characters split into parts of
/// at most `width` — at the last space inside the part when there is one —
/// so a paragraph that is one long line is readable to its end by
/// `start_line` (EYES-2 0a20cd81). Code and diffs are not wrapped: their line
/// numbers must stay the file's.
pub fn wrap_long_lines(text: &str, width: usize) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / width.max(1));
    for (i, line) in text.lines().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let mut rest = line;
        while rest.chars().count() > width {
            let cut = rest.char_indices().nth(width).map_or(rest.len(), |(b, _)| b);
            let at = rest[..cut].rfind(' ').filter(|&k| k > 0).unwrap_or(cut);
            out.push_str(rest[..at].trim_end());
            out.push('\n');
            rest = rest[at..].trim_start();
        }
        out.push_str(rest);
    }
    out
}

/// Clip a text field at `max` characters, saying so.
pub fn clip_chars(text: &str, max: usize) -> String {
    let redacted = crate::policy::secret_scan::redact(text);
    if redacted.chars().count() <= max {
        return redacted.into_owned();
    }
    format!("{}… [cut at {max} characters]", redacted.chars().take(max).collect::<String>())
}

/// A text redacted whole, and by what the lines show that parts of it were
/// taken from: `policy::secret_scan::redact_with`, here for the same reason as
/// [`redact_json`].
pub fn redact_with(text: &str, parts: &[(usize, &str, std::ops::Range<usize>)]) -> String {
    crate::policy::secret_scan::redact_with(text, parts)
}

/// A JSON value redacted by key at any depth and as text (#217 Part B):
/// `policy::secret_scan::redact_json`, here so that the native area, whose
/// border keeps the policy module out of reach, redacts a decoded value the
/// way `clip_chars` lets it redact a text. Borrowed when nothing was taken out.
pub fn redact_json(value: &Value) -> std::borrow::Cow<'_, Value> {
    crate::policy::secret_scan::redact_json(value)
}

/// The boundary (#217 C2a, `policy::boundary`) added to a Claude Code
/// settings object, here so that the native area, whose border keeps the
/// policy module out of reach, starts a task behind it: the private files as
/// `Read(…)` deny rules joined to the user's own, and — when bot-hq's data
/// folder is known, for the step's `--data-dir` — the `SessionStart` step
/// that unsets private variables before each Bash command, after the user's
/// own groups, and the Bash `PreToolUse` private-path check
/// (`policy::private_path`) after the user's own. A shape Claude Code does not
/// document is refused, never replaced: the caller does not start on a guess.
/// `sandboxed`: the run gets its prepared sandbox ([`add_sandbox`]), and its
/// step keeps the sandbox runtime's own proxy (#235). `checkout`: the
/// project's checkout the run is started in, a place key files are denied
/// under (#236).
pub fn add_boundary(settings: &mut serde_json::Map<String, Value>, exe: &std::path::Path, data_dir: Option<&std::path::Path>, sandboxed: bool, checkout: Option<&std::path::Path>) -> std::result::Result<(), String> {
    use crate::policy::boundary;
    let rules = boundary::read_deny_rules(data_dir, checkout);
    boundary::merge_into(settings, &rules, data_dir.map(|data| boundary::env_scrub_group(exe, data, sandboxed)))?;
    match data_dir {
        Some(data) => boundary::add_pre_tool_use(settings, boundary::private_path_group(exe, data)),
        None => Ok(()),
    }
}

/// A native Claude run's prepared sandbox settings (#217 C2b-4), for
/// [`add_sandbox`].
#[derive(Debug, Clone, PartialEq)]
pub struct NativeSandbox(crate::policy::sandbox_settings::SandboxSettings);

/// Where a native run's sandbox is prepared for.
#[derive(Debug, Clone, Copy)]
pub enum NativeSandboxAt<'a> {
    /// A start: Claude Code makes the run's worktree `name` from `base_commit`
    /// in the checkout after the settings are written.
    Start { name: &'a str, base_commit: &'a str },
    /// A wake: the run's own worktree, made at its start, where the session
    /// wakes; or why that place cannot be established (refused only when the
    /// policy turns the sandbox on).
    Wake { worktree: std::result::Result<&'a std::path::Path, &'a str> },
}

/// A native Claude run's sandbox, as its project's policy decides it: `None`
/// when the policy leaves it off; an Err, which refuses the start or the
/// wake, when the policy turns it on (or cannot be read to say it does not)
/// and the settings cannot be prepared. `policy_root` is the project's
/// registered Context Library folder (`None`: the default one); `local` the
/// user's `.claude/settings.local.json` the run's settings file carries,
/// attested like every other layer; `account_dir` the run's config folder.
pub fn native_sandbox(
    data_dir: &std::path::Path,
    project: &str,
    policy_root: Option<&std::path::Path>,
    checkout: &std::path::Path,
    at: NativeSandboxAt<'_>,
    account_dir: Option<&std::path::Path>,
    local: Option<&Value>,
) -> std::result::Result<Option<NativeSandbox>, String> {
    use crate::policy::sandbox_choice::{sandbox_decision, SandboxDecision};
    use crate::policy::{boundary, sandbox_settings, Policy};
    let resolved = Policy::resolve_at_root(data_dir, Some(project), policy_root, None);
    // The hosts the project lists; a policy that cannot be read lists none.
    let network = resolved.as_ref().map(|p| p.sandbox_network.clone()).unwrap_or_default();
    match sandbox_decision(&resolved, data_dir, Some(project), policy_root, None) {
        SandboxDecision::Off => Ok(None),
        SandboxDecision::Refuse(why) => Err(why),
        SandboxDecision::On => {
            let private = boundary::private_env_names(std::env::vars_os());
            let prepared = match at {
                NativeSandboxAt::Start { name, base_commit } => {
                    sandbox_settings::prepare_for_run(data_dir, checkout, name, base_commit, account_dir, private, network, local)?
                }
                NativeSandboxAt::Wake { worktree } => {
                    let worktree = worktree.map_err(str::to_string)?;
                    if !sandbox_settings::present(worktree)? {
                        return Err(format!(
                            "the run's worktree {} is not there, so the protections of the place its session wakes in cannot be verified",
                            worktree.display()
                        ));
                    }
                    if let Some(local) = local {
                        sandbox_settings::attest_value("the project's .claude/settings.local.json", local)?;
                    }
                    sandbox_settings::prepare_with(data_dir, Some(worktree), account_dir, private, network, &[checkout])?
                }
            };
            // A native run has no channel: the hosts it can reach are logged.
            tracing::info!(project, network = %prepared.network.notice("the run"), "native run sandbox");
            Ok(Some(NativeSandbox(prepared)))
        }
    }
}

/// Put a prepared [`NativeSandbox`] into a run's settings: the block merged
/// with the narrowing parts of any `sandbox` already there, the file tools'
/// rules joined to `permissions.deny`. An Err when `permissions` has a shape
/// the rules cannot join.
pub fn add_sandbox(settings: &mut serde_json::Map<String, Value>, sandbox: &NativeSandbox) -> std::result::Result<(), String> {
    crate::policy::sandbox_settings::apply(settings, &sandbox.0).map(|_dropped| ())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_bounded_run_keeps_the_cap_and_stops_the_child() {
        let mut cmd = crate::process::tokio_command("sh");
        cmd.args(["-c", "yes abcdefgh | head -c 1000000; echo done >&2"]);
        let out = run_bounded(cmd, 1000, Duration::from_secs(10)).await.unwrap();
        assert!(out.truncated);
        assert_eq!(out.stdout.len(), 1000);

        let mut cmd = crate::process::tokio_command("sh");
        cmd.args(["-c", "echo hello; echo 'oops: not found' >&2; exit 4"]);
        let out = run_bounded(cmd, 1000, Duration::from_secs(10)).await.unwrap();
        assert_eq!((out.code, out.truncated, out.stdout.as_slice()), (Some(4), false, b"hello\n".as_slice()));
        assert_eq!(out.reason(), "oops: not found");
    }

    #[tokio::test]
    async fn a_bounded_run_past_its_limit_is_refused() {
        let mut cmd = crate::process::tokio_command("sleep");
        cmd.arg("30");
        let started = Instant::now();
        let err = run_bounded(cmd, 1000, Duration::from_millis(300)).await.err().unwrap();
        assert!(format!("{err:#}").contains("did not finish"), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// EYES-2 adac948b: a run its caller drops leaves neither its stderr
    /// drainer nor a grandchild that inherited the pipe.
    #[tokio::test]
    async fn a_cancelled_run_leaves_no_drainer_and_no_grandchild() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("grandchild-lived");
        let mut cmd = crate::process::tokio_command("sh");
        cmd.args(["-c", &format!("(sleep 1; touch '{}') >&2 & sleep 30", marker.display())]);
        let metrics = tokio::runtime::Handle::current().metrics();
        let before = metrics.num_alive_tasks();
        let cut = tokio::time::timeout(Duration::from_millis(300), run_bounded(cmd, 1000, Duration::from_secs(60))).await;
        assert!(cut.is_err(), "the caller cut the run off");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(metrics.num_alive_tasks(), before, "the stderr drainer was stopped with the run");
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(!marker.exists(), "the grandchild died with the group");
    }

    #[tokio::test]
    async fn the_meetings_end_cancels_a_read() {
        let (ended, _) = watch::channel(false);
        let flag = ended.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            flag.send_replace(true);
        });
        let err = unless_ended(&ended, async {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(())
        }).await.unwrap_err();
        assert!(format!("{err:#}").contains("meeting ended"), "{err:#}");
        assert!(unless_ended(&ended, async { Ok(()) }).await.is_err(), "nothing starts after the end");
    }

    /// EYES-2 0a20cd81: a paragraph on one long line is wrapped, not cut —
    /// every word is on some line a window can reach.
    #[test]
    fn a_long_paragraph_is_wrapped_to_its_end() {
        let words: Vec<String> = (1..=600).map(|i| format!("w{i}")).collect();
        let paragraph = words.join(" ");
        let wrapped = wrap_long_lines(&format!("title\n{paragraph}\nend"), WRAP_CHARS);
        assert!(wrapped.lines().all(|l| l.chars().count() <= WRAP_CHARS));
        assert_eq!(wrapped.split_whitespace().collect::<Vec<_>>().len(), 602, "no word lost or split");
        assert!(wrapped.ends_with("w600\nend"));
        let w = line_window(&wrapped, 1, 400, 100_000);
        assert!(!w.to_string().contains("[line cut]"));
        let unbroken = "x".repeat(2000);
        assert_eq!(wrap_long_lines(&unbroken, WRAP_CHARS).lines().map(str::len).collect::<Vec<_>>(), vec![800, 800, 400]);
        let multibyte = "é".repeat(900);
        assert_eq!(wrap_long_lines(&multibyte, WRAP_CHARS).lines().count(), 2);
    }

    #[test]
    fn a_line_window_pages_and_says_what_follows() {
        let text = (1..=10).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        let w = line_window(&text, 3, 4, 10_000);
        assert_eq!(w["total_lines"], 10);
        assert_eq!(w["lines"][0]["line"], 3);
        assert_eq!(w["lines"].as_array().unwrap().len(), 4);
        assert_eq!(w["more_lines_after"], true);
        let w = line_window(&text, 9, 4, 10_000);
        assert_eq!(w["more_lines_after"], false);
        let long = "x".repeat(5000);
        let w = line_window(&long, 1, 1, 10_000);
        assert!(w["lines"][0]["text"].as_str().unwrap().ends_with("[line cut]"));
    }
}
