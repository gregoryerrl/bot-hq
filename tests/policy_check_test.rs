//! The Bash hooks as claude-code runs them: the BUILT binary's `policy-check`
//! subcommand, a PreToolUse payload on stdin, and the exit code and both
//! streams read back. Unit tests pin the lint (`policy::shell_lint`); this
//! pins what the agent's CLI actually receives, which is where a hook's
//! contract lives — exit 2 with the refusal on stderr blocks the call, and a
//! pass must exit 0 with NOTHING on stdout: a printed `allow` decision would
//! skip claude-code's permission layer, which is what enforces a read-only
//! participant's deny list (EYES, s-3158eb35).

use std::io::Write;
use std::process::{Command, Stdio};

/// Run `bot-hq policy-check <sub>` on a Bash payload for `command`, with the
/// agent's login shell set to `shell`. Returns (exit code, stdout, stderr).
fn hook(sub: &str, shell: &str, command: &str) -> (i32, String, String) {
    let data = tempfile::tempdir().unwrap();
    hook_in(data.path(), sub, shell, command)
}

/// [`hook`] against a given data dir (one carrying a policy).
fn hook_in(data: &std::path::Path, sub: &str, shell: &str, command: &str) -> (i32, String, String) {
    hook_with(data, sub, &[], shell, command, None)
}

/// [`hook_in`] with more flags, its command run in `folder`.
fn hook_with(
    data: &std::path::Path,
    sub: &str,
    flags: &[&str],
    shell: &str,
    command: &str,
    folder: Option<&std::path::Path>,
) -> (i32, String, String) {
    let mut payload = serde_json::json!({"tool_name": "Bash", "tool_input": {"command": command}});
    if let Some(folder) = folder {
        payload["cwd"] = folder.to_str().unwrap().into();
    }
    hook_on(data, sub, flags, shell, &payload.to_string())
}

/// [`hook_with`] on a payload as it stands.
fn hook_on(data: &std::path::Path, sub: &str, flags: &[&str], shell: &str, payload: &str) -> (i32, String, String) {
    hook_on_with_env(data, sub, flags, shell, payload, &[])
}

