//! The settings file a native task is started with (`claude --bg … --settings
//! <file>`).
//!
//! It is bot-hq's only way into a task, and it is passed at start: nothing is
//! written into the repository or into the user's own Claude Code settings.
//! Claude Code merges it with the user's setup and keeps it across a stop and
//! a wake (measured on 2.1.322). The wake re-reads the file at the same path,
//! so the file can be written again before one.
//!
//! **What is in it.**
//! - The user's own local settings for the project
//!   (`.claude/settings.local.json` of their checkout), whole. That file is
//!   not tracked by git, so the native checkout, a clone, does not have it.
//! - One `Stop` hook, added after any the user has: the turn-end bridge
//!   ([`crate::native::hook`]).
//!
//! **What a merge never does** is drop something of the user's. Their hooks
//! stay, in their order. If their file's `hooks` cannot be merged into (it is
//! not the shape Claude Code documents), the file is refused and the task is
//! not started on a guess.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::native::hook::HOOK_TIMEOUT_SECS;

/// A word as a POSIX shell reads it back unchanged.
fn shell_word(text: &str) -> String {
    let plain = !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b));
    if plain {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// The command Claude Code runs at the end of each turn of run `run`.
pub fn stop_hook_command(exe: &Path, socket: &Path, run: i64) -> String {
    format!(
        "{} native-hook turn-end --socket {} --run {run}",
        shell_word(&exe.to_string_lossy()),
        shell_word(&socket.to_string_lossy())
    )
}

/// The settings a run is started with: the user's local settings, when there
/// are any, and the turn-end hook after their own `Stop` hooks.
pub fn settings(local: Option<&Value>, exe: &Path, socket: &Path, run: i64) -> Result<Value> {
    if run <= 0 {
        bail!("a run's settings need the run's id");
    }
    if !exe.is_absolute() || !socket.is_absolute() {
        bail!("the hook's program and socket are given by their full paths");
    }
    let mut made = match local {
        None => json!({}),
        Some(local @ Value::Object(_)) => local.clone(),
        Some(_) => bail!("the local settings are not a JSON object"),
    };
    let Some(hooks) = made.as_object_mut().map(|all| all.entry("hooks").or_insert_with(|| json!({}))) else {
        bail!("the local settings are not a JSON object");
    };
    let Some(hooks) = hooks.as_object_mut() else {
        bail!("the local settings' `hooks` is not an object, so the turn-end hook cannot be added beside the user's");
    };
    let Some(stop) = hooks.entry("Stop").or_insert_with(|| json!([])).as_array_mut() else {
        bail!("the local settings' `hooks.Stop` is not a list, so the turn-end hook cannot be added after the user's");
    };
    stop.push(json!({
        "hooks": [{"type": "command", "command": stop_hook_command(exe, socket, run), "timeout": HOOK_TIMEOUT_SECS}]
    }));
    Ok(made)
}

/// Write the run's settings file under `runs_dir` and return its path:
/// `<runs_dir>/<run>/settings.json`, in a folder of the user's alone. Written
/// whole, then moved into place, so Claude Code never reads half of it.
pub fn write_settings(runs_dir: &Path, run: i64, local: Option<&Value>, exe: &Path, socket: &Path, data_dir: Option<&Path>) -> Result<PathBuf> {
    write_settings_for_start(runs_dir, run, local, exe, socket, data_dir, false, None, None, None)
}

/// [`settings`] behind the boundary (#217 C2a): the private files refused to
/// the task's file tools and the commands Claude Code reads, joined to the
/// user's own deny rules, and — with bot-hq's data folder known — the step
/// that unsets private variables before each Bash command, after the user's
/// own `SessionStart` groups. Written at a start and again before a wake, so
/// a task started before the boundary gets it at its next wake. `sandboxed`:
/// the run's settings get its prepared sandbox next, and the step keeps the
/// sandbox runtime's own proxy (#235). `checkout`: the project's checkout
/// the run is started in, a place key files are denied under (#236).
pub fn guarded_settings(local: Option<&Value>, exe: &Path, socket: &Path, run: i64, data_dir: Option<&Path>, sandboxed: bool, checkout: Option<&Path>) -> Result<Value> {
    let mut made = settings(local, exe, socket, run)?;
    let all = made.as_object_mut().context("launch settings must be an object")?;
    if let Err(why) = crate::meeting::external::add_boundary(all, exe, data_dir, sandboxed, checkout) {
        bail!("the local settings' {why}");
    }
    Ok(made)
}

/// [`guarded_settings`] with the run's effort, its local-main base and — for
/// a project whose policy turns Claude Code's sandbox on — the prepared
/// `sandbox` (#217 C2b-4, [`crate::meeting::external::native_sandbox`]),
/// written to the run's file.
#[allow(clippy::too_many_arguments)]
pub fn write_settings_for_start(runs_dir: &Path, run: i64, local: Option<&Value>, exe: &Path, socket: &Path, data_dir: Option<&Path>, local_main: bool, selected_effort: Option<&str>, sandbox: Option<&crate::meeting::external::NativeSandbox>, checkout: Option<&Path>) -> Result<PathBuf> {
    use std::io::Write;
    let mut made = guarded_settings(local, exe, socket, run, data_dir, sandbox.is_some(), checkout)?;
    if let Some(sandbox) = sandbox {
        let all = made.as_object_mut().context("launch settings must be an object")?;
        if let Err(why) = crate::meeting::external::add_sandbox(all, sandbox) {
            bail!("the sandbox settings could not be joined: {why}");
        }
    }
    if let Some(effort) = selected_effort {
        let env = made.as_object_mut().context("launch settings must be an object")?
            .entry("env").or_insert_with(|| serde_json::json!({}));
        env.as_object_mut().context("task environment settings must be an object")?
            .insert("CLAUDE_CODE_EFFORT_LEVEL".into(), Value::String(effort.into()));
    }
    if local_main {
        let tree = made.as_object_mut().context("launch settings must be an object")?
            .entry("worktree").or_insert_with(|| serde_json::json!({}));
        tree.as_object_mut().context("worktree settings must be an object")?.insert("baseRef".into(),Value::String("head".into()));
    }
    let text = serde_json::to_string_pretty(&made).context("writing the run's settings as JSON")?;
    let dir = runs_dir.join(run.to_string());
    crate::native::db::private_dir(&dir)?;
    let file = dir.join("settings.json");
    // It can hold the user's own values (their `env`): for the user alone
    // from the first byte.
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let beside = dir.join(format!("settings.json.writing-{}", std::process::id()));
    let written = options
        .open(&beside)
        .and_then(|mut out| out.write_all(text.as_bytes()).and_then(|_| out.sync_all()))
        .and_then(|_| std::fs::rename(&beside, &file));
    if written.is_err() {
        let _ = std::fs::remove_file(&beside);
    }
    written.with_context(|| format!("writing {}", file.display()))?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Full paths on the system the tests run on: `/…` is not absolute on Windows.
    fn exe() -> &'static Path {
        Path::new(if cfg!(windows) { "C:/Applications/bot-hq.app/Contents/MacOS/bot-hq" } else { "/Applications/bot-hq.app/Contents/MacOS/bot-hq" })
    }

    fn socket() -> &'static Path {
        Path::new(if cfg!(windows) { "C:/Users/someone/.bot-hq/.local/native/hook.sock" } else { "/Users/someone/.bot-hq/.local/native/hook.sock" })
    }

    fn data() -> &'static Path {
        Path::new(if cfg!(windows) { "C:/Users/someone/.bot-hq" } else { "/Users/someone/.bot-hq" })
    }

    /// #217 C2a: a task starts behind the boundary — the private files joined
    /// to the user's own deny rules, the variable step after the user's own
    /// `SessionStart` groups, everything else of theirs kept — and a
    /// `permissions` it cannot join is refused, so no task starts on a guess.
    #[test]
    fn a_task_starts_behind_the_boundary_beside_the_users_own_rules() {
        let local = json!({
            "permissions": {"deny": ["Bash(curl:*)"], "allow": ["Bash(npm test:*)"]},
            "hooks": {
                "SessionStart": [{"matcher": "startup", "hooks": [{"type": "command", "command": "their-step"}]}],
                "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "their-check"}]}],
            },
        });
        let made = guarded_settings(Some(&local), exe(), socket(), 4, Some(data()), false, None).unwrap();
        let deny = made["permissions"]["deny"].as_array().unwrap();
        assert_eq!(deny[0], json!("Bash(curl:*)"), "{made}");
        for rule in ["Read(//**/.env)", "Read(~/.ssh/**)"] {
            assert!(deny.contains(&json!(rule)), "{rule}: {made}");
        }
        let local_dir = if cfg!(windows) { "//c/Users/someone/.bot-hq/.local" } else { "//Users/someone/.bot-hq/.local" };
        assert!(deny.contains(&json!(format!("Read({local_dir}/native/*.db)"))), "{made}");
        assert_eq!(made["permissions"]["allow"], local["permissions"]["allow"]);
        let start = made["hooks"]["SessionStart"].as_array().unwrap();
        assert_eq!(start.len(), 2, "{made}");
        assert_eq!(start[0], local["hooks"]["SessionStart"][0]);
        assert!(start[1]["hooks"][0]["command"].as_str().unwrap().contains("policy-check private-env-file --data-dir "), "{made}");
        assert_eq!(made["hooks"]["Stop"], json!([ours(4)]));
        // The private-path check runs on Bash, after the user's own checks.
        let pre = made["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2, "{made}");
        assert_eq!(pre[0], local["hooks"]["PreToolUse"][0]);
        assert_eq!(pre[1]["matcher"], json!("Bash"));
        assert!(pre[1]["hooks"][0]["command"].as_str().unwrap().contains("policy-check private-path --data-dir "), "{made}");
        // Made again from the same file (as before a wake): the same, nothing doubled.
        assert_eq!(guarded_settings(Some(&local), exe(), socket(), 4, Some(data()), false, None).unwrap(), made);
        // No data folder known: the rules, and no step (it needs the folder).
        let bare = guarded_settings(None, exe(), socket(), 4, None, false, None).unwrap();
        assert!(bare["permissions"]["deny"].as_array().unwrap().contains(&json!("Read(//**/.env)")));
        assert!(bare["hooks"].get("SessionStart").is_none(), "{bare}");
        assert!(bare["hooks"].get("PreToolUse").is_none(), "{bare}");
        for strange in [json!({"permissions": []}), json!({"permissions": {"deny": "x"}}), json!({"hooks": {"SessionStart": {}}}), json!({"hooks": {"PreToolUse": {}}})] {
            let refused = guarded_settings(Some(&strange), exe(), socket(), 4, Some(data()), false, None).unwrap_err();
            assert!(format!("{refused:#}").contains("the local settings'"), "{strange}: {refused:#}");
        }
    }

    fn ours(run: i64) -> Value {
        json!({"hooks": [{"type": "command", "command": stop_hook_command(exe(), socket(), run), "timeout": 30}]})
    }

    #[test]
    fn the_hook_command_is_one_a_shell_reads_back_exactly() {
        assert_eq!(
            stop_hook_command(Path::new("/Applications/bot-hq.app/Contents/MacOS/bot-hq"), Path::new("/Users/someone/.bot-hq/.local/native/hook.sock"), 7),
            "/Applications/bot-hq.app/Contents/MacOS/bot-hq native-hook turn-end --socket /Users/someone/.bot-hq/.local/native/hook.sock --run 7"
        );
        // Paths with blanks and quotes are one word each.
        let odd_exe = Path::new("/Users/some one/it's here/bot-hq");
        let odd_socket = Path::new("/Users/some one/Library/Application Support/bot-hq/hook.sock");
        let command = stop_hook_command(odd_exe, odd_socket, 12);
        assert_eq!(
            command,
            r#"'/Users/some one/it'\''s here/bot-hq' native-hook turn-end --socket '/Users/some one/Library/Application Support/bot-hq/hook.sock' --run 12"#
        );
        #[cfg(unix)]
        {
            // And a shell does read it back as those words.
            let script = format!("printf '%s\\n' {}", command);
            let out = std::process::Command::new("/bin/sh").args(["-c", &script]).output().unwrap();
            let words: Vec<&str> = std::str::from_utf8(&out.stdout).unwrap().lines().collect();
            assert_eq!(words, [odd_exe.to_str().unwrap(), "native-hook", "turn-end", "--socket", odd_socket.to_str().unwrap(), "--run", "12"]);
        }
        for (text, word) in [("plain-1.2_3/x", "plain-1.2_3/x"), ("", "''"), ("a b", "'a b'"), ("$HOME", "'$HOME'"), ("a;b", "'a;b'"), ("it's", r"'it'\''s'")] {
            assert_eq!(shell_word(text), word, "{text:?}");
        }
    }

    #[test]
    fn with_no_local_settings_the_file_holds_the_hook_and_nothing_else() {
        let made = settings(None, exe(), socket(), 7).unwrap();
        assert_eq!(made, json!({"hooks": {"Stop": [ours(7)]}}));
        assert_eq!(settings(Some(&json!({})), exe(), socket(), 7).unwrap(), made);
    }

    #[test]
    fn the_users_local_settings_are_kept_whole_and_their_hooks_come_first() {
        let local = json!({
            "enabledPlugins": {"a@b": true},
            "permissions": {"allow": ["Bash(npm test:*)"], "ask": ["Bash(git push:*)"]},
            "env": {"APP_ENV": "local"},
            "hooks": {
                "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": ".claude/hooks/check.sh"}]}],
                "Stop": [{"hooks": [{"type": "command", "command": "say done"}]}]
            }
        });
        let made = settings(Some(&local), exe(), socket(), 3).unwrap();

        // Everything of theirs is there, unchanged.
        for key in ["enabledPlugins", "permissions", "env"] {
            assert_eq!(made[key], local[key], "{key}");
        }
        assert_eq!(made["hooks"]["PreToolUse"], local["hooks"]["PreToolUse"]);
        // Their Stop hook first, then the bridge.
        assert_eq!(made["hooks"]["Stop"], json!([local["hooks"]["Stop"][0], ours(3)]));
        // The user's own value was not touched.
        assert_eq!(local["hooks"]["Stop"].as_array().unwrap().len(), 1);

        // Written again for the same run from the same local file: the same
        // file, not a second bridge.
        assert_eq!(settings(Some(&local), exe(), socket(), 3).unwrap(), made);
    }

    #[test]
    fn local_settings_that_cannot_be_merged_into_are_refused() {
        for (local, word) in [
            (json!([1, 2]), "object"),
            (json!("text"), "object"),
            (json!({"hooks": []}), "hooks"),
            (json!({"hooks": "none"}), "hooks"),
            (json!({"hooks": {"Stop": {"hooks": []}}}), "Stop"),
            (json!({"hooks": {"Stop": "say done"}}), "Stop"),
        ] {
            let refused = settings(Some(&local), exe(), socket(), 1).unwrap_err();
            assert!(format!("{refused:#}").contains(word), "{local}: {refused:#}");
        }
        // A run needs a real id.
        assert!(settings(None, exe(), socket(), 0).is_err());
        assert!(settings(None, Path::new("relative/bot-hq"), socket(), 1).is_err());
        assert!(settings(None, exe(), Path::new("hook.sock"), 1).is_err());
    }

    #[test]
    fn the_file_is_written_whole_in_a_private_folder_and_can_be_written_again() {
        let dir = tempfile::tempdir().unwrap();
        let runs = dir.path().join("native/runs");
        let local = json!({"enabledPlugins": {"a@b": true}});

        let file = write_settings(&runs, 7, Some(&local), exe(), socket(), Some(data())).unwrap();
        assert_eq!(file, runs.join("7").join("settings.json"));
        let read: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(read, guarded_settings(Some(&local), exe(), socket(), 7, Some(data()), false, None).unwrap());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(file.parent().unwrap()), 0o700);
            assert_eq!(mode(&file), 0o600, "the file can hold the user's own values");
        }

        // Before a wake, with what the user's file says now.
        let file_again = write_settings(&runs, 7, None, exe(), socket(), Some(data())).unwrap();
        assert_eq!(file_again, file);
        let read: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(read, guarded_settings(None, exe(), socket(), 7, Some(data()), false, None).unwrap());
        // Nothing but the file is left in the run's folder.
        let names: Vec<_> = std::fs::read_dir(file.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["settings.json"]);

        // A file that cannot be made says so and leaves the earlier one.
        assert!(write_settings(&runs, 7, Some(&json!({"hooks": 5})), exe(), socket(), Some(data())).is_err());
        let still: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(still, read);
    }
}
