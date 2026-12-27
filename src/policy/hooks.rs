//! Git hook installation + CLI handlers.
//!
//! When a session opens against a working repo with an enforced policy,
//! bot-hq installs `.git/hooks/{commit-msg,pre-commit,post-commit,pre-push}`
//! that invoke `bot-hq policy-check ...` as a subprocess. The hook is the
//! MECHANICAL BACKSTOP — it fires unconditionally on every git op,
//! regardless of whether the agent remembered to call the MCP tool.
//!
//! Per DeepSeek-V4-Pro's review: MCP tool calls are a probabilistic primary
//! path (audited via violations.jsonl). Hooks are the deterministic backstop
//! that catches the case where the agent context drifted and "forgot" the
//! policy. Two layers > one layer.
//!
//! ## Hook protocol
//!
//! - **commit-msg**: receives `$1` = path to commit message file. Scans for
//!   forbidden words. Exits 1 if any found, blocking the commit. This is the
//!   reliable point for message scanning — pre-commit fires before git
//!   parses the `-m` argument so the message file may be stale or empty.
//! - **pre-commit**: scans the staged diff (`git diff --cached`) for any
//!   forbidden word that snuck into source code. Exits 1 if found.
//! - **post-commit**: reads `git log -1 HEAD` (message + diff). If a forbidden
//!   word slipped through (e.g., via `git commit --amend` rewriting an
//!   already-committed message, or pre-commit/commit-msg bypass), writes a
//!   `CommitGrep` Denied violation to `violations.jsonl`. Always exits 0
//!   — the commit already happened; the verifier is audit-only.
//! - **pre-push**: if `push_gate == auto`, allows the push (exit 0). When
//!   `push_gate == ask` and the push comes from inside a live session, it POSTs
//!   the running app's `/hooks/pre-push` route to surface a per-push
//!   Approve/Reject prompt and blocks on the user's pick (Approve → exit 0,
//!   Reject → exit 1). Fail-closed (exit 1 + a `PushGate`/Denied violation) when
//!   the app is unreachable; a push with no session context is blocked with
//!   guidance.

use crate::native::checkout::added_lines;
use crate::policy::violations::{ViolationKind, ViolationOutcome, ViolationsLog};
use crate::policy::hook_strict::{self, StrictContext};
use crate::policy::hook_trust::{hook_place, HookPlace};
use crate::policy::push_check::{self, PushPlace, PushVerdict};
use crate::policy::tool_gate::GateReason;
use crate::policy::Policy;
use anyhow::{anyhow, Context, Result};
use std::path::{Path, PathBuf};

/// Marker block written into each hook so we can recognize + safely
/// re-install / detect manual edits.
const MANAGED_MARKER: &str = "# managed-by: bot-hq policy-check";

/// Session id surfaced by the agent's subprocess env (set by `spawn.rs`).
/// Threaded into `Policy::resolve` so hooks resolve the same session-scoped
/// policy snapshot the agent runs under.
fn hook_session_id() -> Option<String> {
    std::env::var("BOT_HQ_SESSION_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// The single-use nonce a push RE-RUN carries (round 12): set by the app on
/// the `git push` it starts for a late approve, redeemed once by the app when
/// this hook presents it. Absent on every push an agent or a human runs.
fn hook_push_nonce() -> Option<String> {
    std::env::var("BOT_HQ_PUSH_NONCE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Whether the command line that bot-hq itself runs is one `git push` and
/// nothing else, as the app says it to its child (`execute_gated_with`,
/// feedback #166). `None` on a line bot-hq did not start.
fn hook_host_line() -> Option<bool> {
    std::env::var(HOST_LINE_ENV).ok().map(|v| v.trim() == "1")
}

/// The variable [`hook_host_line`] reads.
pub(crate) const HOST_LINE_ENV: &str = "BOT_HQ_LINE_IS_ONE_PUSH";

/// How long a noted push line stays good: git asks its hook seconds after the
/// line starts, so an older note belongs to a push that never got that far.
const PUSH_LINE_GOOD_FOR: std::time::Duration = std::time::Duration::from_secs(600);

fn push_line_note(data_dir: &Path, session_id: &str, agent: &str) -> PathBuf {
    let plain = |s: &str| -> String {
        s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
    };
    data_dir.join(".local").join("push-lines").join(format!("{}.{}", plain(session_id), plain(agent)))
}

/// A line that is one push, noted before its shell starts. That shell is a
/// child of one of the processes that were around the noting hook, and none of
/// the children that they had then.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct PushLine {
    /// The sha256 of the line; the line itself is not written down.
    line: String,
    around: Vec<u32>,
    older: Vec<u32>,
}

type CommandLines = std::collections::HashMap<u32, (u32, String)>;

/// `pid` and its parents, the nearest first.
fn parents_of(pid: u32, processes: &CommandLines) -> Vec<u32> {
    let mut chain = vec![pid];
    while let Some((parent, _)) = processes.get(&chain[chain.len() - 1]) {
        if *parent <= 1 || chain.contains(parent) {
            break;
        }
        chain.push(*parent);
    }
    chain
}

impl PushLine {
    /// The note of `line`, written by process `hook`.
    fn of(line: &str, hook: u32, processes: &CommandLines) -> Self {
        let around = parents_of(hook, processes).split_off(1);
        let older = processes.iter().filter(|(_, (parent, _))| around.contains(parent)).map(|(pid, _)| *pid).collect();
        PushLine { line: digest(line), around, older }
    }

    /// Whether process `pid`, the hook of a push, runs in the shell that the
    /// runtime started for this very line, after the note. A script or a longer
    /// line can make the same push at the same moment; its shell reads
    /// otherwise. Nor is it a push that this one's own hooks or its remote make:
    /// a second git stands between.
    fn holds(&self, pid: u32, processes: &CommandLines) -> bool {
        let chain = parents_of(pid, processes);
        let runs: Vec<(u32, &(u32, String))> = chain.iter().filter_map(|pid| Some((*pid, processes.get(pid)?))).collect();
        let Some(at) = runs.iter().position(|(_, (parent, _))| self.around.contains(parent)) else { return false };
        let (shell, (_, args)) = runs[at];
        let is_git = |args: &str| args.split_whitespace().next().is_some_and(|program| program.rsplit('/').next() == Some("git"));
        !self.older.contains(&shell)
            && runs[..at].iter().filter(|(_, (_, args))| is_git(args)).count() <= 1
            && evaluated_line(args).is_some_and(|line| digest(&line) == self.line)
    }
}

fn digest(line: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(line.trim()))
}

/// The whole line that a shell of Claude Code's runs, from the shell's command
/// line as `ps` prints it. The whole of it has to read as Claude Code writes
/// it: `<shell> -c … && eval '<line>' < /dev/null && pwd -P >| <file>`, every
/// quote of the line written as `'"'"'` or `'\''`, and nothing behind the file.
/// What stands in front of the `eval` is Claude Code's and bot-hq's own. `None`
/// for any other process. Codex's shell has the line as its last argument, and
/// it can become the last command of a longer line; that form proves nothing.
fn evaluated_line(args: &str) -> Option<String> {
    let (shell, given) = args.split_once(' ')?;
    let given = given.strip_prefix("-l ").unwrap_or(given).strip_prefix("-c ")?;
    if !matches!(shell.rsplit('/').next()?, "zsh" | "bash" | "sh") {
        return None;
    }
    let mut rest = given.split_once(" && eval '")?.1;
    let mut line = String::new();
    loop {
        let (text, behind) = rest.split_once('\'')?;
        line.push_str(text);
        match behind.strip_prefix("\"'\"'").or_else(|| behind.strip_prefix("\\''")) {
            Some(more) => {
                line.push('\'');
                rest = more;
            }
            None => {
                let file = behind.strip_prefix(" < /dev/null").unwrap_or(behind).strip_prefix(" && pwd -P >| /")?;
                return (!file.is_empty() && !file.contains(char::is_whitespace)).then_some(line);
            }
        }
    }
}

/// Note, before a participant's shell line runs, whether it is one `git push`
/// and nothing else (feedback #166). The pre-push hook inside that push cannot
/// see the line it is part of. Every other line removes the note, so the note
/// speaks of the participant's last line or of none. Best effort: a note that
/// cannot be written means that nothing is re-run; so does a line with a secret
/// in it.
fn note_push_line(data_dir: &Path, session_id: &str, agent: &str, command: &str) {
    let note = push_line_note(data_dir, session_id, agent);
    let written = || {
        if !crate::policy::push_is_whole_line(command) || !crate::policy::secret_scan::find_redactable(command).is_empty() {
            return None;
        }
        serde_json::to_string(&PushLine::of(command, std::process::id(), &crate::process::command_lines()?)).ok()
    };
    let Some(written) = written() else {
        let _ = std::fs::remove_file(note);
        return;
    };
    if let Some(folder) = note.parent() {
        let _ = std::fs::create_dir_all(folder);
    }
    let _ = std::fs::write(note, written);
}

/// Take the note [`note_push_line`] left when `of_this_push` knows its line:
/// true once per noted line. Another command's push leaves it where it is.
fn take_push_line(data_dir: &Path, session_id: &str, agent: &str, of_this_push: impl FnOnce(&PushLine) -> bool) -> bool {
    let note = push_line_note(data_dir, session_id, agent);
    let fresh = std::fs::metadata(&note)
        .and_then(|m| m.modified())
        .is_ok_and(|at| at.elapsed().map_or(true, |age| age < PUSH_LINE_GOOD_FOR));
    let line = std::fs::read_to_string(&note).ok().and_then(|text| serde_json::from_str::<PushLine>(&text).ok());
    fresh && line.is_some_and(|line| of_this_push(&line)) && std::fs::remove_file(&note).is_ok()
}

/// CLI entrypoint. Dispatches `bot-hq policy-check <sub> ...`.
/// Returns the desired process exit code.
pub fn run_cli(args: &[String]) -> Result<i32> {
    let Some(sub) = args.first() else {
        return Err(anyhow!(
            "usage: bot-hq policy-check \
             {{commit-msg|pre-commit|post-commit|pre-push|tool-gate|shell-lint|read-only-gate|codex-gate|prompt-gate|handoff-due|compact-handoff|compact-state|compact-user-words|compact-gate-results|pre-compact}} \
             --data-dir <P> [--project <Q>] [--session <S>] [--msg-file <F>]"
        ));
    };
    // Before the flags are read: this one decides alone, so no error of theirs
    // may end it with an exit code that lets the call go on.
    if sub == "read-only-gate" {
        return Ok(run_read_only_gate());
    }
    let mut data_dir: Option<PathBuf> = None;
    let mut project: Option<String> = None;
    let mut session: Option<String> = None;
    let mut msg_file: Option<PathBuf> = None;
    let mut mcp_config: Option<PathBuf> = None;
    // The scrub step of a participant bot-hq started in Claude Code's sandbox
    // (`boundary::env_scrub_group`'s `sandboxed`).
    let mut sandboxed = false;
    // The shell lint of a participant without the read-only gate judges the
    // list of a role that may not edit too.
    let mut read_only = false;
    let mut positional: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--data-dir" => {
                let v = args
                    .get(i + 1)
                    .ok_or_else(|| anyhow!("--data-dir needs value"))?;
                data_dir = Some(crate::paths::expand_tilde(v)?);
                i += 2;
            }
            "--project" => {
                project = Some(
                    args.get(i + 1)
                        .ok_or_else(|| anyhow!("--project needs value"))?
                        .clone(),
                );
                i += 2;
            }
            "--session" => {
                session = Some(
                    args.get(i + 1)
                        .ok_or_else(|| anyhow!("--session needs value"))?
                        .clone(),
                );
                i += 2;
            }
            "--mcp-config" => {
                mcp_config = Some(PathBuf::from(
                    args.get(i + 1)
                        .ok_or_else(|| anyhow!("--mcp-config needs value"))?,
                ));
                i += 2;
            }
            "--sandboxed" => {
                sandboxed = true;
                i += 1;
            }
            "--read-only" => {
                read_only = true;
                i += 1;
            }
            "--msg-file" => {
                msg_file = Some(PathBuf::from(
                    args.get(i + 1)
                        .ok_or_else(|| anyhow!("--msg-file needs value"))?,
                ));
                i += 2;
            }
            unknown if unknown.starts_with("--") => {
                return Err(anyhow!("unknown flag {unknown}"));
            }
            // Positional args (git passes the message file path as $1 to
            // commit-msg). We accept it positionally OR via --msg-file.
            _ => {
                positional.push(args[i].clone());
                i += 1;
            }
        }
    }
    let data_dir = data_dir.ok_or_else(|| anyhow!("--data-dir is required"))?;
    // The session context, resolved ONCE, here: `--session` when the hook was
    // given one, else the `BOT_HQ_SESSION_ID` the agent subprocess and the
    // session PTY carry. Every hook takes it as a parameter from this point —
    // none reads the environment itself — so a test says which context it
    // means. That matters because an agent-run `cargo test` INHERITS a real
    // `BOT_HQ_SESSION_ID` (round 8): a hook test that assumed "the test process
    // has no session id" was taking the other branch whenever an agent ran the
    // suite, and passing anyway.
    let env_sid = hook_session_id();
    let sid = session.as_deref().or(env_sid.as_deref());
    // A push RE-RUN the app started on a late approve carries its nonce here
    // (round 12); read once, beside the session id, and passed down — the
    // hook never reads the environment below this point.
    let push_nonce = hook_push_nonce();
    let host_line = hook_host_line();
    match sub.as_str() {
        "commit-msg" => {
            let path = msg_file
                .or_else(|| positional.into_iter().next().map(PathBuf::from))
                .ok_or_else(|| {
                    anyhow!("commit-msg needs the message file path (as positional or --msg-file)")
                })?;
            let place = hook_place(&data_dir);
            commit_msg_at(&place, &data_dir, project.as_deref(), &path, &StrictContext::from_env(sid), sid)
        }
        // `"."` — every hook git invokes runs with the repo root as its CWD.
        "pre-commit" => {
            let place = hook_place(&data_dir);
            pre_commit_at(&place, &data_dir, project.as_deref(), Path::new("."), &StrictContext::from_env(sid), sid)
        }
        "post-commit" => run_post_commit(&data_dir, project.as_deref(), Path::new("."), sid),
        // git passes the remote NAME as $1 (and its URL as $2, not forwarded);
        // the re-run command is `git push <remote> <oid>:<ref>`, so the name
        // travels to the app with the ref updates.
        "pre-push" => {
            let remote = positional.first().map(String::as_str);
            match hook_place(&data_dir) {
                HookPlace::Lenient => run_pre_push(&data_dir, project.as_deref(), remote, push_nonce.as_deref(), host_line, sid),
                HookPlace::Strict(place) => Ok(strict_pre_push(
                    &place,
                    &data_dir,
                    remote,
                    push_nonce.as_deref(),
                    &StrictContext::from_env(sid),
                    &read_push_updates,
                    hook_strict::PUSH_WAIT,
                )),
            }
        }
        "tool-gate" => run_tool_gate(&data_dir, project.as_deref(), sid),
        "shell-lint" => run_shell_lint(&data_dir, sid, read_only),
        // The boundary's environment step (#217 C2a): the private variables
        // of THIS process's environment — the Bash command's shell, with what
        // its startup files exported — one shell name per line. Never fails a
        // command: the line that asks is silent on error.
        "private-env-names" => {
            let _ = &data_dir;
            print!("{}", crate::policy::boundary::private_env_names_output(std::env::vars_os(), sandboxed));
            Ok(0)
        }
        // The `SessionStart` hook that arms it: append the unset line to the
        // file Claude Code sources before each Bash command. No such file (an
        // older Claude Code), nothing to do.
        "private-env-file" => run_private_env_file(&data_dir, std::env::var_os("CLAUDE_ENV_FILE"), sandboxed).map(|()| 0),
        // A native Claude task's Bash PreToolUse entry: only the private-path
        // check on the command's text (`policy::private_path`).
        "private-path" => Ok(run_private_path(&data_dir)),
        // The prompt gate (#216): before EVERY turn of a Claude Code
        // participant, dealt or self-started, ask the running app — as this
        // participant, through its own MCP address — whether the session is
        // paused. FAIL CLOSED: only an explicit "allow" lets the model be
        // called (`run_prompt_gate`).
        "prompt-gate" => {
            let _ = &data_dir;
            let mcp = mcp_config.ok_or_else(|| anyhow!("prompt-gate needs --mcp-config"))?;
            Ok(run_prompt_gate(&mcp))
        }
        // The Codex connector's ONE PreToolUse hook, for both postures: the
        // read-only deny list or the Tool Gate, decided by the roster the app
        // answers for — and FAIL CLOSED, because on Codex nothing stands
        // behind this hook (`run_codex_gate`).
        "codex-gate" => run_codex_gate(&data_dir, project.as_deref(), sid, &hook_agent()),
        // The native clone's hooks (`native::checkout::NativeHooks`): no
        // session (the environment's id is not read), FAIL CLOSED (any error
        // is a refusal, `run_policy_check_cli`), and a pass is said on stdout
        // as [`NATIVE_PASSED`], which the hook requires — an older bot-hq
        // answers an unknown subcommand with exit 0 and says nothing.
        "native-commit-msg" => {
            let path = msg_file
                .or_else(|| positional.into_iter().next().map(PathBuf::from))
                .ok_or_else(|| anyhow!("native-commit-msg needs the message file path"))?;
            native_passed(run_native_commit_msg(&data_dir, project.as_deref(), &path)?)
        }
        "native-pre-commit" => native_passed(run_native_pre_commit(&data_dir, project.as_deref(), Path::new("."))?),
        // B1e: the mid-turn handoff reminder, on EVERY tool call of both
        // postures. Prints the due file's text as `additionalContext`, or
        // nothing; always exit 0 and never a permission decision — the Tool
        // Gate and the read-only deny list decide the call, not this.
        "handoff-due" => {
            // The same hook tells what was written and not posted (#244).
            let agent = hook_agent();
            let due = handoff_due_text(&data_dir, sid, &agent);
            // Read stdin once, and only if a count or an offer needs it.
            let caller = std::cell::OnceCell::new();
            let unposted = unposted_claim_text(&data_dir, sid, &agent,
                || caller.get_or_init(hook_input).as_ref().is_some_and(|v| v["agent_id"].is_string()));
            let mut parts: Vec<String> = due.into_iter().chain(unposted).collect();
            if let Some(session) = sid.filter(|s| crate::agents::handoff::line_hint(&data_dir, s, &agent).is_some_and(|p| p.exists())) {
                if let Some(tool) = caller.get_or_init(hook_input).as_ref().and_then(|v| main_call_id(v, "tool_use_id")) {
                    if let Ok(rt) = hook_runtime() {
                        rt.block_on(append_pressing_lines(&data_dir, session, &agent, HookCall::Claude(tool), &mut parts));
                    }
                }
            }
            print_tool_context(parts);
            Ok(0)
        }
        "compact-handoff" => {
            if let Some(text) = compact_handoff_text(&data_dir, sid, &hook_agent(), chrono::Utc::now()) {
                print!("{text}");
            }
            Ok(0)
        }
        "compact-state" => {
            let cx = StrictContext::from_env(sid);
            let text = match hook_runtime() {
                Ok(rt) => rt.block_on(compact_state_text(&data_dir, &cx)),
                Err(_) => state_unavailable(),
            };
            print!("{text}");
            Ok(0)
        }
        // Another `SessionStart:compact` command: the user's own words since
        // the participant's handoff doc was last written, verbatim. Its own
        // hook output because claude-code caps each one on its own.
        "compact-user-words" => {
            if let Some(text) = compact_user_words_text(&data_dir, sid, &hook_agent()) {
                print!("{text}");
            }
            Ok(0)
        }
        "compact-gate-results" => {
            if let Some(text) = compact_gate_results_text(&data_dir, sid, &hook_agent()) { print!("{text}"); }
            Ok(0)
        }
        // ALWAYS exit 0, and print plain text or nothing: claude-code BLOCKS a
        // compaction on a PreCompact hook's exit 2, or on stdout that parses as
        // `{"decision":"block"}` (CLI 2.1.291, s-079dec53).
        "pre-compact" => {
            if let Some(text) = pre_compact_text(&data_dir, sid, &hook_agent()) {
                print!("{text}");
            }
            Ok(0)
        }
        other => Err(anyhow!("unknown subcommand {other}")),
    }
}

/// A ruled "BLOCKED" banner for a hook rejection. Centralizes the rule line
/// and `bot-hq <hook>: BLOCKED` header so the commit-msg / pre-commit /
/// pre-push handlers can't drift. `body` is the hook-specific detail.
fn blocked_banner(hook: &str, body: &str) -> String {
    const RULE: &str = "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━";
    format!("\n{RULE}\nbot-hq {hook}: BLOCKED\n{RULE}\n{body}")
}

/// commit-msg handler. Scans the message file (passed by git as $1) for
/// forbidden words. Exits 1 if any found — blocks the commit reliably,
/// even when `git commit -m "..."` is used.
fn run_commit_msg(
    data_dir: &Path,
    project: Option<&str>,
    msg_path: &Path,
    session_id: Option<&str>,
) -> Result<i32> {
    audit_at_hook(data_dir, project, "commit-msg");
    let policy = Policy::resolve(data_dir, project, session_id)?;
    commit_msg_verdict(&policy, project, msg_path)
}

/// The commit-msg check against a policy, wherever the policy came from.
fn commit_msg_verdict(policy: &Policy, project: Option<&str>, msg_path: &Path) -> Result<i32> {
    if policy.forbidden_in_commits.is_empty() {
        return Ok(0);
    }
    let msg = std::fs::read_to_string(msg_path)
        .with_context(|| format!("reading commit message file {}", msg_path.display()))?;
    // Strip comment lines (#) — they don't end up in the final commit.
    let cleaned: String = msg
        .lines()
        .filter(|l| !l.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    match policy.first_forbidden_word(&cleaned) {
        None => Ok(0),
        Some(word) => {
            eprintln!(
                "{}",
                blocked_banner(
                    "commit-msg",
                    &format!(
                        "Forbidden word in commit message: '{word}'\n\
                         Policy: {project}\n\
                         Message file: {msg}\n\
                         \n\
                         Rewrite the commit message to remove '{word}', then retry.\n\
                         Do NOT bypass with --no-verify.\n",
                        project = project.unwrap_or("<none>"),
                        msg = msg_path.display(),
                    )
                )
            );
            Ok(1)
        }
    }
}

/// pre-commit handler. Scans the staged DIFF only (forbidden words in
/// source code being committed). Commit message scanning lives in
/// commit-msg because pre-commit fires before git parses `-m`.
fn run_pre_commit(
    data_dir: &Path,
    project: Option<&str>,
    repo: &Path,
    session_id: Option<&str>,
) -> Result<i32> {
    audit_at_hook(data_dir, project, "pre-commit");
    // Layer 1 — EYES-sign-off gate. Independent of the forbidden-word policy, so
    // it must run BEFORE the empty-list early return below (a project with no
    // forbidden words still needs review-completion enforced).
    if check_findings_gate(data_dir, "pre-commit", session_id) != 0 {
        return Ok(1);
    }
    // Layer 2 — immutable-artifact guard. Always-on (policy-independent), so it
    // runs before the empty-forbidden-list early return below. Blocks a sweep or
    // refactor from editing a committed append-only file (e.g. an applied sqlx
    // migration whose bytes sqlx checksums) — editing one breaks boot.
    if check_immutable_artifacts(repo) != 0 {
        return Ok(1);
    }
    // Layer 3 — forbidden-word scan over the lines the commit ADDS, against
    // the CONTENT list (feedback #103: the message list, unless
    // `forbidden_in_content` narrows it — a filename like `CLAUDE.md` may be
    // legitimate in source while the vendor's name stays out of a message).
    let policy = Policy::resolve(data_dir, project, session_id)?;
    pre_commit_content_verdict(&policy, project, repo)
}

/// The pre-commit content check against a policy, wherever it came from.
fn pre_commit_content_verdict(policy: &Policy, project: Option<&str>, repo: &Path) -> Result<i32> {
    if policy.content_forbidden_words().is_empty() {
        return Ok(0);
    }
    let added_only = staged_lines_to_screen(repo);
    match policy.first_forbidden_word_in_content(&added_only) {
        None => Ok(0),
        Some(word) => {
            let narrowing = content_refusal_note(&policy);
            eprintln!(
                "{}",
                blocked_banner(
                    "pre-commit",
                    &format!(
                        "Forbidden word in staged diff: '{word}'\n\
                         Policy: {project}\n\
                         \n\
                         Remove '{word}' from the source content, then retry.\n\
                         Do NOT bypass with --no-verify.\n{narrowing}",
                        project = project.unwrap_or("<none>")
                    )
                )
            );
            Ok(1)
        }
    }
}

/// The commit-msg hook where it runs (#217 C2b-2): today's check when the
/// probe reads back, else the strict path. On the strict path every failure
/// refuses (exit 1); nothing returns an error that `run_policy_check_cli`
/// would turn into a pass.
fn commit_msg_at(
    place: &HookPlace,
    data_dir: &Path,
    project: Option<&str>,
    msg_path: &Path,
    cx: &StrictContext,
    session_id: Option<&str>,
) -> Result<i32> {
    let HookPlace::Strict(place) = place else {
        return run_commit_msg(data_dir, project, msg_path, session_id);
    };
    Ok(strict_commit_msg(place, data_dir, project, msg_path, cx, hook_strict::ASK_TIMEOUT))
}

fn strict_commit_msg(
    place: &str,
    data_dir: &Path,
    project: Option<&str>,
    msg_path: &Path,
    cx: &StrictContext,
    timeout: std::time::Duration,
) -> i32 {
    let refuse = |why: &str| {
        eprintln!("{}", blocked_banner("commit-msg", &hook_strict::refusal_body(place, why)));
        1
    };
    let policy = match hook_strict::block_on(hook_strict::policy(data_dir, cx, timeout)) {
        Ok(policy) => policy,
        Err(why) => return refuse(&why),
    };
    match commit_msg_verdict(&policy, project, msg_path) {
        Ok(code) => code,
        Err(e) => refuse(&format!("{e:#}")),
    }
}

/// The pre-commit hook where it runs (#217 C2b-2). The strict path asks the
/// app for the session's open blocking findings and its policy; the
/// immutable-artifact guard reads only the repository and runs as today.
fn pre_commit_at(
    place: &HookPlace,
    data_dir: &Path,
    project: Option<&str>,
    repo: &Path,
    cx: &StrictContext,
    session_id: Option<&str>,
) -> Result<i32> {
    let HookPlace::Strict(place) = place else {
        return run_pre_commit(data_dir, project, repo, session_id);
    };
    Ok(strict_pre_commit(place, data_dir, project, repo, cx, hook_strict::ASK_TIMEOUT))
}

fn strict_pre_commit(
    place: &str,
    data_dir: &Path,
    project: Option<&str>,
    repo: &Path,
    cx: &StrictContext,
    timeout: std::time::Duration,
) -> i32 {
    let refuse = |why: &str| {
        eprintln!("{}", blocked_banner("pre-commit", &hook_strict::refusal_body(place, why)));
        1
    };
    let findings = match hook_strict::block_on(hook_strict::open_findings(data_dir, cx, timeout)) {
        Ok(findings) => findings,
        Err(why) => return refuse(&why),
    };
    if !findings.is_empty() {
        eprintln!("{}", blocked_banner("pre-commit", &findings_block_body(&findings)));
        return 1;
    }
    if check_immutable_artifacts(repo) != 0 {
        return 1;
    }
    let policy = match hook_strict::block_on(hook_strict::policy(data_dir, cx, timeout)) {
        Ok(policy) => policy,
        Err(why) => return refuse(&why),
    };
    match pre_commit_content_verdict(&policy, project, repo) {
        Ok(code) => code,
        Err(e) => refuse(&format!("{e:#}")),
    }
}

/// The pre-push hook on the strict path (#217 C2b-2d): the lenient hook's
/// checks, each answered by the app and signed: the session's open blocking
/// findings, its policy (force push, push gate), and the user's decision on
/// the same push card (`hook_strict::push_decision`; the app withdraws it if
/// this hook stops waiting or its ticket retires). A re-run's nonce is refused
/// before anything is asked. Every unsigned or missing answer refuses.
/// Nothing is written to the data folder (the app records the decision).
/// `read_updates` reads git's ref updates (stdin); `wait` bounds the decision.
fn strict_pre_push(
    place: &str,
    data_dir: &Path,
    remote: Option<&str>,
    push_nonce: Option<&str>,
    cx: &StrictContext,
    read_updates: &dyn Fn() -> Vec<PushUpdate>,
    wait: std::time::Duration,
) -> i32 {
    use crate::policy::{ForcePushMode, PushGateMode};
    let refuse = |why: &str| {
        eprintln!("{}", blocked_banner("pre-push", &hook_strict::push_refusal_body(place, why)));
        1
    };
    // The app's own re-run of an approved push runs where its hook reads the
    // records; a nonce here is not redeemed and nothing is asked.
    if push_nonce.is_some() {
        return refuse("a re-run's approval nonce is redeemed only by a hook that reads bot-hq's records");
    }
    let findings = match hook_strict::block_on(hook_strict::open_findings(data_dir, cx, hook_strict::ASK_TIMEOUT)) {
        Ok(findings) => findings,
        Err(why) => return refuse(&why),
    };
    if !findings.is_empty() {
        eprintln!("{}", blocked_banner("pre-push", &findings_block_body(&findings)));
        return 1;
    }
    let policy = match hook_strict::block_on(hook_strict::policy(data_dir, cx, hook_strict::ASK_TIMEOUT)) {
        Ok(policy) => policy,
        Err(why) => return refuse(&why),
    };
    let updates: std::cell::OnceCell<Vec<PushUpdate>> = std::cell::OnceCell::new();
    if matches!(policy.force_push, ForcePushMode::Blocked) && pushing_non_fast_forward(updates.get_or_init(read_updates)) {
        eprintln!(
            "{}",
            blocked_banner(
                "pre-push",
                "Force-push BLOCKED: this push rewrites published history \
                 (non-fast-forward) and the force_push policy is 'blocked'.\n\
                 \n\
                 Do not retry with --force / --force-with-lease. If a history rewrite is \
                 genuinely required, ask the user to set force_push to 'allowed' in Session \
                 Settings (per-action authorized), then push again.\n"
            )
        );
        return 1;
    }
    if matches!(policy.push_gate, PushGateMode::Auto) {
        return 0;
    }
    let updates = updates.get_or_init(read_updates);
    let branch = push_target_label(&pushed_ref_names(updates), current_branch);
    let mut fields = serde_json::Map::new();
    fields.insert("branch".into(), serde_json::json!(branch));
    fields.insert("remote".into(), serde_json::json!(remote));
    fields.insert("updates".into(), serde_json::json!(updates));
    eprintln!(
        "bot-hq pre-push: awaiting user approval for `git push`{} (signed route)… (if this \
         process stops before the answer, the card is withdrawn and nothing is pushed)",
        branch.as_deref().map(|b| format!(" to `{b}`")).unwrap_or_default()
    );
    match hook_strict::block_on(async {
        fields.insert("preview".into(), super::push_preview::preview(Path::new("."), remote, updates).await);
        hook_strict::push_decision(data_dir, cx, fields, wait).await
    }) {
        Ok(answer) if answer.approved => 0,
        Ok(answer) => {
            let rejection = PushRejection { decision: answer.decision, decided_by: answer.decided_by };
            eprintln!("{}", blocked_banner("pre-push", &push_rejected_text(&rejection)));
            1
        }
        Err(why) => refuse(&why),
    }
}

/// What a native check prints on stdout, alone, when the commit may go on.
/// The native hooks pass only on exit 0 AND this line.
pub const NATIVE_PASSED: &str = "bot-hq native-check: passed";

/// Whether a `policy-check` subcommand fails closed on its own error.
pub fn fails_closed(sub: &str) -> bool {
    matches!(sub, "codex-gate" | "native-commit-msg" | "native-pre-commit" | "prompt-gate")
}

/// Say a native check's pass on stdout; a refusal's words went to stderr.
fn native_passed(code: i32) -> Result<i32> {
    if code == 0 {
        println!("{NATIVE_PASSED}");
    }
    Ok(code)
}

/// The native clone's commit-msg: the project's forbidden words in the
/// whole message file, as `task_commit` screens its message. `#` lines are
/// read too: git keeps them under its `whitespace` cleanup (the default for
/// a message not edited in an editor), and a check that guessed the mode
/// could pass a line git commits (EYES 7a86cfaf). No session; every read
/// that fails is an error (the caller refuses on it).
fn run_native_commit_msg(data_dir: &Path, project: Option<&str>, msg_path: &Path) -> Result<i32> {
    let project = project.ok_or_else(|| anyhow!("--project is required"))?;
    let policy = Policy::resolve(data_dir, Some(project), None)?;
    let msg = std::fs::read(msg_path).with_context(|| format!("reading the commit message file {}", msg_path.display()))?;
    let msg = String::from_utf8_lossy(&msg);
    match policy.first_forbidden_word(&msg) {
        None => Ok(0),
        Some(word) => {
            eprintln!(
                "{}",
                blocked_banner(
                    "commit-msg",
                    &format!("The commit message carries '{word}', which the policy of `{project}` keeps out of commits.\nRewrite the message, then retry. Do NOT bypass with --no-verify.\n")
                )
            );
            Ok(1)
        }
    }
}

/// The native clone's pre-commit (also run as pre-merge-commit): what the
/// index would commit against HEAD, screened as `task_commit` screens a
/// commit — the committed append-only files it changes, then the project's
/// content words in every line it adds. The diff is read raw (`--text`, no
/// external diff or textconv; an attribute cannot hide a file's hunks) and
/// its added lines taken hunk by hunk. No merge narrowing (over-screens a
/// merge, the safe direction), no override variable, no session. Every read
/// that fails is an error.
fn run_native_pre_commit(data_dir: &Path, project: Option<&str>, repo: &Path) -> Result<i32> {
    let project = project.ok_or_else(|| anyhow!("--project is required"))?;
    let policy = Policy::resolve(data_dir, Some(project), None)?;
    // Before the first commit there is no HEAD: the empty tree is what the index is compared with.
    let base = match git_strict(repo, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]) {
        Ok(head) => head.trim().to_string(),
        Err(_) => git_strict(repo, &["hash-object", "-t", "tree", "--stdin"])?.trim().to_string(),
    };
    let status = git_strict(repo, &["diff", "--cached", "--name-status", "-z", "--no-renames", "--end-of-options", &base])?;
    let hits = immutable_in_z(&status)?;
    if !hits.is_empty() {
        eprintln!(
            "{}",
            blocked_banner(
                "pre-commit",
                &format!("The commit would change committed append-only files ({}): a committed migration is never edited, a new one is added.\n", hits.join(", "))
            )
        );
        return Ok(1);
    }
    let diff = git_strict(repo, &["diff", "--cached", "-p", "--text", "--no-ext-diff", "--no-textconv", "--no-color", "-U0", "--end-of-options", &base])?;
    let added = added_lines(&diff);
    match policy.first_forbidden_word_in_content(&added) {
        None => Ok(0),
        Some(word) => {
            let narrowing = content_refusal_note(&policy);
            eprintln!(
                "{}",
                blocked_banner(
                    "pre-commit",
                    &format!("A line the commit adds carries '{word}', which the policy of `{project}` keeps out of commits.\nRemove it, then retry. Do NOT bypass with --no-verify.\n{narrowing}")
                )
            );
            Ok(1)
        }
    }
}