fn hook_on_with_env(data: &std::path::Path, sub: &str, flags: &[&str], shell: &str, payload: &str, env: &[(&str, &str)]) -> (i32, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_bot-hq"))
        .args(["policy-check", sub, "--data-dir", data.to_str().unwrap()])
        .args(flags)
        .env("SHELL", shell)
        // The hook resolves the shell the CLI would use: an override on the
        // test runner's own environment must not decide the case.
        .env_remove("CLAUDE_CODE_SHELL")
        // An agent-run `cargo test` inherits a real session id (round 8).
        .env_remove("BOT_HQ_SESSION_ID")
        .envs(env.iter().copied())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the built binary runs");
    child.stdin.take().unwrap().write_all(payload.as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Exercise the actual two hook processes. The local fixture records each
/// claim, including any mistaken claim by a helper or a rejected tool.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pressing_lines_share_the_reminder_output_only_on_participant_calls() {
    use bot_hq::{agents::handoff, paths::Paths, signaling::HOOK_TOKEN_HEADER};
    use http_body_util::{BodyExt, Full};
    use hyper::{body::{Bytes, Incoming}, Request, Response};
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    let data = tempfile::tempdir().unwrap();
    let paths = Paths::for_data_dir(data.path().to_owned());
    let dir = handoff::dir_under(&paths.local_dir);
    std::fs::create_dir_all(dir.join("worker")).unwrap();
    let ticket = paths.write_hook_token().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    paths.write_signaling_addr(listener.local_addr().unwrap()).unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let hits = count.clone();
    let server = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let service = hyper::service::service_fn(|req: Request<Incoming>| async {
                assert_eq!(req.headers()[HOOK_TOKEN_HEADER], ticket.as_str());
                let reply = if req.uri().path() == "/hooks/posture" {
                    r#"{"edit_files":false,"line_waiting":true}"#
                } else {
                    assert_eq!(req.uri().path(), "/hooks/next-tool");
                    let bytes = req.into_body().collect().await.unwrap().to_bytes();
                    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                    assert_eq!(body["runtime"], 17);
                    assert_eq!(body["session_id"], "worker");
                    assert_eq!(body["agent"], "hands");
                    let n = hits.fetch_add(1, Ordering::SeqCst);
                    if n < 2 { assert_eq!(body["claude_tool"], "tool"); }
                    else { assert_eq!(body["codex_turn"], "turn"); }
                    "pressing line"
                };
                Ok::<_, std::convert::Infallible>(Response::new(Full::new(Bytes::from_static(reply.as_bytes()))))
            });
            let _ = hyper::server::conn::http1::Builder::new().keep_alive(false)
                .serve_connection(hyper_util::rt::TokioIo::new(stream), service).await;
        }
    });
    let run = |sub: &str, payload: &str| hook_on_with_env(data.path(), sub, &["--session", "worker"], "/bin/bash", payload,
        &[("BOT_HQ_AGENT", "hands"), ("BOT_HQ_RUNTIME_ID", "17")]);
    let call = r#"{"tool_name":"Read","tool_input":{},"turn_id":"turn","tool_use_id":"tool"}"#;
    assert_eq!(run("handoff-due", call).1, "", "no Claude hint");
    std::fs::write(dir.join("worker/hands.line"), "").unwrap();
    assert_eq!(run("codex-gate", r#"{"tool_name":"apply_patch","tool_input":{},"turn_id":"turn"}"#).0, 2);
    for sub in ["handoff-due", "codex-gate"] {
        let previous = count.load(Ordering::SeqCst);
        assert_eq!(run(sub, r#"{"tool_name":"Read","agent_id":"helper","turn_id":"turn","tool_use_id":"tool"}"#).1, "");
        assert_eq!(run(sub, r#"{"tool_name":"Read"}"#).1, "");
        assert_eq!(count.load(Ordering::SeqCst), previous);
        for due in [false, true] {
            let path = handoff::due_path(&dir, "worker", "hands").unwrap();
            if due { std::fs::write(&path, "reminder").unwrap(); }
            let mut expected = if due { "reminder\n\n".to_owned() } else { String::new() };
            if due && sub == "handoff-due" {
                handoff::add_unposted(&handoff::unposted_path(&dir, "worker", "hands").unwrap(), 32);
                expected.push_str(&format!("{}\n\n", handoff::unposted_text(32)));
            }
            let (exit, out, error) = run(sub, call);
            assert_eq!(exit, 0, "{sub} {error}");
            assert_eq!(out, handoff::due_hook_output(&(expected + "pressing line")), "{sub}");
            handoff::clear_due(&path);
        }
    }
    assert_eq!(count.load(Ordering::SeqCst), 4);
    server.abort();
}

/// The reviewer's hook (feedback #96): silent on a pass, a blocking refusal
/// with the corrected command on the trap, and nothing at all under bash.
#[test]
fn shell_lint_passes_silently_and_refuses_the_zsh_trap() {
    let (code, out, err) = hook("shell-lint", "/bin/zsh", "git log --oneline -1");
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""), "a pass prints nothing");

    let (code, out, err) = hook("shell-lint", "/bin/zsh", r#"git show "$R:app/x""#);
    assert_eq!(code, 2, "exit 2 blocks the call: {err}");
    assert_eq!(out, "", "the refusal goes to stderr, which the CLI feeds to the agent");
    assert!(err.starts_with("Not a Tool Gate stop"), "{err}");
    assert!(err.contains(r#"git show "${R}:app/x""#), "the corrected command: {err}");

    let (code, out, _) = hook("shell-lint", "/bin/bash", r#"git show "$R:app/x""#);
    assert_eq!((code, out.as_str()), (0, ""), "literal under bash, so not refused");
}

/// The executor's hook keeps its arguments and its behaviour, and lints
/// first — before any keyword match or auto-park.
#[test]
fn the_tool_gate_hook_lints_first_and_still_passes_a_benign_command() {
    let (code, out, err) = hook("tool-gate", "/bin/zsh", r#"git show "$R:app/x""#);
    assert_eq!(code, 2, "{err}");
    assert_eq!(out, "");
    assert!(err.starts_with("Not a Tool Gate stop"), "{err}");

    let (code, out, err) = hook("tool-gate", "/bin/zsh", "echo benign");
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""));
}

/// The hook that decides for a role that may not edit, as claude-code runs it:
/// silent on a read, a refusal for a change in whatever spelling and whatever
/// tool carries the command, and a refusal too when the payload cannot be
/// read, whatever the flags.
#[test]
fn the_read_only_gate_passes_the_reads_and_refuses_what_it_cannot_read() {
    for passes in ["gh api repos/o/r/pulls", "git stash list", "git apply --numstat x.patch", "git -C x log -1", "git -C x tag --contains abc", "gh pr diff 1", "gh search prs x", "ls"] {
        let (code, out, err) = hook("read-only-gate", "/bin/zsh", passes);
        assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""), "{passes}");
    }
    for (refused, says) in [
        ("gh api user", "only as a read of a repository"),
        ("cd x && git stash drop", "`drop` is not one of them"),
        ("git apply x.patch", "`git apply --numstat <patch>`"),
        ("sh -c 'gh workflow run x.yml'", "`gh workflow run` is not one of the reads your role may run"),
        ("git -C x push", "BLOCKED: `git -C x push`. A role that may not edit runs no `git push`, however it is written. Ask the participant that may edit."),
        ("sh -c 'git commit -m x'", "runs no `git commit`, however it is written"),
        ("ls | xargs git rm", "runs no `git rm`, however it is written"),
        ("git -C x branch -D old", "runs no `git branch -D`, however it is written"),
        ("git -C x tag v1", "runs no `git tag`, however it is written"),
    ] {
        let (code, out, err) = hook("read-only-gate", "/bin/zsh", refused);
        assert_eq!((code, out.as_str()), (2, ""), "{refused}: {err}");
        assert!(err.contains(says), "{refused}: {err}");
    }
    let raw = |args: &[&str], payload: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_bot-hq"))
            .args(["policy-check", "read-only-gate"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // One that ends before it reads closes the pipe; the code says so.
        let _ = child.stdin.take().unwrap().write_all(payload.as_bytes());
        child.wait_with_output().unwrap().status.code()
    };
    for unreadable in ["", "not json", "{}", r#"{"tool_name":"Bash","tool_input":{}}"#, r#"{"tool_input":{"command":3}}"#] {
        assert_eq!(raw(&[], unreadable), Some(2), "{unreadable:?}");
    }
    assert_eq!(raw(&["--no-such-flag"], "not json"), Some(2));
    let monitor = |command: &str| serde_json::json!({"tool_name": "Monitor", "tool_input": {"command": command}}).to_string();
    assert_eq!(raw(&[], &monitor("git stash drop")), Some(2));
    assert_eq!(raw(&[], &monitor("git stash list")), Some(0));
    // A socket to watch is no shell command; anything beside it is.
    let socket = |tool: &str, more: &str| format!(r#"{{"tool_name":"{tool}","tool_input":{{"ws":{{"url":"wss://example.test"}}{more}}}}}"#);
    assert_eq!(raw(&[], &socket("Monitor", "")), Some(0));
    assert_eq!(raw(&[], &socket("Monitor", r#","command":3"#)), Some(2));
    assert_eq!(raw(&[], &socket("Monitor", r#","command":"git stash drop""#)), Some(2));
    assert_eq!(raw(&[], &socket("Bash", "")), Some(2));
    assert_eq!(raw(&[], r#"{"tool_name":"Monitor","tool_input":{}}"#), Some(2));
}

/// A program that is not there refuses as well: the line claude-code runs
/// ends in `|| exit 2` (`agents::spawn::read_only_gate_hook`, and
/// `tool_gate_hook` in the same words).
#[cfg(unix)]
#[test]
fn a_missing_program_refuses_behind_the_read_only_gate() {
    let status = Command::new("/bin/sh")
        .args(["-c", "\"/nonexistent/bot-hq\" policy-check read-only-gate || exit 2"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(2));
}

/// The executor's hook refuses a call it cannot read and an invocation it
/// cannot parse. The reviewer's lint and a git hook let such a one pass, as
/// they did.
#[test]
fn the_tool_gate_hook_refuses_what_it_cannot_read() {
    let data = tempfile::tempdir().unwrap();
    let run = |sub: &str, flags: &[&str], payload: &str| hook_on(data.path(), sub, flags, "/bin/bash", payload);
    for unreadable in ["", "not json", "{}", r#"{"tool_name":"Bash","tool_input":{}}"#, r#"{"tool_name":"Monitor","tool_input":{"command":3}}"#] {
        let (code, out, err) = run("tool-gate", &[], unreadable);
        assert_eq!((code, out.as_str()), (2, ""), "{unreadable:?}: {err}");
        assert!(err.contains("could not read this call's command"), "{unreadable:?}: {err}");
        assert_eq!(run("shell-lint", &[], unreadable), (0, String::new(), String::new()), "{unreadable:?}");
    }
    for no_command in [r#"{"tool_name":"Bash","tool_input":{"command":" "}}"#, r#"{"tool_name":"Write","tool_input":{"file_path":"x"}}"#] {
        assert_eq!(run("tool-gate", &[], no_command), (0, String::new(), String::new()), "{no_command}");
    }
    let (code, _, err) = run("tool-gate", &["--no-such-flag"], "{}");
    assert!(code == 2 && err.contains("bot-hq tool-gate: BLOCKED"), "{code}: {err}");
    for soft in ["shell-lint", "pre-commit"] {
        assert_eq!(run(soft, &["--no-such-flag"], "{}").0, 0, "{soft}");
    }
}

/// A Monitor call runs a shell command too: both postures' hooks judge it as
/// they judge Bash. One that watches a socket has no command.
#[test]
fn a_monitor_call_meets_the_checks_of_a_bash_call() {
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(data.path().join("config")).unwrap();
    std::fs::write(data.path().join("config/general-policy.yaml"), "production_reads:\n  - gcloud logging read\n").unwrap();
    std::fs::write(data.path().join("config/tool-gate.json"), r#"[{"keyword":"deploy-fixture","mode":"gate"}]"#).unwrap();
    let run = |sub: &str, input: serde_json::Value| {
        let payload = serde_json::json!({"tool_name": "Monitor", "tool_input": input}).to_string();
        hook_on(data.path(), sub, &[], "/bin/bash", &payload)
    };
    for (sub, command, says) in [
        ("tool-gate", "gh workflow run x.yml", "`gh workflow run` is not one of the plain reads"),
        ("tool-gate", "while true; do deploy-fixture x; sleep 5; done", "action_gate"),
        ("tool-gate", "gcloud logging read x", "A LISTED production read"),
        ("tool-gate", "grep = .env", "private file (`.env`)"),
        ("shell-lint", "gcloud logging read x", "Use your `read_gate` tool"),
        ("shell-lint", "grep = .env", "private file (`.env`)"),
    ] {
        let (code, out, err) = run(sub, serde_json::json!({"command": command, "description": "d"}));
        assert_eq!((code, out.as_str()), (2, ""), "{sub}: {command}: {err}");
        assert!(err.contains(says) && !err.contains("This was a Monitor call"), "{sub}: {command}: {err}");
    }
    for sub in ["tool-gate", "shell-lint"] {
        for input in [
            serde_json::json!({"command": "while true; do gh run view 5; sleep 30; done"}),
            serde_json::json!({"ws": {"url": "wss://example.test"}}),
        ] {
            assert_eq!(run(sub, input.clone()), (0, String::new(), String::new()), "{sub}: {input}");
        }
    }
}

/// The private-path check (#217, option B): the executor's, the reviewer's
/// and a native task's Bash hook refuse a private file named in a shape
/// Claude Code does not analyse or given to a measured reading command
/// (`grep`), with the reason on stderr and nothing on stdout, and pass a
/// plainly written command silently.
#[test]
fn the_bash_hooks_refuse_a_private_path_only_in_an_unanalysable_shape() {
    for sub in ["tool-gate", "shell-lint", "private-path"] {
        for command in ["cat .env; echo rc=$?", "grep = .env"] {
            let (code, out, err) = hook(sub, "/bin/bash", command);
            assert_eq!(code, 2, "{sub}: {command}: {err}");
            assert_eq!(out, "", "{sub}");
            assert!(err.contains("private file (`.env`)") && err.contains("ask the user"), "{sub}: {err}");
            assert!(!err.contains("PARKED"), "{sub}: never routed to an approval: {err}");
            // Only who has an edit tool, and only where the name may stand in
            // text, is sent to it.
            let sent = sub != "shell-lint" && !command.starts_with("grep");
            assert_eq!(err.contains("write that file with your edit tool instead."), sent, "{sub}: {command}: {err}");
        }
        for plain in ["cp .env.example .env", "rm .env", "test -f .env", "echo rc=$?", "grep .env .gitignore"] {
            let (code, out, err) = hook(sub, "/bin/bash", plain);
            assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""), "{sub}: {plain}");
        }
    }
}

/// Group K: the executor's hook stops a command that RUNS a listed read —/// Group K: the executor's hook stops a command that RUNS a listed read —
/// with no session to park in, it says to route it through action_gate — and
/// lets text that only mentions one through.
#[test]
fn the_tool_gate_hook_stops_a_listed_read_and_passes_a_mention() {
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(data.path().join("config")).unwrap();
    std::fs::write(
        data.path().join("config/general-policy.yaml"),
        "production_reads:\n  - gcloud logging read\n",
    )
    .unwrap();
    let (code, out, err) = hook_in(data.path(), "tool-gate", "/bin/bash", "gcloud logging read 'severity>=ERROR'");
    assert_eq!(code, 2, "{err}");
    assert_eq!(out, "");
    assert!(err.starts_with("A LISTED production read"), "{err}");
    assert!(err.contains("Call the `action_gate` tool"), "{err}");
    let (code, out, err) = hook_in(data.path(), "tool-gate", "/bin/bash", "grep -rn 'gcloud logging read' notes.md");
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""), "a mention is not a read");
}

/// Group K (tray `ef8fe5de`): the reviewer's Bash hook refuses a listed read
/// and points at `read_gate`; a command that is not listed passes silently.
#[test]
fn the_reviewers_hook_points_a_listed_read_at_read_gate() {
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(data.path().join("config")).unwrap();
    std::fs::write(
        data.path().join("config/general-policy.yaml"),
        "production_reads:\n  - gcloud logging read\n",
    )
    .unwrap();
    let (code, out, err) = hook_in(data.path(), "shell-lint", "/bin/bash", "gcloud logging read x");
    assert_eq!(code, 2, "{err}");
    assert_eq!(out, "");
    assert!(err.contains("Use your `read_gate` tool"), "{err}");
    let (code, out, err) = hook_in(data.path(), "shell-lint", "/bin/bash", "git log -1");
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""), "a pass prints nothing");
}

/// A participant whose Claude Code has no read-only gate gets the same answers
/// from the lint, under the flag it is started with. The three reads it does
/// not have are not named to it.
#[test]
fn the_lint_judges_the_deny_list_only_when_it_is_told_to() {
    let data = tempfile::tempdir().unwrap();
    let lint = |flags: &[&str], command: &str| hook_with(data.path(), "shell-lint", flags, "/bin/bash", command, None);
    let (code, out, err) = lint(&["--read-only"], "cd x && gh pr merge 5");
    assert_eq!((code, out.as_str()), (2, ""), "{err}");
    assert!(err.contains("`gh pr merge` is not one of the reads your role may run"), "{err}");
    for (command, rule) in [("git -C x push", "git push"), ("gh api user", "gh api"), ("git -C x stash drop", "git stash")] {
        let (code, out, err) = lint(&["--read-only"], command);
        assert_eq!((code, out.as_str()), (2, ""), "{command}: {err}");
        let said = format!("BLOCKED: `{command}`. A role that may not edit runs no `{rule}`, however it is written. Ask the participant that may edit.");
        assert_eq!(err.trim_end(), said);
    }
    for (flags, command) in [
        (&["--read-only"][..], "gh pr view 5"),
        (&["--read-only"][..], "gh search prs x"),
        (&["--read-only"][..], "git -C x tag --contains abc"),
        (&[][..], "gh pr merge 5"),
        (&[][..], "git -C x push"),
    ] {
        assert_eq!(lint(flags, command), (0, String::new(), String::new()), "{flags:?} {command}");
    }
}

/// A `gh` command that is no plain read stops with no keyword at all, and with
/// no session to park in the refusal names the tool that asks.
#[test]
fn the_tool_gate_hook_stops_a_gh_change_without_a_keyword() {
    let (code, out, err) = hook("tool-gate", "/bin/bash", "gh workflow run x.yml");
    assert_eq!((code, out.as_str()), (2, ""), "{err}");
    assert!(err.contains("`gh workflow run` is not one of the plain reads (view, list, status, checks, diff, search)"), "{err}");
    assert!(err.contains("Call the `action_gate` MCP tool"), "{err}");
    for read in ["gh pr view 5", "gh search prs x", "gh pr list --search x", "gh api repos/o/r/pulls", "gh --version"] {
        assert_eq!(hook("tool-gate", "/bin/bash", read), (0, String::new(), String::new()), "{read}");
    }
}

/// U4: the executor's hook holds a push from a repository inside the session's
/// folder that has no hook of bot-hq's, refuses what no approval could mend,
/// and leaves the session's own push to its own hook.
#[cfg(unix)]
#[test]
fn the_tool_gate_hook_holds_a_push_that_no_hook_would_ask_for() {
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(data.path().join("config")).unwrap();
    std::fs::write(data.path().join("config/general-policy.yaml"), "push_gate: ask\nforce_push: blocked\n").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().canonicalize().unwrap().join("own");
    std::fs::create_dir_all(own.join("inner")).unwrap();
    for repo in [own.clone(), own.join("inner")] {
        assert!(git_in(&repo, "/dev/null".as_ref(), &["init", "-q"]).status.success());
    }
    install_own_hooks(&own, data.path(), None);
    let run = |folder: &std::path::Path, command: &str| hook_with(data.path(), "tool-gate", &[], "/bin/bash", command, Some(folder));
    for left in ["git push", "git push --force", "git -C inner status"] {
        assert_eq!(run(&own, left), (0, String::new(), String::new()), "{left}");
    }
    // Written so that it means the same wherever it runs, it can be asked for.
    let written = format!("cd {} && git push", own.join("inner").display());
    let (code, _, err) = run(&own, &written);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("whose push hook is not bot-hq's, so it is held for approval") && err.contains("Call the `action_gate` MCP tool"), "{err}");
    for (folder, command, says) in [
        (own.clone(), "git -C inner push --force", "force_push policy is 'blocked' there too"),
        (own.clone(), "git push --no-verify", "bot-hq's push hook must run"),
        (own.clone(), "git -C \"$d\" push", "Write the folder out"),
        (own.join("inner"), "git push", "Issue it with the folder written out"),
    ] {
        let (code, _, err) = run(&folder, command);
        assert_eq!(code, 2, "{command}: {err}");
        assert!(err.contains(says) && !err.contains("action_gate"), "{command}: {err}");
    }
}

/// bot-hq's hooks in `repo`, written by the built program.
fn install_own_hooks(repo: &std::path::Path, data: &std::path::Path, project: Option<&str>) {
    let mut install = Command::new(env!("CARGO_BIN_EXE_bot-hq"));
    install.args(["install-hooks", "--repo", repo.to_str().unwrap(), "--data-dir", data.to_str().unwrap()]);
    if let Some(project) = project {
        install.args(["--project", project]);
    }
    assert!(install.output().unwrap().status.success());
    assert!(repo.join(".git/hooks/pre-push").is_file());
}

/// L (feedback #50): the built hook still stops a command that RUNS a
/// keyword, and passes one that only quotes it as a grep pattern.
#[test]
fn the_tool_gate_hook_passes_a_keyword_quoted_to_grep() {
    let data = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(data.path().join("config")).unwrap();
    std::fs::write(data.path().join("config/tool-gate.json"), r#"[{"keyword":"gh api","mode":"gate"}]"#).unwrap();
    let (code, out, err) = hook_in(data.path(), "tool-gate", "/bin/bash", "gh api repos/o/r -f title=x");
    assert_eq!((code, out.as_str()), (2, ""), "{err}");
    // Feedback #83, the user's decision: a pure `gh api` GET passes the built
    // hook even with the `gh api` keyword gated; a write beside it does not.
    let (code, out, err) = hook_in(data.path(), "tool-gate", "/bin/bash", "gh api repos/o/r/issues --paginate | jq '.[].title'");
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""), "a GET read runs unapproved");
    let (code, out, err) = hook_in(data.path(), "tool-gate", "/bin/bash", "gh api repos/o/r | rg --no-config -n 'def|class'");
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""), "safe rg filter reaches the built hook");
    let (code, out, err) = hook_in(data.path(), "tool-gate", "/bin/bash", "gh api repos/o/r | command grep -n route");
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""), "plain command wrapper resolves the real filter");
    #[cfg(unix)]
    {
        let (code, out, err) = hook_in(data.path(), "tool-gate", "/bin/bash", "gh api 'repos/o/r/main.py?ref=abc' | /usr/bin/grep -n -E '^@app\\.|route'");
        assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""), "trusted system filter stays exempt");
    }
    for command in [
        "gh api repos/o/r | rg -n x",
        "gh api repos/o/r | rg --no-config --pre=script x file",
        "gh api repos/o/r | rg --no-config -nz x file.gz",
        "gh api repos/o/r | rg --no-config *",
        "gh api repos/o/r * | rg --no-config x",
        "gh api repos/o/r | ./rg --no-config x",
        "gh api repos/o/r | /tmp/x/head -1",
        "./gh api repos/o/r",
        // Feedback #128: a filter handed a file reads that file, not the GET.
        "gh api repos/o/r | grep . /path/prod.env",
        "gh api repos/o/r | jq --rawfile p /path/prod.env -n '$p'",
        "gh api repos/o/r | rg --no-config x /path/prod.env",
    ] {
        let (code, _, err) = hook_in(data.path(), "tool-gate", "/bin/bash", command);
        assert_eq!(code, 2, "unsafe/configurable rg stays gated: {command}: {err}");
    }
    let (code, _, err) = hook_in(data.path(), "tool-gate", "/bin/bash", "gh api repos/o/r && gh issue comment 5 -b x");
    assert_eq!(code, 2, "a write on the same line keeps the stop: {err}");
    let (code, out, err) = hook_in(data.path(), "tool-gate", "/bin/bash", "grep -rn 'gh api' src | head -5");
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""), "a quoted pattern is not a run");
    let (code, _, err) = hook_in(data.path(), "tool-gate", "/bin/bash", "grep -rn 'gh api' src | sh");
    assert_eq!(code, 2, "a shell in the line keeps the whole-line match: {err}");
}