/// The committed append-only files a `git diff --name-status -z
/// --no-renames` listing changes (M/D/T; renames are off, so a moved file is
/// a D), each path matched whole as git wrote it between NULs — a tab or a
/// newline in a name stays part of it (EYES 45f83478). A listing that does
/// not pair up is an error.
fn immutable_in_z(z: &str) -> Result<Vec<String>> {
    let mut fields = z.split('\0');
    let mut hits = Vec::new();
    loop {
        let Some(code) = fields.next() else { break };
        if code.is_empty() {
            match fields.next() {
                None => break,
                Some(_) => return Err(anyhow!("git's list of changed files could not be read")),
            }
        }
        let path = fields.next().filter(|p| !p.is_empty()).ok_or_else(|| anyhow!("git's list of changed files could not be read"))?;
        if matches!(code.chars().next(), Some('M' | 'D' | 'T')) && IMMUTABLE_GLOBS.iter().any(|g| glob_match(path, g)) {
            hits.push(path.to_string());
        }
    }
    Ok(hits)
}

/// Run git in `repo`: its stdout (lossy), or an error naming what it said.
/// The empty tree's id is asked with nothing on stdin.
fn git_strict(repo: &Path, args: &[&str]) -> Result<String> {
    let out = crate::process::command("git")
        .current_dir(repo)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .with_context(|| format!("running git {}", args.first().unwrap_or(&"")))?;
    if !out.status.success() {
        return Err(anyhow!("git {} failed: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(decode_git_stdout(out.stdout))
}

/// The staged lines the pre-commit content scan screens.
///
/// Ordinarily every line the staged diff ADDS against HEAD, whatever it begins
/// with (#204); file and hunk headers, context and deletions are not read, so
/// a cleanup that takes a forbidden word out of a file passes. **During a merge
/// (MERGE_HEAD present), only the lines new to EVERY parent** — feedback #39,
/// the user's pick (tray 59a9fc5a): a conflicted merge finished with `git
/// commit` restates the other branch's content in its staged diff, and a
/// forbidden word someone already committed there (a client's own comment) was
/// refused with only `--no-verify` left. Conflict resolutions and any new text
/// are still screened; a line already on either side passes. A clean merge
/// runs no pre-commit at all, so this brings the conflicted path in line with
/// it. A diff that cannot be read falls back to the full scan — narrowing on a
/// failed read would pass everything.
fn staged_lines_to_screen(repo: &Path) -> String {
    let against_head = read_staged_diff(repo).unwrap_or_default();
    let heads = merge_heads(repo);
    if heads.is_empty() {
        return added_lines(&against_head);
    }
    let mut diffs = vec![against_head.clone()];
    for head in &heads {
        match git_output_in(repo, &["diff", "--cached", "--no-color", "--no-ext-diff", head]) {
            Some(d) => diffs.push(d),
            None => return added_lines(&against_head),
        }
    }
    lines_new_to_every_side(&diffs)
}

/// The lines of the commit just made that post-commit screens: what HEAD adds,
/// or for a merge HEAD (two or more parents) only the lines new to every
/// parent — the pre-commit rule above, so the backstop agrees with the gate.
/// (`git show` on a merge prints a combined diff whose `+ ` column lines came
/// from one parent; the old scan read them as added.) A diff that cannot be
/// read falls back to the plain `git show`.
fn committed_lines_to_screen(repo: &Path) -> String {
    let full = || {
        added_lines(
            &git_output_in(repo, &["show", "--no-color", "--no-ext-diff", "HEAD"])
                .unwrap_or_default(),
        )
    };
    let parents: Vec<String> = git_output_in(repo, &["rev-list", "--parents", "-n", "1", "HEAD"])
        .unwrap_or_default()
        .split_whitespace()
        .skip(1)
        .map(String::from)
        .collect();
    if parents.len() < 2 {
        return full();
    }
    let mut diffs = Vec::with_capacity(parents.len());
    for parent in &parents {
        match git_output_in(repo, &["diff", "--no-color", "--no-ext-diff", parent, "HEAD"]) {
            Some(d) => diffs.push(d),
            None => return full(),
        }
    }
    lines_new_to_every_side(&diffs)
}

/// The commits a merge in progress is bringing in — every line of MERGE_HEAD
/// (one for an ordinary merge, several for an octopus) — or none when no merge
/// is in progress. `--git-path` finds the file in a linked worktree too; in a
/// normal checkout it prints a path RELATIVE to the repo, so it is joined onto
/// `repo` (an absolute path replaces it in `join`, which is right as well).
fn merge_heads(repo: &Path) -> Vec<String> {
    let Some(path) = git_output_in(repo, &["rev-parse", "--git-path", "MERGE_HEAD"]) else {
        return Vec::new();
    };
    std::fs::read_to_string(repo.join(path.trim()))
        .map(|s| {
            s.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default()
}

/// The added lines of `diffs[0]` that EVERY other diff adds too, keyed by
/// `(path, line)` (EYES J3) and kept in `diffs[0]`'s order. For a merge, each
/// diff is the result against one parent: a line present on some parent is not
/// added against it, so the survivors are the merge's own new lines. The key is
/// content, not position, so a line that happens to match one added against
/// another parent elsewhere in the file is kept — over-screening, the safe
/// direction.
pub(crate) fn lines_new_to_every_side(diffs: &[String]) -> String {
    let Some((first, rest)) = diffs.split_first() else {
        return String::new();
    };
    let others: Vec<std::collections::HashSet<(String, String)>> = rest
        .iter()
        .map(|d| added_lines_by_path(d).into_iter().collect())
        .collect();
    added_lines_by_path(first)
        .into_iter()
        .filter(|key| others.iter().all(|set| set.contains(key)))
        .map(|(_, line)| line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every added line of a unified diff with the path it lands in (the `+++ b/`
/// header above it), in diff order. A `+++ ` line counts as a header only
/// between `diff --git` and the first hunk, so an added line whose own text
/// starts with `++ ` is still a line.
fn added_lines_by_path(diff: &str) -> Vec<(String, String)> {
    let mut path = String::new();
    let mut in_header = false;
    let mut out = Vec::new();
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            in_header = true;
        } else if line.starts_with("@@") {
            in_header = false;
        } else if in_header {
            if let Some(header) = line.strip_prefix("+++ ") {
                path = header.strip_prefix("b/").unwrap_or(header).to_string();
            }
        } else if let Some(added) = line.strip_prefix('+') {
            out.push((path.clone(), added.to_string()));
        }
    }
    out
}

/// Files that are append-only once committed — a sweep/refactor must NEVER
/// modify them. Applied sqlx migrations are the canonical case: sqlx checksums
/// each migration file's bytes and refuses to boot if an applied one changed,
/// even a comment ("migration N was previously applied but has been modified").
/// Always-on for every project; extend the list (or add a per-project policy
/// field later) for other content-hashed / immutable-once-shipped artifacts.
const IMMUTABLE_GLOBS: &[&str] = &["migrations/*.sql"];

/// Minimal glob match supporting a single `*` that does NOT cross `/`:
/// `migrations/*.sql` matches `migrations/0021_x.sql` but not
/// `migrations/sub/x.sql` or `src/x.sql`.
fn glob_match(path: &str, pat: &str) -> bool {
    match pat.split_once('*') {
        None => path == pat,
        Some((pre, suf)) => {
            path.len() >= pre.len() + suf.len()
                && path.starts_with(pre)
                && path.ends_with(suf)
                && !path[pre.len()..path.len() - suf.len()].contains('/')
        }
    }
}

/// Parse `git diff --cached --name-status` and return committed immutable files
/// being MODIFIED / DELETED / RENAMED / TYPE-CHANGED (status M/D/R/T: a file
/// made a link, or a link a file, changes what is read at its path).
/// Newly-ADDED files (A) — a new migration — are fine; only edits to an
/// already-committed immutable file are violations.
pub(crate) fn immutable_violations(name_status: &str) -> Vec<String> {
    let mut hits = Vec::new();
    for line in name_status.lines() {
        let mut cols = line.split('\t');
        let code = cols.next().and_then(|s| s.chars().next()).unwrap_or(' ');
        // A (added) and C (copied) leave the committed file's bytes intact.
        if !matches!(code, 'M' | 'D' | 'R' | 'T') {
            continue;
        }
        // M/D: the path is the next column. R: `old<TAB>new` — the OLD path
        // (next column) is the immutable file being moved away.
        let Some(path) = cols.next() else { continue };
        if IMMUTABLE_GLOBS.iter().any(|g| glob_match(path, g)) {
            hits.push(path.to_string());
        }
    }
    hits
}

/// Pre-commit layer: block staged edits to committed append-only artifacts.
/// Returns 1 (block) on violation, else 0. Fail-open if the index can't be read
/// (e.g. not a git repo). Bypass a genuinely-intentional edit with
/// `BOTHQ_ALLOW_IMMUTABLE_EDIT=1` (since `--no-verify` is forbidden).
fn check_immutable_artifacts(repo: &Path) -> i32 {
    if matches!(
        std::env::var("BOTHQ_ALLOW_IMMUTABLE_EDIT").as_deref(),
        Ok("1")
    ) {
        return 0;
    }
    let Some(status) = git_output_in(repo, &["diff", "--cached", "--name-status"]) else {
        return 0;
    };
    let hits = immutable_violations(&status);
    if hits.is_empty() {
        return 0;
    }
    eprintln!(
        "{}",
        blocked_banner(
            "pre-commit",
            &format!(
                "Edit to a committed append-only artifact ({}). Migrations are immutable once committed: sqlx checksums each migration file, so editing a committed migration (even a comment) breaks boot with 'migration N was previously applied but has been modified'. Add a NEW migration instead. If this is genuinely intentional, re-run with BOTHQ_ALLOW_IMMUTABLE_EDIT=1 (do NOT use --no-verify).",
                hits.join(", ")
            )
        )
    );
    1
}

/// The line the pre-commit content refusal ends with when the message list is
/// what screened the content. Its reader is usually an agent, and a policy
/// edit is logged, never blocked (`audit.rs`) — so it names narrowing the list
/// as the USER's call and tells the agent not to touch the policy (EYES
/// a375989c: some projects' forbidden-word lists refuse content on purpose).
fn content_refusal_note(policy: &Policy) -> &'static str {
    if policy.forbidden_in_content.is_empty() {
        "\n(The commit-message list screens file content too. Whether content \
         may carry a word a message may not is the user's call, in Settings \
         \u{2192} Policy — do not edit the policy to get a commit through.)\n"
    } else {
        ""
    }
}

/// post-commit verifier. Writes a violation if a forbidden word made it
/// through pre-commit (e.g., via --amend, or pre-commit was bypassed).
/// Always exits 0; the commit already happened.
fn run_post_commit(
    data_dir: &Path,
    project: Option<&str>,
    repo: &Path,
    session_id: Option<&str>,
) -> Result<i32> {
    audit_at_hook(data_dir, project, "post-commit");
    let policy = Policy::resolve(data_dir, project, session_id)?;
    if policy.forbidden_in_commits.is_empty() && policy.content_forbidden_words().is_empty() {
        return Ok(0);
    }
    let msg = git_output_in(repo, &["log", "-1", "--pretty=%B", "HEAD"]).unwrap_or_default();
    let sha = git_output_in(repo, &["rev-parse", "HEAD"]).unwrap_or_default();
    let sha_short = sha.trim().chars().take(8).collect::<String>();
    // Mirror pre-commit's added-only filter — otherwise removing a forbidden
    // word from a file logs a spurious violation against the very commit that
    // cleaned it up — and its merge rule (#39), or every merge the pre-commit
    // allowed would log a violation here. The message is screened with the
    // message list and the added lines with the content list, as the two
    // gates do.
    let slipped = policy
        .first_forbidden_word(&msg)
        .or_else(|| policy.first_forbidden_word_in_content(&committed_lines_to_screen(repo)));
    if let Some(word) = slipped {
        eprintln!(
            "bot-hq post-commit: forbidden word '{word}' slipped through \
             (sha={sha_short}). Logging violation."
        );
        // Best-effort log. The append is a synchronous file write — no runtime
        // needed for it (round 9: three hook sites built a tokio runtime solely
        // to `block_on` a `record` whose body was `append_blocking`).
        let _ = ViolationsLog::new(data_dir).record_blocking(
            session_id.unwrap_or("<post-commit>").to_string(),
            "git-hook".to_string(),
            ViolationKind::CommitGrep,
            format!("git commit (sha={sha_short})"),
            ViolationOutcome::Denied,
            Some(format!(
                "forbidden word '{word}' detected post-commit by hook"
            )),
        );
    }
    Ok(0)
}

/// The pushing/committing participant for hook attribution: the `BOT_HQ_AGENT`
/// env (trimmed, non-empty), else a neutral LABEL. Shared by the pre-push +
/// findings-gate hooks so the fallback can't drift between them.
///
/// The fallback names a tray entry; it is not a roster lookup, and under rc3
/// D10's role-derived slugs no fixed name could be one.
fn hook_agent() -> String {
    std::env::var("BOT_HQ_AGENT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "an agent".to_string())
}

/// What the `SessionStart` hook with matcher `compact` prints after a
/// compaction: the participant's rendered handoff file (`agents::handoff`),
/// which claude-code then puts into the compacted context. The app renders the
/// file on every write of the doc; this only reads it.
///
/// `None` — and the hook prints nothing and still exits 0 — when there is no
/// session id, the names are not path-safe, or the file is missing or
/// unreadable. A hook that fails here must never get in a compaction's way.
pub(crate) fn compact_handoff_text(
    data_dir: &Path,
    session_id: Option<&str>,
    agent: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<String> {
    let dir = crate::agents::handoff::dir_under(
        &crate::paths::Paths::for_data_dir(data_dir.to_path_buf()).local_dir,
    );
    let path = crate::agents::handoff::file_path(&dir, session_id?, agent)?;
    let text = std::fs::read_to_string(path).ok().filter(|t| !t.is_empty())?;
    // Stamped at print time — right after the compaction — so the age is the
    // gap between the doc's last write and the compaction.
    Some(crate::agents::handoff::stamp_age(&text, now))
}

/// What the `handoff-due` hook prints as context (B1e): the participant's due
/// file, when the pump wrote one for a mid-turn reading and the participant
/// has not written its handoff doc since. File reads only, like the other
/// hooks; `None` — nothing printed — when there is no session id, the names
/// are not path-safe, or there is no file.
fn handoff_due_text(data_dir: &Path, session_id: Option<&str>, agent: &str) -> Option<String> {
    let dir = crate::agents::handoff::dir_under(
        &crate::paths::Paths::for_data_dir(data_dir.to_path_buf()).local_dir,
    );
    let path = crate::agents::handoff::due_path(&dir, session_id?, agent)?;
    std::fs::read_to_string(path).ok().filter(|t| !t.trim().is_empty())
}

/// What the `handoff-due` hook adds when characters the participant wrote
/// were not posted (feedback #244): the count is claimed, so of two tool
/// calls at once only one says it. A helper's call leaves it: the context
/// would reach the helper, not the participant that wrote the line. `helper`
/// is asked only when there is a count, since it reads stdin. `None` on
/// anything that goes wrong.
fn unposted_claim_text(
    data_dir: &Path,
    session_id: Option<&str>,
    agent: &str,
    helper: impl FnOnce() -> bool,
) -> Option<String> {
    use crate::agents::handoff;
    let dir = handoff::dir_under(&crate::paths::Paths::for_data_dir(data_dir.to_path_buf()).local_dir);
    let path = handoff::unposted_path(&dir, session_id?, agent)?;
    if !path.exists() || helper() {
        return None;
    }
    handoff::claim_unposted(&path).map(handoff::unposted_text)
}

use crate::agents::turn_status::HookCall;

/// Unknown input cannot take a line. The unposted count keeps its old fallback.
fn main_call_id<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    if !v["agent_id"].is_null() { return None; }
    v[key].as_str().filter(|s| !s.is_empty() && s.len() <= 512)
}

fn hook_input() -> Option<serde_json::Value> {
    use std::io::{IsTerminal, Read};
    let mut stdin = std::io::stdin();
    let mut buf = String::new();
    if stdin.is_terminal() || stdin.read_to_string(&mut buf).is_err() {
        return None;
    }
    serde_json::from_str(&buf).ok()
}

fn print_tool_context(parts: Vec<String>) {
    if !parts.is_empty() {
        print!("{}", crate::agents::handoff::due_hook_output(&parts.join("\n\n")));
    }
}

/// This optional read decides nothing about the tool. A missed line stays
/// in the channel, and the existing reminders keep their place and budget.
async fn append_pressing_lines(data: &Path, session: &str, agent: &str, call: HookCall<'_>, parts: &mut Vec<String>) {
    let Some(runtime) = std::env::var(crate::agents::spawn::HOOK_RUNTIME_ENV).ok()
        .and_then(|id| id.parse::<u64>().ok()).filter(|id| *id != 0) else { return };
    let Some(addr) = crate::paths::read_signaling_addr(data)
        .and_then(|s| s.parse::<std::net::SocketAddr>().ok()).filter(|a| a.ip().is_loopback()) else { return };
    let occupied: usize = parts.iter().map(|s| s.len() + 2).sum();
    let budget = 9000usize.saturating_sub(occupied);
    if budget == 0 { return; }
    let Ok(client) = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(1)).build() else { return };
    let mut body = serde_json::json!({"session_id":session, "agent":agent, "runtime":runtime, "budget":budget});
    match call {
        HookCall::Codex(turn) => body["codex_turn"] = turn.into(),
        HookCall::Claude(tool) => body["claude_tool"] = tool.into(),
    }
    let Ok(reply) = with_hook_token(client.post(format!("http://{addr}/hooks/next-tool")), data)
        .header("content-type", "application/json").body(body.to_string()).send().await else { return };
    if !reply.status().is_success() || !reply.content_length().is_some_and(|n| n <= budget as u64) { return; }
    if let Ok(text) = reply.text().await {
        if !text.is_empty() && text.len() <= budget { parts.push(text); }
    }
}

fn state_unavailable() -> String {
    format!("[bot-hq] Current state unavailable at {}. Read the session directly.", crate::storage::now_utc())
}

/// Signed loopback only. A failed read never blocks compaction or
/// substitutes a diagnostic containing host data for the state block.
pub(crate) async fn compact_state_text(data: &Path, cx: &StrictContext) -> String {
    let answer = hook_strict::ask(data, crate::policy::hook_trust::COMPACT_STATE_ENDPOINT, cx, std::time::Duration::from_secs(2)).await;
    match answer {
        Ok(serde_json::Value::String(s)) if s.starts_with("[bot-hq] Current state") && s.len() <= 2500 => s,
        _ => state_unavailable(),
    }
}

/// What the `compact-user-words` hook prints: the user's own words of the
/// session from after the participant's handoff doc was last written (read
/// off the participant's rendered file; the no-doc text there means the whole
/// session), under `agents::handoff::USER_WORDS_BUDGET_BYTES`.
///
/// `None` — nothing printed, exit 0 — when there is no session id, the names
/// are not path-safe, either file is missing or unreadable, or nothing was
/// said since. A MISSING rendered file is not "no doc": it means the agent is
/// unknown (`BOT_HQ_AGENT` unset) or a render failed, and the no-doc header
/// would then be a false claim — so nothing is printed, as `pre_compact_text`
/// does (EYES a81491d5). File reads only, like `compact_handoff_text`.
pub(crate) fn compact_user_words_text(data_dir: &Path, session_id: Option<&str>, agent: &str) -> Option<String> {
    use crate::agents::handoff;
    let session_id = session_id?;
    let dir = handoff::dir_under(&crate::paths::Paths::for_data_dir(data_dir.to_path_buf()).local_dir);
    let words = std::fs::read_to_string(handoff::user_words_path(&dir, session_id)?).ok()?;
    let rendered = std::fs::read_to_string(handoff::file_path(&dir, session_id, agent)?).ok()?;
    let since = handoff::written_at(&rendered);
    handoff::render_user_words(&handoff::parse_user_words_file(&words), since, handoff::USER_WORDS_BUDGET_BYTES)
}

/// A separate compact hook keeps its output below the CLI's per-hook cap and
/// never filters an unread result by the handoff document's write time.
pub(crate) fn compact_gate_results_text(data_dir: &Path, session_id: Option<&str>, agent: &str) -> Option<String> {
    use crate::agents::handoff;
    let dir = handoff::dir_under(&crate::paths::Paths::for_data_dir(data_dir.to_path_buf()).local_dir);
    let text = std::fs::read_to_string(handoff::gate_results_path(&dir, session_id?, agent)?).ok()?;
    (!text.is_empty() && text.len() <= handoff::GATE_RESULTS_BUDGET_BYTES).then_some(text)
}

/// What the `PreCompact` hook prints: the summary instructions
/// (`agents::handoff::compaction_instructions`) for the participant, naming
/// when its handoff doc was last written — read from the same rendered file
/// `compact-handoff` prints, so this hook too touches no database and needs no
/// runtime. `None` (print nothing) without a session id or a participant name,
/// or when the participant has no rendered file at all: the app renders one at
/// spawn, so a missing file means this is not a participant bot-hq manages,
/// and saying "it has no handoff doc" there could be false.
///
/// Side-effect free on purpose: claude-code can run PreCompact early, from its
/// precompute path, and run it twice for one compaction (EYES D5).
fn pre_compact_text(data_dir: &Path, session_id: Option<&str>, agent: &str) -> Option<String> {
    let session_id = session_id?;
    let dir = crate::agents::handoff::dir_under(
        &crate::paths::Paths::for_data_dir(data_dir.to_path_buf()).local_dir,
    );
    let path = crate::agents::handoff::file_path(&dir, session_id, agent)?;
    let rendered = std::fs::read_to_string(path).ok()?;
    Some(crate::agents::handoff::compaction_instructions(
        session_id,
        agent,
        crate::agents::handoff::written_at(&rendered),
    ))
}

/// Build a current-thread runtime to drive async calls from a sync git-hook
/// subprocess (hooks run outside any runtime). Returns the builder's
/// `io::Result` so each caller keeps its own failure policy — the post-commit,
/// pre-push, and findings-gate hooks variously skip / propagate / fail-closed.
/// Centralizes the `new_current_thread().enable_all().build()` boilerplate.
fn hook_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

/// How long the prompt gate waits for the app. Short: it stands in front of
/// every turn, and an app that cannot answer in this time blocks the turn
/// (the dealt case is retried by the pump's transient ladder).
pub const PROMPT_GATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// What the prompt gate hook prints on stderr when it blocks without the
/// app's decision. `core::pump` recognises it in the turn's result.
pub const PROMPT_GATE_UNCONFIRMED: &str = "bot-hq prompt-gate: could not confirm the session is not paused";

/// `policy-check prompt-gate --mcp-config <path>`: a `UserPromptSubmit`
/// hook. Reads the hook JSON on stdin, asks the app at the participant's own
/// MCP URL (read from its mcp-config, token included), and answers:
/// exit 0 (allowed; held prompts, if any, printed as `additionalContext`) or
/// exit 2 with the reason on stderr (blocked: no model call).
fn run_prompt_gate(mcp_config: &Path) -> i32 {
    use std::io::Read;
    let mut buf = String::new();
    let outcome: std::result::Result<Option<String>, String> = (|| {
        std::io::stdin().read_to_string(&mut buf).map_err(|_| format!("{PROMPT_GATE_UNCONFIRMED} (its input could not be read)"))?;
        let input: serde_json::Value = serde_json::from_str(&buf).map_err(|_| format!("{PROMPT_GATE_UNCONFIRMED} (its input is not JSON)"))?;
        let prompt = input.get("prompt").and_then(|p| p.as_str()).ok_or_else(|| format!("{PROMPT_GATE_UNCONFIRMED} (its input has no prompt)"))?.to_string();
        // The digest names the prompt in the turn's result when the app gave
        // no answer, so the pump can tell a dealt page from anything else.
        let tag = format!("{}{}]", crate::core::prompt_gate::PROMPT_TAG, crate::core::prompt_gate::prompt_digest(&prompt));
        let url = prompt_gate_url(mcp_config).map_err(|why| format!("{why} {tag}"))?;
        ask_prompt_gate(&url, &prompt).map_err(|why| if why.starts_with(PROMPT_GATE_UNCONFIRMED) { format!("{why} {tag}") } else { why })
    })();
    match outcome {
        Ok(None) => 0,
        Ok(Some(context)) => {
            print!(
                "{}",
                serde_json::json!({"hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": context}})
            );
            0
        }
        Err(why) => {
            eprintln!("{why}");
            2
        }
    }
}

/// Ask the app at `url` about `prompt`. Any failure to get an answer is
/// [`PROMPT_GATE_UNCONFIRMED`]: the hook blocks without the app's decision.
///
/// **No error text from the request is ever printed** (EYES 1a36d15c): the URL
/// carries the participant's MCP secret, an HTTP client's error formats its
/// URL, and Claude Code copies the hook's stderr into the turn's result.
/// Failures are reported as fixed categories only.
pub(crate) fn ask_prompt_gate(url: &str, prompt: &str) -> std::result::Result<Option<String>, String> {
    let unconfirmed = |category: &str| format!("{PROMPT_GATE_UNCONFIRMED} ({category})");
    let category = |e: &reqwest::Error| {
        if e.is_timeout() {
            "timed out"
        } else if e.is_connect() {
            "could not connect"
        } else {
            "the request failed"
        }
    };
    let rt = hook_runtime().map_err(|_| unconfirmed("no runtime"))?;
    let (status, body) = rt.block_on(async {
        let client = reqwest::Client::builder().timeout(PROMPT_GATE_TIMEOUT).build().map_err(|_| "no HTTP client")?;
        let request = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": crate::signaling::PROMPT_GATE_METHOD, "params": {"prompt": prompt}});
        let resp = client
            .post(url)
            .header("content-type", "application/json")
            .body(request.to_string())
            .send()
            .await
            .map_err(|e| category(&e))?;
        let status = resp.status();
        let body = resp.text().await.map_err(|e| if e.is_timeout() { "timed out" } else { "an unreadable answer" })?;
        Ok::<_, &str>((status, body))
    }).map_err(unconfirmed)?;
    classify_prompt_gate(status, &body)
}

/// The participant's own bot-hq MCP URL, from its mcp-config.
pub(crate) fn prompt_gate_url(mcp_config: &Path) -> std::result::Result<String, String> {
    let text = std::fs::read_to_string(mcp_config).map_err(|_| format!("{PROMPT_GATE_UNCONFIRMED} (its mcp-config could not be read)"))?;
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|_| format!("{PROMPT_GATE_UNCONFIRMED} (its mcp-config is not JSON)"))?;
    v.pointer("/mcpServers/bot-hq-signaling/url")
        .and_then(|u| u.as_str())
        .map(str::to_string)
        .ok_or_else(|| format!("{PROMPT_GATE_UNCONFIRMED} (its mcp-config names no bot-hq server)"))
}

/// Map the app's answer onto the hook's: `Ok(None)` allow, `Ok(Some(ctx))`
/// allow with held prompts, `Err(reason)` block. Only an explicit `allow` in
/// a successful JSON-RPC result lets the turn start.
pub(crate) fn classify_prompt_gate(status: reqwest::StatusCode, body: &str) -> std::result::Result<Option<String>, String> {
    if !status.is_success() {
        return Err(format!("{PROMPT_GATE_UNCONFIRMED} (HTTP {})", status.as_u16()));
    }
    let v: serde_json::Value = serde_json::from_str(body).map_err(|_| format!("{PROMPT_GATE_UNCONFIRMED} (an unreadable answer)"))?;
    let result = v.get("result").ok_or_else(|| format!("{PROMPT_GATE_UNCONFIRMED} (an error answer)"))?;
    match result.get("decision").and_then(|d| d.as_str()) {
        Some("allow") => Ok(result.get("context").and_then(|c| c.as_str()).filter(|c| !c.is_empty()).map(str::to_string)),
        Some("block") => Err(format!(
            "bot-hq prompt-gate {}{}]: {}",
            crate::core::prompt_gate::BLOCK_TAG,
            result.get("block_id").and_then(|r| r.as_u64()).unwrap_or(0),
            result.get("reason").and_then(|r| r.as_str()).unwrap_or("this session is paused")
        )),
        _ => Err(format!("{PROMPT_GATE_UNCONFIRMED} (no decision)")),
    }
}

/// True for git's all-zero object id (the remote side of a ref create / the
/// local side of a delete). One definition, shared with the app's re-run
/// builder (round 12).
use crate::policy::is_zero_oid;

/// Classify one parsed pre-push update as a non-fast-forward (force) update,
/// given an ancestry oracle `is_ancestor(remote_oid, local_oid)`. Creates
/// (remote all-zero) and deletes (local all-zero) are NOT force updates;
/// malformed lines never become a `PushUpdate` at all (`parse_push_updates`).
/// Pure, so the classification is unit-testable without a git process. Took a
/// raw line until round 11, and the hook — which parses stdin once — rendered
/// each update back into a line for it to re-split.
fn update_is_force(u: &PushUpdate, is_ancestor: impl Fn(&str, &str) -> bool) -> bool {
    if is_zero_oid(&u.local_oid) || is_zero_oid(&u.remote_oid) {
        return false;
    }
    // Non-fast-forward = the remote tip is not an ancestor of the local tip.
    !is_ancestor(&u.remote_oid, &u.local_oid)
}

/// One ref update git hands the pre-push hook on stdin: `<local ref> <local
/// oid> <remote ref> <remote oid>`. Parsed ONCE per hook run (round 10, B3) and
/// shared by the force check and the approval prompt — stdin can only be read
/// once, and until this the prompt never read it at all: it named the
/// checked-out branch (`symbolic-ref HEAD`), so pushing `526-…` from a checkout
/// of `527-…` asked the user to "Allow `git push` to `527-…`" (`s-766f4ab9`,
/// trays b8725c80 / 66a2b6e2 — the user approved a push labelled with the
/// wrong branch, and the violations log carries the same wrong action).
/// The same shape the hook POSTs to `/hooks/pre-push` (round 12): the app
/// rebuilds the push from it for a late approve.
type PushUpdate = crate::policy::PushRef;

/// Parse git's pre-push stdin lines. Malformed lines are dropped rather than
/// failing the whole read — the force check and the naming both degrade to
/// "no updates" for them, which is the pre-existing fail-open posture.
fn parse_push_updates(input: &str) -> Vec<PushUpdate> {
    input
        .lines()
        .filter_map(|line| {
            let mut f = line.split_whitespace();
            let (local_ref, local_oid, remote_ref, remote_oid) =
                (f.next()?, f.next()?, f.next()?, f.next()?);
            Some(PushUpdate {
                local_ref: local_ref.to_string(),
                local_oid: local_oid.to_string(),
                remote_ref: remote_ref.to_string(),
                remote_oid: remote_oid.to_string(),
            })
        })
        .collect()
}

/// Read the pre-push ref updates off stdin — ONLY when stdin is not a
/// terminal. Under git the hook's stdin is a pipe; from `cargo test` or a
/// hand-run hook it is the terminal, and `read_to_string` on a terminal blocks
/// until EOF (the reason this used to be lazy and force-only). Fail-open:
/// unreadable stdin reads as no updates.
fn read_push_updates() -> Vec<PushUpdate> {
    use std::io::{IsTerminal, Read};
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Vec::new();
    }
    let mut input = String::new();
    if stdin.lock().read_to_string(&mut input).is_err() {
        return Vec::new();
    }
    parse_push_updates(&input)
}

/// The refs a push touches, as the user should read them: `refs/heads/x` →
/// `x`, `refs/tags/v1` → `v1`, a delete (local oid all-zero) as `:x`; anything
/// else verbatim. Empty when git handed the hook no updates (a push of nothing,
/// or a hand-run hook), which callers turn into the HEAD fallback.
fn pushed_ref_names(updates: &[PushUpdate]) -> Vec<String> {
    updates
        .iter()
        .map(|u| {
            let name = u
                .remote_ref
                .strip_prefix("refs/heads/")
                .or_else(|| u.remote_ref.strip_prefix("refs/tags/"))
                .unwrap_or(&u.remote_ref);
            if is_zero_oid(&u.local_oid) {
                format!(":{name}")
            } else {
                name.to_string()
            }
        })
        .collect()
}

/// What the approval prompt / violations action name for this push: the pushed
/// refs when git said which, else the checked-out branch (the pre-round-10
/// behaviour, and the only answer when stdin carried nothing). `head` is a
/// thunk (round 11): it is a `git symbolic-ref` subprocess, and it used to be
/// spawned eagerly as an argument even when the refs were known and it was
/// never read.
fn push_target_label(names: &[String], head: impl FnOnce() -> Option<String>) -> Option<String> {
    if names.is_empty() {
        head()
    } else {
        // Plain, comma-joined: the prompt and the action wrap it in their own
        // backticks ("Allow `git push` to `a, b` …").
        Some(names.join(", "))
    }
}

/// Whether the in-flight push rewrites published history — git's pre-push signal
/// for `--force` / `--force-with-lease` (the flag itself is never passed to the
/// hook). Asks git for ancestry over the parsed stdin updates. A remote tip
/// missing locally makes `--is-ancestor` error, which is treated as a rewrite
/// (safe direction for a `blocked` policy).
fn pushing_non_fast_forward(updates: &[PushUpdate]) -> bool {
    updates.iter().any(|u| {
        update_is_force(u, |remote, local| {
            crate::process::command("git")
                .args(["merge-base", "--is-ancestor", remote, local])
                .status()
                .map(|s| s.success())
                .unwrap_or(false)
        })
    })
}

/// Best-effort fail-closed Denied violation for a push the hook blocked —
/// `ForcePush` (policy is 'blocked') or `PushGate` (the prompt couldn't be
/// surfaced). One function for both (round 9: two near-identical async fns
/// differed only in the kind and the detail string, and each needed a tokio
/// runtime built around it to `block_on` a synchronous file append).
fn log_push_denial(
    data_dir: &Path,
    session_id: &str,
    agent: &str,
    branch: Option<&str>,
    kind: ViolationKind,
    reason: &str,
) {
    let action = crate::policy::push_gate_action(branch);
    let _ = ViolationsLog::new(data_dir).record_blocking(
        session_id.to_string(),
        agent.to_string(),
        kind,
        action,
        ViolationOutcome::Denied,
        Some(format!("pre-push blocked: {reason}")),
    );
}

/// POSTs the running app's `/hooks/pre-push` route to surface a per-push
/// Approve/Reject prompt (reusing the same `request_approval` machinery as the
/// agent-facing tools), blocking until the user picks: Approve → exit 0,
/// Reject → exit 1. Fail-closed (exit 1 + a `PushGate`/Denied violation) when
/// the app can't be reached. A push with no `BOT_HQ_SESSION_ID` (e.g. a human
/// pushing from a terminal) is blocked with guidance — `ask` only prompts a
/// session's user.
fn run_pre_push(
    data_dir: &Path,
    project: Option<&str>,
    remote: Option<&str>,
    push_nonce: Option<&str>,
    host_line: Option<bool>,
    session_id: Option<&str>,
) -> Result<i32> {
    audit_at_hook(data_dir, project, "pre-push");
    // EYES-sign-off backstop: a push must not carry unresolved blocking findings
    // (catches a commit created before the finding was filed, an --amend, or a
    // bypassed pre-commit). Independent of push_gate; fail-open on DB errors.
    if check_findings_gate(data_dir, "pre-push", session_id) != 0 {
        return Ok(1);
    }
    let session_id = session_id.map(str::to_string);
    // **Fail CLOSED here, and only here** (E1). Every other `?` in this file
    // returns an error that `run_policy_check_cli` maps to exit 0 — soft-fail,
    // so an internal bug cannot break the user's git workflow. That is right for
    // the advisory hooks and wrong for this one: a malformed `policy.yaml` made
    // `push_gate: ask` and `force_push: blocked` silently evaporate, which is
    // the exact opposite of what this module's own doc promises. A gate that
    // cannot read its policy does not know that the push is allowed.
    let policy = match Policy::resolve(data_dir, project, session_id.as_deref()) {
        Ok(policy) => policy,
        Err(e) => {
            eprintln!(
                "{}",
                blocked_banner(
                    "pre-push",
                    &format!(
                        "Push BLOCKED: the policy could not be read ({e}).\n\
                         \n\
                         This gate fails closed: with no readable policy it cannot tell \
                         `push_gate: auto` from `push_gate: ask`, or whether force-push \
                         is blocked. Fix the policy file (usually a YAML syntax error in \
                         the project's `policy.yaml` or the session snapshot under \
                         `.local/session-policies/`) and push again."
                    ),
                ),
            );
            return Ok(1);
        }
    };
    use crate::policy::{ForcePushMode, PushGateMode};

    // The ref updates, read ONCE and LAZILY (round 10, B3): both the force
    // check and the approval prompt read them, stdin has one read in it, and
    // it is read only on a path that needs it — a `push_gate: auto` push and a
    // session-less one return before ever touching stdin, so a hand-run hook
    // or a test binary whose stdin is an open pipe never blocks on EOF.
    let updates: std::cell::OnceCell<Vec<PushUpdate>> = std::cell::OnceCell::new();
    // What the user is asked about: the pushed refs, else HEAD.
    let label = |updates: &[PushUpdate]| {
        push_target_label(&pushed_ref_names(updates), current_branch)
    };

    // force_push gate — independent of push_gate and checked FIRST, so a
    // force-push can't ride through on push_gate=auto. A non-fast-forward push is
    // git's pre-push signal for --force / --force-with-lease (the flag is never
    // passed to the hook). Blocked outright when force_push == Blocked.
    if matches!(policy.force_push, ForcePushMode::Blocked)
        && pushing_non_fast_forward(updates.get_or_init(read_push_updates))
    {
        let branch = label(updates.get_or_init(read_push_updates));
        if let Some(sid) = session_id.as_deref() {
            log_push_denial(
                data_dir,
                sid,
                &hook_agent(),
                branch.as_deref(),
                ViolationKind::ForcePush,
                "force_push policy is 'blocked'",
            );
        }
        eprintln!(
            "{}",
            blocked_banner(
                "pre-push",
                "Force-push BLOCKED: this push rewrites published history \
                 (non-fast-forward) and the force_push policy is 'blocked'.\n\
                 \n\
                 Do not retry with --force / --force-with-lease. If a history rewrite is \
                 genuinely required, ask the user to set force_push to 'allowed' in Session \
                 Settings (per-action authorized), then push again.\n"
            )
        );
        return Ok(1);
    }

    if matches!(policy.push_gate, PushGateMode::Auto) {
        return Ok(0);
    }

    // No session id → not an agent push inside a live session (e.g. a human at a
    // terminal). `ask` can only prompt a session's user, so block with guidance
    // rather than allowing — allowing here would let an agent bypass via
    // `env -u BOT_HQ_SESSION_ID git push`.
    let Some(session_id) = session_id else {
        eprintln!(
            "{}",
            blocked_banner(
                "pre-push",
                "Push blocked: push gate is 'ask' but this push has no bot-hq session \
                 context (BOT_HQ_SESSION_ID unset).\n\
                 \n\
                 push_gate='ask' surfaces a per-push Approve/Reject prompt only inside a \
                 live bot-hq session. To push from outside a session, flip the push toggle \
                 to 'auto' in Session Settings, or push from within a session.\n"
            )
        );
        return Ok(1);
    };

    let agent = hook_agent();
    let branch = label(updates.get_or_init(read_push_updates));

    // The hook is a fresh subprocess that can't reach the running app's bridge
    // directly — POST `/hooks/pre-push` and block on the user's pick. One
    // current-thread runtime drives the HTTP call (the fail-closed violation
    // log is a synchronous append and needs none).
    let rt = match hook_runtime() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!(
                "{}",
                blocked_banner(
                    "pre-push",
                    &format!("Push blocked: could not start the approval client ({e}).\n")
                )
            );
            return Ok(1);
        }
    };

    // **A re-run the app started presents its nonce and asks nothing** (round
    // 12, EYES F9): nonce present ⇒ redeem-or-exit-1, never the approval
    // prompt — a re-run whose nonce the app refuses must not park a SECOND
    // gate behind a push nobody is waiting on. Everything above still ran
    // (findings gate, policy, the force check), so a pre-approved re-run
    // cannot smuggle what the first push could not.
    if let Some(nonce) = push_nonce {
        return Ok(match rt.block_on(redeem_push_nonce(
            data_dir,
            &session_id,
            &agent,
            nonce,
            updates.get_or_init(read_push_updates),
        )) {
            PushDecision::Approved => {
                eprintln!("bot-hq pre-push: pre-approved re-run (gate redeemed once); pushing.");
                0
            }
            PushDecision::Rejected(..) | PushDecision::Blocked(..) => {
                eprintln!(
                    "{}",
                    blocked_banner(
                        "pre-push",
                        "Push blocked: this re-run's approval could not be redeemed (already \
                         used, another session's, or the refs differ from what was approved). \
                         Nothing was pushed; the user can approve a fresh gate.\n"
                    )
                );
                1
            }
        });
    }

    // Feedback #166: what a late approve may do. The app rebuilds the push on
    // the same two facts: it is the whole line, and it can be rebuilt.
    let whole_line = host_line.unwrap_or_else(|| {
        take_push_line(data_dir, &session_id, &agent, |line| {
            crate::process::command_lines().is_some_and(|processes| line.holds(std::process::id(), &processes))
        })
    });
    // The folder this push was made in, for the re-run: git starts its hook
    // there, whatever `cd` or `-C` the line had.
    let folder = std::env::current_dir().ok().filter(|_| whole_line).and_then(|folder| push_check::rerun_folder(&folder));
    let reruns = folder
        .as_deref()
        .zip(remote)
        .and_then(|(folder, remote)| crate::policy::push_rerun_in(folder, remote, updates.get_or_init(read_push_updates)))
        .is_some();

    // One non-alarming line so the agent doesn't mistake the wait for a block and
    // try to work around it. Silent until the user answers.
    eprintln!(
        "bot-hq pre-push: awaiting user approval for `git push`{} (session {session_id})… \
         (if this process is killed before the answer, {} — check `gate_status`)",
        branch
            .as_deref()
            .map(|b| format!(" to `{b}`"))
            .unwrap_or_default(),
        if reruns {
            "the approval still runs the push"
        } else {
            "a later approval pushes nothing: bot-hq cannot tell that this push was the whole command"
        }
    );

    match rt.block_on(decide_push(
        data_dir,
        &session_id,
        &agent,
        branch.as_deref(),
        remote,
        updates.get_or_init(read_push_updates),
        folder.as_deref(),
    )) {
        PushDecision::Approved => Ok(0),
        PushDecision::Rejected(rejection) => {
            eprintln!("{}", blocked_banner("pre-push", &push_rejected_text(&rejection)));
            Ok(1)
        }
        PushDecision::Blocked(kind, reason) => {
            // Fail-closed: the prompt couldn't be surfaced. The happy path's
            // violation is written by the bridge's resolve_choice; this records
            // our own so a blocked push still leaves an audit trail.
            log_push_denial(
                data_dir,
                &session_id,
                &agent,
                branch.as_deref(),
                ViolationKind::PushGate,
                &reason,
            );
            eprintln!(
                "{}",
                blocked_banner("pre-push", &push_block_text(kind, &reason, data_dir, reruns))
            );
            Ok(1)
        }
    }
}