/// The Codex hook has no permission layer behind it, so it FAILS CLOSED: with
/// no session identity in the environment, or with the app not running to
/// say whether the caller may edit, every call is refused with the reason on
/// stderr and nothing on stdout. (The decision table itself is pinned in
/// `policy::hooks` unit tests; the server's posture route in
/// `signaling::server` tests.)
#[test]
fn the_codex_gate_fails_closed_without_a_session_or_the_app() {
    let data = tempfile::tempdir().unwrap();
    let run = |sid: Option<&str>, tool: &str, command: &str| {
        let payload = serde_json::json!({"tool_name": tool, "tool_input": {"command": command}}).to_string();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_bot-hq"));
        cmd.args(["policy-check", "codex-gate", "--data-dir", data.path().to_str().unwrap()])
            .env("SHELL", "/bin/bash")
            .env_remove("CLAUDE_CODE_SHELL")
            .env_remove("BOT_HQ_SESSION_ID")
            .env("BOT_HQ_AGENT", "eyes")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(sid) = sid {
            cmd.env("BOT_HQ_SESSION_ID", sid);
        }
        let mut child = cmd.spawn().expect("the built binary runs");
        child.stdin.take().unwrap().write_all(payload.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    // No session identity: refused, even for a read.
    let (code, out, err) = run(None, "Bash", "git status");
    assert_eq!((code, out.as_str()), (2, ""), "{err}");
    assert!(err.contains("BOT_HQ_SESSION_ID"), "names what is missing: {err}");
    // A session id but no app to ask: refused, naming the app.
    let (code, out, err) = run(Some("s-nowhere"), "Bash", "git status");
    assert_eq!((code, out.as_str()), (2, ""), "{err}");
    assert!(err.contains("bot-hq") && err.contains("running"), "names the app: {err}");
    // The zsh trap is caught before anything else, like the other two hooks.
    let payload_trap = run(Some("s-nowhere"), "Bash", r#"git show "$R:app/x""#);
    assert_eq!(payload_trap.0, 2);
    // Feedback #121: every exit above left no breadcrumb record behind — the
    // directory was created for the session that had an id, and is empty.
    let records = data.path().join(".local/hook-phases/s-nowhere/eyes");
    assert!(records.is_dir(), "the record directory is made on the first invocation");
    assert_eq!(std::fs::read_dir(&records).unwrap().count(), 0, "a hook that exits removes its record");
    assert!(!data.path().join(".local/hook-phases").read_dir().unwrap().any(|e| e.unwrap().file_name() != "s-nowhere"),
        "no session id, no record anywhere");
    // An invocation the hook cannot even parse (bot-hq's own hooks.json names
    // --data-dir; a damaged one does not) still fails CLOSED: exit 2, not the
    // other hooks' soft exit 0.
    let out = Command::new(env!("CARGO_BIN_EXE_bot-hq"))
        .args(["policy-check", "codex-gate"])
        .env("BOT_HQ_SESSION_ID", "s-nowhere").env("BOT_HQ_AGENT", "eyes")
        .stdin(Stdio::null()).output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stderr).contains("BLOCKED") && String::from_utf8_lossy(&out.stderr).contains("--data-dir"));
    let out = Command::new(env!("CARGO_BIN_EXE_bot-hq"))
        .args(["policy-check", "shell-lint"])
        .stdin(Stdio::null()).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "the other hooks keep their soft exit");
}