/// The advice under a blocked push, chosen by WHY it was blocked (feedback
/// #36). The old text blamed "the app not running" for every reason — while
/// the commonest real one was a 30-minute approval timeout whose card was
/// still live in the user's tray, so the agent re-issued the push through
/// another path and the late Approve ran it a second time. Each class says
/// what the hook actually tried. `reruns`: a late Approve runs this push itself
/// (feedback #166: only when it was the whole line).
fn push_block_text(kind: BlockKind, reason: &str, data_dir: &Path, reruns: bool) -> String {
    let addr_file = data_dir.join(".local").join("signaling-addr");
    let addr = crate::paths::read_signaling_addr(data_dir);
    let tried = format!(
        "The hook read the app's address from {} ({}).",
        addr_file.display(),
        addr.as_deref().unwrap_or("missing")
    );
    let advice = match kind {
        BlockKind::Timeout if !reruns => "Nobody answered the push card within the hook's wait. The card is \
             STILL in the user's tray, but a later Approve pushes nothing: bot-hq cannot tell that \
             this push was the whole command, so it does not run it again. Do NOT re-issue the push \
             by another route: wait for the user's answer, then run the command again from the push \
             on, and the push is asked for again."
            .to_string(),
        BlockKind::Timeout => "Nobody answered the push card within the hook's wait. The card is \
             STILL in the user's tray: a later Approve runs this exact push itself (pinned by \
             sha). Do NOT re-issue the push by another route — wait for the user, then confirm \
             with `git ls-remote`."
            .to_string(),
        BlockKind::Unauthorized => format!(
            "The running app refused the hook's token — the hook binary and the app are from \
             different builds. The reason above names which binary to rebuild; tell the user, \
             and never bypass the hook. {tried}"
        ),
        BlockKind::Unreachable => format!(
            "push_gate='ask' needs the bot-hq app running to surface the approval prompt, and \
             the hook could not reach it. {tried} Make sure bot-hq is running, or ask the user to \
             flip the push toggle to 'auto' in Session Settings."
        ),
        BlockKind::Other => format!(
            "The app answered in a way the hook could not use, so the push stays blocked \
             (fail-closed). {tried} Tell the user the reason above; do not bypass the hook."
        ),
    };
    format!("Push blocked: {reason}.\n\n{advice}\n")
}

/// Outcome of asking the running app to approve a push.
#[derive(Debug, PartialEq)]
enum PushDecision {
    Approved,
    /// Somebody answered the card with anything but the listed `Approve`.
    Rejected(PushRejection),
    /// The prompt couldn't be surfaced (app down / network / bad response). The
    /// kind picks the advice (feedback #36); the `String` is a human-readable
    /// reason for the audit trail + banner.
    Blocked(BlockKind, String),
}

/// What the app reported about a rejection (feedback #140/#142): the pick as
/// it was made — `Reject`, or `Reject — <reason>` as the card's reason field
/// and a delegated controller's `answer` both compose it — and who made it,
/// as the app attributes it (`the user`, or `<slug> of <session> (delegated
/// controller)`). Both `None` when the app predates the fields: nothing is
/// invented, the banner says the decision was not reported.
#[derive(Debug, Default, PartialEq)]
struct PushRejection {
    decision: Option<String>,
    decided_by: Option<String>,
}

/// The banner under a rejected push. The executor reads this in its `git
/// push` output, so the decision travels verbatim: before this the hook said
/// "Push rejected by the user" and nothing else, and a controller's
/// "Reject — EYES has not read 978d03ac" reached the executor as "rejected
/// (no reason given)", which cost a decision round trip (#140/#142).
fn push_rejected_text(rejection: &PushRejection) -> String {
    let head = match rejection.decided_by.as_deref() {
        Some(who) => format!("Push rejected by {who}."),
        None => "Push rejected.".to_string(),
    };
    let decision = match rejection.decision.as_deref().map(str::trim) {
        Some("Reject") => "Decision: Reject (no reason was given).".to_string(),
        Some(text) => format!("Decision, verbatim:\n{text}"),
        None => "This app build did not report the decision text.".to_string(),
    };
    format!(
        "{head}\n\n{decision}\n\n\
         Do not retry this push on your own. If the decision names a condition — a review, a \
         fix, another target — meet it and issue the push again (it parks a fresh gate). If no \
         reason was given, ask the user what they'd like to do instead.\n"
    )
}

/// WHY a push was blocked — typed, so the banner's advice never depends on
/// matching words inside the reason text (EYES, C8 review).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    /// No address file, or the connection was refused: the app is not reachable.
    Unreachable,
    /// Nobody answered within the hook's wait; the card may still be live.
    Timeout,
    /// The app refused the hook's token (a build mismatch).
    Unauthorized,
    /// Anything else the hook could not use — fail-closed.
    Other,
}

/// POST `{session_id, agent, branch}` to the running app's `/hooks/pre-push`
/// route and block until the user picks (or a transport failure). Distinct
/// `Blocked` reasons so the audit trail separates "app down" from "timeout"
/// from "bad response". reqwest here lacks the `json` feature, so the body is
/// sent raw and the response parsed from text.
async fn decide_push(
    data_dir: &Path,
    session_id: &str,
    agent: &str,
    branch: Option<&str>,
    remote: Option<&str>,
    updates: &[PushUpdate],
    rerun_in: Option<&str>,
) -> PushDecision {
    let mut body = pre_push_request_body(session_id, agent, branch, remote, updates, None, rerun_in);
    body["preview"] = super::push_preview::preview(Path::new("."), remote, updates).await;
    post_pre_push(data_dir, body.to_string(), std::time::Duration::from_secs(1800)).await
}

/// A re-run's hook presents its nonce (round 12): same route, same answer
/// shape, no wait — the app redeems at once or refuses. 30 s is plenty for a
/// localhost round trip; a re-run must never sit on a prompt.
async fn redeem_push_nonce(
    data_dir: &Path,
    session_id: &str,
    agent: &str,
    nonce: &str,
    updates: &[PushUpdate],
) -> PushDecision {
    let body = pre_push_request_body(session_id, agent, None, None, updates, Some(nonce), None);
    post_pre_push(data_dir, body.to_string(), std::time::Duration::from_secs(30)).await
}

/// The JSON the hook POSTs to `/hooks/pre-push`: the session + agent + prompt
/// label as before, plus (round 12) the remote name and the ref updates the
/// app needs to rebuild the push for a late approve, and — on a re-run — the
/// nonce it redeems. `rerun_in` is the push's folder when the push is the whole
/// command line (feedback #166) and can be run again there: without it the app
/// rebuilds nothing. Pure, so the shape is unit-testable.
fn pre_push_request_body(
    session_id: &str,
    agent: &str,
    branch: Option<&str>,
    remote: Option<&str>,
    updates: &[PushUpdate],
    nonce: Option<&str>,
    rerun_in: Option<&str>,
) -> serde_json::Value {
    serde_json::json!({
        "whole_line": rerun_in.is_some(),
        "folder": rerun_in,
        "session_id": session_id,
        "agent": agent,
        "branch": branch,
        "remote": remote,
        "updates": updates,
        "nonce": nonce,
    })
}

/// POST `body` to the running app's `/hooks/pre-push` route and map the reply
/// (or the transport failure) to a decision. Distinct `Blocked` reasons so the
/// audit trail separates "app down" from "timeout" from "bad response".
/// reqwest here lacks the `json` feature, so the body is sent raw and the
/// response parsed from text.
async fn post_pre_push(
    data_dir: &Path,
    body: String,
    timeout: std::time::Duration,
) -> PushDecision {
    let Some(addr) = crate::paths::read_signaling_addr(data_dir) else {
        return PushDecision::Blocked(BlockKind::Unreachable, "bot-hq is not running (no signaling address)".into());
    };
    let url = format!("http://{addr}/hooks/pre-push");

    // Generous timeout — the user may take minutes to decide; a push isn't
    // time-critical.
    let client = match reqwest::Client::builder().timeout(timeout).build() {
        Ok(c) => c,
        Err(e) => return PushDecision::Blocked(BlockKind::Other, format!("approval client init failed: {e}")),
    };

    let resp = match with_hook_token(client.post(&url), data_dir)
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) if e.is_timeout() => {
            return PushDecision::Blocked(BlockKind::Timeout, "approval timed out (no answer)".into())
        }
        Err(e) if e.is_connect() => {
            return PushDecision::Blocked(BlockKind::Unreachable, "could not connect to bot-hq".into())
        }
        Err(e) => return PushDecision::Blocked(BlockKind::Other, format!("request to bot-hq failed: {e}")),
    };

    let status = resp.status();
    let txt = match resp.text().await {
        Ok(t) => t,
        Err(e) => return PushDecision::Blocked(BlockKind::Other, format!("could not read bot-hq response: {e}")),
    };
    classify_push_response(status, &txt)
}

/// Map a `(status, body)` from the app's `/hooks/pre-push` route to a decision.
/// Pure + fail-CLOSED: a non-success status, an unparseable body, or a missing
/// `approved` field all Block — only an explicit `{"approved": true|false}` on a
/// 2xx yields Approved/Rejected. Extracted from `decide_push` so the safety
/// mapping is unit-testable without a live HTTP round-trip.
fn classify_push_response(status: reqwest::StatusCode, body: &str) -> PushDecision {
    if !status.is_success() {
        // Carry the app's own text: a 401 names the rebuild fix (a hook binary
        // older than the running app), which the bare status would hide.
        let detail = body.trim();
        let detail: String = detail.chars().take(300).collect();
        let kind = if status == reqwest::StatusCode::UNAUTHORIZED {
            BlockKind::Unauthorized
        } else {
            BlockKind::Other
        };
        return PushDecision::Blocked(kind, if detail.is_empty() {
            format!("bot-hq returned HTTP {}", status.as_u16())
        } else {
            format!("bot-hq returned HTTP {}: {detail}", status.as_u16())
        });
    }
    let v: serde_json::Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return PushDecision::Blocked(BlockKind::Other, format!("malformed bot-hq response: {e}")),
    };
    let text = |key: &str| {
        v.get(key)
            .and_then(|s| s.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    match v.get("approved").and_then(|b| b.as_bool()) {
        Some(true) => PushDecision::Approved,
        Some(false) => PushDecision::Rejected(PushRejection {
            decision: text("decision"),
            decided_by: text("decided_by"),
        }),
        None => PushDecision::Blocked(BlockKind::Other, "bot-hq response missing 'approved'".into()),
    }
}

/// PreToolUse hook handler — the **Tool Gate** tripwire, injected into
/// HANDS at spawn via `--settings`. Reads the claude-code PreToolUse JSON
/// payload on stdin and matches the Bash command against the GLOBAL keyword
/// config (`<data_dir>/config/tool-gate.json`, NOT per-project `policy.yaml`). A
/// `gate` keyword BLOCKS the direct call (exit 2) and routes the agent to the
/// `action_gate` MCP tool (which surfaces Approve/Reject and executes on
/// approve); outward `auto_allow` asks the host for review before continuing.
/// Other auto-allowed/unmatched commands run normally (exit 0). The
/// config is global + bot-hq-side, so nothing is written into a working repo.
/// This replaces the per-project
/// `tool_blocklist` role (post-2026-05-29 fabricated-comment incident) with a
/// single user-configurable gate that can also EXECUTE the command on approval.
///
/// IMPORTANT (verified empirically 2026-05-29): under
/// `--dangerously-skip-permissions` (HANDS's mode) claude-code SILENTLY
/// IGNORES a JSON `{"decision":"deny"}` PreToolUse result — that is a
/// permission-layer decision and bypass skips the permission layer. Exit code 2
/// ("blocking error") IS honored under bypass because it fires before the
/// permission layer; stderr is fed back to the agent. So this hook blocks via
/// exit 2, NOT JSON.
/// A call it cannot read is refused, and the spawn has claude-code refuse one
/// whose hook stalls or dies (`agents::spawn::tool_gate_hook`). What it looks
/// up still fails open: a keyword list that cannot be read counts as empty, and
/// a policy that cannot be read holds no listed data read. Without a keyword
/// two things are still held: a `gh` command that is no plain read, and a push
/// whose own hook would not ask (`policy::push_check`).
fn run_tool_gate(data_dir: &Path, project: Option<&str>, session_id: Option<&str>) -> Result<i32> {
    use std::io::Read;
    let mut buf = String::new();
    let read = std::io::stdin().read_to_string(&mut buf).is_ok();
    let ShellCall { command, monitor } = match pretool_shell_call(if read { &buf } else { "" }) {
        Ok(Some(call)) => call,
        Ok(None) => return Ok(0), // no shell call (or an empty command) → allow
        Err(UnreadableCall) => {
            eprintln!("{UNREADABLE_CALL}");
            return Ok(2);
        }
    };
    if let Some(session) = session_id {
        note_push_line(data_dir, session, &hook_agent(), &command);
    }
    // The zsh `$var:x` trap (feedback #96) comes FIRST — before the keyword
    // match and above all before the auto-park below, so a trapped command is
    // never parked for the user's approval and then run mangled.
    if let Some(refusal) = shell_trap_refusal(&command) {
        eprintln!("{refusal}");
        return Ok(2);
    }
    // A private path in a shape Claude Code does not analyse (#217, the
    // stopgap before the sandbox) — never parked: there is nothing to approve.
    if let Some(refusal) = private_path_refusal_for(&buf, &command, data_dir, true) {
        eprintln!("{refusal}");
        return Ok(2);
    }
    // Session-snapshot-first, global-fallback — the shared two-tier resolve
    // (`tool_gate::resolve_keywords`), same list `action_gate` enforces.
    // Fail-open on snapshot read errors, mirroring
    // the rest of this hook's posture.
    let sid = session_id.map(str::to_string);
    let keywords = crate::policy::tool_gate::resolve_keywords(data_dir, sid.as_deref());
    // Group K (tray `5660fc1e`): a command that RUNS one of the project's
    // listed production or staging reads parks for the user's approval — the
    // reviewer reads it first — whatever the keyword list says. The session's
    // resolved policy decides (its snapshot is canonical); a policy that cannot
    // be read leaves the keyword gate in charge alone (fail open, like the rest
    // of this hook).
    let policy = Policy::resolve(data_dir, project, session_id).ok();
    let listed = policy.as_ref().and_then(|policy| crate::policy::data_reads::match_command(policy, &command));
    let push = match push_verdict(data_dir, policy.as_ref(), &buf, session_id, &command) {
        // Never parked: there is nothing to approve in it as it stands.
        Some(PushVerdict::Refuse(refusal)) => {
            eprintln!("{refusal}");
            return Ok(2);
        }
        Some(PushVerdict::Hold(why)) => Some(GateReason::Push(why)),
        None => None,
    };
    if listed.is_none() && push.is_none() && needs_auto_publication_review(&command, &keywords) {
        let prepared = match (sid.as_deref(), hook_runtime().ok()) {
            (Some(session), Some(rt)) => rt.block_on(review_auto_gate(data_dir, session, &hook_agent(), &command)),
            _ => None,
        };
        let (code, message) = auto_review_exit(&command, prepared.as_ref());
        let waits = matches!(prepared, Some(AutoHookDecision::Deferred { .. }));
        if let Some(message) = message { eprintln!("{}", waiting_text(message, monitor && waits)); }
        return Ok(code);
    }
    // Auto-park (issues.md #29): when the command is gated AND we know the
    // session, park the approval here so the refusal IS the approval request —
    // the agent doesn't have to convert it into an `action_gate` call (which
    // cost a ToolSearch round-trip on every observed conversion) and has
    // nothing to gain by rewording around the keyword (which is what 2 of 5
    // measured refusals did instead of converting). Best-effort: any failure
    // leaves `parked` None and the refusal falls back to the call-action_gate
    // wording. The command stays blocked either way.
    let gated = listed.is_some()
        || push.is_some()
        || crate::policy::tool_gate::match_keyword("Bash", &command, &keywords)
            == Some(crate::policy::tool_gate::GateMode::Gate);
    let parked = match (gated, sid.as_deref()) {
        (true, Some(session_id)) => match hook_runtime() {
            Ok(rt) => rt.block_on(park_gate(data_dir, session_id, &hook_agent(), &command)),
            Err(e) => {
                tracing::warn!(%e, "tool-gate auto-park: could not start the client");
                None
            }
        },
        _ => None,
    };
    let (code, message) = match (&listed, &push) {
        (Some(read), _) => (2, Some(listed_read_refusal(&command, read, parked.as_ref()))),
        (None, Some(why)) => (2, Some(gate_refusal_text(&command, parked.as_ref(), Some(why)))),
        (None, None) => tool_gate_exit(&command, &keywords, parked.as_ref()),
    };
    if let Some(m) = message {
        // Exit 2 = claude-code "blocking error": stops the tool call and feeds
        // stderr to the agent. The ONLY block form honored under bypass.
        let waits = parked.as_ref().is_some_and(|gate| gate.paused.is_none());
        eprintln!("{}", waiting_text(m, monitor && waits));
    }
    Ok(code)
}

/// What becomes of a line with a push whose own hook would not ask
/// (`policy::push_check`), run in the folder the hook's `payload` names.
fn push_verdict(
    data_dir: &Path,
    policy: Option<&Policy>,
    payload: &str,
    session_id: Option<&str>,
    command: &str,
) -> Option<PushVerdict> {
    let shell = payload_folder(payload).or_else(|| std::env::current_dir().ok())?;
    let session = || session_folder(data_dir, session_id?);
    push_check::check(command, &PushPlace { data_dir, policy, shell: &shell, session: &session })
}

/// The folder a hook's payload says its command runs in. Claude Code's moves
/// with the shell's `cd`; Codex's is the call's own working folder since
/// 0.166.0; before that it was the session's.
fn payload_folder(payload: &str) -> Option<PathBuf> {
    let payload: serde_json::Value = serde_json::from_str(payload).ok()?;
    payload.get("cwd")?.as_str().map(PathBuf::from)
}

/// The session's working folder, read as [`query_open_blocking`] reads.
fn session_folder(data_dir: &Path, session_id: &str) -> Option<PathBuf> {
    use sqlx::sqlite::SqliteConnectOptions;
    use sqlx::ConnectOptions;
    let db_path = crate::paths::Paths::for_data_dir(data_dir.to_path_buf()).db_path;
    let read = async {
        let mut conn = SqliteConnectOptions::new().filename(db_path).read_only(true).connect().await?;
        sqlx::query_scalar::<_, Option<String>>("SELECT working_repo_path FROM sessions WHERE id = ?")
            .bind(session_id)
            .fetch_optional(&mut conn)
            .await
    };
    hook_runtime().ok()?.block_on(read).ok()??.map(PathBuf::from)
}

/// What a Codex participant may do, as the app's roster answers it: the
/// `edit_files` grant decides, exactly as `build_command` decides claude-code's
/// permission posture from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CodexPosture {
    EditFiles,
    ReadOnly,
}