#[tokio::test]
async fn the_compaction_gate_hook_reads_the_live_mirror_and_clears_after_delivery() {
    use bot_hq::{agents::handoff, storage::{Storage, QuestionKind}};
    let data = tempfile::tempdir().unwrap();
    let storage = Storage::memory().await.unwrap().with_handoff_dir(handoff::dir_under(&data.path().join(".local")));
    storage.create_session("s-hook-results", "hook", None).await.unwrap();
    storage.ensure_session_roster("s-hook-results", 2).await.unwrap();
    let hands = storage.participant_by_slug("s-hook-results", "hands").await.unwrap().unwrap().id;
    storage.insert_tray_entry("s-hook-results", "fixture-gate", "hands", QuestionKind::Approval,
        "fixture", None, None, Some("printf fixture")).await.unwrap();
    let result = storage.post_to_channel("s-hook-results", "system", None, "system_notice", "NEW_RESULT_OLDER_THAN_HANDOFF", None).await.unwrap();
    storage.set_tray_run_result("fixture-gate", Some(result.message_id()), Some(0), 1).await.unwrap();
    storage.upsert_session_document("s-hook-results", "handoff-hands", "The gate is still pending.", None).await.unwrap();
    let run = || Command::new(env!("CARGO_BIN_EXE_bot-hq"))
        .args(["policy-check", "compact-gate-results", "--data-dir", data.path().to_str().unwrap(), "--session", "s-hook-results"])
        .env("BOT_HQ_AGENT", "hands").env_remove("BOT_HQ_SESSION_ID").output().unwrap();
    let out = run();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("NEW_RESULT_OLDER_THAN_HANDOFF"));
    assert!(out.stdout.len() <= handoff::GATE_RESULTS_BUDGET_BYTES);
    storage.commit_delivery(hands, &[(result.message_id(), None)]).await.unwrap();
    let out = run();
    assert!(out.status.success() && out.stdout.is_empty());
}

/// Both built connectors traverse the authenticated HTTP route. The native
/// command is blocked while review is owed; only the host runs the local
/// publisher, once the reviewer's read is recorded. No remote service or model inference is used.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_native_hooks_queue_auto_publications_and_the_host_runs_them_once() {
    use bot_hq::{paths::Paths, policy::ViolationsLog, signaling::{SignalingBridge, start_signaling_server}, storage::Storage};
    let data = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let paths = Paths::for_data_dir(data.path().to_path_buf());
    std::fs::create_dir_all(&paths.config_dir).unwrap();
    std::fs::create_dir_all(&paths.local_dir).unwrap();
    let policy = paths.config_dir.join("tool-gate.json");
    std::fs::write(&policy, r#"[{"keyword":"gh","mode":"auto_allow"}]"#).unwrap();
    let bridge = SignalingBridge::with_policy(ViolationsLog::new(data.path()), data.path().to_path_buf());
    let token = paths.write_hook_token().unwrap();
    bridge.set_hook_token(&token);
    let storage = Storage::memory().await.unwrap();
    storage.create_session("s-hook", "fixture", Some(repo.path().to_str().unwrap())).await.unwrap();
    storage.ensure_session_roster("s-hook", bot_hq::storage::MAX_SESSION_PARTICIPANTS).await.unwrap();
    let reviewer = storage.participant_by_slug("s-hook", "eyes").await.unwrap().unwrap().id;
    bridge.set_storage(storage.clone()).await;
    bridge.register_session_reviewers("s-hook".into(), vec!["eyes".into()]);
    let server = start_signaling_server(bridge.clone()).await.unwrap();
    paths.write_signaling_addr(server.local_addr).unwrap();
    let quote = |p: &std::path::Path| format!("'{}'", p.to_string_lossy().replace('\\', "/").replace('\'', "'\\''"));
    let marker = repo.path().join("published.txt");
    let draft = repo.path().join("draft.md");
    let run_hook = |sub: &'static str, command: String| {
        let data = data.path().to_path_buf();
        tokio::task::spawn_blocking(move || {
            let mut child = Command::new(env!("CARGO_BIN_EXE_bot-hq"))
                .args(["policy-check", sub, "--data-dir", data.to_str().unwrap()])
                .env("BOT_HQ_SESSION_ID", "s-hook").env("BOT_HQ_AGENT", "hands")
                .env("BOT_HQ_DATA_DIR", &data).env_remove("BOT_HQ_PROJECT")
                .env("SHELL", "/bin/bash").env_remove("CLAUDE_CODE_SHELL")
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
                .spawn().unwrap();
            let payload = serde_json::json!({"tool_name":"Bash", "tool_input":{"command":command}});
            child.stdin.take().unwrap().write_all(payload.to_string().as_bytes()).unwrap();
            child.wait_with_output().unwrap()
        })
    };
    let mut expected = String::new();
    for sub in ["tool-gate", "codex-gate"] {
        let body = format!("Body for {sub}\n");
        std::fs::write(&draft, &body).unwrap();
        let command = format!("gh() {{ cat {} >> {}; printf 'local fixture\\n'; }}; gh issue create --title {sub} --body-file {}", quote(&draft), quote(&marker), quote(&draft));
        for _ in 0..2 {
            let out = run_hook(sub, command.clone()).await.unwrap();
            let err = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(2), "{sub}: {err}");
            assert!(out.stdout.is_empty(), "a hook must not emit an allow JSON override");
            assert!(err.contains("QUEUED") && err.contains("No user approval card"), "{sub}: {err}");
        }
        assert_eq!(std::fs::read_to_string(&marker).unwrap_or_default(), expected, "the hook/route must not run the command");
        let rows = storage.queued_gates_for_session("s-hook").await.unwrap();
        assert_eq!(rows.len(), 1, "hook retry dedupes");
        let row = &rows[0];
        assert!(!row.approval_required);
        assert!(storage.pending_gate_ids("s-hook").await.unwrap().is_empty());
        storage.commit_delivery(reviewer, &[(row.body_row_id.unwrap(), None)]).await.unwrap();
        // Which turn received a text is the ring's to say, inside the crate. An
        // ending bot-hq knows nothing more of is no read: nothing runs, and the
        // text is shown again.
        bridge.reviewer_turn_ended("s-hook", reviewer, 1, bot_hq::signaling::TurnEnd::Completed, false).await;
        assert_eq!(bridge.run_reviewed_auto_publications().await, 0, "not known to be read");
        assert_eq!(std::fs::read_to_string(&marker).unwrap_or_default(), expected);
        let shown = storage.get_tray_entry(&row.choice_id).await.unwrap().unwrap().body_row_id.unwrap();
        assert!(shown > row.body_row_id.unwrap(), "shown again");
        // The read of that text: it is delivered, and the gate records the read
        // that a settlement would.
        storage.commit_delivery(reviewer, &[(shown, None)]).await.unwrap();
        assert!(storage.mark_auto_gate_reviewed_by(&row.choice_id, shown, Some("eyes")).await.unwrap());
        assert_eq!(bridge.run_reviewed_auto_publications().await, 1);
        assert_eq!(bridge.run_reviewed_auto_publications().await, 0);
        expected.push_str(&body);
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), expected);
        let result = storage.get_tray_entry(&row.choice_id).await.unwrap().unwrap();
        assert_eq!(result.status, "auto_resolved");
        assert!(result.picked_option.is_none() && result.answered_at.is_none());
        assert!(result.result_row_id.is_some());
        // The standing pure-GET exception still passes the real binaries.
        let out = run_hook(sub, "gh api repos/o/r --jq '.id'".into()).await.unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(out.stdout.is_empty() && out.stderr.is_empty());
    }

    // A flag in the request cannot confer authority when live policy changed,
    // when the caller is read-only, or without the launch's authentication.
    std::fs::write(&policy, r#"[{"keyword":"gh","mode":"gate"}]"#).unwrap();
    std::fs::write(&draft, "A new unread body\n").unwrap();
    let command = format!("gh issue create --title changed --body-file {}", quote(&draft));
    let url = format!("http://{}/hooks/tool-gate", server.local_addr);
    let client = reqwest::Client::new();
    for (agent, credential, status) in [("hands", "wrong", 401), ("eyes", token.as_str(), 400), ("hands", token.as_str(), 200)] {
        let response = client.post(&url).header("x-bot-hq-hook-token", credential)
            .header("content-type", "application/json")
            .body(serde_json::json!({"session_id":"s-hook", "agent":agent, "command":command, "review_auto_allow":true}).to_string())
            .send().await.unwrap();
        assert_eq!(response.status().as_u16(), status);
        if status == 200 {
            let response: serde_json::Value = serde_json::from_str(&response.text().await.unwrap()).unwrap();
            assert_eq!(response["approval_required"], true);
            assert!(response.get("allow").is_none());
        }
    }
    assert_eq!(std::fs::read_to_string(marker).unwrap(), expected);
    server.shutdown();
}