/// A Codex PreToolUse payload (the claude-code shape): the tool's name and,
/// for the shell tool, its command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CodexHookPayload {
    pub tool_name: String,
    pub command: Option<String>,
    /// Codex's `turn_id` / `tool_use_id` for the call — the turn id is the one
    /// identifier the host also sees on the run's `hook/completed`
    /// notification, so a breadcrumb record carries it (feedback #121).
    pub turn_id: Option<String>,
    pub tool_use_id: Option<String>,
}

impl CodexHookPayload {
    /// `None` when the payload is not JSON or names no tool — the caller fails
    /// closed on it. The command is taken for `Bash` only (Codex reports its
    /// shell tool under that name), trimmed, and dropped when empty.
    pub(crate) fn parse(json: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(json).ok()?;
        let tool_name = v.get("tool_name")?.as_str()?.trim().to_string();
        if tool_name.is_empty() {
            return None;
        }
        let command = (tool_name == "Bash")
            .then(|| v.get("tool_input")?.get("command")?.as_str().map(|c| c.trim().to_string()))
            .flatten()
            .filter(|c| !c.is_empty());
        let id = |key: &str| v.get(key)?.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        Some(Self { tool_name, command, turn_id: id("turn_id"), tool_use_id: id("tool_use_id") })
    }
}

/// The Codex connector's PreToolUse hook — the one enforcer of a participant's
/// posture there (`policy::read_only_rules` says why). Reads the payload,
/// asks the running app which posture the caller holds (`/hooks/posture`,
/// by `BOT_HQ_SESSION_ID` + `BOT_HQ_AGENT`, which the hook inherits from the
/// app-server's environment), then decides ([`codex_gate_decision`]).
///
/// FAIL CLOSED, the opposite of `run_tool_gate`: an unreadable payload, a
/// missing session identity, an app that is not running or does not know the
/// caller — every one is exit 2 with its reason on stderr. The claude hook can
/// fail open because the CLI's permission layer still enforces the deny list;
/// on Codex there is no second layer, so a hook that cannot decide must refuse.
fn run_codex_gate(
    data_dir: &Path,
    project: Option<&str>,
    session_id: Option<&str>,
    agent: &str,
) -> Result<i32> {
    // Feedback #121: breadcrumbs for the 30 s Codex gives this hook — written
    // before the first thing that can block, rewritten at every phase, removed
    // on exit; a kill leaves the phase it happened in for the host to report.
    let local_dir = crate::paths::Paths::for_data_dir(data_dir.to_path_buf()).local_dir;
    let mut phases = crate::policy::hook_phases::PhaseRecorder::begin(&local_dir, "codex-gate", session_id, agent);
    let code = run_codex_gate_phased(data_dir, project, session_id, agent, &mut phases);
    phases.finish();
    Ok(code)
}

fn run_codex_gate_phased(
    data_dir: &Path,
    project: Option<&str>,
    session_id: Option<&str>,
    agent: &str,
    phases: &mut crate::policy::hook_phases::PhaseRecorder,
) -> i32 {
    use std::io::Read;
    phases.enter("read-payload");
    let mut buf = String::new();
    if std::io::stdin().read_to_string(&mut buf).is_err() {
        eprintln!("bot-hq codex-gate: BLOCKED — could not read the hook payload; nothing runs until it can.");
        return 2;
    }
    phases.enter("parse-payload");
    let Some(payload) = CodexHookPayload::parse(&buf) else {
        eprintln!("bot-hq codex-gate: BLOCKED — the hook payload is not a PreToolUse call bot-hq understands; nothing runs until it is.");
        return 2;
    };
    phases.identify(payload.turn_id.as_deref(), payload.tool_use_id.as_deref(), Some(&payload.tool_name));
    let Some(session_id) = session_id else {
        eprintln!(
            "bot-hq codex-gate: BLOCKED — no BOT_HQ_SESSION_ID in this process's environment, so \
             bot-hq cannot tell which participant is calling. A Codex participant bot-hq spawned \
             always carries it; nothing runs without it."
        );
        return 2;
    };
    // The zsh `$var:x` trap first, as in the other two hooks, for every
    // posture — a trapped command is never parked, and never run mangled.
    phases.enter("shell-lint");
    if let Some(command) = payload.command.as_deref() {
        if let Some(refusal) = shell_trap_refusal(command) {
            eprintln!("{refusal}");
            return 2;
        }
    }
    phases.enter("start-runtime");
    let rt = match hook_runtime() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("bot-hq codex-gate: BLOCKED — could not start the client that asks bot-hq for your posture ({e}); nothing runs until it can.");
            return 2;
        }
    };
    phases.enter("fetch-posture");
    let (posture, line_waiting) = match rt.block_on(fetch_posture(data_dir, session_id, agent)) {
        Ok(p) => p,
        Err(reason) if reason.starts_with(POSTURE_PAUSED) => {
            eprintln!("bot-hq codex-gate: BLOCKED — {}", &reason[POSTURE_PAUSED.len()..]);
            return 2;
        }
        Err(reason) => {
            eprintln!(
                "bot-hq codex-gate: BLOCKED — {reason}. Nothing runs until bot-hq is running and \
                 knows this participant (session {session_id}, participant {agent})."
            );
            return 2;
        }
    };
    // What the edit posture needs, resolved the way `run_tool_gate` does it.
    phases.enter("resolve-policy");
    let sid = Some(session_id);
    let mut automatic_review = None;
    let mut needs_automatic_review = false;
    let mut push = None;
    let (keywords, listed, parked) = match (posture, payload.command.as_deref()) {
        (CodexPosture::EditFiles, Some(command)) => {
            let keywords = crate::policy::tool_gate::resolve_keywords(data_dir, sid);
            let policy = Policy::resolve(data_dir, project, sid).ok();
            let listed = policy.as_ref().and_then(|policy| crate::policy::data_reads::match_command(policy, command));
            phases.enter("push-check");
            push = match push_verdict(data_dir, policy.as_ref(), &buf, sid, command) {
                Some(PushVerdict::Refuse(refusal)) => {
                    eprintln!("{refusal}");
                    return 2;
                }
                Some(PushVerdict::Hold(why)) => Some(GateReason::Push(why)),
                None => None,
            };
            let gated = listed.is_some()
                || push.is_some()
                || crate::policy::tool_gate::match_keyword("Bash", command, &keywords)
                    == Some(crate::policy::tool_gate::GateMode::Gate);
            let parked = if listed.is_none() && push.is_none() && needs_auto_publication_review(command, &keywords) {
                needs_automatic_review = true;
                phases.enter("review-auto-gate");
                automatic_review = rt.block_on(review_auto_gate(data_dir, session_id, agent, command));
                None
            } else if gated {
                phases.enter("park-gate");
                rt.block_on(park_gate(data_dir, session_id, agent, command))
            } else {
                None
            };
            (keywords, listed, parked)
        }
        (CodexPosture::ReadOnly, Some(command)) => {
            let listed = Policy::resolve(data_dir, project, sid)
                .ok()
                .and_then(|policy| crate::policy::data_reads::match_command(&policy, command));
            (Vec::new(), listed, None)
        }
        _ => (Vec::new(), None, None),
    };
    phases.enter("decide");
    let command = payload.command.as_deref().unwrap_or("");
    let (code, message) = if needs_automatic_review {
        auto_review_exit(command, automatic_review.as_ref())
    } else if let (Some(why), None) = (&push, &listed) {
        (2, Some(gate_refusal_text(command, parked.as_ref(), Some(why))))
    } else {
        codex_gate_decision(posture, &payload, &keywords, listed, parked.as_ref())
    };
    if let Some(m) = message {
        eprintln!("{m}");
    }
    if code == 0 {
        // The mid-turn handoff reminder rides the same hook (B1e), on a pass
        // only: a refusal is the whole message.
        phases.enter("handoff-reminder");
        let mut parts: Vec<_> = handoff_due_text(data_dir, sid, agent).into_iter().collect();
        if line_waiting {
            if let Ok(v) = serde_json::from_str(&buf) {
                if let Some(turn) = main_call_id(&v, "turn_id") {
                    rt.block_on(append_pressing_lines(data_dir, session_id, agent, HookCall::Codex(turn), &mut parts));
                }
            }
        }
        print_tool_context(parts);
    }
    code
}

/// The Codex gate's decision table, pure. Read-only: a file-editing tool, a
/// Bash line that RUNS a denied git/gh form, or a listed data read → 2 with
/// the reason; anything else passes silently. Edit-capable: the Tool Gate's
/// own decision on a Bash line (listed read first, then keywords), every other
/// tool passes. The `parked` gate, when the caller managed to park, changes
/// the wording the agent reads, never the decision.
pub(crate) fn codex_gate_decision(
    posture: CodexPosture,
    payload: &CodexHookPayload,
    keywords: &[crate::policy::tool_gate::GatedKeyword],
    listed: Option<crate::policy::data_reads::DataRead>,
    parked: Option<&ParkedGate>,
) -> (i32, Option<String>) {
    use crate::policy::read_only_rules::{command_denial, tool_denial};
    match posture {
        CodexPosture::ReadOnly => {
            if let Some(denial) = tool_denial(&payload.tool_name) {
                return (
                    2,
                    Some(format!(
                        "bot-hq codex-gate: BLOCKED — a read-only role may not use {} (it holds no \
                         edit_files capability). Say what you would change in the channel; the \
                         executor applies it.",
                        denial.rule
                    )),
                );
            }
            let Some(command) = payload.command.as_deref() else {
                return (0, None);
            };
            if let Some(denial) = command_denial(command) {
                // A kind with a read that passes says which one does.
                if let Some(hint) = &denial.hint {
                    return (2, Some(format!("bot-hq codex-gate: BLOCKED for a read-only role — `{}`. {hint}", denial.command)));
                }
                return (
                    2,
                    Some(format!(
                        "bot-hq codex-gate: BLOCKED — `{}` runs `{}`, which a read-only role may not \
                         (no edit_files capability): no commits, pushes, branch or tree mutations, \
                         and no gh writes. Reads (`git status`, `git log`, `gh pr view`, …) pass. \
                         Say what you would change in the channel; the executor applies it.",
                        denial.command, denial.rule
                    )),
                );
            }
            if let Some(read) = listed {
                return (
                    2,
                    Some(format!(
                        "A LISTED {kind} read (a stop, NOT an error): `{command}` runs the project's \
                         {kind} list entry `{entry}`, so it needs the user's approval. Use your \
                         `read_gate` tool with this command — it parks it for the user, marked as \
                         your read. Do NOT rewrite it to get around the list.",
                        kind = read.kind.label(),
                        entry = read.entry
                    )),
                );
            }
            (0, None)
        }
        CodexPosture::EditFiles => {
            let Some(command) = payload.command.as_deref() else {
                return (0, None);
            };
            match &listed {
                Some(read) => (2, Some(listed_read_refusal(command, read, parked))),
                None => tool_gate_exit(command, keywords, parked),
            }
        }
    }
}

/// The mark on a posture refusal that means the session is paused (#216 A3).
const POSTURE_PAUSED: &str = "paused: ";

/// `POST /hooks/posture` on the running app: which posture the caller holds.
/// `Err(reason)` on every failure — the caller refuses with it.
async fn fetch_posture(data_dir: &Path, session_id: &str, agent: &str) -> Result<(CodexPosture, bool), String> {
    let Some(addr) = crate::paths::read_signaling_addr(data_dir) else {
        return Err("bot-hq is not running (no signaling address in the data dir)".to_string());
    };
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| format!("could not build the client that asks bot-hq ({e})"))?;
    let body = serde_json::json!({ "session_id": session_id, "agent": agent }).to_string();
    let resp = with_hook_token(client.post(format!("http://{addr}/hooks/posture")), data_dir)
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| format!("bot-hq is not running or did not answer ({e})"))?;
    let status = resp.status();
    let txt = resp.text().await.unwrap_or_default();
    classify_posture_response(status, &txt)
}

/// Map a `(status, body)` from `/hooks/posture` onto a posture. Pure, so the
/// mapping is testable without HTTP. Only a 2xx carrying `edit_files` as a
/// bool answers; anything else is a reason to refuse.
fn classify_posture_response(status: reqwest::StatusCode, body: &str) -> Result<(CodexPosture, bool), String> {
    if status == reqwest::StatusCode::LOCKED {
        return Err(format!("{POSTURE_PAUSED}{}", body.trim()));
    }
    if !status.is_success() {
        return Err(format!(
            "bot-hq would not say which posture this participant holds ({}: {})",
            status.as_u16(),
            body.trim()
        ));
    }
    let v: serde_json::Value = serde_json::from_str(body)
        .map_err(|_| "bot-hq's posture answer was not JSON".to_string())?;
    let waiting = v["line_waiting"].as_bool().unwrap_or(false);
    match v.get("edit_files").and_then(|b| b.as_bool()) {
        Some(true) => Ok((CodexPosture::EditFiles, waiting)),
        Some(false) => Ok((CodexPosture::ReadOnly, waiting)),
        None => Err("bot-hq's posture answer carried no edit_files".to_string()),
    }
}

/// The read-only posture's PreToolUse Bash hook (feedback #96): the zsh
/// `$var:x` lint, the private paths, the project's listed reads and, with
/// `read_only`, the git and `gh` changes of `read_only_rules::claude_denial`
/// (the read-only gate refuses those for a participant that has it). Not
/// `tool-gate`: a role that cannot edit is not subject to the Tool Gate's
/// keywords, and could not route a refusal to `action_gate` anyway. The trap
/// itself is the reviewer's most of all —
/// #96 was filed by one, after a `git show "$c:path"` loop printed nothing
/// and nearly became "the setting did not exist".
///
/// **A pass exits 0 and prints NOTHING** (EYES, s-3158eb35): a printed
/// `allow` decision would skip claude-code's permission layer, and that layer
/// is what enforces the reviewer's deny list. Fail-open on any read error.
fn run_shell_lint(data_dir: &Path, session_id: Option<&str>, read_only: bool) -> Result<i32> {
    use std::io::Read;
    let mut buf = String::new();
    if std::io::stdin().read_to_string(&mut buf).is_err() {
        return Ok(0);
    }
    let Some(command) = parse_pretool_command(&buf) else {
        return Ok(0);
    };
    if let Some(refusal) = shell_trap_refusal(&command) {
        // Exit 2 = claude-code's blocking error, its stderr fed to the
        // agent — the form honored in every permission mode.
        eprintln!("{refusal}");
        return Ok(2);
    }
    if let Some(refusal) = private_path_refusal_for(&buf, &command, data_dir, false) {
        eprintln!("{refusal}");
        return Ok(2);
    }
    if let Some(denial) = crate::policy::read_only_rules::claude_denial(&command, false).filter(|_| read_only) {
        eprintln!("{}", blocked_text(denial));
        return Ok(2);
    }
    // Group K (tray `ef8fe5de`): a listed production or staging read in the
    // reviewer's own Bash is refused and pointed at its approval path.
    let listed = Policy::resolve(data_dir, None, session_id)
        .ok()
        .and_then(|policy| crate::policy::data_reads::match_command(&policy, &command));
    if let Some(read) = listed {
        eprintln!(
            "A LISTED {kind} read (a stop, NOT an error): `{command}` runs the project's {kind} \
             list entry `{entry}`, so it needs the user's approval. Use your `read_gate` tool \
             with this command — it parks it for the user, marked as your read. Do NOT rewrite \
             it to get around the list.",
            kind = read.kind.label(),
            entry = read.entry
        );
        return Ok(2);
    }
    Ok(0)
}

/// The hook that decides, for a Claude participant that may not edit, on `gh`,
/// `git stash` and `git apply`, and that refuses the rest of the deny list in
/// the spellings claude-code's bans do not see
/// (`read_only_rules::claude_denial`). A pass exits 0 and prints nothing, as
/// [`run_shell_lint`] says. What it cannot read it refuses: no whole ban
/// stands behind it (`agents::spawn::read_only_gate_hook`).
fn run_read_only_gate() -> i32 {
    use std::io::Read;
    let mut payload = String::new();
    let read = std::io::stdin().read_to_string(&mut payload).is_ok();
    match read_only_gate_refusal(if read { &payload } else { "" }) {
        Some(refusal) => {
            eprintln!("{refusal}");
            2
        }
        None => 0,
    }
}

/// [`run_read_only_gate`]'s answer to a payload. The tool's name does not
/// matter: whatever carries a shell command is judged by it. The one call that
/// may come without is Monitor's, which can watch a socket and runs no shell.
fn read_only_gate_refusal(payload: &str) -> Option<String> {
    let payload: Option<serde_json::Value> = serde_json::from_str(payload).ok();
    let input = payload.as_ref().and_then(|p| p.get("tool_input")?.as_object());
    let monitor = payload.as_ref().is_some_and(|p| p.get("tool_name").is_some_and(|name| name == "Monitor"));
    if monitor && input.is_some_and(|input| input.contains_key("ws") && !input.contains_key("command")) {
        return None;
    }
    let command = input.and_then(|input| input.get("command")?.as_str());
    let Some(command) = command else {
        return Some(UNREADABLE_CALL.to_string());
    };
    crate::policy::read_only_rules::claude_denial(command, true).map(blocked_text)
}

fn blocked_text(denial: crate::policy::read_only_rules::Denial) -> String {
    let says = denial.hint.unwrap_or_else(|| {
        format!("A role that may not edit runs no `{}`, however it is written. Ask the participant that may edit.", denial.rule)
    });
    format!("BLOCKED: `{}`. {says}", denial.command)
}

/// The zsh trap's refusal for an agent's Bash `command` — `None` unless the
/// agent's shell is zsh and the command carries `$name:` before a modifier
/// letter (`policy::shell_lint`). Under bash the same text is literal.
fn shell_trap_refusal(command: &str) -> Option<String> {
    use crate::policy::shell_lint;
    if !shell_lint::agent_shell_is_zsh_here() {
        return None;
    }
    let trap = shell_lint::check(command)?;
    Some(shell_lint::refusal(command, &trap))
}

/// Pure decision for a parsed Bash `command` against the global keyword list
/// (`tool_gate::match_keyword`). `gate` blocks; outward `auto_allow` needs a host-confirmed disposition.
/// Other auto-allowed/unmatched commands pass silently.
/// Split from stdin handling so the gate decision is unit-testable.
fn tool_gate_exit(
    command: &str,
    keywords: &[crate::policy::tool_gate::GatedKeyword],
    parked: Option<&ParkedGate>,
) -> (i32, Option<String>) {
    use crate::policy::tool_gate::GateMode;
    match crate::policy::tool_gate::match_keyword("Bash", command, keywords) {
        Some(GateMode::AutoAllow) if crate::signaling::is_outward(command) => auto_review_exit(command, None),
        Some(GateMode::Gate) => {
            let why = crate::policy::tool_gate::gate_reason("Bash", command, keywords);
            (2, Some(gate_refusal_text(command, parked, why.as_ref())))
        }
        // Non-outward auto_allow or no match → allow the direct Bash call.
        _ => (0, None),
    }
}

fn needs_auto_publication_review(
    command: &str,
    keywords: &[crate::policy::tool_gate::GatedKeyword],
) -> bool {
    crate::policy::tool_gate::match_keyword("Bash", command, keywords)
        == Some(crate::policy::tool_gate::GateMode::AutoAllow)
        && crate::signaling::is_outward(command)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AutoHookDecision {
    Allow,
    Deferred {
        gate: ParkedGate,
        approval_required: bool,
        claimed: bool,
    },
    Held(String),
}

fn auto_review_exit(command: &str, decision: Option<&AutoHookDecision>) -> (i32, Option<String>) {
    let message = match decision {
        Some(AutoHookDecision::Allow) => return (0, None),
        Some(AutoHookDecision::Deferred { gate, approval_required: true, .. }) => gate_refusal_text(command, Some(gate), None),
        Some(AutoHookDecision::Deferred { gate, claimed, .. }) => format!(
            "{} under auto_allow (gate_id: {}). No user approval card is required. The host owns execution and returns its result. \
             End your turn without a halt so review can proceed (a halt keeps the reviewer from its turn). Do NOT call \
             action_gate or post its body again, and do NOT re-issue the command unless a row of bot-hq's asks for it. \
             gate_status(\"{}\") reports the current state.",
            if *claimed { "The identical automatic run was already claimed" } else { "QUEUED for the reviewer's read, then automatic execution" },
            gate.gate_id, gate.gate_id,
        ),
        Some(AutoHookDecision::Held(reason)) => format!("Automatic publication held: {reason}. Check gate_history before retrying; do not bypass review."),
        None => "Automatic publication BLOCKED: bot-hq could not confirm the review request. Check gate_history for an existing request before retrying; do not assume nothing was queued or re-issue blindly.".into(),
    };
    (2, Some(message))
}

/// The refusal for a command that runs one of the project's listed data reads
/// (group K). Its own wording: the publish shape's "OUTWARD" lines would be
/// wrong, and the card the user sees says the same thing.
fn listed_read_refusal(
    command: &str,
    read: &crate::policy::data_reads::DataRead,
    parked: Option<&ParkedGate>,
) -> String {
    if let Some(paused) = parked.and_then(|g| g.paused.as_deref()) {
        return format!("NOT RUN and nothing parked: `{command}`. {paused}");
    }
    let (kind, entry) = (read.kind.label(), read.entry.as_str());
    let head = format!(
        "A LISTED {kind} read (a stop, NOT an error): `{command}` runs the project's {kind} list \
         entry `{entry}`, so it needs the user's approval — after the reviewer reads it."
    );
    let next = match parked {
        Some(gate) if gate.queued => format!(
            "bot-hq has QUEUED it for the reviewer (gate_id: {}); once they have read it, it parks for \
             the user on its own. End your turn without a halt so review can proceed (a halt keeps the \
             reviewer from its turn). Do NOT call action_gate, and do NOT re-issue it unless a row of \
             bot-hq's asks for it; gate_status(\"{}\") reports its state.",
            gate.gate_id, gate.gate_id
        ),
        Some(gate) => format!(
            "bot-hq has PARKED it for the user's approval (gate_id: {}). Do NOT call action_gate \
             and do NOT re-issue it; gate_status(\"{}\") reports its state.",
            gate.gate_id, gate.gate_id
        ),
        None => format!(
            "Call the `action_gate` tool with command=\"{command}\" (add `approve_after` if it \
             depends on an earlier step): it parks for the user's approval, after the reviewer \
             reads it."
        ),
    };
    format!(
        "{head}\n{next}\nDo NOT rewrite the command to get around the list — the list IS the \
         user's rule, and routing around it silently is the failure it exists to stop."
    )
}

/// The refusal an agent reads. Two shapes, one shared spine.
///
/// When the hook managed to auto-park, the approval is ALREADY queued, so the
/// text's job is to stop the agent doing anything at all — no `action_gate`
/// call (that would be a second, redundant park), no retry, no reword. When
/// parking failed (app not running, no session, a non-2xx), it degrades to the
/// original wording: convert it yourself.
///
/// Both shapes carry the command verbatim and the anti-rewording clause, which
/// exists because 2 of the 5 measured Aug 4–5 refusals were answered by
/// rephrasing around the keyword rather than by routing the command.
fn gate_refusal_text(
    command: &str,
    parked: Option<&ParkedGate>,
    why: Option<&GateReason>,
) -> String {
    // F6 (feedback #29): say WHAT matched and WHERE, so a data-string hit —
    // a destructive literal inside a grep pattern — is recognisable at a
    // glance by the agent and by the user reading the card.
    if let Some(paused) = parked.and_then(|g| g.paused.as_deref()) {
        return format!("NOT RUN and nothing parked: `{command}`. {paused}");
    }
    let why_line = why
        .map(|w| format!(" ({}).", w.describe()))
        .unwrap_or_else(|| ".".to_string());
    let no_dodging = "Do NOT rewrite the command to get around the gated keyword — \
         splitting it up, swapping the gated form for an equivalent one (e.g. \
         `rm -rf` → `rm -f` + `rmdir`), or moving it into a script or a \
         here-doc. The gate IS the user's decision point; routing around it \
         silently is the failure this message exists to prevent, and it has \
         happened. If the gate is wrong for this command, say so and ask — \
         don't dodge it.";
    match parked {
        // 0080: an outward publish the reviewer has not read yet is QUEUED, not
        // parked — the agent must neither call `action_gate` nor post the body.
        Some(gate) if gate.queued => {
            let lead = if gate.existing {
                "an identical outward command was ALREADY queued for review"
            } else {
                "bot-hq has QUEUED it for the reviewer"
            };
            format!(
                "QUEUED for review (a Tool Gate stop, NOT an error): `{command}`{why_line}\n\
                 This is an OUTWARD publish and the reviewer has not read its content yet \
                 — {lead} (gate_id: {}). bot-hq posted the body to the channel and \
                 summoned the reviewer; once they have read it the gate parks for the user's \
                 approval on its own, unless they file a blocking finding (then it is \
                 withdrawn and a system row says so). Do NOT call `action_gate`. {} \
                 `gate_status(\"{}\")` reports its state.{}\n\
                 {no_dodging}",
                gate.gate_id,
                crate::signaling::QUEUED_WHAT_NOW,
                gate.gate_id,
                gate.note.as_deref().map(|note| format!(" {note}")).unwrap_or_default()
            )
        }
        Some(gate) => {
            let lead = if gate.existing {
                "an identical command was ALREADY awaiting the user's approval"
            } else {
                "bot-hq has PARKED it for the user's approval"
            };
            // A `gh api` GET is ungated only as the SOLE command of the line
            // (feedback #83); joined with anything else it parks — and the
            // park halts the session, which an AFK user cannot answer. Said
            // here because the agent's reflex was to write another joined
            // line (feedback #107, s-0a3813c2: two such parks, one of them a
            // 75-minute stall).
            let joined_get = matches!(why, Some(GateReason::Keyword(hit)) if hit.keyword.eq_ignore_ascii_case("gh api"))
                && command.contains("gh api")
                && !crate::signaling::is_gh_api_read(command)
                && (command.contains(';') || command.contains("&&") || command.contains("||"));
            let joined_hint = if joined_get {
                " A pure `gh api` GET runs ungated only as the SOLE command of the line — this line joined it with other commands, which is why it parked; next time give it a line of its own."
            } else {
                ""
            };
            format!(
                "PARKED for the user's approval (a Tool Gate stop, NOT an error): `{command}`{why_line}\n\
                 You do not need to do anything to queue it — {lead} \
                 (gate_id: {}).\n\
                 Do NOT call `action_gate` for this command; it is already \
                 queued. On approve, bot-hq runs it in your working repo and the \
                 output arrives as an out-of-band message; on reject you get a \
                 rejection notice. If you need the current state before \
                 continuing, call gate_status(\"{}\") — never re-issue the \
                 command or assume it ran. A pending gate HALTS the session until \
                 the user answers; if you no longer need this command, \
                 withdraw_question(\"{}\") unparks your own gate and the session \
                 goes on.{joined_hint}\n\
                 {no_dodging}",
                gate.gate_id, gate.gate_id, gate.gate_id
            )
        }
        None => format!(
            "STOPPED by the bot-hq Tool Gate (normal control flow, NOT a fault): `{command}`{why_line}\n\
             This command needs the USER'S APPROVAL — not a different command. \
             Call the `action_gate` MCP tool with command=\"{command}\". bot-hq \
             will surface an Approve/Reject prompt to the user and, on approve, \
             run the command in your working repo and return its output \
             out-of-band.\n\
             {no_dodging}"
        ),
    }
}

/// A gate the PreToolUse hook parked on the agent's behalf.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParkedGate {
    gate_id: String,
    /// The command was already pending approval — the app deduped rather than
    /// stacking a second card.
    existing: bool,
    /// 0080: the row is QUEUED for the reviewer, not parked for the user — an
    /// outward publish whose body the reviewer has not read yet.
    queued: bool,
    /// What the app adds about a queued gate: its reviewer is stalled (#173).
    note: Option<String>,
    /// #216 A3: nothing was parked because the session is paused; the
    /// app's text says so, and the refusal is that text alone.
    paused: Option<String>,
}

/// POST `/hooks/tool-gate` on the running app to park the blocked command.
/// `None` on every failure (app not running, connect/timeout, non-2xx,
/// unparseable body) — the caller then falls back to the call-`action_gate`
/// wording, so a miss costs convenience and never safety.
///
/// Short timeout, unlike `decide_push`'s 1800s: parking returns immediately
/// (the user's pick arrives out-of-band later), so a wedged app must not stall
/// every gated Bash call the agent makes.
pub(crate) async fn park_gate(
    data_dir: &Path,
    session_id: &str,
    agent: &str,
    command: &str,
) -> Option<ParkedGate> {
    let (status, text) = request_gate(data_dir, session_id, agent, command, false).await?;
    classify_park_response(status, &text)
}

async fn review_auto_gate(
    data_dir: &Path,
    session_id: &str,
    agent: &str,
    command: &str,
) -> Option<AutoHookDecision> {
    let (status, body) = request_gate(data_dir, session_id, agent, command, true).await?;
    if !status.is_success() {
        return Some(AutoHookDecision::Held(
            crate::policy::secret_scan::redact(&body)
                .chars()
                .take(1500)
                .collect(),
        ));
    }
    classify_auto_review_response(status, &body)
}

fn classify_auto_review_response(
    status: reqwest::StatusCode,
    body: &str,
) -> Option<AutoHookDecision> {
    if !status.is_success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    if v.get("allow").and_then(|v| v.as_bool()) == Some(true) {
        return v
            .get("gate_id")
            .is_none()
            .then_some(AutoHookDecision::Allow);
    }
    let gate = classify_park_response(status, body)?;
    Some(AutoHookDecision::Deferred {
        gate,
        approval_required: v
            .get("approval_required")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
        claimed: v.get("claimed").and_then(|v| v.as_bool()).unwrap_or(false),
    })
}

async fn request_gate(data_dir: &Path, session_id: &str, agent: &str, command: &str, auto_review: bool) -> Option<(reqwest::StatusCode, String)> {
    let addr = crate::paths::read_signaling_addr(data_dir)?;
    let mut body = serde_json::json!({
        "session_id": session_id,
        "agent": agent,
        "command": command,
    });
    if auto_review { body["review_auto_allow"] = true.into(); }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .ok()?;
    let resp = match with_hook_token(client.post(format!("http://{addr}/hooks/tool-gate")), data_dir)
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(%e, "tool-gate auto-park request failed");
            return None;
        }
    };
    let status = resp.status();
    let txt = resp.text().await.ok()?;
    if !status.is_success() {
        // The 401 text names the fix (rebuild a stale hook binary); keep it in
        // the log since the agent only ever sees the call-`action_gate` fallback.
        tracing::warn!(status = status.as_u16(), body = %txt.trim(), "tool-gate auto-park refused");
    }
    Some((status, txt))
}

/// Attach this launch's hook secret (`<data_dir>/.local/hook-token`) to a
/// `/hooks/*` request. No file → no header, and the SERVER decides: an app that
/// never wrote one (an older build) enforces nothing; one that did refuses
/// with a 401 whose text names the fix. The client never blocks on the file's
/// absence — a human commit with the app closed must keep working exactly as
/// it did (`check_findings_gate` fails open for the same reason).
fn with_hook_token(req: reqwest::RequestBuilder, data_dir: &Path) -> reqwest::RequestBuilder {
    match crate::paths::read_hook_token(data_dir) {
        Some(token) => req.header(crate::signaling::HOOK_TOKEN_HEADER, token),
        None => req,
    }
}

/// Map a `(status, body)` from `/hooks/tool-gate` onto a parked gate. Pure, so
/// the mapping is testable without HTTP (the `classify_push_response` pattern).
/// `Some` ONLY for a 2xx carrying a non-empty `gate_id` — anything else means
/// we cannot promise the agent a gate exists, and promising one that doesn't
/// would strand the command with nobody asked.
fn classify_park_response(status: reqwest::StatusCode, body: &str) -> Option<ParkedGate> {
    if status == reqwest::StatusCode::LOCKED {
        return Some(ParkedGate { gate_id: String::new(), existing: false, queued: false, note: None, paused: Some(body.trim().to_string()) });
    }
    if !status.is_success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let gate_id = v.get("gate_id")?.as_str()?.trim().to_string();
    if gate_id.is_empty() {
        return None;
    }
    Some(ParkedGate {
        gate_id,
        existing: v.get("existing").and_then(|e| e.as_bool()).unwrap_or(false),
        queued: v.get("queued").and_then(|q| q.as_bool()).unwrap_or(false),
        note: v.get("note").and_then(|n| n.as_str()).map(str::to_string),
        paused: None,
    })
}

/// The private-path refusal for a Bash PreToolUse payload `json` whose
/// command is `command`: the current folder from the payload's `cwd`, the
/// folder the participant was started in from Claude Code's
/// `CLAUDE_PROJECT_DIR` (a place key files are private under, #236), the home
/// folder, and the data folder this hook was given. `edits`: whether who runs
/// the command has an edit tool.
fn private_path_refusal_for(json: &str, command: &str, data_dir: &Path, edits: bool) -> Option<String> {
    let cwd = serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|v| v.get("cwd").and_then(|c| c.as_str()).map(PathBuf::from));
    let home = crate::paths::home_dir().ok();
    let root = std::env::var_os("CLAUDE_PROJECT_DIR").filter(|r| !r.is_empty()).map(PathBuf::from).filter(|r| r.is_absolute());
    crate::policy::private_path::private_path_refusal(command, cwd.as_deref(), home.as_deref(), Some(data_dir), root.as_deref(), edits)
}

/// `policy-check private-path`: read a Bash PreToolUse payload on stdin and
/// refuse (exit 2, the reason on stderr) a command the private-path check
/// refuses. Anything it cannot read passes: Claude Code's own rules still
/// stand behind it.
fn run_private_path(data_dir: &Path) -> i32 {
    use std::io::Read;
    let mut buf = String::new();
    if std::io::stdin().read_to_string(&mut buf).is_err() {
        return 0;
    }
    let Some(command) = parse_pretool_command(&buf) else { return 0 };
    match private_path_refusal_for(&buf, &command, data_dir, true) {
        Some(refusal) => {
            eprintln!("{refusal}");
            2
        }
        None => 0,
    }
}

/// A shell command that claude-code is about to run.
struct ShellCall {
    command: String,
    /// The Monitor tool runs it: in the background, a turn per line it prints.
    monitor: bool,
}

/// A payload that is no PreToolUse call, or a shell call without its command.
struct UnreadableCall;

const UNREADABLE_CALL: &str = "bot-hq could not read this call's command, so it is refused. Try it once more.";

/// The shell call of a claude-code PreToolUse payload. `None` for a tool that
/// runs no shell (a Monitor call that watches a socket is one) and for an
/// empty command.
fn pretool_shell_call(json: &str) -> Result<Option<ShellCall>, UnreadableCall> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|_| UnreadableCall)?;
    let monitor = match v.get("tool_name").and_then(|name| name.as_str()) {
        Some("Bash") => false,
        Some("Monitor") => true,
        Some(_) => return Ok(None),
        None => return Err(UnreadableCall),
    };
    let input = v.get("tool_input").ok_or(UnreadableCall)?;
    if monitor && input.get("ws").is_some() && input.get("command").is_none() {
        return Ok(None);
    }
    let command = input.get("command").and_then(|command| command.as_str()).ok_or(UnreadableCall)?.trim();
    Ok((!command.is_empty()).then(|| ShellCall { command: command.to_string(), monitor }))
}

/// Its command, for a hook that lets pass what it cannot read.
fn parse_pretool_command(json: &str) -> Option<String> {
    pretool_shell_call(json).ok().flatten().map(|call| call.command)
}

/// `message` for a call that waits, with what becomes of a Monitor call: its
/// lines would have started turns, and bot-hq's own run starts none.
fn waiting_text(message: String, monitor: bool) -> String {
    if !monitor {
        return message;
    }
    let bound = crate::policy::tool_gate::DEFAULT_TIMEOUT.as_secs();
    format!(
        "{message}\nThis was a Monitor call. When it may run, bot-hq runs it once as an ordinary command, for at most \
         {bound} s, and returns its output at the end."
    )
}

/// Install bot-hq hooks into `<working_repo>/.git/hooks/`. Idempotent.
///
/// - If a hook file doesn't exist, write a fresh one.
/// - If a hook exists and contains [`MANAGED_MARKER`], rewrite (we own it).
/// - If a hook exists WITHOUT the marker, leave it untouched and write a
///   side-by-side `<hook>.bot-hq` file so the user/admin can wire it in
///   manually. (We don't clobber husky/pre-commit-framework setups.)
pub fn install_hooks(
    working_repo: &Path,
    data_dir: &Path,
    project: Option<&str>,
) -> Result<HookInstallReport> {
    let git_marker = working_repo.join(".git");
    let hooks_dir = if git_marker.is_dir() {
        git_marker.join("hooks")
    } else if git_marker.is_file() {
        // Linked worktree: `.git` is a FILE pointing at the common git dir,
        // and git reads hooks from the SHARED common hooks dir (or
        // core.hooksPath). Resolve through git so the write lands where git
        // will actually look — a `.git/hooks` join here would silently
        // install nothing enforcement-wise.
        match resolve_hooks_dir(working_repo) {
            Some(d) => d,
            None => return Ok(HookInstallReport::not_a_git_repo()),
        }
    } else {
        return Ok(HookInstallReport::not_a_git_repo());
    };
    std::fs::create_dir_all(&hooks_dir)
        .with_context(|| format!("creating hooks dir at {}", hooks_dir.display()))?;
    // The boundary probe goes in place BEFORE the hooks that read it (#217
    // C2b-2): a hook that finds no probe takes its strict path. Not written,
    // nothing is installed.
    crate::policy::hook_trust::ensure_probe(data_dir)
        .context("writing the hooks' boundary probe before installing them")?;

    let bot_hq_bin = std::env::current_exe()
        .context("locating current bot-hq binary")?
        .display()
        .to_string();

    let mut report = HookInstallReport::default();
    for kind in [
        HookKind::CommitMsg,
        HookKind::PreCommit,
        HookKind::PostCommit,
        HookKind::PrePush,
    ] {
        let body = render_hook_body(kind, &bot_hq_bin, data_dir, project);
        let outcome = write_hook(&hooks_dir, kind, &body)?;
        match outcome {
            WriteOutcome::Installed => report.installed.push(kind.filename().into()),
            WriteOutcome::Updated => report.updated.push(kind.filename().into()),
            WriteOutcome::Sidecar => report.sidecar.push(kind.filename().into()),
            WriteOutcome::Unchanged => report.unchanged.push(kind.filename().into()),
        }
    }
    Ok(report)
}