/// The pre-push hook's own answer to "is this push the whole line" (#166): the
/// word of the host for a line that bot-hq runs, else the note that the shell
/// hook left for the participant's line, else no. Both real hooks run, the
/// second one below a shell that runs the line as Claude Code has it run; the
/// card they lead to carries a command only when a late Approve may push again,
/// and that names the push's folder. Off unix no process tells its line.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_push_hook_says_whether_its_push_is_the_whole_line() {
    use bot_hq::{paths::Paths, policy::ViolationsLog, signaling::{SignalingBridge, start_signaling_server}, storage::Storage};
    let data = tempfile::tempdir().unwrap();
    let repo = tempfile::tempdir().unwrap();
    let paths = Paths::for_data_dir(data.path().to_path_buf());
    std::fs::create_dir_all(&paths.config_dir).unwrap();
    std::fs::create_dir_all(&paths.local_dir).unwrap();
    std::fs::write(paths.config_dir.join("tool-gate.json"), "[]").unwrap();
    std::fs::create_dir_all(paths.project_dir("pilot")).unwrap();
    std::fs::write(paths.project_dir("pilot").join("policy.yaml"), "push_gate: ask\n").unwrap();
    bot_hq::policy::hook_trust::ensure_probe(data.path()).unwrap();
    // The session's repository, as a session has it: without bot-hq's push
    // hook the shell hook would hold its pushes.
    assert!(Command::new("git").args(["init", "-q"]).current_dir(repo.path()).status().unwrap().success());
    install_own_hooks(repo.path(), data.path(), Some("pilot"));
    let bridge = SignalingBridge::with_policy(ViolationsLog::new(data.path()), data.path().to_path_buf());
    bridge.set_hook_token(&paths.write_hook_token().unwrap());
    let storage = Storage::memory().await.unwrap();
    storage.create_session("s-push", "fixture", Some(repo.path().to_str().unwrap())).await.unwrap();
    storage.ensure_session_roster("s-push", bot_hq::storage::MAX_SESSION_PARTICIPANTS).await.unwrap();
    bridge.set_storage(storage.clone()).await;
    let server = start_signaling_server(bridge.clone()).await.unwrap();
    paths.write_signaling_addr(server.local_addr).unwrap();
    // In git's place on the line: a push starts the hook, everything else is git.
    let programs = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    for (name, body) in [
        ("git", format!(
            "if [ \"$1\" = push ]; then '{}' policy-check pre-push --data-dir '{}' --project pilot origin; exit; fi\nPATH=\"${{PATH#*:}}\" exec git \"$@\"",
            env!("CARGO_BIN_EXE_bot-hq"),
            data.path().display()
        )),
        ("release", "git push origin x\nexit".to_string()),
    ] {
        use std::os::unix::fs::PermissionsExt;
        let path = programs.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let run_hook = |sub: &'static str, host: Option<&'static str>, typed: Option<&'static str>, stdin: String| {
        let (data, repo) = (data.path().to_path_buf(), repo.path().to_path_buf());
        let path = format!("{}:{}", programs.path().display(), std::env::var("PATH").unwrap());
        tokio::task::spawn_blocking(move || {
            let mut hook = match typed.filter(|_| cfg!(unix)) {
                Some(line) => {
                    let mut shell = Command::new("/bin/sh");
                    shell.args(["-c", &format!("true && eval '{line}' && pwd -P >| /dev/null")]).env("PATH", path);
                    shell
                }
                None => {
                    let mut hook = Command::new(env!("CARGO_BIN_EXE_bot-hq"));
                    hook.args(["policy-check", sub, "--data-dir", data.to_str().unwrap(), "--project", "pilot"]);
                    if sub == "pre-push" {
                        hook.arg("origin");
                    }
                    hook
                }
            };
            hook.current_dir(repo);
            hook.env("BOT_HQ_SESSION_ID", "s-push").env("BOT_HQ_AGENT", "hands").env("BOT_HQ_DATA_DIR", &data)
                .env_remove("BOT_HQ_PROJECT").env_remove("BOT_HQ_PUSH_NONCE").env_remove("BOT_HQ_LINE_IS_ONE_PUSH")
                .env("SHELL", "/bin/bash").env_remove("CLAUDE_CODE_SHELL")
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
            if let Some(host) = host {
                hook.env("BOT_HQ_LINE_IS_ONE_PUSH", host);
            }
            let mut child = hook.spawn().unwrap();
            child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
            // The push hook waits for its answer for half an hour. A test that
            // went wrong before the answer ends here, with what the hook said.
            let started = std::time::Instant::now();
            while child.try_wait().unwrap().is_none() {
                if started.elapsed() > std::time::Duration::from_secs(60) {
                    let _ = child.kill();
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            child.wait_with_output().unwrap()
        })
    };
    let refs = format!("refs/heads/x {} refs/heads/x {}\n", "1".repeat(40), "0".repeat(40));
    let folder = bot_hq::policy::push_check::rerun_folder(repo.path()).unwrap();
    let unix = cfg!(unix);
    // The line that the shell hook saw last, the host's word, and the line that
    // the push runs in.
    for (line, host, typed, whole) in [
        (None, None, None, false),
        (None, Some("1"), None, true),
        (Some("git push origin x"), None, Some("git push origin x"), unix),
        // That note was taken by its push.
        (None, None, Some("git push origin x"), false),
        (Some("git push origin x && echo done"), None, Some("git push origin x && echo done"), false),
        // The push of a script or of a longer line does not take the note of
        // one that stands alone.
        (Some("git push origin x"), None, Some("release"), false),
        (None, None, Some("git push origin x && echo done"), false),
        (None, None, None, false),
        (None, None, Some("git push origin x"), unix),
        // The host's word stands above a note.
        (Some("git push origin x"), Some("0"), Some("git push origin x"), false),
    ] {
        let case = format!("{line:?} {host:?} {typed:?}");
        if let Some(line) = line {
            let payload = serde_json::json!({"tool_name": "Bash", "tool_input": {"command": line}});
            let out = run_hook("tool-gate", None, None, payload.to_string()).await.unwrap();
            assert_eq!(out.status.code(), Some(0), "{case}: {}", String::from_utf8_lossy(&out.stderr));
        }
        let push = run_hook("pre-push", host, typed, refs.clone());
        let card = loop {
            let ended = push.is_finished();
            let rows = storage.tray_entries_for_session("s-push").await.unwrap();
            let card = rows.into_iter().find(|row| row.status == "pending");
            if card.is_some() || ended {
                break card;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        };
        let Some(card) = card else {
            panic!("{case}: no card: {}", String::from_utf8_lossy(&push.await.unwrap().stderr));
        };
        bridge.resolve_choice(&card.choice_id, "Reject".into()).await.unwrap();
        let out = push.await.unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{case}: {said}");
        let again = format!("git -C \"{folder}\" push origin {}:refs/heads/x", "1".repeat(40));
        assert_eq!(card.command_text, whole.then_some(again), "{case}");
        assert_eq!(card.prompt.contains("Approve pushes nothing"), !whole, "{case}: {}", card.prompt);
        assert_eq!(said.contains("the approval still runs the push"), whole, "{case}: {said}");
        assert_eq!(said.contains("a later approval pushes nothing"), !whole, "{case}: {said}");
    }
    server.shutdown();
}

/// Another project's repository with bot-hq's hooks is no second repository
/// to hold: its hook asks with the policy of the session that pushes, though
/// it names a project that lets pushes through.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_managed_hook_of_another_project_asks_for_the_session_that_pushes() {
    use bot_hq::policy::{session_policy, Policy, PushGateMode, ViolationsLog};
    use bot_hq::{paths::Paths, signaling::{SignalingBridge, start_signaling_server}, storage::Storage};
    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let paths = Paths::for_data_dir(data.path().to_path_buf());
    std::fs::create_dir_all(&paths.config_dir).unwrap();
    std::fs::create_dir_all(paths.project_dir("other")).unwrap();
    std::fs::write(paths.project_dir("other").join("policy.yaml"), "push_gate: auto\n").unwrap();
    let snapshot = session_policy::SessionPolicy {
        policy: Policy { push_gate: PushGateMode::Ask, ..Policy::default() },
        tool_gate: vec![],
    };
    session_policy::write_session_policy(data.path(), "s-push", &snapshot).unwrap();
    let (own, other, remote) = (root.join("own"), root.join("other"), root.join("remote"));
    for repo in [&own, &other, &remote] {
        std::fs::create_dir_all(repo).unwrap();
    }
    let git = |repo: &std::path::Path, args: &[&str]| {
        let out = git_in(repo, "/dev/null".as_ref(), args);
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    git(&remote, &["init", "-q", "--bare"]);
    git(&other, &["init", "-q"]);
    git(&other, &["commit", "-q", "--allow-empty", "-m", "one"]);
    install_own_hooks(&other, data.path(), Some("other"));

    let bridge = SignalingBridge::with_policy(ViolationsLog::new(data.path()), data.path().to_path_buf());
    bridge.set_hook_token(&paths.write_hook_token().unwrap());
    let storage = Storage::memory().await.unwrap();
    storage.create_session("s-push", "fixture", Some(own.to_str().unwrap())).await.unwrap();
    storage.ensure_session_roster("s-push", bot_hq::storage::MAX_SESSION_PARTICIPANTS).await.unwrap();
    bridge.set_storage(storage.clone()).await;
    let server = start_signaling_server(bridge.clone()).await.unwrap();
    paths.write_signaling_addr(server.local_addr).unwrap();

    let push = {
        let (data, other, remote) = (data.path().to_path_buf(), other.clone(), remote.clone());
        tokio::task::spawn_blocking(move || {
            Command::new("git")
                .current_dir(&other)
                .args(["push", remote.to_str().unwrap(), "HEAD:refs/heads/x"])
                .env("GIT_CONFIG_GLOBAL", "/dev/null").env("GIT_CONFIG_NOSYSTEM", "1")
                .env("BOT_HQ_SESSION_ID", "s-push").env("BOT_HQ_AGENT", "hands").env("BOT_HQ_DATA_DIR", &data)
                .env_remove("BOT_HQ_PROJECT").env_remove("BOT_HQ_PUSH_NONCE").env_remove("BOT_HQ_LINE_IS_ONE_PUSH")
                .stdin(Stdio::null())
                .output()
                .unwrap()
        })
    };
    let card = loop {
        let ended = push.is_finished();
        let rows = storage.tray_entries_for_session("s-push").await.unwrap();
        let card = rows.into_iter().find(|row| row.status == "pending");
        if card.is_some() || ended {
            break card;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    let Some(card) = card else {
        panic!("no card: {}", String::from_utf8_lossy(&push.await.unwrap().stderr));
    };
    bridge.resolve_choice(&card.choice_id, "Reject".into()).await.unwrap();
    assert!(!push.await.unwrap().status.success());
    assert_eq!(git(&remote, &["for-each-ref"]), "", "nothing arrived");
    server.shutdown();
}

/// git in `repo` apart from the user's configuration; `hooks` names the
/// hooks folder (or `/dev/null` for none).
#[cfg(unix)]
fn git_in(repo: &std::path::Path, hooks: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new("git")
        .current_dir(repo)
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"])
        .arg("-c")
        .arg(format!("core.hooksPath={}", hooks.display()))
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("BOT_HQ_SESSION_ID")
        .output()
        .unwrap()
}

/// A project `pilot` whose policy forbids `Zorblax` in messages and content,
/// a repository with one commit (a committed migration), and the two native
/// hooks written as the native clone carries them, around the BUILT binary.
#[cfg(unix)]
struct NativeBench {
    data: tempfile::TempDir,
    repo: tempfile::TempDir,
    hooks: std::path::PathBuf,
}

#[cfg(unix)]
impl NativeBench {
    fn new() -> Self {
        let data = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(data.path().join("library/projects/pilot")).unwrap();
        std::fs::write(data.path().join("library/projects/pilot/policy.yaml"), "forbidden_in_commits:\n  - Zorblax\n").unwrap();
        let repo = tempfile::tempdir().unwrap();
        let none = std::path::Path::new("/dev/null");
        assert!(git_in(repo.path(), none, &["init", "-q", "-b", "main"]).status.success());
        std::fs::create_dir_all(repo.path().join("migrations")).unwrap();
        std::fs::write(repo.path().join("migrations/0001 first.sql"), "CREATE TABLE t (a);\n").unwrap();
        assert!(git_in(repo.path(), none, &["add", "."]).status.success());
        assert!(git_in(repo.path(), none, &["commit", "-q", "-m", "one"]).status.success());
        let hooks = data.path().join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let bench = Self { data, repo, hooks };
        bench.write_hooks("pilot");
        bench
    }

    /// The hooks the native area writes (`native_hook_body`), for `project`.
    fn write_hooks(&self, project: &str) {
        use std::os::unix::fs::PermissionsExt;
        let spec = bot_hq::native::checkout::NativeHooks {
            exe: env!("CARGO_BIN_EXE_bot-hq").into(),
            data_dir: self.data.path().to_path_buf(),
            project: project.into(),
        };
        for name in ["commit-msg", "pre-commit", "pre-merge-commit"] {
            let path = self.hooks.join(name);
            std::fs::write(&path, bot_hq::native::checkout::native_hook_body(name, &spec).unwrap()).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    /// Write `file`, stage everything and commit with `message`: (committed, stderr).
    fn commit(&self, file: &str, text: &[u8], message: &str) -> (bool, String) {
        let path = self.repo.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        assert!(git_in(self.repo.path(), &self.hooks, &["add", "-A"]).status.success());
        let out = git_in(self.repo.path(), &self.hooks, &["commit", "-q", "-m", message]);
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        if !out.status.success() {
            assert!(git_in(self.repo.path(), std::path::Path::new("/dev/null"), &["reset", "-q", "--hard", "HEAD"]).status.success());
        }
        (out.status.success(), said)
    }
}

/// The native clone's hooks with the real binary: a clean commit passes; a
/// forbidden word in the message, in an added line (also one whose text
/// starts with `++`, and one in a file marked binary), or an edit to a
/// committed migration is refused; a removed line passes.
#[cfg(unix)]
#[test]
fn the_native_hooks_screen_commits_with_the_built_binary() {
    let b = NativeBench::new();
    let (ok, said) = b.commit("a.txt", b"clean\n", "add a clean file");
    assert!(ok, "{said}");

    let (ok, said) = b.commit("b.txt", b"fine\n", "mention Zorblax here");
    assert!(!ok && said.contains("Zorblax") && said.contains("BLOCKED"), "{said}");

    // A `#` line of a message given on the command line is kept by git, so it is screened.
    let (ok, said) = b.commit("b.txt", b"fine\n", "add b\n\n# Zorblax");
    assert!(!ok && said.contains("Zorblax"), "a # line: {said}");

    let (ok, said) = b.commit("c.txt", b"a Zorblax line\n", "add c");
    assert!(!ok && said.contains("Zorblax"), "{said}");

    let (ok, said) = b.commit("d.txt", b"++ Zorblax\n", "add d");
    assert!(!ok && said.contains("Zorblax"), "an added line starting with ++: {said}");

    std::fs::write(b.repo.path().join(".gitattributes"), "*.bin binary\n").unwrap();
    let (ok, said) = b.commit("e.bin", b"Zorblax\n", "add e");
    assert!(!ok && said.contains("Zorblax"), "a file marked binary: {said}");

    let (ok, said) = b.commit("migrations/0001 first.sql", b"CREATE TABLE t (a, b);\n", "edit a migration");
    assert!(!ok && said.contains("0001 first.sql"), "{said}");
    let (ok, said) = b.commit("migrations/0002 second.sql", b"CREATE TABLE u (a);\n", "add a migration");
    assert!(ok, "a new migration: {said}");

    // A committed migration whose name holds a tab is matched whole.
    std::fs::write(b.repo.path().join("migrations/0003\tthird.sql"), "CREATE TABLE v (a);\n").unwrap();
    assert!(git_in(b.repo.path(), std::path::Path::new("/dev/null"), &["add", "-A"]).status.success());
    assert!(git_in(b.repo.path(), std::path::Path::new("/dev/null"), &["commit", "-q", "-m", "seed a migration"]).status.success());
    let (ok, said) = b.commit("migrations/0003\tthird.sql", b"CREATE TABLE v (a, b);\n", "edit it");
    assert!(!ok && said.contains("third.sql"), "a tab in a migration's name: {said}");

    // A removed line that carried the word passes.
    std::fs::write(b.repo.path().join("old.txt"), "Zorblax\n").unwrap();
    assert!(git_in(b.repo.path(), std::path::Path::new("/dev/null"), &["add", "old.txt"]).status.success());
    assert!(git_in(b.repo.path(), std::path::Path::new("/dev/null"), &["commit", "-q", "-m", "seed"]).status.success());
    let (ok, said) = b.commit("old.txt", b"gone\n", "remove the word");
    assert!(ok, "{said}");
}

/// The native checks fail CLOSED: a policy that cannot be read, a message
/// file that is not there, or no project refuses (exit 2, BLOCKED), where
/// the classic hook lets the same thing through.
#[cfg(unix)]
#[test]
fn the_native_checks_fail_closed_and_say_a_pass() {
    let b = NativeBench::new();
    let data = b.data.path().to_str().unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_bot-hq")).current_dir(b.repo.path()).args(args).env_remove("BOT_HQ_SESSION_ID").output().unwrap();
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let msg = b.data.path().join("msg");
    std::fs::write(&msg, "a clean message\n").unwrap();
    let msg = msg.to_str().unwrap();

    // A pass is said on stdout, alone.
    let (code, out, _) = run(&["policy-check", "native-commit-msg", "--data-dir", data, "--project", "pilot", msg]);
    assert_eq!((code, out.as_str()), (0, "bot-hq native-check: passed\n"));
    assert_eq!(out.trim_end(), bot_hq::native::checkout::NATIVE_PASSED);
    let (code, out, _) = run(&["policy-check", "native-pre-commit", "--data-dir", data, "--project", "pilot"]);
    assert_eq!((code, out.as_str()), (0, "bot-hq native-check: passed\n"));

    // No message file; no project.
    let (code, out, err) = run(&["policy-check", "native-commit-msg", "--data-dir", data, "--project", "pilot", "/no/such/file"]);
    assert!(code == 2 && out.is_empty() && err.contains("BLOCKED"), "{code} {err}");
    let (code, out, err) = run(&["policy-check", "native-pre-commit", "--data-dir", data]);
    assert!(code == 2 && out.is_empty() && err.contains("BLOCKED"), "{code} {err}");

    // A policy that cannot be read: refused natively, let through by the classic hook.
    std::fs::write(b.data.path().join("library/projects/pilot/policy.yaml"), "forbidden_in_commits: [unclosed\n").unwrap();
    let (code, out, err) = run(&["policy-check", "native-commit-msg", "--data-dir", data, "--project", "pilot", msg]);
    assert!(code == 2 && out.is_empty() && err.contains("BLOCKED"), "{code} {err}");
    let (code, out, err) = run(&["policy-check", "native-pre-commit", "--data-dir", data, "--project", "pilot"]);
    assert!(code == 2 && out.is_empty() && err.contains("BLOCKED"), "{code} {err}");
    // The classic hook: with no app probe it takes the strict path and,
    // with no signed answer, refuses; with the probe it is unchanged.
    let (code, _, err) = run(&["policy-check", "commit-msg", "--data-dir", data, "--project", "pilot", msg]);
    assert!(code == 1 && err.contains("BLOCKED"), "the classic hook without the probe: {code} {err}");
    bot_hq::policy::hook_trust::ensure_probe(b.data.path()).unwrap();
    let (code, _, _) = run(&["policy-check", "commit-msg", "--data-dir", data, "--project", "pilot", msg]);
    assert_eq!(code, 0, "the classic hook is unchanged");
    let (ok, said) = b.commit("x.txt", b"x\n", "x");
    assert!(!ok && said.contains("BLOCKED"), "a commit under an unreadable policy: {said}");
}

/// Feedback #244, as claude-code runs it: the `handoff-due` hook prints the
/// unposted count once as context, and exits 0 with nothing on stdout for a
/// helper's call, a bad count file, a folder where the file should be, and no
/// file. Never a permission decision.
#[test]
fn handoff_due_tells_an_unposted_count_once_and_fails_open() {
    let data = tempfile::tempdir().unwrap();
    let dir = data.path().join(".local/handoffs/s-1");
    std::fs::create_dir_all(&dir).unwrap();
    let count = dir.join("hands.unposted");
    let run = |payload: &str| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_bot-hq"))
            .args(["policy-check", "handoff-due", "--data-dir", data.path().to_str().unwrap(), "--session", "s-1"])
            .env("BOT_HQ_AGENT", "hands")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the built binary runs");
        // The hook may exit without reading: a broken pipe is not a failure.
        let _ = child.stdin.take().unwrap().write_all(payload.as_bytes());
        let out = child.wait_with_output().unwrap();
        (out.status.code(), String::from_utf8(out.stdout).unwrap())
    };
    let own = r#"{"tool_name":"Bash","tool_input":{"command":"ls"}}"#;
    let quiet = (Some(0), String::new());
    assert_eq!(run(own), quiet, "no file");
    std::fs::write(&count, "213").unwrap();
    assert_eq!(run(r#"{"tool_name":"Bash","agent_id":"a1","agent_type":"Explore"}"#), quiet, "a helper's call");
    let (code, out) = run(own);
    assert_eq!(code, Some(0));
    let said: serde_json::Value = serde_json::from_str(&out).unwrap();
    let hook = &said["hookSpecificOutput"];
    assert!(hook["additionalContext"].as_str().unwrap().starts_with("[bot-hq] 213 characters"), "{out}");
    assert!(hook.get("permissionDecision").is_none());
    assert_eq!(run(own), quiet, "told once");
    std::fs::write(&count, "garbage").unwrap();
    assert_eq!(run(own), quiet, "garbage");
    std::fs::create_dir(&count).unwrap();
    assert_eq!(run(own), quiet, "a folder in its place");
    std::fs::write(&count, "7").unwrap();
    let (code, out) = run("not json");
    assert!(code == Some(0) && out.contains("7 characters"), "an unreadable payload is the participant's: {out}");
}

/// Before the first commit there is no HEAD: the index is screened against the empty tree.
#[cfg(unix)]
#[test]
fn the_native_pre_commit_screens_a_first_commit() {
    let b = NativeBench::new();
    let fresh = tempfile::tempdir().unwrap();
    assert!(git_in(fresh.path(), std::path::Path::new("/dev/null"), &["init", "-q", "-b", "main"]).status.success());
    std::fs::write(fresh.path().join("a.txt"), "Zorblax\n").unwrap();
    assert!(git_in(fresh.path(), &b.hooks, &["add", "a.txt"]).status.success());
    let out = git_in(fresh.path(), &b.hooks, &["commit", "-q", "-m", "first"]);
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("Zorblax"), "{}", String::from_utf8_lossy(&out.stderr));
    std::fs::write(fresh.path().join("a.txt"), "clean\n").unwrap();
    assert!(git_in(fresh.path(), &b.hooks, &["add", "a.txt"]).status.success());
    let out = git_in(fresh.path(), &b.hooks, &["commit", "-q", "-m", "first"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}