/// Where git actually reads hooks for this checkout — `git rev-parse
/// --git-path hooks` honors linked worktrees (shared common dir) AND
/// `core.hooksPath`. Relative output is anchored at the repo. None when git
/// is missing or the dir isn't a repo.
fn resolve_hooks_dir(working_repo: &Path) -> Option<PathBuf> {
    // Plain git on purpose: this asks WHERE the hooks live, and the hardened
    // form's `core.hooksPath` override would answer with its own decoy.
    // `rev-parse` runs no config-named program, so nothing is lost.
    let out = crate::process::command("git")
        .arg("-C")
        .arg(working_repo)
        .args(["rev-parse", "--git-path", "hooks"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8(out.stdout).ok()?;
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let p = PathBuf::from(raw);
    Some(if p.is_absolute() {
        p
    } else {
        working_repo.join(p)
    })
}

#[derive(Debug, Default, Clone)]
pub struct HookInstallReport {
    pub installed: Vec<String>,
    pub updated: Vec<String>,
    pub sidecar: Vec<String>,
    pub unchanged: Vec<String>,
    pub not_a_git_repo: bool,
}

impl HookInstallReport {
    fn not_a_git_repo() -> Self {
        Self {
            not_a_git_repo: true,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum HookKind {
    CommitMsg,
    PreCommit,
    PostCommit,
    PrePush,
}

impl HookKind {
    /// The git hook filename. By design this doubles as the `policy-check`
    /// subcommand name the hook body invokes (`bot-hq policy-check <name>`),
    /// so there's one canonical string per kind.
    fn filename(self) -> &'static str {
        match self {
            HookKind::CommitMsg => "commit-msg",
            HookKind::PreCommit => "pre-commit",
            HookKind::PostCommit => "post-commit",
            HookKind::PrePush => "pre-push",
        }
    }
    /// commit-msg gets the message file path passed as $1 from git; pre-push
    /// gets the remote NAME as $1 (its URL as $2 is not forwarded) — the app
    /// rebuilds a late-approved push over that name (round 12). Others receive
    /// no positional args.
    fn passes_dollar_one(self) -> bool {
        matches!(self, HookKind::CommitMsg | HookKind::PrePush)
    }
}

#[derive(Debug, Clone, Copy)]
enum WriteOutcome {
    Installed, // file didn't exist; we wrote a fresh hook
    Updated,   // file existed AND was ours (marker present); rewrote
    Sidecar,   // file existed WITHOUT marker; we wrote <name>.bot-hq instead
    Unchanged, // file content was identical to what we'd write
}

fn write_hook(hooks_dir: &Path, kind: HookKind, body: &str) -> Result<WriteOutcome> {
    let path = hooks_dir.join(kind.filename());
    if !path.exists() {
        write_executable(&path, body)?;
        return Ok(WriteOutcome::Installed);
    }
    let existing = std::fs::read_to_string(&path)
        .with_context(|| format!("reading existing hook {}", path.display()))?;
    if existing.contains(MANAGED_MARKER) {
        if existing == body {
            // Unchanged CONTENT is not an unchanged hook: git runs a hook only
            // when it is executable and says nothing otherwise, and
            // `write_executable` writes then chmods in two steps, so a hook
            // that lost its bit stayed silently off while every later install
            // reported it unchanged (round 11). Re-assert the mode.
            ensure_executable(&path)?;
            return Ok(WriteOutcome::Unchanged);
        }
        write_executable(&path, body)?;
        return Ok(WriteOutcome::Updated);
    }
    // Foreign hook present — don't clobber. Drop a sidecar.
    let sidecar = hooks_dir.join(format!("{}.bot-hq", kind.filename()));
    write_executable(&sidecar, body)?;
    Ok(WriteOutcome::Sidecar)
}

fn write_executable(path: &Path, body: &str) -> Result<()> {
    std::fs::write(path, body).with_context(|| format!("writing hook {}", path.display()))?;
    ensure_executable(path)
}

/// `chmod 0755` unless the file already carries an executable bit. Split out
/// of `write_executable` so an unchanged hook can be re-armed without a rewrite.
fn ensure_executable(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)
            .with_context(|| format!("reading hook mode {}", path.display()))?
            .permissions();
        if perms.mode() & 0o111 == 0 {
            perms.set_mode(0o755);
            std::fs::set_permissions(path, perms)
                .with_context(|| format!("marking hook executable {}", path.display()))?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn render_hook_body(
    kind: HookKind,
    bot_hq_bin: &str,
    data_dir: &Path,
    project: Option<&str>,
) -> String {
    // The hook runs through `sh` — on Windows that's Git-for-Windows' bundled
    // MSYS2 shell, which execs a native path written with forward slashes
    // (backslashes are escapes); double-quote it for spaces. On Unix the path
    // gets the same single-quoting as `--data-dir` — an install under a path
    // with a space (`/Applications/My Tools/…`) or a shell metacharacter
    // otherwise breaks every hook with "not found", and `shell_quote` passes
    // the common metacharacter-free path through byte-identical. The
    // `--data-dir` arg stays single-quoted with its native separators — it's
    // passed literally to bot-hq, which parses Windows paths fine.
    let bin_for_sh = if cfg!(windows) {
        format!("\"{}\"", bot_hq_bin.replace('\\', "/"))
    } else {
        shell_quote(bot_hq_bin)
    };
    let mut cmd = format!(
        "{bin_for_sh} policy-check {sub} --data-dir {dd}",
        sub = kind.filename(),
        dd = shell_quote(&data_dir.display().to_string())
    );
    if let Some(p) = project {
        cmd.push_str(&format!(" --project {}", shell_quote(p)));
    }
    // commit-msg gets $1 = path to message file. Forward it.
    let tail = if kind.passes_dollar_one() {
        " \"$1\""
    } else {
        ""
    };
    format!(
        "#!/bin/sh\n\
         {marker}\n\
         # Do NOT edit by hand — bot-hq rewrites this file when policy changes.\n\
         # Generated for: {project}\n\
         exec {cmd}{tail}\n",
        marker = MANAGED_MARKER,
        project = project.unwrap_or("<none>"),
    )
}

/// Whether `hook` is a `pre-push` of [`install_hooks`]' that asks with the
/// policies of `data_dir`: the file itself, or the one written beside a
/// project's own hook when that one runs it.
pub(crate) fn is_own_push_hook(hook: &Path, data_dir: &Path) -> bool {
    // git passes over a hook that is not executable.
    let read = |path: &Path| std::fs::read_to_string(path).ok().filter(|_| is_executable(path));
    let Some(body) = read(hook) else { return false };
    if asks_with(&body, data_dir) {
        return true;
    }
    let beside = format!("{}.bot-hq", HookKind::PrePush.filename());
    body.lines().any(|line| !line.trim_start().starts_with('#') && line.contains(&beside))
        && read(&hook.with_file_name(&beside)).is_some_and(|body| asks_with(&body, data_dir))
}

/// Whether `body` is a [`render_hook_body`] for `data_dir` whose program is
/// still there. The first line that is no comment decides.
fn asks_with(body: &str, data_dir: &Path) -> bool {
    if !body.contains(MANAGED_MARKER) {
        return false;
    }
    let line = body.lines().find(|line| !line.starts_with('#') && !line.trim().is_empty()).unwrap_or_default();
    let between = format!(" policy-check {} --data-dir ", HookKind::PrePush.filename());
    let Some((program, rest)) = line.strip_prefix("exec ").and_then(|line| line.split_once(&between)) else {
        return false;
    };
    let program = program.trim_matches(['\'', '"']).replace("'\\''", "'");
    let names = |folder: &Path| {
        let folder = shell_quote(&folder.display().to_string());
        rest.strip_prefix(folder.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
    };
    Path::new(&program).is_file() && (names(data_dir) || data_dir.canonicalize().is_ok_and(|real| names(&real)))
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn shell_quote(s: &str) -> String {
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "/_.-:~@".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// Run the policy-mutation audit. Best-effort: any error is logged but
/// never aborts the hook (we'd rather block on policy than block on
/// audit). The hook still proceeds to enforce the (potentially mutated)
/// policy; the audit just records the change for human review.
fn audit_at_hook(data_dir: &Path, project: Option<&str>, hook_name: &str) {
    let log = ViolationsLog::new(data_dir);
    if let Err(err) = crate::policy::audit_policy_files(
        data_dir,
        project,
        Some(&log),
        &format!("<hook:{hook_name}>"),
        "git-hook",
    ) {
        eprintln!("bot-hq {hook_name}: policy audit failed: {err}");
    }
}

// ---- EYES-sign-off gate (findings) ----
//
// The mechanical backstop for the EYES-sign-off gate: a `blocking` finding that
// EYES filed (via `eyes_flag`) and HANDS hasn't dispositioned blocks `git commit`
// (and, as a re-check, `git push`). The agent-facing MCP `check_open_findings`
// tool is the prompted primary; this hook fires regardless of whether the agent
// remembered to call it — the same two-layer model as the commit-message gate.
//
// Findings live in the SQLite DB, so (unlike the YAML-only forbidden-word scan)
// the hook reads the DB directly, READ-ONLY. It is FAIL-OPEN on every DB error
// (missing/locked/corrupt DB, an un-migrated DB without the `findings` table,
// SQLITE_BUSY mid-write): a DB hiccup must NEVER block a human's commit. A push/
// commit with no `BOT_HQ_SESSION_ID` (a human at a terminal) skips the gate
// entirely — findings are session-scoped, so there's nothing to enforce.
//
// Audit-logging of a hook block (a `Findings` ViolationKind) is intentionally
// deferred — the block + banner are the enforcement; the audit row is additive.

/// Gate decision for `hook` (commit/push). Returns 1 to BLOCK, 0 to proceed.
/// 0 covers all the proceed cases: no session context, fail-open DB error, and
/// no open blocking findings. On a block it prints the actionable banner.
fn check_findings_gate(data_dir: &Path, hook: &str, session_id: Option<&str>) -> i32 {
    // The session id is a PARAMETER, resolved once in `run_cli` — the gate
    // never reads the environment itself, so a test can drive the block arm
    // below without setting a process-global env var (tests run in parallel;
    // a `set_var` in one would leak into every other hook test). Until round 8
    // no test reached that arm at all: every hook test took the `None` return,
    // so a hook that never blocked would have stayed green.
    let Some(session_id) = session_id else {
        return 0; // no bot-hq session context (e.g. a human commit) → gate N/A
    };
    let Some(findings) = open_blocking_findings(data_dir, session_id) else {
        return 0; // fail-open: DB unreadable for any reason
    };
    if findings.is_empty() {
        return 0;
    }
    eprintln!("{}", blocked_banner(hook, &findings_block_body(&findings)));
    log_findings_block(data_dir, hook, session_id, findings.len());
    1
}

/// Best-effort audit record for a findings-gate block (`Findings` / Denied), so
/// violations.jsonl shows the gate fired — mirrors `run_post_commit`'s logging
/// (a synchronous append; the hook is a sync subprocess). Never fails the
/// hook: a logging error is swallowed (the block already landed via stderr).
fn log_findings_block(data_dir: &Path, hook: &str, session_id: &str, n: usize) {
    let agent = hook_agent();
    let action = if hook == "pre-push" { "git push" } else { "git commit" };
    let _ = ViolationsLog::new(data_dir).record_blocking(
        session_id.to_string(),
        agent,
        ViolationKind::Findings,
        action.to_string(),
        ViolationOutcome::Denied,
        Some(format!("{n} unresolved reviewer blocking finding(s)")),
    );
}

/// Read open BLOCKING findings for `session_id` from the DB, read-only. Returns
/// `None` on ANY error (the caller treats None as fail-open → proceed). Builds
/// its own current-thread runtime — the hook runs in a sync context.
fn open_blocking_findings(
    data_dir: &Path,
    session_id: &str,
) -> Option<Vec<(String, String, Option<String>)>> {
    let db_path = crate::paths::Paths::for_data_dir(data_dir.to_path_buf()).db_path;
    let rt = hook_runtime().ok()?;
    match rt.block_on(query_open_blocking(&db_path, session_id)) {
        Ok(rows) => Some(rows),
        Err(e) => {
            // Fail-open silently, like the other DB/git reads in this file. A
            // host-side warn rather than agent-facing stderr so a transient
            // SQLITE_BUSY doesn't surface a scary "could not read the DB" line in
            // the HANDS transcript on every blocked-from-reading commit. (No-op in
            // the subscriber-less hook subprocess; captured if ever app-hosted.)
            tracing::warn!(?e, "EYES-findings gate could not read the DB; proceeding (fail-open)");
            None
        }
    }
}

/// Async core of [`open_blocking_findings`] — split out so tests can drive it
/// under `#[tokio::test]` without nesting a runtime. Opens `db_path` READ-ONLY.
async fn query_open_blocking(
    db_path: &Path,
    session_id: &str,
) -> Result<Vec<(String, String, Option<String>)>> {
    use sqlx::sqlite::SqliteConnectOptions;
    use sqlx::ConnectOptions;
    let mut conn = SqliteConnectOptions::new()
        .filename(db_path)
        .read_only(true)
        .connect()
        .await
        .with_context(|| format!("opening {} read-only", db_path.display()))?;
    // The predicate is storage's own (`OPEN_BLOCKING_FOR_SESSION`), so the
    // hook and the MCP `check_open_findings` cannot disagree on what gates.
    let rows = sqlx::query_as::<_, (String, String, Option<String>)>(&format!(
        "SELECT finding_uid, summary, code_ref FROM findings {}",
        crate::storage::OPEN_BLOCKING_FOR_SESSION
    ))
    .bind(session_id)
    .fetch_all(&mut conn)
    .await
    .context("querying open blocking findings")?;
    Ok(rows)
}

/// Body of the block banner — lists each open blocking finding + how to clear it.
fn findings_block_body(findings: &[(String, String, Option<String>)]) -> String {
    let list = findings
        .iter()
        .map(|(uid, summary, code_ref)| {
            let r = code_ref
                .as_deref()
                .map(|r| format!(" ({r})"))
                .unwrap_or_default();
            format!("  - [{uid}] {summary}{r}")
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "{n} unresolved reviewer blocking finding(s) — blocked.\n\n{list}\n\n\
         Resolve each before retrying: call `disposition_finding(finding_id, status, reason)` \
         with status='fixed' (reference the fix) or 'rebutted' (justify why). A rebuttal needs \
         no reviewer agreement, so this cannot deadlock. Do NOT bypass with --no-verify.\n",
        n = findings.len(),
    )
}

// ---- git helpers ----

/// `--no-ext-diff` (EYES P6): with a `diff.external` tool configured, git
/// hands the diff to it and prints no unified hunks — the scan would read
/// nothing and pass everything. These hooks run in every registered project.
fn read_staged_diff(repo: &Path) -> Option<String> {
    git_output_in(repo, &["diff", "--cached", "--no-color", "--no-ext-diff"])
}

fn current_branch() -> Option<String> {
    git_output(&["symbolic-ref", "--short", "HEAD"]).map(|s| s.trim().to_string())
}

/// Git stdout → text the scanners can read. **Lossy on purpose.**
///
/// Git calls a file binary only when it finds a NUL in the first 8 KB, so any
/// NUL-free file in a non-UTF-8 encoding (a latin-1 source file, a fixture with
/// one stray high byte) has its RAW BYTES emitted into `git diff` / `git show`.
/// A strict `String::from_utf8` fails on that, and four of `git_output`'s
/// callers read `None` as "nothing to scan": `run_pre_commit`'s forbidden-word
/// layer (`:203`), `check_immutable_artifacts` (`:302`), and BOTH halves of the
/// post-commit verifier (`:331`, `:332`). The last one is why this had to be
/// fixed here rather than at one call site — the post-commit backstop exists to
/// catch what pre-commit missed, and it read the same helper, so it went blind
/// on exactly the input that defeated pre-commit. Neither layer was independent.
///
/// U+FFFD replaces only the invalid bytes, so a forbidden word on an untouched
/// line still matches — which is why lossy beats blocking: a block would refuse
/// the commit without naming the word that tripped it.
///
/// After this, `None` from `git_output` means git actually FAILED (spawn error
/// or non-zero exit), never "the output was not UTF-8".
fn decode_git_stdout(bytes: Vec<u8>) -> String {
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Run git in `repo` and decode its stdout.
///
/// The explicit directory is what makes the gates testable. Every hook runs
/// with the repo root as its CWD, so production passes `"."` and nothing about
/// the behaviour changes — but a test can point a gate at a tempdir instead of
/// calling `set_current_dir`, which is process-global and races a parallel
/// suite. Without this the only reachable seam was the decode helper, and a
/// test on the decode alone leaves the line the audit actually found (the
/// strict `from_utf8` here) revertible with the suite green.
fn git_output_in(repo: &Path, args: &[&str]) -> Option<String> {
    let out = crate::process::command("git")
        .current_dir(repo)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(decode_git_stdout(out.stdout))
}

fn git_output(args: &[&str]) -> Option<String> {
    git_output_in(Path::new("."), args)
}

/// `policy-check private-env-file`: append [`crate::policy::boundary::env_file_line`]
/// to `env_file`, the path Claude Code gives a `SessionStart` hook as
/// `CLAUDE_ENV_FILE`. Nothing when it gives none. `sandboxed`: the line asks
/// with `--sandboxed` too.
fn run_private_env_file(data_dir: &Path, env_file: Option<std::ffi::OsString>, sandboxed: bool) -> Result<()> {
    use std::io::Write;
    let Some(file) = env_file.filter(|f| !f.is_empty()) else { return Ok(()) };
    let exe = std::env::current_exe().context("the program's own path, for the private-variable step")?;
    let line = crate::policy::boundary::env_file_line(&exe, data_dir, sandboxed);
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file)
        .and_then(|mut out| out.write_all(line.as_bytes()))
        .with_context(|| format!("appending the private-variable step to {}", Path::new(&file).display()))
}

#[cfg(test)]
#[path = "hooks_strict_tests.rs"]
mod strict_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use tempfile::tempdir;

    /// #217 C2a: the `SessionStart` step appends the unset line to the file
    /// Claude Code names, after what is there, once per run (a resume or a
    /// compaction appends it again, which is harmless); with no file named it
    /// writes nothing.
    #[test]
    fn the_private_env_file_step_appends_the_unset_line_to_the_named_file() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("sessionstart-hook-0.sh");
        std::fs::write(&file, "export KEPT=1\n").unwrap();
        let data = dir.path().join("data");
        run_private_env_file(&data, Some(file.clone().into_os_string()), false).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        let exe = std::env::current_exe().unwrap();
        assert_eq!(text, format!("export KEPT=1\n{}", crate::policy::boundary::env_file_line(&exe, &data, false)));
        run_private_env_file(&data, None, false).unwrap();
        run_private_env_file(&data, Some(std::ffi::OsString::new()), true).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
        // A sandboxed participant's step (#235): the line asks with the flag.
        run_private_env_file(&data, Some(file.clone().into_os_string()), true).unwrap();
        let sandboxed = crate::policy::boundary::env_file_line(&exe, &data, true);
        assert!(sandboxed.contains(" --sandboxed 2>/dev/null"), "{sandboxed}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("{text}{sandboxed}"));
        // The CLI takes the flag for the names step (a flag it did not know
        // would end the command with an error, and the line would unset nothing).
        let data_arg = data.to_string_lossy().into_owned();
        let args: Vec<String> = ["private-env-names", "--data-dir", &data_arg, "--sandboxed"].iter().map(|a| a.to_string()).collect();
        assert_eq!(run_cli(&args).unwrap(), 0);
    }


    /// #216: the prompt gate's hook lets a turn start ONLY on the app's
    /// explicit allow; everything else blocks with a reason, fail-closed.
    #[test]
    fn the_prompt_gate_hook_allows_only_an_explicit_allow() {
        use reqwest::StatusCode;
        let ok = |body: serde_json::Value| classify_prompt_gate(StatusCode::OK, &body.to_string());
        assert_eq!(ok(serde_json::json!({"result": {"decision": "allow", "context": null}})), Ok(None));
        assert_eq!(ok(serde_json::json!({"result": {"decision": "allow", "context": ""}})), Ok(None));
        assert_eq!(
            ok(serde_json::json!({"result": {"decision": "allow", "context": "held"}})),
            Ok(Some("held".to_string()))
        );
        let blocked = ok(serde_json::json!({"result": {"decision": "block", "reason": "paused", "block_id": 12}})).unwrap_err();
        assert!(blocked.contains("prompt-gate [block 12]: paused"), "{blocked}");
        for unconfirmed in [
            ok(serde_json::json!({"result": {}})),
            ok(serde_json::json!({"result": {"decision": "maybe"}})),
            ok(serde_json::json!({"error": {"code": -32602, "message": "x"}})),
            classify_prompt_gate(StatusCode::OK, "not json"),
            classify_prompt_gate(StatusCode::UNAUTHORIZED, r#"{"result":{"decision":"allow"}}"#),
        ] {
            let why = unconfirmed.unwrap_err();
            assert!(why.starts_with(PROMPT_GATE_UNCONFIRMED), "{why}");
            assert!(crate::core::pump::transient_error(&why), "retried as transient: {why}");
        }
        // The block text claude-code reports carries the subcommand, which is
        // how the pump tells its own gate from another UserPromptSubmit hook.
        let result = format!("{}:\n[\"/bin/bot-hq\" {} --data-dir x]: {blocked}", crate::core::prompt_gate::BLOCKED_RESULT_PREFIX, crate::core::prompt_gate::GATE_SUBCOMMAND);
        assert!(crate::core::prompt_gate::is_gate_block(&result));
        assert_eq!(crate::core::prompt_gate::mark_of_result(&result), crate::core::prompt_gate::GateMark::Block(12));
        assert!(!crate::core::prompt_gate::is_gate_block("UserPromptSubmit operation blocked by hook:\n[/usr/local/bin/other]: no"));
    }

    /// EYES 1a36d15c: the URL carries the participant's MCP secret, and the
    /// hook's stderr lands in Claude Code's result record. No failure path
    /// prints it: refused connection, a server that never answers, a URL
    /// the client rejects.
    #[test]
    fn the_prompt_gate_hook_never_prints_its_secret() {
        const CANARY: &str = "canary-secret-7f3a";
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = silent.local_addr().unwrap().port();
        let hold = std::thread::spawn(move || {
            let held: Vec<_> = silent.incoming().take(1).collect();
            std::thread::sleep(PROMPT_GATE_TIMEOUT + std::time::Duration::from_millis(500));
            drop(held);
        });
        for url in [
            format!("http://127.0.0.1:1/sessions/s/hands/{CANARY}/mcp"),
            format!("http://127.0.0.1:{port}/sessions/s/hands/{CANARY}/mcp"),
            format!("http://127.0.0.1:99999/{CANARY}"),
        ] {
            let why = ask_prompt_gate(&url, "hello").unwrap_err();
            assert!(why.starts_with(PROMPT_GATE_UNCONFIRMED), "{why}");
            assert!(!why.contains(CANARY) && !why.contains("127.0.0.1"), "{why}");
        }
        hold.join().unwrap();
    }

    /// The hook reads its address from the participant's own mcp-config and
    /// blocks when the app cannot be reached.
    #[test]
    fn the_prompt_gate_hook_fails_closed_when_the_app_is_unreachable() {
        // Port 1 on loopback: nothing listens.
        let why = ask_prompt_gate("http://127.0.0.1:1/mcp", "hello").unwrap_err();
        assert!(why.starts_with(PROMPT_GATE_UNCONFIRMED), "{why}");
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("mcp.json");
        assert!(prompt_gate_url(&cfg).unwrap_err().starts_with(PROMPT_GATE_UNCONFIRMED));
        std::fs::write(&cfg, r#"{"mcpServers":{"other":{"url":"http://127.0.0.1:1/x"}}}"#).unwrap();
        assert!(prompt_gate_url(&cfg).unwrap_err().contains("names no bot-hq server"));
        std::fs::write(&cfg, r#"{"mcpServers":{"bot-hq-signaling":{"url":"http://127.0.0.1:9/mcp/s/hands?token=t"}}}"#).unwrap();
        assert_eq!(prompt_gate_url(&cfg).unwrap(), "http://127.0.0.1:9/mcp/s/hands?token=t");
    }
    /// The native area keeps the pass line as well (it does not read this layer).
    #[test]
    fn the_native_migration_check_matches_each_path_whole() {
        let z = "M\0migrations/0001\tfirst.sql\0D\0migrations/0002\nsecond.sql\0A\0migrations/0003.sql\0M\0src/x.sql\0T\0migrations/0004.sql\0";
        assert_eq!(immutable_in_z(z).unwrap(), ["migrations/0001\tfirst.sql", "migrations/0002\nsecond.sql", "migrations/0004.sql"]);
        assert!(immutable_in_z("").unwrap().is_empty());
        assert!(immutable_in_z("M\0").is_err(), "a code with no path");
        assert!(immutable_in_z("M\0\0x\0").is_err());
    }

    #[test]
    fn the_native_pass_line_is_one_line_in_both_places() {
        assert_eq!(NATIVE_PASSED, crate::native::checkout::NATIVE_PASSED);
        assert!(fails_closed("native-commit-msg") && fails_closed("native-pre-commit") && fails_closed("codex-gate"));
        assert!(!fails_closed("commit-msg") && !fails_closed("pre-commit"));
    }

    fn init_repo(dir: &Path) {
        Command::new("git")
            .arg("init")
            .arg("--quiet")
            .current_dir(dir)
            .status()
            .unwrap();
        // Disable signing so test commits don't need a GPG key.
        Command::new("git")
            .args(["config", "commit.gpgsign", "false"])
            .current_dir(dir)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.email", "test@test"])
            .current_dir(dir)
            .status()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "test"])
            .current_dir(dir)
            .status()
            .unwrap();
    }

    #[test]
    fn is_zero_oid_only_matches_all_zeros() {
        assert!(is_zero_oid("0000000000000000000000000000000000000000"));
        assert!(!is_zero_oid("0000000000000000000000000000000000000001"));
        assert!(!is_zero_oid("deadbeef"));
        assert!(!is_zero_oid("")); // empty is not the zero oid
    }

    #[test]
    fn update_is_force_flags_only_non_fast_forward() {
        let local = "1111111111111111111111111111111111111111";
        let remote = "2222222222222222222222222222222222222222";
        let zero = "0000000000000000000000000000000000000000";
        let r = "refs/heads/main";
        let force = |line: String, oracle: fn(&str, &str) -> bool| {
            parse_push_updates(&line)
                .first()
                .is_some_and(|u| update_is_force(u, oracle))
        };

        // Fast-forward: remote IS an ancestor of local → not a force.
        assert!(!force(format!("{r} {local} {r} {remote}"), |_, _| true));
        // Non-fast-forward: remote is NOT an ancestor of local → force.
        assert!(force(format!("{r} {local} {r} {remote}"), |_, _| false));
        // Create (remote all-zero) is never a force, even if the oracle says no.
        assert!(!force(format!("{r} {local} {r} {zero}"), |_, _| false));
        // Delete (local all-zero) is never a force.
        assert!(!force(format!("{r} {zero} {r} {remote}"), |_, _| false));
        // Malformed lines (missing oids) never parse into an update at all.
        assert!(!force("refs/heads/main".to_string(), |_, _| false));
        assert!(!force(String::new(), |_, _| false));
    }

    /// **The push prompt names the refs being pushed, not the checked-out
    /// branch (round 10, B3).** `s-766f4ab9`: HANDS pushed `526-…` from a
    /// checkout of `527-…` and the user approved "Allow `git push` to `527-…`".
    /// The label comes from git's stdin lines; HEAD is only the fallback.
    #[test]
    fn the_push_prompt_names_the_pushed_refs_and_falls_back_to_head() {
        let local = "1111111111111111111111111111111111111111";
        let remote = "2222222222222222222222222222222222222222";
        let zero = "0000000000000000000000000000000000000000";
        let input = format!(
            "refs/heads/526-nanoid-advisory-still-open {local} refs/heads/526-nanoid-advisory-still-open {zero}\n\
             refs/tags/v1.2.0 {local} refs/tags/v1.2.0 {zero}\n\
             refs/heads/old-branch {zero} refs/heads/old-branch {remote}\n\
             refs/heads/short 3333333333333333333333333333333333333333 refs/heads/short\n"
        );
        let updates = parse_push_updates(&input);
        assert_eq!(updates.len(), 3, "a three-field line is dropped, not fatal");
        assert_eq!(updates[0].remote_ref, "refs/heads/526-nanoid-advisory-still-open");
        let names = pushed_ref_names(&updates);
        assert_eq!(
            names,
            vec![
                "526-nanoid-advisory-still-open".to_string(),
                "v1.2.0".to_string(),
                ":old-branch".to_string(),
            ],
            "heads and tags lose their prefix; a delete is spelled `:name`"
        );
        // The label the prompt/action carry: the refs, never HEAD, when git
        // said which refs move…
        assert_eq!(
            push_target_label(&names, || Some("527-reconcile-test-timezone".to_string()))
                .as_deref(),
            Some("526-nanoid-advisory-still-open, v1.2.0, :old-branch")
        );
        // …and HEAD only when stdin carried nothing (a hand-run hook, a push
        // of nothing) — the fallback is a thunk, not read when the refs are
        // known (round 11).
        assert_eq!(
            push_target_label(&[], || Some("527-reconcile-test-timezone".to_string()))
                .as_deref(),
            Some("527-reconcile-test-timezone")
        );
        assert_eq!(push_target_label(&[], || None), None);
        assert_eq!(
            push_target_label(&names, || panic!("HEAD must not be read when the refs are known"))
                .as_deref(),
            Some("526-nanoid-advisory-still-open, v1.2.0, :old-branch")
        );
        // The force check reads the same parsed updates: the delete and the
        // create are never a force; the oracle decides the rest.
        assert!(!pushing_non_fast_forward(&parse_push_updates(&format!(
            "refs/heads/x {zero} refs/heads/x {remote}\n"
        ))));
        // And the hook WIRES it: run_pre_push reads the updates once and labels
        // the prompt from them — the label reaches `decide_push`, not
        // `current_branch()` alone (which is what shipped the wrong branch).
        let src = include_str!("hooks.rs");
        let body = src
            .split("fn run_pre_push(")
            .nth(1)
            .expect("run_pre_push exists")
            .split("\nfn ")
            .next()
            .expect("a split always yields a first part");
        let label_def = body
            .find("push_target_label(&pushed_ref_names(updates)")
            .expect("the prompt label comes from the pushed refs");
        let ask_label = body
            .rfind("let branch = label(updates.get_or_init(read_push_updates));")
            .expect("the ask path labels from the (lazily read) updates");
        let decide = body.find("decide_push(").expect("the hook still asks the app");
        assert!(label_def < ask_label && ask_label < decide, "label → ask, in that order");
        // The fallback is passed as the function itself (`current_branch`),
        // not called — so the token is counted, not a call.
        assert_eq!(
            body.matches("current_branch").count(),
            1,
            "HEAD is read once, as the fallback inside the label — not as the prompt"
        );
        // Lazy: nothing reads stdin unconditionally — an `auto` push and a
        // session-less push return before the read (a hand-run hook or a test
        // binary with an open pipe on stdin must never block on EOF).
        assert!(
            !body.contains("let updates = read_push_updates();"),
            "stdin is read through the OnceCell on the paths that need it, never eagerly"
        );
    }

    #[test]
    fn glob_match_single_star_does_not_cross_slash() {
        assert!(glob_match("migrations/0021_findings.sql", "migrations/*.sql"));
        assert!(glob_match("migrations/0001_init.sql", "migrations/*.sql"));
        assert!(!glob_match("migrations/sub/x.sql", "migrations/*.sql")); // * stops at /
        assert!(!glob_match("src/policy/hooks.rs", "migrations/*.sql"));
        assert!(!glob_match("migrations/notes.txt", "migrations/*.sql")); // wrong suffix
        assert!(glob_match("exact.txt", "exact.txt")); // no star = literal
    }

    #[test]
    fn immutable_violations_blocks_edits_allows_new() {
        // Modified / deleted / renamed committed migration -> violation.
        assert_eq!(
            immutable_violations("M\tmigrations/0021_findings.sql"),
            vec!["migrations/0021_findings.sql".to_string()]
        );
        assert_eq!(
            immutable_violations("D\tmigrations/0021_findings.sql"),
            vec!["migrations/0021_findings.sql".to_string()]
        );
        assert_eq!(
            immutable_violations(
                "R100\tmigrations/0021_findings.sql\tmigrations/0099_renamed.sql"
            ),
            vec!["migrations/0021_findings.sql".to_string()]
        );
        // A committed migration made a link (or a link a file): a type change.
        assert_eq!(
            immutable_violations("T\tmigrations/0021_findings.sql"),
            vec!["migrations/0021_findings.sql".to_string()]
        );
        // Newly-added migration is fine (append-only); non-migration edits too.
        assert!(immutable_violations("A\tmigrations/0023_new.sql").is_empty());
        assert!(immutable_violations("M\tsrc/policy/hooks.rs").is_empty());
        // Mixed staging: only the modified committed migration trips it.
        assert_eq!(
            immutable_violations(
                "A\tmigrations/0023_new.sql\nM\tsrc/main.rs\nM\tmigrations/0021_findings.sql"
            ),
            vec!["migrations/0021_findings.sql".to_string()]
        );
    }

    #[test]
    fn install_hooks_into_fresh_repo() {
        let repo = tempdir().unwrap();
        let data = tempdir().unwrap();
        init_repo(repo.path());
        let rep = install_hooks(repo.path(), data.path(), Some("foo")).unwrap();
        assert_eq!(rep.installed.len(), 4);
        assert!(rep.unchanged.is_empty());
        assert!(rep.sidecar.is_empty());
        for name in ["commit-msg", "pre-commit", "post-commit", "pre-push"] {
            let p = repo.path().join(".git/hooks").join(name);
            assert!(p.exists(), "{name} should exist");
            let body = std::fs::read_to_string(&p).unwrap();
            assert!(body.contains(MANAGED_MARKER));
            assert!(body.contains("policy-check"));
        }
        // commit-msg must forward $1
        let cm = std::fs::read_to_string(repo.path().join(".git/hooks/commit-msg")).unwrap();
        assert!(cm.contains("\"$1\""), "commit-msg should forward $1: {cm}");
        // pre-commit must NOT
        let pc = std::fs::read_to_string(repo.path().join(".git/hooks/pre-commit")).unwrap();
        assert!(!pc.contains("\"$1\""));
    }

    /// #217 C2b-2: the probe is in place before the hooks that read it, and
    /// nothing is installed when it cannot be written.
    #[test]
    fn install_hooks_writes_the_boundary_probe_first() {
        use crate::policy::hook_trust::{hook_place, probe_path, HookPlace};
        let repo = tempdir().unwrap();
        let data = tempdir().unwrap();
        init_repo(repo.path());
        assert!(matches!(hook_place(data.path()), HookPlace::Strict(_)));
        install_hooks(repo.path(), data.path(), Some("foo")).unwrap();
        assert_eq!(hook_place(data.path()), HookPlace::Lenient);
        // A `.local` that is a file: the probe cannot be written, no hook goes in.
        let other_repo = tempdir().unwrap();
        let blocked = tempdir().unwrap();
        init_repo(other_repo.path());
        std::fs::write(blocked.path().join(".local"), "not a folder").unwrap();
        assert!(install_hooks(other_repo.path(), blocked.path(), Some("foo")).is_err());
        assert!(!other_repo.path().join(".git/hooks/pre-commit").exists());
        assert!(!probe_path(blocked.path()).exists());
    }

    #[test]
    fn install_hooks_idempotent() {
        let repo = tempdir().unwrap();
        let data = tempdir().unwrap();
        init_repo(repo.path());
        install_hooks(repo.path(), data.path(), Some("foo")).unwrap();
        let rep = install_hooks(repo.path(), data.path(), Some("foo")).unwrap();
        assert_eq!(rep.unchanged.len(), 4, "second run should change nothing");
        assert!(rep.installed.is_empty());
    }

    /// **An unchanged managed hook is re-made executable** (round 11). git
    /// runs a hook only if it is executable and says nothing when it is not;
    /// `write_executable` writes then chmods in two steps, so a crash between
    /// them — or anything else that dropped the bit — left a byte-identical,
    /// non-executable hook that every later install reported `unchanged` and
    /// never touched: every git-side gate silently off while the report said
    /// success.
    #[cfg(unix)]
    #[test]
    fn install_hooks_restores_the_executable_bit_on_an_unchanged_hook() {
        use std::os::unix::fs::PermissionsExt;
        let repo = tempdir().unwrap();
        let data = tempdir().unwrap();
        init_repo(repo.path());
        install_hooks(repo.path(), data.path(), Some("foo")).unwrap();
        let hook = repo.path().join(".git/hooks/pre-commit");
        let mut perms = std::fs::metadata(&hook).unwrap().permissions();
        perms.set_mode(0o644);
        std::fs::set_permissions(&hook, perms).unwrap();
        assert_eq!(std::fs::metadata(&hook).unwrap().permissions().mode() & 0o111, 0);

        let rep = install_hooks(repo.path(), data.path(), Some("foo")).unwrap();
        assert!(rep.unchanged.contains(&"pre-commit".to_string()), "content is unchanged");
        assert_ne!(
            std::fs::metadata(&hook).unwrap().permissions().mode() & 0o111,
            0,
            "the unchanged hook must be executable again, or git never runs it"
        );
    }

    #[test]
    fn install_hooks_from_linked_worktree_lands_in_common_hooks_dir() {
        // A linked worktree's `.git` is a FILE; hooks live in the base repo's
        // shared `.git/hooks`. Installing "into the worktree" must write
        // there — the old `.git/hooks` join skipped install entirely
        // (not_a_git_repo), silently dropping the enforcement backstop.
        let base = tempdir().unwrap();
        let data = tempdir().unwrap();
        init_repo(base.path());
        // init_repo leaves an empty repo — the worktree needs a commit.
        std::fs::write(base.path().join("f"), "x").unwrap();
        Command::new("git")
            .args(["add", "."])
            .current_dir(base.path())
            .status()
            .unwrap();
        Command::new("git")
            .args(["commit", "-qm", "init"])
            .current_dir(base.path())
            .status()
            .unwrap();
        let wt_holder = tempdir().unwrap();
        let wt = wt_holder.path().join("wt");
        let ok = Command::new("git")
            .args(["worktree", "add", wt.to_str().unwrap(), "-b", "wt-branch"])
            .current_dir(base.path())
            .status()
            .unwrap();
        assert!(ok.success());

        let rep = install_hooks(&wt, data.path(), Some("foo")).unwrap();
        assert!(!rep.not_a_git_repo, "worktree must not read as non-repo");
        assert_eq!(rep.installed.len(), 4);
        for name in ["commit-msg", "pre-commit", "post-commit", "pre-push"] {
            let p = base.path().join(".git/hooks").join(name);
            assert!(p.exists(), "{name} must land in the COMMON hooks dir");
        }
        // Idempotent from the base repo too — same target dir.
        let rep2 = install_hooks(base.path(), data.path(), Some("foo")).unwrap();
        assert_eq!(rep2.unchanged.len(), 4);
    }

    #[test]
    fn added_lines_only_strips_deletions_and_headers() {
        // Uses a fixture word that's NOT in the real forbidden list so the
        // test source itself doesn't trip the pre-commit hook scanning this
        // very file.
        let diff = "diff --git a/x b/x\n\
                    index abc..def 100644\n\
                    --- a/x\n\
                    +++ b/x\n\
                    @@ -1,3 +1,3 @@\n\
                     context line\n\
                    -old line with FORBID\n\
                    +new line lowercase forbid\n";
        let added = added_lines(diff);
        assert!(
            !added.contains("FORBID"),
            "deletion must not be scanned: {added:?}"
        );
        assert!(added.contains("new line lowercase forbid"));
        assert!(
            !added.contains("+++"),
            "+++ header must not appear: {added:?}"
        );
        assert!(
            !added.contains("context line"),
            "context must not appear: {added:?}"
        );
    }

    #[test]
    fn commit_msg_blocks_forbidden_word() {
        let data = tempdir().unwrap();
        std::fs::create_dir_all(data.path().join("library/projects/foo")).unwrap();
        std::fs::write(
            data.path().join("library/projects/foo/policy.yaml"),
            "forbidden_in_commits:\n  - Acme\n  - Foo-Bar-Baz\n",
        )
        .unwrap();
        // Simulate git writing the commit message file.
        let msg_file = data.path().join("MSG");
        std::fs::write(&msg_file, "feat: helped by Acme\n").unwrap();
        let code = run_commit_msg(data.path(), Some("foo"), &msg_file, None).unwrap();
        assert_eq!(code, 1);
    }

    #[test]
    fn commit_msg_passes_clean_message() {
        let data = tempdir().unwrap();
        std::fs::create_dir_all(data.path().join("library/projects/foo")).unwrap();
        std::fs::write(
            data.path().join("library/projects/foo/policy.yaml"),
            "forbidden_in_commits:\n  - Acme\n",
        )
        .unwrap();
        let msg_file = data.path().join("MSG");
        std::fs::write(&msg_file, "feat: clean message\n").unwrap();
        let code = run_commit_msg(data.path(), Some("foo"), &msg_file, None).unwrap();
        assert_eq!(code, 0);
    }

    #[test]
    fn commit_msg_ignores_comment_lines() {
        // Git includes commented-out instruction lines in the message file
        // that don't end up in the actual commit — don't flag them.
        let data = tempdir().unwrap();
        std::fs::create_dir_all(data.path().join("library/projects/foo")).unwrap();
        std::fs::write(
            data.path().join("library/projects/foo/policy.yaml"),
            "forbidden_in_commits:\n  - Acme\n",
        )
        .unwrap();
        let msg_file = data.path().join("MSG");
        std::fs::write(
            &msg_file,
            "feat: clean\n# Please enter the commit message — Acme can help\n",
        )
        .unwrap();
        let code = run_commit_msg(data.path(), Some("foo"), &msg_file, None).unwrap();
        assert_eq!(code, 0, "comment lines should not trigger");
    }

    #[test]
    fn install_hooks_writes_sidecar_when_foreign_hook_present() {
        let repo = tempdir().unwrap();
        let data = tempdir().unwrap();
        init_repo(repo.path());
        let hooks_dir = repo.path().join(".git/hooks");
        std::fs::create_dir_all(&hooks_dir).unwrap();
        std::fs::write(
            hooks_dir.join("pre-commit"),
            "#!/bin/sh\necho husky says hi\n",
        )
        .unwrap();
        let rep = install_hooks(repo.path(), data.path(), Some("foo")).unwrap();
        assert!(rep.sidecar.contains(&"pre-commit".to_string()));
        // husky hook untouched
        let body = std::fs::read_to_string(hooks_dir.join("pre-commit")).unwrap();
        assert!(body.contains("husky says hi"));
        // sidecar present
        assert!(hooks_dir.join("pre-commit.bot-hq").exists());
    }

    #[test]
    fn install_hooks_no_git_repo() {
        let dir = tempdir().unwrap();
        let data = tempdir().unwrap();
        let rep = install_hooks(dir.path(), data.path(), Some("foo")).unwrap();
        assert!(rep.not_a_git_repo);
    }

    #[test]
    fn run_pre_commit_exits_zero_with_empty_policy() {
        let data = tempdir().unwrap();
        let code = run_pre_commit(data.path(), Some("nope"), Path::new("."), None).unwrap();
        assert_eq!(code, 0);
    }

    /// **A staged non-UTF-8 file must not switch the forbidden-word scan off.**
    ///
    /// Measured before the fix (round-2 audit H1): staging one NUL-free latin-1
    /// file made `git diff --cached` invalid UTF-8, the strict `from_utf8` in
    /// `git_output` returned `None`, `run_pre_commit:203`'s `unwrap_or_default()`
    /// turned that into an empty diff, and the commit passed the gate with the
    /// forbidden word in it — exit 0, no warning.
    ///
    /// Driven by REAL git bytes rather than a hand-written `Vec<u8>`, because
    /// the premise being pinned is git's own behaviour (it emits raw bytes for
    /// any file without a NUL in the first 8 KB). The `is_err()` assertion below
    /// is load-bearing: without it a fixture that quietly became valid UTF-8
    /// would leave this test green while proving nothing.
    ///
    /// **It drives `run_pre_commit`, not the decode helper.** The first version
    /// of this test called `decode_git_stdout` directly and passed with the bug
    /// fully restored — the reviewer measured it — because the line the audit
    /// found is the strict `from_utf8` in `git_output`, and nothing exercised
    /// the join. That is the defect this whole round is about, committed inside
    /// its own fix. `git_output_in`'s explicit repo path is what made the real
    /// wire reachable without `set_current_dir`.
    #[test]
    fn a_staged_non_utf8_file_cannot_hide_a_forbidden_word() {
        let repo = tempdir().unwrap();
        let data = tempdir().unwrap();
        std::fs::create_dir_all(data.path().join("library/projects/p")).unwrap();
        std::fs::write(
            data.path().join("library/projects/p/policy.yaml"),
            "forbidden_in_commits:\n  - Acme-Trailer\n",
        )
        .unwrap();
        init_repo(repo.path());
        // A stand-in term, NOT this repo's real forbidden word: the fixture is
        // itself a staged diff, so spelling the real one here would trip our own
        // pre-commit hook on every commit that touches this file. The policy
        // below is local to the test, so the word is arbitrary — the hyphen is
        // kept because it exercises `contains_word`'s non-word boundary.
        // 0xE9 is latin-1 'é' — invalid UTF-8, and no NUL, so git calls it text.
        std::fs::write(
            repo.path().join("note.txt"),
            b"Acme-Trailer: someone\ncaf\xe9 latin1\n",
        )
        .unwrap();
        Command::new("git")
            .args(["add", "note.txt"])
            .current_dir(repo.path())
            .status()
            .unwrap();
        let out = Command::new("git")
            .args(["diff", "--cached", "--no-color"])
            .current_dir(repo.path())
            .output()
            .unwrap();
        assert!(
            String::from_utf8(out.stdout).is_err(),
            "fixture is no longer invalid UTF-8 — this test would prove nothing"
        );

        assert_eq!(
            run_pre_commit(data.path(), Some("p"), repo.path(), None).unwrap(),
            1,
            "the forbidden-word gate went blind on a diff it could not decode"
        );
    }

    /// The content refusal leaves narrowing to the user and tells the agent
    /// not to edit the policy; with a content list set, it adds nothing.
    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn the_content_refusal_leaves_narrowing_to_the_user() {
        let mut p = Policy::default();
        p.forbidden_in_commits = vec!["Vendor".into()];
        let note = content_refusal_note(&p);
        assert!(note.contains("the user's call"), "{note}");
        assert!(note.contains("do not edit the policy"), "{note}");
        assert!(!note.contains("forbidden_in_content"), "no key to reach for: {note}");
        p.forbidden_in_content = vec!["Acme-Trailer".into()];
        assert_eq!(content_refusal_note(&p), "");
    }

    /// Feedback #103: the pre-commit CONTENT scan reads `forbidden_in_content`
    /// when the policy sets it, and the message list otherwise — so a filename
    /// the message list would refuse (`Vendor.md`, standing in for
    /// `CLAUDE.md`) passes in source once the content list is narrowed to the
    /// attribution marker, while the message scan stays strict.
    #[test]
    fn the_content_scan_reads_its_own_list_and_the_message_scan_stays_strict() {
        let repo = tempdir().unwrap();
        let data = tempdir().unwrap();
        std::fs::create_dir_all(data.path().join("library/projects/p")).unwrap();
        let policy = data.path().join("library/projects/p/policy.yaml");
        init_repo(repo.path());
        std::fs::write(repo.path().join("tool.py"), "# see Vendor.md for the rig\n").unwrap();
        git(repo.path(), &["add", "tool.py"]);

        // One list: the message list screens content too (as before).
        std::fs::write(&policy, "forbidden_in_commits:\n  - Vendor\n  - Acme-Trailer\n").unwrap();
        assert_eq!(run_pre_commit(data.path(), Some("p"), repo.path(), None).unwrap(), 1);

        // A content list of its own: the filename passes, the trailer still
        // does not, and the message scan keeps refusing the vendor's name.
        std::fs::write(
            &policy,
            "forbidden_in_commits:\n  - Vendor\n  - Acme-Trailer\nforbidden_in_content:\n  - Acme-Trailer\n",
        )
        .unwrap();
        assert_eq!(run_pre_commit(data.path(), Some("p"), repo.path(), None).unwrap(), 0);
        std::fs::write(repo.path().join("tool.py"), "# see Vendor.md\n# Acme-Trailer: bot\n").unwrap();
        git(repo.path(), &["add", "tool.py"]);
        assert_eq!(run_pre_commit(data.path(), Some("p"), repo.path(), None).unwrap(), 1);
        let msg_file = data.path().join("MSG");
        std::fs::write(&msg_file, "docs: point at Vendor.md\n").unwrap();
        assert_eq!(run_commit_msg(data.path(), Some("p"), &msg_file, None).unwrap(), 1);
    }

    /// Run git in `dir`, asserting it succeeded (a fixture step that silently
    /// failed would leave a merge test proving nothing).
    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A data dir whose project `p` forbids a stand-in word — never this repo's
    /// real forbidden word, which would trip our own pre-commit hook on this
    /// file (EYES P5).
    fn stand_in_policy() -> tempfile::TempDir {
        let data = tempdir().unwrap();
        std::fs::create_dir_all(data.path().join("library/projects/p")).unwrap();
        std::fs::write(
            data.path().join("library/projects/p/policy.yaml"),
            "forbidden_in_commits:\n  - Acme-Trailer\n",
        )
        .unwrap();
        data
    }

    /// A repo mid-merge with a conflict in `a.txt`: our side added `ours`, the
    /// other side added a line carrying the stand-in word — content already
    /// committed THERE (a client's own comment, in #39's report).
    fn conflicted_merge() -> tempfile::TempDir {
        let repo = tempdir().unwrap();
        let r = repo.path();
        init_repo(r);
        std::fs::write(r.join("a.txt"), "line1\n").unwrap();
        git(r, &["add", "a.txt"]);
        git(r, &["commit", "-qm", "base"]);
        git(r, &["branch", "theirs"]);
        std::fs::write(r.join("a.txt"), "line1\nours\n").unwrap();
        git(r, &["commit", "-qam", "ours"]);
        git(r, &["checkout", "-q", "theirs"]);
        std::fs::write(r.join("a.txt"), "line1\ntheirs Acme-Trailer\n").unwrap();
        git(r, &["commit", "-qam", "theirs"]);
        git(r, &["checkout", "-q", "-"]);
        let merged = Command::new("git").args(["merge", "theirs"]).current_dir(r).output().unwrap();
        assert!(!merged.status.success(), "the fixture must conflict");
        assert!(!merge_heads(r).is_empty(), "MERGE_HEAD is read through --git-path");
        repo
    }

    #[test]
    fn lines_new_to_every_side_keeps_only_what_every_parent_lacks() {
        let vs_ours = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1,3 @@\n line1\n+theirs\n+resolved\n";
        let vs_theirs = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1,3 @@\n line1\n+ours\n+resolved\n";
        assert_eq!(lines_new_to_every_side(&[vs_ours.into(), vs_theirs.into()]), "resolved");
        // Keyed by path: the same text added to a DIFFERENT file does not count.
        let other_file = "diff --git a/b.txt b/b.txt\n--- a/b.txt\n+++ b/b.txt\n@@ -0,0 +1 @@\n+resolved\n";
        assert_eq!(lines_new_to_every_side(&[vs_ours.into(), other_file.into()]), "");
        // One diff: every added line — the ordinary, non-merge scan.
        assert_eq!(lines_new_to_every_side(&[vs_ours.into()]), "theirs\nresolved");
        // An added line whose own text starts with `++ ` is a line, not a header.
        let plus = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1,2 @@\n line1\n+++ looks like a header\n";
        assert_eq!(added_lines_by_path(plus), vec![("a.txt".to_string(), "++ looks like a header".to_string())]);
    }

    /// Feedback #39 (the user's pick, tray 59a9fc5a): a conflicted merge
    /// screens only the lines new to EVERY parent. Keeping the other side's
    /// line verbatim passes; a resolution that ADDS the word is still refused.
    #[test]
    fn a_conflicted_merge_screens_only_its_own_new_lines() {
        let data = stand_in_policy();
        let repo = conflicted_merge();
        let r = repo.path();

        std::fs::write(r.join("a.txt"), "line1\nours\ntheirs Acme-Trailer\n").unwrap();
        git(r, &["add", "a.txt"]);
        assert_eq!(
            run_pre_commit(data.path(), Some("p"), r, None).unwrap(),
            0,
            "a line already committed on the other side must not block the merge"
        );

        std::fs::write(r.join("a.txt"), "line1\nours\ntheirs Acme-Trailer\nnew Acme-Trailer\n").unwrap();
        git(r, &["add", "a.txt"]);
        assert_eq!(
            run_pre_commit(data.path(), Some("p"), r, None).unwrap(),
            1,
            "a resolution that adds the word is the merge's own content and is screened"
        );
    }

    /// The narrowing needs a merge IN PROGRESS: without MERGE_HEAD every added
    /// line is screened, even one that exists verbatim on another branch.
    #[test]
    fn without_a_merge_every_added_line_is_screened() {
        let data = stand_in_policy();
        let repo = tempdir().unwrap();
        let r = repo.path();
        init_repo(r);
        std::fs::write(r.join("a.txt"), "line1\n").unwrap();
        git(r, &["add", "a.txt"]);
        git(r, &["commit", "-qm", "base"]);
        git(r, &["checkout", "-qb", "elsewhere"]);
        std::fs::write(r.join("a.txt"), "line1\ntheirs Acme-Trailer\n").unwrap();
        git(r, &["commit", "-qam", "elsewhere"]);
        git(r, &["checkout", "-q", "-"]);
        std::fs::write(r.join("a.txt"), "line1\ntheirs Acme-Trailer\n").unwrap();
        git(r, &["add", "a.txt"]);
        assert!(merge_heads(r).is_empty());
        assert_eq!(run_pre_commit(data.path(), Some("p"), r, None).unwrap(), 1);
    }

    /// #204: an added line whose own text begins with `++` reads `+++…` in the
    /// diff, as a file header does. It is content and is screened, at the gate
    /// and by the backstop; a file's header lines still are not.
    #[test]
    fn an_added_line_that_begins_with_two_pluses_is_screened() {
        let violations = |data: &Path| {
            std::fs::read_to_string(
                crate::paths::Paths::for_data_dir(data.to_path_buf()).violations_path,
            )
            .unwrap_or_default()
        };
        for line in ["++ Acme-Trailer", "++Acme-Trailer", "++ b/Acme-Trailer"] {
            let data = stand_in_policy();
            let repo = tempdir().unwrap();
            let r = repo.path();
            init_repo(r);
            std::fs::write(r.join("a.txt"), format!("line1\n{line}\n")).unwrap();
            git(r, &["add", "a.txt"]);
            assert_eq!(
                run_pre_commit(data.path(), Some("p"), r, None).unwrap(),
                1,
                "{line:?} passed the gate"
            );
            git(r, &["commit", "-qm", "notes"]);
            run_post_commit(data.path(), Some("p"), r, None).unwrap();
            assert!(
                violations(data.path()).contains("detected post-commit"),
                "{line:?} was not seen by the backstop"
            );

            // Taking the line out again is a cleanup, and passes.
            std::fs::write(r.join("a.txt"), "line1\n").unwrap();
            git(r, &["add", "a.txt"]);
            assert_eq!(run_pre_commit(data.path(), Some("p"), r, None).unwrap(), 0);
        }

        // The word in a file's NAME stands in the header only.
        let data = stand_in_policy();
        let repo = tempdir().unwrap();
        let r = repo.path();
        init_repo(r);
        std::fs::write(r.join("Acme-Trailer.txt"), "line1\n").unwrap();
        git(r, &["add", "Acme-Trailer.txt"]);
        assert_eq!(run_pre_commit(data.path(), Some("p"), r, None).unwrap(), 0);
    }

    /// The post-commit backstop applies the same merge rule, or every merge
    /// the gate allowed would log a violation — and it still logs one when the
    /// merge's own resolution carries the word.
    #[test]
    fn post_commit_screens_a_merge_like_the_gate_does() {
        let violations = |data: &Path| {
            std::fs::read_to_string(
                crate::paths::Paths::for_data_dir(data.to_path_buf()).violations_path,
            )
            .unwrap_or_default()
        };

        let data = stand_in_policy();
        let repo = conflicted_merge();
        let r = repo.path();
        std::fs::write(r.join("a.txt"), "line1\nours\ntheirs Acme-Trailer\n").unwrap();
        git(r, &["add", "a.txt"]);
        git(r, &["commit", "-qm", "merge"]);
        run_post_commit(data.path(), Some("p"), r, None).unwrap();
        assert!(
            !violations(data.path()).contains("detected post-commit"),
            "a merge that kept the other side's line verbatim logged a violation"
        );

        let data = stand_in_policy();
        let repo = conflicted_merge();
        let r = repo.path();
        std::fs::write(r.join("a.txt"), "line1\nours\ntheirs Acme-Trailer\nnew Acme-Trailer\n").unwrap();
        git(r, &["add", "a.txt"]);
        git(r, &["commit", "-qm", "merge"]);
        run_post_commit(data.path(), Some("p"), r, None).unwrap();
        assert!(
            violations(data.path()).contains("detected post-commit"),
            "the merge's own forbidden line must still be logged"
        );
    }

    /// #103: the post-commit backstop screens the message with the message
    /// list and the added lines with the content list, as the two gates do —
    /// a filename the content list lets through logs nothing, while the same
    /// word in the message is still a slip.
    #[test]
    fn post_commit_screens_content_with_the_content_list() {
        let violations = |data: &Path| {
            std::fs::read_to_string(
                crate::paths::Paths::for_data_dir(data.to_path_buf()).violations_path,
            )
            .unwrap_or_default()
        };
        let data = tempdir().unwrap();
        std::fs::create_dir_all(data.path().join("library/projects/p")).unwrap();
        std::fs::write(
            data.path().join("library/projects/p/policy.yaml"),
            "forbidden_in_commits:\n  - Vendor\n  - Acme-Trailer\nforbidden_in_content:\n  - Acme-Trailer\n",
        )
        .unwrap();
        let repo = tempdir().unwrap();
        let r = repo.path();
        init_repo(r);
        std::fs::write(r.join("tool.py"), "# see Vendor.md for the rig\n").unwrap();
        git(r, &["add", "tool.py"]);
        git(r, &["commit", "-qm", "docs: point at the rig"]);
        run_post_commit(data.path(), Some("p"), r, None).unwrap();
        assert!(
            !violations(data.path()).contains("detected post-commit"),
            "a filename the content list allows was logged as a slip"
        );

        std::fs::write(r.join("tool.py"), "# see Vendor.md for the rig\n# and the notes\n").unwrap();
        git(r, &["add", "tool.py"]);
        git(r, &["commit", "-qm", "docs: point at Vendor.md"]);
        run_post_commit(data.path(), Some("p"), r, None).unwrap();
        assert!(
            violations(data.path()).contains("forbidden word 'Vendor' detected post-commit"),
            "the message list must still screen the message"
        );
    }

    /// **The block arm runs** (round 8, M1). Every earlier hook test took
    /// `check_findings_gate`'s "no session id → 0" return, so a gate that
    /// never blocked would have stayed green. With the session id passed in
    /// and one open blocking finding in the DB the pre-commit gate returns 1;
    /// another session's id, or none, returns 0. Plain `#[test]`: the gate
    /// builds its own current-thread runtime, so it must not run inside one.
    #[test]
    fn the_findings_gate_blocks_a_session_commit_and_skips_a_human_one() {
        let data = tempdir().unwrap();
        let db_path = crate::paths::Paths::for_data_dir(data.path().to_path_buf()).db_path;
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let storage = crate::storage::Storage::open(&db_path).await.unwrap();
            storage.create_session("s1", "t", None).await.unwrap();
            storage
                .insert_finding(
                    "s1",
                    "f1",
                    "eyes",
                    crate::storage::FindingSeverity::Blocking,
                    "real bug",
                    Some("a.rs:1"),
                )
                .await
                .unwrap();
        });
        assert_eq!(
            check_findings_gate(data.path(), "pre-commit", Some("s1")),
            1,
            "an open blocking finding must block the session's commit"
        );
        assert_eq!(
            check_findings_gate(data.path(), "pre-commit", Some("s-other")),
            0,
            "findings are session-scoped"
        );
        assert_eq!(
            check_findings_gate(data.path(), "pre-commit", None),
            0,
            "no session context → the gate is N/A (a human commit)"
        );
    }

    /// **The session context is read from the environment in exactly one place
    /// and handed to every hook** (round 8). The join a test cannot exercise is
    /// the one that got cut silently before: `check_findings_gate` reading
    /// `hook_session_id()` itself meant replacing that read with `None` kept
    /// the whole suite green while the gate was off in production. Now the
    /// only reader is `run_cli`, and each dispatch arm passes `sid` — pinned
    /// here in the source. Kill-tested: drop `sid` from any arm → red.
    #[test]
    fn run_cli_is_the_only_reader_of_the_session_env_and_hands_it_to_every_hook() {
        let code = include_str!("hooks.rs")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let prod = &code[..code.find("\n#[cfg(test)]").expect("test module")];
        let calls = prod.matches("hook_session_id()").count()
            - prod.matches("fn hook_session_id()").count();
        assert_eq!(
            calls, 1,
            "hook_session_id() must be called exactly once in production (run_cli)"
        );
        let cli_at = prod.find("pub fn run_cli(").expect("run_cli exists");
        let cli = &prod[cli_at..];
        let cli = &cli[..cli.find("\nfn ").unwrap_or(cli.len())];
        assert!(cli.contains("hook_session_id()"), "run_cli reads the env");
        for hook in [
            "commit_msg_at(",
            "pre_commit_at(",
            "run_post_commit(",
            "run_pre_push(",
            "run_tool_gate(",
        ] {
            let at = cli.find(hook).unwrap_or_else(|| panic!("run_cli dispatches {hook}"));
            // The argument list, to its MATCHING close paren (arguments carry
            // their own parens: `project.as_deref()`).
            let rest = &cli[at + hook.len()..];
            let mut depth = 1usize;
            let mut end = rest.len();
            for (i, ch) in rest.char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            end = i;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let args = rest[..end].trim();
            assert!(
                args.ends_with(", sid"),
                "{hook} must receive the session context as its last argument: ({args})"
            );
        }
    }

    #[test]
    fn findings_gate_fail_open_when_db_absent() {
        // No DB at the data_dir → open_blocking_findings returns None (fail-open).
        // A DB hiccup (missing/locked/corrupt) must NEVER block a commit.
        let data = tempdir().unwrap();
        assert_eq!(open_blocking_findings(data.path(), "s1"), None);
    }

    #[tokio::test]
    async fn query_open_blocking_filters_to_open_blocking() {
        // Only OPEN + BLOCKING findings count: advisory and already-disposed are
        // excluded; the scan is scoped to the session.
        let data = tempdir().unwrap();
        let db_path = crate::paths::Paths::for_data_dir(data.path().to_path_buf()).db_path;
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let storage = crate::storage::Storage::open(&db_path).await.unwrap();
        storage.create_session("s1", "t", None).await.unwrap();
        storage
            .insert_finding(
                "s1",
                "f1",
                "eyes",
                crate::storage::FindingSeverity::Blocking,
                "real bug",
                Some("a.rs:1"),
            )
            .await
            .unwrap();
        storage
            .insert_finding(
                "s1",
                "f2",
                "eyes",
                crate::storage::FindingSeverity::Advisory,
                "nit",
                None,
            )
            .await
            .unwrap();
        storage
            .insert_finding(
                "s1",
                "f3",
                "eyes",
                crate::storage::FindingSeverity::Blocking,
                "fixed one",
                None,
            )
            .await
            .unwrap();
        storage
            .disposition_finding(
                "s1",
                "f3",
                crate::storage::FindingStatus::Fixed,
                Some("done"),
                "hands",
            )
            .await
            .unwrap();

        let rows = query_open_blocking(&db_path, "s1").await.unwrap();
        assert_eq!(rows.len(), 1, "only the open blocking finding is returned");
        assert_eq!(rows[0].0, "f1");
        assert_eq!(rows[0].1, "real bug");
        assert_eq!(rows[0].2.as_deref(), Some("a.rs:1"));

        // One aimed at a card stops commits until that card is withdrawn.
        storage
            .insert_tray_entry("s1", "card", "hands", crate::storage::QuestionKind::Choice, "q?", None, None, None)
            .await
            .unwrap();
        storage
            .insert_finding_for_gate("s1", "f4", "eyes", crate::storage::FindingSeverity::Blocking, "bad text", None, Some("card"))
            .await
            .unwrap();
        assert_eq!(query_open_blocking(&db_path, "s1").await.unwrap().len(), 2);
        storage.withdraw_tray_entry("card").await.unwrap();
        let rows = query_open_blocking(&db_path, "s1").await.unwrap();
        assert_eq!(rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["f1"], "the hook asks the same rule");

        // Unknown session → nothing to gate.
        assert!(query_open_blocking(&db_path, "other")
            .await
            .unwrap()
            .is_empty());
    }

    #[test]
    fn findings_block_body_lists_each_finding() {
        let findings = vec![
            (
                "uid1".to_string(),
                "bug one".to_string(),
                Some("x.rs:1".to_string()),
            ),
            ("uid2".to_string(), "bug two".to_string(), None),
        ];
        let body = findings_block_body(&findings);
        assert!(body.contains("2 unresolved"));
        assert!(body.contains("uid1") && body.contains("bug one") && body.contains("(x.rs:1)"));
        assert!(body.contains("uid2") && body.contains("bug two"));
        assert!(
            body.contains("disposition_finding"),
            "banner must tell the agent how to clear it"
        );
    }

    #[test]
    fn run_pre_push_exits_zero_when_mode_auto() {
        let data = tempdir().unwrap();
        // No policy file → default policy → mode=auto → exit 0
        let code = run_pre_push(data.path(), Some("nope"), None, None, None, None).unwrap();
        assert_eq!(code, 0);
    }

    #[test]
    fn run_pre_push_blocks_ask_without_session() {
        let data = tempdir().unwrap();
        std::fs::create_dir_all(data.path().join("library/projects/foo")).unwrap();
        std::fs::write(
            data.path().join("library/projects/foo/policy.yaml"),
            "push_gate: ask\n",
        )
        .unwrap();
        // No session context (passed explicitly — the test process itself DOES
        // carry a real BOT_HQ_SESSION_ID whenever an agent runs the suite) →
        // blocked with guidance (exit 1) before any HTTP call.
        let code = run_pre_push(data.path(), Some("foo"), None, None, None, None).unwrap();
        assert_eq!(code, 1);
    }

    /// Triage `404bdad9`: BOTH hooks consult the findings gate with the hook's
    /// own session id. With an open blocking finding for `s1`, the pre-commit
    /// and pre-push hooks run for `s1` exit 1; with none, both exit 0. The
    /// policy is seeded to let both through (`push_gate: auto`, no forbidden
    /// words), so each 1 is the gate's and nothing else's (EYES). Passing
    /// `None` in place of `session_id` at either call site compiled and left
    /// the suite green, because every other hook test passes `None`.
    #[test]
    fn both_hooks_consult_the_findings_gate_for_their_own_session() {
        let data = tempdir().unwrap();
        std::fs::create_dir_all(data.path().join("library/projects/p")).unwrap();
        std::fs::write(
            data.path().join("library/projects/p/policy.yaml"),
            "push_gate: auto\nforbidden_in_commits: []\n",
        )
        .unwrap();
        let repo = tempdir().unwrap();
        git(repo.path(), &["init", "-q"]);
        let db_path = crate::paths::Paths::for_data_dir(data.path().to_path_buf()).db_path;
        std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let storage = crate::storage::Storage::open(&db_path).await.unwrap();
            storage.create_session("s1", "t", None).await.unwrap();
        });
        let hooks = || {
            (
                run_pre_commit(data.path(), Some("p"), repo.path(), Some("s1")).unwrap(),
                run_pre_push(data.path(), Some("p"), None, None, None, Some("s1")).unwrap(),
            )
        };
        assert_eq!(hooks(), (0, 0), "no finding: both hooks let it through");
        rt.block_on(async {
            let storage = crate::storage::Storage::open(&db_path).await.unwrap();
            storage
                .insert_finding(
                    "s1",
                    "f1",
                    "eyes",
                    crate::storage::FindingSeverity::Blocking,
                    "real bug",
                    Some("a.rs:1"),
                )
                .await
                .unwrap();
        });
        assert_eq!(hooks(), (1, 1), "an open blocking finding for this session stops both");
    }

    /// **A push gate that cannot read its policy BLOCKS** (E1).
    ///
    /// Every `?` in this file is mapped to exit 0 by `run_policy_check_cli` —
    /// soft-fail, so an internal bug cannot break the user's git workflow. Right
    /// for the advisory hooks, wrong for this one: a malformed `policy.yaml`
    /// made `push_gate: ask` and `force_push: blocked` evaporate silently, which
    /// is the opposite of what this module's doc promises. A gate that cannot
    /// read its policy does not know the push is allowed.
    #[test]
    fn run_pre_push_blocks_when_the_policy_cannot_be_read() {
        let data = tempdir().unwrap();
        std::fs::create_dir_all(data.path().join("library/projects/foo")).unwrap();
        // Valid YAML, wrong SHAPE — a mapping key holding a mapping where a
        // string belongs. This is what a hand-edited policy file fails as.
        std::fs::write(
            data.path().join("library/projects/foo/policy.yaml"),
            "push_gate:\n  ask: yes\n",
        )
        .unwrap();
        assert_eq!(
            run_pre_push(data.path(), Some("foo"), None, None, None, None).unwrap(),
            1,
            "an unreadable policy let the push through — `push_gate` and \
             `force_push` both silently stopped applying"
        );
    }

    /// Feedback #36: the advice matches the reason. A timeout says the card
    /// is still live and forbids a re-issue; only a reachability failure talks
    /// about the app not running; every class names what the hook tried.
    #[test]
    fn a_blocked_push_gets_advice_for_its_actual_reason() {
        let data = tempdir().unwrap();
        let timeout = push_block_text(BlockKind::Timeout, "approval timed out (no answer)", data.path(), true);
        assert!(timeout.contains("STILL in the user's tray") && timeout.contains("Do NOT re-issue"));
        assert!(!timeout.contains("not running"), "a timeout is not an app outage: {timeout}");
        let partly = push_block_text(BlockKind::Timeout, "approval timed out (no answer)", data.path(), false);
        assert!(partly.contains("a later Approve pushes nothing") && !partly.contains("runs this exact"), "{partly}");
        let down = push_block_text(BlockKind::Unreachable, "bot-hq is not running (no signaling address)", data.path(), true);
        assert!(down.contains("needs the bot-hq app running") && down.contains("(missing)"));
        let stale = push_block_text(BlockKind::Unauthorized, "bot-hq returned HTTP 401: stale hook", data.path(), true);
        assert!(stale.contains("different builds") && stale.contains("names which binary to rebuild"));
        let odd = push_block_text(BlockKind::Other, "malformed bot-hq response: x", data.path(), true);
        assert!(odd.contains("fail-closed") && odd.contains("signaling-addr"));
    }

    /// Feedback #166: the note is good for one push, belongs to the
    /// participant's last line, and grows old.
    #[cfg(unix)]
    #[test]
    fn a_noted_push_line_is_taken_once_and_the_next_line_removes_it() {
        let data = tempdir().unwrap();
        let d = data.path();
        let note_push_line = |d: &Path, session: &str, agent: &str, line: &str| super::note_push_line(d, session, agent, line);
        let take_push_line = |d: &Path, session: &str, agent: &str| super::take_push_line(d, session, agent, |_| true);
        assert!(!take_push_line(d, "s1", "hands"), "nothing noted");
        note_push_line(d, "s1", "hands", "git push origin x");
        assert!(!take_push_line(d, "s1", "eyes"), "another participant's line");
        assert!(!take_push_line(d, "s2", "hands"), "another session's line");
        assert!(take_push_line(d, "s1", "hands"));
        assert!(!take_push_line(d, "s1", "hands"), "once");
        // A longer line, or a script that pushes, removes the earlier note.
        for next in ["git push origin x && echo done", "./release.sh"] {
            note_push_line(d, "s1", "hands", "git push origin x");
            note_push_line(d, "s1", "hands", next);
            assert!(!take_push_line(d, "s1", "hands"), "{next}");
        }
        // An old note belongs to a push that never reached its hook.
        note_push_line(d, "s1", "hands", "git push origin x");
        let old = std::time::SystemTime::now() - PUSH_LINE_GOOD_FOR - std::time::Duration::from_secs(1);
        std::fs::File::options().write(true).open(push_line_note(d, "s1", "hands")).unwrap().set_modified(old).unwrap();
        assert!(!take_push_line(d, "s1", "hands"), "old");
        // Another command's push leaves it for its own.
        note_push_line(d, "s1", "hands", "git push origin x");
        assert!(!super::take_push_line(d, "s1", "hands", |_| false), "another command");
        assert!(super::take_push_line(d, "s1", "hands", |note| note.line == digest("git push origin x") && !note.around.is_empty()));
        // The line itself is not written down.
        note_push_line(d, "s1", "hands", "git push origin some-branch");
        assert!(!std::fs::read_to_string(push_line_note(d, "s1", "hands")).unwrap().contains("some-branch"));
        // One from an earlier build says nothing of its line.
        std::fs::write(push_line_note(d, "s1", "hands"), "").unwrap();
        assert!(!take_push_line(d, "s1", "hands"), "empty");
        let token = format!("ghp_{}", "a1B2".repeat(9));
        for secret in [format!("https://x:{token}@example.invalid/r"), crate::policy::secret_scan::CANARY_ASSIGNMENT.to_string()] {
            note_push_line(d, "s1", "hands", &format!("git push {secret} x"));
            assert!(!push_line_note(d, "s1", "hands").exists(), "a secret is not written down");
        }
    }

    /// The process that a runtime starts for a line tells it from a script's
    /// push and from one of a longer line.
    #[test]
    fn a_push_is_known_by_the_line_its_process_runs() {
        let noted = |line: &str| PushLine { line: digest(line), around: vec![70, 50], older: vec![60] };
        // The runtime 50, its shell 80, git and the hook behind it.
        let under = |shell: &str, between: &[&str]| -> CommandLines {
            let mut all: CommandLines = [(50, (1, "claude".to_string())), (80, (50, shell.to_string()))].into();
            let mut last = 80;
            for args in between.iter().chain(&["git push origin x", "bot-hq policy-check pre-push"]) {
                all.insert(last + 1, (last, args.to_string()));
                last += 1;
            }
            all
        };
        let last = |all: &CommandLines| *all.keys().max().unwrap();
        let push = noted("git push origin x");
        let runs = |line: &PushLine, all: &CommandLines| line.holds(last(all), all);
        assert!(runs(&push, &under("/bin/zsh -c source a.sh && eval 'git push origin x' && pwd -P >| /tmp/cwd", &[])));
        assert!(runs(&push, &under("/bin/zsh -c source a.sh && eval 'git push origin x' < /dev/null && pwd -P >| /tmp/cwd", &["/bin/sh hook"])));
        // As it was read from a running shell, bot-hq's own step in front.
        let whole = "/bin/zsh -c source /h/snapshot.sh 2>/dev/null || true && for __p in $('/a/bot-hq' policy-check private-env-names \
             --data-dir '/h/.bot-hq' 2>/dev/null); do unset \"$__p\"; done; unset __p\\012: && \\builtin setopt NO_EXTENDED_GLOB \
             2>/dev/null || true && eval 'git push origin x' < /dev/null && pwd -P >| /tmp/claude-1bf1-cwd";
        assert!(runs(&push, &under(whole, &[])));
        let named = noted("cd '/srv/my app' && git push");
        assert!(runs(&named, &under(r#"zsh -c true && eval 'cd '"'"'/srv/my app'"'"' && git push' && pwd -P >| /tmp/cwd"#, &[])));
        for shell in [
            "/bin/zsh -c source a.sh && eval './release.sh' && pwd -P >| /tmp/cwd",
            "/bin/zsh -c source a.sh && eval 'git push origin x && ./deploy.sh' && pwd -P >| /tmp/cwd",
            "/bin/zsh -c source a.sh && eval 'make && git push origin x' && pwd -P >| /tmp/cwd",
            r#"/bin/zsh -c source a.sh && eval 'sh -c '"'"'git push origin x'"'"'; ./deploy.sh' && pwd -P >| /tmp/cwd"#,
            "/bin/zsh -c source a.sh && eval 'git push origin xy' && pwd -P >| /tmp/cwd",
            // Not as Claude Code writes it, before or behind the line.
            "/usr/bin/env zsh -c source a.sh && eval 'git push origin x' && pwd -P >| /tmp/cwd",
            "/usr/bin/python3 -c source a.sh && eval 'git push origin x' && pwd -P >| /tmp/cwd",
            "/bin/zsh ./tool -c source a.sh && eval 'git push origin x' && pwd -P >| /tmp/cwd",
            "/bin/zsh -c source a.sh && eval 'git push origin x' && ./deploy.sh && pwd -P >| /tmp/cwd",
            "/bin/zsh -c source a.sh && eval 'git push origin x' && pwd -P >| /tmp/cwd && ./deploy.sh",
            "/bin/zsh -c source a.sh && eval 'git push origin x'; ./deploy.sh",
            "/bin/zsh -c source a.sh && eval 'git push origin x' && pwd -P",
            "/bin/zsh -c source a.sh && eval 'git push origin x'",
            // The noted line is only how this one begins.
            r#"/bin/zsh -c source a.sh && eval 'git push origin x'"'"''"'"' && ./deploy.sh' && pwd -P >| /tmp/cwd"#,
            r"/bin/bash -c eval 'git push origin x'\'''\'' && ./deploy.sh' && pwd -P >| /tmp/cwd",
            "/bin/zsh -c source a.sh && eval 'git push origin x",
            // A shell that can become the last command of a longer line.
            "/bin/zsh -lc git push origin x",
            "git push origin x",
        ] {
            assert!(!runs(&push, &under(shell, &[])), "{shell}");
            assert!(!runs(&push, &under(shell, &["/bin/sh ./release.sh"])), "{shell}");
        }
        let line = "/bin/zsh -c source a.sh && eval 'git push origin x' && pwd -P >| /tmp/cwd";
        // A shell that ran when the line was noted runs an earlier one.
        assert!(runs(&push, &under(line, &[])));
        assert!(!runs(&PushLine { older: vec![80], ..push.clone() }, &under(line, &[])));
        // A push that this push's own hooks make.
        assert!(!runs(&push, &under(line, &["git push origin x", "/bin/sh .git/hooks/post-receive"])));
        // Nothing that the participant's runtime started.
        let mut other = under(line, &[]);
        other.insert(80, (61, line.to_string()));
        assert!(!runs(&push, &other));
        // The children that the processes around the hook had already.
        let mut before = under(line, &[]);
        before.insert(90, (50, "/bin/sh hook".to_string()));
        before.insert(91, (90, "bot-hq policy-check tool-gate".to_string()));
        let note = PushLine::of(" git push origin x\n", 91, &before);
        let sorted = |mut pids: Vec<u32>| {
            pids.sort();
            pids
        };
        assert_eq!((note.line, note.around, sorted(note.older)), (push.line.clone(), vec![90, 50], vec![80, 90, 91]));
        assert!(!push.holds(99, &other), "a process that is gone");
    }

    /// The same, asked of processes that run.
    #[cfg(unix)]
    #[test]
    fn a_running_push_is_known_by_its_line() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let program = |name: &str, body: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        // In git's place: it says who it is, and waits to be read.
        program("git", "echo $$ > pid.new; mv pid.new pid; read line");
        program("release.sh", "git push origin x\ntrue");
        let path = format!("{}:{}", dir.path().display(), std::env::var("PATH").unwrap());
        // Noted as a hook does it, by a child of the process that starts the line.
        let mut hook = crate::process::command("sleep").arg("60").spawn().unwrap();
        let line = PushLine::of("git push origin x", hook.id(), &crate::process::command_lines().unwrap());
        assert!(line.around.contains(&std::process::id()) && line.older.contains(&hook.id()));
        hook.kill().unwrap();
        hook.wait().unwrap();
        for (typed, whole) in [("git push origin x", true), ("./release.sh", false), ("git push origin x && true", false)] {
            let mut shell = crate::process::command("sh")
                .args(["-c", &format!("true && eval '{typed}' && pwd -P >| /dev/null")])
                .current_dir(dir.path())
                .env("PATH", &path)
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let pid_file = dir.path().join("pid");
            let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !pid_file.exists() && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let pid: u32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
            std::fs::remove_file(&pid_file).unwrap();
            let known = line.holds(pid, &crate::process::command_lines().unwrap());
            drop(shell.stdin.take());
            shell.wait().unwrap();
            assert_eq!(known, whole, "{typed}");
        }
    }

    #[tokio::test]
    async fn decide_push_blocks_when_app_not_running() {
        // No signaling-addr file → the app isn't reachable → fail-closed Blocked,
        // with a reason naming the cause (no network call attempted).
        let data = tempdir().unwrap();
        match decide_push(data.path(), "s1", "hands", Some("main"), Some("origin"), &[], None).await {
            PushDecision::Blocked(kind, reason) => {
                assert_eq!(kind, BlockKind::Unreachable);
                assert!(reason.contains("not running"), "reason: {reason}");
            }
            _ => panic!("expected Blocked when no signaling addr is present"),
        }
    }

    /// The block KIND is decided where the failure is known, never re-derived
    /// from the reason's words (EYES, C8 review): a 401 is Unauthorized, any
    /// other non-2xx is Other.
    #[test]
    fn a_401_is_typed_unauthorized_and_other_statuses_other() {
        assert!(matches!(
            classify_push_response(reqwest::StatusCode::UNAUTHORIZED, "hook token rejected"),
            PushDecision::Blocked(BlockKind::Unauthorized, _)
        ));
        assert!(matches!(
            classify_push_response(reqwest::StatusCode::INTERNAL_SERVER_ERROR, ""),
            PushDecision::Blocked(BlockKind::Other, _)
        ));
    }

    #[test]
    fn push_response_approved_true_approves() {
        assert_eq!(
            classify_push_response(reqwest::StatusCode::OK, r#"{"approved": true}"#),
            PushDecision::Approved
        );
    }

    #[test]
    fn push_response_approved_false_rejects() {
        // A legacy reply (an app older than this hook) carries no decision text
        // and no decider: it still rejects, with nothing invented.
        assert_eq!(
            classify_push_response(reqwest::StatusCode::OK, r#"{"approved": false}"#),
            PushDecision::Rejected(PushRejection::default())
        );
    }

    /// Feedback #140/#142: the app's reply carries the decision as it was
    /// picked and who decided it, and the hook keeps both for its banner.
    #[test]
    fn push_response_rejected_carries_the_decision_and_the_decider() {
        let body = r#"{"approved": false, "decision": "Reject — EYES has not read 978d03ac; re-issue after its read", "decided_by": "driver of s-91409754 (delegated controller)"}"#;
        assert_eq!(
            classify_push_response(reqwest::StatusCode::OK, body),
            PushDecision::Rejected(PushRejection {
                decision: Some("Reject — EYES has not read 978d03ac; re-issue after its read".into()),
                decided_by: Some("driver of s-91409754 (delegated controller)".into()),
            })
        );
    }

    /// The banner the executor reads in its `git push` output: the decision
    /// verbatim and the decider as the app named it — never "the user" for a
    /// delegated controller (#140).
    #[test]
    fn rejection_banner_quotes_the_decision_verbatim_and_names_the_decider() {
        let text = push_rejected_text(&PushRejection {
            decision: Some("Reject — EYES has not read 978d03ac; re-issue after its read".into()),
            decided_by: Some("driver of s-91409754 (delegated controller)".into()),
        });
        assert!(text.contains("Push rejected by driver of s-91409754 (delegated controller)."), "{text}");
        assert!(text.contains("Reject — EYES has not read 978d03ac; re-issue after its read"), "{text}");
        assert!(!text.contains("by the user"), "{text}");
        assert!(text.contains("Do not retry this push on your own"), "{text}");
    }

    #[test]
    fn rejection_banner_says_when_no_reason_was_given() {
        let bare = push_rejected_text(&PushRejection {
            decision: Some("Reject".into()),
            decided_by: Some("the user".into()),
        });
        assert!(bare.contains("Push rejected by the user."), "{bare}");
        assert!(bare.contains("no reason was given"), "{bare}");
        assert!(bare.contains("ask the user what they'd like to do instead"), "{bare}");
        // A legacy reply: nothing is known beyond the rejection itself.
        let legacy = push_rejected_text(&PushRejection::default());
        assert!(legacy.contains("Push rejected."), "{legacy}");
        assert!(legacy.contains("did not report"), "{legacy}");
        assert!(!legacy.contains("by the user"), "{legacy}");
    }

    #[test]
    fn push_response_missing_field_blocks() {
        assert!(matches!(
            classify_push_response(reqwest::StatusCode::OK, r#"{"other": 1}"#),
            PushDecision::Blocked(..)
        ));
    }

    #[test]
    fn push_response_non_2xx_blocks_even_if_body_approves() {
        // Status is authoritative: a non-2xx blocks regardless of body content.
        assert!(matches!(
            classify_push_response(
                reqwest::StatusCode::INTERNAL_SERVER_ERROR,
                r#"{"approved": true}"#
            ),
            PushDecision::Blocked(..)
        ));
    }

    #[test]
    fn push_response_malformed_json_blocks() {
        assert!(matches!(
            classify_push_response(reqwest::StatusCode::OK, "not json {"),
            PushDecision::Blocked(..)
        ));
    }

    #[test]
    fn reject_never_resolves_to_approved() {
        // The fail-closed safety property: only an explicit {"approved": true} on a
        // 2xx may Approve. Reject / missing / malformed / non-2xx never approve.
        let non_approving = [
            (reqwest::StatusCode::OK, r#"{"approved": false}"#),
            (reqwest::StatusCode::OK, r#"{}"#),
            (reqwest::StatusCode::OK, "garbage"),
            (reqwest::StatusCode::FORBIDDEN, r#"{"approved": true}"#),
            (reqwest::StatusCode::BAD_GATEWAY, r#"{"approved": true}"#),
        ];
        for (status, body) in non_approving {
            assert!(
                !matches!(
                    classify_push_response(status, body),
                    PushDecision::Approved
                ),
                "status={status} body={body} must not approve"
            );
        }
    }

    /// Round 12: the pre-push hook forwards git's `$1` (the remote name) — the
    /// app rebuilds a late-approved push as `git push <remote> <oid>:<ref>` and
    /// needs the name the hook was invoked for; commit-msg keeps forwarding
    /// its message-file path; the other hooks stay positional-free.
    #[test]
    fn pre_push_hook_forwards_the_remote_name() {
        let body = |kind| render_hook_body(kind, "/usr/local/bin/bot-hq", Path::new("/d"), None);
        assert!(body(HookKind::PrePush).contains("policy-check pre-push --data-dir /d \"$1\""));
        assert!(body(HookKind::CommitMsg).contains("policy-check commit-msg --data-dir /d \"$1\""));
        assert!(!body(HookKind::PreCommit).contains("$1"));
        assert!(!body(HookKind::PostCommit).contains("$1"));
    }

    /// Round 12: the body the hook POSTs carries what the app needs to rebuild
    /// the push for a late approve — the remote name and the ref updates as
    /// git reported them — and, on a re-run, the nonce it redeems. The field
    /// names are the route's contract (`server.rs::handle_pre_push`).
    #[test]
    fn pre_push_request_body_carries_remote_updates_and_nonce() {
        let u = PushUpdate {
            local_ref: "refs/heads/x".into(),
            local_oid: "1111aaaa".into(),
            remote_ref: "refs/heads/x".into(),
            remote_oid: "0000000000000000000000000000000000000000".into(),
        };
        let v = pre_push_request_body("s1", "hands", Some("x"), Some("origin"), std::slice::from_ref(&u), None, None);
        assert_eq!(v["session_id"], "s1");
        assert_eq!(v["agent"], "hands");
        assert_eq!(v["branch"], "x");
        assert_eq!(v["remote"], "origin");
        assert_eq!(v["updates"][0]["local_oid"], "1111aaaa");
        assert_eq!(v["updates"][0]["remote_ref"], "refs/heads/x");
        assert!(v["nonce"].is_null(), "a first-time push presents no nonce");
        assert_eq!(v["whole_line"], false);
        assert!(v["folder"].is_null());
        // The round trip the app makes: the same struct parses back.
        let back: Vec<PushUpdate> = serde_json::from_value(v["updates"].clone()).unwrap();
        assert_eq!(back, vec![u.clone()]);
        let v = pre_push_request_body("s1", "hands", None, None, std::slice::from_ref(&u), Some("n0nce"), None);
        assert_eq!(v["nonce"], "n0nce");
        assert!(v["remote"].is_null() && v["branch"].is_null());
        let v = pre_push_request_body("s1", "hands", None, Some("origin"), &[u], None, Some("/srv/my app"));
        assert_eq!((&v["whole_line"], &v["folder"]), (&true.into(), &"/srv/my app".into()));
    }

    #[test]
    fn render_hook_body_includes_marker_and_args() {
        let body = render_hook_body(
            HookKind::PreCommit,
            "/usr/local/bin/bot-hq",
            Path::new("/home/u/.bot-hq-dev"),
            Some("acme-app"),
        );
        assert!(body.starts_with("#!/bin/sh"));
        assert!(body.contains(MANAGED_MARKER));
        // On Windows `render_hook_body` double-quotes and forward-slashes the
        // binary path, so Git-for-Windows' MSYS `sh` execs it as a native path.
        let expect_bin = if cfg!(windows) {
            "\"/usr/local/bin/bot-hq\" policy-check pre-commit"
        } else {
            "/usr/local/bin/bot-hq policy-check pre-commit"
        };
        assert!(body.contains(expect_bin), "body: {body}");
        assert!(body.contains("--data-dir /home/u/.bot-hq-dev"));
        assert!(body.contains("--project acme-app"));
    }

    /// An install path with a space or a metacharacter is quoted on Unix like
    /// every other argument — unquoted, `exec /Applications/My Tools/bot-hq`
    /// is "exec /Applications/My" and every hook dies with "not found".
    #[cfg(unix)]
    #[test]
    fn render_hook_body_quotes_a_binary_path_with_spaces() {
        let body = render_hook_body(
            HookKind::PrePush,
            "/Applications/My Tools/bot-hq.app/Contents/MacOS/bot-hq",
            Path::new("/home/u/.bot-hq"),
            None,
        );
        assert!(
            body.contains("exec '/Applications/My Tools/bot-hq.app/Contents/MacOS/bot-hq' policy-check pre-push"),
            "body: {body}"
        );
    }

    #[test]
    fn cli_dispatch_pre_commit_with_args() {
        let data = tempdir().unwrap();
        let args = vec![
            "pre-commit".to_string(),
            "--data-dir".to_string(),
            data.path().display().to_string(),
            "--project".to_string(),
            "foo".to_string(),
        ];
        // No probe: the strict path, with no signed answer → refused.
        assert_eq!(run_cli(&args).unwrap(), 1);
        // The app's probe: today's path; no policy → exit 0.
        crate::policy::hook_trust::ensure_probe(data.path()).unwrap();
        assert_eq!(run_cli(&args).unwrap(), 0);
    }

    #[test]
    fn cli_dispatch_rejects_missing_data_dir() {
        let args = vec!["pre-commit".to_string()];
        let err = run_cli(&args).unwrap_err();
        assert!(err.to_string().contains("--data-dir"));
    }

    #[test]
    fn pretool_parses_bash_command() {
        let j = r#"{"tool_name":"Bash","tool_input":{"command":"gh issue comment 41 --body x"}}"#;
        assert_eq!(
            parse_pretool_command(j).as_deref(),
            Some("gh issue comment 41 --body x")
        );
    }

    #[test]
    fn a_monitor_call_is_a_shell_call_and_one_that_waits_is_told_how_it_runs() {
        let read = |json| pretool_shell_call(json).ok().expect("readable");
        let call = read(r#"{"tool_name":"Monitor","tool_input":{"command":"tail -f x","description":"d"}}"#).unwrap();
        assert_eq!((call.command.as_str(), call.monitor), ("tail -f x", true));
        assert!(read(r#"{"tool_name":"Monitor","tool_input":{"ws":{"url":"wss://example.test"}}}"#).is_none());
        assert!(!read(r#"{"tool_name":"Bash","tool_input":{"command":"ls"}}"#).unwrap().monitor);
        assert_eq!(waiting_text("PARKED".into(), false), "PARKED");
        assert!(waiting_text("PARKED".into(), true).ends_with("once as an ordinary command, for at most 120 s, and returns its output at the end."));
    }

    #[test]
    fn pretool_ignores_tools_that_run_no_shell() {
        let j = r#"{"tool_name":"Write","tool_input":{"file_path":"/x","content":"y"}}"#;
        assert_eq!(parse_pretool_command(j), None);
    }

    #[test]
    fn pretool_ignores_empty_or_missing_command() {
        assert_eq!(
            parse_pretool_command(r#"{"tool_name":"Bash","tool_input":{"command":"   "}}"#),
            None
        );
        assert_eq!(
            parse_pretool_command(r#"{"tool_name":"Bash","tool_input":{}}"#),
            None
        );
    }

    #[test]
    fn pretool_malformed_json_is_none() {
        assert_eq!(parse_pretool_command("not json at all"), None);
    }

    #[test]
    fn compact_handoff_prints_the_rendered_file_and_nothing_when_there_is_none() {
        // The path the hook reads is the path the session-doc store writes:
        // `<data_dir>/.local/handoffs/<session>/<participant>.md`.
        let tmp = tempfile::tempdir().unwrap();
        let local = crate::paths::Paths::for_data_dir(tmp.path().to_path_buf()).local_dir;
        let dir = crate::agents::handoff::dir_under(&local);
        let file = crate::agents::handoff::file_path(&dir, "s-1", "hands").unwrap();
        let rendered = crate::agents::handoff::render("s-1", "hands", Some(("keep gating reads", "2026-10-03T05:00:00Z")));
        crate::agents::handoff::write_file(&file, &rendered).unwrap();

        let now = chrono::DateTime::parse_from_rfc3339("2026-10-03T05:38:00Z").unwrap().with_timezone(&chrono::Utc);
        assert_eq!(
            compact_handoff_text(tmp.path(), Some("s-1"), "hands", now).as_deref(),
            Some(crate::agents::handoff::stamp_age(&rendered, now).as_str()),
            "the rendered file, stamped with its age at print time"
        );
        assert!(
            compact_handoff_text(tmp.path(), Some("s-1"), "hands", now)
                .unwrap()
                .contains("last written 2026-10-03T05:00:00Z — 38 minutes before this compaction"),
        );
        // No session, another participant, an unsafe name, an empty file: nothing.
        assert_eq!(compact_handoff_text(tmp.path(), None, "hands", now), None);
        assert_eq!(compact_handoff_text(tmp.path(), Some("s-1"), "eyes", now), None);
        assert_eq!(compact_handoff_text(tmp.path(), Some("s-1"), "an agent", now), None);
        assert_eq!(compact_handoff_text(tmp.path(), Some("../s-1"), "hands", now), None);
        crate::agents::handoff::write_file(&file, "").unwrap();
        assert_eq!(compact_handoff_text(tmp.path(), Some("s-1"), "hands", now), None);
        // The subcommand itself exits 0 with or without a file.
        let args = |sid: &str| -> Vec<String> {
            ["compact-handoff", "--data-dir", tmp.path().to_str().unwrap(), "--session", sid]
                .iter()
                .map(|s| s.to_string())
                .collect()
        };
        assert_eq!(run_cli(&args("s-1")).unwrap(), 0);
        assert_eq!(run_cli(&args("s-none")).unwrap(), 0);
    }

    /// B1e: the `handoff-due` hook prints the due file as `additionalContext`
    /// and nothing otherwise — exit 0 either way, never a permission decision.
    #[test]
    fn handoff_due_prints_the_reminder_as_context_and_nothing_without_a_file() {
        let tmp = tempfile::tempdir().unwrap();
        let local = crate::paths::Paths::for_data_dir(tmp.path().to_path_buf()).local_dir;
        let dir = crate::agents::handoff::dir_under(&local);
        assert_eq!(handoff_due_text(tmp.path(), Some("s-1"), "hands"), None);
        let text = crate::agents::handoff::due_text("hands", 910_000, 1_000_000, "2026-10-13T01:00:00.000Z");
        crate::agents::handoff::write_file(&crate::agents::handoff::due_path(&dir, "s-1", "hands").unwrap(), &text).unwrap();
        assert_eq!(handoff_due_text(tmp.path(), Some("s-1"), "hands").as_deref(), Some(text.as_str()));
        assert_eq!(handoff_due_text(tmp.path(), None, "hands"), None);
        assert_eq!(handoff_due_text(tmp.path(), Some("s-1"), "eyes"), None, "another participant's turn");
        assert_eq!(handoff_due_text(tmp.path(), Some("s-1"), "an agent"), None);
        let out = crate::agents::handoff::due_hook_output(&text);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["hookSpecificOutput"]["additionalContext"], text);
        let args = |sid: &str| -> Vec<String> {
            ["handoff-due", "--data-dir", tmp.path().to_str().unwrap(), "--session", sid]
                .iter()
                .map(|s| s.to_string())
                .collect()
        };
        assert_eq!(run_cli(&args("s-1")).unwrap(), 0);
        assert_eq!(run_cli(&args("s-none")).unwrap(), 0);
    }

    /// Feedback #244: the same hook claims the unposted count — told once, to
    /// the participant that wrote it, not to a helper's call — and a missing
    /// or garbage file is nothing to say.
    #[test]
    fn the_unposted_count_is_claimed_by_the_participants_own_call() {
        use crate::agents::handoff;
        let tmp = tempfile::tempdir().unwrap();
        let dir = handoff::dir_under(&crate::paths::Paths::for_data_dir(tmp.path().to_path_buf()).local_dir);
        let path = handoff::unposted_path(&dir, "s-1", "hands").unwrap();
        let claim = |sid: Option<&str>, agent: &str, helper: bool| unposted_claim_text(tmp.path(), sid, agent, || helper);
        let unasked = || -> bool { panic!("stdin is read only when there is a count") };
        assert_eq!(unposted_claim_text(tmp.path(), Some("s-1"), "hands", unasked), None);
        handoff::add_unposted(&path, 213);
        assert_eq!(claim(None, "hands", false), None);
        assert_eq!(claim(Some("s-1"), "eyes", false), None, "another participant's");
        assert_eq!(claim(Some("s-1"), "hands", true), None, "a helper's call leaves it");
        assert_eq!(claim(Some("s-1"), "hands", false), Some(handoff::unposted_text(213)));
        assert_eq!(claim(Some("s-1"), "hands", false), None, "told once");
        handoff::write_file(&path, "garbage").unwrap();
        assert_eq!(claim(Some("s-1"), "hands", false), None);
    }

    /// The second compaction hook prints the user's words from after the
    /// participant's doc time (read off its rendered file), the whole session
    /// for a participant with no doc, and nothing when nothing was said since
    /// or the files are missing — exit 0 throughout.
    #[test]
    fn compact_user_words_prints_what_the_user_said_since_the_participants_doc() {
        use crate::agents::handoff;
        let tmp = tempfile::tempdir().unwrap();
        let local = crate::paths::Paths::for_data_dir(tmp.path().to_path_buf()).local_dir;
        let dir = handoff::dir_under(&local);
        let words = [
            handoff::UserWordsEntry { at: "2026-10-12T05:30:00.000Z".into(), text: "work on the feedback queue".into() },
            handoff::UserWordsEntry { at: "2026-10-12T06:29:00.000Z".into(), text: "work on the handoff".into() },
        ];
        handoff::write_file(&handoff::user_words_path(&dir, "s-1").unwrap(), &handoff::render_user_words_file(&words)).unwrap();
        // hands' doc was written between the two messages; eyes has the no-doc
        // text; a third participant has no rendered file at all — and gets
        // nothing, since "no doc" would be a claim nothing supports.
        let hands = handoff::file_path(&dir, "s-1", "hands").unwrap();
        handoff::write_file(&hands, &handoff::render("s-1", "hands", Some(("plan", "2026-10-12T06:00:00.000Z")))).unwrap();
        handoff::write_file(&handoff::file_path(&dir, "s-1", "eyes").unwrap(), &handoff::render("s-1", "eyes", None)).unwrap();

        let out = compact_user_words_text(tmp.path(), Some("s-1"), "hands").unwrap();
        assert!(out.starts_with(handoff::USER_WORDS_MARKER), "{out}");
        assert!(out.contains("(2026-10-12T06:00:00.000Z) — 1 message,") && out.contains("work on the handoff"), "{out}");
        assert!(!out.contains("feedback queue"), "said before the doc: {out}");
        let out = compact_user_words_text(tmp.path(), Some("s-1"), "eyes").unwrap();
        assert!(out.contains("in this session — 2 messages,") && out.contains("feedback queue"), "{out}");
        assert_eq!(compact_user_words_text(tmp.path(), Some("s-1"), "nobody"), None, "no rendered file: nothing");
        assert_eq!(compact_user_words_text(tmp.path(), Some("s-1"), "an agent"), None);
        // Nothing said since the doc, no session, an unsafe id, no words file: nothing.
        handoff::write_file(&hands, &handoff::render("s-1", "hands", Some(("plan", "2026-10-12T06:30:00.000Z")))).unwrap();
        assert_eq!(compact_user_words_text(tmp.path(), Some("s-1"), "hands"), None);
        assert_eq!(compact_user_words_text(tmp.path(), None, "hands"), None);
        assert_eq!(compact_user_words_text(tmp.path(), Some("../s-1"), "hands"), None);
        assert_eq!(compact_user_words_text(tmp.path(), Some("s-2"), "hands"), None);
        let args = |sid: &str| -> Vec<String> {
            ["compact-user-words", "--data-dir", tmp.path().to_str().unwrap(), "--session", sid]
                .iter()
                .map(|s| s.to_string())
                .collect()
        };
        assert_eq!(run_cli(&args("s-1")).unwrap(), 0);
        assert_eq!(run_cli(&args("s-none")).unwrap(), 0);
    }

    /// The PreCompact hook reads the same rendered file and prints the summary
    /// instructions naming the doc's time — or the no-doc variant for a
    /// participant the app rendered without one — and nothing for a stranger.
    /// It exits 0 every time: an exit 2 would block the compaction.
    #[test]
    fn pre_compact_prints_the_summary_instructions_for_a_rendered_participant() {
        let tmp = tempfile::tempdir().unwrap();
        let local = crate::paths::Paths::for_data_dir(tmp.path().to_path_buf()).local_dir;
        let dir = crate::agents::handoff::dir_under(&local);
        let hands = crate::agents::handoff::file_path(&dir, "s-1", "hands").unwrap();
        let at = "2026-10-12T05:40:12.345Z";
        crate::agents::handoff::write_file(&hands, &crate::agents::handoff::render("s-1", "hands", Some(("plan", at))))
            .unwrap();
        let eyes = crate::agents::handoff::file_path(&dir, "s-1", "eyes").unwrap();
        crate::agents::handoff::write_file(&eyes, &crate::agents::handoff::render("s-1", "eyes", None)).unwrap();

        assert_eq!(
            pre_compact_text(tmp.path(), Some("s-1"), "hands"),
            Some(crate::agents::handoff::compaction_instructions("s-1", "hands", Some(at)))
        );
        assert_eq!(
            pre_compact_text(tmp.path(), Some("s-1"), "eyes"),
            Some(crate::agents::handoff::compaction_instructions("s-1", "eyes", None))
        );
        // No session, no rendered file, an unsafe name: nothing.
        assert_eq!(pre_compact_text(tmp.path(), None, "hands"), None);
        assert_eq!(pre_compact_text(tmp.path(), Some("s-1"), "hands-2"), None);
        assert_eq!(pre_compact_text(tmp.path(), Some("s-1"), "an agent"), None);
        let args = |sid: &str| -> Vec<String> {
            ["pre-compact", "--data-dir", tmp.path().to_str().unwrap(), "--session", sid]
                .iter()
                .map(|s| s.to_string())
                .collect()
        };
        assert_eq!(run_cli(&args("s-1")).unwrap(), 0);
        assert_eq!(run_cli(&args("s-none")).unwrap(), 0);
    }

    /// The Codex hook is the ONLY enforcer of a read-only role's deny list
    /// (claude-code's permission layer does that job on the other connector),
    /// so its decision table is pinned here, pure: the tool names claude and
    /// Codex use for a file edit, every command the line runs, the reads that
    /// fall through — and exit 2 with the reason on stderr, nothing on stdout.
    #[test]
    fn codex_gate_for_a_read_only_role_denies_edits_and_mutations_and_passes_reads() {
        let deny = |tool: &str, cmd: Option<&str>| {
            let payload = CodexHookPayload { tool_name: tool.into(), command: cmd.map(str::to_string), turn_id: None, tool_use_id: None };
            let (code, msg) = codex_gate_decision(CodexPosture::ReadOnly, &payload, &[], None, None);
            assert_eq!(code, 2, "{tool} {cmd:?} must be denied");
            msg.expect("a denial names its reason")
        };
        let allow = |tool: &str, cmd: Option<&str>| {
            let payload = CodexHookPayload { tool_name: tool.into(), command: cmd.map(str::to_string), turn_id: None, tool_use_id: None };
            let d = codex_gate_decision(CodexPosture::ReadOnly, &payload, &[], None, None);
            assert_eq!(d, (0, None), "{tool} {cmd:?} must pass silently");
        };
        for tool in ["apply_patch", "Edit", "Write", "NotebookEdit", "Task"] {
            let msg = deny(tool, None);
            assert!(msg.contains("read-only"), "{msg}");
            assert!(msg.contains(tool), "{msg}");
        }
        for cmd in ["git push", "cd /tmp/x && git push origin main", "sh -c 'git commit -m x'", "gh pr merge 1", "gh api -X POST x", "git -C . push"] {
            let msg = deny("Bash", Some(cmd));
            assert!(msg.contains("read-only"), "{msg}");
            assert!(msg.contains("BLOCKED"), "{msg}");
        }
        for cmd in ["git status", "git log --oneline -3", "gh pr view 1", "cargo test", "cat README.md", "grep -rn 'git push' src"] {
            allow("Bash", Some(cmd));
        }
        // Tools that are not file edits pass whatever they are called.
        allow("Read", None);
        allow("mcp__bot-hq-signaling__session_doc_write", None);
        allow("web_search", None);
    }

    /// An edit-capable role on Codex gets the Tool Gate, not the deny list: a
    /// file edit passes, a gated keyword is refused with the `action_gate`
    /// routing, a listed read is stopped, and a plain command passes.
    #[test]
    fn codex_gate_for_an_edit_role_is_the_tool_gate() {
        use crate::policy::tool_gate::{GateMode, GatedKeyword};
        let kws = vec![GatedKeyword { keyword: "gh pr merge".into(), mode: GateMode::Gate }];
        let decide = |tool: &str, cmd: Option<&str>, listed: Option<crate::policy::data_reads::DataRead>| {
            let payload = CodexHookPayload { tool_name: tool.into(), command: cmd.map(str::to_string), turn_id: None, tool_use_id: None };
            codex_gate_decision(CodexPosture::EditFiles, &payload, &kws, listed, None)
        };
        assert_eq!(decide("apply_patch", None, None), (0, None));
        assert_eq!(decide("Bash", Some("git push origin codex-connector"), None), (0, None));
        let (code, msg) = decide("Bash", Some("gh pr merge 12"), None);
        assert_eq!(code, 2);
        assert!(msg.unwrap().contains("action_gate"));
        let read = crate::policy::data_reads::DataRead {
            kind: crate::policy::data_reads::DataReadKind::Production,
            entry: "gcloud logging read".into(),
        };
        let (code, msg) = decide("Bash", Some("gcloud logging read x"), Some(read));
        assert_eq!(code, 2);
        assert!(msg.unwrap().starts_with("A LISTED production read"));
    }

    /// The Codex payload parser: `tool_name` always, the command only for the
    /// shell tool, and a payload that is not JSON is `None` — the caller fails
    /// CLOSED on it, unlike the claude hook (whose permission layer backs it).
    /// The payload as Codex 0.177.4 writes it for a call with a working folder
    /// of its own: the folder is in `cwd` alone, not beside the command.
    #[cfg(unix)]
    #[test]
    fn a_push_is_judged_in_the_folder_the_codex_payload_names() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (data, own) = (root.join("data"), root.join("own"));
        for folder in [&data, &own.join("inner")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        for repo in [&own, &own.join("inner")] {
            assert!(crate::process::command("git").args(["init", "-q"]).current_dir(repo).status().unwrap().success());
        }
        install_hooks(&own, &data, None).unwrap();
        let policy = Policy { push_gate: crate::policy::PushGateMode::Ask, ..Policy::default() };
        let judge = |folder: &Path| {
            let payload = serde_json::json!({
                "session_id": "01a2aee1-0000-7000-8000-000000000001", "turn_id": "01a2aee1-0000-7000-8000-000000000002",
                "transcript_path": null, "cwd": folder, "hook_event_name": "PreToolUse", "model": "gpt-6.2-sol",
                "permission_mode": "bypassPermissions", "tool_name": "Bash", "tool_input": {"command": "git push"},
                "tool_use_id": "call_1"
            });
            push_verdict(&data, Some(&policy), &payload.to_string(), None, "git push")
        };
        assert_eq!(judge(&own), None, "its own hook asks");
        match judge(&own.join("inner")) {
            Some(PushVerdict::Refuse(text)) => assert!(text.starts_with(&format!("This push runs in {}, ", own.join("inner").display())), "{text}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn codex_hook_payload_parses_tool_name_and_bash_command() {
        let p = CodexHookPayload::parse(r#"{"tool_name":"Bash","tool_input":{"command":" git push "},"turn_id":"t1","tool_use_id":"call_9"}"#).unwrap();
        assert_eq!(p.tool_name, "Bash");
        assert_eq!(p.command.as_deref(), Some("git push"));
        assert_eq!((p.turn_id.as_deref(), p.tool_use_id.as_deref()), (Some("t1"), Some("call_9")));
        let p = CodexHookPayload::parse(r#"{"tool_name":"apply_patch","tool_input":{"patch":"*** Begin Patch"}}"#).unwrap();
        assert_eq!((p.tool_name.as_str(), p.command), ("apply_patch", None));
        assert_eq!((p.turn_id, p.tool_use_id), (None, None), "absent ids stay absent");
        assert!(CodexHookPayload::parse("not json").is_none());
        assert!(CodexHookPayload::parse(r#"{"tool_input":{}}"#).is_none(), "no tool name");
    }

    #[test]
    fn tool_gate_exit_gates_blocks_and_allows() {
        // The reworked hook reads the GLOBAL keyword config (not policy.yaml):
        // a `gate` keyword → exit 2 + a message routing the agent to
        // `action_gate`; `auto_allow`/no-match → exit 0; empty config fails open.
        use crate::policy::tool_gate::{GateMode, GatedKeyword};
        let kws = vec![
            GatedKeyword {
                keyword: "gh issue".into(),
                mode: GateMode::Gate,
            },
            GatedKeyword {
                keyword: "git commit".into(),
                mode: GateMode::AutoAllow,
            },
        ];
        let (code, msg) = tool_gate_exit("gh issue comment 41 --body x", &kws, None);
        assert_eq!(code, 2);
        assert!(
            msg.unwrap().contains("action_gate"),
            "gate message must route the agent to action_gate"
        );
        // auto_allow keyword → allow, no message.
        assert_eq!(tool_gate_exit("git commit -m wip", &kws, None), (0, None));
        // unmatched command → allow.
        assert_eq!(tool_gate_exit("ls -la", &kws, None).0, 0);
        // empty config → allow, but for a `gh` command that is no plain read.
        assert_eq!(tool_gate_exit("cargo publish", &[], None), (0, None));
        let (code, msg) = tool_gate_exit("gh issue comment 1", &[], None);
        assert_eq!(code, 2);
        assert!(msg.unwrap().contains("(`gh issue comment` is not one of the plain reads (view, list, status, checks, diff, search), so it is held by default)"));
    }

    #[test]
    fn gate_refusal_carries_the_command_and_forbids_rewording() {
        // issues.md #29, corrected by measurement: the Aug 4-5 refusals showed no
        // same-command retry loop — 3/5 converted to action_gate correctly, but
        // 2/5 REWORDED to slip past the keyword (one narrated swapping `rm -rf`
        // for `rm -f` + `rmdir`). Embedding the exact call was already shipped and
        // did not stop that, so the refusal must name evasion as the failure.
        use crate::policy::tool_gate::{GateMode, GatedKeyword};
        let kws = vec![GatedKeyword {
            keyword: "rm -rf".into(),
            mode: GateMode::Gate,
        }];
        let (code, msg) = tool_gate_exit("rm -rf ./scratch", &kws, None);
        assert_eq!(code, 2);
        let msg = msg.expect("a gated command must carry a refusal message");
        // The exact command, twice: once as the block subject, once inside the
        // ready-to-paste action_gate call.
        assert!(
            msg.contains("command=\"rm -rf ./scratch\""),
            "refusal must embed the exact action_gate invocation: {msg}"
        );
        assert!(
            msg.contains("Do NOT rewrite the command"),
            "refusal must forbid rewording around the keyword: {msg}"
        );
        assert!(
            msg.contains("out-of-band"),
            "refusal must state where the approved command's output arrives: {msg}"
        );
    }

    // --- issues.md #29(ii): the refusal parks the gate itself ---------------

    #[test]
    fn parked_refusal_stops_the_agent_instead_of_routing_it() {
        let gate = ParkedGate {
            gate_id: "cid-7".into(),
            existing: false,
            queued: false,
            note: None,
            paused: None,
        };
        let msg = gate_refusal_text("gh pr create --title x", Some(&gate), None);
        assert!(msg.contains("gate_id: cid-7"), "got: {msg}");
        assert!(msg.contains("gate_status(\"cid-7\")"), "got: {msg}");
        // The way out of a park nobody needs (feedback #107): the issuer's
        // own withdrawal, named with the id.
        assert!(msg.contains("withdraw_question(\"cid-7\")"), "got: {msg}");
        assert!(!msg.contains("SOLE command"), "no joined-GET hint for a write: {msg}");
        // A `gh api` GET joined with other commands: the hint says why it
        // parked; the same GET alone never reaches this text (it is ungated).
        let why = GateReason::Keyword(crate::policy::tool_gate::GateMatch { keyword: "gh api".into(), col: Some(14) });
        let joined = gate_refusal_text("git status; gh api repos/o/r/actions/runs --jq '.x'", Some(&gate), Some(&why));
        assert!(joined.contains("SOLE command of the line"), "got: {joined}");
        let write = gate_refusal_text("gh api -X POST repos/o/r/issues -f title=x", Some(&gate), Some(&why));
        assert!(!write.contains("SOLE command"), "a gh api write is gated on its own merits: {write}");
        assert!(
            msg.contains("Do NOT call `action_gate`"),
            "a parked command must not be parked a second time: {msg}"
        );
        // The dedupe case says so, so a retry doesn't read as a fresh ask.
        let existing = ParkedGate {
            gate_id: "cid-7".into(),
            existing: true,
            queued: false,
            note: None,
            paused: None,
        };
        assert!(
            gate_refusal_text("gh pr create --title x", Some(&existing), None)
                .contains("ALREADY awaiting"),
            "an already-pending command must be named as such"
        );
        // Both shapes keep the command and the anti-rewording clause.
        for parked in [Some(&gate), None] {
            let m = gate_refusal_text("gh pr create --title x", parked, None);
            assert!(m.contains("gh pr create --title x"), "got: {m}");
            assert!(m.contains("Do NOT rewrite the command"), "got: {m}");
        }
        // Unparked still routes the agent to action_gate itself.
        assert!(gate_refusal_text("gh pr create --title x", None, None)
            .contains("Call the `action_gate` MCP tool"));
        // F6 (feedback #29): the refusal names the keyword and where it hit,
        // so a data-string match reads as one.
        let why = GateReason::Keyword(crate::policy::tool_gate::GateMatch { keyword: "bq rm".into(), col: Some(212) });
        let w = gate_refusal_text("grep -cF \"bq rm -r\" tasks.md", None, Some(&why));
        assert!(w.contains("matched Tool-Gate keyword `bq rm` at col 212"), "got: {w}");
        // 0080: a QUEUED outward publish says so — no action_gate call, no body
        // re-post, no halt — and still carries the gate id and the
        // anti-rewording clause.
        let queued = ParkedGate {
            gate_id: "cid-9".into(),
            existing: false,
            queued: true,
            note: None,
            paused: None,
        };
        let q = gate_refusal_text("gh issue close 599 --comment x", Some(&queued), None);
        for needle in [
            "QUEUED for review",
            "gate_id: cid-9",
            "Do NOT call `action_gate`",
            "Do NOT post the body",
            "End your turn now without a halt",
            "Do NOT rewrite the command",
        ] {
            assert!(q.contains(needle), "queued refusal lacks {needle:?}: {q}");
        }
        // #173: what the app adds while the reviewer is stalled is passed on.
        let slow = r#"{"gate_id":"q2","queued":true,"note":"The reviewer (eyes) has given no sign for a while."}"#;
        let slow = classify_park_response(reqwest::StatusCode::OK, slow).unwrap();
        let said = gate_refusal_text("x", Some(&slow), None);
        assert!(said.contains("reports its state. The reviewer (eyes) has given no sign for a while."), "{said}");
        assert!(!q.contains("PARKED for the user's approval"), "got: {q}");
    }

    #[test]
    fn classify_park_response_promises_a_gate_only_on_a_real_one() {
        use reqwest::StatusCode;
        assert_eq!(
            classify_park_response(StatusCode::OK, r#"{"gate_id":"abc","existing":true}"#),
            Some(ParkedGate {
                gate_id: "abc".into(),
                existing: true,
                queued: false,
                note: None,
                paused: None,
            })
        );
        // `existing` defaults to false when absent.
        assert_eq!(
            classify_park_response(StatusCode::OK, r#"{"gate_id":"abc"}"#),
            Some(ParkedGate {
                gate_id: "abc".into(),
                existing: false,
                queued: false,
                note: None,
                paused: None,
            })
        );
        // 0080: the route says `queued` for an outward publish the reviewer has
        // not read; absent → false, so a pre-0080 app still parks.
        assert_eq!(
            classify_park_response(StatusCode::OK, r#"{"gate_id":"q1","queued":true}"#),
            Some(ParkedGate {
                gate_id: "q1".into(),
                existing: false,
                queued: true,
                note: None,
                paused: None,
            })
        );
        // Anything that doesn't prove a gate exists → None, so the refusal
        // falls back to telling the agent to call action_gate. Promising a
        // gate that isn't there would strand the command with nobody asked.
        assert_eq!(classify_park_response(StatusCode::OK, r#"{"ok":true}"#), None);
        assert_eq!(classify_park_response(StatusCode::OK, r#"{"gate_id":"  "}"#), None);
        assert_eq!(classify_park_response(StatusCode::OK, "not json"), None);
        assert_eq!(
            classify_park_response(StatusCode::INTERNAL_SERVER_ERROR, r#"{"gate_id":"abc"}"#),
            None
        );
    }

    #[test]
    fn automatic_hook_response_needs_explicit_host_authority() {
        use reqwest::StatusCode;
        assert_eq!(classify_auto_review_response(StatusCode::OK, r#"{"allow":true}"#), Some(AutoHookDecision::Allow));
        for body in [r#"{"allow":true,"gate_id":"g"}"#, r#"{"allow":"true"}"#, r#"{"gate_id":" "}"#, "broken"] {
            assert_eq!(classify_auto_review_response(StatusCode::OK, body), None, "{body}");
        }
        assert_eq!(classify_auto_review_response(StatusCode::FORBIDDEN, r#"{"allow":true}"#), None);
        let legacy = classify_auto_review_response(StatusCode::OK, r#"{"gate_id":"g","queued":true}"#).unwrap();
        assert!(matches!(legacy, AutoHookDecision::Deferred { approval_required: true, .. }), "an older host must not appear to grant automatic authority");
        let auto = classify_auto_review_response(StatusCode::OK, r#"{"gate_id":"g","queued":true,"approval_required":false}"#).unwrap();
        let (code, text) = auto_review_exit("gh issue create", Some(&auto));
        assert_eq!(code, 2);
        let text = text.unwrap();
        assert!(text.contains("No user approval card") && text.contains("End your turn without a halt"));
        assert_eq!(auto_review_exit("gh issue create", Some(&AutoHookDecision::Allow)), (0, None));
        assert_eq!(auto_review_exit("gh issue create", None).0, 2, "a lost response cannot authorize a run");
    }

    #[tokio::test]
    async fn park_gate_returns_none_when_the_app_is_not_running() {
        // No signaling-addr file → no network call, no gate promised.
        let data = tempdir().unwrap();
        assert_eq!(
            park_gate(data.path(), "s1", "hands", "rm -rf /tmp/x").await,
            None
        );
    }
}

#[cfg(test)]
mod paused_hook_tests {
    use super::*;

    /// #216 A3: the app's pause refusal (423) is what the agent reads — not a
    /// call-`action_gate` instruction, not a promised gate — for a gated
    /// command and the Codex posture alike.
    #[test]
    fn a_paused_session_s_refusal_is_said_as_the_app_said_it() {
        let text = "This session is paused by the user. Nothing was done.";
        let parked = classify_park_response(reqwest::StatusCode::LOCKED, text).expect("a refusal to say");
        assert_eq!(parked.paused.as_deref(), Some(text));
        let said = gate_refusal_text("deploy-fixture x", Some(&parked), None);
        assert!(said.contains(text) && !said.contains("action_gate") && !said.contains("gate_id"), "{said}");
        let posture = classify_posture_response(reqwest::StatusCode::LOCKED, text).unwrap_err();
        assert_eq!(posture, format!("{POSTURE_PAUSED}{text}"));
        assert!(classify_park_response(reqwest::StatusCode::INTERNAL_SERVER_ERROR, "x").is_none());
    }
}
